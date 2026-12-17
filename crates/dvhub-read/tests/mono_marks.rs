//! Monotone Erzeuger-Marken für die Wächter (Node `stampMono` A24): nur in der Takt-Kopie, relativ
//! zu `PollCycle.mono`, nur zu gesetzten Wanduhr-Stempeln, nie im veröffentlichten Stand.

use dvhub_read::poller_service::{MONO_MARKS, mono_marks_into, strip_mono_marks};
use serde_json::json;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

#[test]
fn marken_relativ_zum_takt_und_wieder_weg() {
    let cycle = Instant::now() + Duration::from_secs(10);
    let mut fu = BTreeMap::new();
    fu.insert("soc".to_string(), cycle - Duration::from_millis(1500));
    fu.insert("batteryPowerW".to_string(), cycle - Duration::from_millis(20));
    fu.insert("ohneStempel".to_string(), cycle);
    let mut fs = BTreeMap::new();
    fs.insert("soc".to_string(), cycle - Duration::from_millis(4000));
    let mut meter = json!({ "ok": true, "updatedAt": 1_765_000_000_000.0_f64, "sourceAt": null });
    let mut victron = json!({
        "fieldUpdatedAt": { "soc": 1_765_000_000_000.0_f64, "batteryPowerW": 1_765_000_001_000.0_f64, "ohneStempel": null },
        "fieldSourceAt": { "soc": 1_764_999_990_000.0_f64 }
    });
    mono_marks_into(cycle, &mut meter, &mut victron, &fu, &fs, Some(cycle - Duration::from_millis(250)), Some(cycle));
    assert_eq!(victron["fieldUpdatedAt"][MONO_MARKS], json!({ "soc": -1500.0, "batteryPowerW": -20.0 }));
    assert_eq!(victron["fieldSourceAt"][MONO_MARKS], json!({ "soc": -4000.0 }));
    // sourceAt ist null → keine Marke, auch wenn der Poller eine monotone Zeit hat.
    assert_eq!(meter[MONO_MARKS], json!({ "updatedAt": -250.0 }));
    strip_mono_marks(&mut meter, &mut victron);
    assert!(meter.get(MONO_MARKS).is_none());
    assert!(victron["fieldUpdatedAt"].get(MONO_MARKS).is_none());
    assert!(victron["fieldSourceAt"].get(MONO_MARKS).is_none());
    assert_eq!(victron["fieldUpdatedAt"]["soc"], json!(1_765_000_000_000.0_f64));
}

#[test]
fn ohne_behaelter_keine_marken() {
    let cycle = Instant::now();
    let mut fu = BTreeMap::new();
    fu.insert("soc".to_string(), cycle);
    let mut meter = json!(null);
    let mut victron = json!({ "soc": 50 });
    mono_marks_into(cycle, &mut meter, &mut victron, &fu, &BTreeMap::new(), Some(cycle), None);
    assert_eq!(meter, json!(null));
    assert_eq!(victron, json!({ "soc": 50 }));
}
