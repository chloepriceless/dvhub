//! `history-import.js` gegen Node: 19 synthetische Szenarien (`fixtures/import-szenarien.json`, erzeugt von
//! `fixtures/import-szenarien.py`), Node-Aufnahme `fixtures/import-node.json` (`import-node.mjs`). Verglichen werden
//! Ergebnis bzw. Fehler, geschriebene Proben, Import-Aufträge, Abrufe (Adresse, Kopfzeilen, Prüfweg), Pausen und
//! Abdeckungs-Abfragen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_history::history_import::{
    FetchFailure, FetchReply, HistoryImportManager, ImportDeps, ImportFetch, ImportStore, RunOpts, date_ms,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Rec {
    fetches: Vec<Value>,
    writes: Vec<Value>,
    jobs: Vec<Value>,
    waits: Vec<Value>,
    ranges: Vec<Value>,
}

struct Fetch {
    queue: Mutex<Vec<(Value, bool)>>,
    rec: Arc<Mutex<Rec>>,
}

#[async_trait]
impl ImportFetch for Fetch {
    async fn get(&self, url: &str, headers: &[(&str, String)], _t: Option<u64>, checked: bool) -> Result<FetchReply, FetchFailure> {
        let h: serde_json::Map<String, Value> = headers.iter().map(|(k, v)| ((*k).to_string(), json!(v))).collect();
        self.rec.lock().unwrap().fetches.push(json!({ "url": url, "checked": checked, "headers": h }));
        let mut q = self.queue.lock().unwrap();
        let Some(hit) = q.iter_mut().find(|(f, used)| !*used && url.contains(f["match"].as_str().unwrap())) else {
            return Err(FetchFailure { code: Some("ECONNREFUSED".into()), timeout: false, message: "fetch failed".into() });
        };
        hit.1 = true;
        let f = &hit.0;
        if let Some(fail) = f.get("fail") {
            return Err(FetchFailure {
                code: fail["code"].as_str().map(str::to_owned),
                timeout: false,
                message: fail["message"].as_str().unwrap_or("").into(),
            });
        }
        let text = match &f["body"] {
            Value::String(s) => s.clone(),
            v => dvhub_config::js::stringify(Some(v)),
        };
        Ok(FetchReply { status: f["status"].as_u64().unwrap() as u16, text })
    }
}

struct Store {
    s: Value,
    rec: Arc<Mutex<Rec>>,
    id: Mutex<i64>,
}

#[async_trait]
impl ImportStore for Store {
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String> {
        self.rec.lock().unwrap().writes.push(Value::Array(rows));
        Ok(())
    }
    async fn write_import_job(&self, job: Value) -> Result<i64, String> {
        self.rec.lock().unwrap().jobs.push(job);
        let mut id = self.id.lock().unwrap();
        *id += 1;
        Ok(*id)
    }
    async fn list_import_job_ranges(
        &self,
        job_types: &[&str],
        statuses: &[&str],
        source_account: Option<String>,
        from: Option<String>,
        to: Option<String>,
    ) -> Result<Vec<Value>, String> {
        self.rec.lock().unwrap().ranges.push(json!({
            "jobTypes": job_types, "statuses": statuses, "sourceAccount": source_account, "requestedFrom": from, "requestedTo": to,
        }));
        Ok(self.s.get("ranges").and_then(Value::as_array).cloned().unwrap_or_default())
    }
    async fn telemetry_bounds(&self) -> Result<Value, String> {
        Ok(self.s["bounds"].clone())
    }
    async fn list_missing_price_buckets(&self, _s: &str, _e: &str) -> Result<Vec<String>, String> {
        Ok(self.s["missing"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect())
    }
}

/// Gleich bis auf die Darstellung der Zahlen (1 == 1.0).
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|((k1, v1), (k2, v2))| k1 == k2 && same(v1, v2))
        }
        _ => a == b,
    }
}

fn first_diff(a: &Value, b: &Value, path: &str) -> String {
    match (a, b) {
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                if !same(p, q) {
                    return first_diff(p, q, &format!("{path}[{i}]"));
                }
            }
            String::new()
        }
        (Value::Object(x), Value::Object(y)) if x.keys().eq(y.keys()) => {
            for (k, v) in x {
                if !same(v, &y[k]) {
                    return first_diff(v, &y[k], &format!("{path}.{k}"));
                }
            }
            String::new()
        }
        _ => format!("{path}: rust {} / node {}", dvhub_config::js::stringify(Some(a)), dvhub_config::js::stringify(Some(b))),
    }
}

