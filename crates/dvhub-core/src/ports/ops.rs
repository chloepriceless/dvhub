//! Ports `Notifier`, `LicenseView`, `AlertPush`, `RequestTracker`, `OpsControl` (`dvhub-ops` → alle).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Severity;

/// Eine Meldung (Node `services/notifications/*`: ntfy, Pushover, Telegram, Uptime Kuma).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    /// Auslöser-Kennung (`emergency_stop`, `telemetry_freeze`, …) – Drosselung je Kennung.
    pub trigger: String,
    pub title: String,
    pub message: String,
    pub severity: Severity,
    pub detail: Value,
}

#[async_trait]
pub trait Notifier: Send + Sync {
    /// Senden (gedrosselt); Fehler nur protokollieren, nie an den Aufrufer.
    async fn notify(&self, n: Notification);
}

pub struct NoNotifier;

#[async_trait]
impl Notifier for NoNotifier {
    async fn notify(&self, _n: Notification) {}
}

/// Lizenz-Stand (Node `license-service.js` `getStatus`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LicenseStatus {
    pub pro: bool,
    /// Stufe (`free`, `pro`, `nfr`, …).
    pub tier: Option<String>,
    /// kWp-Grenze der Stufe (zählt nur volle kWp).
    pub kwp_limit: Option<u32>,
    pub valid_until_ms: Option<i64>,
    /// Pro-Merkmale, die zusätzlich freigeschaltet sind.
    pub features: Vec<String>,
}

pub trait LicenseView: Send + Sync {
    fn status(&self) -> LicenseStatus;
    /// Node `requirePro(req, res, FEAT)`: Pro oder Merkmal einzeln freigeschaltet.
    fn require_pro(&self, feature: &str) -> bool {
        let s = self.status();
        s.pro || s.features.iter().any(|f| f == feature)
    }
    /// Node `licenseService.getState()` → `(max_kwp, system_kwp)` für den Hinweis „Anlage über dem Tarif“; `None` = unbekannt.
    fn kwp(&self) -> Option<(f64, f64)> {
        None
    }
    /// Node `requirePro`: Körper der 403-Antwort, `None` = erlaubt. `dvhub-ops` nennt den Grund
    /// (`license_unverified_offline`, Bindung, `capacity_exceeded` + `maxKwp`/`systemKwp`, `plant_exceeds_license` +
    /// `observedPeakW`) und setzt unbekannte Merkmale auf `unknown`. Vorgabe: `{ error: "pro_required", feature }`.
    fn pro_denied_body(&self, feature: &str) -> Option<Value> {
        if self.require_pro(feature) { None } else { Some(serde_json::json!({ "error": "pro_required", "feature": feature })) }
    }
    /// Node `licenseService.getBindingNotice()` für `/api/status.licenseBinding` (`dvhub-api`); `null` = kein Hinweis.
    fn binding_notice(&self) -> Value {
        Value::Null
    }
    /// Nachweis für den EOS-Rechendienst (`dvhub-optimizer`) `(Lizenzschlüssel, Maschinen-Fingerabdruck)` – nie über HTTP
    /// ausgeben. `None` = keine aktive Lizenz.
    fn remote_proof(&self) -> Option<(String, String)> {
        None
    }
    /// Node `licenseService.updatePlantExceedsLicense(observedPeakW)` (Tagesjob `dvhub-history`/`dvhub-store`) → Stand in Node-Form;
    /// `null` = kein Lizenzdienst.
    fn update_plant_exceeds(&self, _observed_peak_w: f64) -> Value {
        Value::Null
    }
    /// Node `licenseService.onProActiveChange(cb)`: Rückruf bei jedem Wechsel „Pro aktiv“ (`dvhub-iface` DV-Server, `dvhub-optimizer` EOS).
    /// Vorgabe: nie gerufen.
    fn on_pro_active_change(&self, _cb: ProActiveListener) {}
}

/// Rückruf für [`LicenseView::on_pro_active_change`] (`true` = Pro jetzt aktiv).
pub type ProActiveListener = std::sync::Arc<dyn Fn(bool) + Send + Sync>;

/// Uptime-Kuma-Alarm (Node `ctx.monitoringAlertPush(status, msg, { clears })`). `dvhub-ops` setzt den Puls ein (`dvhub_ops::monitoring::Heartbeat`), Wächter (`dvhub-watch`) und Benachrichtigungen rufen.
/// `status` = `up` | `down`, `opts` wie Node (z. B. `{ clears: "…" }`). Senden läuft im Hintergrund, nie blockierend.
pub trait AlertPush: Send + Sync {
    fn alert_push(&self, status: &str, msg: &str, opts: Option<Value>);
}

