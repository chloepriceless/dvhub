//! Teil der EOS-evcc-Brücke (aus `bridge.rs` verschoben, Inhalt unverändert).

use super::*;

impl Inner {
    pub(super) fn observe_phases(&self, cfg: &Value, bc: &BridgeConfig) {
        if bc.charger != "evcc" {
            return;
        }
        let key = tk_bc(bc);
        let e = self.owned(&key);
        let lp = self.find_loadpoint(bc.loadpoint);
        let (Some(e), Some(lp)) = (e, lp) else {
            self.s().pending_phase.remove(&key);
            return;
        };
        if g(&e, "identity").is_some_and(|i| truthy(Some(i)) && i.as_str() != Some(wallbox_identity(cfg, "evcc").as_str())) {
            self.s().pending_phase.remove(&key);
            return;
        }
        if lp.get("connected") == Some(&Value::Bool(false)) {
            self.s().pending_phase.remove(&key);
            if truthy(g(&e, "phasesForeign")) {
                self.set_owned(&key, Some(spread(&e, obj! {"phasesForeign" => Value::Null})));
                self.log("ev_phases_returned", json!({"loadpoint": num(bc.loadpoint), "reason": "unplugged"}));
            }
            return;
        }
        if truthy(g(&e, "phasesForeign")) {
            return;
        }
        let ours = opt_num(g(&e, "phases"));
        let pc = lp.get("phasesConfigured");
        let found = to_number(pc);
        let Some(ours) = ours.filter(|_| nn(pc).is_some() && [0.0, 1.0, 3.0].contains(&found)) else {
            self.s().pending_phase.remove(&key);
            return;
        };
        if found == ours
            || opt_num(g(&e, "phasesTried")) == Some(found)
            || (is_true(g(&e, "phasesRestoring")) && opt_num(g(&e, "phasesPrev")) == Some(found))
        {
            self.s().pending_phase.remove(&key);
            return;
        }
        let sent_at = str_of(g(&e, "phasesAt")).and_then(date_parse).map(|x| x as f64);
        let t = self.now();
        if sent_at.is_some_and(|s| t - s < EV_PHASE_SETTLE_MS) {
            return;
        }
        let polled = self.polled_at();
        if let (Some(p), Some(s)) = (polled, sent_at)
            && p <= s
        {
            return;
        }
        let p = self.s().pending_phase.get(&key).cloned();
        let Some(p) = p.filter(|p| p.found == found) else {
            self.s().pending_phase.insert(key, PendingPhase { found, polled_at: polled, at: t });
            return;
        };
        let second = match (polled, p.polled_at) {
            (Some(a), Some(b)) => a > b,
            _ => t - p.at >= EV_PHASE_CONFIRM_MS,
        };
        if !second {
            return;
        }
        self.s().pending_phase.remove(&key);
        let mut next = spread(&e, phases_cleared());
        set(&mut next, "phasesForeign", json!({"found": num(found), "expected": num(ours), "since": iso(t.trunc() as i64)}));
        self.set_owned(&key, Some(next));
        self.log("ev_phases_changed_externally", json!({"loadpoint": num(bc.loadpoint), "found": num(found), "expected": num(ours)}));
    }

