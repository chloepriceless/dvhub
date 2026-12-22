//! `victron-alarms.js` @ 84694cce gegen Rust: Katalog, Dekodierung, aktive Alarme (Register und dbus), Banner-Nutzlast.

use dvhub_read::victron_alarms::*;
use serde_json::Value;

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w))),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        _ => a == b,
    }
}

fn vectors() -> Value {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/victron_alarms.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    d
}

fn kind(s: &str) -> Option<Kind> {
    serde_json::from_value::<Value>(Value::String(s.into())).ok().and_then(|v| match v.as_str()? {
        "ova" => Some(Kind::Ova),
        "na" => Some(Kind::Na),
        "pre" => Some(Kind::Pre),
        "bool" => Some(Kind::Bool),
        "vebusError" => Some(Kind::VebusError),
        _ => None,
    })
}

#[test]
fn katalog_wie_node() {
    let d = vectors();
    let c = &d["catalogs"];
    let v = |x: &dyn erased::Ser| x.to();
    assert!(same(&v(&VEBUS_BLOCK), &c["VEBUS_BLOCK"]) && same(&v(&BATTERY_BLOCK), &c["BATTERY_BLOCK"]));
    assert!(same(&v(&VEBUS_CATALOG.to_vec()), &c["VEBUS_CATALOG"]));
    assert!(same(&v(&BATTERY_CATALOG.to_vec()), &c["BATTERY_CATALOG"]));
    assert!(same(&v(&VEBUS_DBUS_CATALOG.to_vec()), &c["VEBUS_DBUS_CATALOG"]));
    assert!(same(&v(&BATTERY_DBUS_CATALOG.to_vec()), &c["BATTERY_DBUS_CATALOG"]));
    for (k, t) in c["VEBUS_ERROR_TEXT"].as_object().expect("o") {
        assert_eq!(vebus_error_text(k.parse().expect("n")), t.as_str());
    }
    assert_eq!((0..40).filter(|i| vebus_error_text(f64::from(*i)).is_some()).count(), c["VEBUS_ERROR_TEXT"].as_object().expect("o").len());
}

mod erased {
    pub trait Ser {
        fn to(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to(&self) -> serde_json::Value {
            serde_json::to_value(self).expect("ser")
        }
    }
}

#[test]
fn dekodierung_wie_node() {
    let d = vectors();
    for c in d["decode"].as_array().expect("d") {
        let got = serde_json::to_value(decode_alarm_value(kind(c["kind"].as_str().expect("k")), Some(&c["raw"]))).expect("v");
        assert!(same(&got, &c["out"]), "{} {}: node {} / rust {got}", c["kind"], c["raw"], c["out"]);
    }
}

#[test]
fn aktive_alarme_wie_node() {
    let d = vectors();
    let mut n = 0;
    for c in d["blocks"].as_array().expect("b") {
        let prev = c["prev"].as_array().cloned().unwrap_or_default();
        let got = build_active_alarms(
            c["units"]["vebus"].as_array().map(Vec::as_slice),
            c["units"]["battery"].as_array().map(Vec::as_slice),
            &prev,
            c["now"].as_f64().expect("now"),
        );
        n += got.len();
        let got = serde_json::to_value(got).expect("v");
        assert!(same(&got, &c["active"]), "Block: node {} / rust {got}", c["active"]);
    }
    for c in d["dbus"].as_array().expect("b") {
        let prev = c["prev"].as_array().cloned().unwrap_or_default();
        let got = build_active_alarms_from_dbus(&c["values"], &prev, c["now"].as_f64().expect("now"));
        n += got.len();
        let got = serde_json::to_value(got).expect("v");
        assert!(same(&got, &c["active"]), "dbus: node {} / rust {got}", c["active"]);
    }
    assert!(n >= 300, "zu wenig aktive Alarme: {n}");
}

#[test]
fn banner_nutzlast_wie_node() {
    let d = vectors();
    for c in d["payload"].as_array().expect("p") {
        let st = (!c["state"].is_null()).then_some(&c["state"]);
        let iv = (!c["pollIntervalMs"].is_null()).then_some(&c["pollIntervalMs"]);
        let got = build_victron_alarms_payload(st, c["now"].as_f64().expect("now"), iv);
        assert!(same(&got, &c["out"]), "{} / {}: node {} / rust {got}", c["state"], c["pollIntervalMs"], c["out"]);
    }
}
