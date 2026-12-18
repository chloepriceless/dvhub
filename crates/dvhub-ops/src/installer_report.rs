//! Was der Installateur-Poll außer Lizenz und Fehlern mitschickt (Node `services/installer-portal-client.js` @84694cce):
//! `runtime` (`buildRuntimeInfo`), `support` (`buildSupportInfo`), `status` (Kompakt-Status, nur mit Pro) und `dayReport`
//! (`buildDayReport`, `takeDayReport`). Nur die Felder, die Node sendet.
//!
//! * Der Kompakt-Status kommt über den Port [`dvhub_core::ports::PortalCompactStatus`] aus dvhub-mobile (dieselbe
//!   Funktion wie für die App), die Tages-/Monats-Zusammenfassung über [`dvhub_core::ports::HistorySummaryRead`] aus
//!   dvhub-history. Ohne Umsetzung: `status` und `dayReport` null/weggelassen (Node ohne `historyApi`).
//! * Abweichung: `localDateIso` kennt nur Europe/Berlin und UTC ([`dvhub_core::time::LocalZone`], Workspace ohne
//!   `chrono`); jede andere `schedule.timezone` rechnet wie Berlin.

use crate::jsdate::iso;
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::time::LocalZone;
use serde_json::{Map, Value, json};
use std::sync::Mutex;

/// Node `DAY_REPORT_BACKLOG`.
pub const DAY_REPORT_BACKLOG: i64 = 31;

// ── runtime ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Node `buildRuntimeInfo(ctx)`: `{ kind, label, os, arch, version }`.
pub fn build_runtime_info(ctx: &Ctx) -> Value {
    let rt = runtime_detect();
    let version = dvhub_core::app_version::app_version(&ctx.paths.public_dir)
        .get("versionLabel")
        .filter(|v| truthy(Some(v)))
        .cloned()
        .unwrap_or(Value::Null);
    json!({
        "kind": rt.get("kind").cloned().unwrap_or(Value::Null),
        "label": rt.get("label").cloned().unwrap_or(Value::Null),
        "os": rt.get("os").cloned().unwrap_or(Value::Null),
        "arch": rt.get("arch").cloned().unwrap_or(Value::Null),
        "version": version,
    })
}

fn read_os_release() -> Option<String> {
    for p in ["/etc/os-release", "/usr/lib/os-release"] {
        let Ok(text) = std::fs::read_to_string(p) else { continue };
        if let Some(line) = text.lines().find_map(|l| l.strip_prefix("PRETTY_NAME=")) {
            let t = line.trim();
            let t = t.strip_prefix(['"', '\'']).unwrap_or(t);
            let t = t.strip_suffix(['"', '\'']).unwrap_or(t);
            let s = dvhub_config::js::utf16_prefix(t, 80);
            return (!s.is_empty()).then_some(s);
        }
    }
    None
}

/// Node `runtimeInfo()` (`runtime-info.js`, einmal je Prozess); gleiche Regeln wie `dvhub_api::runtime_info` (Kopie: Fach-
/// Crates hängen nicht voneinander ab).
fn runtime_detect() -> Value {
    static V: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            "windows" => "win32",
            o => o,
        };
        let arch = match std::env::consts::ARCH {
            "aarch64" => "arm64",
            "x86_64" => "x64",
            "x86" => "ia32",
            o => o,
        };
        let container = std::env::var("DVHUB_RUNTIME").ok().as_deref() == Some("container") || std::path::Path::new("/.dockerenv").exists();
        let os_name = if platform == "linux" {
            read_os_release()
        } else {
            let rel = std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default();
            Some(format!("{platform} {rel}").trim().to_string())
        };
        let virt = (!container && platform == "linux")
            .then(|| std::fs::read_to_string("/run/systemd/container").ok())
            .flatten()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        let label = if container {
            "Docker-Container".to_string()
        } else {
            let base = os_name.clone().unwrap_or_else(|| platform.to_string());
            match &virt {
                Some(v) => format!("{base} ({})", v.to_uppercase()),
                None => base,
            }
        };
        json!({ "kind": if container { "container" } else { "native" }, "label": label, "os": os_name, "arch": arch })
    })
    .clone()
}

// ── support ──────────────────────────────────────────────────────────────────────────────────────────────────────

