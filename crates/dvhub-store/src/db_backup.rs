//! Datenbank-Sicherung und Wiederherstellung – Node `services/db-backup.js` @84694cce.
//!
//! pg_dump (Custom-Format) zum Herunterladen oder in eine Datei, pg_restore mit dem TimescaleDB-Ablauf
//! (pre/post_restore, ganze DB neu bei einem vollen Timescale-Dump). Nativ läuft alles als `sudo -u postgres`, im
//! Container (`DVHUB_RUNTIME=container` oder `DVHUB_PG_DIRECT=1`) direkt als DB-Admin über TCP.
//!
//! Der Download (`streamPgDump`) streamt über [`crate::dump_stream`]; hier nur die Vorprüfung [`pg_dump_command`].

use async_trait::async_trait;
use serde_json::{Value, json};
use std::path::Path;

pub const DB_BACKUP_SCOPES: &[&str] = &["full", "energy15m"];
const PG_DUMP_BIN: &str = "/usr/bin/pg_dump";
const PG_RESTORE_BIN: &str = "/usr/bin/pg_restore";
const PG_PSQL_BIN: &str = "/usr/bin/psql";
const PG_SUPERUSER: &str = "postgres";
pub const ADMIN_MISSING_HINT: &str =
    "DVHUB_DB_ADMIN_PASSWORD ist im Container nicht gesetzt (Passwort des DB-Admins, siehe docker/compose.yml).";

/// Ergebnis eines Programmaufrufs (Node `runCmd`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CmdOut {
    pub ok: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Zeilenfilter für [`Runner::run_filtered`].
pub type LineFilter = dyn for<'x> Fn(&'x str) -> bool + Sync;

/// Programme starten (Node `spawnFn`); in Tests ersetzbar.
#[async_trait]
pub trait Runner: Send + Sync {
    /// `cap`: höchstens so viele Zeichen stdout (Node 8000 bzw. 64 MiB bei `fullStdout`). stderr höchstens 8000.
    async fn run(&self, cmd: &str, args: &[String], env: &[(String, String)], cap: usize) -> CmdOut;

    /// Wie [`Self::run`], behält aber nur Ausgabezeilen, für die `keep` zutrifft (Node `dumpRoles` liest die Schemaausgabe
    /// fortlaufend). Vorgabe: erst alles lesen, dann filtern; `SysRunner` filtert beim Empfang, damit nie die ganze Ausgabe
    /// im RAM liegt (V-DB P2).
    async fn run_filtered(&self, cmd: &str, args: &[String], env: &[(String, String)], keep: &LineFilter) -> CmdOut {
        let mut o = self.run(cmd, args, env, 64 * 1024 * 1024).await;
        let mut kept: Vec<String> = Vec::new();
        for l in o.stdout.lines() {
            if keep(l) {
                kept.push(l.to_string());
            }
        }
        o.stdout = kept.join("\n");
        o
    }
}

/// Fehlertext wie Node beim Start eines Programms (`child.on('error')` → `err.message`): bei EACCES, EAGAIN, EMFILE,
/// ENFILE, ENOENT `spawn <Programm> <CODE>`, sonst `spawn <CODE>` (Node `internal/child_process.js`).
pub fn node_spawn_error(cmd: &str, e: &std::io::Error) -> String {
    let code = match e.raw_os_error() {
        Some(1) => "EPERM",
        Some(2) => "ENOENT",
        Some(7) => "E2BIG",
        Some(8) => "ENOEXEC",
        Some(11) => "EAGAIN",
        Some(12) => "ENOMEM",
        Some(13) => "EACCES",
        Some(20) => "ENOTDIR",
        Some(23) => "ENFILE",
        Some(24) => "EMFILE",
        Some(26) => "ETXTBSY",
        _ => return format!("spawn {e}"),
    };
    if matches!(code, "EACCES" | "EAGAIN" | "EMFILE" | "ENFILE" | "ENOENT") {
        format!("spawn {cmd} {code}")
    } else {
        format!("spawn {code}")
    }
}

/// Echte Programme (tokio::process).
pub struct SysRunner;

fn trim(s: &str) -> String {
    s.trim().to_string()
}

/// Liest `r` bis zum Ende, behält höchstens `cap` Bytes (der Rest wird verworfen, nicht gesammelt).
async fn drain_capped<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut keep = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if keep.len() < cap {
                    let take = n.min(cap - keep.len());
                    keep.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    keep
}

/// Liest `r` zeilenweise und behält nur Zeilen, für die `keep` zutrifft (höchstens `cap` Bytes). Zeilen über 64 KiB
/// werden verworfen.
async fn drain_lines<R: tokio::io::AsyncRead + Unpin>(mut r: R, cap: usize, keep: &LineFilter) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    const MAX_LINE: usize = 64 * 1024;
    let mut out: Vec<u8> = Vec::new();
    let mut rest: Vec<u8> = Vec::new();
    let mut overlong = false;
    let mut buf = [0u8; 8192];
    let take_line = |line: &[u8], out: &mut Vec<u8>| {
        if let Ok(t) = std::str::from_utf8(line)
            && keep(t)
            && out.len() < cap
        {
            out.extend_from_slice(t.as_bytes());
            out.push(b'\n');
        }
    };
    loop {
        let n = match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &buf[..n] {
            if b == b'\n' {
                if !overlong {
                    take_line(&rest, &mut out);
                }
                rest.clear();
                overlong = false;
            } else if !overlong {
                if rest.len() >= MAX_LINE {
                    overlong = true;
                    rest.clear();
                } else {
                    rest.push(b);
                }
            }
        }
    }
    if !overlong && !rest.is_empty() {
        take_line(&rest, &mut out);
    }
    out
}

impl SysRunner {
    async fn spawn_read(cmd: &str, args: &[String], env: &[(String, String)], cap: usize, keep: Option<&LineFilter>) -> CmdOut {
        let mut c = tokio::process::Command::new(cmd);
        c.args(args)
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(e) => return CmdOut { ok: false, code: None, stdout: String::new(), stderr: node_spawn_error(cmd, &e) },
        };
        let (Some(so), Some(se)) = (child.stdout.take(), child.stderr.take()) else {
            return CmdOut { ok: false, code: None, stdout: String::new(), stderr: "no pipes".into() };
        };
        let read_out = async {
            match keep {
                Some(k) => drain_lines(so, cap, k).await,
                None => drain_capped(so, cap).await,
            }
        };
        let (out, err, status) = tokio::join!(read_out, drain_capped(se, 8000), child.wait());
        let status = status.ok();
        CmdOut {
            ok: status.is_some_and(|s| s.success()),
            code: status.and_then(|s| s.code()),
            stdout: trim(&String::from_utf8_lossy(&out)),
            stderr: trim(&String::from_utf8_lossy(&err)),
        }
    }
}

#[async_trait]
impl Runner for SysRunner {
    /// Ausgabe wird beim Empfang begrenzt (Node `runCmd`): nie mehr als `cap`/8000 Bytes im RAM, der Rest wird gelesen
    /// und verworfen (V-DB P2; vorher sammelte `Command::output()` alles).
    async fn run(&self, cmd: &str, args: &[String], env: &[(String, String)], cap: usize) -> CmdOut {
        Self::spawn_read(cmd, args, env, cap, None).await
    }

    async fn run_filtered(&self, cmd: &str, args: &[String], env: &[(String, String)], keep: &LineFilter) -> CmdOut {
        Self::spawn_read(cmd, args, env, 64 * 1024 * 1024, Some(keep)).await
    }
}

/// Node `pgRuntime(env)`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgRuntime {
    pub direct: bool,
    pub bin_dir: String,
    pub admin_user: String,
    pub admin_password: String,
    /// Ordner des Datenbank-Sockets; leer = [`PG_SOCKET_DIR`].
    pub socket_dir: String,
}

impl PgRuntime {
    pub fn from_env(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let direct = get("DVHUB_RUNTIME").as_deref() == Some("container") || get("DVHUB_PG_DIRECT").as_deref() == Some("1");
        if !direct {
            return Self::default();
        }
        let nz = |k: &str, d: &str| get(k).filter(|v| !v.is_empty()).unwrap_or_else(|| d.to_string());
        Self {
            direct: true,
            bin_dir: nz("DVHUB_PG_BIN_DIR", "/usr/bin"),
            admin_user: nz("DVHUB_DB_ADMIN_USER", PG_SUPERUSER),
            admin_password: get("DVHUB_DB_ADMIN_PASSWORD").unwrap_or_default(),
            socket_dir: String::new(),
        }
    }
    pub fn from_process() -> Self {
        Self::from_env(&|k| std::env::var(k).ok())
    }
    fn admin_user(&self) -> &str {
        if self.direct { &self.admin_user } else { PG_SUPERUSER }
    }
    pub fn admin_missing(&self) -> bool {
        self.direct && self.admin_password.is_empty()
    }
    /// Node `pgWrap`.
    pub fn wrap(&self, bin: &str, args: Vec<String>) -> (String, Vec<String>) {
        if self.direct {
            let base = Path::new(bin).file_name().and_then(|s| s.to_str()).unwrap_or(bin);
            return (format!("{}/{}", self.bin_dir.trim_end_matches('/'), base), args);
        }
        let mut a = vec!["-u".to_string(), PG_SUPERUSER.into(), bin.into()];
        a.extend(args);
        ("sudo".into(), a)
    }
    /// Node `adminEnv` (nur die Ergänzung; der Prozess erbt die übrige Umgebung).
    pub fn admin_env(&self) -> Vec<(String, String)> {
        if self.direct && !self.admin_password.is_empty() { vec![("PGPASSWORD".into(), self.admin_password.clone())] } else { Vec::new() }
    }
}

