//! Anzulegende Werte der Bundesnetzagentur (Node `bundesnetzagentur-applicable-values.js` @84694cce).
//!
//! Quelle wählbar (`referenceData.applicableValueSource`): Standard „dvhub“ = fertiger Stand von dvhub.online
//! (`/v1/pv/eeg-applicable-values`, Prüfsumme wird nachgerechnet) mit Rückfall direkt auf die Excel-Dateien der
//! BNetzA; „public“ = nur direkt. Abruf nur mit eingetragener PV-Anlage (kWp + Inbetriebnahme), wöchentlich, nach
//! Fehlschlag 6 h Pause (ohne Stand 1 h). Cache-Datei wie Node (`reference-data/bundesnetzagentur-applicable-values.json`).
//!
//! Rust hat nur einen Prozess: der Web-Prozess-Teil (`ownsRefresh: false`, Nachlesen der Datei) entfällt (A-P14-13).

use crate::fetch::{Fetch, Request};
use crate::js::{self, jnum};
use async_trait::async_trait;
use dvhub_core::{EventLog, Severity};
use regex_lite::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

pub const BUNDESNETZAGENTUR_BASE_URL: &str = "https://www.bundesnetzagentur.de";
pub const BUNDESNETZAGENTUR_ARCHIVE_URL: &str =
    "https://www.bundesnetzagentur.de/DE/Fachthemen/ElektrizitaetundGas/ErneuerbareEnergien/EEG_Foerderung/Archiv_VergSaetze/start.html";
pub const CENTRAL_APPLICABLE_VALUES_PATH: &str = "/v1/pv/eeg-applicable-values";
const CENTRAL_TIMEOUT_MS: u64 = 20_000;
const DIRECT_TIMEOUT_MS: u64 = 60_000;
pub const APPLICABLE_VALUE_REFRESH_MS: i64 = 7 * 24 * 3_600_000;
pub const APPLICABLE_VALUE_RETRY_MS: i64 = 6 * 3_600_000;
pub const APPLICABLE_VALUE_RETRY_EMPTY_MS: i64 = 3_600_000;
pub const APPLICABLE_VALUE_DIRECT_COMPLETION_MS: i64 = 24 * 3_600_000;
pub const APPLICABLE_VALUE_TICK_MS: u64 = 15 * 60_000;
pub const VIA_CENTRAL: &str = "dvhub_online";
pub const VIA_DIRECT: &str = "bundesnetzagentur";
/// Cache-Datei relativ zum Datenordner (Node `APPLICABLE_VALUES_CACHE_PATH`).
pub const CACHE_FILE: &str = "reference-data/bundesnetzagentur-applicable-values.json";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap_or_else(|e| panic!("Regex {pat}: {e}")))
}

fn decode_html(v: &str) -> String {
    v.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">")
}

fn decode_xml(v: &str) -> String {
    static HEX: OnceLock<Regex> = OnceLock::new();
    static DEC: OnceLock<Regex> = OnceLock::new();
    let s = decode_html(v);
    let s = re(&HEX, r"(?i)&#x([0-9a-f]+);")
        .replace_all(&s, |c: &regex_lite::Captures<'_>| from_code_point(u32::from_str_radix(&c[1], 16).ok()));
    re(&DEC, r"&#(\d+);").replace_all(&s, |c: &regex_lite::Captures<'_>| from_code_point(c[1].parse().ok())).into_owned()
}

/// `String.fromCodePoint` (ungültig wirft in Node – hier Ersatzzeichen).
fn from_code_point(cp: Option<u32>) -> String {
    cp.and_then(char::from_u32).unwrap_or('\u{fffd}').to_string()
}

/// `normalizeNumber`: Zahl → endlich oder `None`; Text mit Komma → Zahl; sonst `None`.
fn normalize_number(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        Some(Value::String(s)) => js::finite(js::string_to_number(&s.replacen(',', ".", 1))),
        _ => None,
    }
}

/// `round2(value, {nullOnInvalid: true})` mit `Number(value)`.
fn round2(v: Option<&Value>) -> Option<f64> {
    js::round2_signed(js::number(v))
}

fn column_to_number(label: &str) -> i64 {
    label.chars().fold(0, |t, c| t * 26 + (c as i64 - 64))
}

fn parse_shared_strings_xml(xml: &str) -> Vec<String> {
    static SI: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    re(&SI, r"<si\b[^>]*>([\s\S]*?)</si>")
        .captures_iter(xml)
        .map(|m| {
            let text: String = re(&T, r"<t(?:\s+[^>]*)?>([\s\S]*?)</t>").captures_iter(&m[1]).map(|t| decode_xml(&t[1])).collect();
            text.trim().to_string()
        })
        .collect()
}

/// Eine Tabellenzeile: Nummer und Zellen in Dokumentreihenfolge (wie die Schlüsselreihenfolge des Node-Objekts).
struct Row {
    cells: Vec<(String, String)>,
}

impl Row {
    fn get(&self, col: &str) -> Option<&str> {
        self.cells.iter().find(|(c, _)| c == col).map(|(_, v)| v.as_str())
    }
    fn set(&mut self, col: &str, v: String) {
        match self.cells.iter_mut().find(|(c, _)| c == col) {
            Some(e) => e.1 = v,
            None => self.cells.push((col.to_string(), v)),
        }
    }
}

fn parse_worksheet_rows(xml: &str, shared: &[String]) -> Vec<Row> {
    static ROW: OnceLock<Regex> = OnceLock::new();
    static CELL: OnceLock<Regex> = OnceLock::new();
    static TYPE: OnceLock<Regex> = OnceLock::new();
    static V: OnceLock<Regex> = OnceLock::new();
    static T: OnceLock<Regex> = OnceLock::new();
    re(&ROW, r#"<row\b[^>]*r="(\d+)"[^>]*>([\s\S]*?)</row>"#)
        .captures_iter(xml)
        .map(|rm| {
            let mut row = Row { cells: Vec::new() };
            for cm in re(&CELL, r#"<c\b[^>]*r="([A-Z]+)\d+"([^>]*?)(?:/>|>([\s\S]*?)</c>)"#).captures_iter(&rm[2]) {
                let column = &cm[1];
                let attrs = cm.get(2).map_or("", |m| m.as_str());
                let inner = cm.get(3).map_or("", |m| m.as_str());
                let ty = re(&TYPE, r#"\bt="([^"]+)""#).captures(attrs).map_or(String::new(), |c| c[1].to_string());
                let raw = re(&V, r"<v>([\s\S]*?)</v>").captures(inner).map(|c| c[1].to_string());
                let inline = re(&T, r"<t(?:\s+[^>]*)?>([\s\S]*?)</t>").captures(inner).map(|c| c[1].to_string());
                if ty == "s" {
                    let idx = js::number(raw.as_deref().map(|r| Value::String(r.into())).as_ref());
                    if idx.fract() == 0.0 && idx >= 0.0 && (idx as usize) < shared.len() {
                        row.set(column, shared[idx as usize].clone());
                    }
                    continue;
                }
                if ty == "inlineStr"
                    && let Some(t) = inline
                {
                    row.set(column, decode_xml(&t).trim().to_string());
                    continue;
                }
                if let Some(r) = raw {
                    row.set(column, decode_xml(&r).trim().to_string());
                }
            }
            row
        })
        .collect()
}

fn parse_tier_limit(label: &str) -> Option<f64> {
    static R: OnceLock<Regex> = OnceLock::new();
    let m = re(&R, r"(?i)bis\s+(\d+(?:[.,]\d+)?)\s*(kW|kWp|MW)\b").captures(label)?;
    let n = js::finite(js::string_to_number(&m[1].replacen(',', ".", 1)))?;
    Some(if m[2].eq_ignore_ascii_case("mw") { n * 1000.0 } else { n })
}

fn parse_month_keys(label: &str) -> Vec<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let Some(m) = re(&R, r"(?i)ab\s+(\d{2})\.(\d{2})\.(\d{4})(?:\s+bis\s+(\d{2})\.(\d{2})\.(\d{4}))?").captures(label) else {
        return Vec::new();
    };
    let n = |i: usize, fallback: usize| -> i64 { m.get(i).or_else(|| m.get(fallback)).map_or(0, |x| x.as_str().parse().unwrap_or(0)) };
    let (sy, sm, ey, em) = (n(3, 3), n(2, 2), n(6, 3), n(5, 2));
    let mut out = Vec::new();
    let (mut y, mut mo) = (sy, sm);
    while y < ey || (y == ey && mo <= em) {
        out.push(format!("{y:04}-{mo:02}"));
        mo += 1;
        if mo > 12 {
            y += 1;
            mo = 1;
        }
    }
    out
}

fn is_market_premium_heading(v: &str) -> bool {
    v.to_lowercase().contains("marktprämienmodell")
}

fn is_section_boundary(v: &str) -> bool {
    let l = v.to_lowercase();
    l.contains("mieterstrom") || l.contains("feste einspeisevergütung") || l.contains("vergütungssätze")
}

fn is_rounded_partial_feed_label(v: &str) -> bool {
    let l = v.to_lowercase();
    l.contains("teileinspeisung") && l.contains("gerundet")
}

/// `isRoundedFullFeedLabel(value)`.
pub fn is_rounded_full_feed_label(v: &str) -> bool {
    let l = v.to_lowercase();
    l.contains("volleinspeisung") && l.contains("gerundet")
}

fn month_key_ok(k: &str) -> bool {
    let b = k.as_bytes();
    b.len() == 7 && b[4] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit())
}

fn normalize_tier_entries(tiers: Option<&Value>) -> Vec<Value> {
    let mut v: Vec<(f64, f64)> = tiers
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|e| Some((normalize_number(e.get("upToKwp"))?, round2(e.get("ctKwh"))?))).collect())
        .unwrap_or_default();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v.into_iter().map(|(u, c)| json!({ "upToKwp": jnum(u), "ctKwh": jnum(c) })).collect()
}

