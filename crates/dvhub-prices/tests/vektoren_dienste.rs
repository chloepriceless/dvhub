//! Golden-Vektoren (Node 84694cce) der Dienst-Helfer: Anbieter-Takt (`index.js`), LUOX-Dienst, Day-Ahead-Abruf.
mod support;

use dvhub_prices::epex_fetch::{day_complete, epex_refresh_due};
use dvhub_prices::luox_service::{energy_data_category, settlement_due};
use dvhub_prices::tariff_tariff_provider::{DueInput, fetch_due, merge_test_settings, provider_credentials_complete};
use serde_json::{Value, json};
use support::{arg, ok, opt, replay};

const INDEX: &str = "services/tariff-provider/index.js";
const LUOX: &str = "services/tariff-provider/luox-service.js";
const EPEX: &str = "epex-fetch.js";

fn i(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_f64).unwrap_or(0.0) as i64
}

#[test]
fn anbieter_takt_wie_node() {
    replay(INDEX, "fetchDue", 10, |v| {
        let a = arg(v, 0);
        let d = DueInput {
            now_ms: i(opt(a, "nowMs")),
            last_attempt_ms: i(opt(a, "lastAttemptMs")),
            last_success_ms: i(opt(a, "lastSuccessMs")),
            failures: i(opt(a, "failures")) as u32,
            auth_blocked_until_ms: i(opt(a, "authBlockedUntilMs")),
            has_tomorrow: opt(a, "hasTomorrow") == Some(&Value::Bool(true)),
            minute_of_day: i(opt(a, "minuteOfDay")),
            publish_minute: i(opt(a, "publishMinute")),
        };
        ok(json!(fetch_due(&d)))
    });
    replay(INDEX, "mergeTestSettings", 2, |v| ok(merge_test_settings(arg(v, 0).unwrap_or(&json!({})), arg(v, 1).unwrap_or(&json!({})))));
    replay(INDEX, "providerCredentialsComplete", 3, |v| ok(json!(provider_credentials_complete(arg(v, 0).unwrap_or(&json!({}))))));
}

#[test]
fn luox_dienst_helfer_wie_node() {
    replay(LUOX, "energyDataCategory", 3, |v| ok(json!(energy_data_category(arg(v, 0).and_then(Value::as_str)))));
    replay(LUOX, "settlementDue", 6, |v| {
        let a = arg(v, 0);
        ok(json!(settlement_due(
            opt(a, "enabled") == Some(&Value::Bool(true)),
            opt(a, "todayLocal").and_then(Value::as_str).unwrap_or(""),
            i(opt(a, "minuteOfDay")),
            opt(a, "lastSuccessDate").and_then(Value::as_str),
            i(opt(a, "lastAttemptMs")),
            i(opt(a, "nowMs")),
        )))
    });
}

#[test]
fn day_ahead_takt_und_vollstaendigkeit_wie_node() {
    replay(EPEX, "dayComplete", 8, |v| {
        let rows = arg(v, 0).and_then(Value::as_array).cloned().unwrap_or_default();
        let tz = arg(v, 2).and_then(Value::as_str).unwrap_or("Europe/Berlin");
        ok(json!(day_complete(&rows, arg(v, 1).and_then(Value::as_str).unwrap_or(""), tz)))
    });
    replay(EPEX, "epexRefreshDue", 11, |v| {
        let state = arg(v, 0).and_then(|s| s.get("epex"));
        ok(json!(epex_refresh_due(state, arg(v, 1).unwrap_or(&json!({})), i(arg(v, 2)))))
    });
}
