//! Speicherprofil und Speicher-Stufe (Node `services/storage-profile.js` @84694cce, Speicher-Konzept 23.11.2026).
//! Reine Funktionen plus Lesen/Schreiben von `storage-profile.json` (Feld `effective` lesen auch die Shell-Skripte).

use serde_json::{Map, Value, json};
use std::path::Path;

pub const PROFILE_ORDER: [&str; 4] = ["gross", "mittel", "klein", "winzig"];
pub const STAGE_ORDER: [&str; 4] = ["ok", "knapp", "wenig", "kritisch"];
/// Ohne Kompression gilt mindestens „winzig“ (Christin 24.11.2026 E3 b).
pub const NO_COMPRESSION_MIN_PROFILE: &str = "winzig";
pub const NO_COMPRESSION_TIER1M_KEEP_DAYS: u32 = 90;
pub const PROFILE_FILE: &str = "storage-profile.json";

/// Ein Speicherprofil (Node `PROFILES.<name>`).
#[derive(Debug, Clone, PartialEq)]
pub struct StorageProfile {
    pub name: String,
    pub label: String,
    pub chunk_interval: String,
    pub compress_after: String,
    /// `None`: Lauf-Intervall von TimescaleDB unangetastet.
    pub compress_schedule: Option<String>,
    pub raw_keep_days: Option<u32>,
    pub tier1m_keep_days: Option<u32>,
    pub max_wal_mb: u32,
    pub min_wal_mb: u32,
    pub backup_keep_max: u32,
    pub journald_max_mb: Option<u32>,
}

impl StorageProfile {
    /// Node-Objektform (für Status/Antworten).
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name, "label": self.label, "chunkInterval": self.chunk_interval, "compressAfter": self.compress_after,
            "compressSchedule": self.compress_schedule, "rawKeepDays": self.raw_keep_days, "tier1mKeepDays": self.tier1m_keep_days,
            "maxWalMb": self.max_wal_mb, "minWalMb": self.min_wal_mb, "backupKeepMax": self.backup_keep_max,
            "journaldMaxMb": self.journald_max_mb,
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn p(
    name: &str,
    label: &str,
    chunk: &str,
    after: &str,
    sched: Option<&str>,
    raw: Option<u32>,
    t1m: Option<u32>,
    max_wal: u32,
    min_wal: u32,
    backups: u32,
    journald: Option<u32>,
) -> StorageProfile {
    StorageProfile {
        name: name.into(),
        label: label.into(),
        chunk_interval: chunk.into(),
        compress_after: after.into(),
        compress_schedule: sched.map(str::to_string),
        raw_keep_days: raw,
        tier1m_keep_days: t1m,
        max_wal_mb: max_wal,
        min_wal_mb: min_wal,
        backup_keep_max: backups,
        journald_max_mb: journald,
    }
}

/// Node `PROFILES[name]`; unbekannt → `None`.
pub fn profile(name: &str) -> Option<StorageProfile> {
    Some(match name {
        "gross" => p("gross", "groß", "1 day", "2 days", None, None, None, 1024, 64, 14, None),
        "mittel" => p("mittel", "mittel", "1 day", "1 day", Some("6 hours"), None, None, 512, 64, 7, None),
        "klein" => p("klein", "klein", "12 hours", "12 hours", Some("2 hours"), Some(365), Some(365), 256, 64, 3, Some(200)),
        "winzig" => p("winzig", "winzig", "6 hours", "6 hours", Some("1 hour"), Some(30), Some(180), 128, 32, 0, Some(100)),
        _ => return None,
    })
}

pub fn gross() -> StorageProfile {
    profile("gross").unwrap_or_else(|| p("gross", "groß", "1 day", "2 days", None, None, None, 1024, 64, 14, None))
}

/// 90 % der Herstellerangabe in MiB (Node `nominal`).
fn nominal(gb: f64) -> f64 {
    ((0.9 * gb * 1e9) / 1_048_576.0).floor()
}

/// Node `PROFILE_MIN_MB`.
pub fn profile_min_mb(name: &str) -> Option<f64> {
    match name {
        "gross" => Some(nominal(64.0)),
        "mittel" => Some(nominal(24.0)),
        "klein" => Some(nominal(8.0)),
        _ => None,
    }
}

fn rank(list: &[&str], x: &str) -> usize {
    list.iter().position(|y| *y == x).unwrap_or(0)
}
pub fn profile_rank(p: &str) -> usize {
    rank(&PROFILE_ORDER, p)
}
pub fn stage_rank(s: &str) -> usize {
    rank(&STAGE_ORDER, s)
}

/// Profil aus der Größe der Datenbank-Platte (MB).
pub fn profile_for_size(total_mb: Option<f64>) -> &'static str {
    let Some(t) = total_mb.filter(|t| t.is_finite() && *t > 0.0) else { return "gross" };
    if t >= nominal(64.0) {
        "gross"
    } else if t >= nominal(24.0) {
        "mittel"
    } else if t >= nominal(8.0) {
        "klein"
    } else {
        "winzig"
    }
}

