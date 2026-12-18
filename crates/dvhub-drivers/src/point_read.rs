//! Lese-Engine der Herstellerprofile: `services/inverter/point-read.js` @ 8c0f34ea, nur lesend.
//!
//! Ein Lesepunkt (oder der Netzzähler als Punkt) wird aus Modbus-Registern gelesen und dekodiert:
//! * [`decode_point_regs`] – `decodePointRegs`: Datentyp, Wortfolge (auch `swap`/`swapped`, E14), Skala,
//!   Vorzeichen `sign` (E4), Skalenfaktor `sf` (E5), `offset`, `notAvailableRaw` (Sungrow), Summen, Sentinels;
//!   Ergebnis `Number(v.toFixed(3))`, außer `exact` (Summanden von `combine`).
//! * [`read_point_value`] – `readPointValue` mit Lese-Rückruf ([`RegisterSource`]): `combine`/`combineBlock` (E4/E7),
//!   `sfAddress` mit Block bzw. „vorher/Wert/nachher“ (E5), `split` mit High/Low/High (E9), Richtungsregister
//!   `direction` (E8), dazu `quantityOf` (32 Bit ohne `quantity` = 2 Register).
//!
//! Die Konfiguration bleibt wie in Node ein JSON-Objekt ([`Conf`]); jede Umrechnung folgt der JS-Semantik
//! (`Number(...)`, Wahrheitswert, `??`). Die Fehlertexte sind die von Node (wörtlich), damit Lesefehler im Leitstand
//! gleich aussehen.

use crate::decode::decode_float32;
use crate::poller::RegisterSource;
use dvhub_config::js::{js_key_order, nullish, number_to_string, strict_eq, string_to_number, stringify, to_js_string, to_number, truthy};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::js::{round_fixed, s16};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

/// Punkt- bzw. Zähler-Config wie in Node (ein JSON-Objekt).
pub type Conf = Map<String, Value>;

/// Lesefehler mit Node-Meldung. `value_unknown` (E8): das Gerät hat geantwortet, der Wert ist aber nicht deutbar –
/// der Punkt wird geleert statt den Altwert zu halten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadError {
    pub msg: String,
    pub value_unknown: bool,
}

impl ReadError {
    fn new(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), value_unknown: false }
    }
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<String> for ReadError {
    fn from(msg: String) -> Self {
        Self::new(msg)
    }
}

type R<T> = Result<T, ReadError>;
type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const WIDE_TYPES: [&str; 3] = ["int32", "uint32", "float32"];
const SF_BLOCK_SPAN: f64 = 8.0;
const SF_MAX_ATTEMPTS: usize = 3;
const SPLIT_MAX_ATTEMPTS: usize = 3;
const COMBINE_INHERIT: [&str; 9] = ["fc", "host", "port", "unitId", "timeoutMs", "readType", "wordOrder", "signed", "notAvailableRaw"];
const MAX_COMBINE_TERMS: usize = 16;
const COMBINE_BLOCK_CONNECTION: [&str; 4] = ["fc", "host", "port", "unitId"];
const MAX_BLOCK_REGISTERS: f64 = 125.0;
const DIRECTION_BLOCK_SPAN: f64 = 16.0;
const DIRECTION_MAX_ATTEMPTS: usize = 3;
const CONNECTION_KEYS: [&str; 5] = ["fc", "host", "port", "unitId", "timeoutMs"];

// ---------------------------------------------------------------------------------------------
// Dekoder

/// `isLowWordFirst(wordOrder)` (E14): alles, was mit „l“ beginnt, dazu `swap`/`swapped`.
pub fn is_low_word_first(word_order: Option<&Value>) -> bool {
    let w = if truthy(word_order) { to_js_string(word_order) } else { "be".into() }.to_lowercase();
    w.starts_with('l') || w == "swap" || w == "swapped"
}

/// `readTypeOf(conf)`: `String(conf.readType || '').toLowerCase()`.
pub fn read_type_of(c: &Conf) -> String {
    let v = c.get("readType");
    if truthy(v) { to_js_string(v).to_lowercase() } else { String::new() }
}

/// `Number(conf[key] ?? d)`.
fn num_or(c: &Conf, key: &str, d: f64) -> f64 {
    match c.get(key) {
        None | Some(Value::Null) => d,
        v => to_number(v),
    }
}

/// `factorOf(conf, sf)`: scale × (sign < 0 ? −1 : 1) × 10^sf.
pub fn factor_of(c: &Conf, sf: Option<i32>) -> f64 {
    let mut k = num_or(c, "scale", 1.0);
    if !nullish(c.get("sign")) && to_number(c.get("sign")) < 0.0 {
        k = -k;
    }
    if let Some(sf) = sf {
        k *= pow10(sf);
    }
    k
}

