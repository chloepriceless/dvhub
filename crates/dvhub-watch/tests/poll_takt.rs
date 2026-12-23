//! Wächter im Poll-Takt und Begrenzer im Not-Halt des Kerns.
//!
//! Die Wächter selbst sind gegen Node in `freeze.rs`, `setpoint.rs`, `crosscheck.rs` belegt; hier die Anbindung:
//! Eintragen in `ctx.ports.poll_cycle` (Reihenfolge wie Node), was ein Takt am Zustand ändert (Overlay), die
//! Kreuzprobe mit Client-Anschluss, der Port `FeedInLimitHooks` (der Kern schreibt, der Begrenzer liefert die Grenze).

use dvhub_core::Ctx;
use dvhub_core::ports::PollCycle;
use dvhub_core::service::Service;
use dvhub_types::{Clock, FakeClock};
use dvhub_watch::betrieb::{FeedInCapService, feed_in_limit_arbiter};
use dvhub_watch::feed_in_limit_arbiter::{ApplyLimit, FeedInLimitArbiter};
use dvhub_watch::mqtt_crosscheck::CrossCheckClient;
use dvhub_watch::poll_takt::{self, CROSSCHECK, FREEZE, SETPOINT};
use serde_json::{Value as J, json};
use std::sync::{Arc, Mutex, OnceLock};

const T0: i64 = 1_794_996_000_000;

/// Die Wächter-Ablage ist prozessweit (wie `betrieb`): Tests nacheinander.
fn reihe() -> &'static tokio::sync::Mutex<()> {
    static M: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    M.get_or_init(|| tokio::sync::Mutex::new(()))
}

async fn ctx(cfg: J) -> (Ctx, FakeClock) {
    let dir = std::env::temp_dir().join(format!("dvhub-watch-takt-{}-{}", std::process::id(), rand()));
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let clock = FakeClock::new(T0);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir));
    // Schreibendes Tor ohne Gerät: der Entlade-Wächter ruht im Nur-Lese-Betrieb (Node `DVHUB_READ_ONLY`).
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: Default::default(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    ctx.gate = Arc::new(dvhub_gate::Gate::new(Leer, clock.clone(), Arc::new(Leer), settings, dvhub_gate::Policies::default()));
    Arc::new(FeedInCapService).start(ctx.clone()).await.expect("Start");
    (ctx, clock)
}

