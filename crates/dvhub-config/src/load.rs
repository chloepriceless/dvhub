//! `loadConfigFile` / `saveConfigFile` (config-model.js:7239 / :7328 @ feat/vcl-tor 8c0f34ea).
//!
//! Laden ist wie in Node **fail-open für die Anzeige, fail-closed für das Schreiben**: eine kaputte
//! oder nicht-objektige config.json gibt Vorgaben (`valid = false`, `broken`), ein fehlendes, kaputtes
//! oder leeres Herstellerprofil bzw. eine ungültige Hersteller-ID ebenfalls `valid = false`. Dann steht
//! in der effektiven Config `writeSafety {ok:false, reason, manufacturer}` (C2) – typisiert über
//! [`crate::effective::EffectiveConfig::write_safety`]. Ein anderer Hersteller als `victron` behält in
//! diesem Fall **keine** Victron-Werkskarte (`withoutVictronRegisterMap`, E1/E2, VCL R-T2.1).
//! Speichern schreibt nur das sparse `raw_config` (unbekannte Schlüssel bleiben), atomar über
//! `<pfad>.tmp` + rename mit Modus 0600 und legt vorher ein Backup
//! `config.backup-YYYY-MM-DDTHH-MM-SS.json` an (10 behalten).

use crate::EffectiveConfig;
use crate::js;
use crate::jspath;
use crate::normalize::{self, Normalized};
use crate::profile::ManufacturerProfile;
use crate::profile_keys::ProfileReport;
use crate::sanitize::{self, NodeThrow};
use crate::violation::Violation;
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};

/// Welcher Fehler zu `valid = false` führte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseErrorKind {
    /// config.json ist kein gültiges JSON (Meldungstext weicht von V8 ab).
    Syntax,
    /// Wurzel ist kein Objekt (`config root must be an object`).
    Root,
    /// config.json nicht lesbar (z. B. Verzeichnis).
    Io,
    /// Herstellerprofil nicht lesbar (z. B. fehlt).
    ProfileIo,
    /// Herstellerprofil kein gültiges JSON.
    ProfileSyntax,
    /// Herstellerprofil-Wurzel kein Objekt.
    ProfileRoot,
    /// `manufacturer` ist keine gültige Profil-ID (`manufacturer is not a valid profile id`, E1).
    ProfileId,
    /// Herstellerprofil-Datei leer bzw. nur Leerraum (`manufacturer profile is empty`, C12).
    ProfileEmpty,
    /// Nur Rust: Profil verletzt die Positivliste (unbekannter Schlüssel, falscher Typ, unbekannter Wert) oder
    /// die Sicherheitsprüfung ([`crate::ManufacturerProfile::validate`]). Node lädt so ein Profil; Rust
    /// behandelt es wie ein kaputtes (VCL v6 §0.4, D.1 R-T2).
    ProfileSchema,
}

/// Ergebnis von `loadConfigFile`.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub path: PathBuf,
    pub exists: bool,
    pub valid: bool,
    pub parse_error: Option<String>,
    pub parse_error_kind: Option<ParseErrorKind>,
    pub needs_setup: bool,
    /// config.json existiert, ist aber nicht lesbar, kein JSON oder kein Objekt (Node `broken`). Dann gelten
    /// Vorgaben, und Speichern braucht `overwrite_broken` (C3).
    pub broken: bool,
    /// Gesicherter kaputter Stand `config.json.broken-<Zeit>` (0600), `None` wenn nichts zu sichern war
    /// oder die Sicherung scheiterte.
    pub broken_copy_path: Option<PathBuf>,
    /// Wirksame Hersteller-ID (`persisted.manufacturer || 'victron'`); nie still `victron` für eine andere ID.
    pub manufacturer: String,
    /// Sparse wie gespeichert (nach Migrationen, Feld-Pass, Sanierern, ohne Herstellerpfade).
    pub raw_config: Value,
    /// Vorgaben + `raw_config` (`deepMerge`) + Nachzieh-Regeln.
    pub persisted_config: Value,
    /// Nach Herstellerprofil und `applyVictronDefaults`.
    pub effective_config: Value,
    pub warnings: Vec<String>,
    /// Nur Rust: ungültige Werte in der Datei, beim Laden ersetzt oder auf die Vorgabe gesetzt.
    pub violations: Vec<Violation>,
    pub manufacturer_profile: Option<Value>,
    /// `None`, wenn die ID kein gültiges Profil-Muster ist (dann wird keine Datei geöffnet).
    pub manufacturer_profile_path: Option<PathBuf>,
    pub manufacturer_profile_error: Option<String>,
    /// Nur Rust: Ergebnis der Positivliste für das geladene Profil (Kommentar-Schlüssel, Merkmale, deren
    /// Lese-/Schreib-Semantik Rust noch fehlt). `None`, wenn kein Profil geladen wurde.
    pub profile_report: Option<ProfileReport>,
}

