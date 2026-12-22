//! `services/wallbox/smartwb.js` @84694cce — EVSE-WiFi / smartWB über HTTP GET (`/getParameters`, `/setCurrent`,
//! `/setStatus`). Ohne Watchdog.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, host_call, is_ok, js_max, js_round, n, num_of, parse_json, read_only_res, setting_str};
use crate::wallbox_steps::{StepOpts, may_proceed, step_aborted};

pub struct Smartwb {
    s: Settings,
    io: Io,
}

pub fn create_smartwb_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Smartwb { s, io })
}

impl Smartwb {
    fn host(&self) -> String {
        setting_str(&(self.s)(), "host")
    }
    async fn get(&self, path: &str, write: bool) -> Value {
        match host_call(&self.io, &self.host(), "GET", path, Vec::new(), None, 5000, write).await {
            Err(e) => json!({"ok": false, "error": format!("smartWB: {e}")}),
            Ok(r) if !(200..300).contains(&r.status) => json!({"ok": false, "error": format!("smartWB: HTTP {}", r.status)}),
            Ok(r) => json!({"ok": true, "data": parse_json(&r.body).unwrap_or(Value::String(r.body))}),
        }
    }
    async fn params(&self) -> Result<Value, Value> {
        let r = self.get("/getParameters", false).await;
        let p = if is_ok(&r) { r.pointer("/data/list/0").cloned() } else { None };
        match p {
            Some(p) if p.is_object() || p.is_array() => Ok(p),
            _ => Err(json!({"ok": false, "error": r.get("error").cloned().unwrap_or(json!("smartWB: keine Parameter"))})),
        }
    }
    async fn guarded(&self, paths: impl FnOnce(&Value) -> Vec<String>, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if self.host().is_empty() {
            return json!({"ok": false, "error": "smartWB: keine Adresse eingetragen"});
        }
        let p = match self.params().await {
            Ok(p) => p,
            Err(e) => return e,
        };
        for path in paths(&p) {
            if !may_proceed(o) {
                return step_aborted();
            }
            let r = self.get(&path, true).await;
            if !is_ok(&r) {
                return r;
            }
        }
        json!({"ok": true})
    }
}

fn always(p: &Value) -> bool {
    dvhub_config::js::truthy(p.get("alwaysActive"))
}

#[async_trait]
impl Charger for Smartwb {
    fn kind(&self) -> &'static str {
        "smartwb"
    }
    fn is_configured(&self) -> bool {
        !self.host().is_empty()
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let amps = n(js_max(6.0, a.floor()));
        self.guarded(
            |p| {
                if always(p) {
                    vec![format!("/setCurrent?current={amps}")]
                } else {
                    vec![format!("/setCurrent?current={amps}"), "/setStatus?active=true".into()]
                }
            },
            o,
        )
        .await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.guarded(
            |p| if always(p) { vec!["/setCurrent?current=0".into()] } else { vec!["/setStatus?active=false".into()] },
            &StepOpts::default(),
        )
        .await
    }
    async fn release(&self) -> Value {
        self.guarded(
            |p| {
                let m = num_of(p.get("maxCurrent"));
                let max = n(if m >= 6.0 { m.floor() } else { 16.0 });
                if always(p) {
                    vec![format!("/setCurrent?current={max}")]
                } else {
                    vec![format!("/setCurrent?current={max}"), "/setStatus?active=true".into()]
                }
            },
            &StepOpts::default(),
        )
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        if self.host().is_empty() {
            return json!({"ok": false, "error": "smartWB: keine Adresse eingetragen"});
        }
        let p = match self.params().await {
            Ok(p) => p,
            Err(e) => return e,
        };
        let vs = num_of(p.get("vehicleState"));
        let kw = num_of(p.get("actualPower"));
        let cur = num_of(p.get("actualCurrent"));
        let meter = num_of(p.get("meterReading"));
        let error = vs == 5.0;
        json!({
            "ok": true,
            "connected": if error { Value::Null } else { json!(vs == 2.0 || vs == 3.0) },
            "charging": vs == 3.0,
            "carState": if error { json!("error") } else if vs == 2.0 { json!("waiting") } else { Value::Null },
            "powerW": if kw.is_finite() { n(js_round(kw * 1000.0)) } else { Value::Null },
            "currentA": if cur.is_finite() { n(cur) } else { Value::Null },
            "vehicleSocPct": null,
            "raw": {"vehicleState": n(vs), "alwaysActive": always(&p), "meterKwh": if meter.is_nan() || meter == 0.0 { Value::Null } else { n(meter) }},
        })
    }
}
