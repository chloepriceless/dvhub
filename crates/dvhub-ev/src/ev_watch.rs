//! E-Auto-Wache (minütlich) – Port von Node `services/optimizer/ev-watch.js` @84694cce.
//!
//! Je Takt: Ladestand merken, abgelaufenes Einmal-Ziel abräumen, Steckwechsel entprellen (Abstecken kurz vor der
//! einmaligen Abfahrt = Abfahrt), Anmeldung bei EOS entprellen → voller Abgleich + Neuplan (höchstens 5 Versuche),
//! sonst Abfahrt/Ziel/Ladestart/Wertstufen bei Änderung an EOS (`syncEv`).

use crate::ev_departure::{ev_once_cleanup_patch, ev_once_unplug_patch, resolve_ev_departure};
use crate::ev_registration::{compute_ev_registration, plugged_json};
use crate::ev_soc::{EvPlugTracker, resolve_ev_plugged, resolve_ev_soc_reading};
use crate::ev_targets::resolve_ev_targets;
use crate::jsx::{get, is_true, obj, truthy_undef_marke};
use crate::sources::EvSources;
use async_trait::async_trait;
use dvhub_config::js::{stringify, to_js_string};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

/// Was die Wache vom Rest braucht (Node `ctx`, `eosConfigSync`, `requestReplan`, `pushLog`).
#[async_trait]
pub trait EvWatchHost: Send + Sync {
    /// Lesesicht (`ctx`).
    fn sources(&self) -> &dyn EvSources;
    /// `ctx.getRawCfg()`; `None` = kein Speicherweg (dann speichert die Wache nichts).
    fn raw_cfg(&self) -> Option<Value>;
    /// Die gemeinsame Speichersperre der Konfiguration (Befund V-API1); `None` = keine (Tests ohne `Ctx`).
    fn config_handle(&self) -> Option<dvhub_core::ConfigHandle> {
        None
    }
    /// `ctx.saveAndApplyConfig(next)`; `Err` = Node-Fehlertext.
    async fn save_and_apply_config(&self, next: Value) -> Result<(), String>;
    /// Merker vorhanden (`ctx.evSocMemory?.observe` – ohne ihn liest Node den Ladestand gar nicht erst).
    fn has_soc_memory(&self) -> bool {
        false
    }
    /// `ctx.evSocMemory.observe(reading)`.
    fn observe_soc(&self, _reading: Option<&Value>) {}
    /// `eosConfigSync.sync()` (voller Abgleich).
    async fn sync(&self) -> Value;
    /// `eosConfigSync.syncEv()` (nur das Auto).
    async fn sync_ev(&self) -> Value;
    /// `requestReplan(why)`.
    fn request_replan(&self, why: &str);
    /// `pushLog(event, data)`.
    fn push_log(&self, event: &str, data: Value);
    /// Config, aus der Abräumen und Abstecken des Einmal-Ziels rechnen; `None` = `sources().cfg()` (Node, erstes Auto).
    /// Ein weiteres Auto (dvhub#34) sieht hier nur sein eigenes Einmal-Ziel, nicht die Planzeit aus evcc.
    fn once_cfg(&self) -> Option<Value> {
        None
    }
}

/// Node `createEvWatch({ctx, eosConfigSync, requestReplan, pushLog, stableTicks})`.
pub struct EvWatch {
    stable_ticks: u32,
    plug_tracker: EvPlugTracker,
    reg_tracker: EvPlugTracker,
    last_key: Option<String>,
    sync_pending: u32,
    pending_reason: Option<String>,
    last_once_key: HashMap<String, String>,
}

/// Template-Literal-Darstellung eines Felds (`${x}`).
fn tpl(v: Option<&Value>) -> String {
    to_js_string(v)
}

impl EvWatch {
    pub fn new(stable_ticks: u32) -> Self {
        Self {
            stable_ticks,
            plug_tracker: EvPlugTracker::new(stable_ticks),
            reg_tracker: EvPlugTracker::new(stable_ticks),
            last_key: None,
            sync_pending: 0,
            pending_reason: None,
            last_once_key: HashMap::new(),
        }
    }

