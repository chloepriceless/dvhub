//! Abspieltest: Node `schedule-runtime.js` @84694cce gegen `dvhub_control::schedule_runtime`.
//!
//! Der P2-Hook zieht dieses Modul nicht; die Vektoren erzeugt `tools/schedule-runtime-vectors.mjs` (deterministisch,
//! Hand- und Zufallsfälle) im Node-Worktree. Verglichen wird das Ergebnis **und die Reihenfolge der Schlüssel** (sie
//! landet so in `config.json` und `/api/schedule`).

use dvhub_control::schedule_runtime::{
    adopt_was_active_markers, auto_disable_expired_schedule_rules, auto_disable_stop_soc_schedule_rules, merge_loaded_schedule_rules,
    parse_hhmm, sanitize_persisted_schedule_rules, schedule_match,
};
use serde_json::{Value, json};

const DATA: &str = include_str!("data/schedule-runtime.jsonl");

fn arr(v: Option<&Value>) -> Vec<Value> {
    v.and_then(Value::as_array).cloned().unwrap_or_default()
}

fn rust(fn_: &str, args: &[Value]) -> Value {
    let a = |i: usize| args.get(i);
    let min = |i: usize| a(i).and_then(Value::as_u64).unwrap_or(0) as u32;
    match fn_ {
        "parseHHMM" => parse_hhmm(a(0)).map_or(Value::Null, |m| json!(m)),
        "scheduleMatch" => json!(schedule_match(a(0).unwrap_or(&Value::Null), min(1))),
        "adoptWasActiveMarkers" => Value::Array(adopt_was_active_markers(&arr(a(0)), &arr(a(1)))),
        "mergeLoadedScheduleRules" => Value::Array(merge_loaded_schedule_rules(&arr(a(0)), &arr(a(1)))),
        "sanitizePersistedScheduleRules" => Value::Array(sanitize_persisted_schedule_rules(a(0))),
        "autoDisableExpiredScheduleRules" => {
            // Ohne Zeitpunkt (NaN): Die Vektoren kennen nur die Uhrzeit.
            let r = auto_disable_expired_schedule_rules(a(0), min(1), f64::NAN);
            json!({"changed": r.changed, "rules": r.rules})
        }
        "autoDisableStopSocScheduleRules" => {
            let o = a(0).cloned().unwrap_or(Value::Null);
            let r = auto_disable_stop_soc_schedule_rules(
                o.get("rules"),
                o.get("nowMin").and_then(Value::as_u64).unwrap_or(0) as u32,
                f64::NAN,
                o.get("batterySocPct"),
                o.get("socStale") == Some(&Value::Bool(true)),
            );
            json!({"changed": r.changed, "disabledRuleIds": r.disabled_rule_ids, "rules": r.rules})
        }
        f => panic!("unbekannter Export {f}"),
    }
}

/// Gleich inklusive Schlüssel-Reihenfolge; Zahlen nach Wert (1 == 1.0).
fn same_ordered(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_ordered(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|((ka, va), (kb, vb))| ka == kb && same_ordered(va, vb))
        }
        _ => a == b,
    }
}

fn cases() -> Vec<(String, Vec<Value>, Value)> {
    DATA.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: Value = serde_json::from_str(l).expect("Zeile");
            (v["fn"].as_str().expect("fn").to_owned(), arr(v.get("args")), v["result"].clone())
        })
        .collect()
}

#[test]
fn zeitplan_regeln_wie_node() {
    let mut fehler = Vec::new();
    let mut je = std::collections::BTreeMap::<String, usize>::new();
    for (f, args, want) in cases() {
        let got = rust(&f, &args);
        if same_ordered(&got, &want) {
            *je.entry(f).or_default() += 1;
        } else {
            fehler.push(format!("{f}({}):\n  Rust {got}\n  Node {want}", Value::Array(args)));
        }
    }
    eprintln!("schedule-runtime.js gleich je Export: {je:?}");
    assert!(fehler.is_empty(), "{} Abweichungen:\n{}", fehler.len(), fehler.join("\n"));
    assert_eq!(je.len(), 7, "jeder Export verglichen");
    assert!(je.values().all(|n| *n >= 20), "zu wenige Fälle je Export: {je:?}");
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for (f, args, want) in cases() {
        let got = rust(&f, &args);
        let falsch = match &want {
            Value::Bool(b) => json!(!b),
            Value::Null => json!(-1),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Array(a) => {
                let mut a = a.clone();
                a.push(json!({"x": 1}));
                Value::Array(a)
            }
            Value::Object(m) => {
                let mut m = m.clone();
                m.insert("changed".into(), json!(!m["changed"].as_bool().unwrap_or(false)));
                Value::Object(m)
            }
            other => panic!("{f}: unerwartete Form {other}"),
        };
        assert!(!same_ordered(&got, &falsch), "{f}: verfälschter Vektor bliebe grün");
        n += 1;
    }
    assert!(n >= 1000);
}

#[test]
fn reihenfolge_zaehlt() {
    assert!(!same_ordered(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1})));
}
