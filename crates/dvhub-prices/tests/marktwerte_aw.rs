//! Anzulegende Werte (BNetzA/dvhub.online) und Marktwerte Solar: Golden-Vektoren (Node 84694cce) und H-Spuren nach
//! `applicable-values-central.test.js` / `market-values-netztransparenz.test.js` (echte BNetzA-Dateien aus
//! `testdata/prices/fixtures/eeg-applicable-values`, sonst nachgebaute Antworten; nichts geht ins Netz).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;

use async_trait::async_trait;
use dvhub_core::{EventLog, Severity};
use dvhub_prices::applicable_values::*;
use dvhub_prices::fetch::{FetchError, Response, ScriptedFetch};
use dvhub_prices::js::{date_parse, iso};
use dvhub_prices::market_values::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use support::{Got, arg, ok, opt, replay};

const AW: &str = "bundesnetzagentur-applicable-values.js";
const EXPECTED_SHA256: &str = "1bfc9326cee946dbc15294949d225635a349837f2c9048516f7d32a732fe5cc4";
const EXPECTED_CHECKSUM: &str = "sha256:54f63ec6dc7e2c581833deec5ca79273b28a354641cbfda63feb401900ccd517";

fn fixtures() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/prices/fixtures/eeg-applicable-values"))
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixtures().join(name)).unwrap()
}

fn expected() -> Value {
    serde_json::from_slice(&fixture("expected.json")).unwrap()
}

// ── Golden-Vektoren ──────────────────────────────────────────────────────────

#[test]
fn reine_funktionen_wie_node() {
    replay(AW, "applicableValueChecksum", 3, |v| ok(json!(applicable_value_checksum(arg(v, 0).unwrap_or(&Value::Null)))));
    replay(AW, "applicableValuesNeeded", 6, |v| ok(json!(applicable_values_needed(arg(v, 0).unwrap_or(&Value::Null)))));
    replay(AW, "extractBundesnetzagenturApplicableValuePublicationLinks", 2, |v| {
        ok(json!(extract_publication_links(
            arg(v, 0).and_then(Value::as_str).unwrap_or(""),
            opt(arg(v, 1), "baseUrl").and_then(Value::as_str)
        )))
    });
    replay(AW, "isEvaluatedPublication", 14, |v| ok(json!(is_evaluated_publication(arg(v, 0).and_then(Value::as_str).unwrap_or("")))));
    replay(AW, "isRoundedFullFeedLabel", 4, |v| ok(json!(is_rounded_full_feed_label(arg(v, 0).and_then(Value::as_str).unwrap_or("")))));
    replay(AW, "publicationPeriodEnd", 11, |v| {
        ok(publication_period_end(arg(v, 0).and_then(Value::as_str).unwrap_or(""))
            .map_or(Value::Null, |(year, month)| json!({ "year": year, "month": month })))
    });
    replay(AW, "selectApplicableValueCtKwh", 11, |v| {
        let o = arg(v, 1);
        ok(dvhub_prices::js::jopt(select_applicable_value_ct_kwh(
            arg(v, 0).unwrap_or(&Value::Null),
            opt(o, "commissionedAt"),
            opt(o, "kwp"),
            opt(o, "feedType").and_then(Value::as_str),
        )))
    });
    replay(AW, "parseBundesnetzagenturApplicableValueSheet", 5, |v| {
        let a = arg(v, 0);
        let s = |k: &str| opt(a, k).and_then(Value::as_str).unwrap_or("").to_string();
        ok(parse_bundesnetzagentur_applicable_value_sheet(&s("sharedStringsXml"), &s("sheetXml")).to_json())
    });
    // Der einzige Vektor ist gekürzt (`impure: truncated`); dieselbe Datei prüft die Paritätsspur mit dem Original.
    replay(AW, "parseBundesnetzagenturApplicableValueWorkbook", 0, |v| {
        let hex_str = arg(v, 0).and_then(|b| b.get("$bytes")).and_then(Value::as_str).unwrap_or("");
        match parse_bundesnetzagentur_applicable_value_workbook(&hex::decode(hex_str).unwrap()) {
            Ok(t) => ok(t.to_json()),
            Err(e) => Some(Got::Throws(e)),
        }
    });
}

/// Rückrufe des Vektors als Abrufschicht: Antwort je Adresse aus `ext` (abgelehnt = Netzfehler mit Node-Text).
fn fetch_from_ext(v: &dvhub_vectors::Vector) -> Arc<ScriptedFetch> {
    let calls: Vec<(String, Value)> = v
        .ext
        .iter()
        .filter_map(|e| match e {
            dvhub_vectors::Ext::Callback { args, outcome: dvhub_vectors::Outcome::Returns(r), .. } => {
                Some((args.first()?.as_str()?.to_string(), r.clone()))
            }
            _ => None,
        })
        .collect();
    Arc::new(ScriptedFetch::new(move |req, _| {
        let (_, r) = calls.iter().find(|(u, _)| *u == req.url).unwrap_or_else(|| panic!("unerwartet {}", req.url));
        match r.pointer("/$promise/rejected/$error/message").and_then(Value::as_str) {
            Some(m) => Err(FetchError::Network(m.to_string())),
            None => panic!("nur abgelehnte Rückrufe aufgezeichnet: {r}"),
        }
    }))
}

#[tokio::test]
async fn marktwert_beide_quellen_weg_wirft_den_energy_charts_fehler() {
    let list = support::load("energy-charts-market-values.js", "fetchSolarMarketValues");
    assert_eq!(list.len(), 1);
    for v in &list {
        let f = fetch_from_ext(v);
        let r =
            fetch_solar_market_values(f.as_ref(), f.as_ref(), opt(arg(v, 0), "year"), None, date_parse("2026-12-08T12:00:00Z").unwrap())
                .await;
        // Node-Test: die Attrappe wirft `new Error('ENOTFOUND')` (Meldung = Code). Rusts Abruf meldet einen Netzfehler
        // wie undici (`TypeError: fetch failed`, Code nur in `cause`) – die Meldung ist dann „fetch failed“.
        match &v.outcome {
            dvhub_vectors::Outcome::Throws(t) => assert_eq!(t.pointer("/$error/message").and_then(Value::as_str), Some("ENOTFOUND")),
            o => panic!("{o:?}"),
        }
        assert_eq!(r.unwrap_err(), "fetch failed");
    }
}

/// Echter Netzfehler: Node `globalThis.fetch` lehnt mit `TypeError('fetch failed')` ab, `markSolarMarketValueAttempt`
/// und der Rückgabefehler tragen diese Meldung (nicht `EAI_AGAIN`). Vorrang: der Energy-Charts-Fehler vor dem der
/// Netztransparenz; Zeitlimit wie `AbortSignal.timeout`.
#[tokio::test]
async fn marktwert_netzfehler_meldung_wie_node() {
    let now = date_parse("2026-12-08T12:00:00Z").unwrap();
    let y = json!(2025);
    let all = |e: FetchError| Arc::new(ScriptedFetch::new(move |_, _| Err(e.clone())));
    let f = all(FetchError::Network("EAI_AGAIN".into()));
    assert_eq!(fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&y), None, now).await.unwrap_err(), "fetch failed");
    let f = all(FetchError::Timeout);
    assert_eq!(
        fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&y), None, now).await.unwrap_err(),
        "The operation was aborted due to timeout"
    );
    // Netztransparenz HTTP 500, Energy-Charts ohne Netz → Energy-Charts-Fehler
    let f = Arc::new(ScriptedFetch::new(|req, _| {
        if req.url == NETZTRANSPARENZ_MARKET_VALUES_URL {
            Ok(Response::json(500, &json!({})))
        } else {
            Err(FetchError::Network("EAI_AGAIN".into()))
        }
    }));
    assert_eq!(fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&y), None, now).await.unwrap_err(), "fetch failed");
    // Netztransparenz ohne Netz, Energy-Charts HTTP 503 → Energy-Charts-Fehler mit URL
    let f = Arc::new(ScriptedFetch::new(|req, _| {
        if req.url == NETZTRANSPARENZ_MARKET_VALUES_URL {
            Err(FetchError::Network("EAI_AGAIN".into()))
        } else {
            Ok(Response::json(503, &json!({})))
        }
    }));
    let e = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&y), None, now).await.unwrap_err();
    assert!(e.starts_with("Energy Charts market value request failed: HTTP 503 for "), "{e}");
}

