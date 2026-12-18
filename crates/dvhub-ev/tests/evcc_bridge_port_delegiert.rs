//! `ctx.ports.evcc_bridge` (`dvhub-ev`, [`dvhub_ev::service::CtxEvccBridge`]) delegiert `apply()` und
//! `get_override()` an die echte EOS-evcc-Brücke. Ohne die Delegaten antwortet die Port-Vorgabe
//! `{ok:false, error:"evcc_bridge_unavailable"}` bzw. `Null` – der neue Wallbox-Deckel des Netzanschluss-Wächters
//! erreicht die Box erst im nächsten 30-s-Brücken-Takt und `POST /api/integration/evcc/eos/apply` liefert 409.
//!
//! Attrappen-Brücken-Deps: Stub-`ChargerAdapter` (direkte Box, zählt Ladebefehle) und eine laufende Override-Ladung
//! aus `ev_override.json` im Datenordner (`{"kind":"charge","powerW":3500}`). Roter Test: vor der Umsetzung in
//! `impl EvccBridgePort for CtxEvccBridge` schlägt jede Behauptung fehl (Vorgabe = „nicht verfügbar“).

use async_trait::async_trait;
use dvhub_core::ports::charger::{AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, StopOpts};
use dvhub_core::ports::{LicenseStatus, LicenseView};
use dvhub_core::{Ctx, Paths, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Attrappen-Wallbox-Treiber (direkte Box): antwortet überall `ok`, zählt Ladebefehle.
#[derive(Default)]
struct Attrappe {
    charges: Arc<AtomicUsize>,
}

#[async_trait]
impl ChargerAdapter for Attrappe {
    fn kind(&self) -> String {
        "goe".into()
    }
    fn caps(&self) -> AdapterCaps {
        AdapterCaps::BASIC
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        Ok(json!({"ok": true, "connected": true, "charging": false, "powerW": 0.0, "currentA": 0.0}))
    }
    async fn charge(&self, amps: f64, _opts: ChargeOpts) -> Result<Value, String> {
        assert!(amps > 0.0, "Ladestrom muss positiv sein");
        self.charges.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"ok": true}))
    }
    async fn stop(&self, _opts: StopOpts) -> Result<Value, String> {
        Ok(json!({"ok": true}))
    }
}

/// Treiber-Fabrik der Brücke: liefert für jedes Ziel die Attrappe.
struct Treiber(Arc<AtomicUsize>);
impl ChargerAdapters for Treiber {
    fn get(&self, _cfg: &Value, _bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        Some(Arc::new(Attrappe { charges: Arc::clone(&self.0) }))
    }
}

/// Pro-Lizenz (die Brücke führt Overrides nur mit `isProActive()`).
struct Lizenz;
impl LicenseView for Lizenz {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..Default::default() }
    }
}

#[tokio::test]
async fn apply_und_get_override_gehen_an_die_bruecke() {
    let dir = std::env::temp_dir().join("dvhub-ev-evcc-apply");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let cfg = json!({"wallbox": {"type": "goe"}, "optimizer": {"evEvccLoadpoint": 1}});
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let mut x = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    std::fs::create_dir_all(&x.paths.data_dir).expect("Datenordner");
    // Laufende Override-Ladung, wie sie `ev_override.json` nach „Sofort laden“ abgelegt hat.
    let ov_file =
        json!({"kind": "charge", "powerW": 3500, "startedAt": "2026-01-01T00:00:00.000Z", "until": Value::Null, "seenConnected": false});
    std::fs::write(x.paths.data_dir.join("ev_override.json"), serde_json::to_vec(&ov_file).expect("Override-JSON"))
        .expect("Override-Datei");
    let charges = Arc::new(AtomicUsize::new(0));
    x.ports.charger_adapters.install(Arc::new(Treiber(Arc::clone(&charges))));
    x.license = Arc::new(Lizenz);
    let _dienste = dvhub_ev::services(&x);
    let port = x.ports.evcc_bridge.get();

    // `get_override()` liefert die laufende Ladung in Node-Form (Vorgabe `Null` = keine Override-Ladung).
    let ov = port.get_override();
    assert_eq!(ov.get("kind"), Some(&json!("charge")), "laufende Override-Ladung: {ov}");
    assert_eq!(ov.get("powerW"), Some(&json!(3500)));

    // `apply()` erreicht die Brücke und trägt die Override-Ladung an die Box (nicht mehr „evcc_bridge_unavailable“).
    let v = port.apply().await;
    assert_ne!(v, json!({"ok": false, "error": "evcc_bridge_unavailable"}), "apply erreicht die Brücke: {v}");
    assert_eq!(v.get("override"), Some(&json!(true)), "Der apply-Takt trägt den Override: {v}");
    assert!(charges.load(Ordering::SeqCst) >= 1, "die Override-Ladung ist an der Wallbox");

    // Die Override-Ladung läuft danach weiter (`apply` beendet sie nicht).
    let ov = port.get_override();
    assert_eq!(ov.get("kind"), Some(&json!("charge")), "Override nach apply: {ov}");
}
