//! „Abregelung testen“ (M14b): Negativpreis- bzw. Direktvermarkter-Abregelung für X Minuten über **genau** den
//! echten Ernstfallpfad (`priceNegative` im Takt bzw. `forcedOff`) mit selbst ablaufender Frist.
//!
//! Port von Node `services/curtailment-test.js` @84694cce. Der Test liegt wie in Node in `state.ctrl.curtailmentTest`;
//! die monotone Frist (A23 b) hält [`crate::regeltakt::KernState::curtailment_test_mono`] (Node `WeakMap runs`).

use crate::regeltakt::{Kern, KernState};
use dvhub_config::js::to_number;
use serde_json::{Value, json};
use std::time::Instant;

pub const MIN_MINUTES: f64 = 1.0;
/// Sicherheits-Obergrenze je Test.
pub const MAX_MINUTES: f64 = 60.0;
/// Begrenzt gegen Speicherwuchs.
pub const MAX_SAMPLES: usize = 60 * (60 + 2);
/// Erlaubte Modi.
pub const MODES: [&str; 2] = ["negativePrice", "dv"];
/// Ereignisse, die das Testprotokoll aus dem Log übernimmt.
pub const PROTOCOL_EVENTS: [&str; 13] = [
    "dv_victron_write",
    "dv_victron_write_error",
    "dv_seq_readback_mismatch",
    "dv_seq_restore_already_set",
    "dv_release_skipped_no_own_block",
    "dv_seq_restore_invalid",
    "negative_price_protection_on",
    "negative_price_protection_off",
    "ctrl_off",
    "ctrl_on",
    "ctrl_lease_expired",
    "sungrow_ems_write",
    "dv_control_seq_budget",
];

/// Restzeit in ms (Node `curtailmentTestRemainingMs`): monoton, wenn die Marke da ist, sonst über die Wanduhr.
pub fn remaining_ms(t: &Value, mono: Option<(Instant, Instant)>, now_ms: i64, mono_now: Instant) -> f64 {
    match mono {
        Some((_, until)) => {
            if until >= mono_now {
                until.duration_since(mono_now).as_millis() as f64
            } else {
                -(mono_now.duration_since(until).as_millis() as f64)
            }
        }
        None => to_number(t.get("until")) - now_ms as f64,
    }
}

fn running(st: &KernState, now: i64, mono_now: Instant) -> bool {
    st.ctrl
        .get("curtailmentTest")
        .is_some_and(|t| t.get("active") == Some(&Value::Bool(true)) && remaining_ms(t, st.curtailment_test_mono, now, mono_now) > 0.0)
}

/// Läuft gerade ein Test (Node `isActive`)?
pub fn is_active(st: &KernState, now: i64, mono_now: Instant) -> bool {
    running(st, now, mono_now)
}

/// „Akku nicht laden“ während des Tests (Node `batteryHoldActive`).
pub fn battery_hold_active(st: &KernState, now: i64, mono_now: Instant) -> bool {
    running(st, now, mono_now) && st.ctrl.get("curtailmentTest").and_then(|t| t.get("blockCharge")) == Some(&Value::Bool(true))
}

/// Öffentliche Sicht (Node `publicView`).
pub fn public_view(st: &KernState, now: i64, mono_now: Instant) -> Value {
    let Some(t) = st.ctrl.get("curtailmentTest").filter(|t| !t.is_null()) else { return Value::Null };
    let active = running(st, now, mono_now);
    let arr = |k: &str| t.get(k).filter(|v| v.is_array()).cloned().unwrap_or(json!([]));
    let samples = arr("samples");
    json!({
        "active": active,
        "mode": t.get("mode"),
        "minutes": t.get("minutes"),
        "blockCharge": t.get("blockCharge") == Some(&Value::Bool(true)),
        "startedAt": t.get("startedAt"),
        "until": t.get("until"),
        "remainingMs": if active { dvhub_config::js::num(remaining_ms(t, st.curtailment_test_mono, now, mono_now).max(0.0)) } else { json!(0) },
        "stoppedAt": t.get("stoppedAt"),
        "stopReason": t.get("stopReason").filter(|v| dvhub_config::js::truthy(Some(v))).cloned().unwrap_or(Value::Null),
        "sampleCount": samples.as_array().map_or(0, Vec::len),
        "samples": samples,
        "events": arr("events"),
    })
}

