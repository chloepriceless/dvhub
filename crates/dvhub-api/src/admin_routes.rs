//! `/api/admin/*` (Node `routes/admin-routes.js` + `routes-api.js` `adminHealthPayload` + `server.js`
//! `runServiceCommand`/`scheduleServiceRestart` @84694cce) – Besitz `dvhub-api`.
//!
//! Dienst-Aktionen nur mit `DV_ENABLE_SERVICE_ACTIONS=1` (sonst 403 `service actions disabled`), Dienstname
//! `DV_SERVICE_NAME` (Vorgabe `dvhub.service`), `sudo -n` außer bei `DV_SERVICE_USE_SUDO=0`. Updates laufen wie in Node
//! über die Helfer `/usr/local/libexec/dvhub-{update,apt,release,setcap}`:
//! * **Paket-Modus** (`.dvhub-release.json` neben dem App-Ordner): vollständig wie Node (Kanal, Abwärts-Sperre,
//!   Bleeding-Edge-Prüfung, Kanalwechsel-Notiz mit Rücknahme, Rückweg).
//! * **git-Modus** (kein Manifest): Prüfen (`update/check`) wie Node. Anwenden und Kanalwechsel mit Dienst-Aktionen
//!   bauen in Node den Node-Stand neu (`npm install`, `node --check server.js`) – das gibt es für den Rust-Bau nicht;
//!   Rust antwortet 409 `git_update_unsupported` (Abweichung A13). Kanalwechsel ohne Dienst-Aktionen speichert nur
//!   die Konfig – wie Node.
//!
//! Prozesse startet [`Exec`] (Tests stellen einen Ersatz).

use crate::app_version::{app_dir, read_release_info, repo_root};
use crate::auth::{actor_context, derive_client_ip};
use crate::config_model::token_fingerprint;
use crate::server_utils::{json, parse_body, push_log, uptime_s};
use dvhub_core::Ctx;
use dvhub_core::Severity;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub const UPDATE_HELPER: &str = "/usr/local/libexec/dvhub-update";
pub const APT_HELPER: &str = "/usr/local/libexec/dvhub-apt";
pub const RELEASE_HELPER: &str = "/usr/local/libexec/dvhub-release";
pub const SETCAP_HELPER: &str = "/usr/local/libexec/dvhub-setcap";
pub const PACKAGE_DEV_NOTICE: &str =
    "Für Paket-Installationen ist derzeit kein Bleeding-Edge-Paket veröffentlicht. Die Box bleibt auf Stabil.";
pub const CHANNEL_SWITCH_FILE: &str = "update-channel-switch.json";
const CHANNEL_SWITCH_MAX_AGE_MS: i64 = 6 * 3600 * 1000;
const CHANNEL_SWITCH_ABANDONED_MS: i64 = 90 * 60 * 1000;
const CHANNEL_SWITCH_PRE_SWITCH_PHASES: [&str; 7] = ["queued", "start", "index", "download", "verify", "unpack", "verify-files"];
const UPDATE_CHANNELS: [&str; 2] = ["stable", "dev"];
const GIT_UNSUPPORTED: &str = "Update aus einem git-Stand gibt es für DVhub 1.1 (Rust) nicht – bitte Paket oder Container nutzen.";

// ── Prozesse ────────────────────────────────────────────────────────────────────────────────────────────────────

/// Ergebnis eines Programmlaufs (Node `execFileAsync` → `{ stdout, stderr }`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOut {
    pub stdout: String,
    pub stderr: String,
}

/// Fehler eines Programmlaufs (Node: `code` = Exit-Code, `null` bei Zeitüberschreitung/Signal, `stderr`, `message`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecErr {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub message: String,
}

#[async_trait::async_trait]
pub trait Exec: Send + Sync {
    async fn run(&self, cmd: &str, args: &[String], timeout_ms: u64, cwd: Option<&Path>) -> Result<ExecOut, ExecErr>;
}

/// Echte Prozesse (`tokio::process`, Abbruch bei Zeitüberschreitung).
pub struct RealExec;

#[async_trait::async_trait]
impl Exec for RealExec {
    async fn run(&self, cmd: &str, args: &[String], timeout_ms: u64, cwd: Option<&Path>) -> Result<ExecOut, ExecErr> {
        let mut c = tokio::process::Command::new(cmd);
        c.args(args).kill_on_drop(true).stdin(std::process::Stdio::null());
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        let line = std::iter::once(cmd.to_string()).chain(args.iter().cloned()).collect::<Vec<_>>().join(" ");
        let out = match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), c.output()).await {
            Err(_) => return Err(ExecErr { code: None, message: format!("Command failed: {line}\n"), ..ExecErr::default() }),
            Ok(Err(e)) => return Err(ExecErr { code: None, message: format!("spawn {cmd} {e}"), ..ExecErr::default() }),
            Ok(Ok(o)) => o,
        };
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        if out.status.success() {
            Ok(ExecOut { stdout, stderr })
        } else {
            Err(ExecErr { code: out.status.code(), message: format!("Command failed: {line}\n{stderr}"), stdout, stderr })
        }
    }
}

fn exec_slot() -> &'static RwLock<Arc<dyn Exec>> {
    static S: OnceLock<RwLock<Arc<dyn Exec>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(Arc::new(RealExec)))
}

/// Prozess-Starter ersetzen (Tests).
pub fn set_exec(e: Arc<dyn Exec>) {
    *exec_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = e;
}

fn exec() -> Arc<dyn Exec> {
    exec_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

async fn run(cmd: &str, args: &[&str], timeout_ms: u64, cwd: Option<&Path>) -> Result<ExecOut, ExecErr> {
    let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    exec().run(cmd, &a, timeout_ms, cwd).await
}

/// Dienst-Einstellungen (Node: Umgebung beim Start).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminSettings {
    pub service_actions_enabled: bool,
    pub service_name: String,
    pub use_sudo: bool,
}

impl AdminSettings {
    pub fn from_env() -> Self {
        Self {
            service_actions_enabled: std::env::var("DV_ENABLE_SERVICE_ACTIONS").is_ok_and(|v| v == "1"),
            service_name: std::env::var("DV_SERVICE_NAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "dvhub.service".into()),
            use_sudo: std::env::var("DV_SERVICE_USE_SUDO").map_or(true, |v| v != "0"),
        }
    }
}

fn settings_slot() -> &'static RwLock<AdminSettings> {
    static S: OnceLock<RwLock<AdminSettings>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(AdminSettings::from_env()))
}

/// Einstellungen ersetzen (Tests).
pub fn set_admin_settings(s: AdminSettings) {
    *settings_slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = s;
}

pub fn admin_settings() -> AdminSettings {
    settings_slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

fn service_command_parts(args: &[&str]) -> (String, Vec<String>) {
    let a: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    if admin_settings().use_sudo {
        let mut v = vec!["-n".to_string(), "systemctl".to_string()];
        v.extend(a);
        ("sudo".into(), v)
    } else {
        ("systemctl".into(), a)
    }
}

/// Node `runServiceCommand(args)` → `{ ok, command, stdout, stderr }` bzw. `{ ok: false, command, error }`.
pub async fn run_service_command(args: &[&str]) -> Value {
    let (cmd, a) = service_command_parts(args);
    let command = format!("{cmd} {}", a.join(" "));
    match exec().run(&cmd, &a, 8000, None).await {
        Ok(o) => json!({ "ok": true, "command": command, "stdout": o.stdout.trim(), "stderr": o.stderr.trim() }),
        Err(e) => {
            let err =
                [e.stderr.as_str(), e.stdout.as_str(), e.message.as_str()].into_iter().find(|s| !s.is_empty()).unwrap_or("command failed");
            json!({ "ok": false, "command": command, "error": err.trim() })
        }
    }
}

/// Node `scheduleServiceRestart()`: nach 1,2 s `systemctl restart <dienst>` (die Antwort geht vorher hinaus).
pub fn schedule_service_restart() {
    let name = admin_settings().service_name;
    let (cmd, a) = service_command_parts(&["restart", &name]);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        let _ = exec().run(&cmd, &a, 30_000, None).await;
    });
}

static LAST_UPDATE_STARTED_AT: Mutex<Option<i64>> = Mutex::new(None);