    /// Einmal-Ziel-Felder in `optimizer.*` speichern (wie `POST /api/ev`). Node `saveOncePatch`. Der Patch wird erst unter
    /// der Sperre aus dem dann gültigen Stand gerechnet: ein gleichzeitig gespeichertes neues Einmal-Ziel räumt er nicht ab.
    async fn save_once_patch(&mut self, host: &dyn EvWatchHost, patch: &(dyn Fn(Value) -> Value + Sync), event: &str) -> bool {
        // Lesen des Stands, Ändern und Speichern unter einer Sperre.
        match host.config_handle() {
            Some(h) => h.with_edit_lock(self.save_once_patch_locked(host, patch, event)).await,
            None => self.save_once_patch_locked(host, patch, event).await,
        }
    }

    async fn save_once_patch_locked(&mut self, host: &dyn EvWatchHost, patch: &(dyn Fn(Value) -> Value + Sync), event: &str) -> bool {
        let patch = &patch(host.once_cfg().unwrap_or_else(|| host.sources().cfg().to_value()));
        let Some(p) = patch.as_object().filter(|p| !p.is_empty()) else {
            self.last_once_key.remove(event);
            return false;
        };
        let Some(raw) = host.raw_cfg() else { return false };
        let mut next = if truthy_undef_marke(Some(&raw)) { raw } else { json!({}) };
        if !next.get("optimizer").is_some_and(|o| o.is_object() || o.is_array()) {
            next["optimizer"] = json!({});
        }
        let mut before = Map::new();
        for k in p.keys() {
            let v = next["optimizer"].get(k).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            before.insert(k.clone(), v);
        }
        let before = Value::Object(before);
        let key = stringify(Some(&json!([before, patch])));
        if self.last_once_key.get(event) == Some(&key) {
            return false;
        }
        self.last_once_key.insert(event.to_string(), key);
        if let Some(o) = next["optimizer"].as_object_mut() {
            for (k, v) in p {
                o.insert(k.clone(), v.clone());
            }
        }
        if let Err(e) = host.save_and_apply_config(next).await {
            self.last_once_key.remove(event);
            host.push_log("ev_once_save_error", obj(vec![("event", json!(event)), ("error", json!(e))]));
            return false;
        }
        host.push_log(event, obj(vec![("before", before), ("patch", patch.clone())]));
        true
    }

