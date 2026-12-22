//! Ende-zu-Ende: `dvhub-iface`-Dienst „kleine Börsenautomatik“ mit dem echten Regeltakt (`dvhub-kern`) über Port und Bus.
//!
//! Erwartet wird, was der gegen Node geprüfte Baukasten (`replan_now`, `tests/builder_vectors.rs`) auf demselben
//! Zustand liefert: Regeln im Zeitplan, Status in `schedule.smallMarketAutomation`, gespeicherte Konfig, Routen
//! `/api/schedule/automation/*` wie Node `routes-api.js` 9172–9260.

use dvhub_core::http::{PathMatch, Request};
use dvhub_core::{Ctx, Service, Slice};
use dvhub_iface::market_automation_builder::replan_now;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

const NOW: i64 = 1_796_738_820_000; // 2026-12-08 14:07 UTC (15:07 Berlin)

fn epex(now: i64) -> Value {
    let t0 = now - now.rem_euclid(900_000);
    let data: Vec<Value> = (0..120)
        .map(|k| {
            let h = ((t0 + k * 900_000) / 3_600_000) % 24; // UTC-Stunde
            let ct = match h {
                16..=18 => 30.0 + (k % 7) as f64 * 1.13,
                5..=6 => 22.0 + (k % 5) as f64 * 0.71,
                _ => 8.0 + (k % 11) as f64 * 0.37,
            };
            json!({"ts": t0 + k * 900_000, "ct_kwh": (ct * 100.0_f64).round() / 100.0})
        })
        .collect();
    json!({"data": data})
}

/// Test-Speicherweg statt `dvhub-api` (`dvhub_api::config_routes::save_and_apply`, hier nicht verfügbar): Datei schreiben,
/// neuen Stand veröffentlichen, `config_saved` melden – das, was der Dienst vom Port erwartet.
struct DateiWriter;

#[async_trait::async_trait]
impl dvhub_core::ports::config::ConfigWriter for DateiWriter {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        let path = ctx.config.current().path.clone();
        let saved = dvhub_config::save_config_file_at(&path, &next, ctx.clock.now_ms()).map_err(|e| e.to_string())?;
        ctx.config.publish(saved);
        let effective = ctx.config.effective();
        for svc in ctx.ports.config_saved.all() {
            svc.after_save(&[], &effective);
        }
        Ok(json!({"ok": true}))
    }
}

struct Rig {
    ctx: Ctx,
    clock: FakeClock,
    services: Vec<Arc<dyn Service>>,
    _victron: dvhub_core::SliceWriter,
    _epex: dvhub_core::SliceWriter,
}

async fn rig(name: &str, sma: Value) -> Rig {
    let dir = std::env::temp_dir().join(format!("dvhub-p18-sma-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let raw = json!({"schedule": {"smallMarketAutomation": sma}, "optimizer": {"enabled": false}});
    std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&raw).expect("json")).expect("schreiben");
    let lc = dvhub_config::load_config_file_at(dir.join("config.json"), NOW).expect("Konfig");
    let clock = FakeClock::new(NOW);
    let ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir));
    ctx.ports.config_writer.install(Arc::new(DateiWriter));
    let victron = ctx.state.writer(Slice::Victron).expect("Victron");
    victron.set(json!({"soc": 85, "minSocPct": 10, "fieldUpdatedAt": {"soc": NOW}}));
    let ep = ctx.state.writer(Slice::Epex).expect("Epex");
    ep.set(epex(NOW));
    let mut services = dvhub_iface::services(&ctx);
    services.extend(dvhub_kern::services(&ctx));
    for s in &services {
        s.clone().start(ctx.clone()).await.expect("Start");
    }
    Rig { ctx, clock, services, _victron: victron, _epex: ep }
}

impl Rig {
    async fn stop(self) {
        for s in &self.services {
            s.stop().await;
        }
    }

