//! Optimierer-Dienst (Teil 1): Bus-Ziel `optimizer` (`eos_forecast_push`), Port `EosReplan`, Plan →
//! Regeln über `plan_rules_replace` (`dvhub-kern`), Horizont-Hinweis für `/api/price/outlook`, Reserve-Zuordnung (A-P09-2).
#![allow(clippy::unwrap_used)]

use dvhub_core::bus::Envelope;
use dvhub_core::{Command, CommandError, CommandOrigin, Ctx, FakeClock, Paths, Service, Slice};
use dvhub_optimizer::eos_ohmrakel::{OhmDeviceInput, build_ohm_device_tasks, ohm_reserve_fields};
use dvhub_optimizer::optimizer::{HorizonHintProvider, OptimizerHandle, OptimizerService, publish_plan_rules};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const T0: i64 = 1_796_750_000_000; // 2026-12-08

fn ctx(cfg: Value) -> Ctx {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!("dvhub-p09-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(T0)), Paths::for_tests(dir))
}

async fn started(cfg: Value) -> (Ctx, Arc<OptimizerService>) {
    let c = ctx(cfg);
    let svc = Arc::new(OptimizerService::new());
    Arc::new(OptimizerHandle(svc.clone())).start(c.clone()).await.unwrap();
    (c, svc)
}

fn push(reason: &str) -> Command {
    // Genau so schickt `dvhub-prices` (`dvhub-prices`, `src/runtime.rs` `eos_push`).
    Command::new("eos_forecast_push", json!({"reason": reason, "date": "2026-12-09"}), CommandOrigin::Internal("prices"))
}

fn reasons(svc: &OptimizerService) -> Vec<String> {
    svc.state.replans.lock().unwrap().iter().map(|r| r.reason.clone()).collect()
}

#[tokio::test]
async fn forecast_push_bei_seltenem_takt_plant_neu() {
    // eosOptimizationIntervalSec 900 → EMS-Takt 3600 s (> 15 min): Neuplan.
    let (c, svc) = started(json!({"optimizer": {"eosOptimizationIntervalSec": 900}})).await;
    let r = c.bus.call("optimizer", push("dayahead"), Duration::from_secs(2)).await.unwrap();
    assert_eq!(r, json!({"ok": true, "replan": true}));
    assert_eq!(reasons(&svc), vec!["dayahead"]);
    let e = c.events.recent(5);
    assert!(e.iter().any(|x| x.event == "eos_replan_requested"), "{e:?}");
    assert_eq!(svc.state.last_push.lock().unwrap().as_ref().unwrap()["date"], json!("2026-12-09"));
}

#[tokio::test]
async fn forecast_push_bei_dichtem_takt_ohne_neuplan() {
    // eosEmsIntervalSec 600 (≤ 900): EOS rechnet ohnehin bald – kein Neuplan (Node `requestEosReplanIfSparse`).
    let (c, svc) = started(json!({"optimizer": {"eosEmsIntervalSec": 600}})).await;
    let r = c.bus.call("optimizer", push("tariff"), Duration::from_secs(2)).await.unwrap();
    assert_eq!(r, json!({"ok": true, "replan": false}));
    assert!(reasons(&svc).is_empty());
    // Standard (3600-s-Raster → EMS 300 s) ebenso.
    let (c, svc) = started(json!({})).await;
    let r = c.bus.call("optimizer", push("dayahead"), Duration::from_secs(2)).await.unwrap();
    assert_eq!(r["replan"], json!(false));
    assert!(reasons(&svc).is_empty());
}

#[tokio::test]
async fn send_ohne_antwort_wie_p14() {
    let (c, svc) = started(json!({"optimizer": {"eosEmsIntervalSec": 3600}})).await;
    c.bus.send("optimizer", push("dayahead")).await.unwrap();
    for _ in 0..50 {
        if !reasons(&svc).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(reasons(&svc), vec!["dayahead"]);
}

#[tokio::test]
async fn unbekannter_befehl() {
    let (c, _) = started(json!({})).await;
    let r = c.bus.call("optimizer", Command::new("gibts_nicht", json!({}), CommandOrigin::Internal("t")), Duration::from_secs(2)).await;
    assert_eq!(r, Err(CommandError::UnknownCommand("gibts_nicht".into())));
}

#[tokio::test]
async fn port_eos_replan_nach_dem_speichern() {
    let (c, svc) = started(json!({})).await;
    c.ports.eos_replan.get().request_replan("config");
    c.ports.eos_replan.get().request_replan("");
    assert_eq!(reasons(&svc), vec!["config", "unknown"]);
    assert_eq!(svc.state.kicks.load(std::sync::atomic::Ordering::Relaxed), 2);
}

/// Nachgebauter Regeltakt (`dvhub-kern`): nimmt `plan_rules_replace` an und merkt sich die Nutzlast.
fn fake_scheduler(c: &Ctx) -> Arc<std::sync::Mutex<Vec<Value>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut inbox = c.bus.register("scheduler", 4).unwrap();
    let s = seen.clone();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            assert_eq!(cmd.name, "plan_rules_replace");
            let n = cmd.payload["body"]["rules"].as_array().map_or(0, Vec::len);
            s.lock().unwrap().push(cmd.payload);
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"status": 200, "body": {"ok": true, "count": n}})));
            }
        }
    });
    seen
}

