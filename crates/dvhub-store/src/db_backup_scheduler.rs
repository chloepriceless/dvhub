//! Geplantes DB-Backup (Datei oder SMB) – Node `services/db-backup-scheduler.js` @84694cce.
//!
//! Abweichung: Node rechnet „lokale Zeit“ in der Zeitzone des Prozesses (auf den Geräten Europe/Berlin). Rust nimmt
//! fest Europe/Berlin (`dvhub_types::tz`), wie alle anderen Pakete.

use crate::db_backup::{DB_BACKUP_SCOPES, PgRuntime, Runner, backup_filename, dump_to_file, select_backups_to_delete};
use crate::smb_target::{SmbConn, smb_delete, smb_list_backups, smb_upload};
use crate::storage_mounts::Fs;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub const TICK_MS: u64 = 60_000;
const BACKUP_SPACE_MARGIN_MB: f64 = 256.0;
const MB: f64 = 1_048_576.0;

/// Node `backupSpacePlan` → `{ok, sameDisk, keep, error?}`.
pub fn backup_space_plan(
    free_mb: f64,
    db_mb: Option<f64>,
    same_disk: bool,
    profile: Option<&Value>,
    scope: &str,
    retention_count: f64,
) -> Value {
    let keep_cfg = retention_count;
    let mut keep = keep_cfg;
    let cap = |n: f64| if keep_cfg.is_finite() && keep_cfg > 0.0 { keep_cfg.min(n) } else { keep_cfg };
    if same_disk && let Some(km) = profile.and_then(|p| p.get("backupKeepMax")).and_then(Value::as_f64) {
        if km == 0.0 {
            if scope != "energy15m" {
                let p = profile.unwrap_or(&Value::Null);
                let label = p
                    .get("label")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .or_else(|| p.get("name").and_then(Value::as_str))
                    .unwrap_or("");
                return json!({"ok": false, "sameDisk": same_disk, "keep": 0, "error": format!("Speicherprofil „{label}“: kein volles Backup auf die Platte der Datenbank — Umfang „15-min“ oder ein Netzziel wählen")});
            }
            keep = cap(3.0);
        } else {
            keep = cap(km);
        }
    }
    let need = if scope == "energy15m" { 0.0 } else { db_mb.unwrap_or(0.0) } + BACKUP_SPACE_MARGIN_MB;
    let keep_v = jn(keep);
    if free_mb.is_finite() && free_mb < need {
        return json!({"ok": false, "sameDisk": same_disk, "keep": keep_v, "error": format!("zu wenig Platz am Ziel: {} MB frei, das Backup braucht etwa {} MB", js_round(free_mb), js_round(need))});
    }
    json!({"ok": true, "sameDisk": same_disk, "keep": keep_v})
}

