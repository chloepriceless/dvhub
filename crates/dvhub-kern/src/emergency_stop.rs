//! Not-Halt setzen und aufheben („als ob die Kiste aus ist“, Christin 10.11.2026).
//!
//! Port von Node `services/control-commands.js` `setEmergencyStop` @84694cce (+ `persistControlState`). Die Regeln,
//! was im Not-Halt weiterläuft, stehen in `dvhub_control::not_halt` (Node `services/emergency-stop/policy.js`).
//!
//! Reihenfolge wie Node: **zuerst** das Flag (kein Write kann dazwischen), dann Tor-Sperre, Zeitpunkt/Absender,
//! Speichern, Protokoll, danach die einmaligen Rücknahmen der Geräte. Der Netz-Sollwert wird **nicht** geschrieben.
//! Serialisiert über die Kern-Sperre (Node: eigene Warteschlange je Zustand).

use crate::control_state_io;
use crate::regeltakt::{Kern, KernState};
use dvhub_core::{Severity, Slice};
use dvhub_record::write::{Loop, Tick};
use serde_json::{Map, Value, json};

/// Systemhinweis, wenn `control_state.json` nicht geschrieben werden konnte (Node `NOT_PERSISTED_WARNING`).
pub const NOT_PERSISTED_WARNING: &str = "Not-Halt-Zustand nicht gespeichert (control_state.json): nach einem Neustart gälte der vorige Stand. Speicherplatz und Schreibrechte des Datenverzeichnisses prüfen.";

/// Wer den Not-Halt auslöst (Node `actorContext(req)`): derselbe Absender wie im Protokoll (`dvhub_core::Actor`).
pub use dvhub_core::Actor;

impl Kern {
    /// `state.ctrl` nach `control_state.json` (Node `persistControlState`); `false` bei Fehler.
    pub(crate) fn persist_control_state(&self, st: &KernState) -> bool {
        let path = self.ctx.paths.state_file(control_state_io::FILE_NAME);
        match control_state_io::atomic_write_control_state(&path, &control_state_io::persisted_view(&st.ctrl)) {
            Ok(()) => true,
            Err(e) => {
                self.log("control_state_persist_error", json!({"error": e.to_string()}), Severity::Error);
                false
            }
        }
    }

    fn persist_not_halt(&self, st: &KernState, actor: &Actor) -> bool {
        let ok = self.persist_control_state(st);
        if ok {
            self.ctx.state.clear_warning("control_state_not_persisted");
        } else {
            self.log_by("emergency_stop_not_persisted", json!({"paused": st.paused()}), Severity::Error, actor);
            self.ctx.state.warn("control_state_not_persisted", NOT_PERSISTED_WARNING, false);
        }
        ok
    }

    /// Startzustand aus `control_state.json` übernehmen (Node `loadControlState`, beim Start vor dem ersten Takt).
    pub async fn load_control_state(&self) {
        let path = self.ctx.paths.state_file(control_state_io::FILE_NAME);
        let read = control_state_io::read_control_state(&path);
        let now = self.ctx.clock.now_ms();
        let out = control_state_io::load_outcome(&read, now, &path.to_string_lossy());
        let mut g = self.st.lock().await;
        let st = &mut *g;
        for (k, v) in &out.ctrl {
            st.set_ctrl(k, v.clone());
        }
        if out.broken_copy {
            let _ = std::fs::copy(&path, control_state_io::broken_copy_name(&path, now));
            self.persist_control_state(st);
        }
        if let Some((event, details, sev)) = out.log {
            self.log(event, details, if sev == "error" { Severity::Error } else { Severity::Warn });
        }
        if out.warn_unreadable {
            self.ctx.state.warn("control_state_unreadable", control_state_io::UNREADABLE_WARNING, false);
        }
        if st.paused() {
            let _ = self.ctx.gate.enter_halt("control_state", Tick { loop_: Loop::Event, seq: 0 }).await;
        }
        self.publish(st);
    }