#[tokio::test]
async fn plan_als_regeln_an_den_regeltakt() {
    let c = ctx(json!({"schedule": {"timezone": "Europe/Berlin"}}));
    // Der Bediener hat den Slot 1775182500000 abgeschaltet; dazu eine Handregel.
    let w = c.state.writer(Slice::Schedule).unwrap();
    w.set(json!({"rules": [
        {"id": "opt-1775182500000-1", "source": "forecast_optimizer", "slotTs": 1775182500000_i64, "target": "gridSetpointW", "enabled": false},
        {"id": "hand", "source": "manual", "target": "gridSetpointW", "value": 0, "enabled": true},
    ]}));
    let seen = fake_scheduler(&c);
    let slots = vec![
        json!({"ts": 1775181600000_i64, "endTs": 1775182500000_i64, "powerW": 3000, "confidence": 0.85}),
        json!({"ts": 1775182500000_i64, "endTs": 1775183400000_i64, "powerW": -2000}),
        json!({"ts": 1775183400000_i64, "endTs": 1775184300000_i64, "lever": "dcExportMode", "chargeReserveW": 1234.4}),
    ];
    let r = publish_plan_rules(&c, &slots, "eos", Some(1775181000000.0)).await.unwrap();
    assert_eq!(r, json!({"ok": true, "count": 3}));
    let sent = seen.lock().unwrap()[0]["body"]["rules"].clone();
    let rules = sent.as_array().unwrap();
    assert_eq!(rules.len(), 3, "nur Plan-Regeln, die Handregel behält P02");
    assert_eq!(rules[1]["id"], json!("opt-1775182500000-1"));
    assert_eq!(rules[0]["start"], json!("04:00"));
    assert_eq!(rules[0]["end"], json!("04:15"));
    assert_eq!(rules[0]["planAt"], json!(1775181000000_i64));
    assert_eq!(rules[0]["enabled"], json!(true));
    // Seit `dvhub-kern` e4c4422 vererbt der Kern `enabled:false` selbst (unter seiner Sperre); dieser Crate schickt den Plan, wie er ist.
    assert_eq!(rules[1]["enabled"], json!(true), "Vererbung macht P02, nicht P09");
    assert_eq!(rules[2]["target"], json!("dcExportMode"));
    assert_eq!(rules[2]["chargeReserveW"], json!(1234));
    assert!(rules.iter().all(|r| r["source"] == json!("forecast_optimizer")));
}

#[tokio::test]
async fn ohne_regeltakt_ein_fehler() {
    let c = ctx(json!({}));
    let r = publish_plan_rules(&c, &[], "eos", None).await;
    assert_eq!(r, Err(CommandError::NoTarget("scheduler".into())));
}

