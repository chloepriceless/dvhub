//! Echter Abspieltest: Node `services/gate/owner.js` (`createOwnerRegister`, Sitzungen aus der Testsuite) gegen Rust
//! `dvhub_gate::owner::Register`.
//!
//! Abbildung: `begin(d, p, v, source, now)` → `Register::begin(…, before: None)` (Node gibt eine Kennung zurück, Rust
//! merkt sich den Wert); `finish(d, p, kennung, delivery)` → `Register::finish(…, wert, Delivery)` mit acked → Acked,
//! unknown → Unknown, rejected/notSent → NotDelivered; `get`, `candidates`, `keys` werden verglichen. Kandidaten als
//! Menge (Node hält jeden Wert einmal, Rust kann ihn doppelt führen — für den Not-Halt-Durchgang zählt die Menge).
//!
//! Zugelassene, benannte Abweichungen (Abgleich 20.11.) — nur an der Kandidatenmenge und nur in ihrer Richtung;
//! bestätigter Wert, Zeitstempel, Quelle und die besessenen Punkte müssen immer gleich sein:
//! * **G12** Node kürzt `uncertain` auf 32 Werte (`truncated`), Rust nicht (Node ⊆ Rust).
//! * **Überlappung** Node lässt Legacy-Versuche an denselben Punkt gleichzeitig zu; ein `acked` ersetzt nur vorher
//!   abgeschlossene Versuche. Rust arbeitet unter einer Sperre (nie zwei zugleich) und löscht beim `Acked` alles.
//!   Gilt nur für Punkte, an denen in der Sitzung zwei Versuche gleichzeitig offen waren (Rust ⊆ Node).
//!
//! Jede andere Abweichung lässt den Test scheitern.

use dvhub_gate::Delivery;
use dvhub_gate::owner::{Owned, Register};
use dvhub_record::write::EngValue;
use dvhub_vectors::{Event, Outcome, Vector, as_f64, load_fn};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

const MODUL: &str = "services/gate/owner.js";
const MAX_UNCERTAIN: usize = 32; // Node owner.js MAX_UNCERTAIN

fn eng(v: &Value) -> Option<EngValue> {
    match v {
        Value::Bool(b) => Some(EngValue::Bool(*b)),
        Value::String(s) => Some(EngValue::Text(s.clone())),
        _ => as_f64(v).map(EngValue::Number),
    }
}

fn key(v: &EngValue) -> String {
    match v {
        EngValue::Number(x) => format!("n:{x}"),
        EngValue::Bool(b) => format!("b:{b}"),
        EngValue::Text(s) => format!("s:{s}"),
    }
}

fn node_set(list: Option<&Value>) -> Option<BTreeSet<String>> {
    list?.as_array()?.iter().map(|x| eng(x).map(|e| key(&e))).collect()
}

fn rust_set(o: &Owned) -> BTreeSet<String> {
    o.candidates().map(key).collect()
}

fn s(v: &Value, i: usize) -> String {
    v.as_array().and_then(|a| a.get(i)).and_then(Value::as_str).unwrap_or_default().to_string()
}

#[derive(Default)]
struct Stand {
    gleich: usize,
    g12: usize,
    ueberlappung: usize,
    fehler: Vec<String>,
}

/// Kandidatenmengen vergleichen. Zugelassen nur die Richtung, die der benannte Unterschied erzeugt:
/// G12 — Node kürzt, hat also höchstens weniger (Node ⊆ Rust); Überlappung — Rust löscht beim `Acked` alles, hat also
/// höchstens weniger (Rust ⊆ Node). Alles andere ist ein Fehler.
#[allow(clippy::too_many_arguments)]
fn einordnen(
    st: &mut Stand,
    node: &BTreeSet<String>,
    rust: &BTreeSet<String>,
    k: &(String, String),
    gekuerzt: &HashSet<(String, String)>,
    ueberlappt: &HashSet<(String, String)>,
    was: &str,
    wo: impl Fn() -> String,
) {
    if node == rust {
        st.gleich += 1;
    } else if gekuerzt.contains(k) && node.is_subset(rust) {
        st.g12 += 1;
    } else if ueberlappt.contains(k) && rust.is_subset(node) {
        st.ueberlappung += 1;
    } else {
        st.fehler.push(format!("{}: {was}", wo()));
    }
}

