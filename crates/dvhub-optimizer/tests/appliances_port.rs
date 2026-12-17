//! S13-3: Der Port `appliances` hat im Betrieb eine Umsetzung — `services(&ctx)` trägt sie ein.
//! Geräte-Fristen wie Node `collectPlanningDeadlines` (Geräte-Teil), Heizstab-Reservierung wie
//! `eos-forecast-bridge.js:1660–1680`. Die Geräteliste und die Reservierung rechnet `dvhub-devices` über den Port
//! `device_bridge_io` (hier die echte Umsetzung `DevicesBridgeIo`).
//!
//! Rot davor: der Slot blieb auf `NoApplianceInput` — keine Fristen, `reserve_heater_load` immer `None`
//! (`heater.reservation` im Status immer `null`).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths};
use serde_json::{Value, json};
use std::sync::Arc;

/// 2026-12-08 12:00 Berlin (11:00 UTC).
const NOW: i64 = 1_796_727_600_000;
const H: f64 = 3_600_000.0;

fn ctx_with(cfg: Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-p09-appl-{}", std::process::id()));
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(NOW)), Paths::for_tests(dir));
    // Die Umsetzung des Geräte-Ports (`dvhub-devices`) und dann der echte Dienst-Aufbau dieses Crates wie `dvhub serve`.
    ctx.ports.device_bridge_io.install(Arc::new(dvhub_devices::bridge_io_port::DevicesBridgeIo::new(ctx.clone())));
    let _ = dvhub_optimizer::services(&ctx);
    ctx
}

fn waescher(plan: Value) -> Value {
    json!({"id": "dw-1", "name": "Spüler", "schedulable": true, "kind": "deferrable", "adapter": "shelly-http",
           "shelly": {"host": "127.0.0.1"}, "endpoint": {"type": "shelly", "shellyDeviceId": "dw-1"}, "plan": plan})
}

fn deadlines(ctx: &Ctx, done: Value) -> Vec<(String, f64)> {
    let cfg = ctx.config.effective();
    ctx.ports.appliances.get().appliance_deadlines(&cfg, &done, NOW as f64)
}

#[test]
fn fristen_planbarer_geraete() {
    // Mit Frist: das Fensterende (18:00 Berlin = 17:00 UTC).
    let ctx = ctx_with(json!({"devices": [waescher(json!({"energyWh": 1000, "durationH": 2, "deadline": "18:00"}))]}));
    assert_eq!(deadlines(&ctx, json!({})), vec![("appl_dw_1".to_string(), NOW as f64 + 6.0 * H)]);
    // Heute schon gelaufen (Zähler je EOS-Kennung): keine Frist.
    assert!(deadlines(&ctx, json!({"appl_dw_1": 1})).is_empty());
    // Frist heute schon vorbei (09:00): morgen 09:00.
    let ctx = ctx_with(json!({"devices": [waescher(json!({"energyWh": 1000, "durationH": 2, "deadline": "09:00"}))]}));
    assert_eq!(deadlines(&ctx, json!({})), vec![("appl_dw_1".to_string(), NOW as f64 + 21.0 * H)]);
    // Ohne Frist: frühester Start (14:00 heute) + Laufzeit (2 h) = 16:00 Berlin (= 15:00 UTC).
    let ctx = ctx_with(json!({"devices": [waescher(json!({"energyWh": 1000, "durationH": 2, "earliestStart": "14:00"}))]}));
    assert_eq!(deadlines(&ctx, json!({})), vec![("appl_dw_1".to_string(), NOW as f64 + 4.0 * H)]);
    // Weder Frist noch Start: jetzt + Laufzeit (aufgerundet, mindestens 1 h).
    let ctx = ctx_with(json!({"devices": [waescher(json!({"energyWh": 1000, "durationH": 1.5}))]}));
    assert_eq!(deadlines(&ctx, json!({})), vec![("appl_dw_1".to_string(), NOW as f64 + 2.0 * H)]);
    // Keine planbaren Geräte: keine Fristen.
    assert!(deadlines(&ctx_with(json!({})), json!({})).is_empty());
}

fn heizstab(extra: Value) -> Value {
    let mut plan = json!({"maxPowerW": 2000, "minPowerW": 400, "capacityWh": 3000});
    plan.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    json!({"id": "elwa", "name": "Elwa", "schedulable": true, "kind": "modulating", "plan": plan, "endpoint": {"type": "mqtt_expose"}})
}

/// Stundenreihe ab 12:00 Berlin (11:00 UTC) in Node-Form `{start, powerW}`.
fn reihe(hours: i64, w: f64) -> Value {
    Value::Array((0..hours).map(|i| json!({"start": NOW + i * 3_600_000, "powerW": w})).collect())
}

fn eingabe(delivered: Value) -> Value {
    json!({"loadSlots": reihe(5, 500.0), "pvSlots": reihe(5, 3000.0), "feedInSlots": reihe(5, 5.0),
           "nowMs": NOW, "deliveredToday": delivered})
}

#[test]
fn heizstab_reservierung_mit_tagesenergie() {
    let ctx = ctx_with(json!({"optimizer": {"timezone": "Europe/Berlin"}, "devices": [heizstab(json!({}))]}));
    let cfg = ctx.config.effective();
    let ap = ctx.ports.appliances.get();
    // Der Speicher (3000 Wh) wird heute in den Überschussstunden vorgehalten.
    let r = ap.reserve_heater_load(&cfg, &eingabe(json!({}))).expect("Reservierung");
    assert_eq!(r["reservedWh"], json!(3000), "{r}");
    assert_eq!(r["byDay"], json!({"2026-12-08": 3000}), "{r}");
    // Heute schon gelieferte Energie (my-PV / Brücke, `heaterEnergyToday`) wird abgezogen.
    let r = ap.reserve_heater_load(&cfg, &eingabe(json!({"elwa": {"date": "2026-12-08", "wh": 1000}}))).expect("Reservierung");
    assert_eq!(r["reservedWh"], json!(2000), "{r}");
    // Nicht für die Prognose reservieren (`plan.reserveInForecast = false`) und kein Heizstab: keine Reservierung.
    let ctx = ctx_with(json!({"devices": [heizstab(json!({"reserveInForecast": false}))]}));
    assert!(ctx.ports.appliances.get().reserve_heater_load(&ctx.config.effective(), &eingabe(json!({}))).is_none());
    assert!(ctx_with(json!({})).ports.appliances.get().reserve_heater_load(&json!({}), &eingabe(json!({}))).is_none());
}
