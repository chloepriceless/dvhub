//! `services/victron-gx/devices.js` @ 84694cce gegen Rust: Suche, Leser und Dienst gegen dieselbe Fake-GX –
//! Anfragen in Reihenfolge, Ergebnisse, Fehlertexte, Status und Protokoll.

use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use dvhub_read::victron_gx_devices::{
    GX_PROBES, GxConn, GxDevices, read_acload, read_evcharger, read_heatpump, scan_gx_services, source_of,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Nachbau von `fakeGx` aus dem Generator.
#[derive(Clone)]
struct Fake {
    gx: Value,
    log: Arc<Mutex<Vec<Value>>>,
}

fn hash(seed: u64, a: u64) -> u32 {
    let mut h = ((seed * 2_654_435_761 + a * 40503) % 4_294_967_296) as u32;
    h ^= h >> 13;
    h = h.wrapping_mul(0x5bd1_e995);
    h ^ (h >> 15)
}

impl Fake {
    fn new(gx: &Value) -> Self {
        Self { gx: gx.clone(), log: Arc::default() }
    }
    fn take(&self) -> Vec<Value> {
        std::mem::take(&mut *self.log.lock().expect("t"))
    }
    fn answer(&self, r: &ReadRequest) -> Result<Vec<u16>, String> {
        let unit = u64::from(r.unit_id);
        if self.gx["silentUnits"].as_array().is_some_and(|s| s.iter().any(|x| x.as_u64() == Some(unit))) {
            return Err("modbus timeout".into());
        }
        let u = &self.gx["units"][unit.to_string()];
        let range = match u["kind"].as_str() {
            Some("evcharger") => (3800, 3850),
            Some("heatpump") => (5500, 5520),
            Some("acload") => (3900, 3950),
            Some("grid") => (2600, 2650),
            _ => (0, -1),
        };
        let (a, q) = (i64::from(r.address), i64::from(r.quantity));
        let missing = u["missing"].as_array().is_some_and(|m| m.iter().filter_map(Value::as_i64).any(|x| x >= a && x < a + q));
        if u.is_null() || a < range.0 || a + q > range.1 || missing {
            return Err("modbus exception 2 (illegal data address)".into());
        }
        if u["short"].as_i64() == Some(a) {
            return Ok(vec![1]);
        }
        let seed = self.gx["seed"].as_u64().unwrap_or(1);
        Ok((0..q)
            .map(|i| {
                let addr = a + i;
                u["words"][addr.to_string()].as_u64().map_or_else(|| (hash(seed + unit, addr as u64) & 0xffff) as u16, |w| w as u16)
            })
            .collect())
    }
}

impl RegisterSource for Fake {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.log.lock().expect("t").push(json!({
            "host": req.host, "port": req.port, "unitId": req.unit_id, "fc": req.fc, "address": req.address,
            "quantity": req.quantity, "timeoutMs": req.timeout_ms,
        }));
        let r = self.answer(&req);
        async move { r }
    }
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn vectors() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/victron_gx_devices.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    d
}

fn conn() -> GxConn {
    GxConn::new("127.0.0.1", Some(502), Some(800))
}