/// n Stufen härter, höchstens „winzig“.
pub fn harder_profile(p: &str, n: usize) -> &'static str {
    PROFILE_ORDER[(profile_rank(p) + n).min(PROFILE_ORDER.len() - 1)]
}
pub fn harder_of<'a>(a: &'a str, b: &'a str) -> &'a str {
    if profile_rank(a) >= profile_rank(b) { a } else { b }
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    hi.min(lo.max(v))
}

/// Rückfall-Schwellen (freier Platz in MB): (knapp, wenig, kritisch).
pub fn fallback_thresholds(total_mb: f64) -> (f64, f64, f64) {
    let t = if total_mb.is_finite() { total_mb.max(0.0) } else { 0.0 };
    (
        clamp(0.20 * t, 1024f64.min(0.30 * t), 10240.0),
        clamp(0.10 * t, 512f64.min(0.15 * t), 5120.0),
        clamp(0.05 * t, 256f64.min(0.08 * t), 2048.0),
    )
}
pub const REACH_DAYS_KNAPP: f64 = 180.0;
pub const REACH_DAYS_WENIG: f64 = 60.0;

/// Reserve höchstens 8 % der Platte (Node `cappedReserveMb`).
pub fn capped_reserve_mb(reserve_mb: f64, total_mb: f64) -> f64 {
    let r = if reserve_mb.is_finite() { reserve_mb.max(0.0) } else { 0.0 };
    let t = if total_mb.is_finite() { total_mb.max(0.0) } else { 0.0 };
    (r.min(0.08 * t) + 0.5).floor()
}

/// Eingang der Stufen-Berechnung.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageInput {
    pub free_mb: f64,
    pub total_mb: f64,
    /// `None` = wächst nicht (nur mit `growth_known`).
    pub days_left: Option<f64>,
    pub reserve_mb: f64,
    pub growth_known: bool,
}

/// Die Reichweite ist eine Hochrechnung und hebt höchstens auf „wenig“. „kritisch“ gibt es nur aus gemessenem freiem Platz,
/// denn daran hängt das Löschen von Messwerten (Abweichung A-P11-34 von Node).
#[allow(clippy::neg_cmp_op_on_partial_ord)] // wie JS: `!(x > 0)` ist auch für NaN wahr
fn raw_stage(i: &StageInput, f: f64) -> &'static str {
    if !i.free_mb.is_finite() || !(i.total_mb > 0.0) {
        return "unbekannt";
    }
    let (knapp, wenig, kritisch) = fallback_thresholds(i.total_mb);
    if i.free_mb < kritisch * f || (i.reserve_mb > 0.0 && i.free_mb < i.reserve_mb * f) {
        return "kritisch";
    }
    if i.growth_known {
        return match i.days_left {
            None => "ok",
            Some(d) if d < REACH_DAYS_WENIG * f => "wenig",
            Some(d) if d < REACH_DAYS_KNAPP * f => "knapp",
            Some(_) => "ok",
        };
    }
    if i.free_mb < wenig * f {
        "wenig"
    } else if i.free_mb < knapp * f {
        "knapp"
    } else {
        "ok"
    }
}

