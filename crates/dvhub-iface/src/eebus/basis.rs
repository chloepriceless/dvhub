//! Teil des EEBUS-Dienstes (aus `eebus.rs` verschoben, Inhalt unverändert).

use super::*;

impl EebusService {
    pub(super) fn lock(&self) -> MutexGuard<'_, Inner> {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn cfg_now(&self) -> EebusConfig {
        resolve_eebus_config(&self.env.cfg())
    }

    pub(super) fn now(&self) -> f64 {
        self.env.now().wall
    }

    pub(super) fn log(&self, event: &str, data: Value) {
        self.env.log(event, data, None);
    }

    pub(super) fn not_halt(&self) -> bool {
        is_true(self.env.ctrl_get("discretionaryWritesPaused").as_ref())
    }

    pub(super) fn not_halt_blocks(&self) -> bool {
        self.not_halt() && !is_true(self.env.ctrl_get("_notHaltNeutralizing").as_ref())
    }

    pub(super) fn note_not_halt_block(&self, i: &mut Inner, what: &str, data: Value) {
        if !i.not_halt_logged.insert(what.to_owned()) {
            return;
        }
        let mut d = Map::new();
        d.insert("what".into(), json!(what));
        if let Value::Object(m) = data {
            d.extend(m);
        }
        self.env.log("eebus_write_blocked_nothalt", Value::Object(d), Some("warn"));
    }

    pub(super) fn spawn_task(&self, f: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(f);
    }

    // --- Dateien -------------------------------------------------------------------------------------------------

    pub(super) fn load_json(&self, name: &str) -> Option<Value> {
        std::fs::read_to_string(self.dir.join(name)).ok().and_then(|s| serde_json::from_str(&s).ok())
    }

    pub(super) fn save_json(&self, name: &str, data: &Value) {
        let r = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&self.dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
            }
            let file = self.dir.join(name);
            let tmp = self.dir.join(format!("{name}.tmp"));
            std::fs::write(&tmp, data.to_string())?;
            std::fs::rename(&tmp, &file)
        })();
        if let Err(e) = r {
            self.log("eebus_persist_error", json!({"file": name, "error": e.to_string()}));
        }
    }

    pub(super) fn save_grid_state(&self, i: &mut Inner) {
        if i.offline {
            return;
        }
        let data = json!({
            "lpc": i.lpc.to_json(),
            "lpp": i.lpp.to_json(),
            "production": {"blockedLimitW": if i.ui.production_block { opt_num(i.ui.production_limit_w) } else { Value::Null }},
        });
        self.save_json("grid-state.json", &data);
    }

    pub(super) fn mark_led(&self, i: &mut Inner, ski: Option<String>) {
        let Some(ski) = ski.filter(|s| !s.is_empty()) else { return };
        if i.led_devices.contains(&ski) {
            return;
        }
        i.led_devices.push(ski);
        self.save_json("controlled.json", &json!({"skis": i.led_devices}));
    }

    // --- Netzseite: Grenzzustände --------------------------------------------------------------------------------

    pub(super) fn default_production_nominal(&self) -> f64 {
        default_production_nominal(self.env.as_ref())
    }

    // --- Hilfsprozess --------------------------------------------------------------------------------------------

    /// Befehl an den Hilfsprozess (Node `send(cmd, onId)`). `on_id` läuft unter der Sperre, bevor die Zeile rausgeht.
    pub(super) fn send_in(&self, i: &mut Inner, cmd: Value, on_id: Option<&dyn Fn(&mut Inner, u64)>) -> Sent {
        let name = cmd.get("cmd").and_then(Value::as_str).unwrap_or_default().to_owned();
        if DEVICE_CONTROL_CMDS.contains(&name.as_str()) && self.env.read_only() {
            self.env.note_blocked_write(&format!("eebus {name}"));
            return Sent::Now(json!({"ok": false, "error": "read_only"}));
        }
        if DEVICE_CONTROL_CMDS.contains(&name.as_str()) && self.not_halt_blocks() {
            self.note_not_halt_block(i, &name, json!({}));
            return Sent::Now(json!({"ok": false, "blocked": true, "error": "emergency_stop_active"}));
        }
        if !i.child.as_ref().is_some_and(|c| c.writable()) {
            return Sent::Now(json!({"ok": false, "error": "eebus not running"}));
        }
        i.req_id += 1;
        let id = i.req_id;
        if let Some(f) = on_id {
            f(i, id);
        }
        let mut line = cmd;
        if let Some(o) = line.as_object_mut() {
            o.insert("id".into(), json!(id));
        }
        let (tx, rx) = oneshot::channel();
        let me = self.me.clone();
        let timer = self.env.set_timeout(
            REQUEST_TIMEOUT_MS,
            Box::new(move || {
                if let Some(s) = me.upgrade() {
                    let p = s.lock().pending.remove(&id);
                    if let Some(p) = p {
                        let _ = p.tx.send(json!({"ok": false, "error": "timeout"}));
                    }
                }
            }),
        );
        i.pending.insert(id, PendingReq { tx, timer });
        let res = i.child.as_mut().map(|c| c.write_line(&line.to_string()));
        if let Some(Err(e)) = res {
            self.env.clear_timeout(timer);
            i.pending.remove(&id);
            return Sent::Now(json!({"ok": false, "error": if e.is_empty() { "write failed".to_owned() } else { e }}));
        }
        Sent::Wait(rx)
    }
}