    /// Node `setEmergencyStop(ctx, {on, actor})` → `(HTTP-Status, Antwort)`.
    pub async fn set_emergency_stop(&self, on: bool, actor: &Actor) -> (u16, Value) {
        // Das Tor sofort sperren, noch vor dem Warten auf einen laufenden Takt (Node setzt das gemeinsame Flag synchron,
        // der Takt sieht es beim nächsten Write). Der Bus-Befehl läuft im Postfach des Reglers zu Ende, der Eintritt folgt also.
        if on {
            self.ctx.gate.engage_halt();
        }
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let r = if on { self.stop_locked(st, actor).await } else { self.resume_locked(st, actor).await };
        self.publish(st);
        r
    }

    async fn stop_locked(&self, st: &mut KernState, actor: &Actor) -> (u16, Value) {
        if st.paused() {
            return (200, json!({"ok": true, "alreadyStopped": true, "pausedAt": st.ctrl_get("pausedAt")}));
        }
        st.set_ctrl("discretionaryWritesPaused", json!(true));
        // Tor sperren und Warteschlangen entwerten (Node `fenceModbusWrites()` + `gate.fence()`) VOR jeder Datei- und
        // Protokollarbeit: Wallbox, Heizstab und Geräte laufen auf anderen Threads. Hier noch einmal, falls ein Aufheben
        // die Sperre von oben dazwischen gelöst hat.
        self.ctx.gate.engage_halt();
        let by = actor.ip.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".into());
        let now = self.ctx.clock.now_ms();
        st.set_ctrl("pausedAt", json!(now));
        st.set_ctrl("pausedBy", json!(by));
        st.set_ctrl("pausedReason", json!("operator"));
        st.set_ctrl("_stopBlockLogged", json!({}));
        let persisted = self.persist_not_halt(st, actor);
        self.log_by("emergency_stop_activated", json!({"by": by}), Severity::Warn, actor);
        let neutralize = json!({"ok": true, "skipped": true, "reason": "setpoint_unchanged"});
        st.set_ctrl("_notHaltNeutralizing", json!(true));
        // Node setzt `state.ctrl` synchron: Zeitpunkt, Flag und Rücknahme-Fenster müssen für die Geräte-Dienste
        // sichtbar sein, bevor sie zurücknehmen (sonst gälte ein zweiter Not-Halt als erledigt).
        self.publish(st);
        let halt = self.ctx.gate.enter_halt(&by, Tick { loop_: Loop::Event, seq: 0 }).await;
        let mut devices = Map::new();
        // Geräte-Dienste anderer Pakete (Wallbox `dvhub-ev`, Heizstab `dvhub-devices`, Geräte `dvhub-optimizer`, EEBUS `dvhub-iface`, Einspeisedeckel `dvhub-watch`) nehmen
        // ihre Vorgaben über das Tor zurück (`enter_halt`); ohne verdrahteten Dienst meldet Node `null`.
        for target in ["wallbox", "heater", "devices", "eebus", "feedInLimit", "batteryEms", "batteryActuators"] {
            devices.insert(target.into(), Value::Null);
        }
        // Wallbox zuerst (Node `control-commands.js:229` `ctx.eosEvccBridge?.emergencyStop?.()`): die evcc-Brücke (`dvhub-ev`)
        // nimmt die DVhub-eigene Ladung einmal zurück. Erst nach `enter_halt` (sonst `not_halted`), im selben Task.
        // Den Rücknahme-Lauf `wallbox` (`halt_release::run_once`) legt der Port selbst (`dvhub-ev` `CtxEvccBridge`) – hier
        // nicht noch einmal: verschachtelt lieferte der innere Aufruf `halt_release_used` und es ging nichts raus
        // (`dvhub`, Test `crates/dvhub/tests/nothalt_evcc.rs`).
        let bridge = self.ctx.ports.evcc_bridge.get();
        if bridge.available() {
            let r = bridge.emergency_stop().await;
            if r.get("ok") == Some(&Value::Bool(false)) {
                let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
                self.log_by("emergency_stop_neutralize_failed", json!({"target": "wallbox", "error": e}), Severity::Error, actor);
            }
            devices.insert("wallbox".into(), r);
        }
        // Heizstab danach (Node `['heater', () => ctx.mypvRegulator?.emergencyStop?.()]`): Port
        // `heater_halt` (`dvhub-devices`) legt die Rücknahme-Läufe `mypv-<id>` selbst – wie bei der Wallbox nicht umhüllen.
        let r = self.ctx.ports.heater_halt.get().emergency_stop().await;
        if !r.is_null() {
            if r.get("ok") == Some(&Value::Bool(false)) {
                let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
                self.log_by("emergency_stop_neutralize_failed", json!({"target": "heater", "error": e}), Severity::Error, actor);
            }
            devices.insert("heater".into(), r);
        }
        // Geräte-Brücke (Node `['devices', () => ctx.eosDeviceBridge?.emergencyStop?.()]`): Port
        // `device_bridge` (`dvhub-optimizer`) legt die Rücknahme-Läufe je Gerät selbst – nicht umhüllen.
        let r = self.ctx.ports.device_bridge.get().emergency_stop().await;
        if !r.is_null() {
            if r.get("ok") == Some(&Value::Bool(false)) {
                let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
                self.log_by("emergency_stop_neutralize_failed", json!({"target": "devices", "error": e}), Severity::Error, actor);
            }
            devices.insert("devices".into(), r);
        }
        // EEBUS (`dvhub-iface`, Node `control-commands.js:232` `ctx.eebus?.emergencyStop?.()`): von DVhub gesetzte Grenzen einmal
        // frei, Herzschlag aus. Der Dienst besteht in Node immer; der Port meldet ohne Dienst `not_running` wie Node.
        let r = self.ctx.ports.eebus.get().emergency_stop().await;
        if r.get("ok") == Some(&Value::Bool(false)) {
            let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
            self.log_by("emergency_stop_neutralize_failed", json!({"target": "eebus", "error": e}), Severity::Error, actor);
        }
        devices.insert("eebus".into(), r);
        // Schiedsrichter der festen Einspeisegrenze (`dvhub-watch`, Node `arbiter.emergencyStop()` → `applyDvFeedInLimit`):
        // unter der Halt-Sperre, Aktion `haltNeutralize` bzw. Schutzgrenze. Das Ergebnis
        // wird — wie alle anderen Ziele auch — hier an seiner Stelle protokolliert (Node
        // `control-commands.js:234`: `r.ok === false` → `pushLog` im Zug der Schleife), nicht gesammelt hinter
        // der Schleife über `halt.results`.
        let gh = self.ctx.ports.feed_in_limit.get();
        let record_feed_in_limit = |v: Value| {
            if v.get("ok") == Some(&Value::Bool(false)) {
                let e = v.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
                self.log_by("emergency_stop_neutralize_failed", json!({"target": "feedInLimit", "error": e}), Severity::Error, actor);
            }
            v
        };
        match gh.emergency_stop_feed_in_limit() {
            dvhub_core::ports::FeedInStop::Nothing => {}
            dvhub_core::ports::FeedInStop::Skip(v) => {
                devices.insert("feedInLimit".into(), record_feed_in_limit(v));
            }
            dvhub_core::ports::FeedInStop::Write(limit) => {
                let cfg = self.ctx.config.effective_resolved();
                let r = self.apply_dv_feed_in_limit_locked(st, &cfg, limit).await.map_err(|e| e.message);
                if let Some(v) = gh.emergency_stop_feed_in_limit_done(r) {
                    devices.insert("feedInLimit".into(), record_feed_in_limit(v));
                }
            }
        }
        // Akku (Node `['batteryEms', …sungrowEms.emergencyStop]`, `['batteryActuators', …]`): die
        // Ergebnisse je Schlüssel in Node-Reihenfolge; ohne Aktuator bleibt `null`.
        for (target, r) in self.ctx.ports.battery.get().emergency_stop().await {
            if r.get("ok") == Some(&Value::Bool(false)) {
                let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
                self.log_by("emergency_stop_neutralize_failed", json!({"target": target, "error": e}), Severity::Error, actor);
            }
            devices.insert(target, if r.is_null() { Value::Null } else { r });
        }
        for r in halt.results.iter().filter(|r| r.outcome == dvhub_record::write::Outcome::Error) {
            let e = r.detail.clone().unwrap_or_else(|| "unknown".into());
            self.log_by(
                "emergency_stop_neutralize_failed",
                json!({"target": format!("{}.{}", r.device, r.point), "error": e}),
                Severity::Error,
                actor,
            );
        }
        st.set_ctrl("_notHaltNeutralizing", json!(false));
        (200, json!({"ok": true, "paused": true, "pausedAt": now, "neutralize": neutralize, "devices": devices, "persisted": persisted}))
    }

