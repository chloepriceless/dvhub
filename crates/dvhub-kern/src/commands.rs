//! Befehle aus Leitstand, App und MQTT: Sollwert von Hand, Zeitplan-Regeln, Standardwerte.
//!
//! Port von Node `services/control-commands.js` (`applyManualControlWrite`, `controlFailureStatus`),
//! `runtime-commands.js` (`validateRuntimeCommand`, Teil `control_write`) und den Zeitplan-Routen in
//! `routes-api.js` @84694cce. Gespeichert werden Regeln in `schedule-rules.json` (Node
//! `services/optimizer/rule-store.js` `createScheduleRuleStore`), Standardwerte in `config.json`.

use crate::regeltakt::{Kern, Origin, control_write_bounds_error};
use dvhub_config::js::{to_number, truthy};
use dvhub_core::{Ctx, Severity};
use serde_json::{Value, json};

/// Gültige Ziele eines Writes von Hand.
pub const VALID_CONTROL_TARGETS: [&str; 5] = ["gridSetpointW", "chargeCurrentA", "feedExcessDcPv", "minSocPct", "maxDischargeW"];

/// HTTP-Status eines abgelehnten Writes (Node `controlFailureStatus`).
pub fn control_failure_status(result: &Value) -> u16 {
    let e = result.get("error").map(|v| dvhub_config::js::to_js_string(Some(v))).unwrap_or_default();
    let e = if result.get("error").is_none_or(Value::is_null) { String::new() } else { e };
    if result.get("blocked") == Some(&Value::Bool(true)) || e == "emergency_stop_active" {
        return 409;
    }
    if e.starts_with("Schreibzugriff im Lese-Modus") || e == "write target not enabled in config" || e.starts_with("unsafe address 0") {
        return 409;
    }
    if e == "grid_charge_not_allowed" || e == "grid_discharge_not_allowed" || e == "dv_control_disabled" {
        return 403;
    }
    if ["value_", "charge_current_", "max_discharge_", "feed_excess_", "minsoc_"].iter().any(|p| e.starts_with(p)) {
        return 400;
    }
    if e.starts_with("sunspec address not resolved") {
        return 503;
    }
    502
}

/// Node `validateRuntimeCommand({type:'control_write', payload})` → `Err(Text)`.
pub fn validate_control_write(target: &str, value: f64) -> Result<(), String> {
    if !crate::regeltakt::TARGETS.contains(&target) {
        return Err("control_write target must be gridSetpointW, chargeCurrentA, minSocPct, feedExcessDcPv, or maxDischargeW".into());
    }
    if !value.is_finite() {
        return Err("control_write value must be finite".into());
    }
    Ok(())
}

/// `{status, body}`.
pub type Answer = (u16, Value);

use dvhub_types::jsvalue::merge;

/// Regeln einer Automatik (Börsenautomatik oder Plan) – bleiben serverseitig.
fn is_automation_rule(r: &Value) -> bool {
    dvhub_control::schedule_eval::is_small_market_automation_rule(r)
        || r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")
}

