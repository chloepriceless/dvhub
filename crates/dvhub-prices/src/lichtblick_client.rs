//! Viertelstundenpreise „ÖkoStrom Dynamic“ über das Backend der LichtBlick-App
//! (Node `services/tariff-provider/lichtblick-client.js` @84694cce).
//!
//! Login Azure AD B2C (ROPC, Refresh-Token rotiert), Daten über Apollo-GraphQL. Tokens und Vertragsnummer liegen im
//! Datenverzeichnis (0600), gebunden an E-Mail und Passwort.

use crate::common::{Point, TariffProviderError, TpResult, add_days_to_date, local_date_of, local_midnight, points_to_slots, post_json};
use crate::fetch::Fetch;
use crate::js::{self, form_urlencode, truthy};
use crate::tibber_client::ProviderPrices;
use crate::token_cache::{binding_for, load_bound_cache, write_cache};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const B2C_TOKEN_URL: &str = "https://anmelden.lichtblick.de/lichtblickitb2cprod.onmicrosoft.com/oauth2/v2.0/token?p=b2c_1a_ropc_signin";
pub const B2C_CLIENT_ID: &str = "c6079bc3-9572-4da7-abb7-b69694239976";
pub const B2C_SCOPE: &str = "openid offline_access profile https://lichtblickitb2cprod.onmicrosoft.com/graph-gateway/app-backend.access https://lichtblickitb2cprod.onmicrosoft.com/graph-gateway/service-view.access";
pub const GRAPH_URL: &str = "https://graph.lichtblick.de/";
const TIME_ZONE: &str = "Europe/Berlin";

pub const SELECTABLE_CONTRACTS: &str = "query SelectableContracts {
  b2cCustomer {
    __typename id
    appSelectableContracts {
      __typename
      contracts { __typename b2cContractId productName category }
    }
  }
}";

pub const ENERGY_PRICE_CURVES: &str = "query EnergyPriceCurves($contractId: Int!, $startToday: DateTime!, $endToday: DateTime!,
                        $startTomorrow: DateTime!, $endTomorrow: DateTime!) {
  todayPriceCurves: energyPriceCurves(input: { powerCloudContractId: $contractId,
    priceCurveAggregation: DAY, start: $startToday, end: $endToday }) {
    __typename ...EnergyPriceCurvesFragment }
  tomorrowPriceCurves: energyPriceCurves(input: { powerCloudContractId: $contractId,
    priceCurveAggregation: DAY, start: $startTomorrow, end: $endTomorrow }) {
    __typename ...EnergyPriceCurvesFragment }
}
fragment EnergyPriceCurvesFragment on EnergyPriceCurvesPayload {
  __typename
  energyPriceCurvesResponse {
    __typename
    energyPricesInCents { __typename valueInCents time }
    averagePriceInCents
  }
}";

/// Uhr (`now()`).
pub type Now<'a> = &'a (dyn Fn() -> i64 + Send + Sync);

fn s(v: Option<&Value>) -> String {
    v.filter(|x| truthy(Some(x))).map(|x| js::to_js_string(Some(x))).unwrap_or_default()
}

async fn b2c_token(fetch: &dyn Fetch, fields: &[(&str, &str)]) -> TpResult<Value> {
    let mut pairs = vec![("client_id", B2C_CLIENT_ID), ("scope", B2C_SCOPE)];
    pairs.extend_from_slice(fields);
    let (status, json) =
        post_json(fetch, B2C_TOKEN_URL, &[("Content-Type", "application/x-www-form-urlencoded")], form_urlencode(&pairs)).await?;
    if truthy(json.get("access_token")) {
        return Ok(json);
    }
    let err = s(json.get("error"));
    let what = if err.is_empty() { format!("HTTP {status}") } else { err.clone() };
    if matches!(err.as_str(), "invalid_grant" | "invalid_request" | "access_denied") || status == 400 || status == 401 {
        return Err(TariffProviderError::new("auth", format!("LichtBlick-Anmeldung abgelehnt ({what}).")));
    }
    Err(TariffProviderError::new("api", format!("LichtBlick-Anmeldung fehlgeschlagen ({what}).")))
}

struct Login<'a> {
    email: &'a str,
    password: &'a str,
    cache_file: Option<&'a Path>,
    fetch: &'a dyn Fetch,
    now: Now<'a>,
}

