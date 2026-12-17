//! Das Start-Skript des Kombi-Containers (`docker/energylink/dvhub-energylink.sh`) startet PostgreSQL mit
//! Befehlszeilen-Werten – die gewinnen gegen `ALTER SYSTEM` (Rust-Tuning meldet sie als `skippedCommandLine`). Damit das
//! Speicherprofil auf Kleinstgeräten (Autarq, 512 MB, Stack-Grenze 180 MB) wirklich greift, muss das Skript das Profil
//! nach Gerätespeicher wählen und dieselben Werte tragen wie `memory_profile("winzig")`. Dieser Test hält beide gleich.

use dvhub_store::db_tuning::memory_profile;

const SKRIPT: &str = include_str!("../../../docker/energylink/dvhub-energylink.sh");

/// `-c schluessel=wert`-Paare aus dem Feld `<name>=( … )` des Skripts.
fn profil(name: &str) -> Vec<(String, String)> {
    let kopf = format!("{name}=(");
    let start = SKRIPT.find(&kopf).unwrap_or_else(|| panic!("{kopf} fehlt im Skript"));
    let rest = &SKRIPT[start + kopf.len()..];
    let ende = rest.find("\n)").expect("Feld nicht geschlossen");
    let mut out = Vec::new();
    let mut it = rest[..ende].split_whitespace();
    while let Some(w) = it.next() {
        if w == "-c" {
            let kv = it.next().expect("-c ohne Wert");
            let (k, v) = kv.split_once('=').expect("kein k=v");
            out.push((k.to_string(), v.trim_matches('"').to_string()));
        }
    }
    out
}

#[test]
fn skript_profil_winzig_gleich_rust_profil() {
    let (name, rust) = memory_profile(100);
    assert_eq!(name, "winzig");
    let skript = profil("PG_PROFIL_WINZIG");
    assert!(!skript.is_empty());
    for (k, v) in &rust {
        let s = skript.iter().find(|(sk, _)| sk == k).unwrap_or_else(|| panic!("{k} fehlt im Skript-Profil winzig"));
        assert_eq!(&s.1, v, "{k}");
    }
}

#[test]
fn skript_profil_klein_nur_gleiche_werte_wie_rust() {
    let (name, rust) = memory_profile(1024);
    assert_eq!(name, "klein");
    for (k, v) in profil("PG_PROFIL_KLEIN") {
        let r = rust.iter().find(|(rk, _)| *rk == k).unwrap_or_else(|| panic!("{k} kennt Rust nicht"));
        assert_eq!(r.1, v, "{k}");
    }
}

#[test]
fn skript_waehlt_profil_nach_gerätespeicher() {
    assert!(SKRIPT.contains("mem_budget_mb"), "Budget aus Gerätespeicher fehlt");
    assert!(!SKRIPT.contains("memory.max"), "Container-Grenze darf das Profil nicht ändern (EnergyLink: 384 MB)");
    assert!(!SKRIPT.contains("shared_buffers=\"${DB_SHARED_BUFFERS:-64MB}\""), "shared_buffers ist noch fest 64MB");
}
