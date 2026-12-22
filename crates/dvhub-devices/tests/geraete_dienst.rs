//! Dienst „devices“ und Routen `/api/devices*`, `/api/vehicle-evcc*` am Test-Ctx (Nur-Lese-Tor, keine Datenbank,
//! keine Geräte): ohne Dienst wie Node ohne `ctx.deviceService`/`ctx.vehicleEvcc`, mit Dienst Liste, Einzelgerät,
//! Zustände über den Bus; Speichern planbarer Geräte und der evcc-Fahrzeug-Einstellungen über `ConfigWriter`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::ports::ConfigWriter;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn test_ctx(cfg_v: Value) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.raw_config = cfg_v.clone();
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(1_700_000_000_000)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p08-geraete-{}", std::process::id()))),
    )
}

async fn req(ctx: &dvhub_core::Ctx, method: http::Method, uri: &str, body: Option<&str>) -> (u16, Value) {
    let table = dvhub_core::http::RouteTable::new(dvhub_devices::routes(ctx)).unwrap();
    let (r, _) = table.find(&method, uri).unwrap_or_else(|| panic!("keine Route {method} {uri}"));
    assert_eq!(r.meta.package, "P08");
    let b = body.map_or_else(axum::body::Body::empty, |s| axum::body::Body::from(s.to_string()));
    let rq = http::Request::builder().method(method).uri(uri).body(b).unwrap();
    let resp = r.handler.call(rq, ctx.clone()).await;
    let status = resp.status().as_u16();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[derive(Default)]
struct Writer(Mutex<Vec<Value>>);

#[async_trait::async_trait]
impl ConfigWriter for Writer {
    async fn save_and_apply(&self, _ctx: &dvhub_core::Ctx, next: Value) -> Result<Value, String> {
        self.0.lock().unwrap().push(next);
        Ok(json!({"ok": true, "restartRequired": false}))
    }
}

const GET: http::Method = http::Method::GET;
const POST: http::Method = http::Method::POST;
const DELETE: http::Method = http::Method::DELETE;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_dienst_wie_node() {
    let ctx = test_ctx(json!({}));
    assert_eq!(req(&ctx, GET, "/api/devices", None).await, (200, json!([])));
    assert_eq!(req(&ctx, GET, "/api/devices/x", None).await, (404, json!({"error": "Device not found"})));
    assert_eq!(req(&ctx, GET, "/api/devices/", None).await, (400, json!({"error": "Missing device ID"})));
    assert_eq!(req(&ctx, GET, "/api/devices/a%2Fb", None).await, (400, json!({"ok": false, "error": "invalid_device_id"})));
    assert_eq!(req(&ctx, POST, "/api/vehicle-evcc/refresh", None).await, (503, json!({"ok": false, "error": "vehicle_evcc_unavailable"})));
    let (s, b) = req(&ctx, GET, "/api/vehicle-evcc", None).await;
    assert_eq!(s, 200);
    assert_eq!(b["state"], Value::Null);
    assert_eq!(b["settings"]["enabled"], json!(false));
    assert_eq!(b["catalog"]["evccVersion"], json!("0.317.2"));
    let (s, b) = req(&ctx, GET, "/api/devices/schedulable", None).await;
    assert_eq!(s, 200);
    assert_eq!((b["ok"].clone(), b["devices"].clone(), b["mypv"].clone()), (json!(true), json!([]), Value::Null));
    assert_eq!(b["kinds"], json!(["deferrable", "modulating"]));
    // Ohne Speicherweg (`dvhub-api` nicht eingesetzt): wie ein Speicherfehler in Node.
    let (s, b) = req(&ctx, POST, "/api/vehicle-evcc/settings", Some("{\"enabled\":false}")).await;
    assert_eq!((s, b), (500, json!({"ok": false, "error": "save failed"})));
    assert_eq!(
        req(&ctx, POST, "/api/vehicle-evcc/settings", Some("{kaputt")).await,
        (400, json!({"ok": false, "error": "invalid_json_body"}))
    );
    assert_eq!(req(&ctx, POST, "/api/devices/schedulable", Some("{kaputt")).await, (400, json!({"ok": false, "error": "invalid_json"})));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mit_dienst_liste_geraet_und_zustaende() {
    let cfg = json!({
        "devices": [
            {"id": "wp", "name": "Wärmepumpe", "adapter": "mqtt-generic", "mqtt": {"topic": "haus/wp", "powerField": "p"}},
            {"id": "steckdose", "name": "Steckdose", "adapter": "shelly-http", "shelly": {"host": "8.8.8.8"}},
        ],
        "wallbox": {"type": "goe", "goe": {"url": "http://127.0.0.1:1"}},
    });
    let ctx = test_ctx(cfg);
    let svcs = dvhub_devices::services(&ctx);
    for s in &svcs {
        Arc::clone(s).start(ctx.clone()).await.unwrap();
    }
    let (s, list) = req(&ctx, GET, "/api/devices", None).await;
    assert_eq!(s, 200);
    let ids: Vec<&str> = list.as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["wp"], "Shelly mit öffentlicher Adresse gesperrt (SSRF), MQTT-Gerät da");
    let (s, d) = req(&ctx, GET, "/api/devices/wp", None).await;
    assert_eq!(s, 200);
    assert_eq!((d["id"].clone(), d["history"].clone()), (json!("wp"), json!([])), "ohne Datenbank leerer Verlauf");
    let (s, b) = req(&ctx, GET, "/api/vehicle-evcc", None).await;
    assert_eq!(s, 200);
    assert_eq!(b["state"]["install"], json!({"state": "none", "error": null}));
    assert_eq!(b["state"]["running"], json!(false));
    let (s, b) = req(&ctx, GET, "/api/devices/schedulable", None).await;
    assert_eq!(s, 200);
    assert!(b["mypv"].is_object(), "{b}");
    assert_eq!(b["shellyDevices"], json!([{"id": "steckdose", "name": "Steckdose"}]));
    // Bus für andere Pakete: angesteckt unbekannt (Box nicht erreichbar, keine Fahrzeugquelle).
    let cmd = dvhub_core::bus::Command::new("ev_plugged", Value::Null, dvhub_core::bus::CommandOrigin::Internal("test"));
    assert_eq!(ctx.bus.call("devices", cmd, std::time::Duration::from_secs(5)).await.unwrap(), Value::Null);
    // Schalten im Nur-Lese-Tor: wie Node `read_only`.
    let cmd = dvhub_core::bus::Command::new("set_output", json!({"id": "x", "on": true}), dvhub_core::bus::CommandOrigin::Internal("test"));
    assert_eq!(ctx.bus.call("devices", cmd, std::time::Duration::from_secs(5)).await.unwrap(), json!({"ok": false, "error": "read_only"}));
    for s in &svcs {
        s.stop().await;
    }
    ctx.shutdown.trigger();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planbare_geraete_speichern_und_loeschen() {
    let ctx = test_ctx(json!({"devices": [{"id": "steckdose", "adapter": "shelly-http", "shelly": {"host": "192.168.1.9"}}]}));
    let w = Arc::new(Writer::default());
    ctx.ports.config_writer.install(Arc::clone(&w) as Arc<dyn ConfigWriter>);
    let (s, b) = req(&ctx, POST, "/api/devices/schedulable", Some("{\"id\":\"x\"}")).await;
    assert_eq!((s, b["error"].clone()), (422, json!("validation_failed")));
    assert!(b["details"].as_array().is_some_and(|a| !a.is_empty()));
    let dev = json!({"id": "spuel", "name": "Spülmaschine", "kind": "deferrable", "plan": {"energyWh": 1500, "durationH": 2},
        "endpoint": {"type": "mqtt_expose"}});
    let (s, b) = req(&ctx, POST, "/api/devices/schedulable", Some(&dev.to_string())).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!((b["ok"].clone(), b["restartRequired"].clone(), b["device"]["id"].clone()), (json!(true), json!(false), json!("spuel")));
    let saved = w.0.lock().unwrap().last().cloned().unwrap();
    let ids: Vec<&str> = saved["devices"].as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["steckdose", "spuel"], "andere Geräte bleiben, neues hinten");
    assert_eq!(saved["devices"][1]["schedulable"], json!(true));
    assert_eq!(
        req(&ctx, DELETE, "/api/devices/schedulable/spuel", None).await,
        (404, json!({"ok": false, "error": "not_found"})),
        "nicht in der Konfig"
    );
    assert_eq!(req(&ctx, DELETE, "/api/devices/schedulable/", None).await, (400, json!({"ok": false, "error": "id_required"})));
    let ctx2 = test_ctx(saved);
    ctx2.ports.config_writer.install(Arc::clone(&w) as Arc<dyn ConfigWriter>);
    assert_eq!(req(&ctx2, DELETE, "/api/devices/schedulable/spuel/x", None).await, (200, json!({"ok": true, "deleted": "spuel"})));
    assert_eq!(
        w.0.lock().unwrap().last().unwrap()["devices"],
        json!([{"id": "steckdose", "adapter": "shelly-http", "shelly": {"host": "192.168.1.9"}}])
    );
    // Shelly-Geräte nicht planbar → DELETE findet es nicht.
    assert_eq!(req(&ctx2, DELETE, "/api/devices/schedulable/steckdose", None).await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fahrzeug_evcc_einstellungen() {
    let ctx = test_ctx(json!({}));
    let w = Arc::new(Writer::default());
    ctx.ports.config_writer.install(Arc::clone(&w) as Arc<dyn ConfigWriter>);
    let (s, b) = req(&ctx, POST, "/api/vehicle-evcc/settings", Some("{\"enabled\":true,\"template\":\"gibtsnicht\"}")).await;
    assert_eq!((s, b["error"].clone()), (400, json!("invalid")));
    assert!(w.0.lock().unwrap().is_empty(), "ungültig → nicht gespeichert");
    let (s, b) = req(&ctx, POST, "/api/vehicle-evcc/settings", Some("{\"enabled\":false,\"intervalMin\":30}")).await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["settings"]["intervalMin"], json!(30));
    assert_eq!(w.0.lock().unwrap()[0]["vehicleEvcc"]["enabled"], json!(false));
}

/// Port `vehicle_view`: der Dienst `devices` setzt die Fahrzeug-/Wallbox-Quellen für die
/// E-Auto-Planung (`dvhub-ev`) ein; ohne Dienst Vorgaben (`None`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fahrzeug_sicht_fuer_p10() {
    let ctx = test_ctx(json!({"wallbox": {"type": "goe", "goe": {"url": "http://127.0.0.1:1"}}}));
    assert!(ctx.ports.vehicle_view.get().vehicle_evcc_state().is_none());
    let svcs = dvhub_devices::services(&ctx);
    for s in &svcs {
        Arc::clone(s).start(ctx.clone()).await.unwrap();
    }
    let v = ctx.ports.vehicle_view.get();
    assert!(v.vehicle_evcc_state().is_some(), "vehicleEvcc.getState()");
    assert!(v.vehicle_mqtt_state().is_some());
    assert!(v.vehicle_pull_state("http").is_some());
    assert!(v.teslamate_state().is_some());
    let main = v.main_wallbox_state().expect("mainWallbox.state()");
    assert_eq!(main["type"], json!("goe"), "{main}");
    assert!(v.main_wallbox_is_direct(), "go-e ist direkt");
    assert!(v.evcc_status().is_some());
    for s in &svcs {
        s.stop().await;
    }
}

/// `GET /api/devices/schedulable` → `mqttTopics` wie Node `(ctx.mqttTopicObserver?.getTopics?.() || []).slice(0, 200)`
/// (`dvhub-read`: `MqttHubPort::topics()`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mqtt_topics_aus_dem_beobachter() {
    struct Hub;
    impl dvhub_core::ports::MqttHubPort for Hub {
        fn topics(&self) -> Vec<Value> {
            (0..250).map(|i| json!({"topic": format!("haus/t{i}"), "count": 1})).collect()
        }
    }
    let ctx = test_ctx(json!({}));
    ctx.ports.mqtt_hub.install(Arc::new(Hub));
    let (s, b) = req(&ctx, GET, "/api/devices/schedulable", None).await;
    assert_eq!(s, 200);
    let t = b["mqttTopics"].as_array().unwrap();
    assert_eq!(t.len(), 200);
    assert_eq!(t[0], json!({"topic": "haus/t0", "count": 1}));
}

