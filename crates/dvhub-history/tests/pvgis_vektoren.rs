//! Golden-Vergleich `pvgis_expected_production` gegen Node 22 (`fixtures/pvgis-node.mjs` → `data/pvgis-node.json`):
//! reine Funktionen, Abruf je Dachfläche, Zwischenspeicher und der Dienst (`refresh`). Netz nur gegen eine
//! HTTP-Attrappe auf 127.0.0.1 (Antworten nach Drehbuch, aufgezeichnet werden die Zielpfade).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_history::history_import::{FetchFailure, FetchReply};
use dvhub_history::pv_strings::PvFetch;
use dvhub_history::pvgis_expected_production as p;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NODE_BASE: &str = "https://re.jrc.ec.europa.eu";

fn fixture() -> Value {
    serde_json::from_str(include_str!("data/pvgis-node.json")).unwrap()
}

/// `"__undefined__"` → fehlt; `"__num:Infinity"` → Text `Infinity` (`Number("Infinity")` = ∞ wie JS-Wert 1e400).
fn fix(v: &Value) -> Value {
    match v {
        Value::String(s) if s.starts_with("__num:") => Value::String(s[6..].to_string()),
        Value::Array(a) => Value::Array(a.iter().map(fix).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), fix(v))).collect()),
        o => o.clone(),
    }
}

fn opt(v: &Value) -> Option<Value> {
    (v != "__undefined__").then(|| fix(v))
}

/// Alle Zahlen als f64 (`10` und `10.0` sind für JS dieselbe Zahl).
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) => json!(n.as_f64().unwrap()),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), norm(v))).collect()),
        o => o.clone(),
    }
}

fn num(v: Option<&Value>) -> f64 {
    dvhub_config::js::to_number(v)
}

#[test]
fn aspekt_wie_node() {
    for c in fixture()["aspect"].as_array().unwrap() {
        assert_eq!(p::azimuth_deg_to_pvgis_aspect(c["a"].as_f64().unwrap()), c["r"].as_f64().unwrap(), "{c}");
    }
}

#[test]
fn eingabe_hash_wie_node() {
    let f = fixture();
    let rows = f["hash"].as_array().unwrap();
    assert!(rows.len() > 30);
    for c in rows {
        let lat = opt(&c["lat"]);
        let lon = opt(&c["lon"]);
        let planes = c["planes"].as_array().unwrap();
        let got = p::pvgis_inputs_hash(num(lat.as_ref()), num(lon.as_ref()), planes, c["loss"].as_f64().unwrap());
        assert_eq!(got, c["h"].as_str().unwrap(), "{c}");
    }
}

#[test]
fn geometrie_filter_wie_node() {
    for c in fixture()["geometry"].as_array().unwrap() {
        let input = opt(&c["in"]);
        let want = fix(&c["r"]);
        let got = Value::Array(p::planes_with_geometry(input.as_ref()));
        assert_eq!(norm(&got), norm(&want), "{c}");
    }
}

#[test]
fn flaechen_aus_der_konfig_wie_node() {
    for c in fixture()["resolve"].as_array().unwrap() {
        let cfg = opt(&c["cfg"]).unwrap_or(Value::Null);
        let got = Value::Array(p::resolve_planes_from_config(&cfg));
        assert_eq!(norm(&got), norm(&c["r"]), "{c}");
    }
}

// ── HTTP-Attrappe auf 127.0.0.1 ───────────────────────────────────────────────────────────────────────────────────

type Script = Arc<Mutex<VecDeque<Value>>>;

struct Stub {
    base: String,
    script: Script,
    targets: Arc<Mutex<Vec<String>>>,
}

