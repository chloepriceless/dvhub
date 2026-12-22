//! Feste Einspeisegrenze (Node `services/feed-in-cap/index.js` @84694cce).
//!
//! Viele Anlagen dürfen am Netzanschlusspunkt nur einen Teil ihrer installierten Leistung einspeisen: 60 %
//! (Solarspitzengesetz), 70 % (ältere kleine Anlagen) oder einen vom Netzbetreiber vorgegebenen Wert. Ab Werk ist
//! nichts gesetzt (`feedInCap.mode = ''`); DVhub weist darauf hin, bis eine Wahl getroffen ist (auch „keine“).
//! Begrenzt wird die Einspeisung, nicht die Erzeugung.
//!
//! Wege zur Grenze ([`EnforcementPath`]):
//! * `native` – Einspeisebegrenzer des Herstellers (Victron 2706, `controlWrite.dvFeedInLimitW`, nur per Modbus):
//!   die Grenze wird zur festen Quelle `fixed` im [`crate::feed_in_limit_arbiter`]; DVhub liest sie alle 10 min zurück
//!   und schreibt sie neu, wenn das Gerät mehr als 100 W abweicht.
//! * `loop` – nur eine Erzeugungsgrenze in % (SunSpec `WMaxLimPct`, Fronius): Regelschleife [`cap_loop_step`] im
//!   5-s-Takt (läuft in der Steuerung, `dvhub-actuators`, liest [`FeedInCap::limit_for_loop`] und [`FeedInCap::meter_fresh`]).
//! * `unsupported` – weder noch: nur Überwachung.
//!
//! Überwachung (alle Wege): gemessene Einspeisung länger als 60 s über Grenze + Toleranz → Meldung und Warnung, bis
//! sie 30 s wieder darunter liegt. Alle Dauern (60/30 s, 10-min-Rücklesetakt, 15-s-Frische des Zählers) monoton
//! (A23 b); Episoden-Zeiten und `readback.at` bleiben Wanduhr.

use crate::feed_in_limit_arbiter::FeedInLimitArbiter;
use crate::js::{self, MonoMs, StampAge};
use dvhub_gate::sinks::BoxFut;
use dvhub_types::Clock;
use serde::Serialize;
use serde_json::{Value as J, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const FEED_IN_CAP_MODES: [&str; 6] = ["", "none", "pct60", "pct70", "pct", "watts"];
pub const FEED_IN_CAP_TICK_MS: u64 = 5000;
const READBACK_MS: f64 = 10.0 * 60_000.0;
const EXCEED_AFTER_MS: f64 = 60_000.0;
const RECOVER_AFTER_MS: f64 = 30_000.0;
const METER_MAX_AGE_MS: f64 = 15_000.0;

/// Installierte PV-Leistung (kWp): Summe der PV-Anlagen (`baseKwp ?? kwp`, nur positive), sonst Prognose-kWp.
pub fn installed_kwp(cfg: &J) -> Option<f64> {
    let sum: f64 = js::path(cfg, &["userEnergyPricing", "pvPlants"])
        .and_then(J::as_array)
        .map(|ps| {
            ps.iter()
                .map(|p| js::number(js::present(p.get("baseKwp")).or_else(|| p.get("kwp"))))
                .filter(|k| k.is_finite() && *k > 0.0)
                .sum()
        })
        .unwrap_or(0.0);
    if sum > 0.0 {
        return Some(js::round(sum * 1000.0) / 1000.0);
    }
    let total = js::number(js::path(cfg, &["forecast", "pv", "totalKwp"]));
    (total.is_finite() && total > 0.0).then_some(total)
}

/// Aufgelöste Grenze (Node `resolveFeedInCap`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Resolved {
    pub mode: String,
    pub configured: bool,
    #[serde(rename = "limitW")]
    pub limit_w: Option<f64>,
    pub pct: Option<f64>,
    pub kwp: Option<f64>,
    pub error: Option<&'static str>,
}

impl Resolved {
    pub fn to_json(&self) -> J {
        json!({
            "mode": self.mode, "configured": self.configured, "limitW": js::opt_num(self.limit_w),
            "pct": js::opt_num(self.pct), "kwp": js::opt_num(self.kwp), "error": self.error,
        })
    }
}

