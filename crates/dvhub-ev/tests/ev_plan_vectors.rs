//! Abspieltest Node `ev-registration.js`, `ev-targets.js#resolveEvTargets`, `ev-watch.js#createEvWatch` @84694cce
//! gegen `dvhub_ev` (brauchen `ev_departure` und `effective_ev_max_charge_w`).

mod common;

use async_trait::async_trait;
use common::{VecSources, check, clock, finish, pure, result, undef};
use dvhub_ev::ev_registration::compute_ev_registration;
use dvhub_ev::ev_targets::{reset_memo, resolve_ev_targets};
use dvhub_ev::ev_watch::{EvWatch, EvWatchHost};
use dvhub_ev::sources::EvSources;
use dvhub_vectors::{Ext, Outcome};
use serde_json::{Value, json};
use std::sync::Mutex;

const REG: &str = "services.optimizer.ev-registration.jsonl";
const TGT: &str = "services.optimizer.ev-targets.jsonl";
const WATCH: &str = "services.optimizer.ev-watch.jsonl";

fn field<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !undef(x))
}

#[test]
fn compute_ev_registration_vektoren() {
    let vs = pure(REG, "computeEvRegistration");
    let mut fails = Vec::new();
    for v in &vs {
        let src = VecSources::new(&v.args[0], "0", &v.ext);
        let o = v.args.get(2).cloned().unwrap_or(json!({}));
        let now = field(&o, "nowMs").and_then(dvhub_vectors::as_f64).or_else(|| clock(&v.ext)).unwrap_or(0.0);
        let plugged = field(&o, "plugged").cloned();
        let got = compute_ev_registration(&src, &v.args[1], field(&o, "chargeStartSupported") == Some(&Value::Bool(true)), plugged, now);
        check(v, &got, result(v), &mut fails);
    }
    finish("computeEvRegistration", vs.len(), &fails);
}

#[test]
fn resolve_ev_targets_vektoren() {
    let vs = pure(TGT, "resolveEvTargets");
    let mut fails = Vec::new();
    for v in &vs {
        reset_memo();
        let src = VecSources::new(&v.args[0], "0", &v.ext);
        let o = v.args.get(2).cloned().unwrap_or(json!({}));
        let now = field(&o, "nowMs").and_then(dvhub_vectors::as_f64).or_else(|| clock(&v.ext)).unwrap_or(0.0);
        let decision = field(&o, "decision").filter(|d| !d.is_null()).cloned();
        let got = resolve_ev_targets(&src, &v.args[1], decision.as_ref(), field(&o, "valueSupported") == Some(&Value::Bool(true)), now);
        check(v, &got, result(v), &mut fails);
    }
    finish("resolveEvTargets", vs.len(), &fails);
}

/// Wirt für die Wache aus einer Sitzung: Lesen über [`VecSources`] (`ctx`), Schreib-/Log-Aufrufe werden mitgeschrieben
/// und gegen die Aufzeichnung (Etikett + Argumente in Reihenfolge) verglichen.
struct VecHost {
    src: VecSources,
    ctx: Value,
    calls: Mutex<Vec<(String, Vec<Value>)>>,
    answers: Vec<(String, Value)>,
}

impl VecHost {
    fn answer(&self, label: &str) -> Value {
        self.answers.iter().find(|(l, _)| l == label).map(|a| a.1.clone()).unwrap_or(Value::Null)
    }
    fn rec(&self, label: &str, args: Vec<Value>) {
        self.calls.lock().expect("lock").push((label.to_string(), args));
    }
}

#[async_trait]
impl EvWatchHost for VecHost {
    fn sources(&self) -> &dyn EvSources {
        &self.src
    }
    fn raw_cfg(&self) -> Option<Value> {
        self.ctx.get("getRawCfg").map(|_| self.answer("0.ctx.getRawCfg"))
    }
    async fn save_and_apply_config(&self, next: Value) -> Result<(), String> {
        self.rec("0.ctx.saveAndApplyConfig", vec![next]);
        Ok(())
    }
    async fn sync(&self) -> Value {
        self.rec("0.eosConfigSync.sync", vec![]);
        self.answer("0.eosConfigSync.sync")
    }
    async fn sync_ev(&self) -> Value {
        self.rec("0.eosConfigSync.syncEv", vec![]);
        self.answer("0.eosConfigSync.syncEv")
    }
    fn request_replan(&self, why: &str) {
        self.rec("0.requestReplan", vec![json!(why)]);
    }
    fn push_log(&self, event: &str, data: Value) {
        self.rec("0.pushLog", vec![json!(event), data]);
    }
}

#[tokio::test]
async fn ev_watch_sitzungen() {
    let vs = pure(WATCH, "createEvWatch");
    let mut fails = Vec::new();
    for v in &vs {
        let a = &v.args[0];
        let ticks = field(a, "stableTicks").and_then(dvhub_vectors::as_f64).unwrap_or(2.0) as u32;
        let mut w = EvWatch::new(ticks);
        for e in v.events.as_deref().unwrap_or(&[]) {
            assert_eq!(e.method, "tick");
            let now = e.args.first().and_then(dvhub_vectors::as_f64).or_else(|| clock(&e.ext)).unwrap_or(0.0);
            let mut answers = Vec::new();
            let mut want_calls = Vec::new();
            for x in &e.ext {
                if let Ext::Callback { label, args, outcome: Outcome::Returns(r), .. } = x {
                    answers.push((label.clone(), r.clone()));
                    if ["0.ctx.saveAndApplyConfig", "0.pushLog", "0.requestReplan", "0.eosConfigSync.sync", "0.eosConfigSync.syncEv"]
                        .contains(&label.as_str())
                    {
                        want_calls.push((label.clone(), args.clone()));
                    }
                }
            }
            let host =
                VecHost { src: VecSources::new(&a["ctx"], "0.ctx", &e.ext), ctx: a["ctx"].clone(), calls: Mutex::new(Vec::new()), answers };
            let got = w.tick(&host, now).await;
            if let Outcome::Returns(want) = &e.outcome {
                check(v, &got, want, &mut fails);
            }
            let calls = host.calls.into_inner().expect("lock");
            let got_calls = json!(calls.iter().map(|(l, a)| json!([l, a])).collect::<Vec<_>>());
            let want_calls = json!(want_calls.iter().map(|(l, a)| json!([l, a])).collect::<Vec<_>>());
            check(v, &got_calls, &want_calls, &mut fails);
        }
    }
    finish("createEvWatch", vs.len(), &fails);
}

/// Kulanz der Vorplanung (30 min nach Ankunft) – kein Hook-Vektor liegt im Fenster 20–30 min. Soll aus Node 84694cce
/// (`fixtures/registration-grace.mjs`, `ctx = {}`, 08.12.).
#[test]
fn vorplanung_kulanz_wie_node() {
    let d: Value = serde_json::from_str(include_str!("fixtures/registration-grace.json")).expect("fixture");
    let src = dvhub_ev::sources::StaticSources { cfg: d["cfg"].clone(), ..Default::default() };
    let arr = d["arr"].as_f64().expect("arr");
    for (m, want) in d["out"].as_object().expect("out") {
        let now = arr + m.parse::<f64>().expect("min") * 60_000.0;
        let got = compute_ev_registration(&src, &d["cfg"], false, Some(json!(false)), now);
        assert_eq!(&got, want, "{m} min nach Ankunft");
    }
}
