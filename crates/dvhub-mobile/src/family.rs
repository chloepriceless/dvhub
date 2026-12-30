//! Familien-Dashboard – `services/family/index.js` @84694cce (`createFamilyService`).
//!
//! Bündelt Live-Werte, Prognose, Optimierer, Kosten, Wetter, Geräte, MQTT-Kacheln, Tesla und evcc zu einer Antwort
//! für `GET /api/family/status` (alle 5 s je Tablet). Zwischenspeicher 2 s; Tages-/Monats-/Jahres-Kennzahlen nur,
//! solange jemand zuschaut (15 min Nachfrage-Fenster), Tag alle 60 s, Monat/Jahr alle 10 min nacheinander.
//! Fremde Dienste kommen über [`crate::app_services::AppServices`] (fehlt einer → `null`-Abschnitt wie Node D-22).

use crate::app_services::{AppServices, Call, MainWallbox};
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_core::time::LocalZone;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

pub const CACHE_TTL_MS: i64 = 2000;
pub const TODAY_KPIS_REFRESH_MS: u64 = 60_000;
/// `FAMILY_DEMAND_WINDOW_MS`.
pub const FAMILY_DEMAND_WINDOW_MS: i64 = 15 * 60_000;
pub const PERIOD_KPIS_TTL_MS: i64 = 10 * 60 * 1000;
const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

// ── JS-Hilfen ─────────────────────────────────────────────────────────────────────────────────────────────────

/// `Math.round(x)`.
pub fn js_round(x: f64) -> f64 {
    if !x.is_finite() { x } else { (x + 0.5).floor() }
}

/// `Number(x).toFixed(d)` (Gleichstand → größere Zahl wie ECMA-262).
pub fn to_fixed(x: f64, d: usize) -> String {
    if !x.is_finite() {
        return if x.is_nan() {
            "NaN".into()
        } else if x > 0.0 {
            "Infinity".into()
        } else {
            "-Infinity".into()
        };
    }
    if x.abs() >= 1e21 {
        return dvhub_config::js::number_to_string(x);
    }
    let long = format!("{:.*}", d + 40, x.abs());
    let (int_part, frac) = long.split_once('.').unwrap_or((&long, ""));
    let keep = &frac[..d];
    let rest = &frac[d..];
    let mut digits: Vec<u8> = format!("{int_part}{keep}").into_bytes();
    let up = rest.as_bytes().first().is_some_and(|c| *c >= b'5');
    if up {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if digits[i] == b'9' {
                digits[i] = b'0';
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let s = String::from_utf8(digits).unwrap_or_default();
    let (ip, fp) = s.split_at(s.len() - d);
    let body = if d == 0 { ip.to_string() } else { format!("{ip}.{fp}") };
    let zero = body.bytes().all(|c| c == b'0' || c == b'.');
    if x < 0.0 && !zero { format!("-{body}") } else { body }
}

/// `Number(v ?? d)`.
use dvhub_config::js::to_number_or as num_or;

/// `Number(v || 0)`.
use dvhub_config::js::to_number_falsy_zero as num_truthy;

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, k| cur.get(*k))
}

/// `x || null`.
fn or_null(v: Option<&Value>) -> Value {
    match v {
        Some(x) if truthy(Some(x)) => x.clone(),
        _ => Value::Null,
    }
}

/// `x ?? null`.
fn nn(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// `kw(watts)` für einen Rohwert: kW mit 2 Nachkommastellen (`Number(watts || 0)`).
fn kw(watts: Option<&Value>) -> f64 {
    js_round(num_truthy(watts) / 10.0) / 100.0
}

/// `kw(x)` für eine schon gerechnete Zahl (`NaN || 0` = 0).
fn kwf(x: f64) -> f64 {
    js_round(if x.is_nan() { 0.0 } else { x } / 10.0) / 100.0
}

/// `new Date(v).getTime()` für JSON-Werte (`null` → 0 wie JS).
pub fn date_ms(v: Option<&Value>) -> Option<i64> {
    match v {
        None => None,
        Some(Value::Null) => Some(0),
        Some(Value::String(s)) => crate::jsdate::parse(s),
        Some(Value::Bool(b)) => Some(i64::from(*b)),
        Some(x) => {
            let n = to_number(Some(x));
            (n.is_finite() && n.abs() <= 8.64e15).then_some(n.trunc() as i64)
        }
    }
}

/// Ortszeit-Bestandteile `(jahr, monat, tag, stunde, minute, wochentag 0=So)`.
pub fn local_parts(ms: i64) -> (i64, u32, u32, i64, i64, i64) {
    let local = ms + LocalZone::process().offset_ms(ms);
    let days = local.div_euclid(DAY_MS);
    let r = local.rem_euclid(DAY_MS);
    let (y, m, d) = dvhub_types::tz::civil_from_days(days);
    (y, m, d, r / HOUR_MS, (r / 60_000) % 60, (days + 4).rem_euclid(7))
}

/// `toLocaleDateString('en-CA')` → `YYYY-MM-DD` (Ortszeit).
fn local_date_key(ms: Option<i64>) -> String {
    match ms {
        Some(t) => {
            let (y, m, d, ..) = local_parts(t);
            format!("{y:04}-{m:02}-{d:02}")
        }
        None => "Invalid Date".into(),
    }
}

/// `new Date(y, m, d)` (Ortszeit-Mitternacht) → UTC-ms.
pub fn local_midnight(y: i64, m: u32, d: u32) -> i64 {
    let local = dvhub_types::tz::days_from_civil(y, m, d) * DAY_MS;
    let mut utc = local - LocalZone::process().offset_ms(local);
    utc = local - LocalZone::process().offset_ms(utc);
    utc
}

fn iso_day(ms: i64) -> String {
    crate::jsdate::iso(ms)[..10].to_string()
}

// ── Eingaben ──────────────────────────────────────────────────────────────────────────────────────────────────

/// Alles, was `buildFamilyStatus` von außen liest (Node: `ctx.*`).
#[derive(Debug, Clone, Default)]
pub struct FamilyInputs {
    pub cfg: Value,
    /// `buildFallbackStatusPayload(now)`: `victron`, `meter`, `costs`, `epex`.
    pub status: Value,
    /// `licenseService.getCapKwp()`.
    pub cap_kwp: Option<f64>,
    /// `forecastService.buildForecastResponse()`.
    pub forecast: Call<Value>,
    pub optimizer_status: Call<Value>,
    pub epex_nn: Option<Value>,
    pub devices: Option<Vec<Value>>,
    pub mqtt_tiles: Option<Vec<Value>>,
    pub tesla: Call<(Value, Value)>,
    pub main_wallbox: Option<MainWallbox>,
    pub evcc_loadpoints: Call<Vec<Value>>,
    /// `state.schedule.rules`.
    pub rules: Value,
    /// `state.forecast.weather.data`.
    pub weather: Value,
}

/// Protokoll (`pushLog(event, details)`).
pub type LogFn = Arc<dyn Fn(&str, Value) + Send + Sync>;

// ── Abschnitte ────────────────────────────────────────────────────────────────────────────────────────────────

fn round1(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Number(n)) => num(js_round(n.as_f64().unwrap_or(f64::NAN) * 10.0) / 10.0),
        _ => Value::Null,
    }
}

