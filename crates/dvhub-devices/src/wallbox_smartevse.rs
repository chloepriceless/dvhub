//! `services/wallbox/smartevse.js` @84694cce — SmartEVSE v3 über die REST-API (`GET/POST /settings`): Modus 1
//! (Normal) mit `override_current` (0,1 A), Stopp = Modus 0, Freigeben = Modus von vorher.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{
    Charger, ChargerRef, Io, host_call, is_ok, js_max, js_max_of, js_min, js_round, n, num_of, parse_json, read_only_res, setting_str,
};
use crate::wallbox_steps::{StepOpts, below_min};

/// Merker für „Freigeben“.
struct Kept {
    /// Modus des Kunden vor der ersten DVhub-Vorgabe.
    customer: f64,
    /// Modi, in denen die Box durch DVhub stehen kann. Nach einer bestätigten Vorgabe und nach jedem Lesen ist das genau einer. Nur
    /// solange offen ist, ob eine Vorgabe ankam (Antwort verloren oder abgelehnt), steht der davor mit drin. Steht die Box in keinem
    /// davon, hat der Kunde inzwischen selbst gewählt.
    ours: Vec<f64>,
}

pub struct Smartevse {
    s: Settings,
    io: Io,
    prev_mode: Mutex<Option<Kept>>,
}

pub fn create_smartevse_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Smartevse { s, io, prev_mode: Mutex::new(None) })
}

fn rejected(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| s.to_lowercase().contains("not allowed"))
}

enum Q {
    Res(Value),
    Query(Option<String>),
}

impl Smartevse {
    fn host(&self) -> String {
        setting_str(&(self.s)(), "host")
    }
    async fn request(&self, method: &str, path: &str) -> Value {
        let headers = if method == "POST" { vec![("content-length".to_string(), "0".to_string())] } else { Vec::new() };
        match host_call(&self.io, &self.host(), method, path, headers, None, 5000, method == "POST").await {
            Err(e) => json!({"ok": false, "error": format!("SmartEVSE: {e}")}),
            Ok(r) if !(200..300).contains(&r.status) => json!({"ok": false, "error": format!("SmartEVSE: HTTP {}", r.status)}),
            Ok(r) => match parse_json(&r.body) {
                Some(d) => json!({"ok": true, "data": d}),
                None => json!({"ok": false, "error": "SmartEVSE: Antwort kein JSON"}),
            },
        }
    }
    async fn post(&self, query: &str) -> Value {
        let r = self.request("POST", &format!("/settings?{query}")).await;
        if !is_ok(&r) {
            return r;
        }
        let bad = ["mode", "override_current"].into_iter().find(|k| rejected(r.get("data").and_then(|d| d.get(*k))));
        match bad {
            Some(b) => {
                json!({"ok": false, "error": format!("SmartEVSE: {b} nicht erlaubt (Lastverteil-Node oder außerhalb current_min…current_max?)")})
            }
            None => json!({"ok": true}),
        }
    }
    async fn guarded(&self, f: impl FnOnce(&Value) -> Q) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        if self.host().is_empty() {
            return json!({"ok": false, "error": "SmartEVSE: keine Adresse eingetragen"});
        }
        let g = self.request("GET", "/settings").await;
        if !is_ok(&g) {
            return g;
        }
        let d = g.get("data").filter(|d| dvhub_config::js::truthy(Some(d))).cloned().unwrap_or(json!({}));
        match f(&d) {
            Q::Res(v) => v,
            Q::Query(Some(q)) if !q.is_empty() => self.post(&q).await,
            Q::Query(_) => json!({"ok": true}),
        }
    }
    fn prev(&self) -> std::sync::MutexGuard<'_, Option<Kept>> {
        self.prev_mode.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    /// Den gelesenen Modus `m` mit dem Merker abgleichen. Steht die Box in einem Modus von DVhub, ist ab jetzt nur noch dieser offen.
    /// Steht sie in keinem, hat der Kunde gewählt: `m` ist ab jetzt sein Modus; der früher gemerkte ist überholt (sonst nähme ihm ein
    /// späteres Freigeben die neue Wahl wieder weg).
    fn observe(&self, m: f64) {
        if let Some(k) = self.prev().as_mut().filter(|_| is_mode(m)) {
            if k.ours.contains(&m) {
                k.ours = vec![m];
            } else {
                *k = Kept { customer: m, ours: Vec::new() };
            }
        }
    }
    /// Die Box hat die Vorgabe `set` angenommen: Sie steht jetzt in genau diesem Modus. Ein früherer Modus von DVhub zählt nicht mehr,
    /// sonst hielte ein späteres Freigeben die Wahl des Kunden (etwa „Aus“ nach DVhubs eigenem Stopp) für die von DVhub (R3-1-3).
    fn confirm(&self, set: Option<f64>, r: &Value) {
        if let (Some(x), true, Some(k)) = (set, is_ok(r), self.prev().as_mut()) {
            k.ours = vec![x];
        }
    }
    /// DVhub stellt gleich von `m` auf `ours` um: den Modus des Kunden festhalten (den schon gemerkten, sonst `m`).
    fn remember(&self, m: f64, ours: f64) {
        let mut p = self.prev();
        match p.as_mut() {
            Some(k) if !k.ours.contains(&ours) => k.ours.push(ours),
            Some(_) => {}
            None if is_mode(m) => *p = Some(Kept { customer: m, ours: vec![ours] }),
            None => {}
        }
    }
}

