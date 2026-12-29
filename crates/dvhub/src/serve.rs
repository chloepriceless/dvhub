//! `dvhub serve` – das Gerüst von DVhub 1.1 (`dvhub`): Konfig laden, Kontext verdrahten, Dienste in Node-Reihenfolge
//! starten, HTTP-Server mit den Routen aller Pakete und der statischen Oberfläche, Signale, geordnetes Herunterfahren.
//!
//! Vorlage `server.js` @84694cce:
//! * Start: Dienste der Phasen `Store` … `Services` → HTTP-Server (`web.listen`) → `Listeners` … `Planning`
//!   ([`dvhub_core::service::Phase`]).
//! * Ende (`SIGTERM`/`SIGINT`, Node `gracefulShutdown`): Signal setzen → Halt → Release → Close (parallel) → Drain →
//!   Teardown, je Schritt 5 s; der HTTP-Server bedient bis zum Teardown und schließt als Letztes (Node `web.close()`
//!   in Schritt 3). Ein zweites Signal während des Herunterfahrens wird ignoriert (Node `if (shuttingDown) return`).
//! * Steuern wie Node (Christin 13.12.2026: „1.1 muss genauso funktionieren wie die aktuelle Version“): das Tor ist
//!   immer das echte ([`echtes_tor`]: Richtlinien aus der Konfig, Roh-Register-Senken für `inverter` und die
//!   Akku-Aktuatoren). Nur lesend allein mit `DVHUB_READ_ONLY=1` in der Umgebung (Node `read-only-guard.js`), nie aus
//!   der Konfig: dann [`ReadOnlyGate`], und der Transport sperrt zusätzlich. Der Not-Halt läuft in beiden Fällen über
//!   `ctx.gate` (`enter_halt`/`resume`).
//!
//! Routen: jedes Paket liefert `routes(&Ctx)`. Was `schema/routes.json` (alle Node-Routen) kennt, aber noch kein Paket
//! liefert, beantwortet das Gerüst mit 501 `not_yet_ported` – nach Auth und Pro-Prüfung wie die echte Route.

use dvhub_core::http::{self as dh, AuthClass, Authorizer, PathMatch, Request, RouteDef, RouteTable};
use dvhub_core::service::StepLog;
use dvhub_core::{Ctx, ReadOnlyGate, Service, Supervisor};
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// Alle Node-Routen @84694cce (`dvhub`, `tools/node-routes`).
pub const ROUTES_SCHEMA: &str = include_str!("../../../schema/routes.json");

/// Aufruf-Optionen.
#[derive(Debug, Clone, PartialEq)]
pub struct ServeOpts {
    pub config: PathBuf,
    pub public_dir: PathBuf,
    pub profiles_dir: PathBuf,
    /// `None` = wie Node: alle Schnittstellen, Port aus `httpPort` (Vorgabe 8080).
    pub listen: Option<SocketAddr>,
    /// Echtes Tor (Vorgabe, wie Node); `false` nur mit `DVHUB_READ_ONLY=1` → [`ReadOnlyGate`].
    pub echtes_tor: bool,
}

impl ServeOpts {
    /// `--config`, `--public`, `--profiles`, `--listen`; Vorgaben aus `DV_APP_CONFIG`, `DVHUB_PUBLIC_DIR`,
    /// `DVHUB_PROFILES_DIR` bzw. neben dem Programm (wie Node `__dirname`).
    pub fn parse(rest: &[String]) -> Result<Self, String> {
        let app_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_else(|| PathBuf::from("."));
        let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
        let mut o = ServeOpts {
            config: env("DV_APP_CONFIG").unwrap_or_else(|| app_dir.join("config.json")),
            public_dir: env("DVHUB_PUBLIC_DIR").unwrap_or_else(|| app_dir.join("public")),
            profiles_dir: env("DVHUB_PROFILES_DIR").unwrap_or_else(|| app_dir.join("hersteller")),
            listen: None,
            echtes_tor: !dvhub_io::guard::is_read_only() || schatten_aktiv(),
        };
        if schatten_gewuenscht() && !dvhub_io::guard::is_read_only() {
            return Err("DVHUB_SHADOW=1 gilt nur zusammen mit DVHUB_READ_ONLY=1 (Schatten schreibt nie)".into());
        }
        let mut it = rest.iter();
        while let Some(a) = it.next() {
            let mut val = || it.next().cloned().ok_or_else(|| format!("{a}: Wert fehlt"));
            match a.as_str() {
                "--config" => o.config = val()?.into(),
                "--public" => o.public_dir = val()?.into(),
                "--profiles" => o.profiles_dir = val()?.into(),
                "--listen" => o.listen = Some(val()?.parse().map_err(|e| format!("--listen: {e}"))?),
                x => return Err(format!("unbekannt: {x}")),
            }
        }
        Ok(o)
    }
}

/// `DVHUB_SHADOW=1` (genau `"1"`, nur aus der Umgebung, nie aus der Konfig).
fn schatten_gewuenscht() -> bool {
    std::env::var("DVHUB_SHADOW").ok().as_deref() == Some("1")
}

/// Schatten-Betrieb: nur zusammen mit `DVHUB_READ_ONLY=1`. Das echte Tor läuft dann im Modus `Shadow` (rechnet wie live,
/// schreibt nie, Entscheidungen nach `DVHUB_SHADOW_EVENTS`, siehe [`crate::schatten`]); der Transport bleibt zusätzlich gesperrt.
pub fn schatten_aktiv() -> bool {
    schatten_gewuenscht() && dvhub_io::guard::is_read_only()
}

/// Kontext aus der Konfig.
pub fn build_ctx(o: &ServeOpts) -> anyhow::Result<Ctx> {
    let loaded = dvhub_config::load_config_file(&o.config).map_err(|e| anyhow::anyhow!("config: {e}"))?;
    for v in &loaded.violations {
        tracing::warn!("config.json: ungültiger Wert ersetzt – {v}");
    }
    let paths = dvhub_core::Paths::from_config(&o.config, o.public_dir.clone(), o.profiles_dir.clone());
    let mut ctx = Ctx::for_tests(loaded, Arc::new(dvhub_core::SystemClock), paths);
    // `ctx.notify` und `ctx.license` sind feste Felder: vor allen `ctx`-Klonen setzen (die `dvhub-store`-Laufzeit aus
    // `db_port`, das Tor, die Dienste halten Klone und lesen `ctx.notify`).
    wire_ops(&mut ctx);
    ctx.gate = Arc::new(ReadOnlyGate::new("Lese-Modus (DVHUB_READ_ONLY=1)"));
    if o.echtes_tor {
        match echtes_tor(&ctx) {
            Ok(g) => {
                ctx.gate = g;
                tor_richtlinien_erneuern(&ctx);
            }
            // Lieber nur lesend als ohne Tor: der Not-Halt bleibt über das Lese-Tor erreichbar.
            Err(e) => tracing::error!("echtes Tor nicht aufgebaut, bleibe beim Lese-Tor: {e:#}"),
        }
    }
    // Datenbank für alle Pakete: derselbe Pool wie Dienst und Routen von `dvhub-store` (`telemetry.enabled = false` → None).
    ctx.db = dvhub_store::db_port(&ctx);
    // Konfig-Speichern für andere Pakete über den `dvhub-api`-Weg.
    ctx.ports.config_writer.install(Arc::new(P15ConfigWriter));
    wire_crosscheck(&ctx);
    wire_planning(&ctx);
    ctx.ports.integrations_status.install(Arc::new(P15IntegrationsStatus(ctx.clone())));
    // Gesundheits-Proben (Node `epex-fetch.js:266,279` `ctx.healthTracker?.recordSample('epex', …)`): `dvhub-prices` meldet den
    // EPEX-Abruf über den Port `IntegrationHealthSink` hierher.
    ctx.ports.integration_health.install(Arc::new(P15IntegrationHealthSink(ctx.clone())));
    // Kennzahl `forecastAgeSeconds` (`/metrics`, Node `services/forecast/index.js:449-459`): der Prognose-Dienst (`dvhub-forecast`)
    // setzt sie bei JEDEM Bau einer Prognose-Antwort (`dvhub_forecast::forecast`, `build_forecast_response`) aus dem
    // PV-Gesamtzustand (`state.forecast.pv.lastFetchAt`/`model`); der Prognose-Dienst holt sich den Port über
    // `dvhub_forecast::forecast::hooks_from_ctx` aus `ctx.ports`.
    ctx.ports.forecast_age.install(Arc::new(P15ForecastAge));
    ctx.ports.poll_metrics.install(Arc::new(P15PollMetrics));
    // PV-Prognose-Nachimport (`dvhub-forecast`-Umsetzung) für die `dvhub-history`-Routen.
    ctx.ports.pvnode_backfill.install(Arc::new(crate::fassade::PvnodeNachimport::new(ctx.clone())));
    // `dvhub-history`: Abregel-Schätzung der Historie – Haken auf den `dvhub-actuators`-Dienst (Node `server.js:2860`
    // `getCurtailmentService: () => ctx.curtailmentService`; Rust erreicht den Dienst per Bus-Befehl).
    wire_curtailment_estimate(&ctx);
    Ok(ctx)
}

/// MQTT-Kreuzprobe (sicherheitsrelevant): der Client-Dienst `mqttCrossCheck` von `dvhub-read` liest den Anschluss
/// aus `ctx.ports.crosscheck_wire`; hier der Anschluss an den `dvhub-watch`-Wächter (`dvhub_watch::poll_takt::crosscheck()`,
/// eingetragen erst vom Dienst `feedInCap` – bis dahin `available() == false`, der Client wartet). Vorlage: `Wire` in
/// `dvhub-read/tests/crosscheck_dienst.rs`. Kann `dvhub-watch` in `poll_takt::install` selbst einsetzen; dann entfällt dies hier.
pub fn wire_crosscheck(ctx: &Ctx) {
    ctx.ports.crosscheck_wire.install(Arc::new(WatchCrossCheckWire));
}

/// Anschluss an den Wächter: je Aufruf den aktuellen `CrossCheckHandle` holen (prozessweit, von `dvhub-watch` gesetzt).
struct WatchCrossCheckWire;

/// Der Client, wie der Wächter ihn sieht (`dvhub-watch` `CrossCheckClient` = Kern `CrossCheckPeer`).
struct WatchPeer(Arc<dyn dvhub_core::ports::CrossCheckPeer>);

impl dvhub_watch::mqtt_crosscheck::CrossCheckClient for WatchPeer {
    fn connected(&self) -> bool {
        self.0.connected()
    }
    fn subscribe(&self, topics: &[String]) {
        self.0.subscribe(topics);
    }
    fn publish(&self, topic: &str, payload: &[u8]) {
        self.0.publish(topic, payload);
    }
}

impl dvhub_core::ports::CrossCheckWire for WatchCrossCheckWire {
    fn available(&self) -> bool {
        dvhub_watch::poll_takt::crosscheck().is_some()
    }
    /// Wie Node `mqtt-crosscheck.js` `start()`: nur wenn eingeschaltet (inkl. Beta-Sperre) und Portal + Broker da.
    fn conn(&self, cfg: &serde_json::Value) -> Option<dvhub_core::ports::CrossCheckConn> {
        let o = dvhub_watch::mqtt_crosscheck::resolve_crosscheck_options(cfg);
        (o.enabled && !o.portal_id.is_empty() && !o.broker.is_empty()).then_some(dvhub_core::ports::CrossCheckConn {
            broker: o.broker,
            username: o.username,
            password: o.password,
            reject_unauthorized: o.reject_unauthorized,
            keepalive_ms: o.keepalive_ms,
        })
    }
    fn on_connect(&self, client: Arc<dyn dvhub_core::ports::CrossCheckPeer>) {
        if let Some(h) = dvhub_watch::poll_takt::crosscheck() {
            h.on_connect(Arc::new(WatchPeer(client)));
        }
    }
    fn on_message(&self, topic: &str, payload: &[u8], retain: bool) {
        if let Some(h) = dvhub_watch::poll_takt::crosscheck() {
            h.on_message(topic, payload, retain);
        }
    }
    fn on_error(&self, text: &str) {
        if let Some(h) = dvhub_watch::poll_takt::crosscheck() {
            h.on_error(text, false);
        }
    }
    fn keepalive(&self) {
        if let Some(h) = dvhub_watch::poll_takt::crosscheck() {
            h.keepalive();
        }
    }
}

/// Benachrichtigungen und Lizenz von `dvhub-ops`.
///
/// - `ctx.notify` = `NotificationService` (Port `Notifier`), dazu Eintrag im Poll-Durchlauf (Node `server.js`:
///   `notificationService.evaluate(state, Date.now())` nach jedem Poll) und `start()` beim Start und nach jedem
///   Konfig-Speichern (Anbieter neu lesen).
/// - `ctx.license` = `dvhub_ops::license::view()`: reicht an den Dienst `license` weiter, den
///   `dvhub_ops::services()` startet; vorher wie `NoLicense`.
fn wire_ops(ctx: &mut Ctx) -> Arc<dvhub_ops::notifications::NotificationService> {
    let notes =
        dvhub_ops::notifications::NotificationService::new(ctx.clone(), Arc::new(dvhub_ops::notifications::HttpPoster(ctx.http.clone())));
    // `device_offline` braucht die Geräteliste (Node `server.js:2813` `deviceService.getDevices()`); der Geräte-Dienst darf
    // erst nach dieser Verdrahtung starten, daher je Aufruf frisch aus dem Port.
    let for_devices = ctx.ports.device_service.clone();
    notes.set_devices(Arc::new(move || for_devices.get().devices().unwrap_or_default()));
    notes.start();
    ctx.notify = notes.clone();
    ctx.license = dvhub_ops::license::view();
    ctx.ports.poll_cycle.add("notifications", notes.clone());
    ctx.ports.config_saved.add("notifications", Arc::new(NotificationsRestart(notes.clone())));
    // (sicherheitsrelevant): Support-Paket nie ungeschwärzt. Die Schwärzung liegt in
    // `dvhub_core::config_redaction` (eine Quelle für `dvhub-api`/`dvhub-ops`/`dvhub-mobile`); `support_bundle` ruft sie direkt.
    dvhub_ops::support_bundle::set_audit_source(Arc::new(ApiAudit));
    *TUNNEL_NOTIFY.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(notes.clone());
    notes
}

/// Audit-Quelle des Support-Pakets (Node `ctx.telemetryStore.listControlEvents({limit})`) über
/// den `dvhub-api`-Haken; ohne Speicher bleibt `audit` leer wie Node.
struct ApiAudit;
#[async_trait::async_trait]
impl dvhub_ops::support_bundle::AuditSource for ApiAudit {
    async fn list_control_events(&self, limit: usize) -> Result<Vec<serde_json::Value>, String> {
        dvhub_api::hooks::services().list_control_events(limit, None).await.unwrap_or(Ok(Vec::new()))
    }
}

