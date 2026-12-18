//! §14a-Dienst: „Victron-Wallbox gesperrt?“ (Node `victronWallboxBlocked(cfg)`, `services/wallbox/victron-host.js`)
//! kommt mit der Liste der mitgelieferten Profile aus dem Wallbox-Port (P04-10), nicht aus der Notlösung ohne Liste.
//! Node @84694cce: `paragraph14a/index.js:869` nimmt die Wallbox aus Pmin,14a, wenn `charger === 'victron'` und
//! gesperrt. `bridge-mqtt` ist ein mitgeliefertes Venus-MQTT-Profil (frei); ohne Liste gälte es als gesperrt.

use async_trait::async_trait;
use dvhub_core::ports::{AppliedLimit, PortError, PortResult, WallboxPort, WallboxStatus};
use dvhub_core::{Ctx, Paths};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;

/// Wallbox-Port mit fester Antwort auf die Profilliste (`None` = kennt sie nicht).
struct Box_(Option<bool>);
#[async_trait]
impl WallboxPort for Box_ {
    fn list(&self) -> Vec<WallboxStatus> {
        Vec::new()
    }
    async fn set_limit(&self, _id: &str, _w: Option<f64>, _r: &str) -> PortResult<AppliedLimit> {
        Err(PortError::NotYet("x"))
    }
    fn victron_wallbox_blocked(&self, _cfg: &Value) -> Option<bool> {
        self.0
    }
}

fn pmin(port: Option<Option<bool>>) -> Value {
    let cfg = json!({
        "manufacturer": "bridge-mqtt",
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evMaxChargeW": 11000, "evChargerType": "victron"},
        "wallbox": {"type": "victron"},
        "paragraph14a": {"allocation": "proportional", "autoDevices": true,
            "devices": [{"id": "wallbox", "name": "Wallbox", "kind": "ladepunkt", "powerW": 11000, "control": "ems"}]}
    });
    let dir = std::env::temp_dir().join(format!("p04-p14a-profil-{}-{:?}", std::process::id(), port));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg;
    let ctx = Ctx::for_tests(c, Arc::new(FakeClock::new(1_800_000_000_000)), Paths::for_tests(&dir));
    if let Some(p) = port {
        ctx.ports.wallbox.install(Arc::new(Box_(p)));
    }
    let _ = dvhub_grid::services(&ctx);
    let rt = Arc::clone(&dvhub_grid::netz::lookup(&ctx).expect("Dienst").p14a);
    rt.update(&ctx);
    rt.summary(&ctx)
}

#[test]
fn profilliste_kommt_aus_dem_wallbox_port() {
    // Port kennt die Liste: bridge-mqtt ist frei -> Wallbox zählt für Pmin.
    let frei = pmin(Some(Some(false)));
    // Port sagt „gesperrt“.
    let gesperrt = pmin(Some(Some(true)));
    // Port kennt die Liste nicht: Notlösung ohne Liste = jeder fremde Hersteller gesperrt.
    let ohne = pmin(Some(None));
    assert_ne!(frei["pminW"], gesperrt["pminW"], "Wallbox zählt nur, wenn frei: {frei} / {gesperrt}");
    assert_eq!(gesperrt["pminW"], ohne["pminW"], "ohne Liste wie gesperrt");
}
