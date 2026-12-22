//! Kundengesteuerter Fern-Support-Tunnel (Node `services/support-tunnel.js` @84694cce): ein Reverse-SSH-Tunnel zum
//! Relay, nur nach Klick des Kunden, schließt sich nach Ablauf selbst. Zwei Wege wie Node: eigener systemd-Dienst
//! `dvhub-support-tunnel.service` (Auftragsdatei + `systemctl start/stop`) oder Prozess (`autossh`/`ssh`).
//!
//! Alles am System über [`TunnelSys`]; die echte Umsetzung ruft Programme über [`crate::exec::runner`] auf und startet
//! mit `DVHUB_PRUEF_AUSFUEHRER=1` nichts. Routen `/api/support/tunnel/{status,open,close}`.

use crate::relay_sidecar::{
    RELAY_DEFAULT_HOST, RELAY_DEFAULT_PORT, RELAY_DEFAULT_USER, assign_relay_file_ports, read_relay_state, storage_error_code,
};
use crate::vpn_manager::{Child, ChildEvent};
use crate::web::{actor_context, json_res, parse_body, push_log_by};
use base64::Engine;
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use http::Method;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub const TTL_MIN_FLOOR: f64 = 5.0;
pub const TTL_MIN_CEIL: f64 = 240.0;
pub const TTL_MIN_DEFAULT: f64 = 60.0;
pub const RELAY_PORT_MIN: i64 = 49000;
pub const RELAY_PORT_MAX: i64 = 49999;
pub const SUPPORT_RUN_DIR_DEFAULT: &str = "/run/dvhub-support";
pub const TUNNEL_UNIT: &str = "dvhub-support-tunnel.service";
pub const TUNNEL_UNIT_PATH: &str = "/etc/systemd/system/dvhub-support-tunnel.service";
pub const CONTAINER_SSHD_BIN: &str = "/usr/sbin/sshd";
pub const CONTAINER_SSH_PORT_DEFAULT: i64 = 2222;
pub const SUPPORT_WEB_PORT_DEFAULT: i64 = 47822;
const AUTOSSH_CANDIDATES: &[&str] = &["/usr/bin/autossh", "/usr/local/bin/autossh", "/bin/autossh"];
const SSH_CANDIDATES: &[&str] = &["/usr/bin/ssh", "/bin/ssh", "/usr/local/bin/ssh"];
const RELAY_LOCK_TRIES: usize = 20;
const RELAY_LOCK_WAIT_MS: u64 = 250;
const UPDATE_GRACE_MS: i64 = 20 * 60 * 1000;
const AUTOCLOSE_RECHECK_MS: i64 = 2 * 60 * 1000;
const UI_TOKEN_TTL_MS: i64 = 10 * 60 * 1000;
const TTL_WARN_SEC: i64 = 5 * 60;
const ACTIONS_MAX: usize = 30;
const NOTIFY_GAP_MS: i64 = 60 * 1000;
const TMPFS_MAGIC: i64 = 0x0102_1994;

// ── Reine Helfer ─────────────────────────────────────────────────────────────────────────────────────────────────

/// Node `validateRelayPorts(ports)`: beide im Relay-Bereich 49000–49999, verschieden.
pub fn validate_relay_ports(ports: &Value) -> Option<(i64, i64)> {
    let s = to_number(ports.get("shellPort"));
    let w = to_number(ports.get("webPort"));
    let ok = |n: f64| n.fract() == 0.0 && n >= RELAY_PORT_MIN as f64 && n <= RELAY_PORT_MAX as f64;
    (ok(s) && ok(w) && s != w).then_some((s as i64, w as i64))
}

/// Node `normalizePublicKey(text)`: genau eine Zeile `<typ> <base64>`.
pub fn normalize_public_key(text: &Value) -> Option<String> {
    let t = if truthy(Some(text)) { to_js_string(Some(text)) } else { String::new() };
    let lines: Vec<&str> = t.split('\n').map(dvhub_config::js::trim).filter(|l| !l.is_empty()).collect();
    if lines.len() != 1 {
        return None;
    }
    let mut it = lines[0].split(char::is_whitespace).filter(|x| !x.is_empty());
    // JS `split(/\s+/)` auf getrimmter Zeile: erstes und zweites Feld.
    let typ = it.next().unwrap_or("");
    let data = it.next().unwrap_or("");
    let type_ok = matches!(typ, "ssh-ed25519" | "ssh-rsa" | "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521");
    let body = data.trim_end_matches('=');
    let pads = data.len() - body.len();
    let data_ok = !body.is_empty() && pads <= 3 && body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    (type_ok && data_ok && data.len() <= 2000).then(|| format!("{typ} {data}"))
}

/// Node `Buffer.from(b64, 'base64')` (nachsichtig: fremde Zeichen fallen weg, `-_` wie `+/`, Ende beim ersten `=`).
fn lenient_b64(s: &str) -> Vec<u8> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    let mut clean = String::new();
    for c in s.chars() {
        match c {
            '=' => break,
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => clean.push(c),
            '-' => clean.push('+'),
            '_' => clean.push('/'),
            _ => {}
        }
    }
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let eng = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true).with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    eng.decode(clean.as_bytes()).unwrap_or_default()
}

/// Node `sshKeyFingerprint(pubKeyContents)`: `SHA256:<base64 ohne =>` über die Schlüsseldaten.
pub fn ssh_key_fingerprint(contents: &str) -> Option<String> {
    let parts: Vec<&str> = dvhub_config::js::trim(contents).split(char::is_whitespace).filter(|x| !x.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    let der = lenient_b64(parts[1]);
    if der.is_empty() {
        return None;
    }
    let h = <sha2::Sha256 as sha2::Digest>::digest(&der);
    Some(format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(h)))
}

/// Node `clampTtlMin(value, fallback)`.
pub fn clamp_ttl_min(value: Option<&Value>, fallback: Option<&Value>) -> f64 {
    let n = to_number(value);
    if !n.is_finite() || n <= 0.0 {
        let f = fallback.cloned().unwrap_or_else(|| num(TTL_MIN_DEFAULT));
        return clamp_ttl_min(Some(&f), Some(&num(TTL_MIN_DEFAULT)));
    }
    dvhub_types::js::math_round(n).clamp(TTL_MIN_FLOOR, TTL_MIN_CEIL)
}

/// Node `supportWebPort(env)`.
pub fn support_web_port_from(v: Option<&str>) -> i64 {
    let n = v.map_or(f64::NAN, dvhub_config::js::string_to_number);
    if n.fract() == 0.0 && n > 0.0 && n < 65536.0 { n as i64 } else { SUPPORT_WEB_PORT_DEFAULT }
}
pub fn support_web_port() -> i64 {
    support_web_port_from(std::env::var("DVHUB_SUPPORT_WEB_PORT").ok().as_deref())
}

/// Node `buildTunnelArgs(opts, { binary })`; `Err` = Node-Fehlertext.
pub fn build_tunnel_args(o: &Value, binary: &str) -> Result<Vec<String>, String> {
    let g = |k: &str| o.get(k);
    let local_shell = Some(to_number(g("localShellPort"))).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(22.0);
    let local_web = Some(to_number(g("localWebPort"))).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(80.0);
    let int_pos = |k: &str| {
        let n = to_number(g(k));
        n.fract() == 0.0 && n > 0.0
    };
    let s_ok = |k: &str| g(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let mut errs = Vec::new();
    if !s_ok("host") {
        errs.push("host");
    }
    if !int_pos("port") {
        errs.push("port");
    }
    if !s_ok("user") {
        errs.push("user");
    }
    if !int_pos("shellPort") {
        errs.push("shellPort");
    }
    if !int_pos("webPort") {
        errs.push("webPort");
    }
    if !s_ok("keyPath") {
        errs.push("keyPath");
    }
    if !errs.is_empty() {
        return Err(format!("support tunnel misconfigured: missing/invalid {}", errs.join(", ")));
    }
    let n = |k: &str| dvhub_config::js::to_js_string(Some(&num(to_number(g(k)))));
    let f = |x: f64| dvhub_config::js::to_js_string(Some(&num(x)));
    let mut a: Vec<String> = Vec::new();
    if binary == "autossh" {
        a.extend(["-M".into(), "0".into()]);
    }
    for x in [
        "-N",
        "-T",
        "-o",
        "ServerAliveInterval=30",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "IdentitiesOnly=yes",
    ] {
        a.push(x.into());
    }
    if let Some(k) = g("knownHostsPath").filter(|v| truthy(Some(v))) {
        a.extend(["-o".into(), format!("UserKnownHostsFile={}", to_js_string(Some(k)))]);
    }
    a.extend([
        "-R".into(),
        format!("127.0.0.1:{}:127.0.0.1:{}", n("shellPort"), f(local_shell)),
        "-R".into(),
        format!("127.0.0.1:{}:127.0.0.1:{}", n("webPort"), f(local_web)),
        "-p".into(),
        n("port"),
        "-i".into(),
        to_js_string(g("keyPath")),
        format!("{}@{}", to_js_string(g("user")), to_js_string(g("host"))),
    ]);
    Ok(a)
}

/// Node `sshdListeningOnPort22`: `Some(true/false)`, `None` = `/proc/net/tcp*` nicht lesbar.
pub fn sshd_listening_on_22(read: impl Fn(&str) -> Option<String>) -> Option<bool> {
    let mut any = false;
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Some(data) = read(f) else { continue };
        any = true;
        for line in data.split('\n').skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 4 || cols[3] != "0A" {
                continue;
            }
            let port = cols[1].split(':').nth(1).unwrap_or("");
            let hex: String = port.chars().take_while(char::is_ascii_hexdigit).collect();
            if !hex.is_empty() && i64::from_str_radix(&hex, 16).ok() == Some(22) {
                return Some(true);
            }
        }
    }
    any.then_some(false)
}