fn derive_today(kpis: Option<&Value>, charts: Option<&Value>, at: i64) -> Value {
    let Some(k) = kpis.filter(|k| k.is_object()) else { return Value::Null };
    json!({
        "pvKwh": round1(k.get("pvKwh")), "loadKwh": round1(k.get("loadKwh")), "importKwh": round1(k.get("importKwh")),
        "exportKwh": round1(k.get("exportKwh")), "batteryChargeKwh": round1(k.get("batteryChargeKwh")),
        "batteryDischargeKwh": round1(k.get("batteryDischargeKwh")), "selfConsumptionKwh": round1(k.get("selfConsumptionKwh")),
        "charts": charts.cloned().unwrap_or(Value::Null),
        "updatedAt": if at != 0 { json!(at) } else { Value::Null },
    })
}

fn hourly(slots: Option<&Value>, f: impl Fn(&Value) -> f64) -> Value {
    let Some(arr) = slots.and_then(Value::as_array).filter(|a| !a.is_empty()) else { return Value::Null };
    let mut sums = [0.0f64; 24];
    for s in arr {
        if !truthy(Some(s)) || !truthy(s.get("ts")) {
            continue;
        }
        let Some(t) = date_ms(s.get("ts")) else { continue };
        let h = local_parts(t).3 as usize;
        let raw = f(s);
        if !raw.is_finite() {
            continue;
        }
        sums[h] += raw;
    }
    Value::Array(sums.iter().map(|s| num(js_round(s * 100.0) / 100.0)).collect())
}

fn quarter_hourly(slots: Option<&Value>, field: &str) -> Value {
    let Some(arr) = slots.and_then(Value::as_array).filter(|a| !a.is_empty()) else { return Value::Null };
    let mut b = vec![Value::Null; 96];
    for s in arr {
        if !truthy(Some(s)) || !truthy(s.get("ts")) {
            continue;
        }
        let Some(t) = date_ms(s.get("ts")) else { continue };
        let (_, _, _, h, m, _) = local_parts(t);
        let idx = (h * 4 + m / 15) as usize;
        let raw = to_number(s.get(field));
        if !raw.is_finite() || idx > 95 {
            continue;
        }
        b[idx] = num(js_round(raw * 100.0) / 100.0);
    }
    Value::Array(b)
}

/// `buildTodayCharts(historyBody)`.
pub fn build_today_charts(body: &Value) -> Value {
    let Some(charts) = body.get("charts").filter(|c| truthy(Some(c))) else { return Value::Null };
    let e = charts.get("dayEnergyLines");
    let n0 = |s: &Value, k: &str| num_truthy(s.get(k));
    json!({
        "solar": hourly(e, |s| n0(s, "pvKwh")),
        "home": hourly(e, |s| n0(s, "loadKwh")),
        "bat": hourly(e, |s| n0(s, "batteryChargeKwh") - n0(s, "batteryDischargeKwh")),
        "grid": hourly(e, |s| n0(s, "importKwh") - n0(s, "exportKwh")),
        "price": quarter_hourly(charts.get("dayPriceLines"), "marketPriceCtKwh"),
    })
}

struct Energy {
    v: Value,
    surplus: bool,
}

fn derive_energy(victron: &Value, meter: &Value) -> Energy {
    let solar = kw(victron.get("pvTotalW"));
    let bat = kw(victron.get("batteryPowerW"));
    let ev = kw(victron.get("evPowerW"));
    let pm = or_null(get(meter, &["semantics", "positiveMeans"]));
    let feed_in = pm.is_null() || pm == json!("feed_in");
    let raw = num_truthy(meter.get("grid_total_w"));
    let total = if feed_in { -raw } else { raw };
    let grid = kwf(total);
    let feeding = total < 0.0;
    let imp = grid.max(0.0);
    let exp = (-grid).max(0.0);
    let home = (js_round((solar + imp - bat.max(0.0) - ev.max(0.0) - exp) * 100.0) / 100.0).max(0.0);
    let surplus = if solar > 0.0 && grid <= 0.0 && home < solar + 0.001 { true } else { solar > home + bat.max(0.0) + ev.max(0.0) };
    Energy {
        v: json!({ "solarKw": num(solar), "homeKw": num(home), "gridKw": num(grid), "batteryKw": num(bat), "evKw": num(ev),
            "feedingToGrid": feeding, "surplus": surplus }),
        surplus,
    }
}