/// Node `buildSupportInfo(ctx)`: öffentlicher Relay-Schlüssel, Zustand des Tunnels, Freigabe des Kunden; nie der private
/// Schlüssel, nie die Ausgabe von ssh (Code und fester Text).
pub fn build_support_info(ctx: &Ctx) -> Value {
    let Some(tun) = crate::support_tunnel::global() else { return Value::Null };
    let st = tun.status();
    let key = tun.public_key();
    let s = |k: &str| st.get(k);
    let open = s("open") == Some(&Value::Bool(true));
    let last_error = s("lastError").filter(|v| !v.is_null()).map(|v| to_js_string(Some(v))).unwrap_or_default();
    let web_port = u16::try_from(crate::support_tunnel::support_web_port()).unwrap_or(47822);
    let code = if st.get("open").is_some_and(|v| truthy(Some(v))) {
        None
    } else {
        crate::support_tunnel_codes::classify_tunnel_error(&last_error, web_port, &[22, 2222])
    };
    let at = s("lastErrorAt").map(|v| to_number(Some(v)));
    let or_null = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
    let relay = s("relay");
    let kget = |k: &str| key.as_ref().and_then(|o| o.get(k));
    let allow_tunnel = ctx.config.effective().pointer("/installerPortal/allowTunnel") == Some(&Value::Bool(true));
    json!({
        "allowTunnel": allow_tunnel,
        "pubkey": or_null(kget("pubkey")),
        "fingerprint": or_null(kget("fingerprint")),
        "provisioned": s("provisioned") == Some(&Value::Bool(true)),
        "capable": s("capable") != Some(&Value::Bool(false)),
        "loginUser": or_null(s("loginUser")),
        "shellAvailable": s("shellAvailable") != Some(&Value::Bool(false)),
        "shellReason": or_null(s("shellReason")),
        "shellPort": or_null(relay.and_then(|r| r.get("shellPort"))),
        "webPort": or_null(relay.and_then(|r| r.get("webPort"))),
        "open": open,
        "expiresAt": or_null(s("expiresAt")),
        "mode": or_null(s("mode")),
        "lastError": crate::support_tunnel_codes::tunnel_last_error_text(code, at).map_or(Value::Null, Value::from),
        "lastErrorCode": code.map_or(Value::Null, Value::from),
        "lastErrorAt": match (code, at) {
            (Some(_), Some(t)) if t.is_finite() && t > 0.0 => num(t),
            _ => Value::Null,
        },
        "portsSaved": s("portsVolatile") != Some(&Value::Bool(true)),
    })
}

// ── dayReport ────────────────────────────────────────────────────────────────────────────────────────────────────

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let (y, m, d) = dvhub_types::tz::civil_from_days(z);
    (y, i64::from(m), i64::from(d))
}