// ── Parität mit dem Server (echte Dateien) ───────────────────────────────────

fn bnetza_fetch(files: Vec<String>) -> Arc<ScriptedFetch> {
    let html: String = files.iter().map(|f| format!("<a href=\"/DE/x/_DL/{f}?__blob=publicationFile&amp;v=1\">{f}</a>\n")).collect();
    Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url == BUNDESNETZAGENTUR_ARCHIVE_URL {
            assert_eq!(req.header_value("accept"), Some("text/html,application/xhtml+xml"));
            return Ok(Response::new(200, html.clone()));
        }
        let name = reqwest::Url::parse(&req.url).unwrap().path().rsplit('/').next().unwrap().to_string();
        Ok(Response::new(200, fixture(&name)))
    }))
}

#[tokio::test]
async fn paritaet_echte_bnetza_dateien_gleiche_pruefsumme_wie_der_server() {
    let exp = expected();
    assert_eq!(hex::encode(Sha256::digest(fixture("expected.json"))), EXPECTED_SHA256);
    for (name, hash) in exp["fixtures"].as_object().unwrap() {
        assert_eq!(hex::encode(Sha256::digest(fixture(name))), hash.as_str().unwrap(), "{name}");
    }
    let links = extract_publication_links(&String::from_utf8(fixture("archive.html")).unwrap(), None);
    assert_eq!(json!(links), exp["archiveLinks"]);
    assert_eq!(links.len(), 7, "von 35 Links nur die 7 auswertbaren");
    assert!(links.iter().all(|l| !l.to_lowercase().contains("wind")));
    let order: Vec<String> = serde_json::from_value(exp["publicationOrder"].clone()).unwrap();
    let parsed = fetch_bundesnetzagentur_reference_data(bnetza_fetch(order).as_ref(), None).await.unwrap();
    assert_eq!(parsed["applicableValueTiersByMonth"], exp["applicableValueTiersByMonth"]);
    assert_eq!(parsed["fullFeedApplicableValueTiersByMonth"], exp["fullFeedApplicableValueTiersByMonth"]);
    assert_eq!(applicable_value_checksum(&parsed), EXPECTED_CHECKSUM);
    assert_eq!(parsed["checksum"], EXPECTED_CHECKSUM);
    assert_eq!(parsed["via"], "bundesnetzagentur");
    let empty = parse_bundesnetzagentur_applicable_value_workbook(&fixture("DegressionsVergSaetzeAugbisOkt22EEGNovelle.xlsx")).unwrap();
    assert_eq!(empty.to_json(), json!({ "applicableValueTiersByMonth": {}, "fullFeedApplicableValueTiersByMonth": {} }));
}

// ── dvhub.online ─────────────────────────────────────────────────────────────

const BASE: &str = "https://dvhub.online";

fn flip(m: &Value) -> Value {
    Value::Object(
        m.as_object()
            .unwrap()
            .iter()
            .map(|(k, tiers)| {
                (
                    k.clone(),
                    Value::Array(
                        tiers.as_array().unwrap().iter().map(|t| json!({ "ctKwh": t["ctKwh"], "upToKwp": t["upToKwp"] })).collect(),
                    ),
                )
            })
            .collect(),
    )
}

fn central_body() -> Value {
    let e = expected();
    json!({
        "schemaVersion": 1, "source": "bundesnetzagentur", "archiveUrl": BUNDESNETZAGENTUR_ARCHIVE_URL,
        "publications": e["publicationOrder"].as_array().unwrap().iter()
            .map(|f| format!("https://www.bundesnetzagentur.de/DE/x/_DL/{}?__blob=publicationFile&v=1", f.as_str().unwrap())).collect::<Vec<_>>(),
        "applicableValueTiersByMonth": flip(&e["applicableValueTiersByMonth"]),
        "fullFeedApplicableValueTiersByMonth": flip(&e["fullFeedApplicableValueTiersByMonth"]),
        "months": { "first": "2022-07", "last": "2026-12", "count": 54, "fullFeedCount": 54 },
        "updatedAt": "2026-11-19T05:40:00.000Z", "publishedAt": "2026-11-19T05:40:00.000Z",
        "checksum": EXPECTED_CHECKSUM, "lastCheck": { "at": "2026-11-19T05:40:00.000Z", "ok": true },
    })
}

#[derive(Clone)]
enum Central {
    Body(Value),
    Status(u16),
    Throws(&'static str),
}

fn central_fetch(c: Central) -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(move |_, _| match &c {
        Central::Body(b) => Ok(Response::json(200, b)),
        Central::Status(s) => Ok(Response::json(*s, &json!({}))),
        Central::Throws(m) => Err(FetchError::Network((*m).into())),
    }))
}

#[tokio::test]
async fn dvhub_online_pruefsumme_stimmt_format_wie_der_cache() {
    assert_eq!(CENTRAL_APPLICABLE_VALUES_PATH, "/v1/pv/eeg-applicable-values");
    let f = central_fetch(Central::Body(central_body()));
    let d = fetch_central_reference_data(f.as_ref(), &format!("{BASE}/")).await.unwrap();
    assert_eq!(f.calls()[0].url, "https://dvhub.online/v1/pv/eeg-applicable-values");
    assert_eq!(f.calls()[0].header_value("accept"), Some("application/json"));
    assert_eq!(d["via"], "dvhub_online");
    assert_eq!(d["updatedAt"], "2026-11-19T05:40:00.000Z");
    assert_eq!(d["checksum"], EXPECTED_CHECKSUM);
    assert_eq!(d["publications"].as_array().unwrap().len(), 2);
    let e = expected();
    assert_eq!(d["applicableValueTiersByMonth"], e["applicableValueTiersByMonth"]);
    assert_eq!(d["fullFeedApplicableValueTiersByMonth"], e["fullFeedApplicableValueTiersByMonth"]);
}

#[tokio::test]
async fn dvhub_online_falsche_oder_fehlende_pruefsumme_leer_oder_http_fehler_abgelehnt() {
    let mut tampered = central_body();
    tampered["applicableValueTiersByMonth"]["2026-01"][0]["ctKwh"] = json!(9.26);
    let err = |c| async move { fetch_central_reference_data(central_fetch(c).as_ref(), BASE).await.unwrap_err() };
    assert!(err(Central::Body(tampered)).await.contains("Prüfsumme stimmt nicht"));
    let mut no_sum = central_body();
    no_sum.as_object_mut().unwrap().remove("checksum");
    assert_eq!(err(Central::Body(no_sum)).await, "dvhub.online: Prüfsumme fehlt");
    let mut empty = central_body();
    empty["applicableValueTiersByMonth"] = json!({});
    empty["fullFeedApplicableValueTiersByMonth"] = json!({});
    empty["checksum"] = json!(applicable_value_checksum(&empty));
    assert_eq!(err(Central::Body(empty)).await, "dvhub.online: keine Werte");
    assert_eq!(err(Central::Status(503)).await, "dvhub.online applicable values request failed: HTTP 503");
}

// ── Dienst (Prüfstand wie `rig()` in Node) ───────────────────────────────────

type DirectFn = Arc<dyn Fn() -> Result<Value, String> + Send + Sync>;

struct Sources {
    central: Mutex<Central>,
    direct: Mutex<DirectFn>,
    central_calls: AtomicUsize,
    direct_calls: AtomicUsize,
}