/// `10 ** sf` wie V8 (`base::ieee754::pow`, auf allen Plattformen gleich): für −5 und −4 liegt V8 eine Stelle neben
/// dem nächstgelegenen Double (`10 ** -4` = 0.00009999999999999999). Skalenfaktoren liegen in −10…10.
pub(crate) fn pow10(sf: i32) -> f64 {
    match sf {
        -5 => f64::from_bits(0x3ee4_f8b5_88e3_68f0),
        -4 => f64::from_bits(0x3f1a_36e2_eb1c_432c),
        -10..=10 => format!("1e{sf}").parse().unwrap_or(f64::NAN),
        _ => 10f64.powi(sf),
    }
}

fn finish(v: f64, exact: bool) -> f64 {
    if exact { v } else { round_fixed(v, 3) }
}

fn num_list(v: Option<&Value>) -> Vec<f64> {
    match v {
        Some(Value::Array(a)) => a.iter().map(|x| to_number(Some(x))).collect(),
        _ => Vec::new(),
    }
}

/// `decodePointRegs(regs, conf, { exact, sf })`: Rohregister → Wert; `None` = kein Wert. Kann NaN liefern (ungültige
/// Skala), wie Node.
pub fn decode_point_regs(regs: &[u16], c: &Conf, exact: bool, sf: Option<i32>) -> Option<f64> {
    if regs.is_empty() {
        return None;
    }
    let scale = factor_of(c, sf);
    let offset = num_or(c, "offset", 0.0);
    let rt = read_type_of(c);
    let low_first = is_low_word_first(c.get("wordOrder"));
    if rt == "float32" {
        let v = decode_float32(regs, Some(if low_first { "le" } else { "be" }))?;
        return Some(finish(v * scale + offset, exact));
    }
    let na = num_list(c.get("notAvailableRaw"));
    if regs.len() >= 2 && (rt == "int32" || rt == "uint32") {
        let (hi, lo) = if low_first { (regs[1], regs[0]) } else { (regs[0], regs[1]) };
        let mut raw = f64::from(hi) * 65536.0 + f64::from(lo);
        if na.contains(&raw) {
            return None;
        }
        if rt == "int32" && raw > 2_147_483_647.0 {
            raw -= 4_294_967_296.0;
        }
        return Some(finish(raw * scale + offset, exact));
    }
    if !na.is_empty() && regs.iter().any(|r| na.contains(&f64::from(*r))) {
        return None;
    }
    let signed = truthy(c.get("signed"));
    if to_number(c.get("quantity")) > 1.0 && truthy(c.get("sumRegisters")) {
        let sum: f64 = regs.iter().map(|&r| if signed { f64::from(s16(r)) } else { f64::from(r) }).sum();
        return Some(finish(sum * scale + offset, exact));
    }
    let v = if signed { f64::from(s16(regs[0])) } else { f64::from(regs[0]) };
    if num_list(c.get("rawSentinels")).contains(&v) {
        return Some(v);
    }
    // Object.entries(rawSentinelMap).find(([, raw]) => Number(raw) === v) → Number(key), Schlüssel in JS-Reihenfolge.
    match c.get("rawSentinelMap") {
        Some(Value::Object(m)) => {
            if let Some((k, _)) = js_key_order(m).into_iter().find(|(_, raw)| to_number(Some(raw)) == v) {
                return Some(string_to_number(k));
            }
        }
        Some(Value::Array(a)) => {
            if let Some(i) = a.iter().position(|raw| to_number(Some(raw)) == v) {
                return Some(i as f64);
            }
        }
        _ => {}
    }
    Some(finish(v * scale + offset, exact))
}

/// `quantityOf(conf)`: `quantity`, sonst 2 für 32-bit-Typen, sonst 1.
pub fn quantity_of(c: &Conf) -> f64 {
    let q = to_number(c.get("quantity"));
    if q.fract() == 0.0 && q > 0.0 {
        return q;
    }
    if WIDE_TYPES.contains(&read_type_of(c).as_str()) { 2.0 } else { 1.0 }
}

/// `isAddress(a)`: echte ganze Zahl 0…65535.
pub fn is_address(v: Option<&Value>) -> Option<u16> {
    let x = v?.as_f64()?;
    (x.fract() == 0.0 && (0.0..=65535.0).contains(&x)).then_some(x as u16)
}

/// Template-Literal-Teil `${v ?? ''}`.
fn tpl(v: Option<&Value>) -> String {
    if nullish(v) { String::new() } else { to_js_string(v) }
}