/// Node `readApplianceId(dataDir)`.
pub fn read_appliance_id(data_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(data_dir.join("appliance-id")).ok()?;
    let raw = dvhub_config::js::trim(&raw).to_lowercase();
    (!raw.is_empty() && raw.len() <= 36 && raw.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).then_some(raw)
}

fn js_slice_tail(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    c[c.len().saturating_sub(n)..].iter().collect()
}
fn js_slice_head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ── Systemzugriff ────────────────────────────────────────────────────────────────────────────────────────────────

/// Alles, was der Tunnel am System anfasst (Tests und Prüfstand ersetzen es).
#[async_trait::async_trait]
pub trait TunnelSys: Send + Sync {
    /// Gibt es diese Programmdatei (`/usr/bin/autossh` …)?
    fn bin_exists(&self, p: &str) -> bool;
    /// Inhalt von `/proc/net/tcp*`.
    fn read_proc(&self, p: &str) -> Option<String>;
    /// Node `spawn(bin, args, { stdio: ['ignore','ignore','pipe'] })`.
    fn spawn(&self, bin: &str, args: &[String]) -> Result<Child, String>;
    /// `sudo -n systemctl <action> dvhub-support-tunnel.service` (Frist 15 s); `Err` = Fehlertext (≤ 300 Zeichen).
    async fn systemctl(&self, action: &str) -> Result<(), String>;
    /// Eigener Dienst vorhanden (nicht im Container)?
    fn unit_mode(&self) -> bool;
    /// Node `process.kill(pid, 0)` (EPERM zählt als lebendig).
    fn is_alive(&self, pid: i64) -> bool;
    /// `/proc/sys/kernel/random/boot_id`.
    fn boot_id(&self) -> Option<String>;
    /// Geprüfter flüchtiger Ordner (`checkSupportRunDir`), sonst `None`.
    fn run_dir(&self) -> Option<PathBuf>;
    fn in_container(&self) -> bool;
    fn sshd_ready(&self) -> bool;
    async fn sleep(&self, ms: u64);
}

/// Node `checkSupportRunDir(dir)`: Ordner (kein Verweis), gehört uns, Rechte 700, tmpfs.
pub fn check_support_run_dir(dir: &Path) -> Result<(), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let st = std::fs::symlink_metadata(dir).map_err(|_| "missing")?;
    if st.file_type().is_symlink() || !st.is_dir() {
        return Err("not_dir");
    }
    if st.uid() != rustix::process::getuid().as_raw() {
        return Err("owner");
    }
    if st.mode() & 0o777 != 0o700 {
        return Err("mode");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let fs = rustix::fs::statfs(dir).map_err(|_| "not_tmpfs")?;
        #[allow(clippy::unnecessary_cast)]
        if fs.f_type as i64 != TMPFS_MAGIC {
            return Err("not_tmpfs");
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = TMPFS_MAGIC;
        Err("not_tmpfs")
    }
}

/// Echter Systemzugriff (Programme über [`crate::exec::runner`]; Prüf-Modus startet nichts).
pub struct RealTunnelSys;

#[async_trait::async_trait]
impl TunnelSys for RealTunnelSys {
    fn bin_exists(&self, p: &str) -> bool {
        Path::new(p).exists()
    }
    fn read_proc(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }
    fn spawn(&self, bin: &str, args: &[String]) -> Result<Child, String> {
        crate::vpn_manager::spawn_process(bin, args)
    }
    async fn systemctl(&self, action: &str) -> Result<(), String> {
        let args: Vec<String> = ["-n", "systemctl", action, TUNNEL_UNIT].iter().map(|s| (*s).to_string()).collect();
        match crate::exec::runner().run("sudo", &args, 15_000).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let t = if e.stderr.is_empty() { e.message } else { e.stderr };
                Err(js_slice_head(dvhub_config::js::trim(&t), 300))
            }
        }
    }
    fn unit_mode(&self) -> bool {
        !self.in_container() && Path::new(TUNNEL_UNIT_PATH).exists()
    }
    fn is_alive(&self, pid: i64) -> bool {
        // Ohne Signalrecht: `/proc/<pid>` (Linux); Node `process.kill(pid, 0)`.
        pid > 0 && Path::new(&format!("/proc/{pid}")).exists()
    }
    fn boot_id(&self) -> Option<String> {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
    fn run_dir(&self) -> Option<PathBuf> {
        let p = PathBuf::from(std::env::var("DVHUB_SUPPORT_RUN_DIR").unwrap_or_else(|_| SUPPORT_RUN_DIR_DEFAULT.into()));
        (p.is_absolute() && check_support_run_dir(&p).is_ok()).then_some(p)
    }
    fn in_container(&self) -> bool {
        std::env::var("DVHUB_RUNTIME").is_ok_and(|v| v == "container")
    }
    fn sshd_ready(&self) -> bool {
        std::env::var("DVHUB_SUPPORT_SSHD_READY").is_ok_and(|v| v == "1")
    }
    async fn sleep(&self, ms: u64) {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
}

/// Benachrichtigung (Node `ctx.notifyDirect`), fire-and-forget.
pub type Notify = Arc<dyn crate::license::DirectNotify>;

// ── Zustand ──────────────────────────────────────────────────────────────────────────────────────────────────────

struct ChildRef {
    id: u64,
    kill: Arc<dyn Fn(&str) + Send + Sync>,
}

#[derive(Default)]
struct Inner {
    child: Option<ChildRef>,
    sshd: Option<ChildRef>,
    next_id: u64,
    opened_at: Option<i64>,
    expires_at: Option<i64>,
    timer: Option<tokio::task::JoinHandle<()>>,
    last_error: Option<String>,
    last_error_at: Option<i64>,
    last_opened_by: Option<Value>,
    mem_ports: Option<(i64, i64, String)>,
    ui_token: Option<String>,
    ui_token_at: i64,
    actions: Option<Vec<Value>>,
    last_notified: HashMap<String, i64>,
}

/// Pfade unter `<data>/support` bzw. im flüchtigen Ordner (Node `supportPaths()`).
#[derive(Debug, Clone)]
pub struct SupportPaths {
    pub data_dir: PathBuf,
    pub sup_dir: PathBuf,
    pub run_dir: Option<PathBuf>,
    pub volatile_ports: Option<PathBuf>,
    pub legacy_request: PathBuf,
    pub legacy_state: PathBuf,
    pub legacy_log: PathBuf,
    pub key: PathBuf,
    pub pubkey: PathBuf,
    pub known_hosts: PathBuf,
    pub relay_json: PathBuf,
    pub request: PathBuf,
    pub state: PathBuf,
    pub process_state: PathBuf,
    pub log: PathBuf,
    pub actions: PathBuf,
    pub sshd_config: PathBuf,
    pub support_keys: PathBuf,
}

/// Relay-Angaben (Node `relayConfig()`).
#[derive(Debug, Clone)]
struct RelayCfg {
    ports_volatile: bool,
    host: String,
    port: f64,
    user: String,
    shell_port: f64,
    web_port: f64,
    auto_close_min: f64,
    local_shell_port: f64,
    local_web_port: i64,
    local_user_enabled: bool,
}

/// Der Tunnel-Dienst (Node `createSupportTunnel(ctx)`).
pub struct SupportTunnel {
    ctx: Ctx,
    sys: Arc<dyn TunnelSys>,
    notify: RwLock<Option<Notify>>,
    update_started: RwLock<Option<Arc<dyn Fn() -> Option<i64> + Send + Sync>>>,
    st: Mutex<Inner>,
    /// Öffnen läuft nur einzeln: prüfen, starten und merken ist ein Schritt (Node läuft
    /// synchron in einem Durchlauf).
    open_gate: Mutex<()>,
    me: OnceLock<std::sync::Weak<SupportTunnel>>,
}

fn file_json(p: &Path) -> Option<Map<String, Value>> {
    let t = std::fs::read_to_string(p).ok()?;
    match dvhub_config::load::parse_json_text(&t).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

fn write_file_atomic(p: &Path, text: &str, mode: u32) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let tmp = PathBuf::from(format!("{}.tmp-{}", p.display(), std::process::id()));
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(mode));
        drop(f);
        std::fs::rename(&tmp, p)
    })
}

