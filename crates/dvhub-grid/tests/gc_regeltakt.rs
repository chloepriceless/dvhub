//! Netzanschluss-Wächter im Prozess: Haken des Regeltakts (`ctx.ports.grid_hooks`: Decke, Entlade-Boden, Merker der
//! Akku-Hilfe), Akku-Hilfe für andere Quellen und die Scheibe `gridConnection`. Soll aus Node @84694cce
//! (`createGridConnectionGuard` mit denselben Werten, Sonde 08.12.: Victron, `gridConnection.limitKw` 29, Zähler 9 kW
//! Bezug): Decke 28 000 W, §14a-Anfrage `coverW` 3000 angenommen, Kachel ohne Eingriff; Merker `{baseW: 2000}` aus dem
//! letzten Lauf → `persistedRestoreW` 2000.

use dvhub_core::{Ctx, Paths, Slice, SystemClock};
use dvhub_grid::gc_dienst::GcAssist;
use dvhub_grid::netz::AssistProvider;
use serde_json::{Value, json};
use std::sync::Arc;

fn ctx(name: &str, cfg: &Value, merker: Option<Value>) -> Ctx {
    let dir = std::env::temp_dir().join(format!("p04-gc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    if let Some(m) = merker {
        std::fs::write(dir.join("grid_connection_assist.json"), m.to_string()).expect("Merker");
    }
    let mut c = dvhub_core::empty_config(dir.join("config.json"));
    c.raw_config = cfg.clone();
    c.effective_config = cfg.clone();
    let ctx = Ctx::for_tests(c, Arc::new(SystemClock), Paths::for_tests(&dir));
    let t = ctx.clock.now_ms();
    ctx.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": 9000}));
    ctx
}

fn cfg() -> Value {
    json!({"manufacturer": "victron", "gridPositiveMeans": "grid_import", "gridConnection": {"limitKw": 29}})
}

#[test]
fn decke_hilfe_und_kachel_wie_node() {
    let c = cfg();
    let x = ctx("decke", &c, None);
    let _ = dvhub_grid::services(&x);
    let hooks = x.ports.grid_hooks.get();
    assert_eq!(hooks.battery_ceiling_w(), Some(28000.0), "Decke = Grenze − Abstand");
    assert_eq!(hooks.discharge_floor_w(), None, "Victron: keine Entladegrenze");
    assert_eq!(hooks.persisted_restore_w(), None);

    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let assist = GcAssist { rt: Arc::clone(&n.gc), ctx: x.clone() };
    assert_eq!(assist.request(&json!({"source": "p14a", "coverW": 3000})), json!({"ok": true, "kind": "victron", "acceptedW": 3000}));
    let mut st = assist.status("p14a");
    let q = st["sources"][0].as_object_mut().expect("Quelle").clone();
    assert_eq!(q["expiresAt"].as_f64().zip(q["at"].as_f64()).map(|(e, a)| e - a), Some(120_000.0), "Frist 2 min");
    st["sources"] = json!([{"source": q["source"], "maxImportW": q["maxImportW"], "coverW": q["coverW"]}]);
    assert_eq!(
        st,
        json!({"kind": "victron", "paused": false, "active": true, "targetW": 28000, "gridTargetW": 28000,
            "sourceTargetW": null, "helpW": 0, "valueW": null,
            "sources": [{"source": "p14a", "maxImportW": null, "coverW": 3000}]})
    );
    assert_eq!(n.gc.poll_tick(&x), json!({"events": [], "changed": {}, "ceilingTightened": true}));
    let s = x.state.get(Slice::GridConnection);
    assert_eq!(
        *s,
        json!({"enabled": true, "active": true, "reason": null, "limitW": 29000, "limitSource": "dvhub",
            "limitText": "DVhub-Einstellung: 29,0 kW", "victronReadError": false, "marginW": 1000, "marginText": null,
            "targetW": 28000, "phaseLimitA": null, "phaseLimitW": null, "importW": 9000, "phasesW": null,
            "failsafe": false, "paused": false, "exhausted": false, "batterySupported": true,
            "battery": {"kind": "victron", "setpoint": true, "discharge": false,
                "text": "Akku zuerst — der Victron regelt selbst (Netz-Sollwert, AC-Eingangsgrenze)"},
            "assist": null, "assistSources": ["p14a"], "eosThreshold": null, "ceilingW": 28000, "clamp": null,
            "caps": [], "acting": false, "text": null})
    );
    assist.release("p14a");
    assert_eq!(assist.status("p14a")["active"], json!(false));
}

#[test]
fn merker_aus_dem_letzten_lauf() {
    let x = ctx("merker", &json!({}), Some(json!({"valueW": 5000, "baseW": 2000, "since": 1})));
    let _ = dvhub_grid::services(&x);
    assert_eq!(x.ports.grid_hooks.get().persisted_restore_w(), Some(2000.0));
}

/// Node-Sonde 08.12. (gleiche Werte): §14a deckt 3050 W → Ziel 9000 − 3050 = 5950 W, Decke auf 100 W abgerundet
/// 5900 W; eine Zusage ist höchstens die Entladeleistung (Wechselrichter-Vorgabe 10 kW).
#[test]
fn decke_aus_cover_wie_node() {
    let c = cfg();
    let x = ctx("cover", &c, None);
    let t = x.clock.now_ms();
    x.state.writer(Slice::Victron).expect("victron").set(json!({
        "batteryChargeW": 0, "batteryDischargeW": 0, "fieldUpdatedAt": {"batteryPowerW": t}}));
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let assist = GcAssist { rt: Arc::clone(&n.gc), ctx: x.clone() };
    assert_eq!(assist.request(&json!({"source": "p14a", "coverW": 3050}))["acceptedW"], json!(3050));
    assert_eq!(assist.request(&json!({"source": "peak-shaving", "coverW": 99000}))["acceptedW"], json!(10000));
    assist.release("peak-shaving");
    assert_eq!(n.gc.poll_tick(&x), json!({"events": [], "changed": {}, "ceilingTightened": true}));
    assert_eq!(x.ports.grid_hooks.get().battery_ceiling_w(), Some(5900.0));
    assert_eq!(assist.status("p14a")["targetW"], json!(5950));
}

/// EOS-Schwelle im Prozess: gehaltener EOS-Slot mit Schwelle 9 kW, Wächter-Ziel 28 kW liegt darüber → Anforderung
/// `maxImportW` 9000 beim Wächter (Decke 9000 W); Regel weg → freigegeben (Node schedule-eval + Wächter).
#[test]
fn eos_schwelle_meldet_sich_beim_waechter() {
    let c = cfg();
    let x = ctx("schwelle", &c, None);
    let _ = dvhub_grid::services(&x);
    let n = dvhub_grid::netz::lookup(&x).expect("Dienst");
    let rule = json!({"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos", "closedLoopHold": true,
        "peakShavingThresholdW": 9000});
    let info = n.eos_threshold_tick(&x, Some(&rule));
    assert_eq!((info["requested"].clone(), info["thresholdW"].clone(), info["reason"].clone()), (json!(true), json!(9000), Value::Null));
    assert_eq!(x.ports.grid_hooks.get().battery_ceiling_w(), Some(9000.0));
    assert_eq!(n.eos_threshold_tick(&x, None), Value::Null);
    assert_eq!(x.ports.grid_hooks.get().battery_ceiling_w(), Some(28000.0), "freigegeben");
}
