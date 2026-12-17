//! Modbus-Gesundheit je Sungrow-Verbindung: `services/inverter/modbus-health.js` @84694cce.
//!
//! Zählt jede Anfrage und jeden Fehler (N5/M7b), misst den gleitenden Median der Antwortzeit (ohne die ersten 60 s)
//! und fasst Fehler-Häufungen in Sammelfenstern zusammen (M22): die erste Meldung sofort (`sungrow_modbus_error`),
//! weitere im Fenster nur gezählt (`sungrow_modbus_error_summary`), bei anhaltender Störung wächst das Fenster bis
//! 15 min. Alle Abstände monoton (A23 b); die Wanduhr steht nur in `lastError.at`.

use crate::log::{Level, PushLog};
use crate::sungrow::util::{num, opt};
use regex_lite_shim::Re;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

const REQ_WINDOW_MS: f64 = 10_000.0;
const DAY_MS: f64 = 86_400_000.0;
const MAX_REQ_TIMES: usize = 2048;
const RESP_SAMPLES: usize = 30;
const STARTUP_MS: f64 = 60_000.0;
const ERROR_WINDOW_MS: f64 = 60_000.0;
const ERROR_WINDOW_MAX_MS: f64 = 15.0 * 60_000.0;

/// Uhren der Gesundheit: Wanduhr (Anzeige) und monoton (alle Abstände).
pub trait HealthClock: Send + Sync {
    fn wall_ms(&self) -> i64;
    fn mono_ms(&self) -> f64;
}

fn median(arr: &VecDeque<f64>) -> Option<f64> {
    if arr.is_empty() {
        return None;
    }
    let mut s: Vec<f64> = arr.iter().copied().collect();
    s.sort_by(f64::total_cmp);
    let m = s.len() >> 1;
    Some(if s.len() % 2 == 1 { s[m] } else { dvhub_types::js::math_round((s[m - 1] + s[m]) / 2.0) })
}

/// Fehlerart (M22): `exception` (Code = Nummer), `refused`, `unreachable`, `timeout`, `reset`, `other`.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrKind {
    pub kind: &'static str,
    /// Zahl (Ausnahme) oder Text (`ECONNREFUSED` …) oder nichts.
    pub code: Value,
}

/// Kleine Regex-Ersatzfunktionen (kein `regex` im Arbeitsbereich): nur die Muster aus `modbus-health.js`.
mod regex_lite_shim {
    pub struct Re;
    impl Re {
        /// Erste Fundstelle eines der Wörter (ohne Groß-/Kleinschreibung), als Großbuchstaben.
        pub fn find_word(hay: &str, words: &[&str]) -> Option<String> {
            let low = hay.to_ascii_lowercase();
            let mut best: Option<(usize, &str)> = None;
            for w in words {
                if let Some(i) = low.find(&w.to_ascii_lowercase())
                    && best.is_none_or(|(b, _)| i < b)
                {
                    best = Some((i, w));
                }
            }
            best.map(|(_, w)| w.to_ascii_uppercase())
        }
        pub fn has(hay: &str, words: &[&str]) -> bool {
            Self::find_word(hay, words).is_some()
        }
        /// `/modbus exception (\d+)/i`
        pub fn modbus_exception(hay: &str) -> Option<u32> {
            let low = hay.to_ascii_lowercase();
            let mut from = 0;
            while let Some(i) = low[from..].find("modbus exception ") {
                let start = from + i + "modbus exception ".len();
                let digits: String = low[start..].chars().take_while(char::is_ascii_digit).collect();
                if !digits.is_empty() {
                    return digits.parse().ok();
                }
                from = start;
            }
            None
        }
    }
}

