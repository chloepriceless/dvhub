//! Vergleichslauf Netzstrom-Zähler: Rust gegen die Spur des echten Node-Trackers aus der Node-Testsuite.
//!
//! `tests/data/grid-share-tracker.jsonl` stammt aus `tools/grid-share-trace.mjs` (Node 84694cce, alle
//! Testdateien, die `createGridShareTracker` benutzen). Je Sitzung: Anfangsdateien, dann jeder Methodenaufruf mit
//! Argumenten, Ergebnis, Uhr, Konfig, Log, `onLockChange`, geschriebenem Zustand und angehängten Protokollzeilen. Rust
//! spielt jede Sitzung ab und vergleicht **alles exakt** (über `JSON.stringify` = `dvhub_config::js::stringify`):
//! Rückgabe, Zustandsdatei (Byte für Byte), Protokollzeilen, Log-Meldungen mit Stufe, `onLockChange` mit Zusammenfassung.
//! Die Gegenprobe verfälscht je Sitzung eine Aufzeichnung und erwartet einen Fehler.

use dvhub_config::js::{stringify, to_number};
use dvhub_control::grid_share_tracker::{
    Effect, ResetOutcome, TickInput, Tracker, TrackerOptions, display_limit, protocol_csv, read_protocol,
};
use serde_json::{Value, json};

const DATA: &str = include_str!("data/grid-share-tracker.jsonl");

fn sessions() -> (Vec<Value>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0;
    for line in DATA.lines().filter(|l| !l.is_empty()) {
        let v: Value = serde_json::from_str(line).expect("JSON");
        if v.get("skipped").is_some() {
            skipped += 1;
        } else {
            out.push(v);
        }
    }
    (out, skipped)
}

/// JS-Zahl eines Felds wie die Destrukturierung im Tracker: fehlend/`null`/`''` → `None`.
fn opt_num(o: &Value, k: &str) -> Option<f64> {
    match o.get(k) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))),
    }
}

fn s(v: &Value) -> String {
    stringify(Some(v))
}