fn derive_battery(victron: &Value, cfg: &Value) -> Value {
    let soc = num_or(victron.get("soc"), 0.0);
    let pw = num_truthy(victron.get("batteryPowerW"));
    let pkw = kwf(pw);
    let mode = if pw > 100.0 {
        "charging"
    } else if pw < -100.0 {
        "discharging"
    } else {
        "idle"
    };
    let cap_wh = num_truthy(get(cfg, &["optimizer", "batteryCapacityWh"]));
    let cap = js_round(cap_wh / 1000.0 * 10.0) / 10.0;
    let runtime = if mode == "discharging" && cap > 0.0 {
        let avail = soc / 100.0 * cap;
        let d = if pkw == 0.0 { 1.0 } else { pkw.abs() };
        num(js_round(avail / d * 10.0) / 10.0)
    } else {
        Value::Null
    };
    json!({ "socPct": num(soc), "powerKw": num(pkw), "mode": mode, "capacityKwh": num(cap), "runtimeHours": runtime, "strings": [] })
}

fn derive_ev(victron: &Value) -> Value {
    let pw = num_truthy(victron.get("evPowerW"));
    let soc = match victron.get("evSocPct") {
        None | Some(Value::Null) => Value::Null,
        x => num(to_number(x)),
    };
    let mode = if pw > 100.0 { if num_truthy(victron.get("pvTotalW")) >= pw { "solar_charging" } else { "grid_charging" } } else { "idle" };
    json!({ "powerKw": num(kwf(pw)), "socPct": soc, "mode": mode, "finishEstIso": null, "vehicles": [] })
}

fn derive_evcc(inp: &FamilyInputs, log: &LogFn) -> Value {
    if let Some(m) = inp.main_wallbox.as_ref().filter(|m| m.direct) {
        return json!({
            "available": !m.loadpoints.is_empty(), "type": m.kind, "modes": m.modes,
            "selectedLoadpoint": m.loadpoints.first().map(|l| nn(l.get("id"))).unwrap_or(Value::Null),
            "loadpoints": m.loadpoints,
        });
    }
    let lps = match &inp.evcc_loadpoints {
        None => return json!({ "available": false, "loadpoints": [] }),
        Some(Err(e)) => {
            log("family_evcc_error", json!({ "error": e }));
            return json!({ "available": false, "loadpoints": [] });
        }
        Some(Ok(l)) => l,
    };
    let sel = to_number(get(&inp.cfg, &["evcc", "dashboardLoadpoint"]));
    let is_int = sel.is_finite() && sel.fract() == 0.0;
    let selected = if is_int && lps.iter().any(|l| l.get("id").and_then(Value::as_f64) == Some(sel)) {
        num(sel)
    } else {
        lps.first().map(|l| nn(l.get("id"))).unwrap_or(Value::Null)
    };
    let mut o = Map::new();
    o.insert("available".into(), json!(!lps.is_empty()));
    o.insert("type".into(), json!("evcc"));
    if let Some(m) = &inp.main_wallbox {
        o.insert("modes".into(), m.modes.clone());
    }
    o.insert("selectedLoadpoint".into(), selected);
    o.insert("loadpoints".into(), Value::Array(lps.clone()));
    Value::Object(o)
}

fn derive_devices(list: Option<&Vec<Value>>) -> Value {
    let mut out = Vec::new();
    for d in list.into_iter().flatten() {
        if !truthy(Some(d)) || d.get("id").is_none_or(Value::is_null) {
            continue;
        }
        let p = to_number(d.get("powerW"));
        let watts = if truthy(d.get("online")) && p.is_finite() { js_round(p).max(0.0) } else { 0.0 };
        let e = to_number(d.get("energyTodayWh"));
        let name = if truthy(d.get("name")) { d.get("name") } else { d.get("id") };
        out.push(json!({
            "id": to_js_string(d.get("id")), "name": to_js_string(name), "watts": num(watts), "online": truthy(d.get("online")),
            "output": d.get("output").filter(|o| o.is_boolean()).cloned().unwrap_or(Value::Null),
            "switchable": truthy(d.get("switchable")),
            "energyTodayWh": if e.is_finite() { num(e) } else { Value::Null },
            "emoji": "🔌", "color": "var(--device)",
        }));
    }
    Value::Array(out)
}

