//! Rust-Laden/-Speichern gegen die Node-Referenz (Golden-Dateien aus tools/node-oracle/oracle.mjs).
//!
//! Je Fall unter `testdata/config/golden/`:
//! * `load_config_file_at` == Node `loadConfigFile`: exists/valid/needsSetup/Fehlerart,
//!   rawConfig/persistedConfig/effectiveConfig (semantisch, Zahlen nach Wert), Warnungen (Liste,
//!   Reihenfolge), Profilpfad/-fehler. Fehlermeldungen: wörtlich außer bei JSON-Syntaxfehlern
//!   (V8-Wortlaut wird nicht nachgebaut, nur die Art).
//! * `save_config_file_at(raw)` schreibt **byte-gleich** denselben Text wie Node, legt dasselbe
//!   Backup an, Modus 0600, und das Neuladen ergibt dasselbe wie in Node.
//! * Die von Rust geschriebenen Dateien landen unter `<CARGO_TARGET_TMPDIR>/rust-saved/<fall>/` –
//!   `node tools/node-oracle/check-rust-saved.mjs <dir>` lädt sie mit Node gegen.
//!
//! Neu erzeugen (Ref siehe `testdata/hersteller/PIN.txt`): `DVHUB_NODE_REF=<worktree>/dvhub node
//! tools/node-oracle/export-data.mjs && DVHUB_NODE_REF=… node tools/node-oracle/oracle.mjs`.
//!
//! Sperrklinke `testdata/config/known-gaps.json`: Fälle mit bekannter, benannter Lücke (Befund C…). Ein
//! Fall dort muss abweichen (sonst ist die Lücke zu und der Eintrag muss weg); jeder andere Fall muss
//! gleich sein. Die Liste darf nur kürzer werden.

use dvhub_config::{LoadedConfig, ParseErrorKind, SaveError, SaveOptions, load_config_file_at, save_config_file_at, save_config_file_with};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Teilbäume, die (noch) nicht verglichen werden. Leer = alles wird verglichen.
const EXCLUDED_SUBTREES: &[&str] = &[];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Bekannte Lücken: Fall → Befund (Abgleich 20.11. §1.2).
fn known_gaps() -> BTreeMap<String, String> {
    let p = repo().join("testdata/config/known-gaps.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("known-gaps.json")).expect("known-gaps json");
    v["gaps"].as_object().expect("gaps").iter().map(|(k, v)| (k.clone(), v.as_str().expect("Befund als Text").to_string())).collect()
}

/// Gewollte Abweichungen (docs/ABWEICHUNGEN.md): Fall → Nummer.
fn deviations() -> BTreeMap<String, String> {
    let p = repo().join("testdata/config/known-gaps.json");
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("known-gaps.json")).expect("known-gaps json");
    v["deviations"].as_object().expect("deviations").iter().map(|(k, v)| (k.clone(), v.as_str().expect("Nummer").to_string())).collect()
}

/// `config.json.broken-*` im Verzeichnis wie im Orakel: Name, Modus, gleicher Inhalt wie `original`.
fn broken_files(dir: &Path, original: Option<&[u8]>) -> Value {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|it| it.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with("config.json.broken-")).collect())
        .unwrap_or_default();
    names.sort();
    Value::Array(
        names
            .into_iter()
            .map(|n| {
                let p = dir.join(&n);
                let same = original.is_some_and(|o| std::fs::read(&p).is_ok_and(|b| b == o));
                serde_json::json!({ "name": n, "mode": mode(&p), "sameAsOriginal": same })
            })
            .collect(),
    )
}

fn compare_broken_files(tag: &str, want: &Value, dir: &Path, original: Option<&[u8]>, out: &mut Vec<String>) {
    let got = broken_files(dir, original);
    if want.get("brokenFiles") != Some(&got) {
        out.push(format!("{tag}: brokenFiles Node {} / Rust {got}", want.get("brokenFiles").unwrap_or(&Value::Null)));
    }
}

