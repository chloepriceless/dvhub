//! `services/wallbox/warp.js` @84694cce — TinkerForge WARP Charger über die HTTP-API: „externe Steuerung“
//! (`evse/external_enabled`) und Strom (`evse/external_current`, mA, höchstens 32 A).

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{
    Charger, ChargerRef, Io, host_call, is_ok, js_max, js_min, js_round, n, num_of, parse_json, read_only_res, setting_num_or, setting_str,
};
use crate::wallbox_steps::{StepOpts, may_proceed, step_aborted};

pub struct Warp {
    s: Settings,
    io: Io,
    /// „Externe Steuerung“ von DVhub eingeschaltet und quittiert.
    slot_on: AtomicBool,
    /// Freigeben gescheitert, Ausgang offen (Antwort evtl. nur verloren): der Nachweis `slot_on` bleibt, der nächste Ladebefehl
    /// verlässt sich aber nicht darauf, dass der Platz noch belegt ist.
    release_open: AtomicBool,
}

pub fn create_warp_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Warp { s, io, slot_on: AtomicBool::new(false), release_open: AtomicBool::new(false) })
}

impl Warp {
    fn host(&self) -> String {
        setting_str(&(self.s)(), "host")
    }
    async fn call(&self, path: &str, body: Option<Value>) -> Value {
        let timeout = setting_num_or(&(self.s)(), "timeoutMs", 5000.0) as u64;
        let payload = body.map(|b| dvhub_core::http::json_text(&b));
        let mut headers = vec![("accept".to_string(), "application/json".to_string())];
        if let Some(p) = &payload {
            headers.push(("content-type".into(), "application/json".into()));
            headers.push(("content-length".into(), p.len().to_string()));
        }
        let method = if payload.is_some() { "POST" } else { "GET" };
        let write = payload.is_some();
        match host_call(&self.io, &self.host(), method, &format!("/{path}"), headers, payload, timeout, write).await {
            Err(e) => json!({"ok": false, "error": format!("WARP: {e}")}),
            Ok(r) if !(200..300).contains(&r.status) => {
                json!({"ok": false, "status": r.status, "error": format!("WARP: HTTP {} ({path})", r.status)})
            }
            Ok(r) => {
                let data = if r.body.is_empty() { Value::Null } else { parse_json(&r.body).unwrap_or(Value::String(r.body)) };
                json!({"ok": true, "data": data})
            }
        }
    }
    async fn post(&self, path: &str, body: Value) -> Value {
        self.call(path, Some(body)).await
    }
    fn guard(&self) -> Option<Value> {
        if self.io.read_only() {
            return Some(read_only_res());
        }
        if self.host().is_empty() {
            return Some(json!({"ok": false, "error": "WARP: keine Adresse eingetragen"}));
        }
        None
    }
}

#[async_trait]
impl Charger for Warp {
    fn kind(&self) -> &'static str {
        "warp"
    }
    fn is_configured(&self) -> bool {
        !self.host().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        m == "dvhubState"
    }
    /// DVhubs Ladung = eigener Steuerplatz belegt und die Box erlaubt genau einen der eigenen Ströme. Weicht der Strom ab, bestimmt
    /// ihn ein anderer Platz: dann ist nichts bewiesen.
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        if self.host().is_empty() || !self.slot_on.load(Ordering::SeqCst) {
            return json!({"known": false});
        }
        let st = self.call("evse/state", None).await;
        let allowed = num_of(st.pointer("/data/allowed_charging_current"));
        let ours = currents.iter().filter(|a| a.is_finite()).any(|a| js_min(32000.0, js_max(6.0, a.floor()) * 1000.0) == allowed);
        if is_ok(&st) && ours { json!({"known": true, "active": true}) } else { json!({"known": false}) }
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if let Some(r) = self.guard() {
            return r;
        }
        let ma = js_max(6.0, a.floor()) * 1000.0;
        let cur = json!({"current": n(js_min(32000.0, ma))});
        let slot_on = self.slot_on.load(Ordering::SeqCst) && !self.release_open.load(Ordering::SeqCst);
        if o.limited && !slot_on {
            let pre = self.post("evse/external_current", cur.clone()).await;
            if !is_ok(&pre) {
                return pre;
            }
            if !may_proceed(o) {
                return step_aborted();
            }
        }
        let known = o.limited && slot_on;
        if known {
            let c = self.post("evse/external_current", cur.clone()).await;
            if !is_ok(&c) {
                return c;
            }
            if !may_proceed(o) {
                return step_aborted();
            }
        }
        let en = self.post("evse/external_enabled", json!({"enabled": true})).await;
        if !is_ok(&en) {
            return en;
        }
        self.slot_on.store(true, Ordering::SeqCst);
        self.release_open.store(false, Ordering::SeqCst);
        if known {
            return json!({"ok": true});
        }
        if !may_proceed(o) {
            return step_aborted();
        }
        let r = self.post("evse/external_current", cur).await;
        if is_ok(&r) { json!({"ok": true}) } else { r }
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if let Some(r) = self.guard() {
            return r;
        }
        let r = self.post("evse/external_current", json!({"current": 0})).await;
        if is_ok(&r) { json!({"ok": true}) } else { r }
    }
    async fn release(&self) -> Value {
        if let Some(r) = self.guard() {
            return r;
        }
        let r = self.post("evse/external_enabled", json!({"enabled": false})).await;
        self.release_open.store(!is_ok(&r), Ordering::SeqCst);
        if !is_ok(&r) {
            return r;
        }
        self.slot_on.store(false, Ordering::SeqCst);
        json!({"ok": true})
    }
    async fn status(&self, _fresh: bool) -> Value {
        if self.host().is_empty() {
            return json!({"ok": false, "error": "WARP: keine Adresse eingetragen"});
        }
        let st = self.call("evse/state", None).await;
        let d = match st.get("data") {
            Some(d @ Value::Object(_)) if is_ok(&st) => d.clone(),
            Some(d @ Value::Array(_)) if is_ok(&st) => d.clone(),
            _ => {
                return json!({"ok": false, "error": st.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).cloned().unwrap_or(json!("WARP: keine Antwort"))});
            }
        };
        let m = self.call("meter/values", None).await;
        let cs = num_of(d.get("charger_state"));
        let mdata = m.get("data").filter(|_| is_ok(&m));
        let power = mdata
            .filter(|x| dvhub_config::js::truthy(Some(x)))
            .map(|x| num_of(x.get("power")))
            .filter(|p| p.is_finite())
            .map_or(Value::Null, |p| n(js_round(p)));
        let allowed = num_of(d.get("allowed_charging_current"));
        let or_null = |v: Option<&Value>| v.filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
        json!({
            "ok": true,
            "connected": if cs == 4.0 { Value::Null } else { json!((1.0..=3.0).contains(&cs)) },
            "charging": cs == 3.0,
            "carState": if cs == 4.0 { json!("error") } else if cs == 1.0 || cs == 2.0 { json!("waiting") } else { Value::Null },
            "powerW": power,
            "currentA": if allowed.is_finite() { n(js_round(allowed / 1000.0)) } else { Value::Null },
            "vehicleSocPct": null,
            "raw": {"chargerState": n(cs), "iec61851State": or_null(d.get("iec61851_state")), "errorState": or_null(d.get("error_state")), "energyKwh": if is_ok(&m) { or_null(mdata.and_then(|x| x.get("energy_abs"))) } else { Value::Null }},
        })
    }
}
