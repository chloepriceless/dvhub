//! Platz-Wache für kleine Speicher (Node `services/storage-guard.js` @84694cce).
//!
//! Stufen nach freiem Platz bzw. Reichweite (ok/knapp/wenig/kritisch), Kompressions-Probe mit rotem Hinweis
//! „Datenbank ohne Kompression“, Speicherprofil, Aufbewahrung nach Profil (5-s-Rohwerte, 1-min-Stufe),
//! Zusammenlegen kleiner Blöcke, Notfall-Pfad (verdichten, dann löschen) und Systemhinweise. Ablauf und Texte wie Node.
//!
//! Zwei Stufen je Lauf (A-P11-34): `level` ist die angezeigte und darf aus der Hochrechnung kommen, `measuredLevel` ist der
//! Teil davon, den der freie Platz allein trägt. Löschen und kürzere Aufbewahrung hängen nur an `measuredLevel`.

use crate::clock_proof::clock_fits;
use crate::raw_retention::{
    PRUNE_CHUNKS_PER_TX, has_15m_for, merge_small_chunks, oldest_live_raw_days, oldest_raw_unit, prune_raw_before, raw_compacted_until,
    raw_prune_cutoff, small_chunks_before,
};
use crate::rows::js_num;
use crate::sql::{DbResult, Pool, Sql, iso, num};
use crate::storage_mounts::{
    DEFAULT_DB_VOLUME_DIR, Fs, Mount, days_left as reach_days, growth_mb_per_day, measure_mounts, mount_candidates, mount_for,
    read_samples, record_sample, reserve_mb, stat_path, write_samples,
};
use crate::storage_profile::{
    Decision, NO_COMPRESSION_MIN_PROFILE, NO_COMPRESSION_TIER1M_KEEP_DAYS, StageInput, StorageProfile, capped_reserve_mb, choose_profile,
    decide_profile, fallback_thresholds, measured_stage, profile, profile_for_size, profile_rank, read_profile_state, stage_rank,
    startup_profile, storage_stage, write_profile_state,
};
use crate::telemetry_tiers::prune_one_minute_tier;
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const STORAGE_CHECK_INTERVAL_MS: u64 = 30 * 60_000;
pub const RAW_KEEP_STEPS_DAYS: [f64; 4] = [365.0, 180.0, 90.0, 30.0];
pub const MERGE_AFTER_DAYS: i64 = 30;
pub const COMPRESSION_WARNING_ID: &str = "db_compression";
const COMPRESSION_REPORT_EVERY_MS: i64 = 24 * 3_600_000;
pub const COMPRESSION_FIRST_CHECK_MS: u64 = 60_000;
const JOB_KICK_EVERY_MS: i64 = 24 * 3_600_000;
const RETUNE_EVERY_MS: i64 = 3_600_000;
const EMERGENCY_BUDGET_MS: i64 = 4 * 60_000;
const EMERGENCY_MAX_UNITS: usize = 400;
const EMERGENCY_KEEP_DAYS: i64 = 30;
const EMERGENCY_LOW_SPACE_MB: f64 = 64.0;

/// Node `storageLevel`.
pub fn storage_level(free_pct: f64) -> &'static str {
    if !free_pct.is_finite() {
        "unbekannt"
    } else if free_pct < 5.0 {
        "kritisch"
    } else if free_pct < 10.0 {
        "wenig"
    } else if free_pct < 20.0 {
        "knapp"
    } else {
        "ok"
    }
}

/// Node `nextKeepDays`.
pub fn next_keep_days(oldest_raw_age_days: Option<f64>) -> Option<f64> {
    let d = oldest_raw_age_days.unwrap_or(0.0);
    RAW_KEEP_STEPS_DAYS.into_iter().find(|k| d > *k)
}

/// Gründe, bei denen gar nicht komprimiert werden KANN.
pub const NO_COMPRESSION_REASONS: [&str; 3] = ["no_timescaledb", "apache", "no_hypertable"];

/// Node `REASON_TEXT`.
pub fn reason_text(r: &str) -> Option<&'static str> {
    Some(match r {
        "no_timescaledb" => "TimescaleDB ist nicht installiert",
        "apache" => "TimescaleDB läuft in der Apache-Edition, die keine Kompression kann",
        "no_hypertable" => "die Messwert-Tabelle ist nicht für TimescaleDB eingerichtet",
        "not_enabled" => "die Kompression ist für die Messwerte ausgeschaltet",
        "no_policy" => "die automatische Kompression ist nicht eingerichtet oder pausiert",
        "job_failing" => "die automatische Kompression scheitert seit mehreren Tagen",
        "timescale_too_old" => "TimescaleDB ist zu alt für diese PostgreSQL-Version",
        "compress_failed" => "das Komprimieren ist gescheitert",
        "tuning_error" => "die Kompression ließ sich nicht einrichten",
        _ => return None,
    })
}

/// timescale/timescaledb#11038 (Issue #57): PostgreSQL ab 15.20, 16.16, 17.12 und 18.7 lassen jeden Hintergrundjob einer älteren TimescaleDB mit
/// `cannot drop portal ""` scheitern (Liste: Versionshinweise zu TimescaleDB 2.27.3). Es zählt die geladene Version
/// (`pg_extension.extversion`), nicht das installierte Paket.
pub fn timescale_too_old(ext: &str, server_version_num: f64) -> bool {
    // Je Hauptversion „ab“: die auslösende Prüfung bleibt in den folgenden Fassungen.
    let first = [150_020.0, 160_016.0, 170_012.0, 180_007.0];
    if !first.iter().any(|f| server_version_num >= *f && server_version_num < f64::floor(f / 10_000.0 + 1.0) * 10_000.0) {
        return false;
    }
    let mut it = ext.split(['.', '-']).map_while(|x| x.parse::<u32>().ok());
    let (Some(major), Some(minor), Some(patch)) = (it.next(), it.next(), it.next()) else { return false };
    // Erste reparierte Version je Reihe; ab 2.33 ist jede in Ordnung.
    let fixed = match minor {
        27 | 29 | 30 => 3,
        28 => 5,
        31 => 2,
        32 => 1,
        m if m > 32 => 0,
        _ => u32::MAX,
    };
    major < 2 || (major == 2 && patch < fixed)
}

/// Ergebnis der Kompressions-Probe (Node `probeCompression`).
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    pub timescale: bool,
    pub edition: Option<String>,
    pub usable: bool,
    pub reason: Option<&'static str>,
    pub detail: Option<String>,
    /// Der Job meldet Fehler, aber kein fälliger Block liegt unkomprimiert.
    pub keeps_up: bool,
}

/// Node `largestUncompressedChunkMb`.
pub async fn largest_uncompressed_chunk_mb(db: &dyn Sql) -> f64 {
    match db
        .query(
            "SELECT coalesce(max(pg_total_relation_size(format('%I.%I', c.chunk_schema, c.chunk_name)::regclass)), 0) AS b
      FROM timescaledb_information.chunks c WHERE c.hypertable_name = 'timeseries_samples' AND NOT c.is_compressed",
            &[],
        )
        .await
    {
        Ok(r) => (num(r.scalar("b")).unwrap_or(0.0) / 1_048_576.0 + 0.5).floor(),
        Err(_) => 0.0,
    }
}

/// Node `probeCompression` (nur lesend).
#[allow(clippy::neg_cmp_op_on_partial_ord)] // wie JS: `!(x > 0)` ist auch für NaN wahr
pub async fn probe_compression(db: &dyn Sql) -> DbResult<Probe> {
    let ext = db
        .query("SELECT extversion, current_setting('server_version_num')::int AS pg FROM pg_extension WHERE extname = 'timescaledb'", &[])
        .await?;
    let Some(ext) = ext.rows.first() else {
        return Ok(Probe { timescale: false, edition: None, usable: false, reason: Some("no_timescaledb"), detail: None, keeps_up: false });
    };
    let edition = db
        .query("SELECT current_setting('timescaledb.license', true) AS lic", &[])
        .await?
        .scalar("lic")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if edition.as_deref() != Some("timescale") {
        return Ok(Probe { timescale: true, edition, usable: false, reason: Some("apache"), detail: None, keeps_up: false });
    }
    let h = db
        .query(
            "SELECT h.compression_enabled AS on,
      (SELECT count(*) FROM timescaledb_information.jobs j
        WHERE j.proc_name = 'policy_compression' AND j.hypertable_name = 'timeseries_samples' AND j.scheduled) AS policies,
      (SELECT bool_or(s.last_run_status = 'Failed'
                      AND (s.last_successful_finish IS NULL OR s.last_successful_finish < now() - INTERVAL '3 days'))
         FROM timescaledb_information.job_stats s JOIN timescaledb_information.jobs j USING (job_id)
        WHERE j.proc_name = 'policy_compression' AND j.hypertable_name = 'timeseries_samples' AND j.scheduled) AS failing
    FROM timescaledb_information.hypertables h WHERE h.hypertable_name = 'timeseries_samples'",
            &[],
        )
        .await?;
    let p = |usable, reason| Ok(Probe { timescale: true, edition: edition.clone(), usable, reason, detail: None, keeps_up: false });
    let Some(h) = h.rows.first() else { return p(false, Some("no_hypertable")) };
    if h.get("on") != Some(&Value::Bool(true)) {
        return p(false, Some("not_enabled"));
    }
    if !(num(h.get("policies")).unwrap_or(0.0) > 0.0) {
        return p(true, Some("no_policy"));
    }
    if h.get("failing") == Some(&Value::Bool(true)) {
        // Blöcke jenseits der eingestellten Frist, die noch offen sind (nur Katalog). Ein Tag Nachlauf, weil der Job nur etwa täglich
        // läuft. Nicht lesbar oder ohne Frist: wie offen behandeln.
        let open = db
            .query(
                "SELECT count(*) AS n FROM timescaledb_information.chunks c
      JOIN timescaledb_information.jobs j ON j.proc_name = 'policy_compression'
       AND j.hypertable_schema = c.hypertable_schema AND j.hypertable_name = c.hypertable_name
      WHERE c.hypertable_name = 'timeseries_samples' AND NOT c.is_compressed
        AND COALESCE(c.range_end < now() - (j.config->>'compress_after')::interval - INTERVAL '1 day', true)",
                &[],
            )
            .await;
        let keeps_up = open.ok().and_then(|r| num(r.scalar("n"))) == Some(0.0);
        let (version, pg) = (ext.get("extversion").and_then(Value::as_str).unwrap_or_default(), num(ext.get("pg")).unwrap_or(0.0));
        if timescale_too_old(version, pg) {
            let detail = Some(format!("TimescaleDB {version}, PostgreSQL {}.{}", (pg / 10_000.0).floor(), pg % 10_000.0));
            return Ok(Probe { timescale: true, edition, usable: true, reason: Some("timescale_too_old"), detail, keeps_up });
        }
        return Ok(Probe { timescale: true, edition, usable: true, reason: Some("job_failing"), detail: None, keeps_up });
    }
    p(true, None)
}

