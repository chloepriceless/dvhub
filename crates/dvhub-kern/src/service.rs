//! Der Regeltakt als Dienst (Node `createScheduleEvaluator().start()/stop()` @84694cce).
//!
//! * Vorlauf ([`SchedulerState`], vor allen anderen Diensten und dem HTTP-Server, Node `loadControlState()` in
//!   `server.js:1806`): Lese-Modus (`DVHUB_READ_ONLY=1` → Tor nur lesend), `control_state.json` samt Not-Halt am Tor,
//!   `schedule-rules.json`, Postfach `scheduler`.
//! * Start: sofort ein Takt und danach alle `max(5000, schedule.evaluateMs || 15000)` ms.
//! * 1-s-Takt: Akku-Aktuatoren (`batteryActuators.tick`), Messprobe „Abregelung testen“, DV-Lease-Ablauf,
//!   fällige Rücklese-Prüfungen.
//! * 5-s-Takt: Nulleinspeise-Deckel, dann feste Einspeisegrenze (`zeroFeedInTick`, `feedInCapTick`).
//! * Bus `scheduler`: Befehle der Routen (siehe [`crate::routes`]).

use crate::emergency_stop::Actor;
use crate::regeltakt::Kern;
use crate::routes::BUS_TARGET;
use async_trait::async_trait;
use dvhub_core::bus::{CommandError, Envelope, Priority};
use dvhub_core::service::{Phase, Service, ShutdownSignal, StopStage};
use dvhub_core::{Ctx, Severity};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Takt-Abstand (Node `Math.max(5000, Number(cfg.schedule.evaluateMs || 15000))`).
pub fn evaluate_interval_ms(cfg: &Value) -> u64 {
    let v = cfg.get("schedule").and_then(|s| s.get("evaluateMs"));
    let n = if dvhub_config::js::truthy(v) { dvhub_config::js::to_number(v) } else { 15_000.0 };
    let n = if n.is_nan() { 5_000.0 } else { n.max(5_000.0) };
    n.min(86_400_000.0) as u64
}

/// Der Dienst.
#[derive(Default)]
pub struct Scheduler {
    kern: Mutex<Option<Arc<Kern>>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Hält die eigenen Schleifen an ([`Scheduler::halt`]).
    halt: ShutdownSignal,
}

/// So lange darf ein laufender Takt beim Anhalten noch fertig werden, danach wird er abgebrochen: die Rücknahme der
/// Akku-Aktuatoren braucht deren Sperre, und nach der Freigabe darf kein Takt mehr einen Sollwert setzen.
const HALT_GRACE: Duration = Duration::from_millis(1500);
/// Obergrenze für eine laufende Not-Halt-Rücknahme beim Herunterfahren; der `Supervisor` wartet auf sie wie auf jede
/// Geräterücknahme insgesamt 9 s (unter den 10 s von `docker stop`).
const NOT_HALT_GRACE: Duration = Duration::from_secs(9);

