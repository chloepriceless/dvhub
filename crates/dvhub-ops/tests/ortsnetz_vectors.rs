//! Ortsnetz wie Node @84694cce (`tools/node-vectors/ortsnetz.mjs`): Nutzlast, Frische der Netzspannung, Ticks mit
//! gestelltem Sendeweg (Ergebnis, Status, gesendete Anfragen, Protokoll), dazu die drei Routen.

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use dvhub_core::http::RouteTable;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::notifications::{OutPost, Poster};
use dvhub_ops::ortsnetz::{Measure, Ortsnetz, build_payload, fresh_grid_voltage};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

fn vectors() -> Value {
    serde_json::from_str(include_str!("../testdata/ortsnetz-vectors.json")).expect("json")
}

fn opt(v: &Value, k: &str) -> Option<Value> {
    v.get(k).cloned()
}

#[test]
fn nutzlast_und_frische_wie_node() {
    let v = vectors();
    for c in v["payloadCases"].as_array().expect("a") {
        let i = &c["input"];
        let m = Measure {
            now_ms: i["nowMs"].as_i64().expect("now"),
            latitude: opt(i, "latitude"),
            longitude: opt(i, "longitude"),
            l1: opt(i, "l1"),
            l2: opt(i, "l2"),
            l3: opt(i, "l3"),
            frequency_hz: opt(i, "frequencyHz"),
            plant_kwp: i["plantKwp"].as_f64(),
            pv_forecast_kwh: i["pvForecastKwh"].as_f64(),
            model: i["model"].as_str().map(str::to_string),
            version: i["version"].as_str().map(str::to_string),
        };
        let got = match build_payload(&m) {
            Ok(p) => json!({ "ok": true, "payload": p }),
            Err(r) => json!({ "ok": false, "reason": r }),
        };
        assert_eq!(got, c["out"], "Nutzlast {i}");
    }
    let now = v["now"].as_i64().expect("now");
    for c in v["gvCases"].as_array().expect("a") {
        let got = match fresh_grid_voltage(&c["gv"], now) {
            Ok(g) => {
                let mut o = json!({ "ok": true, "l1": g["l1"], "l2": g.get("l2").cloned().unwrap_or(Value::Null), "l3": g.get("l3").cloned().unwrap_or(Value::Null), "frequencyHz": g.get("frequencyHz").cloned().unwrap_or(Value::Null), "updatedAt": g["updatedAt"] });
                if let Some(s) = g.get("source") {
                    o["source"] = s.clone();
                }
                o
            }
            Err((r, e)) => {
                let mut o = json!({ "ok": false, "reason": r });
                if let Some(e) = e {
                    o["error"] = json!(e);
                }
                o
            }
        };
        // Node lässt fehlende Phasen als `undefined` weg.
        let mut want = c["out"].clone();
        for k in ["l2", "l3"] {
            if want["ok"] == true && want.get(k).is_none() {
                want[k] = Value::Null;
            }
        }
        assert_eq!(got, want, "Frische {}", c["gv"]);
    }
}

#[derive(Default)]
struct FakePost(Mutex<VecDeque<Result<(u16, String), String>>>, Mutex<Vec<OutPost>>);
#[async_trait]
impl Poster for FakePost {
    async fn post(&self, p: OutPost) -> Result<(u16, String), String> {
        self.1.lock().expect("l").push(p);
        self.0.lock().expect("l").pop_front().unwrap_or_else(|| Err("leer".into()))
    }
}

fn mk(dir: &std::path::Path, now: i64) -> (Ctx, Arc<FakeClock>) {
    std::fs::create_dir_all(dir).expect("dir");
    std::fs::write(dir.join("package.json"), r#"{"version":"1.1.0-dev"}"#).expect("pkg");
    let clock = Arc::new(FakeClock::new(now));
    (Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock.clone(), Paths::for_tests(dir)), clock)
}

fn set_cfg(ctx: &Ctx, cfg: &Value) {
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg.clone();
    ctx.config.publish(l);
}