/// Node `ctx.lastUpdateStartedAt` (Support-Tunnel `dvhub-ops` hält damit offen, solange ein Update läuft).
pub fn last_update_started_at() -> Option<i64> {
    *LAST_UPDATE_STARTED_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ── Versionen ───────────────────────────────────────────────────────────────────────────────────────────────────

/// Node `SEMVER_TAG = /^v?\d+\.\d+\.\d+(?:[-+][A-Za-z0-9._-]+)?$/`.
pub fn is_semver_tag(s: &str) -> bool {
    let t = s.strip_prefix('v').unwrap_or(s);
    let (core, rest) = match t.find(['-', '+']) {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && rest.is_none_or(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
}

/// Node `GIT_SHA_REF = /^[0-9a-f]{7,40}$/i`.
pub fn is_git_sha_ref(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Node `RELEASE_VERSION = /^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$/` → Versionsteil.
pub fn release_version(s: &str) -> Option<String> {
    let t = s.strip_prefix('v').unwrap_or(s);
    let (core, pre) = match t.find('-') {
        Some(i) => (&t[..i], Some(&t[i + 1..])),
        None => (t, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    let ok = parts.len() == 3
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && pre.is_none_or(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)));
    ok.then(|| t.to_string())
}

/// Node `compareSemverTag(a, b)`.
pub fn compare_semver_tag(a: &str, b: &str) -> std::cmp::Ordering {
    let parse = |s: &str| -> [f64; 3] {
        let t = dvhub_config::js::trim(s);
        let t = t.strip_prefix('v').unwrap_or(t);
        let head = t.split(['-', '+']).next().unwrap_or("");
        let mut it = head.split('.');
        let mut n = || {
            let x = dvhub_config::js::string_to_number(it.next().unwrap_or(""));
            if x.is_nan() { 0.0 } else { x }
        };
        [n(), n(), n()]
    };
    let (x, y) = (parse(a), parse(b));
    for i in 0..3 {
        if x[i] != y[i] {
            return if x[i] < y[i] { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
    }
    std::cmp::Ordering::Equal
}

/// Node `selectLatestSemverTag(list)`.
pub fn select_latest_semver_tag(list: &str) -> Option<String> {
    list.split('\n').map(str::trim).filter(|s| !s.is_empty()).find(|t| is_semver_tag(t)).map(str::to_string)
}

/// Node `assertNoDowngrade(target, current, { allowDowngrade, label })` – `Err((code, message))`.
pub fn assert_no_downgrade(target: Option<&str>, current: &str, allow: bool, label: &str) -> Result<(), (&'static str, String)> {
    if allow {
        return Ok(());
    }
    let Some(t) = target.filter(|t| is_semver_tag(t)) else {
        return Err(("version_undeterminable", format!("update_aborted: could not determine {label} version")));
    };
    let cur = if current.is_empty() { "0.0.0" } else { current };
    if compare_semver_tag(t, cur) == std::cmp::Ordering::Less {
        return Err(("downgrade_blocked", format!("downgrade_blocked: {label} {t} < installed {cur}")));
    }
    Ok(())
}

/// Node `listReachableReleaseTags(repoRoot)`.
async fn list_reachable_release_tags(repo: &Path) -> String {
    if let Ok(o) = run("git", &["tag", "--merged", "origin/main", "--sort=-v:refname"], 5000, Some(repo)).await {
        return o.stdout;
    }
    run("git", &["tag", "--sort=-v:refname"], 5000, Some(repo)).await.map(|o| o.stdout).unwrap_or_default()
}

fn base_version_cmp(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    // Node `/^(\d+)\.(\d+)\.(\d+)/` → Zahlen.
    let p = |v: &str| -> Option<[f64; 3]> {
        let mut out = [0.0; 3];
        let mut rest = v;
        for (i, o) in out.iter_mut().enumerate() {
            let n = rest.bytes().take_while(u8::is_ascii_digit).count();
            if n == 0 {
                return None;
            }
            *o = rest[..n].parse::<f64>().ok()?;
            rest = &rest[n..];
            if i < 2 {
                rest = rest.strip_prefix('.')?;
            }
        }
        Some(out)
    };
    let (x, y) = (p(a)?, p(b)?);
    (0..3).find(|&i| x[i] != y[i]).map_or(Some(std::cmp::Ordering::Equal), |i| x[i].partial_cmp(&y[i]))
}

/// Node `devCommitMs(v)`: `-dev.YYYYMMDDhhmmss.` → ms.
fn dev_commit_ms(v: &str) -> Option<i64> {
    let i = v.find("-dev.")?;
    let d = v.get(i + 5..i + 19)?;
    if !d.bytes().all(|b| b.is_ascii_digit()) || v.as_bytes().get(i + 19) != Some(&b'.') {
        return None;
    }
    let n = |a: usize, b: usize| d[a..b].parse::<i64>().ok();
    let days = dvhub_types::tz::days_from_civil(n(0, 4)?, u32::try_from(n(4, 6)?).ok()?, u32::try_from(n(6, 8)?).ok()?);
    Some(days * 86_400_000 + n(8, 10)? * 3_600_000 + n(10, 12)? * 60_000 + n(12, 14)? * 1000)
}

fn parse_iso_ms(s: &str) -> Option<i64> {
    crate::server_utils::parse_iso_ms(s)
}

fn s_of<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str().filter(|s| !s.is_empty())
}

// ── Paket-Helfer ────────────────────────────────────────────────────────────────────────────────────────────────

async fn update_helper(args: &[&str], timeout_ms: u64) -> Result<ExecOut, ExecErr> {
    let mut a = vec!["-n", UPDATE_HELPER];
    a.extend_from_slice(args);
    run("sudo", &a, timeout_ms, None).await
}

async fn apt_helper(action: &str, timeout_ms: u64) -> Result<ExecOut, ExecErr> {
    run("sudo", &["-n", APT_HELPER, action], timeout_ms, None).await
}

async fn release_helper(args: &[&str], timeout_ms: u64) -> Result<Value, ExecErr> {
    let mut a = vec!["-n", RELEASE_HELPER];
    a.extend_from_slice(args);
    let r = run("sudo", &a, timeout_ms, None).await?;
    let last = r.stdout.trim().split('\n').next_back().unwrap_or("").to_string();
    let last = if last.is_empty() { "{}".to_string() } else { last };
    Ok(serde_json::from_str(&last).unwrap_or_else(|_| json!({ "ok": true })))
}

/// Node `helperMessage(e)`.
pub fn helper_message(e: &ExecErr) -> String {
    let src = if !e.stderr.is_empty() {
        e.stderr.as_str()
    } else if !e.message.is_empty() {
        e.message.as_str()
    } else {
        "Fehler"
    };
    let last = src.trim().split('\n').next_back().unwrap_or("");
    match last.strip_prefix("dvhub-release:") {
        Some(r) => r.trim_start().to_string(),
        None => last.to_string(),
    }
}

fn release_error(ctx: &Ctx, e: &ExecErr, event: &str) -> Response {
    let msg = helper_message(e);
    push_log(ctx, event, json!({ "error": msg }), None, None);
    let st = if matches!(e.code, Some(3 | 4)) { StatusCode::CONFLICT } else { StatusCode::INTERNAL_SERVER_ERROR };
    json(st, &json!({ "ok": false, "mode": "package", "error": msg }))
}

fn merge(into: &mut Map<String, Value>, from: &Value) {
    if let Value::Object(m) = from {
        for (k, v) in m {
            into.insert(k.clone(), v.clone());
        }
    }
}

/// Node `startReleaseJob(res, args, event, extra, onStarted)`.
type OnStarted<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, String>> + Send + 'a>>;

async fn start_release_job(ctx: &Ctx, args: &[&str], event: &str, extra: Value, on_started: Option<OnStarted<'_>>) -> Response {
    let out = match release_helper(args, 30_000).await {
        Ok(o) => o,
        Err(e) => return release_error(ctx, &e, &format!("{event}_error")),
    };
    let mut more = json!({});
    if let Some(f) = on_started {
        match f.await {
            Ok(v) => more = v,
            Err(w) => {
                more = json!({ "warning": w });
                push_log(ctx, &format!("{event}_after_start_error"), json!({ "error": w }), None, None);
            }
        }
    }
    *LAST_UPDATE_STARTED_AT.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ctx.clock.now_ms());
    let mut log = Map::new();
    log.insert("args".into(), args.join(" ").into());
    merge(&mut log, &extra);
    push_log(ctx, event, Value::Object(log), None, None);
    let mut r = Map::new();
    r.insert("ok".into(), true.into());
    r.insert("mode".into(), "package".into());
    r.insert("job".into(), args[0].into());
    r.insert("started".into(), Value::Bool(out.get("started") != Some(&Value::Bool(false))));
    merge(&mut r, &extra);
    merge(&mut r, &more);
    r.insert("message".into(), "Auftrag gestartet — Fortschritt unter /api/admin/update/status".into());
    json(StatusCode::OK, &Value::Object(r))
}

/// Node `packageDowngrade(channel, target, allowDowngrade, known)` – `Ok(Some(Antwort-Körper))` = gesperrt.
async fn package_downgrade(channel: &str, target: &str, allow: bool, known: Option<&Value>) -> Result<Option<Value>, ExecErr> {
    if allow {
        return Ok(None);
    }
    let owned;
    let chk = match known {
        Some(k) => k,
        None => {
            owned = release_helper(&["check", channel], 60_000).await?;
            &owned
        }
    };
    let cur = s_of(chk, &["current", "version"]);
    let latest = chk.get("latest").cloned().unwrap_or(json!({}));
    let to = if target == "latest" { s_of(&latest, &["version"]) } else { Some(target) };
    let (Some(cur), Some(to)) = (cur, to) else {
        let what = if cur.is_none() { "installierte" } else { "Ziel-" };
        return Err(ExecErr { message: format!("downgrade_check_failed: Versionsprüfung ohne {what}Version"), ..ExecErr::default() });
    };
    if to == cur {
        return Ok(None);
    }
    let c = base_version_cmp(to, cur);
    let mut older = c == Some(std::cmp::Ordering::Less);
    if c == Some(std::cmp::Ordering::Equal) {
        if let Some(cur_ms) = dev_commit_ms(cur) {
            let to_ms = dev_commit_ms(to)
                .or_else(|| if Some(to) == s_of(&latest, &["version"]) { s_of(&latest, &["date"]).and_then(parse_iso_ms) } else { None });
            older = to_ms.is_none_or(|t| t < cur_ms);
        } else if dev_commit_ms(to).is_some() {
            let cur_sha = s_of(chk, &["current", "git_sha"]).unwrap_or("");
            let to_sha = if Some(to) == s_of(&latest, &["version"]) { s_of(&latest, &["git_sha"]).unwrap_or("") } else { "" };
            older = !(!cur_sha.is_empty() && !to_sha.is_empty() && cur_sha == to_sha);
        }
    }
    if !older {
        return Ok(None);
    }
    Ok(Some(
        json!({ "ok": false, "mode": "package", "error": "downgrade_blocked", "detail": format!("downgrade_blocked: {to} ist älter als {cur}"), "current": cur, "target": to }),
    ))
}

/// Node `probeDevIndex(target)` → `Ok(chk)` oder `Err(detail)`.
async fn probe_dev_index(target: &str) -> Result<Value, String> {
    let chk = release_helper(&["check", "dev"], 60_000).await.map_err(|e| helper_message(&e))?;
    let latest_v = s_of(&chk, &["latest", "version"]);
    if chk.get("ok") == Some(&Value::Bool(false)) || latest_v.is_none() {
        return Err("dev-Index ohne verwertbare Version".into());
    }
    let available = chk.get("latest").and_then(|l| l.get("available")) == Some(&Value::Bool(true));
    let for_arch = if target == "latest" || Some(target) == latest_v {
        available
    } else {
        chk.get("availableVersions").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v.as_str() == Some(target)))
    };
    if !for_arch {
        let arch = s_of(&chk, &["arch"]).unwrap_or("unbekannt");
        let t = if target == "latest" { String::new() } else { format!("{target} ") };
        return Err(format!("kein Bleeding-Edge-Paket {t}für die Architektur dieser Box ({arch})"));
    }
    Ok(chk)
}

/// Node `resolvePackageChannel(target)` → `(channel, chk, notice)`.
async fn resolve_package_channel(ctx: &Ctx, target: &str) -> (String, Option<Value>, Option<&'static str>) {
    if ctx.config.current().raw_config.get("updateChannel").and_then(Value::as_str) != Some("dev") {
        return ("stable".into(), None, None);
    }
    match probe_dev_index(target).await {
        Ok(chk) => ("dev".into(), Some(chk), None),
        Err(d) => {
            push_log(
                ctx,
                "update_dev_package_unavailable",
                json!({ "detail": dvhub_config::js::utf16_prefix(&d, 300), "mode": "package" }),
                None,
                None,
            );
            ("stable".into(), None, Some(PACKAGE_DEV_NOTICE))
        }
    }
}

// ── Kanalwechsel-Notiz ─────────────────────────────────────────────────────────────────────────────────────────

static CHANNEL_SWITCH_MEM: Mutex<Option<Value>> = Mutex::new(None);
static CHANNEL_WATCH: Mutex<bool> = Mutex::new(false);

fn channel_switch_path(ctx: &Ctx) -> PathBuf {
    data_dir(ctx).join(CHANNEL_SWITCH_FILE)
}

/// Node `ctx.getDataDir()` (`DATA_DIR || __dirname`).
fn data_dir(ctx: &Ctx) -> PathBuf {
    std::env::var_os("DV_DATA_DIR").map_or_else(|| ctx.paths.data_dir.clone(), PathBuf::from)
}

fn read_channel_switch(ctx: &Ctx) -> Option<Value> {
    let p = channel_switch_path(ctx);
    let m: Option<Value> = std::fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str(&t).ok());
    let m =
        m.or_else(|| if p.exists() { None } else { CHANNEL_SWITCH_MEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone() })?;
    let ok_ch = |k: &str| m.get(k).and_then(Value::as_str).is_some_and(|c| UPDATE_CHANNELS.contains(&c));
    (ok_ch("from") && ok_ch("to") && s_of(&m, &["at"]).and_then(parse_iso_ms).is_some()).then_some(m)
}

fn write_channel_switch(ctx: &Ctx, m: &Value) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        let p = channel_switch_path(ctx);
        let tmp = PathBuf::from(format!("{}.tmp-{}", p.display(), std::process::id()));
        {
            use std::io::Write;
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
            let mut f = o.open(&tmp)?;
            f.write_all(format!("{}\n", dvhub_config::js::stringify(Some(m))).as_bytes())?;
        }
        std::fs::rename(tmp, p)
    })
}

