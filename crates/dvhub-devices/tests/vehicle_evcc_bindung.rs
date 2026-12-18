//! Der Ladestand des evcc-Fahrzeugs gehört zur Konfiguration, mit der er gelesen wurde.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_devices::vehicle_evcc::{EvccRunner, RunOutput, VehicleEvcc};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Runner {
    out: Mutex<String>,
    /// Wird während des Laufs ausgeführt (z. B. Konfiguration ändern).
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[async_trait]
impl EvccRunner for Runner {
    async fn install(&self, _p: &(dyn Fn(&str) + Send + Sync)) -> Result<(), String> {
        Ok(())
    }
    async fn run(&self, _yaml: &str) -> Result<RunOutput, String> {
        if let Some(f) = self.during.lock().unwrap().take() {
            f();
        }
        Ok(RunOutput { code: 0, out: self.out.lock().unwrap().clone(), err: String::new() })
    }
}

fn cfg(user: &str, enabled: bool) -> Value {
    json!({"vehicleEvcc": {"enabled": enabled, "template": "aiways", "params": {"user": user, "password": "pw", "vin": "VIN1"}}})
}

fn aufbau() -> (VehicleEvcc, Arc<Mutex<Value>>, Arc<Runner>) {
    let c = Arc::new(Mutex::new(cfg("a@x.de", true)));
    let c2 = Arc::clone(&c);
    let r = Arc::new(Runner { out: Mutex::new("Soc:   55%   1.2s\n".into()), during: Mutex::new(None) });
    let v = VehicleEvcc::new(
        Arc::new(move || c2.lock().unwrap().clone()),
        r.clone(),
        Arc::new(|| 1_780_000_000_000.0),
        Arc::new(|| None),
        Arc::new(|_, _, _| {}),
    );
    (v, c, r)
}

#[tokio::test]
async fn ladestand_gilt_nur_fuer_das_fahrzeug_der_abfrage() {
    let (v, c, _) = aufbau();
    assert_eq!(v.refresh("t").await["ok"], json!(true));
    assert_eq!(v.state()["socPct"], json!(55));
    // Zugangsdaten auf ein anderes Fahrzeug geändert: der alte Wert ist weg, auch ohne neue Abfrage.
    *c.lock().unwrap() = cfg("b@x.de", true);
    assert_eq!(v.state()["socPct"], Value::Null);
    assert_eq!(v.state()["at"], Value::Null);
    // Zurück auf das erste: die Werte gehören wieder dazu.
    *c.lock().unwrap() = cfg("a@x.de", true);
    assert_eq!(v.state()["socPct"], json!(55));
    // Treiber aus: kein Ladestand.
    *c.lock().unwrap() = cfg("a@x.de", false);
    assert_eq!(v.state()["socPct"], Value::Null);
}

#[tokio::test]
async fn verspaetetes_ergebnis_eines_alten_fahrzeugs_wird_verworfen() {
    let (v, c, r) = aufbau();
    let c2 = Arc::clone(&c);
    *r.during.lock().unwrap() = Some(Box::new(move || *c2.lock().unwrap() = cfg("b@x.de", true)));
    let res = v.refresh("t").await;
    assert_eq!(res["skipped"], json!("stale"), "{res}");
    assert_eq!(v.state()["socPct"], Value::Null);
}
