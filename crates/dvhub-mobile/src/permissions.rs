//! Was ein gekoppeltes Handy darf – `services/mobile-link/permissions.js` @84694cce (wortgleiche Listen).
//!
//! Anfragen aus der App laufen über die eigene HTTP-Schnittstelle der Box (Loopback). Weil Loopback jede Prüfung
//! passiert, entscheidet allein diese Liste: „Anzeigen“ = ausgewählte lesende Endpunkte, „Steuern“ zusätzlich wenige
//! Schalt-Endpunkte. Konfiguration, Admin, Sicherungen, Exporte und Kopplungen bleiben dem Browser vorbehalten.

/// `PERMS`.
pub const PERMS: [&str; 2] = ["read", "control"];

/// `READ_PATHS` (nur GET).
pub const READ_PATHS: &[&str] = &[
    "/api/status",
    "/api/costs",
    "/api/optimizer/status",
    "/api/ev",
    "/api/forecast",
    "/api/price/outlook",
    "/api/schedule",
    "/api/schedule/automation/config",
    "/api/eos/plan",
    "/api/eos/status",
    "/api/storage/status",
    "/api/feed-in-cap/status",
    "/api/family/status",
    "/api/family/tile-history",
    "/api/family/tesla-history",
    "/api/telemetry/series",
    "/api/history/summary",
    "/api/history/tariff-scatter",
    "/api/history/mispel",
    "/api/eeg/extension",
    "/api/integrations/health",
    "/api/integrations/dataflow",
    "/api/mobile-link/integrations",
    "/api/victron/devices",
    "/api/devices",
    "/api/vpn/status",
];

const READ_PREFIXES: &[&str] = &["/api/history/viz/"];

/// `CONTROL_PATHS` (POST, nur mit „Steuern“).
pub const CONTROL_PATHS: &[&str] = &[
    "/api/control/stop",
    "/api/control/resume",
    "/api/control/write",
    "/api/ev",
    "/api/ev/override",
    "/api/schedule/rules",
    "/api/schedule/rules/toggle",
    "/api/schedule/config",
    "/api/schedule/automation/config",
    "/api/schedule/automation/replan",
];

/// `DELETE_PATHS` – eigene, kurze Liste.
pub const DELETE_PATHS: &[&str] = &["/api/ev/override"];

/// `normalizePerms(list)` – nur bekannte, `read` immer, Reihenfolge wie `PERMS`.
pub fn normalize_perms(list: Option<&serde_json::Value>) -> Vec<String> {
    let given: Vec<&str> =
        list.and_then(serde_json::Value::as_array).map(|a| a.iter().filter_map(serde_json::Value::as_str).collect()).unwrap_or_default();
    PERMS.iter().filter(|p| **p == "read" || given.contains(p)).map(|p| (*p).to_string()).collect()
}

/// Ergebnis von [`check_request`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Ok { path: String, search: String },
    Denied { status: u16, error: &'static str },
}

fn denied(status: u16, error: &'static str) -> Check {
    Check::Denied { status, error }
}

/// WHATWG-Pfad wäre anders als die Eingabe (Kodierung, Punkt-Segmente, `\`)?
fn path_changes_on_parse(p: &str) -> bool {
    for c in p.chars() {
        // Pfad-Prozentkodier-Menge (C0, Leerzeichen, " # < > ? ` { }) und alles über 0x7E; `\` gilt als `/`.
        if c <= ' ' || c > '~' || matches!(c, '"' | '#' | '<' | '>' | '`' | '{' | '}' | '\\') {
            return true;
        }
    }
    p.split('/').any(|seg| {
        let s = seg.to_ascii_lowercase().replace("%2e", ".");
        s == "." || s == ".."
    })
}

/// Query wie `new URL(...).search` (spezielles Schema: zusätzlich `'` kodiert, Fragment fällt weg).
fn search_of(query: Option<&str>) -> String {
    let Some(q) = query else { return String::new() };
    let q = q.split('#').next().unwrap_or("");
    if q.is_empty() {
        return String::new();
    }
    let mut out = String::from("?");
    for c in q.chars() {
        if c <= ' ' || c > '~' || matches!(c, '"' | '#' | '<' | '>' | '\'') {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `checkRequest(perms, method, rawPath)`.
pub fn check_request(perms: &[String], method: &str, raw_path: &str) -> Check {
    let m = method.to_uppercase();
    if !raw_path.starts_with("/api/") || raw_path.encode_utf16().count() > 2048 {
        return denied(400, "bad_path");
    }
    // Der URL-Parser entfernt Tab/Zeilenumbruch überall und Leer-/Steuerzeichen am Ende.
    let cleaned: String = raw_path.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let cleaned = cleaned.trim_end_matches(|c: char| c <= ' ');
    let given = raw_path.split('?').next().unwrap_or("");
    let (cpath, cquery) = match cleaned.split_once('?') {
        Some((a, b)) => (a, Some(b)),
        None => (cleaned, None),
    };
    let cpath = cpath.split('#').next().unwrap_or("");
    let cquery = if cleaned.split('?').next().unwrap_or("").contains('#') { None } else { cquery };
    if cpath != given || path_changes_on_parse(cpath) || cpath.contains("//") {
        return denied(400, "bad_path");
    }
    let p = cpath.to_string();
    let ok = || Check::Ok { path: p.clone(), search: search_of(cquery) };
    let control = perms.iter().any(|x| x == "control");
    match m.as_str() {
        "GET" => {
            if READ_PATHS.contains(&p.as_str()) || READ_PREFIXES.iter().any(|x| p.starts_with(x)) {
                ok()
            } else {
                denied(403, "forbidden")
            }
        }
        "POST" => {
            if !CONTROL_PATHS.contains(&p.as_str()) {
                denied(403, "forbidden")
            } else if !control {
                denied(403, "control_not_allowed")
            } else {
                ok()
            }
        }
        "DELETE" => {
            if !DELETE_PATHS.contains(&p.as_str()) {
                denied(405, "method_not_allowed")
            } else if !control {
                denied(403, "control_not_allowed")
            } else {
                ok()
            }
        }
        _ => denied(405, "method_not_allowed"),
    }
}