async fn stub() -> Stub {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let script: Script = Arc::default();
    let targets: Arc<Mutex<Vec<String>>> = Arc::default();
    let (s2, t2) = (script.clone(), targets.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let (script, targets) = (s2.clone(), t2.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    match sock.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let target = head.split_whitespace().nth(1).unwrap_or("").to_string();
                targets.lock().unwrap().push(target);
                let Some(r) = script.lock().unwrap().pop_front() else { return };
                if r.get("throw").is_some() {
                    return; // Verbindung ohne Antwort schließen (Netzfehler)
                }
                let body = r["body"].as_str().unwrap_or("");
                let reply = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    r["status"].as_u64().unwrap_or(200),
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    Stub { base: format!("http://127.0.0.1:{port}/api/v5_2/PVcalc"), script, targets }
}

impl Stub {
    fn load(&self, script: &Value) {
        *self.script.lock().unwrap() = script.as_array().unwrap().iter().cloned().collect();
    }
    fn seen(&self) -> Vec<String> {
        self.targets.lock().unwrap().clone()
    }
}

/// Abruf wie `HttpPvFetch`, aber über den Heimnetz-Weg (die Attrappe ist 127.0.0.1; der Internet-Weg lehnt das ab).
struct LanFetch(dvhub_core::OutboundHttp);

#[async_trait]
impl PvFetch for LanFetch {
    async fn get(&self, url: &str, _h: &[(&str, String)], timeout_ms: u64, _lan: bool) -> Result<FetchReply, FetchFailure> {
        let fail = |m: &str| FetchFailure { code: None, timeout: false, message: m.into() };
        let rb = self.0.lan(http::Method::GET, url).map_err(|e| fail(&e.to_string()))?;
        let res = rb.timeout(std::time::Duration::from_millis(timeout_ms)).send().await.map_err(|_| fail("fetch failed"))?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|_| fail("fetch failed"))?;
        Ok(FetchReply { status, text })
    }
}

fn lan() -> LanFetch {
    LanFetch(dvhub_core::OutboundHttp::new(dvhub_core::outbound::OutboundOptions::default()))
}

fn node_targets(v: &Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|u| u.as_str().unwrap().strip_prefix(NODE_BASE).unwrap().to_string()).collect()
}

fn without_fetched_at(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        assert!(o.get("fetchedAt").is_some_and(|f| f.as_str().is_some_and(|s| s.ends_with('Z'))), "fetchedAt fehlt");
        o.insert("fetchedAt".into(), json!("string"));
    }
    v
}

#[tokio::test]
async fn abruf_und_summe_wie_node() {
    let s = stub().await;
    let f = lan();
    let now = 1_796_601_600_000_i64;
    for c in fixture()["compute"].as_array().unwrap() {
        s.targets.lock().unwrap().clear();
        s.load(&c["script"]);
        let lat = fix(&c["lat"]);
        let lon = fix(&c["lon"]);
        let loss = c.get("lossPct").and_then(Value::as_f64).unwrap_or(14.0);
        let got = p::compute_pvgis_monthly_production(&f, &s.base, num(Some(&lat)), num(Some(&lon)), &c["planes"], loss, now).await;
        let want = if c["r"].is_null() { None } else { Some(norm(&c["r"])) };
        assert_eq!(got.map(|g| norm(&without_fetched_at(g))), want, "{}", c["name"]);
        assert_eq!(s.seen(), node_targets(&c["urls"]), "{}: Abrufe", c["name"]);
    }
}

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-pvgis-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn zwischenspeicher_lesen_wie_node() {
    let d = tmp("cached");
    let cp = d.join("c.json");
    for c in fixture()["cached"].as_array().unwrap() {
        let _ = std::fs::remove_file(&cp);
        if let Some(t) = c["file"].as_str() {
            std::fs::write(&cp, t).unwrap();
        }
        let got = p::read_cached_pvgis_monthly(&cp, c.get("planes")).map(Value::Array);
        let want = if c["r"].is_null() { None } else { Some(norm(&c["r"])) };
        assert_eq!(got.map(|g| norm(&g)), want, "{}", c["name"]);
    }
    let _ = std::fs::remove_dir_all(&d);
}

fn strip_fetched_at(raw: &str) -> String {
    let key = "\"fetchedAt\": \"";
    let Some(i) = raw.find(key) else { return raw.to_string() };
    let rest = &raw[i + key.len()..];
    let j = rest.find('"').unwrap();
    format!("{}{key}T\"{}", &raw[..i], &rest[j + 1..])
}

