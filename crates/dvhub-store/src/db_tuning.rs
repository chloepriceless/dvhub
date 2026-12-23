//! DVhub stellt seine PostgreSQL-Instanz selbst ein (Node `services/db-tuning.js` @84694cce): schreibarm, kleiner
//! Speicher, WAL nach Speicherprofil, TimescaleDB-Blöcke/Kompression. Wortgleiche SQL-Texte.

use crate::sql::{DbResult, Sql, num};
use crate::storage_profile::StorageProfile;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const MB: f64 = 1024.0 * 1024.0;

/// Node `WRITE_SETTINGS` (Reihenfolge wie dort).
pub const WRITE_SETTINGS: [(&str, &str); 5] = [
    ("synchronous_commit", "off"),
    ("wal_writer_delay", "1s"),
    ("checkpoint_timeout", "30min"),
    ("wal_compression", "on"),
    ("min_wal_size", "64MB"),
];

/// RAM-Profil (Node `memoryProfile`): Name und Einstellungen in Node-Reihenfolge.
pub fn memory_profile(budget_mb: u64) -> (&'static str, Vec<(&'static str, &'static str)>) {
    if budget_mb > 0 && budget_mb < 192 {
        // Abweichung zu Node (docs/abweichungen/S13-autarq.md): für Kleinstgeräte (Autarq PV-Controller, 512 MB, Stack
        // hart unter 180 MB) kleiner als Node (32 MB / 15 Verbindungen / 16 MB): geteilte Puffer zählen in jedem
        // Prozess-PSS und in der cgroup. Das Start-Skript trägt dieselben Werte (tests/profil_skript.rs).
        return (
            "winzig",
            vec![
                ("shared_buffers", "16MB"),
                ("work_mem", "1MB"),
                ("maintenance_work_mem", "8MB"),
                ("effective_cache_size", "64MB"),
                ("max_connections", "12"),
                ("max_worker_processes", "6"),
                ("autovacuum_max_workers", "1"),
                ("timescaledb.max_background_workers", "4"),
                ("max_parallel_workers_per_gather", "0"),
                ("max_parallel_maintenance_workers", "0"),
            ],
        );
    }
    (
        "klein",
        vec![
            ("shared_buffers", "64MB"),
            ("work_mem", "2MB"),
            ("maintenance_work_mem", "16MB"),
            ("effective_cache_size", "128MB"),
            ("max_connections", "20"),
            ("max_worker_processes", "8"),
            ("autovacuum_max_workers", "2"),
            ("timescaledb.max_background_workers", "4"),
            ("max_parallel_workers_per_gather", "0"),
            ("max_parallel_maintenance_workers", "0"),
        ],
    )
}

/// Speicher-Budget der DB in MB (Node `dbBudgetMb`): `DVHUB_DB_MEM_LIMIT` („160m“, „1g“, „512“ Bytes …), sonst
/// 25 % des Gesamt-RAMs, sonst 0.
pub fn db_budget_mb(mem_limit_env: Option<&str>, total_mem_bytes: Option<u64>) -> u64 {
    let lim = mem_limit_env.unwrap_or_default().trim().to_lowercase();
    if let Some(v) = parse_mem_limit(&lim) {
        return v;
    }
    match total_mem_bytes {
        Some(t) if t > 0 => js_round(t as f64 / MB * 0.25) as u64,
        _ => 0,
    }
}

fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn parse_mem_limit(lim: &str) -> Option<u64> {
    // /^(\d+(?:\.\d+)?)\s*([kmg])?b?$/
    let end = lim.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(lim.len());
    let (n_txt, rest) = lim.split_at(end);
    let mut parts = n_txt.split('.');
    let int = parts.next().unwrap_or_default();
    let frac = parts.next();
    if int.is_empty() || parts.next().is_some() || frac.is_some_and(str::is_empty) {
        return None;
    }
    let n: f64 = n_txt.parse().ok()?;
    let rest = rest.trim_start();
    let (unit, rest) = match rest.chars().next() {
        Some(c @ ('k' | 'm' | 'g')) => (Some(c), &rest[1..]),
        _ => (None, rest),
    };
    if !(rest.is_empty() || rest == "b") {
        return None;
    }
    let v = match unit {
        Some('g') => n * 1024.0,
        Some('k') => n / 1024.0,
        Some('m') => n,
        _ => n / MB,
    };
    Some(js_round(v) as u64)
}

/// Node `dbPoolMax`.
pub fn db_pool_max(budget_mb: u64) -> usize {
    if memory_profile(budget_mb).0 == "winzig" { 3 } else { 5 }
}