fn normalize_tier_map(m: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(Value::Object(o)) = m {
        for (k, tiers) in o {
            if !month_key_ok(k) {
                continue;
            }
            let t = normalize_tier_entries(Some(tiers));
            if !t.is_empty() {
                out.insert(k.clone(), Value::Array(t));
            }
        }
    }
    out
}

/// `normalizeReferenceData(referenceData)` (Feldreihenfolge wie Node).
pub fn normalize_reference_data(r: &Value) -> Value {
    let or = |k: &str, d: Value| r.get(k).filter(|v| js::truthy(Some(v))).cloned().unwrap_or(d);
    json!({
        "source": or("source", json!("bundesnetzagentur")),
        "updatedAt": or("updatedAt", Value::Null),
        "archiveUrl": or("archiveUrl", json!(BUNDESNETZAGENTUR_ARCHIVE_URL)),
        "publications": r.get("publications").and_then(Value::as_array)
            .map_or_else(Vec::new, |a| a.iter().map(|p| Value::String(js::to_js_string(Some(p)))).collect()),
        "via": if r.get("via").and_then(Value::as_str) == Some(VIA_CENTRAL) { VIA_CENTRAL } else { VIA_DIRECT },
        "checksum": r.get("checksum").filter(|v| v.is_string()).cloned().unwrap_or(Value::Null),
        "applicableValueTiersByMonth": normalize_tier_map(r.get("applicableValueTiersByMonth")),
        "fullFeedApplicableValueTiersByMonth": normalize_tier_map(r.get("fullFeedApplicableValueTiersByMonth")),
    })
}

fn canonical_json(v: &Value, out: &mut String) {
    match v {
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonical_json(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&js::stringify(&Value::String(k.clone())));
                out.push(':');
                canonical_json(&o[k], out);
            }
            out.push('}');
        }
        Value::Number(n) => out.push_str(&n.as_f64().map_or_else(|| n.to_string(), js::num_to_string)),
        other => out.push_str(&js::stringify(other)),
    }
}

/// `applicableValueChecksum(data)`: sha256 über die beiden Tabellen in kanonischer JSON-Form.
pub fn applicable_value_checksum(data: &Value) -> String {
    let pick = |k: &str| data.get(k).filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(js::empty_obj);
    let mut body = String::new();
    canonical_json(
        &json!({ "applicableValueTiersByMonth": pick("applicableValueTiersByMonth"), "fullFeedApplicableValueTiersByMonth": pick("fullFeedApplicableValueTiersByMonth") }),
        &mut body,
    );
    format!("sha256:{}", hex::encode(Sha256::digest(body.as_bytes())))
}

/// `premiumKwpOf(plant)` (forecast/effective-pv.js): `premiumKwp ?? kwp`.
pub fn premium_kwp_of(plant: &Value) -> Option<&Value> {
    plant.get("premiumKwp").filter(|v| !v.is_null()).or_else(|| plant.get("kwp"))
}

