//! PV-Strings / Solar-Logger (Node `services/pv-strings/index.js` @84694cce): Erzeugung je String/Tracker aus VRM
//! (Victron-MPPT, Attribut `PVP<n>`) und der Fronius-Solar-API holen, als 5-Minuten-Mittel speichern
//! (`timeseries_samples`, `pv_string_<id>_w`, Scope `history`, 300 s, W), Gruppen addieren, Übersicht und
//! pvnode-CSV. Dazu die SunSpec-M160-Reihen je MPPT (`pv_mppt_<n>_w`, 15-min-kWh in `energy_slots_15m`) nur lesend.
//!
//! Ablage über Ports wie Node `ctx.telemetryStore`: `writeSamples` → `ctx.ports.price_store`, `querySeries` →
//! `ctx.ports.telemetry_query`; `readMaterializedSeries` und `seriesStats` haben keinen Port – das SQL steht hier
//! (Text aus `telemetry-store-pg.js` 1311/2218). Abrufe: VRM über `ctx.http.internet`, der Fronius über
//! `ctx.http.lan` (nur Heimnetz-Ziele, [`normalize_fronius_host`]).

use crate::history_import::{FetchFailure, FetchReply, VRM_API_BASE, form_enc, uri_enc};
use async_trait::async_trait;
use dvhub_config::js::{js_key_order, num, prop, to_js_string, to_number, truthy, utf16_prefix};
use dvhub_core::ports::VrmSiteResolver;
use dvhub_types::js::math_round;
use dvhub_types::jsdate::{date_parse, iso};
use dvhub_types::zones;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

pub const PV_STRING_SERIES_PREFIX: &str = "pv_string_";
pub const PV_MPPT_SERIES_PREFIX: &str = "pv_mppt_";
/// 5-Minuten-Raster der String-Reihen.
pub const SLOT_S: i64 = 300;
const SLOT_15M_S: f64 = 900.0;
const DAY_S: i64 = 86_400;
const DAY_MS: i64 = DAY_S * 1000;
const COVERAGE_TAIL_DAYS: i64 = 3;
const COVERAGE_MAX_AGE_MS: i64 = 24 * 3600 * 1000;
const DAILY_CACHE_MAX_AGE_MS: i64 = 6 * 3600 * 1000;
pub const PV_STRING_KINDS: [&str; 2] = ["victron_vrm_tracker", "fronius_mppt"];
pub const RETRY_DELAYS_MS: [u64; 4] = [15_000, 30_000, 60_000, 120_000];
pub const NO_SOURCES: &str = "keine Strings konfiguriert";
pub const VRM_MISSING: &str = "VRM-Zugang fehlt (Integrationen → VRM Cloud)";
const BERLIN: &str = "Europe/Berlin";

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn series_key_for(id: &str) -> String {
    format!("{PV_STRING_SERIES_PREFIX}{id}_w")
}

/// `/^[a-z0-9][a-z0-9_-]{0,31}$/`.
fn id_ok(id: &str) -> bool {
    let b = id.as_bytes();
    let first = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 32 && first(b[0]) && b[1..].iter().all(|&c| first(c) || c == b'_' || c == b'-')
}

/// `HOST_RE` (Name oder IPv4, optional `:port`, ohne Schema/Pfad); `h` ist schon klein geschrieben.
fn host_ok(h: &str) -> bool {
    let (name, port) = match h.split_once(':') {
        Some((a, p)) => (a, Some(p)),
        None => (h, None),
    };
    if let Some(p) = port
        && (p.is_empty() || p.len() > 5 || !p.bytes().all(|c| c.is_ascii_digit()))
    {
        return false;
    }
    let b = name.as_bytes();
    let alnum = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 253 && alnum(b[0]) && alnum(b[b.len() - 1]) && b.iter().all(|&c| alnum(c) || c == b'.' || c == b'-')
}

/// `isLanTarget`: private IPv4 (RFC1918, 169.254/16) oder LAN-Name (ein Wort oder `.local`, `.lan`, `.home`,
/// `.home.arpa`, `.internal`, `.fritz.box`, `.box`), nie `localhost`.
fn is_lan_target(hostname: &str) -> bool {
    let parts: Vec<&str> = hostname.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|c| c.is_ascii_digit())) {
        let n: Vec<u32> = parts.iter().map(|p| p.parse().unwrap_or(999)).collect();
        if n.iter().any(|&x| x > 255) {
            return false;
        }
        let (a, b) = (n[0], n[1]);
        return a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168) || (a == 169 && b == 254);
    }
    if hostname == "localhost" {
        return false;
    }
    let one_label = !hostname.is_empty() && hostname.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    one_label
        || [".local", ".lan", ".home", ".home.arpa", ".internal", ".fritz.box", ".box"]
            .iter()
            .any(|s| hostname.len() > s.len() && hostname.ends_with(s))
}

/// `normalizeFroniusHost(v)`: Heimnetz-Adresse klein geschrieben oder `None`.
pub fn normalize_fronius_host(v: Option<&Value>) -> Option<String> {
    let raw = if truthy(v) { to_js_string(v) } else { String::new() };
    let h = dvhub_config::js::trim(&raw).to_lowercase();
    if !host_ok(&h) {
        return None;
    }
    let bare = match h.rsplit_once(':') {
        Some((a, p)) if !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()) => a,
        _ => h.as_str(),
    };
    is_lan_target(bare).then_some(h)
}

/// Art einer Reihe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Vrm,
    Fronius,
    Group,
}

/// Ein String (VRM-Tracker, Fronius-MPPT) oder eine Gruppe, bereinigt.
#[derive(Debug, Clone)]
pub struct PvSource {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub kwp: Option<f64>,
    pub series_key: String,
    pub instance: f64,
    pub tracker: f64,
    pub host: String,
    pub mppt: f64,
    pub members: Vec<String>,
}

impl PvSource {
    pub fn kind_str(&self) -> &'static str {
        match self.kind {
            Kind::Vrm => "victron_vrm_tracker",
            Kind::Fronius => "fronius_mppt",
            Kind::Group => "group",
        }
    }
    /// Objekt wie in Node (Schlüssel-Reihenfolge der Spread-Ausdrücke).
    pub fn to_json(&self) -> Map<String, Value> {
        let kwp = self.kwp.map_or(Value::Null, num);
        let v = match self.kind {
            Kind::Vrm => json!({ "id": self.id, "label": self.label, "kind": self.kind_str(), "kwp": kwp,
                                 "seriesKey": self.series_key, "instance": num(self.instance), "tracker": num(self.tracker) }),
            Kind::Fronius => json!({ "id": self.id, "label": self.label, "kind": self.kind_str(), "kwp": kwp,
                                     "seriesKey": self.series_key, "host": self.host, "mppt": num(self.mppt) }),
            Kind::Group => json!({ "id": self.id, "label": self.label, "kind": "group", "members": self.members,
                                   "kwp": kwp, "seriesKey": self.series_key }),
        };
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }
}

fn label_of(v: Option<&Value>, id: &str) -> String {
    let s = if truthy(v) { to_js_string(v) } else { id.to_string() };
    utf16_prefix(&s, 80)
}

