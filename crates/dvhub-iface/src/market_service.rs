//! Kleine Börsenautomatik als Dienst: Port `MarketAutomation` für den Regeltakt und Bus-Postfach `sma` für die Routen
//! `/api/schedule/automation/*` (Node `server.js` `createMarketAutomationBuilder` + `routes-api.js` 9172–9260,
//! `services/mobile-link/automation-view.js` @84694cce).
//!
//! Ablauf wie Node:
//! * Der Regeltakt (`dvhub-kern`) ruft je Takt [`MarketAutomation::regenerate`] mit den aktuellen Regeln, während er seine Sperre
//!   hält. Gerechnet wird ohne Warten ([`replan_now`]); neue Regeln gehen zurück, der Status
//!   (`schedule.smallMarketAutomation`) geht per Bus-Befehl `sma_status` an den Regeltakt.
//! * Erzwungenes Neuplanen (Route `replan`, Konfig gespeichert): Merker `force` setzen, dann Bus-Befehl
//!   `sma_regenerate` an den Regeltakt – der ruft wieder `regenerate` unter seiner Sperre (kein Regelverlust).
//! * Routen: `dvhub-kern` hängt sie ein und reicht sie an das Postfach `sma` weiter (Paket laut `schema/routes.json` `dvhub-kern`).

use crate::market_automation_builder::{self as mab, VICTRON_MIN_SOC_FALLBACK_PCT, replan_now};
use crate::small_market_automation::n;
use async_trait::async_trait;
use dvhub_config::js::to_number;
use dvhub_core::bus::{Command, CommandError, CommandOrigin, Envelope};
use dvhub_core::ports::MarketAutomation;
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::{Ctx, Severity, Slice};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Bus-Name des Dienstes (Routen → hier).
pub const BUS_TARGET: &str = "sma";
/// Bus-Name des Regeltakts (`dvhub-kern`).
pub const SCHEDULER: &str = "scheduler";

/// Node `pushLog`-Stufe aus dem Ereignisnamen.
fn severity(event: &str) -> Severity {
    if event.ends_with("_error") {
        Severity::Error
    } else if event.ends_with("_rejected") || event.ends_with("_stale") {
        Severity::Warn
    } else {
        Severity::Info
    }
}

/// Anfangsstatus wie Node `runtime-state.js`.
pub fn initial_status() -> Value {
    json!({"lastRunDate": null, "lastOutcome": "idle", "generatedRuleCount": 0})
}

// --- Handy-App-Sicht (services/mobile-link/automation-view.js) ------------------------------------------------

const MOBILE_KEYS: [&str; 6] = ["enabled", "searchWindowStart", "searchWindowEnd", "targetSlotCount", "maxDischargeW", "minSocPct"];

fn hhmm_ok(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && ((b[0] == b'0' || b[0] == b'1') && b[1].is_ascii_digit() || b[0] == b'2' && (b'0'..=b'3').contains(&b[1]))
        && (b'0'..=b'5').contains(&b[3])
        && b[4].is_ascii_digit()
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite())
}

fn mobile_valid(key: &str, v: &Value) -> bool {
    match key {
        "enabled" => v.is_boolean(),
        "searchWindowStart" | "searchWindowEnd" => v.as_str().is_some_and(hhmm_ok),
        "targetSlotCount" => v.is_null() || finite(v).is_some_and(|x| x == x.trunc() && (0.0..=24.0).contains(&x)),
        "maxDischargeW" => finite(v).is_some_and(|x| x.abs() <= 100_000.0),
        "minSocPct" => finite(v).is_some_and(|x| (0.0..=100.0).contains(&x)),
        _ => false,
    }
}

/// `plantDischargeW(plant)`: Entladeleistung aus „Meine Anlage“ oder `None`.
fn plant_discharge_w(plant_max: Option<f64>) -> Option<f64> {
    plant_max.filter(|x| x.is_finite() && *x > 0.0)
}