fn derive_tesla(inp: &FamilyInputs, log: &LogFn) -> Value {
    let tcfg = get(&inp.cfg, &["integrations", "tesla"]).cloned().unwrap_or(json!({}));
    if !truthy(tcfg.get("enabled")) {
        return json!({ "enabled": false });
    }
    let (s, last) = match &inp.tesla {
        None => return json!({ "enabled": false }),
        Some(Err(e)) => {
            log("family_tesla_error", json!({ "error": e }));
            return json!({ "enabled": false });
        }
        Some(Ok(x)) => x,
    };
    let last_at = if truthy(Some(last)) { date_ms(Some(last)).map_or(Value::Null, |t| json!(t)) } else { Value::Null };
    let cp = nn(s.get("chargerPower"));
    let charging = s.get("chargingState") == Some(&json!("Charging")) || cp.as_f64().is_some_and(|x| x > 0.0);
    let state = or_null(s.get("state"));
    let stale = matches!(state.as_str(), Some("offline" | "asleep" | "suspended"));
    let name = if truthy(s.get("displayName")) {
        s["displayName"].clone()
    } else if truthy(tcfg.get("name")) {
        tcfg["name"].clone()
    } else {
        json!("Tesla")
    };
    json!({
        "enabled": true, "name": name, "state": state, "since": or_null(s.get("since")), "stale": stale,
        "batteryLevel": nn(s.get("batteryLevel")), "usableBatteryLevel": nn(s.get("usableBatteryLevel")),
        "rangeKm": nn(s.get("estRangeKm")), "ratedRangeKm": nn(s.get("ratedRangeKm")),
        "chargingState": or_null(s.get("chargingState")), "charging": charging, "pluggedIn": nn(s.get("pluggedIn")),
        "chargeLimitSoc": nn(s.get("chargeLimitSoc")), "chargerPowerKw": cp, "insideTempC": nn(s.get("insideTemp")),
        "geofence": or_null(s.get("geofence")), "lastUpdateAt": last_at,
    })
}

fn derive_forecast(resp: Option<&Value>, now: i64) -> Value {
    let Some(r) = resp.filter(|r| truthy(Some(r))) else { return Value::Null };
    let empty = Vec::new();
    let pv = get(r, &["pv", "slots"]).and_then(Value::as_array).unwrap_or(&empty);
    let load = get(r, &["load", "slots"]).and_then(Value::as_array).unwrap_or(&empty);
    let day_key = |s: &Value| -> String {
        let v = if truthy(s.get("start")) { s.get("start") } else { s.get("ts") };
        match v {
            None => String::new(),
            x => date_ms(x).map(iso_day).unwrap_or_default(),
        }
    };
    let today = iso_day(now);
    let tomorrow = iso_day(now + DAY_MS);
    let agg = |slots: &[Value], iso: &str| {
        let mut kwh = 0.0;
        let mut peak = 0.0f64;
        for s in slots {
            if day_key(s) != iso {
                continue;
            }
            let p = num_or(s.get("powerW").filter(|v| !v.is_null()).or(s.get("pv_watts")), 0.0);
            kwh += p * 0.25 / 1000.0;
            if p > peak {
                peak = p;
            }
        }
        json!({ "kwhTotal": num(js_round(kwh * 10.0) / 10.0), "peakKw": num(js_round(peak / 1000.0 * 10.0) / 10.0) })
    };
    let next48: Vec<Value> = pv
        .iter()
        .take(192)
        .map(|s| {
            let ts = match s.get("start") {
                Some(Value::String(st)) => crate::jsdate::parse(st).map_or(Value::Null, |t| json!(t)),
                _ => num(num_truthy(s.get("ts"))),
            };
            let p = num_or(s.get("powerW").filter(|v| !v.is_null()).or(s.get("pv_watts")), 0.0);
            json!({ "ts": ts, "kw": num(js_round(p / 1000.0 * 100.0) / 100.0), "confidence": num(num_or(s.get("confidence"), 0.5)) })
        })
        .collect();
    json!({ "pv": { "today": agg(pv, &today), "tomorrow": agg(pv, &tomorrow), "next48h": next48 }, "load": { "today": agg(load, &today) } })
}

fn derive_price(nn_: Option<&Value>, epex: &Value, costs: &Value) -> Value {
    let imp = costs.get("userImportPriceNowCtKwh").and_then(Value::as_f64).map_or(Value::Null, |x| num(js_round(x * 100.0) / 100.0));
    let Some(e) = nn_.filter(|v| truthy(Some(v))) else {
        return json!({ "nowCtKwh": null, "nextHourCtKwh": null, "todayMinCtKwh": null, "todayMaxCtKwh": null, "importCtKwh": imp, "slots": [] });
    };
    let ct = |p: &[&str]| match get(e, p) {
        None | Some(Value::Null) => Value::Null,
        x => num(to_number(x)),
    };
    let mm = |k: &str| match e.get(k) {
        None | Some(Value::Null) => Value::Null,
        x => num(js_round(to_number(x) / 10.0 * 100.0) / 100.0),
    };
    let slots: Vec<Value> = epex
        .get("data")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|r| json!({ "ts": num(to_number(r.get("ts"))), "ctKwh": num(num_or(r.get("ct_kwh"), 0.0)) })).collect())
        .unwrap_or_default();
    json!({ "nowCtKwh": ct(&["current", "ct_kwh"]), "nextHourCtKwh": ct(&["next", "ct_kwh"]), "todayMinCtKwh": mm("todayMin"),
        "todayMaxCtKwh": mm("todayMax"), "importCtKwh": imp, "slots": slots })
}

fn action_label(a: Option<&Value>) -> Value {
    match a.and_then(Value::as_str) {
        Some("grid_charging") => json!("Günstig laden"),
        Some("self_consume") => json!("Batterie nutzt Solar"),
        Some("discharge") => json!("Batterie entlädt"),
        Some("hold") => json!("Batterie hält"),
        _ => or_null(a),
    }
}

