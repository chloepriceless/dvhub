//! PL-4 (Gesamtreview 21.12.2026): Was DVhub selbst plant (E-Auto, planbare Geräte, Heizstab), gehört nicht in die
//! gelernte Hauslast. Abgezogen wird nur, was frisch gemessen ist, geplant wird und im Hausverbrauch steckt.
#![allow(clippy::unwrap_used)]
use async_trait::async_trait;
use dvhub_core::Ctx;
use dvhub_core::ports::{MqttHandler, MqttHubPort, VehicleView};
use dvhub_devices::devices_hub::{DevicesHub, HubVehicleView};
use dvhub_devices::wallbox_hub::WallboxHub;
use dvhub_devices::wallbox_io::{HttpCall, HttpReply, MbCaps, MbConn, WallboxIo};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// evcc mit fester Antwort auf `/api/state`.
struct Evcc(Arc<Mutex<Value>>);
#[async_trait]
impl WallboxIo for Evcc {
    fn read_only(&self) -> bool {
        true
    }
    fn halted(&self) -> bool {
        false
    }
    fn now_ms(&self) -> f64 {
        0.0
    }
    async fn http(&self, _call: HttpCall) -> Result<HttpReply, String> {
        Ok(HttpReply { status: 200, body: self.0.lock().unwrap().to_string() })
    }
    fn modbus(&self) -> Option<MbCaps> {
        None
    }
    async fn mb_read(&self, _c: &MbConn, _fc: u8, _address: u16, _quantity: u16) -> Result<Vec<f64>, String> {
        Err("aus".into())
    }
    async fn mb_write_single(&self, _c: &MbConn, _address: u16, _value: f64) -> Result<(), String> {
        Err("aus".into())
    }
    async fn mb_write_multiple(&self, _c: &MbConn, _address: u16, _values: &[f64]) -> Result<(), String> {
        Err("aus".into())
    }
    async fn mb_write_coil(&self, _c: &MbConn, _address: u16, _on: bool) -> Result<(), String> {
        Err("aus".into())
    }
}

#[derive(Default)]
struct Mqtt(Mutex<Vec<(String, MqttHandler)>>);
impl MqttHubPort for Mqtt {
    fn subscribe(&self, pattern: &str, handler: MqttHandler) -> u64 {
        self.0.lock().unwrap().push((pattern.into(), handler));
        1
    }
}

struct Haus {
    view: HubVehicleView,
    wb: Arc<WallboxHub>,
    evcc: Arc<Mutex<Value>>,
    mqtt: Arc<Mqtt>,
    clock: Arc<FakeClock>,
}

fn haus(cfg: Value) -> Haus {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    haus_in(cfg, std::env::temp_dir().join(format!("dvhub-lasten-{}-{n}", std::process::id())), 1_797_000_000_000)
}

/// Haus mit eigenem Datenordner; `start` = Wanduhr.
fn haus_in(cfg: Value, dir: std::path::PathBuf, start: i64) -> Haus {
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config("/x/config.json");
    c.effective_config = cfg;
    let clock = Arc::new(FakeClock::new(start));
    let ctx = Ctx::for_tests(c, clock.clone(), dvhub_core::Paths::for_tests(dir));
    let mqtt = Arc::new(Mqtt::default());
    ctx.ports.mqtt_hub.install(mqtt.clone() as Arc<dyn MqttHubPort>);
    let evcc = Arc::new(Mutex::new(json!({"loadpoints": []})));
    let wb = WallboxHub::new(&ctx, Arc::new(Evcc(evcc.clone())));
    let w = wb.clone();
    let hub = DevicesHub::new(&ctx, Arc::new(move || Some(w.clone())));
    Haus { view: HubVehicleView { hub, ctx }, wb, evcc, mqtt, clock }
}

impl Haus {
    async fn laedt(&self, watt: &[f64]) {
        let l: Vec<Value> = watt.iter().map(|w| json!({"connected": true, "charging": *w > 0.0, "chargePower": w})).collect();
        *self.evcc.lock().unwrap() = json!({"loadpoints": l});
        self.wb.evcc.tick().await;
    }
    fn ohne_geplantes(&self, haus_w: f64) -> f64 {
        self.view.managed_load(Some(haus_w)).unwrap()["exManagedW"].as_f64().unwrap()
    }
}