/// `{status, body}` einer Test-Aktion.
pub type Answer = (u16, Value);

fn with_status(ok: bool, extra: Value) -> Value {
    let mut v = json!({"ok": ok});
    if let (Some(m), Value::Object(e)) = (v.as_object_mut(), extra) {
        m.extend(e);
    }
    v
}

impl Kern {
    /// Node `start({mode, minutes, blockCharge, actor})`.
    pub async fn curtailment_test_start(&self, mode: &str, minutes: f64, block_charge: bool, actor_ip: Option<&str>) -> Answer {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let cfg = self.ctx.config.effective_resolved();
        if !MODES.contains(&mode) {
            return (400, json!({"ok": false, "error": "mode must be negativePrice or dv"}));
        }
        let mins = dvhub_types::js::math_round(if minutes.is_finite() { minutes } else { 0.0 });
        if !(MIN_MINUTES..=MAX_MINUTES).contains(&mins) {
            return (400, json!({"ok": false, "error": "minutes must be 1..60"}));
        }
        if st.paused() {
            return (409, json!({"ok": false, "error": "emergency_stop_active"}));
        }
        if cfg.get("dvControl").and_then(|d| d.get("enabled")) != Some(&Value::Bool(true)) {
            return (409, json!({"ok": false, "error": "dv_control_disabled"}));
        }
        let now = self.ctx.clock.now_ms();
        let mono = self.ctx.clock.mono();
        self.expire_if_due(st, &cfg, now, mono).await;
        if running(st, now, mono) {
            let test = public_view(st, now, mono);
            return (409, json!({"ok": false, "error": "curtailment_test_already_running", "test": test}));
        }
        let forced = st.ctrl_get("forcedOff") == Some(&Value::Bool(true));
        let off_until = dvhub_control::js::or_zero(to_number(st.ctrl_get("offUntil")));
        if mode == "dv"
            && forced
            && (now as f64) < off_until
            && st.ctrl_get("lastSignal").and_then(Value::as_str) != Some("curtailment_test")
        {
            let test = public_view(st, now, mono);
            return (409, json!({"ok": false, "error": "real_dv_restriction_active", "test": test}));
        }
        let until = now + (mins as i64) * 60_000;
        st.set_ctrl(
            "curtailmentTest",
            json!({"active": true, "mode": mode, "minutes": dvhub_config::js::num(mins), "blockCharge": block_charge,
                   "startedAt": now, "until": until, "samples": [], "events": [], "stoppedAt": null, "stopReason": null,
                   "actor": actor_ip}),
        );
        st.curtailment_test_mono = Some((mono, mono + std::time::Duration::from_millis((mins as u64) * 60_000)));
        if mode == "dv" {
            self.set_forced_off(st, &cfg, "curtailment_test", Some(until)).await;
        }
        self.info(
            "curtailment_test_started",
            json!({"mode": mode, "minutes": dvhub_config::js::num(mins), "blockCharge": block_charge,
                   "until": dvhub_types::tz::iso_string(until as f64)}),
        );
        let test = public_view(st, now, mono);
        self.publish(st);
        (200, json!({"ok": true, "test": test}))
    }

    /// Node `stop({actor, reason})`.
    pub async fn curtailment_test_stop(&self, reason: &str) -> Answer {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let now = self.ctx.clock.now_ms();
        let mono = self.ctx.clock.mono();
        let t = st.ctrl_get("curtailmentTest").cloned().unwrap_or(Value::Null);
        if t.get("active") != Some(&Value::Bool(true)) {
            return (200, with_status(true, json!({"alreadyStopped": true, "test": public_view(st, now, mono)})));
        }
        let mode = t.get("mode").and_then(Value::as_str).unwrap_or("").to_owned();
        self.finish(st, reason, now);
        if mode == "dv" && st.ctrl_get("forcedOff") == Some(&Value::Bool(true)) && st.ctrl_get("offUntil") == t.get("until") {
            self.clear_forced_off(st, "curtailment_test_stopped");
        }
        self.info("curtailment_test_stopped", json!({"mode": mode, "reason": reason}));
        let test = public_view(st, now, mono);
        self.publish(st);
        (200, json!({"ok": true, "test": test}))
    }