/// Eine Sitzung abspielen. Ok(false) = Methode ohne Rust-Gegenstück (übersprungen).
fn spiele(v: &Vector, evs: &[Event], st: &mut Stand) -> bool {
    let mut reg = Register::default();
    let mut tokens: HashMap<u64, (String, String, EngValue)> = HashMap::new();
    let mut offen: HashMap<(String, String), BTreeSet<u64>> = HashMap::new();
    let mut ueberlappt: HashSet<(String, String)> = HashSet::new();
    let mut gekuerzt: HashSet<(String, String)> = HashSet::new();
    for ev in evs {
        let a = Value::Array(ev.args.clone());
        let res = match &ev.outcome {
            Outcome::Returns(r) => r,
            Outcome::Throws(_) | Outcome::Pending => return false,
        };
        let (d, p) = (s(&a, 0), s(&a, 1));
        let k = (d.clone(), p.clone());
        let wo = || format!("{} Ereignis {} {} (aus {})", v.function, ev.i, ev.method, v.src);
        match ev.method.as_str() {
            "begin" => {
                let (Some(val), Some(now), Some(tok)) = (ev.args.get(2).and_then(eng), ev.args.get(4).and_then(as_f64), res.as_u64())
                else {
                    return false;
                };
                let o = offen.entry(k.clone()).or_default();
                if !o.is_empty() {
                    ueberlappt.insert(k.clone());
                }
                o.insert(tok);
                reg.begin(&d, &p, val.clone(), &s(&a, 3), now as i64, None);
                tokens.insert(tok, (d, p, val));
            }
            "finish" => {
                let Some(tok) = ev.args.get(2).and_then(Value::as_u64) else { return false };
                let delivery = match s(&a, 3).as_str() {
                    "acked" => Delivery::Acked,
                    "unknown" => Delivery::Unknown,
                    "rejected" => Delivery::Rejected,
                    "notSent" => Delivery::NotSent,
                    _ => return false,
                };
                if let Some(o) = offen.get_mut(&k) {
                    o.remove(&tok);
                }
                if let Some((td, tp, val)) = tokens.get(&tok)
                    && *td == d
                    && *tp == p
                {
                    reg.finish(&d, &p, val, delivery);
                }
            }
            "release" => reg.release(&d, &p),
            "get" => {
                let r = reg.get(&d, &p);
                if res.get("truncated") == Some(&Value::Bool(true))
                    || res.get("uncertain").and_then(Value::as_array).is_some_and(|u| u.len() >= MAX_UNCERTAIN)
                {
                    gekuerzt.insert(k.clone());
                }
                match (res, r) {
                    (Value::Null, None) => st.gleich += 1,
                    (Value::Object(n), Some(o)) => {
                        let mut alle = node_set(n.get("uncertain")).unwrap_or_default();
                        alle.extend(node_set(n.get("inflight")).unwrap_or_default());
                        let conf = n.get("confirmed").filter(|c| !c.is_null()).and_then(eng);
                        if let Some(c) = &conf {
                            alle.insert(key(c));
                        }
                        // Immer gleich (keine Zulassung): bestätigter Wert, Zeitstempel, Quelle.
                        let fest = conf.map(|c| key(&c)) == o.confirmed.as_ref().map(key)
                            && n.get("sinceMs").and_then(as_f64) == Some(o.since_ms as f64)
                            && n.get("lastMs").and_then(as_f64) == Some(o.last_ms as f64)
                            && n.get("source").and_then(Value::as_str) == Some(o.source.as_str());
                        let was = format!("Node {res} / Rust {o:?}");
                        if fest {
                            einordnen(st, &alle, &rust_set(o), &k, &gekuerzt, &ueberlappt, &was, wo);
                        } else {
                            st.fehler.push(format!("{}: {was}", wo()));
                        }
                    }
                    _ => st.fehler.push(format!("{}: Node {res} / Rust {r:?}", wo())),
                }
            }
            "candidates" => {
                let rust = reg.get(&d, &p).map(rust_set).unwrap_or_default();
                match node_set(Some(res)) {
                    Some(node) => einordnen(st, &node, &rust, &k, &gekuerzt, &ueberlappt, &format!("Node {res} / Rust {rust:?}"), wo),
                    None => st.fehler.push(format!("{}: Node {res} unlesbar", wo())),
                }
            }
            "keys" => {
                // Welche Punkte DVhub besitzt, hängt von keiner der zugelassenen Abweichungen ab: immer genau gleich.
                let node: Option<BTreeSet<(String, String)>> = res.as_array().map(|l| l.iter().map(|x| (s(x, 0), s(x, 1))).collect());
                let rust: BTreeSet<(String, String)> = reg.keys().into_iter().collect();
                if node.as_ref() == Some(&rust) {
                    st.gleich += 1;
                } else {
                    st.fehler.push(format!("{}: Node {res} / Rust {rust:?}", wo()));
                }
            }
            _ => return false,
        }
    }
    true
}

#[test]
fn besitzregister_wie_node() {
    let vs = load_fn(MODUL, "createOwnerRegister").expect("Vektoren");
    let mut st = Stand::default();
    let (mut sitzungen, mut uebersprungen) = (0, 0);
    for v in vs.iter().filter(|v| v.replayable()) {
        let Some(evs) = &v.events else { continue };
        if spiele(v, evs, &mut st) {
            sitzungen += 1;
        } else {
            uebersprungen += 1;
        }
    }
    eprintln!(
        "createOwnerRegister: {sitzungen} Sitzungen, {} Vergleiche gleich, {} G12, {} Überlappung, {uebersprungen} übersprungen",
        st.gleich, st.g12, st.ueberlappung
    );
    assert!(
        st.fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        st.fehler.len(),
        st.fehler.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
    );
    assert!(sitzungen >= 20 && st.gleich >= 50, "zu wenig verglichen ({sitzungen} Sitzungen, {} Vergleiche)", st.gleich);
}
