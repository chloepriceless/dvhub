//! S13-Historie P1: laufende Bezugskosten rechnen mit `schedule.timezone` (Node `polling.js:533`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::ports::TariffModel;
use dvhub_core::{Clock, Ctx, FakeClock, Paths};
use dvhub_history::energy_costs::EnergyCosts;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// Tarif-Attrappe: 40 ct nur, wenn die Zone London übergeben wird, sonst 10 ct; merkt sich die Zonen.
struct ZonenTarif(Mutex<Vec<String>>);

impl TariffModel for ZonenTarif {
    fn resolve_user_import_price_ct_kwh_for_slot_with_tz(&self, _ts: &str, _m: Option<f64>, tz: &str, _p: &Value) -> Option<f64> {
        self.0.lock().unwrap().push(tz.to_string());
        Some(if tz == "Europe/London" { 40.0 } else { 10.0 })
    }
}

fn ctx_mit(effective: Value, now_ms: i64) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-s13-kosten-{}-{now_ms}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = effective;
    Ctx::for_tests(lc, Arc::new(FakeClock::new(now_ms)), Paths::for_tests(dir))
}

#[test]
fn bezugskosten_nutzen_zeitplan_zone() {
    // 2026-01-15 17:30 UTC; London = 17:30, Berlin = 18:30.
    let t0 = 1_768_498_200_000_i64;
    let ctx = ctx_mit(json!({ "schedule": { "timezone": "Europe/London" }, "gridPositiveMeans": "grid_import" }), t0);
    let tarif = Arc::new(ZonenTarif(Mutex::new(vec![])));
    ctx.ports.tariff_model.install(tarif.clone());
    let kosten = EnergyCosts::new(&ctx);
    kosten.update(t0 as f64, 0.0);
    kosten.update((t0 + 3_600_000) as f64, 1000.0);
    // 1 kW eine Stunde zu 40 ct (London) = 0,40 EUR.
    assert_eq!(tarif.0.lock().unwrap().as_slice(), ["Europe/London"]);
    assert!((kosten.energy().cost_eur - 0.40).abs() < 1e-9, "{:?}", kosten.energy());
}

#[test]
fn neustart_integriert_nicht_ueber_den_ausfall() {
    // Gespeichert um 10:00 UTC, Neustart 14:00 UTC am selben Tag, erster Zählerwert 5 kW Bezug.
    let t_save = 1_768_471_200_000_i64; // 2026-01-15 10:00 UTC
    let t_start = t_save + 4 * 3_600_000;
    let ctx = ctx_mit(json!({ "gridPositiveMeans": "grid_import" }), t_start);
    let datei = ctx.paths.data_dir.join("energy_state.json");
    std::fs::write(
        &datei,
        json!({ "day": "2026-01-15", "importWh": 1000, "exportWh": 0, "costEur": 0.3, "revenueEur": 0, "lastTs": t_save }).to_string(),
    )
    .unwrap();
    ctx.ports.tariff_model.install(Arc::new(ZonenTarif(Mutex::new(vec![]))));
    let kosten = EnergyCosts::new(&ctx);
    assert_eq!(kosten.energy().import_wh, 1000.0, "Tagessummen werden übernommen");
    kosten.update(t_start as f64, 5000.0);
    // Der Stand einer älteren Version kennt die Leistung vor dem Ausfall nicht: nichts wird hochgerechnet.
    assert_eq!(kosten.energy().import_wh, 1000.0, "kein Bezug rückwirkend über die Ausfallzeit");
    assert_eq!(kosten.energy().missing_seconds, 4.0 * 3600.0);
    kosten.update((t_start + 3_600_000) as f64, 5000.0);
    assert_eq!(kosten.energy().import_wh, 6000.0);
}

