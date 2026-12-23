//! Bezugspreis vom Stromanbieter abholen (Node `services/tariff-provider/index.js` @84694cce).
//!
//! Tibber, LichtBlick und LUOX liefern den Preis des eigenen Vertrags. Takt: beim Start, danach stündlich; fehlt
//! morgen, ab der Veröffentlichung alle 15 min. Nach Fehlern länger warten (5 → 60 min), abgelehnte Zugangsdaten
//! sperren den Abruf 6 h. Ablage: Reihe `tariff_import_ct_kwh` (scope `tariff`, source = Anbieter), nur neue oder
//! geänderte Preise; beim Start zurück in den Speicher ([`ProviderStore`]).

use crate::common::{TariffProviderError, TpResult, add_days_to_date, local_date_of, local_midnight, local_minute_of_day};
use crate::js::{self, jnum, truthy};
use crate::price_outlook::GetCfg;
use crate::price_stats::{clamp_stats_days, compute_provider_price_stats, pair_provider_with_market};
use crate::price_store::{ProviderStore, fit_provider_estimate};
use crate::provider_pricing::provider_mode_in_use;
use crate::store::Store;
use crate::tibber_client::ProviderPrices;
use async_trait::async_trait;
use dvhub_core::{EventLog, Severity};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub const SERIES_KEY: &str = "tariff_import_ct_kwh";
pub const SERIES_SCOPE: &str = "tariff";
pub const TICK_MS: u64 = 60_000;
const REFRESH_MS: i64 = 60 * 60 * 1000;
const TOMORROW_RETRY_MS: i64 = 15 * 60 * 1000;
const AUTH_BLOCK_MS: i64 = 6 * 60 * 60 * 1000;
const ESTIMATE_LOOKBACK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const PERSISTED_KEEP_MS: i64 = 3 * DAY_MS;
const DB_WAIT_MS: u64 = 10_000;
const TEST_MIN_GAP_MS: i64 = 10_000;
const TIME_ZONE: &str = "Europe/Berlin";
const MASK: &str = "***";

/// `PUBLISH_MINUTE`: ab wann die Preise für morgen da sein sollten (Ortszeit).
pub fn publish_minute(name: &str) -> i64 {
    match name {
        "tibber" | "luox" => 13 * 60 + 5,
        "lichtblick" => 15 * 60 + 20,
        _ => 15 * 60,
    }
}

/// `PROVIDER_LABELS`.
pub fn provider_label(name: &str) -> Option<&'static str> {
    match name {
        "tibber" => Some("Tibber"),
        "lichtblick" => Some("LichtBlick"),
        "luox" => Some("LUOX"),
        _ => None,
    }
}

fn s_at<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |acc, k| acc.get(*k))
}

fn str_at(v: &Value, path: &[&str]) -> String {
    s_at(v, path).filter(|x| truthy(Some(x))).map(|x| js::to_js_string(Some(x))).unwrap_or_default()
}

fn undef_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

fn name_of(s: &Value) -> String {
    str_at(s, &["name"])
}

/// `contractIdentity(settings)`.
pub fn contract_identity(s: &Value) -> String {
    let name = name_of(s);
    let v = match name.as_str() {
        "luox" => json!([name, str_at(s, &["luox", "email"]).to_lowercase(), str_at(s, &["luox", "consumerContractId"])]),
        "tibber" => json!([name, str_at(s, &["tibber", "homeId"])]),
        _ => json!([
            name,
            str_at(s, &["lichtblick", "email"]).to_lowercase(),
            s_at(s, &["lichtblick", "contractId"]).cloned().unwrap_or(Value::Null)
        ]),
    };
    js::stringify(&v)
}

/// `credentialFingerprint(settings)`.
pub fn credential_fingerprint(s: &Value) -> String {
    let name = name_of(s);
    let parts = match name.as_str() {
        "luox" => json!([
            name,
            undef_null(s_at(s, &["luox", "email"])),
            undef_null(s_at(s, &["luox", "password"])),
            undef_null(s_at(s, &["luox", "consumerContractId"])),
            undef_null(s.get("priceBasis")),
            s_at(s, &["luox", "endCustomerPrice", "enabled"]) == Some(&Value::Bool(true))
        ]),
        "tibber" => json!([name, undef_null(s_at(s, &["tibber", "token"])), undef_null(s_at(s, &["tibber", "homeId"]))]),
        _ => json!([
            name,
            undef_null(s_at(s, &["lichtblick", "email"])),
            undef_null(s_at(s, &["lichtblick", "password"])),
            undef_null(s_at(s, &["lichtblick", "contractId"]))
        ]),
    };
    hex::encode(Sha256::digest(js::stringify(&parts).as_bytes()))[..16].to_string()
}

