//! MQTT-Wetter gegen die Node-Vektoren (reine Funktionen und Sitzungen ingest/_flush/start).
#![allow(clippy::unwrap_used)] // Testfälle

mod support;
use dvhub_forecast::env::initial_forecast_state;
use dvhub_forecast::mqtt_weather as mw;
use dvhub_vectors::Outcome;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use support::*;

const M: &str = "services/forecast/mqtt-weather.js";

fn payload(v: Option<&Value>) -> Option<Value> {
    match v {
        Some(Value::Object(o)) if o.contains_key("$bytes") => {
            let b = hex::decode(o["$bytes"].as_str().unwrap()).unwrap();
            Some(Value::String(String::from_utf8_lossy(&b).into_owned()))
        }
        Some(Value::Object(o)) if o.contains_key("$undefined") => None,
        other => other.cloned(),
    }
}

/// Abweichung von Node: `sr` ist das Mittel der Stunde bis `date`, die Zeile bekommt also den Wert der folgenden Stunde.
fn folgestunde<'a>(rows: impl Iterator<Item = &'a mut Value>) {
    let mut rows: Vec<&mut Value> = rows.filter(|r| r.get("ghi_wm2").is_some()).collect();
    let means: std::collections::BTreeMap<i64, Value> =
        rows.iter().filter_map(|r| Some((dvhub_forecast::js::ts_of(r.get("ts_utc"))?, r["ghi_wm2"].clone()))).collect();
    for r in &mut rows {
        let next = dvhub_forecast::js::ts_of(r.get("ts_utc")).and_then(|t| means.get(&(t + 3_600_000)));
        r["ghi_wm2"] = next.cloned().unwrap_or(Value::Null);
    }
}

#[test]
fn reine_funktionen_wie_node() {
    replay(M, "loxoneEpochToUnixMs", 5, |v| {
        let x = mw::loxone_epoch_to_unix_ms(payload(arg(v, 0)).as_ref());
        ok(if x.is_nan() { json!({ "$num": "NaN" }) } else { dvhub_forecast::js::jnum(x) })
    });
    replay(M, "parseNumeric", 16, |v| ok(dvhub_forecast::js::jopt(mw::parse_numeric(payload(arg(v, 0)).as_ref()))));
    replay(M, "topicSuffix", 5, |v| {
        ok(mw::topic_suffix(arg(v, 0).and_then(Value::as_str), arg(v, 1).and_then(Value::as_str).unwrap_or(""))
            .map_or(Value::Null, Value::String))
    });
    for v in load(M, "buildWeather4loxRows") {
        let Outcome::Returns(mut want) = v.outcome.clone() else { panic!("{}", v.src) };
        folgestunde(want.as_array_mut().unwrap().iter_mut());
        let got = Value::Array(mw::build_weather4lox_rows(payload(arg(&v, 0)).as_ref(), "mqtt", 48));
        assert!(dvhub_vectors::same(&want, &got), "{}: soll {want} ist {got}", v.src);
    }
    replay(M, "buildCustomNowcastRow", 3, |v| {
        ok(mw::build_custom_nowcast_row(arg(v, 0), arg(v, 1).and_then(Value::as_f64).unwrap(), "mqtt").unwrap_or(Value::Null))
    });
    replay(M, "buildRealizedObservedRow", 6, |v| {
        ok(mw::build_realized_observed_row(
            arg(v, 0).and_then(Value::as_str).unwrap(),
            arg(v, 1),
            arg(v, 2).and_then(Value::as_f64).unwrap(),
        )
        .unwrap_or(Value::Null))
    });
    replay(M, "resolveMqttWeatherConfig", 4, |v| ok(mw::resolve_mqtt_weather_config(arg(v, 0).unwrap()).to_json()));
}

struct FeedSink(Arc<Feed>, bool);

