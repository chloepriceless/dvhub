//! Version der laufenden Anlage (Node `app-version.js` + `release-info.js` @84694cce). Liegt in
//! `dvhub-core` (vorher `dvhub_api::app_version`, Kopie in `dvhub-history`): `dvhub-api`, `dvhub-history`, `dvhub-ops`, `dvhub-mobile` nutzen dieselbe Quelle.
//!
//! `appDir` ist in Rust der Ordner über `public/` (Node: `dvhub/`), die Wurzel (`repoRoot`) der Ordner darüber.
//! Abweichung A10: Gibt es dort keine `package.json`, gilt die Version des Rust-Baus (`CARGO_PKG_VERSION`).

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// Name des Release-Manifests neben dem App-Ordner (Node `RELEASE_MANIFEST`).
pub const RELEASE_MANIFEST: &str = ".dvhub-release.json";

/// Release-Paket-Angaben (Node `readReleaseInfo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub channel: String,
    pub git_sha: Option<String>,
    pub arch: Option<String>,
}

impl ReleaseInfo {
    pub fn to_json(&self) -> Value {
        json!({ "version": self.version, "channel": self.channel, "gitSha": self.git_sha, "arch": self.arch })
    }
}

/// App-Ordner (Node `ctx.getAppDir()`): der Ordner über `public/`.
pub fn app_dir(public_dir: &Path) -> PathBuf {
    public_dir.parent().map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// Wurzel (Node `ctx.getRepoRoot()` = `path.resolve(appDir, '..')`).
pub fn repo_root(app_dir: &Path) -> PathBuf {
    app_dir.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
}

/// Node `readReleaseInfo(appDir)`.
pub fn read_release_info(app_dir: &Path) -> Option<ReleaseInfo> {
    let text = std::fs::read_to_string(repo_root(app_dir).join(RELEASE_MANIFEST)).ok()?;
    let m: Value = serde_json::from_str(&text).ok()?;
    if m.get("format").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let version = m.get("version")?.as_str()?.to_string();
    let channel = if m.get("channel").and_then(Value::as_str) == Some("dev") { "dev" } else { "stable" };
    let sha = m.get("git_sha").map(js_string).unwrap_or_default();
    let git_sha = (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))).then_some(sha);
    let arch = m.get("arch").and_then(Value::as_str).map(str::to_string);
    Some(ReleaseInfo { version, channel: channel.to_string(), git_sha, arch })
}

fn js_string(v: &Value) -> String {
    dvhub_config::js::to_js_string(Some(v))
}

fn resolve_git_dir(repo_root: &Path) -> Option<PathBuf> {
    let git = repo_root.join(".git");
    let md = std::fs::metadata(&git).ok()?;
    if md.is_dir() {
        return Some(git);
    }
    if !md.is_file() {
        return None;
    }
    let pointer = std::fs::read_to_string(&git).ok()?;
    let p = pointer.trim();
    let rest = p.get(..6).filter(|h| h.eq_ignore_ascii_case("gitdir")).map(|_| &p[6..])?;
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.is_empty() {
        return None;
    }
    Some(repo_root.join(rest))
}

fn read_git_revision(repo_root: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(repo_root)?;
    let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head.trim();
    if head.is_empty() {
        return None;
    }
    let Some(r) = head.strip_prefix("ref:") else {
        return Some(head.chars().take(7).collect());
    };
    let rev = std::fs::read_to_string(git_dir.join(r.trim())).ok()?;
    let rev = rev.trim();
    (!rev.is_empty()).then(|| rev.chars().take(7).collect())
}