fn cfg(ev: bool) -> Value {
    json!({"evcc": {"url": "http://127.0.0.1:7070"}, "wallbox": {"type": "evcc"},
        "optimizer": {"enabled": true, "eosProxy": {"enabled": true}, "eosOptimizeEv": ev}})
}

#[tokio::test]
async fn gemessenes_autoladen_wird_abgezogen_wenn_dvhub_das_auto_plant() {
    let h = haus(cfg(true));
    h.laedt(&[11_000.0]).await;
    assert_eq!(h.ohne_geplantes(11_600.0), 600.0);
    h.laedt(&[0.0]).await;
    assert_eq!(h.ohne_geplantes(600.0), 600.0);
}

#[tokio::test]
async fn ohne_autoplanung_bleibt_die_hauslast_unveraendert() {
    let h = haus(cfg(false));
    h.laedt(&[11_000.0]).await;
    assert_eq!(h.ohne_geplantes(11_600.0), 11_600.0);
}

/// Nur der Ladepunkt eines geplanten Autos zählt; das Auto eines Gasts an der zweiten Box bleibt Hauslast.
#[tokio::test]
async fn nur_ladepunkte_geplanter_autos() {
    let h = haus(cfg(true));
    h.laedt(&[4_000.0, 7_000.0]).await;
    assert_eq!(h.ohne_geplantes(11_500.0), 7_500.0);
}

/// Hängt die Wallbox nicht im gemessenen Hausverbrauch, wird nichts abgezogen – auch nicht in Momenten, in denen das
/// Haus zufällig mehr braucht als das Auto.
#[tokio::test]
async fn wallbox_vor_dem_hauszaehler_wird_nicht_abgezogen() {
    let h = haus(cfg(true));
    for _ in 0..40 {
        h.laedt(&[4_000.0]).await;
        assert_eq!(h.ohne_geplantes(500.0), 500.0);
        h.clock.advance(5_000);
    }
    assert_eq!(h.ohne_geplantes(5_000.0), 5_000.0, "nachweislich nicht im Hausverbrauch");
}

/// Der kurze Versatz beim Ladeende (evcc meldet noch, der Zähler schon nicht mehr) ist kein solcher Nachweis.
#[tokio::test]
async fn kurzer_versatz_schaltet_den_abzug_nicht_ab() {
    let h = haus(cfg(true));
    for _ in 0..12 {
        h.laedt(&[4_000.0]).await;
        assert_eq!(h.ohne_geplantes(500.0), 500.0);
        h.clock.advance(5_000);
    }
    assert_eq!(h.ohne_geplantes(4_500.0), 500.0);
}

/// Planbare Geräte zieht DVhub ab (EOS plant ihren Lauf), andere gemessene Geräte nicht.
#[tokio::test]
async fn nur_geplante_geraete() {
    let mut c = cfg(false);
    let dev = |id: &str, extra: Value| {
        let mut d = json!({"id": id, "name": id, "managed": true, "adapter": "mqtt-generic", "mqtt": {"topic": format!("t/{id}"), "powerField": "power"}});
        d.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        d
    };
    c["devices"] = json!([
        dev(
            "spuele",
            json!({"managed": false, "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 1000, "durationH": 2},
            "endpoint": {"type": "mqtt_publish", "commandTopic": "t/spuele/set"}})
        ),
        dev("tv", json!({})),
    ]);
    let h = haus(c);
    h.view.hub.devices.start().await;
    for (n, w) in [("spuele", 800), ("tv", 300)] {
        for (_, f) in h.mqtt.0.lock().unwrap().iter().filter(|(p, _)| *p == format!("t/{n}")) {
            f(&format!("t/{n}"), format!("{{\"power\": {w}}}").as_bytes(), false);
        }
    }
    let r = h.view.managed_load(Some(2_000.0)).unwrap();
    assert_eq!(r["exManagedW"], json!(1200), "{r}");
    assert_eq!(r["deviceIds"], json!(["spuele"]), "{r}");
}

