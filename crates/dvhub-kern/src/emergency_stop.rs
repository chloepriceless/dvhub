//! Not-Halt setzen und aufheben („als ob die Kiste aus ist“, Christin 10.11.2026).
//!
//! Port von Node `services/control-commands.js` `setEmergencyStop` @84694cce (+ `persistControlState`). Die Regeln,
//! was im Not-Halt weiterläuft, stehen in `dvhub_control::not_halt` (Node `services/emergency-stop/policy.js`).
//!
//! Reihenfolge wie Node: **zuerst** das Flag (kein Write kann dazwischen), dann Tor-Sperre, Zeitpunkt/Absender,
//! Speichern, Protokoll, danach die einmaligen Rücknahmen der Geräte. Der eigene Netz-Sollwert geht
//! einmal auf 0 W (`halt_grid_setpoint`, Entscheidung 29.11.2026; Node lässt ihn stehen).
//! Serialisiert über die Kern-Sperre (Node: eigene Warteschlange je Zustand).
//!
//! **Vorrang** (`docs/entwurf/NOT-HALT-VORRANG.md`): gesperrt und gespeichert wird schon beim Eintreffen
//! ([`Kern::press_emergency_stop`], Eingangshaken des Befehlsbusses), vor jeder Warteschlange und ohne die Kern-Sperre.

use crate::control_state_io;
use crate::regeltakt::{Kern, KernState};
use dvhub_core::{Severity, Slice};
use dvhub_record::write::{Loop, Tick};
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// Systemhinweis, wenn das Aufheben nicht gespeichert werden konnte.
pub const RESUME_NOT_PERSISTED_WARNING: &str = "Aufheben des Not-Halts nicht gespeichert (control_state.json): DVhub steuert wieder, steht nach einem Neustart aber erneut im Not-Halt. Speicherplatz und Schreibrechte des Datenverzeichnisses prüfen.";
/// So lange wartet die Antwort auf den Schreibvorgang der Datei; dauert er länger, steht `persisted: null` darin.
const SAVED_ANSWER: std::time::Duration = std::time::Duration::from_millis(50);
/// Systemhinweis, wenn der Not-Halt nicht gespeichert werden konnte (Node `NOT_PERSISTED_WARNING`).
pub const NOT_PERSISTED_WARNING: &str = "Not-Halt-Zustand nicht gespeichert (control_state.json): nach einem Neustart gälte der vorige Stand. Speicherplatz und Schreibrechte des Datenverzeichnisses prüfen.";

/// Abstand zwischen zwei Ständen des eigenen Netz-Sollwerts auf der Speicherkarte.
const SETPOINT_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Wer den Not-Halt auslöst (Node `actorContext(req)`): derselbe Absender wie im Protokoll (`dvhub_core::Actor`).
pub use dvhub_core::Actor;

impl Kern {
    /// `state.ctrl` nach `control_state.json` (Node `persistControlState`), ohne auf die Platte zu warten; liefert die Nummer für
    /// [`Self::saved`]. `None`: ein gedrückter, noch nicht vollzogener Halt steht schon in der Datei.
    pub(crate) fn persist_control_state(&self, st: &KernState) -> Option<u64> {
        self.persist_as(st, None)
    }

    /// Eigenen Netz-Sollwert für die Zeit nach einem Neustart festhalten bzw. löschen. Nur ohne Netz-Standard und nur, wenn sich der Wert
    /// geändert hat: mit Standard schriebe sonst jeder Sollwert auf die Speicherkarte. Anfang und Ende sofort, ein anderer Wert höchstens
    /// alle [`SETPOINT_SAVE_EVERY`] (sonst bis zu 17 280-mal am Tag); den jüngsten holt der Takt nach.
    pub fn persist_own_setpoint(&self, st: &KernState) {
        self.persist_setpoint(st, false);
    }

    /// `now`: ohne die Pause (Beenden).
    pub(crate) fn persist_setpoint(&self, st: &KernState, now: bool) {
        let values = |v: &Value| {
            let all = v.get(control_state_io::RELEASE_OPEN).and_then(Value::as_array);
            all.into_iter().flatten().find(|e| e["target"] == crate::halt_grid_setpoint::TARGET).map(|e| e["values"].clone())
        };
        let new = json!({(control_state_io::RELEASE_OPEN): self.releases().persisted(crate::halt_grid_setpoint::default_missing(st))});
        let (old, new) = (values(&self.control_file.queue().view), values(&new));
        if old == new {
            return;
        }
        let mono = self.ctx.clock.mono();
        let mut last = self.setpoint_saved.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let waits = last.is_some_and(|at| mono.saturating_duration_since(at) < SETPOINT_SAVE_EVERY);
        if waits && !now && old.is_some() && new.is_some() {
            return;
        }
        *last = Some(mono);
        drop(last);
        self.persist_control_state(st);
    }