impl SupportTunnel {
    pub fn new(ctx: Ctx, sys: Arc<dyn TunnelSys>) -> Arc<Self> {
        let t = Arc::new(Self {
            ctx,
            sys,
            notify: RwLock::new(None),
            update_started: RwLock::new(None),
            st: Mutex::new(Inner::default()),
            open_gate: Mutex::new(()),
            me: OnceLock::new(),
        });
        let _ = t.me.set(Arc::downgrade(&t));
        t
    }

    /// Node `ctx.notifyDirect` (Benachrichtigungsdienst).
    pub fn set_notify_direct(&self, n: Notify) {
        *self.notify.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(n);
    }

    /// Node `ctx.lastUpdateStartedAt` (`dvhub-api` `admin_routes::last_update_started_at`), über `serve` gesetzt.
    pub fn set_update_started_source(&self, f: Arc<dyn Fn() -> Option<i64> + Send + Sync>) {
        *self.update_started.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(f);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        dvhub_core::disk::lock(&self.st)
    }
    fn now(&self) -> i64 {
        self.ctx.clock.now_ms()
    }
    fn arc(&self) -> Option<Arc<Self>> {
        self.me.get().and_then(std::sync::Weak::upgrade)
    }
    fn log(&self, event: &str, details: Value, actor: Option<&Value>) {
        push_log_by(&self.ctx, event, details, actor.unwrap_or(&Value::Null));
    }
    fn set_error(&self, msg: Option<String>) {
        let now = self.now();
        let mut s = self.lock();
        s.last_error = msg.filter(|m| !m.is_empty());
        s.last_error_at = s.last_error.as_ref().map(|_| now);
    }
    fn last_error(&self) -> Value {
        self.lock().last_error.clone().map_or(Value::Null, Value::String)
    }
    fn update_in_progress(&self) -> bool {
        let f = self.update_started.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        f.and_then(|f| f()).is_some_and(|t| t > 0 && self.now() - t < UPDATE_GRACE_MS)
    }
    fn times(&self) -> (Value, Value) {
        let s = self.lock();
        (s.opened_at.map_or(Value::Null, |x| json!(x)), s.expires_at.map_or(Value::Null, |x| json!(x)))
    }
    fn times_obj(&self, mut m: Map<String, Value>) -> Value {
        let (o, e) = self.times();
        m.insert("openedAt".into(), o);
        m.insert("expiresAt".into(), e);
        Value::Object(m)
    }

    fn notify_tunnel(&self, title: &str, body: &str, level: &str) {
        let n = self.notify.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(n) = n {
            let (t, b, l) = (title.to_string(), body.to_string(), level.to_string());
            tokio::spawn(async move {
                let _ = n.send_direct("support_tunnel", &l, &t, &b).await;
            });
        }
    }
    fn notify_closed(&self, reason: &str) {
        let body = if reason == "auto_close" {
            "Der Support-Tunnel wurde nach Ablauf der Zeit automatisch geschlossen."
        } else {
            "Der Support-Tunnel wurde geschlossen."
        };
        self.notify_tunnel("Support-Tunnel geschlossen", body, "info");
    }

    /// Node `supportPaths()`.
    pub fn support_paths(&self) -> SupportPaths {
        let data_dir = self.ctx.paths.data_dir.clone();
        let sup = data_dir.join("support");
        let run = self.sys.run_dir();
        let vol = run.clone().unwrap_or_else(|| sup.clone());
        SupportPaths {
            volatile_ports: run.as_ref().map(|r| r.join("relay-ports.json")),
            legacy_request: sup.join("tunnel.json"),
            legacy_state: sup.join("tunnel-state.json"),
            legacy_log: sup.join("tunnel.log"),
            key: sup.join("relay_id_ed25519"),
            pubkey: sup.join("relay_id_ed25519.pub"),
            known_hosts: sup.join("known_hosts"),
            relay_json: sup.join("relay.json"),
            request: vol.join("tunnel.json"),
            state: vol.join("tunnel-state.json"),
            process_state: sup.join("tunnel-process.json"),
            log: vol.join("tunnel.log"),
            actions: sup.join("actions.json"),
            sshd_config: sup.join("sshd_config"),
            support_keys: sup.join("support_authorized_keys"),
            run_dir: run,
            sup_dir: sup,
            data_dir,
        }
    }