/// Merker „diesen max_wal_size hat DVhub gesetzt“ (Node `fileWalOwner`, Datei `storage-wal-owner.json`).
pub trait WalOwner: Send + Sync {
    fn read(&self) -> Option<f64>;
    fn write(&self, mb: Option<f64>) -> std::io::Result<()>;
}

pub struct FileWalOwner(pub PathBuf);

impl FileWalOwner {
    pub fn in_dir(data_dir: &Path) -> Self {
        Self(data_dir.join("storage-wal-owner.json"))
    }
}

impl WalOwner for FileWalOwner {
    fn read(&self) -> Option<f64> {
        let t = std::fs::read_to_string(&self.0).ok()?;
        let v: Value = serde_json::from_str(&t).ok()?;
        num(v.get("maxWalMb")).filter(|x| *x != 0.0)
    }
    fn write(&self, mb: Option<f64>) -> std::io::Result<()> {
        dvhub_core::disk::blocking(|| match mb {
            None => {
                let _ = std::fs::remove_file(&self.0);
                Ok(())
            }
            Some(x) => std::fs::write(&self.0, format!("{}\n", json!({ "maxWalMb": x }))),
        })
    }
}

/// Node `walSettings`.
pub fn wal_settings(p: Option<&StorageProfile>) -> Vec<(String, String)> {
    match p {
        Some(p) if p.name != "gross" => {
            vec![("max_wal_size".into(), format!("{}MB", p.max_wal_mb)), ("min_wal_size".into(), format!("{}MB", p.min_wal_mb))]
        }
        _ => Vec::new(),
    }
}

/// Node `desiredSettings`: Profilname und Soll-Werte (spätere Gruppen überschreiben frühere, Reihenfolge wie ein
/// JS-Objekt-Spread).
pub fn desired_settings(budget_mb: u64, include_memory: bool, p: Option<&StorageProfile>) -> (Option<&'static str>, Vec<(String, String)>) {
    let mut out: Vec<(String, String)> = WRITE_SETTINGS.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let mut set = |k: String, v: String| match out.iter_mut().find(|(n, _)| *n == k) {
        Some(e) => e.1 = v,
        None => out.push((k, v)),
    };
    let mut name = None;
    if include_memory {
        let (n, mem) = memory_profile(budget_mb);
        name = Some(n);
        for (k, v) in mem {
            set(k.into(), v.into());
        }
    }
    for (k, v) in wal_settings(p) {
        set(k, v);
    }
    (name, out)
}

fn to_bytes(value: &Value, unit: &Value) -> Option<f64> {
    let v = num(Some(value))?;
    let u = unit.as_str().unwrap_or_default();
    let (mult, base) = ["kB", "MB", "GB", "B"].iter().find_map(|b| u.strip_suffix(b).map(|m| (m, *b)))?;
    if !mult.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let factor = match base {
        "B" => 1.0,
        "kB" => 1024.0,
        "MB" => MB,
        _ => 1024.0 * MB,
    } * mult.parse::<f64>().ok().filter(|x| *x != 0.0).unwrap_or(1.0);
    Some(v * factor)
}

fn parse_wanted(want: &str) -> Option<f64> {
    for (suf, f) in [("kB", 1024.0), ("MB", MB), ("GB", 1024.0 * MB)] {
        if let Some(n) = want.strip_suffix(suf)
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
        {
            return n.parse::<f64>().ok().map(|x| x * f);
        }
    }
    None
}

fn parse_wanted_seconds(want: &str) -> Option<f64> {
    for (suf, f) in [("ms", 0.001), ("min", 60.0), ("s", 1.0)] {
        if let Some(n) = want.strip_suffix(suf)
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
        {
            return n.parse::<f64>().ok().map(|x| x * f);
        }
    }
    None
}

fn to_seconds(value: &Value, unit: &Value) -> Option<f64> {
    let v = num(Some(value))?;
    match unit.as_str()? {
        "ms" => Some(v / 1000.0),
        "s" => Some(v),
        "min" => Some(v * 60.0),
        _ => None,
    }
}

