//! Rücklese-Prüfung nach einem Write (Node `maybeScheduleWriteVerify`/`runWriteVerify`, schedule-eval.js:1577ff).
//!
//! Nach einem echten (nicht Keepalive-)Write liest DVhub den Punkt nach `delayMs` zurück, höchstens alle
//! `minIntervalMs` je Ziel. Weicht der Wert ab, gilt der Write als unbestätigt: `lastWrite` fällt weg (der nächste Takt
//! schreibt erneut), nach [`VERIFY_FAIL_ESCALATE`] Abweichungen in Folge meldet DVhub `control_write_verify_failed`.
//! War der abweichende Write die Rücknahme eines Plan-Sollwerts und zeigt das Register noch den alten Wert, steht der
//! Plan-Sollwert wieder (Node `planReturnOf`).
//!
//! **Abweichung (P02-16 neu):** Node stellt je Ziel einen `setTimeout`; Rust merkt die Fälligkeit monoton
//! (`KernState::verify_due`) und prüft im 1-s-Takt ([`Kern::run_due_write_verifies`]) – höchstens 1 s später.
//! Gelesen wird ohne die Kern-Sperre (wie Node an `await`), danach gilt die Prüfung nur, wenn `lastWrite.at`
//! unverändert ist.

use crate::regeltakt::{Kern, KernState, get_num, is_true, n, obj, transport_is_mqtt};
use crate::register_io::{ReadReq, words_match};
use dvhub_control::schedule_eval as se;
use dvhub_core::Severity;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// Abweichungen in Folge bis zur Eskalation.
pub const VERIFY_FAIL_ESCALATE: f64 = 3.0;

/// Gemerkte Rücknahme eines Plan-Sollwerts (Node `planReturnOf`): `lastWrite.at` der Rücknahme, Herkunft, gehaltener
/// Plan-Sollwert (`active`), `lastWrite` davor.
#[derive(Debug, Clone)]
pub struct PlanReturn {
    pub at: Value,
    pub source: String,
    pub held: Value,
    pub last_write: Option<Value>,
}

fn verify_entry<'a>(st: &'a mut KernState, target: &str) -> &'a mut Map<String, Value> {
    let all = obj(&mut st.schedule, "_verify");
    let e = all.entry(target.to_owned()).or_insert_with(|| json!({"pending": false, "lastRunAt": 0, "mismatches": 0, "lastOkAt": null}));
    if !e.is_object() {
        *e = json!({"pending": false, "lastRunAt": 0, "mismatches": 0, "lastOkAt": null});
    }
    e.as_object_mut().expect("Objekt")
}

enum Probe {
    Mqtt { expected: f64 },
    Modbus { req: Box<ReadReq>, words: Vec<u16> },
}

impl Kern {
    /// Node `maybeScheduleWriteVerify(target, conf, cfg, {isKeepalive})`.
    pub(crate) fn maybe_schedule_write_verify(&self, st: &mut KernState, target: &str, conf: &Value, cfg: &Value, is_keepalive: bool) {
        let vc = se::resolve_control_write_verify(cfg);
        if !vc.enabled || is_keepalive {
            return;
        }
        if transport_is_mqtt(cfg) && !self.reader().supports_point_read() {
            return;
        }
        let now = self.ctx.clock.now_ms();
        let mono = self.ctx.clock.mono();
        let last_run_at = get_num(verify_entry(st, target).get("lastRunAt"));
        if st.verify_due.iter().any(|(k, _)| k == target) {
            return;
        }
        let since_run_ms = if last_run_at > 0.0 {
            st.verify_last_run.get(target).map_or(now as f64 - last_run_at, |m| mono.saturating_duration_since(*m).as_millis() as f64)
        } else {
            f64::INFINITY
        };
        let wait = vc.delay_ms.max(vc.min_interval_ms - since_run_ms).max(0.0);
        st.verify_due.push((target.to_owned(), (mono + Duration::from_millis(wait as u64), conf.clone())));
        verify_entry(st, target).insert("pending".into(), json!(true));
    }