    pub(super) fn phase_restore_state(e: &Obj, found: Option<f64>) -> &'static str {
        let Some(f) = found else { return "wait" };
        if opt_num(g(e, "phasesPrev")) == Some(f) {
            return "done";
        }
        if opt_num(g(e, "phases")) == Some(f) || opt_num(g(e, "phasesTried")) == Some(f) {
            return "restore";
        }
        "foreign"
    }

    pub(super) async fn write_phases_back(&self, cfg: &Value, bc: &BridgeConfig, key: &str, e: &Obj, reason: &str) -> R {
        let Some(raw) = (self.d.get_charger)(cfg, bc).filter(|r| r.caps().set_phases) else { return Ok(Value::Null) };
        self.set_owned(key, Some(spread(e, obj! {"phasesRestoring" => true, "phasesAt" => self.iso_now()})));
        let prev = to_number(g(e, "phasesPrev"));
        let r = match raw.set_phases(prev).await {
            Ok(r) => r,
            Err(err) => json!({"ok": false, "error": err}),
        };
        let cur = self.owned(key);
        if ok(&r) {
            let at = self.iso_now();
            if let Some(cur) = cur {
                let mut next = spread(&cur, phases_cleared());
                set(&mut next, "phasesAt", Value::String(at.clone()));
                set(&mut next, "phasesRestored", json!({"to": num(prev), "at": at}));
                self.set_owned(key, Some(next));
            }
            self.log("ev_phases_restored", json!({"loadpoint": num(bc.loadpoint), "phases": num(prev), "reason": reason}));
        } else {
            self.warn(
                "ev_phases_restore_error",
                json!({"loadpoint": num(bc.loadpoint), "phases": num(prev), "reason": reason, "error": err_text(&r, "phases failed")}),
            );
        }
        Ok(r)
    }

    pub(super) async fn restore_phases(&self, cfg: &Value, bc: &BridgeConfig, reason: &str) -> Result<Value, String> {
        if bc.charger != "evcc" {
            return Ok(Value::Null);
        }
        let key = tk_bc(bc);
        let Some(e) = self.owned(&key) else { return Ok(Value::Null) };
        if nn(g(&e, "phasesPrev")).is_none() || truthy(g(&e, "phasesForeign")) || self.s().pending_phase.contains_key(&key) {
            return Ok(Value::Null);
        }
        if g(&e, "identity").is_some_and(|i| truthy(Some(i)) && i.as_str() != Some(wallbox_identity(cfg, "evcc").as_str())) {
            return Ok(Value::Null);
        }
        let sent_at = str_of(g(&e, "phasesAt")).and_then(date_parse).map(|x| x as f64);
        if sent_at.is_some_and(|s| self.now() - s < EV_PHASE_SETTLE_MS) {
            return Ok(Value::Null);
        }
        if let (Some(p), Some(s)) = (self.polled_at(), sent_at)
            && p <= s
        {
            return Ok(Value::Null);
        }
        let found = configured_phases_of(self.find_loadpoint(bc.loadpoint).as_ref().and_then(|l| l.get("phasesConfigured")));
        let state = Self::phase_restore_state(&e, found);
        if state == "done" {
            self.set_owned(&key, Some(spread(&e, phases_cleared())));
            return Ok(json!({"ok": true, "already": true}));
        }
        if state != "restore" || self.paused() {
            return Ok(Value::Null);
        }
        self.write_phases_back(cfg, bc, &key, &e, reason).await
    }

    pub(super) fn phase_only_record(e: &Obj) -> Option<Obj> {
        if str_of(g(e, "charger")) != Some("evcc") || nn(g(e, "phasesPrev")).is_none() || truthy(g(e, "phasesForeign")) {
            return None;
        }
        let ident = or_null(g(e, "identity"));
        Some(spread(
            &obj! {"charger" => or_null(g(e, "charger")), "loadpoint" => or_null(g(e, "loadpoint")), "identity" => ident.clone(), "cmd" => "limit", "confirmed" => true, "gridCap" => false},
            phase_fields(Some(e), g(e, "identity").unwrap_or(&Value::Null)),
        ))
    }

    pub(super) async fn neutralize_phases(&self, cfg: &Value, bc0: &BridgeConfig, snapshot: &[Obj], acc: &mut Acc) -> Result<(), String> {
        for e in snapshot {
            let key = tk_obj(e);
            let Some(cur) = self.owned(&key) else { continue };
            if truthy(g(&cur, "phasesForeign")) || nn(g(&cur, "phasesPrev")).is_none() {
                continue;
            }
            match str_of(g(&cur, "cmd")) {
                Some("stop") => {}
                Some("charge") => {
                    acc.skipped.push("phases_still_charging".into());
                    continue;
                }
                _ => {
                    acc.skipped.push("phases_not_dvhub_stop".into());
                    continue;
                }
            }
            let elp = to_number(g(e, "loadpoint"));
            let bc = bc0.with_target("evcc", if elp >= 1.0 { elp } else { bc0.loadpoint });
            let raw = (self.d.get_charger)(cfg, &bc);
            let Some(raw) = raw.filter(|r| r.is_configured() && r.caps().status) else {
                acc.skipped.push("phases_not_configured".into());
                continue;
            };
            if g(e, "identity").is_some_and(|i| truthy(Some(i)) && i.as_str() != Some(wallbox_identity(cfg, "evcc").as_str())) {
                continue;
            }
            let st = raw.status(true).await.ok().filter(ok);
            let Some(st) = st else {
                self.halt_open("evcc nicht erreichbar, umgeschaltete Phasen nicht zurückgestellt", true);
                acc.skipped.push("phases_state_unknown".into());
                continue;
            };
            let mode = st.get("raw").and_then(|r| r.get("mode")).cloned().unwrap_or(Value::Null);
            let modes = modes_of(Some(&cur));
            if mode.as_str() == Some("now") || !modes.contains(&mode) {
                acc.skipped.push("phases_manual_charge".into());
                continue;
            }
            let found = configured_phases_of(st.get("raw").and_then(|r| r.get("phasesConfigured")));
            match Self::phase_restore_state(&cur, found) {
                "wait" => {
                    self.halt_open("Phasen in evcc nicht lesbar, umgeschaltete Phasen nicht zurückgestellt", true);
                    acc.skipped.push("phases_state_unknown".into());
                }
                "done" => self.set_owned(&key, Some(spread(&cur, phases_cleared()))),
                "foreign" => {
                    let t = self.now();
                    let expected = nn(g(&cur, "phases")).or(nn(g(&cur, "phasesTried"))).cloned().unwrap_or(Value::Null);
                    let mut next = spread(&cur, phases_cleared());
                    set(
                        &mut next,
                        "phasesForeign",
                        json!({"found": found.map_or(Value::Null, num), "expected": expected, "since": iso(t.trunc() as i64)}),
                    );
                    self.set_owned(&key, Some(next));
                    self.s().pending_phase.remove(&key);
                    self.log(
                        "ev_phases_changed_externally",
                        json!({"loadpoint": num(bc.loadpoint), "found": found.map_or(Value::Null, num), "expected": expected, "reason": "emergency_stop"}),
                    );
                }
                _ => {
                    let r = self.write_phases_back(cfg, &bc, &key, &cur, "emergency_stop").await?;
                    if ok(&r) {
                        acc.restored_phases.push(format!("evcc:{}", ns(bc.loadpoint)));
                    } else {
                        self.halt_error(acc, to_js_string(Some(&err_text(&r, "phases restore failed"))), true);
                    }
                }
            }
        }
        Ok(())
    }
}
