//! Regeltakt (Node `step`, `stepForced`), öffentliche Abläufe (`applySetpoint`, `revoke`, `tick`, `emergencyStop`,
//! `applyDirectCommand`, `stopUnowned`, `neutralize`, `releaseControl`) und die Prüfung des nicht geführten Slave mit der
//! Frist „Master allein“ (A7).

use super::*;
use crate::sungrow::util::fin;
use crate::sungrow::{
    DecideIn, decide_ems_command, is_sungrow_emergency_charge, resolve_second_inverter, sungrow_discharge_floor_pct, sungrow_real_soc_pct,
};
use dvhub_config::js::to_number;

/// Ergebnis-Objekt wie Node (`{ ok, error?, blocked?, … }`).
pub type Out = Value;

fn err_out(error: &str) -> Out {
    json!({ "ok": false, "error": error })
}

pub(crate) fn release_pending_result() -> Out {
    json!({ "ok": false, "error": "sungrow_release_pending", "releasePending": true })
}

fn blocked_out() -> Out {
    json!({ "ok": false, "blocked": true, "error": "emergency_stop_active" })
}

pub(crate) fn merge(mut a: Out, b: Out) -> Out {
    if let (Value::Object(x), Value::Object(y)) = (&mut a, b) {
        for (k, v) in y {
            x.insert(k, v);
        }
    }
    a
}

/// Ergebnis der Master-Rücknahme zusammen mit dem des Slave: scheitert der Slave, gilt das Ganze als gescheitert
/// (Node verwirft dessen Ergebnis). `slave` steht nur dann in der Antwort.
pub(crate) fn with_slave(mut own: Out, slave: Out) -> Out {
    if slave.get("ok") != Some(&Value::Bool(false)) {
        return own;
    }
    // Derselbe Grund an beiden (Lese-Modus, Konfig): Antwort wie Node.
    if own.get("ok") == Some(&Value::Bool(false)) && own.get("error") == slave.get("error") {
        return own;
    }
    let text = |o: &Value| o.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
    let e = format!("Slave: {}", text(&slave));
    let own_ok = is_true(own.get("ok"));
    own["error"] = Value::from(if own_ok { e } else { format!("{}; {e}", text(&own)) });
    own["ok"] = Value::Bool(false);
    own["slave"] = slave;
    own
}

/// So lange wartet die Freigabe beim Beenden auf den Slave, bevor der Master an der Reihe ist: zusammen mit dem Anhalten
/// des Regeltakts (höchstens 1,5 s) beginnt der Master damit spätestens 3,5 s nach dem Stoppsignal.
const SHUTDOWN_SLAVE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

impl SungrowEms {
    /// Neuer bzw. bestätigter Netz-Sollwert (Node `applySetpoint(setpointW, source, opts)`).
    pub async fn apply_setpoint(
        &self,
        setpoint_w: f64,
        source: &str,
        no_grid_charge: bool,
        release_for_floor: bool,
        eos_grid_charge: bool,
    ) -> Out {
        self.bump_accept_seq();
        let mut st = self.st.lock().await;
        st.accept_seq = self.accept_seq_now();
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        r.sync_endpoint(&cfg);
        if r.release_pending_any() {
            r.publish();
            return if r.paused() { blocked_out() } else { release_pending_result() };
        }
        let changed = r.st.target.as_ref().is_none_or(|t| t.setpoint_w != setpoint_w);
        let now = r.now();
        let mono = r.mono();
        r.st.target = Some(Target {
            setpoint_w,
            source: source.to_string(),
            at: now,
            mono_at: mono,
            no_grid_charge,
            release_for_floor,
            eos_grid_charge,
        });
        r.st.revoked_reason = None;
        let every = r.step_every_ms();
        if !changed && !r.due(every) {
            r.publish();
            return json!({ "ok": true, "refreshed": true });
        }
        r.step(if changed { "setpoint" } else { "refresh" }).await
    }

    /// Ein Tor hat den Sollwert abgelehnt: zurück in Self-consumption, außer ein neuerer kam an (Node `revoke`).
    pub async fn revoke(&self, reason: &str, unless_accepted_after: Option<u64>) -> Out {
        let mut st = self.st.lock().await;
        // Node `newer()`: der Zähler zählt ab dem Aufruf, auch noch wartende Sollwerte.
        if unless_accepted_after.is_some_and(|u| self.accept_seq_now() > u) {
            return json!({ "ok": true, "skipped": true, "reason": "newer_setpoint" });
        }
        let mut r = Run { e: self, st: &mut st };
        if r.st.target.is_none() && !r.st.owns {
            return json!({ "ok": true, "idle": true });
        }
        r.st.target = None;
        r.st.revoked_reason = Some(if reason.is_empty() { "rejected".into() } else { reason.to_string() });
        if !r.st.owns {
            r.publish();
            return json!({ "ok": true, "revoked": true });
        }
        r.st.dev = None;
        let out = r.step("revoked").await;
        merge(out, json!({ "revoked": true }))
    }

    /// Nachführen im festen Takt des Aufrufers (Node `tick()`).
    pub async fn tick(&self) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        let conf = sungrow_ems_conf(&cfg).cloned();
        r.retry_write_day();
        r.retry_own_marker(&cfg);
        if conf.is_some() && r.release_pending_any() {
            return r.retry_pending_release().await;
        }
        if conf.is_none() && r.release_pending_any() {
            r.publish();
            if let Some(s) = r.slave() {
                let _ = s.status().await;
            }
            return merge(release_pending_result(), json!({ "idle": true }));
        }
        if conf.is_none() || r.paused() {
            return json!({ "ok": true, "idle": true });
        }
        if r.st.target.is_none() && !r.st.owns {
            return json!({ "ok": true, "idle": true });
        }
        let every = r.step_every_ms();
        if !r.due(every) {
            return json!({ "ok": true, "idle": true });
        }
        r.step("tick").await
    }

    /// Not-Halt-Eintritt: DVhubs Betrieb genau einmal zurück in Self-consumption (Node `emergencyStop`).
    pub async fn emergency_stop(&self) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let state = r.state();
        let paused_at = crate::sungrow::util::num_or0(at(&state, &["ctrl", "pausedAt"]));
        r.st.target = None;
        r.st.master_alone = MasterAlone::default();
        let slave = match r.slave() {
            Some(s) => s.neutralize("emergency_stop").await,
            None => Value::Null,
        };
        with_slave(r.emergency_stop_own(paused_at).await, slave)
    }

    /// Wiederholung nach einer gescheiterten Rücknahme (Kern `halt_retry`): Slave und Master je nur, solange DVhub sie besitzt.
    pub async fn emergency_stop_retry(&self) -> Out {
        {
            let mut st = self.st.lock().await;
            let r = Run { e: self, st: &mut st };
            if !r.paused() {
                return json!({ "ok": true, "skipped": true, "reason": "not_halted" });
            }
            r.st.neutralized_at = None;
        }
        self.emergency_stop().await
    }
}

impl Run<'_> {
    /// Not-Halt: Rücknahme an diesem WR.
    async fn emergency_stop_own(&mut self, paused_at: f64) -> Out {
        let r = self;
        if r.st.neutralized_at == Some(paused_at) {
            return json!({ "ok": true, "skipped": true, "reason": "already_done" });
        }
        r.st.neutralized_at = Some(paused_at);
        let cfg = r.cfg();
        let conf = sungrow_ems_conf(&cfg).cloned();
        r.sync_endpoint(&cfg);
        if conf.is_none() && r.st.owns && at(&cfg, &["writeSafety", "ok"]) == Some(&Value::Bool(false)) {
            return json!({ "ok": false, "skipped": true, "sent": false, "reason": "no_write_path", "error": no_write_path_error(&cfg) });
        }
        let Some(conf) = conf.filter(|_| r.st.owns) else { return json!({ "ok": true, "skipped": true, "reason": "not_owned" }) };
        r.st.dev = None;
        match r.write_decision(&conf, &Decision::self_("emergency_stop"), WriteOpts { neutralize: true, ..WriteOpts::default() }).await {
            Ok(back) => {
                r.push_log(
                    "sungrow_ems_write",
                    json!({ "mode": "self", "reason": "emergency_stop", "readback": { "mode": back.mode, "cmd": back.cmd, "powerW": back.power_w } }),
                    Level::Info,
                );
                r.publish();
                json!({ "ok": true })
            }
            Err(e) => {
                r.st.error = Some(e.message.clone());
                r.publish();
                if e.code == "foreign_ems_mode" {
                    return json!({ "ok": true, "skipped": true, "reason": "foreign_ems_mode" });
                }
                err_out(&e.message)
            }
        }
    }
}

