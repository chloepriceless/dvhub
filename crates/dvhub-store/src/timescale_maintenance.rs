//! TimescaleDB-Wartung (Status-Karte, „Jetzt aktualisieren“) – Node `services/timescale-maintenance.js` @84694cce.
//! Immer als `sudo -u postgres psql -X …` (wie Node, auch im Container; dort sperrt die Auth das Anheben mit 409).

use crate::db_backup::{CmdOut, PgRuntime, Runner, build_psql_args};
use serde_json::{Value, json};
use std::path::Path;

const PG_PSQL_BIN: &str = "/usr/bin/psql";
const PG_SERVICE: &str = "postgresql.service";
pub const VERSIONS_SQL: &str = "SELECT COALESCE(e.extversion,''), COALESCE(a.default_version,'') FROM pg_available_extensions a LEFT JOIN pg_extension e ON e.extname = a.name WHERE a.name = 'timescaledb'";
pub const LOAD_SQL: &str = "SELECT current_setting('timescaledb.license')";
const PG_SHARE_DIR: &str = "/usr/share/postgresql";
const META_SQL: &str = "UPDATE _timescaledb_catalog.metadata m SET value = e.extversion FROM pg_extension e WHERE e.extname = 'timescaledb' AND m.key = 'timescaledb_version' AND m.value <> e.extversion";

/// Node `psqlArgs(database, sql, {noLoad})` (Argumente hinter `sudo`).
pub fn psql_args(database: &Value, sql: &str, no_load: bool) -> Vec<String> {
    let mut args = build_psql_args(database, sql, &PgRuntime::default(), None);
    if no_load && let Some(i) = args.iter().position(|a| a == "-d") {
        let db: String = args[i + 1].chars().flat_map(|c| if c == '\\' || c == '\'' { vec!['\\', c] } else { vec![c] }).collect();
        args[i + 1] = format!("dbname='{db}' options='-c timescaledb.disable_load=on'");
    }
    let mut out = vec!["-u".to_string(), "postgres".into(), PG_PSQL_BIN.into(), "-X".into()];
    out.extend(args);
    out
}

/// Node `firstError(stderr)`.
pub fn first_error(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr.split('\n').map(str::trim).filter(|l| !l.is_empty()).collect();
    let line = lines
        .iter()
        .find(|l| l.starts_with("ERROR") || l.starts_with("FATAL") || l.starts_with("psql:"))
        .or(lines.first())
        .copied()
        .unwrap_or("");
    let mut l = line;
    if let Some(r) = l.strip_prefix("psql:") {
        l = r.trim_start();
    }
    for p in ["ERROR:", "FATAL:"] {
        if let Some(r) = l.strip_prefix(p) {
            l = r.trim_start();
            break;
        }
    }
    let s: String = l.chars().take(300).collect();
    if s.is_empty() { None } else { Some(s) }
}

/// Node `parseVersions(stdout)` → (extVersion, binaryVersion, updatePending).
pub fn parse_versions(stdout: &str) -> (Option<String>, Option<String>, bool) {
    let line = stdout.trim().split('\n').next().unwrap_or("");
    let mut it = line.split('|');
    let ext = it.next().unwrap_or("").trim().to_string();
    let def = it.next().unwrap_or("").trim().to_string();
    let e = (!ext.is_empty()).then_some(ext);
    let d = (!def.is_empty()).then_some(def);
    let pending = matches!((&e, &d), (Some(a), Some(b)) if a != b);
    (e, d, pending)
}

fn control_default_version(pg_major: Option<&Value>) -> Option<String> {
    let mut majors: Vec<String> = match pg_major.filter(|v| !v.is_null() && v.as_str() != Some("")) {
        Some(v) => vec![v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())],
        None => {
            let mut m: Vec<String> = std::fs::read_dir(PG_SHARE_DIR)
                .ok()?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .filter(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
                .collect();
            m.sort_by_key(|d| std::cmp::Reverse(d.parse::<u64>().unwrap_or(0)));
            m
        }
    };
    for m in majors.drain(..) {
        if let Ok(txt) = std::fs::read_to_string(Path::new(PG_SHARE_DIR).join(&m).join("extension/timescaledb.control")) {
            for l in txt.lines() {
                let t = l.trim_start();
                if let Some(r) = t.strip_prefix("default_version") {
                    let r = r.trim_start();
                    if let Some(r) = r.strip_prefix('=') {
                        let r = r.trim_start();
                        if let Some(r) = r.strip_prefix('\'')
                            && let Some(end) = r.find('\'')
                            && end > 0
                        {
                            return Some(r[..end].to_string());
                        }
                    }
                }
            }
        }
    }
    None
}

