//! Diagramm-Karten der Historie (`/api/history/viz/*`) gegen Node an einer Wegwerf-Datenbank mit erfundener, fester
//! Füllung (`fixtures/viz-db-fuellung.sql`; 17 Monate Preise, negative Preise, Lücken, NULL, beide Zeitumstellungen,
//! Schaltjahr). Die Node-Antworten (`data/viz-db-node.json.gz`) hat `fixtures/viz-db-node.mjs` (Node 84694cce) an
//! derselben Datenbank aufgenommen und eingefroren; der Test vergleicht jede Antwort feldweise (Zahlen mit 1e-9,
//! Reihenfolge, null/fehlend, Fehlertext). Gewollt dokumentierte Abweichungen: `docs/abweichungen/S13-historie.md`
//! (H9, H10, H11, H12) und `V-KARTEN.md`; sie stehen in [`erlaubt`].
//!
//! Aufnahmehilfen (nur von Hand): `VK_NUR_DB=1` legt nur die gefüllte Datenbank `vk_viz` an und endet (dann Node
//! darauf loslassen); `VK_AUSGABE=<datei>` schreibt die Rust-Antworten statt zu vergleichen; `VK_ANFRAGEN=<datei>`
//! ersetzt die eingecheckte Anfrageliste.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::pg::Sql;
use dvhub_history::routes::{HistoryPackage, routes_of};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};
use sha2::Digest;
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;

struct AllPro;
impl dvhub_core::ports::LicenseView for AllPro {
    fn status(&self) -> dvhub_core::ports::LicenseStatus {
        dvhub_core::ports::LicenseStatus { pro: true, ..Default::default() }
    }
}

async fn wegwerf_db(name: &str) -> Arc<PgDb> {
    let spec =
        std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt – scripts/in-builder.sh startet die Wegwerf-Datenbank selbst");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    o.insert("name".into(), json!(name));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 4).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    let r = dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    assert_eq!(r["failed"], json!([]), "Migrationen: {r}");
    db.batch(include_str!("fixtures/viz-db-fuellung.sql")).await.unwrap();
    db
}

fn gunzip(b: &[u8]) -> String {
    let mut s = String::new();
    flate2::read::GzDecoder::new(b).read_to_string(&mut s).unwrap();
    s
}

/// Kleinstabweichung der Zahlen wie in der Auftragsvorgabe.
const TOL: f64 = 1e-9;

fn kurz(v: &Value) -> String {
    v.to_string().chars().take(160).collect()
}

fn diff(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if (x - y).abs() > TOL * x.abs().max(y.abs()).max(1.0) {
                out.push(format!("{path}: Node {x} Rust {y}"));
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: Länge Node {} Rust {}", x.len(), y.len()));
            }
            for (i, (p, q)) in x.iter().zip(y).enumerate() {
                diff(&format!("{path}[{i}]"), p, q, out);
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            let kx: Vec<_> = x.keys().collect();
            let ky: Vec<_> = y.keys().collect();
            if kx != ky {
                out.push(format!("{path}: Schlüssel Node {kx:?} Rust {ky:?}"));
            }
            for (k, p) in x {
                match y.get(k) {
                    Some(q) => diff(&format!("{path}.{k}"), p, q, out),
                    None => out.push(format!("{path}.{k}: fehlt in Rust")),
                }
            }
        }
        _ if a == b => {}
        _ => out.push(format!("{path}: Node {} Rust {}", kurz(a), kurz(b))),
    }
}

/// Lange Listen (> 1000 Einträge) als Länge + SHA-256 des JSON-Textes – dieselbe Kurzform wie `viz-db-node.mjs`.
fn kompakt(v: &Value) -> Value {
    match v {
        Value::Array(a) if a.len() > 1000 => {
            json!({ "$laenge": a.len(), "$sha": hex::encode(sha2::Sha256::digest(dvhub_core::http::json_text(v).as_bytes())) })
        }
        Value::Array(a) => Value::Array(a.iter().map(kompakt).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), kompakt(x))).collect()),
        _ => v.clone(),
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

