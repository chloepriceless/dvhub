//! Dienst „wallbox“ am Test-Ctx (Nur-Lese-Tor): Port eingesetzt, OCPP-Zentrale startet laut Einstellung nur auf
//! 127.0.0.1, `/api/ocpp/status` wie Node, nach `stop` 503.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::ports::PortError;
use serde_json::{Value, json};
use std::sync::Arc;

const PORT: u16 = 30831;

fn test_ctx(cfg_v: Value) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p08-dienst-{}", std::process::id()))),
    )
}

async fn call(ctx: &dvhub_core::Ctx, uri: &str) -> (u16, Value) {
    let routes = dvhub_devices::routes(ctx);
    let r = routes.iter().find(|r| r.meta.method == http::Method::GET && uri == r.meta.path.as_str()).unwrap();
    let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
    let resp = r.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dienst_port_und_ocpp_status() {
    let ctx = test_ctx(
        json!({"wallbox": {"type": "goe", "goe": {"url": "http://127.0.0.1:1"}}, "ocpp": {"enabled": true, "host": "127.0.0.1", "port": PORT}}),
    );
    let (s, b) = call(&ctx, "/api/ocpp/status").await;
    assert_eq!((s, b), (503, json!({"ok": false, "error": "ocpp_unavailable"})), "ohne Dienst wie Node ohne ctx.ocppServer");
    let svcs = dvhub_devices::services(&ctx);
    assert_eq!(svcs.iter().map(|s| s.name()).collect::<Vec<_>>(), ["wallbox", "devices"]);
    let svc = Arc::clone(&svcs[0]);
    svc.clone().start(ctx.clone()).await.unwrap();
    // Abgleich läuft sofort: Zentrale lauscht auf 127.0.0.1:PORT
    let mut up = false;
    for _ in 0..50 {
        let (s, b) = call(&ctx, "/api/ocpp/status").await;
        assert_eq!(s, 200);
        assert_eq!(b["ok"], json!(true));
        if b["listening"] == json!(true) {
            assert_eq!(b["port"], json!(PORT));
            up = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(up, "OCPP-Zentrale nicht gestartet");
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await.is_ok());
    // Port: goe ist gewählt, Test-Tor ist Nur-Lese → Grenze geht nicht hinaus (Treiber meldet read_only).
    let port = ctx.ports.wallbox.get();
    match port.set_limit("goe", Some(5000.0), "test").await {
        Err(PortError::Rejected { code, .. }) => {
            assert!(code.contains("read") || code.contains("Nur-Lese") || code.contains("Schreib"), "{code}")
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(port.set_limit("keba", None, "test").await, Err(PortError::Unavailable(_))));
    svc.stop().await;
    ctx.shutdown.trigger();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", PORT)).await.is_err(), "nach stop geschlossen");
}

/// Die EOS-evcc-Brücke kommt aus `ctx.ports.evcc_bridge` (`dvhub-ev` setzt ein): ohne Brücke (Vorgabe) wie Node
/// ohne `ctx.eosEvccBridge`; nach dem Einsetzen sehen der Port und die Hauptwallbox sie beim nächsten Aufruf.
#[tokio::test]
async fn evcc_bruecke_aus_dem_port() {
    use async_trait::async_trait;
    use dvhub_core::ports::{EvccBridgePort, EvccModeCommand, EvccStepOpts};
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[derive(Default)]
    struct Fake {
        ticks: AtomicUsize,
        modes: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait]
    impl EvccBridgePort for Fake {
        async fn manual_mode(&self, mode: &str, _lp: Option<i64>, command: EvccModeCommand) -> Value {
            self.modes.lock().unwrap().push(mode.to_string());
            let r = command(EvccStepOpts { limited: true, ..EvccStepOpts::default() }).await;
            json!({"ok": true, "viaBridge": true, "inner": r})
        }
        fn grid_cap_bound_w(&self) -> Option<f64> {
            Some(4200.0)
        }
        fn charger_steerable(&self) -> Option<bool> {
            Some(true)
        }
        async fn tick(&self) {
            self.ticks.fetch_add(1, Ordering::SeqCst);
        }
        async fn limits_changed(&self) -> Result<(), String> {
            Err("Brücke beschäftigt".into())
        }
    }
    let ctx = test_ctx(json!({"wallbox": {"type": "goe", "goe": {"url": "http://127.0.0.1:1"}}}));
    let io: dvhub_devices::wallbox_io::Io = Arc::new(dvhub_devices::wallbox_ctx::CtxIo::new(ctx.clone()));
    let hub = dvhub_devices::wallbox_hub::WallboxHub::new(&ctx, io);
    let port = hub.port(&ctx);
    use dvhub_core::ports::WallboxPort;
    assert!(!port.has_evcc_bridge(), "Vorgabe: keine Brücke");
    assert_eq!(port.grid_cap_bound_w(), None);
    assert!(port.limits_changed().await.is_ok());
    let fake = Arc::new(Fake::default());
    ctx.ports.evcc_bridge.install(Arc::clone(&fake) as Arc<dyn EvccBridgePort>);
    assert!(port.has_evcc_bridge());
    assert_eq!(port.grid_cap_bound_w(), Some(4200.0));
    assert_eq!(port.charger_steerable(), Some(true));
    port.tick().await;
    assert_eq!(fake.ticks.load(Ordering::SeqCst), 1);
    match port.limits_changed().await {
        Err(PortError::Other(m)) => assert_eq!(m, "Brücke beschäftigt"),
        r => panic!("{r:?}"),
    }
}

/// Der Dienst setzt die Treiber für die EOS-evcc-Brücke in `ctx.ports.charger_adapters` ein (Node
/// `getCharger: (cfg, bc) => directWallboxAdapter(bc.charger) || createEvccAdapter(evccIntegration, () => bc.loadpoint,
/// () => bc.stopMode)`). Direkte Box = derselbe Adapter wie Hauptwallbox/Abfrage (Cache), sonst evcc mit Modus-Haken.
/// Am Nur-Lese-Tor schreibt keiner: Antworten `read_only`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn treiber_fuer_die_bruecke() {
    use dvhub_core::ports::charger::{ChargeOpts, LimitOpts};
    let cfg = json!({"wallbox": {"type": "goe", "goe": {"url": "http://127.0.0.1:1"}}});
    let ctx = test_ctx(cfg.clone());
    assert!(ctx.ports.charger_adapters.get().get(&cfg, &json!({"charger": "goe"})).is_none(), "Vorgabe: keine Treiber");
    let svc = Arc::new(dvhub_devices::wallbox_hub::WallboxService::default());
    use dvhub_core::service::Service;
    svc.clone().start(ctx.clone()).await.unwrap();
    let ad = ctx.ports.charger_adapters.get();
    let goe = ad.get(&cfg, &json!({"charger": "goe", "loadpoint": 1, "stopMode": "off"})).expect("go-e");
    assert_eq!(goe.kind(), "goe");
    assert!(!goe.mode_hook());
    let caps = goe.caps();
    assert!(caps.charge && caps.limit && caps.unlimit && caps.limit_state && caps.dvhub_state && !caps.set_phases, "{caps:?}");
    assert_eq!(goe.charge(10.0, ChargeOpts::default()).await.unwrap(), json!({"ok": false, "error": "read_only"}));
    assert_eq!(goe.limit(8.0, Some(LimitOpts::default())).await.unwrap(), json!({"ok": false, "error": "read_only"}));
    let goe2 = ad.get(&cfg, &json!({"charger": "goe"})).unwrap();
    assert_eq!(goe2.kind(), "goe");

    let evcc = ad.get(&cfg, &json!({"charger": "evcc", "loadpoint": 2, "stopMode": "off"})).expect("evcc");
    assert_eq!(evcc.kind(), "evcc");
    assert!(evcc.mode_hook());
    assert!(evcc.caps().limit && evcc.caps().set_phases && !evcc.caps().dvhub_state);
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let s2 = Arc::clone(&seen);
    evcc.set_before_set_mode(Some(Arc::new(move |m: &str| s2.lock().unwrap().push(m.to_string()))));
    assert_eq!(evcc.stop(Default::default()).await.unwrap(), json!({"ok": false, "error": "read_only"}));
    assert!(evcc.dvhub_state(&json!({})).await.is_err(), "evcc hat kein dvhubState (TypeError wie Node)");
    svc.stop().await;
}

/// `dvhub`: EEBUS-Wallbox über `ctx.ports.eebus` (Node `ctx.eebus.deviceInfo/evMinCurrentA`),
/// Victron-EVCS-Unit über `ctx.ports.victron_gx` (Node `ctx.victronGx.findUnit('evcharger')`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eebus_und_victron_gx_aus_den_ports() {
    use dvhub_core::ports::{EebusLimits, EebusPort, PortResult, VictronGxUnits};
    struct Eebus;
    #[async_trait::async_trait]
    impl EebusPort for Eebus {
        fn limits(&self) -> EebusLimits {
            EebusLimits::default()
        }
        fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
            Vec::new()
        }
        async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> PortResult<()> {
            Ok(())
        }
        fn device_info(&self, ski: &str) -> Option<Value> {
            (ski == "abcd").then(|| {
                json!({"connected": true, "hasLpc": true, "name": "Box", "powerW": 4200,
                       "ev": {"connected": true, "opev": true, "opevStop": true, "maxA": 16, "powerW": 4200, "phasesA": [6, 6, 6], "soc": 55}})
            })
        }
        fn has_ev_limits(&self) -> bool {
            true
        }
        fn ev_min_current_a(&self, _ski: &str) -> Option<f64> {
            Some(6.0)
        }
    }
    struct Gx;
    impl VictronGxUnits for Gx {
        fn find_unit(&self, kind: &str) -> Option<u8> {
            (kind == "evcharger").then_some(42)
        }
    }
    let ctx = test_ctx(json!({"wallbox": {"type": "eebus", "eebus": {"ski": "ABCD"}, "victron": {}}, "victron": {"host": "127.0.0.1"}}));
    ctx.ports.eebus.install(Arc::new(Eebus));
    ctx.ports.victron_gx.install(Arc::new(Gx));
    let io: dvhub_devices::wallbox_io::Io = Arc::new(dvhub_devices::wallbox_ctx::CtxIo::new(ctx.clone()));
    let hub = dvhub_devices::wallbox_hub::WallboxHub::new(&ctx, io);
    let eebus = hub.cache.get("eebus").unwrap();
    assert!(eebus.is_configured(), "Gerät aus dem EEBUS-Port");
    let st = eebus.status(false).await;
    assert_eq!((st["ok"].clone(), st["charging"].clone(), st["vehicleSocPct"].clone()), (json!(true), json!(true), json!(55)), "{st}");
    let victron = hub.cache.get("victron").unwrap();
    assert_eq!(victron.identity().as_deref(), Some("victron|127.0.0.1|502|42"), "Unit aus dem GX-Port");
}

