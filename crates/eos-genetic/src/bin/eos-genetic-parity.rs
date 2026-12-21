//! Paritäts-Werkzeug: vergleicht eos-genetic mit einer Python-Referenz aus
//! `parity/core/dump_core.py` (Verzeichnis mit params.json, run.json, p1.jsonl, result.json).
//!
//!   eos-genetic-parity p1 <dir>     Einzelbewertungen (P1)
//!   eos-genetic-parity p2 <dir>     ganzer Lauf mit festem Seed (P2)
//!   eos-genetic-parity run <dir>    nur rechnen, Kennzahlen ausgeben
//! Rechenprofil: EOS_GENETIC_DOT_KERNEL / EOS_GENETIC_INTERP_FMA; Threads: EOS_GENETIC_THREADS.

use std::path::Path;

use eos_genetic::numpy::NumericProfile;
use eos_genetic::parity;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("usage: eos-genetic-parity p1|p2|run <dir>...");
        std::process::exit(2);
    }
    if !matches!(args[1].as_str(), "p1" | "p2" | "run") {
        eprintln!("unknown command {}", args[1]);
        std::process::exit(2);
    }
    let mut failed = false;
    for d in &args[2..] {
        let dir = Path::new(d);
        // Ein Fall, der nicht geladen oder gerechnet werden kann (z. B. ein Feld, das der Kern noch
        // nicht kennt), stoppt nicht die Suite: parity liefert dann eine Zeile mit "fehler", Exit-Code
        // am Ende 1. catch_unwind fängt zusätzlich unerwartete Paniken – nur mit panic = "unwind"
        // (build-in-docker.sh setzt das; das Release-Profil des Workspace bricht sonst ab).
        let r = std::panic::catch_unwind(|| match args[1].as_str() {
            "p1" => parity::p1(dir, NumericProfile::detect()),
            "p2" => parity::p2(dir, true, NumericProfile::detect()),
            _ => parity::p2(dir, false, NumericProfile::detect()),
        });
        let r = r.unwrap_or_else(|e| {
            failed = true;
            let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_string()));
            serde_json::json!({"dir": d, "fehler": msg.unwrap_or_else(|| "panic".into())})
        });
        failed |= r.get("fehler").is_some();
        println!("{}", serde_json::to_string(&r).unwrap_or_default());
    }
    if failed {
        std::process::exit(1);
    }
}
