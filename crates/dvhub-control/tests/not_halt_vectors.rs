//! Abspieltest: Node `services/emergency-stop/policy.js` (@8c0f34ea, Vektoren @84694cce) gegen `dvhub_control::not_halt`.
//!
//! Jeder reine Vektor wird mit der Rust-Richtlinie nachgerechnet und muss gleich sein. Ohne Gegenstück (gezählt, nicht
//! verglichen): `notHaltActive`/`setNotHaltProbe` – globaler Modulzustand, den Rust als Eingabe bekommt
//! (`docs/ABWEICHUNGEN.md` P5-1). Die Gegenprobe verfälscht jedes erwartete Ergebnis und verlangt, dass der Vergleich
//! dann scheitert.

mod common;

use common::{arg, js_string, who};
use dvhub_control::not_halt::{
    NotHaltClass, NotHaltPolicy, allows_control_source, allows_dv_reason, allows_feed_in_source, not_halt_continues, suspended_labels,
};
use dvhub_vectors::{Vector, diff, load, same};
use serde_json::{Value, json};

const MODUL: &str = "services/emergency-stop/policy.js";
/// Exporte ohne Rust-Gegenstück (Modulzustand).
const OHNE_GEGENSTUECK: [&str; 2] = ["notHaltActive", "setNotHaltProbe"];

/// Richtlinie aus dem zweiten Argument: fehlt → Vorgabe (alle aus); Objekt → Klasse an, wenn ihr Wert `=== true`.
fn policy_of(v: Option<Value>) -> Result<NotHaltPolicy, String> {
    match v {
        None => Ok(NotHaltPolicy::AS_IF_OFF),
        Some(Value::Object(m)) => Ok(NotHaltClass::ALL
            .into_iter()
            .fold(NotHaltPolicy::AS_IF_OFF, |p, c| p.with(c, m.get(c.as_str()) == Some(&Value::Bool(true))))),
        Some(other) => Err(format!("Richtlinie {other} ist kein Objekt – Form in Rust nicht vorgesehen")),
    }
}

/// Rust-Ergebnis zum Vektor; `Ok(None)` = kein Gegenstück.
fn rust(v: &Vector) -> Result<Option<Value>, String> {
    let s = |i| arg(v, i).map(|a| js_string(a.as_ref()));
    let out = match v.function.as_str() {
        "notHaltAllowsControlSource" => json!(allows_control_source(&s(0)?, &policy_of(arg(v, 1)?)?)),
        "notHaltAllowsDvReason" => json!(allows_dv_reason(&s(0)?, &policy_of(arg(v, 1)?)?)),
        "notHaltAllowsFeedInSource" => json!(allows_feed_in_source(&s(0)?, &policy_of(arg(v, 1)?)?)),
        "notHaltContinues" => {
            // `cls != null && policy[cls] === true`: null/undefined → nein, sonst über den Namen.
            let cls = match arg(v, 0)? {
                None | Some(Value::Null) => None,
                Some(x) => NotHaltClass::from_name(&js_string(Some(&x))),
            };
            json!(not_halt_continues(cls, &policy_of(arg(v, 1)?)?))
        }
        "notHaltSuspendedLabels" => json!(suspended_labels(&policy_of(arg(v, 0)?)?)),
        f if OHNE_GEGENSTUECK.contains(&f) => return Ok(None),
        f => return Err(format!("unbekannter Export {f} – Rust-Gegenstück fehlt")),
    };
    Ok(Some(out))
}

/// Reine Vektoren. `policy.js` liest keine Uhr (kein `performance`/`Date` im Modul): Aufrufe, die nur wegen einer im
/// Test gemockten `performance.now` als unrein markiert sind (Hook-Sonde seit dem Neuzug auf 84694cce), sind
/// trotzdem rein und werden mit verglichen – sonst blieben nur 30 von 50 Aufrufen übrig.
fn vectors() -> Vec<Vector> {
    load(MODUL)
        .expect("Vektoren")
        .into_iter()
        .filter(|v| v.pure_function() || (v.impure.iter().all(|i| i == "mocked:performance.now") && v.events.is_none() && v.ext.is_empty()))
        .collect()
}

#[test]
fn richtlinie_wie_node() {
    let (mut gleich, mut ohne) = (0, 0);
    let mut fehler = Vec::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf – nicht vorgesehen", who(&v)));
        match rust(&v) {
            Ok(Some(got)) if same(&got, want) => gleich += 1,
            Ok(Some(got)) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
            Ok(None) => ohne += 1,
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("{MODUL}: {gleich} gleich, {ohne} ohne Rust-Gegenstück");
    assert!(fehler.is_empty(), "Rust weicht von Node ab:\n{}", fehler.join("\n"));
    assert!(gleich >= 40, "zu wenige vergleichbare Vektoren ({gleich}) – Vektoren neu ziehen?");
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let Ok(Some(got)) = rust(&v) else { continue };
        let falsch = match v.returns() {
            Some(Value::Bool(b)) => json!(!b),
            Some(Value::Array(a)) => Value::Array(a[..a.len().saturating_sub(1)].to_vec()),
            other => panic!("{}: unerwartete Ergebnisform {other:?}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 40);
}

#[test]
fn jeder_export_hat_gegenstueck_oder_ist_benannt() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    let m = pin.modul(MODUL).expect("Modul in der PIN");
    for f in &m.fns {
        let bekannt = OHNE_GEGENSTUECK.contains(&f.name.as_str())
            || [
                "notHaltAllowsControlSource",
                "notHaltAllowsDvReason",
                "notHaltAllowsFeedInSource",
                "notHaltContinues",
                "notHaltSuspendedLabels",
            ]
            .contains(&f.name.as_str());
        assert!(bekannt, "neuer Export {} – Rust nachziehen", f.name);
    }
}
