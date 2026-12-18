//! Antworten des LUOX-Portals in DVhub-Formate bringen (Node `services/tariff-provider/luox-data.js` @84694cce).
//!
//! Zeiten: Ortszeit mit Versatz, UTC oder ohne Versatz. Ohne Versatz ist eine Oktober-Ortszeit doppelt: die Liste ist
//! zeitlich geordnet, also gilt die erste Lesart nach dem Vorgänger. Im März fehlende Zeiten werden verworfen.

use crate::common::{QUARTER_MS, TariffProviderError, TpResult, add_days_to_date, local_date_of};
use crate::js::{self, date_utc, jnum, jopt, truthy};
use crate::tz;
use regex_lite::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const TIME_ZONE: &str = "Europe/Berlin";
const HOUR_MS: i64 = 3_600_000;

fn rx(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).unwrap_or_else(|_| Regex::new("$^").unwrap_or_else(|_| unreachable!())))
}

fn absolute() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    rx(&R, r"^[0-9]{4}-[0-9]{2}-[0-9]{2}[T ][0-9]{1,2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?(?:[zZ]|[+-][0-9]{2}:?[0-9]{2})$")
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn parts_of(s: &str, default_date: Option<&str>) -> Option<[i64; 6]> {
    static ISO: OnceLock<Regex> = OnceLock::new();
    static DE: OnceLock<Regex> = OnceLock::new();
    static TIME: OnceLock<Regex> = OnceLock::new();
    let n = |c: &regex_lite::Captures<'_>, i: usize| c.get(i).map_or(0, |m| m.as_str().parse::<i64>().unwrap_or(0));
    if let Some(c) = rx(&ISO, r"^([0-9]{4})-([0-9]{2})-([0-9]{2})[T ]([0-9]{1,2}):([0-9]{2})(?::([0-9]{2})(?:\.[0-9]+)?)?$").captures(s) {
        return Some([n(&c, 1), n(&c, 2), n(&c, 3), n(&c, 4), n(&c, 5), n(&c, 6)]);
    }
    if let Some(c) = rx(&DE, r"^([0-9]{1,2})\.([0-9]{1,2})\.([0-9]{4})[ ,T]+([0-9]{1,2}):([0-9]{2})(?::([0-9]{2}))?$").captures(s) {
        return Some([n(&c, 3), n(&c, 2), n(&c, 1), n(&c, 4), n(&c, 5), n(&c, 6)]);
    }
    if let (Some(c), Some(d)) = (rx(&TIME, r"^([0-9]{1,2}):([0-9]{2})(?::([0-9]{2}))?$").captures(s), default_date) {
        let mut it = d.split('-').map(js::string_to_number);
        let (y, mo, dd) = (it.next()?, it.next()?, it.next()?);
        if !(y.is_finite() && mo.is_finite() && dd.is_finite()) {
            return None;
        }
        return Some([y as i64, mo as i64, dd as i64, n(&c, 1), n(&c, 2), n(&c, 3)]);
    }
    None
}

/// `parseLuoxLocalTimes(values, {defaultDate, timeZone})`: unlesbare = `None`.
pub fn parse_luox_local_times(values: &[Option<&Value>], default_date: Option<&str>, time_zone: &str) -> Vec<Option<i64>> {
    let mut prev: Option<i64> = None;
    values
        .iter()
        .map(|value| {
            let ms = match value {
                Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => n.as_f64().map(|x| x as i64),
                v => {
                    let raw = match v {
                        None | Some(Value::Null) => String::new(),
                        other => js::to_js_string(*other),
                    };
                    let s = js_trim(&raw);
                    if absolute().is_match(s) {
                        js::date_parse(&s.replacen(' ', "T", 1))
                    } else {
                        let cands = parts_of(s, default_date)
                            .map(|p| tz::local_candidates(date_utc(p[0], p[1] - 1, p[2], p[3], p[4], p[5], 0), time_zone))
                            .unwrap_or_default();
                        match (prev, cands.first()) {
                            (_, None) => None,
                            (None, Some(f)) => Some(*f),
                            (Some(p), Some(_)) => cands.iter().find(|c| **c > p).or(cands.last()).copied(),
                        }
                    }
                }
            };
            if ms.is_some() {
                prev = ms;
            }
            ms
        })
        .collect()
}

fn finite_price(v: Option<&Value>) -> Option<f64> {
    if js::nullish_or_empty(v) {
        return None;
    }
    let n = js::number(v);
    n.is_finite().then_some(n)
}

