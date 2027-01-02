//! Peak Shaving im Prozess: Deckel des Netz-Sollwerts über `ctx.ports.grid_hooks` (der Regeltakt in `dvhub-kern` fragt ihn je
//! Write) und die Scheibe `peakShaving`. Soll aus Node @84694cce (`createPeakShaving(...).control(cfg)` +
//! `clampGridSetpoint(12000, ps, peakShavingTelemetry(state, cfg, ps))`, Sonde 08.12. mit denselben Werten): Akku
//! über dem Boden → `target` 9700, Akku am Boden → `net_load`/`soc_floor` 9700.

use dvhub_core::{Ctx, Paths, Slice, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;

fn ctx(name: &str, cfg: &Value, soc: f64) -> Ctx {
    ctx_zaehler(name, cfg, soc, None)
}

/// `wert_alter_ms`: Der Zählerwert kam so lange vor der Abfrage über MQTT an (`sourceAt`).
fn ctx_zaehler(name: &str, cfg: &Value, soc: f64, wert_alter_ms: Option<i64>) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-ps-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    let t = ctx.clock.now_ms();
    ctx.state.writer(Slice::Victron).expect("victron").set(json!({
        "soc": soc, "selfConsumptionW": 3000, "gridImportW": 9000, "fieldUpdatedAt": {"soc": t, "selfConsumptionW": t}}));
    let mut meter = json!({"ok": true, "updatedAt": t, "grid_total_w": 9000});
    if let Some(alter) = wert_alter_ms {
        meter["sourceAt"] = json!(t - alter);
    }
    ctx.state.writer(Slice::Meter).expect("meter").set(meter);
    ctx.state.writer(Slice::Schedule).expect("schedule").set(json!({"lastWrite": {}}));
    ctx
}

fn cfg(manufacturer: &str) -> Value {
    json!({"updateChannel": "dev", "manufacturer": manufacturer, "gridPositiveMeans": "grid_import",
        "peakShaving": {"enabled": true, "gridImportLimitW": 10000, "marginW": 300, "billing15min": false}})
}

#[test]
fn deckel_im_regeltakt_wie_node() {
    let c = cfg("victron");
    let akku = ctx("akku", &c, 50.0);
    let _ = dvhub_grid::services(&akku);
    let r = akku.ports.grid_hooks.get().peak_shaving_clamp(&c, 12000.0, "eos").expect("aktiv");
    assert_eq!((r.value, r.clamped, r.mode.as_deref(), r.reason.as_str()), (9700.0, true, Some("target"), ""));
    assert_eq!((r.limit_w, r.target_w), (Some(10000.0), Some(9700.0)));
    // unter dem Ziel: kein Deckel (mode null)
    let r = akku.ports.grid_hooks.get().peak_shaving_clamp(&c, 5000.0, "eos").expect("aktiv");
    assert_eq!((r.value, r.clamped, r.mode), (5000.0, false, None));

    let leer = ctx("leer", &c, 3.0);
    let _ = dvhub_grid::services(&leer);
    let r = leer.ports.grid_hooks.get().peak_shaving_clamp(&c, 12000.0, "eos").expect("aktiv");
    assert_eq!((r.value, r.clamped, r.mode.as_deref(), r.reason.as_str()), (9700.0, true, Some("net_load"), "soc_floor"));
}

#[test]
fn nur_victron_hebel_und_nur_wenn_an() {
    // Node peakShavingControl: andere Hebel regeln über die Akku-Hilfe bzw. die eingebaute Funktion
    let mut c = cfg("bridge-mqtt");
    c["controlWrite"] = json!({"gridSetpointW": {"enabled": true, "address": 2700}});
    let x = ctx("nativ", &c, 50.0);
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let ctl = n.ps.poll_tick(&x).expect("aktiv");
    assert_eq!((ctl.r.active, ctl.r.lever.as_str()), (true, "native"), "Hebel nativ ist aktiv");
    assert_eq!(x.ports.grid_hooks.get().peak_shaving_clamp(&c, 12000.0, "eos"), None);
    let mut aus = cfg("victron");
    aus["peakShaving"]["enabled"] = json!(false);
    let y = ctx("aus", &aus, 50.0);
    let _ = dvhub_grid::services(&y);
    assert_eq!(y.ports.grid_hooks.get().peak_shaving_clamp(&aus, 12000.0, "eos"), None);
}

#[tokio::test]
async fn scheibe_wie_node_ohne_datenbank() {
    let c = cfg("victron");
    let x = ctx("scheibe", &c, 50.0);
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    n.ps.refresh_peaks(&x).await;
    let ctl = n.ps.poll_tick(&x).expect("aktiv");
    assert_eq!(ctl.r.target_w, Some(9700.0));
    let s = x.state.get(Slice::PeakShaving);
    assert_eq!(s["enabled"], json!(true));
    assert_eq!(s["active"], json!(true));
    assert_eq!(s["importW"], json!(9000));
    // Node ohne telemetryStore: peaks.error = 'no_database'
    assert_eq!(s["peaks"]["error"], json!("no_database"));
    assert_eq!(s["budget"]["mode"], json!("instant"));
    assert_eq!(s["budget"]["reason"], json!("billing_instant"));
}

#[tokio::test]
async fn alter_mqtt_wert_am_zaehler_gilt_nicht_als_frisch() {
    let c = cfg("victron");
    // Die Abfrage ist frisch, der Wert selbst kam vor einer Minute an.
    let x = ctx_zaehler("quelle-alt", &c, 50.0, Some(60_000));
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    n.ps.refresh_peaks(&x).await;
    n.ps.poll_tick(&x).expect("aktiv");
    assert_eq!(x.state.get(Slice::PeakShaving)["importW"], json!(null));
}
