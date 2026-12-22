//! Netzstrom-Anteil im Akku: reine Bausteine des Zählers (Christin 01./02.11.2026, „Netzstrom zuerst ins Haus“
//! 20.11.2026).
//!
//! Port der reinen Exporte von Node `services/optimizer/grid-share.js` @84694cce:
//! [`step`] (`stepGridShare`, ein Zählschritt), [`export_cap_w`] (`gridShareExportCapW`), [`battery_uncertain`]
//! (`gridShareBatteryUncertain`), [`lock_applies`] (`gridShareLockApplies`), [`filter_grid_inflow`]
//! (`filterGridInflow`, Rauschfilter). Der Tracker (`createGridShareTracker`: Zustand, Tagesprotokoll, Sperre mit
//! Hysterese) steht als reiner Zustandsautomat in [`crate::grid_share_tracker`].
//!
//! Zweck: An einer PV-Anlage in der Direktvermarktung darf rechnerisch **nie** Netzstrom mit Marktprämie verkauft
//! werden. Der Zähler führt, wie viel Netzstrom im Akku steckt (G); über der Schwelle sperrt DVhub **nur** die
//! Akku-Einspeisung (Akku→Netz). Netzladen und „Halten“ werden dadurch nie ausgesetzt (Christin 20.11.2026).
//!
//! Zählregel je Schritt (Gleichstromseite des Akkus):
//! * Netz→Akku erhöht G (höchstens um den gemessenen Netzbezug – das rechnet der Aufrufer).
//! * **Akku→Haus senkt G 1:1** – Netzstrom zuerst ins Haus; nur was darüber hinausgeht, kommt aus dem PV-Teil.
//! * Akku→Netz nimmt zuerst den PV-Teil des Inhalts (Inhalt über dem Boden − G), Netzstrom erst danach (Nachweis).
//! * Reihenfolge im Schritt: erst Haus, dann Netz. Ohne sicheren Ladestand oder ohne Kapazität bucht Entladen nichts
//!   ab (Sperre im Zweifel an).
//! * G ist nie größer als der Inhalt über dem Boden (M21, Überschuss = Verlust) und nie größer als der ganze Akku.

use crate::js::{max as jmax, min as jmin};
use dvhub_config::js::truthy;
use dvhub_types::js::math_round;
use serde_json::Value;

/// Ab mehr als 100 Wh Netzstrom im Akku ist die Akku-Einspeisung gesperrt …
pub const LOCK_THRESHOLD_WH: f64 = 100.0;
/// … und erst bei höchstens 50 Wh wieder frei.
pub const RELEASE_WH: f64 = 50.0;
/// Standard-Puffer während der Sperre höchstens 100 W.
pub const BUFFER_MAX_W: f64 = 100.0;
/// DC-PV kommt nur nach dem Wechselrichter ins Netz (vorsichtig 92 %).
pub const DC_PV_AC_FACTOR: f64 = 0.92;
/// Sicherheitsabstand zum Live-PV-Überschuss.
pub const EXPORT_MARGIN_W: f64 = 100.0;
/// Längste Lücke zwischen zwei Messungen, die noch gezählt wird.
pub const MAX_STEP_MS: f64 = 60_000.0;
/// Höchstes Alter von Akkuleistung und Ladestand, mit dem noch abgebucht wird.
pub const FIELD_MAX_AGE_MS: f64 = 90_000.0;
/// Netz→Akku zählt erst ab dieser Leistung (Rauschfilter des Trackers).
pub const MIN_CHARGE_W: f64 = 150.0;
/// Fenster des Rauschfilters.
pub const MIN_CHARGE_MS: f64 = 30_000.0;
/// Erst so lange sichere Werte beenden eine Unsicherheits-Episode im Log.
pub const UNCERTAIN_CLEAR_MS: f64 = 60_000.0;
/// M36 (Feld 30.11.2026): Zählweise 2 – der Akku-Inhalt wird fortgeschrieben und mit der Lesung abgeglichen.
pub const COUNT_VERSION: u32 = 2;
/// Band um den fortgeschriebenen Inhalt (% der Kapazität), in dem eine Lesung ihn nicht verschiebt …
pub const CONTENT_BAND_PCT: f64 = 1.0;
/// … mindestens so viel Wh.
pub const CONTENT_BAND_MIN_WH: f64 = 100.0;
/// Über dem Band gleicht sich der Inhalt in dieser Zeit an …
pub const CONTENT_PULL_MS: f64 = 15.0 * 60_000.0;
/// … ab so viel % Abstand sofort (Messung gilt).
pub const CONTENT_REANCHOR_PCT: f64 = 5.0;

