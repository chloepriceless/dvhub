//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    pub(super) fn peer<'a>(i: &'a mut Inner, ski: &str) -> &'a mut Map<String, Value> {
        let e =
            i.ui.peers
                .entry(ski.to_owned())
                .or_insert_with(|| json!({"connected": false, "shipId": null, "lastSeen": null, "waitingTrust": false}));
        e.as_object_mut().expect("Objekt")
    }

    pub(super) fn device<'a>(i: &'a mut Inner, ski: &str) -> &'a mut Map<String, Value> {
        let e = i.ui.devices.entry(ski.to_owned()).or_insert_with(|| {
            json!({"entities": {}, "powerW": null, "powerAt": null, "nominalW": null, "limit": null, "failsafe": null,
                   "ohpcf": null, "measurements": {}, "ev": null})
        });
        e.as_object_mut().expect("Objekt")
    }

    /// Ereignis des Hilfsprozesses (Node `handleEvent`). `Err` = Node hätte eine Ausnahme geworfen.
    pub fn handle_event(&self, ev: &Value) -> Result<(), String> {
        let kind = ev.get("ev").and_then(Value::as_str).unwrap_or_default();
        let ski_v = ev.get("ski");
        let ski = if truthy(ski_v) { Some(to_js_string(ski_v)) } else { None };
        let c = self.cfg_now();
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        let t = self.now();
        match kind {
            "ready" => self.on_ready(ev),
            "fatal" => self.on_fatal(ev),
            "reply" => {
                let id = ev.get("id").and_then(Value::as_u64);
                let p = id.and_then(|id| self.lock().pending.remove(&id));
                if let Some(p) = p {
                    self.env.clear_timeout(p.timer);
                    let _ = p.tx.send(ev.clone());
                }
            }
            "write_result" => self.on_write_result(ev),
            "mdns" => self.on_mdns(ev)?,
            "connected" => self.on_connected(ev, &ski, &c, t)?,
            "disconnected" => self.on_disconnected(ev, &ski, &c, t)?,
            "ship_id" => {
                let Some(s) = &ski else { return Err(null_prop("shipId")) };
                let mut i = self.lock();
                Self::peer(&mut i, s).insert("shipId".into(), truthy_or_null(ev.get("ship_id")));
            }
            "ship_state" => {
                if ev.get("label") == Some(&json!("waiting_trust")) && role(&ski).is_none() {
                    let Some(s) = &ski else { return Err(null_prop("waitingTrust")) };
                    let mut i = self.lock();
                    Self::peer(&mut i, s).insert("waitingTrust".into(), json!(true));
                }
            }
            "grid_write" => self.on_grid_write(ev, &ski, &c),
            "grid_write_expired" => {
                self.env.log(
                    "paragraph14a_write_expired",
                    obj(&[("uc", ev.get("uc").cloned()), ("ski", Some(truthy_or_null(ski_v)))]),
                    Some("warn"),
                );
            }
            "grid_limit" => self.on_grid_limit(ev, &c)?,
            "grid_failsafe_limit" | "grid_failsafe_duration" => {}
            "grid_heartbeat_state" => {
                {
                    let mut i = self.lock();
                    let tn = self.env.now();
                    i.lpc.on_heartbeat(is_true(ev.get("lpc_ok")), tn);
                    i.lpp.on_heartbeat(is_true(ev.get("lpp_ok")), tn);
                }
                self.apply();
            }
            "device_added" | "device_removed" => self.on_device_added_removed(ev, kind, &ski, &c, t)?,
            "device_nominal_max" => {
                if let Some(s) = ski.clone().filter(|_| role(&ski) == Some("device"))
                    && ev.get("uc") == Some(&json!("lpc"))
                {
                    let x = to_number(ev.get("w"));
                    let mut i = self.lock();
                    Self::device(&mut i, &s).insert("nominalW".into(), if x.is_nan() || x == 0.0 { Value::Null } else { num(x) });
                }
            }
            "device_limit" => self.on_device_limit(ev, &ski, &c, t),
            "device_failsafe_limit" | "device_failsafe_duration" => self.on_device_failsafe(ev, kind, &ski, &c, t),
            "device_measurement" => self.on_device_measurement(ev, &ski, &c, t),
            "ohpcf_announce" => self.on_ohpcf_announce(ev),
            "ohpcf_state" => self.on_ohpcf_state(ev, &ski, &c, t),
            "ohpcf_clear" => {
                if let Some(s) = &ski {
                    let mut i = self.lock();
                    if let Some(d) = i.ui.devices.get_mut(s).and_then(Value::as_object_mut) {
                        d.insert("ohpcf".into(), Value::Null);
                    }
                }
            }
            "ev_connected" | "ev_disconnected" | "ev_data" | "ev_measurement" | "ev_soc" | "ev_limits" | "ev_charge_plan" => {
                self.on_ev_event(ev, kind, &ski, &c)
            }
            _ => {}
        }
        Ok(())
    }

    /// Arm `"fatal"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_fatal(&self, ev: &Value) {
        let mut i = self.lock();
        i.ui.status = "error";
        i.ui.error = Some(if ev.get("error") == Some(&json!("port in use")) {
            format!(
                "EEBUS-Port {} ist belegt (anderer EEBUS-Dienst auf diesem Gerät?) — Port in den Einstellungen ändern",
                to_js_string(ev.get("port"))
            )
        } else if truthy(ev.get("error")) {
            to_js_string(ev.get("error"))
        } else {
            "dvhub-eebus konnte nicht starten".into()
        });
        self.log("eebus_fatal", obj(&[("error", ev.get("error").cloned()), ("port", ev.get("port").cloned())]));
    }

    /// Arm `"write_result"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_write_result(&self, ev: &Value) {
        let mut i = self.lock();
        let id = ev.get("id").and_then(Value::as_u64);
        let entity = id.and_then(|id| {
            let pos = i.write_ids.iter().position(|(x, _)| *x == id)?;
            Some(i.write_ids.remove(pos).1)
        });
        let ok = truthy(ev.get("ok"));
        if let Some(e) = &entity
            && let Some(w) = i.device_writes.get_mut(e)
            && w.id.is_some()
            && w.id == id
        {
            w.rejected = !ok;
        }
        if !ok {
            let ski = entity.as_deref().and_then(|e| ski_of_entity(&i, e));
            self.env.log("eebus_device_write_rejected", json!({"id": ev.get("id"), "entity": entity, "ski": ski}), Some("warn"));
        }
    }

    /// Arm `"mdns"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_mdns(&self, ev: &Value) -> Result<(), String> {
        let mut i = self.lock();
        let own = i.ui.ski.clone();
        let list = match ev.get("services") {
            Some(Value::Array(a)) => a.clone(),
            None | Some(Value::Null) => Vec::new(),
            Some(_) => return Err("(ev.services || []).filter is not a function".into()),
        };
        i.ui.discovered = list
            .iter()
            .filter(|s| truthy(Some(s)) && truthy(s.get("ski")) && s.get("ski") != Some(&own))
            .map(|s| {
                let f = |k: &str| truthy_or_null(s.get(k));
                let ty = if truthy(s.get("type")) { to_js_string(s.get("type")) } else { String::new() };
                let model = if truthy(s.get("model")) { to_js_string(s.get("model")) } else { String::new() };
                json!({
                    "ski": to_js_string(s.get("ski")).to_lowercase(), "name": f("name"), "brand": f("brand"),
                    "model": f("model"), "type": f("type"), "host": f("host"), "port": f("port"),
                    "register": s.get("register") == Some(&json!("true")),
                    "suggestedRole": if grid_role_hint(&format!("{ty} {model}")) { "grid" } else { "device" },
                })
            })
            .collect();
        Ok(())
    }

    /// Arm `"connected"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_connected(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig, t: f64) -> Result<(), String> {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        let ski_v = ev.get("ski");
        let Some(s) = &ski else { return Err(null_prop("connected")) };
        let mut i = self.lock();
        let p = Self::peer(&mut i, s);
        p.insert("connected".into(), json!(true));
        p.insert("lastSeen".into(), num(t));
        p.insert("waitingTrust".into(), json!(false));
        drop(i);
        self.log("eebus_connected", json!({"ski": ski_v, "role": role(ski)}));
        Ok(())
    }

    /// Arm `"disconnected"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_disconnected(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig, t: f64) -> Result<(), String> {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        let ski_v = ev.get("ski");
        let Some(s) = &ski else { return Err(null_prop("connected")) };
        let mut i = self.lock();
        let p = Self::peer(&mut i, s);
        p.insert("connected".into(), json!(false));
        p.insert("lastSeen".into(), num(t));
        if let Some(k) = i.lpc_known.get_mut(s)
            && k.lost_at.is_none()
        {
            k.lost_at = Some(t);
        }
        if let Some(d) = i.ui.devices.get_mut(s) {
            forget_connection_values(d);
        }
        drop(i);
        self.log("eebus_disconnected", json!({"ski": ski_v, "role": role(ski)}));
        Ok(())
    }

    /// Arm `"grid_limit"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_grid_limit(&self, ev: &Value, c: &EebusConfig) -> Result<(), String> {
        {
            let mut i = self.lock();
            if let Some(l) = &i.ui.last_write_ski
                && c.role_of(l) != Some("grid")
            {
                return Ok(());
            }
            let tn = self.env.now();
            let w = grid_w(ev.get("uc"), ev.get("w"));
            match ev.get("uc").and_then(Value::as_str) {
                Some("lpc") => {
                    i.lpc.on_limit(Some(&w), ev.get("duration_s"), ev.get("active"), tn);
                }
                Some("lpp") => {
                    i.lpp.on_limit(Some(&w), ev.get("duration_s"), ev.get("active"), tn);
                }
                _ => {}
            }
            self.log(
                "paragraph14a_limit_received",
                obj(&[
                    ("uc", ev.get("uc").cloned()),
                    ("w", ev.get("w").cloned()),
                    ("durationS", ev.get("duration_s").cloned()),
                    ("active", ev.get("active").cloned()),
                ]),
            );
            self.save_grid_state(&mut i);
        }
        self.apply();
        Ok(())
    }

    /// Arm `"device_added" | "device_removed"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_device_added_removed(&self, ev: &Value, kind: &str, ski: &Option<String>, c: &EebusConfig, t: f64) -> Result<(), String> {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        let Some(s) = ski.clone().filter(|_| role(ski) == Some("device")) else { return Ok(()) };
        let added = kind == "device_added";
        let uc = to_js_string(ev.get("uc"));
        {
            let mut i = self.lock();
            let d = Self::device(&mut i, &s);
            let ents = d.get_mut("entities").and_then(Value::as_object_mut).expect("entities");
            if added {
                ents.insert(uc.clone(), or_null(ev.get("entity")));
            } else if ents.get(&uc) == ev.get("entity") {
                ents.shift_remove(&uc);
            }
            if uc == "lpc" {
                if added {
                    let mut k = i.lpc_known.get(&s).cloned().unwrap_or_default();
                    k.entity = ev.get("entity").map(|e| to_js_string(Some(e)));
                    k.lost_at = None;
                    i.lpc_known.set(&s, k);
                } else if let Some(k) = i.lpc_known.get_mut(&s)
                    && k.lost_at.is_none()
                {
                    k.lost_at = Some(t);
                }
            }
        }
        self.apply();
        if added && uc == "lpc" {
            self.resume_device(&s);
        }
        Ok(())
    }

    /// Arm `"device_limit"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_device_limit(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig, t: f64) {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        if let Some(s) = ski.clone().filter(|_| role(ski) == Some("device")) {
            let limit = obj(&[
                ("uc", ev.get("uc").cloned()),
                ("w", ev.get("w").cloned()),
                ("active", ev.get("active").cloned()),
                ("at", Some(num(t))),
            ]);
            let mut i = self.lock();
            let d = Self::device(&mut i, &s);
            d.insert("limit".into(), limit.clone());
            if ev.get("uc") == Some(&json!("lpc")) {
                d.insert("lpcLimit".into(), limit);
            }
        }
    }

    /// Arm `"device_failsafe_limit" | "device_failsafe_duration"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_device_failsafe(&self, ev: &Value, kind: &str, ski: &Option<String>, c: &EebusConfig, t: f64) {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        if let Some(s) = ski.clone().filter(|_| role(ski) == Some("device"))
            && ev.get("uc") == Some(&json!("lpc"))
        {
            let mut i = self.lock();
            let d = Self::device(&mut i, &s);
            let mut fs = d.get("failsafe").and_then(Value::as_object).cloned().unwrap_or_default();
            if kind == "device_failsafe_limit" {
                fs.insert("w".into(), num(to_number(ev.get("w"))));
            } else {
                fs.insert("durationS".into(), num(to_number(ev.get("duration_s"))));
            }
            fs.insert("at".into(), num(t));
            d.insert("failsafe".into(), Value::Object(fs));
        }
    }

    /// Arm `"device_measurement"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_device_measurement(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig, t: f64) {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        if let Some(s) = ski.clone().filter(|_| role(ski) == Some("device")) {
            let mut i = self.lock();
            let d = Self::device(&mut i, &s);
            let name = to_js_string(ev.get("name"));
            if let Some(m) = d.get_mut("measurements").and_then(Value::as_object_mut) {
                match ev.get("value") {
                    Some(v) => {
                        m.insert(name.clone(), v.clone());
                    }
                    // JS `= undefined`: Schlüssel fällt bei JSON weg
                    None => {
                        m.shift_remove(&name);
                    }
                }
            }
            if name == "power_w" {
                d.insert("powerW".into(), or_null(ev.get("value")));
                d.insert("powerAt".into(), num(t));
            }
        }
    }

    /// Arm `"ohpcf_state"` von `handle_event` (herausgelöst, Inhalt unverändert).
    fn on_ohpcf_state(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig, t: f64) {
        let role = |s: &Option<String>| s.as_deref().and_then(|s| c.role_of(s));
        if let Some(s) = ski.clone().filter(|_| role(ski) == Some("device")) {
            let mut i = self.lock();
            let d = Self::device(&mut i, &s);
            let mut o = d.get("ohpcf").and_then(Value::as_object).cloned().unwrap_or_default();
            match ev.get("state") {
                Some(v) => {
                    o.insert("state".into(), v.clone());
                }
                None => {
                    o.shift_remove("state");
                }
            }
            o.insert("startInS".into(), or_null(ev.get("start_in_s")));
            o.insert("at".into(), num(t));
            d.insert("ohpcf".into(), Value::Object(o));
        }
    }

    pub(super) fn on_grid_write(&self, ev: &Value, ski: &Option<String>, c: &EebusConfig) {
        let approved = truthy(ev.get("approved"));
        {
            let mut i = self.lock();
            i.ui.last_write_ski = ski.clone();
        }
        self.env.log(
            if approved { "paragraph14a_write" } else { "paragraph14a_write_denied" },
            obj(&[
                ("uc", ev.get("uc").cloned()),
                ("kind", ev.get("kind").cloned()),
                ("w", Some(or_null(ev.get("w")))),
                ("durationS", Some(or_null(ev.get("duration_s")))),
                ("active", Some(or_null(ev.get("active")))),
                ("ski", Some(truthy_or_null(ev.get("ski")))),
            ]),
            Some(if approved { "info" } else { "warn" }),
        );
        if let Some(s) = ski
            && c.role_of(s) != Some("grid")
        {
            self.log(
                "eebus_grid_write_from_non_grid_peer",
                obj(&[("ski", ev.get("ski").cloned()), ("uc", ev.get("uc").cloned()), ("kind", ev.get("kind").cloned())]),
            );
            return;
        }
        let kind = ev.get("kind").and_then(Value::as_str);
        let uc = ev.get("uc").and_then(Value::as_str);
        if approved && kind == Some("failsafe_limit") {
            {
                let mut i = self.lock();
                let w = grid_w(ev.get("uc"), ev.get("w"));
                match uc {
                    Some("lpc") => i.lpc.on_failsafe_limit(Some(&w)),
                    Some("lpp") => i.lpp.on_failsafe_limit(Some(&w)),
                    _ => {}
                }
                self.save_grid_state(&mut i);
            }
            self.apply();
        } else if approved && kind == Some("failsafe_duration") {
            let mut i = self.lock();
            match uc {
                Some("lpc") => i.lpc.on_failsafe_duration(ev.get("duration_s")),
                Some("lpp") => i.lpp.on_failsafe_duration(ev.get("duration_s")),
                _ => {}
            }
            self.save_grid_state(&mut i);
        }
    }

    pub(super) fn on_ev_event(&self, ev: &Value, kind: &str, ski: &Option<String>, c: &EebusConfig) {
        let Some(s) = ski.clone().filter(|s| c.role_of(s) == Some("device")) else { return };
        let t = self.now();
        let entity = ev.get("entity").filter(|e| truthy(Some(e))).cloned();
        let empty_ev = |entity: Option<&Value>| -> Map<String, Value> {
            json!({"connected": false, "entity": truthy_or_null(entity), "chargeState": null, "soc": null,
                   "phases": null, "phasesA": null, "powerPerPhaseW": null, "powerW": null, "energyWh": null,
                   "vehicle": null, "limits": {}, "plan": null, "at": num(t)})
            .as_object()
            .cloned()
            .unwrap_or_default()
        };
        let mut i = self.lock();
        let d = Self::device(&mut i, &s);
        // evOf
        let cur = d.get("ev").and_then(Value::as_object);
        let reset = match cur {
            None => true,
            Some(e) => entity.is_some() && truthy(e.get("entity")) && e.get("entity") != entity.as_ref() && !truthy(e.get("connected")),
        };
        if reset {
            d.insert("ev".into(), Value::Object(empty_ev(entity.as_ref())));
        }
        let e = d.get_mut("ev").and_then(Value::as_object_mut).expect("ev");
        if let Some(en) = &entity {
            e.insert("entity".into(), en.clone());
        }
        e.insert("at".into(), num(t));
        let assign = |e: &mut Map<String, Value>, src: Map<String, Value>| {
            for (k, v) in src {
                e.insert(k, v);
            }
        };
        match kind {
            "ev_connected" => {
                assign(e, empty_ev(ev.get("entity")));
                e.insert("connected".into(), json!(true));
                e.insert("unplugged".into(), json!(false));
                drop(i);
                self.log("eebus_ev_connected", json!({"ski": ev.get("ski"), "entity": truthy_or_null(ev.get("entity"))}));
            }
            "ev_disconnected" => {
                let en = if truthy(ev.get("entity")) { ev.get("entity").cloned() } else { e.get("entity").cloned() };
                assign(e, empty_ev(en.as_ref()));
                e.insert("unplugged".into(), json!(true));
                drop(i);
                self.log("eebus_ev_disconnected", json!({"ski": ev.get("ski"), "entity": truthy_or_null(ev.get("entity"))}));
            }
            "ev_data" => ev_apply_data(e, ev),
            "ev_measurement" => ev_apply_measurement(e, ev),
            "ev_soc" => {
                e.insert("connected".into(), json!(true));
                e.insert("soc".into(), num_or_null(ev.get("soc")));
            }
            "ev_limits" => ev_apply_limits(e, ev),
            "ev_charge_plan" => ev_apply_charge_plan(e, ev),
            _ => {}
        }
    }

    pub(super) fn on_ohpcf_announce(&self, ev: &Value) {
        let c = self.cfg_now();
        let ski_v = ev.get("ski");
        if !truthy(ski_v) {
            return;
        }
        let ski = to_js_string(ski_v);
        if c.role_of(&ski) != Some("device") {
            return;
        }
        let t = self.now();
        let mode = c.ohpcf_mode;
        let mut i = self.lock();
        Self::device(&mut i, &ski).insert("ohpcf".into(), json!({"state": "announced", "announce": ev, "at": num(t)}));
        if mode == "off" {
            return;
        }
        if self.not_halt() {
            self.note_not_halt_block(&mut i, "ohpcf", json!({"ski": ski_v}));
            if let Some(o) = Self::device(&mut i, &ski).get_mut("ohpcf").and_then(Value::as_object_mut) {
                o.insert("notHalt".into(), json!(true));
            }
            return;
        }
        if self.env.read_only() {
            self.env.note_blocked_write(&format!("eebus ohpcf {ski}"));
            if let Some(o) = Self::device(&mut i, &ski).get_mut("ohpcf").and_then(Value::as_object_mut) {
                o.insert("readOnly".into(), json!(true));
            }
            return;
        }
        let start_in_s = if mode == "immediate" {
            let x = to_number(ev.get("earliest_start_s"));
            if x.is_nan() { 0.0 } else { x }
        } else {
            plan_ohpcf_start(ev, Some(&self.env.epex_data()), t)
        };
        let cmd = obj(&[
            ("cmd", Some(json!("ohpcf"))),
            ("action", Some(json!("schedule"))),
            ("entity", ev.get("entity").cloned()),
            ("start_in_s", Some(num(start_in_s))),
        ]);
        let sent = self.send_in(&mut i, cmd, None);
        drop(i);
        let Some(me) = self.me.upgrade() else { return };
        let ski_v = ski_v.cloned();
        self.spawn_task(async move {
            let res = sent.done().await;
            let ok = is_true(res.get("ok"));
            let t2 = me.now();
            {
                let mut i = me.lock();
                let d = Self::device(&mut i, &ski);
                let mut o = d.get("ohpcf").and_then(Value::as_object).cloned().unwrap_or_default();
                o.insert("plannedStartInS".into(), num(start_in_s));
                o.insert("plannedAt".into(), num(t2));
                o.insert("scheduleOk".into(), json!(ok));
                d.insert("ohpcf".into(), Value::Object(o));
            }
            me.log("eebus_ohpcf_scheduled", json!({"ski": ski_v, "startInS": num(start_in_s), "mode": mode, "ok": ok}));
        });
    }

    // --- Umsetzung -------------------------------------------------------------------------------------------
}