/// Meldungsdienst für den Support-Tunnel (Node `ctx.notifyDirect`); gesetzt in [`wire_ops`], eingehängt nach dem
/// Start des Dienstes `support_tunnel` ([`TunnelVerdrahtung`]).
static TUNNEL_NOTIFY: std::sync::RwLock<Option<Arc<dvhub_ops::notifications::NotificationService>>> = std::sync::RwLock::new(None);

/// Den Tunnel (Node `ctx.supportTunnel`, angelegt vom Dienst `support_tunnel`) mit Meldungen
/// und „Update läuft“ verbinden. Phase `Planning` = nach allen Diensten der Pakete.
struct TunnelVerdrahtung;
#[async_trait::async_trait]
impl dvhub_core::service::Service for TunnelVerdrahtung {
    fn name(&self) -> &'static str {
        "supportTunnelWiring"
    }
    fn phase(&self) -> dvhub_core::service::Phase {
        dvhub_core::service::Phase::Planning
    }
    async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
        tunnel_verdrahten();
        Ok(())
    }
    async fn stop(&self) {}
}

fn tunnel_verdrahten() -> bool {
    let Some(t) = dvhub_ops::support_tunnel::global() else {
        tracing::warn!("Support-Tunnel nicht angelegt, keine Meldungen/Update-Quelle");
        return false;
    };
    if let Some(n) = TUNNEL_NOTIFY.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone() {
        t.set_notify_direct(n);
    }
    t.set_update_started_source(Arc::new(dvhub_api::admin_routes::last_update_started_at));
    true
}

/// Nach jedem Speichern: Anbieter neu lesen (Node `notificationService.start()` im Speicher-Weg).
struct NotificationsRestart(Arc<dvhub_ops::notifications::NotificationService>);

impl dvhub_core::ports::ConfigSaved for NotificationsRestart {
    fn after_save(&self, _changed: &[String], _effective: &serde_json::Value) {
        self.0.start();
    }
}

/// Routen aller Pakete (in Paket-Reihenfolge `dvhub-kern` … `dvhub-iface`, dann `dvhub-api`).
pub fn package_routes(ctx: &Ctx) -> Vec<RouteDef> {
    let mut v = Vec::new();
    v.extend(dvhub_kern::routes(ctx));
    v.extend(dvhub_watch::routes(ctx));
    v.extend(dvhub_grid::routes(ctx));
    v.extend(dvhub_read::routes(ctx));
    v.extend(dvhub_actuators::routes(ctx));
    v.extend(dvhub_sungrow::routes(ctx));
    v.extend(dvhub_devices::routes(ctx));
    v.extend(dvhub_optimizer::routes(ctx));
    v.extend(dvhub_ev::routes(ctx));
    v.extend(dvhub_store::routes(ctx));
    v.extend(dvhub_history::routes(ctx));
    v.extend(dvhub_forecast::routes(ctx));
    v.extend(dvhub_prices::routes(ctx));
    v.extend(dvhub_ops::routes(ctx));
    v.extend(dvhub_mobile::routes(ctx));
    v.extend(dvhub_iface::routes(ctx));
    v.extend(dvhub_api::routes(ctx));
    v
}

/// Dienste aller Pakete.
pub fn package_services(ctx: &Ctx) -> Vec<Arc<dyn Service>> {
    // Als Erstes der Vorlauf des Regeltakts: gespeicherter Not-Halt am Tor, Steuerzustand und Postfach vor allen Diensten,
    // die steuern oder quittieren (Node `loadControlState()` vor dem ersten Dienst).
    let mut v = dvhub_kern::services(ctx);
    v.extend(dvhub_store::services(ctx));
    v.extend(dvhub_watch::services(ctx));
    v.extend(dvhub_read::services(ctx));
    v.extend(dvhub_actuators::services(ctx));
    v.extend(dvhub_sungrow::services(ctx));
    v.extend(dvhub_grid::services(ctx));
    v.extend(dvhub_devices::services(ctx));
    v.extend(dvhub_prices::services(ctx));
    v.extend(dvhub_forecast::services(ctx));
    v.extend(dvhub_history::services(ctx));
    v.extend(dvhub_optimizer::services(ctx));
    v.extend(dvhub_ev::services(ctx));
    v.extend(dvhub_ops::services(ctx));
    v.extend(dvhub_mobile::services(ctx));
    v.extend(dvhub_iface::services(ctx));
    v.extend(dvhub_api::services(ctx));
    v.push(Arc::new(HealthSnapshots::default()));
    v.push(Arc::new(TunnelVerdrahtung));
    v
}

/// Adapter Port `ConfigWriter` → `dvhub_api::config_routes::save_and_apply` (Node `saveAndApplyConfig(nextRaw)`).
struct P15ConfigWriter;

#[async_trait::async_trait]
impl dvhub_core::ports::ConfigWriter for P15ConfigWriter {
    async fn save_and_apply(&self, ctx: &Ctx, next_raw: serde_json::Value) -> Result<serde_json::Value, String> {
        use dvhub_api::config_routes::SaveFailure;
        match dvhub_api::config_routes::save_and_apply(ctx, next_raw, false).await {
            Ok(r) => Ok(serde_json::json!({
                "ok": true,
                "changedPaths": r.changed_paths,
                "restartRequired": r.restart_required,
                "restartRequiredPaths": r.restart_required_paths,
            })),
            Err(SaveFailure::Broken { body, .. }) => {
                Err(body.get("error").and_then(serde_json::Value::as_str).unwrap_or("config_broken").to_string())
            }
            Err(e) => Err(e.message()),
        }
    }
}

/// Adapter Port `IntegrationHealthSink` → `dvhub_api::integrations_health::record_sample`. Node
/// `epex-fetch.js:266,279`: `ctx.healthTracker?.recordSample('epex', { latencyMs, success })` – auch der Fehlerpfad
/// meldet je Abruf eine Probe (Teilverfehler zählen mit). Nur System `"epex"`; andere Systeme meldet (noch) keiner.
struct P15IntegrationHealthSink(Ctx);

impl dvhub_core::ports::IntegrationHealthSink for P15IntegrationHealthSink {
    fn record(&self, system: &str, ok: bool, latency_ms: i64) {
        // `epex` (Node `epex-fetch.js:266,279`) und `victron` (Node `polling.js:1279,1311`); andere Systeme meldet (noch) keiner.
        if system != "epex" && system != "victron" {
            return;
        }
        let every_ms = (system == "victron").then(|| {
            let cfg = self.0.config.current().effective();
            let poll = dvhub_config::effective::normalize_poll_interval_ms(cfg.get("meterPollMs"), 1000);
            i64::try_from(poll.max(dvhub_drivers::plan::min_poll_interval_ms(cfg.get("victron")))).unwrap_or(i64::MAX)
        });
        dvhub_api::integrations_health::record_sample(
            system,
            &dvhub_api::integrations_health::Sample { latency_ms: Some(latency_ms as f64), success: Some(ok), firmware: None, every_ms },
            self.0.clock.now_ms(),
        );
    }
}

/// Adapter Port `IntegrationsStatus` → `dvhub_api::integrations_routes::integrations_status_payload`.
struct P15IntegrationsStatus(Ctx);

impl dvhub_core::ports::IntegrationsStatus for P15IntegrationsStatus {
    fn payload(&self) -> Option<serde_json::Value> {
        Some(dvhub_api::integrations_routes::integrations_status_payload(&self.0))
    }
}

/// Adapter Port `ForecastAgeSink` → `dvhub_api::metrics::forecast_age_set` (Node
/// `services/forecast/index.js:449-459` `forecastAgeSeconds.set({ model }, …)`, Gauge-Deklaration `routes-api.js:235`);
/// aufrufend ist der Prognose-Dienst (`dvhub-forecast`, [`dvhub_forecast::forecast`] `build_forecast_response`), der den Port
/// über `dvhub_core::ports` aus dem `Ctx` zieht (`dvhub_forecast::forecast::PortForecastAge`).
struct P15ForecastAge;

impl dvhub_core::ports::ForecastAgeSink for P15ForecastAge {
    fn set(&self, model: &str, seconds: f64) {
        dvhub_api::metrics::forecast_age_set(model, seconds);
    }
}

/// Adapter Port `PollMetricsSink` → `dvhub_api::metrics` (Node `polling.js:1273,1307,1778`); aufrufend ist der Poll-Dienst.
struct P15PollMetrics;

impl dvhub_core::ports::PollMetricsSink for P15PollMetrics {
    fn meter_poll_duration(&self, seconds: f64) {
        dvhub_api::metrics::meter_poll_duration_set(seconds);
    }
    fn meter_poll_error(&self) {
        dvhub_api::metrics::meter_poll_errors_inc();
    }
    fn telemetry_freeze_active(&self, active: bool) {
        dvhub_api::metrics::telemetry_freeze_active_set(active);
    }
}

/// Integrations-Gesundheit (`dvhub_api::integrations_health`): beim Start aus
/// `integration_health_snapshots` laden (Node `server.js:2769` `healthTracker.loadSnapshot()`), beim Herunterfahren in
/// der Stufe „Close“ sichern, solange der Pool noch offen ist (Node `server.js:3664`). Fehler protokolliert `dvhub-api` selbst.
#[derive(Default)]
struct HealthSnapshots {
    ctx: std::sync::OnceLock<Ctx>,
}

#[async_trait::async_trait]
impl Service for HealthSnapshots {
    fn name(&self) -> &'static str {
        "healthTracker"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        // Erst nach den Migrationen lesen (Node `await healthTracker.loadSnapshot()` nach dem Anlegen
        // des Telemetrie-Speichers). `dvhub-store` legt das Schema im Hintergrund an und meldet `db.ready()`; bis dahin (höchstens
        // `HEALTH_SNAPSHOT_WAIT`) warten, sonst beim allerersten Start „integration_health_snapshots fehlt“.
        if let Some(db) = ctx.db.clone() {
            let c = ctx.clone();
            tokio::spawn(async move {
                if wait_db_ready(db.as_ref(), &c.shutdown, HEALTH_SNAPSHOT_WAIT).await {
                    dvhub_api::integrations_health::load_snapshot(&c).await;
                }
            });
        }
        let _ = self.ctx.set(ctx);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(ctx) = self.ctx.get() {
            dvhub_api::integrations_health::persist_snapshot(ctx).await;
        }
    }
}

/// Höchstens so lange wartet das Laden des Gesundheits-Schnappschusses auf die Migrationen (`dvhub-store`-Verbindungsversuche
/// laufen bis etwa eine Minute).
const HEALTH_SNAPSHOT_WAIT: Duration = Duration::from_secs(180);

/// Bis `db.ready()` (Schema und Migrationen durch, `dvhub-store`), Ende oder Frist; `true` = bereit.
async fn wait_db_ready(db: &dyn dvhub_core::ports::DbPort, shutdown: &dvhub_core::service::ShutdownSignal, max: Duration) -> bool {
    let until = tokio::time::Instant::now() + max;
    loop {
        if db.ready() {
            return true;
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            _ = shutdown.wait() => return false,
        }
    }
}

/// Eine Zeile aus `schema/routes.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRoute {
    pub method: String,
    pub path: String,
    pub prefix: bool,
    pub auth: String,
    pub lan_group: Option<String>,
    pub pro: Option<String>,
    pub package: String,
}

pub fn schema_routes() -> anyhow::Result<Vec<SchemaRoute>> {
    let v: serde_json::Value = serde_json::from_str(ROUTES_SCHEMA)?;
    let arr = v.get("routes").and_then(|r| r.as_array()).ok_or_else(|| anyhow::anyhow!("routes.json ohne routes"))?;
    let s = |r: &serde_json::Value, k: &str| r.get(k).and_then(|x| x.as_str()).map(str::to_string);
    arr.iter()
        .map(|r| {
            Ok(SchemaRoute {
                method: s(r, "method").ok_or_else(|| anyhow::anyhow!("method"))?,
                path: s(r, "path").ok_or_else(|| anyhow::anyhow!("path"))?,
                prefix: s(r, "match").as_deref() == Some("prefix"),
                auth: s(r, "auth").ok_or_else(|| anyhow::anyhow!("auth"))?,
                lan_group: s(r, "lanGroup"),
                pro: s(r, "pro"),
                package: s(r, "package").ok_or_else(|| anyhow::anyhow!("package"))?,
            })
        })
        .collect()
}

