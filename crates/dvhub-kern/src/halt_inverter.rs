//! Not-Halt: Vorgaben am Wechselrichter, deren Rücknahme den Zustand des Regeltakts braucht – PV-Abregelung (`feedExcessDcPv`,
//! `dontFeedExcessAcPv` samt Schrittfolgen), Nulleinspeise-Deckel, geregelte und feste Einspeisegrenze.
//!
//! Den ersten Versuch macht der Takt selbst (feste Grenze: der Not-Halt), wie Node. Neu gegenüber Node: was dabei scheitert, steht in
//! `release` und wird mit den anderen Geräten wiederholt (`halt_retry`). Alles läuft unter der Kern-Sperre, denn die Schrittfolgen
//! sichern und vergleichen Kundenwerte.

use crate::halt_retry::{Entry, FEED_IN_CAP, FEED_IN_LIMIT, PV_BLOCK, ZERO_FEED_IN};
use crate::regeltakt::{Kern, KernState, get_num, is_true, transport_is_mqtt};
use crate::register_io::{ReadReq, encode, words_match};
use dvhub_config::js::truthy;
use dvhub_core::ports::FeedInStop;
use serde_json::{Value, json};

const RELEASE: &str = "emergency_stop_release";

fn failed(e: impl Into<String>) -> Value {
    json!({"ok": false, "error": e.into()})
}

/// Steht am Gerät noch der Wert von DVhub?
enum Standing {
    Ours,
    Foreign,
    /// Nicht feststellbar; Wiederholen lohnt nur bei `true`.
    Unknown(String, bool),
}

/// Gesicherter Kundenwert eines Punkts (`dv_seq_saved.json`).
fn saved_value(st: &KernState, point: &str) -> Option<Value> {
    st.ctrl.get("_dvSeqSaved").and_then(|s| s.get(point)).filter(|v| !v.is_null()).cloned()
}

/// Ein Punkt am Gerät und die Werte, an denen man DVhub erkennt.
struct Point {
    name: String,
    conf: Value,
    ours: Vec<f64>,
    /// Vor dem Sperren gesicherter Kundenwert: steht er schon da, ist dieser Punkt zurückgenommen.
    saved: Option<f64>,
    /// Die Folge sichert hier; ohne Sicherung hat DVhub den Kundenwert schon zurückgestellt.
    restored: bool,
}

impl Kern {
    /// PV-Abregelung von DVhub steht (auch halb geschrieben). Gesicherte Werte des Nulleinspeise-Deckels zählen hier nicht.
    fn pv_block_standing(st: &KernState) -> bool {
        let mut c = crate::regeltakt::dv_ctrl(&st.ctrl);
        c.dv_seq_saved.retain(|k| !k.starts_with("zfi:"));
        c.own_block_standing()
    }

    /// Eigene Vorgaben im Zustand des Regeltakts mit ihrem Wert; im Not-Halt nimmt sie der nächste Takt zurück.
    pub(crate) fn standing_in_tick_state(st: &KernState) -> Vec<(&'static str, Option<f64>)> {
        let part = |k: &str, f: &str| st.ctrl.get(k).and_then(|z| z.get(f)).cloned().unwrap_or(Value::Null);
        let mut all = Vec::new();
        if Self::pv_block_standing(st) {
            all.push((PV_BLOCK, None));
        }
        if is_true(Some(&part("_zfi", "capActive"))) || crate::zero_feed_in::zfi_saved(st) {
            all.push((ZERO_FEED_IN, part("_zfi", "limitPct").as_f64()));
        }
        if is_true(Some(&part("_fic", "capActive"))) {
            all.push((FEED_IN_CAP, part("_fic", "limitPct").as_f64()));
        }
        all
    }

    /// Start: `dv_seq_saved.json` belegt eigene Vorgaben aus dem vorigen Lauf. Im gespeicherten Not-Halt nimmt der Takt nichts von
    /// selbst zurück, Stehendes wird angezeigt.
    pub(crate) fn adopt_after_restart(&self, st: &mut KernState) {
        let mut r = self.releases();
        if saved_value(st, "dvFeedInLimitW").is_some() {
            r.add_restored(FEED_IN_LIMIT);
        }
        if !st.paused() {
            return;
        }
        crate::regeltakt::not_halt_dv_state(&mut st.ctrl).insert("releaseTried".into(), json!(true));
        crate::zero_feed_in::mark_halt_restored(st);
        for (t, _) in Self::standing_in_tick_state(st) {
            r.add_restored(t);
        }
    }