/// Eine Day-Ahead-Viertelstunde aus dem Portal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DayAheadRow {
    pub ts: i64,
    pub eur_mwh: f64,
    pub ct_kwh: f64,
    pub duration_ms: i64,
}

/// Ergebnis von [`luox_day_ahead_rows`].
#[derive(Debug, Clone, PartialEq)]
pub struct DayAhead {
    pub rows: Vec<DayAheadRow>,
    pub today_count: usize,
    pub tomorrow_count: usize,
    pub today: String,
    pub tomorrow: String,
}

impl DayAhead {
    pub fn to_json(&self) -> Value {
        json!({
            "rows": self.rows.iter().map(|r| json!({"ts": r.ts, "eurMwh": jnum(r.eur_mwh), "ctKwh": jnum(r.ct_kwh), "durationMs": r.duration_ms})).collect::<Vec<_>>(),
            "todayCount": self.today_count,
            "tomorrowCount": self.tomorrow_count,
            "today": self.today,
            "tomorrow": self.tomorrow,
        })
    }
}

/// `luoxDayAheadRows(json, {now, timeZone})`: `epex_price_today/` → Day-Ahead-Viertelstunden.
pub fn luox_day_ahead_rows(json: &Value, now: i64, time_zone: &str) -> TpResult<DayAhead> {
    if !json.is_object() {
        return Err(TariffProviderError::new("format", "Unerwartete Preis-Antwort vom LUOX-Portal."));
    }
    let today = local_date_of(now, time_zone);
    let tomorrow = add_days_to_date(&today, 1).unwrap_or_default();
    let mut by_ts: BTreeMap<i64, DayAheadRow> = BTreeMap::new();
    for (key, date) in [("today_data", &today), ("tomorrow_data", &tomorrow)] {
        let list: Vec<&Value> =
            json.get(key).and_then(Value::as_array).map(|a| a.iter().filter(|p| p.is_object()).collect()).unwrap_or_default();
        let starts = parse_luox_local_times(&list.iter().map(|p| p.get("start_time")).collect::<Vec<_>>(), Some(date), time_zone);
        let ends = parse_luox_local_times(&list.iter().map(|p| p.get("end_time")).collect::<Vec<_>>(), Some(date), time_zone);
        for (i, p) in list.iter().enumerate() {
            let (Some(eur), Some(ts)) = (finite_price(p.get("price")), starts[i]) else { continue };
            let d = ends[i].map(|e| e - ts);
            let duration_ms = d.filter(|d| *d > 0 && *d <= HOUR_MS).unwrap_or(QUARTER_MS);
            by_ts.insert(ts, DayAheadRow { ts, eur_mwh: eur, ct_kwh: js::round_plain(eur / 10.0, 4), duration_ms });
        }
    }
    let rows: Vec<DayAheadRow> = by_ts.into_values().collect();
    let count = |d: &str| rows.iter().filter(|r| local_date_of(r.ts, time_zone) == d).count();
    let (tc, mc) = (count(&today), count(&tomorrow));
    Ok(DayAhead { rows, today_count: tc, tomorrow_count: mc, today, tomorrow })
}

/// Ein Energie-Abschnitt (Wh).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnergyRow {
    pub ts: i64,
    pub duration_ms: i64,
    pub wh: f64,
}

impl EnergyRow {
    pub fn to_json(&self) -> Value {
        json!({ "ts": self.ts, "durationMs": self.duration_ms, "wh": jnum(self.wh) })
    }
}

/// `parseEnergyData(list, {timeZone})`.
pub fn parse_energy_data(list: &Value, time_zone: &str) -> TpResult<Vec<EnergyRow>> {
    let list = list.as_array().ok_or_else(|| TariffProviderError::new("format", "Unerwartete Energiedaten vom LUOX-Portal."))?;
    let items: Vec<&Value> = list.iter().filter(|x| x.is_object()).collect();
    let starts = parse_luox_local_times(&items.iter().map(|x| x.get("start")).collect::<Vec<_>>(), None, time_zone);
    let ends = parse_luox_local_times(&items.iter().map(|x| x.get("end")).collect::<Vec<_>>(), None, time_zone);
    let mut out = Vec::new();
    for (i, x) in items.iter().enumerate() {
        // x.feed ?? x.supply ?? x.value
        let v = [x.get("feed"), x.get("supply"), x.get("value")].into_iter().find(|v| v.is_some_and(|v| !v.is_null())).flatten();
        let (Some(wh), Some(s), Some(e)) = (finite_price(v), starts[i], ends[i]) else { continue };
        if e > s {
            out.push(EnergyRow { ts: s, duration_ms: e - s, wh });
        }
    }
    out.sort_by_key(|r| r.ts);
    Ok(out)
}