/// Node-Fehlertext, wenn auf ein fehlendes Gerät (`null`) geschrieben wird.
fn null_prop(p: &str) -> String {
    format!("Cannot set properties of null (setting '{p}')")
}

/// Arm `"ev_data"` von `on_ev_event`: Werte ins Auto-Objekt `e` übernehmen (herausgelöst, Inhalt unverändert).
fn ev_apply_data(e: &mut Map<String, Value>, ev: &Value) {
    e.insert("connected".into(), json!(true));
    e.insert("unplugged".into(), json!(false));
    if !ev.get("charge_state").is_none_or(Value::is_null) {
        e.insert("chargeState".into(), ev["charge_state"].clone());
    }
    let mut v = e.get("vehicle").and_then(Value::as_object).cloned().unwrap_or_default();
    let present = |k: &str| !ev.get(k).is_none_or(Value::is_null);
    if present("comm_standard") {
        v.insert("commStandard".into(), ev["comm_standard"].clone());
    }
    if present("asymmetric") {
        v.insert("asymmetric".into(), json!(is_true(ev.get("asymmetric"))));
    }
    if let Some(ids @ Value::Array(_)) = ev.get("ids") {
        v.insert("ids".into(), ids.clone());
    }
    if truthy(ev.get("manufacturer")) {
        v.insert("manufacturer".into(), ev["manufacturer"].clone());
    }
    if present("power_min_w") {
        v.insert("powerMinW".into(), num_or_null(ev.get("power_min_w")));
    }
    if present("power_max_w") {
        v.insert("powerMaxW".into(), num_or_null(ev.get("power_max_w")));
    }
    if present("power_standby_w") {
        v.insert("powerStandbyW".into(), num_or_null(ev.get("power_standby_w")));
    }
    if present("sleep") {
        v.insert("sleep".into(), json!(is_true(ev.get("sleep"))));
    }
    e.insert("vehicle".into(), Value::Object(v));
}

