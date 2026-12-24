//! Marktwerte Solar (Node `energy-charts-market-values.js` @84694cce).
//!
//! Zentral von dvhub.online (`/v1/pv/solar-market-values?year=`), wenn die Box dort auch ihre Börsenpreise holt;
//! sonst bzw. als Rückfall amtlich von netztransparenz.de (Monatswerte „MW Solar“) und Energy-Charts (Monats- und
//! Jahreswerte); der amtliche Monatswert gewinnt. Mit Ablage (`MarketValueStore`) einmal am Tag nachholen, nach
//! Fehlschlag 6 h Pause; ohne Ablage ein Zwischenspeicher je Jahr im Speicher (wie Node ohne `marketValueStore`).

use crate::fetch::{Fetch, Request};
use crate::js::{self, jnum};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

pub const ENERGY_CHARTS_MARKET_VALUES_BASE: &str = "https://www.energy-charts.info/charts/market_values/data/de";
pub const NETZTRANSPARENZ_MARKET_VALUES_URL: &str =
    "https://www.netztransparenz.de/DesktopModules/LotesCharts/Services/HighchartService.asmx/GetMarketpremiumData";
const NETZTRANSPARENZ_TIMEOUT_MS: u64 = 20_000;
/// Node-`fetch` ohne Zeitgrenze bei Energy-Charts; hier eine großzügige.
const ENERGY_CHARTS_TIMEOUT_MS: u64 = 60_000;
pub const DEFAULT_FETCH_COOLDOWN_MS: i64 = 6 * 3_600_000;
const OFFICIAL_STATUS: &str = "official";
pub const CONFIRMED_ZERO_SUFFIX: &str = ":confirmed-zero";

/// `finiteOrNull(value)` (util.js): Zahl oder nicht-leerer Text → endliche Zahl, sonst `None`.
pub fn finite_or_null(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()),
        Some(Value::String(s)) if !s.trim().is_empty() => js::finite(js::string_to_number(s)),
        _ => None,
    }
}

/// `solarMarketValueSource(ctKwh, source)`: eine echte 0 trägt den Zusatz `:confirmed-zero`.
pub fn solar_market_value_source(ct_kwh: f64, source: &str) -> String {
    if ct_kwh == 0.0 { format!("{source}{CONFIRMED_ZERO_SUFFIX}") } else { source.to_string() }
}

fn localized_names(field: Option<&Value>) -> Vec<String> {
    let items: Vec<&Value> = match field {
        Some(Value::Array(a)) => a.iter().collect(),
        Some(v) => vec![v],
        None => Vec::new(),
    };
    items
        .into_iter()
        .flat_map(|e| match e {
            Value::String(s) => vec![s.to_lowercase()],
            Value::Object(o) => o.values().map(|v| js::to_js_string(Some(v).filter(|v| js::truthy(Some(v)))).to_lowercase()).collect(),
            _ => Vec::new(),
        })
        .collect()
}

fn find_series(series: &Value, matcher: impl Fn(&[String]) -> bool) -> Option<&Value> {
    series.as_array()?.iter().find(|e| matcher(&localized_names(e.get("name"))))
}

fn is_monthly_solar(n: &[String]) -> bool {
    n.iter().any(|x| x.contains("marktwert solar") || x.contains("market value solar"))
        && !n.iter().any(|x| x.contains("jahres") || x.contains("annual"))
}

fn is_annual_solar(n: &[String]) -> bool {
    n.iter().any(|x| x.contains("jahresmarktwert solar") || x.contains("annual market value solar"))
}

fn int_of(v: Option<&Value>) -> Option<i64> {
    let n = js::number(v);
    (n.is_finite() && n.fract() == 0.0).then_some(n as i64)
}

fn axis(series: Option<&Value>, n: usize, default: impl Fn(usize) -> i64) -> Vec<Option<i64>> {
    match series.and_then(|s| s.get("xAxisValues")).and_then(Value::as_array).filter(|a| !a.is_empty()) {
        Some(a) => a.iter().map(|v| int_of(Some(v))).collect(),
        None => (0..n).map(|i| Some(default(i))).collect(),
    }
}

