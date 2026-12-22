//! Kreuzprobe – portiert aus Node `test/mqtt-crosscheck.test.js` (die 9 Kreuzprobe-Tests; die 6 „MQTT-Alarme/
//! Rücklesepunkt“-Tests prüfen den MQTT-Transport, `dvhub-read`) und den zwei Kreuzprobe-Tests aus
//! `test/monotone-rest-a26.test.js` @84694cce. Dazu der Dienst-Takt (Cache, Retained, Phasen-Summe, Alarm).

use dvhub_watch::mqtt_crosscheck::*;
use serde_json::{Value as J, json};
use std::sync::Mutex;

fn opts() -> CrossCheckOptions {
    resolve_crosscheck_options(&json!({ "victron": { "mqttCrossCheck": { "enabled": true, "sustainMs": 60000, "maxAgeMs": 60000 } } }))
}

fn fresh(v: &[(&'static str, f64)]) -> Snapshot {
    v.iter().map(|(k, x)| (*k, (*x, Some(1000.0)))).collect()
}

fn cmp(a: &Snapshot, b: &Snapshot, mem: &mut CrossMem, t: f64) -> (Vec<Mismatch>, Option<CrossTransition>) {
    compare_sources(a, b, mem, &opts(), t, t)
}

#[test]
fn gleiche_werte_kein_widerspruch() {
    let mut m = CrossMem::default();
    for i in 0..40 {
        let x = i as f64;
        let v = fresh(&[("soc", 55.0), ("batteryPowerW", -1200.0 + x), ("gridTotalW", 800.0 + x)]);
        cmp(&v, &v, &mut m, 1e6 + x * 15000.0);
    }
    assert!(!m.active);
}

#[test]
fn kleine_abweichungen_in_toleranz() {
    let mut m = CrossMem::default();
    for i in 0..40 {
        cmp(
            &fresh(&[("soc", 55.0), ("batteryPowerW", -1200.0), ("gridTotalW", 800.0)]),
            &fresh(&[("soc", 53.0), ("batteryPowerW", -1450.0), ("gridTotalW", 1050.0)]),
            &mut m,
            1e6 + i as f64 * 15000.0,
        );
    }
    assert!(!m.active);
}

#[test]
fn anhaltender_widerspruch_nach_sustain_ms_einmal() {
    let mut m = CrossMem::default();
    let mut tr = Vec::new();
    for i in 0..40 {
        let (_, t) = cmp(
            &fresh(&[("soc", 11.0), ("batteryPowerW", -200.0), ("gridTotalW", -150.0)]),
            &fresh(&[("soc", 7.0), ("batteryPowerW", -100.0), ("gridTotalW", 6400.0)]),
            &mut m,
            1e6 + i as f64 * 15000.0,
        );
        if let Some(t) = t {
            tr.push((t, i));
        }
    }
    assert_eq!(tr, vec![(CrossTransition::Mismatch, 4)]);
    assert!(m.active);
    let mut keys: Vec<_> = m.mismatches.iter().map(|x| x.key).collect();
    keys.sort();
    assert_eq!(keys, vec!["gridTotalW", "soc"]);
}

#[test]
fn kurzer_ausreisser_loest_nicht_aus() {
    let mut m = CrossMem::default();
    for i in 0..40 {
        let spike = (10..12).contains(&i);
        cmp(
            &fresh(&[("soc", 55.0), ("batteryPowerW", -1200.0), ("gridTotalW", if spike { 6000.0 } else { 800.0 })]),
            &fresh(&[("soc", 55.0), ("batteryPowerW", -1200.0), ("gridTotalW", 800.0)]),
            &mut m,
            1e6 + i as f64 * 15000.0,
        );
    }
    assert!(!m.active);
}

#[test]
fn erholung_genau_ein_uebergang_zurueck() {
    let mut m = CrossMem::default();
    let mut tr = Vec::new();
    for i in 0..40 {
        let bad = (5..25).contains(&i);
        let (_, t) = cmp(
            &fresh(&[("soc", 55.0), ("batteryPowerW", -1200.0), ("gridTotalW", 800.0)]),
            &fresh(&[("soc", if bad { 40.0 } else { 55.0 }), ("batteryPowerW", -1200.0), ("gridTotalW", 800.0)]),
            &mut m,
            1e6 + i as f64 * 15000.0,
        );
        tr.extend(t);
    }
    assert_eq!(tr, vec![CrossTransition::Mismatch, CrossTransition::Clear]);
    assert!(!m.active);
    assert_eq!(m.since, None);
}

#[test]
fn veraltete_werte_einer_seite_kein_widerspruch() {
    let mut m = CrossMem::default();
    let alt: Snapshot = [("soc", (11.0, Some(300000.0))), ("gridTotalW", (-150.0, Some(300000.0)))].into_iter().collect();
    for i in 0..40 {
        cmp(&alt, &fresh(&[("soc", 7.0), ("batteryPowerW", -100.0), ("gridTotalW", 6400.0)]), &mut m, 1e6 + i as f64 * 15000.0);
    }
    assert!(!m.active);
}

#[test]
fn fehlende_zweitquelle_loest_nie_aus() {
    let mut m = CrossMem::default();
    for i in 0..40 {
        cmp(&Snapshot::new(), &fresh(&[("soc", 7.0), ("batteryPowerW", -100.0), ("gridTotalW", 6400.0)]), &mut m, 1e6 + i as f64 * 15000.0);
    }
    assert!(!m.active);
}

#[test]
fn optionen_default_aus_broker_portal_fallen_zurueck() {
    assert!(!resolve_crosscheck_options(&json!({})).enabled);
    let o = resolve_crosscheck_options(&json!({
        "updateChannel": "dev",
        "victron": { "host": "10.0.0.9", "mqtt": { "portalId": "abc123", "password": "geheim" }, "mqttCrossCheck": { "enabled": true } }
    }));
    assert!(o.enabled);
    assert_eq!(o.broker, "mqtts://10.0.0.9:8883");
    assert_eq!(o.portal_id, "abc123");
    assert_eq!(o.password, "geheim");
    // Beta-Gate: im stabilen Kanal aus, auch mit enabled:true.
    assert!(!resolve_crosscheck_options(&json!({ "victron": { "mqttCrossCheck": { "enabled": true } } })).enabled);
}

#[test]
fn feld_katalog_drei_groessen() {
    assert_eq!(CROSSCHECK_FIELDS.iter().map(|f| f.key).collect::<Vec<_>>(), vec!["soc", "batteryPowerW", "gridTotalW"]);
}

const H3: f64 = 3.0 * 3_600_000.0;

#[test]
fn a26_sprung_vorwaerts_5_s_widerspruch_kein_anhaltender() {
    let o = resolve_crosscheck_options(&json!({}));
    let mut m = CrossMem::default();
    let (mut wall, mut mono) = (1.8e12, 10_000.0);
    let a: Snapshot = [("soc", (50.0, None))].into_iter().collect();
    let b: Snapshot = [("soc", (70.0, None))].into_iter().collect();
    compare_sources(&a, &b, &mut m, &o, wall, mono);
    wall += H3;
    wall += 5000.0;
    mono += 5000.0;
    assert!(compare_sources(&a, &b, &mut m, &o, wall, mono).0.is_empty());
}

#[test]
fn a26_ruecksprung_anhaltender_widerspruch_nach_180_s_laufzeit() {
    let o = resolve_crosscheck_options(&json!({}));
    let mut m = CrossMem::default();
    let (mut wall, mut mono) = (1.8e12, 10_000.0);
    let a: Snapshot = [("soc", (50.0, None))].into_iter().collect();
    let b: Snapshot = [("soc", (70.0, None))].into_iter().collect();
    compare_sources(&a, &b, &mut m, &o, wall, mono);
    wall -= H3;
    wall += 181_000.0;
    mono += 181_000.0;
    let (ms, t) = compare_sources(&a, &b, &mut m, &o, wall, mono);
    assert_eq!(t, Some(CrossTransition::Mismatch));
    assert_eq!(ms[0].seit_ms, 181_000.0);
}

// ── Dienst ──

#[derive(Default)]
struct Env(Mutex<Vec<(String, J, Option<String>)>>);
impl CrossCheckEnv for Env {
    fn push_log(&self, e: &str, d: J, l: Option<&str>) {
        self.0.lock().expect("l").push((e.into(), d, l.map(str::to_string)));
    }
}

#[test]
fn dienst_cache_retained_phasen_und_alarm() {
    let cfg = json!({ "updateChannel": "dev", "victron": { "mqtt": { "portalId": "p1" }, "mqttCrossCheck": { "enabled": true, "sustainMs": 30000 } } });
    let mut cc = CrossCheck::new();
    let env = Env::default();
    let o = resolve_crosscheck_options(&cfg);
    let mv = ModbusView {
        soc: Some((7.0, Some(1000.0))),
        battery_power_w: Some((-100.0, Some(1000.0))),
        grid_total_w: Some((6400.0, Some(1000.0))),
    };
    let feed = |cc: &mut CrossCheck, t: f64, retain: bool| {
        cc.on_message("N/p1/system/0/Dc/Battery/Soc", br#"{"value":11}"#, retain, t, t);
        cc.on_message("N/p1/system/0/Ac/Grid/L1/Power", br#"{"value":100}"#, retain, t, t);
        cc.on_message("N/p1/system/0/Ac/Grid/L2/Power", br#"{"value":50}"#, retain, t, t);
    };
    // Nur Retained: kein Wert im Cache → nichts zu vergleichen.
    feed(&mut cc, 0.0, true);
    assert!(cc.mqtt_snapshot(&o, false, 0.0, Some(0.0)).is_empty());
    let mut events = Vec::new();
    for i in 0..5 {
        let t = i as f64 * 15000.0;
        feed(&mut cc, t, false);
        let s = cc.mqtt_snapshot(&o, false, t, Some(t));
        assert_eq!(s["gridTotalW"].0, -150.0, "Venus positiv = Bezug → DVhub-Vorzeichen");
        cc.compare(&cfg, &mv, t, Some(t), &env);
        events.push(cc.source_mismatch.is_some());
    }
    assert_eq!(events, vec![false, false, true, true, true], "nach 30 s anhaltend");
    let logs = env.0.lock().expect("l");
    assert_eq!(logs.iter().filter(|l| l.0 == "telemetry_source_mismatch").count(), 1);
    let sm = cc.source_mismatch.clone().expect("sm");
    assert_eq!(sm["fields"], json!(["soc", "gridTotalW"]));
    drop(logs);
    // Ausgeschaltet → kein Zustand.
    cc.compare(&json!({}), &mv, 1e6, Some(1e6), &env);
    assert_eq!(cc.source_mismatch, None);
}
