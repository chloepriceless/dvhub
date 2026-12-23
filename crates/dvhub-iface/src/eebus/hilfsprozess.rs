//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    /// Node `start()`.
    pub async fn start(&self) {
        self.start_process().await;
        self.lock().started_once = true;
    }

    pub(super) fn find_binary(&self, c: &EebusConfig) -> Option<String> {
        let mut cands: Vec<String> = c.binary_path.iter().cloned().collect();
        // Der mitgelieferte Helfer passt zur laufenden Version und geht darum einem früher von Node gebauten unter
        // /opt/dvhub/bin vor (der bleibt für den Rückweg liegen).
        cands.extend(self.env.extra_binary_candidates());
        cands.extend(EEBUS_BINARY_CANDIDATES.iter().map(|s| (*s).to_owned()));
        cands.into_iter().find(|p| self.env.executable(p))
    }

    /// Node `serialNumber()`: Geräte-Kennzeichen der Box, sonst der Hostname.
    pub(super) fn serial_number(&self) -> String {
        let clean = |s: &str| -> String { s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').take(32).collect() };
        let base = self.dir.parent().map(Path::to_path_buf).unwrap_or_default();
        if let Ok(raw) = std::fs::read_to_string(base.join("appliance-id")) {
            let id = dvhub_config::js::trim(&raw).to_lowercase();
            if !id.is_empty() && id.len() <= 36 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
                return clean(&id);
            }
        }
        let h = clean(&self.env.hostname());
        if h.is_empty() { "dvhub".into() } else { h }
    }

    /// Pfade von Zertifikat und Schlüssel.
    pub fn cert_paths(&self) -> (PathBuf, PathBuf) {
        (self.dir.join("cert.pem"), self.dir.join("key.pem"))
    }

    pub(super) async fn ensure_cert(&self, bin: &str) -> Result<(), String> {
        let (cert, key) = self.cert_paths();
        if cert.exists() && key.exists() {
            return Ok(());
        }
        let _ = dvhub_core::disk::blocking(|| std::fs::create_dir_all(&self.dir));
        let args = vec![
            "--gen-cert".to_owned(),
            cert.to_string_lossy().into_owned(),
            key.to_string_lossy().into_owned(),
            format!("DVhub-{}", self.serial_number()),
        ];
        match self.env.gen_cert(bin, args).await {
            Ok(()) => {
                self.log("eebus_cert_created", json!({}));
                Ok(())
            }
            Err(e) => Err(format!("Zertifikat konnte nicht erzeugt werden: {e}")),
        }
    }

    pub(super) fn restart_later(&self, i: &mut Inner, ms: f64) {
        let me = self.me.clone();
        i.restart_timer = Some(self.env.set_timeout(
            ms,
            Box::new(move || {
                if let Some(s) = me.upgrade() {
                    s.lock().restart_timer = None;
                    let s2 = s.clone();
                    s.spawn_task(async move { s2.start().await });
                }
            }),
        ));
    }

    pub(super) fn ensure_tick_timer(&self, i: &mut Inner) {
        if i.tick_timer.is_none() {
            let me = self.me.clone();
            i.tick_timer = Some(self.env.set_interval(
                TICK_INTERVAL_MS,
                Arc::new(move || {
                    if let Some(s) = me.upgrade() {
                        s.tick();
                    }
                }),
            ));
        }
    }

    pub(super) async fn start_process(&self) {
        let c = self.cfg_now();
        {
            let mut i = self.lock();
            i.last_config_key = Some(c.key());
            if !c.enabled {
                i.ui.status = "disabled";
                return;
            }
            if self.env.read_only() {
                i.ui.status = "read_only";
                i.ui.error = Some("Lese-Modus (DVHUB_READ_ONLY=1): EEBUS ist aus — keine Verbindung zu Steuerbox und Geräten".into());
                self.env.log("eebus_read_only", json!({}), Some("warn"));
                return;
            }
        }
        let Some(bin) = self.find_binary(&c) else {
            {
                let mut i = self.lock();
                i.ui.status = "not_installed";
                i.ui.error = Some(
                    "dvhub-eebus wird gebaut (startet DVhub neu oder läuft gerade im Hintergrund) — auf nativen \
                     Installationen über eebus-provision.sh"
                        .into(),
                );
                if i.restart_timer.is_none() {
                    self.restart_later(&mut i, NOT_INSTALLED_RETRY_MS);
                }
            }
            self.apply_saved_limit_offline(&c);
            return;
        };
        if let Err(e) = self.ensure_cert(&bin).await {
            {
                let mut i = self.lock();
                i.ui.status = "error";
                i.ui.error = Some(e.clone());
            }
            self.log("eebus_error", json!({"error": e}));
            self.apply_saved_limit_offline(&c);
            return;
        }
        let auto_w = self.auto_failsafe_consumption_w();
        {
            let mut i = self.lock();
            i.offline = false;
            let t = self.env.now();
            let mut from_cfg = i.lpp_failsafe_from_config;
            let new_lpc = make_machine(self.env.as_ref(), "lpc", &c, t, &mut from_cfg, auto_w);
            let new_lpp = make_machine(self.env.as_ref(), "lpp", &c, t, &mut from_cfg, auto_w);
            let old = (std::mem::replace(&mut i.lpc, new_lpc), std::mem::replace(&mut i.lpp, new_lpp));
            i.lpp_failsafe_from_config = from_cfg;
            let enabled = c.has_grid_peer();
            i.lpc.set_enabled(enabled, t);
            i.lpp.set_enabled(enabled, t);
            // Nur nach einem Absturz: Aus- und Einschalten beginnt die Startphase neu.
            if std::mem::take(&mut i.crashed) {
                i.lpc.carry_over(&old.0, t);
                i.lpp.carry_over(&old.1, t);
            }
            let saved = self.load_json("grid-state.json");
            if let Some(s) = saved.as_ref().filter(|s| truthy(Some(s))) {
                i.lpc.restore(s.get("lpc").unwrap_or(&Value::Null), t);
                i.lpp.restore(s.get("lpp").unwrap_or(&Value::Null), t);
            }
            i.restored_block_limit_w = get(get(saved.as_ref(), "production"), "blockedLimitW").and_then(Value::as_f64);
        }
        self.apply();
        self.lock().restored_block_limit_w = None;
        self.spawn_child(&bin, &c);
        let mut i = self.lock();
        self.ensure_tick_timer(&mut i);
        if i.gcp_timer.is_none() {
            let me = self.me.clone();
            i.gcp_timer = Some(self.env.set_interval(
                GCP_INTERVAL_MS,
                Arc::new(move || {
                    if let Some(s) = me.upgrade() {
                        s.push_gcp();
                    }
                }),
            ));
        }
    }

    /// Hilfsprozess fehlt: eine gespeicherte Bezugsgrenze der Steuerbox gilt weiter (Node `applySavedLimitOffline`).
    pub(super) fn apply_saved_limit_offline(&self, c: &EebusConfig) {
        let auto_w = self.auto_failsafe_consumption_w();
        {
            let mut i = self.lock();
            if i.offline || !self.cfg_now().has_grid_peer() {
                return;
            }
            let Some(saved) = self.load_json("grid-state.json") else { return };
            let Some(sl) = saved.get("lpc").filter(|v| truthy(Some(v))) else { return };
            let t = self.env.now();
            let mut from_cfg = i.lpp_failsafe_from_config;
            let mut lpc = make_machine(self.env.as_ref(), "lpc", c, t, &mut from_cfg, auto_w);
            lpc.set_enabled(true, t);
            lpc.restore(sl, t);
            if lpc.effective(t).get("limitW").is_none_or(Value::is_null) {
                return;
            }
            let lpp = make_machine(self.env.as_ref(), "lpp", c, t, &mut from_cfg, auto_w);
            i.lpp_failsafe_from_config = from_cfg;
            i.lpc = lpc;
            i.lpp = lpp;
            i.offline = true;
        }
        self.apply();
        let mut i = self.lock();
        self.ensure_tick_timer(&mut i);
    }

    pub(super) fn spawn_child(&self, bin: &str, c: &EebusConfig) {
        let (cert, key) = self.cert_paths();
        let mut args = vec![
            "--port".to_owned(),
            to_js_string(Some(&num(c.port))),
            "--cert".into(),
            cert.to_string_lossy().into_owned(),
            "--key".into(),
            key.to_string_lossy().into_owned(),
            "--serial".into(),
            self.serial_number(),
        ];
        for t in &c.trusted {
            args.push("--trust".into());
            args.push(t.ski.clone());
        }
        let mut i = self.lock();
        i.ui.status = "starting";
        i.ui.error = None;
        i.ui.port = num(c.port);
        i.stopping = false;
        i.stdout_buf.clear();
        i.last_line_at = self.env.now().mono;
        i.probed_at = None;
        let me = self.me.clone();
        let sink: ChildSink = Arc::new(move |ev| {
            if let Some(s) = me.upgrade() {
                s.on_child_event(ev);
            }
        });
        match self.env.spawn(bin, &args, sink) {
            Ok(ch) => i.child = Some(ch),
            Err(e) => {
                i.child = None;
                i.ui.status = "error";
                i.ui.error = Some(e);
            }
        }
    }

    /// Ereignis des Hilfsprozesses (stdout-Stück, stderr-Stück, Ende, Fehler).
    pub fn on_child_event(&self, ev: ChildEvent) {
        match ev {
            ChildEvent::Stdout(chunk) => {
                let lines = {
                    let mut i = self.lock();
                    i.last_line_at = self.env.now().mono;
                    i.probed_at = None;
                    i.stdout_buf.push_str(&chunk);
                    let mut out = Vec::new();
                    while let Some(p) = i.stdout_buf.find('\n') {
                        let line = dvhub_config::js::trim(&i.stdout_buf[..p]).to_owned();
                        i.stdout_buf.drain(..=p);
                        if !line.is_empty() {
                            out.push(line);
                        }
                    }
                    if i.stdout_buf.len() > 1_000_000 {
                        i.stdout_buf.clear();
                    }
                    out
                };
                for line in lines {
                    let Ok(ev) = serde_json::from_str::<Value>(&line) else { continue };
                    if let Err(e) = self.handle_event(&ev) {
                        self.log("eebus_event_error", json!({"ev": ev.get("ev"), "error": e}));
                    }
                }
            }
            ChildEvent::Stderr(chunk) => {
                let mut i = self.lock();
                for l in chunk.split('\n') {
                    let line = dvhub_config::js::trim(l);
                    if line.is_empty() {
                        continue;
                    }
                    i.ui.stderr.push(line.chars().take(300).collect());
                    if i.ui.stderr.len() > STDERR_KEEP {
                        i.ui.stderr.remove(0);
                    }
                }
            }
            ChildEvent::Error(e) => {
                let mut i = self.lock();
                i.ui.status = "error";
                i.ui.error = Some(e);
            }
            ChildEvent::Exit(code, signal) => self.on_exit(code, signal),
        }
    }

    /// Hängt der Hilfsprozess? Er meldet nur Änderungen, Stille allein heißt also nichts: nach [`HELPER_QUIET_MS`] fragt
    /// DVhub nach, und bleibt auch das [`HELPER_REPLY_MS`] ohne jede Zeile, wird er beendet. `on_exit` startet ihn neu; ohne
    /// neuen Herzschlag der Steuerbox gilt danach der Failsafe (T11-4). Das gilt auch, wenn er schon beim Start hängt und nie `ready` meldet.
    pub(super) fn check_helper(&self) {
        if !self.env.watch_helper() {
            return;
        }
        let now = self.env.now().mono;
        let mut i = self.lock();
        if !matches!(i.ui.status, "starting" | "running") || i.stopping {
            return;
        }
        match i.probed_at {
            None if now - i.last_line_at >= HELPER_QUIET_MS => {
                i.probed_at = Some(now);
                // Mit Kennung antwortet auch ein Hilfsprozess, der `status` nicht kennt.
                if let Some(ch) = i.child.as_mut().filter(|c| c.writable()) {
                    let _ = ch.write_line(&json!({"cmd": "status", "id": 0}).to_string());
                }
            }
            Some(p) if now - p >= HELPER_REPLY_MS => {
                i.probed_at = Some(now);
                let silent_s = math_round((now - i.last_line_at) / 1000.0);
                self.env.log("eebus_hang", json!({"silentS": num(silent_s)}), Some("warn"));
                if let Some(ch) = i.child.as_mut() {
                    ch.kill("SIGKILL");
                }
            }
            _ => {}
        }
    }

    pub(super) fn on_exit(&self, code: Option<i64>, signal: Option<String>) {
        let mut i = self.lock();
        i.child = None;
        for (_, p) in std::mem::take(&mut i.pending) {
            self.env.clear_timeout(p.timer);
            let _ = p.tx.send(json!({"ok": false, "error": "eebus exited"}));
        }
        for p in i.ui.peers.values_mut() {
            if let Some(o) = p.as_object_mut() {
                o.insert("connected".into(), json!(false));
            }
        }
        i.device_limit_cache.clear();
        let t = self.now();
        for (_, k) in &mut i.lpc_known.0 {
            if k.lost_at.is_none() {
                k.lost_at = Some(t);
            }
        }
        for d in i.ui.devices.values_mut() {
            forget_connection_values(d);
        }
        let waiters = std::mem::take(&mut i.exit_waiters);
        if i.stopping {
            i.ui.status = if self.cfg_now().enabled { "stopped" } else { "disabled" };
            drop(i);
            for w in waiters {
                let _ = w.send(());
            }
            return;
        }
        i.crashed = true;
        i.ui.status = "restarting";
        i.ui.restarts += 1;
        let tail: Vec<String> = i.ui.stderr.iter().rev().take(3).rev().cloned().collect();
        self.log("eebus_exit", json!({"code": code, "signal": signal, "restarts": i.ui.restarts, "stderr": tail}));
        let delay = RESTART_DELAYS_MS[i.restart_index.min(RESTART_DELAYS_MS.len() - 1)];
        i.restart_index += 1;
        self.restart_later(&mut i, delay);
        drop(i);
        for w in waiters {
            let _ = w.send(());
        }
    }

    // --- Ereignisse --------------------------------------------------------------------------------------------

    pub(super) fn on_ready(&self, ev: &Value) {
        let (lpc_cmd, lpp_cmd) = {
            let mut i = self.lock();
            i.ui.status = "running";
            i.ui.ski = truthy_or_null(ev.get("ski"));
            i.ui.ship_id = truthy_or_null(ev.get("ship_id"));
            i.ui.qr = truthy_or_null(ev.get("qr"));
            i.ui.started_at = Some(self.now());
            i.restart_index = 0;
            let c = self.cfg_now();
            let lpc_nominal = if c.grid.consumption_nominal_max_w != 0.0 { c.grid.consumption_nominal_max_w } else { 43_470.0 };
            let lpp_nominal =
                if c.grid.production_nominal_max_w != 0.0 { c.grid.production_nominal_max_w } else { self.default_production_nominal() };
            let t = self.env.now();
            let lpc = i.lpc.snapshot(t);
            let lpp = i.lpp.snapshot(t);
            (
                json!({"cmd": "grid_config", "uc": "lpc", "nominal_max_w": num(lpc_nominal), "failsafe_w": lpc["failsafeW"], "failsafe_duration_s": lpc["failsafeDurationS"]}),
                json!({"cmd": "grid_config", "uc": "lpp", "nominal_max_w": num(lpp_nominal), "failsafe_w": lpp["failsafeW"], "failsafe_duration_s": lpp["failsafeDurationS"]}),
            )
        };
        let first = self.send_in(&mut self.lock(), lpc_cmd, None);
        let Some(me) = self.me.upgrade() else { return };
        self.spawn_task(async move {
            first.done().await;
            let second = me.send_in(&mut me.lock(), lpp_cmd, None);
            second.done().await;
            let (ski, port) = {
                let i = me.lock();
                (i.ui.ski.clone(), i.ui.port.clone())
            };
            me.log("eebus_ready", json!({"ski": ski, "port": port}));
        });
    }
}
