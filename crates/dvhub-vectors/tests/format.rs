//! Format und Anzahl aller Golden-Vektoren gegen `testdata/vectors/PIN.txt` (Platzhalter-Prüfung je Modul, solange
//! Rust das Modul noch nicht hat). Ein Modul mit echter Umsetzung bekommt zusätzlich einen Abspieltest
//! (`gate_delivery.rs`, `gate_owner.rs`).

use dvhub_vectors::{Pin, Vector, file_name_of, load, read_module_file, sha256_hex, vectors_dir};
use std::collections::{BTreeMap, BTreeSet};

/// Modulliste des Hooks (`tools/node-vectors/hook/modules.json`), nur die mit eigenen Vektoren.
fn hook_modules() -> Vec<String> {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/node-vectors/hook/modules.json");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).expect("modules.json")).expect("JSON");
    v["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .filter(|m| m.get("emit") != Some(&serde_json::Value::Bool(false)))
        .map(|m| m["id"].as_str().expect("id").to_string())
        .collect()
}

#[test]
fn pin_kopf_und_modulliste() {
    let pin = Pin::read().expect("PIN.txt");
    for k in ["format", "ref", "zweig", "node", "n", "hook", "suite_mit_hook", "suite_ohne_hook", "suite_vergleich"] {
        assert!(pin.kopf.contains_key(k), "PIN-Kopf ohne {k}");
    }
    assert_eq!(pin.kopf["format"], dvhub_vectors::FORMAT);
    assert_eq!(pin.kopf["ref"].len(), 40, "ref als volle Commit-Kennung");
    assert!(pin.kopf["node"].starts_with("v22."), "Vektoren mit Node 22 gezogen");
    // Suite mit Hook muss gleich ausgehen wie ohne (voll gleich oder nach Einzel-Nachlauf der Last-Wackler).
    assert!(pin.kopf["suite_vergleich"].starts_with("gleich"), "Suite-Vergleich: {}", pin.kopf["suite_vergleich"]);
    let ids: Vec<String> = pin.module.iter().map(|m| m.id.clone()).collect();
    assert_eq!(ids, hook_modules(), "PIN und modules.json nennen dieselben Module");
    let summe: usize = pin.module.iter().map(|m| m.vektoren).sum();
    assert_eq!(pin.kopf.get("summe").and_then(|s| s.parse().ok()), Some(summe));
}

#[test]
fn keine_fremden_jsonl_dateien() {
    let pin = Pin::read().expect("PIN.txt");
    let known: BTreeSet<String> = pin.module.iter().map(|m| m.datei.clone()).collect();
    for e in std::fs::read_dir(vectors_dir()).expect("Ordner") {
        let name = e.expect("Eintrag").file_name().to_string_lossy().to_string();
        if name.ends_with(".jsonl") {
            assert!(known.contains(&name), "{name} steht nicht in PIN.txt");
        }
    }
}

/// Je Modul: Datei passt zur PIN (SHA-256, Anzahl), jede Zeile ist ein gültiger Vektor dieses Moduls, Zahlen je
/// Funktion stimmen, unreine Vektoren sind nach den reinen einsortiert und begründet.
fn check_module(id: &str) {
    let pin = Pin::read().expect("PIN.txt");
    let m = pin.modul(id).unwrap_or_else(|| panic!("{id} fehlt in PIN.txt"));
    assert_eq!(m.datei, file_name_of(id));
    let text = read_module_file(id).expect("Datei");
    assert_eq!(sha256_hex(text.as_bytes()), m.sha256, "{id}: SHA-256 weicht von PIN.txt ab (Vektoren neu ziehen)");
    let vs = load(id).expect("Vektoren");
    assert_eq!(vs.len(), m.vektoren, "{id}: Anzahl");
    let mut per_fn: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
    for v in &vs {
        assert_eq!(v.modul, id);
        assert!(!v.src.is_empty(), "{id}#{}: Herkunft (src) fehlt", v.function);
        let e = per_fn.entry(v.function.as_str()).or_default();
        if v.replayable() {
            e.0 += 1;
            if let Some(evs) = &v.events {
                assert!(evs.iter().all(|e| e.impure.is_empty()), "{id}#{}: reine Sitzung mit unreinem Ereignis", v.function);
            }
        } else {
            e.1 += 1;
        }
    }
    let pin_fn: BTreeMap<&str, (usize, usize)> = m.fns.iter().map(|f| (f.name.as_str(), (f.rein, f.unrein))).collect();
    let mut seen = per_fn.clone();
    seen.retain(|_, c| c.0 + c.1 > 0);
    let mut want = pin_fn.clone();
    want.retain(|_, c| c.0 + c.1 > 0);
    assert_eq!(seen, want, "{id}: Zahlen je Funktion");
    assert_eq!(vs.iter().filter(|v| v.replayable()).count(), m.rein, "{id}: reine Vektoren");
    assert!(m.rein > 0, "{id}: kein einziger reiner Vektor — Tests des Moduls laufen nicht durch den Hook?");
}

macro_rules! module_tests {
    ($($name:ident => $id:literal),* $(,)?) => {
        $( #[test] fn $name() { check_module($id); } )*
        #[test]
        fn jedes_hook_modul_hat_einen_test() {
            let tested: Vec<&str> = vec![$($id),*];
            assert_eq!(tested, hook_modules(), "module_tests! in format.rs nachziehen");
        }
    };
}

module_tests! {
    gate_index => "services/gate/index.js",
    gate_delivery => "services/gate/delivery.js",
    gate_owner => "services/gate/owner.js",
    gate_legacy => "services/gate/legacy.js",
    emergency_stop_policy => "services/emergency-stop/policy.js",
    feed_in_limit_arbiter => "services/feed-in-limit-arbiter.js",
    grid_share => "services/optimizer/grid-share.js",
    ev_minmax => "services/optimizer/ev-minmax.js",
    battery_stages => "battery-stages.js",
    power_limits => "services/power-limits.js",
    import_limit_core => "services/import-limit/core.js",
    paragraph14a_rules => "services/paragraph14a/rules.js",
    paragraph14a_index => "services/paragraph14a/index.js",
    peak_shaving => "services/peak-shaving/index.js",
    grid_connection => "services/grid-connection/index.js",
    co_export_setpoint => "co-export-setpoint.js",
    eos_zeitplan_map => "eos-zeitplan-map.js",
    schedule_eval => "schedule-eval.js",
    peak_shaving_billing => "services/peak-shaving/billing.js",
    peak_shaving_budget => "services/peak-shaving/budget.js",
    peak_shaving_builtin => "services/peak-shaving/builtin.js",
    battery_core => "services/inverter/actuators/battery-core.js",
    history_tariff => "history-tariff.js",
    telemetry_tiers => "services/telemetry-tiers.js",
    live_minutes => "services/live-minutes.js",
}

#[test]
fn zeilen_sind_kanonisch() {
    // merge.mjs schreibt Schlüssel sortiert (stabile Diffs); serde_json mit preserve_order hält die Reihenfolge.
    for id in hook_modules() {
        let text = read_module_file(&id).expect("Datei");
        for (n, line) in text.lines().enumerate().take(50) {
            let v: serde_json::Value = serde_json::from_str(line).expect("JSON");
            let keys: Vec<&String> = v.as_object().expect("Objekt").keys().collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(keys, sorted, "{id} Zeile {}: Schlüssel nicht sortiert", n + 1);
            Vector::parse(line).expect("Vektor");
        }
    }
}