/// Leer: kein Uptime Kuma.
pub struct NoAlertPush;
impl AlertPush for NoAlertPush {
    fn alert_push(&self, _status: &str, _msg: &str, _opts: Option<Value>) {}
}

/// Laufende Anfragen merken (Node `memory-watch.js` `trackRequest(method, path)`). Die
/// HTTP-Kette ruft je Anfrage `track` und hält den Rückgabewert, bis der Handler geantwortet hat (Fallenlassen =
/// beendet). `dvhub-ops` setzt ein.
pub trait RequestTracker: Send + Sync {
    fn track(&self, _method: &str, _path: &str, _now_ms: i64) -> Option<Box<dyn std::any::Any + Send>> {
        None
    }
}

/// Leer: nichts merken.
pub struct NoRequestTracker;
impl RequestTracker for NoRequestTracker {}

/// Leer: keine Lizenz (Pro-Routen antworten 403 `pro_required`).
pub struct NoLicense;

impl LicenseView for NoLicense {
    fn status(&self) -> LicenseStatus {
        LicenseStatus::default()
    }
}

/// Betriebs-Rückfragen an `dvhub-ops`.
pub trait OpsControl: Send + Sync {
    /// Node `ctx.scheduleServiceRestart()`: Dienst nach der laufenden Antwort neu starten (z. B. nach
    /// Timescale-Anhebung). Vorgabe: nur ins Protokoll (`service_restart_requested`) – der Aufrufer meldet selbst.
    fn request_service_restart(&self, _reason: &str) {}
    /// Node `ctx.installerPortalClient?.errorAckId()`: vom Portal quittierte Fehler (Log-Aufbewahrung verdichtet sie
    /// früher). `None` = kein Portal.
    fn error_ack_id(&self) -> Option<String> {
        None
    }
}

/// Leer: kein Neustart-Weg, kein Portal.
pub struct NoOpsControl;
impl OpsControl for NoOpsControl {}

/// Kompakt-Status fürs Installateur-Portal (Node `buildCompactStatus(ctx, now)`, `installer-portal-client.js`): die
/// Umsetzung liegt in dvhub-mobile (dieselbe Funktion wie für die App), `dvhub-ops` nutzt sie über diesen Port.
pub trait PortalCompactStatus: Send + Sync {
    /// `None` = nicht verfügbar (Node: kein Status im Poll).
    fn compact_status(&self) -> Option<Value> {
        None
    }
}

/// Leer: kein Kompakt-Status.
pub struct NoPortalCompactStatus;
impl PortalCompactStatus for NoPortalCompactStatus {}

/// Tages-/Monats-Zusammenfassung der Historie für den Tagesbericht ans Portal (Node `ctx.historyApi.getSummary({ view,
/// date })`): `dvhub-history` setzt ein, `dvhub-ops` liest.
#[async_trait]
pub trait HistorySummaryRead: Send + Sync {
    /// Der Körper der Antwort (`{ kpis, … }`) bei Status 200, sonst `None` (Node: ohne `kpis` kein Bericht).
    async fn summary(&self, _view: &str, _date: &str) -> Option<Value> {
        None
    }
}

/// Leer: keine Historie (Node ohne `historyApi`: `dayReport` null).
pub struct NoHistorySummaryRead;
impl HistorySummaryRead for NoHistorySummaryRead {}

/// Übersicht `/api/integrations/status` als Wert (Node `integrationsStatusPayload`): `dvhub-api` (über
/// `serve`) setzt ein, `dvhub-mobile` baut daraus die Positivliste der App, ohne Loopback-Anfrage. `None` = nicht verfügbar.
pub trait IntegrationsStatus: Send + Sync {
    fn payload(&self) -> Option<Value> {
        None
    }
}

/// Leer: keine Übersicht.
pub struct NoIntegrationsStatus;
impl IntegrationsStatus for NoIntegrationsStatus {}

/// Kennzahl `forecastAgeSeconds` setzen (`/metrics`; Node `services/forecast/index.js:449-459`,
/// `:455` Modell-Kette, `:457` `forecastAgeSeconds.set({ model: pvModelLabel }, Math.max(0, (Date.now() -
/// lastFetchAt) / 1000))`, Gauge-Deklaration `routes-api.js:235`): `dvhub-api` (über `serve`) setzt sie ein, der
/// Prognose-Dienst (`dvhub-forecast`) ruft bei JEDEM Bau einer Prognose-Antwort auf (`dvhub_forecast::forecast`,
/// `build_forecast_response`) mit dem Modell-Label aus `state.forecast.pv.model` und den Sekunden seit dem letzten
/// Abruf, damit der Gauge das echte, zwischen den Abrufen wachsende Alter meldet; ohne `lastFetchAt` keine Meldung.
pub trait ForecastAgeSink: Send + Sync {
    fn set(&self, model: &str, seconds: f64);
}