    fn persist_as(&self, st: &KernState, actor: Option<&Actor>) -> Option<u64> {
        self.queue_control_state(actor, |_| {
            if !st.paused() && self.ctx.gate.is_halted() {
                return None;
            }
            let mut view = control_state_io::persisted_view(&st.ctrl);
            let open = self.releases().persisted(crate::halt_grid_setpoint::default_missing(st));
            if let (false, Some(m)) = (open.is_null(), view.as_object_mut()) {
                m.insert(control_state_io::RELEASE_OPEN.into(), open);
            }
            Some(view)
        })
    }

    /// Stand zum Schreiben vormerken: die Datei bekommt immer den jüngsten, in einem eigenen Faden (`fsync` kann dauern). `view` sieht den
    /// zuletzt vorgemerkten; Prüfen und Vormerken gehören zusammen (`gate` zu, dann hier anstellen).
    fn queue_control_state(&self, actor: Option<&Actor>, view: impl FnOnce(&Value) -> Option<Value>) -> Option<u64> {
        let (seq, idle) = {
            let mut q = self.control_file.queue();
            let v = view(&q.view)?;
            q.view = v;
            q.seq += 1;
            if let Some(a) = actor {
                q.actor = Some(a.clone());
            }
            (q.seq, !std::mem::replace(&mut q.writing, true))
        };
        // Schreibt schon jemand (die Platte kann hängen), nimmt er diesen Stand mit.
        if !idle {
            return Some(seq);
        }
        match (tokio::runtime::Handle::try_current(), self.me.upgrade()) {
            (Ok(rt), Some(kern)) => drop(rt.spawn_blocking(move || kern.write_queued())),
            _ => self.write_queued(),
        }
        Some(seq)
    }

    /// Vorgemerktes schreiben, bis nichts mehr aussteht; es läuft höchstens ein Schreiber (`Queued::writing`).
    fn write_queued(&self) {
        loop {
            let (view, seq, actor) = {
                let mut q = self.control_file.queue();
                if q.seq <= self.control_file.done.borrow().0 {
                    q.writing = false;
                    return;
                }
                (q.view.clone(), q.seq, q.actor.take())
            };
            self.write_control_file(&view, seq, actor);
        }
    }

    fn write_control_file(&self, view: &Value, seq: u64, actor: Option<Actor>) {
        let path = self.ctx.paths.state_file(control_state_io::FILE_NAME);
        let r = control_state_io::atomic_write_control_state(&path, view);
        if let Err(e) = &r {
            self.log("control_state_persist_error", json!({"error": e.to_string()}), Severity::Error);
        }
        if r.is_ok() {
            self.ctx.state.clear_warning("control_state_not_persisted");
        } else if let Some(actor) = actor {
            let paused = view.get("discretionaryWritesPaused") == Some(&Value::Bool(true));
            self.log_by("emergency_stop_not_persisted", json!({"paused": paused}), Severity::Error, &actor);
            let text = if paused { NOT_PERSISTED_WARNING } else { RESUME_NOT_PERSISTED_WARNING };
            self.ctx.state.warn("control_state_not_persisted", text, false);
        }
        self.control_file.done.send_replace((seq, r.is_ok()));
    }

    /// Warten, bis der Stand `seq` (oder ein jüngerer) auf der Platte ist; `false` = nicht gespeichert.
    async fn saved(&self, seq: u64) -> bool {
        let mut done = self.control_file.done.subscribe();
        done.wait_for(|d| d.0 >= seq).await.is_ok_and(|d| d.1)
    }

    /// Vor dem Beenden: alles Vorgemerkte ist geschrieben.
    pub(crate) async fn flush_control_state(&self) {
        let seq = self.control_file.queue().seq;
        self.saved(seq).await;
    }