/// Node `pos(v)`: positive endliche Zahl, sonst 0. `None` = `null`/`undefined`.
fn pos(v: Option<f64>) -> f64 {
    v.filter(|n| n.is_finite() && *n > 0.0).unwrap_or(0.0)
}

/// Node `finiteOrNull(v)` für eine schon gewandelte Zahl (`None` = `null`/`undefined`/`''`).
fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|n| n.is_finite())
}

/// `Number(x) || 0`
fn or_zero(v: Option<f64>) -> f64 {
    match v {
        Some(x) if !x.is_nan() && x != 0.0 => x,
        _ => 0.0,
    }
}

/// Gilt die Sperre für diese Anlage? PV-Anlage ohne MiSpeL-Option (kein reiner Netzspeicher, Modus weder
/// `pauschal` noch `abgrenzung`). Node `gridShareLockApplies(cfg)`.
pub fn lock_applies(cfg: Option<&Value>) -> bool {
    let opt = cfg.and_then(|c| c.get("optimizer"));
    if opt.and_then(|o| o.get("gridStorageOnly")) == Some(&Value::Bool(true)) {
        return false;
    }
    let mode = opt.and_then(|o| o.get("mispel")).and_then(|m| m.get("mode")).and_then(Value::as_str);
    !matches!(mode, Some("pauschal" | "abgrenzung"))
}

/// Grund, warum Akkuleistung oder Ladestand unsicher sind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uncertain {
    /// Einfrier-Wächter oder -Verdacht.
    TelemetryFrozen,
    /// Kreuzprobe widerspricht.
    SourceMismatch,
    BatteryPowerError,
    BatteryPowerStale,
    SocError,
    SocStale,
    /// Zweite GX-Anlage steckt im Ladestand, ihre Werte sind aber nicht aktuell. Setzt nur der Tracker
    /// ([`crate::grid_share_tracker`]), nie [`battery_uncertain`].
    SecondBatteryStale,
    /// M37 (Feld 02.12.): Ladestand eines Sungrow-WR unplausibel gesprungen (`victron.sungrowSocUncertain`).
    SocImplausible,
    /// Zweiter Wechselrichter (Sungrow-Slave) fehlt im Ladestand. Setzt nur der Tracker.
    SecondInverterMissing,
}

impl Uncertain {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TelemetryFrozen => "telemetry_frozen",
            Self::SourceMismatch => "source_mismatch",
            Self::BatteryPowerError => "battery_power_error",
            Self::BatteryPowerStale => "battery_power_stale",
            Self::SocError => "soc_error",
            Self::SocStale => "soc_stale",
            Self::SecondBatteryStale => "second_battery_stale",
            Self::SocImplausible => "soc_implausible",
            Self::SecondInverterMissing => "second_inverter_missing",
        }
    }

    /// Auch der Ladestand ist dann unbrauchbar (sonst nur die Akkuleistung). Node `SOC_UNCERTAIN_REASONS`.
    pub fn soc_unusable(self) -> bool {
        matches!(
            self,
            Self::TelemetryFrozen
                | Self::SourceMismatch
                | Self::SocError
                | Self::SocStale
                | Self::SecondBatteryStale
                | Self::SocImplausible
                | Self::SecondInverterMissing
        )
    }
}

