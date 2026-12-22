//! PV-Strings gegen Node (`services/pv-strings/index.js` @84694cce): Aufnahme `data/pv-strings-node.json.gz`
//! (`fixtures/pv-strings-node.mjs`, nur erfundene Werte). Verglichen werden die reinen Funktionen und je Szenario
//! Schritt für Schritt Ergebnis, Abrufe (URL + Kopfzeilen), Ablage-Aufrufe, Protokoll und Pausen – als JSON-Text,
//! also auch die Schlüssel-Reihenfolge.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_config::js::{normalize_numbers, to_js_string, to_number};
use dvhub_core::http::json_text;
use dvhub_core::ports::{VrmSiteError, VrmSiteResolver};
use dvhub_history::history_import::{FetchFailure, FetchReply};
use dvhub_history::pv_strings::*;
use dvhub_types::jsdate::{date_parse, iso};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::sync::{Arc, Mutex};

fn load() -> Value {
    let gz = include_bytes!("data/pv-strings-node.json.gz");
    let mut s = String::new();
    flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut s).unwrap();
    serde_json::from_str(&s).unwrap()
}

fn text(v: &Value) -> String {
    let mut v = v.clone();
    normalize_numbers(&mut v);
    json_text(&v)
}

fn same(what: &str, node: &Value, rust: &Value) {
    let (a, b) = (text(node), text(rust));
    if a != b {
        let n = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
        let from = n.saturating_sub(150);
        panic!(
            "{what}: Abweichung ab Zeichen {n}\nNode: …{}\nRust: …{}",
            a.get(from..(n + 150).min(a.len())).unwrap_or(""),
            b.get(from..(n + 150).min(b.len())).unwrap_or("")
        );
    }
}

fn csv_rows(rows: &Value) -> Vec<(Option<i64>, f64)> {
    rows.as_array().unwrap().iter().map(|r| (r.get("ts").and_then(Value::as_str).and_then(date_parse), to_number(r.get("value")))).collect()
}

#[test]
fn reine_funktionen_wie_node() {
    let d = load();
    let mut n = 0;
    for v in d["pure"].as_array().unwrap() {
        let i = &v["in"];
        let s = |k: usize| i[k].as_str().unwrap();
        let got = match v["f"].as_str().unwrap() {
            "normalizeFroniusHost" => normalize_fronius_host(Some(i)).map_or(Value::Null, |h| json!(h)),
            "resolve" => {
                let src = resolve_pv_string_sources(i);
                let groups = resolve_pv_string_groups(i, &src);
                json!({ "sources": src.iter().map(|x| Value::Object(x.to_json())).collect::<Vec<_>>(),
                        "groups": groups.iter().map(|x| Value::Object(x.to_json())).collect::<Vec<_>>() })
            }
            "aggregateToSlots" => json!(
                aggregate_to_slots(i.as_array().unwrap())
                    .iter()
                    .map(|x| json!({ "slotStartS": x.slot_start_s, "avgW": x.avg_w, "n": x.n }))
                    .collect::<Vec<_>>()
            ),
            "isoWithOffset" => json!(iso_with_offset(i[0].as_f64().unwrap(), s(1))),
            "localMidnightS" => json!(local_midnight_s(s(0), s(1))),
            "localDate" => json!(local_date(i[0].as_f64().unwrap(), s(1))),
            "shiftDate" => json!(shift_date(s(0), i[1].as_i64().unwrap())),
            "buildPvnodeCsv" => json!(build_pvnode_csv(&csv_rows(&i[0]), s(1))),
            "buildMpptPvnodeCsv" => json!(build_mppt_pvnode_csv(i[0].as_array().unwrap(), s(1))),
            "isMpptModule" => json!(is_mppt_module(to_number(Some(i)))),
            "slotKwhToAvgW" => json!(slot_kwh_to_avg_w(to_number(Some(i)), 900.0)),
            f => panic!("unbekannt {f}"),
        };
        same(&format!("{} {}", v["f"], text(i)), &v["out"], &got);
        n += 1;
    }
    assert!(n > 250, "{n}");
}

