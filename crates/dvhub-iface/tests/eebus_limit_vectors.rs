//! Golden-Vektoren für `dvhub_iface::eebus_limit_state` gegen Node `services/eebus/limit-state.js` @84694cce.
//! Generator: `tools/eebus-limit-vectors.mjs` (Zufallsfolgen mit getrennter Wand- und monotoner Uhr, Uhrsprüngen und
//! Neustarts). Nach jedem Schritt: Rückgabe, `snapshot()`, `toJSON()`.

use dvhub_iface::eebus_limit_state::{LimitStateMachine, Now};
use serde_json::{Value, json};

const DATA: &str = include_str!("data/eebus_limit.jsonl");

fn f(v: &Value) -> f64 {
    v.as_f64().unwrap_or(f64::NAN)
}

fn lauf(case: &Value) -> Vec<String> {
    let init = &case["init"];
    let kind = init["kind"].as_str().expect("kind");
    let (fw, fd) = (dvhub_config::js::to_number(init.get("failsafeW")), dvhub_config::js::to_number(init.get("failsafeDurationS")));
    let mut t = Now { wall: f(&case["start"]["wall"]), mono: f(&case["start"]["mono"]) };
    let mut m = LimitStateMachine::new(kind, fw, fd, t);
    let mut fehler = Vec::new();
    for (i, s) in case["steps"].as_array().expect("steps").iter().enumerate() {
        let ret: Value = match s["op"].as_str().expect("op") {
            "setEnabled" => json!(m.set_enabled(s["on"] == json!(true), t)),
            "onLimit" => json!(m.on_limit(s.get("w"), s.get("durationS"), s.get("active"), t)),
            "onFailsafeLimit" => {
                m.on_failsafe_limit(s.get("w"));
                json!("__undefined__")
            }
            "onFailsafeDuration" => {
                m.on_failsafe_duration(s.get("s"));
                json!("__undefined__")
            }
            "setDefaultFailsafeW" => json!(m.set_default_failsafe_w(s.get("w"))),
            "onHeartbeat" => json!(m.on_heartbeat(s["ok"] == json!(true), t)),
            "evaluate" => json!(m.evaluate(t)),
            "advance" => {
                t.wall += f(&s["ms"]);
                t.mono += f(&s["ms"]);
                json!("__undefined__")
            }
            "jumpWall" => {
                t.wall += f(&s["ms"]);
                json!("__undefined__")
            }
            "restart" => {
                m = LimitStateMachine::new(kind, fw, fd, t);
                let saved = &s["saved"];
                match s["order"].as_str() {
                    Some("restore_then_enable") => {
                        m.restore(saved, t);
                        m.set_enabled(true, t);
                    }
                    Some("enable_then_restore") => {
                        m.set_enabled(true, t);
                        m.restore(saved, t);
                    }
                    _ => m.restore(saved, t),
                }
                json!("__undefined__")
            }
            o => panic!("unbekannt {o}"),
        };
        assert_eq!((t.wall, t.mono), (f(&s["wall"]), f(&s["mono"])), "Uhr Schritt {i}");
        let got = json!({"ret": ret, "snap": m.snapshot(t), "json": m.to_json()});
        let want = json!({"ret": s["ret"], "snap": s["snap"], "json": s["json"]});
        if got != want {
            fehler.push(format!("Schritt {i} {}: Rust {got} Node {want}", s["op"]));
            break;
        }
    }
    fehler
}

#[test]
fn grenzen_zustand_wie_node() {
    let mut n = 0;
    let mut schritte = 0;
    let mut fehler = Vec::new();
    for (i, l) in DATA.lines().enumerate() {
        let case: Value = serde_json::from_str(l).expect("Zeile");
        schritte += case["steps"].as_array().map_or(0, Vec::len);
        n += 1;
        for e in lauf(&case) {
            fehler.push(format!("Fall {i}: {e}"));
        }
    }
    assert!(n >= 200 && schritte >= 3000, "Vektoren fehlen ({n} Fälle, {schritte} Schritte)");
    assert!(fehler.is_empty(), "{} Abweichungen, erste:\n{}", fehler.len(), fehler.iter().take(3).cloned().collect::<Vec<_>>().join("\n"));
}

/// Gegenprobe: ein verfälschter Vektor muss auffallen.
#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let l = DATA.lines().find(|l| l.contains("\"failsafe\"")).expect("Fall mit Failsafe");
    let mut case: Value = serde_json::from_str(l).expect("Zeile");
    let steps = case["steps"].as_array_mut().expect("steps");
    let s = steps.iter_mut().find(|s| s["snap"]["state"] == "failsafe").expect("Schritt");
    s["snap"]["limitW"] = json!(-1);
    assert!(!lauf(&case).is_empty());
}