fn conn_key(c: &Conf) -> String {
    format!("{}|{}|{}|{}", tpl(c.get("host")), tpl(c.get("port")), tpl(c.get("unitId")), tpl(c.get("fc")))
}

// ---------------------------------------------------------------------------------------------
// Anfrage wie transport.mbRequest({ ...conf, address, quantity })

/// `buf.writeUInt16BE(v)`/`writeUInt8(v)`: `+v`, außerhalb des Bereichs wirft Node, NaN wird 0, Nachkommastellen fallen.
fn buf_int(v: f64, max: f64) -> R<u32> {
    if v > max || v < 0.0 {
        return Err(ReadError::new(format!(
            "The value of \"value\" is out of range. It must be >= 0 and <= {}. Received {}",
            number_to_string(max),
            number_to_string(v)
        )));
    }
    Ok(if v.is_nan() { 0 } else { v as u32 })
}

/// Lese-Anfrage aus einer Config mit anderer Adresse/Menge. Die Verbindungsfelder liefert `applyVictronDefaults`.
pub fn request(c: &Conf, address: f64, quantity: f64) -> R<ReadRequest> {
    let fc = to_number(c.get("fc"));
    if ![1.0, 2.0, 3.0, 4.0].contains(&fc) {
        return Err(ReadError::new(format!("modbus read: fc {} ist keine Lese-Funktion", to_js_string(c.get("fc")))));
    }
    // net.connect prüft den Port (Zahl oder Zahlentext, ganzzahlig 0…65535) und wirft sonst; ohne Port nimmt Rust
    // 502 (die effektive Config trägt ihn immer). Nie still auf einen anderen Port ausweichen.
    let port = match c.get("port") {
        None | Some(Value::Null) => 502.0,
        Some(Value::String(s)) if s.trim().is_empty() => f64::NAN,
        v @ Some(Value::Number(_) | Value::String(_)) => to_number(v),
        _ => f64::NAN,
    };
    if !(port.fract() == 0.0 && (0.0..=65535.0).contains(&port)) {
        return Err(ReadError::new(format!("Port {} ist kein gültiger TCP-Port", to_js_string(c.get("port")))));
    }
    let timeout = to_number(c.get("timeoutMs"));
    Ok(ReadRequest {
        host: match c.get("host") {
            Some(Value::String(s)) => s.clone(),
            v if nullish(v) => String::new(),
            v => to_js_string(v),
        },
        port: port as u16,
        unit_id: buf_int(to_number(c.get("unitId")), 255.0)? as u8,
        fc: fc as u8,
        address: buf_int(address, 65535.0)? as u16,
        quantity: buf_int(quantity, 65535.0)? as u16,
        timeout_ms: (timeout.is_finite() && timeout > 0.0).then_some(timeout as u64),
    })
}

/// Jede Lesung der Lese-Engine ist ein Messzeitpunkt (ein Wert, Wert + Skalenfaktor, combineBlock): atomar (E7).
async fn read_regs<S: RegisterSource>(src: &S, c: &Conf, address: f64, quantity: f64) -> R<Vec<u16>> {
    let req = request(c, address, quantity)?;
    src.read_atomic(req).await.map_err(ReadError::new)
}

// ---------------------------------------------------------------------------------------------
// Takt-Zustand

/// Gemeinsamer Lesezustand: Skalenfaktoren je Takt (`sfCache`) und je Poller gemerkte Bereiche ohne
/// Wert+SF- bzw. Wert+Richtung-Block (`sfBlockUnsupported`).
#[derive(Clone, Default)]
pub struct ReadCtx {
    pub exact: bool,
    shared: Arc<Shared>,
}

type SfResult = Result<Option<i32>, String>;

#[derive(Default)]
struct Shared {
    sf_cache: Mutex<HashMap<String, watch::Receiver<Option<SfResult>>>>,
    sf_block_unsupported: Mutex<HashSet<String>>,
}

impl ReadCtx {
    pub fn new() -> Self {
        Self::default()
    }

    /// Neuer Takt: Skalenfaktoren vergessen (`cycleSfCache = new Map()`), Block-Merkliste behalten.
    pub fn new_cycle(&self) {
        if let Ok(mut c) = self.shared.sf_cache.lock() {
            c.clear();
        }
    }

    fn with_exact(&self, exact: bool) -> Self {
        Self { exact, shared: self.shared.clone() }
    }

    fn block_unsupported(&self, key: &str) -> bool {
        self.shared.sf_block_unsupported.lock().is_ok_and(|s| s.contains(key))
    }

    fn mark_block_unsupported(&self, key: String) {
        if let Ok(mut s) = self.shared.sf_block_unsupported.lock() {
            s.insert(key);
        }
    }