/// Arm `"ev_measurement"` von `on_ev_event`: Werte ins Auto-Objekt `e` übernehmen (herausgelöst, Inhalt unverändert).
fn ev_apply_measurement(e: &mut Map<String, Value>, ev: &Value) {
    e.insert("connected".into(), json!(true));
    e.insert("unplugged".into(), json!(false));
    let present = |k: &str| !ev.get(k).is_none_or(Value::is_null);
    if present("phases") {
        e.insert("phases".into(), num_or_null(ev.get("phases")));
    }
    if truthy(ev.get("current_a")) {
        e.insert("phasesA".into(), num_list(ev.get("current_a")));
    }
    if truthy(ev.get("power_w")) {
        e.insert("powerPerPhaseW".into(), num_list(ev.get("power_w")));
    }
    if present("power_total_w") {
        e.insert("powerW".into(), num_or_null(ev.get("power_total_w")));
    }
    if present("energy_wh") {
        e.insert("energyWh".into(), num_or_null(ev.get("energy_wh")));
    }
}

/// Arm `"ev_limits"` von `on_ev_event`: Werte ins Auto-Objekt `e` übernehmen (herausgelöst, Inhalt unverändert).
fn ev_apply_limits(e: &mut Map<String, Value>, ev: &Value) {
    let uc = ev.get("uc").and_then(Value::as_str);
    if uc != Some("opev") && uc != Some("oscev") {
        return;
    }
    let limits: Vec<Value> = match ev.get("limits") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|l| {
                obj(&[
                    ("phase", l.get("phase").cloned()),
                    ("active", Some(json!(is_true(l.get("active"))))),
                    ("valueA", Some(num_or_null(l.get("value_a")))),
                    ("changeable", Some(json!(is_true(l.get("changeable"))))),
                ])
            })
            .collect(),
        _ => Vec::new(),
    };
    let mut lm = e.get("limits").and_then(Value::as_object).cloned().unwrap_or_default();
    lm.insert(
        uc.unwrap_or_default().to_owned(),
        json!({"minA": num_list(ev.get("min_a")), "maxA": num_list(ev.get("max_a")),
                   "defaultA": num_list(ev.get("default_a")), "limits": limits}),
    );
    e.insert("limits".into(), Value::Object(lm));
}