fn s(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(x) if !x.is_empty() => Some(x.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn conn_parts(database: &Value) -> (String, String, String) {
    let host = s(database.get("host")).unwrap_or_else(|| "/var/run/postgresql".into());
    let port = s(database.get("port")).unwrap_or_else(|| "5432".into());
    let db = s(database.get("name")).or_else(|| s(database.get("database"))).unwrap_or_else(|| "dvhub".into());
    (host, port, db)
}

/// Hier legen Debian, Ubuntu und Raspberry Pi OS den Socket von PostgreSQL ab.
const PG_SOCKET_DIR: &str = "/var/run/postgresql";

/// Zugang des DB-Admins für einen Vorgang: `database`, nativ mit dem Socket als Host, wenn er zum eingetragenen Server gehört.
///
/// Nativ laufen die Programme per sudo als `postgres`. Ab Werk lässt PostgreSQL ihn nur über den Socket ohne Passwort herein, nicht über
/// 127.0.0.1 (so trägt es `packaging/install.sh` ein). Am selben Port können zwei Server laufen, einer nur über den Socket, einer nur über
/// 127.0.0.1. Deshalb zählt der Socket nur, wenn beide Wege dieselbe Startzeit melden; sonst bleibt es beim eingetragenen Host wie bis
/// 1.1.0. Einmal je Vorgang aufrufen und das Ergebnis für alle Befehle nehmen.
pub async fn admin_database(database: &Value, rt: &PgRuntime, run: &dyn Runner) -> Value {
    let (host, port, db) = conn_parts(database);
    let dir = if rt.socket_dir.is_empty() { PG_SOCKET_DIR } else { &rt.socket_dir };
    let here = matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1");
    if rt.direct || !here || !Path::new(dir).join(format!(".s.PGSQL.{port}")).exists() {
        return database.clone();
    }
    let sql = "SELECT extract(epoch FROM pg_postmaster_start_time())";
    let mut socket = database.clone();
    socket["host"] = json!(dir);
    // Höchstens 10 s je Frage: Antwortet am Socket ein fremder Server nicht, darf das den Start nicht aufhalten.
    let ask = |cmd: String, args: Vec<String>, env: Vec<(String, String)>| async move {
        tokio::time::timeout(std::time::Duration::from_secs(10), run.run(&cmd, &args, &env, 8000)).await.unwrap_or_default()
    };
    let mut args = build_psql_args(&socket, sql, rt, Some("postgres"));
    args.insert(0, "-X".into());
    let (c, a) = rt.wrap(PG_PSQL_BIN, args);
    let admin = ask(c, a, rt.admin_env()).await;
    if !admin.ok {
        return database.clone();
    }
    let user = s(database.get("user")).unwrap_or_else(|| "dvhub".into());
    let env: Vec<(String, String)> = s(database.get("password")).map(|pw| ("PGPASSWORD".into(), pw)).into_iter().collect();
    // Die eigene Datenbank kann nach einem Stromausfall fehlen oder gesperrt sein, dann über die Wartungsdatenbank.
    for name in [db.as_str(), "postgres"] {
        let args = ["-X", "-h", &host, "-p", &port, "-U", &user, "-d", name, "-w", "-Atqc", sql].map(str::to_string);
        let own = ask("psql".into(), args.to_vec(), env.clone()).await;
        if own.ok {
            let same = !own.stdout.trim().is_empty() && own.stdout.trim() == admin.stdout.trim();
            return if same { socket } else { database.clone() };
        }
    }
    database.clone()
}

/// Node `buildPgDumpArgs` → `(args, dbName)`.
pub fn build_pg_dump_args(scope: &str, database: &Value, superuser: bool, rt: &PgRuntime) -> Result<(Vec<String>, String), String> {
    if !DB_BACKUP_SCOPES.contains(&scope) {
        return Err("invalid scope".into());
    }
    let (host, port, db) = conn_parts(database);
    let user = if superuser { rt.admin_user().to_string() } else { s(database.get("user")).unwrap_or_else(|| "dvhub".into()) };
    let mut a: Vec<String> = ["-h", &host, "-p", &port, "-U", &user, "-d", &db, "-Fc"].iter().map(|x| x.to_string()).collect();
    if !superuser {
        a.extend(["--no-owner".into(), "--no-privileges".into()]);
    }
    if scope == "energy15m" {
        a.extend(["-t".into(), "energy_slots_15m".into()]);
    }
    Ok((a, db))
}

/// Node `backupFilename`.
pub fn backup_filename(scope: &str, stamp: &str) -> String {
    format!("dvhub-{}-{stamp}.dump", if scope == "energy15m" { "energy15m" } else { "full" })
}

/// Node `buildPgRestoreArgs`.
pub fn build_pg_restore_args(database: &Value, file: &str, rt: &PgRuntime, clean: bool) -> Result<(Vec<String>, String), String> {
    if file.is_empty() {
        return Err("missing_file".into());
    }
    let (host, port, db) = conn_parts(database);
    let mut a: Vec<String> = ["-h", &host, "-p", &port, "-U", rt.admin_user(), "-d", &db].iter().map(|x| x.to_string()).collect();
    if clean {
        a.extend(["--clean".into(), "--if-exists".into()]);
    }
    a.push(file.into());
    Ok((a, db))
}

/// Node `buildPsqlArgs`.
pub fn build_psql_args(database: &Value, sql: &str, rt: &PgRuntime, db_override: Option<&str>) -> Vec<String> {
    let (host, port, db) = conn_parts(database);
    let db = db_override.map(str::to_string).unwrap_or(db);
    ["-h", &host, "-p", &port, "-U", rt.admin_user(), "-d", &db, "-v", "ON_ERROR_STOP=1", "-Atqc", sql]
        .iter()
        .map(|x| x.to_string())
        .collect()
}

fn role_name_ok(n: &str) -> bool {
    let b = n.as_bytes();
    !b.is_empty()
        && b.len() <= 63
        && (b[0].is_ascii_alphabetic() || b[0] == b'_')
        && b[1..].iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'-'))
}

/// Node `rolesFromSchemaSql`.
pub fn roles_from_schema_sql(sql: &str) -> Vec<String> {
    let mut roles = std::collections::BTreeSet::new();
    let mut take = |list: &str| {
        for raw in list.split(',') {
            let mut name = raw.trim().trim_end_matches(';').to_string();
            if name.len() >= 2 && name.starts_with('"') && name.ends_with('"') {
                name = name[1..name.len() - 1].to_string();
            }
            let low = name.to_lowercase();
            if !role_name_ok(&name)
                || ["public", "postgres", "current_user", "session_user", "current_role"].contains(&low.as_str())
                || name.starts_with("pg_")
            {
                continue;
            }
            roles.insert(name);
        }
    };
    for line in sql.split('\n') {
        if line.starts_with("ALTER ")
            && line.ends_with(';')
            && let Some(i) = line.rfind(" OWNER TO ")
        {
            take(&line[i + 10..line.len() - 1]);
            continue;
        }
        if line.starts_with("GRANT ")
            && line.ends_with(';')
            && let Some(i) = line.find(" TO ")
        {
            let rest = &line[i + 4..line.len() - 1];
            take(rest.strip_suffix(" WITH GRANT OPTION").unwrap_or(rest));
            continue;
        }
        if line.starts_with("REVOKE ")
            && line.ends_with(';')
            && let Some(i) = line.rfind(" FROM ")
        {
            take(&line[i + 6..line.len() - 1]);
        }
    }
    roles.into_iter().collect()
}