struct Leer;
impl dvhub_gate::Sink for Leer {
    async fn write(&self, _: &dvhub_gate::WireOp) -> Result<(), dvhub_gate::SinkError> {
        Err(dvhub_gate::SinkError::NotSent("kein Gerät".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> dvhub_gate::ReadBack {
        dvhub_gate::ReadBack::Unsupported
    }
}
impl dvhub_gate::EventOut for Leer {
    fn emit(&self, _: &dvhub_record::write::WriteEvent) {}
}

fn rand() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

async fn takt(ctx: &Ctx, clock: &FakeClock, meter: J, victron: J) {
    let c = PollCycle { wall_ms: clock.now_ms(), mono: clock.mono(), meter, victron, dv_regs: [0; 5] };
    for l in ctx.ports.poll_cycle.all() {
        l.after_poll(&c).await;
    }
}

fn events(ctx: &Ctx, name: &str) -> Vec<J> {
    ctx.events.recent(1000).into_iter().filter(|e| e.event == name).map(|e| e.details).collect()
}

#[tokio::test]
async fn dienst_traegt_waechter_und_begrenzer_ein() {
    let _g = reihe().lock().await;
    let (ctx, _) = ctx(json!({})).await;
    assert_eq!(ctx.ports.poll_cycle.names(), vec![FREEZE, SETPOINT, CROSSCHECK], "Reihenfolge wie Node");
    // Ohne Weg `loop` keine Grenze für die Regelschleife; Zähler ohne Wert nicht frisch.
    let h = ctx.ports.feed_in_limit.get();
    assert_eq!(h.feed_in_cap_limit_w(), None);
    assert_eq!(h.feed_in_cap_meter_fresh(), Some(false));
    assert!(feed_in_limit_arbiter().is_some());
}

/// Die Einspeisegrenze nach Quelle erreicht den Schiedsrichter (Befunde e51628515 P1, 1800404b4 P1): EEBUS-LPP-Grenze,
/// wirksame Grenze und Quellen für App/Portal/gestrecktes Laden.
#[tokio::test]
async fn begrenzer_port_fuehrt_quellen_und_wirksame_grenze() {
    let _g = reihe().lock().await;
    let (ctx, _) = ctx(json!({})).await;
    let h = ctx.ports.feed_in_limit.get();
    assert!(h.has_source_limit());
    assert_eq!(h.effective_limit_w(), None);
    // Ohne eingesetzten Schreibweg (hier kein Regeltakt) meldet der Schiedsrichter „nicht geschrieben“, merkt sich die
    // Grenze aber und schreibt sie, sobald der Weg da ist.
    let unwired = Err(dvhub_watch::feed_in_limit_arbiter::UNWIRED.to_string());
    assert_eq!(h.set_source_limit("eebus_lpp", Some(4200.0)).await, unwired);
    assert_eq!(h.set_source_limit("dv", Some(3000.0)).await, unwired);
    assert_eq!(h.effective_limit_w(), Some(3000.0));
    assert_eq!(h.limit_sources(), json!({ "eebus_lpp": 4200, "dv": 3000 }));
    assert_eq!(h.set_source_limit("dv", None).await, unwired);
    assert_eq!(h.effective_limit_w(), Some(4200.0));
}

#[tokio::test]
async fn einfrieren_setzt_freeze_datiert_zurueck_und_meldet() {
    let _g = reihe().lock().await;
    let cfg = json!({ "victron": { "freezeWatchdog": { "enabled": true, "freezeMs": 60000, "minSamples": 10, "reconnectMs": 60000 } },
                      "optimizer": { "batteryCapacityWh": 60000 } });
    let (ctx, clock) = ctx(cfg).await;
    let alarme = Alarme::einsetzen(&ctx);
    let start = clock.now_ms();
    for i in 0..90 {
        clock.advance(1000);
        clock.advance_mono(1000);
        let now = clock.now_ms();
        let meter = json!({ "ok": true, "updatedAt": now, "grid_total_w": -1000, "error": null });
        let victron = json!({ "soc": 60, "batteryPowerW": 2000, "pvTotalW": 3000,
                              "fieldUpdatedAt": { "soc": now, "batteryPowerW": now, "pvPowerW": now } });
        takt(&ctx, &clock, meter, victron).await;
        if i == 5 {
            assert!(poll_takt::overlay().victron["freeze"].is_null(), "noch nicht eingefroren");
        }
    }
    let o = poll_takt::overlay();
    assert_eq!(o.victron["freeze"]["active"], true, "{o:?}");
    let back = o.victron["fieldUpdatedAt"]["soc"].as_f64().expect("Stempel");
    assert!(back < clock.now_ms() as f64 && back >= start as f64, "zurückdatiert: {back}");
    assert_eq!(o.meter["ok"], false);
    assert!(o.meter["error"].as_str().is_some_and(|e| e.starts_with("Live-Daten eingefroren")));
    assert_eq!(events(&ctx, "telemetry_freeze_detected").len(), 1);
    // Uptime-Kuma-Alarm wie Node `ctx.monitoringAlertPush('down', 'DVhub: Live-Daten eingefroren (…)')`.
    let a = alarme.0.lock().expect("Sperre").clone();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].0, "down");
    assert!(a[0].1.starts_with("DVhub: Live-Daten eingefroren ("), "{a:?}");
    assert_eq!(a[0].2, None);
}

/// Port `RegisterRead` mit Zähler der verworfenen Verbindungen (Node `transport.dropConnections()`).
struct Griff(std::sync::atomic::AtomicUsize, Option<usize>);

#[async_trait::async_trait]
impl dvhub_core::ports::RegisterRead for Griff {
    async fn read(&self, _: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        Ok(vec![])
    }
    fn drop_connections(&self) -> Option<usize> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.1
    }
}