/// `classifyModbusError(message, errCode)`.
pub fn classify_modbus_error(message: &str, err_code: Option<&str>) -> ErrKind {
    let c = err_code.unwrap_or("");
    let both = format!("{c} {message}");
    if let Some(n) = Re::modbus_exception(message) {
        return ErrKind { kind: "exception", code: Value::from(n) };
    }
    let pick = |words: &[&str]| -> Value {
        if Re::has(c, words) {
            return Value::from(c.to_ascii_uppercase());
        }
        Re::find_word(message, words).map_or(Value::Null, Value::from)
    };
    if Re::has(&both, &["ECONNREFUSED"]) {
        return ErrKind { kind: "refused", code: Value::from("ECONNREFUSED") };
    }
    let unreach = ["EHOSTUNREACH", "ENETUNREACH", "EHOSTDOWN"];
    if Re::has(&both, &unreach) {
        return ErrKind { kind: "unreachable", code: pick(&unreach) };
    }
    if Re::has(&both, &["ETIMEDOUT", "timeout"]) {
        return ErrKind { kind: "timeout", code: if Re::has(&both, &["ETIMEDOUT"]) { Value::from("ETIMEDOUT") } else { Value::Null } };
    }
    if Re::has(&both, &["ECONNRESET", "EPIPE", "connection closed", "socket", "not connected"]) {
        return ErrKind { kind: "reset", code: pick(&["ECONNRESET", "EPIPE"]) };
    }
    ErrKind { kind: "other", code: if c.is_empty() { Value::Null } else { Value::from(c) } }
}

/// `sanitizeModbusMessage`: keine Adressen ins Protokoll (Portal, App).
pub fn sanitize_modbus_message(message: &str) -> String {
    // 1) `connect|getaddrinfo|read|write E… <ziel>` → nur Wort + Code.
    let mut out = String::with_capacity(message.len());
    let toks: Vec<&str> = message.split(' ').collect();
    let mut i = 0;
    while i < toks.len() {
        let t = toks[i];
        let word = t.trim_start_matches(|ch: char| !ch.is_ascii_alphanumeric());
        let is_verb = ["connect", "getaddrinfo", "read", "write"].contains(&word);
        let next_code =
            toks.get(i + 1).is_some_and(|n| n.len() > 1 && n.starts_with('E') && n[1..].chars().all(|ch| ch.is_ascii_uppercase()));
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(t);
        if is_verb && next_code && toks.get(i + 2).is_some_and(|z| !z.is_empty()) {
            out.push(' ');
            out.push_str(toks[i + 1]);
            i += 3;
            continue;
        }
        i += 1;
    }
    // 2) IPv4 (mit Port) → <adresse>.
    replace_ipv4(&out)
}