impl LoadedConfig {
    /// Typisierte Sicht auf die effektive Config.
    pub fn effective(&self) -> EffectiveConfig {
        EffectiveConfig::new(self.effective_config.clone())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("config speichern: {0}")]
    Io(#[from] io::Error),
    /// Node würfe beim Normalisieren (z. B. `schedule: 5`); nichts wurde geschrieben.
    #[error("config normalisieren: {0}")]
    Throw(#[from] NodeThrow),
    /// Node `CONFIG_BROKEN` (C3): die vorhandene config.json ist kaputt. Nicht überschrieben – ohne
    /// `overwrite_broken` nie, mit nur, wenn der Stand gesichert werden konnte. Meldung wörtlich wie Node.
    #[error("{message}")]
    ConfigBroken { message: String, broken_copy_path: Option<PathBuf> },
    /// Nur Rust (A21): ungültige Werte. Nichts wurde geschrieben, die bisherige Einstellung bleibt.
    #[error("Ungültige Werte, nichts gespeichert: {}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    InvalidValues(Vec<Violation>),
}

/// Optionen für [`save_config_file_with`] (Node `saveConfigFile(path, raw, { overwriteBroken })`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SaveOptions {
    /// Über eine kaputte config.json schreiben – nur nach ausdrücklicher Bestätigung, und nur wenn ihr
    /// Stand vorher gesichert wurde.
    pub overwrite_broken: bool,
    /// Schutzgrenzen, deren Ersatzwert der Kunde ausdrücklich übernimmt.
    pub confirmed: Confirmed,
}

/// Wessen Ersatzwerte ([`Violation::protected`]) beim Speichern zum Kundenwert werden. Ein geänderter Wert gilt immer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmed {
    /// Nur diese Pfade; bei allen anderen bleiben gespeicherter Wert, Ersatzwert und Hinweis bestehen.
    Fields(Vec<String>),
    /// Der ganze Stand (Import).
    All,
}

impl Default for Confirmed {
    fn default() -> Self {
        Self::Fields(Vec::new())
    }
}

/// Aktuelle Zeit in ms seit 1970 (für Akku-Ausbaustufen und Backup-Namen).
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Node-Fehlermeldung für einen Dateizugriff (`ENOENT: no such file or directory, open '<p>'`).
fn node_io_message(e: &io::Error, path: &Path) -> String {
    let p = path.display();
    match e.kind() {
        io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{p}'"),
        io::ErrorKind::PermissionDenied => format!("EACCES: permission denied, open '{p}'"),
        io::ErrorKind::IsADirectory => "EISDIR: illegal operation on a directory, read".to_string(),
        _ => format!("{e}, open '{p}'"),
    }
}

/// Wie `JSON.parse` für eine Datei: Zahlen als JS-Doubles. BOM bleibt Fehler (wie Node).
pub fn parse_json_text(text: &str) -> Result<Value, serde_json::Error> {
    // Node schreibt nach `slice(0, n)` mitunter ein halbes Ersatzpaar (`\ud83d`) und liest es wieder
    // ein; serde_json lehnt es ab. Einzelne Surrogate werden zu U+FFFD, statt die ganze Config zu
    // verwerfen (Rust-Strings können kein einzelnes Surrogat halten).
    let fixed;
    let text = if text.contains("\\u") {
        fixed = replace_lone_surrogates(text);
        fixed.as_str()
    } else {
        text
    };
    let mut v: Value = serde_json::from_str(text)?;
    js::normalize_numbers(&mut v);
    Ok(v)
}