/// Zustand der Akkuwerte, wie [`battery_uncertain`] ihn braucht (Node `state.victron`, nach JS gelesen).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BatteryTelemetry {
    /// `freeze.active === true || freezeSuspect.active === true`
    pub frozen: bool,
    /// `sourceMismatch.active === true`
    pub source_mismatch: bool,
    /// M37: `sungrowSocUncertain && (sungrowSocUncertain.master || sungrowSocUncertain.slave)`
    pub sungrow_soc_uncertain: bool,
    /// Lesefehler `[batteryPowerW, soc]` (`errors[field]` wahr)
    pub errors: [bool; 2],
    /// letzte erfolgreiche Abfrage `[batteryPowerW, soc]` (ms; `Number(...)`, NaN = keine)
    pub updated_at_ms: [f64; 2],
    /// Empfang des Werts (nur MQTT) `[batteryPowerW, soc]` (ms; NaN = keiner)
    pub source_at_ms: [f64; 2],
}

const BATTERY_FIELDS: [&str; 2] = ["batteryPowerW", "soc"];

impl BatteryTelemetry {
    /// Aus `state.victron` (JSON) mit Node-Semantik.
    pub fn from_json(victron: Option<&Value>) -> Self {
        let get = |a: &str, b: &str| victron.and_then(|v| v.get(a)).and_then(|x| x.get(b));
        let active = |k: &str| get(k, "active") == Some(&Value::Bool(true));
        let n = |a: &str, f: &str| dvhub_config::js::to_number(get(a, f));
        BatteryTelemetry {
            frozen: active("freeze") || active("freezeSuspect"),
            source_mismatch: active("sourceMismatch"),
            sungrow_soc_uncertain: victron
                .and_then(|v| v.get("sungrowSocUncertain"))
                .is_some_and(|u| truthy(Some(u)) && (truthy(u.get("master")) || truthy(u.get("slave")))),
            errors: BATTERY_FIELDS.map(|f| truthy(get("errors", f))),
            updated_at_ms: BATTERY_FIELDS.map(|f| n("fieldUpdatedAt", f)),
            source_at_ms: BATTERY_FIELDS.map(|f| n("fieldSourceAt", f)),
        }
    }
}

/// Sind Akkuleistung oder Ladestand unsicher? Gründe in Node-Reihenfolge (leer = sicher). Alter der Stempel: A26 nimmt
/// in Node die monotone Erzeuger-Marke (`monoStampAge`), sonst die Wanduhr; die Marke ist in Rust nicht Teil dieses
/// Bausteins – wer sie hat (Dienst, `LiveSample.mono`), rechnet `now_ms` so, dass `now_ms − Stempel` das monotone Alter
/// ist (siehe `docs/abweichungen/P04.md`). `max_age_ms`: Frische-Frist
/// der Config (`victron.telemetryMaxAgeMs`), höchstens 90 s; ungültig/≤ 0 → 90 s. Fehlender Stempel = nie gelesen →
/// kein Grund. Node `gridShareBatteryUncertain`.
pub fn battery_uncertain(t: &BatteryTelemetry, now_ms: f64, max_age_ms: f64) -> Vec<Uncertain> {
    let mut reasons = Vec::new();
    if t.frozen {
        reasons.push(Uncertain::TelemetryFrozen);
    }
    if t.source_mismatch {
        reasons.push(Uncertain::SourceMismatch);
    }
    if t.sungrow_soc_uncertain {
        reasons.push(Uncertain::SocImplausible);
    }
    let max = if max_age_ms.is_finite() && max_age_ms > 0.0 { max_age_ms.min(FIELD_MAX_AGE_MS) } else { FIELD_MAX_AGE_MS };
    let old = |at: f64, limit: f64| at > 0.0 && now_ms - at > limit;
    for (i, (err, stale)) in
        [(Uncertain::BatteryPowerError, Uncertain::BatteryPowerStale), (Uncertain::SocError, Uncertain::SocStale)].into_iter().enumerate()
    {
        if t.errors[i] {
            reasons.push(err);
        }
        if old(t.updated_at_ms[i], max) || old(t.source_at_ms[i], FIELD_MAX_AGE_MS) {
            reasons.push(stale);
        }
    }
    reasons
}