#[tokio::test]
async fn dienst_refresh_wie_node() {
    let s = stub().await;
    let now = 1_796_601_600_000_i64;
    for c in fixture()["refresh"].as_array().unwrap() {
        let d = tmp("refresh");
        let cache = p::cache_path(&d);
        s.targets.lock().unwrap().clear();
        s.load(&c["script"]);
        let cur: Arc<Mutex<Value>> = Arc::default();
        let c2 = cur.clone();
        let svc = p::PvgisExpectedProduction {
            cache_path: cache.clone(),
            get_cfg: Arc::new(move || c2.lock().unwrap().clone()),
            fetch: Arc::new(lan()),
            now_ms: Arc::new(move || now),
            base: s.base.clone(),
        };
        // Bewusste Abweichung S13-Historie: Schritt 3 der ersten Aufnahme ist der Node-Fehler „Standort geändert, Ablage gilt
        // weiter“ (48,1 → 48,2); Rust ruft dann neu ab (siehe `standortaenderung_holt_neu`).
        let steps = if c["name"] == "Erstlauf, dann Treffer, dann andere Geometrie" { 3 } else { usize::MAX };
        for (i, (cfg, step)) in c["cfgs"].as_array().unwrap().iter().zip(c["steps"].as_array().unwrap()).take(steps).enumerate() {
            *cur.lock().unwrap() = cfg.clone();
            let before = s.seen().len();
            let r = svc.refresh().await;
            let name = format!("{} Schritt {i}", c["name"]);
            assert_eq!(norm(&r), norm(&step["r"]), "{name}");
            assert_eq!((s.seen().len() - before) as u64, step["calls"].as_u64().unwrap(), "{name}: Abrufe");
            match std::fs::read_to_string(&cache) {
                Ok(raw) => {
                    let parsed: Value = serde_json::from_str(&raw).unwrap();
                    assert_eq!(norm(&without_fetched_at(parsed)), norm(&step["file"]), "{name}: Datei");
                    assert_eq!(strip_fetched_at(&raw), step["raw"].as_str().unwrap(), "{name}: Dateitext");
                }
                Err(_) => assert!(step["file"].is_null(), "{name}: Datei fehlt"),
            }
        }
        assert_eq!(s.seen(), node_targets(&c["urls"]), "{}: alle Abrufe", c["name"]);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[tokio::test]
async fn dienst_schreibfehler_wie_node() {
    let s = stub().await;
    let d = tmp("blocker");
    std::fs::write(d.join("blocker"), "x").unwrap();
    s.load(&json!([{ "status": 200, "body": serde_json::to_string(&json!({ "outputs": { "monthly": { "fixed": (1..=12).map(|m| json!({"month": m, "E_m": 10})).collect::<Vec<_>>() } } })).unwrap() }]));
    let cfg = json!({ "forecast": { "location": { "latitude": 1, "longitude": 2 }, "pv": { "strings": [{ "kwp": 1, "tiltDeg": 2, "azimuthDeg": 3 }] } } });
    let svc = p::PvgisExpectedProduction {
        cache_path: d.join("blocker").join("sub").join("c.json"),
        get_cfg: Arc::new(move || cfg.clone()),
        fetch: Arc::new(lan()),
        now_ms: Arc::new(|| 0),
        base: s.base.clone(),
    };
    let r = svc.refresh().await;
    assert_eq!(r["ok"], json!(false));
    assert!(r["error"].as_str().unwrap().starts_with("cache write failed:"), "{r}");
    let want = fixture()["writeError"]["r"]["error"].as_str().unwrap().to_string();
    assert!(r["error"].as_str().unwrap().starts_with(&want));
    let _ = std::fs::remove_dir_all(&d);
}

/// S13-Historie P2: korrigierte Koordinaten bei gleicher Dachgeometrie gelten nicht mehr als „Ablage aktuell“.
#[tokio::test]
async fn standortaenderung_holt_neu() {
    let s = stub().await;
    let fx = fixture();
    let c = &fx["refresh"].as_array().unwrap()[0];
    let d = tmp("standort");
    let cache = p::cache_path(&d);
    s.load(&c["script"]);
    let cur: Arc<Mutex<Value>> = Arc::default();
    let c2 = cur.clone();
    let svc = p::PvgisExpectedProduction {
        cache_path: cache,
        get_cfg: Arc::new(move || c2.lock().unwrap().clone()),
        fetch: Arc::new(lan()),
        now_ms: Arc::new(|| 1_796_601_600_000_i64),
        base: s.base.clone(),
    };
    let cfg = c["cfgs"][0].clone();
    *cur.lock().unwrap() = cfg.clone();
    let first = svc.refresh().await;
    assert_eq!(first["ok"], json!(true), "{first}");
    let calls = s.seen().len();
    // gleiche Eingaben: aus der Ablage
    assert_eq!(svc.refresh().await, json!({ "ok": true, "cached": true }));
    assert_eq!(s.seen().len(), calls);
    // Standort um ein Grad verschoben: neu abrufen
    let mut moved = cfg;
    let lat = moved["forecast"]["location"]["latitude"].as_f64().unwrap();
    moved["forecast"]["location"]["latitude"] = json!(lat + 1.0);
    *cur.lock().unwrap() = moved;
    s.load(&c["script"]);
    let r = svc.refresh().await;
    assert_eq!(r["cached"], json!(false), "{r}");
    assert!(s.seen().len() > calls, "neuer Abruf nötig");
    let _ = std::fs::remove_dir_all(&d);
}