pub fn resolve_feed_in_cap(cfg: &J) -> Resolved {
    let c = cfg.get("feedInCap").cloned().unwrap_or(J::Null);
    let mode = c.get("mode").and_then(J::as_str).filter(|m| FEED_IN_CAP_MODES.contains(m)).unwrap_or("").to_string();
    let kwp = installed_kwp(cfg);
    let out = Resolved { configured: !mode.is_empty(), mode: mode.clone(), limit_w: None, pct: None, kwp, error: None };
    match mode.as_str() {
        "" | "none" => out,
        "watts" => {
            let w = c.get("watts");
            if !js::is_num(w) || js::number(w) < 0.0 {
                return Resolved { error: Some("watts_invalid"), ..out };
            }
            Resolved { limit_w: Some(js::round(js::number(w))), ..out }
        }
        m => {
            let pct = match m {
                "pct60" => 60.0,
                "pct70" => 70.0,
                _ => js::number(c.get("percent")),
            };
            if !pct.is_finite() || pct <= 0.0 || pct > 100.0 {
                return Resolved { error: Some("percent_invalid"), ..out };
            }
            match kwp {
                None => Resolved { pct: Some(pct), error: Some("kwp_missing"), ..out },
                Some(k) => Resolved { pct: Some(pct), limit_w: Some(js::round(k * 10.0 * pct)), ..out },
            }
        }
    }
}

/// Weg zur Grenze.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EnforcementPath {
    Native,
    Loop,
    Unsupported,
}

impl EnforcementPath {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Native => "native",
            Self::Loop => "loop",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Node `enforcementPath(cfg, transportType)`.
pub fn enforcement_path(cfg: &J, transport: Option<&str>) -> EnforcementPath {
    let cw = |k: &str, f: &str| js::path(cfg, &["controlWrite", k, f]);
    let modbus = transport == Some("modbus");
    if modbus && js::truthy(cw("dvFeedInLimitW", "enabled")) {
        return EnforcementPath::Native;
    }
    if js::path(cfg, &["dvControl", "zeroFeedIn", "saveRestore"]) == Some(&J::Bool(true)) {
        return EnforcementPath::Unsupported;
    }
    let has = |k: &str| js::truthy(cw(k, "enabled")) && js::present(cw(k, "address")).is_some();
    if modbus && has("wMaxLimPct") && has("wMaxLimEna") {
        return EnforcementPath::Loop;
    }
    EnforcementPath::Unsupported
}

/// Zustand der Regelschleife (Node `state.ctrl._fic`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LoopState {
    pub cap_active: bool,
    pub limit_pct: Option<f64>,
    pub below: u32,
}

/// Eingänge eines Schleifenschritts.
#[derive(Debug, Clone, Copy, Default)]
pub struct LoopInput {
    pub export_w: Option<f64>,
    pub import_w: Option<f64>,
    pub limit_w: f64,
    pub ref_w: Option<f64>,
    pub pv_w: Option<f64>,
    pub meter_fresh: bool,
}

/// Ausgang eines Schleifenschritts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LoopStep {
    pub write: bool,
    pub limit_pct: Option<f64>,
    pub ena: Option<u8>,
    pub enter: bool,
    pub exit: bool,
}