fn clear_channel_switch(ctx: &Ctx) {
    *CHANNEL_SWITCH_MEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(channel_switch_path(ctx)));
}

/// Node `ctx.saveAndApplyConfig(fresh)` mit geändertem `updateChannel`.
async fn save_channel(ctx: &Ctx, channel: &str) -> Result<(), String> {
    ctx.config.with_edit_lock(save_channel_locked(ctx, channel)).await
}

async fn save_channel_locked(ctx: &Ctx, channel: &str) -> Result<(), String> {
    let mut fresh = ctx.config.current().raw_config.clone();
    if !fresh.is_object() {
        fresh = json!({});
    }
    if let Value::Object(m) = &mut fresh {
        m.insert("updateChannel".into(), channel.into());
    }
    crate::config_routes::save_and_apply(ctx, fresh, false).await.map(|_| ()).map_err(|e| e.message())
}

/// Node `settleChannelSwitch(st, helperOut)`.
async fn settle_channel_switch(ctx: &Ctx, st: Option<&Value>, helper_out: Option<&Value>) -> Option<Value> {
    let m = read_channel_switch(ctx)?;
    let now = ctx.clock.now_ms();
    let at = s_of(&m, &["at"]).and_then(parse_iso_ms).unwrap_or(0);
    let from = s_of(&m, &["from"]).unwrap_or("stable").to_string();
    let to = s_of(&m, &["to"]).unwrap_or("stable").to_string();
    let st = st.filter(|s| s.is_object());
    let job = st.and_then(|s| s_of(s, &["job"]));
    let mine = st.is_some()
        && matches!(job, Some("install" | "resume"))
        && st.and_then(|s| s_of(s, &["started"])).and_then(parse_iso_ms).is_some_and(|t| t >= at.div_euclid(1000) * 1000); // Release-Helfer schreibt volle Sekunden
    if !mine {
        if now - at > CHANNEL_SWITCH_MAX_AGE_MS {
            clear_channel_switch(ctx);
            push_log(ctx, "update_channel_switch_expired", json!({ "from": from, "to": to, "at": m["at"] }), None, None);
        }
        return None;
    }
    let st = st?;
    let state = s_of(st, &["state"]);
    let pending = helper_out.and_then(|h| h.get("pending")) == Some(&Value::Bool(true));
    let mut abandoned = false;
    if matches!(state, Some("queued" | "running")) {
        let last = s_of(st, &["updated"]).or_else(|| s_of(st, &["started"])).and_then(parse_iso_ms);
        let last = last?;
        if now - last <= CHANNEL_SWITCH_ABANDONED_MS {
            return None;
        }
        let phase = s_of(st, &["phase"]).unwrap_or("start");
        if !CHANNEL_SWITCH_PRE_SWITCH_PHASES.contains(&phase) || pending {
            if now - last > CHANNEL_SWITCH_MAX_AGE_MS {
                clear_channel_switch(ctx);
                push_log(
                    ctx,
                    "update_channel_switch_expired",
                    json!({ "from": from, "to": to, "at": m["at"], "phase": st.get("phase").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null) }),
                    None,
                    None,
                );
            }
            return None;
        }
        abandoned = true;
    }
    let kept = job == Some("resume") && state == Some("failed") && s_of(st, &["result"]) == Some("kept") && !pending;
    let kept_info = if kept { read_release_info(&app_dir(&ctx.paths.public_dir)) } else { None };
    if state == Some("ok") || kept_info.as_ref().is_some_and(|k| Some(k.version.as_str()) == s_of(st, &["version"]) && k.channel == to) {
        clear_channel_switch(ctx);
        return Some(json!({ "state": "kept", "channel": to }));
    }
    let result = if abandoned { "abandoned".to_string() } else { s_of(st, &["result"]).or(state).unwrap_or("failed").to_string() };
    let current = ctx
        .config
        .current()
        .raw_config
        .get("updateChannel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("stable")
        .to_string();
    if current != to {
        clear_channel_switch(ctx);
        push_log(ctx, "update_channel_revert_skipped", json!({ "from": to, "to": from, "current": current, "result": result }), None, None);
        return Some(json!({ "state": "unchanged", "channel": current }));
    }
    if let Err(e) = save_channel(ctx, &from).await {
        push_log(ctx, "update_channel_revert_error", json!({ "from": to, "to": from, "result": result, "error": e }), None, None);
        return Some(json!({ "state": "revert_failed", "channel": to, "error": e }));
    }
    clear_channel_switch(ctx);
    let msg = dvhub_config::js::utf16_prefix(
        &dvhub_config::js::to_js_string(st.get("message").filter(|v| dvhub_config::js::truthy(Some(v))).or(Some(&json!("")))),
        300,
    );
    push_log(
        ctx,
        "update_channel_reverted",
        json!({ "from": to, "to": from, "result": result, "message": msg, "mode": "package" }),
        None,
        None,
    );
    Some(json!({ "state": "reverted", "channel": from, "from": to }))
}

