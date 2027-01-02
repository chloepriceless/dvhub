//! `dvhub` – DVhub 1.1 in Rust. `serve` steuert wie Node (nur lesend allein mit `DVHUB_READ_ONLY=1`); alle anderen
//! Unterbefehle sind Werkzeuge und sperren das Schreiben an Geräte, bevor irgendein Transport entsteht:
//!
//! * `serve`       – der Dienst: Konfig, Dienste, HTTP-Server mit allen Paket-Routen und `public/` (`dvhub`-Gerüst)
//! * `support-prep`– Fern-Support-Dateien unter `DV_DATA_DIR` anlegen wie der Node-Entrypoint (schreibend, `dvhub-ops`/die Auslieferung)
//! * `poll-bench`  – Poll-Betrieb wie Node gegen ein Gerät/Simulator, Messung RSS/CPU/Latenz
//! * `token`       – API-Token ansehen/neu setzen, Heimnetz wieder öffnen (Weg zurück nach einer Aussperrung)
//! * `config-check` – config.json wie Node laden, Zusammenfassung **ohne Werte** ausgeben
//! * `replay`      – Aufzeichnung (dvhub.input/1) abspielen → dvhub.write/1 (Gerüst)
//! * `shadow-compare` – Node- und Rust-Ereignisse vergleichen → Abweichungsbericht (Gerüst)

mod bench;
mod fassade;
mod procstat;
mod schatten;
mod serve;
mod tor_senken;
mod zugang;

fn usage() -> ! {
    eprintln!(
        "dvhub <befehl>\n\
         \x20 serve [--config PFAD] [--public ORDNER] [--profiles ORDNER] [--listen ADRESSE:PORT]\n\
         \x20 support-prep [--data-dir PFAD]   # Fern-Support-Dateien unter DV_DATA_DIR anlegen (schreibend)\n\
         \x20 poll-bench --config PFAD --target HOST:PORT [--seconds N] [--poll-ms N] [--stats-every-s N]\n\
         \x20            [--ring N] [--samples-out PFAD] [--idle-s N] [--raw-interval-ms N]\n\
         \x20            [--full-out PFAD] [--full-every-ms N]\n\
         \x20 token [show|new|open] [--config PFAD]   # API-Token ansehen/neu, Heimnetz wieder öffnen (root/Dienstnutzer)\n\
         \x20 config-check PFAD\n\
         \x20 replay EINGANG.ndjson [--out AUSGABE.ndjson]\n\
         \x20 shadow-compare NODE.ndjson RUST.ndjson\n\
         \x20 version"
    );
    std::process::exit(2)
}

fn main() {
    let mut args = std::env::args().skip(1);
    let Some(cmd) = args.next() else { usage() };
    let rest: Vec<String> = args.collect();
    if cmd == "serve" {
        std::process::exit(serve::run(&rest));
    }
    // Werkzeuge schreiben nie an Geräte. Vor jedem Transport festnageln.
    dvhub_io::guard::force_read_only();
    if cmd == "support-prep" {
        // Schreibt Dateien: nur die Fern-Support-Dateien des
        // Node-Entrypoints (`dvhub-ops`), kein Gerätetransport. Ergebnis als JSON auf stdout, Exit 1 bei ok:false.
        std::process::exit(support_prep_cmd(&rest));
    }
    let _ = tracing_subscriber::fmt().with_writer(std::io::stderr).with_target(false).try_init();
    let code = match cmd.as_str() {
        "version" => {
            println!("dvhub {}", env!("CARGO_PKG_VERSION"));
            0
        }
        "poll-bench" => bench::run(&rest),
        "token" => zugang::run(&rest),
        "config-check" => config_check(&rest),
        "replay" => replay(&rest),
        "shadow-compare" => shadow_compare(&rest),
        _ => usage(),
    };
    std::process::exit(code);
}

/// `dvhub support-prep [--data-dir PFAD]`: Fern-Support-Dateien unter `DV_DATA_DIR` anlegen wie der
/// Node-Entrypoint @84694cce; JSON-Ergebnis auf stdout, Exit-Code 1 bei `ok:false`.
fn support_prep_cmd(rest: &[String]) -> i32 {
    let mut dir: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--data-dir" {
            match rest.get(i + 1) {
                Some(v) => {
                    dir = Some(v.clone());
                    i += 2;
                }
                None => usage(),
            }
        } else {
            usage();
        }
    }
    let dir = dir.or_else(|| std::env::var("DV_DATA_DIR").ok().filter(|v| !v.is_empty()));
    let Some(dir) = dir else {
        println!("{}", serde_json::json!({ "ok": false, "error": "data_dir_missing" }));
        return 1;
    };
    let result = dvhub_ops::support_provision::support_prep(std::path::Path::new(&dir));
    println!("{}", serde_json::to_string(&result).unwrap_or_default());
    i32::from(result.get("ok") != Some(&serde_json::Value::Bool(true)))
}

fn config_check(rest: &[String]) -> i32 {
    let Some(p) = rest.first() else { usage() };
    match dvhub_config::load_config_file(p) {
        Ok(l) => {
            // Nur Struktur, nie Werte (Geheimnisse stehen im Klartext in der Datei).
            let roots = l.raw_config.as_object().map(|o| o.len()).unwrap_or(0);
            let eff = l.effective();
            let plan = dvhub_drivers::plan::build_plan(&eff);
            let plan_failed = plan.is_err();
            println!(
                "{}",
                serde_json::json!({
                    "exists": l.exists, "valid": l.valid, "needsSetup": l.needs_setup,
                    "parseErrorKind": l.parse_error_kind.map(|k| format!("{k:?}")),
                    "rawRootKeys": roots, "warnings": l.warnings.len(),
                    "manufacturer": eff.manufacturer(),
                    "profileError": l.manufacturer_profile_error.is_some(),
                    "pollMs": eff.meter_poll_ms(),
                    "requestsPerCycle": plan.as_ref().map(|p| p.requests_per_cycle()).ok(),
                    "planError": plan.err().map(|e| e.path),
                })
            );
            // Ungültige Config oder nicht baubarer Leseplan = Fehler.
            i32::from(!l.valid || plan_failed)
        }
        Err(e) => {
            eprintln!("config-check: Node würfe hier: {e}");
            1
        }
    }
}

fn replay(rest: &[String]) -> i32 {
    let Some(input) = rest.first() else { usage() };
    let out = rest.iter().position(|a| a == "--out").and_then(|i| rest.get(i + 1));
    match dvhub_replay::run_file(std::path::Path::new(input), out.map(std::path::Path::new)) {
        Ok(rep) => {
            println!("{}", serde_json::to_string(&rep).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("replay: {e}");
            1
        }
    }
}

fn shadow_compare(rest: &[String]) -> i32 {
    let (Some(a), Some(b)) = (rest.first(), rest.get(1)) else { usage() };
    match dvhub_shadow::compare_files(std::path::Path::new(a), std::path::Path::new(b)) {
        Ok(rep) => {
            println!("{}", serde_json::to_string_pretty(&rep).unwrap_or_default());
            i32::from(rep.safety_deviations > 0)
        }
        Err(e) => {
            eprintln!("shadow-compare: {e}");
            1
        }
    }
}
