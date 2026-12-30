//! LUOX/Lumenaza als Datenquelle (Node `services/tariff-provider/luox-service.js` @84694cce, T-0417).
//!
//! Drei Nutzungen mit denselben Zugangsdaten (`luox`): Day-Ahead (Preisquelle `luox`), Anbieterpreis „LUOX
//! Dynamisch“ (Spot netto oder vorbereiteter Endpreis brutto) und der tägliche Direktvermarktungs-Abgleich
//! (Abrechnungs-XLSX + Tagessummen in die Datenbank, nur lesen, nie steuern). Partner-API vor Portal, wenn an.
//! Konto-Schutz: abgelehnte Zugangsdaten sperren jeden Portal-Abruf 6 h. Zustand und Meldungen ohne Geheimnisse.

use crate::common::{TariffProviderError, TpResult, add_days_to_date, local_date_of, local_midnight, local_minute_of_day};
use crate::epex_fetch::LuoxDayAhead;
use crate::fetch::Fetch;
use crate::js::{self, jnum, truthy};
use crate::luox_client::LuoxPortalClient;
use crate::luox_data::{luox_day_ahead_rows, parse_energy_data, parse_settlement_xlsx, pick_contract, summarize_contracts};
use crate::luox_partner_client::{LumenazaPartnerClient, Range};
use crate::luox_pricing::{extract_luox_tariff, luox_end_customer_gross_ct_kwh};
use crate::price_outlook::GetCfg;
use crate::store::{PriceStore, Store};
use crate::tibber_client::ProviderPrices;
use async_trait::async_trait;
use dvhub_core::{EventLog, Severity};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

const TIME_ZONE: &str = "Europe/Berlin";
const AUTH_BLOCK_MS: i64 = 6 * 60 * 60 * 1000;
const CONTRACTS_TTL_MS: i64 = 6 * 60 * 60 * 1000;
const TARIFF_TTL_MS: i64 = 6 * 60 * 60 * 1000;
const SETTLEMENT_START_MINUTE: i64 = 10 * 60;
const SETTLEMENT_RETRY_MS: i64 = 60 * 60 * 1000;
const TEST_MIN_GAP_MS: i64 = 10_000;
const MASK: &str = "***";
pub const TICK_MS: u64 = 10 * 60_000;

pub const SETTLEMENT_SCOPE: &str = "settlement";
pub const SETTLEMENT_SOURCE: &str = "luox";
/// So viele Tage liest der Abgleich auf einmal.
const SETTLEMENT_CHUNK_DAYS: i64 = 14;
pub const SERIES_FEED: &str = "luox_settlement_feed_wh";
pub const SERIES_PRICE: &str = "luox_settlement_price_eur_mwh";
pub const SERIES_REVENUE: &str = "luox_settlement_revenue_eur";
pub const SERIES_DAILY_FEED: &str = "luox_feed_daily_wh";
pub const SERIES_PARTNER_FEED: &str = "luox_feed_wh";
pub const LUOX_NOTICE: &str = "LUOX-Kundenportal: inoffizielle Portal-Schnittstelle — sie kann sich ohne Ankündigung ändern.";

/// `energyDataCategory(timeseriesCategory)`.
pub fn energy_data_category(c: Option<&str>) -> &'static str {
    if c == Some("LGS") { "LGS" } else { "other_then_LGS" }
}

/// `settlementDue({...})`.
pub fn settlement_due(
    enabled: bool,
    today_local: &str,
    minute_of_day: i64,
    last_success_date: Option<&str>,
    last_attempt_ms: i64,
    now_ms: i64,
) -> bool {
    enabled
        && minute_of_day >= SETTLEMENT_START_MINUTE
        && last_success_date != Some(today_local)
        && now_ms - last_attempt_ms >= SETTLEMENT_RETRY_MS
}

fn s_str(s: &Value, k: &str) -> String {
    s.get(k).filter(|x| truthy(Some(x))).map(|x| js::to_js_string(Some(x))).unwrap_or_default()
}
fn portal_configured(s: &Value) -> bool {
    truthy(s.get("email")) && truthy(s.get("password"))
}
fn partner_configured(s: &Value) -> bool {
    let p = s.get("partner");
    truthy(p.and_then(|p| p.get("clientId"))) && truthy(p.and_then(|p| p.get("clientSecret")))
}
fn partner_active(s: &Value) -> bool {
    s.get("partner").and_then(|p| p.get("enabled")) == Some(&Value::Bool(true)) && partner_configured(s)
}
fn flag(s: &Value, block: &str) -> bool {
    s.get(block).and_then(|b| b.get("enabled")) == Some(&Value::Bool(true))
}

