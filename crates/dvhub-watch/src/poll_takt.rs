//! Wächter im Poll-Takt: Einfrier-Wächter, Entlade-Wächter und Kreuzprobe als
//! [`PollCycleListener`] in `ctx.ports.poll_cycle` (Node `polling.js:1777/1781`, `mqtt-crosscheck.js` Vergleichstakt
//! @84694cce). Reihenfolge wie Node: Einfrieren → Entladen (liest `victron.freeze`) → Kreuzprobe.
//!
//! Der Port reicht `meter`/`victron` als Kopie **nach** dem Veröffentlichen. In Node ändern die Wächter dieselben
//! Felder vor dem Snapshot: `victron.freeze`, `victron.freezeSuspect`, zurückdatierte `victron.fieldUpdatedAt`,
//! `meter.ok`/`meter.error` (Einfrieren), `victron.setpointFollow` (Entladen), `victron.sourceMismatch` (Kreuzprobe).
//! Diese Änderungen sammelt [`Overlay`]; [`overlay`] liefert sie, bis der Poller (`dvhub-read`) sie übernimmt (Abweichung
//! P03-19). Erkennung, Protokoll, Steuer-Ereignis und Benachrichtigung laufen schon.
//!
//! Zeit: Wanduhr aus dem Takt, monoton ab dem Anlegen (`MonoMs`); Erzeuger-Marken schreibt `dvhub-read` nicht (P03-6) → wo
//! Node eine Marke nimmt, gilt die Wanduhr-Schätzung.

use crate::js::{self, MonoMs};
use crate::mqtt_crosscheck::{CrossCheck, CrossCheckClient, ModbusView, resolve_crosscheck_options};
use crate::setpoint_follow_watchdog::{CapTransport, MbRead, SetpointEnv, SetpointFollowWatchdog, TickTime, jnum};
use crate::telemetry_freeze_watchdog::{FreezeEnv, FreezeWatchdog, Stamp, Telemetry};
use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::ports::{ControlEvent, Notification, PollCycle, PollCycleListener, RegisterReadRequest, RegisterTarget};
use dvhub_core::state::Slice;
use dvhub_gate::sinks::BoxFut;
use serde_json::{Map, Value as J, json};
use std::sync::{Arc, Mutex, RwLock};

/// Namen der Einträge in `ctx.ports.poll_cycle`.
pub const FREEZE: &str = "p03.telemetryFreeze";
pub const SETPOINT: &str = "p03.setpointFollow";
pub const CROSSCHECK: &str = "p03.mqttCrossCheck";

/// Was die Wächter in einem Takt an `state.meter`/`state.victron` ändern (Schlüssel ersetzen die obersten Felder).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Overlay {
    pub meter: Map<String, J>,
    pub victron: Map<String, J>,
}

impl Overlay {
    /// Auf eine Kopie des Zustands legen (Node: die Wächter ändern `state` an Ort und Stelle).
    pub fn apply(&self, meter: &mut J, victron: &mut J) {
        if let Some(m) = meter.as_object_mut() {
            m.extend(self.meter.clone());
        }
        if let Some(v) = victron.as_object_mut() {
            v.extend(self.victron.clone());
        }
    }
}

#[derive(Default)]
struct Shared {
    /// Takt, zu dem `overlay` gehört.
    cycle: Option<std::time::Instant>,
    overlay: Overlay,
}

impl Shared {
    /// Neuer Takt → leeres Overlay (jeder Wächter setzt seine Felder in jedem Takt neu, wie Node).
    fn begin(&mut self, c: &PollCycle) {
        if self.cycle != Some(c.mono) {
            self.cycle = Some(c.mono);
            self.overlay = Overlay::default();
        }
    }
}

static SHARED: RwLock<Option<Arc<Mutex<Shared>>>> = RwLock::new(None);
static CROSS: RwLock<Option<Arc<CrossCheckHandle>>> = RwLock::new(None);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Felder, die die Wächter im letzten Takt gesetzt haben (leer, solange nichts eingetragen ist).
pub fn overlay() -> Overlay {
    SHARED.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().map(|s| lock(s).overlay.clone()).unwrap_or_default()
}