#[test]
fn horizont_hinweis_aus_dem_ctx() {
    let cfg = json!({"optimizer": {"eosProxy": {"enabled": true}}, "priceOutlook": {"enabled": true}});
    let c = ctx(cfg);
    let p = HorizonHintProvider { ctx: c };
    let now = T0 as f64;
    // Prognose reicht 5 Tage: Hinweis mit 120 h (ohne Messungen: allgemeine Schätzung).
    let h = p.hint(Some(now + 5.0 * 24.0 * 3_600_000.0), now);
    assert_eq!(h["targetHours"], json!(120), "{h}");
    assert_eq!(h["measuredRuns"], json!(0));
    // Ohne Prognose kein Hinweis.
    assert_eq!(p.hint(None, now), Value::Null);
}

#[tokio::test]
async fn horizont_hinweis_steckt_im_port() {
    let (c, _svc) = started(json!({"optimizer": {"eosProxy": {"enabled": true}}, "priceOutlook": {"enabled": true}})).await;
    let now = T0 as f64;
    let h = c.ports.eos_horizon_hint.get().horizon_hint(Some(now + 5.0 * 24.0 * 3_600_000.0), now);
    assert_eq!(h["targetHours"], json!(120), "P14 liest den Hinweis über den Port: {h}");
}

// ── Reserve (A-P09-2, Zusatz gegenüber Node) ───────────────────────────────

fn battery() -> Value {
    json!({"device_id": "battery1", "capacity_wh": 77000, "max_charge_power_w": 24000, "min_soc_percentage": 5,
           "max_soc_percentage": 95, "charging_efficiency": 0.97, "discharging_efficiency": 0.97})
}

fn tasks_with(reserve: Option<serde_json::Map<String, Value>>) -> Value {
    let inverter = json!({"device_id": "inverter1", "max_power_w": 24000, "max_ac_charge_power_w": 24000, "battery_id": "battery1",
                          "dc_to_ac_efficiency": 0.95, "ac_to_dc_efficiency": 0.95});
    build_ohm_device_tasks(&OhmDeviceInput {
        batteries: &[battery()],
        inverters: &[inverter],
        vehicles: None,
        direct_marketing: Some(&json!(true)),
        export_limit_w: 0.0,
        reserve,
    })
}

fn battery_body(tasks: &Value) -> Value {
    tasks["tasks"].as_array().unwrap().iter().find(|t| t["section"] == json!("devices/batteries")).unwrap()["body"]["battery1"].clone()
}

#[test]
fn reserve_aus_ohne_felder_wie_node() {
    assert_eq!(ohm_reserve_fields(Some(&json!({"optimizer": {}})), &battery()), None);
    assert_eq!(ohm_reserve_fields(Some(&json!({"optimizer": {"eosReserveSocPct": null}})), &battery()), None);
    assert_eq!(ohm_reserve_fields(Some(&json!({"optimizer": {"eosReserveSocPct": "20"}})), &battery()), None, "Text ist keine Zahl");
    let body = battery_body(&tasks_with(None));
    assert!(body.get("reserve_soc_percentage").is_none());
    assert!(body.get("reserve_soc_time_windows").is_none());
}

#[test]
fn reserve_prozent_gerundet_und_in_den_grenzen() {
    let f = |pct: Value| ohm_reserve_fields(Some(&json!({"optimizer": {"eosReserveSocPct": pct}})), &battery()).unwrap();
    assert_eq!(f(json!(20.4))["reserve_soc_percentage"], json!(20));
    assert_eq!(f(json!(2))["reserve_soc_percentage"], json!(5), "unter min_soc → min_soc");
    assert_eq!(f(json!(99))["reserve_soc_percentage"], json!(95), "über max_soc → max_soc");
    assert!(f(json!(30)).get("reserve_soc_time_windows").is_none(), "ohne Fenster: OHM-Standard 06–22 Uhr");
}

