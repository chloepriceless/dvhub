//! Offizielle Lumenaza-Partner-API (Node `services/tariff-provider/luox-partner-client.js` @84694cce).
//!
//! VORBEREITET wie in Node (keine Partner-Zugangsdaten vorhanden, Stand 11.11.2026): OAuth 2.0 Client Credentials
//! (`scope=read`), Token nur im Speicher, feste Server (prod/test). Nur lesende GET-Endpunkte.

use crate::common::{REQUEST_TIMEOUT_MS, TariffProviderError, TpResult};
use crate::fetch::{Fetch, FetchError, Request};
use crate::js::{self, encode_uri_component, form_urlencode, truthy};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

pub const PARTNER_HOST_PROD: &str = "https://api.lumenaza.de";
pub const PARTNER_HOST_TEST: &str = "https://api.test.lumenaza.de";
const USER_AGENT: &str = "DVhub (https://dvhub.online)";
const TOKEN_SKEW_MS: i64 = 60_000;

/// Ein Wert einer Energiereihe.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnergyPoint {
    pub ts: i64,
    pub duration_ms: i64,
    pub wh: f64,
}

impl EnergyPoint {
    pub fn to_json(&self) -> Value {
        json!({ "ts": self.ts, "durationMs": self.duration_ms, "wh": js::jnum(self.wh) })
    }
}

/// Ein Day-Ahead-Preis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EpexPoint {
    pub ts: i64,
    pub duration_ms: i64,
    pub eur_mwh: f64,
    pub ct_kwh: f64,
}

fn parse_ts(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_str).and_then(js::date_parse)
}

fn flat2<'a>(v: &'a Value, depth: u8, out: &mut Vec<&'a Value>) {
    match v {
        Value::Array(a) if depth > 0 => a.iter().for_each(|x| flat2(x, depth - 1, out)),
        other => out.push(other),
    }
}

/// `series(list, valueKey, {startKey, endKey})`.
pub fn series(list: &Value, value_key: &str, start_key: &str, end_key: &str) -> Vec<EnergyPoint> {
    let mut flat = Vec::new();
    if let Value::Array(a) = list {
        a.iter().for_each(|x| flat2(x, 2, &mut flat));
    }
    let mut out: Vec<EnergyPoint> = flat
        .into_iter()
        .filter(|x| x.is_object())
        .filter_map(|x| {
            let ts = parse_ts(x.get(start_key))?;
            let end = parse_ts(x.get(end_key))?;
            let v = x.get(value_key).filter(|v| !v.is_null())?;
            let n = js::number(Some(v));
            (end > ts && n.is_finite()).then_some(EnergyPoint { ts, duration_ms: end - ts, wh: n })
        })
        .collect();
    out.sort_by_key(|p| p.ts);
    out
}

/// Zeitraum einer Reihen-Abfrage.
#[derive(Debug, Clone, Default)]
pub struct Range {
    pub start: Option<String>,
    pub end: Option<String>,
    pub aggregation: Option<String>,
    pub timezone: Option<String>,
}

/// `createLumenazaPartnerClient`.
pub struct LumenazaPartnerClient {
    client_id: String,
    client_secret: String,
    base: &'static str,
    fetch: Arc<dyn Fetch>,
    now: Arc<dyn Fn() -> i64 + Send + Sync>,
    timeout_ms: u64,
    cached: Mutex<Option<(String, i64)>>,
}

impl LumenazaPartnerClient {
    pub fn new(
        client_id: &str,
        client_secret: &str,
        environment: Option<&str>,
        fetch: Arc<dyn Fetch>,
        now: Arc<dyn Fn() -> i64 + Send + Sync>,
    ) -> Self {
        let base = if environment == Some("test") { PARTNER_HOST_TEST } else { PARTNER_HOST_PROD };
        Self {
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            base,
            fetch,
            now,
            timeout_ms: REQUEST_TIMEOUT_MS,
            cached: Mutex::new(None),
        }
    }

