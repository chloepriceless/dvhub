//! A27 (Christin 24.11.2026, „A27 a“): Liefert-nicht-Erkennung und Lieferfähigkeit des Sungrow-Splits (M28) rechnen
//! monoton. Port von Node `test/monotone-sungrow-delivery-a27.test.js` @84694cce: die Wanduhr springt um ±3 h, die
//! monotone Uhr läuft gleichmäßig; Poller und Begleitdienst stempeln ihre Messzeit monoton (`$mono`, A24).

mod common;
use common::*;
use dvhub_core::Clock;
use serde_json::{Value, json};
use std::time::Duration;

const H3: i64 = 3 * 3_600_000;
const WALL0: i64 = 1_800_000_000_000;
const MONO0: f64 = 50_000.0;

fn rig() -> Rig {
    let second = json!({ "host": SLAVE_HOST, "aggregateTelemetry": true, "strategyCharge": "soc-balance", "strategyDischarge": "soc-balance", "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000 });
    let cfg = load_sungrow_config(json!({
        "gridPositiveMeans": "grid_import",
        "sungrow": { "controlMode": "forced", "heartbeatTimeoutS": 30, "secondInverter": second, "regulateEveryMs": 1000 },
        "optimizer": { "maxChargeW": 5000, "maxDischargeW": 5000, "batteryCapacityWh": 10000 },
    }));
    let state = json!({
        "victron": { "errors": {}, "fieldUpdatedAt": {}, "device": sungrow_device(json!({ "bdcRatedW": 10000 })), "batteryPowerW": 0, "pvPowerW": 0, "selfConsumptionW": 500, "soc": 50, "sungrowMasterSocPct": 30 },
        "meter": { "ok": true, "updatedAt": WALL0, "grid_total_w": 0 },
        "ctrl": {},
        "sungrowSecond": { "online": true, "updatedAt": WALL0, "host": SLAVE_HOST, "aggregate": true, "batteryPowerW": -500, "pvPowerW": 0, "socPct": 40, "bdcRatedW": 10000 },
    });
    let r = build_with(cfg, state, Some(sungrow_image()), sungrow_image(), false, |d| {
        d.mono_origin = d.mono_origin.checked_sub(Duration::from_millis(MONO0 as u64)).unwrap_or(d.mono_origin);
    });
    r.clock.set(WALL0);
    r
}

/// Gleiche Uhr wie der Aktuator: `MONO0` + die im Test vergangene monotone Zeit (nur `tick_clock` lässt sie laufen).
fn mono(_r: &Rig) -> f64 {
    MONO0 + MONO_MS.with(std::cell::Cell::get) as f64
}

thread_local! {
    static MONO_MS: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
}

/// Poller und Begleitdienst: Wanduhr-Stempel plus monotone Marke.
fn measure(r: &Rig, master_batt: f64, slave_batt: f64, grid: f64) {
    let (wall, m) = (r.clock.now_ms(), mono(r));
    r.env.set_state(&["meter"], json!({ "ok": true, "updatedAt": wall, "grid_total_w": grid }));
    for (k, v) in [
        ("sungrowMasterBatteryW", master_batt),
        ("batteryPowerW", master_batt + slave_batt),
        ("pvPowerW", 0.0),
        ("selfConsumptionW", 1342.0),
    ] {
        r.env.set_state(&["victron", k], json!(v));
    }
    for f in ["batteryPowerW", "pvPowerW", "selfConsumptionW"] {
        r.env.set_state(&["victron", "fieldUpdatedAt", f], json!(wall));
        r.env.set_state(&["victron", "fieldUpdatedAt", "$mono", f], json!(m));
    }
    r.env.set_state(&["sungrowSecond", "batteryPowerW"], json!(slave_batt));
    r.env.set_state(&["sungrowSecond", "updatedAt"], json!(wall));
    r.env.set_state(&["sungrowSecond", "$mono", "updatedAt"], json!(m));
}

fn tick_clock(r: &Rig, ms: i64) {
    r.clock.advance(ms);
    MONO_MS.with(|m| m.set(m.get() + ms));
}

fn jump(r: &Rig, ms: i64) {
    r.clock.set(r.clock.now_ms() + ms);
}

fn split(r: &Rig) -> Value {
    r.ems.last_status()["decision"]["split"].clone()
}

async fn start(r: &Rig) {
    measure(r, 0.0, -790.0, 552.0);
    setpoint(r, -40.0, "default").await;
    assert_eq!(dev_regs(r, MASTER_HOST).2, 300);
    assert_eq!(dev_regs(r, SLAVE_HOST).2, 900);
}

async fn stall_ticks(r: &Rig, n: u32) -> Option<u32> {
    let mut at = None;
    for i in 1..=n {
        tick_clock(r, 1000);
        measure(r, 0.0, -790.0, 552.0);
        r.ems.tick().await;
        if at.is_none() && split(r)["masterOut"] == "stalled" {
            at = Some(i);
        }
    }
    at
}

#[tokio::test(flavor = "current_thread")]
async fn ruecksprung_direkt_nach_befehl_haengender_master_nach_10s_erkannt() {
    let r = rig();
    start(&r).await;
    jump(&r, -H3);
    let at = stall_ticks(&r, 14).await;
    assert!(at.is_some_and(|a| (10..=12).contains(&a)), "erkannt nach ~10 s Laufzeit (Takt {at:?})");
    assert_eq!(dev_regs(&r, SLAVE_HOST).2, 1200, "Slave übernimmt den vollen Bedarf");
    assert_eq!(dev_regs(&r, MASTER_HOST).1, 0xcc);
}

#[tokio::test(flavor = "current_thread")]
async fn sprung_vorwaerts_keine_vorzeitige_erkennung() {
    let r = rig();
    start(&r).await;
    assert_eq!(stall_ticks(&r, 2).await, None);
    jump(&r, H3);
    let at = stall_ticks(&r, 12).await;
    assert!(at.is_some_and(|a| (8..=10).contains(&a)), "nicht vorzeitig (Takt {at:?})");
}

#[tokio::test(flavor = "current_thread")]
async fn ruecksprung_in_probefrist_master_nach_60s_zurueck() {
    let r = rig();
    start(&r).await;
    assert!(stall_ticks(&r, 12).await.is_some(), "erkannt");
    jump(&r, -H3);
    let mut probed = None;
    for i in 1..=70 {
        tick_clock(&r, 1000);
        measure(&r, 0.0, -1200.0, -40.0);
        r.ems.tick().await;
        if split(&r)["masterW"].as_f64().unwrap_or(0.0) > 0.0 {
            probed = Some(i);
            break;
        }
    }
    assert!(probed.is_some_and(|p| (55..=62).contains(&p)), "Probe nach ~60 s Laufzeit (Takt {probed:?})");
}