/// Eingefrorene Live-Daten: Node baut die Modbus-Verbindung neu auf (telemetry-freeze-watchdog.js:422-440),
/// gedrosselt (`reconnectMs`) und je Episode gedeckelt (`maxReconnects`, Standard 3); ohne Griff (MQTT) kein Versuch.
async fn einfrieren_mit_griff(enabled: bool, griff: Arc<Griff>, tage: usize) -> Vec<J> {
    let cfg = json!({ "victron": { "freezeWatchdog": { "enabled": enabled, "freezeMs": 60000, "minSamples": 10, "reconnectMs": 60000 } },
                      "optimizer": { "batteryCapacityWh": 60000 } });
    let (ctx, clock) = ctx(cfg).await;
    ctx.ports.register_read.install(griff);
    for _ in 0..tage {
        clock.advance(1000);
        clock.advance_mono(1000);
        let now = clock.now_ms();
        let meter = json!({ "ok": true, "updatedAt": now, "grid_total_w": -1000, "error": null });
        let victron = json!({ "soc": 60, "batteryPowerW": 2000, "pvTotalW": 3000,
                              "fieldUpdatedAt": { "soc": now, "batteryPowerW": now, "pvPowerW": now } });
        takt(&ctx, &clock, meter, victron).await;
    }
    let mut e = events(&ctx, "telemetry_freeze_reconnect");
    e.extend(events(&ctx, "telemetry_freeze_reconnect_exhausted"));
    e
}

#[tokio::test]
async fn einfrieren_verwirft_modbus_sitzung_gedrosselt_und_gedeckelt() {
    let _g = reihe().lock().await;
    let griff = Arc::new(Griff(Default::default(), Some(2)));
    // 400 s: Erkennung nach ~60 s, dann alle 60 s ein Versuch, höchstens 3 je Episode.
    let e = einfrieren_mit_griff(true, griff.clone(), 400).await;
    assert_eq!(griff.0.load(std::sync::atomic::Ordering::SeqCst), 3, "{e:?}");
    assert_eq!(e.len(), 4, "3 Versuche + Deckel erreicht: {e:?}");
    assert_eq!(e[0]["dropped"], 2);
    assert_eq!(e[0]["attempt"], 1);
    assert_eq!(e[0]["maxAttempts"], 3);
    assert_eq!(e[0]["reasons"], json!(["identical_values"]));
    assert!(e[3]["note"].as_str().is_some_and(|n| n.contains("Verbindungs-Karussell")));
}