#[async_trait]
impl ReferenceSources for Sources {
    async fn direct(&self) -> Result<Value, String> {
        self.direct_calls.fetch_add(1, Ordering::SeqCst);
        let f = self.direct.lock().unwrap().clone();
        f()
    }
    async fn central(&self, base_url: &str) -> Result<Value, String> {
        self.central_calls.fetch_add(1, Ordering::SeqCst);
        let c = self.central.lock().unwrap().clone();
        fetch_central_reference_data(central_fetch(c).as_ref(), base_url).await
    }
}

fn direct_data() -> Value {
    let e = expected();
    json!({
        "source": "bundesnetzagentur", "publications": ["https://www.bundesnetzagentur.de/direkt.xlsx"],
        "applicableValueTiersByMonth": e["applicableValueTiersByMonth"], "fullFeedApplicableValueTiersByMonth": e["fullFeedApplicableValueTiersByMonth"],
    })
}

fn direct_data_with(months: &[&str]) -> Value {
    let mut d = direct_data();
    for m in months {
        d["applicableValueTiersByMonth"][*m] = d["applicableValueTiersByMonth"]["2026-12"].clone();
        d["fullFeedApplicableValueTiersByMonth"][*m] = d["fullFeedApplicableValueTiersByMonth"]["2026-12"].clone();
    }
    d
}

fn legacy_cache(updated_at: &str) -> Value {
    let mut d = direct_data();
    d["updatedAt"] = json!(updated_at);
    d["publications"] = json!(["x"]);
    d
}

fn plants() -> Value {
    json!([{ "kwp": 29.7, "commissionedAt": "2026-01-15" }])
}

struct Rig {
    svc: Arc<ApplicableValueService>,
    src: Arc<Sources>,
    now: Arc<AtomicI64>,
    source: Arc<Mutex<Value>>,
    plants: Arc<Mutex<Value>>,
    events: EventLog,
    file: PathBuf,
}

impl Rig {
    fn new(central: Central, direct: DirectFn, cache: Option<Value>, source: &str, pl: Value) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("dvhub-p14-aw-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(CACHE_FILE);
        if let Some(c) = cache {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, c.to_string()).unwrap();
        }
        let now = Arc::new(AtomicI64::new(date_parse("2026-11-19T12:00:00.000Z").unwrap()));
        let source = Arc::new(Mutex::new(json!(source)));
        let plants = Arc::new(Mutex::new(pl));
        let (s1, p1, p2) = (source.clone(), plants.clone(), plants.clone());
        let cfg = ApplicableValueConfig {
            get_source: Arc::new(move || s1.lock().unwrap().clone()),
            get_central_base_url: Arc::new(|| Some(BASE.to_string())),
            is_needed: Arc::new(move || applicable_values_needed(&json!({ "userEnergyPricing": { "pvPlants": *p1.lock().unwrap() } }))),
            get_pv_plants: Arc::new(move || p2.lock().unwrap().clone()),
        };
        let src = Arc::new(Sources {
            central: Mutex::new(central),
            direct: Mutex::new(direct),
            central_calls: AtomicUsize::new(0),
            direct_calls: AtomicUsize::new(0),
        });
        let n2 = now.clone();
        let events = EventLog::new(200);
        let svc = Arc::new(ApplicableValueService::new(
            Some(file.clone()),
            cfg,
            src.clone(),
            Arc::new(move || n2.load(Ordering::SeqCst)),
            Some(events.clone()),
        ));
        Self { svc, src, now, source, plants, events, file }
    }
    fn std() -> Self {
        Self::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data())), None, "dvhub", plants())
    }
    fn advance(&self, ms: i64) {
        self.now.fetch_add(ms, Ordering::SeqCst);
    }
    fn central_calls(&self) -> usize {
        self.src.central_calls.load(Ordering::SeqCst)
    }
    fn direct_calls(&self) -> usize {
        self.src.direct_calls.load(Ordering::SeqCst)
    }
    fn events(&self) -> Vec<String> {
        self.events
            .recent(200)
            .iter()
            .map(|e| {
                let lvl = match e.severity {
                    Severity::Info => "info",
                    Severity::Warn => "warn",
                    Severity::Error => "error",
                    _ => "?",
                };
                format!("{}:{lvl}", e.event)
            })
            .collect()
    }
    fn saved(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(&self.file).unwrap()).unwrap()
    }
    fn aw(&self, commissioned: &str, kwp: f64, feed: Option<&str>) -> Option<f64> {
        self.svc.get_applicable_value_summary(None, Some(&plants())).get_applicable_value_ct_kwh(
            Some(&json!(commissioned)),
            Some(&json!(kwp)),
            feed,
        )
    }
}

fn fail(msg: &'static str) -> DirectFn {
    Arc::new(move || Err(msg.to_string()))
}

#[tokio::test]
async fn quelle_dvhub_holt_zentral_stand_und_pruefsumme_im_cache() {
    let r = Rig::std();
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (1, 0));
    let st = r.svc.get_status();
    assert_eq!(st["via"], "dvhub_online");
    assert_eq!(st["updatedAt"], "2026-11-19T05:40:00.000Z");
    assert_eq!(st["checksum"], EXPECTED_CHECKSUM);
    assert_eq!(st["months"], json!({ "first": "2022-07", "last": "2026-12", "count": 54, "fullFeedCount": 54 }));
    assert_eq!(st["lastAttemptOk"], true);
    let p = r.saved();
    assert_eq!(p["via"], "dvhub_online");
    assert_eq!(p["checksum"], EXPECTED_CHECKSUM);
    assert_eq!(p["refreshState"]["lastAttemptSource"], "dvhub");
    // 29,7 kWp, IBN 01/2026: (10 × 8,26 + 19,7 × 7,20) / 29,7 = 7,557 → 7,56 ct/kWh
    assert_eq!(r.aw("2026-01-15", 29.7, None), Some(7.56));
    assert_eq!(r.events(), ["applicable_value_refresh_ok:info"]);
    // Summary ohne Anlage für das Jahr: erste Stufe je Monat
    let s = r.svc.get_applicable_value_summary(Some(&json!(2026)), Some(&json!([])));
    assert_eq!(s.applicable_value_ct_kwh_by_month.len(), 12);
}

#[tokio::test]
async fn quelle_direkt_kein_kontakt_zu_dvhub_online() {
    let r = Rig::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data())), None, "public", plants());
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (0, 1));
    assert_eq!(r.svc.get_status()["via"], "bundesnetzagentur");
    assert_eq!(r.svc.get_status()["checksum"], EXPECTED_CHECKSUM);
}

#[tokio::test]
async fn rueckfall_dvhub_online_nicht_erreichbar_direkt_mit_warnung() {
    for c in [Central::Status(503), Central::Throws("getaddrinfo ENOTFOUND dvhub.online")] {
        let r = Rig::new(c, Arc::new(|| Ok(direct_data())), None, "dvhub", plants());
        r.svc.tick(None).await;
        assert_eq!((r.central_calls(), r.direct_calls()), (1, 1));
        assert_eq!(r.svc.get_status()["via"], "bundesnetzagentur");
        assert_eq!(r.events(), ["applicable_value_central_fallback:warn", "applicable_value_refresh_ok:info"]);
    }
}