/// Warum eine Hand-Regel nie (richtig) wirken würde: `(Kennung, Text)`. Solche Regeln nimmt DVhub nicht mehr still an.
fn rule_problem(r: &Value) -> Option<(&'static str, String)> {
    let target = r.get("target").and_then(Value::as_str).unwrap_or_default();
    if target != "dcExportMode" && !VALID_CONTROL_TARGETS.contains(&target) {
        return Some(("rule_target_unknown", format!("Das Ziel „{target}“ gibt es nicht.")));
    }
    let time = |k: &str| dvhub_control::schedule_runtime::parse_hhmm(r.get(k));
    let (Some(start), Some(end)) = (time("start"), time("end")) else {
        return Some(("rule_time_invalid", "Beginn und Ende müssen Uhrzeiten von 00:00 bis 23:59 sein.".into()));
    };
    if start == end {
        return Some(("rule_window_empty", "Beginn und Ende sind gleich. Für den ganzen Tag bitte 00:00 bis 23:59 eintragen.".into()));
    }
    // Ein leerer Text oder eine Liste zählte als 0 und würde geschrieben.
    let value = r.get("value").filter(|v| v.is_number() || v.as_str().is_some_and(|s| !s.trim().is_empty()));
    let Some(value) = value.map(|v| to_number(Some(v))).filter(|v| v.is_finite()) else {
        return Some(("rule_value_missing", "Es fehlt ein Wert.".into()));
    };
    if let Some(b) = control_write_bounds_error(target, value) {
        let max = b.get("max").map(|m| format!(" Erlaubt sind höchstens {}.", dvhub_config::js::to_js_string(Some(m)))).unwrap_or_default();
        return Some((
            "rule_value_out_of_range",
            format!("Der Wert {} ist nicht möglich.{max}", dvhub_config::js::number_to_string(value)),
        ));
    }
    let range = match target {
        "minSocPct" => Some((0.0, crate::regeltakt::MAX_MINSOC_PCT)),
        "dcExportMode" => Some((0.0, 1.0)),
        "chargeCurrentA" => Some((0.0, crate::regeltakt::MAX_CHARGE_CURRENT_A)),
        _ => None,
    };
    if let Some((lo, hi)) = range.filter(|(lo, hi)| !(*lo..=*hi).contains(&value)) {
        return Some(("rule_value_out_of_range", format!("Erlaubt sind {lo} bis {hi}.")));
    }
    None
}

impl Kern {
    /// Node `applyManualControlWrite(ctx, {target, value, persist, clear, actor, reason})`.
    pub async fn apply_manual_control_write(
        &self,
        target: &str,
        value: f64,
        persist: bool,
        clear: bool,
        reason: &str,
        actor: &dvhub_core::Actor,
    ) -> Answer {
        if !VALID_CONTROL_TARGETS.contains(&target) {
            return (400, json!({"ok": false, "error": "invalid target"}));
        }
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let cfg = self.ctx.config.effective_resolved();
        if clear {
            if let Some(m) = st.schedule.get_mut("manualOverride").and_then(Value::as_object_mut) {
                m.remove(target);
            }
            let bat = self.ctx.ports.battery.get();
            if target == "gridSetpointW" && bat.supports("sungrow-ems") {
                let _ = bat.revoke("sungrow-ems", "override_cleared", None).await;
            }
            let emu = cfg.get("controlWrite").and_then(|c| c.get(target)).and_then(|c| c.get("emulate")).filter(|e| truthy(Some(e)));
            if let Some(e) = emu.map(|e| dvhub_config::js::to_js_string(Some(e))).filter(|e| e != "sungrow-ems") {
                let _ = bat.revoke(&e, "override_cleared", None).await;
            }
            self.log_by(
                "control_override_cleared",
                json!({"target": target}),
                crate::regeltakt::infer_severity("control_override_cleared"),
                actor,
            );
            self.publish(st);
            return (200, json!({"ok": true, "cleared": true, "target": target}));
        }
        if let Some(b) = control_write_bounds_error(target, value) {
            return (400, merge(json!({"ok": false}), b));
        }
        if target == "minSocPct" && !(0.0..=crate::regeltakt::MAX_MINSOC_PCT).contains(&value) {
            return (400, json!({"ok": false, "error": "minsoc_out_of_range", "max": crate::regeltakt::MAX_MINSOC_PCT}));
        }
        if let Err(e) = validate_control_write(target, value) {
            return (400, json!({"ok": false, "error": e}));
        }
        let now = self.ctx.clock.now_ms();
        let mo = st.schedule.get("manualOverride").and_then(|m| m.get(target)).cloned();
        let ov = if persist {
            json!({"value": dvhub_config::js::num(value), "at": now, "persistent": true})
        } else {
            json!({"value": dvhub_config::js::num(value), "at": now})
        };
        crate::regeltakt::set_override(st, target, Some(ov));
        let result = self.apply_control_target(st, target, value, reason, &Origin::default()).await;
        let ok = result.get("ok") == Some(&Value::Bool(true));
        if !ok {
            crate::regeltakt::set_override(st, target, mo);
        }
        self.log_by(
            "control_write",
            json!({"target": target, "value": dvhub_config::js::num(value), "result": if ok { "applied" } else { "rejected" },
                   "error": result.get("error").cloned().unwrap_or(Value::Null)}),
            crate::regeltakt::infer_severity("control_write"),
            actor,
        );
        if ok {
            // Absender (IP, Browser, Sitzung) bis in die Datenbank (Node `writeManualOverride({...actor})`, V-DB P2).
            self.control_event_by("manual_override", target, Some(value), reason, "manual", json!({}), actor);
        }
        self.publish(st);
        let status = if ok { 200 } else { control_failure_status(&result) };
        (status, result)
    }