fn same_value(row: &Map<String, Value>, want: &str) -> bool {
    let name = row.get("name").and_then(Value::as_str).unwrap_or_default();
    let setting = row.get("setting").map(value_text).unwrap_or_default();
    if name == "wal_compression" && want == "on" && setting == "pglz" {
        return true;
    }
    let unit = row.get("unit").cloned().unwrap_or(Value::Null);
    let setting_v = row.get("setting").cloned().unwrap_or(Value::Null);
    if let Some(wb) = parse_wanted(want) {
        return to_bytes(&setting_v, &unit) == Some(wb);
    }
    if let Some(ws) = parse_wanted_seconds(want) {
        return to_seconds(&setting_v, &unit) == Some(ws);
    }
    setting == want
}

fn value_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        other => other.to_string(),
    }
}

/// Ergebnis von [`apply_db_tuning`] (Node-Form).
pub async fn apply_db_tuning(
    db: &dyn Sql,
    budget_mb: u64,
    include_memory: bool,
    storage_profile: Option<&StorageProfile>,
    wal_owner: Option<&dyn WalOwner>,
) -> DbResult<Value> {
    let (profile, settings) = desired_settings(budget_mb, include_memory, storage_profile);
    let names: Vec<Value> = settings.iter().map(|(k, _)| Value::String(k.clone())).collect();
    let res = db
        .query(
            "SELECT name, setting, unit, source, context, pending_restart FROM pg_settings WHERE name = ANY($1::text[])",
            &[Value::Array(names)],
        )
        .await?;
    let cur: std::collections::HashMap<String, &Map<String, Value>> =
        res.rows.iter().map(|r| (r.get("name").and_then(Value::as_str).unwrap_or_default().to_string(), r)).collect();
    let mut changed: Vec<String> = Vec::new();
    let mut skipped_cmd: Vec<String> = Vec::new();
    let mut skipped_owner = false;
    for (name, want) in &settings {
        let Some(row) = cur.get(name) else { continue };
        if row.get("source").and_then(Value::as_str) == Some("command line") {
            skipped_cmd.push(name.clone());
            continue;
        }
        if same_value(row, want) {
            continue;
        }
        let mut prev_own = None;
        if name == "max_wal_size"
            && let Some(o) = wal_owner
        {
            prev_own = o.read();
            if o.write(parse_wanted(want).map(|b| b / MB)).is_err() {
                skipped_owner = true;
                continue;
            }
        }
        let ident = if name.contains('.') { format!("\"{name}\"") } else { name.clone() };
        if let Err(e) = db.query(&format!("ALTER SYSTEM SET {ident} = '{want}'"), &[]).await {
            if name == "max_wal_size"
                && let Some(o) = wal_owner
            {
                let _ = o.write(prev_own);
            }
            return Err(e);
        }
        changed.push(name.clone());
    }
    if !settings.iter().any(|(k, _)| k == "max_wal_size")
        && let Some(o) = wal_owner
        && let Some(own) = o.read().filter(|x| x.is_finite() && *x > 0.0)
    {
        let w = db.query("SELECT setting, unit, source, sourcefile FROM pg_settings WHERE name = 'max_wal_size'", &[]).await?;
        if let Some(w) = w.rows.first() {
            let mb = to_bytes(w.get("setting").unwrap_or(&Value::Null), w.get("unit").unwrap_or(&Value::Null)).map(|b| b / MB);
            let in_auto = w.get("sourcefile").and_then(Value::as_str).unwrap_or_default().ends_with("postgresql.auto.conf");
            let source = w.get("source").and_then(Value::as_str).unwrap_or_default();
            if in_auto && mb == Some(own) {
                db.query("ALTER SYSTEM RESET max_wal_size", &[]).await?;
                changed.push("max_wal_size".into());
                let _ = o.write(None);
            } else if ["default", "environment variable", "configuration file"].contains(&source) {
                let _ = o.write(None);
            }
        }
    }
    if !changed.is_empty() {
        db.query("SELECT pg_reload_conf()", &[]).await?;
    }
    let after = db.query("SELECT name FROM pg_settings WHERE pending_restart", &[]).await?;
    let pending: Vec<Value> = after.rows.iter().filter_map(|r| r.get("name").cloned()).collect();
    let mut out = Map::new();
    out.insert("profile".into(), profile.map(Value::from).unwrap_or(Value::Null));
    out.insert("changed".into(), json!(changed));
    out.insert("skippedCommandLine".into(), json!(skipped_cmd));
    if skipped_owner {
        out.insert("skippedOwner".into(), json!(["max_wal_size"]));
    }
    out.insert("pendingRestart".into(), Value::Array(pending));
    Ok(Value::Object(out))
}