/// Ein Schritt der Regelschleife (rein, ändert nur `st`). Ziel: Einspeisung knapp unter der Grenze (Abstand 3 %,
/// mind. 100 W); runter sofort und voll, hoch gedämpft (30 %); nie unter 1 %. Sechs Takte bei 100 % deutlich unter dem
/// Ziel → Drosselung aus.
pub fn cap_loop_step(st: &mut LoopState, i: LoopInput) -> LoopStep {
    let nz = |x: Option<f64>| x.filter(|v| !v.is_nan()).unwrap_or(0.0);
    let reference = i.ref_w.filter(|r| *r > 0.0).unwrap_or(10_000.0);
    let margin = (0.03 * i.limit_w).max(100.0);
    let target = (i.limit_w - margin).max(0.0);
    let dead = (0.01 * i.limit_w).max(50.0);
    let clamp = |p: f64| p.clamp(1.0, 100.0);
    if !i.meter_fresh {
        return if st.cap_active {
            LoopStep { write: true, limit_pct: st.limit_pct, ena: Some(1), ..Default::default() }
        } else {
            LoopStep::default()
        };
    }
    let exp = nz(i.export_w).max(0.0);
    if !st.cap_active {
        if exp <= target {
            return LoopStep::default();
        }
        let start_w = match i.pv_w {
            Some(pv) if pv.is_finite() && pv > 0.0 => pv - (exp - target),
            _ => reference - (exp - target),
        };
        st.cap_active = true;
        st.limit_pct = Some(clamp(100.0 * start_w.max(0.0) / reference));
        st.below = 0;
        return LoopStep { write: true, enter: true, limit_pct: st.limit_pct, ena: Some(1), ..Default::default() };
    }
    let mut p = st.limit_pct.unwrap_or(0.0);
    let err = exp - nz(i.import_w).max(0.0) - target;
    if err > 0.0 {
        p = clamp(p - 100.0 * err / reference);
    } else if err < -dead {
        p = clamp(p + 100.0 * 0.3 * -err / reference);
    }
    st.limit_pct = Some(p);
    st.below = if p >= 100.0 && exp < target - 2.0 * dead { st.below + 1 } else { 0 };
    if st.below >= 6 {
        *st = LoopState::default();
        return LoopStep { write: true, exit: true, ena: Some(0), ..Default::default() };
    }
    LoopStep { write: true, limit_pct: Some(p), ena: Some(1), ..Default::default() }
}

/// Eine gemeldete Überschreitung (`start`/`end` Wanduhr).
#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub start: f64,
    pub max_w: f64,
    pub limit_w: f64,
    pub last_w: f64,
    pub end: Option<f64>,
    pub reason: Option<&'static str>,
}

impl Episode {
    pub fn to_json(&self) -> J {
        let mut o = json!({ "start": js::num(self.start), "maxW": js::num(self.max_w), "limitW": js::num(self.limit_w), "lastW": js::num(self.last_w) });
        if let Some(e) = self.end {
            o["end"] = js::num(e);
        }
        if let Some(r) = self.reason {
            o["reason"] = json!(r);
        }
        o
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum MonitorEvent {
    Exceeded(Episode),
    Recovered(Episode),
}

/// Überwachung: Einspeisung gegen Grenze, Toleranz 2 % (mind. 100 W). Dauern monoton, `start`/`end` Wanduhr.
pub struct ExceedMonitor {
    clock: Arc<dyn Clock>,
    mono: MonoMs,
    over_since: Option<(f64, f64, f64)>,
    under_since: Option<f64>,
    open: Option<Episode>,
    episodes: u64,
    last: Option<Episode>,
}

impl ExceedMonitor {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        let mono = MonoMs::new(clock.as_ref());
        Self { clock, mono, over_since: None, under_since: None, open: None, episodes: 0, last: None }
    }

    pub fn observe(&mut self, export_w: Option<f64>, limit_w: Option<f64>) -> Option<MonitorEvent> {
        let t = self.clock.now_ms() as f64;
        let m = self.mono.now(self.clock.as_ref());
        let Some(limit) = limit_w.filter(|l| l.is_finite()) else {
            self.over_since = None;
            self.under_since = None;
            let o = self.open.take()?;
            let ep = Episode { end: Some(t), reason: Some("limit_removed"), ..o };
            self.last = Some(ep.clone());
            return Some(MonitorEvent::Recovered(ep));
        };
        let tol = (0.02 * limit).max(100.0);
        let exp = export_w.filter(|x| !x.is_nan()).unwrap_or(0.0).max(0.0);
        if exp > limit + tol {
            self.under_since = None;
            let o = self.over_since.get_or_insert((t, m, exp));
            o.2 = o.2.max(exp);
            let (at, om, max_w) = *o;
            if let Some(open) = self.open.as_mut() {
                open.max_w = open.max_w.max(exp);
                return None;
            }
            if m - om >= EXCEED_AFTER_MS {
                let ep = Episode { start: at, max_w, limit_w: limit, last_w: exp, end: None, reason: None };
                self.open = Some(ep.clone());
                self.episodes += 1;
                return Some(MonitorEvent::Exceeded(ep));
            }
            return None;
        }
        self.over_since = None;
        self.open.as_ref()?;
        if exp > limit {
            self.under_since = None;
            return None;
        }
        let u = *self.under_since.get_or_insert(m);
        if m - u >= RECOVER_AFTER_MS {
            let ep = Episode { end: Some(t), ..self.open.take().expect("offen") };
            self.last = Some(ep.clone());
            self.under_since = None;
            return Some(MonitorEvent::Recovered(ep));
        }
        None
    }

    pub fn exceeding(&self) -> bool {
        self.open.is_some()
    }

    pub fn status(&self) -> J {
        let open = self.open.as_ref().map(Episode::to_json);
        json!({
            "exceeding": self.open.is_some(),
            "current": open.clone().unwrap_or(J::Null),
            "episodes": self.episodes,
            "lastEpisode": open.or_else(|| self.last.as_ref().map(Episode::to_json)).unwrap_or(J::Null),
        })
    }
}

const WARN_UNSET: &str = "Einspeisegrenze nicht angegeben: Bitte unter Einstellungen → Netz & Recht wählen, ob für die Anlage eine feste Einspeisegrenze gilt (z. B. 60 % oder 70 % der installierten Leistung) oder keine.";

/// Zählerstand, wie der Dienst ihn sieht (`state.meter`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MeterView {
    pub ok: bool,
    /// `updatedAt` (Wanduhr ms); `None`/0 = keiner.
    pub updated_at: Option<f64>,
    /// Monotone Marke des Erzeugers (A24) in derselben Zählung wie [`FeedInCap::mono_ms`], falls vorhanden.
    pub updated_at_mono: Option<f64>,
}

