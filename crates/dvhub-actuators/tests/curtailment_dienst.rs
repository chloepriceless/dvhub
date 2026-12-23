//! Abregelungs-Dienst (`createCurtailmentService`, `createRecalibrationRequester`, Routen `/api/curtailment/*`) gegen
//! einen Speicher im Arbeitsspeicher, gefüllt mit den Node-Referenzdaten (`tests/data/curtailment-referenz.json`).
//! Abläufe nach `test/curtailment-recalibrate.test.js` @84694cce.
#![allow(clippy::unwrap_used)]

use dvhub_actuators::curtailment::GhiRow;
use dvhub_actuators::curtailment_service::{
    CalRow, CurtailmentService, CurtailmentServiceRunner, CurtailmentStore, MemStore, Section, SectionCache, Window, handle_command,
};
use dvhub_core::Service;
use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::events::Severity;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn data() -> Value {
    serde_json::from_str(&std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/curtailment-referenz.json")).unwrap())
        .unwrap()
}

fn iso_ms(v: &Value) -> f64 {
    dvhub_actuators::curtailment_service::js_date_parse(v.as_str().unwrap()).unwrap()
}

/// Referenzdaten in den Speicher: doppelte PV-Viertelstunden bekommen `vrm_import` (Eindeutigkeit wie in der DB).
fn filled_store() -> Arc<MemStore> {
    let d = data();
    let s = MemStore::default();
    {
        let mut pv = s.pv.lock().unwrap();
        let mut seen = std::collections::HashSet::new();
        for r in d["pvRows"].as_array().unwrap() {
            let ts = iso_ms(&r["slot_start_utc"]);
            let kind = if seen.insert(ts as i64) { "local_live" } else { "vrm_import" };
            pv.push((ts, kind.into(), r["value_num"].as_f64()));
        }
        *s.price.lock().unwrap() =
            d["priceRows"].as_array().unwrap().iter().map(|r| (iso_ms(&r["ts_utc"]), r["value_num"].as_f64())).collect();
        *s.observed.lock().unwrap() = d["ghiRows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| GhiRow {
                ts: iso_ms(&r["ts_utc"]),
                ghi: r["ghi_wm2"].as_f64(),
                temp: r["temperature_c"].as_f64(),
                source: r["source"].as_str().unwrap().into(),
                resolution_seconds: r["resolution_seconds"].as_f64(),
            })
            .collect();
    }
    Arc::new(s)
}

type Logs = Arc<Mutex<Vec<(String, Value)>>>;

fn service(store: Arc<MemStore>, cfg: Arc<Mutex<Value>>) -> (Arc<CurtailmentService>, Logs) {
    let logs: Logs = Arc::default();
    let l = Arc::clone(&logs);
    let svc = CurtailmentService::new(
        store,
        Arc::new(move || cfg.lock().unwrap().clone()),
        Arc::new(|| 1_783_000_000_000.0),
        Arc::new(move |e: &str, d: Value, _s: Severity| l.lock().unwrap().push((e.into(), d))),
    );
    (svc, logs)
}

fn cfg(kwp: f64) -> Arc<Mutex<Value>> {
    let d = data();
    Arc::new(Mutex::new(json!({
        "userEnergyPricing": {"totalKwp": kwp},
        "forecast": {"location": {"latitude": d["lat"], "longitude": d["lon"]}, "ghiPrimarySource": "measured"},
    })))
}

fn window() -> Window {
    Window { cal_from: "2026-05-20".into(), cal_to: "2026-06-29".into() }
}