fn is_mode(m: f64) -> bool {
    m.is_finite() && m.fract() == 0.0
}

fn or_dflt(x: f64, d: f64) -> f64 {
    if x.is_nan() || x == 0.0 { d } else { x }
}

#[async_trait]
impl Charger for Smartevse {
    fn kind(&self) -> &'static str {
        "smartevse"
    }
    fn is_configured(&self) -> bool {
        !self.host().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        m == "dvhubState"
    }
    /// DVhubs Ladung = Modus Normal/Smart mit genau einem der eigenen Ströme als Vorgabe.
    async fn dvhub_state(&self, currents: &[f64]) -> Value {
        let g = if self.host().is_empty() { Value::Null } else { self.request("GET", "/settings").await };
        let d = g.get("data").filter(|d| is_ok(&g) && d.is_object()).cloned().unwrap_or(Value::Null);
        let (m, set) = (num_of(d.get("mode_id")), num_of(d.pointer("/settings/override_current")));
        if !m.is_finite() || !set.is_finite() || currents.is_empty() {
            return json!({"known": false});
        }
        let lo = or_dflt(num_of(d.pointer("/settings/current_min")), 6.0);
        let hi = or_dflt(num_of(d.pointer("/settings/current_max")), 16.0);
        let ours = currents.iter().filter(|a| a.is_finite()).any(|a| js_min(hi, js_max(lo, a.floor())) * 10.0 == set);
        // Modus des Kunden und kein Strom von DVhub mehr (auch nach einem Freigeben, dessen Antwort verloren ging): nichts mehr
        // zurückzugeben. Steht der Strom noch, braucht das Freigeben den Modus.
        let mut p = self.prev();
        if !ours && p.as_ref().is_some_and(|k| k.customer == m) {
            *p = None;
        }
        drop(p);
        json!({"known": true, "active": (m == 1.0 || m == 3.0) && ours})
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let mut set = None;
        let r = self
            .guarded(|d| {
                let lo = or_dflt(num_of(d.pointer("/settings/current_min")), 6.0);
                if o.limited && a.floor() < lo {
                    return Q::Res(below_min());
                }
                let hi = or_dflt(num_of(d.pointer("/settings/current_max")), 16.0);
                let da = js_min(hi, js_max(lo, a.floor())) * 10.0;
                let m = num_of(d.get("mode_id"));
                self.observe(m);
                if m == 1.0 || m == 3.0 {
                    return Q::Query(if num_of(d.pointer("/settings/override_current")) == da {
                        None
                    } else {
                        Some(format!("override_current={}", n(da)))
                    });
                }
                self.remember(m, 1.0);
                set = Some(1.0);
                Q::Query(Some(format!("mode=1&override_current={}", n(da))))
            })
            .await;
        self.confirm(set, &r);
        r
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        let mut set = None;
        let r = self
            .guarded(|d| {
                let m = num_of(d.get("mode_id"));
                self.observe(m);
                if m == 0.0 {
                    return Q::Query(None);
                }
                self.remember(m, 0.0);
                set = Some(0.0);
                Q::Query(Some("mode=0".into()))
            })
            .await;
        self.confirm(set, &r);
        r
    }
    async fn release(&self) -> Value {
        let r = self
            .guarded(|d| {
                let m = num_of(d.get("mode_id"));
                // Der Modus, auf den zurückgestellt wird; `None` lässt ihn unberührt.
                let back = match self.prev().as_ref() {
                    // Modus nicht lesbar (R3-1-4): Hat DVhub einen gesetzt, zurück zu dem des Kunden. Sonst nichts schreiben.
                    Some(k) if !is_mode(m) => (!k.ours.is_empty()).then_some(k.customer),
                    None if !is_mode(m) => None,
                    // Die Box steht noch in einem Modus von DVhub: zurück zu dem des Kunden.
                    Some(k) if k.ours.contains(&m) => Some(k.customer),
                    // Der Kunde hat inzwischen selbst gewählt (auch Aus oder Pause): stehen lassen.
                    Some(_) => None,
                    // Kein Merker (etwa nach einem Neustart): eine ausgeschaltete Box lädt wieder normal.
                    None if m == 0.0 || m == 4.0 => Some(1.0),
                    None => None,
                };
                Q::Query(Some(match back.filter(|b| *b != m) {
                    Some(b) => format!("disable_override_current=1&mode={}", n(b)),
                    None => "disable_override_current=1".into(),
                }))
            })
            .await;
        // Erst vergessen, wenn die Box den Modus angenommen hat: eine Wiederholung braucht ihn noch.
        if is_ok(&r) {
            *self.prev() = None;
        }
        r
    }
    async fn status(&self, _fresh: bool) -> Value {
        if self.host().is_empty() {
            return json!({"ok": false, "error": "SmartEVSE: keine Adresse eingetragen"});
        }
        let g = self.request("GET", "/settings").await;
        if !is_ok(&g) {
            return g;
        }
        let d = g.get("data").filter(|d| dvhub_config::js::truthy(Some(d))).cloned().unwrap_or(json!({}));
        let sid = num_of(d.pointer("/evse/state_id"));
        let err_id = num_of(d.pointer("/evse/error_id"));
        let error = err_id > 0.0;
        let meter = d.get("ev_meter").filter(|m| dvhub_config::js::truthy(Some(m)) && m.get("description") != Some(&json!("Disabled")));
        let cur: Vec<f64> = meter
            .map(|m| ["L1", "L2", "L3"].iter().map(|k| num_of(m.pointer(&format!("/currents/{k}")))).filter(|x| x.is_finite()).collect())
            .unwrap_or_default();
        let soc = num_of(d.pointer("/ev_state/computed_soc"));
        let power = meter.map(|m| num_of(m.get("import_active_power"))).filter(|p| p.is_finite());
        let energy = meter.map(|m| num_of(m.get("total_wh"))).filter(|e| !e.is_nan() && *e != 0.0);
        json!({
            "ok": true,
            "connected": if error { Value::Null } else { json!(sid != 0.0) },
            "charging": sid == 2.0 || sid == 3.0,
            "carState": if error { json!("error") } else if sid == 1.0 || sid == 9.0 || sid == 10.0 || (11.0..=14.0).contains(&sid) { json!("waiting") } else { Value::Null },
            "powerW": power.map_or(Value::Null, |p| n(js_round(p))),
            "currentA": if cur.is_empty() { Value::Null } else { n(js_max_of(&cur) / 10.0) },
            "vehicleSocPct": if soc > 0.0 && soc <= 100.0 { n(soc) } else { Value::Null },
            "raw": {"modeId": n(num_of(d.get("mode_id"))), "stateId": n(sid), "errorId": n(if err_id.is_nan() || err_id == 0.0 { 0.0 } else { err_id }), "energyWh": energy.map_or(Value::Null, n)},
        })
    }
}
