//! Abspieltest: Node `services/feed-in-limit-arbiter.js` (@8c0f34ea) gegen `dvhub_control::feed_in_arbiter`.
//!
//! Jeder Vektor ist eine Sitzung (`createFeedInLimitArbiter` → Methodenaufrufe). Die Schale hier spielt die Node-Kette
//! nach: Ereignisse beginnen in Zeitmarken-Reihenfolge; vor jeder Marke wird der laufende Write abgeschlossen, wenn
//! sein `applyLimit`-Promise vorher erledigt war (`settled`), und der nächste Auftrag begonnen. Rückrufe
//! (`isPaused`, `applyLimit`, `pushLog`) müssen in aufgezeichneter Reihenfolge und mit gleichen Argumenten kommen; jedes
//! Ereignis-Ergebnis (auch `$ref` auf ein anderes Ereignis und Ablehnungen) muss gleich sein. Die Gegenprobe
//! verfälscht je Sitzung eine `applyLimit`-Grenze bzw. ein Ergebnis und verlangt Rot.

mod common;

use common::{js_string, num, opt_num};
use dvhub_control::feed_in_arbiter::{EmergencyReply, FeedInLimitArbiter, JobId, JobOutcome, Log, Reply, Start};
use dvhub_vectors::{Event, Ext, Outcome, Vector, diff, load, same, tag};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const MODUL: &str = "services/feed-in-limit-arbiter.js";

fn sources_json(s: &[(String, f64)]) -> Value {
    Value::Object(s.iter().map(|(k, w)| (k.clone(), num(*w))).collect::<Map<_, _>>())
}

/// Node-Argumente von `pushLog(event, data[, level])`.
fn log_args(l: &Log) -> Vec<Value> {
    match l {
        Log::Applied { limit_w, sources, reapply, emergency_stop } => {
            let mut d = Map::new();
            d.insert("limitW".into(), opt_num(*limit_w));
            d.insert("sources".into(), sources_json(sources));
            if *reapply {
                d.insert("reapply".into(), json!(true));
            }
            if *emergency_stop {
                d.insert("reason".into(), json!("emergency_stop"));
            }
            vec![json!(l.event()), Value::Object(d)]
        }
        Log::BlockedNotHalt { source, limit_w, sources } => {
            vec![json!(l.event()), json!({"source": source, "limitW": opt_num(*limit_w), "sources": sources_json(sources)}), json!("warn")]
        }
    }
}

fn emergency_json(r: &EmergencyReply) -> Value {
    match r {
        EmergencyReply::Unchanged => json!({"ok": true, "skipped": "unchanged"}),
        EmergencyReply::Applied(w) => json!({"ok": true, "limitW": opt_num(*w)}),
        EmergencyReply::Failed(e) => json!({"ok": false, "error": e}),
    }
}

/// Erwarteter Ausgang in Node-Form: `Ok(Wert)` oder `Err(Fehlermeldung)`.
type Res = Result<Value, String>;

fn undefined() -> Value {
    json!({"$undefined": true})
}

/// Rückrufe eines Ereignisses in Reihenfolge (ohne Zustandsleser).
struct Feed<'a> {
    ext: &'a [Ext],
    pos: usize,
    name: String,
}

impl<'a> Feed<'a> {
    fn callback(&mut self, label: &str, args: &[Value]) -> Result<(&'a Outcome, Option<u64>), String> {
        while matches!(self.ext.get(self.pos), Some(Ext::Call { .. })) {
            self.pos += 1;
        }
        match self.ext.get(self.pos) {
            Some(Ext::Callback { label: l, args: a, outcome, settled, .. }) if l == label => {
                self.pos += 1;
                if a.len() != args.len() || !a.iter().zip(args).all(|(p, q)| same(p, q)) {
                    let d = a.iter().zip(args).find_map(|(p, q)| diff(q, p)).unwrap_or_else(|| "Anzahl".into());
                    return Err(format!("{}: Rückruf {label} mit anderen Argumenten ({d}; Rust {args:?}, Node {a:?})", self.name));
                }
                Ok((outcome, *settled))
            }
            other => Err(format!("{}: Rust ruft {label}({args:?}), aufgezeichnet {other:?}", self.name)),
        }
    }

