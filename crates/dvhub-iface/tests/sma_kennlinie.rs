//! Beleg-Test (Auftrag sma-kennlinie): `SmaService` holt die kalibrierte Wechselrichter-Kennlinie aus dem Port
//! `InverterCurveView` (`ctx.ports.inverter_curve`, gesetzt durch `dvhub-history`) und gibt sie an den Baukasten weiter:
//!
//! * Node `replanNow`: `market-automation-builder.js:700`
//!   `withPlantBattery(cfg.schedule?.smallMarketAutomation, cfg, measuredCurve(cfg))` mit `measuredCurve`
//!   (`market-automation-builder.js:138-140`) = `effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.()) || null`.
//! * Node `GET /api/schedule/automation/config`: `routes-api.js:9194`
//!   `plantBattery: resolvePlantBattery(getCfg(), … effectiveInverterCurve(getCfg(), ctx.inverterCurve?.get?.()) …)`.
//!
//! Ohne Port/ohne freigegebene Kennlinie bleibt der Stand unverändert (`None`, `efficiencyPct: null`) – Fail-safe
//! wie Node. Kein DB-/Hardware-Zugriff, keine Umgebungsvariable; jeder Test läuft immer.

use dvhub_core::ports::InverterCurveView;
use dvhub_core::{Ctx, Paths, Slice, empty_config};
use dvhub_iface::market_automation_builder as mab;
use dvhub_iface::market_service::{SmaService, initial_status};
use dvhub_iface::small_market_automation::date_parse;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

/// „Jetzt”: 2026-06-15T04:00:00Z (Berlin 06:00, vor den Preisslots).
fn now_ms() -> i64 {
    date_parse("2026-06-15T04:00:00Z") as i64
}

/// Konfig wie Node: Akku-Werte unter „Meine Anlage“, Automatik mit Standort für die Sonnenzeiten.
fn cfg() -> Value {
    json!({
        "optimizer": {"batteryCapacityWh": 10000, "maxDischargeW": 5000, "inverterMaxPowerW": 8000},
        "epex": {"timezone": "Europe/Berlin"},
        "schedule": {
            "timezone": "Europe/Berlin",
            "smallMarketAutomation": {
                "enabled": true, "searchWindowStart": "00:00", "searchWindowEnd": "23:59",
                "minSocPct": 30, "location": {"latitude": 52.52, "longitude": 13.405}
            }
        }
    })
}

/// Freigegebene Kennlinie (Node-Form: `status: 'ok'`, mindestens zwei Punkte, `referenceEta`).
fn curve() -> Value {
    json!({"status": "ok", "referenceEta": 0.9, "points": [{"w": 0, "eta": 0.9}, {"w": 5000, "eta": 0.9}]})
}

fn slots() -> Value {
    let n = now_ms();
    json!([
        {"ts": n + 3_600_000, "ct_kwh": 20.0},
        {"ts": n + 7_200_000, "ct_kwh": 30.0},
        {"ts": n + 10_800_000, "ct_kwh": 25.0},
    ])
}

/// Attrappe des Ports `InverterCurveView`: liefert eine feste, freigegebene Kennlinie.
struct StubCurve(Value);
impl InverterCurveView for StubCurve {
    fn get(&self) -> Option<Value> {
        Some(self.0.clone())
    }
}

/// Ctx mit Zustandsscheiben wie ein laufender Betrieb; `mit_kurve` setzt den Port.
fn ctx_mit_kurve(mit_kurve: bool) -> Ctx {
    let mut loaded = empty_config("/nicht/da/config.json");
    loaded.effective_config = cfg();
    let ctx = Ctx::for_tests(loaded, Arc::new(FakeClock::new(0)), Paths::for_tests("/nicht/da"));
    if mit_kurve {
        ctx.ports.inverter_curve.install(Arc::new(StubCurve(curve())));
    }
    ctx.state.writer(Slice::Victron).expect("Victron frei").set(json!({"soc": 80, "minSocPct": 10, "pvTotalW": 0}));
    ctx.state.writer(Slice::Epex).expect("Epex frei").set(json!({"data": slots()}));
    ctx
}