pub fn auth_class(s: &str) -> Option<AuthClass> {
    Some(match s {
        "Public" => AuthClass::Public,
        "LanOrToken" => AuthClass::LanOrToken,
        "TokenOnly" => AuthClass::TokenOnly,
        "Ticket" => AuthClass::Ticket,
        "Loopback" => AuthClass::Loopback,
        "ServiceAction" => AuthClass::ServiceAction,
        "UiToken" => AuthClass::UiToken,
        "Installer" => AuthClass::Installer,
        "PushKey" => AuthClass::PushKey,
        "Bootstrap" => AuthClass::Bootstrap,
        _ => return None,
    })
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

/// 501-Platzhalter für Schema-Routen, die kein Paket liefert. Eine Präfix-Route entfällt, sobald ein Paket unter
/// diesem Präfix (gleiche Methode) etwas liefert.
pub fn placeholders(provided: &[RouteDef], schema: &[SchemaRoute]) -> anyhow::Result<Vec<RouteDef>> {
    let have: BTreeSet<(String, String)> = provided.iter().map(|r| (r.meta.method.to_string(), r.meta.path.as_str().to_string())).collect();
    let mut out = Vec::new();
    for s in schema {
        let covered = have.contains(&(s.method.clone(), s.path.clone()))
            || (s.prefix && have.iter().any(|(m, p)| *m == s.method && p.starts_with(&s.path)));
        if covered {
            continue;
        }
        let method = http::Method::from_bytes(s.method.as_bytes())?;
        let path: &'static str = leak(&s.path);
        let pm = if s.prefix { PathMatch::Prefix(path) } else { PathMatch::Exact(path) };
        let auth = auth_class(&s.auth).ok_or_else(|| anyhow::anyhow!("unbekannte Auth-Klasse {}", s.auth))?;
        let mut d = RouteDef::new(
            leak(&s.package),
            method,
            pm,
            auth,
            dh::handler(move |_req: Request, _ctx: Ctx| async move { dh::not_yet(path) }),
        );
        if let Some(g) = &s.lan_group {
            d = d.lan_group(leak(g));
        }
        if let Some(p) = &s.pro {
            d = d.pro(leak(p));
        }
        out.push(d);
    }
    Ok(out)
}

/// Router: Paket-Routen + Platzhalter, Auth-Kette (`dvhub serve`: `dvhub_api::authorizer()`, Tests: [`dh::LoopbackOnly`]),
/// Rückfall statische Dateien.
pub fn build_router(ctx: &Ctx, auth: Arc<dyn Authorizer>) -> anyhow::Result<(axum::Router, usize, usize)> {
    // Fern-Support-Markierung: `dvhub-ops` prüft `dvhub_core::http::SupportTunnel` seit fb9ae99 direkt (sicherheitsrelevant; Stolperdraht `fern_support_einwilligung_auch_bei_p16_routen_abgelehnt`).
    let provided = package_routes(ctx);
    let schema = schema_routes()?;
    let ph = placeholders(&provided, &schema)?;
    let (n_pkg, n_ph) = (provided.len(), ph.len());
    let table = RouteTable::new(provided.into_iter().chain(ph).collect())?;
    let public = ctx.paths.public_dir.clone();
    let statik = axum::Router::new().fallback(move |req: Request| {
        let public = public.clone();
        let path = req.uri().path().to_string();
        async move {
            // `/family.html` hat eine eigene Pro-Route; andere Schreibweisen (`/family%2Ehtml`) führen nicht an ihr vorbei.
            if dvhub_core::statik::resolve(&public, &path).is_ok_and(|(f, _)| f == public.join("family.html")) {
                return dh::text(http::StatusCode::NOT_FOUND, "not found");
            }
            dvhub_core::statik::serve(&public, &path).await
        }
    });
    Ok((table.into_router(auth, ctx.clone(), statik), n_pkg, n_ph))
}

/// Läuft, bis `stop` fertig ist; dann geordnet herunterfahren. Gibt die Start- und Stopp-Schritte zurück.
///
/// HTTP (schon gebunden), Support-Listener (127.0.0.1:`support_port`, `None` = aus) und HTTPS (aus der Konfig, an
/// den Host von `listener`) startet `dvhub_api::server::start` (`dvhub-api`) zwischen den Phasen Services und
/// Listeners; `router` ist schon mit `dvhub_api::server::wrap` umhüllt.
pub async fn run_until(
    ctx: Ctx,
    listener: tokio::net::TcpListener,
    router: axum::Router,
    support_port: Option<u16>,
    mut sup: Supervisor,
    stop: impl std::future::Future<Output = ()>,
) -> (Vec<StepLog>, Vec<StepLog>) {
    use dvhub_core::service::StepOutcome;
    // Gebundener Port vor den Diensten (Box-Agent der App fragt per Loopback).
    if let Ok(a) = listener.local_addr() {
        ctx.ports.serve_info.set_http_port(a.port());
    }
    tokio::pin!(stop);
    let mut requested = false;
    let (started, ls) = {
        let startup = start_phases(&ctx, listener, router, support_port, &mut sup);
        tokio::pin!(startup);
        loop {
            tokio::select! {
                biased;
                // Stoppsignal während des Starts: keine weiteren Dienste, gleich geordnet herunterfahren.
                () = &mut stop, if !requested => {
                    requested = true;
                    ctx.shutdown.trigger();
                }
                r = &mut startup => break r,
            }
        }
    };
    if !requested {
        stop.await;
    }
    tracing::info!("shutdown requested");
    let mut stopped = sup.shutdown(&ctx).await;
    // Zustände, die eine Rücknahme nicht abgewartet hat ([`dvhub_core::durable::save`]).
    if !dvhub_core::durable::settle(Duration::from_secs(2)) {
        tracing::warn!("Beenden: Gerätezustand nicht vollständig gespeichert, der Datenträger antwortet nicht");
    }
    let web = match ls {
        Some(ls) => {
            if ls.shutdown(dvhub_core::service::SHUTDOWN_STEP_TIMEOUT).await {
                StepOutcome::Ok
            } else {
                StepOutcome::TimedOut
            }
        }
        None => StepOutcome::Ok,
    };
    stopped.push(StepLog { step: "web.close".into(), outcome: web });
    (started, stopped)
}

/// Startfolge: Dienste bis `Services`, dann HTTP, dann der Rest. Bricht nach einem Stoppsignal (`ctx.shutdown`) ab.
async fn start_phases(
    ctx: &Ctx,
    listener: tokio::net::TcpListener,
    router: axum::Router,
    support_port: Option<u16>,
    sup: &mut Supervisor,
) -> (Vec<StepLog>, Option<dvhub_api::server::Listeners>) {
    use dvhub_core::Phase;
    use dvhub_core::service::StepOutcome;
    let mut started = sup.start_where(ctx, |p| p < Phase::Listeners).await;
    if ctx.shutdown.is_triggered() {
        return (started, None);
    }
    let ls = match dvhub_api::server::start(ctx, listener, router, support_port).await {
        Ok(ls) => {
            tracing::info!(addr = %ls.http, support = ?ls.support, https = ?ls.https, "DVhub listening");
            started.push(StepLog { step: "web.listen".into(), outcome: StepOutcome::Ok });
            Some(ls)
        }
        Err(e) => {
            tracing::error!(error = %e, "HTTP-Listener");
            started.push(StepLog { step: "web.listen".into(), outcome: StepOutcome::Failed(e.to_string()) });
            None
        }
    };
    started.extend(sup.start_where(ctx, |p| p >= Phase::Listeners).await);
    (started, ls)
}

/// Richtet die Empfänger für SIGTERM und SIGINT (Unix) bzw. Strg-C **sofort** ein; die Zukunft wartet auf das Signal.
/// So geht auch ein Signal während des Starts nicht an der Rücknahme vorbei (Node `process.on('SIGTERM', …)`).
fn signal() -> impl std::future::Future<Output = ()> {
    #[cfg(unix)]
    let handlers = {
        use tokio::signal::unix::{SignalKind, signal};
        (signal(SignalKind::terminate()), signal(SignalKind::interrupt()))
    };
    async move {
        #[cfg(unix)]
        if let (Ok(mut t), Ok(mut i)) = handlers {
            tokio::select! {
                _ = t.recv() => tracing::info!("SIGTERM"),
                _ = i.recv() => tracing::info!("SIGINT"),
            }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

pub fn run(rest: &[String]) -> i32 {
    dvhub_core::log::init();
    let opts = match ServeOpts::parse(rest) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("serve: {e}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("serve: Laufzeit: {e}");
            return 1;
        }
    };
    rt.block_on(async move {
        let stop = signal();
        // Node `server.js:266`: Config-Migrationen vor dem Laden (VPN-/HTTPS-Standardwerte, `configSchemaVersion`).
        let migration = dvhub_config::migration::run_config_migrations(&opts.config);
        if !migration.applied.is_empty() {
            tracing::info!(
                "Config migrated: v{} -> v{}",
                dvhub_config::js::to_js_string(Some(&migration.from_version)),
                dvhub_config::js::to_js_string(Some(&migration.to_version))
            );
        } else if let Some(e) = &migration.error {
            tracing::error!("Migration runner: {e}");
        }
        let ctx = match build_ctx(&opts) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "Konfig nicht ladbar");
                return 1;
            }
        };
        let listen = opts.listen.unwrap_or_else(|| {
            let port = ctx.config.effective().get("httpPort").and_then(|v| v.as_u64()).and_then(|p| u16::try_from(p).ok()).unwrap_or(8080);
            // Node lauscht auf allen Adressen; DVHUB_LISTEN_HOST (Prüfstand, nur-localhost) schränkt ein.
            let host = std::env::var("DVHUB_LISTEN_HOST").ok().and_then(|h| h.trim().parse::<std::net::IpAddr>().ok());
            SocketAddr::from((host.unwrap_or(std::net::IpAddr::from([0, 0, 0, 0])), port))
        });
        // Prozessweite Fassaden: App/MQTT-Befehle und HA-Aktionen an die Besitzer-Dienste.
        crate::fassade::wire_globals(&ctx);
        // Einrichtungs-Token (Node server.js: vor dem Listen, nur ohne apiToken).
        if let Some(p) = dvhub_api::setup::ensure_bootstrap_token(&ctx) {
            tracing::info!(path = %p.display(), "Einrichtungs-Token bereit");
        }
        let (router, n_pkg, n_ph) = match build_router(&ctx, dvhub_api::authorizer()) {
            Ok(x) => x,
            Err(e) => {
                tracing::error!(error = %e, "Routen");
                return 1;
            }
        };
        tracing::info!(routes = n_pkg as u64, placeholders = n_ph as u64, "Routen eingehängt");
        let listener = match tokio::net::TcpListener::bind(listen).await {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(addr = %listen, error = %e, "Port nicht frei");
                return 1;
            }
        };
        let build_id = dvhub_api::ui_build::compute_ui_build_id(&ctx.paths.public_dir, env!("CARGO_PKG_VERSION"));
        let router = dvhub_api::server::wrap(router, ctx.clone(), Some(build_id));
        let mut sup = Supervisor::new();
        sup.extend(package_services(&ctx));
        // Offener Kanalwechsel: Überwachung nach dem Neustart fortsetzen (Node beim Anlegen der Routen).
        dvhub_api::admin_routes::resume_channel_watch(&ctx);
        // Akku-Ausbaustufen: abgeleitete Kapazität stündlich nachziehen (Node `server.js:3273,3285`).
        {
            let ctx = ctx.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = ctx.shutdown.wait() => break,
                        _ = tokio::time::sleep(Duration::from_secs(3600)) => {}
                    }
                    if let Some((prev, now)) = ctx.config.refresh_derived_battery_capacity(ctx.clock.now_ms()).await {
                        ctx.events.push(
                            "battery_stage_capacity_changed",
                            serde_json::json!({ "previousWh": prev, "capacityWh": now }),
                            dvhub_core::events::Severity::Info,
                        );
                    }
                }
            });
        }
        let support = Some(dvhub_api::server::support_web_port());
        let (_s, stopped) = run_until(ctx, listener, router, support, sup, stop).await;
        let hung = stopped.iter().filter(|s| s.outcome != dvhub_core::service::StepOutcome::Ok).count();
        tracing::info!(steps = stopped.len() as u64, hung = hung as u64, "shutdown complete");
        // Node: process.exit(0) 500 ms nach dem letzten Schritt (Logs abfließen lassen).
        tokio::time::sleep(Duration::from_millis(500)).await;
        0
    })
}

/// Ereignisse des echten Tors (`dvhub.write/2`) ins Protokoll; eine eigene Ablage gibt es in 1.1-dev noch nicht.
struct TorEreignisse;
impl dvhub_gate::EventOut for TorEreignisse {
    fn emit(&self, ev: &dvhub_record::write::WriteEvent) {
        tracing::debug!(target: "dvhub::gate", "{}", serde_json::to_string(ev).unwrap_or_default());
    }
}

/// Das echte Tor (`dvhub_gate::Gate`) für `serve`: Richtlinien aus der Konfig
/// (`Policies::from_config`), Verteiler mit den Roh-Register-Senken der Akku-Aktuatoren ([`battery_sink_router`]) und
/// des Wechselrichters (Gerät `inverter` des Regeltakts, Node `inverterLegacySink`), freigegeben wie Node
/// `LEGACY_CLASSES` (`battery_grid`, `dv_curtail`) plus `wallbox`, `heater`, `devices`. Nur lesend, solange der Prozess
/// nur lesend ist.
pub fn echtes_tor(ctx: &Ctx) -> anyhow::Result<Arc<EchtesTor>> {
    let eff = dvhub_config::EffectiveConfig::new(ctx.config.effective().to_value());
    let policies = dvhub_gate::Policies::from_config(&eff).map_err(|e| anyhow::anyhow!("Richtlinien: {}: {}", e.path, e.msg))?;
    let router = Arc::new(echtes_tor_senken(ctx)?);
    // Heizstäbe kommen und gehen mit der Konfig (Node `mypv.js` öffnet je Heizstab eine Verbindung): nach jedem
    // Speichern fehlende `mypv-<id>`-Senken anhängen.
    ctx.ports.config_saved.add("mypv-senken", Arc::new(MypvSenken { router: router.clone(), config: ctx.config.clone() }));
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        // Schatten: Modus `Shadow` (nie bis zur Senke), `read_only` bleibt wahr – so überspringen auch Dienste, die
        // `is_read_only()` selbst prüfen, ihre Schreibwege. Den Transport sperrt `DVHUB_READ_ONLY=1` zusätzlich.
        mode: if schatten_aktiv() { dvhub_record::write::Mode::Shadow } else { dvhub_record::write::Mode::Live },
        read_only: dvhub_io::guard::is_read_only(),
        // Node `LEGACY_CLASSES` + `wallbox`: Node führt Wallbox-Writes nicht durchs Tor (also ungestuft); in Rust gehen
        // sie über den Roh-Register-Weg des Geräts `wallbox` und brauchen dieselbe Freigabe. Ebenso
        // Heizstab (`heater`, my-PV) und Geräte (`devices`, Shelly/MQTT-Aktoren) des Dienstes `devices` (Absprache mit
        // `dvhub-devices`): freigegeben heißt nur „Stufe offen“ – jeder Punkt braucht weiter seine Richtlinie
        // (`set_device_policies`), sonst `unknown_target`.
        released: [
            dvhub_gate::TargetClass::BatteryGrid,
            dvhub_gate::TargetClass::DvCurtail,
            dvhub_gate::TargetClass::Wallbox,
            dvhub_gate::TargetClass::Heater,
            dvhub_gate::TargetClass::Devices,
        ]
        .into_iter()
        .collect(),
        // Den Not-Halt hält der Regeltakt in `control_state.json` (Node `state.ctrl`); das Tor führt keine eigene Datei.
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    let out: Arc<dyn dvhub_gate::EventOut> =
        if schatten_aktiv() { Arc::new(crate::schatten::SchattenEreignisse::from_env()) } else { Arc::new(TorEreignisse) };
    Ok(Arc::new(dvhub_gate::Gate::new(router, dvhub_core::SystemClock, out, settings, policies)))
}

/// Senken des echten Tors: Akku-Aktuatoren ([`battery_sink_router`]), Wechselrichter (`inverter`, Modbus und MQTT,
/// [`crate::tor_senken::InverterSenke`]), Wallbox, zweite GX und eingebaute Spitzenkappung (Ziel nennt jeder Aufruf selbst,
/// ohne Rückfall), Sungrow und Heizstäbe. Vollständigkeit prüft `jedes_geraet_am_tor_hat_seine_senke`.
pub fn echtes_tor_senken(ctx: &Ctx) -> anyhow::Result<dvhub_gate::sinks::SinkRouter> {
    let router = battery_sink_router(ctx)?;
    let inverter = crate::tor_senken::InverterSenke::new(ctx, victron_endpoint(ctx.config.clone()));
    router.attach(dvhub_kern::regeltakt::INVERTER_DEVICE, Arc::new(inverter))?;
    let eigenes_ziel = [
        dvhub_devices::wallbox_ctx::GATE_DEVICE,
        dvhub_grid::multi_gx_multi_gx::MULTI_GX_GATE_DEVICE,
        dvhub_grid::peak_shaving_builtin::BUILTIN_GATE_DEVICE,
    ];
    let opts = crate::tor_senken::modbus_optionen(&ctx.config);
    dvhub_gate::modbus_sink::attach_legacy_modbus(&router, eigenes_ziel, crate::tor_senken::kein_ziel(), &opts)?;
    attach_sungrow(&router, ctx.config.clone())?;
    attach_mypv(&router, &ctx.config);
    Ok(router)
}