async fn poll_channel_switch(ctx: &Ctx) -> Option<Value> {
    read_channel_switch(ctx)?;
    let r = release_helper(&["status"], 15_000).await.ok()?;
    settle_channel_switch(ctx, r.get("status"), Some(&r)).await
}

/// Node `channelSwitchBusy(res, event)`: `Some(409)`, solange ein Kanalwechsel läuft.
async fn channel_switch_busy(ctx: &Ctx, event: &str) -> Option<Response> {
    poll_channel_switch(ctx).await;
    let m = read_channel_switch(ctx)?;
    let (from, to) = (s_of(&m, &["from"]).unwrap_or(""), s_of(&m, &["to"]).unwrap_or(""));
    push_log(ctx, event, json!({ "reason": "channel_switch_pending", "from": from, "to": to, "mode": "package" }), None, None);
    let name = if to == "dev" { "Bleeding Edge" } else { "Stabil" };
    Some(json(
        StatusCode::CONFLICT,
        &json!({ "ok": false, "mode": "package", "error": "channel_switch_pending", "message": format!("Der Kanalwechsel auf {name} läuft noch — bitte warten, bis er abgeschlossen ist.") }),
    ))
}

/// Node `startChannelWatch()`: alle 15 s nachsehen, bis die Notiz weg ist.
fn start_channel_watch(ctx: &Ctx) {
    {
        let mut w = CHANNEL_WATCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if *w || read_channel_switch(ctx).is_none() {
            return;
        }
        *w = true;
    }
    let ctx = ctx.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            if read_channel_switch(&ctx).is_some() {
                poll_channel_switch(&ctx).await;
            }
            if read_channel_switch(&ctx).is_none() || ctx.shutdown.is_triggered() {
                break;
            }
        }
        *CHANNEL_WATCH.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = false;
    });
}

/// Beim Start: offene Kanalwechsel-Notiz weiter beobachten (Node beim Anlegen der Routen).
pub fn resume_channel_watch(ctx: &Ctx) {
    if read_channel_switch(ctx).is_some() && read_release_info(&app_dir(&ctx.paths.public_dir)).is_some() {
        start_channel_watch(ctx);
    }
}

// ── Routen ──────────────────────────────────────────────────────────────────────────────────────────────────────

pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new("P15", m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/admin/health", AuthClass::LanOrToken, handler(health)),
        r(Method::POST, "/api/admin/service/restart", AuthClass::ServiceAction, handler(service_restart)),
        r(Method::GET, "/api/admin/system/updates/check", AuthClass::ServiceAction, handler(system_updates_check)),
        r(Method::POST, "/api/admin/system/updates/apply", AuthClass::ServiceAction, handler(system_updates_apply)),
        r(Method::GET, "/api/admin/system/info", AuthClass::LanOrToken, handler(system_info)),
        r(Method::POST, "/api/admin/system/reboot", AuthClass::ServiceAction, handler(system_reboot)),
        r(Method::POST, "/api/admin/token/rotate", AuthClass::TokenOnly, handler(token_rotate)),
        r(Method::POST, "/api/admin/token/revoke", AuthClass::TokenOnly, handler(token_revoke)),
        r(Method::GET, "/api/admin/update/check", AuthClass::ServiceAction, handler(update_check)),
        r(Method::POST, "/api/admin/update/apply", AuthClass::ServiceAction, handler(update_apply)),
        r(Method::GET, "/api/admin/update/status", AuthClass::LanOrToken, handler(update_status)),
        r(Method::POST, "/api/admin/update/rollback", AuthClass::LanOrToken, handler(update_rollback)),
        r(Method::POST, "/api/admin/update/channel", AuthClass::ServiceAction, handler(update_channel)),
    ]
}

fn disabled() -> Response {
    json(StatusCode::FORBIDDEN, &json!({ "ok": false, "error": "service actions disabled" }))
}

fn iso_or_null(ms: Option<f64>) -> Value {
    match ms {
        Some(m) if m.is_finite() && m != 0.0 => dvhub_types::tz::iso_string(m).map_or(Value::Null, Value::from),
        _ => Value::Null,
    }
}

fn num_of(v: Option<&Value>) -> Option<f64> {
    v.filter(|x| dvhub_config::js::truthy(Some(x))).map(|x| dvhub_config::js::to_number(Some(x)))
}