/// `applicableValuesNeeded(cfg)`: eine Anlage mit kWp > 0 und Inbetriebnahme `YYYY-MM…`.
pub fn applicable_values_needed(cfg: &Value) -> bool {
    cfg.pointer("/userEnergyPricing/pvPlants").and_then(Value::as_array).is_some_and(|plants| {
        plants.iter().any(|p| {
            let c = js::to_js_string(p.get("commissionedAt").filter(|v| js::truthy(Some(v))));
            let b = c.as_bytes();
            js::number(premium_kwp_of(p)) > 0.0
                && b.len() >= 7
                && b[..4].iter().all(u8::is_ascii_digit)
                && b[4] == b'-'
                && b[5..7].iter().all(u8::is_ascii_digit)
        })
    })
}

/// `normalizeApplicableValueSource(value)`.
pub fn normalize_applicable_value_source(v: Option<&Value>) -> &'static str {
    if v.and_then(Value::as_str) == Some("public") { "public" } else { "dvhub" }
}

fn scrub_error(e: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let s = if e.is_empty() { "kein Abruf möglich" } else { e };
    re(&R, r"//[^/\s@]+@").replace_all(s, "//***@").chars().take(300).collect()
}

fn commission_month(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).map(|s| s.chars().take(7).collect()).unwrap_or_default()
}

/// `selectApplicableValueCtKwh(referenceData, {commissionedAt, kwp, feedType})`: Stufen anteilig nach kWp.
pub fn select_applicable_value_ct_kwh(
    reference: &Value,
    commissioned_at: Option<&Value>,
    kwp: Option<&Value>,
    feed_type: Option<&str>,
) -> Option<f64> {
    let month = commission_month(commissioned_at);
    let map = if feed_type == Some("full") { "fullFeedApplicableValueTiersByMonth" } else { "applicableValueTiersByMonth" };
    let tiers = reference.get(map)?.get(&month)?.as_array().filter(|t| !t.is_empty())?;
    let k = normalize_number(kwp).filter(|k| *k > 0.0)?;
    let (mut sum, mut prev) = (0.0, 0.0);
    for t in tiers {
        let (top, ct) = (js::number(t.get("upToKwp")), js::number(t.get("ctKwh")));
        if !top.is_finite() || !ct.is_finite() {
            continue;
        }
        sum += (k.min(top) - prev).max(0.0) * ct;
        prev = top;
        if k <= top {
            break;
        }
    }
    if k > prev {
        let last = js::number(tiers.last().and_then(|t| t.get("ctKwh")));
        if last.is_finite() {
            sum += (k - prev) * last;
        }
    }
    js::round2_signed(sum / k)
}

/// Ergebnis von `getApplicableValueSummary` (Node: Objekt mit Methode `getApplicableValueCtKwh`).
#[derive(Debug, Clone)]
pub struct ApplicableValueSummary {
    pub source: Value,
    pub updated_at: Value,
    pub publications: Vec<Value>,
    pub applicable_value_ct_kwh_by_month: Map<String, Value>,
    reference: Value,
    feed_type: String,
}

impl ApplicableValueSummary {
    /// `summary.getApplicableValueCtKwh({commissionedAt, kwp, feedType})` (`feedType` fehlt = der des Aufrufs).
    pub fn get_applicable_value_ct_kwh(
        &self,
        commissioned_at: Option<&Value>,
        kwp: Option<&Value>,
        feed_type: Option<&str>,
    ) -> Option<f64> {
        select_applicable_value_ct_kwh(&self.reference, commissioned_at, kwp, Some(feed_type.unwrap_or(&self.feed_type)))
    }

    /// JSON-Sicht ohne Methode (wie `JSON.stringify(summary)`).
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source, "updatedAt": self.updated_at, "publications": self.publications,
            "applicableValueCtKwhByMonth": self.applicable_value_ct_kwh_by_month,
        })
    }
}

/// `buildApplicableValueSummary(referenceData, {year, pvPlants, feedType})`.
pub fn build_applicable_value_summary(
    reference: &Value,
    year: Option<&Value>,
    pv_plants: Option<&Value>,
    feed_type: Option<&str>,
) -> ApplicableValueSummary {
    let feed = feed_type.unwrap_or("partial");
    let mut by_month = Map::new();
    for p in pv_plants.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
        let m = commission_month(p.get("commissionedAt"));
        if !month_key_ok(&m) || by_month.contains_key(&m) {
            continue;
        }
        if let Some(ct) = select_applicable_value_ct_kwh(reference, p.get("commissionedAt"), premium_kwp_of(p), Some(feed)) {
            by_month.insert(m, jnum(ct));
        }
    }
    if by_month.is_empty() {
        let map = if feed == "full" { "fullFeedApplicableValueTiersByMonth" } else { "applicableValueTiersByMonth" };
        let y = js::number(year);
        let y = (y.is_finite() && y.fract() == 0.0).then(|| format!("{}-", js::num_to_string(y)));
        if let Some(Value::Object(o)) = reference.get(map) {
            for (k, tiers) in o {
                if y.as_ref().is_some_and(|p| !k.starts_with(p.as_str())) {
                    continue;
                }
                if let Some(ct) = tiers.get(0).and_then(|t| t.get("ctKwh")).filter(|c| c.as_f64().is_some_and(f64::is_finite)) {
                    by_month.insert(k.clone(), ct.clone());
                }
            }
        }
    }
    ApplicableValueSummary {
        source: reference.get("source").filter(|v| js::truthy(Some(v))).cloned().unwrap_or_else(|| json!("bundesnetzagentur")),
        updated_at: reference.get("updatedAt").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
        publications: reference.get("publications").and_then(Value::as_array).cloned().unwrap_or_default(),
        applicable_value_ct_kwh_by_month: by_month,
        reference: reference.clone(),
        feed_type: feed.to_string(),
    }
}

fn u16le(b: &[u8], o: usize) -> Option<usize> {
    b.get(o..o + 2).map(|x| usize::from(u16::from_le_bytes([x[0], x[1]])))
}