// ── Attrappen wie im Node-Harness ────────────────────────────────────────────────────────────────────────────────────

type Rec = Arc<Mutex<Vec<Value>>>;

struct Rules {
    rules: Mutex<Vec<(String, Vec<Value>, usize)>>,
    rec: Rec,
}

#[async_trait]
impl PvFetch for Rules {
    async fn get(&self, url: &str, headers: &[(&str, String)], _t: u64, _lan: bool) -> Result<FetchReply, FetchFailure> {
        let h: Map<String, Value> = headers.iter().map(|(k, v)| ((*k).to_string(), json!(v))).collect();
        self.rec.lock().unwrap().push(json!(["fetch", url, h]));
        let mut rules = self.rules.lock().unwrap();
        let Some(rule) = rules.iter_mut().find(|r| url.contains(&r.0)) else {
            return Err(FetchFailure { message: format!("keine Regel: {url}"), ..Default::default() });
        };
        let reply = rule.1[rule.2.min(rule.1.len() - 1)].clone();
        rule.2 += 1;
        if let Some(t) = reply.get("throw") {
            return Err(FetchFailure { message: to_js_string(Some(t)), ..Default::default() });
        }
        let status = reply["status"].as_u64().unwrap() as u16;
        let text = match (reply.get("text"), reply.get("body")) {
            (Some(t), _) => t.as_str().unwrap().to_string(),
            (None, Some(b)) => b.to_string(),
            _ => String::new(),
        };
        Ok(FetchReply { status, text })
    }
}

struct Mem {
    on: bool,
    samples: Mutex<BTreeMap<(String, i64, i64), f64>>,
    slots: Vec<Value>,
    rec: Rec,
}