fn kind_name(k: Option<ParseErrorKind>) -> Value {
    match k {
        None => Value::Null,
        Some(k) => Value::String(
            match k {
                ParseErrorKind::Syntax => "syntax",
                ParseErrorKind::Root => "root",
                ParseErrorKind::Io => "io",
                ParseErrorKind::ProfileIo => "profile-io",
                ParseErrorKind::ProfileSyntax => "profile-syntax",
                ParseErrorKind::ProfileRoot => "profile-root",
                ParseErrorKind::ProfileId => "profile-id",
                ParseErrorKind::ProfileEmpty => "profile-empty",
                ParseErrorKind::ProfileSchema => "profile-schema",
            }
            .into(),
        ),
    }
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Semantischer Vergleich; Abweichungen als Pfade. `show` = Werte mit ausgeben (nie für Prod).
pub fn diff(path: &str, want: &Value, got: &Value, show: bool, out: &mut Vec<String>) {
    if EXCLUDED_SUBTREES.iter().any(|p| path == *p || path.starts_with(&format!("{p}."))) {
        return;
    }
    match (want, got) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, va) in a {
                let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                match b.get(k) {
                    Some(vb) => diff(&p, va, vb, show, out),
                    None => out.push(format!("{p}: fehlt in Rust (Node: {})", type_name(va))),
                }
            }
            for (k, vb) in b {
                if !a.contains_key(k) {
                    let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
                    out.push(format!("{p}: nur in Rust ({})", type_name(vb)));
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                out.push(format!("{path}: Länge Node {} / Rust {}", a.len(), b.len()));
            }
            for (i, (va, vb)) in a.iter().zip(b).enumerate() {
                diff(&format!("{path}[{i}]"), va, vb, show, out);
            }
        }
        (Value::Number(a), Value::Number(b)) => {
            if a.as_f64() != b.as_f64() {
                out.push(if show { format!("{path}: Node {a} / Rust {b}") } else { format!("{path}: Zahl weicht ab") });
            }
        }
        (a, b) if type_name(a) != type_name(b) => {
            out.push(format!("{path}: Typ Node {} / Rust {}", type_name(a), type_name(b)));
        }
        (a, b) => {
            if a != b {
                out.push(if show { format!("{path}: Node {a} / Rust {b}") } else { format!("{path}: {} weicht ab", type_name(a)) });
            }
        }
    }
}

fn scrub(s: &Option<String>, dir: &Path) -> Value {
    match s {
        None => Value::Null,
        Some(s) => Value::String(s.replace(&dir.display().to_string(), "<DIR>")),
    }
}

/// Vergleicht einen Rust-Ladevorgang mit dem Node-Schnappschuss.
pub fn compare_load(tag: &str, want: &Value, got: &LoadedConfig, dir: &Path, show: bool, out: &mut Vec<String>) {
    let mut d = Vec::new();
    for (key, val) in [
        ("exists", Value::Bool(got.exists)),
        ("valid", Value::Bool(got.valid)),
        ("needsSetup", Value::Bool(got.needs_setup)),
        ("broken", Value::Bool(got.broken)),
        ("parseErrorKind", kind_name(got.parse_error_kind)),
        ("hasManufacturerProfile", Value::Bool(got.manufacturer_profile.is_some())),
    ] {
        if want.get(key) != Some(&val) {
            d.push(format!("{key}: Node {:?} / Rust {val}", want.get(key)));
        }
    }
    let kind = want.get("parseErrorKind").and_then(Value::as_str);
    let pe = scrub(&got.parse_error, dir);
    match kind {
        Some("syntax") | Some("profile-syntax") => {
            if pe.is_null() {
                d.push("parseError: fehlt in Rust".into());
            }
            if kind == Some("profile-syntax") && !pe.as_str().unwrap_or("").starts_with("manufacturer profile error: ") {
                d.push("parseError: Präfix fehlt".into());
            }
        }
        _ => {
            if want.get("parseError") != Some(&pe) {
                d.push(format!("parseError: Node {:?} / Rust {pe}", want.get("parseError")));
            }
            let mpe = scrub(&got.manufacturer_profile_error, dir);
            if want.get("manufacturerProfileError") != Some(&mpe) {
                d.push(format!("manufacturerProfileError: Node {:?} / Rust {mpe}", want.get("manufacturerProfileError")));
            }
        }
    }
    let rel = rel_path(&got.manufacturer_profile_path, dir);
    if want.get("manufacturerProfilePath") != Some(&rel) {
        d.push(format!("manufacturerProfilePath: Node {:?} / Rust {rel}", want.get("manufacturerProfilePath")));
    }
    let copy = rel_path(&got.broken_copy_path, dir);
    if want.get("brokenCopyPath") != Some(&copy) {
        d.push(format!("brokenCopyPath: Node {:?} / Rust {copy}", want.get("brokenCopyPath")));
    }
    for (key, val) in
        [("rawConfig", &got.raw_config), ("persistedConfig", &got.persisted_config), ("effectiveConfig", &got.effective_config)]
    {
        let mut w = want.get(key).cloned().unwrap_or(Value::Null);
        if key != "rawConfig" {
            // Gewollt andere Vorgaben: nur wo der Kunde nichts eingetragen hat.
            for (group, field, n) in dvhub_config::data::RUST_DEFAULTS {
                if got.raw_config.get(*group).and_then(|g| g.get(*field)).is_none()
                    && let Some(v) = w.get_mut(*group).and_then(|g| g.get_mut(*field))
                {
                    *v = Value::from(*n);
                }
            }
        }
        diff(key, &w, val, show, &mut d);
    }
    let ww: Vec<String> = want
        .get("warnings")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|w| w.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    if ww != got.warnings {
        if show {
            d.push(format!("warnings:\n    Node {ww:#?}\n    Rust {:#?}", got.warnings));
        } else {
            let first = ww.iter().zip(&got.warnings).position(|(a, b)| a != b);
            d.push(format!("warnings: Node {} / Rust {} Einträge, erste Abweichung bei #{first:?}", ww.len(), got.warnings.len()));
        }
    }
    out.extend(d.into_iter().map(|x| format!("{tag}: {x}")));
}

