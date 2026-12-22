//! `dvhub-optimize run|version|--help` als Programm.
#![allow(clippy::unwrap_used)]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

const FIXTURES: [&str; 3] = ["dvhub-job-battery.json", "dvhub-job-ev.json", "dvhub-job-appliance.json"];

/// Alle mitgeschnittenen Aufträge (`dvhub-job-*.json`, auch `dvhub-job-native-*`).
fn all_fixtures() -> Vec<String> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("parity").join("fixtures");
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("dvhub-job-") && n.ends_with(".json"))
        .collect();
    v.sort();
    v
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("parity").join("fixtures").join(name)
}

fn exe(args: &[&str], stdin: Option<&[u8]>, env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dvhub-optimize"));
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for k in ["DVHUB_OPTIMIZE_FAKE_RESULT", "DVHUB_OPTIMIZE_FAKE_ERROR", "DVHUB_OPTIMIZE_FAKE_DELAY_MS", "DVHUB_OPTIMIZE_FAKE_RECORD"] {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    {
        let mut w = child.stdin.take().unwrap();
        let _ = w.write_all(stdin.unwrap_or(b""));
    }
    child.wait_with_output().unwrap()
}

fn json_out(o: &Output) -> Value {
    serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stdout)))
}

#[test]
fn version_und_hilfe() {
    let o = exe(&["version"], None, &[]);
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("dvhub-optimize "));
    let o = exe(&["--help"], None, &[]);
    assert!(o.status.success());
    let help = String::from_utf8_lossy(&o.stdout);
    assert!(help.contains("run") && help.contains("serve") && help.contains("--run-timeout-s"));
    let o = exe(&["frobnicate"], None, &[]);
    assert_eq!(o.status.code(), Some(2));
    let o = exe(&["run", "--gibts-nicht", "1"], None, &[]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn eingabefehler_sind_json_mit_exit_2() {
    let o = exe(&["run"], Some(b"{kaputt"), &[]);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(json_out(&o)["error"]["code"], "invalid_input");
    let o = exe(&["run", "--in", "/gibt/es/nicht.json"], None, &[]);
    assert_eq!(o.status.code(), Some(2));
    let o = exe(&["run", "--now", "gestern"], Some(b"{}"), &[]);
    assert_eq!(o.status.code(), Some(2));
    let o = exe(&["run"], Some(br#"{"config": 5}"#), &[]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn mitgeschnittene_dvhub_auftraege_werden_gelesen() {
    // Die Fixtures (parity/compat/capture-job.mjs) parsen; scheitern darf höchstens run_job.
    let all = all_fixtures();
    for f in FIXTURES {
        assert!(all.iter().any(|a| a == f), "{f} fehlt");
    }
    for f in &all {
        let p = fixture(f);
        let o = exe(&["run", "--in", p.to_str().unwrap(), "--now", "2026-11-10T14:30:00Z", "--threads", "1"], None, &[]);
        if o.status.success() {
            let v = json_out(&o);
            for k in ["optimize", "plan", "solution", "runMs", "diagnostics"] {
                assert!(v.get(k).is_some(), "{f}: {k} fehlt");
            }
        } else {
            assert_eq!(o.status.code(), Some(1), "{f}");
            let code = json_out(&o)["error"]["code"].as_str().unwrap().to_string();
            assert_ne!(code, "invalid_input", "{f}: {}", String::from_utf8_lossy(&o.stdout));
        }
    }
}

#[test]
fn pruefhilfen_ergebnis_fehler_mitschnitt() {
    let dir = std::env::temp_dir().join(format!("dvhub-optimize-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let canned = dir.join("canned.json");
    let out = json!({ "optimize": { "x": 1 }, "plan": {}, "solution": {}, "runMs": 3, "diagnostics": null });
    std::fs::write(&canned, out.to_string()).unwrap();
    let rec = dir.join("rec.json");
    let env = [("DVHUB_OPTIMIZE_FAKE_RESULT", canned.to_str().unwrap()), ("DVHUB_OPTIMIZE_FAKE_RECORD", rec.to_str().unwrap())];
    let job = std::fs::read(fixture(FIXTURES[0])).unwrap();
    let o = exe(&["run"], Some(&job), &env);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(json_out(&o)["optimize"], json!({ "x": 1 }));
    assert_eq!(std::fs::read(&rec).unwrap(), job);
    // --out in eine Datei
    let res = dir.join("result.json");
    let o = exe(&["run", "--out", res.to_str().unwrap()], Some(&job), &env);
    assert!(o.status.success() && o.stdout.is_empty());
    let v: Value = serde_json::from_slice(&std::fs::read(&res).unwrap()).unwrap();
    assert_eq!(v["runMs"], json!(3));
    // Fehler-Hilfe: Exit 1, Code/Text wie angegeben
    let o = exe(&["run"], Some(&job), &[("DVHUB_OPTIMIZE_FAKE_ERROR", "no_solution:nichts")]);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(json_out(&o), json!({ "error": { "code": "no_solution", "message": "nichts" } }));
    let _ = std::fs::remove_dir_all(&dir);
}
