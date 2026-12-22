//! Modbus-Gesundheit je WR (N5, M7b, M22) – Port von Node `test/modbus-health.test.js` @84694cce (17 Fälle). Die
//! Node-Fälle über `wrap(transport)` laufen hier über `record(…)` mit derselben Anfrage-Angabe, die der Rust-Bus
//! je Anfrage meldet (Rust hat keinen Transport-Wrapper; „null-Transport“ entfällt, siehe `docs/abweichungen/P07.md`).

use dvhub_sungrow::log::{Level, PushLog};
use dvhub_sungrow::modbus_health::{HealthClock, ModbusHealth, RequestInfo, classify_modbus_error};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct C(Mutex<f64>);
impl C {
    fn advance(&self, ms: f64) {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) += ms;
    }
}
impl HealthClock for C {
    fn wall_ms(&self) -> i64 {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner) as i64
    }
    fn mono_ms(&self) -> f64 {
        *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type Logs = Arc<Mutex<Vec<(String, Value, Level)>>>;

fn health(start: f64, wr: Option<&str>, source: Option<&str>, with_log: bool) -> (Arc<C>, ModbusHealth, Logs) {
    let c = Arc::new(C(Mutex::new(start)));
    let logs: Logs = Arc::default();
    let l = logs.clone();
    let push: Option<PushLog> = with_log.then(|| {
        let f: PushLog = Arc::new(move |e: &str, d: Value, lv: Level| {
            l.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((e.to_string(), d, lv))
        });
        f
    });
    let h = ModbusHealth::new(c.clone(), push, wr, source);
    (c, h, logs)
}

fn logs(l: &Logs) -> Vec<(String, Value, Level)> {
    l.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn read(address: u16, quantity: u16) -> RequestInfo {
    RequestInfo::read(4, address, quantity, None)
}
fn refused_info(address: u16, quantity: u16) -> RequestInfo {
    RequestInfo::read(4, address, quantity, Some("ECONNREFUSED".into()))
}
const REFUSED: &str = "connect ECONNREFUSED 192.168.68.83:502";

#[test]
fn zaehlt_anfragen_median_nach_startphase() {
    let (c, h, _) = health(1_000_000.0, None, None, false);
    h.record(true, 20.0, "", Some(&read(5, 1)));
    assert_eq!(h.snapshot()["responseMs"], Value::Null, "Startphase: noch keine Antwortzeit");
    c.advance(61_000.0);
    h.record(true, 20.0, "", Some(&read(6, 1)));
    let s = h.snapshot();
    assert_eq!(s["totalRequests"], 2);
    assert_eq!(s["responseMs"], 20);
    assert_eq!(s["errors24h"], 0);
    assert_eq!(s["lastError"], Value::Null);
}

#[test]
fn m7b_gleitender_median_startphase_uebersprungen() {
    let (c, h, _) = health(2_000_000.0, None, None, false);
    h.record(true, 6436.0, "", None);
    assert_eq!(h.response_ms(), None);
    c.advance(61_000.0);
    for ms in [500.0, 100.0, 600.0, 400.0, 50.0] {
        h.record(true, ms, "", None);
    }
    assert_eq!(h.response_ms(), Some(400.0));
}

#[test]
fn fehler_eingeordnet_und_gemerkt() {
    let (_, h, _) = health(2_000_000.0, None, None, false);
    h.record(false, 0.0, "modbus exception 4", Some(&read(1, 1)));
    let s = h.snapshot();
    assert_eq!(s["errors24h"], 1);
    assert_eq!(s["lastError"]["kind"], "exception");
    assert!(s["lastError"]["message"].as_str().unwrap_or("").contains("exception 4"));
    assert_eq!(s["lastError"]["at"], 2_000_000);
}

#[test]
fn timeout_als_timeout() {
    let (_, h, _) = health(3_000_000.0, None, None, false);
    h.record(false, 0.0, "modbus timeout", Some(&read(1, 1)));
    assert_eq!(h.snapshot()["lastError"]["kind"], "timeout");
}

#[test]
fn fehler_aelter_24h_zaehlen_nicht() {
    let (c, h, _) = health(10_000_000.0, None, None, false);
    h.record(false, 0.0, "modbus exception 2", None);
    c.advance(23.0 * 3_600_000.0);
    h.record(false, 0.0, "modbus timeout", None);
    assert_eq!(h.snapshot()["errors24h"], 2);
    c.advance(2.0 * 3_600_000.0);
    assert_eq!(h.snapshot()["errors24h"], 1);
}

#[test]
fn anfragen_je_sekunde_10s_fenster() {
    let (c, h, _) = health(5_000_000.0, None, None, false);
    for _ in 0..10 {
        h.record(true, 5.0, "", None);
        c.advance(1000.0);
    }
    let r = h.snapshot()["requestsPerSec"].as_f64().unwrap_or(-1.0);
    assert!((0.9..=1.3).contains(&r), "rate {r}");
    c.advance(20_000.0);
    assert_eq!(h.snapshot()["requestsPerSec"], 0);
}

#[test]
fn m7b_geteilter_zaehler_poll_und_ems() {
    let (_, h, _) = health(1_000_000.0, None, None, false);
    let h = Arc::new(h);
    let (poll, ems) = (h.clone(), h.clone());
    poll.record(true, 10.0, "", None);
    poll.record(true, 10.0, "", None);
    ems.record(true, 500.0, "", None);
    assert_eq!(h.snapshot()["totalRequests"], 3);
}

#[test]
fn m22_econnrefused_ist_refused() {
    let (_, h, _) = health(1_000_000.0, None, None, false);
    h.record(false, 0.0, REFUSED, Some(&refused_info(12999, 46)));
    assert_eq!(h.snapshot()["lastError"]["kind"], "refused");
    assert_eq!(h.snapshot()["lastError"]["code"], "ECONNREFUSED");
}

#[test]
fn m22_einordnung() {
    let k = |m: &str, c: Option<&str>| {
        let e = classify_modbus_error(m, c);
        (e.kind, e.code)
    };
    assert_eq!(k("modbus exception 4", None), ("exception", json!(4)));
    assert_eq!(k("connect ECONNREFUSED 1.2.3.4:502", Some("ECONNREFUSED")), ("refused", json!("ECONNREFUSED")));
    assert_eq!(k("connect ECONNREFUSED 1.2.3.4:502", None), ("refused", json!("ECONNREFUSED")));
    assert_eq!(k("modbus timeout", None).0, "timeout");
    assert_eq!(k("modbus connect timeout", None).0, "timeout");
    assert_eq!(k("read ECONNRESET", Some("ECONNRESET")), ("reset", json!("ECONNRESET")));
    assert_eq!(k("connection closed", None).0, "reset");
    assert_eq!(k("connect EHOSTUNREACH 1.2.3.4:502", Some("EHOSTUNREACH")), ("unreachable", json!("EHOSTUNREACH")));
    assert_eq!(k("invalid modbus response", None).0, "other");
}

#[test]
fn m22_erster_fehler_eine_logzeile() {
    let (_, h, l) = health(1_000_000.0, Some("slave"), Some("ems"), true);
    h.record(false, 0.0, "modbus exception 4", Some(&RequestInfo::write(6, 13051, 1200, None)));
    let l = logs(&l);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].0, "sungrow_modbus_error");
    assert_eq!(l[0].2, Level::Warn);
    let d = &l[0].1;
    assert_eq!(
        [&d["wr"], &d["source"], &d["kind"], &d["code"], &d["fc"], &d["address"], &d["register"], &d["value"]],
        [&json!("slave"), &json!("ems"), &json!("exception"), &json!(4), &json!(6), &json!(13051), &json!(13052), &json!(1200)]
    );
    assert!(d["message"].as_str().unwrap_or("").contains("exception 4"));
    assert!(d.get("host").is_none(), "keine LAN-Adresse im Log");
}