fn fingerprint(s: &Value) -> String {
    let parts = json!([s_str(s, "email").to_lowercase(), s_str(s, "password")]);
    hex::encode(Sha256::digest(js::stringify(&parts).as_bytes()))[..16].to_string()
}

fn round(v: f64, d: i32) -> f64 {
    js::round_plain(v, d)
}

fn code_of(e: &TariffProviderError) -> String {
    if e.code.is_empty() { "error".into() } else { e.code.clone() }
}

/// Ergebnis des Day-Ahead-Abrufs.
#[derive(Debug, Clone)]
pub struct DayAheadResult {
    pub source: &'static str,
    /// `(ts, eurMwh, ctKwh, durationMs)`
    pub rows: Vec<(i64, f64, f64, i64)>,
    pub today_count: usize,
    pub tomorrow_count: usize,
}

struct Caches {
    auth_blocked_until_ms: i64,
    fp: Option<String>,
    contracts: Option<(i64, Value)>,
    tariff: Option<(i64, String, String, Value)>,
    last_settlement_attempt_ms: i64,
    last_test_ms: i64,
    partner: Option<(String, Arc<LumenazaPartnerClient>)>,
    st_day_ahead: Value,
    st_partner_error: Option<String>,
    st_contracts: Value,
    st_tariff: Value,
    st_settlement: Value,
}

/// `createLuoxService(ctx, deps)`.
pub struct LuoxService {
    get_cfg: GetCfg,
    fetch: Arc<dyn Fetch>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    events: Option<EventLog>,
    store: Store,
    cache_file: PathBuf,
    c: Mutex<Caches>,
    sync_inflight: tokio::sync::Mutex<()>,
}

