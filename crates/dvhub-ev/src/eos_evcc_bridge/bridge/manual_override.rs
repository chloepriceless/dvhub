//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn end_override(&self, reason: &str, cfg: &Value, bc: &BridgeConfig) -> Result<Value, String> {
        let ended = self.s().override_.take();
        self.persist_override();
        let eg = |k: &str| ended.as_ref().and_then(|o| nn(g(o, k))).cloned().unwrap_or(Value::Null);
        self.log("ev_override_end", json!({"reason": reason, "powerW": eg("powerW"), "startedAt": eg("startedAt")}));
        let last = self.s().last_sent.clone();
        let tgt: Option<(String, f64)> = match ended.as_ref().and_then(|o| g(o, "target")).filter(|t| truthy(Some(t))) {
            Some(t) => Some((to_js_string(t.get("charger")), opt_num(t.get("loadpoint")).unwrap_or(f64::NAN))),
            None => last.as_ref().filter(|l| truthy(g(l, "override"))).map(|l| {
                (
                    str_of(g(l, "charger")).filter(|c| !c.is_empty()).unwrap_or(&bc.charger).to_string(),
                    opt_num(g(l, "loadpoint")).unwrap_or(bc.loadpoint),
                )
            }),
        };
        let last_override = last.as_ref().is_some_and(|l| truthy(g(l, "override")));
        let Some((tch, tlp_raw)) = tgt else { return Ok(Value::Null) };
        let tkey = target_key(&tch, &ns(tlp_raw));
        if !(self.s().owned.contains_key(&tkey) || last_override) {
            return Ok(Value::Null);
        }
        let mode = match eg("prevMode") {
            Value::String(s) if !s.is_empty() => s,
            _ => bc.stop_mode.clone(),
        };
        let tlp = if tlp_raw.is_nan() { bc.loadpoint } else { tlp_raw };
        let hint = |why: &str| {
            let key = format!("evcc:{}", ns(tlp));
            let e = self.owned(&key).unwrap_or_else(|| {
                obj! {"charger" => "evcc", "loadpoint" => num(tlp), "identity" => wallbox_identity(cfg, "evcc"), "cmd" => "stop", "confirmed" => false, "gridCap" => false}
            });
            self.set_owned(&key, Some(spread(&e, obj! {"restore" => json!({"mode": mode, "reason": why, "at": self.iso_now()})})));
            self.log(
                "ev_override_restore_deferred",
                json!({"mode": mode, "loadpoint": if tlp_raw.is_nan() { Value::Null } else { num(tlp_raw) }, "reason": why}),
            );
        };
        if bc.enabled && self.pro() {
            if let Some(ls) = self.s().last_sent.as_mut() {
                set(ls, "key", Value::Null);
                set(ls, "override", json!(false));
            }
            return Ok(Value::Null);
        }
        if self.paused() {
            if tch == "evcc" {
                hint("paused");
            }
            if let Some(ls) = self.s().last_sent.as_mut() {
                set(ls, "override", json!(false));
            }
            return Ok(json!({"ok": true, "paused": true}));
        }
        if tch == "evcc" {
            let evcc_tgt = bc.with_target("evcc", tlp);
            let cap_now = self.grid_cap_w();
            if let Some(cap) = cap_now {
                let (charge, _, _) = grid_cap_amps(evcc_tgt.max_current_a, &evcc_tgt, Some(cap));
                if !charge {
                    let cap_key = tk_bc(&evcc_tgt);
                    if let Some(ce) = self.owned(&cap_key).filter(|c| !is_true(g(c, "capOffTried"))) {
                        self.set_owned(&cap_key, Some(spread(&ce, obj! {"capOffTried" => true})));
                    }
                    let res = self.hard_stop(cfg, &evcc_tgt, None).await?;
                    if !ok(&res) {
                        let mut ov = obj! {
                            "kind" => "stop", "powerW" => Value::Null, "requestedW" => Value::Null,
                            "startedAt" => match eg("startedAt") { Value::Null => Value::String(self.iso_now()), v => v },
                            "until" => Value::Null, "seenConnected" => is_true(ended.as_ref().and_then(|o| g(o, "seenConnected"))),
                        };
                        // `prevMode`/`target` stehen in Node immer im Objekt (auch `undefined`, fällt in JSON weg)
                        if let Some(v) = ended.as_ref().and_then(|o| g(o, "prevMode")) {
                            set(&mut ov, "prevMode", v.clone());
                        }
                        if let Some(v) = ended.as_ref().and_then(|o| g(o, "target")) {
                            set(&mut ov, "target", v.clone());
                        }
                        set(&mut ov, "auto", json!("grid_cap_stop_failed"));
                        self.s().override_ = Some(ov);
                        self.persist_override();
                        self.warn(
                            "ev_override_error",
                            json!({"charger": "evcc", "error": err_text(&res, "stop failed"), "reason": reason, "keptAs": "stop"}),
                        );
                        return Ok(res);
                    }
                    if let Some(ls) = self.s().last_sent.as_mut() {
                        set(ls, "override", json!(false));
                        set(ls, "key", Value::Null);
                    }
                    hint("grid_cap");
                    return Ok(res);
                }
                if let Some(ls) = self.s().last_sent.as_mut() {
                    set(ls, "override", json!(false));
                    set(ls, "key", Value::Null);
                }
                hint("grid_cap");
                return Ok(json!({"ok": true, "deferred": true}));
            }
            let c = self.need_charger(cfg, &evcc_tgt.with_stop_mode(&mode))?;
            let res = c.stop(false).await?;
            if ok(&res) {
                self.s().last_sent = None;
                let k = tk_bc(&evcc_tgt);
                if let Some(cur) = self.owned(&k) {
                    self.set_owned(&k, Some(spread(&cur, obj! {"dvhubModes" => json!([])})));
                }
            } else {
                self.log("ev_override_error", json!({"charger": "evcc", "error": err_text(&res, "stop failed"), "reason": reason}));
            }
            return Ok(res);
        }
        if self.s().last_sent.is_none()
            && let Some(e) = self.owned(&tkey)
        {
            self.s().last_sent =
                Some(obj! {"key" => Value::Null, "charger" => or_null(g(&e, "charger")), "loadpoint" => or_null(g(&e, "loadpoint")),
                "action" => or_null(g(&e, "cmd")), "currentA" => Value::Null, "at" => Value::Null});
        }
        self.release_if_needed(cfg, bc).await
    }

    pub(super) fn customer_phases(&self, bc: &BridgeConfig) -> f64 {
        let ph = to_number(self.find_loadpoint(bc.loadpoint).as_ref().and_then(|l| l.get("phasesConfigured")));
        if ph == 1.0 {
            1.0
        } else if ph == 3.0 {
            3.0
        } else {
            bc.phases
        }
    }

    pub(super) fn ov_get(&self, k: &str) -> Option<Value> {
        self.s().override_.as_ref().and_then(|o| g(o, k)).cloned()
    }

    pub(super) fn ov_set(&self, k: &str, v: Value) {
        if let Some(o) = self.s().override_.as_mut() {
            set(o, k, v);
        }
    }

    pub(super) fn set_last_sent(&self, ls: Option<Obj>) {
        self.s().last_sent = ls;
    }

    pub(super) fn last_sent_key(&self) -> Value {
        self.s().last_sent.as_ref().and_then(|l| g(l, "key")).cloned().unwrap_or(Value::Null)
    }

    pub(super) fn set_error(&self, e: Value) {
        self.s().last_error = e;
    }

    pub(super) async fn override_tick(&self, cfg: &Value, bc: &BridgeConfig, force: bool, paused: bool) -> Result<Value, String> {
        if !paused
            && let Some(u) = self.ov_get("until").filter(|u| truthy(Some(u)))
            && str_of(Some(&u)).and_then(date_parse).is_some_and(|t| t as f64 <= self.now())
        {
            self.end_override("expired", cfg, bc).await?;
            return Ok(Value::Null);
        }
        let charger = self.need_charger(cfg, bc)?;
        if !charger.is_configured() {
            return Ok(json!({"ok": false, "skipped": format!("{} not configured", bc.charger)}));
        }
        if !self.pro() {
            self.end_override("pro required", cfg, bc).await?;
            return Ok(json!({"ok": false, "skipped": "pro required"}));
        }
        self.ov_set("target", json!({"charger": bc.charger, "loadpoint": num(bc.loadpoint)}));
        let st = charger.status(false).await.ok();
        let st_ok = st.as_ref().is_some_and(ok);
        let seen = is_true(self.ov_get("seenConnected").as_ref());
        if st_ok && st.as_ref().is_some_and(|s| is_true(s.get("connected"))) && !seen {
            self.ov_set("seenConnected", json!(true));
            self.persist_override();
        }
        let seen = is_true(self.ov_get("seenConnected").as_ref());
        if !paused && st_ok && st.as_ref().is_some_and(|s| s.get("connected") == Some(&Value::Bool(false))) && seen {
            self.end_override("unplugged", cfg, bc).await?;
            return Ok(Value::Null);
        }
        let st_mode = st.as_ref().and_then(|s| s.get("raw")).and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null);
        let lp_v = num(bc.loadpoint);
        let prefix = format!("{}:{}", bc.charger, ns(bc.loadpoint));
        if str_of(self.ov_get("kind").as_ref()) == Some("stop") {
            let key = format!("{prefix}:override:stop");
            if !force && self.last_sent_key().as_str() == Some(&key) {
                let drift = charger.kind == "evcc" && st_ok && st_mode != json!("off");
                if !drift {
                    self.set_error(Value::Null);
                    self.restore_phases(cfg, bc, "override_stop").await?;
                    return Ok(json!({"ok": true, "unchanged": true, "override": true}));
                }
                self.log("eos_evcc_mode_corrected", json!({"loadpoint": lp_v, "found": st_mode, "expected": "off", "override": true}));
            }
            let res = if charger.kind == "evcc" {
                self.need_charger(cfg, &bc.with_stop_mode("off"))?.stop(false).await?
            } else {
                charger.stop(false).await?
            };
            if !ok(&res) {
                let e = err_text(&res, "wallbox write failed");
                self.set_error(e.clone());
                self.log("ev_override_error", json!({"charger": charger.kind, "error": e, "kind": "stop"}));
                return Ok(json!({"ok": false, "error": e, "override": true}));
            }
            self.set_error(Value::Null);
            let ls = obj! {"key" => key, "charger" => bc.charger.clone(), "action" => "stop", "currentA" => Value::Null, "chargePowerW" => 0,
            "loadpoint" => lp_v, "mode" => "off", "released" => false, "override" => true, "slotTs" => Value::Null, "at" => self.iso_now()};
            self.set_last_sent(Some(ls.clone()));
            self.log("ev_override_command", Value::Object(ls.clone()));
            self.restore_phases(cfg, bc, "override_stop").await?;
            return Ok(json!({"ok": true, "sent": ls, "override": true}));
        }
        let one_phase =
            bc.phases == 1.0 || (charger.kind == "evcc" && self.phases_hands_off(&tk_bc(bc)) && self.customer_phases(bc) == 1.0);
        let power_w = to_number(self.ov_get("powerW").as_ref());
        let base_a = power_to_current_a(power_w, &if one_phase { BridgeConfig { phases: 1.0, ..bc.clone() } } else { bc.clone() });
        let (mut charge, mut current_a, mut cap_w) = grid_cap_amps(base_a, bc, self.grid_cap_w());
        if one_phase && bc.min_current_a > bc.one_phase_max_a {
            charge = false;
            current_a = f64::NAN;
            cap_w = None;
        }
        if !charge {
            let key = format!("{prefix}:override:grid-cap");
            let drift = charger.kind == "evcc" && st_ok && st_mode != json!("off");
            let same_key = self.last_sent_key().as_str() == Some(&key);
            if force || !same_key || drift {
                if drift && same_key {
                    self.log("eos_evcc_mode_corrected", json!({"loadpoint": lp_v, "found": st_mode, "expected": "off", "override": true}));
                }
                let res = self.hard_stop(cfg, bc, Some(&charger)).await?;
                if !ok(&res) {
                    return Ok(json!({"ok": false, "error": err_text(&res, "wallbox write failed"), "override": true}));
                }
                let ls = obj! {"key" => key, "charger" => bc.charger.clone(), "action" => "stop", "currentA" => Value::Null, "loadpoint" => lp_v.clone(),
                "mode" => if charger.kind == "evcc" { json!("off") } else { Value::Null }, "released" => false, "override" => true,
                "gridCapW" => cap_w.map_or(Value::Null, num), "at" => self.iso_now()};
                self.set_last_sent(Some(ls));
                self.log("ev_override_grid_cap", json!({"capW": cap_w.map_or(Value::Null, num)}));
            }
            return Ok(json!({"ok": true, "override": true, "gridCapW": cap_w.map_or(Value::Null, num)}));
        }
        let key_a = if cap_w.is_some() { whole_for(&bc.charger, current_a) } else { current_a };
        let key = format!("{prefix}:override:{}", ns(key_a));
        if !force && self.last_sent_key().as_str() == Some(&key) {
            let drift = charger.kind == "evcc" && st_ok && st_mode != json!("now");
            if !drift {
                self.set_error(Value::Null);
                return Ok(json!({"ok": true, "unchanged": true, "override": true}));
            }
            self.log("eos_evcc_mode_corrected", json!({"loadpoint": lp_v, "found": st_mode, "expected": "now", "override": true}));
        }
        let result = charger.charge(current_a, None, false).await?;
        if result == paused_v() {
            return Ok(json!({"ok": false, "skipped": "paused", "override": true}));
        }
        if result == limits_unknown_v() {
            return Ok(json!({"ok": false, "skipped": "limits_unknown", "override": true}));
        }
        if !ok(&result) && !has(&result, "stopped") {
            let e = err_text(&result, "wallbox write failed");
            self.set_error(e.clone());
            self.log("ev_override_error", json!({"charger": charger.kind, "error": e}));
            return Ok(json!({"ok": false, "error": e, "override": true}));
        }
        self.set_error(Value::Null);
        if let Some(foreign) = st.as_ref().and_then(|s| s.get("foreignClaim")).filter(|f| truthy(Some(f))) {
            let disabled = str_of(foreign.get("state")) == Some("disabled");
            let fa = opt_num(foreign.get("chargeCurrentA"));
            if disabled || fa.is_some_and(|a| a < current_a) {
                let what = if disabled { "gesperrt".to_string() } else { format!("{} A", to_js_string(foreign.get("chargeCurrentA"))) };
                self.set_error(Value::String(format!(
                    "Ein anderer Regler hält an der Wallbox einen eigenen Auftrag ({what}) — der Ladestrom lässt sich nicht erhöhen."
                )));
                self.log("wallbox_foreign_claim", json!({"charger": charger.kind, "wantedA": num(current_a), "foreign": foreign}));
            }
        }
        self.mark_grid_cap(bc, cap_w.is_some());
        self.s().charge_key_for = Some((format!("{prefix}:override:"), bc.charger.clone()));
        let stopped = has(&result, "stopped");
        let ls = obj! {"key" => key, "charger" => bc.charger.clone(), "action" => if stopped { "stop" } else { "charge" },
        "currentA" => if stopped { Value::Null } else { num(current_a) }, "chargePowerW" => or_null(self.ov_get("powerW").as_ref()),
        "loadpoint" => lp_v, "mode" => if stopped { "off" } else { "now" }, "released" => false, "override" => true,
        "slotTs" => Value::Null, "at" => self.iso_now()};
        self.set_last_sent(Some(ls.clone()));
        self.log("ev_override_command", Value::Object(ls.clone()));
        Ok(json!({"ok": true, "sent": ls, "override": true}))
    }
}