fn list_at<'a>(cfg: &'a Value, key: &str) -> &'a [Value] {
    cfg.get("pvStrings").and_then(|p| p.get(key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn lower_id(v: Option<&Value>) -> String {
    (if truthy(v) { to_js_string(v) } else { String::new() }).to_lowercase()
}

/// `resolvePvStringSources(cfg)`: konfigurierte Quellen, unbrauchbare fallen weg.
pub fn resolve_pv_string_sources(cfg: &Value) -> Vec<PvSource> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for s in list_at(cfg, "sources") {
        if !s.is_object() {
            continue;
        }
        let id = lower_id(s.get("id"));
        if !id_ok(&id) || seen.contains(&id) {
            continue;
        }
        let kwp = to_number(s.get("kwp"));
        let mut src = PvSource {
            label: label_of(s.get("label"), &id),
            kind: Kind::Vrm,
            kwp: (kwp > 0.0).then_some(kwp),
            series_key: series_key_for(&id),
            id: id.clone(),
            instance: 0.0,
            tracker: 0.0,
            host: String::new(),
            mppt: 0.0,
            members: Vec::new(),
        };
        let int = |x: f64| x.is_finite() && x.fract() == 0.0;
        match s.get("kind").and_then(Value::as_str) {
            Some("victron_vrm_tracker") => {
                let (instance, tracker) = (to_number(s.get("instance")), to_number(s.get("tracker")));
                if !int(instance) || instance < 0.0 || !int(tracker) || !(0.0..=7.0).contains(&tracker) {
                    continue;
                }
                src.instance = instance + 0.0;
                src.tracker = tracker + 0.0;
            }
            Some("fronius_mppt") => {
                let host = normalize_fronius_host(s.get("host"));
                let mppt = to_number(s.get("mppt"));
                let Some(host) = host else { continue };
                if !int(mppt) || !(1.0..=4.0).contains(&mppt) {
                    continue;
                }
                src.kind = Kind::Fronius;
                src.host = host;
                src.mppt = mppt;
            }
            _ => continue,
        }
        seen.insert(id);
        out.push(src);
    }
    out
}

/// `resolvePvStringGroups(cfg, sources)`: Summen mehrerer Strings (mindestens zwei bekannte Mitglieder).
pub fn resolve_pv_string_groups(cfg: &Value, sources: &[PvSource]) -> Vec<PvSource> {
    let mut seen: HashSet<String> = sources.iter().map(|s| s.id.clone()).collect();
    let mut out = Vec::new();
    for g in list_at(cfg, "groups") {
        if !g.is_object() {
            continue;
        }
        let id = lower_id(g.get("id"));
        if !id_ok(&id) || seen.contains(&id) {
            continue;
        }
        let mut members: Vec<String> = Vec::new();
        for m in g.get("members").and_then(Value::as_array).map_or(&[][..], Vec::as_slice) {
            let m = to_js_string(Some(m)).to_lowercase();
            if !members.contains(&m) {
                members.push(m);
            }
        }
        members.retain(|m| sources.iter().any(|s| &s.id == m));
        if members.len() < 2 {
            continue;
        }
        seen.insert(id.clone());
        let kwps: Vec<Option<f64>> = members.iter().map(|m| sources.iter().find(|s| &s.id == m).and_then(|s| s.kwp)).collect();
        let kwp = kwps
            .iter()
            .all(|k| k.is_some_and(|x| x > 0.0))
            .then(|| math_round(kwps.iter().map(|k| k.unwrap_or(0.0)).fold(0.0, |a, b| a + b) * 100.0) / 100.0);
        out.push(PvSource {
            label: label_of(g.get("label"), &id),
            kind: Kind::Group,
            kwp,
            series_key: series_key_for(&id),
            id,
            instance: 0.0,
            tracker: 0.0,
            host: String::new(),
            mppt: 0.0,
            members,
        });
    }
    out
}

/// Ein 5-Minuten-Wert (`slotStartS`, `avgW`, `n`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slot {
    pub slot_start_s: f64,
    pub avg_w: f64,
    pub n: f64,
}

/// `aggregateToSlots(points)`: 1-Minuten-Punkte `[[unixSec, W], …]` → 5-Minuten-Mittel; ein Slot zählt ab halber
/// Belegung (aus dem kleinsten Punktabstand geschätzt).
pub fn aggregate_to_slots(points: &[Value]) -> Vec<Slot> {
    let slot_s = SLOT_S as f64;
    let mut pts: Vec<(f64, f64)> = points
        .iter()
        .filter_map(|p| {
            let a = p.as_array()?;
            let (t, w) = (to_number(a.first()), to_number(a.get(1)));
            (t.is_finite() && w.is_finite()).then_some((t, w))
        })
        .collect();
    pts.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    if pts.is_empty() {
        return Vec::new();
    }
    let mut step = slot_s;
    for w in pts.windows(2) {
        let d = w[1].0 - w[0].0;
        if d > 0.0 && d < step {
            step = d;
        }
    }
    let needed = ((slot_s / step) * 0.5).floor().max(1.0);
    let mut out = Vec::new();
    let mut cur: Option<(f64, f64, f64)> = None;
    let flush = |c: Option<(f64, f64, f64)>, out: &mut Vec<Slot>| {
        if let Some((slot, sum, n)) = c
            && n >= needed
        {
            out.push(Slot { slot_start_s: slot, avg_w: math_round(sum / n).max(0.0) + 0.0, n });
        }
    };
    for (ts, w) in pts {
        let slot = (ts / slot_s).floor() * slot_s;
        match &mut cur {
            Some((s, sum, n)) if *s == slot => {
                *sum += w;
                *n += 1.0;
            }
            _ => {
                flush(cur.take(), &mut out);
                cur = Some((slot, w, 1.0));
            }
        }
    }
    flush(cur, &mut out);
    out
}

/// `isoWithOffset(ms, timeZone)`: `2026-06-01T12:00:00+02:00` in der Anlagen-Zone (Zonen wie `dvhub_types::zones`).
pub fn iso_with_offset(ms: f64, tz: &str) -> String {
    let t = ms.trunc() as i64;
    let off = zones::offset_ms(t, tz);
    let local = t + off;
    let (y, mo, d) = dvhub_types::tz::civil_from_days(local.div_euclid(DAY_MS));
    let sod = local.rem_euclid(DAY_MS) / 1000;
    let om = off / 60_000;
    let sign = if om < 0 { '-' } else { '+' };
    format!("{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}", sod / 3600, sod % 3600 / 60, sod % 60, om.abs() / 60, om.abs() % 60)
}

/// `localDate(unixS, tz)`.
pub fn local_date(unix_s: f64, tz: &str) -> String {
    iso_with_offset(unix_s * 1000.0, tz)[..10].to_string()
}

/// `localMidnightS(date, tz)`.
pub fn local_midnight_s(date: &str, tz: &str) -> f64 {
    zones::local_midnight(date, tz).map_or(f64::NAN, |(ms, _)| (ms / 1000) as f64)
}

/// `shiftDate(date, days)`.
pub fn shift_date(date: &str, days: i64) -> String {
    zones::add_days(date, days).unwrap_or_default()
}

/// `buildPvnodeCsv(rows, {timeZone})`: Kopf + `zeit;watt` je Zeile (`ms` = `Date.parse(r.ts)`, `w` = `Number(r.value)`).
pub fn build_pvnode_csv(rows: &[(Option<i64>, f64)], tz: &str) -> String {
    let mut out = String::from("timestamp;pv_power\n");
    for (ms, w) in rows {
        let Some(ms) = ms else { continue };
        if !w.is_finite() {
            continue;
        }
        out.push_str(&iso_with_offset(*ms as f64, tz));
        out.push(';');
        out.push_str(&dvhub_config::js::number_to_string(math_round(*w).max(0.0) + 0.0));
        out.push('\n');
    }
    out
}

pub fn mppt_series_key(n: f64) -> String {
    format!("{PV_MPPT_SERIES_PREFIX}{}_w", dvhub_config::js::number_to_string(n))
}

/// `isMpptModule(n)`: ganze Zahl 1..999.
pub fn is_mppt_module(v: f64) -> bool {
    v.is_finite() && v.fract() == 0.0 && (1.0..=999.0).contains(&v)
}

/// `slotKwhToAvgW(kWh, slotSeconds)`.
pub fn slot_kwh_to_avg_w(kwh: f64, slot_seconds: f64) -> f64 {
    if !kwh.is_finite() || slot_seconds.is_nan() || slot_seconds <= 0.0 {
        return 0.0;
    }
    (kwh * 3_600_000.0) / slot_seconds
}

/// `buildMpptPvnodeCsv(slotRows, {timeZone})` aus Zeilen `{ts, kWh}`.
pub fn build_mppt_pvnode_csv(rows: &[Value], tz: &str) -> String {
    let r: Vec<(Option<i64>, f64)> =
        rows.iter().map(|r| (ts_of(r.get("ts")), slot_kwh_to_avg_w(to_number(r.get("kWh")), SLOT_15M_S))).collect();
    build_pvnode_csv(&r, tz)
}

/// `Date.parse(x)` für Zeilenstempel (ISO-Text).
fn ts_of(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => date_parse(s),
        _ => None,
    }
}

// ── Abrufe ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// HTTP-GET der Abrufe; `lan` = Gerät im Heimnetz (Fronius), sonst Internet (VRM).
#[async_trait]
pub trait PvFetch: Send + Sync {
    async fn get(&self, url: &str, headers: &[(&str, String)], timeout_ms: u64, lan: bool) -> Result<FetchReply, FetchFailure>;
}

/// Abrufe über `ctx.http`.
pub struct HttpPvFetch(pub dvhub_core::OutboundHttp);

#[async_trait]
impl PvFetch for HttpPvFetch {
    async fn get(&self, url: &str, headers: &[(&str, String)], timeout_ms: u64, lan: bool) -> Result<FetchReply, FetchFailure> {
        let fail = |m: String| FetchFailure { code: None, timeout: false, message: m };
        let rb = if lan { self.0.lan(http::Method::GET, url) } else { self.0.internet(http::Method::GET, url) };
        let mut rb = rb.map_err(|e| fail(e.to_string()))?;
        for (k, v) in headers {
            rb = rb.header(*k, v.as_str());
        }
        rb = rb.timeout(std::time::Duration::from_millis(timeout_ms));
        let err = |timeout: bool| {
            if timeout {
                FetchFailure { code: None, timeout: true, message: "The operation was aborted due to timeout".into() }
            } else {
                fail("fetch failed".into())
            }
        };
        let res = rb.send().await.map_err(|e| err(e.is_timeout()))?;
        let status = res.status().as_u16();
        let text = res.text().await.map_err(|e| err(e.is_timeout()))?;
        Ok(FetchReply { status, text })
    }
}