/// `Math.round(n * 1000) / 1000`.
fn r3(x: f64) -> f64 {
    dvhub_types::js::math_round(x * 1000.0) / 1000.0
}

fn gleich(a: f64, b: f64) -> bool {
    (a - b).abs() <= TOL * a.abs().max(b.abs()).max(1.0)
}

const PREIS_WHERE: &str = "FROM timeseries_samples WHERE series_key = 'price_ct_kwh' AND value_num IS NOT NULL \
                           AND ts_utc >= $1::timestamptz AND ts_utc < $2::timestamptz";

async fn zeilen(db: &Arc<PgDb>, sql: &str, von: &str, bis: &str) -> Vec<Map<String, Value>> {
    let p = dvhub_history::pg::PortDb(db.clone() as dvhub_core::Db);
    p.query(sql, &[json!(von), json!(bis)]).await.unwrap().rows
}

/// Prüft die Felder, in denen Rust gewollt von Node abweicht (S13-H10, H11, H12), gegen eine eigene SQL-Rechnung:
/// zuerst muss die Rechnung mit Node-Regeln Node treffen, dann mit den Rust-Regeln Rust. Gibt die Befunde zurück.
async fn orakel(db: &Arc<PgDb>, n: &Value, r: &Value) -> Vec<String> {
    let (card, view, date) = (n["card"].as_str().unwrap(), n["view"].as_str().unwrap_or(""), n["date"].as_str().unwrap_or(""));
    let mut bad = Vec::new();
    if n["status"] != json!(200) || r["status"] != json!(200) || !["duration", "pheat", "neg-price"].contains(&card) {
        return bad;
    }
    let (start, end) = dvhub_history::aggregator::resolve_range(view, date);
    let (nb, rb) = (&n["body"], &r["body"]);
    match card {
        "duration" => {
            let (lo, hi) = (num(&nb["thresholds"]["chargeBelowCt"]), num(&nb["thresholds"]["sellAboveCt"]));
            let sql = format!(
                "SELECT count(*) FILTER (WHERE value_num < {lo})::float8 AS nb, count(*) FILTER (WHERE value_num > {hi})::float8 AS na, \
                 COALESCE(sum(resolution_seconds) FILTER (WHERE value_num < {lo}), 0)::float8 / 3600 AS hb, \
                 COALESCE(sum(resolution_seconds) FILTER (WHERE value_num > {hi}), 0)::float8 / 3600 AS ha {PREIS_WHERE}"
            );
            let z = &zeilen(db, &sql, &start, &end).await[0];
            for (feld, zaehl, stunden) in [("hoursBelowChargeThreshold", "nb", "hb"), ("hoursAboveSellThreshold", "na", "ha")] {
                if !gleich(num(&nb["stats"][feld]), num(&z[zaehl])) {
                    bad.push(format!("Node {feld} {} statt Zeilenzahl {}", nb["stats"][feld], z[zaehl]));
                }
                if !gleich(num(&rb["stats"][feld]), r3(num(&z[stunden]))) {
                    bad.push(format!("Rust {feld} {} statt Dauer {}", rb["stats"][feld], r3(num(&z[stunden]))));
                }
            }
        }
        "pheat" => {
            let sql = format!(
                "SELECT EXTRACT(DOW FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int AS dow, \
                 EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int AS hr, AVG(value_num)::float8 AS avg_ct {PREIS_WHERE} GROUP BY 1, 2"
            );
            let mut avg = HashMap::new();
            for z in zeilen(db, &sql, &start, &end).await {
                avg.insert((((z["dow"].as_i64().unwrap() + 6) % 7) as usize, z["hr"].as_i64().unwrap() as usize), num(&z["avg_ct"]));
            }
            // Node: max(0, Mittel), Wertebereich ab 0; Rust: Mittel unverändert, Wertebereich ab dem kleinsten Wert.
            for (name, body, klemmen) in [("Node", nb, true), ("Rust", rb, false)] {
                let (mut lo, mut hi) = (0.0f64, 0.0f64);
                for (i, c) in body["matrix"].as_array().unwrap().iter().enumerate() {
                    if !klemmen && c["hasData"] != json!(avg.contains_key(&(i / 24, i % 24))) {
                        bad.push(format!("Rust pheat Zelle {i}: falsche Datenverfügbarkeit"));
                    }
                    let w = avg.get(&(i / 24, i % 24)).copied().unwrap_or(0.0);
                    let w = if klemmen { w.max(0.0) } else { w };
                    lo = lo.min(w);
                    hi = hi.max(w);
                    if !gleich(num(&c["v"]), r3(w)) {
                        bad.push(format!("{name} pheat Zelle {i}: {} statt {}", c["v"], r3(w)));
                    }
                }
                if !gleich(num(&body["domain"]["min"]), r3(lo)) || !gleich(num(&body["domain"]["max"]), r3(hi)) {
                    bad.push(format!("{name} pheat domain {} statt min {} max {}", body["domain"], r3(lo), r3(hi)));
                }
            }
        }
        _ => {
            let month = view == "month";
            let sql = if month {
                format!(
                    "SELECT EXTRACT(DAY FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int AS a, \
                     EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int AS b, AVG(value_num)::float8 AS agg {PREIS_WHERE} GROUP BY 1, 2"
                )
            } else {
                format!(
                    "SELECT (EXTRACT(YEAR FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int * 12 + EXTRACT(MONTH FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int - 1) AS a, \
                     EXTRACT(DAY FROM ts_utc AT TIME ZONE 'Europe/Berlin')::int AS b, MIN(value_num)::float8 AS agg {PREIS_WHERE} GROUP BY 1, 2"
                )
            };
            // Berliner Mitternacht des Berliner Kalendertags – von Postgres gerechnet.
            let p = dvhub_history::pg::PortDb(db.clone() as dvhub_core::Db);
            let berlin = |iso: String| {
                let p = &p;
                async move {
                    let sql = "SELECT to_char((date_trunc('day', $1::timestamptz AT TIME ZONE 'Europe/Berlin') AT TIME ZONE 'Europe/Berlin') \
                               AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\".000Z\"') AS t";
                    p.query(sql, &[json!(iso)]).await.unwrap().rows[0]["t"].as_str().unwrap().to_string()
                }
            };
            let (sy, sm0) = (start[..4].parse::<i64>().unwrap(), start[5..7].parse::<i64>().unwrap() - 1);
            let rust_range = (berlin(start.clone()).await, berlin(end.clone()).await);
            for (name, body, (von, bis)) in [("Node", nb, (start.clone(), end.clone())), ("Rust", rb, rust_range)] {
                let mut cells: HashMap<(i64, i64), f64> = HashMap::new();
                for z in zeilen(db, &sql, &von, &bis).await {
                    let (a, b) = (z["a"].as_i64().unwrap(), z["b"].as_i64().unwrap());
                    let key = if month { (a, b) } else { (a - (sy * 12 + sm0), b) };
                    if month || (0..12).contains(&key.0) {
                        cells.insert(key, r3(num(&z["agg"])));
                    }
                }
                let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                let m = body["matrix"].as_array().unwrap();
                let (outer, inner) = if month { (31, 24) } else { (12, 31) };
                assert_eq!(m.len(), outer * inner);
                for (i, mc) in m.iter().enumerate() {
                    // Monat: Zelle (Tag, Stunde), Stunde ab 0, Tag ab 1; Jahr: (Monat 0-11, Tag ab 1).
                    let key = if month { ((i / 24) as i64 + 1, (i % 24) as i64) } else { ((i / 31) as i64, (i % 31) as i64 + 1) };
                    let w = cells.get(&key).copied();
                    if let Some(w) = w {
                        lo = lo.min(w);
                        hi = hi.max(w);
                    }
                    let ok = match w {
                        Some(w) => gleich(num(&mc["v"]), w),
                        None => mc["v"].is_null(),
                    };
                    if !ok {
                        bad.push(format!("{name} neg-price {view} Zelle {i}: {} statt {w:?}", mc["v"]));
                    }
                }
                let (lo, hi) = (if lo.is_finite() { lo } else { 0.0 }, if hi.is_finite() { hi } else { 0.0 });
                if !gleich(num(&body["domain"]["min"]), lo) || !gleich(num(&body["domain"]["max"]), hi) {
                    bad.push(format!("{name} neg-price domain {} statt min {lo} max {hi}", body["domain"]));
                }
            }
        }
    }
    bad
}