impl SungrowEms {
    /// Slave: einen fertigen Befehl direkt schreiben (Node `applyDirectCommand`).
    pub async fn apply_direct_command(&self, d: &Decision, ctl: Option<&Control>) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        let Some(conf) = r.current_conf() else { return err_out("sungrow_ems_not_configured") };
        r.sync_endpoint(&cfg);
        if r.paused() {
            return blocked_out();
        }
        let control = ctl.cloned().unwrap_or_else(|| resolve_sungrow_control(&cfg));
        let opts = resolve_sungrow_ems_options(Some(&conf));
        r.mark_step();
        let res: Result<Out, EmsErr> = async {
            r.st.dev = None;
            let dev = r.read_device(&conf).await?;
            let foreign = if r.is_slave() { dev.mode == ems_mode::VPP } else { r.is_foreign_mode(dev.mode, Some(&dev)) };
            if foreign {
                return Err(r.foreign_mode_error(dev.mode));
            }
            let adopt = r.needs_adoption(Some(&dev), d, control.mode_value);
            if !adopt && ems_matches(Some(&dev), d, opts.step_w, control.mode_value, r.is_slave()) {
                r.st.decision = Some(StDecision::new(d.clone(), r.now()));
                r.st.error = None;
                r.publish();
                return Ok(json!({ "ok": true, "unchanged": true, "decision": d.to_json(), "readback": dev_json(&dev) }));
            }
            let found = adopt.then(|| r.adoption_found(&dev));
            let back = r.write_decision(&conf, d, WriteOpts { adopt, ..WriteOpts::from_ctl(&control) }).await?;
            if let Some(f) = found {
                r.log_adoption(&f, d);
            }
            r.st.decision = Some(StDecision::new(d.clone(), r.now()));
            r.st.error = None;
            r.publish();
            Ok(json!({ "ok": true, "decision": d.to_json(), "readback": dev_json(&back) }))
        }
        .await;
        match res {
            Ok(o) => o,
            Err(e) => {
                r.st.error = Some(e.message.clone());
                r.st.dev = None;
                r.publish();
                match e.code {
                    "foreign_ems_mode" => json!({ "ok": false, "foreign": true, "error": e.message }),
                    "heartbeat_mismatch" => json!({ "ok": false, "heartbeatMismatch": true, "error": e.message }),
                    "emergency_stop_active" => json!({ "ok": false, "blocked": true, "error": e.message }),
                    "ems_read_error" => {
                        merge(json!({ "ok": false, "readError": true, "error": e.message }), Value::Object(Run::write_error_info(&e)))
                    }
                    _ => merge(json!({ "ok": false, "error": e.message }), Value::Object(Run::write_error_info(&e))),
                }
            }
        }
    }

    /// N3 (nur Slave): Takt, in dem der Master den Slave führt (reine Anzeige).
    pub async fn set_driven_regulate_ms(&self, ms: f64) {
        let mut st = self.st.lock().await;
        st.driven_regulate_ms = (ms.is_finite() && ms > 0.0).then(|| dvhub_types::js::math_round(ms));
    }

    /// H-9 (nur Slave): einen nicht geführten Slave einmal auf Stopp setzen und zurücklesen (Node `stopUnowned`).
    pub async fn stop_unowned(&self, reason: &str) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        let Some(conf) = r.current_conf() else { return err_out("sungrow_ems_not_configured") };
        if r.is_slave() && !r.has_override() {
            return json!({ "ok": true, "skipped": true, "reason": "no_second_inverter" });
        }
        r.sync_endpoint(&cfg);
        if r.paused() {
            return blocked_out();
        }
        if r.st.owns {
            return json!({ "ok": true, "skipped": true, "reason": "owned" });
        }
        let mut stage = "read";
        let res: Result<Out, EmsErr> = async {
            let rs = r.read_running_state(&conf).await?;
            if is_sungrow_emergency_charge(Some(rs)) {
                r.publish();
                return Ok(json!({ "ok": false, "emergency": true, "error": "slave_emergency_charge" }));
            }
            r.st.dev = None;
            let dev = r.read_device(&conf).await?;
            if dev.mode == ems_mode::VPP {
                r.set_stop_confirmed(false);
                return Err(r.foreign_mode_error(dev.mode));
            }
            if dev.cmd == ems_cmd::STOP {
                r.set_stop_confirmed(true);
                r.publish();
                return Ok(json!({ "ok": true, "unchanged": true }));
            }
            r.set_stop_confirmed(false);
            let found = r.adoption_found(&dev);
            stage = "write";
            r.write_decision(&conf, &Decision::self_(reason), WriteOpts::default()).await?;
            if reason == "master_entry" || reason == "master_running" {
                let entry = reason == "master_entry";
                let text = if entry {
                    format!("Sungrow Slave: Befehl 0x{:x} ({} W) ohne DVhub-Besitz vor dem Eintritt des Masters auf Stopp gesetzt — er hätte mit dem Eintritt wieder gewirkt.", found.0.cmd, found.0.power_w)
                } else {
                    format!("Sungrow Slave: Befehl 0x{:x} ({} W) ohne DVhub-Besitz im Betrieb gefunden (DVhub führt den Slave nicht) und auf Stopp gesetzt — er lief neben dem Master-Anteil.", found.0.cmd, found.0.power_w)
                };
                r.push_log(
                    if entry { "sungrow_ems_entry_slave_stopped" } else { "sungrow_ems_running_slave_stopped" },
                    json!({ "side": "slave", "found": { "cmd": found.0.cmd, "powerW": found.0.power_w }, "text": text }),
                    Level::Warn,
                );
            } else {
                r.log_adoption(&found, &Decision::stop("stop"));
            }
            r.publish();
            Ok(json!({ "ok": true }))
        }
        .await;
        match res {
            Ok(o) => o,
            Err(e) => {
                r.st.error = Some(e.message.clone());
                r.st.dev = None;
                r.publish();
                let mut o = json!({ "ok": false, "error": e.message, "stage": stage });
                if e.code == "emergency_stop_active" {
                    o["blocked"] = Value::Bool(true);
                }
                if e.code == "foreign_ems_mode" {
                    o["foreign"] = Value::Bool(true);
                }
                o
            }
        }
    }

    /// Slave einmal sicher in Self-consumption (Node `neutralize`, schreibt auch im Not-Halt).
    pub async fn neutralize(&self, reason: &str) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        let Some(conf) = r.current_conf() else {
            if r.st.owns && at(&cfg, &["writeSafety", "ok"]) == Some(&Value::Bool(false)) {
                return json!({ "ok": false, "skipped": true, "sent": false, "reason": "no_write_path", "error": no_write_path_error(&cfg) });
            }
            return json!({ "ok": true, "skipped": true });
        };
        r.sync_endpoint(&cfg);
        if !r.st.owns {
            return json!({ "ok": true, "skipped": true, "reason": "not_owned" });
        }
        r.st.dev = None;
        match r.write_decision(&conf, &Decision::self_(reason), WriteOpts { neutralize: true, ..WriteOpts::default() }).await {
            Ok(_) => {
                r.publish();
                json!({ "ok": true })
            }
            Err(e) => {
                r.st.error = Some(e.message.clone());
                r.publish();
                if e.code == "foreign_ems_mode" {
                    return json!({ "ok": true, "skipped": true, "reason": "foreign_ems_mode" });
                }
                err_out(&e.message)
            }
        }
    }

    /// Freigabe beim Beenden: Slave 0xCC (höchstens [`SHUTDOWN_SLAVE_WAIT`] abgewartet), dann Master Modus 0 (Node
    /// `releaseControl`).
    pub async fn release_control(&self, reason: &str) -> Out {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        let Some(conf) = r.current_conf() else { return json!({ "ok": true, "skipped": true }) };
        r.sync_endpoint(&cfg);
        let mut slave_out = json!({ "ok": true });
        if let Some(s) = r.slave() {
            if reason == "shutdown" {
                // Beim Beenden ist die Zeit begrenzt: antwortet der Slave nicht, läuft seine Rücknahme nebenher weiter,
                // der Master (Forced mode ohne eigenen Rückfall) kommt trotzdem dran.
                let slave = tokio::spawn(async move { s.neutralize("shutdown").await });
                slave_out = match tokio::time::timeout(SHUTDOWN_SLAVE_WAIT, slave).await {
                    Ok(Ok(o)) => o,
                    _ => err_out("Rücknahme nicht bestätigt"),
                };
            } else {
                slave_out = s.neutralize(reason).await;
            }
        }
        with_slave(r.release_own(&conf, reason).await, slave_out)
    }
}

impl Run<'_> {
    /// Rücknahme des eigenen WR (ohne Slave).
    async fn release_own(&mut self, conf: &Value, reason: &str) -> Out {
        let r = self;
        if !r.st.owns {
            return json!({ "ok": true, "skipped": true, "reason": "not_owned" });
        }
        r.st.dev = None;
        match r.write_decision(conf, &Decision::self_(reason), WriteOpts { neutralize: true, ..WriteOpts::default() }).await {
            Ok(_) => {
                r.set_owns(None);
                r.st.target = None;
                r.st.revoked_reason = Some(reason.to_string());
                r.push_log("sungrow_ems_release", json!({ "reason": reason }), Level::Info);
                r.publish();
                json!({ "ok": true })
            }
            Err(e) => {
                r.st.error = Some(e.message.clone());
                r.publish();
                if e.code == "foreign_ems_mode" {
                    return json!({ "ok": true, "skipped": true, "reason": "foreign_ems_mode" });
                }
                err_out(&e.message)
            }
        }
    }
}

pub(crate) fn dev_json(d: &Dev) -> Value {
    json!({ "mode": d.mode, "cmd": d.cmd, "powerW": d.power_w, "at": d.at })
}

/// Restpunkt 1: warum es keinen Schreibweg gibt.
pub(crate) fn no_write_path_error(cfg: &Value) -> String {
    if at(cfg, &["writeSafety", "ok"]) == Some(&Value::Bool(false)) {
        let r = at(cfg, &["writeSafety", "reason"]).and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("config_invalid");
        return format!("config_unsafe_{r}");
    }
    "sungrow_ems_not_configured".into()
}

/// Ergebnis der Slave-Prüfung (Node `ss` in `stopSlaveBeforeTakeover`).
#[derive(Debug, Clone, Default)]
struct SlaveSs {
    ok: bool,
    blocked: bool,
    emergency: bool,
    foreign: bool,
    throttled: bool,
    stage_write: bool,
    error: Option<String>,
}