fn str_or_null(v: Option<&Value>) -> Value {
    if js::nullish_or_empty(v) { Value::Null } else { Value::from(js::to_js_string(v)) }
}

/// `summarizeContracts(json)`: Übersicht ohne personenbezogene Daten.
pub fn summarize_contracts(json: &Value) -> Value {
    let pick = |list: Option<&Value>, kind: &str| -> Vec<Value> {
        list.and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|c| c.is_object() && truthy(c.get("saas_contract_id")))
            .map(|c| {
                json!({
                    "id": js::to_js_string(c.get("saas_contract_id")),
                    "kind": kind,
                    "tariffType": str_or_null(c.get("tariff_type")),
                    "status": str_or_null(c.get("deliv_status")),
                    "regStatus": str_or_null(c.get("reg_status")),
                    "deliveryStart": str_or_null(c.get("delivery_start")),
                    "deliveryEnd": str_or_null(c.get("delivery_end")),
                    "timeseriesCategory": str_or_null(c.get("timeseries_category")),
                })
            })
            .collect()
    };
    let mut contracts = pick(json.get("consumer_delivering_points"), "consumer");
    contracts.extend(pick(json.get("producer_delivering_points"), "producer"));
    json!({ "customerId": str_or_null(json.get("saas_customer_id")), "contracts": contracts })
}

/// `pickContract(summary, kind, wantedId)`: die eingetragene Nummer, sonst ein liefernder, sonst der erste.
pub fn pick_contract(summary: &Value, kind: &str, wanted_id: &str) -> TpResult<Value> {
    let list: Vec<&Value> = summary
        .get("contracts")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter(|c| c.get("kind").and_then(Value::as_str) == Some(kind))
        .collect();
    let label = if kind == "producer" { "Erzeuger-/Direktvermarktungsvertrag (P…)" } else { "Stromliefervertrag (C…)" };
    if !wanted_id.is_empty() {
        return list.iter().find(|c| c.get("id").and_then(Value::as_str) == Some(wanted_id)).map(|c| (*c).clone()).ok_or_else(|| {
            TariffProviderError::new("no_contract", format!("Der eingetragene {label} ist in diesem LUOX-Konto nicht zu finden."))
        });
    }
    list.iter()
        .find(|c| c.get("status").and_then(Value::as_str) == Some("delivering"))
        .or_else(|| list.first())
        .map(|c| (*c).clone())
        .ok_or_else(|| TariffProviderError::new("no_contract", format!("Kein {label} im LUOX-Konto.")))
}

// --- Abrechnungsschein der Direktvermarktung (XLSX) -----------------------------------------------------------------

const EXCEL_EPOCH_DAYS: f64 = 25569.0;

fn excel_serial_to_naive(serial: f64) -> Option<String> {
    let ms = dvhub_types::js::math_round(((serial - EXCEL_EPOCH_DAYS) * 86_400_000.0) / 60_000.0) * 60_000.0;
    dvhub_types::tz::iso_string(ms).map(|s| s[..19].to_string())
}

#[derive(Debug, Clone, Copy)]
struct Cols {
    ts: Option<usize>,
    feed: Option<usize>,
    price: Option<usize>,
    revenue: Option<usize>,
}

fn find_columns(row: Option<&Value>) -> Cols {
    let cells: Vec<String> = row
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|c| if c.is_null() { String::new() } else { js::to_js_string(Some(c)).to_lowercase() }).collect())
        .unwrap_or_default();
    let find = |keys: &[&str]| cells.iter().position(|c| keys.iter().any(|k| c.contains(k)));
    Cols {
        ts: find(&["zeit", "datum", "timestamp"]),
        feed: find(&["einspeis", "feed", "messwert"]),
        price: find(&["preis", "price", "€/mwh", "eur/mwh"]),
        revenue: find(&["vergütung", "verguetung", "erlös", "erloes", "revenue", "(eur)"]),
    }
}

/// Eine Viertelstunde des Abrechnungsscheins.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SettlementRow {
    pub ts: i64,
    pub duration_ms: i64,
    pub feed_wh: Option<f64>,
    pub price_eur_mwh: Option<f64>,
    pub revenue_eur: Option<f64>,
}