/// Fehlschlag eines Abrufs (`{ok:false, error, status?}`).
#[derive(Debug, Clone, PartialEq)]
pub struct Fail {
    pub error: String,
    pub status: Option<u16>,
}

impl Fail {
    fn msg(e: impl Into<String>) -> Self {
        Self { error: e.into(), status: None }
    }
    fn to_json(&self) -> Value {
        let mut v = json!({ "ok": false, "error": self.error });
        if let Some(s) = self.status {
            v["status"] = json!(s);
        }
        v
    }
}

fn ok_status(s: u16) -> bool {
    (200..300).contains(&s)
}

fn body_json(r: &FetchReply) -> Value {
    serde_json::from_str(&r.text).unwrap_or(Value::Null)
}

/// `Object.entries(v)` für Objekte (JS-Reihenfolge) und Arrays.
fn entries(v: Option<&Value>) -> Vec<(String, &Value)> {
    match v {
        Some(Value::Object(m)) => js_key_order(m).into_iter().map(|(k, v)| (k.clone(), v)).collect(),
        Some(Value::Array(a)) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        _ => Vec::new(),
    }
}

/// `fetchVrmTrackers`: ein VRM-Graph-Abruf für mehrere Tracker eines Ladereglers → Punkte je Tracker.
pub async fn fetch_vrm_trackers(
    fetch: &dyn PvFetch,
    site_id: &str,
    token: &str,
    instance: f64,
    trackers: &[f64],
    start_s: f64,
    end_s: f64,
) -> Result<Vec<(u8, Vec<Value>)>, Fail> {
    let ns = dvhub_config::js::number_to_string;
    let mut q: Vec<String> =
        trackers.iter().map(|t| format!("{}={}", form_enc("attributeCodes[]"), form_enc(&format!("PVP{}", ns(*t))))).collect();
    q.push(format!("instance={}", form_enc(&ns(instance))));
    q.push(format!("start={}", form_enc(&ns(start_s))));
    q.push(format!("end={}", form_enc(&ns(end_s))));
    let url = format!("{VRM_API_BASE}/v2/installations/{}/widgets/Graph?{}", uri_enc(site_id), q.join("&"));
    let headers = [("accept", "application/json".to_string()), ("x-authorization", format!("Token {token}"))];
    let res = fetch.get(&url, &headers, 30_000, false).await.map_err(|e| Fail::msg(e.message))?;
    if !ok_status(res.status) {
        return Err(Fail { error: format!("VRM HTTP {}", res.status), status: Some(res.status) });
    }
    let body = body_json(&res);
    let rec = body.get("records");
    if !truthy(body.get("success")) || !truthy(rec) {
        return Err(Fail::msg("VRM: unerwartete Antwort"));
    }
    let mut by: Vec<(u8, Vec<Value>)> = Vec::new();
    let meta = rec.and_then(|r| r.get("meta")).filter(|m| truthy(Some(m)));
    for (attr, m) in entries(meta) {
        let code = m.get("code");
        let code = if truthy(code) { to_js_string(code) } else { String::new() };
        let b = code.as_bytes();
        if !(b.len() == 4 && code.starts_with("PVP") && b[3].is_ascii_digit()) {
            continue;
        }
        let t = b[3] - b'0';
        let data = prop(rec.and_then(|r| r.get("data")), &attr).and_then(Value::as_array).cloned().unwrap_or_default();
        match by.iter_mut().find(|(x, _)| *x == t) {
            Some(e) => e.1 = data,
            None => by.push((t, data)),
        }
    }
    Ok(by)
}

/// `fetchFroniusDay`: Fronius-Archiv eines Tages → 5-Minuten-Leistung je MPPT (Stempel = Intervallende; vor dem
/// ersten und – ist der Tag vorbei – nach dem letzten Wert 0 W).
pub async fn fetch_fronius_day(
    fetch: &dyn PvFetch,
    host: &str,
    mppts: &[f64],
    date: &str,
    tz: &str,
    now_s: f64,
) -> Result<Vec<(f64, Vec<Slot>)>, Fail> {
    let ns = dvhub_config::js::number_to_string;
    let mut q = vec!["Scope=System".to_string(), format!("StartDate={}", form_enc(date)), format!("EndDate={}", form_enc(date))];
    for m in mppts {
        q.push(format!("Channel={}", form_enc(&format!("Current_DC_String_{}", ns(*m)))));
        q.push(format!("Channel={}", form_enc(&format!("Voltage_DC_String_{}", ns(*m)))));
    }
    let url = format!("http://{host}/solar_api/v1/GetArchiveData.cgi?{}", q.join("&"));
    let res = fetch
        .get(&url, &[("accept", "application/json".to_string())], 30_000, true)
        .await
        .map_err(|e| Fail::msg(format!("Fronius {host}: {}", e.message)))?;
    if !ok_status(res.status) {
        return Err(Fail::msg(format!("Fronius {host}: HTTP {}", res.status)));
    }
    let body = body_json(&res);
    let status = body.get("Head").and_then(|h| h.get("Status"));
    let code = status.and_then(|s| s.get("Code"));
    if !code.and_then(Value::as_f64).is_some_and(|c| c == 0.0) {
        let reason = status.and_then(|s| s.get("Reason"));
        let r = if truthy(reason) { to_js_string(reason) } else { "unerwartete Antwort".into() };
        return Err(Fail::msg(format!("Fronius {host}: {r}")));
    }
    let day_start = local_midnight_s(date, tz);
    let day_end = local_midnight_s(&shift_date(date, 1), tz);
    let slot_s = SLOT_S as f64;
    let mut by: Vec<(f64, Vec<Slot>)> = mppts.iter().map(|m| (*m, Vec::new())).collect();
    let data = body.get("Body").and_then(|b| b.get("Data")).filter(|d| truthy(Some(d)));
    for (_, node) in entries(data) {
        let start = match node.get("Start") {
            None => f64::NAN,
            Some(s) => date_parse(&to_js_string(Some(s))).map_or(f64::NAN, |ms| ms as f64 / 1000.0),
        };
        let ch = node.get("Data").filter(|d| truthy(Some(d)));
        for (m, slots) in &mut by {
            let m_s = ns(*m);
            let values =
                |k: String| prop(ch, &k).and_then(|c| c.get("Values")).filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}));
            let cur = values(format!("Current_DC_String_{m_s}"));
            let volt = values(format!("Voltage_DC_String_{m_s}"));
            for (k, a) in entries(Some(&cur)) {
                let v = prop(Some(&volt), &k);
                let (a, v) = (to_number(Some(a)), to_number(v));
                if !a.is_finite() || !v.is_finite() || !start.is_finite() {
                    continue;
                }
                let end = start + dvhub_config::js::string_to_number(&k);
                let slot_start = ((end - slot_s) / slot_s).floor() * slot_s;
                slots.push(Slot { slot_start_s: slot_start, avg_w: math_round(a * v).max(0.0) + 0.0, n: 1.0 });
            }
        }
    }
    let day_done = if now_s.is_finite() { now_s >= day_end } else { true };
    for (_, slots) in &mut by {
        if slots.is_empty() {
            continue;
        }
        let mut have: BTreeMap<i64, Slot> = BTreeMap::new();
        for s in slots.iter() {
            if s.slot_start_s.is_finite() {
                have.insert(s.slot_start_s as i64, *s);
            }
        }
        let (Some(first), Some(last)) = (have.keys().next().copied(), have.keys().next_back().copied()) else { continue };
        let mut t = day_start;
        while t < day_end {
            let ti = t as i64;
            if !have.contains_key(&ti) && (ti < first || (day_done && ti > last)) {
                have.insert(ti, Slot { slot_start_s: t, avg_w: 0.0, n: 0.0 });
            }
            t += slot_s;
        }
        *slots = have.into_values().collect();
    }
    Ok(by)
}

