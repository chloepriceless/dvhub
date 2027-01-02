//! DV-Einspeise-Flag (`applyDvVictronControl`) mit Herstellerabläufen (schedule-eval.js:780–1560 @84694cce).
//!
//! * Direktregister (Victron 2707/2708) und MQTT: ein Write je Flagge über das Tor.
//! * **Sequenzen** (Fronius M124, Deye Work-Mode, SolaX …): `cfg.dvControl.<flag>.sequence["0"|"1"]` = Schritte
//!   `{point, value | restore, saveBefore, restoreDefault, optional}`. Vor dem Sperren sichert DVhub die Kundenwerte
//!   (`saveBefore`) in `dv_seq_saved.json`, beim Freigeben schreibt es sie zurück (`restore`). Ein Schritt mit
//!   `controlWrite.<point>.verify === true` wird zurückgelesen.
//! * **Tagesbudget** (`DV_SEQ_WRITES_PER_DAY` = 20 Sequenzen je lokalem Tag, `dv_seq_writeday.json`) schont den
//!   Flash am `feedExcessDcPv`-Pfad; erschöpft → Zustand halten, `dv_control_seq_budget` einmal je Tag.
//! * **Backoff** der Freigabe: nach 3 Fehlschlägen in Folge nur noch alle 5 min.
//! * **Abgelehnte Sperre** (Rücklesung weicht ab): nach 3 in Folge nur noch alle 10 min (`dv_lock_refused_hold`).
//! * **Erster Freigabe-Takt nach dem Start** (`bootRelease`): nur zurückschreiben, was DVhub selbst gesperrt hat
//!   (`dv_release_skipped_no_own_block`).
//! * `applyDvFeedInLimit(limitW)`: feste Einspeisegrenze über den Sequenzpunkt `dvFeedInLimitW`.
//!
//! Geschrieben wird über das Tor (Gerät `inverter`, Punkte der Schritte aus `controlWrite`), gelesen über
//! [`crate::register_io::RegisterReader`].

use crate::control_state_io::control_state_text;
use crate::regeltakt::{INVERTER_DEVICE, Kern, KernState, get_num, is_true, n, obj, obj_root, transport_is_mqtt};
use crate::register_io::{decode, encode, is_missing_register_error, is_modbus_exception, seq_read_req, words_match};
use dvhub_config::js::truthy;
use dvhub_control::not_halt;
use dvhub_core::{LegacyFn, LegacyRun, LegacyTarget, LegacyWire, Severity};
use dvhub_gate::{ConstraintSet, GateOp};
use dvhub_record::write::{Action, EngValue, Kind, Loop, Outcome, Tick};
use serde_json::{Map, Value, json};

/// Sequenzen je lokalem Tag am `feedExcessDcPv`-Pfad.
pub const DV_SEQ_WRITES_PER_DAY: f64 = 20.0;
/// Freigabe-Backoff: ab so vielen Fehlschlägen in Folge …
pub const DV_RELEASE_BACKOFF_AFTER: f64 = 3.0;
/// … nur noch alle 5 min.
pub const DV_RELEASE_BACKOFF_MS: f64 = 5.0 * 60_000.0;
/// Abgelehnte Sperre: ab so vielen Ablehnungen in Folge …
pub const DV_LOCK_REFUSED_AFTER: f64 = 3.0;
/// … nur noch alle 10 min.
pub const DV_LOCK_REFUSED_MS: f64 = 10.0 * 60_000.0;
/// Datei der gesicherten Kundenwerte.
pub const DV_SEQ_SAVED_FILE: &str = "dv_seq_saved.json";
/// Datei des Tageszählers.
pub const DV_SEQ_WRITEDAY_FILE: &str = "dv_seq_writeday.json";

/// Gemeinsame Größen eines `apply_dv_victron_control`-Laufs für beide Flaggen.
struct DvApply {
    feed_in: bool,
    explicit: bool,
    gate: SeqGate,
    kind: Kind,
    action: Action,
    mqtt: bool,
    boot_release: bool,
    now: f64,
}

/// Ausgang eines Schreibschritts einer Sequenz.
enum SeqStep {
    Skip,
    Fail(SeqError),
    Written { pconf: Value, words: Vec<u16>, restore: bool },
}

/// Schreibweg einer Sequenz (Node `{run, action, source}`).
#[derive(Debug, Clone)]
pub struct SeqGate {
    pub action: Action,
    pub source: String,
    pub loop_: Loop,
    /// Lauf-Zulassung des Tors (Node `run.token = gate.admitLegacyRun('inverter', {inHalt})`).
    pub run: LegacyRun,
}

/// Schreibfreigabe des Geräts `inverter` aus der Konfig (Node `inverterReleaseState(cfg)`, `services/gate/legacy.js`):
/// gültig → offen; kaputtes Herstellerprofil → `profileInvalid` (nur Literal-Rücknahmen); sonst Einrichtung unvollständig.
pub fn inverter_release_state(cfg: &Value) -> dvhub_gate::ReleaseState {
    let ws = cfg.get("writeSafety");
    if ws.and_then(|w| w.get("ok")) != Some(&Value::Bool(false)) {
        return dvhub_gate::ReleaseState::Open;
    }
    if ws.and_then(|w| w.get("reason")).and_then(Value::as_str) == Some("manufacturer_profile_error") {
        dvhub_gate::ReleaseState::ProfileInvalid
    } else {
        dvhub_gate::ReleaseState::SetupIncomplete
    }
}

/// Draht-Teil eines Roh-Register-Writes (Node `{fn, args: [{host, port, unitId, address, value|values}]}`): Adresse wie
/// `assertWireAddress` (ganze Zahl, sonst `unsafe modbus write address blocked: …`), Unit aus `unitId`. Host, Port und
/// Zeitlimit aus demselben Block: alle Register eines Laufs gehen an das Gerät, für das sie kodiert wurden, auch wenn die
/// Konfig währenddessen wechselt.
pub(crate) fn legacy_wire(conf: &Value, words: Vec<u16>, multiple: bool) -> Result<LegacyWire, String> {
    let raw = conf.get("address");
    let addr = match raw {
        Some(Value::Number(x)) => x.as_f64().filter(|f| f.fract() == 0.0),
        Some(Value::String(s)) => {
            let t = s.trim();
            let digits = t.strip_prefix('-').unwrap_or(t);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) { t.parse::<f64>().ok() } else { None }
        }
        _ => None,
    };
    let Some(addr) = addr else {
        let shown = raw.map_or_else(|| "undefined".to_string(), dvhub_core::http::json_text);
        return Err(format!("unsafe modbus write address blocked: {shown}"));
    };
    // Außerhalb 0…65535 kommt die Absicht wie Node am Tor an und scheitert dort im Transport.
    let unit = dvhub_config::js::to_number(conf.get("unitId"));
    let unit = (unit.is_finite() && unit.fract() == 0.0 && (0.0..=255.0).contains(&unit)).then_some(unit as u8);
    let func = if multiple { LegacyFn::WriteRegisters } else { LegacyFn::WriteSingle };
    Ok(LegacyWire { func, address: addr as i64, words, unit, target: LegacyTarget::from_json(conf) })
}

/// Fehler einer Sequenz (Node `Error` mit `dvBudgetHold`, `dvReadbackMismatch`, `dvStepsWritten`, `dvPoint` …).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SeqError {
    pub message: String,
    pub budget_hold: bool,
    pub readback_mismatch: bool,
    pub steps_written: u32,
    /// Mindestens ein Write der Folge kann am Gerät angekommen sein.
    pub maybe_applied: bool,
    /// Wo es scheiterte (Node `dvPoint`, `dvAddress`, `dvValue`).
    pub at: Option<Box<SeqAt>>,
}

/// [`dvhub_core::PortError::Rejected`] = nachweislich ohne Wirkung am Gerät.
impl From<SeqError> for dvhub_core::PortError {
    fn from(e: SeqError) -> Self {
        if e.maybe_applied { Self::Other(e.message) } else { Self::Rejected { code: "not_applied".into(), message: Some(e.message) } }
    }
}

/// Grund einer Sperr-Folge, die der Not-Halt abgebrochen hat.
const HALT_OVERTOOK: &str = "emergency_stop_active";

/// Ort eines Schrittfehlers.
#[derive(Debug, Clone, PartialEq)]
pub struct SeqAt {
    pub point: String,
    pub address: Value,
    pub value: Value,
}

impl SeqError {
    fn msg(m: impl Into<String>) -> Self {
        Self { message: m.into(), ..Self::default() }
    }
}

/// Ablaufzeit im Gerät: Hinweis, Merker „Schreiben abgelehnt“ und Abstand nach einem gescheiterten Erneuern.
const DEADLINE_WARNING: &str = "dv_block_without_deadline";
const DEADLINE_REJECTED: &str = "deadlineRejected";
const DEADLINE_RETRY_MS: f64 = 30_000.0;

/// Optionen von `runDvControlSequence`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeqOpts {
    pub own_only: bool,
    pub require_persist: bool,
    pub budgeted: bool,
    pub budget_hold_exempt: bool,
    /// Sperr-Folge, die der Not-Halt nach dem laufenden Schritt abbricht: seine Freigabe stellt jeden ihrer Punkte zurück.
    pub stop_on_halt: bool,
}

