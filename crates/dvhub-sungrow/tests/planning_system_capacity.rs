//! Node `services/optimizer/grid-share-poll.js` @84694cce Z. 47–68 (`sungrowSystemCapacityInput`): Systemkapazität
//! und Ladestand des Netzstrom-Zählers bei zwei Sungrow-WR im Parallelbetrieb, über den Port
//! [`SocHooks::system_capacity_input`] / [`SocHooks::second_inverter_missing`] (Vorgaben und Umsetzung wie Node).
//! Die vier Fälle sind direkt aus den Node-Zeilen hergeleitet (Zitat je Fall); Aufbau wie `tests/planning.rs`
//! (Fixture `zwei_wr_frisch`).

use dvhub_core::ports::SocHooks;
use dvhub_core::ports::control::SystemCapacity;
use dvhub_sungrow::planning::{Now, SungrowPlanning};
use serde_json::{Value, json};
use std::sync::Arc;

const NOW: i64 = 1_794_996_000_000;
/// `mainCapWh` = `Number(cfg?.optimizer?.batteryCapacityWh)` (grid-share-poll.js Z. 75), hier wie die Fixture
/// `zwei_wr_frisch`: 25600.
const MAIN_CAP_WH: f64 = 25_600.0;

fn planning(state: Value, cfg: Value) -> SungrowPlanning {
    let (s, c) = (state.clone(), cfg.clone());
    SungrowPlanning {
        state: Arc::new(move || s.clone()),
        cfg: Arc::new(move || c.clone()),
        now: Arc::new(|| Now { wall_ms: NOW, mono_ms: 0.0 }),
        fallback: None,
    }
}

/// Konfig wie die Fixture `zwei_wr_frisch`; `second_inverter` = `cfg.sungrow.secondInverter`.
fn cfg(second_inverter: Value) -> Value {
    json!({
        "manufacturer": "sungrow",
        "optimizer": { "batteryCapacityWh": 25600 },
        "sungrow": { "secondInverter": second_inverter }
    })
}

/// Zustand wie die Fixture `zwei_wr_frisch`; `updated_at_ms` setzt `sungrowSecond.updatedAt` (fehlend = der Slave
/// meldet gar nichts). Fenster-Master gemeldet 60 % (10…100 → real 64), Slave 40 % (15…95 → real 47), beide Akkus
/// 25600 Wh → echter System-SoC (Node gold `zwei_wr_frisch.planningSocPct`) = 55,5 (grid-share-poll.js Z. 62).
fn state(updated_at_ms: Option<i64>) -> Value {
    let mut s = json!({
        "victron": {
            "soc": 50,
            "sungrowMasterSocPct": 60,
            "device": { "vendor": "sungrow", "minSocPctDevice": 10, "maxSocPctDevice": 100 }
        },
        "sungrowSecond": {
            "online": true,
            "socPct": 40,
            "minSocPctDevice": 15,
            "maxSocPctDevice": 95,
            "batteryCapacityLimitWh": 25600
        }
    });
    if let Some(at) = updated_at_ms {
        s["sungrowSecond"]["updatedAt"] = json!(at);
    }
    s
}

fn sc(capacity_wh: Option<f64>, soc_pct: Option<f64>, capacity_missing: bool) -> Option<SystemCapacity> {
    Some(SystemCapacity { capacity_wh, soc_pct, capacity_missing })
}

/// Fall 1 — Node Z. 48: `if (!resolveSecondInverter(cfg).aggregateTelemetry) return null;` — wird gerade NICHT
/// aggregiert (Schalter aus) → `None`, der normale (Master-only-) Pfad gilt. M37 (Z. 42): `second_inverter_missing`
/// ist ohne `aggregateTelemetry` immer `false`.
#[test]
fn fall_1_kein_aggregate_telemetry() {
    // `resolveSecondInverter` (sungrow.js Z. 492): `aggregateTelemetry: c.aggregateTelemetry === true` — hier fehlt es.
    let c = cfg(json!({ "host": "192.0.2.51", "batteryCapacityWh": 25600 }));
    let p = planning(state(Some(NOW - 5_000)), c.clone());
    assert_eq!(p.system_capacity_input(&c, MAIN_CAP_WH), None);
    assert!(!p.second_inverter_missing());
}