    /// Erwartung aus dem Baukasten auf dem aktuellen Zustand (ohne Vor-Regeln, Status „idle“).
    fn expected(&self, force: bool) -> Value {
        let mut state = json!({
            "victron": *self.ctx.state.get(Slice::Victron), "epex": *self.ctx.state.get(Slice::Epex),
            "forecast": *self.ctx.state.get(Slice::Forecast), "optimizer": *self.ctx.state.get(Slice::Optimizer),
            "schedule": {"rules": [], "smallMarketAutomation": {"lastRunDate": null, "lastOutcome": "idle", "generatedRuleCount": 0}},
        });
        replan_now(&self.ctx.config.effective(), &mut state, None, NOW as f64, force);
        state["schedule"].clone()
    }

    async fn wait_for(&self, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let s = (*self.ctx.state.get(Slice::Schedule)).clone();
            if f(&s) {
                return s;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("{what}: {}", self.ctx.state.get(Slice::Schedule));
    }

    async fn call(&self, method: &str, path: &str, body: &str, mobile: bool) -> (u16, Value) {
        let routes = dvhub_kern::routes(&self.ctx);
        let r = routes
            .iter()
            .find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, PathMatch::Exact(p) if p == path))
            .expect("Route");
        let mut b = http::Request::builder().method(method).uri(path);
        if mobile {
            b = b.header("x-dvhub-client", "mobile-link");
        }
        let req: Request = b.body(axum::body::Body::from(body.to_string())).expect("Anfrage");
        let res = r.handler.call(req, self.ctx.clone()).await;
        let status = res.status().as_u16();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.expect("Körper");
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
}