/// `<key>.reload` (`save` oder `saveOverwrite`) mit aufgelösten "=load"-Verweisen (oracle.mjs spart gleiche
/// Teile ein).
fn resolve_reload_of(golden: &Value, key: &str) -> Value {
    let mut r = golden[key]["reload"].clone();
    if let Value::Object(m) = &mut r {
        for (k, v) in m.iter_mut() {
            if v.as_str() == Some("=load") {
                *v = golden["load"][k.as_str()].clone();
            }
        }
    }
    r
}

fn resolve_reload(golden: &Value) -> Value {
    resolve_reload_of(golden, "save")
}

fn copy_profiles(dest: &Path, spec: &Value) {
    let herst = dest.join("hersteller");
    std::fs::create_dir_all(&herst).expect("mkdir hersteller");
    let src = repo().join("testdata/hersteller");
    match spec {
        Value::String(s) if s == "all" => {
            for e in std::fs::read_dir(&src).expect("hersteller") {
                let p = e.expect("entry").path();
                if p.extension().is_some_and(|x| x == "json") {
                    std::fs::copy(&p, herst.join(p.file_name().expect("name"))).expect("copy");
                }
            }
        }
        Value::Array(names) => {
            for n in names.iter().filter_map(Value::as_str) {
                std::fs::copy(src.join(format!("{n}.json")), herst.join(format!("{n}.json"))).expect("copy");
            }
        }
        Value::Object(m) => {
            for (name, from) in m {
                let from = from.as_str().expect("profil-quelle");
                let p = match from.strip_prefix('@') {
                    Some(prof) => src.join(format!("{prof}.json")),
                    None => repo().join("testdata/config").join(from),
                };
                std::fs::copy(p, herst.join(format!("{name}.json"))).expect("copy");
            }
        }
        _ => panic!("profiles: {spec}"),
    }
}

fn fresh_dir(p: &Path) {
    let _ = std::fs::remove_dir_all(p);
    std::fs::create_dir_all(p).expect("mkdir");
}

#[cfg(unix)]
fn mode(p: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    format!("{:o}", std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777).unwrap_or(0))
}

#[cfg(not(unix))]
fn mode(_p: &Path) -> String {
    "600".into()
}