    fn finish(&self) -> Result<(), String> {
        match self.ext[self.pos..].iter().find(|e| !matches!(e, Ext::Call { .. })) {
            None => Ok(()),
            Some(rest) => Err(format!("{}: aufgezeichnet, aber nicht abgerufen: {rest:?}", self.name)),
        }
    }
}

/// Was ein Ereignis zurückgibt (aufgelöst, sobald der zugehörige Auftrag fertig ist).
enum Reply2 {
    Now(Res),
    Job(JobId),
    Follows(Option<JobId>),
    Emergency(JobId),
}

struct Session<'a> {
    arb: FeedInLimitArbiter,
    feeds: Vec<Feed<'a>>,
    has_push_log: bool,
    has_is_paused: bool,
    owner: BTreeMap<JobId, usize>,
    done: BTreeMap<JobId, JobOutcome>,
    /// laufender Write: Auftrag, Zeitmarke der Erledigung (None = sofort), Ergebnis des Rückrufs.
    running: Option<(JobId, Option<u64>, Result<(), String>)>,
}

fn error_message(v: &Value) -> String {
    match tag(v) {
        Some(("$error", e)) => e.get("message").and_then(Value::as_str).unwrap_or_default().to_string(),
        _ => js_string(Some(v)),
    }
}

impl<'a> Session<'a> {
    fn logs(&mut self, ev: usize, logs: &[Log]) -> Result<(), String> {
        if !self.has_push_log {
            return Ok(());
        }
        for l in logs {
            self.feeds[ev].callback("0.pushLog", &log_args(l))?;
        }
        Ok(())
    }

    /// Writes abschließen, deren `applyLimit` vor `mark` erledigt war; dann den nächsten Auftrag beginnen.
    fn advance(&mut self, mark: u64) -> Result<(), String> {
        loop {
            if let Some((job, settled, _)) = &self.running {
                if settled.is_some_and(|s| s >= mark) {
                    return Ok(());
                }
                let (job, result) = (*job, self.running.take().map(|r| r.2).unwrap_or(Ok(())));
                let (outcome, logs) = self.arb.finish(job, result).ok_or("finish ohne laufenden Auftrag")?;
                self.logs(self.owner[&job], &logs)?;
                self.done.insert(job, outcome);
                continue;
            }
            match self.arb.start_next() {
                None => return Ok(()),
                Some(Start::Done { job, outcome }) => {
                    self.done.insert(job, outcome);
                }
                Some(Start::Write { job, limit_w }) => {
                    let ev = self.owner[&job];
                    let (out, settled) = self.feeds[ev].callback("0.applyLimit", &[opt_num(limit_w)])?;
                    let result = match out {
                        Outcome::Returns(v) => match v.get("$promise") {
                            Some(p) => match (p.get("resolved"), p.get("rejected")) {
                                (Some(_), None) => Ok(()),
                                (None, Some(e)) => Err(error_message(e)),
                                _ => return Err(format!("applyLimit: unerwartetes Promise {p}")),
                            },
                            None => Ok(()),
                        },
                        Outcome::Throws(e) => Err(error_message(e)),
                        Outcome::Pending => return Err("applyLimit unerledigt".into()),
                    };
                    // Ohne Zeitmarke (kein Promise) ist der Write mit dem nächsten Mikrotask fertig.
                    self.running = Some((job, settled, result));
                }
            }
        }
    }