#[test]
fn reserve_fenster_als_ohm_zeitfenster() {
    let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": [
        {"start": "06:00", "end": "22:00"},
        {"start": "22:30", "end": "05:15", "dayOfWeek": 5},
        {"start": "7:00", "end": "07:00"},
        {"start": "25:00", "end": "26:00"},
        {"start": "x"},
    ]}});
    let r = ohm_reserve_fields(Some(&cfg), &battery()).unwrap();
    assert_eq!(
        r["reserve_soc_time_windows"],
        json!({"windows": [
            {"start_time": "06:00", "end_time": "22:00"},
            {"start_time": "22:30", "end_time": "05:15", "day_of_week": 5},
            {"start_time": "07:00", "end_time": "07:00"},
        ]})
    );
    let body = battery_body(&tasks_with(Some(r)));
    assert_eq!(body["reserve_soc_percentage"], json!(30));
    assert_eq!(body["reserve_soc_time_windows"]["windows"].as_array().unwrap().len(), 3);
}

/// Eigener Prozentwert, Monat und Datum je Fenster gehen an OHM (`value`, `month`, `date`); der Wert wird wie der globale
/// gerundet und in [min_soc, max_soc] des Akkus gehalten. Was der Kern ablehnen würde, fällt als Fenster weg.
#[test]
fn reserve_fenster_mit_wert_monat_datum() {
    let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": [
        {"start": "00:00", "end": "00:00", "month": 1, "value": 40},
        {"start": "06:00", "end": "22:00", "month": 3, "value": 10.4, "dayOfWeek": 6},
        {"start": "00:00", "end": "00:00", "date": "2027-02-25", "value": 2},
        {"start": "00:00", "end": "00:00", "month": 12, "value": 99},
        {"start": "17:00", "end": "22:00"},
        {"start": "00:00", "end": "00:00", "month": 13},
        {"start": "00:00", "end": "00:00", "date": "2027-02-30"},
        {"start": "00:00", "end": "00:00", "value": "viel"},
    ]}});
    let r = ohm_reserve_fields(Some(&cfg), &battery()).unwrap();
    assert_eq!(
        r["reserve_soc_time_windows"],
        json!({"windows": [
            {"start_time": "00:00", "end_time": "00:00", "month": 1, "value": 40},
            {"start_time": "06:00", "end_time": "22:00", "day_of_week": 6, "month": 3, "value": 10},
            {"start_time": "00:00", "end_time": "00:00", "date": "2027-02-25", "value": 5},
            {"start_time": "00:00", "end_time": "00:00", "month": 12, "value": 95},
            {"start_time": "17:00", "end_time": "22:00"},
        ]})
    );
    // Der Kern nimmt die Fenster an.
    dvhub_optimizer::ohm_engine::resolve::ReserveIn::windows(Some(&r["reserve_soc_time_windows"])).unwrap();
}

/// Art der Reserve (`optimizer.eosReserveMode`) → `reserve_mode` des Akkus: weich (Vorgabe, auch ohne Feld) =
/// `planning_floor`, fest = kein Feld (OHM-Vorgabe `window`), Aufschlag auf die Last = `load_margin` (EOS #1761, A-P09-52).
#[test]
fn reserve_art_an_ohm() {
    let mode = |m: Option<&str>| {
        let mut cfg = json!({"optimizer": {"eosReserveSocPct": 30}});
        if let Some(m) = m {
            cfg["optimizer"]["eosReserveMode"] = json!(m);
        }
        ohm_reserve_fields(Some(&cfg), &battery()).unwrap().get("reserve_mode").cloned()
    };
    assert_eq!(mode(None), Some(json!("planning_floor")));
    assert_eq!(mode(Some("soft")), Some(json!("planning_floor")));
    assert_eq!(mode(Some("window")), None);
    assert_eq!(mode(Some("load_margin")), Some(json!("load_margin")));
    // Der Kern nimmt die Art an.
    let mut cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveMode": "load_margin"}});
    let body = battery_body(&tasks_with(ohm_reserve_fields(Some(&cfg), &battery())));
    assert_eq!(body["reserve_mode"], json!("load_margin"));
    cfg["optimizer"]["eosReserveMode"] = json!("window");
    assert!(battery_body(&tasks_with(ohm_reserve_fields(Some(&cfg), &battery()))).get("reserve_mode").is_none());
}