/// Node `adminHealthPayload()`.
pub async fn admin_health_payload(ctx: &Ctx) -> Value {
    use dvhub_core::state::Slice;
    let s = admin_settings();
    let mut service = json!({ "enabled": s.service_actions_enabled, "name": s.service_name, "useSudo": s.use_sudo, "status": "disabled", "detail": "Service-Aktionen sind per ENV deaktiviert." });
    let (mut latency, mut last_ok, mut last_err) = (0.0, Value::Null, Value::Null);
    if s.service_actions_enabled {
        let t = std::time::Instant::now();
        let active = run_service_command(&["is-active", &s.service_name]).await;
        let show = run_service_command(&["show", &s.service_name, "--property=ActiveState,SubState,UnitFileState", "--value"]).await;
        latency = t.elapsed().as_secs_f64() * 1000.0;
        let ok = active["ok"] == true;
        let stdout = active.get("stdout").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("unknown");
        service["status"] = if ok { stdout.into() } else { "unavailable".into() };
        service["detail"] = if ok { "systemctl erreichbar".into() } else { active["error"].clone() };
        service["show"] = if show["ok"] == true { show["stdout"].clone() } else { show["error"].clone() };
        let at = crate::server_utils::iso(ctx.clock.now_ms() as f64);
        if ok {
            last_ok = at.into();
        } else {
            last_err = at.into();
        }
    }
    let loaded = ctx.config.current();
    let cfg = &loaded.effective_config;
    let now = ctx.clock.now_ms() as f64;
    let cfg_path = loaded.path.display().to_string();
    let meter = ctx.state.get(Slice::Meter);
    let epex = ctx.state.get(Slice::Epex);
    let tel = ctx.state.get(Slice::Telemetry);
    let truthy = |v: Option<&Value>| dvhub_config::js::truthy(v);
    let meter_ok = meter.get("ok").cloned().unwrap_or(Value::Null);
    let epex_enabled = truthy(cfg.get("epex").and_then(|e| e.get("enabled")));
    let tel_enabled = truthy(cfg.get("telemetry").and_then(|e| e.get("enabled")));
    let status_text = service["status"].as_str().unwrap_or("").to_string();
    let mut checks = vec![
        json!({
            "id": "config", "label": "Config Datei", "ok": loaded.exists && loaded.valid,
            "detail": if loaded.exists { if loaded.valid { format!("gueltig unter {cfg_path}") } else { format!("ungueltig: {}", loaded.parse_error.clone().unwrap_or_default()) } } else { format!("fehlt: {cfg_path}") },
            "latencyMs": 0,
            "lastSuccessAt": if loaded.exists && loaded.valid { iso_or_null(Some(now)) } else { Value::Null },
            "lastErrorAt": if !loaded.valid && loaded.exists { iso_or_null(Some(now)) } else { Value::Null }
        }),
        json!({
            "id": "setup", "label": "Setup Status", "ok": !loaded.needs_setup,
            "detail": if loaded.needs_setup { "Setup noch nicht abgeschlossen" } else { "Setup abgeschlossen" },
            "latencyMs": 0, "lastSuccessAt": if loaded.needs_setup { Value::Null } else { iso_or_null(Some(now)) }, "lastErrorAt": null
        }),
        json!({
            "id": "meter", "label": "Live Meter Daten", "ok": meter_ok,
            "detail": if truthy(meter.get("ok")) { format!("letztes Update {}", crate::server_utils::fmt_ts(meter.get("updatedAt"))) } else { meter.get("error").filter(|v| truthy(Some(v))).map_or_else(|| "noch keine erfolgreichen Meter-Daten".to_string(), |v| dvhub_config::js::to_js_string(Some(v))) },
            "latencyMs": 0,
            "lastSuccessAt": if truthy(meter.get("ok")) { iso_or_null(num_of(meter.get("updatedAt"))) } else { Value::Null },
            "lastErrorAt": if truthy(meter.get("ok")) { Value::Null } else { iso_or_null(num_of(meter.get("updatedAt"))) }
        }),
        json!({
            "id": "epex", "label": "EPEX Feed", "ok": !epex_enabled || truthy(epex.get("ok")),
            "detail": if !epex_enabled { "deaktiviert".to_string() } else if truthy(epex.get("ok")) { format!("letztes Update {}", crate::server_utils::fmt_ts(epex.get("updatedAt"))) } else { epex.get("error").filter(|v| truthy(Some(v))).map_or_else(|| "noch keine Preisdaten".to_string(), |v| dvhub_config::js::to_js_string(Some(v))) },
            "latencyMs": 0,
            "lastSuccessAt": if truthy(epex.get("ok")) { iso_or_null(num_of(epex.get("updatedAt"))) } else { Value::Null },
            "lastErrorAt": if truthy(epex.get("ok")) { Value::Null } else { iso_or_null(num_of(epex.get("updatedAt"))) }
        }),
        json!({
            "id": "service_actions", "label": "Restart Aktion", "ok": s.service_actions_enabled && status_text != "unavailable",
            "detail": if s.service_actions_enabled { format!("Service {}: {status_text}", s.service_name) } else { "per ENV deaktiviert".into() },
            "latencyMs": dvhub_config::js::num(latency), "lastSuccessAt": last_ok, "lastErrorAt": last_err
        }),
        json!({
            "id": "telemetry", "label": "Interne Historie", "ok": !tel_enabled || truthy(tel.get("ok")),
            "detail": if !tel_enabled { "deaktiviert".to_string() } else if truthy(tel.get("dbPath")) { format!("DB {}, letztes Schreiben {}", dvhub_config::js::to_js_string(tel.get("dbPath")), crate::server_utils::fmt_ts(tel.get("lastWriteAt"))) } else { tel.get("lastError").filter(|v| truthy(Some(v))).map_or_else(|| "noch keine Telemetrie-Initialisierung".to_string(), |v| dvhub_config::js::to_js_string(Some(v))) },
            "latencyMs": 0,
            "lastSuccessAt": if truthy(tel.get("ok")) { iso_or_null(num_of(tel.get("lastWriteAt"))) } else { Value::Null },
            "lastErrorAt": if truthy(tel.get("lastError")) { iso_or_null(num_of(tel.get("lastWriteAt")).or(Some(now))) } else { Value::Null }
        }),
    ];
    if let Some(m) = tel.get("migrations").filter(|v| truthy(Some(v))) {
        let failed: Vec<Value> = m.get("failed").and_then(Value::as_array).cloned().unwrap_or_default();
        let missing: Vec<Value> = m.get("missing").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut parts: Vec<String> =
            failed.iter().map(|x| format!("{} fehlgeschlagen", dvhub_config::js::to_js_string(x.get("file")))).collect();
        for f in &missing {
            if !failed.iter().any(|x| x.get("file") == Some(f)) {
                parts.push(format!("{} fehlt", dvhub_config::js::to_js_string(Some(f))));
            }
        }
        let ok = m.get("ok").cloned().unwrap_or(Value::Null);
        checks.push(json!({
            "id": "migrations", "label": "Datenbank-Stand", "ok": ok,
            "detail": if truthy(m.get("ok")) { "alle Migrationen angewendet".to_string() } else { format!("unvollständig: {}", parts.join(", ")) },
            "latencyMs": 0, "lastSuccessAt": null, "lastErrorAt": null
        }));
    }
    let mut runtime = match crate::runtime_info::runtime_info() {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    runtime.insert("node".into(), Value::Null);
    runtime.insert("platform".into(), format!("{}/{}", crate::runtime_info::node_platform(), crate::runtime_info::node_arch()).into());
    runtime.insert("pid".into(), std::process::id().into());
    runtime.insert("transport".into(), transport_type(cfg).into());
    runtime.insert("uptimeSec".into(), dvhub_config::js::num(uptime_s().round()));
    let mut v = json!({
        "ok": true,
        "checkedAt": ctx.clock.now_ms(),
        "app": crate::app_version::app_version(&ctx.paths.public_dir),
        "service": service,
        "runtime": Value::Object(runtime),
        "checks": checks
    });
    dvhub_config::js::normalize_numbers(&mut v);
    v
}

/// Node `transport.type` (beim Start aus `victron.transport`).
pub fn transport_type(cfg: &Value) -> &'static str {
    if cfg.get("victron").and_then(|v| v.get("transport")).and_then(Value::as_str) == Some("mqtt") { "mqtt" } else { "modbus" }
}

async fn health(_req: Request, ctx: Ctx) -> Response {
    json(StatusCode::OK, &admin_health_payload(&ctx).await)
}

async fn service_restart(_req: Request, ctx: Ctx) -> Response {
    let s = admin_settings();
    if !s.service_actions_enabled {
        return disabled();
    }
    let check = run_service_command(&["show", &s.service_name, "--property=Id", "--value"]).await;
    if check["ok"] != true {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": check["error"], "command": check["command"] }));
    }
    schedule_service_restart();
    push_log(&ctx, "service_restart_scheduled", json!({ "service": s.service_name }), None, None);
    json(StatusCode::ACCEPTED, &json!({ "ok": true, "accepted": true, "service": s.service_name, "message": "Service restart scheduled" }))
}

/// Eine Zeile von `apt list --upgradable` (Node-Regex `^([^\s/]+)\/\S+\s+(\S+)\s+\S+\s+\[upgradable from: ([^\]]+)\]`).
fn parse_upgradable(l: &str) -> Option<Value> {
    let slash = l.find('/')?;
    let name = &l[..slash];
    if name.is_empty() || name.contains(char::is_whitespace) {
        return None;
    }
    let rest = &l[slash + 1..];
    let mut it = rest.splitn(2, char::is_whitespace);
    let suite = it.next()?;
    if suite.is_empty() {
        return None;
    }
    let rest = it.next()?.trim_start();
    let mut it = rest.splitn(2, char::is_whitespace);
    let ver = it.next()?;
    let rest = it.next()?.trim_start();
    let mut it = rest.splitn(2, char::is_whitespace);
    let _arch = it.next()?;
    let rest = it.next()?.trim_start();
    let inner = rest.strip_prefix("[upgradable from: ")?;
    let end = inner.find(']')?;
    if end == 0 {
        return None;
    }
    Some(json!({ "name": name, "newVersion": ver, "currentVersion": &inner[..end] }))
}

async fn system_updates_check(_req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let res: Result<String, ExecErr> = async {
        apt_helper("refresh", 30_000).await?;
        Ok(apt_helper("list-upgradable", 15_000).await?.stdout)
    }
    .await;
    match res {
        Ok(stdout) => {
            let lines: Vec<&str> = stdout.split('\n').filter(|l| l.contains('/')).collect();
            let packages: Vec<Value> = lines.iter().filter_map(|l| parse_upgradable(l)).collect();
            let security = lines.iter().filter(|l| l.contains("-security")).count();
            json(
                StatusCode::OK,
                &json!({ "ok": true, "totalCount": packages.len(), "securityCount": security, "packages": packages.iter().take(50).collect::<Vec<_>>(), "checkedAt": crate::server_utils::iso(ctx.clock.now_ms() as f64) }),
            )
        }
        Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.message })),
    }
}