    fn begin(&mut self, idx: usize, e: &Event) -> Result<Reply2, String> {
        let paused_ask = |feed: &mut Feed<'a>, has: bool| -> Result<bool, String> {
            if !has {
                return Ok(false);
            }
            let (o, _) = feed.callback("0.isPaused", &[])?;
            Ok(matches!(o, Outcome::Returns(Value::Bool(true))))
        };
        let a0 = e.args.first().map(common::plain).transpose()?.flatten();
        let a1 = e.args.get(1).map(common::plain).transpose()?.flatten();
        let has_paused = self.has_is_paused;
        let (call, err) = match e.method.as_str() {
            "set" => {
                let source = js_string(a0.as_ref());
                let limit = match &a1 {
                    None | Some(Value::Null) => None,
                    Some(x) => Some(dvhub_config::js::to_number(Some(x))),
                };
                let mut asked: Result<(), String> = Ok(());
                let feed = &mut self.feeds[idx];
                let call = self.arb.set(&source, limit, || match paused_ask(feed, has_paused) {
                    Ok(b) => b,
                    Err(x) => {
                        asked = Err(x);
                        false
                    }
                });
                (call, asked)
            }
            "reapply" => {
                let mut asked: Result<(), String> = Ok(());
                let feed = &mut self.feeds[idx];
                let call = self.arb.reapply(|| match paused_ask(feed, has_paused) {
                    Ok(b) => b,
                    Err(x) => {
                        asked = Err(x);
                        false
                    }
                });
                (call, asked)
            }
            "emergencyStop" => {
                let job = self.arb.emergency_stop();
                self.owner.insert(job, idx);
                return Ok(Reply2::Emergency(job));
            }
            "effective" => return Ok(Reply2::Now(Ok(opt_num(self.arb.effective())))),
            "sources" => return Ok(Reply2::Now(Ok(sources_json(self.arb.sources())))),
            m => return Err(format!("unbekannte Methode {m}")),
        };
        err?;
        self.logs(idx, &call.logs)?;
        Ok(match call.reply {
            Reply::Queued(job) => {
                self.owner.insert(job, idx);
                Reply2::Job(job)
            }
            Reply::Follows(j) => Reply2::Follows(j),
        })
    }

    fn resolve(&self, r: &Reply2) -> Result<Res, String> {
        let chain = |job: &JobId| -> Result<Res, String> {
            let o = self.done.get(job).ok_or_else(|| format!("Auftrag {job} nie fertig"))?;
            Ok(match o.chain() {
                Ok(None) => Ok(undefined()),
                Ok(Some(er)) => Ok(emergency_json(&er)),
                Err(e) => Err(e),
            })
        };
        match r {
            Reply2::Now(x) => Ok(x.clone()),
            Reply2::Job(j) => chain(j),
            Reply2::Follows(None) => Ok(Ok(undefined())),
            Reply2::Follows(Some(j)) => chain(j),
            Reply2::Emergency(j) => {
                let o = self.done.get(j).ok_or_else(|| format!("Not-Halt-Auftrag {j} nie fertig"))?;
                Ok(Ok(emergency_json(&o.emergency_reply())))
            }
        }
    }
}

/// Aufgezeichnetes Ergebnis eines Ereignisses, `$ref` aufgelöst.
fn recorded(events: &[Event], e: &Event) -> Result<Res, String> {
    let mut cur = e;
    for _ in 0..events.len() + 1 {
        let v = match &cur.outcome {
            Outcome::Returns(v) => v,
            Outcome::Throws(t) => return Ok(Err(error_message(t))),
            Outcome::Pending => return Err("unerledigt".into()),
        };
        match v.get("$ref").and_then(Value::as_u64) {
            Some(n) if v.as_object().is_some_and(|m| m.len() == 1) => {
                cur = events.iter().find(|x| x.i == n).ok_or_else(|| format!("$ref {n} unbekannt"))?;
            }
            _ => return Ok(Ok(v.clone())),
        }
    }
    Err("$ref-Kreis".into())
}