/// Mitgeführter Inhalt nach dem letzten Schritt und die Lesung, zu der er gehört. M36 (Zählweise 2): gilt auch bei
/// geänderter Lesung (Abgleich über das Band [`CONTENT_BAND_PCT`]); `stored_wh` entscheidet nur, ob die Lesung
/// unverändert ist (`===`), dann zählt die seit der Änderung bewegte Energie zur Toleranz.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentCarry {
    /// Lesung (Inhalt über dem Boden laut Messung), zu der der Inhalt gehört.
    pub stored_wh: Option<f64>,
    pub content_wh: Option<f64>,
    /// `Number(x) || 0`; `None` = fehlt
    pub moved_since_change_wh: Option<f64>,
}

/// Eingänge eines Zählschritts. Zahlen schon nach JS gewandelt (`Number(v)`); `None` = `null`/`undefined`/`''`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StepInput {
    pub dt_ms: Option<f64>,
    /// Netz→Akku (W)
    pub grid_to_battery_w: Option<f64>,
    /// Akku→Haus (W)
    pub battery_to_home_w: Option<f64>,
    /// Akku→Netz (W)
    pub battery_to_grid_w: Option<f64>,
    /// jede Akkuladung (PV und Netz, beide Akkus) – nur für den mitgeführten Inhalt
    pub battery_charge_w: Option<f64>,
    /// nur ein **sicherer** Ladestand (%)
    pub soc_pct: Option<f64>,
    pub capacity_wh: Option<f64>,
    /// wirksamer Entlade-Boden (%), Vorgabe 0
    pub floor_pct: Option<f64>,
    /// später bestätigte Netzladung (Wh), Vorgabe 0
    pub extra_in_wh: Option<f64>,
    pub content_carry: Option<ContentCarry>,
}

/// Ergebnis eines Zählschritts (alles Wh außer `share`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StepOutput {
    /// Netzstrom im Akku nach dem Schritt
    pub grid_wh: f64,
    pub in_wh: f64,
    pub to_home_wh: f64,
    pub to_grid_wh: f64,
    pub loss_wh: f64,
    /// davon Kappung am Inhalt über dem Boden (M21)
    pub cap_loss_wh: f64,
    /// Anteil Netzstrom am Inhalt (0…1); `None` ohne Ladestand/Kapazität
    pub share: Option<f64>,
    /// Inhalt über dem Boden laut Messung
    pub stored_wh: Option<f64>,
    /// mitgeführter Inhalt nach dem Schritt
    pub content_wh: Option<f64>,
    /// M36: seit der letzten Änderung der Lesung bewegte Energie (Laden + Entladen); `None` ohne Ladestand/Kapazität
    pub moved_since_change_wh: Option<f64>,
}

use dvhub_types::js::math_sign as js_sign;