struct Bruecke(Value);
#[async_trait::async_trait]
impl dvhub_core::ports::DeviceBridgeView for Bruecke {
    fn status(&self) -> Value {
        self.0.clone()
    }
}

/// A-P08-25: Node `bridge: ctx.eosDeviceBridge?.getStatus?.() || null` – Status der EOS-Geräte-Brücke, ohne Brücke `null`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schedulable_zeigt_den_bruecken_status() {
    let ctx = test_ctx(json!({}));
    let (_, b) = req(&ctx, GET, "/api/devices/schedulable", None).await;
    assert_eq!(b["bridge"], Value::Null);
    let st = json!({ "lastTickAt": "2026-12-13T10:00:00.000Z", "lastError": null, "devices": [{ "id": "wp1", "ok": true }] });
    ctx.ports.device_bridge.install(Arc::new(Bruecke(st.clone())));
    let (s, b) = req(&ctx, GET, "/api/devices/schedulable", None).await;
    assert_eq!((s, b["bridge"].clone()), (200, st));
}

struct ZaehlBruecke(Arc<std::sync::atomic::AtomicUsize>);
#[async_trait::async_trait]
impl dvhub_core::ports::DeviceBridgeView for ZaehlBruecke {
    async fn apply(&self) -> Value {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        json!({"ok": true})
    }
}

/// Nach dem Speichern eines planbaren Geräts wendet die Brücke die Liste sofort an (Node `apply()`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn speichern_stoesst_die_bruecke_an() {
    let ctx = test_ctx(json!({}));
    let w = Arc::new(Writer::default());
    ctx.ports.config_writer.install(Arc::clone(&w) as Arc<dyn ConfigWriter>);
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    ctx.ports.device_bridge.install(Arc::new(ZaehlBruecke(Arc::clone(&n))));
    let dev = json!({"id": "spuel", "name": "Spülmaschine", "kind": "deferrable", "plan": {"energyWh": 1500, "durationH": 2},
        "endpoint": {"type": "mqtt_expose"}});
    let (s, _) = req(&ctx, POST, "/api/devices/schedulable", Some(&dev.to_string())).await;
    assert_eq!(s, 200);
    for _ in 0..50 {
        if n.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 1);
}