/// `providerCredentialsComplete(settings)`.
pub fn provider_credentials_complete(s: &Value) -> bool {
    match s.get("name").and_then(Value::as_str) {
        Some("tibber") => truthy(s_at(s, &["tibber", "token"])),
        Some("lichtblick") => truthy(s_at(s, &["lichtblick", "email"])) && truthy(s_at(s, &["lichtblick", "password"])),
        Some("luox") => truthy(s_at(s, &["luox", "email"])) && truthy(s_at(s, &["luox", "password"])),
        _ => false,
    }
}

/// Eingaben für [`fetch_due`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DueInput {
    pub now_ms: i64,
    pub last_attempt_ms: i64,
    pub last_success_ms: i64,
    pub failures: u32,
    pub auth_blocked_until_ms: i64,
    pub has_tomorrow: bool,
    pub minute_of_day: i64,
    pub publish_minute: i64,
}

/// `fetchDue(s)`.
pub fn fetch_due(s: &DueInput) -> bool {
    if s.auth_blocked_until_ms != 0 && s.now_ms < s.auth_blocked_until_ms {
        return false;
    }
    if s.failures > 0 {
        let wait_min = 60f64.min(5.0 * 2f64.powi(s.failures as i32 - 1));
        return (s.now_ms - s.last_attempt_ms) as f64 >= wait_min * 60_000.0;
    }
    if s.last_success_ms == 0 {
        return true;
    }
    if s.now_ms - s.last_success_ms >= REFRESH_MS {
        return true;
    }
    !s.has_tomorrow && s.minute_of_day >= s.publish_minute && s.now_ms - s.last_attempt_ms >= TOMORROW_RETRY_MS
}

/// `mergeTestSettings(saved, input)`: `'***'` oder leer = gespeichert.
pub fn merge_test_settings(saved: &Value, input: &Value) -> Value {
    let pick = |v: Option<&Value>, fb: Option<&Value>| -> Value {
        match v {
            None | Some(Value::Null) => fb.filter(|x| !x.is_null()).cloned().unwrap_or(json!("")),
            Some(Value::String(s)) if s.is_empty() || s == MASK => fb.filter(|x| !x.is_null()).cloned().unwrap_or(json!("")),
            Some(x) => x.clone(),
        }
    };
    let first_truthy = |a: Option<&Value>, b: Option<&Value>, d: &str| -> Value {
        if truthy(a) {
            a.cloned().unwrap_or(Value::Null)
        } else if truthy(b) {
            b.cloned().unwrap_or(Value::Null)
        } else {
            json!(d)
        }
    };
    let nn = |v: Option<&Value>| v.filter(|x| !x.is_null()).cloned();
    json!({
        "name": first_truthy(input.get("name"), saved.get("name"), ""),
        "priceBasis": first_truthy(input.get("priceBasis"), saved.get("priceBasis"), "gross_total"),
        "tibber": {
            "token": pick(s_at(input, &["tibber", "token"]), s_at(saved, &["tibber", "token"])),
            "homeId": pick(s_at(input, &["tibber", "homeId"]), s_at(saved, &["tibber", "homeId"])),
        },
        "lichtblick": {
            "email": pick(s_at(input, &["lichtblick", "email"]), s_at(saved, &["lichtblick", "email"])),
            "password": pick(s_at(input, &["lichtblick", "password"]), s_at(saved, &["lichtblick", "password"])),
            "contractId": nn(s_at(input, &["lichtblick", "contractId"])).or_else(|| nn(s_at(saved, &["lichtblick", "contractId"]))).unwrap_or(Value::Null),
        },
        "luox": saved.get("luox").filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| json!({})),
    })
}

fn empty_prices_message(name: &str, account: &Value) -> String {
    let label = provider_label(name).map_or_else(|| name.to_string(), String::from);
    match account.get("status").filter(|s| truthy(Some(s))) {
        Some(st) if st.as_str() != Some("running") => {
            format!("{label} liefert keine Preise (Vertragsstatus: {}).", js::to_js_string(Some(st)))
        }
        _ => format!("{label} liefert noch keine Preise (vor dem Lieferbeginn normal)."),
    }
}

/// `summarizeSlots(slots, nowMs)`.
pub fn summarize_slots(p: &ProviderPrices, now_ms: i64) -> Value {
    let today = local_date_of(now_ms, TIME_ZONE);
    let tomorrow = add_days_to_date(&today, 1).unwrap_or_default();
    let count = |d: &str| p.slots.iter().filter(|s| local_date_of(s.ts, TIME_ZONE) == d).count();
    let values: Vec<f64> = p.slots.iter().map(|s| s.ct_kwh).collect();
    let current = p.slots.iter().find(|s| s.ts <= now_ms && now_ms < s.ts + s.duration_ms);
    let first = p.slots.first();
    let last = p.slots.last();
    json!({
        "todaySlots": count(&today),
        "tomorrowSlots": count(&tomorrow),
        "resolutionMinutes": first.map_or(Value::Null, |s| json!(dvhub_types::js::math_round(s.duration_ms as f64 / 60000.0) as i64)),
        "minCtKwh": if values.is_empty() { Value::Null } else { jnum(values.iter().copied().fold(f64::INFINITY, f64::min)) },
        "maxCtKwh": if values.is_empty() { Value::Null } else { jnum(values.iter().copied().fold(f64::NEG_INFINITY, f64::max)) },
        "currentCtKwh": current.map_or(Value::Null, |s| jnum(s.ct_kwh)),
        "firstSlot": first.map_or(Value::Null, |s| json!(js::iso(s.ts))),
        "lastSlotEnd": last.map_or(Value::Null, |s| json!(js::iso(s.ts + s.duration_ms))),
    })
}

