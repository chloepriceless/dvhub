//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) fn s(&self) -> MutexGuard<'_, St> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn now(&self) -> f64 {
        (self.d.now)()
    }

    pub(super) fn iso_now(&self) -> String {
        iso(self.now().trunc() as i64)
    }

    pub(super) fn cfg(&self) -> dvhub_core::SharedConfig {
        let c = (self.d.get_cfg)();
        if truthy(Some(&c)) { c } else { json!({}).into() }
    }

    pub(super) fn log(&self, ev: &str, data: Value) {
        (self.d.push_log)(ev, data, None);
    }

    pub(super) fn warn(&self, ev: &str, data: Value) {
        (self.d.push_log)(ev, data, Some("warn"));
    }

    pub(super) fn paused(&self) -> bool {
        (self.d.is_paused)()
    }

    pub(super) fn limits_known(&self) -> bool {
        (self.d.get_limits_known)()
    }

    pub(super) fn pro(&self) -> bool {
        (self.d.is_pro_active)()
    }

    pub(super) fn victron_blocked(&self, cfg: &Value) -> bool {
        (self.d.victron_blocked)(cfg)
    }

    pub(super) fn owned(&self, key: &str) -> Option<Obj> {
        self.s().owned.get(key).and_then(Value::as_object).cloned()
    }

    pub(super) fn owned_values(&self) -> Vec<Obj> {
        self.s().owned.values().filter_map(Value::as_object).cloned().collect()
    }

    pub(super) fn set_owned(&self, key: &str, entry: Option<Obj>) {
        let snapshot = {
            let mut s = self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match entry {
                Some(e) => {
                    s.owned.insert(key.to_string(), Value::Object(e));
                }
                None => {
                    s.owned.shift_remove(key);
                }
            }
            if s.loading {
                return;
            }
            if s.owned.is_empty() { None } else { Some(Value::Array(s.owned.values().cloned().collect())) }
        };
        if let Err(e) = (self.d.save_owned)(snapshot.as_ref()) {
            self.log("ev_owned_persist_error", json!({"error": e}));
        }
    }

    pub(super) fn persist_override(&self) {
        let ov = self.s().override_.clone().map(Value::Object);
        if let Err(e) = (self.d.save_override)(ov.as_ref()) {
            self.log("ev_override_persist_error", json!({"error": e}));
        }
    }

    /// `getGridCapW` mit Haltezeit fürs Lockern.
    pub(super) fn grid_cap_w(&self) -> Option<f64> {
        let held = self.held_cap_w()?;
        Some((self.d.get_room_w)().filter(|w| w.is_finite()).map_or(held, |w| w.min(held)))
    }

    pub(super) fn held_cap_w(&self) -> Option<f64> {
        let w = (self.d.get_grid_cap_w)().filter(|w| w.is_finite());
        let now = self.now();
        let mut s = self.s();
        let Some(w) = w else {
            s.held_cap = None;
            return None;
        };
        match s.held_cap {
            None => s.held_cap = Some((w, None)),
            Some((hw, raised)) if w <= hw => s.held_cap = Some((w, raised)),
            Some((_, raised)) if raised.is_none_or(|r| now - r >= LOOSEN_MIN_MS) => s.held_cap = Some((w, Some(now))),
            _ => {}
        }
        s.held_cap.map(|h| h.0)
    }

    pub(super) fn loadpoints(&self) -> Vec<Value> {
        (self.d.get_evcc_loadpoints)().unwrap_or_default()
    }

    pub(super) fn find_loadpoint(&self, id: f64) -> Option<Value> {
        self.loadpoints().into_iter().find(|l| to_number(l.get("id")) == id)
    }

    pub(super) fn polled_at(&self) -> Option<f64> {
        (self.d.get_evcc_polled_at)().filter(|v| v.is_finite() && *v > 0.0)
    }

    pub(super) fn note_result(&self, key: &str, identity: &Value, res: &Value, amps: Option<f64>) {
        let now = self.now();
        let mut s = self.s();
        let rk = key.strip_suffix(":off").unwrap_or(key).to_string();
        if ok(res) {
            let kind = if key.starts_with("evcc:") { "evcc" } else { key };
            s.box_max.insert(
                key.to_string(),
                Proof {
                    identity: identity.clone(),
                    amps: amps.map(|a| whole_for(kind, a)),
                    req_a: amps.filter(|a| a.is_finite()),
                    up_to: None,
                    stopping: false,
                },
            );
            s.limit_retry.remove(&rk);
        } else if !has(res, "aborted") {
            let fails = s.limit_retry.get(&rk).map_or(0, |r| r.fails);
            let a = amps.unwrap_or(0.0);
            s.limit_retry.insert(
                rk,
                Retry {
                    fails: fails + 1,
                    next_at: now + LIMIT_RETRY_MS[fails.min(LIMIT_RETRY_MS.len() - 1)],
                    amps: if a.is_nan() { 0.0 } else { a },
                },
            );
        }
    }

    pub(super) fn may_retry(&self, key: &str, amps: f64) -> bool {
        let now = self.now();
        self.s().limit_retry.get(key).is_none_or(|l| now >= l.next_at || amps < l.amps)
    }

    pub(super) fn proven(&self, key: &str, identity: &Value, amps: f64) -> bool {
        self.s().box_max.get(key).is_some_and(|p| &p.identity == identity && p.amps.is_some_and(|a| a <= amps))
    }

    /// `chargeLimit(tgt, bc)` → `(capW, amps)`.
    pub(super) fn charge_limit(&self, charger: &str, loadpoint: f64, bc: &BridgeConfig) -> Option<(f64, f64)> {
        let cap =
            if charger == "evcc" { self.loadpoint_cap_w(loadpoint, &resolve_evcc_bridge_config(&self.cfg())) } else { self.grid_cap_w() }?;
        let (charge, a, _) = grid_cap_amps(f64::INFINITY, bc, Some(cap));
        Some((cap, if charge { a } else { 0.0 }))
    }

    pub(super) async fn charging_above(&self, c: &Wrapped, lim: (f64, f64)) -> bool {
        let st = c.status(false).await.ok();
        let Some(st) = st.filter(|s| ok(s) && is_true(s.get("charging"))) else { return false };
        let w = opt_num(st.get("powerW")).unwrap_or(f64::NAN);
        let a = opt_num(st.get("currentA")).unwrap_or(f64::NAN);
        w > lim.0 + js_max(300.0, lim.0 * 0.05) || a > lim.1 + 1.0
    }

    pub(super) fn phases_before_command(&self, lp: f64) -> Option<f64> {
        configured_phases_of(self.find_loadpoint(lp).as_ref().and_then(|l| l.get("phasesConfigured")))
    }

    pub(super) fn phases_hands_off(&self, key: &str) -> bool {
        let s = self.s();
        s.owned.get(key).is_some_and(|e| truthy(e.get("phasesForeign"))) || s.pending_phase.contains_key(key)
    }

    pub(super) fn get_charger(&self, cfg: &Value, bc: &BridgeConfig) -> Option<Wrapped> {
        let raw = (self.d.get_charger)(cfg, bc)?;
        let caps = raw.caps();
        let kind = raw.kind();
        let charger = bc.charger.clone();
        let ident =
            if caps.identity { raw.identity().map_or(Value::Null, Value::String) } else { Value::String(wallbox_identity(cfg, &charger)) };
        let max_a = if bc.max_current_a.is_finite() { num(bc.max_current_a) } else { Value::Null };
        let tgt =
            obj! {"charger" => charger.clone(), "loadpoint" => num(bc.loadpoint), "identity" => ident.clone(), "maxCurrentA" => max_a};
        let key = tk_bc(bc);
        let hooked = kind == "evcc" && raw.mode_hook();
        let w =
            Wrapped { b: self.me.upgrade()?, raw, caps, kind, bc: bc.clone(), tgt, charger, loadpoint: bc.loadpoint, ident, key, hooked };
        if hooked {
            w.install_hook();
        }
        Some(w)
    }

    pub(super) fn need_charger(&self, cfg: &Value, bc: &BridgeConfig) -> Result<Wrapped, String> {
        self.get_charger(cfg, bc).ok_or_else(|| "Cannot read properties of null (reading 'isConfigured')".to_string())
    }

    pub(super) fn mark_grid_cap(&self, bc: &BridgeConfig, value: bool) {
        let key = tk_bc(bc);
        if let Some(e) = self.owned(&key)
            && g(&e, "gridCap") != Some(&Value::Bool(value))
        {
            self.set_owned(&key, Some(spread(&e, obj! {"gridCap" => value})));
        }
    }

    /// `hardStopper(cfg, bc, charger).stop()`.
    pub(super) async fn hard_stop(&self, cfg: &Value, bc: &BridgeConfig, w: Option<&Wrapped>) -> R {
        match w {
            Some(w) if w.kind != "evcc" => Box::pin(w.stop(false)).await,
            _ => {
                let c = self.get_charger(cfg, &bc.with_stop_mode("off")).ok_or("Cannot read properties of null (reading 'stop')")?;
                Box::pin(c.stop(false)).await
            }
        }
    }

    pub(super) fn command_key(bc: &BridgeConfig, action: &str, current_a: f64, capped: bool, phases: Option<f64>) -> String {
        if action == "charge" {
            let a = if capped { whole_for(&bc.charger, current_a) } else { current_a };
            let ph = phases.filter(|p| *p != 0.0).map(|p| format!(":{}p", ns(p))).unwrap_or_default();
            format!("{}:{}:charge:{}{}", bc.charger, ns(bc.loadpoint), ns(a), ph)
        } else {
            format!("{}:{}:stop:{}", bc.charger, ns(bc.loadpoint), bc.stop_mode)
        }
    }

    pub(super) fn slot_key(bc: &BridgeConfig, slot: &Obj) -> String {
        Self::command_key(
            bc,
            str_of(g(slot, "action")).unwrap_or(""),
            to_number(g(slot, "currentA")),
            nn(g(slot, "gridCapW")).is_some(),
            opt_num(g(slot, "phases")),
        )
    }

    pub(super) fn charge_key(&self, a: f64) -> Option<String> {
        let s = self.s();
        s.charge_key_for.as_ref().map(|(prefix, ch)| format!("{prefix}{}", ns(whole_for(ch, a))))
    }

    pub(super) async fn send(&self, charger: &Wrapped, bc: &BridgeConfig, slot: &Obj) -> R {
        if str_of(g(slot, "action")) == Some("charge") {
            let current = to_number(g(slot, "currentA"));
            let slot_phases = opt_num(g(slot, "phases")).filter(|p| *p != 0.0);
            if let Some(sp) = slot_phases
                && !self.phases_hands_off(&tk_bc(bc))
            {
                let lp = self.loadpoints().into_iter().find(|l| to_number(l.get("id")) == bc.loadpoint);
                let configured = configured_phases_of(lp.as_ref().and_then(|l| l.get("phasesConfigured")));
                let reported = lp.as_ref().map(|l| to_number(l.get("phasesActive"))).filter(|x| *x != 0.0 && !x.is_nan());
                let settled = match configured {
                    Some(c) => c == sp || (c == 0.0 && sp == 3.0),
                    None => reported == Some(sp),
                };
                let ours = charger.dvhub_phases();
                if !settled || ours.is_some_and(|o| o != sp) {
                    if sp == 3.0 && charger.caps.limit {
                        let lim = charger.limit(current, false).await?;
                        if !ok(&lim) {
                            return Ok(if lim.is_null() { json!({"ok": false, "error": "maxcurrent failed"}) } else { lim });
                        }
                        if let Some(ls) = self.s().last_sent.as_mut() {
                            set(ls, "key", Value::Null);
                        }
                    }
                    if self.paused() {
                        return Ok(paused_v());
                    }
                    let ph = charger.set_phases(sp).await?;
                    if !ok(&ph) {
                        return Ok(if ph.is_null() { json!({"ok": false, "error": "phases failed"}) } else { ph });
                    }
                    if self.paused() {
                        return Ok(paused_v());
                    }
                }
            }
            return charger.charge(current, Some(slot_phases.unwrap_or(bc.phases)), false).await;
        }
        if charger.kind != "evcc" && bc.stop_mode != "off" {
            return charger.release().await;
        }
        charger.stop(false).await
    }
}
