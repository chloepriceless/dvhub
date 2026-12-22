//! Akku-Steuerung FoxESS, LG und SMA: Der Weg jedes Schalters von der Oberfläche bis zum Treiber. Felddefinition, Bereich,
//! `GET /api/config`, `POST /api/config`, wirksame Config, Treiber. Dazu der Wechsel von dev auf stable: Das gewählte Profil
//! und seine Schalter bleiben sichtbar, Ausschalten geht immer.
#![allow(clippy::unwrap_used)]

use axum::body::Body;
use dvhub_actuators::{battery_actuators::configured_battery_actuators, foxess_h1, lg_ess_http, sma_speedwire};
use dvhub_core::http::PathMatch;
use dvhub_core::{Ctx, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;

/// Profil, Config-Zweig, Aktuator, „darf steuern“ des Treibers.
type Hersteller = (&'static str, &'static str, &'static str, fn(&Value) -> bool);
const ALLE: [Hersteller; 3] = [
    ("foxess-h1-steuerung", "foxess", "foxess-h1", foxess_h1::switches_on),
    ("lg-ess-home-http", "lgEss", lg_ess_http::NAME, lg_ess_http::control_enabled),
    ("sma-speedwire-steuerung", "sma", "sma-speedwire", sma_speedwire::control_enabled),
];

/// Box mit allen drei Profilen der Auslieferung; gewählt ist `profil`.
fn box_mit(profil: &str, kanal: &str) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-schalter-{}-{profil}-{kanal}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("hersteller")).unwrap();
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/hersteller");
    for (p, ..) in ALLE {
        std::fs::copy(src.join(format!("{p}.json")), dir.join("hersteller").join(format!("{p}.json"))).unwrap();
    }
    let raw = json!({"manufacturer": profil, "updateChannel": kanal, "victron": {"host": "127.0.0.1"}});
    std::fs::write(dir.join("config.json"), raw.to_string()).unwrap();
    let lc = dvhub_config::load_config_file(dir.join("config.json")).unwrap();
    Ctx::for_tests(lc, Arc::new(SystemClock), dvhub_core::Paths::for_tests(&dir))
}

async fn ruf(ctx: &Ctx, method: &str, body: Body) -> Value {
    let r = dvhub_api::routes(ctx)
        .iter()
        .find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, PathMatch::Exact("/api/config")))
        .unwrap()
        .handler
        .clone();
    let req = http::Request::builder().method(method).uri("/api/config").body(body).unwrap();
    let resp = r.call(req, ctx.clone()).await;
    let s = resp.status();
    let b = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
    assert!(s.is_success(), "{method}: {s} {}", String::from_utf8_lossy(&b));
    serde_json::from_slice(&b).unwrap()
}

/// Wie `isFieldVisible` der Oberfläche: `beta` nur auf dev, dann die Bedingung auf das Profil; die Gruppe muss in einem Bereich
/// stehen, sonst wird sie nie gezeichnet.
fn sichtbar(definition: &Value, pfad: &str, profil: &str, kanal: &str) -> bool {
    let f = definition["fields"].as_array().unwrap().iter().find(|f| f["path"] == pfad).unwrap_or_else(|| panic!("Feld {pfad} fehlt"));
    let bedingung = &f["visibleWhenPath"];
    assert_eq!(bedingung["path"], "manufacturer", "{pfad} gehört zu genau einem Profil");
    let bereich = definition["areas"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| ["groups", "advanced"].iter().any(|k| a[*k].as_array().is_some_and(|l| l.contains(&f["group"]))));
    bereich && bedingung["equals"] == profil && (f["beta"] != true || kanal == "dev")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn schalter_von_der_oberflaeche_bis_zum_treiber() {
    let mut fehler = Vec::new();
    for (profil, zweig, aktuator, darf) in ALLE {
        for kanal in ["dev", "stable"] {
            let c = box_mit(profil, kanal);
            let d = ruf(&c, "GET", Body::empty()).await;
            for s in ["controlEnabled", "alleinigerSteuerer"] {
                if !sichtbar(&d["definition"], &format!("{zweig}.{s}"), profil, kanal) {
                    fehler.push(format!("{zweig}.{s} auf {kanal} nicht sichtbar"));
                }
            }
            let wirksam = || c.config.effective_resolved();
            assert!(!darf(&wirksam()), "{profil}: ab Werk aus");
            for (an, bestaetigt) in [(true, true), (false, true), (true, false), (true, true)] {
                let mut cfg = d["config"].clone();
                cfg[zweig] = json!({"controlEnabled": an, "alleinigerSteuerer": bestaetigt});
                ruf(&c, "POST", Body::from(json!({"config": cfg}).to_string())).await;
                assert_eq!(darf(&wirksam()), an && bestaetigt, "{profil} auf {kanal}: {an}/{bestaetigt}");
                if an && bestaetigt {
                    assert_eq!(configured_battery_actuators(&wirksam()), [aktuator], "{profil}: Treiber des Profils");
                }
                let platte: Value = serde_json::from_slice(&std::fs::read(&c.config.current().path).unwrap()).unwrap();
                assert_eq!(platte[zweig]["controlEnabled"], an, "{profil}: gespeichert");
            }
        }
    }
    assert!(fehler.is_empty(), "{fehler:#?}");
}

/// Auf stable gilt für die drei dasselbe wie für jedes Beta-Profil: nicht neu wählbar, das gewählte bleibt in der Liste.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stable_zeigt_nur_das_gewaehlte_beta_profil() {
    let gelistet = |d: &Value| -> Vec<String> {
        let f = d["definition"]["fields"].as_array().unwrap().iter().find(|f| f["path"] == "manufacturer").unwrap();
        f["options"].as_array().unwrap().iter().map(|o| o["value"].as_str().unwrap().to_string()).collect()
    };
    for (profil, ..) in ALLE {
        let d = ruf(&box_mit(profil, "stable"), "GET", Body::empty()).await;
        assert_eq!(gelistet(&d), ["victron", profil]);
        let d = ruf(&box_mit(profil, "dev"), "GET", Body::empty()).await;
        assert_eq!(gelistet(&d).len(), 4);
    }
}
