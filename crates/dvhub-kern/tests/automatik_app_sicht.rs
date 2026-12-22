//! Schmale App-Sicht der Börsenautomatik in der Kern-Route (sicherheitsrelevant): Mit
//! `x-dvhub-client: mobile-link` gibt `/api/schedule/automation/config` nie Standort, Stufen oder Engine heraus und nimmt
//! sie nie an (Node `routes-api.js:9179/9210`). Zweite Schicht wie Node: Die Route prüft selbst, auch wenn der Dienst
//! (Bus `sma`) zu viel liefert oder annehmen würde.

use dvhub_core::Ctx;
use dvhub_core::http::Request;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn ctx(cfg: Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-app-sicht-{}-{}", std::process::id(), rand_suffix()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    Ctx::for_tests(lc, Arc::new(dvhub_types::FakeClock::new(1_796_000_000_000)), dvhub_core::paths::Paths::for_tests(&dir))
}

fn rand_suffix() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::SeqCst)
}

/// Dienst, der absichtlich alles herausgibt und jede Anfrage merkt.
fn undichter_dienst(ctx: &Ctx) -> Arc<Mutex<Vec<(String, Value)>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let mut inbox = ctx.bus.register("sma", 8).expect("anmelden");
    tokio::spawn(async move {
        while let Some(env) = inbox.recv().await {
            s2.lock().expect("Sperre").push((env.cmd.name.clone(), env.cmd.payload.clone()));
            let voll = json!({"enabled": true, "minSocPct": 20, "location": {"latitude": 52.12345, "longitude": 13.98765},
                "stages": [{"geheim": "stufe"}], "engine": "geheim-engine", "maxDischargeW": -3000});
            let body = json!({"ok": true, "config": voll, "optimizerEnabled": true, "plantBattery": {"geheim": 1},
                "globalMinSocPct": 10, "extra": "geheim"});
            env.respond(Ok(json!({"status": 200, "body": body})));
        }
    });
    seen
}

fn route(method: &str, path: &str) -> dvhub_core::http::RouteDef {
    dvhub_kern::routes::all()
        .into_iter()
        .find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, dvhub_core::http::PathMatch::Exact(p) if p == path))
        .expect("Route")
}

async fn rufen(ctx: &Ctx, method: &str, body: Option<Value>, mobile: bool) -> (u16, Value) {
    let path = "/api/schedule/automation/config";
    let mut b = http::Request::builder().method(method).uri(path).header("content-type", "application/json");
    if mobile {
        b = b.header("x-dvhub-client", "mobile-link");
    }
    let req: Request = b.body(axum::body::Body::from(body.map(|v| v.to_string()).unwrap_or_default())).expect("Anfrage");
    let res = route(method, path).handler.call(req, ctx.clone()).await;
    let st = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("Antwort");
    (st, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn ohne_geheimes(v: &Value) {
    let t = v.to_string();
    for g in ["52.12345", "13.98765", "latitude", "location", "stages", "geheim", "engine", "plantBattery", "extra"] {
        assert!(!t.contains(g), "{g} geht an die App: {t}");
    }
    let erlaubt = dvhub_core::mobile_automation::MOBILE_AUTOMATION_KEYS;
    for k in v["config"].as_object().expect("config").keys() {
        assert!(erlaubt.contains(&k.as_str()) || k == "maxDischargeFromPlant", "Feld {k} in der App-Sicht");
    }
}

#[tokio::test]
async fn app_get_nur_schmale_sicht() {
    let c = ctx(json!({}));
    let _seen = undichter_dienst(&c);
    let (st, v) = rufen(&c, "GET", None, true).await;
    assert_eq!(st, 200);
    ohne_geheimes(&v);
    let keys: Vec<&String> = v.as_object().expect("obj").keys().collect();
    assert_eq!(keys, ["ok", "config", "optimizerEnabled", "globalMinSocPct"]);
    assert_eq!(v["config"]["minSocPct"], 20);
    assert_eq!(v["config"]["maxDischargeFromPlant"], false);
    // Ohne Kennung (Leitstand): unverändert vom Dienst.
    let (_, voll) = rufen(&c, "GET", None, false).await;
    assert_eq!(voll["config"]["location"]["latitude"], 52.12345);
}

#[tokio::test]
async fn app_post_prueft_vor_dem_dienst() {
    let c = ctx(json!({"optimizer": {"maxDischargeW": 4000}}));
    let seen = undichter_dienst(&c);
    // Standort/Engine: abgelehnt, der Dienst sieht die Anfrage gar nicht.
    let (st, v) = rufen(&c, "POST", Some(json!({"enabled": true, "location": {"latitude": 1.5}, "engine": "fremd"})), true).await;
    assert_eq!((st, v["error"].clone()), (400, json!("field_not_allowed:location")));
    // „Meine Anlage“ führt die Entladeleistung: 409.
    let (st, v) = rufen(&c, "POST", Some(json!({"maxDischargeW": -2000})), true).await;
    assert_eq!((st, v["error"].clone()), (409, json!("managed_by_plant")));
    assert!(seen.lock().expect("Sperre").is_empty(), "abgelehnte App-Anfragen erreichen den Dienst nicht");
    // Gültig: nur der geprüfte Patch geht weiter, die Antwort ist schmal.
    let (st, v) = rufen(&c, "POST", Some(json!({"minSocPct": 25})), true).await;
    assert_eq!(st, 200);
    ohne_geheimes(&v);
    let keys: Vec<&String> = v.as_object().expect("obj").keys().collect();
    assert_eq!(keys, ["ok", "config"]);
    assert_eq!(v["config"]["maxDischargeW"], -4000, "Wert aus „Meine Anlage“");
    let s = seen.lock().expect("Sperre").clone();
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].0, "config_set");
    assert_eq!(s[0].1["body"], json!({"minSocPct": 25}));
    assert_eq!(s[0].1["mobile"], true);
}
