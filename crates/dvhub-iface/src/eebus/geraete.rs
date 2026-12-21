//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    /// Verbundene EEBUS-Geräte mit LPC für die §14a-Aufteilung (Node `consumptionDevices()`).
    pub fn consumption_devices(&self) -> Vec<Value> {
        let c = self.cfg_now();
        let mut i = self.lock();
        self.consumption_devices_in(&mut i, &c)
    }

    pub(super) fn main_wallbox_ski(&self) -> String {
        let cfg = self.env.cfg();
        let wb = get(Some(&cfg), "wallbox");
        if get(wb, "type") == Some(&json!("eebus")) {
            let s = get(get(wb, "eebus"), "ski");
            let raw = if truthy(s) { to_js_string(s) } else { String::new() };
            dvhub_config::js::trim(&raw).to_lowercase()
        } else {
            String::new()
        }
    }

    pub(super) fn consumption_devices_in(&self, i: &mut Inner, c: &EebusConfig) -> Vec<Value> {
        if !c.forward_grid_limit {
            return Vec::new();
        }
        let main = self.main_wallbox_ski();
        let t = self.now();
        let mut list = Vec::new();
        let skis: Vec<String> = i.ui.devices.keys().cloned().collect();
        for ski in skis {
            let d = i.ui.devices[&ski].clone();
            let lpc = d.get("entities").and_then(|e| e.get("lpc"));
            if !truthy(lpc) || !is_true(get(i.ui.peers.get(&ski), "connected")) {
                continue;
            }
            let name = c.trusted_name(&ski);
            let has_ohpcf = truthy(d.get("entities").and_then(|e| e.get("ohpcf")));
            let kind = if has_ohpcf {
                "waermepumpe"
            } else if truthy(d.get("ev")) || ski == main {
                "ladepunkt"
            } else {
                "waermepumpe"
            };
            let min_w = to_number(get(get(d.get("ev"), "vehicle"), "powerMinW"));
            let max_w = if truthy(d.get("nominalW")) { to_number(d.get("nominalW")) } else { c.default_nominal_w };
            if let Some(k) = i.lpc_known.get_mut(&ski) {
                k.last = Some(Last { name: name.clone(), kind: kind.to_owned(), max_w });
            }
            let power = fresh_power_w(&d, t);
            let mut o = Map::new();
            o.insert("id".into(), json!(format!("eebus:{ski}")));
            o.insert("ski".into(), json!(ski));
            o.insert("entity".into(), or_null(lpc));
            o.insert("name".into(), json!(name));
            o.insert("kind".into(), json!(kind));
            o.insert("maxW".into(), num(max_w));
            o.insert("powerW".into(), opt_num(power));
            if kind == "ladepunkt" {
                o.insert("startW".into(), num(if min_w > 0.0 { min_w } else { EV_START_W }));
                let unplugged = is_true(get(d.get("ev"), "unplugged"));
                o.insert("available".into(), json!(!(unplugged && power.is_none_or(|p| p <= 100.0))));
            }
            list.push(Value::Object(o));
        }
        list
    }

    pub(super) fn p14a_controlled(&self, c: &EebusConfig) -> bool {
        let cfg = self.env.cfg();
        c.has_grid_peer() || is_true(get(get(get(Some(&cfg), "paragraph14a"), "relay"), "enabled"))
    }

    /// Geräte mit LPC, die DVhub gesteuert hat und gerade nicht erreicht (Node `lostConsumptionDevices()`).
    pub fn lost_consumption_devices(&self) -> Vec<Value> {
        let c = self.cfg_now();
        if !c.forward_grid_limit {
            return Vec::new();
        }
        let i = self.lock();
        let mut list = Vec::new();
        for (ski, k) in &i.lpc_known.0 {
            let Some(since) = k.lost_at else { continue };
            if !c.trusted.iter().any(|t| &t.ski == ski && t.role == "device") {
                continue;
            }
            let d = i.ui.devices.get(ski);
            let max_w = if truthy(get(d, "nominalW")) {
                to_number(get(d, "nominalW"))
            } else if let Some(m) = k.last.as_ref().map(|l| l.max_w).filter(|m| *m != 0.0 && !m.is_nan()) {
                m
            } else {
                c.default_nominal_w
            };
            // Node `Number(d?.failsafe?.w)`: gespeichertes `null` war NaN.
            let fs = match get(get(d, "failsafe"), "w") {
                Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
                _ => f64::NAN,
            };
            let name = k.last.as_ref().and_then(|l| l.name.clone()).filter(|n| !n.is_empty()).or_else(|| c.trusted_name(ski));
            list.push(json!({
                "id": format!("eebus:{ski}"), "ski": ski, "name": name,
                "kind": k.last.as_ref().map_or("waermepumpe", |l| l.kind.as_str()),
                "maxW": num(max_w), "failsafeW": if fs.is_finite() && fs >= 0.0 { num(fs) } else { Value::Null },
                "since": num(since),
            }));
        }
        list
    }

    /// Vorgabe an ein Gerät schreiben und merken (Node `writeDeviceLimit`).
    pub(super) fn write_device_limit(&self, i: &mut Inner, entity: &str, o: WriteOpts) -> Sent {
        if self.env.read_only() {
            self.env.note_blocked_write(&format!("eebus device_limit {entity}"));
            return Sent::Now(json!({"ok": false, "error": "read_only"}));
        }
        if self.not_halt_blocks() {
            self.note_not_halt_block(i, "device_limit", json!({"entity": entity}));
            return Sent::Now(json!({"ok": false, "blocked": true, "error": "emergency_stop_active"}));
        }
        let t = self.now();
        i.rec_no += 1;
        let no = i.rec_no;
        let rec = Rec {
            no,
            w: if o.active { o.w } else { None },
            active: o.active,
            duration_s: o.duration_s,
            at: t,
            sent_at: t,
            rejected: false,
            resent_at: None,
            id: None,
            reply_ok: None,
            owner: o.owner.to_owned(),
            expires_at: o.expires_at,
            confirmed: false,
            until: None,
        };
        i.device_writes.set(entity, rec);
        let led = ski_of_entity(i, entity).or_else(|| ski_of_lpc_entity(i, entity));
        self.mark_led(i, led);
        let w = if o.active { o.w.map_or(Value::Null, js_num_value) } else { json!(0) };
        let cmd =
            json!({"cmd": "device_limit", "uc": "lpc", "entity": entity, "w": w, "duration_s": num(o.duration_s), "active": o.active});
        let ent = entity.to_owned();
        let on_id = move |i: &mut Inner, id: u64| {
            if let Some(r) = i.device_writes.get_mut(&ent) {
                r.id = Some(id);
            }
            i.write_ids.retain(|(x, _)| *x != id);
            i.write_ids.push((id, ent.clone()));
            if i.write_ids.len() > 500 {
                i.write_ids.remove(0);
            }
        };
        let sent = self.send_in(i, cmd, Some(&on_id));
        // `.then((r) => { rec.replyOk = r?.ok === true; return r; })`
        let (tx, rx) = oneshot::channel();
        let me = self.me.clone();
        let entity = entity.to_owned();
        self.spawn_task(async move {
            let r = sent.done().await;
            if let Some(s) = me.upgrade() {
                let mut i = s.lock();
                if let Some(rec) = i.device_writes.get_mut(&entity)
                    && rec.no == no
                {
                    rec.reply_ok = Some(is_true(r.get("ok")));
                }
            }
            let _ = tx.send(r);
        });
        Sent::Wait(rx)
    }

    /// Letzte Vorgabe erneut schreiben; die Frist der Prüfung läuft weiter (Node `rewrite`).
    pub(super) fn rewrite(&self, i: &mut Inner, entity: &str, want: &Rec, t: f64) {
        i.device_limit_cache.delete(entity);
        let duration_s = match want.until.filter(|u| *u != 0.0) {
            Some(u) => dvhub_control::js::max(60.0, math_round((u - t) / 1000.0)),
            None => want.duration_s,
        };
        let owner: &'static str = match want.owner.as_str() {
            "ems" => "ems",
            "manual" => "manual",
            _ => "p14a",
        };
        let _ = self.write_device_limit(
            i,
            entity,
            WriteOpts { w: want.w, duration_s, active: want.active, owner, expires_at: want.expires_at },
        );
        if let Some(rec) = i.device_writes.get_mut(entity) {
            rec.at = want.at;
            rec.resent_at = want.resent_at;
            rec.until = want.until;
        } else {
            return;
        }
        if want.active {
            i.device_limit_cache.set(entity, CacheEntry { w: want.w.unwrap_or(f64::NAN), until: want.until, at: t });
        }
    }

    /// Gerät (wieder) angemeldet: Kopplung aufnehmen (Node `resumeDevice`).
    pub(super) fn resume_device(&self, ski: &str) {
        let c = self.cfg_now();
        let entity = {
            let mut i = self.lock();
            let lpc = get(get(i.ui.devices.get(ski), "entities"), "lpc");
            if !truthy(lpc) {
                return;
            }
            let entity = to_js_string(lpc);
            let led = (self.p14a_controlled(&c) && c.forward_grid_limit) || i.ems_limits.has(ski) || i.led_devices.iter().any(|s| s == ski);
            i.device_limit_cache.delete(&entity);
            if !led {
                return;
            }
            if self.not_halt() {
                self.note_not_halt_block(&mut i, "resume", json!({"ski": ski}));
                return;
            }
            entity
        };
        if !self.env.p14a_update() {
            let mut i = self.lock();
            let (s, u, b) = (i.last_shares.clone(), i.last_shares_until, i.last_shares_until_by_id.clone());
            self.apply_consumption_shares_in(&mut i, &c, &s, u, &b);
        }
        let mut i = self.lock();
        if i.device_limit_cache.has(&entity) {
            return;
        }
        let t = self.now();
        let ems = i.ems_limits.get(ski).copied();
        let manual = i
            .device_writes
            .get(&entity)
            .filter(|r| r.owner == "manual" && r.active && r.w.is_some_and(f64::is_finite) && r.expires_at.is_none_or(|e| e > t))
            .cloned();
        let mut data = Map::new();
        data.insert("ski".into(), json!(ski));
        data.insert("entity".into(), json!(entity));
        if let Some(e) = ems {
            let _ = self.write_device_limit(
                &mut i,
                &entity,
                WriteOpts { w: Some(e), duration_s: 0.0, active: true, owner: "ems", expires_at: None },
            );
            data.insert("emsW".into(), num(e));
        } else if let Some(m) = manual {
            let duration_s = m.expires_at.map_or(0.0, |e| dvhub_control::js::max(1.0, ((e - t) / 1000.0).ceil()));
            let _ = self.write_device_limit(
                &mut i,
                &entity,
                WriteOpts { w: m.w, duration_s, active: true, owner: "manual", expires_at: m.expires_at },
            );
            data.insert("manualW".into(), opt_num(m.w));
        } else {
            let _ = self.write_device_limit(&mut i, &entity, WriteOpts::free());
        }
        drop(i);
        self.log("paragraph14a_device_resumed", Value::Object(data));
    }

    pub(super) fn set_issue(
        &self,
        i: &mut Inner,
        c: &EebusConfig,
        ski: &str,
        code: &str,
        on: bool,
        since: f64,
        detail: Map<String, Value>,
    ) {
        let key = format!("{ski}:{code}");
        if !on {
            if let Some(cur) = i.issues.delete(&key)
                && cur.logged
            {
                self.log("paragraph14a_device_issue_resolved", json!({"ski": ski, "code": code, "name": cur.name}));
            }
            return;
        }
        let name = i
            .lpc_known
            .get(ski)
            .and_then(|k| k.last.as_ref())
            .and_then(|l| l.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| c.trusted_name(ski))
            .unwrap_or_else(|| "EEBUS-Gerät".into());
        let mut entry = i.issues.get(&key).cloned().unwrap_or(Issue {
            ski: ski.to_owned(),
            code: code.to_owned(),
            since,
            logged: false,
            name: name.clone(),
            detail: Map::new(),
        });
        entry.detail = detail;
        entry.name = name.clone();
        let grace = if code == "rejected" { 0.0 } else { ISSUE_GRACE_MS };
        let log_now = !entry.logged && self.now() - entry.since >= grace;
        if log_now {
            entry.logged = true;
        }
        let (e_since, e_detail) = (entry.since, entry.detail.clone());
        i.issues.set(&key, entry);
        if log_now {
            let text = format!("{name}: {}", issue_text(code));
            let mut d = Map::new();
            d.insert("ski".into(), json!(ski));
            d.insert("code".into(), json!(code));
            d.insert("name".into(), json!(name));
            d.insert("since".into(), iso(e_since));
            d.extend(e_detail);
            self.env.log("paragraph14a_device_issue", Value::Object(d), Some("warn"));
            self.env.notify(json!({"event": "paragraph14a_device_issue", "level": "warning",
                                   "title": "DVhub: §14a-Steuerung gestört", "body": text}));
        }
    }

    /// Umsetzung der §14a-Vorgaben je Gerät prüfen (Node `checkDevices`).
    pub(super) fn check_devices(&self, i: &mut Inner, c: &EebusConfig) {
        if self.env.read_only() || self.not_halt() {
            return;
        }
        let t = self.now();
        let controlled = self.p14a_controlled(c) && c.forward_grid_limit;
        let mut seen: HashSet<String> = HashSet::new();
        for ski in i.lpc_known.keys() {
            let Some(k) = i.lpc_known.get(&ski).cloned() else { continue };
            if !c.trusted.iter().any(|x| x.ski == ski && x.role == "device") {
                i.lpc_known.delete(&ski);
                if let Some(p) = i.led_devices.iter().position(|s| *s == ski) {
                    i.led_devices.remove(p);
                    self.save_json("controlled.json", &json!({"skis": i.led_devices}));
                }
                continue;
            }
            seen.insert(ski.clone());
            self.set_issue(i, c, &ski, "unreachable", controlled && k.lost_at.is_some(), k.lost_at.unwrap_or(t), Map::new());
            let d = i.ui.devices.get(&ski).cloned();
            let entity = k.entity.clone().filter(|e| !e.is_empty());
            let last = if k.lost_at.is_none() { entity.as_deref().and_then(|e| i.device_writes.get(e)).cloned() } else { None };
            let expiry = last.as_ref().and_then(|l| l.expires_at.or(l.until));
            let supervised =
                c.forward_grid_limit || i.ems_limits.has(&ski) || last.as_ref().is_some_and(|l| l.owner == "ems" && !l.confirmed);
            let want = last.filter(|_| supervised && !expiry.is_some_and(|e| t >= e));
            let (Some(want), Some(entity)) = (want, entity.clone()) else {
                for code in ["not_applied", "over_limit", "rejected"] {
                    self.set_issue(i, c, &ski, code, false, t, Map::new());
                }
                if let Some(e) = &entity {
                    i.over_since.delete(e);
                }
                continue;
            };
            self.set_issue(i, c, &ski, "rejected", want.rejected, want.at, Map::new());
            if want.reply_ok == Some(false) && t - want.sent_at >= RETRY_MS {
                self.rewrite(i, &entity, &want, t);
                self.log("paragraph14a_device_limit_retry", json!({"ski": ski, "w": opt_num(want.w), "active": want.active}));
                continue;
            }
            let rep = get(d.as_ref(), "lpcLimit").filter(|r| !r.is_null());
            let rep_active = is_true(get(rep, "active"));
            let want_w = want.w.unwrap_or(f64::NAN);
            let rep_w = to_number(get(rep, "w"));
            let differs = rep.is_some()
                && (rep_active != want.active || (want.active && (rep_w - want_w).abs() > dvhub_control::js::max(50.0, 0.02 * want_w)));
            if rep.is_some()
                && !differs
                && let Some(r) = i.device_writes.get_mut(&entity)
                && r.no == want.no
            {
                r.confirmed = true;
            }
            let mismatch = differs && t - want.at >= ISSUE_GRACE_MS;
            let mut det = Map::new();
            if mismatch {
                det.insert("reportedW".into(), if rep_active { num(rep_w) } else { Value::Null });
                det.insert("wantW".into(), opt_num(want.w));
            }
            self.set_issue(i, c, &ski, "not_applied", mismatch, want.at, det);
            if mismatch && want.resent_at.is_none_or(|r| t - r >= RESEND_MS) {
                let mut w2 = want.clone();
                w2.resent_at = Some(t);
                self.rewrite(i, &entity, &w2, t);
                self.log(
                    "paragraph14a_device_limit_resent",
                    json!({"ski": ski, "w": opt_num(want.w), "active": want.active,
                           "reportedW": if rep_active { num(rep_w) } else { Value::Null }}),
                );
            }
            let p = to_number(get(d.as_ref(), "powerW"));
            let over = want.active
                && p.is_finite()
                && !get(d.as_ref(), "powerW").is_none_or(Value::is_null)
                && p > want_w + dvhub_control::js::max(OVER_LIMIT_TOL_MIN_W, OVER_LIMIT_TOL_SHARE * want_w);
            if over && !i.over_since.has(&entity) {
                i.over_since.set(&entity, t);
            }
            if !over {
                i.over_since.delete(&entity);
            }
            let mut det = Map::new();
            if over {
                det.insert("powerW".into(), num(p));
                det.insert("wantW".into(), opt_num(want.w));
            }
            let since = i.over_since.get(&entity).copied().unwrap_or(t);
            self.set_issue(i, c, &ski, "over_limit", over, since, det);
        }
        for key in i.issues.keys() {
            let Some(is) = i.issues.get(&key).cloned() else { continue };
            if !seen.contains(&is.ski) {
                i.issues.delete(&key);
                if is.logged {
                    self.log("paragraph14a_device_issue_resolved", json!({"ski": is.ski, "code": is.code, "name": is.name}));
                }
            }
        }
    }

    /// Gemeldete Störungen der §14a-Gerätesteuerung (Node `controlIssues()`).
    pub fn control_issues(&self) -> Vec<Value> {
        let i = self.lock();
        i.issues
            .0
            .iter()
            .filter(|(_, x)| x.logged)
            .map(|(_, x)| {
                let mut o = Map::new();
                o.insert("ski".into(), json!(x.ski));
                o.insert("code".into(), json!(x.code));
                o.insert("name".into(), json!(x.name));
                o.insert("since".into(), num(x.since));
                o.insert("text".into(), json!(format!("{}: {}", x.name, issue_text(&x.code))));
                o.extend(x.detail.clone());
                Value::Object(o)
            })
            .collect()
    }

    /// Anteile der §14a-Grenze an die Geräte schreiben (Node `applyConsumptionShares(shares, untilMs, untilById)`).
    pub fn apply_consumption_shares(&self, shares: &Value, until_ms: Option<f64>, until_by_id: &Value) {
        let c = self.cfg_now();
        let mut i = self.lock();
        self.apply_consumption_shares_in(&mut i, &c, shares, until_ms, until_by_id);
    }

    pub(super) fn apply_consumption_shares_in(
        &self,
        i: &mut Inner,
        c: &EebusConfig,
        shares: &Value,
        until_ms: Option<f64>,
        until_by_id: &Value,
    ) {
        i.last_shares = if truthy(Some(shares)) { shares.clone() } else { json!({}) };
        i.last_shares_until = until_ms;
        i.last_shares_until_by_id = if until_by_id.is_object() { until_by_id.clone() } else { Value::Null };
        if self.not_halt_blocks() {
            return;
        }
        let list = self.consumption_devices_in(i, c);
        let mut active: Vec<(String, f64)> = Vec::new();
        let mut chosen = Vec::new();
        for d in &list {
            let id = d["id"].as_str().unwrap_or_default().to_owned();
            let ski = d["ski"].as_str().unwrap_or_default();
            let share = get(Some(shares), &id).filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
            let ems = i.ems_limits.get(ski).copied();
            let w = match (share, ems) {
                (None, e) => e,
                (Some(s), None) => Some(s),
                (Some(s), Some(e)) => Some(js_min(s, e)),
            };
            if let Some(w) = w {
                active.push((id, w));
                chosen.push(d.clone());
            }
        }
        let by_id = i.last_shares_until_by_id.clone();
        self.apply_device_limits(i, &active, &chosen, until_ms, &by_id);
    }

    pub(super) fn apply_device_limits(
        &self,
        i: &mut Inner,
        shares: &[(String, f64)],
        list: &[Value],
        until: Option<f64>,
        until_by_id: &Value,
    ) {
        let t = self.now();
        let mut active: HashSet<String> = HashSet::new();
        for cns in list {
            let Some(entity) = cns.get("entity").filter(|e| truthy(Some(e))).map(|e| to_js_string(Some(e))) else { continue };
            active.insert(entity.clone());
            let id = cns["id"].as_str().unwrap_or_default();
            let w = shares.iter().find(|(x, _)| x == id).map_or(f64::NAN, |(_, w)| *w);
            let u = match until_by_id.as_object().filter(|_| truthy(Some(until_by_id))) {
                Some(m) if m.contains_key(id) => finite_num(m.get(id)).filter(|_| !m[id].is_null()),
                _ => until,
            };
            if let Some(cached) = i.device_limit_cache.get(&entity)
                && cached.w == w
                && cached.until == u
                && t - cached.at < DEVICE_LIMIT_REFRESH_MS
            {
                continue;
            }
            i.device_limit_cache.set(&entity, CacheEntry { w, until: u, at: t });
            let duration_s = match u.filter(|x| *x != 0.0) {
                Some(x) => dvhub_control::js::max(60.0, math_round((x - t) / 1000.0)),
                None => 0.0,
            };
            let prev = i.device_writes.get(&entity).cloned();
            let same = prev.as_ref().is_some_and(|p| p.active && p.w == Some(w));
            let sent =
                self.write_device_limit(i, &entity, WriteOpts { w: Some(w), duration_s, active: true, owner: "p14a", expires_at: None });
            let me = self.me.clone();
            let ent = entity.clone();
            self.spawn_task(async move {
                let r = sent.done().await;
                if !is_true(r.get("ok"))
                    && let Some(s) = me.upgrade()
                {
                    s.lock().device_limit_cache.delete(&ent);
                }
            });
            if let Some(rec) = i.device_writes.get_mut(&entity)
                && prev.as_ref().is_none_or(|p| p.no != rec.no)
            {
                rec.until = u;
                if same && let Some(p) = &prev {
                    rec.at = p.at;
                    rec.resent_at = p.resent_at;
                }
            }
        }
        for entity in i.device_limit_cache.keys() {
            if active.contains(&entity) || !i.device_limit_cache.has(&entity) {
                continue;
            }
            i.device_limit_cache.delete(&entity);
            let _ = self.write_device_limit(i, &entity, WriteOpts::free());
        }
    }

    /// Geräteinfo für die EEBUS-Wallbox (Node `deviceInfo(ski)`); `None` = unbekannt.
    pub fn device_info(&self, ski: &str) -> Option<Value> {
        let c = self.cfg_now();
        let i = self.lock();
        let d = i.ui.devices.get(ski);
        let trusted = c.trusted.iter().find(|t| t.ski == ski);
        if d.is_none() && trusted.is_none() {
            return None;
        }
        let ev = get(d, "ev").filter(|e| truthy(Some(e)));
        Some(json!({
            "connected": is_true(get(i.ui.peers.get(ski), "connected")),
            "hasLpc": truthy(get(get(d, "entities"), "lpc")),
            "powerW": or_null(get(d, "powerW")),
            "name": trusted.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
            "ev": ev.map(|e| {
                let mut o = json!({
                    "connected": is_true(e.get("connected")),
                    "soc": or_null(e.get("soc")),
                    "powerW": or_null(e.get("powerW")),
                    "phasesA": or_null(e.get("phasesA")),
                });
                if let (Some(m), Value::Object(x)) = (o.as_object_mut(), opev_info(get(get(Some(e), "limits"), "opev"))) {
                    m.extend(x);
                }
                o
            }),
        }))
    }

    /// Kleinster Ladestrom des Autos (OPEV, A) oder `None` (Node `evMinCurrentA`).
    pub fn ev_min_current_a(&self, ski: &str) -> Option<f64> {
        let i = self.lock();
        let list = get(get(get(get(i.ui.devices.get(ski), "ev"), "limits"), "opev"), "minA");
        let xs: Vec<f64> = match list {
            Some(Value::Array(a)) => a.iter().filter_map(finite_raw).collect(),
            _ => Vec::new(),
        };
        xs.into_iter().reduce(f64::max)
    }

    /// Kann der Dienst Ladestrom vorgeben (Node `typeof ctx.eebus.setEvCurrentLimits === 'function'`)?
    /// Dieser Dienst kann es immer; ob das Auto OPEV kann, sagt [`Self::device_info`].
    pub fn has_ev_limits(&self) -> bool {
        true
    }

    /// Vorgabe der Wallbox-Steuerung setzen (W) oder aufheben (`None`) (Node `setEmsLimit`).
    pub async fn set_ems_limit(&self, ski: &str, w: Option<&Value>) -> Value {
        let c = self.cfg_now();
        let sent = {
            let mut i = self.lock();
            if self.not_halt_blocks() {
                self.note_not_halt_block(&mut i, "ems_limit", json!({"ski": ski}));
                return json!({"ok": false, "blocked": true, "error": "emergency_stop_active"});
            }
            let lpc = get(get(i.ui.devices.get(ski), "entities"), "lpc");
            if !truthy(lpc) {
                return json!({"ok": false, "error": "EEBUS-Gerät ohne Verbrauchsgrenze (LPC) oder nicht verbunden"});
            }
            let lpc = to_js_string(lpc);
            let w = w.filter(|v| !v.is_null());
            match w {
                None => {
                    i.ems_limits.delete(ski);
                }
                Some(v) => {
                    let x = dvhub_control::js::max(0.0, math_round(to_number(Some(v))));
                    i.ems_limits.set(ski, x);
                }
            }
            if self.consumption_devices_in(&mut i, &c).iter().any(|x| x["ski"] == json!(ski)) {
                if w.is_some() {
                    i.device_limit_cache.delete(&lpc);
                }
                let (s, u, b) = (i.last_shares.clone(), i.last_shares_until, i.last_shares_until_by_id.clone());
                self.apply_consumption_shares_in(&mut i, &c, &s, u, &b);
                return json!({"ok": true});
            }
            match w {
                None => self.write_device_limit(&mut i, &lpc, WriteOpts { owner: "ems", ..WriteOpts::free() }),
                Some(_) => {
                    let e = i.ems_limits.get(ski).copied();
                    self.write_device_limit(&mut i, &lpc, WriteOpts { w: e, duration_s: 0.0, active: true, owner: "ems", expires_at: None })
                }
            }
        };
        sent.done().await
    }

    // --- Not-Halt -----------------------------------------------------------------------------------------------
}
