//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) async fn emergency_stop(&self) -> R {
        let _g = self.lock.lock().await;
        self.s().neutralizing = true;
        let res = self.neutralize_all().await;
        {
            let mut s = self.s();
            s.neutralizing = false;
            s.box_max.clear();
        }
        let res = res?;
        let cfg = self.cfg();
        let untouched =
            self.victron_blocked(&cfg) && (resolve_evcc_bridge_config(&cfg).charger == "victron" || self.s().owned.contains_key("victron"));
        if !untouched {
            return Ok(res);
        }
        let mut m = res.as_object().cloned().unwrap_or_default();
        let errs: Vec<String> =
            [res.get("error").filter(|e| truthy(Some(e))).map(|e| to_js_string(Some(e))), Some(VICTRON_WALLBOX_UNTOUCHED_TEXT.to_string())]
                .into_iter()
                .flatten()
                .collect();
        set(&mut m, "ok", json!(false));
        set(&mut m, "error", Value::String(errs.join("; ")));
        Ok(Value::Object(m))
    }

    pub(super) async fn neutralize_all(&self) -> R {
        let cfg = self.cfg();
        let bc0 = resolve_evcc_bridge_config(&cfg);
        let mut acc = Acc::default();
        let mut stopped: Vec<String> = Vec::new();
        self.s().halt_open.clear();
        let phase_snapshot: Vec<Obj> = self
            .owned_values()
            .into_iter()
            .filter(|e| str_of(g(e, "charger")) == Some("evcc") && nn(g(e, "phasesPrev")).is_some() && !truthy(g(e, "phasesForeign")))
            .collect();
        self.neutralize_evcc_caps(&cfg, &bc0, &mut acc).await?;
        self.neutralize_direct_limits(&cfg, &bc0, &mut acc).await?;
        let targets: Vec<Obj> = self
            .owned_values()
            .into_iter()
            .filter(|e| str_of(g(e, "cmd")) == Some("charge") || self.leaves_profile(&cfg, &bc0, e))
            .collect();
        if targets.is_empty() && acc.released.is_empty() && acc.errors.is_empty() && phase_snapshot.is_empty() {
            let s = self.s();
            let dflt = if s.last_sent.is_some() || !s.owned.is_empty() { "not_charging" } else { "not_controlled" };
            return Ok(json!({"ok": true, "skipped": acc.skipped.first().cloned().unwrap_or_else(|| dflt.to_string())}));
        }
        for r in &targets {
            self.neutralize_target(&cfg, &bc0, r, &mut acc, &mut stopped).await?;
        }
        if !phase_snapshot.is_empty() {
            self.neutralize_phases(&cfg, &bc0, &phase_snapshot, &mut acc).await?;
        }
        if !acc.released.is_empty() {
            self.log("ev_emergency_stop_released", json!({"targets": acc.released}));
        }
        if !acc.restored_phases.is_empty() {
            self.log("ev_emergency_stop_phases_restored", json!({"targets": acc.restored_phases}));
        }
        if !stopped.is_empty() {
            self.note_emergency_stop(&stopped);
        }
        self.emergency_result(&acc, &stopped)
    }

    /// Eigener Eintrag an einer Box, die auch nach dem Stopp eine Vorgabe von DVhub trägt (OCPP: Ladeprofil 0 A).
    fn leaves_profile(&self, cfg: &Value, bc0: &BridgeConfig, r: &Obj) -> bool {
        let ch = str_of(g(r, "charger")).filter(|c| !c.is_empty()).unwrap_or(&bc0.charger);
        let lp = to_number(g(r, "loadpoint"));
        let bc = bc0.with_target(ch, if lp >= 1.0 { lp } else { bc0.loadpoint });
        self.get_charger(cfg, &bc).is_some_and(|c| c.caps.halt_release)
    }

    /// Not-Halt: diese eigene Vorgabe bleibt stehen (nichts gesendet oder nicht angekommen).
    pub(super) fn halt_open(&self, text: impl Into<String>, again: bool) {
        self.s().halt_open.push((text.into(), again));
    }

    /// Not-Halt: das Gerät hat die Rücknahme mit einem Fehler beantwortet.
    pub(super) fn halt_error(&self, acc: &mut Acc, e: String, again: bool) {
        self.halt_open(e.clone(), again);
        acc.errors.push(e);
    }

    /// Ein Ziel (`r`) von `neutralize_all`: freigeben oder Wallbox stoppen; `Ok` ohne Wirkung = übersprungen (Grund in `acc`).
    async fn neutralize_target(
        &self,
        cfg: &Value,
        bc0: &BridgeConfig,
        r: &Obj,
        acc: &mut Acc,
        stopped: &mut Vec<String>,
    ) -> Result<(), String> {
        let rch = str_of(g(r, "charger")).filter(|c| !c.is_empty()).unwrap_or(&bc0.charger).to_string();
        let rlp = to_number(g(r, "loadpoint"));
        let bc = bc0.with_target(&rch, if rlp >= 1.0 { rlp } else { bc0.loadpoint });
        let Some(charger) = self.get_charger(cfg, &bc).filter(Wrapped::is_configured) else {
            // OCPP ohne feste Kennung gilt als „nicht eingerichtet“, solange keine Box verbunden ist.
            if self.leaves_profile(cfg, bc0, r) {
                self.halt_open("Wallbox nicht verbunden, nichts gesendet", true);
            }
            acc.skipped.push("not_configured".into());
            return Ok(());
        };
        let cur = charger.identity(cfg);
        let rid = g(r, "identity").filter(|v| truthy(Some(v)));
        if rid.is_some() && cur.is_null() {
            self.halt_open("Wallbox nicht erreichbar, nichts gesendet", true);
            acc.skipped.push("state_unknown".into());
            return Ok(());
        }
        if rid.is_some_and(|i| i != &cur) {
            self.warn("ev_emergency_stop_identity_changed", json!({"charger": bc.charger, "loadpoint": num(bc.loadpoint)}));
            self.set_owned(&tk_bc(&bc), None);
            acc.skipped.push("identity_changed".into());
            return Ok(());
        }
        if charger.caps.halt_release {
            let res = charger.raw.halt_release().await?;
            if !ok(&res) {
                let e = to_js_string(Some(&err_text(&res, "wallbox write failed")));
                self.halt_error(acc, e, res.get("retry") != Some(&Value::Bool(false)));
                return Ok(());
            }
            self.set_owned(&tk_bc(&bc), None);
            // Nach dem Aufheben gilt nichts mehr als schon gesendet.
            self.s().last_sent = None;
            let at = format!("{}:{}", bc.charger, ns(bc.loadpoint));
            if str_of(res.get("action")) == Some("stopped") {
                stopped.push(at)
            } else {
                acc.released.push(at)
            }
            return Ok(());
        }
        let mut ref_state = r.clone();
        let cur_as: Vec<Value> = ["currentA", "confirmedCurrentA", "limitTriedA", "limitA"]
            .iter()
            .filter_map(|k| opt_num(g(r, k)).filter(|a| a.is_finite()).map(num))
            .collect();
        set(&mut ref_state, "currentAs", Value::Array(cur_as));
        if charger.kind != "evcc" {
            let ds = if charger.caps.dvhub_state { charger.raw.dvhub_state(&Value::Object(ref_state.clone())).await.ok() } else { None };
            if !ds.as_ref().is_some_and(|d| truthy(d.get("known"))) {
                self.warn("ev_emergency_stop_state_unknown", json!({"charger": bc.charger}));
                if charger.caps.dvhub_state {
                    self.halt_open("Zustand der Wallbox nicht lesbar oder nicht eindeutig, nichts gesendet", true);
                } else if charger.status(true).await.ok().is_none_or(|s| !ok(&s) || s.get("connected") != Some(&Value::Bool(false))) {
                    self.halt_open("Diese Wallbox meldet nicht, ob die Ladung von DVhub stammt, nichts gesendet", false);
                }
                acc.skipped.push("state_unknown".into());
                return Ok(());
            }
            if !ds.as_ref().is_some_and(|d| truthy(d.get("active"))) {
                self.set_owned(&tk_bc(&bc), None);
                acc.skipped.push("not_dvhub_state".into());
                return Ok(());
            }
        }
        if charger.kind == "evcc" {
            let st = charger.status(true).await.ok().filter(ok);
            let Some(st) = st else {
                self.halt_open("evcc nicht erreichbar, nichts gesendet", true);
                acc.skipped.push("state_unknown".into());
                return Ok(());
            };
            if st.get("raw").and_then(|x| x.get("mode")).and_then(Value::as_str) != Some("now") {
                self.set_owned(&tk_bc(&bc), Self::phase_only_record(r));
                acc.skipped.push("not_dvhub_state".into());
                return Ok(());
            }
        }
        let override_here = {
            let s = self.s();
            s.override_.as_ref().is_some_and(|o| match g(o, "target").filter(|t| truthy(Some(t))) {
                None => true,
                Some(t) => target_key(&to_js_string(t.get("charger")), &to_js_string(t.get("loadpoint"))) == tk_obj(r),
            })
        };
        if charger.kind != "evcc" && is_true(g(r, "gridCap")) && !is_true(g(r, "dvhubStarted")) && (!override_here || is_true(g(r, "hand")))
        {
            let rmax = to_number(g(r, "maxCurrentA"));
            let full_a = if rmax.is_finite() && rmax > 0.0 { rmax } else { bc.max_current_a };
            let res = if charger.kind == "openwb" {
                self.cap_only(true, charger.charge(full_a, None, false)).await?
            } else if is_true(g(r, "hand")) && charger.caps.restore_current {
                charger.raw.restore_current(full_a).await?
            } else {
                charger.release().await?
            };
            if !ok(&res) {
                self.halt_error(acc, to_js_string(Some(&err_text(&res, "wallbox release failed"))), true);
                return Ok(());
            }
            self.set_owned(&tk_bc(&bc), None);
            let same = self.s().last_sent.as_ref().is_some_and(|l| {
                let ch = str_of(g(l, "charger")).filter(|c| !c.is_empty()).unwrap_or(&bc.charger).to_string();
                let lp = nn(g(l, "loadpoint")).map_or(ns(bc.loadpoint), |v| to_js_string(Some(v)));
                target_key(&ch, &lp) == tk_bc(&bc)
            });
            if same {
                self.s().last_sent = None;
            }
            acc.released.push(format!("{}:{}", bc.charger, ns(bc.loadpoint)));
            return Ok(());
        }
        let res = self.hard_stop(cfg, &bc, Some(&charger)).await?;
        if !ok(&res) {
            self.halt_error(acc, to_js_string(Some(&err_text(&res, "wallbox write failed"))), true);
            return Ok(());
        }
        stopped.push(format!("{}:{}", bc.charger, ns(bc.loadpoint)));
        Ok(())
    }

    /// `last_sent` nach Not-Halt: bei vorhandenem Eintrag nur den Schlüssel leeren (Aktion und Strom bleiben stehen),
    /// sonst einen Eintrag mit Aktion „stop“ anlegen; dann protokollieren.
    fn note_emergency_stop(&self, stopped: &[String]) {
        let has_override = self.s().override_.is_some();
        let mut s = self.s();
        if let Some(ls) = s.last_sent.as_mut() {
            set(ls, "key", Value::Null);
        } else {
            let mut parts = stopped[0].splitn(2, ':');
            let ch = parts.next().unwrap_or("").to_string();
            let lp = to_number(Some(&Value::String(parts.next().unwrap_or("").to_string())));
            let lpv = if lp.is_finite() && lp != 0.0 { num(lp) } else { Value::Null };
            s.last_sent =
                Some(obj! {"key" => Value::Null, "charger" => ch, "loadpoint" => lpv, "action" => "stop", "currentA" => Value::Null,
                "override" => has_override, "at" => iso(self.now().trunc() as i64)});
        }
        drop(s);
        self.log("ev_emergency_stop", json!({"targets": stopped}));
    }

    /// Antwort von `neutralize_all` aus dem Ergebnis der Ziele.
    fn emergency_result(&self, acc: &Acc, stopped: &[String]) -> R {
        let mut out = Map::new();
        if !acc.errors.is_empty() {
            let e = acc.errors.join("; ");
            self.set_error(Value::String(e.clone()));
            out = obj! {"ok" => false, "error" => e, "stopped" => stopped.len(), "released" => acc.released.len()};
        } else if !stopped.is_empty() {
            out = obj! {"ok" => true, "stopped" => true};
            if !acc.released.is_empty() {
                set(&mut out, "released", json!(acc.released));
            }
        } else if !acc.released.is_empty() {
            out = obj! {"ok" => true, "released" => acc.released.clone()};
        } else if acc.restored_phases.is_empty() {
            return Ok(json!({"ok": true, "skipped": acc.skipped.first().cloned().unwrap_or_else(|| "not_dvhub_state".into())}));
        } else {
            set(&mut out, "ok", json!(true));
        }
        if !acc.restored_phases.is_empty() {
            set(&mut out, "phasesRestored", json!(acc.restored_phases));
        }
        Ok(Value::Object(out))
    }

    pub(super) async fn set_override(&self, req: &Value) -> Value {
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let norm = normalize_override(req, &bc, self.now());
        if !ok(&norm) {
            return norm;
        }
        let mut next = norm.get("override").and_then(Value::as_object).cloned().unwrap_or_default();
        let blocked = || bc.charger == "victron" && self.victron_blocked(&self.cfg());
        if str_of(g(&next, "kind")) != Some("stop") && blocked() {
            return json!({"ok": false, "error": VICTRON_WALLBOX_BLOCKED_TEXT});
        }
        let _g = self.lock.lock().await;
        let key = tk_bc(&bc);
        let pending = if bc.charger == "evcc" { self.owned(&key) } else { None };
        let has_override = self.s().override_.is_some();
        if !has_override && pending.as_ref().is_some_and(|p| truthy(g(p, "restore"))) {
            let p = pending.unwrap_or_default();
            set(&mut next, "prevMode", g(&p, "restore").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null));
            self.set_owned(&key, Some(spread(&p, obj! {"restore" => Value::Null})));
        } else if !has_override
            && bc.charger == "evcc"
            && let Some(c) = self.get_charger(&cfg, &bc)
            && let Ok(st) = c.status(false).await
        {
            let own = if str_of(g(&next, "kind")) == Some("stop") { "off" } else { "now" };
            if let Some(m) = st.get("raw").and_then(|r| r.get("mode")).and_then(Value::as_str).filter(|m| ok(&st) && *m != own) {
                set(&mut next, "prevMode", json!(m));
            }
        }
        if let Some(cur) = self.s().override_.clone() {
            set(&mut next, "startedAt", or_null(g(&cur, "startedAt")));
            set(&mut next, "seenConnected", g(&cur, "seenConnected").cloned().unwrap_or(Value::Null));
            if let Some(pm) = g(&cur, "prevMode").filter(|v| truthy(Some(v))) {
                set(&mut next, "prevMode", pm.clone());
            }
        }
        self.s().override_ = Some(next.clone());
        self.set_deferred(&key, false);
        self.persist_override();
        self.log(
            "ev_override_start",
            json!({"kind": or_null(g(&next, "kind")), "powerW": or_null(g(&next, "powerW")), "requestedW": or_null(g(&next, "requestedW")), "until": or_null(g(&next, "until"))}),
        );
        let result = self.run_tick(true).await;
        drop(_g);
        if result == preempted_v() {
            self.spawn_force_tick();
        }
        let ov = self.s().override_.clone().map_or(Value::Null, Value::Object);
        if blocked() && result.get("ok") != Some(&Value::Bool(true)) {
            return json!({"ok": true, "error": VICTRON_WALLBOX_UNTOUCHED_TEXT, "override": ov, "result": {"ok": false, "error": VICTRON_WALLBOX_UNTOUCHED_TEXT, "override": true}});
        }
        json!({"ok": true, "override": ov, "result": result})
    }

    pub(super) fn spawn_force_tick(&self) {
        if let Some(me) = self.me.upgrade()
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            h.spawn(async move {
                me.tick(true).await;
            });
        }
    }

    pub(super) async fn clear_override(&self) -> Value {
        let _g = self.lock.lock().await;
        let Some(cur) = self.s().override_.clone() else { return json!({"ok": true, "override": null, "result": null, "error": null}) };
        if self.paused() && str_of(g(&cur, "kind")) == Some("stop") {
            return json!({"ok": false, "error": "emergency_stop_active", "override": cur});
        }
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let ended = match self.end_override("cleared", &cfg, &bc).await {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": e}),
        };
        let result = self.run_tick(true).await;
        drop(_g);
        if result == preempted_v() {
            self.spawn_force_tick();
        }
        let mut error = Value::Null;
        if ended.get("ok") == Some(&Value::Bool(false)) {
            error = err_text(&ended, "Wallbox hat nicht geantwortet");
        } else if result.get("ok") == Some(&Value::Bool(false)) && !truthy(result.get("skipped")) {
            error = or_null(result.get("error"));
        }
        json!({"ok": true, "override": null, "result": result, "error": error})
    }

    pub(super) fn grid_cap_bound_w(&self) -> Option<f64> {
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let charger = self.get_charger(&cfg, &bc);
        let Some(charger) = charger.filter(Wrapped::is_configured) else {
            return if bc.charger != "evcc" && direct_wallbox_configured(&cfg) { None } else { Some(0.0) };
        };
        let key = tk_bc(&bc);
        let ident = charger.ident.clone();
        let mut ph = if bc.phases == 1.0 { 1.0 } else { 3.0 };
        if bc.charger == "evcc" {
            let lp = self.find_loadpoint(bc.loadpoint);
            let one = to_number(lp.as_ref().and_then(|l| l.get("phasesConfigured"))) == 1.0 || (lp.is_none() && bc.phases == 1.0);
            ph = if !self.phases_up_pending(&key, &ident) && one { 1.0 } else { 3.0 };
            let s = self.s();
            if s.box_max.get(&format!("{key}:off")).is_some_and(|o| o.identity == ident && o.amps == Some(0.0)) {
                return Some(0.0);
            }
        }
        let s = self.s();
        let p = s.box_max.get(&key).filter(|p| p.identity == ident)?;
        let a = if p.amps.is_none() { p.up_to } else { p.req_a.or(p.amps) }?;
        a.is_finite().then_some(a * bc.voltage_v * ph)
    }

    /// Leistungssicht für das gemeinsame Budget ([`CarPower`]).
    pub(super) fn car_power(&self) -> CarPower {
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let bound_w = self.grid_cap_bound_w();
        let (measured, max_w) = if bc.charger == "evcc" {
            let lps = self.loadpoints();
            let lp = lps.iter().find(|l| to_number(l.get("id")) == bc.loadpoint);
            if lp.is_none() && !lps.is_empty() {
                // evcc kennt den Ladepunkt nicht: dort lädt nichts.
                return CarPower { bound_w: Some(bound_w.unwrap_or(0.0)), possible_w: bound_w.unwrap_or(0.0), measured_w: 0.0 };
            }
            let one = lp.map_or(bc.phases == 1.0, |l| to_number(l.get("phasesConfigured")) == 1.0);
            let lp_a = Some(to_number(lp.and_then(|l| l.get("maxCurrentA")))).filter(|a| a.is_finite()).unwrap_or(0.0);
            let max_a = lp_a.max(bc.max_current_a);
            (opt_num(lp.and_then(|l| l.get("chargePowerW"))), max_a * bc.voltage_v * if one { 1.0 } else { 3.0 })
        } else {
            ((self.d.get_direct_state)().0, bc.max_current_a * bc.voltage_v * bc.phases)
        };
        let measured_w = measured.filter(|w| w.is_finite()).unwrap_or(0.0).max(0.0);
        CarPower { bound_w, possible_w: bound_w.unwrap_or(max_w).max(measured_w), measured_w }
    }

    /// Höchst- und Mindestleistung am evcc-Ladepunkt (weitere Autos laden immer über evcc).
    pub(super) fn power_range(&self) -> ExtraCarRange {
        let bc = resolve_evcc_bridge_config(&self.cfg());
        let lp = self.find_loadpoint(bc.loadpoint);
        let one = lp.as_ref().map_or(bc.phases == 1.0, |l| to_number(l.get("phasesConfigured")) == 1.0);
        let lp_a = Some(to_number(lp.as_ref().and_then(|l| l.get("maxCurrentA")))).filter(|a| a.is_finite()).unwrap_or(0.0);
        let w = |a: f64| a * bc.voltage_v * if one { 1.0 } else { 3.0 };
        ExtraCarRange { loadpoint: bc.loadpoint, max_w: w(lp_a.max(bc.max_current_a)), start_w: w(bc.min_current_a) }
    }

    /// Leistung, die das Auto gerade laden will, so weit `budget_w` reicht (0 = nichts oder unter der Mindestleistung).
    pub(super) fn demand_w(&self, budget_w: f64) -> f64 {
        if self.paused() {
            return 0.0;
        }
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let one_phase =
            bc.phases == 1.0 || (bc.charger == "evcc" && self.phases_hands_off(&tk_bc(&bc)) && self.customer_phases(&bc) == 1.0);
        let pbc = BridgeConfig { phases: if one_phase { 1.0 } else { bc.phases }, ..bc.clone() };
        let (ov, slot, hold) = {
            let s = self.s();
            (s.override_.clone(), slot_at(&s.last_plan, (self.d.now)()).cloned(), s.max_hold.is_some())
        };
        let mut budget = budget_w;
        let amps = if let Some(o) = ov.filter(|_| self.pro()) {
            if str_of(g(&o, "kind")) == Some("stop") {
                return 0.0;
            }
            power_to_current_a(to_number(g(&o, "powerW")), &pbc)
        } else if bc.enabled && self.pro() {
            let Some(sl) = slot.filter(|s| !hold && str_of(s.get("action")) == Some("charge")) else { return 0.0 };
            if let Some(l) = opt_num(sl.get("planLimitW")) {
                budget = budget.min(l);
            }
            power_to_current_a(to_number(sl.get("chargePowerW")), &pbc)
        } else {
            // Nicht von DVhub gesteuert: evcc bzw. die Box lädt nach eigenem Modus.
            let wants = if bc.charger == "evcc" {
                let lp = self.find_loadpoint(bc.loadpoint);
                let mode = lp.as_ref().and_then(|l| str_of(l.get("mode"))).unwrap_or("").to_string();
                let held = self.owned(&tk_bc(&bc)).is_some_and(|e| truthy(g(&e, "restore")));
                lp.is_some_and(|l| l.get("connected") != Some(&Value::Bool(false))) && !mode.is_empty() && (mode != "off" || held)
            } else {
                direct_wallbox_configured(&cfg) && (self.d.get_direct_state)().1 != Some(false)
            };
            if !wants {
                return 0.0;
            }
            bc.max_current_a
        };
        let (charge, a, _) = grid_cap_amps(amps, &pbc, Some(budget));
        let w = a * pbc.voltage_v * pbc.phases;
        if charge && w.is_finite() { w } else { 0.0 }
    }

    /// Weiteres Auto entfällt: von DVhub umgeschaltete Phasen zurückgeben. Unter einer Leistungsgrenze wartet das.
    pub(super) async fn return_phases(&self) {
        let _g = self.lock.lock().await;
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        if self.paused() || !self.limits_known() || self.loadpoint_cap_w(bc.loadpoint, &bc).is_some() {
            return;
        }
        if let Err(e) = self.restore_phases(&cfg, &bc, "car_removed").await {
            self.warn("ev_phases_restore_error", json!({"loadpoint": num(bc.loadpoint), "reason": "car_removed", "error": e}));
        }
    }

    pub(super) fn get_status(&self) -> Value {
        let cfg = self.cfg();
        let bc = resolve_evcc_bridge_config(&cfg);
        let t = self.now();
        let blocked = bc.charger == "victron" && self.victron_blocked(&cfg);
        let configured = self.get_charger(&cfg, &bc).is_some_and(|c| c.is_configured());
        let lps = self.loadpoints();
        let rec = self.owned(&tk_bc(&bc));
        let max_limit = (self.d.get_ev_max_stop)();
        let pending = self.pending_restores();
        let s = self.s();
        let current = slot_at(&s.last_plan, t).cloned().map(|c| {
            let mut m = c.as_object().cloned().unwrap_or_default();
            let v = Value::String(iso(to_number(g(&m, "ts")) as i64));
            set(&mut m, "ts", v);
            let v = Value::String(iso(to_number(g(&m, "endTs")) as i64));
            set(&mut m, "endTs", v);
            Value::Object(m)
        });
        let max_stop = max_limit.map(|l| {
            json!({"maxSocPct": l.get("maxSocPct").cloned().unwrap_or(Value::Null), "socPct": or_null(l.get("socPct")),
                "active": s.max_hold.is_some(), "since": s.max_hold.as_ref().and_then(|h| nn(h.get("since"))).cloned().unwrap_or(Value::Null)})
        });
        let ovl = override_limits(&bc);
        let ov = s.override_.as_ref().map(|o| {
            let mut m = o.clone();
            if let Some(l) = ovl.as_object() {
                for (k, v) in l {
                    m.insert(k.clone(), v.clone());
                }
            }
            Value::Object(m)
        });
        let first = pending.first();
        let last_error = if blocked {
            Value::String(VICTRON_WALLBOX_UNTOUCHED_TEXT.into())
        } else if truthy(Some(&s.last_error)) {
            s.last_error.clone()
        } else if let Some(p) = first {
            let r = g(p, "restore").cloned().unwrap_or(Value::Null);
            let why =
                if str_of(r.get("reason")) == Some("paused") { "der Not-Halt aufgehoben ist" } else { "keine Leistungsgrenze mehr gilt" };
            Value::String(format!(
                "evcc stand vor „Sofort laden“ auf „{}“ — DVhub stellt es zurück, sobald {why}.",
                to_js_string(r.get("mode"))
            ))
        } else {
            Value::Null
        };
        let restore_hint = first.map_or(Value::Null, |p| {
            let mut m = g(p, "restore").and_then(Value::as_object).cloned().unwrap_or_default();
            set(&mut m, "loadpoint", or_null(g(p, "loadpoint")));
            Value::Object(m)
        });
        let plan: Vec<Value> = s
            .last_plan
            .iter()
            .filter(|sl| to_number(sl.get("endTs")) > t && to_number(sl.get("ts")) < t + 24.0 * 3_600_000.0)
            .map(|sl| {
                let mut m = sl.as_object().cloned().unwrap_or_default();
                let v = Value::String(iso(to_number(g(&m, "ts")) as i64));
                set(&mut m, "ts", v);
                let v = Value::String(iso(to_number(g(&m, "endTs")) as i64));
                set(&mut m, "endTs", v);
                Value::Object(m)
            })
            .collect();
        json!({
            "enabled": bc.enabled,
            "charger": bc.charger,
            "chargerBlocked": blocked,
            "chargerConfigured": configured,
            "evccUrlSet": truthy(cfg.get("evcc").and_then(|e| e.get("url"))),
            "loadpoint": num(bc.loadpoint),
            "phases": num(bc.phases),
            "minCurrentA": num(bc.min_current_a),
            "maxCurrentA": num(math_round(bc.max_current_a * 10.0) / 10.0),
            "stopMode": bc.stop_mode,
            "onePhaseCharging": one_phase_charging_available(&cfg, &lps),
            "phasesByCustomer": or_null(rec.as_ref().and_then(|e| g(e, "phasesForeign"))),
            "phasesRestoreTo": or_null(rec.as_ref().and_then(|e| g(e, "phasesPrev"))),
            "maxStop": max_stop.unwrap_or(Value::Null),
            "solutionGeneratedAt": s.last_generated_at,
            "override": ov.unwrap_or(Value::Null),
            "overrideLimits": ovl,
            "current": current.unwrap_or(Value::Null),
            "lastSent": s.last_sent.clone().map_or(Value::Null, Value::Object),
            "lastError": last_error,
            "restoreHint": restore_hint,
            "lastTickAt": if s.last_tick_at != 0.0 { Value::String(iso(s.last_tick_at.trunc() as i64)) } else { Value::Null },
            "plan": plan,
        })
    }
}