fn derive_optimizer(st: Option<&Value>, rules: &Value, now: i64) -> Value {
    let empty = Vec::new();
    let rules = rules.as_array().unwrap_or(&empty);
    let mut sel: Vec<&Value> = rules
        .iter()
        .filter(|r| {
            truthy(Some(r))
                && r.get("source") == Some(&json!("forecast_optimizer"))
                && to_number(r.get("slotTs")).is_finite()
                && to_number(r.get("slotEndTs")) > now as f64
        })
        .collect();
    sel.sort_by(|a, b| to_number(a.get("slotTs")).partial_cmp(&to_number(b.get("slotTs"))).unwrap_or(std::cmp::Ordering::Equal));
    let plan: Vec<Value> = sel
        .into_iter()
        .take(16)
        .map(|r| {
            let v = to_number(r.get("value"));
            let fv = if v.is_finite() { num(v) } else { Value::Null };
            json!({
                "startTs": num(to_number(r.get("slotTs"))), "endTs": num(to_number(r.get("slotEndTs"))), "target": or_null(r.get("target")),
                "gridW": if r.get("target") == Some(&json!("gridSetpointW")) { fv.clone() } else { Value::Null },
                "value": fv, "hold": r.get("closedLoopHold") == Some(&Value::Bool(true)), "enabled": r.get("enabled") != Some(&Value::Bool(false)),
            })
        })
        .collect();
    let enabled = st.is_some_and(|s| truthy(s.get("enabled")));
    if !enabled && plan.is_empty() {
        return json!({ "enabled": false, "planSlots": [] });
    }
    let null = Value::Null;
    let st = st.unwrap_or(&null);
    let schedule = st.get("schedule").filter(|s| s.is_array()).cloned().unwrap_or(json!([]));
    let first = schedule.get(0).filter(|v| truthy(Some(v)));
    let second = schedule.get(1).filter(|v| truthy(Some(v)));
    let cur = first.and_then(|f| f.get("action")).filter(|a| truthy(Some(a))).or(st.get("currentAction"));
    let source = if truthy(st.get("source")) {
        st["source"].clone()
    } else if plan.is_empty() {
        Value::Null
    } else {
        json!("eos")
    };
    json!({
        "enabled": true, "source": source, "lastRunAt": or_null(st.get("lastRunAt")), "currentAction": or_null(cur),
        "currentActionLabel": action_label(cur),
        "nextActionAt": or_null(second.and_then(|s| s.get("ts"))),
        "nextActionLabel": second.map_or(Value::Null, |s| action_label(s.get("action"))),
        "schedule": schedule, "planSlots": plan,
    })
}

fn numv(v: Option<&Value>) -> Value {
    let n = to_number(v);
    if n.is_finite() { num(n) } else { Value::Null }
}

fn derive_weather(rows: &Value, now: i64) -> Value {
    let Some(rows) = rows.as_array().filter(|r| !r.is_empty()) else { return Value::Null };
    let ts = |r: &Value| date_ms(r.get("ts_utc"));
    let current = rows
        .iter()
        .find(|r| ts(r).is_some_and(|t| t <= now && now < t + HOUR_MS))
        .or_else(|| rows.iter().find(|r| ts(r).is_some_and(|t| t >= now)))
        .unwrap_or(&rows[rows.len() - 1]);
    let key = local_date_key(Some(now));
    let (mut minc, mut maxc): (Option<f64>, Option<f64>) = (None, None);
    for r in rows {
        if local_date_key(ts(r)) != key {
            continue;
        }
        let t = to_number(r.get("temperature_c"));
        if !t.is_finite() {
            continue;
        }
        if minc.is_none_or(|m| t < m) {
            minc = Some(t);
        }
        if maxc.is_none_or(|m| t > m) {
            maxc = Some(t);
        }
    }
    let hours: Vec<Value> = rows
        .iter()
        .filter(|r| ts(r).is_some_and(|t| t >= now - HOUR_MS))
        .take(12)
        .map(|r| {
            json!({ "ts": ts(r).map_or(Value::Null, |t| json!(t)), "tempC": numv(r.get("temperature_c")), "code": numv(r.get("weather_code")),
                "precipPct": numv(r.get("precip_prob_pct")), "cloudPct": numv(r.get("cloud_cover_pct")), "windMs": numv(r.get("wind_speed_ms")),
                "humidityPct": numv(r.get("humidity_pct")) })
        })
        .collect();
    struct B {
        key: String,
        ts: Option<i64>,
        min: Option<f64>,
        max: Option<f64>,
        pp: Option<f64>,
        code: Option<f64>,
        delta: f64,
    }
    let mut buckets: Vec<B> = Vec::new();
    for r in rows {
        let t = ts(r);
        let k = local_date_key(t);
        let i = match buckets.iter().position(|b| b.key == k) {
            Some(i) => i,
            None => {
                buckets.push(B { key: k, ts: t, min: None, max: None, pp: None, code: None, delta: f64::INFINITY });
                buckets.len() - 1
            }
        };
        let b = &mut buckets[i];
        let n = |k: &str| Some(to_number(r.get(k))).filter(|x| x.is_finite());
        if let Some(tc) = n("temperature_c") {
            if b.min.is_none_or(|m| tc < m) {
                b.min = Some(tc);
            }
            if b.max.is_none_or(|m| tc > m) {
                b.max = Some(tc);
            }
        }
        if let Some(pp) = n("precip_prob_pct")
            && b.pp.is_none_or(|m| pp > m)
        {
            b.pp = Some(pp);
        }
        let delta = t.map_or(f64::NAN, |t| (local_parts(t).3 - 12).abs() as f64);
        if let Some(c) = n("weather_code")
            && delta < b.delta
        {
            b.code = Some(c);
            b.delta = delta;
        }
    }
    // Node sortiert nach `a.ts - b.ts` (NaN → 0 = gleich, stabil).
    buckets.sort_by(|a, b| match (a.ts, b.ts) {
        (Some(x), Some(y)) => x.cmp(&y),
        _ => std::cmp::Ordering::Equal,
    });
    let o = |x: Option<f64>| x.map_or(Value::Null, num);
    let days: Vec<Value> = buckets
        .iter()
        .take(4)
        .map(|b| json!({ "dateKey": b.key, "ts": b.ts.map_or(Value::Null, |t| json!(t)), "minC": o(b.min), "maxC": o(b.max), "code": o(b.code), "precipMaxPct": o(b.pp) }))
        .collect();
    json!({
        "provider": "open_meteo", "tempC": numv(current.get("temperature_c")), "code": numv(current.get("weather_code")),
        "cloudPct": numv(current.get("cloud_cover_pct")), "precipPct": numv(current.get("precip_prob_pct")),
        "windMs": numv(current.get("wind_speed_ms")), "humidityPct": numv(current.get("humidity_pct")),
        "visibilityM": numv(current.get("visibility_m")), "minC": o(minc), "maxC": o(maxc), "hours": hours, "days": days,
    })
}