/// Fall 2 — Node Z. 51–58 (M37, Feld 02.12.): `secondInverterTelemetry(ctx?.state, cfg, {}) == null` (Slave ohne
/// frische Werte) → `{ capacityWh: secondCap > 0 ? mainCapWh + secondCap : null, socPct: null, capacityMissing:
/// false }`. Der Merker (Z. 43) ist in diesem Fall `true`.
#[test]
fn fall_2_slave_ohne_frische_werte() {
    // Slave veraltet (`updatedAt` 30 s her, Max 20 s wie `secondInverterTelemetry` @84694cce): keine frischen Werte.
    let stale = state(Some(NOW - 30_000));
    let c = cfg(json!({ "host": "192.0.2.51", "aggregateTelemetry": true, "batteryCapacityWh": 25600 }));
    let p = planning(stale.clone(), c.clone());
    // Z. 54: `Number.isFinite(secondCap) && secondCap > 0 ? mainCapWh + secondCap : null` → 25600 + 25600.
    assert_eq!(p.system_capacity_input(&c, MAIN_CAP_WH), sc(Some(51_200.0), None, false));
    // Z. 43: `return secondInverterTelemetry(ctx?.state, cfg, {}) == null;` → eingebunden, aber ohne frische Werte.
    assert!(p.second_inverter_missing());
    // Z. 54 else-Zweig: Zweit-Kapazität fehlt → `capacityWh: null` (die Summe ist unbekannt).
    let c = cfg(json!({ "host": "192.0.2.51", "aggregateTelemetry": true }));
    let p = planning(stale, c.clone());
    assert_eq!(p.system_capacity_input(&c, MAIN_CAP_WH), sc(None, None, false));
}

/// Fall 3 — Node Z. 61–65: Sklaven-Telemetrie frisch, aber `secondCap` ungültig (`batteryCapacityWh` fehlt →
/// `Number(undefined)` = NaN): `{ capacityWh: null, socPct, capacityMissing: true }` — `socPct` ist der echte
/// System-SoC (Z. 62, `finiteOrNullGs(planningSocPct(ctx))`; hier wie die gold `zwei_wr_frisch`: 55,5 — die Slave-
/// Kapazität kommt für die SoC-Wichtung aus `state.sungrowSecond.batteryCapacityLimitWh`, wie Node).
#[test]
fn fall_3_second_cap_fehlt() {
    let c = cfg(json!({ "host": "192.0.2.51", "aggregateTelemetry": true }));
    let p = planning(state(Some(NOW - 5_000)), c.clone());
    assert_eq!(p.system_capacity_input(&c, MAIN_CAP_WH), sc(None, Some(55.5), true));
    // Z. 43: eingebunden UND frisch → `second_inverter_missing` ist `false`.
    assert!(!p.second_inverter_missing());
}

/// Fall 4 — Node Z. 66: `return { capacityWh: mainCapWh + secondCap, socPct, capacityMissing: false };` — beide
/// Kapazitäten gültig → Summe 51200 Wh, echter System-SoC 55,5 (gold `zwei_wr_frisch.planningSocPct`).
#[test]
fn fall_4_beide_kapazitaeten_gueltig() {
    let c = cfg(json!({ "host": "192.0.2.51", "aggregateTelemetry": true, "batteryCapacityWh": 25600 }));
    let p = planning(state(Some(NOW - 5_000)), c.clone());
    assert_eq!(p.system_capacity_input(&c, MAIN_CAP_WH), sc(Some(51_200.0), Some(55.5), false));
    assert!(!p.second_inverter_missing());
}