/// Christin 17.12.2026: Mit der Leistung vor dem Ausfall wird die Lücke geschätzt und ausgewiesen.
#[test]
fn neustart_schaetzt_mit_der_leistung_vor_dem_ausfall() {
    let t_save = 1_768_471_200_000_i64; // 2026-01-15 10:00 UTC
    let t_start = t_save + 4 * 3_600_000;
    let ctx = ctx_mit(json!({ "gridPositiveMeans": "grid_import" }), t_start + 1);
    let datei = ctx.paths.data_dir.join("energy_state.json");
    std::fs::write(
        &datei,
        json!({ "day": "2026-01-15", "importWh": 1000, "exportWh": 0, "costEur": 0.3, "revenueEur": 0, "lastTs": t_save, "lastImportW": 3000 })
            .to_string(),
    )
    .unwrap();
    ctx.ports.tariff_model.install(Arc::new(ZonenTarif(Mutex::new(vec![]))));
    let kosten = EnergyCosts::new(&ctx);
    kosten.update(t_start as f64, 5000.0);
    // Vier Stunden von 3 auf 5 kW: im Mittel 4 kW, also 16 kWh zu 10 ct.
    let energy = kosten.energy();
    assert!((energy.import_wh - 17_000.0).abs() < 1e-6, "{energy:?}");
    assert!((energy.cost_eur - 1.9).abs() < 1e-9, "{energy:?}");
    assert_eq!((energy.estimated_quarters.len(), energy.missing_seconds), (16, 0.0));
}

/// V-schreib: der 60-s-Takt schreibt `energy_state.json` nicht neu, solange sich Tag und Zähler nicht geändert haben
/// (Schreibmenge auf SD/eMMC); spätestens nach 15 min, bei Änderung und beim Beenden (`persist`) wird geschrieben.
#[test]
fn takt_schreibt_unveraenderten_stand_nicht_neu() {
    let t0 = 1_768_471_200_000_i64;
    let dir = std::env::temp_dir().join(format!("dvhub-vschreib-kosten-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let uhr = Arc::new(FakeClock::new(t0));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = json!({ "gridPositiveMeans": "grid_import" });
    let ctx = Ctx::for_tests(lc, uhr.clone(), Paths::for_tests(dir.clone()));
    ctx.ports.tariff_model.install(Arc::new(ZonenTarif(Mutex::new(vec![]))));
    let kosten = EnergyCosts::new(&ctx);
    let datei = dir.join("energy_state.json");
    let saved = |d: &std::path::Path| -> i64 {
        dvhub_core::durable::settle(std::time::Duration::from_secs(10));
        let v: Value = serde_json::from_str(&std::fs::read_to_string(d).unwrap()).unwrap();
        v["savedAt"].as_i64().unwrap()
    };

    kosten.update(t0 as f64, 0.0); // setzt nur den Zeitstempel, Zähler bleiben 0
    kosten.persist_periodic();
    assert_eq!(saved(&datei), t0, "erster Takt schreibt");

    uhr.advance(60_000);
    kosten.update((t0 + 60_000) as f64, 0.0);
    kosten.persist_periodic();
    assert_eq!(saved(&datei), t0, "unveränderte Zähler: Datei bleibt unberührt");

    uhr.advance(60_000);
    kosten.update((t0 + 120_000) as f64, 1000.0);
    kosten.update((t0 + 120_000 + 3_600_000) as f64, 1000.0); // 1 kW eine Stunde: Zähler ändern sich
    kosten.persist_periodic();
    assert_eq!(saved(&datei), t0 + 120_000, "geänderte Zähler werden geschrieben");

    uhr.advance(60_000);
    kosten.persist_periodic();
    assert_eq!(saved(&datei), t0 + 120_000, "danach wieder unverändert");
    uhr.advance(15 * 60_000);
    kosten.persist_periodic();
    assert_eq!(saved(&datei), t0 + 120_000 + 60_000 + 15 * 60_000, "nach 15 min wird trotzdem aufgefrischt");
    uhr.advance(1000);
    kosten.persist();
    assert_eq!(saved(&datei), t0 + 120_000 + 60_000 + 15 * 60_000 + 1000, "Beenden schreibt immer");

    // Schreibfehler: Der Stand wird im Hintergrund nachgeholt, auch ohne neue Änderung (Sammelreview 14.12., P2).
    let tmp = dir.join("energy_state.json.tmp");
    std::fs::create_dir_all(&tmp).unwrap();
    uhr.advance(60_000);
    kosten.update((t0 + 120_000 + 2 * 3_600_000) as f64, 1000.0);
    let gescheitert = uhr.now_ms();
    kosten.persist_periodic();
    assert!(dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(5)).is_err());
    std::fs::remove_dir(&tmp).unwrap();
    assert_eq!(saved(&datei), gescheitert, "nach einem Schreibfehler von selbst nachgeholt");
}