#[async_trait::async_trait]
impl mw::WeatherSink for FeedSink {
    async fn insert_weather(&self, row: &Value) -> Result<(), String> {
        match self.0.next_cb("store.insertWeather", std::slice::from_ref(row)) {
            Some(Err(e)) => Err(e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").into()),
            _ => Ok(()),
        }
    }
    async fn insert_observed_weather_batch(&self, rows: &[Value]) -> Option<Result<(), String>> {
        if !self.1 {
            return None;
        }
        Some(match self.0.next_cb("insertObservedWeatherBatch", &[Value::Array(rows.to_vec())]) {
            Some(Err(e)) => Err(e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").into()),
            _ => Ok(()),
        })
    }
}

#[tokio::test]
async fn sitzungen_wie_node() {
    let mut n = 0;
    for v in load(M, "createMqttWeather").iter().filter(|v| v.replayable()) {
        let mut all: Vec<_> = v.events.as_ref().unwrap().iter().flat_map(|e| e.ext.clone()).collect();
        // Nur die Stundenprognose von weather4lox; der eigene Messwert (`custom`) gilt für seine Stunde.
        let stunden = v.events.as_ref().unwrap().iter().any(|e| e.args.first().and_then(Value::as_str).is_some_and(|t| t.contains("/hfc")));
        folgestunde(all.iter_mut().filter_map(|x| match x {
            dvhub_vectors::Ext::Callback { label, args, .. } if stunden && label.ends_with("store.insertWeather") => args.first_mut(),
            _ => None,
        }));
        let feed = Feed::of(&all);
        let has_obs = arg(v, 1).and_then(|a| a.pointer("/store/insertObservedWeatherBatch")).is_some();
        let state = Arc::new(Mutex::new(initial_forecast_state(0)));
        let f2 = Arc::clone(&feed);
        let bump: dvhub_forecast::env::Bump = Arc::new(move || {
            f2.next_cb("bumpForecastVersion", &[]);
        });
        let w = mw::MqttWeather::new(feed_env(&feed), Arc::new(FeedSink(Arc::clone(&feed), has_obs)), Arc::clone(&state), bump);
        for e in v.events.as_ref().unwrap() {
            let a = |i: usize| e.args.get(i);
            let got = match e.method.as_str() {
                "ingest" => w.ingest(a(0).and_then(Value::as_str), payload(a(1)).as_ref()).map_or(Value::Null, Value::String),
                "_flush" => {
                    w.flush().await;
                    json!({ "$undefined": true })
                }
                "start" => {
                    w.start();
                    json!({ "$undefined": true })
                }
                "_raw" => w.raw_snapshot(),
                "close" => {
                    w.close();
                    json!({ "$undefined": true })
                }
                m => panic!("{m}"),
            };
            if let Outcome::Returns(want) = &e.outcome {
                let want = settle(want).unwrap();
                assert!(
                    dvhub_vectors::same(&strip_undefined(&want), &strip_undefined(&got)),
                    "{} {}: soll {want} ist {got}",
                    v.src,
                    e.method
                );
            }
            n += 1;
        }
        assert!(feed.mismatches.lock().unwrap().is_empty(), "{}: {:?}", v.src, feed.mismatches.lock().unwrap());
        assert!(
            feed.callbacks.lock().unwrap().is_empty(),
            "{}: übrig {:?}",
            v.src,
            feed.callbacks.lock().unwrap().iter().map(|x| &x.0).collect::<Vec<_>>()
        );
    }
    assert!(n >= 10, "{n}");
}

#[test]
fn broker_adresse() {
    assert_eq!(mw::parse_broker_url("mqtt://192.168.0.5:1883"), Some(("192.168.0.5".into(), 1883)));
    assert_eq!(mw::parse_broker_url("mqtt://user:pw@lox"), Some(("lox".into(), 1883)));
    assert_eq!(mw::parse_broker_url("tcp://[::1]:1884/x"), Some(("::1".into(), 1884)));
    assert_eq!(mw::parse_broker_url("mqtts://lox:8883"), None);
    assert_eq!(mw::parse_broker_url("lox:1883"), None);
}