/// Beendet die Aufgabe, wenn der Halter wegfällt.
pub(crate) struct AbortOnDrop<T = ()>(pub(crate) tokio::task::JoinHandle<T>);
impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Scheduler {
    /// Der laufende Kern (für Tests und das Verdrahten von Hooks).
    pub fn kern(&self) -> Option<Arc<Kern>> {
        self.kern.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    fn push_task(&self, t: tokio::task::JoinHandle<()>) {
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(t);
    }

    /// Kern aufsetzen und das Postfach `scheduler` bedienen (einmal; der Vorlauf oder, ohne ihn, der Start).
    async fn prepare(&self, ctx: &Ctx) -> anyhow::Result<Arc<Kern>> {
        if let Some(k) = self.kern() {
            return Ok(k);
        }
        let kern = boot_state(ctx).await;
        *self.kern.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(kern.clone());
        // Schreibweg der DV-Einspeisegrenze für den Begrenzer (`dvhub-watch`).
        ctx.ports.dv_feed_in_limit.install(Arc::new(KernDvFeedInLimit(kern.clone())));
        self.serve_emergency_stop(ctx, &kern)?;
        let mut inbox = ctx.bus.register(BUS_TARGET, 64)?;
        let (k, halt) = (kern.clone(), self.halt.clone());
        self.push_task(tokio::spawn(async move {
            loop {
                let env = tokio::select! {
                    biased;
                    () = halt.wait() => return,
                    e = inbox.recv() => e,
                };
                let Some(env) = env else { return };
                // Vor dem letzten Not-Halt eingereiht, oder der Aufrufer hat seine Absage schon: nicht mehr ausführen.
                let stale = env.stamp != k.ctx.gate.halt_presses();
                if let Some(r) = refuse(&env, stale) {
                    env.respond(Ok(r));
                    continue;
                }
                let Envelope { cmd, reply, .. } = env;
                // DV-Schnittstelle (`dvhub-iface`): eigene Befehle mit Kern-Arc (Begrenzer läuft im Hintergrund weiter).
                let dv = if cmd.name == "dv_frame" {
                    // Der DV-Server lehnt nach seiner Wartezeit ab und lässt die Antwort fallen.
                    Some(k.dv_frame(&cmd.payload, || reply.as_ref().is_none_or(|tx| !tx.is_closed())).await)
                } else if cmd.name.starts_with("dv_") && cmd.name != "dv_feed_in_limit" {
                    k.dv_command(&cmd.name, &cmd.payload).await
                } else {
                    None
                };
                let r = match dv {
                    Some(v) => Ok(json!({"status": 200, "body": v})),
                    None => k.handle_command(&cmd.name, &cmd.payload).await,
                };
                let Some(tx) = reply else { continue };
                match r {
                    // Auf die Platte wartet nur diese Antwort, nicht das Postfach.
                    Ok(a) if matches!(cmd.name.as_str(), "rules_set" | "rules_toggle") => {
                        let k = k.clone();
                        tokio::spawn(async move { drop(tx.send(Ok(k.confirm_rules(a).await))) });
                    }
                    r => drop(tx.send(r)),
                }
            }
        }));
        Ok(kern)
    }

    /// Not-Halt und Freigabe: eigenes Postfach mit Vorrang, eigene Aufgabe. Das Tor schließt schon beim Eintreffen.
    fn serve_emergency_stop(&self, ctx: &Ctx, kern: &Arc<Kern>) -> anyhow::Result<()> {
        let (arrive, gate) = (Arc::downgrade(kern), ctx.gate.clone());
        let mut inbox = ctx.bus.register_priority(
            BUS_TARGET,
            Priority {
                names: &["emergency_stop", "emergency_resume"],
                on_arrival: Arc::new(move |cmd| {
                    if cmd.name == "emergency_stop"
                        && let Some(k) = arrive.upgrade()
                    {
                        k.press_emergency_stop(&actor_of(&cmd.payload));
                    }
                }),
                stamp: Arc::new(move || gate.halt_presses()),
            },
        )?;
        let (k, halt) = (kern.clone(), self.halt.clone());
        self.push_task(tokio::spawn(async move {
            loop {
                let env = tokio::select! {
                    biased;
                    () = halt.wait() => return,
                    e = inbox.recv() => e,
                };
                let Some(env) = env else { return };
                let actor = actor_of(&env.cmd.payload);
                let (status, body) = if env.cmd.name == "emergency_stop" {
                    k.enter_emergency_stop(&actor).await
                } else {
                    match k.resume_emergency_stop(&actor, env.stamp, || env.abandoned()).await {
                        Some(r) => r,
                        None => continue,
                    }
                };
                env.respond(Ok(json!({"status": status, "body": body})));
            }
        }));
        Ok(())
    }

    /// Läuft gerade die Rücknahme der Geräte nach einem Not-Halt (`_notHaltNeutralizing`)?
    fn not_halt_neutralizing(&self) -> bool {
        self.kern().is_some_and(|k| k.ctx.ports.ctrl_view.get().get("_notHaltNeutralizing") == Some(Value::Bool(true)))
    }

    /// Schleifen und Postfach anhalten; ein laufender Takt bekommt [`HALT_GRACE`].
    async fn halt(&self) {
        self.halt.trigger();
        let tasks: Vec<_> = self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..).collect();
        let start = tokio::time::Instant::now();
        for t in tasks {
            // Eine laufende Not-Halt-Rücknahme wird nicht abgebrochen (Node: der Handler läuft zu Ende): sonst bliebe der
            // Halt gespeichert, die Rücknahme der Geräte aber halb und würde nach dem Neustart nicht nachgeholt.
            let grace = if self.not_halt_neutralizing() { NOT_HALT_GRACE } else { HALT_GRACE };
            let mut t = AbortOnDrop(t);
            let _ = tokio::time::timeout_at(start + grace, &mut t.0).await;
        }
        if let Some(k) = self.kern() {
            k.last_release_attempt().await;
            if let Ok(st) = k.st.try_lock() {
                k.persist_setpoint(&st, true);
            }
            k.flush_control_state().await;
            k.flush_keepalive_rows().await;
        }
    }
}

