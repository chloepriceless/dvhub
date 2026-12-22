//! Dienst-Takt Ende zu Ende (`eos_service`): Start-Abgleich → Lauf-Auslöser → Prognose-Push → Prüfung →
//! OHMRAKEL42 im Prozess → Prüfung danach → Lösung → Regeln an den Regeltakt. Die Szenarien kommen aus den
//! Aufnahmen `testdata/ohm-engine/` (Node 84694cce → Python-OHM): PV, Last, Preise (auch negative), Ladestand,
//! Netzgrenzen. Geprüft werden die Sicherheitsregeln an den Regeln, die beim Regeltakt ankommen:
//! kein Netzladen ohne Freigabe, Netz-Sollwerte in den Grenzen, keine Einspeisung bei negativem Preis.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::bus::Envelope;
use dvhub_core::ports::{EvPlanInput, ForecastKind, ForecastSlot, ForecastSource, LicenseStatus, LicenseView, SocHooks};
use dvhub_core::{Clock, Ctx, FakeClock, Paths, Service, Slice};
use dvhub_optimizer::eos_service::EosService;
use dvhub_optimizer::optimizer::{OptimizerHandle, OptimizerService};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

/// Prognose-Port mit fester Antwort (Node `forecastService.buildForecastResponse()`).
struct Fc(Value);
#[async_trait]
impl ForecastSource for Fc {
    fn slots(&self, _k: ForecastKind, _f: i64, _t: i64) -> Vec<ForecastSlot> {
        Vec::new()
    }
    async fn forecast_response(&self) -> Option<Value> {
        Some(self.0.clone())
    }
    fn version(&self) -> u64 {
        1
    }
}

/// Eine Aufnahme als Szenario.
struct Rec {
    name: String,
    now: i64,
    soc: f64,
    import_limit_w: Option<f64>,
    export_limit_w: Option<f64>,
    forecast: Value,
    /// Marktpreis je Viertelstunde (ms → ct/kWh).
    price_ct: std::collections::BTreeMap<i64, f64>,
}

fn recs() -> Vec<Rec> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/ohm-engine");
    let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
    names.sort();
    names
        .into_iter()
        .map(|p| {
            let d: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
            let now = dvhub_optimizer::jsdate::date_parse(d["now"].as_str().unwrap()).unwrap();
            let mut rec = Rec {
                name: p.file_stem().unwrap().to_string_lossy().into(),
                now,
                soc: 50.0,
                import_limit_w: None,
                export_limit_w: None,
                forecast: json!({"pv": {"slots": []}, "load": {"slots": []}, "price": {"slots": []}}),
                price_ct: Default::default(),
            };
            for e in d["exchange"].as_array().unwrap() {
                let path = e["path"].as_str().unwrap();
                let body = &e["body"];
                if path.ends_with("/grid_connection/import_limit_w") {
                    rec.import_limit_w = body.as_f64().filter(|w| *w < 1e8);
                } else if path.ends_with("/grid_connection/export_limit_w") {
                    rec.export_limit_w = body.as_f64();
                } else if path == "/v1/optimize" {
                    rec.soc = body["soc"]["battery1"].as_f64().unwrap();
                } else if let Some(provider) = path.strip_prefix("/v1/prediction/import/") {
                    let (key, col) = match provider.split('?').next().unwrap() {
                        "PVForecastImport" => ("pv", "pvforecast_ac_power"),
                        "LoadImport" => ("load", "loadforecast_power_w"),
                        "ElecPriceImport" => ("price", "elecprice_marketprice_wh"),
                        _ => continue,
                    };
                    let mut slots = Vec::new();
                    for (iso, row) in body["data"].as_object().unwrap() {
                        let ms = dvhub_optimizer::jsdate::date_parse(iso).unwrap();
                        let v = row[col].as_f64().unwrap();
                        let start = dvhub_optimizer::jsdate::iso(ms);
                        if key == "price" {
                            let ct = (v * 100_000.0 * 100.0).round() / 100.0;
                            rec.price_ct.insert(ms, ct);
                            slots.push(json!({"start": start, "end": dvhub_optimizer::jsdate::iso(ms + 900_000), "ctKwh": ct}));
                        } else {
                            slots.push(json!({"start": start, "powerW": v}));
                        }
                    }
                    rec.forecast[key]["slots"] = Value::Array(slots);
                }
            }
            rec
        })
        .collect()
}

/// Anlage wie .60 (77 kWh, 24 kW Laden/Entladen, Direktvermarktung, Einspeisung zum Spotpreis), Netzgrenzen aus der
/// Aufnahme.
fn cfg_for(rec: &Rec, grid_charge: bool) -> Value {
    let mut c = json!({
        "timeZone": "Europe/Berlin",
        "manufacturer": "victron",
        "optimizer": {
            "enabled": true,
            "eosProxy": {"enabled": true},
            "primarySource": "eos",
            "batteryCapacityWh": 77000,
            "maxChargeW": 24000,
            "maxDischargeW": 24000,
            "roundTripEfficiency": 0.9,
            "hardFloorSocPct": 5,
            "maxSocPct": 100,
            "allowGridCharge": grid_charge,
            "allowGridDischarge": true,
            "mispel": {"mode": "pauschal"},
            "eosOptimizationIntervalSec": 900,
            "inverterMaxPowerW": 27000,
            "tariff": {"feedInMode": "spot"},
        },
        "userEnergyPricing": {"costs": {"batteryBaseCtKwh": 3}},
    });
    if let Some(w) = rec.import_limit_w {
        c["gridConnection"] = json!({"limitKw": w / 1000.0});
        c["peakShaving"] = json!({"enabled": true, "gridImportLimitW": w});
    }
    if let Some(w) = rec.export_limit_w {
        c["optimizer"]["gridExportLimitW"] = json!(w);
    }
    c
}

struct Run {
    ctx: Ctx,
    clock: Arc<FakeClock>,
    svc: Arc<OptimizerService>,
    eos: Arc<EosService>,
    rules: Arc<Mutex<Option<Vec<Value>>>>,
}

static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn data_dir(tag: &str) -> PathBuf {
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!("dvhub-p09d-{}-{tag}-{n}", std::process::id()))
}

async fn start(cfg: Value, now: i64, soc: Option<f64>, forecast: Value, dir: PathBuf) -> Run {
    start_with(cfg, now, soc, forecast, dir, None, |_| {}).await
}

async fn start_with(
    cfg: Value,
    now: i64,
    soc: Option<f64>,
    forecast: Value,
    dir: PathBuf,
    run_timeout_ms: Option<u64>,
    setup: impl FnOnce(&mut Ctx),
) -> Run {
    start_full(cfg, now, json!({"soc": soc}), forecast, dir, run_timeout_ms, setup).await
}

async fn start_full(
    cfg: Value,
    now: i64,
    victron: Value,
    forecast: Value,
    dir: PathBuf,
    run_timeout_ms: Option<u64>,
    setup: impl FnOnce(&mut Ctx),
) -> Run {
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.effective_config = cfg;
    let clock = Arc::new(FakeClock::new(now));
    let mut ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    ctx.ports.forecast.install(Arc::new(Fc(forecast)));
    ctx.state.writer(Slice::Victron).unwrap().set(victron);
    setup(&mut ctx);
    let rules = Arc::new(Mutex::new(None));
    let mut inbox = ctx.bus.register("scheduler", 8).unwrap();
    let g = rules.clone();
    tokio::spawn(async move {
        while let Some(Envelope { cmd, reply, .. }) = inbox.recv().await {
            assert_eq!(cmd.name, "plan_rules_replace");
            let r = cmd.payload["body"]["rules"].as_array().cloned().unwrap_or_default();
            let n = r.len();
            *g.lock().unwrap() = Some(r);
            if let Some(tx) = reply {
                let _ = tx.send(Ok(json!({"body": {"ok": true, "count": n}})));
            }
        }
    });
    let svc = Arc::new(OptimizerService::new());
    svc.timer_loop.store(false, std::sync::atomic::Ordering::SeqCst);
    if let Some(ms) = run_timeout_ms {
        svc.eos_run_timeout_ms.store(ms, std::sync::atomic::Ordering::SeqCst);
    }
    Arc::new(OptimizerHandle(svc.clone())).start(ctx.clone()).await.unwrap();
    let eos = svc.eos_service().unwrap();
    Run { ctx, clock, svc, eos, rules }
}

impl Run {
    /// Uhr bis zur nächsten Fälligkeit vorstellen und abarbeiten, bis Regeln aus einem EOS-Plan angekommen sind
    /// oder `limit_ms` vergangen ist. Nebenher gestartete Anstöße (`kick('no_plan')`) laufen auf dem Laufzeitsystem.
    async fn drive(&self, limit_ms: i64) {
        let end = self.clock.now_ms() + limit_ms;
        while self.clock.now_ms() < end {
            let next = self.eos.next_due().map_or(end, |d| d.ceil() as i64).clamp(self.clock.now_ms(), end);
            self.clock.set(next);
            self.eos.tick().await;
            for _ in 0..400 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                if !self.eos.trigger.is_running() {
                    break;
                }
            }
            if self.eos.optimizer_state()["source"] == json!("eos") && self.rules.lock().unwrap().as_ref().is_some_and(|r| !r.is_empty()) {
                return;
            }
            if next >= end {
                return;
            }
        }
    }

    fn rules(&self) -> Vec<Value> {
        self.rules.lock().unwrap().clone().unwrap_or_default()
    }

    fn events(&self, kind: &str) -> Vec<Value> {
        self.ctx.events.recent(100_000).into_iter().filter(|e| e.event == kind).map(|e| e.details).collect()
    }
}