    fn sf_cached(&self, key: &str) -> Option<watch::Receiver<Option<SfResult>>> {
        self.shared.sf_cache.lock().ok()?.get(key).cloned()
    }

    fn sf_set(&self, key: String, rx: watch::Receiver<Option<SfResult>>) {
        if let Ok(mut c) = self.shared.sf_cache.lock() {
            c.insert(key, rx);
        }
    }
}

/// Block abgewiesen, aber einzeln lesbar (Node `blockNotReadable`, nur für Wert+Richtung): Modbus-Ausnahme 1–3 oder die
/// Verbindung erlaubt keine so große atomare Anfrage (E7 `MODBUS_ATOMIC_OVER_CAP`). Der Wert+Skalenfaktor-Block fällt
/// wie in Node nur bei Ausnahme 1–3 zurück.
fn block_not_readable(msg: &str) -> bool {
    is_exception_123(msg) || dvhub_io::modbus::is_atomic_over_cap(msg)
}

/// `/^modbus exception [123]\b/`.
fn is_exception_123(msg: &str) -> bool {
    let Some(rest) = msg.strip_prefix("modbus exception ") else { return false };
    let mut ch = rest.chars();
    matches!(ch.next(), Some('1'..='3')) && ch.next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

// ---------------------------------------------------------------------------------------------
// E5: Skalenfaktor

fn sf_key(c: &Conf) -> String {
    format!("{}|{}", conn_key(c), to_js_string(c.get("sfAddress")))
}

fn decode_scale_factor(word: u16, address: u16) -> SfResult {
    let sf = s16(word);
    if sf == -32768 {
        return Ok(None);
    }
    if !(-10..=10).contains(&sf) {
        return Err(format!("Skalenfaktor @{address} = {sf} liegt außerhalb −10…10"));
    }
    Ok(Some(sf))
}

fn assert_sf_address(c: &Conf) -> R<u16> {
    is_address(c.get("sfAddress"))
        .ok_or_else(|| ReadError::new(format!("sfAddress {} ist keine Registeradresse", to_js_string(c.get("sfAddress")))))
}

async fn wait_sf(mut rx: watch::Receiver<Option<SfResult>>) -> R<Option<i32>> {
    match rx.wait_for(Option::is_some).await {
        Ok(v) => v.clone().unwrap_or(Ok(None)).map_err(ReadError::new),
        Err(_) => Err(ReadError::new("Skalenfaktor: Lesung abgebrochen")),
    }
}

/// `readScaleFactorFresh`: die Anfrage ist beim Aufruf eingereiht, der Cache hält sofort den laufenden Wert.
fn read_sf_fresh<'a, S: RegisterSource>(c: &'a Conf, src: &'a S, ctx: &'a ReadCtx) -> BoxFut<'a, R<Option<i32>>> {
    let address = is_address(c.get("sfAddress")).unwrap_or(0);
    let started = request(c, f64::from(address), 1.0).map(|req| src.read_atomic(req));
    let (tx, rx) = watch::channel(None);
    ctx.sf_set(sf_key(c), rx);
    Box::pin(async move {
        let res: SfResult = match started {
            Err(e) => Err(e.msg),
            Ok(fut) => match fut.await {
                Ok(regs) if !regs.is_empty() => decode_scale_factor(regs[0], address),
                Ok(_) => Err(format!("Skalenfaktor @{address}: keine Antwort")),
                Err(e) => Err(e),
            },
        };
        let _ = tx.send(Some(res.clone()));
        res.map_err(ReadError::new)
    })
}

/// `readScaleFactorBefore`: aus dem Takt-Cache, sonst frisch.
fn read_sf_before<'a, S: RegisterSource>(c: &'a Conf, src: &'a S, ctx: &'a ReadCtx) -> BoxFut<'a, R<Option<i32>>> {
    match ctx.sf_cached(&sf_key(c)) {
        Some(rx) => Box::pin(wait_sf(rx)),
        None => read_sf_fresh(c, src, ctx),
    }
}

/// `readWithStableScaleFactor`: SF vorher, Wert, SF nachher – nur bei unverändertem SF; `None` = SF unbekannt.
async fn read_with_stable_sf<'a, S, T, F>(c: &'a Conf, src: &'a S, ctx: &'a ReadCtx, mut read_value: F) -> R<(Option<i32>, Option<T>)>
where
    S: RegisterSource,
    F: FnMut() -> BoxFut<'a, R<T>>,
{
    let mut sf = read_sf_before(c, src, ctx).await?;
    for _ in 0..SF_MAX_ATTEMPTS {
        if sf.is_none() {
            return Ok((None, None));
        }
        let value = read_value().await?;
        let after = read_sf_fresh(c, src, ctx).await?;
        if after == sf {
            return Ok((sf, Some(value)));
        }
        sf = after;
    }
    Err(ReadError::new(format!(
        "Skalenfaktor @{} änderte sich bei jeder Lesung ({SF_MAX_ATTEMPTS} Versuche) — kein konsistenter Wert",
        to_js_string(c.get("sfAddress"))
    )))
}

