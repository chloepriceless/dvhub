//! Familienansicht, Befunde: Vorzeichen des Netzzählers, Kennzahlen nach einer Tarifänderung, Broker-Adresse.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_mobile::app_services::{AppServices, Call};
use dvhub_mobile::family::{FamilyService, gather_inputs};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_796_740_632_000;

struct Nichts;
impl AppServices for Nichts {}

#[tokio::test]
async fn netzbezug_bei_positiv_gleich_bezug() {
    for (pm, kw) in [(Some("grid_import"), 1.0), (Some("feed_in"), -1.0), (None, -1.0)] {
        let mut c = dvhub_core::empty_config("/x/config.json");
        if let Some(p) = pm {
            c.effective_config = json!({ "gridPositiveMeans": p });
        }
        let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(NOW)), Paths::for_tests("/x/familie"));
        let m = ctx.state.writer(Slice::Meter).unwrap();
        m.set(json!({ "ok": true, "updatedAt": NOW, "grid_total_w": 1000 }));
        let fam = FamilyService::new(Arc::new(|_, _| {}));
        let v = fam.build_family_status(NOW, || gather_inputs(&ctx, &Nichts, None, None, NOW));
        assert_eq!(v["energy"]["gridKw"].as_f64(), Some(kw), "{pm:?}: {}", v["energy"]);
        assert_eq!(v["energy"]["feedingToGrid"], json!(kw < 0.0), "{pm:?}");
    }
}

/// Historie, die den Erlös aus dem gerade gültigen Tarif rechnet; während der ersten Jahresabfrage ändert er sich.
struct Historie {
    aw: Arc<Mutex<f64>>,
    fragen: Mutex<Vec<String>>,
}
#[async_trait]
impl AppServices for Historie {
    async fn history_summary(&self, view: &str, _date: &str) -> Call<Value> {
        let aw = *self.aw.lock().unwrap();
        self.fragen.lock().unwrap().push(view.into());
        if view == "month" && self.fragen.lock().unwrap().iter().filter(|v| *v == "month").count() == 1 {
            *self.aw.lock().unwrap() = 9.0;
        }
        Some(Ok(json!({ "body": { "kpis": { "aw": aw } } })))
    }
}

#[tokio::test]
async fn tarifaenderung_waehrend_der_abfrage_verwirft_das_alte_ergebnis() {
    let aw = Arc::new(Mutex::new(7.0));
    let h = Historie { aw: aw.clone(), fragen: Mutex::default() };
    let fam = FamilyService::new(Arc::new(|_, _| {}));
    let cfg = move || json!({ "userEnergyPricing": { "applicableValueOverrideCtKwh": *aw.lock().unwrap() } });
    fam.refresh_today_kpis(&h, &cfg, NOW).await;
    let k = fam.kpis();
    assert_eq!(k.month, Some(json!({ "aw": 9.0 })));
    assert_eq!(k.year, Some(json!({ "aw": 9.0 })));
    assert_eq!(*h.fragen.lock().unwrap(), ["day", "month", "year", "month", "year"]);
}

/// Ein `mqtt.embeddedBroker`, das kein Objekt ist, zählt wie „fehlt“.
#[test]
fn eingebauter_broker_mit_falschem_typ_in_der_konfiguration() {
    for alt in [json!([]), json!([1]), json!(5), json!("x"), json!(true), json!(null)] {
        let cur = json!({ "embeddedBroker": alt });
        let p = dvhub_mobile::family_routes::merge_mqtt(&cur, &json!({ "embedded": true })).unwrap();
        assert_eq!(p["embeddedBroker"], json!({ "enabled": true, "port": 1883 }), "{alt}");
        let p = dvhub_mobile::family_routes::merge_mqtt(&cur, &json!({ "embeddedPort": 1884 })).unwrap();
        assert_eq!(p["embeddedBroker"], json!({ "enabled": false, "port": 1884 }), "{alt}");
    }
}

/// Mehrbyte-Zeichen an der Schnittstelle des Schemas: Fehlermeldung statt Prozessabbruch (`panic = "abort"`).
#[test]
fn broker_adresse_mit_falschem_schema_und_umlaut() {
    for u in ["http://ä.de", "mqtt:/ä.de", "https:/ä", "ä", "mqttsä//x"] {
        let r = dvhub_mobile::family_routes::merge_mqtt(&json!({}), &json!({ "brokerUrl": u }));
        assert!(matches!(r, Err("invalid_broker_url_scheme" | "invalid_broker_url")), "{u}: {r:?}");
    }
    assert_eq!(
        dvhub_mobile::family_routes::merge_mqtt(&json!({}), &json!({ "brokerUrl": "http://ä.de" })),
        Err("invalid_broker_url_scheme")
    );
    assert_eq!(
        dvhub_mobile::family_routes::merge_mqtt(&json!({}), &json!({ "brokerUrl": "MQTTS://h:8883" })).unwrap()["brokerUrl"],
        "MQTTS://h:8883"
    );
}