    /// `POST /api/schedule/rules` (Node routes-api.js 9071).
    pub async fn set_schedule_rules(&self, body: &Value) -> Answer {
        let Some(rules) = body.get("rules").and_then(Value::as_array) else {
            return (400, json!({"ok": false, "error": "rules array required"}));
        };
        let valid = rules.iter().all(|r| {
            r.is_object() && r.get("target").is_some_and(Value::is_string) && r.get("value").is_none_or(|v| to_number(Some(v)).is_finite())
        });
        if !valid {
            return (400, json!({"ok": false, "error": "invalid rule structure"}));
        }
        if body.get("replaceDcFeedRules").is_some_and(|v| !v.is_boolean()) {
            return (400, json!({"ok": false, "error": "replaceDcFeedRules must be boolean"}));
        }
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let current = st.rules();
        let manual_in: Vec<Value> = rules.iter().filter(|r| !is_automation_rule(r)).cloned().collect();
        // Nur neue und geänderte Regeln: Eine alte, wirkungslose Regel darf das Speichern der anderen nicht verhindern.
        let same = |a: &Value, b: &Value| ["target", "start", "end", "value"].iter().all(|k| a.get(k) == b.get(k));
        let refused =
            manual_in.iter().filter(|r| !current.iter().any(|c| same(c, r))).find_map(|r| rule_problem(r).map(|(e, text)| (r, e, text)));
        if let Some((r, error, text)) = refused {
            let at = |k: &str| r.get(k).map_or("?".into(), |v| dvhub_config::js::to_js_string(Some(v)));
            return (400, json!({"ok": false, "error": error, "detail": format!("Regel {}–{}: {text}", at("start"), at("end"))}));
        }
        let incoming = dvhub_control::schedule_runtime::adopt_was_active_markers(&current, &manual_in);
        let automation: Vec<Value> = current.iter().filter(|r| is_automation_rule(r)).cloned().collect();
        let is_dc = |r: &Value| r.get("target").and_then(Value::as_str) == Some("feedExcessDcPv");
        let existing_dc: Vec<Value> = current.iter().filter(|r| is_dc(r) && !is_automation_rule(r)).cloned().collect();
        let incoming_dc: Vec<Value> = incoming.iter().filter(|r| is_dc(r)).cloned().collect();
        let other: Vec<Value> = incoming.iter().filter(|r| !is_dc(r)).cloned().collect();
        let replace = body.get("replaceDcFeedRules") == Some(&Value::Bool(true));
        let dc = if replace || !incoming_dc.is_empty() { incoming_dc } else { existing_dc.clone() };
        let removed = existing_dc
            .iter()
            .filter(|r| {
                !dc.iter().any(|d| d == *r) && !dc.iter().any(|d| d.get("id").is_some_and(|i| !i.is_null() && Some(i) == r.get("id")))
            })
            .count();
        let (n_other, n_dc, n_auto) = (other.len(), dc.len(), automation.len());
        let mut all = other;
        all.extend(dc);
        all.extend(automation);
        let count = all.len();
        st.set_rules(all);
        self.info(
            "schedule_rules_updated",
            json!({"manual": n_other, "dcFeed": n_dc, "dcFeedRemoved": removed, "replaceDcFeedRules": replace, "automation": n_auto}),
        );
        let saved = self.persist_rules(st, "operator_manual", false).saved;
        self.publish(st);
        (200, note_unsaved(json!({"ok": true, "count": count}), saved))
    }

