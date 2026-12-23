//! Not-Halt mit einem Treiber, der den Besitz schon bei der Annahme abgibt und erst danach nachliest (Bauart LG ESS): die
//! Rückgabe bleibt „nicht bestätigt“ bzw. „nicht übernommen“, bis das Gerät sie zeigt – unabhängig vom Besitz.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_actuators::battery_core::{AMethod, BatteryCore, CoreDeps, Dep, Driver, DriverA, Io, Lv};
use dvhub_actuators::js::JsResult;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Geraet {
    /// Register: `true` = DVhubs Vorgabe wirkt noch.
    wirkt: bool,
    lesbar: bool,
    /// Zahl der Abschaltbefehle, die das Gerät annimmt, aber nicht umsetzt.
    ignoriert: u32,
    befehle: u32,
}
struct Annahme(Arc<Mutex<Geraet>>);
impl Annahme {
    fn abschalten(&self) {
        let mut g = self.0.lock().unwrap();
        g.befehle += 1;
        if g.ignoriert > 0 { g.ignoriert -= 1 } else { g.wirkt = false }
    }
}
#[async_trait]
impl DriverA for Annahme {
    fn label(&self) -> String {
        "Annahme".into()
    }
    fn defaults(&self) -> Value {
        json!({})
    }
    fn has(&self, _m: AMethod) -> bool {
        false
    }
    async fn probe(&self, _io: &Io, _c: Value) -> JsResult<Value> {
        Ok(json!({"ok": true}))
    }
    async fn enter(&self, _io: &Io, _d: &mut Value, _c: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn update(&self, _io: &Io, _d: &mut Value, _p: Value, _c: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn verify(&self, _io: &Io, _e: Value, _c: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn exit(&self, _io: &Io, _c: Value) -> JsResult<Value> {
        self.abschalten();
        Ok(json!({"release": "unconfirmed"}))
    }
    async fn halt_follow_up(&self, _io: &Io, ctx: Value) -> Option<Value> {
        assert_eq!(ctx["saved"], json!({"mode": 1}), "Sicherung der Rückgabe");
        let (lesbar, wirkt) = {
            let g = self.0.lock().unwrap();
            (g.lesbar, g.wirkt)
        };
        Some(match (lesbar, wirkt) {
            (false, _) => json!({"ok": true, "release": "unconfirmed"}),
            (true, false) => json!({"ok": true}),
            (true, true) => {
                self.abschalten();
                json!({"ok": true, "release": "not_applied"})
            }
        })
    }
}

struct Deps;
#[async_trait]
impl CoreDeps for Deps {
    fn has(&self, d: Dep) -> bool {
        matches!(d, Dep::Store | Dep::IsHalted)
    }
    fn now(&self) -> f64 {
        0.0
    }
    fn mono_now(&self) -> f64 {
        0.0
    }
    fn get_cfg(&self) -> dvhub_core::SharedConfig {
        json!({}).into()
    }
    fn is_halted(&self) -> JsResult<Value> {
        Ok(json!(true))
    }
    async fn telemetry(&self, _o: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    fn feed_in_blocked(&self) -> JsResult<Value> {
        Ok(json!(false))
    }
    fn charge_blocked(&self) -> JsResult<Value> {
        Ok(json!(false))
    }
    fn push_log(&self, _e: &str, _d: Value, _l: Lv) {}
    async fn read(&self, _f: Value, _a: Value, _c: Value, _u: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    async fn submit(&self, _op: Value) -> JsResult<Value> {
        Ok(Value::Null)
    }
    fn store_load(&self) -> JsResult<Value> {
        Ok(json!({"actuator": "annahme", "owns": true, "saved": {"mode": 1}}))
    }
    fn store_save(&self, _v: Value) -> JsResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn angenommen_aber_nicht_uebernommen_bleibt_offen_ohne_besitz() {
    let g = Arc::new(Mutex::new(Geraet { wirkt: true, ignoriert: 2, ..Geraet::default() }));
    let core = BatteryCore::new(Some("annahme"), Arc::new(Deps), Driver::A(Arc::new(Annahme(g.clone())))).expect("Aktuator");
    assert!(core.owns());
    let befehle = || g.lock().unwrap().befehle;
    let r = core.release("emergency_stop").await;
    assert_eq!((r["release"].clone(), core.owns(), befehle()), (json!("unconfirmed"), false, 1), "{r}");
    // Ohne Freigabe durch die Wiederholung kein zweiter Befehl.
    core.release("emergency_stop").await;
    assert_eq!(befehle(), 1);
    // Nicht lesbar: nur nachlesen, nichts senden.
    core.rearm_halt_release();
    assert_eq!((core.release("emergency_stop").await["release"].clone(), befehle()), (json!("unconfirmed"), 1));
    // Lesbar, Vorgabe wirkt noch: noch einmal abschalten.
    g.lock().unwrap().lesbar = true;
    for n in [2, 3] {
        core.rearm_halt_release();
        assert_eq!((core.release("emergency_stop").await["release"].clone(), befehle()), (json!("not_applied"), n));
    }
    // Umgesetzt: bestätigt, kein weiterer Befehl.
    core.rearm_halt_release();
    let r = core.release("emergency_stop").await;
    assert_eq!((r["ok"].clone(), r.get("release"), befehle()), (json!(true), None, 3), "{r}");
}