/// Ein Fall: laden, speichern, neu laden, gegen Golden. Gibt die Abweichungen zurück.
fn run_case(golden: &Value, work: &Path, saved_out: &Path) -> Vec<String> {
    let name = golden["case"].as_str().expect("case").to_string();
    let spec = &golden["spec"];
    let now = golden["nowMs"].as_i64().expect("nowMs");
    fresh_dir(work);
    let cfg = work.join("config.json");
    if spec["dir"].as_bool() == Some(true) {
        std::fs::create_dir_all(&cfg).expect("dir");
    } else if let Some(src) = spec["config"].as_str() {
        std::fs::copy(repo().join("testdata/config").join(src), &cfg).expect("fixture");
    }
    copy_profiles(work, &spec["profiles"]);
    let original = std::fs::read(&cfg).ok();
    let mut out = Vec::new();
    let res = load_config_file_at(&cfg, now);
    if let Some(msg) = golden["throws"].as_str() {
        match res {
            Err(e) if e.0 == msg => {}
            Err(e) => out.push(format!("{name}: throws Node {msg:?} / Rust {:?}", e.0)),
            Ok(_) => out.push(format!("{name}: Node wirft {msg:?}, Rust nicht")),
        }
        return out;
    }
    let loaded = match res {
        Ok(l) => l,
        Err(e) => return vec![format!("{name}: Rust wirft {:?}, Node nicht", e.0)],
    };
    compare_load(&format!("{name} load"), &golden["load"], &loaded, work, true, &mut out);
    compare_broken_files(&format!("{name} load"), &golden["load"], work, original.as_deref(), &mut out);

    let saved = save_config_file_at(&cfg, &loaded.raw_config, now);
    let text = check_save(&name, golden, "save", saved, &cfg, work, original.as_deref(), &mut out);
    // C3: Node verweigert das Speichern über eine kaputte config.json (CONFIG_BROKEN); mit overwriteBroken
    // geht es, sobald der Stand gesichert ist.
    if golden.get("saveOverwrite").is_some_and(Value::is_object) {
        let again = save_config_file_with(&cfg, &loaded.raw_config, now, SaveOptions { overwrite_broken: true, ..Default::default() });
        check_save(&name, golden, "saveOverwrite", again, &cfg, work, original.as_deref(), &mut out);
    }
    let Some(text) = text else { return out };

    // Rust-Ausgabe für den Node-Gegencheck ablegen (check-rust-saved.mjs).
    let dest = saved_out.join(&name);
    fresh_dir(&dest);
    std::fs::write(dest.join("config.json"), &text).expect("write saved");
    copy_profiles(&dest, &spec["profiles"]);
    out
}

/// Ein Speicherlauf gegen `golden[key]` (`save` bzw. `saveOverwrite`). Gibt den geschriebenen Text zurück,
/// wenn Node und Rust gespeichert haben.
#[allow(clippy::too_many_arguments)]
fn check_save(
    name: &str,
    golden: &Value,
    key: &str,
    saved: Result<LoadedConfig, SaveError>,
    cfg: &Path,
    work: &Path,
    original: Option<&[u8]>,
    out: &mut Vec<String>,
) -> Option<String> {
    let save = &golden[key];
    let tag = format!("{name} {key}");
    if let Some(msg) = save["throws"].as_str() {
        // Node-Meldung wörtlich (sie nennt nur den Dateinamen der Sicherung, kein Verzeichnis).
        match &saved {
            Ok(_) => out.push(format!("{tag}: Node wirft {msg:?}, Rust nicht")),
            Err(e) if e.to_string() != msg => out.push(format!("{tag}: wirft Node {msg:?} / Rust {:?}", e.to_string())),
            Err(e) => {
                let (code, copy) = match e {
                    SaveError::ConfigBroken { broken_copy_path, .. } => (Value::from("CONFIG_BROKEN"), rel_path(broken_copy_path, work)),
                    _ => (Value::Null, Value::Null),
                };
                if save["code"] != code || save["brokenCopyPath"] != copy {
                    out.push(format!("{tag}: code/brokenCopyPath Node {}/{} / Rust {code}/{copy}", save["code"], save["brokenCopyPath"]));
                }
            }
        }
        compare_broken_files(&tag, save, work, original, out);
        return None;
    }
    let reloaded = match saved {
        Ok(r) => r,
        Err(e) => {
            out.push(format!("{tag}: Rust-Speichern scheitert: {e}"));
            return None;
        }
    };
    let text = std::fs::read_to_string(cfg).unwrap_or_default();
    if Some(text.as_str()) != save["text"].as_str() {
        let want = save["text"].as_str().unwrap_or("");
        let line = want.lines().zip(text.lines()).position(|(a, b)| a != b);
        out.push(format!(
            "{tag}: gespeicherter Text weicht ab (Node {} / Rust {} Bytes, erste andere Zeile {:?}: {:?} / {:?})",
            want.len(),
            text.len(),
            line.map(|l| l + 1),
            line.and_then(|l| want.lines().nth(l)),
            line.and_then(|l| text.lines().nth(l)),
        ));
    }
    #[cfg(unix)]
    if save["mode"].as_str() != Some(mode(cfg).as_str()) {
        out.push(format!("{tag}: Modus Node {} / Rust {}", save["mode"], mode(cfg)));
    }
    let mut backups: Vec<String> = std::fs::read_dir(work)
        .expect("read work")
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("config.backup-"))
        .collect();
    backups.sort();
    let wb: Vec<String> =
        save["backups"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    if wb != backups {
        out.push(format!("{tag}: Backups Node {wb:?} / Rust {backups:?}"));
    }
    compare_broken_files(&tag, save, work, original, out);
    compare_load(&format!("{name} {key}.reload"), &resolve_reload_of(golden, key), &reloaded, work, true, out);
    Some(text)
}