/// `discoverFroniusMppts({host})`: MPPT-Eingänge (`Nameplate.cnt-dc`) und aktuelle Leistung je Eingang.
pub async fn discover_fronius_mppts(fetch: &dyn PvFetch, host: Option<&Value>) -> Value {
    let Some(h) = normalize_fronius_host(host) else { return json!({ "ok": false, "error": "ungueltige Adresse" }) };
    let res = match fetch
        .get(&format!("http://{h}/components/inverter/readable"), &[("accept", "application/json".into())], 20_000, true)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return json!({ "ok": false, "error": format!("Fronius {h} nicht erreichbar ({}) — nachts schlaeft der Wechselrichter", e.message) });
        }
    };
    if !ok_status(res.status) {
        return json!({ "ok": false, "error": format!("Fronius {h}: HTTP {}", res.status) });
    }
    let body = body_json(&res);
    let data = body.get("Body").and_then(|b| b.get("Data")).filter(|d| truthy(Some(d)));
    let dev = entries(data).into_iter().next().map(|(_, v)| v.clone());
    let Some(dev) = dev.filter(|d| truthy(Some(d))) else {
        return json!({ "ok": false, "error": format!("Fronius {h}: keine Wechselrichterdaten") });
    };
    let cnt = to_number(dev.get("attributes").and_then(|a| prop(Some(a), "Nameplate.cnt-dc")));
    let cnt = if cnt.is_nan() || cnt == 0.0 { 2.0 } else { cnt };
    let count = cnt.clamp(1.0, 4.0);
    let mut mppts = Vec::new();
    let mut m = 1.0;
    while m <= count {
        let key = format!("Power_DC_String_{}", dvhub_config::js::number_to_string(m));
        let p = to_number(dev.get("channels").and_then(|c| prop(Some(c), &key)));
        mppts.push(json!({ "host": h, "mppt": num(m), "powerW": if p.is_finite() { num(math_round(p)) } else { Value::Null } }));
        m += 1.0;
    }
    json!({ "ok": true, "host": h, "mppts": mppts })
}

/// `discoverVrmTrackers({creds})`: Tracker aus der VRM-Diagnose (`PVn<n>` Name, `PVe<n>` aktiv). `Err` = Node wirft.
pub async fn discover_vrm_trackers(fetch: &dyn PvFetch, site_id: &str, token: &str) -> Result<Value, String> {
    let url = format!("{VRM_API_BASE}/v2/installations/{}/diagnostics?count=1000", uri_enc(site_id));
    let headers = [("accept", "application/json".to_string()), ("x-authorization", format!("Token {token}"))];
    let res = fetch.get(&url, &headers, 30_000, false).await.map_err(|e| e.message)?;
    if !ok_status(res.status) {
        return Ok(json!({ "ok": false, "error": format!("VRM HTTP {}", res.status) }));
    }
    let body = body_json(&res);
    struct E {
        key: String,
        instance: f64,
        tracker: f64,
        name: Value,
        enabled: Value,
        device: Option<Value>,
    }
    let mut list: Vec<E> = Vec::new();
    for r in body.get("records").and_then(Value::as_array).map_or(&[][..], Vec::as_slice) {
        let code = r.get("code");
        let code = if truthy(code) { to_js_string(code) } else { String::new() };
        let b = code.as_bytes();
        if !(b.len() == 4 && code.starts_with("PV") && matches!(b[2], b'n' | b'e' | b'P') && b[3].is_ascii_digit()) {
            continue;
        }
        let dev = r.get("Device");
        let dev_s = if truthy(dev) { to_js_string(dev) } else { String::new() };
        if !dev_s.to_lowercase().contains("solar") {
            continue;
        }
        let key = format!("{}:{}", to_js_string(r.get("instance")), b[3] as char);
        let i = match list.iter().position(|e| e.key == key) {
            Some(i) => i,
            None => {
                list.push(E {
                    key,
                    instance: to_number(r.get("instance")),
                    tracker: f64::from(b[3] - b'0'),
                    name: Value::Null,
                    enabled: Value::Null,
                    device: dev.cloned(),
                });
                list.len() - 1
            }
        };
        let fv = r.get("formattedValue");
        match b[2] {
            b'n' => list[i].name = if truthy(fv) { fv.cloned().unwrap_or(Value::Null) } else { Value::Null },
            b'e' => {
                let s = if truthy(fv) { to_js_string(fv) } else { String::new() };
                list[i].enabled = json!(s.to_lowercase().contains("enabled"));
            }
            _ => {}
        }
    }
    list.sort_by(|a, b| {
        let d = a.instance - b.instance;
        let r = if d != 0.0 && !d.is_nan() { d } else { a.tracker - b.tracker };
        r.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
    });
    let trackers: Vec<Value> = list
        .into_iter()
        .map(|e| {
            let mut o = json!({ "instance": num(e.instance), "tracker": num(e.tracker), "name": e.name, "enabled": e.enabled });
            if let Some(d) = e.device {
                o["device"] = d;
            }
            o
        })
        .collect();
    Ok(json!({ "ok": true, "trackers": trackers }))
}

// ── Ablage ──────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Ablage (Node `ctx.telemetryStore`; `available = false` ↔ Node ohne Ablage: Schreiben entfällt, Lesen leer).
#[async_trait]
pub trait PvStore: Send + Sync {
    fn available(&self) -> bool;
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String>;
    /// `querySeries({seriesKeys, start, end, maxResolution})` → `{key, ts, value, unit, resolution}`.
    async fn query_series(&self, keys: &[String], start: &str, end: &str, max_resolution: i64) -> Result<Vec<Value>, String>;
    /// `readMaterializedSeries({seriesKeys, start, end, sourceKinds})` → `{seriesKey, ts, sourceKind, kWh, unit}`.
    async fn read_materialized_series(&self, keys: &[String], start: &str, end: &str, kinds: &[&str]) -> Result<Vec<Value>, String>;
    /// `seriesStats({seriesKeys, resolution, start, end})` → je Reihe `{count, firstTs, lastTs}`.
    async fn series_stats(
        &self,
        keys: &[String],
        resolution: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<Map<String, Value>, String>;
}

/// SQL `readMaterializedSeries` (`telemetry-store-pg.js` 1311), Platzhalter für den Quellen-Filter.
pub const READ_MATERIALIZED_SQL: &str = "
      SELECT slot_start_utc, series_key, source_kind, value_num, unit
      FROM energy_slots_15m
      WHERE series_key = ANY($1::text[])
        AND slot_start_utc >= $2 AND slot_start_utc < $3
        AND value_num IS NOT NULL
        {kinds}
      ORDER BY slot_start_utc ASC, series_key ASC
    ";

/// `dedupeMaterializedSeries(rows, kinds)`: je (Slot, Reihe) genau eine Quelle (Rang nach `kinds`).
pub fn dedupe_materialized_series(rows: Vec<Value>, kinds: &[&str]) -> Vec<Value> {
    let rank = |k: Option<&str>| k.and_then(|k| kinds.iter().position(|x| *x == k)).unwrap_or(usize::MAX);
    let key = |r: &Value| format!("{}\u{0}{}", r["ts"].as_str().unwrap_or(""), r["seriesKey"].as_str().unwrap_or(""));
    let mut best: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        let k = key(r);
        match best.get(&k) {
            Some(&j) if rank(rows[j]["sourceKind"].as_str()) <= rank(r["sourceKind"].as_str()) => {}
            _ => {
                best.insert(k, i);
            }
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in &rows {
        let k = key(r);
        if seen.insert(k.clone()) {
            out.push(rows[best[&k]].clone());
        }
    }
    out
}

fn iso_ts(s: &str) -> Value {
    date_parse(s).map_or(Value::Null, |ms| json!(iso(ms)))
}

/// Ablage an `ctx.db` und den Ports `dvhub-store`.
pub struct PortPvStore {
    pub db: Option<Arc<dyn crate::pg::Sql>>,
    pub ports: dvhub_core::Ports,
}

#[async_trait]
impl PvStore for PortPvStore {
    fn available(&self) -> bool {
        self.db.is_some()
    }
    async fn write_samples(&self, rows: Vec<Value>) -> Result<(), String> {
        self.ports.price_store.get().write_samples(rows).await.map_err(|e| e.to_string())
    }
    async fn query_series(&self, keys: &[String], start: &str, end: &str, max_resolution: i64) -> Result<Vec<Value>, String> {
        self.ports.telemetry_query.get().query_series(keys, start, end, Some(max_resolution), None).await.map_err(|e| e.to_string())
    }
    async fn read_materialized_series(&self, keys: &[String], start: &str, end: &str, kinds: &[&str]) -> Result<Vec<Value>, String> {
        let Some(db) = &self.db else { return Ok(Vec::new()) };
        let keys: Vec<String> = keys.iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let kinds: Vec<&str> = kinds.iter().map(|k| k.trim()).filter(|k| !k.is_empty()).collect();
        let mut params = vec![json!(keys), iso_ts(start), iso_ts(end)];
        let mut clause = String::new();
        if !kinds.is_empty() {
            params.push(json!(kinds));
            clause = format!(" AND source_kind = ANY(${}::text[])", params.len());
        }
        let sql = READ_MATERIALIZED_SQL.replace("{kinds}", &clause);
        let res = db.query(&sql, &params).await.map_err(|e| e.message)?;
        let rows = res
            .rows
            .into_iter()
            .map(|r| {
                let unit = r.get("unit").filter(|u| truthy(Some(u))).cloned().unwrap_or_else(|| json!("kWh"));
                json!({
                    "seriesKey": r.get("series_key").cloned().unwrap_or(Value::Null),
                    "ts": r.get("slot_start_utc").and_then(Value::as_str).map_or(Value::Null, iso_ts),
                    "sourceKind": r.get("source_kind").cloned().unwrap_or(Value::Null),
                    "kWh": num(to_number(r.get("value_num"))),
                    "unit": unit,
                })
            })
            .collect();
        Ok(dedupe_materialized_series(rows, &kinds))
    }
    async fn series_stats(
        &self,
        keys: &[String],
        resolution: i64,
        start: Option<&str>,
        end: Option<&str>,
    ) -> Result<Map<String, Value>, String> {
        let mut out: Map<String, Value> =
            keys.iter().map(|k| (k.clone(), json!({ "count": 0, "firstTs": null, "lastTs": null }))).collect();
        let Some(db) = &self.db else { return Ok(Map::new()) };
        if keys.is_empty() {
            return Ok(out);
        }
        let mut params = vec![json!(keys), json!(resolution)];
        let mut range = String::new();
        if let Some(s) = start {
            params.push(iso_ts(s));
            range += &format!(" AND ts_utc >= ${}", params.len());
        }
        if let Some(e) = end {
            params.push(iso_ts(e));
            range += &format!(" AND ts_utc < ${}", params.len());
        }
        let sql = format!(
            "
      SELECT series_key, COUNT(*) AS n, MIN(ts_utc) AS first_ts, MAX(ts_utc) AS last_ts
      FROM timeseries_samples WHERE series_key = ANY($1) AND resolution_seconds = $2{range}
      GROUP BY series_key
    "
        );
        let res = db.query(&sql, &params).await.map_err(|e| e.message)?;
        for r in res.rows {
            let k = to_js_string(r.get("series_key"));
            let n = to_number(r.get("n"));
            let t = |c: &str| r.get(c).and_then(Value::as_str).map_or(Value::Null, iso_ts);
            out.insert(k, json!({ "count": num(if n.is_nan() { 0.0 } else { n }), "firstTs": t("first_ts"), "lastTs": t("last_ts") }));
        }
        Ok(out)
    }
}

// ── Dienst ──────────────────────────────────────────────────────────────────────────────────────────────────────────

type Sleep = Arc<dyn Fn(u64) -> BoxFuture<'static, ()> + Send + Sync>;

/// Abhängigkeiten (Node `ctx`: `getCfg`, `pushLog`, `fetchImpl`, `sleep`, `now`, `telemetryStore`).
#[derive(Clone)]
pub struct PvStringsDeps {
    pub cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    pub log: Arc<dyn Fn(&str, Value) + Send + Sync>,
    pub fetch: Arc<dyn PvFetch>,
    pub store: Arc<dyn PvStore>,
    pub site: Arc<dyn Fn() -> Arc<dyn VrmSiteResolver> + Send + Sync>,
    pub sleep: Sleep,
    pub now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Debug, Clone, Default)]
struct Backfill {
    running: bool,
    done_days: f64,
    total_days: f64,
    started_at: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone)]