/// Eine Sitzung abspielen; `Err` mit Stelle beim ersten Unterschied.
fn replay(sess: &Value) -> Result<usize, String> {
    let src = sess["src"].as_str().unwrap_or("?");
    let read_only = sess["readOnly"] == true;
    let has_dir = sess["dataDir"] == true;
    let threshold = sess["thresholdWh"].as_f64();
    let calls = sess["calls"].as_array().ok_or("ohne calls")?;
    let create = &calls[0];
    if create["m"] != "create" {
        return Err(format!("{src}: erster Aufruf ist nicht create"));
    }
    // Node liest die Uhr je Feld: fresh() `since` und `countVersionSince`, beim Laden einer Datei ohne
    // `countVersionSince` noch einmal – erste Ablesung = `since`, letzte = `countVersionSince`.
    let clocks = create["clocks"].as_array().ok_or("create ohne Uhr")?;
    let t0 = clocks.first().and_then(Value::as_f64).ok_or("create ohne Uhr")?;
    let t_cvs = clocks.last().and_then(Value::as_f64).unwrap_or(t0);
    let mut opts = TrackerOptions { read_only, ..Default::default() };
    if let Some(th) = threshold {
        opts.threshold_wh = th;
    }
    let init_state = sess["init"]["state"].as_str().map(str::to_owned);
    // A26: monotone Uhr je Aufruf aus der Aufzeichnung (`monos`, in Lesereihenfolge)
    let monos0: Vec<f64> = create["monos"].as_array().map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_f64).collect());
    let (mut t, fx) = Tracker::new_clocks(init_state.as_deref(), t0, t_cvs, monos0.first().copied().unwrap_or(t0), opts);
    compare_effects(&format!("{src} create"), create, &fx, has_dir)?;

    let mut cfg = json!({});
    let mut file = init_state;
    let mut protocol = sess["init"]["protocol"].as_str().unwrap_or("").to_owned();
    for (i, c) in calls.iter().enumerate().skip(1) {
        let at = format!("{src} Aufruf {i} {}", c["m"]);
        if let Some(x) = c.get("cfg") {
            cfg = x.clone();
        }
        if let Some(x) = c.get("fileBefore") {
            file = x.as_str().map(str::to_owned);
        }
        if let Some(x) = c.get("protocolBefore") {
            protocol = x.as_str().unwrap_or("").to_owned();
        }
        let clock = c["clocks"].as_array().and_then(|a| a.first()).and_then(Value::as_f64);
        let arg = c["args"].get(0).cloned().unwrap_or(Value::Null);
        let arg_now = |k: &str| opt_num(&arg, k).or(clock);
        let monos: Vec<f64> = c["monos"].as_array().map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_f64).collect());
        let mut mono_it = monos.iter().copied();
        // lesender Prozess: Node `ensureLoaded()` liest die monotone Uhr, nach 5 s neu (zweite Ablesung = Lesezeit)
        let mut fx = Vec::new();
        let clocks_now: Vec<f64> = c["clocks"].as_array().map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_f64).collect());
        let reload = |t: &mut Tracker, now: f64, fx: &mut Vec<Effect>, it: &mut dyn Iterator<Item = f64>| {
            if t.read_only()
                && let Some(m) = it.next()
                && t.needs_reload(m)
            {
                let set = it.next().unwrap_or(m);
                let since = clocks_now.first().copied().unwrap_or(now);
                let cvs = clocks_now.last().copied().unwrap_or(now);
                fx.extend(t.reload_clocks(file.as_deref(), since, cvs, set));
            }
        };
        // monotone Zeit, mit der ein Schreiben in diesem Aufruf quittiert wird
        let mut persist_mono = f64::NAN;
        let got: Value = match c["m"].as_str().unwrap_or("") {
            "tick" => {
                let now = arg_now("nowMs").ok_or(format!("{at}: ohne Zeit"))?;
                // Node: monoMs, sonst ein übergebenes nowMs, sonst die monotone Uhr (vor ensureLoaded gelesen)
                let mono = opt_num(&arg, "monoMs").filter(|m| m.is_finite()).or(opt_num(&arg, "nowMs")).or_else(|| mono_it.next());
                reload(&mut t, now, &mut fx, &mut mono_it);
                persist_mono = mono.unwrap_or(now);
                let input = TickInput {
                    now_ms: now,
                    mono_ms: mono,
                    victron: arg.get("victron"),
                    soc_pct: opt_num(&arg, "socPct"),
                    capacity_wh: opt_num(&arg, "capacityWh"),
                    floor_pct: opt_num(&arg, "floorPct"),
                    capacity_missing: arg["capacityMissing"] == true,
                    second_battery_stale: dvhub_config::js::truthy(arg.get("secondBatteryStale")),
                    second_inverter_missing: dvhub_config::js::truthy(arg.get("secondInverterMissing")),
                };
                let (live, more) = t.tick(&input, &cfg);
                fx.extend(more);
                live.to_json()
            }
            "summary" => {
                let now = arg.as_f64().or(clock).unwrap_or(f64::NAN);
                reload(&mut t, now, &mut fx, &mut mono_it);
                t.summary(&cfg)
            }
            "isLocked" => {
                reload(&mut t, clock.unwrap_or(f64::NAN), &mut fx, &mut mono_it);
                json!(t.is_locked(&cfg))
            }
            "homeFromGridInRange" => {
                reload(&mut t, clock.unwrap_or(f64::NAN), &mut fx, &mut mono_it);
                let (from, to) = (c["args"][0].as_str().unwrap_or(""), c["args"][1].as_str().unwrap_or(""));
                t.home_from_grid_in_range(&read_protocol(&protocol, None), from, to).unwrap_or(Value::Null)
            }
            "reset" => {
                let now = arg_now("nowMs").ok_or(format!("{at}: ohne Zeit"))?;
                reload(&mut t, now, &mut fx, &mut mono_it);
                // persist(nowMs) liest die monotone Uhr als Vorgabe-Argument
                persist_mono = monos.last().copied().unwrap_or(now);
                let actor = match arg.get("actor") {
                    None | Some(Value::Null) => Value::Null,
                    Some(a) if a.get("$undefined").is_some() => Value::Null,
                    Some(a) => a.clone(),
                };
                let (r, more) = t.reset(arg.get("reason"), actor, now, &cfg);
                fx.extend(more);
                match r {
                    ResetOutcome::Ok { previous_kwh } => json!({ "ok": true, "previousKwh": dvhub_config::js::num(previous_kwh) }),
                    ResetOutcome::ReadOnly => json!({ "ok": false, "error": "read_only_process" }),
                }
            }
            "persist" => {
                persist_mono = mono_it.next().unwrap_or(f64::NAN);
                fx.extend(t.persist_request().map(Effect::Persist));
                json!(true)
            }
            "reload" => {
                let now = arg.as_f64().or(clock).unwrap_or(f64::NAN);
                let m = mono_it.next().unwrap_or(now);
                let cvs = c["clocks"].as_array().and_then(|a| a.last()).and_then(Value::as_f64).unwrap_or(now);
                fx.extend(t.reload_clocks(file.as_deref(), now, cvs, m));
                json!({ "$undefined": true })
            }
            "protocol" => {
                let limit = arg.as_f64().or_else(|| (arg.get("$num") == Some(&json!("Infinity"))).then_some(f64::INFINITY));
                let n = if limit == Some(f64::INFINITY) { display_limit(Some(5000.0)) } else { display_limit(limit) };
                Value::Array(read_protocol(&protocol, Some(n)))
            }
            "protocolCsv" => {
                json!(protocol_csv(&read_protocol(&protocol, None)))
            }
            m => return Err(format!("{at}: unbekannte Methode {m}")),
        };
        if c.get("throws").is_some() {
            return Err(format!("{at}: Node warf {}", c["throws"]));
        }
        let want = c.get("result").cloned().unwrap_or(json!({ "$undefined": true }));
        if s(&got) != s(&want) {
            return Err(format!("{at}: Ergebnis\n  Rust {}\n  Node {}", s(&got), s(&want)));
        }
        compare_effects(&at, c, &fx, has_dir)?;
        for e in &fx {
            match e {
                Effect::Persist(v) if has_dir => {
                    file = Some(s(v) + "\n");
                    t.persisted(persist_mono);
                }
                Effect::Protocol(v) if has_dir => {
                    protocol.push_str(&s(v));
                    protocol.push('\n');
                }
                _ => {}
            }
        }
    }
    Ok(calls.len())
}

