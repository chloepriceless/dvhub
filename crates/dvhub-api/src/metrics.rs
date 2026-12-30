//! Prometheus-Ausgabe `/api/metrics` (Node `routes-api.js` @84694cce, prom-client-Registry) – Besitz `dvhub-api`.
//!
//! Anwendungs-Instrumente wie Node (Namen, Hilfetexte, Label, Eimer), Ausgabeformat wie prom-client
//! (`# HELP`/`# TYPE`, Blöcke mit Leerzeile getrennt, Histogramm-Label `le` zuerst). Die Prozess-Reihen tragen wie in
//! Node das Präfix `dvhub_node_`; Rust liefert die `process_*`-Reihen von prom-client, die `nodejs_*`-Reihen
//! (Heap, Event-Loop, GC) gibt es nicht (Abweichung A12). Andere Pakete melden ihre Werte über die freien Funktionen
//! ([`meter_poll_duration_set`], …); bis `dvhub` sie in einen Port hebt, rufen sie diese Crate.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};

use dvhub_config::js::number_to_string;

/// Node `metricsRegistry.contentType`.
pub const CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Eimer von `dvhub_http_request_duration_seconds` (Node, fest).
pub const HTTP_BUCKETS: [f64; 7] = [0.005, 0.01, 0.05, 0.1, 0.5, 1.0, 5.0];

/// Node `AUDIT_LOG_EVENT_ALLOWLIST`.
pub const AUDIT_LOG_EVENT_ALLOWLIST: &[&str] = &[
    "token_rotated",
    "token_revoked",
    "config_exported",
    "config_persist_error",
    "history_import_started",
    "history_import_finished",
    "backfill_started",
    "backfill_finished",
    "vpn_config_uploaded",
    "widget_error",
    "uncaught_exception",
    "unhandled_rejection",
];

type Labels = Vec<(&'static str, String)>;

/// Reihen eines Instruments in Einfüge-Reihenfolge (wie prom-client).
#[derive(Default)]
struct Series<T> {
    order: Vec<Labels>,
    vals: HashMap<Labels, T>,
}

impl<T: Default> Series<T> {
    fn entry(&mut self, l: Labels) -> &mut T {
        if !self.vals.contains_key(&l) {
            self.order.push(l.clone());
        }
        self.vals.entry(l).or_default()
    }
    fn iter(&self) -> impl Iterator<Item = (&Labels, &T)> {
        self.order.iter().filter_map(|l| self.vals.get(l).map(|v| (l, v)))
    }
}

#[derive(Default, Clone)]
struct Hist {
    counts: [u64; HTTP_BUCKETS.len()],
    sum: f64,
    count: u64,
}

#[derive(Default)]
struct Registry {
    http_total: Series<f64>,
    http_duration: Series<Hist>,
    meter_poll_duration: f64,
    meter_poll_errors: f64,
    freeze_active: f64,
    optimizer_runs: Series<f64>,
    forecast_age: Series<f64>,
    audit_entries: Series<f64>,
}

fn reg() -> &'static Mutex<Registry> {
    static R: OnceLock<Mutex<Registry>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(Registry::default()))
}