/// Leer: der Gauge bleibt bei 0 (Node bis zum ersten erfolgreichen Abruf).
pub struct NoForecastAgeSink;
impl ForecastAgeSink for NoForecastAgeSink {
    fn set(&self, _model: &str, _seconds: f64) {}
}

/// Kennzahlen des Poll-Takts für `/api/metrics` (Node `polling.js:1273,1307,1778`: `meterPollDurationSeconds.set`,
/// `meterPollErrorsTotal.inc`, `telemetryFreezeActive.set`): `dvhub-api` (über `serve`) setzt sie ein, der Poll-Dienst (`dvhub-read`) ruft
/// je Takt auf.
pub trait PollMetricsSink: Send + Sync {
    /// Dauer eines erfolgreichen Zählertakts in Sekunden.
    fn meter_poll_duration(&self, seconds: f64);
    /// Ein fehlgeschlagener Zählertakt.
    fn meter_poll_error(&self);
    /// Einfrier-Wächter: aktiv oder nicht (Zustand nach den Wächtern des Takts).
    fn telemetry_freeze_active(&self, active: bool);
}

/// Leer: die Kennzahlen bleiben bei ihren Anfangswerten.
pub struct NoPollMetricsSink;
impl PollMetricsSink for NoPollMetricsSink {
    fn meter_poll_duration(&self, _seconds: f64) {}
    fn meter_poll_error(&self) {}
    fn telemetry_freeze_active(&self, _active: bool) {}
}

/// Tatsächlich gebundener HTTP-Port von `dvhub serve`: kann von `httpPort` abweichen
/// (`--listen`, Prüfstand). `serve` setzt ihn vor dem Start der Dienste; `None` = noch nicht gebunden (Node-Rückfall:
/// `cfg.httpPort`).
#[derive(Clone, Default)]
pub struct ServeInfo {
    http_port: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl ServeInfo {
    pub fn set_http_port(&self, port: u16) {
        self.http_port.store(u32::from(port) | 0x1_0000, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn http_port(&self) -> Option<u16> {
        let v = self.http_port.load(std::sync::atomic::Ordering::SeqCst);
        (v & 0x1_0000 != 0).then(|| u16::try_from(v & 0xffff).unwrap_or_default())
    }
}

/// Proben der Integrations-Gesundheit melden (Node `healthTracker.recordSample(system, …)`, z. B. EPEX-Abruf): `dvhub-prices` meldet den Haken `EpexHooks::health` hierher, `dvhub-api` (über `serve`) setzt den Adapter auf
/// `dvhub_api::integrations_health::record_sample` ein. Nur System `"epex"` gemeldet (`dvhub-prices`).
pub trait IntegrationHealthSink: Send + Sync {
    /// Eine Probe: System (`"epex"`), Erfolg und Dauer in Millisekunden (Node `{ latencyMs, success }`).
    /// Vorgabe: nichts.
    fn record(&self, _system: &str, _ok: bool, _latency_ms: i64) {}
}

/// Leer: keine Gesundheits-Proben.
pub struct NoIntegrationHealthSink;
impl IntegrationHealthSink for NoIntegrationHealthSink {}

/// Modbus-Server lauscht (Node `server.js:1613` `ctx.onModbusListen`): `dvhub-iface` meldet nach jedem
/// `listen` den gewünschten und den tatsächlichen Port; `fallback = true` heißt Ersatzport. `dvhub-ops` (VPN-Manager) leitet
/// dann am Tunnel `requested_port → port` um bzw. nimmt die Umleitung heraus. Mehrere Hörer möglich.
pub trait ModbusListen: Send + Sync {
    fn on_listen(&self, requested_port: u16, port: u16, fallback: bool);
}

/// Lesesicht des DV-Modbus-Servers (Node `state.modbusListen`, `/api/integrations` `dv_modbus.listen`). `dvhub-iface` setzt sie beim Dienststart, `null` ohne Server bzw. vor dem ersten Lauschen.
pub trait ModbusListenView: Send + Sync {
    fn listen(&self) -> serde_json::Value {
        serde_json::Value::Null
    }
}

/// Leer: kein DV-Modbus-Server.
pub struct NoModbusListenView;
impl ModbusListenView for NoModbusListenView {}
