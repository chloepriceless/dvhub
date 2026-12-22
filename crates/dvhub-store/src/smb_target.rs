//! SMB-Ziel für das geplante Backup – Node `services/smb-target.js` @84694cce (smbclient mit Auth-Datei 0600).

use crate::db_backup::{CmdOut, Runner};
use serde_json::Value;
use std::path::Path;

/// Node `parseSmbLs`: Backup-Namen `dvhub-(full|energy15m)-YYYY-MM-DD-HHMM.dump`, ohne Doppelte, in Fundreihenfolge.
pub fn parse_smb_ls(stdout: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let b = stdout.as_bytes();
    let mut i = 0;
    while let Some(p) = stdout[i..].find("dvhub-") {
        let st = i + p;
        let rest = &stdout[st + 6..];
        let kind = if rest.starts_with("full-") {
            5
        } else if rest.starts_with("energy15m-") {
            10
        } else {
            0
        };
        if kind > 0 {
            let d = st + 6 + kind;
            let pat = b"####-##-##-####.dump";
            if b.len() >= d + pat.len()
                && pat.iter().zip(&b[d..d + pat.len()]).all(|(p, c)| if *p == b'#' { c.is_ascii_digit() } else { p == c })
            {
                let name = stdout[st..d + pat.len()].to_string();
                if !out.contains(&name) {
                    out.push(name);
                }
                i = d + pat.len();
                continue;
            }
        }
        i = st + 6;
    }
    out
}

/// Node `buildSmbcArgs`.
pub fn build_smbc_args(host: &str, share: &str, auth_file: &str, command: &str) -> Vec<String> {
    let h: String = host.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).collect();
    let s: String = share.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '$' | ' ')).collect();
    vec![format!("//{h}/{s}"), "-A".into(), auth_file.into(), "-c".into(), command.into()]
}

/// Node `buildSmbcCommand`.
pub fn build_smbc_command(sub_path: &str, actions: &[String]) -> String {
    let p: String = sub_path.trim().trim_start_matches('/').chars().filter(|c| !matches!(c, '"' | ';' | '\\')).collect();
    let mut parts = Vec::new();
    if !p.is_empty() {
        parts.push(format!("cd \"{p}\""));
    }
    parts.extend(actions.iter().cloned());
    parts.join("; ")
}

/// Verbindung (Node `conn`).
#[derive(Debug, Clone, Default)]
pub struct SmbConn {
    pub host: String,
    pub share: String,
    pub username: String,
    pub password: String,
    pub domain: String,
}

impl SmbConn {
    pub fn from_json(smb: &Value) -> Self {
        let g = |k: &str| smb.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        Self { host: g("host"), share: g("share"), username: g("username"), password: g("password"), domain: g("domain") }
    }
}

/// Node `smbExec`: Auth-Datei (0600) im Temp-Ordner, smbclient, Datei wieder weg.
pub async fn smb_exec(conn: &SmbConn, command: &str, run: &dyn Runner, tmp_dir: &Path) -> CmdOut {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let auth = tmp_dir.join(format!("dvhub-smb-{}-{now}.auth", std::process::id()));
    let mut lines = vec![format!("username = {}", conn.username), format!("password = {}", conn.password)];
    if !conn.domain.is_empty() {
        lines.push(format!("domain = {}", conn.domain));
    }
    if let Err(e) = write_private(&auth, &(lines.join("\n") + "\n")) {
        return CmdOut { ok: false, code: None, stdout: String::new(), stderr: format!("auth file write failed: {e}") };
    }
    let args = build_smbc_args(&conn.host, &conn.share, &auth.to_string_lossy(), command);
    let out = run.run("smbclient", &args, &[], usize::MAX).await;
    let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(&auth));
    out
}

fn write_private(p: &Path, text: &str) -> std::io::Result<()> {
    dvhub_core::disk::blocking(|| {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(p)?;
        f.write_all(text.as_bytes())
    })
}

pub async fn smb_upload(conn: &SmbConn, sub_path: &str, local: &str, remote: &str, run: &dyn Runner, tmp: &Path) -> CmdOut {
    smb_exec(conn, &build_smbc_command(sub_path, &[format!("put \"{local}\" \"{remote}\"")]), run, tmp).await
}

/// Node `smbListBackups` → `(ok, files)`.
pub async fn smb_list_backups(conn: &SmbConn, sub_path: &str, run: &dyn Runner, tmp: &Path) -> (bool, Vec<String>) {
    let r = smb_exec(conn, &build_smbc_command(sub_path, &["ls dvhub-*.dump".into()]), run, tmp).await;
    (r.ok || format!("{}{}", r.stderr, r.stdout).contains("NO_SUCH_FILE"), parse_smb_ls(&r.stdout))
}

pub async fn smb_delete(conn: &SmbConn, sub_path: &str, names: &[String], run: &dyn Runner, tmp: &Path) -> CmdOut {
    if names.is_empty() {
        return CmdOut { ok: true, code: Some(0), ..Default::default() };
    }
    let acts: Vec<String> = names.iter().map(|n| format!("del \"{n}\"")).collect();
    smb_exec(conn, &build_smbc_command(sub_path, &acts), run, tmp).await
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bausteine_wie_node() {
        let v: Value = serde_json::from_str(include_str!("../sql/smb-vectors.json")).unwrap();
        for c in v["ls"].as_array().unwrap() {
            assert_eq!(json!(parse_smb_ls(c["in"].as_str().unwrap())), c["out"], "{c}");
        }
        for c in v["args"].as_array().unwrap() {
            assert_eq!(json!(build_smbc_args(c["host"].as_str().unwrap(), c["share"].as_str().unwrap(), "/t/a", "ls")), c["out"], "{c}");
        }
        for c in v["cmd"].as_array().unwrap() {
            let acts: Vec<String> = serde_json::from_value(c["actions"].clone()).unwrap();
            assert_eq!(json!(build_smbc_command(c["sub"].as_str().unwrap(), &acts)), c["out"], "{c}");
        }
    }

    #[tokio::test]
    async fn auth_datei_privat_und_wieder_weg() {
        let r = crate::db_backup::tests::FakeRunner::default();
        let dir = std::env::temp_dir().join(format!("p11-smb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let c = SmbConn { host: "nas".into(), share: "b".into(), username: "u".into(), password: "geheim".into(), domain: String::new() };
        let o = smb_upload(&c, "/x", "/tmp/f.dump", "f.dump", &r, &dir).await;
        assert!(o.ok);
        let calls = r.calls.lock().unwrap();
        assert_eq!(calls[0].1[4], "cd \"x\"; put \"/tmp/f.dump\" \"f.dump\"");
        assert!(!calls[0].1.iter().any(|a| a.contains("geheim")), "Passwort nie in der Kommandozeile");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "Auth-Datei entfernt");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