#[tokio::test]
async fn pruefsumme_falsch_rueckfall_scheitert_auch_bnetza_bleibt_der_cache() {
    let mut tampered = central_body();
    tampered["fullFeedApplicableValueTiersByMonth"]["2025-05"][0]["ctKwh"] = json!(14);
    let old = legacy_cache("2026-11-01T08:00:00.000Z");
    let r = Rig::new(Central::Body(tampered.clone()), Arc::new(|| Ok(direct_data())), Some(old.clone()), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 1);
    assert_eq!(r.svc.get_status()["via"], "bundesnetzagentur");
    assert_ne!(r.aw("2025-05-01", 5.0, Some("full")), Some(14.0));
    assert!(r.events.recent(10)[0].details["error"].as_str().unwrap().contains("Prüfsumme"));

    let r2 = Rig::new(Central::Body(tampered), fail("Bundesnetzagentur archive request failed: HTTP 404"), Some(old), "dvhub", plants());
    let before: Value = r2.saved();
    r2.svc.tick(None).await;
    let after = r2.saved();
    assert_eq!(after["applicableValueTiersByMonth"], before["applicableValueTiersByMonth"]);
    assert_eq!(after["updatedAt"], "2026-11-01T08:00:00.000Z");
    assert_eq!(r2.aw("2025-05-01", 5.0, Some("full")), Some(13.0));
    assert_eq!(r2.events(), ["applicable_value_central_fallback:warn", "applicable_value_refresh_stale:warn"]);
}

fn shorter_central() -> Central {
    let mut b = central_body();
    b["applicableValueTiersByMonth"].as_object_mut().unwrap().remove("2026-12");
    b["fullFeedApplicableValueTiersByMonth"].as_object_mut().unwrap().remove("2026-12");
    b["checksum"] = json!(applicable_value_checksum(&b));
    Central::Body(b)
}

#[tokio::test]
async fn monate_verloren_cache_faellig_rueckfall_direkt() {
    let r = Rig::new(shorter_central(), Arc::new(|| Ok(direct_data())), Some(legacy_cache("2026-11-01T08:00:00.000Z")), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 1);
    let st = r.svc.get_status();
    assert_eq!(st["months"]["last"], "2026-12");
    assert_eq!(st["via"], "bundesnetzagentur");
    assert_eq!(st["lastSuccessAt"], "2026-11-19T12:00:00.000Z");
    assert_eq!(r.events(), ["applicable_value_central_fallback:warn", "applicable_value_refresh_ok:info"]);
    let e = r.events.recent(10)[0].details["error"].as_str().unwrap().to_string();
    assert!(e.contains("älterer Stand") && e.contains("2026-12"), "{e}");
}

#[tokio::test]
async fn monate_verloren_cache_frisch_cache_bleibt_wochenabruf_nicht_verschoben() {
    let r = Rig::new(shorter_central(), Arc::new(|| Ok(direct_data())), Some(legacy_cache("2026-11-17T12:00:00.000Z")), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 0);
    assert_eq!(r.svc.get_status()["months"]["last"], "2026-12");
    assert_eq!(r.svc.get_status()["lastSuccessAt"], "2026-11-17T12:00:00.000Z");
    assert_eq!(r.events(), ["applicable_value_refresh_stale:warn"]);
    for _ in 0..24 {
        r.advance(6 * 3_600_000);
        r.svc.tick(None).await;
    }
    assert!(r.direct_calls() >= 1, "Wochenabruf direkt bei der BNetzA");
    assert_eq!(r.svc.get_status()["via"], "bundesnetzagentur");
    assert!(date_parse(r.svc.get_status()["lastSuccessAt"].as_str().unwrap()).unwrap() > date_parse("2026-11-24T00:00:00.000Z").unwrap());
}

#[tokio::test]
async fn bedarf_nur_mit_pv_anlage() {
    let r = Rig::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data())), None, "dvhub", json!([]));
    r.svc.tick(None).await;
    r.svc.get_applicable_value_summary(Some(&json!(2026)), Some(&json!([])));
    tokio::task::yield_now().await;
    assert_eq!((r.central_calls(), r.direct_calls()), (0, 0));
    assert_eq!(r.svc.get_status()["needed"], false);
    *r.plants.lock().unwrap() = plants();
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 1);
}

#[tokio::test]
async fn auffrischung_woechentlich_und_nach_fehlschlag_6_h() {
    assert_eq!(APPLICABLE_VALUE_REFRESH_MS, 7 * 24 * 3_600_000);
    let r = Rig::std();
    r.svc.tick(None).await;
    r.advance(3 * 24 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 1);
    r.advance(4 * 24 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 2);

    assert_eq!(APPLICABLE_VALUE_RETRY_MS, 6 * 3_600_000);
    let r = Rig::new(Central::Status(503), fail("HTTP 404"), Some(legacy_cache("2026-11-01T08:00:00.000Z")), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 1);
    r.advance(3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 1);
    r.advance(5 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (2, 2));
}

#[tokio::test]
async fn bestandscache_zwei_tage_alt_einmal_zentral_kein_bnetza_rueckfall() {
    let r =
        Rig::new(Central::Status(503), Arc::new(|| Ok(direct_data())), Some(legacy_cache("2026-11-17T08:00:00.000Z")), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (1, 0));
    assert_eq!(r.events(), ["applicable_value_refresh_stale:warn"]);
    r.advance(30 * 60_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 1);
    r.advance(6 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 2);
}

#[tokio::test]
async fn quelle_umgestellt_sofort_neu_und_gleichzeitige_takte_ein_abruf() {
    let r = Rig::std();
    r.svc.tick(None).await;
    *r.source.lock().unwrap() = json!("public");
    r.advance(15 * 60_000);
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 1);
    assert_eq!(r.svc.get_status()["via"], "bundesnetzagentur");
    *r.source.lock().unwrap() = json!("dvhub");
    r.advance(15 * 60_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 2);
    assert_eq!(r.svc.get_status()["via"], "dvhub_online");

    let r = Rig::std();
    tokio::join!(r.svc.tick(None), r.svc.tick(None), r.svc.tick(None));
    assert_eq!(r.central_calls(), 1);
}

async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn neue_inbetriebnahme_nach_dem_letzten_monat_hoechstens_alle_6_h() {
    let r = Rig::std();
    r.svc.tick(None).await;
    let p = json!([{ "kwp": 8, "commissionedAt": "2027-02-10" }]);
    r.svc.get_applicable_value_summary(Some(&json!(2027)), Some(&p));
    settle().await;
    assert_eq!(r.central_calls(), 1, "eben erst geholt → Pause");
    r.advance(6 * 3_600_000);
    r.svc.get_applicable_value_summary(Some(&json!(2027)), Some(&p));
    settle().await;
    assert_eq!(r.central_calls(), 2);
    r.svc.get_applicable_value_summary(Some(&json!(2027)), Some(&p));
    settle().await;
    assert_eq!(r.central_calls(), 2);
    r.advance(7 * 3_600_000);
    r.svc.get_applicable_value_summary(Some(&json!(2021)), Some(&json!([{ "kwp": 5, "commissionedAt": "2021-04-01" }, plants()[0]])));
    settle().await;
    assert_eq!(r.central_calls(), 2, "ältere Jahre ohne Werte lösen nichts aus");
}