fn data_of(series: Option<&Value>) -> Vec<Value> {
    series.and_then(|s| s.get("data")).and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `monthlyMap(year, series)`: 0 und leer = noch nicht veröffentlicht.
fn monthly_map(year: i64, series: Option<&Value>) -> Map<String, Value> {
    let data = data_of(series);
    let mut out = Map::new();
    for (i, m) in axis(series, data.len(), |i| i as i64 + 1).into_iter().enumerate() {
        let ct = finite_or_null(data.get(i)).filter(|c| *c != 0.0);
        if let (Some(m), Some(ct)) = (m, ct)
            && (1..=12).contains(&m)
        {
            out.insert(format!("{year}-{m:02}"), jnum(ct));
        }
    }
    out
}

/// `annualMap(series, requestedYear)`; `current_year` = UTC-Jahr jetzt.
fn annual_map(series: Option<&Value>, requested: i64, current_year: i64) -> Map<String, Value> {
    let data = data_of(series);
    let latest = requested.min(current_year - 1);
    let n = data.len() as i64;
    let mut sorted: BTreeMap<i64, Value> = BTreeMap::new();
    for (i, y) in axis(series, data.len(), |i| latest - n + i as i64 + 1).into_iter().enumerate() {
        if let (Some(y), Some(ct)) = (y, finite_or_null(data.get(i)).filter(|c| *c != 0.0)) {
            sorted.insert(y, jnum(ct));
        }
    }
    year_keys(sorted)
}

/// JS-Objekt mit Ganzzahl-Schlüsseln: aufsteigend (negative Zahlen sind keine Index-Schlüssel, bleiben aber hier sortiert).
fn year_keys(m: BTreeMap<i64, Value>) -> Map<String, Value> {
    m.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

async fn fetch_json(fetch: &dyn Fetch, req: Request, err: impl Fn(u16) -> String) -> Result<Value, String> {
    // Node: `globalThis.fetch` → `error.message` (Netzfehler „fetch failed“, nicht der Code).
    let res = fetch.fetch(req).await.map_err(|e| crate::fetch::node_fetch_message(&e))?;
    if !res.ok() {
        return Err(err(res.status));
    }
    serde_json::from_slice(&res.body).map_err(|e| e.to_string())
}

fn year_of(year: Option<&Value>) -> Result<i64, String> {
    int_of(year).ok_or_else(|| "year must be an integer".to_string())
}

fn utc_year_month(ms: f64) -> Option<(i64, i64)> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return None;
    }
    let iso = js::iso(ms as i64);
    let y: i64 = iso.get(0..4)?.parse().ok()?;
    let m: i64 = iso.get(5..7)?.parse().ok()?;
    Some((y, m))
}

/// `fetchEnergyChartsSolarMarketValues({year, fetchImpl})`.
pub async fn fetch_energy_charts_solar_market_values(fetch: &dyn Fetch, year: Option<&Value>, now_ms: i64) -> Result<Value, String> {
    let y = year_of(year)?;
    let get = |url: String| {
        let u = url.clone();
        async move {
            fetch_json(fetch, Request::get(url, ENERGY_CHARTS_TIMEOUT_MS).header("accept", "application/json").follow(), move |s| {
                format!("Energy Charts market value request failed: HTTP {s} for {u}")
            })
            .await
        }
    };
    let (monthly, annual) = tokio::join!(
        get(format!("{ENERGY_CHARTS_MARKET_VALUES_BASE}/month_cent_kwh_{y}.json")),
        get(format!("{ENERGY_CHARTS_MARKET_VALUES_BASE}/year_cent_kwh.json"))
    );
    // Promise.all: der erste Fehler in Reihenfolge der Abrufe (beide laufen; Node meldet den zuerst eintreffenden).
    let (monthly, annual) = (monthly?, annual?);
    let current_year = utc_year_month(now_ms as f64).map_or(1970, |(y, _)| y);
    Ok(json!({
        "monthlyCtKwhByMonth": monthly_map(y, find_series(&monthly, is_monthly_solar)),
        "annualCtKwhByYear": annual_map(find_series(&annual, is_annual_solar), y, current_year),
    }))
}