fn with<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    f(&mut reg().lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Obergrenze verschiedener (Methode, Pfad)-Reihen; weitere Pfade zählen unter `/other`.
const MAX_HTTP_SERIES: usize = 256;

/// Node `matchRouteLabel(pathname)`: dynamische Kennungen auf feste Muster.
pub fn match_route_label(path: &str) -> String {
    const PATTERNS: [(&str, &str); 4] = [
        ("/api/devices/", "/api/devices/:id"),
        ("/api/forecast/", "/api/forecast/:id"),
        ("/api/control/events/", "/api/control/events/:id"),
        ("/api/optimizer/runs/", "/api/optimizer/runs/:id"),
    ];
    for (prefix, label) in PATTERNS {
        if let Some(rest) = path.strip_prefix(prefix)
            && !rest.is_empty()
            && !rest.contains('/')
        {
            return label.to_string();
        }
    }
    path.to_string()
}

/// Eine Anfrage zählen (Hülle, nach dem Senden der Antwort-Kopfzeilen).
pub fn observe_http(method: &str, route: &str, status: u16, duration_s: f64) {
    with(|r| {
        // Befund V-API7: Pfade und Methoden begrenzen, sonst wächst die Registry mit jeder neuen URL ohne Ende (Node hat dasselbe).
        let method = if ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"].contains(&method) { method } else { "OTHER" };
        let known = r.http_duration.vals.contains_key(&vec![("method", method.to_string()), ("route", route.to_string())]);
        let route = if known || r.http_duration.vals.len() < MAX_HTTP_SERIES { route } else { "/other" };
        *r.http_total.entry(vec![("method", method.to_string()), ("route", route.to_string()), ("status", status.to_string())]) += 1.0;
        let h = r.http_duration.entry(vec![("method", method.to_string()), ("route", route.to_string())]);
        for (i, b) in HTTP_BUCKETS.iter().enumerate() {
            if duration_s <= *b {
                h.counts[i] += 1;
            }
        }
        h.sum += duration_s;
        h.count += 1;
    });
}

/// Node `meterPollDurationSeconds.set(s)` (`dvhub-read`).
pub fn meter_poll_duration_set(s: f64) {
    with(|r| r.meter_poll_duration = s);
}
/// Node `meterPollErrorsTotal.inc()` (`dvhub-read`).
pub fn meter_poll_errors_inc() {
    with(|r| r.meter_poll_errors += 1.0);
}
/// Node `telemetryFreezeActive.set(0|1)` (`dvhub-watch`).
pub fn telemetry_freeze_active_set(active: bool) {
    with(|r| r.freeze_active = if active { 1.0 } else { 0.0 });
}
/// Node `optimizerRunsTotal.inc({ result })` (`dvhub-optimizer`).
pub fn optimizer_runs_inc(result: &str) {
    with(|r| *r.optimizer_runs.entry(vec![("result", result.to_string())]) += 1.0);
}
/// Node `forecastAgeSeconds.set({ model }, s)` (`dvhub-forecast`).
pub fn forecast_age_set(model: &str, s: f64) {
    with(|r| *r.forecast_age.entry(vec![("model", model.to_string())]) = s);
}
/// Node `auditLogEntriesTotal.inc({ event_type })` – nur für Ereignisse der Erlaubnisliste.
pub fn audit_log_entry(event: &str) {
    if AUDIT_LOG_EVENT_ALLOWLIST.contains(&event) {
        with(|r| *r.audit_entries.entry(vec![("event_type", event.to_string())]) += 1.0);
    }
}

fn esc(v: &str) -> String {
    v.replace('\\', "\\\\").replace('\n', "\\n").replace('"', "\\\"")
}

fn labels(l: &[(&str, String)]) -> String {
    if l.is_empty() {
        return String::new();
    }
    let inner: Vec<String> = l.iter().map(|(k, v)| format!("{k}=\"{}\"", esc(v))).collect();
    format!("{{{}}}", inner.join(","))
}

fn block(out: &mut Vec<String>, name: &str, help: &str, kind: &str, lines: &[String]) {
    let mut b = format!("# HELP {name} {help}\n# TYPE {name} {kind}\n");
    for l in lines {
        b.push_str(l);
        b.push('\n');
    }
    out.push(b);
}

fn simple(name: &str, v: f64) -> Vec<String> {
    vec![format!("{name} {}", number_to_string(v))]
}

fn series(name: &str, s: &Series<f64>) -> Vec<String> {
    s.iter().map(|(l, v)| format!("{name}{} {}", labels(l), number_to_string(*v))).collect()
}

/// Prozess-Werte (`/proc/self`), Node `collectDefaultMetrics` (nur die `process_*`-Reihen).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcStats {
    pub cpu_user_s: f64,
    pub cpu_system_s: f64,
    pub start_time_s: f64,
    pub resident_bytes: Option<f64>,
    pub virtual_bytes: Option<f64>,
    pub heap_bytes: Option<f64>,
    pub open_fds: Option<f64>,
    pub max_fds: Option<f64>,
}