/// Einzelne `\uD800`–`\uDFFF`-Escapes (ohne passenden Partner) durch `\uFFFD` ersetzen.
/// Nur innerhalb von JSON-Strings; ein Backslash-Escape `\\` wird übersprungen.
pub fn replace_lone_surrogates(text: &str) -> String {
    let b = text.as_bytes();
    let hex4 = |i: usize| -> Option<u16> { text.get(i..i + 4).and_then(|h| u16::from_str_radix(h, 16).ok()) };
    // Nur `\u` klein: `\U` ist in JSON ungültig und muss ein Syntaxfehler bleiben wie in Node.
    let is_u = |i: usize| b.get(i) == Some(&b'\\') && b.get(i + 1) == Some(&b'u');
    let mut out = String::with_capacity(text.len());
    let (mut i, mut in_str, mut last) = (0usize, false, 0usize);
    while i < b.len() {
        let c = b[i];
        if !in_str {
            if c == b'"' {
                in_str = true;
            }
            i += 1;
            continue;
        }
        if c == b'"' {
            in_str = false;
            i += 1;
            continue;
        }
        if c != b'\\' {
            i += 1;
            continue;
        }
        if !is_u(i) {
            i += 2; // anderes Escape (auch \\)
            continue;
        }
        let Some(u) = hex4(i + 2) else {
            i += 2;
            continue;
        };
        if (0xD800..=0xDBFF).contains(&u) {
            let paired = is_u(i + 6) && hex4(i + 8).is_some_and(|l| (0xDC00..=0xDFFF).contains(&l));
            if paired {
                i += 12;
                continue;
            }
        } else if !(0xDC00..=0xDFFF).contains(&u) {
            i += 6;
            continue;
        }
        out.push_str(&text[last..i]);
        out.push_str("\\ufffd");
        i += 6;
        last = i;
    }
    out.push_str(&text[last..]);
    out
}

fn read_text(path: &Path) -> io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// `loadManufacturerProfile(profilePath)`. Eine leere Datei ist kein Profil (C12): früher galt sie als
/// gültiges `{}`, `writeSafety` blieb aus und die Victron-Werkskarte am fremden Gerät wirksam.
fn load_manufacturer_profile(path: &Path) -> Result<Value, (String, ParseErrorKind)> {
    let text = read_text(path).map_err(|e| (node_io_message(&e, path), ParseErrorKind::ProfileIo))?;
    if js::trim(&text).is_empty() {
        return Err(("manufacturer profile is empty".into(), ParseErrorKind::ProfileEmpty));
    }
    let parsed = parse_json_text(&text).map_err(|e| (e.to_string(), ParseErrorKind::ProfileSyntax))?;
    if !parsed.is_object() {
        return Err(("manufacturer profile root must be an object".into(), ParseErrorKind::ProfileRoot));
    }
    Ok(with_newer_keys(parsed))
}

/// Profilteile, die nur diese und neuere Versionen kennen (Block `x-ab-1.1.2`), über das übrige Profil legen. Ältere
/// Versionen übergehen `x-`-Schlüssel: Bleibt nach einem Rückweg das neue Profil liegen, verhalten sie sich wie mit ihrem
/// eigenen.
fn with_newer_keys(mut v: Value) -> Value {
    match v.as_object_mut().and_then(|m| m.remove("x-ab-1.1.2")) {
        Some(newer @ Value::Object(_)) => normalize::deep_merge(&v, &newer),
        _ => v,
    }
}