/// Speicher-Stufe mit Hysterese (Node `storageStage`).
pub fn storage_stage(i: &StageInput, prev: &str) -> &'static str {
    let now = raw_stage(i, 1.0);
    if now == "unbekannt" {
        return now;
    }
    if stage_rank(now) >= stage_rank(prev) || !STAGE_ORDER.contains(&prev) {
        return now;
    }
    let relaxed = raw_stage(i, 1.25);
    STAGE_ORDER[stage_rank(now).max(stage_rank(prev).min(stage_rank(relaxed)))]
}

/// Der gemessene Anteil einer Stufe: so weit trägt sie der freie Platz allein, ohne Hochrechnung. Nie höher als `level`.
/// Alles, was Daten entfernt oder die Aufbewahrung verkürzt, richtet sich hiernach (A-P11-34). `prev`: voriger Anteil.
pub fn measured_stage(i: &StageInput, level: &'static str, prev: &str) -> &'static str {
    let by_space = storage_stage(&StageInput { days_left: None, growth_known: false, ..*i }, prev);
    if stage_rank(by_space) < stage_rank(level) { by_space } else { level }
}

/// Ergebnis von [`decide_profile`].
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub state: Value,
    pub base: String,
    pub effective: String,
    pub suggested: Option<String>,
    pub temporary: bool,
    pub reason: String,
}

fn obj_with(st: &Value, k: &str, v: Value) -> Value {
    let mut m = st.as_object().cloned().unwrap_or_default();
    m.insert(k.into(), v);
    Value::Object(m)
}

/// Profil entscheiden (Node `decideProfile`). `state`: gespeicherter Stand oder `None`.
pub fn decide_profile(state: Option<&Value>, size_profile: &str, stage: &str, fresh: bool, now_iso: Option<&str>) -> Decision {
    let now = now_iso.map(Value::from).unwrap_or(Value::Null);
    let valid = state.filter(|s| s.get("base").and_then(Value::as_str).is_some_and(|b| PROFILE_ORDER.contains(&b)));
    let mut st = match valid {
        Some(s) => s.clone(),
        None if fresh => json!({"version": 1, "mode": "auto", "base": size_profile, "origin": "install", "decidedAt": now}),
        None => json!({"version": 1, "mode": "fixed", "base": "gross", "origin": "existing", "decidedAt": now}),
    };
    let base = |st: &Value| st.get("base").and_then(Value::as_str).unwrap_or("gross").to_string();
    let mut suggested = None;
    if st.get("mode").and_then(Value::as_str) == Some("auto") {
        if profile_rank(size_profile) > profile_rank(&base(&st)) {
            st = obj_with(&obj_with(&st, "base", json!(size_profile)), "decidedAt", now.clone());
        } else if profile_rank(size_profile) < profile_rank(&base(&st)) {
            suggested = Some(size_profile.to_string());
        }
    } else if profile_rank(size_profile) != profile_rank(&base(&st)) {
        suggested = Some(size_profile.to_string());
    }
    let b = base(&st);
    let temp = stage == "wenig" || stage == "kritisch";
    let effective = if temp { harder_profile(&b, 1).to_string() } else { b.clone() };
    let label = profile(&b).map(|p| p.label).unwrap_or_default();
    let reason = if temp {
        format!("Speicher {stage}: eine Stufe härter als „{label}“, solange der Platz knapp ist")
    } else if st.get("mode").and_then(Value::as_str) == Some("auto") {
        let o = if st.get("origin").and_then(Value::as_str) == Some("install") { "Neuinstallation" } else { "übernommen" };
        format!("automatisch aus der Größe der Datenbank-Platte ({o})")
    } else if st.get("origin").and_then(Value::as_str) == Some("existing") && b == "gross" {
        "bisheriges Verhalten (Bestandsbox)".into()
    } else {
        "fest gewählt".into()
    };
    Decision { state: st, base: b, effective, suggested, temporary: temp, reason }
}