impl LuoxService {
    pub fn new(
        get_cfg: GetCfg,
        fetch: Arc<dyn Fetch>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
        events: Option<EventLog>,
        store: Store,
        data_dir: PathBuf,
    ) -> Self {
        Self {
            get_cfg,
            fetch,
            now,
            events,
            store,
            cache_file: data_dir.join("tariff-provider").join("luox-token.json"),
            c: Mutex::new(Caches {
                auth_blocked_until_ms: 0,
                fp: None,
                contracts: None,
                tariff: None,
                last_settlement_attempt_ms: 0,
                last_test_ms: 0,
                partner: None,
                st_day_ahead: json!({ "lastAttemptAt": null, "lastSuccessAt": null, "source": null, "todayCount": null, "tomorrowCount": null, "error": null, "errorCode": null }),
                st_partner_error: None,
                st_contracts: Value::Null,
                st_tariff: Value::Null,
                st_settlement: json!({ "lastAttemptAt": null, "lastSuccessAt": null, "lastSuccessDate": null, "ok": null, "error": null, "rows": null, "from": null, "to": null, "totals": null, "dailyDays": null }),
            }),
            sync_inflight: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Caches> {
        self.c.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn log(&self, event: &str, details: Value, sev: Severity) {
        if let Some(e) = &self.events {
            e.push(event, details, sev);
        }
    }

    fn settings(&self) -> Value {
        (self.get_cfg)().get("luox").filter(|x| x.is_object()).cloned().unwrap_or_else(|| json!({}))
    }

    fn now_ms(&self) -> i64 {
        (self.now)()
    }

    fn sync_fingerprint(&self) {
        let next = fingerprint(&self.settings());
        let mut c = self.lock();
        if c.fp.as_deref() != Some(next.as_str()) {
            c.fp = Some(next);
            c.auth_blocked_until_ms = 0;
            c.contracts = None;
            c.tariff = None;
        }
    }

    fn portal(&self, use_cache: bool, s: &Value) -> TpResult<LuoxPortalClient> {
        if !portal_configured(s) {
            return Err(TariffProviderError::new(
                "not_configured",
                "E-Mail und Passwort des LUOX-Kundenportals fehlen (Einstellungen → Strompreise → LUOX).",
            ));
        }
        let now = Arc::clone(&self.now);
        Ok(LuoxPortalClient::new(
            &s_str(s, "email"),
            &s_str(s, "password"),
            use_cache.then(|| self.cache_file.clone()),
            Arc::clone(&self.fetch),
            now,
            None,
        ))
    }

    fn partner(&self, p: &Value) -> Arc<LumenazaPartnerClient> {
        let env = if p.get("environment").and_then(Value::as_str) == Some("test") { "test" } else { "prod" };
        let key = js::stringify(&json!([p.get("environment").cloned().unwrap_or(Value::Null), p.get("clientId"), p.get("clientSecret")]));
        let mut c = self.lock();
        if let Some((k, inst)) = &c.partner
            && *k == key
        {
            return Arc::clone(inst);
        }
        let inst = Arc::new(LumenazaPartnerClient::new(
            &s_str(p, "clientId"),
            &s_str(p, "clientSecret"),
            Some(env),
            Arc::clone(&self.fetch),
            Arc::clone(&self.now),
        ));
        c.partner = Some((key, Arc::clone(&inst)));
        inst
    }

    /// Portal-Aufruf mit Konto-Schutz (gespeicherte Zugangsdaten): `json` oder Binär.
    async fn guarded_json(&self, path: &str) -> TpResult<Value> {
        self.guard_check()?;
        let r = match self.portal(true, &self.settings()) {
            Ok(c) => c.get_json(path).await,
            Err(e) => Err(e),
        };
        self.guard_after(r)
    }

    async fn guarded_binary(&self, path: &str) -> TpResult<Vec<u8>> {
        self.guard_check()?;
        let r = match self.portal(true, &self.settings()) {
            Ok(c) => c.get_binary(path).await,
            Err(e) => Err(e),
        };
        self.guard_after(r)
    }

    fn guard_check(&self) -> TpResult<()> {
        self.sync_fingerprint();
        let until = self.lock().auth_blocked_until_ms;
        if until != 0 && self.now_ms() < until {
            return Err(TariffProviderError::new(
                "auth_blocked",
                format!("LUOX hat die Zugangsdaten abgelehnt — neuer Versuch ab {} oder nach Änderung der Zugangsdaten.", js::iso(until)),
            ));
        }
        Ok(())
    }

    fn guard_after<T>(&self, r: TpResult<T>) -> TpResult<T> {
        if let Err(e) = &r
            && e.code == "auth"
        {
            let until = self.now_ms() + AUTH_BLOCK_MS;
            self.lock().auth_blocked_until_ms = until;
            self.log("luox_auth_blocked", json!({ "until": js::iso(until) }), Severity::Warn);
        }
        r
    }

    async fn contract_summary(&self, fresh: bool) -> TpResult<Value> {
        self.sync_fingerprint();
        let now = self.now_ms();
        if !fresh
            && let Some((at, s)) = self.lock().contracts.clone()
            && now - at < CONTRACTS_TTL_MS
        {
            return Ok(s);
        }
        let summary = summarize_contracts(&self.guarded_json("contracts").await?);
        let mut c = self.lock();
        c.contracts = Some((self.now_ms(), summary.clone()));
        c.st_contracts = json!({ "at": js::iso(self.now_ms()), "list": summary["contracts"] });
        Ok(summary)
    }

    /// Day-Ahead heute + morgen (Partner-API vor Portal).
    pub async fn fetch_day_ahead(&self) -> TpResult<DayAheadResult> {
        let s = self.settings();
        let now = self.now_ms();
        self.lock().st_day_ahead["lastAttemptAt"] = json!(js::iso(now));
        let r: TpResult<DayAheadResult> = async {
            let mut result: Option<DayAheadResult> = None;
            if partner_active(&s) {
                let today = local_date_of(now, TIME_ZONE);
                let from = js::iso(local_midnight(&today, TIME_ZONE).map_or(0, |m| m.0));
                let to = js::iso(local_midnight(&add_days_to_date(&today, 2).unwrap_or_default(), TIME_ZONE).map_or(0, |m| m.0));
                let p = self.partner(s.get("partner").unwrap_or(&Value::Null));
                match p.epex_day_ahead(&from, &to, Some("raw")).await {
                    Ok(rows) => {
                        let tomorrow = add_days_to_date(&today, 1).unwrap_or_default();
                        let cnt = |d: &str| rows.iter().filter(|r| local_date_of(r.ts, TIME_ZONE) == d).count();
                        result = Some(DayAheadResult {
                            source: "luox_partner",
                            today_count: cnt(&today),
                            tomorrow_count: cnt(&tomorrow),
                            rows: rows.iter().map(|r| (r.ts, r.eur_mwh, r.ct_kwh, r.duration_ms)).collect(),
                        });
                        self.lock().st_partner_error = None;
                    }
                    Err(e) => {
                        self.lock().st_partner_error = Some(e.message.clone());
                        self.log(
                            "luox_partner_error",
                            json!({ "phase": "day_ahead", "code": code_of(&e), "error": e.message }),
                            Severity::Warn,
                        );
                        if !portal_configured(&s) {
                            return Err(e);
                        }
                    }
                }
            }
            if let Some(r) = result {
                return Ok(r);
            }
            if !portal_configured(&s) {
                return Err(TariffProviderError::new("not_configured", "LUOX-Zugangsdaten fehlen."));
            }
            let json = self.guarded_json("epex_price_today/").await?;
            let parsed = luox_day_ahead_rows(&json, now, TIME_ZONE)?;
            Ok(DayAheadResult {
                source: "luox_portal",
                today_count: parsed.today_count,
                tomorrow_count: parsed.tomorrow_count,
                rows: parsed.rows.iter().map(|r| (r.ts, r.eur_mwh, r.ct_kwh, r.duration_ms)).collect(),
            })
        }
        .await;
        let mut c = self.lock();
        match &r {
            Ok(d) => {
                let at = js::iso(self.now_ms());
                let da = &mut c.st_day_ahead;
                da["lastSuccessAt"] = json!(at);
                da["source"] = json!(d.source);
                da["todayCount"] = json!(d.today_count);
                da["tomorrowCount"] = json!(d.tomorrow_count);
                da["error"] = Value::Null;
                da["errorCode"] = Value::Null;
            }
            Err(e) => {
                c.st_day_ahead["error"] = json!(e.message);
                c.st_day_ahead["errorCode"] = json!(code_of(e));
            }
        }
        r
    }

    async fn current_tariff(&self) -> TpResult<(Value, Value)> {
        let s = self.settings();
        let today = local_date_of(self.now_ms(), TIME_ZONE);
        let summary = self.contract_summary(false).await?;
        let contract = pick_contract(&summary, "consumer", &s_str(&s, "consumerContractId"))?;
        let cid = js::to_js_string(contract.get("id"));
        if let Some((at, date, id, tariff)) = self.lock().tariff.clone()
            && date == today
            && id == cid
            && self.now_ms() - at < TARIFF_TTL_MS
        {
            return Ok((tariff, contract));
        }
        let json = self.guarded_json(&format!("products/{cid}/{today}/{today}")).await?;
        let tariff = extract_luox_tariff(&json, &today);
        let mut c = self.lock();
        c.tariff = Some((self.now_ms(), today, cid, tariff.clone()));
        c.st_tariff = json!({
            "at": js::iso(self.now_ms()), "displayName": tariff["displayName"], "complete": tariff["complete"],
            "percentOfSpot": tariff["percentOfSpot"], "vatPct": tariff["vatPct"], "perKwh": tariff["perKwh"],
            "perKwhItems": tariff["perKwhItems"], "notes": tariff["notes"], "unverified": true
        });
        Ok((tariff, contract))
    }

    /// Anbieterpreis „LUOX Dynamisch“ je Viertelstunde (für den Anbieter-Dienst).
    pub async fn fetch_tariff_slots(&self, price_basis: &str) -> TpResult<ProviderPrices> {
        let s = self.settings();
        let da = self.fetch_day_ahead().await?;
        let slot = |ts: i64, ct: f64, d: i64| crate::common::Slot { ts, ct_kwh: ct, duration_ms: d };
        if price_basis != "gross_total" {
            return Ok(ProviderPrices {
                provider: "luox",
                account: json!({ "label": "LUOX Day-Ahead (Energiepreis netto)", "source": da.source }),
                slots: da.rows.iter().map(|r| slot(r.0, r.2, r.3)).collect(),
            });
        }
        if !flag(&s, "endCustomerPrice") {
            return Err(TariffProviderError::new(
                "not_enabled",
                "Endkundenpreis „LUOX Dynamisch“ ist vorbereitet, aber ausgeschaltet (ungeprüft bis zur ersten Abrechnung). Einschalten unter LUOX → Endkundenpreis, oder „nur der Energiepreis netto“ wählen.",
            ));
        }
        let (tariff, contract) = self.current_tariff().await?;
        if !truthy(tariff.get("complete")) {
            let note = tariff
                .get("notes")
                .and_then(|n| n.get(0))
                .filter(|x| truthy(Some(x)))
                .map_or_else(|| "Produktangaben unvollständig".to_string(), |x| js::to_js_string(Some(x)));
            return Err(TariffProviderError::new("format", format!("Endkundenpreis LUOX nicht berechenbar: {note}")));
        }
        let label = tariff.get("displayName").filter(|x| truthy(Some(x))).cloned().unwrap_or_else(|| json!("LUOX"));
        Ok(ProviderPrices {
            provider: "luox",
            account: json!({ "label": label, "status": contract.get("status").cloned().unwrap_or(Value::Null), "source": da.source, "unverified": true }),
            slots: da
                .rows
                .iter()
                .filter_map(|r| luox_end_customer_gross_ct_kwh(Some(&jnum(r.2)), &tariff).map(|ct| slot(r.0, ct, r.3)))
                .collect(),
        })
    }

    /// Verträge für die Auswahl.
    pub async fn list_contracts(&self, kind: &str, fresh: bool) -> TpResult<Value> {
        let summary = self.contract_summary(fresh).await?;
        let list: Vec<Value> = summary["contracts"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| kind.is_empty() || c.get("kind").and_then(Value::as_str) == Some(kind))
            .collect();
        let mut options = vec![json!({ "value": "", "label": "automatisch (erster liefernder)" })];
        for c in &list {
            let id = js::to_js_string(c.get("id"));
            let k = if c.get("kind").and_then(Value::as_str) == Some("producer") { "Erzeugung" } else { "Bezug" };
            let st =
                c.get("status").filter(|x| truthy(Some(x))).map_or_else(|| "Status unbekannt".to_string(), |x| js::to_js_string(Some(x)));
            options.push(json!({ "value": id, "label": format!("{id} — {k}, {st}") }));
        }
        Ok(json!({ "ok": true, "contracts": list, "options": options }))
    }

    async fn write_rows(&self, rows: Vec<Value>) -> bool {
        match (&self.store, rows.is_empty()) {
            (Some(store), false) => store.write_samples(rows).await.is_ok(),
            _ => false,
        }
    }

    fn sample(series: &str, ts: i64, res: i64, value: f64, unit: &str) -> Value {
        json!({
            "seriesKey": series, "scope": SETTLEMENT_SCOPE, "source": SETTLEMENT_SOURCE, "quality": "raw",
            "ts": js::iso(ts), "resolutionSeconds": res, "value": jnum(value), "unit": unit, "meta": { "contract": "producer" }
        })
    }

    /// Täglicher Direktvermarktungs-Abgleich (nur lesen, nie steuern).
    pub async fn sync_settlement(&self, days: Option<f64>, reason: &str) -> Value {
        let s = self.settings();
        if !flag(&s, "dvSync") {
            return json!({ "ok": false, "code": "not_enabled", "error": "Direktvermarktungs-Abgleich ist ausgeschaltet." });
        }
        let Ok(_one) = self.sync_inflight.try_lock() else {
            let _w = self.sync_inflight.lock().await;
            return json!({ "ok": self.lock().st_settlement["ok"] == json!(true), "code": "in_flight" });
        };
        let now = self.now_ms();
        {
            let mut c = self.lock();
            c.last_settlement_attempt_ms = now;
            c.st_settlement["lastAttemptAt"] = json!(js::iso(now));
        }
        let r: TpResult<Value> = async {
            let n = js::round_plain(days.filter(|d| *d != 0.0 && d.is_finite()).unwrap_or(7.0), 0).clamp(1.0, 62.0) as i64;
            let today = local_date_of(now, TIME_ZONE);
            let from = add_days_to_date(&today, -n).unwrap_or_default();
            let to = add_days_to_date(&today, -1).unwrap_or_default();
            let summary = self.contract_summary(false).await?;
            let producer = pick_contract(&summary, "producer", &s_str(&s, "producerContractId"))?;
            let pid = js::to_js_string(producer.get("id"));
            let mut rows: Vec<Value> = Vec::new();
            let sheet = parse_settlement_xlsx(&self.guarded_binary(&format!("epex_price/{pid}/{from}/{to}/producer/")).await?, TIME_ZONE)?;
            for r in &sheet.rows {
                if let Some(v) = r.feed_wh {
                    rows.push(Self::sample(SERIES_FEED, r.ts, 900, v, "Wh"));
                }
                if let Some(v) = r.price_eur_mwh {
                    rows.push(Self::sample(SERIES_PRICE, r.ts, 900, v, "EUR/MWh"));
                }
                if let Some(v) = r.revenue_eur {
                    rows.push(Self::sample(SERIES_REVENUE, r.ts, 900, v, "EUR"));
                }
            }
            let cat = energy_data_category(producer.get("timeseriesCategory").and_then(Value::as_str));
            let seg_json = self
                .guarded_json(&format!("energy_data/{pid}/prod/{cat}/day/{}/{today}/", add_days_to_date(&from, -1).unwrap_or_default()))
                .await?;
            let mut daily_days = 0;
            for seg in parse_energy_data(&seg_json, TIME_ZONE)? {
                let date = local_date_of(seg.ts, TIME_ZONE);
                let start = local_midnight(&date, TIME_ZONE).map_or(i64::MIN, |m| m.0);
                let end = local_midnight(&add_days_to_date(&date, 1).unwrap_or_default(), TIME_ZONE).map_or(i64::MIN, |m| m.0);
                if seg.ts != start || seg.ts + seg.duration_ms != end || date >= today {
                    continue;
                }
                rows.push(Self::sample(
                    SERIES_DAILY_FEED,
                    seg.ts,
                    dvhub_types::js::math_round(seg.duration_ms as f64 / 1000.0) as i64,
                    seg.wh,
                    "Wh",
                ));
                daily_days += 1;
            }
            let partner = s.get("partner").cloned().unwrap_or(Value::Null);
            if partner_active(&s) && truthy(partner.get("userId")) {
                let range = Range {
                    start: Some(js::iso(local_midnight(&from, TIME_ZONE).map_or(0, |m| m.0))),
                    end: Some(js::iso(local_midnight(&today, TIME_ZONE).map_or(0, |m| m.0))),
                    aggregation: Some("raw".into()),
                    timezone: None,
                };
                match self.partner(&partner).producer_feed(&s_str(&partner, "userId"), &pid, &range).await {
                    Ok(feed) => {
                        for f in feed {
                            rows.push(Self::sample(
                                SERIES_PARTNER_FEED,
                                f.ts,
                                dvhub_types::js::math_round(f.duration_ms as f64 / 1000.0) as i64,
                                f.wh,
                                "Wh",
                            ));
                        }
                    }
                    Err(e) => {
                        self.lock().st_partner_error = Some(e.message.clone());
                        self.log("luox_partner_error", json!({ "phase": "feed", "code": code_of(&e), "error": e.message }), Severity::Warn);
                    }
                }
            }
            let had_rows = !rows.is_empty();
            let stored = self.write_rows(rows).await;
            if had_rows && !stored {
                return Err(TariffProviderError::new(
                    "db",
                    "Abgleichdaten von LUOX geholt, aber nicht gespeichert (Datenbank nicht verfügbar?) — neuer Versuch in einer Stunde.",
                ));
            }
            let totals = json!({ "feedKwh": jnum(sheet.feed_kwh), "revenueEur": jnum(sheet.revenue_eur) });
            let n_rows = sheet.rows.len();
            {
                let mut c = self.lock();
                let st = &mut c.st_settlement;
                st["lastSuccessAt"] = json!(js::iso(self.now_ms()));
                st["lastSuccessDate"] = json!(today);
                st["ok"] = json!(true);
                st["error"] = Value::Null;
                st["rows"] = json!(n_rows);
                st["from"] = json!(from);
                st["to"] = json!(to);
                st["totals"] = totals.clone();
                st["dailyDays"] = json!(daily_days);
                st["stored"] = json!(stored);
            }
            self.log(
                "luox_settlement_ok",
                json!({ "reason": reason, "rows": n_rows, "dailyDays": daily_days, "stored": stored }),
                Severity::Info,
            );
            Ok(json!({ "ok": true, "rows": n_rows, "dailyDays": daily_days, "from": from, "to": to, "totals": totals, "stored": stored }))
        }
        .await;
        match r {
            Ok(v) => v,
            Err(e) => {
                {
                    let mut c = self.lock();
                    c.st_settlement["ok"] = json!(false);
                    c.st_settlement["error"] = json!(e.message);
                }
                self.log("luox_settlement_error", json!({ "reason": reason, "code": code_of(&e), "error": e.message }), Severity::Warn);
                json!({ "ok": false, "code": code_of(&e), "error": e.message })
            }
        }
    }

    /// Bericht je Ortstag: LUOX-Abrechnung neben DVhubs eigener Einspeisung × Day-Ahead.
    pub async fn settlement_report(&self, days: Option<&Value>) -> anyhow::Result<Value> {
        let Some(store) = self.store.clone() else {
            return Ok(json!({ "ok": false, "code": "no_store", "error": "Keine Datenbank — Abgleich nicht möglich." }));
        };
        let d = js::number(days);
        let n = js::round_plain(if d.is_finite() && d != 0.0 { d } else { 30.0 }, 0).clamp(1.0, 366.0) as i64;
        let today = local_date_of(self.now_ms(), TIME_ZONE);
        let day_start =
            |off: i64| js::iso(local_midnight(&add_days_to_date(&today, off).unwrap_or_default(), TIME_ZONE).map_or(0, |m| m.0));
        let mut by_day: BTreeMap<String, [Option<f64>; 5]> = BTreeMap::new();
        // In Abschnitten: Ein Jahr auf einmal braucht mehr Speicher, als kleine Geräte haben.
        let mut from = -n;
        while from < 0 {
            let to = (from + SETTLEMENT_CHUNK_DAYS).min(0);
            Self::settlement_chunk(&store, &day_start(from), &day_start(to), &mut by_day).await?;
            from = to;
        }
        let (start, end) = (day_start(-n), day_start(0));
        let digits = [3, 4, 3, 3, 4];
        let keys = ["luoxFeedKwh", "luoxRevenueEur", "luoxPortalDayKwh", "dvhubExportKwh", "dvhubRevenueEur"];
        let out: Vec<[Option<f64>; 5]> = by_day.values().copied().collect();
        let dates: Vec<String> = by_day.keys().cloned().collect();
        let mut list = Vec::new();
        let mut kept: Vec<[Option<f64>; 5]> = Vec::new();
        for (date, v) in dates.iter().zip(out.iter()) {
            if v[0].is_none() && v[2].is_none() {
                continue;
            }
            let r: [Option<f64>; 5] = std::array::from_fn(|i| v[i].map(|x| round(x, digits[i])));
            let mut m = serde_json::Map::new();
            m.insert("date".into(), json!(date));
            for (i, k) in keys.iter().enumerate() {
                m.insert((*k).into(), r[i].map_or(Value::Null, jnum));
            }
            list.push(Value::Object(m));
            kept.push(r);
        }
        let total = |i: usize, d: i32| {
            let vals: Vec<f64> = kept.iter().filter_map(|r| r[i]).collect();
            if vals.is_empty() { Value::Null } else { jnum(round(vals.iter().sum(), d)) }
        };
        Ok(json!({
            "ok": true, "days": list, "from": start, "to": end,
            "totals": { "luoxFeedKwh": total(0, 3), "luoxRevenueEur": total(1, 4), "dvhubExportKwh": total(3, 3), "dvhubRevenueEur": total(4, 4) },
            "note": "LUOX-Abrechnung aus dem Portal (Einspeisung × Day-Ahead, vor Gebühren). Nur zum Abgleich — DVhub steuert nicht danach."
        }))
    }

    /// Einen Abschnitt des Abgleichs lesen und je Ortstag aufsummieren.
    async fn settlement_chunk(
        store: &Arc<dyn PriceStore>,
        start: &str,
        end: &str,
        by_day: &mut BTreeMap<String, [Option<f64>; 5]>,
    ) -> anyhow::Result<()> {
        let read = |k: &'static str| {
            let store = Arc::clone(store);
            let (start, end) = (start.to_string(), end.to_string());
            async move {
                store.list_series_samples(k, Some(SETTLEMENT_SCOPE), Some(&start), Some(&end)).await.map(|rows| {
                    rows.into_iter()
                        .filter(|r| !truthy(r.get("source")) || r.get("source").and_then(Value::as_str) == Some(SETTLEMENT_SOURCE))
                        .collect::<Vec<_>>()
                })
            }
        };
        let (feed, revenue, daily) = tokio::try_join!(read(SERIES_FEED), read(SERIES_REVENUE), read(SERIES_DAILY_FEED))?;
        let energy = store.list_materialized_energy_slots(start, end).await.unwrap_or_default();
        let prices = store.list_price_slots(start, end, 900).await.unwrap_or_default();
        let mut add = |ts: Option<&Value>, i: usize, v: f64| {
            let d = local_date_of(js::ts_of(ts).unwrap_or(0), TIME_ZONE);
            let e = by_day.entry(d).or_insert([None; 5]);
            e[i] = Some(e[i].unwrap_or(0.0) + v);
        };
        for r in &feed {
            add(r.get("ts"), 0, js::number(r.get("value")) / 1000.0);
        }
        for r in &revenue {
            add(r.get("ts"), 1, js::number(r.get("value")));
        }
        for r in &daily {
            add(r.get("ts"), 2, js::number(r.get("value")) / 1000.0);
        }
        let price: BTreeMap<i64, f64> =
            prices.iter().filter_map(|p| Some((js::ts_of(p.get("ts"))?, js::number(p.get("priceCtKwh"))))).collect();
        for e in &energy {
            let kwh = js::number(e.get("exportKwh"));
            if !kwh.is_finite() || js::nullish_or_empty(e.get("exportKwh")) {
                continue;
            }
            add(e.get("ts"), 3, kwh);
            if let Some(ct) = js::ts_of(e.get("ts")).and_then(|t| price.get(&t)).filter(|c| c.is_finite()) {
                add(e.get("ts"), 4, kwh * ct / 100.0);
            }
        }
        Ok(())
    }

    /// Verbindung prüfen (Einstellungen), ohne etwas zu speichern; `'***'` = gespeichert.
    pub async fn test(&self, input: &Value) -> Value {
        let saved = self.settings();
        let pick = |k: &str| -> Value {
            match input.get(k) {
                None | Some(Value::Null) => saved.get(k).filter(|x| !x.is_null()).cloned().unwrap_or(json!("")),
                Some(Value::String(s)) if s.is_empty() || s == MASK => saved.get(k).filter(|x| !x.is_null()).cloned().unwrap_or(json!("")),
                Some(x) => x.clone(),
            }
        };
        let mut over = saved.clone();
        if let Value::Object(m) = &mut over {
            m.insert("email".into(), pick("email"));
            m.insert("password".into(), pick("password"));
        }
        if !portal_configured(&over) {
            return json!({ "ok": false, "code": "not_configured", "error": "E-Mail und Passwort fehlen." });
        }
        {
            let mut c = self.lock();
            if self.now_ms() - c.last_test_ms < TEST_MIN_GAP_MS {
                return json!({ "ok": false, "code": "too_fast", "error": "Bitte ein paar Sekunden warten." });
            }
            c.last_test_ms = self.now_ms();
        }
        let same = fingerprint(&over) == fingerprint(&saved);
        let r = if same {
            self.guarded_json("contracts").await
        } else {
            match self.portal(false, &over) {
                Ok(c) => c.get_json("contracts").await,
                Err(e) => Err(e),
            }
        };
        match r.map(|j| summarize_contracts(&j)) {
            Ok(summary) => {
                if same {
                    let mut c = self.lock();
                    c.contracts = Some((self.now_ms(), summary.clone()));
                    c.st_contracts = json!({ "at": js::iso(self.now_ms()), "list": summary["contracts"] });
                }
                json!({ "ok": true, "contracts": summary["contracts"], "notice": LUOX_NOTICE })
            }
            Err(e) => json!({ "ok": false, "code": code_of(&e), "error": e.message }),
        }
    }

    /// „Jetzt abrufen“: Verträge, Day-Ahead, Endkundenpreis (falls an), Abgleich (falls an).
    pub async fn refresh(&self) -> Value {
        let s = self.settings();
        let mut out = serde_json::Map::new();
        match self.contract_summary(true).await {
            Ok(_) => {
                out.insert("contracts".into(), json!(true));
            }
            Err(e) => {
                out.insert("contractsError".into(), json!(e.message));
            }
        }
        match self.fetch_day_ahead().await {
            Ok(d) => {
                out.insert("dayAhead".into(), json!({ "source": d.source, "today": d.today_count, "tomorrow": d.tomorrow_count }));
            }
            Err(e) => {
                out.insert("dayAheadError".into(), json!(e.message));
            }
        }
        if flag(&s, "endCustomerPrice") {
            self.lock().tariff = None;
            match self.current_tariff().await {
                Ok(_) => out.insert("tariff".into(), json!(true)),
                Err(e) => out.insert("tariffError".into(), json!(e.message)),
            };
        }
        if flag(&s, "dvSync") {
            out.insert("settlement".into(), self.sync_settlement(None, "manual").await);
        }
        let mut res = serde_json::Map::new();
        res.insert("ok".into(), json!(!out.contains_key("dayAheadError")));
        res.extend(out);
        Value::Object(res)
    }

    /// Takt (10 min): täglicher Abgleich.
    pub async fn tick(&self) {
        let s = self.settings();
        let now = self.now_ms();
        if !portal_configured(&s) {
            return;
        }
        let (last_date, last_attempt) = {
            let c = self.lock();
            (c.st_settlement["lastSuccessDate"].as_str().map(String::from), c.last_settlement_attempt_ms)
        };
        if settlement_due(
            flag(&s, "dvSync"),
            &local_date_of(now, TIME_ZONE),
            local_minute_of_day(now, TIME_ZONE),
            last_date.as_deref(),
            last_attempt,
            now,
        ) {
            self.sync_settlement(None, "schedule").await;
        }
    }

    /// `getState()`.
    pub fn get_state(&self) -> Value {
        self.sync_fingerprint();
        let s = self.settings();
        let c = self.lock();
        let p = s.get("partner");
        json!({
            "notice": LUOX_NOTICE,
            "portal": { "configured": portal_configured(&s) },
            "partner": {
                "enabled": p.and_then(|p| p.get("enabled")) == Some(&Value::Bool(true)),
                "configured": partner_configured(&s),
                "environment": if p.and_then(|p| p.get("environment")).and_then(Value::as_str) == Some("test") { "test" } else { "prod" },
                "active": partner_active(&s),
                "error": c.st_partner_error,
            },
            "endCustomerPrice": { "enabled": flag(&s, "endCustomerPrice"), "unverified": true },
            "dvSync": { "enabled": flag(&s, "dvSync") },
            "authBlockedUntil": if c.auth_blocked_until_ms != 0 && self.now_ms() < c.auth_blocked_until_ms { json!(js::iso(c.auth_blocked_until_ms)) } else { Value::Null },
            "dayAhead": c.st_day_ahead,
            "contracts": c.st_contracts,
            "tariff": c.st_tariff,
            "settlement": c.st_settlement,
        })
    }
}

#[async_trait]
impl LuoxDayAhead for LuoxService {
    async fn fetch_day_ahead_rows(&self) -> TpResult<Vec<(i64, f64)>> {
        Ok(self.fetch_day_ahead().await?.rows.into_iter().map(|r| (r.0, r.1)).collect())
    }
}