/// Bewusste Abweichung S13-Historie (docs/abweichungen/S13-historie.md): Node speichert den `null`-Preis der Antwort
/// (Energy-Charts-Zeile 2026-10-24T23:00Z) als echten Nullpreis; Rust lässt die Stunde offen. Die Node-Aufnahme wird
/// um genau diese Zeile bereinigt.
fn kein_preis_ist_kein_nullpreis(n: &mut Value) {
    n["result"]["priceBackfill"]["matchedBuckets"] = json!(3);
    if let Some(w) = n["writes"][1].as_array_mut() {
        w.retain(|r| r["ts"] != json!("2026-10-24T23:00:00.000Z"));
    }
    n["result"]["priceBackfill"]["importedRows"] = json!(4);
    n["jobs"][1]["importedRows"] = json!(4);
    n["result"]["priceBackfill"]["skippedBuckets"] = json!(1);
    n["jobs"][1]["meta"]["matchedBuckets"] = json!(3);
    n["jobs"][1]["meta"]["skippedBuckets"] = json!(1);
}

#[tokio::test]
async fn import_wie_node() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let scen: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(dir.join("import-szenarien.json")).unwrap()).unwrap();
    let node: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(dir.join("import-node.json")).unwrap()).unwrap();
    assert_eq!(scen.len(), node.len());
    let mut bad = Vec::new();
    for (s, n) in scen.iter().zip(&node) {
        let mut n = n.clone();
        if s["name"] == "import_tage_dst_mit_preisen" {
            kein_preis_ist_kein_nullpreis(&mut n);
        }
        let n = &n;
        let rec = Arc::new(Mutex::new(Rec::default()));
        let now = date_ms(&s["now"]).unwrap() as i64;
        let queue = s["fetch"].as_array().unwrap().iter().map(|f| (f.clone(), false)).collect();
        let (tel, epex) = (s["telemetry"].clone(), s["epex"].clone());
        let r2 = rec.clone();
        let m = HistoryImportManager::new(ImportDeps {
            store: Arc::new(Store { s: s.clone(), rec: rec.clone(), id: Mutex::new(100) }),
            fetch: Arc::new(Fetch { queue: Mutex::new(queue), rec: rec.clone() }),
            site: Arc::new(|| Arc::new(dvhub_core::ports::NoVrmSiteResolver)),
            telemetry_cfg: Arc::new(move || tel.clone()),
            epex_cfg: Arc::new(move || epex.clone()),
            now_ms: Arc::new(move || now),
            wait: Arc::new(move |ms| {
                r2.lock().unwrap().waits.push(json!(ms));
                Box::pin(async {})
            }),
            log: Arc::new(|_, _, _| {}),
            schedule: Arc::new(|_, _| {}),
        });
        let c = &s["call"];
        let opt = |k: &str| c.get(k).and_then(Value::as_f64);
        let r = match c["fn"].as_str().unwrap() {
            "importFromConfiguredSource" => {
                let iv = c.get("interval").cloned().unwrap_or(json!("15mins"));
                m.import_from_configured_source(&c["start"], &c["end"], &iv).await
            }
            "importSamples" => {
                let g = |k: &str| c.get(k).cloned().unwrap_or(Value::Null);
                m.import_samples(
                    c["provider"].as_str().unwrap(),
                    c["rows"].as_array().unwrap(),
                    g("requestedFrom"),
                    g("requestedTo"),
                    g("sourceAccount"),
                )
                .await
            }
            "backfill" => {
                let mut o = RunOpts { now: Some(now as f64), chunk_days: opt("chunkDays"), ..RunOpts::default() };
                if let Some(x) = opt("maxLookbackDays") {
                    o.max_lookback_days = x;
                }
                m.backfill_history_from_configured_source(c["mode"] == json!("full"), o).await
            }
            _ => m.backfill_missing_price_history(c["bzn"].as_str().unwrap(), &c["start"], &c["end"]).await,
        };
        let rec = rec.lock().unwrap();
        let mut got = json!({
            "fetches": rec.fetches, "writes": rec.writes, "jobs": rec.jobs, "waits": rec.waits, "ranges": rec.ranges,
            "status": m.get_status(),
        });
        match r {
            Ok(v) => got["result"] = v,
            Err(e) => got["error"] = json!({ "message": e.message, "code": e.code, "status": e.status }),
        }
        for k in ["result", "error", "fetches", "writes", "jobs", "waits", "ranges", "status"] {
            let (a, b) = (got.get(k).cloned().unwrap_or(Value::Null), n.get(k).cloned().unwrap_or(Value::Null));
            if !same(&a, &b) {
                bad.push(format!("{} {k}: {}", s["name"].as_str().unwrap(), first_diff(&a, &b, "")));
            }
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}

/// S13-Historie P1: die automatische Preisnachladung nach dem Import nimmt `epex.bzn` statt fest `DE-LU`.
#[tokio::test]
async fn preisnachladung_nach_import_nutzt_konfigurierte_zone() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let scen: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(dir.join("import-szenarien.json")).unwrap()).unwrap();
    let s = scen.iter().find(|s| s["name"] == "import_tage_dst_mit_preisen").unwrap().clone();
    let rec = Arc::new(Mutex::new(Rec::default()));
    let now = date_ms(&s["now"]).unwrap() as i64;
    let queue = s["fetch"].as_array().unwrap().iter().map(|f| (f.clone(), false)).collect();
    let (tel, mut epex) = (s["telemetry"].clone(), s["epex"].clone());
    epex["bzn"] = json!("AT");
    let r2 = rec.clone();
    let m = HistoryImportManager::new(ImportDeps {
        store: Arc::new(Store { s: s.clone(), rec: rec.clone(), id: Mutex::new(100) }),
        fetch: Arc::new(Fetch { queue: Mutex::new(queue), rec: rec.clone() }),
        site: Arc::new(|| Arc::new(dvhub_core::ports::NoVrmSiteResolver)),
        telemetry_cfg: Arc::new(move || tel.clone()),
        epex_cfg: Arc::new(move || epex.clone()),
        now_ms: Arc::new(move || now),
        wait: Arc::new(move |ms| {
            r2.lock().unwrap().waits.push(json!(ms));
            Box::pin(async {})
        }),
        log: Arc::new(|_, _, _| {}),
        schedule: Arc::new(|_, _| {}),
    });
    let c = &s["call"];
    let _ = m.import_from_configured_source(&c["start"], &c["end"], &c["interval"]).await;
    let urls: Vec<String> = rec.lock().unwrap().fetches.iter().map(|f| f["url"].as_str().unwrap().to_string()).collect();
    let preis: Vec<&String> = urls.iter().filter(|u| u.contains("preise.example.invalid") || u.contains("energy-charts")).collect();
    assert!(!preis.is_empty(), "{urls:?}");
    assert!(preis.iter().all(|u| u.contains("AT") && !u.contains("DE-LU")), "{preis:?}");
}