#[tokio::test]
async fn ticks_wie_node() {
    let v = vectors();
    let dir = std::env::temp_dir().join(format!("dvhub-p16-ortsnetz-{}", std::process::id()));
    let (ctx, clock) = mk(&dir, v["now"].as_i64().expect("now"));
    let gv = ctx.state.writer(Slice::GridVoltage).expect("gv");
    let post = Arc::new(FakePost::default());
    let on = Ortsnetz::new(ctx.clone(), post.clone());
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c2 = calls.clone();
    on.set_pv_today(Arc::new(move |_c: &Ctx| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Some(7.256)
    }));
    for s in v["steps"].as_array().expect("a") {
        let name = s["name"].as_str().expect("n");
        set_cfg(&ctx, &s["cfg"]);
        gv.set(s["gv"].clone());
        clock.set(s["now"].as_i64().expect("now"));
        for a in s["answers"].as_array().expect("a") {
            let r = match a.get("error") {
                Some(e) => Err(e.as_str().expect("e").to_string()),
                None => Ok((a["status"].as_u64().expect("s") as u16, a.get("body").map_or(String::new(), Value::to_string))),
            };
            post.0.lock().expect("l").push_back(r);
        }
        let before = post.1.lock().expect("l").len();
        let ev_before = ctx.events.recent(1000).len();
        let r = on.tick().await;
        assert_eq!(r, s["result"], "{name}: Ergebnis");
        assert_eq!(Value::Object(on.status()), s["status"], "{name}: Status");
        let sent: Vec<Value> = post.1.lock().expect("l")[before..]
            .iter()
            .map(|p| {
                let h: serde_json::Map<String, Value> = p.headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                json!({ "url": p.url, "method": p.method, "headers": h, "body": serde_json::from_slice::<Value>(&p.body).expect("b") })
            })
            .collect();
        assert_eq!(Value::Array(sent), s["sent"], "{name}: gesendet");
        let log: Vec<Value> = ctx.events.recent(1000)[ev_before..].iter().map(|e| json!([e.event, e.details])).collect();
        assert_eq!(Value::Array(log), s["log"], "{name}: Protokoll");
        assert_eq!(json!(calls.load(std::sync::atomic::Ordering::SeqCst)), s["pvCalls"], "{name}: Prognose-Abrufe (1 h Zwischenspeicher)");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

async fn call(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, body: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    call_x(t, ctx, m, path, body, bearer, false).await
}

async fn call_x(t: &RouteTable, ctx: &Ctx, m: Method, path: &str, body: &str, bearer: Option<&str>, tunnel: bool) -> (StatusCode, Value) {
    let (def, _) = t.find(&m, path).expect("Route");
    let mut b = http::Request::builder().method(m.clone()).uri(path);
    if let Some(t) = bearer {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    let mut req = b.body(Body::from(body.to_string())).expect("req");
    req.extensions_mut().insert(ConnectInfo::<SocketAddr>("127.0.0.1:5000".parse().expect("a")));
    if tunnel {
        req.extensions_mut().insert(dvhub_core::http::SupportTunnel);
    }
    let r = def.handler.call(req, ctx.clone()).await;
    let s = r.status();
    let b = axum::body::to_bytes(r.into_body(), 1 << 20).await.expect("body");
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn routen_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-ortsnetz-r-{}", std::process::id()));
    let (ctx, _) = mk(&dir, 1_796_724_000_000);
    set_cfg(&ctx, &json!({ "apiToken": "geheim-token-123456" }));
    dvhub_ops::web::set_config_writer(Arc::new(dvhub_ops::web::DirectConfigWriter));
    let t = RouteTable::new(dvhub_ops::routes(&ctx)).expect("tabelle");
    // Vor dem Dienst: 503.
    if dvhub_ops::ortsnetz::global().is_none() {
        let (s, b) = call(&t, &ctx, Method::GET, "/api/ortsnetz/status", "", None).await;
        assert_eq!((s, b["error"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("ortsnetz_unavailable")));
    }
    let post = Arc::new(FakePost::default());
    dvhub_ops::ortsnetz::install_global(Ortsnetz::new(ctx.clone(), post.clone()));
    let (s, b) = call(&t, &ctx, Method::GET, "/api/ortsnetz/status", "", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (b["ok"].clone(), b["enabled"].clone(), b["sendPvForecast"].clone(), b["source"].clone()),
        (json!(true), json!(false), json!(true), json!("voltage_unavailable"))
    );
    let tok = b["uiToken"].as_str().expect("token").to_string();
    // Ohne Nonce/Bearer: 403.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/ortsnetz/settings", r#"{"enabled":true}"#, None).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("ui_token_required")));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/ortsnetz/settings", "{kaputt", None).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("invalid_json_body")));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/ortsnetz/settings", &format!(r#"{{"uiToken":"{tok}","enabled":"ja"}}"#), None).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("enabled_must_be_boolean")));
    let (s, b) = call(&t, &ctx, Method::POST, "/api/ortsnetz/settings", r#"{"latitude":"91"}"#, Some("geheim-token-123456")).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::BAD_REQUEST, json!("latitude_invalid")));
    // Komma-Dezimal, gerundet auf 6 Stellen, gespeichert.
    let (s, b) = call(
        &t,
        &ctx,
        Method::POST,
        "/api/ortsnetz/settings",
        &format!(r#"{{"uiToken":"{tok}","sendPvForecast":false,"latitude":"52,12345678","longitude":13}}"#),
        None,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    assert_eq!(b["location"], json!({ "latitude": 52.123457, "longitude": 13, "source": "ortsnetz" }));
    assert_eq!(ctx.config.current().raw_config["ortsnetz"], json!({ "sendPvForecast": false, "latitude": 52.123457, "longitude": 13 }));
    let e = ctx.events.recent(10).into_iter().rfind(|e| e.event == "ortsnetz_setting_changed").expect("log");
    assert_eq!(e.details, json!({ "sendPvForecast": false, "latitude": 52.123457, "longitude": 13 }));
    // Fern-Support: einschalten nur der Kunde, ausschalten geht.
    // Ohne jede Anmeldung: die Markierung `dvhub_core::http::SupportTunnel` allein reicht (Koordinator 08.12.).
    let (s, b) = call_x(&t, &ctx, Method::POST, "/api/ortsnetz/settings", r#"{"enabled":true}"#, Some("geheim-token-123456"), true).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::FORBIDDEN, json!("support_tunnel_consent_denied")));
    assert!(
        ctx.events
            .recent(20)
            .iter()
            .any(|e| e.event == "support_tunnel_consent_denied" && e.details == json!({ "action": "ortsnetz_settings" }))
    );
    let (s, b) = call_x(
        &t,
        &ctx,
        Method::POST,
        "/api/ortsnetz/settings",
        r#"{"enabled":false,"sendPvForecast":false}"#,
        Some("geheim-token-123456"),
        true,
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b}");
    let (s, _) = call_x(&t, &ctx, Method::POST, "/api/ortsnetz/settings", r#"{"latitude":null}"#, Some("geheim-token-123456"), true).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "Standort ändern ist keine reine Einschränkung");
    // send-now: ausgeschaltet → übersprungen.
    let (s, b) = call(&t, &ctx, Method::POST, "/api/ortsnetz/send-now", &format!(r#"{{"uiToken":"{tok}"}}"#), None).await;
    assert_eq!((s, b["result"].clone(), b["ok"].clone()), (StatusCode::OK, json!({ "skipped": "disabled" }), json!(true)));
    assert!(post.1.lock().expect("l").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Die gemeldete Tagesprognose ist die korrigierte aus der Prognose-Antwort, nicht die Reihe im Zustand.
#[tokio::test]
async fn tagesprognose_wie_planung_und_anzeige() {
    use dvhub_core::ports::{ForecastKind, ForecastSlot, ForecastSource};
    struct Fc(i64);
    #[async_trait::async_trait]
    impl ForecastSource for Fc {
        fn slots(&self, _k: ForecastKind, from: i64, _to: i64) -> Vec<ForecastSlot> {
            vec![ForecastSlot { ts_ms: from, end_ts_ms: from + 3_600_000, w: 9000.0, source: "roh".into(), confidence: None }]
        }
        async fn forecast_response(&self) -> Option<Value> {
            let start = |ms: i64| dvhub_types::tz::iso_string(ms as f64);
            Some(serde_json::json!({ "pv": { "slots": [
                { "start": start(self.0), "powerW": 4000 }, { "start": start(self.0 + 900_000), "powerW": 2000 },
                { "start": start(self.0 + 48 * 3_600_000), "powerW": 8000 },
            ] } }))
        }
    }
    let dir = std::env::temp_dir().join(format!("dvhub-p16-ortsnetz-pv-{}", std::process::id()));
    let now = 1_799_971_200_000 + 12 * 3_600_000;
    let (ctx, _clock) = mk(&dir, now);
    ctx.ports.forecast.install(Arc::new(Fc(now)));
    assert_eq!(dvhub_ops::ortsnetz::pv_today_from_forecast(&ctx).await, Some(1.5));
}