fn u32le(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

/// Grenzen für entpackte Daten (die echte Veröffentlichung ist wenige MiB groß).
const MAX_UNPACKED_ENTRY: usize = 32 * 1024 * 1024;
const MAX_UNPACKED_TOTAL: usize = 64 * 1024 * 1024;

/// `readZipEntries(buffer)` dieser Datei: lokale Kopfzeilen der Reihe nach (anders als `xlsx-lite`).
fn read_zip_entries(buf: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut total = 0usize;
    let mut off = 0usize;
    while off + 30 <= buf.len() {
        let sig = u32le(buf, off).unwrap_or(0);
        if sig != 0x0403_4b50 {
            if sig == 0x0201_4b50 || sig == 0x0605_4b50 {
                break;
            }
            off += 1;
            continue;
        }
        let flags = u16le(buf, off + 6).unwrap_or(0);
        let method = u16le(buf, off + 8).unwrap_or(0);
        let csize = u32le(buf, off + 18).unwrap_or(0) as usize;
        let name_len = u16le(buf, off + 26).unwrap_or(0);
        let extra_len = u16le(buf, off + 28).unwrap_or(0);
        if flags & 0x08 != 0 {
            return Err("ZIP entries with data descriptors are not supported".into());
        }
        // Buffer.toString/subarray schneiden am Ende ab statt zu werfen.
        let clamp = |x: usize| x.min(buf.len());
        let name = String::from_utf8_lossy(&buf[clamp(off + 30)..clamp(off + 30 + name_len)]).into_owned();
        let start = off + 30 + name_len + extra_len;
        let end = start + csize;
        let comp = &buf[clamp(start)..clamp(end).max(clamp(start))];
        let content = match method {
            0 => comp.to_vec(),
            8 => {
                // Entpackte Menge begrenzen (Befund 16 P1: stark komprimierte Datei), je Eintrag und insgesamt.
                let room = MAX_UNPACKED_TOTAL.saturating_sub(total).min(MAX_UNPACKED_ENTRY);
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(comp).take(room as u64 + 1).read_to_end(&mut out).map_err(|e| e.to_string())?;
                if out.len() > room {
                    return Err("ZIP entry too large after decompression".into());
                }
                out
            }
            m => return Err(format!("Unsupported ZIP compression method {m}")),
        };
        total = total.saturating_add(content.len());
        if total > MAX_UNPACKED_TOTAL {
            return Err("ZIP archive too large after decompression".into());
        }
        match entries.iter_mut().find(|(n, _)| *n == name) {
            Some(e) => e.1 = content,
            None => entries.push((name, content)),
        }
        off = end;
    }
    Ok(entries)
}

/// Tabellen aus einer Veröffentlichung.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedTables {
    pub partial: Map<String, Value>,
    pub full: Map<String, Value>,
}

impl ParsedTables {
    pub fn to_json(&self) -> Value {
        json!({ "applicableValueTiersByMonth": self.partial, "fullFeedApplicableValueTiersByMonth": self.full })
    }
}

/// `parseBundesnetzagenturApplicableValueSheet({sharedStringsXml, sheetXml})`.
pub fn parse_bundesnetzagentur_applicable_value_sheet(shared_strings_xml: &str, sheet_xml: &str) -> ParsedTables {
    let shared = parse_shared_strings_xml(shared_strings_xml);
    let rows = parse_worksheet_rows(sheet_xml, &shared);
    let mut out = ParsedTables::default();
    let Some(start) = rows.iter().position(|r| r.cells.iter().any(|(_, v)| is_market_premium_heading(v))) else { return out };
    let after = &rows[start + 1..];
    let first_month = after.iter().position(|r| r.cells.iter().any(|(_, v)| !parse_month_keys(v).is_empty()));
    let header = match first_month {
        Some(i) => &after[..i],
        None => &after[..after.len().min(5)],
    };
    let Some(label_col) =
        header.iter().flat_map(|r| r.cells.iter()).find(|(_, v)| v == "Monat" || v == "Inbetriebnahme").map(|(c, _)| c.clone())
    else {
        return out;
    };
    let mut tier_cols: Vec<(String, f64)> = Vec::new();
    for (c, v) in header.iter().flat_map(|r| r.cells.iter()) {
        if let Some(u) = parse_tier_limit(v)
            && !tier_cols.iter().any(|(x, _)| x == c)
        {
            tier_cols.push((c.clone(), u));
        }
    }
    tier_cols.sort_by_key(|(c, _)| column_to_number(c));
    if tier_cols.is_empty() {
        return out;
    }
    let mut current: Option<Vec<String>> = None;
    for row in after {
        let label = row.get(&label_col).unwrap_or("");
        if row.cells.iter().any(|(_, v)| is_section_boundary(v)) {
            break;
        }
        let months = parse_month_keys(label);
        if !months.is_empty() {
            current = Some(months);
            continue;
        }
        let Some(cur) = &current else { continue };
        let (partial, full) = (is_rounded_partial_feed_label(label), is_rounded_full_feed_label(label));
        if !partial && !full {
            continue;
        }
        let tiers: Vec<Value> = tier_cols
            .iter()
            .filter_map(|(c, u)| {
                let ct = round2(row.get(c).map(|s| Value::String(s.into())).as_ref())?;
                Some(json!({ "upToKwp": jnum(*u), "ctKwh": jnum(ct) }))
            })
            .collect();
        if !tiers.is_empty() {
            let target = if full { &mut out.full } else { &mut out.partial };
            for m in cur {
                target.insert(m.clone(), Value::Array(tiers.clone()));
            }
        }
    }
    out
}

/// `parseBundesnetzagenturApplicableValueWorkbook(buffer)`.
pub fn parse_bundesnetzagentur_applicable_value_workbook(buf: &[u8]) -> Result<ParsedTables, String> {
    let entries = read_zip_entries(buf)?;
    let text = |name: &str| entries.iter().find(|(n, _)| n == name).map(|(_, c)| String::from_utf8_lossy(c).into_owned());
    let shared = text("xl/sharedStrings.xml").unwrap_or_default();
    let sheet = text("xl/worksheets/sheet1.xml")
        .or_else(|| {
            entries
                .iter()
                .find(|(n, _)| {
                    n.strip_prefix("xl/worksheets/sheet")
                        .and_then(|r| r.strip_suffix(".xml"))
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()))
                })
                .map(|(_, c)| String::from_utf8_lossy(c).into_owned())
        })
        .unwrap_or_default();
    Ok(parse_bundesnetzagentur_applicable_value_sheet(&shared, &sheet))
}

const FIRST_EVALUATED_PERIOD_END: i64 = 2022 * 12 + 11;

fn german_month(s: &str) -> Option<i64> {
    Some(match s {
        "jan" => 1,
        "feb" => 2,
        "mar" | "mae" => 3,
        "apr" => 4,
        "mai" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "okt" => 10,
        "nov" => 11,
        "dez" => 12,
        _ => return None,
    })
}