/// `pickPeriodKpis(k)`.
pub fn pick_period_kpis(k: Option<&Value>) -> Value {
    let Some(k) = k.filter(|k| k.is_object()) else { return Value::Null };
    // Leer heißt „nicht bekannt“ (Marktwert bei fester Vergütung), nicht 0.
    let r2 = |key: &str| {
        let n = k.get(key).filter(|v| !v.is_null()).map_or(f64::NAN, |v| to_number(Some(v)));
        if n.is_finite() { num(js_round(n * 100.0) / 100.0) } else { Value::Null }
    };
    let mut o = Map::new();
    for key in [
        "pvKwh",
        "exportKwh",
        "importKwh",
        "loadKwh",
        "selfConsumptionKwh",
        "exportRevenueEur",
        "importCostEur",
        "netEur",
        "avoidedImportGrossEur",
        "grossReturnEur",
        "dvRevenueCtKwh",
        "periodMarketValueCtKwh",
        "annualMarketValueCtKwh",
        "weightedApplicableValueCtKwh",
        "cycles",
        "eegExtensionMonths",
    ] {
        o.insert(key.into(), r2(key));
    }
    Value::Object(o)
}

fn derive_savings(costs: &Value, today: Option<&Value>, month: Option<&Value>) -> Value {
    let net_raw = num_truthy(costs.get("netEur"));
    let month_net = to_number(month.and_then(|m| m.get("netEur")));
    let month_eur = if month_net.is_finite() {
        dvhub_config::js::number_to_string(js_round(month_net))
    } else {
        dvhub_config::js::number_to_string(js_round(net_raw.abs() * 30.0))
    };
    let hr = to_number(today.and_then(|t| t.get("exportRevenueEur")));
    let ha = to_number(today.and_then(|t| t.get("avoidedImportGrossEur")));
    json!({
        "todayEur": to_fixed(net_raw.abs(), 2),
        "netEur": num(js_round(net_raw * 100.0) / 100.0),
        "monthEur": month_eur,
        "feedInRevenueEur": to_fixed(if hr.is_finite() { hr } else { num_truthy(costs.get("revenueEur")).abs() }, 2),
        "avoidedCostEur": to_fixed(if ha.is_finite() { ha } else { num_truthy(costs.get("costEur")).abs() }, 2),
    })
}

const WEEKDAYS: [&str; 7] = ["Sonntag", "Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag"];
const MONTHS: [&str; 12] =
    ["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"];

fn derive_greeting(surplus: bool, st: Option<&Value>, now: i64) -> Value {
    let (_, m, d, h, min, wd) = local_parts(now);
    let hello = if h < 11 {
        "Guten Morgen"
    } else if h < 14 {
        "Guten Tag"
    } else if h < 18 {
        "Guten Nachmittag"
    } else {
        "Guten Abend"
    };
    let message =
        if surplus { "Dein Haus produziert mehr Strom als es braucht" } else { "Dein Haus braucht gerade mehr als die Sonne liefert" };
    let mut mood_label = if surplus { "Alles läuft perfekt" } else { "Batterie hilft aus" };
    if let Some(s) = st.filter(|s| truthy(s.get("enabled"))) {
        let first = match s.get("schedule").and_then(Value::as_array).and_then(|a| a.first()).filter(|f| truthy(Some(f))) {
            Some(f) => f.get("action"),
            None => s.get("currentAction"),
        };
        if first == Some(&json!("grid_charging")) {
            mood_label = "Optimizer lädt gerade günstig";
        }
    }
    json!({
        "hello": hello, "message": message, "mood": if surplus { "good" } else { "warn" }, "moodLabel": mood_label,
        "time": format!("{h:02}:{min:02}"),
        "date": format!("{}, {}. {}", WEEKDAYS[wd as usize], d, MONTHS[(m - 1) as usize]),
    })
}

/// Kennzahlen-Stand (Node: `todayKpis`, `todayCharts`, `todayKpisAt`, `periodKpis`).
#[derive(Debug, Clone, Default)]
pub struct Kpis {
    pub today: Option<Value>,
    pub charts: Option<Value>,
    pub today_at: i64,
    pub month: Option<Value>,
    pub year: Option<Value>,
}

