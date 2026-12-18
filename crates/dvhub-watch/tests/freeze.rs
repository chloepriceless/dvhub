//! Einfrier-Wächter – portiert aus Node `test/telemetry-freeze-watchdog.test.js` (alle 18 Tests) und den zwei
//! Einfrier-Tests aus `test/monotone-rest-a26.test.js` @84694cce.

use dvhub_watch::telemetry_freeze_watchdog::*;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::Mutex;

fn opts() -> FreezeOptions {
    resolve_freeze_options(&json!({
        "updateChannel": "dev",
        "victron": { "freezeWatchdog": { "freezeMs": 60000, "minSamples": 10, "minPowerW": 25, "minJitterFields": 2 } },
        "optimizer": { "batteryCapacityWh": 60000 }
    }))
}

fn vals(v: &[(&'static str, f64)]) -> BTreeMap<&'static str, f64> {
    v.iter().copied().collect()
}

fn feed(st: &mut FreezeState, cycles: usize, step: f64, t0: f64, f: impl Fn(usize) -> Vec<(&'static str, f64)>) -> Option<Transition> {
    let o = opts();
    let mut last = None;
    for i in 0..cycles {
        last = evaluate_freeze(st, &FreezeSample { now_ms: t0 + i as f64 * step, mono_ms: None, values: vals(&f(i)) }, &o);
    }
    last
}

#[test]
fn lebende_anlage_jitternde_werte_loesen_nie_aus() {
    let mut s = FreezeState::default();
    feed(&mut s, 300, 1000.0, 1e6, |i| {
        vec![
            ("grid_total_w", -1200.0 + (i % 7) as f64),
            ("batteryPowerW", 2400.0 + (i % 3) as f64),
            ("pvTotalW", 5000.0 + (i % 11) as f64),
            ("soc", 60.0 + (i / 100) as f64),
        ]
    });
    assert!(!s.active);
}

#[test]
fn anlage_steht_still_alles_0_ist_kein_einfrierer() {
    let mut s = FreezeState::default();
    feed(&mut s, 300, 1000.0, 1e6, |_| vec![("grid_total_w", 0.0), ("batteryPowerW", 0.0), ("pvTotalW", 0.0), ("soc", 50.0)]);
    assert!(!s.active);
}

#[test]
fn identische_werte_ueber_freeze_ms_erkannt_anker_letzter_wechsel() {
    let mut s = FreezeState::default();
    let r = feed(&mut s, 200, 1000.0, 1e6, |i| {
        if i < 30 {
            let x = i as f64;
            vec![("grid_total_w", -1200.0 + x), ("batteryPowerW", 2400.0 + x), ("pvTotalW", 5000.0 + x), ("soc", 60.0)]
        } else {
            vec![("grid_total_w", -1170.0), ("batteryPowerW", 2430.0), ("pvTotalW", 5030.0), ("soc", 60.0)]
        }
    });
    assert!(s.active);
    assert_eq!(s.reasons, vec!["identical_values"]);
    assert_eq!(s.anchor_ms, Some(1e6 + 30.0 * 1000.0));
    assert_eq!(r, None);
}

#[test]
fn uebergaenge_genau_einmal_erholung_raeumt_auf() {
    let mut s = FreezeState::default();
    let o = opts();
    let mut tr = Vec::new();
    for i in 0..300 {
        let x = i as f64;
        let v = if (20..200).contains(&i) {
            vals(&[("grid_total_w", -1000.0), ("batteryPowerW", 2000.0), ("pvTotalW", 3000.0), ("soc", 60.0)])
        } else {
            vals(&[("grid_total_w", -1000.0 - x), ("batteryPowerW", 2000.0 + x), ("pvTotalW", 3000.0 + x), ("soc", 60.0)])
        };
        if let Some(t) = evaluate_freeze(&mut s, &FreezeSample { now_ms: 1e6 + x * 1000.0, mono_ms: None, values: v }, &o) {
            tr.push((t, i));
        }
    }
    assert_eq!(tr.iter().map(|t| t.0).collect::<Vec<_>>(), vec![Transition::Freeze, Transition::Clear]);
    assert_eq!(tr[0].1, 80);
    assert!(!s.active);
    assert_eq!(s.since, None);
}

#[test]
fn langsames_polling_zu_wenige_samples() {
    let mut s = FreezeState::default();
    let v = || vec![("grid_total_w", -1000.0), ("batteryPowerW", 2000.0), ("pvTotalW", 3000.0), ("soc", 60.0)];
    feed(&mut s, 9, 30000.0, 1e6, |_| v());
    assert!(!s.active);
    feed(&mut s, 1, 30000.0, 1e6 + 9.0 * 30000.0, |_| v());
    assert!(s.active);
}

#[test]
fn ein_einziges_feld_reicht_nicht() {
    let mut s = FreezeState::default();
    feed(&mut s, 300, 1000.0, 1e6, |_| vec![("batteryPowerW", 2000.0)]);
    assert!(!s.active);
}

#[test]
fn teil_einfrierer_soc_steht_trotz_durchsatz() {
    let mut s = FreezeState::default();
    feed(&mut s, 2300, 1000.0, 1e6, |i| {
        vec![("grid_total_w", -1200.0 + (i % 7) as f64), ("batteryPowerW", -3000.0 - (i % 5) as f64), ("pvTotalW", 0.0), ("soc", 42.0)]
    });
    assert!(s.active);
    assert_eq!(s.reasons, vec!["soc_no_step"]);
    assert!(s.soc.expect("soc").throughput_wh >= 1800.0);
    assert_eq!(s.stalled_fields[0], "soc");
}

#[test]
fn absorption_bei_99_prozent_kein_einfrierer() {
    let mut s = FreezeState::default();
    feed(&mut s, 4000, 1000.0, 1e6, |i| {
        vec![
            ("grid_total_w", -300.0 + (i % 7) as f64),
            ("batteryPowerW", 1200.0 + (i % 5) as f64),
            ("pvTotalW", 4000.0 + (i % 11) as f64),
            ("soc", 99.0),
        ]
    });
    assert!(!s.active);
}

#[test]
fn ruhe_am_entlade_boden_kein_einfrierer() {
    let mut s = FreezeState::default();
    feed(&mut s, 4000, 1000.0, 1e6, |i| {
        vec![("grid_total_w", 900.0 + (i % 7) as f64), ("batteryPowerW", -1500.0 - (i % 5) as f64), ("pvTotalW", 0.0), ("soc", 6.0)]
    });
    assert!(!s.active);
}

#[test]
fn stehender_soc_ohne_durchsatz_normal() {
    let mut s = FreezeState::default();
    feed(&mut s, 3000, 1000.0, 1e6, |i| {
        vec![("grid_total_w", -500.0 + (i % 9) as f64), ("batteryPowerW", 0.0), ("pvTotalW", 0.0), ("soc", 42.0)]
    });
    assert!(!s.active);
}

#[test]
fn ohne_kapazitaet_bleibt_detektor_b_aus() {
    let o = resolve_freeze_options(&json!({ "victron": { "freezeWatchdog": { "freezeMs": 60000, "minSamples": 10 } } }));
    assert_eq!(o.soc_step_wh, 0.0);
    let mut s = FreezeState::default();
    for i in 0..2000 {
        let v = vals(&[("grid_total_w", -1200.0 + (i % 7) as f64), ("batteryPowerW", -3000.0), ("pvTotalW", 0.0), ("soc", 42.0)]);
        evaluate_freeze(&mut s, &FreezeSample { now_ms: 1e6 + i as f64 * 1000.0, mono_ms: None, values: v }, &o);
    }
    assert!(!s.active);
}

// ── Reaktion ──

#[derive(Default)]
struct Env {
    transport: String,
    can_drop: bool,
    logs: Mutex<Vec<(String, J, Option<String>)>>,
    notes: Mutex<Vec<J>>,
    drops: Mutex<usize>,
}
impl FreezeEnv for Env {
    fn push_log(&self, e: &str, d: J, l: Option<&str>) {
        self.logs.lock().expect("l").push((e.into(), d, l.map(str::to_string)));
    }
    fn notify(&self, m: J) {
        self.notes.lock().expect("l").push(m);
    }
    fn transport_type(&self) -> Option<String> {
        Some(self.transport.clone())
    }
    fn drop_connections(&self) -> Option<Result<J, String>> {
        if !self.can_drop {
            return None;
        }
        *self.drops.lock().expect("l") += 1;
        Some(Ok(json!(2)))
    }
}
impl Env {
    fn count(&self, e: &str) -> usize {
        self.logs.lock().expect("l").iter().filter(|l| l.0 == e).count()
    }
    fn drops(&self) -> usize {
        *self.drops.lock().expect("l")
    }
}

struct Rig {
    wd: FreezeWatchdog,
    t: Telemetry,
    env: Env,
    cfg: J,
}

fn rig(transport: &str, enabled: bool) -> Rig {
    let t = Telemetry {
        meter_ok: true,
        grid_total_w: Some(-1000.0),
        victron: true,
        soc: Some(60.0),
        battery_power_w: Some(2000.0),
        pv_total_w: Some(3000.0),
        ..Default::default()
    };
    let cfg = json!({ "updateChannel": "stable", "victron": { "freezeWatchdog": { "enabled": enabled, "freezeMs": 60000, "minSamples": 10, "reconnectMs": 60000 } }, "optimizer": { "batteryCapacityWh": 60000 } });
    Rig { wd: FreezeWatchdog::new(), t, env: Env { transport: transport.into(), can_drop: true, ..Default::default() }, cfg }
}

impl Rig {
    fn poll(&mut self, i: usize, frozen: bool) -> f64 {
        let now = 1e6 + i as f64 * 1000.0;
        let x = i as f64;
        self.t.meter_ok = true;
        self.t.meter_updated_at = now;
        self.t.meter_error = None;
        self.t.grid_total_w = Some(if frozen { -1000.0 } else { -1000.0 - x });
        self.t.battery_power_w = Some(if frozen { 2000.0 } else { 2000.0 + x });
        self.t.pv_total_w = Some(if frozen { 3000.0 } else { 3000.0 + x });
        self.t.field_updated_at =
            ["soc", "batteryPowerW", "pvPowerW"].iter().map(|k| (k.to_string(), Stamp { wall: now, mono: None })).collect();
        self.wd.tick(now, now, &self.cfg, &self.env, &mut self.t);
        now
    }
    fn poll_failed(&mut self, i: usize) {
        let now = 1e6 + i as f64 * 1000.0;
        self.t.meter_ok = false;
        self.t.meter_error = Some("modbus timeout".into());
        self.wd.tick(now, now, &self.cfg, &self.env, &mut self.t);
    }
}

#[test]
fn reaktion_rueckdatierung_meter_abwertung_alarm_reconnect() {
    let mut h = rig("modbus", true);
    for i in 0..20 {
        h.poll(i, false);
    }
    let mut now = 0.0;
    for i in 20..200 {
        now = h.poll(i, true);
    }
    let f = h.t.freeze.clone().expect("freeze");
    assert_eq!((f["active"].clone(), f["reason"].clone()), (json!(true), json!("identical_values")));
    let anchor = 1e6 + 20.0 * 1000.0;
    assert_eq!(h.t.field_updated_at["soc"].wall, anchor);
    assert_eq!(h.t.field_updated_at["batteryPowerW"].wall, anchor);
    assert!(now - h.t.field_updated_at["soc"].wall > 90000.0);
    assert!(!h.t.meter_ok);
    assert!(h.t.meter_error.as_deref().unwrap_or("").contains("eingefroren"));
    let alarms: Vec<_> = h.env.logs.lock().expect("l").iter().filter(|l| l.0 == "telemetry_freeze_detected").cloned().collect();
    assert_eq!(alarms.len(), 1);
    assert_eq!(alarms[0].2.as_deref(), Some("critical"));
    let n = h.env.notes.lock().expect("l")[0].clone();
    assert_eq!(n["level"], "critical");
    assert!(n["title"].as_str().unwrap_or("").contains("eingefroren"));
    assert_eq!(h.env.drops(), 2);
    assert_eq!(h.env.count("telemetry_freeze_reconnect"), 2);
}

#[test]
fn erholung_flag_faellt_stempel_unberuehrt() {
    let mut h = rig("modbus", true);
    for i in 0..20 {
        h.poll(i, false);
    }
    for i in 20..120 {
        h.poll(i, true);
    }
    assert!(h.t.freeze.is_some());
    let now = h.poll(120, false);
    assert_eq!(h.t.freeze, None);
    assert_eq!(h.t.field_updated_at["soc"].wall, now);
    assert_eq!(h.env.count("telemetry_freeze_cleared"), 1);
}

#[test]
fn fehlgeschlagene_reads_kein_einfrierer() {
    let mut h = rig("modbus", true);
    for i in 0..20 {
        h.poll(i, false);
    }
    for i in 20..300 {
        h.poll_failed(i);
    }
    assert_eq!(h.t.freeze, None);
    assert_eq!(h.env.drops(), 0);
}

#[test]
fn mqtt_transport_no_op() {
    let mut h = rig("mqtt", true);
    for i in 0..300 {
        h.poll(i, true);
    }
    assert_eq!(h.t.freeze, None);
    assert!(h.env.logs.lock().expect("l").is_empty());
    assert_eq!(h.env.drops(), 0);
}

#[test]
fn reconnect_je_episode_gedeckelt() {
    let mut h = rig("modbus", true);
    for i in 0..20 {
        h.poll(i, false);
    }
    for i in 20..2400 {
        h.poll(i, true);
    }
    assert_eq!(h.env.drops(), 3);
    assert_eq!(h.env.count("telemetry_freeze_reconnect_exhausted"), 1);
    assert!(h.t.freeze.is_some());
}

#[test]
fn waechter_aus_nur_erkennung() {
    let mut h = rig("modbus", false);
    for i in 0..20 {
        h.poll(i, false);
    }
    let mut now = 0.0;
    for i in 20..200 {
        now = h.poll(i, true);
    }
    assert_eq!(h.t.freeze, None);
    assert_eq!(h.t.freeze_suspect.as_ref().map(|s| s["active"].clone()), Some(json!(true)));
    assert_eq!(h.t.field_updated_at["batteryPowerW"].wall, now);
    assert!(h.t.meter_ok);
    assert_eq!(h.env.drops(), 0);
    assert_eq!(h.env.logs.lock().expect("l").iter().filter(|l| l.2.as_deref() == Some("critical")).count(), 0);
    assert_eq!(h.env.count("telemetry_freeze_suspected"), 1);
    h.poll(200, false);
    assert_eq!(h.t.freeze_suspect, None);
}

#[test]
fn waechter_einschalten_bei_stehenden_werten_alarm_kommt() {
    let mut h = rig("modbus", false);
    for i in 0..20 {
        h.poll(i, false);
    }
    for i in 20..120 {
        h.poll(i, true);
    }
    assert!(h.t.freeze_suspect.is_some());
    h.cfg["victron"]["freezeWatchdog"]["enabled"] = json!(true);
    for i in 120..300 {
        h.poll(i, true);
    }
    assert!(h.t.freeze.is_some());
    assert_eq!(h.t.freeze_suspect, None);
    assert_eq!(h.env.count("telemetry_freeze_detected"), 1);
}

// ── A26 monoton ──

const H3: f64 = 3.0 * 3_600_000.0;

struct Uhr {
    wall: f64,
    mono: f64,
}

fn a26_rig() -> Rig {
    let mut r = rig("modbus", true);
    r.cfg = json!({ "updateChannel": "dev", "victron": { "freezeWatchdog": { "enabled": true, "freezeMs": 60_000, "minSamples": 10, "reconnectMs": 30_000 } }, "optimizer": { "batteryCapacityWh": 60000 } });
    r
}

fn a26_poll(r: &mut Rig, c: &Uhr, i: &mut usize, frozen: bool) {
    *i += 1;
    let x = *i as f64;
    r.t.meter_ok = true;
    r.t.meter_updated_at = c.wall;
    r.t.grid_total_w = Some(if frozen { -1000.0 } else { -1000.0 - x });
    r.t.battery_power_w = Some(if frozen { 2000.0 } else { 2000.0 + x });
    r.t.pv_total_w = Some(if frozen { 3000.0 } else { 3000.0 + x });
    r.t.field_updated_at =
        ["soc", "batteryPowerW", "pvPowerW"].iter().map(|k| (k.to_string(), Stamp { wall: c.wall, mono: Some(c.mono) })).collect();
    r.wd.tick(c.wall, c.mono, &r.cfg, &r.env, &mut r.t);
}

#[test]
fn a26_sprung_vorwaerts_mitten_in_30_s_gleicher_werte_kein_fehlalarm() {
    let mut r = a26_rig();
    let mut c = Uhr { wall: 1.8e12, mono: 10_000.0 };
    let mut i = 0;
    for _ in 0..20 {
        a26_poll(&mut r, &c, &mut i, false);
        c.wall += 1000.0;
        c.mono += 1000.0;
    }
    for _ in 0..15 {
        a26_poll(&mut r, &c, &mut i, true);
        c.wall += 1000.0;
        c.mono += 1000.0;
    }
    c.wall += H3;
    for _ in 0..15 {
        a26_poll(&mut r, &c, &mut i, true);
        c.wall += 1000.0;
        c.mono += 1000.0;
    }
    assert_eq!(r.t.freeze, None);
    assert_eq!(r.env.logs.lock().expect("l").iter().filter(|l| l.2.as_deref() == Some("critical")).count(), 0);
}

#[test]
fn a26_ruecksprung_nach_60_s_laufzeit_erkannt_monoton_zurueckdatiert() {
    let mut r = a26_rig();
    let mut c = Uhr { wall: 1.8e12, mono: 10_000.0 };
    let mut i = 0;
    for _ in 0..20 {
        a26_poll(&mut r, &c, &mut i, false);
        c.wall += 1000.0;
        c.mono += 1000.0;
    }
    a26_poll(&mut r, &c, &mut i, true);
    c.wall += 1000.0;
    c.mono += 1000.0;
    c.wall -= H3;
    for _ in 0..80 {
        a26_poll(&mut r, &c, &mut i, true);
        c.wall += 1000.0;
        c.mono += 1000.0;
    }
    let f = r.t.freeze.clone().expect("erkannt trotz Rücksprung");
    let s = f["stalledForMs"].as_f64().expect("ms");
    assert!((60_000.0..120_000.0).contains(&s), "{s}");
    let age = c.mono - r.t.field_updated_at["batteryPowerW"].mono.expect("Marke");
    assert!(age >= 60_000.0, "zurückdatierter Stempel ist monoton alt: {age}");
    assert_eq!(r.env.drops(), 1);
}

/// Schärfer als die Node-Tests: deren Absorptions-/Boden-Fälle bleiben mit 1,3 bzw. 1,7 kWh unter der Schwelle von
/// 1,8 kWh – sie wären auch ohne SoC-Band grün (Hand-Mutation `dvhub-watch`). Hier 3,3 kWh Durchsatz bei 99 % und 6 %.
#[test]
fn soc_band_haelt_auch_ueber_der_durchsatz_schwelle() {
    for soc in [99.0, 6.0] {
        let mut s = FreezeState::default();
        feed(&mut s, 4000, 1000.0, 1e6, |i| {
            vec![
                ("grid_total_w", -300.0 + (i % 7) as f64),
                ("batteryPowerW", 3000.0 + (i % 5) as f64),
                ("pvTotalW", 4000.0 + (i % 11) as f64),
                ("soc", soc),
            ]
        });
        assert!(!s.active, "SoC {soc} %");
    }
    // Gegenprobe im Band: derselbe Durchsatz bei 50 % löst aus.
    let mut s = FreezeState::default();
    feed(&mut s, 4000, 1000.0, 1e6, |i| {
        vec![
            ("grid_total_w", -300.0 + (i % 7) as f64),
            ("batteryPowerW", 3000.0 + (i % 5) as f64),
            ("pvTotalW", 4000.0 + (i % 11) as f64),
            ("soc", 50.0),
        ]
    });
    assert!(s.active);
}