/// Kaputter oder zu großer Körper bei einer Update-Anfrage: 400/413, nie still die weitergehende Standardaktion.
async fn update_body(req: Request) -> Result<Value, Response> {
    parse_body(req).await.map_err(|e| {
        let (code, error) = if e == "body too large" {
            (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
        } else {
            (StatusCode::BAD_REQUEST, "invalid_json_body")
        };
        json(code, &json!({ "ok": false, "error": error }))
    })
}

async fn system_updates_apply(req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let body = match update_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let security_only = body.get("securityOnly") == Some(&Value::Bool(true));
    for _ in 0..12 {
        if apt_helper("lock-held", 3000).await.is_err() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
    let result = match apt_helper(if security_only { "upgrade-security" } else { "upgrade-all" }, 300_000).await {
        Ok(r) => r,
        Err(e) => {
            push_log(&ctx, "system_updates_error", json!({ "error": e.message, "securityOnly": security_only }), None, None);
            return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.message }));
        }
    };
    let unit = std::env::var("DV_SERVICE_NAME").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "dvhub.service".into());
    let ambient =
        run("systemctl", &["show", &unit, "-p", "AmbientCapabilities", "--value"], 5000, None).await.map(|o| o.stdout).unwrap_or_default();
    if !ambient.contains("cap_net_bind_service") {
        // Node setzt die Fähigkeit am node-Programm; Rust am eigenen Programm (A13).
        let _ = run("sudo", &["-n", SETCAP_HELPER, "dvhub"], 5000, None).await;
    }
    let upgraded: Vec<String> = result
        .stdout
        .split('\n')
        .filter(|l| l.starts_with("Setting up"))
        .map(|l| {
            let x = l.replacen("Setting up ", "", 1);
            match x.find(" (") {
                Some(i) => x[..i].to_string(),
                None => x,
            }
        })
        .collect();
    push_log(
        &ctx,
        "system_updates_applied",
        json!({ "count": upgraded.len(), "securityOnly": security_only, "packages": upgraded.iter().take(20).collect::<Vec<_>>() }),
        None,
        None,
    );
    json(
        StatusCode::OK,
        &json!({ "ok": true, "upgraded": upgraded.len(), "packages": upgraded.iter().take(50).collect::<Vec<_>>(), "securityOnly": security_only, "message": format!("{} Pakete aktualisiert", upgraded.len()) }),
    )
}

/// Erste Zeile `Mem:` von `free -m` → `(total, used)`.
fn parse_free(out: &str) -> Option<(f64, f64)> {
    let i = out.find("Mem:")?;
    let mut it = out[i + 4..].split_whitespace();
    let t = it.next()?.parse::<f64>().ok()?;
    let u = it.next()?.parse::<f64>().ok()?;
    Some((t, u))
}

/// `df -h /` → `(size, used, available, use%)` (Node-Regex `\s+(\S+)\s+(\S+)\s+(\S+)\s+(\d+%)`, erster Treffer).
fn parse_df(out: &str) -> Option<[String; 4]> {
    let toks: Vec<&str> = out.split_whitespace().collect();
    for i in 1..toks.len().saturating_sub(3) {
        let p = toks[i + 3];
        if p.ends_with('%') && p.len() > 1 && p[..p.len() - 1].bytes().all(|b| b.is_ascii_digit()) {
            return Some([toks[i].into(), toks[i + 1].into(), toks[i + 2].into(), p.into()]);
        }
    }
    None
}

async fn system_info(_req: Request, _ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let out = |r: Result<ExecOut, ExecErr>, d: &str| r.map(|o| o.stdout).unwrap_or_else(|_| d.to_string());
    let uptime = out(run("uptime", &["-p"], 5000, None).await, "-").trim().to_string();
    let host = out(run("hostname", &[], 5000, None).await, "-").trim().to_string();
    let mem = out(run("free", &["-m"], 5000, None).await, "");
    let disk = out(run("df", &["-h", "/"], 5000, None).await, "");
    let kernel = out(run("uname", &["-r"], 5000, None).await, "-").trim().to_string();
    let memory =
        parse_free(&mem).map_or(Value::Null, |(t, u)| json!({ "totalMb": dvhub_config::js::num(t), "usedMb": dvhub_config::js::num(u) }));
    let disk = parse_df(&disk).map_or(Value::Null, |d| json!({ "size": d[0], "used": d[1], "available": d[2], "usePct": d[3] }));
    json(
        StatusCode::OK,
        &json!({ "ok": true, "runtime": crate::runtime_info::runtime_info(), "hostname": host, "uptime": uptime, "kernel": kernel, "nodeVersion": null, "memory": memory, "disk": disk }),
    )
}

async fn system_reboot(_req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    push_log(&ctx, "system_reboot", json!({}), None, None);
    tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let _ = run("sudo", &["reboot"], 5000, None).await;
    });
    json(StatusCode::OK, &json!({ "ok": true, "message": "System wird neu gestartet..." }))
}

fn raw_clone(ctx: &Ctx) -> Value {
    let v = ctx.config.current().raw_config.clone();
    if v.is_object() { v } else { json!({}) }
}

fn x_actor(req: &Request) -> Value {
    req.headers().get("x-actor").and_then(|v| v.to_str().ok()).filter(|s| !s.is_empty()).map_or_else(|| "admin".into(), Value::from)
}

/// Die Anmeldung wurde vor der Sperre geprüft. Hat inzwischen ein anderer Aufruf ein Token gesetzt, gilt dessen Token: Vom
/// gleichzeitigen „erstes Token erzeugen“ bekommt nur einer eins.
fn token_still_ok(ctx: &Ctx, headers: &http::HeaderMap) -> Result<(), Response> {
    let cfg = ctx.config.effective();
    if !dvhub_config::js::truthy(cfg.get("apiToken")) || dvhub_core::http::has_valid_bearer(headers, &cfg) {
        return Ok(());
    }
    Err(crate::auth::token_required(if headers.contains_key("authorization") { "bearer_invalid" } else { "bearer_missing" }))
}

async fn token_rotate(req: Request, ctx: Ctx) -> Response {
    let headers = req.headers().clone();
    let old = ctx.config.effective().get("apiToken").and_then(Value::as_str).unwrap_or("").to_string();
    let Some(new_token) = crate::config_model::new_api_token() else {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "persist_failed", "detail": "rng" }));
    };
    let (old_fp, new_fp) = (token_fingerprint(&old), token_fingerprint(&new_token));
    let saved = ctx
        .config
        .with_edit_lock(async {
            token_still_ok(&ctx, &headers)?;
            let mut next = raw_clone(&ctx);
            next["apiToken"] = new_token.clone().into();
            Ok(crate::config_routes::save_and_apply(&ctx, next, false).await)
        })
        .await;
    let saved = match saved {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(e) = saved {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "persist_failed", "detail": e.message() }));
    }
    let cfg = ctx.config.effective();
    let actor_ip = derive_client_ip(&crate::auth::socket_ip(&req), req.headers(), &cfg);
    push_log(
        &ctx,
        "token_rotated",
        json!({ "actor": x_actor(&req), "actorIp": actor_ip, "oldFingerprint": old_fp, "newFingerprint": new_fp }),
        Some(&actor_context(&req)),
        Some(Severity::Info),
    );
    json(StatusCode::OK, &json!({ "ok": true, "token": new_token, "fingerprint": new_fp }))
}

async fn token_revoke(req: Request, ctx: Ctx) -> Response {
    let headers = req.headers().clone();
    let old = ctx.config.effective().get("apiToken").and_then(Value::as_str).unwrap_or("").to_string();
    let old_fp = token_fingerprint(&old);
    let actor = actor_context(&req);
    let saved = ctx
        .config
        .with_edit_lock(async {
            token_still_ok(&ctx, &headers)?;
            if crate::config_routes::lan_needs_token(&ctx.config.effective()) {
                return Err(json(
                    StatusCode::CONFLICT,
                    &json!({
                        "ok": false,
                        "error": "access_would_lock_out",
                        "detail": "Nicht zurückgezogen: Ohne API-Token käme danach niemand mehr in die Oberfläche. Erst den Zugriffsschutz auf \u{201e}Offen\u{201c} stellen, oder das Token neu erzeugen.",
                    }),
                ));
            }
            if crate::config_routes::shuts_out_caller(&ctx, &actor, &headers, &ctx.config.effective(), true) {
                return Err(json(
                    StatusCode::CONFLICT,
                    &json!({
                        "ok": false,
                        "error": "access_would_lock_out",
                        "detail": "Nicht zurückgezogen: Dein Gerät liegt nicht in der Heimnetz-Liste und käme ohne API-Token nicht mehr in die Oberfläche. Erst die Liste anpassen.",
                    }),
                ));
            }
            let mut next = raw_clone(&ctx);
            next["apiToken"] = "".into();
            Ok(crate::config_routes::save_and_apply(&ctx, next, false).await)
        })
        .await;
    let saved = match saved {
        Ok(s) => s,
        Err(r) => return r,
    };
    if let Err(e) = saved {
        return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": "persist_failed", "detail": e.message() }));
    }
    let cfg = ctx.config.effective();
    let actor_ip = derive_client_ip(&crate::auth::socket_ip(&req), req.headers(), &cfg);
    push_log(
        &ctx,
        "token_revoked",
        json!({ "actor": x_actor(&req), "actorIp": actor_ip, "revokedFingerprint": old_fp }),
        Some(&actor_context(&req)),
        Some(Severity::Warn),
    );
    let s = admin_settings();
    if s.service_actions_enabled {
        let svc = s.service_name.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let _ = run("sudo", &["systemctl", "restart", &svc], 5000, None).await;
        });
        return json(StatusCode::OK, &json!({ "ok": true, "restart": "scheduled", "revokedFingerprint": old_fp }));
    }
    json(
        StatusCode::SERVICE_UNAVAILABLE,
        &json!({ "ok": false, "restart": "not_available", "error": "service_actions_disabled", "revokedFingerprint": old_fp }),
    )
}