    /// Ergebnis des Takts für die PV-Abregelung.
    pub(crate) fn note_pv_release(&self, st: &KernState) {
        let r = if Self::pv_block_standing(st) { Err(Self::pv_error(st)) } else { Ok(()) };
        self.tick_result(PV_BLOCK, r);
    }

    fn pv_error(st: &KernState) -> String {
        let c = st.ctrl.get("dvControl").cloned().unwrap_or(Value::Null);
        ["feedExcessDcPv", "dontFeedExcessAcPv"]
            .iter()
            .filter_map(|k| c.get(k).and_then(|r| r.get("error")).and_then(Value::as_str).map(str::to_string))
            .next()
            .unwrap_or_else(|| "Rücknahme derzeit nicht möglich".into())
    }

    /// Wiederholung einer Rücknahme aus dem Zustand des Regeltakts.
    pub(crate) async fn release_in_tick_state(&self, o: &Entry) -> Value {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        if !st.paused() {
            return json!({"ok": true, "skipped": true, "reason": "not_halted"});
        }
        let cfg = self.ctx.config.effective_resolved();
        if o.restored {
            match self.standing(st, &cfg, o).await {
                Standing::Ours => Self::readopt_fixed_block(st, &cfg, o),
                Standing::Foreign => return json!({"ok": true, "skipped": true, "reason": "foreign_setpoint"}),
                Standing::Unknown(e, retry) => return json!({"ok": false, "retry": retry, "error": e}),
            }
        }
        match o.target.as_str() {
            PV_BLOCK => {
                Self::end_release_backoff(st);
                self.apply_dv_victron_control(st, &cfg, true, false, Some(RELEASE)).await;
                // „Keine eigene Sperre“ widerspricht dem eben Gelesenen (nur ein Teil der Flaggen hat eine Sicherung).
                let skipped = |k: &str| st.ctrl.get("dvControl").and_then(|c| c.get(k)).is_some_and(|r| r.get("skipped").is_some());
                let done = !Self::pv_block_standing(st)
                    && st.ctrl.get("_lastDvFeedIn") == Some(&Value::Bool(true))
                    && !(o.restored && (skipped("feedExcessDcPv") || skipped("dontFeedExcessAcPv")));
                if done { json!({"ok": true, "value": 1}) } else { failed(Self::pv_error(st)) }
            }
            ZERO_FEED_IN => self.zfi_release_again(st).await.map_or_else(failed, |()| json!({"ok": true, "value": 0})),
            FEED_IN_CAP => self.fic_release_again(st).await.map_or_else(failed, |()| json!({"ok": true, "value": 0})),
            FEED_IN_LIMIT => {
                let stop = self.ctx.ports.feed_in_limit.get().emergency_stop_feed_in_limit();
                self.release_feed_in_limit(st, &cfg, stop, o.restored).await
            }
            _ => Value::Null,
        }
    }

    /// Feste Einspeisegrenze: der Schiedsrichter sagt, was im Not-Halt bleibt.
    pub(crate) async fn release_feed_in_limit(&self, st: &mut KernState, cfg: &Value, stop: FeedInStop, restored: bool) -> Value {
        let gh = self.ctx.ports.feed_in_limit.get();
        let halt = st.paused();
        let limit = match stop {
            FeedInStop::Write(limit) => limit,
            // Nach einem Neustart kennt der Schiedsrichter die frühere Grenze nicht mehr.
            _ if restored && gh.effective_limit_w().is_none() => None,
            FeedInStop::Skip(v) => return v,
            FeedInStop::Nothing => return Value::Null,
        };
        // Nur für diesen einen Lauf: ein Befehl der Direktvermarktung danach zählt nicht als Rücknahme.
        st.set_ctrl("_notHaltNeutralizing", json!(halt));
        let r = self.apply_dv_feed_in_limit_locked(st, cfg, limit).await.map_err(|e| e.message);
        st.set_ctrl("_notHaltNeutralizing", json!(false));
        let plain = r.clone().map_or_else(failed, |()| json!({"ok": true, "limitW": limit}));
        if r.is_ok() && limit.is_some() {
            // Die feste Grenze bleibt im Not-Halt.
            self.releases().keep_standing(FEED_IN_LIMIT);
        }
        gh.emergency_stop_feed_in_limit_done(r).unwrap_or(if restored { plain } else { Value::Null })
    }

