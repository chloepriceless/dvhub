//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn manual_direct(&self, cfg: &Value, bc: &BridgeConfig, mode: &str, command: ModeCommand) -> R {
        let charger = self.need_charger(cfg, bc)?;
        let key = tk_bc(bc);
        let ident = charger.ident.clone();
        let lim = self.charge_limit(&bc.charger, bc.loadpoint, bc);
        if mode == "off" || lim.is_none() {
            self.set_deferred(&key, false);
            let me = self.me.clone();
            let (bcc, off) = (bc.clone(), mode == "off");
            let proceed: Proceed = Arc::new(move || {
                let Some(b) = me.upgrade() else { return false };
                !b.paused() && (off || b.charge_limit(&bcc.charger, bcc.loadpoint, &bcc).is_none())
            });
            self.s().box_max.insert(key.clone(), Proof { identity: ident.clone(), amps: None, req_a: None, up_to: None, stopping: off });
            let res = command(EvccStepOpts { proceed: Some(proceed), ..EvccStepOpts::default() }).await;
            let amps = if mode == "now" {
                Some(bc.max_current_a)
            } else if off {
                Some(0.0)
            } else {
                None
            };
            self.note_result(&key, &ident, &res, amps);
            if ok(&res) && mode != "now" && !off {
                self.s().box_max.remove(&key);
            }
            return Ok(res);
        }
        let (cap_w, lim_a) = lim.unwrap_or((0.0, 0.0));
        let need_w = js_max(NORM_MIN_A, bc.min_current_a) * bc.voltage_v * bc.phases;
        if lim_a == 0.0 {
            if !self.proven(&key, &ident, 0.0) {
                let res = self.cap_only(false, charger.stop(false)).await?;
                if !ok(&res) {
                    return Ok(res);
                }
                self.mark_grid_cap(bc, true);
            }
            if mode == "now" {
                self.set_deferred(&key, false);
                return Ok(Self::power_limit_active(cap_w, need_w));
            }
            return Ok(self.defer_automatic(bc, &key, &ident, mode));
        }
        let amps = js_min(bc.max_current_a, lim_a);
        let limited = json!({"ok": true, "mode": mode, "limited": true, "currentA": num(amps), "limitW": num(cap_w)});
        let at = self.iso_now();
        let prev = self.owned(&key);
        let steered = self.s().override_.is_some() || (bc.enabled && self.pro());
        let remember = |kind: &str, action: &str| {
            if !steered {
                self.set_last_sent(Some(
                    obj! {"key" => format!("{}:{}:{kind}:{}", bc.charger, ns(bc.loadpoint), ns(whole_for(&bc.charger, amps))),
                    "charger" => bc.charger.clone(), "action" => action, "currentA" => num(amps), "loadpoint" => num(bc.loadpoint),
                    "identity" => ident.clone(), "at" => at.clone(), "gridCap" => true},
                ));
            }
        };
        if charger.has_limit_api() {
            let orig = match prev.as_ref() {
                Some(p) if mode != "now" && is_true(g(p, "limitOnly")) && nn(g(p, "origMaxCurrentA")).is_some() => {
                    g(p, "origMaxCurrentA").cloned().unwrap_or(Value::Null)
                }
                _ => num(bc.max_current_a),
            };
            let rec = obj! {"charger" => bc.charger.clone(), "loadpoint" => num(bc.loadpoint), "identity" => ident.clone(), "maxCurrentA" => num(bc.max_current_a),
            "cmd" => "limit", "limitOnly" => true, "origMaxCurrentA" => orig, "limitA" => or_null(prev.as_ref().and_then(|p| g(p, "limitA"))),
            "limitTriedA" => num(amps), "gridCap" => true, "confirmed" => false, "dvhubStarted" => false, "at" => at.clone()};
            self.set_owned(&key, Some(rec.clone()));
            let res = if mode == "now" { charger.charge_raw(amps, true).await? } else { charger.limit(amps, true).await? };
            if has(&res, "stopped") {
                self.set_owned(&key, Some(spread(&rec, obj! {"cmd" => "stop", "limitTriedA" => Value::Null, "confirmed" => true})));
                return Ok(Self::power_limit_active(cap_w, need_w));
            }
            if !ok(&res) {
                return Ok(res);
            }
            self.set_owned(&key, Some(spread(&rec, obj! {"limitA" => num(amps), "limitTriedA" => Value::Null, "confirmed" => true})));
            remember("cap-limit", "limit");
            return Ok(limited);
        }
        if mode != "now" {
            return Ok(self.defer_automatic(bc, &key, &ident, mode));
        }
        let mut rec = obj! {"charger" => bc.charger.clone(), "loadpoint" => num(bc.loadpoint), "identity" => ident.clone(), "maxCurrentA" => num(bc.max_current_a)};
        rec = spread(&rec, cap_fields(prev.as_ref(), &ident));
        rec = spread(
            &rec,
            obj! {"deferred" => false, "cmd" => "charge", "currentA" => num(amps), "confirmedCurrentA" => Value::Null, "confirmed" => false,
            "gridCap" => true, "dvhubStarted" => false, "hand" => true, "at" => at.clone()},
        );
        self.set_owned(&key, Some(rec));
        self.s().hand = true;
        let res = charger.charge(amps, None, true).await;
        self.s().hand = false;
        let res = res?;
        if has(&res, "stopped") {
            return Ok(Self::power_limit_active(cap_w, need_w));
        }
        if !ok(&res) {
            return Ok(res);
        }
        self.mark_grid_cap(bc, true);
        remember("p14a:charge", "charge");
        if !steered {
            self.s().charge_key_for = Some((format!("{}:{}:p14a:charge:", bc.charger, ns(bc.loadpoint)), bc.charger.clone()));
        }
        Ok(limited)
    }

    pub(super) fn defer_automatic(&self, bc: &BridgeConfig, key: &str, ident: &Value, mode: &str) -> Value {
        if bc.charger == "victron" && self.victron_blocked(&self.cfg()) {
            return json!({"ok": false, "error": VICTRON_WALLBOX_BLOCKED_TEXT});
        }
        if self.owned(key).is_none() {
            self.set_owned(
                key,
                Some(obj! {"charger" => bc.charger.clone(), "loadpoint" => num(bc.loadpoint), "identity" => ident.clone(), "maxCurrentA" => num(bc.max_current_a),
                "cmd" => "stop", "confirmed" => false, "gridCap" => true, "dvhubStarted" => false, "at" => self.iso_now()}),
            );
        }
        self.set_deferred(key, true);
        json!({"ok": true, "mode": mode, "deferred": true, "message": DEFERRED_TEXT})
    }

    pub(super) async fn manual_evcc(&self, cfg: &Value, bc: &BridgeConfig, lp_id: f64, mode: &str, command: ModeCommand) -> R {
        let key = format!("evcc:{}", ns(lp_id));
        let ident = Value::String(wallbox_identity(cfg, "evcc"));
        let cap_w = self.loadpoint_cap_w(lp_id, bc);
        let mut command = Some(command);
        let mut apply = async || -> Value {
            if mode != "off" {
                self.s().box_max.remove(&format!("{key}:off"));
            }
            let res = match command.take() {
                Some(c) => c(EvccStepOpts::default()).await,
                None => json!({"ok": false}),
            };
            if mode == "off" {
                self.note_result(&format!("{key}:off"), &ident, &res, Some(0.0));
            }
            res
        };
        let Some(cap_w) = cap_w else { return Ok(apply().await) };
        if mode == "off" {
            let res = apply().await;
            if let Some(e) = self.owned(&key)
                && ok(&res)
                && truthy(g(&e, "restore"))
            {
                self.set_owned(&key, Some(spread(&e, obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "capOffTried" => false})));
            }
            return Ok(res);
        }
        let lp = self.find_loadpoint(lp_id);
        let mode_v = Value::String(mode.into());
        let (ph, min_a) = Self::loadpoint_params(lp.as_ref(), bc, Some(&mode_v));
        let cap_a = (cap_w / (bc.voltage_v * ph)).floor();
        if cap_a < min_a {
            return Ok(Self::power_limit_active(cap_w, min_a * bc.voltage_v * ph));
        }
        let e = self.owned(&key);
        let tgt = bc.with_target("evcc", lp_id);
        let steered = self.commands_evcc(bc) && lp_id == bc.loadpoint;
        if !self.proven(&key, &ident, cap_a) {
            let lmax = to_number(lp.as_ref().and_then(|l| l.get("maxCurrentA")));
            let orig =
                e.as_ref().and_then(|e| opt_num(g(e, "origMaxCurrentA"))).unwrap_or(if lmax >= 6.0 { lmax } else { bc.max_current_a });
            let base = e.clone().unwrap_or_else(|| obj! {"charger" => "evcc", "loadpoint" => num(lp_id), "identity" => ident.clone(), "cmd" => "limit", "confirmed" => true, "gridCap" => false});
            if !steered {
                let mut extra = obj! {"origMaxCurrentA" => num(orig), "limitTried" => true};
                if lp_id == bc.loadpoint {
                    set(&mut extra, "capSelected", json!(true));
                }
                self.set_owned(&key, Some(spread(&base, extra)));
            }
            let amps = js_min(orig, cap_a);
            let r = self.need_charger(cfg, &tgt)?.limit(amps, false).await?;
            if !ok(&r) {
                return Ok(json!({"ok": false, "error": err_text(&r, "maxcurrent failed")}));
            }
            if !steered {
                let cur = self.owned(&key).unwrap_or(base);
                self.set_owned(
                    &key,
                    Some(spread(
                        &cur,
                        obj! {"gridCap" => true, "limitA" => num(amps), "limitOff" => false, "origMaxCurrentA" => num(orig)},
                    )),
                );
            }
        }
        if self.paused() {
            return Ok(json!({"ok": false, "error": "emergency_stop_active"}));
        }
        if self.evcc_blocked(lp_id, Some(&mode_v)) {
            return Ok(Self::power_limit_active(self.loadpoint_cap_w(lp_id, bc).unwrap_or(cap_w), min_a * bc.voltage_v * ph));
        }
        let res = apply().await;
        if let Some(cur) = self.owned(&key)
            && ok(&res)
            && !steered
            && (truthy(g(&cur, "restore")) || truthy(g(&cur, "limitOff")))
        {
            self.set_owned(
                &key,
                Some(spread(&cur, obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "limitOff" => false, "capOffTried" => false})),
            );
        }
        if ok(&res) {
            let mut m = res.as_object().cloned().unwrap_or_default();
            set(&mut m, "limited", json!(true));
            set(&mut m, "limitW", num(cap_w));
            return Ok(Value::Object(m));
        }
        Ok(res)
    }
}