/// Zahl wie `JSON.stringify` (ganze Zahlen ohne `.0`, NaN → null).
fn jn(x: f64) -> Value {
    if !x.is_finite() {
        Value::Null
    } else if x.fract() == 0.0 && x.abs() < 9e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

fn js_round(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

/// Lokale Zeitbestandteile (Europe/Berlin): `(Tag "YYYY-MM-DD", Stunde, Minute)`.
pub fn local_parts(utc_ms: i64) -> (String, u32, u32) {
    let l = utc_ms + dvhub_types::tz::berlin_offset_ms(utc_ms);
    let days = l.div_euclid(86_400_000);
    let (y, m, d) = dvhub_types::tz::civil_from_days(days);
    let ms = l.rem_euclid(86_400_000);
    (format!("{y:04}-{m:02}-{d:02}"), (ms / 3_600_000) as u32, ((ms / 60_000) % 60) as u32)
}

/// Node `stamp(now)`: `YYYY-MM-DD-HHMM` lokal.
pub fn stamp(utc_ms: i64) -> String {
    let (day, h, m) = local_parts(utc_ms);
    format!("{day}-{h:02}{m:02}")
}

fn str_of<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// Node `backupDueDay`.
pub fn backup_due_day(cfg: &Value, utc_ms: i64, last_run_day: Option<&str>) -> Option<String> {
    let b = cfg.get("dbBackup")?;
    if !truthy(b.get("enabled")) {
        return None;
    }
    let smb = b.get("targetType").and_then(Value::as_str) == Some("smb");
    let target_ok = if smb {
        b.get("smb").is_some_and(|s| str_of(s, "host").is_some() && str_of(s, "share").is_some())
    } else {
        truthy(b.get("destinationDir"))
    };
    if !target_ok {
        return None;
    }
    let time = match b.get("time") {
        None | Some(Value::Null) => "03:30".to_string(),
        Some(Value::String(s)) if s.is_empty() => "03:30".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(o) => o.to_string(),
    };
    let (hh, mm) = time.split_once(':')?;
    if hh.is_empty() || hh.len() > 2 || mm.len() != 2 || !hh.bytes().chain(mm.bytes()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (day, h, m) = local_parts(utc_ms);
    if h == hh.parse::<u32>().ok()? && m == mm.parse::<u32>().ok()? && last_run_day != Some(day.as_str()) { Some(day) } else { None }
}

use dvhub_types::jsvalue::truthy;

#[derive(Default)]
struct Status {
    last_run_at: Option<String>,
    last_result: Option<&'static str>,
    last_file: Option<String>,
    last_error: Option<String>,
    last_reason: Option<String>,
}

type StorageFn = Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send>> + Send + Sync>;

/// Gibt die Laufsperre auch beim Abbruch des wartenden Aufrufers wieder frei (Node: `finally`).
struct RunGuard<'a>(&'a AtomicBool);
impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Node `createDbBackupScheduler`.
pub struct DbBackupScheduler {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    log: Arc<dyn Fn(&str, Value, &str) + Send + Sync>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    storage: Option<StorageFn>,
    fs: Arc<dyn Fs>,
    run: Arc<dyn Runner>,
    rt: PgRuntime,
    tmp: PathBuf,
    running: AtomicBool,
    st: Mutex<(Status, Option<String>, Option<String>)>, // (Status, lastRunDay, deferredDay)
}

impl DbBackupScheduler {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        log: Arc<dyn Fn(&str, Value, &str) + Send + Sync>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        storage: Option<StorageFn>,
        fs: Arc<dyn Fs>,
        run: Arc<dyn Runner>,
        rt: PgRuntime,
        tmp: PathBuf,
    ) -> Arc<Self> {
        Arc::new(Self { cfg, log, now, storage, fs, run, rt, tmp, running: AtomicBool::new(false), st: Mutex::new(Default::default()) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Status, Option<String>, Option<String>)> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn ok(&self, scope: &str, reason: &str, now: i64, file: String, pruned: Vec<String>) -> Value {
        {
            let mut g = self.lock();
            g.0 = Status {
                last_run_at: Some(crate::sql::iso(now)),
                last_result: Some("ok"),
                last_file: Some(file.clone()),
                last_error: None,
                last_reason: Some(reason.into()),
            };
        }
        (self.log)("db_backup_scheduled_ok", json!({"scope": scope, "reason": reason, "file": file, "pruned": pruned.len()}), "info");
        json!({"ok": true, "file": file, "pruned": pruned})
    }

    fn fail(&self, scope: &str, reason: &str, now: i64, error: &str) -> Value {
        let e: String = error.chars().take(300).collect();
        {
            let mut g = self.lock();
            g.0 = Status {
                last_run_at: Some(crate::sql::iso(now)),
                last_result: Some("error"),
                last_file: None,
                last_error: Some(e.clone()),
                last_reason: Some(reason.into()),
            };
        }
        (self.log)("db_backup_scheduled_failed", json!({"scope": scope, "reason": reason, "error": e}), "error");
        json!({"ok": false, "error": if error.is_empty() { "backup failed" } else { error }})
    }

    async fn plan_for(&self, dir: &Path, scope: &str, b: &Value, network: bool) -> Value {
        let retention = b.get("retentionCount").map(js_number).unwrap_or(f64::NAN);
        let st = match &self.storage {
            Some(f) => f().await,
            None => Some(json!({})),
        };
        let Some(st) = st else {
            return json!({"ok": false, "deferred": true, "keep": jn(retention), "sameDisk": false, "error": "Speicher noch nicht gemessen (DVhub startet gerade) — Backup bitte in einigen Minuten erneut starten"});
        };
        let free_mb = self.fs.statfs(dir).map(|s| s.bavail * s.bsize / MB).unwrap_or(f64::NAN);
        let mut same = false;
        if !network {
            let db_mount = st
                .get("mounts")
                .and_then(Value::as_array)
                .and_then(|ms| ms.iter().find(|m| m.get("roles").and_then(Value::as_array).is_some_and(|r| r.iter().any(|x| x == "db"))));
            if let (Some(m), Some(dev)) = (db_mount, self.fs.dev(dir)) {
                let key = m.get("key").map(|k| k.as_str().map(str::to_string).unwrap_or_else(|| k.to_string()));
                same = key.as_deref() == Some(dev.as_str())
                    || m.get("devs")
                        .and_then(Value::as_array)
                        .is_some_and(|d| d.iter().any(|x| x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()) == dev));
            }
        }
        backup_space_plan(free_mb, st.get("dbMb").and_then(Value::as_f64), same, st.pointer("/profile/values"), scope, retention)
    }

    async fn run_local(&self, cfg: &Value, b: &Value, scope: &str, file: &str, reason: &str, now: i64) -> Value {
        let Some(dir) = str_of(b, "destinationDir") else { return json!({"ok": false, "error": "no destinationDir configured"}) };
        let dir = PathBuf::from(dir);
        let out_file = dir.join(file);
        if let Err(e) = dvhub_core::disk::blocking(|| std::fs::create_dir_all(&dir)) {
            return self.fail(scope, reason, now, &e.to_string());
        }
        let plan = self.plan_for(&dir, scope, b, false).await;
        if plan["deferred"] == json!(true) {
            return json!({"ok": false, "deferred": true, "error": plan["error"]});
        }
        if plan["ok"] != json!(true) {
            return self.fail(scope, reason, now, plan["error"].as_str().unwrap_or_default());
        }
        let db = cfg.pointer("/telemetry/database").cloned().unwrap_or(Value::Null);
        // Erst in eine eigene Teildatei, dann umbenennen (V-DB P2): ein fehlgeschlagener zweiter Lauf derselben Minute
        // darf die schon erfolgreiche Sicherung gleichen Namens nicht löschen.
        let part = dir.join(format!(".{file}.{}.part", std::process::id()));
        let res = dump_to_file(scope, &db, &part.to_string_lossy(), &self.rt, self.run.as_ref()).await;
        if res["ok"] != json!(true) {
            let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&part));
            let e = res["stderr"].as_str().filter(|s| !s.is_empty()).unwrap_or("pg_dump failed").to_string();
            return self.fail(scope, reason, now, &e);
        }
        if let Err(e) = dvhub_core::disk::blocking(|| std::fs::rename(&part, &out_file)) {
            let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&part));
            return self.fail(scope, reason, now, &e.to_string());
        }
        let mut pruned = Vec::new();
        match std::fs::read_dir(&dir) {
            Ok(rd) => {
                let names: Vec<String> = rd.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect();
                for f in select_backups_to_delete(&names, scope, plan["keep"].as_f64().unwrap_or(f64::NAN)) {
                    if dvhub_core::disk::blocking(|| std::fs::remove_file(dir.join(&f))).is_ok() {
                        pruned.push(f);
                    }
                }
            }
            Err(e) => (self.log)("db_backup_prune_error", json!({"scope": scope, "error": e.to_string()}), "info"),
        }
        self.ok(scope, reason, now, out_file.to_string_lossy().into_owned(), pruned)
    }

    async fn run_smb(&self, cfg: &Value, b: &Value, scope: &str, file: &str, reason: &str, now: i64) -> Value {
        let smb = b.get("smb").cloned().unwrap_or(Value::Null);
        if str_of(&smb, "host").is_none() || str_of(&smb, "share").is_none() {
            return json!({"ok": false, "error": "SMB host/share not configured"});
        }
        let conn = SmbConn::from_json(&smb);
        let sub = str_of(&smb, "path").unwrap_or("").to_string();
        let tmp_file = self.tmp.join(file);
        let plan = self.plan_for(&self.tmp, scope, b, true).await;
        if plan["deferred"] == json!(true) {
            return json!({"ok": false, "deferred": true, "error": plan["error"]});
        }
        if plan["ok"] != json!(true) {
            return self.fail(scope, reason, now, plan["error"].as_str().unwrap_or_default());
        }
        let db = cfg.pointer("/telemetry/database").cloned().unwrap_or(Value::Null);
        let out = async {
            let dump = dump_to_file(scope, &db, &tmp_file.to_string_lossy(), &self.rt, self.run.as_ref()).await;
            if dump["ok"] != json!(true) {
                let e = dump["stderr"].as_str().filter(|s| !s.is_empty()).unwrap_or("pg_dump failed").to_string();
                return self.fail(scope, reason, now, &e);
            }
            let up = smb_upload(&conn, &sub, &tmp_file.to_string_lossy(), file, self.run.as_ref(), &self.tmp).await;
            if !up.ok {
                let t = if up.stderr.is_empty() { &up.stdout } else { &up.stderr };
                return self.fail(scope, reason, now, &format!("SMB upload failed: {}", t.chars().take(200).collect::<String>()));
            }
            let (listed, files) = smb_list_backups(&conn, &sub, self.run.as_ref(), &self.tmp).await;
            let retention = b.get("retentionCount").map(js_number).unwrap_or(f64::NAN);
            let del = if listed { select_backups_to_delete(&files, scope, retention) } else { Vec::new() };
            let mut pruned = Vec::new();
            if !listed {
                (self.log)("db_backup_prune_error", json!({"scope": scope, "target": "smb", "error": "list failed"}), "info");
            } else if !del.is_empty() {
                // Nur bestätigte Löschungen als „pruned“ melden (V-DB P2).
                let d = smb_delete(&conn, &sub, &del, self.run.as_ref(), &self.tmp).await;
                if d.ok {
                    pruned = del;
                } else {
                    let e: String = d.stderr.chars().take(200).collect();
                    (self.log)("db_backup_prune_error", json!({"scope": scope, "target": "smb", "error": e}), "info");
                }
            }
            let sp = sub.trim_start_matches('/');
            let remote = format!("//{}/{}{}/{file}", conn.host, conn.share, if sub.is_empty() { String::new() } else { format!("/{sp}") });
            self.ok(scope, reason, now, remote, pruned)
        }
        .await;
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&tmp_file));
        out
    }

    /// Node `runNow(reason)`.
    pub async fn run_now(&self, reason: &str) -> Value {
        if self.running.swap(true, Ordering::SeqCst) {
            return json!({"ok": false, "error": "backup already running"});
        }
        let cfg = (self.cfg)();
        let b = cfg.get("dbBackup").cloned().unwrap_or(json!({}));
        let scope = b.get("scope").and_then(Value::as_str).filter(|s| DB_BACKUP_SCOPES.contains(s)).unwrap_or("full").to_string();
        if cfg.pointer("/telemetry/database").is_none_or(|d| !truthy(Some(d))) {
            self.running.store(false, Ordering::SeqCst);
            return json!({"ok": false, "error": "telemetry database not configured"});
        }
        let now = (self.now)();
        let file = backup_filename(&scope, &stamp(now));
        let _frei = RunGuard(&self.running);
        if b.get("targetType").and_then(Value::as_str) == Some("smb") {
            self.run_smb(&cfg, &b, &scope, &file, reason, now).await
        } else {
            self.run_local(&cfg, &b, &scope, &file, reason, now).await
        }
    }

    async fn run_scheduled(self: Arc<Self>, day: String) {
        let r = self.run_now("scheduled").await;
        let deferred = r["deferred"] == json!(true);
        self.lock().2 = if deferred { Some(day) } else { None };
        if deferred {
            (self.log)("db_backup_deferred", json!({"reason": r["error"]}), "info");
        }
    }

    /// Node `_tick` (jede Minute).
    pub fn tick(self: &Arc<Self>) {
        let now = (self.now)();
        let cfg = (self.cfg)();
        let last = self.lock().1.clone();
        if let Some(due) = backup_due_day(&cfg, now, last.as_deref()) {
            self.lock().1 = Some(due.clone());
            tokio::spawn(self.clone().run_scheduled(due));
            return;
        }
        let (deferred, last) = {
            let g = self.lock();
            (g.2.clone(), g.1.clone())
        };
        if let Some(d) = deferred {
            let today = local_parts(now).0;
            if d != today || !truthy(cfg.pointer("/dbBackup/enabled")) {
                self.lock().2 = None;
            } else if Some(&d) == last.as_ref() && !self.running.load(Ordering::SeqCst) {
                tokio::spawn(self.clone().run_scheduled(d));
            }
        }
    }

    /// Node `getStatus()`.
    pub fn status(&self) -> Value {
        let cfg = (self.cfg)();
        let b = cfg.get("dbBackup").cloned().unwrap_or(json!({}));
        let smb_t = b.get("targetType").and_then(Value::as_str) == Some("smb");
        let smb = b.get("smb").cloned().unwrap_or(json!({}));
        let target = if smb_t {
            match (str_of(&smb, "host"), str_of(&smb, "share")) {
                (Some(h), Some(s)) => {
                    let p = str_of(&smb, "path").map(|p| format!("/{}", p.trim_start_matches('/'))).unwrap_or_default();
                    json!(format!("//{h}/{s}{p}"))
                }
                _ => Value::Null,
            }
        } else {
            json!(str_of(&b, "destinationDir"))
        };
        let rc = b.get("retentionCount").map(js_number).filter(|n| *n != 0.0 && !n.is_nan()).map(jn);
        let g = self.lock();
        json!({
            "enabled": truthy(b.get("enabled")),
            "scope": b.get("scope").and_then(Value::as_str).filter(|s| DB_BACKUP_SCOPES.contains(s)).unwrap_or("full"),
            "time": str_of(&b, "time"),
            "targetType": if smb_t { "smb" } else { "local" },
            "target": target,
            "destinationDir": str_of(&b, "destinationDir"),
            "retentionCount": rc,
            "running": self.running.load(Ordering::SeqCst),
            "lastRunAt": g.0.last_run_at, "lastResult": g.0.last_result, "lastFile": g.0.last_file,
            "lastError": g.0.last_error, "lastReason": g.0.last_reason,
        })
    }
}