/// Fehler am Tor: Text und Modbus-Ausnahme.
#[derive(Debug, Clone)]
pub(crate) struct SubmitErr {
    pub message: String,
    pub exception: Option<u8>,
    /// Kann trotzdem am Gerät angekommen sein (Zeitüberschreitung).
    pub maybe_applied: bool,
}

impl SubmitErr {
    fn is_exception(&self) -> bool {
        self.exception.is_some() || is_modbus_exception(&self.message)
    }
    fn is_missing_register(&self) -> bool {
        matches!(self.exception, Some(1 | 2)) || is_missing_register_error(&self.message)
    }
}

/// `new Date().toDateString()` in Europe/Berlin (`"Tue Dec 08 2026"`).
pub fn local_day_key(now_ms: i64) -> String {
    use dvhub_types::tz::{berlin_offset_ms, civil_from_days};
    let local = now_ms + berlin_offset_ms(now_ms);
    let days = local.div_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MO: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{} {} {d:02} {y:04}", WD[days.rem_euclid(7) as usize], MO[(m - 1) as usize])
}

fn words_of(conf: &Value) -> u16 {
    let wt = crate::register_io::write_conf(conf).map(|w| dvhub_gate::wire::norm_write_type(&w)).unwrap_or_default();
    if ["int32", "uint32", "float32"].contains(&wt.as_str()) { 2 } else { 1 }
}

fn not_available(regs: &[u16], pconf: &Value) -> bool {
    let na: Vec<u16> = pconf
        .get("notAvailableRaw")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|x| (get_num(Some(x)) as i64 & 0xffff) as u16).collect())
        .unwrap_or_default();
    !na.is_empty() && regs.first().is_some_and(|r| na.contains(r))
}

fn ctrl_obj<'a>(st: &'a mut KernState, key: &str) -> &'a mut Map<String, Value> {
    obj(&mut st.ctrl, key)
}

impl Kern {
    // ------------------------------------------------------------------------------------------------------------
    // Ablage
    // ------------------------------------------------------------------------------------------------------------

    /// Beim Start: `dv_seq_saved.json` und `dv_seq_writeday.json` laden (keine/kaputte Datei → leer), Budget zeigen.
    pub(crate) fn load_dv_seq_files(&self, st: &mut KernState) {
        let read = |name: &str| -> Option<Value> {
            let raw = dvhub_core::durable::read(&self.ctx.paths.state_file(name)).ok()?;
            serde_json::from_slice::<Value>(&raw).ok().filter(Value::is_object)
        };
        if st.ctrl.get("_dvSeqSaved").is_none()
            && let Some(v) = read(DV_SEQ_SAVED_FILE)
        {
            st.set_ctrl("_dvSeqSaved", v);
        }
        if st.ctrl.get("_dvSeqWriteDay").is_none()
            && let Some(v) = read(DV_SEQ_WRITEDAY_FILE)
        {
            st.set_ctrl("_dvSeqWriteDay", v);
        }
        self.publish_dv_seq_budget(st);
    }

    fn dv_seq_saved_text(st: &KernState) -> Vec<u8> {
        control_state_text(st.ctrl.get("_dvSeqSaved").unwrap_or(&json!({}))).into_bytes()
    }

    /// Gesicherte Kundenwerte ablegen, ohne zu warten (der Aufrufer hält die Kern-Sperre).
    pub(crate) fn persist_dv_seq_saved(&self, st: &KernState) {
        let events = self.ctx.events.clone();
        dvhub_core::durable::later(
            &self.ctx.paths.state_file(DV_SEQ_SAVED_FILE),
            Some(Self::dv_seq_saved_text(st)),
            false,
            dvhub_core::durable::Flush::Full,
            move |e| {
                events.push("dv_seq_saved_persist_error", json!({"error": e}), Severity::Info);
            },
        );
    }

    /// Node `persistDvSeqSaved()` vor dem Write, der die Kundenwerte überschreibt; `false` = nicht gespeichert (Fehler höchstens stündlich
    /// im Protokoll). Wer dann verzichtet, legt den zurückgesetzten Stand mit [`Self::persist_dv_seq_saved`] ab.
    pub(crate) fn secure_dv_seq_saved(&self, st: &mut KernState) -> bool {
        let file = self.ctx.paths.state_file(DV_SEQ_SAVED_FILE);
        match dvhub_core::durable::secure(&file, Self::dv_seq_saved_text(st), false, &|| self.ctx.gate.is_halted()) {
            Ok(()) => {
                st.set_ctrl("_dvSeqSavedPending", json!(false));
                true
            }
            Err(e) => {
                let now = self.ctx.clock.now_ms() as f64;
                let pending = is_true(st.ctrl.get("_dvSeqSavedPending"));
                if !pending || now - get_num(st.ctrl.get("_dvSeqSavedErrLogAt")) >= 3_600_000.0 {
                    self.info("dv_seq_saved_persist_error", json!({"error": e}));
                    st.set_ctrl("_dvSeqSavedErrLogAt", n(now));
                }
                st.set_ctrl("_dvSeqSavedPending", json!(true));
                false
            }
        }
    }

    fn saved_get(st: &KernState, point: &str) -> Option<Value> {
        st.ctrl.get("_dvSeqSaved").and_then(|s| s.get(point)).cloned()
    }

    pub(crate) fn saved_remove(st: &mut KernState, point: &str) {
        ctrl_obj(st, "_dvSeqSaved").remove(point);
    }

    fn write_day_bucket(&self, st: &mut KernState) -> Map<String, Value> {
        let key = local_day_key(self.ctx.clock.now_ms());
        let cur = st.ctrl.get("_dvSeqWriteDay").filter(|c| c.get("key").and_then(Value::as_str) == Some(key.as_str()));
        if cur.is_none() {
            st.set_ctrl("_dvSeqWriteDay", json!({"key": key, "count": 0}));
        }
        ctrl_obj(st, "_dvSeqWriteDay").clone()
    }

    fn dv_seq_budget_left(&self, st: &mut KernState) -> f64 {
        DV_SEQ_WRITES_PER_DAY - get_num(self.write_day_bucket(st).get("count"))
    }

    /// Node `publishDvSeqBudget()` → `state.ctrl.dvSeqBudget`.
    pub(crate) fn publish_dv_seq_budget(&self, st: &mut KernState) {
        let b = self.write_day_bucket(st);
        let left = self.dv_seq_budget_left(st);
        st.set_ctrl(
            "dvSeqBudget",
            json!({"day": b.get("key"), "count": n(get_num(b.get("count"))), "left": n(left), "max": n(DV_SEQ_WRITES_PER_DAY)}),
        );
    }

    fn dv_seq_budget_count(&self, st: &mut KernState) {
        self.write_day_bucket(st);
        let b = ctrl_obj(st, "_dvSeqWriteDay");
        let c = get_num(b.get("count")) + 1.0;
        b.insert("count".into(), n(c));
        self.publish_dv_seq_budget(st);
        let day = st.ctrl.get("_dvSeqWriteDay").cloned().unwrap_or(json!({}));
        let events = self.ctx.events.clone();
        let text = control_state_text(&day).into_bytes();
        dvhub_core::durable::later(
            &self.ctx.paths.state_file(DV_SEQ_WRITEDAY_FILE),
            Some(text),
            false,
            dvhub_core::durable::Flush::Skip,
            move |e| {
                events.push("dv_seq_writeday_persist_error", json!({"error": e}), Severity::Warn);
            },
        );
    }

    // ------------------------------------------------------------------------------------------------------------
    // Tor
    // ------------------------------------------------------------------------------------------------------------

    /// Lauf-Zulassung am Gerät `inverter` (Node `admitInverterRun(loop, inHalt)`): direkt nach der Not-Halt-Prüfung
    /// des Pfads; `in_halt` = Regel, nach der die Prüfung einen Lauf im Not-Halt zulässt.
    pub(crate) fn admit_inverter_run(&self, st: &mut KernState, in_halt: Option<&str>) -> LegacyRun {
        st.inv_step = 0;
        self.ctx.gate.admit_legacy_run(INVERTER_DEVICE, in_halt)
    }

    /// MQTT-Writes nennen kein Ziel (Broker und Topic kennt der Transport): hat die Anlagen-Verbindung seit dem Beginn des
    /// Laufs (`cfg`) gewechselt, geht der Rest des Laufs nicht an das neue Gerät – der nächste Takt wertet neu aus. In
    /// Node kann das nicht vorkommen (`victron.transport`/`victron.mqtt` gelten erst nach einem Neustart).
    pub(crate) fn mqtt_target_current(&self, cfg: &Value) -> Result<(), String> {
        let now = self.ctx.config.current();
        if ["victron", "mqtt"].iter().all(|k| now.effective_config.get(*k) == cfg.get(*k)) {
            Ok(())
        } else {
            Err("Verbindung geändert — Wert des alten Stands nicht gesendet".into())
        }
    }