#[tokio::test]
async fn einfrieren_ohne_griff_oder_ausgeschaltet_baut_nichts_neu_auf() {
    let _g = reihe().lock().await;
    // Kein Modbus-Griff (Port liefert None): Node `typeof transport.dropConnections !== 'function'` → kein Versuch.
    let ohne = Arc::new(Griff(Default::default(), None));
    let e = einfrieren_mit_griff(true, ohne.clone(), 200).await;
    assert!(e.is_empty(), "{e:?}");
    // Wächter aus (ab Werk): nur Erkennung, nie ein Eingriff.
    let aus = Arc::new(Griff(Default::default(), Some(1)));
    let e = einfrieren_mit_griff(false, aus.clone(), 200).await;
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(aus.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// Aufzeichnung des Ports `AlertPush` (`dvhub-ops` setzt im Betrieb den Uptime-Kuma-Puls ein).
#[derive(Default)]
struct Alarme(Mutex<Vec<(String, String, Option<J>)>>);

impl Alarme {
    fn einsetzen(ctx: &Ctx) -> Arc<Self> {
        let a = Arc::new(Self::default());
        ctx.ports.alert_push.install(a.clone());
        a
    }
}

impl dvhub_core::ports::AlertPush for Alarme {
    fn alert_push(&self, status: &str, msg: &str, opts: Option<J>) {
        self.0.lock().expect("Sperre").push((status.into(), msg.into(), opts));
    }
}

/// Alle drei Wächter-Umgebungen im Betrieb geben Alarme an den Port weiter (Node
/// `ctx.monitoringAlertPush?.(status, msg, opts)` in telemetry-freeze-watchdog.js:276/291,
/// setpoint-follow-watchdog.js:686/707, mqtt-crosscheck.js:221/236).
#[tokio::test]
async fn waechter_alarme_gehen_an_den_port() {
    use dvhub_watch::mqtt_crosscheck::CrossCheckEnv;
    use dvhub_watch::setpoint_follow_watchdog::SetpointEnv;
    use dvhub_watch::telemetry_freeze_watchdog::FreezeEnv;
    let _g = reihe().lock().await;
    let (ctx, _clock) = ctx(json!({})).await;
    let alarme = Alarme::einsetzen(&ctx);
    let env = poll_takt::CtxWatchEnv { ctx: ctx.clone() };
    FreezeEnv::alert_push(&env, "down", "f", None);
    SetpointEnv::alert_push(&env, "up", "s", Some(json!({ "clears": "setpointFollow" })));
    CrossCheckEnv::alert_push(&env, "up", "c", Some(json!({ "clears": "sourceMismatch" })));
    assert_eq!(
        alarme.0.lock().expect("Sperre").clone(),
        vec![
            ("down".into(), "f".into(), None),
            ("up".into(), "s".into(), Some(json!({ "clears": "setpointFollow" }))),
            ("up".into(), "c".into(), Some(json!({ "clears": "sourceMismatch" }))),
        ]
    );
}

/// Speicher „folgt nicht“ bei eingefrorenen Werten: mit Einfrier-Wächter ruht der Entlade-Wächter (Node liest
/// `victron.freeze.active` aus demselben Zustand), ohne ihn schlägt er an.
async fn entladen_bei_eingefrorenen_werten(freeze_an: bool) -> usize {
    let cfg = json!({ "victron": { "freezeWatchdog": { "enabled": freeze_an, "freezeMs": 60000, "minSamples": 10 } },
                      "monitoring": { "setpointWatchdog": { "holdMs": 120000 } } });
    let (ctx, clock) = ctx(cfg).await;
    for _ in 0..400 {
        clock.advance(1000);
        clock.advance_mono(1000);
        let now = clock.now_ms();
        let meter = json!({ "ok": true, "updatedAt": now, "grid_total_w": 3000 });
        let victron = json!({ "gridSetpointW": 0, "gridImportW": 3000, "gridExportW": 0, "batteryPowerW": 0, "soc": 60, "pvTotalW": 0,
                              "fieldUpdatedAt": { "gridSetpointW": now, "batteryPowerW": now, "soc": now } });
        takt(&ctx, &clock, meter, victron).await;
    }
    events(&ctx, "setpoint_not_followed").len()
}

#[tokio::test]
async fn entlade_waechter_sieht_das_einfrieren() {
    let _g = reihe().lock().await;
    assert!(entladen_bei_eingefrorenen_werten(false).await > 0, "Szenario löst ohne Einfrier-Wächter aus");
    assert_eq!(entladen_bei_eingefrorenen_werten(true).await, 0, "eingefroren → Entlade-Wächter ruht");
}

/// Marken wie der echte Poller (`mono_marks_into`: ms relativ zum Takt, −5) – auch lange nach dem Start zählen frisch
/// gelesene Werte als frisch, alte Werte trotz neuer Wanduhr nicht.
#[tokio::test]
async fn entlade_waechter_rechnet_poller_marken_um() {
    let _g = reihe().lock().await;
    for (rel, erwartet) in [(-5.0, true), (-90_000.0, false)] {
        let (ctx, clock) = ctx(json!({ "monitoring": { "setpointWatchdog": { "holdMs": 120000 } } })).await;
        clock.advance(300_000);
        for _ in 0..400 {
            clock.advance(1000);
            let now = clock.now_ms();
            let meter = json!({ "ok": true, "updatedAt": now, "grid_total_w": 3000, "$mono": { "updatedAt": rel } });
            let victron = json!({ "gridSetpointW": 0, "gridImportW": 3000, "gridExportW": 0, "batteryPowerW": 0, "soc": 60, "pvTotalW": 0,
                "fieldUpdatedAt": { "gridSetpointW": now, "batteryPowerW": now, "soc": now,
                                    "$mono": { "gridSetpointW": rel, "batteryPowerW": rel, "soc": rel } } });
            takt(&ctx, &clock, meter, victron).await;
        }
        assert_eq!(!events(&ctx, "setpoint_not_followed").is_empty(), erwartet, "Marke {rel} ms");
    }
}

#[tokio::test]
async fn entlade_waechter_aus_setzt_setpoint_follow_null() {
    let _g = reihe().lock().await;
    let (ctx, clock) = ctx(json!({ "monitoring": { "setpointWatchdog": { "enabled": false } } })).await;
    takt(&ctx, &clock, json!({ "ok": true }), json!({ "soc": 50, "setpointFollow": { "active": true } })).await;
    let o = poll_takt::overlay();
    assert_eq!(o.victron.get("setpointFollow"), Some(&J::Null), "{o:?}");
}

#[derive(Default)]
struct FakeClient {
    subs: Mutex<Vec<String>>,
    pubs: Mutex<Vec<String>>,
}
impl CrossCheckClient for FakeClient {
    fn connected(&self) -> bool {
        true
    }
    fn subscribe(&self, topics: &[String]) {
        self.subs.lock().expect("l").extend(topics.iter().cloned());
    }
    fn publish(&self, topic: &str, _payload: &[u8]) {
        self.pubs.lock().expect("l").push(topic.into());
    }
}

#[tokio::test]
async fn kreuzprobe_ohne_client_meldet_einmal_mit_client_vergleicht_sie() {
    let _g = reihe().lock().await;
    let cfg = json!({ "updateChannel": "dev", "victron": { "host": "192.0.2.10", "mqtt": { "portalId": "p1" },
                      "mqttCrossCheck": { "enabled": true, "sustainMs": 30000, "compareMs": 5000 } } });
    let (ctx, clock) = ctx(cfg).await;
    let zustand = |now: i64| {
        (
            json!({ "ok": true, "updatedAt": now, "grid_total_w": 6400 }),
            json!({ "soc": 7, "batteryPowerW": -100, "fieldUpdatedAt": { "soc": now, "batteryPowerW": now } }),
        )
    };
    for _ in 0..3 {
        let (m, v) = zustand(clock.now_ms());
        takt(&ctx, &clock, m, v).await;
    }
    assert_eq!(events(&ctx, "mqtt_crosscheck_unwired").len(), 1, "einmal");
    let h = poll_takt::crosscheck().expect("Anschluss");
    let client = Arc::new(FakeClient::default());
    h.on_connect(client.clone());
    assert_eq!(client.subs.lock().expect("l").len(), 5);
    assert_eq!(client.pubs.lock().expect("l").as_slice(), ["R/p1/keepalive"]);
    for _ in 0..60 {
        clock.advance(1000);
        clock.advance_mono(1000);
        h.on_message("N/p1/system/0/Dc/Battery/Soc", br#"{"value":11}"#, false);
        h.on_message("N/p1/system/0/Dc/Battery/Power", br#"{"value":-100}"#, false);
        h.on_message("N/p1/system/0/Ac/Grid/L1/Power", br#"{"value":100}"#, false);
        let (m, v) = zustand(clock.now_ms());
        takt(&ctx, &clock, m, v).await;
    }
    assert_eq!(events(&ctx, "telemetry_source_mismatch").len(), 1);
    let o = poll_takt::overlay();
    assert_eq!(o.victron["sourceMismatch"]["active"], true, "{o:?}");
    assert_eq!(h.status()["connected"], true);
}

fn arbiter(fail: bool) -> (FeedInLimitArbiter, Arc<Mutex<Vec<J>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let l2 = log.clone();
    let apply: ApplyLimit = Arc::new(move |_, _| Box::pin(async move { if fail { Err("nope".to_string().into()) } else { Ok(()) } }));
    let a = FeedInLimitArbiter::new(apply, Some(Arc::new(move |e, d, _| l2.lock().expect("l").push(json!([e, d])))), None);
    (a, log)
}

#[tokio::test]
async fn begrenzer_liefert_im_not_halt_nur_die_grenze() {
    let (a, log) = arbiter(false);
    a.set("fixed", Some(6000.0)).await.expect("gesetzt");
    a.set("dv", Some(3000.0)).await.expect("gesetzt");
    log.lock().expect("l").clear();
    // DV-Grenze fällt im Not-Halt weg, die feste bleibt (Node `emergencyStop`).
    assert_eq!(a.emergency_stop_limit(), Some(Some(6000.0)));
    assert!(log.lock().expect("l").is_empty(), "nichts geschrieben, nichts protokolliert");
    assert_eq!(a.emergency_stop_written(Ok(())), Some(json!({ "ok": true, "limitW": 6000 })));
    assert_eq!(
        log.lock().expect("l").as_slice(),
        [json!(["feed_in_limit", { "limitW": 6000, "sources": { "fixed": 6000, "dv": 3000 }, "reason": "emergency_stop" }])]
    );
    // Gilt schon: nichts zu tun (Node `skipped: 'unchanged'`), ein verirrtes Ergebnis ändert nichts.
    assert_eq!(a.emergency_stop_limit(), None);
    assert_eq!(a.emergency_stop_written(Ok(())), None);
}

#[tokio::test]
async fn begrenzer_not_halt_fehler_und_ruecknahme() {
    let (a, _) = arbiter(false);
    a.set("dv", Some(3000.0)).await.expect("gesetzt");
    // Ohne feste Grenze: Rücknahme (`null`).
    assert_eq!(a.emergency_stop_limit(), Some(None));
    assert_eq!(a.emergency_stop_written(Err("modbus timeout".into())), Some(json!({ "ok": false, "error": "modbus timeout" })));
    // Gescheitert: `applied` bleibt, der nächste Not-Halt versucht es wieder.
    assert_eq!(a.emergency_stop_limit(), Some(None));
}

/// Befund P2 03-aktoren: Der Entlade-Wächter liest bei Transport MQTT den Punkt über den MQTT-Transport (Node
/// `readPoint(point).mqttValue`), nicht über den Modbus-Lese-Port (der dort nichts liefert).
#[tokio::test]
async fn entlade_waechter_liest_bei_mqtt_ueber_den_transport() {
    use dvhub_core::ports::{MqttTransportPort, PortError, PortResult};
    use dvhub_watch::poll_takt::PortCapTransport;
    use dvhub_watch::setpoint_follow_watchdog::CapTransport;
    struct T;
    #[async_trait::async_trait]
    impl MqttTransportPort for T {
        async fn read_point(&self, name: &str) -> PortResult<J> {
            match name {
                "maxDischargeW" => Ok(json!({"mqttValue": 24000.0, "ts": 1})),
                _ => Err(PortError::Other(format!("Kein MQTT-Topic-Mapping für: {name}"))),
            }
        }
    }
    let _g = reihe().lock().await;
    let (ctx, _clock) = ctx(json!({"victron": {"transport": "mqtt"}})).await;
    ctx.ports.mqtt_transport.install(Arc::new(T));
    let t = PortCapTransport { ctx };
    assert_eq!(t.read_point("maxDischargeW").await, Ok(Some(json!(24000))));
    assert_eq!(t.read_point("gibtsnicht").await, Err("Kein MQTT-Topic-Mapping für: gibtsnicht".to_string()));
}