    /// Node `getStatus()`.
    pub async fn curtailment_test_status(&self) -> Answer {
        let st = self.st.lock().await;
        (200, json!({"ok": true, "test": public_view(&st, self.ctx.clock.now_ms(), self.ctx.clock.mono())}))
    }

    /// Eine Messprobe (Node `sample()`, jede Sekunde).
    pub async fn curtailment_test_sample(&self) {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        if st.ctrl_get("curtailmentTest").and_then(|t| t.get("active")) != Some(&Value::Bool(true)) {
            return;
        }
        let cfg = self.ctx.config.effective_resolved();
        let now = self.ctx.clock.now_ms();
        let mono = self.ctx.clock.mono();
        if self.expire_if_due(st, &cfg, now, mono).await {
            self.publish(st);
            return;
        }
        let n_samples = st.ctrl["curtailmentTest"].get("samples").and_then(Value::as_array).map_or(0, Vec::len);
        if n_samples >= MAX_SAMPLES {
            return;
        }
        let v = self.victron();
        let meter = self.ctx.state.get(dvhub_core::Slice::Meter);
        let num = |x: Option<&Value>| {
            let f = to_number(x);
            if f.is_finite() && x.is_some() { dvhub_config::js::num(f) } else { Value::Null }
        };
        let second = v.get("sungrowSecond").cloned().unwrap_or(json!({}));
        let dc = st
            .schedule
            .get("active")
            .and_then(|a| a.get("feedExcessDcPv"))
            .filter(|x| dvhub_config::js::truthy(Some(x)))
            .map(|a| num(a.get("value")));
        let dc_feed = dc.unwrap_or(Value::Null);
        let t_ms = match st.curtailment_test_mono {
            Some((start, _)) => mono.saturating_duration_since(start).as_millis() as f64,
            None => now as f64 - to_number(st.ctrl["curtailmentTest"].get("startedAt")),
        };
        let pick = |a: &str, b: &str| v.get(a).filter(|x| !x.is_null()).or_else(|| v.get(b));
        let saved: Vec<Value> =
            st.ctrl_get("_dvSeqSaved").and_then(Value::as_object).map(|m| m.keys().map(|k| json!(k)).collect()).unwrap_or_default();
        let sample = json!({
            "tMs": dvhub_config::js::num(t_ms),
            "gridTotalW": num(meter.get("grid_total_w")),
            "pvTotalW": num(v.get("pvTotalW")),
            "pvMasterW": num(pick("sungrowMasterPvW", "pvPowerW")),
            "pvSlaveW": num(second.get("pvPowerW")),
            "battMasterW": num(pick("sungrowMasterBatteryW", "batteryPowerW")),
            "battSlaveW": num(second.get("batteryPowerW")),
            "dcFeed": dc_feed,
            "blocked": if dc_feed.is_null() { Value::Null } else { json!(to_number(Some(&dc_feed)) == 0.0) },
            "forcedOff": st.ctrl_get("forcedOff") == Some(&Value::Bool(true)),
            "negativePriceActive": st.ctrl_get("negativePriceActive") == Some(&Value::Bool(true)),
            "saved": saved,
        });
        if let Some(a) = st.ctrl.get_mut("curtailmentTest").and_then(|t| t.get_mut("samples")).and_then(Value::as_array_mut) {
            a.push(sample);
        }
    }

    async fn expire_if_due(&self, st: &mut KernState, _cfg: &Value, now: i64, mono: Instant) -> bool {
        let Some(t) = st.ctrl_get("curtailmentTest").cloned() else { return false };
        if t.get("active") != Some(&Value::Bool(true)) || remaining_ms(&t, st.curtailment_test_mono, now, mono) > 0.0 {
            return false;
        }
        self.finish(st, "expired", now);
        if t.get("mode").and_then(Value::as_str) == Some("dv")
            && st.ctrl_get("forcedOff") == Some(&Value::Bool(true))
            && st.ctrl_get("offUntil") == t.get("until")
        {
            self.clear_forced_off(st, "curtailment_test_expired");
        }
        true
    }