/// `isManufacturerId(value)`: `/^[a-z0-9][a-z0-9_-]{0,63}$/` (E1). Hält Pfadtrenner, Großbuchstaben und
/// Punktdateien aus dem Profilpfad.
pub fn is_manufacturer_id(s: &str) -> bool {
    let b = s.as_bytes();
    let head = |c: &u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    b.first().is_some_and(head) && b.len() <= 64 && b[1..].iter().all(|c| head(c) || *c == b'_' || *c == b'-')
}

/// `path.join(path.dirname(configPath), 'hersteller', `${manufacturer}.json`)`. Nur für gültige IDs
/// ([`is_manufacturer_id`]) aufrufen.
pub fn manufacturer_profile_path(config_path: &Path, manufacturer: &str) -> PathBuf {
    config_path.parent().unwrap_or(Path::new("")).join("hersteller").join(format!("{manufacturer}.json"))
}

/// `loadConfigFile(path)` mit der Systemuhr.
pub fn load_config_file(path: impl AsRef<Path>) -> Result<LoadedConfig, NodeThrow> {
    load_config_file_at(path, now_ms())
}

/// `loadConfigFile(path)` mit fester Uhr (`now_ms` ersetzt `new Date()`).
pub fn load_config_file_at(path: impl AsRef<Path>, now_ms: i64) -> Result<LoadedConfig, NodeThrow> {
    let path = path.as_ref();
    let exists = path.exists();
    let mut parsed = Value::Object(serde_json::Map::new());
    let mut valid = true;
    let mut parse_error = None;
    let mut kind = None;
    if exists {
        match read_config_text(path) {
            Ok(v) => parsed = v,
            Err((msg, k)) => {
                valid = false;
                parse_error = Some(msg);
                kind = Some(k);
            }
        }
    }
    let broken = !valid;
    let broken_copy_path = if broken { preserve_broken_config(path, now_ms) } else { None };
    sanitize::scrub_stored_placeholders(&mut parsed);
    let Normalized { raw_config, persisted_config, effective_config, warnings, violations } =
        normalize::normalize_config_input(&parsed, now_ms)?;
    let m = persisted_config.get("manufacturer");
    let manufacturer = if js::truthy(m) { js::to_js_string(m) } else { "victron".to_string() };
    // Keine gültige ID (Pfadtrenner o. Ä.): kein Dateizugriff außerhalb von hersteller/, Zustand „Profil fehlt".
    let profile_path = is_manufacturer_id(&manufacturer).then(|| manufacturer_profile_path(path, &manufacturer));
    let mut effective = effective_config;
    let mut manufacturer_profile = None;
    let mut manufacturer_profile_error = None;
    let mut profile_report = None;
    let loaded = match &profile_path {
        None => Err(("manufacturer is not a valid profile id".to_string(), ParseErrorKind::ProfileId)),
        Some(p) => load_manufacturer_profile(p).and_then(|v| check_loaded_profile(&v).map(|r| (v, r))),
    };
    match loaded {
        Ok((profile, report)) => {
            effective = normalize::apply_manufacturer_profile(&persisted_config, &profile, now_ms);
            manufacturer_profile = Some(profile);
            profile_report = Some(report);
        }
        Err((msg, k)) => {
            valid = false;
            if parse_error.is_none() {
                parse_error = Some(format!("manufacturer profile error: {msg}"));
                kind = Some(k);
            }
            manufacturer_profile_error = Some(msg);
            // R-T2.1: für einen anderen Hersteller bleibt die Victron-Werkskarte nicht stehen. Victron selbst
            // behält sie (Lesen geht weiter), das Schreiben sperrt writeSafety unten.
            if manufacturer != "victron" {
                effective = normalize::without_victron_register_map(&effective);
            }
        }
    }
    // C2: ungültige Config → Schreibsperre an der wirksamen Config (Node: nur bei valid:false gesetzt).
    if !valid && let Value::Object(e) = &mut effective {
        let reason = if broken {
            "config_broken"
        } else if manufacturer_profile_error.is_some() {
            "manufacturer_profile_error"
        } else {
            "config_invalid"
        };
        e.insert("writeSafety".into(), serde_json::json!({ "ok": false, "reason": reason, "manufacturer": manufacturer }));
    }
    let needs_setup = !exists || !valid || persisted_config.get("setupCompleted") == Some(&Value::Bool(false));
    Ok(LoadedConfig {
        path: path.to_path_buf(),
        exists,
        valid,
        parse_error,
        parse_error_kind: kind,
        needs_setup,
        broken,
        broken_copy_path,
        manufacturer,
        raw_config,
        persisted_config,
        effective_config: effective,
        warnings,
        violations,
        manufacturer_profile,
        manufacturer_profile_path: profile_path,
        manufacturer_profile_error,
        profile_report,
    })
}