/// Umgebung des Dienstes (Config, Transport, Zustand, Warnungen, Protokoll).
pub trait FeedInCapEnv: Send + Sync + 'static {
    fn config(&self) -> J;
    /// `modbus`, `mqtt` oder `None`.
    fn transport_type(&self) -> Option<String>;
    /// Holding-Register lesen (FC 3) am Punkt `controlWrite.dvFeedInLimitW` (host, port, unitId, address, timeoutMs);
    /// `None` = Transport kann nicht lesen.
    fn read_holding(&self, _point: &J) -> Option<BoxFut<'static, Result<Vec<u16>, String>>> {
        None
    }
    fn grid_export_w(&self) -> Option<f64>;
    fn meter(&self) -> MeterView;
    /// Regelschleife (`state.ctrl._fic`): aktiv, Prozent.
    fn loop_state(&self) -> Option<LoopState> {
        None
    }
    fn set_warning(&self, id: &str, msg: Option<String>);
    fn push_log(&self, event: &str, data: J, level: Option<&str>);
    /// Uhrzeit für Meldungen (Node `toLocaleTimeString('de-DE')`, Zeitzone des Prozesses).
    fn time_de(&self, wall_ms: f64) -> String;
}

#[derive(Default)]
struct Inner {
    last_readback_at: Option<f64>,
    resolved: Option<Resolved>,
    path: Option<EnforcementPath>,
    readback: Option<J>,
    stamp_age: StampAge,
}

/// Der Dienst; [`FeedInCap::tick`] alle 5 s.
pub struct FeedInCap {
    env: Arc<dyn FeedInCapEnv>,
    arbiter: Option<Arc<FeedInLimitArbiter>>,
    clock: Arc<dyn Clock>,
    mono: MonoMs,
    monitor: Mutex<ExceedMonitor>,
    inner: Mutex<Inner>,
    busy: AtomicBool,
}

