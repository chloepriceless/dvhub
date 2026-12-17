//! Abspieltest: Node `services/paragraph14a/rules.js` (alle Exporte) und die reinen Exporte von
//! `services/paragraph14a/index.js` (@84694cce) gegen `dvhub_control::paragraph14a`.
//!
//! Der Dienst `createParagraph14aService` ist im Hook ausgenommen (liest MQTT/Dateien, Takt) und ein eigener Baustein.
//! Alle Vektoren beider Dateien sind rein; nicht abspielbare werden gezählt und müssen begründet sein (derzeit keine).
//! Die Schlüsselreihenfolge des `allocateBudget`-Ergebnisses steckt nicht in den Vektoren (Schlüssel sortiert) – sie
//! prüfen die Hand-Tests im Modul.

mod common;

use common::{arg, num, who};
use dvhub_config::js::to_number;
use dvhub_control::paragraph14a::{
    AllocateOptions, BudgetInput, Consumer, DemandInput, Device, Ignored, P14aConfig, Pmin14a, Steuve, allocate_budget, budget_w,
    compute_pmin14a, demand_w, group_steuve, own_share, parse_relay_payload, relay_payload_text, resolve_config, set_share,
    simultaneity_factor,
};
use dvhub_vectors::{Outcome, Pin, Vector, diff, load, same};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const RULES: &str = "services/paragraph14a/rules.js";
const INDEX: &str = "services/paragraph14a/index.js";
const RULES_EXPORTE: [&str; 8] =
    ["simultaneityFactor", "groupSteuve", "computePmin14a", "budgetW", "demandW", "allocateBudget", "setShare", "ownShare"];
const INDEX_EXPORTE: [&str; 2] = ["resolveParagraph14aConfig", "parseRelayPayload"];
/// Exporte ohne Rust-Gegenstück in diesem Baustein (im Hook ausgenommen, gehören zum Dienst).
const INDEX_OFFEN: [&str; 1] = ["createParagraph14aService"];

/// Node-Wert einer id: `undefined` bleibt als Markierung stehen (in Listen und Objekten).
fn id_json(id: &Option<Value>) -> Value {
    id.clone().unwrap_or_else(|| json!({"$undefined": true}))
}

fn steuve_json(s: &Steuve) -> Value {
    json!({
        "key": s.key, "kind": s.kind.as_str(), "powerW": num(s.power_w), "control": s.control.as_str(),
        "members": s.members.iter().map(id_json).collect::<Vec<_>>(),
    })
}

fn ignored_json(i: &Ignored) -> Value {
    json!({"id": id_json(&i.id), "reason": i.reason.as_str()})
}

fn pmin_json(r: &Pmin14a) -> Value {
    json!({
        "pminW": num(r.pmin_w), "n": r.n, "gzf": num(r.gzf), "formula": r.formula.as_str(),
        "steuve": r.steuve.iter().map(steuve_json).collect::<Vec<_>>(),
        "ignored": r.ignored.iter().map(ignored_json).collect::<Vec<_>>(),
        "direct": r.direct.iter().map(|d| json!({"key": d.key, "kind": d.kind.as_str(), "powerW": num(d.power_w), "pminW": num(d.pmin_w)}))
            .collect::<Vec<_>>(),
    })
}

fn config_json(c: &P14aConfig) -> Value {
    json!({
        "autoDevices": c.auto_devices,
        "devices": c.devices.iter().map(|d| json!({
            "id": d.id, "name": d.name, "kind": d.kind.as_str(), "powerW": num(d.power_w), "control": d.control.as_str(),
        })).collect::<Vec<_>>(),
        "allocation": c.allocation.as_str(),
        "demandFirst": c.demand_first,
        "priority": c.priority.map(|k| k.as_str()),
        "priorityPreset": c.priority_preset.as_str(),
        "usePvSurplus": c.use_pv_surplus,
        "batteryAssist": c.battery_assist,
        "relay": {"enabled": c.relay.enabled, "topic": c.relay.topic, "activeWhen": c.relay.active_when.as_str()},
    })
}