/// Nur Rust: Positivliste und Sicherheitsprüfung für ein geladenes Profil. Ein Verstoß zählt wie ein kaputtes
/// Profil (ungültig, `writeSafety` gesperrt, für Nicht-Victron keine Werkskarte) – kein stilles Übergehen.
fn check_loaded_profile(v: &Value) -> Result<ProfileReport, (String, ParseErrorKind)> {
    ManufacturerProfile::parse_checked("", v)
        .map(|(_, report)| report)
        .map_err(|e| (format!("manufacturer profile invalid: {}", e.detail()), ParseErrorKind::ProfileSchema))
}

/// Nur Rust: warum ein Herstellerprofil nicht ladbar wäre (fehlt, kein JSON, Positivliste); `None` = ladbar.
pub fn profile_load_error(path: impl AsRef<Path>) -> Option<String> {
    load_manufacturer_profile(path.as_ref()).and_then(|v| check_loaded_profile(&v).map(|_| ())).err().map(|(msg, _)| msg)
}

/// `isConfigFileBroken(configPath)`: Datei existiert, ist aber kaputt (Speichern braucht dann eine Bestätigung).
pub fn is_config_file_broken(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    path.exists() && read_config_text(path).is_err()
}

/// `preserveBrokenConfig(configPath)` (config-model.js:7213 @ 8c0f34ea): sichert eine kaputte config.json als
/// `<name>.broken-<Zeit>` mit Modus 0600. Liegt derselbe Inhalt schon gesichert da, keine zweite Kopie.
/// `None`, wenn nichts gesichert werden konnte (z. B. config.json ist ein Verzeichnis).
pub fn preserve_broken_config(path: &Path, now_ms: i64) -> Option<PathBuf> {
    let content = std::fs::read(path).ok()?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let prefix = format!("{}.broken-", path.file_name()?.to_string_lossy());
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut names: Vec<String> =
            entries.filter_map(|e| e.ok()?.file_name().into_string().ok()).filter(|n| n.starts_with(&prefix)).collect();
        // JS sort(): UTF-16-Reihenfolge; die Namen sind ASCII.
        names.sort();
        for name in names {
            let p = dir.join(&name);
            if std::fs::read(&p).is_ok_and(|b| b == content) {
                return Some(p);
            }
        }
    }
    let stamp = backup_timestamp(now_ms);
    for i in 0..100 {
        let suffix = if i == 0 { String::new() } else { format!("-{i}") };
        let target = dir.join(format!("{prefix}{stamp}{suffix}"));
        match write_exclusive_600(&target, &content) {
            Ok(()) => {
                let _ = set_mode_600(&target);
                return Some(target);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// `fs.writeFileSync(p, content, { flag: 'wx', mode: 0o600 })`: nur neu anlegen, nie überschreiben.
fn write_exclusive_600(p: &Path, content: &[u8]) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(p)?;
        f.write_all(content)?;
        f.sync_all()
    })
}

/// `readConfigText(configPath)`: Inhalt als Objekt; leer bzw. nur Leerraum = `{}`. Fehler = kaputt.
fn read_config_text(path: &Path) -> Result<Value, (String, ParseErrorKind)> {
    let text = read_text(path).map_err(|e| (node_io_message(&e, path), ParseErrorKind::Io))?;
    // Eine vorhandene, aber leere Datei ist der Rest eines abgebrochenen Schreibens, keine neue Anlage (T9-5; Node: `{}`).
    if js::trim(text.trim_start_matches('\u{feff}')).is_empty() {
        return Err(("config.json is empty".to_string(), ParseErrorKind::Syntax));
    }
    match parse_json_text(&text) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(_) => Err(("config root must be an object".to_string(), ParseErrorKind::Root)),
        Err(e) => Err((e.to_string(), ParseErrorKind::Syntax)),
    }
}