/// Heizstab-Senken: je my-PV-Heizstab der Konfig (`devices[]` mit `endpoint.type = "mypv"`) eine
/// Roh-Register-Senke `mypv-<id>`; Ziel je Aufruf aus der gültigen Konfig (`dvhub_devices::device_mypv::endpoint`),
/// gestrichener Heizstab → kein Ziel, nichts auf dem Draht. Schon angehängte bleiben. Gibt die Zahl neuer Senken zurück.
pub fn attach_mypv(router: &dvhub_gate::sinks::SinkRouter, config: &dvhub_core::ConfigHandle) -> usize {
    let (devices, _) = dvhub_devices::device_schedulable::load_schedulable_devices(&config.effective());
    let have = router.devices();
    let mut n = 0;
    for d in devices.iter().filter(|d| d["endpoint"]["type"] == serde_json::json!("mypv")) {
        let Some(id) = d.get("id").and_then(serde_json::Value::as_str).map(str::to_owned) else { continue };
        let device = dvhub_devices::device_mypv::gate_device(&id);
        if have.contains(&device) {
            continue;
        }
        let c = config.clone();
        let ep: dvhub_gate::modbus_sink::Endpoint = Arc::new(move || dvhub_devices::device_mypv::endpoint(&c.effective(), &id));
        match dvhub_gate::modbus_sink::attach_legacy_modbus(router, [device.as_str()], ep, &crate::tor_senken::modbus_optionen(config)) {
            Ok(k) => n += k,
            Err(e) => tracing::error!("Heizstab-Senke {device}: {e}"),
        }
    }
    n
}

/// Nach jedem Speichern neue Heizstäbe ans Tor hängen.
struct MypvSenken {
    router: Arc<dvhub_gate::sinks::SinkRouter>,
    config: dvhub_core::ConfigHandle,
}

impl dvhub_core::ports::ConfigSaved for MypvSenken {
    fn after_save(&self, _changed: &[String], _effective: &serde_json::Value) {
        attach_mypv(&self.router, &self.config);
    }
}

/// Sungrow-Senken (Node `SUNGROW_GATE_DEVICES`): `sungrow-master` und `sungrow-slave` als
/// Roh-Register-Senken. Host/Port/Unit/Zeitlimit meldet der Aktuator als Richtlinie (`write.conn`, `dvhub-sungrow`
/// `sync_gate_policies`); der Endpunkt hier ist nur Rückfall – für den Master die Poller-GX ([`victron_endpoint`]),
/// für den Slave **nur** `sungrow.secondInverter` ([`sungrow_slave_endpoint`]), nie die Master-Adresse (ein
/// Slave-Write darf nicht am Master landen). Die Sungrow-Punkte sind Klasse `battery_grid` (schon freigegeben).
pub fn attach_sungrow(router: &dvhub_gate::sinks::SinkRouter, config: dvhub_core::ConfigHandle) -> anyhow::Result<()> {
    use dvhub_gate::policy::{SUNGROW_MASTER, SUNGROW_SLAVE};
    let opts = crate::tor_senken::modbus_optionen(&config);
    dvhub_gate::modbus_sink::attach_legacy_modbus(router, [SUNGROW_MASTER], victron_endpoint(config.clone()), &opts)?;
    dvhub_gate::modbus_sink::attach_legacy_modbus(router, [SUNGROW_SLAVE], sungrow_slave_endpoint(config), &opts)?;
    Ok(())
}

/// Rückfall-Ziel des Sungrow-Slaves: `sungrow.secondInverter` (Node `resolveSecondInverter`), ohne Host kein Ziel.
pub fn sungrow_slave_endpoint(config: dvhub_core::ConfigHandle) -> dvhub_gate::modbus_sink::Endpoint {
    Arc::new(move || {
        let s = dvhub_drivers::sungrow::resolve_second_inverter(&config.effective());
        if !s.enabled {
            return None;
        }
        let conn = serde_json::json!({ "host": s.host, "port": s.port, "unitId": s.unit_id, "timeoutMs": s.timeout_ms });
        serde_json::from_value::<dvhub_config::profile::Conn>(conn).ok()
    })
}

/// Planungssicht: `ctx.ports.planning_battery` = `dvhub-sungrow` `SungrowPlanning` (ohne Sungrow fällt sie auf die
/// Mehr-GX-Sicht von `dvhub-grid` zurück), `ctx.ports.soc_hooks` = [`PlanungsKette`]. Zustand je Aufruf frisch
/// aus den Scheiben `victron`, `meter`, `ctrl`, `sungrowSecond`; Konfig = gültige Konfig.
pub fn wire_planning(ctx: &Ctx) {
    // Ohne Sungrow rechnet `dvhub-grid` den Planungs-Akku (Node `energyBalanceBattery`, Mehr-GX); Sungrow → `dvhub-sungrow`.
    let fallback: Arc<dyn dvhub_core::ports::PlanningBatteryView> = Arc::new(dvhub_grid::multi_gx_planning::PlanningView(ctx.clone()));
    let sungrow = Arc::new(sungrow_planning(ctx, Some(fallback)));
    ctx.ports.planning_battery.install(sungrow.clone());
    ctx.ports.soc_hooks.install(Arc::new(PlanungsKette {
        sungrow,
        grid: ctx.ports.grid_hooks.clone(),
        state: planning_state_fn(ctx),
        cfg: planning_cfg_fn(ctx),
    }));
}

fn planning_state_fn(ctx: &Ctx) -> dvhub_sungrow::planning::ValueFn {
    let hub = ctx.state.clone();
    Arc::new(move || {
        use dvhub_core::Slice;
        serde_json::json!({
            "victron": *hub.get(Slice::Victron),
            "meter": *hub.get(Slice::Meter),
            "ctrl": *hub.get(Slice::Ctrl),
            "sungrowSecond": *hub.get(Slice::SungrowSecond),
        })
    })
}

fn planning_cfg_fn(ctx: &Ctx) -> dvhub_sungrow::planning::ValueFn {
    let config = ctx.config.clone();
    Arc::new(move || config.effective().to_value())
}

/// Frist für `curtailment_compute` (Vorschau/Historie, `dvhub-history`): der Dienst kalibriert und rechnet das ganze Fenster.
const CURTAIL_COMPUTE_TIMEOUT: Duration = Duration::from_secs(30);

/// `dvhub-history`: den Schätz-Haken der Historie (`HistoryDeps::curtailment_estimate`) auf den `dvhub-actuators`-Dienst verdrahtet;
/// der Rechenbefehl `curtailment_compute` (`dvhub-actuators/src/curtailment_service.rs`, Bus-Ziel desselben) wie
/// die übrigen Adapter über den Bus. Dienst nicht da oder Fehler → `None` = PVGIS-Rückfall der Historie
/// (Node `history-runtime.js:1186-1219`).
fn wire_curtailment_estimate(ctx: &Ctx) {
    let c = ctx.clone();
    let hook: dvhub_history::history_runtime::CurtailmentEstimateFn =
        Arc::new(move |from: String, to: String, sections: Option<serde_json::Value>| {
            let c = c.clone();
            Box::pin(async move {
                // Node: `sections && cache ? { from, to, sections, cache } : { from, to }` — die Ablage liegt am Port
                // `history_cache` (`dvhub-history`), der Dienst holt sie selbst.
                let mut payload = serde_json::json!({ "from": from, "to": to });
                if let Some(sections) = sections.filter(|_| c.ports.history_cache.get().available()) {
                    payload["sections"] = sections;
                }
                let cmd = dvhub_core::Command::new("curtailment_compute", payload, dvhub_core::CommandOrigin::Internal("history"));
                match c.bus.call(dvhub_actuators::curtailment_service::BUS_TARGET, cmd, CURTAIL_COMPUTE_TIMEOUT).await {
                    Ok(v) => Some(v),
                    Err(e) => {
                        tracing::debug!(error = %e, "curtailment_compute fehlgeschlagen, PVGIS-Rückfall der Historie");
                        None
                    }
                }
            })
        });
    dvhub_history::history_runtime::set_curtailment_estimate(hook);
}

/// `dvhub-sungrow` `SungrowPlanning` aus dem Kontext. Monotone Zeit relativ zu einem festen Prozess-Ursprung: die Scheiben tragen
/// keine `$mono`-Marken (die stehen nur in der Takt-Kopie), dann rechnet `dvhub-sungrow` mit der Wanduhr wie Node ohne Marke.
pub fn sungrow_planning(
    ctx: &Ctx,
    fallback: Option<Arc<dyn dvhub_core::ports::PlanningBatteryView>>,
) -> dvhub_sungrow::planning::SungrowPlanning {
    let clock = ctx.clock.clone();
    let origin = clock.mono();
    dvhub_sungrow::planning::SungrowPlanning {
        state: planning_state_fn(ctx),
        cfg: planning_cfg_fn(ctx),
        now: Arc::new(move || dvhub_sungrow::planning::Now {
            wall_ms: clock.now_ms(),
            mono_ms: clock.mono().saturating_duration_since(origin).as_secs_f64() * 1000.0,
        }),
        fallback,
    }
}

/// `SocHooks`-Kette wie Node `multi-gx/planning.js`: mit Sungrow der `dvhub-sungrow`-Zweig, sonst der Mehr-GX-Zweig von `dvhub-grid`
/// ([`dvhub_core::ports::GridHooks::planning_soc_pct`]/`planning_min_soc_pct`, Vorgabe `victron.soc`/`primary`).
/// `floor_soc_pct` und `planning_cfg` rechnet `dvhub-sungrow` für beide Zweige selbst.
pub struct PlanungsKette {
    sungrow: Arc<dvhub_sungrow::planning::SungrowPlanning>,
    grid: dvhub_core::slot::Slot<dyn dvhub_core::ports::GridHooks>,
    state: dvhub_sungrow::planning::ValueFn,
    cfg: dvhub_sungrow::planning::ValueFn,
}

impl PlanungsKette {
    fn is_sungrow(&self) -> bool {
        dvhub_sungrow::planning::is_sungrow(&(self.state)(), &(self.cfg)())
    }
}

impl dvhub_core::ports::SocHooks for PlanungsKette {
    fn planning_soc_pct(&self, victron: &serde_json::Value) -> Option<serde_json::Value> {
        if self.is_sungrow() { self.sungrow.planning_soc_pct(victron) } else { self.grid.get().planning_soc_pct(victron) }
    }
    fn floor_soc_pct(&self, victron: &serde_json::Value) -> Option<serde_json::Value> {
        self.sungrow.floor_soc_pct(victron)
    }
    fn planning_cfg(&self, cfg: &serde_json::Value) -> Option<serde_json::Value> {
        self.sungrow.planning_cfg(cfg)
    }
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        if self.is_sungrow() {
            let s = &self.sungrow;
            dvhub_sungrow::planning::planning_min_soc_pct(&(s.state)(), &(s.cfg)(), (s.now)(), primary).unwrap_or(primary)
        } else {
            self.grid.get().planning_min_soc_pct(primary)
        }
    }
    /// Netzstrom-Zähler mit zweitem Sungrow-WR (P04-33): immer an den Sungrow-Teil durchreichen –
    /// Node `gridShareCapacityInput`/`gridSharePollTick` rufen `sungrowSystemCapacityInput`/`sungrowSlaveMissing`
    /// (grid-share-poll.js Z. 82–83, Z. 129) genauso unbedingt auf; die Zweig-Entscheidung (`aggregateTelemetry`,
    /// grid-share-poll.js Z. 48) trifft `dvhub-sungrow` selbst und liefert dann `None`/`false`.
    fn system_capacity_input(&self, cfg: &serde_json::Value, main_cap_wh: f64) -> Option<dvhub_core::ports::control::SystemCapacity> {
        self.sungrow.system_capacity_input(cfg, main_cap_wh)
    }
    fn second_inverter_missing(&self) -> bool {
        self.sungrow.second_inverter_missing()
    }
}

/// Typ des echten Tors in `serve`.
pub type EchtesTor = dvhub_gate::Gate<Arc<dvhub_gate::sinks::SinkRouter>, dvhub_core::SystemClock>;

/// Nach jedem Konfig-Speichern die Richtlinien aus der Konfig (`Policies::from_config`) neu ans Tor
/// geben – je Gerät (immer auch `inverter`, damit gestrichene Punkte verschwinden) über `set_device_policies`, das
/// Epochen und Besitz nur dort ändert, wo sich ein Ziel ändert. Node meldet die Punkte vor jedem Write neu an
/// (`inverterLegacyPolicy`); Rust baut sie beim Start und hier. Ist die neue Konfig nicht auswertbar, bleiben die alten
/// Richtlinien (Ereignis `gate_policies_error`).
pub fn tor_richtlinien_erneuern(ctx: &Ctx) {
    ctx.ports.config_saved.add(
        "torRichtlinien",
        Arc::new(TorRichtlinien {
            gate: ctx.gate.clone(),
            events: ctx.events.clone(),
            generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            lock: Arc::new(tokio::sync::Mutex::new(())),
        }),
    );
}