/// Node `SAMPLES_CHUNK_INTERVAL` / `SAMPLES_COMPRESS_AFTER` / `SAMPLES_COMPRESS_LOCK_TIMEOUT`.
pub const SAMPLES_CHUNK_INTERVAL: &str = "1 day";
pub const SAMPLES_COMPRESS_AFTER: &str = "2 days";
pub const SAMPLES_COMPRESS_LOCK_TIMEOUT: &str = "10s";
const ENABLE_COMPRESSION_SQL: &str = "SET LOCAL lock_timeout = '10s';
ALTER TABLE timeseries_samples SET (
  timescaledb.compress,
  timescaledb.compress_segmentby = 'series_key,scope,source',
  timescaledb.compress_orderby = 'ts_utc desc'
)";

/// Node `intervalSeconds`: „2 days“, „12 hours“, „12:00:00“, „1 day 06:00:00“ → Sekunden.
pub fn interval_seconds(v: &str) -> Option<f64> {
    let s = v.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    let mut sec = 0.0;
    let mut hit = false;
    let words: Vec<&str> = s.split_whitespace().collect();
    let unit = |u: &str| -> Option<f64> {
        Some(match u {
            "second" | "seconds" => 1.0,
            "minute" | "minutes" => 60.0,
            "hour" | "hours" => 3600.0,
            "day" | "days" => 86400.0,
            "week" | "weeks" => 604_800.0,
            _ => return None,
        })
    };
    // Zahl + Einheit (auch „2days“ ohne Leerzeichen).
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        let split = w.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(w.len());
        let (n, rest) = w.split_at(split);
        if let Ok(x) = n.parse::<f64>() {
            let (u, step) = if rest.is_empty() { (words.get(i + 1).copied().unwrap_or(""), 2) } else { (rest, 1) };
            if let Some(f) = unit(u.trim_end_matches(|c: char| !c.is_alphabetic())) {
                sec += x * f;
                hit = true;
                i += step;
                continue;
            }
        }
        i += 1;
    }
    if let Some(hms) = s.split_whitespace().find(|w| w.matches(':').count() == 2) {
        let p: Vec<&str> = hms.split(':').collect();
        if let (Ok(h), Ok(m), Ok(x)) = (p[0].parse::<f64>(), p[1].parse::<f64>(), p[2].parse::<f64>())
            && p[1].len() == 2
            && p[2].len() == 2
        {
            sec += h * 3600.0 + m * 60.0 + x;
            hit = true;
        }
    }
    hit.then_some(sec)
}

/// Node `disableAutoSparseIndexes`: `off` | `unchanged` | `unsupported` | `denied`.
pub async fn disable_auto_sparse_indexes(db: &dyn Sql) -> DbResult<&'static str> {
    let cur = db
        .query(
            "SELECT current_setting('timescaledb.auto_sparse_indexes', true) AS v, current_database() AS db,
    EXISTS (SELECT 1 FROM pg_db_role_setting s JOIN pg_database d ON d.oid = s.setdatabase
             WHERE d.datname = current_database() AND s.setrole = 0
               AND 'timescaledb.auto_sparse_indexes=off' = ANY (s.setconfig)) AS stored",
            &[],
        )
        .await?;
    let r = cur.rows.first();
    let v = r.and_then(|r| r.get("v")).filter(|v| !v.is_null());
    let name = r.and_then(|r| r.get("db")).and_then(Value::as_str).filter(|s| !s.is_empty());
    let (Some(v), Some(name)) = (v, name) else { return Ok("unsupported") };
    if v.as_str() == Some("off") || r.and_then(|r| r.get("stored")) == Some(&Value::Bool(true)) {
        return Ok("unchanged");
    }
    match db.query(&format!("ALTER DATABASE \"{}\" SET timescaledb.auto_sparse_indexes = off", name.replace('"', "\"\"")), &[]).await {
        Ok(_) => Ok("off"),
        Err(e) if e.code.as_deref() == Some("42501") => Ok("denied"),
        Err(e) => Err(e),
    }
}