    async fn resume_locked(&self, st: &mut KernState, actor: &Actor) -> (u16, Value) {
        if !st.paused() {
            return (200, json!({"ok": true, "alreadyRunning": true}));
        }
        let was_failsafe = st.ctrl_get("pausedReason").and_then(Value::as_str) == Some("control_state_unreadable");
        st.set_ctrl("discretionaryWritesPaused", json!(false));
        st.set_ctrl("pausedAt", json!(0));
        st.set_ctrl("pausedBy", Value::Null);
        st.set_ctrl("pausedReason", Value::Null);
        st.set_ctrl("_stopBlockLogged", json!({}));
        st.last_write_remove("gridSetpointW");
        let persisted = self.persist_not_halt(st, actor);
        if was_failsafe {
            self.ctx.state.clear_warning("control_state_unreadable");
        }
        let by = actor.ip.clone().unwrap_or_else(|| "unknown".into());
        let _ = self.ctx.gate.resume(&by).await;
        self.log_by(
            "emergency_stop_resumed",
            if was_failsafe { json!({"after": "control_state_unreadable"}) } else { json!({}) },
            Severity::Warn,
            actor,
        );
        // EEBUS sauber wieder anlaufen lassen (Node `ctx.eebus?.resumeAfterEmergencyStop?.()`, Schlüssel nur bei Antwort).
        let eebus = self.ctx.ports.eebus.get().resume_after_emergency_stop();
        let mut out = json!({"ok": true, "resumed": true, "persisted": persisted});
        if let (false, Some(m)) = (eebus.is_null(), out.as_object_mut()) {
            m.insert("eebus".into(), eebus);
        }
        (200, out)
    }
}

