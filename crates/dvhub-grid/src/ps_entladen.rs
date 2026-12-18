//! Peak Shaving Hebel 2 im Steuertakt: Akku-Sperre (Victron 2704 = 0) bei einer Bezugsspitze aufheben, anheben und
//! zurücknehmen – Port von Node `schedule-eval.js` @84694cce `peakShavingDischargeTick` (2791–2905) samt
//! `readMaxDischargeForPeakShaving` (2753–2789) und `persistPeakShavingLift` (2681–2692). Die Entscheidung je Takt
//! rechnet [`dvhub_control::peak_shaving::discharge_step`]; hier liegen Rücklesung, Schreiben über
//! `applyControlTarget` des Kerns, Zustand `state.ctrl._peakShaving.{discharge, readback}` und Protokoll.
//!
//! Der Kern ruft den Takt mit Kern-Zugang auf ([`KernTakt`], Port `GridTakt::after_setpoints`
//! mit `&mut dyn KernTakt`); der Trait liegt in `dvhub-core` und wird hier re-exportiert.

use dvhub_config::js::{prop, to_number, truthy};
use dvhub_control::grid_connection::MAX_BATTERY_DISCHARGE_W;
use dvhub_control::peak_shaving::{
    DISCHARGE_RELEASE_TICKS, DischargeAction, DischargeInput, DischargeState, KnownFrom, KnownMaxDischarge, LastWrite, Lever,
    MAX_DISCHARGE_INT16_ADDR, MAX_DISCHARGE_INT32_ADDR, MaxDischargeView, PeakShaving, Phase, RawDecode, RestoreReason, Telemetry,
    TelemetryInputs, Waiting, decode_max_discharge_raw, discharge_step, known_max_discharge_w, peak_shaving_telemetry,
};
use dvhub_control::power_limits::get_power_limits;
use serde_json::{Map, Value, json};

pub use dvhub_core::ports::KernTakt;

/// Was der Entladetakt außerhalb des Kerns braucht.
#[async_trait::async_trait]
pub trait DtEnv: Send {
    /// `Date.now()`.
    fn now(&mut self) -> f64;
    /// Monotone Uhr (Node `monoNow()`).
    fn mono(&mut self) -> f64;
    /// Node-`state` mit `victron`, `meter` (ohne `ctrl`/`schedule`, die kommen aus dem Kern).
    fn state(&mut self) -> Value;
    /// Node `peakShavingControl(cfg)` vor der Hebel-Prüfung (Dienst mit Budget bzw. `resolvePeakShaving`).
    fn control(&mut self, cfg: &Value) -> PeakShaving;
    /// `transport.type === 'mqtt'`.
    fn transport_mqtt(&mut self) -> bool;
    /// Gibt es einen Leseweg (`mbRequest` bzw. `readPoint`)?
    fn can_read(&mut self) -> bool;
    /// `transport.mbRequest({fc, host, port, unitId, timeoutMs, address, quantity})`; `Err` = Meldung wie Node.
    async fn mb_read(&mut self, conf: &Value, fc: u8, address: u16, quantity: u16) -> Result<Vec<Value>, String>;
    /// `transport.readPoint(name)?.mqttValue`.
    async fn read_point(&mut self, name: &str) -> Result<Value, String>;
    /// `persistPeakShavingLift(d)`: `Some` = Sicherung schreiben, `None` = löschen.
    fn persist_lift(&mut self, lift: Option<&Value>) -> Result<(), String>;
    /// Merker eines früheren Prozesses (Inhalt der Sicherung); `None` = keiner oder unlesbar.
    fn load_lift(&mut self) -> Option<Value> {
        None
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>);
}

/// Zustand zwischen den Takten (Node-Closure: `peakShavingTickNo`, `peakShavingNo2720`, monotone Marken).
#[derive(Debug, Default)]
pub struct DischargeTick {
    tick_no: u64,
    /// Merker eines früheren Prozesses schon gelesen (einmal je Prozess).
    lift_loaded: bool,
    no_2720: bool,
    /// `stampMono(psState.readback, 'at')`
    readback_mono: Option<f64>,
    /// `stampMono(d, 'lastWriteAt')`
    last_write_mono: Option<f64>,
}

