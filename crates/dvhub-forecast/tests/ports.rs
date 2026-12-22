//! Ports im Prognose-Dienst: `SlotStore` (`dvhub-store`) für gemessene Slots und die VRM-Prognose-Ablage,
//! `VrmSiteResolver` (`dvhub-read`) für die VRM-Anlage, `ForecastSource::{forecast_response, version}` nach außen. Ohne Port
//! bleibt der Rückfall über die Datenbank.
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_core::ports::{ForecastSource, PortError, PortResult, SlotStore};
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_forecast::fetch::{FetchError, ScriptedFetch};
use dvhub_forecast::forecast::{DbActuals, ForecastRuntime, Hooks, RuntimeForecastSource, SlotStoreFn, hooks_from_ctx, no_slot_store};
use dvhub_forecast::vrm_forecast::{DbPointsSink, ForecastPointsSink, PortSites, VrmSiteResolver};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::*;

const NOW: i64 = 1_796_749_875_791; // 2026-12-08T17:11:15.791Z

/// Ablage-Attrappe: zeichnet Aufrufe auf, liefert feste Slots bzw. einen Fehler.
#[derive(Default)]
struct FakeSlots {
    calls: Mutex<Vec<Value>>,
    fail: bool,
}

#[async_trait::async_trait]
impl SlotStore for FakeSlots {
    async fn list_actual_slots(&self, series: &str, start: &str, end: &str) -> PortResult<Vec<Value>> {
        self.calls.lock().unwrap().push(json!(["list", series, start, end]));
        if self.fail {
            return Err(PortError::Unavailable("relation \"energy_slots_15m\" does not exist".into()));
        }
        Ok(vec![json!({ "start": start, "powerW": 1234 })])
    }
    async fn write_forecast_points(&self, points: &[Value]) -> PortResult<usize> {
        self.calls.lock().unwrap().push(json!(["write", points]));
        if self.fail {
            return Err(PortError::Unavailable("boom".into()));
        }
        Ok(points.len())
    }
}

fn port(f: &Arc<FakeSlots>) -> SlotStoreFn {
    let f = Arc::clone(f);
    Arc::new(move || Some(Arc::clone(&f) as Arc<dyn SlotStore>))
}

fn test_ctx() -> Ctx {
    let dir = std::env::temp_dir().join(format!("p13-ports-{}", std::process::id()));
    Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir))
}

#[tokio::test]
async fn gemessene_slots_ueber_den_port() {
    let fake = Arc::new(FakeSlots::default());
    // Datenbank wäre da, darf aber nicht gefragt werden.
    let a = DbActuals { db: Arc::new(|| None), slots: port(&fake) };
    let got = a.list("load_power_w", &json!("2026-12-08T10:00:00Z"), &json!(NOW)).await.unwrap();
    assert_eq!(got, vec![json!({ "start": "2026-12-08T10:00:00.000Z", "powerW": 1234 })]);
    assert_eq!(fake.calls.lock().unwrap()[0], json!(["list", "load_power_w", "2026-12-08T10:00:00.000Z", "2026-12-08T17:11:15.791Z"]));
    assert_eq!(a.list("pv_total_w", &json!("kaputt"), &json!(NOW)).await, Err("Invalid time value".into()));
    // Port-Fehler: Datenbank-Text wie Node.
    let bad = Arc::new(FakeSlots { fail: true, ..FakeSlots::default() });
    let b = DbActuals { db: Arc::new(|| None), slots: port(&bad) };
    assert_eq!(b.list("pv_total_w", &json!(0), &json!(NOW)).await, Err("relation \"energy_slots_15m\" does not exist".into()));
    // Ohne Port: Rückfall auf die Datenbank (hier keine → Node-Text von `null.query`).
    let c = DbActuals { db: Arc::new(|| None), slots: no_slot_store() };
    assert_eq!(c.list("pv_total_w", &json!(0), &json!(NOW)).await, Err("Cannot read properties of null (reading 'query')".into()));
}

#[tokio::test]
async fn prognose_punkte_ueber_den_port() {
    let fake = Arc::new(FakeSlots::default());
    let sink = DbPointsSink(Arc::new(|| None), port(&fake));
    let pts = vec![json!({ "forecastType": "solar_yield", "tsUtc": "2026-12-08T10:00:00.000Z", "valueW": 1.5 })];
    assert_eq!(sink.write_forecast_points(&pts).await, Ok(1));
    assert_eq!(fake.calls.lock().unwrap()[0], json!(["write", pts]));
    assert_eq!(sink.write_forecast_points(&[]).await, Ok(0));
    assert_eq!(fake.calls.lock().unwrap().len(), 1, "leer: kein Aufruf wie Node");
    let bad = Arc::new(FakeSlots { fail: true, ..FakeSlots::default() });
    assert_eq!(DbPointsSink(Arc::new(|| None), port(&bad)).write_forecast_points(&pts).await, Err("boom".into()));
}