/// Prüft die Sicherheitsregeln; Rückgabe (Netzlade-Regeln, Einspeise-Regeln, Regeln in Slots mit negativem Preis).
fn check(rec: &Rec, grid_charge: bool, rules: &[Value]) -> (usize, usize, usize) {
    let (mut charge, mut export, mut negative_slots) = (0, 0, 0);
    for r in rules {
        let ts = r["slotTs"].as_i64().unwrap();
        let price = rec.price_ct.range(..=ts).next_back().map(|(_, p)| *p);
        let negative = price.is_some_and(|p| p < 0.0);
        if negative {
            negative_slots += 1;
        }
        match r["target"].as_str().unwrap() {
            "gridSetpointW" => {
                let v = r["value"].as_f64().unwrap();
                if v > 0.0 && r["closedLoopHold"] != json!(true) {
                    assert!(grid_charge, "{}: Netzladen ohne Freigabe: {r}", rec.name);
                    charge += 1;
                }
                if let Some(lim) = rec.import_limit_w {
                    assert!(v <= lim + 1.0, "{}: Bezug über der Grenze {lim}: {r}", rec.name);
                }
                if v < 0.0 {
                    export += 1;
                    assert!(!negative, "{}: Einspeisung bei negativem Preis {price:?}: {r}", rec.name);
                    if let Some(lim) = rec.export_limit_w {
                        assert!(-v <= lim + 1.0, "{}: Einspeisung über der Grenze {lim}: {r}", rec.name);
                    }
                }
            }
            "dcExportMode" => {
                export += 1;
                assert!(!negative, "{}: PV-Einspeisung bei negativem Preis {price:?}: {r}", rec.name);
            }
            t => panic!("{}: Hebel {t}", rec.name),
        }
    }
    (charge, export, negative_slots)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aufnahmen_sicher_ueber_den_dienst_takt() {
    let only = std::env::var("DVHUB_DIENST_ONLY").ok();
    let mut total = (0, 0, 0, 0);
    for rec in recs() {
        if only.as_deref().is_some_and(|o| o != rec.name) {
            continue;
        }
        for grid_charge in [true, false] {
            let run = start(cfg_for(&rec, grid_charge), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir(&rec.name)).await;
            run.drive(2 * 3_600_000).await;
            let opt = run.eos.optimizer_state();
            let rules = run.rules();
            assert_eq!(opt["source"], json!("eos"), "{} {grid_charge}: kein EOS-Plan; eosRun {}", rec.name, opt["eosRun"]);
            assert!(opt["eosOhm"]["approved"].is_object(), "{}: Plan nicht geprüft {}", rec.name, opt["eosOhm"]);
            assert!(opt["eosRun"]["lastDoneAt"].is_number(), "{}: kein Lauf {}", rec.name, opt["eosRun"]);
            // Lösung im Port `eos_solution` (Leitstand/E-Auto lesen dort).
            assert!(run.ctx.ports.eos_solution.get().latest_solution().await.is_some(), "{}: keine Lösung im Port", rec.name);
            // Scheibe `optimizer` gespiegelt.
            assert_eq!(run.ctx.state.get(Slice::Optimizer)["source"], json!("eos"));
            let (c, e, n) = check(&rec, grid_charge, &rules);
            let max_w = rules
                .iter()
                .filter(|r| r["target"] == "gridSetpointW")
                .filter_map(|r| r["value"].as_f64())
                .fold(f64::NEG_INFINITY, f64::max);
            eprintln!(
                "{} netzladen={grid_charge}: {} Regeln, {c} Netzladen (größter Sollwert {max_w} W, Grenze {:?}), {e} Einspeisung, {n} in Slots mit negativem Preis",
                rec.name,
                rules.len(),
                rec.import_limit_w
            );
            total = (total.0 + rules.len(), total.1 + c, total.2 + e, total.3 + n);
            drop(run.svc);
        }
    }
    eprintln!("gesamt: {total:?}");
    if only.is_none() {
        // Das Szenario prüft etwas: Netzladen kommt vor, Einspeisung kommt vor, negative Preise liegen im Regelhorizont.
        assert!(total.1 > 0 && total.2 > 0 && total.3 > 0, "Szenarien ohne Aussagekraft: {total:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ohne_ladestand_kein_lauf_und_keine_regeln() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let run = start(cfg_for(&rec, true), rec.now, None, rec.forecast.clone(), data_dir("nosoc")).await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert!(opt["eosRun"]["lastDoneAt"].is_null(), "Lauf ohne Ladestand: {}", opt["eosRun"]);
    assert_eq!(opt["eosRun"]["lastError"], json!("no live battery soc in state"), "{}", opt["eosRun"]);
    assert!(run.rules().is_empty(), "Regeln ohne Lauf: {:?}", run.rules());
    assert_eq!(opt["eosWaiting"], json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn neustart_behaelt_plan_aber_netzladen_nur_mit_freigabe() {
    // Lauf mit Freigabe: der Plan lädt aus dem Netz und wird gemerkt (Datei im Datenverzeichnis).
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let dir = data_dir("keep");
    let run = start(cfg_for(&rec, true), rec.now, Some(rec.soc), rec.forecast.clone(), dir.clone()).await;
    run.drive(2 * 3_600_000).await;
    let (charge, _, _) = check(&rec, true, &run.rules());
    assert!(charge > 0, "Szenario ohne Netzladen");
    let stored = run.eos.stored_plan().unwrap();
    assert!(stored.ohm_verified);
    let t = run.clock.now_ms();
    drop(run);
    // Neustart 10 min später, Freigabe weg, der Kern hat noch keine Lösung: gemerkter Plan gilt, Netzladen nicht.
    let mut cfg = cfg_for(&rec, false);
    cfg["optimizer"]["eosProxy"]["enabled"] = json!(true);
    let run = start(cfg, t + 600_000, Some(rec.soc), rec.forecast.clone(), dir).await;
    run.eos.run_optimization().await;
    let rules = run.rules();
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["source"], json!("eos"));
    assert_eq!(run.events("eos_plan_kept").len(), 1, "gemerkter Plan nicht übernommen");
    assert!(!rules.is_empty(), "gemerkter Plan ohne Regeln");
    check(&rec, false, &rules);
    for r in &rules {
        // Regeln aus dem gemerkten Plan altern (`dvhub-kern` liest `_stored.ageMs`).
        let age = r["_stored"]["ageMs"].as_f64().unwrap_or_else(|| panic!("ohne Alters-Marke: {r}"));
        assert!(age >= 600_000.0, "{r}");
        assert_eq!(r["planAt"].as_f64(), Some(stored.at));
    }
    // Nach der Haltedauer (12 h) gilt der gemerkte Plan nicht mehr.
    run.clock.advance(13 * 3_600_000);
    run.eos.run_optimization().await;
    assert!(run.rules().is_empty(), "abgelaufener Plan steuert noch");
    assert_eq!(run.eos.optimizer_state()["eosWaiting"], json!(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ohne_preise_kein_lauf_und_keine_regeln() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let mut fc = rec.forecast.clone();
    fc["price"]["slots"] = json!([]);
    let run = start(cfg_for(&rec, true), rec.now, Some(rec.soc), fc, data_dir("noprice")).await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert!(opt["eosRun"]["lastDoneAt"].is_null(), "Lauf ohne Preise: {}", opt["eosRun"]);
    let err = opt["eosRun"]["lastError"].as_str().unwrap_or_default();
    assert!(err.starts_with("Lauf ohne sichere Preisgrundlage: "), "{}", opt["eosRun"]);
    assert_eq!(opt["error"], json!("No price data available"));
    assert!(run.rules.lock().unwrap().is_none(), "Regeln ohne Preise");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voller_akku_bei_negativem_preis_keine_einspeisung() {
    // r011 (viel PV), Preise bis 15 Uhr UTC negativ, Akku fast voll: PV-Überschuss ohne Platz im Akku. Der Kern regelt
    // ab (Netz-Sollwert 0), DVhub setzt in diesen Slots keine Einspeise-Regel.
    let mut rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    rec.soc = 98.0;
    let day = rec.now - rec.now.rem_euclid(86_400_000);
    let neg = |ms: i64| (day..day + 15 * 3_600_000).contains(&ms);
    for s in rec.forecast["price"]["slots"].as_array_mut().unwrap() {
        let ms = dvhub_optimizer::jsdate::date_parse(s["start"].as_str().unwrap()).unwrap();
        if neg(ms) {
            s["ctKwh"] = json!(-5.0);
        }
    }
    for (ms, ct) in rec.price_ct.iter_mut() {
        if neg(*ms) {
            *ct = -5.0;
        }
    }
    let run = start(cfg_for(&rec, false), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("negpv")).await;
    run.drive(2 * 3_600_000).await;
    assert_eq!(run.eos.optimizer_state()["source"], json!("eos"));
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.unwrap();
    let rows = sol["rows"].as_array().unwrap();
    let surplus = rows
        .iter()
        .filter(|r| {
            let ts = dvhub_optimizer::jsdate::date_parse(r["ts_utc"].as_str().unwrap()).unwrap();
            neg(ts)
                && r["pvWh"].as_f64().unwrap_or(0.0) > r["loadWh"].as_f64().unwrap_or(0.0) + 1000.0
                && r["socPct"].as_f64().unwrap_or(0.0) >= 95.0
        })
        .count();
    assert!(surplus >= 8, "Szenario ohne PV-Überschuss bei vollem Akku und negativem Preis ({surplus})");
    for r in rows {
        let ts = dvhub_optimizer::jsdate::date_parse(r["ts_utc"].as_str().unwrap()).unwrap();
        if neg(ts) {
            assert!(r["dvhubSetpointW"].as_f64().unwrap_or(0.0) >= -300.0, "Plan speist bei negativem Preis ein: {r}");
        }
    }
    let rules = run.rules();
    check(&rec, false, &rules);
    eprintln!("{surplus} Slots mit PV-Überschuss bei vollem Akku und negativem Preis, {} Regeln", rules.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lauf_mit_zeitgrenze_wie_node() {
    // Node: `postOptimize(body, timeoutMs)` → nach der Frist `{ok:false, error:"EOS request timed out"}`; der Auslöser
    // meldet `eos_run_failed`, keine Regeln. Der Kern rechnet im Hintergrund zu Ende; seine Lösung ist nicht geprüft und
    // steuert nicht, und solange er rechnet, startet kein zweiter Kern-Lauf.
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let run = start_with(cfg_for(&rec, true), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("timeout"), Some(1), |_| {}).await;
    let t0 = std::time::Instant::now();
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    // Der Takt wartet nicht mehr auf den Kern (PL-1): Sein nächster Anstoß kann schon mit „belegt“ abgewiesen sein.
    let last = opt["eosRun"]["lastError"].as_str().unwrap_or_default();
    assert!(["EOS request timed out", dvhub_optimizer::eos_service::EOS_KERNEL_BUSY].contains(&last), "{}", opt["eosRun"]);
    assert!(opt["eosRun"]["lastDoneAt"].is_null(), "{}", opt["eosRun"]);
    let failed = run.events("eos_run_failed");
    assert!(failed.iter().any(|e| e["error"] == json!("EOS request timed out")), "{failed:?}");
    assert!(run.rules().is_empty(), "Regeln trotz Zeitüberschreitung");
    // Läuft der Kern noch, wird ein weiterer Lauf abgewiesen statt einen zweiten Kern zu starten.
    use dvhub_optimizer::eos_run_trigger::RunDeps;
    let busy_seen = if run.eos.kernel_busy() {
        let r = run.eos.post_optimize(json!({"soc": {"battery1": rec.soc}}), 60_000.0).await.unwrap();
        assert_eq!(r, json!({"ok": false, "error": dvhub_optimizer::eos_service::EOS_KERNEL_BUSY}));
        true
    } else {
        false
    };
    for _ in 0..1200 {
        if !run.eos.kernel_busy() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!run.eos.kernel_busy(), "Kern nach 60 s noch belegt");
    eprintln!("Kern fertig nach {:?}, Sperre geprüft: {busy_seen}", t0.elapsed());
    assert!(busy_seen, "Kern war schon fertig – Sperre ungeprüft");
    let late = run.eos.engine.handle("GET", "/v1/energy-management/optimization/solution", None, run.clock.now_ms());
    assert_eq!(late.status, 200, "Kern hat keine späte Lösung abgelegt");
    // Die späte Lösung liegt jetzt im Kern, ist aber nicht freigegeben: keine Regeln.
    run.eos.on_new_eos_plan().await;
    assert!(run.rules().is_empty(), "späte, ungeprüfte Lösung steuert");
    assert_eq!(run.eos.optimizer_state()["eosWaiting"], json!(true), "späte Lösung gilt als Plan");
}

/// E-Auto-Port: echte Bausteine aus `dvhub-ev` (Abfahrt, Ladeleistung, Stufen, Brücke), Anmeldung/Ziele/Ladestand vorgegeben.
struct Ev {
    inner: Arc<dyn EvPlanInput>,
    register: bool,
    targets: Mutex<Value>,
}
impl EvPlanInput for Ev {
    fn items(&self) -> Vec<dvhub_core::ports::EvPlanItem> {
        Vec::new()
    }
    fn registration(&self, _cfg: &Value, charge_start_supported: bool, _plugged: Option<Value>, _now_ms: f64) -> Value {
        assert!(charge_start_supported, "OHMRAKEL42 kennt den Ladestart");
        json!({"wanted": true, "register": self.register, "plugged": self.register, "onlyWhenPlugged": true, "mode": "plugged",
               "chargeStartAt": null, "reason": if self.register { "plugged" } else { "not_plugged" }})
    }
    fn targets(&self, _cfg: &Value, decision: Option<&Value>, value_supported: bool, _now_ms: f64) -> Value {
        assert!(value_supported && decision.is_some_and(|d| d["register"] == json!(true)));
        self.targets.lock().unwrap().clone()
    }
    fn soc_for_eos(&self, _now_ms: f64) -> Option<Value> {
        Some(json!({"pct": 40}))
    }
    fn departure(&self, cfg: &Value, now_ms: f64) -> Value {
        self.inner.departure(cfg, now_ms)
    }
    fn effective_max_charge_w(&self, cfg: &Value) -> Option<f64> {
        self.inner.effective_max_charge_w(cfg)
    }
    fn charge_rates(&self, args: &Value) -> Vec<f64> {
        self.inner.charge_rates(args)
    }
    fn one_phase_charging_available(&self, cfg: &Value, loadpoints: &[Value]) -> bool {
        self.inner.one_phase_charging_available(cfg, loadpoints)
    }
    fn bridge_config(&self, cfg: &Value) -> Value {
        self.inner.bridge_config(cfg)
    }
}

/// Mehr-GX: `planningMinSocPct` hebt den Boden auf 20 %.
struct Floor20;
impl SocHooks for Floor20 {
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        primary.max(20.0)
    }
}

fn ev_cfg(rec: &Rec) -> Value {
    let mut c = cfg_for(rec, true);
    c["optimizer"]["eosOptimizeEv"] = json!(true);
    c["optimizer"]["evCapacityWh"] = json!(60000);
    c["optimizer"]["evMaxChargeW"] = json!(11000);
    c
}

async fn start_ev(rec: &Rec, register: bool, tag: &str) -> (Run, Arc<Ev>) {
    let holder: Arc<Mutex<Option<Arc<Ev>>>> = Arc::default();
    let h = holder.clone();
    let run = start_with(ev_cfg(rec), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir(tag), None, move |ctx| {
        let _ = dvhub_ev::services(ctx);
        let ev = Arc::new(Ev {
            inner: ctx.ports.ev_plan.get(),
            register,
            targets: Mutex::new(json!({"minSocPct": 50, "maxSocPct": 90, "steps": [[60, 0.25], [80, 0.1]]})),
        });
        ctx.ports.ev_plan.install(ev.clone());
        ctx.ports.soc_hooks.install(Arc::new(Floor20));
        *h.lock().unwrap() = Some(ev);
    })
    .await;
    let ev = holder.lock().unwrap().clone().unwrap();
    (run, ev)
}

fn engine_dev<'a>(cfg: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(cfg, |v, k| &v[*k])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e_auto_im_abgleich_und_vor_dem_lauf() {
    // A-P09-15: angemeldetes Auto geht mit Zielen und Wertstufen an den Kern (voller Abgleich), vor jedem Lauf frisch
    // (`syncEvBeforeRun`); der Akku-Boden kommt über `planningMinSocPct` (Mehr-GX).
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let (run, ev) = start_ev(&rec, true, "ev").await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert!(opt["eosRun"]["lastError"].is_null(), "{}", opt["eosRun"]);
    assert_eq!(opt["source"], json!("eos"));
    assert!(!run.rules().is_empty(), "keine Regeln mit Auto");
    assert_eq!(opt["eosEv"]["register"], json!(true), "{}", opt["eosEv"]);
    assert_eq!(opt["evTargets"]["minSocPct"], json!(50), "{}", opt["evTargets"]);
    let c = run.eos.engine.effective_config();
    assert_eq!(engine_dev(&c, &["devices", "max_electric_vehicles"]), &json!(1));
    let car = engine_dev(&c, &["devices", "electric_vehicles", "ev11"]);
    assert_eq!(car["min_soc_percentage"], json!(50), "{car}");
    assert_eq!(car["max_soc_percentage"], json!(90), "{car}");
    assert_eq!(car["soc_value_steps"], json!([[60, 0.25], [80, 0.1]]), "{car}");
    let bat = engine_dev(&c, &["devices", "batteries", "battery1"]);
    assert_eq!(bat["min_soc_percentage"], json!(20), "Boden ohne planningMinSocPct: {bat}");
    let synced = run.events("eos_ev_sync");
    assert!(
        synced.iter().any(|e| e["ok"] == json!(true) && e["minSocPct"] == json!(50)),
        "kein Fahrzeug-Abgleich vor dem Lauf: {synced:?}"
    );
    // Der Kern hat das Auto mitgeplant (Ladestand aus dem E-Auto-Port).
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.unwrap();
    assert!(sol["rows"].as_array().unwrap().iter().any(|r| r.get("evSocPct").is_some_and(|v| !v.is_null())), "Lösung ohne Auto");

    // Neue Ziele: vor dem nächsten Lauf gehen sie ohne vollen Abgleich an den Kern.
    *ev.targets.lock().unwrap() = json!({"minSocPct": 65, "maxSocPct": 95, "steps": null});
    let before = run.events("eos_ev_sync").len();
    run.eos.prepare().await;
    let c = run.eos.engine.effective_config();
    let car = engine_dev(&c, &["devices", "electric_vehicles", "ev11"]);
    assert_eq!(car["min_soc_percentage"], json!(65), "{car}");
    assert!(car["soc_value_steps"].is_null(), "{car}");
    assert_eq!(run.events("eos_ev_sync").len(), before + 1);
    // Das Soll fürs Rücklesen zieht mit: keine Abweichung nach dem Fahrzeug-Abgleich.
    let mism = run.eos.sync.read_back(None);
    assert!(mism.is_empty(), "Rücklesen nach syncEv: {mism:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e_auto_ohne_anmeldung_bleibt_draussen() {
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let (run, _ev) = start_ev(&rec, false, "evoff").await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["source"], json!("eos"));
    assert_eq!(opt["eosEv"]["register"], json!(false));
    let c = run.eos.engine.effective_config();
    assert_eq!(engine_dev(&c, &["devices", "max_electric_vehicles"]), &json!(0));
    assert!(run.events("eos_ev_sync").is_empty());
    assert_eq!(run.eos.sync.sync_ev(), json!({"ok": true, "skipped": "no ev soc"}));
    let no_soc = run.events("eos_ev_no_soc");
    let not_plugged = run.events("eos_ev_not_plugged");
    assert_eq!(no_soc.len() + not_plugged.len(), 1, "Meldung genau einmal: {no_soc:?} {not_plugged:?}");
}

/// Wärmequelle in OHMRAKEL42 (der Abgleich schickt nie welche, sie bleibt stehen): der Kern meldet 501.
fn ohm_mit_waermequelle(run: &Run) {
    // Wärmepumpe mit Katalog-Voreinstellung (`heat_pump.preset`): der Katalog ist nicht portiert → „nicht unterstützt“.
    // (Eine Quelle ohne Zone oder Kennfeld wäre dagegen wie in Python nur eine Warnung `thermal_not_planned`.)
    let now = run.clock.now_ms();
    let zones = json!({"living": {"enabled": true, "room_temperature_measurement_key": "living-temp",
        "outdoor_temperature_measurement_key": "outdoor-temp", "model_reference": "calibrated",
        "model_parameters": {"room_loss_per_hour": 0.12, "room_mass_exchange_per_hour": 0.6, "mass_capacity_ratio": 4.0, "heat_gain_kelvin_per_kwh": 1.8},
        "comfort": {"min_temperature_c": 20.0, "target_temperature_c": 21.0, "max_temperature_c": 23.0}}});
    let r = run.eos.engine.handle("PUT", "/v1/config/thermal/zones", Some(zones), now);
    assert_eq!(r.status, 200, "{:?}", r.body);
    let r = run.eos.engine.handle(
        "PUT",
        "/v1/config/devices/heat_sources",
        Some(json!({"hp1": {"device_id": "hp1", "kind": "heat_pump", "enabled": true, "zone_ids": ["living"],
            "max_electric_power_w": 3000, "min_electric_power_w": 400,
            "electric_power_measurement_key": "hp-power", "thermal_power_measurement_key": "hp-heat",
            "heat_pump": {"preset": "katalog-x", "delivery_temperature_c": 35.0}}})),
        now,
    );
    assert_eq!(r.status, 200, "{:?}", r.body);
}

/// GENETIC rechnet in Tests mit der kleinsten Generationenzahl (Node-Untergrenze 50, `pickGeneticSizing`).
fn genetic_cfg(rec: &Rec, grid_charge: bool) -> Value {
    let mut c = cfg_for(rec, grid_charge);
    c["optimizer"]["eosGeneticGenerations"] = json!(50);
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ohm_nicht_unterstuetzt_kein_genetic_sondern_fehlerstatus() {
    // A-P09-12 (Entscheidung Christin 09.12.): meldet OHMRAKEL42 „nicht unterstützt“ (hier Wärmequelle), rechnet KEIN
    // anderer Kern: Fehlerstatus `engine {kind: ohmrakel42, ready: false, reason}`, Meldung einmal je Grund, kein
    // EOS-Plan (Rückfallsteuerung), GENETIC unberührt. Ist die Wärmequelle weg, rechnet OHMRAKEL42 wieder.
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let run = start(genetic_cfg(&rec, true), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("ohm501")).await;
    ohm_mit_waermequelle(&run);
    run.drive(3 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    let engine = opt["eos"]["engine"].clone();
    assert_eq!(engine["kind"], json!("ohmrakel42"), "{engine}");
    assert_eq!(engine["ready"], json!(false), "{engine}");
    assert!(engine["reason"].as_str().unwrap().contains("Voreinstellung"), "{engine}");
    assert_eq!(opt["eos"]["flavor"], json!("ohmrakel42"));
    assert_eq!(run.events("eos_engine_unsupported").len(), 1, "Meldung einmal je Grund");
    assert!(opt["eosRun"]["lastError"].as_str().unwrap_or("").contains("HTTP 501"), "{}", opt["eosRun"]);
    assert!(run.rules().is_empty(), "keine EOS-Regeln: {:?}", run.rules());
    assert_eq!(opt["eosWaiting"], json!(true));
    // Kein GENETIC-Aufruf: die Fassung hat weder Konfiguration noch einen Lauf.
    let h = run.eos.genetic.handle("GET", "/v1/health", None, run.clock.now_ms()).body.unwrap();
    assert!(h["energy-management"]["last_run_datetime"].is_null(), "GENETIC lief: {h}");
    assert_eq!(run.eos.genetic.effective_config()["devices"]["batteries"], json!({}), "GENETIC abgeglichen");
    // Wärmequelle weg: OHMRAKEL42 rechnet wieder, Status zurück.
    run.eos.engine.handle("PUT", "/v1/config/devices/heat_sources", Some(json!({})), run.clock.now_ms());
    let end = run.clock.now_ms() + 3 * 3_600_000;
    while run.clock.now_ms() < end && !run.eos.optimizer_state()["eosOhm"]["approved"].is_object() {
        run.drive(15 * 60_000).await;
        run.clock.advance(60_000);
    }
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["eos"]["engine"]["ready"], json!(true), "{}", opt["eos"]);
    assert_eq!(opt["source"], json!("eos"));
    assert_eq!(run.events("eos_engine_ohmrakel42").len(), 1);
}

/// Betriebsart `local-native`: GENETIC ausdrücklich gewählt (Node: reiner Rust-Dienst `dvhub-optimize`).
fn local_native(mut c: Value) -> Value {
    c["optimizer"]["eosProxy"]["mode"] = json!("local-native");
    c
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn genetic_aufnahmen_sicher_ueber_den_dienst_takt() {
    // Sicherheitsregeln wie `aufnahmen_sicher_ueber_den_dienst_takt`, aber mit dem Plan aus Rust-GENETIC (Betriebsart
    // `local-native` gewählt).
    let only = std::env::var("DVHUB_DIENST_ONLY").ok();
    let mut total = (0, 0, 0, 0);
    for rec in recs() {
        if only.as_deref().is_some_and(|o| o != rec.name) {
            continue;
        }
        for grid_charge in [true, false] {
            let cfg = local_native(genetic_cfg(&rec, grid_charge));
            let run = start(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir(&rec.name)).await;
            run.drive(3 * 3_600_000).await;
            let opt = run.eos.optimizer_state();
            assert_eq!(opt["eos"]["engine"]["kind"], json!("genetic"), "{}: {}", rec.name, opt["eos"]);
            assert_eq!(opt["eos"]["flavor"], json!("upstream-genetic"));
            assert!(opt.get("eosOhm").is_none(), "OHM-Freigaben gelten nicht für GENETIC: {}", opt["eosOhm"]);
            let sol = run.ctx.ports.eos_solution.get().latest_solution().await.unwrap();
            assert_ne!(sol["planner"], json!("ohmrakel42"), "Lösung nicht aus GENETIC");
            assert!(run.eos.engine.handle("GET", "/v1/energy-management/plan", None, run.clock.now_ms()).status == 404, "OHMRAKEL42 lief");
            assert_eq!(opt["source"], json!("eos"), "{} {grid_charge}: kein GENETIC-Plan; eosRun {}", rec.name, opt["eosRun"]);
            // Netzladen nur mit Freigabe: GENETIC bekommt sonst keine AC-Ladeleistung.
            let inv = &run.eos.genetic.effective_config()["devices"]["inverters"]["inverter1"];
            assert_eq!(inv["max_ac_charge_power_w"].as_f64().unwrap() > 0.0, grid_charge, "{}: {inv}", rec.name);
            let rules = run.rules();
            let (c, e, n) = check(&rec, grid_charge, &rules);
            eprintln!(
                "GENETIC {} netzladen={grid_charge}: {} Regeln, {c} Netzladen, {e} Einspeisung, {n} in Slots mit negativem Preis",
                rec.name,
                rules.len()
            );
            total = (total.0 + rules.len(), total.1 + c, total.2 + e, total.3 + n);
            drop(run.svc);
        }
    }
    eprintln!("GENETIC gesamt: {total:?}");
    if only.is_none() {
        assert!(total.0 > 0 && total.2 > 0, "Szenarien ohne Aussagekraft: {total:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mispel_zaehler_wie_node() {
    // Node `createMispelTracker` + `runOptimization` 14b: Zähler im Status ab dem Start, je Lauf die Energie seit der
    // letzten Erfassung aus `victron.gridPower` (höchstens 30 min), Jahreswerte und Grün-/Graustrom (500 kWh je kWp).
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["mispel"] = json!({"mode": "abgrenzung", "pvKwp": 0.001});
    let run =
        start_full(cfg, rec.now, json!({"soc": rec.soc, "gridPower": -6000}), rec.forecast.clone(), data_dir("mispel"), None, |_| {}).await;
    let m0 = run.eos.optimizer_state()["mispel"].clone();
    assert_eq!(m0["mode"], json!("abgrenzung"), "{m0}");
    assert_eq!(m0["yearlyFeedInKwh"], json!(0));
    assert!(m0["lastUpdateAt"].is_null());
    run.eos.run_optimization().await;
    let m1 = run.eos.optimizer_state()["mispel"].clone();
    assert_eq!(m1["yearlyFeedInKwh"], json!(0), "erster Lauf ohne vorige Erfassung: {m1}");
    assert!(m1["lastUpdateAt"].is_string());
    run.clock.advance(10 * 60_000);
    run.eos.run_optimization().await;
    let m2 = run.eos.optimizer_state()["mispel"].clone();
    assert!((m2["yearlyFeedInKwh"].as_f64().unwrap() - 1.0).abs() < 1e-9, "6 kW × 10 min = 1 kWh: {m2}");
    assert!((m2["gruenstromKwh"].as_f64().unwrap() - 0.5).abs() < 1e-9, "{m2}");
    assert!((m2["saldierungsfaehigKwh"].as_f64().unwrap() - 0.5).abs() < 1e-9, "{m2}");
    run.clock.advance(3 * 3_600_000);
    run.eos.run_optimization().await;
    let m3 = run.eos.optimizer_state()["mispel"].clone();
    assert!((m3["yearlyFeedInKwh"].as_f64().unwrap() - 4.0).abs() < 1e-9, "Lücke höchstens 30 min: {m3}");
    assert_eq!(m3["lastResetYear"], json!(2026));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mispel_jahreswechsel_in_prozess_zzeitzone() {
    // Node `createMispelTracker` nimmt das Jahr mit `new Date().getFullYear()` (mispel-tracker.js:37 beim Start,
    // :60 im `update`) in der Zeitzone des Prozesses; sie setzt `services/system-timezone.js` per
    // `optimizer.timezone` (:36, Fallback `Europe/Berlin` :12). Fix 2025-12-31T23:30:00Z = in Berlin bereits
    // 2026-01-01 00:30 → `lastResetYear` muss 2026 sein (UTC-Rechnung ergäbe 2025, vorher A-P09-29).
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["mispel"] = json!({"mode": "abgrenzung", "pvKwp": 0.001});
    cfg["optimizer"]["timezone"] = json!("Europe/Berlin");
    let now = dvhub_optimizer::jsdate::date_parse("2025-12-31T23:30:00Z").unwrap();
    let run =
        start_full(cfg, now, json!({"soc": rec.soc, "gridPower": -6000}), rec.forecast.clone(), data_dir("mispel"), None, |_| {}).await;
    let m0 = run.eos.optimizer_state()["mispel"].clone();
    assert_eq!(m0["lastResetYear"], json!(2026), "Jahreswechsel in Prozess-Zeitzone statt UTC: {m0}");
    // Auch der Zähler im Lauf (`update` mit dem Ortsjahr) hält das Jahr.
    run.eos.run_optimization().await;
    let m1 = run.eos.optimizer_state()["mispel"].clone();
    assert_eq!(m1["lastResetYear"], json!(2026), "Jahreswechsel in Prozess-Zeitzone statt UTC: {m1}");
}

/// Eigene leere Wegwerf-Datenbank (`DVHUB_P09_WEGWERF`, Host muss „wegwerf“ enthalten): frische Datenbank `name`,
/// Schema und Migrationen wie der Store.
async fn wegwerf_db(name: &str) -> Option<Arc<dvhub_store::db_client::PgDb>> {
    use dvhub_store::db_client::{DbConfig, PgDb};
    use dvhub_store::sql::Sql;
    let spec =
        std::env::var("DVHUB_P09_WEGWERF").expect("DVHUB_P09_WEGWERF fehlt – scripts/in-builder.sh startet die Wegwerf-Datenbank selbst");
    let mut o = serde_json::Map::new();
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
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap();
    dvhub_store::telemetry_store_pg::ensure_pg_schema(db.as_ref()).await.unwrap();
    dvhub_store::telemetry_store_pg::run_pending_migrations(db.as_ref(), true).await.unwrap();
    Some(db)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lauf_schreibt_optimizer_run_und_routen_lesen_ihn_wegwerf() {
    // Node `runOptimization` 14c → `writeOptimizerRun` (SQL wie `telemetry-store-pg.js`), gelesen über
    // `GET /api/optimizer/runs/latest` und `GET /api/forecast/inspector/optimizer-cold` – an einer echten PostgreSQL.
    let Some(db) = wegwerf_db("p09_lauf").await else { return };
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let dbc = db.clone();
    let run = start_with(cfg_for(&rec, true), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("wegwerf"), None, move |ctx| {
        ctx.db = Some(dbc as dvhub_core::Db);
    })
    .await;
    let (s, cold) = call(&run.ctx, "GET", "/api/forecast/inspector/optimizer-cold", "").await;
    assert_eq!((s, cold["reason"].clone()), (200, json!("never_run")), "{cold}");
    run.drive(2 * 3_600_000).await;
    assert_eq!(run.eos.optimizer_state()["source"], json!("eos"));
    // Ein weiterer Lauf eine Minute später (die Läufe davor tragen auf der Testuhr denselben Zeitpunkt).
    run.clock.advance(60_000);
    run.eos.run_optimization().await;
    assert!(run.events("optimizer_persist_error").is_empty(), "{:?}", run.events("optimizer_persist_error"));
    let (s, latest) = call(&run.ctx, "GET", "/api/optimizer/runs/latest?optimizer=eos", "").await;
    assert_eq!(s, 200, "{latest}");
    let r = &latest["run"];
    assert_eq!(r["optimizer"], json!("eos"), "{latest}");
    assert_eq!(r["source"], json!("dvhub_optimizer"));
    assert_eq!(r["status"], json!("applied"));
    // Node speichert `JSON.stringify(inputJson)` in TEXT und gibt den Text zurück.
    let input: Value = serde_json::from_str(r["inputJson"].as_str().expect("inputJson als Text")).unwrap();
    assert_eq!(input["rulesCount"], json!(run.rules().len()), "{input}");
    assert!(r["inputJson"].as_str().unwrap().starts_with(r#"{"confidence":"#), "Schreibweise wie JSON.stringify: {}", r["inputJson"]);
    assert!(r["id"].is_u64(), "id als ganze Zahl wie Node `Number(run.id)`: {}", r["id"]);
    let plan = r["seriesByKey"]["battery_power_w"].as_array().unwrap();
    assert_eq!(plan.len(), 48, "48 Stunden Plan-Leistung");
    assert!(!serde_json::to_string(&r["seriesByKey"]["battery_power_w"][0]["value"]).unwrap().contains(".0"));
    assert!(plan.iter().any(|p| p["value"].as_f64().unwrap() != 0.0), "Plan ohne Leistung");
    for k in ["price_import_ct_kwh", "pv_power_w"] {
        assert!(r["seriesByKey"][k].as_array().is_some_and(|a| !a.is_empty()), "Reihe {k} fehlt: {}", r["seriesByKey"]);
    }
    let start = dvhub_optimizer::jsdate::date_parse(plan[0]["ts"].as_str().unwrap()).unwrap();
    assert_eq!(start % 3_600_000, 0, "volle Stunde");
    let (_, cold) = call(&run.ctx, "GET", "/api/forecast/inspector/optimizer-cold", "").await;
    assert_eq!(cold["isStale"], json!(false), "{cold}");
    // Alte Anlagen haben JSONB statt TEXT (Kopie der .60, 14.12.2026): schreiben geht, gelesen wird wie in Node das Objekt.
    {
        use dvhub_store::sql::Sql;
        db.batch(
            "ALTER TABLE optimizer_runs ALTER input_json TYPE jsonb USING input_json::jsonb,
                                        ALTER result_json TYPE jsonb USING result_json::jsonb",
        )
        .await
        .unwrap();
    }
    run.clock.advance(60_000);
    run.eos.run_optimization().await;
    assert!(run.events("optimizer_persist_error").is_empty(), "{:?}", run.events("optimizer_persist_error"));
    let (_, newer) = call(&run.ctx, "GET", "/api/optimizer/runs/latest?optimizer=eos", "").await;
    assert_ne!(newer["run"]["id"], r["id"], "neuer Lauf gespeichert");
    assert_eq!(newer["run"]["inputJson"]["rulesCount"], json!(run.rules().len()), "{}", newer["run"]["inputJson"]);
    assert_eq!(cold["optimizer"], json!("eos"));
    assert_eq!(cold["lastRunAt"], r["runStartedAt"]);
    let (_, none) = call(&run.ctx, "GET", "/api/optimizer/runs/latest?optimizer=internal", "").await;
    assert_eq!(none, json!({"ok": true, "run": null}));
    db.close();
}

struct Bridge(Value);
#[async_trait]
impl dvhub_core::ports::EvccBridgePort for Bridge {
    fn status(&self) -> Value {
        json!({"enabled": true})
    }
    async fn apply(&self) -> Value {
        self.0.clone()
    }
}

struct Outlook(f64);
impl dvhub_core::ports::PriceOutlookPort for Outlook {
    fn horizon_outlook_end_ms(&self, epex: Option<&Value>, _now_ms: f64) -> Option<f64> {
        assert_eq!(epex, Some(&json!([{"ts": 1, "ct_kwh": 2}])), "Port bekommt state.epex.data");
        Some(self.0)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn evcc_apply_und_prognose_ende_ueber_die_ports() {
    // `POST /api/integration/evcc/eos/apply` → `bridge.apply()`, 200 bei ok sonst 409, Protokoll
    // `eos_evcc_apply`; `/api/eos/plan` `horizonHint` mit dem Prognose-Ende aus dem Preis-Port.
    let rec = recs().into_iter().next().unwrap();
    for (answer, code) in [(json!({"ok": true, "applied": 1}), 200), (json!({"ok": false, "skipped": "no_plan"}), 409)] {
        let a = answer.clone();
        let end = (rec.now + 7 * 24 * 3_600_000) as f64;
        let run = start_with(cfg_for(&rec, false), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("ports"), None, move |ctx| {
            ctx.ports.evcc_bridge.install(Arc::new(Bridge(a)));
            ctx.ports.price_outlook.install(Arc::new(Outlook(end)));
            ctx.state.writer(Slice::Epex).unwrap().set(json!({"data": [{"ts": 1, "ct_kwh": 2}]}));
        })
        .await;
        dvhub_optimizer::routes::register(&run.ctx, run.svc.clone());
        let (s, v) = call(&run.ctx, "POST", "/api/integration/evcc/eos/apply", "").await;
        assert_eq!((s, v), (code, answer.clone()));
        let ev = run.events("eos_evcc_apply");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0]["ok"], json!(code == 200));
        assert_eq!(ev[0]["error"], if code == 200 { Value::Null } else { json!("no_plan") });
        run.drive(2 * 3_600_000).await;
        let (_, plan) = call(&run.ctx, "GET", "/api/eos/plan", "").await;
        let opt = run.ctx.state.get(Slice::Optimizer);
        let want =
            dvhub_optimizer::eos_horizon_hint::horizon_hint_for(&cfg_for(&rec, false), Some(&opt), Some(end), run.clock.now_ms() as f64);
        assert!(!want.is_null(), "Prognose-Ende weit genug für einen Hinweis");
        assert_eq!(plan["horizonHint"], want, "{}", plan["horizonHint"]);
    }
}

// --- Routen (Teil 7) über den laufenden Dienst ----------------------------------------------------------------------

async fn call(ctx: &Ctx, method: &str, uri: &str, body: &str) -> (u16, Value) {
    let path = uri.split('?').next().unwrap();
    let routes = dvhub_optimizer::routes::all();
    let def = routes
        .iter()
        .find(|d| d.meta.method.as_str() == method && d.meta.path.as_str() == path)
        .unwrap_or_else(|| panic!("Route {method} {path} fehlt"));
    let req = http::Request::builder().method(method).uri(uri).body(axum::body::Body::from(body.to_string())).unwrap();
    let resp = def.handler.call(req, ctx.clone()).await;
    let status = resp.status().as_u16();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 24).await.unwrap();
    (status, serde_json::from_slice(&b).unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routen_zeigen_den_plan_des_dienstes() {
    let rec = recs().into_iter().next().unwrap();
    let run = start(cfg_for(&rec, false), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("routen")).await;
    // Ohne Anmeldung: wie Node ohne `ctx.optimizerService`.
    let (s, v) = call(&run.ctx, "GET", "/api/optimizer/status", "").await;
    assert_eq!((s, v), (200, json!({"enabled": false, "error": "Optimizer service not initialized"})));
    dvhub_optimizer::routes::register(&run.ctx, run.svc.clone());
    // Vor dem ersten Abgleich: EOS an, Monitor noch `unknown` → nicht erreichbar, keine Ausgabe (Node Z. 7281).
    let (s, v) = call(&run.ctx, "GET", "/api/eos/plan", "").await;
    assert_eq!(s, 200);
    assert_eq!(
        (v["available"].clone(), v["reason"].clone(), v["output"].clone(), v["eos"]["status"].clone()),
        (json!(false), json!("eos_not_answering"), Value::Null, json!("unknown"))
    );
    run.drive(2 * 3_600_000).await;
    assert_eq!(run.eos.optimizer_state()["source"], json!("eos"));
    // Status: Zustand des Dienstes, Fähigkeiten wie eine OHMRAKEL42-Erkennung.
    let (s, st) = call(&run.ctx, "GET", "/api/optimizer/status", "").await;
    assert_eq!(s, 200);
    assert_eq!(st["source"], json!("eos"));
    assert_eq!(
        (st["eos"]["flavor"].clone(), st["eos"]["reachable"].clone(), st["eos"]["supported"].clone()),
        (json!("ohmrakel42"), json!(true), json!(true))
    );
    assert!(st["eos"]["detectedAt"].is_number());
    // Plan: Zeilen der letzten Lösung, gekürzt auf `rows`, Laufdauer, Steuerzeitraum.
    let latest = run.svc.latest_solution.lock().unwrap().clone().unwrap();
    let total = latest.0["rows"].as_array().unwrap().len();
    assert!(total > 5, "{total}");
    let (s, p) = call(&run.ctx, "GET", "/api/eos/plan?rows=5", "").await;
    assert_eq!(s, 200);
    assert_eq!((p["available"].clone(), p["reason"].clone()), (json!(true), Value::Null));
    assert_eq!(p["output"]["rows"].as_array().unwrap().len(), 5);
    assert_eq!((p["output"]["truncated"].clone(), p["output"]["totalCount"].clone()), (json!(true), json!(total)));
    assert_eq!(p["output"]["rows"][0], latest.0["rows"][0]);
    assert_eq!(p["plan"]["current"], json!(true));
    assert!(p["run"]["lastDurationS"].is_number(), "{}", p["run"]);
    assert_eq!(p["eos"]["status"], json!("up"));
    assert!(p.get("ohmNotice").is_some());
    // `rows` ungültig/0 → 300, über 768 → 768 (Node `Math.min(Math.max(Number(rows) || 300, 1), 8*24*4)`).
    let (_, p0) = call(&run.ctx, "GET", "/api/eos/plan?rows=abc", "").await;
    assert_eq!(p0["output"]["rows"].as_array().unwrap().len(), total.min(300));
    // Inspektor: Ablage (übernommener Plan) und Lösung, Fenster geprüft.
    let (s, _) = call(&run.ctx, "GET", "/api/forecast/inspector/eos?from=2026-01-01T00:00:00Z", "").await;
    assert_eq!(s, 400);
    let (s, _) = call(&run.ctx, "GET", "/api/forecast/inspector/eos?from=2026-01-01T00:00:00Z&to=2026-01-09T00:00:00Z", "").await;
    assert_eq!(s, 400, "über 7 Tage");
    let (s, i) = call(&run.ctx, "GET", "/api/forecast/inspector/eos?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z", "").await;
    assert_eq!(s, 200);
    assert_eq!((i["ok"].clone(), i["available"].clone(), i["pull"]["ok"].clone()), (json!(true), json!(true), json!(true)));
    assert_eq!(i["pull"]["slots"].as_array().unwrap().len(), run.eos.stored_plan().unwrap().schedule.len());
    assert!(i["push"]["payloadSummary"]["priceSlotCount"].as_u64().unwrap() > 0);
    assert_eq!(i["output"], latest.0);
    assert_eq!(i["operator"]["allowGridCharge"], json!(false));
    // EOS-Status und DV-EOS-Karte.
    let (_, es) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!(
        (es["ok"].clone(), es["status"].clone(), es["reachable"].clone(), es["restart"].clone()),
        (json!(true), json!("up"), json!(true), Value::Null)
    );
    assert_eq!(es["solutionAt"], json!(latest.1));
    let (_, d) = call(&run.ctx, "GET", "/api/integrations/dveos", "").await;
    assert_eq!((d["enabled"].clone(), d["reachable"].clone(), d["monitor"]["status"].clone()), (json!(true), json!(true), json!("up")));
    // Abgleich von Hand: Zweig OHMRAKEL42.
    let (s, sy) = call(&run.ctx, "POST", "/api/eos/sync-from-dvhub", "").await;
    assert_eq!(s, 200, "{sy}");
    assert_eq!((sy["ok"].clone(), sy["ohmrakel42"].clone()), (json!(true), json!(true)));
    assert!(sy["results"]["devices/batteries"]["ok"] == json!(true), "{sy}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn monitor_vor_dem_ersten_abgleich_unknown() {
    // Node `createEosMonitor`: `status: 'unknown'`, `engine`/`native` null, nicht erreichbar, bis EOS zum ersten Mal
    // geantwortet hat; im Prozess bis zum ersten gelungenen Abgleich.
    let rec = recs().into_iter().next().unwrap();
    let run = start(cfg_for(&rec, false), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("unknown")).await;
    dvhub_optimizer::routes::register(&run.ctx, run.svc.clone());
    let (s, st) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!(s, 200);
    assert_eq!(st["status"], json!("unknown"), "{st}");
    assert_eq!(st["reachable"], json!(false));
    assert!(st["engine"].is_null() && st["native"].is_null(), "{st}");
    run.drive(2 * 3_600_000).await;
    let (_, st) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!(st["status"], json!("up"), "{st}");
    assert_eq!((st["reachable"].clone(), st["engine"].clone(), st["native"].clone()), (json!(true), json!("ohmrakel42"), json!(true)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn routen_eos_aus_und_dveos_adresse() {
    let rec = recs().into_iter().next().unwrap();
    let mut cfg = cfg_for(&rec, false);
    cfg["optimizer"]["eosProxy"]["enabled"] = json!(false);
    let run = start(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("routen-aus")).await;
    dvhub_optimizer::routes::register(&run.ctx, run.svc.clone());
    let (_, p) = call(&run.ctx, "GET", "/api/eos/plan", "").await;
    assert_eq!(p, json!({"ok": true, "available": false, "reason": "eos_off", "output": null}));
    let (_, i) = call(&run.ctx, "GET", "/api/forecast/inspector/eos?from=2026-01-01T00:00:00Z&to=2026-01-01T01:00:00Z", "").await;
    assert_eq!(
        i,
        json!({"ok": true, "available": false, "reason": "eos_off", "window": {"from": "2026-01-01T00:00:00Z", "to": "2026-01-01T01:00:00Z"}})
    );
    let (_, es) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!((es["status"].clone(), es["enabled"].clone(), es["reachable"].clone()), (json!("disabled"), json!(false), json!(false)));
    // DV-EOS-Adresse: http nur Heimnetz/Loopback, https überall (SSRF-Regel wie Node).
    for (url, ok) in [
        ("http://8.8.8.8:8503", false),
        ("ftp://192.168.1.2", false),
        ("kein url", false),
        ("http://192.168.1.81:8503/", true),
        ("https://eos.example.org", true),
        ("http://localhost:8503", true),
        // S13-Planer P2: Zugangsdaten in der Adresse werden abgelehnt (Node nimmt sie an).
        ("https://benutzer:geheim@eos.example.org", false),
    ] {
        let (s, v) = call(&run.ctx, "POST", "/api/integrations/dveos", &json!({"url": url}).to_string()).await;
        if ok {
            // Ohne Konfig-Schreiber (Test) scheitert das Speichern – geprüft wird nur, dass die Adresse durchkommt.
            assert_ne!(v["error"], json!("invalid_eos_proxy_url"), "{url}: {s} {v}");
        } else {
            assert_eq!((s, v), (400, json!({"ok": false, "error": "invalid_eos_proxy_url"})), "{url}");
        }
    }
    let (s, v) = call(&run.ctx, "POST", "/api/integrations/dveos", "{kaputt").await;
    assert_eq!((s, v), (400, json!({"ok": false, "error": "invalid json"})));
    let (s, v) = call(&run.ctx, "POST", "/api/integrations/dveos", r#"{"url": 5}"#).await;
    assert_eq!((s, v), (400, json!({"ok": false, "error": "url required"})));
}

/// Tarif-Modell-Port (P09b-5): die echten Tarif-Funktionen aus `dvhub-prices` (so wie `RuntimeTariffModel`) – die Zone
/// kommt als Parameter (`tz`), die alte Signatur ohne Zone fällt auf Berlin zurück (`config-model.js`: `options.timeZone || BERLIN_TIME_ZONE`).
struct TzTariff;
impl dvhub_core::ports::TariffModel for TzTariff {
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(
        &self,
        ts: &str,
        market_ct_kwh: Option<f64>,
        tz: &str,
        pricing: &Value,
    ) -> Option<f64> {
        let row = json!({"ts": ts, "ct_kwh": market_ct_kwh});
        let store = dvhub_prices::price_store::ProviderStore::default();
        dvhub_prices::user_energy_pricing::resolve_user_import_price_ct_kwh_for_slot(&store, Some(&row), pricing, tz)
    }
    fn resolve_user_import_price_ct_kwh_for_slot(&self, ts: &str, market_ct_kwh: Option<f64>, pricing: &Value) -> Option<f64> {
        self.resolve_user_import_price_ct_kwh_for_slot_with_tz(ts, market_ct_kwh, "Europe/Berlin", pricing)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eos_push_bezugspreis_rechnet_in_optimizer_zeitzone() {
    // Rest von P09b-5 (Erledigt): Node `eos-forecast-bridge.js:1569` liest `const tz = cfg?.optimizer?.timezone ||
    // 'Europe/Berlin'` und reicht die Zone an den Tarif weiter (:1595–1598, `resolveUserImportPriceCtKwhForSlot(…,
    // { timeZone: tz })`). Zeitzonen-Tarif mit Grenze 18:00 Ortszeit (Fenster 18:00–22:00): der Winter-Slot
    // 17:00 UTC liegt in London VOR der Grenze (17:00 Ortszeit → 30 ct), in Berlin NACH der Grenze
    // (18:00 Ortszeit → 40 ct); die an EOS geschickte elecprice-Reihe muss daher in London-Zeit rechnen.
    let rec = recs().into_iter().next().unwrap();
    let mut cfg = cfg_for(&rec, false);
    // `Ctx::for_tests` wendet `apply_system_time_zone` an (Node `server.js:280`, dvhub-config/src/system_timezone.rs:44-52):
    // maßgeblich ist `schedule.timezone`, das überschreibt `optimizer.timezone` (sonst greift der Fallback Europe/Berlin).
    cfg["schedule"] = json!({"timezone": "Europe/London"});
    cfg["optimizer"]["timezone"] = json!("Europe/London");
    cfg["userEnergyPricing"] = json!({
        "mode": "fixed",
        "fixedGrossImportCtKwh": 30.0,
        "usesParagraph14aModule3": true,
        "module3Windows": {"abends": {"enabled": true, "start": "18:00", "end": "22:00", "priceCtKwh": 40.0, "label": "abends"}},
    });
    // Winter (Januar): London ist UTC, Berlin UTC+1. Der Roh-Spot (20 ct) ist von beiden Tarifpreisen (30/40) klar
    // unterscheidbar – „Tarif angewandt“ ist damit eigenständig prüfbar.
    let at = |h: i64| dvhub_optimizer::jsdate::date_parse(&format!("2026-01-14T{h:02}:00:00Z")).unwrap();
    let iso = dvhub_optimizer::jsdate::iso;
    let now = at(16);
    let mut price_slots = Vec::new();
    let mut t = now;
    while t <= at(20) {
        price_slots.push(json!({"start": iso(t), "end": iso(t + 900_000), "ctKwh": 20.0}));
        t += 900_000;
    }
    let fc = json!({"pv": {"slots": []}, "load": {"slots": []}, "price": {"slots": price_slots}});
    let run = start_with(cfg, now, Some(rec.soc), fc, data_dir("tzpush"), None, |ctx| {
        ctx.ports.tariff_model.install(Arc::new(TzTariff));
    })
    .await;
    let res = run.eos.push().await;
    let pushed = res["pushed"].as_array().expect("pushed");
    assert!(pushed.iter().any(|p| p.as_str().is_some_and(|s| s.starts_with("ElecPriceImport"))), "kein elecprice-Push: {res}");
    // Zurückgelesene Reihe aus dem Kern: `GET /v1/prediction/series` (`{ data: { ts: ct/100/1000 } }`).
    let r = run.eos.engine.handle("GET", "/v1/prediction/series?key=elecprice_marketprice_wh", None, run.clock.now_ms());
    assert_eq!(r.status, 200, "Reihe nicht lesbar");
    let body = r.body.expect("Antwort des Kerns");
    let data = body["data"].as_object().expect("data").clone();
    let ms_of = |k: &str| dvhub_optimizer::jsdate::date_parse(k);
    let ct_at = |ms: i64| data.iter().find(|(k, _)| ms_of(k) == Some(ms)).and_then(|(_, v)| v.as_f64());
    let kwh = |ct: f64| ct / 100.0 / 1000.0;
    // Vor der Grenze in beiden Zonen (London 16:00, Berlin 17:00): 30 ct.
    assert_eq!(ct_at(now), Some(kwh(30.0)), "16:00 UTC: {data:?}");
    // Der Winter-Slot 17:00 UTC: in London vor der Grenze (30 ct); ohne Zonenmitgabe (Berlin fest) stünde hier
    // 40 ct (Berlin 18:00, nach der Grenze).
    assert_eq!(ct_at(at(17)), Some(kwh(30.0)), "17:00 UTC in London vor der Grenze: {data:?}");
    // Nach der Grenze in beiden Zonen (London/Berlin ≥ 18:00 Ortszeit): 40 ct.
    assert_eq!(ct_at(at(19)), Some(kwh(40.0)), "19:00 UTC nach der Grenze: {data:?}");
    assert_eq!(ct_at(at(20)), Some(kwh(40.0)), "20:00 UTC nach der Grenze: {data:?}");
}

/// Node `eos-restarter.js:133` + `routes-api.js:6048`: Stand des Neustart-Bausteins steht in `GET /api/eos/status`
/// (`restart`) und in `GET /api/optimizer/status` (`eosRestart`); den Geräte-Plan der Brücke zeigt der Status als
/// `devicePlan` (Bank 13.12.: beides fehlte).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_zeigt_neustart_baustein_und_geraeteplan() {
    let rec = recs().into_iter().next().unwrap();
    let run = start(cfg_for(&rec, false), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("status-neustart")).await;
    dvhub_optimizer::routes::register(&run.ctx, run.svc.clone());
    let (_, st) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!(st["restart"], Value::Null, "ohne Baustein null");
    dvhub_optimizer::eos_restart::install_default(&run.ctx);
    *run.svc.device_plan.lock().unwrap() = Some(json!([]));
    let (_, st) = call(&run.ctx, "GET", "/api/eos/status", "").await;
    assert_eq!(st["restart"]["mode"], json!("in_process"), "{st}");
    assert!(st["restart"]["canRestart"].is_boolean(), "{st}");
    let (_, os) = call(&run.ctx, "GET", "/api/optimizer/status", "").await;
    assert_eq!(os["eosRestart"]["mode"], json!("in_process"), "{os}");
    assert_eq!(os["devicePlan"], json!([]), "{os}");
}

// ---------------------------------------------------------------------------------------------------------------------
// S13-8: planbares Gerät Ende zu Ende (Konfig → Abgleich → OHMRAKEL-Lauf → Lösung → Geräte-Brücke → Attrappen-Shelly)
// ---------------------------------------------------------------------------------------------------------------------

use dvhub_gate::{EventOut, Policies, ReadBack, Settings, SinkError, TargetClass, WireOp};
use dvhub_record::write::{Impl, Mode, WriteEvent};

const GATE_NOW_MS: i64 = 1_700_000_000_000;

/// Attrappe-Shelly: antwortet auf jedes `GET` mit `200 {"on":true,…}` (parsefähig für `poll_shelly`) und
/// zeichnet die Anfragepfade auf. `127.0.0.1` besteht die Adressregel des Geräte-Dienstes selbst
/// (`crates/dvhub-devices/src/devices.rs` `is_private_host`).
fn fake_shelly() -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").expect("Port");
    let host = listener.local_addr().expect("Adresse").to_string();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let server_log = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let log = Arc::clone(&server_log);
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().expect("Duplikat"));
                let mut line = String::new();
                // Lesefehler oder EOF (`Ok(0)`): die Zeile bleibt leer, die Anfrage ist unvollständig.
                if reader.read_line(&mut line).is_err() || line.is_empty() {
                    return;
                }
                // Köpfe bis zur leeren Zeile verwerfen.
                loop {
                    let mut head = String::new();
                    match reader.read_line(&mut head) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if head == "\r\n" || head == "\n" => break,
                        Ok(_) => {}
                    }
                }
                if let Some(path) = line.split_whitespace().nth(1) {
                    log.lock().expect("Aufzeichnung").push(path.to_string());
                }
                let body = "{\"on\":true,\"apower\":12.5,\"aenergy\":{\"total\":100}}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).and_then(|()| stream.flush());
            });
        }
    });
    (host, log)
}

/// Roh-Writes bringen ihren eigenen Sendeaufruf mit (`dvhub_gate::RawCall::send`) — die Tor-Senke wird nie
/// gebraucht (wie im Tor-Test `freier_schreibweg_hinter_gateport` von `dvhub-core`).
struct KeineSenke;

impl dvhub_gate::Sink for KeineSenke {
    async fn write(&self, _: &WireOp) -> Result<(), SinkError> {
        Err(SinkError::NotSent("Roh-Weg sendet selbst".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
}

struct Leer;

impl EventOut for Leer {
    fn emit(&self, _: &WriteEvent) {}
}

/// Echtes, schreibendes Tor mit nur der Freigabestufe `devices` (`dvhub serve` gibt sie frei); die Punkte
/// meldet das Gerät selbst an (`dvhub-devices/src/gate_raw.rs` `GateDevice::admit`) und öffnet seine Freigabe.
fn schreib_tor() -> dvhub_core::GateHandle {
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: [TargetClass::Devices].into_iter().collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    Arc::new(dvhub_gate::Gate::new(KeineSenke, dvhub_core::FakeClock::new(GATE_NOW_MS), Arc::new(Leer), settings, Policies::default()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn planbares_geraet_ende_zu_ende() {
    use dvhub_core::{Phase, Supervisor};
    let _ = Phase::Services;
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let (host, wire) = fake_shelly();
    let mut cfg = cfg_for(&rec, true);
    cfg["devices"] = json!([{
        "id": "dw-1", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
        "shelly": {"host": host}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"},
        "plan": {"energyWh": 1000, "durationH": 2}
    }]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet"), None, |ctx| {
        ctx.gate = schreib_tor();
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    // Geräte-Dienst und Brücke wie `serve`: die Brücke teilt die Speicher des Optimierer-Dienstes.
    let bridge = dvhub_optimizer::eos_device_bridge::DeviceBridgeService::with_all_stores(
        run.svc.latest_solution.clone(),
        run.svc.device_plan.clone(),
        run.svc.appliance_cycles.clone(),
    );
    let mut sup = Supervisor::new();
    sup.extend(dvhub_devices::services(&run.ctx));
    sup.add(Arc::new(bridge));
    for s in sup.start_all(&run.ctx).await {
        assert!(matches!(s.outcome, dvhub_core::service::StepOutcome::Ok), "Dienst {s:?}");
    }
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["source"], json!("eos"), "kein EOS-Plan: {}", opt["eosRun"]);
    // Konfiguration: das Gerät steht im Rust-Kern, die Zuordnung im Optimierer-Zustand.
    assert_eq!(opt["eosApplianceIdMap"], json!({"appl_dw_1": "dw-1"}));
    let eng = run.eos.engine.effective_config();
    assert_eq!(eng["devices"]["home_appliances"]["appl_dw_1"]["consumption_wh"], json!(1000), "{}", eng["devices"]["home_appliances"]);
    // Lösung: das Gerät hat Laufzeit.
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.expect("Lösung");
    let rows = sol["rows"].as_array().expect("Zeilen");
    let on: Vec<i64> = rows
        .iter()
        .filter(|r| r["appliances"]["appl_dw_1_energy_wh"].as_f64().is_some_and(|v| v > 0.0))
        .map(|r| dvhub_optimizer::jsdate::date_parse(r["ts_utc"].as_str().unwrap()).unwrap())
        .collect();
    assert!(!on.is_empty(), "Gerät läuft in keinem Slot der Lösung: {}", rows.first().unwrap_or(&Value::Null));
    let (first, last) = (*on.first().unwrap(), *on.last().unwrap());
    let sets =
        |on: bool| wire.lock().unwrap().iter().filter(|p| p.starts_with("/rpc/Switch.Set") && p.contains(&format!("on={on}"))).count();
    // Die Brücke nimmt nur Lösungen bis 30 min Alter (Node `EOS_SOLUTION_MAX_AGE_MS`). Der Lauf lag am Anfang des
    // Horizonts, das Fenster liegt später: die Lösung gilt so, als käme sie zur jeweiligen Zeit frisch aus dem
    // nächsten Lauf (gleiche Lösung, Alter = jetzt).
    let fresh = |at: i64| *run.svc.latest_solution.lock().unwrap() = Some((sol.clone(), at));
    // Der 30-s-Takt der Brücke läuft in echter Zeit mit. Auf langsamen Rechnern (qemu) kommt er vor dem Fenster dran und
    // schaltet einmal vorsorglich AUS (Node eos-device-bridge.js:196) — gezählt wird deshalb ab hier. Die Lösung wird vor
    // der Uhr gesetzt, damit kein Takt mit neuer Uhr und alter Lösung dazwischenkommt.
    assert_eq!(sets(true), 0, "EIN vor dem Fenster: {:?}", wire.lock().unwrap());
    // Im Fenster: EIN am Attrappen-Shelly.
    fresh(first + 60_000);
    run.clock.set(first + 60_000);
    let r = run.ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(sets(true), 1, "EIN erwartet: {:?}", wire.lock().unwrap());
    // Nach dem Fenster: AUS (zur richtigen Zeit, nicht früher).
    let off_before = sets(false);
    assert!(off_before <= 1, "AUS im Fenster: {:?}", wire.lock().unwrap());
    fresh(last + 15 * 60_000 + 60_000);
    run.clock.set(last + 15 * 60_000 + 60_000);
    let r = run.ctx.ports.device_bridge.get().apply().await;
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(sets(false) - off_before, 1, "AUS erwartet: {:?}", wire.lock().unwrap());
    // Erledigter Durchlauf: EIN → AUS zählt als ein Lauf heute (Node `trackCycle`), der nächste Push meldet ihn
    // als `<eosId>.cycles_completed` an OHMRAKEL, und das Gerät hat keine Frist mehr (Node `collectPlanningDeadlines`).
    assert_eq!(run.svc.appliance_cycles.lock().unwrap().clone().unwrap()["appl_dw_1"], json!(1));
    let cfg = run.ctx.config.effective();
    let fristen = run.ctx.ports.appliances.get().appliance_deadlines(&cfg, &json!({"appl_dw_1": 1}), run.clock.now_ms() as f64);
    assert!(fristen.is_empty(), "{fristen:?}");
    run.eos.push().await;
    let keys = run.eos.engine.handle("GET", "/v1/measurement/keys", None, run.clock.now_ms());
    assert!(keys.body.unwrap().to_string().contains("appl_dw_1.cycles_completed"));
}

/// A-P09-37: Der laufende Geräte-Lauf wird dem Planer gemeldet (`<eosId>.run_started_at`). Drei Planungen im Abstand von
/// 15 min mitten im Lauf (Brücke → Push → Kern) sehen denselben Beginn und dasselbe Ende: der Lauf wird weder neu
/// gestartet noch abgebrochen. Rot ohne die Meldung: der Kern kennt keinen laufenden Lauf (`pinned_start` ist `None`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn laufender_geraetelauf_bleibt_ueber_mehrere_planungen_gleich() {
    use dvhub_core::{Phase, Supervisor};
    let _ = Phase::Services;
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let (host, _wire) = fake_shelly();
    let mut cfg = cfg_for(&rec, true);
    cfg["devices"] = json!([{
        "id": "dw-1", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
        "shelly": {"host": host}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"},
        "plan": {"energyWh": 1000, "durationH": 2}
    }]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet-lauf"), None, |ctx| {
        ctx.gate = schreib_tor();
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    let bridge = dvhub_optimizer::eos_device_bridge::DeviceBridgeService::with_all_stores(
        run.svc.latest_solution.clone(),
        run.svc.device_plan.clone(),
        run.svc.appliance_cycles.clone(),
    );
    let mut sup = Supervisor::new();
    sup.extend(dvhub_devices::services(&run.ctx));
    sup.add(Arc::new(bridge));
    for s in sup.start_all(&run.ctx).await {
        assert!(matches!(s.outcome, dvhub_core::service::StepOutcome::Ok), "Dienst {s:?}");
    }
    run.drive(2 * 3_600_000).await;
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.expect("Lösung");
    let first = sol["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["appliances"]["appl_dw_1_energy_wh"].as_f64().is_some_and(|v| v > 0.0))
        .map(|r| dvhub_optimizer::jsdate::date_parse(r["ts_utc"].as_str().unwrap()).unwrap())
        .min()
        .expect("Gerät läuft in der Lösung");
    let fresh = |at: i64| *run.svc.latest_solution.lock().unwrap() = Some((sol.clone(), at));
    let soc: serde_json::Map<String, Value> = serde_json::from_value(json!({"battery1": rec.soc})).unwrap();
    let appliance_task = |at: i64| {
        let task = run.eos.engine.task(&soc, at).expect("Aufgabe");
        let i = task.appliance_ids.iter().position(|id| id == "appl_dw_1");
        (task.clone(), i)
    };
    // Beginn: 20 s nach dem Slotbeginn schaltet die Brücke EIN; der Beginn ist die Slotgrenze des Plans, nicht der Takt
    // (sonst liefe das Ende, Beginn + Dauer, in einen Slot zu viel hinein; Befund 17fcd00cf P1).
    let began = first + 20_000;
    let start_ms = first;
    run.clock.set(began);
    fresh(began);
    assert_eq!(run.ctx.ports.device_bridge.get().apply().await["ok"], json!(true));
    assert_eq!(
        run.svc.appliance_cycles.lock().unwrap().clone().unwrap()[dvhub_optimizer::eos_device_bridge::RUN_STARTED_STORE_KEY]["appl_dw_1"],
        json!(start_ms / 1000)
    );
    // Drei Planungen im Abstand von 15 min: Brücke (hält EIN) → Push (meldet den Beginn) → Kern.
    let mut seen = Vec::new();
    for k in 0..3 {
        let at = began + 5 * 60_000 + k * 15 * 60_000;
        run.clock.set(at);
        fresh(at);
        run.ctx.ports.device_bridge.get().apply().await;
        run.eos.push().await;
        let (task, i) = appliance_task(at);
        let i = i.unwrap_or_else(|| panic!("Planung {k}: Gerät fehlt in der Aufgabe: {:?}", task.appliance_ids));
        let model = &task.appliances[i].model;
        assert!(model.run_in_progress(), "Planung {k}: Lauf gilt nicht als laufend");
        seen.push((model.pinned_start, model.pinned_end));
    }
    assert_eq!(seen[0], (Some((start_ms / 1000) as f64), Some((start_ms / 1000) as f64 + 7200.0)), "{seen:?}");
    assert!(seen.iter().all(|s| *s == seen[0]), "Beginn und Ende bleiben gleich: {seen:?}");

    // A-P09-44: gleiche Kennung, anderer Shelly → der Planer vergisst den Lauf des alten Geräts.
    let at = began + 40 * 60_000;
    let mut lc = (*run.ctx.config.current()).clone();
    lc.effective_config["devices"][0]["endpoint"]["shellyDeviceId"] = json!("dw-neu");
    run.ctx.config.publish(lc);
    run.clock.set(at);
    fresh(at);
    run.ctx.ports.device_bridge.get().apply().await;
    run.eos.push().await;
    let (task, i) = appliance_task(at);
    let model = &task.appliances[i.expect("neues Gerät in der Aufgabe")].model;
    assert!(!model.run_in_progress() && model.reported_starts.is_empty(), "{:?}", model.reported_starts);
}

/// Ein Gerät, das nicht mehr ins Fenster passt (Frist in 10 min, 5 h Laufzeit), darf den Akku-Plan nicht verhindern
/// (Node: OHMRAKEL42 meldet für das Gerät eine Warnung, der Plan kommt trotzdem); mit Stornieren des Geräts
/// (Konfig leer) leert der nächste Abgleich `home_appliances` wieder und die Zuordnung.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unmoegliches_geraet_verhindert_den_akku_plan_nicht_und_entfernen_leert() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let local = rec.now + 600_000 + dvhub_types::zones::offset_ms(rec.now + 600_000, "Europe/Berlin");
    let hhmm = format!("{:02}:{:02}", (local / 3_600_000) % 24, (local / 60_000) % 60);
    let mut cfg = cfg_for(&rec, true);
    cfg["devices"] = json!([{
        "id": "dw-1", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
        "shelly": {"host": "127.0.0.1"}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"},
        "plan": {"energyWh": 1000, "durationH": 5, "deadline": hhmm}
    }]);
    let run = start_with(cfg.clone(), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet2"), None, |ctx| {
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["eosApplianceIdMap"], json!({"appl_dw_1": "dw-1"}));
    assert_eq!(opt["source"], json!("eos"), "Akku-Plan fehlt trotz Gerät: {} {}", opt["eosRun"], opt["eosOhm"]);
    assert!(opt["eosOhm"]["approved"].is_object(), "Plan nicht freigegeben: {}", opt["eosOhm"]);
    assert_eq!(opt["eosOhm"]["approved"]["applianceIds"], json!(["appl_dw_1"]));
    assert!(!run.rules().is_empty(), "keine Regeln");
    // Gerät entfernt: der nächste Abgleich leert Anzahl, Liste und Zuordnung.
    let mut lc = dvhub_core::empty_config(run.ctx.paths.state_file("config.json"));
    let mut cfg2 = cfg;
    cfg2["devices"] = json!([]);
    lc.effective_config = cfg2;
    run.ctx.config.publish(lc);
    run.eos.config_sync();
    let eng = run.eos.engine.effective_config();
    assert_eq!(eng["devices"]["home_appliances"], json!({}), "{}", eng["devices"]);
    assert_eq!(run.eos.optimizer_state()["eosApplianceIdMap"], json!({}));
}

/// Befund 06-ohm-dienst P1 (AUS-Signal eines Geräts schaltet ein anderes ein): `pumpe` und `pumpe_off_op_mode` ergeben
/// `appl_pumpe` und `appl_pumpe_off_op_mode`; Letzteres ist zugleich die AUS-Spalte der Pumpe. Python wertet nur
/// `<id>_run_op_mode` (`solution.py:646`). Die Einschaltfenster jedes Geräts müssen genau den Slots mit seiner
/// `_run_op_mode` = 1 entsprechen, nicht zusätzlich den AUS-Slots der Pumpe.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn aus_spalte_eines_geraets_schaltet_kein_anderes_ein() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let local = rec.now + 600_000 + dvhub_types::zones::offset_ms(rec.now + 600_000, "Europe/Berlin");
    let hhmm = format!("{:02}:{:02}", (local / 3_600_000) % 24, (local / 60_000) % 60);
    let mut cfg = cfg_for(&rec, true);
    let dev = |id: &str, plan: Value| {
        json!({
            "id": id, "name": id, "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
            "shelly": {"host": "127.0.0.1"}, "endpoint": {"type": "shelly", "shellyDeviceId": id}, "plan": plan
        })
    };
    cfg["devices"] = json!([
        dev("pumpe", json!({"energyWh": 1000, "durationH": 2})),
        dev("pumpe_off_op_mode", json!({"energyWh": 1000, "durationH": 5, "deadline": hhmm})),
    ]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet-kollision"), None, |ctx| {
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    let map = opt["eosApplianceIdMap"].clone();
    assert_eq!(map, json!({"appl_pumpe": "pumpe", "appl_pumpe_off_op_mode": "pumpe_off_op_mode"}));
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.expect("Lösung");
    let dispatch = dvhub_optimizer::eos_devices::parse_appliance_rows_dispatch(&sol["rows"], &map);
    let rows = sol["rows"].as_array().unwrap();
    for id in ["appl_pumpe", "appl_pumpe_off_op_mode"] {
        // Erwartet: genau die Slots mit `<id>_run_op_mode` = 1 (Python `solution.py:646`), je 15 min.
        let expected: i64 = rows.iter().filter(|r| r["appliances"][format!("{id}_run_op_mode")].as_f64() == Some(1.0)).count() as i64;
        let got: i64 = dispatch.get(id).map_or(0, |w| w.iter().map(|(s, e)| ((e - s) / 900_000.0).round() as i64).sum());
        assert!(expected > 0, "{id} läuft nicht im Plan");
        assert_eq!(got, expected, "{id}: Einschaltfenster weichen von `_run_op_mode` ab: {dispatch:?}");
    }
}

/// Befund 06-ohm-dienst P1-7: Ein Gerät, das frühestens nach dem Steuerhorizont starten darf (Horizont 3 h, frühester
/// Start in 5 h), ließ den ganzen Lauf mit 503 scheitern (Python `/v1/optimize` meldet das als Fehler). Der Akku-Plan muss
/// trotzdem entstehen; das Gerät bleibt ohne Lauf.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn geraet_nach_dem_horizont_verhindert_den_akku_plan_nicht() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let local = rec.now + dvhub_types::zones::offset_ms(rec.now, "Europe/Berlin");
    let later = local + 5 * 3_600_000;
    assert_eq!(later / 86_400_000, local / 86_400_000, "Testdaten: frühester Start muss am selben Ortstag liegen");
    let hhmm = format!("{:02}:{:02}", (later / 3_600_000) % 24, (later / 60_000) % 60);
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["eosControlHorizonMaxHours"] = json!(3);
    cfg["devices"] = json!([{
        "id": "dw-1", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
        "shelly": {"host": "127.0.0.1"}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"},
        "plan": {"energyWh": 1000, "durationH": 1, "earliestStart": hhmm}
    }]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet-nach-horizont"), None, |ctx| {
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert_eq!(opt["source"], json!("eos"), "Akku-Plan fehlt wegen des Geräts: {} {}", opt["eosRun"], opt["eosOhm"]);
    assert!(opt["eosOhm"]["approved"].is_object(), "Plan nicht freigegeben: {}", opt["eosOhm"]);
}

// ── Mehrere E-Autos (Plan MEHRERE-AUTOS.md) ──────────────────────────────────────────────────────────────────────

/// Zweites Auto: angemeldet mit festem Ladestand, Ziele fest; Ladeleistung, Stufen und Brücke vom echten Baustein.
struct CarStub {
    inner: Arc<dyn EvPlanInput>,
    soc: f64,
}
impl EvPlanInput for CarStub {
    fn items(&self) -> Vec<dvhub_core::ports::EvPlanItem> {
        Vec::new()
    }
    fn registration(&self, _cfg: &Value, _cs: bool, _plugged: Option<Value>, _now_ms: f64) -> Value {
        json!({"wanted": true, "register": true, "plugged": true, "onlyWhenPlugged": true, "mode": "plugged", "chargeStartAt": null})
    }
    fn targets(&self, _cfg: &Value, _d: Option<&Value>, _v: bool, _now_ms: f64) -> Value {
        json!({"minSocPct": 60, "maxSocPct": 90, "steps": null})
    }
    fn soc_for_eos(&self, _now_ms: f64) -> Option<Value> {
        Some(json!({"pct": self.soc}))
    }
    fn departure(&self, cfg: &Value, now_ms: f64) -> Value {
        self.inner.departure(cfg, now_ms)
    }
    fn effective_max_charge_w(&self, cfg: &Value) -> Option<f64> {
        self.inner.effective_max_charge_w(cfg)
    }
    fn charge_rates(&self, args: &Value) -> Vec<f64> {
        self.inner.charge_rates(args)
    }
    fn one_phase_charging_available(&self, cfg: &Value, lps: &[Value]) -> bool {
        self.inner.one_phase_charging_available(cfg, lps)
    }
    fn bridge_config(&self, cfg: &Value) -> Value {
        self.inner.bridge_config(cfg)
    }
}

/// Erstes Auto wie `Ev`, weitere Autos über die echten Bausteine von `dvhub-ev` (Config-Sicht), mit festem Zustand.
struct TwoCars {
    first: Arc<Ev>,
    real: Arc<dyn EvPlanInput>,
}
impl EvPlanInput for TwoCars {
    fn items(&self) -> Vec<dvhub_core::ports::EvPlanItem> {
        Vec::new()
    }
    fn registration(&self, c: &Value, s: bool, p: Option<Value>, n: f64) -> Value {
        self.first.registration(c, s, p, n)
    }
    fn targets(&self, c: &Value, d: Option<&Value>, v: bool, n: f64) -> Value {
        self.first.targets(c, d, v, n)
    }
    fn soc_for_eos(&self, n: f64) -> Option<Value> {
        self.first.soc_for_eos(n)
    }
    fn departure(&self, c: &Value, n: f64) -> Value {
        self.first.departure(c, n)
    }
    fn effective_max_charge_w(&self, c: &Value) -> Option<f64> {
        self.first.effective_max_charge_w(c)
    }
    fn charge_rates(&self, a: &Value) -> Vec<f64> {
        self.first.charge_rates(a)
    }
    fn one_phase_charging_available(&self, c: &Value, l: &[Value]) -> bool {
        self.first.one_phase_charging_available(c, l)
    }
    fn bridge_config(&self, c: &Value) -> Value {
        self.first.bridge_config(c)
    }
    fn extra_car_ids(&self, cfg: &Value) -> Vec<String> {
        self.real.extra_car_ids(cfg)
    }
    fn car_cfg(&self, car: &str, cfg: &Value) -> Option<Value> {
        self.real.car_cfg(car, cfg)
    }
    fn car_view(&self, car: &str, cfg: &Value) -> Option<Arc<dyn EvPlanInput>> {
        let inner = self.real.car_view(car, cfg)?;
        Some(Arc::new(CarStub { inner, soc: 30.0 }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn zwei_autos_gemeinsam_geplant() {
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let mut cfg = ev_cfg(&rec);
    cfg["optimizer"]["evCars"] = json!([{"loadpoint": 2, "evCapacityWh": 40000, "evMaxChargeW": 7360}]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("zweiautos"), None, |ctx| {
        let _ = dvhub_ev::services(ctx);
        let real = ctx.ports.ev_plan.get();
        let first = Arc::new(Ev {
            inner: real.clone(),
            register: true,
            targets: Mutex::new(json!({"minSocPct": 50, "maxSocPct": 90, "steps": null})),
        });
        ctx.ports.ev_plan.install(Arc::new(TwoCars { first, real }));
        ctx.ports.soc_hooks.install(Arc::new(Floor20));
    })
    .await;
    run.drive(2 * 3_600_000).await;
    let opt = run.eos.optimizer_state();
    assert!(opt["eosRun"]["lastError"].is_null(), "{}", opt["eosRun"]);
    assert_eq!(opt["eosEv"]["register"], json!(true));
    assert_eq!(opt["eosEvCars"]["ev22"]["decision"]["register"], json!(true), "{}", opt["eosEvCars"]);
    assert_eq!(opt["eosEvCars"]["ev22"]["targets"]["minSocPct"], json!(60));
    let c = run.eos.engine.effective_config();
    assert_eq!(engine_dev(&c, &["devices", "max_electric_vehicles"]), &json!(2));
    let cars = engine_dev(&c, &["devices", "electric_vehicles"]).as_object().unwrap();
    assert_eq!(cars.keys().collect::<Vec<_>>(), ["ev11", "ev22"]);
    assert_eq!(cars["ev22"]["profile_adjustment"]["nominal_capacity_wh"], json!(40000), "{}", cars["ev22"]);
    assert_eq!(cars["ev22"]["profile_adjustment"]["max_charge_power_w"], json!(7360), "{}", cars["ev22"]);
    assert_eq!(cars["ev11"]["profile_adjustment"]["nominal_capacity_wh"], json!(60000));
    assert_eq!(cars["ev22"]["min_soc_percentage"], json!(60));
    // Das Rücklesen stimmt mit dem Soll überein.
    assert!(run.eos.sync.read_back(None).is_empty(), "Rücklesen: {:?}", run.eos.sync.read_back(None));
    // Der Plan trägt beide Autos: Auto 1 wie bisher in den Spalten, Auto 2 unter evCars.
    let sol = run.ctx.ports.eos_solution.get().latest_solution().await.unwrap();
    let rows = sol["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["evSocPct"].is_number()), "Auto 1 ohne Ladestand im Plan");
    assert!(rows.iter().any(|r| r["evCars"]["ev22"]["socPct"].is_number()), "Auto 2 ohne Ladestand im Plan");
    let charged = rows.iter().any(|r| r["evCars"]["ev22"]["chargeFactor"].as_f64().is_some_and(|f| f > 0.0));
    assert!(charged, "Auto 2 (30 % → mind. 60 %) wird nie geladen");
    // Die Brücke des zweiten Autos bekommt ihre Spalten als evChargeFactor/evSocPct.
    let mapped = dvhub_ev::service::map_solution_to_car(sol.clone(), "ev22");
    assert!(mapped["rows"].as_array().unwrap().iter().any(|r| r["evChargeFactor"].as_f64().is_some_and(|f| f > 0.0)));
    assert!(mapped["rows"].as_array().unwrap().iter().all(|r| r.get("evLimitW").is_none()));
}

/// S13-Planer P1 „Neustart“: ein vor dem Neustart gestarteter Geräte-Lauf steht in der Zustandsdatei der Brücke. Der erste
/// EOS-Push nach dem Start (ohne dass die Brücke schon getaktet hat) meldet ihn als laufend; vorher rot: der Store war
/// leer, der Planer hätte das Gerät neu ansetzen können.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gespeicherter_geraetelauf_erreicht_den_ersten_push_nach_dem_neustart() {
    use dvhub_core::{Phase, Supervisor};
    let _ = Phase::Services;
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let (host, _wire) = fake_shelly();
    let mut cfg = cfg_for(&rec, true);
    cfg["devices"] = json!([{
        "id": "dw-1", "name": "Geschirrspüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
        "shelly": {"host": host}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"},
        "plan": {"energyWh": 1000, "durationH": 2}
    }]);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("geraet-neustart"), None, |ctx| {
        ctx.gate = schreib_tor();
        ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    })
    .await;
    // Zustandsdatei des Vorlaufs: das Gerät läuft seit 10 min.
    let began = rec.now - 10 * 60_000;
    let path = run.ctx.paths.state_file(dvhub_optimizer::eos_device_bridge::RUNS_STATE_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, json!({"day": null, "cycles": {}, "runs": {"dw-1": began}}).to_string()).unwrap();
    let bridge = dvhub_optimizer::eos_device_bridge::DeviceBridgeService::with_all_stores(
        run.svc.latest_solution.clone(),
        run.svc.device_plan.clone(),
        run.svc.appliance_cycles.clone(),
    );
    let mut sup = Supervisor::new();
    sup.extend(dvhub_devices::services(&run.ctx));
    sup.add(Arc::new(bridge));
    for s in sup.start_all(&run.ctx).await {
        assert!(matches!(s.outcome, dvhub_core::service::StepOutcome::Ok), "Dienst {s:?}");
    }
    run.drive(2 * 3_600_000).await;
    run.clock.set(rec.now + 5 * 60_000);
    run.eos.push().await;
    let soc: serde_json::Map<String, Value> = serde_json::from_value(json!({"battery1": rec.soc})).unwrap();
    let task = run.eos.engine.task(&soc, rec.now + 5 * 60_000).expect("Aufgabe");
    let i = task.appliance_ids.iter().position(|id| id == "appl_dw_1").expect("Gerät in der Aufgabe");
    let model = &task.appliances[i].model;
    assert!(model.run_in_progress(), "der gespeicherte Lauf gilt nicht als laufend: {:?}", model.pinned_start);
    assert_eq!(model.pinned_start, Some((began / 1000) as f64));
}

/// S13-Planer P1: EOS im laufenden Betrieb eingeschaltet. Die Neuplanung nach dem Speichern gleicht die Konfiguration
/// selbst ab (Node `eos-replan-after-save.js`), sonst antwortet der Lauf-Auslöser `inactive`, weil `eos.supported` fehlt.
/// Vorher rot: `supported` blieb ungesetzt bis zum nächsten Brückentakt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn einschalten_im_betrieb_gleicht_vor_der_neuplanung_ab() {
    let rec = recs().into_iter().next().unwrap();
    let mut cfg = cfg_for(&rec, false);
    cfg["optimizer"]["eosProxy"]["enabled"] = json!(false);
    let run = start(cfg.clone(), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("einschalten")).await;
    assert_ne!(run.eos.optimizer_state()["eos"]["supported"], json!(true));
    cfg["optimizer"]["eosProxy"]["enabled"] = json!(true);
    let mut lc = (*run.ctx.config.current()).clone();
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    run.ctx.config.publish(lc);
    run.eos.request_replan("config").await;
    assert_eq!(run.eos.optimizer_state()["eos"]["supported"], json!(true), "{}", run.eos.optimizer_state()["eos"]);
}

/// S13-Planer P1: eine GENETIC-Lösung, die nach der Frist fertig wird (Lauf als gescheitert gemeldet), wird nicht mehr
/// abgelegt und kann nicht als neuer Plan gelten. Vorher rot: die späte Lösung lag im Kern (Status 200).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verspaetete_genetic_loesung_wird_verworfen() {
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let cfg = local_native(genetic_cfg(&rec, true));
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("genetic-timeout"), Some(1), |_| {}).await;
    run.drive(2 * 3_600_000).await;
    assert!(run.events("eos_run_failed").iter().any(|e| e["error"] == json!("EOS request timed out")));
    for _ in 0..1200 {
        if !run.eos.kernel_busy() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!run.eos.kernel_busy(), "Kern nach 60 s noch belegt");
    let late = run.eos.genetic.handle("GET", "/v1/energy-management/optimization/solution", None, run.clock.now_ms());
    assert_eq!(late.status, 404, "späte GENETIC-Lösung wurde abgelegt");
    assert!(run.rules().is_empty());
}

/// S13-Planer P2: der Messpfad liefert `gridImportW`/`gridExportW` statt `gridPower`; der MiSpeL-Zähler muss daraus rechnen.
/// Vorher rot: Jahreseinspeisung blieb 0.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mispel_zaehler_rechnet_aus_bezug_und_einspeisung() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["mispel"] = json!({"mode": "abgrenzung", "pvKwp": 0.001});
    let run = start_full(
        cfg,
        rec.now,
        json!({"soc": rec.soc, "gridImportW": 0, "gridExportW": 6000}),
        rec.forecast.clone(),
        data_dir("mispel-flows"),
        None,
        |_| {},
    )
    .await;
    run.eos.run_optimization().await;
    run.clock.advance(10 * 60_000);
    run.eos.run_optimization().await;
    let m = run.eos.optimizer_state()["mispel"].clone();
    assert!((m["yearlyFeedInKwh"].as_f64().unwrap() - 1.0).abs() < 1e-9, "6 kW × 10 min = 1 kWh: {m}");
}

/// S13-Planer P2: eine erfolgreiche Neuplanung übernimmt ihre Lösung genau einmal (Lauf-Zähler +1), nicht zweimal über
/// `on_solution` und danach noch einmal über `request_replan`. Vorher rot: Zähler +2.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn neuplanung_uebernimmt_die_loesung_nur_einmal() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let run = start_with(cfg_for(&rec, true), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("replan-einmal"), None, |_| {}).await;
    run.drive(2 * 3_600_000).await;
    let count = |run: &Run| run.eos.optimizer_state()["runCount"].as_u64().unwrap_or(0);
    // Ruhe: laufende Anstöße der Zeitgeber abwarten.
    for _ in 0..400 {
        if !run.eos.trigger.is_running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    run.clock.advance(20 * 60_000);
    let before = count(&run);
    run.eos.request_replan("test").await;
    let after = count(&run);
    assert_eq!(after - before, 1, "Neuplanung zählt {} Läufe", after - before);
}

/// S13-Planer P2: nach dem Rückwechsel von GENETIC zu OHMRAKEL42 meldet `eos.engine.kind` wieder `ohmrakel42`, sobald ein Lauf
/// gelungen ist. Vorher rot: die GENETIC-Kennung blieb stehen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rueckwechsel_von_genetic_stellt_die_planerkennung_richtig() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let cfg = local_native(genetic_cfg(&rec, true));
    let run = start_with(cfg.clone(), rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("engine-zurueck"), None, |_| {}).await;
    run.drive(3 * 3_600_000).await;
    assert_eq!(run.eos.optimizer_state()["eos"]["engine"]["kind"], json!("genetic"));
    let mut back = cfg;
    back["optimizer"]["eosProxy"]["mode"] = json!("local");
    let mut lc = (*run.ctx.config.current()).clone();
    lc.raw_config = back.clone();
    lc.effective_config = back;
    run.ctx.config.publish(lc);
    run.clock.advance(3_600_000);
    run.eos.request_replan("modus").await;
    run.drive(3 * 3_600_000).await;
    let eng = run.eos.optimizer_state()["eos"]["engine"].clone();
    assert_eq!(eng["kind"], json!("ohmrakel42"), "{eng} {}", run.eos.optimizer_state()["eosRun"]);
}

/// S13-Planer P2: der Bus-Befehl `eos_forecast_push` (neue Day-Ahead-Preise) überträgt die Prognose sofort an EOS, nicht erst
/// mit dem nächsten Takt. Vorher rot: `lastEosPush` blieb stehen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn preis_befehl_stoesst_den_prognose_push_an() {
    use dvhub_core::bus::{Command, CommandOrigin};
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    // Dichter Takt: keine zusätzliche Neuplanung, die selbst einen Push auslöste.
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["eosEmsIntervalSec"] = json!(600);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("preis-push"), None, |_| {}).await;
    run.drive(2 * 3_600_000).await;
    for _ in 0..400 {
        if !run.eos.trigger.is_running() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let at_of = |run: &Run| run.eos.optimizer_state()["lastEosPush"]["at"].as_f64().unwrap_or(0.0);
    let before = at_of(&run);
    run.clock.advance(5 * 60_000);
    let now = run.clock.now_ms() as f64;
    let cmd = Command::new("eos_forecast_push", json!({"reason": "dayahead", "date": "2026-12-09"}), CommandOrigin::Internal("prices"));
    run.ctx.bus.call("optimizer", cmd, std::time::Duration::from_secs(2)).await.unwrap();
    for _ in 0..200 {
        if at_of(&run) >= now {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(at_of(&run) >= now, "kein Prognose-Push nach dem Preis-Befehl (vorher {before}, jetzt {})", at_of(&run));
}

/// S13-Planer P2: Einschränkungen von OHMRAKEL42 (hier: eingeschalteter EOS-Eigentakt) stehen nach dem Abgleich in
/// `eosOhm.limitations`. Vorher rot: das Feld fehlte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn abgleich_veroeffentlicht_die_einschraenkungen() {
    let rec = recs().into_iter().find(|r| r.name == "r011").unwrap();
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["eosFitnessCacheMaxEntries"] = json!(5000);
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("limitations"), None, |_| {}).await;
    run.eos.config_sync();
    let l = run.eos.optimizer_state()["eosOhm"]["limitations"].clone();
    assert!(l.as_array().is_some_and(|a| a.iter().any(|x| x["field"] == json!("fitness_cache_max_entries"))), "{l}");
}

/// Ladestand, den der Test wegnehmen kann.
struct SocSwitch(Arc<std::sync::atomic::AtomicBool>);
impl SocHooks for SocSwitch {
    fn planning_soc_pct(&self, v: &Value) -> Option<Value> {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) { None } else { v.get("soc").cloned() }
    }
}

/// T7-1: Ein Plan steht, danach scheitert jeder Lauf (Kern meldet 501, oder der Ladestand fehlt). Der alte Plan altert ab
/// seinem Lauf, gilt höchstens `eosPlanKeepHours` (Vorgabe 12 h) und nie über seinen letzten Slot hinaus; danach wartet
/// DVhub sichtbar auf EOS (`eosWaiting`), womit die Kleine Börsenautomatik übernimmt. Davor: bei jedem Durchgang „frisch“.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn alter_plan_gilt_nach_gescheiterten_laeufen_nicht_als_frisch() {
    const H: i64 = 3_600_000;
    for (what, keep_h) in [("501", None), ("ohne SoC", None), ("ohne SoC", Some(4)), ("ohne SoC", Some(0))] {
        let case = format!("{what}, Haltedauer {keep_h:?}");
        let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cfg = cfg_for(&rec, true);
        if let Some(h) = keep_h {
            cfg["optimizer"]["eosPlanKeepHours"] = json!(h);
        }
        let dir = data_dir(&format!("alt-{}-{keep_h:?}", what.len()));
        let hook = SocSwitch(gone.clone());
        let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), dir, None, move |ctx| {
            ctx.ports.soc_hooks.install(Arc::new(hook));
        })
        .await;
        run.drive(2 * H).await;
        let first = run.eos.stored_plan().unwrap();
        let t0 = run.clock.now_ms();
        assert!((t0 as f64 - first.at).abs() < 600_000.0, "{case}: Zeitpunkt des Laufs");
        // Beim Start, vor dem ersten Plan, wartet DVhub ebenfalls.
        let waited = run.events("eos_plan_waiting").len();
        let plan_end = first.schedule.iter().filter_map(|s| s["endTs"].as_f64()).fold(0.0, f64::max);
        if what == "501" {
            ohm_mit_waermequelle(&run)
        } else {
            gone.store(true, std::sync::atomic::Ordering::SeqCst)
        }
        // Ein Plan des laufenden Kerns gilt mindestens 3 h (Abstand zweier planmäßiger Läufe), auch bei Haltedauer 0.
        let keep_ms = (keep_h.unwrap_or(12).max(3) * H) as f64;
        let end = plan_end.min(first.at + keep_ms);
        assert!(end < (t0 + 14 * H) as f64, "{case}: Szenario zu kurz");
        for _ in 0..14 * 4 {
            run.clock.advance(H / 4);
            run.eos.tick().await;
            run.eos.run_optimization().await;
            let now = run.clock.now_ms() as f64;
            let o = run.eos.optimizer_state();
            let hours = (now - t0 as f64) / H as f64;
            assert_eq!(run.eos.stored_plan().unwrap().at, first.at, "{case}, {hours} h: alter Plan neu gestempelt");
            let waiting = now > end || now >= plan_end;
            assert_eq!(o["eosWaiting"], json!(waiting), "{case}, {hours} h (Plan bis {} h): {}", (end - t0 as f64) / H as f64, o["eosRun"]);
            assert_eq!(run.rules().is_empty(), waiting, "{case}, {hours} h: Regeln");
        }
        let events = run.events("eos_plan_waiting");
        assert_eq!(events.len(), waited + 1, "{case}: Meldung genau einmal");
        assert_eq!(events.last().unwrap()["fallback"], json!("Kleine Börsenautomatik"));
    }
}

/// Gegenprüfung P3-6: Springt die Wanduhr nach dem letzten Lauf zurück, altert der Plan trotzdem in echter Zeit. Davor bekam er bei
/// jedem Durchgang das Alter 0, bis die Uhr seinen Zeitpunkt wieder erreicht hatte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plan_altert_auch_nach_rueckwaerts_gestellter_uhr() {
    const H: i64 = 3_600_000;
    for back in [0i64, 1, 6] {
        let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut cfg = cfg_for(&rec, true);
        cfg["optimizer"]["eosPlanKeepHours"] = json!(4);
        let hook = SocSwitch(gone.clone());
        let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("uhr"), None, move |ctx| {
            ctx.ports.soc_hooks.install(Arc::new(hook));
        })
        .await;
        run.drive(2 * H).await;
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
        // `set` verstellt nur die Wanduhr, `advance` beide Uhren.
        run.clock.set(run.clock.now_ms() - back * H);
        let mut waited = None;
        for q in 1..=8 * 4 {
            run.clock.advance(H / 4);
            run.eos.tick().await;
            run.eos.run_optimization().await;
            if run.eos.optimizer_state()["eosWaiting"] == json!(true) {
                waited = Some(q as f64 / 4.0);
                break;
            }
            assert!(!run.rules().is_empty(), "{back} h zurück: Plan gilt noch");
        }
        assert!(waited.is_some_and(|h| (3.75..=4.5).contains(&h)), "{back} h zurück: wartet nach {waited:?} h statt 4 h");
    }
}

/// Gegenprobe: Kommt der Ladestand zurück, gilt der nächste Plan sofort wieder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nach_dem_warten_gilt_der_naechste_plan_wieder() {
    let rec = recs().into_iter().find(|r| r.name == "s016").unwrap();
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut cfg = cfg_for(&rec, true);
    cfg["optimizer"]["eosPlanKeepHours"] = json!(3);
    let hook = SocSwitch(gone.clone());
    let run = start_with(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("alt-zurueck"), None, move |ctx| {
        ctx.ports.soc_hooks.install(Arc::new(hook));
    })
    .await;
    run.drive(2 * 3_600_000).await;
    let first = run.eos.stored_plan().unwrap().at;
    let back = run.events("eos_plan_back").len();
    gone.store(true, std::sync::atomic::Ordering::SeqCst);
    run.clock.advance(4 * 3_600_000);
    run.eos.run_optimization().await;
    assert_eq!(run.eos.optimizer_state()["eosWaiting"], json!(true));
    gone.store(false, std::sync::atomic::Ordering::SeqCst);
    run.drive(2 * 3_600_000).await;
    assert_eq!(run.eos.optimizer_state()["eosWaiting"], json!(false), "{}", run.eos.optimizer_state()["eosRun"]);
    assert!(run.eos.stored_plan().unwrap().at >= first + 3.9 * 3_600_000.0);
    assert!(!run.rules().is_empty());
    assert_eq!(run.events("eos_plan_back").len(), back + 1);
}

/// Gegenprüfung P2-2: Ohne `allowGridDischarge` verwirft der Regeltakt jeden Verkauf aus dem Akku. Der Plan rechnet deshalb auch
/// nicht damit – sonst bleibt das Netzladen dafür stehen. Alle Aufnahmen; ohne den Schalter gilt dasselbe wie bei „aus“.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ohne_erlaubnis_plant_eos_keinen_akku_verkauf() {
    let (mut verkauf, mut geladen) = (0, [0.0_f64; 2]);
    for rec in recs() {
        for allow in [json!(false), Value::Null, json!(true)] {
            let mut cfg = cfg_for(&rec, true);
            cfg["optimizer"]["allowGridDischarge"] = allow.clone();
            let run = start(cfg, rec.now, Some(rec.soc), rec.forecast.clone(), data_dir("verkauf")).await;
            run.drive(2 * 3_600_000).await;
            let plan = run.eos.stored_plan().unwrap_or_else(|| panic!("{} {allow}: kein Plan", rec.name));
            assert!(plan.ohm_verified, "{} {allow}: Lösung geprüft", rec.name);
            let watt = |s: &Value| s["powerW"].as_f64().unwrap_or(0.0);
            let sell = plan.grid_setpoints.iter().filter(|s| s["planAction"] == "eos_grid_export").count();
            let charge: f64 = plan.grid_setpoints.iter().filter(|s| s["planAction"] == "eos_grid_charge").map(watt).sum();
            if allow == json!(true) {
                verkauf += usize::from(sell > 0);
                geladen[1] += charge;
            } else {
                assert_eq!(sell, 0, "{} {allow}: plant Akku → Netz", rec.name);
                geladen[0] += charge / 2.0;
            }
        }
    }
    assert!(verkauf >= 3, "nur {verkauf} Aufnahmen verkaufen mit Erlaubnis: nichts bewiesen");
    println!("Netzladen (Summe der Sollwerte): verboten {:.0} W, erlaubt {:.0} W", geladen[0], geladen[1]);
    assert!(geladen[0] < geladen[1], "Netzladen für den Verkauf bleibt stehen");
}