/// Scheibe `emergencyStop` (Node `/api/status` `payload.emergencyStop`).
pub fn emergency_stop_slice(ctrl: &Value, policy: &dvhub_control::not_halt::NotHaltPolicy) -> Value {
    let paused = dvhub_config::js::truthy(ctrl.get("discretionaryWritesPaused"));
    let paused_at = ctrl.get("pausedAt").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let reason = if paused {
        ctrl.get("pausedReason").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!("operator"))
    } else {
        Value::Null
    };
    let suspended: Vec<Value> =
        if paused { dvhub_control::not_halt::suspended_labels(policy).into_iter().map(|s| json!(s)).collect() } else { vec![] };
    json!({"active": paused, "pausedAt": paused_at, "reason": reason, "suspended": suspended})
}

/// Wird in der Scheibe `ctrl` gezeigt (Node `{...state.ctrl, dvControl: state.ctrl.dvControl || null}`).
pub fn ctrl_slice(ctrl: &Value) -> Value {
    let mut c = ctrl.clone();
    if let Some(m) = c.as_object_mut() {
        let dv = m.get("dvControl").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
        m.insert("dvControl".into(), dv);
    }
    c
}

/// `true`, wenn der Zustand einen Halt verlangt, den das Tor noch nicht kennt (Selbstheilung nach Neustart des Tors).
pub fn needs_gate_halt(paused: bool, gate_halted: bool) -> bool {
    paused && !gate_halted
}

/// Scheibe `dcExportMode` (Node `buildCurrentStatusPayload`).
pub fn dc_export_slice(cfg: &Value, victron: &Value) -> Value {
    let n = |k: &str| {
        let v = victron.get(k).filter(|x| dvhub_config::js::truthy(Some(x)));
        dvhub_config::js::num(v.map_or(0.0, |x| dvhub_config::js::to_number(Some(x))))
    };
    json!({
        "enabled": cfg.get("dcExportMode").and_then(|d| d.get("enabled")) == Some(&Value::Bool(true)),
        "priceThresholdCtKwh": cfg.get("dcExportMode").and_then(|d| d.get("priceThresholdCtKwh")).cloned().unwrap_or(Value::Null),
        "pvTotalW": n("pvTotalW"),
        "pvDcW": n("pvPowerW"),
    })
}

/// Slice-Schlüssel, die `dvhub-kern` schreibt.
pub const SLICES: [Slice; 4] = [Slice::Schedule, Slice::Ctrl, Slice::EmergencyStop, Slice::DcExportMode];
