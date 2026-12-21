//! Übersicht: welche ausgelieferten Profile Rust lesen/schreiben darf (Positivliste).
//!   cargo run -p dvhub-config --example profile-support [testdata/hersteller]
fn main() {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "testdata/hersteller".into());
    let mut files: Vec<_> = std::fs::read_dir(&dir).expect("dir").filter_map(|e| e.ok().map(|e| e.path())).collect();
    files.sort();
    for p in files.iter().filter(|p| p.extension().is_some_and(|e| e == "json")) {
        let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let text = std::fs::read_to_string(p).expect("read");
        let v: serde_json::Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                println!("{name}: kein JSON: {e}");
                continue;
            }
        };
        match dvhub_config::ManufacturerProfile::parse_checked(&name, &v) {
            Err(e) => println!("{name}: UNGÜLTIG: {}", e.detail()),
            Ok((_, r)) => {
                let rd: Vec<String> = r.read_unsupported.iter().map(|u| format!("{} [{}]", u.path, u.why)).collect();
                let wr: Vec<String> = r.write_unsupported.iter().map(|u| format!("{} [{}]", u.path, u.why)).collect();
                println!(
                    "{name}: lesen {} | schreiben {} | Kommentare {}\n    L: {}\n    S: {}",
                    if rd.is_empty() { "ok" } else { "GESPERRT" },
                    if wr.is_empty() { "ok" } else { "GESPERRT" },
                    r.ignored.len(),
                    rd.join("; "),
                    wr.join("; ")
                );
            }
        }
    }
}
