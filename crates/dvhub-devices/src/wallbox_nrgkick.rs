//! `services/wallbox/nrgkick.js` @84694cce — NRGkick Gen2 über die lokale HTTP-API (`/control`, `/info`, `/values`),
//! optional mit Basic Auth.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{
    Charger, ChargerRef, Io, basic_auth, host_call, is_ok, js_max, js_round, n, num_of, parse_json, read_only_res, setting_num_or,
    setting_str,
};
use crate::wallbox_steps::{StepOpts, may_proceed, step_aborted};

pub struct Nrgkick {
    s: Settings,
    io: Io,
}

pub fn create_nrgkick_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Nrgkick { s, io })
}

impl Nrgkick {
    fn host(&self) -> String {
        setting_str(&(self.s)(), "host")
    }
    async fn get(&self, path: &str, write: bool) -> Value {
        let s = (self.s)();
        let mut headers = vec![("accept".to_string(), "application/json".to_string())];
        let user = setting_str(&s, "username");
        if !user.is_empty() {
            headers.push(("authorization".into(), basic_auth(&user, &setting_str(&s, "password"))));
        }
        let timeout = setting_num_or(&s, "timeoutMs", 5000.0) as u64;
        match host_call(&self.io, &self.host(), "GET", path, headers, None, timeout, write).await {
            Err(e) => json!({"ok": false, "error": format!("NRGkick: {e}")}),
            Ok(r) if !(200..300).contains(&r.status) => json!({"ok": false, "error": format!("NRGkick: HTTP {}", r.status)}),
            Ok(r) if r.body.is_empty() => json!({"ok": true, "data": {}}),
            Ok(r) => match parse_json(&r.body) {
                Some(d) => json!({"ok": true, "data": d}),
                None => json!({"ok": false, "error": "NRGkick: ungültige Antwort"}),
            },
        }
    }
    async fn control(&self, query: &str) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if self.host().is_empty() {
            return json!({"ok": false, "error": "NRGkick: keine Adresse eingetragen"});
        }
        let r = self.get(&format!("/control?{query}"), true).await;
        if is_ok(&r) { json!({"ok": true}) } else { r }
    }
}

#[async_trait]
impl Charger for Nrgkick {
    fn kind(&self) -> &'static str {
        "nrgkick"
    }
    fn is_configured(&self) -> bool {
        !self.host().is_empty()
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let set = format!("current_set={}", n(js_max(6.0, a.floor())));
        if !o.limited {
            return self.control(&format!("{set}&charge_pause=0")).await;
        }
        let cur = self.control(&set).await;
        if !is_ok(&cur) {
            return cur;
        }
        if may_proceed(o) { self.control("charge_pause=0").await } else { step_aborted() }
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.control("charge_pause=1").await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let info = self.get("/info", false).await;
        let rated = if is_ok(&info) { num_of(info.pointer("/data/general/rated_current")) } else { f64::NAN };
        let a = if rated.is_finite() && rated >= 6.0 { rated.floor() } else { 16.0 };
        self.control(&format!("current_set={}&charge_pause=0", n(a))).await
    }
    async fn status(&self, _fresh: bool) -> Value {
        if self.host().is_empty() {
            return json!({"ok": false, "error": "NRGkick: keine Adresse eingetragen"});
        }
        let r = self.get("/values", false).await;
        if !is_ok(&r) {
            return r;
        }
        let g = r.pointer("/data/general").cloned().filter(|g| dvhub_config::js::truthy(Some(g))).unwrap_or(json!({}));
        let code = match g.get("status") {
            Some(Value::Number(x)) => x.as_f64().unwrap_or(0.0),
            v => {
                let s = if dvhub_config::js::truthy(v) { dvhub_config::js::to_js_string(v).to_uppercase() } else { String::new() };
                match s.as_str() {
                    "STANDBY" => 1.0,
                    "CONNECTED" => 2.0,
                    "CHARGING" => 3.0,
                    "ERROR" => 6.0,
                    "WAKEUP" => 7.0,
                    _ => 0.0,
                }
            }
        };
        let power = num_of(r.pointer("/data/powerflow/total_active_power"));
        let energy = num_of(r.pointer("/data/energy/total_charged_energy"));
        let error = code == 6.0;
        json!({
            "ok": true,
            "connected": if error { Value::Null } else if code == 2.0 || code == 3.0 || code == 7.0 { json!(true) } else if code == 1.0 { json!(false) } else { Value::Null },
            "charging": code == 3.0,
            "carState": if error { json!("error") } else if code == 2.0 { json!("waiting") } else { Value::Null },
            "powerW": if power.is_finite() { n(js_round(power)) } else { Value::Null },
            "currentA": null,
            "vehicleSocPct": null,
            "raw": {"status": n(code), "energyWh": if energy.is_nan() || energy == 0.0 { Value::Null } else { n(energy) }},
        })
    }
}
