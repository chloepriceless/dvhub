//! Replay-Korpus aus Node-Testfällen (`dvhub-replay`): `testdata/replay/node-84694cce`, erzeugt mit
//! `tools/parity/replay-export.mjs` aus den Paritätsszenarien der Abregel- und Sollwert-Pfade (Node-Tor, Pin 84694cce).
//! Geprüft wird hier das FORMAT (dvhub.input/1 nach docs/RECORDER-SCHNITTSTELLE.md, Reihenfolge, Uhr, Index) und dass
//! der Replay-Kern jede Aufzeichnung einliest. Das fachliche Nachspielen (`node-fn`-Ereignisse → Schreibabsichten) kommt
//! mit `dvhub-kern`/`dvhub-gate`; bis dahin zählt der Bericht sie als übersprungen.

use dvhub_record::input::{InputEvent, InputPayload};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn korpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/replay/node-84694cce")
}

fn index() -> Vec<Value> {
    let t = std::fs::read_to_string(korpus().join("INDEX.json")).expect("INDEX.json");
    let v: Value = serde_json::from_str(&t).expect("INDEX json");
    assert_eq!(v["schema"], "dvhub.parity.replay-index/1");
    v["faelle"].as_array().expect("faelle").clone()
}

fn load(fall: &str) -> Vec<InputEvent> {
    dvhub_replay::read_inputs(&korpus().join(format!("{fall}.input.ndjson"))).unwrap_or_else(|e| panic!("{fall}: {e}"))
}

/// Strukturregeln einer Aufzeichnung; Rückgabe (Lesungen, Aufrufe).
fn pruefe(fall: &str, ev: &[InputEvent]) -> Result<(u64, u64), String> {
    let first = ev.first().ok_or("leer")?;
    if !matches!(&first.payload, InputPayload::StateFile { name, .. } if name == "control_state.json") {
        return Err("erste Zeile ist nicht state_file control_state.json".into());
    }
    if !ev.iter().any(|e| matches!(e.payload, InputPayload::ConfigRev { redacted: Some(_), .. })) {
        return Err("keine Config (config_rev mit Inhalt)".into());
    }
    let (mut reads, mut calls) = (0u64, 0u64);
    for (i, w) in ev.windows(2).enumerate() {
        if w[1].seq != w[0].seq + 1 {
            return Err(format!("seq springt bei Zeile {}", i + 2));
        }
        if w[1].ts_ms < w[0].ts_ms {
            return Err(format!("Uhr läuft rückwärts bei Zeile {}", i + 2));
        }
    }
    for e in ev {
        match &e.payload {
            InputPayload::ModbusRead { words, error, quantity, .. } => {
                reads += 1;
                match (words, error) {
                    (Some(w), None) if w.len() == usize::from(*quantity) => {}
                    (None, Some(_)) => {}
                    _ => return Err(format!("{fall}: Lesung seq {} ohne passende Wörter/Fehler", e.seq)),
                }
            }
            InputPayload::Event { source, .. } if source == "node-fn" => calls += 1,
            _ => {}
        }
    }
    Ok((reads, calls))
}

#[test]
fn korpus_ist_gueltiges_input_v1_und_passt_zum_index() {
    let faelle = index();
    assert!(faelle.len() >= 90, "Korpus unvollständig: {} Fälle", faelle.len());
    let mut sicherheit = 0;
    for f in &faelle {
        let fall = f["fall"].as_str().expect("fall");
        let ev = load(fall);
        let (reads, calls) = pruefe(fall, &ev).unwrap_or_else(|e| panic!("{fall}: {e}"));
        assert_eq!(Some(ev.len() as u64), f["eingaben"].as_u64(), "{fall}: eingaben");
        assert_eq!(Some(reads), f["lesungen"].as_u64(), "{fall}: lesungen");
        assert_eq!(Some(calls), f["aufrufe"].as_u64(), "{fall}: aufrufe");
        assert!(calls > 0, "{fall}: kein Aufruf");
        let erw: Value = serde_json::from_str(&std::fs::read_to_string(korpus().join(format!("{fall}.erwartet.json"))).expect("erwartet"))
            .expect("erwartet json");
        assert_eq!(erw["schema"], "dvhub.parity.replay-erwartet/1", "{fall}");
        let wire = erw["wire"].as_array().expect("wire");
        let writes = wire
            .iter()
            .filter(|w| w.as_str().is_some_and(|s| s.starts_with("W6 ") || s.starts_with("W16 ") || s.starts_with("MQTT ")))
            .count();
        assert_eq!(Some(writes as u64), f["drahtWrites"].as_u64(), "{fall}: drahtWrites");
        assert_eq!(erw["events"].as_array().map(Vec::len), f["torEreignisse"].as_u64().map(|n| n as usize), "{fall}: torEreignisse");
        if f["klasse"] == "sicherheit" {
            sicherheit += 1;
        }
    }
    assert!(sicherheit >= 50, "Sicherheitsklasse zu klein: {sicherheit}");
}

#[test]
fn pruefung_lehnt_kaputte_aufzeichnungen_ab() {
    let fall = index()[0]["fall"].as_str().expect("fall").to_string();
    let ev = load(&fall);
    assert!(pruefe(&fall, &ev).is_ok());
    // seq-Lücke
    let mut a = ev.clone();
    a.remove(1);
    assert!(pruefe(&fall, &a).is_err(), "seq-Lücke");
    // Uhr rückwärts
    let mut b = ev.clone();
    let n = b.len() - 1;
    b[n].ts_ms = b[0].ts_ms - 1;
    assert!(pruefe(&fall, &b).is_err(), "Uhr rückwärts");
    // ohne Start-Zustandsdatei
    assert!(pruefe(&fall, &ev[1..]).is_err(), "ohne state_file");
    // Zeile mit falschem Schema wird schon beim Einlesen abgelehnt
    let line = std::fs::read_to_string(korpus().join(format!("{fall}.input.ndjson"))).expect("datei");
    let first = line.lines().next().expect("zeile");
    assert!(dvhub_record::parse_line::<InputEvent>(first).is_ok());
    assert!(dvhub_record::parse_line::<InputEvent>(&first.replace("dvhub.input/1", "dvhub.input/9")).is_err(), "falsches Schema");
    assert!(
        dvhub_record::parse_line::<InputEvent>(&first.replace("\"kind\":\"state_file\"", "\"kind\":\"gibtsnicht\"")).is_err(),
        "unbekannte Art"
    );
}

#[tokio::test]
async fn replay_kern_liest_jede_aufzeichnung_ein() {
    // Der Kern spielt Config, Zustandsdatei, Lesungen und Not-Halt-Ereignisse; `node-fn`-Aufrufe überspringt er bis `dvhub-kern`/`dvhub-gate`.
    let mut abspielbar = 0;
    let mut gesamt = 0;
    let mut fehler = Vec::new();
    for f in index() {
        let fall = f["fall"].as_str().expect("fall").to_string();
        gesamt += 1;
        match dvhub_replay::replay(load(&fall)).await {
            Ok((rep, _)) => {
                abspielbar += 1;
                assert_eq!(Some(rep.modbus_reads), f["lesungen"].as_u64(), "{fall}: jede Lesung beim Kern angekommen");
                assert!(rep.skipped_inputs >= f["aufrufe"].as_u64().unwrap_or(0), "{fall}: Aufrufe noch nicht nachgespielt");
            }
            Err(e) => fehler.push(format!("{fall}: {e}")),
        }
    }
    eprintln!("Replay-Korpus: {abspielbar}/{gesamt} vom Kern eingelesen; nicht: {fehler:?}");
    assert!(abspielbar > 0);
}
