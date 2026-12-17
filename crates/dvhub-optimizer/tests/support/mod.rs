//! Abspielen der Golden-Vektoren dieses Crates (`crates/dvhub-optimizer/testdata/vectors`, Node 84694cce, Format `dvhub.vector/1`).
//! Vorlage: `crates/dvhub-prices/tests/support/mod.rs`, um Abweichungs-Umformung ergänzt.
#![allow(dead_code)]

use dvhub_vectors::{Ext, Outcome, Vector, diff, is_undefined, same};
use serde_json::Value;
use std::path::PathBuf;

pub fn dir() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/vectors"))
}

/// Alle Vektoren einer Funktion (Datei = Node-Modulpfad mit Punkten, wie `dvhub_vectors::file_name_of`).
pub fn load(modul: &str, function: &str) -> Vec<Vector> {
    let p = dir().join(dvhub_vectors::file_name_of(modul));
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Vector::parse(l).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .filter(|v| v.function == function)
        .collect()
}

/// Argument `i`; `undefined` und fehlend → `None`.
pub fn arg(v: &Vector, i: usize) -> Option<&Value> {
    v.args.get(i).filter(|a| !is_undefined(a))
}

/// Feld eines Options-Objekts (`undefined` → `None`).
pub fn opt<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|o| o.get(key)).filter(|a| !is_undefined(a))
}

/// Ergebnis eines Rust-Aufrufs: Wert oder Wurf (Fehlertext).
pub enum Got {
    Ok(Value),
    Throws(String),
}

/// Spielt alle Vektoren ab und meldet jede Abweichung; `min` = Mindestzahl verglichener Vektoren (gegen leere Dateien).
pub fn replay(modul: &str, function: &str, min: usize, f: impl FnMut(&Vector) -> Option<Got>) -> usize {
    replay_mapped(modul, function, min, |_| {}, f)
}

/// Wie [`replay`], aber das Node-Soll wird vorher mit `deviate` umgeformt: nur für dokumentierte Abweichungen
/// (`docs/abweichungen/P09.md`), z. B. A-P09-1 Strafe 100 statt 10 €/kWh.
pub fn replay_mapped(
    modul: &str,
    function: &str,
    min: usize,
    deviate: impl Fn(&mut Value),
    mut f: impl FnMut(&Vector) -> Option<Got>,
) -> usize {
    let list = load(modul, function);
    let mut checked = 0;
    let mut bad = Vec::new();
    for v in &list {
        if !v.replayable() {
            continue;
        }
        let Some(got) = f(v) else { continue };
        checked += 1;
        match (&v.outcome, got) {
            (Outcome::Returns(want), Got::Ok(have)) => {
                let mut want = strip_undefined(want);
                deviate(&mut want);
                let want = &want;
                if !same(want, &have) {
                    bad.push(format!(
                        "{} args={} → {}",
                        v.src,
                        short(&Value::Array(v.args.clone())),
                        diff(want, &have).unwrap_or_default()
                    ));
                }
            }
            (Outcome::Throws(_), Got::Throws(_)) => {}
            (Outcome::Throws(t), Got::Ok(have)) => {
                bad.push(format!("{} args={}: Node wirft {t}, Rust liefert {}", v.src, short(&Value::Array(v.args.clone())), short(&have)))
            }
            (Outcome::Returns(want), Got::Throws(e)) => {
                bad.push(format!("{} args={}: Node liefert {}, Rust wirft {e}", v.src, short(&Value::Array(v.args.clone())), short(want)))
            }
            (Outcome::Pending, _) => checked -= 1,
        }
    }
    assert!(
        bad.is_empty(),
        "{modul}#{function}: {} von {checked} weichen ab:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
    assert!(checked >= min, "{modul}#{function}: nur {checked} Vektoren verglichen (erwartet ≥ {min})");
    checked
}

/// JSON-Sicht: ein Objektfeld mit `undefined` gibt es in `JSON.stringify` nicht (Liste: `null`).
pub fn strip_undefined(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            Value::Object(m.iter().filter(|(_, x)| !is_undefined(x)).map(|(k, x)| (k.clone(), strip_undefined(x))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(strip_undefined).collect()),
        other => other.clone(),
    }
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 400 { format!("{}…", s.chars().take(400).collect::<String>()) } else { s }
}

/// Wert eines Rückrufs (erster Eintrag mit diesem Etikett).
pub fn callback_result<'a>(v: &'a Vector, label: &str) -> Option<&'a Value> {
    v.ext.iter().find_map(|e| match e {
        Ext::Callback { label: l, outcome: Outcome::Returns(r), .. } if l == label => Some(r),
        _ => None,
    })
}

/// Hat der Vektor einen Rückruf mit diesem Etikett?
pub fn has_callback(v: &Vector, label: &str) -> bool {
    v.ext.iter().any(|e| matches!(e, Ext::Callback { label: l, .. } if l == label))
}

pub fn ok(v: Value) -> Option<Got> {
    Some(Got::Ok(v))
}

/// Gelesene Uhr (`Date.now` …), erster Eintrag mit diesem Etikett.
pub fn clock_value(v: &Vector, label: &str) -> Option<f64> {
    v.ext.iter().find_map(|e| match e {
        Ext::Clock { label: l, value } if l == label => dvhub_vectors::as_f64(value),
        _ => None,
    })
}

/// Ergebnis eines Rückrufs mit genau diesen Argumenten (für reine Rückrufe wie `ev.execW(rate)`).
pub fn callback_for<'a>(v: &'a Vector, label: &str, args: &[Value]) -> Option<&'a Value> {
    v.ext.iter().find_map(|e| match e {
        Ext::Callback { label: l, args: a, outcome: Outcome::Returns(r), .. }
            if l == label && a.len() == args.len() && a.iter().zip(args).all(|(x, y)| same(x, y)) =>
        {
            Some(r)
        }
        _ => None,
    })
}

/// Alle Zahlen gleich `from` unter `key` (rekursiv) durch `to` ersetzen.
pub fn replace_number_at(v: &mut Value, key: &str, from: f64, to: f64) {
    match v {
        Value::Object(m) => {
            for (k, x) in m.iter_mut() {
                if k == key && dvhub_vectors::as_f64(x) == Some(from) {
                    *x = serde_json::json!(to);
                } else {
                    replace_number_at(x, key, from, to);
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(|x| replace_number_at(x, key, from, to)),
        _ => {}
    }
}

/// In allen Texten `from` durch `to` ersetzen.
pub fn replace_text(v: &mut Value, from: &str, to: &str) {
    match v {
        Value::String(s) if s.contains(from) => *s = s.replace(from, to),
        Value::Object(m) => m.values_mut().for_each(|x| replace_text(x, from, to)),
        Value::Array(a) => a.iter_mut().for_each(|x| replace_text(x, from, to)),
        _ => {}
    }
}