/// O3-6 (Review 21.12.2026, A-P14-27): Das Nachladen speichert keine Preise außerhalb der Grenzen des Day-Ahead-Markts,
/// weder von dvhub.online noch von Energy-Charts, und meldet sie.
#[tokio::test]
async fn unmoegliche_preise_werden_nicht_gespeichert() {
    let ts = ["2026-12-20T23:00:00.000Z", "2026-12-20T23:15:00.000Z", "2026-12-20T23:30:00.000Z", "2026-12-20T23:45:00.000Z"];
    let prices = json!([50.0, 99_999.0, -600.01, -600.0]);
    let sec: Vec<f64> = ts.iter().map(|t| date_ms(&json!(t)).unwrap() / 1000.0).collect();
    let rows: Vec<Value> = ts.iter().zip(prices.as_array().unwrap()).map(|(t, p)| json!({"ts": t, "price": p})).collect();
    for (source, hit) in [
        ("dvhub", json!({"match": "dvhub.online", "status": 200, "body": {"data": rows}})),
        ("energy_charts", json!({"match": "energy-charts", "status": 200, "body": {"unix_seconds": sec, "price": prices}})),
    ] {
        let rec = Arc::new(Mutex::new(Rec::default()));
        let logs = Arc::new(Mutex::new(Vec::new()));
        let l2 = logs.clone();
        let s = json!({"missing": ts, "bounds": {}});
        let m = HistoryImportManager::new(ImportDeps {
            store: Arc::new(Store { s, rec: rec.clone(), id: Mutex::new(0) }),
            fetch: Arc::new(Fetch { queue: Mutex::new(vec![(hit, false)]), rec: rec.clone() }),
            site: Arc::new(|| Arc::new(dvhub_core::ports::NoVrmSiteResolver)),
            telemetry_cfg: Arc::new(|| json!({})),
            epex_cfg: Arc::new(|| json!({"priceApiUrl": "https://dvhub.online"})),
            now_ms: Arc::new(|| 1_797_900_000_000),
            wait: Arc::new(|_| Box::pin(async {})),
            log: Arc::new(move |event, d, _| l2.lock().unwrap().push((event.to_string(), d))),
            schedule: Arc::new(|_, _| {}),
        });
        let r = m.backfill_missing_price_history("DE-LU", &json!(ts[0]), &json!("2026-12-21T00:00:00.000Z")).await.unwrap();
        assert_eq!(r["skippedBuckets"], json!(2), "{source}: {r}");
        let written: std::collections::BTreeSet<String> =
            rec.lock().unwrap().writes[0].as_array().unwrap().iter().map(|w| w["ts"].as_str().unwrap().to_string()).collect();
        assert_eq!(written, [ts[0], ts[3]].map(String::from).into(), "{source}");
        let logs = logs.lock().unwrap();
        assert_eq!(logs.len(), 1, "{source}");
        assert_eq!((logs[0].0.as_str(), &logs[0].1["slots"]), ("price_backfill_impossible", &json!(2)));
    }
}