    /// Ein Write am Wechselrichter über das Tor (Node `submitInverter`): Roh-Register-Weg (`submit_legacy` mit der
    /// Lauf-Zulassung, keine Lease), bei MQTT-Transport `mqttWrite` (`wire` unbeachtet). `cfg` = Konfig-Stand des Laufs.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit_inverter(
        &self,
        st: &mut KernState,
        cfg: &Value,
        point: &str,
        value: f64,
        source: &str,
        kind: Kind,
        action: Action,
        loop_: Loop,
        run: &LegacyRun,
        wire: Result<LegacyWire, String>,
    ) -> Result<(), SubmitErr> {
        // Node `submitInverter`: Freigabe des Tors aus derselben Konfig wie die C2-Prüfung des Laufs, je Write.
        self.ctx.gate.set_release(INVERTER_DEVICE, inverter_release_state(&self.ctx.config.current().effective_config));
        let mqtt = transport_is_mqtt(cfg);
        let wire = if mqtt {
            self.mqtt_target_current(cfg).map_err(|message| SubmitErr { message, exception: None, maybe_applied: false })?;
            Some(LegacyWire::mqtt())
        } else {
            match wire {
                Ok(w) => Some(w),
                Err(message) => return Err(SubmitErr { message, exception: None, maybe_applied: false }),
            }
        };
        st.run_seq += 1;
        let step = st.inv_step;
        st.inv_step += 1;
        let op = GateOp {
            device: INVERTER_DEVICE.into(),
            point: point.into(),
            value: EngValue::Number(value),
            requested: None,
            source: source.into(),
            kind,
            action,
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_, seq: st.run_seq },
            step,
            rule_id: None,
            confirmed_by: None,
        };
        let r = match wire {
            Some(w) => self.ctx.gate.submit_legacy(op, w, Some(run)).await,
            None => self.ctx.gate.submit(op).await,
        };
        match r.outcome {
            Outcome::Ok | Outcome::SkippedUnchanged => Ok(()),
            Outcome::BlockedReadonly => {
                crate::read_only_guard::note_blocked_write(&format!("{point}={value}"));
                let cfg = self.ctx.config.effective_resolved();
                // Node wählt mbWriteSingle/-Multiple wie beim Schreiben: `fc` der Konfig, sonst nach Wortzahl.
                let conf = cfg.get("controlWrite").and_then(|c| c.get(point)).cloned().unwrap_or(Value::Null);
                let fc = match conf.get("fc").and_then(Value::as_u64) {
                    Some(f) if f > 0 => f as u8,
                    _ => match encode(point, value, &conf) {
                        Ok((_, words, ..)) if words.len() > 1 => 16,
                        _ => 6,
                    },
                };
                Err(SubmitErr {
                    message: crate::read_only_guard::legacy_violation_message(transport_is_mqtt(&cfg), fc, point),
                    exception: None,
                    maybe_applied: false,
                })
            }
            Outcome::BlockedNothalt => Err(SubmitErr { message: "emergency_stop_active".into(), exception: None, maybe_applied: false }),
            _ => {
                let message = r
                    .error
                    .clone()
                    .or_else(|| r.exception_code.map(|c| format!("modbus exception {c}")))
                    .or(r.reason.clone())
                    .or(r.detail.clone())
                    .unwrap_or_else(|| "write failed".into());
                // Vor dem Senden abgewiesen hat das Tor alles außer `Error`; dort sagt die Zustellung, ob etwas ankam.
                let maybe_applied = r.outcome == Outcome::Error && r.delivery.is_none_or(|d| d.possibly_effective());
                Err(SubmitErr { message, exception: r.exception_code, maybe_applied })
            }
        }
    }

    // ------------------------------------------------------------------------------------------------------------
    // runDvControlSequence
    // ------------------------------------------------------------------------------------------------------------

    /// Node `verifySequenceWrite(point, pconf, words)`.
    async fn verify_sequence_write(&self, point: &str, pconf: &Value, words: &[u16]) -> Result<(), SeqError> {
        let Some(req) = seq_read_req(pconf, words.len() as u16) else { return Err(SeqError::msg("invalid read address")) };
        let reader = self.reader();
        let regs = match reader.read(req.clone()).await {
            Ok(r) => r,
            Err(e) if is_modbus_exception(&e) => match reader.read(req).await {
                Ok(r) => r,
                Err(e2) if is_modbus_exception(&e2) => {
                    self.log(
                        "dv_seq_verify_inconclusive",
                        json!({"point": point, "address": pconf.get("address"), "expected": words, "error": e2}),
                        Severity::Warn,
                    );
                    return Ok(());
                }
                Err(e2) => return Err(SeqError::msg(e2)),
            },
            Err(e) => return Err(SeqError::msg(e)),
        };
        // Nachfrist: Manche Geräte zeigen den Wert erst kurz danach; ein Not-Halt beendet das Warten.
        let mut regs = regs;
        for ms in [200u64, 400, 900] {
            if (words_match(&regs, words) && regs.len() >= words.len()) || self.ctx.gate.is_halted() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            if let Some(req) = seq_read_req(pconf, words.len() as u16)
                && let Ok(r) = reader.read(req).await
            {
                regs = r;
            }
        }
        if words_match(&regs, words) && regs.len() >= words.len() {
            return Ok(());
        }
        self.log(
            "dv_seq_readback_mismatch",
            json!({"point": point, "address": pconf.get("address"), "expected": words, "actual": regs}),
            Severity::Warn,
        );
        let join = |w: &[u16]| w.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
        Err(SeqError {
            message: format!("Rücklesung {point} weicht ab (Soll {}, Ist {})", join(words), join(&regs)),
            readback_mismatch: true,
            ..SeqError::default()
        })
    }

    /// Node `resolveRestoreValue(step, pconf, savedValue)` → `(Wert, Wörter)`; `None` = nicht zurückschreibbar.
    fn resolve_restore_value(&self, step: &Value, pconf: &Value, saved: &Value) -> Option<(f64, Vec<u16>)> {
        let point = step.get("point").cloned().unwrap_or(Value::Null);
        let p = point.as_str().unwrap_or("");
        let sv = get_num(Some(saved));
        match encode(p, sv, pconf) {
            Ok((_, w, ..)) => Some((sv, w)),
            Err(e) => {
                // Altbestand: int16-Rohwort als vorzeichenlose Zahl gesichert
                let scale = pconf.get("scale").filter(|v| !v.is_null()).map_or(1.0, |v| get_num(Some(v)));
                let offset = pconf.get("offset").filter(|v| !v.is_null()).map_or(0.0, |v| get_num(Some(v)));
                let legacy = (sv - offset) / scale;
                let rounded = legacy.round();
                let wt = crate::register_io::write_conf(pconf).map(|w| dvhub_gate::wire::norm_write_type(&w)).unwrap_or_default();
                if wt == "int16"
                    && legacy.is_finite()
                    && (legacy - rounded).abs() < 1e-6
                    && (32768.0..=65535.0).contains(&rounded)
                    && let Ok(value) = decode(&[rounded as u16], pconf)
                    && let Ok((raw, w, ..)) = encode(p, value, pconf)
                {
                    self.info("dv_seq_restore_legacy_decoded", json!({"point": point, "saved": saved, "value": n(value), "raw": raw}));
                    return Some((value, w));
                }
                let fallback = step.get("restoreDefault").filter(|v| !v.is_null());
                let enc = fallback.and_then(|f| encode(p, get_num(Some(f)), pconf).ok());
                self.log(
                    "dv_seq_restore_invalid",
                    json!({"point": point, "saved": saved, "error": e, "fallback": if enc.is_some() { fallback.cloned().unwrap_or(Value::Null) } else { Value::Null }}),
                    Severity::Warn,
                );
                enc.map(|(_, w, ..)| (get_num(fallback), w))
            }
        }
    }

    /// Node `runDvControlSequence(steps, opts)`.
    pub(crate) async fn run_dv_control_sequence(
        &self,
        st: &mut KernState,
        cfg: &Value,
        steps: &[Value],
        opts: SeqOpts,
        gate: &SeqGate,
    ) -> Result<(), SeqError> {
        if let Some(g) = self.device_write_gate(st, cfg) {
            return Err(SeqError::msg(g));
        }
        if opts.budgeted && !opts.budget_hold_exempt && self.dv_seq_budget_left(st) <= 0.0 {
            return Err(SeqError { message: "dv_seq_budget_exhausted".into(), budget_hold: true, ..SeqError::default() });
        }
        if st.ctrl.get("_dvSeqSaved").is_none_or(|v| !v.is_object()) {
            st.set_ctrl("_dvSeqSaved", json!({}));
        }
        st.dv_mono.remove(DEADLINE_REJECTED);
        let mut skipped_optional: Vec<String> = Vec::new();
        let mut freshly: Vec<String> = Vec::new();
        // 1. Sichern
        let save = self.dv_seq_save(st, cfg, steps, &mut skipped_optional, &mut freshly).await;
        if let Err(e) = save {
            for p in &freshly {
                Self::saved_remove(st, p);
            }
            return Err(e);
        }
        if !freshly.is_empty() && !self.secure_dv_seq_saved(st) && opts.require_persist {
            for p in &freshly {
                Self::saved_remove(st, p);
            }
            self.persist_dv_seq_saved(st);
            return Err(SeqError::msg("dv_seq_saved konnte nicht gespeichert werden — Sperre nicht geschrieben"));
        }
        if steps.iter().any(|s| is_true(s.get("confirm")) && skipped_optional.contains(&Self::seq_point(s))) {
            st.dv_mono.insert(DEADLINE_REJECTED.into(), self.ctx.clock.mono());
        }
        // 2. Schreiben
        let mut steps_written: u32 = 0;
        let mut res: Result<(), SeqError> = Ok(());
        for step in steps {
            if opts.stop_on_halt && self.halt_overtook(st) {
                res = Err(SeqError::msg(HALT_OVERTOOK));
                break;
            }
            let point = Self::seq_point(step);
            if skipped_optional.contains(&point) {
                continue;
            }
            let (pconf, words, restore) = match self.dv_seq_write_step(st, cfg, step, &point, &opts, gate).await {
                SeqStep::Skip => continue,
                SeqStep::Fail(e) => {
                    res = Err(e);
                    break;
                }
                SeqStep::Written { pconf, words, restore } => (pconf, words, restore),
            };
            steps_written += 1;
            if is_true(pconf.get("verify"))
                && let Err(e) = self.verify_sequence_write(&point, &pconf, &words).await
            {
                res = Err(e);
                break;
            }
            if restore && Self::saved_get(st, &point).is_some() {
                Self::saved_remove(st, &point);
                self.persist_dv_seq_saved(st);
            }
        }
        if opts.budgeted && steps_written > 0 {
            self.dv_seq_budget_count(st);
        }
        res.map_err(|mut e| {
            e.steps_written = steps_written;
            e.maybe_applied |= steps_written > 0;
            e
        })
    }

    /// Zeile `controlWrite.<point>` für einen Sequenzpunkt: muss eingeschaltet und aufgelöst sein.
    fn seq_pconf(cfg: &Value, point: &str) -> Result<Value, SeqError> {
        let p = cfg.get("controlWrite").and_then(|c| c.get(point)).filter(|p| truthy(p.get("enabled")));
        let Some(p) = p else { return Err(SeqError::msg(format!("sequence point not enabled: {point}"))) };
        if p.get("address").is_none_or(Value::is_null) {
            return Err(SeqError::msg(format!("sequence point unresolved (sunspec scan pending): {point}")));
        }
        Ok(p.clone())
    }

    fn seq_point(s: &Value) -> String {
        s.get("point").and_then(Value::as_str).unwrap_or("").to_owned()
    }

    /// Sequenz Schritt 1: die Werte der Schritte mit `saveBefore` lesen und im Zustand sichern. Frisch gesicherte
    /// Punkte kommen in `freshly`, übersprungene optionale in `skipped_optional`.
    async fn dv_seq_save(
        &self,
        st: &mut KernState,
        cfg: &Value,
        steps: &[Value],
        skipped_optional: &mut Vec<String>,
        freshly: &mut Vec<String>,
    ) -> Result<(), SeqError> {
        for step in steps {
            let point = Self::seq_point(step);
            if !is_true(step.get("saveBefore")) || Self::saved_get(st, &point).is_some() {
                continue;
            }
            let pconf = Self::seq_pconf(cfg, &point)?;
            let req = seq_read_req(&pconf, words_of(&pconf)).ok_or_else(|| SeqError::msg("invalid read address"))?;
            let regs = match self.reader().read(req).await {
                Ok(r) => r,
                Err(e) => {
                    if is_true(step.get("optional")) && is_missing_register_error(&e) {
                        skipped_optional.push(point);
                        continue;
                    }
                    return Err(SeqError::msg(e));
                }
            };
            if is_true(step.get("optional")) && not_available(&regs, &pconf) {
                continue;
            }
            let v = decode(&regs, &pconf).map_err(SeqError::msg)?;
            ctrl_obj(st, "_dvSeqSaved").insert(point.clone(), n(v));
            freshly.push(point);
        }
        Ok(())
    }

    /// Sequenz Schritt 2, ein Schritt: Wert bestimmen (Wiederherstellen oder fest), über das Tor schreiben, Ausnahme beim
    /// Wiederherstellen nur dann als „schon gesetzt“ werten, wenn die Rücklesung gelingt und die Werte passen (sonst `Fail`). `Skip` = nächster Schritt, `Fail` = Sequenz endet mit Fehler.
    async fn dv_seq_write_step(
        &self,
        st: &mut KernState,
        cfg: &Value,
        step: &Value,
        point: &str,
        opts: &SeqOpts,
        gate: &SeqGate,
    ) -> SeqStep {
        let pconf = match Self::seq_pconf(cfg, point) {
            Ok(p) => p,
            Err(e) => {
                return SeqStep::Fail(e);
            }
        };
        let restore = is_true(step.get("restore"));
        let saved = Self::saved_get(st, point).filter(|v| !v.is_null());
        let (value, words) = if restore {
            let v = if opts.own_only { saved.clone() } else { saved.clone().or_else(|| step.get("restoreDefault").cloned()) };
            let Some(v) = v.filter(|v| !v.is_null()) else { return SeqStep::Skip };
            if let Some(sv) = &saved {
                let Some(r) = self.resolve_restore_value(step, &pconf, sv) else {
                    Self::saved_remove(st, point);
                    self.persist_dv_seq_saved(st);
                    return SeqStep::Skip;
                };
                r
            } else {
                match encode(point, get_num(Some(&v)), &pconf) {
                    Ok((_, w, ..)) => (get_num(Some(&v)), w),
                    Err(e) => {
                        return SeqStep::Fail(SeqError::msg(e));
                    }
                }
            }
        } else {
            let v = get_num(step.get("value"));
            match encode(point, v, &pconf) {
                Ok((_, w, ..)) => (v, w),
                Err(e) => {
                    return SeqStep::Fail(SeqError::msg(e));
                }
            }
        };
        let kind = if restore { Kind::Restore } else { Kind::SequenceStep };
        let fc = if truthy(pconf.get("fc")) {
            get_num(pconf.get("fc"))
        } else if words.len() > 1 {
            16.0
        } else {
            6.0
        };
        let wire = legacy_wire(&pconf, words.clone(), fc == 16.0 || words.len() > 1);
        if let Err(e) = self.submit_inverter(st, cfg, point, value, &gate.source, kind, gate.action, gate.loop_, &gate.run, wire).await {
            // Ablaufzeit (`confirm`): Lehnt das Gerät sie ab, wird trotzdem gesperrt; die Nachkontrolle meldet es.
            if is_true(step.get("optional")) && (e.is_missing_register() || (is_true(step.get("confirm")) && e.is_exception())) {
                if is_true(step.get("confirm")) {
                    st.dv_mono.insert(DEADLINE_REJECTED.into(), self.ctx.clock.mono());
                }
                self.info("dv_seq_optional_write_skipped", json!({"point": point, "address": pconf.get("address"), "error": e.message}));
                return SeqStep::Skip;
            }
            if restore && e.is_exception() {
                let already = match seq_read_req(&pconf, words.len() as u16) {
                    Some(req) => self.reader().read(req).await.is_ok_and(|regs| regs.len() >= words.len() && words_match(&regs, &words)),
                    None => false,
                };
                if already {
                    self.log(
                        "dv_seq_restore_already_set",
                        json!({"point": point, "address": pconf.get("address"), "value": words, "error": e.message}),
                        Severity::Warn,
                    );
                    if Self::saved_get(st, point).is_some() {
                        Self::saved_remove(st, point);
                        self.persist_dv_seq_saved(st);
                    }
                    return SeqStep::Skip;
                }
            }
            return SeqStep::Fail(SeqError {
                message: e.message,
                maybe_applied: e.maybe_applied,
                at: Some(Box::new(SeqAt {
                    point: point.to_owned(),
                    address: pconf.get("address").cloned().unwrap_or(Value::Null),
                    value: if words.len() > 1 { json!(words) } else { json!(words[0]) },
                })),
                ..SeqError::default()
            });
        }
        SeqStep::Written { pconf, words, restore }
    }

    /// Node `runFlagSequence(flag, steps, bootRelease, budgetHoldExempt, gate)` → `true` = übersprungen
    /// (`no_own_block`).
    async fn run_flag_sequence(
        &self,
        st: &mut KernState,
        cfg: &Value,
        flag: &str,
        steps: &[Value],
        boot_release: bool,
        stop_on_halt: bool,
        exempt: bool,
        gate: &SeqGate,
    ) -> Result<bool, SeqError> {
        let budgeted = flag == "feedExcessDcPv";
        if !boot_release {
            let o = SeqOpts { require_persist: true, budgeted, budget_hold_exempt: exempt, stop_on_halt, ..SeqOpts::default() };
            self.run_dv_control_sequence(st, cfg, steps, o, gate).await?;
            return Ok(false);
        }
        let own = steps.iter().any(|s| {
            is_true(s.get("restore"))
                && Self::saved_get(st, s.get("point").and_then(Value::as_str).unwrap_or("")).is_some_and(|v| !v.is_null())
        });
        if !own {
            let points: Vec<Value> = steps.iter().map(|s| s.get("point").cloned().unwrap_or(Value::Null)).collect();
            self.info("dv_release_skipped_no_own_block", json!({"flag": flag, "points": points}));
            return Ok(true);
        }
        let o = SeqOpts { own_only: true, budgeted, budget_hold_exempt: exempt, ..SeqOpts::default() };
        self.run_dv_control_sequence(st, cfg, steps, o, gate).await?;
        Ok(false)
    }

    // ------------------------------------------------------------------------------------------------------------
    // Backoff / abgelehnte Sperre
    // ------------------------------------------------------------------------------------------------------------

    fn flag_state<'a>(st: &'a mut KernState, map: &str, flag: &str) -> &'a mut Map<String, Value> {
        let m = ctrl_obj(st, map);
        let e = m.entry(flag.to_owned()).or_insert_with(|| json!({"fails": 0, "nextAt": 0, "lastError": null}));
        obj_root(e)
    }

    fn mono_since_ms(&self, st: &KernState, key: &str) -> Option<f64> {
        st.dv_mono.get(key).map(|m| self.ctx.clock.mono().saturating_duration_since(*m).as_millis() as f64)
    }

    /// Node `dvLockRefusedHold(flag)`.
    fn dv_lock_refused_hold(&self, st: &mut KernState, flag: &str) -> Option<Value> {
        let r = Self::flag_state(st, "_dvLockRefused", flag).clone();
        if get_num(r.get("fails")) < DV_LOCK_REFUSED_AFTER {
            return None;
        }
        let since = self.mono_since_ms(st, &format!("refused:{flag}"));
        let in_hold = since.map_or_else(|| (self.ctx.clock.now_ms() as f64) < get_num(r.get("nextAt")), |s| s < DV_LOCK_REFUSED_MS);
        in_hold.then(
            || json!({"ok": false, "error": r.get("lastError"), "refusedHold": true, "retryAt": r.get("nextAt"), "fails": r.get("fails")}),
        )
    }

    /// Node `dvLockRefusedNote(flag, feedIn, e)`.
    fn dv_lock_refused_note(&self, st: &mut KernState, flag: &str, feed_in: bool, e: &SeqError) {
        if feed_in {
            return;
        }
        let now = self.ctx.clock.now_ms() as f64;
        let mono = self.ctx.clock.mono();
        let r = Self::flag_state(st, "_dvLockRefused", flag);
        if !e.readback_mismatch {
            r.insert("fails".into(), json!(0));
            r.insert("nextAt".into(), json!(0));
            r.insert("lastError".into(), Value::Null);
            return;
        }
        let fails = get_num(r.get("fails")) + 1.0;
        r.insert("fails".into(), n(fails));
        r.insert("lastError".into(), json!(e.message));
        if fails >= DV_LOCK_REFUSED_AFTER {
            r.insert("nextAt".into(), n(now + DV_LOCK_REFUSED_MS));
            st.dv_mono.insert(format!("refused:{flag}"), mono);
            if fails == DV_LOCK_REFUSED_AFTER {
                self.log(
                    "dv_lock_refused_hold",
                    json!({"register": flag, "fails": n(fails), "error": e.message,
                        "text": format!("DVhub: Das Gerät lehnt die Abregelung {}× ab ({}) — neuer Versuch alle {} min statt alle paar Sekunden, um den Gerätespeicher zu schonen. Bitte Profil und Gerät prüfen.",
                            dvhub_config::js::number_to_string(fails), e.message, dvhub_config::js::number_to_string(DV_LOCK_REFUSED_MS / 60_000.0))}),
                    Severity::Error,
                );
            }
        }
    }

    /// Wartezeit nach gescheiterten Freigaben beenden: im Not-Halt bestimmt `halt_retry` Zahl und Abstand.
    pub(crate) fn end_release_backoff(st: &mut KernState) {
        let b = Self::flag_state(st, "_dvReleaseBackoff", "feedExcessDcPv");
        b.insert("fails".into(), json!(0));
        b.insert("nextAt".into(), json!(0));
    }

    fn dv_lock_refused_clear(st: &mut KernState, flag: &str) {
        if let Some(m) = st.ctrl.get_mut("_dvLockRefused").and_then(|m| m.get_mut(flag)).and_then(Value::as_object_mut) {
            m.insert("fails".into(), json!(0));
            m.insert("nextAt".into(), json!(0));
            m.insert("lastError".into(), Value::Null);
        }
    }

    // ------------------------------------------------------------------------------------------------------------
    // applyDvVictronControl
    // ------------------------------------------------------------------------------------------------------------

    /// Not-Halt gedrückt, während der Takt noch schreibt.
    fn halt_overtook(&self, st: &KernState) -> bool {
        !st.paused() && self.ctx.gate.is_halted()
    }

    /// Läuft die Sperre `steps` im Not-Halt nicht weiter und stellt die Freigabe von `pc` alle ihre Punkte zurück?
    fn halt_frees_block(&self, pc: &Value, steps: &[Value], free: &str, reason: &str) -> bool {
        let points = |s: &[Value]| s.iter().map(Self::seq_point).collect::<Vec<_>>();
        let back = pc.get("sequence").and_then(|s| s.get(free)).and_then(Value::as_array).map(|s| points(s)).unwrap_or_default();
        !not_halt::allows_dv_reason(reason, &self.policy) && points(steps).iter().all(|p| back.contains(p))
    }

    /// Node `applyDvVictronControl(feedIn, {explicit, reason})`.
    pub async fn apply_dv_victron_control(&self, st: &mut KernState, cfg: &Value, feed_in: bool, explicit: bool, reason: Option<&str>) {
        let Some(dc) = cfg.get("dvControl").filter(|d| truthy(Some(d))) else { return };
        if !feed_in && !explicit {
            self.dv_refresh_block(st, cfg, dc, reason).await;
        }
        if !self.dv_apply_allowed(st, cfg, dc, feed_in, explicit, reason) {
            return;
        }
        if st.dv_unconfirmed.is_some() {
            // Gilt für diesen Versuch; scheitert er, frühestens nach dem Prüfabstand wieder. Erfolg löscht die Vormerkung unten.
            let wait = dvhub_control::schedule_eval::resolve_control_write_verify(cfg).min_interval_ms;
            st.dv_unconfirmed = Some(self.ctx.clock.mono() + std::time::Duration::from_millis(wait as u64));
        }
        let paused = st.paused();
        let action = if feed_in {
            if paused && reason == Some("emergency_stop_release") {
                Action::HaltNeutralize
            } else if explicit {
                Action::Command
            } else {
                Action::AutoRestore
            }
        } else if reason.is_some_and(|r| ["negative_price_protection", "dv_forced_off", "paragraph14a_production_block"].contains(&r)) {
            Action::ProtectiveLimit
        } else {
            Action::Command
        };
        let kind = if action == Action::HaltNeutralize { Kind::Neutralize } else { Kind::Write };
        // Lauf-Zulassung direkt nach der Not-Halt-Prüfung oben: beide Flaggen samt Sequenzen sind EIN Lauf; im
        // Not-Halt ist der Grund die Regel (Node `admitInverterRun('eval', dvPaused ? reason : null)`).
        let run = self.admit_inverter_run(st, if paused { reason } else { None });
        let gate = SeqGate { action, source: reason.unwrap_or("dv_control").into(), loop_: Loop::Eval, run };
        let mqtt = transport_is_mqtt(cfg);
        let boot_release = !explicit && feed_in && st.ctrl.get("_lastDvFeedIn").is_none();
        let mut results = Map::new();
        let mut all_ok = true;
        let mut direct_vals: [(&str, Option<f64>); 2] = [("feedExcessDcPv", None), ("dontFeedExcessAcPv", None)];
        let now = self.ctx.clock.now_ms() as f64;
        let x = DvApply { feed_in, explicit, gate, kind, action, mqtt, boot_release, now };
        if !feed_in {
            self.releases().sending(crate::halt_retry::PV_BLOCK, None);
        }

        // --- feedExcessDcPv ---
        if let Some(pc) = dc.get("feedExcessDcPv").filter(|p| truthy(p.get("enabled"))) {
            self.dv_apply_feed_excess(st, cfg, pc, &x, &mut results, &mut all_ok, &mut direct_vals[0].1).await;
        }

        // --- dontFeedExcessAcPv ---
        // Hat der Not-Halt die erste Sperre abgebrochen, beginnt die zweite nicht mehr.
        let halted = results.values().any(|r| r.get("error").and_then(Value::as_str) == Some(HALT_OVERTOOK));
        if let Some(pc) = dc.get("dontFeedExcessAcPv").filter(|p| truthy(p.get("enabled")) && !halted) {
            self.dv_apply_dont_feed_ac(st, cfg, pc, &x, &mut results, &mut all_ok, &mut direct_vals[1].1).await;
        }

        self.dv_record_result(st, feed_in, reason, &results, all_ok);
        self.dv_record_direct_writes(st, cfg, dc, reason, &results, direct_vals);
    }

    /// Sperre mit Ablaufzeit im Gerät (Profil `refreshEveryMs`, Rust-Zusatz): die eigene Sperr-Folge rechtzeitig erneut
    /// schreiben, solange sie gilt. Scheitert das, nach 30 s wieder (die Frist im Gerät läuft weiter). Zählt nicht gegen
    /// das Tagesbudget.
    async fn dv_refresh_block(&self, st: &mut KernState, cfg: &Value, dc: &Value, reason: Option<&str>) {
        if st.paused() || !truthy(dc.get("enabled")) || !self.dv_write_unneeded(st, false, false) {
            return;
        }
        let Some(pc) = dc.get("feedExcessDcPv").filter(|p| truthy(p.get("enabled"))) else { return };
        let every = get_num(pc.get("refreshEveryMs"));
        let Some(steps) = pc.get("sequence").and_then(|s| s.get("0")).and_then(Value::as_array).cloned() else { return };
        // Nur die eigene Sperre; während der Null-Einspeise-Regler regelt, gehört die Rate ihm.
        let own = steps.iter().any(|s| is_true(s.get("saveBefore")) && Self::saved_get(st, &Self::seq_point(s)).is_some());
        let capped = st.ctrl.get("_zfi").is_some_and(|z| truthy(z.get("capActive")));
        if every.is_nan()
            || every <= 0.0
            || !own
            || capped
            || self.mono_since_ms(st, "refresh:feedExcessDcPv").is_some_and(|ms| ms < every)
            || self.mono_since_ms(st, "refreshTry:feedExcessDcPv").is_some_and(|ms| ms < DEADLINE_RETRY_MS)
        {
            return;
        }
        if self.write_config_unsafe(st, cfg, reason, false) {
            return;
        }
        let run = self.admit_inverter_run(st, None);
        let gate = SeqGate { action: Action::ProtectiveLimit, source: reason.unwrap_or("dv_control").into(), loop_: Loop::Eval, run };
        let opts = SeqOpts { require_persist: true, stop_on_halt: true, ..SeqOpts::default() };
        let mono = self.ctx.clock.mono();
        st.dv_mono.insert("refreshTry:feedExcessDcPv".into(), mono);
        if let Err(e) = self.run_dv_control_sequence(st, cfg, &steps, opts, &gate).await {
            self.log("dv_block_refresh_failed", json!({"error": e.message}), Severity::Warn);
            return;
        }
        st.dv_mono.insert("refresh:feedExcessDcPv".into(), mono);
        self.dv_check_deadline(st, cfg, &steps).await;
    }

    /// Nachkontrolle der Ablaufzeit (Schritt mit `confirm`), nach jedem Schreiben der Sperre. Nur ein abgelehntes
    /// Schreiben, ein fehlendes Register oder eine gelesene 0 heißen „keine Frist“: melden und nicht weiter nachschreiben
    /// (erst die nächste Sperre prüft neu). Ein Lesefehler sagt nichts; ein kleinerer Wert ist eine herunterzählende Frist.
    async fn dv_check_deadline(&self, st: &mut KernState, cfg: &Value, steps: &[Value]) {
        for step in steps.iter().filter(|s| is_true(s.get("confirm"))) {
            let want = get_num(step.get("value"));
            let mut have = None;
            if st.dv_mono.contains_key(DEADLINE_REJECTED) {
                have = Some(0.0);
            } else if let Ok(p) = Self::seq_pconf(cfg, &Self::seq_point(step))
                && let Some(req) = seq_read_req(&p, words_of(&p))
            {
                have = self.reader().read(req).await.ok().and_then(|r| decode(&r, &p).ok());
            }
            match have {
                Some(0.0) => {
                    self.ctx.state.warn(
                        DEADLINE_WARNING,
                        "Der Wechselrichter nimmt keine Ablaufzeit an: Fällt DVhub während der Abregelung aus, bleibt der Akku auf Laden.",
                        true,
                    );
                    let mono = self.ctx.clock.mono();
                    st.dv_mono.insert("refresh:feedExcessDcPv".into(), mono + std::time::Duration::from_secs(24 * 3600));
                }
                Some(v) if v > 0.0 && v <= want => self.ctx.state.clear_warning(DEADLINE_WARNING),
                _ => {}
            }
        }
    }

    /// Darf dieser Aufruf schreiben? Nein bei unsicherer Konfiguration, im Not-Halt ohne erlaubten Grund (einmal
    /// protokolliert), bei abgeschalteter Steuerung (außer Freigabe) und wenn der Zustand schon stimmt.
    fn dv_apply_allowed(&self, st: &mut KernState, cfg: &Value, dc: &Value, feed_in: bool, explicit: bool, reason: Option<&str>) -> bool {
        let halt_release = feed_in && reason == Some("emergency_stop_release");
        if self.write_config_unsafe(st, cfg, reason, halt_release) {
            return false;
        }
        if st.paused() {
            let allowed = halt_release || (!feed_in && reason.is_some_and(|r| not_halt::allows_dv_reason(r, &self.policy)));
            if !allowed {
                let nh = crate::regeltakt::not_halt_dv_state(&mut st.ctrl);
                if !is_true(nh.get("blockedLogged")) {
                    nh.insert("blockedLogged".into(), json!(true));
                    self.log("dv_write_blocked_nothalt", json!({"feedIn": feed_in, "reason": reason}), Severity::Warn);
                }
                return false;
            }
        }
        if !truthy(dc.get("enabled")) && !feed_in {
            return false;
        }
        if self.dv_write_unneeded(st, feed_in, explicit) {
            return false;
        }
        true
    }

    /// Flagge `feedExcessDcPv` (Einspeisung aus DC-PV) schreiben, mit Rückzugs-Zeit nach Fehlern und Tagesbudget.
    #[allow(clippy::too_many_arguments)]
    async fn dv_apply_feed_excess(
        &self,
        st: &mut KernState,
        cfg: &Value,
        pc: &Value,
        x: &DvApply,
        results: &mut Map<String, Value>,
        all_ok: &mut bool,
        direct: &mut Option<f64>,
    ) {
        let (feed_in, explicit) = (x.feed_in, x.explicit);
        let val = if feed_in { 1.0 } else { 0.0 };
        let key = if feed_in { "1" } else { "0" };
        let seq = pc.get("sequence").and_then(|s| s.get(key)).and_then(Value::as_array).cloned();
        let bk = Self::flag_state(st, "_dvReleaseBackoff", "feedExcessDcPv").clone();
        let since = self.mono_since_ms(st, "backoff:feedExcessDcPv");
        let in_backoff = since.map_or_else(|| x.now < get_num(bk.get("nextAt")), |s| s < DV_RELEASE_BACKOFF_MS);
        let refused = if !feed_in && seq.is_some() { self.dv_lock_refused_hold(st, "feedExcessDcPv") } else { None };
        if feed_in && !explicit && get_num(bk.get("fails")) >= DV_RELEASE_BACKOFF_AFTER && in_backoff {
            results.insert(
                "feedExcessDcPv".into(),
                json!({"ok": false, "error": bk.get("lastError"), "backoff": true, "retryAt": bk.get("nextAt"), "fails": bk.get("fails")}),
            );
            *all_ok = false;
        } else if let Some(h) = refused {
            results.insert("feedExcessDcPv".into(), h);
            *all_ok = false;
        } else {
            let r: Result<bool, SeqError> = if let Some(steps) = &seq {
                let stop = !feed_in && self.halt_frees_block(pc, steps, "1", &x.gate.source);
                // Die eine Rücknahme im Not-Halt wartet nicht auf Mitternacht.
                let exempt = !feed_in || explicit || x.action == Action::HaltNeutralize;
                self.run_flag_sequence(st, cfg, "feedExcessDcPv", steps, x.boot_release, stop, exempt, &x.gate).await
            } else {
                let r = self
                    .submit_inverter(
                        st,
                        cfg,
                        "feedExcessDcPv",
                        val,
                        &x.gate.source,
                        x.kind,
                        x.action,
                        Loop::Eval,
                        &x.gate.run,
                        legacy_wire(pc, vec![val as u16], false),
                    )
                    .await;
                if r.is_ok() && !x.mqtt {
                    *direct = Some(val);
                }
                r.map(|()| false).map_err(|e| SeqError::msg(e.message))
            };
            match r {
                Ok(skipped) => {
                    if !feed_in {
                        let mono = self.ctx.clock.mono();
                        st.dv_mono.insert("refresh:feedExcessDcPv".into(), mono);
                        if let Some(steps) = &seq
                            && get_num(pc.get("refreshEveryMs")) > 0.0
                        {
                            self.dv_check_deadline(st, cfg, steps).await;
                        }
                    } else {
                        // Die Sperre ist zu Ende, der Hinweis dazu gilt nicht mehr.
                        self.ctx.state.clear_warning(DEADLINE_WARNING);
                    }
                    if skipped {
                        results.insert("feedExcessDcPv".into(), json!({"ok": true, "value": n(val), "skipped": "no_own_block"}));
                    } else {
                        results.insert("feedExcessDcPv".into(), json!({"ok": true, "value": n(val)}));
                        self.info(
                            "dv_victron_write",
                            json!({"register": "feedExcessDcPv", "address": pc.get("address"), "value": n(val), "feedIn": feed_in}),
                        );
                    }
                    let b = Self::flag_state(st, "_dvReleaseBackoff", "feedExcessDcPv");
                    b.insert("fails".into(), json!(0));
                    b.insert("nextAt".into(), json!(0));
                    b.insert("lastError".into(), Value::Null);
                    Self::dv_lock_refused_clear(st, "feedExcessDcPv");
                }
                Err(e) => {
                    *all_ok = false;
                    if e.budget_hold {
                        results.insert("feedExcessDcPv".into(), json!({"ok": false, "budgetHold": true}));
                        let b = st.ctrl.get("dvSeqBudget").cloned().unwrap_or(json!({}));
                        if st.ctrl.get("_dvSeqBudgetHoldDay") != b.get("day") {
                            st.set_ctrl("_dvSeqBudgetHoldDay", b.get("day").cloned().unwrap_or(Value::Null));
                            let max = b.get("max").filter(|m| !m.is_null()).map_or(DV_SEQ_WRITES_PER_DAY, |m| get_num(Some(m)));
                            self.log(
                                "dv_control_seq_budget",
                                json!({"register": "feedExcessDcPv", "feedIn": feed_in, "count": b.get("count"), "max": b.get("max"),
                                    "text": format!("DVhub: Tagesbudget für die Einspeise-Abregelung ({} Sequenzen/Tag) erreicht — Zustand wird gehalten, bis Mitternacht wird nicht weiter am Einspeise-Register geschrieben.", dvhub_config::js::number_to_string(max))}),
                                Severity::Warn,
                            );
                        }
                    } else {
                        let mut r = json!({"ok": false, "error": e.message});
                        if e.steps_written > 0 {
                            r["stepsWritten"] = json!(e.steps_written);
                        }
                        results.insert("feedExcessDcPv".into(), r);
                        if seq.is_some() {
                            self.dv_lock_refused_note(st, "feedExcessDcPv", feed_in, &e);
                        }
                        let mut details = json!({"register": "feedExcessDcPv", "feedIn": feed_in,
                            "point": e.at.as_ref().map_or_else(|| "feedExcessDcPv".to_owned(), |a| a.point.clone()),
                            "address": e.at.as_ref().map_or_else(|| pc.get("address").cloned().unwrap_or(Value::Null), |a| a.address.clone()),
                            "value": e.at.as_ref().map_or_else(|| n(val), |a| a.value.clone())});
                        if feed_in {
                            let mono = self.ctx.clock.mono();
                            let b = Self::flag_state(st, "_dvReleaseBackoff", "feedExcessDcPv");
                            let fails = get_num(b.get("fails")) + 1.0;
                            b.insert("fails".into(), n(fails));
                            b.insert("lastError".into(), json!(e.message));
                            let next = if fails >= DV_RELEASE_BACKOFF_AFTER { x.now + DV_RELEASE_BACKOFF_MS } else { 0.0 };
                            b.insert("nextAt".into(), n(next));
                            if next > 0.0 {
                                st.dv_mono.insert("backoff:feedExcessDcPv".into(), mono);
                            }
                            details["fails"] = n(fails);
                            if next > 0.0 {
                                details["retryAt"] = n(next);
                            }
                        }
                        details["error"] = json!(e.message);
                        self.info("dv_victron_write_error", details);
                    }
                }
            }
        }
    }

    /// Flagge `dontFeedExcessAcPv` (Einspeisung aus AC-PV sperren) schreiben.
    #[allow(clippy::too_many_arguments)]
    async fn dv_apply_dont_feed_ac(
        &self,
        st: &mut KernState,
        cfg: &Value,
        pc: &Value,
        x: &DvApply,
        results: &mut Map<String, Value>,
        all_ok: &mut bool,
        direct: &mut Option<f64>,
    ) {
        let feed_in = x.feed_in;
        let val = if feed_in { 0.0 } else { 1.0 };
        let key = if feed_in { "0" } else { "1" };
        let seq = pc.get("sequence").and_then(|s| s.get(key)).and_then(Value::as_array).cloned();
        let refused = if !feed_in && seq.is_some() { self.dv_lock_refused_hold(st, "dontFeedExcessAcPv") } else { None };
        if let Some(h) = refused {
            results.insert("dontFeedExcessAcPv".into(), h);
            *all_ok = false;
        } else {
            let r: Result<bool, SeqError> = if let Some(steps) = &seq {
                let stop = !feed_in && self.halt_frees_block(pc, steps, "0", &x.gate.source);
                self.run_flag_sequence(st, cfg, "dontFeedExcessAcPv", steps, x.boot_release, stop, false, &x.gate).await
            } else {
                let r = self
                    .submit_inverter(
                        st,
                        cfg,
                        "dontFeedExcessAcPv",
                        val,
                        &x.gate.source,
                        x.kind,
                        x.action,
                        Loop::Eval,
                        &x.gate.run,
                        legacy_wire(pc, vec![val as u16], false),
                    )
                    .await;
                if r.is_ok() && !x.mqtt {
                    *direct = Some(val);
                }
                r.map(|()| false).map_err(|e| SeqError::msg(e.message))
            };
            match r {
                Ok(skipped) => {
                    if skipped {
                        results.insert("dontFeedExcessAcPv".into(), json!({"ok": true, "value": n(val), "skipped": "no_own_block"}));
                    } else {
                        results.insert("dontFeedExcessAcPv".into(), json!({"ok": true, "value": n(val)}));
                        self.info(
                            "dv_victron_write",
                            json!({"register": "dontFeedExcessAcPv", "address": pc.get("address"), "value": n(val), "feedIn": feed_in}),
                        );
                    }
                    Self::dv_lock_refused_clear(st, "dontFeedExcessAcPv");
                }
                Err(e) => {
                    let mut r = json!({"ok": false, "error": e.message});
                    if e.steps_written > 0 {
                        r["stepsWritten"] = json!(e.steps_written);
                    }
                    results.insert("dontFeedExcessAcPv".into(), r);
                    if seq.is_some() {
                        self.dv_lock_refused_note(st, "dontFeedExcessAcPv", feed_in, &e);
                    }
                    *all_ok = false;
                    self.info("dv_victron_write_error", json!({"register": "dontFeedExcessAcPv", "error": e.message}));
                }
            }
        }
    }

    /// Ergebnis des Laufs (`dvControl`) festhalten und je nach Erfolg die Merker für Neustart, Teil-Sperre und Not-Halt
    /// setzen.
    fn dv_record_result(&self, st: &mut KernState, feed_in: bool, reason: Option<&str>, results: &Map<String, Value>, all_ok: bool) {
        let mut dvc = json!({"feedIn": feed_in});
        for (k, v) in results {
            dvc[k] = v.clone();
        }
        dvc["at"] = json!(self.ctx.clock.now_ms());
        st.set_ctrl("dvControl", dvc);
        if all_ok {
            st.dv_unconfirmed = None;
            st.set_ctrl("_lastDvFeedIn", json!(feed_in));
            st.set_ctrl("_dvPartialBlock", json!(false));
            st.set_ctrl("_dvBlockReason", if feed_in { Value::Null } else { reason.map_or(Value::Null, |r| json!(r)) });
            if st.paused() {
                let mb = !feed_in && reason.is_some_and(|r| not_halt::allows_dv_reason(r, &self.policy));
                crate::regeltakt::not_halt_dv_state(&mut st.ctrl).insert("mandatoryBlock".into(), json!(mb));
            }
        } else if !feed_in
            && results.values().any(|r| (is_true(r.get("ok")) && r.get("skipped").is_none()) || get_num(r.get("stepsWritten")) > 0.0)
        {
            st.set_ctrl("_dvPartialBlock", json!(true));
        }
    }

    /// Direkt geschriebene Flaggen als letzten Write vormerken und die Rücklese-Prüfung planen (nur bei eingeschalteter
    /// Prüfung).
    fn dv_record_direct_writes(
        &self,
        st: &mut KernState,
        cfg: &Value,
        dc: &Value,
        reason: Option<&str>,
        results: &Map<String, Value>,
        direct_vals: [(&str, Option<f64>); 2],
    ) {
        if dvhub_control::schedule_eval::resolve_control_write_verify(cfg).enabled {
            let now = self.ctx.clock.now_ms();
            for (target, val) in direct_vals {
                let Some(val) = val else { continue };
                let ok = results.get(target).is_some_and(|r| is_true(r.get("ok")) && r.get("skipped").is_none());
                if !ok {
                    continue;
                }
                let conf = dc.get(target).cloned().unwrap_or(json!({}));
                let fc = get_num(conf.get("fc"));
                obj(&mut st.schedule, "lastWrite").insert(
                    target.into(),
                    json!({"value": n(val), "raw": n(val), "words": [n(val)], "scaled": n(val),
                        "source": reason.unwrap_or("dv_control"), "writeType": "dv_control",
                        "fc": if fc != 0.0 && fc.is_finite() { n(fc) } else { json!(6) }, "address": conf.get("address"), "at": now}),
                );
                st.last_write_mono.insert(target.into(), self.ctx.clock.mono());
                self.maybe_schedule_write_verify(st, target, &conf, cfg, false);
            }
        }
    }

    // ------------------------------------------------------------------------------------------------------------
    // applyDvFeedInLimit
    // ------------------------------------------------------------------------------------------------------------

    /// Muss der Einspeise-Zustand nicht geschrieben werden? Node `dvFeedInUnchanged(feedIn)`, aber ein Write, dessen
    /// Rücklesung abwich, zählt nicht als geschrieben (P02-39). Im Not-Halt wird nicht nachgeschrieben (H-8).
    pub(crate) fn dv_write_unneeded(&self, st: &KernState, feed_in: bool, explicit: bool) -> bool {
        let rewrite = !st.paused() && st.dv_unconfirmed.is_some_and(|t| explicit || self.ctx.clock.mono() >= t);
        crate::regeltakt::dv_ctrl(&st.ctrl).feed_in_unchanged(feed_in) && !rewrite
    }

    /// Die Rücklesung eines DV-Punkts wich `mismatches`-mal in Folge ab: erneut schreiben, ab [`VERIFY_FAIL_ESCALATE`]
    /// erst nach der bestehenden Wartezeit (Sperre wie eine abgelehnte, Freigabe wie eine gescheiterte).
    ///
    /// [`VERIFY_FAIL_ESCALATE`]: crate::write_verify::VERIFY_FAIL_ESCALATE
    pub(crate) fn dv_note_unconfirmed(&self, st: &mut KernState, mismatches: f64) {
        let wait = if mismatches < crate::write_verify::VERIFY_FAIL_ESCALATE {
            0.0
        } else if st.ctrl.get("_lastDvFeedIn") == Some(&Value::Bool(false)) {
            DV_LOCK_REFUSED_MS
        } else {
            DV_RELEASE_BACKOFF_MS
        };
        st.dv_unconfirmed = Some(self.ctx.clock.mono() + std::time::Duration::from_millis(wait as u64));
    }

    /// Node `applyDvFeedInLimit(limitW)`: feste Einspeisegrenze setzen (`Some`) oder zurückstellen (`None`).
    pub async fn apply_dv_feed_in_limit(&self, limit_w: Option<f64>) -> Result<(), SeqError> {
        self.apply_dv_feed_in_limit_if(limit_w, std::sync::Arc::new(|| true)).await
    }

    /// Auftrag des Begrenzers: hat der Not-Halt ihn überholt, während er auf die Kern-Sperre wartete, geht nichts raus
    /// (die Lauf-Zulassung `feed_in_limit_arbiter` ließe ihn sonst auch im Not-Halt durch).
    pub async fn apply_dv_feed_in_limit_if(
        &self,
        limit_w: Option<f64>,
        still_valid: dvhub_core::ports::StillValid,
    ) -> Result<(), SeqError> {
        let mut st = self.st.lock().await;
        if !still_valid() {
            return Err(SeqError::msg("Auftrag vom Not-Halt überholt — nicht gesendet"));
        }
        let cfg = self.ctx.config.effective_resolved();
        let r = self.apply_dv_feed_in_limit_locked(&mut st, &cfg, limit_w).await;
        self.publish(&st);
        r
    }

    /// Wie [`Self::apply_dv_feed_in_limit`] unter bereits gehaltener Kern-Sperre – für die Rücknahme der festen Grenze
    /// innerhalb des Not-Halt-Ablaufs (Node: der Schiedsrichter ruft `applyDvFeedInLimit` in `setEmergencyStop`,
    /// `_notHaltNeutralizing` gesetzt → `haltNeutralize`). Der Schiedsrichter selbst gehört `dvhub-watch`.
    pub async fn apply_dv_feed_in_limit_locked(&self, st: &mut KernState, cfg: &Value, limit_w: Option<f64>) -> Result<(), SeqError> {
        let steps = match limit_w {
            None => vec![json!({"point": "dvFeedInLimitW", "restore": true})],
            Some(w) => vec![json!({"point": "dvFeedInLimitW", "value": n(dvhub_types::js::math_round(w).max(0.0)), "saveBefore": true})],
        };
        let halt_pass = st.paused() && is_true(st.ctrl.get("_notHaltNeutralizing"));
        let action = if limit_w.is_some() {
            Action::ProtectiveLimit
        } else if halt_pass {
            Action::HaltNeutralize
        } else {
            Action::AutoRestore
        };
        // Lauf-Zulassung mit dem Begrenzer als Regel: auch ein Lauf im Not-Halt schreibt (Node `applyDvFeedInLimit`).
        let run = self.admit_inverter_run(st, Some("feed_in_limit_arbiter"));
        let gate = SeqGate { action, source: "feed_in_limit".into(), loop_: Loop::Event, run };
        let left_over = !st.paused() && self.releases().open(crate::halt_retry::FEED_IN_LIMIT).is_some();
        if let Some(w) = limit_w {
            self.releases().sending(crate::halt_retry::FEED_IN_LIMIT, Some(w));
        }
        let r = self.run_dv_control_sequence(st, cfg, &steps, SeqOpts::default(), &gate).await;
        if r.is_ok() {
            self.releases().confirmed(crate::halt_retry::FEED_IN_LIMIT, limit_w, self.ctx.clock.now_ms());
            if left_over {
                self.persist_control_state(st);
            }
            self.info(
                "dv_feedin_limit_write",
                json!({"limitW": limit_w.map_or(json!("restore"), |w| n(dvhub_types::js::math_round(w).max(0.0)))}),
            );
        }
        r
    }

    /// Node `writeConfigUnsafeReason(cfg, source, {haltRelease})` → `true` = gesperrt.
    pub(crate) fn write_config_unsafe(&self, st: &mut KernState, cfg: &Value, source: Option<&str>, halt_release: bool) -> bool {
        let Some(ws) = cfg.get("writeSafety").filter(|w| w.get("ok") == Some(&Value::Bool(false))) else {
            if !st.ctrl_get("_writeUnsafeAlarm").is_none_or(Value::is_null) {
                st.set_ctrl("_writeUnsafeAlarm", Value::Null);
            }
            return false;
        };
        // C2: Freigabe im Not-Halt nur bei ungültigem Herstellerprofil (`c2AllowsRelease` = `profileInvalid`)
        let reason = ws.get("reason").and_then(Value::as_str).unwrap_or("config_invalid").to_owned();
        if halt_release && st.paused() && c2_allows_release(cfg) {
            return false;
        }
        if st.ctrl_get("_writeUnsafeAlarm").and_then(Value::as_str) != Some(reason.as_str()) {
            st.set_ctrl("_writeUnsafeAlarm", json!(reason));
            self.log(
                "control_write_blocked_config_unsafe",
                json!({"reason": reason, "manufacturer": ws.get("manufacturer"), "source": source}),
                Severity::Error,
            );
        }
        true
    }
}