    /// `POST /api/schedule/rules/toggle`.
    pub async fn toggle_schedule_rules(&self, body: &Value) -> Answer {
        let ids: Vec<String> = body
            .get("ids")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        if ids.is_empty() {
            return (400, json!({"ok": false, "error": "ids array required"}));
        }
        let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
            return (400, json!({"ok": false, "error": "enabled boolean required"}));
        };
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let mut rules = st.rules();
        let mut toggled = 0u32;
        for r in &mut rules {
            if r.get("id").and_then(Value::as_str).is_some_and(|id| ids.iter().any(|x| x == id))
                && let Some(m) = r.as_object_mut()
            {
                m.insert("enabled".into(), json!(enabled));
                // Aus- und Einschalten von Hand: Die Regel gilt als neu.
                m.shift_remove(dvhub_control::schedule_eval::RAN);
                m.shift_remove(dvhub_control::schedule_eval::RAN_UNTIL);
                toggled += 1;
            }
        }
        if toggled == 0 {
            return (404, json!({"ok": false, "error": "no matching rules"}));
        }
        st.set_rules(rules);
        self.info("schedule_rule_toggled", json!({"ids": ids, "enabled": enabled, "toggled": toggled}));
        let saved = self.persist_rules(st, "operator_manual", false).saved;
        self.publish(st);
        (200, note_unsaved(json!({"ok": true, "toggled": toggled}), saved))
    }

    /// `POST /api/schedule/config`.
    pub async fn set_schedule_config(&self, body: &Value) -> Answer {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        // Zuerst den wartenden Stand eines vorherigen Config-Speicherns übernehmen; sonst setzte `persist_rules` ihn
        // nach der Eingabe des Bedieners ein und die Antwort „ok“ stimmte nicht mit dem gespeicherten Wert überein.
        self.apply_pending_defaults(st);
        // Erst alles prüfen, dann übernehmen (P02-40).
        let mut changes = serde_json::Map::new();
        for (k, check) in [("defaultGridSetpointW", 0u8), ("defaultChargeCurrentA", 0), ("defaultFeedExcessDcPv", 1)] {
            let Some(v) = body.get(k) else { continue };
            let blank = v.is_null() || v.as_str().is_some_and(|s| s.trim().is_empty());
            // Ohne Netz-Standard bliebe nach einer Regel oder Handvorgabe deren Sollwert am Gerät stehen.
            if k == "defaultGridSetpointW" && blank {
                return (
                    400,
                    json!({"ok": false, "error": "defaultGridSetpointW_required",
                           "detail": "Der Netz-Standard darf nicht leer sein: Er gilt, sobald keine Regel aktiv ist. Für „weder beziehen noch einspeisen“ bitte 0 eintragen."}),
                );
            }
            // `null` hebt den Ladestrom-Standard auf (T12-1; Node machte daraus 0 A).
            if k == "defaultChargeCurrentA" && v.is_null() {
                changes.insert(k.into(), Value::Null);
                continue;
            }
            let n = if blank { f64::NAN } else { to_number(Some(v)) };
            if check == 0 && !n.is_finite() {
                return (400, json!({"ok": false, "error": format!("{k} invalid")}));
            }
            if check == 1 && n != 0.0 && n != 1.0 {
                return (400, json!({"ok": false, "error": "defaultFeedExcessDcPv must be 0 or 1"}));
            }
            changes.insert(k.into(), dvhub_config::js::num(n));
        }
        if let Some(c) = st.schedule.get_mut("config").and_then(Value::as_object_mut) {
            c.extend(changes.clone());
        }
        // Für den Ladestrom gibt es keine Rücknahme (Tor-Richtlinie `Never`, auch im Not-Halt): der letzte Wert bleibt.
        let kept_a = (changes.get("defaultChargeCurrentA") == Some(&Value::Null))
            .then(|| st.last_write("chargeCurrentA").map(|w| to_number(w.get("value"))).filter(|v| v.is_finite()))
            .flatten();
        let config = st.schedule["config"].clone();
        self.info("schedule_config_updated", json!({"config": config}));
        self.unsaved_defaults.add(&changes);
        let snapshot = self.persist_rules(st, "operator_manual", false).changed;
        self.publish(st);
        // Speichern ohne die Kern-Sperre ([`UnsavedDefaults`]).
        drop(g);
        let saved = self.unsaved_defaults.save(&self.ctx).await;
        if saved == Ok(true) && !snapshot {
            self.persist_snapshot(&*self.st.lock().await, "operator_manual");
        }
        let mut out = json!({"ok": true, "config": config});
        if let Some(a) = kept_a {
            out["notice"] = format!(
                "Die Grenze von {} A bleibt im Wechselrichter. Soll der Akku schneller laden, trage hier einen höheren Wert ein.",
                dvhub_config::js::number_to_string(a).replace('.', ",")
            )
            .into();
        }
        (200, note_unsaved(out, saved.is_ok()))
    }

    /// Node `persistConfig(source, {rulesOnly})` (server.js:811): Plan-Regeln nach `optimizer-rules.json`, Hand-Regeln
    /// nach `schedule-rules.json` (normalisiert in den Zustand zurück), bei geänderten Standardwerten `config.json`
    /// (nur ohne `rules_only`); danach, wenn sich Regeln oder Standardwerte geändert haben, der Hook `persist_config`
    /// (Schnappschuss `schedule_snapshots`, Node `telemetryStore.writeScheduleSnapshot`) mit den Hand-Regeln.
    pub(crate) fn persist_rules(&self, st: &mut crate::regeltakt::KernState, source: &str, rules_only: bool) -> Persisted {
        self.apply_pending_defaults(st);
        let now = self.ctx.clock.now_ms();
        // Node `persistOptimizerRules()`: die Plan-Regeln für einen Neustart ablegen.
        self.persist_plan_rules(st);
        let rules = st.rules();
        let file = self.ctx.paths.state_file(crate::rule_store::SCHEDULE_RULES_FILE);
        let manual = crate::rule_store::normalize_manual_rules(&rules, now);
        let merged = dvhub_control::schedule_runtime::merge_loaded_schedule_rules(&rules, &manual);
        let saved = crate::rule_store::save(&file, &merged, now, &self.rule_store_last);
        let ok = saved.is_ok();
        let rules_changed = self.rule_save_outcome("schedule_rules_store_error", saved);
        if rules_changed {
            st.set_rules(merged);
        }
        if !rules_only {
            // Node versucht ein gescheitertes Speichern der Standardwerte beim nächsten `persistConfig` erneut.
            self.unsaved_defaults.retry(&self.ctx);
        }
        if rules_changed {
            self.persist_snapshot(st, source);
        }
        Persisted { changed: rules_changed, saved: ok }
    }

    /// Nur der Merker „lief schon“ einer Hand-Regel ist neu: Datei schreiben, ohne Eintrag in der Regel-Historie.
    pub(crate) fn persist_was_active(&self, st: &crate::regeltakt::KernState) {
        let file = self.ctx.paths.state_file(crate::rule_store::SCHEDULE_RULES_FILE);
        let saved = crate::rule_store::save(&file, &st.rules(), self.ctx.clock.now_ms(), &self.rule_store_last);
        self.rule_save_outcome("schedule_rules_store_error", saved);
    }

    /// Antwort auf eine Regeländerung, sobald die Regeln auf der Platte liegen; sonst mit dem Hinweis „gilt nur bis zum Neustart“.
    pub(crate) async fn confirm_rules(&self, mut answer: Value) -> Value {
        let body = &mut answer["body"];
        if body["ok"] == true && body.get("persisted").is_none() && !self.rules_on_disk().await {
            *body = note_unsaved(body.take(), false);
        }
        answer
    }

    /// Liegen die Hand-Regeln auf der Platte? Nur ohne die Kern-Sperre rufen; wartet höchstens [`RULES_ANSWER`].
    async fn rules_on_disk(&self) -> bool {
        let file = self.ctx.paths.state_file(crate::rule_store::SCHEDULE_RULES_FILE);
        tokio::task::spawn_blocking(move || dvhub_core::durable::outcome(&file, RULES_ANSWER).is_ok()).await.unwrap_or(false)
    }

    /// Hook `persist_config` (Schnappschuss `schedule_snapshots`) mit den Hand-Regeln und Standardwerten.
    fn persist_snapshot(&self, st: &crate::regeltakt::KernState, source: &str) {
        let manual_now = dvhub_control::schedule_runtime::sanitize_persisted_schedule_rules(Some(&Value::Array(st.rules())));
        self.hooks().persist_config(source, &manual_now, &st.schedule["config"]);
    }

    /// Node `persistOptimizerRules()`: nur die Plan-Regeln, Fehler wie bei den Hand-Regeln behandelt.
    pub(crate) fn persist_plan_rules(&self, st: &crate::regeltakt::KernState) {
        let file = self.ctx.paths.state_file(crate::rule_store::OPTIMIZER_RULES_FILE);
        let saved = crate::rule_store::save_optimizer(&file, &st.rules(), self.ctx.clock.now_ms(), &self.optimizer_store_last);
        self.rule_save_outcome("optimizer_rules_store_error", saved);
    }

    /// Node `saveRules(store, event, …)`: `true` = geschrieben; ein Fehler kommt nur beim ersten Mal einer Störung
    /// ins Protokoll, ein Erfolg hebt die Störung auf.
    pub(crate) fn rule_save_outcome(&self, event: &'static str, saved: Result<bool, String>) -> bool {
        let mut failed = self.failed_rule_saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match saved {
            Ok(written) => {
                failed.remove(event);
                written
            }
            Err(e) => {
                if failed.insert(event) {
                    self.log(event, json!({"error": e}), Severity::Warn);
                }
                false
            }
        }
    }

    /// Node `retryFailedRuleSave()`: gescheitertes Speichern der Regeln mit dem dann aktuellen Stand nachholen.
    pub(crate) fn retry_failed_rule_save(&self, st: &mut crate::regeltakt::KernState) {
        let pending = !self.failed_rule_saves.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_empty();
        if pending {
            self.persist_rules(st, "rules_save_retry", true);
        }
    }
}