impl SlaveSs {
    fn from_out(o: &Value) -> Self {
        Self {
            ok: is_true(o.get("ok")),
            blocked: is_true(o.get("blocked")),
            emergency: is_true(o.get("emergency")),
            foreign: is_true(o.get("foreign")),
            throttled: false,
            stage_write: o.get("stage").and_then(Value::as_str) == Some("write"),
            error: o.get("error").and_then(Value::as_str).map(str::to_string),
        }
    }
}

impl Run<'_> {
    pub fn release_pending_any(&self) -> bool {
        self.st.release.is_some() || self.slave().is_some_and(|s| s.release_pending())
    }

    pub fn mark_step(&mut self) {
        self.st.last_step_at = Some(self.mono());
    }

    pub fn due(&self, every_ms: f64) -> bool {
        let Some(last) = self.st.last_step_at else { return true };
        let d = self.mono() - last;
        d < 0.0 || d >= every_ms - TICK_JITTER_MS
    }

    /// Regeltakt (Punkt 2): beim aktiven Regeln adaptiv 1–5 s, sonst der ruhige Profil-Takt.
    pub fn step_every_ms(&mut self) -> f64 {
        let cfg = self.cfg();
        let opts = resolve_sungrow_ems_options(sungrow_ems_conf(&cfg));
        let takt = self.configured_regulate_ms(&cfg);
        if self.st.last_takt_cfg.is_some_and(|l| l != takt) {
            self.st.last_step_at = None;
        }
        self.st.last_takt_cfg = Some(takt);
        if !(self.st.owns && matches!(self.st.own_mode, Some(ems_mode::EXTERNAL | ems_mode::FORCED))) {
            return opts.regulate_every_ms;
        }
        self.adaptive_regulate_ms(&cfg)
    }

    /// Netzlade-Verbot universell (D, MiSpeL).
    pub fn no_grid_charge_force(&self) -> bool {
        let cfg = self.cfg();
        !is_true(at(&cfg, &["optimizer", "allowGridCharge"]))
            || self.st.target.as_ref().is_some_and(|t| t.eos_grid_charge && !is_grid_charge_licensed(&cfg))
            || self.st.target.as_ref().is_some_and(|t| t.no_grid_charge || t.source == "eos_grid_hold")
    }

    /// M25: Einspeisung gesperrt → nur fürs Haus entladen.
    pub fn feed_in_blocked(&self) -> bool {
        let s = self.state();
        let c = |k: &str| at(&s, &["ctrl", k]);
        c("_lastDvFeedIn") == Some(&Value::Bool(false))
            || is_true(c("_dvPartialBlock"))
            || is_true(c("forcedOff"))
            || is_true(c("negativePriceActive"))
    }

    /// M14b/M25: Feldtest „Akku nicht laden“ (selbst-ablaufend).
    pub fn curtailment_battery_hold(&self) -> bool {
        let s = self.state();
        let Some(ct) = at(&s, &["ctrl", "curtailmentTest"]).filter(|c| c.is_object()) else { return false };
        if !is_true(ct.get("blockCharge")) || !is_true(ct.get("active")) {
            return false;
        }
        let remaining = match mono_stamp_of(Some(ct), "untilMono") {
            Some(u) => u - self.mono(),
            None => to_number(ct.get("until")) - self.now() as f64,
        };
        remaining > 0.0
    }

    fn slave_recheck_ms(&self) -> f64 {
        self.opts().device_recheck_ms.max(10000.0)
    }
    fn slave_check_retry_ms(&self) -> f64 {
        self.opts().regulate_every_ms.max(5000.0)
    }

    // --- Frist „Master allein“ (A7) ---------------------------------------------------------------------------

    pub fn end_master_alone(&mut self) {
        let a = &self.st.master_alone;
        if a.since.is_some() || a.active {
            self.st.master_alone = MasterAlone::default();
        }
    }

    fn master_alone_due(&mut self, t: i64) -> bool {
        let m = self.mono();
        let cfg = self.cfg();
        let key = endpoint_key_of(&serde_json::to_value(resolve_second_inverter(&cfg)).unwrap_or(Value::Null));
        let a0 = &self.st.master_alone;
        let fresh = a0.since.is_none()
            || a0.slave_key.as_deref() != Some(key.as_str())
            || (!a0.active && a0.last_at.is_some_and(|l| m - l > ENTRY_DEFERRED_EPISODE_GAP_MS));
        if fresh {
            self.st.master_alone = MasterAlone { since: Some(m), since_wall: Some(t), slave_key: Some(key), ..MasterAlone::default() };
        }
        let a = &mut self.st.master_alone;
        a.last_at = Some(m);
        a.active || m - a.since.unwrap_or(m) >= sungrow_master_alone_after_ms(&cfg)
    }

    fn grant_master_alone(&mut self, kind: &str, ss: &SlaveSs, t: i64) {
        let m = self.mono();
        let cfg = self.cfg();
        let a = &mut self.st.master_alone;
        let first = !a.active;
        if first {
            a.alone_since = Some(m);
            a.alone_since_wall = Some(t);
        }
        a.active = true;
        a.at = Some(t);
        a.error = Some(ss.error.clone().unwrap_or_else(|| "unbekannt".into()));
        if !first && m - a.log_at < ENTRY_DEFERRED_LOG_REPEAT_MS {
            return;
        }
        a.log_at = m;
        let after_min = dvhub_types::js::math_round(sungrow_master_alone_after_ms(&cfg) / 60000.0);
        let since = a.since.unwrap_or(m);
        let waited_min = dvhub_types::js::math_round((m - since) / 60000.0);
        let frist = if after_min > 0.0 { format!("Die Frist von {after_min} min ist abgelaufen") } else { "Frist 0 (sofort)".into() };
        let data = json!({
            "error": a.error, "kind": kind, "since": a.since_wall, "aloneSince": a.alone_since_wall,
            "waitedS": num(dvhub_types::js::math_round((m - since) / 1000.0)), "afterMin": num(after_min),
            "text": format!("Sungrow: Slave seit {waited_min} min nicht auf Stopp bestätigt (nicht erreichbar oder Rücklesung scheitert). {frist} — der Master regelt allein. Ein alter Befehl am Slave kann mitlaufen. DVhub prüft den Slave weiter und stoppt einen solchen Befehl, sobald er antwortet."),
        });
        self.push_log("sungrow_ems_master_alone_slave_unconfirmed", data, Level::Warn);
    }

    /// Master: einen nicht geführten Slave vor Übernahme/Eintritt/im Betrieb auf Stopp bestätigen
    /// (Node `stopSlaveBeforeTakeover(kind, modeValue, t)`). `Err` = nicht bestätigt (Eintritt zurückstellen …).
    pub async fn stop_slave_before_takeover(&mut self, kind: &str, mode_value: u16, t: i64) -> Result<(), EmsErr> {
        let adopt = kind == "adopt";
        let running = kind == "running";
        let Some(slave) = self.slave().filter(|_| !self.is_slave()) else { return Ok(()) };
        if adopt && slave.owns_control() {
            self.end_master_alone();
            return Ok(());
        }
        if !resolve_second_inverter(&self.cfg()).enabled {
            return Ok(());
        }
        let owned = slave.owns_control();
        if owned {
            self.st.slave_foreign_notified = false;
        }
        let mt = self.mono();
        let mut recheck = false;
        if running {
            if owned {
                self.end_master_alone();
                return Ok(());
            }
            if slave.stop_confirmed() {
                self.end_master_alone();
                let last = slave.stop_confirmed_at().max(self.st.slave_recheck_at);
                if mt - last < self.slave_recheck_ms() {
                    return Ok(());
                }
                recheck = true;
                self.st.slave_recheck_at = mt;
            }
        }
        let retry_ms = if self.st.master_alone.active { self.slave_recheck_ms() } else { self.slave_check_retry_ms() };
        let throttled = !adopt && !recheck && self.st.slave_check.failed_at > 0.0 && mt - self.st.slave_check.failed_at < retry_ms;
        let state = self.state();
        let ss = if !adopt && self.paused() {
            SlaveSs { blocked: true, error: Some("emergency_stop_active".into()), ..SlaveSs::default() }
        } else if !adopt && owned && self.st.slave_neutralize_tick == Some(t) {
            SlaveSs { error: Some("slave_not_released".into()), ..SlaveSs::default() }
        } else if !(!adopt && owned)
            && is_sungrow_emergency_charge(
                at(&state, &["sungrowSecond", "runningState"]).and_then(Value::as_u64).and_then(|x| u16::try_from(x & 0xffff).ok()),
            )
        {
            SlaveSs { emergency: true, error: Some("slave_emergency_charge".into()), ..SlaveSs::default() }
        } else if throttled {
            SlaveSs {
                throttled: true,
                error: self.st.slave_check.error.clone(),
                foreign: self.st.slave_check.foreign,
                ..SlaveSs::default()
            }
        } else if !adopt && owned {
            let nr = slave.neutralize("master_entry").await;
            if slave.owns_control() {
                let e = nr.get("error").or_else(|| nr.get("reason")).and_then(Value::as_str).unwrap_or("slave_not_released");
                SlaveSs { error: Some(e.to_string()), ..SlaveSs::default() }
            } else {
                SlaveSs { ok: true, ..SlaveSs::default() }
            }
        } else {
            let reason = if adopt {
                "master_adopted"
            } else if running {
                "master_running"
            } else {
                "master_entry"
            };
            SlaveSs::from_out(&slave.stop_unowned(reason).await)
        };
        if recheck && !ss.ok && !ss.blocked && !ss.foreign && !ss.emergency && !ss.stage_write {
            return Ok(());
        }
        if !adopt && !ss.throttled {
            self.st.slave_check = if ss.ok || ss.emergency || ss.blocked {
                SlaveCheck::default()
            } else {
                SlaveCheck { failed_at: mt, error: Some(ss.error.clone().unwrap_or_else(|| "unbekannt".into())), foreign: ss.foreign }
            };
        }
        if !ss.throttled && !ss.foreign && !ss.blocked {
            self.st.slave_foreign_notified = false;
        }
        if ss.ok {
            self.end_master_alone();
            return Ok(());
        }
        if ss.emergency || ss.foreign {
            if !self.st.master_alone.active {
                self.end_master_alone();
            } else if ss.emergency {
                self.st.master_alone.at = Some(t);
            }
        }
        if ss.blocked {
            self.end_master_alone();
        }
        if running && ss.emergency {
            return Ok(());
        }
        if ss.foreign {
            if !self.st.slave_foreign_notified {
                self.st.slave_foreign_notified = true;
                self.push_log(
                    "sungrow_ems_slave_foreign",
                    json!({ "error": ss.error, "text": "Sungrow: Slave steht unter einem fremden EMS — DVhub fasst ihn nicht an und steuert den Master allein." }),
                    Level::Warn,
                );
            }
            return Ok(());
        }
        if !ss.blocked && !ss.emergency && self.master_alone_due(t) {
            self.grant_master_alone(kind, &ss, t);
            return Ok(());
        }
        let what = if adopt {
            "Übernahme des Modus 2 zurückgestellt".to_string()
        } else if running {
            format!("Rücktritt aus Modus {mode_value}")
        } else {
            format!("Eintritt in Modus {mode_value} zurückgestellt")
        };
        let code = if ss.blocked {
            "emergency_stop_active"
        } else if adopt {
            "adopt_slave_unconfirmed"
        } else if running {
            "running_slave_unconfirmed"
        } else {
            "entry_slave_unconfirmed"
        };
        let mut e = EmsErr::new(code, format!("{what}: Slave nicht auf Stopp bestätigt ({})", ss.error.as_deref().unwrap_or("unbekannt")));
        e.slave_emergency = ss.emergency;
        Err(e)
    }

    /// Warten vor dem Eintritt (Node `entryDeferred`).
    pub fn entry_deferred(&mut self, e: &EmsErr, t: i64, step_back: bool, found_mode: Option<u16>, adopt: bool) -> Out {
        if !self.st.forced_reentry_times.is_empty() && self.st.forced_reentry_tick == Some(t) {
            self.st.forced_reentry_times.pop();
            self.st.forced_reentry_tick = None;
            if let Some((_, c)) = self.st.forced_reentry_causes.pop()
                && c != "blocked"
            {
                self.st.reentry_cause_carry = Some(c);
            }
        }
        self.st.reentry_log_pending = None;
        self.st.error = Some(e.message.clone());
        let wm = self.mono();
        {
            let w = &mut self.st.entry_deferred;
            if w.since_mono.is_none() || wm - w.last_at > ENTRY_DEFERRED_EPISODE_GAP_MS || wm < w.last_at {
                w.since = t;
                w.since_mono = Some(wm);
                w.log_key = None;
                w.log_at = None;
            }
            w.last_at = wm;
        }
        let cfg = self.cfg();
        let alone_after_ms = sungrow_master_alone_after_ms(&cfg);
        let master_alone_at = match self.st.master_alone.since {
            Some(since) if !e.slave_emergency => Some(t + (alone_after_ms - (self.mono() - since)).max(0.0) as i64),
            _ => None,
        };
        let since = self.st.entry_deferred.since;
        let d = if adopt {
            StDecision::new(Decision { mode: "adopt_wait", command: None, power_w: None, reason: "adopt_slave_unconfirmed".into() }, t)
        } else {
            StDecision::new(Decision::self_("entry_slave_unconfirmed"), t)
        };
        self.st.decision =
            Some(d.with("since", Value::from(since)).with("masterAloneAt", master_alone_at.map_or(Value::Null, Value::from)));
        let event = if adopt {
            "sungrow_ems_adopt_deferred"
        } else if step_back {
            "sungrow_ems_slave_unconfirmed_stepback"
        } else {
            "sungrow_ems_entry_deferred"
        };
        let key = format!("{event}|{}", e.message);
        let w = &self.st.entry_deferred;
        if w.log_key.as_deref() != Some(key.as_str()) || w.log_at.is_none_or(|l| wm - l >= ENTRY_DEFERRED_LOG_REPEAT_MS) {
            let waiting_s = dvhub_types::js::math_round((wm - w.since_mono.unwrap_or(wm)) / 1000.0);
            self.st.entry_deferred.log_key = Some(key);
            self.st.entry_deferred.log_at = Some(wm);
            let alone_min = dvhub_types::js::math_round(alone_after_ms / 60000.0);
            let em = e.slave_emergency;
            let text = if adopt {
                format!(
                    "Sungrow: Übernahme des gefundenen Modus 2 zurückgestellt — der Slave ist nicht auf Stopp bestätigt{}. Der vorgefundene Befehl des Masters läuft bis dahin weiter; {}",
                    if em { " (Notladung)" } else { "" },
                    if em {
                        "DVhub übernimmt nach der Notladung.".to_string()
                    } else {
                        format!("ohne Bestätigung übernimmt DVhub nach {alone_min} min Wartezeit mit eigenem Befehl und regelt allein.")
                    }
                )
            } else if step_back && found_mode.is_some() {
                format!(
                    "Sungrow: Eintritt zurückgestellt — der Master stand in Modus {}; DVhub hat ihn mit bekannten Writes in Modus 0 gesetzt (Befehl Stopp), damit kein unbekannter Befehl weiterläuft. Der Slave ist nicht auf Stopp bestätigt{}",
                    found_mode.unwrap_or(0),
                    if em {
                        " (Notladung); DVhub tritt nach der Notladung ein.".to_string()
                    } else {
                        format!(
                            "; DVhub tritt ein, sobald der Stopp bestätigt ist, spätestens nach {alone_min} min Wartezeit (dann regelt der Master allein)."
                        )
                    }
                )
            } else if step_back {
                format!(
                    "Sungrow: Master zurück in Modus 0 — der Slave wird nicht geführt und sein Befehl ist nicht auf Stopp bestätigt. DVhub tritt wieder ein, sobald der Stopp bestätigt ist, spätestens nach {alone_min} min Wartezeit (dann regelt der Master allein)."
                )
            } else if em {
                "Sungrow: Eintritt zurückgestellt — der Slave ist in Notladung und wird danach nicht geführt; sein Befehl würde mit dem Eintritt wieder wirken. Master bleibt in Modus 0, DVhub tritt nach der Notladung ein.".to_string()
            } else {
                format!(
                    "Sungrow: Eintritt zurückgestellt — der Slave ist nicht auf Stopp bestätigt; ein alter Befehl würde mit dem Eintritt wieder wirken. Master bleibt in Modus 0, DVhub versucht es weiter. Ohne Bestätigung regelt der Master nach {alone_min} min Wartezeit allein."
                )
            };
            let mut data = json!({
                "error": e.message, "slaveEmergency": em, "since": since, "waitingS": num(waiting_s),
                "masterAloneAt": master_alone_at, "text": text,
            });
            if let Some(f) = found_mode {
                data["foundMode"] = Value::from(f);
            }
            self.push_log(event, data, Level::Warn);
        }
        self.publish();
        json!({ "ok": false, "deferred": true, "error": e.message })
    }

    /// Rücktritt: Master zurück in Modus 0, dann warten.
    pub async fn step_back_for_slave(&mut self, conf: &Value, ctl: &Control, e: &EmsErr, t: i64, found_mode: Option<u16>) -> Out {
        self.st.split_last = None;
        self.st.external_entered_at = 0.0;
        self.st.dev = None;
        let d = Decision::self_("slave_unconfirmed");
        if let Err(we) = self.write_decision(conf, &d, WriteOpts { mode_value: ctl.mode_value, ..WriteOpts::default() }).await {
            self.st.dev = None;
            if we.code == "emergency_stop_active" {
                self.publish();
                return blocked_out();
            }
            self.st.error = Some(we.message.clone());
            self.log_once(&we.message.clone(), "sungrow_ems_error", json!({ "error": we.message, "decision": d.to_json() }), Level::Warn);
            self.publish();
            return err_out(&we.message);
        }
        self.entry_deferred(e, t, true, found_mode, false)
    }

    /// Zurückgestellter Eintritt: einen gefundenen Modus ≠ 0 vorher mit bekannten Writes verlassen.
    pub async fn defer_entry(&mut self, conf: &Value, ctl: &Control, e: &EmsErr, t: i64, mode_seen: Option<u16>) -> Out {
        if let Some(m) = mode_seen.filter(|m| *m != ems_mode::SELF) {
            return self.step_back_for_slave(conf, ctl, e, t, Some(m)).await;
        }
        self.entry_deferred(e, t, false, None, false)
    }

    /// Beide WR sicher in Self-consumption (Split-Abbruch), Merker erst nach bestätigter Rückgabe ab.
    pub async fn neutralize_both(&mut self, reason: &str) {
        let mut master_safe = false;
        self.st.dev = None;
        if let Some(conf) = self.current_conf() {
            let mut untouched = false;
            let mut ok = true;
            if !self.st.owns {
                match self.read_device(&conf).await {
                    Ok(dev) => untouched = !self.own_wrote_mode(dev.mode, Some(&dev)),
                    Err(_) => ok = false,
                }
            }
            if ok
                && !untouched
                && self
                    .write_decision(&conf, &Decision::self_(reason), WriteOpts { neutralize: true, ..WriteOpts::default() })
                    .await
                    .is_ok()
            {
                master_safe = true;
            }
        }
        if let Some(s) = self.slave() {
            let _ = s.neutralize(reason).await;
        }
        self.st.revoked_reason = Some(reason.to_string());
        if master_safe {
            self.set_owns(None);
            self.st.target = None;
        }
    }

    /// Ein Takt (Node `step({ reason })`).
    pub async fn step(&mut self, reason: &str) -> Out {
        let cfg = self.cfg();
        let Some(conf) = self.current_conf() else { return err_out("sungrow_ems_not_configured") };
        self.sync_endpoint(&cfg);
        if self.paused() {
            return blocked_out();
        }
        if self.release_pending_any() {
            self.publish();
            return release_pending_result();
        }
        let state = self.state();
        if let Some(g) = self.device_gate(&cfg, &state) {
            self.st.error = Some(g.to_string());
            self.publish();
            return err_out(g);
        }
        let opts = resolve_sungrow_ems_options(Some(&conf));
        let ctl = resolve_sungrow_control(&cfg);
        let t = self.now();
        self.mark_step();
        self.sync_heartbeat_config(&ctl);
        let mono = self.mono();
        let target_fresh = self.st.target.as_ref().is_some_and(|tg| mono - tg.mono_at <= opts.target_max_age_ms);
        let tel = self.telemetry(&cfg, &state, opts.telemetry_max_age_ms);
        let second = second_telemetry(&state, &cfg, t, opts.telemetry_max_age_ms, mono);
        let (max_charge_cap, max_discharge_cap) = power_caps(&cfg, &state, &opts, &second);
        if ctl.mode_value == ems_mode::FORCED {
            let out = self.step_forced(&conf, &ctl, &opts, reason, t, target_fresh, max_charge_cap, max_discharge_cap, tel, second).await;
            self.note_applied(&out, opts.step_w);
            return out;
        }
        let mut decision = self.initial_decision(target_fresh, max_charge_cap, max_discharge_cap, &tel, &opts);
        self.hold_power(&mut decision, &tel, &cfg);
        let mut master_mode_seen: Option<u16> = None;
        let res = self.step_run(&conf, &ctl, &opts, reason, t, &second, &mut decision, &mut master_mode_seen).await;
        let out = match res {
            Ok(o) => o,
            Err(e) => self.step_error(e, &conf, &ctl, t, master_mode_seen, &decision, false).await,
        };
        self.note_applied(&out, opts.step_w);
        out
    }

    /// Ändert sich die Herzschlag-Einstellung, wird die External-EMS-Sperre zurückgesetzt.
    fn sync_heartbeat_config(&mut self, ctl: &Control) {
        let hb_sig = format!(
            "{}:{}:{}",
            ctl.heartbeat_timeout_s,
            ctl.heartbeat_write_fc.map_or_else(|| "auto".to_string(), |f| f.to_string()),
            ctl.accept_device_heartbeat_s
        );
        if self.st.hb_cfg_sig.as_ref().is_some_and(|s| *s != hb_sig) {
            self.st.hb = Hb::fresh();
            self.push_log(
                "sungrow_ems_heartbeat_config_changed",
                json!({ "text": "Herzschlag-Einstellung geändert — External-EMS-Sperre zurückgesetzt, neuer Versuch." }),
                Level::Info,
            );
        }
        self.st.hb_cfg_sig = Some(hb_sig);
    }

    /// Entscheidung aus dem frischen Sollwert, sonst Rückfall in den Eigenverbrauch mit Begründung.
    fn initial_decision(
        &self,
        target_fresh: bool,
        max_charge_cap: Option<f64>,
        max_discharge_cap: Option<f64>,
        tel: &Telemetry,
        opts: &crate::sungrow::EmsOptions,
    ) -> Decision {
        if target_fresh {
            let tg = self.st.target.clone().unwrap_or_else(unreachable_target);
            decide_ems_command(&DecideIn {
                setpoint_w: Some(tg.setpoint_w),
                grid_import_w: tel.grid_import_w,
                battery_w: tel.battery_w,
                pv_w: tel.pv_w,
                load_w: tel.load_w,
                max_charge_w: max_charge_cap,
                max_discharge_w: max_discharge_cap,
                band_w: opts.band_w,
                gain: opts.gain,
                min_power_w: opts.min_power_w,
                no_grid_charge: self.no_grid_charge_force(),
                discharge_load_only: self.feed_in_blocked(),
                ..DecideIn::default()
            })
        } else {
            Decision::self_(if self.st.target.is_some() {
                "target_expired"
            } else if self.st.revoked_reason.is_some() {
                "revoked"
            } else {
                "no_setpoint"
            })
        }
    }

    /// Rumpf des External-/Self-Takts: liest das Gerät, prüft Fremdmodus, Rückfälle und Herzschlag, schreibt die
    /// Entscheidung. `Err` geht an `step_error`.
    #[allow(clippy::too_many_arguments)]
    async fn step_run(
        &mut self,
        conf: &Value,
        ctl: &Control,
        opts: &crate::sungrow::EmsOptions,
        reason: &str,
        t: i64,
        second: &Option<SecondTel>,
        decision: &mut Decision,
        master_mode_seen: &mut Option<u16>,
    ) -> Result<Out, EmsErr> {
        if ctl.mode == "external" && decision.mode == "forced" && !self.heartbeat_supported(conf).await? {
            if !self.st.owns {
                self.st.decision = Some(
                    StDecision::new(decision.clone(), t)
                        .with("trigger", Value::from(reason))
                        .with("blockedBy", Value::from("heartbeat_unsupported")),
                );
                self.st.error = Some("sungrow_heartbeat_unsupported".into());
                self.publish();
                return Ok(err_out("sungrow_heartbeat_unsupported"));
            }
            *decision = Decision::self_("heartbeat_unsupported");
        }
        if self.st.owns && self.st.own_mode != Some(ctl.mode_value) && decision.mode == "forced" {
            *decision = Decision::self_("mode_switch");
        }
        self.st.decision = Some(StDecision::new(decision.clone(), t).with("trigger", Value::from(reason)));
        let owns_external = self.plan_mode_budget(ctl, decision, reason, t);
        let device_timeout_s = f64::from(ctl.heartbeat_timeout_s.min(self.st.sent_timeout_s.unwrap_or(ctl.heartbeat_timeout_s)));
        let gap = owns_external
            && decision.mode == "forced"
            && (self.st.last_heartbeat_mono == 0.0 || self.mono() - self.st.last_heartbeat_mono > device_timeout_s * 1000.0);
        if gap {
            self.st.dev = None;
            let lh = self.st.last_heartbeat_at;
            self.log_once(
                &lh.to_string(),
                "sungrow_ems_heartbeat_gap",
                json!({ "lastHeartbeatAt": if lh != 0 { Value::from(lh) } else { Value::Null }, "timeoutS": ctl.heartbeat_timeout_s }),
                Level::Warn,
            );
        }
        let cached = if owns_external { None } else { self.dev_cached(opts.device_recheck_ms) };
        let dev = match cached {
            Some(d) => d,
            None => self.read_device(conf).await?,
        };
        *master_mode_seen = Some(dev.mode);
        if self.is_foreign_mode(dev.mode, Some(&dev)) {
            return Err(self.foreign_mode_error(dev.mode));
        }
        if let Some(out) = self.device_fallback_gate(owns_external, decision, &dev, gap, t) {
            return Ok(out);
        }
        if owns_external && !gap && decision.mode == "forced" && dev.mode == ems_mode::EXTERNAL {
            self.keepalive_external(conf, ctl, &dev).await?;
        }
        if decision.mode != "forced" {
            self.st.external_entered_at = 0.0;
        }
        if self.slave().is_some()
            && let Some(sec) = second.clone()
        {
            return Ok(self.step_split(conf, ctl, decision, gap, &sec, reason, t, opts).await);
        }
        if let Some(s) = self.slave() {
            self.st.slave_neutralize_tick = Some(t);
            let _ = s.neutralize("slave_telemetry_lost").await;
        }
        if decision.mode == "forced" && self.st.owns && self.st.own_mode == Some(ctl.mode_value) && dev.mode == ctl.mode_value {
            self.stop_slave_before_takeover("running", ctl.mode_value, t).await?;
        }
        let tol = if decision.mode == "forced" { opts.step_w } else { 0.0 };
        if !gap && ems_matches(Some(&dev), decision, tol, ctl.mode_value, false) {
            if decision.mode == "self" {
                self.set_owns(None);
            }
            self.st.error = None;
            self.publish();
            return Ok(json!({ "ok": true, "unchanged": true, "decision": decision.to_json() }));
        }
        if decision.mode == "forced" && dev.mode != ctl.mode_value {
            self.stop_slave_before_takeover("entry", ctl.mode_value, t).await?;
        }
        let back = self.write_decision(conf, decision, WriteOpts { force_all: gap, ..WriteOpts::from_ctl(ctl) }).await?;
        if decision.mode == "forced" {
            self.st.last_keepalive_at = self.mono();
            if ctl.mode_value == ems_mode::EXTERNAL && self.st.external_entered_at == 0.0 {
                self.st.external_entered_at = self.mono();
            }
        }
        self.st.error = None;
        self.st.log_keys.clear();
        self.log_write(ctl, decision, reason, &back);
        self.publish();
        Ok(json!({ "ok": true, "decision": decision.to_json() }))
    }

    /// Moduswechsel-Budget und Überbrückung: im External-Betrieb hält ein kurzer Leerlauf den Modus, ist das Tagesbudget
    /// (13050, höchstens 20 Wechsel) aufgebraucht, bleibt der WR im aktuellen Modus. Liefert, ob External-EMS gehalten wird.
    fn plan_mode_budget(&mut self, ctl: &Control, decision: &mut Decision, reason: &str, t: i64) -> bool {
        let owns_external = self.st.owns && self.st.own_mode == Some(ems_mode::EXTERNAL);
        let bridgeable_self = decision.mode == "self" && matches!(decision.reason.as_str(), "band" | "target_expired" | "no_setpoint");
        let mode_budget_out = self.mode_budget_left() <= 0;
        if owns_external && ctl.mode_value == ems_mode::EXTERNAL && bridgeable_self {
            if self.st.self_bridge_since == 0.0 {
                self.st.self_bridge_since = self.mono();
            }
            let hold = mode_budget_out;
            if hold || self.mono() - self.st.self_bridge_since < SELF_RELEASE_MS {
                *decision = Decision::stop(if hold { "mode_budget_hold" } else { "bridge_idle" });
                self.st.decision = Some(StDecision::new(decision.clone(), t).with("trigger", Value::from(reason)));
                if hold {
                    let wt = MODE_WRITES_PER_DAY - self.mode_budget_left();
                    self.log_once("mode-budget", "sungrow_ems_mode_budget", json!({ "writesToday": wt, "text": "Sungrow: Tagesbudget für Moduswechsel (13050, ≤20) erreicht — DVhub bleibt bis Mitternacht im aktuellen Modus (Akku 0 W statt Eigenverbrauch)." }), Level::Warn);
                }
            }
        } else {
            self.st.self_bridge_since = 0.0;
            if mode_budget_out && decision.mode == "forced" && !self.st.owns {
                *decision = Decision::self_("mode_budget");
                self.st.decision = Some(StDecision::new(decision.clone(), t).with("trigger", Value::from(reason)));
                let wt = MODE_WRITES_PER_DAY - self.mode_budget_left();
                self.log_once("mode-budget", "sungrow_ems_mode_budget", json!({ "writesToday": wt, "text": "Sungrow: Tagesbudget für Moduswechsel (13050, ≤20) erreicht — DVhub bleibt bis Mitternacht im Eigenverbrauch (keine neue Lade-/Entlade-Vorgabe an den WR)." }), Level::Warn);
            }
        }
        owns_external
    }

    /// Fällt der WR selbst aus External EMS zurück, wird gezählt; zu viele Rückfälle, eine laufende Abkühlzeit und die
    /// Wartezeit nach einem Rückfall halten den Takt an. `Some(out)`: Takt endet mit diesem Ergebnis.
    fn device_fallback_gate(&mut self, owns_external: bool, decision: &Decision, dev: &Dev, gap: bool, t: i64) -> Option<Out> {
        if owns_external && decision.mode == "forced" && dev.mode == ems_mode::SELF && self.st.external_entered_at != 0.0 && !gap {
            let fm = self.mono();
            let after_s = dvhub_types::js::math_round((fm - self.st.external_entered_at) / 1000.0);
            if after_s > 0.0 {
                self.st.last_fallback_after_s = after_s;
            }
            self.st.last_fallback_at = fm;
            self.st.fallback_times.push(fm);
            self.st.fallback_times.retain(|x| fm - *x < 60000.0);
            let c60 = self.st.fallback_times.len();
            self.log_once(
                &crate::sungrow::util::js_num_text(after_s),
                "sungrow_ems_device_fallback",
                json!({ "afterS": num(after_s), "side": "master", "count60s": c60 }),
                Level::Warn,
            );
            self.st.external_entered_at = 0.0;
            self.st.last_keepalive_at = 0.0;
            if c60 > 3 {
                self.st.fallback_cooldown_until = fm + FALLBACK_COOLDOWN_MS;
                self.st.decision = Some(StDecision::new(Decision::self_("device_fallback_rate"), t));
                self.log_once("rate", "sungrow_ems_device_fallback_rate", json!({ "text": "Sungrow fällt wiederholt selbst aus External EMS zurück (>3/min) — DVhub steuert vorerst nicht; Keepalive-Register (sungrow.keepaliveRegister) oder Firmware prüfen." }), Level::Warn);
                self.publish();
                return Some(err_out("device_fallback_rate"));
            }
        }
        if owns_external
            && decision.mode == "forced"
            && self.st.fallback_cooldown_until != 0.0
            && self.mono() < self.st.fallback_cooldown_until
        {
            self.st.decision = Some(StDecision::new(Decision::self_("device_fallback_rate"), t));
            self.publish();
            return Some(err_out("device_fallback_rate"));
        }
        if owns_external
            && decision.mode == "forced"
            && self.st.last_fallback_at != 0.0
            && self.mono() - self.st.last_fallback_at < REENTRY_AFTER_FALLBACK_MS
        {
            self.st.decision = Some(StDecision::new(Decision::self_("fallback_reentry_wait"), t));
            self.publish();
            return Some(json!({ "ok": false, "error": "fallback_reentry_wait", "wait": true }));
        }
        None
    }

    /// Hält External EMS am Leben: Herzschlag-Register (13080) und/oder Keepalive über die Leistungs-Vorgabe (13052).
    async fn keepalive_external(&mut self, conf: &Value, ctl: &Control, dev: &Dev) -> Result<(), EmsErr> {
        if self.st.external_entered_at == 0.0 {
            self.st.external_entered_at = self.mono();
        }
        let reg = ctl.keepalive_register;
        if (reg == "13080" || reg == "both") && !self.st.hb.device_managed {
            let fc = self.st.hb.working_fc.unwrap_or(6);
            self.submit_reg(conf, HEARTBEAT_ADDR, ctl.heartbeat_timeout_s, SubmitOpts { fc, keepalive: true, ..SubmitOpts::default() })
                .await?;
            self.st.sent_timeout_s = Some(ctl.heartbeat_timeout_s);
            self.mark_heartbeat();
        }
        if reg == "13052" || reg == "both" || self.st.hb.device_managed {
            let fallback_ms = if self.st.last_fallback_after_s > 0.0 {
                self.st.last_fallback_after_s * 1000.0
            } else {
                f64::from(ctl.heartbeat_timeout_s) * 1000.0
            };
            let ka_every = 10000.0_f64.min(3000.0_f64.max((fallback_ms / 3.0).floor()));
            let m = self.mono();
            if self.st.last_keepalive_at == 0.0
                || m - self.st.last_keepalive_at >= ka_every - TICK_JITTER_MS
                || m < self.st.last_keepalive_at
            {
                self.submit_reg(conf, EMS_POWER_ADDR, dev.power_w, SubmitOpts { keepalive: true, ..SubmitOpts::default() }).await?;
                self.st.last_keepalive_at = self.mono();
                if self.st.hb.device_managed {
                    self.mark_heartbeat();
                }
            }
        }
        Ok(())
    }

    fn log_write(&self, ctl: &Control, d: &Decision, trigger: &str, back: &Dev) {
        let tg = self.st.target.as_ref();
        self.push_log(
            "sungrow_ems_write",
            json!({
                "setpointW": tg.map_or(Value::Null, |t| num(t.setpoint_w)), "source": tg.map(|t| t.source.clone()), "controlMode": ctl.mode,
                "mode": d.mode, "command": d.command, "powerW": opt(d.power_w),
                "reason": d.reason, "trigger": trigger, "readback": { "mode": back.mode, "cmd": back.cmd, "powerW": back.power_w },
            }),
            Level::Info,
        );
    }

    /// Gemeinsamer Fehlerzweig von `step` (External) und `stepForced`.
    #[allow(clippy::too_many_arguments)]
    async fn step_error(
        &mut self,
        e: EmsErr,
        conf: &Value,
        ctl: &Control,
        t: i64,
        mode_seen: Option<u16>,
        d: &Decision,
        forced: bool,
    ) -> Out {
        self.st.error = Some(e.message.clone());
        match e.code {
            "foreign_ems_mode" => {
                let text = if forced {
                    "Sungrow steht im External-EMS-/VPP-Modus eines anderen Systems — DVhub schreibt nichts"
                } else {
                    "Sungrow steht im externen EMS-/VPP-Modus eines anderen Systems — DVhub schreibt nichts"
                };
                let m = e.mode.unwrap_or(0);
                self.log_once(&m.to_string(), "sungrow_ems_foreign_mode", json!({ "mode": m, "text": text }), Level::Warn);
            }
            "emergency_stop_active" => {
                self.st.dev = None;
                self.publish();
                return blocked_out();
            }
            "entry_slave_unconfirmed" => return self.defer_entry(conf, ctl, &e, t, mode_seen).await,
            "running_slave_unconfirmed" => return self.step_back_for_slave(conf, ctl, &e, t, None).await,
            "adopt_slave_unconfirmed" if forced => {
                self.st.dev = None;
                return self.entry_deferred(&e, t, false, None, true);
            }
            "ems_read_error" => {
                self.st.dev = None;
                self.log_once(
                    &e.message.clone(),
                    "sungrow_ems_read_error",
                    json!({ "error": e.message, "decision": d.to_json() }),
                    Level::Warn,
                );
                self.publish();
                return json!({ "ok": false, "readError": true, "error": e.message });
            }
            "heartbeat_mismatch" if !forced => {
                self.st.target = None;
                self.st.revoked_reason = Some("heartbeat_mismatch".into());
                self.st.decision = Some(StDecision::new(Decision::self_("heartbeat_mismatch"), self.now()));
                self.publish();
                return json!({ "ok": false, "readError": true, "error": e.message });
            }
            _ => {
                self.st.dev = None;
                let ev = if e.code == "readback_mismatch" { "sungrow_ems_readback_mismatch" } else { "sungrow_ems_error" };
                self.log_once(&e.message.clone(), ev, json!({ "error": e.message, "decision": d.to_json() }), Level::Warn);
            }
        }
        self.publish();
        err_out(&e.message)
    }

    /// Dauer-Forced-Split (Node `stepForced`).
    #[allow(clippy::too_many_arguments)]
    async fn step_forced(
        &mut self,
        conf: &Value,
        ctl: &Control,
        opts: &crate::sungrow::EmsOptions,
        reason: &str,
        t: i64,
        target_fresh: bool,
        max_charge_cap: Option<f64>,
        max_discharge_cap: Option<f64>,
        tel: Telemetry,
        second: Option<SecondTel>,
    ) -> Out {
        self.st.reentry_log_pending = None;
        // Reihenfolge wie Node: Netzlade-Verbot vor Konfiguration und Zustand lesen (beide lesen die Konfiguration
        // je für sich; ein Wechsel dazwischen soll dieselbe Mischung ergeben wie bisher).
        let no_grid_charge_now = self.no_grid_charge_force();
        let cfg = self.cfg();
        let state = self.state();
        let (mut decision, charge_blocked) =
            self.forced_decision(&cfg, &state, no_grid_charge_now, opts, target_fresh, max_charge_cap, max_discharge_cap, &tel, &second);
        let owns_forced = self.st.owns && self.st.own_mode == Some(ems_mode::FORCED);
        if self.st.owns && self.st.own_mode != Some(ems_mode::FORCED) {
            decision = Decision::self_("mode_switch");
        }
        let mut hold_fallback: Option<Decision> = None;
        if charge_blocked && owns_forced && decision.mode == "self" {
            hold_fallback = Some(decision.clone());
            decision = Decision::stop("charge_blocked_hold");
        }
        if self.st.startup_reset_pending && owns_forced && decision.mode == "forced" {
            decision = Decision::stop("startup_reset");
            self.st.startup_reset_pending = false;
            self.log_once(
                "startup-reset",
                "sungrow_ems_startup_reset",
                json!({ "text": "Sungrow: nach Neustart mit Forced-Merker den Akku-Befehl einmal auf 0xCC zurückgesetzt (Modus 2 bleibt), bevor neu geregelt wird." }),
                Level::Info,
            );
        } else if self.st.startup_reset_pending && decision.mode == "self" {
            self.st.startup_reset_pending = false;
        }
        self.hold_power(&mut decision, &tel, &cfg);
        self.st.decision = Some(StDecision::new(decision.clone(), t).with("trigger", Value::from(reason)));
        self.st.self_bridge_since = 0.0;
        self.st.external_entered_at = 0.0;
        let mut master_mode_seen = None;
        let res = self
            .forced_run(conf, ctl, opts, &cfg, reason, t, &second, &mut decision, hold_fallback, owns_forced, &mut master_mode_seen)
            .await;
        match res {
            Ok(o) => o,
            Err(e) => self.step_error(e, conf, ctl, t, master_mode_seen, &decision, true).await,
        }
    }

    /// Dauer-Forced: Entscheidung aus Sollwert, Netzgrenze und (ohne Split) SoC-Boden. Liefert auch, ob „Akku nicht
    /// laden“ gilt.
    #[allow(clippy::too_many_arguments)]
    fn forced_decision(
        &self,
        cfg: &Value,
        state: &Value,
        no_grid_charge_now: bool,
        opts: &crate::sungrow::EmsOptions,
        target_fresh: bool,
        max_charge_cap: Option<f64>,
        max_discharge_cap: Option<f64>,
        tel: &Telemetry,
        second: &Option<SecondTel>,
    ) -> (Decision, bool) {
        let dev_obj = at(state, &["victron", "device"]).cloned().unwrap_or(Value::Null);
        let dmin = crate::sungrow::opt_num(dev_obj.get("minSocPctDevice"));
        let dmax = crate::sungrow::opt_num(dev_obj.get("maxSocPctDevice"));
        let hard = num_default(at(cfg, &["optimizer", "hardFloorSocPct"]), 5.0);
        let floor_soc = sungrow_discharge_floor_pct(Some(hard), dmin, Some(sungrow_soc_floor_buffer_pct(cfg)));
        let soc_raw = at(state, &["victron", "sungrowMasterSocPct"])
            .filter(|v| !v.is_null())
            .or_else(|| at(state, &["victron", "soc"]).filter(|v| !v.is_null()));
        let soc = sungrow_real_soc_pct(crate::sungrow::opt_num(soc_raw), dmin, dmax);
        let is_split = self.slave().is_some() && second.is_some();
        let export_blocked = self.feed_in_blocked();
        let charge_blocked = self.curtailment_battery_hold();
        let grid_limit = grid_limit_w(cfg);
        let regulate = |s: f64| {
            let sp = match grid_limit {
                Some(g) if s.is_finite() && s > g => g,
                _ => s,
            };
            decide_ems_command(&DecideIn {
                setpoint_w: Some(sp),
                grid_import_w: tel.grid_import_w,
                battery_w: tel.battery_w,
                pv_w: tel.pv_w,
                load_w: tel.load_w,
                max_charge_w: max_charge_cap,
                max_discharge_w: max_discharge_cap,
                band_w: 0.0,
                gain: opts.gain,
                min_power_w: opts.min_power_w,
                no_grid_charge: no_grid_charge_now,
                forced: true,
                soc_pct: if is_split { None } else { soc },
                floor_soc_pct: if is_split { None } else { Some(floor_soc) },
                discharge_load_only: export_blocked || charge_blocked,
                no_charge: charge_blocked,
            })
        };
        let target = self.st.target.clone();
        let decision = match (&target, target_fresh) {
            (Some(tg), true) if tg.release_for_floor => Decision::self_("discharge_floor_release"),
            (Some(tg), true) => regulate(tg.setpoint_w),
            (Some(_), false) => Decision::self_("target_expired"),
            (None, _) => {
                let dflt = to_number(at(cfg, &["schedule", "defaultGridSetpointW"]));
                regulate(if dflt.is_finite() { dflt } else { 0.0 })
            }
        };
        (decision, charge_blocked)
    }

    /// Rumpf des Dauer-Forced-Takts: Gerät lesen, Fremdmodus, „Akku nicht laden“-Halten, Wiedereintritts-Zähler, Split,
    /// Schreiben. `Err` geht an `step_error`.
    #[allow(clippy::too_many_arguments)]
    async fn forced_run(
        &mut self,
        conf: &Value,
        ctl: &Control,
        opts: &crate::sungrow::EmsOptions,
        cfg: &Value,
        reason: &str,
        t: i64,
        second: &Option<SecondTel>,
        decision: &mut Decision,
        hold_fallback: Option<Decision>,
        owns_forced: bool,
        master_mode_seen: &mut Option<u16>,
    ) -> Result<Out, EmsErr> {
        let dev = match self.dev_cached(opts.device_recheck_ms) {
            Some(d) => d,
            None => self.read_device(conf).await?,
        };
        *master_mode_seen = Some(dev.mode);
        if self.is_foreign_mode(dev.mode, Some(&dev)) {
            return Err(self.foreign_mode_error(dev.mode));
        }
        if let Some(hf) = hold_fallback.clone() {
            let mut slave_stopped = true;
            if let Some(s) = self.slave().filter(|_| resolve_second_inverter(cfg).enabled) {
                s.set_driven_regulate_ms(self.adaptive_regulate_ms(cfg)).await;
                let sr = s.apply_direct_command(&Decision::stop("charge_blocked_hold"), Some(ctl)).await;
                slave_stopped = is_true(sr.get("ok"));
            }
            if !slave_stopped {
                self.log_once(
                    "hold-slave",
                    "sungrow_ems_charge_hold_slave_unconfirmed",
                    json!({ "reason": hf.reason, "text": "Sungrow: „Akku nicht laden\" — der Slave bestätigt den Stopp nicht, deshalb Rückfall in Modus 0 statt Halten in Modus 2." }),
                    Level::Warn,
                );
                *decision = hf;
                self.st.decision = Some(StDecision::new(decision.clone(), t).with("trigger", Value::from(reason)));
            }
        }
        if owns_forced && decision.mode == "forced" && dev.mode == ems_mode::SELF {
            let rm = self.mono();
            let was_blocked = self.st.forced_reentry_times.iter().filter(|x| rm - **x < 3_600_000.0).count() > FORCED_REENTRY_MAX_PER_HOUR;
            let mut cause = "blocked".to_string();
            if !was_blocked {
                // SG-1 a: ohne Box-Watchdog keine Rücknahme-Meldungen → Ursache „unbekannt“ (bzw. die mitgenommene).
                cause = self.st.reentry_cause_carry.take().unwrap_or_else(|| "unknown".into());
                self.st.last_fallback_cause = Some((cause.clone(), t));
            }
            self.st.forced_reentry_times.push(rm);
            self.st.forced_reentry_times.retain(|x| rm - *x < 3_600_000.0);
            self.st.forced_reentry_causes.push((rm, cause.clone()));
            self.st.forced_reentry_causes.retain(|(x, _)| rm - *x < 3_600_000.0);
            self.st.forced_reentry_tick = Some(t);
            let n = self.st.forced_reentry_times.len();
            if n > FORCED_REENTRY_MAX_PER_HOUR {
                self.st.decision = Some(StDecision::new(Decision::self_("reentry_rate"), t));
                let mut causes: BTreeMap<&str, usize> = BTreeMap::new();
                for (_, c) in &self.st.forced_reentry_causes {
                    let k = match c.as_str() {
                        "watchdog" => "watchdog",
                        "probable" => "probable",
                        "blocked" => "blocked",
                        _ => "unknown",
                    };
                    *causes.entry(k).or_insert(0) += 1;
                }
                let cj = json!({ "watchdog": causes.get("watchdog").copied().unwrap_or(0), "probable": causes.get("probable").copied().unwrap_or(0), "unknown": causes.get("unknown").copied().unwrap_or(0), "blocked": causes.get("blocked").copied().unwrap_or(0) });
                let text = reentry_rate_text(n, &causes);
                self.log_reentry("reentry-rate", "sungrow_ems_reentry_rate", json!({ "count1h": n, "causes": cj, "text": text }));
                self.publish();
                return Ok(err_out("reentry_rate"));
            }
            self.st.reentry_log_pending = Some(ReentryPending { count: n, cause });
        }
        // SG-1 a: kein Lebenszeichen für einen Box-Watchdog (Node `touchForcedHeartbeat` ohne Pfad = nichts).
        if self.slave().is_some()
            && let Some(sec) = second.clone()
        {
            return Ok(self.step_split(conf, ctl, decision, false, &sec, reason, t, opts).await);
        }
        if let Some(s) = self.slave() {
            self.st.slave_neutralize_tick = Some(t);
            let _ = s.neutralize("slave_telemetry_lost").await;
        }
        if decision.mode == "self" {
            if ems_matches(Some(&dev), decision, 0.0, ctl.mode_value, false) {
                self.st.error = None;
                self.publish();
                return Ok(json!({ "ok": true, "unchanged": true, "decision": decision.to_json() }));
            }
            self.write_decision(conf, decision, WriteOpts { mode_value: ctl.mode_value, ..WriteOpts::default() }).await?;
            self.set_owns(None);
            self.st.error = None;
            self.publish();
            return Ok(json!({ "ok": true, "decision": decision.to_json() }));
        }
        let adopt = self.needs_adoption(Some(&dev), decision, ctl.mode_value);
        if !adopt && dev.mode == ctl.mode_value {
            self.stop_slave_before_takeover("running", ctl.mode_value, t).await?;
        }
        if !adopt && ems_matches(Some(&dev), decision, opts.step_w, ctl.mode_value, false) {
            self.st.error = None;
            self.publish();
            return Ok(json!({ "ok": true, "unchanged": true, "decision": decision.to_json() }));
        }
        if adopt {
            self.stop_slave_before_takeover("adopt", ctl.mode_value, t).await?;
        } else if dev.mode != ctl.mode_value {
            self.stop_slave_before_takeover("entry", ctl.mode_value, t).await?;
        }
        let found = adopt.then(|| self.adoption_found(&dev));
        let back = self.write_decision(conf, decision, WriteOpts { mode_value: ctl.mode_value, adopt, ..WriteOpts::default() }).await?;
        if let Some(f) = found {
            self.log_adoption(&f, decision);
        }
        self.st.error = None;
        self.st.log_keys.clear();
        self.log_write(ctl, decision, reason, &back);
        self.publish();
        Ok(json!({ "ok": true, "decision": decision.to_json() }))
    }
}