/// Abruf je Anbieter (Node `clients`): `settings` wie `settings()` (bei LUOX mit `luox`-Block).
#[async_trait]
pub trait ProviderClients: Send + Sync {
    async fn fetch(&self, name: &str, settings: &Value, use_cache: bool) -> TpResult<ProviderPrices>;
}

/// Rückmeldung: morgen ist da (Node EOS-Brücke anstoßen).
pub type TomorrowHook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct St {
    provider: Option<String>,
    active: bool,
    configured: bool,
    running: bool,
    ok: Option<bool>,
    error: Option<String>,
    error_code: Option<String>,
    last_attempt_at: Option<String>,
    last_success_at: Option<String>,
    auth_blocked_until: Option<String>,
    account: Value,
    summary: Value,
    stored_from_db: usize,
    db_loaded: bool,
    last_attempt_ms: i64,
    last_success_ms: i64,
    failures: u32,
    auth_blocked_until_ms: i64,
    fingerprint: Option<String>,
    identity: Option<String>,
    last_test_ms: i64,
    last_result: Option<Value>,
    load_timeout_logged: bool,
}

/// `createTariffProviderService(ctx, deps)`.
pub struct TariffProviderService {
    get_cfg: GetCfg,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    events: Option<EventLog>,
    store: Store,
    prices: Arc<ProviderStore>,
    clients: Arc<dyn ProviderClients>,
    /// `state.epex.data` (für die Schätzgerade).
    epex_data: Arc<dyn Fn() -> Value + Send + Sync>,
    tomorrow_hook: Option<TomorrowHook>,
    db_wait: Duration,
    st: Mutex<St>,
    persisted: Mutex<HashMap<(String, i64), f64>>,
    inflight: tokio::sync::Mutex<()>,
    db_loading: tokio::sync::Mutex<()>,
    /// Die laufende Datenbankabfrage (eigene Aufgabe): ein Aufrufer, der nur begrenzt wartet, bricht sie nicht ab
    /// (Node `index.js:260–311,346–350,531–545`: nur das Warten ist begrenzt, die Abfrage läuft zu Ende).
    db_query: Mutex<Option<tokio::sync::watch::Receiver<Option<Result<Vec<Value>, String>>>>>,
}

