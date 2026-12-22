//! Freigabe (H-7 „Sungrow freigeben“, Option A, M14): Node `forceRelease`, `retryRelease`, `retryPendingRelease`,
//! `releaseStatus` und Helfer (`sungrow.js:1513–1540, 3380–3650` @84694cce).
//!
//! Scheitert eine Freigabe an einem von DVhub gesetzten Betrieb, bleibt sie als Absicht stehen und wird im Regeltakt
//! wiederholt (nach 3 Fehlschlägen in Folge alle 5 min, ohne Obergrenze; ein Knopfdruck umgeht das Fenster). Jede
//! automatische Wiederholung prüft vorher Besitz und Gerätezustand frisch und überschreibt nie ein anderes System.

use super::step::{Out, merge, no_write_path_error, release_pending_result};
use super::*;

/// Node `RELEASE_BACKOFF_AFTER` / `RELEASE_BACKOFF_MS` (`services/release-backoff.js`).
const RELEASE_BACKOFF_AFTER: u32 = 3;
const RELEASE_BACKOFF_MS: i64 = 5 * 60_000;

/// Antwort von `forceRelease` (Node-Objekt `{ ok, sent?, pending?, attempts?, retryAt?, error?, device?, requestedAt }`).
pub type ReleaseOut = Value;

/// Node `releaseBackoffNextAt(fails, nowMs)`: 0 = sofort im nächsten Takt.
fn release_backoff_next_at(fails: u32, now: i64) -> i64 {
    if fails >= RELEASE_BACKOFF_AFTER { now + RELEASE_BACKOFF_MS } else { 0 }
}

