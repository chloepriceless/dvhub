//! Was die `dvhub-api`-Routen von anderen Paketen brauchen, ohne dass es dafür schon einen Port in `dvhub-core` gibt. Jede Methode steht für einen Node-Aufruf `ctx.<dienst>?.<methode>?.()`; die Vorgabe-Umsetzung
//! liefert genau das, was Node liefert, wenn der Dienst fehlt (`?? null`, `?? false`, `|| 0` …) – also das
//! Verhalten einer Anlage, auf der der Dienst aus ist. `dvhub` setzt beim Verdrahten die Umsetzung der Fach-Pakete ein
//! ([`set_service_hooks`]).

use serde_json::Value;
use std::sync::{Arc, OnceLock, RwLock};

/// Ergebnis einer Aktion eines fremden Dienstes (Node: `{ ok, … }`-Objekt bzw. geworfener Fehler).
pub type HookResult = Result<Value, String>;

/// Fehlertext, wenn der MQTT-Hub fehlt (`mqtt_action` → 503 `mqtt_hub_unavailable`).
pub const MQTT_HUB_UNAVAILABLE: &str = "mqtt_hub_unavailable";
/// Fehlertext, wenn eine benannte Aktion nicht verdrahtet ist (Node: `typeof ctx.<fn> !== 'function'`).
pub const NOT_AVAILABLE: &str = "not_available";

#[async_trait::async_trait]
pub trait ServiceHooks: Send + Sync {
    // ── Status (/api/status) ──────────────────────────────────────────────────────────────────────────────────
    /// `dvhub-iface` `ctx.expireLeaseIfNeeded()` vor jeder Status-Antwort.
    fn expire_lease_if_needed(&self) {}

    /// `dvhub-ops` `ctx.supportTunnel?.recordAction?.(entry)` (Liste für den Kunden, Benachrichtigung).
    fn support_tunnel_record_action(&self, _entry: &Value) {}

    /// `dvhub-ops` `ctx.supportTunnel?.liteStatus?.()` – für `/api/status` das Feld `supportTunnel` (Node
    /// `routes-api.js:2772`): `{ open, expiresAt, ttlRemainingSec, expiringSoon, recentChanges }`;
    /// `None` = kein Tunnel-Dienst.
    fn support_tunnel_lite_status(&self) -> Option<Value> {
        None
    }

    /// `dvhub-api` Node `routes-api.js:2804` `buildVictronAlarmsPayload(payload.victron?.alarms, now,
    /// cfg.victron?.alarms?.pollIntervalMs)`: das Feld `victronAlarms` für `/api/status`, je Anfrage berechnet;
    /// `None` = kein Haken → der Wert der Scheibe (`Slice::VictronAlarms`) bleibt stehen.
    fn victron_alarms_payload(&self, _state: Option<&Value>, _now_ms: i64, _poll_interval_ms: Option<&Value>) -> Option<Value> {
        None
    }