/// `fetchNetztransparenzSolarMarketValues({year, fetchImpl})`: amtliche Monatswerte „MW Solar“.
pub async fn fetch_netztransparenz_solar_market_values(fetch: &dyn Fetch, year: Option<&Value>) -> Result<Value, String> {
    let y = year_of(year)?;
    let body = format!(
        "{{'dateFrom':'{y}-01-01T00:00:00','asImage':false,'diagramType':'line','highChartType':'2',\
         'columnColors':null,'template':'D:/root/Websites/dnn_unb_ext02_relaunch/Web/DesktopModules/LotesCharts/Templates/ExcelTemplate.xlsx',\
         'title':'Monatsmarktwerte','timezone':'Europe/Berlin'}}"
    );
    let req = Request::post(NETZTRANSPARENZ_MARKET_VALUES_URL, body, NETZTRANSPARENZ_TIMEOUT_MS)
        .follow()
        .header("content-type", "application/json; charset=utf-8")
        .header("accept", "application/json");
    let outer = fetch_json(fetch, req, |s| format!("netztransparenz market value request failed: HTTP {s}")).await?;
    let inner = match outer.get("d") {
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).map_err(|e| e.to_string())?,
        Some(v) => v.clone(),
        None => Value::Null,
    };
    let chart = js::to_js_string(inner.get("chartData").filter(|v| js::truthy(Some(v))));
    let mut lines = chart.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).filter(|l| !l.trim().is_empty());
    let header: Vec<String> = lines.next().unwrap_or("").split(';').map(|h| h.trim().to_lowercase()).collect();
    let Some(col) = header.iter().position(|h| h == "mw solar") else {
        return Err("netztransparenz: Spalte „MW Solar“ fehlt".into());
    };
    let mut out = Map::new();
    for line in lines {
        let cells: Vec<&str> = line.split(';').collect();
        let ts = js::string_to_number(cells.first().copied().unwrap_or(""));
        let raw = cells.get(col).copied().unwrap_or("").trim();
        if !ts.is_finite() || raw.is_empty() {
            continue;
        }
        let ct = js::string_to_number(&raw.replacen(',', ".", 1));
        if !ct.is_finite() {
            continue;
        }
        if let Some((yy, m)) = utc_year_month(ts + 12.0 * 3_600_000.0)
            && yy == y
        {
            out.insert(format!("{y}-{m:02}"), jnum(ct));
        }
    }
    Ok(json!({ "monthlyCtKwhByMonth": out }))
}

/// `fetchCentralSolarMarketValues({year, baseUrl, fetchImpl})`.
pub async fn fetch_central_solar_market_values(fetch: &dyn Fetch, year: Option<&Value>, base_url: &str) -> Result<Value, String> {
    let y = year_of(year)?;
    let url = format!("{}/v1/pv/solar-market-values?year={y}", base_url.trim_end_matches('/'));
    let body = fetch_json(fetch, Request::get(url, NETZTRANSPARENZ_TIMEOUT_MS).header("accept", "application/json"), |s| {
        format!("dvhub.online market value request failed: HTTP {s}")
    })
    .await?;
    let (mut monthly, mut sources) = (Map::new(), Map::new());
    if let Some(Value::Object(o)) = body.get("monthlyCtKwhByMonth") {
        for (k, v) in o {
            let b = k.as_bytes();
            let key_ok = b.len() == 7 && b[4] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit());
            if let Some(ct) = finite_or_null(Some(v)).filter(|_| key_ok) {
                monthly.insert(k.clone(), jnum(ct));
                sources.insert(k.clone(), json!(OFFICIAL_SOURCE));
            }
        }
    }
    let mut annual: BTreeMap<i64, Value> = BTreeMap::new();
    if let Some(Value::Object(o)) = body.get("annualCtKwhByYear") {
        for (k, v) in o {
            let ct = js::number(Some(v));
            if let Some(y) = int_of(Some(&Value::String(k.clone())))
                && ct.is_finite()
                && ct > 0.0
            {
                annual.insert(y, jnum(ct));
            }
        }
    }
    let official = !monthly.is_empty();
    Ok(json!({
        "monthlyCtKwhByMonth": monthly, "monthlySourceByMonth": sources, "annualCtKwhByYear": year_keys(annual),
        "runningAnnualCtKwh": js::jopt(finite_or_null(body.get("runningAnnualCtKwh"))), "official": official,
    }))
}

fn obj_len(v: &Value, k: &str) -> usize {
    v.get(k).and_then(Value::as_object).map_or(0, Map::len)
}

/// `fetchSolarMarketValues({year, fetchImpl, centralBaseUrl, centralFetchImpl})`.
pub async fn fetch_solar_market_values(
    fetch: &dyn Fetch,
    central: &dyn Fetch,
    year: Option<&Value>,
    central_base_url: Option<&str>,
    now_ms: i64,
) -> Result<Value, String> {
    fetch_with_origin(fetch, central, year, central_base_url, now_ms).await.map(|(v, _)| v)
}