    fn finish(&self, st: &mut KernState, reason: &str, now: i64) {
        let Some(t) = st.ctrl.get("curtailmentTest").filter(|t| t.get("active") == Some(&Value::Bool(true))).cloned() else { return };
        let started = to_number(t.get("startedAt"));
        let events = self.collect_events(started, now as f64);
        let samples = t.get("samples").and_then(Value::as_array).map_or(0, Vec::len);
        if let Some(m) = st.ctrl.get_mut("curtailmentTest").and_then(Value::as_object_mut) {
            m.insert("active".into(), json!(false));
            m.insert("stoppedAt".into(), json!(now));
            m.insert("stopReason".into(), json!(reason));
            m.insert("events".into(), Value::Array(events));
        }
        self.info("curtailment_test_finished", json!({"mode": t.get("mode"), "reason": reason, "samples": samples}));
    }

    /// Node `collectEvents(fromMs, toMs)`: Protokoll-Ereignisse ±1,5 s um das Testfenster.
    fn collect_events(&self, from: f64, to: f64) -> Vec<Value> {
        self.ctx
            .events
            .recent(1000)
            .into_iter()
            .filter(|r| PROTOCOL_EVENTS.contains(&r.event.as_str()))
            .filter(|r| {
                let ts = r.ts_ms as f64;
                ts >= from - 1500.0 && ts <= to + 1500.0
            })
            .map(|r| {
                let d = |k: &str| r.details.get(k).cloned();
                let mut o = serde_json::Map::new();
                o.insert("ts".into(), dvhub_types::tz::iso_string(r.ts_ms as f64).map_or(Value::Null, Value::String));
                o.insert("event".into(), json!(r.event));
                o.insert("level".into(), serde_json::to_value(r.severity).unwrap_or(json!("info")));
                // `undefined` fällt in Node bei JSON.stringify weg
                for k in ["register", "point", "reason", "value", "error"] {
                    if let Some(v) = d(k) {
                        o.insert(k.into(), v);
                    }
                }
                Value::Object(o)
            })
            .collect()
    }

    /// Node `setForcedOff(reason, {until})` (server.js): DV-Lease setzen und das Einspeise-Flag sperren.
    pub async fn set_forced_off(&self, st: &mut KernState, cfg: &Value, reason: &str, until: Option<i64>) {
        let now = self.ctx.clock.now_ms();
        let lease = to_number(cfg.get("offLeaseMs"));
        let off_until = until.map_or_else(|| now as f64 + if lease.is_finite() { lease } else { 0.0 }, |u| u as f64);
        st.set_ctrl("forcedOff", json!(true));
        st.set_ctrl("offUntil", dvhub_config::js::num(off_until));
        // Node `stampLease()`: Restzeit läuft monoton ab (A24).
        self.stamp_deadline(st, "offUntil");
        st.set_ctrl("lastSignal", json!(reason));
        st.set_ctrl("updatedAt", json!(now));
        let iso = dvhub_types::tz::iso_string(off_until).unwrap_or_default();
        self.info("ctrl_off", json!({"reason": reason, "offUntil": iso}));
        self.control_event(
            "ctrl_off",
            "dv_control",
            None,
            reason,
            "direktvermarkter",
            json!({"offUntil": iso, "leaseMs": cfg.get("offLeaseMs")}),
        );
        // Rahmen des Direktvermarkters: erst übernehmen und antworten, dann das Gerät schreiben (`Kern::dv_frame`).
        if let Some(pending) = st.dv_write_later.as_mut() {
            *pending = true;
            return;
        }
        Box::pin(self.apply_dv_victron_control(st, cfg, false, false, Some("dv_forced_off"))).await;
    }

    /// Node `clearForcedOff(reason)`; das Flag setzt der nächste Takt.
    pub fn clear_forced_off(&self, st: &mut KernState, reason: &str) {
        st.set_ctrl("forcedOff", json!(false));
        st.set_ctrl("offUntil", json!(0));
        st.set_ctrl("lastSignal", json!(reason));
        st.set_ctrl("updatedAt", json!(self.ctx.clock.now_ms()));
        self.info("ctrl_on", json!({"reason": reason}));
        self.control_event("ctrl_on", "dv_control", None, reason, "direktvermarkter", json!({}));
    }
}