async fn access_token(l: &Login<'_>, force_refresh: bool) -> TpResult<(String, Value)> {
    let cached = match l.cache_file {
        Some(f) => load_bound_cache(f, l.email, l.password).await,
        None => None,
    };
    if !force_refresh
        && let Some(c) = &cached
        && truthy(c.get("accessToken"))
        && js::number(c.get("expiresAt")) > ((l.now)() + 60_000) as f64
    {
        return Ok((s(c.get("accessToken")), c.clone()));
    }
    let mut tok = None;
    if let Some(rt) = cached.as_ref().and_then(|c| c.get("refreshToken")).filter(|x| truthy(Some(x))) {
        let rt = js::to_js_string(Some(rt));
        match b2c_token(l.fetch, &[("grant_type", "refresh_token"), ("refresh_token", &rt)]).await {
            Ok(t) => tok = Some(t),
            Err(e) if e.code == "network" => return Err(e),
            Err(_) => {}
        }
    }
    let tok = match tok {
        Some(t) => t,
        None => b2c_token(l.fetch, &[("grant_type", "password"), ("username", l.email), ("password", l.password)]).await?,
    };
    let mut next = match binding_for(l.email, l.password, cached.as_ref()).await {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    let expires_in = {
        let e = tok.get("expires_in").filter(|x| truthy(Some(x)));
        if e.is_some() { js::number(e) } else { 3600.0 }
    };
    next.insert("accessToken".into(), tok.get("access_token").cloned().unwrap_or(Value::Null));
    let refresh = tok
        .get("refresh_token")
        .filter(|x| truthy(Some(x)))
        .or_else(|| cached.as_ref().and_then(|c| c.get("refreshToken")).filter(|x| truthy(Some(x))))
        .cloned()
        .unwrap_or(Value::Null);
    next.insert("refreshToken".into(), refresh);
    next.insert("expiresAt".into(), js::jnum((l.now)() as f64 + expires_in * 1000.0));
    let keep = |k: &str| cached.as_ref().and_then(|c| c.get(k)).cloned().unwrap_or(Value::Null);
    next.insert("contractId".into(), keep("contractId"));
    next.insert("productName".into(), keep("productName"));
    let next = Value::Object(next);
    if let Some(f) = l.cache_file {
        write_cache(f, &next).map_err(|e| TariffProviderError::new("api", e.to_string()))?;
    }
    Ok((s(next.get("accessToken")), next))
}

async fn gql(fetch: &dyn Fetch, token: &str, query: &str, variables: Option<Value>, op: &str) -> TpResult<Value> {
    let mut body = Map::new();
    body.insert("query".into(), Value::from(query));
    if let Some(v) = variables {
        body.insert("variables".into(), v);
    }
    body.insert("operationName".into(), Value::from(op));
    let auth = format!("Bearer {token}");
    let (status, json) = post_json(
        fetch,
        GRAPH_URL,
        &[
            ("Content-Type", "application/json"),
            ("Authorization", &auth),
            ("apollographql-client-name", "lichtblick-app-android"),
            ("apollographql-client-version", "3.9.0"),
        ],
        js::stringify(&Value::Object(body)),
    )
    .await?;
    let errors: &[Value] = json.get("errors").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let unauth = status == 401
        || errors.iter().any(|e| {
            let c = s(e.get("extensions").and_then(|x| x.get("code"))).to_lowercase();
            c.contains("unauthenticated") || c.contains("auth_not_authenticated")
        });
    if unauth {
        return Err(TariffProviderError::new("auth_token", "LichtBlick lehnt das Token ab."));
    }
    match json.get("data").filter(|d| truthy(Some(d))) {
        Some(d) => Ok(d.clone()),
        None if !errors.is_empty() => {
            let m: String = s(errors[0].get("message")).chars().take(200).collect();
            let c = s(errors[0].get("extensions").and_then(|x| x.get("code")));
            Err(TariffProviderError::new("api", format!("LichtBlick-Fehler: {m} [{c}]")))
        }
        None => Err(TariffProviderError::new(
            if status >= 400 { "api" } else { "format" },
            format!("Unerwartete Antwort von LichtBlick (HTTP {status})."),
        )),
    }
}

fn curve_points(day: Option<&Value>) -> Vec<Point> {
    let Some(list) =
        day.and_then(|d| d.get("energyPriceCurvesResponse")).and_then(|r| r.get("energyPricesInCents")).and_then(Value::as_array)
    else {
        return Vec::new();
    };
    list.iter()
        .filter(|p| {
            truthy(Some(p))
                && p.get("time").and_then(Value::as_str).is_some_and(|t| !t.starts_with("0001-"))
                && js::number(p.get("valueInCents")).is_finite()
        })
        .map(|p| Point { ts: p.get("time").cloned().unwrap_or(Value::Null), ct_kwh: js::number(p.get("valueInCents")) })
        .collect()
}

fn positive_int(v: Option<&Value>) -> Option<i64> {
    let x = v?.as_f64()?;
    (x.fract() == 0.0 && x.is_finite()).then_some(x as i64)
}

/// `fetchLichtblickPrices({email, password, contractId, cacheFile, now})`.
pub async fn fetch_lichtblick_prices(
    fetch: &dyn Fetch,
    email: &str,
    password: &str,
    contract_id: Option<&Value>,
    cache_file: Option<&Path>,
    now: Now<'_>,
) -> TpResult<ProviderPrices> {
    if email.is_empty() || password.is_empty() {
        return Err(TariffProviderError::new("auth", "E-Mail und Passwort der LichtBlick-App fehlen."));
    }
    let l = Login { email, password, cache_file, fetch, now };
    let (mut token, mut cache) = access_token(&l, false).await?;

    macro_rules! with_token {
        ($call:expr) => {{
            match $call(token.clone()).await {
                Err(e) if e.code == "auth_token" => {
                    let (t, c) = access_token(&l, true).await?;
                    token = t;
                    cache = c;
                    match $call(token.clone()).await {
                        Err(again) if again.code == "auth_token" => {
                            Err(TariffProviderError::new("auth", "LichtBlick lehnt den Zugriff ab."))
                        }
                        other => other,
                    }
                }
                other => other,
            }
        }};
    }

    let mut id = positive_int(contract_id).filter(|x| *x > 0).or_else(|| positive_int(cache.get("contractId")));
    let mut label = cache.get("productName").cloned().unwrap_or(Value::Null);
    if id.is_none() {
        let data = with_token!(|t: String| async move { gql(fetch, &t, SELECTABLE_CONTRACTS, None, "SelectableContracts").await })?;
        let contracts = data
            .get("b2cCustomer")
            .and_then(|c| c.get("appSelectableContracts"))
            .and_then(|a| a.get("contracts"))
            .and_then(Value::as_array);
        let power: Vec<&Value> = contracts
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter(|c| c.get("category").and_then(Value::as_str) == Some("POWER") && positive_int(c.get("b2cContractId")).is_some())
            .collect();
        let Some(first) = power.first() else {
            return Err(TariffProviderError::new("no_contract", "Kein Strom-Vertrag im LichtBlick-Konto gefunden."));
        };
        id = positive_int(first.get("b2cContractId"));
        label = first.get("productName").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
        if let Some(f) = cache_file {
            let mut c = match &cache {
                Value::Object(m) => m.clone(),
                _ => Map::new(),
            };
            c.insert("contractId".into(), js::jopt(id.map(|x| x as f64)));
            c.insert("productName".into(), label.clone());
            let _ = write_cache(f, &Value::Object(c));
        }
    }
    let id = id.unwrap_or(0);
    let today = local_date_of(now(), TIME_ZONE);
    let tomorrow = add_days_to_date(&today, 1).unwrap_or_default();
    let day_after = add_days_to_date(&today, 2).unwrap_or_default();
    let mid = |d: &str| local_midnight(d, TIME_ZONE).map(|x| x.1).unwrap_or_default();
    let vars = json!({
        "contractId": id,
        "startToday": mid(&today),
        "endToday": mid(&tomorrow),
        "startTomorrow": mid(&tomorrow),
        "endTomorrow": mid(&day_after),
    });
    let data = with_token!(|t: String| {
        let vars = vars.clone();
        async move { gql(fetch, &t, ENERGY_PRICE_CURVES, Some(vars), "EnergyPriceCurves").await }
    })?;
    let mut pts = curve_points(data.get("todayPriceCurves"));
    pts.extend(curve_points(data.get("tomorrowPriceCurves")));
    let _ = &cache;
    Ok(ProviderPrices { provider: "lichtblick", account: json!({ "contractId": id, "label": label }), slots: points_to_slots(&pts) })
}