    /// Fällige Rücklese-Prüfungen ausführen (1-s-Takt).
    pub async fn run_due_write_verifies(&self) {
        let due: Vec<(String, Value)> = {
            let mut st = self.st.lock().await;
            let mono = self.ctx.clock.mono();
            let now = self.ctx.clock.now_ms();
            // Wie Nodes `setTimeout`: die früher fällige zuerst, bei gleicher Fälligkeit in Anlege-Reihenfolge.
            let mut ready: Vec<(String, Due)> = Vec::new();
            st.verify_due.retain(|(k, d)| {
                if d.0 <= mono {
                    ready.push((k.clone(), d.clone()));
                    false
                } else {
                    true
                }
            });
            ready.sort_by_key(|(_, (at, _))| *at);
            let mut out = Vec::new();
            for (k, (_, conf)) in ready {
                let v = verify_entry(&mut st, &k);
                v.insert("pending".into(), json!(false));
                v.insert("lastRunAt".into(), json!(now));
                st.verify_last_run.insert(k.clone(), mono);
                out.push((k, conf));
            }
            out
        };
        for (target, conf) in due {
            self.run_write_verify(&target, &conf).await;
        }
    }

    /// Node `runWriteVerify(target, confAtWrite)`.
    async fn run_write_verify(&self, target: &str, conf_at_write: &Value) {
        let cfg = self.ctx.config.effective_resolved();
        let vc = se::resolve_control_write_verify(&cfg);
        let mqtt = transport_is_mqtt(&cfg);
        let (lw, probe) = {
            let st = self.st.lock().await;
            let Some(lw) = st.schedule.get("lastWrite").and_then(|l| l.get(target)).filter(|v| !v.is_null()).cloned() else { return };
            if st.schedule.get("_verify").and_then(|v| v.get(target)).is_none() {
                return;
            }
            let expected = get_num(lw.get("value"));
            let probe = if mqtt {
                Probe::Mqtt { expected }
            } else {
                let conf = cfg
                    .get("controlWrite")
                    .and_then(|c| c.get(target))
                    .filter(|c| !c.is_null())
                    .or_else(|| cfg.get("dvControl").and_then(|c| c.get(target)).filter(|c| !c.is_null()))
                    .unwrap_or(conf_at_write);
                let words: Vec<u16> = match lw.get("words").and_then(Value::as_array).filter(|w| !w.is_empty()) {
                    Some(w) => w.iter().map(|x| (get_num(Some(x)) as i64 & 0xffff) as u16).collect(),
                    // DV-Handbefehl: `lastWrite` trägt nur `value` (Node verglich dort mit 0 und meldete eine Abweichung).
                    None => vec![(get_num(lw.get("raw").or_else(|| lw.get("value"))) as i64 & 0xffff) as u16],
                };
                let fc = get_num(conf.get("verifyFc"));
                let req = ReadReq {
                    fc: if fc > 0.0 { fc as u8 } else { 3 },
                    host: conf.get("host").cloned().unwrap_or(Value::Null),
                    port: conf.get("port").cloned().unwrap_or(Value::Null),
                    unit_id: conf.get("unitId").cloned().unwrap_or(Value::Null),
                    address: get_num(conf.get("address")) as u16,
                    quantity: words.len() as u16,
                    timeout_ms: conf.get("timeoutMs").cloned().unwrap_or(Value::Null),
                };
                Probe::Modbus { req: Box::new(req), words }
            };
            (lw, probe)
        };
        let expected = get_num(lw.get("value"));
        let reader = self.reader();
        let (matched, actual): (bool, Value) = match &probe {
            Probe::Mqtt { expected: exp } => match reader.read_point_since(target, get_num(lw.get("at")) as i64).await {
                Ok(a) => (a.is_finite() && (a - exp).abs() <= vc.tolerance_abs, n(a)),
                Err(e) => return self.verify_error(target, expected, &e),
            },
            Probe::Modbus { req, words } => match reader.read((**req).clone()).await {
                Ok(regs) => (words_match(&regs, words), json!(regs.iter().take(words.len()).collect::<Vec<_>>())),
                Err(e) => return self.verify_error(target, expected, &e),
            },
        };
        let mut st = self.st.lock().await;
        let lw_now = st.schedule.get("lastWrite").and_then(|l| l.get(target)).filter(|v| !v.is_null()).cloned();
        if lw_now.as_ref().and_then(|l| l.get("at")) != lw.get("at") {
            return;
        }
        let now = self.ctx.clock.now_ms();
        let mismatches = get_num(verify_entry(&mut st, target).get("mismatches"));
        if matched {
            let v = verify_entry(&mut st, target);
            v.insert("mismatches".into(), json!(0));
            v.insert("lastOkAt".into(), json!(now));
            if mismatches > 0.0 {
                self.info("control_write_verify_recovered", json!({"target": target, "value": n(expected)}));
            } else if !is_true(v.get("okLogged")) {
                v.insert("okLogged".into(), json!(true));
                self.info(
                    "control_write_verified",
                    json!({"target": target, "value": n(expected), "transport": if mqtt { "mqtt" } else { "modbus" }}),
                );
            }
            self.publish(&st);
            return;
        }
        let mismatches = mismatches + 1.0;
        verify_entry(&mut st, target).insert("mismatches".into(), n(mismatches));
        let source = lw.get("source").cloned().unwrap_or(Value::Null);
        self.log(
            "control_write_unconfirmed",
            json!({"target": target, "expected": n(expected), "actual": actual, "source": source,
                "mismatches": n(mismatches), "retryVia": "next_assert"}),
            Severity::Warn,
        );
        let src = source.as_str().unwrap_or("");
        self.control_event(
            "control_write_unconfirmed",
            target,
            expected.is_finite().then_some(expected),
            src,
            "runtime",
            json!({"actual": actual, "mismatches": n(mismatches)}),
        );
        st.last_write_remove(target);
        if matches!(target, "feedExcessDcPv" | "dontFeedExcessAcPv") {
            self.dv_note_unconfirmed(&mut st, mismatches);
        }
        // Rücknahme eines Plan-Sollwerts nicht angekommen → Plan-Sollwert steht wieder
        let returned = st.plan_return_of.clone().filter(|r| Some(&r.at) == lw.get("at") && r.source == src);
        if let Some(r) = returned
            && let Some(old) = r.last_write.clone()
        {
            let still_old = if mqtt {
                (get_num(Some(&actual)) - get_num(old.get("value"))).abs() <= vc.tolerance_abs
            } else {
                let act: Vec<u16> = actual.as_array().map(|a| a.iter().map(|x| get_num(Some(x)) as u16).collect()).unwrap_or_default();
                old.get("words").and_then(Value::as_array).is_some_and(|w| {
                    let w: Vec<u16> = w.iter().map(|x| (get_num(Some(x)) as i64 & 0xffff) as u16).collect();
                    words_match(&act, &w)
                })
            };
            let active_src = st.schedule.get("active").and_then(|a| a.get(target)).and_then(|a| a.get("source")).cloned();
            if still_old && active_src.as_ref() == Some(&source) {
                self.note_plan_return_failed(&mut st, &r.held);
                obj(&mut st.schedule, "active").insert(target.into(), r.held.clone());
                obj(&mut st.schedule, "lastWrite").insert(target.into(), old);
                st.plan_return_of = None;
            }
        }
        if mismatches >= VERIFY_FAIL_ESCALATE {
            self.log(
                "control_write_verify_failed",
                json!({"target": target, "expected": n(expected), "actual": actual, "mismatches": n(mismatches)}),
                Severity::Error,
            );
            self.control_event(
                "control_write_verify_failed",
                target,
                expected.is_finite().then_some(expected),
                src,
                "runtime",
                json!({"actual": actual, "mismatches": n(mismatches)}),
            );
        }
        self.publish(&st);
    }

    fn verify_error(&self, target: &str, expected: f64, e: &str) {
        self.log("control_write_verify_error", json!({"target": target, "expected": n(expected), "error": e}), Severity::Warn);
    }

    /// Node `notePlanReturnFailed(held)`.
    pub(crate) fn note_plan_return_failed(&self, st: &mut KernState, held: &Value) {
        let v = get_num(held.get("value"));
        let fails = st.plan_return_fails.filter(|(x, ..)| *x == v).map_or(0, |(_, f, _)| f) + 1;
        st.plan_return_fails = Some((v, fails, self.ctx.clock.mono()));
    }
}

/// Monotone Zeitpunkte sind nicht serialisierbar; Typ-Alias für die Fälligkeit.
pub type Due = (Instant, Value);