struct TorRichtlinien {
    gate: dvhub_core::GateHandle,
    events: dvhub_core::EventLog,
    /// Jüngstes Speichern gewinnt: eine ältere Aufgabe, die erst nach einer jüngeren die Sperre bekommt, verwirft sich.
    generation: Arc<std::sync::atomic::AtomicU64>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl dvhub_core::ports::ConfigSaved for TorRichtlinien {
    fn after_save(&self, _changed_paths: &[String], effective: &serde_json::Value) {
        use std::sync::atomic::Ordering;
        let eff = dvhub_config::EffectiveConfig::new(effective.clone());
        let policies = match dvhub_gate::Policies::from_config(&eff) {
            Ok(p) => p,
            Err(e) => {
                self.events.push("gate_policies_error", serde_json::json!({ "path": e.path, "error": e.msg }), dvhub_core::Severity::Error);
                return;
            }
        };
        let mut devices = policies.devices();
        devices.insert(dvhub_kern::regeltakt::INVERTER_DEVICE.to_string());
        let next: Vec<(String, std::collections::BTreeMap<String, dvhub_gate::PointPolicy>)> = devices
            .into_iter()
            .map(|d| {
                let points = policies.device_points(&d).into_iter().map(|(p, pol)| (p.to_string(), pol.clone())).collect();
                (d, points)
            })
            .collect();
        let my = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (gate, events, generation, lock) =
            (self.gate.clone(), self.events.clone(), Arc::clone(&self.generation), Arc::clone(&self.lock));
        let job = async move {
            let _g = lock.lock().await;
            if generation.load(Ordering::SeqCst) != my {
                return;
            }
            for (device, points) in next {
                if let Err(e) = gate.set_device_policies(&device, points).await {
                    events.push(
                        "gate_policies_error",
                        serde_json::json!({ "device": device, "error": format!("{e:?}") }),
                        dvhub_core::Severity::Error,
                    );
                }
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(job);
            }
            Err(_) => tracing::error!("Tor-Richtlinien nicht erneuert: keine Laufzeit"),
        }
    }
}

/// Ziel der Roh-Register-Writes ohne eigene Verbindung (Node `battery-actuator-host.js` `endpoint(cfg)`): je Aufruf
/// `victron.host/port/unitId/timeoutMs` aus der gültigen Konfig, damit ein geänderter Stand sofort gilt.
pub fn victron_endpoint(config: dvhub_core::ConfigHandle) -> dvhub_gate::modbus_sink::Endpoint {
    Arc::new(move || {
        let cfg = config.effective();
        let v = cfg.get("victron")?;
        let conn = serde_json::json!({
            "host": v.get("host"), "port": v.get("port"), "unitId": v.get("unitId"), "timeoutMs": v.get("timeoutMs"),
        });
        serde_json::from_value::<dvhub_config::profile::Conn>(conn).ok()
    })
}

/// Verteiler des echten Tors mit den Roh-Register-Senken der Akku-Aktuatoren:
/// unter jedem `battery-<name>` aller Aktuatoren, die `dvhub-actuators` baut, eine Modbus-Senke mit [`victron_endpoint`]. Ohne
/// diese Route antwortet das Tor `blocked_gate`/`no_sink`. Weitere Senken hängt [`echtes_tor_senken`] an.
pub fn battery_sink_router(ctx: &Ctx) -> anyhow::Result<dvhub_gate::sinks::SinkRouter> {
    let router = dvhub_gate::sinks::SinkRouter::new();
    let names = dvhub_actuators::battery_actuators::KNOWN
        .iter()
        .filter(|n| dvhub_actuators::host::supports(n))
        .map(|n| dvhub_actuators::host::gate_device(n));
    let opts = crate::tor_senken::modbus_optionen(&ctx.config);
    dvhub_gate::modbus_sink::attach_legacy_modbus(&router, names, victron_endpoint(ctx.config.clone()), &opts)?;
    Ok(router)
}

#[cfg(test)]
mod tests {
    /// Node `polling.js:1279/1311`: der Poll meldet `victron`-Proben an den Gesundheits-Tracker (Bank 13.12.: Zeile fehlte in
    /// `/api/integrations/health`, Herzschlag `null`).
    #[test]
    fn gesundheitssenke_nimmt_victron_proben() {
        use dvhub_core::ports::IntegrationHealthSink;
        let ctx = Ctx::for_tests(
            dvhub_core::empty_config(std::env::temp_dir().join("dvhub-gesundheit-victron.json")),
            Arc::new(dvhub_core::SystemClock),
            dvhub_core::Paths::from_config(std::path::Path::new("/nonexistent/config.json"), "/nonexistent".into(), "/nonexistent".into()),
        );
        P15IntegrationHealthSink(ctx.clone()).record("victron", true, 12);
        P15IntegrationHealthSink(ctx.clone()).record("nichts-bekanntes", true, 1);
        let snap = dvhub_api::integrations_health::tracker().snapshot(ctx.clock.now_ms());
        assert!(snap.contains_key("victron"), "{:?}", snap.keys().collect::<Vec<_>>());
        assert!(snap["victron"]["lastSampleAt"].is_string());
    }

    use super::*;
    use dvhub_core::http::RouteMeta;
    use std::collections::BTreeMap;

    fn ctx(public: PathBuf) -> Ctx {
        let mut paths = dvhub_core::Paths::for_tests("/x");
        paths.public_dir = public;
        Ctx::for_tests(dvhub_core::empty_config("/x/config.json"), Arc::new(dvhub_core::SystemClock), paths)
    }

    /// Jeder Akku-Aktuator hat im Verteiler seine Senke, das Ziel folgt der Konfig je Aufruf.
    #[test]
    fn akku_senken_unter_jedem_battery_namen_mit_endpunkt_aus_der_konfig() {
        let c = ctx(PathBuf::from("/x/public"));
        let router = battery_sink_router(&c).expect("verteiler");
        let want: BTreeSet<String> = dvhub_actuators::battery_actuators::KNOWN
            .iter()
            .filter(|n| dvhub_actuators::host::supports(n))
            .map(|n| dvhub_actuators::host::gate_device(n))
            .collect();
        assert!(want.contains("battery-solis") && want.len() >= 10, "{want:?}");
        assert_eq!(router.devices().into_iter().collect::<BTreeSet<_>>(), want);
        let ep = victron_endpoint(c.config.clone());
        assert_eq!(ep(), None, "leere Konfig: kein victron-Objekt");
        let mut next = dvhub_core::empty_config("/x/config.json");
        next.effective_config = serde_json::json!({"victron": {"host": "192.168.1.60", "port": 1502, "unitId": 100, "timeoutMs": 900}});
        c.config.publish(next);
        let conn = ep().expect("ziel");
        assert_eq!(
            (conn.host.as_deref(), conn.port, conn.unit_id, conn.timeout_ms),
            (Some("192.168.1.60"), Some(1502), Some(100), Some(900))
        );
    }