// ---------------------------------------------------------------------------------------------
// E9: split

async fn read_split_words<S: RegisterSource>(c: &Conf, src: &S) -> R<Vec<u16>> {
    let split = c.get("split");
    let (low, high) = (dvhub_config::js::prop(split, "low"), dvhub_config::js::prop(split, "high"));
    let rt = read_type_of(c);
    if rt != "int32" && rt != "uint32" {
        let shown = if nullish(c.get("readType")) { "leer".to_string() } else { to_js_string(c.get("readType")) };
        return Err(ReadError::new(format!("split braucht readType int32 oder uint32 (ist {shown})")));
    }
    let (Some(low), Some(high)) = (is_address(low), is_address(high)) else {
        return Err(ReadError::new("split braucht die Registeradressen low und high"));
    };
    let word = |address: u16| async move {
        let regs = read_regs(src, c, f64::from(address), 1.0).await?;
        regs.first().copied().ok_or_else(|| ReadError::new(format!("split: Register {address} ohne Antwort")))
    };
    let mut hi = word(high).await?;
    for _ in 0..SPLIT_MAX_ATTEMPTS {
        let lo = word(low).await?;
        let hi_after = word(high).await?;
        if hi_after == hi {
            return Ok(vec![hi, lo]);
        }
        hi = hi_after;
    }
    Err(ReadError::new(format!(
        "split: High-Wort {high} änderte sich bei jeder Lesung ({SPLIT_MAX_ATTEMPTS} Versuche) — kein konsistenter Wert"
    )))
}

// ---------------------------------------------------------------------------------------------
// E4/E7: combine

/// `combineTermConf(parent, term)`: Verbindung, Typ, Wortfolge, Vorzeichenbehaftung und `notAvailableRaw` erben,
/// der Eintrag überschreibt; `combine` fällt weg.
pub fn combine_term_conf(parent: &Conf, term: &Conf) -> Conf {
    let mut out = Conf::new();
    for k in COMBINE_INHERIT {
        if let Some(v) = parent.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    for (k, v) in term {
        out.insert(k.clone(), v.clone());
    }
    out.shift_remove("combine");
    out
}

async fn read_combined_block_terms<S: RegisterSource>(c: &Conf, terms: &[&Conf], src: &S) -> R<Option<f64>> {
    let mut confs = Vec::with_capacity(terms.len());
    for term in terms {
        if truthy(term.get("split")) || !nullish(term.get("sfAddress")) || !nullish(term.get("sunspec")) || !nullish(term.get("direction"))
        {
            return Err(ReadError::new("combineBlock: Einträge ohne split, sfAddress, sunspec und direction"));
        }
        for k in COMBINE_BLOCK_CONNECTION {
            if term.get(k).is_some() && !strict_eq(term.get(k), c.get(k)) {
                return Err(ReadError::new(format!("combineBlock: Eintrag mit eigenem {k} — alle Einträge lesen über dieselbe Anfrage")));
            }
        }
        confs.push(combine_term_conf(c, term));
    }
    let addr = |t: &Conf| to_number(t.get("address"));
    let from = confs.iter().map(addr).fold(f64::INFINITY, f64::min);
    let to = confs.iter().map(|t| addr(t) + quantity_of(t)).fold(f64::NEG_INFINITY, f64::max);
    let span = to - from;
    if span > MAX_BLOCK_REGISTERS {
        return Err(ReadError::new(format!("combineBlock: Spanne {} Register (höchstens 125)", number_to_string(span))));
    }
    let block_conf = combine_term_conf(c, &Conf::new());
    let regs = read_regs(src, &block_conf, from, span).await?;
    if (regs.len() as f64) < span {
        return Err(ReadError::new(format!("combineBlock @{}: unvollständige Antwort", number_to_string(from))));
    }
    let mut sum = 0.0;
    for t in &confs {
        let start = (addr(t) - from) as usize;
        let end = (start + quantity_of(t) as usize).min(regs.len());
        match decode_point_regs(&regs[start..end], t, true, None) {
            None => return Ok(None),
            Some(v) => sum += v,
        }
    }
    Ok(Some(sum))
}

fn sum_terms<'a, S: RegisterSource>(
    c: &'a Conf,
    terms: Vec<&'a Conf>,
    block: bool,
    src: &'a S,
    ctx: ReadCtx,
) -> BoxFut<'a, R<Option<f64>>> {
    Box::pin(async move {
        if block {
            return read_combined_block_terms(c, &terms, src).await;
        }
        let mut sum = 0.0;
        for term in terms {
            let tc = combine_term_conf(c, term);
            // Ein Summand ohne Wert macht die Summe unbekannt – nie mit einem stillen 0-W-Teil rechnen.
            match read_point_value(&tc, src, &ctx).await? {
                None => return Ok(None),
                Some(v) => sum += v,
            }
        }
        Ok(Some(sum))
    })
}