/// Wie [`fetch_solar_market_values`]; dazu, ob die Jahreswerte amtlich sind (dvhub.online) oder von Energy-Charts.
async fn fetch_with_origin(
    fetch: &dyn Fetch,
    central: &dyn Fetch,
    year: Option<&Value>,
    central_base_url: Option<&str>,
    now_ms: i64,
) -> Result<(Value, bool), String> {
    if let Some(base) = central_base_url.filter(|b| !b.is_empty())
        && let Ok(c) = fetch_central_solar_market_values(central, year, base).await
        && (c["official"] == true || obj_len(&c, "annualCtKwhByYear") > 0)
    {
        return Ok((c, true));
    }
    let (nt, ec) =
        tokio::join!(fetch_netztransparenz_solar_market_values(fetch, year), fetch_energy_charts_solar_market_values(fetch, year, now_ms));
    let official = nt.as_ref().is_ok_and(|v| obj_len(v, "monthlyCtKwhByMonth") > 0);
    if !official && let Err(e) = &ec {
        return Err(e.clone());
    }
    let (mut monthly, mut sources) = (Map::new(), Map::new());
    if let Ok(Some(Value::Object(o))) = ec.as_ref().map(|v| v.get("monthlyCtKwhByMonth")) {
        for (k, v) in o {
            monthly.insert(k.clone(), v.clone());
            sources.insert(k.clone(), json!("energy_charts"));
        }
    }
    if official && let Ok(Some(Value::Object(o))) = nt.as_ref().map(|v| v.get("monthlyCtKwhByMonth")) {
        for (k, v) in o {
            monthly.insert(k.clone(), v.clone());
            sources.insert(k.clone(), json!(OFFICIAL_SOURCE));
        }
    }
    let out = json!({
        "monthlyCtKwhByMonth": monthly, "monthlySourceByMonth": sources,
        "annualCtKwhByYear": ec.as_ref().ok().and_then(|v| v.get("annualCtKwhByYear")).cloned().unwrap_or_else(js::empty_obj),
        "runningAnnualCtKwh": null, "official": official,
    });
    Ok((out, false))
}

/// Ablage der Marktwerte: Port `dvhub_core::ports::MarketValueStore` (`dvhub`), Postgres-Seite `dvhub-store`.
pub use dvhub_core::ports::MarketValueStore;

/// Reicht an die jeweils eingesetzte Umsetzung des Ports weiter.
pub struct SlotMarketValueStore(pub dvhub_core::Slot<dyn MarketValueStore>);

#[async_trait]
impl MarketValueStore for SlotMarketValueStore {
    async fn list_solar_market_values_for_year(&self, year: i64) -> Option<Value> {
        self.0.get().list_solar_market_values_for_year(year).await
    }
    async fn upsert_solar_market_value(&self, row: Value) {
        self.0.get().upsert_solar_market_value(row).await;
    }
    async fn mark_solar_market_value_attempt(&self, row: Value) {
        self.0.get().mark_solar_market_value_attempt(row).await;
    }
}

/// Ablage aus dem `Ctx`: mit Datenbank der Port `ctx.ports.market_value_store`, ohne `None` (Node ohne
/// `telemetryStore`: Zwischenspeicher je Jahr im Speicher).
pub fn market_value_store_from_ctx(ctx: &dvhub_core::Ctx) -> Option<Arc<dyn MarketValueStore>> {
    ctx.db.as_ref().map(|_| Arc::new(SlotMarketValueStore(ctx.ports.market_value_store.clone())) as Arc<dyn MarketValueStore>)
}

fn is_cooldown_active(until: Option<&Value>, now: &str) -> bool {
    match (until.and_then(Value::as_str).and_then(js::date_parse), js::date_parse(now)) {
        (Some(u), Some(n)) => u > n,
        _ => false,
    }
}

fn utc_date_key(v: Option<&str>) -> String {
    v.and_then(js::date_parse).map(|t| js::iso(t)[..10].to_string()).unwrap_or_default()
}

fn age_ms(last: Option<&str>, now: &str) -> Option<i64> {
    Some(js::date_parse(now)? - last.and_then(js::date_parse)?)
}

fn was_attempted_today(last: Option<&str>, now: &str) -> bool {
    let d = utc_date_key(last);
    !d.is_empty() && d == utc_date_key(Some(now))
}

/// Herkunft eines amtlichen Monatswerts.
const OFFICIAL_SOURCE: &str = "netztransparenz";

/// Ein amtlich vollständiges Jahr so oft auf Korrekturen prüfen (O3-5).
const CLOSED_YEAR_RECHECK_MS: i64 = 30 * 86_400_000;