#[tokio::test]
async fn kalibrieren_und_vorschau_wie_node() {
    let d = data();
    let want = &d["results"]["measured"];
    let store = filled_store();
    let (svc, logs) = service(Arc::clone(&store), cfg(24.2));
    let r = svc.run_recalibration(window(), false).await.unwrap();
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["sampleCount"], want["samplesN"]);
    assert_eq!(r["binCount"].as_u64().unwrap(), want["bins"].as_array().unwrap().len() as u64);
    assert_eq!(r["inputsHash"], want["hash"], "Kennung über 14-Tage-Stücke gleich");
    assert_eq!(r["dirtyDayCount"].as_u64().unwrap(), want["dirty"].as_array().unwrap().len() as u64);
    assert_eq!(r["pAcRated"].as_f64().unwrap(), want["pAc"].as_f64().unwrap());
    // 40 Tage in 14-Tage-Stücken: 3 Lesezugriffe.
    assert_eq!(*store.reads.lock().unwrap(), 3);
    let bins = store.calibration_bins("total").await.unwrap();
    assert!(bins.iter().all(|b| b.inputs_hash.as_deref() == Some(&format!("{};kwp=24.20", want["hash"].as_str().unwrap()))));
    assert!(bins.iter().all(|b| b.computed_from.as_deref() == Some("2026-05-20") && b.computed_to.as_deref() == Some("2026-06-29")));
    assert_eq!(logs.lock().unwrap()[0].0, "curtail_recalibrate");

    let p = svc.compute_for_range("2026-05-20T00:00:00.000Z", "2026-06-29T00:00:00.000Z", None, None).await.unwrap();
    let wc = &want["curtailment"];
    assert_eq!(p["ok"], true, "{p}");
    for k in ["curtailedKwh", "expectedKwh", "negSlots", "computedSlots", "fallbackSlots", "skippedSlots"] {
        assert_eq!(p[k].as_f64().unwrap(), wc[k].as_f64().unwrap(), "{k}");
    }
    assert_eq!(
        p.as_object().unwrap().keys().take(4).collect::<Vec<_>>(),
        vec!["ok", "from", "to", "kWp"],
        "Schlüssel-Reihenfolge wie Node"
    );
}

#[tokio::test]
async fn andere_anlagengroesse_rechnet_nicht_und_fehlende_eingaben() {
    let store = filled_store();
    let c = cfg(24.2);
    let (svc, _) = service(Arc::clone(&store), Arc::clone(&c));
    svc.run_recalibration(window(), false).await.unwrap();
    c.lock().unwrap()["userEnergyPricing"]["totalKwp"] = json!(27);
    let p = svc.compute_for_range("2026-05-20", "2026-06-29", None, None).await.unwrap();
    assert_eq!(p, json!({"ok": false, "error": "calibration_kwp_mismatch", "kWp": 27, "calibratedKwp": 24.2}));
    *c.lock().unwrap() = json!({"userEnergyPricing": {"totalKwp": 27}});
    assert_eq!(svc.run_recalibration(window(), false).await.unwrap(), json!({"ok": false, "error": "missing_kwp_or_location"}));
    let (svc, _) = service(filled_store(), cfg(24.2));
    let w = Window { cal_from: "gestern".into(), cal_to: "2026-06-29".into() };
    assert_eq!(svc.run_recalibration(w, false).await.unwrap(), json!({"ok": false, "error": "invalid_window"}));
}

#[tokio::test]
async fn nur_die_juengste_generation_zaehlt() {
    // Ältere Generation (andere Kennung, für 30 kWp, Monat ohne Daten): fiele sie nicht weg, schlüge der Größen-Abgleich an.
    let store = filled_store();
    store.bins.lock().unwrap().push(CalRow {
        array_id: "total".into(),
        month: 1,
        elev_band: 2,
        slope: Some(0.01),
        sample_count: 500,
        trusted: true,
        p_ac_rated: Some(1.0),
        inputs_hash: Some("alt;kwp=30.00".into()),
        computed_from: None,
        computed_to: None,
        updated_at_ms: Some(-5.0),
    });
    let (svc, _) = service(Arc::clone(&store), cfg(24.2));
    svc.run_recalibration(window(), false).await.unwrap();
    let p = svc.compute_for_range("2026-05-20", "2026-06-29", None, None).await.unwrap();
    assert_eq!(p["ok"], true, "{p}");
    assert_eq!(p["curtailedKwh"].as_f64().unwrap(), data()["results"]["measured"]["curtailment"]["curtailedKwh"].as_f64().unwrap());
}