/// Profilwahl per Klick (Node `chooseProfile`): `auto` = nach Plattengröße, sonst ein fester Name.
pub fn choose_profile(state: Option<&Value>, choice: &str, size_profile: &str, now_iso: Option<&str>) -> Result<Value, String> {
    let prev = state.filter(|s| s.is_object()).cloned().unwrap_or_else(|| json!({"version": 1, "origin": "existing"}));
    let now = now_iso.map(Value::from).unwrap_or(Value::Null);
    let (mode, base) = if choice == "auto" {
        ("auto", size_profile)
    } else if PROFILE_ORDER.contains(&choice) {
        ("fixed", choice)
    } else {
        return Err("unbekanntes Profil".into());
    };
    let mut m: Map<String, Value> = prev.as_object().cloned().unwrap_or_default();
    m.insert("version".into(), json!(1));
    m.insert("mode".into(), json!(mode));
    m.insert("base".into(), json!(base));
    m.insert("decidedAt".into(), now);
    // Eine ausdrückliche Wahl gehört dem Kunden: die Marke der Datenplatte (dvhub-energylink adapt_profile) entfällt.
    m.remove("setBy");
    Ok(Value::Object(m))
}

/// `storage-profile.json` lesen (nur gültig mit bekanntem `base`).
pub fn read_profile_state(data_dir: &Path) -> Option<Value> {
    let t = std::fs::read_to_string(data_dir.join(PROFILE_FILE)).ok()?;
    let j: Value = serde_json::from_str(&t).ok()?;
    j.get("base").and_then(Value::as_str).is_some_and(|b| PROFILE_ORDER.contains(&b)).then_some(j)
}

/// Schreiben über `.tmp` + Umbenennen (Node `JSON.stringify(st, null, 2)` + Zeilenende).
pub fn write_profile_state(data_dir: &Path, st: &Value) -> bool {
    dvhub_core::disk::blocking(|| {
        let f = data_dir.join(PROFILE_FILE);
        let tmp = data_dir.join(format!("{PROFILE_FILE}.tmp"));
        let Ok(text) = serde_json::to_string_pretty(st) else { return false };
        std::fs::write(&tmp, format!("{text}\n")).is_ok() && std::fs::rename(&tmp, &f).is_ok()
    })
}