#[test]
fn m22_haeufung_eine_zusammenfassung() {
    let (c, h, l) = health(1_000_000.0, Some("master"), None, true);
    for _ in 0..12 {
        h.record(false, 0.0, REFUSED, Some(&refused_info(5213, 2)));
        c.advance(5000.0);
    }
    assert_eq!(logs(&l).len(), 1, "nur der erste Fehler einzeln");
    h.snapshot();
    let ls = logs(&l);
    assert_eq!(ls.len(), 2);
    assert_eq!(ls[1].0, "sungrow_modbus_error_summary");
    assert_eq!(ls[1].1["count"], 12);
    assert_eq!(ls[1].1["text"], "12 Fehler in 60 s, Master, ECONNREFUSED");
    assert_eq!(ls[1].1["kinds"], json!({ "refused": 12 }));
    assert_eq!(h.snapshot()["errors24h"], 12);
    assert_eq!(h.snapshot()["lastError"]["kind"], "refused");
}

#[test]
fn m22_dauerstoerung_laeuft_nicht_ueber() {
    let (c, h, l) = health(1_000_000.0, Some("slave"), Some("poll"), true);
    for _ in 0..720 {
        h.record(false, 0.0, REFUSED, Some(&refused_info(12999, 46)));
        c.advance(5000.0);
    }
    h.snapshot();
    let ls = logs(&l);
    assert!(ls.len() <= 10, "höchstens ~10 Zeilen je Stunde: {}", ls.len());
    let total: u64 =
        ls.iter().map(|(e, d, _)| if e == "sungrow_modbus_error_summary" { d["count"].as_u64().unwrap_or(0) } else { 1 }).sum();
    assert!(total >= 700, "alle Fehler gezählt ({total})");
    c.advance(16.0 * 60_000.0);
    h.snapshot();
    let before = logs(&l).len();
    h.record(false, 0.0, REFUSED, Some(&refused_info(12999, 46)));
    let ls = logs(&l);
    assert_eq!(ls.len(), before + 1);
    assert_eq!(ls[ls.len() - 1].0, "sungrow_modbus_error");
}