/// Ein Zählschritt (rein, ohne Zustand). `grid_wh`: Netzstrom im Akku vor dem Schritt. Node `stepGridShare`
/// (Zählweise 2, M36: der mitgeführte Inhalt wird mit der Lesung über ein Band abgeglichen statt neu gesetzt).
pub fn step(grid_wh: Option<f64>, p: &StepInput) -> StepOutput {
    let h = jmax(0.0, or_zero(p.dt_ms)) / 3_600_000.0;
    let soc = finite(p.soc_pct);
    let cap = finite(p.capacity_wh);
    let known = matches!((soc, cap), (Some(_), Some(c)) if c > 0.0);
    let (soc, cap_k) = (soc.unwrap_or(0.0), cap.unwrap_or(0.0));
    // M10: nutzbar ist nur der Inhalt ÜBER dem wirksamen Entlade-Boden.
    let floor = jmax(0.0, finite(p.floor_pct).unwrap_or(0.0));
    let above_floor_pct = known.then(|| jmax(0.0, jmin(100.0, soc) - floor));
    let stored_wh = above_floor_pct.map(|a| a / 100.0 * cap_k);
    let mut g = jmax(0.0, or_zero(grid_wh));
    let in_wh = pos(p.grid_to_battery_w) * h + pos(p.extra_in_wh);
    // Ohne sicheren Ladestand oder Kapazität nimmt Entladung nichts weg (Sperre im Zweifel an).
    let gated = |w: Option<f64>| if known { pos(w) * h } else { 0.0 };
    let (home_wh, export_wh, charge_wh) = (gated(p.battery_to_home_w), gated(p.battery_to_grid_w), gated(p.battery_charge_w));
    let max_content_wh = known.then(|| jmax(0.0, 100.0 - floor) / 100.0 * cap_k);
    // M36: Lesung zeigt den Stand NACH dem Schritt → minus Laden, plus Entladung dieses Schritts.
    let measured_before_wh = stored_wh.map(|s| s - charge_wh + home_wh + export_wh);
    let carried = if known { p.content_carry.and_then(|c| finite(c.content_wh)) } else { None };
    let mut content_before_raw_wh = measured_before_wh;
    // `contentCarry.storedWh === storedWh` (nur echte Zahlen können gleich sein)
    let reading_unchanged = carried.is_some() && p.content_carry.is_some_and(|c| c.stored_wh.is_some() && c.stored_wh == stored_wh);
    let step_moved_wh = charge_wh + home_wh + export_wh;
    let moved_since_change_wh =
        if reading_unchanged { jmax(0.0, or_zero(p.content_carry.and_then(|c| c.moved_since_change_wh))) + step_moved_wh } else { 0.0 };
    if let (Some(c), Some(m)) = (carried, measured_before_wh) {
        let diff = m - c;
        let band =
            jmax(CONTENT_BAND_MIN_WH, CONTENT_BAND_PCT / 100.0 * cap_k) + if reading_unchanged { moved_since_change_wh } else { 0.0 };
        if diff.abs() <= band {
            content_before_raw_wh = Some(c);
        } else if diff.abs() <= CONTENT_REANCHOR_PCT / 100.0 * cap_k {
            let k = jmin(1.0, jmax(0.0, or_zero(p.dt_ms)) / CONTENT_PULL_MS);
            content_before_raw_wh = Some(c + js_sign(diff) * (diff.abs() - band) * k);
        }
    }
    // Am Boden ist der nutzbare Inhalt 0 – unabhängig vom mitgeführten Wert (M10/M21).
    let at_floor = above_floor_pct.is_some_and(|a| a <= 0.0);
    let content_before_wh = match (max_content_wh, content_before_raw_wh) {
        (Some(_), _) if at_floor => Some(0.0),
        (Some(m), Some(raw)) => Some(jmax(0.0, jmin(m, raw))),
        _ => None,
    };
    let pv_before_wh = content_before_wh.map_or(0.0, |c| jmax(0.0, c - g));
    // 1. Akku→Haus: Netzstrom zuerst ins Haus, 1:1.
    let to_home_wh = jmin(g, home_wh);
    let pv_after_home_wh = jmax(0.0, pv_before_wh - (home_wh - to_home_wh));
    // 2. Akku→Netz: zuerst der PV-Teil, Netzstrom erst danach.
    let export_from_pv_wh = jmin(pv_after_home_wh, export_wh);
    let to_grid_wh = jmin(g - to_home_wh, export_wh - export_from_pv_wh);
    let mut content_wh = match (content_before_wh, max_content_wh) {
        (Some(c), Some(m)) => Some(jmax(0.0, jmin(m, c + charge_wh - home_wh - export_wh))),
        _ => None,
    };
    g = g - to_home_wh - to_grid_wh + in_wh;
    // M21/M36: nie mehr Netzstrom als der abgeglichene Inhalt über dem Boden (am Boden 0); Überschuss ist Verlust,
    // auch im mitgeführten Inhalt.
    let mut cap_loss_wh = 0.0;
    let cap_ref_wh = if known { if at_floor { Some(0.0) } else { content_wh } } else { None };
    if let Some(r) = cap_ref_wh
        && g > r
    {
        cap_loss_wh = g - r;
        g = r;
        content_wh = content_wh.map(|c| jmax(g, c - cap_loss_wh));
    }
    let mut loss_wh = cap_loss_wh;
    // Nie mehr Netzstrom als der ganze Akku fasst – auch ohne Ladestand.
    if let Some(c) = cap
        && c > 0.0
        && g > c
    {
        loss_wh += g - c;
        g = c;
    }
    let share = stored_wh.map(|s| {
        if g <= 0.0 {
            0.0
        } else if s > 0.0 {
            jmin(1.0, g / s)
        } else {
            1.0
        }
    });
    StepOutput {
        grid_wh: g,
        in_wh,
        to_home_wh,
        to_grid_wh,
        loss_wh,
        cap_loss_wh,
        share,
        stored_wh,
        content_wh,
        moved_since_change_wh: known.then_some(moved_since_change_wh),
    }
}