/// Node `isFullTimescaleToc`: `^\s*\d+;\s*\d+\s+\d+\s+EXTENSION\s+-\s+timescaledb\b` (mehrzeilig).
pub fn is_full_timescale_toc(toc: &str) -> bool {
    toc.lines().any(|l| {
        let l = l.trim_start();
        let Some((a, rest)) = l.split_once(';') else { return false };
        if a.is_empty() || !a.bytes().all(|c| c.is_ascii_digit()) {
            return false;
        }
        let t: Vec<&str> = rest.split_whitespace().collect();
        t.len() >= 5
            && t[0].bytes().all(|c| c.is_ascii_digit())
            && t[1].bytes().all(|c| c.is_ascii_digit())
            && t[2] == "EXTENSION"
            && t[3] == "-"
            && t[4].strip_prefix("timescaledb").is_some_and(|r| r.is_empty() || !r.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

/// Node `selectBackupsToDelete`.
pub fn select_backups_to_delete(files: &[String], scope: &str, keep: f64) -> Vec<String> {
    let prefix = format!("dvhub-{}-", if scope == "energy15m" { "energy15m" } else { "full" });
    let mut m: Vec<String> = files.iter().filter(|f| f.starts_with(&prefix) && f.ends_with(".dump")).cloned().collect();
    m.sort();
    if !keep.is_finite() || keep <= 0.0 {
        return Vec::new();
    }
    let keep = keep as usize;
    if m.len() > keep { m[..m.len() - keep].to_vec() } else { Vec::new() }
}

/// Node `streamPgDump`, Teil vor dem Start: Argumente prüfen (400), DB-Admin da (503), dann `(Programm, Argumente,
/// Umgebung)` für [`crate::dump_stream::start_dump`].
#[allow(clippy::type_complexity)]
pub fn pg_dump_command(
    scope: &str,
    database: &Value,
    rt: &PgRuntime,
) -> Result<(String, Vec<String>, Vec<(String, String)>), (u16, Value)> {
    let (args, _) = build_pg_dump_args(scope, database, true, rt).map_err(|e| (400, json!({"ok": false, "error": e})))?;
    if rt.admin_missing() {
        return Err((503, json!({"ok": false, "error": "db_admin_missing", "hint": ADMIN_MISSING_HINT})));
    }
    let (cmd, a) = rt.wrap(PG_DUMP_BIN, args);
    Ok((cmd, a, rt.admin_env()))
}

/// Node `dumpToFile` → `{ok, code, stderr, file}`.
pub async fn dump_to_file(scope: &str, database: &Value, out_file: &str, rt: &PgRuntime, run: &dyn Runner) -> Value {
    let as_admin = rt.direct && !rt.admin_missing();
    let (mut args, _) = match build_pg_dump_args(scope, database, as_admin, rt) {
        Ok(x) => x,
        Err(e) => return json!({"ok": false, "code": null, "stderr": e, "file": out_file}),
    };
    args.extend(["-f".into(), out_file.into()]);
    let mut env = if as_admin { rt.admin_env() } else { Vec::new() };
    if !as_admin && let Some(pw) = s(database.get("password")) {
        env.push(("PGPASSWORD".into(), pw));
    }
    let cmd = if rt.direct { format!("{}/pg_dump", rt.bin_dir.trim_end_matches('/')) } else { "pg_dump".into() };
    let o = run.run(&cmd, &args, &env, 8000).await;
    json!({"ok": o.ok, "code": o.code, "stderr": o.stderr, "file": out_file})
}

/// Node `runDbRestore` → `{ok, code, stderr, hadTimescale, ignoredErrors}`.
pub async fn run_db_restore(database: &Value, in_file: &str, rt: &PgRuntime, run: &dyn Runner) -> Value {
    let fail =
        |code: Option<i32>, e: String, had: bool| json!({"ok": false, "code": code, "stderr": e, "hadTimescale": had, "ignoredErrors": 0});
    if let Err(e) = build_pg_restore_args(database, in_file, rt, true) {
        return fail(None, e, false);
    }
    if rt.admin_missing() {
        return fail(None, ADMIN_MISSING_HINT.into(), false);
    }
    let database = &admin_database(database, rt, run).await;
    let env = rt.admin_env();
    let psql = |sql: String, over: Option<&'static str>| {
        let (c, a) = rt.wrap(PG_PSQL_BIN, build_psql_args(database, &sql, rt, over));
        let env = env.clone();
        async move { run.run(&c, &a, &env, 8000).await }
    };
    let (tc, ta) = rt.wrap(PG_RESTORE_BIN, vec!["-l".into(), in_file.into()]);
    let toc = run.run(&tc, &ta, &env, 64 * 1024 * 1024).await;
    if !toc.ok {
        return fail(toc.code, format!("Dump unlesbar: {}", toc.stderr).chars().take(2000).collect(), false);
    }
    let recreate = is_full_timescale_toc(&toc.stdout);
    if !recreate {
        // Das Inhaltsverzeichnis steht am Anfang und ist auch bei einer abgeschnittenen Datei lesbar. Deshalb einmal ganz
        // lesen, bevor die Datenbank angefasst wird (QUER-11). Der volle Timescale-Dump geht in eine neue Datenbank.
        let (c, a) = rt.wrap(PG_RESTORE_BIN, vec!["-f".into(), "/dev/null".into(), in_file.into()]);
        let whole = run.run(&c, &a, &env, 8000).await;
        if !whole.ok {
            let e = format!(
                "Die Sicherungsdatei ist unvollständig oder beschädigt, es wurde nichts geändert (die bisherigen Daten sind unverändert): {}",
                whole.stderr
            );
            return fail(whole.code, e.chars().take(2000).collect(), false);
        }
    }
    let Ok((mut args, db_name)) = build_pg_restore_args(database, in_file, rt, !recreate) else {
        return fail(None, "missing_file".into(), false);
    };
    if !recreate {
        // Ganz oder gar nicht (T8-1): bricht es ab, bleiben Tabelle, Daten und Schlüssel, wie sie waren. Schließt
        // `--exit-on-error` ein; vorher geduldete Einzelfehler (`ignoredErrors`) gibt es auf diesem Weg nicht mehr.
        args.insert(0, "--single-transaction".into());
    }
    let owner = s(database.get("user")).unwrap_or_else(|| "dvhub".into());
    if recreate && !role_name_ok(&owner) {
        return fail(None, "ungültiger DB-Benutzer".into(), false);
    }
    let ext = psql("SELECT 1 FROM pg_extension WHERE extname='timescaledb'".into(), None).await;
    let had = recreate || (ext.ok && ext.stdout.contains('1'));
    if had && !recreate {
        psql("SELECT timescaledb_pre_restore()".into(), None).await;
        psql(format!("ALTER DATABASE \"{db_name}\" SET timescaledb.restoring = 'on'"), None).await;
    }
    // Fehlende Rollen anlegen. Auf dem direkten Weg auch nativ: dort bräche eine fehlende Rolle sonst alles ab.
    if rt.direct || !recreate {
        let (c, a) = rt.wrap(PG_RESTORE_BIN, vec!["-s".into(), "-f".into(), "-".into(), in_file.into()]);
        let schema =
            run.run_filtered(&c, &a, &[], &|l: &str| l.starts_with("ALTER ") || l.starts_with("GRANT ") || l.starts_with("REVOKE ")).await;
        for role in roles_from_schema_sql(&schema.stdout) {
            // Rollen gelten für den ganzen Cluster: über die Wartungsdatenbank, die Hauptdatenbank muss nicht da sein.
            psql(format!("DO $$BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{role}') THEN CREATE ROLE \"{role}\" NOLOGIN; END IF; END$$"), Some("postgres"))
                .await;
        }
    }
    if recreate {
        return restore_full(database, in_file, rt, run, &env, &owner, &db_name).await;
    }
    psql(format!("ALTER DATABASE \"{db_name}\" CONNECTION LIMIT 0"), None).await;
    psql(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'".into(),
        None,
    )
    .await;
    let (rc, ra) = rt.wrap(PG_RESTORE_BIN, args);
    let restore = run.run(&rc, &ra, &env, 8000).await;
    psql(format!("ALTER DATABASE \"{db_name}\" CONNECTION LIMIT -1"), None).await;
    if had {
        psql("ALTER EXTENSION timescaledb UPDATE".into(), None).await;
        psql(
            "UPDATE _timescaledb_catalog.metadata m SET value = e.extversion FROM pg_extension e WHERE e.extname = 'timescaledb' AND m.key = 'timescaledb_version' AND m.value <> e.extversion".into(),
            None,
        )
        .await;
        psql(format!("ALTER DATABASE \"{db_name}\" RESET timescaledb.restoring"), None).await;
        psql("SELECT timescaledb_post_restore()".into(), None).await;
    }
    let stderr = if restore.ok {
        restore.stderr.clone()
    } else {
        format!("{}{} (die bisherigen Daten sind unverändert)", restore_hint(&restore.stderr), restore.stderr.trim_end())
    };
    json!({"ok": restore.ok, "code": restore.code, "stderr": stderr.chars().take(2000).collect::<String>(), "hadTimescale": had, "ignoredErrors": ignored_errors(&restore.stderr)})
}

/// Häufige Gründe in Klartext, vor der Originalmeldung; leer = unbekannt.
fn restore_hint(stderr: &str) -> String {
    if let Some(name) = missing_extension(stderr) {
        let name = if name == "timescaledb" { "TimescaleDB" } else { name };
        format!(
            "Auf dem Datenbank-Server fehlt die Erweiterung {name}, mit der die Sicherung erstellt wurde. Bitte dort installieren und erneut wiederherstellen. Meldung: "
        )
    } else if stderr.contains("unrecognized configuration parameter \"transaction_timeout\"") {
        "Die Programme zum Wiederherstellen sind neuer als die Datenbank (PostgreSQL 17 gegen 16 oder älter). Bitte die Datenbank auf PostgreSQL 17 bringen und erneut wiederherstellen. Meldung: ".into()
    } else {
        String::new()
    }
}

/// Name der Erweiterung, die der Datenbank-Server nicht kennt: `extension "x" is not available`, bei älteren Servern nur
/// `could not open extension control file "…/x.control"`.
fn missing_extension(stderr: &str) -> Option<&str> {
    let quoted =
        stderr.split("extension \"").skip(1).find_map(|r| r.split_once('"').filter(|(_, rest)| rest.starts_with(" is not available")));
    let file = || stderr.split_once("could not open extension control file \"")?.1.split_once(".control\"")?.0.rsplit('/').next();
    quoted.map(|(name, _)| name).or_else(file).filter(|n| !n.is_empty())
}

/// Systemhinweis zu Datenbanken mit Restore-Namen ohne DVhub-Kennzeichen (`kept`); `None` = keine.
pub fn leftover_warning(kept: &Value) -> Option<String> {
    let names: Vec<&str> = kept.as_array()?.iter().filter_map(Value::as_str).collect();
    (!names.is_empty()).then(|| {
        format!(
            "Auf dem Datenbank-Server liegen Reste früherer Wiederherstellungen oder eigene Kopien: {}. DVhub löscht sie nicht, weil sie Daten enthalten können. Werden sie nicht mehr gebraucht, bitte von Hand löschen; sie belegen Speicherplatz.",
            names.join(", ")
        )
    })
}

fn ignored_errors(stderr: &str) -> u64 {
    stderr
        .to_lowercase()
        .find("errors ignored on restore:")
        .and_then(|i| stderr[i + 26..].trim_start().split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse::<u64>().ok()))
        .unwrap_or(0)
}

/// Vollständiger Timescale-Dump: in eine NEUE Datenbank `<name>_restore_<sek>` einspielen (samt `timescaledb_post_restore`
/// und Prüfung), erst danach die alte beiseite legen, die neue auf den richtigen Namen umbenennen und die alte löschen.
/// Die alte Datenbank bleibt bis zum letzten Schritt unter ihrem Namen und in Betrieb; fällt der Strom aus, räumt
/// [`cleanup_restore_leftovers`] beim nächsten Start auf (V-DB P1).
async fn restore_full(
    database: &Value,
    in_file: &str,
    rt: &PgRuntime,
    run: &dyn Runner,
    env: &[(String, String)],
    owner: &str,
    db_name: &str,
) -> Value {
    let fail = |code: Option<i32>, e: String| json!({"ok": false, "code": code, "stderr": e.chars().take(2000).collect::<String>(), "hadTimescale": true, "ignoredErrors": 0});
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let stem = leftover_stem(db_name);
    let (new_name, bak) = (format!("{stem}_restore_{secs}"), format!("{stem}_vor_restore_{secs}"));
    let mut new_db = database.clone();
    new_db["name"] = json!(new_name);
    new_db.as_object_mut().map(|o| o.remove("database"));
    let psql = |dbj: &Value, sql: String, over: Option<&'static str>| {
        let (c, a) = rt.wrap(PG_PSQL_BIN, build_psql_args(dbj, &sql, rt, over));
        let env = env.to_vec();
        async move { run.run(&c, &a, &env, 8000).await }
    };
    let drop_new = || psql(database, format!("DROP DATABASE IF EXISTS \"{new_name}\" WITH (FORCE)"), Some("postgres"));
    let exists = psql(
        database,
        format!("SELECT pg_encoding_to_char(encoding), datcollate, datctype FROM pg_database WHERE datname = '{db_name}'"),
        Some("postgres"),
    )
    .await;
    if !exists.ok {
        return fail(exists.code, format!("DB konnte nicht geprüft werden: {}", exists.stderr));
    }
    let had_old = !exists.stdout.trim().is_empty();
    // Aus `template0`: in `template1` legt das offizielle Abbild TimescaleDB an, DVhub hebt aber nur die eigene Datenbank an. Eine
    // neue Datenbank aus `template1` hätte dann die alte Version, `pg_restore` scheitert. Zeichensatz und Sortierung wie bisher.
    let quoted = |v: &str| v.replace('\'', "''");
    let locale = match exists.stdout.trim().lines().next().unwrap_or_default().split('|').collect::<Vec<_>>()[..] {
        [enc, collate, ctype] => {
            format!(" ENCODING '{}' LC_COLLATE '{}' LC_CTYPE '{}'", quoted(enc), quoted(collate), quoted(ctype))
        }
        _ => String::new(),
    };
    let create =
        psql(database, format!("CREATE DATABASE \"{new_name}\" OWNER \"{owner}\" TEMPLATE template0{locale}"), Some("postgres")).await;
    if !create.ok {
        return fail(create.code, format!("DB konnte nicht neu angelegt werden: {}", create.stderr));
    }
    // Kennzeichen am Datenbank-Objekt (überlebt das Umbenennen): nur so gekennzeichnete Reste räumt der Start auf.
    psql(database, format!("COMMENT ON DATABASE \"{new_name}\" IS '{}'", restore_mark(db_name)), Some("postgres")).await;
    let ext = psql(&new_db, "CREATE EXTENSION IF NOT EXISTS timescaledb".into(), None).await;
    if !ext.ok {
        drop_new().await;
        return fail(ext.code, format!("{}{} (die bisherige Datenbank ist unverändert)", restore_hint(&ext.stderr), ext.stderr.trim_end()));
    }
    psql(&new_db, "SELECT timescaledb_pre_restore()".into(), None).await;
    psql(&new_db, format!("ALTER DATABASE \"{new_name}\" SET timescaledb.restoring = 'on'"), None).await;
    let Ok((args, _)) = build_pg_restore_args(&new_db, in_file, rt, false) else {
        drop_new().await;
        return fail(None, "missing_file".into());
    };
    let (rc, ra) = rt.wrap(PG_RESTORE_BIN, args);
    let restore = run.run(&rc, &ra, env, 8000).await;
    if !restore.ok {
        drop_new().await;
        return fail(
            restore.code,
            format!("{}{} (die bisherige Datenbank ist unverändert)", restore_hint(&restore.stderr), restore.stderr),
        );
    }
    psql(&new_db, "ALTER EXTENSION timescaledb UPDATE".into(), None).await;
    psql(
        &new_db,
        "UPDATE _timescaledb_catalog.metadata m SET value = e.extversion FROM pg_extension e WHERE e.extname = 'timescaledb' AND m.key = 'timescaledb_version' AND m.value <> e.extversion".into(),
        None,
    )
    .await;
    psql(&new_db, format!("ALTER DATABASE \"{new_name}\" RESET timescaledb.restoring"), None).await;
    let post = psql(&new_db, "SELECT timescaledb_post_restore()".into(), None).await;
    // Prüfung: die neue Datenbank antwortet, hat die Erweiterung und ist nicht mehr im Wiederherstellungsmodus.
    let check = psql(&new_db, "SELECT count(*) FROM pg_extension WHERE extname = 'timescaledb'".into(), None).await;
    if !post.ok || !check.ok || !check.stdout.trim().starts_with('1') {
        drop_new().await;
        return fail(
            post.code,
            format!(
                "Prüfung der neuen Datenbank fehlgeschlagen: {} {} (die bisherige Datenbank ist unverändert)",
                post.stderr, check.stderr
            ),
        );
    }
    // Umschalten: Anwendung aussperren, dann alte beiseite und neue auf den richtigen Namen in EINEM Befehl. PostgreSQL führt ihn als
    // eine Transaktion aus: Fällt der Strom aus, gilt danach die alte oder die neue, nie keine von beiden.
    let mut switch = Vec::new();
    if had_old {
        psql(database, format!("ALTER DATABASE \"{db_name}\" CONNECTION LIMIT 0"), Some("postgres")).await;
        psql(
            database,
            format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{db_name}' AND pid <> pg_backend_pid()"),
            Some("postgres"),
        )
        .await;
        switch.push(format!("COMMENT ON DATABASE \"{db_name}\" IS '{}'", restore_mark(db_name)));
        switch.push(format!("ALTER DATABASE \"{db_name}\" RENAME TO \"{bak}\""));
    }
    switch.push(format!("ALTER DATABASE \"{new_name}\" RENAME TO \"{db_name}\""));
    switch.push(format!("COMMENT ON DATABASE \"{db_name}\" IS NULL"));
    let take = psql(database, switch.join("; "), Some("postgres")).await;
    if had_old || take.ok {
        psql(database, format!("ALTER DATABASE \"{db_name}\" CONNECTION LIMIT -1"), Some("postgres")).await;
    }
    if !take.ok {
        drop_new().await;
        return fail(
            take.code,
            format!("Umschalten auf die neue DB fehlgeschlagen: {} (die bisherige Datenbank ist unverändert)", take.stderr),
        );
    }
    if had_old {
        psql(database, format!("DROP DATABASE IF EXISTS \"{bak}\" WITH (FORCE)"), Some("postgres")).await;
    }
    json!({"ok": true, "code": restore.code, "stderr": restore.stderr.chars().take(2000).collect::<String>(), "hadTimescale": true, "ignoredErrors": ignored_errors(&restore.stderr)})
}

/// Namensanfang der Hilfsdatenbanken (PostgreSQL erlaubt 63 Zeichen). Lange Namen bekommen eine Prüfsumme: zwei Anlagen mit
/// gleichem Anfang auf einem Server dürfen einander nicht aufräumen.
fn leftover_stem(name: &str) -> String {
    use sha2::Digest;
    if name.len() <= 30 {
        return name.to_string();
    }
    let short: String = name.chars().take(21).collect();
    format!("{short}_{}", &hex::encode(sha2::Sha256::digest(name.as_bytes()))[..16])
}

/// Kommentar an den Hilfsdatenbanken einer Wiederherstellung von `db_name`: Eigentumsnachweis für das Aufräumen.
fn restore_mark(db_name: &str) -> String {
    format!("dvhub-restore:{}", db_name.replace('\'', "''"))
}

/// Beim Start nach einer unterbrochenen Wiederherstellung aufräumen (V-DB P1; nur mit Admin-Zugang, sonst nichts):
/// - Hauptdatenbank da: Reste `<name>_restore_<sek>` und `<name>_vor_restore_<sek>` löschen, ein übrig gebliebenes
///   `CONNECTION LIMIT 0` aufheben.
/// - Hauptdatenbank fehlt oder ist leer (vom Startskript neu angelegt), aber `<name>_vor_restore_<sek>` da: die jüngste
///   zurückbenennen.
///
/// Gelöscht und ersetzt wird nur, was das Kennzeichen [`restore_mark`] trägt (QUER-12): eine von Hand angelegte Kopie mit
/// passendem Namen bleibt stehen und steht in `kept`. Fehlt die Hauptdatenbank ganz, kommt auch eine nicht gekennzeichnete
/// beiseite gelegte zurück (Rest einer Version vor 1.1.1; dabei geht nichts verloren).
///
/// Muss laufen, bevor DVhub sein Schema anlegt; danach wäre eine leere Hauptdatenbank nicht mehr zu erkennen.
pub async fn cleanup_restore_leftovers(database: &Value, rt: &PgRuntime, run: &dyn Runner) -> Value {
    if rt.admin_missing() {
        return json!({"skipped": "no_admin"});
    }
    let (_, _, name) = conn_parts(database);
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return json!({"skipped": "name"});
    }
    let database = &admin_database(database, rt, run).await;
    let env = rt.admin_env();
    let psql = |sql: String| {
        let (c, a) = rt.wrap(PG_PSQL_BIN, build_psql_args(database, &sql, rt, Some("postgres")));
        let env = env.clone();
        async move { run.run(&c, &a, &env, 64 * 1024).await }
    };
    let list = psql("SELECT datname, shobj_description(oid, 'pg_database') FROM pg_database".into()).await;
    if !list.ok {
        return json!({"skipped": "unreachable"});
    }
    let rows: Vec<(&str, &str)> = list.stdout.lines().map(|l| l.trim().split_once('|').unwrap_or((l.trim(), ""))).collect();
    let names: Vec<&str> = rows.iter().map(|(n, _)| *n).collect();
    let mark = restore_mark(&name);
    let own = |n: &str| rows.iter().any(|(x, m)| *x == n && *m == mark);
    let numbered = |prefix: String| -> Vec<(u64, String)> {
        let mut v: Vec<(u64, String)> = names
            .iter()
            .filter_map(|n| {
                n.strip_prefix(prefix.as_str())
                    .and_then(|r| (!r.is_empty() && r.chars().all(|c| c.is_ascii_digit())).then(|| r.parse::<u64>().ok())?)
                    .map(|k| (k, (*n).to_string()))
            })
            .collect();
        v.sort();
        v
    };
    let stem = leftover_stem(&name);
    let (mut new_dbs, mut bak_dbs) = (numbered(format!("{stem}_restore_")), numbered(format!("{stem}_vor_restore_")));
    let mut have_main = names.contains(&name.as_str());
    let kept: Vec<String> =
        new_dbs.iter().chain(bak_dbs.iter().filter(|_| have_main)).filter(|(_, n)| !own(n)).map(|(_, n)| n.clone()).collect();
    let mut out = json!({"dropped": [], "restored": null, "kept": kept});
    new_dbs.retain(|(_, n)| own(n));
    if have_main {
        bak_dbs.retain(|(_, n)| own(n));
        psql(format!("ALTER DATABASE \"{name}\" CONNECTION LIMIT -1")).await;
        // Strom weg während eines Restores in die laufende Datenbank: sonst bliebe TimescaleDB im Wiederherstellungsmodus.
        psql(format!("ALTER DATABASE \"{name}\" RESET timescaledb.restoring")).await;
    }
    if have_main && !bak_dbs.is_empty() {
        // Fiel der Strom zwischen den beiden Umbenennungen aus, legt das Startskript (EnergyLink, Compose, natives Paket) eine
        // LEERE Hauptdatenbank an. Dann ist die beiseite gelegte die einzige mit Daten und kommt zurück, statt gelöscht zu werden.
        let sql = "SELECT count(*) FROM pg_class WHERE relkind IN ('r','p') AND relnamespace = 'public'::regnamespace";
        let (c, a) = rt.wrap(PG_PSQL_BIN, build_psql_args(database, sql, rt, None));
        let tables = run.run(&c, &a, &env, 64 * 1024).await;
        match tables.stdout.trim().parse::<u64>() {
            Ok(0) if tables.ok => {
                if !psql(format!("DROP DATABASE \"{name}\" WITH (FORCE)")).await.ok {
                    return json!({"skipped": "empty_main_not_dropped"});
                }
                have_main = false;
            }
            Ok(_) if tables.ok => {}
            // Unklar, ob die Hauptdatenbank Daten hat: nichts löschen.
            _ => return json!({"skipped": "main_unreadable"}),
        }
    }
    if have_main {
        for (_, n) in new_dbs.iter().chain(bak_dbs.iter()) {
            if psql(format!("DROP DATABASE IF EXISTS \"{n}\" WITH (FORCE)")).await.ok
                && let Some(a) = out["dropped"].as_array_mut()
            {
                a.push(json!(n));
            }
        }
    } else if let Some((_, newest)) = bak_dbs.last()
        && psql(format!("ALTER DATABASE \"{newest}\" RENAME TO \"{name}\"")).await.ok
    {
        psql(format!("COMMENT ON DATABASE \"{name}\" IS NULL")).await;
        psql(format!("ALTER DATABASE \"{name}\" CONNECTION LIMIT -1")).await;
        out["restored"] = json!(newest);
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Wortlaut von PostgreSQL 16/17; auch die ältere Form ohne die erste Zeile.
    #[test]
    fn fehlende_erweiterung_steht_mit_namen_in_der_meldung() {
        let pg = |n: &str| {
            format!(
                "pg_restore: error: could not execute query: ERROR:  extension \"{n}\" is not available\nDETAIL:  Could not open extension control file \"/usr/local/share/postgresql/extension/{n}.control\": No such file or directory."
            )
        };
        let old = "ERROR:  could not open extension control file \"/usr/share/extension/pg_trgm.control\": No such file or directory";
        for (stderr, name) in [
            (pg("postgis"), "postgis"),
            (pg("timescaledb_toolkit"), "timescaledb_toolkit"),
            (old.into(), "pg_trgm"),
            (pg("timescaledb"), "TimescaleDB"),
        ] {
            let h = restore_hint(&stderr);
            assert!(h.starts_with(&format!("Auf dem Datenbank-Server fehlt die Erweiterung {name}, mit der")), "{name}: {h}");
        }
        assert_eq!(restore_hint("ERROR:  relation \"x\" is not available"), "");
        assert_eq!(restore_hint("extension \"ä"), "");
    }

    /// Gestellter Runner: zeichnet Aufrufe auf, antwortet nach Muster.
    #[derive(Default)]
    pub struct FakeRunner {
        pub calls: Mutex<Vec<(String, Vec<String>, Vec<(String, String)>)>>,
        pub answers: Vec<(&'static str, CmdOut)>,
    }

    #[async_trait]
    impl Runner for FakeRunner {
        async fn run(&self, cmd: &str, args: &[String], env: &[(String, String)], _cap: usize) -> CmdOut {
            self.calls.lock().unwrap().push((cmd.into(), args.to_vec(), env.to_vec()));
            let line = format!("{cmd} {}", args.join(" "));
            self.answers.iter().find(|(m, _)| line.contains(m)).map(|(_, o)| o.clone()).unwrap_or(CmdOut {
                ok: true,
                code: Some(0),
                ..Default::default()
            })
        }
    }

    #[test]
    fn restore_reste_ohne_kennzeichen_ergeben_einen_hinweis() {
        assert_eq!(leftover_warning(&json!([])), None);
        assert_eq!(leftover_warning(&Value::Null), None);
        let t = leftover_warning(&json!(["dvhub_restore_1", "dvhub_vor_restore_2"])).unwrap();
        assert!(t.contains("dvhub_restore_1, dvhub_vor_restore_2") && t.contains("löscht sie nicht"), "{t}");
    }

    /// Zwei lange Namen mit gleichem Anfang hatten dieselben Hilfsdatenbanken.
    #[test]
    fn hilfsdatenbanken_langer_namen_bleiben_getrennt() {
        let (a, b) = (leftover_stem("dvhub_installation_customer_001_a"), leftover_stem("dvhub_installation_customer_001_b"));
        assert_ne!(a, b);
        assert!(format!("{a}_vor_restore_1765670000").len() <= 63, "{a}");
        assert_eq!(leftover_stem("dvhub"), "dvhub");
    }

    #[test]
    fn startfehler_wie_node() {
        // Texte mit Node 22 geprüft: spawn('/gibt/es/nicht') → „spawn /gibt/es/nicht ENOENT“, spawn('/etc/hosts') → EACCES.
        assert_eq!(node_spawn_error("/gibt/es/nicht", &std::io::Error::from_raw_os_error(2)), "spawn /gibt/es/nicht ENOENT");
        assert_eq!(node_spawn_error("/etc/hosts", &std::io::Error::from_raw_os_error(13)), "spawn /etc/hosts EACCES");
        assert_eq!(node_spawn_error("/usr/bin/sudo", &std::io::Error::from_raw_os_error(1)), "spawn EPERM");
    }

    /// V-DB P2: die Ausgabe wird beim Empfang begrenzt – ein Prozess mit sehr viel Ausgabe füllt den RAM nicht.
    #[tokio::test]
    async fn runner_begrenzt_die_ausgabe_beim_empfang() {
        let o = SysRunner
            .run(
                "/bin/sh",
                &["-c".into(), "head -c 3000000 /dev/zero | tr '\\0' 'a'; head -c 200000 /dev/zero | tr '\\0' 'e' >&2".into()],
                &[],
                1000,
            )
            .await;
        assert!(o.ok);
        assert_eq!((o.stdout.len(), o.stderr.len()), (1000, 8000));
    }

    #[tokio::test]
    async fn runner_filtert_zeilen_beim_empfang() {
        let sh = "i=0; while [ $i -lt 5000 ]; do echo \"INSERT $i\"; i=$((i+1)); done; echo 'ALTER TABLE x OWNER TO alice;'; echo 'GRANT ALL ON y TO bob;'";
        let o = SysRunner
            .run_filtered("/bin/sh", &["-c".into(), sh.into()], &[], &|l: &str| l.starts_with("ALTER ") || l.starts_with("GRANT "))
            .await;
        assert!(o.ok);
        assert_eq!(o.stdout, "ALTER TABLE x OWNER TO alice;\nGRANT ALL ON y TO bob;");
    }

    #[tokio::test]
    async fn runner_startfehler_wie_node() {
        let o = SysRunner.run("/gibt/es/nicht", &[], &[], 100).await;
        assert_eq!((o.ok, o.code, o.stderr.as_str()), (false, None, "spawn /gibt/es/nicht ENOENT"));
    }

    /// Vektoren aus Node 84694cce (`sql/db-backup-vectors.json`, erzeugt mit Node 22 aus den exportierten Funktionen).
    #[test]
    fn bausteine_wie_node() {
        let v: Value = serde_json::from_str(include_str!("../sql/db-backup-vectors.json")).unwrap();
        let direct = PgRuntime {
            direct: true,
            bin_dir: "/opt/pg/bin".into(),
            admin_user: "dbadmin".into(),
            admin_password: "x".into(),
            ..Default::default()
        };
        for c in v["dump"].as_array().unwrap() {
            let rt = if c["direct"] == json!(true) { direct.clone() } else { PgRuntime::default() };
            let got = build_pg_dump_args(c["scope"].as_str().unwrap(), &c["database"], c["superuser"] == json!(true), &rt);
            let want = &c["out"];
            match got {
                Ok((a, db)) => assert_eq!(json!({"ok": true, "args": a, "dbName": db}), *want, "{c}"),
                Err(e) => assert_eq!(json!({"ok": false, "error": e}), *want, "{c}"),
            }
        }
        for c in v["restore"].as_array().unwrap() {
            let rt = if c["direct"] == json!(true) { direct.clone() } else { PgRuntime::default() };
            let (a, db) = build_pg_restore_args(&c["database"], c["file"].as_str().unwrap(), &rt, c["clean"] != json!(false)).unwrap();
            assert_eq!(json!({"ok": true, "args": a, "dbName": db}), c["out"], "{c}");
        }
        for c in v["psql"].as_array().unwrap() {
            let rt = if c["direct"] == json!(true) { direct.clone() } else { PgRuntime::default() };
            assert_eq!(json!(build_psql_args(&c["database"], c["sql"].as_str().unwrap(), &rt, c["dbOverride"].as_str())), c["out"], "{c}");
        }
        for c in v["roles"].as_array().unwrap() {
            assert_eq!(json!(roles_from_schema_sql(c["sql"].as_str().unwrap())), c["out"], "{c}");
        }
        for c in v["toc"].as_array().unwrap() {
            assert_eq!(json!(is_full_timescale_toc(c["toc"].as_str().unwrap())), c["out"], "{c}");
        }
        for c in v["select"].as_array().unwrap() {
            let files: Vec<String> = serde_json::from_value(c["files"].clone()).unwrap();
            assert_eq!(
                json!(select_backups_to_delete(&files, c["scope"].as_str().unwrap(), c["keep"].as_f64().unwrap_or(f64::NAN))),
                c["out"],
                "{c}"
            );
        }
        assert_eq!(backup_filename("energy15m", "2026-12-08-1230"), "dvhub-energy15m-2026-12-08-1230.dump");
        assert_eq!(backup_filename("x", "s"), "dvhub-full-s.dump");
    }

    #[test]
    fn laufzeit_aus_umgebung() {
        let env = |m: &'static [(&'static str, &'static str)]| move |k: &str| m.iter().find(|(a, _)| *a == k).map(|(_, v)| v.to_string());
        assert_eq!(PgRuntime::from_env(&env(&[])), PgRuntime::default());
        let r = PgRuntime::from_env(&env(&[("DVHUB_RUNTIME", "container")]));
        assert!(r.direct && r.admin_missing() && r.admin_user == "postgres" && r.bin_dir == "/usr/bin");
        assert_eq!(r.wrap("/usr/bin/pg_dump", vec!["a".into()]), ("/usr/bin/pg_dump".into(), vec!["a".into()]));
        let n = PgRuntime::default();
        assert_eq!(n.wrap("/usr/bin/psql", vec!["a".into()]).1, vec!["-u", "postgres", "/usr/bin/psql", "a"]);
    }

    fn toc_ok() -> CmdOut {
        CmdOut { ok: true, code: Some(0), stdout: "1; 2 3 EXTENSION - timescaledb\n".into(), stderr: String::new() }
    }
    fn one() -> CmdOut {
        CmdOut { ok: true, code: Some(0), stdout: "1".into(), stderr: String::new() }
    }
    fn calls_of(r: &FakeRunner) -> Vec<String> {
        r.calls.lock().unwrap().iter().map(|(_, a, _)| a.join(" ")).collect()
    }

    /// V-DB P1: in eine NEUE Datenbank einspielen, erst nach Erfolg umschalten; die alte bleibt bis zuletzt unter ihrem Namen.
    #[tokio::test]
    async fn wiederherstellung_spielt_in_neue_datenbank_und_schaltet_erst_danach_um() {
        let r = FakeRunner {
            answers: vec![
                ("-l /tmp/x.dump", toc_ok()),
                ("FROM pg_database", one()),
                ("FROM pg_extension", one()),
                (
                    "pg_restore -h",
                    CmdOut { ok: true, code: Some(0), stdout: String::new(), stderr: "WARNING: errors ignored on restore: 3".into() },
                ),
            ],
            ..Default::default()
        };
        let out = run_db_restore(&json!({"name": "dvhub", "user": "dvhub"}), "/tmp/x.dump", &PgRuntime::default(), &r).await;
        assert_eq!(out["ok"], json!(true), "{out}");
        assert_eq!((out["hadTimescale"].clone(), out["ignoredErrors"].clone()), (json!(true), json!(3)));
        let c = calls_of(&r);
        let at = |pat: &str| c.iter().position(|x| x.contains(pat)).unwrap_or_else(|| panic!("fehlt: {pat} in {c:?}"));
        let i_create = at("CREATE DATABASE \"dvhub_restore_");
        let i_restore = c
            .iter()
            .position(|x| x.starts_with("-u postgres /usr/bin/pg_restore -h") && x.contains("-d dvhub_restore_"))
            .expect("pg_restore in neue DB");
        let i_post = at("timescaledb_post_restore");
        let i_park = at("RENAME TO \"dvhub_vor_restore_");
        let i_take = c.iter().position(|x| x.contains("\"dvhub_restore_") && x.contains("RENAME TO \"dvhub\"")).expect("Umbenennen");
        assert_eq!(i_park, i_take, "beide Umbenennungen in einem Befehl: Fällt der Strom aus, gilt die alte oder die neue, nie keine");
        let i_drop = at("DROP DATABASE IF EXISTS \"dvhub_vor_restore_");
        assert!(i_create < i_restore && i_restore < i_post && i_post < i_park && i_take < i_drop, "{c:?}");
        assert!(!c.iter().any(|x| x.contains("DROP DATABASE IF EXISTS \"dvhub\" ")), "Hauptdatenbank wird nie direkt gelöscht");
        assert!(!c.iter().any(|x| x.contains("--clean")), "voller Dump: ohne --clean");
    }

    /// Die neue Datenbank kommt aus `template0` (in `template1` liegt eine ältere TimescaleDB) und behält Zeichensatz und Sortierung.
    #[tokio::test]
    async fn neue_datenbank_aus_template0_mit_bisherigem_zeichensatz() {
        let alt = CmdOut { ok: true, code: Some(0), stdout: "LATIN1|de_DE@euro|C\n".into(), stderr: String::new() };
        let leer = CmdOut { ok: true, code: Some(0), stdout: String::new(), stderr: String::new() };
        for (bisher, zusatz) in [(alt, " ENCODING 'LATIN1' LC_COLLATE 'de_DE@euro' LC_CTYPE 'C'"), (leer, "")] {
            let r = FakeRunner {
                answers: vec![("-l /tmp/x.dump", toc_ok()), ("FROM pg_database", bisher), ("FROM pg_extension", one())],
                ..Default::default()
            };
            run_db_restore(&json!({"name": "dvhub", "user": "dvhub"}), "/tmp/x.dump", &PgRuntime::default(), &r).await;
            let c = calls_of(&r);
            let create = c.iter().find(|x| x.contains("CREATE DATABASE")).expect("CREATE DATABASE");
            assert!(create.ends_with(&format!("OWNER \"dvhub\" TEMPLATE template0{zusatz}")), "{create}");
            assert_eq!(c.iter().any(|x| x.contains("RENAME TO \"dvhub_vor_restore_")), !zusatz.is_empty(), "{c:?}");
        }
    }

    /// V-DB P1: abgeschnittener Dump – nur die neue Datenbank fällt weg, die alte wird nie angefasst.
    #[tokio::test]
    async fn gescheiterte_wiederherstellung_beruehrt_die_bisherige_datenbank_nicht() {
        let r = FakeRunner {
            answers: vec![
                ("-l /tmp/x.dump", toc_ok()),
                ("FROM pg_database", one()),
                ("pg_restore -h", CmdOut { ok: false, code: Some(1), stdout: String::new(), stderr: "unexpected end of file".into() }),
            ],
            ..Default::default()
        };
        let out = run_db_restore(&json!({"name": "dvhub", "user": "dvhub"}), "/tmp/x.dump", &PgRuntime::default(), &r).await;
        assert_eq!(out["ok"], json!(false), "{out}");
        assert!(out["stderr"].as_str().unwrap().contains("unverändert"), "{out}");
        let c = calls_of(&r);
        assert!(c.iter().any(|x| x.contains("DROP DATABASE IF EXISTS \"dvhub_restore_")), "{c:?}");
        assert!(
            !c.iter().any(|x| x.contains("RENAME") || x.contains("CONNECTION LIMIT") || x.contains("timescaledb_post_restore")),
            "{c:?}"
        );
    }

    /// Scheitert das Umschalten, bleibt die bisherige Datenbank unter ihrem Namen und wieder erreichbar.
    #[tokio::test]
    async fn gescheitertes_umschalten_laesst_die_bisherige_datenbank_in_betrieb() {
        let nein = CmdOut { ok: false, code: Some(1), stdout: String::new(), stderr: "is being accessed by other users".into() };
        let r = FakeRunner {
            answers: vec![
                ("-l /tmp/x.dump", toc_ok()),
                ("FROM pg_database", one()),
                ("FROM pg_extension", one()),
                ("RENAME TO \"dvhub\"", nein),
            ],
            ..Default::default()
        };
        let out = run_db_restore(&json!({"name": "dvhub", "user": "dvhub"}), "/tmp/x.dump", &PgRuntime::default(), &r).await;
        assert_eq!(out["ok"], json!(false), "{out}");
        assert!(out["stderr"].as_str().unwrap().contains("bisherige Datenbank ist unverändert"), "{out}");
        let c = calls_of(&r);
        let nach = c.iter().position(|x| x.contains("RENAME TO \"dvhub\"")).unwrap();
        let danach = &c[nach + 1..];
        assert!(danach.iter().any(|x| x.contains("ALTER DATABASE \"dvhub\" CONNECTION LIMIT -1")), "{danach:?}");
        assert!(danach.iter().any(|x| x.contains("DROP DATABASE IF EXISTS \"dvhub_restore_")), "{danach:?}");
        assert!(!danach.iter().any(|x| x.contains("RENAME") || x.contains("_vor_restore_")), "nichts zurückzubauen: {danach:?}");
    }

    fn direct() -> PgRuntime {
        PgRuntime {
            direct: true,
            bin_dir: "/usr/bin".into(),
            admin_user: "postgres".into(),
            admin_password: "x".into(),
            ..Default::default()
        }
    }

    /// V-DB P1: Reste neben der Hauptdatenbank werden gelöscht.
    #[tokio::test]
    async fn aufraeumen_loescht_reste_neben_vorhandener_hauptdatenbank() {
        let list = CmdOut {
            ok: true,
            code: Some(0),
            stdout: "postgres\ndvhub|\ndvhub_restore_100|dvhub-restore:dvhub\ndvhub_vor_restore_90|dvhub-restore:dvhub\ndvhub_restore_7|\ndvhub_restore_8|dvhub-restore:andere\ndvhub_restore_x|\nandere|\n".into(),
            stderr: String::new(),
        };
        let antwort = |n: &str| CmdOut { ok: true, code: Some(0), stdout: format!("{n}\n"), stderr: String::new() };
        let unklar = FakeRunner { answers: vec![("FROM pg_database", list.clone()), ("FROM pg_class", antwort(""))], ..Default::default() };
        let out = cleanup_restore_leftovers(&json!({"name": "dvhub"}), &direct(), &unklar).await;
        assert_eq!(out["skipped"], json!("main_unreadable"), "{out}");
        assert!(!calls_of(&unklar).iter().any(|x| x.contains("DROP DATABASE")), "im Zweifel nichts löschen");
        let r = FakeRunner { answers: vec![("FROM pg_database", list), ("FROM pg_class", antwort("40"))], ..Default::default() };
        let out = cleanup_restore_leftovers(&json!({"name": "dvhub"}), &direct(), &r).await;
        assert_eq!(out["dropped"], json!(["dvhub_restore_100", "dvhub_vor_restore_90"]), "{out}");
        assert_eq!(out["kept"], json!(["dvhub_restore_7", "dvhub_restore_8"]), "ohne eigenes Kennzeichen: {out}");
        let c = calls_of(&r);
        assert!(c.iter().any(|x| x.contains("ALTER DATABASE \"dvhub\" CONNECTION LIMIT -1")));
        assert!(!c.iter().any(|x| x.contains("dvhub_restore_x") || x.contains("andere")));
    }

    /// Nativ meldet sich DVhub per sudo als `postgres` an. Über 127.0.0.1 (Eintrag von install.sh) verlangt PostgreSQL ein Passwort, über
    /// den Socket nicht; bis 1.1.0 scheiterte das Zurückspielen deshalb immer. Der Socket zählt nur, wenn er zum eingetragenen Server gehört.
    #[tokio::test]
    async fn db_admin_nimmt_den_socket_nur_vom_eingetragenen_server() {
        let dir = std::env::temp_dir().join(format!("dvhub-pgsock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".s.PGSQL.5433"), "").unwrap();
        let sock = dir.to_string_lossy().to_string();
        let nativ = PgRuntime { socket_dir: sock.clone(), ..Default::default() };
        let dbj = |host: &str, port: u16| json!({"host": host, "port": port, "name": "dvhub", "user": "dvhub", "password": "geheim"});
        let zeit = |t: &str| CmdOut { ok: true, code: Some(0), stdout: format!("{t}\n"), stderr: String::new() };
        let nein = || CmdOut { ok: false, code: Some(2), stdout: String::new(), stderr: "abgelehnt".into() };
        // Antworten: Admin über den Socket, eigener Zugang zur eigenen Datenbank, eigener Zugang zur Wartungsdatenbank.
        let wahl = |d: Value, rt: PgRuntime, admin: CmdOut, eigen: CmdOut, wartung: CmdOut| async move {
            let r = FakeRunner {
                answers: vec![("-u postgres", admin), ("-U dvhub -d dvhub", eigen), ("-U dvhub -d postgres", wartung)],
                ..Default::default()
            };
            let host = admin_database(&d, &rt, &r).await["host"].as_str().unwrap().to_string();
            (host, r.calls.into_inner().unwrap())
        };
        let gut = || zeit("1798.5");
        for host in ["127.0.0.1", "localhost", "::1"] {
            let (h, calls) = wahl(dbj(host, 5433), nativ.clone(), gut(), gut(), nein()).await;
            assert_eq!(h, sock, "{host}");
            let eigen = calls.iter().find(|(c, _, _)| c == "psql").expect("eigener Zugang");
            assert_eq!(eigen.2, vec![("PGPASSWORD".to_string(), "geheim".to_string())], "Passwort nur über die Umgebung");
            assert!(!format!("{:?}", eigen.1).contains("geheim"));
        }
        let lokal = || dbj("127.0.0.1", 5433);
        assert_eq!(wahl(lokal(), nativ.clone(), gut(), nein(), gut()).await.0, sock, "eigene Datenbank gesperrt: Wartungsdatenbank");
        assert_eq!(wahl(lokal(), nativ.clone(), gut(), zeit("1700.1"), gut()).await.0, "127.0.0.1", "zwei Server am selben Port");
        assert_eq!(wahl(lokal(), nativ.clone(), gut(), nein(), nein()).await.0, "127.0.0.1", "nicht prüfbar: wie bis 1.1.0");
        assert_eq!(wahl(lokal(), nativ.clone(), nein(), gut(), gut()).await.0, "127.0.0.1", "Socket lässt den Admin nicht herein");
        for (d, rt, host, warum) in [
            (dbj("127.0.0.1", 5432), nativ.clone(), "127.0.0.1", "kein Socket zu diesem Port"),
            (dbj("192.0.2.7", 5433), nativ.clone(), "192.0.2.7", "andere Rechner bleiben"),
            (lokal(), PgRuntime { socket_dir: sock.clone(), ..direct() }, "127.0.0.1", "Paket: Passwort"),
        ] {
            let (h, calls) = wahl(d, rt, gut(), gut(), gut()).await;
            assert!(h == host && calls.is_empty(), "{warum}: {h} {calls:?}");
        }
        // Zurückspielen und Aufräumen legen den Zugang einmal fest: Alles danach geht an denselben Server.
        for aufraeumen in [false, true] {
            let r = FakeRunner {
                answers: vec![
                    ("-l /tmp/x.dump", toc_ok()),
                    ("FROM pg_database", one()),
                    ("FROM pg_extension", one()),
                    ("start_time", gut()),
                ],
                ..Default::default()
            };
            let _ = match aufraeumen {
                true => cleanup_restore_leftovers(&lokal(), &nativ, &r).await,
                false => run_db_restore(&lokal(), "/tmp/x.dump", &nativ, &r).await,
            };
            let c = calls_of(&r);
            assert_eq!(c.iter().filter(|x| x.contains("start_time")).count(), 2, "{c:?}");
            let rest: Vec<_> = c.iter().filter(|x| x.contains(" -h ") && !x.contains("start_time")).collect();
            assert!(!rest.is_empty() && rest.iter().all(|x| x.contains(&format!(" -h {sock} "))), "{rest:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nimmt ein fremder Server die Verbindung an und schweigt, startet DVhub trotzdem; eigene psql-Vorgaben stören den Vergleich nicht.
    #[tokio::test(start_paused = true)]
    async fn schweigender_server_haelt_den_start_nicht_auf() {
        struct Stumm(Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl Runner for Stumm {
            async fn run(&self, cmd: &str, args: &[String], _: &[(String, String)], _: usize) -> CmdOut {
                self.0.lock().unwrap().push(format!("{cmd} {}", args.join(" ")));
                std::future::pending().await
            }
        }
        let dir = std::env::temp_dir().join(format!("dvhub-pgstumm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".s.PGSQL.5432"), "").unwrap();
        let rt = PgRuntime { socket_dir: dir.to_string_lossy().into(), ..Default::default() };
        let r = Stumm(Mutex::new(Vec::new()));
        let d = json!({"host": "127.0.0.1", "port": 5432});
        let out = tokio::time::timeout(std::time::Duration::from_secs(60), admin_database(&d, &rt, &r)).await;
        assert_eq!(out.expect("nach spätestens einer Minute weiter"), d);
        let c = r.0.into_inner().unwrap();
        assert!(!c.is_empty() && c.iter().all(|x| x.contains(" -X ")), "{c:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// V-DB P1: fehlt die Hauptdatenbank, wird die jüngste beiseite gelegte zurückbenannt.
    #[tokio::test]
    async fn aufraeumen_benennt_beiseite_gelegte_zurueck_wenn_hauptdatenbank_fehlt() {
        let list = CmdOut {
            ok: true,
            code: Some(0),
            stdout: "postgres\ndvhub_vor_restore_90\ndvhub_vor_restore_100\ndvhub_restore_120\n".into(),
            stderr: String::new(),
        };
        let r = FakeRunner { answers: vec![("FROM pg_database", list)], ..Default::default() };
        let out = cleanup_restore_leftovers(&json!({"name": "dvhub"}), &direct(), &r).await;
        assert_eq!(out["restored"], json!("dvhub_vor_restore_100"), "{out}");
        let c = calls_of(&r);
        assert!(c.iter().any(|x| x.contains("RENAME TO \"dvhub\"") && x.contains("\"dvhub_vor_restore_100\"")), "{c:?}");
        assert!(!c.iter().any(|x| x.contains("DROP DATABASE")), "nichts löschen, wenn die Hauptdatenbank fehlt: {c:?}");
        // ohne Admin-Zugang passiert nichts
        let n = cleanup_restore_leftovers(
            &json!({"name": "dvhub"}),
            &PgRuntime { direct: true, admin_password: String::new(), ..direct() },
            &r,
        )
        .await;
        assert_eq!(n["skipped"], json!("no_admin"));
    }

    /// Viertelstunden-Sicherung geht direkt in die laufende Datenbank: erst die Datei ganz lesen, dann alles in einer Transaktion.
    #[tokio::test]
    async fn teilsicherung_erst_ganz_lesen_dann_eine_transaktion() {
        let toc = || CmdOut {
            ok: true,
            code: Some(0),
            stdout: "215; 1259 16400 TABLE public energy_slots_15m dvhub\n".into(),
            stderr: String::new(),
        };
        let db = json!({"name": "dvhub", "user": "dvhub"});
        let kaputt = CmdOut { ok: false, code: Some(1), stdout: String::new(), stderr: "end of file".into() };
        let r = FakeRunner { answers: vec![("-l /tmp/x.dump", toc()), ("-f /dev/null", kaputt)], ..Default::default() };
        let out = run_db_restore(&db, "/tmp/x.dump", &PgRuntime::default(), &r).await;
        assert_eq!(out["ok"], json!(false), "{out}");
        assert!(!calls_of(&r).iter().any(|x| x.contains("-d dvhub")), "{:?}", calls_of(&r));
        let r = FakeRunner { answers: vec![("-l /tmp/x.dump", toc())], ..Default::default() };
        let out = run_db_restore(&db, "/tmp/x.dump", &PgRuntime::default(), &r).await;
        assert_eq!(out["ok"], json!(true), "{out}");
        let c = calls_of(&r);
        let ein = c.iter().find(|x| x.contains("pg_restore") && x.contains("--clean")).unwrap_or_else(|| panic!("{c:?}"));
        assert!(ein.contains("--single-transaction"), "{ein}");
    }
}