fn version_label(ctx: &Ctx) -> Value {
    crate::app_version::app_version(&ctx.paths.public_dir).get("versionLabel").cloned().unwrap_or(Value::Null)
}

fn tag_of(v: Option<&str>) -> Value {
    v.map_or(Value::Null, |x| format!("v{x}").into())
}

fn short_sha(v: Option<&str>) -> Value {
    v.map(|s| s.chars().take(7).collect::<String>()).filter(|s| !s.is_empty()).map_or(Value::Null, Value::from)
}

async fn git(args: &[&str], repo: &Path) -> Result<String, ExecErr> {
    run("git", args, 5000, Some(repo)).await.map(|o| o.stdout.trim().to_string())
}

fn lines(s: &str) -> Vec<String> {
    s.split('\n').filter(|l| !l.is_empty()).map(str::to_string).collect()
}

async fn update_check(_req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let appd = app_dir(&ctx.paths.public_dir);
    if read_release_info(&appd).is_some() {
        let (channel, chk, notice) = resolve_package_channel(&ctx, "latest").await;
        let c = match chk {
            Some(c) => c,
            None => match release_helper(&["check", &channel], 60_000).await {
                Ok(c) => c,
                Err(e) => return release_error(&ctx, &e, "update_check_error"),
            },
        };
        let mut update_available = c.get("updateAvailable") == Some(&Value::Bool(true));
        if update_available && let Ok(Some(_)) = package_downgrade(&channel, "latest", false, Some(&c)).await {
            update_available = false;
        }
        let mut r = Map::new();
        r.insert("ok".into(), true.into());
        r.insert("mode".into(), "package".into());
        r.insert("channel".into(), channel.into());
        if let Some(n) = notice {
            r.insert("notice".into(), n.into());
        }
        r.insert(
            "current".into(),
            json!({ "version": version_label(&ctx), "tag": tag_of(s_of(&c, &["current", "version"])), "revision": short_sha(s_of(&c, &["current", "git_sha"])), "release": s_of(&c, &["current", "version"]) }),
        );
        r.insert(
            "latest".into(),
            json!({ "tag": tag_of(s_of(&c, &["latest", "version"])), "revision": short_sha(s_of(&c, &["latest", "git_sha"])), "release": s_of(&c, &["latest", "version"]), "date": s_of(&c, &["latest", "date"]) }),
        );
        r.insert("previous".into(), c.get("previous").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null));
        r.insert("updateAvailable".into(), update_available.into());
        let av: Vec<Value> = c
            .get("availableVersions")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| tag_of(v.as_str().filter(|s| !s.is_empty()))).collect())
            .unwrap_or_default();
        r.insert("availableVersions".into(), av.into());
        r.insert("changelog".into(), c.get("changelog").filter(|v| v.is_array()).cloned().unwrap_or(json!([])));
        return json(StatusCode::OK, &Value::Object(r));
    }
    match git_update_check(&ctx, &appd).await {
        Ok(v) => json(StatusCode::OK, &v),
        Err(e) => json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e.message })),
    }
}

/// git-Modus von `update/check` (Node: Abstand zu `origin/main` bzw. neuestes Release-Tag).
async fn git_update_check(ctx: &Ctx, appd: &Path) -> Result<Value, ExecErr> {
    let repo = repo_root(appd);
    let channel = ctx
        .config
        .current()
        .raw_config
        .get("updateChannel")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("stable")
        .to_string();
    update_helper(&["fetch"], 30_000).await?;
    let local = git(&["rev-parse", "HEAD"], &repo).await?;
    let short = |s: &str| s.chars().take(7).collect::<String>();
    if channel == "stable" {
        let current_tag = git(&["describe", "--tags", "--exact-match", "HEAD"], &repo).await.ok();
        let tags = list_reachable_release_tags(&repo).await;
        if let Some(latest) = select_latest_semver_tag(&tags) {
            let range = match &current_tag {
                Some(c) if c != &latest => Some(format!("{c}..{latest}")),
                Some(_) => None,
                None => Some(format!("HEAD..{latest}")),
            };
            let changelog = match range {
                Some(r) => git(&["log", "--oneline", &r], &repo).await.unwrap_or_default(),
                None => String::new(),
            };
            let available: Vec<String> =
                tags.split('\n').map(str::trim).filter(|t| is_semver_tag(t)).take(10).map(str::to_string).collect();
            return Ok(json!({
                "ok": true, "channel": channel,
                "current": { "version": version_label(ctx), "tag": current_tag, "revision": short(&local) },
                "latest": { "tag": latest, "revision": null },
                "updateAvailable": Some(&latest) != current_tag.as_ref(),
                "availableVersions": available,
                "changelog": lines(&changelog)
            }));
        }
        return branch_drift(ctx, &repo, &channel, &local, current_tag, true).await;
    }
    branch_drift(ctx, &repo, &channel, &local, None, false).await
}

async fn branch_drift(
    ctx: &Ctx,
    repo: &Path,
    channel: &str,
    local: &str,
    current_tag: Option<String>,
    prerelease: bool,
) -> Result<Value, ExecErr> {
    let remote = git(&["rev-parse", "origin/main"], repo).await?;
    let num = |s: String| dvhub_config::js::string_to_number(&s);
    let behind = num(git(&["rev-list", "--count", "HEAD..origin/main"], repo).await?);
    let ahead = num(git(&["rev-list", "--count", "origin/main..HEAD"], repo).await?);
    let changelog = if behind > 0.0 { git(&["log", "--oneline", "HEAD..origin/main"], repo).await? } else { String::new() };
    let mut r = json!({
        "ok": true, "channel": channel,
        "current": { "version": version_label(ctx), "tag": current_tag, "revision": local.chars().take(7).collect::<String>() },
        "latest": { "tag": null, "revision": remote.chars().take(7).collect::<String>() },
        "behind": dvhub_config::js::num(behind), "ahead": dvhub_config::js::num(ahead),
        "updateAvailable": behind > 0.0
    });
    if prerelease {
        r["prerelease"] = true.into();
    }
    r["changelog"] = lines(&changelog).into();
    Ok(r)
}

async fn update_apply(req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let appd = app_dir(&ctx.paths.public_dir);
    if read_release_info(&appd).is_none() {
        let body = match update_body(req).await {
            Ok(b) => b,
            Err(r) => return r,
        };
        return git_apply_unsupported(&ctx, &body);
    }
    let body = match update_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    if dvhub_config::js::truthy(body.get("ref")) {
        return json(
            StatusCode::BAD_REQUEST,
            &json!({ "ok": false, "mode": "package", "error": "ref_not_supported", "detail": "Gezielte Commits gibt es nur bei git-Installationen" }),
        );
    }
    if let Some(r) = channel_switch_busy(&ctx, "update_apply_rejected").await {
        return r;
    }
    let mut target = "latest".to_string();
    match body.get("version") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.is_empty() => {}
        Some(v) => {
            let raw = dvhub_config::js::to_js_string(Some(v));
            match release_version(dvhub_config::js::trim(&raw)).filter(|_| dvhub_config::js::utf16_len(&raw) <= 64) {
                Some(t) => target = t,
                None => {
                    push_log(
                        &ctx,
                        "update_apply_rejected",
                        json!({ "reason": "invalid_version", "got": dvhub_config::js::utf16_prefix(&raw, 64) }),
                        None,
                        None,
                    );
                    return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "mode": "package", "error": "invalid_version" }));
                }
            }
        }
    }
    let (channel, chk, notice) = resolve_package_channel(&ctx, &target).await;
    let ap = match chk {
        Some(c) => c,
        None => match release_helper(&["check", &channel], 60_000).await {
            Ok(c) => c,
            Err(e) => return release_error(&ctx, &e, "update_apply_check_error"),
        },
    };
    let allow = body.get("allowDowngrade") == Some(&Value::Bool(true));
    match package_downgrade(&channel, &target, allow, Some(&ap)).await {
        Err(e) => return release_error(&ctx, &e, "update_apply_check_error"),
        Ok(Some(b)) => {
            push_log(
                &ctx,
                "update_apply_rejected",
                json!({ "reason": "downgrade_blocked", "current": b["current"], "requested": b["target"], "mode": "package" }),
                None,
                None,
            );
            return json(StatusCode::BAD_REQUEST, &b);
        }
        Ok(None) => {}
    }
    let cur = s_of(&ap, &["current", "version"]);
    let to = if target == "latest" { s_of(&ap, &["latest", "version"]).map(str::to_string) } else { Some(target.clone()) };
    if let (Some(c), Some(t)) = (cur, to.as_deref())
        && c == t
    {
        push_log(&ctx, "update_apply_noop", json!({ "current": c, "target": t, "channel": channel }), None, None);
        return json(
            StatusCode::OK,
            &json!({ "ok": true, "mode": "package", "noop": true, "current": c, "target": t, "message": "Bereits auf der neuesten Version" }),
        );
    }
    let mut extra = json!({ "channel": channel, "target": target });
    if let Some(n) = notice {
        extra["notice"] = n.into();
    }
    start_release_job(&ctx, &["install", &target, &channel], "update_package_started", extra, None).await
}