/// Kreuzprobe: Anschluss für den MQTT-Client (`dvhub-read`/`dvhub`).
pub fn crosscheck() -> Option<Arc<CrossCheckHandle>> {
    CROSS.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Alle drei Wächter eintragen (aus `FeedInCapService::start`).
pub fn install(ctx: &Ctx) {
    let shared = Arc::new(Mutex::new(Shared::default()));
    *SHARED.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(shared.clone());
    let mono = MonoMs::new(ctx.clock.as_ref());
    let l = &ctx.ports.poll_cycle;
    l.add(FREEZE, Arc::new(FreezeListener::new(ctx.clone(), shared.clone(), mono)));
    l.add(SETPOINT, Arc::new(SetpointListener::new(ctx.clone(), shared.clone(), mono)));
    let cross = Arc::new(CrossCheckHandle { ctx: ctx.clone(), cc: Mutex::new(CrossCheck::new()), mono, client: RwLock::new(None) });
    *CROSS.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cross.clone());
    l.add(CROSSCHECK, Arc::new(CrossCheckListener { cross, shared, last_compare: Mutex::new(None), told: Mutex::new(None) }));
}

/// Gemeinsame Seiteneffekte: Protokoll, Steuer-Ereignis, Benachrichtigung.
#[derive(Clone)]
pub struct CtxWatchEnv {
    pub ctx: Ctx,
}

use crate::betrieb::severity;

impl CtxWatchEnv {
    fn log(&self, event: &str, data: J, level: Option<&str>) {
        self.ctx.events.push(event, data, severity(level));
    }
    /// Node `telemetryStore.writeControlEvent({...})`.
    fn control(&self, ev: J) {
        let mut e = ev;
        e["tsMs"] = json!(self.ctx.clock.now_ms());
        if e.get("meta").is_none() {
            e["meta"] = json!({});
        }
        if let Ok(ce) = serde_json::from_value::<ControlEvent>(e) {
            self.ctx.ports.telemetry_sink.get().push_event(ce);
        }
    }
    /// Node `notify({ event, level, title, body })` → Benachrichtigungsdienst (`dvhub-ops`), ohne zu warten.
    fn notify_json(&self, msg: J) {
        let s = |k: &str| msg.get(k).and_then(J::as_str).unwrap_or_default().to_string();
        let n = Notification {
            trigger: s("event"),
            title: s("title"),
            message: s("body"),
            severity: severity(msg.get("level").and_then(J::as_str)),
            detail: msg.clone(),
        };
        let notifier = self.ctx.notify.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move { notifier.notify(n).await });
        }
    }
    /// Node `ctx.monitoringAlertPush?.(status, msg, opts)` → Port `AlertPush` (`dvhub-ops`, Uptime Kuma; sendet im Hintergrund).
    fn alert(&self, status: &str, msg: &str, opts: Option<J>) {
        self.ctx.ports.alert_push.get().alert_push(status, msg, opts);
    }
    fn transport(&self) -> String {
        let c = self.ctx.config.effective();
        js::path(&c, &["victron", "transport"]).and_then(J::as_str).unwrap_or("modbus").to_string()
    }
}

impl FreezeEnv for CtxWatchEnv {
    fn push_log(&self, event: &str, data: J, level: Option<&str>) {
        self.log(event, data, level);
    }
    fn control_event(&self, event: J) {
        self.control(event);
    }
    fn notify(&self, msg: J) {
        self.notify_json(msg);
    }
    fn alert_push(&self, status: &str, msg: &str, opts: Option<J>) {
        self.alert(status, msg, opts);
    }
    fn transport_type(&self) -> Option<String> {
        Some(self.transport())
    }
    /// Modbus-Sessions verwerfen (Node `transport.dropConnections()`): über den Port `RegisterRead` an die Sitzungen
    /// des Poll-Lese-Griffs (A-P05-29); `None` (kein Griff, MQTT) = Node „keine solche Funktion“, kein Versuch.
    fn drop_connections(&self) -> Option<Result<J, String>> {
        self.ctx.ports.register_read.get().drop_connections().map(|n| Ok(json!(n)))
    }
}

