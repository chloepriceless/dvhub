//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn tick(&self, force: bool) -> Value {
        if !force && self.lock.try_lock().is_err() {
            return json!({"ok": false, "error": "busy"});
        }
        loop {
            let res = self.locked(self.run_tick(force)).await;
            if res != preempted_v() {
                return res;
            }
            while self.urgent.load(Ordering::SeqCst) > 0 {
                let n = self.urgent_done.notified();
                tokio::pin!(n);
                n.as_mut().enable();
                if self.urgent.load(Ordering::SeqCst) == 0 {
                    break;
                }
                n.await;
            }
        }
    }

    pub(super) async fn run_tick(&self, force: bool) -> Value {
        let res = self.run_tick_inner(force).await;
        if res == preempted_v() {
            return res;
        }
        let cfg = self.cfg();
        match self.ensure_limit(&cfg, &resolve_evcc_bridge_config(&cfg), false).await {
            Ok(limited) => {
                if limited.get("ok") == Some(&Value::Bool(false)) {
                    limited
                } else {
                    res
                }
            }
            Err(err) => {
                self.set_error(Value::String(err.clone()));
                self.log("eos_evcc_error", json!({"error": err}));
                json!({"ok": false, "error": err})
            }
        }
    }

    pub(super) async fn run_tick_inner(&self, force: bool) -> Value {
        match self.run_tick_body(force).await {
            Ok(v) => v,
            Err(err) => {
                self.set_error(Value::String(err.clone()));
                self.log("eos_evcc_error", json!({"error": err}));
                json!({"ok": false, "error": err})
            }
        }
    }

    pub(super) async fn run_tick_body(&self, mut force: bool) -> R {
        self.s().last_tick_at = self.now();
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        self.observe_phases(&cfg, &bc);
        self.s().idle_at.clear();
        if self.paused() {
            let mut s = self.s();
            s.box_max.clear();
            s.limit_retry.clear();
            return Ok(paused_v());
        }
        let mut override_res = Value::Null;
        if self.s().override_.is_some() {
            override_res = self.override_tick(&cfg, &bc, force, false).await?;
            if override_res.is_null() {
                force = true;
            }
        }
        if self.paused() {
            return Ok(if override_res.is_null() { paused_v() } else { override_res });
        }
        self.evcc_cap_tick(&cfg, &bc, force, false).await?;
        self.apply_pending_restore(&cfg, &bc).await?;
        if !override_res.is_null() {
            return Ok(override_res);
        }
        if self.paused() {
            return Ok(paused_v());
        }
        self.release_orphans(&cfg, &bc).await?;
        if !bc.enabled {
            return self.tick_disabled(&cfg, &bc, force).await;
        }
        let other = self.s().last_sent.as_ref().and_then(|l| str_of(g(l, "charger")).filter(|c| !c.is_empty()).map(str::to_string));
        if other.is_some_and(|c| c != bc.charger) {
            self.release_if_needed(&cfg, &bc).await?;
        }
        let charger = self.need_charger(&cfg, &bc)?;
        if !charger.is_configured() {
            return Ok(json!({"ok": false, "skipped": format!("{} not configured", bc.charger)}));
        }
        if !self.pro() {
            let capped = self.grid_cap_only_tick(&cfg, &bc, force).await?;
            if !capped.is_null() {
                return Ok(capped);
            }
            if is_true(self.s().last_sent.as_ref().and_then(|l| g(l, "gridCap"))) {
                self.release_if_needed(&cfg, &bc).await?;
            }
            return Ok(json!({"ok": false, "skipped": "pro required"}));
        }
        let Some(solution) = self.fetch_plan().await else { return Ok(preempted_v()) };
        let solution = solution.ok().flatten();
        let mut plan_note = self.refresh_plan(&bc, solution);
        let mut slot = self.slot_now(&mut plan_note);
        let plan_limit_w = opt_num(g(&slot, "planLimitW"));
        let gcw = self.grid_cap_w().map(|c| json!(c));
        slot = apply_grid_cap(&Value::Object(under_plan_limit(slot, plan_limit_w, &bc)), &bc, gcw.as_ref())
            .as_object()
            .cloned()
            .unwrap_or_default();
        let unplugged =
            charger.kind == "evcc" && self.find_loadpoint(bc.loadpoint).is_some_and(|lp| lp.get("connected") == Some(&Value::Bool(false)));
        let max_stop = self.eval_max_stop(&slot);
        if max_stop {
            slot = spread(&slot, obj! {"action" => "stop", "currentA" => Value::Null, "chargePowerW" => Value::Null, "maxStop" => true});
        }
        slot = self.plan_phases(&cfg, &bc, &charger, slot, unplugged, plan_limit_w);
        let one_phase_blocked = self.one_phase_blocked(&bc, &charger, &slot, max_stop);
        let prefix = format!("{}:{}", bc.charger, ns(bc.loadpoint));
        if one_phase_blocked {
            if self.last_sent_key().as_str() != Some(&format!("{prefix}:one-phase-blocked")) {
                self.warn("ev_one_phase_blocked", json!({"minCurrentA": num(bc.min_current_a), "onePhaseMaxA": num(bc.one_phase_max_a)}));
            }
            slot = spread(
                &slot,
                obj! {"action" => "stop", "currentA" => Value::Null, "chargePowerW" => Value::Null, "onePhaseBlocked" => true},
            );
        }
        let st = self.stop_flags(&bc, &slot, plan_limit_w, max_stop, one_phase_blocked, unplugged, &prefix);
        let (hard_stop, phases_done, phase_reason) = (st.hard_stop, st.phases_done, st.phase_reason);
        if !force && self.last_sent_key().as_str() == Some(&st.key) {
            let expected = self.s().last_sent.as_ref().and_then(|l| g(l, "mode")).cloned().unwrap_or(Value::Null);
            let drift = if charger.kind == "evcc" { Self::mode_drift(&charger, &expected).await } else { None };
            let Some(drift) = drift else {
                self.set_error(plan_note);
                if phases_done {
                    self.restore_phases(&cfg, &bc, phase_reason).await?;
                }
                return Ok(json!({"ok": true, "unchanged": true}));
            };
            self.log("eos_evcc_mode_corrected", json!({"loadpoint": num(bc.loadpoint), "found": drift, "expected": expected}));
        }
        if self.paused() {
            return Ok(paused_v());
        }
        if !self.limits_known() && !hard_stop && (is_charge(&slot) || bc.stop_mode != "off") {
            return Ok(json!({"ok": false, "skipped": "limits_unknown"}));
        }
        let result = if hard_stop { self.hard_stop(&cfg, &bc, Some(&charger)).await? } else { self.send(&charger, &bc, &slot).await? };
        if result == paused_v() {
            return Ok(paused_v());
        }
        if result == limits_unknown_v() || has(&result, "held") {
            return Ok(json!({"ok": false, "skipped": or_null(result.get("skipped"))}));
        }
        if has(&result, "stopped") {
            slot = spread(&slot, obj! {"action" => "stop", "currentA" => Value::Null});
        }
        if !ok(&result) && !has(&result, "stopped") {
            let er = err_text(&result, "evcc write failed");
            self.set_error(er.clone());
            self.log("eos_evcc_error", json!({"loadpoint": num(bc.loadpoint), "action": or_null(g(&slot, "action")), "error": er}));
            return Ok(json!({"ok": false, "error": er}));
        }
        self.set_error(plan_note);
        self.record_sent(&cfg, &bc, slot, &result, st, &prefix, plan_limit_w).await
    }

    /// Zweig `!bc.enabled` aus `run_tick_body` (Node `runTick`): erst Netzgrenze, dann Freigabe; Reihenfolge unverändert.
    async fn tick_disabled(&self, cfg: &Value, bc: &BridgeConfig, force: bool) -> R {
        let capped = self.grid_cap_only_tick(cfg, bc, force).await?;
        if !capped.is_null() {
            return Ok(capped);
        }
        let waiting = self.owned(&tk_bc(bc));
        if self.s().last_sent.is_none()
            && let Some(w) = waiting.filter(|w| is_true(g(w, "deferred")))
        {
            self.set_last_sent(Some(obj! {"key" => Value::Null, "charger" => bc.charger.clone(), "loadpoint" => num(bc.loadpoint),
            "identity" => or_null(g(&w, "identity")), "action" => or_null(g(&w, "cmd")), "currentA" => Value::Null, "at" => Value::Null}));
        }
        self.release_if_needed(cfg, bc).await?;
        Ok(json!({"ok": false, "skipped": "disabled"}))
    }

    /// Plan aus der EOS-Lösung übernehmen oder den letzten Plan innerhalb `PLAN_GRACE_MS` weiter gelten lassen;
    /// liefert den Hinweistext (`plan_note`).
    fn refresh_plan(&self, bc: &BridgeConfig, solution: Option<Value>) -> Value {
        let mut plan_note = Value::Null;
        let now = self.now();
        let fetched = solution.as_ref().is_some_and(|s| s.get("rows").and_then(Value::as_array).is_some_and(|r| !r.is_empty()));
        if fetched {
            let sol = solution.unwrap_or(Value::Null);
            let plan = build_ev_plan(&sol, bc);
            let mut s = self.s();
            s.last_generated_at = sol.get("generatedAt").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
            s.last_plan = plan;
            s.last_plan_fetched_at = now;
            s.using_stale_plan = false;
        } else {
            let (has_plan, fetched_at, stale, gen_at) = {
                let s = self.s();
                (!s.last_plan.is_empty(), s.last_plan_fetched_at, s.using_stale_plan, s.last_generated_at.clone())
            };
            if has_plan && now - fetched_at <= PLAN_GRACE_MS {
                plan_note = json!("EOS-Plan gerade nicht abrufbar — letzter Plan gilt weiter");
                if !stale {
                    self.log("eos_evcc_plan_fallback", json!({"planGeneratedAt": gen_at, "fetchedAt": iso(fetched_at.trunc() as i64)}));
                }
                self.s().using_stale_plan = true;
            } else {
                let mut s = self.s();
                s.last_plan = Vec::new();
                s.using_stale_plan = false;
            }
        }
        plan_note
    }

    /// Slot für jetzt aus dem Plan; ohne Slot/ohne E-Auto-Werte ein Stopp-Slot (Hinweis in `plan_note`).
    fn slot_now(&self, plan_note: &mut Value) -> Obj {
        let found = slot_at(&self.s().last_plan, self.now()).cloned();
        match found.as_ref().and_then(Value::as_object).filter(|s| truthy(g(s, "action"))) {
            Some(s) => s.clone(),
            None => {
                *plan_note = Value::String(
                    if found.is_some() { "EOS-Plan ohne E-Auto-Werte (E-Auto in EOS angemeldet?)" } else { "kein EOS-Slot fuer jetzt" }
                        .into(),
                );
                if self.s().last_sent.as_ref().is_some_and(|l| str_of(g(l, "action")) == Some("charge")) {
                    self.log("eos_evcc_plan_lost", json!({"reason": *plan_note}));
                }
                let t = self.now();
                let mut m =
                    obj! {"ts" => num(t), "endTs" => num(t), "action" => "stop", "currentA" => Value::Null, "chargePowerW" => Value::Null};
                if let Some(pl) = found.as_ref().and_then(|s| nn(s.get("planLimitW"))) {
                    set(&mut m, "planLimitW", pl.clone());
                }
                m
            }
        }
    }

    /// Max-Ladestand des Autos prüfen (Protokoll beim Wechsel, `max_hold` setzen); `true` = Ladung stoppen.
    fn eval_max_stop(&self, slot: &Obj) -> bool {
        let max_limit = (self.d.get_ev_max_stop)();
        let hold = self.s().max_hold.clone();
        let max_eval = evaluate_max_stop(max_limit.as_ref(), hold.as_ref(), self.now());
        let max_stop = is_true(max_eval.get("stop"));
        if max_stop && hold.is_none() {
            self.log(
                "ev_max_soc_reached",
                json!({"maxSocPct": max_eval.get("hold").and_then(|h| h.get("maxSocPct")).cloned().unwrap_or(Value::Null),
                "socPct": max_limit.as_ref().and_then(|l| l.get("socPct")).cloned().unwrap_or(Value::Null), "planned": or_null(g(slot, "action"))}),
            );
        }
        if !max_stop && let Some(h) = hold.as_ref() {
            self.log(
                    "ev_max_soc_released",
                    json!({"maxSocPct": h.get("maxSocPct").cloned().unwrap_or(Value::Null), "socPct": or_null(max_limit.as_ref().and_then(|l| l.get("socPct")))}),
                );
        }
        self.s().max_hold = max_eval.get("hold").filter(|h| !h.is_null()).cloned();
        max_stop
    }

    /// Phasenwahl des Slots (1-/3-phasig, Kundeneinstellung, Netzgrenze); verändert den `slot`. Die Netzgrenze
    /// kommt über `grid_cap_w`, das den gehaltenen Wert (`held_cap`) fortschreibt.
    fn plan_phases(
        &self,
        cfg: &Value,
        bc: &BridgeConfig,
        charger: &Wrapped,
        mut slot: Obj,
        unplugged: bool,
        plan_limit_w: Option<f64>,
    ) -> Obj {
        let lps = self.loadpoints();
        if is_charge(&slot) && charger.kind == "evcc" && self.phases_hands_off(&tk_bc(bc)) {
            if self.customer_phases(bc) == 1.0 {
                let one = power_to_current_a(to_number(g(&slot, "chargePowerW")), &BridgeConfig { phases: 1.0, ..bc.clone() });
                let (charge, a, cap) = grid_cap_amps(one, bc, self.grid_cap_w());
                if charge {
                    let mut extra = obj! {"currentA" => num(a)};
                    if let Some(c) = cap {
                        set(&mut extra, "gridCapW", num(c));
                    }
                    slot = under_plan_limit(spread(&slot, extra), plan_limit_w, bc);
                }
            }
        } else if is_charge(&slot)
            && charger.caps.set_phases
            && self.grid_cap_w().is_none()
            && plan_limit_w.is_none()
            && !unplugged
            && one_phase_charging_available(cfg, &lps)
        {
            let pw = to_number(g(&slot, "chargePowerW"));
            if pw < min_charge_w(bc) && pw <= bc.one_phase_max_a * bc.voltage_v + 1e-6 {
                let one = BridgeConfig { phases: 1.0, ..bc.clone() };
                slot = spread(&slot, obj! {"phases" => 1, "currentA" => num(power_to_current_a(pw, &one))});
            } else {
                slot = spread(&slot, obj! {"phases" => 3});
            }
        }
        slot
    }

    /// Mindeststrom liegt über dem, was einphasig geht, und (außer bei Max-SoC-Stopp) ist einphasig eingestellt
    /// (`phases == 1`) oder der Ladeslot würde einphasig laden.
    fn one_phase_blocked(&self, bc: &BridgeConfig, charger: &Wrapped, slot: &Obj, max_stop: bool) -> bool {
        bc.min_current_a > bc.one_phase_max_a
            && !max_stop
            && (bc.phases == 1.0
                || (is_charge(slot)
                    && (opt_num(g(slot, "phases")) == Some(1.0)
                        || (charger.kind == "evcc" && self.phases_hands_off(&tk_bc(bc)) && self.customer_phases(bc) == 1.0))))
    }

    /// Stopp-Gründe des Slots, Phasen-Rückgabegrund und Schlüssel für `last_sent`.
    #[allow(clippy::too_many_arguments)]
    fn stop_flags(
        &self,
        bc: &BridgeConfig,
        slot: &Obj,
        plan_limit_w: Option<f64>,
        max_stop: bool,
        one_phase_blocked: bool,
        unplugged: bool,
        prefix: &str,
    ) -> TickStops {
        let is_stop = str_of(g(slot, "action")) == Some("stop");
        let cap_stop = is_stop && (nn(g(slot, "gridCapW")).is_some() || self.grid_cap_w().is_some());
        let limit_stop = is_stop && plan_limit_w.is_some() && !cap_stop && !max_stop && !one_phase_blocked;
        let hard_stop = cap_stop || max_stop || one_phase_blocked || limit_stop;
        let phases_done = !is_charge(slot) || unplugged;
        let phase_reason = if unplugged {
            "unplugged"
        } else if max_stop {
            "max_soc"
        } else if cap_stop {
            "grid_cap"
        } else if limit_stop {
            "plan_limit"
        } else {
            "plan_stop"
        };
        let key = if one_phase_blocked {
            format!("{prefix}:one-phase-blocked")
        } else if cap_stop {
            format!("{prefix}:grid-cap-stop")
        } else if max_stop {
            format!("{prefix}:max-soc-stop")
        } else if limit_stop {
            format!("{prefix}:plan-limit-stop")
        } else {
            Self::slot_key(bc, slot)
        };
        TickStops { key, max_stop, cap_stop, hard_stop, phases_done, phase_reason }
    }

    /// Nach erfolgreichem Befehl: `last_sent` setzen, Netzgrenzen-Marke, Protokoll, Phasen zurück.
    #[allow(clippy::too_many_arguments)]
    async fn record_sent(
        &self,
        cfg: &Value,
        bc: &BridgeConfig,
        slot: Obj,
        result: &Value,
        st: TickStops,
        prefix: &str,
        plan_limit_w: Option<f64>,
    ) -> R {
        let TickStops { key, max_stop, cap_stop, hard_stop, phases_done, phase_reason } = st;
        self.s().charge_key_for = if nn(g(&slot, "phases")).is_some_and(|p| truthy(Some(p))) {
            None
        } else {
            Some((format!("{prefix}:charge:"), bc.charger.clone()))
        };
        let had_grid_cap = self.owned(&tk_bc(bc)).is_some_and(|e| is_true(g(&e, "gridCap")));
        let action = or_null(g(&slot, "action"));
        let charge_now = action.as_str() == Some("charge");
        let mut ls = obj! {"key" => key, "charger" => bc.charger.clone(), "action" => action.clone(), "currentA" => or_null(g(&slot, "currentA")),
        "chargePowerW" => or_null(g(&slot, "chargePowerW"))};
        if let Some(p) = g(&slot, "phases").filter(|p| truthy(Some(p))) {
            set(&mut ls, "phases", p.clone());
        }
        set(&mut ls, "loadpoint", num(bc.loadpoint));
        set(
            &mut ls,
            "mode",
            if charge_now {
                json!("now")
            } else if hard_stop || has(result, "stopped") {
                json!("off")
            } else {
                json!(bc.stop_mode)
            },
        );
        set(&mut ls, "released", json!(!charge_now && !hard_stop && bc.charger != "evcc" && bc.stop_mode != "off"));
        if cap_stop {
            let c = nn(g(&slot, "gridCapW")).cloned().or_else(|| self.grid_cap_w().map(num)).unwrap_or(Value::Null);
            set(&mut ls, "gridCapW", c);
        }
        if max_stop {
            let m = self.s().max_hold.as_ref().and_then(|h| h.get("maxSocPct")).cloned().unwrap_or(Value::Null);
            set(&mut ls, "maxSocPct", m);
        }
        if let Some(pl) = plan_limit_w {
            set(&mut ls, "planLimitW", num(pl));
        }
        set(&mut ls, "slotTs", Value::String(iso(to_number(g(&slot, "ts")).trunc() as i64)));
        set(&mut ls, "at", Value::String(self.iso_now()));
        self.set_last_sent(Some(ls.clone()));
        if had_grid_cap {
            self.mark_grid_cap(bc, false);
        }
        if cap_stop {
            self.mark_grid_cap(bc, true);
        }
        self.log("eos_evcc_command", Value::Object(ls.clone()));
        if phases_done {
            self.restore_phases(cfg, bc, phase_reason).await?;
        }
        Ok(json!({"ok": true, "sent": ls}))
    }
}

/// Ergebnis von `stop_flags`: warum gestoppt wird und unter welchem Schlüssel der Befehl gemerkt wird.
struct TickStops {
    key: String,
    max_stop: bool,
    cap_stop: bool,
    hard_stop: bool,
    phases_done: bool,
    phase_reason: &'static str,
}

fn is_charge(s: &Obj) -> bool {
    str_of(g(s, "action")) == Some("charge")
}

/// Plan-Obergrenze (`planLimitW`) auf einen Lade-Slot anwenden (vorher Closure `under_plan_limit` in `runTick`).
fn under_plan_limit(x: Obj, plan_limit_w: Option<f64>, bc: &BridgeConfig) -> Obj {
    let Some(pl) = plan_limit_w else { return x };
    if str_of(g(&x, "action")) != Some("charge") {
        return x;
    }
    let (charge, a, _) = grid_cap_amps(to_number(g(&x, "currentA")), bc, Some(pl));
    if charge {
        spread(&x, obj! {"currentA" => num(a)})
    } else {
        spread(&x, obj! {"action" => "stop", "currentA" => Value::Null, "chargePowerW" => Value::Null})
    }
}