/// Prozess-Werte lesen (Linux; anderswo nur die Startzeit).
pub fn read_proc_stats(start_time_s: f64) -> ProcStats {
    let mut p = ProcStats { start_time_s, ..ProcStats::default() };
    let tick = 100.0; // USER_HZ unter Linux
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat")
        && let Some(close) = stat.rfind(')')
    {
        let f: Vec<&str> = stat[close + 2..].split_whitespace().collect();
        // Felder ab 3 (state); utime = 14, stime = 15 → Index 11/12
        p.cpu_user_s = f.get(11).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) / tick;
        p.cpu_system_s = f.get(12).and_then(|x| x.parse::<f64>().ok()).unwrap_or(0.0) / tick;
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        let kb = |key: &str| {
            status
                .lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|r| r.split_whitespace().next())
                .and_then(|x| x.parse::<f64>().ok())
                .map(|v| v * 1024.0)
        };
        p.resident_bytes = kb("VmRSS:");
        p.virtual_bytes = kb("VmSize:");
        p.heap_bytes = kb("VmData:");
    }
    if let Ok(rd) = std::fs::read_dir("/proc/self/fd") {
        p.open_fds = Some(rd.count().saturating_sub(1) as f64);
    }
    if let Ok(limits) = std::fs::read_to_string("/proc/self/limits") {
        p.max_fds = limits
            .lines()
            .find(|l| l.starts_with("Max open files"))
            .and_then(|l| l.split_whitespace().nth(3))
            .and_then(|x| x.parse::<f64>().ok());
    }
    p
}