/// Erwarteter Stand direkt über den Baukasten (Node `replanNow`): Status nach einem Lauf mit/ohne Kennlinie.
fn erwarteter_status(mit_kurve: bool) -> Value {
    let mut state = json!({
        "victron": {"soc": 80, "minSocPct": 10, "pvTotalW": 0},
        "epex": {"data": slots()},
        "forecast": Value::Null,
        "optimizer": Value::Null,
        "schedule": {"rules": [], "smallMarketAutomation": initial_status()},
    });
    let kurve = if mit_kurve { Some(curve()) } else { None };
    mab::replan_now(&cfg(), &mut state, kurve.as_ref(), now_ms() as f64, false);
    state.pointer("/schedule/smallMarketAutomation").cloned().expect("Status im Zustand")
}

/// Gemessener Entlade-Wirkungsgrad (Node `measuredDischargeEfficiencyPct`): sqrt(0.94-Fallback) × 0.9 → 84.6.
const GEMESSENER_WIRKUNGSGRAD: f64 = 84.6;

#[tokio::test]
async fn run_wendet_die_freigegebene_kennlinie_aus_dem_port_an() {
    let ctx = ctx_mit_kurve(true);
    let svc = SmaService::default();
    let rules = svc.run(&ctx, now_ms(), &[]);
    assert!(rules.is_some(), "der Lauf liefert den Regelstand");
    // Der Dienst muss die Kurve aus dem Port an den Baukasten geben (Node replanNow nutzt measuredCurve(cfg)):
    let status = svc.status();
    assert_eq!(status, erwarteter_status(true), "Status mit Kennlinie wie Node `replanNow(…, measuredCurve(cfg))`");

    // Der gemessene Wirkungsgrad (84.6 statt Standard 85) senkt die nutzbare Energie – der Beweis, dass die
    // Kurve wirklich rechnet und nicht nur mitgeschleppt wird.
    let mit = status["availableEnergyKwh"].as_f64().expect("availableEnergyKwh ist eine Zahl");
    let ctx_ohne = ctx_mit_kurve(false);
    let svc_ohne = SmaService::default();
    svc_ohne.run(&ctx_ohne, now_ms(), &[]).expect("der Lauf liefert den Regelstand");
    let ohne = svc_ohne.status()["availableEnergyKwh"].as_f64().expect("availableEnergyKwh ist eine Zahl");
    assert!(mit < ohne, "Kennlinie {mit} < ohne Kennlinie {ohne}");
}

#[tokio::test]
async fn config_get_plant_battery_traegt_die_gemessene_kennlinie_ein() {
    // Node routes-api.js:9194: plantBattery = resolvePlantBattery(getCfg(), effectiveInverterCurve(…)).
    let ctx = ctx_mit_kurve(true);
    let svc = Arc::new(SmaService::default());
    let antwort = svc.handle_command(&ctx, "config_get", &json!({})).await.expect("Befehl bekannt");
    let pb = &antwort["body"]["plantBattery"];
    assert_eq!(pb, &json!({"capacityKwh": 10, "maxDischargeW": 5000, "efficiencyPct": GEMESSENER_WIRKUNGSGRAD}));
}

#[tokio::test]
async fn ohne_port_bleibt_der_none_pfad_wie_node_unveraendert() {
    // Ohne gesetzten Port (Leer-Umsetzung `NoInverterCurve`) gilt: Keine Kennlinie, `efficiencyPct: null`,
    // derselbe Stand wie direkt ohne Kurve gerechnet (Fail-safe wie Node ohne freigegebene Kennlinie).
    let ctx = ctx_mit_kurve(false);
    let svc = Arc::new(SmaService::default());
    svc.run(&ctx, now_ms(), &[]).expect("der Lauf liefert den Regelstand");
    assert_eq!(svc.status(), erwarteter_status(false), "ohne Port rechnet der Dienst wie `replanNow` ohne Kurve");
    let antwort = svc.handle_command(&ctx, "config_get", &json!({})).await.expect("Befehl bekannt");
    assert_eq!(antwort["body"]["plantBattery"], json!({"capacityKwh": 10, "maxDischargeW": 5000, "efficiencyPct": Value::Null}));
}