/// Log, onLockChange, geschriebener Zustand und Protokollzeilen eines Aufrufs gegen die Aufzeichnung – jede Art für
/// sich und die Reihenfolge über alle Arten (`order`: wichtig für einen Absturz zwischen zwei Wirkungen).
fn compare_effects(at: &str, c: &Value, fx: &[Effect], has_dir: bool) -> Result<(), String> {
    let order: Vec<&str> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::Log { .. } => Some("log"),
            Effect::LockChange { .. } => Some("lock"),
            Effect::Persist(_) => has_dir.then_some("persist"),
            Effect::Protocol(_) => has_dir.then_some("protocol"),
        })
        .collect();
    let want_order: Vec<&str> =
        c.get("order").and_then(Value::as_array).map_or_else(Vec::new, |a| a.iter().filter_map(Value::as_str).collect());
    if order != want_order {
        return Err(format!("{at}: Reihenfolge der Wirkungen\n  Rust {order:?}\n  Node {want_order:?}"));
    }
    let mut logs = Vec::new();
    let mut locks = Vec::new();
    let mut persisted = None;
    let mut appended = String::new();
    for e in fx {
        match e {
            Effect::Log { event, data, level } => logs.push(json!({ "event": event, "data": data, "level": level })),
            Effect::LockChange { locked, summary, .. } => locks.push(json!({ "locked": locked, "summary": summary })),
            Effect::Persist(v) => persisted = Some(s(v) + "\n"),
            Effect::Protocol(v) => {
                appended.push_str(&s(v));
                appended.push('\n');
            }
        }
    }
    let want = |k: &str| c.get(k).cloned().unwrap_or(json!([]));
    if s(&Value::Array(logs.clone())) != s(&want("logs")) {
        return Err(format!("{at}: Log\n  Rust {}\n  Node {}", s(&Value::Array(logs)), s(&want("logs"))));
    }
    if s(&Value::Array(locks.clone())) != s(&want("lock")) {
        return Err(format!("{at}: onLockChange\n  Rust {}\n  Node {}", s(&Value::Array(locks)), s(&want("lock"))));
    }
    if has_dir {
        let node_file = c.get("persisted").and_then(Value::as_str);
        if persisted.as_deref() != node_file {
            return Err(format!("{at}: Zustandsdatei\n  Rust {persisted:?}\n  Node {node_file:?}"));
        }
        let node_app = c.get("appended").and_then(Value::as_str).unwrap_or("");
        if appended != node_app {
            return Err(format!("{at}: Protokoll\n  Rust {appended:?}\n  Node {node_app:?}"));
        }
    }
    Ok(())
}