/// Kam bei der Nachprüfung keine brauchbare Antwort (Ausfall, unvollständig), am nächsten Tag wieder fragen (F2-6).
const CLOSED_YEAR_RETRY_MS: i64 = 86_400_000;

/// Vollständig und amtlich gespeichert: Nur amtliche Werte dürfen das ersetzen (siehe [`correct_settled`]).
fn is_settled(persisted: Option<&Value>) -> bool {
    let p = |k: &str| persisted.and_then(|x| x.get(k));
    p("hasComplete") == Some(&Value::Bool(true))
        && p("attempt").and_then(|a| a.get("status")).and_then(Value::as_str) == Some(OFFICIAL_STATUS)
}

/// Ein Marktwert Solar außerhalb davon [ct/kWh] ist ein Fehler (höchster Monat bisher: rund 40 ct im August 2022).
const PLAUSIBLE_CT: std::ops::RangeInclusive<f64> = -10.0..=100.0;

/// Darf `new` den gespeicherten Wert ersetzen? Amtliche Korrekturen sind klein: mehr als 1 ct und zugleich mehr als die Hälfte
/// daneben ist ein Fehler. Ein selbst unmöglicher alter Wert schützt sich nicht.
fn plausible_correction(old: Option<f64>, new: f64) -> bool {
    PLAUSIBLE_CT.contains(&new) && old.filter(|o| PLAUSIBLE_CT.contains(o)).is_none_or(|o| (new - o).abs() <= (o.abs() / 2.0).max(1.0))
}

/// So oft muss dvhub.online denselben groben Wert an verschiedenen Tagen nennen, bis er gilt: Dann war der gespeicherte falsch.
const CONFIRMATIONS: i64 = 3;

/// Auffällige Werte, die auf Bestätigung warten: `{"2025-06": {"ct", "count", "day"}}`. Sie liegen als JSON im Fehlertext des
/// letzten Abrufs und überstehen so einen Neustart ohne eigene Tabelle.
fn pending_corrections(persisted: Option<&Value>) -> Map<String, Value> {
    persisted
        .and_then(|p| p.pointer("/attempt/error"))
        .and_then(Value::as_str)
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .and_then(|v| v.get("pending").and_then(Value::as_object).cloned())
        .unwrap_or_default()
}

/// Ist der letzte Abruf gescheitert? Der Fehlertext ist reiner Text oder steckt neben den wartenden Werten im JSON.
fn last_attempt_failed(persisted: Option<&Value>) -> bool {
    let Some(text) = persisted.and_then(|p| p.pointer("/attempt/error")).and_then(Value::as_str).filter(|t| !t.is_empty()) else {
        return false;
    };
    match serde_json::from_str::<Value>(text) {
        Ok(v) if v.get("pending").is_some() => v.get("error").is_some_and(|e| !e.is_null()),
        _ => true,
    }
}

/// Fehlertext des Abrufs, bei Bedarf mit den wartenden Werten.
fn attempt_error(error: Option<String>, pending: &Map<String, Value>) -> Value {
    if pending.is_empty() { Value::from(error) } else { json!(json!({ "error": error, "pending": pending }).to_string()) }
}

