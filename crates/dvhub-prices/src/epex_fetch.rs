//! Day-Ahead-Preise holen (Node `epex-fetch.js` @84694cce).
//!
//! Quellen: `dvhub` = dvhub.online, still zurück auf Energy-Charts, auch für einzelne fehlende Tage (A-P14-26); `public` = nur Energy-Charts; `luox` = LUOX zuerst,
//! fehlende Tage aus dem gehaltenen Stand oder der öffentlichen Kette (nur Preiszone DE-LU). Takt 15 min mit
//! [`epex_refresh_due`]. Seit 22.10. nur Day-Ahead (kein Intraday).
//!
//! `fetchVrmForecast` (VRM-Solar-/Verbrauchsprognose, steht in Node in derselben Datei) gehört fachlich zur Prognose
//! und ist hier nicht portiert – siehe `docs/abweichungen/P14.md` (A-P14-6).

use crate::common::{TpResult, add_days_to_date, local_date_of, local_midnight, local_minute_of_day};
use crate::fetch::{Fetch, Request};
use crate::js::{self, jnum, price_number, truthy};
use crate::price_outlook::GetCfg;
use crate::store::{Store, build_price_telemetry_samples};
use async_trait::async_trait;
use dvhub_core::{EventLog, Severity};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

const LUOX_RETRY_UNTIL_MINUTE: i64 = 20 * 60;
const DAY_AHEAD_MINUTE: i64 = 13 * 60;
/// Ab dann gilt ein bei dvhub.online fehlender Folgetag als Ausfall: Die Auktionsergebnisse kommen gegen 13 Uhr, der Server
/// fragt bis 14 Uhr nach.
const SUPPLEMENT_MINUTE: i64 = 14 * 60 + 30;
/// Streuung der Boxen über diese Minuten, damit bei einem Ausfall nicht alle zugleich Energy-Charts fragen.
const SUPPLEMENT_SPREAD_MIN: i64 = 30;
/// Abstand zweier Nachfragen bei der Ersatzquelle.
const SUPPLEMENT_SPACING_MS: i64 = 60 * 60 * 1000;
/// So lange vor Beginn eines Markttags (23:00 Marktzeit am Vortag) dürfen unbestätigte Preise frühestens eine Lücke füllen:
/// Dann kommt nichts Besseres mehr, und der Tageswechsel steht nicht ohne Preise da.
const UNVERIFIED_LEAD_MS: i64 = 60 * 60 * 1000;
const STALE_MS: i64 = 6 * 60 * 60 * 1000;
const FETCH_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_PRICE_API: &str = "https://dvhub.online";
pub const ENERGY_CHARTS_PRICE_URL: &str = "https://api.energy-charts.info/price";

fn tz_of(cfg: &Value) -> String {
    cfg.get("epex").and_then(|e| e.get("timezone")).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("Europe/Berlin").to_string()
}

fn bzn_of(cfg: &Value) -> String {
    cfg.get("epex")
        .and_then(|e| e.get("bzn"))
        .filter(|v| truthy(Some(v)))
        .map_or_else(|| "DE-LU".to_string(), |v| js::to_js_string(Some(v)))
}

fn add_days(d: &str, n: i64) -> String {
    add_days_to_date(d, n).unwrap_or_default()
}

fn for_day(rows: &[Value], day: &str) -> Vec<Value> {
    rows.iter().filter(|r| r.get("day").and_then(Value::as_str) == Some(day)).cloned().collect()
}

// Ein Ausfall ist keine Änderung des Zeitrasters. Stundenpreise liegen auf
// vollen Stunden, bei mehrdeutigen Einzelwerten bleibt der Standard 15 min.
fn interval_ms(rows: &[Value]) -> i64 {
    if rows.len() >= 2
        && rows.iter().all(|r| r["ts"].as_i64().is_some_and(|t| t % 3_600_000 == 0))
        && rows.windows(2).any(|w| w[1]["ts"].as_i64().zip(w[0]["ts"].as_i64()).is_some_and(|(b, a)| b.checked_sub(a) == Some(3_600_000)))
    {
        3_600_000
    } else {
        900_000
    }
}

/// Passen zwei Teilreihen ins selbe Raster? Eine einzelne Zeile hat keinen Abstand; sie zählt zum Raster der
/// anderen Reihe, wenn ihr Beginn darauf liegt (eine nachgelieferte Stunde in einem Stundentag).
fn same_cadence(a: &[Value], b: &[Value]) -> bool {
    let on = |rows: &[Value], step: i64| rows.iter().all(|r| r["ts"].as_i64().is_some_and(|t| t % step == 0));
    match (a.len() < 2, b.len() < 2) {
        (false, false) => interval_ms(a) == interval_ms(b),
        (true, false) => on(a, interval_ms(b)),
        (false, true) => on(b, interval_ms(a)),
        (true, true) => true,
    }
}

/// Enthält die Reihe die Zeile, die zum Zeitpunkt `at` gilt?
fn covers(rows: &[Value], at: i64) -> bool {
    let step = interval_ms(rows);
    rows.iter().any(|r| r["ts"].as_i64().is_some_and(|t| t <= at && at < t + step))
}