    /// Sperre aus festen Werten (keine Sicherung), die laut Rücklesung noch steht: ohne diesen Merker übersprünge die Freigabe sie als
    /// „keine eigene Sperre“. Mit Sicherung stellt die Freigabe nur Gesichertes zurück und lässt schon Zurückgestelltes in Ruhe.
    fn readopt_fixed_block(st: &mut KernState, cfg: &Value, o: &Entry) {
        let release = [("feedExcessDcPv", "1"), ("dontFeedExcessAcPv", "0")];
        let has_saved = release.iter().any(|(flag, free)| {
            let pc = cfg.get("dvControl").and_then(|d| d.get(flag)).filter(|p| truthy(p.get("enabled")));
            let steps = pc.and_then(|p| p.get("sequence")).and_then(|s| s.get(free)).and_then(Value::as_array);
            steps.into_iter().flatten().any(|s| saved_value(st, s.get("point").and_then(Value::as_str).unwrap_or_default()).is_some())
        });
        if o.target == PV_BLOCK && !has_saved {
            st.set_ctrl("_lastDvFeedIn", json!(false));
        }
    }

    /// Nur nach einem Neustart: trägt das Gerät noch, was DVhub gesetzt hatte?
    async fn standing(&self, st: &KernState, cfg: &Value, o: &Entry) -> Standing {
        if transport_is_mqtt(cfg) {
            return Standing::Unknown("nach einem Neustart über MQTT nicht rücklesbar".into(), false);
        }
        let control = |p: &str| cfg.get("controlWrite").and_then(|c| c.get(p)).filter(|c| !c.is_null()).cloned();
        let saved = |p: &str| saved_value(st, p).map(|v| get_num(Some(&v)));
        let mut points: Vec<Point> = Vec::new();
        match o.target.as_str() {
            PV_BLOCK => {
                for (flag, blocked) in [("feedExcessDcPv", "0"), ("dontFeedExcessAcPv", "1")] {
                    let Some(pc) = cfg.get("dvControl").and_then(|d| d.get(flag)).filter(|p| truthy(p.get("enabled"))) else { continue };
                    match pc.get("sequence").and_then(|s| s.get(blocked)).and_then(Value::as_array) {
                        Some(steps) => {
                            for s in steps.iter().filter(|s| !is_true(s.get("restore")) && !is_true(s.get("optional"))) {
                                let p = s.get("point").and_then(Value::as_str).unwrap_or_default();
                                if let Some(conf) = control(p) {
                                    let (ours, saved) = (vec![get_num(s.get("value"))], saved(p));
                                    let restored = is_true(s.get("saveBefore")) && saved.is_none();
                                    points.push(Point { name: p.into(), conf, ours, saved, restored });
                                }
                            }
                        }
                        None => {
                            let ours = vec![if blocked == "1" { 1.0 } else { 0.0 }];
                            points.push(Point { name: flag.into(), conf: pc.clone(), ours, saved: None, restored: false });
                        }
                    }
                }
            }
            t => {
                let p = if t == FEED_IN_LIMIT { "dvFeedInLimitW" } else { "wMaxLimPct" };
                let saved = if t == FEED_IN_LIMIT { saved(p) } else { None };
                points.extend(control(p).map(|conf| Point { name: p.into(), conf, ours: o.values.clone(), saved, restored: false }));
            }
        }
        // Alle Punkte der Folge sichern, keiner hat mehr eine Sicherung: zurückgestellt ist alles, was DVhub angefasst hat.
        let (mut ours, mut foreign) = (0, 0);
        for p in points.iter().filter(|p| !p.restored) {
            match (self.shows(&p.name, &p.conf, &p.ours).await, p.saved) {
                (Err(e), _) => return Standing::Unknown(format!("{} nicht lesbar: {e}", p.name), true),
                (Ok(true), _) => ours += 1,
                (Ok(false), Some(v)) if self.shows(&p.name, &p.conf, &[v]).await == Ok(true) => {}
                (Ok(false), _) if p.ours.is_empty() => {
                    return Standing::Unknown("nach einem Neustart nicht feststellbar, ob die Vorgabe von DVhub stammt".into(), false);
                }
                (Ok(false), _) => foreign += 1,
            }
        }
        match (ours, foreign) {
            _ if points.is_empty() => {
                Standing::Unknown("nach einem Neustart nicht feststellbar, ob die Vorgabe von DVhub stammt".into(), false)
            }
            (0, _) => Standing::Foreign,
            (_, 0) => Standing::Ours,
            _ => Standing::Unknown("am Gerät steht nur noch ein Teil der Vorgabe, den Rest hat jemand anderes gestellt".into(), false),
        }
    }