impl SetpointEnv for CtxWatchEnv {
    fn push_log(&self, event: &str, data: J, level: &str) {
        self.log(event, data, Some(level));
    }
    fn notify(&self, msg: J) {
        self.notify_json(msg);
    }
    fn alert_push(&self, status: &str, msg: &str, opts: Option<J>) {
        self.alert(status, msg, opts);
    }
}

impl crate::mqtt_crosscheck::CrossCheckEnv for CtxWatchEnv {
    fn push_log(&self, event: &str, data: J, level: Option<&str>) {
        self.log(event, data, level);
    }
    fn control_event(&self, event: J) {
        self.control(event);
    }
    fn notify(&self, msg: J) {
        self.notify_json(msg);
    }
    fn alert_push(&self, status: &str, msg: &str, opts: Option<J>) {
        self.alert(status, msg, opts);
    }
}

// ── Einfrier-Wächter ──

/// Sicht des Wächters aus `state.meter`/`state.victron` (Node-Form wie `dvhub-read` sie veröffentlicht).
pub fn telemetry_from(meter: &J, victron: &J) -> Telemetry {
    let stamps = victron.get("fieldUpdatedAt").and_then(J::as_object);
    Telemetry {
        meter_ok: meter.get("ok") == Some(&J::Bool(true)),
        meter_updated_at: jnum(meter.get("updatedAt")).unwrap_or(0.0),
        meter_error: meter.get("error").and_then(J::as_str).map(str::to_string),
        grid_total_w: jnum(meter.get("grid_total_w")),
        victron: victron.is_object(),
        soc: jnum(victron.get("soc")),
        battery_power_w: jnum(victron.get("batteryPowerW")),
        pv_total_w: jnum(victron.get("pvTotalW")),
        self_consumption_w: jnum(victron.get("selfConsumptionW")),
        field_updated_at: stamps
            .map(|m| m.iter().filter_map(|(k, v)| jnum(Some(v)).map(|w| (k.clone(), Stamp { wall: w, mono: None }))).collect())
            .unwrap_or_default(),
        freeze: None,
        freeze_suspect: None,
    }
}

/// Änderungen des Wächters an der Sicht → Overlay.
fn freeze_overlay(before: &Telemetry, t: &Telemetry, victron: &J, o: &mut Overlay) {
    if t.victron {
        o.victron.insert("freeze".into(), t.freeze.clone().unwrap_or(J::Null));
        o.victron.insert("freezeSuspect".into(), t.freeze_suspect.clone().unwrap_or(J::Null));
        if t.field_updated_at != before.field_updated_at {
            let mut m = victron.get("fieldUpdatedAt").and_then(J::as_object).cloned().unwrap_or_default();
            for (k, s) in &t.field_updated_at {
                m.insert(k.clone(), js::num(s.wall));
            }
            o.victron.insert("fieldUpdatedAt".into(), J::Object(m));
        }
    }
    if t.meter_ok != before.meter_ok || t.meter_error != before.meter_error {
        o.meter.insert("ok".into(), J::Bool(t.meter_ok));
        o.meter.insert("error".into(), t.meter_error.clone().map_or(J::Null, J::String));
    }
}

struct FreezeListener {
    env: CtxWatchEnv,
    wd: Mutex<FreezeWatchdog>,
    shared: Arc<Mutex<Shared>>,
    mono: MonoMs,
}

impl FreezeListener {
    fn new(ctx: Ctx, shared: Arc<Mutex<Shared>>, mono: MonoMs) -> Self {
        Self { env: CtxWatchEnv { ctx }, wd: Mutex::new(FreezeWatchdog::new()), shared, mono }
    }
}