/// JS `Number(v)` für Konfig-Werte.
fn js_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) if s.trim().is_empty() => 0.0,
        Value::String(s) => s.trim().parse().unwrap_or(f64::NAN),
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Null => 0.0,
        _ => f64::NAN,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::db_backup::Runner;

    #[test]
    fn platzplan_und_faelligkeit_wie_node() {
        let v: Value = serde_json::from_str(include_str!("../sql/backup-scheduler-vectors.json")).unwrap();
        for c in v["plan"].as_array().unwrap() {
            let i = &c["in"];
            let got = backup_space_plan(
                i["freeMb"].as_f64().unwrap_or(f64::NAN),
                i["dbMb"].as_f64(),
                i["sameDisk"] == json!(true),
                i.get("profile").filter(|p| !p.is_null()),
                i["scope"].as_str().unwrap(),
                i.get("retentionCount").map(js_number).unwrap_or(f64::NAN),
            );
            assert_eq!(got, c["out"], "{c}");
        }
        for c in v["due"].as_array().unwrap() {
            let got = backup_due_day(&c["cfg"], c["nowMs"].as_i64().unwrap(), c["last"].as_str());
            assert_eq!(json!(got), c["out"], "{c}");
        }
        assert_eq!(stamp(1_796_194_800_000), "2026-12-02-0800");
    }

    struct BigFs;
    impl Fs for BigFs {
        fn statfs(&self, _: &Path) -> Option<crate::storage_mounts::StatfsRaw> {
            Some(crate::storage_mounts::StatfsRaw { blocks: 1e9, bsize: 4096.0, bavail: 1e9, files: 1e6, ffree: 1e6, fs_type: 0 })
        }
        fn dev(&self, _: &Path) -> Option<String> {
            Some("d".into())
        }
    }

    fn sched(runner: Arc<dyn Runner>, b: Value, tmp: PathBuf) -> Arc<DbBackupScheduler> {
        let cfg = json!({"telemetry": {"database": {"name": "dvhub", "user": "dvhub", "password": "x"}}, "dbBackup": b});
        DbBackupScheduler::new(
            Arc::new(move || cfg.clone()),
            Arc::new(|_, _, _| {}),
            Arc::new(|| 1_796_194_800_000),
            None,
            Arc::new(BigFs),
            runner,
            PgRuntime::default(),
            tmp,
        )
    }

    /// Antwortet je nach Muster; pg_dump schreibt bei Erfolg die Datei aus `-f`.
    struct DumpRunner {
        dump_ok: bool,
        del_ok: bool,
    }
    #[async_trait::async_trait]
    impl Runner for DumpRunner {
        async fn run(&self, cmd: &str, args: &[String], _env: &[(String, String)], _cap: usize) -> crate::db_backup::CmdOut {
            let line = format!("{cmd} {}", args.join(" "));
            let mut o = crate::db_backup::CmdOut { ok: true, code: Some(0), ..Default::default() };
            if line.contains("pg_dump") {
                if let Some(i) = args.iter().position(|a| a == "-f") {
                    if self.dump_ok {
                        std::fs::write(&args[i + 1], b"neu").unwrap();
                    } else {
                        std::fs::write(&args[i + 1], b"halb").unwrap();
                    }
                }
                o.ok = self.dump_ok;
                o.stderr = if self.dump_ok { String::new() } else { "kaputt".into() };
            } else if line.contains("del \"") {
                o.ok = self.del_ok;
                o.stderr = if self.del_ok { String::new() } else { "NT_STATUS_ACCESS_DENIED".into() };
            } else if line.contains("ls dvhub-") {
                o.stdout = "  dvhub-full-2026-01-01-0300.dump   N  1  Mon Jan 1 03:00:00 2026\n  dvhub-full-2026-01-02-0300.dump   N  1  Tue Jan 2 03:00:00 2026\n".into();
            }
            o
        }
    }

    /// V-DB P2: schlägt der zweite Lauf derselben Minute fehl, bleibt die erste Sicherung erhalten.
    #[tokio::test]
    async fn fehlgeschlagener_zweiter_lauf_loescht_vorherige_sicherung_nicht() {
        let dir = std::env::temp_dir().join(format!("vdb-bk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let b = json!({"enabled": true, "scope": "full", "destinationDir": dir.to_string_lossy(), "retentionCount": 5});
        let ok = sched(Arc::new(DumpRunner { dump_ok: true, del_ok: true }), b.clone(), dir.clone());
        assert_eq!(ok.run_now("manual").await["ok"], json!(true));
        let name = backup_filename("full", &stamp(1_796_194_800_000));
        assert_eq!(std::fs::read(dir.join(&name)).unwrap(), b"neu");
        let bad = sched(Arc::new(DumpRunner { dump_ok: false, del_ok: true }), b, dir.clone());
        assert_eq!(bad.run_now("manual").await["ok"], json!(false));
        assert_eq!(std::fs::read(dir.join(&name)).unwrap(), b"neu", "erste Sicherung bleibt");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "keine Teildatei bleibt liegen");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V-DB P2: gescheiterte SMB-Löschung wird nicht als „pruned“ gemeldet.
    #[tokio::test]
    async fn smb_loeschfehler_wird_nicht_als_bereinigt_gemeldet() {
        let dir = std::env::temp_dir().join(format!("vdb-smb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let b = json!({"enabled": true, "scope": "full", "targetType": "smb", "retentionCount": 1,
            "smb": {"host": "nas", "share": "b", "username": "u", "password": "p"}});
        let r = sched(Arc::new(DumpRunner { dump_ok: true, del_ok: false }), b.clone(), dir.clone()).run_now("manual").await;
        assert_eq!(r["ok"], json!(true), "{r}");
        assert_eq!(r["pruned"], json!([]), "{r}");
        let r = sched(Arc::new(DumpRunner { dump_ok: true, del_ok: true }), b, dir.clone()).run_now("manual").await;
        assert_eq!(r["pruned"].as_array().unwrap().len(), 1, "{r}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn laufsperre_faellt_beim_abbruch_des_aufrufers() {
        struct Haengt;
        #[async_trait::async_trait]
        impl Runner for Haengt {
            async fn run(&self, _: &str, _: &[String], _: &[(String, String)], _: usize) -> crate::db_backup::CmdOut {
                std::future::pending().await
            }
        }
        let dir = std::env::temp_dir().join(format!("vdb-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let b = json!({"enabled": true, "scope": "full", "destinationDir": dir.to_string_lossy(), "retentionCount": 5});
        let s = sched(Arc::new(Haengt), b, dir.clone());
        let _ = tokio::time::timeout(std::time::Duration::from_millis(100), s.run_now("manual")).await;
        assert_eq!(s.status()["running"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