/// `epexRefreshDue(state, cfg, nowMs)`: `state_epex` = `state.epex`.
pub fn epex_refresh_due(state_epex: Option<&Value>, cfg: &Value, now_ms: i64) -> bool {
    let tz = tz_of(cfg);
    let today = local_date_of(now_ms, &tz);
    let get = |k: &str| state_epex.and_then(|s| s.get(k));
    let zone_changed = truthy(get("bzn")) && js::to_js_string(get("bzn")) != bzn_of(cfg);
    let date = get("date").filter(|v| truthy(Some(v))).map(|v| js::to_js_string(Some(v)));
    let must_refresh = date.as_deref() != Some(today.as_str()) || zone_changed;
    let updated = {
        let u = js::number(get("updatedAt"));
        if truthy(get("updatedAt")) && !u.is_nan() { u } else { 0.0 }
    };
    let stale = now_ms as f64 - updated > STALE_MS as f64;
    let tomorrow = add_days(&today, 1);
    let rows = get("data").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    // Vollständigkeit und Uhrzeit am Markttag gemessen: In einer anderen Zeitzone fehlt dem Ortstag morgen immer ein Stück.
    let (Some((from, _)), Some((to, _))) = (local_midnight(&today, &tz), local_midnight(&add_days(&today, 2), &tz)) else {
        return true;
    };
    let market_today = local_date_of(now_ms, MARKET_TZ);
    let complete = |d: &str| market_day(rows, d, (from, to)).1;
    if get("ok") == Some(&Value::Bool(false)) || !complete(&market_today) {
        return true;
    }
    // Solange die Box unbestätigte Preise hält, bei jedem Takt (15 min) nach der Bestätigung fragen (A-P14-29).
    let market_start = local_midnight(&market_today, MARKET_TZ).map_or(i64::MIN, |(t, _)| t);
    if rows.iter().any(|r| is_unverified(r) && r["ts"].as_i64().is_some_and(|t| t >= market_start)) {
        return true;
    }
    let has_tomorrow = complete(&add_days(&market_today, 1));
    let minutes = local_minute_of_day(now_ms, MARKET_TZ);
    let day_ahead_due = minutes >= DAY_AHEAD_MINUTE && !has_tomorrow;
    let by_day = |d: &str| get("sourceByDay").and_then(|m| m.get(d)).and_then(Value::as_str) == Some("luox");
    let epex = cfg.get("epex");
    let luox_pending = epex.and_then(|e| e.get("priceSource")).and_then(Value::as_str) == Some("luox")
        && bzn_of(cfg) == "DE-LU"
        && !must_refresh
        && (!by_day(&today) || ((DAY_AHEAD_MINUTE..LUOX_RETRY_UNTIL_MINUTE).contains(&minutes) && !by_day(&tomorrow)));
    must_refresh || stale || day_ahead_due || luox_pending
}

/// Markttag des Day-Ahead-Handels (SDAC): in ganz Europa von Mitternacht bis Mitternacht MEZ/MESZ.
const MARKET_TZ: &str = "Europe/Berlin";

/// Zeilen des Markttags `mday`, dazu, ob er lückenlos ist, soweit er im geholten Fenster `[from, to)` liegt. Das Fenster sind
/// Ortstage: In einer anderen Zeitzone ragt der Markttag am Rand heraus.
fn market_day(rows: &[Value], mday: &str, (from, to): (i64, i64)) -> (Vec<Value>, bool) {
    let (Some((start, _)), Some((end, _))) = (local_midnight(mday, MARKET_TZ), local_midnight(&add_days(mday, 1), MARKET_TZ)) else {
        return (Vec::new(), false);
    };
    let (start, end) = (start.max(from), end.min(to));
    if start >= end {
        return (Vec::new(), false);
    }
    let mut own: Vec<Value> = rows.iter().filter(|r| r["ts"].as_i64().is_some_and(|t| (start..end).contains(&t))).cloned().collect();
    own.sort_by_key(|r| r["ts"].as_i64());
    own.dedup_by_key(|r| r["ts"].as_i64());
    let complete = [900_000, 3_600_000].iter().any(|step| {
        own.len() as i64 * step == end - start && own.iter().enumerate().all(|(i, r)| r["ts"].as_i64() == Some(start + i as i64 * step))
    });
    (own, complete)
}

/// Vom Preisserver als vorläufig gekennzeichnet (`verified: false`). Das Kennzeichen hängt an der Zeile und wandert mit ihr durch
/// Auswahl und gehaltenen Stand. Fehlt es, gilt die Zeile als bestätigt (ältere und eigene Preisserver, andere Quellen).
fn is_unverified(r: &Value) -> bool {
    r.get("verified") == Some(&Value::Bool(false))
}

/// Der gehaltene Stand: Zeilen (leer nach einem Wechsel der Preiszone) und das Fenster `[von, bis)`, für das er geholt wurde.
struct Held {
    rows: Vec<Value>,
    window: (i64, i64),
}

impl Held {
    fn of(state: &Value, bzn: &str, tz: &str) -> Self {
        let same_zone = state.get("bzn").filter(|v| truthy(Some(v))).is_none_or(|v| js::to_js_string(Some(v)) == bzn);
        let rows = state.get("data").and_then(Value::as_array).filter(|_| same_zone).cloned().unwrap_or_default();
        let day = |k: &str| state.get(k).and_then(Value::as_str);
        let window = day("date").zip(day("nextDate")).and_then(|(a, b)| day_window(a, b, tz)).unwrap_or((0, 0));
        Self { rows, window }
    }

    /// Teil von `window`, den der gehaltene Stand überhaupt kennen kann: Nach dem Ortstageswechsel reicht das neue Fenster weiter.
    fn known(&self, (from, to): (i64, i64)) -> (i64, i64) {
        (from.max(self.window.0), to.min(self.window.1))
    }

    /// Gehaltener Markttag, und ob er vollständig ist, soweit er damals im Fenster lag.
    fn day(&self, mday: &str, window: (i64, i64)) -> (Vec<Value>, bool) {
        market_day(&self.rows, mday, self.known(window))
    }
}

/// Abruffenster der Ortstage `day` bis einschließlich `day2`.
fn day_window(day: &str, day2: &str, tz: &str) -> Option<(i64, i64)> {
    Some((local_midnight(day, tz)?.0, local_midnight(&add_days(day2, 1), tz)?.0))
}

/// Zeilen, die zum Zeitpunkt `now` noch gelten oder kommen.
fn upcoming(rows: &[Value], now: i64) -> Vec<Value> {
    let step = interval_ms(rows);
    rows.iter().filter(|r| r["ts"].as_i64().is_some_and(|t| t + step > now)).cloned().collect()
}