/// Node `/^modbus exception \d+/`.
fn is_modbus_exception(msg: &str) -> bool {
    msg.strip_prefix("modbus exception ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
}

/// Was vor dem automatischen Versuch über das Gerät bekannt ist (Node `{ dev, readError }`): `None` = selbst lesen.
type Given = Option<Result<Dev, String>>;

impl Run<'_> {
    fn release_side(&self) -> &'static str {
        if self.is_slave() { "slave" } else { "master" }
    }

    /// Status-Feld `release` (Node `releaseStatus()`); `None` = Feld fehlt.
    pub fn release_status(&self, cfg: &Value) -> Option<Value> {
        if let Some(r) = &self.st.release {
            let no_path = self.current_conf().is_none();
            let mut o = json!({
                "pending": true, "requestedAt": r.requested_at, "since": r.since, "attempts": r.attempts,
                "retryAt": if r.next_at != 0 { Value::from(r.next_at) } else { Value::Null }, "lastError": r.last_error,
                "text": if no_path { "Freigabe steht aus, nicht gesendet — kein Schreibweg" } else { "Freigabe gescheitert, wird wiederholt" },
            });
            if no_path {
                o["sent"] = Value::Bool(false);
                o["error"] = Value::from(no_write_path_error(cfg));
            }
            return Some(o);
        }
        Some(match self.st.release_info.as_ref()? {
            ReleaseInfo::Done { requested_at, at, attempts, via } => json!({
                "pending": false, "done": true, "requestedAt": requested_at, "doneAt": at, "attempts": attempts, "via": via, "text": "Freigabe erledigt",
            }),
            ReleaseInfo::Abandoned { requested_at, at, attempts, reason, mode } => json!({
                "pending": false, "abandoned": true, "requestedAt": requested_at, "at": at, "attempts": attempts, "reason": reason, "mode": mode,
                "text": "Freigabe verworfen — DVhub überschreibt kein anderes System",
            }),
            ReleaseInfo::Failed { requested_at, at, sent, error } => {
                let not_sent = *sent == Some(false);
                let mut o = json!({
                    "pending": false, "failed": true, "requestedAt": requested_at, "at": at, "error": error,
                    "text": if not_sent { "Freigabe nicht gesendet — kein Schreibweg" } else { "Freigabe gescheitert" },
                });
                if not_sent {
                    o["sent"] = Value::Bool(false);
                }
                o
            }
        })
    }

    /// Ein Freigabe-Register schreiben (Node `releaseWrite`). M14: Modbus-Ausnahme, Wert aber übernommen → erledigt.
    async fn release_write(&mut self, conf: &Value, address: u16, value: u16, confirmed_by: &str) -> Result<(), EmsErr> {
        let o = SubmitOpts { neutralize: true, manual_release: Some(confirmed_by.to_string()), ..SubmitOpts::default() };
        let Err(e) = self.submit_reg(conf, address, value, o).await else { return Ok(()) };
        if !is_modbus_exception(&e.message) {
            return Err(e);
        }
        let got = self.read_device(conf).await.ok().map(|d| if address == EMS_MODE_ADDR { d.mode } else { d.cmd });
        if got != Some(value) {
            return Err(e);
        }
        self.push_log(
            "sungrow_ems_release_already_set",
            json!({ "side": self.release_side(), "address": address, "value": value, "error": e.message }),
            Level::Warn,
        );
        Ok(())
    }

    /// Die Freigabe-Abfolge dieses WR (Node `releaseAttempt`): 0xCC, am Master dann Modus 0, zurücklesen.
    async fn release_attempt(&mut self, conf: &Value, confirmed_by: &str) -> Value {
        let r: Result<Dev, EmsErr> = async {
            self.st.dev = None;
            self.release_write(conf, EMS_CMD_ADDR, ems_cmd::STOP, confirmed_by).await?;
            if !self.is_slave() {
                self.release_write(conf, EMS_MODE_ADDR, ems_mode::SELF, confirmed_by).await?;
            }
            self.read_device(conf).await
        }
        .await;
        match r {
            Ok(back) => {
                let ok = back.cmd == ems_cmd::STOP && (self.is_slave() || back.mode == ems_mode::SELF);
                let mut o = json!({ "ok": ok, "device": { "mode": back.mode, "cmd": back.cmd, "powerW": back.power_w } });
                if !ok {
                    o["error"] = Value::from("release_not_confirmed");
                }
                o
            }
            Err(e) => json!({ "ok": false, "error": e.message }),
        }
    }

    /// Node `releaseFailed`: Absicht stehen lassen, Backoff fortschreiben.
    fn release_failed(&mut self, reason: &str, confirmed_by: &str, error: Option<String>, requested_at: Option<i64>) {
        let t = self.now();
        let mut r = self.st.release.take().unwrap_or(ReleasePending {
            reason: reason.to_string(),
            confirmed_by: confirmed_by.to_string(),
            requested_at,
            since: t,
            attempts: 0,
            next_at: 0,
            last_error: None,
        });
        if requested_at.is_some() {
            r.requested_at = requested_at;
        }
        r.attempts += 1;
        r.last_error = error;
        r.next_at = release_backoff_next_at(r.attempts, t);
        self.st.release = Some(r);
        self.st.release_info = None;
        self.sync_mirror();
    }

    /// Automatischer Versuch gescheitert (Node `retryFailed`).
    fn retry_failed(&mut self, r: &ReleasePending, error: Option<String>) {
        self.release_failed(&r.reason, &r.confirmed_by, error.clone(), None);
        let (attempts, next_at) = self.st.release.as_ref().map_or((0, 0), |x| (x.attempts, x.next_at));
        self.push_log(
            "sungrow_ems_release_retry",
            json!({
                "side": self.release_side(), "attempts": attempts, "retryAt": if next_at != 0 { Value::from(next_at) } else { Value::Null },
                "error": error, "text": "Sungrow-Freigabe gescheitert, wird wiederholt.",
            }),
            Level::Warn,
        );
    }

    /// Freigabe am Gerät erreicht, nachdem sie ausstand (Node `releaseCompleted(via)`).
    pub fn release_completed(&mut self, via: &str) {
        let Some(r) = self.st.release.take() else { return };
        let attempts = r.attempts + u32::from(via == "release");
        self.st.release_info = Some(ReleaseInfo::Done { requested_at: r.requested_at, at: self.now(), attempts, via: via.to_string() });
        self.sync_mirror();
        let what = if self.is_slave() { "Slave 0xCC" } else { "Master Modus 0 + 0xCC" };
        self.push_log(
            "sungrow_ems_release_done",
            json!({
                "side": self.release_side(), "attempts": attempts, "via": via,
                "text": format!("Sungrow-Freigabe erledigt ({what} bestätigt, {attempts} Versuch{}).", if attempts == 1 { "" } else { "e" }),
            }),
            Level::Info,
        );
    }

    /// Ausstehende Freigabe verwerfen – der Betrieb ist nicht mehr DVhubs (Node `releaseAbandon`).
    pub fn release_abandon(&mut self, reason: &str, mode: Option<u16>) {
        let Some(r) = self.st.release.take() else { return };
        self.st.release_info = Some(ReleaseInfo::Abandoned {
            requested_at: r.requested_at,
            at: self.now(),
            attempts: r.attempts,
            reason: reason.to_string(),
            mode,
        });
        self.sync_mirror();
        let where_ = match reason {
            "master_foreign_mode" => "am Master steuert ein anderes System",
            "foreign_mode" => "ein anderes System steuert",
            _ => "der Betrieb ist nicht mehr DVhubs",
        };
        let who = if self.is_slave() { "Slave" } else { "Master" };
        let m = mode.map(|m| format!(" (Modus {m})")).unwrap_or_default();
        self.push_log(
            "sungrow_ems_release_abandoned",
            json!({
                "side": self.release_side(), "attempts": r.attempts, "reason": reason, "mode": mode,
                "text": format!("Sungrow-Freigabe verworfen ({who}): {where_}{m} — DVhub überschreibt das nicht und wiederholt nicht."),
            }),
            Level::Warn,
        );
    }

    fn release_confirmed(&mut self, reason: &str, via: &str) {
        self.set_owns(None);
        self.st.target = None;
        self.st.revoked_reason = Some(reason.to_string());
        self.st.last_master_write = None;
        if self.st.release.is_some() {
            self.release_completed(via);
        }
    }

    /// Eigene ausstehende Freigabe einmal automatisch versuchen (Node `retryOwnRelease`).
    async fn retry_own_release(&mut self, given: Given, master_foreign_mode: Option<u16>) {
        let Some(r) = self.st.release.clone() else { return };
        if self.now() < r.next_at {
            return;
        }
        if !self.st.owns {
            self.release_abandon("not_owned", None);
            return;
        }
        if let Some(m) = master_foreign_mode {
            self.set_owns(None);
            self.release_abandon("master_foreign_mode", Some(m));
            return;
        }
        let Some(conf) = sungrow_ems_conf(&self.cfg()).cloned() else { return };
        let dev = match given {
            Some(g) => g,
            None => {
                self.st.dev = None;
                self.read_device(&conf).await.map_err(|e| e.message)
            }
        };
        let dev = match dev {
            Ok(d) => d,
            Err(err) => {
                self.retry_failed(&r, Some(err));
                return;
            }
        };
        let foreign = if self.is_slave() { dev.mode == ems_mode::VPP } else { self.is_foreign_mode(dev.mode, Some(&dev)) };
        if foreign {
            self.set_owns(None);
            self.release_abandon("foreign_mode", Some(dev.mode));
            return;
        }
        if dev.cmd == ems_cmd::STOP && (self.is_slave() || dev.mode == ems_mode::SELF) {
            self.release_confirmed(&r.reason, "device");
            return;
        }
        let out = self.release_attempt(&conf, &r.confirmed_by).await;
        if is_true(out.get("ok")) {
            self.release_confirmed(&r.reason, "release");
            return;
        }
        self.retry_failed(&r, out.get("error").and_then(Value::as_str).map(str::to_string));
    }

    /// Wiederholung aus `tick()` (Master, Node `retryPendingRelease`): im Regeltakt, Slave zuerst, dann Master. Auch im
    /// Not-Halt – es läuft ausschließlich die Freigabe-Abfolge (H-7).
    pub async fn retry_pending_release(&mut self) -> Out {
        let cfg = self.cfg();
        let Some(conf) = self.current_conf() else { return json!({ "ok": true, "idle": true }) };
        self.sync_endpoint(&cfg);
        if !self.release_pending_any() {
            self.publish();
            return json!({ "ok": true, "idle": true });
        }
        let every = self.step_every_ms();
        if !self.due(every) {
            return merge(release_pending_result(), json!({ "idle": true }));
        }
        let own_due = self.st.release.as_ref().is_some_and(|r| self.now() >= r.next_at);
        let slave = self.slave();
        let slave_due = slave.as_ref().is_some_and(|s| s.release_due());
        if !own_due && !slave_due {
            self.publish();
            return merge(release_pending_result(), json!({ "idle": true }));
        }
        self.mark_step();
        // Den Master frisch lesen, BEVOR automatisch geschrieben wird; er entscheidet auch über den
        // Slave (der folgt dem Master-Modus, Feld #5).
        self.st.dev = None;
        let master = self.read_device(&conf).await.map_err(|e| e.message);
        if slave_due && let Some(s) = &slave {
            let mfm = master.as_ref().ok().filter(|d| self.is_foreign_mode(d.mode, Some(d))).map(|d| d.mode);
            let _ = s.retry_release(mfm, master.as_ref().err().cloned()).await;
        }
        if own_due {
            self.retry_own_release(Some(master), None).await;
        }
        self.publish();
        if self.release_pending_any() { release_pending_result() } else { json!({ "ok": true, "released": true }) }
    }
}