fn config_warning(r: &Resolved, path: EnforcementPath) -> Option<String> {
    if r.error == Some("kwp_missing") {
        return Some("Einspeisegrenze in Prozent gewählt, aber keine Anlagengröße (kWp) eingetragen — bitte unter Einstellungen → Tarife & PV-Anlagen die kWp angeben oder die Grenze in Watt einstellen.".into());
    }
    if r.error.is_some() {
        return Some("Einspeisegrenze: ungültiger Wert — bitte unter Einstellungen → Netz & Recht prüfen.".into());
    }
    let l = r.limit_w?;
    (path == EnforcementPath::Unsupported).then(|| {
        format!("Einspeisegrenze {} W: DVhub kann sie an diesem Gerät nicht setzen und überwacht sie nur. Bitte die Grenze im Wechselrichter selbst einstellen.", js::num(l))
    })
}

/// ISO-8601 in UTC wie JavaScript `new Date(t).toISOString()`.
pub fn iso(ms: f64) -> String {
    let ms = ms as i64;
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    // Tage seit 1970-01-01 → Datum (Howard Hinnant, civil_from_days).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{milli:03}Z", sod / 3600, sod % 3600 / 60, sod % 60)
}

impl FeedInCap {
    pub fn new(env: Arc<dyn FeedInCapEnv>, arbiter: Option<Arc<FeedInLimitArbiter>>, clock: Arc<dyn Clock>) -> Self {
        let mono = MonoMs::new(clock.as_ref());
        Self {
            monitor: Mutex::new(ExceedMonitor::new(clock.clone())),
            env,
            arbiter,
            clock,
            mono,
            inner: Mutex::new(Inner::default()),
            busy: AtomicBool::new(false),
        }
    }

    /// Ursprung der monotonen Zählung (für Erzeuger-Marken in [`MeterView::updated_at_mono`]).
    pub fn mono_base(&self) -> MonoMs {
        self.mono
    }

    /// Monotone Zeit dieses Dienstes in ms (für Erzeuger-Marken in Tests).
    pub fn mono_ms(&self) -> f64 {
        self.mono.now(self.clock.as_ref())
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn readback_native(&self) {
        let t = self.clock.now_ms() as f64;
        let m = self.mono_ms();
        {
            let mut i = self.inner();
            if i.last_readback_at.is_some_and(|l| m - l < READBACK_MS) {
                return;
            }
            i.last_readback_at = Some(m);
        }
        let cfg = self.env.config();
        let Some(point) = js::path(&cfg, &["controlWrite", "dvFeedInLimitW"]).filter(|p| js::truthy(Some(p))).cloned() else { return };
        let Some(read) = self.env.read_holding(&point) else { return };
        let regs = match read.await {
            Ok(regs) => regs,
            Err(e) => {
                // Start: der Lese-Port kommt erst mit dem Poller – beim nächsten Takt wieder, nicht erst in zehn Minuten.
                if e == crate::feed_in_limit_arbiter::UNWIRED {
                    self.inner().last_readback_at = None;
                }
                return;
            }
        };
        let mut raw = regs.first().map_or(f64::NAN, |r| f64::from(*r));
        if js::truthy(point.get("signed")) && raw >= 32768.0 {
            raw -= 65536.0;
        }
        let scale = js::number(js::present(point.get("scale")).or(Some(&J::from(1))));
        let read_w = (raw != -1.0).then_some(raw * scale);
        self.inner().readback = Some(json!({ "at": iso(t), "readW": read_w.map_or(J::Null, js::num) }));
        let Some(arb) = &self.arbiter else { return };
        if let Some(eff) = arb.effective()
            && read_w.is_none_or(|r| (r - eff).abs() > 100.0)
        {
            self.env.push_log(
                "feed_in_cap_readback_mismatch",
                json!({ "readW": js::opt_num(read_w), "expectedW": js::num(eff) }),
                Some("warn"),
            );
            let _ = arb.reapply().await;
        }
    }

    /// Ein Takt (Node `tick`). Läuft ein Takt noch, kehrt der nächste sofort zurück.
    pub async fn tick(&self) {
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        struct Release<'a>(&'a AtomicBool);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _g = Release(&self.busy);
        let c = self.env.config();
        let tt = self.env.transport_type();
        let r = resolve_feed_in_cap(&c);
        let path = enforcement_path(&c, tt.as_deref());
        {
            let mut i = self.inner();
            i.resolved = Some(r.clone());
            i.path = Some(path);
        }
        self.env.set_warning("feed_in_cap_unset", (!r.configured).then(|| WARN_UNSET.to_string()));
        self.env.set_warning("feed_in_cap_config", config_warning(&r, path));

        if path == EnforcementPath::Native
            && let Some(arb) = &self.arbiter
        {
            if let Err(e) = arb.set("fixed", r.limit_w).await
                && e != crate::feed_in_limit_arbiter::UNWIRED
            {
                self.env.push_log("feed_in_cap_write_error", json!({ "limitW": js::opt_num(r.limit_w), "error": e }), Some("warn"));
            }
            if r.limit_w.is_some() {
                self.readback_native().await;
            }
        }

        let fresh = self.meter_fresh();
        let eff = match (&self.arbiter, path) {
            (Some(a), EnforcementPath::Native) => a.effective(),
            _ => r.limit_w,
        };
        let limit_w = match (eff, r.limit_w) {
            (Some(e), Some(l)) => Some(e.min(l)),
            _ => r.limit_w,
        };
        let mut mon = self.monitor.lock().unwrap_or_else(|e| e.into_inner());
        if fresh || limit_w.is_none() {
            match mon.observe(self.env.grid_export_w(), limit_w) {
                Some(MonitorEvent::Exceeded(ep)) => {
                    self.env.push_log("feed_in_cap_exceeded", ep.to_json(), Some("warn"));
                    let msg = format!(
                        "Einspeisung über der Grenze: {} W statt höchstens {} W (seit {}).",
                        js::num(js::round(ep.last_w)),
                        js::num(ep.limit_w),
                        self.env.time_de(ep.start)
                    );
                    self.env.set_warning("feed_in_cap_exceeded", Some(msg));
                }
                Some(MonitorEvent::Recovered(ep)) => {
                    self.env.push_log("feed_in_cap_recovered", ep.to_json(), None);
                    self.env.set_warning("feed_in_cap_exceeded", None);
                }
                None => {}
            }
        }
        if limit_w.is_none() && !mon.exceeding() {
            self.env.set_warning("feed_in_cap_exceeded", None);
        }
    }