    /// Server dieses Clients.
    pub fn base(&self) -> &'static str {
        self.base
    }

    async fn call(&self, req: Request) -> TpResult<(u16, Option<Value>)> {
        let res = self.fetch.fetch(req).await.map_err(|e| {
            let kind = match e {
                FetchError::Timeout => "Zeitüberschreitung".to_string(),
                FetchError::Network(c) if c.is_empty() => "Fehler".to_string(),
                FetchError::Network(c) => c,
            };
            TariffProviderError::new("network", format!("Lumenaza-Partner-API nicht erreichbar ({kind})."))
        })?;
        let text = res.text();
        // None = kein JSON (undefined), Some(Null) = leer
        let json = if text.is_empty() { Some(Value::Null) } else { serde_json::from_str(&text).ok() };
        Ok((res.status, json))
    }

    async fn token(&self, force: bool) -> TpResult<String> {
        if self.client_id.is_empty() || self.client_secret.is_empty() {
            return Err(TariffProviderError::new("auth", "Zugangsdaten der Lumenaza-Partner-API fehlen (client_id/client_secret)."));
        }
        if !force
            && let Some((t, exp)) = self.cached.lock().unwrap_or_else(PoisonError::into_inner).clone()
            && exp > (self.now)()
        {
            return Ok(t);
        }
        let body = form_urlencode(&[
            ("grant_type", "client_credentials"),
            ("client_id", &self.client_id),
            ("client_secret", &self.client_secret),
            ("scope", "read"),
        ]);
        let req = Request::post(format!("{}/oauth2/token/", self.base), body, self.timeout_ms)
            .follow()
            .header("Content-Type", "application/x-www-form-urlencoded")
            .header("Accept", "application/json")
            .header("User-Agent", USER_AGENT);
        let (status, json) = self.call(req).await?;
        let json = json.unwrap_or(Value::Null);
        if status == 200 && truthy(json.get("access_token")) {
            let e = js::number(json.get("expires_in"));
            let ttl = (if e.is_nan() || e == 0.0 { 3600.0 } else { e }).max(60.0) * 1000.0;
            let tok = js::to_js_string(json.get("access_token"));
            *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
                Some((tok.clone(), ((self.now)() as f64 + ttl) as i64 - TOKEN_SKEW_MS));
            return Ok(tok);
        }
        if matches!(status, 400 | 401 | 403) {
            let err = json.get("error").and_then(Value::as_str).map_or_else(|| format!("HTTP {status}"), |e| e.chars().take(40).collect());
            return Err(TariffProviderError::new("auth", format!("Lumenaza-Partner-API lehnt die Zugangsdaten ab ({err}).")));
        }
        Err(TariffProviderError::new("api", format!("Lumenaza-Partner-API: Token-Abruf mit HTTP {status}.")))
    }

    async fn get(&self, path: &str, params: &[(&str, Option<String>)]) -> TpResult<Value> {
        let q: Vec<(&str, &str)> = params.iter().filter_map(|(k, v)| v.as_deref().filter(|v| !v.is_empty()).map(|v| (*k, v))).collect();
        let url = if q.is_empty() { format!("{}{path}", self.base) } else { format!("{}{path}?{}", self.base, form_urlencode(&q)) };
        let mut tok = self.token(false).await?;
        for attempt in 0..2 {
            let req = Request::get(url.clone(), self.timeout_ms)
                .follow()
                .header("Authorization", format!("Bearer {tok}"))
                .header("Accept", "application/json")
                .header("User-Agent", USER_AGENT);
            let (status, json) = self.call(req).await?;
            if status == 401 && attempt == 0 {
                tok = self.token(true).await?;
                continue;
            }
            if status == 401 || status == 403 {
                return Err(TariffProviderError::new("auth", format!("Lumenaza-Partner-API verweigert den Zugriff (HTTP {status}).")));
            }
            if status == 404 {
                return Err(TariffProviderError::new(
                    "no_contract",
                    "Lumenaza-Partner-API: Vertrag nicht gefunden (Nutzer-/Vertragsnummer prüfen).",
                ));
            }
            if status != 200 {
                let d = json
                    .as_ref()
                    .and_then(|j| j.get("detail"))
                    .and_then(Value::as_str)
                    .map(|d| format!(": {}", d.chars().take(160).collect::<String>()))
                    .unwrap_or_default();
                return Err(TariffProviderError::new("api", format!("Lumenaza-Partner-API antwortet mit HTTP {status}{d}.")));
            }
            return match json {
                Some(v) if !v.is_null() => Ok(v),
                _ => Err(TariffProviderError::new("format", "Lumenaza-Partner-API liefert kein JSON.")),
            };
        }
        Err(TariffProviderError::new("auth", "Lumenaza-Partner-API verweigert den Zugriff."))
    }

    fn contract_path(role: &str, user_id: &str, contract_id: &str, tail: &str) -> String {
        format!("/v3/{role}/{}/contracts/{}/{tail}", encode_uri_component(user_id), encode_uri_component(contract_id))
    }

    fn range_params(r: &Range) -> Vec<(&'static str, Option<String>)> {
        vec![
            ("start", r.start.clone()),
            ("end", r.end.clone()),
            ("aggregation_type", Some(r.aggregation.clone().unwrap_or_else(|| "raw".into()))),
            ("timezone", r.timezone.clone()),
        ]
    }

    /// EPEX Day-Ahead (€/MWh), `from` inklusiv / `to` exklusiv, UTC.
    pub async fn epex_day_ahead(&self, from: &str, to: &str, aggregation: Option<&str>) -> TpResult<Vec<EpexPoint>> {
        let json = self
            .get(
                "/v3/prices/epex_day_ahead/",
                &[("from", Some(from.into())), ("to", Some(to.into())), ("aggregation_type", Some(aggregation.unwrap_or("raw").into()))],
            )
            .await?;
        let list = json.as_array().ok_or_else(|| TariffProviderError::new("format", "Lumenaza-Partner-API: unerwartete Preisliste."))?;
        let mut out: Vec<EpexPoint> = list
            .iter()
            .filter_map(|p| {
                let ts = parse_ts(p.get("start_time"))?;
                let price = p.get("price").filter(|v| !v.is_null())?;
                let eur = js::number(Some(price));
                if !eur.is_finite() {
                    return None;
                }
                let end = parse_ts(p.get("end_time"));
                let d = end.filter(|e| *e > ts).map_or(900_000, |e| e - ts);
                Some(EpexPoint { ts, duration_ms: d, eur_mwh: eur, ct_kwh: js::round_plain(eur * 1000.0, 0) / 10000.0 })
            })
            .collect();
        out.sort_by_key(|p| p.ts);
        Ok(out)
    }

    /// Einspeisung (Wh) eines Erzeugervertrags.
    pub async fn producer_feed(&self, user_id: &str, contract_id: &str, r: &Range) -> TpResult<Vec<EnergyPoint>> {
        let j = self.get(&Self::contract_path("producers", user_id, contract_id, "feed/"), &Self::range_params(r)).await?;
        Ok(series(&j, "feed", "start", "end"))
    }

    /// Erzeugungsprognose (Wh).
    pub async fn producer_forecast(
        &self,
        user_id: &str,
        contract_id: &str,
        start: Option<String>,
        end: Option<String>,
    ) -> TpResult<Vec<EnergyPoint>> {
        let j = self.get(&Self::contract_path("producers", user_id, contract_id, "forecast/"), &[("start", start), ("end", end)]).await?;
        Ok(series(&j, "forecast_value", "start_time", "end_time"))
    }

    /// Güte der Live-Daten je Marktlokation.
    pub async fn producer_live_data_quality(
        &self,
        user_id: &str,
        contract_id: &str,
        start: Option<String>,
        end: Option<String>,
    ) -> TpResult<Value> {
        let j = self
            .get(&Self::contract_path("producers", user_id, contract_id, "live_data/quality/"), &[("start", start), ("end", end)])
            .await?;
        Ok(if j.is_array() { j } else { json!([]) })
    }

    /// Ausfallarbeit (Wh).
    pub async fn producer_outage_energy(&self, user_id: &str, contract_id: &str, r: &Range) -> TpResult<Vec<EnergyPoint>> {
        let j = self.get(&Self::contract_path("producers", user_id, contract_id, "outage_energy/"), &Self::range_params(r)).await?;
        Ok(series(&j, "energy", "start", "end"))
    }

    /// Anlagendaten.
    pub async fn producer_plant_data(&self, user_id: &str, contract_id: &str) -> TpResult<Value> {
        self.get(&Self::contract_path("producers", user_id, contract_id, "plant_data/"), &[]).await
    }

    /// Bezug (Wh) eines Verbrauchsvertrags.
    pub async fn consumer_supply(&self, user_id: &str, contract_id: &str, r: &Range) -> TpResult<Vec<EnergyPoint>> {
        let j = self.get(&Self::contract_path("consumers", user_id, contract_id, "supply/"), &Self::range_params(r)).await?;
        Ok(series(&j, "supply", "start", "end"))
    }
}