impl SungrowEms {
    /// Slave: Wiederholung auf Anstoß des Masters (Node `retryRelease({ masterForeignMode, masterReadError })`).
    pub async fn retry_release(&self, master_foreign_mode: Option<u16>, master_read_error: Option<String>) -> Value {
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let cfg = r.cfg();
        if r.current_conf().is_none() {
            return json!({ "ok": true, "idle": true });
        }
        r.sync_endpoint(&cfg);
        let given = master_read_error.map(|e| Err(format!("Master: {e}")));
        r.retry_own_release(given, master_foreign_mode).await;
        r.publish();
        let pending = r.st.release.is_some();
        json!({ "ok": !pending, "pending": pending })
    }

    /// „Sungrow freigeben“ (H-7, Node `forceRelease(reason, { requestedAt })`): Slave 0xCC, Master 0xCC + Modus 0,
    /// zurücklesen; auch im Not-Halt. `requested_at`: der Master reicht seinen Zeitpunkt an den Slave weiter.
    pub async fn force_release(&self, reason: &str, requested_at: Option<i64>) -> ReleaseOut {
        let reason = if reason.is_empty() { "manual_release" } else { reason };
        let confirmed_by = format!("operator:{reason}");
        let mut st = self.st.lock().await;
        let mut r = Run { e: self, st: &mut st };
        let req_at = requested_at.unwrap_or_else(|| r.now());
        // P2: eine neue Anfrage – was zur vorigen gemeldet wurde, gilt nicht mehr.
        r.st.release_info = None;
        if let Some(rel) = r.st.release.as_mut() {
            rel.requested_at = Some(req_at);
        }
        let cfg = r.cfg();
        let slave = r.slave();
        let Some(conf) = r.current_conf() else {
            // Restpunkt 1: kein Schreibweg – ehrlich ok:false, sent:false.
            let error = no_write_path_error(&cfg);
            let slave_out = match &slave {
                Some(s) => Some(Box::pin(s.force_release(reason, Some(req_at))).await),
                None => None,
            };
            let at_ = r.now();
            r.st.release_info =
                Some(ReleaseInfo::Failed { requested_at: Some(req_at), at: at_, sent: Some(false), error: Some(error.clone()) });
            let pending = r.st.release.is_some() || slave_out.as_ref().is_some_and(|o| is_true(o.get("pending")));
            if !r.is_slave() {
                let sl = slave_out
                    .as_ref()
                    .map_or(Value::Null, |o| json!({ "ok": is_true(o.get("ok")), "sent": o.get("sent") != Some(&Value::Bool(false)) }));
                r.push_log(
                    "sungrow_ems_manual_release",
                    json!({
                        "reason": reason, "ok": false, "sent": false, "pending": pending, "error": error, "slave": sl,
                        "text": format!("Sungrow-Freigabe NICHT gesendet — kein Schreibweg ({error}){}.", if pending { "; die ausstehende Freigabe bleibt stehen" } else { "" }),
                    }),
                    Level::Warn,
                );
            }
            r.publish();
            let mut out =
                json!({ "ok": false, "sent": false, "skipped": true, "reason": "no_write_path", "error": error, "requestedAt": req_at });
            if pending {
                out["pending"] = Value::Bool(true);
            }
            return out;
        };
        r.sync_endpoint(&cfg);
        // Ohne zweiten WR gäbe es nur den Rückfall auf die Master-Adresse (Node schreibt dort 0xCC doppelt).
        if r.is_slave() && self.deps.conn_override.is_some() && !r.has_override() {
            return json!({ "ok": true, "skipped": true, "reason": "no_second_inverter", "requestedAt": req_at });
        }
        let slave_out = match &slave {
            Some(s) => Some(Box::pin(s.force_release(reason, Some(req_at))).await),
            None => None,
        };
        // Wessen Betrieb wird freigegeben? Vor dem ersten Write festhalten.
        let own_before = if r.st.owns {
            r.st.own_mode
        } else {
            r.st.dev
                .filter(|d| (d.mode == ems_mode::FORCED || d.mode == ems_mode::EXTERNAL) && r.own_wrote_mode(d.mode, Some(d)))
                .map(|d| d.mode)
        };
        let mut out = r.release_attempt(&conf, &confirmed_by).await;
        out["requestedAt"] = Value::from(req_at);
        let ok = is_true(out.get("ok"));
        let err = out.get("error").and_then(Value::as_str).map(str::to_string);
        if ok {
            r.release_confirmed(reason, "release");
        } else if let Some(m) = own_before {
            r.set_owns(Some(m));
            r.release_failed(reason, &confirmed_by, err.clone(), Some(req_at));
        } else {
            // Kein eigener Betrieb: einmaliger Versuch, keine Wiederholung.
            if r.st.release.is_some() {
                r.release_abandon("not_owned", None);
            }
            r.set_owns(None);
            r.st.target = None;
            r.st.revoked_reason = Some(reason.to_string());
            r.st.last_master_write = None;
            let at_ = r.now();
            r.st.release_info = Some(ReleaseInfo::Failed { requested_at: Some(req_at), at: at_, sent: None, error: err.clone() });
        }
        let slave_pending = slave_out.as_ref().is_some_and(|o| is_true(o.get("pending")));
        if r.st.release.is_some() || slave_pending {
            out["pending"] = Value::Bool(true);
        }
        if let Some(rel) = &r.st.release {
            out["attempts"] = Value::from(rel.attempts);
            out["retryAt"] = if rel.next_at != 0 { Value::from(rel.next_at) } else { Value::Null };
        }
        if !r.is_slave() {
            let pending = is_true(out.get("pending"));
            let slave_failed = slave_out.as_ref().is_some_and(|o| !is_true(o.get("ok")) && o.get("skipped") != Some(&Value::Bool(true)));
            let text = if pending {
                "Sungrow-Freigabe gescheitert, wird wiederholt — DVhub regelt bis zur Bestätigung nicht."
            } else if ok {
                if slave_failed {
                    "Sungrow-Master freigegeben (Modus 0), Slave-Freigabe gescheitert."
                } else {
                    "Sungrow manuell freigegeben (Modus 0, beide 0xCC)."
                }
            } else {
                "Sungrow-Freigabe gescheitert — kein von DVhub gesetzter Betrieb, keine Wiederholung."
            };
            let mut data = json!({ "reason": reason, "ok": ok, "pending": pending, "error": err });
            if let Some(rel) = &r.st.release {
                data["attempts"] = Value::from(rel.attempts);
                data["retryAt"] = if rel.next_at != 0 { Value::from(rel.next_at) } else { Value::Null };
            }
            data["slave"] = slave_out.as_ref().map_or(Value::Null, |o| {
                json!({ "ok": is_true(o.get("ok")), "pending": is_true(o.get("pending")), "error": o.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).cloned() })
            });
            data["text"] = Value::from(text);
            r.push_log("sungrow_ems_manual_release", data, if ok && !slave_failed { Level::Info } else { Level::Warn });
        }
        r.publish();
        // Node meldet nur den Master. Wird der Slave nicht wiederholt, stünde sein Fehler sonst allein im Protokoll.
        match slave_out {
            Some(o) if !slave_pending => super::step::with_slave(out, o),
            _ => out,
        }
    }
}
