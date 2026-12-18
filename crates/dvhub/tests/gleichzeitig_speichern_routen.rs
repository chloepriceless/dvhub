//! (Vollständigkeit/Gleichzeitigkeit): Zwei Speichervorgänge verschiedener Fach-Crates gleichzeitig
//! über die echten Routen und den echten Speicherweg. Jede Änderung bleibt erhalten, nichts schaltet zurück
//! (HA-Discovery aus + MQTT-Einstellung; Netzladen aus + Solcast-Speichern; DV-EOS-Adresse + Netzladen aus).

use axum::body::Body;
use dvhub_core::http::PathMatch;
use dvhub_core::ports::ConfigWriter;
use dvhub_core::{Ctx, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;

struct Speicher;
#[async_trait::async_trait]
impl ConfigWriter for Speicher {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        dvhub_api::config_routes::save_and_apply(ctx, next, false).await.map(|_| json!({"ok": true})).map_err(|e| format!("{e:?}"))
    }
}

fn ctx(name: &str, raw: Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-gleichzeitig-routen-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("config.json"), raw.to_string()).expect("schreiben");
    let lc = dvhub_config::load_config_file(dir.join("config.json")).expect("Konfig");
    let c = Ctx::for_tests(lc, Arc::new(SystemClock), dvhub_core::paths::Paths::for_tests(&dir));
    c.ports.config_writer.install(Arc::new(Speicher));
    c
}

async fn ruf(ctx: Ctx, path: &'static str, body: Value) -> (u16, String) {
    let mut routes = dvhub_api::routes(&ctx);
    routes.extend(dvhub_forecast::routes(&ctx));
    routes.extend(dvhub_mobile::routes(&ctx));
    routes.extend(dvhub_optimizer::routes::all());
    let r = routes
        .iter()
        .find(|r| r.meta.method.as_str() == "POST" && matches!(r.meta.path, PathMatch::Exact(p) if p == path))
        .unwrap_or_else(|| panic!("Route {path}"))
        .handler
        .clone();
    let req = http::Request::builder().method("POST").uri(path).body(Body::from(body.to_string())).expect("Anfrage");
    let resp = r.call(req, ctx).await;
    let s = resp.status().as_u16();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 20).await.expect("Rumpf");
    (s, String::from_utf8_lossy(&b).into_owned())
}

fn platte(c: &Ctx) -> Value {
    serde_json::from_slice(&std::fs::read(&c.config.current().path).expect("lesen")).expect("JSON")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ha_discovery_aus_und_mqtt_einstellung_gleichzeitig() {
    let c = ctx("ha", json!({"mqtt": {"haDiscovery": {"enabled": true}}}));
    for runde in 0..10 {
        let id = format!("c{runde}");
        let (a, b) = tokio::join!(
            ruf(c.clone(), "/api/integrations/homeassistant", json!({"enabled": runde % 2 == 1})),
            ruf(c.clone(), "/api/family/mqtt-config", json!({"clientId": id})),
        );
        assert_eq!((a.0, b.0), (200, 200), "{a:?} {b:?}");
        for raw in [platte(&c), c.config.current().raw_config.clone()] {
            assert_eq!(raw["mqtt"]["haDiscovery"]["enabled"], json!(runde % 2 == 1), "Runde {runde}: HA-Änderung verloren");
            assert_eq!(raw["mqtt"]["clientId"], json!(id), "Runde {runde}: MQTT-Änderung verloren");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn netzladen_aus_solcast_und_dveos_adresse_gehen_nicht_verloren() {
    for runde in 0..10 {
        let c = ctx(&format!("solcast{runde}"), json!({"optimizer": {"allowGridCharge": true}}));
        let key = format!("key{runde}");
        let url = format!("https://eos{runde}.example.org");
        let (a, b, d) = tokio::join!(
            ruf(c.clone(), "/api/config", json!({"config": {"optimizer": {"allowGridCharge": false}}})),
            ruf(c.clone(), "/api/forecast/providers/solcast", json!({"apiKey": key, "enabled": true})),
            ruf(c.clone(), "/api/integrations/dveos", json!({"url": url})),
        );
        assert_eq!((a.0, b.0, d.0), (200, 200, 200), "{a:?} {b:?} {d:?}");
        let raw = platte(&c);
        assert_eq!(raw["forecast"]["solcast"]["apiKey"], json!(key), "Runde {runde}: Solcast verloren");
        assert_eq!(raw["optimizer"]["eosProxy"]["url"], json!(url), "Runde {runde}: DV-EOS-Adresse verloren");
        assert_eq!(raw["optimizer"]["allowGridCharge"], json!(false), "Runde {runde}: Netzladen wieder an");
    }
}