/// Node `mobileAutomationConfigView(config, plant)`.
pub fn mobile_automation_config_view(config: Option<&Value>, plant_max_discharge_w: Option<f64>) -> Value {
    let c = config.and_then(Value::as_object);
    let mut out = Map::new();
    for k in MOBILE_KEYS {
        if let Some(v) = c.and_then(|c| c.get(k))
            && mobile_valid(k, v)
        {
            out.insert(k.into(), v.clone());
        }
    }
    let from_plant = plant_discharge_w(plant_max_discharge_w);
    if let Some(p) = from_plant {
        out.insert("maxDischargeW".into(), n(-p));
    }
    out.insert("maxDischargeFromPlant".into(), json!(from_plant.is_some()));
    Value::Object(out)
}

/// Node `parseMobileAutomationPatch(body, plant)` → `Ok(patch)` oder `Err((status, error))`.
pub fn parse_mobile_automation_patch(body: &Value, plant_max_discharge_w: Option<f64>) -> Result<Map<String, Value>, (u16, String)> {
    let Some(b) = body.as_object() else { return Err((400, "invalid body".into())) };
    let mut patch = Map::new();
    for (k, v) in b {
        if !MOBILE_KEYS.contains(&k.as_str()) {
            return Err((
                400,
                format!(
                    "field_not_allowed:{}",
                    k.encode_utf16().take(40).map(|u| char::from_u32(u32::from(u)).unwrap_or('\u{FFFD}')).collect::<String>()
                ),
            ));
        }
        if k == "maxDischargeW" && plant_discharge_w(plant_max_discharge_w).is_some() {
            return Err((409, "managed_by_plant".into()));
        }
        if !mobile_valid(k, v) {
            return Err((400, format!("{k} invalid")));
        }
        patch.insert(k.clone(), v.clone());
    }
    if patch.is_empty() {
        return Err((400, "nothing to change".into()));
    }
    Ok(patch)
}

/// Erlaubte Felder des Leitstands (Node `allowedKeys`).
pub const ALLOWED_KEYS: [&str; 14] = [
    "enabled",
    "searchWindowStart",
    "searchWindowEnd",
    "targetSlotCount",
    "maxDischargeW",
    "batteryCapacityKwh",
    "inverterEfficiencyPct",
    "minSocPct",
    "aggressivePremiumPct",
    "location",
    "stages",
    "engine",
    "forecastAware",
    "forecastSafetyMarginKwh",
];

// --- Dienst ---------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Inner {
    status: Option<Value>,
    pending_force: bool,
    ctx: Option<Ctx>,
}