/// Node `tuneTimescale`: Blöcke und Kompression nach Speicherprofil.
pub async fn tune_timescale(db: &dyn Sql, profile: Option<&StorageProfile>) -> DbResult<Value> {
    let chunk_want = profile.map(|p| p.chunk_interval.as_str()).unwrap_or(SAMPLES_CHUNK_INTERVAL).to_string();
    let after_want = profile.map(|p| p.compress_after.as_str()).unwrap_or(SAMPLES_COMPRESS_AFTER).to_string();
    let sched_want = profile.and_then(|p| p.compress_schedule.clone());
    let mut out = Map::new();
    out.insert("chunkInterval".into(), Value::Null);
    out.insert("compressAfter".into(), Value::Null);
    out.insert("changed".into(), json!([]));
    out.insert("profile".into(), profile.map(|p| Value::from(p.name.clone())).unwrap_or(Value::Null));
    let mut changed: Vec<&str> = Vec::new();
    let finish = |mut out: Map<String, Value>, changed: &[&str]| {
        out.insert("changed".into(), json!(changed));
        Value::Object(out)
    };
    if db.query("SELECT 1 FROM pg_extension WHERE extname = 'timescaledb'", &[]).await?.rows.is_empty() {
        out.insert("skipped".into(), json!("no_timescaledb"));
        return Ok(finish(out, &changed));
    }
    let dim = db
        .query(
            "SELECT extract(epoch FROM time_interval)::bigint AS s FROM timescaledb_information.dimensions
      WHERE hypertable_name = 'timeseries_samples' AND dimension_type = 'Time'",
            &[],
        )
        .await?;
    let Some(cur_s) =
        dim.rows.first().and_then(|r| num(r.get("s"))).filter(|_| dim.rows.first().and_then(|r| r.get("s")).is_some_and(|v| !v.is_null()))
    else {
        out.insert("skipped".into(), json!("no_hypertable"));
        return Ok(finish(out, &changed));
    };
    if Some(cur_s) != interval_seconds(&chunk_want) {
        db.query(&format!("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '{chunk_want}')"), &[]).await?;
        changed.push("chunk_interval");
    }
    out.insert("chunkInterval".into(), json!(chunk_want));
    let lic = db.query("SELECT current_setting('timescaledb.license', true) AS lic", &[]).await?;
    if lic.scalar("lic").and_then(Value::as_str) != Some("timescale") {
        out.insert("skipped".into(), json!("apache"));
        return Ok(finish(out, &changed));
    }
    match disable_auto_sparse_indexes(db).await {
        Ok(r) => {
            out.insert("autoSparseIndexes".into(), json!(r));
            if r == "off" {
                changed.push("auto_sparse_indexes");
            }
        }
        Err(e) => {
            let m: String = e.message.chars().take(120).collect();
            out.insert("autoSparseIndexes".into(), json!(format!("error: {m}")));
        }
    }
    let comp = db
        .query(
            "SELECT compression_enabled AS on FROM timescaledb_information.hypertables
      WHERE hypertable_name = 'timeseries_samples'",
            &[],
        )
        .await?;
    if comp.scalar("on") != Some(&Value::Bool(true)) {
        if let Err(e) = db.batch(ENABLE_COMPRESSION_SQL).await {
            if e.code.as_deref() == Some("55P03") {
                out.insert("deferred".into(), json!("compression_lock_timeout"));
                return Ok(finish(out, &changed));
            }
            return Err(e);
        }
        changed.push("compression_enabled");
    }
    const JOB_SQL: &str = "SELECT job_id, config->>'compress_after' AS after, extract(epoch FROM schedule_interval)::bigint AS sched
      FROM timescaledb_information.jobs
      WHERE proc_name = 'policy_compression' AND hypertable_name = 'timeseries_samples'";
    let mut job = db.query(JOB_SQL, &[]).await?.rows.into_iter().next();
    let after = job.as_ref().and_then(|j| j.get("after")).and_then(Value::as_str).map(str::to_string);
    if after.as_deref().and_then(interval_seconds) != interval_seconds(&after_want) {
        if after.is_some() {
            db.query("SELECT remove_compression_policy('timeseries_samples', if_exists => true)", &[]).await?;
        }
        db.query(
            &format!(
                "SELECT add_compression_policy('timeseries_samples', compress_after => INTERVAL '{after_want}', if_not_exists => true)"
            ),
            &[],
        )
        .await?;
        changed.push("compress_after");
        job = db.query(JOB_SQL, &[]).await?.rows.into_iter().next();
    }
    out.insert("compressAfter".into(), json!(after_want));
    if let (Some(sw), Some(j)) = (sched_want.as_deref(), job.as_ref()) {
        let sched = num(j.get("sched")).filter(|_| j.get("sched").is_some_and(|v| !v.is_null()));
        let id = j.get("job_id").and_then(|v| num(Some(v))).filter(|_| j.get("job_id").is_some_and(|v| !v.is_null()));
        if let (Some(sched), Some(id)) = (sched, id)
            && Some(sched) != interval_seconds(sw)
        {
            // Ergebnis (`record`) wird wie in Node nicht gebraucht → ohne Dekodierung ausführen.
            db.batch(&format!("SELECT alter_job({id}, schedule_interval => INTERVAL '{sw}')")).await?;
            changed.push("compress_schedule");
        }
    }
    if let Some(sw) = sched_want {
        out.insert("compressSchedule".into(), json!(sw));
    }
    Ok(finish(out, &changed))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn budget_und_pool_wie_node() {
        assert_eq!(db_budget_mb(Some("160m"), None), 160);
        assert_eq!(db_budget_mb(Some("1g"), None), 1024);
        assert_eq!(db_budget_mb(Some("2048k"), None), 2);
        assert_eq!(db_budget_mb(Some("1.5gb"), None), 1536);
        assert_eq!(db_budget_mb(Some("x"), Some(8 * 1024 * 1024 * 1024)), 2048);
        assert_eq!(db_budget_mb(None, None), 0);
        assert_eq!(db_budget_mb(Some("104857600"), None), 100, "ohne Einheit = Bytes");
        assert_eq!(db_pool_max(160), 3);
        assert_eq!(db_pool_max(0), 5);
        assert_eq!(db_pool_max(192), 5);
    }

    #[test]
    fn profil_folgt_dem_geraetespeicher() {
        // Autarq (512 MB) → „winzig“; 1-GB-Geräte → „klein“, auch im Kombi-Container mit 384-MB-Grenze (EnergyLink):
        // gezählt wird wie in Node nur der Gerätespeicher, nicht die Container-Grenze.
        assert_eq!(memory_profile(db_budget_mb(None, Some(512 << 20))).0, "winzig");
        assert_eq!(memory_profile(db_budget_mb(None, Some(990 << 20))).0, "klein");
    }

    #[test]
    fn winzig_ist_klein_genug_fuer_180_mb() {
        let (n, s) = memory_profile(100);
        assert_eq!(n, "winzig");
        let get = |k: &str| s.iter().find(|(x, _)| *x == k).map(|(_, v)| *v).unwrap_or_default();
        assert_eq!(get("shared_buffers"), "16MB");
        assert_eq!(get("max_connections"), "12");
        assert_eq!(get("maintenance_work_mem"), "8MB");
        assert_eq!(get("autovacuum_max_workers"), "1");
        // TimescaleDB zählt Starter und Planer der Datenbank mit. Bei 2 bleibt kein Arbeiter für die Jobs übrig (Autarq,
        // 14.12.), bei 3 nur einer: Sind zwei zugleich fällig, meldet sie „out of background workers“ und verschiebt einen.
        assert_eq!(get("timescaledb.max_background_workers"), "4");
        // Dazu ein Platz für die logische Replikation, die PostgreSQL immer startet.
        assert_eq!(get("max_worker_processes"), "6");
    }

    #[test]
    fn intervalle_wie_node() {
        assert_eq!(interval_seconds("2 days"), Some(172_800.0));
        assert_eq!(interval_seconds("12 hours"), Some(43_200.0));
        assert_eq!(interval_seconds("12:00:00"), Some(43_200.0));
        assert_eq!(interval_seconds("1 day 06:00:00"), Some(108_000.0));
        assert_eq!(interval_seconds("6 hours"), Some(21_600.0));
        assert_eq!(interval_seconds(""), None);
        assert_eq!(interval_seconds("bald"), None);
    }

    #[test]
    fn sollwerte_und_vergleich() {
        let (n, s) = desired_settings(100, true, None);
        assert_eq!(n, Some("winzig"));
        assert_eq!(s[0], ("synchronous_commit".to_string(), "off".to_string()));
        assert!(s.iter().any(|(k, v)| k == "shared_buffers" && v == "16MB"));
        let row = |name: &str, setting: Value, unit: Value| -> Map<String, Value> {
            json!({"name": name, "setting": setting, "unit": unit}).as_object().cloned().unwrap_or_default()
        };
        assert!(same_value(&row("shared_buffers", json!("2048"), json!("8kB")), "16MB"));
        assert!(!same_value(&row("shared_buffers", json!("4096"), json!("8kB")), "16MB"));
        assert!(same_value(&row("checkpoint_timeout", json!("1800"), json!("s")), "30min"));
        assert!(same_value(&row("wal_writer_delay", json!("1000"), json!("ms")), "1s"));
        assert!(same_value(&row("wal_compression", json!("pglz"), Value::Null), "on"));
        assert!(same_value(&row("synchronous_commit", json!("off"), Value::Null), "off"));
    }
}