/// Obergrenzen für Laden und Entladen: kleinster positiver Wert aus Gerät, Betreiber, Summe der Anlagenwerte (und
/// Netzgrenze beim Laden).
fn power_caps(cfg: &Value, state: &Value, opts: &crate::sungrow::EmsOptions, second: &Option<SecondTel>) -> (Option<f64>, Option<f64>) {
    let master_bdc = opt_pos(at(state, &["victron", "device", "bdcRatedW"]));
    let bdc = match (second.as_ref().and_then(|s| s.bdc_rated_w), master_bdc) {
        (Some(s), Some(m)) => Some(m + s),
        _ => master_bdc,
    };
    let operator_max = opt_pos(at(cfg, &["sungrow", "maxPowerW"]));
    let n0 = |p: &[&str]| crate::sungrow::util::num_or0(at(cfg, p));
    let has_second = second.is_some();
    let sum_charge = n0(&["optimizer", "maxChargeW"]) + if has_second { n0(&["sungrow", "secondInverter", "maxChargeW"]) } else { 0.0 };
    let sum_discharge =
        n0(&["optimizer", "maxDischargeW"]) + if has_second { n0(&["sungrow", "secondInverter", "maxDischargeW"]) } else { 0.0 };
    let grid_limit = grid_limit_w(cfg);
    let cap_for = |sum: f64, extra: Option<f64>| {
        [bdc, opts.max_power_w, operator_max, Some(sum), extra]
            .into_iter()
            .flatten()
            .filter(|x| *x > 0.0)
            .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |a| a.min(x))))
    };
    let max_charge_cap = cap_for(sum_charge, grid_limit);
    let max_discharge_cap = cap_for(sum_discharge, None);
    (max_charge_cap, max_discharge_cap)
}