impl TariffProviderService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        get_cfg: GetCfg,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        events: Option<EventLog>,
        store: Store,
        prices: Arc<ProviderStore>,
        clients: Arc<dyn ProviderClients>,
        epex_data: Arc<dyn Fn() -> Value + Send + Sync>,
        tomorrow_hook: Option<TomorrowHook>,
    ) -> Self {
        Self {
            get_cfg,
            now,
            events,
            store,
            prices,
            clients,
            epex_data,
            tomorrow_hook,
            db_wait: Duration::from_millis(DB_WAIT_MS),
            st: Mutex::new(St { account: Value::Null, summary: Value::Null, ..St::default() }),
            persisted: Mutex::new(HashMap::new()),
            inflight: tokio::sync::Mutex::new(()),
            db_loading: tokio::sync::Mutex::new(()),
            db_query: Mutex::new(None),
        }
    }

    /// Alle gespeicherten Anbieterpreise; die Abfrage läuft als eigene Aufgabe weiter, auch wenn der Aufrufer nicht mehr wartet.
    async fn stored_rows(&self, store: Arc<dyn dvhub_core::ports::PriceStore>) -> Result<Vec<Value>, String> {
        let mut rx = {
            let mut g = self.db_query.lock().unwrap_or_else(PoisonError::into_inner);
            match g.as_ref() {
                Some(rx) => rx.clone(),
                None => {
                    let (tx, rx) = tokio::sync::watch::channel(None);
                    tokio::spawn(async move {
                        let r = store.list_series_samples(SERIES_KEY, Some(SERIES_SCOPE), None, None).await.map_err(|e| e.to_string());
                        let _ = tx.send(Some(r));
                    });
                    *g = Some(rx.clone());
                    rx
                }
            }
        };
        loop {
            if let Some(r) = rx.borrow_and_update().clone() {
                *self.db_query.lock().unwrap_or_else(PoisonError::into_inner) = None;
                return r;
            }
            if rx.changed().await.is_err() {
                *self.db_query.lock().unwrap_or_else(PoisonError::into_inner) = None;
                return Err("Abfrage abgebrochen".into());
            }
        }
    }

    /// Tests: kürzere Wartezeit auf die Datenbank.
    pub fn with_db_wait(mut self, d: Duration) -> Self {
        self.db_wait = d;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, event: &str, details: Value, sev: Severity) {
        if let Some(e) = &self.events {
            e.push(event, details, sev);
        }
    }

    /// `settings()`: `userEnergyPricing.provider`, bei LUOX mit dem `luox`-Block.
    pub fn settings(&self) -> Value {
        let cfg = (self.get_cfg)();
        let mut p = s_at(&cfg, &["userEnergyPricing", "provider"]).filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| json!({}));
        if p.get("name").and_then(Value::as_str) == Some("luox")
            && let Value::Object(m) = &mut p
        {
            m.insert("luox".into(), cfg.get("luox").filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| json!({})));
        }
        p
    }

    fn sync_config_state(&self) -> Value {
        let cfg = (self.get_cfg)();
        let s = self.settings();
        let id = contract_identity(&s);
        let now = (self.now)();
        let mut st = self.lock();
        if st.identity.as_ref().is_some_and(|old| *old != id) {
            let dropped = self.prices.drop_from(now - now.rem_euclid(3_600_000) + 3_600_000);
            self.log(
                "tariff_provider_contract_changed",
                json!({ "provider": s.get("name").filter(|n| truthy(Some(n))).cloned().unwrap_or(Value::Null), "dropped": dropped }),
                Severity::Info,
            );
        }
        st.identity = Some(id);
        let fp = credential_fingerprint(&s);
        let name = Some(name_of(&s)).filter(|n| !n.is_empty());
        if st.fingerprint.as_deref() != Some(fp.as_str()) {
            st.fingerprint = Some(fp);
            st.failures = 0;
            st.auth_blocked_until_ms = 0;
            st.auth_blocked_until = None;
            st.last_success_ms = 0;
            if st.provider != name {
                st.account = Value::Null;
                st.summary = Value::Null;
            }
        }
        st.provider = name;
        st.configured = provider_credentials_complete(&s);
        let today = json!(local_date_of(now, TIME_ZONE));
        st.active = st.configured && provider_mode_in_use(cfg.get("userEnergyPricing").unwrap_or(&json!({})), Some(&today));
        s
    }

    fn has_tomorrow(&self, now_ms: i64) -> bool {
        let tomorrow = add_days_to_date(&local_date_of(now_ms, TIME_ZONE), 1).unwrap_or_default();
        let Some((start, _)) = local_midnight(&tomorrow, TIME_ZONE) else { return false };
        !self.prices.slots_between(start, start + 23 * 3_600_000).is_empty()
    }

    /// `loadFromDb()`: gespeicherte Preise in den Speicher (einmal; der eingestellte Anbieter gewinnt).
    pub async fn load_from_db(&self) {
        let Some(store) = self.store.clone() else { return };
        if self.lock().db_loaded {
            return;
        }
        let _one = self.db_loading.lock().await;
        if self.lock().db_loaded {
            return;
        }
        match self.stored_rows(store).await {
            Ok(rows) => {
                let keep_from = (self.now)() - PERSISTED_KEEP_MS;
                let mut by_source: BTreeMap<String, Vec<Value>> = BTreeMap::new();
                {
                    let mut p = self.persisted.lock().unwrap_or_else(PoisonError::into_inner);
                    for r in &rows {
                        let src = js::to_js_string(r.get("source"));
                        let res = js::number(r.get("resolutionSeconds"));
                        let res = if truthy(r.get("resolutionSeconds")) && !res.is_nan() { res } else { 900.0 };
                        by_source.entry(src.clone()).or_default().push(json!({ "ts": r.get("ts").cloned().unwrap_or(Value::Null), "ctKwh": r.get("value").cloned().unwrap_or(Value::Null), "durationMs": jnum(res * 1000.0) }));
                        if let Some(ts) = js::ts_of(r.get("ts"))
                            && ts >= keep_from
                        {
                            p.insert((src, ts), js::number(r.get("value")));
                        }
                    }
                }
                let current = name_of(&self.settings());
                let in_memory: std::collections::HashSet<i64> =
                    self.prices.slots_between(i64::MIN, i64::MAX).into_iter().map(|(t, _)| t).collect();
                let mut order: Vec<(String, Vec<Value>)> = by_source.into_iter().collect();
                order.sort_by_key(|(s, _)| *s == current);
                let mut n = 0;
                for (src, list) in order {
                    let fresh: Vec<Value> =
                        list.into_iter().filter(|x| js::ts_of(x.get("ts")).is_none_or(|t| !in_memory.contains(&t))).collect();
                    n += self.prices.put_slots(&src, &fresh);
                }
                {
                    let mut st = self.lock();
                    st.stored_from_db = n;
                    st.db_loaded = true;
                }
                self.refresh_estimate().await;
            }
            Err(e) => self.log("tariff_provider_db_load_error", json!({ "error": e }), Severity::Warn),
        }
    }

    /// Sind die gespeicherten Preise im Speicher? Ohne Preis-Ablage gibt es nichts zu laden.
    pub fn stored_prices_loaded(&self) -> bool {
        self.store.is_none() || self.lock().db_loaded
    }

    async fn load_from_db_bounded(&self) {
        if self.store.is_none() || self.lock().db_loaded {
            return;
        }
        if tokio::time::timeout(self.db_wait, self.load_from_db()).await.is_err() {
            let mut st = self.lock();
            if !st.db_loaded && !st.load_timeout_logged {
                st.load_timeout_logged = true;
                drop(st);
                self.log("tariff_provider_db_load_timeout", json!({ "waitedMs": self.db_wait.as_millis() as u64 }), Severity::Warn);
            }
        }
    }

    /// Ausgleichsgerade Anbieterpreis ↔ Börsenpreis der letzten 7 Tage.
    async fn refresh_estimate(&self) {
        let now = (self.now)();
        let mut market: BTreeMap<i64, f64> = BTreeMap::new();
        if let Some(store) = &self.store
            && let Ok(rows) = store.list_price_slots(&js::iso(now - ESTIMATE_LOOKBACK_MS), &js::iso(now + 2 * DAY_MS), 900).await
        {
            for r in rows {
                let ct = js::number(r.get("priceCtKwh"));
                if let Some(ts) = js::ts_of(r.get("ts"))
                    && ct.is_finite()
                    && !js::nullish_or_empty(r.get("priceCtKwh"))
                {
                    market.insert(ts, ct);
                }
            }
        }
        if let Value::Array(a) = (self.epex_data)() {
            for r in a {
                let (ts, ct) = (js::number(r.get("ts")), js::number(r.get("ct_kwh")));
                if ts.is_finite() && ct.is_finite() {
                    market.insert(ts as i64, ct);
                }
            }
        }
        let pairs: Vec<(f64, f64)> = market
            .iter()
            .filter(|(ts, _)| **ts >= now - ESTIMATE_LOOKBACK_MS)
            .filter_map(|(ts, m)| self.prices.slot_at_ms(*ts).map(|s| (*m, s.ct_kwh)))
            .collect();
        match fit_provider_estimate(&pairs) {
            Some((slope, intercept, n)) => {
                let provider = Some(name_of(&self.settings())).filter(|x| !x.is_empty());
                self.prices.set_estimate(Some(&json!({ "slope": slope, "intercept": intercept, "n": n, "provider": provider })));
            }
            None => {
                let keep = self.prices.estimate().map(|e| e.raw);
                self.prices.set_estimate(keep.as_ref());
            }
        }
    }

    /// Nur neue oder geänderte Preise schreiben; gemerkt wird erst nach dem Schreiben.
    async fn write_samples(&self, provider: &str, p: &ProviderPrices, price_basis: &str) {
        let Some(store) = self.store.clone() else { return };
        if p.slots.is_empty() || !self.lock().db_loaded {
            return;
        }
        let now = (self.now)();
        let fetched_at = js::iso(now);
        let rows: Vec<Value> = {
            let mut persisted = self.persisted.lock().unwrap_or_else(PoisonError::into_inner);
            persisted.retain(|(_, ts), _| *ts >= now - PERSISTED_KEEP_MS);
            p.slots
                .iter()
                .filter_map(|s| {
                    let before = persisted.get(&(provider.to_string(), s.ts)).copied();
                    if before == Some(s.ct_kwh) {
                        return None;
                    }
                    let mut meta = Map::new();
                    meta.insert("fetchedAt".into(), json!(fetched_at));
                    meta.insert("priceBasis".into(), json!(price_basis));
                    if let Some(b) = before {
                        meta.insert("previousCtKwh".into(), jnum(b));
                    }
                    Some(json!({
                        "seriesKey": SERIES_KEY, "scope": SERIES_SCOPE, "source": provider, "quality": "raw", "ts": js::iso(s.ts),
                        "resolutionSeconds": dvhub_types::js::math_round(s.duration_ms as f64 / 1000.0) as i64,
                        "value": jnum(s.ct_kwh), "unit": "ct/kWh", "meta": Value::Object(meta)
                    }))
                })
                .collect()
        };
        if rows.is_empty() {
            return;
        }
        let written: Vec<(i64, f64)> = rows.iter().filter_map(|r| Some((js::ts_of(r.get("ts"))?, js::number(r.get("value"))))).collect();
        match tokio::time::timeout(self.db_wait, store.write_samples(rows)).await {
            Ok(Ok(())) => {
                let mut persisted = self.persisted.lock().unwrap_or_else(PoisonError::into_inner);
                for (ts, v) in written {
                    persisted.insert((provider.to_string(), ts), v);
                }
            }
            Ok(Err(e)) => self.log("telemetry_write_error", json!({ "error": e.to_string() }), Severity::Warn),
            Err(_) => {}
        }
    }

    async fn run_fetch(&self, s: &Value, reason: &str) -> Value {
        let now = (self.now)();
        {
            let mut st = self.lock();
            st.last_attempt_ms = now;
            st.last_attempt_at = Some(js::iso(now));
            st.running = true;
        }
        let had_tomorrow = self.has_tomorrow(now);
        let name = name_of(s);
        self.load_from_db_bounded().await;
        let r = self.clients.fetch(&name, s, true).await;
        let out = match r {
            Ok(result) => {
                let slots_json: Vec<Value> = result.slots.iter().map(|x| x.to_json()).collect();
                self.prices.put_slots(&name, &slots_json);
                let basis = if s.get("priceBasis").and_then(Value::as_str) == Some("net_energy") { "net_energy" } else { "gross_total" };
                self.write_samples(&name, &result, basis).await;
                let summary = summarize_slots(&result, now);
                let n = result.slots.len();
                {
                    let mut st = self.lock();
                    st.failures = 0;
                    st.last_success_ms = (self.now)();
                    st.last_success_at = Some(js::iso(st.last_success_ms));
                    st.ok = Some(true);
                    st.account = if truthy(Some(&result.account)) { result.account.clone() } else { Value::Null };
                    st.summary = summary.clone();
                    st.error = (n == 0).then(|| empty_prices_message(&name, &result.account));
                    st.error_code = (n == 0).then(|| "no_prices".to_string());
                }
                let _ = tokio::time::timeout(self.db_wait, self.refresh_estimate()).await;
                self.log(
                    "tariff_provider_ok",
                    json!({ "provider": name, "reason": reason, "slots": n, "tomorrow": summary["tomorrowSlots"] }),
                    Severity::Info,
                );
                if !had_tomorrow && self.has_tomorrow((self.now)()) {
                    self.log(
                        "tariff_provider_tomorrow_arrived",
                        json!({ "provider": name, "triggering": "eos_bridge_push" }),
                        Severity::Info,
                    );
                    if let Some(h) = &self.tomorrow_hook {
                        h("tariff");
                    }
                }
                json!({ "ok": true, "slots": n })
            }
            Err(e) => {
                let mut st = self.lock();
                st.failures += 1;
                st.ok = Some(false);
                st.error_code = Some(if e.code.is_empty() { "error".into() } else { e.code.clone() });
                st.error = Some(e.message.clone());
                if e.code == "auth" {
                    st.auth_blocked_until_ms = (self.now)() + AUTH_BLOCK_MS;
                    st.auth_blocked_until = Some(js::iso(st.auth_blocked_until_ms));
                }
                let (code, failures) = (st.error_code.clone(), st.failures);
                drop(st);
                self.log(
                    "tariff_provider_error",
                    json!({ "provider": name, "reason": reason, "code": code, "error": e.message, "failures": failures }),
                    Severity::Warn,
                );
                json!({ "ok": false, "code": code, "error": e.message })
            }
        };
        let mut st = self.lock();
        st.running = false;
        st.last_result = Some(out.clone());
        out
    }

    /// Takt (Node `tick()`).
    pub async fn tick(&self) {
        self.load_from_db_bounded().await;
        let s = self.sync_config_state();
        if !self.lock().active {
            return;
        }
        let Ok(_one) = self.inflight.try_lock() else { return };
        let now = (self.now)();
        let d = {
            let st = self.lock();
            DueInput {
                now_ms: now,
                last_attempt_ms: st.last_attempt_ms,
                last_success_ms: st.last_success_ms,
                failures: st.failures,
                auth_blocked_until_ms: st.auth_blocked_until_ms,
                has_tomorrow: self.has_tomorrow(now),
                minute_of_day: local_minute_of_day(now, TIME_ZONE),
                publish_minute: publish_minute(&name_of(&s)),
            }
        };
        if fetch_due(&d) {
            self.run_fetch(&s, "schedule").await;
        }
    }

    /// Sofort abrufen (Knopf); eine Sperre nach abgelehnten Zugangsdaten gilt auch hier.
    pub async fn refresh(&self, reason: &str) -> Value {
        let s = self.sync_config_state();
        {
            let st = self.lock();
            if !st.configured {
                return json!({ "ok": false, "code": "not_configured", "error": "Anbieter und Zugangsdaten fehlen." });
            }
            if st.auth_blocked_until_ms != 0 && (self.now)() < st.auth_blocked_until_ms {
                return json!({ "ok": false, "code": "auth_blocked", "error": format!("Zugangsdaten wurden abgelehnt — neuer Versuch ab {} oder nach Änderung der Zugangsdaten.", js::iso(st.auth_blocked_until_ms)) });
            }
        }
        match self.inflight.try_lock() {
            Ok(_one) => self.run_fetch(&s, reason).await,
            Err(_) => {
                // Läuft schon ein Abruf: auf ihn warten und sein Ergebnis liefern (Node gibt `inFlight` zurück).
                let _wait = self.inflight.lock().await;
                self.lock().last_result.clone().unwrap_or_else(|| json!({ "ok": false, "code": "error", "error": "Abruf lief bereits" }))
            }
        }
    }

    /// Zugangsdaten prüfen, ohne etwas zu speichern (höchstens alle 10 s).
    pub async fn test(&self, input: &Value) -> Value {
        let saved = self.settings();
        let s = merge_test_settings(&saved, input);
        let name = name_of(&s);
        if provider_label(&name).is_none() {
            return json!({ "ok": false, "code": "not_configured", "error": "Bitte einen Anbieter wählen." });
        }
        if !provider_credentials_complete(&s) {
            return json!({ "ok": false, "code": "not_configured", "error": "Zugangsdaten fehlen." });
        }
        let now = (self.now)();
        {
            let mut st = self.lock();
            if now - st.last_test_ms < TEST_MIN_GAP_MS {
                return json!({ "ok": false, "code": "too_fast", "error": "Bitte ein paar Sekunden warten." });
            }
            st.last_test_ms = now;
        }
        let use_cache = credential_fingerprint(&s) == credential_fingerprint(&saved);
        match self.clients.fetch(&name, &s, use_cache).await {
            Ok(r) => {
                json!({ "ok": true, "provider": name, "account": if truthy(Some(&r.account)) { r.account.clone() } else { Value::Null }, "summary": summarize_slots(&r, (self.now)()) })
            }
            Err(e) => {
                json!({ "ok": false, "provider": name, "code": if e.code.is_empty() { "error".to_string() } else { e.code }, "error": e.message })
            }
        }
    }

    /// Kennzahlen Anbieterpreis ↔ Day-Ahead (`GET /api/tariff-provider/stats?days=`).
    pub async fn stats(&self, days: Option<&Value>) -> anyhow::Result<Value> {
        let Some(store) = self.store.clone() else {
            return Ok(json!({ "ok": false, "code": "no_store", "error": "Keine Datenbank — Auswertung nicht möglich." }));
        };
        let cfg = (self.get_cfg)();
        let s = self.settings();
        let name = name_of(&s);
        if name.is_empty() {
            return Ok(json!({ "ok": false, "code": "not_configured", "error": "Noch kein Anbieter gespeichert." }));
        }
        let d = clamp_stats_days(days);
        let now = (self.now)();
        let (start, end) = (js::iso(now - d * DAY_MS), js::iso(now + 2 * DAY_MS));
        let (rows, market) = tokio::try_join!(
            store.list_series_samples(SERIES_KEY, Some(SERIES_SCOPE), Some(&start), Some(&end)),
            store.list_price_slots(&start, &end, 900)
        )?;
        let own: Vec<Value> = rows.into_iter().filter(|r| r.get("source").and_then(Value::as_str) == Some(name.as_str())).collect();
        let vat_raw = s_at(&cfg, &["userEnergyPricing", "dynamicComponents", "vatPct"]);
        let vat = if js::nullish_or_empty(vat_raw) || !js::number(vat_raw).is_finite() { 19.0 } else { js::number(vat_raw) };
        let basis = s.get("priceBasis").and_then(Value::as_str);
        let stats = compute_provider_price_stats(&pair_provider_with_market(&own, &market), Some(&jnum(vat)), basis);
        let mut out = json!({
            "ok": true, "provider": name, "providerLabel": provider_label(&name).map_or_else(|| name.clone(), String::from), "days": d,
            "from": start, "to": end, "providerSlots": own.len()
        });
        if let (Value::Object(o), Value::Object(st)) = (&mut out, stats) {
            o.extend(st);
        }
        Ok(out)
    }

    /// `getState()`.
    pub fn get_state(&self) -> Value {
        self.sync_config_state();
        let est = self.prices.estimate();
        let has_tomorrow = self.has_tomorrow((self.now)());
        let st = self.lock();
        json!({
            "provider": st.provider, "active": st.active, "configured": st.configured, "running": st.running,
            "ok": st.ok, "error": st.error, "errorCode": st.error_code,
            "lastAttemptAt": st.last_attempt_at, "lastSuccessAt": st.last_success_at, "authBlockedUntil": st.auth_blocked_until,
            "account": st.account, "summary": st.summary, "storedFromDb": st.stored_from_db, "dbLoaded": st.db_loaded,
            "logging": if st.db_loaded || self.store.is_none() { "ok" } else { "pending" },
            "providerLabel": st.provider.as_deref().map(|p| provider_label(p).map_or_else(|| p.to_string(), String::from)),
            "hasTomorrow": has_tomorrow,
            "estimate": est.map(|e| json!({ "slope": jnum(e.slope), "interceptCtKwh": jnum(e.intercept), "pairs": e.raw.get("n").cloned().unwrap_or(Value::Null) })),
        })
    }

    /// Laden beim Start (höchstens 150 s markiert, Node `loadMarkMs`).
    pub async fn load_on_start(&self) {
        let id = self.prices.loading_started();
        let _ = tokio::time::timeout(Duration::from_millis(150_000), self.load_from_db()).await;
        self.prices.loading_done(id);
    }
}