struct CovBase {
    sig: String,
    boundary_iso: String,
    at: i64,
    stats: Map<String, Value>,
}

#[derive(Debug, Clone)]
struct DailyCache {
    sig: String,
    tz: String,
    days: i64,
    today: String,
    at: i64,
    closed: Vec<(String, BTreeMap<String, f64>)>,
}

#[derive(Default)]
struct St {
    last_sync_at: Option<String>,
    last_error: Option<String>,
    last_finalized_day: Option<String>,
    finalizing_day: Option<String>,
    finalizing_done: HashSet<String>,
    backfill: Backfill,
    coverage_base: Option<Arc<CovBase>>,
    daily_cache: Option<DailyCache>,
}

type CovJob = Shared<BoxFuture<'static, Result<Arc<CovBase>, String>>>;

/// `createPvStringsService(ctx)`.
pub struct PvStringsService {
    d: PvStringsDeps,
    st: Mutex<St>,
    cov_job: Mutex<Option<(String, CovJob)>>,
}

fn opt(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| json!(s))
}

/// `cfg?.schedule?.timezone || 'Europe/Berlin'`.
pub fn tz_of(cfg: &Value) -> String {
    let v = cfg.get("schedule").and_then(|s| s.get("timezone"));
    if truthy(v) { to_js_string(v) } else { BERLIN.into() }
}

/// `vrmCreds(cfg)`: `{ref, token}` aus `telemetry.historyImport`.
pub fn vrm_creds(cfg: &Value) -> Option<(String, String)> {
    let hi = cfg.get("telemetry").and_then(|t| t.get("historyImport"));
    let (r, t) = (hi.and_then(|h| h.get("vrmPortalId")), hi.and_then(|h| h.get("vrmToken")));
    (truthy(r) && truthy(t)).then(|| (to_js_string(r), to_js_string(t)))
}

fn all_series(cfg: &Value) -> Vec<PvSource> {
    let sources = resolve_pv_string_sources(cfg);
    let groups = resolve_pv_string_groups(cfg, &sources);
    sources.into_iter().chain(groups).collect()
}

fn iso_s(s: f64) -> String {
    iso((s * 1000.0) as i64)
}

fn to_rows(source: &PvSource, slots: &[Slot], tag: &str) -> Vec<Value> {
    slots
        .iter()
        .map(|s| {
            let meta = match source.kind {
                Kind::Fronius => json!({ "kind": "fronius_mppt", "host": source.host, "mppt": num(source.mppt) }),
                Kind::Group => json!({ "kind": "group", "members": source.members }),
                Kind::Vrm => json!({ "kind": "victron_vrm_tracker", "instance": num(source.instance), "tracker": num(source.tracker), "n": num(s.n) }),
            };
            json!({
                "seriesKey": source.series_key, "scope": "history", "source": tag, "quality": "backfilled",
                "ts": iso_s(s.slot_start_s), "resolutionSeconds": SLOT_S, "value": num(s.avg_w), "unit": "W", "meta": meta,
            })
        })
        .collect()
}

fn add(v: &mut Value, key: &str, x: &Value) {
    v[key] = num(to_number(v.get(key)) + to_number(Some(x)));
}

impl PvStringsService {
    pub fn new(d: PvStringsDeps) -> Arc<Self> {
        Arc::new(Self { d, st: Mutex::new(St::default()), cov_job: Mutex::new(None) })
    }

    fn now(&self) -> i64 {
        (self.d.now_ms)()
    }

    async fn write(&self, rows: Vec<Value>) -> Result<f64, String> {
        let n = rows.len() as f64;
        if !rows.is_empty() && self.d.store.available() {
            self.d.store.write_samples(rows).await?;
        }
        Ok(n)
    }

    /// `syncVrm`: VRM-Tracker für `[start, end)`, ein Abruf je Laderegler.
    async fn sync_vrm(&self, sources: &[&PvSource], creds: &(String, String), start: f64, end: f64) -> Result<Value, String> {
        let site = match (self.d.site)().resolve(&json!(creds.0), &creds.1).await {
            Ok(s) => s,
            Err(e) => return Ok(Fail { error: e.message, status: (e.status != 0).then_some(e.status) }.to_json()),
        };
        let mut by: Vec<(f64, Vec<&PvSource>)> = Vec::new();
        for s in sources {
            match by.iter_mut().find(|(i, _)| *i == s.instance) {
                Some(e) => e.1.push(s),
                None => by.push((s.instance, vec![s])),
            }
        }
        let (mut written, mut points) = (0.0, 0.0);
        for (instance, list) in by {
            let trackers: Vec<f64> = list.iter().map(|s| s.tracker).collect();
            let r = match fetch_vrm_trackers(self.d.fetch.as_ref(), &site, &creds.1, instance, &trackers, start, end).await {
                Ok(r) => r,
                Err(f) => return Ok(f.to_json()),
            };
            let mut rows = Vec::new();
            for s in list {
                let pts = r.iter().find(|(t, _)| f64::from(*t) == s.tracker).map_or(&[][..], |(_, p)| p.as_slice());
                points += pts.len() as f64;
                let slots: Vec<Slot> = aggregate_to_slots(pts)
                    .into_iter()
                    .filter(|x| x.slot_start_s >= start && x.slot_start_s + SLOT_S as f64 <= end)
                    .collect();
                rows.extend(to_rows(s, &slots, "vrm_import"));
            }
            written += self.write(rows).await?;
        }
        Ok(json!({ "ok": true, "written": num(written), "points": num(points) }))
    }