/// Unterschied zweier Reihen desselben Tages: Anzahl der Zeitpunkte mit anderem oder nur einseitig vorhandenem Preis und die
/// größte Preisdifferenz [€/MWh] der gemeinsamen Zeitpunkte. `None` = gleich.
fn price_changes(old: &[Value], new: &[Value]) -> Option<(usize, f64)> {
    let by_ts =
        |rows: &[Value]| -> BTreeMap<i64, f64> { rows.iter().filter_map(|r| Some((r["ts"].as_i64()?, r["eur_mwh"].as_f64()?))).collect() };
    let (old, new) = (by_ts(old), by_ts(new));
    let diffs: Vec<f64> = new.iter().filter_map(|(t, n)| old.get(t).map(|o| (n - o).abs())).collect();
    let changed = old.len() + new.len() - 2 * diffs.len() + diffs.iter().filter(|d| **d > 0.0).count();
    (changed > 0).then(|| (changed, diffs.into_iter().fold(0.0, f64::max)))
}

/// `dayComplete(rows, day, timeZone)`: lückenloser 15- oder 60-min-Takt von Ortsmitternacht bis Ortsmitternacht.
pub fn day_complete(rows: &[Value], day: &str, time_zone: &str) -> bool {
    if rows.is_empty() {
        return false;
    }
    let (Some((start, _)), Some((end, _))) = (local_midnight(day, time_zone), local_midnight(&add_days(day, 1), time_zone)) else {
        return false;
    };
    let mut ts: Vec<f64> = Vec::new();
    for r in rows {
        let t = js::number(r.get("ts"));
        if !ts.iter().any(|x| *x == t || (x.is_nan() && t.is_nan())) {
            ts.push(t);
        }
    }
    ts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if ts[0] != start as f64 {
        return false;
    }
    for step in [900_000i64, 3_600_000] {
        if (end - start) % step != 0 || ts.len() as i64 != (end - start) / step {
            continue;
        }
        if ts.iter().enumerate().all(|(i, t)| *t == (start + i as i64 * step) as f64) {
            return true;
        }
    }
    false
}

/// Eine Day-Ahead-Zeile in Node-Form `{ts, day, eur_mwh, ct_kwh}`.
fn row(ts: i64, eur: f64, tz: &str) -> Value {
    json!({ "ts": ts, "day": local_date_of(ts, tz), "eur_mwh": jnum(eur), "ct_kwh": jnum(dvhub_types::js::round_fixed(eur / 10.0, 3)) })
}

/// Day-Ahead von LUOX (Port zum LUOX-Dienst, Node `ctx.luox.fetchDayAhead`).
#[async_trait]
pub trait LuoxDayAhead: Send + Sync {
    /// `[(ts, eurMwh)]`
    async fn fetch_day_ahead_rows(&self) -> TpResult<Vec<(i64, f64)>>;
}

/// Rückmeldungen nach außen (Node: EOS-Brücke anstoßen, Laufzeit-Schnappschuss, Gesundheit).
#[derive(Clone, Default)]
pub struct EpexHooks {
    /// Morgen ist zum ersten Mal da, oder ein gehaltener Tag (heute oder morgen) hat andere Preise als bisher (A-P14-29) (Node `eosForecastBridge.push()` + `requestEosReplanIfSparse('dayahead')`).
    pub tomorrow_arrived: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    /// Neuer Stand (Scheibe `epex` veröffentlichen).
    pub changed: Option<Arc<dyn Fn(&Value) + Send + Sync>>,
    /// Gesundheit: (Erfolg, Dauer ms) – Node `healthTracker.recordSample('epex', …)`.
    pub health: Option<Arc<dyn Fn(bool, i64) + Send + Sync>>,
}

/// `createEpexFetcher(ctx)`.
pub struct EpexFetcher {
    get_cfg: GetCfg,
    fetch: Arc<dyn Fetch>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    events: Option<EventLog>,
    store: Store,
    luox: Mutex<Option<Arc<dyn LuoxDayAhead>>>,
    hooks: EpexHooks,
    state: Mutex<Value>,
    last_luox_error: Mutex<Option<String>>,
    /// Zuletzt gemeldete unmögliche Preise je Quelle (nicht bei jedem Abruf dieselbe Meldung).
    last_impossible: Mutex<Map<String, Value>>,
    /// Zuletzt gemeldete verworfene unbestätigte Preise je Markttag (ebenso).
    last_unverified: Mutex<Vec<Value>>,
    /// Letzte Nachfrage bei der Ersatzquelle [ms] und Versatz dieser Box [min].
    supplement_at: Mutex<Option<i64>>,
    supplement_offset_min: std::sync::atomic::AtomicI64,
    inflight: tokio::sync::Mutex<()>,
}

/// Anfangszustand `state.epex` (server.js).
pub fn initial_state() -> Value {
    json!({ "ok": false, "date": null, "nextDate": null, "updatedAt": 0, "data": [], "error": null })
}

/// Zufälliger Versatz je Programmstart (Zufall aus dem Startwert der Standard-Hashtabellen).
fn random_offset_min() -> i64 {
    use std::hash::{BuildHasher, Hasher};
    let h = std::collections::hash_map::RandomState::new().build_hasher().finish();
    (h % SUPPLEMENT_SPREAD_MIN as u64) as i64
}

impl EpexFetcher {
    pub fn new(
        get_cfg: GetCfg,
        fetch: Arc<dyn Fetch>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        events: Option<EventLog>,
        store: Store,
        hooks: EpexHooks,
    ) -> Self {
        Self {
            get_cfg,
            fetch,
            now,
            events,
            store,
            luox: Mutex::new(None),
            hooks,
            state: Mutex::new(initial_state()),
            last_luox_error: Mutex::new(None),
            last_impossible: Mutex::new(Map::new()),
            last_unverified: Mutex::new(Vec::new()),
            supplement_at: Mutex::new(None),
            supplement_offset_min: std::sync::atomic::AtomicI64::new(random_offset_min()),
            inflight: tokio::sync::Mutex::new(()),
        }
    }

    pub fn set_luox(&self, luox: Arc<dyn LuoxDayAhead>) {
        *self.luox.lock().unwrap_or_else(PoisonError::into_inner) = Some(luox);
    }