    /// Datenordner wie Node `DV_DATA_DIR`. Der Config-Ordner ist hier nicht beschreibbar
    /// (ein Pfad unter einer Datei – greift auch, wenn der Bau-Container als root läuft); mit `DV_DATA_DIR` landet
    /// `control_state.json` im Datenordner und der Not-Halt meldet `persisted: true` wie Node (`null`, wenn die Platte länger braucht
    /// als die Antwort warten darf), ohne bleibt `false`.
    #[tokio::test]
    async fn not_halt_speichert_im_datenordner_bei_nur_lesendem_config_ordner() {
        let root = std::env::temp_dir().join(format!("dvhub-datadir-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&root).await;
        tokio::fs::create_dir_all(root.join("data")).await.expect("mkdir");
        tokio::fs::write(root.join("cfg"), "keine Ordner").await.expect("datei statt ordner");
        let config = root.join("cfg").join("config.json");
        let lauf = |data: Option<PathBuf>| {
            let config = config.clone();
            async move {
                let paths = dvhub_core::Paths::from_config_with_data_dir(&config, PathBuf::from("/p"), PathBuf::from("/h"), data);
                let c = Ctx::for_tests(dvhub_core::empty_config(&config), Arc::new(dvhub_core::SystemClock), paths);
                let kern = dvhub_kern::regeltakt::Kern::new(c.clone());
                let (status, body) =
                    kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor { ip: None, ua: None, session: None }).await;
                (status, body["persisted"].clone(), c.paths.state_file("control_state.json"))
            }
        };
        let (status, persisted, file) = lauf(Some(root.join("data"))).await;
        assert!(status == 200 && (persisted == true || persisted.is_null()), "{status} {persisted}");
        for _ in 0..500 {
            if file.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(file, root.join("data").join("control_state.json"));
        let saved: serde_json::Value = serde_json::from_str(&tokio::fs::read_to_string(&file).await.expect("gespeichert")).expect("json");
        assert_eq!(saved["discretionaryWritesPaused"], true);
        // Gegenprobe: ohne DV_DATA_DIR (Config-Ordner) nicht speicherbar.
        let (_, persisted, _) = lauf(None).await;
        assert_eq!(persisted, serde_json::json!(false));
        let _ = tokio::fs::remove_dir_all(&root).await;
    }

    /// Je my-PV-Heizstab der Konfig eine Senke `mypv-<id>` (sonst endet jeder Heizstab-Write an der
    /// fehlenden Senke); nach dem Speichern kommen neue hinzu, vorhandene bleiben einmalig.
    #[test]
    fn heizstab_senken_aus_der_konfig() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-mypv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        let heizstab = |id: &str, host: &str| {
            serde_json::json!({"schedulable": true, "id": id, "name": id, "kind": "modulating", "plan": {"maxPowerW": 3000},
                "endpoint": {"type": "mypv", "host": host, "port": 502, "unit": 1}})
        };
        let v = serde_json::json!({"victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false}, "devices": [heizstab("h1", "127.0.0.1")]});
        std::fs::write(&cfg, v.to_string()).expect("schreiben");
        let opts = ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        };
        let ctx = build_ctx(&opts).expect("ctx");
        let router = echtes_tor_senken(&ctx).expect("senken");
        assert!(router.devices().contains(&"mypv-h1".to_string()), "{:?}", router.devices());
        let mut next = dvhub_core::empty_config(&cfg);
        next.effective_config = serde_json::json!({"devices": [heizstab("h1", "127.0.0.1"), heizstab("h2", "127.0.0.2")]});
        ctx.config.publish(next);
        assert_eq!(attach_mypv(&router, &ctx.config), 1, "nur h2 neu");
        assert_eq!(attach_mypv(&router, &ctx.config), 0, "keine Doppel-Senke");
        assert!(router.devices().contains(&"mypv-h2".to_string()));
        // `echtes_tor` hängt den Nachzug nach dem Speichern ein.
        let _tor = echtes_tor(&ctx).expect("tor");
        assert!(ctx.ports.config_saved.names().contains(&"mypv-senken".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (Stolperdraht): der Sungrow-Dienst hüllt beim Start den Akku-Host von `dvhub-actuators` in
    /// `ctx.ports.battery` ein – das geht nur, wenn `dvhub-actuators` vorher startet (gleiche Phase, Reihenfolge in
    /// [`package_services`]); beide Stopp-Stufe `Release`, `dvhub-sungrow` stoppt zuerst (umgekehrte Startfolge, Node
    /// `server.js:3634/3637`).
    #[tokio::test]
    async fn sungrow_dienst_startet_nach_dem_akku_host() {
        use dvhub_core::service::StopStage;
        let dir = std::env::temp_dir().join(format!("dvhub-serve-p07-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, r#"{"victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false}}"#).expect("schreiben");
        let opts = ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        };
        let ctx = build_ctx(&opts).expect("ctx");
        let svcs = package_services(&ctx);
        let pos = |n: &str| svcs.iter().position(|s| s.name() == n).unwrap_or_else(|| panic!("Dienst {n} fehlt"));
        let (p06, p07) = (pos("batteryActuators"), pos("sungrowEms"));
        assert!(p06 < p07, "P06 muss vor P07 starten");
        assert_eq!(svcs[p06].phase(), svcs[p07].phase());
        assert_eq!((svcs[p06].stop_stage(), svcs[p07].stop_stage()), (StopStage::Release, StopStage::Release));
        svcs[p06].clone().start(ctx.clone()).await.expect("P06");
        svcs[p07].clone().start(ctx.clone()).await.expect("P07");
        let b = ctx.ports.battery.get();
        assert!(b.supports("sungrow-ems") && b.supports("deye-hp3"), "Sungrow und Akku-Host beide erreichbar");
        svcs[p07].stop().await;
        svcs[p06].stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (Entscheidung Koordinator): die Scheibe `sungrowSecond` schreibt `dvhub-read` (Poller), `dvhub-sungrow` liest nur. Startet
    /// `dvhub-sungrow` zuerst und hätte die Scheibe beansprucht, scheiterte der Poller mit `AlreadyClaimed`.
    #[tokio::test]
    async fn scheibe_sungrow_second_gehoert_dem_poller() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-p05-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, r#"{"victron": {"host": "127.0.0.1", "port": 1}, "telemetry": {"enabled": false}}"#).expect("schreiben");
        let opts = ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        };
        let ctx = build_ctx(&opts).expect("ctx");
        assert_eq!(dvhub_core::Slice::SungrowSecond.owner(), "P05");
        assert!(ctx.ports.pvnode_backfill.get().available(), "WUNSCH-P12-5: Nachimport in build_ctx verdrahtet");
        let svcs = package_services(&ctx);
        let pick = |n: &str| svcs.iter().find(|s| s.name() == n).unwrap_or_else(|| panic!("Dienst {n} fehlt")).clone();
        let (p07, p05) = (pick("sungrowEms"), pick("poller"));
        p07.clone().start(ctx.clone()).await.expect("P07");
        p05.clone().start(ctx.clone()).await.expect("P05 beansprucht sungrowSecond (P07 darf nicht)");
        assert!(ctx.state.writer(dvhub_core::Slice::SungrowSecond).is_err(), "Scheibe gehört jetzt dem Poller");
        p07.stop().await;
        p05.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ungeprüft laut `dvhub-kern` (Ansage Koordinator): DV-Server Ende-zu-Ende mit dem echten Kern im serve-Verbund. Ein
    /// DV-Befehl per Modbus FC16 (Adresse 0 = 0000 0000, Node `fc16_addr0_0000`) erreicht über den Bus den Regeltakt
    /// (`forcedOff`), Adresse 3 = 0 hebt ihn auf. Dazu: der Server meldet das
    /// Lauschen an die Hörer am Port `modbus_listen` (Tunnel-Umleitung) und `/api/integrations` liest `modbusListen`.
    #[tokio::test]
    async fn dv_server_erreicht_den_echten_kern() {
        use dvhub_core::ports::{LicenseStatus, LicenseView, ModbusListen, ProActiveListener};
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        struct Pro;
        impl LicenseView for Pro {
            fn status(&self) -> LicenseStatus {
                LicenseStatus { pro: true, ..Default::default() }
            }
            fn on_pro_active_change(&self, _cb: ProActiveListener) {}
        }
        #[derive(Default)]
        struct Hoerer(std::sync::Mutex<Vec<(u16, u16, bool)>>);
        impl ModbusListen for Hoerer {
            fn on_listen(&self, r: u16, p: u16, f: bool) {
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((r, p, f));
            }
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").expect("binden").local_addr().expect("Adresse").port();
        let dir = std::env::temp_dir().join(format!("dvhub-serve-dv-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        let raw = json!({"victron": {"host": "127.0.0.1", "port": 1}, "telemetry": {"enabled": false},
            "modbusListenHost": "127.0.0.1", "modbusListenPort": port});
        std::fs::write(&cfg, raw.to_string()).expect("schreiben");
        let opts = ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        };
        let mut ctx = build_ctx(&opts).expect("ctx");
        ctx.license = Arc::new(Pro);
        let hoerer = Arc::new(Hoerer::default());
        ctx.ports.modbus_listen.add("test", hoerer.clone());
        let svcs = package_services(&ctx);
        let pick = |n: &str| svcs.iter().find(|s| s.name() == n).unwrap_or_else(|| panic!("Dienst {n} fehlt")).clone();
        let (kern, dv) = (pick("scheduler"), pick("dv-modbus"));
        kern.clone().start(ctx.clone()).await.expect("Kern");
        dv.clone().start(ctx.clone()).await.expect("DV");
        let mut sock = None;
        for _ in 0..200 {
            if let Ok(s) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                sock = Some(s);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let mut sock = sock.expect("DV-Server lauscht");
        assert_eq!(*hoerer.0.lock().expect("Sperre"), vec![(port, port, false)], "Hörer am Port modbus_listen gerufen");
        let hooks = crate::fassade::DienstHaken(ctx.clone());
        let listen = dvhub_api::hooks::ServiceHooks::lookup(&hooks, "modbusListen").expect("modbusListen");
        assert_eq!((listen["ok"].clone(), listen["port"].clone()), (json!(true), json!(port)), "{listen}");
        let forced = || ctx.ports.ctrl_view.get().get("forcedOff");
        assert_ne!(forced(), Some(json!(true)));
        // FC16 an Adresse 0, zwei Register 0000 0000 (Node: DV-Abregelung).
        let fc16 = |tid: u8, addr: u8, data: &[u8]| {
            let mut f = vec![0, tid, 0, 0, 0, (7 + data.len()) as u8, 1, 0x10, 0, addr, 0, (data.len() / 2) as u8, data.len() as u8];
            f.extend_from_slice(data);
            f
        };
        let mut antw = [0u8; 64];
        sock.write_all(&fc16(1, 0, &[0, 0, 0, 0])).await.expect("senden");
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), sock.read(&mut antw)).await.expect("Antwort").expect("lesen");
        assert_eq!(antw[7], 0x10, "FC16 bestätigt: {:02x?}", &antw[..n]);
        let mut ok = false;
        for _ in 0..300 {
            if forced() == Some(json!(true)) {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ok, "DV-Abregelung kommt im echten Kern an (forcedOff)");
        sock.write_all(&fc16(2, 3, &[0, 0])).await.expect("senden");
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), sock.read(&mut antw)).await;
        let mut ok = false;
        for _ in 0..300 {
            if forced() == Some(json!(false)) {
                ok = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ok, "Freigabe (Adresse 3 = 0) hebt forcedOff im Kern auf");
        dv.stop().await;
        kern.stop().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Jede Paket-Route steht so in `schema/routes.json` (Methode, Pfad, Paket, Auth, LAN-Gruppe, Pro).
    #[test]
    fn paket_routen_passen_zum_schema() {
        let c = ctx("/x/public".into());
        let schema: BTreeMap<(String, String), SchemaRoute> =
            schema_routes().expect("schema").into_iter().map(|s| ((s.method.clone(), s.path.clone()), s)).collect();
        // Auffang-Antworten (Node: Zweig-Ende 404/405/503 unter einem Präfix) sind keine eigenen Routen; geschützt sein
        // müssen sie trotzdem wie ihr Zweig.
        let (auffang, provided): (Vec<_>, Vec<_>) = package_routes(&c).into_iter().partition(|r| {
            let p = r.meta.path.as_str();
            (p == "/api/mobile-link/" || ["/api/ortsnetz/", "/api/datenspende/", "/api/installer"].iter().any(|z| p.starts_with(z)))
                && !schema.contains_key(&(r.meta.method.to_string(), p.to_string()))
        });
        assert!(!provided.is_empty());
        for r in &auffang {
            assert!(matches!(r.meta.auth, AuthClass::LanOrToken | AuthClass::Installer), "{} offen", r.meta.path.as_str());
        }
        for r in &provided {
            let m: &RouteMeta = &r.meta;
            let key = (m.method.to_string(), m.path.as_str().to_string());
            let s = schema.get(&key).unwrap_or_else(|| panic!("nicht im Schema: {key:?}"));
            assert_eq!(s.package, m.package, "{key:?}");
            assert_eq!(auth_class(&s.auth), Some(m.auth), "{key:?}");
            assert_eq!(s.lan_group.as_deref(), m.lan_group, "{key:?}");
            assert_eq!(s.pro.as_deref(), m.pro, "{key:?}");
        }
        let ph = placeholders(&provided, &schema.values().cloned().collect::<Vec<_>>()).expect("platzhalter");
        assert_eq!(ph.len() + provided.len(), schema.len(), "jede Schema-Route genau einmal");
        assert!(RouteTable::new(provided.into_iter().chain(auffang).chain(ph).collect()).is_ok(), "keine doppelte Route");
    }

    #[test]
    fn optionen() {
        let a: Vec<String> =
            ["--config", "/c/config.json", "--listen", "127.0.0.1:18741", "--public", "/p"].iter().map(|s| s.to_string()).collect();
        let o = ServeOpts::parse(&a).expect("ok");
        assert_eq!(o.config, PathBuf::from("/c/config.json"));
        assert_eq!(o.listen, Some("127.0.0.1:18741".parse().expect("addr")));
        assert!(ServeOpts::parse(&["--listen".to_string()]).is_err());
        assert!(ServeOpts::parse(&["--quatsch".to_string()]).is_err());
        // Steuern ist die Vorgabe wie in Node; nur `DVHUB_READ_ONLY=1` nimmt es weg.
        assert_eq!(o.echtes_tor, std::env::var("DVHUB_READ_ONLY").ok().as_deref() != Some("1"));
    }

    /// `echtes_tor: false` (Lese-Modus): Lese-Tor. Sonst: das echte Tor (Lauf-Zulassungen vom Tor, Richtlinien aus der Konfig,
    /// Senke `inverter`); Not-Halt in beiden Fällen über `ctx.gate`. Kein Write verlässt den Test: das echte Tor wird
    /// vor dem ersten Write auf Nur-Lesen gestellt.
    #[tokio::test]
    async fn echtes_tor_ausser_im_lese_modus() {
        use dvhub_gate::ConstraintSet;
        use dvhub_record::write::{Action, EngValue, Kind, Loop, Outcome, Tick};
        let dir = std::env::temp_dir().join(format!("dvhub-serve-tor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        std::fs::write(
            &cfg,
            r#"{"victron": {"host": "127.0.0.1", "port": 1, "unitId": 100},
                "controlWrite": {"maxDischargeW": {"enabled": true, "address": 2704}},
                "telemetry": {"enabled": false}}"#,
        )
        .expect("schreiben");
        let opts = |echt: bool| ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: echt,
        };
        let op = || dvhub_gate::GateOp {
            device: "inverter".into(),
            point: "maxDischargeW".into(),
            value: EngValue::Number(2000.0),
            requested: None,
            source: "test".into(),
            kind: Kind::Write,
            action: Action::Command,
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Eval, seq: 1 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        };
        let wire = || dvhub_core::LegacyWire {
            func: dvhub_core::LegacyFn::WriteSingle,
            address: 2704,
            words: vec![2000],
            unit: None,
            target: None,
        };

        // Lese-Modus: Lese-Tor – keine Zulassung vom Tor, jeder Write `blocked_readonly`
        let lese = build_ctx(&opts(false)).expect("ctx").gate;
        assert!(lese.is_read_only());
        assert_eq!(lese.admit_legacy_run("inverter", None).serial, 0);
        assert_eq!(lese.submit_legacy(op(), wire(), None).await.outcome, Outcome::BlockedReadonly);
        assert!(!lese.enter_halt("test", Tick { loop_: Loop::Event, seq: 0 }).await.already_halted);
        assert!(lese.is_halted());

        // Vorgabe: echtes Tor
        let echt = build_ctx(&opts(true)).expect("ctx").gate;
        echt.force_read_only();
        assert!(echt.is_read_only());
        let run = echt.admit_legacy_run("inverter", None);
        assert!(run.serial > 0, "Zulassung vom echten Tor");
        echt.set_release("inverter", dvhub_gate::ReleaseState::Open);
        let r = echt.submit_legacy(op(), wire(), Some(&run)).await;
        assert_eq!((r.outcome, r.detail.as_deref()), (Outcome::BlockedReadonly, Some("read_only")), "{r:?}");
        assert!(!echt.enter_halt("test", Tick { loop_: Loop::Event, seq: 0 }).await.already_halted);
        assert!(echt.is_halted());
        assert!(echt.resume("test").await);
        assert!(!echt.is_halted());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (sicherheitsrelevant): in `serve` verbindet der Dienst `mqttCrossCheck` (`dvhub-read`) über den
    /// Kern-Port mit dem Kreuzprobe-Wächter (`dvhub-watch`) – Abo und Keepalive am Broker, Status `connected`. Ohne Anschluss
    /// verband der Client nie, und die Kreuzprobe meldete nur `mqtt_crosscheck_unwired`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    // Prozessweite Plätze der Dienste (Wächter, Haken): solche Tests laufen nacheinander.
    #[allow(clippy::await_holding_lock)]
    async fn kreuzprobe_verbindet_ueber_den_kern_port() {
        let _g = crate::fassade::haken_mqtt_tests::HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let b = dvhub_read::mqtt_broker::MiniBroker::start(0).await.expect("broker");
        let port = b.local_addr().port();
        let dir = std::env::temp_dir().join(format!("dvhub-serve-kreuz-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        let text = serde_json::json!({
            "updateChannel": "dev", "telemetry": {"enabled": false},
            "victron": {"host": "127.0.0.1", "mqttCrossCheck": {
                "enabled": true, "broker": format!("mqtt://127.0.0.1:{port}"), "portalId": "p00x", "keepaliveMs": 5000}}
        });
        std::fs::write(&cfg, text.to_string()).expect("schreiben");
        let ctx = build_ctx(&ServeOpts {
            config: cfg,
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        })
        .expect("ctx");
        assert!(!ctx.ports.crosscheck_wire.get().available(), "vor dem Wächter-Start kein Anschluss");
        let svc = package_services(&ctx).into_iter().find(|s| s.name() == "mqttCrossCheck").expect("dienst mqttCrossCheck");
        svc.clone().start(ctx.clone()).await.expect("start");
        // Der Wächter trägt sich später ein (Dienst `feedInCap`, Phase Safety → hier nach dem Client-Start).
        dvhub_watch::poll_takt::install(&ctx);
        let h = dvhub_watch::poll_takt::crosscheck().expect("wächter");
        let mut ok = false;
        for _ in 0..250 {
            if h.status()["connected"] == serde_json::json!(true) && b.client_count() >= 1 {
                ok = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ok, "Kreuzprobe nicht verbunden: {}", h.status());
        assert!(ctx.events.recent(50).iter().any(|e| e.event == "mqtt_crosscheck_connected"));
        svc.stop().await;
        let mut zu = false;
        for _ in 0..250 {
            if h.status()["connected"] == serde_json::json!(false) {
                zu = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(zu, "nach dem Stopp getrennt: {}", h.status());
        b.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Entscheidung vom 09.12.: Heizstab und Geräte (Dienst `devices`, `dvhub-devices`) schreiben über den freien Weg des echten
    /// Tors; die Klassen `heater`/`devices` sind freigegeben, aber wie Node nur mit Richtlinie je Punkt.
    #[tokio::test]
    async fn echtes_tor_gibt_heizstab_und_geraete_nur_mit_richtlinie_frei() {
        use dvhub_gate::{NeutralPolicy, PointPolicy, RawCall, SinkAck, SinkError, TargetClass};
        use dvhub_record::write::{EngValue, Kind, Loop, Outcome, TargetKind, Tick, Wire};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = std::env::temp_dir().join(format!("dvhub-serve-heizstab-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, r#"{"victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false}}"#).expect("schreiben");
        let ctx = build_ctx(&ServeOpts {
            config: cfg,
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        })
        .expect("ctx");
        let tor: dvhub_core::GateHandle = echtes_tor(&ctx).expect("tor");
        let n = Arc::new(AtomicUsize::new(0));
        let call = |n: &Arc<AtomicUsize>| {
            let n = n.clone();
            RawCall {
                kind: TargetKind::Http,
                wire: Wire { url: Some("http://192.0.2.50/control.html?power=1000".into()), ..Wire::default() },
                send: Box::new(move || -> dvhub_gate::sinks::BoxFut<'static, Result<SinkAck, SinkError>> {
                    Box::pin(async move {
                        n.fetch_add(1, Ordering::SeqCst);
                        Ok(SinkAck::acked())
                    })
                }),
            }
        };
        let op = |device: &str, point: &str| dvhub_gate::GateOp {
            device: device.into(),
            point: point.into(),
            value: EngValue::Number(1000.0),
            requested: None,
            source: "devices".into(),
            kind: Kind::Write,
            action: dvhub_gate::Action::Command,
            lease: None,
            constraints: dvhub_gate::ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Event, seq: 1 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        };
        let pol = |class: TargetClass| PointPolicy {
            class,
            resource: "load".into(),
            order: dvhub_gate::DEFAULT_ORDER,
            neutral: NeutralPolicy::Never,
            tolerance: 0.5,
            unit: Some("W".into()),
            target_kind: TargetKind::Http,
            write: None,
            floor: false,
        };
        for (device, class) in [("mypv-1", TargetClass::Heater), ("shelly-1", TargetClass::Devices)] {
            tor.set_release(device, dvhub_gate::ReleaseState::Open);
            // Ohne Richtlinie: nichts.
            let r = tor.submit_raw(op(device, "powerW"), call(&n), None).await;
            assert_eq!(r.detail.as_deref(), Some("unknown_target"), "{device}: {r:?}");
            tor.set_device_policies(device, [("powerW".to_string(), pol(class))].into_iter().collect()).await.expect("richtlinie");
            let r = tor.submit_raw(op(device, "powerW"), call(&n), None).await;
            assert_eq!(r.outcome, Outcome::Ok, "{device}: {r:?}");
        }
        assert_eq!(n.load(Ordering::SeqCst), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Das echte Tor hat die Senken `inverter`, `wallbox` und die Akku-Aktuatoren.
    #[test]
    fn echtes_tor_hat_wallbox_senke() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-wb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, r#"{"victron": {"host": "127.0.0.1"}, "telemetry": {"enabled": false}}"#).expect("schreiben");
        let ctx = build_ctx(&ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        })
        .expect("ctx");
        let devices = echtes_tor_senken(&ctx).expect("senken").devices();
        assert!(devices.iter().any(|d| d == "wallbox") && devices.iter().any(|d| d == "inverter"), "{devices:?}");
        assert!(devices.iter().any(|d| d.starts_with("battery-")), "{devices:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (sicherheitsrelevant): Sungrow-Master und -Slave haben je eine Senke; der Rückfall-Endpunkt
    /// des Slaves ist nur `sungrow.secondInverter`, nie die Master-GX – ohne zweiten WR gibt es kein Slave-Ziel.
    #[test]
    fn sungrow_senken_slave_nie_an_den_master() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-sg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        let opts = |cfg: &std::path::Path| ServeOpts {
            config: cfg.to_path_buf(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        };
        std::fs::write(
            &cfg,
            r#"{"victron": {"host": "10.9.9.1", "port": 502, "unitId": 1}, "sungrow": {"secondInverter": {"host": "10.9.9.2", "port": 1502, "unitId": 3}}, "telemetry": {"enabled": false}}"#,
        )
        .expect("schreiben");
        let ctx = build_ctx(&opts(&cfg)).expect("ctx");
        let devices = echtes_tor_senken(&ctx).expect("senken").devices();
        for d in ["sungrow-master", "sungrow-slave"] {
            assert!(devices.iter().any(|x| x == d), "{d} fehlt: {devices:?}");
        }
        let slave = sungrow_slave_endpoint(ctx.config.clone())().expect("slave-ziel");
        assert_eq!((slave.host.as_deref(), slave.port, slave.unit_id), (Some("10.9.9.2"), Some(1502), Some(3)));
        assert_eq!(victron_endpoint(ctx.config.clone())().and_then(|c| c.host).as_deref(), Some("10.9.9.1"));
        std::fs::write(&cfg, r#"{"victron": {"host": "10.9.9.1"}, "telemetry": {"enabled": false}}"#).expect("schreiben");
        let ctx = build_ctx(&opts(&cfg)).expect("ctx");
        assert_eq!(sungrow_slave_endpoint(ctx.config.clone())(), None, "ohne zweiten WR kein Slave-Ziel");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `soc_hooks`/`planning_battery` sind verdrahtet; ohne Sungrow fragt die Kette den
    /// Mehr-GX-Zweig (`GridHooks`), mit Sungrow rechnet `dvhub-sungrow` (Geräte-Min-SoC + Puffer über dem primären Wert).
    #[test]
    fn planungskette_sungrow_sonst_mehr_gx() {
        struct ZweiteGx;
        impl dvhub_core::ports::GridHooks for ZweiteGx {
            fn planning_soc_pct(&self, _victron: &serde_json::Value) -> Option<serde_json::Value> {
                Some(serde_json::json!(77))
            }
            fn planning_min_soc_pct(&self, _primary: f64) -> f64 {
                33.0
            }
        }
        let c = ctx(PathBuf::from("/x/public"));
        wire_planning(&c);
        c.ports.grid_hooks.install(Arc::new(ZweiteGx));
        let victron = serde_json::json!({"soc": 50});
        let hooks = c.ports.soc_hooks.get();
        assert_eq!(hooks.planning_soc_pct(&victron), Some(serde_json::json!(77)), "ohne Sungrow: Mehr-GX");
        assert_eq!(hooks.planning_min_soc_pct(10.0), 33.0);
        // Ohne Sungrow liefert der `dvhub-grid`-Rückfall (Node `energyBalanceBattery`) den Victron-SoC.
        let w = c.state.writer(dvhub_core::Slice::Victron).expect("writer");
        w.set(serde_json::json!({"soc": 50}));
        let pb = c.ports.planning_battery.get().planning_battery().expect("Rückfall P04 ohne Sungrow");
        assert_eq!(pb.soc_pct, Some(50.0));
        // Sungrow über die gelesene Geräte-Kennung (Node `isSungrow`): max(primär 10, Geräte-Min-SoC 15 + Puffer).
        w.set(serde_json::json!({"soc": 50, "device": {"vendor": "sungrow", "minSocPctDevice": 15}}));
        let buffer = dvhub_sungrow::sungrow::sungrow_soc_floor_buffer_pct(&c.config.effective());
        assert_eq!(hooks.planning_min_soc_pct(10.0), 15.0 + buffer, "Sungrow-Zweig: Geräte-Min-SoC + Puffer");
        assert_ne!(hooks.planning_soc_pct(&victron), Some(serde_json::json!(77)), "Sungrow-Zweig, nicht Mehr-GX");
    }

    /// (sicherheitsrelevant), Stolperdraht: `/api/support/bundle` antwortet 200 und enthält weder
    /// Token noch Passwort der Konfig (ohne Schwärzer wäre es 503).
    #[tokio::test]
    async fn support_paket_nie_ungeschwaerzt() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-p16-7-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.expect("mkdir");
        let cfg = dir.join("config.json");
        let raw = serde_json::json!({"apiToken": "example-tok", "mqtt": {"password": "example-pw"}, "telemetry": {"enabled": false}});
        tokio::fs::write(&cfg, raw.to_string()).await.expect("schreiben");
        let c = build_ctx(&ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        })
        .expect("ctx");
        let (router, _, _) = build_router(&c, Arc::new(dh::LoopbackOnly)).expect("router");
        let router = dvhub_api::server::wrap(router, c.clone(), None);
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let ls = dvhub_api::server::start(&c, http, router, None).await.expect("start");
        let r = reqwest::Client::new()
            .get(format!("http://{}/api/support/bundle", ls.http))
            .header("authorization", "Bearer example-tok")
            .send()
            .await
            .expect("get");
        let status = r.status().as_u16();
        let text = r.text().await.unwrap_or_default();
        assert_eq!(status, 200, "Support-Paket: {text}");
        for geheim in ["example-tok", "example-pw"] {
            assert!(!text.contains(geheim), "Support-Paket gibt {geheim} heraus");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// (sicherheitsrelevant), Stolperdraht für `dvhub-kern`: mit `x-dvhub-client: mobile-link` gibt
    /// `/api/schedule/automation/config` nie Standort/Stufen/Engine heraus und nimmt sie nie an (Node
    /// `routes-api.js:9179/9210`, `dvhub_core::mobile_automation`). Die Route liefert Antwort (Bus `sma`,
    /// ohne Dienst 501); die schmale Sicht erzwingt `mobile_view` (`crates/dvhub-kern/src/routes.rs:137-153`) immer.
    #[tokio::test]
    async fn app_kennung_bekommt_nur_die_schmale_automatik_sicht() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-p17-3-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.expect("mkdir");
        let cfg = dir.join("config.json");
        let sma = serde_json::json!({
            "enabled": true, "minSocPct": 20, "location": { "latitude": 52.123_45, "longitude": 13.987_65 },
            "stages": [{ "geheim": "stufe" }], "engine": "geheim-engine",
        });
        let raw = serde_json::json!({ "schedule": { "smallMarketAutomation": sma }, "telemetry": { "enabled": false } });
        tokio::fs::write(&cfg, raw.to_string()).await.expect("schreiben");
        let c = build_ctx(&ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: false,
        })
        .expect("ctx");
        let (router, _, _) = build_router(&c, Arc::new(dh::LoopbackOnly)).expect("router");
        let router = dvhub_api::server::wrap(router, c.clone(), None);
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let ls = dvhub_api::server::start(&c, http, router, None).await.expect("start");
        let url = format!("http://{}/api/schedule/automation/config", ls.http);
        let client = reqwest::Client::new();
        let r = client.get(&url).header("x-dvhub-client", "mobile-link").send().await.expect("get");
        let status = r.status().as_u16();
        let text = r.text().await.unwrap_or_default();
        for geheim in ["52.12345", "13.98765", "latitude", "stages", "geheim"] {
            assert!(!text.contains(geheim), "GET gibt {geheim} heraus ({status}): {text}");
        }
        if status == 200 {
            let v: serde_json::Value = serde_json::from_str(&text).expect("json");
            let erlaubt = dvhub_core::mobile_automation::MOBILE_AUTOMATION_KEYS;
            for k in v["config"].as_object().expect("config").keys() {
                assert!(erlaubt.contains(&k.as_str()) || k == "maxDischargeFromPlant", "Feld {k} in der App-Sicht");
            }
        }
        let vorher = c.config.effective()["schedule"]["smallMarketAutomation"].clone();
        let body = serde_json::json!({ "enabled": true, "location": { "latitude": 1.5 }, "engine": "fremd" });
        let r = client.post(&url).header("x-dvhub-client", "mobile-link").json(&body).send().await.expect("post");
        let status = r.status().as_u16();
        let text = r.text().await.unwrap_or_default();
        assert!(status != 200, "POST mit location/engine angenommen: {text}");
        let eff = c.config.effective();
        assert_eq!(eff["schedule"]["smallMarketAutomation"], vorher, "App hat die Automatik geändert");
        ls.shutdown(Duration::from_secs(2)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// Mit dem echten Tor erneuert ein Konfig-Speichern die Richtlinien des Geräts `inverter`
    /// (Node meldet die Punkte vor jedem Write neu an). Ein neu eingerichteter Punkt wird danach vom Tor angenommen
    /// (hier bis `blocked_readonly`, das Tor ist nur lesend), ein gestrichener verschwindet.
    #[tokio::test]
    async fn echtes_tor_erneuert_richtlinien_nach_konfig_speichern() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-tor-neu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let cfg = dir.join("config.json");
        // Das Schreibziel kommt aus dem Hersteller-Profil (Adresse, Port, Unit-ID) und `victron.host`: ein anderer Host
        // ändert jede Richtlinie des Geräts `inverter`.
        let schreib = |host: &str| {
            std::fs::write(&cfg, format!(r#"{{"victron": {{"host": "{host}"}}, "telemetry": {{"enabled": false}}}}"#)).expect("schreiben")
        };
        schreib("127.0.0.1");
        let opts = |echt| ServeOpts {
            config: cfg.clone(),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: echt,
        };
        // build_ctx trägt den Haken nur mit dem Schalter ein.
        assert!(build_ctx(&opts(true)).expect("ctx").ports.config_saved.names().contains(&"torRichtlinien".to_string()));
        assert!(!build_ctx(&opts(false)).expect("ctx").ports.config_saved.names().contains(&"torRichtlinien".to_string()));
        // Gleiche Verdrahtung wie build_ctx, mit Zugriff auf das konkrete Tor.
        let mut ctx = build_ctx(&opts(false)).expect("ctx");
        let tor = echtes_tor(&ctx).expect("tor");
        ctx.gate = tor.clone();
        tor_richtlinien_erneuern(&ctx);
        let ziel = || tor.policies().get("inverter", "maxDischargeW").map(|p| format!("{p:?}")).unwrap_or_default();
        assert!(ziel().contains("host: Some(\"127.0.0.1\")"), "{}", ziel());

        // Speichern: anderer Host.
        schreib("127.0.0.2");
        ctx.config.reload_from_disk().expect("neu laden");
        let eff = ctx.config.effective();
        for h in ctx.ports.config_saved.all() {
            h.after_save(&["victron.host".to_string()], &eff);
        }
        for _ in 0..200 {
            if ziel().contains("host: Some(\"127.0.0.2\")") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(ziel().contains("host: Some(\"127.0.0.2\")"), "Richtlinie nach dem Speichern: {}", ziel());

        // Nicht auswertbare Konfig: alte Richtlinien bleiben (Ereignis statt Löschen, keine Panik).
        for h in ctx.ports.config_saved.all() {
            h.after_save(&[], &serde_json::json!({ "controlWrite": "kaputt" }));
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(ziel().contains("host: Some(\"127.0.0.2\")"), "Richtlinien nach kaputter Konfig: {}", ziel());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `device_offline` sieht die Geräte aus dem Geräte-Dienst (der Port wird erst nach `wire_ops`
    /// belegt), nicht eine leere Liste.
    #[tokio::test]
    async fn benachrichtigung_device_offline_bekommt_die_geraeteliste() {
        struct Dienst;
        #[async_trait::async_trait]
        impl dvhub_core::ports::DeviceServiceView for Dienst {
            fn devices(&self) -> Option<Vec<serde_json::Value>> {
                Some(vec![serde_json::json!({ "id": "d1", "online": false, "lastSeen": 1 })])
            }
        }
        let mut c = ctx(PathBuf::from("/x/public"));
        // Eigener Dienst statt `TUNNEL_NOTIFY`: den überschreiben gleichzeitig laufende Tests.
        let notes = wire_ops(&mut c);
        c.ports.device_service.install(Arc::new(Dienst));
        assert_eq!(notes.device_list().len(), 1, "Geräteliste muss aus dem Port kommen");
    }

    /// (sicherheitsrelevant): eine Einwilligung über den Fern-Support-Listener lehnen auch die
    /// `dvhub-ops`-Routen ab (Node `denySupportConsent`), über den normalen Listener nicht. Ohne angemeldete Markierung
    /// hielte `dvhub-ops` jede Anfrage für „nicht Tunnel“ und ließe sie durch.
    #[tokio::test]
    async fn fern_support_einwilligung_auch_bei_p16_routen_abgelehnt() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-p16-4-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.expect("mkdir");
        let c = ctx(dir.clone());
        // Ortsnetz-Teil wie der Dienst ihn setzt, ohne Takt (kein Außenverkehr).
        dvhub_ops::ortsnetz::install_global(dvhub_ops::ortsnetz::Ortsnetz::new(
            c.clone(),
            Arc::new(dvhub_ops::notifications::HttpPoster(c.http.clone())),
        ));
        let (router, _, _) = build_router(&c, Arc::new(dh::LoopbackOnly)).expect("router");
        let router = dvhub_api::server::wrap(router, c.clone(), None);
        let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let ls = dvhub_api::server::start(&c, http, router, Some(0)).await.expect("start");
        let support = ls.support.expect("Support-Listener");
        let post = |addr: SocketAddr| {
            let token = c.ports.ui_nonce.issue();
            async move {
                let r = reqwest::Client::new()
                    .post(format!("http://{addr}/api/ortsnetz/settings"))
                    .json(&serde_json::json!({ "enabled": true, "uiToken": token }))
                    .send()
                    .await
                    .expect("antwort");
                let status = r.status().as_u16();
                (status, r.json::<serde_json::Value>().await.unwrap_or_default())
            }
        };
        let (st, body) = post(support).await;
        assert_eq!((st, body["error"].as_str()), (403, Some("support_tunnel_consent_denied")), "Tunnel: {body}");
        let (_, body) = post(ls.http).await;
        assert_ne!(body["error"].as_str(), Some("support_tunnel_consent_denied"), "normaler Listener: {body}");
        // Nur Abschalten bleibt über den Tunnel erlaubt (Node `onlyNarrowing`).
        assert!(c.events.recent(50).iter().any(|e| e.event == "support_tunnel_consent_denied"));
        ls.shutdown(Duration::from_secs(2)).await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// Ganzer Lauf auf 127.0.0.1 (Port vom System): Start, `/healthz`, Platzhalter 501, statische Datei, Auth für
    /// Fremde, geordnetes Ende.
    #[tokio::test]
    async fn lauf_auf_loopback_und_geordnetes_ende() {
        let dir = std::env::temp_dir().join(format!("dvhub-serve-{}", std::process::id()));
        tokio::fs::create_dir_all(&dir).await.expect("mkdir");
        tokio::fs::write(dir.join("index.html"), "<!doctype html><title>t</title>").await.expect("schreiben");
        tokio::fs::write(dir.join("onboarding.html"), "einrichtung").await.expect("schreiben");
        let c = ctx(dir.clone());
        let (router, n_pkg, n_ph) = build_router(&c, Arc::new(dh::LoopbackOnly)).expect("router");
        // Keine feste Schwelle (jedes portierte Paket senkt die Zahl der Platzhalter): mindestens
        // zwei Pakete hängen Routen ein, und eine noch unportierte Route antwortet unten mit 501.
        // Seit alle Schema-Routen portiert sind, gibt es keinen Platzhalter mehr (0 ist das Ziel).
        assert!(n_pkg >= 2, "pkg {n_pkg}, platzhalter {n_ph}");
        // Wie `run`: die `dvhub-api`-Hülle setzt den Gegenüber (ConnectInfo<PeerInfo> → SocketAddr) für die Auth-Kette.
        let router = dvhub_api::server::wrap(router, c.clone(), None);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let run = tokio::spawn(run_until(c.clone(), listener, router, None, Supervisor::new(), async move {
            let _ = stop_rx.await;
        }));
        let get = |p: &str| {
            let u = format!("http://{addr}{p}");
            async move { reqwest::get(u).await.expect("antwort") }
        };
        let r = get("/healthz").await;
        assert_eq!(r.status(), 200);
        assert_eq!(c.ports.serve_info.http_port(), Some(addr.port()), "WUNSCH-P17-4 Nr. 1: gebundener Port im Kontext");
        assert_eq!(r.headers().get("x-frame-options").map(|v| v.as_bytes()), Some(&b"DENY"[..]));
        // Immer gesperrte Pro-Route (summary/viz/export sperren nur je Ansicht im Handler).
        let r = get("/api/history/tariff-scatter").await;
        assert_eq!(r.status(), 403, "Pro-Route ohne Lizenz: pro_required vor dem Platzhalter");
        // Eine noch nicht portierte GET-Route aus dem Schema (ohne Pro, ohne Präfix) – wandert mit den Paketen mit
        // (fester Pfad wurde rot, sobald ein Paket ihn liefert).
        let provided: BTreeSet<(String, String)> =
            package_routes(&c).iter().map(|r| (r.meta.method.to_string(), r.meta.path.as_str().to_string())).collect();
        let offen = schema_routes().expect("schema").into_iter().find(|s| {
            s.method == "GET"
                && !s.prefix
                && s.pro.is_none()
                && s.auth == "LanOrToken"
                && !provided.contains(&(s.method.clone(), s.path.clone()))
        });
        assert_eq!(offen.is_some(), n_ph > 0, "Platzhalter-Zahl passt nicht zum Schema");
        if let Some(offen) = offen {
            let r = get(&offen.path).await;
            assert_eq!(r.status(), 501, "{} ist noch Platzhalter", offen.path);
            let body: serde_json::Value = r.json().await.expect("json");
            assert_eq!(body["error"], "not_yet_ported");
        }
        let r = get("/").await;
        assert_eq!(r.status(), 200, "leere Konfig = Einrichtung → onboarding.html");
        assert_eq!(r.headers().get("cache-control").map(|v| v.as_bytes()), Some(&b"no-store"[..]));
        assert_eq!(r.text().await.expect("text"), "einrichtung");
        let r = get("/index.html").await;
        assert_eq!(r.headers().get("cache-control").map(|v| v.as_bytes()), Some(&b"no-cache"[..]));
        assert_eq!(get("/fehlt.js").await.status(), 404);
        let status: serde_json::Value = get("/api/status").await.json().await.expect("json");
        assert!(status.get("now").is_some() || status.as_object().is_some_and(|o| o.contains_key("meter")));
        stop_tx.send(()).expect("stop");
        let (_started, stopped) = run.await.expect("lauf");
        assert_eq!(stopped.last().map(|s| s.step.as_str()), Some("web.close"));
        assert!(c.shutdown.is_triggered());
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// Kontext wie `serve` in einem eigenen Ordner, mit den Zustandsdateien von `files`.
    fn start_ctx(name: &str, mut raw: serde_json::Value, files: &[(&str, String)]) -> (Ctx, PathBuf) {
        struct Pro;
        impl dvhub_core::ports::LicenseView for Pro {
            fn status(&self) -> dvhub_core::ports::LicenseStatus {
                dvhub_core::ports::LicenseStatus { pro: true, ..Default::default() }
            }
            fn on_pro_active_change(&self, _cb: dvhub_core::ports::ProActiveListener) {}
        }
        let dir = std::env::temp_dir().join(format!("dvhub-serve-start-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        raw["telemetry"] = serde_json::json!({"enabled": false});
        raw["victron"] = serde_json::json!({"host": "127.0.0.1", "port": 1});
        std::fs::write(dir.join("config.json"), raw.to_string()).expect("config");
        for (n, t) in files {
            std::fs::write(dir.join(n), t).expect("Zustandsdatei");
        }
        let opts = ServeOpts {
            config: dir.join("config.json"),
            public_dir: dir.clone(),
            profiles_dir: dir.join("hersteller"),
            listen: None,
            echtes_tor: true,
        };
        let mut ctx = build_ctx(&opts).expect("ctx");
        ctx.license = Arc::new(Pro);
        (ctx, dir)
    }

    /// Der gespeicherte Not-Halt (auch der aus einer unlesbaren Datei) steht am Tor, bevor
    /// irgendein anderer Dienst startet – schon nach dem allerersten Dienst.
    #[tokio::test]
    // Prozessweite Plätze der Dienste (Wächter, Haken): solche Tests laufen nacheinander.
    #[allow(clippy::await_holding_lock)]
    async fn gespeicherter_not_halt_steht_vor_allen_diensten() {
        let _g = crate::fassade::haken_mqtt_tests::HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        use dvhub_core::service::Phase;
        let aktiv = r#"{"discretionaryWritesPaused":true,"pausedAt":5,"pausedBy":"10.0.0.9","pausedReason":"operator"}"#;
        for (name, text, halt) in
            [("aktiv", aktiv, true), ("kaputt", "{halb", true), ("frei", r#"{"discretionaryWritesPaused":false}"#, false)]
        {
            let (ctx, dir) = start_ctx(&format!("halt-{name}"), serde_json::json!({}), &[("control_state.json", text.into())]);
            let mut sup = Supervisor::new();
            sup.extend(package_services(&ctx));
            assert_eq!(sup.start_order()[0], "schedulerState", "nichts startet vor dem Steuerzustand");
            assert!(!ctx.gate.is_halted());
            sup.start_where(&ctx, |p| p == Phase::Store).await;
            assert_eq!(ctx.gate.is_halted(), halt, "{name}");
            assert_eq!(ctx.ports.ctrl_view.get().get("discretionaryWritesPaused"), Some(serde_json::json!(halt)), "{name}");
            sup.shutdown(&ctx).await;
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// Echte Dienste in echter Reihenfolge: vor den Listenern nimmt niemand einen
    /// DV-Befehl an; Postfach und Plan-Regeln stehen dann schon, und ein Speichern der Hand-Regeln vor dem Start des
    /// Optimierers lässt `optimizer-rules.json` heil. Der erste DV-Befehl nach dem Öffnen kommt im Kern an.
    #[tokio::test]
    // Prozessweite Plätze der Dienste (Wächter, Haken): solche Tests laufen nacheinander.
    #[allow(clippy::await_holding_lock)]
    async fn listener_erst_mit_steuerzustand_plan_und_postfach() {
        let _g = crate::fassade::haken_mqtt_tests::HOOK_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        use dvhub_core::bus::{Command, CommandOrigin};
        use dvhub_core::service::Phase;
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let port = std::net::TcpListener::bind("127.0.0.1:0").expect("binden").local_addr().expect("Adresse").port();
        let ende = dvhub_core::Clock::now_ms(&dvhub_core::SystemClock) + 3_600_000;
        let plan = json!({"id": "plan-1", "source": "forecast_optimizer", "optimizer": "internal", "target": "gridSetpointW",
            "value": 500, "start": "00:00", "end": "23:59", "slotTs": 1, "slotEndTs": ende, "enabled": true});
        let cfg = json!({"modbusListenHost": "127.0.0.1", "modbusListenPort": port, "optimizer": {"enabled": true}});
        let files = [("optimizer-rules.json", json!({"savedAt": "x", "rules": [plan]}).to_string())];
        let (ctx, dir) = start_ctx("listener", cfg, &files);
        let mut sup = Supervisor::new();
        // Ohne `feedInCap`: er trägt die Wächter prozessweit ein, `kreuzprobe_verbindet_…` braucht sie unbesetzt.
        sup.extend(package_services(&ctx).into_iter().filter(|s| s.name() != "feedInCap").collect::<Vec<_>>());
        sup.start_where(&ctx, |p| p < Phase::Listeners).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err(), "DV-Server lauscht vor dem Postfach");

        let regel = json!({"id": "hand", "target": "gridSetpointW", "value": -40, "start": "01:00", "end": "02:00", "enabled": true});
        let cmd = Command::new("rules_set", json!({"body": {"rules": [regel]}}), CommandOrigin::Internal("test"));
        let r = ctx.bus.call("scheduler", cmd, Duration::from_secs(5)).await.expect("Postfach steht");
        assert_eq!(r["status"], 200, "{r}");
        let text = std::fs::read_to_string(dir.join("optimizer-rules.json")).expect("Plan-Datei");
        assert!(text.contains("plan-1"), "gespeicherter Plan überschrieben: {text}");
        assert!(ctx.state.get(dvhub_core::Slice::Schedule).to_string().contains("plan-1"), "Plan steht vor dem ersten Takt");

        sup.start_where(&ctx, |p| p == Phase::Listeners).await;
        let mut sock = None;
        for _ in 0..1000 {
            if let Ok(s) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await {
                sock = Some(s);
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let mut sock = sock.expect("DV-Server lauscht");
        sock.write_all(&[0, 1, 0, 0, 0, 11, 1, 0x10, 0, 0, 0, 2, 4, 0, 0, 0, 0]).await.expect("senden");
        let mut antw = [0u8; 64];
        let _ = tokio::time::timeout(Duration::from_secs(2), sock.read(&mut antw)).await.expect("Antwort").expect("lesen");
        assert_eq!(antw[7], 0x10, "quittiert");
        let mut an = false;
        for _ in 0..300 {
            an = ctx.ports.ctrl_view.get().get("forcedOff") == Some(json!(true));
            if an {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(an, "quittierte Abregelung ist verloren");
        assert!(!ctx.events.recent(500).iter().any(|e| e.event == "dv_kern_unavailable"));
        sup.shutdown(&ctx).await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SIGTERM, während ein Dienst noch startet, führt durch das geordnete Ende. Ohne früh
    /// eingerichteten Empfänger beendet das Signal den ganzen Testprozess.
    #[cfg(unix)]
    #[tokio::test]
    async fn sigterm_waehrend_des_starts_nimmt_zurueck() {
        struct Langsam(Arc<std::sync::Mutex<bool>>);
        #[async_trait::async_trait]
        impl Service for Langsam {
            fn name(&self) -> &'static str {
                "langsam"
            }
            fn stop_stage(&self) -> dvhub_core::service::StopStage {
                dvhub_core::service::StopStage::Release
            }
            async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
                let pid = std::process::id().to_string();
                assert!(std::process::Command::new("kill").args(["-TERM", &pid]).status().expect("kill").success());
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(())
            }
            async fn stop(&self) {
                *self.0.lock().expect("Sperre") = true;
            }
        }
        let c = ctx(PathBuf::from("/x/public"));
        let (router, _, _) = build_router(&c, Arc::new(dh::LoopbackOnly)).expect("router");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let frei = Arc::new(std::sync::Mutex::new(false));
        let mut sup = Supervisor::new();
        sup.add(Arc::new(Langsam(frei.clone())));
        let stop = signal();
        let lauf = run_until(c, listener, router, None, sup, stop);
        let (started, stopped) = tokio::time::timeout(Duration::from_secs(8), lauf).await.expect("endet von selbst");
        assert!(!started.iter().any(|s| s.step == "web.listen"), "nach dem Signal öffnet kein Listener mehr: {started:?}");
        assert!(stopped.iter().any(|s| s.step == "langsam.stop"), "{stopped:?}");
        assert!(*frei.lock().expect("Sperre"), "Rücknahme ausgeblieben");
    }

    /// Issue #60: `/family.html` hat eine eigene Pro-Route; andere Schreibweisen desselben Pfads führen nicht an ihr vorbei.
    #[tokio::test]
    async fn familienseite_nur_ueber_ihre_pro_route() {
        use tower::ServiceExt as _;
        let dir = std::env::temp_dir().join(format!("dvhub-family-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("Ordner");
        std::fs::write(dir.join("family.html"), "SEITE").expect("Datei");
        std::fs::write(dir.join("family.js"), "SKRIPT").expect("Datei");
        let (router, _, _) = build_router(&ctx(dir.clone()), Arc::new(dh::LoopbackOnly)).expect("router");
        let hole = async |uri: &str| {
            let mut r = http::Request::builder().uri(uri).body(axum::body::Body::empty()).expect("req");
            r.extensions_mut().insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))));
            router.clone().oneshot(r).await.expect("antwort").status().as_u16()
        };
        assert_eq!(hole("/family.html").await, 403, "ohne Lizenz gesperrt");
        for uri in ["/family%2Ehtml", "/%66amily.html", "//family.html", "/./family.html", "/assets/../family.html"] {
            assert_eq!(hole(uri).await, 404, "{uri}");
        }
        assert_eq!(hole("/family.js").await, 200, "andere Dateien unverändert");
        std::fs::remove_dir_all(&dir).expect("aufräumen");
    }

    /// (Stolperdraht): der Dienst `healthTracker` liest seinen Schnappschuss erst, wenn `db.ready()`
    /// (Migrationen durch, `dvhub-store`). Vorher meldet PostgreSQL beim allerersten Start
    /// `relation "integration_health_snapshots" does not exist`. Der Fake meldet zuerst „Migrationen laufen“
    /// (`ready() == false`): in dieser Zeit darf nichts gelesen werden – kein Verbindungsversuch, keine Zeile
    /// `health_tracker_load_error` im Protokoll. Erst nach `ready() == true` erfolgt das Lesen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn health_tracker_liest_erst_nach_den_migrationen() {
        use dvhub_core::ports::{DbPort, PortError, PortResult};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        /// Fake-`DbPort`: `ready()` schaltbar, jeder Verbindungsversuch gezählt. Die Verbindung schlägt fehl (wie
        /// PostgreSQL ohne die Tabelle), der Fehler geht dann in das Protokoll – der Zähler zeigt, **dass** gelesen
        /// wurde, auch wenn das Lesen scheitert.
        struct FakeDb {
            bereit: AtomicBool,
            versuche: AtomicUsize,
        }

        #[async_trait::async_trait]
        impl DbPort for FakeDb {
            async fn conn(&self) -> PortResult<deadpool_postgres::Object> {
                self.versuche.fetch_add(1, Ordering::SeqCst);
                Err(PortError::Unavailable("Fake-Db: keine Tabelle".into()))
            }
            fn ready(&self) -> bool {
                self.bereit.load(Ordering::SeqCst)
            }
        }
        let db = Arc::new(FakeDb { bereit: AtomicBool::new(false), versuche: AtomicUsize::new(0) });
        let mut c = ctx(PathBuf::from("/x/public"));
        c.db = Some(db.clone());
        let svc = package_services(&c).into_iter().find(|s| s.name() == "healthTracker").expect("dienst healthTracker");
        svc.clone().start(c.clone()).await.expect("start");
        // Migrationen laufen (der Dienst wartet bis `HEALTH_SNAPSHOT_WAIT`): nichts gelesen, keine Fehlerzeile.
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(db.versuche.load(Ordering::SeqCst), 0, "gelesen, obwohl db.ready() == false");
        }
        assert!(!c.events.recent(50).iter().any(|e| e.event == "health_tracker_load_error"), "Fehlerzeile vor den Migrationen");
        // Migrationen durch: das Laden des Schnappschusses passiert nachträglich.
        db.bereit.store(true, Ordering::SeqCst);
        let mut gelesen = false;
        for _ in 0..200 {
            if db.versuche.load(Ordering::SeqCst) >= 1 {
                gelesen = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(gelesen, "nach db.ready() == true wird der Schnappschuss gelesen");
        svc.stop().await;
    }
}