/// Node `c2AllowsRelease(cfg)`: Freigabestand `profileInvalid` (`writeSafety.reason === 'manufacturer_profile_error'`).
pub fn c2_allows_release(cfg: &Value) -> bool {
    cfg.get("writeSafety").is_some_and(|w| {
        w.get("ok") == Some(&Value::Bool(false)) && w.get("reason").and_then(Value::as_str) == Some("manufacturer_profile_error")
    })
}

#[cfg(test)]
mod release_tests {
    use super::{inverter_release_state, legacy_wire};
    use dvhub_gate::ReleaseState;
    use serde_json::json;

    /// Node `assertWireAddress`: Text mit `JSON.stringify(raw)` (`[1]`, nicht `[1.0]`); 70000 geht wie Node durch.
    #[test]
    fn draht_adresse_wie_assert_wire_address() {
        assert_eq!(
            legacy_wire(&json!({"address": [1.0]}), vec![1], false).err().as_deref(),
            Some("unsafe modbus write address blocked: [1]")
        );
        assert_eq!(legacy_wire(&json!({}), vec![1], false).err().as_deref(), Some("unsafe modbus write address blocked: undefined"));
        assert_eq!(legacy_wire(&json!({"address": 70000}), vec![1], false).map(|w| w.address), Ok(70000));
    }

    /// Node `inverterReleaseState(cfg)` (`services/gate/legacy.js:110`).
    #[test]
    fn freigabe_wie_node() {
        assert_eq!(inverter_release_state(&json!({})), ReleaseState::Open);
        assert_eq!(inverter_release_state(&json!({"writeSafety": {"ok": true}})), ReleaseState::Open);
        assert_eq!(inverter_release_state(&json!({"writeSafety": {"ok": "false"}})), ReleaseState::Open);
        assert_eq!(
            inverter_release_state(&json!({"writeSafety": {"ok": false, "reason": "manufacturer_profile_error"}})),
            ReleaseState::ProfileInvalid
        );
        assert_eq!(
            inverter_release_state(&json!({"writeSafety": {"ok": false, "reason": "config_invalid"}})),
            ReleaseState::SetupIncomplete
        );
        assert_eq!(inverter_release_state(&json!({"writeSafety": {"ok": false}})), ReleaseState::SetupIncomplete);
    }
}
