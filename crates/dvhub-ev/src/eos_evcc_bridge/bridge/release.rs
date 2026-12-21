//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn release_if_needed(&self, cfg: &Value, bc: &BridgeConfig) -> Result<Value, String> {
        let Some(ls) = self.s().last_sent.clone() else { return Ok(Value::Null) };
        let ch = str_of(g(&ls, "charger")).filter(|c| !c.is_empty()).unwrap_or(&bc.charger).to_string();
        let lp = opt_num(g(&ls, "loadpoint")).unwrap_or(bc.loadpoint);
        let target = bc.with_target(&ch, lp);
        let charger = self.need_charger(cfg, &target)?;
        if let Some(li) = nn(g(&ls, "identity")).filter(|v| truthy(Some(v))) {
            let cur = charger.identity(cfg);
            if cur.is_null() {
                return Ok(json!({"ok": false, "skipped": "identity_unknown"}));
            }
            if &cur != li {
                self.warn("ev_owned_identity_changed", json!({"charger": ch}));
                self.set_owned(&tk_bc(&target), None);
                self.s().last_sent = None;
                return Ok(json!({"ok": true, "skipped": "identity_changed"}));
            }
        }
        let tkey = tk_bc(&target);
        if charger.kind != "evcc" && (self.grid_cap_w().is_some() || !self.limits_known()) {
            let here = tkey == tk_bc(bc) && self.limits_known();
            let rec = self.owned(&tkey);
            if here && rec.as_ref().is_some_and(|r| !is_true(g(r, "limitOnly"))) && charger.has_limit_api() {
                let r = rec.unwrap_or_default();
                let orig = nn(g(&r, "origMaxCurrentA")).or(nn(g(&r, "maxCurrentA"))).cloned().unwrap_or(num(bc.max_current_a));
                self.set_owned(&tkey, Some(spread(&r, obj! {"limitOnly" => true, "origMaxCurrentA" => orig})));
            } else if !here || !rec.as_ref().is_some_and(|r| is_true(g(r, "limitOnly"))) {
                if let Some(ls) = self.s().last_sent.as_mut() {
                    set(ls, "key", Value::Null);
                    set(ls, "override", json!(false));
                }
                return Ok(json!({"ok": true, "held": true}));
            }
        }
        let limit_rec = self.owned(&tkey);
        if let Some(lr) = limit_rec.filter(|r| is_true(g(r, "limitOnly")))
            && charger.kind != "evcc"
            && charger.caps.unlimit
        {
            if self.grid_cap_w().is_some() && tkey == tk_bc(bc) {
                let handed = Box::pin(self.grid_cap_only_tick(cfg, bc, true)).await?;
                if !handed.is_null() {
                    return Ok(handed);
                }
            }
            let res = self.undo_limit(&charger, &tkey, &lr).await?;
            if ok(&res) {
                self.log("eos_wallbox_unlimited", json!({"charger": charger.kind, "currentA": or_null(g(&lr, "origMaxCurrentA"))}));
                self.s().last_sent = None;
            }
            return Ok(res);
        }
        let was_grid_cap = is_true(self.s().last_sent.as_ref().and_then(|l| g(l, "gridCap")))
            || self.owned(&tkey).is_some_and(|e| is_true(g(&e, "gridCap")));
        if charger.kind == "openwb" && self.grid_cap_w().is_some() {
            if let Some(ls) = self.s().last_sent.as_mut() {
                set(ls, "key", Value::Null);
            }
            return Ok(json!({"ok": true, "held": true}));
        }
        let res = if charger.kind == "openwb" && was_grid_cap {
            self.cap_only(true, charger.charge(bc.max_current_a, None, false)).await?
        } else {
            charger.release().await?
        };
        if ok(&res) {
            self.log("eos_wallbox_released", json!({"charger": charger.kind}));
            self.s().last_sent = None;
            if charger.kind == "openwb" && was_grid_cap {
                self.set_owned(&tkey, None);
            }
        }
        Ok(res)
    }

    pub(super) async fn cap_only<F: Future<Output = R>>(&self, restoring: bool, f: F) -> R {
        {
            let mut s = self.s();
            s.cap_only = true;
            s.restoring = restoring;
        }
        let r = f.await;
        let mut s = self.s();
        s.cap_only = false;
        s.restoring = false;
        r
    }

    pub(super) async fn release_orphans(&self, cfg: &Value, bc: &BridgeConfig) -> Result<(), String> {
        let cur_key = tk_bc(bc);
        for e in self.owned_values() {
            let key = tk_obj(&e);
            let ech = to_js_string(g(&e, "charger"));
            if ech == "evcc" || key == cur_key {
                continue;
            }
            if self.grid_cap_w().is_some() || !self.limits_known() {
                continue;
            }
            let lp = to_number(g(&e, "loadpoint"));
            let Some(ch) = self.get_charger(cfg, &bc.with_target(&ech, lp)) else { continue };
            if !ch.is_configured() {
                continue;
            }
            let cur = ch.identity(cfg);
            let eid = g(&e, "identity").filter(|v| truthy(Some(v)));
            if eid.is_some() && cur.is_null() {
                continue;
            }
            if let Some(eid) = eid
                && eid != &cur
            {
                self.warn("ev_owned_identity_changed", json!({"charger": ech}));
                self.set_owned(&key, None);
                continue;
            }
            let res = if is_true(g(&e, "limitOnly")) && ch.caps.unlimit {
                self.undo_limit(&ch, &key, &e).await?
            } else if ech == "openwb" {
                let a = opt_num(g(&e, "maxCurrentA")).unwrap_or(bc.max_current_a);
                ch.charge(a, None, false).await?
            } else {
                ch.release().await?
            };
            if ok(&res) {
                self.set_owned(&key, None);
                let same = self.s().last_sent.as_ref().is_some_and(|l| tk_obj(l) == key);
                if same {
                    self.s().last_sent = None;
                }
                self.log("ev_previous_wallbox_released", json!({"charger": ech}));
            }
        }
        Ok(())
    }

    pub(super) fn loadpoint_cap_w(&self, lp_id: f64, bc: &BridgeConfig) -> Option<f64> {
        if (self.d.foreign_loadpoint)(lp_id) {
            return None;
        }
        let sel = bc.charger == "evcc" && lp_id == bc.loadpoint;
        let cap_sel = self.owned(&format!("evcc:{}", ns(lp_id))).is_some_and(|e| is_true(g(&e, "capSelected")));
        let a = if sel || cap_sel { self.grid_cap_w() } else { None };
        let b = if sel { None } else { (self.d.get_device_cap_w)(&format!("wallbox:evcc:{}", ns(lp_id))) };
        [a, b].into_iter().flatten().filter(|w| w.is_finite()).reduce(f64::min)
    }

    pub(super) fn loadpoint_params(lp: Option<&Value>, bc: &BridgeConfig, mode: Option<&Value>) -> (f64, f64) {
        let mode = match mode {
            Some(m) => Some(m.clone()),
            None => lp.and_then(|l| l.get("mode")).cloned(),
        };
        let lpg = |k: &str| lp.and_then(|l| l.get(k));
        let all =
            mode.as_ref().and_then(Value::as_str) == Some("now") && is_true(lpg("phases1p3p")) && to_number(lpg("phasesConfigured")) != 1.0;
        let active = to_number(lpg("phasesActive"));
        let conf = to_number(lpg("phasesConfigured"));
        let ph = if all {
            3.0
        } else if [1.0, 2.0, 3.0].contains(&active) {
            active
        } else if [1.0, 2.0, 3.0].contains(&conf) {
            conf
        } else {
            bc.phases
        };
        let lmin = to_number(lpg("minCurrentA"));
        let min_a = js_max(NORM_MIN_A, if lmin >= 6.0 { lmin } else { bc.min_current_a });
        (ph, min_a)
    }

    pub(super) fn evcc_unproven(&self, lp: &Value, bc: &BridgeConfig) -> bool {
        let id = to_number(lp.get("id"));
        let Some(cap) = self.loadpoint_cap_w(id, bc) else { return false };
        let key = format!("evcc:{}", ns(id));
        let ident = Value::String(wallbox_identity(&self.cfg(), "evcc"));
        if self.proven(&format!("{key}:off"), &ident, 0.0) {
            return false;
        }
        let (ph, min_a) = Self::loadpoint_params(Some(lp), bc, None);
        let cap_a = (cap / (bc.voltage_v * ph)).floor();
        if cap_a < min_a { self.may_retry(&key, 0.0) } else { !self.proven(&key, &ident, cap_a) && self.may_retry(&key, cap_a) }
    }

    pub(super) fn evcc_blocked(&self, lp_id: f64, mode: Option<&Value>) -> bool {
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let Some(cap) = self.loadpoint_cap_w(lp_id, &bc) else { return false };
        let lp = self.find_loadpoint(lp_id);
        let (ph, min_a) = Self::loadpoint_params(lp.as_ref(), &bc, mode);
        let cap_a = (cap / (bc.voltage_v * ph)).floor();
        cap_a < min_a || !self.proven(&format!("evcc:{}", ns(lp_id)), &Value::String(wallbox_identity(&cfg, "evcc")), cap_a)
    }

    pub(super) fn phases_up_pending(&self, key: &str, ident: &Value) -> bool {
        let Some(e) = self.owned(key) else { return false };
        if let Some(ei) = nn(g(&e, "identity"))
            && !ident.is_null()
            && ei != ident
        {
            return false;
        }
        let tried = opt_num(g(&e, "phasesTried"));
        let prev = opt_num(g(&e, "phasesPrev"));
        let at = if tried.is_some_and(|t| t != 1.0) || (is_true(g(&e, "phasesRestoring")) && prev.is_some_and(|p| p != 1.0)) {
            str_of(g(&e, "phasesAt")).and_then(date_parse)
        } else if let Some(r) = g(&e, "phasesRestored").filter(|r| truthy(Some(r))) {
            if to_number(r.get("to")) != 1.0 { str_of(r.get("at")).and_then(date_parse) } else { return false }
        } else {
            return false;
        };
        let Some(at) = at.map(|a| a as f64) else { return false };
        match self.polled_at() {
            Some(p) => p <= at,
            None => self.now() - at < EV_PHASE_SETTLE_MS,
        }
    }

    pub(super) fn pending_restores(&self) -> Vec<Obj> {
        self.owned_values().into_iter().filter(|e| str_of(g(e, "charger")) == Some("evcc") && truthy(g(e, "restore"))).collect()
    }

    pub(super) fn restore_blocked(&self, key: &str, lp_id: f64, bc: &BridgeConfig) -> bool {
        let e = self.owned(key);
        if e.as_ref().is_some_and(|e| is_true(g(e, "limitOff"))) || !self.limits_known() {
            return true;
        }
        let Some(cap) = self.loadpoint_cap_w(lp_id, bc) else { return false };
        let Some(e) = e.filter(|e| is_true(g(e, "gridCap")) && nn(g(e, "limitA")).is_some()) else { return true };
        let mode = g(&e, "restore").and_then(|r| r.get("mode")).cloned();
        let lp = self.find_loadpoint(lp_id);
        let (ph, min_a) = Self::loadpoint_params(lp.as_ref(), bc, Some(&mode.unwrap_or(Value::Null)));
        let cap_a = (cap / (bc.voltage_v * ph)).floor();
        cap_a < min_a || to_number(g(&e, "limitA")) > cap_a
    }

    pub(super) async fn apply_pending_restore(&self, cfg: &Value, bc: &BridgeConfig) -> Result<(), String> {
        for e in self.pending_restores() {
            let key = tk_obj(&e);
            let restore = g(&e, "restore").cloned().unwrap_or(Value::Null);
            let rmode = restore.get("mode").cloned().unwrap_or(Value::Null);
            let lp = to_number(g(&e, "loadpoint"));
            let drop = |why: &str| {
                let cur = self.owned(&key).unwrap_or_else(|| e.clone());
                self.set_owned(
                    &key,
                    Some(spread(&cur, obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "capOffTried" => false})),
                );
                self.log("ev_override_restore_dropped", json!({"loadpoint": or_null(g(&e, "loadpoint")), "mode": rmode, "reason": why}));
            };
            let done = || {
                if let Some(cur) = self.owned(&key) {
                    let mut extra = obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "capOffTried" => false};
                    if str_of(g(&cur, "cmd")) == Some("charge") {
                        set(&mut extra, "cmd", json!("stop"));
                        set(&mut extra, "confirmed", json!(true));
                    }
                    self.set_owned(&key, Some(spread(&cur, extra)));
                }
                self.log("ev_override_restored", json!({"loadpoint": or_null(g(&e, "loadpoint")), "mode": rmode}));
                let same = self.s().last_sent.as_ref().is_some_and(|l| tk_obj(l) == key);
                if same {
                    self.s().last_sent = None;
                }
            };
            if let Some(id) = g(&e, "identity").filter(|v| truthy(Some(v)))
                && id.as_str() != Some(wallbox_identity(cfg, "evcc").as_str())
            {
                drop("identity_changed");
                continue;
            }
            if bc.enabled && self.pro() && bc.charger == "evcc" && bc.loadpoint == lp {
                drop("plan");
                continue;
            }
            if self.restore_blocked(&key, lp, bc) {
                continue;
            }
            let tgt = bc.with_target("evcc", lp);
            let charger = self.need_charger(cfg, &tgt)?;
            let st = charger.status(true).await.ok().filter(ok);
            let Some(st) = st else { continue };
            let found = st.get("raw").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null);
            if found == rmode && modes_of(self.owned(&key).as_ref()).contains(&found) {
                done();
                continue;
            }
            if !modes_of(self.owned(&key).as_ref()).contains(&found) {
                drop("changed_by_user");
                continue;
            }
            if self.paused() || self.restore_blocked(&key, lp, bc) {
                continue;
            }
            let mode_s = to_js_string(Some(&rmode));
            let c2 = self.need_charger(cfg, &tgt.with_stop_mode(&mode_s))?;
            let res = c2.stop(false).await?;
            if !ok(&res) {
                continue;
            }
            let ok2 = charger.status(true).await.ok();
            if ok2.as_ref().is_some_and(|s| ok(s) && s.get("raw").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null) == rmode) {
                done();
            }
        }
        Ok(())
    }

    pub(super) async fn mode_drift(charger: &Wrapped, expected: &Value) -> Option<Value> {
        let st = charger.status(false).await.ok()?;
        if !ok(&st) {
            return None;
        }
        let found = st.get("raw").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null);
        if &found == expected { None } else { Some(found) }
    }
}
