//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    /// Takt (1 s; Node `tick()`).
    pub fn tick(&self) {
        let before = self.states();
        self.apply();
        let c = self.cfg_now();
        {
            let mut i = self.lock();
            self.check_devices(&mut i, &c);
        }
        self.sync_auto_failsafe(&c);
        self.check_helper();
        let after = self.states();
        let pairing_over = {
            let mut i = self.lock();
            if before != after {
                self.save_grid_state(&mut i);
            }
            i.ui.pairing_on && i.ui.pairing_until.is_some_and(|u| u != 0.0 && self.now() > u)
        };
        if pairing_over && let Some(me) = self.me.upgrade() {
            let s = me.set_pairing_start(false);
            self.spawn_task(async move {
                s.done().await;
            });
        }
        let key = self.cfg_now().key();
        if Some(&key) != self.lock().last_config_key.as_ref()
            && let Some(me) = self.me.upgrade()
        {
            self.spawn_task(async move { me.reload().await });
        }
    }

    pub(super) fn integrate_energy(&self, i: &mut Inner) {
        let daily = self.env.energy();
        for (field, last_key, total_key) in [("importWh", "lastDailyImportWh", "importWh"), ("exportWh", "lastDailyExportWh", "exportWh")] {
            let v = to_number(get(Some(&daily), field));
            if !v.is_finite() {
                continue;
            }
            let last = i.energy.get(last_key).filter(|x| !x.is_null()).map(|x| to_number(Some(x)));
            let delta = match last {
                None => 0.0,
                Some(l) if v >= l => v - l,
                Some(_) => v,
            };
            let total = to_number(i.energy.get(total_key)) + delta;
            i.energy.insert(total_key.into(), js_num_value_json(total));
            i.energy.insert(last_key.into(), num(v));
        }
        let t = self.now();
        if t - i.last_energy_save > 60_000.0 {
            i.last_energy_save = t;
            self.save_json("energy.json", &Value::Object(i.energy.clone()));
        }
    }

    /// MGCP an die Steuerbox (5 s; Node `pushGcp()`).
    pub fn push_gcp(&self) {
        let mut i = self.lock();
        if i.ui.status != "running" {
            return;
        }
        self.integrate_energy(&mut i);
        let meter = self.env.meter();
        let Some(power) = grid_import_positive_w(Some(&meter), &self.env.cfg(), self.now(), GCP_METER_MAX_AGE_MS) else { return };
        let cmd = json!({
            "cmd": "gcp", "power_w": num(math_round(power)),
            "energy_consumed_wh": num(math_round(to_number(i.energy.get("importWh")))),
            "energy_feed_in_wh": num(math_round(to_number(i.energy.get("exportWh")))),
        });
        if let Some(ch) = i.child.as_mut().filter(|c| c.writable()) {
            let _ = ch.write_line(&cmd.to_string());
        }
    }

    /// Konfig geändert (Node `reload()`).
    pub async fn reload(&self) {
        let c = self.cfg_now();
        let key = c.key();
        let prev = {
            let mut i = self.lock();
            if Some(&key) == i.last_config_key.as_ref() {
                return;
            }
            let prev: Option<Value> = i.last_config_key.as_deref().and_then(|k| serde_json::from_str(k).ok());
            i.last_config_key = Some(key);
            prev
        };
        let restart = match &prev {
            None => true,
            Some(p) => p[0] != json!(c.enabled) || p[1] != num(c.port) || p[2] != json!(c.binary_path),
        };
        if restart {
            self.stop().await;
            self.start().await;
            return;
        }
        let prev = prev.unwrap_or_default();
        let prev_skis: Vec<String> = prev[3].as_array().map(|a| a.iter().map(|s| to_js_string(Some(s))).collect()).unwrap_or_default();
        let next_skis: Vec<String> = c.trusted.iter().map(|t| t.ski.clone()).collect();
        let mut seen = HashSet::new();
        for ski in &next_skis {
            if seen.insert(ski.clone()) && !prev_skis.contains(ski) {
                let s = self.send_in(&mut self.lock(), json!({"cmd": "trust", "ski": ski}), None);
                s.done().await;
            }
        }
        let mut seen = HashSet::new();
        for ski in &prev_skis {
            if seen.insert(ski.clone()) && !next_skis.contains(ski) {
                let s = self.send_in(&mut self.lock(), json!({"cmd": "untrust", "ski": ski}), None);
                s.done().await;
            }
        }
        let enabled = self.cfg_now().has_grid_peer();
        let prev_grid = prev[4].as_str().map(str::to_owned);
        let next_grid = c.trusted.iter().find(|t| t.role == "grid").map(|t| t.ski.clone());
        let auto_w = self.auto_failsafe_consumption_w();
        {
            let mut i = self.lock();
            let t = self.env.now();
            if prev_grid != next_grid {
                let mut from_cfg = i.lpp_failsafe_from_config;
                i.lpc = make_machine(self.env.as_ref(), "lpc", &c, t, &mut from_cfg, auto_w);
                i.lpp = make_machine(self.env.as_ref(), "lpp", &c, t, &mut from_cfg, auto_w);
                i.lpp_failsafe_from_config = from_cfg;
                let lpc = i.lpc.snapshot(t);
                let lpp = i.lpp.snapshot(t);
                let _ = self.send_in(&mut i, json!({"cmd": "grid_config", "uc": "lpc", "failsafe_w": lpc["failsafeW"], "failsafe_duration_s": lpc["failsafeDurationS"]}), None);
                let _ = self.send_in(&mut i, json!({"cmd": "grid_config", "uc": "lpp", "failsafe_w": lpp["failsafeW"], "failsafe_duration_s": lpp["failsafeDurationS"]}), None);
            }
            i.lpc.set_enabled(enabled, t);
            i.lpp.set_enabled(enabled, t);
            self.save_grid_state(&mut i);
        }
        self.apply();
    }

    pub(super) fn set_pairing_start(&self, on: bool) -> Sent {
        let mut i = self.lock();
        i.ui.pairing_on = on;
        i.ui.pairing_until = if on { Some(self.now() + PAIRING_WINDOW_MS) } else { None };
        self.send_in(&mut i, json!({"cmd": "pairing", "on": on}), None)
    }

    /// Kopplungsfenster öffnen/schließen (Node `setPairing(on)`).
    pub async fn set_pairing(&self, on: bool) -> Value {
        self.set_pairing_start(on).done().await
    }

    /// Dienst anhalten (Node `stop()`).
    pub async fn stop(&self) {
        // Rücknahme des Einspeisedeckels: abwarten, sonst endet der Prozess womöglich vor dem Schreiben.
        let (done, released) = oneshot::channel::<()>();
        let mut done = Some(done);
        self.stop_bridge(&mut done).await;
        if done.is_none() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(4), released).await;
        }
    }

    pub(super) async fn stop_bridge(&self, done: &mut Option<oneshot::Sender<()>>) {
        let wait = {
            let mut i = self.lock();
            i.stopping = true;
            i.crashed = false;
            if let Some(t) = i.restart_timer.take() {
                self.env.clear_timeout(t);
            }
            if let Some(t) = i.tick_timer.take() {
                self.env.clear_interval(t);
            }
            if let Some(t) = i.gcp_timer.take() {
                self.env.clear_interval(t);
            }
            self.save_grid_state(&mut i);
            self.save_json("energy.json", &Value::Object(i.energy.clone()));
            self.env.ctrl_set("eebusConsumptionLimitW", Value::Null);
            self.env.ctrl_set("eebusWallboxCapW", Value::Null);
            self.env.ctrl_set("eebusProductionBlock", json!(false));
            if i.ui.production_limit_w.is_some() && self.env.has_feed_in_limit() {
                let f = self.env.feed_in_limit_set("eebus_lpp", None);
                let done = done.take();
                self.spawn_task(async move {
                    let _ = f.await;
                    drop(done);
                });
            }
            i.ui.consumption_limit_w = None;
            i.ui.production_limit_w = None;
            i.ui.production_block = false;
            if i.child.is_none() {
                return;
            }
            let (tx, rx) = oneshot::channel();
            let (ktx, krx) = oneshot::channel::<()>();
            let me = self.me.clone();
            let timer = self.env.set_timeout(
                STOP_KILL_MS,
                Box::new(move || {
                    if let Some(s) = me.upgrade()
                        && let Some(ch) = s.lock().child.as_mut()
                    {
                        ch.kill("SIGKILL");
                    }
                    let _ = ktx.send(());
                }),
            );
            i.exit_waiters.push(tx);
            if let Some(ch) = i.child.as_mut() {
                ch.end_stdin();
                ch.kill("SIGTERM");
            }
            (rx, krx, timer)
        };
        let (rx, krx, timer) = wait;
        tokio::select! {
            _ = rx => self.env.clear_timeout(timer),
            _ = krx => {}
        }
    }

    /// Ausführlicher Stand (Node `status()`).
    pub fn status(&self) -> Value {
        let c = self.cfg_now();
        let nh = self.not_halt();
        let i = self.lock();
        let trusted: Vec<Value> = c
            .trusted
            .iter()
            .map(|t| {
                let mut o = t.to_value();
                let p = i.ui.peers.get(&t.ski);
                o.insert("connected".into(), json!(is_true(get(p, "connected"))));
                o.insert("shipId".into(), truthy_or_null(get(p, "shipId")));
                o.insert("lastSeen".into(), truthy_or_null(get(p, "lastSeen")));
                if t.role == "device" {
                    o.insert("device".into(), i.ui.devices.get(&t.ski).cloned().unwrap_or(Value::Null));
                }
                Value::Object(o)
            })
            .collect();
        let waiting: Vec<Value> =
            i.ui.peers
                .iter()
                .filter(|(ski, p)| truthy(p.get("waitingTrust")) && !c.trusted.iter().any(|t| &t.ski == *ski))
                .map(|(ski, p)| json!({"ski": ski, "shipId": or_null(p.get("shipId"))}))
                .collect();
        let discovered: Vec<Value> =
            i.ui.discovered.iter().filter(|d| !c.trusted.iter().any(|t| d.get("ski") == Some(&json!(t.ski)))).cloned().collect();
        let tail: Vec<String> = i.ui.stderr.iter().rev().take(10).rev().cloned().collect();
        json!({
            "enabled": c.enabled,
            "status": i.ui.status,
            "error": i.ui.error,
            "ski": i.ui.ski,
            "shipId": i.ui.ship_id,
            "port": i.ui.port,
            "qr": i.ui.qr,
            "pairing": {"on": i.ui.pairing_on, "until": opt_num(i.ui.pairing_until)},
            "discovered": discovered,
            "waiting": waiting,
            "trusted": trusted,
            "grid": {"lpc": i.ui.grid_lpc, "lpp": i.ui.grid_lpp, "hasGridPeer": c.has_grid_peer()},
            "applied": applied(&i.ui),
            "notHalt": if nh { let mut n = i.ui.not_halt.clone(); n["active"] = json!(true); n } else { Value::Null },
            "energy": {"importWh": num(math_round(to_number(i.energy.get("importWh")))),
                       "exportWh": num(math_round(to_number(i.energy.get("exportWh"))))},
            "restarts": i.ui.restarts,
            "stderr": tail,
        })
    }

    /// Kurzfassung für den Leitstand (Node `summary()`).
    pub fn summary(&self) -> Value {
        let c = self.cfg_now();
        if !c.enabled {
            return json!({"enabled": false});
        }
        let issues = self.control_issues();
        let nh = self.not_halt();
        let i = self.lock();
        let lp = |s: &Value| {
            if truthy(Some(s)) { json!({"state": s["state"], "limitW": s["limitW"], "until": s["until"]}) } else { Value::Null }
        };
        let grid = c.trusted.iter().find(|t| t.role == "grid");
        let devices: Vec<&Trusted> = c.trusted.iter().filter(|t| t.role == "device").collect();
        let connected = devices.iter().filter(|t| is_true(get(i.ui.peers.get(&t.ski), "connected"))).count();
        json!({
            "enabled": true,
            "status": i.ui.status,
            "error": i.ui.error,
            "grid": grid.map(|g| json!({"name": if g.name.is_empty() { Value::Null } else { json!(g.name) },
                                         "connected": is_true(get(i.ui.peers.get(&g.ski), "connected"))})),
            "lpc": lp(&i.ui.grid_lpc),
            "lpp": lp(&i.ui.grid_lpp),
            "applied": applied(&i.ui),
            "devices": {"total": devices.len(), "connected": connected},
            "issues": issues,
            "notHalt": if nh { json!({"suspended": true, "since": or_null(i.ui.not_halt.get("since")),
                                      "heartbeat": or_null(i.ui.not_halt.get("heartbeat"))}) } else { Value::Null },
        })
    }
}