#[async_trait]
impl PollCycleListener for FreezeListener {
    async fn after_poll(&self, c: &PollCycle) {
        let cfg = self.env.ctx.config.effective();
        let before = telemetry_from(&c.meter, &c.victron);
        let mut t = before.clone();
        // Der Wächter wirft nie; Node fängt trotzdem (`telemetry_freeze_watchdog_error`) – in Rust ohne Panik-Pfad.
        lock(&self.wd).tick(c.wall_ms as f64, self.mono.at(c.mono), &cfg, &self.env, &mut t);
        let mut s = lock(&self.shared);
        s.begin(c);
        freeze_overlay(&before, &t, &c.victron, &mut s.overlay);
    }
    /// Das gemeinsame Overlay aller drei Wächter dieses Takts (einer liefert es); der Poller legt
    /// es vor dem Veröffentlichen auf den Stand.
    fn state_patch(&self, c: &PollCycle) -> Option<dvhub_core::ports::StatePatch> {
        let s = lock(&self.shared);
        (s.cycle == Some(c.mono))
            .then(|| dvhub_core::ports::StatePatch { meter: s.overlay.meter.clone(), victron: s.overlay.victron.clone() })
    }
}

// ── Entlade-Wächter ──

/// Eigene Rücklesung 2704/2720 über den Lese-Port des Pollers (`ctx.ports.register_read`, `dvhub-read`).
pub struct PortCapTransport {
    pub ctx: Ctx,
}

fn port_err(e: dvhub_core::PortError) -> String {
    match e {
        dvhub_core::PortError::Other(m) => m,
        e => e.to_string(),
    }
}

impl CapTransport for PortCapTransport {
    fn is_mqtt(&self) -> bool {
        CtxWatchEnv { ctx: self.ctx.clone() }.transport() == "mqtt"
    }
    fn read_point<'a>(&'a self, point: &'a str) -> BoxFut<'a, Result<Option<J>, String>> {
        // Node `transport.readPoint(point).mqttValue` (setpoint-follow-watchdog.js:563): derselbe Weg wie die Entlade-
        // Begrenzung (`ps_entladen`), mit Altersprüfung und R/-Nachforderung des Transports.
        Box::pin(async move {
            let r = self.ctx.ports.mqtt_transport.get().read_point(point).await.map_err(port_err)?;
            Ok(Some(js::num(r.get("mqttValue").and_then(J::as_f64).unwrap_or(f64::NAN))))
        })
    }
    fn mb_request<'a>(&'a self, req: MbRead) -> BoxFut<'a, Result<Vec<f64>, String>> {
        Box::pin(async move {
            let host = req.host.as_str().map(str::to_string);
            let port = jnum(Some(&req.port)).map(|p| p as u16);
            let target = match (host, port) {
                (Some(host), Some(port)) => Some(RegisterTarget { host, port }),
                _ => None,
            };
            let r = RegisterReadRequest {
                target,
                fc: req.fc,
                address: req.address,
                quantity: req.quantity,
                unit_id: jnum(Some(&req.unit_id)).map(|u| u as u8),
                timeout_ms: jnum(Some(&req.timeout_ms)).map(|t| t as u64),
            };
            self.ctx.ports.register_read.get().read(r).await.map(|w| w.into_iter().map(f64::from).collect()).map_err(port_err)
        })
    }
}

/// Erzeuger-Marken `container["$mono"]` aus dem Poll-Takt (relativ zu `PollCycle.mono`, meist ≤ 0) in die Zählung der
/// Wächter umrechnen. `read` = Stand, wie ihn der Poller geliefert hat: hat ein Wächter den Stempel inzwischen geändert
/// (zurückdatiert), gehört die Marke nicht mehr dazu (Node `monoStampOf`).
fn rebase_marks(container: &mut J, read: &J, base: f64) {
    let Some(marks) = read.get("$mono").and_then(J::as_object) else { return };
    let kept: serde_json::Map<String, J> = marks
        .iter()
        .filter(|(k, _)| container.get(k.as_str()) == read.get(k.as_str()))
        .filter_map(|(k, rel)| Some((k.clone(), json!(base + rel.as_f64()?))))
        .collect();
    if let Some(o) = container.as_object_mut() {
        o.insert("$mono".into(), J::Object(kept));
    }
}