#[test]
fn tracker_wie_node_spur() {
    let (all, skipped) = sessions();
    let mut fehler = Vec::new();
    let mut calls = 0;
    for sess in &all {
        match replay(sess) {
            Ok(n) => calls += n,
            Err(e) => fehler.push(e),
        }
    }
    eprintln!("Netzstrom-Zähler: {} Sitzungen, {calls} Aufrufe gleich; {skipped} lange Sitzungen nur von Hand", all.len());
    assert!(fehler.is_empty(), "Rust weicht von Node ab ({}):\n{}", fehler.len(), fehler.join("\n"));
    assert!(all.len() >= 60 && calls >= 5_000, "Spur zu klein: {} Sitzungen, {calls} Aufrufe", all.len());
}

/// Gegenprobe: je Sitzung wird eine Aufzeichnung verfälscht (Ergebnis, Zustandsdatei, Log oder Protokoll) – das
/// Abspielen muss scheitern. So kann der Vergleich nicht still leer laufen.
#[test]
fn gegenprobe_verfaelschte_spur_wird_rot() {
    let (all, _) = sessions();
    let mut n = 0;
    for (k, sess) in all.iter().enumerate() {
        let calls = sess["calls"].as_array().expect("Testdaten");
        if calls.len() == 1 {
            continue; // nur erzeugt (Fixture des Runtime-Workers), nichts aufgezeichnet außer der Uhr
        }
        // Ziel: der letzte Aufruf mit dem gewählten Feld, reihum über die Arten
        let kinds = ["result", "persisted", "logs", "appended", "lock", "order"];
        let mut done = false;
        for off in 0..kinds.len() {
            let kind = kinds[(k + off) % kinds.len()];
            let Some(i) = calls.iter().rposition(|c| c.get(kind).is_some() && c["m"] != "create") else { continue };
            let mut bad = sess.clone();
            let c = &mut bad["calls"][i];
            match kind {
                "result" => {
                    let r = c["result"].clone();
                    c["result"] = match r {
                        Value::Bool(b) => json!(!b),
                        Value::Object(mut m) if m.contains_key("gridWh") => {
                            let g = m["gridWh"].as_f64().unwrap_or(0.0);
                            m.insert("gridWh".into(), json!(g + 0.001));
                            Value::Object(m)
                        }
                        other => json!([other]),
                    };
                }
                "persisted" => {
                    let f = c["persisted"].as_str().unwrap_or("").replace("\"locked\":", "\"locked\" :");
                    c["persisted"] = json!(f + " ");
                }
                "logs" => c["logs"][0]["level"] = json!("warn-falsch"),
                "appended" => c["appended"] = json!(c["appended"].as_str().unwrap_or("").replacen('1', "2", 1) + "x"),
                "order" => {
                    let mut o = c["order"].as_array().cloned().unwrap_or_default();
                    if o.len() > 1 {
                        o.swap(0, 1);
                    } else {
                        o.push(json!("log"));
                    }
                    c["order"] = Value::Array(o);
                }
                _ => c["lock"][0]["locked"] = json!(!c["lock"][0]["locked"].as_bool().unwrap_or(false)),
            }
            assert!(replay(&bad).is_err(), "{}: verfälschtes {kind} in Aufruf {i} bliebe grün", sess["src"]);
            done = true;
            break;
        }
        assert!(done, "{}: nichts zu verfälschen", sess["src"]);
        n += 1;
    }
    assert!(n >= 60);
}
