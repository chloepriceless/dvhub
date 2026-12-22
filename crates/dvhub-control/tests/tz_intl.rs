//! `dvhub_control::tz` gegen die Zeitzonen-Datenbank von Node (Intl/ICU): alle Wechsel Europe/Berlin 1950–2100,
//! stündlich abgetastet (`tests/data/berlin-wechsel.json`, erzeugt mit Node v22 – Befehl im Kopf der Datei
//! `quelle`). Zwischen zwei Wechseln wird alle drei Stunden geprüft; an jedem Wechsel die Stunde davor und danach.

use dvhub_control::tz::berlin_offset_ms;
use serde_json::Value;

const H: i64 = 3_600_000;

#[test]
fn berlin_wie_intl_1950_bis_2100() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/berlin-wechsel.json")).expect("Datei");
    let d: Value = serde_json::from_str(&text).expect("JSON");
    let mut off = d["start_offset_ms"].as_i64().expect("Start");
    let mut t = -631_152_000_000; // 1950-01-01T00:00Z
    let end = 4_133_980_800_000; // 2101-01-01T00:00Z
    let wechsel: Vec<(i64, i64)> = d["wechsel"]
        .as_array()
        .expect("Liste")
        .iter()
        .map(|w| (w[0].as_i64().expect("Zeit"), w[1].as_i64().expect("Abstand")))
        .chain(std::iter::once((end, 0)))
        .collect();
    assert!(wechsel.len() > 200, "Tabelle zu kurz");
    let mut n = 0;
    for (at, next) in wechsel {
        while t < at {
            assert_eq!(berlin_offset_ms(t), off, "Abstand bei {t}");
            t += 3 * H;
            n += 1;
        }
        if at < end {
            assert_eq!(berlin_offset_ms(at - H), off, "Stunde vor dem Wechsel {at}");
            assert_eq!(berlin_offset_ms(at), next, "Wechsel {at}");
            off = next;
            t = at;
        }
    }
    assert!(n > 400_000, "{n} Stichproben");
}