/// Der Stand, der beim Speichern von `raw` tatsächlich in `config.json` landet (Platzhalter bereinigt, normalisiert,
/// `coerceBoolean` auf Schalter). Für Prüfungen vor dem Speichern: Freigaben gegen diesen Stand prüfen, nicht gegen die
/// rohe Eingabe (`"true"`/`1` werden beim Speichern zu `true`).
pub fn normalized_raw_for_save(raw: &Value, now_ms: i64) -> Result<Value, NodeThrow> {
    let mut input = if raw.is_null() { Value::Object(serde_json::Map::new()) } else { raw.clone() };
    sanitize::scrub_stored_placeholders(&mut input);
    Ok(normalize::normalize_config_input(&input, now_ms)?.raw_config)
}

/// Ungültige Werte, an denen das Speichern von `raw` scheitern würde (leer = speicherbar). Umstiege alter Schreibweisen
/// und geleerte Felder zählen nicht.
pub fn save_violations(raw: &Value, now_ms: i64) -> Result<Vec<Violation>, NodeThrow> {
    let mut input = if raw.is_null() { Value::Object(serde_json::Map::new()) } else { raw.clone() };
    sanitize::scrub_stored_placeholders(&mut input);
    let mut out = sanitize::sanitize_raw_config(&input, now_ms)?.violations;
    out.extend(sanitize::boolean_violations(&input));
    Ok(out)
}

/// Steht im neuen Stand noch der Ersatzwert einer Schutzgrenze, den der Kunde nie bestätigt hat, wird wieder der
/// gespeicherte (ungültige) Wert geschrieben: Ersatzwert und Hinweis gelten dann nach jedem Laden weiter, statt still zum
/// Kundenwert zu werden.
fn keep_unconfirmed(path: &Path, next: &mut Value, now_ms: i64, confirmed: &[String]) -> Result<(), NodeThrow> {
    let Ok(mut stored) = read_config_text(path) else { return Ok(()) };
    sanitize::scrub_stored_placeholders(&mut stored);
    let clean = sanitize::sanitize_raw_config(&stored, now_ms)?;
    let Some(m) = next.as_object_mut() else { return Ok(()) };
    // Ein bestätigtes Feld erledigt auch den Befund seines Abschnitts (falscher Typ).
    let under = |c: &str, p: &str| c.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with('.'));
    for v in clean.violations.iter().filter(|v| v.protected && !confirmed.iter().any(|c| under(c, &v.path))) {
        let unchanged = jspath::get(&Value::Object(m.clone()), &v.path) == jspath::get(&clean.raw, &v.path);
        if unchanged && let Some(old) = jspath::get(&stored, &v.path) {
            jspath::set(m, &v.path, old.clone());
        }
    }
    Ok(())
}

const CONFIG_BACKUP_RETENTION: usize = 10;

/// `new Date(now).toISOString().replace(/[:.]/g, '-').slice(0, 19)`.
pub fn backup_timestamp(now_ms: i64) -> String {
    let days = now_ms.div_euclid(86_400_000);
    let ms = now_ms.rem_euclid(86_400_000);
    let (y, m, d) = civil(days);
    let (h, mi, s) = (ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60);
    format!("{y:04}-{m:02}-{d:02}T{h:02}-{mi:02}-{s:02}")
}

fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn make_backup(path: &Path, now_ms: i64) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        let dir = path.parent().unwrap_or(Path::new("."));
        let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
        let backup = dir.join(format!("config.backup-{}.json", backup_timestamp(now_ms)));
        std::fs::copy(path, &backup)?;
        let _ = set_mode_600(&backup);
        let mut names: Vec<String> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("config.backup-"))
            .collect();
        // JS sort(): UTF-16-Reihenfolge; die Namen sind ASCII.
        names.sort();
        names.reverse();
        for old in names.iter().skip(CONFIG_BACKUP_RETENTION) {
            let _ = std::fs::remove_file(dir.join(old));
        }
        Ok(())
    })
}

