//! Adapter mit Eigentums-Hülle (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Wrapped {
    pub(super) fn is_configured(&self) -> bool {
        self.raw.is_configured()
    }
    pub(super) fn has_limit_api(&self) -> bool {
        self.caps.limit && self.caps.unlimit && self.caps.limit_state
    }
    pub(super) fn identity(&self, cfg: &Value) -> Value {
        if self.caps.identity {
            self.raw.identity().map_or(Value::Null, Value::String)
        } else {
            Value::String(wallbox_identity(cfg, &self.kind))
        }
    }
    pub(super) async fn status(&self, fresh: bool) -> R {
        self.raw.status(fresh).await
    }
    pub(super) fn dvhub_phases(&self) -> Option<f64> {
        if !self.caps.set_phases {
            return None;
        }
        let s = self.b.s();
        s.owned
            .get(&self.key)
            .and_then(Value::as_object)
            .filter(|e| g(e, "identity") == Some(&self.ident))
            .and_then(|e| opt_num(g(e, "phases")))
    }
    pub(super) fn base_record(&self) -> Obj {
        spread(&self.tgt, obj! {"cmd" => "limit", "confirmed" => true, "gridCap" => false})
    }
    pub(super) fn note_phases(&self, fields: Obj) {
        let prev = self.b.owned(&self.key);
        let same = prev.as_ref().is_some_and(|p| g(p, "identity") == Some(&self.ident));
        let base = if same { prev.unwrap_or_default() } else { self.base_record() };
        self.b.set_owned(&self.key, Some(spread(&base, fields)));
    }
    pub(super) async fn set_phases_owned(&self, n: f64) -> R {
        let prev = self.b.owned(&self.key);
        let same = prev.as_ref().is_some_and(|p| g(p, "identity") == Some(&self.ident));
        let mut fields = obj! {"phasesTried" => num(n), "phasesAt" => self.b.iso_now(), "phasesRestoring" => false};
        if self.kind == "evcc"
            && !(same && prev.as_ref().is_some_and(|p| nn(g(p, "phasesPrev")).is_some()))
            && let Some(before) = self.b.phases_before_command(self.loadpoint)
        {
            set(&mut fields, "phasesPrev", num(before));
        }
        self.note_phases(fields);
        self.b.s().pending_phase.remove(&self.key);
        let r = self.raw.set_phases(n).await?;
        if ok(&r) {
            self.note_phases(obj! {"phases" => num(n)});
        }
        Ok(r)
    }
    pub(super) async fn set_phases(&self, n: f64) -> R {
        if !self.caps.set_phases {
            return Err("charger.setPhases is not a function".into());
        }
        self.set_phases_owned(n).await
    }
    pub(super) fn unsure(&self, new_amps: Option<f64>) {
        let mut s = self.b.s();
        let prev_a = s
            .box_max
            .get(&self.key)
            .filter(|p| p.identity == self.ident)
            .and_then(|p| if p.amps.is_none() { p.up_to } else { p.req_a.or(p.amps) });
        let up_to = match (new_amps.filter(|a| a.is_finite()), prev_a.filter(|a| a.is_finite())) {
            (Some(n), Some(p)) => Some(js_max(p, n)),
            _ => None,
        };
        s.box_max.insert(self.key.clone(), Proof { identity: self.ident.clone(), amps: None, req_a: None, up_to, stopping: false });
    }
    pub(super) fn add_mode(&self, mode: Option<&str>) {
        add_mode(&self.b, &self.key, &self.tgt, &self.ident, mode);
    }
    pub(super) fn note_attempt(&self, mode: Option<&str>) {
        if self.kind == "evcc" && !self.hooked {
            self.add_mode(mode);
        }
    }
    pub(super) fn proceed_charge(&self, amps: f64) -> Proceed {
        let me = self.b.me.clone();
        let (ch, lp, bc) = (self.charger.clone(), self.loadpoint, self.bc.clone());
        Arc::new(move || {
            let Some(b) = me.upgrade() else { return false };
            if b.s().neutralizing {
                return true;
            }
            // JS `!(lim?.amps < amps)`: NaN zählt als „darf“
            !b.paused() && b.charge_limit(&ch, lp, &bc).map_or(f64::INFINITY, |l| l.1).partial_cmp(&amps) != Some(std::cmp::Ordering::Less)
        })
    }
    pub(super) async fn charge_raw(&self, wanted: f64, resend: bool) -> R {
        let b = &self.b;
        let neutralizing = b.s().neutralizing;
        let lim = if neutralizing { None } else { b.charge_limit(&self.charger, self.loadpoint, &self.bc) };
        if lim.is_some_and(|l| l.1 == 0.0) {
            let bc = if self.charger == "evcc" { self.bc.with_target(&self.bc.charger, self.loadpoint) } else { self.bc.clone() };
            return Ok(limit_stopped(b.hard_stop(&self.cfg_now(), &bc, Some(self)).await?));
        }
        if !neutralizing && !b.limits_known() {
            return Ok(limits_unknown_v());
        }
        let amps = match lim {
            Some(l) => js_min(wanted, l.1),
            None => wanted,
        };
        let p = b.s().box_max.get(&self.key).cloned();
        let mut again = resend || p.as_ref().is_some_and(|p| p.amps.is_none());
        if !again
            && let Some(l) = lim
            && b.proven(&self.key, &self.ident, l.1)
            && p.as_ref().and_then(|p| p.amps) == Some(whole_for(&self.charger, amps))
            && self.kind != "evcc"
        {
            again = b.charging_above(self, l).await;
        }
        let proceed = self.proceed_charge(amps);
        if !proceed() {
            return Ok(if b.paused() { paused_v() } else { step_aborted() });
        }
        self.unsure(Some(amps));
        if self.kind == "evcc" {
            let mut s = b.s();
            let k = format!("{}:off", self.key);
            if let Some(off) = s.box_max.get_mut(&k) {
                off.amps = None;
            }
        }
        if self.hooked {
            self.install_hook();
        }
        if self.kind == "evcc" {
            (b.d.note_max_current)(self.loadpoint, amps);
        }
        let res = self.raw.charge(amps, ChargeOpts { limited: lim.is_some(), resend: again, proceed: Some(proceed) }).await?;
        if str_of(res.get("error")) == Some("below_min") {
            let bc = self.bc.clone();
            return Ok(limit_stopped(b.hard_stop(&self.cfg_now(), &bc, Some(self)).await?));
        }
        b.note_result(&self.key, &self.ident, &res, Some(amps));
        if ok(&res) {
            b.s().box_max.remove(&format!("{}:off", self.key));
        }
        Ok(res)
    }
    pub(super) fn cfg_now(&self) -> dvhub_core::SharedConfig {
        self.b.cfg()
    }
    pub(super) fn install_hook(&self) {
        let me = self.b.me.clone();
        let (key, tgt, ident) = (self.key.clone(), self.tgt.clone(), self.ident.clone());
        let hook: ModeHook = Arc::new(move |mode: &str| {
            if let Some(b) = me.upgrade() {
                add_mode(&b, &key, &tgt, &ident, Some(mode));
            }
        });
        self.raw.set_before_set_mode(Some(hook));
    }
    /// `wrapped.charge(amps, {phases, resend})`.
    pub(super) async fn charge(&self, amps: f64, phases: Option<f64>, resend: bool) -> R {
        if !self.caps.charge {
            return Err("charger.charge is not a function".into());
        }
        let b = &self.b;
        let cfg_phases = if self.bc.phases == 1.0 { 1.0 } else { 3.0 };
        let want = match phases {
            Some(1.0) => 1.0,
            Some(3.0) => 3.0,
            _ => cfg_phases,
        };
        let unplugged_now =
            self.kind == "evcc" && b.find_loadpoint(self.loadpoint).is_some_and(|lp| lp.get("connected") == Some(&Value::Bool(false)));
        if self.caps.set_phases && self.dvhub_phases() == Some(1.0) && want == 3.0 && !b.phases_hands_off(&self.key) && !unplugged_now {
            if self.caps.limit {
                let lim = self.limit(amps, false).await?;
                if !ok(&lim) {
                    return Ok(if lim.is_null() { json!({"ok": false, "error": "maxcurrent failed"}) } else { lim });
                }
                let mut s = b.s();
                if let Some(ls) = s.last_sent.as_mut() {
                    set(ls, "key", Value::Null);
                }
            }
            if b.paused() {
                return Ok(paused_v());
            }
            let ph = self.set_phases_owned(3.0).await?;
            if !ok(&ph) {
                return Ok(if ph.is_null() { json!({"ok": false, "error": "phases failed"}) } else { ph });
            }
            if b.paused() {
                return Ok(paused_v());
            }
        }
        self.note_attempt(Some("now"));
        let r = self.charge_raw(amps, resend).await?;
        if has(&r, "stopped") || r == limits_unknown_v() || r == paused_v() || str_of(r.get("error")) == Some("power_limit_active") {
            return Ok(r);
        }
        let prev = b.owned(&self.key);
        let prev_cap = prev.as_ref().is_some_and(|p| is_true(g(p, "gridCap")));
        let amps_v = if amps.is_finite() { num(amps) } else { Value::Null };
        let same = |p: &Obj| g(p, "identity") == Some(&self.ident);
        let confirmed_current = if ok(&r) {
            amps_v.clone()
        } else {
            match prev.as_ref() {
                Some(p) if str_of(g(p, "cmd")) == Some("charge") && same(p) => or_null(g(p, "confirmedCurrentA")),
                _ => Value::Null,
            }
        };
        let (hand_cmd, cap_only, restoring) = {
            let s = b.s();
            (s.hand, s.cap_only, s.restoring)
        };
        let prev_charge_same = prev.as_ref().is_some_and(|p| str_of(g(p, "cmd")) == Some("charge") && same(p));
        let dvhub_started = !hand_cmd && (!cap_only || (prev_charge_same && prev.as_ref().is_some_and(|p| is_true(g(p, "dvhubStarted")))));
        let hand = hand_cmd || (cap_only && prev.as_ref().is_some_and(|p| same(p) && is_true(g(p, "hand"))));
        let keep_max = restoring && prev.as_ref().is_some_and(|p| same(p) && to_number(g(p, "maxCurrentA")) > 0.0);
        let mut rec = self.tgt.clone();
        if keep_max {
            set(&mut rec, "maxCurrentA", num(to_number(prev.as_ref().and_then(|p| g(p, "maxCurrentA")))));
        }
        rec = spread(&rec, cap_fields(prev.as_ref(), &self.ident));
        rec = spread(
            &rec,
            obj! {"cmd" => "charge", "currentA" => amps_v, "confirmedCurrentA" => confirmed_current, "confirmed" => ok(&r),
            "gridCap" => prev_cap, "dvhubStarted" => dvhub_started},
        );
        if hand {
            set(&mut rec, "hand", json!(true));
        }
        rec = spread(&rec, phase_fields(prev.as_ref(), &self.ident));
        set(&mut rec, "at", Value::String(b.iso_now()));
        b.set_owned(&self.key, Some(rec));
        Ok(r)
    }
    pub(super) async fn stop(&self, force_resend: bool) -> R {
        if !self.caps.stop {
            return Err("charger.stop is not a function".into());
        }
        let b = &self.b;
        let neutralizing = b.s().neutralizing;
        let frees = self.kind == "evcc" && self.bc.stop_mode != "off";
        if frees && !neutralizing {
            if !b.limits_known() {
                return Ok(limits_unknown_v());
            }
            if b.evcc_blocked(self.loadpoint, Some(&Value::String(self.bc.stop_mode.clone()))) {
                return Ok(held_v());
            }
        }
        self.note_attempt(Some(&self.bc.stop_mode).filter(|m| !m.is_empty()).map(String::as_str));
        let proof_key = if self.kind == "evcc" { format!("{}:off", self.key) } else { self.key.clone() };
        let lim = if neutralizing || self.kind == "evcc" { None } else { b.charge_limit(&self.charger, self.loadpoint, &self.bc) };
        let before = b.s().box_max.get(&proof_key).cloned();
        let mut resend = force_resend || before.as_ref().is_some_and(|p| p.amps.is_none());
        if !resend && lim.is_some() && before.as_ref().and_then(|p| p.amps) == Some(0.0) {
            resend = b.charging_above(self, (0.0, 0.0)).await;
        }
        if frees {
            b.s().box_max.remove(&proof_key);
        } else {
            let up_to = before
                .as_ref()
                .filter(|p| p.identity == self.ident)
                .and_then(|p| if p.amps.is_none() { p.up_to } else { p.req_a.or(p.amps) });
            b.s().box_max.insert(proof_key.clone(), Proof { identity: self.ident.clone(), amps: None, req_a: None, up_to, stopping: true });
        }
        if self.hooked {
            self.install_hook();
        }
        let r = self.raw.stop(StopOpts { limited: lim.is_some(), resend }).await?;
        if !frees {
            b.note_result(&proof_key, &self.ident, &r, Some(0.0));
        }
        if ok(&r) {
            let prev = b.owned(&self.key);
            let mut rec = spread(&self.tgt, cap_fields(prev.as_ref(), &self.ident));
            rec = spread(
                &rec,
                obj! {"cmd" => "stop", "confirmed" => true, "gridCap" => prev.as_ref().is_some_and(|p| is_true(g(p, "gridCap"))),
                "restore" => or_null(prev.as_ref().and_then(|p| g(p, "restore")))},
            );
            rec = spread(&rec, phase_fields(prev.as_ref(), &self.ident));
            set(&mut rec, "at", Value::String(b.iso_now()));
            b.set_owned(&self.key, Some(rec));
        }
        Ok(r)
    }
    pub(super) async fn release(&self) -> R {
        if !self.caps.release {
            return Err("charger.release is not a function".into());
        }
        let b = &self.b;
        let noop = RELEASE_NOOP_TYPES.contains(&self.kind.as_str());
        if !noop && !b.s().neutralizing {
            if b.grid_cap_w().is_some() {
                return Ok(held_v());
            }
            if !b.limits_known() {
                return Ok(limits_unknown_v());
            }
        }
        if !noop {
            self.unsure(None);
        }
        let r = self.raw.release().await?;
        if ok(&r) && !noop {
            b.set_owned(&self.key, None);
            b.s().box_max.remove(&self.key);
        }
        Ok(r)
    }
    pub(super) async fn limit(&self, wanted: f64, resume: bool) -> R {
        if !self.caps.limit {
            return Err("charger.limit is not a function".into());
        }
        let b = &self.b;
        let mut amps = wanted;
        if !b.s().neutralizing && self.kind != "evcc" {
            let lim = b.charge_limit(&self.charger, self.loadpoint, &self.bc);
            if lim.is_some_and(|l| l.1 == 0.0) {
                return Ok(limit_stopped(Box::pin(self.stop(false)).await?));
            }
            if let Some(l) = lim {
                amps = js_min(wanted, l.1);
            }
        }
        self.unsure(Some(amps));
        let opts = if self.kind == "evcc" {
            (b.d.note_max_current)(self.loadpoint, amps);
            None
        } else {
            let me = b.me.clone();
            let (ch, lp, bc) = (self.charger.clone(), self.loadpoint, self.bc.clone());
            let proceed: Proceed = Arc::new(move || {
                let Some(b) = me.upgrade() else { return false };
                if b.s().neutralizing {
                    return true;
                }
                // `!(lim?.amps < amps)`: ohne Grenze `undefined < x` = false
                !b.paused() && !b.charge_limit(&ch, lp, &bc).is_some_and(|l| l.1 < amps)
            });
            Some(LimitOpts { resume, stepwise: true, proceed: Some(proceed) })
        };
        let r = self.raw.limit(amps, opts).await?;
        b.note_result(&self.key, &self.ident, &r, Some(amps));
        Ok(r)
    }
    pub(super) async fn unlimit(&self, orig: Option<f64>) -> R {
        if !self.caps.unlimit {
            return Err("charger.unlimit is not a function".into());
        }
        let b = &self.b;
        if !b.s().neutralizing {
            if b.grid_cap_w().is_some() {
                return Ok(held_v());
            }
            if !b.limits_known() {
                return Ok(limits_unknown_v());
            }
        }
        self.unsure(None);
        let r = self.raw.unlimit(orig).await?;
        if ok(&r) {
            b.s().box_max.remove(&self.key);
        }
        Ok(r)
    }
}

pub(super) fn add_mode(b: &Inner, key: &str, tgt: &Obj, ident: &Value, mode: Option<&str>) {
    let Some(mode) = mode.filter(|m| !m.is_empty()) else { return };
    let prev = b.owned(key);
    let same = prev.as_ref().is_some_and(|p| g(p, "identity") == Some(ident));
    let base = if same { prev.unwrap_or_default() } else { spread(tgt, obj! {"cmd" => "limit", "confirmed" => true, "gridCap" => false}) };
    let mut modes = modes_of(Some(&base));
    if !modes.iter().any(|m| m.as_str() == Some(mode)) {
        modes.push(Value::String(mode.into()));
        b.set_owned(key, Some(spread(&base, obj! {"dvhubModes" => Value::Array(modes)})));
    } else if !same {
        b.set_owned(key, Some(base));
    }
}