/// Die Felder, die [`orakel`] stattdessen prüft, und die Monats-Stapelkarte (S13-H9: Node hat fest 30 Felder, Rust die
/// Tage des Monats): beide Antworten werden hier auf das Gemeinsame gekürzt.
fn angleichen(card: &str, view: &str, date: &str, n: &mut Value, r: &mut Value) -> Vec<String> {
    let mut bad = Vec::new();
    let (nbody, rbody) = (n.as_object_mut(), r.as_object_mut());
    let (Some(nb), Some(rb)) = (nbody, rbody) else { return bad };
    match card {
        "duration" => {
            for b in [&mut *nb, &mut *rb] {
                if let Some(s) = b.get_mut("stats").and_then(Value::as_object_mut) {
                    s.remove("hoursBelowChargeThreshold");
                    s.remove("hoursAboveSellThreshold");
                }
            }
        }
        "pheat" | "neg-price" => {
            for b in [&mut *nb, &mut *rb] {
                if let Some(m) = b.get_mut("matrix").and_then(Value::as_array_mut) {
                    for c in m {
                        if let Some(c) = c.as_object_mut() {
                            c.remove("v");
                            if card == "pheat" {
                                // Rust meldet fehlende Zellen explizit. Oben gegen die Datenbank geprüft.
                                c.remove("hasData");
                            }
                        }
                    }
                }
                if let Some(d) = b.get_mut("domain").and_then(Value::as_object_mut) {
                    d.remove("min");
                    if card == "neg-price" {
                        d.remove("max");
                    }
                }
            }
        }
        "stack" if view == "month" => {
            let (s0, e0) = dvhub_history::aggregator::resolve_range(view, date);
            let ms = |x: &str| dvhub_history::jsv::parse_ms(x).unwrap();
            let l = ((ms(&e0) - ms(&s0)) / 86_400_000) as usize;
            if l != 30 {
                if rb.get("buckets").and_then(Value::as_u64) != Some(l as u64) {
                    bad.push(format!("stack Monat {date}: buckets {:?} statt {l}", rb.get("buckets")));
                }
                nb.remove("buckets");
                rb.remove("buckets");
                for (k, nv) in nb.iter_mut() {
                    if let (Some(na), Some(ra)) = (nv.as_array_mut(), rb.get_mut(k).and_then(Value::as_array_mut)) {
                        if ra.len() != l {
                            bad.push(format!("stack Monat {date}: {k} hat {} Einträge statt {l}", ra.len()));
                        }
                        if na.len() != 30 {
                            bad.push(format!("stack Monat {date}: Node {k} hat {} Einträge statt 30", na.len()));
                        }
                        // 31 Tage: Node klemmt den 31. in das 30. Feld; bei weniger als 30 Tagen füllt es mit 0 auf.
                        let m = l.min(29);
                        na.truncate(m);
                        ra.truncate(m);
                    }
                }
            }
        }
        _ => {}
    }
    bad
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viz_karten_wie_node_an_wegwerf_db() {
    let db = wegwerf_db("vk_viz").await;
    if std::env::var("VK_NUR_DB").is_ok() {
        return;
    }
    let anfragen: Vec<Value> = match std::env::var("VK_ANFRAGEN") {
        Ok(p) => serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap(),
        Err(_) => serde_json::from_str(&gunzip(include_bytes!("data/viz-db-node.json.gz"))).unwrap(),
    };
    let cfg: Value = serde_json::from_str(include_str!("fixtures/historie-config.json")).unwrap();
    let dir = std::env::temp_dir().join(format!("dvhub-vk-viz-{}", std::process::id()));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "optimizer": cfg["optimizer"], "multiGx": cfg["multiGx"], "telemetry": { "enabled": true } });
    let mut ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    ctx.license = Arc::new(AllPro);
    let pkg = HistoryPackage::new(&ctx);
    let mut out = Vec::new();
    for q in &anfragen {
        let pkg = pkg.with_fresh_viz();
        let def = routes_of(&pkg).into_iter().find(|d| d.meta.path.as_str() == "/api/history/viz/").unwrap().handler;
        let mut parts: Vec<String> = Vec::new();
        for f in ["view", "date", "granularity"] {
            if let Some(v) = q.get(f).and_then(Value::as_str) {
                parts.push(format!("{f}={v}"));
            }
        }
        let uri = format!("/api/history/viz/{}?{}", q["card"].as_str().unwrap(), parts.join("&"));
        let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
        let r = def.call(req, ctx.clone()).await;
        let status = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let mut body: Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(o) = body.as_object_mut() {
            o.shift_remove("generatedAt");
        }
        let mut line = q.clone();
        line["status"] = json!(status);
        line["body"] = kompakt(&body);
        out.push(line);
    }
    if let Ok(p) = std::env::var("VK_AUSGABE") {
        std::fs::write(p, serde_json::to_vec(&out).unwrap()).unwrap();
        return;
    }
    assert_eq!(anfragen.len(), out.len());
    let mut bad: Vec<String> = Vec::new();
    for (n, r) in anfragen.iter().zip(&out) {
        let id = format!("{} {} {} {}", n["card"], n["view"], n["date"], n["granularity"]);
        if n["status"] != r["status"] {
            bad.push(format!("{id}: Status Node {} Rust {}", n["status"], r["status"]));
        }
        bad.extend(orakel(&db, n, r).await.into_iter().map(|x| format!("{id}: Orakel {x}")));
        let (mut nb, mut rb) = (n["body"].clone(), r["body"].clone());
        let ok200 = n["status"] == json!(200);
        let mut d = if ok200 {
            angleichen(n["card"].as_str().unwrap(), n["view"].as_str().unwrap_or(""), n["date"].as_str().unwrap_or(""), &mut nb, &mut rb)
        } else {
            Vec::new()
        };
        diff("", &nb, &rb, &mut d);
        bad.extend(d.into_iter().map(|x| format!("{id}: {x}")));
    }
    assert!(
        bad.is_empty(),
        "{} Abweichungen bei {} Antworten:\n{}",
        bad.len(),
        anfragen.len(),
        bad.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// Karten mit fester Einspeisevergütung (Issue #49): Export zum festen Satz ab dem Datum in der Zone der Anlage, §51 und
/// fehlender Preis wie in der Historie, Bezug weiter zum Börsenpreis; ein anderer Satz rechnet sofort neu.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn karten_mit_fester_verguetung() {
    let db = wegwerf_db("vk_viz_fest").await;
    // 10.05.2030 (Sommerzeit): Export 2 kWh zu 5 ct, 1 kWh zu −3 ct, 1 kWh ohne Preis, Bezug 1 kWh zu 10 ct; am Tag davor
    // 22:15 UTC (in Berlin schon der 10.) 1 kWh und 10:00 UTC 2 kWh, beide zu 5 ct.
    db.batch(
        "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json) VALUES
           ('2030-05-09T10:00:00Z', 'grid_export_w', 'local_live', 'ok', 2, 'kWh', NULL),
           ('2030-05-09T22:15:00Z', 'grid_export_w', 'local_live', 'ok', 1, 'kWh', NULL),
           ('2030-05-10T10:00:00Z', 'grid_export_w', 'local_live', 'ok', 2, 'kWh', NULL),
           ('2030-05-10T10:15:00Z', 'grid_export_w', 'local_live', 'ok', 1, 'kWh', NULL),
           ('2030-05-10T10:30:00Z', 'grid_export_w', 'local_live', 'ok', 1, 'kWh', NULL),
           ('2030-05-10T11:00:00Z', 'grid_import_w', 'local_live', 'ok', 1, 'kWh', NULL);
         INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, unit) VALUES
           ('price_ct_kwh', 'history', 'epex', 'ok', '2030-05-09T10:00:00Z', 900, 5, 'ct/kWh'),
           ('price_ct_kwh', 'history', 'epex', 'ok', '2030-05-09T22:15:00Z', 900, 5, 'ct/kWh'),
           ('price_ct_kwh', 'history', 'epex', 'ok', '2030-05-10T10:00:00Z', 900, 5, 'ct/kWh'),
           ('price_ct_kwh', 'history', 'epex', 'ok', '2030-05-10T10:15:00Z', 900, -3, 'ct/kWh'),
           ('price_ct_kwh', 'history', 'epex', 'ok', '2030-05-10T11:00:00Z', 900, 10, 'ct/kWh');
         SET session_replication_role = replica;
         INSERT INTO opt.plan_slots (plan_id, site_id, slot_start, slot_end, resolution_seconds, grid_import_wh, grid_export_wh, expected_profit_eur)
           VALUES (gen_random_uuid(), gen_random_uuid(), '2030-05-10T10:00:00Z', '2030-05-10T10:15:00Z', 900, 0, 2000, 0.5748);
         INSERT INTO shared.market_price_slots (run_id, site_id, slot_start, slot_end, resolution_seconds, price_kind, price_ct_kwh)
           VALUES (gen_random_uuid(), gen_random_uuid(), '2030-05-10T10:00:00Z', '2030-05-10T10:15:00Z', 900, 'market', 5);
         SET session_replication_role = DEFAULT;",
    )
    .await
    .unwrap();
    let cfg = Arc::new(std::sync::Mutex::new(json!({})));
    let c = cfg.clone();
    let viz = dvhub_history::aggregator::VizAggregator::new(dvhub_history::aggregator::VizDeps {
        db: Some(Arc::new(dvhub_history::pg::PortDb(db.clone() as dvhub_core::Db))),
        raw: None,
        store: None,
        cfg: Arc::new(move || c.lock().unwrap().clone()),
        now_ms: Arc::new(|| dvhub_history::jsv::parse_ms("2030-06-01T00:00:00.000Z").unwrap()),
        log: Arc::new(|_, _| {}),
    });
    let spot = json!({ "feedInMode": "spot", "feedInCtKwh": 28.74 });
    let fest = json!({ "feedInMode": "fixed", "feedInCtKwh": 28.74, "feedInValidFrom": "2030-05-10" });
    let paragraf = json!([{ "kwp": 10, "commissionedAt": "2025-03-01" }]);
    // (Tarif, Anlagen, Wert am 9., Wert am 10., Satz und Betrag der besten Viertelstunde)
    for (tariff, plants, neunter, zehnter, satz, bester) in [
        (json!({}), json!([]), 0.1, 0.02, 5.0, 0.1),
        (spot, json!([]), 0.1, 0.02, 5.0, 0.1),
        (fest.clone(), json!([]), 0.1, 1.337, 28.74, 0.575),
        (fest, paragraf, 0.1, 0.762, 28.74, 0.575),
        (json!({ "feedInMode": "fixed", "feedInCtKwh": 10 }), json!([]), 0.2, 0.4, 10.0, 0.2),
    ] {
        *cfg.lock().unwrap() = json!({ "optimizer": { "tariff": tariff }, "userEnergyPricing": { "pvPlants": plants } });
        let frage = |card: &'static str, view: &'static str, date: &'static str| {
            let viz = viz.clone();
            async move {
                let r = viz.card(card, Some(view), Some(date), None).await.unwrap();
                match r.raw {
                    Some((_, text)) => serde_json::from_str::<Value>(&text).unwrap(),
                    None => r.body,
                }
            }
        };
        let jahr = frage("cal-year", "year", "2030-01-01").await;
        let tag = |d: &str| jahr["matrix"].as_array().unwrap().iter().find(|m| m["y"] == d).map_or(f64::NAN, |m| num(&m["v"]));
        assert!(gleich(tag("9"), neunter) && gleich(tag("10"), zehnter), "{tariff} {plants}: {} {}", tag("9"), tag("10"));
        let top = frage("top10", "month", "2030-05-01").await;
        assert_eq!((num(&top["slots"][0]["priceCt"]), num(&top["slots"][0]["revenueEur"])), (satz, bester), "{tariff} {plants}");
        let ledger = frage("ledger", "day", "2030-05-10").await;
        assert_eq!(num(&ledger["slots"][0]["priceCt"]), satz, "Handelsliste {tariff}");
    }
}