/// Gegenprüfung P3-3: Dasselbe Gerät hat eine eigene Leistung und hängt an einer gemessenen Steckdose. Abgezogen wird eine Messung:
/// die eigene, ohne frische eigene die der Steckdose. Zwei Geräte an einer Steckdose ziehen sie auch nur einmal ab.
#[tokio::test]
async fn je_geplantem_geraet_nur_eine_messung() {
    for (eigene, zwei, want) in [(true, false, 1_200.0), (false, false, 1_100.0), (false, true, 1_100.0)] {
        let geraet = |id: &str| {
            json!({"id": id, "name": id, "adapter": "mqtt-generic", "mqtt": {"topic": format!("t/{id}"), "powerField": "power"},
                "schedulable": true, "kind": "deferrable", "plan": {"energyWh": 1000, "durationH": 2},
                "endpoint": {"type": "shelly", "shellyDeviceId": "dose"}})
        };
        let mut c = cfg(false);
        let mut list = vec![geraet("spuele")];
        if zwei {
            list.push(geraet("trockner"));
        }
        list.insert(
            0,
            json!({"id": "dose", "name": "dose", "adapter": "mqtt-generic", "mqtt": {"topic": "t/dose", "powerField": "power"}}),
        );
        c["devices"] = Value::Array(list);
        let h = haus(c);
        h.view.hub.devices.start().await;
        for (n, w) in [("spuele", 800), ("dose", 900)] {
            if n == "spuele" && !eigene {
                continue;
            }
            for (_, f) in h.mqtt.0.lock().unwrap().iter().filter(|(p, _)| *p == format!("t/{n}")) {
                f(&format!("t/{n}"), format!("{{\"power\": {w}}}").as_bytes(), false);
            }
        }
        assert_eq!(h.ohne_geplantes(2_000.0), want, "eigene Messung {eigene}, zwei Geräte {zwei}");
    }
}

/// Gegenprüfung P3-4: Frische 0 W der Wallbox sind ein Messwert. TeslaMate meldet das Ladeende später und in ganzen kW; nur ohne
/// frischen Wert der Wallbox gilt es.
#[tokio::test]
async fn null_watt_der_wallbox_schlaegt_teslamate() {
    use dvhub_devices::managed_load::separate_load;
    let now = 1_797_000_000_000_f64;
    let input = json!({"loadW": 9_000, "nowMs": now, "devices": [], "homeGeofence": "Zuhause",
        "tesla": {"chargingState": "Charging", "geofence": "Zuhause", "chargerPower": 7},
        "teslaUpdatedAt": {"chargingState": now, "geofence": now, "chargerPower": now}});
    for (wallbox, want) in [(Some(0.0), 9_000), (None, 2_000), (Some(6_800.0), 2_200)] {
        assert_eq!(separate_load(&input, now, None, wallbox)["exManagedW"], json!(want), "Wallbox {wallbox:?}");
    }
    let mut c = cfg(true);
    c["integrations"] = json!({"tesla": {"enabled": true}});
    let h = haus(c);
    h.laedt(&[0.0]).await;
    assert_eq!(h.view.planned_wallbox_w(&h.view.ctx.config.effective()), Some(0.0));
    // Zweiter Ladepunkt 0 W, am ersten fehlt der Messwert: kein Nachweis, dass kein Auto lädt.
    *h.evcc.lock().unwrap() =
        json!({"loadpoints": [{"connected": true, "charging": true}, {"connected": true, "charging": false, "chargePower": 0}]});
    h.wb.evcc.tick().await;
    assert_eq!(h.view.planned_wallbox_w(&h.view.ctx.config.effective()), None);
}

/// Gegenprüfung P3-1: Der Nachweis „Wallbox nicht im Hausverbrauch“ übersteht einen Neustart, gilt aber höchstens 24 Stunden.
#[tokio::test]
async fn nachweis_uebersteht_den_neustart() {
    let start = 1_797_000_000_000;
    for (pause_h, gilt) in [(1i64, true), (25, false), (-2, false)] {
        let dir = std::env::temp_dir().join(format!("dvhub-nachweis-{}-{pause_h}", std::process::id()));
        let h = haus_in(cfg(true), dir.clone(), start);
        for _ in 0..40 {
            h.laedt(&[4_000.0]).await;
            h.ohne_geplantes(500.0);
            h.clock.advance(5_000);
        }
        let h = haus_in(cfg(true), dir, start + pause_h * 3_600_000);
        h.laedt(&[4_000.0]).await;
        assert_eq!(h.ohne_geplantes(5_000.0), if gilt { 5_000.0 } else { 1_000.0 }, "Neustart nach {pause_h} h");
        h.clock.advance(24 * 3_600_000);
        h.laedt(&[4_000.0]).await;
        assert_eq!(h.ohne_geplantes(5_000.0), 1_000.0, "nach weiteren 24 h neu prüfen");
    }
}