/// Ändert sich nur ein Fenster (Wert, Monat, Datum), ändert sich auch der Revisionsschlüssel des Solls: ein Plan gegen das
/// alte Ziel wird nicht mehr als aktuell bestätigt. Die Fenster selbst werden weiter nicht zurückgelesen.
#[test]
fn reserve_fenster_zaehlen_im_revisionsschluessel() {
    let with = |windows: Value| {
        let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": windows}});
        let t = tasks_with(ohm_reserve_fields(Some(&cfg), &battery()));
        dvhub_optimizer::eos_ohmrakel::ohm_revision_key(t["tasks"].as_array().unwrap())
    };
    let a = with(json!([{"start": "00:00", "end": "00:00", "month": 1, "value": 40}]));
    assert_eq!(a, with(json!([{"start": "00:00", "end": "00:00", "month": 1, "value": 40}])));
    assert_ne!(a, with(json!([{"start": "00:00", "end": "00:00", "month": 1, "value": 30}])), "Wert");
    assert_ne!(a, with(json!([{"start": "00:00", "end": "00:00", "month": 2, "value": 40}])), "Monat");
    assert_ne!(a, with(json!([{"start": "00:00", "end": "00:00", "date": "2027-01-05", "month": 1, "value": 40}])), "Datum");
}

// ── Routen (Teil 1) ─────────────────────────────────────────────────────────