fn unreachable_target() -> Target {
    Target {
        setpoint_w: f64::NAN,
        source: String::new(),
        at: 0,
        mono_at: 0.0,
        no_grid_charge: false,
        release_for_floor: false,
        eos_grid_charge: false,
    }
}

fn opt_pos(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v);
    (n.is_finite() && n != 0.0 && n > 0.0).then_some(n)
}

fn num_default(v: Option<&Value>, d: f64) -> f64 {
    match v {
        None | Some(Value::Null) => d,
        x => to_number(x),
    }
}

/// `gridConnection.limitKw` in W, oder `None`.
pub(crate) fn grid_limit_w(cfg: &Value) -> Option<f64> {
    let k = to_number(at(cfg, &["gridConnection", "limitKw"]));
    (k > 0.0).then_some(k * 1000.0)
}

/// Node `isGridChargeLicensed(cfg)` (`grid-storage.js`).
pub(crate) fn is_grid_charge_licensed(cfg: &Value) -> bool {
    let o = |k: &str| at(cfg, &["optimizer", k]);
    if !is_true(o("allowGridCharge")) {
        return false;
    }
    if is_true(o("gridStorageOnly")) || is_true(o("gridChargeWithoutMispel")) {
        return true;
    }
    matches!(at(cfg, &["optimizer", "mispel", "mode"]).and_then(Value::as_str), Some("pauschal" | "abgrenzung"))
}