    async fn shows(&self, point: &str, conf: &Value, values: &[f64]) -> Result<bool, String> {
        let words: Vec<Vec<u16>> = values.iter().filter_map(|v| encode(point, *v, conf).ok()).map(|e| e.1).collect();
        let quantity = match words.first() {
            Some(w) => w.len() as u16,
            None if values.is_empty() => return Ok(false),
            None => return Err("nicht kodierbar".into()),
        };
        let fc = get_num(conf.get("verifyFc"));
        let field = |k: &str| conf.get(k).cloned().unwrap_or(Value::Null);
        let req = ReadReq {
            fc: if fc > 0.0 { fc as u8 } else { 3 },
            host: field("host"),
            port: field("port"),
            unit_id: field("unitId"),
            address: get_num(conf.get("address")) as u16,
            quantity,
            timeout_ms: field("timeoutMs"),
        };
        let regs = self.reader().read(req).await?;
        Ok(words.iter().any(|w| words_match(&regs, w)))
    }

    /// Aufheben: was noch am Gerät steht, führt der normale Takt wieder als eigene Vorgabe und nimmt sie nach seinen Regeln zurück. Liefert
    /// das Ziel, das kein Takt übernimmt: eine feste Einspeisegrenze, die keine Quelle mehr verlangt ([`Self::release_left_limit`]).
    pub(crate) fn readopt_open(&self, st: &mut KernState, cfg: &Value) -> Option<&'static str> {
        for (target, key) in [(ZERO_FEED_IN, "_zfi"), (FEED_IN_CAP, "_fic")] {
            let pct = self.releases().open(target).map(|e| e.values.last().copied());
            if let Some(pct) = pct {
                let z = crate::regeltakt::obj(&mut st.ctrl, key);
                z.insert("capActive".into(), json!(true));
                z.insert("limitPct".into(), json!(pct));
            }
        }
        let pv = self.releases().open(PV_BLOCK).filter(|e| e.restored).cloned();
        if let Some(e) = pv {
            Self::readopt_fixed_block(st, cfg, &e);
        }
        let left = self.releases().open(FEED_IN_LIMIT).is_some() && self.ctx.ports.feed_in_limit.get().effective_limit_w().is_none();
        left.then_some(FEED_IN_LIMIT)
    }

    /// Nach dem Aufheben: die übrig gebliebene feste Einspeisegrenze einmal zurückstellen, wenn sie laut Gerät noch von DVhub stammt.
    /// Gelingt es nicht, bleibt sie angezeigt.
    pub(crate) async fn release_left_limit(&self) {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let entry = self.releases().open(FEED_IN_LIMIT).cloned();
        let Some(o) = entry.filter(|_| !st.paused() && !self.ctx.gate.is_halted()) else { return };
        let cfg = self.ctx.config.effective_resolved();
        match self.standing(st, &cfg, &o).await {
            Standing::Ours => {
                if let Err(e) = self.apply_dv_feed_in_limit_locked(st, &cfg, None).await {
                    self.log("feed_in_limit_release_failed", json!({"error": e.message}), dvhub_core::Severity::Error);
                }
            }
            Standing::Foreign => {
                self.releases().confirmed(FEED_IN_LIMIT, None, 0);
                self.persist_control_state(st);
            }
            Standing::Unknown(..) => {}
        }
        self.publish(st);
    }
}