/// Payload von `buildFamilyStatus` ohne Zwischenspeicher (rein).
pub fn build_payload(inp: &FamilyInputs, kpis: &Kpis, presence: &Value, now: i64, log: &LogFn) -> Value {
    let mut victron = inp.status.get("victron").filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    if let Some(c) = inp.cap_kwp.filter(|c| c.is_finite() && *c > 0.0) {
        dvhub_core::pv_cap::cap_victron_pv_for_display(&mut victron, Some(c * 1000.0));
    }
    let pick = |k: &str| inp.status.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(json!({}));
    let (meter, costs, epex) = (pick("meter"), pick("costs"), pick("epex"));
    let forecast = match &inp.forecast {
        Some(Ok(f)) => Some(f.clone()),
        Some(Err(e)) => {
            log("family_forecast_error", json!({ "error": e }));
            None
        }
        None => None,
    };
    let opt = match &inp.optimizer_status {
        Some(Ok(f)) => Some(f.clone()),
        Some(Err(e)) => {
            log("family_optimizer_error", json!({ "error": e }));
            None
        }
        None => None,
    };
    let energy = derive_energy(&victron, &meter);
    let cfg = &inp.cfg;
    let fam = |k: &str| or_null(get(cfg, &["family", k]));
    json!({
        "now": now,
        "energy": energy.v,
        "battery": derive_battery(&victron, cfg),
        "ev": derive_ev(&victron),
        "devices": derive_devices(inp.devices.as_ref()),
        "mqttTiles": inp.mqtt_tiles.clone().unwrap_or_default(),
        "tesla": derive_tesla(inp, log),
        "evcc": derive_evcc(inp, log),
        "forecast": derive_forecast(forecast.as_ref(), now),
        "today": derive_today(kpis.today.as_ref(), kpis.charts.as_ref(), kpis.today_at),
        "price": derive_price(inp.epex_nn.as_ref(), &epex, &costs),
        "optimizer": derive_optimizer(opt.as_ref(), &inp.rules, now),
        "weather": derive_weather(&inp.weather, now),
        "periods": { "day": pick_period_kpis(kpis.today.as_ref()), "month": pick_period_kpis(kpis.month.as_ref()), "year": pick_period_kpis(kpis.year.as_ref()) },
        "savings": derive_savings(&costs, kpis.today.as_ref(), kpis.month.as_ref()),
        "greeting": derive_greeting(energy.surplus, opt.as_ref(), now),
        "presence": presence,
        "config": { "screensaver": fam("screensaver"), "presence": fam("presence"), "weather": fam("weather") },
    })
}

// ── Dienst ────────────────────────────────────────────────────────────────────────────────────────────────────

#[derive(Default)]
struct Inner {
    presence: Value,
    cached: Option<(Value, i64)>,
    kpis: Kpis,
    last_demand_at: i64,
    period_at: i64,
    period_key: Option<String>,
    period_running: bool,
}

/// Der Familien-Dienst (Node `createFamilyService`).
pub struct FamilyService {
    inner: Mutex<Inner>,
    log: LogFn,
}