/// Absender aus der Nutzlast (Node `actorContext`).
fn actor_of(payload: &Value) -> Actor {
    let s = |k: &str| payload.get("actor").and_then(|a| a.get(k)).and_then(Value::as_str).map(str::to_owned);
    Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") }
}

/// Befehl, der am Gerät schreiben würde, aber nicht mehr gilt: Ablehnung in der Form des jeweiligen Befehls. `stale` = vor dem
/// letzten Not-Halt eingereiht. Einstellungen, Regeln und Pläne sind keine Schreibbefehle und bleiben gültig.
fn refuse(env: &Envelope, stale: bool) -> Option<Value> {
    let late = env.abandoned();
    match env.cmd.name.as_str() {
        "control_write" | "curtailment_test_start" if stale || late => {
            Some(json!({"status": 409, "body": {"ok": false, "error": "emergency_stop_active"}}))
        }
        "apply_control_target" if stale || late => Some(json!({"ok": false, "blocked": true, "error": "emergency_stop_active"})),
        "dv_feed_in_limit" if stale => Some(json!({"status": 409, "body": {"ok": false, "error": "emergency_stop_active"}})),
        "dv_frame" if stale => Some(json!({"status": 200, "body": {"ok": false, "error": "nothalt"}})),
        _ => None,
    }
}

/// Vorlauf des Regeltakts in [`Phase::Store`], als erster Dienst angemeldet: gespeicherter Not-Halt, Steuerzustand und
/// Postfach stehen, bevor irgendein Dienst steuert oder ein Listener (HTTP, DV-Modbus, App, MQTT) Befehle annimmt.
pub struct SchedulerState(pub Arc<Scheduler>);

#[async_trait]
impl Service for SchedulerState {
    fn name(&self) -> &'static str {
        "schedulerState"
    }

    fn phase(&self) -> Phase {
        Phase::Store
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Halt
    }

    /// Ohne Frist: ohne geladenen Not-Halt startet nichts weiter.
    fn start_deadline(&self) -> Option<Duration> {
        None
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        self.0.prepare(&ctx).await.map(|_| ())
    }

    /// Nötig, wenn das Stoppsignal vor dem Start des Regeltakts kam; sonst schon angehalten.
    async fn stop(&self) {
        self.0.halt().await;
    }
}

/// Port `ConfigSaved`: Node `applyLoadedConfig` (`server.js:649–651`) übernimmt nach jedem Speichern die Standardwerte
/// aus der geladenen Config in `state.schedule.config`.
struct KernConfigSaved(std::sync::Weak<Kern>);

impl dvhub_core::ports::ConfigSaved for KernConfigSaved {
    fn after_save(&self, _changed: &[String], effective: &Value) {
        let Some(kern) = self.0.upgrade() else { return };
        // Sofort, wenn der Zustand frei ist; sonst gleich danach im Hintergrund. Ein laufender Takt übernimmt die
        // wartenden Werte, bevor er selbst speichert (`apply_pending_defaults`).
        *kern.pending_defaults.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(effective.clone());
        if let Ok(mut st) = kern.st.try_lock() {
            kern.apply_pending_defaults(&mut st);
            return;
        }
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                let mut st = kern.st.lock().await;
                kern.apply_pending_defaults(&mut st);
            });
        }
    }
}