#[tokio::test]
async fn neue_inbetriebnahme_zentral_weg_rueckfall_direkt_trotz_frischem_cache() {
    let r =
        Rig::new(Central::Status(503), Arc::new(|| Ok(direct_data())), Some(legacy_cache("2026-11-19T00:00:00.000Z")), "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 0);
    r.advance(6 * 3_600_000);
    r.svc.get_applicable_value_summary(Some(&json!(2027)), Some(&json!([{ "kwp": 8, "commissionedAt": "2027-02-10" }])));
    settle().await;
    assert_eq!(r.direct_calls(), 1);
}

#[tokio::test]
async fn takt_erkennt_neue_inbetriebnahme_aus_der_konfig() {
    let r = Rig::std();
    r.svc.tick(None).await;
    *r.plants.lock().unwrap() = json!([plants()[0], { "kwp": 8, "commissionedAt": "2027-02-10" }]);
    r.advance(6 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.central_calls(), 2);
}

fn plants_2027() -> Value {
    json!([plants()[0], { "kwp": 8, "commissionedAt": "2027-02-10" }])
}

#[tokio::test]
async fn zentral_ohne_monat_der_anlage_direkt_nachsehen() {
    // BNetzA reicht weiter → ihr Stand gilt
    let r =
        Rig::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data_with(&["2027-01", "2027-02"]))), None, "dvhub", plants_2027());
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (1, 1));
    let s = r.saved();
    assert!(s["applicableValueTiersByMonth"].get("2027-02").is_some());
    assert!(s["fullFeedApplicableValueTiersByMonth"].get("2027-02").is_some());
    assert_eq!(s["via"], "bundesnetzagentur");
    assert_eq!(r.events().iter().filter(|e| e.starts_with("applicable_value_central_incomplete")).count(), 1);

    // BNetzA auch nicht → zentral bleibt; direkt höchstens einmal am Tag
    let r = Rig::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data())), None, "dvhub", plants_2027());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 1);
    assert_eq!(r.saved()["via"], "dvhub_online");
    r.advance(6 * 3_600_000);
    r.svc.tick(None).await;
    r.advance(6 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (3, 1));
    r.advance(13 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!((r.central_calls(), r.direct_calls()), (4, 2));

    // BNetzA scheitert → zentral bleibt, nur Warnung
    let r = Rig::new(Central::Body(central_body()), fail("HTTP 404"), None, "dvhub", plants_2027());
    r.svc.tick(None).await;
    let s = r.saved();
    assert_eq!(s["via"], "dvhub_online");
    assert_eq!(s["refreshState"]["lastAttemptOk"], true);
    assert!(r.events().contains(&"applicable_value_direct_completion_failed:warn".to_string()));
    assert!(!r.events().iter().any(|e| e.ends_with(":error")));

    // nur teilweise weiter (01/2027) → erweitert, direkt trotzdem nur einmal am Tag
    let r = Rig::new(Central::Body(central_body()), Arc::new(|| Ok(direct_data_with(&["2027-01"]))), None, "dvhub", plants_2027());
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 1);
    let last = |r: &Rig| r.saved()["applicableValueTiersByMonth"].as_object().unwrap().keys().max().cloned().unwrap();
    assert_eq!(last(&r), "2027-01");
    for _ in 0..3 {
        r.advance(6 * 3_600_000);
        r.svc.tick(None).await;
    }
    assert_eq!(r.direct_calls(), 1);
    assert_eq!(last(&r), "2027-01");
    r.advance(7 * 3_600_000);
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 2);

    // deckt alles ab → kein zusätzlicher Abruf
    let r = Rig::std();
    r.svc.tick(None).await;
    assert_eq!(r.direct_calls(), 0);
}

#[tokio::test]
async fn log_stufen_ohne_cache_error_mit_cache_warn() {
    let r = Rig::new(Central::Status(503), fail("HTTP 404"), None, "dvhub", plants());
    r.svc.tick(None).await;
    assert_eq!(r.events(), ["applicable_value_central_fallback:warn", "applicable_value_refresh_error:error"]);
    assert_eq!(r.svc.get_status()["lastAttemptOk"], false);
    let r2 = Rig::new(Central::Status(503), fail("HTTP 404"), Some(legacy_cache("2026-11-01T08:00:00.000Z")), "dvhub", plants());
    r2.svc.tick(None).await;
    assert_eq!(r2.events(), ["applicable_value_central_fallback:warn", "applicable_value_refresh_stale:warn"]);
    let r3 = Rig::new(Central::Status(503), fail("HTTP 404"), None, "public", plants());
    r3.svc.tick(None).await;
    assert_eq!(r3.events(), ["applicable_value_refresh_error:error"]);
    // Zugangsdaten in Fehlern werden geschwärzt
    let r4 = Rig::new(Central::Throws("https://user:pass@dvhub.online kaputt"), fail("x"), None, "dvhub", plants());
    r4.svc.tick(None).await;
    assert_eq!(r4.events.recent(5)[0].details["error"], "https://***@dvhub.online kaputt");
}

// ── Marktwerte ───────────────────────────────────────────────────────────────

const OFFICIAL_2026: [f64; 9] = [11.019, 7.717, 5.455, 1.317, 3.296, 6.19, 5.226, 6.359, 8.177];

fn nt_body(year: i64, solar: &[Option<f64>]) -> Value {
    let mut rows = vec!["Monat;Spotmarktpreis;MW Wind an Land;MW Wind auf See;MW Solar;MW".to_string()];
    for m in 0..12 {
        let ts = dvhub_prices::js::date_utc(year, m, 1, 0, 0, 0, 0);
        rows.push(match solar.get(m as usize).copied().flatten() {
            None => format!("{ts};;;;;"),
            Some(v) => format!("{ts};10.000;9.000;9.500;{v:.3};10.000"),
        });
    }
    json!({ "d": json!({ "chartData": rows.join("\r\n"), "LastUpdated": "2026-10-09T08:51:17+02:00" }).to_string() })
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Ok,
    Fail,
    Http500,
}

fn market_fetch(nt: Mode, ec: Mode, solar: Vec<Option<f64>>, central: Option<bool>) -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url.starts_with("https://dvhub.online/v1/pv/solar-market-values") {
            if central == Some(false) {
                return Err(FetchError::Network("ECONNREFUSED".into()));
            }
            let monthly: serde_json::Map<String, Value> =
                OFFICIAL_2026.iter().enumerate().map(|(i, v)| (format!("2026-{:02}", i + 1), json!(v))).collect();
            return Ok(Response::json(
                200,
                &json!({ "year": 2026, "monthlyCtKwhByMonth": monthly, "monthlySource": "netztransparenz", "annualCtKwh": null,
                         "annualCtKwhByYear": { "2024": 4.624, "2025": 4.508 }, "runningAnnualCtKwh": 5.301, "runningMonths": 9 }),
            ));
        }
        if req.url == NETZTRANSPARENZ_MARKET_VALUES_URL {
            assert_eq!(req.method, "POST");
            return match nt {
                Mode::Fail => Err(FetchError::Network("ECONNRESET".into())),
                Mode::Http500 => Ok(Response::json(500, &json!({}))),
                Mode::Ok => {
                    let body = req.body.clone().unwrap_or_default();
                    let y: i64 = body.split("'dateFrom':'").nth(1).unwrap()[..4].parse().unwrap();
                    Ok(Response::json(200, &nt_body(y, &solar)))
                }
            };
        }
        if ec != Mode::Ok {
            return Err(FetchError::Network("ENOTFOUND".into()));
        }
        if req.url.contains("month_cent_kwh_") {
            return Ok(Response::json(
                200,
                &json!([{ "name": [{ "de": "Spotmarktpreis" }], "xAxisValues": [1,2,3,4,5,6,7,8,9,10,11,12], "data": [1,2,3] },
                        { "name": [{ "de": "Marktwert Solar", "en": "Market value solar" }], "data": [11.019, 7.717, 5.455, 1.317, 3.163, 6.19, 5.226, 6.359] }]),
            ));
        }
        if req.url.contains("year_cent_kwh") {
            return Ok(Response::json(
                200,
                &json!([{ "name": [{ "de": "Jahresmarktwert Solar (JW Solar)" }], "xAxisValues": [2024, 2025], "data": [4.624, 4.508] }]),
            ));
        }
        Err(FetchError::Network(format!("unerwartete URL {}", req.url)))
    }))
}

fn official() -> Vec<Option<f64>> {
    OFFICIAL_2026.iter().map(|v| Some(*v)).collect()
}

fn now26() -> i64 {
    date_parse("2026-10-21T12:00:00Z").unwrap()
}