    /// Zählerwert frisch (< 15 s)? Alter monoton ab dem Empfang des Stempels (A24: Erzeuger-Marke, wenn vorhanden).
    pub fn meter_fresh(&self) -> bool {
        let mv = self.env.meter();
        if !mv.ok {
            return false;
        }
        let stamp = Some(mv.updated_at.filter(|s| !s.is_nan()).unwrap_or(0.0));
        let (wall, mono) = (self.clock.now_ms() as f64, self.mono_ms());
        self.inner().stamp_age.age_ms("meter", stamp, mv.updated_at_mono, wall, mono) < METER_MAX_AGE_MS
    }

    /// Grenze für die Regelschleife (nur Weg `loop`), sonst `None`.
    pub fn limit_for_loop(&self) -> Option<f64> {
        let c = self.env.config();
        if enforcement_path(&c, self.env.transport_type().as_deref()) != EnforcementPath::Loop {
            return None;
        }
        resolve_feed_in_cap(&c).limit_w
    }

    /// `GET /api/feed-in-cap/status` (Node `status()`).
    pub fn status(&self) -> J {
        let (resolved, path, readback) = {
            let i = self.inner();
            (i.resolved.clone(), i.path, i.readback.clone())
        };
        let c = self.env.config();
        let r = resolved.unwrap_or_else(|| resolve_feed_in_cap(&c));
        let path = path.unwrap_or_else(|| enforcement_path(&c, self.env.transport_type().as_deref()));
        let mut o = r.to_json();
        o["path"] = json!(path.as_str());
        o["effectiveW"] = self.arbiter.as_ref().and_then(|a| a.effective()).map_or(J::Null, js::num);
        o["sources"] = self.arbiter.as_ref().map_or_else(|| json!({}), |a| a.sources());
        o["loop"] = self.env.loop_state().map_or(J::Null, |l| json!({ "active": l.cap_active, "limitPct": js::opt_num(l.limit_pct) }));
        o["readback"] = readback.unwrap_or(J::Null);
        o["monitor"] = self.monitor.lock().unwrap_or_else(|e| e.into_inner()).status();
        o
    }
}
