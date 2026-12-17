//! Zähler-Scan `/api/meter/scan` wie Node 84694cce (`routes-api.js` `runMeterScan`, Route 8629/8651) und die
//! Host-Einordnung aus `services/host-address.js` (SSRF-Prüfung).
//!
//! `POST` startet einen Lauf über `start..=end` in Schritten `step` (je `quantity` Register, FC 1–4) im Hintergrund
//! und antwortet sofort `{ok:true, running:true}`; `GET` liefert den Zustand (`state.scan`). Die Zeilen
//! `{addr, regs, s16}` bzw. `{addr, error}`; höchstens 1000.
//!
//! Nur FC 1–4 (Node-Prüfung vor dem Transport, dazu ein Nur-Lesen-Client); Ziel ist wie in Node jedes Heimnetz- oder
//! Loopback-Gerät (`isPrivateOrLoopbackHost`) – so findet man einen neuen Zähler vor dem Eintragen.

use dvhub_config::js::to_number;
use dvhub_core::events::Severity;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, error_json, handler, json};
use dvhub_core::state::SliceWriter;
use dvhub_core::{Ctx, Slice};
use dvhub_io::modbus::{ClientOptions, ModbusClient, ModbusError, ModbusReader, ReadRequest};
use dvhub_types::js::number_to_string;
use http::{Method, StatusCode};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

// --- Host-Einordnung (services/host-address.js) ---------------------------------------------------------------
// Eine Quelle in `dvhub-core` (`host_address`, auch für `dvhub-api`/`dvhub-ops`); hier nur weitergereicht.

pub use dvhub_core::host_address::{HostKind, classify_host};

/// `isPrivateOrLoopbackHost`: nur die Box selbst und das Heimnetz.
pub fn is_private_or_loopback(host: &str) -> bool {
    dvhub_core::host_address::is_private_or_loopback_host(host)
}

// --- JS-Hilfen --------------------------------------------------------------------------------------------------

/// `String(v)` für JSON-Werte – gemeinsame Quelle [`dvhub_config::js::to_js_string`] (Zahlentext aus
/// `dvhub_types::js::number_to_string`, `dvhub`).
pub fn js_string(v: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(v)
}

use dvhub_types::jsvalue::truthy;

fn num_value(x: f64) -> Value {
    // JSON.stringify: NaN/Infinity → null; ganze Zahlen ohne „.0“.
    if !x.is_finite() {
        Value::Null
    } else if x == x.trunc() && x.abs() < 9.007_199_254_740_992e15 {
        json!(x as i64)
    } else {
        json!(x)
    }
}

// --- Parameter und Lauf -----------------------------------------------------------------------------------------

/// Prüfung der Anfrage wie die Route (8629): Ziel aus `body.host || scan.host` im Heimnetz, Port 1–65535.
/// `Err((status, body))` = Ablehnung im Node-Wortlaut.
pub fn check_request(body: &Value, cfg_scan: &Value) -> Result<(), (StatusCode, Value)> {
    let host_v = if truthy(body.get("host")) { body.get("host") } else { cfg_scan.get("host") };
    let host_s = if truthy(host_v) { js_string(host_v) } else { String::new() };
    if !is_private_or_loopback(&host_s) {
        // JSON.stringify lässt `host: undefined` weg (weder Körper noch scan.host gesetzt).
        let mut b = json!({"ok": false, "error": "host_not_in_rfc1918"});
        if let (Some(h), Some(o)) = (host_v, b.as_object_mut()) {
            o.insert("host".into(), h.clone());
        }
        return Err((StatusCode::BAD_REQUEST, b));
    }
    let port_v = match body.get("port") {
        Some(Value::Null) | None => cfg_scan.get("port"),
        some => some,
    };
    let port = to_number(port_v);
    if !port.is_finite() || !(1.0..=65535.0).contains(&port) {
        return Err((StatusCode::BAD_REQUEST, json!({"ok": false, "error": "port_out_of_range", "port": num_value(port)})));
    }
    Ok(())
}

/// `p = {...cfg.scan, ...params}` und die Normierung von `runMeterScan` (start/end Zahl, step ≥ 1, quantity 1–125).
pub fn normalize_params(body: &Value, cfg_scan: &Value) -> Map<String, Value> {
    let mut p = cfg_scan.as_object().cloned().unwrap_or_default();
    if let Some(b) = body.as_object() {
        for (k, v) in b {
            p.insert(k.clone(), v.clone());
        }
    }
    let start = to_number(p.get("start"));
    let end = to_number(p.get("end"));
    let step = js_max(1.0, to_number(p.get("step")));
    let quantity = js_max(1.0, js_min(125.0, to_number(p.get("quantity"))));
    p.insert("start".into(), num_value(start));
    p.insert("end".into(), num_value(end));
    p.insert("step".into(), num_value(step));
    p.insert("quantity".into(), num_value(quantity));
    p
}

fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}

/// Die Adressfolge `for (addr = start; addr <= end; addr += step)` (NaN-Schritt: nur `start`).
pub fn addresses(start: f64, end: f64, step: f64) -> impl Iterator<Item = f64> {
    let mut addr = start;
    std::iter::from_fn(move || {
        if addr.is_nan() || end.is_nan() || addr > end {
            return None;
        }
        let a = addr;
        addr += step;
        Some(a)
    })
}

/// `Buffer.writeUInt8/16BE`: ganze Bereichsprüfung wie Node (`ERR_OUT_OF_RANGE`), NaN schreibt 0, Bruchteile
/// werden abgeschnitten.
fn wire_uint(v: f64, max: u32) -> Result<u32, String> {
    if v.is_nan() {
        return Ok(0);
    }
    if v < 0.0 || v > f64::from(max) {
        return Err(out_of_range_text(v, max));
    }
    Ok(v.trunc() as u32)
}

/// Text von Node `ERR_OUT_OF_RANGE` aus `Buffer.writeUInt8/16BE`.
pub fn out_of_range_text(v: f64, max: u32) -> String {
    let received = if v == v.trunc() && v.abs() > 4_294_967_296.0 { group(v) } else { number_to_string(v) };
    format!("The value of \"value\" is out of range. It must be >= 0 and <= {max}. Received {received}")
}

/// Node `addNumericalSeparator` (`ERR_OUT_OF_RANGE` bei ganzen Zahlen über 2^32: `5_000_000_000`).
fn group(v: f64) -> String {
    let s = number_to_string(v);
    if v != v.trunc() || !v.is_finite() {
        return s;
    }
    let (sign, digits) = s.strip_prefix('-').map_or(("", s.as_str()), |d| ("-", d));
    if digits.len() < 4 {
        return s;
    }
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('_');
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

/// Eine Scan-Anfrage wie `scanTransport.mbRequest` → `regs` oder Fehlertext im Node-Wortlaut.
pub async fn scan_read(reader: &ModbusReader, p: &Map<String, Value>, addr: f64) -> Result<Vec<u16>, String> {
    let fc_v = p.get("fc");
    let fc_n = to_number(fc_v);
    if ![1.0, 2.0, 3.0, 4.0].contains(&fc_n) {
        return Err(format!("modbus read: fc {} ist keine Lese-Funktion", js_string(fc_v)));
    }
    let unit_v = p.get("unitId");
    let unit = wire_uint(to_number(unit_v), 255)?;
    let address = wire_uint(addr, 65535)?;
    let quantity = wire_uint(to_number(p.get("quantity")), 65535)?;
    let host = match p.get("host") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(v @ (Value::Number(_) | Value::Bool(true))) => js_string(Some(v)),
        _ => "localhost".into(), // net.connect ohne Host
    };
    let port = to_number(p.get("port"));
    let timeout = to_number(p.get("timeoutMs"));
    let req = ReadRequest {
        host,
        port: port as u16,
        unit_id: unit as u8,
        fc: fc_n as u8,
        address: address as u16,
        quantity: quantity as u16,
        timeout_ms: (timeout.is_finite() && timeout > 0.0).then_some(timeout as u64),
    };
    // Node vergleicht `unit !== unitId` und `rFc !== fc` mit den Rohwerten: als Text übergeben, passt keine Antwort.
    let unit_text = !matches!(unit_v, Some(Value::Number(_)));
    let fc_text = !matches!(fc_v, Some(Value::Number(_)));
    match reader.read(&req).await {
        Ok(_) if unit_text => Err("invalid modbus response".into()),
        Ok(_) if fc_text => Err(format!("unexpected fc {}", req.fc)),
        Ok(regs) => Ok(regs),
        Err(
            ModbusError::Exception(_) | ModbusError::UnexpectedFc(_) | ModbusError::ShortResponse { .. } | ModbusError::InvalidResponse,
        ) if unit_text => Err("invalid modbus response".into()),
        Err(ModbusError::Exception(c)) => Err(format!("modbus exception {c}")),
        Err(e) => Err(e.to_string()),
    }
}

/// Zustand `state.scan` (server.js 442).
#[derive(Debug, Clone)]
pub struct ScanState {
    pub running: bool,
    pub updated_at: i64,
    pub params: Value,
    pub rows: Vec<Value>,
    pub error: Option<String>,
}

impl Default for ScanState {
    fn default() -> Self {
        Self { running: false, updated_at: 0, params: Value::Null, rows: vec![], error: None }
    }
}

impl ScanState {
    pub fn to_json(&self) -> Value {
        json!({"running": self.running, "updatedAt": self.updated_at, "params": self.params, "rows": self.rows, "error": self.error})
    }
}