/// Rückruf-Markierungen (`{"$cb": …}`) durch ein leeres Objekt ersetzen (Funktion als Wert: nie Text, nie Zahl).
fn cb_as_object(v: &Value) -> Value {
    match v {
        Value::Object(m) if m.contains_key("$cb") => json!({}),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), cb_as_object(x))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(cb_as_object).collect()),
        other => other.clone(),
    }
}

fn rust(v: &Vector) -> Result<Value, String> {
    Ok(match (v.modul.as_str(), v.function.as_str()) {
        (RULES, "simultaneityFactor") => num(simultaneity_factor(to_number(arg(v, 0)?.as_ref()))),
        (RULES, "groupSteuve") => {
            let g = group_steuve(&Device::list_from_json(arg(v, 0)?.as_ref())?);
            json!({
                "steuve": g.steuve.iter().map(steuve_json).collect::<Vec<_>>(),
                "ignored": g.ignored.iter().map(ignored_json).collect::<Vec<_>>(),
            })
        }
        (RULES, "computePmin14a") => pmin_json(&compute_pmin14a(&Device::list_from_json(arg(v, 0)?.as_ref())?)),
        (RULES, "budgetW") => num(budget_w(&BudgetInput::from_json(arg(v, 0)?.as_ref())?)),
        (RULES, "demandW") => num(demand_w(&DemandInput::from_json(arg(v, 0)?.as_ref())?)),
        (RULES, "allocateBudget") => {
            let budget = to_number(arg(v, 0)?.as_ref());
            let consumers = Consumer::list_from_json(arg(v, 1)?.as_ref())?;
            let opts = AllocateOptions::from_json(arg(v, 2)?.as_ref())?;
            let out = allocate_budget(budget, &consumers, &opts);
            Value::Object(out.into_iter().map(|(k, w)| (k, num(w))).collect::<Map<_, _>>())
        }
        (RULES, "setShare") => {
            // Rückgabe = Wert; die Tabelle danach (`argsAfter`) muss ebenfalls stimmen (Reihenfolge der Schlüssel inkl.)
            let mut table = match arg(v, 0)? {
                Some(Value::Object(m)) => m,
                other => return Err(format!("Tabelle {other:?} nicht vorgesehen")),
            };
            let id = common::js_string(arg(v, 1)?.as_ref());
            let r = set_share(&mut table, &id, arg(v, 2)?.unwrap_or(Value::Null));
            // Die Vektoren halten Objekte mit sortierten Schlüsseln – Vergleich ohne Reihenfolge (die prüft der Hand-Test).
            if let Some(after) = v.args_after.as_ref().and_then(|a| a.first())
                && !same(&Value::Object(table.clone()), after)
            {
                return Ok(json!({"tabelle_danach_anders": Value::Object(table)}));
            }
            r
        }
        (RULES, "ownShare") => {
            let table = arg(v, 0)?;
            let id = common::js_string(arg(v, 1)?.as_ref());
            own_share(table.as_ref().and_then(Value::as_object), &id).cloned().unwrap_or(json!({"$undefined": true}))
        }
        (INDEX, "resolveParagraph14aConfig") => {
            // Ein Objekt mit eigener Methode (`{toString(){…}}`, Rückruf `$cb`) ist für den Leser nur „kein Text“.
            config_json(&resolve_config(common::plain(&cb_as_object(&v.args[0]))?.as_ref()))
        }
        (INDEX, "parseRelayPayload") => {
            parse_relay_payload(&relay_payload_text(arg(v, 0)?.as_ref())).map_or(Value::Null, |l| json!(l.as_str()))
        }
        (m, f) => return Err(format!("unbekannter Export {m}#{f} – Rust-Gegenstück fehlt")),
    })
}

fn all() -> Vec<Vector> {
    let mut v = load(RULES).expect("Vektoren rules.js");
    v.extend(load(INDEX).expect("Vektoren index.js"));
    v
}

fn vectors() -> Vec<Vector> {
    all().into_iter().filter(Vector::replayable).collect()
}

/// Bewusst nicht abgespielte Vektoren je `modul#fn` mit Grund. Derzeit keine: alle 1238 sind rein, ohne Uhr und ohne
/// Rückruf, und Node warf in keinem.
const NICHT_ABGESPIELT: [(&str, usize, &str); 0] = [];