async fn read_combined<'a, S: RegisterSource>(c: &'a Conf, src: &'a S, ctx: &'a ReadCtx) -> R<Option<f64>> {
    let Some(Value::Array(list)) = c.get("combine") else { return Err(ReadError::new("combine muss eine Liste sein")) };
    if list.is_empty() {
        return Err(ReadError::new("combine braucht mindestens einen Eintrag"));
    }
    if list.len() > MAX_COMBINE_TERMS {
        return Err(ReadError::new(format!("combine: höchstens {MAX_COMBINE_TERMS} Einträge")));
    }
    let mut terms: Vec<&'a Conf> = Vec::with_capacity(list.len());
    for term in list {
        let Value::Object(t) = term else {
            return Err(ReadError::new("combine: Eintrag muss ein Register-Objekt sein (ohne verschachteltes combine)"));
        };
        if !nullish(t.get("combine")) {
            return Err(ReadError::new("combine: Eintrag muss ein Register-Objekt sein (ohne verschachteltes combine)"));
        }
        if !truthy(t.get("split")) && is_address(t.get("address")).is_none() {
            return Err(ReadError::new(format!("combine: Registeradresse fehlt oder ist ungültig ({})", to_js_string(t.get("address")))));
        }
        terms.push(t);
    }
    let block = c.get("combineBlock") == Some(&Value::Bool(true));
    let exact_ctx = ctx.with_exact(true);
    let (sf, sum) = if nullish(c.get("sfAddress")) {
        (None, sum_terms(c, terms, block, src, exact_ctx).await?)
    } else {
        assert_sf_address(c)?;
        let (sf, v) = read_with_stable_sf(c, src, ctx, || sum_terms(c, terms.clone(), block, src, exact_ctx.clone())).await?;
        if sf.is_none() {
            return Ok(None);
        }
        (sf, v.flatten())
    };
    let Some(sum) = sum else { return Ok(None) };
    Ok(Some(round_fixed(sum * factor_of(c, sf) + num_or(c, "offset", 0.0), 3)))
}

// ---------------------------------------------------------------------------------------------
// E8: direction

struct Direction {
    address: u16,
    /// Rohwert → Faktor, in Node-Reihenfolge (`Map`: erster Eintrag behält seinen Platz).
    factors: Vec<(u32, f64)>,
}

fn parse_direction(c: &Conf) -> R<Direction> {
    let Some(Value::Object(d)) = c.get("direction") else {
        return Err(ReadError::new("direction muss ein Objekt { address, values } sein"));
    };
    let Some(address) = is_address(d.get("address")) else {
        return Err(ReadError::new(format!("direction.address {} ist keine Registeradresse", to_js_string(d.get("address")))));
    };
    let values = match d.get("values") {
        Some(Value::Object(v)) if !v.is_empty() => v,
        _ => return Err(ReadError::new("direction.values braucht mindestens einen Rohwert mit Faktor 1 oder -1")),
    };
    let mut factors: Vec<(u32, f64)> = Vec::new();
    for (raw, factor) in js_key_order(values) {
        let n = string_to_number(raw);
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) || n > 65535.0 {
            return Err(ReadError::new(format!("direction.values: Rohwert „{raw}“ ist kein Registerwert 0…65535")));
        }
        let f = match factor.as_f64() {
            Some(f) if f == 1.0 || f == -1.0 => f,
            _ => return Err(ReadError::new(format!("direction.values[{raw}] muss 1 oder -1 sein (ist {})", stringify(Some(factor))))),
        };
        let key = n as u32;
        match factors.iter_mut().find(|(k, _)| *k == key) {
            Some(e) => e.1 = f,
            None => factors.push((key, f)),
        }
    }
    if !nullish(c.get("sign")) {
        return Err(ReadError::new("direction und sign schließen sich aus — das Vorzeichen kommt aus dem Richtungsregister"));
    }
    Ok(Direction { address, factors })
}

