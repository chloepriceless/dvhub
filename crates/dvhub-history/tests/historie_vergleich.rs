//! Vergleichslauf Rust gegen Node an einer echten Datenbank (gleiche Anfragen wie `fixtures/historie-node.mjs`).
//! Läuft nur mit `DVHUB_P12_PG` (z. B. `host=pg-12 port=5432 db=dvhub_cmp user=postgres`) und schreibt das Ergebnis
//! nach `DVHUB_P12_OUT` (nie einchecken – echte Werte). `DVHUB_P12_MODE=kalt` leert vorher die Monatsablage.
//!
//! Läuft über die Routen (`HistoryPackage`) mit den echten Ports `dvhub-store` (Ablagen) und `dvhub-prices` (`TariffModel`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::ports::TariffModel;
use dvhub_history::routes::{HistoryPackage, routes_of};
use dvhub_history::tariff_model::StaticApplicableValues;
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, RuntimeTariffModel, install_ports};
use dvhub_prices::user_energy_pricing::CompiledPricing;
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::price_store_pg::PgPriceStore;
use dvhub_store::service::StoreRuntime;
use dvhub_store::telemetry_store_pg::Store;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn db_config(spec: &str) -> DbConfig {
    let mut o = serde_json::Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    DbConfig::from_json(&Value::Object(o))
}

/// Wie `RuntimeTariffModel`, aber mit der zuletzt benutzten Preis-Einstellung vorberechnet (Node `SLOT_PRICING_CACHE`).
struct CachedTariff {
    inner: RuntimeTariffModel,
    rt: Arc<PricesRuntime>,
    compiled: Mutex<Option<(Value, Arc<CompiledPricing>)>>,
}

impl CachedTariff {
    fn get(&self, pricing: &Value) -> Arc<CompiledPricing> {
        let mut g = self.compiled.lock().unwrap();
        if let Some((p, c)) = g.as_ref()
            && p == pricing
        {
            return c.clone();
        }
        let c = Arc::new(CompiledPricing::new(pricing));
        *g = Some((pricing.clone(), c.clone()));
        c
    }
}

#[async_trait::async_trait]
impl TariffModel for CachedTariff {
    fn provider_mode_in_use(&self, p: &Value) -> bool {
        self.inner.provider_mode_in_use(p)
    }
    async fn when_provider_prices_loaded(&self) {
        self.inner.when_provider_prices_loaded().await;
    }
    fn first_provider_slot_ms(&self) -> Option<i64> {
        self.inner.first_provider_slot_ms()
    }
    fn provider_slot_at(&self, ts: i64) -> bool {
        self.inner.provider_slot_at(ts)
    }
    fn has_provider_estimate(&self) -> bool {
        self.inner.has_provider_estimate()
    }
    fn resolve_base_tariff_valid_from(&self, p: &Value, today: &str, first: Option<&str>) -> Value {
        self.inner.resolve_base_tariff_valid_from(p, today, first)
    }
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, market: Option<f64>, p: &Value) -> Option<f64> {
        self.get(p).import_price(&self.rt.prices, Some(&json!({ "ts": ts, "ct_kwh": market })), "Europe/Berlin")
    }
    fn describe_user_import_tariff_for_slot(&self, ts: &str, p: &Value) -> Value {
        self.get(p).describe(dvhub_history::pg::parse_iso_ms(ts), "Europe/Berlin")
    }
    fn resolve_user_import_tariff_mode_for_timestamp(&self, ts: &str, p: &Value) -> String {
        self.get(p).tariff_mode_at(dvhub_history::pg::parse_iso_ms(ts), "Europe/Berlin").to_string()
    }
    fn resolve_comparison_fixed_price_for_date(&self, d: &str, p: &Value) -> Value {
        self.inner.resolve_comparison_fixed_price_for_date(d, p)
    }
    fn resolve_comparison_base_fee_for_date(&self, d: &str, p: &Value) -> Value {
        self.inner.resolve_comparison_base_fee_for_date(d, p)
    }
}

struct AllPro;
impl dvhub_core::ports::LicenseView for AllPro {
    fn status(&self) -> dvhub_core::ports::LicenseStatus {
        dvhub_core::ports::LicenseStatus { pro: true, ..Default::default() }
    }
}