/// Node `readTimescaleStatus`.
pub async fn read_timescale_status(status_file: Option<&Path>, database: &Value, run: &dyn Runner) -> Value {
    let probe = run.run("sudo", &psql_args(database, VERSIONS_SQL, true), &[], 8000).await;
    let live = probe.ok.then(|| parse_versions(&probe.stdout));
    let file: Option<Value> = status_file
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object);
    let fget = |k: &str| file.as_ref().and_then(|f| f.get(k)).filter(|v| !v.is_null()).cloned();
    let ext = match &live {
        Some(l) => json!(l.0),
        None => fget("extVersion").unwrap_or(Value::Null),
    };
    let binary = match &live {
        Some(l) => json!(l.1),
        None => control_default_version(fget("pgMajor").as_ref()).map(Value::from).or_else(|| fget("binaryVersion")).unwrap_or(Value::Null),
    };
    let (mut load_ok, mut load_error, mut edition) = (Value::Null, Value::Null, Value::Null);
    if live.as_ref().is_some_and(|l| l.0.is_some()) {
        let lp = run.run("sudo", &psql_args(database, LOAD_SQL, false), &[], 8000).await;
        load_ok = json!(lp.ok);
        if lp.ok {
            edition = if lp.stdout.trim().is_empty() { Value::Null } else { json!(lp.stdout.trim()) };
        } else {
            load_error = json!(first_error(&lp.stderr));
        }
    } else if live.is_none()
        && let Some(e) = fget("loadError").filter(truthy)
    {
        load_ok = json!(false);
        load_error = e;
    }
    let available = truthy(&ext) || fget("extVersion").is_some_and(|v| truthy(&v));
    json!({
        "ok": true, "extVersion": ext, "binaryVersion": binary,
        "updatePending": live.as_ref().map(|l| json!(l.2)).unwrap_or(Value::Null),
        "available": available,
        "edition": if edition.is_null() { fget("edition").unwrap_or(Value::Null) } else { edition },
        "pgMajor": fget("pgMajor"), "lastChecked": fget("lastChecked"), "lastPkgUpgrade": fget("lastPkgUpgrade"),
        "probeOk": probe.ok, "probeError": if probe.ok { Value::Null } else { json!(first_error(&probe.stderr)) },
        "loadOk": load_ok, "loadError": load_error, "provision": fget("provision"),
    })
}

fn truthy(v: &Value) -> bool {
    dvhub_types::jsvalue::truthy(Some(v))
}