struct SetpointListener {
    env: CtxWatchEnv,
    wd: Arc<Mutex<SetpointFollowWatchdog>>,
    /// `victron.setpointFollow` bleibt in Node stehen, bis der Wächter ihn neu setzt.
    last: Mutex<Option<J>>,
    shared: Arc<Mutex<Shared>>,
    mono: MonoMs,
}

impl SetpointListener {
    fn new(ctx: Ctx, shared: Arc<Mutex<Shared>>, mono: MonoMs) -> Self {
        let transport: Arc<dyn CapTransport> = Arc::new(PortCapTransport { ctx: ctx.clone() });
        let wd = SetpointFollowWatchdog::new(Some(transport)).with_read_only(ctx.gate.is_read_only());
        Self { env: CtxWatchEnv { ctx }, wd: Arc::new(Mutex::new(wd)), last: Mutex::new(None), shared, mono }
    }
}

#[async_trait]
impl PollCycleListener for SetpointListener {
    async fn after_poll(&self, c: &PollCycle) {
        let ctx = &self.env.ctx;
        let cfg = ctx.config.effective();
        let (mut meter, mut victron) = (c.meter.clone(), c.victron.clone());
        {
            let mut s = lock(&self.shared);
            s.begin(c);
            s.overlay.apply(&mut meter, &mut victron);
        }
        let base = self.mono.at(c.mono);
        rebase_marks(&mut meter, &c.meter, base);
        for k in ["fieldUpdatedAt", "fieldSourceAt"] {
            if let (Some(now), Some(read)) = (victron.get_mut(k), c.victron.get(k)) {
                rebase_marks(now, read, base);
            }
        }
        let mut state = json!({
            "meter": meter, "victron": victron,
            "ctrl": (*ctx.state.get(Slice::Ctrl)).clone(), "schedule": (*ctx.state.get(Slice::Schedule)).clone(),
        });
        let (_, plan) = lock(&self.wd).tick(&mut state, &cfg, TickTime::live(c.wall_ms as f64, self.mono.at(c.mono)), &self.env);
        let mut last = lock(&self.last);
        if let Some(f) = state.get("victron").and_then(|v| v.get("setpointFollow")) {
            *last = Some(f.clone());
        }
        if let (Some(f), true) = (last.as_ref(), c.victron.is_object()) {
            lock(&self.shared).overlay.victron.insert("setpointFollow".into(), f.clone());
        }
        drop(last);
        if let Some(p) = plan {
            // Node: Promise nach dem Takt; das Ergebnis gilt ab dem nächsten (P03-7).
            let wd = self.wd.clone();
            tokio::spawn(async move {
                let d = p.run().await;
                lock(&wd).cap_read_done(d);
            });
        }
    }
}

// ── Kreuzprobe ──

/// Kreuzprobe mit Anschluss für den MQTT-Client: der Client meldet Verbindung, Nachrichten und Fehler, der
/// Poll-Takt vergleicht alle `compareMs`.
pub struct CrossCheckHandle {
    ctx: Ctx,
    cc: Mutex<CrossCheck>,
    mono: MonoMs,
    client: RwLock<Option<Arc<dyn CrossCheckClient>>>,
}

impl CrossCheckHandle {
    fn env(&self) -> CtxWatchEnv {
        CtxWatchEnv { ctx: self.ctx.clone() }
    }
    /// Verbunden: abonnieren, Keepalive (Node `client.on('connect')`).
    pub fn on_connect(&self, client: Arc<dyn CrossCheckClient>) {
        let o = resolve_crosscheck_options(&self.ctx.config.effective());
        lock(&self.cc).on_connect(&o, client.as_ref(), self.ctx.clock.now_ms() as f64, &self.env());
        *self.client.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(client);
    }
    /// Alle `keepaliveMs` (Node `setInterval(ka, keepaliveMs)`).
    pub fn keepalive(&self) {
        if let Some(c) = self.client.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            CrossCheck::keepalive(&resolve_crosscheck_options(&self.ctx.config.effective()), c.as_ref());
        }
    }
    pub fn on_message(&self, topic: &str, payload: &[u8], retain: bool) {
        let now = self.ctx.clock.now_ms() as f64;
        lock(&self.cc).on_message(topic, payload, retain, now, self.mono.now(self.ctx.clock.as_ref()));
    }
    pub fn on_error(&self, e: &str, stopping: bool) {
        lock(&self.cc).on_error(e, stopping, &self.env());
    }
    /// Node `getStatus()`.
    pub fn status(&self) -> J {
        let connected = self.client.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|c| c.connected());
        lock(&self.cc).status(&self.ctx.config.effective(), connected)
    }
}