/// Bewusst nicht `dvhub_types::tz::days_from_civil`: Monat und Tag kommen hier ungeprüft aus dem Text (`2026-99-99`), und
/// diese Rechnung rollt Monate über 14 anders als die geprüfte Fassung.
fn days_from_civil_ungeprueft(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Node `localDateIso(ms, timeZone)` (`sv-SE`: `YYYY-MM-DD`).
pub fn local_date_iso(ms: i64, zone: LocalZone) -> String {
    let local = ms + zone.offset_ms(ms);
    let (y, m, d) = civil_from_days(local.div_euclid(86_400_000));
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_day(day: &str) -> Option<i64> {
    let b = day.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| day.get(r)?.parse::<i64>().ok();
    Some(days_from_civil_ungeprueft(n(0..4)?, n(5..7)?, n(8..10)?))
}

/// Node `addDaysIso(day, n)`.
pub fn add_days_iso(day: &str, n: i64) -> String {
    let (y, m, d) = civil_from_days(parse_day(day).unwrap_or(0) + n);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Node `nextReportDay(lastReported, yesterday)`: der Tag nach dem zuletzt gemeldeten, frühestens `DAY_REPORT_BACKLOG`
/// Tage zurück; beim ersten Mal nur „gestern“. `None` = aktuell.
pub fn next_report_day(last_reported: Option<&str>, yesterday: &str) -> Option<String> {
    let Some(last) = last_reported.filter(|l| !l.is_empty()) else { return Some(yesterday.to_string()) };
    if last >= yesterday {
        return None;
    }
    let floor = add_days_iso(yesterday, -(DAY_REPORT_BACKLOG - 1));
    let next = add_days_iso(last, 1);
    Some(if next < floor { floor } else { next })
}

use crate::ortsnetz::is_num;
fn num2(v: Option<&Value>) -> Value {
    if is_num(v) { num(((to_number(v) * 100.0) + 0.5).floor() / 100.0) } else { Value::Null }
}
fn num0(v: Option<&Value>) -> Value {
    if is_num(v) { num((to_number(v) + 0.5).floor()) } else { Value::Null }
}

/// Node `buildDayReport(ctx, day, { withMonth, nowMs })`; ohne Historie oder ohne Kennzahlen `None`.
pub async fn build_day_report(ctx: &Ctx, day: &str, with_month: bool, now_ms: i64) -> Option<Value> {
    let hist = ctx.ports.history_summary.get();
    let d = hist.summary("day", day).await;
    let m = if with_month { hist.summary("month", &format!("{}-01", day.get(..7)?)).await } else { None };
    let kpis = |v: &Option<Value>| v.as_ref().and_then(|b| b.get("kpis")).filter(|k| truthy(Some(k))).cloned();
    let dk = kpis(&d)?;
    let mk = kpis(&m);
    let g = |o: &Value, k: &str| o.get(k).cloned();
    let month = mk.as_ref().map_or(Value::Null, |mk| {
        let dv = g(mk, "dvRevenueEur").filter(|v| !v.is_null()).or_else(|| g(mk, "exportRevenueEur"));
        json!({
            "month": day.get(..7),
            "asOf": iso(now_ms),
            "dvRevenueEur": num2(dv.as_ref()),
            "exportRevenueEur": num2(mk.get("exportRevenueEur")),
            "marketPremiumEur": num2(mk.get("marketPremiumEur")),
            "exportKwh": num0(mk.get("exportKwh")),
            "dvRevenueCtKwh": num2(mk.get("dvRevenueCtKwh")),
        })
    });
    Some(json!({
        "day": day,
        "netEur": num2(dk.get("netEur")),
        "exportRevenueEur": num2(dk.get("exportRevenueEur")),
        "importCostEur": num2(dk.get("importCostEur")),
        "exportKwh": num2(dk.get("exportKwh")),
        "pvKwh": num2(dk.get("pvKwh")),
        "month": month,
    }))
}

#[derive(Default)]
struct ReportState {
    pending: Option<(String, Value)>,
    running: bool,
}
static REPORT: Mutex<ReportState> = Mutex::new(ReportState { pending: None, running: false });

fn rep() -> std::sync::MutexGuard<'static, ReportState> {
    REPORT.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Node `takeDayReport(sc)`: fertig gerechneten Bericht beilegen, sonst im Hintergrund anstoßen – der Poll wartet nie
/// darauf, der Bericht kommt mit dem nächsten.
pub fn take_day_report(ctx: &Ctx, sc: &Map<String, Value>) -> Option<Value> {
    let tz = ctx.config.effective().pointer("/schedule/timezone").and_then(Value::as_str).map(str::to_string);
    let zone = LocalZone::from_name(tz.as_deref());
    let now = ctx.clock.now_ms();
    // Kalendertag zurück – nicht „jetzt − 24 h“ (am Zeitumstellungstag wäre das zwischen 23 und 24 Uhr noch HEUTE).
    let yesterday = add_days_iso(&local_date_iso(now, zone), -1);
    let last = sc.get("lastDayReported").filter(|v| truthy(Some(v))).map(|v| to_js_string(Some(v)));
    let day = next_report_day(last.as_deref(), &yesterday)?;
    {
        let mut s = rep();
        if let Some((d, r)) = &s.pending
            && *d == day
        {
            return Some(r.clone());
        }
        if s.running {
            return None;
        }
        s.running = true;
    }
    // Monatswert beim neuesten Tag UND beim letzten Tag jedes abgeschlossenen Monats (sonst bliebe ein über den
    // Monatswechsel verpasster Monat dauerhaft unvollständig).
    let with_month = day == yesterday || add_days_iso(&day, 1).get(..7) != day.get(..7);
    let c = ctx.clone();
    tokio::spawn(async move {
        let r = build_day_report(&c, &day, with_month, now).await;
        let mut s = rep();
        if let Some(report) = r {
            s.pending = Some((day, report));
        }
        s.running = false;
    });
    None
}

/// Node `pendingReport = null` nach erfolgreicher Meldung.
pub fn clear_pending_report() {
    rep().pending = None;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letzter_tunnel_fehler_als_text_wie_node() {
        use crate::support_tunnel_codes::tunnel_last_error_text as t;
        assert_eq!(
            t(Some("disk_full"), Some(1_736_000_000_000.0)).as_deref(),
            Some("Speicher der Box voll (Versuch vom 2025-01-04 14:13 UTC)")
        );
        assert_eq!(t(Some("relay_unreachable"), None).as_deref(), Some("Relay nicht erreichbar (Zeitpunkt unbekannt)"));
        assert_eq!(t(Some("neu"), Some(0.0)).as_deref(), Some("Grund unbekannt (Zeitpunkt unbekannt)"));
        assert_eq!(t(None, Some(1.0)), None);
    }

    #[test]
    fn tage_wie_node() {
        assert_eq!(add_days_iso("2025-03-01", -1), "2025-02-28");
        assert_eq!(add_days_iso("2024-03-01", -1), "2024-02-29");
        assert_eq!(add_days_iso("2025-12-31", 1), "2026-01-01");
        // Erste Meldung: nur gestern; aktuell: nichts; Rückstand höchstens 31 Tage.
        assert_eq!(next_report_day(None, "2025-01-10").as_deref(), Some("2025-01-10"));
        assert_eq!(next_report_day(Some("2025-01-10"), "2025-01-10"), None);
        assert_eq!(next_report_day(Some("2025-01-08"), "2025-01-10").as_deref(), Some("2025-01-09"));
        assert_eq!(next_report_day(Some("2024-01-01"), "2025-01-10").as_deref(), Some("2024-12-11"));
        // 2025-03-30 23:30 UTC ist schon der 31. in Berlin (Sommerzeit ab 01:00 UTC).
        assert_eq!(local_date_iso(1_743_377_400_000, LocalZone::Berlin), "2025-03-31");
        assert_eq!(local_date_iso(1_743_377_400_000, LocalZone::Utc), "2025-03-30");
    }
}