    /// `syncFronius`: Fronius-MPPTs für `[start, end)`, ein Abruf je Gerät und Kalendertag.
    async fn sync_fronius(&self, sources: &[&PvSource], start: f64, end: f64, tz: &str) -> Result<Value, String> {
        let mut by: Vec<(String, Vec<&PvSource>)> = Vec::new();
        for s in sources {
            match by.iter_mut().find(|(h, _)| *h == s.host) {
                Some(e) => e.1.push(s),
                None => by.push((s.host.clone(), vec![s])),
            }
        }
        let mut dates = Vec::new();
        let mut d = local_date(start, tz);
        while local_midnight_s(&d, tz) < end {
            dates.push(d.clone());
            d = shift_date(&d, 1);
        }
        let now_s = (self.now() as f64 / 1000.0).floor();
        let (mut written, mut points) = (0.0, 0.0);
        for (host, list) in by {
            let mut mppts: Vec<f64> = Vec::new();
            for s in &list {
                if !mppts.contains(&s.mppt) {
                    mppts.push(s.mppt);
                }
            }
            for date in &dates {
                let r = match fetch_fronius_day(self.d.fetch.as_ref(), &host, &mppts, date, tz, now_s).await {
                    Ok(r) => r,
                    Err(f) => return Ok(f.to_json()),
                };
                let mut rows = Vec::new();
                for s in &list {
                    let slots: Vec<Slot> = r
                        .iter()
                        .find(|(m, _)| *m == s.mppt)
                        .map_or(&[][..], |(_, v)| v.as_slice())
                        .iter()
                        .filter(|x| x.slot_start_s >= start && x.slot_start_s + SLOT_S as f64 <= end)
                        .copied()
                        .collect();
                    points += slots.iter().filter(|x| x.n > 0.0).count() as f64;
                    rows.extend(to_rows(s, &slots, "fronius_import"));
                }
                written += self.write(rows).await?;
            }
        }
        Ok(json!({ "ok": true, "written": num(written), "points": num(points) }))
    }

    async fn query(&self, keys: &[String], start: &str, end: &str) -> Result<Vec<Value>, String> {
        if !self.d.store.available() {
            return Ok(Vec::new());
        }
        self.d.store.query_series(keys, start, end, SLOT_S).await
    }

    /// `syncGroups`: Gruppen für `[start, end)` aus den gespeicherten Mitglieds-Reihen.
    async fn sync_groups(&self, groups: &[PvSource], sources: &[PvSource], start: f64, end: f64) -> Result<f64, String> {
        let mut written = 0.0;
        for g in groups {
            let keys: Vec<String> =
                g.members.iter().filter_map(|m| sources.iter().find(|s| &s.id == m)).map(|s| s.series_key.clone()).collect();
            let rows = self.query(&keys, &iso_s(start), &iso_s(end)).await?;
            let mut slots: BTreeMap<i64, Vec<(String, f64)>> = BTreeMap::new();
            for r in &rows {
                if to_number(r.get("resolution")) != SLOT_S as f64 {
                    continue;
                }
                let Some(ms) = ts_of(r.get("ts")) else { continue };
                let t = ms.div_euclid(1000);
                let vals = slots.entry(t).or_default();
                let k = to_js_string(r.get("key"));
                let v = to_number(r.get("value"));
                match vals.iter_mut().find(|(x, _)| *x == k) {
                    Some(e) => e.1 = v,
                    None => vals.push((k, v)),
                }
            }
            let out: Vec<Slot> = slots
                .into_iter()
                .filter(|(_, v)| v.len() == keys.len())
                .map(|(t, v)| Slot { slot_start_s: t as f64, avg_w: math_round(v.iter().fold(0.0, |a, (_, x)| a + x)), n: v.len() as f64 })
                .collect();
            written += self.write(to_rows(g, &out, "derived")).await?;
        }
        Ok(written)
    }

    /// `syncWindow(startS, endS, {skip})`: alle Quellen holen, danach die Gruppen neu bilden.
    pub async fn sync_window(&self, start: f64, end: f64, skip: &HashSet<String>) -> Result<Value, String> {
        let cfg = (self.d.cfg)();
        let tz = tz_of(&cfg);
        let sources = resolve_pv_string_sources(&cfg);
        if sources.is_empty() {
            return Ok(json!({ "ok": false, "error": NO_SOURCES }));
        }
        let vrm: Vec<&PvSource> = sources.iter().filter(|s| s.kind == Kind::Vrm).collect();
        let fronius: Vec<&PvSource> = sources.iter().filter(|s| s.kind == Kind::Fronius).collect();
        let mut result = json!({ "ok": true, "written": 0, "points": 0, "bySource": {}, "errors": [] });
        let mut errors: Vec<String> = Vec::new();
        let take = |result: &mut Value, kind: &str, r: Value, errors: &mut Vec<String>| {
            if r["ok"] == json!(true) {
                add(result, "written", &r["written"]);
                add(result, "points", &r["points"]);
            } else {
                errors.push(to_js_string(r.get("error")));
            }
            result["bySource"][kind] = r;
        };
        if !vrm.is_empty() && !skip.contains("vrm") {
            let r = match vrm_creds(&cfg) {
                Some(c) => self.sync_vrm(&vrm, &c, start, end).await?,
                None => json!({ "ok": false, "error": VRM_MISSING }),
            };
            take(&mut result, "vrm", r, &mut errors);
        }
        if !fronius.is_empty() && !skip.contains("fronius") {
            let r = self.sync_fronius(&fronius, start, end, &tz).await?;
            take(&mut result, "fronius", r, &mut errors);
        }
        let groups = resolve_pv_string_groups(&cfg, &sources);
        if !groups.is_empty() {
            let w = self.sync_groups(&groups, &sources, start, end).await?;
            add(&mut result, "written", &num(w));
        }
        result["errors"] = json!(errors);
        if !errors.is_empty() {
            result["ok"] = json!(false);
            result["error"] = json!(errors.join(" · "));
            if let Some(s) = result["bySource"].get("vrm").and_then(|v| v.get("status")).cloned() {
                result["status"] = s;
            }
        }
        Ok(result)
    }

    /// `syncRecent()`: die letzten 3 Stunden, einmal am Tag zusätzlich der ganze Vortag.
    pub async fn sync_recent(&self) -> Result<Value, String> {
        let cfg = (self.d.cfg)();
        if cfg.get("pvStrings").and_then(|p| p.get("enabled")) != Some(&Value::Bool(true)) {
            return Ok(json!({ "skipped": "disabled" }));
        }
        let tz = tz_of(&cfg);
        let now_s = (self.now() as f64 / 1000.0).floor();
        let end = (now_s / SLOT_S as f64).floor() * SLOT_S as f64;
        let yesterday = shift_date(&local_date(now_s, &tz), -1);
        let finalize = {
            let mut st = lock(&self.st);
            if st.last_finalized_day.as_deref() == Some(yesterday.as_str()) {
                None
            } else {
                if st.finalizing_day.as_deref() != Some(yesterday.as_str()) {
                    st.finalizing_day = Some(yesterday.clone());
                    st.finalizing_done.clear();
                }
                Some(st.finalizing_done.clone())
            }
        };
        if let Some(done) = finalize {
            let r = self.sync_window(local_midnight_s(&yesterday, &tz), local_midnight_s(&shift_date(&yesterday, 1), &tz), &done).await?;
            let mut st = lock(&self.st);
            if st.finalizing_day.as_deref() == Some(yesterday.as_str())
                && let Some(by) = r.get("bySource").and_then(Value::as_object)
            {
                for (k, v) in by {
                    if v["ok"] == json!(true) {
                        st.finalizing_done.insert(k.clone());
                    }
                }
            }
            if r["ok"] == json!(true) {
                st.last_finalized_day = Some(yesterday);
            }
        }
        let r = self.sync_window(end - 3.0 * 3600.0, end, &HashSet::new()).await?;
        if r["ok"] == json!(true) {
            let mut st = lock(&self.st);
            st.last_sync_at = Some(iso(self.now()));
            st.last_error = None;
        } else {
            let e = to_js_string(r.get("error"));
            lock(&self.st).last_error = Some(e.clone());
            (self.d.log)("pv_strings_sync_error", json!({ "error": e }));
        }
        Ok(r)
    }

    /// Erster, synchroner Teil von `backfill({days})`: `None` = läuft bereits; sonst Tage (Node `total`).
    pub fn begin_backfill(&self, days: Option<&Value>) -> Option<f64> {
        let cfg = (self.d.cfg)();
        let mut st = lock(&self.st);
        if st.backfill.running {
            return None;
        }
        let pick = |x: f64| if x.is_nan() || x == 0.0 { None } else { Some(x) };
        let total = pick(to_number(days))
            .or_else(|| pick(to_number(cfg.get("pvStrings").and_then(|p| p.get("backfillDays")))))
            .unwrap_or(730.0)
            .clamp(1.0, 730.0);
        st.backfill = Backfill {
            running: true,
            done_days: 0.0,
            total_days: total,
            started_at: Some(iso(self.now())),
            finished_at: None,
            error: None,
        };
        drop(st);
        (self.d.log)("pv_strings_backfill_start", json!({ "days": num(total) }));
        Some(total)
    }

    /// `backfill({days})` als Ganzes (Ergebnis `{ok, doneDays, error}` bzw. `{ok:false, error:'laeuft bereits'}`).
    pub async fn backfill(&self, days: Option<&Value>) -> Value {
        match self.begin_backfill(days) {
            None => json!({ "ok": false, "error": "laeuft bereits" }),
            Some(total) => self.run_backfill(total).await,
        }
    }