async fn call(c: &Ctx, m: http::Method, path: &str) -> (http::StatusCode, Value) {
    let defs = dvhub_optimizer::routes(c);
    let def = defs.iter().find(|d| d.meta.method == m && d.meta.path.as_str() == path).unwrap_or_else(|| panic!("Route {path}"));
    let req = http::Request::builder().method(m).uri(path).body(axum::body::Body::empty()).unwrap();
    let r = def.handler.call(req, c.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn routen_wie_node_ohne_entfallene_bausteine() {
    use http::{Method, StatusCode};
    let c = ctx(json!({}));
    assert_eq!(call(&c, Method::GET, "/api/eos/restart-request").await, (StatusCode::OK, json!({"ok": true, "requestedAt": null})));
    assert_eq!(
        call(&c, Method::POST, "/api/eos/restart").await,
        (StatusCode::SERVICE_UNAVAILABLE, json!({"ok": false, "error": "eos_restart_unavailable"}))
    );
    assert_eq!(
        call(&c, Method::GET, "/api/eos/remote/debug").await,
        (StatusCode::NOT_FOUND, json!({"ok": false, "error": "eos_remote_off"}))
    );
    assert_eq!(
        call(&c, Method::POST, "/api/eos/solution-ready").await,
        (StatusCode::SERVICE_UNAVAILABLE, json!({"ok": false, "error": "eos_monitor_unavailable"}))
    );
}

#[test]
fn routen_passen_zu_schema() {
    let c = ctx(json!({}));
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/routes.json")).unwrap();
    let schema: Value = serde_json::from_str(&text).unwrap();
    let list = schema.get("routes").and_then(Value::as_array).cloned().unwrap_or_else(|| schema.as_array().cloned().unwrap());
    for d in dvhub_optimizer::routes(&c) {
        let path = d.meta.path.as_str();
        let s = list
            .iter()
            .find(|r| r["path"] == json!(path) && r["method"] == json!(d.meta.method.as_str()))
            .unwrap_or_else(|| panic!("{path} fehlt im Schema"));
        assert_eq!(s["package"], json!("P09"), "{path}");
        assert_eq!(s["auth"], json!(format!("{:?}", d.meta.auth)), "{path}");
        assert_eq!(s["lanGroup"], d.meta.lan_group.map_or(Value::Null, |g| json!(g)), "{path}");
        assert_eq!(s["pro"], d.meta.pro.map_or(Value::Null, |g| json!(g)), "{path}");
    }
}

#[test]
fn vergleich_zahlen_nur_bis_auf_rundung() {
    use dvhub_optimizer::eos_ohmrakel::same_value;
    let s = |w: f64, g: f64| same_value(Some(&json!(w)), Some(&json!(g)));
    // Node `Math.abs(want - got) <= Math.max(1e-6, Math.abs(want) * 1e-9)`.
    assert!(s(1000.0, 1_000.000_000_5));
    assert!(!s(1000.0, 1000.0005), "0,5 mWh daneben ist eine Abweichung");
    assert!(s(1e12, 1e12 + 900.0), "relativ 1e-9");
    assert!(!s(1e12, 1e12 + 1100.0));
    assert!(!same_value(Some(&json!(1)), Some(&json!("1"))), "Text ist keine Zahl");
}

#[tokio::test]
async fn ungueltige_slotzeit_keine_regeln() {
    // Node: `formatHHMM(NaN)` wirft RangeError → buildScheduleRules wirft, es geht nichts an den Regeltakt.
    let c = ctx(json!({}));
    let seen = fake_scheduler(&c);
    let r = publish_plan_rules(&c, &[json!({"ts": "kaputt", "endTs": 1775182500000_i64, "powerW": 1})], "eos", None).await;
    assert!(matches!(r, Err(CommandError::Rejected { status: 500, ref error, .. }) if error.contains("Invalid time value")), "{r:?}");
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn reserve_wird_nach_dem_abgleich_geprueft_ausser_den_fenstern() {
    use dvhub_optimizer::eos_ohmrakel::{build_ohm_expectation, verify_ohm_config};
    let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": [{"start": "06:00", "end": "22:00"}]}});
    let tasks = tasks_with(ohm_reserve_fields(Some(&cfg), &battery()));
    let list: Vec<Value> = tasks["tasks"].as_array().unwrap().clone();
    let exp = build_ohm_expectation(&list);
    let paths: Vec<&str> = exp.iter().filter_map(|e| e["path"].as_str()).collect();
    assert!(paths.contains(&"devices.batteries.battery1.reserve_soc_percentage"));
    assert!(!paths.iter().any(|p| p.ends_with("reserve_soc_time_windows")), "{paths:?}");
    // OHM meldet den Akku so zurück, wie er gesendet wurde → keine Abweichung bei der Reserve.
    let body = battery_body(&tasks);
    let config = json!({"devices": {"batteries": {"battery1": body}}});
    let bad = verify_ohm_config(Some(&config), Some(&Value::Array(exp.clone())), None);
    assert!(!bad.iter().any(|m| m["field"].as_str().unwrap_or("").contains("reserve")), "{bad:?}");
    // Andere Reserve in OHM → Abweichung.
    let mut other = config.clone();
    other["devices"]["batteries"]["battery1"]["reserve_soc_percentage"] = json!(20);
    let bad = verify_ohm_config(Some(&other), Some(&Value::Array(exp)), None);
    assert!(bad.iter().any(|m| m["field"] == json!("devices.batteries.battery1.reserve_soc_percentage")), "{bad:?}");
}

/// Port `EosSolutionView` (Node `eosMonitor.latestSolution()`/`isUp()`): eingesetzt beim Start,
/// letzte Lösung höchstens 30 min alt, nur mit `optimizer.eosProxy.enabled === true`.
#[tokio::test]
async fn letzte_loesung_fuer_die_e_auto_planung() {
    let (c, svc) = started(json!({"optimizer": {"eosProxy": {"enabled": true}}})).await;
    let view = c.ports.eos_solution.get();
    assert!(view.is_up());
    assert_eq!(view.latest_solution().await, None);
    let sol = json!({"rows": [{"ts": T0}], "generatedAt": "2026-12-08T10:00:00.000Z", "slotMinutes": 15});
    *svc.latest_solution.lock().unwrap() = Some((sol.clone(), T0 - 30 * 60_000));
    assert_eq!(view.latest_solution().await, Some(sol.clone()));
    *svc.latest_solution.lock().unwrap() = Some((sol, T0 - 30 * 60_000 - 1));
    assert_eq!(view.latest_solution().await, None, "älter als 30 min");
    let (c, _) = started(json!({"optimizer": {"eosProxy": {"enabled": "true"}}})).await;
    assert!(!c.ports.eos_solution.get().is_up(), "nur enabled === true");
}

/// Befund 06-ohm-dienst P1-4: Reservefenster 00:00–06:00 endet an den Zeitumstellungstagen um 06:00 Ortszeit (OHM
/// löst `end_time` am Ortstag auf), nicht eine Stunde früher/später wie bei fester Dauer von 360 Minuten.
#[test]
fn reservefenster_endet_bei_zeitumstellung_um_ortszeit() {
    use dvhub_optimizer::ohm_engine::resolve::ReserveIn;
    let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": [{"start": "00:00", "end": "06:00"}]}});
    let f = ohm_reserve_fields(Some(&cfg), &battery()).unwrap();
    let ws = ReserveIn::windows(f.get("reserve_soc_time_windows")).unwrap();
    // (Tag 0 Uhr Ortszeit als UTC-Sekunden, erwartete Anzahl Viertelstunden von 00:00 bis 06:00 Ortszeit)
    for (midnight_utc_s, quarters) in [
        (1_792_879_200_i64, 28), // 2026-10-25 00:00 MESZ = 22:00Z am 24.10.: Fenster 7 h lang (Winterzeit)
        (1_774_738_800, 20),     // 2026-03-29 00:00 MEZ = 23:00Z am 28.03.: Fenster 5 h lang (Sommerzeit)
        (1_792_969_200, 24),     // 2026-10-26: normaler Tag, 6 h
    ] {
        let r = ReserveIn { start_s: midnight_utc_s, interval: 900, slots: 48, tz: "Europe/Berlin".into() };
        let n = r.slot_percents(&ws, Some(30.0)).iter().filter(|p| p.is_some()).count();
        assert_eq!(n, quarters, "Tag ab {midnight_utc_s}");
    }
}

/// Befund 06-ohm-dienst P2 (Wochentag): `dayOfWeek: 7` (OHM zählt 0–6) und unbekannte Namen lassen das ganze Fenster
/// wegfallen, die übrigen bleiben; vorher scheiterte erst der Lauf und damit jede Planung.
#[test]
fn reservefenster_mit_ungueltigem_wochentag_faellt_weg() {
    use dvhub_optimizer::ohm_engine::resolve::ReserveIn;
    let cfg = json!({"optimizer": {"eosReserveSocPct": 30, "eosReserveWindows": [
        {"start": "06:00", "end": "08:00", "dayOfWeek": 7},
        {"start": "06:00", "end": "09:00", "dayOfWeek": "funday"},
        {"start": "06:00", "end": "10:00", "dayOfWeek": 6},
        {"start": "06:00", "end": "11:00", "dayOfWeek": "friday"},
    ]}});
    let f = ohm_reserve_fields(Some(&cfg), &battery()).unwrap();
    let w = f.get("reserve_soc_time_windows").unwrap();
    assert_eq!(
        w,
        &json!({"windows": [
            {"start_time": "06:00", "end_time": "10:00", "day_of_week": 6},
            {"start_time": "06:00", "end_time": "11:00", "day_of_week": "friday"},
        ]})
    );
    assert!(ReserveIn::windows(Some(w)).is_ok());
}

/// Befund 06-ohm-dienst P2 (Nachkommastellen): `maxSocPct` 85,5 ging als Kommazahl an OHM, das nur ganze Prozent kennt
/// (Python `int`); der Wert fiel auf 100 zurück und der Abgleich scheiterte. Jetzt nach innen gerundet (min auf, max ab).
#[test]
fn soc_grenzen_gehen_als_ganze_prozent_nach_innen_gerundet_an_ohm() {
    let mut b = battery();
    b["max_soc_percentage"] = json!(85.5);
    b["min_soc_percentage"] = json!(5.2);
    let inverter = json!({"device_id": "inverter1", "max_power_w": 24000, "max_ac_charge_power_w": 24000, "battery_id": "battery1",
                          "dc_to_ac_efficiency": 0.95, "ac_to_dc_efficiency": 0.95});
    let tasks = build_ohm_device_tasks(&OhmDeviceInput {
        batteries: &[b],
        inverters: &[inverter],
        vehicles: None,
        direct_marketing: Some(&json!(true)),
        export_limit_w: 0.0,
        reserve: None,
    });
    let body = battery_body(&tasks);
    assert_eq!(body["max_soc_percentage"], json!(85));
    assert_eq!(body["min_soc_percentage"], json!(6));
    // Ganze Zahlen bleiben unverändert (auch als 95.0).
    assert_eq!(battery_body(&tasks_with(None))["max_soc_percentage"], json!(95));
}