/// Pfad relativ zum Arbeitsverzeichnis wie im Orakel (`path.relative`), `null` für `None`.
fn rel_path(p: &Option<PathBuf>, dir: &Path) -> Value {
    match p {
        None => Value::Null,
        Some(p) => Value::String(p.strip_prefix(dir).map(|p| p.display().to_string()).unwrap_or_else(|_| p.display().to_string())),
    }
}

fn goldens() -> Vec<(PathBuf, Value)> {
    let dir = repo().join("testdata/config/golden");
    let mut v: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("testdata/config/golden")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    v.sort();
    v.into_iter()
        .map(|p| {
            let g: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("read golden")).expect("golden json");
            (p, g)
        })
        .collect()
}

#[test]
fn alle_faelle_wie_node() {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    // Alte Ausgaben weg: ein Fall, dessen Speichern jetzt (wie in Node) scheitert, ließe sonst eine veraltete
    // rust-saved/<fall>/config.json für check-rust-saved.mjs liegen.
    let _ = std::fs::remove_dir_all(tmp.join("rust-saved"));
    let all = goldens();
    assert!(all.len() >= 80, "zu wenige Golden-Dateien: {}", all.len());
    let mut gaps = known_gaps();
    gaps.extend(deviations());
    let names: Vec<&str> = all.iter().map(|(_, g)| g["case"].as_str().expect("case")).collect();
    let mut failures: Vec<String> = gaps
        .keys()
        .filter(|k| !names.contains(&k.as_str()))
        .map(|k| format!("known-gaps.json: Fall {k} gibt es nicht (Eintrag entfernen)"))
        .collect();
    let (mut ok, mut gap) = (0, 0);
    for (_, g) in &all {
        let name = g["case"].as_str().expect("case");
        let d = run_case(g, &tmp.join("golden-work").join(name), &tmp.join("rust-saved"));
        match (gaps.get(name), d.is_empty()) {
            (None, true) => ok += 1,
            (None, false) => failures.extend(d),
            (Some(why), true) => {
                failures.push(format!("{name}: jetzt gleich wie Node – Lücke „{why}“ ist zu, Eintrag aus known-gaps.json entfernen"))
            }
            (Some(why), false) => {
                gap += 1;
                eprintln!("bekannte Lücke {name} ({why}): {} Abweichungen, erste: {}", d.len(), d[0]);
            }
        }
    }
    eprintln!("dvhub-config golden: {ok}/{} Fälle gleich wie Node, {gap} bekannte Lücken", all.len());
    assert!(failures.is_empty(), "{} Abweichungen:\n{}", failures.len(), failures.join("\n"));
}

/// Was geladen wurde, lässt sich auch speichern: sonst sperrte ein alter Wert jedes spätere Speichern.
#[test]
fn geladener_stand_ist_immer_speicherbar() {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("speicherbar");
    for (_, g) in goldens() {
        let Some(text) = g["save"]["text"].as_str() else { continue };
        let (name, now) = (g["case"].as_str().expect("case"), g["nowMs"].as_i64().expect("now"));
        let eingabe = g["spec"]["config"].as_str().and_then(|src| std::fs::read(repo().join("testdata/config").join(src)).ok());
        for (art, bytes) in [("eingabe", eingabe), ("gespeichert", Some(text.as_bytes().to_vec()))] {
            let Some(bytes) = bytes else { continue };
            let dir = tmp.join(name);
            fresh_dir(&dir);
            copy_profiles(&dir, &g["spec"]["profiles"]);
            let cfg = dir.join("config.json");
            std::fs::write(&cfg, bytes).expect("write");
            let l = load_config_file_at(&cfg, now).expect("load");
            let v = dvhub_config::load::save_violations(&l.raw_config, now).expect("prüfen");
            assert!(v.is_empty(), "{name} ({art}): {v:?}");
        }
    }
}