    fn volatile_ports(&self, p: &SupportPaths) -> Option<(i64, i64)> {
        let aid = read_appliance_id(&p.data_dir)?;
        if let Some((s, w, a)) = self.lock().mem_ports.clone()
            && a == aid
        {
            return Some((s, w));
        }
        let o = file_json(p.volatile_ports.as_ref()?)?;
        let v = validate_relay_ports(&Value::Object(o.clone()))?;
        let boot = self.sys.boot_id().map_or(Value::Null, Value::String);
        (o.get("applianceId") == Some(&Value::String(aid)) && o.get("bootId").cloned().unwrap_or(Value::Null) == boot).then_some(v)
    }
    fn keep_volatile_ports(&self, p: &SupportPaths, v: (i64, i64)) {
        let aid = read_appliance_id(&p.data_dir);
        self.lock().mem_ports = Some((v.0, v.1, aid.clone().unwrap_or_default()));
        if let Some(vp) = &p.volatile_ports {
            let o = json!({ "shellPort": v.0, "webPort": v.1, "applianceId": aid, "bootId": self.sys.boot_id() });
            let _ = write_file_atomic(vp, &format!("{o}\n"), 0o600);
        }
    }
    fn drop_volatile_ports(&self, p: &SupportPaths) {
        self.lock().mem_ports = None;
        if let Some(vp) = &p.volatile_ports {
            let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(vp));
        }
    }

    fn relay_config(&self) -> RelayCfg {
        let cfg = self.ctx.config.effective();
        let support = cfg.get("support").cloned().unwrap_or(Value::Null);
        let cfg_relay = support.get("relay").cloned().unwrap_or(Value::Null);
        let p = self.support_paths();
        let side = read_relay_state(&p.relay_json).data;
        let vol = self.volatile_ports(&p);
        let present = |v: Option<&Value>| !matches!(v, None | Some(Value::Null)) && v != Some(&Value::String(String::new()));
        let pick = |key: &str, dflt: Value| -> Value {
            if present(cfg_relay.get(key)) {
                return cfg_relay[key].clone();
            }
            if let Some((s, w)) = vol {
                if key == "shellPort" {
                    return json!(s);
                }
                if key == "webPort" {
                    return json!(w);
                }
            }
            if present(side.get(key)) {
                return side[key].clone();
            }
            dflt
        };
        let cfg_ports = ["shellPort", "webPort"].iter().any(|k| present(cfg_relay.get(*k)));
        let or0 = |x: f64, d: f64| if x == 0.0 || x.is_nan() { d } else { x };
        let in_c = self.sys.in_container();
        RelayCfg {
            ports_volatile: vol.is_some() && !cfg_ports,
            host: to_js_string(Some(&pick("host", json!(RELAY_DEFAULT_HOST)))),
            port: or0(to_number(Some(&pick("port", json!(RELAY_DEFAULT_PORT)))), RELAY_DEFAULT_PORT as f64),
            user: to_js_string(Some(&pick("user", json!(RELAY_DEFAULT_USER)))),
            shell_port: or0(to_number(Some(&pick("shellPort", json!(0)))), 0.0),
            web_port: or0(to_number(Some(&pick("webPort", json!(0)))), 0.0),
            auto_close_min: clamp_ttl_min(support.get("tunnel").and_then(|t| t.get("autoCloseMin")), Some(&num(TTL_MIN_DEFAULT))),
            local_shell_port: if in_c {
                or0(
                    std::env::var("DVHUB_SUPPORT_SSH_PORT").map_or(f64::NAN, |s| dvhub_config::js::string_to_number(&s)),
                    CONTAINER_SSH_PORT_DEFAULT as f64,
                )
            } else {
                22.0
            },
            local_web_port: support_web_port(),
            local_user_enabled: support.get("localUser").and_then(|l| l.get("enabled")) != Some(&Value::Bool(false)),
        }
    }

    fn unit_state(&self) -> Option<(Option<i64>, Option<i64>)> {
        let p = self.support_paths();
        let st = file_json(&p.state).or_else(|| p.run_dir.as_ref().and_then(|_| file_json(&p.legacy_state)))?;
        let pid = to_number(st.get("pid"));
        let exp = to_number(st.get("expiresAt"));
        if pid.fract() != 0.0 || pid <= 1.0 || !self.sys.is_alive(pid as i64) {
            return None;
        }
        if exp.is_finite() && exp < self.now() as f64 {
            return None;
        }
        let started = to_number(st.get("startedAt"));
        let opened = (started != 0.0 && !started.is_nan()).then_some(started as i64);
        Some((opened, exp.is_finite().then_some(exp as i64)))
    }

    fn read_tunnel_log(&self) -> Option<String> {
        let p = self.support_paths();
        let files = if p.run_dir.is_some() { vec![p.log.clone(), p.legacy_log.clone()] } else { vec![p.log.clone()] };
        files.iter().find_map(|f| std::fs::read(f).ok().map(|b| String::from_utf8_lossy(&b).into_owned()))
    }

    fn unit_last_error_info(&self) -> Option<(String, Option<i64>)> {
        let log = self.read_tunnel_log()?;
        let lines: Vec<&str> = dvhub_config::js::trim(&log).split('\n').collect();
        let info = |l: &str| {
            l.starts_with("Tunnel: Relay ")
                || l.starts_with("Tunnel nach Ablauf geschlossen")
                || l.starts_with("Auftrag abgelaufen")
                || l.starts_with("Versuch: ")
        };
        let kept: Vec<&str> = lines.iter().copied().filter(|l| !l.is_empty() && !info(l)).collect();
        let tail = kept[kept.len().saturating_sub(3)..].join(" | ");
        if tail.is_empty() {
            return None;
        }
        let first = lines.first().copied().unwrap_or("");
        let at = first.strip_prefix("Versuch: ").filter(|ts| attempt_ts_ok(ts)).and_then(crate::jsdate::date_parse);
        Some((js_slice_tail(&tail, 500), at))
    }
    fn unit_last_error(&self) -> Option<String> {
        self.unit_last_error_info().map(|x| x.0).filter(|s| !s.is_empty())
    }

    /// `{ open, openedAt, expiresAt, openedBy }`.
    fn current_state(&self) -> (bool, Option<i64>, Option<i64>, Value) {
        if self.sys.unit_mode() {
            let Some((o, e)) = self.unit_state() else { return (false, None, None, Value::Null) };
            let p = self.support_paths();
            let req = file_json(&p.request).or_else(|| p.run_dir.as_ref().and_then(|_| file_json(&p.legacy_request)));
            let by = req.and_then(|r| r.get("openedBy").filter(|v| truthy(Some(v))).cloned()).unwrap_or(Value::Null);
            return (true, o, e, by);
        }
        let s = self.lock();
        let open = s.child.is_some();
        (open, s.opened_at, s.expires_at, if open { s.last_opened_by.clone().unwrap_or(Value::Null) } else { Value::Null })
    }

    /// Node `publicKey()`: öffentlicher Relay-Schlüssel der Box (fürs Portal).
    pub fn public_key(&self) -> Option<Value> {
        let t = std::fs::read_to_string(self.support_paths().pubkey).ok()?;
        let pubk = normalize_public_key(&Value::String(t))?;
        let fp = ssh_key_fingerprint(&pubk);
        Some(json!({ "pubkey": pubk, "fingerprint": fp }))
    }

    /// Ports in `relay.json` unter der Sperre des `support/`-Ordners (Node: `flock -n <supDir> relay-sidecar.mjs ports`).
    async fn write_ports_locked(&self, p: &SupportPaths, v: (i64, i64)) -> Value {
        let ports = json!({ "shellPort": v.0, "webPort": v.1 });
        for _ in 0..RELAY_LOCK_TRIES {
            let dir = match std::fs::File::open(&p.sup_dir) {
                Ok(d) => d,
                Err(_) => return json!({ "ok": false, "error": "lock_unavailable", "detail": "lock_unavailable" }),
            };
            match rustix::fs::flock(&dir, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => return assign_relay_file_ports(&p.relay_json, &ports),
                Err(rustix::io::Errno::WOULDBLOCK) => {}
                Err(_) => return json!({ "ok": false, "error": "lock_unavailable", "detail": "lock_unavailable" }),
            }
            drop(dir);
            self.sys.sleep(RELAY_LOCK_WAIT_MS).await;
        }
        json!({ "ok": false, "error": "lock_busy", "detail": "lock_busy" })
    }

    /// Node `assignRelayPorts(ports, actor)`: vom Portal zugeteilte Relay-Ports übernehmen; lässt sich die Datei nicht
    /// schreiben, gelten sie flüchtig (Speicher bzw. `/run`), `persisted: false`.
    pub async fn assign_relay_ports(&self, ports: &Value, actor: Option<&Value>) -> Value {
        let Some(v) = validate_relay_ports(ports) else { return json!({ "ok": false, "error": "invalid_ports" }) };
        let p = self.support_paths();
        let has = || {
            let cur = read_relay_state(&p.relay_json);
            cur.state == "ok" && to_number(cur.data.get("shellPort")) == v.0 as f64 && to_number(cur.data.get("webPort")) == v.1 as f64
        };
        if has() {
            self.drop_volatile_ports(&p);
            return json!({ "ok": true, "changed": false });
        }
        let r = self.write_ports_locked(&p, v).await;
        if r.get("ok") != Some(&Value::Bool(true)) {
            let err = r.get("error").and_then(Value::as_str).unwrap_or("");
            let volatile_ok =
                ["write_failed", "relay_unreadable", "relay_changed", "lock_busy", "lock_unavailable", "helper_failed"].contains(&err);
            let s = |k: &str| r.get(k).filter(|x| truthy(Some(x))).cloned();
            if !volatile_ok {
                return json!({ "ok": false, "error": s("error").unwrap_or(json!("write_failed")), "detail": s("detail").unwrap_or(json!("unknown")) });
            }
            let detail = s("detail").or_else(|| s("error")).unwrap_or(json!("unknown"));
            self.keep_volatile_ports(&p, v);
            self.log(
                "support_tunnel_ports_volatile",
                json!({ "shellPort": v.0, "webPort": v.1, "reason": r.get("error"), "detail": detail }),
                actor,
            );
            return json!({ "ok": true, "changed": true, "persisted": false, "detail": detail });
        }
        self.drop_volatile_ports(&p);
        let changed = r.get("changed") == Some(&Value::Bool(true));
        if changed {
            self.log("support_tunnel_ports_assigned", json!({ "shellPort": v.0, "webPort": v.1 }), actor);
        }
        let mut out = json!({ "ok": true, "changed": changed });
        if r.get("durable") == Some(&Value::Bool(false)) {
            out["durable"] = json!(false);
        }
        out
    }

    fn shell_state(&self, rc: &RelayCfg) -> (bool, Value) {
        let p = self.support_paths();
        if self.sys.in_container() {
            let ok = self.sys.sshd_ready() && p.sshd_config.exists() && p.support_keys.exists();
            return (ok, if ok { Value::Null } else { json!("container_sshd_not_ready") });
        }
        if !rc.local_user_enabled {
            return (false, json!("local_user_disabled"));
        }
        if sshd_listening_on_22(|f| self.sys.read_proc(f)) == Some(false) {
            return (false, json!("sshd_not_listening"));
        }
        (true, Value::Null)
    }

    fn reconcile_unit_close(&self) {
        if !self.sys.unit_mode() {
            return;
        }
        let opened = self.lock().opened_at.is_some();
        if !opened || self.unit_state().is_some() {
            return;
        }
        let (o, e) = self.times();
        let exp = self.lock().expires_at.unwrap_or(0);
        let reason = if exp <= self.now() { "auto_close" } else { "unit_exited" };
        let detail = self.unit_last_error();
        let by = {
            let mut s = self.lock();
            if let Some(t) = s.timer.take() {
                t.abort();
            }
            s.opened_at = None;
            s.expires_at = None;
            s.last_opened_by.take()
        };
        let mut d = json!({ "reason": reason, "external": true });
        if let Some(x) = detail {
            d["detail"] = json!(x);
        }
        d["openedAt"] = o;
        d["expiresAt"] = e;
        self.log("support_tunnel_closed", d, by.as_ref());
        self.notify_closed(reason);
    }

    fn issue_ui_token(&self) -> String {
        let t = self.now();
        let mut s = self.lock();
        if s.ui_token.is_none() || t - s.ui_token_at > UI_TOKEN_TTL_MS {
            let mut b = [0u8; 16];
            if getrandom::fill(&mut b).is_err() {
                // Ohne Zufall kein Nonce, das jemand erraten könnte: Zeit + Zähler gehasht.
                let h = <sha2::Sha256 as sha2::Digest>::digest(format!("{t}:{}:{}", std::process::id(), s.next_id).as_bytes());
                b.copy_from_slice(&h[..16]);
            }
            s.ui_token = Some(hex::encode(b));
            s.ui_token_at = t;
        }
        s.ui_token.clone().unwrap_or_default()
    }

    /// Node `consumeUiToken(candidate)`: einmalig, 10 min gültig, zeitkonstant verglichen.
    pub fn consume_ui_token(&self, candidate: Option<&Value>) -> bool {
        let now = self.now();
        let mut s = self.lock();
        let (Some(tok), Some(Value::String(c))) = (s.ui_token.clone(), candidate) else { return false };
        if now - s.ui_token_at > UI_TOKEN_TTL_MS {
            s.ui_token = None;
            return false;
        }
        if c.len() != tok.len() {
            return false;
        }
        let ok = crate::web::ct_eq(c.as_bytes(), tok.as_bytes());
        if ok {
            s.ui_token = None;
            s.ui_token_at = 0;
        }
        ok
    }

    fn ttl_fields(&self, open: bool, exp: Option<i64>) -> (Value, bool) {
        let t = self.now();
        match (open, exp) {
            (true, Some(e)) if e != 0 => {
                (json!((dvhub_types::js::math_round((e - t) as f64 / 1000.0)).max(0.0) as i64), e - t <= TTL_WARN_SEC * 1000)
            }
            _ => (Value::Null, false),
        }
    }

    /// Node `status()` (Route `GET /api/support/tunnel/status`).
    pub fn status(&self) -> Value {
        self.reconcile_unit_close();
        let rc = self.relay_config();
        let p = self.support_paths();
        let aid = read_appliance_id(&p.data_dir);
        let provisioned = aid.is_some() && p.key.exists() && rc.shell_port > 0.0 && rc.web_port > 0.0;
        let (open, o, e, by) = self.current_state();
        let err: Option<(String, Option<i64>)> = if open {
            None
        } else {
            let mine = {
                let s = self.lock();
                s.last_error.clone().map(|x| (x, s.last_error_at))
            };
            if self.sys.unit_mode() { self.unit_last_error_info().or(mine) } else { mine }
        };
        let (ttl, soon) = self.ttl_fields(open, e);
        let (shell_ok, shell_reason) = self.shell_state(&rc);
        let fp = std::fs::read_to_string(&p.pubkey).ok().and_then(|t| ssh_key_fingerprint(&t));
        let capable = AUTOSSH_CANDIDATES.iter().chain(SSH_CANDIDATES).any(|c| self.sys.bin_exists(c));
        let opt = |x: Option<i64>| x.map_or(Value::Null, |v| json!(v));
        json!({
            "open": open,
            "openedAt": opt(o),
            "openedBy": by,
            "expiresAt": opt(e),
            "ttlRemainingSec": ttl,
            "expiringSoon": soon,
            "provisioned": provisioned,
            "applianceId": aid,
            "applianceKeyFingerprint": fp,
            "relay": { "host": rc.host, "port": num(rc.port), "user": rc.user, "shellPort": num(rc.shell_port), "webPort": num(rc.web_port) },
            "localUserEnabled": rc.local_user_enabled,
            "autoCloseMin": num(rc.auto_close_min),
            "mode": if self.sys.unit_mode() { "service" } else { "process" },
            "capable": capable,
            "loginUser": if self.sys.in_container() { "dvhub" } else { "dvhub-support" },
            "shellAvailable": shell_ok,
            "shellReason": shell_reason,
            "lastError": err.as_ref().map(|x| x.0.clone()),
            "lastErrorAt": err.and_then(|x| x.1),
            "portsVolatile": rc.ports_volatile,
            "uiToken": self.issue_ui_token(),
            "recentActions": self.recent_actions(),
        })
    }

    /// Node `liteStatus()` (für `/api/status`: offen?, Restzeit, letzte heikle Änderungen).
    pub fn lite_status(&self) -> Value {
        self.reconcile_unit_close();
        let (open, o, e, _) = self.current_state();
        let since = open.then(|| o.unwrap_or(0));
        let changes: Vec<Value> = match since {
            None => Vec::new(),
            Some(since) => self
                .recent_actions()
                .into_iter()
                .filter(|a| {
                    truthy(a.get("kind"))
                        && a.get("ts").and_then(Value::as_str).and_then(crate::jsdate::date_parse).is_some_and(|t| t >= since)
                })
                .take(3)
                .map(|a| {
                    let mut m = Map::new();
                    for k in ["ts", "kind", "label", "route"] {
                        if let Some(v) = a.get(k) {
                            m.insert(k.into(), v.clone());
                        }
                    }
                    Value::Object(m)
                })
                .collect(),
        };
        let (ttl, soon) = self.ttl_fields(open, e);
        json!({ "open": open, "expiresAt": e, "ttlRemainingSec": ttl, "expiringSoon": soon, "recentChanges": changes })
    }

    /// Node `recentActions()` (höchstens 60, neueste zuerst).
    pub fn recent_actions(&self) -> Vec<Value> {
        if let Some(a) = self.lock().actions.clone() {
            return a;
        }
        let list: Vec<Value> = file_json(&self.support_paths().actions)
            .and_then(|o| o.get("actions").and_then(Value::as_array).cloned())
            .map(|a| a.into_iter().filter(Value::is_object).take(2 * ACTIONS_MAX).collect())
            .unwrap_or_default();
        self.lock().actions = Some(list.clone());
        list
    }

    /// Node `recordAction(entry)`: was über den Tunnel geändert wurde (Liste für den Kunden, Meldung bei heiklen Arten).
    pub fn record_action(&self, entry: &Value) -> Value {
        let g = |k: &str| entry.get(k);
        let s = |k: &str| if truthy(g(k)) { to_js_string(g(k)) } else { String::new() };
        let mut a = Map::new();
        a.insert("ts".into(), crate::jsdate::iso(self.now()).into());
        a.insert("method".into(), js_slice_head(&s("method"), 10).into());
        a.insert("route".into(), js_slice_head(&s("route"), 160).into());
        let st = to_number(g("status"));
        a.insert("status".into(), num(if st == 0.0 || st.is_nan() { 0.0 } else { st }));
        let keys = g("keys")
            .and_then(Value::as_array)
            .map_or_else(Vec::new, |k| k.iter().take(40).map(|x| Value::String(js_slice_head(&to_js_string(Some(x)), 64))).collect());
        a.insert("keys".into(), Value::Array(keys));
        if let Some(cp) = g("changedPaths").and_then(Value::as_array).filter(|c| !c.is_empty()) {
            a.insert(
                "changedPaths".into(),
                cp.iter().take(40).map(|x| Value::String(js_slice_head(&to_js_string(Some(x)), 120))).collect(),
            );
        }
        if truthy(g("kind")) {
            a.insert("kind".into(), to_js_string(g("kind")).into());
            let label = if truthy(g("label")) { to_js_string(g("label")) } else { to_js_string(g("kind")) };
            a.insert("label".into(), js_slice_head(&label, 80).into());
        }
        let a = Value::Object(a);
        let mut all = vec![a.clone()];
        all.extend(self.recent_actions());
        let mut ns = 0;
        let mut np = 0;
        let kept: Vec<Value> = all
            .into_iter()
            .filter(|x| {
                if truthy(x.get("kind")) {
                    ns += 1;
                    ns <= ACTIONS_MAX
                } else {
                    np += 1;
                    np <= ACTIONS_MAX
                }
            })
            .collect();
        self.lock().actions = Some(kept.clone());
        let p = self.support_paths();
        if dvhub_core::disk::blocking(|| std::fs::create_dir_all(&p.sup_dir)).is_ok() {
            let _ = write_file_atomic(&p.actions, &format!("{}\n", json!({ "actions": kept })), 0o600);
        }
        if let Some(kind) = a.get("kind").and_then(Value::as_str) {
            let route = a["route"].as_str().unwrap_or("");
            let key = format!("{kind}|{route}");
            let t = self.now();
            let due = {
                let mut s = self.lock();
                let due = s.last_notified.get(&key).is_none_or(|l| t - l >= NOTIFY_GAP_MS);
                if due {
                    s.last_notified.insert(key, t);
                }
                due
            };
            if due {
                let what = match a.get("changedPaths").and_then(Value::as_array) {
                    Some(cp) if !cp.is_empty() => {
                        let head: Vec<String> = cp.iter().take(5).map(|x| to_js_string(Some(x))).collect();
                        format!(" ({}{})", head.join(", "), if cp.len() > 5 { ", …" } else { "" })
                    }
                    _ => String::new(),
                };
                let label = a["label"].as_str().unwrap_or("");
                self.notify_tunnel(
                    &format!("Fern-Support: {label} geändert"),
                    &format!("Über den Support-Tunnel geändert: {route}{what}. Alle Aktionen: Einstellungen → Freigaben → Fern-Support."),
                    "warning",
                );
            }
        }
        a
    }

    fn remove_process_state(&self) {
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(self.support_paths().process_state));
    }

    fn arm_timer(&self, ms: i64, f: impl FnOnce(Arc<Self>) + Send + 'static) {
        let Some(me) = self.arc() else { return };
        let h = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(u64::try_from(ms.max(0)).unwrap_or(0))).await;
            f(me);
        });
        if let Some(old) = self.lock().timer.replace(h) {
            old.abort();
        }
    }
    fn clear_timer(&self) {
        if let Some(t) = self.lock().timer.take() {
            t.abort();
        }
    }

    fn auto_close_due(self: &Arc<Self>, actor: Option<Value>) {
        self.lock().timer = None;
        if self.lock().child.is_none() {
            return;
        }
        if self.update_in_progress() {
            let by = actor.clone().or_else(|| self.lock().last_opened_by.clone());
            let d = self.times_obj(
                json!({ "reason": "update_in_progress", "recheckMs": AUTOCLOSE_RECHECK_MS }).as_object().cloned().unwrap_or_default(),
            );
            self.log("support_tunnel_autoclose_deferred", d, by.as_ref());
            self.arm_timer(AUTOCLOSE_RECHECK_MS, move |me| me.auto_close_due(actor));
            return;
        }
        self.teardown("auto_close", actor.as_ref());
    }

    fn teardown(&self, reason: &str, actor: Option<&Value>) {
        self.clear_timer();
        let (o, e) = self.times();
        let (proc_, by) = {
            let mut s = self.lock();
            let p = s.child.take();
            s.opened_at = None;
            s.expires_at = None;
            (p, s.last_opened_by.take())
        };
        let was_open = proc_.is_some();
        if let Some(p) = proc_ {
            (p.kill)("SIGTERM");
        }
        self.remove_process_state();
        self.stop_container_sshd();
        if was_open {
            let who = actor.cloned().or(by);
            self.log("support_tunnel_closed", json!({ "reason": reason, "openedAt": o, "expiresAt": e }), who.as_ref());
            self.notify_closed(reason);
        }
    }

    /// Node `preflight(actor)`: `Err(Antwort)` oder Relay-Angaben + Kennung.
    fn preflight(&self, actor: Option<&Value>) -> Result<(RelayCfg, SupportPaths, String), Value> {
        let rc = self.relay_config();
        let p = self.support_paths();
        let aid = read_appliance_id(&p.data_dir);
        let fail = |why: &str, detail: &str| {
            self.set_error(Some(format!("not_provisioned: {why}")));
            self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
            json!({ "ok": false, "error": "not_provisioned", "detail": detail })
        };
        let Some(aid) = aid else {
            return Err(fail("appliance-id missing", "appliance-id fehlt — Box ist nicht beim Relay registriert."));
        };
        if !p.key.exists() {
            return Err(fail("relay key missing", "Relay-Schlüssel fehlt — Box ist nicht beim Relay registriert."));
        }
        if !(rc.shell_port > 0.0 && rc.web_port > 0.0) {
            return Err(fail("relay ports unassigned", "Relay-Ports nicht zugeteilt — Support muss die Box erst freischalten."));
        }
        let http_port = to_number(self.ctx.config.effective().get("httpPort"));
        let http_port = if http_port == 0.0 || http_port.is_nan() { 80.0 } else { http_port };
        if rc.local_web_port as f64 == http_port {
            self.set_error(Some(format!("support_web_port_conflict: {}", rc.local_web_port)));
            self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
            return Err(
                json!({ "ok": false, "error": "support_web_port_conflict", "detail": format!("Support-Port {} ist zugleich der Web-Port — DVHUB_SUPPORT_WEB_PORT anders setzen.", rc.local_web_port) }),
            );
        }
        Ok((rc, p, aid))
    }

    fn announce_opened(&self, ttl: f64, requested: &Value, binary: &str, rc: &RelayCfg, aid: &str, actor: Option<&Value>) {
        let r = to_number(Some(requested));
        let req = if r.is_finite() && r > 0.0 { num(dvhub_types::js::math_round(r)) } else { Value::Null };
        self.log(
            "support_tunnel_opened",
            json!({
                "ttlMin": num(ttl), "requestedMin": req, "effectiveMin": num(ttl), "binary": binary,
                "relay": format!("{}@{}:{}", rc.user, rc.host, to_js_string(Some(&num(rc.port)))),
                "shellPort": num(rc.shell_port), "webPort": num(rc.web_port), "applianceId": aid,
            }),
            actor,
        );
        self.notify_tunnel(
            "Support-Tunnel geöffnet",
            &format!(
                "Fernzugriff für den Support ist jetzt möglich — schließt automatisch in {} min. Falls du das nicht warst: Einstellungen → Freigaben → Fern-Support → Schließen.",
                to_js_string(Some(&num(ttl)))
            ),
            "warning",
        );
    }

    /// Node `effectiveTtlMin(ttlMin, autoCloseMin)`: gewählte Dauer (5 min … 4 h), sonst der Standard.
    fn effective_ttl(ttl_min: &Value, auto_close: f64) -> f64 {
        let n = to_number(Some(ttl_min));
        if n.is_finite() && n > 0.0 { clamp_ttl_min(Some(&num(n)), None) } else { clamp_ttl_min(Some(&num(auto_close)), None) }
    }

    fn start_container_sshd(&self, p: &SupportPaths, actor: Option<&Value>) {
        if !self.sys.in_container() || !self.sys.sshd_ready() || self.lock().sshd.is_some() {
            return;
        }
        if !self.sys.bin_exists(CONTAINER_SSHD_BIN) || !p.sshd_config.exists() || !p.support_keys.exists() {
            return;
        }
        let args = vec!["-D".into(), "-e".into(), "-f".into(), p.sshd_config.display().to_string()];
        match self.sys.spawn(CONTAINER_SSHD_BIN, &args) {
            Ok(c) => {
                let id = {
                    let mut s = self.lock();
                    s.next_id += 1;
                    s.sshd = Some(ChildRef { id: s.next_id, kill: c.kill.clone() });
                    s.next_id
                };
                let me = self.arc();
                let mut ev = c.events;
                tokio::spawn(async move {
                    while let Some(e) = ev.recv().await {
                        let Some(me) = me.as_ref() else { break };
                        match e {
                            ChildEvent::Exit(..) => {
                                let mut s = me.lock();
                                if s.sshd.as_ref().is_some_and(|x| x.id == id) {
                                    s.sshd = None;
                                }
                                break;
                            }
                            ChildEvent::Error(m) => me.log("support_tunnel_error", json!({ "error": format!("sshd: {m}") }), None),
                            _ => {}
                        }
                    }
                });
            }
            Err(e) => self.log("support_tunnel_error", json!({ "error": format!("sshd start failed: {e}") }), actor),
        }
    }
    fn stop_container_sshd(&self) {
        if let Some(p) = self.lock().sshd.take() {
            (p.kill)("SIGTERM");
        }
    }

    fn open_process(self: &Arc<Self>, ttl_min: &Value, actor: Option<&Value>) -> Value {
        let _gate = self.open_gate.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pre = self.preflight(actor);
        let has_child = self.lock().child.is_some();
        let (rc, p, aid) = match pre {
            Err(e) => {
                return if has_child { json!({ "ok": true, "alreadyOpen": true, "status": self.status() }) } else { e };
            }
            Ok(x) => x,
        };
        if has_child {
            let ttl = Self::effective_ttl(ttl_min, rc.auto_close_min);
            self.clear_timer();
            let exp = self.now() + (ttl * 60_000.0) as i64;
            self.lock().expires_at = Some(exp);
            let by = self.lock().last_opened_by.clone();
            self.arm_timer((ttl * 60_000.0) as i64, move |me| me.auto_close_due(by));
            let who = actor.cloned().or_else(|| self.lock().last_opened_by.clone());
            let d = self.times_obj(json!({ "ttlMin": num(ttl) }).as_object().cloned().unwrap_or_default());
            self.log("support_tunnel_refreshed", d, who.as_ref());
            return json!({ "ok": true, "alreadyOpen": true, "refreshed": true, "status": self.status() });
        }
        let (binary, bin) = AUTOSSH_CANDIDATES
            .iter()
            .find(|c| self.sys.bin_exists(c))
            .map_or(("ssh", "ssh".to_string()), |c| ("autossh", (*c).to_string()));
        let mut o = json!({
            "host": rc.host, "port": num(rc.port), "user": rc.user, "shellPort": num(rc.shell_port), "webPort": num(rc.web_port),
            "keyPath": p.key.display().to_string(), "localShellPort": num(rc.local_shell_port), "localWebPort": rc.local_web_port,
        });
        if p.known_hosts.exists() {
            o["knownHostsPath"] = json!(p.known_hosts.display().to_string());
        }
        let args = match build_tunnel_args(&o, binary) {
            Ok(a) => a,
            Err(m) => {
                self.set_error(Some(m.clone()));
                self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
                return json!({ "ok": false, "error": "misconfigured", "detail": m });
            }
        };
        let ttl = Self::effective_ttl(ttl_min, rc.auto_close_min);
        self.start_container_sshd(&p, actor);
        let child = match self.sys.spawn(&bin, &args) {
            Ok(c) => c,
            Err(m) => {
                self.stop_container_sshd();
                self.set_error(Some(format!("spawn failed: {m}")));
                self.log("support_tunnel_error", json!({ "error": self.last_error(), "binary": bin }), actor);
                return json!({ "ok": false, "error": "spawn_failed", "detail": m });
            }
        };
        let now = self.now();
        let id = {
            let mut s = self.lock();
            s.next_id += 1;
            s.child = Some(ChildRef { id: s.next_id, kill: child.kill.clone() });
            s.opened_at = Some(now);
            s.next_id
        };
        if let Some(pid) = child.pid {
            let _ = write_file_atomic(&p.process_state, &format!("{}\n", json!({ "pid": pid })), 0o600);
        }
        self.lock().expires_at = Some(now + (ttl * 60_000.0) as i64);
        self.set_error(None);
        self.lock().last_opened_by = actor.cloned();
        self.watch_child(id, child.events);
        let by = actor.cloned();
        self.arm_timer((ttl * 60_000.0) as i64, move |me| me.auto_close_due(by));
        self.announce_opened(ttl, ttl_min, binary, &rc, &aid, actor);
        json!({ "ok": true, "status": self.status() })
    }

    fn watch_child(self: &Arc<Self>, id: u64, mut ev: tokio::sync::mpsc::UnboundedReceiver<ChildEvent>) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(e) = ev.recv().await {
                let Some(me) = me.upgrade() else { break };
                match e {
                    ChildEvent::Stderr(d) => {
                        let t = js_slice_tail(dvhub_config::js::trim(&d), 500);
                        if !t.is_empty() {
                            me.set_error(Some(t));
                        }
                    }
                    ChildEvent::Stdout(_) => {}
                    ChildEvent::Error(m) => {
                        me.set_error(Some(format!("process error: {m}")));
                        let by = me.lock().last_opened_by.clone();
                        me.log("support_tunnel_error", json!({ "error": me.last_error() }), by.as_ref());
                    }
                    ChildEvent::Exit(code, sig) => {
                        me.on_child_exit(id, code, sig);
                        break;
                    }
                }
            }
        });
    }

    /// Node `proc.on('exit')` – unerwartetes Ende (nicht über `close()`/Auto-Schließen).
    pub fn on_child_exit(&self, id: u64, code: Option<i32>, sig: Option<String>) {
        if self.lock().child.as_ref().is_none_or(|c| c.id != id) {
            return;
        }
        self.remove_process_state();
        self.clear_timer();
        let (o, e) = self.times();
        let by = {
            let mut s = self.lock();
            s.child = None;
            s.opened_at = None;
            s.expires_at = None;
            s.last_opened_by.take()
        };
        let reason = match sig {
            Some(s) => format!("signal:{s}"),
            None => format!("exit:{}", code.map_or("null".to_string(), |c| c.to_string())),
        };
        self.stop_container_sshd();
        self.log(
            "support_tunnel_closed",
            json!({ "reason": reason, "unexpected": true, "lastError": self.last_error(), "openedAt": o, "expiresAt": e }),
            by.as_ref(),
        );
    }

    fn close_process(&self, actor: Option<&Value>) -> Value {
        if self.lock().child.is_none() {
            return json!({ "ok": true, "alreadyClosed": true, "status": self.status() });
        }
        self.teardown("manual", actor);
        json!({ "ok": true, "status": self.status() })
    }

    fn write_unit_request(&self, p: &SupportPaths, rc: &RelayCfg, ttl: f64, actor: Option<&Value>) -> std::io::Result<i64> {
        let exp = self.now() + (ttl * 60_000.0) as i64;
        let by = actor.map_or(Value::Null, |a| {
            let f = |k: &str| a.get(k).filter(|v| truthy(Some(v))).cloned();
            json!({ "ip": f("ip").unwrap_or(Value::Null), "via": f("via").or_else(|| f("source")).unwrap_or(Value::Null) })
        });
        let o = json!({
            "expiresAt": exp, "ttlMin": num(ttl), "openedBy": by, "host": rc.host, "port": num(rc.port), "user": rc.user,
            "shellPort": num(rc.shell_port), "webPort": num(rc.web_port), "localShellPort": num(rc.local_shell_port), "localWebPort": rc.local_web_port,
        });
        write_file_atomic(&p.request, &format!("{o}\n"), 0o600)?;
        Ok(exp)
    }

    fn unit_auto_close(self: &Arc<Self>, actor: Option<Value>, recheck: bool) {
        self.lock().timer = None;
        if recheck && self.unit_state().is_none() {
            return;
        }
        if self.update_in_progress() {
            let d = self.times_obj(json!({ "reason": "update_in_progress" }).as_object().cloned().unwrap_or_default());
            self.log("support_tunnel_autoclose_deferred", d, actor.as_ref());
            if recheck {
                self.arm_timer(AUTOCLOSE_RECHECK_MS, move |me| me.unit_auto_close(actor, true));
            }
            return;
        }
        let d = self.times_obj(json!({ "reason": "auto_close" }).as_object().cloned().unwrap_or_default());
        self.log("support_tunnel_closed", d, actor.as_ref());
        self.notify_closed("auto_close");
        let mut s = self.lock();
        s.opened_at = None;
        s.expires_at = None;
    }

    async fn open_unit(self: &Arc<Self>, ttl_min: &Value, actor: Option<&Value>) -> Value {
        let (rc, p, aid) = match self.preflight(actor) {
            Err(e) => {
                return if self.unit_state().is_some() { json!({ "ok": true, "alreadyOpen": true, "status": self.status() }) } else { e };
            }
            Ok(x) => x,
        };
        let ttl = Self::effective_ttl(ttl_min, rc.auto_close_min);
        if self.unit_state().is_some() {
            match self.write_unit_request(&p, &rc, ttl, actor) {
                Ok(exp) => {
                    let now = self.now();
                    let mut s = self.lock();
                    s.expires_at = Some(exp);
                    s.opened_at = Some(s.opened_at.unwrap_or(now));
                }
                Err(e) => {
                    self.log("support_tunnel_error", json!({ "error": format!("refresh write failed: {e}") }), actor);
                    return json!({ "ok": true, "alreadyOpen": true, "status": self.status() });
                }
            }
            let by = actor.cloned();
            self.arm_timer((ttl * 60_000.0) as i64, move |me| me.unit_auto_close(by, false));
            let d = self.times_obj(json!({ "ttlMin": num(ttl) }).as_object().cloned().unwrap_or_default());
            self.log("support_tunnel_refreshed", d, actor);
            return json!({ "ok": true, "alreadyOpen": true, "refreshed": true, "status": self.status() });
        }
        let exp = match self.write_unit_request(&p, &rc, ttl, actor) {
            Ok(exp) => {
                use std::os::unix::fs::OpenOptionsExt;
                let line = format!("Versuch: {}\n", crate::jsdate::iso(self.now()));
                let _ = dvhub_core::disk::blocking(|| {
                    let mut o = std::fs::OpenOptions::new();
                    let f = o.write(true).create(true).truncate(true).mode(0o600).open(&p.log);
                    f.and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()))
                });
                exp
            }
            Err(e) => {
                let enospc = rustix::io::Errno::from_io_error(&e) == Some(rustix::io::Errno::NOSPC);
                let code = if p.run_dir.is_some() && enospc { "runtime_full" } else { storage_error_code(&e) };
                self.set_error(Some(format!("request write failed: {code}")));
                self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
                return json!({ "ok": false, "error": "spawn_failed", "detail": code });
            }
        };
        if let Err(m) = self.sys.systemctl("start").await {
            self.set_error(Some(format!("systemctl start failed: {m}")));
            self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
            return json!({ "ok": false, "error": "spawn_failed", "detail": m });
        }
        let mut us = None;
        for _ in 0..8 {
            self.sys.sleep(500).await;
            us = self.unit_state();
        }
        if us.is_none() {
            self.set_error(Some(self.unit_last_error().unwrap_or_else(|| "tunnel_exited".into())));
            self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
            return json!({ "ok": false, "error": "tunnel_failed", "detail": self.last_error() });
        }
        self.set_error(None);
        {
            let now = self.now();
            let mut s = self.lock();
            s.opened_at = Some(now);
            s.expires_at = Some(exp);
        }
        let by = actor.cloned();
        self.arm_timer((ttl * 60_000.0) as i64, move |me| me.unit_auto_close(by, true));
        self.announce_opened(ttl, ttl_min, "service", &rc, &aid, actor);
        json!({ "ok": true, "status": self.status() })
    }

    async fn close_unit(&self, actor: Option<&Value>) -> Value {
        let was_open = self.unit_state().is_some();
        let (o, e) = self.times();
        let r = self.sys.systemctl("stop").await;
        let p = self.support_paths();
        let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&p.request));
        if p.legacy_request != p.request {
            let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&p.legacy_request));
        }
        self.clear_timer();
        {
            let mut s = self.lock();
            s.opened_at = None;
            s.expires_at = None;
        }
        if let Err(m) = r
            && self.unit_state().is_some()
        {
            self.set_error(Some(format!("systemctl stop failed: {m}")));
            self.log("support_tunnel_error", json!({ "error": self.last_error() }), actor);
            return json!({ "ok": false, "error": "close_failed", "detail": m, "status": self.status() });
        }
        if !was_open {
            return json!({ "ok": true, "alreadyClosed": true, "status": self.status() });
        }
        self.log("support_tunnel_closed", json!({ "reason": "manual", "openedAt": o, "expiresAt": e }), actor);
        self.notify_closed("manual");
        json!({ "ok": true, "status": self.status() })
    }

    /// Node `open({ ttlMin }, actor)`; `ttl_min` `null` = ohne Angabe.
    pub async fn open(self: &Arc<Self>, ttl_min: &Value, actor: Option<&Value>) -> Value {
        if self.sys.unit_mode() { self.open_unit(ttl_min, actor).await } else { self.open_process(ttl_min, actor) }
    }

    /// Node `close(actor)` (Not-Aus: immer erlaubt).
    pub async fn close(&self, actor: Option<&Value>) -> Value {
        if self.sys.unit_mode() { self.close_unit(actor).await } else { self.close_process(actor) }
    }
}