impl FamilyService {
    pub fn new(log: LogFn) -> Arc<Self> {
        let inner = Inner { presence: json!({ "detected": false, "source": null, "updatedAt": 0 }), ..Default::default() };
        Arc::new(Self { inner: Mutex::new(inner), log })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Nachfrage vermerken; `true` = das Dashboard kam (wieder) dazu → Kennzahlen sofort auffrischen.
    pub fn note_demand(&self, now: i64) -> bool {
        let mut g = self.lock();
        let resumed = g.last_demand_at == 0 || now - g.last_demand_at > FAMILY_DEMAND_WINDOW_MS;
        g.last_demand_at = now;
        resumed
    }

    /// Jemand schaut zu (Takt-Bedingung).
    pub fn in_demand(&self, now: i64) -> bool {
        let g = self.lock();
        g.last_demand_at != 0 && now - g.last_demand_at <= FAMILY_DEMAND_WINDOW_MS
    }

    /// Zwischengespeicherte Antwort (< 2 s).
    pub fn cached(&self, now: i64) -> Option<Value> {
        self.lock().cached.as_ref().filter(|(_, at)| now - at < CACHE_TTL_MS).map(|(v, _)| v.clone())
    }

    /// `buildFamilyStatus()` mit fertig gesammelten Eingaben (`inputs` nur rufen, wenn nicht zwischengespeichert).
    pub fn build_family_status(&self, now: i64, inputs: impl FnOnce() -> FamilyInputs) -> Value {
        if let Some(v) = self.cached(now) {
            return v;
        }
        let inp = inputs();
        let (kpis, presence) = {
            let g = self.lock();
            (g.kpis.clone(), g.presence.clone())
        };
        let p = build_payload(&inp, &kpis, &presence, now, &self.log);
        self.lock().cached = Some((p.clone(), now));
        p
    }

    /// `setPresence({detected, source})`.
    pub fn set_presence(&self, detected: bool, source: Option<&str>, now: i64) {
        let src = source.filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
        {
            let mut g = self.lock();
            g.presence = json!({ "detected": detected, "source": src, "updatedAt": now });
            g.cached = None;
        }
        (self.log)("family_presence", json!({ "detected": detected, "source": src }));
    }

    /// `getPresence()`.
    pub fn presence(&self) -> Value {
        self.lock().presence.clone()
    }

    pub fn kpis(&self) -> Kpis {
        self.lock().kpis.clone()
    }

    /// `refreshTodayKpis()` samt Monat/Jahr.
    /// `cfg` wird nach jeder Abfrage neu gelesen (Node `getCfg()`).
    pub async fn refresh_today_kpis(&self, svc: &dyn AppServices, cfg: &(dyn Fn() -> Value + Send + Sync), now: i64) {
        let date = iso_day(now);
        match svc.history_summary("day", &date).await {
            None => {
                let mut g = self.lock();
                g.kpis.today = None;
                g.kpis.charts = None;
                return;
            }
            Some(Err(e)) => {
                (self.log)("family_today_kpis_error", json!({ "error": e }));
                return;
            }
            Some(Ok(r)) => {
                if let Some(k) = get(&r, &["body", "kpis"]).filter(|k| truthy(Some(k))) {
                    let charts = r.get("body").map(build_today_charts).filter(|c| !c.is_null());
                    let mut g = self.lock();
                    g.kpis.today = Some(k.clone());
                    g.kpis.charts = charts;
                    g.kpis.today_at = now;
                    g.cached = None;
                }
            }
        }
        self.refresh_period_kpis(svc, cfg, now).await;
    }

    /// `premiumConfigKey()`.
    fn premium_key(cfg: &Value) -> String {
        let u = cfg.get("userEnergyPricing").cloned().unwrap_or(json!({}));
        let a =
            [u.get("pvPlants"), u.get("marketValueMode"), u.get("applicableValueOverrideCtKwh")].map(|x| x.cloned().unwrap_or(Value::Null));
        dvhub_config::js::stringify(Some(&json!(a)))
    }

    /// Hat sich während der Abfragen eine Einstellung geändert, gilt ihr Ergebnis nicht: verwerfen und neu fragen.
    async fn refresh_period_kpis(&self, svc: &dyn AppServices, cfg: &(dyn Fn() -> Value + Send + Sync), now: i64) {
        while self.period_kpis_run(svc, cfg, now).await {}
    }

    /// Ein Lauf; `true` = die Einstellungen haben sich inzwischen geändert.
    async fn period_kpis_run(&self, svc: &dyn AppServices, cfg: &(dyn Fn() -> Value + Send + Sync), now: i64) -> bool {
        let key = Self::premium_key(&cfg());
        {
            let mut g = self.lock();
            if g.period_key.as_deref() != Some(key.as_str()) {
                g.period_at = 0;
            }
            if now - g.period_at < PERIOD_KPIS_TTL_MS || g.period_running {
                return false;
            }
            g.period_key = Some(key.clone());
            g.period_at = now;
            g.period_running = true;
        }
        let month_date = format!("{}01", &crate::jsdate::iso(now)[..8]);
        let year_date = format!("{}-01-01", local_parts(now).0);
        let m = svc.history_summary("month", &month_date).await;
        let y = match &m {
            Some(Err(_)) => None,
            _ => svc.history_summary("year", &year_date).await,
        };
        let outdated = Self::premium_key(&cfg()) != key;
        let mut g = self.lock();
        g.period_running = false;
        if outdated {
            g.period_at = 0;
        }
        for r in [&m, &y] {
            if let Some(Err(e)) = r {
                drop(g);
                (self.log)("family_period_kpis_error", json!({ "error": e }));
                return outdated;
            }
        }
        if outdated {
            return true;
        }
        if let Some(Ok(v)) = &m
            && let Some(k) = get(v, &["body", "kpis"]).filter(|k| truthy(Some(k)))
        {
            g.kpis.month = Some(k.clone());
        }
        if let Some(Ok(v)) = &y
            && let Some(k) = get(v, &["body", "kpis"]).filter(|k| truthy(Some(k)))
        {
            g.kpis.year = Some(k.clone());
        }
        g.cached = None;
        false
    }

    /// `close()`.
    pub fn close(&self) {
        self.lock().cached = None;
    }
}

/// Eingaben aus dem Kontext sammeln (Node: `ctx.buildFallbackStatusPayload`, `ctx.state`, Dienste).
/// `forecast` = Ergebnis von `ForecastSource::forecast_response` (asynchron, vom Aufrufer vorher
/// geholt).
pub fn gather_inputs(
    ctx: &dvhub_core::Ctx,
    svc: &dyn AppServices,
    tiles: Option<Vec<Value>>,
    forecast: Option<Value>,
    now: i64,
) -> FamilyInputs {
    let cfg = ctx.config.effective();
    let st = ctx.state.status_map();
    let mut status = Map::new();
    for k in ["victron", "meter", "costs", "epex"] {
        status.insert(k.into(), st.get(k).cloned().unwrap_or(Value::Null));
    }
    // Node `buildMeterSnapshot`: die Bedeutung des Vorzeichens reist im Zählerstand mit; die Scheibe kennt sie nicht.
    if let (Some(m), Some(p)) = (status.get_mut("meter").and_then(Value::as_object_mut), cfg.get("gridPositiveMeans")) {
        m.insert("semantics".into(), json!({ "positiveMeans": p }));
    }
    let schedule = st.get("schedule").cloned().unwrap_or(Value::Null);
    let forecast_slice = st.get("forecast").cloned().unwrap_or(Value::Null);
    let main = svc.main_wallbox();
    FamilyInputs {
        cap_kwp: dvhub_core::pv_cap::cap_kwp(ctx.license.kwp()),
        forecast: forecast.map(Ok),
        optimizer_status: svc.optimizer_status(),
        epex_nn: svc.epex_now_next(now),
        devices: svc.devices(),
        mqtt_tiles: tiles,
        tesla: svc.tesla(),
        evcc_loadpoints: if main.as_ref().is_some_and(|m| m.direct) { None } else { svc.evcc_loadpoints() },
        main_wallbox: main,
        rules: schedule.get("rules").cloned().unwrap_or(Value::Null),
        weather: get(&forecast_slice, &["weather", "data"]).cloned().unwrap_or(Value::Null),
        status: Value::Object(status),
        cfg: cfg.to_value(),
    }
}