/// `publicationPeriodEnd(fileName)` → `(Jahr, Monat)` oder `None`.
pub fn publication_period_end(file_name: &str) -> Option<(i64, i64)> {
    static EXT: OnceLock<Regex> = OnceLock::new();
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    static DIG: OnceLock<Regex> = OnceLock::new();
    static NAMED: OnceLock<Regex> = OnceLock::new();
    let base = re(&EXT, r"(?i)\.[a-z0-9]+$").replace(file_name, "");
    let tail = re(&SPLIT, r"(?i)bis|-").split(&base).last().unwrap_or("").to_string();
    // `^_?(\d{2})_?(\d{2})(?!\d)`: ohne Lookahead – Treffer verwerfen, wenn eine Ziffer folgt.
    if let Some(d) = re(&DIG, r"^_?(\d{2})_?(\d{2})").captures(&tail)
        && !tail[d.get(0).map_or(0, |m| m.end())..].starts_with(|c: char| c.is_ascii_digit())
    {
        let month: i64 = d[1].parse().unwrap_or(0);
        return (1..=12).contains(&month).then(|| (2000 + d[2].parse::<i64>().unwrap_or(0), month));
    }
    let n = re(&NAMED, r"^_?([A-Za-zÄäÖöÜü]+)_?(\d{4}|\d{2})").captures(&tail)?;
    let name = n[1].to_lowercase().replacen('ä', "a", 1);
    let month = german_month(&name.chars().take(3).collect::<String>())?;
    let y: i64 = n[2].parse().unwrap_or(0);
    Some((if n[2].len() == 4 { y } else { 2000 + y }, month))
}

/// `isEvaluatedPublication(fileName)`: Excel-Datei „VergSaetze“, Zeitraum endet frühestens 11/2022 (unbekannt = ja).
pub fn is_evaluated_publication(file_name: &str) -> bool {
    let l = file_name.to_lowercase();
    if !l.ends_with(".xlsx") || !l.contains("vergsaetze") {
        return false;
    }
    publication_period_end(file_name).is_none_or(|(y, m)| y * 12 + m >= FIRST_EVALUATED_PERIOD_END)
}

use dvhub_types::jsvalue::decode_uri_component;

/// `extractBundesnetzagenturApplicableValuePublicationLinks(html, {baseUrl})`.
pub fn extract_publication_links(html: &str, base_url: Option<&str>) -> Vec<String> {
    static HREF: OnceLock<Regex> = OnceLock::new();
    static XLSX: OnceLock<Regex> = OnceLock::new();
    let Ok(base) = reqwest::Url::parse(base_url.unwrap_or(BUNDESNETZAGENTUR_BASE_URL)) else { return Vec::new() };
    let mut links: Vec<String> = Vec::new();
    for m in re(&HREF, r#"href="([^"]+)""#).captures_iter(html) {
        let href = decode_html(&m[1]);
        if !re(&XLSX, r"(?i)\.xlsx\b").is_match(&href) {
            continue;
        }
        let Ok(url) = base.join(&href) else { continue };
        let last = url.path().rsplit('/').next().unwrap_or("").to_string();
        let name = decode_uri_component(&last).unwrap_or(last);
        if !is_evaluated_publication(&name) {
            continue;
        }
        let abs = url.to_string();
        if !links.contains(&abs) {
            links.push(abs);
        }
    }
    links
}

async fn get_ok(fetch: &dyn Fetch, req: Request, what: impl Fn(u16) -> String) -> Result<crate::fetch::Response, String> {
    let res = fetch.fetch(req).await.map_err(|e| e.to_string())?;
    if !res.ok() {
        return Err(what(res.status));
    }
    Ok(res)
}

/// `fetchBundesnetzagenturApplicableValueReferenceData({archiveUrl, fetchImpl})`.
pub async fn fetch_bundesnetzagentur_reference_data(fetch: &dyn Fetch, archive_url: Option<&str>) -> Result<Value, String> {
    let archive = archive_url.unwrap_or(BUNDESNETZAGENTUR_ARCHIVE_URL);
    let res = get_ok(fetch, Request::get(archive, DIRECT_TIMEOUT_MS).header("accept", "text/html,application/xhtml+xml").follow(), |s| {
        format!("Bundesnetzagentur archive request failed: HTTP {s} for {archive}")
    })
    .await?;
    let publications = extract_publication_links(&res.text(), None);
    let mut all = ParsedTables::default();
    for url in &publications {
        let r = get_ok(fetch, Request::get(url.clone(), DIRECT_TIMEOUT_MS).follow(), |s| {
            format!("Bundesnetzagentur publication request failed: HTTP {s} for {url}")
        })
        .await?;
        let parsed = parse_bundesnetzagentur_applicable_value_workbook(&r.body)?;
        all.partial.extend(parsed.partial);
        all.full.extend(parsed.full);
    }
    let mut n = normalize_reference_data(&json!({
        "source": "bundesnetzagentur", "archiveUrl": archive, "publications": publications, "via": VIA_DIRECT,
        "applicableValueTiersByMonth": all.partial, "fullFeedApplicableValueTiersByMonth": all.full,
    }));
    n["checksum"] = Value::String(applicable_value_checksum(&n));
    Ok(n)
}

/// `fetchCentralApplicableValueReferenceData({baseUrl, fetchImpl})`: Prüfsumme muss stimmen, sonst Fehler.
pub async fn fetch_central_reference_data(fetch: &dyn Fetch, base_url: &str) -> Result<Value, String> {
    if base_url.is_empty() {
        return Err("dvhub.online: keine Adresse (epex.priceApiUrl)".into());
    }
    let url = format!("{}{CENTRAL_APPLICABLE_VALUES_PATH}", base_url.trim_end_matches('/'));
    let res = get_ok(fetch, Request::get(url, CENTRAL_TIMEOUT_MS).header("accept", "application/json"), |s| {
        format!("dvhub.online applicable values request failed: HTTP {s}")
    })
    .await?;
    let body: Value = serde_json::from_slice(&res.body).map_err(|e| e.to_string())?;
    let Some(sum) = body.get("checksum").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err("dvhub.online: Prüfsumme fehlt".into());
    };
    let computed = applicable_value_checksum(&body);
    if computed != sum {
        let head = |s: &str| s.chars().take(19).collect::<String>();
        return Err(format!("dvhub.online: Prüfsumme stimmt nicht ({}… statt {}…)", head(&computed), head(sum)));
    }
    let mut b = body.clone();
    b["via"] = json!(VIA_CENTRAL);
    let n = normalize_reference_data(&b);
    if month_keys(&n).is_empty() {
        return Err("dvhub.online: keine Werte".into());
    }
    Ok(n)
}

