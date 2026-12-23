//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    /// Not-Halt-Eintritt (Node `emergencyStop()`): eigene aktive Grenzen einmal freigeben, dann Herzschlag anhalten.
    pub async fn emergency_stop(&self) -> Value {
        let t = self.now();
        let writes = {
            let mut i = self.lock();
            i.not_halt_logged.clear();
            i.ui.not_halt = json!({"active": true, "since": num(t), "released": 0, "heartbeat": null});
            if i.child.is_none() || i.ui.status != "running" {
                i.ui.not_halt["heartbeat"] = json!("not_running");
                return json!({"ok": true, "skipped": "not_running"});
            }
            let mut writes = Vec::new();
            for entity in i.device_writes.keys() {
                let Some(rec) = i.device_writes.get(&entity).cloned() else { continue };
                if !rec.active {
                    continue;
                }
                let Some(ski) = ski_of_entity(&i, &entity) else { continue };
                if !is_true(get(i.ui.peers.get(&ski), "connected")) || i.lpc_known.get(&ski).is_some_and(|k| k.lost_at.is_some()) {
                    continue;
                }
                if rec.owner == "ems" {
                    continue;
                }
                let ems = i.ems_limits.get(&ski).copied();
                if let Some(e) = ems
                    && rec.w == Some(e)
                {
                    continue;
                }
                let sent = match ems {
                    Some(e) => self.write_device_limit(
                        &mut i,
                        &entity,
                        WriteOpts { w: Some(e), duration_s: 0.0, active: true, owner: "ems", expires_at: None },
                    ),
                    None => self.write_device_limit(&mut i, &entity, WriteOpts::free()),
                };
                writes.push((ski, sent));
            }
            writes
        };
        let (released, errors) = Self::halt_replies(writes).await;
        {
            let mut i = self.lock();
            i.device_limit_cache.clear();
            i.ui.not_halt["released"] = json!(released.len());
        }
        if !released.is_empty() {
            self.log("eebus_emergency_stop_released", json!({"devices": released}));
        }
        let hb = self.stop_device_heartbeat().await;
        self.lock().ui.not_halt["heartbeat"] = json!(hb);
        if !errors.is_empty() {
            return json!({"ok": false, "error": errors.join("; "), "released": released.len()});
        }
        json!({"ok": true, "released": released.len(), "heartbeat": hb})
    }

    /// Eigene §14a-Vorgaben, die beim Not-Halt nicht freigegeben werden konnten, weil das Gerät getrennt ist oder der Dienst nicht läuft.
    pub fn halt_unreached(&self) -> Option<String> {
        let t = self.now();
        let i = self.lock();
        let why = match i.ui.status {
            "running" if i.child.is_some() => "nicht zurückgesetzt, Gerät getrennt",
            "disabled" | "stopped" => "EEBUS läuft nicht, noch nicht zurückgesetzt",
            _ => "EEBUS startet neu, noch nicht zurückgesetzt",
        };
        let running = i.child.is_some() && i.ui.status == "running";
        let open = |e: &String| if running { Self::unreached(&i, e, t) } else { Self::still_ours(&i, e, t) };
        let lost: Vec<String> = i.device_writes.keys().iter().filter_map(open).map(|s| format!("{s}: {why}")).collect();
        (!lost.is_empty()).then(|| lost.join("; "))
    }

    /// Gerät zu einer noch geltenden eigenen Vorgabe, wenn es gerade nicht erreichbar ist.
    fn unreached(i: &Inner, entity: &str, t: f64) -> Option<String> {
        let ski = Self::still_ours(i, entity, t)?;
        let there = is_true(get(i.ui.peers.get(&ski), "connected")) && i.lpc_known.get(&ski).is_some_and(|k| k.lost_at.is_none());
        (!there).then_some(ski)
    }

    fn still_ours(i: &Inner, entity: &str, t: f64) -> Option<String> {
        let rec = i.device_writes.get(entity)?;
        let ski = ski_of_entity(i, entity)?;
        let expired = rec.until.is_some_and(|u| u != 0.0 && u <= t);
        let ems = rec.owner == "ems" || i.ems_limits.get(&ski).is_some_and(|e| rec.w == Some(*e));
        (rec.active && !expired && !ems).then_some(ski)
    }

    /// Wiederholung (Kern `halt_retry`): Freigaben, die das Gerät nicht angenommen hat oder die es getrennt nicht bekam, noch einmal –
    /// nur sie.
    pub async fn emergency_stop_retry(&self) -> Value {
        let t = self.now();
        let writes = {
            let mut i = self.lock();
            if i.child.is_none() || i.ui.status != "running" {
                // Geltende Vorgaben meldet [`Self::halt_unreached`]; hier zählt nur, was das Gerät schon abgelehnt hat.
                let refused = i.device_writes.keys().iter().any(|e| i.device_writes.get(e).is_some_and(|r| r.reply_ok == Some(false)));
                return if refused {
                    json!({"ok": false, "error": "EEBUS-Dienst läuft nicht"})
                } else {
                    json!({"ok": true, "skipped": "not_running"})
                };
            }
            let mut writes = Vec::new();
            for entity in i.device_writes.keys() {
                let missed = Self::still_ours(&i, &entity, t).is_some();
                let Some(rec) = i.device_writes.get(&entity).cloned().filter(|r| missed || r.reply_ok == Some(false)) else { continue };
                let Some(ski) = ski_of_entity(&i, &entity) else { continue };
                if Self::unreached(&i, &entity, t).is_some() {
                    continue;
                }
                // Wie im ersten Durchgang: Die Grenze der Wallbox-Steuerung bleibt, nur der §14a-Anteil fällt weg.
                let opts = match i.ems_limits.get(&ski).copied().or(rec.w.filter(|_| rec.active && rec.owner == "ems")) {
                    Some(w) => WriteOpts { w: Some(w), duration_s: 0.0, active: true, owner: "ems", expires_at: None },
                    None => WriteOpts::free(),
                };
                let sent = self.write_device_limit(&mut i, &entity, opts);
                writes.push((ski, sent));
            }
            writes
        };
        if writes.is_empty() {
            return json!({"ok": true, "skipped": "nothing_open"});
        }
        let (released, errors) = Self::halt_replies(writes).await;
        if !released.is_empty() {
            self.log("eebus_emergency_stop_released", json!({"devices": released}));
        }
        if errors.is_empty() {
            json!({"ok": true, "released": released.len()})
        } else {
            json!({"ok": false, "error": errors.join("; "), "released": released.len()})
        }
    }

    async fn halt_replies(writes: Vec<(String, Sent)>) -> (Vec<String>, Vec<String>) {
        let (mut released, mut errors) = (Vec::new(), Vec::new());
        for (ski, s) in writes {
            let r = s.done().await;
            if is_true(r.get("ok")) {
                released.push(ski);
            } else {
                let e = if truthy(r.get("error")) { to_js_string(r.get("error")) } else { "write failed".into() };
                errors.push(format!("{ski}: {e}"));
            }
        }
        (released, errors)
    }

    pub(super) async fn stop_device_heartbeat(&self) -> &'static str {
        let sent = self.send_in(&mut self.lock(), json!({"cmd": "device_heartbeat", "on": false}), None);
        let r = sent.done().await;
        if is_true(r.get("ok")) {
            self.env.log("eebus_device_heartbeat_stopped", json!({}), Some("warn"));
            return "stopped";
        }
        let mut i = self.lock();
        if r.get("error") == Some(&json!("unknown command")) && i.child.is_some() {
            self.env.log("eebus_device_heartbeat_restart", json!({"reason": "device_heartbeat unsupported"}), Some("warn"));
            self.save_grid_state(&mut i);
            if let Some(ch) = i.child.as_mut() {
                ch.kill("SIGTERM");
            }
            return "restarted";
        }
        let err = if truthy(r.get("error")) { or_null(r.get("error")) } else { json!("unknown") };
        self.env.log("eebus_device_heartbeat_stop_failed", json!({"error": err}), Some("error"));
        if i.child.is_some() {
            self.save_grid_state(&mut i);
            if let Some(ch) = i.child.as_mut() {
                ch.kill("SIGTERM");
            }
            return "restarted";
        }
        "failed"
    }

    /// Not-Halt aufgehoben: sauber wieder anlaufen (Node `resumeAfterEmergencyStop()`).
    pub fn resume_after_emergency_stop(&self) -> Value {
        let skis = {
            let mut i = self.lock();
            i.not_halt_logged.clear();
            i.ui.not_halt = not_halt_idle();
            i.device_limit_cache.clear();
            if i.ui.status != "running" {
                return json!({"ok": true, "skipped": "not_running"});
            }
            i.lpc_known.keys()
        };
        let mut n = 0;
        for ski in skis {
            let go = {
                let i = self.lock();
                i.lpc_known.get(&ski).is_some_and(|k| k.lost_at.is_none()) && is_true(get(i.ui.peers.get(&ski), "connected"))
            };
            if !go {
                continue;
            }
            self.resume_device(&ski);
            n += 1;
        }
        if n == 0 && !self.env.p14a_update() {
            let c = self.cfg_now();
            let mut i = self.lock();
            let (s, u, b) = (i.last_shares.clone(), i.last_shares_until, i.last_shares_until_by_id.clone());
            self.apply_consumption_shares_in(&mut i, &c, &s, u, &b);
        }
        self.log("eebus_emergency_stop_resumed", json!({"devices": n}));
        json!({"ok": true, "devices": n})
    }

    pub(super) fn set_production_block(&self, i: &mut Inner, on: bool, previous_limit_w: Option<f64>) {
        let before = if i.ui.production_block { previous_limit_w } else { None };
        i.ui.production_block = on;
        self.env.ctrl_set("eebusProductionBlock", json!(on));
        let after = if on { i.ui.production_limit_w } else { None };
        if before != after {
            self.save_grid_state(i);
        }
    }

    /// Grenzen der Netzseite umsetzen (Node `apply()`).
    pub(super) fn apply(&self) {
        let (update, lpp) = {
            let mut i = self.lock();
            let t = self.env.now();
            i.lpc.evaluate(t);
            i.lpp.evaluate(t);
            let lpc = i.lpc.effective(t);
            let lpp = i.lpp.effective(t);
            i.ui.grid_lpc = i.lpc.snapshot(t);
            i.ui.grid_lpp = i.lpp.snapshot(t);
            let consumption_w = lpc.get("limitW").and_then(finite_raw);
            if consumption_w != i.ui.consumption_limit_w {
                let released = consumption_w.is_none();
                let until = lpc.get("until").filter(|u| truthy(Some(u))).map_or(Value::Null, |u| iso(to_number(Some(u))));
                self.log(
                    if released { "paragraph14a_consumption_released" } else { "paragraph14a_consumption_limited" },
                    json!({"limitW": opt_num(consumption_w), "state": lpc["state"], "until": until}),
                );
                self.env.telemetry_control_event(json!({
                    "eventType": if released { "p14a_consumption_released" } else { "p14a_consumption_limited" },
                    "target": "eebus_lpc", "valueNum": opt_num(consumption_w), "reason": lpc["reason"],
                    "source": "netzbetreiber",
                }));
            }
            i.ui.consumption_limit_w = consumption_w;
            self.env.ctrl_set("eebusConsumptionLimitW", opt_num(consumption_w));
            self.env.ctrl_set("eebusConsumptionLimitUntil", if consumption_w.is_none() { Value::Null } else { or_null(lpc.get("until")) });
            let update = consumption_w != i.prev_consumption_w;
            i.prev_consumption_w = consumption_w;
            (update, lpp)
        };
        if update {
            self.env.p14a_update();
        }
        self.apply_production_limit(&lpp);
    }

    pub(super) fn apply_production_limit(&self, lpp: &Value) {
        let c = self.cfg_now();
        let mut i = self.lock();
        let production_w = lpp.get("limitW").and_then(finite_raw);
        let nominal =
            if c.grid.production_nominal_max_w != 0.0 { c.grid.production_nominal_max_w } else { self.default_production_nominal() };
        let too_large = production_w.is_some_and(|p| p < nominal);
        if production_w == i.ui.production_limit_w {
            let own_failsafe =
                lpp["state"] == json!("failsafe") && !truthy(i.ui.grid_lpp.get("failsafeWFromEg")) && !i.lpp_failsafe_from_config;
            if too_large && i.only_block_protects && !own_failsafe && !i.ui.production_block {
                let prev = i.ui.production_limit_w;
                self.set_production_block(&mut i, true, prev);
                self.log("eebus_production_block_tightened", json!({"limitW": opt_num(production_w)}));
            }
            return;
        }
        let previous = i.ui.production_limit_w;
        let block_needed = too_large || (production_w.is_some() && production_w == i.restored_block_limit_w);
        i.ui.production_limit_w = production_w;
        i.production_write += 1;
        let write = i.production_write;
        self.log(
            if production_w.is_none() { "eebus_production_released" } else { "eebus_production_limited" },
            json!({"limitW": opt_num(production_w), "state": lpp["state"]}),
        );
        let cfg = self.env.cfg();
        let writable = is_true(get(get(get(Some(&cfg), "controlWrite"), "dvFeedInLimitW"), "enabled"));
        i.only_block_protects = !(writable && self.env.has_feed_in_limit());
        let obp = i.only_block_protects;
        self.set_production_block(&mut i, obp && block_needed, previous);
        if obp {
            return;
        }
        let fut = self.env.feed_in_limit_set("eebus_lpp", production_w);
        drop(i);
        let Some(me) = self.me.upgrade() else { return };
        self.spawn_task(async move {
            if let Err(e) = fut.await {
                me.log("eebus_production_limit_error", json!({"error": e}));
                let mut i = me.lock();
                if write == i.production_write {
                    i.only_block_protects = true;
                }
                if block_needed && i.ui.production_limit_w == production_w {
                    let prev = i.ui.production_limit_w;
                    me.set_production_block(&mut i, true, prev);
                }
            }
        });
    }

    /// **Nie unter der eigenen Sperre rufen:** §14a fragt für die Mindestleistung die EEBUS-Geräte ab.
    pub(super) fn auto_failsafe_consumption_w(&self) -> f64 {
        auto_failsafe_consumption_w(self.env.as_ref())
    }

    pub(super) fn sync_auto_failsafe(&self, c: &EebusConfig) {
        {
            let mut i = self.lock();
            if i.ui.status != "running" || c.grid.failsafe_consumption_w != 0.0 {
                return;
            }
            let t = self.now();
            if t - i.last_failsafe_sync_at < FAILSAFE_SYNC_MS {
                return;
            }
            i.last_failsafe_sync_at = t;
        }
        let auto_w = self.auto_failsafe_consumption_w();
        let i = &mut *self.lock();
        if !i.lpc.set_default_failsafe_w(Some(&num(auto_w))) {
            return;
        }
        let snap = i.lpc.snapshot(self.env.now());
        let _ = self.send_in(
            i,
            json!({"cmd": "grid_config", "uc": "lpc", "failsafe_w": snap["failsafeW"], "failsafe_duration_s": snap["failsafeDurationS"]}),
            None,
        );
        self.log("eebus_failsafe_default_updated", json!({"failsafeW": snap["failsafeW"]}));
    }

    pub(super) fn states(&self) -> String {
        let mut i = self.lock();
        let t = self.env.now();
        let a = i.lpc.effective(t)["state"].as_str().unwrap_or_default().to_owned();
        let b = i.lpp.effective(t)["state"].as_str().unwrap_or_default().to_owned();
        format!("{a}/{b}")
    }
}
