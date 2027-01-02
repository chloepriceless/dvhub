//! Wächter: Das Programm hat zwei Arbeitsfäden. Hängt die Speicherkarte, darf kein Dateischreiber einen davon festhalten, sonst steht
//! der Not-Halt. Darum schreibt der Laufzeit-Code nur über `dvhub_core::durable` oder innerhalb von `disk::blocking(…)` bzw.
//! `spawn_blocking(…)`. Dieser Test liest die Quellen und meldet jede andere Stelle.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

/// Schreibzugriffe der Standardbibliothek und Hilfsfunktionen, die den Faden nicht selbst freigeben.
const WRITES: &[&str] = &[
    "fs::write(",
    "fs::rename(",
    "fs::copy(",
    "fs::remove_file(",
    "fs::remove_dir_all(",
    "fs::remove_dir(",
    "fs::create_dir_all(",
    "fs::create_dir(",
    "fs::set_permissions(",
    "fs::hard_link(",
    "fs::symlink(",
    "File::create(",
    "File::create_new(",
    "File::options(",
    "OpenOptions::new(",
    "DirBuilder::new(",
    ".sync_all(",
    ".sync_data(",
    ".set_len(",
];

/// Hier darf direkt geschrieben werden: Datei und Grund.
const EXCEPTIONS: &[(&str, &str)] = &[
    ("dvhub-core/src/durable.rs", "der gemeinsame Weg selbst: eigener Faden je Datei bzw. disk::blocking"),
    ("dvhub/src/bench.rs", "Messwerkzeug auf der Kommandozeile, läuft nicht im Betrieb"),
    ("dvhub/src/zugang.rs", "Unterbefehl „dvhub token“ auf der Kommandozeile, läuft nicht im Betrieb"),
];

/// Werkzeuge und Prüfstände, die auf der Box nicht laufen.
const NOT_RUNTIME: &[&str] = &["dvhub-replay", "dvhub-sim", "dvhub-shadow", "dvhub-vectors", "eos-genetic", "eos-ohmrakel"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            sources(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") && p.file_name().is_some_and(|n| n != "tests.rs") {
            out.push(p);
        }
    }
}

/// Kommentare, Zeichenketten und Zeichen durch Leerzeichen ersetzen (gleiche Länge, Zeilen bleiben).
fn code_only(s: &str) -> Vec<u8> {
    let (b, mut o) = (s.as_bytes(), s.as_bytes().to_vec());
    let mut blank = |from: usize, to: usize| o[from..to].iter_mut().filter(|c| **c != b'\n').for_each(|c| *c = b' ');
    let mut i = 0;
    while i < b.len() {
        let start = i;
        let raw = b[i] == b'r' && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'));
        let hashes = if raw { b[i + 1..].iter().take_while(|c| **c == b'#').count() } else { 0 };
        if b[i..].starts_with(b"//") {
            i += b[i..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - i);
        } else if b[i..].starts_with(b"/*") {
            i += s[i..].find("*/").map_or(b.len() - i, |n| n + 2);
        } else if raw && b.get(i + 1 + hashes) == Some(&b'"') {
            let end = format!("\"{}", "#".repeat(hashes));
            i += 2 + hashes;
            i += s[i..].find(&end).map_or(b.len() - i, |n| n + end.len());
        } else if b[i] == b'"' {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
        } else if b[i] == b'\'' && (b.get(i + 1) == Some(&b'\\') || s[i + 1..].chars().nth(1) == Some('\'')) {
            i += if b[i + 1] == b'\\' { 3 } else { 1 };
            i += b[i..].iter().position(|c| *c == b'\'').map_or(1, |n| n + 1);
        } else {
            i += 1;
            continue;
        }
        blank(start, i);
    }
    o
}