#[tokio::test]
async fn einzelsperre_ein_vorgemerkter_lauf_busy_und_fehler_gibt_frei() {
    let store = filled_store();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let (svc, _) = service(Arc::clone(&store), cfg(24.2));
    let a = tokio::spawn({
        let s = Arc::clone(&svc);
        async move { s.run_recalibration(window(), false).await }
    });
    tokio::task::yield_now().await;
    assert!(svc.is_running());
    let other = Window { cal_from: "2026-05-21".into(), cal_to: "2026-06-29".into() };
    let b = tokio::spawn({
        let s = Arc::clone(&svc);
        let w = other.clone();
        async move { s.run_recalibration(w, true).await }
    });
    tokio::task::yield_now().await;
    // Vorgemerkt ist `other`; ein drittes, anderes Fenster mit strict → busy, ohne strict → schließt sich an.
    let third = Window { cal_from: "2026-05-22".into(), cal_to: "2026-06-29".into() };
    // Mit Frist: ohne die Busy-Prüfung hinge der Aufruf hinter dem blockierten Lauf.
    let busy = tokio::time::timeout(Duration::from_secs(5), svc.run_recalibration(third.clone(), true)).await;
    assert_eq!(busy.expect("busy kommt sofort").unwrap(), json!({"ok": false, "error": "recalibration_busy"}));
    let c = tokio::spawn({
        let s = Arc::clone(&svc);
        async move { s.run_recalibration(third, false).await }
    });
    tokio::task::yield_now().await;
    gate.add_permits(100);
    let (ra, rb, rc) = (a.await.unwrap().unwrap(), b.await.unwrap().unwrap(), c.await.unwrap().unwrap());
    assert_eq!(ra["ok"], true);
    assert_eq!(rb, rc, "der Angeschlossene bekommt das Ergebnis des vorgemerkten Laufs");
    // 2 Läufe × 3 Stücke.
    assert_eq!(*store.reads.lock().unwrap(), 6);
    assert!(!svc.is_running());
    // Fehler: Ablehnung, Sperre frei.
    *store.fail_reads.lock().unwrap() = 1;
    assert!(svc.run_recalibration(window(), false).await.is_err());
    assert!(!svc.is_running());
    assert_eq!(svc.run_recalibration(window(), false).await.unwrap()["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn anforderer_nach_neun_sekunden_laeuft_noch() {
    let store = filled_store();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *store.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let (svc, _) = service(Arc::clone(&store), cfg(24.2));
    let r = svc.request(window(), false).await;
    assert_eq!(r.unwrap(), json!({"ok": true, "running": true}));
    gate.add_permits(100);
    // Ein schnelles Ergebnis kommt direkt.
    let r = svc.request(window(), false).await.unwrap();
    assert_eq!(r["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn groessenaenderung_60_s_nach_der_letzten_aenderung_hoechstens_alle_10_min() {
    let store = filled_store();
    let c = cfg(24.2);
    let (svc, logs) = service(Arc::clone(&store), Arc::clone(&c));
    assert!(!svc.note_config_changed(), "erster Aufruf merkt nur");
    assert!(!svc.note_config_changed(), "unverändert");
    c.lock().unwrap()["userEnergyPricing"]["totalKwp"] = json!(25);
    assert!(svc.note_config_changed());
    tokio::time::sleep(Duration::from_secs(30)).await;
    c.lock().unwrap()["userEnergyPricing"]["totalKwp"] = json!(26);
    assert!(svc.note_config_changed(), "neue Änderung startet die 60 s neu");
    tokio::time::sleep(Duration::from_secs(59)).await;
    assert_eq!(*store.reads.lock().unwrap(), 0, "noch nicht");
    tokio::time::sleep(Duration::from_secs(2)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    let size_logs = |l: &Logs| l.lock().unwrap().iter().filter(|(e, _)| e == "curtail_recalibrate_size_change").count();
    assert_eq!(size_logs(&logs), 1);
    assert_eq!(logs.lock().unwrap().iter().find(|(e, _)| e == "curtail_recalibrate_size_change").unwrap().1["kWp"], json!(26));
    // Zweite Änderung 2 min später: 60 s reichen nicht, erst 10 min nach dem letzten Lauf.
    tokio::time::sleep(Duration::from_secs(120)).await;
    c.lock().unwrap()["userEnergyPricing"]["totalKwp"] = json!(24.2);
    assert!(svc.note_config_changed());
    tokio::time::sleep(Duration::from_secs(61)).await;
    assert_eq!(size_logs(&logs), 1, "Mindestabstand 10 min");
    tokio::time::sleep(Duration::from_secs(10 * 60)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(size_logs(&logs), 2);
    // Ohne Größe kein Lauf.
    c.lock().unwrap()["userEnergyPricing"] = json!({});
    assert!(!svc.note_config_changed());
    svc.stop();
}

#[derive(Default)]
struct Cache {
    m: Mutex<HashMap<String, (String, Vec<u8>)>>,
    puts: Mutex<usize>,
}

#[async_trait::async_trait]
impl SectionCache for Cache {
    async fn get(&self, prefix: &str) -> anyhow::Result<HashMap<String, (String, Vec<u8>)>> {
        Ok(self.m.lock().unwrap().iter().filter(|(k, _)| k.starts_with(prefix)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }
    async fn put(&self, key: &str, fingerprint: &str, payload: Vec<u8>) -> anyhow::Result<()> {
        *self.puts.lock().unwrap() += 1;
        self.m.lock().unwrap().insert(key.into(), (fingerprint.into(), payload));
        Ok(())
    }
}

#[tokio::test]
async fn monatsablage_gleiches_ergebnis_weniger_lesen_neu_bei_anderem_pruefwert() {
    let store = filled_store();
    let (svc, _) = service(Arc::clone(&store), cfg(24.2));
    svc.run_recalibration(window(), false).await.unwrap();
    let plain = svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", None, None).await.unwrap();
    let secs = vec![
        Section { start_utc: "2026-05-20T00:00:00Z".into(), end_utc: "2026-06-01T00:00:00Z".into(), data_fp: "a".into() },
        Section { start_utc: "2026-06-01T00:00:00Z".into(), end_utc: "2026-06-15T00:00:00Z".into(), data_fp: "b".into() },
    ];
    let cache = Cache::default();
    let r1 = svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", Some(&secs), Some(&cache)).await.unwrap();
    assert_eq!(r1, plain, "Monate einzeln gerechnet und addiert = ganzes Fenster");
    assert_eq!(*cache.puts.lock().unwrap(), 2);
    let before = *store.reads.lock().unwrap();
    let r2 = svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", Some(&secs), Some(&cache)).await.unwrap();
    assert_eq!(r2, plain);
    assert_eq!(*store.reads.lock().unwrap() - before, 1, "nur der offene Rest wird gelesen");
    // Anderer Prüfwert der Daten → der Monat rechnet neu.
    let mut secs2 = secs.clone();
    secs2[1].data_fp = "b2".into();
    svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", Some(&secs2), Some(&cache)).await.unwrap();
    assert_eq!(*cache.puts.lock().unwrap(), 3);
    // Kaputte Ablage → neu rechnen, Ergebnis gleich.
    for v in cache.m.lock().unwrap().values_mut() {
        v.1 = b"{\"curtailedKwh\":null}".to_vec();
    }
    let r3 = svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", Some(&secs2), Some(&cache)).await.unwrap();
    assert_eq!(r3, plain);
    // Lücke zwischen den Abschnitten → nichts aus der Ablage.
    let gap = vec![secs[1].clone()];
    let before = *store.reads.lock().unwrap();
    svc.compute_for_range("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z", Some(&gap), Some(&cache)).await.unwrap();
    assert_eq!(*store.reads.lock().unwrap() - before, 1, "ein Fenster frisch");
}

/// Der Tageslauf kalibriert über ein wanderndes Fenster, jeden Tag ändern sich also Steigungen. Die abgelegten Monate bleiben
/// gültig, und die Zahlen folgen trotzdem der neuen Kalibrierung – auch wenn ein Monat ganz aus dem Fenster gefallen ist
/// und mit der mittleren Steigung rechnet.
#[tokio::test]
async fn neue_kalibrierung_rechnet_keinen_abgelegten_monat_neu() {
    let (from, to) = ("2026-05-20T00:00:00Z", "2026-06-29T00:00:00Z");
    let secs = vec![
        Section { start_utc: from.into(), end_utc: "2026-06-01T00:00:00Z".into(), data_fp: "a".into() },
        Section { start_utc: "2026-06-01T00:00:00Z".into(), end_utc: "2026-06-15T00:00:00Z".into(), data_fp: "b".into() },
    ];
    let store = filled_store();
    let (svc, _) = service(Arc::clone(&store), cfg(24.2));
    svc.run_recalibration(window(), false).await.unwrap();
    let cache = Cache::default();
    let mut vorher = svc.compute_for_range(from, to, Some(&secs), Some(&cache)).await.unwrap();
    assert_eq!(*cache.puts.lock().unwrap(), 2);
    for cal_from in ["2026-05-21", "2026-06-02"] {
        svc.run_recalibration(Window { cal_from: cal_from.into(), cal_to: "2026-06-29".into() }, false).await.unwrap();
        let reads = *store.reads.lock().unwrap();
        let r = svc.compute_for_range(from, to, Some(&secs), Some(&cache)).await.unwrap();
        let neu_gelesen = *store.reads.lock().unwrap() - reads;
        assert_ne!(r["expectedKwh"], vorher["expectedKwh"], "{cal_from}: die Kalibrierung hat sich geändert");
        assert_eq!(r, svc.compute_for_range(from, to, None, None).await.unwrap(), "{cal_from}: Zahlen wie ohne Ablage");
        assert_eq!((neu_gelesen, *cache.puts.lock().unwrap()), (1, 2), "{cal_from}: nur der offene Rest wird gelesen");
        vorher = r;
    }
    assert!(vorher["fallbackSlots"].as_f64().unwrap() > 0.0, "der Mai ist aus dem Fenster gefallen: {vorher}");
}

fn test_ctx(cfg_v: Value) -> dvhub_core::Ctx {
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg_v;
    dvhub_core::Ctx::for_tests(
        lc,
        Arc::new(dvhub_core::FakeClock::new(1_783_000_000_000)),
        dvhub_core::Paths::for_tests(std::env::temp_dir().join(format!("dvhub-p06-abregelung-{}", std::process::id()))),
    )
}

async fn call(ctx: &dvhub_core::Ctx, method: http::Method, uri: &str) -> (u16, Value) {
    let routes = dvhub_actuators::routes(ctx);
    let r = routes.iter().find(|r| r.meta.method == method && uri.starts_with(r.meta.path.as_str())).unwrap();
    let req = http::Request::builder().method(method).uri(uri).body(axum::body::Body::empty()).unwrap();
    let resp = r.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn routen_ueber_den_dienst() {
    let d = data();
    let ctx = test_ctx(cfg(24.2).lock().unwrap().clone());
    // Ohne Dienst: 503 wie Node ohne ctx.curtailmentService.
    let (s, b) = call(&ctx, http::Method::GET, "/api/curtailment/preview?from=2026-05-20&to=2026-06-29").await;
    assert_eq!((s, b), (503, json!({"ok": false, "error": "curtailment service not available"})));
    let runner = Arc::new(CurtailmentServiceRunner::with_store(filled_store()));
    Arc::clone(&runner).start(ctx.clone()).await.unwrap();
    let (s, b) = call(&ctx, http::Method::GET, "/api/curtailment/preview?from=2026-05-20").await;
    assert_eq!((s, b), (400, json!({"ok": false, "error": "invalid_window"})));
    let (s, b) = call(&ctx, http::Method::POST, "/api/curtailment/recalibrate?from=bad").await;
    assert_eq!((s, b["error"].clone()), (400, json!("invalid_window")));
    let (s, b) = call(&ctx, http::Method::POST, "/api/curtailment/recalibrate?from=2026-05-20&to=2026-06-29").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["inputsHash"], d["results"]["measured"]["hash"]);
    let (s, b) = call(&ctx, http::Method::GET, "/api/curtailment/preview?from=2026-05-20T00%3A00%3A00Z&to=2026-06-29").await;
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["curtailedKwh"], d["results"]["measured"]["curtailment"]["curtailedKwh"]);
    // Ohne Fenster: Vorgabe 270 Tage bis morgen (FakeClock 2026-07-02) → Kalibrierung über das Datenfenster.
    let (s, b) = call(&ctx, http::Method::POST, "/api/curtailment/recalibrate").await;
    assert_eq!(s, 200, "{b}");
    // Bus-Befehl für den Tageslauf (`dvhub-forecast`) ohne Fenster.
    let r = ctx
        .bus
        .call("curtailment", Command::new("curtailment_recalibrate", json!({}), CommandOrigin::Internal("test")), Duration::from_secs(30))
        .await;
    assert_eq!(r.unwrap()["ok"], true);
    // Größe ohne Kalibrierung → 422.
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg(30.0).lock().unwrap().clone();
    ctx.config.publish(lc);
    let (s, b) = call(&ctx, http::Method::GET, "/api/curtailment/preview?from=2026-05-20&to=2026-06-29").await;
    assert_eq!((s, b["error"].clone()), (422, json!("calibration_kwp_mismatch")));
    runner.stop().await;
}

#[tokio::test]
async fn ohne_datenbank_500_und_protokoll() {
    let ctx = test_ctx(cfg(24.2).lock().unwrap().clone());
    let runner = Arc::new(CurtailmentServiceRunner::default());
    Arc::clone(&runner).start(ctx.clone()).await.unwrap();
    let (s, b) = call(&ctx, http::Method::GET, "/api/curtailment/preview?from=2026-05-20&to=2026-06-29").await;
    assert_eq!((s, b), (500, json!({"ok": false, "error": "preview_failed"})));
    let (s, b) = call(&ctx, http::Method::POST, "/api/curtailment/recalibrate?from=2026-05-20&to=2026-06-29").await;
    assert_eq!((s, b), (500, json!({"ok": false, "error": "recalibrate_failed"})));
    let ev: Vec<String> = ctx.events.recent(100).iter().map(|e| e.event.clone()).collect();
    assert!(ev.iter().any(|e| e == "curtail_preview_error"), "{ev:?}");
    assert!(ev.iter().any(|e| e == "curtail_recalibrate_error"), "{ev:?}");
    // Ein Fehlschlag gibt die Einzelsperre frei: der nächste Anstoß läuft sofort wieder (und scheitert wieder).
    let svc = runner.service().unwrap();
    assert!(!svc.is_running());
    let again = tokio::time::timeout(
        Duration::from_secs(5),
        call(&ctx, http::Method::POST, "/api/curtailment/recalibrate?from=2026-05-20&to=2026-06-29"),
    )
    .await
    .expect("Sperre nach Fehler frei");
    assert_eq!(again, (500, json!({"ok": false, "error": "recalibrate_failed"})));
    // Unbekannter Befehl.
    assert!(handle_command(&svc, &Command::new("x", json!({}), CommandOrigin::Internal("t"))).await.is_err());
    runner.stop().await;
}

/// Port `history_cache` (`dvhub-history`) als Monatsablage im Test.
struct PortCache(Arc<Cache>);

#[async_trait::async_trait]
impl dvhub_core::ports::HistoryCache for PortCache {
    fn available(&self) -> bool {
        true
    }
    async fn get(&self, prefix: &str) -> Result<HashMap<String, (String, Vec<u8>)>, String> {
        SectionCache::get(&*self.0, prefix).await.map_err(|e| e.to_string())
    }
    async fn put(&self, key: &str, fingerprint: &str, payload: Vec<u8>) -> Result<(), String> {
        SectionCache::put(&*self.0, key, fingerprint, payload).await.map_err(|e| e.to_string())
    }
}

/// S13-7 (Node `computeForRange({ from, to, sections, cache })`): Der Bus-Befehl `curtailment_compute` nimmt die
/// abgeschlossenen Monate der Historie und legt sie in der Monatsablage des Ports `history_cache` ab; das Ergebnis
/// ist dasselbe wie ohne Abschnitte. Rot davor: der Befehl las `sections` nicht, die Ablage blieb unbenutzt.
#[tokio::test]
async fn bus_befehl_nutzt_abschnitte_und_monatsablage_der_historie() {
    let ctx = test_ctx(cfg(24.2).lock().unwrap().clone());
    let cache = Arc::new(Cache::default());
    ctx.ports.history_cache.install(Arc::new(PortCache(Arc::clone(&cache))));
    let runner = Arc::new(CurtailmentServiceRunner::with_store(filled_store()));
    Arc::clone(&runner).start(ctx.clone()).await.unwrap();
    runner.service().unwrap().run_recalibration(window(), false).await.unwrap();
    let ask = |payload: Value| {
        let ctx = ctx.clone();
        async move {
            ctx.bus
                .call("curtailment", Command::new("curtailment_compute", payload, CommandOrigin::Internal("test")), Duration::from_secs(30))
                .await
                .unwrap()
        }
    };
    let plain = ask(json!({"from": "2026-05-20T00:00:00Z", "to": "2026-06-29T00:00:00Z"})).await;
    assert_eq!(plain["ok"], true, "{plain}");
    assert_eq!(*cache.puts.lock().unwrap(), 0, "ohne Abschnitte keine Ablage");
    let sections = json!([
        {"startUtc": "2026-05-20T00:00:00Z", "endUtc": "2026-06-01T00:00:00Z", "dataFp": "a"},
        {"startUtc": "2026-06-01T00:00:00Z", "endUtc": "2026-06-15T00:00:00Z", "dataFp": "b"}
    ]);
    let r = ask(json!({"from": "2026-05-20T00:00:00Z", "to": "2026-06-29T00:00:00Z", "sections": sections})).await;
    assert_eq!(r, plain, "Monate einzeln gerechnet und addiert = ganzes Fenster");
    assert_eq!(*cache.puts.lock().unwrap(), 2, "beide Monate abgelegt");
    let r = ask(json!({"from": "2026-05-20T00:00:00Z", "to": "2026-06-29T00:00:00Z", "sections": sections})).await;
    assert_eq!(r, plain);
    assert_eq!(*cache.puts.lock().unwrap(), 2, "zweiter Aufruf kommt aus der Ablage");
    runner.stop().await;
}