#[tokio::test]
async fn vrm_anlage_ueber_den_port() {
    let ctx = test_ctx();
    let sites = PortSites(ctx.ports.vrm_site.clone());
    assert_eq!(sites.resolve(&json!(" 123456 "), "").await, Ok("123456".into()));
    assert_eq!(sites.resolve(&json!(null), "t").await, Err("VRM-Portal-ID oder Site-ID fehlt (Integrationen → VRM Cloud)".into()));
    // Eingesetzter Port (`dvhub-read`) gewinnt, auch nach dem Bau des Auflösers.
    struct Fixed;
    #[async_trait::async_trait]
    impl dvhub_core::ports::VrmSiteResolver for Fixed {
        async fn resolve(&self, _r: &Value, _t: &str) -> Result<String, dvhub_core::ports::VrmSiteError> {
            Ok("777".into())
        }
    }
    ctx.ports.vrm_site.install(Arc::new(Fixed));
    assert_eq!(sites.resolve(&json!("a1b2c3d4e5f6"), "t").await, Ok("777".into()));
}

#[tokio::test]
async fn haken_aus_dem_ctx_nehmen_den_port_nur_wenn_da() {
    let ctx = test_ctx();
    assert!((hooks_from_ctx(&ctx).slot_store)().is_none(), "Leer-Port: Rückfall");
    let hooks = hooks_from_ctx(&ctx);
    ctx.ports.slot_store.install(Arc::new(FakeSlots::default()));
    assert!((hooks.slot_store)().is_some(), "zur Laufzeit eingesetzt");
}

#[tokio::test]
async fn antwort_nutzt_den_port_und_quelle_meldet_antwort_und_version() {
    let (env, _logs) = test_env(json!({ "forecast": { "enabled": true } }), NOW);
    let fake = Arc::new(FakeSlots::default());
    let hooks = Hooks { has_telemetry: Arc::new(|| true), slot_store: port(&fake), ..Hooks::default() };
    let rt = ForecastRuntime::new(
        env,
        Arc::new(|| None),
        Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("unerwartet {}", r.url))))),
        1,
        Arc::new(dvhub_forecast::vrm_forecast::NumericSiteOnly),
        hooks,
    );
    let src = RuntimeForecastSource(Arc::downgrade(&rt));
    // Der Port baut wie Node `await buildForecastResponse()` frisch (vorher: zuletzt gebaute Antwort).
    let r = rt.build_forecast_response().await;
    assert_eq!(r["actual"], json!([{ "start": "2026-12-08T05:11:15.791Z", "powerW": 1234 }]));
    assert_eq!(fake.calls.lock().unwrap()[0], json!(["list", "pv_total_w", "2026-12-08T05:11:15.791Z", "2026-12-08T17:11:15.791Z"]));
    assert_eq!(src.forecast_response().await, Some(r));
    assert_eq!(src.version(), rt.version());
    drop(rt);
    assert_eq!((src.forecast_response().await, src.version()), (None, 0));
}

/// Nachkalibrierung der Abregelung nach dem GHI-Nachladen über den Bus-Befehl von `dvhub-actuators`
/// (`curtailment` / `curtailment_recalibrate`, Node `ctx.curtailmentService.recalibrate({calFrom, calTo})`).
#[tokio::test]
async fn nachkalibrierung_ueber_den_bus() {
    let ctx = test_ctx();
    // Ohne `dvhub-actuators`-Dienst: wie Node `ctx.curtailmentService?.recalibrate` fehlt → kein Ergebnis, kein Fehler.
    let rc = hooks_from_ctx(&ctx).recalibrate.expect("Haken gesetzt");
    assert_eq!(rc("2026-03-13".into(), "2026-12-08".into()).await, Ok(json!({})));
    let mut inbox = ctx.bus.register("curtailment", 4).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Some(env) = inbox.recv().await {
            s2.lock().unwrap().push((env.cmd.name.clone(), env.cmd.payload.clone()));
            let r = if env.cmd.payload["calFrom"] == json!("kaputt") {
                Err(dvhub_core::CommandError::Rejected { status: 500, error: "invalid input syntax".into(), detail: None })
            } else {
                Ok(json!({ "ok": true, "trustedBins": 12, "sampleCount": 3456 }))
            };
            env.respond(r);
        }
    });
    assert_eq!(rc("2026-03-13".into(), "2026-12-08".into()).await, Ok(json!({ "ok": true, "trustedBins": 12, "sampleCount": 3456 })));
    assert_eq!(seen.lock().unwrap()[0], ("curtailment_recalibrate".to_string(), json!({ "calFrom": "2026-03-13", "calTo": "2026-12-08" })));
    assert_eq!(rc("kaputt".into(), "2026-12-08".into()).await, Err("invalid input syntax".into()));
}