/// Die evcc-Anbindung bekommt den Abschnitt `evcc` der Konfiguration (Node `ctx.getCfg().evcc`), nicht die ganze
/// Konfiguration: sonst liest sie `url`/`pollIntervalMs` auf oberster Ebene und verbindet sich nie.
#[tokio::test]
async fn evcc_bekommt_den_abschnitt_evcc() {
    let ctx = test_ctx(json!({"evcc": {"url": "http://127.0.0.1:1", "pollIntervalMs": 7000}}));
    let io: dvhub_devices::wallbox_io::Io = Arc::new(dvhub_devices::wallbox_ctx::CtxIo::new(ctx.clone()));
    let hub = dvhub_devices::wallbox_hub::WallboxHub::new(&ctx, io);
    assert_eq!(hub.evcc.interval_ms(), 7000, "pollIntervalMs aus evcc.pollIntervalMs");
}

/// Victron-Wallbox eingestellt, aber mit dem Herstellerprofil nicht steuerbar → Systemhinweis
/// `wallbox_victron_blocked` (Node `refreshVictronWallboxWarning`: beim Start und nach jeder Konfig-Änderung gesetzt
/// bzw. entfernt).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn victron_wallbox_hinweis_folgt_der_konfig() {
    let hinweise = |c: &dvhub_core::Ctx| c.state.warnings_json().as_array().cloned().unwrap_or_default();
    let hat = |c: &dvhub_core::Ctx| hinweise(c).iter().any(|w| w["id"] == json!("wallbox_victron_blocked"));
    let warte = |c: dvhub_core::Ctx, soll: bool| async move {
        for _ in 0..100 {
            if c.state.warnings_json().as_array().is_some_and(|a| a.iter().any(|w| w["id"] == json!("wallbox_victron_blocked"))) == soll {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        false
    };
    // Liste der mitgelieferten Profile fehlt: im Zweifel gesperrt (Node: `unsupportedProfileIds()` = null).
    let ctx = test_ctx(json!({"manufacturer": "sma", "wallbox": {"type": "victron"}}));
    let svcs = dvhub_devices::services(&ctx);
    svcs[0].clone().start(ctx.clone()).await.unwrap();
    assert!(warte(ctx.clone(), true).await, "Hinweis fehlt beim Start: {:?}", hinweise(&ctx));
    let msg = hinweise(&ctx).into_iter().find(|w| w["id"] == json!("wallbox_victron_blocked")).unwrap()["message"].clone();
    assert!(msg.as_str().unwrap().starts_with("Die Victron-Wallbox lässt sich mit diesem Wechselrichter nicht steuern"), "{msg}");

    // Hersteller Victron: steuerbar, der Hinweis verschwindet.
    let mut lc = (*ctx.config.current()).clone();
    lc.effective_config["manufacturer"] = json!("victron");
    ctx.config.publish(lc);
    assert!(warte(ctx.clone(), false).await, "Hinweis bleibt nach Konfig-Wechsel");
    // Andere Wallbox-Art: kein Hinweis, auch bei gesperrtem Hersteller.
    let mut lc = (*ctx.config.current()).clone();
    lc.effective_config["manufacturer"] = json!("sma");
    lc.effective_config["wallbox"]["type"] = json!("goe");
    ctx.config.publish(lc);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!hat(&ctx));
    // Zurück auf Victron-Wallbox: wieder da.
    let mut lc = (*ctx.config.current()).clone();
    lc.effective_config["wallbox"]["type"] = json!("victron");
    ctx.config.publish(lc);
    assert!(warte(ctx.clone(), true).await, "Hinweis fehlt nach Konfig-Wechsel");
    svcs[0].stop().await;
    ctx.shutdown.trigger();
}