fn apply_direction(value: Option<f64>, raw: u16, dir: &Direction) -> R<Option<f64>> {
    let Some(value) = value else { return Ok(None) };
    let Some((_, factor)) = dir.factors.iter().find(|(k, _)| *k == u32::from(raw)) else {
        let known: Vec<String> = dir.factors.iter().map(|(k, _)| k.to_string()).collect();
        return Err(ReadError {
            msg: format!(
                "Richtungsregister @{} meldet {raw} — keine bekannte Richtung (bekannt: {}), Wert bleibt leer",
                dir.address,
                known.join(", ")
            ),
            value_unknown: true,
        });
    };
    let signed = value.abs() * factor;
    Ok(Some(if signed == 0.0 { 0.0 } else { signed }))
}

async fn read_with_direction<S: RegisterSource>(c: &Conf, src: &S, ctx: &ReadCtx) -> R<Option<f64>> {
    let dir = parse_direction(c)?;
    let mut inner = c.clone();
    inner.shift_remove("direction");
    let plain = nullish(c.get("combine")) && !truthy(c.get("split")) && nullish(c.get("sfAddress"));
    if let (true, Some(addr)) = (plain, is_address(c.get("address"))) {
        let q = quantity_of(c);
        let (a, d) = (f64::from(addr), f64::from(dir.address));
        let from = a.min(d);
        let to = (a + q).max(d + 1.0);
        let key = format!("{}|{}|{}", conn_key(c), number_to_string(from), number_to_string(to - from));
        if to - from <= DIRECTION_BLOCK_SPAN && !ctx.block_unsupported(&key) {
            match read_regs(src, &inner, from, to - from).await {
                Ok(block) => {
                    if (block.len() as f64) < to - from {
                        return Err(ReadError::new(format!("Wert/Richtung-Block @{}: unvollständige Antwort", number_to_string(from))));
                    }
                    let start = (a - from) as usize;
                    let value = decode_point_regs(&block[start..(start + q as usize).min(block.len())], &inner, ctx.exact, None);
                    return apply_direction(value, block[(d - from) as usize], &dir);
                }
                // Block abgewiesen (Modbus-Ausnahme 1–3 oder über dem Registerdeckel, E7), aber einzeln lesbar.
                Err(e) if block_not_readable(&e.msg) => ctx.mark_block_unsupported(key),
                Err(e) => return Err(e),
            }
        }
    }
    let mut connection = Conf::new();
    for k in CONNECTION_KEYS {
        if let Some(v) = c.get(k) {
            connection.insert(k.into(), v.clone());
        }
    }
    let read_direction = || async {
        let regs = read_regs(src, &connection, f64::from(dir.address), 1.0).await?;
        regs.first().copied().ok_or_else(|| ReadError::new(format!("Richtung @{}: keine Antwort", dir.address)))
    };
    let mut before = read_direction().await?;
    for _ in 0..DIRECTION_MAX_ATTEMPTS {
        let value = read_point_value(&inner, src, ctx).await?;
        let after = read_direction().await?;
        if after == before {
            return apply_direction(value, before, &dir);
        }
        before = after;
    }
    Err(ReadError::new(format!(
        "Richtung @{} änderte sich bei jeder Lesung ({DIRECTION_MAX_ATTEMPTS} Versuche) — kein konsistenter Wert",
        dir.address
    )))
}

// ---------------------------------------------------------------------------------------------
// readPointValue