    /// Jemand drückt Not-Halt: Tor zu und Halt zum Speichern vorgemerkt, ohne auf irgendetwas zu warten. Der Eintritt selbst (Rücknahmen,
    /// Protokoll) folgt über [`Self::enter_emergency_stop`].
    pub fn press_emergency_stop(&self, actor: &Actor) {
        self.ctx.gate.request_halt();
        let now = self.ctx.clock.now_ms();
        let candidates = self.candidates();
        self.releases().pressed(now, &candidates);
        if self.ctx.state.get(Slice::EmergencyStop).get("active") != Some(&Value::Bool(true))
            && let Some(w) = self.writers.iter().find(|w| w.slice() == Slice::EmergencyStop)
        {
            w.set(self.emergency_slice(&Value::Null));
        }
        self.queue_control_state(Some(actor), |last| {
            // Steht der Halt schon in der Datei, bleibt sein Absender; war er nicht zu speichern, neuer Versuch.
            if last.get("discretionaryWritesPaused") == Some(&Value::Bool(true)) {
                return (!self.control_file.done.borrow().1).then(|| last.clone());
            }
            let by = actor.ip.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".into());
            Some(json!({
                "discretionaryWritesPaused": true, "pausedAt": now, "pausedBy": by, "pausedReason": "operator",
                (control_state_io::RELEASE_OPEN): self.releases().persisted(false),
            }))
        });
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
        if let control_state_io::ControlStateRead::Ok { saved } = &read {
            // Auch ohne Halt: eine nach dem Aufheben übrig gebliebene Einspeisegrenze bleibt angezeigt.
            self.releases().restore(saved.get(control_state_io::RELEASE_OPEN));
            self.control_file.queue().view = saved.clone();
        }
        if out.broken_copy {
            let _ = dvhub_core::disk::blocking(|| std::fs::copy(&path, control_state_io::broken_copy_name(&path, now)));
            self.persist_control_state(st);
        }
        if let Some((event, details, sev)) = out.log {
            self.log(event, details, if sev == "error" { Severity::Error } else { Severity::Warn });
        }
        if out.warn_unreadable {
            self.ctx.state.warn("control_state_unreadable", control_state_io::UNREADABLE_WARNING, false);
        }
        if st.paused() {
            self.releases().restored_halt();
            let _ = self.ctx.gate.enter_halt("control_state", Tick { loop_: Loop::Event, seq: 0 }).await;
        }
        self.publish(st);
    }

    /// Node `setEmergencyStop(ctx, {on, actor})` → `(HTTP-Status, Antwort)`; drückt bzw. hebt auf mit dem Stand von jetzt.
    pub async fn set_emergency_stop(&self, on: bool, actor: &Actor) -> (u16, Value) {
        if on {
            self.press_emergency_stop(actor);
            self.enter_emergency_stop(actor).await
        } else {
            self.resume_emergency_stop(actor, self.ctx.gate.halt_presses(), || false).await.unwrap_or_default()
        }
    }