/// Ende der Klammer, die bei `open` aufgeht.
fn closing(code: &[u8], open: usize) -> usize {
    let (up, down) = if code[open] == b'(' { (b'(', b')') } else { (b'{', b'}') };
    let mut depth = 0usize;
    for (i, c) in code.iter().enumerate().skip(open) {
        if *c == up {
            depth += 1;
        } else if *c == down {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    code.len()
}

fn findings(text: &str) -> Vec<(usize, String)> {
    let mut code = code_only(text);
    let clean = String::from_utf8_lossy(&code).into_owned();
    // Testteile: was unter `#[cfg(test)]` steht, bis zum Ende seines Blocks.
    for (at, _) in clean.match_indices("#[cfg(test)]").chain(clean.match_indices("#[cfg(all(test")) {
        let Some(brace) = clean[at..].find(['{', ';']).map(|n| at + n) else { continue };
        let end = if code[brace] == b'{' { closing(clean.as_bytes(), brace) } else { brace };
        code[at..end].iter_mut().filter(|c| **c != b'\n').for_each(|c| *c = b' ');
    }
    // Erlaubt: alles innerhalb der Klammern von `blocking(…)` und `spawn_blocking(…)`.
    for (at, name) in clean.match_indices("blocking(") {
        let open = at + name.len() - 1;
        let end = closing(clean.as_bytes(), open);
        code[open..end].iter_mut().filter(|c| **c != b'\n').for_each(|c| *c = b' ');
    }
    let code = String::from_utf8_lossy(&code).into_owned();
    let mut found = Vec::new();
    for w in WRITES {
        for (at, _) in code.match_indices(w) {
            // `tokio::fs` schreibt schon auf eigenen Fäden.
            if !code[..at].ends_with("tokio::") && !(w.starts_with("File::") && code[..at].ends_with("tokio::fs::")) {
                found.push((code[..at].matches('\n').count() + 1, w.trim_end_matches('(').to_string()));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn kein_direkter_dateischreiber_im_laufzeit_code() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for c in std::fs::read_dir(crates).unwrap().flatten() {
        if !NOT_RUNTIME.contains(&c.file_name().to_string_lossy().as_ref()) && c.path().join("src").is_dir() {
            sources(&c.path().join("src"), &mut files);
        }
    }
    files.sort();
    assert!(files.len() > 200, "Quellen gefunden: {}", files.len());
    let mut bad = Vec::new();
    let mut used = vec![false; EXCEPTIONS.len()];
    for f in &files {
        let name = f.strip_prefix(crates).unwrap().to_string_lossy().into_owned();
        let found = findings(&std::fs::read_to_string(f).unwrap());
        match EXCEPTIONS.iter().position(|(p, _)| *p == name) {
            Some(i) => used[i] = !found.is_empty(),
            None => bad.extend(found.into_iter().map(|(line, what)| format!("{name}:{line} {what}"))),
        }
    }
    assert!(
        bad.is_empty(),
        "{} Schreibzugriffe halten bei hängender Karte einen Arbeitsfaden fest. Über dvhub_core::durable schreiben oder in \
         disk::blocking(|| …) legen:\n{}",
        bad.len(),
        bad.join("\n")
    );
    let unused: Vec<_> = EXCEPTIONS.iter().zip(&used).filter(|(_, u)| !**u).map(|(e, _)| e.0).collect();
    assert!(unused.is_empty(), "Ausnahmen ohne Schreibzugriff streichen: {unused:?}");
}

#[test]
fn waechter_erkennt_was_er_soll() {
    let hits = |s: &str| findings(s).into_iter().map(|f| f.0).collect::<Vec<_>>();
    assert_eq!(hits("fn a() {\n    std::fs::write(p, t)\n}"), [2]);
    assert_eq!(hits("fn a() { disk::blocking(|| { f(')', \")\"); std::fs::write(p, t) }) }"), [] as [usize; 0]);
    assert_eq!(hits("fn a() { disk::blocking(|| ()); std::fs::rename(a, b) }"), [1], "dahinter zählt wieder");
    assert_eq!(hits("// std::fs::write(p)\nfn a<'a>(x: &'a str) { \"std::fs::write(p)\"; r#\"fs::write(\"#; }"), [] as [usize; 0]);
    assert_eq!(hits("#[cfg(test)]\nmod t { fn a() { std::fs::write(p, t) } }\nfn b() { fs::remove_file(p) }"), [3], "nach dem Testteil");
    assert_eq!(hits("async fn a() { tokio::fs::write(p, t).await; tokio::fs::File::create(p).await }"), [] as [usize; 0]);
}