/// Ein Kompressions-Problem.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub reason: &'static str,
    pub detail: Option<String>,
}

/// Node `tuningCompressionIssue`.
pub fn tuning_compression_issue(t: Option<&Value>) -> Option<Issue> {
    let t = t?.as_object()?;
    if let Some(e) = t.get("error").filter(|e| !e.is_null() && *e != &json!(false) && *e != &json!("")) {
        let s = e.as_str().map(str::to_string).unwrap_or_else(|| e.to_string());
        return Some(Issue { reason: "tuning_error", detail: Some(s.chars().take(200).collect()) });
    }
    match t.get("skipped").and_then(Value::as_str) {
        Some("apache") => return Some(Issue { reason: "apache", detail: None }),
        Some("no_timescaledb") => return Some(Issue { reason: "no_timescaledb", detail: None }),
        Some("no_hypertable") => return Some(Issue { reason: "no_hypertable", detail: None }),
        _ => {}
    }
    let deferred = t.get("deferred").is_some_and(|d| !(d.is_null() || *d == json!(false) || *d == json!(0) || *d == json!("")));
    deferred.then(|| Issue { reason: "not_enabled", detail: Some("wird beim nächsten Neustart eingeschaltet".into()) })
}

/// Node `readProvisionStatus` (`timescale-status.json`, nativ).
pub fn read_provision_status(data_dir: Option<&Path>) -> Option<Value> {
    let t = std::fs::read_to_string(data_dir?.join("timescale-status.json")).ok()?;
    let j: Value = serde_json::from_str(&t).ok()?;
    j.get("provision").filter(|p| p.is_object()).cloned()
}

fn fmt_day(iso: Option<&str>) -> Option<String> {
    let s = iso?;
    let b = s.as_bytes();
    (b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && b[..10].is_ascii() && b[..4].iter().all(u8::is_ascii_digit))
        .then(|| format!("{}.{}.{}", &s[8..10], &s[5..7], &s[..4]))
}

fn role_label(r: &str) -> String {
    match r {
        "db" => "Datenbank-Platte".into(),
        "data" => "DVhub-Ordner".into(),
        "system" => "Systemplatte (/)".into(),
        "logs" => "Protokoll-Platte (/var/log)".into(),
        x => x.into(),
    }
}

/// Node `compressionWarningText`.
pub fn compression_warning_text(reason: &str, detail: Option<&str>, provision: Option<&Value>, container: bool, keeps_up: bool) -> String {
    let detail = detail.map(|d| format!(" ({d})")).unwrap_or_default();
    let mut s = if keeps_up {
        let why = if reason == "timescale_too_old" { reason_text(reason).map(|r| format!(": {r}")) } else { None };
        format!("Die Datenbank meldet Fehler, komprimiert aber weiter{}{detail}. ", why.unwrap_or_default())
    } else {
        format!(
            "Datenbank ohne Kompression: {}{detail}. Die Datenbank wächst dadurch um etwa 110–230 MB pro Tag statt um wenige MB und kann eine kleine Festplatte in wenigen Wochen füllen. ",
            reason_text(reason).unwrap_or("die Messwerte werden nicht komprimiert")
        )
    };
    if reason == "job_failing" {
        s.push_str("DVhub stößt sie höchstens einmal am Tag neu an, sofern genug Platz frei ist. Bleibt dieser Hinweis länger als zwei Tage stehen, bitte den DVhub-Support kontaktieren.");
    } else if reason == "timescale_too_old" {
        s.push_str(if container {
            "Abhilfe: den Datenbank-Container auf eine neuere TimescaleDB-Version aktualisieren. "
        } else {
            "Abhilfe: in den Einstellungen die System-Updates installieren, danach dort bei „Datenbank-Engine“ TimescaleDB aktualisieren. "
        });
        s.push_str("Bleibt dieser Hinweis danach länger als zwei Tage stehen, bitte den DVhub-Support kontaktieren.");
    } else if !container {
        if reason == "apache" {
            s.push_str("Komprimieren kann nur die TimescaleDB-Community-Edition; DVhub stellt nicht von selbst darauf um. ");
        }
        if let Some(p) = provision.filter(|p| {
            matches!(reason, "apache" | "no_timescaledb") && matches!(p.get("result").and_then(Value::as_str), Some("failed" | "apache"))
        }) {
            let day = fmt_day(p.get("at").and_then(Value::as_str));
            let err = p.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
            s.push_str(&format!(
                "Der letzte Versuch{} ist gescheitert{}. ",
                day.map(|d| format!(" am {d}")).unwrap_or_default(),
                err.map(|e| format!(": {}", e.chars().take(200).collect::<String>())).unwrap_or_default()
            ));
        }
        s.push_str(if reason == "apache" {
            "Bitte den DVhub-Support kontaktieren."
        } else {
            "Bleibt dieser Hinweis nach dem nächsten Update stehen, bitte den DVhub-Support kontaktieren."
        });
    } else {
        s.push_str("Bitte den DVhub-Support kontaktieren.");
    }
    s
}

/// Anschlüsse der Wache an den Rest von DVhub (Node-Optionen von `createStorageGuard`).
#[async_trait]
pub trait GuardHooks: Send + Sync {
    fn db(&self) -> Option<Arc<dyn Pool>>;
    fn data_dir(&self) -> Option<PathBuf>;
    fn now(&self) -> i64;
    fn log(&self, _event: &str, _data: Value, _level: &str) {}
    fn set_warning(&self, _id: &str, _msg: Option<String>, _severity: &str) {}
    fn tuning(&self) -> Option<Value> {
        None
    }
    fn is_container(&self) -> bool {
        false
    }
    async fn pg_data_dir(&self) -> Option<PathBuf> {
        None
    }
    async fn on_profile_change(&self, _profile: Value, _info: Value) -> Result<(), String> {
        Ok(())
    }
    fn has_profile_change(&self) -> bool {
        false
    }
    /// Die gemessene Stufe (`measuredLevel`) hat sich geändert.
    fn on_stage_change(&self, _level: &str, _prev: Option<&str>, _out: &Value) {}
    fn notify(&self, _msg: Value) {}
    /// `None` = kein Verdichter angeschlossen.
    async fn aggregate_range(&self, _from_ms: i64, _to_ms: i64) -> Option<Result<(), String>> {
        None
    }
    fn raw_consumers_ready(&self) -> bool {
        true
    }
}

struct Compression {
    reason: Option<&'static str>,
    keeps_up: bool,
    detail: Option<String>,
    reported_at: i64,
    edition: Option<String>,
    checked_at: Option<String>,
}