#[cfg(unix)]
fn set_mode_600(p: &Path) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600))
    })
}

#[cfg(not(unix))]
fn set_mode_600(_p: &Path) -> io::Result<()> {
    Ok(())
}

fn write_new_600(p: &Path, text: &str) -> io::Result<()> {
    dvhub_types::disk::blocking(|| {
        use std::io::Write;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(p)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })
}

/// Christin 17.12.2026: In abgeschlossenen Jahren ändert sich nichts mehr. Ein Preiszeitraum, der vor dem 1. Januar
/// des laufenden Jahres endete und schon bisher die Zeitbänder des Standard-Tarifs übernahm (kein eigenes
/// `timeBands`), bekommt beim Ändern dieser Bänder die bisherigen fest eingetragen (ohne Bänder `[]`). So rechnet die
/// Historie alte Jahre nicht still mit einem neuen Tarif. Nur für Änderungen in den Einstellungen, nicht beim Import
/// einer Sicherung. Verglichen wird der normalisierte Stand (Modus, entfernte Bänder); `old` ist der gespeicherte.
pub fn freeze_closed_periods(old: &Value, new: &Value, now_ms: i64) -> Value {
    let normalized = |cfg: &Value| normalized_raw_for_save(cfg, now_ms).unwrap_or_else(|_| cfg.clone());
    let (old_n, new_n) = (normalized(old), normalized(new));
    let bands = |cfg: &Value| {
        let uep = cfg.get("userEnergyPricing")?;
        // Ohne Modus gilt „fest“ (wie Bereinigung und Preisrechnung).
        let fixed = uep.get("mode").and_then(Value::as_str).is_none_or(|m| m == "fixed");
        fixed.then(|| uep.get("timeBands").filter(|b| !b.is_null()).cloned())?
    };
    let before = bands(&old_n);
    let mut out = new.clone();
    if before == bands(&new_n) {
        return out;
    }
    let tz = crate::system_timezone::effective_time_zone(&new_n);
    let year_start = format!("{}-01-01", &dvhub_types::zones::local_date(now_ms, &tz)[..4]);
    // Kennung wie beim Speichern (`sanitize_periods`): Zahl als Text, ohne Kennung `period-<Nr.>`.
    let id = |p: &Value, index: usize| {
        if js::nullish(p.get("id")) || js::is_empty_str(p.get("id")) {
            format!("period-{}", index + 1)
        } else {
            js::to_js_string(p.get("id"))
        }
    };
    let key = |p: &Value, index: usize| (id(p, index), p.get("startDate").cloned());
    let old_periods = old_n.pointer("/userEnergyPricing/periods").and_then(Value::as_array).cloned().unwrap_or_default();
    let inherited = |p: &Value, index: usize| {
        old_periods.iter().enumerate().any(|(i, o)| {
            key(o, i) == key(p, index)
                && o.get("timeBands").is_none_or(Value::is_null)
                && o.get("mode").and_then(Value::as_str) == Some("fixed")
        })
    };
    let Some(periods) = out.pointer_mut("/userEnergyPricing/periods").and_then(Value::as_array_mut) else { return out };
    for (index, period) in periods.iter_mut().enumerate() {
        let closed = period.get("endDate").and_then(Value::as_str).is_some_and(|end| end < year_start.as_str());
        let own = period.get("timeBands").is_some_and(|b| !b.is_null());
        if closed
            && !own
            && inherited(period, index)
            && let Some(map) = period.as_object_mut()
        {
            map.insert("timeBands".into(), before.clone().unwrap_or_else(|| Value::Array(Vec::new())));
        }
    }
    out
}