/// Node `readAppVersionInfo({ appDir })` – `{ name, version, revision, [releaseVersion, releaseChannel,] versionLabel }`.
pub fn read_app_version_info(app_dir: &Path, env_revision: Option<&str>) -> Value {
    let pkg: Value =
        std::fs::read_to_string(app_dir.join("package.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    let name = pkg.get("name").filter(|x| dvhub_config::js::truthy(Some(x))).map_or_else(|| "dvhub".to_string(), js_string);
    let version = if pkg.is_object() {
        pkg.get("version").filter(|x| dvhub_config::js::truthy(Some(x))).map_or_else(|| "0.0.0".to_string(), js_string)
    } else {
        env!("CARGO_PKG_VERSION").to_string()
    };
    let env_rev =
        env_revision.filter(|s| (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())).map(|s| s[..7].to_string());
    let release = read_release_info(app_dir);
    let revision = read_git_revision(&repo_root(app_dir))
        .or_else(|| release.as_ref().and_then(|r| r.git_sha.as_ref()).map(|s| s[..7].to_string()))
        .or(env_rev);
    let mut o = Map::new();
    o.insert("name".into(), name.into());
    o.insert("version".into(), version.clone().into());
    o.insert("revision".into(), revision.clone().map_or(Value::Null, Value::from));
    if let Some(r) = release {
        o.insert("releaseVersion".into(), r.version.clone().into());
        o.insert("releaseChannel".into(), r.channel.clone().into());
        let label = match (&revision, r.channel.as_str()) {
            (Some(rev), c) if c != "dev" => format!("v{}+{rev}", r.version),
            _ => format!("v{}", r.version),
        };
        o.insert("versionLabel".into(), label.into());
        return Value::Object(o);
    }
    let label = revision.map_or_else(|| format!("v{version}"), |rev| format!("v{version}+{rev}"));
    o.insert("versionLabel".into(), label.into());
    Value::Object(o)
}

/// Einmal je Prozess (Node liest beim Start).
pub fn app_version(public_dir: &Path) -> Value {
    static V: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    V.get_or_init(|| read_app_version_info(&app_dir(public_dir), std::env::var("DVHUB_REVISION").ok().as_deref())).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("p15-appver-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("dvhub/public")).expect("mkdir");
        d
    }

    #[test]
    fn git_kopf_und_paket() {
        let d = tmp("git");
        std::fs::write(d.join("dvhub/package.json"), r#"{"name":"dvhub","version":"1.0.13-dev"}"#).expect("w");
        std::fs::create_dir_all(d.join(".git/refs/heads")).expect("mkdir");
        std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/main\n").expect("w");
        std::fs::write(d.join(".git/refs/heads/main"), "84694cce0123456789abcdef0123456789abcdef\n").expect("w");
        let v = read_app_version_info(&d.join("dvhub"), None);
        assert_eq!(v, json!({"name":"dvhub","version":"1.0.13-dev","revision":"84694cc","versionLabel":"v1.0.13-dev+84694cc"}));
    }

    #[test]
    fn release_paket_dev_ohne_revision_im_label() {
        let d = tmp("rel");
        std::fs::write(d.join("dvhub/package.json"), r#"{"version":"1.0.12"}"#).expect("w");
        std::fs::write(
            d.join(RELEASE_MANIFEST),
            r#"{"format":1,"version":"1.0.13-dev.20261208120000.abc","channel":"dev","git_sha":"84694cce0123456789abcdef0123456789abcdef"}"#,
        )
        .expect("w");
        let v = read_app_version_info(&d.join("dvhub"), Some("zzz"));
        assert_eq!(v["versionLabel"], "v1.0.13-dev.20261208120000.abc");
        assert_eq!(v["revision"], "84694cc");
        assert_eq!(v["releaseChannel"], "dev");
        std::fs::write(d.join(RELEASE_MANIFEST), r#"{"format":1,"version":"1.0.12","channel":"stable"}"#).expect("w");
        let v = read_app_version_info(&d.join("dvhub"), Some("ABCDEF0123"));
        assert_eq!(v["versionLabel"], "v1.0.12+ABCDEF0");
    }

    #[test]
    fn ohne_paket_gilt_der_rust_bau() {
        let d = tmp("none");
        let v = read_app_version_info(&d.join("dvhub"), None);
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(v["revision"], Value::Null);
    }
}