fn sma_cfg(engine: &str) -> Value {
    json!({"enabled": true, "engine": engine, "searchWindowStart": "14:00", "searchWindowEnd": "09:00", "maxDischargeW": -12000,
        "batteryCapacityKwh": 30, "minSocPct": 30, "inverterEfficiencyPct": 90, "stages": [],
        "location": {"label": "Deutschland", "latitude": 51.1657, "longitude": 10.4515}})
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn regeltakt_plant_mit_der_boersenautomatik_wie_der_baukasten() {
    for engine in ["milp", "greedy"] {
        let r = rig(engine, sma_cfg(engine)).await;
        let want = r.expected(false);
        assert_eq!(want["smallMarketAutomation"]["lastOutcome"], "generated", "Fall erzeugt Regeln ({engine})");
        // Regeltakt (erster Takt beim Start) übernimmt die Regeln, Status kommt über den Bus
        let s = r.wait_for("Regeln + Status", |s| s["smallMarketAutomation"]["lastOutcome"] == "generated").await;
        assert_eq!(s["rules"], want["rules"], "{engine}: Regeln wie der Baukasten");
        assert_eq!(s["smallMarketAutomation"], want["smallMarketAutomation"], "{engine}: Status wie der Baukasten");
        // persistConfig: `dvhub-api`-Port fehlt im Test (Leer-Umsetzung) – der Kern ruft ihn; geprüft in dvhub-kern
        r.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn routen_wie_node() {
    let r = rig("routen", sma_cfg("milp")).await;
    r.wait_for("erster Plan", |s| s["smallMarketAutomation"]["lastOutcome"] == "generated").await;

    // GET config (Leitstand): Konfig, Optimierer, Anlagen-Akku, globaler Boden aus victron.minSocPct
    let (c, b) = r.call("GET", "/api/schedule/automation/config", "", false).await;
    assert_eq!(c, 200, "{b}");
    assert_eq!(b["ok"], true);
    assert_eq!(b["config"], r.ctx.config.effective()["schedule"]["smallMarketAutomation"]);
    assert_eq!(b["optimizerEnabled"], false);
    assert_eq!(b["plantBattery"], json!({"capacityKwh": null, "maxDischargeW": null, "efficiencyPct": null}));
    assert_eq!(b["globalMinSocPct"], 10);
    // Handy-App: nur benannte Felder, kein Standort
    let (c, b) = r.call("GET", "/api/schedule/automation/config", "", true).await;
    assert_eq!(c, 200);
    assert!(b["config"].get("location").is_none(), "{b}");
    assert_eq!(b["config"]["maxDischargeFromPlant"], false);
    assert_eq!(b["config"]["minSocPct"], 30);
    assert!(b.get("plantBattery").is_none());

    // POST replan: erzwungen (Node `pendingForce`), Antwort aus dem Status. Eine Minute später ist ohne Zwang nichts
    // neu zu planen (gleicher Tag, gleiche Preise, gleicher SoC) – nur erzwungen trägt der Plan die neue Zeit.
    r.clock.advance(60_000);
    let (c, b) = r.call("POST", "/api/schedule/automation/replan", "", false).await;
    assert_eq!(b["plan"]["computedAt"], "2026-12-08T14:08:00.000Z", "erzwungen neu geplant: {b}");
    assert_eq!(c, 200, "{b}");
    // Der Status reist über den Bus in den Kern (P18-7): auf genau diesen Plan warten.
    let s = r.wait_for("Status nach replan", |s| s["smallMarketAutomation"]["plan"]["computedAt"] == b["plan"]["computedAt"]).await;
    assert_eq!(b["generatedRuleCount"], s["smallMarketAutomation"]["generatedRuleCount"]);
    assert_eq!(b["plan"], s["smallMarketAutomation"]["plan"]);
    assert_eq!(b["lastOutcome"], "generated");

    // POST config (Leitstand): nur erlaubte Schlüssel, gespeichert, Antwort mit neuer Konfig
    let (c, b) = r.call("POST", "/api/schedule/automation/config", r#"{"minSocPct": 50, "foo": 1}"#, false).await;
    assert_eq!(c, 200, "{b}");
    assert_eq!(b["config"]["minSocPct"], 50);
    assert!(b["config"].get("foo").is_none());
    let disk: Value = serde_json::from_slice(&std::fs::read(&r.ctx.config.current().path).expect("Datei")).expect("json");
    assert_eq!(disk["schedule"]["smallMarketAutomation"]["minSocPct"], 50, "gespeichert");
    assert!(disk["schedule"]["smallMarketAutomation"].get("foo").is_none());
    // Kein Objekt → 400
    let (c, b) = r.call("POST", "/api/schedule/automation/config", "[1]", false).await;
    assert_eq!((c, b), (400, json!({"ok": false, "error": "invalid body"})));
    // Handy-App: Standort nicht erlaubt, leere Änderung, gültige Änderung + Protokoll
    let (c, b) = r.call("POST", "/api/schedule/automation/config", r#"{"location": {}}"#, true).await;
    assert_eq!((c, b), (400, json!({"ok": false, "error": "field_not_allowed:location"})));
    let (c, b) = r.call("POST", "/api/schedule/automation/config", r#"{"enabled": "ja"}"#, true).await;
    assert_eq!((c, b), (400, json!({"ok": false, "error": "enabled invalid"})));
    let (c, b) = r.call("POST", "/api/schedule/automation/config", "{}", true).await;
    assert_eq!((c, b), (400, json!({"ok": false, "error": "nothing to change"})));
    let (c, b) = r.call("POST", "/api/schedule/automation/config", r#"{"searchWindowStart": "15:00"}"#, true).await;
    assert_eq!(c, 200, "{b}");
    assert_eq!(b["config"]["searchWindowStart"], "15:00");
    assert!(r.ctx.events.recent(50).iter().any(|e| e.event == "sma_config_updated"));
    r.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_dienst_bleibt_es_bei_501() {
    let dir = std::env::temp_dir().join(format!("dvhub-p18-sma-{}-ohne", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let ctx = Ctx::for_tests(
        dvhub_core::empty_config(dir.join("config.json")),
        Arc::new(FakeClock::new(NOW)),
        dvhub_core::paths::Paths::for_tests(&dir),
    );
    let routes = dvhub_kern::routes(&ctx);
    let r = routes
        .iter()
        .find(|r| r.meta.method == http::Method::POST && matches!(r.meta.path, PathMatch::Exact("/api/schedule/automation/replan")))
        .expect("Route");
    let req: Request =
        http::Request::builder().method("POST").uri("/api/schedule/automation/replan").body(axum::body::Body::empty()).expect("t");
    assert_eq!(r.handler.call(req, ctx.clone()).await.status().as_u16(), 501);
}
