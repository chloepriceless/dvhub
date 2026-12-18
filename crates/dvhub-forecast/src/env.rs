//! Gemeinsame Umgebung der Prognose-Bausteine (Node `ctx`): Konfig lesen, Uhr, Ereignis-Protokoll.

use serde_json::Value;
use std::sync::Arc;

/// `ctx.getCfg()`.
pub type GetCfg = Arc<dyn Fn() -> Value + Send + Sync>;
/// `Date.now()`.
pub type Now = Arc<dyn Fn() -> i64 + Send + Sync>;
/// `pushLog(event, details, level)`; Stufe `info` (Node-Vorgabe), `warn`, `error`.
pub type Log = Arc<dyn Fn(&str, Value, &str) + Send + Sync>;
/// Port-Zugang (`ctx.ports.mqtt_tunnel`): der Wetter-Dienst holt sich den MQTT-Tunnel-Port je Aufruf frisch;
/// ohne Port (Tests, Leer-Umsetzung) liefert er [`dvhub_core::ports::NoMqttTunnel`].
pub type MqttTunnelGet = Arc<dyn Fn() -> Arc<dyn dvhub_core::ports::MqttTunnelPort> + Send + Sync>;

/// Umgebung, billig zu klonen.
#[derive(Clone)]
pub struct Env {
    pub get_cfg: GetCfg,
    pub now: Now,
    pub log: Log,
    pub mqtt_tunnel: MqttTunnelGet,
}

impl Env {
    pub fn cfg(&self) -> Value {
        (self.get_cfg)()
    }
    pub fn now(&self) -> i64 {
        (self.now)()
    }
    pub fn log(&self, event: &str, details: Value) {
        (self.log)(event, details, "info");
    }
    pub fn log_at(&self, event: &str, details: Value, level: &str) {
        (self.log)(event, details, level);
    }
    /// Der MQTT-Tunnel-Port (`dvhub-forecast` `mqtt_weather`); leerer Slot ⇒ Leer-Umsetzung (`kein MQTT-Tunnel`).
    pub fn mqtt_tunnel(&self) -> Arc<dyn dvhub_core::ports::MqttTunnelPort> {
        (self.mqtt_tunnel)()
    }
    /// Für Tests: feste Konfig, feste Uhr, Protokoll verworfen, kein MQTT-Tunnel.
    pub fn fixed(cfg: Value, now_ms: i64) -> Self {
        Self {
            get_cfg: Arc::new(move || cfg.clone()),
            now: Arc::new(move || now_ms),
            log: Arc::new(|_, _, _| {}),
            mqtt_tunnel: Arc::new(|| -> Arc<dyn dvhub_core::ports::MqttTunnelPort> { Arc::new(dvhub_core::ports::NoMqttTunnel) }),
        }
    }
    /// Aus dem Laufzeit-Kontext.
    pub fn from_ctx(ctx: &dvhub_core::Ctx) -> Self {
        let c1 = ctx.clone();
        let c2 = ctx.clone();
        let c3 = ctx.clone();
        let c4 = ctx.clone();
        Self {
            get_cfg: Arc::new(move || c1.config.current().effective_config.clone()),
            now: Arc::new(move || c2.clock.now_ms()),
            log: Arc::new(move |e, d, lvl| {
                let sev = match lvl {
                    "warn" => dvhub_core::Severity::Warn,
                    "error" => dvhub_core::Severity::Error,
                    // Node `pushLog` ohne Stufe: aus dem Ereignisnamen (`inferLogLevel`).
                    _ => infer_log_level(e),
                };
                c3.events.push(e, d, sev);
            }),
            mqtt_tunnel: Arc::new(move || c4.ports.mqtt_tunnel.get()),
        }
    }
}

/// `inferLogLevel(event)` (server-utils.js): Wortteile `error/failed/failure/crash/fatal` → error,
/// `warn/warning/stale/rejected/skipped/rollback` → warn, sonst info.
pub fn infer_log_level(event: &str) -> dvhub_core::Severity {
    let e = event.to_lowercase();
    let has = |words: &[&str]| e.split('_').any(|t| words.contains(&t));
    if has(&["error", "failed", "failure", "crash", "fatal"]) {
        dvhub_core::Severity::Error
    } else if has(&["warn", "warning", "stale", "rejected", "skipped", "rollback"]) {
        dvhub_core::Severity::Warn
    } else {
        dvhub_core::Severity::Info
    }
}

/// Datenbank, wenn eingerichtet (Node `ctx.db`).
pub type DbFn = Arc<dyn Fn() -> Option<Arc<dyn crate::sql::Sql>> + Send + Sync>;

/// Node `state.forecast` (Prognose-Zustand für Status, Optimierer und API), geteilt zwischen den Bausteinen.
pub type SharedState = Arc<std::sync::Mutex<Value>>;

/// Anfangszustand wie `createForecastService` (`pythonAvailable = true`: Node setzt es nur mit venv, 1.1 hat pvlib nativ eingebaut, A-P13-1).
pub fn initial_forecast_state(total_mb: u64) -> Value {
    serde_json::json!({
        "totalMB": total_mb,
        "pythonAvailable": true,
        "weather": { "lastFetchAt": null, "data": null, "error": null },
        "pv": { "lastFetchAt": null, "model": null, "data": null, "confidence": 0.3 },
        "load": { "lastFetchAt": null, "data": null, "confidence": 0.3 },
        "price": { "source": "epex", "data": null }
    })
}

/// Zustand sperren (vergiftet → weiter mit dem Inhalt).
pub fn lock(s: &SharedState) -> std::sync::MutexGuard<'_, Value> {
    s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `ctx.bumpForecastVersion()`.
pub type Bump = Arc<dyn Fn() + Send + Sync>;

/// Node-Zeitgeber: `setTimeout`/`setInterval` nehmen `Number(ms)`; außerhalb 1…2³¹−1 (oder NaN) gilt 1 ms.
pub fn node_delay_ms(v: Option<&Value>) -> u64 {
    let n = crate::js::number(v);
    if (1.0..=2_147_483_647.0).contains(&n) { n as u64 } else { 1 }
}

/// Eigene Schleife eines Bausteins (Node `setInterval` + `running`-Sperre): erster Lauf nach `period`, kein
/// Überlappen (die Schleife wartet den Lauf ab; ein in Node übersprungener Takt fällt hier einfach weg).
pub fn spawn_every<F, Fut>(period_ms: u64, mut f: F) -> tokio::task::JoinHandle<()>
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(async move {
        let period = std::time::Duration::from_millis(period_ms.max(1));
        let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            iv.tick().await;
            f().await;
        }
    })
}

/// Laufende Aufgaben eines Bausteins (für `close()`).
#[derive(Default)]
pub struct Tasks(std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>);

impl Tasks {
    pub fn push(&self, h: tokio::task::JoinHandle<()>) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(h);
    }
    pub fn close(&self) {
        for h in self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            h.abort();
        }
    }
}