/// Profil beim Start (gespeichert `effective`, sonst `base`, sonst „groß“).
pub fn startup_profile(data_dir: &Path) -> StorageProfile {
    let st = read_profile_state(data_dir);
    let get = |k: &str| st.as_ref().and_then(|s| s.get(k)).and_then(Value::as_str).and_then(profile);
    get("effective").or_else(|| get("base")).unwrap_or_else(gross)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn profil_nach_groesse() {
        assert_eq!(profile_min_mb("gross"), Some(54_931.0));
        assert_eq!(profile_for_size(Some(60_000.0)), "gross");
        assert_eq!(profile_for_size(Some(54_930.0)), "mittel");
        assert_eq!(profile_for_size(Some(7_000.0)), "klein");
        assert_eq!(profile_for_size(Some(2_300.0)), "winzig");
        assert_eq!(profile_for_size(None), "gross");
        assert_eq!(harder_profile("klein", 1), "winzig");
        assert_eq!(harder_profile("winzig", 3), "winzig");
    }

    #[test]
    fn stufe_mit_hysterese() {
        let i = |free: f64| StageInput { free_mb: free, total_mb: 2300.0, days_left: None, reserve_mb: 0.0, growth_known: false };
        // 2300 MB: kritisch < 115 (min(256, 184)=184 → clamp(115, 184, 2048) = 184), wenig: clamp(230, 345, 5120)=345
        assert_eq!(fallback_thresholds(2300.0), (690.0, 345.0, 184.0));
        assert_eq!(storage_stage(&i(100.0), "ok"), "kritisch");
        assert_eq!(storage_stage(&i(300.0), "ok"), "wenig");
        assert_eq!(storage_stage(&i(700.0), "ok"), "ok");
        // Erholung: 400 MB frei nach „wenig“ – relaxed: 345·1,25 = 431 > 400 → bleibt wenig
        assert_eq!(storage_stage(&i(400.0), "wenig"), "wenig");
        assert_eq!(storage_stage(&i(500.0), "wenig"), "knapp");
        let g = StageInput { free_mb: 10_000.0, total_mb: 60_000.0, days_left: Some(30.0), reserve_mb: 0.0, growth_known: true };
        assert_eq!(storage_stage(&g, "ok"), "wenig");
        assert_eq!(capped_reserve_mb(1500.0, 2300.0), 184.0);
    }

    /// Die Hochrechnung hebt höchstens auf „wenig“, „kritisch“ kommt nur aus dem freien Platz (A-P11-34).
    #[test]
    fn kritisch_nur_aus_gemessenem_platz() {
        let i = |free: f64, days: Option<f64>| StageInput {
            free_mb: free,
            total_mb: 59_788.0,
            days_left: days,
            reserve_mb: 2790.0,
            growth_known: true,
        };
        for d in [0.1, 5.0, 11.3, 13.9, 59.0] {
            assert_eq!(storage_stage(&i(24_635.0, Some(d)), "ok"), "wenig", "{d} Tage");
        }
        assert_eq!(storage_stage(&i(24_635.0, Some(100.0)), "ok"), "knapp");
        assert_eq!(storage_stage(&i(2_789.0, None), "ok"), "kritisch", "unter der Reserve");
        assert_eq!(storage_stage(&StageInput { reserve_mb: 0.0, ..i(2_047.0, None) }, "ok"), "kritisch", "unter der festen Schwelle");
        // Altzustand „kritisch“ aus der Hochrechnung: sofort herunter; echter Mangel hält bis 25 % über der Grenze.
        assert_eq!(storage_stage(&i(24_635.0, Some(11.3)), "kritisch"), "wenig");
        assert_eq!(storage_stage(&i(24_635.0, None), "kritisch"), "ok");
        assert_eq!(storage_stage(&i(3_000.0, Some(11.3)), "kritisch"), "kritisch");
        assert_eq!(storage_stage(&i(3_500.0, Some(11.3)), "kritisch"), "wenig");
    }

    #[test]
    fn entscheidung_wie_node() {
        let d = decide_profile(None, "winzig", "ok", true, Some("t"));
        assert_eq!((d.base.as_str(), d.effective.as_str(), d.suggested.as_deref()), ("winzig", "winzig", None));
        assert_eq!(d.reason, "automatisch aus der Größe der Datenbank-Platte (Neuinstallation)");
        let d = decide_profile(None, "klein", "wenig", false, None);
        assert_eq!((d.base.as_str(), d.effective.as_str(), d.suggested.as_deref()), ("gross", "mittel", Some("klein")));
        assert_eq!(d.reason, "Speicher wenig: eine Stufe härter als „groß“, solange der Platz knapp ist");
        let st = choose_profile(Some(&d.state), "auto", "klein", Some("t2")).unwrap_or_default();
        assert_eq!(st["mode"], "auto");
        let d2 = decide_profile(Some(&st), "mittel", "ok", false, None);
        assert_eq!((d2.base.as_str(), d2.suggested.as_deref()), ("klein", Some("mittel")), "auto wird nie weicher");
        assert!(choose_profile(None, "riesig", "klein", None).is_err());
    }

    /// Eine Marke „setBy: datenplatte“ (vom Start der Datenplatte gesetzt) darf eine ausdrückliche Wahl nicht überleben,
    /// sonst überschreibt der nächste Start die Wahl des Kunden.
    #[test]
    fn ausdrueckliche_wahl_entfernt_die_datenplatte_marke() {
        let vorher =
            json!({"version": 1, "mode": "auto", "base": "winzig", "origin": "install", "decidedAt": null, "setBy": "datenplatte"});
        for choice in ["auto", "mittel"] {
            let st = choose_profile(Some(&vorher), choice, "klein", Some("t")).unwrap_or_default();
            assert!(st.get("setBy").is_none(), "{choice}: {st}");
            assert_eq!((st["decidedAt"].as_str(), st["origin"].as_str()), (Some("t"), Some("install")), "{st}");
        }
    }
}