#[test]
fn m22_ohne_pushlog_nur_zaehler() {
    let (_, h, l) = health(1_000_000.0, None, None, false);
    h.record(false, 0.0, REFUSED, Some(&refused_info(1, 1)));
    assert_eq!(h.snapshot()["errors24h"], 1);
    assert!(logs(&l).is_empty());
}

#[test]
fn nach_ruhiger_minute_wieder_sofort_einzeln() {
    let (c, h, l) = health(1_000_000.0, Some("master"), None, true);
    h.record(false, 0.0, "modbus timeout", Some(&read(1, 1)));
    c.advance(5000.0);
    h.record(false, 0.0, "modbus timeout", Some(&read(1, 1)));
    for _ in 0..12 {
        c.advance(5000.0);
        h.record(true, 5.0, "", Some(&read(1, 1)));
    }
    c.advance(10_000.0);
    let before = logs(&l).len();
    h.record(false, 0.0, "modbus timeout", Some(&read(5213, 2)));
    let ls = logs(&l);
    assert_eq!(ls.len(), before + 1, "sofort eine Zeile");
    assert_eq!(ls[ls.len() - 1].0, "sungrow_modbus_error");
    assert_eq!(ls[ls.len() - 1].1["register"], 5214);
}

#[test]
fn keine_lan_adresse_in_meldung_und_letztem_fehler() {
    let (_, h, l) = health(1_000_000.0, Some("slave"), Some("poll"), true);
    h.record(false, 0.0, REFUSED, Some(&refused_info(12999, 46)));
    let all = format!("{:?}{}", logs(&l).iter().map(|x| x.1.to_string()).collect::<Vec<_>>(), h.snapshot());
    assert!(!all.contains("192.168.68.83"), "{all}");
    assert!(!all.contains(":502"), "{all}");
    let ls = logs(&l);
    assert!(ls[0].1["message"].as_str().unwrap_or("").contains("ECONNREFUSED"));
    assert_eq!(ls[0].1["kind"], "refused");
}

#[test]
fn fc16_write_behaelt_wert() {
    let (c, h, l) = health(1_000_000.0, Some("master"), None, true);
    h.record(false, 0.0, "modbus exception 3", Some(&RequestInfo::write(16, 13079, 30, None)));
    let d = logs(&l)[0].1.clone();
    assert_eq!(
        [&d["fc"], &d["address"], &d["register"], &d["value"], &d["quantity"]],
        [&json!(16), &json!(13079), &json!(13080), &json!(30), &json!(1)]
    );
    h.record(false, 0.0, "modbus exception 3", Some(&RequestInfo::write(16, 13049, 2, None)));
    c.advance(61_000.0);
    h.snapshot();
}