/// Anfrage → Pfad der Route (wie die Oberfläche fragt).
fn route_of(f: &str, args: &serde_json::Map<String, Value>) -> String {
    let path = match f {
        "getSummary" => "/api/history/summary",
        "getTariffScatter" => "/api/history/tariff-scatter",
        "getMispel" => "/api/history/mispel",
        _ => panic!("unbekannt {f}"),
    };
    let q: Vec<String> = args.iter().map(|(k, v)| format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_string))).collect();
    if q.is_empty() { path.to_string() } else { format!("{path}?{}", q.join("&")) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn historie_wie_node_an_echter_db() {
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let out_file = std::env::var("DVHUB_P12_OUT").expect("DVHUB_P12_OUT");
    let mode = std::env::var("DVHUB_P12_MODE").unwrap_or_else(|_| "kalt".into());
    // DVHUB_P12_CONFIG: andere Anfragen/Preis-Einstellung (z. B. Stundenregel, laufender Monat); DVHUB_P12_POOL: Poolgröße,
    // „klein“ = Pool und Sperre wie im Profil „winzig“ (3 Verbindungen, schwere Abfragen einzeln).
    let cfg_text = std::env::var("DVHUB_P12_CONFIG").map(|p| std::fs::read_to_string(p).unwrap());
    let cfg: Value = serde_json::from_str(cfg_text.as_deref().unwrap_or(include_str!("fixtures/historie-config.json"))).unwrap();
    let klein = std::env::var("DVHUB_P12_POOL").as_deref() == Ok("klein");
    let db = PgDb::new(db_config(&spec), if klein { 3 } else { 4 }).unwrap().with_heavy_gate(klein);
    if mode == "kalt" {
        dvhub_history::pg::Sql::batch(db.as_ref(), "TRUNCATE history_summary_cache").await.unwrap();
    }
    let now: Arc<dyn Fn() -> i64 + Send + Sync> =
        Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64);
    let rt = StoreRuntime::new(Some(db.clone()));
    let store = Arc::new(Store::new(db.clone(), Arc::new(NoPackCodec), false, now.clone(), 14.0));
    store.refresh_live_tables(true).await;
    let _ = rt.store.set(store);
    // Kontext wie `dvhub serve`: Konfig, `ctx.db`, Ports `dvhub-store` (Ablagen) und `dvhub-prices` (Tarif, Marktwerte).
    let dir = std::env::temp_dir().join(format!("dvhub-p12-vergleich-{}", std::process::id()));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "userEnergyPricing": cfg["userEnergyPricing"], "optimizer": cfg["optimizer"],
                                  "multiGx": cfg["multiGx"], "telemetry": { "enabled": true } });
    let mut ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    ctx.license = Arc::new(AllPro);
    let prices = Arc::new(PgPriceStore(rt.clone()));
    ctx.ports.price_store.install(prices.clone());
    ctx.ports.market_value_store.install(prices.clone());
    ctx.ports.telemetry_query.install(prices.clone());
    let no_net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("kein Netz im Vergleich: {}", r.url)))));
    let prt = Arc::new(PricesRuntime::new(&ctx, no_net, None));
    install_ports(&ctx, &prt);
    // DVHUB_P12_TARIFF=kompiliert: Tarif-Modell mit vorberechneter Preis-Einstellung
    // statt `RuntimeTariffModel` (rechnet je Aufruf `CompiledPricing::new`) – nur zum Messen.
    if std::env::var("DVHUB_P12_TARIFF").as_deref() == Ok("kompiliert") {
        ctx.ports.tariff_model.install(Arc::new(CachedTariff {
            inner: RuntimeTariffModel(Arc::downgrade(&prt)),
            rt: prt.clone(),
            compiled: Mutex::new(None),
        }));
    }
    // Anzulegende Werte wie die Node-Seite (fest), Datum fest; Marktwerte über den Port von `dvhub-prices`.
    let today = cfg["today"].as_str().unwrap().to_string();
    let applicable = cfg["applicableValueSummary"].clone();
    let pkg = HistoryPackage::new_with(&ctx, move |d| {
        d.applicable_loader = None;
        d.applicable = Arc::new(StaticApplicableValues(applicable));
        d.current_date = Arc::new(move || today.clone());
    });
    if std::env::var("DVHUB_P12_TEILE").is_ok() {
        for _ in 0..3 {
            let t0 = std::time::Instant::now();
            let v = ctx.ports.market_values.get().solar_market_values(2026).await;
            let t1 = t0.elapsed();
            let pool: Arc<dyn dvhub_history::pg::Pool> = db.clone();
            let t2 = std::time::Instant::now();
            let s =
                dvhub_history::efficiency_storage::load_storage_efficiency(pool.as_ref(), "2026-11-01", "2026-12-01", None).await.unwrap();
            eprintln!("Teile: Marktwerte {t1:?} ({}), Speicherweg {:?} ({})", !v.is_null(), t2.elapsed(), s.is_some());
        }
        let ports = ctx.ports.clone();
        let hs = dvhub_history::store::PgHistoryStore::new(db.clone(), Arc::new(move || ports.price_store.get()), now.clone());
        for _ in 0..3 {
            use dvhub_history::store::HistoryStore;
            let t0 = std::time::Instant::now();
            let e = hs.list_materialized_energy_slots("2026-10-31T23:00:00.000Z", "2026-11-30T23:00:00.000Z").await.unwrap();
            let t1 = t0.elapsed();
            let t2 = std::time::Instant::now();
            let p = hs.list_price_slots("2026-10-31T23:00:00.000Z", "2026-11-30T23:00:00.000Z").await.unwrap();
            eprintln!("Teile: Energie {t1:?} ({} Zeilen), Preise {:?} ({} Zeilen)", e.len(), t2.elapsed(), p.len());
        }
        for _ in 0..3 {
            let mut q = serde_json::Map::new();
            q.insert("view".into(), json!("month"));
            q.insert("date".into(), json!("2026-11-01"));
            let t0 = std::time::Instant::now();
            let r = pkg.api.get_summary(&q).await;
            let t1 = t0.elapsed();
            let t2 = std::time::Instant::now();
            let txt = dvhub_core::http::json_text(&r.body);
            let t3 = t2.elapsed();
            let t4 = std::time::Instant::now();
            let txt2 = dvhub_config::js::stringify(Some(&r.body));
            eprintln!("Teile: Monat rechnen {t1:?}, json_text {t3:?} ({} B), stringify {:?} ({} B)", txt.len(), t4.elapsed(), txt2.len());
        }
    }
    // DVHUB_P12_LAST: Dauerlast am selben Verbindungsvorrat wie im Betrieb (Schreiber alle 5 s, ein Leser alle 20 s) – zum
    // Nachstellen kleiner Geräte an einer gedrosselten Datenbank. Meldet, wie oft keine Verbindung zu bekommen war.
    // `voll` belegt stattdessen drei Verbindungen je 40 s am Stück, länger als der Vorrat wartet.
    if std::env::var("DVHUB_P12_LAST").is_ok_and(|v| v == "voll") {
        for _ in 0..3 {
            let db = db.clone();
            tokio::spawn(async move {
                loop {
                    let _ = dvhub_history::pg::Sql::query(db.as_ref(), "SELECT pg_sleep(40)", &[]).await;
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            });
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    } else if std::env::var("DVHUB_P12_LAST").is_ok() {
        for (name, pause_s, sql) in [
            ("Schreiber", 5, "INSERT INTO audit_log (ts_utc, event_type, payload, severity) VALUES (now(), 'last', '{}', 'info')"),
            (
                "Leser",
                20,
                "SELECT count(*) FROM timeseries_samples WHERE ts_utc > (SELECT max(ts_utc) FROM timeseries_samples) - interval '1 day'",
            ),
        ] {
            let db = db.clone();
            tokio::spawn(async move {
                loop {
                    let t0 = std::time::Instant::now();
                    if let Err(e) = dvhub_history::pg::Sql::query(db.as_ref(), sql, &[]).await {
                        eprintln!("  {name} nach {} s: {e}", t0.elapsed().as_secs());
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(pause_s)).await;
                }
            });
        }
    }
    let defs = routes_of(&pkg);
    let call = |uri: String| {
        let ctx = ctx.clone();
        let path = uri.split('?').next().unwrap().to_string();
        let def = defs.iter().find(|d| d.meta.path.as_str() == path).unwrap().handler.clone();
        async move {
            let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
            let r = def.call(req, ctx).await;
            let status = r.status().as_u16();
            let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    };
    let mut out = Vec::new();
    for q in cfg["anfragen"].as_array().unwrap() {
        let f = q["fn"].as_str().unwrap();
        let args = q["args"].as_object().cloned().unwrap_or_default();
        let uri = route_of(f, &args);
        let repeat: usize = std::env::var("DVHUB_P12_REPEAT").ok().and_then(|r| r.parse().ok()).unwrap_or(1);
        for _ in 1..repeat {
            let t0 = std::time::Instant::now();
            let _ = call(uri.clone()).await;
            eprintln!("  Vorlauf {f} {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
        }
        let t0 = std::time::Instant::now();
        let (status, body) = call(uri.clone()).await;
        // Körper als Text der Antwort (Zahlentext wie `JSON.stringify` über `dvhub_core::http::json`); `app` ist im
        // Betrieb die Version der Anlage, die Node-Seite setzt den festen Text.
        let app = dvhub_config::js::stringify(Some(&dvhub_core::app_version::app_version(&ctx.paths.public_dir)));
        let body = body.replace(&format!("\"app\":{app}"), "\"app\":\"vergleich\"");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        eprintln!("{f} {} {status} {ms:.0} ms", serde_json::to_string(&q["args"]).unwrap());
        if status != 200 {
            eprintln!("  {body}");
        }
        let head = dvhub_config::js::stringify(Some(&json!({ "fn": f, "args": q["args"], "ms": ms.round() as i64, "status": status })));
        out.push(format!("{},\"body\":{body}}}", &head[..head.len() - 1]));
    }
    std::fs::write(out_file, format!("[{}]", out.join(","))).unwrap();
}

fn sha16(b: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(b))[..16].to_string()
}

/// Rohwerte (`/api/history/raw*`) an der DB-Kopie gegen `fixtures/rohwerte-node.mjs`: gibt NUR Zeilenzahl, SHA-256 und
/// Zeit aus (keine Werte). `DVHUB_P12_REPEAT` = Läufe je Anfrage (beste Zeit; jeder Lauf mit frischem Zwischenspeicher).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn rohwerte_wie_node_an_echter_db() {
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let rep: usize = std::env::var("DVHUB_P12_REPEAT").ok().and_then(|x| x.parse().ok()).unwrap_or(3);
    let db = PgDb::new(db_config(&spec), 4).unwrap();
    let dir = std::env::temp_dir().join(format!("dvhub-p12-roh-{}", std::process::id()));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "schedule": { "timezone": "Europe/Berlin" } });
    let mut ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    let queries: Vec<Value> = serde_json::from_str(include_str!("fixtures/rohwerte-anfragen.json")).unwrap();
    for q in &queries {
        let mut parts = Vec::new();
        for k in ["sources", "signals"] {
            if let Some(a) = q[k].as_array() {
                parts.push(format!("{k}={}", a.iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join(",")));
            }
        }
        for k in ["from", "to", "cursor", "limit"] {
            if let Some(v) = q.get(k) {
                parts.push(format!("{k}={}", v.as_str().map_or_else(|| v.to_string(), str::to_string)));
            }
        }
        let export = q["kind"] == "export";
        let mut best = u128::MAX;
        let mut line = Value::Null;
        for _ in 0..rep {
            let pkg = HistoryPackage::new(&ctx);
            let defs = routes_of(&pkg);
            let mut results = Vec::new();
            let t0 = std::time::Instant::now();
            for path in
                if export { vec!["/api/history/raw/export.csv", "/api/history/raw/export.parquet"] } else { vec!["/api/history/raw"] }
            {
                let def = defs.iter().find(|d| d.meta.path.as_str() == path).unwrap().handler.clone();
                let uri = format!("{path}?{}", parts.join("&"));
                let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
                let r = def.call(req, ctx.clone()).await;
                assert_eq!(r.status(), 200, "{}", q["name"]);
                results.push(axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap());
            }
            best = best.min(t0.elapsed().as_millis());
            line = if export {
                use parquet::file::reader::{FileReader, SerializedFileReader};
                let r = SerializedFileReader::new(results[1].clone()).unwrap();
                let mut text = String::new();
                let mut n = 0;
                for row in r.get_row_iter(None).unwrap() {
                    let row = row.unwrap();
                    let cells: Vec<Value> = row
                        .get_column_iter()
                        .map(|(_, f)| match f {
                            parquet::record::Field::Str(s) => json!(s),
                            parquet::record::Field::Double(d) => dvhub_history::jsv::jn(*d),
                            _ => Value::Null,
                        })
                        .collect();
                    text.push_str(&dvhub_core::http::json_text(&Value::Array(cells)));
                    text.push('\n');
                    n += 1;
                }
                let csv_lines = results[0].iter().filter(|b| **b == b'\n').count() - 1;
                assert_eq!(csv_lines, n, "CSV und Parquet gleich viele Zeilen");
                json!({ "name": q["name"], "n": n, "csv": sha16(&results[0]), "rows": sha16(text.as_bytes()) })
            } else {
                let v: Value = serde_json::from_slice(&results[0]).unwrap();
                let rows = &v["rows"];
                json!({ "name": q["name"], "n": rows.as_array().unwrap().len(),
                        "next": v["next_cursor"].as_str().map(|c| sha16(c.as_bytes())),
                        "sha": sha16(dvhub_core::http::json_text(rows).as_bytes()) })
            };
        }
        line["ms"] = json!(best);
        println!("{}", dvhub_core::http::json_text(&line));
    }
}