    /// Nachladen rückwärts Tag für Tag; je Quellenart Schluss nach drei leeren Tagen; Fehler bis zu viermal wiederholt.
    pub async fn run_backfill(&self, total: f64) -> Value {
        let cfg = (self.d.cfg)();
        let tz = tz_of(&cfg);
        let sources = resolve_pv_string_sources(&cfg);
        let mut kinds: Vec<&str> = Vec::new();
        if sources.iter().any(|s| s.kind == Kind::Vrm) {
            kinds.push("vrm");
        }
        if sources.iter().any(|s| s.kind == Kind::Fronius) {
            kinds.push("fronius");
        }
        let res: Result<(), String> = async {
            let mut empty_run = [0u32; 2];
            let mut skip: HashSet<String> = HashSet::new();
            let now_s = (self.now() as f64 / 1000.0).floor();
            let today = local_date(now_s, &tz);
            let end_today = (now_s / SLOT_S as f64).floor() * SLOT_S as f64;
            let mut d = 0i64;
            while (d as f64) < total {
                let date = shift_date(&today, -d);
                let start = local_midnight_s(&date, &tz);
                let end = if d == 0 { end_today } else { local_midnight_s(&shift_date(&date, 1), &tz) };
                let mut r = self.sync_window(start, end, &skip).await?;
                let mut attempt = 0;
                while r["ok"] != json!(true) && attempt < RETRY_DELAYS_MS.len() {
                    let Some(by) = r.get("bySource") else {
                        return Err("Cannot read properties of undefined (reading 'vrm')".into());
                    };
                    let limited = by.get("vrm").is_some_and(|v| v["ok"] != json!(true) && v.get("status") == Some(&json!(429)));
                    (self.d.log)(
                        "pv_strings_backfill_retry",
                        json!({ "date": date, "attempt": attempt + 1, "error": r.get("error").cloned().unwrap_or(Value::Null) }),
                    );
                    let delay = RETRY_DELAYS_MS[attempt];
                    (self.d.sleep)(if limited { delay.max(30_000) } else { delay }).await;
                    r = self.sync_window(start, end, &skip).await?;
                    attempt += 1;
                }
                if r["ok"] != json!(true) {
                    return Err(format!("{date}: {}", to_js_string(r.get("error"))));
                }
                lock(&self.st).backfill.done_days = (d + 1) as f64;
                for (i, k) in kinds.iter().enumerate() {
                    if skip.contains(*k) {
                        continue;
                    }
                    let idx = usize::from(*k == "fronius");
                    let _ = i;
                    let pts = r["bySource"].get(*k).and_then(|v| v.get("points"));
                    empty_run[idx] = if pts.is_some_and(|p| to_number(Some(p)) == 0.0 && p.is_number()) { empty_run[idx] + 1 } else { 0 };
                    if empty_run[idx] >= 3 {
                        skip.insert((*k).to_string());
                    }
                }
                if !kinds.is_empty() && kinds.iter().all(|k| skip.contains(*k)) {
                    break;
                }
                if r["bySource"].get("vrm").is_some() {
                    (self.d.sleep)(1500).await;
                }
                d += 1;
            }
            Ok(())
        }
        .await;
        let done = lock(&self.st).backfill.done_days;
        match &res {
            Ok(()) => (self.d.log)("pv_strings_backfill_done", json!({ "days": num(done) })),
            Err(e) => {
                lock(&self.st).backfill.error = Some(e.clone());
                (self.d.log)("pv_strings_backfill_error", json!({ "error": e, "doneDays": num(done) }));
            }
        }
        let mut st = lock(&self.st);
        st.backfill.running = false;
        st.backfill.finished_at = Some(iso(self.now()));
        st.coverage_base = None;
        st.daily_cache = None;
        json!({ "ok": st.backfill.error.is_none(), "doneDays": num(st.backfill.done_days), "error": opt(&st.backfill.error) })
    }

    /// `readSeries(id, {start, end})`: gespeicherte 5-Minuten-Werte eines Strings oder einer Gruppe.
    pub async fn read_series(&self, id: &str, start: &str, end: &str) -> Result<Option<(PvSource, Vec<Value>)>, String> {
        let Some(source) = all_series(&(self.d.cfg)()).into_iter().find(|s| s.id == id) else { return Ok(None) };
        let rows = self
            .query(std::slice::from_ref(&source.series_key), start, end)
            .await?
            .into_iter()
            .filter(|r| to_number(r.get("resolution")) == SLOT_S as f64)
            .collect();
        Ok(Some((source, rows)))
    }

    /// `readMpptSeries(n, {start, end})`: 15-min-kWh-Slots einer MPPT-Reihe (Quelle `local_live`).
    pub async fn read_mppt_series(&self, n: f64, start: &str, end: &str) -> Result<Option<Vec<Value>>, String> {
        if !is_mppt_module(n) {
            return Ok(None);
        }
        self.materialized(&mppt_series_key(n), start, end).await.map(Some)
    }

    async fn materialized(&self, key: &str, start: &str, end: &str) -> Result<Vec<Value>, String> {
        if !self.d.store.available() {
            return Ok(Vec::new());
        }
        self.d.store.read_materialized_series(&[key.to_string()], start, end, &["local_live"]).await
    }