/// `saveConfigFile(path, raw)` mit der Systemuhr.
pub fn save_config_file(path: impl AsRef<Path>, raw: &Value) -> Result<LoadedConfig, SaveError> {
    save_config_file_at(path, raw, now_ms())
}

/// `saveConfigFile(path, raw)` mit fester Uhr (Backup-Name, Akku-Ausbaustufen beim Neuladen). Über eine
/// kaputte config.json wird nicht geschrieben ([`SaveError::ConfigBroken`]).
pub fn save_config_file_at(path: impl AsRef<Path>, raw: &Value, now_ms: i64) -> Result<LoadedConfig, SaveError> {
    save_config_file_with(path, raw, now_ms, SaveOptions::default())
}

/// `saveConfigFile(path, raw, { overwriteBroken })` mit fester Uhr.
pub fn save_config_file_with(path: impl AsRef<Path>, raw: &Value, now_ms: i64, opts: SaveOptions) -> Result<LoadedConfig, SaveError> {
    let path = path.as_ref();
    // C3: über eine kaputte config.json nur nach bewusster Bestätigung – und erst, wenn ihr Stand gesichert ist.
    if is_config_file_broken(path) {
        let copy = preserve_broken_config(path, now_ms);
        if !opts.overwrite_broken || copy.is_none() {
            let message = match &copy {
                Some(c) => format!(
                    "config.json ist kaputt — nicht überschrieben (gesichert als {}). Erst reparieren oder das Überschreiben ausdrücklich bestätigen.",
                    c.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
                ),
                None => "config.json ist kaputt und konnte nicht gesichert werden — nicht überschrieben.".to_string(),
            };
            return Err(SaveError::ConfigBroken { message, broken_copy_path: copy });
        }
    }
    let violations = save_violations(raw, now_ms)?;
    if !violations.is_empty() {
        return Err(SaveError::InvalidValues(violations));
    }
    let mut next = normalized_raw_for_save(raw, now_ms)?;
    if let Confirmed::Fields(confirmed) = &opts.confirmed {
        keep_unconfirmed(path, &mut next, now_ms, confirmed)?;
    }
    let text = js::stringify_pretty(&next) + "\n";
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        dvhub_types::disk::blocking(|| std::fs::create_dir_all(parent))?;
    }
    if path.exists()
        && let Err(e) = make_backup(path, now_ms)
    {
        // Wie Node: ein gescheitertes Backup hält das Speichern nicht auf.
        eprintln!("[config] backup-on-write failed: {e}");
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    write_new_600(&tmp, &text)?;
    set_mode_600(&tmp)?;
    dvhub_types::disk::blocking(|| std::fs::rename(&tmp, path))?;
    Ok(load_config_file_at(path, now_ms)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_zeitstempel_wie_node() {
        // new Date(1794312000000).toISOString() == '2026-11-10T12:00:00.000Z'
        assert_eq!(backup_timestamp(1_794_312_000_000), "2026-11-10T12-00-00");
        assert_eq!(backup_timestamp(0), "1970-01-01T00-00-00");
        assert_eq!(backup_timestamp(951_782_399_999), "2000-02-28T23-59-59");
    }
}

#[cfg(test)]
mod surrogate_tests {
    use super::*;

    #[test]
    fn einzelne_surrogate_werden_ersetzt_nicht_die_config_verworfen() {
        // node -e 'JSON.stringify({n:"x".repeat(59)+"😀"}.n.slice(0,60))' endet auf \ud83d
        let t = r#"{"n":"ab\ud83d","m":"\ud83d\ude00","k":"\\ud83d","l":"\udc00x"}"#;
        let v = parse_json_text(t).expect("liest wie Node");
        assert_eq!(v["n"], "ab\u{fffd}");
        assert_eq!(v["m"], "😀", "gültiges Paar bleibt");
        assert_eq!(v["k"], "\\ud83d", "maskierter Backslash ist kein Escape");
        assert_eq!(v["l"], "\u{fffd}x");
        assert!(parse_json_text(r#"{"n":"\UD800"}"#).is_err(), "\\U bleibt ungültig wie in JSON.parse");
    }
}