struct St {
    last: Option<Value>,
    compression: Compression,
    compress_fail: Option<String>,
    last_guard_err: Option<(String, i64)>,
    profile_state: Option<Value>,
    profile_info: Option<(Decision, &'static str, bool)>,
    last_effective: String,
    retention_day: Option<String>,
    raw_retention_day: Option<String>,
    merge_day: Option<String>,
    /// Letzter Neuversuch der Kompressions-Einrichtung; `None` = nie (Node `-Infinity`).
    retune_at: Option<i64>,
    /// Letzter Neuanstoß des gescheiterten Kompressionsjobs.
    job_kick_at: Option<i64>,
    known_pg_data_dir: Option<PathBuf>,
}

/// Node `createStorageGuard`.
pub struct StorageGuard {
    hooks: Arc<dyn GuardHooks>,
    fs: Arc<dyn Fs>,
    db_volume_dir: PathBuf,
    running: AtomicBool,
    recheck: AtomicBool,
    st: Mutex<St>,
}

fn err_text(e: &str) -> String {
    e.chars().take(200).collect()
}

impl StorageGuard {
    pub fn new(hooks: Arc<dyn GuardHooks>, fs: Arc<dyn Fs>, initial_profile: Option<String>) -> Arc<Self> {
        let initial =
            initial_profile.unwrap_or_else(|| hooks.data_dir().map(|d| startup_profile(&d).name).unwrap_or_else(|| "gross".into()));
        Arc::new(Self {
            hooks,
            fs,
            db_volume_dir: PathBuf::from(DEFAULT_DB_VOLUME_DIR),
            running: AtomicBool::new(false),
            recheck: AtomicBool::new(false),
            st: Mutex::new(St {
                last: None,
                compression: Compression { reason: None, keeps_up: false, detail: None, reported_at: 0, edition: None, checked_at: None },
                compress_fail: None,
                last_guard_err: None,
                profile_state: None,
                profile_info: None,
                last_effective: initial,
                retention_day: None,
                raw_retention_day: None,
                merge_day: None,
                retune_at: None,
                job_kick_at: None,
                known_pg_data_dir: None,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn log_guard_error(&self, msg: &str) {
        let n = self.hooks.now();
        let mut s = self.lock();
        let fire = match &s.last_guard_err {
            Some((m, at)) => m != msg || n - at > 3_600_000,
            None => true,
        };
        if fire {
            s.last_guard_err = Some((msg.to_string(), n));
            drop(s);
            self.hooks.log("storage_guard_error", json!({"error": msg}), "warn");
        }
    }

    /// Node `compressionStatus()`.
    pub fn compression_status(&self) -> Value {
        let s = self.lock();
        compression_view(&s.compression)
    }

    fn apply_compression_issue(&self, issue: Option<Issue>, edition: Option<String>, keeps_up: bool) {
        let n = self.hooks.now();
        let Some(issue) = issue else {
            let had = self.lock().compression.reason.is_some();
            if had {
                self.hooks.log("storage_compression_ok", json!({"edition": edition}), "info");
            }
            self.lock().compression =
                Compression { reason: None, keeps_up: false, detail: None, reported_at: 0, edition, checked_at: Some(iso(n)) };
            self.hooks.set_warning(COMPRESSION_WARNING_ID, None, "warn");
            return;
        };
        let container = self.hooks.is_container();
        let provision = if container { None } else { read_provision_status(self.hooks.data_dir().as_deref()) };
        self.hooks.set_warning(
            COMPRESSION_WARNING_ID,
            Some(compression_warning_text(issue.reason, issue.detail.as_deref(), provision.as_ref(), container, keeps_up)),
            "error",
        );
        let (prev_reason, mut reported_at) = {
            let s = self.lock();
            (s.compression.reason, s.compression.reported_at)
        };
        if Some(issue.reason) != prev_reason || n - reported_at > COMPRESSION_REPORT_EVERY_MS {
            let pv = provision.as_ref().map(|p| json!({"result": p.get("result").filter(|x| !x.is_null()).cloned().unwrap_or(Value::Null), "at": p.get("at").cloned().unwrap_or(Value::Null), "error": p.get("error").cloned().unwrap_or(Value::Null)}));
            self.hooks.log(
                "storage_compression_failed",
                json!({"reason": issue.reason, "detail": issue.detail, "edition": edition, "provision": pv}),
                "error",
            );
            reported_at = n;
        }
        self.lock().compression =
            Compression { reason: Some(issue.reason), keeps_up, detail: issue.detail, reported_at, edition, checked_at: Some(iso(n)) };
    }

    async fn evaluate_compression(&self, db: &dyn Pool) -> Option<Probe> {
        let tuning = tuning_compression_issue(self.hooks.tuning().as_ref());
        let probe = match probe_compression(db).await {
            Ok(p) => p,
            Err(e) => {
                self.log_guard_error(&e.message);
                if let Some(t) = tuning {
                    let ed = self.lock().compression.edition.clone();
                    self.apply_compression_issue(Some(t), ed, false);
                }
                return None;
            }
        };
        let fail = self.lock().compress_fail.clone();
        let mut issue = match (probe.reason, fail) {
            (Some(r), _) => Some(Issue { reason: r, detail: probe.detail.clone() }),
            (None, Some(d)) => Some(Issue { reason: "compress_failed", detail: Some(d) }),
            _ => None,
        };
        if let Some(i) = issue.as_mut().filter(|i| i.detail.is_none()) {
            i.detail = tuning.and_then(|t| t.detail);
        }
        self.apply_compression_issue(issue, probe.edition.clone(), probe.keeps_up);
        Some(probe)
    }

    /// Nach vielen Fehlschlägen wartet TimescaleDB lange bis zum nächsten Versuch: Termin vorziehen (Issue #57), nach einem Treffer
    /// 24 h Pause. Nicht, wenn er eben erst lief, ohnehin bald dran ist oder angehalten wurde (`scheduled` aus oder `next_start` unendlich).
    /// Ohne Recht am Job bleibt es beim Hinweis.
    async fn kick_failed_job(&self, db: &dyn Pool) {
        let now = self.hooks.now();
        if self.lock().job_kick_at.is_some_and(|t| now.saturating_sub(t) < JOB_KICK_EVERY_MS) {
            return;
        }
        let r = db
            .query(
                "WITH k AS MATERIALIZED (
       SELECT s.job_id FROM timescaledb_information.job_stats s JOIN timescaledb_information.jobs j USING (job_id)
        WHERE j.proc_name = 'policy_compression' AND j.hypertable_name = 'timeseries_samples' AND j.scheduled
          AND s.last_run_status = 'Failed' AND s.last_run_started_at <= now() - INTERVAL '1 hour'
          AND s.next_start > now() + INTERVAL '1 hour' AND s.next_start < 'infinity')
     SELECT k.job_id FROM k CROSS JOIN LATERAL alter_job(k.job_id, next_start => now()) a",
                &[],
            )
            .await;
        match r {
            Ok(r) if !r.rows.is_empty() => {
                self.lock().job_kick_at = Some(now);
                self.hooks.log("storage_compression_job_restarted", json!({"jobs": r.rows.len()}), "info");
            }
            Ok(_) => {}
            Err(e) => self.log_guard_error(&e.message),
        }
    }

    /// Node `checkCompression()`.
    pub async fn check_compression(&self) -> Value {
        if self.running.swap(true, Ordering::SeqCst) {
            return self.compression_status();
        }
        if let Some(db) = self.hooks.db() {
            self.evaluate_compression(db.as_ref()).await;
        }
        self.running.store(false, Ordering::SeqCst);
        self.compression_status()
    }

    fn no_compression(&self) -> bool {
        self.lock().compression.reason.is_some_and(|r| NO_COMPRESSION_REASONS.contains(&r))
    }

    fn with_compression_floor(&self, mut dec: Decision) -> Decision {
        if !self.no_compression() || profile_rank(&dec.effective) >= profile_rank(NO_COMPRESSION_MIN_PROFILE) {
            return dec;
        }
        dec.effective = NO_COMPRESSION_MIN_PROFILE.into();
        dec.temporary = true;
        dec.reason = format!(
            "Datenbank ohne Kompression: mindestens „{}“, solange nicht komprimiert wird",
            profile(NO_COMPRESSION_MIN_PROFILE).map(|p| p.label).unwrap_or_default()
        );
        dec
    }

    /// Node `profile()`.
    pub fn profile_view(&self) -> Value {
        let s = self.lock();
        let noc = s.compression.reason.is_some_and(|r| NO_COMPRESSION_REASONS.contains(&r));
        let Some((dec, size, pending)) = &s.profile_info else {
            return json!({"effective": s.last_effective, "base": null, "mode": null, "suggested": null, "temporary": false, "reason": null, "sizeProfile": null,
                "values": profile(&s.last_effective).map(|p| p.to_json())});
        };
        let mut values = profile(&dec.effective).map(|p| p.to_json()).unwrap_or(Value::Null);
        if noc {
            values["tier1mKeepDays"] = json!(NO_COMPRESSION_TIER1M_KEEP_DAYS);
        }
        let mut v = json!({
            "effective": dec.effective, "base": dec.base, "mode": dec.state.get("mode"), "origin": dec.state.get("origin"),
            "suggested": dec.suggested, "temporary": dec.temporary, "reason": dec.reason, "sizeProfile": size, "values": values,
        });
        if *pending {
            v["pending"] = json!(true);
        }
        v
    }

    async fn decide(&self, db: &dyn Pool, total_mb: Option<f64>, level: &str, data_dir: Option<&Path>) -> bool {
        let size = profile_for_size(total_mb);
        let before = self.lock().profile_state.clone().or_else(|| data_dir.and_then(read_profile_state));
        let mut fresh = false;
        if before.is_none() {
            let d = oldest_live_raw_days(db).await.ok().flatten();
            fresh = d.is_none_or(|d| d < 2.0);
        }
        let now_iso = iso(self.hooks.now());
        let dec = self.with_compression_floor(decide_profile(before.as_ref(), size, level, fresh, Some(&now_iso)));
        let before_core = before.as_ref().map(strip_effective).unwrap_or_else(|| json!({}));
        let state_changed = dec.state != before_core;
        let last_eff = self.lock().last_effective.clone();
        {
            let mut s = self.lock();
            s.profile_state = Some(dec.state.clone());
            s.profile_info = Some((dec.clone(), size, false));
        }
        if (state_changed || dec.effective != last_eff || before.is_none())
            && let Some(d) = data_dir
        {
            let mut st = dec.state.clone();
            st["effective"] = json!(dec.effective);
            st["effectiveAt"] = json!(now_iso);
            write_profile_state(d, &st);
        }
        if dec.effective == last_eff {
            return false;
        }
        self.hooks.log(
            "storage_profile",
            json!({"from": last_eff, "to": dec.effective, "base": dec.base, "temporary": dec.temporary, "reason": dec.reason}),
            "warn",
        );
        self.lock().last_effective = dec.effective.clone();
        let mut info = self.profile_view();
        info["from"] = json!(last_eff);
        if let Err(e) = self.hooks.on_profile_change(profile(&dec.effective).map(|p| p.to_json()).unwrap_or(Value::Null), info).await {
            self.log_guard_error(&e);
        }
        true
    }

    /// Profilwahl per Klick (Node `chooseProfile`): gespeichert und sofort im Status, umgesetzt vom nächsten Lauf.
    pub fn choose_profile(self: &Arc<Self>, choice: &str) -> Result<Value, String> {
        let (size, base, last_level, last_eff) = {
            let s = self.lock();
            let size = s
                .profile_info
                .as_ref()
                .map(|x| x.1)
                .unwrap_or_else(|| profile_for_size(s.last.as_ref().and_then(|l| l.get("totalMb")).and_then(Value::as_f64)));
            (
                size,
                s.profile_state.clone(),
                s.last.as_ref().and_then(|l| l.get("measuredLevel")).and_then(Value::as_str).map(str::to_string),
                s.last_effective.clone(),
            )
        };
        let data_dir = self.hooks.data_dir();
        let base = base.or_else(|| data_dir.as_deref().and_then(read_profile_state));
        let now_iso = iso(self.hooks.now());
        let core = base.as_ref().map(strip_effective);
        let st = choose_profile(core.as_ref(), choice, size, Some(&now_iso))?;
        if let Some(d) = &data_dir {
            let mut save = st.clone();
            save["effective"] = json!(last_eff);
            save["effectiveAt"] = Value::Null;
            if !write_profile_state(d, &save) {
                self.hooks.log("storage_profile_save_error", json!({"choice": choice}), "error");
                return Err("Speicherprofil nicht gespeichert (Datenverzeichnis nicht beschreibbar)".into());
            }
        }
        self.hooks.log("storage_profile_chosen", json!({"choice": choice, "base": st.get("base"), "mode": st.get("mode")}), "info");
        let dec =
            self.with_compression_floor(decide_profile(Some(&st), size, last_level.as_deref().unwrap_or("ok"), false, Some(&now_iso)));
        let pending = dec.effective != last_eff;
        {
            let mut s = self.lock();
            s.profile_state = Some(st.clone());
            s.profile_info = Some((dec, size, pending));
        }
        let pv = self.profile_view();
        if let Some(l) = self.lock().last.as_mut() {
            l["profile"] = pv;
        }
        self.request_check();
        Ok(st)
    }

    /// Lauf anfordern; läuft einer, danach sicher noch einmal.
    pub fn request_check(self: &Arc<Self>) {
        if self.running.load(Ordering::SeqCst) {
            self.recheck.store(true, Ordering::SeqCst);
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            me.check().await;
        });
    }

    /// Node `status()`.
    pub fn status(&self) -> Option<Value> {
        self.lock().last.clone()
    }

    /// Stufe aus dem freien Platz allein (`measuredLevel` des letzten Laufs), für alles, was Daten entfernt.
    pub fn measured_level(&self) -> Option<String> {
        self.lock().last.as_ref().and_then(|l| l["measuredLevel"].as_str().map(str::to_string))
    }

    fn stat_free(&self, p: &Path) -> Option<f64> {
        stat_path(p, self.fs.as_ref()).map(|m| m.free_mb)
    }

    /// Sofort-Messung ohne Datenbank: ist die Platte der Datenbank kritisch voll? (Node `isCritical`).
    pub fn is_critical(&self) -> bool {
        let container = self.hooks.is_container();
        let path = {
            let s = self.lock();
            s.last
                .as_ref()
                .and_then(|l| l["mounts"].as_array())
                .and_then(|a| a.iter().find(|m| m["roles"].as_array().is_some_and(|r| r.iter().any(|x| x == "db"))))
                .and_then(|m| m["paths"][0].as_str().map(PathBuf::from))
                .unwrap_or_else(|| {
                    if container {
                        if self.fs.exists(&self.db_volume_dir) { self.db_volume_dir.clone() } else { PathBuf::from("/") }
                    } else {
                        s.known_pg_data_dir.clone().or_else(|| self.hooks.data_dir()).unwrap_or_else(|| PathBuf::from("/"))
                    }
                })
        };
        stat_path(&path, self.fs.as_ref()).is_some_and(|m| {
            storage_stage(
                &StageInput { free_mb: m.free_mb, total_mb: m.total_mb, days_left: None, reserve_mb: 0.0, growth_known: false },
                "ok",
            ) == "kritisch"
        })
    }

    /// Ein Lauf (Node `check()`).
    pub fn check(self: &Arc<Self>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send + '_>> {
        Box::pin(async move {
            if self.running.swap(true, Ordering::SeqCst) {
                return self.status();
            }
            let out = self.check_inner().await;
            self.running.store(false, Ordering::SeqCst);
            if self.recheck.swap(false, Ordering::SeqCst) {
                let me = self.clone();
                tokio::spawn(async move {
                    me.check().await;
                });
            }
            out
        })
    }

    async fn check_inner(self: &Arc<Self>) -> Option<Value> {
        let h = self.hooks.clone();
        let container = h.is_container();
        let data_dir = h.data_dir();
        let mut pg_data_dir = None;
        if !container {
            pg_data_dir = h.pg_data_dir().await;
            if pg_data_dir.is_some() {
                self.lock().known_pg_data_dir = pg_data_dir.clone();
            }
        }
        let fs = self.fs.as_ref();
        let cands = mount_candidates(
            container,
            Some(data_dir.as_deref().unwrap_or(Path::new("/"))),
            pg_data_dir.as_deref(),
            Some(&self.db_volume_dir),
            fs,
        );
        let mounts = measure_mounts(&cands, fs);
        let db_unmeasured = !container && pg_data_dir.is_some() && mount_for(&mounts, "db").is_none();
        let primary: Option<Mount> =
            if db_unmeasured { None } else { mount_for(&mounts, "db").or_else(|| mount_for(&mounts, "data")).or(mounts.first()).cloned() };
        let dir = primary
            .as_ref()
            .and_then(|p| p.paths.first().cloned())
            .or_else(|| pg_data_dir.clone())
            .or_else(|| data_dir.clone())
            .unwrap_or_else(|| PathBuf::from("/"));
        let free_mb = primary.as_ref().map(|p| p.free_mb);
        let total_mb = primary.as_ref().map(|p| p.total_mb);
        let free_pct = primary.as_ref().and_then(|p| p.free_pct);
        let db = h.db();
        let now = h.now();
        let mut out = Self::initial_report(&db, now, &dir, free_pct, free_mb, total_mb, &mounts, db_unmeasured).await;
        let day = iso(now)[..10].to_string();
        let mut samples = read_samples(data_dir.as_deref());
        if data_dir.is_some() && !mounts.is_empty() && samples.last().and_then(|s| s["day"].as_str()) != Some(day.as_str()) {
            samples = record_sample(&samples, &day, &mounts, out["dbMb"].as_f64());
            write_samples(data_dir.as_deref(), &samples);
        }
        let role = if mount_for(&mounts, "db").is_some() { "db" } else { "data" };
        let growth = growth_mb_per_day(&samples, role);
        out["growthMbPerDay"] = growth.map(js_num).unwrap_or(Value::Null);
        let base_name = self.base_profile_name();
        let max_wal = profile(&base_name).map(|p| p.max_wal_mb as f64).unwrap_or(1024.0);
        let reserve = capped_reserve_mb(reserve_mb(container, max_wal), total_mb.unwrap_or(f64::NAN));
        out["reserveMb"] = js_num(reserve);
        let days = reach_days(free_mb, reserve, growth);
        out["daysLeft"] = days.map(js_num).unwrap_or(Value::Null);
        let prev_level = self.lock().last.as_ref().and_then(|l| l["level"].as_str().map(str::to_string));
        let prev_measured = self.measured_level();
        let stage = StageInput {
            free_mb: free_mb.unwrap_or(f64::NAN),
            total_mb: total_mb.unwrap_or(f64::NAN),
            days_left: days,
            reserve_mb: reserve,
            growth_known: growth.is_some(),
        };
        let level = storage_stage(&stage, prev_level.as_deref().unwrap_or("ok"));
        let measured = measured_stage(&stage, level, prev_measured.as_deref().unwrap_or("ok"));
        out["level"] = json!(level);
        out["measuredLevel"] = json!(measured);
        if level == "ok" {
            self.lock().compress_fail = None;
        }
        let mut probe: Option<Probe> = None;
        if let Some(db) = &db {
            let db = db.as_ref();
            let r: Result<(), String> = async {
                probe = self.evaluate_compression(db).await;
                self.retune_if_due(db, &mut probe, now).await;
                let ts = match &probe {
                    Some(p) => p.timescale,
                    None => !db
                        .query("SELECT 1 FROM pg_extension WHERE extname = 'timescaledb'", &[])
                        .await
                        .map_err(|e| e.message)?
                        .rows
                        .is_empty(),
                };
                if !db_unmeasured && self.decide(db, total_mb, measured, data_dir.as_deref()).await {
                    probe = self.evaluate_compression(db).await.or(probe.take());
                    self.decide(db, total_mb, measured, data_dir.as_deref()).await;
                }
                let usable = probe.as_ref().is_some_and(|p| p.usable);
                let big = if ts && usable { largest_uncompressed_chunk_mb(db).await } else { 0.0 };
                out["largestUncompressedMb"] = js_num(big);
                let free = free_mb.unwrap_or(f64::NAN);
                if let (false, Some(p)) = (db_unmeasured, primary.as_ref())
                    && (measured == "kritisch" || (measured == "wenig" && free < 2.0 * big))
                    && let Err(e) = self.emergency_free(db, ts, &mut out, p, total_mb.unwrap_or(f64::NAN), big).await
                {
                    push_action(&mut out, json!({"action": "emergency_raw", "error": err_text(&e)}));
                    self.log_guard_error(&e);
                }
                let ppath = primary.as_ref().and_then(|p| p.paths.first().cloned()).unwrap_or_else(|| PathBuf::from("/"));
                self.compress_under_pressure(db, ts, big, free, level, &probe, &ppath, &mut out).await;
                // Der Job braucht Platz wie `compress_under_pressure`; ungemessen oder in der Notlage bleibt sein Termin.
                if probe.as_ref().is_some_and(|p| p.reason == Some("job_failing"))
                    && primary.is_some()
                    && measured != "kritisch"
                    && self.stat_free(&ppath).is_some_and(|f| f >= 2.0 * big)
                {
                    self.kick_failed_job(db).await;
                }
                let eff = profile(&self.lock().last_effective.clone());
                let tier1m = if self.no_compression() {
                    Some(NO_COMPRESSION_TIER1M_KEEP_DAYS as f64)
                } else {
                    eff.as_ref().and_then(|p| p.tier1m_keep_days.map(f64::from))
                };
                let raw_keep = eff.as_ref().and_then(|p| p.raw_keep_days).map(f64::from);
                self.merge_if_due(db, &probe, raw_keep, &eff, &day, db_unmeasured, level, &ppath, total_mb, usable, &mut out).await;
                self.run_retention(db, ts, raw_keep, tier1m, &day, db_unmeasured, &eff, &mut out).await;
                self.drop_raw_if_still_critical(db, ts, measured, &ppath, free_mb, total_mb, reserve, growth, free_pct, &mut out).await;
                Ok(())
            }
            .await;
            if let Err(e) = r {
                self.log_guard_error(&e);
            }
        }
        out["compression"] = self.compression_status();
        out["profile"] = self.profile_view();
        if let (Some(db), false) = (&db, db_unmeasured) {
            out["db"] = db_breakdown(db.as_ref(), probe.as_ref()).await;
        }
        self.publish_storage_warnings(&out, &primary, level, db_unmeasured, &pg_data_dir);
        self.finish_check(&out, (level, prev_level.as_deref()), (measured, prev_measured.as_deref()));
        Some(out)
    }

    /// Grundbericht der Plattenprüfung: Messwerte je Mount, Datenbankgröße; Wachstum, Reserve und Stufe füllt der Aufrufer nach.
    #[allow(clippy::too_many_arguments)]
    async fn initial_report(
        db: &Option<Arc<dyn Pool>>,
        now: i64,
        dir: &Path,
        free_pct: Option<f64>,
        free_mb: Option<f64>,
        total_mb: Option<f64>,
        mounts: &[Mount],
        db_unmeasured: bool,
    ) -> Value {
        let mut out = json!({
            "at": iso(now), "dir": dir.to_string_lossy(), "freePct": free_pct.map(js_num), "freeMb": free_mb.map(js_num), "totalMb": total_mb.map(js_num),
            "level": "unbekannt", "measuredLevel": "unbekannt", "dbMb": null, "actions": [], "compression": null,
            "mounts": mounts.iter().map(|m| {
                let mut j = m.to_json();
                j["level"] = json!(storage_stage(&StageInput { free_mb: m.free_mb, total_mb: m.total_mb, days_left: None, reserve_mb: 0.0, growth_known: false }, "ok"));
                j
            }).collect::<Vec<_>>(),
            "growthMbPerDay": null, "daysLeft": null, "reserveMb": null, "profile": null,
        });
        if db_unmeasured {
            out["dbUnmeasured"] = json!(true);
        }
        if let Some(db) = &db
            && let Ok(r) = db.query("SELECT pg_database_size(current_database()) AS b", &[]).await
            && let Some(b) = num(r.scalar("b"))
        {
            out["dbMb"] = js_num((b / 1_048_576.0 + 0.5).floor());
        }
        out
    }

    /// Basisprofil, nach dem die Reserve bemessen wird (gespeicherter Zustand, sonst Entscheidung, sonst zuletzt wirksames).
    fn base_profile_name(&self) -> String {
        let s = self.lock();
        s.profile_state
            .as_ref()
            .and_then(|p| p["base"].as_str().map(str::to_string))
            .or_else(|| s.profile_info.as_ref().map(|i| i.0.base.clone()))
            .unwrap_or_else(|| s.last_effective.clone())
    }

    /// Stößt bei „Kompression nicht aktiv“ einmal je Zeitfenster die Neu-Abstimmung des Profils an.
    async fn retune_if_due(&self, db: &dyn Pool, probe: &mut Option<Probe>, now: i64) {
        let h = &self.hooks;
        let retune_due = h.has_profile_change() && self.lock().retune_at.is_none_or(|t| now.saturating_sub(t) >= RETUNE_EVERY_MS);
        if self.lock().compression.reason == Some("not_enabled") && retune_due {
            self.lock().retune_at = Some(now);
            let eff = self.lock().last_effective.clone();
            let mut info = self.profile_view();
            info["from"] = json!(eff);
            info["retune"] = json!(true);
            match h.on_profile_change(profile(&eff).map(|p| p.to_json()).unwrap_or(Value::Null), info).await {
                Ok(()) => *probe = self.evaluate_compression(db).await.or(probe.take()),
                Err(e) => self.log_guard_error(&e),
            }
        }
    }

    /// Fasst höchstens einmal je Tag Chunks zusammen (nur Timescale, mit Rohdaten-Aufbewahrung, bei „ok“/„knapp“).
    #[allow(clippy::too_many_arguments)]
    async fn merge_if_due(
        &self,
        db: &dyn Pool,
        probe: &Option<Probe>,
        raw_keep: Option<f64>,
        eff: &Option<StorageProfile>,
        day: &str,
        db_unmeasured: bool,
        level: &str,
        ppath: &Path,
        total_mb: Option<f64>,
        usable: bool,
        out: &mut Value,
    ) {
        let merge_due = self.lock().merge_day.as_deref() != Some(day);
        if probe.as_ref().is_some_and(|p| p.timescale)
            && raw_keep.is_some()
            && merge_due
            && !db_unmeasured
            && (level == "ok" || level == "knapp")
        {
            self.lock().merge_day = Some(day.to_string());
            if let Err(e) = self
                .merge_chunks(
                    db,
                    eff.as_ref().map(|p| p.name.clone()).unwrap_or_default(),
                    out,
                    ppath,
                    total_mb.unwrap_or(f64::NAN),
                    usable,
                )
                .await
            {
                push_action(out, json!({"action": "merge_chunks", "error": err_text(&e)}));
                self.log_guard_error(&e);
            }
        }
    }

    /// Wirft Rohdaten ab, wenn es nach allen anderen Schritten immer noch kritisch ist.
    #[allow(clippy::too_many_arguments)]
    async fn drop_raw_if_still_critical(
        &self,
        db: &dyn Pool,
        ts: bool,
        level: &str,
        ppath: &Path,
        free_mb: Option<f64>,
        total_mb: Option<f64>,
        reserve: f64,
        growth: Option<f64>,
        free_pct: Option<f64>,
        out: &mut Value,
    ) {
        let free_now = self.stat_free(ppath).or(free_mb);
        let still = storage_stage(
            &StageInput {
                free_mb: free_now.unwrap_or(f64::NAN),
                total_mb: total_mb.unwrap_or(f64::NAN),
                reserve_mb: reserve,
                growth_known: growth.is_some(),
                days_left: reach_days(free_now, reserve, growth),
            },
            "ok",
        ) == "kritisch";
        if level == "kritisch"
            && out.get("emergencyRecovered").is_none()
            && still
            && let Err(e) = self.drop_raw(db, ts, out, free_pct).await
        {
            push_action(out, json!({"action": "drop_raw", "error": err_text(&e)}));
            self.log_guard_error(&e);
        }
    }

    /// Meldet Stufen-Wechsel (Log, Hook, Benachrichtigung) und merkt den Bericht als letzten Stand. `level`/`measured`:
    /// je (jetzt, vorher). Eine Benachrichtigung gibt es ab „wenig“, auch wenn aus der Hochrechnung echter Mangel wird.
    fn finish_check(self: &Arc<Self>, out: &Value, level: (&str, Option<&str>), measured: (&str, Option<&str>)) {
        let h = &self.hooks;
        if out.get("emergencyPending").is_some() {
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                me.request_check();
            });
        }
        self.lock().last = Some(out.clone());
        let changed = |(now, prev): (&str, Option<&str>)| Some(now) != prev;
        let rises = |(now, prev): (&str, Option<&str>)| {
            stage_rank(now) >= stage_rank("wenig") && stage_rank(now) > stage_rank(prev.unwrap_or("ok"))
        };
        if changed(measured) {
            h.on_stage_change(measured.0, measured.1, out);
        }
        if changed(level) || changed(measured) {
            h.log(
                "storage_level",
                json!({"level": level.0, "measuredLevel": measured.0, "freePct": out["freePct"], "freeMb": out["freeMb"], "dbMb": out["dbMb"], "daysLeft": out["daysLeft"]}),
                if level.0 == "ok" { "info" } else { "warn" },
            );
        }
        if rises(level) || rises(measured) {
            let forecast = is_forecast(out);
            let critical = level.0 == "kritisch";
            h.log(
                if forecast { "storage_forecast" } else { "storage_space_error" },
                json!({"level": level.0, "freePct": out["freePct"], "freeMb": out["freeMb"], "totalMb": out["totalMb"], "daysLeft": out["daysLeft"],
                    "growthMbPerDay": out["growthMbPerDay"], "profile": out["profile"]["effective"], "compression": out["compression"]["ok"]}),
                if critical { "error" } else { "warn" },
            );
            let title = if forecast { "DVhub: Speicher wird voraussichtlich voll".into() } else { format!("DVhub: Speicher {}", level.0) };
            h.notify(json!({"event": "storage_level", "level": if critical { "critical" } else { "warning" }, "title": title, "body": self.storage_warning_text(out)}));
        }
    }

    /// Setzt die Warnungen „storage_other“ (andere Platten) und „storage“ (Datenbank-Platte) aus dem Prüfbericht.
    fn publish_storage_warnings(
        &self,
        out: &Value,
        primary: &Option<Mount>,
        level: &str,
        db_unmeasured: bool,
        pg_data_dir: &Option<PathBuf>,
    ) {
        let h = &self.hooks;
        let others: Vec<&Value> = out["mounts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|m| {
                        m["key"].as_str() != primary.as_ref().map(|p| p.key.as_str())
                            && matches!(m["level"].as_str(), Some("wenig" | "kritisch"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let other_msg = (!others.is_empty()).then(|| {
            others
                .iter()
                .map(|m| {
                    let roles = m["roles"]
                        .as_array()
                        .map(|r| r.iter().filter_map(Value::as_str).map(role_label).collect::<Vec<_>>().join(" + "))
                        .unwrap_or_default();
                    format!(
                        "{roles} {}: {} % frei ({} MB)",
                        m["level"].as_str().unwrap_or_default(),
                        num_text(&m["freePct"]),
                        num_text(&m["freeMb"])
                    )
                })
                .collect::<Vec<_>>()
                .join("; ")
                + ". DVhub kann dort selbst nichts freigeben — Protokolle, alte Docker-Images oder andere Dateien prüfen."
        });
        let sev = if others.iter().any(|m| m["level"] == "kritisch") { "error" } else { "warn" };
        h.set_warning("storage_other", other_msg, sev);
        if db_unmeasured {
            h.set_warning(
                "storage",
                Some(format!(
                    "Datenbank-Platte nicht messbar ({}): DVhub räumt in der Datenbank nichts auf, bis sie wieder messbar ist.",
                    pg_data_dir.as_deref().map(|p| p.to_string_lossy().to_string()).unwrap_or_default()
                )),
                "warn",
            );
        } else if level == "ok" || level == "unbekannt" {
            h.set_warning("storage", None, "warn");
        } else {
            h.set_warning("storage", Some(self.storage_warning_text(out)), if level == "kritisch" { "error" } else { "warn" });
        }
    }

    /// Rohdaten- und 1-Minuten-Aufbewahrung (einmal je Tag), danach der Platzbericht.
    #[allow(clippy::too_many_arguments)]
    async fn run_retention(
        &self,
        db: &dyn Pool,
        ts: bool,
        raw_keep: Option<f64>,
        tier1m: Option<f64>,
        day: &str,
        db_unmeasured: bool,
        eff: &Option<StorageProfile>,
        out: &mut Value,
    ) {
        let h = &self.hooks;
        if let Some(keep) = raw_keep.filter(|_| self.lock().raw_retention_day.as_deref() != Some(day) && !db_unmeasured) {
            if !h.raw_consumers_ready() {
                push_action(out, json!({"action": "retain_raw", "deferred": "raw_backfills"}));
            } else {
                self.lock().raw_retention_day = Some(day.to_string());
                if let Err(e) = self.profile_retention(db, ts, keep, eff.as_ref().map(|p| p.name.clone()).unwrap_or_default(), out).await {
                    push_action(out, json!({"action": "retain_raw", "error": err_text(&e)}));
                    self.log_guard_error(&e);
                }
            }
        }
        if let Some(keep) = tier1m.filter(|k| *k > 0.0 && self.lock().retention_day.as_deref() != Some(day) && !db_unmeasured) {
            self.lock().retention_day = Some(day.to_string());
            let older_than = Some(h.now() - (keep * 86_400_000.0) as i64);
            let pruned = match self.clock_fits_data(db).await {
                Ok(true) => prune_one_minute_tier(db, older_than, 20_000, 500).await.map_err(|e| e.message),
                Ok(false) => {
                    push_action(out, json!({"action": "retain_1m", "deferred": "clock"}));
                    return;
                }
                Err(e) => Err(e),
            };
            match pruned {
                Ok(r) => {
                    let dropped = r["droppedChunks"].as_f64().unwrap_or(0.0) + r["deletedRows"].as_f64().unwrap_or(0.0);
                    if !r["cutoff"].is_null() && dropped > 0.0 {
                        push_action(
                            out,
                            json!({"action": "retain_1m", "keepDays": js_num(keep), "before": r["cutoff"], "droppedChunks": r["droppedChunks"], "deletedRows": r["deletedRows"]}),
                        );
                        h.log("storage_tier1m_retention", json!({"keepDays": js_num(keep), "before": r["cutoff"]}), "info");
                    }
                }
                Err(e) => {
                    push_action(out, json!({"action": "retain_1m", "error": err_text(&e)}));
                    self.log_guard_error(&e);
                }
            }
        }
    }

    /// Komprimiert bei Platzmangel alle Chunks, sofern der Platz für den größten reicht.
    #[allow(clippy::too_many_arguments)]
    async fn compress_under_pressure(
        &self,
        db: &dyn Pool,
        ts: bool,
        big: f64,
        free: f64,
        level: &str,
        probe: &Option<Probe>,
        ppath: &Path,
        out: &mut Value,
    ) {
        if level != "ok" && level != "unbekannt" {
            let can = probe.as_ref().map(|p| p.usable).unwrap_or(true);
            let free_now = self.stat_free(ppath).unwrap_or(free);
            if ts && can && big > 0.0 && free_now < 2.0 * big {
                push_action(
                    out,
                    json!({"action": "compress", "skipped": "no_space", "freeMb": js_num(free_now), "needMb": js_num(2.0 * big)}),
                );
            } else if ts && can {
                match self.compress_all(db, ppath, big, out).await {
                    Ok(n) => {
                        push_action(out, json!({"action": "compress", "chunks": n}));
                        let had = self.lock().compress_fail.take().is_some();
                        if had && self.lock().compression.reason == Some("compress_failed") {
                            self.apply_compression_issue(None, probe.as_ref().and_then(|p| p.edition.clone()), false);
                        }
                    }
                    Err(msg) => {
                        let msg = err_text(&msg);
                        push_action(out, json!({"action": "compress", "error": msg}));
                        self.log_guard_error(&msg);
                        self.lock().compress_fail = Some(msg.clone());
                        let r = self.lock().compression.reason;
                        if r.is_none() || r == Some("compress_failed") {
                            self.apply_compression_issue(
                                Some(Issue { reason: "compress_failed", detail: Some(msg) }),
                                probe.as_ref().and_then(|p| p.edition.clone()),
                                false,
                            );
                        }
                    }
                }
            }
        }
    }

    async fn compress_all(&self, db: &dyn Pool, ppath: &Path, big: f64, out: &mut Value) -> Result<u32, String> {
        let list = db
            .query(
                "SELECT format('%I.%I', chunk_schema, chunk_name) AS c
                  FROM timescaledb_information.chunks WHERE hypertable_name = 'timeseries_samples'
                    AND NOT is_compressed AND range_end < now() - INTERVAL '1 day' ORDER BY range_start",
                &[],
            )
            .await
            .map_err(|e| e.message)?
            .rows;
        let mut n = 0;
        for row in list {
            let f = self.stat_free(ppath);
            if let Some(f) = f.filter(|f| big > 0.0 && *f < 2.0 * big) {
                push_action(out, json!({"action": "compress", "skipped": "no_space", "freeMb": js_num(f), "needMb": js_num(2.0 * big)}));
                break;
            }
            match db
                .query("SELECT compress_chunk($1::regclass, if_not_compressed => true)", &[row.get("c").cloned().unwrap_or(Value::Null)])
                .await
            {
                Ok(_) => n += 1,
                Err(e) if e.message.to_lowercase().contains("already compressed") => continue,
                Err(e) => return Err(e.message),
            }
        }
        Ok(n)
    }

    fn storage_warning_text(&self, out: &Value) -> String {
        const MORE_SPACE: &str = "Speicher erweitern: USB-Stick oder SD-Karte als Datenspeicher einrichten.";
        let reach = out["daysLeft"].as_f64().map(|d| match (d + 0.5).floor() {
            n if n < 1.0 => "bei gleichem Zuwachs voll in weniger als einem Tag".to_string(),
            1.0 => "bei gleichem Zuwachs voll in etwa einem Tag".to_string(),
            n => format!("bei gleichem Zuwachs voll in etwa {n} Tagen"),
        });
        if let Some(reach) = reach.as_ref().filter(|_| is_forecast(out)) {
            let free = format!("{:.1}", out["freeMb"].as_f64().unwrap_or(0.0) / 1024.0).replace('.', ",");
            return format!("Speicher: {reach} ({free} GB frei). {MORE_SPACE}");
        }
        let actions = out["actions"].as_array().cloned().unwrap_or_default();
        let dropped = actions.iter().find(|a| a["action"] == "drop_raw" && a.get("error").is_none());
        let reason = self.lock().compression.reason;
        let compresses = matches!(reason, None | Some("no_policy" | "job_failing" | "timescale_too_old"));
        let p = &out["profile"];
        let mut s = format!(
            "Speicher {}: {} % frei ({} MB)",
            out["level"].as_str().unwrap_or_default(),
            num_text(&out["freePct"]),
            num_text(&out["freeMb"])
        );
        if let Some(reach) = reach {
            s.push_str(&format!(", {reach}"));
        }
        s.push_str(". ");
        s.push_str(&match dropped {
            Some(d) => format!("5-s-Rohwerte älter als {} Tage wurden entfernt — 15-min-Werte bleiben. ", num_text(&d["keepDays"])),
            None if compresses => "Ältere Messwerte werden früher komprimiert. ".into(),
            None => "Messwerte werden nicht komprimiert. ".into(),
        });
        if p["temporary"] == json!(true) {
            let label = p["effective"].as_str().and_then(profile).map(|x| x.label).unwrap_or_default();
            s.push_str(&format!("Speicherprofil vorübergehend „{label}“. "));
        }
        let em: Vec<&Value> =
            actions.iter().filter(|a| a["action"] == "emergency_raw" && !a["day"].is_null() && a.get("error").is_none()).collect();
        if !em.is_empty() {
            let days: Vec<&str> = actions
                .iter()
                .filter(|a| a["action"] == "emergency_raw" && !a["day"].is_null())
                .filter_map(|a| a["day"].as_str())
                .collect();
            s.push_str(&format!("Notfall: älteste Rohwerte entfernt ({})", days.join(", ")));
            s.push_str(if em.iter().any(|a| a["aggregated"] != json!(true)) {
                " — dabei gingen auch die 1-min-Werte verloren, nur die 15-min-Werte blieben. "
            } else {
                ", vorher zu 1-min- und 15-min-Werten verdichtet. "
            });
        }
        if actions.iter().any(|a| a["mode"] == "delete" && a.get("error").is_none()) {
            s.push_str("Ohne TimescaleDB nutzt die Datenbank den frei gewordenen Platz nur für neue Messwerte; an die Festplatte zurück gibt ihn erst eine Wartung (VACUUM FULL, sperrt die Datenbank kurz) — dafür bitte den Support kontaktieren. ");
        }
        s.push_str(MORE_SPACE);
        s
    }

    async fn merge_chunks(
        &self,
        db: &dyn Pool,
        prof: String,
        out: &mut Value,
        ppath: &Path,
        total_mb: f64,
        compress: bool,
    ) -> Result<(), String> {
        let before = self.hooks.now() - MERGE_AFTER_DAYS * 86_400_000;
        if small_chunks_before(db, before).await.map_err(|e| e.message)? <= PRUNE_CHUNKS_PER_TX {
            return Ok(());
        }
        let fs = self.fs.clone();
        let p = ppath.to_path_buf();
        let wenig = fallback_thresholds(total_mb).1;
        let has_room =
            move |need: f64| stat_path(&p, fs.as_ref()).map(|m| m.free_mb).is_some_and(|f| f.is_finite() && f - need > 1.25 * wenig);
        let r = merge_small_chunks(db, before, compress, &has_room).await.map_err(|e| e.message)?;
        if r["merged"].as_u64().unwrap_or(0) == 0 && r.get("stopped").is_none() {
            return Ok(());
        }
        let mut info = json!({"before": r["before"], "merged": r["merged"]});
        if r.get("stopped").is_some() {
            info["stopped"] = r["stopped"].clone();
            info["needMb"] = r["needMb"].clone();
        }
        let mut a = json!({"action": "merge_chunks"});
        merge_into(&mut a, &info);
        push_action(out, a);
        let mut l = json!({"profile": prof});
        merge_into(&mut l, &info);
        self.hooks.log("storage_chunks_merged", l, "info");
        Ok(())
    }

    /// Passt die Uhr zu den Daten ([`clock_fits`], A-P11-35)? Ohne Stand der Datenstufen löscht ohnehin nichts.
    async fn clock_fits_data(&self, db: &dyn Pool) -> Result<bool, String> {
        if raw_compacted_until(db).await.map_err(|e| e.message)?.is_none() {
            return Ok(true);
        }
        clock_fits(db, self.hooks.now()).await.map_err(|e| e.message)
    }

    async fn profile_retention(&self, db: &dyn Pool, ts: bool, keep: f64, prof: String, out: &mut Value) -> Result<(), String> {
        let now = self.hooks.now();
        let Some(cutoff) = raw_prune_cutoff(keep, now, raw_compacted_until(db).await.map_err(|e| e.message)?) else { return Ok(()) };
        let oldest = oldest_live_raw_days(db).await.map_err(|e| e.message)?;
        match oldest {
            Some(o) if (now as f64 - o * 86_400_000.0) < cutoff as f64 => {}
            _ => return Ok(()),
        }
        if !self.clock_fits_data(db).await? {
            push_action(out, json!({"action": "retain_raw", "deferred": "clock"}));
            self.hooks.log("storage_retention_deferred_clock", json!({"profile": prof, "now": iso(now)}), "warn");
            return Ok(());
        }
        let r = prune_raw_before(db, cutoff, ts, false).await.map_err(|e| e.message)?;
        let mut a = json!({"action": "retain_raw", "keepDays": js_num(keep), "before": r["before"], "mode": r["mode"]});
        if r["mode"] == "delete" {
            a["rows"] = r["rows"].clone();
            a["vacuumed"] = r["vacuumed"].clone();
        }
        push_action(out, a);
        self.hooks.log("storage_raw_retention", json!({"profile": prof, "keepDays": js_num(keep), "before": r["before"]}), "info");
        Ok(())
    }

    #[allow(clippy::explicit_counter_loop)] // `removed` zählt nur erfolgreiche Einheiten
    async fn emergency_free(
        &self,
        db: &dyn Pool,
        ts: bool,
        out: &mut Value,
        primary: &Mount,
        total_mb: f64,
        big: f64,
    ) -> Result<(), String> {
        let h = &self.hooks;
        let deadline = h.now() + EMERGENCY_BUDGET_MS;
        let floor = h.now() - EMERGENCY_KEEP_DAYS * 86_400_000;
        let target = (fallback_thresholds(total_mb).1 * 1.25).max(2.0 * big);
        let mut removed = 0;
        for _ in 0..EMERGENCY_MAX_UNITS {
            let free = primary.paths.first().and_then(|p| self.stat_free(p));
            match free {
                Some(f) if f.is_finite() && f >= target => {
                    if removed > 0 {
                        out["emergencyRecovered"] = json!(true);
                    }
                    break;
                }
                Some(f) if f.is_finite() => {}
                _ => break,
            }
            let free = free.unwrap_or(f64::NAN);
            if h.now() >= deadline {
                out["emergencyPending"] = json!(true);
                break;
            }
            let unit = oldest_raw_unit(db, ts).await.map_err(|e| e.message)?;
            let Some((from, to)) = unit.filter(|(_, to)| *to <= floor) else {
                push_action(out, json!({"action": "emergency_raw", "stopped": "keep_30_days"}));
                break;
            };
            let day = iso(from)[..10].to_string();
            let mut aggregated = false;
            if let Some(r) = h.aggregate_range(from, to).await {
                match r {
                    Ok(()) => aggregated = true,
                    Err(e) => h.log("storage_emergency_aggregate_skipped", json!({"day": day, "error": err_text(&e)}), "warn"),
                }
            }
            if !aggregated && !has_15m_for(db, from, to).await.map_err(|e| e.message)? {
                push_action(out, json!({"action": "emergency_raw", "stopped": "no_15m", "day": day}));
                h.log(
                    "storage_emergency_blocked_error",
                    json!({"day": day, "reason": "weder verdichtbar noch 15-min-Werte vorhanden"}),
                    "error",
                );
                break;
            }
            let r = prune_raw_before(db, to, ts, free < EMERGENCY_LOW_SPACE_MB).await.map_err(|e| e.message)?;
            removed += 1;
            let mut a = json!({"action": "emergency_raw", "day": day, "until": iso(to), "aggregated": aggregated, "mode": r["mode"]});
            if let Some(re) = r.get("restoreError") {
                a["restoreError"] = re.clone();
                h.log("storage_keep_restore_error", json!({"day": day, "kept": r.get("kept"), "error": re}), "error");
                // Rückschreiben gescheitert: Notbereinigung sofort beenden, keine weiteren Blöcke anfassen (V-DB P1).
                push_action(out, a);
                break;
            }
            push_action(out, a);
            if !aggregated {
                h.log("storage_raw_without_1m_error", json!({"day": day, "until": iso(to)}), "error");
            } else {
                h.log("storage_emergency_raw", json!({"day": day, "until": iso(to)}), "warn");
            }
        }
        Ok(())
    }

    async fn drop_raw(&self, db: &dyn Pool, ts: bool, out: &mut Value, free_pct: Option<f64>) -> Result<(), String> {
        let Some(keep) = next_keep_days(oldest_live_raw_days(db).await.map_err(|e| e.message)?) else { return Ok(()) };
        let Some(cutoff) = raw_prune_cutoff(keep, self.hooks.now(), raw_compacted_until(db).await.map_err(|e| e.message)?) else {
            return Ok(());
        };
        let r = prune_raw_before(db, cutoff, ts, false).await.map_err(|e| e.message)?;
        let mut a = json!({"action": "drop_raw", "keepDays": js_num(keep), "before": r["before"], "mode": r["mode"]});
        if r["mode"] == "delete" {
            a["rows"] = r["rows"].clone();
            a["vacuumed"] = r["vacuumed"].clone();
        }
        push_action(out, a);
        self.hooks.log(
            "storage_raw_dropped",
            json!({"keepDays": js_num(keep), "before": r["before"], "freePct": free_pct.map(js_num)}),
            "warn",
        );
        Ok(())
    }
}

/// Kommt die angezeigte Stufe aus der Hochrechnung, also nicht aus dem freien Platz?
fn is_forecast(out: &Value) -> bool {
    let rank = |k: &str| stage_rank(out[k].as_str().unwrap_or_default());
    rank("level") > rank("measuredLevel")
}

fn strip_effective(v: &Value) -> Value {
    let mut m = v.as_object().cloned().unwrap_or_default();
    m.remove("effective");
    m.remove("effectiveAt");
    Value::Object(m)
}

fn compression_view(c: &Compression) -> Value {
    json!({
        "ok": c.reason.is_none(), "keepsUp": c.keeps_up, "reason": c.reason, "label": c.reason.and_then(reason_text),
        "detail": c.detail, "edition": c.edition, "checkedAt": c.checked_at,
    })
}

fn push_action(out: &mut Value, a: Value) {
    if let Some(l) = out["actions"].as_array_mut() {
        l.push(a);
    }
}

fn merge_into(a: &mut Value, b: &Value) {
    if let (Some(x), Some(y)) = (a.as_object_mut(), b.as_object()) {
        for (k, v) in y {
            x.insert(k.clone(), v.clone());
        }
    }
}

fn num_text(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Number(n) => n.as_f64().map(crate::sql::js_number_string).unwrap_or_else(|| n.to_string()),
        other => other.as_str().map(str::to_string).unwrap_or_else(|| other.to_string()),
    }
}

/// Größen für die Karte „Speicher“ (Node `dbBreakdown`).
pub async fn db_breakdown(db: &dyn Sql, probe: Option<&Probe>) -> Value {
    let mb = |b: Option<f64>| b.filter(|x| x.is_finite()).map(|x| js_num((x / 1_048_576.0 + 0.5).floor())).unwrap_or(Value::Null);
    let mut out =
        json!({"samplesMb": null, "compressedChunks": null, "chunks": null, "rawBeforeMb": null, "rawAfterMb": null, "tables": {}});
    let ts = probe.is_some_and(|p| p.timescale);
    let hyper = ts && probe.is_some_and(|p| p.reason != Some("no_hypertable"));
    let q = if hyper {
        "SELECT hypertable_size('timeseries_samples') AS b"
    } else {
        "SELECT pg_total_relation_size('timeseries_samples') AS b"
    };
    if let Ok(r) = db.query(q, &[]).await {
        out["samplesMb"] = mb(num(r.scalar("b")));
    }
    if hyper
        && probe.is_some_and(|p| p.edition.as_deref() == Some("timescale") && p.reason != Some("not_enabled"))
        && let Ok(r) = db
            .query(
                "SELECT count(*) FILTER (WHERE compression_status = 'Compressed') AS c, count(*) AS n,
            sum(before_compression_total_bytes) AS b, sum(after_compression_total_bytes) AS a
          FROM chunk_compression_stats('timeseries_samples')",
                &[],
            )
            .await
    {
        let row = r.rows.into_iter().next().unwrap_or_default();
        out["compressedChunks"] = js_num(num(row.get("c")).unwrap_or(0.0));
        out["chunks"] = js_num(num(row.get("n")).unwrap_or(0.0));
        out["rawBeforeMb"] = mb(num(row.get("b")));
        out["rawAfterMb"] = mb(num(row.get("a")));
    }
    let mut tables = Map::new();
    if let Ok(r) = db
        .query(
            "SELECT c.relname AS t, pg_total_relation_size(c.oid) AS b FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
          AND c.relname IN ('energy_slots_15m', 'control_events', 'audit_log', 'optimizer_run_series', 'optimizer_runs')",
            &[],
        )
        .await
    {
        for row in r.rows {
            if let Some(t) = row.get("t").and_then(Value::as_str) {
                tables.insert(t.into(), mb(num(row.get("b"))));
            }
        }
    }
    for t in ["timeseries_samples_1m", "timeseries_samples_15m"] {
        let q = if ts {
            format!("SELECT COALESCE(hypertable_size('{t}'), pg_total_relation_size('{t}')) AS b")
        } else {
            format!("SELECT pg_total_relation_size('{t}') AS b")
        };
        if let Ok(r) = db.query(&q, &[]).await {
            tables.insert(t.into(), mb(num(r.scalar("b"))));
        }
    }
    out["tables"] = Value::Object(tables);
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn stufen_und_texte_wie_node() {
        assert_eq!(storage_level(f64::NAN), "unbekannt");
        assert_eq!(storage_level(4.9), "kritisch");
        assert_eq!(storage_level(9.9), "wenig");
        assert_eq!(storage_level(19.9), "knapp");
        assert_eq!(storage_level(20.0), "ok");
        assert_eq!(next_keep_days(Some(400.0)), Some(365.0));
        assert_eq!(next_keep_days(Some(100.0)), Some(90.0));
        assert_eq!(next_keep_days(Some(30.0)), None);
        assert_eq!(next_keep_days(None), None);
        assert_eq!(tuning_compression_issue(Some(&json!({"skipped": "apache"}))), Some(Issue { reason: "apache", detail: None }));
        assert_eq!(tuning_compression_issue(Some(&json!({"deferred": true}))).map(|i| i.reason), Some("not_enabled"));
        assert_eq!(tuning_compression_issue(Some(&json!({"changed": []}))), None);
        let t = compression_warning_text(
            "apache",
            None,
            Some(&json!({"result": "failed", "at": "2026-11-23T10:00:00Z", "error": "kaputt"})),
            false,
            false,
        );
        assert!(t.starts_with(
            "Datenbank ohne Kompression: TimescaleDB läuft in der Apache-Edition, die keine Kompression kann. Die Datenbank wächst"
        ));
        assert!(t.contains("Der letzte Versuch am 23.11.2026 ist gescheitert: kaputt. "));
        assert!(compression_warning_text("x", Some("d"), None, true, false).ends_with("(d). Die Datenbank wächst dadurch um etwa 110–230 MB pro Tag statt um wenige MB und kann eine kleine Festplatte in wenigen Wochen füllen. Bitte den DVhub-Support kontaktieren."));
    }

    #[test]
    fn timescale_zu_alt_fuer_postgresql() {
        for pg in [150_020.0, 160_016.0, 170_012.0, 180_007.0] {
            for v in ["1.7.5", "2.26.9", "2.27.2", "2.28.4", "2.29.2", "2.30.2", "2.31.1", "2.32.0", "2.32.0-dev"] {
                assert!(timescale_too_old(v, pg), "{v} {pg}");
            }
            for v in ["2.27.3", "2.28.5", "2.29.3", "2.30.3", "2.31.2", "2.32.1", "2.32.3", "2.33.0", "3.0.0", "", "unbekannt"] {
                assert!(!timescale_too_old(v, pg), "{v} {pg}");
            }
        }
        assert!(!timescale_too_old("2.30.2", 170_011.0));
        // „ab“, nicht „genau“: die nächsten PostgreSQL-Fassungen haben die Prüfung auch.
        for pg in [150_021.0, 160_017.0, 170_013.0, 180_008.0] {
            assert!(timescale_too_old("2.30.2", pg), "{pg}");
            assert!(!timescale_too_old("2.32.1", pg), "{pg}");
        }
        for pg in [150_019.0, 160_015.0, 180_006.0] {
            assert!(!timescale_too_old("2.30.2", pg), "{pg}");
        }
    }

    /// Issue #57: Von der Community-Edition ist nur die Rede, wenn die Apache-Edition läuft.
    #[test]
    fn umstellung_nur_bei_apache() {
        for r in ["job_failing", "timescale_too_old", "no_policy", "not_enabled", "compress_failed", "tuning_error", "no_timescaledb"] {
            assert!(!compression_warning_text(r, None, None, false, false).contains("Community-Edition"), "{r}");
        }
        let apache = compression_warning_text("apache", None, None, false, false);
        assert!(apache.contains("Community-Edition") && !apache.contains("DVhub versucht"), "1.1 stellt nicht selbst um: {apache}");
        assert!(compression_warning_text("job_failing", None, None, true, false).contains("einmal am Tag neu"));
        let t = |c| compression_warning_text("timescale_too_old", Some("TimescaleDB 2.30.2, PostgreSQL 17.12"), None, c, false);
        assert!(t(false).contains("zu alt für diese PostgreSQL-Version (TimescaleDB 2.30.2, PostgreSQL 17.12)"), "{}", t(false));
        assert!(t(false).contains("System-Updates") && t(true).contains("Datenbank-Container"));
    }
}