async fn wait_pg_ready(
    run: &dyn Runner,
    database: &Value,
    sleep: &(dyn Fn(u64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync),
) -> bool {
    for _ in 0..15 {
        let r = run.run("sudo", &psql_args(database, "SELECT 1", false), &[], 8000).await;
        if r.ok && r.stdout.contains('1') {
            return true;
        }
        sleep(1000).await;
    }
    false
}

/// Node `runTimescaleExtUpgrade` (Neustart → ALTER → Metadaten → Neustart → Prüfung).
pub async fn run_timescale_ext_upgrade(
    database: &Value,
    run: &dyn Runner,
    sleep: &(dyn Fn(u64) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync),
) -> Value {
    let psql = |sql: &'static str, no_load: bool| {
        let a = psql_args(database, sql, no_load);
        async move { run.run("sudo", &a, &[], 8000).await }
    };
    let restart = || {
        let a = ["systemctl".to_string(), "restart".into(), PG_SERVICE.into()];
        async move { run.run("sudo", &a, &[], 8000).await }
    };
    let before = parse_versions(&psql(VERSIONS_SQL, true).await.stdout);
    let Some(from) = before.0.clone() else {
        return json!({"ok": false, "error": "timescaledb_not_active", "from": null, "to": null, "restarted": false});
    };
    let load = psql(LOAD_SQL, false).await;
    if !load.ok {
        return json!({"ok": false, "error": "timescaledb_library_missing", "detail": first_error(&load.stderr), "from": from, "to": from, "binaryVersion": before.1, "restarted": false});
    }
    if !before.2 {
        return json!({"ok": true, "from": from, "to": from, "binaryVersion": before.1, "restarted": false, "alreadyCurrent": true});
    }
    let r1: CmdOut = restart().await;
    if !r1.ok {
        return json!({"ok": false, "error": "pg_restart_failed_pre", "detail": r1.stderr, "from": from, "to": from, "restarted": false});
    }
    if !wait_pg_ready(run, database, sleep).await {
        return json!({"ok": false, "error": "pg_not_ready_pre", "from": from, "to": from, "restarted": true});
    }
    let up = psql("ALTER EXTENSION timescaledb UPDATE", false).await;
    if !up.ok {
        return json!({"ok": false, "error": "alter_extension_failed", "detail": up.stderr, "from": from, "to": from, "restarted": true});
    }
    psql(META_SQL, false).await;
    let r2 = restart().await;
    if !r2.ok {
        return json!({"ok": false, "error": "pg_restart_failed_post", "detail": r2.stderr, "from": from, "to": before.1, "restarted": true});
    }
    if !wait_pg_ready(run, database, sleep).await {
        return json!({"ok": false, "error": "pg_not_ready_post", "from": from, "to": before.1, "restarted": true});
    }
    let after = parse_versions(&psql(VERSIONS_SQL, false).await.stdout);
    let ok = matches!((&after.0, &after.1), (Some(a), Some(b)) if a == b && *a != from);
    let mut out = json!({"ok": ok, "from": from, "to": after.0, "binaryVersion": after.1, "restarted": true});
    if !ok {
        out["error"] = json!("verify_failed");
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::db_backup::tests::FakeRunner;

    #[test]
    fn bausteine_wie_node() {
        let v: Value = serde_json::from_str(include_str!("../sql/timescale-vectors.json")).unwrap();
        for c in v["parse"].as_array().unwrap() {
            let (e, d, p) = parse_versions(c["in"].as_str().unwrap());
            assert_eq!(json!({"extVersion": e, "binaryVersion": d, "updatePending": p}), c["out"], "{c}");
        }
        assert_eq!(
            first_error("psql: error: connection to server failed\nFATAL:  role x"),
            Some("error: connection to server failed".into())
        );
        assert_eq!(
            first_error("ERROR:  could not access file \"$libdir/timescaledb-2.30.2\""),
            Some("could not access file \"$libdir/timescaledb-2.30.2\"".into())
        );
        assert_eq!(first_error(""), None);
        let a = psql_args(&json!({"name": "dv'x"}), "SELECT 1", true);
        assert_eq!(a[..4], ["-u", "postgres", "/usr/bin/psql", "-X"]);
        assert!(a.contains(&"dbname='dv\\'x' options='-c timescaledb.disable_load=on'".to_string()), "{a:?}");
    }

    #[tokio::test]
    async fn anheben_ablauf_wie_node() {
        let r = FakeRunner {
            answers: vec![
                ("disable_load", CmdOut { ok: true, code: Some(0), stdout: "2.29.0|2.30.2".into(), stderr: String::new() }),
                ("COALESCE(e.extversion", CmdOut { ok: true, code: Some(0), stdout: "2.30.2|2.30.2".into(), stderr: String::new() }),
                ("SELECT 1", CmdOut { ok: true, code: Some(0), stdout: "1".into(), stderr: String::new() }),
            ],
            ..Default::default()
        };
        let sleep = |_ms: u64| -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> { Box::pin(async {}) };
        let out = run_timescale_ext_upgrade(&json!({}), &r, &sleep).await;
        assert_eq!(out, json!({"ok": true, "from": "2.29.0", "to": "2.30.2", "binaryVersion": "2.30.2", "restarted": true}));
        let calls: Vec<String> = r.calls.lock().unwrap().iter().map(|(_, a, _)| a.join(" ")).collect();
        let restarts: Vec<usize> =
            calls.iter().enumerate().filter(|(_, c)| c.contains("systemctl restart postgresql.service")).map(|(i, _)| i).collect();
        let alter = calls.iter().position(|c| c.contains("ALTER EXTENSION timescaledb UPDATE")).unwrap();
        assert_eq!(restarts.len(), 2);
        assert!(restarts[0] < alter && alter < restarts[1]);
    }
}