/// `readPointValue(conf, read, ctx)`: liest einen Lesepunkt und dekodiert ihn. Ohne `combine`/`split`/`sfAddress`/
/// `direction` genau eine Anfrage (fehlendes `quantity` wird ergänzt).
pub fn read_point_value<'a, S: RegisterSource>(c: &'a Conf, src: &'a S, ctx: &'a ReadCtx) -> BoxFut<'a, R<Option<f64>>> {
    Box::pin(async move {
        if !nullish(c.get("direction")) {
            return read_with_direction(c, src, ctx).await;
        }
        match c.get("combine") {
            Some(Value::Array(_)) => return read_combined(c, src, ctx).await,
            v if !nullish(v) => return Err(ReadError::new("combine muss eine Liste sein")),
            _ => {}
        }
        let split = truthy(c.get("split"));
        let decode_conf: std::borrow::Cow<'_, Conf> = if split {
            let mut d = c.clone();
            d.insert("wordOrder".into(), Value::String("be".into()));
            std::borrow::Cow::Owned(d)
        } else {
            std::borrow::Cow::Borrowed(c)
        };
        let read_value = || -> BoxFut<'a, R<Vec<u16>>> {
            Box::pin(async move {
                if split {
                    return read_split_words(c, src).await;
                }
                let q = if nullish(c.get("quantity")) { quantity_of(c) } else { to_number(c.get("quantity")) };
                read_regs(src, c, to_number(c.get("address")), q).await
            })
        };
        if nullish(c.get("sfAddress")) {
            let regs = read_value().await?;
            return Ok(decode_point_regs(&regs, &decode_conf, ctx.exact, None));
        }
        let sfa = assert_sf_address(c)?;
        let q = quantity_of(c);
        if let (false, Some(addr)) = (split, is_address(c.get("address"))) {
            let (a, s) = (f64::from(addr), f64::from(sfa));
            let from = a.min(s);
            let to = (a + q).max(s + 1.0);
            let key = format!("{}|{}|{}", conn_key(c), number_to_string(from), number_to_string(to - from));
            if to - from <= SF_BLOCK_SPAN && !ctx.block_unsupported(&key) {
                match read_regs(src, c, from, to - from).await {
                    Ok(block) => {
                        if (block.len() as f64) < to - from {
                            return Err(ReadError::new(format!(
                                "Wert/Skalenfaktor-Block @{}: unvollständige Antwort",
                                number_to_string(from)
                            )));
                        }
                        let sf = decode_scale_factor(block[(s - from) as usize], sfa).map_err(ReadError::new)?;
                        let (tx, rx) = watch::channel(Some(Ok(sf)));
                        drop(tx);
                        ctx.sf_set(sf_key(c), rx);
                        let Some(sf) = sf else { return Ok(None) };
                        let start = (a - from) as usize;
                        return Ok(decode_point_regs(&block[start..(start + q as usize).min(block.len())], c, ctx.exact, Some(sf)));
                    }
                    Err(e) if is_exception_123(&e.msg) => ctx.mark_block_unsupported(key),
                    Err(e) => return Err(e),
                }
            }
        }
        let (sf, value) = read_with_stable_sf(c, src, ctx, read_value).await?;
        match (sf, value) {
            (Some(sf), Some(regs)) => Ok(decode_point_regs(&regs, &decode_conf, ctx.exact, Some(sf))),
            _ => Ok(None),
        }
    })
}

/// `awaitsSunspec(conf)`: wartet ein Eintrag noch auf die SunSpec-Auflösung?
pub fn awaits_sunspec(c: &Conf) -> bool {
    truthy(c.get("sunspec")) && nullish(c.get("address"))
}

/// `assertReadableAddress(conf, label)`.
pub fn assert_readable_address(c: &Conf, label: &str) -> R<()> {
    if matches!(c.get("combine"), Some(Value::Array(_))) || truthy(c.get("split")) {
        return Ok(());
    }
    if is_address(c.get("address")).is_none() {
        return Err(ReadError::new(format!("{label}: Registeradresse fehlt oder ist ungültig ({})", to_js_string(c.get("address")))));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn conf(v: Value) -> Conf {
        match v {
            Value::Object(m) => m,
            _ => panic!("objekt"),
        }
    }

    #[test]
    fn wortfolge_aliase_wie_node() {
        for (wo, low) in [("be", false), ("LE", true), ("little", true), ("swap", true), ("Swapped", true), ("x", false), ("", false)] {
            assert_eq!(is_low_word_first(Some(&json!(wo))), low, "{wo}");
        }
        assert!(!is_low_word_first(None));
    }

    #[test]
    fn ausnahme_1_bis_3() {
        assert!(is_exception_123("modbus exception 2"));
        assert!(is_exception_123("modbus exception 3 (x)"));
        assert!(!is_exception_123("modbus exception 4"));
        assert!(!is_exception_123("modbus exception 10"));
        assert!(!is_exception_123("modbus timeout"));
    }

    #[test]
    fn ungueltiger_port_ist_ein_fehler() {
        let ok = |p: Value| request(&conf(json!({"fc": 3, "port": p})), 1.0, 1.0).map(|r| r.port);
        assert_eq!(ok(json!(1502)), Ok(1502));
        assert_eq!(ok(json!("502")), Ok(502));
        assert_eq!(request(&conf(json!({"fc": 3})), 1.0, 1.0).map(|r| r.port), Ok(502));
        for bad in [json!(70000), json!(-1), json!(502.5), json!("x"), json!(" "), json!(true), json!([502])] {
            assert!(ok(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn grundfaelle() {
        let c = conf(json!({"readType": "int32", "wordOrder": "swapped", "notAvailableRaw": [2147483647], "scale": 0.1, "sign": -1}));
        assert_eq!(decode_point_regs(&[0xffff, 0x7fff], &c, false, None), None);
        assert_eq!(decode_point_regs(&[100, 0], &c, false, None), Some(-10.0));
        let s = conf(json!({"scale": 1}));
        assert_eq!(decode_point_regs(&[1234], &s, false, Some(-2)), Some(12.34));
        assert_eq!(quantity_of(&conf(json!({"readType": "Float32"}))), 2.0);
    }
}