    /// Ein Takt (Node `tick(nowMs)`): `{action: off|retry|full|none|ev, …}`.
    pub async fn tick(&mut self, host: &dyn EvWatchHost, now_ms: f64) -> Value {
        let ctx = host.sources();
        if host.has_soc_memory() {
            host.observe_soc(resolve_ev_soc_reading(ctx, now_ms).as_ref());
        }
        self.save_once_patch(host, &|c| ev_once_cleanup_patch(&c, now_ms), "ev_once_expired").await;
        let mut cfg = ctx.cfg();
        let opt = get(Some(&cfg), "optimizer").filter(|o| truthy_undef_marke(Some(o))).cloned().unwrap_or_else(|| json!({}));
        if !is_true(get(Some(&opt), "eosOptimizeEv")) || !truthy_undef_marke(get(get(Some(&opt), "eosProxy"), "enabled")) {
            self.last_key = None;
            self.reg_tracker = EvPlugTracker::new(self.stable_ticks);
            return json!({"action": "off"});
        }

        let plug = self.plug_tracker.update(plugged_json(resolve_ev_plugged(ctx)));
        if plug.changed
            && plug.from == Some(Value::Bool(true))
            && plug.stable == Value::Bool(false)
            && self.save_once_patch(host, &|c| ev_once_unplug_patch(&c, now_ms), "ev_once_departed").await
        {
            cfg = ctx.cfg();
        }

        let st = ctx.optimizer_state();
        let charge_start = is_true(st.get("eos").and_then(|e| e.get("evChargeStart")));
        let stable = self.plug_tracker.stable().cloned().unwrap_or(Value::Null);
        let reg = compute_ev_registration(ctx, &cfg, charge_start, Some(stable), now_ms);
        let preplan = reg.get("mode").and_then(Value::as_str) == Some("preplan");
        let reg_key = format!("{}|{}", tpl(reg.get("register")), preplan);
        let reg_prev = self.reg_tracker.stable().cloned();
        if plug.changed {
            let differs = reg_prev.as_ref().is_some_and(|p| *p != Value::String(reg_key.clone()));
            if get(Some(&opt), "evPlanOnlyWhenPlugged") != Some(&Value::Bool(false)) || differs {
                host.push_log(
                    "ev_plug_change",
                    obj(vec![("from", plug.from.clone().unwrap_or(Value::Null)), ("plugged", plug.stable.clone())]),
                );
                self.sync_pending = 5;
                self.pending_reason = Some(if truthy_undef_marke(Some(&plug.stable)) { "ev_plugged" } else { "ev_unplugged" }.into());
            }
            self.reg_tracker = EvPlugTracker::new(self.stable_ticks);
            self.reg_tracker.update(Value::String(reg_key));
        } else if self.reg_tracker.update(Value::String(reg_key)).changed && self.sync_pending == 0 {
            let was_preplan = reg_prev.as_ref().map_or("undefined".to_string(), |v| to_js_string(Some(v))).ends_with("|true");
            host.push_log(
                "ev_registration_change",
                obj(vec![
                    ("mode", reg.get("mode").cloned().unwrap_or(Value::Null)),
                    ("register", reg.get("register").cloned().unwrap_or(Value::Null)),
                    ("arrivalAt", reg.get("arrivalAt").cloned().unwrap_or(Value::Null)),
                    ("preplanBlocked", reg.get("preplanBlocked").cloned().unwrap_or(Value::Null)),
                    ("reason", reg.get("reason").cloned().unwrap_or(Value::Null)),
                ]),
            );
            self.sync_pending = 5;
            self.pending_reason = Some(
                if preplan && !was_preplan {
                    "ev_preplan"
                } else if !preplan && was_preplan {
                    "ev_preplan_end"
                } else {
                    "ev_registration"
                }
                .into(),
            );
        }

        if self.sync_pending > 0 {
            let res = host.sync().await;
            self.sync_pending -= 1;
            let failed = res.get("ok") == Some(&Value::Bool(false));
            if failed && self.sync_pending > 0 {
                return json!({"action": "retry"});
            }
            if failed {
                let errors = res.get("errors").filter(|e| truthy_undef_marke(Some(e))).cloned().unwrap_or(Value::Null);
                host.push_log("ev_plug_sync_failed", obj(vec![("errors", errors)]));
            }
            self.sync_pending = 0;
            let reason = self.pending_reason.clone().unwrap_or_default();
            host.request_replan(&reason);
            self.last_key = None;
            return obj(vec![("action", json!("full")), ("reason", self.pending_reason.clone().map_or(Value::Null, Value::String))]);
        }

        let d = resolve_ev_departure(&cfg, now_ms);
        let value_supported = is_true(st.get("eos").and_then(|e| e.get("evSocValue")));
        let t = resolve_ev_targets(ctx, &cfg, Some(&reg), value_supported, now_ms);
        let steps = t.get("steps").filter(|s| !s.is_null()).cloned().unwrap_or(Value::Null);
        let key = format!(
            "{}|{}|{}|{}|{}|{}|{}",
            tpl(d.get("enabled")),
            tpl(d.get("departureAt")),
            tpl(d.get("targetSocPct")),
            tpl(reg.get("chargeStartAt")),
            tpl(t.get("minSocPct")),
            tpl(t.get("maxSocPct")),
            stringify(Some(&steps))
        );
        if self.last_key.as_deref() == Some(key.as_str()) {
            return json!({"action": "none"});
        }
        let res = host.sync_ev().await;
        let ok = res.get("ok") == Some(&Value::Bool(true));
        if truthy_undef_marke(res.get("ok")) {
            self.last_key = Some(key);
        }
        json!({"action": "ev", "ok": ok})
    }
}