/// Frische Slave-Messung für den Regler (Node `secondInverterTelemetry` @84694cce, mit M37 und A24).
#[derive(Debug, Clone, Default)]
pub struct SecondTel {
    pub battery_power_w: Option<f64>,
    pub pv_power_w: Option<f64>,
    pub soc_pct: Option<f64>,
    pub bdc_rated_w: Option<f64>,
    pub max_charge_w_device: Option<f64>,
    pub max_discharge_w_device: Option<f64>,
    pub min_soc_pct_device: Option<f64>,
    pub max_soc_pct_device: Option<f64>,
    pub emergency_charge: bool,
    pub soc_uncertain: bool,
    pub soc_raw_pct: Option<f64>,
}

/// Node `secondInverterTelemetry(state, cfg, { nowMs, maxAgeMs, monoNow })`.
pub fn second_telemetry(state: &Value, cfg: &Value, now_ms: i64, max_age_ms: f64, mono_now: f64) -> Option<SecondTel> {
    if !resolve_second_inverter(cfg).aggregate_telemetry {
        return None;
    }
    let s = state.get("sungrowSecond").filter(|s| s.is_object())?;
    if !is_true(s.get("online")) {
        return None;
    }
    if !fin_loose(s.get("updatedAt")) {
        return None;
    }
    let age = mono_stamp_of(Some(s), "updatedAt").map(|m| mono_now - m).unwrap_or(now_ms as f64 - to_number(s.get("updatedAt")));
    if age > max_age_ms {
        return None;
    }
    let f = |k: &str| crate::sungrow::opt_num_loose(s.get(k));
    let pos = |k: &str| f(k).filter(|x| *x > 0.0);
    let rs = s.get("runningState").and_then(Value::as_f64).map(|x| (x as i64 & 0xffff) as u16);
    let emergency = is_true(s.get("emergencyCharge")) || is_sungrow_emergency_charge(rs);
    let unc = is_true(s.get("socUncertain"));
    Some(SecondTel {
        battery_power_w: if emergency { None } else { f("batteryPowerW") },
        pv_power_w: f("pvPowerW"),
        soc_pct: f("socPct"),
        bdc_rated_w: pos("bdcRatedW"),
        max_charge_w_device: pos("maxChargeWDevice"),
        max_discharge_w_device: pos("maxDischargeWDevice"),
        min_soc_pct_device: f("minSocPctDevice"),
        max_soc_pct_device: f("maxSocPctDevice"),
        emergency_charge: emergency,
        soc_uncertain: unc,
        soc_raw_pct: if unc { f("socRawPct") } else { None },
    })
}

#[allow(dead_code)]
fn _uses(_: Option<&Value>) -> bool {
    fin(None)
}