/// Kern aufsetzen (ohne Schleifen): Lese-Modus, Zustandsdatei, Regeln. Für Tests.
pub async fn boot(ctx: &Ctx) -> Arc<Kern> {
    let kern = boot_state(ctx).await;
    kern.drop_migrated_rules_from_config().await;
    kern
}

async fn boot_state(ctx: &Ctx) -> Arc<Kern> {
    if crate::read_only_guard::read_only_from_env() {
        ctx.gate.force_read_only();
        ctx.events.push("read_only_mode", json!({"text": "DVHUB_READ_ONLY=1: keine Schreibzugriffe auf die Anlage"}), Severity::Warn);
    }
    let kern = Kern::new(ctx.clone());
    // Sperr-Flaggen für die Akku-Aktuatoren (`dvhub-actuators`).
    ctx.ports.control_state.install(kern.control_state_view());
    // `state.ctrl` lesbar für `dvhub-grid`/`dvhub-iface`.
    ctx.ports.ctrl_view.install(kern.ctrl_view());
    ctx.ports.config_saved.add("kern-schedule-defaults", Arc::new(KernConfigSaved(Arc::downgrade(&kern))));
    // Konfig-Export/-Import tragen die Hand-Regeln des Zeitplans mit (Node `getManualScheduleRules`).
    ctx.ports.schedule_rules.install(Arc::new(crate::commands::KernScheduleRules(Arc::downgrade(&kern))));
    kern.load_control_state().await;
    kern.load_schedule_rules().await;
    {
        let mut st = kern.st.lock().await;
        kern.load_dv_seq_files(&mut st);
        kern.adopt_after_restart(&mut st);
        kern.publish(&st);
    }
    kern
}