/// Eine Sitzung abspielen; Anzahl der verglichenen Ereignisse.
fn replay(v: &Vector) -> Result<usize, String> {
    // Abhängigkeiten der Fabrik: Rückrufe als `$cb`; fehlende nehmen die Node-Vorgaben (`pushLog`/`isPaused` still).
    let raw = v.args.first().cloned().unwrap_or(Value::Null);
    let has = |k: &str| raw.get(k).is_some_and(|x| tag(x).is_some_and(|(t, _)| t == "$cb"));
    if !has("applyLimit") {
        return Err(format!("Sitzung ohne applyLimit-Rückruf: {raw}"));
    }
    let events = v.events.as_ref().ok_or("keine Sitzung")?;
    let mut s = Session {
        arb: FeedInLimitArbiter::default(),
        feeds: events.iter().map(|e| Feed { ext: &e.ext, pos: 0, name: format!("Ereignis {} {}", e.i, e.method) }).collect(),
        has_push_log: has("pushLog"),
        has_is_paused: has("isPaused"),
        owner: BTreeMap::new(),
        done: BTreeMap::new(),
        running: None,
    };
    // Zeitmarken: Beginn und Ende je Ereignis (ohne Marken: Reihenfolge der Ereignisse).
    let mut marks: Vec<(u64, bool, usize)> = Vec::new();
    for (k, e) in events.iter().enumerate() {
        marks.push((e.start.unwrap_or(2 * k as u64 + 1), true, k));
        if let Some(end) = e.end {
            marks.push((end, false, k));
        }
    }
    marks.sort();
    let mut replies: Vec<Option<Reply2>> = events.iter().map(|_| None).collect();
    for (m, is_start, k) in marks {
        s.advance(m)?;
        if is_start {
            replies[k] = Some(s.begin(k, &events[k])?);
        }
    }
    s.advance(u64::MAX)?;
    for f in &s.feeds {
        f.finish()?;
    }
    for (k, e) in events.iter().enumerate() {
        let got = s.resolve(replies[k].as_ref().ok_or("Ereignis nie begonnen")?)?;
        let want = recorded(events, e)?;
        let ok = match (&got, &want) {
            (Ok(g), Ok(w)) => same(g, w),
            (Err(g), Err(w)) => g == w,
            _ => false,
        };
        if !ok {
            return Err(format!("Ereignis {} {}({:?}): Rust {got:?}, Node {want:?}", e.i, e.method, e.args));
        }
    }
    if s.arb.busy() {
        return Err("Warteschlange am Ende nicht leer".into());
    }
    Ok(events.len())
}

fn sessions() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(|v| v.function == "createFeedInLimitArbiter" && v.replayable()).collect()
}

#[test]
fn begrenzer_wie_node() {
    let mut fehler = Vec::new();
    let (mut n, mut ereignisse) = (0, 0);
    for v in sessions() {
        match replay(&v) {
            Ok(k) => {
                n += 1;
                ereignisse += k;
            }
            Err(e) => fehler.push(format!("Sitzung aus {}: {e}", v.src)),
        }
    }
    eprintln!("{MODUL}: {n} Sitzungen gleich ({ereignisse} Ereignisse)");
    assert!(fehler.is_empty(), "Rust weicht von Node ab:\n{}", fehler.join("\n"));
    assert!(n >= 15, "zu wenige Sitzungen ({n}) – Vektoren neu ziehen?");
}

/// Erste `applyLimit`-Grenze einer Sitzung verfälschen (+1 W) bzw. ein Ergebnis ändern.
fn falsify(v: &Vector) -> Vec<Vector> {
    let mut out = Vec::new();
    let evs = v.events.as_ref().expect("Sitzung");
    for (k, e) in evs.iter().enumerate() {
        for (x, ext) in e.ext.iter().enumerate() {
            if let Ext::Callback { label, args, .. } = ext
                && label == "0.applyLimit"
                && let Some(w) = args.first().and_then(Value::as_f64)
            {
                let mut f = v.clone();
                if let Some(Ext::Callback { args, .. }) = f.events.as_mut().and_then(|es| es[k].ext.get_mut(x)) {
                    args[0] = json!(w + 1.0);
                }
                out.push(f);
                return out_with_result(v, out);
            }
        }
    }
    out_with_result(v, out)
}

fn out_with_result(v: &Vector, mut out: Vec<Vector>) -> Vec<Vector> {
    let evs = v.events.as_ref().expect("Sitzung");
    if let Some(k) =
        evs.iter().position(|e| matches!(&e.outcome, Outcome::Returns(r) if r.is_number() || r.is_null() || r.get("ok").is_some()))
    {
        let mut f = v.clone();
        if let Some(e) = f.events.as_mut().map(|es| &mut es[k]) {
            e.outcome = Outcome::Returns(json!(424242));
        }
        out.push(f);
    }
    out
}

#[test]
fn gegenprobe_verfaelschte_sitzung_wird_rot() {
    let mut n = 0;
    for v in sessions() {
        replay(&v).unwrap_or_else(|e| panic!("Sitzung aus {}: unverfälscht schon rot: {e}", v.src));
        for f in falsify(&v) {
            assert!(replay(&f).is_err(), "Sitzung aus {}: verfälschter Vektor bliebe grün", v.src);
            n += 1;
        }
    }
    assert!(n >= 15, "zu wenige Gegenproben ({n})");
}