/// Nachprüfung eines amtlich vollständigen Jahres: `None` = keine gleichwertige Antwort, der Stand bleibt. Sonst zwölf amtliche
/// Monate; der Jahreswert ist amtlich oder der gespeicherte. Jeder Wert zählt für sich: Ein auffälliger bleibt beim
/// gespeicherten, bis er [`CONFIRMATIONS`]-mal kam; ein unmöglicher immer. Dazu die Meldungen.
fn correct_settled(
    mut new: Value,
    annual_official: bool,
    year: i64,
    stored: &Value,
    pending: &mut Map<String, Value>,
    today: &str,
) -> Option<(Value, Vec<(&'static str, Value)>)> {
    let keys: Vec<String> = (1..=12).map(|m| format!("{year}-{m:02}")).collect();
    if !keys.iter().all(|k| new["monthlySourceByMonth"][k] == OFFICIAL_SOURCE && new["monthlyCtKwhByMonth"][k].is_number()) {
        return None;
    }
    let y = year.to_string();
    let mut check: Vec<(&str, &String)> = keys.iter().map(|k| ("monthlyCtKwhByMonth", k)).collect();
    if !annual_official {
        new["annualCtKwhByYear"] = stored["annualCtKwhByYear"].clone();
    } else if new["annualCtKwhByYear"][&y].is_number() {
        check.push(("annualCtKwhByYear", &y));
    } else {
        return None;
    }
    let mut events = Vec::new();
    for (field, key) in check {
        let (old, val) = (stored[field][key].as_f64(), new[field][key].as_f64().unwrap_or(f64::NAN));
        if plausible_correction(old, val) {
            pending.remove(key);
            continue;
        }
        let mut count = 0;
        if PLAUSIBLE_CT.contains(&val) {
            let seen = pending.get(key).filter(|p| p["ct"].as_f64().is_some_and(|c| (c - val).abs() < 0.0005));
            count = seen.and_then(|p| p["count"].as_i64()).unwrap_or(0);
            if seen.is_none_or(|p| p["day"] != today) {
                count += 1;
            }
            pending.insert(key.clone(), json!({ "ct": val, "count": count, "day": today }));
        } else {
            pending.remove(key);
        }
        let details = json!({ "year": year, "key": key, "storedCtKwh": old, "newCtKwh": val, "confirmations": count });
        if count >= CONFIRMATIONS {
            pending.remove(key);
            events.push(("market_value_correction_confirmed", details));
            continue;
        }
        events.push(("market_value_correction_rejected", details));
        match (stored[field].get(key), new[field].as_object_mut()) {
            (Some(o), _) => new[field][key] = o.clone(),
            (None, Some(m)) => {
                m.remove(key);
            }
            (None, None) => {}
        }
    }
    Some((new, events))
}

/// `needsRefresh({year, persisted, nowValue})` mit Ablage. Node fragte ein amtlich vollständiges Jahr nie wieder an; eine
/// Korrektur des Servers kam nie an. Jetzt alle 30 Tage, nach einem gescheiterten Abruf am nächsten Tag (A-P14-28).
pub fn needs_refresh(year: i64, persisted: Option<&Value>, now_iso: &str) -> bool {
    let p = |k: &str| persisted.and_then(|x| x.get(k));
    if !js::truthy(p("hasAny")) {
        return !is_cooldown_active(p("cooldownUntil"), now_iso);
    }
    let current_year: Option<i64> = now_iso.get(0..4).and_then(|s| s.parse().ok());
    let current_month = js::date_parse(now_iso).and_then(|t| utc_year_month(t as f64)).map(|(_, m)| m);
    let monthly = p("summary").map_or(0, |s| obj_len(s, "monthlyCtKwhByMonth")) as i64;
    let last_attempt = p("attempt").and_then(|a| a.get("lastAttemptAt")).and_then(Value::as_str);
    if let (Some(cy), Some(cm)) = (current_year, current_month)
        && year == cy
    {
        if monthly >= cm {
            return false;
        }
        if is_cooldown_active(p("cooldownUntil"), now_iso) {
            return false;
        }
        return !was_attempted_today(last_attempt, now_iso);
    }
    let recheck = if last_attempt_failed(persisted) { CLOSED_YEAR_RETRY_MS } else { CLOSED_YEAR_RECHECK_MS };
    if p("hasComplete") != Some(&Value::Bool(false))
        && p("attempt").and_then(|a| a.get("status")).and_then(Value::as_str) == Some(OFFICIAL_STATUS)
        && !(is_settled(persisted) && age_ms(last_attempt, now_iso).is_none_or(|a| !(0..recheck).contains(&a)))
    {
        return false;
    }
    if is_cooldown_active(p("cooldownUntil"), now_iso) {
        return false;
    }
    !was_attempted_today(last_attempt, now_iso)
}

fn empty_summary() -> Value {
    json!({ "monthlyCtKwhByMonth": {}, "annualCtKwhByYear": {} })
}

async fn persist_summary(summary: &Value, annual_official: bool, year: i64, store: &dyn MarketValueStore) {
    if let Some(Value::Object(o)) = summary.get("monthlyCtKwhByMonth") {
        for (k, v) in o {
            let ct = js::number(Some(v));
            let src = summary
                .pointer(&format!("/monthlySourceByMonth/{k}"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("energy_charts");
            store
                .upsert_solar_market_value(
                    json!({ "scope": "monthly", "key": k, "ctKwh": v, "source": solar_market_value_source(ct, src) }),
                )
                .await;
        }
    }
    if let Some(running) = finite_or_null(summary.get("runningAnnualCtKwh")) {
        store
            .upsert_solar_market_value(json!({ "scope": "running", "key": year.to_string(), "ctKwh": jnum(running), "source": solar_market_value_source(running, "dvhub_online") }))
            .await;
    }
    if let Some(Value::Object(o)) = summary.get("annualCtKwhByYear") {
        for (k, v) in o {
            // Die Antwort nennt auch andere Jahre: Energy-Charts ersetzt dort keinen amtlichen Jahreswert.
            if !annual_official
                && let Some(other) = k.parse::<i64>().ok().filter(|y| *y != year)
                && is_settled(store.list_solar_market_values_for_year(other).await.as_ref())
            {
                continue;
            }
            store.upsert_solar_market_value(json!({ "scope": "annual", "key": k, "ctKwh": v, "source": "energy_charts" })).await;
        }
    }
}

/// `createEnergyChartsMarketValueService(...)`.
pub struct MarketValueService {
    fetch: Arc<dyn Fetch>,
    central_fetch: Arc<dyn Fetch>,
    store: Option<Arc<dyn MarketValueStore>>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    get_central_base_url: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    pub fetch_cooldown_ms: i64,
    /// Ohne Ablage: Ergebnis je Jahr (Fehler werden nicht gemerkt).
    cache: Mutex<HashMap<i64, Arc<tokio::sync::OnceCell<Value>>>>,
    /// Mit Ablage: ein Abruf zur Zeit (Node: je Jahr ein laufender Abruf).
    pending: tokio::sync::Mutex<()>,
    events: Option<dvhub_core::EventLog>,
}

impl MarketValueService {
    pub fn new(
        fetch: Arc<dyn Fetch>,
        central_fetch: Arc<dyn Fetch>,
        store: Option<Arc<dyn MarketValueStore>>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        get_central_base_url: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    ) -> Self {
        Self {
            fetch,
            central_fetch,
            store,
            now,
            get_central_base_url,
            fetch_cooldown_ms: DEFAULT_FETCH_COOLDOWN_MS,
            cache: Mutex::new(HashMap::new()),
            pending: tokio::sync::Mutex::new(()),
            events: None,
        }
    }

    /// Protokoll für auffällige Korrekturen.
    pub fn with_events(mut self, events: dvhub_core::EventLog) -> Self {
        self.events = Some(events);
        self
    }

    /// Wie `server.js`: zentral nur, wenn `epex.priceSource` (Standard „dvhub“) dvhub.online ist.
    pub fn central_base_url_from_cfg(get_cfg: Arc<dyn Fn() -> Value + Send + Sync>) -> Arc<dyn Fn() -> Option<String> + Send + Sync> {
        Arc::new(move || {
            let cfg = get_cfg();
            let src = cfg
                .pointer("/epex/priceSource")
                .filter(|v| js::truthy(Some(v)))
                .map_or_else(|| "dvhub".to_string(), |v| js::to_js_string(Some(v)));
            (src == "dvhub").then(|| {
                cfg.pointer("/epex/priceApiUrl")
                    .filter(|v| js::truthy(Some(v)))
                    .map_or_else(|| crate::epex_fetch::DEFAULT_PRICE_API.to_string(), |v| js::to_js_string(Some(v)))
            })
        })
    }

    async fn fetch_year(&self, year: i64) -> Result<(Value, bool), String> {
        let base = (self.get_central_base_url)();
        fetch_with_origin(self.fetch.as_ref(), self.central_fetch.as_ref(), Some(&json!(year)), base.as_deref(), (self.now)()).await
    }

    /// `getSolarMarketValueSummary({year, throwOnError})`.
    pub async fn get_solar_market_value_summary(&self, year: Option<&Value>, throw_on_error: bool) -> Result<Value, String> {
        let Some(y) = int_of(year) else { return Ok(empty_summary()) };
        let Some(store) = &self.store else {
            let cell = Arc::clone(self.cache.lock().unwrap_or_else(PoisonError::into_inner).entry(y).or_default());
            // Node: ohne Ablage wirft ein Fehlschlag immer (auch ohne throwOnError) und wird nicht gemerkt.
            return cell.get_or_try_init(|| async { self.fetch_year(y).await.map(|(v, _)| v) }).await.cloned();
        };
        let persisted = store.list_solar_market_values_for_year(y).await;
        let attempted_at = js::iso((self.now)());
        if !needs_refresh(y, persisted.as_ref(), &attempted_at) {
            return Ok(persisted.and_then(|p| p.get("summary").cloned()).unwrap_or_else(empty_summary));
        }
        let _g = self.pending.lock().await;
        // Ein gleichzeitiger Aufrufer desselben Jahres hat inzwischen abgerufen (oder die Fehlersperre gesetzt): nicht
        // noch einmal abrufen (Node teilt den laufenden Abruf je Jahr, `energy-charts-market-values.js:370–410`).
        let persisted = store.list_solar_market_values_for_year(y).await;
        if !needs_refresh(y, persisted.as_ref(), &js::iso((self.now)())) {
            return Ok(persisted.and_then(|p| p.get("summary").cloned()).unwrap_or_else(empty_summary));
        }
        let mut fetched = self.fetch_year(y).await;
        let mut pending = Map::new();
        if is_settled(persisted.as_ref()) {
            let stored = persisted.as_ref().and_then(|p| p.get("summary").cloned()).unwrap_or_else(empty_summary);
            pending = pending_corrections(persisted.as_ref());
            let today = utc_date_key(Some(&attempted_at));
            let error = match std::mem::replace(&mut fetched, Err(String::new())) {
                Ok((new, annual_official)) => match correct_settled(new, annual_official, y, &stored, &mut pending, &today) {
                    Some((s, events)) => {
                        for (name, details) in events {
                            if let Some(ev) = &self.events {
                                ev.push(name, details, dvhub_core::Severity::Warn);
                            }
                        }
                        fetched = Ok((s, annual_official));
                        None
                    }
                    None => Some("keine vollständige amtliche Antwort".to_string()),
                },
                Err(e) => Some(e),
            };
            if let Some(error) = error {
                store
                    .mark_solar_market_value_attempt(json!({
                        "year": y, "attemptedAt": attempted_at, "status": OFFICIAL_STATUS,
                        "error": attempt_error(Some(error), &pending), "cooldownUntil": null,
                    }))
                    .await;
                return Ok(stored);
            }
        }
        let result = match fetched {
            Ok((summary, annual_official)) => {
                persist_summary(&summary, annual_official, y, store.as_ref()).await;
                let status = if summary["official"] == true { OFFICIAL_STATUS } else { "ready" };
                store
                    .mark_solar_market_value_attempt(json!({
                        "year": y, "attemptedAt": attempted_at, "status": status,
                        "error": attempt_error(None, &pending), "cooldownUntil": null,
                    }))
                    .await;
                let running = summary
                    .get("runningAnnualCtKwh")
                    .filter(|v| !v.is_null())
                    .or_else(|| persisted.as_ref().and_then(|p| p.pointer("/summary/runningAnnualCtKwh")).filter(|v| !v.is_null()))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut s = summary;
                s["runningAnnualCtKwh"] = running;
                Ok(s)
            }
            Err(e) => {
                let until = js::date_parse(&attempted_at).map(|t| js::iso(t + self.fetch_cooldown_ms));
                store
                    .mark_solar_market_value_attempt(
                        json!({ "year": y, "attemptedAt": attempted_at, "status": "error", "error": e, "cooldownUntil": until }),
                    )
                    .await;
                Err((e, persisted.and_then(|p| p.get("summary").cloned()).unwrap_or_else(empty_summary)))
            }
        };
        match result {
            Ok(s) => Ok(s),
            Err((e, _)) if throw_on_error => Err(e),
            Err((_, s)) => Ok(s),
        }
    }

    /// `backfillMissingSolarMarketValues({years, maxYearsPerRun, pauseMs})`.
    pub async fn backfill_missing_solar_market_values(&self, years: &[Value], max_years_per_run: Option<f64>, pause_ms: u64) -> Value {
        let mut cand: Vec<i64> = years.iter().filter_map(|v| int_of(Some(v))).collect();
        cand.sort_unstable();
        cand.dedup();
        let m = max_years_per_run.unwrap_or(2.0);
        let max = if m == 0.0 || m.is_nan() { 1.0 } else { m }.max(1.0);
        let mut fetched: Vec<i64> = Vec::new();
        for y in cand {
            if fetched.len() as f64 >= max {
                break;
            }
            if let Some(store) = &self.store {
                let p = store.list_solar_market_values_for_year(y).await;
                if !needs_refresh(y, p.as_ref(), &js::iso((self.now)())) {
                    continue;
                }
            }
            if self.get_solar_market_value_summary(Some(&json!(y)), true).await.is_err() {
                continue;
            }
            fetched.push(y);
            if (fetched.len() as f64) < max {
                tokio::time::sleep(std::time::Duration::from_millis(pause_ms)).await;
            }
        }
        json!({ "requestedYears": fetched, "fetchedCount": fetched.len() })
    }
}
