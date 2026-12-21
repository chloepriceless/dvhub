//! Worauf läuft DVhub? (Node `runtime-info.js` @84694cce) – Besitz `dvhub-api`.
//!
//! `container` = `DVHUB_RUNTIME=container` oder `/.dockerenv`; sonst `native` (mit `virt` aus
//! `/run/systemd/container`). Betriebssystem aus `/etc/os-release` (`PRETTY_NAME`). `arch` in Node-Schreibweise
//! (`arm64`, `x64`, `arm`).

use serde_json::{Value, json};
use std::path::Path;

/// Dateizugriff für [`detect_runtime`] (Tests stellen ihn).
pub trait Fs {
    fn read(&self, p: &str) -> Option<String>;
    fn exists(&self, p: &str) -> bool;
}

pub struct RealFs;

impl Fs for RealFs {
    fn read(&self, p: &str) -> Option<String> {
        std::fs::read_to_string(p).ok()
    }
    fn exists(&self, p: &str) -> bool {
        Path::new(p).exists()
    }
}

fn read_os_release(fs: &dyn Fs) -> Option<String> {
    for p in ["/etc/os-release", "/usr/lib/os-release"] {
        let Some(text) = fs.read(p) else { continue };
        if let Some(line) = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")) {
            let t = line.trim();
            let t = t.strip_prefix(['"', '\'']).unwrap_or(t);
            let t = t.strip_suffix(['"', '\'']).unwrap_or(t);
            let s: String = dvhub_config::js::utf16_prefix(t, 80);
            return (!s.is_empty()).then_some(s);
        }
    }
    None
}

fn read_virt(fs: &dyn Fs) -> Option<String> {
    let v = fs.read("/run/systemd/container")?;
    let v = v.trim();
    (!v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')).then(|| v.to_string())
}

/// Node `process.arch`.
pub fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        "arm" => "arm",
        "riscv64" => "riscv64",
        other => other,
    }
}

/// Node `process.platform`.
pub fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// Node `detectRuntime({ env, fsImpl, platform, arch })`.
pub fn detect_runtime(dvhub_runtime: Option<&str>, fs: &dyn Fs, platform: &str, arch: &str, os_release: &str) -> Value {
    let dockerenv = fs.exists("/.dockerenv");
    let is_container = dvhub_runtime == Some("container") || dockerenv;
    let os_name = if platform == "linux" { read_os_release(fs) } else { Some(format!("{platform} {os_release}").trim().to_string()) };
    let virt = if is_container || platform != "linux" { None } else { read_virt(fs) };
    let label = if is_container {
        "Docker-Container".to_string()
    } else {
        let base = os_name.clone().unwrap_or_else(|| platform.to_string());
        match &virt {
            Some(v) => format!("{base} ({})", v.to_uppercase()),
            None => base,
        }
    };
    json!({ "kind": if is_container { "container" } else { "native" }, "label": label, "os": os_name, "arch": arch, "virt": virt })
}

/// Kernel-Version (Node `os.release()`), nur außerhalb von Linux gebraucht.
fn os_release_string() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
}

/// Einmal je Prozess (Node `runtimeInfo()`).
pub fn runtime_info() -> Value {
    static V: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let env = std::env::var("DVHUB_RUNTIME").ok();
        detect_runtime(env.as_deref(), &RealFs, node_platform(), node_arch(), &os_release_string())
    })
    .clone()
}

/// Läuft der Prozess im Container (`DVHUB_RUNTIME=container`)? Node prüft das an mehreren Stellen nur über die Umgebung.
pub fn is_container_runtime() -> bool {
    std::env::var("DVHUB_RUNTIME").ok().as_deref() == Some("container")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct F(HashMap<&'static str, &'static str>);
    impl Fs for F {
        fn read(&self, p: &str) -> Option<String> {
            self.0.get(p).map(|s| (*s).to_string())
        }
        fn exists(&self, p: &str) -> bool {
            self.0.contains_key(p)
        }
    }

    #[test]
    fn wie_node_tests() {
        // test/runtime-info.test.js: Container per Umgebung, per /.dockerenv, native mit LXC, ohne os-release
        let osr = F(HashMap::from([("/etc/os-release", "NAME=x\nPRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\n")]));
        let v = detect_runtime(Some("container"), &osr, "linux", "arm64", "");
        assert_eq!(
            v,
            json!({"kind":"container","label":"Docker-Container","os":"Debian GNU/Linux 12 (bookworm)","arch":"arm64","virt":null})
        );
        let d = F(HashMap::from([("/.dockerenv", "")]));
        assert_eq!(detect_runtime(None, &d, "linux", "x64", "")["kind"], "container");
        let lxc = F(HashMap::from([("/etc/os-release", "PRETTY_NAME='Ubuntu 24.04'"), ("/run/systemd/container", "lxc\n")]));
        assert_eq!(detect_runtime(None, &lxc, "linux", "x64", "")["label"], "Ubuntu 24.04 (LXC)");
        let bad = F(HashMap::from([("/run/systemd/container", "Böse Werte")]));
        assert_eq!(
            detect_runtime(None, &bad, "linux", "x64", ""),
            json!({"kind":"native","label":"linux","os":null,"arch":"x64","virt":null})
        );
        assert_eq!(detect_runtime(None, &bad, "darwin", "arm64", "25.1.0")["label"], "darwin 25.1.0");
    }
}