/// So lange wartet die Antwort an den Bediener auf die Platte.
const RULES_ANSWER: std::time::Duration = std::time::Duration::from_secs(5);

/// Ergebnis von [`Kern::persist_rules`] für die Hand-Regeln.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Persisted {
    /// Die Datei wurde neu geschrieben.
    pub changed: bool,
    /// Der Stand liegt auf der Platte (geschrieben oder unverändert); `false` = Schreiben gescheitert.
    pub saved: bool,
}

/// Nicht gespeichert (QUER-20): die Änderung gilt im laufenden Dienst, das Schreiben wird wiederholt.
fn note_unsaved(mut out: Value, saved: bool) -> Value {
    if !saved {
        let text = "Die Änderung ist aktiv, ließ sich aber nicht speichern und gilt nur bis zum Neustart. Bitte freien Speicherplatz und Schreibrechte prüfen.";
        let notice = out.get("notice").and_then(Value::as_str).map_or(text.to_string(), |n| format!("{n} {text}"));
        out["persisted"] = json!(false);
        out["notice"] = notice.into();
    }
    out
}

/// Vom Bediener gesetzte Standardwerte auf dem Weg in die `config.json`. Gespeichert wird **ohne** die Kern-Sperre: Wer die
/// Speichersperre hält (Import), darf auf den Kern warten, nie umgekehrt – sonst stünde der Regeltakt.
#[derive(Default)]
pub struct UnsavedDefaults(std::sync::Mutex<DefaultsMaps>);