/// Die ganze Ausgabe (Node `metricsRegistry.metrics()` + angehängte `dvhub_uptime_seconds`-Zeilen).
pub fn render(proc: &ProcStats, uptime_s: f64) -> String {
    let mut out: Vec<String> = Vec::new();
    let pre = "dvhub_node_";
    block(
        &mut out,
        &format!("{pre}process_cpu_user_seconds_total"),
        "Total user CPU time spent in seconds.",
        "counter",
        &simple(&format!("{pre}process_cpu_user_seconds_total"), proc.cpu_user_s),
    );
    block(
        &mut out,
        &format!("{pre}process_cpu_system_seconds_total"),
        "Total system CPU time spent in seconds.",
        "counter",
        &simple(&format!("{pre}process_cpu_system_seconds_total"), proc.cpu_system_s),
    );
    block(
        &mut out,
        &format!("{pre}process_cpu_seconds_total"),
        "Total user and system CPU time spent in seconds.",
        "counter",
        &simple(&format!("{pre}process_cpu_seconds_total"), proc.cpu_user_s + proc.cpu_system_s),
    );
    block(
        &mut out,
        &format!("{pre}process_start_time_seconds"),
        "Start time of the process since unix epoch in seconds.",
        "gauge",
        &simple(&format!("{pre}process_start_time_seconds"), proc.start_time_s),
    );
    for (name, help, v) in [
        ("process_resident_memory_bytes", "Resident memory size in bytes.", proc.resident_bytes),
        ("process_virtual_memory_bytes", "Virtual memory size in bytes.", proc.virtual_bytes),
        ("process_heap_bytes", "Process heap size in bytes.", proc.heap_bytes),
        ("process_open_fds", "Number of open file descriptors.", proc.open_fds),
        ("process_max_fds", "Maximum number of open file descriptors.", proc.max_fds),
    ] {
        if let Some(v) = v {
            block(&mut out, &format!("{pre}{name}"), help, "gauge", &simple(&format!("{pre}{name}"), v));
        }
    }
    with(|r| {
        block(
            &mut out,
            "dvhub_http_requests_total",
            "Total HTTP requests, partitioned by method, route, status",
            "counter",
            &series("dvhub_http_requests_total", &r.http_total),
        );
        let mut hl = Vec::new();
        for (l, h) in r.http_duration.iter() {
            for (i, b) in HTTP_BUCKETS.iter().enumerate() {
                let mut ll: Vec<(&str, String)> = vec![("le", number_to_string(*b))];
                ll.extend(l.iter().cloned());
                hl.push(format!("dvhub_http_request_duration_seconds_bucket{} {}", labels(&ll), h.counts[i]));
            }
            let mut ll: Vec<(&str, String)> = vec![("le", "+Inf".into())];
            ll.extend(l.iter().cloned());
            hl.push(format!("dvhub_http_request_duration_seconds_bucket{} {}", labels(&ll), h.count));
            hl.push(format!("dvhub_http_request_duration_seconds_sum{} {}", labels(l), number_to_string(h.sum)));
            hl.push(format!("dvhub_http_request_duration_seconds_count{} {}", labels(l), h.count));
        }
        block(&mut out, "dvhub_http_request_duration_seconds", "HTTP request duration in seconds", "histogram", &hl);
        block(
            &mut out,
            "dvhub_meter_poll_duration_seconds",
            "Duration of the last successful meter poll",
            "gauge",
            &simple("dvhub_meter_poll_duration_seconds", r.meter_poll_duration),
        );
        block(
            &mut out,
            "dvhub_meter_poll_errors_total",
            "Total meter poll errors",
            "counter",
            &simple("dvhub_meter_poll_errors_total", r.meter_poll_errors),
        );
        block(
            &mut out,
            "dvhub_telemetry_freeze_active",
            "Frozen live telemetry detected by the freeze watchdog (1 = frozen)",
            "gauge",
            &simple("dvhub_telemetry_freeze_active", r.freeze_active),
        );
        block(
            &mut out,
            "dvhub_optimizer_runs_total",
            "Total optimizer runs by result",
            "counter",
            &series("dvhub_optimizer_runs_total", &r.optimizer_runs),
        );
        block(
            &mut out,
            "dvhub_forecast_age_seconds",
            "Age of the most recent forecast in seconds, by model",
            "gauge",
            &series("dvhub_forecast_age_seconds", &r.forecast_age),
        );
        block(
            &mut out,
            "dvhub_audit_log_entries_total",
            "Total audit_log entries written, by event_type (bounded allowlist)",
            "counter",
            &series("dvhub_audit_log_entries_total", &r.audit_entries),
        );
    });
    let mut s = out.join("\n");
    let _ = write!(
        s,
        "\n# HELP dvhub_uptime_seconds Process uptime in seconds\n# TYPE dvhub_uptime_seconds gauge\ndvhub_uptime_seconds {}\n",
        number_to_string(uptime_s)
    );
    s
}

/// Prozess-Startzeit (Unix-Sekunden), beim ersten Aufruf festgehalten.
fn start_time_s() -> f64 {
    static T: OnceLock<f64> = OnceLock::new();
    *T.get_or_init(|| {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        (now - crate::server_utils::uptime_s()).floor()
    })
}

pub fn routes(_ctx: &dvhub_core::Ctx) -> Vec<dvhub_core::RouteDef> {
    use dvhub_core::http::{AuthClass, PathMatch, RouteDef, handler};
    vec![
        RouteDef::new("P15", http::Method::GET, PathMatch::Exact("/api/metrics"), AuthClass::LanOrToken, handler(metrics_route))
            .lan_group("status"),
    ]
}