    /// `mpptOverview(activeModules, {days})`: je MPPT-String Abdeckung und Tageserträge (kWh).
    pub async fn mppt_overview(&self, active: &[f64], days: i64) -> Result<Vec<Value>, String> {
        let cfg = (self.d.cfg)();
        let tz = tz_of(&cfg);
        let meta = cfg.get("pvStrings").and_then(|p| p.get("mppt")).filter(|m| truthy(Some(m))).cloned().unwrap_or(json!({}));
        let or_obj = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).cloned().unwrap_or(json!({}));
        let labels = or_obj(meta.get("labels"));
        let kwp = or_obj(meta.get("kwp"));
        let end_ms = self.now();
        let start_iso = iso(end_ms - days.max(1) * DAY_MS);
        let end_iso = iso(end_ms);
        let keys_of = |v: &Value| entries(Some(v)).into_iter().map(|(k, _)| dvhub_config::js::string_to_number(&k)).collect::<Vec<_>>();
        let mut nums: Vec<f64> =
            keys_of(&labels).into_iter().chain(keys_of(&kwp)).chain(active.iter().copied()).filter(|n| is_mppt_module(*n)).collect();
        nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        nums.dedup();
        let mut out = Vec::new();
        for n in nums {
            let key = mppt_series_key(n);
            let rows = self.materialized(&key, &start_iso, &end_iso).await?;
            let mut by_day: BTreeMap<String, f64> = BTreeMap::new();
            let (mut first, mut last) = (Value::Null, Value::Null);
            for r in &rows {
                let ms = ts_of(r.get("ts")).unwrap_or(0) as f64;
                let day = iso_with_offset(ms, &tz)[..10].to_string();
                *by_day.entry(day).or_insert(0.0) += to_number(r.get("kWh"));
                let ts = r.get("ts").cloned().unwrap_or(Value::Null);
                if !truthy(Some(&first)) {
                    first = ts.clone();
                }
                last = ts;
            }
            let ns = dvhub_config::js::number_to_string(n);
            let label = prop(Some(&labels), &ns).filter(|l| truthy(Some(l))).cloned().unwrap_or_else(|| json!(format!("MPPT {ns}")));
            let k = prop(Some(&kwp), &ns).filter(|v| !v.is_null());
            let kv = to_number(k);
            out.push(json!({
                "n": num(n), "seriesKey": key, "label": label, "kwp": if kv > 0.0 { num(kv) } else { Value::Null },
                "slots": rows.len(), "firstTs": first, "lastTs": last, "coverageDays": by_day.len(), "windowDays": days,
                "dailyKwh": by_day.into_iter().map(|(day, k)| json!({ "day": day, "kwh": num(math_round(k * 100.0) / 100.0) })).collect::<Vec<_>>(),
            }));
        }
        Ok(out)
    }

    /// `countCoverageBase(keys, sig)`: alter Teil bis `boundary` einmal zählen (gemeinsamer Lauf je Signatur).
    fn count_coverage_base_sig(self: &Arc<Self>, keys: Vec<String>, sig: String) -> CovJob {
        let mut job = lock(&self.cov_job);
        if let Some((s, f)) = &*job
            && *s == sig
        {
            return f.clone();
        }
        let at = self.now();
        let boundary = iso(at - COVERAGE_TAIL_DAYS * DAY_MS);
        let me = self.clone();
        let job_sig = sig.clone();
        let fut: CovJob = async move {
            let stats =
                if me.d.store.available() { me.d.store.series_stats(&keys, SLOT_S, None, Some(&boundary)).await? } else { Map::new() };
            let base = Arc::new(CovBase { sig, boundary_iso: boundary, at, stats });
            lock(&me.st).coverage_base = Some(base.clone());
            Ok(base)
        }
        .boxed()
        .shared();
        *job = Some((job_sig, fut.clone()));
        drop(job);
        let (me, f) = (self.clone(), fut.clone());
        tokio::spawn(async move {
            let _ = f.clone().await;
            let mut j = lock(&me.cov_job);
            if j.as_ref().is_some_and(|(_, x)| x.ptr_eq(&f)) {
                *j = None;
            }
        });
        fut
    }

    /// `coverage(keys, {wait})`: Abdeckung je Reihe (alter Teil gemerkt, junger Teil je Aufruf). `None` = wird noch
    /// gezählt (nur mit `wait = false`).
    async fn coverage(self: &Arc<Self>, keys: &[String], wait: bool) -> Result<Option<Map<String, Value>>, String> {
        let sig = keys.join("|");
        let mut base = lock(&self.st).coverage_base.clone().filter(|b| b.sig == sig);
        if base.as_ref().is_none_or(|b| self.now() - b.at > COVERAGE_MAX_AGE_MS) {
            let job = self.count_job(keys, &sig);
            if base.is_none() {
                if !wait {
                    let log = self.d.log.clone();
                    tokio::spawn(async move {
                        if let Err(e) = job.await {
                            log("pv_strings_coverage_error", json!({ "error": e }));
                        }
                    });
                    return Ok(None);
                }
                base = Some(job.await?);
            }
        }
        let Some(base) = base else { return Ok(None) };
        let tail = if self.d.store.available() {
            self.d.store.series_stats(keys, SLOT_S, Some(&base.boundary_iso), None).await?
        } else {
            Map::new()
        };
        let empty = json!({ "count": 0, "firstTs": null, "lastTs": null });
        let mut out = Map::new();
        for k in keys {
            let a = base.stats.get(k).unwrap_or(&empty);
            let b = tail.get(k).unwrap_or(&empty);
            let pick = |x: &Value, y: &Value| if truthy(Some(x)) { x.clone() } else { y.clone() };
            out.insert(
                k.clone(),
                json!({
                    "count": num(to_number(a.get("count")) + to_number(b.get("count"))),
                    "firstTs": pick(&a["firstTs"], &b["firstTs"]),
                    "lastTs": pick(&b["lastTs"], &a["lastTs"]),
                }),
            );
        }
        Ok(Some(out))
    }

    fn count_job(self: &Arc<Self>, keys: &[String], sig: &str) -> CovJob {
        self.count_coverage_base_sig(keys.to_vec(), sig.to_string())
    }

    /// `overview({days, wait})`: je String/Gruppe Abdeckung und Tageserträge der letzten `days` Tage.
    pub async fn overview(self: &Arc<Self>, days: i64, wait: bool) -> Result<Value, String> {
        let cfg = (self.d.cfg)();
        let tz = tz_of(&cfg);
        let end_ms = self.now();
        let series = all_series(&cfg);
        let keys: Vec<String> = series.iter().map(|s| s.series_key.clone()).collect();
        let sig = keys.join("|");
        let end_s = (end_ms as f64 / 1000.0).floor();
        let today = local_date(end_s, &tz);
        let yesterday = shift_date(&today, -1);
        let first_day = local_date(end_s - (days * DAY_S) as f64, &tz);
        let cache = lock(&self.st).daily_cache.clone();
        let reuse = cache
            .as_ref()
            .is_some_and(|c| c.sig == sig && c.tz == tz && c.days == days && c.today == today && end_ms - c.at < DAILY_CACHE_MAX_AGE_MS);
        let start_ms = if reuse { (local_midnight_s(&yesterday, &tz) * 1000.0) as i64 } else { end_ms - days * DAY_MS };
        let recent = if keys.is_empty() { Vec::new() } else { self.query(&keys, &iso(start_ms), &iso(end_ms)).await? };
        let stats = if keys.is_empty() { Some(Map::new()) } else { self.coverage(&keys, wait).await? };
        let pending = stats.is_none();
        let mut day_of_quarter: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
        let mut daily: Vec<(String, BTreeMap<String, f64>)> = keys.iter().map(|k| (k.clone(), BTreeMap::new())).collect();
        for r in &recent {
            let key = to_js_string(r.get("key"));
            let Some((_, d)) = daily.iter_mut().find(|(k, _)| *k == key) else { continue };
            if to_number(r.get("resolution")) != SLOT_S as f64 {
                continue;
            }
            let Some(ms) = ts_of(r.get("ts")) else { continue };
            let quarter = ms.div_euclid(900_000);
            let day = day_of_quarter.entry(quarter).or_insert_with(|| iso_with_offset(ms as f64, &tz)[..10].to_string()).clone();
            *d.entry(day).or_insert(0.0) += to_number(r.get("value")) * SLOT_S as f64 / 3600.0 / 1000.0;
        }
        if reuse {
            if let Some(c) = &cache {
                for (key, d) in &mut daily {
                    if let Some((_, closed)) = c.closed.iter().find(|(k, _)| k == key) {
                        for (day, kwh) in closed {
                            if *day >= first_day && *day < yesterday {
                                d.insert(day.clone(), *kwh);
                            }
                        }
                    }
                }
            }
        } else {
            let closed = daily
                .iter()
                .map(|(k, d)| (k.clone(), d.iter().filter(|(day, _)| **day < yesterday).map(|(a, b)| (a.clone(), *b)).collect()))
                .collect();
            lock(&self.st).daily_cache = Some(DailyCache { sig, tz: tz.clone(), days, today, at: end_ms, closed });
        }
        let empty = json!({ "count": 0, "firstTs": null, "lastTs": null });
        let mut out = Vec::new();
        for s in &series {
            let st = stats.as_ref().and_then(|m| m.get(&s.series_key)).unwrap_or(&empty);
            let d = daily.iter().find(|(k, _)| *k == s.series_key).map(|(_, d)| d.clone()).unwrap_or_default();
            let count = to_number(st.get("count"));
            let ts = |k: &str| st.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map_or(Value::Null, iso_ts);
            let mut o = s.to_json();
            o.insert("slots".into(), num(count));
            o.insert("firstTs".into(), ts("firstTs"));
            o.insert("lastTs".into(), ts("lastTs"));
            o.insert("coverageDays".into(), num(math_round(count / (DAY_S / SLOT_S) as f64)));
            o.insert(
                "dailyKwh".into(),
                d.into_iter().map(|(day, kwh)| json!({ "day": day, "kwh": num(math_round(kwh * 100.0) / 100.0) })).collect(),
            );
            out.push(Value::Object(o));
        }
        Ok(json!({
            "enabled": cfg.get("pvStrings").and_then(|p| p.get("enabled")) == Some(&Value::Bool(true)),
            "vrmConfigured": vrm_creds(&cfg).is_some(),
            "coveragePending": pending,
            "sources": out,
            "status": self.get_status(),
        }))
    }

    /// `getStatus()`.
    pub fn get_status(&self) -> Value {
        let st = lock(&self.st);
        let b = &st.backfill;
        json!({
            "lastSyncAt": opt(&st.last_sync_at), "lastError": opt(&st.last_error),
            "backfill": { "running": b.running, "doneDays": num(b.done_days), "totalDays": num(b.total_days),
                          "startedAt": opt(&b.started_at), "finishedAt": opt(&b.finished_at), "error": opt(&b.error) },
        })
    }

    pub fn backfill_running(&self) -> bool {
        lock(&self.st).backfill.running
    }

    /// `discover()`: Tracker-Vorschlag aus der VRM-Diagnose. `Err` = Node wirft (Route 502).
    pub async fn discover(&self) -> Result<Value, String> {
        let Some((r, t)) = vrm_creds(&(self.d.cfg)()) else { return Ok(json!({ "ok": false, "error": VRM_MISSING })) };
        let site = match (self.d.site)().resolve(&json!(r), &t).await {
            Ok(s) => s,
            Err(e) => return Ok(json!({ "ok": false, "error": e.message })),
        };
        discover_vrm_trackers(self.d.fetch.as_ref(), &site, &t).await
    }

    /// `discoverFronius(host)`.
    pub async fn discover_fronius(&self, host: &str) -> Value {
        discover_fronius_mppts(self.d.fetch.as_ref(), Some(&json!(host))).await
    }

    /// Takt (Node `start()`): Fehler von `syncRecent` ins Protokoll.
    pub async fn tick(&self) {
        if let Err(e) = self.sync_recent().await {
            (self.d.log)("pv_strings_sync_error", json!({ "error": e }));
        }
    }

    /// Node `start()` nach 90 s: Abdeckung im Hintergrund zählen, wenn eingeschaltet und Reihen da sind.
    pub async fn prewarm(self: &Arc<Self>) {
        let cfg = (self.d.cfg)();
        if cfg.get("pvStrings").and_then(|p| p.get("enabled")) != Some(&Value::Bool(true)) || all_series(&cfg).is_empty() {
            return;
        }
        let _ = self.overview(14, false).await;
    }
}
