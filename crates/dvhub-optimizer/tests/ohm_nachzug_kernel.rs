//! Kernebene des OHMRAKEL-Nachzugs gegen Python (Akkudoktor-EOS main 0974b4cc, Fixes #1631 A, B und E): Aufnahme
//! `testdata/ohm-nachzug/kernel-fix.json.gz` (Erzeuger `tools/ohm-orakel/nachzug-0974b4cc/gen_kernel_fix.py`, Probleme wie in
//! Pythons `tests/test_peakshaving.py`).
//!   a-kappung-ohne-nennleistung-gesamt-{false,true}: Netzladen auf den Rest der Bezugsgrenze gekürzt, Wechselrichter ohne Nennleistung
//!     (`max_power_w` 0) rechnet die Kappung mit dem letzten Punkt der AC→DC-Kurve; `simulate` muss gleich sein (Bezug = Grenze).
//!   b-gekappte-stufe-bleibt: `drop_cut_charge` lässt eine gekappte Stufe stehen, wenn sich die gespeicherte Energie ändert.
//!   e-fahrzeugziel-gegen-grenze-{standard,teuer}: Suche mit Fahrzeugziel gegen den Strafpreis der Bezugsgrenze (nur Zahlen, keine
//!   Codeänderung in Python).
//! Druckt `OHM-NACHZUG-KERNEL gleich=<n> abweichend=<m>`. Umgebung: `OHM_FAELLE=a,b` beschränkt auf Fälle.
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;

use eos_ohmrakel::io::parity::Compare;
use eos_ohmrakel::io::{objective_breakdown, objective_settings, planning_problem, read_plan, search_settings, simulation_result};
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::Objective;
use eos_ohmrakel::search::actions::drop_cut_charge;
use eos_ohmrakel::search::search::DeviceSearch;
use flate2::read::GzDecoder;
use serde_json::Value;

fn aufnahme() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/ohm-nachzug/kernel-fix.json.gz");
    let mut v = Vec::new();
    std::io::Read::read_to_end(&mut GzDecoder::new(std::io::BufReader::new(std::fs::File::open(p).unwrap())), &mut v).unwrap();
    serde_json::from_slice(&v).unwrap()
}

#[test]
fn kernel_fixes_gleich_python() {
    let only: Vec<String> = std::env::var("OHM_FAELLE").map(|v| v.split(',').map(str::to_string).collect()).unwrap_or_default();
    let mut rec = aufnahme();
    // `full_charge_hold_slots` (Auftrag 01-felder) spielt auf dieser Ebene keine Rolle; das Feld wird vor dem Lesen entfernt, damit
    // dieser Test unabhängig davon läuft. Stand 10.12.: grün (Kern ist bereits auf dem Stand von #1631 A, B, E).
    fn strip(v: &mut Value) {
        match v {
            Value::Object(o) => {
                o.remove("full_charge_hold_slots");
                o.values_mut().for_each(strip);
            }
            Value::Array(a) => a.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut rec);
    let (mut gleich, mut abweichend) = (0usize, 0usize);
    let mut lines = Vec::new();
    for (name, case) in rec["faelle"].as_object().unwrap() {
        if !only.is_empty() && !only.iter().any(|o| name.contains(o.as_str())) {
            continue;
        }
        let problem = planning_problem(&case["problem"], "problem").unwrap_or_else(|e| panic!("{name}: {e}"));
        let mut cmp = Compare::default();
        if name.starts_with("a-") || name.starts_with("b-") {
            let plan = read_plan(&case["plan"], "plan").unwrap();
            let want = simulation_result(&case["sim"], "sim").unwrap();
            cmp.simulation("sim", &want, &simulate(&problem, &plan, 0, None, None).unwrap());
            if name.starts_with("b-") {
                let dropped = drop_cut_charge(&problem, &plan).unwrap();
                cmp.plan("drop_cut_charge", &read_plan(&case["drop_cut_charge_plan"], "drop_cut_charge_plan").unwrap(), &dropped);
                let after = simulation_result(&case["drop_cut_charge_sim"], "drop_cut_charge_sim").unwrap();
                cmp.simulation("drop_cut_charge_sim", &after, &simulate(&problem, &dropped, 0, None, None).unwrap());
            }
        } else {
            let settings = objective_settings(&case["objective_settings"], "objective_settings").unwrap();
            let search = search_settings(&case["search_settings"], "search_settings").unwrap();
            let objective = Objective::new(&problem, Some(settings)).unwrap();
            let mut run = DeviceSearch::new(&problem, &objective, None, Some(search)).unwrap();
            let found = run.solve(None, &[]).unwrap();
            cmp.plan("plan", &read_plan(&case["plan"], "plan").unwrap(), &found.plan);
            cmp.objective("objective", &objective_breakdown(&case["objective"], "objective").unwrap(), &found.objective);
            let sim = simulate(&problem, &found.plan, 0, None, None).unwrap();
            cmp.simulation("sim", &simulation_result(&case["sim"], "sim").unwrap(), &sim);
            let over = sim.import_excess_wh.iter().sum::<f64>() > 1.0;
            if over != case["ueber_grenze"].as_bool().unwrap() {
                lines.push(format!("{name}: ueber_grenze python={} rust={over}", case["ueber_grenze"]));
            }
        }
        let before = lines.len();
        for d in cmp.diffs.iter().take(3) {
            lines.push(format!("{name}: {} [{}] python={} rust={} ({} Werte)", d.field, d.index, d.python, d.rust, d.count));
        }
        if lines.len() == before && !lines.iter().any(|l| l.starts_with(name.as_str())) {
            gleich += 1;
        } else {
            abweichend += 1;
        }
    }
    for l in lines.iter().take(30) {
        println!("KERNEL-DIFF {l}");
    }
    println!("OHM-NACHZUG-KERNEL gleich={gleich} abweichend={abweichend}");
    assert!(abweichend == 0 && (gleich >= 5 || !only.is_empty()), "OHM-NACHZUG-KERNEL: gleich={gleich} abweichend={abweichend}");
}
