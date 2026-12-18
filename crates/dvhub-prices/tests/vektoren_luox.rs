//! Golden-Vektoren (Node 84694cce) für LUOX-Portal, LUOX-Daten, LUOX-Endpreis, XLSX-Leser, Preisstatistik, Tibber.
mod support;

use dvhub_prices::common::TariffProviderError;
use dvhub_prices::fetch::{Response, ScriptedFetch};
use dvhub_prices::{luox_client, luox_data, luox_pricing, price_stats, tibber_client, xlsx_lite};
use serde_json::{Value, json};
use support::{Got, arg, ok, opt, replay};

const CLIENT: &str = "services/tariff-provider/luox-client.js";
const DATA: &str = "services/tariff-provider/luox-data.js";
const PRICING: &str = "services/tariff-provider/luox-pricing.js";
const XLSX: &str = "services/tariff-provider/xlsx-lite.js";
const STATS: &str = "services/tariff-provider/price-stats.js";
const BERLIN: &str = "Europe/Berlin";

fn err(e: TariffProviderError) -> Option<Got> {
    Some(Got::Throws(format!("{}: {}", e.code, e.message)))
}

/// Node-Fehler `{code, message}` muss genau passen (nicht nur „wirft“).
fn same_error(v: &dvhub_vectors::Vector, got: &Result<Value, TariffProviderError>) {
    if let (dvhub_vectors::Outcome::Throws(t), Err(e)) = (&v.outcome, got) {
        let want = t.get("$error").unwrap_or(t);
        assert_eq!(want.get("code").and_then(Value::as_str), Some(e.code.as_str()), "{}", v.src);
        assert_eq!(want.get("message").and_then(Value::as_str), Some(e.message.as_str()), "{}", v.src);
    }
}

fn run(v: &dvhub_vectors::Vector, r: Result<Value, TariffProviderError>) -> Option<Got> {
    same_error(v, &r);
    match r {
        Ok(x) => ok(x),
        Err(e) => err(e),
    }
}

fn bytes(v: Option<&Value>) -> Vec<u8> {
    v.and_then(|b| b.get("$bytes")).and_then(Value::as_str).and_then(|h| hex::decode(h).ok()).unwrap_or_default()
}

fn map_json(pairs: Vec<(String, Value)>) -> Value {
    json!({ "$map": pairs.into_iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>() })
}

#[test]
fn luox_client_reine_helfer() {
    replay(CLIENT, "assertReadOnlyPath", 20, |v| {
        let p = arg(v, 0).and_then(Value::as_str).unwrap_or("");
        run(v, luox_client::assert_read_only_path(p).map(Value::from))
    });
    replay(CLIENT, "extractCsrf", 5, |v| {
        ok(luox_client::extract_csrf(arg(v, 0).and_then(Value::as_str).unwrap_or("")).map_or(Value::Null, Value::from))
    });
    replay(CLIENT, "jwtExp", 11, |v| {
        ok(luox_client::jwt_exp(arg(v, 0).and_then(Value::as_str).unwrap_or("")).map_or(Value::Null, dvhub_prices::js::jnum))
    });
    replay(CLIENT, "parseSetCookies", 2, |v| {
        let list: Vec<String> = support::callback_result(v, "0.getSetCookie")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let joined = support::callback_result(v, "0.get").and_then(Value::as_str);
        let r = luox_client::parse_set_cookies(&list, joined);
        ok(map_json(r.into_iter().map(|(k, x)| (k, Value::from(x))).collect()))
    });
}