    /// Versatz der Ersatzquelle festlegen (Tests).
    pub fn set_supplement_offset_min(&self, min: i64) {
        self.supplement_offset_min.store(min, std::sync::atomic::Ordering::SeqCst);
    }

    fn log(&self, event: &str, details: Value, sev: Severity) {
        if let Some(e) = &self.events {
            e.push(event, details, sev);
        }
    }

    /// `state.epex` (Kopie).
    pub fn state(&self) -> Value {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Für Tests/Rückweg: Stand setzen.
    pub fn set_state(&self, v: Value) {
        *self.state.lock().unwrap_or_else(PoisonError::into_inner) = v;
    }

    /// `follow`: Energy-Charts über Node-`fetch` (folgt), dvhub.online über `outboundFetch` (folgt nicht).
    async fn get_json(&self, url: &str, follow: bool) -> Result<Value, String> {
        let mut req = Request::get(url, FETCH_TIMEOUT_MS).header("accept", "application/json");
        if follow {
            req = req.follow();
        }
        let res = self.fetch.fetch(req).await.map_err(|e| match e {
            crate::fetch::FetchError::Timeout => "The operation was aborted due to timeout".to_string(),
            crate::fetch::FetchError::Network(m) => {
                if m.is_empty() {
                    "fetch failed".into()
                } else {
                    m
                }
            }
        })?;
        if !res.ok() {
            return Err(format!("HTTP {}", res.status));
        }
        serde_json::from_slice(&res.body).map_err(|e| e.to_string())
    }

    /// Preise außerhalb der Marktgrenzen verwerfen und melden (O3-6): Die Viertelstunde bleibt eine Lücke.
    fn drop_impossible(&self, source: &str, rows: Vec<Value>) -> Vec<Value> {
        let eur = |r: &Value| r.get("eur_mwh").and_then(Value::as_f64).unwrap_or(f64::NAN);
        let (ok, bad): (Vec<Value>, Vec<Value>) = rows.into_iter().partition(|r| dvhub_core::ports::is_day_ahead_price(eur(r)));
        let mut last = self.last_impossible.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(first) = bad.first() else {
            last.remove(source);
            return ok;
        };
        let details = json!({
            "source": source, "slots": bad.len(), "firstAt": first.get("ts").and_then(Value::as_i64).map(js::iso), "eurMwh": first["eur_mwh"],
            "minEurMwh": dvhub_core::ports::DAY_AHEAD_MIN_EUR_MWH, "maxEurMwh": dvhub_core::ports::DAY_AHEAD_MAX_EUR_MWH,
        });
        if last.get(source) != Some(&details) {
            self.log("epex_price_impossible", details.clone(), Severity::Warn);
            last.insert(source.to_string(), details);
        }
        ok
    }

    /// Unbestätigte Zeilen des Preisservers aussortieren und melden (A-P14-29). Für jeden Markttag dieselbe Regel: Unbestätigt füllt
    /// nur eine Lücke, frühestens ab [`UNVERIFIED_LEAD_MS`] vor Beginn des Tages. Es verdrängt keine bestätigten Preise eines
    /// vollständig gehaltenen Tages; ist der gehaltene Tag selbst unbestätigt, darf es ihn ersetzen.
    /// Dazu, ob deshalb der gehaltene *heutige* Tag bleibt: Dann ist eine leere Restantwort kein Ausfall.
    fn drop_unverified(&self, rows: Vec<Value>, window: (i64, i64), held: &Held) -> (Vec<Value>, bool) {
        let now = (self.now)();
        let ts = |r: &Value| r["ts"].as_i64().unwrap_or(i64::MIN);
        let mut by_day: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for r in rows {
            by_day.entry(local_date_of(ts(&r), MARKET_TZ)).or_default().push(r);
        }
        let today = local_date_of(now, MARKET_TZ);
        let (mut ok, mut dropped, mut keeps_today) = (Vec::new(), Vec::new(), false);
        for (day, rows) in by_day {
            let too_early = local_midnight(&day, MARKET_TZ).is_none_or(|(start, _)| now < start - UNVERIFIED_LEAD_MS);
            let (own, complete) = held.day(&day, window);
            let confirmed: BTreeSet<i64> = own.iter().filter(|r| !is_unverified(r)).map(ts).collect();
            let protects = complete && rows.iter().any(|r| is_unverified(r) && confirmed.contains(&ts(r)));
            let total = rows.len();
            let before = ok.len();
            ok.extend(rows.into_iter().filter(|r| !is_unverified(r) || !(too_early || protects && ts(r) < held.window.1)));
            let slots = total - (ok.len() - before);
            if slots > 0 {
                keeps_today |= protects && day == today;
                dropped.push(json!({ "date": day, "slots": slots }));
            }
        }
        let mut last = self.last_unverified.lock().unwrap_or_else(PoisonError::into_inner);
        for d in dropped.iter().filter(|d| !last.contains(d)) {
            self.log("epex_dayahead_unverified", d.clone(), Severity::Info);
        }
        *last = dropped;
        (ok, keeps_today)
    }

    /// `None` = keine Preise. Leer = alles unbestätigt, der gehaltene heutige Tag gilt weiter.
    async fn fetch_dvhub_api(&self, day: &str, day2: &str, bzn: &str, cfg: &Value) -> Result<Option<Vec<Value>>, String> {
        let tz = tz_of(cfg);
        let base = cfg
            .get("epex")
            .and_then(|e| e.get("priceApiUrl"))
            .filter(|v| truthy(Some(v)))
            .map_or_else(|| DEFAULT_PRICE_API.to_string(), |v| js::to_js_string(Some(v)));
        let url = format!("{base}/api/prices?start={day}&end={}&zone={}", add_days(day2, 1), js::encode_uri_component(bzn));
        let p = self.get_json(&url, false).await.map_err(|e| if e.starts_with("HTTP ") { format!("DVhub Price API {e}") } else { e })?;
        let Some(data) = p.get("data").and_then(Value::as_array).filter(|a| !a.is_empty()) else { return Ok(None) };
        let rows = data
            .iter()
            .filter_map(|e| {
                let ts = js::ts_of(e.get("ts"))?;
                let eur = price_number(e.get("price")?)?;
                let mut r = row(ts, eur, &tz);
                if is_unverified(e) {
                    r["verified"] = json!(false);
                }
                (r["day"] == day || r["day"] == day2).then_some(r)
            })
            .collect();
        let held = Held::of(&self.state(), bzn, &tz);
        let (rows, keeps_today) = self.drop_unverified(rows, day_window(day, day2, &tz).unwrap_or((0, 0)), &held);
        let rows = self.drop_impossible("dvhub", rows);
        Ok((!rows.is_empty() || keeps_today).then_some(rows))
    }

    async fn fetch_energy_charts(&self, day: &str, day2: &str, bzn: &str, cfg: &Value) -> Result<Vec<Value>, String> {
        let tz = tz_of(cfg);
        let url = format!("{ENERGY_CHARTS_PRICE_URL}?bzn={}&start={day}&end={day2}", js::encode_uri_component(bzn));
        let p = self.get_json(&url, true).await.map_err(|e| if e.starts_with("HTTP ") { format!("Energy Charts {e}") } else { e })?;
        let unix = p.get("unix_seconds").and_then(Value::as_array).cloned().unwrap_or_default();
        let prices = p.get("price").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        for (s, e) in unix.iter().zip(prices.iter()) {
            let (Some(sec), Some(eur)) = (price_number(s), price_number(e)) else { continue };
            let r = row((sec * 1000.0) as i64, eur, &tz);
            let d = r["day"].as_str().unwrap_or("");
            if d == day || d == day2 {
                out.push(r);
            }
        }
        Ok(self.drop_impossible("energy_charts", out))
    }

    async fn fetch_luox(&self, day: &str, day2: &str, cfg: &Value) -> TpResult<Option<Vec<Value>>> {
        let luox = self.luox.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let Some(luox) = luox else { return Ok(None) };
        let tz = tz_of(cfg);
        let rows = luox.fetch_day_ahead_rows().await?;
        let rows = rows
            .into_iter()
            .filter(|(_, eur)| eur.is_finite())
            .map(|(ts, eur)| row(ts, eur, &tz))
            .filter(|r| {
                let d = r["day"].as_str().unwrap_or("");
                d == day || d == day2
            })
            .collect();
        Ok(Some(self.drop_impossible("luox", rows)))
    }

    /// Tage, die dvhub.online nicht vollständig geliefert hat (und die auch nicht gehalten sind), von Energy-Charts holen
    /// (T6-1): ein fehlender Folgetag ab [`SUPPLEMENT_MINUTE`], ein lückenhafter heutiger Tag jederzeit, höchstens stündlich
    /// und je Box versetzt. Je Tag gilt eine Quelle ganz, nichts wird gemischt. Nur Day-Ahead.
    async fn supplement_missing_days(&self, day: &str, day2: &str, bzn: &str, cfg: &Value, rows: &mut Vec<Value>) -> Vec<String> {
        let (tz, now) = (tz_of(cfg), (self.now)());
        let offset = self.supplement_offset_min.load(std::sync::atomic::Ordering::SeqCst);
        // Fehlt etwas? Am Markttag gemessen, nicht am Ortstag (P3-7): Außerhalb von MEZ fehlt am Ortstag sonst immer eine Stunde.
        let minutes = local_minute_of_day(now, MARKET_TZ) - offset;
        let Some(window) = day_window(day, day2, &tz) else { return Vec::new() };
        let mday = local_date_of(now, MARKET_TZ);
        let mday2 = add_days(&mday, 1);
        let held = Held::of(&self.state(), bzn, &tz).rows;
        let missing: Vec<&str> = [(mday.as_str(), 0), (mday2.as_str(), SUPPLEMENT_MINUTE)]
            .into_iter()
            .filter(|(d, from)| minutes >= *from && ![&rows[..], &held].iter().any(|r| market_day(r, d, window).1))
            .map(|(d, _)| d)
            .collect();
        if missing.is_empty() {
            return Vec::new();
        }
        {
            let mut last = self.supplement_at.lock().unwrap_or_else(PoisonError::into_inner);
            // Auch nach einem Rückwärtssprung der Uhr wieder fragen.
            if last.is_some_and(|t| (0..SUPPLEMENT_SPACING_MS).contains(&(now - t))) {
                return Vec::new();
            }
            *last = Some(now);
        }
        let other = match self.fetch_energy_charts(day, day2, bzn, cfg).await {
            Ok(o) => o,
            Err(e) => {
                self.log("epex_supplement_err", json!({ "days": missing, "error": e }), Severity::Info);
                return Vec::new();
            }
        };
        let mut taken = Vec::new();
        for d in &missing {
            let (theirs, ours) = (market_day(&other, d, window).0, market_day(rows, d, window).0);
            if theirs.len() > ours.len() {
                rows.retain(|r| !ours.iter().any(|o| o["ts"] == r["ts"]));
                rows.extend(theirs);
                taken.push((*d).to_string());
            }
        }
        self.log("epex_supplement", json!({ "missing": missing, "taken": taken, "source": "energy_charts" }), Severity::Info);
        taken
    }

    /// `fetchEpexPublic(day, day2, bzn, priceSource)` → (Zeilen, Quelle, Tage aus Energy-Charts). Leere Zeilen heißen: Der
    /// gehaltene Stand gilt weiter. Liefert keine Quelle etwas, ist das ein Fehler.
    async fn fetch_public(
        &self,
        day: &str,
        day2: &str,
        bzn: &str,
        price_source: &str,
        cfg: &Value,
    ) -> Result<(Vec<Value>, &'static str, Vec<String>), String> {
        if price_source != "public" {
            match self.fetch_dvhub_api(day, day2, bzn, cfg).await {
                Ok(Some(mut d)) => {
                    let extra = self.supplement_missing_days(day, day2, bzn, cfg, &mut d).await;
                    return Ok((d, "dvhub", extra));
                }
                Ok(None) => {}
                Err(e) => self.log("epex_dvhub_api_fallback", json!({ "error": e }), Severity::Info),
            }
        }
        let rows = self.fetch_energy_charts(day, day2, bzn, cfg).await?;
        if rows.is_empty() {
            return Err("both price sources returned no slots".to_string());
        }
        Ok((rows, "energy_charts", Vec::new()))
    }

    /// Nimmt bei Preisquelle „luox“ die LUOX-Zeilen; ein Fehler fällt auf die öffentliche Quelle zurück (einmal je Meldung geloggt).
    async fn take_luox_rows(
        &self,
        day: &str,
        day2: &str,
        cfg: &Value,
        data: &mut Vec<Value>,
        active: &mut Option<String>,
        by_day: &mut Map<String, Value>,
    ) {
        match self.fetch_luox(day, day2, cfg).await {
            Ok(Some(rows)) if !rows.is_empty() => {
                for r in &rows {
                    by_day.insert(r["day"].as_str().unwrap_or("").to_string(), json!("luox"));
                }
                *data = rows;
                *active = Some("luox".into());
                *self.last_luox_error.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
            Ok(_) => *self.last_luox_error.lock().unwrap_or_else(PoisonError::into_inner) = None,
            Err(e) => {
                let mut last = self.last_luox_error.lock().unwrap_or_else(PoisonError::into_inner);
                if last.as_deref() != Some(e.message.as_str()) {
                    self.log("epex_luox_fallback", json!({ "code": e.code, "error": e.message }), Severity::Info);
                }
                *last = Some(e.message.clone());
            }
        }
    }

    /// Fehlende Tage (LUOX lieferte sie nicht): gehaltene Zeilen oder die öffentliche Quelle, je Tag die vollständigere.
    #[allow(clippy::too_many_arguments)]
    async fn fill_missing_days(
        &self,
        now: i64,
        tz: &str,
        held_state: &Value,
        bzn: &str,
        day: &str,
        day2: &str,
        cfg: &Value,
        data: &mut Vec<Value>,
        active: &mut Option<String>,
        by_day: &mut Map<String, Value>,
    ) {
        let minutes = local_minute_of_day(now, tz);
        let same_zone =
            held_state.get("bzn").filter(|v| truthy(Some(v))).map_or_else(|| "DE-LU".to_string(), |v| js::to_js_string(Some(v))) == bzn;
        let held: Vec<Value> =
            if same_zone { held_state.get("data").and_then(Value::as_array).cloned().unwrap_or_default() } else { Vec::new() };
        let held_by = held_state.get("sourceByDay").cloned().unwrap_or(Value::Null);
        let held_rows =
            |d: &str| -> Vec<Value> { held.iter().filter(|r| r.get("day").and_then(Value::as_str) == Some(d)).cloned().collect() };
        let missing: Vec<String> = [day.to_string(), day2.to_string()].into_iter().filter(|d| !by_day.contains_key(d)).collect();
        // Ein unbestätigter Tag ist nicht fertig: weiter nach der Bestätigung fragen (A-P14-29).
        let settled = |rows: &[Value], d: &str| day_complete(rows, d, tz) && !rows.iter().any(is_unverified);
        let need_public = missing.iter().any(|d| !settled(&held_rows(d), d) && (d == day || minutes >= DAY_AHEAD_MINUTE));
        let public = if need_public { self.fetch_public(day, day2, bzn, "dvhub", cfg).await.ok() } else { None };
        for d in &missing {
            let h = held_rows(d);
            let p: Vec<Value> = public
                .as_ref()
                .map(|(rows, _, _)| rows.iter().filter(|r| r.get("day").and_then(Value::as_str) == Some(d.as_str())).cloned().collect())
                .unwrap_or_default();
            let mut rows = h.clone();
            let mut src = held_by.get(d).filter(|v| truthy(Some(v))).map_or_else(|| "held".to_string(), |v| js::to_js_string(Some(v)));
            // Auch eine kürzere Antwort kann genau die bisher fehlenden Slots
            // enthalten. Die Auswahl und Ergänzung je Quelle erfolgt in fetch_epex_day.
            if !p.is_empty() && !settled(&h, d) {
                rows = p;
                src = public.as_ref().map_or("held", |(_, s, extra)| if extra.contains(d) { "energy_charts" } else { s }).to_string();
            }
            if !rows.is_empty() {
                data.extend(rows);
                by_day.insert(d.clone(), Value::from(src.clone()));
                if active.is_none() {
                    *active = Some(src);
                }
            }
        }
    }

    /// `fetchEpexDay()`.
    pub async fn fetch_epex_day(&self) {
        let _one = self.inflight.lock().await;
        let cfg = (self.get_cfg)();
        if !truthy(cfg.get("epex").and_then(|e| e.get("enabled"))) {
            return;
        }
        let tz = tz_of(&cfg);
        let now = (self.now)();
        let day = local_date_of(now, &tz);
        let day2 = add_days(&day, 1);
        let held_state = self.state();
        let bzn = bzn_of(&cfg);
        let held_days = Held::of(&held_state, &bzn, &tz);
        let held = held_days.rows.as_slice();
        let t0 = std::time::Instant::now();
        let price_source = cfg
            .get("epex")
            .and_then(|e| e.get("priceSource"))
            .filter(|v| truthy(Some(v)))
            .map_or_else(|| "dvhub".to_string(), |v| js::to_js_string(Some(v)));
        let result: Result<(Vec<Value>, Option<String>, Map<String, Value>), String> = async {
            let mut data: Vec<Value> = Vec::new();
            let mut active: Option<String> = None;
            let mut by_day: Map<String, Value> = Map::new();
            if price_source == "luox" && bzn == "DE-LU" {
                self.take_luox_rows(&day, &day2, &cfg, &mut data, &mut active, &mut by_day).await;
                self.fill_missing_days(now, &tz, &held_state, &bzn, &day, &day2, &cfg, &mut data, &mut active, &mut by_day).await;
            }
            if data.is_empty() {
                let (rows, src, extra) = self.fetch_public(&day, &day2, &bzn, &price_source, &cfg).await?;
                active = (!rows.is_empty()).then(|| src.to_string());
                for r in &rows {
                    let d = r["day"].as_str().unwrap_or("").to_string();
                    let src = if extra.contains(&d) { "energy_charts" } else { src };
                    by_day.insert(d, Value::from(src));
                }
                data = rows;
            }
            Ok((data, active, by_day))
        }
        .await;
        match result {
            Ok((data, active, mut by_day)) => {
                let mut merged = Vec::new();
                let mut samples = Vec::new();
                for d in [&day, &day2] {
                    let mut fresh = for_day(&data, d);
                    fresh.sort_by_key(|r| r["ts"].as_i64());
                    fresh.dedup_by_key(|r| r["ts"].as_i64());
                    let old = for_day(held, d);
                    // Keine Zeilen verschiedener Anbieter oder unterschiedlicher
                    // Auflösungen zu einem scheinbar vollständigen Tag mischen.
                    let previous_source = held_state["sourceByDay"].get(d);
                    let same_source = previous_source.is_some() && previous_source == by_day.get(d);
                    let complete = day_complete(&fresh, d, &tz);
                    let old_complete = day_complete(&old, d, &tz);
                    // Von zwei unvollständigen Reihen verschiedener Herkunft bleibt sonst die längere. Hat aber nur
                    // die neue den Preis, der jetzt gilt, gewinnt sie: ohne ihn fällt der Negativpreis-Schutz aus.
                    // Die Uhr nach dem Abruf lesen: er kann über eine Slotgrenze laufen.
                    let at = (self.now)();
                    let only_fresh_has_now = covers(&fresh, at) && !covers(&old, at);
                    if !complete && !old_complete && same_source && same_cadence(&old, &fresh) {
                        // Derselbe Anbieter darf Lücken ergänzen. Bei gleichem
                        // Zeitstempel gewinnt die aktuelle Antwort (stabile Sortierung).
                        fresh.extend(old);
                        fresh.sort_by_key(|r| r["ts"].as_i64());
                        fresh.dedup_by_key(|r| r["ts"].as_i64());
                    } else if !complete && (old_complete || (old.len() > fresh.len() && !only_fresh_has_now)) {
                        fresh = old;
                        by_day.insert(d.clone(), held_state["sourceByDay"].get(d).cloned().unwrap_or(json!("held")));
                    }
                    samples.extend(build_price_telemetry_samples(&fresh, "price_api", "forecast", interval_ms(&fresh) / 1000));
                    merged.extend(fresh);
                }
                let data = merged;
                // Eingetroffen oder geändert? Am Markttag gemessen: Westlich von MEZ ist der Ortstag morgen nie vollständig (F2-11).
                let window = day_window(&day, &day2, &tz).unwrap_or((0, 0));
                let (today, tomorrow) = {
                    let d = local_date_of(now, MARKET_TZ);
                    (d.clone(), add_days(&d, 1))
                };
                let arrived = !held_days.day(&tomorrow, window).1 && market_day(&data, &tomorrow, window).1;
                let changes: Vec<(&String, (usize, f64))> = [&today, &tomorrow]
                    .into_iter()
                    .filter_map(|d| {
                        let (old, complete) = held_days.day(d, window);
                        let new = market_day(&data, d, held_days.known(window)).0;
                        // Vergangenes ändert keinen Plan mehr.
                        complete.then(|| price_changes(&upcoming(&old, now), &upcoming(&new, now))).flatten().map(|c| (d, c))
                    })
                    .collect();
                let active = by_day.get(&day).and_then(Value::as_str).map(str::to_owned).or(active);
                let count = data.len();
                let new_state = json!({
                    "ok": true, "date": day, "nextDate": day2, "updatedAt": (self.now)(), "data": data, "error": null,
                    "activeSource": active, "sourceByDay": Value::Object(by_day), "bzn": bzn
                });
                self.set_state(new_state.clone());
                if let Some(store) = self.store.clone() {
                    let events = self.events.clone();
                    tokio::spawn(async move {
                        if let Err(e) = store.write_samples(samples).await
                            && let Some(ev) = events
                        {
                            ev.push("telemetry_write_error", json!({ "error": e.to_string() }), Severity::Warn);
                        }
                    });
                }
                self.log("epex_refresh_ok", json!({ "count": count, "priceSource": price_source, "activeSource": active }), Severity::Info);
                if arrived {
                    self.log("epex_dayahead_arrived", json!({ "date": tomorrow, "triggering": "eos_bridge_push" }), Severity::Info);
                }
                // Andere Preise für einen schon vollständigen Tag: sofort neu planen (A-P14-29).
                for (date, (slots, max_diff)) in &changes {
                    self.log(
                        "epex_dayahead_changed",
                        json!({ "date": date, "slots": slots, "maxDiffEurMwh": jnum(dvhub_types::js::round_fixed(*max_diff, 2)) }),
                        Severity::Info,
                    );
                }
                // Höchstens ein Anstoß je Abruf.
                if let Some(date) = arrived.then_some(&tomorrow).or(changes.first().map(|(d, _)| *d))
                    && let Some(f) = &self.hooks.tomorrow_arrived
                {
                    f(date);
                }
                if let Some(h) = &self.hooks.health {
                    h(true, t0.elapsed().as_millis() as i64);
                }
            }
            Err(e) => {
                {
                    let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                    s["ok"] = json!(false);
                    s["error"] = Value::from(e.clone());
                    // Die gehaltenen Preise gelten weiter, aber nur für dasselbe Preisgebiet.
                    if s.get("bzn").filter(|v| truthy(Some(v))).is_some_and(|v| js::to_js_string(Some(v)) != bzn) {
                        s["data"] = json!([]);
                    }
                    // updatedAt bleibt der letzte Erfolg.
                    s["lastAttemptAt"] = json!((self.now)());
                }
                self.log("epex_refresh_err", json!({ "error": e }), Severity::Info);
                if let Some(h) = &self.hooks.health {
                    h(false, t0.elapsed().as_millis() as i64);
                }
            }
        }
        if let Some(c) = &self.hooks.changed {
            // Mit der Uhr nach dem Abruf, wie die Auswahl der Reihe oben.
            c(&self.status_json((self.now)()));
        }
    }

    /// `epexNowNext()` zum Zeitpunkt `now_ms`.
    pub fn now_next(&self, now_ms: i64) -> Value {
        epex_now_next(&self.state(), now_ms)
    }

    /// `{ ...state.epex, summary: epexNowNext() }` für `/api/status`.
    pub fn status_json(&self, now_ms: i64) -> Value {
        let mut s = self.state();
        let summary = epex_now_next(&s, now_ms);
        if let Value::Object(m) = &mut s {
            m.insert("summary".into(), summary);
        }
        s
    }

    /// Scheibe `epex` neu veröffentlichen (Node rechnet `summary` bei jeder Anfrage; hier im Minutentakt).
    pub fn publish(&self) {
        if let Some(c) = &self.hooks.changed {
            c(&self.status_json((self.now)()));
        }
    }

    /// Takt: alle 15 min prüfen, ob ein Abruf fällig ist.
    pub async fn tick(&self) {
        let cfg = (self.get_cfg)();
        let st = self.state();
        if epex_refresh_due(Some(&st), &cfg, (self.now)()) {
            self.fetch_epex_day().await;
        }
    }
}

/// `epexNowNext()` (rein): `null` ohne Preiszeilen. Nach einem gescheiterten Abruf gelten die gehaltenen Zeilen weiter.
pub fn epex_now_next(rec: &Value, now_ms: i64) -> Value {
    let data = rec.get("data").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    if data.is_empty() {
        return Value::Null;
    }
    let now = now_ms as f64;
    // Aktuell ist eine Zeile bis zum nächsten Beginn, höchstens 1 h ab ihrem Beginn. Eine kurze Lücke in der Reihe
    // überbrückt der letzte Wert weiter (Befund V-PREIS1, wie Node), ein Preis aus einem älteren Zeitraum (gestern,
    // Ende der Daten) oder vor der ersten Zeile ist unbekannt: ohne Preis kein Schutz (Christin 29.11./16.12.2026).
    // Node nahm immer die letzte Zeile ≤ jetzt bzw. die erste Zeile.
    let ts = |r: &Value| js::number(r.get("ts"));
    let current = dvhub_core::ports::market::market_row_at(rec, now_ms).unwrap_or(&Value::Null);
    let next = data.iter().find(|r| ts(r) > now).unwrap_or(&Value::Null);
    // Nach einem gescheiterten Abruf nennen `date`/`nextDate` die Tage des letzten Erfolgs. Heute ist dann der Tag der geltenden Zeile.
    let (day, next_day) = if rec.get("ok") == Some(&Value::Bool(false)) {
        let day = current.get("day");
        (day, day.and_then(|d| data.iter().filter_map(|r| r.get("day")).find(|x| x.as_str() > d.as_str())))
    } else {
        (rec.get("date"), rec.get("nextDate"))
    };
    let day_rows = |d: Option<&Value>| -> Vec<&Value> { data.iter().filter(|r| d.is_some() && r.get("day") == d).collect() };
    let (today, tomorrow) = (day_rows(day), day_rows(next_day));
    let eur = |r: &&Value| js::number(r.get("eur_mwh"));
    let min = |v: &[&Value]| {
        if v.is_empty() { Value::Null } else { jnum(v.iter().map(eur).fold(f64::INFINITY, |a, b| if b < a || b.is_nan() { b } else { a })) }
    };
    let max = |v: &[&Value]| {
        if v.is_empty() {
            Value::Null
        } else {
            jnum(v.iter().map(eur).fold(f64::NEG_INFINITY, |a, b| if b > a || b.is_nan() { b } else { a }))
        }
    };
    json!({
        "current": current,
        "next": next,
        "hasFutureNegative": today.iter().any(|r| js::number(r.get("ts")) > now && eur(r) < 0.0),
        "today": day.cloned().unwrap_or(Value::Null),
        "tomorrow": next_day.cloned().unwrap_or(Value::Null),
        "todayMin": min(&today),
        "todayMax": max(&today),
        "tomorrowNegative": tomorrow.iter().any(|r| eur(r) < 0.0),
        "tomorrowMin": min(&tomorrow),
        "tomorrowMax": max(&tomorrow),
    })
}

/// Preise je Viertelstunde für den Port `PriceSource` (Ende = nächster Beginn bzw. Takt).
pub fn price_slots(rec: &Value, from_ms: i64, to_ms: i64) -> Vec<dvhub_core::ports::PriceSlot> {
    let data = rec.get("data").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let src = rec.get("activeSource").and_then(Value::as_str).unwrap_or("dvhub").to_string();
    let by_day = rec.get("sourceByDay");
    let mut rows = BTreeMap::new();
    let mut steps = BTreeMap::new();
    for row in data {
        let Some(ct) = row.get("ct_kwh").and_then(price_number) else { continue };
        let Some(ts) = row.get("ts").and_then(price_number) else { continue };
        let day = row["day"].as_str().unwrap_or("");
        steps.entry(day).or_insert_with(|| if day.is_empty() { interval_ms(data) } else { interval_ms(&for_day(data, day)) });
        rows.insert(ts as i64, (ct, day));
    }
    let mut out = Vec::new();
    let mut iter = rows.into_iter().peekable();
    while let Some((ts, (ct, day))) = iter.next() {
        let step = steps.get(day).copied().unwrap_or(900_000);
        let end = iter.peek().map_or(ts.saturating_add(step), |(n, _)| (*n).min(ts.saturating_add(step)));
        if end <= from_ms || ts >= to_ms {
            continue;
        }
        let source = by_day.and_then(|m| m.get(day)).and_then(Value::as_str).map_or_else(|| src.clone(), String::from);
        out.push(dvhub_core::ports::PriceSlot { ts_ms: ts, end_ts_ms: end, ct_kwh: ct, source, estimated: false });
    }
    out
}