/// Der Lauf (`runMeterScan` ohne Start-Sperre): Zeilen sammeln, höchstens 1000.
pub async fn run_rows(reader: &ModbusReader, p: &Map<String, Value>) -> Vec<Value> {
    let start = to_number(p.get("start"));
    let end = to_number(p.get("end"));
    let step = to_number(p.get("step"));
    let step = if p.get("step").is_some_and(Value::is_null) { f64::NAN } else { step };
    let only_non_zero = truthy(p.get("onlyNonZero"));
    let mut rows = Vec::new();
    for addr in addresses(start, end, step) {
        match scan_read(reader, p, addr).await {
            Ok(regs) => {
                if !only_non_zero || regs.iter().any(|x| *x != 0) {
                    let s16: Vec<i32> = regs.iter().map(|v| dvhub_types::js::s16(*v)).collect();
                    rows.push(json!({"addr": num_value(addr), "regs": regs, "s16": s16}));
                }
            }
            Err(e) => rows.push(json!({"addr": num_value(addr), "error": e})),
        }
        if rows.len() >= 1000 {
            break;
        }
    }
    rows
}

struct Shared {
    state: Mutex<ScanState>,
    slice: Option<SliceWriter>,
}

impl Shared {
    fn publish(&self, st: &ScanState) {
        if let Some(w) = &self.slice {
            w.set(st.to_json());
        }
    }
}

fn wall_ms(ctx: &Ctx) -> i64 {
    ctx.clock.now_ms()
}

/// Routen `GET`/`POST /api/meter/scan`.
pub fn routes(ctx: &Ctx) -> Vec<RouteDef> {
    let shared = Arc::new(Shared { state: Mutex::new(ScanState::default()), slice: ctx.state.writer(Slice::Scan).ok() });
    if let Ok(st) = shared.state.lock() {
        shared.publish(&st);
    }
    let get_shared = shared.clone();
    vec![
        RouteDef::new(
            "P05",
            Method::GET,
            PathMatch::Exact("/api/meter/scan"),
            AuthClass::LanOrToken,
            handler(move |_req: Request, _ctx: Ctx| {
                let s = get_shared.clone();
                async move {
                    let body = s.state.lock().map(|st| st.to_json()).unwrap_or(Value::Null);
                    json(StatusCode::OK, &body)
                }
            }),
        )
        .lan_group("integrations"),
        RouteDef::new(
            "P05",
            Method::POST,
            PathMatch::Exact("/api/meter/scan"),
            AuthClass::LanOrToken,
            handler(move |req: Request, ctx: Ctx| {
                let s = shared.clone();
                async move { post(req, ctx, s).await }
            }),
        ),
    ]
}

async fn post(req: Request, ctx: Ctx, s: Arc<Shared>) -> Response {
    let bytes = match axum::body::to_bytes(req.into_body(), crate::routes::MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => return error_json(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", None),
    };
    let body: Value = if bytes.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Null) | Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid_json_body", None),
            Ok(v) => v,
        }
    };
    let cfg = ctx.config.effective();
    let cfg_scan = cfg.get("scan").cloned().unwrap_or(Value::Null);
    if let Err((status, b)) = check_request(&body, &cfg_scan) {
        return json(status, &b);
    }
    let p = normalize_params(&body, &cfg_scan);
    // `runMeterScan` synchron bis zum ersten await: Sperre, Zustand, scan_start.
    {
        let Ok(mut st) = s.state.lock() else { return error_json(StatusCode::INTERNAL_SERVER_ERROR, "scan_state", None) };
        if st.running {
            // Der laufende Scan bleibt, wie er ist. Node setzt hier `running=false` (throw → .catch), die dritte Anfrage
            // startet dann einen zweiten Scan am selben Gerät (A-P05-41).
            return json(StatusCode::OK, &json!({"ok": true, "running": true}));
        }
        st.running = true;
        st.updated_at = wall_ms(&ctx);
        st.params = Value::Object(p.clone());
        st.rows = vec![];
        st.error = None;
        s.publish(&st);
    }
    ctx.events.push("scan_start", Value::Object(p.clone()), Severity::Info);
    let connect_ms = to_number(cfg.pointer("/victron/modbusConnectTimeoutMs"));
    let reader = ModbusClient::read_only(ClientOptions {
        read_only: true,
        connect_timeout: Duration::from_millis(if connect_ms > 0.0 { connect_ms as u64 } else { 5000 }),
        ..Default::default()
    });
    let s2 = s.clone();
    let events = ctx.events.clone();
    let clock = ctx.clock.clone();
    tokio::spawn(async move {
        let rows = run_rows(&reader, &p).await;
        let n = rows.len();
        if let Ok(mut st) = s2.state.lock() {
            st.rows = rows;
            st.running = false;
            st.updated_at = clock.now_ms();
            s2.publish(&st);
        }
        events.push("scan_done", json!({"rows": n}), Severity::Info);
    });
    json(StatusCode::OK, &json!({"ok": true, "running": true}))
}