fn month_keys(r: &Value) -> Vec<String> {
    let mut k: Vec<String> =
        r.get("applicableValueTiersByMonth").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default();
    k.sort();
    k
}

fn full_keys(r: &Value) -> Vec<String> {
    r.get("fullFeedApplicableValueTiersByMonth").and_then(Value::as_object).map(|o| o.keys().cloned().collect()).unwrap_or_default()
}

/// Woher die Tabellen kommen (Node: `fetchReferenceData` / `fetchCentralReferenceData`, in Tests ersetzbar).
#[async_trait]
pub trait ReferenceSources: Send + Sync {
    async fn direct(&self) -> Result<Value, String>;
    async fn central(&self, base_url: &str) -> Result<Value, String>;
}

/// Betrieb: beide über die Abrufschicht.
pub struct FetchSources(pub Arc<dyn Fetch>);

#[async_trait]
impl ReferenceSources for FetchSources {
    async fn direct(&self) -> Result<Value, String> {
        fetch_bundesnetzagentur_reference_data(self.0.as_ref(), None).await
    }
    async fn central(&self, base_url: &str) -> Result<Value, String> {
        fetch_central_reference_data(self.0.as_ref(), base_url).await
    }
}

/// `normalizeRefreshState`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RefreshState {
    pub last_attempt_at: Option<String>,
    pub last_attempt_ok: Option<bool>,
    pub last_attempt_source: Option<String>,
    pub last_success_at: Option<String>,
    pub last_direct_at: Option<String>,
    pub last_error: Option<String>,
}

impl RefreshState {
    fn normalize(state: Option<&Value>, reference: &Value) -> Self {
        let iso = |v: Option<&Value>| v.and_then(Value::as_str).filter(|s| js::date_parse(s).is_some()).map(str::to_string);
        let s = |k: &str| state.and_then(|x| x.get(k));
        Self {
            last_attempt_at: iso(s("lastAttemptAt")),
            last_attempt_ok: s("lastAttemptOk").and_then(Value::as_bool),
            last_attempt_source: s("lastAttemptSource")
                .and_then(Value::as_str)
                .filter(|v| *v == "public" || *v == "dvhub")
                .map(str::to_string),
            last_success_at: iso(s("lastSuccessAt")).or_else(|| if state.is_some() { None } else { iso(reference.get("updatedAt")) }),
            last_direct_at: iso(s("lastDirectAt")),
            last_error: s("lastError").and_then(Value::as_str).map(|e| e.chars().take(300).collect()),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "lastAttemptAt": self.last_attempt_at, "lastAttemptOk": self.last_attempt_ok,
            "lastAttemptSource": self.last_attempt_source, "lastSuccessAt": self.last_success_at,
            "lastDirectAt": self.last_direct_at, "lastError": self.last_error,
        })
    }
}

fn read_persisted(path: Option<&PathBuf>) -> (Value, RefreshState) {
    let raw = path.and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok());
    match raw {
        Some(raw) => {
            let r = normalize_reference_data(&raw);
            let st = raw.get("refreshState").filter(|v| js::truthy(Some(v)));
            let s = RefreshState::normalize(st, &r);
            (r, s)
        }
        None => {
            let r = normalize_reference_data(&json!({}));
            let s = RefreshState::normalize(None, &r);
            (r, s)
        }
    }
}

/// Konfig-Zugriffe des Dienstes (Node: `getSource`, `getCentralBaseUrl`, `isNeeded`, `getPvPlants`).
pub struct ApplicableValueConfig {
    pub get_source: Arc<dyn Fn() -> Value + Send + Sync>,
    pub get_central_base_url: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub is_needed: Arc<dyn Fn() -> bool + Send + Sync>,
    pub get_pv_plants: Arc<dyn Fn() -> Value + Send + Sync>,
}

impl ApplicableValueConfig {
    /// Wie `server.js`: Quelle `referenceData.applicableValueSource`, Adresse `epex.priceApiUrl || dvhub.online`.
    pub fn from_cfg(get_cfg: Arc<dyn Fn() -> Value + Send + Sync>) -> Self {
        let (a, b, c, d) = (get_cfg.clone(), get_cfg.clone(), get_cfg.clone(), get_cfg);
        Self {
            get_source: Arc::new(move || a().pointer("/referenceData/applicableValueSource").cloned().unwrap_or(Value::Null)),
            get_central_base_url: Arc::new(move || {
                let v = b().pointer("/epex/priceApiUrl").filter(|v| js::truthy(Some(v))).map(|v| js::to_js_string(Some(v)));
                Some(v.unwrap_or_else(|| crate::epex_fetch::DEFAULT_PRICE_API.to_string()))
            }),
            is_needed: Arc::new(move || applicable_values_needed(&c())),
            get_pv_plants: Arc::new(move || d().pointer("/userEnergyPricing/pvPlants").cloned().unwrap_or(Value::Null)),
        }
    }
}

struct Inner {
    reference: Value,
    refresh: RefreshState,
}

/// `createBundesnetzagenturApplicableValueService(...)`.
pub struct ApplicableValueService {
    cache_path: Option<PathBuf>,
    cfg: ApplicableValueConfig,
    sources: Arc<dyn ReferenceSources>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    events: Option<EventLog>,
    inner: Mutex<Inner>,
    refresh_lock: tokio::sync::Mutex<Option<Result<Value, String>>>,
    pub refresh_interval_ms: i64,
    pub retry_interval_ms: i64,
    pub retry_empty_interval_ms: i64,
    pub direct_completion_interval_ms: i64,
}

impl ApplicableValueService {
    pub fn new(
        cache_path: Option<PathBuf>,
        cfg: ApplicableValueConfig,
        sources: Arc<dyn ReferenceSources>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        events: Option<EventLog>,
    ) -> Self {
        let (reference, refresh) = read_persisted(cache_path.as_ref());
        Self {
            cache_path,
            cfg,
            sources,
            now,
            events,
            inner: Mutex::new(Inner { reference, refresh }),
            refresh_lock: tokio::sync::Mutex::new(None),
            refresh_interval_ms: APPLICABLE_VALUE_REFRESH_MS,
            retry_interval_ms: APPLICABLE_VALUE_RETRY_MS,
            retry_empty_interval_ms: APPLICABLE_VALUE_RETRY_EMPTY_MS,
            direct_completion_interval_ms: APPLICABLE_VALUE_DIRECT_COMPLETION_MS,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, event: &str, details: Value, level: Severity) {
        if let Some(e) = &self.events {
            e.push(event, details, level);
        }
    }

    fn effective_source(&self) -> &'static str {
        if normalize_applicable_value_source(Some(&(self.cfg.get_source)())) == "dvhub"
            && (self.cfg.get_central_base_url)().is_some_and(|u| !u.is_empty())
        {
            "dvhub"
        } else {
            "public"
        }
    }