/// Arm `"ev_charge_plan"` von `on_ev_event`: Werte ins Auto-Objekt `e` übernehmen (herausgelöst, Inhalt unverändert).
fn ev_apply_charge_plan(e: &mut Map<String, Value>, ev: &Value) {
    let demand = ev.get("demand").filter(|d| truthy(Some(d))).map_or(Value::Null, |d| {
        json!({"minWh": num_or_null(d.get("min_wh")), "optWh": num_or_null(d.get("opt_wh")),
                   "maxWh": num_or_null(d.get("max_wh")), "startInS": num_or_null(d.get("start_in_s")),
                   "endInS": num_or_null(d.get("end_in_s"))})
    });
    let slots: Vec<Value> = match ev.get("plan") {
        Some(Value::Array(a)) => a
            .iter()
            .map(|p| {
                json!({"startMs": num_or_null(p.get("start_ms")), "endMs": num_or_null(p.get("end_ms")),
                           "w": num_or_null(p.get("w")), "minW": num_or_null(p.get("min_w")),
                           "maxW": num_or_null(p.get("max_w"))})
            })
            .collect(),
        _ => Vec::new(),
    };
    e.insert("plan".into(), json!({"strategy": truthy_or_null(ev.get("strategy")), "demand": demand, "slots": slots}));
}