/// git-Modus: Anwenden/Kanalwechsel bauen in Node den Node-Stand neu – für Rust nicht vorhanden (A13).
fn git_apply_unsupported(ctx: &Ctx, body: &Value) -> Response {
    let _ = body;
    push_log(ctx, "update_error", json!({ "error": GIT_UNSUPPORTED }), None, None);
    json(StatusCode::CONFLICT, &json!({ "ok": false, "mode": "git", "error": "git_update_unsupported", "detail": GIT_UNSUPPORTED }))
}

async fn update_status(_req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    if read_release_info(&app_dir(&ctx.paths.public_dir)).is_none() {
        return json(StatusCode::OK, &json!({ "ok": true, "mode": "git" }));
    }
    match release_helper(&["status"], 15_000).await {
        Ok(out) => {
            let sw = settle_channel_switch(&ctx, out.get("status"), Some(&out)).await;
            let mut m = match out {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            m.insert("mode".into(), "package".into());
            if let Some(s) = sw {
                m.insert("channelSwitch".into(), s);
            }
            json(StatusCode::OK, &Value::Object(m))
        }
        Err(e) => release_error(&ctx, &e, "update_status_error"),
    }
}

async fn update_rollback(_req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    if read_release_info(&app_dir(&ctx.paths.public_dir)).is_none() {
        return json(StatusCode::CONFLICT, &json!({ "ok": false, "mode": "git", "error": "Rückweg gibt es nur bei Paket-Installationen" }));
    }
    if let Some(r) = channel_switch_busy(&ctx, "update_rollback_rejected").await {
        return r;
    }
    start_release_job(&ctx, &["rollback"], "update_rollback_started", json!({}), None).await
}

async fn update_channel(req: Request, ctx: Ctx) -> Response {
    if !admin_settings().service_actions_enabled {
        return disabled();
    }
    let body = match parse_body(req).await {
        Ok(b) => b,
        Err(e) => {
            push_log(&ctx, "update_channel_error", json!({ "error": e }), None, None);
            return json(StatusCode::INTERNAL_SERVER_ERROR, &json!({ "ok": false, "error": e }));
        }
    };
    let channel = match body.get("channel").and_then(Value::as_str) {
        Some(c @ ("stable" | "dev")) => c.to_string(),
        _ => return json(StatusCode::BAD_REQUEST, &json!({ "ok": false, "error": "channel must be \"stable\" or \"dev\"" })),
    };
    let allow = body.get("allowDowngrade") == Some(&Value::Bool(true));
    if read_release_info(&app_dir(&ctx.paths.public_dir)).is_some() {
        if let Some(r) = channel_switch_busy(&ctx, "update_channel_rejected").await {
            return r;
        }
        let mut known = None;
        if channel == "dev" {
            match probe_dev_index("latest").await {
                Ok(c) => known = Some(c),
                Err(d) => {
                    push_log(
                        &ctx,
                        "update_channel_rejected",
                        json!({ "channel": channel, "reason": "dev_package_unavailable", "detail": dvhub_config::js::utf16_prefix(&d, 300), "mode": "package" }),
                        None,
                        None,
                    );
                    return json(
                        StatusCode::CONFLICT,
                        &json!({ "ok": false, "mode": "package", "error": "dev_package_unavailable", "message": PACKAGE_DEV_NOTICE, "detail": d, "channel": "stable" }),
                    );
                }
            }
        }
        match package_downgrade(&channel, "latest", allow, known.as_ref()).await {
            Err(e) => return release_error(&ctx, &e, "update_channel_check_error"),
            Ok(Some(b)) => {
                push_log(
                    &ctx,
                    "update_channel_rejected",
                    json!({ "channel": channel, "reason": "downgrade_blocked", "current": b["current"], "target": b["target"], "mode": "package" }),
                    None,
                    None,
                );
                return json(StatusCode::BAD_REQUEST, &b);
            }
            Ok(None) => {}
        }
        let switch_at = crate::server_utils::iso(ctx.clock.now_ms() as f64);
        let c2 = ctx.clone();
        let ch = channel.clone();
        let on_started: OnStarted<'_> = Box::pin(async move {
            let from = c2
                .config
                .current()
                .raw_config
                .get("updateChannel")
                .and_then(Value::as_str)
                .filter(|c| UPDATE_CHANNELS.contains(c))
                .unwrap_or("stable")
                .to_string();
            save_channel(&c2, &ch).await?;
            push_log(&c2, "update_channel_changed", json!({ "channel": ch, "mode": "package" }), None, None);
            let note = json!({ "from": from, "to": ch, "at": switch_at });
            match write_channel_switch(&c2, &note) {
                Ok(()) => start_channel_watch(&c2),
                Err(e) => {
                    *CHANNEL_SWITCH_MEM.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(note);
                    push_log(&c2, "update_channel_switch_note_error", json!({ "error": e.to_string() }), None, None);
                }
            }
            Ok(json!({ "channelSaved": true }))
        });
        return start_release_job(
            &ctx,
            &["install", "latest", &channel],
            "update_package_started",
            json!({ "channel": channel, "target": "latest" }),
            Some(on_started),
        )
        .await;
    }
    // git-Modus mit Dienst-Aktionen: Node baut den Node-Stand neu (A13).
    git_apply_unsupported(&ctx, &body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Befund 14-api P2: eine beschädigte Update-Anfrage startet nicht die weitergehende Standardaktion.
    #[tokio::test]
    async fn update_anfrage_mit_kaputtem_koerper_wird_abgelehnt() {
        let req = |b: &'static str| http::Request::builder().body(axum::body::Body::from(b)).expect("req");
        let r = update_body(req("{kaputt")).await.expect_err("abgelehnt");
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        assert!(update_body(req("")).await.is_ok(), "leer = {{}} wie Node");
        assert!(update_body(req("{\"securityOnly\":true}")).await.is_ok());
    }

    #[test]
    fn versionen_wie_node() {
        assert!(
            is_semver_tag("v1.0.12")
                && is_semver_tag("1.0.13-dev.1")
                && is_semver_tag("1.0.13+build")
                && !is_semver_tag("1.0.13-dev.1+x")
                && !is_semver_tag("main")
                && !is_semver_tag("v1.0")
                && !is_semver_tag("1.0.0-")
        );
        assert!(is_git_sha_ref("84694cce") && !is_git_sha_ref("--upload-pack") && !is_git_sha_ref("abc"));
        assert_eq!(release_version("v1.0.13-dev.20261208.abc").as_deref(), Some("1.0.13-dev.20261208.abc"));
        assert_eq!(release_version("1.0.13+x"), None);
        assert_eq!(compare_semver_tag("v1.0.10", "1.0.9"), std::cmp::Ordering::Greater);
        assert_eq!(compare_semver_tag("1.0.9-dev", "v1.0.9"), std::cmp::Ordering::Equal);
        assert_eq!(select_latest_semver_tag("ci-7\nv1.0.12\nv1.0.11").as_deref(), Some("v1.0.12"));
        assert_eq!(assert_no_downgrade(Some("v1.0.11"), "1.0.12", false, "x").map_err(|e| e.0), Err("downgrade_blocked"));
        assert_eq!(assert_no_downgrade(None, "1.0.12", false, "x").map_err(|e| e.0), Err("version_undeterminable"));
        assert!(assert_no_downgrade(Some("v1.0.11"), "1.0.12", true, "x").is_ok());
        assert_eq!(dev_commit_ms("1.0.13-dev.20261208120000.abc"), Some(1_796_731_200_000));
        assert_eq!(base_version_cmp("1.0.13-dev.1", "1.0.12"), Some(std::cmp::Ordering::Greater));
        assert_eq!(base_version_cmp("x", "1.0.12"), None);
    }

    #[test]
    fn helfer_texte() {
        let e = ExecErr { code: Some(4), stderr: "a\ndvhub-release: Update läuft bereits\n".into(), ..ExecErr::default() };
        assert_eq!(helper_message(&e), "Update läuft bereits");
        assert_eq!(helper_message(&ExecErr::default()), "Fehler");
        assert_eq!(
            parse_upgradable("openssl/stable-security 3.0.15-1 arm64 [upgradable from: 3.0.14-1]"),
            Some(json!({"name": "openssl", "newVersion": "3.0.15-1", "currentVersion": "3.0.14-1"}))
        );
        assert_eq!(parse_upgradable("Listing..."), None);
        assert_eq!(parse_free("              total        used\nMem:           3800        1200 x"), Some((3800.0, 1200.0)));
        assert_eq!(
            parse_df("Filesystem Size Used Avail Use% Mounted\n/dev/root 29G 5.1G 23G 19% /"),
            Some(["29G".to_string(), "5.1G".into(), "23G".into(), "19%".into()])
        );
    }
}