async fn metrics_route(_req: dvhub_core::http::Request, ctx: dvhub_core::Ctx) -> dvhub_core::http::Response {
    // Node `polling.js:1778`: Freeze-Anzeige je Poll-Takt aus `state.victron.freeze.active`; hier beim Abruf aus der Scheibe.
    let frozen = ctx
        .state
        .get(dvhub_core::state::Slice::Victron)
        .get("freeze")
        .and_then(|f| f.get("active"))
        .is_some_and(|a| a == &serde_json::Value::Bool(true));
    telemetry_freeze_active_set(frozen);
    let body = render(&read_proc_stats(start_time_s()), crate::server_utils::uptime_s());
    let len = body.len();
    let mut r = dvhub_core::http::text(http::StatusCode::OK, body);
    r.headers_mut().insert(http::header::CONTENT_TYPE, http::HeaderValue::from_static(CONTENT_TYPE));
    r.headers_mut().insert(http::header::CONTENT_LENGTH, http::HeaderValue::from(len));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routen_label_begrenzt() {
        assert_eq!(match_route_label("/api/devices/abc"), "/api/devices/:id");
        assert_eq!(match_route_label("/api/devices/a/b"), "/api/devices/a/b");
        assert_eq!(match_route_label("/api/devices/"), "/api/devices/");
        assert_eq!(match_route_label("/api/status"), "/api/status");
    }

    /// Befund V-API7: beliebig viele verschiedene Pfade dürfen die Registry nicht unbegrenzt wachsen lassen.
    /// Beide Prüfungen in einem Test: Sie teilen sich das Register, und die zweite füllt es.
    #[test]
    fn format_wie_prom_client_und_begrenzte_reihen() {
        format_wie_prom_client();
        unbekannte_pfade_wachsen_nicht_ohne_ende();
    }

    fn unbekannte_pfade_wachsen_nicht_ohne_ende() {
        for i in 0..2000 {
            observe_http("GET", &format!("/zufall/{i}"), 404, 0.001);
            observe_http(&format!("M{i}"), "/api/status", 200, 0.001);
        }
        let (n_dur, n_tot) = with(|r| (r.http_duration.vals.len(), r.http_total.vals.len()));
        assert!(n_dur <= MAX_HTTP_SERIES + 16, "Dauer-Reihen: {n_dur}");
        assert!(n_tot <= 4 * MAX_HTTP_SERIES, "Zähler-Reihen: {n_tot}");
    }

    fn format_wie_prom_client() {
        observe_http("GET", "/p15-test", 200, 0.007);
        audit_log_entry("token_rotated");
        audit_log_entry("nicht_erlaubt");
        let s = render(&ProcStats { start_time_s: 1.5, ..ProcStats::default() }, 12.25);
        assert!(s.starts_with("# HELP dvhub_node_process_cpu_user_seconds_total Total user CPU time spent in seconds.\n# TYPE dvhub_node_process_cpu_user_seconds_total counter\ndvhub_node_process_cpu_user_seconds_total 0\n\n"));
        assert!(s.contains("dvhub_http_requests_total{method=\"GET\",route=\"/p15-test\",status=\"200\"} 1\n"));
        assert!(s.contains("dvhub_http_request_duration_seconds_bucket{le=\"0.005\",method=\"GET\",route=\"/p15-test\"} 0\ndvhub_http_request_duration_seconds_bucket{le=\"0.01\",method=\"GET\",route=\"/p15-test\"} 1\n"));
        assert!(s.contains("dvhub_http_request_duration_seconds_bucket{le=\"+Inf\",method=\"GET\",route=\"/p15-test\"} 1\ndvhub_http_request_duration_seconds_sum{method=\"GET\",route=\"/p15-test\"} 0.007\n"));
        assert!(s.contains("# TYPE dvhub_meter_poll_errors_total counter\ndvhub_meter_poll_errors_total 0\n\n"));
        assert!(s.contains("dvhub_audit_log_entries_total{event_type=\"token_rotated\"} 1\n"));
        assert!(!s.contains("nicht_erlaubt"));
        assert!(
            s.contains("# TYPE dvhub_optimizer_runs_total counter\n\n# HELP dvhub_forecast_age_seconds"),
            "leere Label-Reihe: nur Kopf"
        );
        assert!(s.ends_with(
            " 1\n\n# HELP dvhub_uptime_seconds Process uptime in seconds\n# TYPE dvhub_uptime_seconds gauge\ndvhub_uptime_seconds 12.25\n"
        ));
    }
}