/// Speichern → Laden → Speichern ist in Rust stabil, wo Node es auch ist (Node selbst ist es
/// bei zwei Fällen nicht, siehe Bericht: NaN-Zeitstempel in Zeitplanregeln, smallMarketAutomation
/// als Nicht-Objekt). Fälle mit bekannter Lücke zählen erst, wenn sie geschlossen ist.
#[test]
fn rundlauf_stabil() {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("roundtrip");
    let gaps = known_gaps();
    for (_, g) in goldens() {
        let Some(text) = g["save"]["text"].as_str() else {
            continue;
        };
        let name = g["case"].as_str().expect("case");
        if gaps.contains_key(name) {
            continue;
        }
        let node_stable = resolve_reload(&g)["rawConfig"] == g["load"]["rawConfig"];
        let dir = tmp.join(name);
        fresh_dir(&dir);
        copy_profiles(&dir, &g["spec"]["profiles"]);
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, text).expect("write");
        let now = g["nowMs"].as_i64().expect("now");
        let a = load_config_file_at(&cfg, now).expect("load");
        let b = save_config_file_at(&cfg, &a.raw_config, now).expect("save");
        let text2 = std::fs::read_to_string(&cfg).expect("read");
        if node_stable {
            assert_eq!(text2, text, "{name}: zweites Speichern ändert den Text");
        }
        let mut d = Vec::new();
        diff("rawConfig", &a.raw_config, &b.raw_config, true, &mut d);
        assert!(d.is_empty() || !node_stable, "{name}: {d:?}");
    }
}

/// Unbekannte Schlüssel überleben Laden und sparsames Speichern (Rückweg auf 1.0.x).
#[test]
fn unbekannte_schluessel_bleiben() {
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("unknown-keys");
    fresh_dir(&tmp);
    copy_profiles(&tmp, &Value::String("all".into()));
    let cfg = tmp.join("config.json");
    std::fs::write(&cfg, r#"{"zukunft":{"a":[1,{"b":null}]},"victron":{"host":"h","neu":true},"schedule":{"x":1}}"#).expect("w");
    let l = load_config_file_at(&cfg, 0).expect("load");
    save_config_file_at(&cfg, &l.raw_config, 0).expect("save");
    let back: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).expect("r")).expect("json");
    assert_eq!(back["zukunft"], serde_json::json!({"a":[1,{"b":null}]}));
    assert_eq!(back["victron"]["neu"], Value::Bool(true));
    assert_eq!(back["schedule"]["x"], 1);
}

/// Prod-Config (local/, gitignored): nur Pfade und Typen ausgeben, nie Werte.
#[test]
fn prod_config_wie_node() {
    let local = repo().join("local");
    let cfg_src = local.join("prod-config.json");
    if !cfg_src.exists() {
        eprintln!("prod_config_wie_node: local/prod-config.json fehlt – übersprungen");
        return;
    }
    let golden_path = local.join("golden/prod-config.golden.json");
    assert!(
        golden_path.exists(),
        "Prod-Golden fehlt: node tools/node-oracle/oracle.mjs --single local/prod-config.json --out local/golden/prod-config.golden.json --manufacturer victron"
    );
    let g: Value = serde_json::from_str(&std::fs::read_to_string(&golden_path).expect("read")).expect("json");
    let now = g["nowMs"].as_i64().expect("nowMs");
    let work = local.join("work/prod");
    fresh_dir(&work);
    copy_profiles(&work, &serde_json::json!(["victron"]));
    let cfg = work.join("config.json");
    std::fs::copy(&cfg_src, &cfg).expect("copy prod");
    let mut out = Vec::new();
    let loaded = load_config_file_at(&cfg, now).expect("prod laden");
    compare_load("prod load", &g["load"], &loaded, &work, false, &mut out);
    let reloaded = save_config_file_at(&cfg, &loaded.raw_config, now).expect("prod speichern");
    let text = std::fs::read_to_string(&cfg).expect("read");
    if Some(text.as_str()) != g["save"]["text"].as_str() {
        out.push(format!(
            "prod: gespeicherter Text weicht ab (Node {} / Rust {} Bytes)",
            g["save"]["text"].as_str().map_or(0, str::len),
            text.len()
        ));
    }
    compare_load("prod reload", &resolve_reload(&g), &reloaded, &work, false, &mut out);
    // Rust-Ausgabe für check-rust-saved.mjs, bleibt unter local/
    let dest = local.join("rust-saved/prod-config");
    fresh_dir(&dest);
    std::fs::write(dest.join("config.json"), &text).expect("write");
    copy_profiles(&dest, &serde_json::json!(["victron"]));
    let _ = std::fs::remove_dir_all(&work);
    assert!(out.is_empty(), "Prod weicht ab (nur Pfade/Typen):\n{}", out.join("\n"));
}