#[tokio::test]
async fn marktwerte_quellen_wie_node() {
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), None);
    let r = fetch_netztransparenz_solar_market_values(f.as_ref(), Some(&json!(2026))).await.unwrap();
    assert!(f.calls()[0].body.as_deref().unwrap().contains("'dateFrom':'2026-01-01T00:00:00'"));
    let m = &r["monthlyCtKwhByMonth"];
    assert_eq!(
        (m["2026-05"].clone(), m["2026-09"].clone(), m.get("2026-10").is_none(), m.as_object().unwrap().len()),
        (json!(3.296), json!(8.177), true, 9)
    );

    let r = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), None, now26()).await.unwrap();
    assert_eq!(r["monthlyCtKwhByMonth"]["2026-05"], 3.296, "amtlich gewinnt");
    assert_eq!(r["monthlySourceByMonth"]["2026-05"], "netztransparenz");
    assert_eq!(r["annualCtKwhByYear"]["2025"], 4.508);
    assert_eq!(r["official"], true);

    for nt in [Mode::Fail, Mode::Http500] {
        let f = market_fetch(nt, Mode::Ok, official(), None);
        let r = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), None, now26()).await.unwrap();
        assert_eq!(r["monthlyCtKwhByMonth"]["2026-05"], 3.163);
        assert_eq!(r["monthlySourceByMonth"]["2026-05"], "energy_charts");
        assert_eq!(r["official"], false);
    }
    let f = market_fetch(Mode::Ok, Mode::Fail, official(), None);
    let r = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), None, now26()).await.unwrap();
    assert_eq!(r["monthlyCtKwhByMonth"]["2026-09"], 8.177);
    assert_eq!(r["annualCtKwhByYear"], json!({}));
    let f = market_fetch(Mode::Fail, Mode::Fail, official(), None);
    assert!(fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), None, now26()).await.is_err());
    assert_eq!(
        fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!("x")), None, now26()).await.unwrap_err(),
        "year must be an integer"
    );
}

#[tokio::test]
async fn marktwerte_zentral_eine_anfrage_sonst_direkt() {
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), Some(true));
    let r = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), Some(BASE), now26()).await.unwrap();
    assert_eq!(f.calls().iter().map(|c| c.url.clone()).collect::<Vec<_>>(), [format!("{BASE}/v1/pv/solar-market-values?year=2026")]);
    assert_eq!(r["monthlyCtKwhByMonth"]["2026-09"], 8.177);
    assert_eq!(r["runningAnnualCtKwh"], 5.301);
    assert_eq!(r["annualCtKwhByYear"]["2025"], 4.508);
    assert_eq!(r["official"], true);
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), Some(false));
    let r = fetch_solar_market_values(f.as_ref(), f.as_ref(), Some(&json!(2026)), Some(BASE), now26()).await.unwrap();
    assert_eq!(r["monthlyCtKwhByMonth"]["2026-09"], 8.177);
    assert_eq!(r["runningAnnualCtKwh"], Value::Null);
}

/// Ablage-Attrappe wie `fakeStore` in Node.
#[derive(Default)]
struct FakeStore {
    rows: Mutex<Vec<(String, Value)>>,
    attempts: Mutex<Vec<(String, Value)>>,
}

impl FakeStore {
    fn row(&self, k: &str) -> Option<Value> {
        self.rows.lock().unwrap().iter().find(|(x, _)| x == k).map(|(_, v)| v.clone())
    }
    fn set(list: &Mutex<Vec<(String, Value)>>, k: String, v: Value) {
        let mut l = list.lock().unwrap();
        match l.iter_mut().find(|(x, _)| *x == k) {
            Some(e) => e.1 = v,
            None => l.push((k, v)),
        }
    }
    fn complete_year(year: i64, source: &str, status: &str) -> Self {
        let s = Self::default();
        for m in 1..=12 {
            Self::set(&s.rows, format!("monthly:{year}-{m:02}"), json!({ "ctKwh": 5, "source": source }));
        }
        Self::set(&s.rows, format!("annual:{year}"), json!({ "ctKwh": 4.508, "source": "energy_charts" }));
        Self::set(&s.attempts, year.to_string(), json!({ "lastAttemptAt": "2026-03-11T11:23:28Z", "status": status }));
        s
    }
}

#[async_trait]
impl MarketValueStore for FakeStore {
    async fn list_solar_market_values_for_year(&self, year: i64) -> Option<Value> {
        let mut summary = json!({ "monthlyCtKwhByMonth": {}, "annualCtKwhByYear": {} });
        for (k, v) in self.rows.lock().unwrap().iter() {
            let (scope, key) = k.split_once(':').unwrap();
            if scope == "monthly" && key.starts_with(&format!("{year}-")) {
                summary["monthlyCtKwhByMonth"][key] = v["ctKwh"].clone();
            }
            if scope == "annual" && key.parse::<i64>().unwrap() <= year {
                summary["annualCtKwhByYear"][key] = v["ctKwh"].clone();
            }
        }
        let n = summary["monthlyCtKwhByMonth"].as_object().unwrap().len();
        let attempt = self.attempts.lock().unwrap().iter().find(|(y, _)| *y == year.to_string()).map(|(_, a)| a.clone());
        let complete = n == 12 && summary["annualCtKwhByYear"].get(year.to_string()).is_some();
        let antwort = json!({ "hasAny": n > 0, "hasComplete": complete, "summary": summary,
                     "cooldownUntil": attempt.as_ref().and_then(|a| a.get("cooldownUntil")).cloned().unwrap_or(Value::Null), "attempt": attempt });
        tokio::task::yield_now().await; // die echte Datenbank gibt ab, nachdem sie gelesen hat: Aufrufer überholen sich
        Some(antwort)
    }
    async fn upsert_solar_market_value(&self, e: Value) {
        Self::set(
            &self.rows,
            format!("{}:{}", e["scope"].as_str().unwrap(), e["key"].as_str().unwrap()),
            json!({ "ctKwh": e["ctKwh"], "source": e["source"] }),
        );
    }
    async fn mark_solar_market_value_attempt(&self, e: Value) {
        Self::set(
            &self.attempts,
            e["year"].to_string(),
            json!({ "lastAttemptAt": e["attemptedAt"], "status": e["status"], "cooldownUntil": e["cooldownUntil"], "error": e["error"] }),
        );
    }
}

fn mv_service(f: Arc<ScriptedFetch>, store: Arc<FakeStore>, central: Option<&'static str>) -> MarketValueService {
    MarketValueService::new(f.clone(), f, Some(store), Arc::new(now26), Arc::new(move || central.map(str::to_string)))
}