/// Diagramm-Karten (`/api/history/viz/*`) an der DB-Kopie gegen `fixtures/viz-node.mjs`: je Anfrage ein frisches Paket
/// (kein Speicher im Prozess), Ablage bleibt (`DVHUB_P12_MODE=kalt` löscht vorher `viz-*`). Gibt nur Status, Prüfsumme
/// (ohne `generatedAt`) und Zeit aus; die Antworten gehen nach `DVHUB_P12_OUT` (echte Werte – nie einchecken).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn viz_wie_node_an_echter_db() {
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let out_file = std::env::var("DVHUB_P12_OUT").expect("DVHUB_P12_OUT");
    let cfg: Value = serde_json::from_str(include_str!("fixtures/historie-config.json")).unwrap();
    let anfragen: Vec<Value> = serde_json::from_str(include_str!("fixtures/viz-anfragen.json")).unwrap();
    // DVHUB_P12_POOL: Größe des Pools (Vorgabe 4 wie Node `max: 4`).
    let pool_size: usize = std::env::var("DVHUB_P12_POOL").ok().and_then(|x| x.parse().ok()).unwrap_or(4);
    let db = PgDb::new(db_config(&spec), pool_size).unwrap();
    if std::env::var("DVHUB_P12_MODE").as_deref() != Ok("warm") {
        dvhub_history::pg::Sql::batch(db.as_ref(), "DELETE FROM history_summary_cache WHERE cache_key LIKE 'viz-%'").await.unwrap();
    }
    let dir = std::env::temp_dir().join(format!("dvhub-p12-viz-{}", std::process::id()));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "optimizer": cfg["optimizer"], "multiGx": cfg["multiGx"], "telemetry": { "enabled": true } });
    let mut ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), dvhub_core::Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    ctx.license = Arc::new(AllPro);
    let mut out = Vec::new();
    // Wie Node: EINE Ablage (Prüfwert-Merkspeicher 6 h) für alle Anfragen, je Anfrage ein frischer Aggregator.
    let pkg = HistoryPackage::new(&ctx);
    let def_of =
        |pkg: &Arc<HistoryPackage>| routes_of(pkg).into_iter().find(|d| d.meta.path.as_str() == "/api/history/viz/").unwrap().handler;
    let nur = std::env::var("DVHUB_P12_VIZ_NUR").ok();
    let rep: usize = std::env::var("DVHUB_P12_REPEAT").ok().and_then(|x| x.parse().ok()).unwrap_or(1);
    let anfragen: Vec<Value> =
        anfragen.into_iter().filter(|q| nur.as_deref().is_none_or(|n| q["card"] == n)).flat_map(|q| std::iter::repeat_n(q, rep)).collect();
    for q in &anfragen {
        let pkg = pkg.with_fresh_viz();
        let def = def_of(&pkg);
        let mut uri = format!(
            "/api/history/viz/{}?view={}&date={}",
            q["card"].as_str().unwrap(),
            q["view"].as_str().unwrap(),
            q["date"].as_str().unwrap()
        );
        if let Some(g) = q["granularity"].as_str() {
            uri.push_str(&format!("&granularity={g}"));
        }
        let req = http::Request::builder().method(http::Method::GET).uri(uri).body(axum::body::Body::empty()).unwrap();
        let t0 = std::time::Instant::now();
        let r = def.call(req, ctx.clone()).await;
        let status = r.status().as_u16();
        let bytes = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let ms = t0.elapsed().as_millis();
        let mut body: Value = serde_json::from_slice(&bytes).unwrap();
        if let Some(o) = body.as_object_mut() {
            o.shift_remove("generatedAt");
        }
        let sha = sha16(dvhub_core::http::json_text(&body).as_bytes());
        println!(
            "{}",
            dvhub_core::http::json_text(&json!({ "card": q["card"], "view": q["view"], "date": q["date"], "g": q["granularity"],
                                                  "status": status, "sha": sha, "ms": ms }))
        );
        let mut line = q.clone();
        line["status"] = json!(status);
        line["ms"] = json!(ms);
        line["sha"] = json!(sha);
        line["body"] = body;
        out.push(line);
    }
    std::fs::write(&out_file, serde_json::to_vec(&out).unwrap()).unwrap();
}

