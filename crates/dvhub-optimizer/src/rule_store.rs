//! Plan-Regeln nach einem Neustart wieder einsetzen (Node `services/optimizer/rule-store.js` @84694cce,
//! `readOptimizerRules`, und `server.js:752–767`).
//!
//! Das Ablegen (`createOptimizerRuleStore().save`) macht der Regeltakt (`dvhub-kern` `rule_store`, Datei
//! `optimizer-rules.json`); hier das Lesen: abgelaufene Slots fallen weg, EOS-Regeln gelten höchstens so lange wie ihr
//! Plan (`plan_age`), das Alter einer Regel ohne `planAt` belegt der gemerkte EOS-Plan (`eos-last-plan.json`).

use crate::eos_service::{StoredPlan, last_eos_plan_path, read_last_eos_plan};
use crate::plan_age::{eos_plan_keep_ms, stored_plan_mark, stored_plan_state};
use crate::schedule_builder::{RuleInput, build_schedule_rules};
use dvhub_core::{Ctx, Severity};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;

/// Node `OPTIMIZER_RULES_FILE`.
pub const OPTIMIZER_RULES_FILE: &str = "optimizer-rules.json";
/// Node `OPTIMIZER_RULE_SOURCE`.
pub const OPTIMIZER_RULE_SOURCE: &str = "forecast_optimizer";

/// Verworfene Regeln beim Lesen (Node `onDrop({expired, unknown})`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Dropped {
    pub expired: u32,
    pub unknown: u32,
}

/// Node `NOT_FROM_SLOT`.
const NOT_FROM_SLOT: [&str; 5] = ["id", "enabled", "start", "end", "planAt"];

/// Node `slotContentKey(rule)`: Inhalt der Regel ohne das, was nicht aus dem Slot kommt, Schlüssel sortiert.
fn slot_content_key(rule: &Value) -> String {
    let mut entries: Vec<(&String, &Value)> = rule
        .as_object()
        .map(|m| m.iter().filter(|(k, _)| !NOT_FROM_SLOT.contains(&k.as_str()) && !k.starts_with('_')).collect())
        .unwrap_or_default();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    dvhub_core::http::json_text(&Value::Array(entries.into_iter().map(|(k, v)| json!([k, v])).collect()))
}

/// Node `readOptimizerRules(file, nowMs, {keepMs, lastPlan, onDrop})` mit `monoMs = 0`. Fehlt oder ist die Datei
/// kaputt → leer.
pub fn read_optimizer_rules(file: &Path, now_ms: f64, keep_ms: f64, last_plan: Option<&StoredPlan>) -> (Vec<Value>, Dropped) {
    let mut dropped = Dropped::default();
    let Some(data) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return (Vec::new(), dropped);
    };
    // Node `createPlanAtLookup(lastPlan)`: Schlüssel der Regeln aus dem gemerkten Plan, einmal gebaut.
    let mut keys: Option<HashSet<String>> = None;
    let mut plan_at_of = |rule: &Value| -> Option<f64> {
        if let Some(p) = rule.get("planAt") {
            return p.as_f64().filter(|x| x.is_finite());
        }
        let last = last_plan.filter(|l| l.at.is_finite())?;
        let set = keys.get_or_insert_with(|| {
            let built = build_schedule_rules(&RuleInput {
                slots: &last.grid_setpoints,
                source: OPTIMIZER_RULE_SOURCE,
                optimizer: "eos",
                timezone: crate::tz::BERLIN,
                plan_at: None,
            })
            .unwrap_or_default();
            built.iter().map(slot_content_key).collect()
        });
        set.contains(&slot_content_key(rule)).then_some(last.at)
    };
    let mut out = Vec::new();
    for r in data.get("rules").and_then(Value::as_array).into_iter().flatten() {
        if r.get("source").and_then(Value::as_str) != Some(OPTIMIZER_RULE_SOURCE) {
            continue;
        }
        let end = crate::jsv::to_number(r.get("slotEndTs"));
        if end.is_finite() && end <= now_ms {
            continue;
        }
        // Alte Platz-schaffen-Regeln (A-P09-40, entfernt) nie wiederherstellen.
        if crate::eos_adapter::is_legacy_room_export(r) {
            continue;
        }
        let mut rule = r.clone();
        if let Some(m) = rule.as_object_mut() {
            m.retain(|k, _| !k.starts_with('_'));
        }
        if rule.get("optimizer").and_then(Value::as_str) == Some("internal") {
            out.push(rule);
            continue;
        }
        let plan_at = plan_at_of(&rule);
        let mark = stored_plan_mark(plan_at.unwrap_or(f64::NAN), now_ms, 0.0);
        match stored_plan_state(plan_at.unwrap_or(f64::NAN), Some(&mark), keep_ms, now_ms, 0.0) {
            "expired" => dropped.expired += 1,
            "unknown" => dropped.unknown += 1,
            _ => {
                if let Some(m) = rule.as_object_mut() {
                    m.insert("planAt".into(), plan_at.map_or(Value::Null, dvhub_config::js::num));
                    m.insert("_stored".into(), mark);
                }
                out.push(rule);
            }
        }
    }
    (out, dropped)
}

/// Dienst `planRules`: setzt die abgelegten Plan-Regeln ein ([`restore_plan_rules`]), gleich nach dem Vorlauf des
/// Regeltakts und vor allem, was Regeln speichert oder auswertet (HTTP, App, erster Takt). Später eingesetzt, hätte ein
/// Speichern davor `optimizer-rules.json` schon mit einer leeren Liste überschrieben.
pub struct PlanRulesRestore;

#[async_trait::async_trait]
impl dvhub_core::Service for PlanRulesRestore {
    fn name(&self) -> &'static str {
        "planRules"
    }
    fn phase(&self) -> dvhub_core::Phase {
        dvhub_core::Phase::Safety
    }
    async fn start(self: std::sync::Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        restore_plan_rules(&ctx).await;
        Ok(())
    }
    async fn stop(&self) {}
}

/// Node server.js:752–767: beim Start die zuletzt gültigen Plan-Regeln wieder einsetzen (abgelaufene Slots fallen weg),
/// der nächste Optimierer-Lauf ersetzt sie. Über den Bus-Befehl `plan_rules_replace` an den Regeltakt (`dvhub-kern`).
pub async fn restore_plan_rules(ctx: &Ctx) {
    let file = ctx.paths.state_file(OPTIMIZER_RULES_FILE);
    let cfg = ctx.config.effective();
    let last = read_last_eos_plan(&last_eos_plan_path(&ctx.paths.data_dir));
    let now = ctx.clock.now_ms() as f64;
    let (restored, dropped) = read_optimizer_rules(&file, now, eos_plan_keep_ms(&cfg), last.as_ref());
    if dropped.expired > 0 || dropped.unknown > 0 {
        tracing::info!("Plan-Regeln verworfen: {} zu alt, {} ohne nachweisbares Alter", dropped.expired, dropped.unknown);
    }
    if restored.is_empty() {
        return;
    }
    let n = restored.len();
    match crate::optimizer::replace_plan_rules(ctx, restored).await {
        Ok(_) => tracing::info!("Plan-Regeln wiederhergestellt: {n}"),
        Err(e) => ctx.events.push("optimizer_rules_restore_error", json!({"error": e.to_string()}), Severity::Warn),
    }
}