    // ── Integrationen ────────────────────────────────────────────────────────────────────────────────────────
    /// `dvhub-read` `ctx.mqttHub?.connected ?? false`.
    fn mqtt_connected(&self) -> bool {
        false
    }
    /// `dvhub-read` `ctx.mqttPublisher?.topicCount ?? 0`.
    fn mqtt_topic_count(&self) -> f64 {
        0.0
    }
    /// `dvhub-read` Themen-Beobachter: `{ topics: [...], observedSince }`, `None` = Beobachter fehlt.
    fn mqtt_topics(&self) -> Option<Value> {
        None
    }
    /// `dvhub-read` MQTT-Hub: `{ status: hub.getStatus(), log: hub.getLog(limit) }`, `None` = kein Hub.
    fn mqtt_status(&self, _limit: usize) -> Option<Value> {
        None
    }
    /// `dvhub-read` MQTT-Hub-Aktionen `connect`/`disconnect`/`restart` → `{ ok, reason }`; [`MQTT_HUB_UNAVAILABLE`] = kein Hub,
    /// sonst Fehlertext = geworfener Fehler.
    async fn mqtt_action(&self, _action: &str, _body: &Value) -> HookResult {
        Err(MQTT_HUB_UNAVAILABLE.into())
    }
    /// `dvhub-ev` TeslaMate-Dienst: `{ state, lastUpdateAt, subscriptionTopic }`, `None` = Dienst fehlt.
    fn teslamate(&self) -> Option<Value> {
        None
    }
    /// Node `ctx.healthTracker?.snapshot?.()`.
    fn health_snapshot(&self) -> Option<Value> {
        None
    }
    /// `dvhub-prices` `ctx.priceOutlook?.current?.()`.
    fn price_outlook_current(&self) -> Option<Value> {
        None
    }
    /// `dvhub-devices` `ctx.evccIntegration?.getStatus?.()`.
    fn evcc_status(&self) -> Option<Value> {
        None
    }
    /// `dvhub-forecast` `ctx.forecastService?.buildForecastResponse?.()` (Home-Assistant/Loxone-Ausgabe).
    async fn forecast_response(&self) -> HookResult {
        Ok(Value::Null)
    }
    /// `dvhub-read` `ctx.buildSystemDiscoveryPayload({ query })`.
    async fn system_discovery(&self, _query: &Value) -> HookResult {
        Ok(serde_json::json!({ "ok": false, "error": "discovery_unavailable" }))
    }
    /// `dvhub-store` `ctx.telemetryStore?.listControlEvents({ limit, eventType })`; `None` = kein Speicher.
    async fn list_control_events(&self, _limit: usize, _event_type: Option<&str>) -> Option<Result<Vec<Value>, String>> {
        None
    }
    /// `dvhub-read` Transport (`ctx.transport`): `{ type, schema, brokerMode, staleMaxAgeMs, inputStatus }`; `None` = keiner.
    fn transport(&self) -> Option<Value> {
        None
    }
    /// `dvhub-read` `ctx.transport.ingest(input, value, now)` (HTTP-Push-Eingang); `false` = nicht übernommen.
    fn transport_ingest(&self, _input: &str, _value: f64, _now_ms: i64) -> bool {
        false
    }
    /// Tor-Abholung (Node `pickup.handOut()` + `dvSignal` + `scheduleActive` + `flat`, `services/gate/pickup.js`):
    /// `{ suspended, gridLimitSuspended, dvSignalSuspended, control, gridLimit, flat, scheduleActive, dv }`.
    /// `None` = Abholsenke fehlt → es geht nichts hinaus (`gate_error`, fail-closed).
    fn pickup(&self, _now_ms: i64) -> Option<Value> {
        None
    }
    /// `dvhub-optimizer` `ctx.optimizerService?.getStatus?.()`.
    fn optimizer_status(&self) -> Option<Value> {
        None
    }
    /// Beliebiger Lese-Zugriff `name` (Node `ctx.<name>?.…`) für seltene Felder; `None` = Dienst fehlt.
    fn lookup(&self, _name: &str) -> Option<Value> {
        None
    }
    /// Beliebige Aktion `name` eines fremden Dienstes (Node `await ctx.<dienst>.<aktion>(…)`).
    /// Bekannte Namen (`dvhub-api`): `mqtt.clearHaDiscovery`, `mqtt.republishHaDiscovery` (→ Anzahl), `integrations.evcc_extras`,
    /// `ev.parseDeparturePatch`. Nicht verdrahtet → [`NOT_AVAILABLE`].
    async fn action(&self, _name: &str, _args: &Value) -> HookResult {
        Err(NOT_AVAILABLE.into())
    }
}

/// Vorgabe: alle Dienste fehlen.
pub struct NoServices;

impl ServiceHooks for NoServices {}

fn slot() -> &'static RwLock<Arc<dyn ServiceHooks>> {
    static S: OnceLock<RwLock<Arc<dyn ServiceHooks>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(Arc::new(NoServices)))
}

/// Anbieter einsetzen bzw. ersetzen (beim Start; Tests).
pub fn set_service_hooks(h: Arc<dyn ServiceHooks>) {
    *slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = h;
}

/// Der eingesetzte Anbieter.
pub fn services() -> Arc<dyn ServiceHooks> {
    slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}