/// Ablage-Abfragen des Imports (`listMissingPriceBuckets`, `listImportJobRanges`) gegen Node
/// (`fixtures/import-ablage-node.mjs`): gibt nur Anzahl und Prüfsumme aus.
#[tokio::test]
#[ignore = "braucht DVHUB_P12_PG (echte Datenbank)"]
async fn import_ablage_wie_node_an_echter_db() {
    use dvhub_history::history_import::ImportStore;
    use sha2::Digest;
    let Ok(spec) = std::env::var("DVHUB_P12_PG") else { return };
    let db = PgDb::new(db_config(&spec), 2).unwrap();
    let store = dvhub_history::import_routes::PgImportStore {
        db: db.clone() as dvhub_core::Db,
        prices: Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore)),
        now_ms: Arc::new(|| 0),
    };
    let sha = |v: &Value| {
        let h = sha2::Sha256::digest(dvhub_config::js::stringify(Some(v)).as_bytes());
        hex::encode(h)[..16].to_string()
    };
    for (s, e) in [
        ("2025-05-20T00:00:00.000Z", "2025-06-10T00:00:00.000Z"),
        ("2025-09-25T00:00:00.000Z", "2025-10-05T00:00:00.000Z"),
        ("2026-11-01T00:00:00.000Z", "2026-12-02T00:00:00.000Z"),
    ] {
        let t = std::time::Instant::now();
        let r = store.list_missing_price_buckets(s, e).await.unwrap();
        println!("missing {s} {} {} {}ms", r.len(), sha(&json!(r)), t.elapsed().as_millis());
    }
    for acc in [None, Some("__keins__".to_string())] {
        let types =
            ["vrm_history_import", "vrm_history_backfill", "vrm_history_full_backfill", "vrm_history_gap_backfill", "price_backfill"];
        let r = store
            .list_import_job_ranges(
                &types,
                &["completed", "completed_with_gaps"],
                acc.clone(),
                Some("2025-01-01T00:00:00.000Z".into()),
                Some("2026-12-02T00:00:00.000Z".into()),
            )
            .await
            .unwrap();
        let slim: Vec<Value> = r
            .iter()
            .map(|x| json!([x["jobType"], x["status"], x["requestedFrom"], x["requestedTo"], x["importedRows"], x["sourceAccount"]]))
            .collect();
        println!("jobs {} {} {}", acc.as_deref().unwrap_or("null"), slim.len(), sha(&json!(slim)));
    }
}