#[async_trait]
impl PvStore for Mem {
    fn available(&self) -> bool {
        self.on
    }
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String> {
        self.rec.lock().unwrap().push(json!(["writeSamples", rows]));
        let mut s = self.samples.lock().unwrap();
        for r in rows {
            let ms = date_parse(r["ts"].as_str().unwrap()).unwrap();
            s.insert((r["seriesKey"].as_str().unwrap().into(), ms, r["resolutionSeconds"].as_i64().unwrap()), to_number(r.get("value")));
        }
        Ok(())
    }
    async fn query_series(&self, keys: &[String], start: &str, end: &str, max_res: i64) -> Result<Vec<Value>, String> {
        self.rec.lock().unwrap().push(json!(["querySeries", { "seriesKeys": keys, "start": start, "end": end, "maxResolution": max_res }]));
        let (a, b) = (date_parse(start).unwrap(), date_parse(end).unwrap());
        let s = self.samples.lock().unwrap();
        let mut rows: Vec<(i64, String, f64, i64)> = s
            .iter()
            .filter(|((k, ms, res), _)| keys.contains(k) && *ms >= a && *ms < b && *res <= max_res)
            .map(|((k, ms, res), v)| (*ms, k.clone(), *v, *res))
            .collect();
        rows.sort_by(|x, y| x.0.cmp(&y.0).then_with(|| x.1.cmp(&y.1)));
        Ok(rows.into_iter().map(|(ms, k, v, res)| json!({ "key": k, "ts": iso(ms), "value": v, "unit": "W", "resolution": res })).collect())
    }
    async fn read_materialized_series(&self, keys: &[String], start: &str, end: &str, kinds: &[&str]) -> Result<Vec<Value>, String> {
        self.rec
            .lock()
            .unwrap()
            .push(json!(["readMaterializedSeries", { "seriesKeys": keys, "start": start, "end": end, "sourceKinds": kinds }]));
        let (a, b) = (date_parse(start).unwrap(), date_parse(end).unwrap());
        let mut rows: Vec<&Value> = self
            .slots
            .iter()
            .filter(|r| {
                let ms = date_parse(r["ts"].as_str().unwrap()).unwrap();
                keys.iter().any(|k| r["seriesKey"] == json!(k))
                    && ms >= a
                    && ms < b
                    && !r["kWh"].is_null()
                    && kinds.iter().any(|k| r["sourceKind"] == json!(k))
            })
            .collect();
        rows.sort_by(|x, y| {
            date_parse(x["ts"].as_str().unwrap())
                .cmp(&date_parse(y["ts"].as_str().unwrap()))
                .then_with(|| x["seriesKey"].as_str().cmp(&y["seriesKey"].as_str()))
        });
        let rows = rows
            .into_iter()
            .map(|r| {
                json!({ "seriesKey": r["seriesKey"], "ts": iso(date_parse(r["ts"].as_str().unwrap()).unwrap()),
                        "sourceKind": r["sourceKind"], "kWh": to_number(r.get("kWh")), "unit": "kWh" })
            })
            .collect();
        Ok(dedupe_materialized_series(rows, kinds))
    }
    async fn series_stats(
        &self,
        keys: &[String],
        resolution: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<Map<String, Value>, String> {
        let mut args = json!({ "seriesKeys": keys, "resolution": resolution });
        if let Some(s) = start {
            args["start"] = json!(s);
        }
        if let Some(e) = end {
            args["end"] = json!(e);
        }
        self.rec.lock().unwrap().push(json!(["seriesStats", args]));
        let (a, b) = (start.and_then(date_parse).unwrap_or(i64::MIN), end.and_then(date_parse).unwrap_or(i64::MAX));
        let mut out: Map<String, Value> =
            keys.iter().map(|k| (k.clone(), json!({ "count": 0, "firstTs": null, "lastTs": null }))).collect();
        let s = self.samples.lock().unwrap();
        let mut all: Vec<(&(String, i64, i64), &f64)> = s.iter().collect();
        all.sort_by_key(|((_, ms, _), _)| *ms);
        for ((k, ms, res), _) in all {
            let Some(o) = out.get_mut(k) else { continue };
            if *res != resolution || *ms < a || *ms >= b {
                continue;
            }
            o["count"] = json!(o["count"].as_i64().unwrap() + 1);
            if o["firstTs"].is_null() {
                o["firstTs"] = json!(iso(*ms));
            }
            o["lastTs"] = json!(iso(*ms));
        }
        Ok(out)
    }
}

struct Site;

#[async_trait]
impl VrmSiteResolver for Site {
    async fn resolve(&self, reference: &Value, _token: &str) -> Result<String, VrmSiteError> {
        let s = to_js_string(Some(reference));
        if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(s);
        }
        Err(VrmSiteError {
            message: format!("„{s}“ ist weder eine VRM-Site-ID (Zahl) noch eine VRM-Portal-ID"),
            code: "invalid".into(),
            status: 0,
        })
    }
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn run(sc: &Value) {
    let name = sc["name"].as_str().unwrap();
    let rec: Rec = Arc::new(Mutex::new(Vec::new()));
    let now = Arc::new(Mutex::new(date_parse(sc["now"].as_str().unwrap()).unwrap()));
    let cfg = Arc::new(Mutex::new(sc["cfg"].clone()));
    let mut samples = BTreeMap::new();
    for s in sc["data"]["samples"].as_array().map_or(&[][..], Vec::as_slice) {
        samples.insert(
            (s[0].as_str().unwrap().to_string(), date_parse(s[1].as_str().unwrap()).unwrap(), s[3].as_i64().unwrap()),
            to_number(s.get(2)),
        );
    }
    let store = Arc::new(Mem {
        on: sc.get("noStore") != Some(&json!(true)),
        samples: Mutex::new(samples),
        slots: sc["data"]["slots"].as_array().cloned().unwrap_or_default(),
        rec: rec.clone(),
    });
    let rules = sc["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["contains"].as_str().unwrap().to_string(), r["replies"].as_array().unwrap().clone(), 0))
        .collect();
    let (r1, r2, n1, c1) = (rec.clone(), rec.clone(), now.clone(), cfg.clone());
    let svc = PvStringsService::new(PvStringsDeps {
        cfg: Arc::new(move || c1.lock().unwrap().clone()),
        log: Arc::new(move |ev: &str, d: Value| r1.lock().unwrap().push(json!(["log", ev, d]))),
        fetch: Arc::new(Rules { rules: Mutex::new(rules), rec: rec.clone() }),
        store,
        site: Arc::new(|| Arc::new(Site) as Arc<dyn VrmSiteResolver>),
        sleep: Arc::new(move |ms| {
            r2.lock().unwrap().push(json!(["sleep", ms]));
            Box::pin(async {})
        }),
        now_ms: Arc::new(move || *n1.lock().unwrap()),
    });
    let tz = |cfg: &Value| tz_of(cfg);
    for (i, (st, want)) in sc["steps"].as_array().unwrap().iter().zip(sc["out"].as_array().unwrap()).enumerate() {
        let from = rec.lock().unwrap().len();
        let s = |k: &str| st[k].as_str().unwrap().to_string();
        let f = |k: &str| st[k].as_f64().unwrap();
        let res: Result<Value, String> = match st["op"].as_str().unwrap() {
            "setNow" => {
                *now.lock().unwrap() = date_parse(&s("now")).unwrap();
                Ok(Value::Null)
            }
            "setCfg" => {
                *cfg.lock().unwrap() = st["cfg"].clone();
                Ok(Value::Null)
            }
            "syncWindow" => {
                let skip: HashSet<String> =
                    st["skip"].as_array().map_or_else(HashSet::new, |a| a.iter().map(|x| x.as_str().unwrap().into()).collect());
                svc.sync_window(f("start"), f("end"), &skip).await
            }
            "syncRecent" => svc.sync_recent().await,
            "backfill" => Ok(svc.backfill(st.get("days")).await),
            "overview" => {
                let r = svc.overview(st["days"].as_i64().unwrap_or(14), st["wait"].as_bool().unwrap_or(true)).await;
                settle().await;
                r
            }
            "readSeries" | "exportCsv" => svc.read_series(&s("id"), &s("start"), &s("end")).await.map(|r| match r {
                None => Value::Null,
                Some((src, rows)) if st["op"] == "readSeries" => json!({ "source": Value::Object(src.to_json()), "rows": rows }),
                Some((_, rows)) => {
                    let rows: Vec<(Option<i64>, f64)> =
                        csv_rows(&json!(rows)).into_iter().map(|(ms, w)| (ms.map(|m| m - m.rem_euclid(1000)), w)).collect();
                    json!(build_pvnode_csv(&rows, &tz(&cfg.lock().unwrap())))
                }
            }),
            "mpptOverview" => {
                let active: Vec<f64> = st["active"].as_array().unwrap().iter().map(|v| to_number(Some(v))).collect();
                svc.mppt_overview(&active, st["days"].as_i64().unwrap_or(90)).await.map(|v| json!(v))
            }
            "readMpptSeries" => {
                let n = to_number(st.get("n"));
                svc.read_mppt_series(n, &s("start"), &s("end")).await.map(|r| match r {
                    None => Value::Null,
                    Some(rows) => {
                        let csv = build_mppt_pvnode_csv(&rows, &tz(&cfg.lock().unwrap()));
                        json!({ "n": n, "seriesKey": mppt_series_key(n), "rows": rows, "csv": csv })
                    }
                })
            }
            "discover" => svc.discover().await,
            "discoverFronius" => Ok(svc.discover_fronius(&s("host")).await),
            "getStatus" => Ok(svc.get_status()),
            op => panic!("op {op}"),
        };
        let got_rec = json!(rec.lock().unwrap()[from..].to_vec());
        let got = match res {
            Ok(v) => json!({ "result": v, "rec": got_rec }),
            Err(e) => json!({ "throw": e, "rec": got_rec }),
        };
        same(&format!("{name} Schritt {i} {}", st["op"]), want, &got);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn dienst_wie_node() {
    let d = load();
    let list = d["scenarios"].as_array().unwrap();
    for sc in list {
        run(sc).await;
    }
    assert_eq!(list.len(), 10);
}

/// An der DB-Kopie, nur lesend, gegen `fixtures/pv-strings-db-node.mjs` (gleiche Ausgabe: Name, Anzahl, Prüfsumme,
/// Zeit). Konfig aus `P12_PV_CFG`. Aufruf: `DVHUB_P12_PG='host=… port=… db=… user=…' cargo test --release -p
/// dvhub-history --test pv_strings_vektoren -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn pv_strings_wie_node_an_echter_db() {
    use dvhub_store::db_client::{DbConfig, PgDb};
    use sha2::Digest;
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let cfg: Value = serde_json::from_str(&std::env::var("P12_PV_CFG").unwrap()).unwrap();
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    let now = Arc::new(Mutex::new(date_parse("2026-12-01T10:00:00Z").unwrap()));
    let n2 = now.clone();
    let now_fn: Arc<dyn Fn() -> i64 + Send + Sync> = Arc::new(move || *n2.lock().unwrap());
    let rt = dvhub_store::service::StoreRuntime::new(Some(db.clone()));
    let store = Arc::new(dvhub_store::telemetry_store_pg::Store::new(
        db.clone(),
        Arc::new(dvhub_store::live_minutes::NoPackCodec),
        false,
        now_fn.clone(),
        14.0,
    ));
    store.refresh_live_tables(true).await;
    let _ = rt.store.set(store);
    let ports = dvhub_core::Ports::default();
    ports.telemetry_query.install(Arc::new(dvhub_store::price_store_pg::PgPriceStore(rt.clone())));
    let pv_store = Arc::new(PortPvStore { db: Some(db.clone() as Arc<dyn dvhub_history::pg::Sql>), ports });
    let c = cfg.clone();
    let svc = PvStringsService::new(PvStringsDeps {
        cfg: Arc::new(move || c.clone()),
        log: Arc::new(|_, _| {}),
        fetch: Arc::new(Rules { rules: Mutex::new(Vec::new()), rec: Arc::new(Mutex::new(Vec::new())) }),
        store: pv_store,
        site: Arc::new(|| Arc::new(Site) as Arc<dyn VrmSiteResolver>),
        sleep: Arc::new(|_| Box::pin(async {})),
        now_ms: now_fn,
    });
    let sha = |v: &Value| hex::encode(sha2::Sha256::digest(json_text(v).as_bytes()))[..16].to_string();
    let t = std::time::Instant::now();
    let v = svc.overview(14, true).await.unwrap();
    println!("uebersicht-kalt {} {} {}ms", v["sources"].as_array().unwrap().len(), sha(&v), t.elapsed().as_millis());
    *now.lock().unwrap() += 3_600_000;
    let t = std::time::Instant::now();
    let v = svc.overview(14, true).await.unwrap();
    println!("uebersicht-warm {} {} {}ms", v["sources"].as_array().unwrap().len(), sha(&v), t.elapsed().as_millis());
    let ps = &cfg["pvStrings"];
    let ids: Vec<String> = ps["sources"]
        .as_array()
        .unwrap()
        .iter()
        .chain(ps["groups"].as_array().unwrap())
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    let end_ms = *now.lock().unwrap();
    for id in ids {
        let t = std::time::Instant::now();
        let (_, rows) = svc.read_series(&id, &iso(end_ms - 730 * 86_400_000), &iso(end_ms)).await.unwrap().unwrap();
        let r: Vec<(Option<i64>, f64)> =
            csv_rows(&json!(rows)).into_iter().map(|(ms, w)| (ms.map(|m| m - m.rem_euclid(1000)), w)).collect();
        let csv = build_pvnode_csv(&r, "Europe/Berlin");
        println!("csv-{id} {} {} {}ms", rows.len(), sha(&json!(csv)), t.elapsed().as_millis());
    }
    let t = std::time::Instant::now();
    let v = json!(svc.mppt_overview(&[1.0, 2.0], 90).await.unwrap());
    println!("mppt {} {} {}ms", v.as_array().unwrap().len(), sha(&v), t.elapsed().as_millis());
    let t = std::time::Instant::now();
    let rows = svc.read_mppt_series(1.0, "2025-01-01T00:00:00.000Z", "2026-12-02T00:00:00.000Z").await.unwrap().unwrap();
    let csv = build_mppt_pvnode_csv(&rows, "Europe/Berlin");
    println!("mppt-csv {} {} {}ms", rows.len(), sha(&json!(csv)), t.elapsed().as_millis());
}