/// Abrechnungsschein.
#[derive(Debug, Clone, PartialEq)]
pub struct Settlement {
    pub rows: Vec<SettlementRow>,
    pub feed_kwh: f64,
    pub revenue_eur: f64,
}

impl Settlement {
    pub fn to_json(&self) -> Value {
        json!({
            "rows": self.rows.iter().map(|r| json!({
                "ts": r.ts, "durationMs": r.duration_ms, "feedWh": jopt(r.feed_wh), "priceEurMwh": jopt(r.price_eur_mwh), "revenueEur": jopt(r.revenue_eur)
            })).collect::<Vec<_>>(),
            "totals": { "feedKwh": jnum(self.feed_kwh), "revenueEur": jnum(self.revenue_eur) },
        })
    }
}

/// „01.11.2026 00:00 - 00:15“ → Beginn (`split(/\s+-\s+/)[0].trim()`).
fn before_range_dash(s: &str) -> String {
    let b: Vec<char> = s.chars().collect();
    for i in 1..b.len() {
        if b[i] == '-' && b[i - 1].is_whitespace() && b.get(i + 1).is_some_and(|c| c.is_whitespace()) {
            let mut j = i;
            while j > 0 && b[j - 1].is_whitespace() {
                j -= 1;
            }
            return js_trim(&b[..j].iter().collect::<String>()).to_string();
        }
    }
    js_trim(s).to_string()
}

/// `parseSettlementRows(table, {timeZone})`.
pub fn parse_settlement_rows(table: &[Value], time_zone: &str) -> TpResult<Settlement> {
    let mut header: Option<(usize, Cols)> = None;
    for (i, row) in table.iter().take(30).enumerate() {
        let c = find_columns(Some(row));
        if let (Some(t), Some(f)) = (c.ts, c.feed)
            && t != f
        {
            header = Some((i, c));
            break;
        }
    }
    let (hi, cols) = header
        .ok_or_else(|| TariffProviderError::new("format", "Abrechnungsschein ohne erkennbare Kopfzeile (Zeitstempel/Einspeisung)."))?;
    let body: Vec<&Vec<Value>> = table[hi + 1..].iter().filter_map(Value::as_array).filter(|r| !r.is_empty()).collect();
    let mut ts_values: Vec<Option<Value>> = Vec::with_capacity(body.len());
    for r in &body {
        let v = cols.ts.and_then(|i| r.get(i));
        ts_values.push(match v {
            Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => {
                let s = excel_serial_to_naive(n.as_f64().unwrap_or(0.0))
                    .ok_or_else(|| TariffProviderError::new("error", "Invalid time value"))?;
                Some(Value::from(s))
            }
            Some(Value::String(s)) => Some(Value::from(before_range_dash(s))),
            _ => None,
        });
    }
    let times = parse_luox_local_times(&ts_values.iter().map(Option::as_ref).collect::<Vec<_>>(), None, time_zone);
    let num = |r: &Vec<Value>, idx: Option<usize>| idx.and_then(|i| finite_price(r.get(i)));
    let mut rows: Vec<SettlementRow> = body
        .iter()
        .zip(times)
        .filter_map(|(r, t)| {
            Some(SettlementRow {
                ts: t?,
                duration_ms: QUARTER_MS,
                feed_wh: num(r, cols.feed),
                price_eur_mwh: num(r, cols.price),
                revenue_eur: num(r, cols.revenue),
            })
        })
        .collect();
    rows.sort_by_key(|r| r.ts);
    let feed = rows.iter().fold(0.0, |s, r| s + r.feed_wh.unwrap_or(0.0));
    let rev = rows.iter().fold(0.0, |s, r| s + r.revenue_eur.unwrap_or(0.0));
    Ok(Settlement { rows, feed_kwh: dvhub_types::js::math_round(feed) / 1000.0, revenue_eur: dvhub_types::js::math_round(rev * 1e7) / 1e7 })
}

/// `parseSettlementXlsx(buf)`.
pub fn parse_settlement_xlsx(buf: &[u8], time_zone: &str) -> TpResult<Settlement> {
    let rows = crate::xlsx_lite::read_xlsx_rows(buf, crate::xlsx_lite::DEFAULT_MAX_ENTRY_BYTES)?;
    let table: Vec<Value> = rows.into_iter().map(Value::Array).collect();
    parse_settlement_rows(&table, time_zone)
}

/// Zeitzone-Vorgabe.
pub const DEFAULT_TIME_ZONE: &str = TIME_ZONE;
