//! Regler der zweiten GX (`dvhub_grid::multi_gx_follower_controller`) gegen Node `createFollowerController`
//! @84694cce: 250 Folgen à 12 Takte (`tests/data/multi-gx-follower.json.gz`, Werkzeug `tools/mgx-follower-vectors.mjs`,
//! fester Samen). Je Folge Fehler beim Anlegen oder die wirksame Config, je Takt Ergebnis und `status()`, dazu
//! `reset()` zwischendurch. Entpacken mit `gzip -dc`.

use dvhub_config::js::normalize_numbers;
use dvhub_grid::multi_gx_follower_controller::FollowerController;
use serde_json::{Value, json};

const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/multi-gx-follower.json.gz");

#[test]
fn folge_regler_wie_node() {
    let out = std::process::Command::new("gzip").args(["-dc", DATA]).output().expect("gzip fehlt");
    assert!(out.status.success());
    let sessions: Vec<Value> = serde_json::from_slice(&out.stdout).expect("JSON");
    let (mut n, mut errs, mut fails) = (0usize, 0usize, Vec::new());
    let mut cmp = |what: String, mut got: Value, mut want: Value| {
        normalize_numbers(&mut got);
        normalize_numbers(&mut want);
        if got != want {
            fails.push(format!("{what}:\n rust {got}\n node {want}"));
        }
    };
    for (si, s) in sessions.iter().enumerate() {
        let ctl = FollowerController::new(&s["config"]);
        let mut ctl = match ctl {
            Err(e) => {
                errs += 1;
                cmp(format!("Folge {si} Anlegen"), json!(e), s["err"].clone());
                continue;
            }
            Ok(c) => c,
        };
        cmp(format!("Folge {si} Config"), ctl.config.to_json(), s["eff"].clone());
        for (k, t) in s["ticks"].as_array().expect("Takte").iter().enumerate() {
            if t["reset"] == json!(true) {
                ctl.reset();
            } else {
                n += 1;
                let o = ctl.tick(&t["input"]);
                cmp(format!("Folge {si} Takt {k}"), o, t["out"].clone());
            }
            cmp(format!("Folge {si} Takt {k} status"), ctl.status(), t["status"].clone());
        }
    }
    println!("{n} Takte, {errs} Anlege-Fehler");
    assert!(n >= 2500 && errs >= 20);
    assert!(fails.is_empty(), "{} Abweichungen:\n{}", fails.len(), fails.iter().take(4).cloned().collect::<Vec<_>>().join("\n"));
}