    /// Den gedrückten Not-Halt vollziehen: Zustand, Protokoll, Rücknahme je Gerät. Jedes Gerät nimmt für sich zurück; keines wartet auf
    /// ein anderes oder auf die Kern-Sperre, die ein laufender Takt an einem langsamen Gerät halten kann.
    pub(crate) async fn enter_emergency_stop(&self, actor: &Actor) -> (u16, Value) {
        // Ein Durchgang zur Zeit: ein zweiter Druck wartet hier und findet den ersten vollzogen.
        let _pass = self.halt_pass.lock().await;
        if !self.releases().enter() {
            return self.press_again().await;
        }
        let by = actor.ip.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "unknown".into());
        let now = self.ctx.clock.now_ms();
        self.open_halt_window(json!({
            "discretionaryWritesPaused": true, "pausedAt": now, "pausedBy": by, "pausedReason": "operator", "_notHaltNeutralizing": true,
        }));
        let (entered, ready) = tokio::sync::oneshot::channel();
        let ((neutralize, feed_in, seq), mut devices) =
            tokio::join!(self.halt_state(actor, &by, now, ready), self.halt_devices(actor, &by, entered));
        if !feed_in.is_null() {
            devices.insert("feedInLimit".into(), feed_in);
        }
        self.releases().passed();
        self.close_halt_window();
        // Die Antwort wartet nicht auf die Platte: `null` = noch nicht bestätigt, ein Fehlschlag kommt als Systemhinweis.
        let persisted = match seq {
            Some(n) => tokio::time::timeout(SAVED_ANSWER, self.saved(n)).await.ok(),
            None => Some(true),
        };
        let out =
            json!({"ok": true, "paused": true, "pausedAt": now, "neutralize": neutralize, "devices": devices, "persisted": persisted});
        let st = self.st.lock().await;
        let out = self.with_releases(&st, out);
        self.publish(&st);
        (200, out)
    }

    /// Erneuter Druck: Offenes beginnt von vorn; ohne Offenes wird nichts angefasst.
    async fn press_again(&self) -> (u16, Value) {
        self.open_halt_window(json!({"_notHaltNeutralizing": true}));
        self.restart_releases().await;
        self.close_halt_window();
        let st = self.st.lock().await;
        let out = self.with_releases(&st, json!({"ok": true, "alreadyStopped": true, "pausedAt": st.ctrl_get("pausedAt")}));
        self.publish(&st);
        (200, out)
    }

    fn neutralize_failed(&self, target: &str, r: &Value, actor: &Actor) {
        if r.get("ok") == Some(&Value::Bool(false)) {
            let e = r.get("error").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("unknown");
            self.log_by("emergency_stop_neutralize_failed", json!({"target": target, "error": e}), Severity::Error, actor);
        }
    }

    /// Teil unter der Kern-Sperre: Zustand, Datei, Protokoll; dazu die Rücknahmen, die den Zustand des Regeltakts brauchen
    /// (eigener Netz-Sollwert, feste Einspeisegrenze). `ready`: das Tor ist im Not-Halt.
    async fn halt_state(
        &self,
        actor: &Actor,
        by: &str,
        now: i64,
        ready: tokio::sync::oneshot::Receiver<()>,
    ) -> (Value, Value, Option<u64>) {
        let (persisted, own, stop) = {
            let mut g = self.st.lock().await;
            let st = &mut *g;
            // Ein Takt, der beim Druck lief, ist jetzt durch: was er noch gesetzt hat, gilt mit.
            self.sync_releases(st);
            st.set_ctrl("discretionaryWritesPaused", json!(true));
            st.set_ctrl("pausedAt", json!(now));
            st.set_ctrl("pausedBy", json!(by));
            st.set_ctrl("pausedReason", json!("operator"));
            st.set_ctrl("_stopBlockLogged", json!({}));
            st.set_ctrl("_notHaltNeutralizing", json!(false));
            let persisted = self.persist_as(st, Some(actor));
            self.log_by("emergency_stop_activated", json!({"by": by}), Severity::Warn, actor);
            let own = self.releases().entry(crate::halt_grid_setpoint::TARGET).cloned();
            if own.is_some() {
                // Sonst vermisst die Rücklese-Prüfung den alten Wert im Not-Halt.
                st.last_write_remove(crate::halt_grid_setpoint::TARGET);
            }
            // Noch unter der Kern-Sperre: das entwertet wartende Aufträge des Schiedsrichters. Danach käme einer davon dran und schriebe.
            let stop = self.ctx.ports.feed_in_limit.get().emergency_stop_feed_in_limit();
            self.publish(st);
            (persisted, own, stop)
        };
        let _ = ready.await;
        // Eigener Netz-Sollwert am Wechselrichter (`halt_grid_setpoint`); ohne eigenen bleibt stehen, was in der Anlage steht.
        let neutralize = match own {
            Some(own) => {
                self.release_running(crate::halt_grid_setpoint::TARGET);
                let r = self.own_task(move |k| async move { k.release_own_setpoint(&own).await }).await.unwrap_or_else(|e| e);
                self.release_result(crate::halt_grid_setpoint::TARGET, &r);
                r
            }
            None => json!({"ok": true, "skipped": true, "reason": "setpoint_unchanged"}),
        };
        self.neutralize_failed(crate::halt_grid_setpoint::TARGET, &neutralize, actor);
        let feed_in = self.own_task(|k| async move { k.halt_feed_in_limit(stop).await }).await.unwrap_or_else(|e| e);
        self.release_result("feedInLimit", &feed_in);
        self.neutralize_failed("feedInLimit", &feed_in, actor);
        (neutralize, feed_in, persisted)
    }

    /// Schiedsrichter der festen Einspeisegrenze (`dvhub-watch`, Node `arbiter.emergencyStop()` → `applyDvFeedInLimit`):
    /// unter der Halt-Sperre, Aktion `haltNeutralize` bzw. Schutzgrenze. Als einzige Rücknahme noch unter der Kern-Sperre: die
    /// Schrittfolge sichert und vergleicht Kundenwerte im Zustand des Regeltakts.
    async fn halt_feed_in_limit(&self, stop: dvhub_core::ports::FeedInStop) -> Value {
        use dvhub_core::ports::FeedInStop;
        let restored = self.releases().entry(crate::halt_retry::FEED_IN_LIMIT).filter(|e| e.restored).cloned();
        match (stop, restored) {
            // Aus einem früheren Lauf von DVhub: erst zurücklesen.
            (FeedInStop::Nothing | FeedInStop::Skip(_), Some(restored)) => self.release_in_tick_state(&restored).await,
            (FeedInStop::Nothing, None) => Value::Null,
            (FeedInStop::Skip(v), None) => v,
            (stop @ FeedInStop::Write(_), _) => {
                self.release_running("feedInLimit");
                let mut g = self.st.lock().await;
                let cfg = self.ctx.config.effective_resolved();
                self.release_feed_in_limit(&mut g, &cfg, stop, false).await
            }
        }
    }

    /// Rücknahme einer Gerätegruppe in einer eigenen Aufgabe: blockiert sie ihren Arbeitsfaden, laufen die anderen weiter. Bricht sie ab,
    /// kommt statt ihres Ergebnisses `Err` mit einem Fehlschlag: das Gerät gilt als nicht zurückgesetzt. Endet der Aufrufer, endet sie auch.
    pub(crate) async fn own_task<T, F>(&self, release: impl FnOnce(Arc<Self>) -> F) -> Result<T, Value>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        let failed = |why: &str| json!({"ok": false, "error": format!("Rücknahme abgebrochen ({why})")});
        let Some(kern) = self.me.upgrade() else { return Err(failed("DVhub wird beendet")) };
        let mut task = crate::service::AbortOnDrop(tokio::spawn(release(kern)));
        (&mut task.0).await.map_err(|e| failed(if e.is_panic() { "interner Fehler" } else { "DVhub wird beendet" }))
    }

    /// Ein Ziel des Durchgangs: zurücknehmen, Ergebnis sofort eintragen und protokollieren. Angezeigt wird es seit dem Druck.
    async fn halt_target<F>(&self, target: &str, actor: &Actor, release: impl FnOnce(Arc<Self>) -> F) -> Value
    where
        F: Future<Output = Value> + Send + 'static,
    {
        let r = self.own_task(release).await.unwrap_or_else(|e| e);
        self.release_result(target, &r);
        self.neutralize_failed(target, &r, actor);
        r
    }

    /// Teil ohne Kern-Sperre: alle Geräte-Dienste gleichzeitig, jeder in einer eigenen Aufgabe
    /// ([`Self::own_task`]; Wallbox, Heizstab und Geräte-Brücke legen ihre Rücknahme-Läufe `halt_release::run_once` selbst – hier nicht umhüllen, sonst ginge nichts raus). Ohne verdrahteten
    /// Dienst meldet Node `null`.
    async fn halt_devices(&self, actor: &Actor, by: &str, entered: tokio::sync::oneshot::Sender<()>) -> Map<String, Value> {
        let halt = self.ctx.gate.enter_halt(by, Tick { loop_: Loop::Event, seq: 0 }).await;
        let _ = entered.send(());
        let akku = async {
            self.release_running("batteryActuators");
            let all = self.own_task(|k| async move { k.ctx.ports.battery.get().emergency_stop().await }).await;
            let all = all.unwrap_or_else(|e| {
                let known = |t: &&str| self.releases().entry(t).is_some();
                ["batteryEms", "batteryActuators"].into_iter().filter(known).map(|t| (t.to_string(), e.clone())).collect()
            });
            for target in ["batteryEms", "batteryActuators"] {
                let r = all.iter().find(|(t, _)| t == target).map_or(&Value::Null, |(_, r)| r);
                self.release_result(target, r);
                self.neutralize_failed(target, r, actor);
            }
            all
        };
        let grid = async {
            let all = self.own_task(|k| async move { k.ctx.ports.grid_halt.get().emergency_stop().await }).await;
            let all = all.unwrap_or_else(|e| vec![(crate::halt_retry::SECOND_GX.to_string(), e)]);
            for (target, r) in &all {
                self.release_result(target, r);
                self.neutralize_failed(target, r, actor);
            }
            // Meldet der Dienst nichts, steht dort nichts von DVhub.
            if !all.iter().any(|(t, _)| t == crate::halt_retry::SECOND_GX) {
                self.release_result(crate::halt_retry::SECOND_GX, &Value::Null);
            }
            all
        };
        let (wallbox, heater, device, eebus, akku, grid) = tokio::join!(
            self.halt_target("wallbox", actor, |k| async move {
                let bridge = k.ctx.ports.evcc_bridge.get();
                if bridge.available() { bridge.emergency_stop().await } else { Value::Null }
            }),
            self.halt_target("heater", actor, |k| async move { k.ctx.ports.heater_halt.get().emergency_stop().await }),
            self.halt_target("devices", actor, |k| async move { k.ctx.ports.device_bridge.get().emergency_stop().await }),
            self.halt_target("eebus", actor, |k| async move { k.ctx.ports.eebus.get().emergency_stop().await }),
            akku,
            grid,
        );
        let mut devices = Map::new();
        for (target, r) in [("wallbox", wallbox), ("heater", heater), ("devices", device), ("eebus", eebus)] {
            devices.insert(target.into(), r);
        }
        for target in ["feedInLimit", "batteryEms", "batteryActuators"] {
            devices.insert(target.into(), Value::Null);
        }
        devices.extend(akku);
        devices.extend(grid);
        for r in halt.results.iter().filter(|r| r.outcome == dvhub_record::write::Outcome::Error) {
            let e = r.detail.clone().unwrap_or_else(|| "unknown".into());
            self.log_by(
                "emergency_stop_neutralize_failed",
                json!({"target": format!("{}.{}", r.device, r.point), "error": e}),
                Severity::Error,
                actor,
            );
        }
        devices
    }

    /// Aufheben; `presses` = Not-Halt-Drücke beim Eintreffen der Freigabe ([`dvhub_core::GatePort::halt_presses`]).
    /// `None`: der Aufrufer hat inzwischen „antwortet nicht“ bekommen (`abandoned`) – dann bleibt der Not-Halt bestehen.
    pub(crate) async fn resume_emergency_stop(
        &self,
        actor: &Actor,
        presses: u64,
        abandoned: impl Fn() -> bool + Send,
    ) -> Option<(u16, Value)> {
        let _pass = self.halt_pass.lock().await;
        // Eine laufende Wiederholung zu Ende kommen lassen, dann öffnen; danach schreibt sie nicht mehr. Gewartet wird ohne die
        // Kern-Sperre (Reihenfolge überall: Versuche, dann Kern).
        let _attempts = self.halt_attempts.write().await;
        let (status, mut out, seq) = {
            let mut g = self.st.lock().await;
            // Erst jetzt, unmittelbar vor dem Öffnen: das Warten kann länger gedauert haben als die Geduld des Aufrufers.
            if abandoned() {
                return None;
            }
            let r = self.resume_locked(&mut g, actor, presses).await;
            self.publish(&g);
            r
        };
        // Auf die Platte wartet niemand unter einer Sperre: ein neuer Not-Halt kommt sofort dran.
        drop((_attempts, _pass));
        if let (Some(n), Some(m)) = (seq, out.as_object_mut()) {
            let persisted = tokio::time::timeout(SAVED_ANSWER, self.saved(n)).await.ok();
            m.insert("persisted".into(), json!(persisted));
        }
        Some((status, out))
    }

    /// Antwort des Not-Halts um den Stand der Rücknahmen ergänzen und ihn speichern.
    fn with_releases(&self, st: &KernState, mut out: Value) -> Value {
        self.persist_control_state(st);
        let r = self.show_releases();
        let Some(m) = out.as_object_mut() else { return out };
        if r["open"] == true {
            // Ältere Apps lesen nur `neutralize`: kein nicht zurückgesetztes Gerät (auch keine Wallbox) darf dort als erledigt gelten.
            let open = |d: &&Value| matches!(d["state"].as_str(), Some("retrying" | "failed"));
            let names: Vec<&str> = r["devices"].as_array().into_iter().flatten().filter(open).filter_map(|d| d["label"].as_str()).collect();
            if !names.is_empty() && m.get("neutralize").and_then(|n| n.get("ok")) != Some(&Value::Bool(false)) {
                m.insert("neutralize".into(), json!({"ok": false, "error": format!("nicht zurückgesetzt: {}", names.join(", "))}));
            }
        }
        let running = r["devices"].as_array().is_some_and(|d| d.iter().any(|d| d["state"] == "running"));
        if r["open"] == true || running {
            m.insert("releasePending".into(), json!(true));
        }
        m.insert("release".into(), r);
        out
    }

    /// Unter der Kern-Sperre öffnen; die Nummer gehört zum vorgemerkten Stand der Datei.
    async fn resume_locked(&self, st: &mut KernState, actor: &Actor, presses: u64) -> (u16, Value, Option<u64>) {
        // Seit dem Eintreffen dieser Freigabe hat jemand erneut Not-Halt gedrückt: der jüngere Stopp gilt.
        let newer = || (409, json!({"ok": false, "error": "newer_emergency_stop"}), None);
        if self.ctx.gate.halt_presses() != presses {
            return newer();
        }
        if !st.paused() {
            return (200, json!({"ok": true, "alreadyRunning": true}), None);
        }
        let by = actor.ip.clone().unwrap_or_else(|| "unknown".into());
        if !self.ctx.gate.resume_if(&by, presses).await && self.ctx.gate.is_halted() {
            if self.ctx.gate.halt_presses() != presses {
                return newer();
            }
            // Das Tor konnte das Aufheben nicht speichern und bleibt deshalb zu.
            let text = "Der Not-Halt besteht weiter: Das Aufheben konnte nicht gespeichert werden. Speicherplatz und Schreibrechte des Datenverzeichnisses prüfen.";
            return (500, json!({"ok": false, "error": "resume_not_saved", "text": text}), None);
        }
        let left = self.readopt_open(st, &self.ctx.config.effective_resolved());
        let setpoint = self.releases().open(crate::halt_grid_setpoint::TARGET).cloned();
        self.releases().resume(left);
        if let Some(e) = setpoint.filter(|_| crate::halt_grid_setpoint::default_missing(st)) {
            self.releases().keep_setpoint(e);
        }
        if let (Some(_), Some(kern)) = (left, self.me.upgrade()) {
            tokio::spawn(async move { kern.release_left_limit().await });
        }
        let was_failsafe = st.ctrl_get("pausedReason").and_then(Value::as_str) == Some("control_state_unreadable");
        st.set_ctrl("discretionaryWritesPaused", json!(false));
        st.set_ctrl("pausedAt", json!(0));
        st.set_ctrl("pausedBy", Value::Null);
        st.set_ctrl("pausedReason", Value::Null);
        st.set_ctrl("_stopBlockLogged", json!({}));
        st.last_write_remove("gridSetpointW");
        let seq = self.persist_as(st, Some(actor));
        if was_failsafe {
            self.ctx.state.clear_warning("control_state_unreadable");
        }
        self.log_by(
            "emergency_stop_resumed",
            if was_failsafe { json!({"after": "control_state_unreadable"}) } else { json!({}) },
            Severity::Warn,
            actor,
        );
        // EEBUS sauber wieder anlaufen lassen (Node `ctx.eebus?.resumeAfterEmergencyStop?.()`, Schlüssel nur bei Antwort).
        let eebus = self.ctx.ports.eebus.get().resume_after_emergency_stop();
        let mut out = json!({"ok": true, "resumed": true, "persisted": true});
        if let (false, Some(m)) = (eebus.is_null(), out.as_object_mut()) {
            m.insert("eebus".into(), eebus);
        }
        (200, out, seq)
    }
}

/// Scheibe `emergencyStop` (Node `/api/status` `payload.emergencyStop`).
/// `release` = Geräte, deren Rücknahme noch aussteht (nur 1.1, `halt_retry`).
pub fn emergency_stop_slice(ctrl: &Value, policy: &dvhub_control::not_halt::NotHaltPolicy, release: &Value) -> Value {
    let paused = dvhub_config::js::truthy(ctrl.get("discretionaryWritesPaused"));
    let paused_at = ctrl.get("pausedAt").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let reason = if paused {
        ctrl.get("pausedReason").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!("operator"))
    } else {
        Value::Null
    };
    let suspended: Vec<Value> =
        if paused { dvhub_control::not_halt::suspended_labels(policy).into_iter().map(|s| json!(s)).collect() } else { vec![] };
    json!({"active": paused, "pausedAt": paused_at, "reason": reason, "suspended": suspended, "release": release})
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