/// Betriebs-Clients: Tibber/LichtBlick über das Netz, LUOX über den LUOX-Dienst.
pub struct LiveClients {
    pub fetch: Arc<dyn crate::fetch::Fetch>,
    pub cache_file: std::path::PathBuf,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub luox: Option<Arc<crate::luox_service::LuoxService>>,
}

#[async_trait]
impl ProviderClients for LiveClients {
    async fn fetch(&self, name: &str, s: &Value, use_cache: bool) -> TpResult<ProviderPrices> {
        match name {
            "tibber" => {
                crate::tibber_client::fetch_tibber_prices(&*self.fetch, &str_at(s, &["tibber", "token"]), &str_at(s, &["tibber", "homeId"]))
                    .await
            }
            "lichtblick" => {
                let now = Arc::clone(&self.now);
                let now_fn = move || now();
                crate::lichtblick_client::fetch_lichtblick_prices(
                    &*self.fetch,
                    &str_at(s, &["lichtblick", "email"]),
                    &str_at(s, &["lichtblick", "password"]),
                    s_at(s, &["lichtblick", "contractId"]),
                    use_cache.then_some(self.cache_file.as_path()),
                    &now_fn,
                )
                .await
            }
            "luox" => match &self.luox {
                None => Err(TariffProviderError::new("not_configured", "LUOX-Dienst nicht verfügbar.")),
                Some(l) => {
                    let basis =
                        if s.get("priceBasis").and_then(Value::as_str) == Some("gross_total") { "gross_total" } else { "net_energy" };
                    l.fetch_tariff_slots(basis).await
                }
            },
            _ => Err(TariffProviderError::new("not_configured", "Bitte einen Anbieter wählen.")),
        }
    }
}