#[test]
fn paragraph14a_wie_node() {
    let pin = Pin::read().expect("PIN.txt");
    let mut fehler = Vec::new();
    let mut je_fn = BTreeMap::<String, usize>::new();
    let mut nicht = BTreeMap::<String, usize>::new();
    for v in all() {
        let name = format!("{}#{}", v.modul, v.function);
        if !v.pure_function() {
            *nicht.entry(name).or_default() += 1;
            continue;
        }
        let Outcome::Returns(want) = &v.outcome else {
            *nicht.entry(name).or_default() += 1;
            continue;
        };
        match rust(&v) {
            Ok(got) if same(&got, want) => *je_fn.entry(name).or_default() += 1,
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("§14a: gleich je Export {je_fn:?}");
    eprintln!("§14a: nicht abgespielt {nicht:?}");
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    let erwartet: BTreeMap<String, usize> = NICHT_ABGESPIELT.iter().map(|(f, n, _)| ((*f).to_string(), *n)).collect();
    assert_eq!(nicht, erwartet, "nicht abgespielte Vektoren müssen in NICHT_ABGESPIELT stehen und begründet sein");
    // Jeder Export verglichen, und zwar jeder reine Vektor aus der PIN.
    for (modul, exporte) in [(RULES, &RULES_EXPORTE[..]), (INDEX, &INDEX_EXPORTE[..])] {
        let pm = pin.modul(modul).expect("Modul in der PIN");
        for f in exporte {
            let rein = pm.fns.iter().find(|x| x.name == *f).map_or(0, |x| x.rein);
            let gleich = je_fn.get(&format!("{modul}#{f}")).copied().unwrap_or(0);
            assert!(gleich > 0, "{modul}#{f}: kein Vektor verglichen");
            assert_eq!(gleich, rein, "{modul}#{f}: {gleich} gleich, PIN sagt rein={rein}");
        }
    }
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let got = rust(&v).unwrap_or_else(|e| panic!("{}: unverfälscht muss laufen: {e}", who(&v)));
        let want = v.returns().expect("Ergebnis");
        assert!(same(&got, want), "{}: unverfälscht grün", who(&v));
        let falsch = match want {
            Value::Null => json!("high"),
            Value::String(s) => json!(if s == "high" { "low" } else { "high" }),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Object(m) if m.contains_key("pminW") => {
                let mut m = m.clone();
                m.insert("pminW".into(), json!(m["pminW"].as_f64().unwrap_or(0.0) + 1.0));
                Value::Object(m)
            }
            Value::Object(m) if m.contains_key("demandFirst") => {
                let mut m = m.clone();
                m.insert("demandFirst".into(), json!(!m["demandFirst"].as_bool().unwrap_or(false)));
                Value::Object(m)
            }
            Value::Object(m) if m.contains_key("steuve") => {
                let mut m = m.clone();
                if let Some(Value::Array(a)) = m.get_mut("ignored") {
                    a.pop();
                }
                Value::Object(m)
            }
            Value::Object(m) if m.is_empty() => json!({"x": 0}),
            Value::Object(m) => {
                let mut m = m.clone();
                if let Some((_, w)) = m.iter_mut().next() {
                    *w = json!(w.as_f64().unwrap_or(0.0) + 1.0);
                }
                Value::Object(m)
            }
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert_eq!(n, 1238, "alle Vektoren beider Dateien verfälscht");
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = Pin::read().expect("PIN.txt");
    for f in &pin.modul(RULES).expect("Modul rules.js").fns {
        assert!(RULES_EXPORTE.contains(&f.name.as_str()), "neuer Export {RULES}#{} – Rust nachziehen", f.name);
    }
    for f in &pin.modul(INDEX).expect("Modul index.js").fns {
        assert!(INDEX_EXPORTE.contains(&f.name.as_str()), "neuer Export {INDEX}#{} – Rust nachziehen", f.name);
        assert!(!INDEX_OFFEN.contains(&f.name.as_str()), "{} ist der Dienst und gehört nicht in diesen Baustein", f.name);
    }
}