/// `^Versuch: YYYY-MM-DDTHH:MM:SS(.mmm)?Z$` (nur der Zeitteil).
fn attempt_ts_ok(ts: &str) -> bool {
    let b = ts.as_bytes();
    let d = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let base = b.len() >= 20
        && (0..4).all(d)
        && b[4] == b'-'
        && d(5)
        && d(6)
        && b[7] == b'-'
        && d(8)
        && d(9)
        && b[10] == b'T'
        && d(11)
        && d(12)
        && b[13] == b':'
        && d(14)
        && d(15)
        && b[16] == b':'
        && d(17)
        && d(18);
    base && (ts.len() == 20 && b[19] == b'Z' || ts.len() == 24 && b[19] == b'.' && d(20) && d(21) && d(22) && b[23] == b'Z')
}

// ── Global + Dienst + Routen ────────────────────────────────────────────────────────────────────────────────────

fn slot() -> &'static RwLock<Option<Arc<SupportTunnel>>> {
    static S: OnceLock<RwLock<Option<Arc<SupportTunnel>>>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(None))
}
/// Den Tunnel für Routen und Portal-Client setzen (Node `ctx.supportTunnel`).
pub fn install_global(t: Arc<SupportTunnel>) {
    *slot().write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(t);
}
pub fn global() -> Option<Arc<SupportTunnel>> {
    slot().read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Dienst `support_tunnel`: legt den Tunnel an (Node `server.js:1968`, immer).
#[derive(Default)]
pub struct SupportTunnelDienst;

#[async_trait::async_trait]
impl dvhub_core::Service for SupportTunnelDienst {
    fn name(&self) -> &'static str {
        "support_tunnel"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        if global().is_none() {
            install_global(SupportTunnel::new(ctx, Arc::new(RealTunnelSys)));
        }
        Ok(())
    }
    async fn stop(&self) {}
}