/// Der Dienst (zugleich Port `MarketAutomation`).
#[derive(Default)]
pub struct SmaService {
    inner: Mutex<Inner>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl SmaService {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Aktueller Status (`schedule.smallMarketAutomation`).
    pub fn status(&self) -> Value {
        self.lock().status.clone().unwrap_or_else(initial_status)
    }

    /// Kontext setzen (Start; Tests).
    pub fn attach(&self, ctx: Ctx) {
        self.lock().ctx = Some(ctx);
    }

    /// Nächster `regenerate` plant erzwungen (Node `force: true`).
    pub fn request_force(&self) {
        self.lock().pending_force = true;
    }

    /// Node-förmiger Zustand für den Baukasten aus den Scheiben.
    fn snapshot(ctx: &Ctx, rules: &[Value], status: Value) -> Value {
        let s = |sl: Slice| (*ctx.state.get(sl)).clone();
        json!({
            "victron": s(Slice::Victron),
            "epex": s(Slice::Epex),
            "forecast": s(Slice::Forecast),
            "optimizer": s(Slice::Optimizer),
            "schedule": {"rules": rules, "smallMarketAutomation": status},
        })
    }

    /// Ein Lauf (Node `replanNow`) auf dem Stand `rules`; liefert neue Regeln oder `None`.
    pub fn run(&self, ctx: &Ctx, now_ms: i64, rules: &[Value]) -> Option<Vec<Value>> {
        let (status, force) = {
            let mut g = self.lock();
            let f = std::mem::take(&mut g.pending_force);
            (g.status.clone().unwrap_or_else(initial_status), f)
        };
        let cfg = ctx.config.effective();
        let mut state = Self::snapshot(ctx, rules, status.clone());
        // Wechselrichter-Kennlinie aus dem Port (Node replanNow: market-automation-builder.js:700
        // `withPlantBattery(cfg.schedule?.smallMarketAutomation, cfg, measuredCurve(cfg))`; `measuredCurve`
        // (Zeilen 138–140) = `effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.()) || null`). Rohe Kurve übergeben:
        // `replan_now` wendet `effective_inverter_curve` selbst an. Ohne Port/ohne Kurve: `None`
        // (Fail-safe wie Node ohne freigegebene Kennlinie).
        let curve = ctx.ports.inverter_curve.get().get();
        let r = replan_now(&cfg, &mut state, curve.as_ref(), now_ms as f64, force);
        for (e, d) in &r.logs {
            ctx.events.push(e, d.clone(), severity(e));
        }
        let new_status = state.pointer("/schedule/smallMarketAutomation").cloned().unwrap_or_else(initial_status);
        if new_status != status {
            self.lock().status = Some(new_status.clone());
            let bus = ctx.bus.clone();
            if let Ok(h) = tokio::runtime::Handle::try_current() {
                h.spawn(async move {
                    let cmd = Command::new("sma_status", json!({"status": new_status}), CommandOrigin::Internal("sma"));
                    let _ = bus.send(SCHEDULER, cmd).await;
                });
            }
        }
        if !r.rules_changed {
            return None;
        }
        state.pointer("/schedule/rules").and_then(Value::as_array).cloned()
    }

    /// Neu planen lassen (Regeltakt-Befehl `sma_regenerate`); `force` wie Node.
    pub async fn regenerate_via_scheduler(&self, ctx: &Ctx, force: bool) -> Result<(), String> {
        if force {
            self.request_force();
        }
        let cmd = Command::new("sma_regenerate", json!({}), CommandOrigin::Internal("sma"));
        match ctx.bus.call(SCHEDULER, cmd, Duration::from_secs(30)).await {
            Ok(_) => Ok(()),
            Err(e) => {
                // Merker nicht liegen lassen: der nächste reguläre Takt soll nicht erzwungen planen
                if force {
                    self.lock().pending_force = false;
                }
                Err(e.to_string())
            }
        }
    }

    /// Bus-Befehl der Routen → `{status, body}`.
    pub async fn handle_command(self: &Arc<Self>, ctx: &Ctx, name: &str, payload: &Value) -> Result<Value, CommandError> {
        let mobile = payload.get("mobile") == Some(&Value::Bool(true));
        let (code, body) = match name {
            "config_get" => self.config_get(ctx, mobile),
            "config_set" => self.config_set(ctx, payload.get("body").unwrap_or(&Value::Null), mobile, payload.get("actor")).await,
            "replan" => match self.regenerate_via_scheduler(ctx, true).await {
                Ok(()) => {
                    let s = self.status();
                    let f = |k: &str| s.get(k).filter(|v| !v.is_null()).cloned();
                    (
                        200,
                        json!({"ok": true, "generatedRuleCount": f("generatedRuleCount").unwrap_or(json!(0)),
                            "availableEnergyKwh": f("availableEnergyKwh").unwrap_or(Value::Null),
                            "lastOutcome": f("lastOutcome").unwrap_or(Value::Null), "plan": f("plan").unwrap_or(Value::Null)}),
                    )
                }
                Err(e) => {
                    ctx.events.push("sma_replan_error", json!({"error": e}), Severity::Error);
                    (500, json!({"ok": false, "error": e}))
                }
            },
            other => return Err(CommandError::UnknownCommand(other.into())),
        };
        Ok(json!({"status": code, "body": body}))
    }

    fn config_get(&self, ctx: &Ctx, mobile: bool) -> (u16, Value) {
        let cfg = ctx.config.effective();
        let victron = ctx.state.get(Slice::Victron);
        let gm = victron.get("minSocPct").filter(|v| !v.is_null());
        let global_min = match gm.map(|v| to_number(Some(v))) {
            Some(x) if x.is_finite() => n(x),
            _ => n(VICTRON_MIN_SOC_FALLBACK_PCT),
        };
        let sma = cfg.pointer("/schedule/smallMarketAutomation");
        let optimizer_enabled = cfg.pointer("/optimizer/enabled") == Some(&Value::Bool(true));
        if mobile {
            let (_, plant_max, _) = mab::resolve_plant_battery(&cfg, None);
            return (
                200,
                json!({"ok": true, "config": mobile_automation_config_view(sma, plant_max), "optimizerEnabled": optimizer_enabled,
                    "globalMinSocPct": global_min}),
            );
        }
        let config = sma.filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(json!({}));
        // Node routes-api.js:9194: `plantBattery: resolvePlantBattery(getCfg(), effectiveInverterCurve(getCfg(),
        // ctx.inverterCurve?.get?.()) || null)` – die geprüfte Kurve gilt für die Plant-Battery-Felder.
        // (Der Mobile-Zweig bleibt ohne Kurve: Node ruft `resolvePlantBattery(getCfg())` dort ohne Kurve auf.)
        let curve = ctx.ports.inverter_curve.get().get();
        let eff_curve = mab::effective_inverter_curve(&cfg, curve.as_ref());
        (
            200,
            json!({"ok": true, "config": config, "optimizerEnabled": optimizer_enabled,
                "plantBattery": mab::plant_battery_value(&cfg, eff_curve), "globalMinSocPct": global_min}),
        )
    }

    async fn config_set(self: &Arc<Self>, ctx: &Ctx, body: &Value, mobile: bool, actor: Option<&Value>) -> (u16, Value) {
        let Some(b) = body.as_object() else { return (400, json!({"ok": false, "error": "invalid body"})) };
        let cfg = ctx.config.effective();
        let patch: Map<String, Value> = if mobile {
            let (_, plant_max, _) = mab::resolve_plant_battery(&cfg, None);
            match parse_mobile_automation_patch(body, plant_max) {
                Ok(p) => p,
                Err((code, error)) => return (code, json!({"ok": false, "error": error})),
            }
        } else {
            b.iter().filter(|(k, _)| ALLOWED_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        if let Err(e) = save_sma_patch(ctx, &patch).await {
            // Node: saveAndApplyConfig wirft → 500 über den Fehlerpfad des Servers
            return (500, json!({"ok": false, "error": e}));
        }
        if mobile {
            let keys: Vec<&String> = patch.keys().collect();
            let a = actor.cloned().unwrap_or(Value::Null);
            let mut d = json!({"keys": keys});
            if let (Some(m), Some(am)) = (d.as_object_mut(), a.as_object()) {
                for (k, v) in am {
                    m.insert(k.clone(), v.clone());
                }
            }
            ctx.events.push("sma_config_updated", d, Severity::Info);
        }
        // Node: ctx.regenerateSmallMarketAutomationRules() – nicht erzwungen, ohne zu warten
        let (me, c) = (self.clone(), ctx.clone());
        tokio::spawn(async move {
            if let Err(e) = me.regenerate_via_scheduler(&c, false).await {
                c.events.push("sma_regen_error", json!({"error": e}), Severity::Error);
            }
        });
        let now = ctx.config.effective();
        let sma = now.pointer("/schedule/smallMarketAutomation").cloned().unwrap_or(Value::Null);
        if mobile {
            let (_, plant_max, _) = mab::resolve_plant_battery(&now, None);
            return (200, json!({"ok": true, "config": mobile_automation_config_view(Some(&sma), plant_max)}));
        }
        (200, json!({"ok": true, "config": sma}))
    }
}

/// `schedule.smallMarketAutomation` mit `patch` zusammenführen und über den gemeinsamen Speicherweg speichern
/// (Port `ctx.ports.config_writer`, Node `ctx.saveAndApplyConfig(next)`, Rust-Muster dvhub-forecast/src/routes.rs).
/// Das Datei-Schreiben, `publish` und `config_saved` übernimmt der gemeinsame Weg
/// (`dvhub_api::config_routes::save_and_apply`, config_routes.rs:178, inkl. gemeinsamer Speichersperre `ConfigHandle::with_edit_lock`). Einen Eigen-Schreibpfad
/// als Rückfall gibt es nicht: ohne verdrahteten Writer (`NoConfigWriter`) kommt dessen Fehlertext als `Err` zurück,
/// ebenso jeder andere Port-Fehler. (P18-5)
pub async fn save_sma_patch(ctx: &Ctx, patch: &Map<String, Value>) -> Result<Vec<String>, String> {
    // Lesen, Zusammenführen und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    ctx.config.with_edit_lock(save_sma_patch_locked(ctx, patch)).await
}

async fn save_sma_patch_locked(ctx: &Ctx, patch: &Map<String, Value>) -> Result<Vec<String>, String> {
    let cur = ctx.config.current();
    let mut raw = cur.raw_config.clone();
    if !raw.is_object() {
        raw = json!({});
    }
    let root = raw.as_object_mut().ok_or("config")?;
    let sched = root.entry("schedule").or_insert_with(|| json!({}));
    if !sched.is_object() {
        *sched = json!({});
    }
    let sm = sched.as_object_mut().ok_or("schedule")?.entry("smallMarketAutomation").or_insert_with(|| json!({}));
    if !sm.is_object() {
        *sm = json!({});
    }
    let sm = sm.as_object_mut().ok_or("smallMarketAutomation")?;
    let mut changed = Vec::new();
    for (k, v) in patch {
        if sm.get(k) != Some(v) {
            changed.push(format!("schedule.smallMarketAutomation.{k}"));
        }
        sm.insert(k.clone(), v.clone());
    }
    // P18-5: einziger Speicherweg ist der gemeinsame `dvhub-api`-Weg (Sperre, Platzhalter, Anlagengröße, Zeitzone,
    // `config_saved`, geänderte Pfade) – wie Node `saveAndApplyConfig`. Ohne verdrahteten Writer: dessen Fehlertext.
    ctx.ports.config_writer.get().save_and_apply(ctx, raw).await?;
    Ok(changed)
}

impl MarketAutomation for SmaService {
    fn regenerate(&self, now_ms: i64, rules: &[Value]) -> Option<Vec<Value>> {
        let ctx = self.lock().ctx.clone()?;
        self.run(&ctx, now_ms, rules)
    }

    fn regenerate_forced(&self) {
        let Some(ctx) = self.lock().ctx.clone() else { return };
        self.request_force();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let bus = ctx.bus.clone();
            h.spawn(async move {
                let cmd = Command::new("sma_regenerate", json!({}), CommandOrigin::Internal("sma"));
                let _ = bus.call(SCHEDULER, cmd, Duration::from_secs(30)).await;
            });
        }
    }
}

#[async_trait]
impl Service for SmaService {
    fn name(&self) -> &'static str {
        "sma"
    }

    fn phase(&self) -> Phase {
        Phase::Control
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        self.attach(ctx.clone());
        ctx.ports.market_automation.install(self.clone());
        let mut inbox = ctx.bus.register(BUS_TARGET, 16).map_err(|e| anyhow::anyhow!("{e}"))?;
        let me = self.clone();
        let c = ctx.clone();
        let t = tokio::spawn(async move {
            while let Some(env) = inbox.recv().await {
                let Envelope { cmd, reply, .. } = env;
                let r = me.handle_command(&c, &cmd.name, &cmd.payload).await;
                if let Some(tx) = reply {
                    let _ = tx.send(r);
                }
            }
        });
        self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(t);
        Ok(())
    }

    async fn stop(&self) {
        for t in self.tasks.lock().unwrap_or_else(std::sync::PoisonError::into_inner).drain(..) {
            t.abort();
        }
    }
}