/// Höchste erlaubte Einspeisung (W, ≥ 0) während der Sperre: Live-PV-Überschuss (AC-PV + DC-PV × 0,92 − Hauslast)
/// minus Sicherheitsabstand, mindestens der Standard-Puffer (Betrag, höchstens 100 W). Unbekannte PV oder Last → nur
/// der Puffer. `buffer_w`/`margin_w` wie `Number(x) || 0`; Node-Vorgaben 0 bzw. [`EXPORT_MARGIN_W`].
/// Node `gridShareExportCapW`.
pub fn export_cap_w(pv_ac_w: Option<f64>, pv_dc_w: Option<f64>, load_w: Option<f64>, buffer_w: f64, margin_w: f64) -> f64 {
    let buffer = jmin(BUFFER_MAX_W, jmax(0.0, or_zero(Some(buffer_w)).abs()));
    let (Some(ac), Some(dc), Some(load)) = (finite(pv_ac_w), finite(pv_dc_w), finite(load_w)) else { return math_round(buffer) };
    let pv = jmax(0.0, ac) + jmax(0.0, dc) * DC_PV_AC_FACTOR;
    let surplus = pv - jmax(0.0, load) - jmax(0.0, or_zero(Some(margin_w)));
    math_round(jmax(jmax(buffer, surplus), 0.0))
}

/// Ein Messwert im Fenster des Rauschfilters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InflowSample {
    /// Ende des Messintervalls (ms)
    pub end_ms: f64,
    pub dt_ms: f64,
    /// Netz→Akku (W, ≥ 0)
    pub w: f64,
    /// schon gebucht (oder verworfen)
    pub booked: bool,
}

impl InflowSample {
    fn wh(&self) -> f64 {
        self.w * self.dt_ms / 3_600_000.0
    }
}

/// Zustand des Rauschfilters (Node `{samples}`), nur im Speicher: ein Neustart mitten in den ersten Sekunden einer
/// Ladung verliert höchstens diese.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InflowFilter {
    pub samples: Vec<InflowSample>,
}

/// Eingänge des Rauschfilters. Vorgaben wie Node: `min_w` 150 W, Fenster 30 s, davon mindestens ein Drittel ab `min_w`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InflowInput {
    pub now_ms: f64,
    /// `Number(x)`; `None` = `null`/`undefined`
    pub dt_ms: Option<f64>,
    pub inflow_w: Option<f64>,
    pub min_w: f64,
    pub window_ms: f64,
    pub min_above_ms: f64,
}

impl InflowInput {
    pub fn new(now_ms: f64, dt_ms: f64, inflow_w: f64) -> Self {
        InflowInput {
            now_ms,
            dt_ms: Some(dt_ms),
            inflow_w: Some(inflow_w),
            min_w: MIN_CHARGE_W,
            window_ms: MIN_CHARGE_MS,
            min_above_ms: MIN_CHARGE_MS / 3.0,
        }
    }
}

/// Ergebnis des Rauschfilters.
#[derive(Debug, Clone, PartialEq)]
pub struct InflowOutput {
    pub filter: InflowFilter,
    /// jetzt als echte Netzladung gebucht (Wh)
    pub in_wh: f64,
    /// verworfen (Rauschen, kurze Regelvorgänge, Anlauf unter `min_w`)
    pub dropped_wh: f64,
    pub active: bool,
}