#[tokio::test]
async fn marktwert_dienst_mit_ablage_wie_node() {
    // amtlich überschreibt den alten Mai-Wert
    let store = Arc::new(FakeStore::default());
    FakeStore::set(&store.rows, "monthly:2026-05".into(), json!({ "ctKwh": 3.163, "source": "energy_charts" }));
    FakeStore::set(&store.attempts, "2026".into(), json!({ "lastAttemptAt": "2026-10-20T02:00:00Z", "status": "ready" }));
    let svc = mv_service(market_fetch(Mode::Ok, Mode::Ok, official(), None), store.clone(), None);
    let s = svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.unwrap();
    assert_eq!(s["monthlyCtKwhByMonth"]["2026-09"], 8.177);
    assert_eq!(store.row("monthly:2026-05").unwrap(), json!({ "ctKwh": 3.296, "source": "netztransparenz" }));
    assert_eq!(store.attempts.lock().unwrap()[0].1["status"], "official");

    // abgeschlossenes Jahr nur von Energy-Charts: einmal amtlich nachholen, danach nicht mehr
    let store = Arc::new(FakeStore::complete_year(2025, "energy_charts", "ready"));
    let f = market_fetch(Mode::Ok, Mode::Ok, vec![Some(5.5); 12], None);
    let svc = mv_service(f.clone(), store.clone(), None);
    svc.get_solar_market_value_summary(Some(&json!(2025)), false).await.unwrap();
    assert_eq!(store.row("monthly:2025-06").unwrap()["source"], "netztransparenz");
    let n = f.calls().len();
    svc.get_solar_market_value_summary(Some(&json!(2025)), false).await.unwrap();
    assert_eq!(f.calls().len(), n, "amtlich vorhanden → keine weitere Anfrage");

    // Nachholen über den Hintergrund-Abgleich
    let store = Arc::new(FakeStore::complete_year(2024, "energy_charts", "ready"));
    let svc = mv_service(market_fetch(Mode::Ok, Mode::Ok, vec![Some(6.1); 12], None), store.clone(), None);
    let r = svc.backfill_missing_solar_market_values(&[json!(2024)], None, 0).await;
    assert_eq!(r["requestedYears"], json!([2024]));
    assert_eq!(store.row("monthly:2024-01").unwrap()["source"], "netztransparenz");

    // laufender Jahreswert von dvhub.online
    let store = Arc::new(FakeStore::default());
    let svc = mv_service(market_fetch(Mode::Ok, Mode::Ok, official(), Some(true)), store.clone(), Some(BASE));
    let s = svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.unwrap();
    assert_eq!(s["runningAnnualCtKwh"], 5.301);
    assert_eq!(store.row("running:2026").unwrap(), json!({ "ctKwh": 5.301, "source": "dvhub_online" }));

    // Fehlschlag: 6 h Pause, Rückgabe des gespeicherten Stands
    let store = Arc::new(FakeStore::default());
    let svc = mv_service(market_fetch(Mode::Fail, Mode::Fail, official(), None), store.clone(), None);
    assert_eq!(
        svc.get_solar_market_value_summary(Some(&json!(2023)), false).await.unwrap(),
        json!({ "monthlyCtKwhByMonth": {}, "annualCtKwhByYear": {} })
    );
    assert!(svc.get_solar_market_value_summary(Some(&json!(2023)), true).await.is_ok(), "Pause: kein Abruf, kein Fehler");
    let a = store.attempts.lock().unwrap()[0].1.clone();
    assert_eq!((a["status"].clone(), a["cooldownUntil"].clone()), (json!("error"), json!(iso(now26() + 6 * 3_600_000))));
}

#[tokio::test]
async fn marktwert_dienst_ohne_ablage_merkt_erfolg_nicht_fehler() {
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), None);
    let svc = MarketValueService::new(f.clone(), f.clone(), None, Arc::new(now26), Arc::new(|| None));
    svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.unwrap();
    let n = f.calls().len();
    svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.unwrap();
    assert_eq!(f.calls().len(), n);
    assert_eq!(
        svc.get_solar_market_value_summary(Some(&json!("x")), false).await.unwrap(),
        json!({ "monthlyCtKwhByMonth": {}, "annualCtKwhByYear": {} })
    );
    let f = market_fetch(Mode::Fail, Mode::Fail, official(), None);
    let svc = MarketValueService::new(f.clone(), f.clone(), None, Arc::new(now26), Arc::new(|| None));
    assert!(svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.is_err());
    let n = f.calls().len();
    assert!(svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.is_err());
    assert!(f.calls().len() > n, "Fehler wird nicht gemerkt");
}

/// Befund 16 P2: zwei gleichzeitige Abfragen desselben Jahres rufen nur einmal ab (der zweite sieht nach der Sperre den
/// gespeicherten Stand; Node teilt den laufenden Abruf je Jahr).
#[tokio::test]
async fn marktwert_gleichzeitige_abfragen_desselben_jahres_rufen_einmal_ab() {
    let store = Arc::new(FakeStore::default());
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), None);
    let svc = mv_service(f.clone(), store, None);
    svc.get_solar_market_value_summary(Some(&json!(2026)), false).await.unwrap();
    let einmal = f.calls().len();

    let store = Arc::new(FakeStore::default());
    let f = market_fetch(Mode::Ok, Mode::Ok, official(), None);
    let svc = mv_service(f.clone(), store, None);
    let jahr = json!(2026);
    let (a, b) =
        tokio::join!(svc.get_solar_market_value_summary(Some(&jahr), false), svc.get_solar_market_value_summary(Some(&jahr), false));
    assert_eq!(a.unwrap()["monthlyCtKwhByMonth"], b.unwrap()["monthlyCtKwhByMonth"]);
    assert_eq!(f.calls().len(), einmal, "kein zweiter Abruf");
}

/// O3-5 (A-P14-28): Ein abgeschlossenes, amtliches Jahr übernimmt eine Korrektur des Servers, geprüft alle 30 Tage. Fällt der
/// Server aus oder antwortet nur die Ersatzquelle oder unvollständig, bleibt der Stand, und die Box fragt am nächsten Tag
/// wieder (F2-6), nicht erst nach weiteren 30.
#[tokio::test]
async fn abgeschlossenes_jahr_uebernimmt_korrektur() {
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        Wrong,
        Down,
        Partial,
        Right,
    }
    let mode = Arc::new(Mutex::new(Server::Wrong));
    let m2 = mode.clone();
    let f = Arc::new(ScriptedFetch::new(move |req, _| {
        let mode = *m2.lock().unwrap();
        if !req.url.starts_with(BASE) || mode == Server::Down {
            return Err(FetchError::Network("weg".into()));
        }
        let june = if mode == Server::Wrong { 190.0 } else { 1.9 };
        let months = if mode == Server::Partial { 6 } else { 12 };
        let m: serde_json::Map<String, Value> =
            (1..=months).map(|i| (format!("2025-{i:02}"), json!(if i == 6 { june } else { 5.0 }))).collect();
        Ok(Response::json(200, &json!({"monthlyCtKwhByMonth": m, "annualCtKwhByYear": {"2025": 4.5}, "runningAnnualCtKwh": 4.4})))
    }));
    let now = Arc::new(AtomicI64::new(0));
    let n2 = now.clone();
    let store = Arc::new(FakeStore::default());
    let svc = MarketValueService::new(
        f.clone(),
        f.clone(),
        Some(store.clone()),
        Arc::new(move || n2.load(Ordering::SeqCst)),
        Arc::new(|| Some(BASE.to_string())),
    );
    // Tag, Zustand des Servers, erwarteter Juni-Wert, wird gefragt?
    for (day, server, june, asked) in [
        ("2026-01-10", Server::Wrong, 190.0, true),
        ("2026-01-11", Server::Right, 190.0, false),
        ("2026-02-08", Server::Right, 190.0, false),
        ("2026-02-10", Server::Down, 190.0, true),
        ("2026-02-10", Server::Right, 190.0, false),
        ("2026-02-11", Server::Partial, 190.0, true),
        ("2026-02-12", Server::Right, 1.9, true),
        ("2026-02-13", Server::Right, 1.9, false),
        ("2026-03-13", Server::Right, 1.9, false),
        ("2026-03-15", Server::Right, 1.9, true),
    ] {
        *mode.lock().unwrap() = server;
        now.store(date_parse(&format!("{day}T10:00:00Z")).unwrap(), Ordering::SeqCst);
        let n = f.calls().len();
        let s = svc.get_solar_market_value_summary(Some(&json!(2025)), true).await.unwrap();
        assert_eq!(s["monthlyCtKwhByMonth"]["2025-06"].as_f64(), Some(june), "{day}");
        assert_eq!(s["monthlyCtKwhByMonth"].as_object().unwrap().len(), 12, "{day}");
        assert_eq!(f.calls().len() > n, asked, "{day}: Abruf");
    }
}