/// Modbus-Seite aus dem Takt (Node `modbusSnapshot`): Alter aus `fieldUpdatedAt`/`meter.updatedAt` (Wanduhr).
pub fn modbus_view(meter: &J, victron: &J, now_ms: f64) -> ModbusView {
    let fu = victron.get("fieldUpdatedAt");
    let age = |stamp: Option<&J>| now_ms - jnum(stamp).unwrap_or(0.0);
    let field =
        |k: &str| jnum(victron.get(k)).map(|v| (v, fu.and_then(|f| f.get(k)).filter(|s| js::truthy(Some(s))).map(|s| age(Some(s)))));
    ModbusView {
        soc: field("soc"),
        battery_power_w: field("batteryPowerW"),
        grid_total_w: if meter.get("ok") == Some(&J::Bool(true)) {
            jnum(meter.get("grid_total_w")).map(|v| (v, Some(age(meter.get("updatedAt")))))
        } else {
            None
        },
    }
}

struct CrossCheckListener {
    cross: Arc<CrossCheckHandle>,
    shared: Arc<Mutex<Shared>>,
    last_compare: Mutex<Option<f64>>,
    /// Einmal gemeldet: `unconfigured` bzw. `unwired` (kein MQTT-Client).
    told: Mutex<Option<&'static str>>,
}

#[async_trait]
impl PollCycleListener for CrossCheckListener {
    async fn after_poll(&self, c: &PollCycle) {
        let h = &self.cross;
        let cfg = h.ctx.config.effective();
        let o = resolve_crosscheck_options(&cfg);
        if !o.enabled {
            *lock(&self.told) = None;
            return;
        }
        // Node `start()`: ohne Portal/Broker nur eine Meldung; ohne Client vergleicht Node nie (kein Takt).
        let wired = h.client.read().unwrap_or_else(std::sync::PoisonError::into_inner).is_some();
        let why = if o.portal_id.is_empty() || o.broker.is_empty() {
            Some("unconfigured")
        } else if !wired {
            Some("unwired")
        } else {
            None
        };
        if let Some(w) = why {
            let mut t = lock(&self.told);
            if *t != Some(w) {
                *t = Some(w);
                if w == "unconfigured" {
                    h.env().log(
                        "mqtt_crosscheck_unconfigured",
                        json!({ "broker": !o.broker.is_empty(), "portalId": !o.portal_id.is_empty() }),
                        Some("warn"),
                    );
                } else {
                    h.env().log("mqtt_crosscheck_unwired", json!({ "broker": o.broker }), Some("warn"));
                }
            }
            return;
        }
        let mono = h.mono.at(c.mono);
        let due = {
            let mut last = lock(&self.last_compare);
            let due = last.is_none_or(|l| mono - l >= o.compare_ms);
            if due {
                *last = Some(mono);
            }
            due
        };
        let (mut meter, mut victron) = (c.meter.clone(), c.victron.clone());
        lock(&self.shared).overlay.apply(&mut meter, &mut victron);
        let now = c.wall_ms as f64;
        let mut cc = lock(&h.cc);
        if due {
            cc.compare(&cfg, &modbus_view(&meter, &victron, now), now, Some(mono), &h.env());
        }
        // `victron.sourceMismatch` bleibt bis zum nächsten Vergleich stehen (Node: Feld am Zustand).
        if victron.is_object() {
            let sm = cc.source_mismatch.clone().unwrap_or(J::Null);
            let mut s = lock(&self.shared);
            s.begin(c);
            s.overlay.victron.insert("sourceMismatch".into(), sm);
        }
    }
}