/// Regelrauschen von echter Netzladung trennen – gleitendes Fenster. Netzladung liegt an, solange im Fenster der
/// Mittelwert mindestens `min_w` beträgt **und** mindestens `min_above_ms` lang ein Wert ab `min_w` anlag. Dann wird
/// alles noch nicht Gebuchte im Fenster ab dem ersten Wert ab `min_w` gebucht, danach jeder neue Wert; sonst werden
/// neue Werte nur vorgemerkt, und was ungebucht aus dem Fenster fällt, ist verworfen. Node `filterGridInflow`.
pub fn filter_grid_inflow(filter: Option<&InflowFilter>, p: &InflowInput) -> InflowOutput {
    let mut samples = filter.map(|f| f.samples.clone()).unwrap_or_default();
    let dt = jmax(0.0, or_zero(p.dt_ms));
    if dt > 0.0 {
        samples.push(InflowSample { end_ms: p.now_ms, dt_ms: dt, w: pos(p.inflow_w), booked: false });
    }
    let from_ms = p.now_ms - p.window_ms;
    let mut dropped_wh = 0.0;
    // `while (samples[0].endMs <= fromMs) samples.shift()`
    let gone = samples.iter().take_while(|s| s.end_ms <= from_ms).count();
    for s in samples.drain(..gone) {
        if !s.booked {
            dropped_wh += s.wh();
        }
    }
    let (mut energy_ws, mut above_ms) = (0.0, 0.0);
    for s in &samples {
        let overlap_ms = jmin(s.dt_ms, s.end_ms - from_ms);
        energy_ws += s.w * overlap_ms / 1000.0;
        if s.w >= p.min_w {
            above_ms += overlap_ms;
        }
    }
    let active = energy_ws * 1000.0 / p.window_ms >= p.min_w && above_ms >= p.min_above_ms;
    let mut in_wh = 0.0;
    if active {
        // Beim Anlaufen erst ab dem ersten Wert ab min_w buchen; ein schon gebuchter Wert heißt: die Ladung läuft weiter.
        let mut started = false;
        for s in &mut samples {
            if s.booked {
                started = true;
                continue;
            }
            s.booked = true;
            if !started && s.w < p.min_w {
                dropped_wh += s.wh();
                continue;
            }
            started = true;
            in_wh += s.wh();
        }
    }
    InflowOutput { filter: InflowFilter { samples }, in_wh, dropped_wh, active }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(g: f64, soc: f64, cap: f64) -> impl Fn(StepInput) -> StepOutput {
        move |mut p| {
            p.soc_pct = Some(soc);
            p.capacity_wh = Some(cap);
            step(Some(g), &p)
        }
    }

    const HOUR: Option<f64> = Some(3_600_000.0);

    // Node test/grid-share-netzstrom-zuerst.test.js „Akku→Haus senkt den Netzstrom 1:1: 3 kWh Netzstrom im
    // 30-kWh-Akku, 3 kWh ins Haus → 0“ und „… über den Netzstrom hinaus: abgebucht wird höchstens, was drin ist“.
    #[test]
    fn netzstrom_zuerst_ins_haus() {
        let s = known(3000.0, 50.0, 30000.0);
        let r = s(StepInput { dt_ms: HOUR, battery_to_home_w: Some(3000.0), ..Default::default() });
        assert_eq!((r.grid_wh, r.to_home_wh, r.to_grid_wh), (0.0, 3000.0, 0.0));
        let r = s(StepInput { dt_ms: HOUR, battery_to_home_w: Some(5000.0), ..Default::default() });
        assert_eq!((r.grid_wh, r.to_home_wh), (0.0, 3000.0));
    }

    // „Haus und Netz im selben Schritt: das Haus nimmt den Netzstrom, das Netz den PV-Teil“.
    #[test]
    fn haus_nimmt_netzstrom_netz_den_pv_teil() {
        let r = known(1000.0, 50.0, 10000.0)(StepInput {
            dt_ms: HOUR,
            battery_to_home_w: Some(1000.0),
            battery_to_grid_w: Some(2000.0),
            ..Default::default()
        });
        assert_eq!((r.to_home_wh, r.to_grid_wh, r.grid_wh), (1000.0, 0.0, 0.0));
    }

    // „ohne Ladestand oder ohne Kapazität bucht Entladen weiterhin nichts ab (Sperre im Zweifel an)“.
    #[test]
    fn ohne_ladestand_keine_abbuchung() {
        let p = StepInput { dt_ms: HOUR, battery_to_home_w: Some(3000.0), capacity_wh: Some(30000.0), ..Default::default() };
        let r = step(Some(3000.0), &p);
        assert_eq!((r.grid_wh, r.share, r.stored_wh), (3000.0, None, None));
    }

    // M21 „gekappt wird sofort auf den Inhalt über dem Boden, der Überschuss ist Verlust“.
    #[test]
    fn kappung_am_inhalt_ueber_dem_boden() {
        let r = known(926.0, 12.0, 10000.0)(StepInput { dt_ms: Some(5000.0), floor_pct: Some(5.0), ..Default::default() });
        assert!((r.grid_wh - 700.0).abs() < 1e-9 && (r.cap_loss_wh - 226.0).abs() < 1e-9, "{r:?}");
        assert_eq!(r.share, Some(1.0));
    }

    // Nur ein Vektor trifft `gridShareBatteryUncertain` direkt (der Rest läuft über den Tracker): jeder Grund einzeln,
    // Frist höchstens 90 s, MQTT-Empfangszeit mit eigener 90-s-Frist, fehlender Stempel ist kein Grund.
    #[test]
    fn unsichere_akkuwerte_je_grund() {
        let now = 1_000_000.0;
        let t = |j: serde_json::Value| BatteryTelemetry::from_json(Some(&j));
        let names = |r: Vec<Uncertain>| r.into_iter().map(Uncertain::as_str).collect::<Vec<_>>();
        assert!(battery_uncertain(&t(serde_json::json!({})), now, 20_000.0).is_empty(), "nie gelesen = kein Grund");
        let all = t(serde_json::json!({
            "freezeSuspect": {"active": true}, "sourceMismatch": {"active": true},
            "errors": {"batteryPowerW": "timeout", "soc": 0},
            "fieldUpdatedAt": {"batteryPowerW": now - 30_000.0, "soc": now - 10_000.0},
        }));
        assert_eq!(
            names(battery_uncertain(&all, now, 20_000.0)),
            ["telemetry_frozen", "source_mismatch", "battery_power_error", "battery_power_stale"]
        );
        let frisch = t(serde_json::json!({"fieldUpdatedAt": {"soc": now - 100_000.0}}));
        assert_eq!(names(battery_uncertain(&frisch, now, 600_000.0)), ["soc_stale"], "Frist der Config höchstens 90 s");
        assert_eq!(names(battery_uncertain(&frisch, now, f64::NAN)), ["soc_stale"], "ungültige Frist → 90 s");
        let mqtt = t(serde_json::json!({"fieldUpdatedAt": {"soc": now}, "fieldSourceAt": {"soc": now - 91_000.0}}));
        assert_eq!(names(battery_uncertain(&mqtt, now, 20_000.0)), ["soc_stale"], "alter Wert aus dem MQTT-Cache");
        assert!(Uncertain::SocStale.soc_unusable() && !Uncertain::BatteryPowerStale.soc_unusable());
    }

    #[test]
    fn exportdeckel() {
        assert_eq!(export_cap_w(Some(6000.0), Some(0.0), Some(1000.0), -100.0, EXPORT_MARGIN_W), 4900.0);
        assert_eq!(export_cap_w(None, Some(3000.0), Some(500.0), 100.0, EXPORT_MARGIN_W), 100.0, "unbekannte PV → Puffer");
        assert_eq!(export_cap_w(Some(0.0), Some(15000.0), Some(1000.0), 100.0, EXPORT_MARGIN_W), 12700.0, "DC × 0,92");
        assert_eq!(export_cap_w(Some(0.0), Some(0.0), Some(1000.0), 2000.0, EXPORT_MARGIN_W), 100.0, "Puffer höchstens 100 W");
    }
}