#[cfg(test)]
mod langsame_db_tests {
    use super::*;
    use dvhub_core::ports::{PortResult, PriceStore};

    /// Datenbank, deren Abfrage aller Anbieterpreise länger dauert als die Wartezeit des Aufrufers.
    struct LangsamerSpeicher;
    #[async_trait::async_trait]
    impl PriceStore for LangsamerSpeicher {
        async fn write_samples(&self, _rows: Vec<Value>) -> PortResult<()> {
            Ok(())
        }
        async fn list_series_samples(&self, _k: &str, _s: Option<&str>, _a: Option<&str>, _b: Option<&str>) -> PortResult<Vec<Value>> {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Ok(Vec::new())
        }
        async fn list_price_slots(&self, _a: &str, _b: &str, _n: i64) -> PortResult<Vec<Value>> {
            Ok(Vec::new())
        }
    }
    struct KeineClients;
    #[async_trait::async_trait]
    impl ProviderClients for KeineClients {
        async fn fetch(&self, _n: &str, _s: &Value, _c: bool) -> TpResult<ProviderPrices> {
            Err(TariffProviderError::new("format", "nicht benutzt"))
        }
    }

    /// Befund 16 P1: Die Abfrage läuft weiter, wenn ein Aufrufer nach seiner Wartezeit aufgibt; der nächste Aufruf übernimmt sie
    /// (vorher begann jeder Versuch von vorn und scheiterte immer an der Wartezeit, `db_loaded` blieb falsch).
    #[tokio::test(start_paused = true)]
    async fn langsame_abfrage_wird_nicht_immer_wieder_abgebrochen() {
        let svc = TariffProviderService::new(
            Arc::new(|| json!({})),
            Arc::new(|| 1_800_000_000_000),
            None,
            Some(Arc::new(LangsamerSpeicher)),
            Arc::new(ProviderStore::new()),
            Arc::new(KeineClients),
            Arc::new(|| json!({})),
            None,
        )
        .with_db_wait(Duration::from_millis(50));
        svc.load_from_db_bounded().await;
        assert!(!svc.lock().db_loaded, "nach 50 ms noch nicht geladen");
        tokio::time::sleep(Duration::from_millis(500)).await;
        svc.load_from_db_bounded().await;
        assert!(svc.lock().db_loaded, "die erste Abfrage lief zu Ende und wurde übernommen");
    }
}