impl Kern {
    /// `schedule-rules.json` beim Start (Node server.js 778–790): gespeicherte Hand-Regeln ersetzen die aus der
    /// Konfig, Plan-Regeln bleiben.
    pub async fn load_schedule_rules(&self) {
        let file = self.ctx.paths.state_file(crate::rule_store::SCHEDULE_RULES_FILE);
        let Some(read) = crate::rule_store::read(&file) else {
            self.migrate_rules_from_config(&file).await;
            return;
        };
        let stored = match read {
            Ok(r) => r,
            Err(e) => {
                self.report_broken_rules(&file, &e);
                Vec::new()
            }
        };
        let manual = crate::rule_store::normalize_manual_rules(&stored, self.ctx.clock.now_ms());
        // Der Merker „lief schon“ gilt weiter: Ist das Fenster inzwischen vorbei, schaltet der erste Takt die Regel ab.
        let manual = dvhub_control::schedule_runtime::adopt_was_active_markers(&stored, &manual);
        let mut st = self.st.lock().await;
        let mut rules: Vec<Value> =
            st.rules().into_iter().filter(|r| r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")).collect();
        rules.extend(manual.iter().cloned());
        st.set_rules(rules);
        crate::rule_store::prime(&manual, &self.rule_store_last);
        self.publish(&st);
    }

    /// Unlesbare Regeldatei (T9-2): Kopie daneben legen, bevor die nächste Regel sie ersetzt, und sichtbar melden.
    fn report_broken_rules(&self, file: &std::path::Path, error: &str) {
        tracing::error!("schedule-rules.json unlesbar: {error}");
        let copy = dvhub_config::load::preserve_broken_config(file, self.ctx.clock.now_ms());
        let copy = copy.as_deref().and_then(std::path::Path::file_name).map(|n| n.to_string_lossy().into_owned());
        self.log("schedule_rules_unreadable", serde_json::json!({"error": error, "brokenCopy": copy}), Severity::Error);
        let saved = copy.map_or_else(
            || "Eine Sicherungskopie ließ sich nicht anlegen.".to_string(),
            |c| format!("Der beschädigte Stand liegt als „{c}“ im Datenordner."),
        );
        let msg = format!(
            "Zeitplan: Die gespeicherten Handregeln (schedule-rules.json) waren beim Start nicht lesbar und gelten nicht. {saved} Bitte die Regeln im Zeitplan prüfen und neu anlegen."
        );
        self.ctx.state.warn("schedule_rules_unreadable", &msg, true);
    }

    /// Erster Start mit eigener Ablage (Node server.js:781–796): die Regeln aus der Config übernehmen und die Datei
    /// schreiben (auch leer). Aus der Config nimmt sie [`Self::drop_migrated_rules_from_config`].
    async fn migrate_rules_from_config(&self, file: &std::path::Path) {
        let now = self.ctx.clock.now_ms();
        let from_config = {
            let st = self.st.lock().await;
            crate::rule_store::normalize_manual_rules(&st.rules(), now)
        };
        let saved = crate::rule_store::save_forced(file, &from_config, now, &self.rule_store_last);
        if !self.rule_save_outcome("schedule_rules_store_error", saved) {
            return;
        }
        tracing::info!("Zeitplan-Regeln aus der Config übernommen: {}", from_config.len());
        self.rules_migrated.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Übernommene Regeln aus der Config nehmen (Node `dropMigratedRulesFromConfig`, server.js:1170): erst, wenn die
    /// Ablage geschrieben ist und der Start weit genug ist, denn das Speichern weckt andere Dienste.
    pub async fn drop_migrated_rules_from_config(&self) {
        // Lesen und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
        self.ctx.config.clone().with_edit_lock(self.drop_migrated_rules_locked()).await
    }

    async fn drop_migrated_rules_locked(&self) {
        if !self.rules_migrated.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let loaded = self.ctx.config.current();
        let has_rules = loaded.raw_config.pointer("/schedule/rules").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        if !has_rules {
            return;
        }
        let mut next = loaded.raw_config.clone();
        if let Some(sched) = next.get_mut("schedule").and_then(Value::as_object_mut) {
            sched.remove("rules");
        }
        if let Err(e) = self.ctx.ports.config_writer.get().save_and_apply(&self.ctx, next).await {
            tracing::error!("Regeln nicht aus der Config entfernt: {e}");
        }
    }

    /// DV-Lease und LUOX-Teilvorgabe abgelaufen (Node `expireLeaseIfNeeded`, `crate::dv_luox`).
    pub async fn expire_lease_if_needed(&self) {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let before = (st.ctrl.clone(), st.dv_luox.clone());
        Box::pin(self.expire_lease_locked(st)).await;
        if (&st.ctrl, &st.dv_luox) != (&before.0, &before.1) {
            self.publish(st);
        }
    }

    /// Ein Bus-Befehl → `{status, body}`.
    pub async fn handle_command(&self, name: &str, payload: &Value) -> Result<Value, CommandError> {
        let body = payload.get("body").cloned().unwrap_or(json!({}));
        let act = actor_of(payload);
        if name == "apply_control_target" {
            return Ok(self.apply_control_target_command(payload).await);
        }
        let (status, out) = match name {
            "rules_set" => self.set_schedule_rules(&body).await,
            "rules_toggle" => self.toggle_schedule_rules(&body).await,
            "config_set" => self.set_schedule_config(&body).await,
            "control_write" => {
                let target = match body.get("target") {
                    Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                    _ => String::new(),
                };
                let value = dvhub_config::js::to_number(body.get("value").or(Some(&Value::Null)).filter(|v| !v.is_null()));
                let value = if body.get("value").is_none() { f64::NAN } else { value };
                self.apply_manual_control_write(
                    &target,
                    value,
                    body.get("persist") == Some(&Value::Bool(true)),
                    body.get("clear") == Some(&Value::Bool(true)),
                    "api_manual_write",
                    &act,
                )
                .await
            }
            "emergency_stop" => self.set_emergency_stop(true, &act).await,
            "emergency_resume" => self.set_emergency_stop(false, &act).await,
            "curtailment_test_status" => self.curtailment_test_status().await,
            "curtailment_test_start" => {
                let mode = match body.get("mode") {
                    Some(v) if dvhub_config::js::truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                    _ => String::new(),
                };
                let minutes = if body.get("minutes").is_none() { f64::NAN } else { dvhub_config::js::to_number(body.get("minutes")) };
                self.curtailment_test_start(&mode, minutes, body.get("blockCharge") == Some(&Value::Bool(true)), act.ip.as_deref()).await
            }
            "curtailment_test_stop" => self.curtailment_test_stop("operator").await,
            // `dvhub-optimizer` (Node `insertOptimizerRules`): neue Plan-Regeln vorn, Hand- und Automatik-Regeln
            // dahinter; ein vom Bediener abgeschalteter Plan-Slot (`enabled:false`, gleicher `slotTs|target`) bleibt
            // aus. Unter der Kern-Sperre, also ohne Fenster zwischen Lesen und Ersetzen.
            "plan_rules_replace" => {
                const SRC: &str = "forecast_optimizer";
                let incoming: Vec<Value> = body
                    .get("rules")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter(|r| r.get("source").and_then(Value::as_str) == Some(SRC)).cloned().collect())
                    .unwrap_or_default();
                let mut st = self.st.lock().await;
                let old = st.rules();
                let key = |r: &Value| {
                    let js = |k: &str| dvhub_config::js::to_js_string(r.get(k));
                    format!("{}|{}", js("slotTs"), js("target"))
                };
                let disabled: std::collections::HashSet<String> = old
                    .iter()
                    .filter(|r| {
                        r.get("source").and_then(Value::as_str) == Some(SRC)
                            && r.get("enabled") == Some(&Value::Bool(false))
                            && dvhub_config::js::to_number(r.get("slotTs")).is_finite()
                    })
                    .map(key)
                    .collect();
                let n = incoming.len();
                let mut rules: Vec<Value> = incoming
                    .into_iter()
                    .map(|mut r| {
                        if disabled.contains(&key(&r))
                            && let Some(o) = r.as_object_mut()
                        {
                            o.insert("enabled".into(), Value::Bool(false));
                        }
                        r
                    })
                    .collect();
                rules.extend(old.into_iter().filter(|r| r.get("source").and_then(Value::as_str) != Some(SRC)));
                st.set_rules(rules);
                // Node `ctx.persistOptimizerRules?.()` gleich nach dem Einsetzen (services/optimizer/index.js:991).
                self.persist_plan_rules(&st);
                self.publish(&st);
                (200, json!({"ok": true, "count": n}))
            }
            "dv_feed_in_limit" => {
                // Node `ctx.dvFeedInLimit(limitW)` (Einspeisegrenzen-Schiedsrichter `dvhub-watch`): Zahl = setzen, null = zurück.
                let limit = payload.get("limitW").filter(|v| !v.is_null()).map(|v| dvhub_config::js::to_number(Some(v)));
                match self.apply_dv_feed_in_limit(limit).await {
                    Ok(()) => (200, json!({"ok": true})),
                    Err(e) => (500, json!({"ok": false, "error": e.message})),
                }
            }
            // `dvhub-iface`: Status der kleinen Börsenautomatik (`state.schedule.smallMarketAutomation`).
            "sma_status" => {
                let mut st = self.st.lock().await;
                if let Some(v) = payload.get("status") {
                    crate::regeltakt::obj_root(&mut st.schedule).insert("smallMarketAutomation".into(), v.clone());
                    self.publish(&st);
                }
                (200, json!({"ok": true}))
            }
            // `dvhub-iface`: Neu planen unter der Kern-Sperre (Node `regenerateSmallMarketAutomationRules`, ohne Takt).
            "sma_regenerate" => {
                let mut st = self.st.lock().await;
                let now = self.ctx.clock.now_ms();
                self.regenerate_market_automation(&mut st, now);
                self.publish(&st);
                (200, json!({"ok": true}))
            }
            "evaluate_now" => {
                self.evaluate_schedule().await;
                (200, json!({"ok": true}))
            }
            other => return Err(CommandError::UnknownCommand(other.into())),
        };
        Ok(json!({"status": status, "body": out}))
    }
}

impl Kern {
    /// Befehl `apply_control_target`: Node `ctx.applyControlTarget(target, value, source, origin)` für
    /// andere Dienste (Netzanschluss-Wächter: Akku-Hilfe, Sollwert-Decke). Nutzlast `{target, value, source, origin}`
    /// auf oberster Ebene; die Antwort ist das Ergebnis in Node-Form (`{ok, skipped?, reason?, error?, …}`), kein
    /// Routen-Umschlag. `value` wie JS `Number(value)` im Kern (`null` → 0, fehlt → NaN).
    async fn apply_control_target_command(&self, payload: &Value) -> Value {
        let target = payload.get("target").and_then(Value::as_str).unwrap_or_default().to_owned();
        let value = dvhub_config::js::to_number(payload.get("value"));
        let source = match payload.get("source") {
            Some(Value::String(s)) => s.clone(),
            Some(v) if !v.is_null() => dvhub_config::js::to_js_string(Some(v)),
            _ => String::new(),
        };
        let origin = crate::regeltakt::Origin::from_value(payload.get("origin").unwrap_or(&Value::Null));
        let mut st = self.st.lock().await;
        let res = self.apply_control_target(&mut st, &target, value, &source, &origin).await;
        self.publish(&st);
        res
    }
}

fn spawn_every(
    stop: &ShutdownSignal,
    every: impl Fn() -> Duration + Send + 'static,
    f: impl Fn() -> tokio::task::JoinHandle<()> + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    let stop = stop.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = tokio::time::sleep(every()) => {}
                () = stop.wait() => return,
            }
            let _ = (&mut AbortOnDrop(f()).0).await;
        }
    })
}