#[derive(Default)]
struct DefaultsMaps {
    /// Noch nicht gespeichert; gehen einem geladenen Stand der Config vor.
    open: serde_json::Map<String, Value>,
    /// Gescheitert; beim nächsten Speichern erneut, außer die Config wurde inzwischen neu geladen.
    failed: serde_json::Map<String, Value>,
}

impl UnsavedDefaults {
    fn maps(&self) -> std::sync::MutexGuard<'_, DefaultsMaps> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn add(&self, changes: &serde_json::Map<String, Value>) {
        self.maps().open.extend(changes.clone());
    }

    /// Nach dem Laden eines neuen Stands der Config: was der Bediener gesetzt hat und noch unterwegs ist.
    pub(crate) fn after_load(&self) -> serde_json::Map<String, Value> {
        let mut m = self.maps();
        m.failed.clear();
        m.open.clone()
    }

    fn retry(self: &std::sync::Arc<Self>, ctx: &Ctx) {
        {
            let mut m = self.maps();
            if m.failed.is_empty() {
                return;
            }
            let failed = std::mem::take(&mut m.failed);
            for (k, v) in failed {
                m.open.entry(k).or_insert(v);
            }
        }
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let (me, ctx) = (std::sync::Arc::clone(self), ctx.clone());
            h.spawn(async move {
                let _ = me.save(&ctx).await;
            });
        }
    }

    /// Geänderte Standardwerte speichern (Node `persistConfig` → `saveAndApplyConfig`): Lesen, Ändern und Speichern unter der
    /// gemeinsamen Speichersperre, mit allen Folgen eines Speicherns. `Ok(true)` = geschrieben, `Ok(false)` = unverändert.
    async fn save(&self, ctx: &Ctx) -> Result<bool, ()> {
        let body = async {
            let open = self.maps().open.clone();
            let loaded = ctx.config.current();
            let cur = |k: &str| {
                let v = loaded.effective_config.get("schedule").and_then(|s| s.get(k)).cloned();
                if k == "defaultFeedExcessDcPv" { v.filter(|v| !v.is_null()).or(Some(json!(1))) } else { v }
            };
            let changed = open.iter().any(|(k, v)| cur(k).as_ref() != Some(v));
            let result = if changed {
                let mut raw = loaded.raw_config.clone();
                if !raw.is_object() {
                    raw = json!({});
                }
                if let Some(m) = raw.as_object_mut() {
                    let s = m.entry("schedule").or_insert_with(|| json!({}));
                    if !s.is_object() {
                        *s = json!({});
                    }
                    if let Some(s) = s.as_object_mut() {
                        s.extend(open.clone());
                    }
                }
                ctx.ports.config_writer.get().save_and_apply(ctx, raw).await.map(|_| true)
            } else {
                Ok(false)
            };
            let mut m = self.maps();
            // Inzwischen neu gesetzte Werte bleiben für ihr eigenes Speichern stehen.
            m.open.retain(|k, v| open.get(k) != Some(v));
            if result.is_err() {
                m.failed.extend(open);
            }
            result
        };
        ctx.config.with_edit_lock(body).await.map_err(|e| ctx.events.push("config_persist_error", json!({"error": e}), Severity::Error))
    }
}