#[test]
fn luox_data_wie_node() {
    replay(DATA, "parseLuoxLocalTimes", 1, |v| {
        let list: Vec<Option<&Value>> = arg(v, 0).and_then(Value::as_array).map(|a| a.iter().map(Some).collect()).unwrap_or_default();
        let r = luox_data::parse_luox_local_times(&list, opt(arg(v, 1), "defaultDate").and_then(Value::as_str), BERLIN);
        ok(Value::Array(r.into_iter().map(|x| x.map_or(Value::Null, Value::from)).collect()))
    });
    replay(DATA, "luoxDayAheadRows", 11, |v| {
        let now = opt(arg(v, 1), "now").and_then(Value::as_i64).unwrap_or(0);
        run(v, luox_data::luox_day_ahead_rows(arg(v, 0).unwrap_or(&Value::Null), now, BERLIN).map(|d| d.to_json()))
    });
    replay(DATA, "parseEnergyData", 3, |v| {
        run(
            v,
            luox_data::parse_energy_data(arg(v, 0).unwrap_or(&Value::Null), BERLIN)
                .map(|r| Value::Array(r.iter().map(|x| x.to_json()).collect())),
        )
    });
    replay(DATA, "summarizeContracts", 3, |v| ok(luox_data::summarize_contracts(arg(v, 0).unwrap_or(&Value::Null))));
    replay(DATA, "pickContract", 8, |v| {
        let kind = arg(v, 1).and_then(Value::as_str).unwrap_or("");
        let id = arg(v, 2).and_then(Value::as_str).unwrap_or("");
        run(v, luox_data::pick_contract(arg(v, 0).unwrap_or(&Value::Null), kind, id))
    });
    replay(DATA, "parseSettlementRows", 4, |v| {
        let table = arg(v, 0).and_then(Value::as_array).cloned().unwrap_or_default();
        run(v, luox_data::parse_settlement_rows(&table, BERLIN).map(|s| s.to_json()))
    });
    replay(DATA, "parseSettlementXlsx", 2, |v| run(v, luox_data::parse_settlement_xlsx(&bytes(arg(v, 0)), BERLIN).map(|s| s.to_json())));
}

#[test]
fn luox_endpreis_wie_node() {
    replay(PRICING, "extractLuoxTariff", 6, |v| {
        let date = opt(arg(v, 1), "date").and_then(Value::as_str).unwrap_or("");
        ok(luox_pricing::extract_luox_tariff(arg(v, 0).unwrap_or(&Value::Null), date))
    });
    replay(PRICING, "luoxEndCustomerGrossCtKwh", 90, |v| {
        ok(luox_pricing::luox_end_customer_gross_ct_kwh(arg(v, 0), arg(v, 1).unwrap_or(&Value::Null))
            .map_or(Value::Null, dvhub_prices::js::jnum))
    });
}

#[test]
fn xlsx_leser_wie_node() {
    let max = |v: &dvhub_vectors::Vector| {
        opt(arg(v, 1), "maxEntryBytes").and_then(Value::as_u64).map_or(xlsx_lite::DEFAULT_MAX_ENTRY_BYTES, |n| n as usize)
    };
    replay(XLSX, "readZipEntries", 4, |v| {
        let r = xlsx_lite::read_zip_entries(&bytes(arg(v, 0)), max(v))
            .map(|e| map_json(e.into_iter().map(|(k, b)| (k, json!({"$bytes": hex::encode(b), "type": "Buffer"}))).collect()));
        run(v, r)
    });
    replay(XLSX, "readXlsxRows", 3, |v| {
        run(v, xlsx_lite::read_xlsx_rows(&bytes(arg(v, 0)), max(v)).map(|rows| Value::Array(rows.into_iter().map(Value::Array).collect())))
    });
}

#[test]
fn preisstatistik_wie_node() {
    replay(STATS, "clampStatsDays", 6, |v| ok(json!(price_stats::clamp_stats_days(arg(v, 0)))));
    replay(STATS, "pairProviderWithMarket", 3, |v| {
        let a = arg(v, 0).and_then(Value::as_array).cloned().unwrap_or_default();
        let b = arg(v, 1).and_then(Value::as_array).cloned().unwrap_or_default();
        ok(price_stats::pairs_json(&price_stats::pair_provider_with_market(&a, &b)))
    });
    replay(STATS, "computeProviderPriceStats", 8, |v| {
        let pairs = price_stats::pairs_from_json(arg(v, 0).unwrap_or(&Value::Null));
        ok(price_stats::compute_provider_price_stats(
            &pairs,
            opt(arg(v, 1), "vatPct"),
            opt(arg(v, 1), "priceBasis").and_then(Value::as_str),
        ))
    });
}

#[tokio::test]
async fn tibber_ohne_schluessel_wirft_auth() {
    let vs = support::load("services/tariff-provider/tibber-client.js", "fetchTibberPrices");
    assert_eq!(vs.len(), 1);
    let f = ScriptedFetch::always(Response::new(500, Vec::new()));
    let token = opt(arg(&vs[0], 0), "token").and_then(Value::as_str).unwrap_or("");
    let r = tibber_client::fetch_tibber_prices(&f, token, "").await.map(|p| p.to_json());
    same_error(&vs[0], &r);
    assert!(r.is_err());
    assert!(f.calls().is_empty(), "ohne Schlüssel kein Abruf");
}