/// Quellen für 2025: `central` = Antwort von dvhub.online (`None` = weg), `nt` = Monatswerte von netztransparenz.de. Energy-Charts
/// nennt für jeden Monat 7 und als Jahreswert 6 ct.
fn quellen_2025(central: Option<Value>, nt: Vec<Option<f64>>) -> Arc<ScriptedFetch> {
    Arc::new(ScriptedFetch::new(move |req, _| {
        if req.url.starts_with(BASE) {
            return central.as_ref().map(|c| Response::json(200, c)).ok_or_else(|| FetchError::Network("weg".into()));
        }
        if req.url == NETZTRANSPARENZ_MARKET_VALUES_URL {
            return Ok(Response::json(200, &nt_body(2025, &nt)));
        }
        let (name, x, data) = if req.url.contains("month_cent_kwh_") {
            ("Marktwert Solar", (1..=12).collect::<Vec<_>>(), vec![7.0; 12])
        } else {
            ("Jahresmarktwert Solar", vec![2024, 2025], vec![6.0; 2])
        };
        Ok(Response::json(200, &json!([{ "name": [{ "de": name }], "xAxisValues": x, "data": data }])))
    }))
}

/// Gespeichertes amtliches Jahr 2025 (Monate 5 ct, Jahr 4,508 ct), die Nachprüfung ist fällig.
async fn nachpruefung_2025(central: Option<Value>, nt: Vec<Option<f64>>) -> (Value, Arc<FakeStore>, EventLog) {
    let store = Arc::new(FakeStore::complete_year(2025, "netztransparenz", "official"));
    let events = EventLog::new(50);
    let svc = mv_service(quellen_2025(central, nt), store.clone(), Some(BASE)).with_events(events.clone());
    let s = svc.get_solar_market_value_summary(Some(&json!(2025)), true).await.unwrap();
    (s, store, events)
}

fn stand(store: &FakeStore) -> (Vec<f64>, f64) {
    let ct = |k: String| store.row(&k).unwrap()["ctKwh"].as_f64().unwrap();
    ((1..=12).map(|m| ct(format!("monthly:2025-{m:02}"))).collect(), ct("annual:2025".into()))
}

/// Gegenprüfung P2-1: Eine halbe amtliche Antwort, von Energy-Charts aufgefüllt, ersetzt kein amtlich vollständiges Jahr.
#[tokio::test]
async fn aufgefuellte_antwort_ersetzt_kein_amtliches_jahr() {
    for amtlich in [1usize, 11] {
        let nt = (0..12).map(|i| (i < amtlich).then_some(5.1)).collect();
        let (s, store, _) = nachpruefung_2025(None, nt).await;
        assert_eq!(stand(&store), (vec![5.0; 12], 4.508), "{amtlich} amtliche Monate");
        assert_eq!(s["monthlyCtKwhByMonth"]["2025-01"].as_f64(), Some(5.0));
        assert_eq!(s["annualCtKwhByYear"]["2025"].as_f64(), Some(4.508));
    }
}

/// Zwölf amtliche Monate gelten, der Jahreswert von Energy-Charts daneben nicht.
#[tokio::test]
async fn amtlicher_jahreswert_nur_durch_amtlichen() {
    let (s, store, _) = nachpruefung_2025(None, vec![Some(5.1); 12]).await;
    assert_eq!(stand(&store), (vec![5.1; 12], 4.508));
    assert_eq!(s["annualCtKwhByYear"]["2025"].as_f64(), Some(4.508), "auch in der Antwort");
    // Der Abruf eines anderen Jahres bringt Jahreswerte aller Jahre mit.
    let store = Arc::new(FakeStore::complete_year(2025, "netztransparenz", "official"));
    let svc = mv_service(quellen_2025(None, vec![]), store.clone(), Some(BASE));
    svc.get_solar_market_value_summary(Some(&json!(2026)), true).await.unwrap();
    assert_eq!(store.row("annual:2025").unwrap()["ctKwh"], json!(4.508));
    assert_eq!(store.row("annual:2024").unwrap()["ctKwh"].as_f64(), Some(6.0), "ohne amtlichen Stand wie bisher");
}

fn antwort_2025(juni: f64, jahr: f64) -> Option<Value> {
    let m: serde_json::Map<String, Value> = (1..=12).map(|i| (format!("2025-{i:02}"), json!(if i == 6 { juni } else { 5.1 }))).collect();
    Some(json!({"monthlyCtKwhByMonth": m, "annualCtKwhByYear": {"2025": jahr}}))
}

/// Eine amtliche Korrektur gilt, ein Ausreißer zunächst nicht: Er wird gemeldet, nur dieser eine Wert bleibt.
#[tokio::test]
async fn grobe_abweichung_wird_gemeldet_statt_uebernommen() {
    let (_, store, events) = nachpruefung_2025(antwort_2025(4.2, 4.6), vec![]).await;
    assert_eq!((stand(&store).0[5], stand(&store).1), (4.2, 4.6));
    assert!(events.recent(9).is_empty());
    for (juni, jahr, key) in [(50.0, 4.6, "2025-06"), (0.5, 4.6, "2025-06"), (5.1, 45.0, "2025"), (900.0, 4.6, "2025-06")] {
        let (s, store, events) = nachpruefung_2025(antwort_2025(juni, jahr), vec![]).await;
        let mut want = (vec![5.1; 12], 4.6);
        if key == "2025" {
            want.1 = 4.508
        } else {
            want.0[5] = 5.0
        }
        assert_eq!(stand(&store), want, "{juni}/{jahr}: die übrigen Werte gelten");
        assert_eq!(s["monthlyCtKwhByMonth"]["2025-06"].as_f64(), Some(want.0[5]), "auch in der Antwort");
        assert_eq!(s["annualCtKwhByYear"]["2025"].as_f64(), Some(want.1));
        let e = events.recent(9);
        assert_eq!(e.len(), 1, "{juni}/{jahr}");
        assert_eq!((e[0].event.as_str(), e[0].details["key"].as_str()), ("market_value_correction_rejected", Some(key)));
        assert!(matches!(e[0].severity, Severity::Warn));
    }
}

/// N-1: War der gespeicherte Wert falsch, gilt dieselbe amtliche Antwort ab der dritten Bestätigung an verschiedenen Tagen. Jeder
/// Abruf läuft in einem neuen Dienst (Neustart). Ein Ausfall dazwischen zählt nicht, ein anderer Wert beginnt von vorn, ein
/// unmöglicher gilt nie.
#[tokio::test]
async fn dreimal_bestaetigte_korrektur_gilt() {
    for (antworten, uebernommen_nach) in [
        (vec![Some(1.9); 4], Some(3)),
        (vec![Some(1.9), None, Some(1.9), Some(1.9)], Some(4)),
        (vec![Some(1.9), Some(1.7), Some(1.7), Some(1.7)], Some(4)),
        (vec![Some(1.9), Some(1.7), Some(1.9), Some(1.7), Some(1.9)], None),
        (vec![Some(900.0); 6], None),
    ] {
        let store = Arc::new(FakeStore::complete_year(2025, "netztransparenz", "official"));
        let events = EventLog::new(50);
        for (i, juni) in antworten.iter().enumerate() {
            let f = quellen_2025(juni.and_then(|j| antwort_2025(j, 4.6)), vec![]);
            let now = now26() + i as i64 * 31 * 86_400_000;
            let svc =
                MarketValueService::new(f.clone(), f, Some(store.clone()), Arc::new(move || now), Arc::new(|| Some(BASE.to_string())))
                    .with_events(events.clone());
            // Zweite Abfrage am selben Tag zählt nicht noch einmal.
            for _ in 0..2 {
                svc.get_solar_market_value_summary(Some(&json!(2025)), true).await.unwrap();
            }
            let want = if uebernommen_nach.is_some_and(|n| i + 1 >= n) { antworten[i].unwrap() } else { 5.0 };
            assert_eq!(stand(&store).0[5], want, "{antworten:?}, Abruf {}", i + 1);
        }
        let n = events.recent(50).iter().filter(|e| e.event == "market_value_correction_confirmed").count();
        assert_eq!(n, usize::from(uebernommen_nach.is_some()), "{antworten:?}: Meldung einmal");
    }
}