fn unavailable() -> Response {
    json_res(503, &json!({ "ok": false, "error": "support_tunnel_unavailable" }))
}

fn ok_with(v: Value) -> Value {
    let mut m = Map::new();
    m.insert("ok".into(), Value::Bool(true));
    if let Value::Object(o) = v {
        m.extend(o);
    }
    Value::Object(m)
}

async fn status_route(_req: Request, _c: Ctx) -> Response {
    let Some(t) = global() else { return unavailable() };
    json_res(200, &ok_with(t.status()))
}

async fn open_route(req: Request, c: Ctx) -> Response {
    let Some(t) = global() else { return unavailable() };
    if crate::web::is_support_tunnel(req.extensions()) && crate::web::CONSENT_ACTIONS.contains(&"support_tunnel_open") {
        let (parts, _) = req.into_parts();
        push_log_by(&c, "support_tunnel_self_extend_denied", json!({}), &actor_context(&parts));
        return json_res(
            403,
            &json!({ "ok": false, "error": "support_tunnel_self_extend", "detail": "Über den Support-Tunnel lässt er sich nicht öffnen oder verlängern — das macht der Kunde." }),
        );
    }
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    let actor = actor_context(&parts);
    let bearer = crate::web::has_valid_bearer(&parts.headers, &c.config.effective());
    if !bearer && !t.consume_ui_token(body.get("uiToken")) {
        return json_res(
            403,
            &json!({ "ok": false, "error": "ui_token_required", "detail": "Sicherheits-Token fehlt oder abgelaufen — Status neu laden und erneut öffnen." }),
        );
    }
    // M6: Dauer unter mehreren Feldnamen (`ttlMin ?? durationMin ?? minutes ?? ttl`).
    let raw = ["ttlMin", "durationMin", "minutes", "ttl"].iter().find_map(|k| body.get(*k).filter(|v| !v.is_null()));
    let n = to_number(raw);
    let ttl = if n.is_finite() { num(n) } else { Value::Null };
    let r = t.open(&ttl, Some(&actor)).await;
    json_res(if r.get("ok") == Some(&Value::Bool(true)) { 200 } else { 409 }, &r)
}

async fn close_route(req: Request, _c: Ctx) -> Response {
    let Some(t) = global() else { return unavailable() };
    let (parts, _) = req.into_parts();
    let actor = actor_context(&parts);
    json_res(200, &t.close(Some(&actor)).await)
}

/// Routen `/api/support/tunnel/*` (Node `routes-api.js:7586–7631`).
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/support/tunnel/status", AuthClass::LanOrToken, handler(status_route)),
        // Nonce oder Bearer prüft der Rumpf selbst (wie Node); Schließen bleibt ohne Nonce (Not-Aus).
        r(Method::POST, "/api/support/tunnel/open", AuthClass::UiToken, handler(open_route)),
        r(Method::POST, "/api/support/tunnel/close", AuthClass::LanOrToken, handler(close_route)),
    ]
}
