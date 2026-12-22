//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) fn commands_evcc(&self, bc: &BridgeConfig) -> bool {
        bc.charger == "evcc" && (self.s().override_.is_some() || (bc.enabled && self.pro()))
    }

    pub(super) async fn ensure_limit(&self, cfg: &Value, bc: &BridgeConfig, immediate: bool) -> Result<Value, String> {
        if self.paused() || !self.limits_known() {
            return Ok(Value::Null);
        }
        let evcc = bc.charger == "evcc";
        if evcc && !self.commands_evcc(bc) {
            return Ok(Value::Null);
        }
        let Some((cap_w, lim_a)) = self.charge_limit(&bc.charger, bc.loadpoint, bc) else { return Ok(Value::Null) };
        let Some(charger) = self.get_charger(cfg, bc).filter(Wrapped::is_configured) else { return Ok(Value::Null) };
        let key = tk_bc(bc);
        let ident = charger.ident.clone();
        let done = if lim_a == 0.0 {
            self.proven(&if evcc { format!("{key}:off") } else { key.clone() }, &ident, 0.0)
        } else {
            self.proven(&key, &ident, lim_a)
        };
        if done || !self.may_retry(&key, lim_a) {
            return Ok(Value::Null);
        }
        let p = self.s().box_max.get(&key).cloned();
        let e = self.owned(&key);
        let configured_a = if bc.max_current_a >= js_max(NORM_MIN_A, bc.min_current_a) { bc.max_current_a } else { f64::INFINITY };
        let own_a = match e.as_ref() {
            Some(e) if str_of(g(e, "cmd")) == Some("charge") && to_number(g(e, "currentA")) >= NORM_MIN_A => to_number(g(e, "currentA")),
            _ => configured_a,
        };
        let amps = js_min(lim_a, own_a);
        let mut stopped = lim_a == 0.0;
        let res;
        if lim_a == 0.0 {
            res = self.cap_only(false, self.hard_stop(cfg, bc, Some(&charger))).await?;
        } else if evcc {
            res = charger.limit(amps, false).await?;
        } else if charger.has_limit_api() {
            if e.as_ref().is_none_or(|e| is_true(g(e, "limitOnly"))) {
                return self.limit_only_tick(cfg, bc, &charger, amps, cap_w, true).await;
            }
            res = charger.limit(amps, false).await?;
            if ok(&res) {
                let cur = self.owned(&key).or(e.clone()).unwrap_or_default();
                self.set_owned(&key, Some(spread(&cur, obj! {"limitA" => num(amps)})));
            }
        } else {
            let ours = p.as_ref().is_some_and(|p| p.identity == ident);
            let st = charger.status(false).await.ok();
            let unclear = ours && p.as_ref().is_some_and(|p| p.amps.is_none());
            let idle = match st.as_ref().filter(|s| ok(s)) {
                Some(s) => s.get("charging") == Some(&Value::Bool(false)),
                None => !ours && !immediate,
            };
            if !unclear && idle {
                self.s().idle_at.insert(key.clone(), lim_a);
                return Ok(Value::Null);
            }
            stopped = unclear && p.as_ref().is_some_and(|p| p.stopping);
            res = if stopped {
                self.cap_only(false, charger.stop(false)).await?
            } else {
                self.cap_only(false, charger.charge(amps, None, true)).await?
            };
        }
        if !ok(&res) && !has(&res, "stopped") {
            if str_of(res.get("skipped")) == Some("paused") || has(&res, "aborted") {
                return Ok(Value::Null);
            }
            let er = err_text(&res, "wallbox write failed");
            self.set_error(er.clone());
            self.log("paragraph14a_wallbox_error", json!({"charger": charger.kind, "error": er}));
            return Ok(json!({"ok": false, "error": er}));
        }
        let last_charge = self.s().last_sent.as_ref().is_some_and(|l| str_of(g(l, "action")) == Some("charge"));
        if last_charge && !(stopped && lim_a > 0.0) {
            let ck = if !stopped && !has(&res, "stopped") { self.charge_key(amps) } else { None };
            let mut s = self.s();
            if let Some(ls) = s.last_sent.as_mut() {
                match ck {
                    Some(k) => {
                        set(ls, "key", Value::String(k));
                        set(ls, "currentA", num(amps));
                    }
                    None => set(ls, "key", Value::Null),
                }
            }
        }
        self.log(
            "wallbox_limit_enforced",
            json!({"charger": charger.kind, "capW": num(cap_w), "currentA": if stopped || has(&res, "stopped") { json!(0) } else { num(amps) }}),
        );
        Ok(json!({"ok": true, "gridCapW": num(cap_w)}))
    }

    pub(super) fn direct_unproven(&self, cfg: &Value, bc: &BridgeConfig) -> bool {
        let key = tk_bc(bc);
        let Some((_, lim_a)) = self.charge_limit(&bc.charger, bc.loadpoint, bc) else {
            self.s().idle_at.remove(&key);
            return false;
        };
        if bc.charger == "evcc" {
            return false;
        }
        let Some(charger) = self.get_charger(cfg, bc).filter(Wrapped::is_configured) else { return false };
        if self.proven(&key, &charger.ident, lim_a) {
            return false;
        }
        if self.s().idle_at.get(&key).is_some_and(|i| *i <= lim_a) {
            return false;
        }
        self.may_retry(&key, lim_a)
    }

    pub(super) async fn limits_changed(&self) -> R {
        let pending = self.limit_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        if let Some(mut rx) = pending {
            loop {
                if let Some(r) = rx.borrow().clone() {
                    return r;
                }
                if rx.changed().await.is_err() {
                    return Ok(Value::Null);
                }
            }
        }
        if self.paused() || !self.limits_known() {
            return Ok(Value::Null);
        }
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let lps = self.loadpoints();
        if !self.direct_unproven(&cfg, &bc) && !lps.iter().any(|lp| self.evcc_unproven(lp, &bc)) {
            return Ok(json!({"ok": true, "unchanged": true}));
        }
        let (tx, rx) = tokio::sync::watch::channel(None);
        let queued = self.lock.try_lock().is_err();
        if queued {
            *self.limit_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rx);
        }
        let r = self
            .locked_urgent(async {
                *self.limit_run.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                self.limit_tick().await
            })
            .await;
        let _ = tx.send(Some(r.clone()));
        r
    }

    pub(super) async fn limit_tick(&self) -> R {
        let inner = async {
            if self.paused() || !self.limits_known() {
                return Ok::<Value, String>(Value::Null);
            }
            let cfg = self.cfg();
            let bc = resolve_evcc_bridge_config(&cfg);
            self.evcc_cap_tick(&cfg, &bc, false, true).await?;
            let steered = self.s().override_.is_some() || (bc.enabled && self.pro());
            if !steered && self.direct_unproven(&cfg, &bc) {
                let charger = self.need_charger(&cfg, &bc)?;
                let lim = self.charge_limit(&bc.charger, bc.loadpoint, &bc);
                let mut idle = false;
                if lim.is_some_and(|l| l.1 > 0.0) && !charger.has_limit_api() {
                    let st = charger.status(false).await.ok();
                    idle = st.as_ref().is_some_and(|s| is_true(s.get("ok")) && s.get("charging") == Some(&Value::Bool(false)));
                }
                if idle {
                    self.s().idle_at.insert(tk_bc(&bc), lim.map_or(0.0, |l| l.1));
                    return Ok(json!({"ok": true, "idle": true}));
                }
                let res = self.grid_cap_only_tick(&cfg, &bc, false).await?;
                if res.get("ok") == Some(&Value::Bool(false)) {
                    return Ok(res);
                }
            }
            let r = self.ensure_limit(&cfg, &bc, true).await?;
            Ok(if r.is_null() { json!({"ok": true}) } else { r })
        };
        match inner.await {
            Ok(v) => Ok(v),
            Err(err) => {
                self.set_error(Value::String(err.clone()));
                self.log("eos_evcc_error", json!({"error": err}));
                Ok(json!({"ok": false, "error": err}))
            }
        }
    }

    pub(super) fn power_limit_active(cap_w: f64, need_w: f64) -> Value {
        json!({"ok": false, "error": "power_limit_active", "limitW": num(cap_w), "minW": num(need_w),
            "message": format!("Leistungsgrenze aktiv ({} W) – Laden ist gerade nicht möglich (mindestens {} W).", ns(math_round(cap_w)), ns(math_round(need_w)))})
    }

    pub(super) fn set_deferred(&self, key: &str, on: bool) {
        if let Some(e) = self.owned(key)
            && is_true(g(&e, "deferred")) != on
        {
            let mut next = e.clone();
            next.shift_remove("deferred");
            if on {
                set(&mut next, "deferred", json!(true));
            }
            self.set_owned(key, Some(next));
        }
    }
}