    fn persist(&self) {
        let Some(p) = &self.cache_path else { return };
        let body = {
            let g = self.lock();
            let mut b = g.reference.clone();
            b["refreshState"] = g.refresh.to_json();
            b
        };
        let r = dvhub_core::disk::blocking(|| -> std::io::Result<()> {
            if let Some(d) = p.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = p.with_extension("json.tmp");
            std::fs::write(&tmp, format!("{}\n", serde_json::to_string_pretty(&body).unwrap_or_default()))?;
            std::fs::rename(&tmp, p)
        });
        if let Err(e) = r {
            self.log("applicable_value_cache_write_error", json!({ "error": e.to_string() }), Severity::Warn);
        }
    }

    fn since_ms(iso: Option<&str>, now: i64) -> f64 {
        iso.and_then(js::date_parse).map_or(f64::INFINITY, |t| (now - t) as f64)
    }

    fn plant_beyond_cache(&self, pv_plants: Option<&Value>, months: &[String]) -> bool {
        let Some(last) = months.last() else { return false };
        let configured = (self.cfg.get_pv_plants)();
        let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
        list(pv_plants).iter().chain(list(Some(&configured)).iter()).any(|p| {
            let k = commission_month(p.get("commissionedAt"));
            month_key_ok(&k) && k.as_str() > last.as_str()
        })
    }

