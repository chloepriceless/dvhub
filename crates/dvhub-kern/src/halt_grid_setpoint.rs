//! Not-Halt am Victron: der eigene Netz-Sollwert geht einmal auf 0 W (Entscheidung NH1 b vom 29.11.2026; Node lässt ihn
//! stehen). Nur bei nachweislich eigenem Wert: das Register zeigt noch, was DVhub zuletzt geschrieben hat. Fremder Wert oder
//! schon 0 → kein Write. Nicht lesbar → offen, die gemeinsame Wiederholung (`halt_retry`) liest zuerst. Min-SoC und Ladestrom
//! bleiben unberührt. Welche Werte eigene sind, steht im Eintrag (`halt_retry::Entry`), angelegt vor jedem Write. Akku-Treiber (`emulate`) nehmen selbst zurück und laufen nicht hier durch.

use crate::halt_retry::Entry;
use crate::regeltakt::{INVERTER_DEVICE, Kern, KernState, get_num, transport_is_mqtt};
use crate::register_io::{ReadReq, words_match};
use dvhub_config::js::truthy;
use dvhub_control::schedule_eval as se;
use dvhub_core::Severity;
use dvhub_gate::GateOp;
use dvhub_record::write::{Action, EngValue, Kind, Loop, Outcome, Tick};
use serde_json::{Value, json};

/// Ziel in `releases`/`neutralize`.
pub(crate) const TARGET: &str = "gridSetpointW";

fn setpoint_conf(cfg: &Value) -> Value {
    cfg.get("controlWrite").and_then(|c| c.get(TARGET)).cloned().unwrap_or(Value::Null)
}

/// Kein Netz-Standard: nach einem Regelende schreibt niemand sonst einen neuen Sollwert.
pub(crate) fn default_missing(st: &KernState) -> bool {
    st.schedule.get("config").and_then(|c| c.get("defaultGridSetpointW")).is_none_or(Value::is_null)
}

impl Kern {
    /// Was am Gerät steht: `(schon 0, ein eigener Wert)`; `Err` = Ergebnis des gescheiterten Versuchs.
    pub(crate) async fn read_own_setpoint(&self, own: &Entry) -> Result<(bool, bool), Value> {
        let cfg = self.ctx.config.effective_resolved();
        let conf = setpoint_conf(&cfg);
        let failed = |e: String| Err(json!({"ok": false, "error": e}));
        let mqtt = transport_is_mqtt(&cfg);
        let encode = |v: f64| crate::register_io::encode(TARGET, v, &conf).map(|e| e.1);
        let reader = self.reader();
        if mqtt {
            if !reader.supports_point_read() {
                return Err(
                    json!({"ok": false, "retry": false, "error": "Netz-Sollwert nicht rücklesbar – ob er von DVhub stammt, ist unklar"}),
                );
            }
            let tolerance = se::resolve_control_write_verify(&cfg).tolerance_abs;
            match reader.read_point_since(TARGET, own.at).await {
                Ok(a) => Ok((a.abs() <= tolerance, own.values.iter().any(|v| (a - v).abs() <= tolerance))),
                Err(e) => failed(format!("Netz-Sollwert nicht lesbar: {e}")),
            }
        } else {
            let zero = match encode(0.0) {
                Ok(w) => w,
                Err(e) => return failed(e),
            };
            let fc = get_num(conf.get("verifyFc"));
            let field = |k: &str| conf.get(k).cloned().unwrap_or(Value::Null);
            let req = ReadReq {
                fc: if fc > 0.0 { fc as u8 } else { 3 },
                host: field("host"),
                port: field("port"),
                unit_id: field("unitId"),
                address: get_num(conf.get("address")) as u16,
                quantity: zero.len() as u16,
                timeout_ms: field("timeoutMs"),
            };
            match reader.read(req).await {
                Ok(regs) => {
                    Ok((words_match(&regs, &zero), own.values.iter().filter_map(|v| encode(*v).ok()).any(|w| words_match(&regs, &w))))
                }
                Err(e) => failed(format!("Netz-Sollwert nicht lesbar: {e}")),
            }
        }
    }

    /// Ein Versuch: lesen, bei eigenem Wert 0 W schreiben.
    pub(crate) async fn release_own_setpoint(&self, own: &Entry) -> Value {
        let cfg = self.ctx.config.effective_resolved();
        let conf = setpoint_conf(&cfg);
        let failed = |e: String| json!({"ok": false, "error": e});
        let mqtt = transport_is_mqtt(&cfg);
        let encode = |v: f64| crate::register_io::encode(TARGET, v, &conf).map(|e| e.1);
        let (neutral, ours) = match self.read_own_setpoint(own).await {
            Ok(x) => x,
            Err(r) => return r,
        };
        if neutral {
            return json!({"ok": true, "skipped": true, "reason": "already_neutral"});
        }
        if !ours {
            return json!({"ok": true, "skipped": true, "reason": "foreign_setpoint"});
        }
        let wire = if mqtt {
            if let Err(e) = self.mqtt_target_current(&cfg) {
                return failed(e);
            }
            dvhub_core::LegacyWire::mqtt()
        } else {
            let multi = if truthy(conf.get("fc")) { get_num(conf.get("fc")) == 16.0 } else { encode(0.0).is_ok_and(|w| w.len() > 1) };
            match encode(0.0).and_then(|w| crate::dv_flag::legacy_wire(&conf, w, multi)) {
                Ok(w) => w,
                Err(e) => return failed(e),
            }
        };
        let op = GateOp {
            device: INVERTER_DEVICE.into(),
            point: TARGET.into(),
            value: EngValue::Number(0.0),
            requested: None,
            source: "emergency_stop".into(),
            kind: Kind::Restore,
            action: Action::SafetyRelease,
            lease: None,
            constraints: Default::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Event, seq: 0 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        };
        let run = self.ctx.gate.admit_legacy_run(INVERTER_DEVICE, Some("emergency_stop_release"));
        self.ctx.gate.set_release(INVERTER_DEVICE, crate::dv_flag::inverter_release_state(&cfg));
        let r = self.ctx.gate.submit_legacy(op, wire, Some(&run)).await;
        if matches!(r.outcome, Outcome::Ok | Outcome::SkippedUnchanged) {
            self.log("emergency_stop_setpoint_released", json!({"target": TARGET, "value": 0}), Severity::Warn);
            return json!({"ok": true, "value": 0});
        }
        failed(r.error.or(r.reason).or(r.detail).unwrap_or_else(|| "write failed".into()))
    }
}
