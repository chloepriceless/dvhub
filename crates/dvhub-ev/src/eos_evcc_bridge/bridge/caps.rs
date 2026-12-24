//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn locked<T, F: Future<Output = T>>(&self, f: F) -> T {
        let _g = self.lock.lock().await;
        f.await
    }

    pub(super) async fn locked_urgent<T, F: Future<Output = T>>(&self, f: F) -> T {
        self.urgent.fetch_add(1, Ordering::SeqCst);
        self.wake.notify_waiters();
        let r = self.locked(f).await;
        if self.urgent.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.urgent_done.notify_waiters();
        }
        r
    }

    pub(super) async fn fetch_plan(&self) -> Option<Result<Option<Value>, String>> {
        let woken = self.wake.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        if self.urgent.load(Ordering::SeqCst) > 0 {
            return None;
        }
        let sol = (self.d.get_solution)(8 * 24 * 4);
        tokio::select! {
            r = sol => Some(r),
            () = woken => None,
        }
    }

    pub(super) async fn grid_cap_only_tick(&self, cfg: &Value, bc: &BridgeConfig, force: bool) -> Result<Value, String> {
        let Some(cap) = self.grid_cap_w() else { return Ok(Value::Null) };
        if bc.charger == "evcc" {
            return Ok(Value::Null);
        }
        let charger = self.need_charger(cfg, bc)?;
        if !charger.is_configured() {
            return Ok(Value::Null);
        }
        let (charge, current_a, _) = grid_cap_amps(bc.max_current_a, bc, Some(cap));
        if charge && self.limit_only_capable(&charger, bc) {
            return self.limit_only_tick(cfg, bc, &charger, current_a, cap, force).await;
        }
        let action = if charge { "charge" } else { "stop" };
        let key = format!(
            "{}:{}:p14a:{action}:{}",
            bc.charger,
            ns(bc.loadpoint),
            if charge { ns(whole_for(&bc.charger, current_a)) } else { String::new() }
        );
        let unproven = self.s().box_max.get(&tk_bc(bc)).is_none_or(|p| p.identity != charger.ident);
        if !force && self.last_sent_key().as_str() == Some(&key) && !unproven {
            return Ok(json!({"ok": true, "unchanged": true, "gridCapW": num(cap)}));
        }
        if charge && !self.limits_known() {
            return Ok(json!({"ok": false, "skipped": "limits_unknown"}));
        }
        let res = if charge {
            self.cap_only(false, charger.charge(current_a, None, unproven)).await?
        } else {
            self.cap_only(false, charger.stop(unproven)).await?
        };
        if !ok(&res) && !has(&res, "stopped") {
            let e = err_text(&res, "wallbox write failed");
            self.set_error(e.clone());
            self.log("paragraph14a_wallbox_error", json!({"charger": charger.kind, "error": e}));
            return Ok(json!({"ok": false, "error": e}));
        }
        self.s().charge_key_for = Some((format!("{}:{}:p14a:charge:", bc.charger, ns(bc.loadpoint)), bc.charger.clone()));
        let stopped = has(&res, "stopped");
        let ls = obj! {"key" => key, "charger" => bc.charger.clone(), "action" => if stopped { "stop" } else { action },
        "currentA" => if stopped || !charge { Value::Null } else { num(current_a) }, "loadpoint" => num(bc.loadpoint), "at" => self.iso_now(), "gridCap" => true};
        self.set_last_sent(Some(ls.clone()));
        self.mark_grid_cap(bc, true);
        let mut data = obj! {"charger" => charger.kind.clone(), "capW" => num(cap), "action" => action, "currentA" => if charge { num(current_a) } else { Value::Null }};
        if charge {
            set(&mut data, "mode", json!("charge"));
        }
        self.log("paragraph14a_wallbox_capped", Value::Object(data));
        Ok(json!({"ok": true, "sent": ls, "gridCapW": num(cap)}))
    }

    pub(super) fn limit_only_capable(&self, charger: &Wrapped, bc: &BridgeConfig) -> bool {
        if bc.charger == "evcc" || charger.kind == "evcc" || !charger.has_limit_api() {
            return false;
        }
        self.owned(&tk_bc(bc)).is_none_or(|e| is_true(g(&e, "limitOnly")))
    }

    pub(super) async fn undo_limit(&self, charger: &Wrapped, key: &str, rec: &Obj) -> R {
        if str_of(g(rec, "cmd")) != Some("limit") {
            let rel = charger.release().await?;
            if !ok(&rel) {
                return Ok(if rel.is_null() { json!({"ok": false, "error": "release failed"}) } else { rel });
            }
        }
        let res = charger.unlimit(opt_num(g(rec, "origMaxCurrentA"))).await?;
        if ok(&res) {
            self.set_owned(key, None);
        } else {
            self.set_owned(key, Some(spread(rec, obj! {"cmd" => "limit"})));
        }
        Ok(res)
    }

    pub(super) async fn limit_only_tick(
        &self,
        cfg: &Value,
        bc: &BridgeConfig,
        charger: &Wrapped,
        current_a: f64,
        cap: f64,
        force: bool,
    ) -> R {
        let key = tk_bc(bc);
        let ident = charger.identity(cfg);
        let mut e = self.owned(&key);
        if let Some(ee) = e.as_ref()
            && let Some(ei) = g(ee, "identity").filter(|v| truthy(Some(v)))
            && truthy(Some(&ident))
            && ei != &ident
        {
            self.warn("ev_owned_identity_changed", json!({"charger": bc.charger}));
            self.set_owned(&key, None);
            e = None;
        }
        let cmd_key = format!("{}:{}:cap-limit:{}", bc.charger, ns(bc.loadpoint), ns(whole_for(&bc.charger, current_a)));
        if !force
            && e.as_ref().is_some_and(|e| str_of(g(e, "cmd")) == Some("limit") && is_true(g(e, "confirmed")))
            && self.last_sent_key().as_str() == Some(&cmd_key)
            && self.proven(&key, &ident, current_a)
        {
            return Ok(json!({"ok": true, "unchanged": true, "gridCapW": num(cap)}));
        }
        let e_limit = e.as_ref().and_then(|e| opt_num(g(e, "limitA")));
        if !self.limits_known() && !e_limit.is_some_and(|l| current_a < l) {
            return Ok(json!({"ok": false, "skipped": "limits_unknown"}));
        }
        let at = self.iso_now();
        let e = match e {
            Some(e) => e,
            None => {
                let st = charger.status(false).await.ok();
                let cur = st.as_ref().map_or(f64::NAN, |s| opt_num(s.get("currentA")).unwrap_or(f64::NAN));
                let orig = if st.as_ref().is_some_and(ok) && cur.is_finite() && cur >= 6.0 { cur } else { bc.max_current_a };
                let rec = obj! {"charger" => bc.charger.clone(), "loadpoint" => num(bc.loadpoint), "identity" => ident.clone(), "maxCurrentA" => num(bc.max_current_a),
                "cmd" => "limit", "limitOnly" => true, "origMaxCurrentA" => num(orig), "limitA" => Value::Null, "gridCap" => true,
                "confirmed" => false, "dvhubStarted" => false, "at" => at.clone()};
                self.set_owned(&key, Some(rec.clone()));
                rec
            }
        };
        if self.paused() {
            return Ok(json!({"ok": false, "skipped": "paused"}));
        }
        let resume = str_of(g(&e, "cmd")) != Some("limit");
        self.set_owned(
            &key,
            Some(spread(&e, obj! {"limitTriedA" => num(current_a), "gridCap" => true, "confirmed" => false, "at" => at.clone()})),
        );
        let res = charger.limit(current_a, resume).await?;
        if !ok(&res) {
            let er = err_text(&res, "wallbox write failed");
            self.set_error(er.clone());
            self.log("paragraph14a_wallbox_error", json!({"charger": charger.kind, "error": er}));
            return Ok(json!({"ok": false, "error": er}));
        }
        let cur = self.owned(&key).unwrap_or(e);
        self.set_owned(
            &key,
            Some(spread(
                &cur,
                obj! {"cmd" => "limit", "limitA" => num(current_a), "limitTriedA" => Value::Null, "gridCap" => true, "dvhubStarted" => false, "confirmed" => true, "at" => at.clone()},
            )),
        );
        let ls = obj! {"key" => cmd_key, "charger" => bc.charger.clone(), "action" => "limit", "currentA" => num(current_a), "loadpoint" => num(bc.loadpoint),
        "identity" => ident, "at" => at, "gridCap" => true};
        self.set_last_sent(Some(ls.clone()));
        self.log(
            "paragraph14a_wallbox_capped",
            json!({"charger": charger.kind, "capW": num(cap), "action": "limit", "currentA": num(current_a)}),
        );
        Ok(json!({"ok": true, "sent": ls, "gridCapW": num(cap)}))
    }

    pub(super) async fn neutralize_direct_limits(&self, cfg: &Value, bc0: &BridgeConfig, acc: &mut Acc) -> Result<(), String> {
        for e in self.owned_values() {
            if str_of(g(&e, "charger")) == Some("evcc") || !is_true(g(&e, "limitOnly")) || str_of(g(&e, "cmd")) != Some("limit") {
                continue;
            }
            let key = tk_obj(&e);
            let ech = to_js_string(g(&e, "charger"));
            let elp = opt_num(g(&e, "loadpoint")).unwrap_or(bc0.loadpoint);
            let bc = bc0.with_target(&ech, elp);
            let charger = self.get_charger(cfg, &bc);
            let Some(charger) = charger.filter(|c| c.is_configured() && c.caps.limit_state && c.caps.unlimit) else {
                acc.skipped.push("not_configured".into());
                continue;
            };
            let cur = charger.identity(cfg);
            let eid = g(&e, "identity").filter(|v| truthy(Some(v)));
            if eid.is_some() && cur.is_null() {
                self.halt_open("Wallbox nicht erreichbar, eigene Stromgrenze steht noch", true);
                acc.skipped.push("state_unknown".into());
                continue;
            }
            if eid.is_some_and(|i| i != &cur) {
                self.set_owned(&key, None);
                acc.skipped.push("identity_changed".into());
                continue;
            }
            let mut cands: Vec<f64> = Vec::new();
            for k in ["limitA", "limitTriedA"] {
                if let Some(a) = opt_num(g(&e, k)).filter(|a| a.is_finite())
                    && !cands.contains(&a)
                {
                    cands.push(a);
                }
            }
            let mut known = !cands.is_empty();
            let mut active = false;
            for a in &cands {
                let ds = charger.raw.limit_state(*a).await.ok();
                if !ds.as_ref().is_some_and(|d| truthy(d.get("known"))) {
                    known = false;
                    break;
                }
                if ds.as_ref().is_some_and(|d| truthy(d.get("active"))) {
                    active = true;
                    break;
                }
            }
            let same_target = |b: &Inner| {
                b.s().last_sent.as_ref().is_some_and(|l| {
                    let ch = str_of(g(l, "charger")).filter(|c| !c.is_empty()).map_or(ech.clone(), str::to_string);
                    let lp = nn(g(l, "loadpoint")).map_or(to_js_string(g(&e, "loadpoint")), |v| to_js_string(Some(v)));
                    target_key(&ch, &lp) == key
                })
            };
            if !known {
                self.warn("ev_emergency_stop_state_unknown", json!({"charger": ech}));
                self.halt_open("Zustand der Wallbox nicht lesbar, eigene Stromgrenze steht noch", true);
                acc.skipped.push("state_unknown".into());
                continue;
            }
            if !active {
                self.set_owned(&key, None);
                if same_target(self) {
                    self.s().last_sent = None;
                }
                acc.skipped.push("not_dvhub_state".into());
                continue;
            }
            let r = charger.unlimit(opt_num(g(&e, "origMaxCurrentA"))).await?;
            if !ok(&r) {
                self.halt_error(acc, to_js_string(Some(&err_text(&r, "wallbox unlimit failed"))), true);
                continue;
            }
            self.set_owned(&key, None);
            if same_target(self) {
                self.s().last_sent = None;
            }
            acc.released.push(format!("{ech}:{}", nn(g(&e, "loadpoint")).map_or(ns(bc0.loadpoint), |v| to_js_string(Some(v)))));
        }
        Ok(())
    }

    pub(super) async fn evcc_cap_tick(&self, cfg: &Value, bc: &BridgeConfig, force: bool, tighten_only: bool) -> Result<(), String> {
        let lps = self.loadpoints();
        let has_override = self.s().override_.is_some();
        let commanded = if bc.charger == "evcc" && (has_override || (bc.enabled && self.pro())) { Some(bc.loadpoint) } else { None };
        let ident = Value::String(wallbox_identity(cfg, "evcc"));
        for lp in &lps {
            let id = to_number(lp.get("id"));
            // JS `!(id >= 1)`: NaN fällt heraus
            if id.partial_cmp(&1.0).is_none_or(|o| o == std::cmp::Ordering::Less) || Some(id) == commanded || (self.d.foreign_loadpoint)(id)
            {
                continue;
            }
            if self.paused() {
                return Ok(());
            }
            let cap_w = self.loadpoint_cap_w(id, bc);
            let key = format!("evcc:{}", ns(id));
            let e = self.owned(&key);
            let tgt = bc.with_target("evcc", id);
            if e.as_ref().is_some_and(|e| g(e, "identity").is_some_and(|i| truthy(Some(i)) && i != &ident)) {
                self.set_owned(&key, None);
                continue;
            }
            if tighten_only && !self.evcc_unproven(lp, bc) {
                continue;
            }
            let base = e.clone().unwrap_or_else(|| obj! {"charger" => "evcc", "loadpoint" => num(id), "identity" => ident.clone(), "cmd" => "limit", "confirmed" => true, "gridCap" => false});
            let eg = |k: &str| e.as_ref().and_then(|e| g(e, k));
            let Some(cap_w) = cap_w else {
                if !is_true(eg("gridCap")) && nn(eg("origMaxCurrentA")).is_none() {
                    continue;
                }
                if !self.limits_known() {
                    continue;
                }
                let orig = opt_num(eg("origMaxCurrentA"));
                if let Some(o) = orig
                    && (nn(eg("limitA")).is_some() || is_true(eg("limitTried")))
                {
                    let r = self.need_charger(cfg, &tgt)?.limit(o, false).await?;
                    if !ok(&r) {
                        self.log("grid_connection_evcc_error", json!({"loadpoint": num(id), "error": err_text(&r, "maxcurrent failed")}));
                        continue;
                    }
                }
                let next = spread(
                    &self.owned(&key).unwrap_or_default(),
                    obj! {"gridCap" => false, "limitA" => Value::Null, "limitTried" => false, "limitOff" => false, "origMaxCurrentA" => Value::Null, "capSelected" => false},
                );
                let drop_it =
                    str_of(g(&next, "cmd")) == Some("limit") && !truthy(g(&next, "restore")) && nn(g(&next, "phasesPrev")).is_none();
                self.set_owned(&key, if drop_it { None } else { Some(next) });
                self.log("grid_connection_evcc_released", json!({"loadpoint": num(id), "currentA": or_null(eg("origMaxCurrentA"))}));
                continue;
            };
            if !self.limits_known()
                && (is_true(eg("limitOff"))
                    || opt_num(eg("limitA"))
                        .is_some_and(|la| (cap_w / (bc.voltage_v * Self::loadpoint_params(Some(lp), bc, None).0)).floor() >= la))
            {
                continue;
            }
            if bc.charger == "evcc" && id == bc.loadpoint && !is_true(eg("capSelected")) {
                let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                self.set_owned(&key, Some(spread(&cur, obj! {"capSelected" => true})));
            }
            let (ph, min_a) = Self::loadpoint_params(Some(lp), bc, None);
            let lmax = to_number(lp.get("maxCurrentA"));
            let orig = opt_num(eg("origMaxCurrentA")).unwrap_or(if lmax >= 6.0 { lmax } else { bc.max_current_a });
            let cap_a = js_min(orig, (cap_w / (bc.voltage_v * ph)).floor());
            if nn(eg("origMaxCurrentA")).is_none() {
                let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                self.set_owned(&key, Some(spread(&cur, obj! {"origMaxCurrentA" => num(orig)})));
            }
            if cap_a < min_a {
                if !force && is_true(eg("limitOff")) && self.proven(&format!("{key}:off"), &ident, 0.0) {
                    continue;
                }
                let restore_mode = eg("restore").and_then(|r| r.get("mode")).filter(|m| !m.is_null()).cloned();
                let lp_mode = lp.get("mode").filter(|m| truthy(Some(m)) && m.as_str() != Some("off")).cloned();
                let mode = restore_mode.or(lp_mode);
                if let Some(m) = mode.as_ref()
                    && !truthy(eg("restore"))
                {
                    let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                    self.set_owned(
                        &key,
                        Some(spread(&cur, obj! {"restore" => json!({"mode": m, "reason": "grid_cap", "at": self.iso_now()})})),
                    );
                }
                if !self.owned(&key).is_some_and(|c| is_true(g(&c, "capOffTried"))) {
                    let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                    self.set_owned(&key, Some(spread(&cur, obj! {"capOffTried" => true})));
                }
                let r = self.hard_stop(cfg, &tgt, None).await?;
                if !ok(&r) {
                    self.log("grid_connection_evcc_error", json!({"loadpoint": num(id), "error": err_text(&r, "mode off failed")}));
                    continue;
                }
                let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                self.set_owned(&key, Some(spread(&cur, obj! {"gridCap" => true, "limitOff" => true, "origMaxCurrentA" => num(orig)})));
                self.log(
                    "grid_connection_evcc_paused",
                    json!({"loadpoint": num(id), "capW": num(cap_w), "restoreMode": mode.unwrap_or(Value::Null)}),
                );
                continue;
            }
            if !force && opt_num(eg("limitA")) == Some(cap_a) && !is_true(eg("limitOff")) && self.proven(&key, &ident, cap_a) {
                continue;
            }
            if !self.owned(&key).is_some_and(|c| is_true(g(&c, "limitTried"))) {
                let cur = self.owned(&key).unwrap_or_else(|| base.clone());
                self.set_owned(&key, Some(spread(&cur, obj! {"limitTried" => true})));
            }
            let r = self.need_charger(cfg, &tgt)?.limit(cap_a, false).await?;
            if !ok(&r) {
                self.log("grid_connection_evcc_error", json!({"loadpoint": num(id), "error": err_text(&r, "maxcurrent failed")}));
                continue;
            }
            let cur = self.owned(&key).unwrap_or_else(|| base.clone());
            self.set_owned(
                &key,
                Some(spread(&cur, obj! {"gridCap" => true, "limitA" => num(cap_a), "limitOff" => false, "origMaxCurrentA" => num(orig)})),
            );
            self.log("grid_connection_evcc_limited", json!({"loadpoint": num(id), "capW": num(cap_w), "currentA": num(cap_a)}));
        }
        Ok(())
    }

    pub(super) async fn neutralize_evcc_caps(&self, cfg: &Value, bc0: &BridgeConfig, acc: &mut Acc) -> Result<(), String> {
        let ident = Value::String(wallbox_identity(cfg, "evcc"));
        for e in self.owned_values() {
            if str_of(g(&e, "charger")) != Some("evcc") || str_of(g(&e, "cmd")) == Some("charge") {
                continue;
            }
            let lowered = nn(g(&e, "origMaxCurrentA")).is_some() && (nn(g(&e, "limitA")).is_some() || is_true(g(&e, "limitTried")));
            let restore = g(&e, "restore").cloned().unwrap_or(Value::Null);
            let off = str_of(restore.get("reason")) == Some("grid_cap")
                && restore.get("mode").is_some_and(Value::is_string)
                && (is_true(g(&e, "limitOff")) || is_true(g(&e, "capOffTried")));
            if !lowered && !off {
                continue;
            }
            let key = tk_obj(&e);
            if g(&e, "identity").is_some_and(|i| truthy(Some(i)) && i != &ident) {
                acc.skipped.push("identity_changed".into());
                continue;
            }
            let elp = to_number(g(&e, "loadpoint"));
            let tgt = bc0.with_target("evcc", if elp >= 1.0 { elp } else { bc0.loadpoint });
            let Some(charger) = self.get_charger(cfg, &tgt).filter(Wrapped::is_configured) else {
                acc.skipped.push("not_configured".into());
                continue;
            };
            let mut all_ok = true;
            if lowered {
                let r = if charger.caps.limit {
                    charger.limit(to_number(g(&e, "origMaxCurrentA")), false).await?
                } else {
                    json!({"ok": false, "error": "limit unsupported"})
                };
                if !ok(&r) {
                    all_ok = false;
                    self.halt_error(acc, to_js_string(Some(&err_text(&r, "maxcurrent failed"))), true);
                }
            }
            let current_back = lowered && all_ok;
            let mut mode_done = !off;
            let rmode = restore.get("mode").cloned().unwrap_or(Value::Null);
            if off {
                let st = charger.status(true).await.ok();
                let found = st.as_ref().filter(|s| ok(s)).map(|s| s.get("raw").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null));
                let modes = modes_of(self.owned(&key).as_ref());
                match found {
                    None => {
                        self.halt_open("evcc nicht erreichbar, von DVhub abgeschalteter Ladepunkt nicht zurückgestellt", true);
                        acc.skipped.push("state_unknown".into());
                    }
                    Some(f) if f == rmode => mode_done = true,
                    Some(f) if !modes.contains(&f) => mode_done = true,
                    Some(_) => {
                        let c = self.need_charger(cfg, &tgt.with_stop_mode(&to_js_string(Some(&rmode))))?;
                        let r = c.stop(false).await?;
                        if ok(&r) {
                            mode_done = true;
                        } else {
                            all_ok = false;
                            self.halt_error(acc, to_js_string(Some(&err_text(&r, "mode restore failed"))), true);
                        }
                    }
                }
            }
            let mode_back = off && mode_done;
            let cur = self.owned(&key).unwrap_or_else(|| e.clone());
            if all_ok && mode_done {
                let mut extra = obj! {"gridCap" => false, "limitA" => Value::Null, "limitTried" => false, "limitOff" => false, "origMaxCurrentA" => Value::Null};
                if off {
                    extra = spread(&extra, obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "capOffTried" => false});
                }
                let next = spread(&cur, extra);
                let drop_it =
                    str_of(g(&next, "cmd")) == Some("limit") && !truthy(g(&next, "restore")) && nn(g(&next, "phasesPrev")).is_none();
                self.set_owned(&key, if drop_it { None } else { Some(next) });
                acc.released.push(format!("evcc:{}", ns(tgt.loadpoint)));
            } else if current_back {
                // Nur ein Teil kam an. Er ist damit erledigt: Die Wiederholung schreibt ihn nicht noch einmal, denn der Kunde kann
                // Strom oder Modus inzwischen in evcc selbst geändert haben.
                self.set_owned(
                    &key,
                    Some(spread(&cur, obj! {"limitA" => Value::Null, "limitTried" => false, "origMaxCurrentA" => Value::Null})),
                );
            } else if mode_back {
                let part = obj! {"restore" => Value::Null, "dvhubModes" => json!([]), "capOffTried" => false, "limitOff" => false};
                self.set_owned(&key, Some(spread(&cur, part)));
            }
            // Das Protokoll nennt, was dieser Versuch zurückgestellt hat.
            if current_back || mode_back {
                self.log(
                    "grid_connection_evcc_released",
                    json!({"loadpoint": num(tgt.loadpoint), "currentA": if current_back { or_null(g(&e, "origMaxCurrentA")) } else { Value::Null },
                    "mode": if mode_back { rmode } else { Value::Null }, "reason": "emergency_stop"}),
                );
            }
        }
        Ok(())
    }
}
