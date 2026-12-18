//! Build-Kennung der Oberfläche (`ui-build.js` @84694cce): 12 Hex-Zeichen SHA-256 über Versionstext und alle Dateien
//! unter `public/` (sortierte relative Pfade, je `pfad\0länge\0inhalt`). Jede JSON-Antwort trägt sie als
//! `x-dvhub-build`; die offene Seite erkennt daran ein Update (`public/build-watch.js`).

use sha2::{Digest, Sha256};
use std::path::Path;

fn list_files(dir: &Path, rel: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(if rel.is_empty() { dir.to_path_buf() } else { dir.join(rel) }) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        // `withFileTypes`: Symlinks sind weder Datei noch Ordner und fallen weg (wie Node).
        match e.file_type() {
            Ok(t) if t.is_dir() => list_files(dir, &r, out),
            Ok(t) if t.is_file() => out.push(r),
            _ => {}
        }
    }
}

/// JS-Sortierung (UTF-16-Codeeinheiten) der Pfade.
fn js_sort(v: &mut [String]) {
    v.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
}

/// `computeUiBuildId({ appDir, versionLabel })` mit `public_dir` = `<appDir>/public`.
pub fn compute_ui_build_id(public_dir: &Path, version_label: &str) -> String {
    let mut h = Sha256::new();
    h.update(format!("dvhub-ui\0{version_label}\0").as_bytes());
    let mut files = Vec::new();
    list_files(public_dir, "", &mut files);
    js_sort(&mut files);
    for rel in files {
        let Ok(content) = std::fs::read(public_dir.join(&rel)) else { continue };
        h.update(format!("{rel}\0{}\0", content.len()).as_bytes());
        h.update(&content);
    }
    hex::encode(h.finalize())[..12].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Erwartung mit Node 22 `computeUiBuildId` über denselben Baum gerechnet (Datei-Inhalte siehe unten).
    #[test]
    fn kennung_wie_node() {
        let dir = std::env::temp_dir().join(format!("dvhub-uibuild-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("public/vendor/x")).expect("mkdir");
        std::fs::write(dir.join("public/index.html"), "<!doctype html>").expect("w");
        std::fs::write(dir.join("public/a.js"), "x").expect("w");
        std::fs::write(dir.join("public/Z.css"), "").expect("w");
        std::fs::write(dir.join("public/vendor/x/ä.txt"), "ü").expect("w");
        let id = compute_ui_build_id(&dir.join("public"), "1.1.0-dev");
        assert_eq!(id, "1b85d5e1ab64");
        assert_eq!(compute_ui_build_id(&dir.join("fehlt"), "v"), compute_ui_build_id(&dir.join("fehlt2"), "v"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