#[async_trait]
impl Service for Scheduler {
    fn name(&self) -> &'static str {
        "scheduler"
    }

    fn phase(&self) -> Phase {
        Phase::Control
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Halt
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let kern = self.prepare(&ctx).await?;
        kern.drop_migrated_rules_from_config().await;
        let mut tasks = Vec::new();
        // erster Takt sofort, dann im eingestellten Abstand
        let k = kern.clone();
        let cfgh = ctx.config.clone();
        let halt = self.halt.clone();
        tasks.push(tokio::spawn(async move {
            if !halt.is_triggered() {
                k.evaluate_schedule().await;
            }
        }));
        let k = kern.clone();
        tasks.push(spawn_every(
            &self.halt,
            move || Duration::from_millis(evaluate_interval_ms(&cfgh.effective())),
            move || {
                let k = k.clone();
                tokio::spawn(async move { k.evaluate_schedule().await })
            },
        ));
        // Takt der Akku-Treiber für sich: ein langsamer Transfer (SMA: bis Minuten) hält weder den Ablauf der DV-Vorgabe noch die
        // Schreibprüfung auf. Er nimmt die Kern-Sperre nicht; ein Takt läuft wie bisher erst nach dem vorigen.
        let k = kern.clone();
        tasks.push(spawn_every(
            &self.halt,
            || Duration::from_secs(1),
            move || {
                let k = k.clone();
                tokio::spawn(async move { k.ctx.ports.battery.get().tick().await })
            },
        ));
        let k = kern.clone();
        tasks.push(spawn_every(
            &self.halt,
            || Duration::from_secs(1),
            move || {
                let k = k.clone();
                tokio::spawn(async move {
                    k.curtailment_test_sample().await;
                    k.expire_lease_if_needed().await;
                    k.run_due_write_verifies().await;
                })
            },
        ));
        // 5-s-Takt: erst der Nulleinspeise-Deckel, dann die feste Einspeisegrenze – nie gleichzeitig.
        let k = kern.clone();
        tasks.push(spawn_every(
            &self.halt,
            || Duration::from_millis(crate::zero_feed_in::ZFI_TICK_MS),
            move || {
                let k = k.clone();
                tokio::spawn(async move {
                    k.zero_feed_in_tick().await;
                    k.feed_in_cap_tick().await;
                })
            },
        ));
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(tasks);
        Ok(())
    }

    async fn stop(&self) {
        self.halt().await;
    }
}

/// [`dvhub_core::ports::DvFeedInLimit`] über den Kern (Node `scheduler.applyDvFeedInLimit`).
struct KernDvFeedInLimit(Arc<crate::regeltakt::Kern>);

#[async_trait::async_trait]
impl dvhub_core::ports::DvFeedInLimit for KernDvFeedInLimit {
    async fn apply(&self, limit_w: Option<f64>, still_valid: dvhub_core::ports::StillValid) -> dvhub_core::ports::PortResult<()> {
        self.0.apply_dv_feed_in_limit_if(limit_w, still_valid).await.map_err(Into::into)
    }
}