fn n(x: f64) -> Value {
    dvhub_config::js::num(x)
}

fn obj(v: Option<Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn assign(d: &mut Map<String, Value>, kv: &[(&str, Value)]) {
    for (k, v) in kv {
        d.insert((*k).to_string(), v.clone());
    }
}

impl DischargeTick {
    pub fn new() -> Self {
        Self::default()
    }

    fn ps_get(kern: &dyn KernTakt) -> Map<String, Value> {
        obj(kern.ctrl_get("_peakShaving"))
    }

    fn ps_set(kern: &mut dyn KernTakt, ps: Map<String, Value>) {
        kern.ctrl_set("_peakShaving", Value::Object(ps));
    }

    /// `Object.assign(idle, { over: 0, quiet: 0, writeIssue: null })`, falls es `discharge` gibt.
    fn idle_reset(kern: &mut dyn KernTakt) {
        let mut ps = Self::ps_get(kern);
        if let Some(Value::Object(d)) = ps.get_mut("discharge") {
            assign(d, &[("over", json!(0)), ("quiet", json!(0)), ("writeIssue", Value::Null)]);
            Self::ps_set(kern, ps);
        }
    }

    /// Node `readMaxDischargeForPeakShaving(conf)`.
    async fn read_back(&mut self, env: &mut dyn DtEnv, kern: &mut dyn KernTakt, conf: &Value) {
        let r: Result<(f64, bool), String> = async {
            let mut ambiguous = false;
            let value = if env.transport_mqtt() {
                let v = env.read_point("maxDischargeW").await?;
                to_number(prop(Some(&v), "mqttValue"))
            } else {
                let address = to_number(prop(Some(conf), "address"));
                let mut done = None;
                if address == f64::from(MAX_DISCHARGE_INT16_ADDR) && !self.no_2720 {
                    match env.mb_read(conf, 3, MAX_DISCHARGE_INT32_ADDR, 2).await.and_then(|regs| {
                        let ok = regs.len() >= 2 && regs[..2].iter().all(|w| to_number(Some(w)).is_finite());
                        if !ok {
                            return Err("2720: unvollständige Antwort".to_string());
                        }
                        let hi = (to_number(Some(&regs[0])) as i64) & 0xffff;
                        let lo = (to_number(Some(&regs[1])) as i64) & 0xffff;
                        let raw = ((hi << 16) | lo) as u32 as i32;
                        Ok(if raw < 0 { -1.0 } else { f64::from(raw) })
                    }) {
                        Ok(v) => done = Some(v),
                        Err(e) => {
                            if is_exception_1_or_2(&e) {
                                self.no_2720 = true;
                            } else {
                                return Err(e);
                            }
                        }
                    }
                }
                match done {
                    Some(v) => v,
                    None => {
                        let addr = u16::try_from(address as i64).unwrap_or(0);
                        let regs = env.mb_read(conf, 3, addr, 1).await?;
                        let w0 = regs.first().map_or(f64::NAN, |w| to_number(Some(w)));
                        ambiguous = address == f64::from(MAX_DISCHARGE_INT16_ADDR) && ((w0 as i64) & 0xffff) == 0 && w0.is_finite();
                        decode_max_discharge_raw(w0, &RawDecode::from_json(Some(conf))).unwrap_or(f64::NAN)
                    }
                }
            };
            if !value.is_finite() {
                return Err("Entladegrenze: kein gültiger Wert".to_string());
            }
            Ok((value, ambiguous))
        }
        .await;
        let mut ps = Self::ps_get(kern);
        match r {
            Ok((value, ambiguous)) => {
                ps.insert(
                    "readback".into(),
                    json!({"value": n(value), "at": n(env.now()), "tick": self.tick_no, "error": null, "ambiguousZero": ambiguous}),
                );
                self.readback_mono = Some(env.mono());
            }
            Err(e) => {
                let mut rb = obj(ps.get("readback").cloned()).into_iter().collect::<Map<_, _>>();
                if rb.is_empty() {
                    rb.insert("value".into(), Value::Null);
                    rb.insert("at".into(), json!(0));
                }
                rb.insert("error".into(), json!(e));
                ps.insert("readback".into(), Value::Object(rb));
            }
        }
        Self::ps_set(kern, ps);
    }

    /// Node `knownMaxDischargeW(state, cfg)` mit den Werten des Kerns und den monotonen Marken dieses Prozesses.
    fn known(
        &self,
        env: &mut dyn DtEnv,
        kern: &dyn KernTakt,
        state: &Value,
        cfg: &Value,
    ) -> Option<dvhub_control::peak_shaving::KnownMaxDischarge> {
        let mut s = state.clone();
        if let Some(o) = s.as_object_mut() {
            o.insert("ctrl".into(), json!({"_peakShaving": Value::Object(Self::ps_get(kern))}));
            o.insert("schedule".into(), json!({"lastWrite": {"maxDischargeW": kern.last_write("maxDischargeW").unwrap_or(Value::Null)}}));
        }
        let mut view = MaxDischargeView::from_json(Some(&s), Some(cfg));
        if let (Some(rb), Some(m)) = (view.own_readback.as_mut(), self.readback_mono) {
            rb.mono_at = Some(m);
        }
        view.mono_now_ms = Some(env.mono());
        known_max_discharge_w(&view, env.now())
    }

    /// Node `schedule-eval.js:2695–2705`: Merker eines früheren Prozesses einmal laden, sonst bliebe eine vor dem
    /// Neustart aufgehobene Sperre offen. Hier vor dem ersten Takt, weil es den Kern-Zugang erst dort gibt.
    fn restore_lift(&mut self, env: &mut dyn DtEnv, kern: &mut dyn KernTakt) {
        if std::mem::replace(&mut self.lift_loaded, true) {
            return;
        }
        let mut p = Self::ps_get(kern);
        if truthy(p.get("discharge")) {
            return;
        }
        let Some(saved) = env.load_lift() else { return };
        let num = |k: &str| Some(to_number(prop(Some(&saved), k))).filter(|x| !x.is_nan() && *x != 0.0);
        let Some(lifted) = num("liftedW").filter(|w| *w > 0.0) else { return };
        let since = num("since");
        p.insert(
            "discharge".into(),
            json!({"phase": "lifted", "liftedW": n(lifted), "prevW": null, "since": n(since.unwrap_or_else(|| env.now())),
                "lastWriteAt": n(num("lastWriteAt").unwrap_or(0.0)), "over": 0, "under": 0}),
        );
        Self::ps_set(kern, p);
        env.log("peak_shaving_lift_restored", json!({"liftedW": n(lifted), "since": since.map_or(Value::Null, n)}), Some("warn"));
    }

    /// Ein Takt (Node `peakShavingDischargeTick()`).
    #[allow(clippy::too_many_lines)]
    pub async fn tick(&mut self, env: &mut dyn DtEnv, kern: &mut dyn KernTakt, cfg: &Value) {
        self.restore_lift(env, kern);
        let conf = prop(prop(Some(cfg), "controlWrite"), "maxDischargeW").cloned().unwrap_or(Value::Null);
        if !truthy(prop(Some(&conf), "enabled")) {
            Self::idle_reset(kern);
            return;
        }
        let mut ps = env.control(cfg);
        let lever_not_victron = ps.active && ps.lever != Lever::Victron;
        if lever_not_victron {
            ps.active = false;
        }
        let phase_lifted =
            |kern: &dyn KernTakt| prop(prop(kern.ctrl_get("_peakShaving").as_ref(), "discharge"), "phase") == Some(&json!("lifted"));
        if !ps.active && !phase_lifted(kern) {
            Self::idle_reset(kern);
            return;
        }
        {
            let mut p = Self::ps_get(kern);
            if !p.get("discharge").is_some_and(Value::is_object) {
                p.insert(
                    "discharge".into(),
                    json!({"phase": "idle", "liftedW": null, "since": null, "lastWriteAt": null, "over": 0, "under": 0}),
                );
                Self::ps_set(kern, p);
            }
        }
        self.tick_no += 1;
        let readable = if env.transport_mqtt() {
            env.can_read()
        } else {
            env.can_read() && prop(Some(&conf), "address").is_some_and(|a| !a.is_null())
        };
        if readable {
            self.read_back(env, kern, &conf).await;
        }
        let state = env.state();
        let tel = peak_shaving_telemetry(&TelemetryInputs::from_json(Some(&state), Some(cfg)), Some(&ps), env.now());
        let cap_w = MAX_BATTERY_DISCHARGE_W.min(1000f64.max(get_power_limits(Some(cfg)).inverter_max_power_w.value));
        let known = self.known(env, kern, &state, cfg);
        let lw_json = kern.last_write("maxDischargeW");
        let last_write = LastWrite::from_json(lw_json.as_ref());
        let paused = kern.ctrl_get("discretionaryWritesPaused") == Some(Value::Bool(true));
        let mut p = Self::ps_get(kern);
        let mut d = obj(p.get("discharge").cloned());
        let mut ds = DischargeState::from_json(Some(&Value::Object(d.clone())));
        ds.last_write_mono = self.last_write_mono;
        let act = discharge_step(
            &mut ds,
            &DischargeInput {
                ps: &ps,
                tel: &tel,
                known: known.as_ref(),
                paused,
                cap_w,
                last_write: last_write.as_ref(),
                readback_supported: readable,
            },
        );
        // Zähler und Warten zurück ins Objekt (Node verändert `d` in `dischargeStep`).
        d.insert("over".into(), json!(ds.over));
        d.insert("under".into(), json!(ds.under));
        if ds.waiting.is_some() || d.contains_key("waiting") {
            d.insert("waiting".into(), if ds.waiting == Some(Waiting::Readback) { json!("readback") } else { Value::Null });
        }
        let none = matches!(act, DischargeAction::None);
        // `(d.quiet || 0) + 1`
        let q0 = to_number(d.get("quiet"));
        let quiet = if none && ds.phase == Phase::Idle && ds.over == 0 { (if q0.is_nan() { 0.0 } else { q0 }) + 1.0 } else { 0.0 };
        d.insert("quiet".into(), n(quiet));
        if quiet >= f64::from(DISCHARGE_RELEASE_TICKS) {
            d.insert("writeIssue".into(), Value::Null);
        }
        Self::save(kern, &mut p, &d);
        match act {
            DischargeAction::None => {}
            DischargeAction::Superseded => self.on_superseded(env, kern, known.as_ref(), lw_json.as_ref(), &mut p, &mut d),
            DischargeAction::Restore { reason } => self.on_restore(env, kern, reason, lever_not_victron, tel.import_w).await,
            DischargeAction::Lift { value_w } => self.on_lift_or_raise(env, kern, cfg, &state, &ps, &tel, true, value_w).await,
            DischargeAction::Raise { value_w } => self.on_lift_or_raise(env, kern, cfg, &state, &ps, &tel, false, value_w).await,
        }
    }

    /// `p.discharge` = `d` und den Merker im Kern ablegen.
    fn save(kern: &mut dyn KernTakt, p: &mut Map<String, Value>, d: &Map<String, Value>) {
        p.insert("discharge".into(), Value::Object(d.clone()));
        Self::ps_set(kern, p.clone());
    }

    /// Sicherung der Aufhebung (`persistPeakShavingLift`) schreiben oder löschen; ein Fehler kommt als Warnung ins Protokoll.
    fn persist(env: &mut dyn DtEnv, d: &Map<String, Value>) {
        let lift = (d.get("phase") == Some(&json!("lifted")))
            .then(|| json!({"liftedW": d.get("liftedW"), "since": d.get("since"), "lastWriteAt": d.get("lastWriteAt")}));
        if let Err(e) = env.persist_lift(lift.as_ref()) {
            env.log("peak_shaving_persist_error", json!({"error": e}), Some("warn"));
        }
    }

    /// Zustand „aus“: Phase ruhend, alle Zähler und Zeitmarken leer.
    fn idle_all() -> [(&'static str, Value); 8] {
        [
            ("phase", json!("idle")),
            ("liftedW", Value::Null),
            ("prevW", Value::Null),
            ("since", Value::Null),
            ("lastWriteAt", Value::Null),
            ("over", json!(0)),
            ("under", json!(0)),
            ("waiting", Value::Null),
        ]
    }

    /// Eine neuere Vorgabe steht schon im Gerät: Aufhebung als überholt melden und vergessen (kein Zurückschreiben).
    fn on_superseded(
        &mut self,
        env: &mut dyn DtEnv,
        kern: &mut dyn KernTakt,
        known: Option<&KnownMaxDischarge>,
        lw_json: Option<&Value>,
        p: &mut Map<String, Value>,
        d: &mut Map<String, Value>,
    ) {
        // A24: `mono` gilt nur in diesem Prozess – nicht ins Protokoll (Form wie Node `knownMaxDischargeW`).
        let known_log = known.map(|k| match k.from {
            KnownFrom::OwnReadback => json!({"value": n(k.value), "from": "own_readback", "at": n(k.at),
                "tick": k.tick.map_or(Value::Null, n), "ambiguousZero": k.ambiguous_zero}),
            KnownFrom::Readback => {
                json!({"value": n(k.value), "from": "readback", "at": n(k.at), "ambiguousZero": k.ambiguous_zero})
            }
            KnownFrom::OwnWrite => {
                let mut o = json!({"value": n(k.value), "from": "own_write", "at": n(k.at)});
                if let Some(s) = &k.source {
                    o["source"] = json!(s);
                }
                o
            }
        });
        env.log(
            "peak_shaving_lift_superseded",
            json!({"liftedW": d.get("liftedW").cloned().unwrap_or(Value::Null), "known": known_log}),
            None,
        );
        let src = lw_json.and_then(|l| l.get("source")).map(|s| dvhub_config::js::to_js_string(Some(s))).unwrap_or_default();
        if src.starts_with("peak_shaving") {
            kern.forget_last_write("maxDischargeW");
        }
        assign(d, &Self::idle_all());
        self.last_write_mono = None;
        Self::save(kern, p, d);
        Self::persist(env, d);
    }

    /// Aufhebung zurücknehmen: Grenze 0 über den Kern schreiben; bei Erfolg ruhend, sonst den Fehler einmal melden.
    async fn on_restore(
        &mut self,
        env: &mut dyn DtEnv,
        kern: &mut dyn KernTakt,
        reason: RestoreReason,
        lever_not_victron: bool,
        import_w: Option<f64>,
    ) {
        let reason_s = match reason {
            RestoreReason::Inactive(_) if lever_not_victron => "lever_not_victron",
            r => r.as_str(),
        };
        let r = kern.apply_control_target("maxDischargeW", 0.0, "peak_shaving_restore", &Value::Null).await;
        let mut p = Self::ps_get(kern);
        let mut d = obj(p.get("discharge").cloned());
        if r.get("ok") == Some(&Value::Bool(true)) || truthy(r.get("ok")) {
            env.log(
                "peak_shaving_discharge_restore",
                json!({"reason": reason_s, "liftedW": d.get("liftedW").cloned().unwrap_or(Value::Null), "importW": import_w.map_or(Value::Null, n)}),
                None,
            );
            assign(&mut d, &Self::idle_all());
            d.insert("restoreError".into(), Value::Null);
            self.last_write_mono = None;
            Self::save(kern, &mut p, &d);
            Self::persist(env, &d);
        } else {
            let err = r.get("error").cloned().unwrap_or(Value::Null);
            if d.get("restoreError").cloned().unwrap_or(Value::Null) != err {
                d.insert("restoreError".into(), err.clone());
                Self::save(kern, &mut p, &d);
                env.log("peak_shaving_restore_failed", json!({"reason": reason_s, "error": err}), Some("warn"));
            }
        }
    }

    /// Aufheben (`lift`) oder Anheben der Entladegrenze: schreiben, bei Erfolg Zustand und Sicherung nachführen, sonst den
    /// Schreibfehler einmal melden und den Takt beenden.
    #[allow(clippy::too_many_arguments)]
    async fn on_lift_or_raise(
        &mut self,
        env: &mut dyn DtEnv,
        kern: &mut dyn KernTakt,
        cfg: &Value,
        state: &Value,
        ps: &PeakShaving,
        tel: &Telemetry,
        lift: bool,
        value_w: f64,
    ) {
        let kind = if lift { "lift" } else { "raise" };
        let known_now = self.known(env, kern, state, cfg);
        if let Some(lw) = kern.last_write("maxDischargeW").filter(|v| truthy(Some(v)))
            && let Some(k) = &known_now
            && matches!(k.from, KnownFrom::OwnReadback | KnownFrom::Readback)
            && to_number(lw.get("value")) != k.value
        {
            kern.forget_last_write("maxDischargeW");
        }
        let r = kern.apply_control_target("maxDischargeW", value_w, "peak_shaving", &Value::Null).await;
        let lw = kern.last_write("maxDischargeW").filter(|v| truthy(Some(v)));
        let ok = truthy(r.get("ok"));
        let skipped = truthy(r.get("skipped"));
        let mut p = Self::ps_get(kern);
        let mut d = obj(p.get("discharge").cloned());
        let written = lw.as_ref().is_some_and(|l| to_number(l.get("value")) == value_w && l.get("source") == Some(&json!("peak_shaving")));
        if !ok || skipped || !written {
            let err = r.get("error").filter(|e| truthy(Some(e))).cloned();
            let key = format!(
                "{kind}|{}",
                err.as_ref().map_or_else(
                    || if skipped { "skipped".to_string() } else { "not_written".to_string() },
                    |e| dvhub_config::js::to_js_string(Some(e))
                )
            );
            if d.get("writeIssue") != Some(&json!(key)) {
                d.insert("writeIssue".into(), json!(key));
                Self::save(kern, &mut p, &d);
                env.log(
                    "peak_shaving_lift_not_written",
                    json!({"type": kind, "valueW": n(value_w), "error": err.unwrap_or(Value::Null), "skipped": skipped, "blocked": truthy(r.get("blocked"))}),
                    Some("warn"),
                );
            }
            return;
        }
        d.insert("writeIssue".into(), Value::Null);
        let now = env.now();
        if lift {
            assign(
                &mut d,
                &[
                    ("phase", json!("lifted")),
                    ("liftedW", n(value_w)),
                    ("prevW", json!(0)),
                    ("since", n(now)),
                    ("lastWriteAt", n(now)),
                    ("lastWriteTick", json!(self.tick_no)),
                    ("over", json!(0)),
                    ("under", json!(0)),
                    ("waiting", Value::Null),
                ],
            );
            self.last_write_mono = Some(env.mono());
            Self::save(kern, &mut p, &d);
            env.log(
                "peak_shaving_discharge_release",
                json!({"liftedW": n(value_w), "importW": tel.import_w.map_or(Value::Null, n), "limitW": ps.limit_w.map_or(Value::Null, n),
                    "targetW": ps.target_w.map_or(Value::Null, n), "soc": tel.soc.map_or(Value::Null, n)}),
                None,
            );
        } else {
            let prev = d.get("liftedW").cloned().unwrap_or(Value::Null);
            assign(&mut d, &[("prevW", prev), ("liftedW", n(value_w)), ("lastWriteAt", n(now)), ("lastWriteTick", json!(self.tick_no))]);
            self.last_write_mono = Some(env.mono());
            Self::save(kern, &mut p, &d);
            env.log(
                "peak_shaving_discharge_raise",
                json!({"liftedW": n(value_w), "importW": tel.import_w.map_or(Value::Null, n), "limitW": ps.limit_w.map_or(Value::Null, n)}),
                None,
            );
        }
        Self::persist(env, &d);
    }
}

/// `/^modbus exception (1|2)\b/`
fn is_exception_1_or_2(msg: &str) -> bool {
    for c in ['1', '2'] {
        let p = format!("modbus exception {c}");
        if let Some(rest) = msg.strip_prefix(&p) {
            return rest.chars().next().is_none_or(|ch| !(ch.is_alphanumeric() || ch == '_'));
        }
    }
    false
}

// --- Umgebung im Prozess ---------------------------------------------------------------------------------------------

/// Datei der aufgehobenen Sperre (Node `PEAK_SHAVING_LIFT_PATH`).
pub const LIFT_FILE: &str = "peak_shaving_lift.json";

/// [`DtEnv`] aus `Ctx`: Zustand aus den Scheiben, `peakShavingControl` vom Peak-Shaving-Dienst, Rücklesung über
/// `ctx.ports.register_read` (Modbus) bzw. `ctx.ports.mqtt_transport` (MQTT), Sicherung in `data_dir`.
pub struct CtxDtEnv<'a> {
    pub ctx: &'a dvhub_core::Ctx,
    pub ps: &'a crate::ps_dienst::PsRuntime,
    pub base: std::time::Instant,
}

#[async_trait::async_trait]
impl DtEnv for CtxDtEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.ctx.clock.mono().saturating_duration_since(self.base).as_secs_f64() * 1000.0
    }
    fn state(&mut self) -> Value {
        crate::netz::node_state(self.ctx)
    }
    fn control(&mut self, cfg: &Value) -> PeakShaving {
        self.ps.control_r(self.ctx, cfg)
    }
    fn transport_mqtt(&mut self) -> bool {
        prop(prop(Some(&self.ctx.config.current().effective_config), "victron"), "transport") == Some(&json!("mqtt"))
    }
    fn can_read(&mut self) -> bool {
        true
    }
    async fn mb_read(&mut self, conf: &Value, fc: u8, address: u16, quantity: u16) -> Result<Vec<Value>, String> {
        let c = Some(conf);
        let host = prop(c, "host").and_then(Value::as_str).filter(|h| !h.is_empty());
        let port = to_number(prop(c, "port"));
        let req = dvhub_core::ports::RegisterReadRequest {
            target: host
                .map(|h| dvhub_core::ports::RegisterTarget { host: h.to_string(), port: if port.is_finite() { port as u16 } else { 502 } }),
            fc,
            address,
            quantity,
            unit_id: Some(to_number(prop(c, "unitId"))).filter(|u| u.is_finite()).map(|u| u as u8),
            timeout_ms: Some(to_number(prop(c, "timeoutMs"))).filter(|t| t.is_finite() && *t > 0.0).map(|t| t as u64),
        };
        self.ctx.ports.register_read.get().read(req).await.map(|w| w.into_iter().map(|x| json!(x)).collect()).map_err(|e| e.node_text())
    }
    async fn read_point(&mut self, name: &str) -> Result<Value, String> {
        self.ctx.ports.mqtt_transport.get().read_point(name).await.map_err(|e| e.node_text())
    }
    fn persist_lift(&mut self, lift: Option<&Value>) -> Result<(), String> {
        let dir = &self.ctx.paths.data_dir;
        let file = dir.join(LIFT_FILE);
        match lift {
            Some(v) => {
                let tmp = dir.join(format!("{LIFT_FILE}.tmp"));
                std::fs::write(&tmp, format!("{}\n", dvhub_config::js::stringify(Some(v)))).map_err(|e| e.to_string())?;
                std::fs::rename(&tmp, &file).map_err(|e| e.to_string())
            }
            None => match std::fs::remove_file(&file) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            },
        }
    }
    fn load_lift(&mut self) -> Option<Value> {
        std::fs::read_to_string(self.ctx.paths.data_dir.join(LIFT_FILE)).ok().and_then(|s| serde_json::from_str(&s).ok())
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        self.ctx.events.push(event, data, dvhub_core::events::severity_error_warn(level));
    }
}
