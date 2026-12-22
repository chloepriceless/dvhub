//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    /// Grenze von Hand (Node `setDeviceLimit(ski, w, durationS)`).
    pub async fn set_device_limit(&self, ski: &str, w: Option<&Value>, duration_s: Option<&Value>) -> Value {
        // Grenzen anderer Dienste vor der eigenen Sperre holen: der Netzanschluss-Wächter fragt unter seiner Sperre
        // die EEBUS-Geräte ab, sonst warteten beide aufeinander.
        let mut caps: Vec<Value> = Vec::new();
        if self.main_wallbox_ski() == ski {
            caps.push(self.env.ctrl_get("p14aWallboxCapW").unwrap_or(Value::Null));
            caps.push(self.env.grid_connection_cap_w("wallbox").map_or(Value::Null, num));
        }
        let (sent, lpc) = {
            let mut i = self.lock();
            let lpc = get(get(i.ui.devices.get(ski), "entities"), "lpc");
            if !truthy(lpc) {
                return json!({"ok": false, "error": "device has no LPC entity"});
            }
            let lpc = to_js_string(lpc);
            if self.not_halt() {
                return json!({"ok": false, "blocked": true, "error": "emergency_stop_active"});
            }
            let wn = to_number(w);
            let active = wn.is_finite() && wn >= 0.0;
            caps.push(or_null(get(Some(&i.last_shares), &format!("eebus:{ski}"))));
            let caps: Vec<f64> = caps.iter().filter(|x| !x.is_null()).map(|x| to_number(Some(x))).filter(|x| x.is_finite()).collect();
            let limit_w = if active { caps.into_iter().fold(wn, js_min) } else { 0.0 };
            let dur = {
                let d = to_number(duration_s);
                if d.is_nan() { 0.0 } else { d }
            };
            let expires = (dur > 0.0).then(|| self.now() + dur * 1000.0);
            let s = self.write_device_limit(
                &mut i,
                &lpc,
                WriteOpts { w: Some(limit_w), duration_s: dur, active, owner: "manual", expires_at: expires },
            );
            (s, lpc)
        };
        let r = sent.done().await;
        if !is_true(r.get("ok")) {
            self.lock().device_limit_cache.delete(&lpc);
        }
        r
    }

    /// Ladestrom fürs Auto an einer EEBUS-Wallbox (Node `setEvCurrentLimits(ski, ampsPerPhase, {uc})`).
    /// `uc` `None` = Vorgabe `opev`.
    pub async fn set_ev_current_limits(&self, ski: &str, amps_per_phase: Option<&Value>, uc: Option<&Value>) -> Value {
        let uc = uc.cloned().unwrap_or(json!("opev"));
        if uc != json!("opev") && uc != json!("oscev") {
            return json!({"ok": false, "error": "uc must be opev or oscev"});
        }
        let sent = {
            let mut i = self.lock();
            if self.not_halt_blocks() {
                self.note_not_halt_block(&mut i, "ev_current_limits", json!({"ski": ski}));
                return json!({"ok": false, "blocked": true, "error": "emergency_stop_active"});
            }
            let ev = get(i.ui.devices.get(ski), "ev").cloned();
            if !truthy(get(ev.as_ref(), "connected")) {
                return json!({"ok": false, "error": "no ev connected"});
            }
            let amps = match amps_per_phase.filter(|a| !a.is_null()) {
                None => Value::Null,
                Some(Value::Array(a))
                    if (1..=3).contains(&a.len())
                        && a.iter().all(|x| {
                            let n = to_number(Some(x));
                            n.is_finite() && n >= 0.0
                        }) =>
                {
                    Value::Array(a.iter().map(|x| num(to_number(Some(x)))).collect())
                }
                Some(_) => return json!({"ok": false, "error": "ampsPerPhase must be 1 to 3 values >= 0 or null"}),
            };
            let entity = get(ev.as_ref(), "entity").filter(|e| truthy(Some(e))).cloned();
            let cmd = obj(&[
                ("cmd", Some(json!("ev_current_limits"))),
                ("ski", Some(json!(ski))),
                ("entity", entity),
                ("uc", Some(uc)),
                ("amps", Some(amps)),
            ]);
            self.send_in(&mut i, cmd, None)
        };
        sent.done().await
    }

    /// Kennt DVhub die Vorgabe der Steuerbox? (Node `gridLimitKnown()`).
    pub fn grid_limit_known(&self) -> bool {
        let c = self.cfg_now();
        if !c.enabled || self.env.read_only() || !c.has_grid_peer() {
            return true;
        }
        let mut i = self.lock();
        if !i.started_once {
            return false;
        }
        if i.child.is_none() {
            return true;
        }
        let e = i.lpc.effective(self.env.now());
        !(e["state"] == json!("init") && e["limitW"].is_null())
    }
}