fn replace_ipv4(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        let boundary = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if boundary
            && b[i].is_ascii_digit()
            && let Some(end) = ipv4_end(b, i)
        {
            out.push_str("<adresse>");
            i = end;
            continue;
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

fn ipv4_end(b: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    for part in 0..4 {
        let s = i;
        while i < b.len() && b[i].is_ascii_digit() && i - s < 3 {
            i += 1;
        }
        if i == s {
            return None;
        }
        if part < 3 {
            if i < b.len() && b[i] == b'.' {
                i += 1;
            } else {
                return None;
            }
        }
    }
    if i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        return None;
    }
    let mut end = i;
    if i < b.len() && b[i] == b':' {
        let mut j = i + 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > i + 1 && !(j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_')) {
            end = j;
        }
    }
    Some(end)
}

fn code_label(kind: &str, code: &Value) -> String {
    if kind == "exception" {
        return format!("Ausnahme {}", crate::sungrow::util::js_num_text(code.as_f64().unwrap_or(f64::NAN)));
    }
    match code {
        Value::String(s) if !s.is_empty() => return s.clone(),
        Value::Number(n) => return n.to_string(),
        _ => {}
    }
    match kind {
        "timeout" => "Timeout",
        "reset" => "Verbindung getrennt",
        "unreachable" => "nicht erreichbar",
        "refused" => "ECONNREFUSED",
        _ => "Fehler",
    }
    .into()
}

/// Angaben zur Anfrage (`modbusRequestInfo`): FC, Draht-Adresse, Menge, Wert.
#[derive(Debug, Clone, Default)]
pub struct RequestInfo {
    pub err_code: Option<String>,
    pub fc: Option<u8>,
    pub address: Option<u16>,
    pub quantity: Option<u16>,
    pub value: Value,
}

impl RequestInfo {
    /// Lesen (`mbRequest`).
    pub fn read(fc: u8, address: u16, quantity: u16, err_code: Option<String>) -> Self {
        Self { err_code, fc: Some(fc), address: Some(address), quantity: Some(quantity), value: Value::Null }
    }
    /// Schreiben (`mbWriteSingle` FC 6 / `mbWriteMultiple` FC 16 mit einem Wort).
    pub fn write(fc: u8, address: u16, value: u16, err_code: Option<String>) -> Self {
        Self { err_code, fc: Some(fc), address: Some(address), quantity: Some(1), value: Value::from(value) }
    }
}

struct Win {
    start: f64,
    len_ms: f64,
    count: u64,
    logged: bool,
    kinds: BTreeMap<String, u64>,
    codes: BTreeMap<String, u64>,
}

struct Inner {
    total: u64,
    req_times: Vec<f64>,
    err_times: VecDeque<f64>,
    last_error: Option<Value>,
    resp: VecDeque<f64>,
    started_at: Option<f64>,
    win: Option<Win>,
    storm_len_ms: f64,
    last_error_at: f64,
    /// Reihenfolge der Schlüssel in `kinds`/`codes` wie JS-Objekte (Einfügereihenfolge).
    kinds_order: Vec<String>,
    codes_order: Vec<String>,
}

/// `createModbusHealth(now, { pushLog, wr, source })`.
pub struct ModbusHealth {
    clock: Arc<dyn HealthClock>,
    push_log: Option<PushLog>,
    wr: Option<String>,
    source: Option<String>,
    inner: Mutex<Inner>,
}

impl ModbusHealth {
    pub fn new(clock: Arc<dyn HealthClock>, push_log: Option<PushLog>, wr: Option<&str>, source: Option<&str>) -> Self {
        Self {
            clock,
            push_log,
            wr: wr.map(str::to_string),
            source: source.map(str::to_string),
            inner: Mutex::new(Inner {
                total: 0,
                req_times: Vec::new(),
                err_times: VecDeque::new(),
                last_error: None,
                resp: VecDeque::new(),
                started_at: None,
                win: None,
                storm_len_ms: 0.0,
                last_error_at: 0.0,
                kinds_order: Vec::new(),
                codes_order: Vec::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wr_label(&self) -> String {
        match self.wr.as_deref() {
            Some("master") => "Master".into(),
            Some("slave") => "Slave".into(),
            Some(w) if !w.is_empty() => w.into(),
            _ => "WR".into(),
        }
    }

    fn close_window(&self, s: &mut Inner) {
        let Some(win) = s.win.take() else { return };
        let extra = win.count - u64::from(win.logged);
        if extra > 0
            && let Some(log) = &self.push_log
        {
            // JS: nach Anzahl absteigend sortiert, stabil → bei Gleichstand der zuerst eingefügte Schlüssel.
            let max = win.codes.values().copied().max().unwrap_or(0);
            let top = s.codes_order.iter().find(|k| win.codes.get(*k).copied() == Some(max)).cloned().unwrap_or_else(|| "Fehler".into());
            let span_s = dvhub_types::js::math_round(win.len_ms / 1000.0);
            let ordered = |order: &[String], m: &BTreeMap<String, u64>| {
                let mut o = Map::new();
                for k in order {
                    if let Some(n) = m.get(k) {
                        o.insert(k.clone(), Value::from(*n));
                    }
                }
                Value::Object(o)
            };
            log(
                "sungrow_modbus_error_summary",
                json!({
                    "wr": self.wr, "source": self.source, "count": win.count, "windowS": num(span_s),
                    "kinds": ordered(&s.kinds_order, &win.kinds), "codes": ordered(&s.codes_order, &win.codes),
                    "text": format!("{} Fehler in {} s, {}, {}", win.count, crate::sungrow::util::js_num_text(span_s), self.wr_label(), top),
                }),
                Level::Warn,
            );
        }
        s.storm_len_ms = if win.count > 1 { ERROR_WINDOW_MAX_MS.min(win.len_ms * 2.0) } else { 0.0 };
    }

    fn close_if_due(&self, s: &mut Inner, t: f64) {
        if s.win.as_ref().is_some_and(|w| t - w.start >= w.len_ms) {
            self.close_window(s);
        }
    }

    fn report_error(&self, s: &mut Inner, entry: Value, kind: &str, code: &Value, t: f64) {
        let Some(log) = &self.push_log else { return };
        self.close_if_due(s, t);
        if s.win.is_none() {
            let in_storm = s.storm_len_ms > 0.0 && t - s.last_error_at < ERROR_WINDOW_MS;
            s.win = Some(Win {
                start: t,
                len_ms: if in_storm { s.storm_len_ms } else { ERROR_WINDOW_MS },
                count: 0,
                logged: !in_storm,
                kinds: BTreeMap::new(),
                codes: BTreeMap::new(),
            });
            s.kinds_order.clear();
            s.codes_order.clear();
            if !in_storm {
                s.storm_len_ms = 0.0;
                log("sungrow_modbus_error", entry, Level::Warn);
            }
        }
        let cl = code_label(kind, code);
        if let Some(w) = s.win.as_mut() {
            w.count += 1;
            *w.kinds.entry(kind.to_string()).or_insert(0) += 1;
            *w.codes.entry(cl.clone()).or_insert(0) += 1;
        }
        s.last_error_at = t;
        if !s.kinds_order.iter().any(|k| k == kind) {
            s.kinds_order.push(kind.to_string());
        }
        if !s.codes_order.contains(&cl) {
            s.codes_order.push(cl);
        }
    }

    fn trim_req(s: &mut Inner, t: f64) {
        let cut = t - REQ_WINDOW_MS;
        if s.req_times.len() > MAX_REQ_TIMES || s.req_times.first().is_some_and(|x| *x < cut) {
            s.req_times.retain(|x| *x >= cut);
        }
    }

    /// Eine Anfrage zählen (`record(ok, ms, errMsg, info)`).
    pub fn record(&self, ok: bool, ms: f64, err_msg: &str, info: Option<&RequestInfo>) {
        let t = self.clock.mono_ms();
        let mut s = self.lock();
        self.close_if_due(&mut s, t);
        if s.started_at.is_none() {
            s.started_at = Some(t);
        }
        s.total += 1;
        s.req_times.push(t);
        Self::trim_req(&mut s, t);
        if ok {
            if t - s.started_at.unwrap_or(t) >= STARTUP_MS && ms.is_finite() && ms >= 0.0 {
                s.resp.push_back(ms);
                if s.resp.len() > RESP_SAMPLES {
                    s.resp.pop_front();
                }
            }
            return;
        }
        s.err_times.push_back(t);
        let day = t - DAY_MS;
        while s.err_times.front().is_some_and(|x| *x < day) {
            s.err_times.pop_front();
        }
        let ErrKind { kind, code } = classify_modbus_error(err_msg, info.and_then(|i| i.err_code.as_deref()));
        let message: String = sanitize_modbus_message(err_msg).chars().take(200).collect();
        s.last_error = Some(json!({ "message": message, "kind": kind, "code": code, "at": self.clock.wall_ms() }));
        let address = info.and_then(|i| i.address);
        let entry = json!({
            "wr": self.wr, "source": self.source, "kind": kind, "code": code, "fc": info.and_then(|i| i.fc),
            "address": address, "register": address.map(|a| u32::from(a) + 1),
            "quantity": info.and_then(|i| i.quantity), "value": info.map_or(Value::Null, |i| i.value.clone()), "message": message,
        });
        self.report_error(&mut s, entry, kind, &code, t);
    }

    /// Stand für die Kachel (`snapshot()`).
    pub fn snapshot(&self) -> Value {
        let t = self.clock.mono_ms();
        let mut s = self.lock();
        self.close_if_due(&mut s, t);
        let cut = t - REQ_WINDOW_MS;
        let recent: Vec<f64> = s.req_times.iter().copied().filter(|x| *x >= cut).collect();
        let span_s = if recent.len() > 1 { ((t - recent[0]) / 1000.0).max(1.0) } else { 1.0 };
        let day = t - DAY_MS;
        let errors_24h = s.err_times.iter().filter(|x| **x >= day).count();
        let rps = if recent.is_empty() { 0.0 } else { dvhub_types::js::math_round((recent.len() as f64 / span_s) * 10.0) / 10.0 };
        json!({
            "totalRequests": s.total,
            "requestsPerSec": num(rps),
            "responseMs": opt(median(&s.resp)),
            "errors24h": errors_24h,
            "lastError": s.last_error.clone(),
        })
    }

    /// Gleitender Median der Antwortzeit (nach der Startphase) oder `None`.
    pub fn response_ms(&self) -> Option<f64> {
        median(&self.lock().resp)
    }
}