    /// `dueReason({pvPlants})`: Grund für einen Abruf oder `None`.
    pub fn due_reason(&self, pv_plants: Option<&Value>) -> Option<&'static str> {
        if self.refresh_lock.try_lock().is_err() || !(self.cfg.is_needed)() {
            return None;
        }
        let now = (self.now)();
        let source = self.effective_source();
        let (months, st, via) = {
            let g = self.lock();
            (month_keys(&g.reference), g.refresh.clone(), g.reference["via"].as_str().unwrap_or(VIA_DIRECT).to_string())
        };
        let since_attempt = Self::since_ms(st.last_attempt_at.as_deref(), now);
        if st.last_attempt_source.as_deref().is_some_and(|s| s != source) {
            return Some("source_changed");
        }
        let pause = if months.is_empty() { self.retry_empty_interval_ms } else { self.retry_interval_ms };
        if st.last_attempt_ok == Some(false) && since_attempt < pause as f64 {
            return None;
        }
        if months.is_empty() {
            return Some("empty");
        }
        if Self::since_ms(st.last_success_at.as_deref(), now) >= self.refresh_interval_ms as f64 {
            return Some("weekly");
        }
        if since_attempt < self.retry_interval_ms as f64 {
            return None;
        }
        if self.plant_beyond_cache(pv_plants, &months) {
            return Some("new_month");
        }
        if via != if source == "dvhub" { VIA_CENTRAL } else { VIA_DIRECT } {
            return Some("preferred_source");
        }
        None
    }

    fn cache_summary(&self) -> Value {
        let g = self.lock();
        let m = month_keys(&g.reference);
        json!({
            "cacheMonths": m.len(), "cacheLastMonth": m.last(),
            "cacheUpdatedAt": g.reference.get("updatedAt").filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
            "cacheVia": if m.is_empty() { Value::Null } else { g.reference["via"].clone() },
        })
    }

    fn accept_fetched(&self, fetched: &Value, via: &str, attempt_at: &str, baseline: Option<&Value>) -> Result<Value, String> {
        let label = if via == VIA_CENTRAL { "dvhub.online" } else { "Bundesnetzagentur" };
        let mut f = fetched.clone();
        if !f.is_object() {
            f = json!({});
        }
        f["via"] = json!(via);
        let keep = via == VIA_CENTRAL && fetched.get("updatedAt").is_some_and(|v| js::truthy(Some(v)));
        if !keep {
            f["updatedAt"] = json!(attempt_at);
        }
        let mut next = normalize_reference_data(&f);
        if !js::truthy(next.get("checksum")) {
            next["checksum"] = Value::String(applicable_value_checksum(&next));
        }
        let next_months = month_keys(&next);
        if next_months.is_empty() {
            return Err(format!("{label}: keine Werte"));
        }
        let next_full = full_keys(&next);
        let current = self.lock().reference.clone();
        let mut lost: Vec<String> = Vec::new();
        for base in std::iter::once(&current).chain(baseline) {
            lost.extend(month_keys(base).into_iter().filter(|k| !next_months.contains(k)));
            lost.extend(full_keys(base).into_iter().filter(|k| !next_full.contains(k)));
        }
        lost.sort();
        if let Some(first) = lost.first() {
            return Err(format!("{label}: älterer Stand als der gespeicherte, {} Monat(e) fehlen (z. B. {first})", lost.len()));
        }
        Ok(next)
    }

    async fn run_refresh(&self, reason: &str, pv_plants: Option<&Value>) -> Result<Value, String> {
        let source = self.effective_source();
        let attempt_ms = (self.now)();
        let attempt_at = js::iso(attempt_ms);
        let (months, st) = {
            let g = self.lock();
            (month_keys(&g.reference), g.refresh.clone())
        };
        let direct_recently = Self::since_ms(st.last_direct_at.as_deref(), attempt_ms) < self.direct_completion_interval_ms as f64;
        let allow_fallback = months.is_empty()
            || (reason == "new_month" && !direct_recently)
            || Self::since_ms(st.last_success_at.as_deref(), attempt_ms) >= self.refresh_interval_ms as f64;
        let mut next: Option<Value> = None;
        let mut via: Option<&str> = None;
        let mut error: Option<String> = None;
        let mut direct_at: Option<String> = None;
        if source == "dvhub" {
            let base = (self.cfg.get_central_base_url)().unwrap_or_default();
            match self.sources.central(&base).await.and_then(|f| self.accept_fetched(&f, VIA_CENTRAL, &attempt_at, None)) {
                Ok(n) => {
                    next = Some(n);
                    via = Some(VIA_CENTRAL);
                }
                Err(e) => {
                    if allow_fallback {
                        self.log(
                            "applicable_value_central_fallback",
                            json!({ "error": scrub_error(&e), "reason": reason }),
                            Severity::Warn,
                        );
                    }
                    error = Some(e);
                }
            }
        }
        if next.is_none() && (source == "public" || allow_fallback) {
            direct_at = Some(attempt_at.clone());
            match self.sources.direct().await.and_then(|f| self.accept_fetched(&f, VIA_DIRECT, &attempt_at, None)) {
                Ok(n) => {
                    next = Some(n);
                    via = Some(VIA_DIRECT);
                }
                Err(e) => error = Some(e),
            }
        } else if let Some(n) =
            next.clone().filter(|n| via == Some(VIA_CENTRAL) && self.plant_beyond_cache(pv_plants, &month_keys(n)) && !direct_recently)
        {
            direct_at = Some(attempt_at.clone());
            let central_last = month_keys(&n).last().cloned().unwrap_or_default();
            match self.sources.direct().await.and_then(|f| self.accept_fetched(&f, VIA_DIRECT, &attempt_at, Some(&n))) {
                Ok(direct) => {
                    let direct_last = month_keys(&direct).last().cloned().unwrap_or_default();
                    if direct_last > central_last {
                        self.log(
                            "applicable_value_central_incomplete",
                            json!({ "centralLastMonth": central_last, "directLastMonth": direct_last, "reason": reason }),
                            Severity::Warn,
                        );
                        next = Some(direct);
                        via = Some(VIA_DIRECT);
                    }
                }
                Err(e) => self.log(
                    "applicable_value_direct_completion_failed",
                    json!({ "error": scrub_error(&e), "centralLastMonth": central_last, "reason": reason }),
                    Severity::Warn,
                ),
            }
        }
        if let Some(n) = next {
            {
                let mut g = self.lock();
                let last_direct = direct_at.or_else(|| g.refresh.last_direct_at.clone());
                g.reference = n.clone();
                g.refresh = RefreshState {
                    last_attempt_at: Some(attempt_at.clone()),
                    last_attempt_ok: Some(true),
                    last_attempt_source: Some(source.into()),
                    last_success_at: Some(attempt_at.clone()),
                    last_direct_at: last_direct,
                    last_error: None,
                };
            }
            self.persist();
            let k = month_keys(&n);
            self.log(
                "applicable_value_refresh_ok",
                json!({ "via": via, "reason": reason, "months": k.len(), "firstMonth": k.first(), "lastMonth": k.last(),
                        "updatedAt": n["updatedAt"], "checksum": n["checksum"] }),
                Severity::Info,
            );
            return Ok(n);
        }
        let message = scrub_error(error.as_deref().unwrap_or(""));
        {
            let mut g = self.lock();
            let last_direct = direct_at.or_else(|| g.refresh.last_direct_at.clone());
            g.refresh.last_attempt_at = Some(attempt_at);
            g.refresh.last_attempt_ok = Some(false);
            g.refresh.last_attempt_source = Some(source.into());
            g.refresh.last_direct_at = last_direct;
            g.refresh.last_error = Some(message.clone());
        }
        self.persist();
        if months.is_empty() {
            let level = if (self.cfg.is_needed)() { Severity::Error } else { Severity::Warn };
            self.log("applicable_value_refresh_error", json!({ "error": message, "source": source, "reason": reason }), level);
        } else {
            let mut d = json!({ "error": message, "source": source, "reason": reason });
            if let (Value::Object(m), Value::Object(c)) = (&mut d, self.cache_summary()) {
                m.extend(c);
            }
            self.log("applicable_value_refresh_stale", d, Severity::Warn);
        }
        Err(error.unwrap_or(message))
    }

    /// `refresh({reason, pvPlants})`: läuft schon einer, das Ergebnis dieses Abrufs.
    pub async fn refresh(&self, reason: &str, pv_plants: Option<&Value>) -> Result<Value, String> {
        match self.refresh_lock.try_lock() {
            Ok(mut g) => {
                let r = self.run_refresh(reason, pv_plants).await;
                *g = Some(r.clone());
                r
            }
            Err(_) => self.refresh_lock.lock().await.clone().unwrap_or_else(|| Err("refresh".into())),
        }
    }

    /// `tick({pvPlants})`: holt nur, wenn fällig; wirft nie.
    pub async fn tick(&self, pv_plants: Option<&Value>) -> Option<Value> {
        if self.refresh_lock.try_lock().is_err() {
            return self.refresh_lock.lock().await.clone().and_then(Result::ok);
        }
        let reason = self.due_reason(pv_plants)?;
        self.refresh(reason, pv_plants).await.ok()
    }

    /// `getApplicableValueSummary({year, pvPlants})`; ist ein Abruf fällig, läuft er im Hintergrund an.
    pub fn get_applicable_value_summary(self: &Arc<Self>, year: Option<&Value>, pv_plants: Option<&Value>) -> ApplicableValueSummary {
        if self.due_reason(pv_plants).is_some()
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            let (me, plants) = (Arc::clone(self), pv_plants.cloned());
            h.spawn(async move {
                me.tick(plants.as_ref()).await;
            });
        }
        let reference = self.lock().reference.clone();
        build_applicable_value_summary(&reference, year, Some(pv_plants.unwrap_or(&json!([]))), None)
    }

    /// `getStatus()` für Einstellungen/Status.
    pub fn get_status(&self) -> Value {
        let g = self.lock();
        let m = month_keys(&g.reference);
        let has = !m.is_empty();
        let field =
            |k: &str| if has { g.reference.get(k).filter(|v| js::truthy(Some(v))).cloned().unwrap_or(Value::Null) } else { Value::Null };
        json!({
            "needed": (self.cfg.is_needed)(),
            "source": normalize_applicable_value_source(Some(&(self.cfg.get_source)())),
            "effectiveSource": self.effective_source(),
            "via": if has { g.reference["via"].clone() } else { Value::Null },
            "updatedAt": field("updatedAt"),
            "checksum": field("checksum"),
            "months": { "first": m.first(), "last": m.last(), "count": m.len(), "fullFeedCount": full_keys(&g.reference).len() },
            "lastAttemptAt": g.refresh.last_attempt_at, "lastAttemptOk": g.refresh.last_attempt_ok,
            "lastSuccessAt": g.refresh.last_success_at, "lastError": g.refresh.last_error,
        })
    }

    /// Der gespeicherte Stand (für Tests und Diagnose).
    pub fn reference_data(&self) -> Value {
        self.lock().reference.clone()
    }
}