#[tokio::test]
async fn suche_wie_node() {
    let d = vectors();
    let mut bad = Vec::new();
    for s in d["scans"].as_array().expect("t") {
        let fake = Fake::new(&s["gx"]);
        let units: Vec<u8> = s["units"].as_array().expect("t").iter().map(|u| u.as_u64().expect("t") as u8).collect();
        let probes_owned: Vec<(String, u16)> = match s["probes"].as_array() {
            Some(p) => p.iter().map(|x| (x["kind"].as_str().expect("t").to_string(), x["address"].as_u64().expect("t") as u16)).collect(),
            None => GX_PROBES.iter().map(|(k, a)| ((*k).to_string(), *a)).collect(),
        };
        let probes: Vec<(&str, u16)> = probes_owned.iter().map(|(k, a)| (k.as_str(), *a)).collect();
        let r = scan_gx_services(&fake, &conn(), &units, &probes, s["firstOnly"].as_bool().expect("t")).await;
        let (res, err) = match r {
            Ok(f) => (serde_json::to_value(f).expect("t"), Value::Null),
            Err(e) => (Value::Null, Value::String(e)),
        };
        let req = Value::Array(fake.take());
        if !same(&res, &s["result"]) || err != s["error"] || !same(&req, &s["requests"]) {
            bad.push(format!("{}: node {} {} / rust {res} {err}", s["id"], s["result"], s["error"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[tokio::test]
async fn leser_wie_node() {
    let d = vectors();
    let mut bad = Vec::new();
    let readers = d["readers"].as_array().expect("t");
    assert!(readers.len() >= 12);
    for r in readers {
        let fake = Fake::new(&r["gx"]);
        let c = conn();
        let out = match r["kind"].as_str().expect("t") {
            "evcharger" => read_evcharger(&fake, &c, 7).await,
            "heatpump" => read_heatpump(&fake, &c, 7).await,
            _ => read_acload(&fake, &c, 7).await,
        };
        let (res, err) = match out {
            Ok(m) => (Value::Object(m), Value::Null),
            Err(e) => (Value::Null, Value::String(e)),
        };
        let req = Value::Array(fake.take());
        if !same(&res, &r["result"]) || err != r["error"] || !same(&req, &r["requests"]) {
            bad.push(format!("{}:\n  node {} {}\n  rust {res} {err}", r["id"], r["result"], r["error"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

#[tokio::test]
async fn dienst_wie_node() {
    let d = vectors();
    let mut bad = Vec::new();
    for sc in d["service"].as_array().expect("t") {
        let fake = Fake::new(&sc["gx"]);
        let clock = Arc::new(Mutex::new(1_765_000_000_000i64));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let (c2, l2) = (clock.clone(), logs.clone());
        let gx = Arc::new(GxDevices::new(
            fake.clone(),
            Arc::new(move || *c2.lock().expect("t")),
            Arc::new(move |e: &str, det: Value| l2.lock().expect("t").push(json!({ "e": e, "d": det }))),
        ));
        // Über den Port, den der Dienst in `ctx.ports.victron_gx` einsetzt (`dvhub-devices` liest ihn).
        let port: Arc<dyn dvhub_core::ports::VictronGxUnits> = Arc::new(dvhub_read::victron_gx_devices::GxUnitsPort(gx.clone()));
        let src = || source_of(&sc["cfg"], true);
        let supported = src().is_some();
        let steps = sc["steps"].as_array().expect("t");
        // scan
        let r1 = gx.scan(src()).await;
        let st1 = gx.status(supported).await;
        let q1 = Value::Array(fake.take());
        *clock.lock().expect("t") += 15_000;
        gx.refresh(src()).await;
        let st2 = gx.status(supported).await;
        let q2 = Value::Array(fake.take());
        *clock.lock().expect("t") += 15_000;
        let r3 = gx.scan(src()).await;
        let st3 = gx.status(supported).await;
        let q3 = Value::Array(fake.take());
        let find = port.find_unit("evcharger").map_or(Value::Null, Value::from);
        let checks = [
            ("scan1.result", &r1, &steps[0]["result"]),
            ("scan1.status", &st1, &steps[0]["status"]),
            ("scan1.requests", &q1, &steps[0]["requests"]),
            ("refresh.status", &st2, &steps[1]["status"]),
            ("refresh.requests", &q2, &steps[1]["requests"]),
            ("scan2.result", &r3, &steps[2]["result"]),
            ("scan2.status", &st3, &steps[2]["status"]),
            ("scan2.requests", &q3, &steps[2]["requests"]),
            ("findUnit", &find, &steps[2]["findEvcharger"]),
        ];
        for (what, got, want) in checks {
            if !same(got, want) {
                bad.push(format!("{} {what}:\n  node {want}\n  rust {got}", sc["id"]));
            }
        }
        let l = Value::Array(logs.lock().expect("t").clone());
        if !same(&l, &sc["logs"]) {
            bad.push(format!("{} logs: node {} / rust {l}", sc["id"], sc["logs"]));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n").chars().take(6000).collect::<String>());
}

/// Quelle, deren nächste Lesung nach `arm()` an einer Schranke wartet (für das Zusammentreffen `refresh` ↔ `scan`).
#[derive(Clone)]
struct Gated {
    fake: Fake,
    armed: Arc<std::sync::atomic::AtomicBool>,
    hit: Arc<tokio::sync::Notify>,
    open: Arc<tokio::sync::Notify>,
}

impl RegisterSource for Gated {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let wait = self.armed.swap(false, std::sync::atomic::Ordering::SeqCst);
        let (hit, open) = (self.hit.clone(), self.open.clone());
        let f = self.fake.read(req);
        async move {
            if wait {
                hit.notify_one();
                open.notified().await;
            }
            f.await
        }
    }
}

/// Node `refresh()` schreibt per `Object.assign` in die Objekte der Liste, die es beim Start durchläuft; ersetzt ein
/// `scan()` die Liste unterwegs, landen die Werte in den verwaisten alten Objekten. Rust darf die neue Liste daher
/// nicht mit dem alten Stand überschreiben.
#[tokio::test]
async fn auffrischen_waehrend_suche_wie_node() {
    let d = vectors();
    let sc = d["service"]
        .as_array()
        .expect("t")
        .iter()
        .find(|s| s["steps"][0]["result"]["devices"].as_u64().unwrap_or(0) > 0)
        .expect("Fall mit Geräten");
    let src = Gated { fake: Fake::new(&sc["gx"]), armed: Arc::default(), hit: Arc::default(), open: Arc::default() };
    let gx = Arc::new(GxDevices::new(src.clone(), Arc::new(|| 1_765_000_000_000), Arc::new(|_: &str, _: Value| {})));
    let conn = || source_of(&sc["cfg"], true);
    gx.scan(conn()).await;
    src.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    let g2 = gx.clone();
    let c2 = conn();
    let refresh = tokio::spawn(async move { g2.refresh(c2).await });
    src.hit.notified().await;
    gx.scan(conn()).await;
    src.open.notify_one();
    refresh.await.expect("t");
    let st = gx.status(true).await;
    for dev in st["devices"].as_array().expect("t") {
        assert!(dev.get("at").is_none(), "Werte des alten Durchlaufs dürfen nicht in der neuen Liste stehen: {dev}");
    }
}
