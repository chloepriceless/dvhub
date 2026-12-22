//! Viertelstundenpreise aus der offiziellen Tibber-API (Node `services/tariff-provider/tibber-client.js` @84694cce).
//!
//! `priceInfo(resolution: QUARTER_HOURLY)` mit today/tomorrow; `total` ist der Endpreis je kWh (Euro).

use crate::common::{Point, Slot, TariffProviderError, TpResult, points_to_slots, post_json};
use crate::fetch::Fetch;
use crate::js::{self, truthy};
use serde_json::{Value, json};

pub const TIBBER_API_URL: &str = "https://api.tibber.com/v1-beta/gql";

pub const TIBBER_PRICE_QUERY: &str = "query DvhubTibberPrices {
  viewer {
    homes {
      id
      appNickname
      currentSubscription {
        status
        priceInfo(resolution: QUARTER_HOURLY) {
          today { startsAt total energy tax currency }
          tomorrow { startsAt total energy tax currency }
        }
      }
    }
  }
}";

/// Ergebnis eines Abrufs.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderPrices {
    pub provider: &'static str,
    pub account: Value,
    pub slots: Vec<Slot>,
}

impl ProviderPrices {
    pub fn to_json(&self) -> Value {
        json!({ "provider": self.provider, "account": self.account, "slots": self.slots.iter().map(Slot::to_json).collect::<Vec<_>>() })
    }
}

fn arr_len(v: Option<&Value>) -> usize {
    v.and_then(Value::as_array).map_or(0, Vec::len)
}

fn pick_home<'a>(homes: &'a [Value], home_id: &str) -> TpResult<Option<&'a Value>> {
    if !home_id.is_empty() {
        return homes.iter().find(|h| h.get("id").and_then(Value::as_str) == Some(home_id)).map(Some).ok_or_else(|| {
            TariffProviderError::new("no_contract", "Das eingetragene Tibber-Zuhause (Home-ID) gibt es in diesem Konto nicht.")
        });
    }
    let with_prices = homes.iter().find(|h| {
        let pi = h.get("currentSubscription").and_then(|s| s.get("priceInfo"));
        arr_len(pi.and_then(|p| p.get("today"))) + arr_len(pi.and_then(|p| p.get("tomorrow"))) > 0
    });
    Ok(with_prices.or_else(|| homes.iter().find(|h| truthy(h.get("currentSubscription")))).or_else(|| homes.first()))
}

fn unauth_text(e: &Value) -> bool {
    let code =
        e.get("extensions").and_then(|x| x.get("code")).filter(|c| truthy(Some(c))).map(|c| js::to_js_string(Some(c))).unwrap_or_default();
    let msg = e.get("message").filter(|c| truthy(Some(c))).map(|c| js::to_js_string(Some(c))).unwrap_or_default();
    let t = format!("{code} {msg}").to_lowercase();
    ["unauthenticated", "unauthorized", "unauthorised", "invalid token"].iter().any(|k| t.contains(k))
}

/// `fetchTibberPrices({token, homeId})`.
pub async fn fetch_tibber_prices(fetch: &dyn Fetch, token: &str, home_id: &str) -> TpResult<ProviderPrices> {
    if token.is_empty() {
        return Err(TariffProviderError::new("auth", "Kein Tibber-Zugangsschlüssel eingetragen."));
    }
    let auth = format!("Bearer {token}");
    let body = js::stringify(&json!({ "query": TIBBER_PRICE_QUERY }));
    let (status, json) = post_json(
        fetch,
        TIBBER_API_URL,
        &[("Content-Type", "application/json"), ("Authorization", &auth), ("User-Agent", "DVhub (https://dvhub.online)")],
        body,
    )
    .await?;
    let errors: &[Value] = json.get("errors").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    if status == 401 || status == 403 || errors.iter().any(unauth_text) {
        return Err(TariffProviderError::new("auth", "Tibber lehnt den Zugangsschlüssel ab."));
    }
    if status >= 500 {
        return Err(TariffProviderError::new("api", format!("Tibber antwortet mit HTTP {status}.")));
    }
    if !truthy(json.get("data")) && !errors.is_empty() {
        let m = errors[0].get("message").filter(|c| truthy(Some(c))).map(|c| js::to_js_string(Some(c))).unwrap_or_default();
        return Err(TariffProviderError::new("api", format!("Tibber-Fehler: {}", m.chars().take(200).collect::<String>())));
    }
    if status >= 400 {
        return Err(TariffProviderError::new("api", format!("Tibber antwortet mit HTTP {status}.")));
    }
    let homes = json
        .get("data")
        .and_then(|d| d.get("viewer"))
        .and_then(|v| v.get("homes"))
        .and_then(Value::as_array)
        .ok_or_else(|| TariffProviderError::new("format", "Unerwartete Antwort von Tibber."))?;
    if homes.is_empty() {
        return Err(TariffProviderError::new("no_contract", "Im Tibber-Konto ist kein Zuhause angelegt."));
    }
    let home = pick_home(homes, home_id)?;
    let sub = home.and_then(|h| h.get("currentSubscription")).filter(|s| truthy(Some(s)));
    let (Some(home), Some(sub)) = (home, sub) else {
        return Err(TariffProviderError::new("no_contract", "Kein aktiver Tibber-Stromvertrag in diesem Konto."));
    };
    let pi = sub.get("priceInfo");
    let raw: Vec<&Value> = ["today", "tomorrow"]
        .iter()
        .flat_map(|k| pi.and_then(|p| p.get(*k)).and_then(Value::as_array).map_or(&[][..], Vec::as_slice))
        .filter(|p| truthy(Some(p)))
        .collect();
    if let Some(f) = raw.iter().find(|p| truthy(p.get("currency")) && p.get("currency").and_then(Value::as_str) != Some("EUR")) {
        return Err(TariffProviderError::new(
            "format",
            format!("Tibber liefert Preise in {}; DVhub rechnet nur in Euro.", js::to_js_string(f.get("currency"))),
        ));
    }
    let points: Vec<Point> = raw
        .iter()
        .filter(|p| truthy(p.get("startsAt")) && js::number(p.get("total")).is_finite())
        .map(|p| Point {
            ts: p.get("startsAt").cloned().unwrap_or(Value::Null),
            ct_kwh: js::round_plain(js::number(p.get("total")) * 100.0 * 10000.0, 0) / 10000.0,
        })
        .collect();
    let or_null = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
    Ok(ProviderPrices {
        provider: "tibber",
        account: json!({ "homeId": or_null(home.get("id")), "label": or_null(home.get("appNickname")), "status": or_null(sub.get("status")) }),
        slots: points_to_slots(&points),
    })
}