/// Port `ScheduleRules` (`dvhub-api` Konfig-Export/-Import → `dvhub-kern`): die Hand-Regeln lesen und ersetzen (Node
/// `getManualScheduleRules`/`replaceManualScheduleRules`, server.js:798–810). Hält den Kern schwach, damit der Port im
/// Kontext keinen Kreis bildet.
pub struct KernScheduleRules(pub std::sync::Weak<Kern>);

#[async_trait::async_trait]
impl dvhub_core::ports::ScheduleRules for KernScheduleRules {
    /// Node `sanitizePersistedScheduleRules(state.schedule.rules)`: ohne Plan-Regeln, `_wasActive`, `days`, `oneTime`.
    async fn manual_rules(&self) -> Option<Vec<Value>> {
        let kern = self.0.upgrade()?;
        let st = kern.st.lock().await;
        Some(dvhub_control::schedule_runtime::sanitize_persisted_schedule_rules(Some(&Value::Array(st.rules()))))
    }

    /// Node `replaceManualScheduleRules(rules)`: Plan-Regeln bleiben, die Hand-Regeln werden durch die geprüften
    /// ersetzt (kein Array → leer), danach `persistConfig('config_import')`; Rückgabe: Zahl der Hand-Regeln.
    async fn replace_manual_rules(&self, rules: &[Value]) -> Option<dvhub_core::ports::ReplacedRules> {
        let kern = self.0.upgrade()?;
        let mut g = kern.st.lock().await;
        let st = &mut *g;
        let mut all: Vec<Value> =
            st.rules().into_iter().filter(|r| r.get("source").and_then(Value::as_str) == Some("forecast_optimizer")).collect();
        all.extend(crate::rule_store::normalize_manual_rules(rules, kern.ctx.clock.now_ms()));
        st.set_rules(all);
        let persisted = kern.persist_rules(st, "config_import", false).saved;
        kern.publish(st);
        let count = dvhub_control::schedule_runtime::sanitize_persisted_schedule_rules(Some(&Value::Array(st.rules()))).len();
        drop(g);
        let persisted = persisted && kern.rules_on_disk().await;
        Some(dvhub_core::ports::ReplacedRules { count, persisted })
    }
}
