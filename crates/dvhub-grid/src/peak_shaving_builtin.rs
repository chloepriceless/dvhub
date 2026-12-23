//! Eingebaute Peak-Shaving-Funktion des Wechselrichters (P5, ungetestet am Gerät) – Dienst von Node
//! `services/peak-shaving/builtin.js` @84694cce `createBuiltinPeakShaving`: Ist-Werte vor DVhub sichern
//! (`peak_shaving_builtin_saved.json`), Grenze/Betriebsart/Reserve-SoC nur über das Tor schreiben (Gerät `ps-builtin`),
//! höchstens alle 15 min je Punkt, Grenze erst ab 500 W Unterschied; beim Ausschalten bzw. Gerätewechsel zurücknehmen.
//! Kodierung und Tor-Richtlinien: [`dvhub_control::peak_shaving::builtin`].
//!
//! Alles Äußere läuft über [`BiEnv`] (Uhren, Konfig, Lesen, Tor, Sicherungsdatei, Protokoll); Beleg:
//! `tests/ps_builtin_vectors.rs` gegen Node (`tools/ps-builtin-vectors.mjs`).

use dvhub_config::js::{prop, to_js_string, to_number, truthy};
pub use dvhub_control::peak_shaving::builtin::BUILTIN_GATE_DEVICE;
use dvhub_control::peak_shaving::builtin::{
    BUILTIN_LIMIT_STEP_W, BUILTIN_MIN_WRITE_INTERVAL_MS, decode_words, desired_mode, encode_limit, quantity,
};
use dvhub_control::peak_shaving::{Lever, builtin_spec_valid, resolve_peak_shaving};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

/// Was der Dienst von außen braucht (Node-Abhängigkeiten von `createBuiltinPeakShaving`).
#[async_trait::async_trait]
pub trait BiEnv: Send {
    /// `Date.now()`.
    fn now(&mut self) -> f64;
    /// `monoNow()`.
    fn mono(&mut self) -> f64;
    /// `getCfg() || {}`.
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// `state.ctrl?.discretionaryWritesPaused === true`.
    fn paused(&mut self) -> bool;
    /// `deviceWriteGate(cfg)`: Sperrgrund oder `None`.
    fn device_write_gate(&mut self, cfg: &Value) -> Option<String>;
    /// `targetW(cfg)` (Wert wie Node; `None` = `undefined`, das `Number()` zu `NaN` macht, `null` dagegen zu 0).
    fn target_w(&mut self, cfg: &Value) -> Option<Value>;
    /// `transport.mbRequest({fc, host, port, unitId, timeoutMs, address, quantity})`; `Err` = geworfene Meldung.
    async fn read(&mut self, cfg: &Value, fc: u8, address: u16, quantity: u16) -> Result<Value, String>;
    /// `gate.setRelease('ps-builtin', inverterReleaseState(cfg))`.
    fn sync_release(&mut self, cfg: &Value);
    /// `unwrapLegacyWrite(await gate.submit(op, {run}))`; `Err` = geworfene Meldung.
    async fn submit(&mut self, op: Value) -> Result<(), String>;
    /// Sicherungsdatei lesen (`None` = fehlt/unlesbar).
    fn state_load(&mut self) -> Option<String>;
    /// `atomicWriteControlState(statePath, saved)` bzw. `fs.rmSync(statePath, {force:true})`; `Err` = Meldung.
    fn state_save(&mut self, saved: Option<&Value>) -> Result<(), String>;
    /// Gibt es eine Sicherungsdatei (`statePath`)?
    fn has_state_path(&mut self) -> bool;
    fn log(&mut self, event: &str, data: Value, level: Option<&str>);
}

/// `{ limit, mode, reserve }`
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Pts {
    limit: Option<f64>,
    mode: Option<f64>,
    reserve: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct At {
    limit: f64,
    mode: f64,
    reserve: f64,
}

/// Zustand (Node-Closure).
#[derive(Debug)]
pub struct BuiltinPs {
    /// `{ limitRaw, modeRaw, at, identity, lastWriteWall }` (Ist-Werte vor DVhub), JSON wie Node.
    saved: Option<Map<String, Value>>,
    last: Pts,
    observed_limit: Option<f64>,
    last_at: At,
    log_key: Option<String>,
    run_seq: u64,
    /// `state.ctrl._peakShaving.builtin` (`Null` = nicht gesetzt bzw. aus).
    info: Value,
    /// Schlüssel `_peakShaving.builtin` angelegt (Node legt `_peakShaving` erst beim ersten echten Wert an).
    entry: bool,
}

/// Node `int(v)`: `Number.isInteger(Number(v)) ? Number(v) : null` (`null`/`''` → 0).
fn int(v: Option<&Value>) -> Value {
    let n = match v {
        None => f64::NAN,
        x => to_number(x),
    };
    if n.is_finite() && n.fract() == 0.0 { dvhub_config::js::num(n) } else { Value::Null }
}

fn num(x: f64) -> Value {
    dvhub_config::js::num(x)
}

/// `[cfg?.manufacturer || '', v.host || '', v.port ?? '', v.unitId ?? '', sp.limit?.address ?? '', sp.mode?.address ?? ''].join('|')`
pub fn identity_of(cfg: &Value) -> String {
    let c = Some(cfg);
    let sp = prop(c, "peakShavingBuiltin");
    let v = prop(c, "victron");
    let or_empty = |x: Option<&Value>| if truthy(x) { to_js_string(x) } else { String::new() };
    let nullish = |x: Option<&Value>| match x {
        None | Some(Value::Null) => String::new(),
        y => to_js_string(y),
    };
    [
        or_empty(prop(c, "manufacturer")),
        or_empty(prop(v, "host")),
        nullish(prop(v, "port")),
        nullish(prop(v, "unitId")),
        nullish(prop(prop(sp, "limit"), "address")),
        nullish(prop(prop(sp, "mode"), "address")),
    ]
    .join("|")
}

fn spec_scale(spec: Option<&Value>) -> f64 {
    let s = to_number(prop(spec, "scale"));
    if s > 0.0 { s } else { 1.0 }
}

/// Ergebnis von `ensure_snapshot`: weiter mit den gerade gelesenen Ist-Werten (limit, mode) oder Takt beendet.
enum Snapshot {
    Ready(Option<(Value, Value)>),
    Done,
}

impl BuiltinPs {
    /// Node: Sicherung beim Anlegen lesen, Schreibzeitpunkte aus der Wanduhr auf die monotone Uhr umrechnen.
    pub fn new(env: &mut dyn BiEnv) -> Self {
        let mut me = Self {
            saved: None,
            last: Pts::default(),
            observed_limit: None,
            last_at: At { limit: f64::NEG_INFINITY, mode: f64::NEG_INFINITY, reserve: f64::NEG_INFINITY },
            log_key: None,
            run_seq: 0,
            info: Value::Null,
            entry: false,
        };
        if env.has_state_path()
            && let Some(text) = env.state_load()
            && let Ok(Value::Object(s)) = serde_json::from_str::<Value>(&text)
        {
            let at = to_number(s.get("at"));
            let lww = s.get("lastWriteWall").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}));
            let mut m = Map::new();
            m.insert("limitRaw".into(), int(s.get("limitRaw")));
            m.insert("modeRaw".into(), int(s.get("modeRaw")));
            m.insert("at".into(), if at.is_nan() || at == 0.0 { Value::Null } else { num(at) });
            m.insert("identity".into(), s.get("identity").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null));
            m.insert("lastWriteWall".into(), lww.clone());
            for k in ["limit", "mode", "reserve"] {
                let w = to_number(prop(Some(&lww), k));
                if w > 0.0 {
                    let t = env.mono() - (env.now() - w).max(0.0);
                    match k {
                        "limit" => me.last_at.limit = t,
                        "mode" => me.last_at.mode = t,
                        _ => me.last_at.reserve = t,
                    }
                }
            }
            me.saved = Some(m);
        }
        me
    }

    /// `state.ctrl._peakShaving.builtin`
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Steht `state.ctrl._peakShaving.builtin` (auch als `null`)? Sonst bleibt der Schlüssel weg.
    pub fn has_entry(&self) -> bool {
        self.entry
    }

    /// Stehen im Gerät Werte von DVhub (die des Kunden sind gesichert)?
    pub fn holds_values(&self) -> bool {
        self.saved.is_some()
    }

    fn persist(&mut self, env: &mut dyn BiEnv) -> bool {
        if !env.has_state_path() {
            return true;
        }
        let saved = self.saved.clone().map(Value::Object);
        match env.state_save(saved.as_ref()) {
            Ok(()) => true,
            Err(e) => {
                env.log("peak_shaving_builtin_persist_error", json!({"error": e}), Some("warn"));
                false
            }
        }
    }

    fn note_write(&mut self, env: &mut dyn BiEnv, k: &str, t: f64) {
        match k {
            "limit" => self.last_at.limit = t,
            "mode" => self.last_at.mode = t,
            _ => self.last_at.reserve = t,
        }
        if let Some(s) = self.saved.as_mut() {
            let mut lww = s.get("lastWriteWall").and_then(Value::as_object).cloned().unwrap_or_default();
            lww.insert(k.into(), num(env.now()));
            s.insert("lastWriteWall".into(), Value::Object(lww));
            self.persist(env);
        }
    }

    fn log(&mut self, env: &mut dyn BiEnv, key: String, event: &str, data: Value, level: &str) {
        if self.log_key.as_deref() == Some(key.as_str()) {
            return;
        }
        self.log_key = Some(key);
        env.log(event, data, Some(level).filter(|l| *l != "info"));
    }

    /// Node `publish(info)`: `null` lässt einen nie gesetzten Zustand unberührt.
    fn publish(&mut self, info: Value) {
        if info.is_null() && !truthy(Some(&self.info)) {
            return;
        }
        self.info = info;
        self.entry = true;
    }

    async fn read(env: &mut dyn BiEnv, cfg: &Value, spec: &Value) -> Result<f64, String> {
        let ra = to_number(prop(Some(spec), "readAddress"));
        let address = if ra.is_finite() && ra.fract() == 0.0 { ra } else { to_number(prop(Some(spec), "address")) };
        let fc = if to_number(prop(Some(spec), "readFc")) == 4.0 { 4 } else { 3 };
        let regs = env.read(cfg, fc, address as i64 as u16, quantity(spec)).await?;
        let words: Option<Vec<f64>> = regs.as_array().map(|a| a.iter().map(|x| to_number(Some(x))).collect());
        match words.as_deref().filter(|w| !w.is_empty()).and_then(|w| decode_words(spec, w)) {
            Some(v) if v.is_finite() => Ok(v),
            _ => Err(format!("Register {}: keine gültige Antwort", to_js_string(prop(Some(spec), "address")))),
        }
    }

    async fn write(&mut self, env: &mut dyn BiEnv, cfg: &Value, point: &str, spec: &Value, raw: f64, restore: bool) -> Result<(), String> {
        env.sync_release(cfg);
        self.run_seq += 1;
        let words: Vec<f64> = if point == "psLimit" {
            encode_limit(spec, raw * spec_scale(Some(spec))).words
        } else {
            vec![f64::from((raw as i64 & 0xffff) as u16)]
        };
        let multi = words.len() > 1 || to_number(prop(Some(spec), "fc")) == 16.0;
        let v = prop(Some(cfg), "victron");
        let conn = |k: &str| prop(v, k).cloned();
        let mut args = Map::new();
        for k in ["host", "port", "unitId", "timeoutMs"] {
            if let Some(x) = conn(k) {
                args.insert(k.into(), x);
            }
        }
        args.insert("address".into(), num(to_number(prop(Some(spec), "address"))));
        if multi {
            args.insert("values".into(), Value::Array(words.iter().map(|w| num(*w)).collect()));
        } else {
            args.insert("value".into(), num(words[0]));
        }
        if let Some(t) = conn("timeoutMs") {
            args.insert("timeoutMs".into(), t);
        }
        let op = json!({
            "device": BUILTIN_GATE_DEVICE, "point": point, "value": num(raw),
            "source": if restore { "peak_shaving_builtin_restore" } else { "peak_shaving_builtin" },
            "kind": if restore { "restore" } else { "write" }, "action": if restore { "autoRestore" } else { "command" },
            "tick": {"loop": "eval", "seq": self.run_seq}, "step": 0,
            "fn": if multi { "mbWriteMultiple" } else { "mbWriteSingle" }, "args": Value::Object(args),
        });
        env.submit(op).await
    }

    async fn restore_saved(&mut self, env: &mut dyn BiEnv, cfg: &Value, spec: Option<&Value>) -> Result<(), String> {
        let saved = self.saved.clone().unwrap_or_default();
        let id = saved.get("identity").filter(|v| truthy(Some(v)));
        if let Some(id) = id
            && to_js_string(Some(id)) != identity_of(cfg)
        {
            env.log(
                "peak_shaving_builtin_restore_skipped",
                json!({"saved": id, "now": identity_of(cfg), "limitRaw": saved.get("limitRaw"), "modeRaw": saved.get("modeRaw"),
                    "text": "Peak Shaving: Rücknahme der eingebauten Funktion NICHT geschrieben — Gerät oder Profil hat sich geändert. Bitte am ursprünglichen Wechselrichter von Hand zurückstellen (Werte im Protokoll)."}),
                Some("warn"),
            );
            self.saved = None;
            self.last = Pts::default();
            self.persist(env);
            return Ok(());
        }
        let lim = saved.get("limitRaw").filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
        let mode = saved.get("modeRaw").filter(|v| !v.is_null()).map(|v| to_number(Some(v)));
        if let (Some(sl), Some(r)) = (prop(spec, "limit").filter(|v| truthy(Some(v))), lim) {
            self.write(env, cfg, "psLimit", &sl.clone(), r, true).await?;
        }
        if let (Some(sm), Some(r)) = (prop(spec, "mode").filter(|v| truthy(Some(v))), mode) {
            self.write(env, cfg, "psMode", &sm.clone(), r, true).await?;
        }
        env.log(
            "peak_shaving_builtin_restored",
            json!({"limitRaw": saved.get("limitRaw"), "modeRaw": saved.get("modeRaw"),
                "text": "Peak Shaving: eingebaute Funktion des Wechselrichters zurückgenommen (Wert vor DVhub)."}),
            None,
        );
        self.saved = None;
        self.last = Pts::default();
        self.observed_limit = None;
        self.persist(env);
        Ok(())
    }

    async fn tick_inner(&mut self, env: &mut dyn BiEnv) -> Result<(), String> {
        let cfg = env.cfg();
        let spec_v = prop(Some(&cfg), "peakShavingBuiltin").cloned();
        let spec = spec_v.as_ref();
        let r = resolve_peak_shaving(Some(&cfg));
        let want = r.active && r.lever == Lever::Builtin && builtin_spec_valid(spec);
        if !want && self.saved.is_none() {
            self.publish(Value::Null);
            self.log_key = None;
            return Ok(());
        }
        if env.paused() {
            self.publish(json!({"active": false, "reason": "emergency_stop", "status": "ungetestet"}));
            self.log(
                env,
                "halt".into(),
                "peak_shaving_builtin_paused",
                json!({"text": "Not-Halt: die eingebaute Peak-Shaving-Funktion wird nicht angefasst."}),
                "warn",
            );
            return Ok(());
        }
        if let Some(blocked) = env.device_write_gate(&cfg) {
            self.publish(json!({"active": false, "reason": blocked, "status": "ungetestet"}));
            self.log(env, format!("blocked|{blocked}"), "peak_shaving_builtin_blocked", json!({"reason": blocked}), "warn");
            return Ok(());
        }
        if !want {
            if self.saved.is_some() {
                self.restore_saved(env, &cfg, spec).await?;
            }
            self.publish(Value::Null);
            self.log_key = None;
            return Ok(());
        }
        let spec = spec.cloned().unwrap_or(Value::Null);
        let sl = prop(Some(&spec), "limit").filter(|v| truthy(Some(v))).cloned();
        let sm = prop(Some(&spec), "mode").filter(|v| truthy(Some(v))).cloned();
        let t = env.mono();
        let just_read = match self.ensure_snapshot(env, &cfg, &spec, sl.as_ref(), sm.as_ref()).await? {
            Snapshot::Ready(just_read) => just_read,
            Snapshot::Done => return Ok(()),
        };
        let target = match env.target_w(&cfg) {
            None => f64::NAN,
            Some(tv) => to_number(Some(&tv)),
        };
        let scale = spec_scale(sl.as_ref());
        let mut wrote: Vec<&str> = Vec::new();
        if let Some(l) = &sl
            && target.is_finite()
        {
            self.write_limit(env, &cfg, l, target, scale, t, &just_read, &mut wrote).await?;
        }
        if let Some(m) = &sm {
            self.write_mode(env, &cfg, m, t, &just_read, &mut wrote).await?;
        }
        self.write_reserve(env, &cfg, &spec, t, &mut wrote).await?;
        self.publish_active(sl.as_ref(), sm.is_some(), target, scale, &wrote);
        self.log_key = None;
        Ok(())
    }

    /// Beim ersten Durchlauf die Ist-Werte der eingebauten Funktion sichern (für die Rücknahme); hat sich Gerät oder
    /// Profil geändert, wird nichts zurückgeschrieben: Warnung ins Protokoll, Sicherung verwerfen. `Done` beendet den Takt.
    async fn ensure_snapshot(
        &mut self,
        env: &mut dyn BiEnv,
        cfg: &Value,
        spec: &Value,
        sl: Option<&Value>,
        sm: Option<&Value>,
    ) -> Result<Snapshot, String> {
        let mut just_read: Option<(Value, Value)> = None;
        if self.saved.is_none() {
            let mut s = Map::new();
            s.insert("limitRaw".into(), Value::Null);
            s.insert("modeRaw".into(), Value::Null);
            s.insert("at".into(), num(env.now()));
            s.insert("identity".into(), json!(identity_of(cfg)));
            s.insert("lastWriteWall".into(), json!({}));
            if let Some(l) = sl {
                s.insert("limitRaw".into(), num(Self::read(env, cfg, l).await?));
            }
            if let Some(m) = sm {
                s.insert("modeRaw".into(), num(Self::read(env, cfg, m).await?));
            }
            self.saved = Some(s.clone());
            if !self.persist(env) {
                self.saved = None;
                self.publish(json!({"active": false, "reason": "snapshot_not_saved", "status": "ungetestet"}));
                return Ok(Snapshot::Done);
            }
            just_read = Some((s["limitRaw"].clone(), s["modeRaw"].clone()));
            let mut log = s.clone();
            log.insert("text".into(), json!("Peak Shaving: Ist-Werte der eingebauten Funktion gesichert (für die Rücknahme)."));
            env.log("peak_shaving_builtin_saved", Value::Object(log), None);
        } else if let Some(id) = self.saved.as_ref().and_then(|s| s.get("identity")).filter(|v| truthy(Some(v)))
            && to_js_string(Some(id)) != identity_of(cfg)
        {
            self.restore_saved(env, cfg, Some(spec)).await?;
            return Ok(Snapshot::Done);
        }
        Ok(Snapshot::Ready(just_read))
    }

    /// Bezugsgrenze des Wechselrichters auf das Ziel setzen, wenn sie davon abweicht (Schrittweite und Mindestabstand
    /// der Writes beachtet). Liest vorher den Ist-Wert, solange der letzte Stand unbekannt ist.
    #[allow(clippy::too_many_arguments)]
    async fn write_limit(
        &mut self,
        env: &mut dyn BiEnv,
        cfg: &Value,
        l: &Value,
        target: f64,
        scale: f64,
        t: f64,
        just_read: &Option<(Value, Value)>,
        wrote: &mut Vec<&str>,
    ) -> Result<(), String> {
        let desired = encode_limit(l, target).raw;
        if self.last.limit.is_none() && Some(desired) != self.last.limit {
            let cur = match just_read {
                Some((lim, _)) => lim.as_f64(),
                None => Some(Self::read(env, cfg, l).await?),
            };
            self.observed_limit = cur;
            if cur == Some(desired) {
                self.last.limit = Some(desired);
            }
        }
        let changed_w = self.last.limit.map_or(f64::INFINITY, |ll| (desired - ll).abs() * scale);
        if Some(desired) != self.last.limit && changed_w >= BUILTIN_LIMIT_STEP_W && t - self.last_at.limit >= BUILTIN_MIN_WRITE_INTERVAL_MS
        {
            self.write(env, cfg, "psLimit", l, desired, false).await?;
            self.last.limit = Some(desired);
            self.note_write(env, "limit", t);
            wrote.push("limit");
            let kw = dvhub_types::js::to_fixed(target / 1000.0, 1).replace('.', ",");
            env.log(
                "peak_shaving_builtin_limit",
                json!({"address": prop(Some(l), "address"), "raw": num(desired), "targetW": num(target),
                    "text": format!("Peak Shaving: eingebaute Bezugsgrenze des Wechselrichters auf {kw} kW gesetzt (ungetestet).")}),
                None,
            );
        }
        Ok(())
    }

    /// Betriebsart des Wechselrichters auf „Peak Shaving“ stellen (liest vorher den Ist-Wert, solange er unbekannt ist).
    async fn write_mode(
        &mut self,
        env: &mut dyn BiEnv,
        cfg: &Value,
        m: &Value,
        t: f64,
        just_read: &Option<(Value, Value)>,
        wrote: &mut Vec<&str>,
    ) -> Result<(), String> {
        let saved_mode = self.saved.as_ref().and_then(|s| s.get("modeRaw")).and_then(Value::as_f64);
        let desired = desired_mode(m, saved_mode);
        if let Some(dm) = desired
            && self.last.mode.is_none()
        {
            let cur = match just_read {
                Some((_, md)) => md.as_f64(),
                None => Some(Self::read(env, cfg, m).await?),
            };
            if cur == Some(dm) {
                self.last.mode = Some(dm);
            }
        }
        if let Some(dm) = desired
            && Some(dm) != self.last.mode
            && t - self.last_at.mode >= BUILTIN_MIN_WRITE_INTERVAL_MS
        {
            self.write(env, cfg, "psMode", m, dm, false).await?;
            self.last.mode = Some(dm);
            self.note_write(env, "mode", t);
            wrote.push("mode");
            env.log(
                "peak_shaving_builtin_mode",
                json!({"address": prop(Some(m), "address"), "raw": num(dm),
                    "text": "Peak Shaving: Betriebsart des Wechselrichters auf „Peak Shaving“ gestellt (ungetestet)."}),
                None,
            );
        }
        Ok(())
    }

    /// Reserve-Ladestand des Wechselrichters aus den Einstellungen nachführen (nur gültige Werte 0–100).
    async fn write_reserve(&mut self, env: &mut dyn BiEnv, cfg: &Value, spec: &Value, t: f64, wrote: &mut Vec<&str>) -> Result<(), String> {
        let rs_v = prop(prop(prop(Some(cfg), "peakShaving"), "builtin"), "reserveSocPct");
        let reserve_pct = to_number(rs_v);
        let sr = prop(Some(spec), "reserveSoc").filter(|v| truthy(Some(v))).cloned();
        if let Some(srs) = &sr
            && !matches!(rs_v, None | Some(Value::Null))
            && rs_v != Some(&json!(""))
            && reserve_pct.is_finite()
            && (0.0..=100.0).contains(&reserve_pct)
        {
            let desired = math_round(reserve_pct / spec_scale(Some(srs)));
            if Some(desired) != self.last.reserve && t - self.last_at.reserve >= BUILTIN_MIN_WRITE_INTERVAL_MS {
                self.write(env, cfg, "psReserveSoc", srs, desired, false).await?;
                self.last.reserve = Some(desired);
                self.note_write(env, "reserve", t);
                wrote.push("reserveSoc");
            }
        }
        Ok(())
    }

    /// Anzeige-Zustand „aktiv“: angefragte und angezeigte Grenze, ob noch ein Write aussteht.
    fn publish_active(&mut self, sl: Option<&Value>, mode_wanted: bool, target: f64, scale: f64, wrote: &[&str]) {
        let mut info = json!({"active": true, "status": "ungetestet", "requestedW": if target.is_finite() { num(target) } else { Value::Null },
            "targetW": null, "pending": false, "wrote": wrote});
        let shown = self.last.limit.or(self.observed_limit);
        if let (Some(l), Some(sh)) = (sl, shown) {
            info["targetW"] = num(sh * scale);
            let want_raw = if target.is_finite() { encode_limit(l, target).raw } else { sh };
            let diff_w = (want_raw - sh).abs() * scale;
            let pending = want_raw != sh && (self.last.limit.is_none() || diff_w >= BUILTIN_LIMIT_STEP_W);
            info["pending"] = json!(pending);
            info["belowStep"] = json!(want_raw != sh && !pending);
        }
        info["modeSet"] = if mode_wanted { json!(self.last.mode.is_some()) } else { Value::Null };
        self.publish(info);
    }

    /// Ein Takt (Node `tick()`): Fehler → Zustand `error` und ein Protokolleintrag je Meldung.
    pub async fn tick(&mut self, env: &mut dyn BiEnv) {
        if let Err(e) = self.tick_inner(env).await {
            self.publish(json!({"active": false, "reason": "error", "error": e, "status": "ungetestet"}));
            self.log(env, format!("err|{e}"), "peak_shaving_builtin_error", json!({"error": e}), "warn");
        }
    }
}

// --- Umgebung im Prozess ---------------------------------------------------------------------------------------------

/// Sicherungsdatei (Node `PEAK_SHAVING_BUILTIN_PATH`).
pub const SAVED_FILE: &str = "peak_shaving_builtin_saved.json";

/// Richtlinien der drei Punkte mit der Verbindung der Anlage (Node `builtinGatePolicies()`; das Tor nimmt Host, Port
/// und Unit-ID aus der Richtlinie, Node aus den `args` der Senke).
fn policies(conn: &(String, Value, Value, Value)) -> std::collections::BTreeMap<String, dvhub_gate::PointPolicy> {
    use dvhub_gate::NeutralPolicy;
    let write: Option<dvhub_config::profile::WriteConf> = serde_json::from_value(json!({"enabled": true, "fc": 16, "address": 0,
        "host": conn.0, "port": conn.1, "unitId": conn.2, "timeoutMs": conn.3}))
    .ok();
    let mut m = std::collections::BTreeMap::new();
    for (point, unit, neutral) in [
        ("psLimit", Some("W"), NeutralPolicy::RestoreBefore { fallback: None }),
        ("psMode", None, NeutralPolicy::RestoreBefore { fallback: None }),
        ("psReserveSoc", Some("%"), NeutralPolicy::Never),
    ] {
        // Gleiche Form wie die zweite GX (`battery_grid`, Modbus, Senke = Gerät); Ressource, Einheit, Neutralwert eigen.
        let mut p = dvhub_gate::multi_gx_policy(write.clone());
        p.resource = "peakShavingBuiltin".into();
        p.unit = unit.map(str::to_string);
        p.neutral = neutral;
        m.insert(point.to_string(), p);
    }
    m
}

/// [`BiEnv`] im Prozess: Lesen über `register_read`, Schreiben durch das Tor (Gerät `ps-builtin`), Not-Halt und
/// Gerätesperre über den Kern-Zugang des Takts, Ziel vom Peak-Shaving-Dienst (`eosTargetW`).
pub struct CtxBiEnv<'a> {
    pub ctx: &'a dvhub_core::Ctx,
    pub ps: &'a crate::ps_dienst::PsRuntime,
    pub kern: &'a mut dyn dvhub_core::ports::KernTakt,
    pub base: std::time::Instant,
    pub cfg: &'a Value,
    /// Zuletzt am Tor angemeldete Verbindung.
    pub conn: &'a mut Option<(String, Value, Value, Value)>,
}

impl CtxBiEnv<'_> {
    fn path(&self) -> std::path::PathBuf {
        self.ctx.paths.data_dir.join(SAVED_FILE)
    }
}

#[async_trait::async_trait]
impl BiEnv for CtxBiEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.ctx.clock.mono().saturating_duration_since(self.base).as_secs_f64() * 1000.0
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn paused(&mut self) -> bool {
        self.kern.ctrl_get("discretionaryWritesPaused") == Some(Value::Bool(true))
    }
    fn device_write_gate(&mut self, cfg: &Value) -> Option<String> {
        self.kern.device_write_gate(cfg)
    }
    fn target_w(&mut self, cfg: &Value) -> Option<Value> {
        // `Number(null)` = 0 wie Node; erreicht wird das nur bei aktivem Peak Shaving.
        Some(self.ps.eos_target_w(self.ctx, cfg).map_or(Value::Null, num))
    }
    async fn read(&mut self, cfg: &Value, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        let v = prop(Some(cfg), "victron");
        let host = prop(v, "host").filter(|h| truthy(Some(h))).map(|h| to_js_string(Some(h)));
        let port = to_number(prop(v, "port"));
        let unit = to_number(prop(v, "unitId"));
        let tmo = to_number(prop(v, "timeoutMs"));
        let req = dvhub_core::ports::RegisterReadRequest {
            target: host.map(|h| dvhub_core::ports::RegisterTarget { host: h, port: if port.is_finite() { port as u16 } else { 502 } }),
            fc,
            address,
            quantity,
            unit_id: unit.is_finite().then_some(unit as u8),
            timeout_ms: (tmo.is_finite() && tmo > 0.0).then_some(tmo as u64),
        };
        self.ctx.ports.register_read.get().read(req).await.map(|w| json!(w)).map_err(|e| e.node_text())
    }
    fn sync_release(&mut self, cfg: &Value) {
        let ws = prop(Some(cfg), "writeSafety");
        let st = if prop(ws, "ok") != Some(&Value::Bool(false)) {
            dvhub_gate::ReleaseState::Open
        } else if prop(ws, "reason") == Some(&json!("manufacturer_profile_error")) {
            dvhub_gate::ReleaseState::ProfileInvalid
        } else {
            dvhub_gate::ReleaseState::SetupIncomplete
        };
        self.ctx.gate.set_release(BUILTIN_GATE_DEVICE, st);
    }
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        let a = &op["args"];
        let g = |k: &str| a.get(k).cloned().unwrap_or(Value::Null);
        let conn = (to_js_string(a.get("host")), g("port"), g("unitId"), g("timeoutMs"));
        if self.conn.as_ref() != Some(&conn) {
            self.ctx.gate.set_device_policies(BUILTIN_GATE_DEVICE, policies(&conn)).await.map_err(|e| format!("{e:?}"))?;
            *self.conn = Some(conn.clone());
        }
        let multi = op["fn"] == json!("mbWriteMultiple");
        let mut node = op.clone();
        if let Some(o) = node.as_object_mut() {
            o.remove("args");
            o.remove("fn");
            o.insert("lease".into(), Value::Null);
            o.insert("constraints".into(), json!({"set": {}, "caps": {}, "enforcedBy": []}));
            o.insert("validUntilMs".into(), Value::Null);
        }
        let gop = dvhub_gate::GateOp::from_json(&node)?;
        let words: Vec<u16> = if multi {
            a["values"].as_array().map(|v| v.iter().map(|w| to_number(Some(w)) as u16).collect()).unwrap_or_default()
        } else {
            vec![to_number(a.get("value")) as u16]
        };
        let unit = to_number(a.get("unitId"));
        let wire = dvhub_core::LegacyWire {
            func: if multi { dvhub_core::LegacyFn::WriteRegisters } else { dvhub_core::LegacyFn::WriteSingle },
            address: to_number(a.get("address")) as i64,
            words,
            unit: unit.is_finite().then_some(unit as u8),
            target: dvhub_core::LegacyTarget::from_json(a),
        };
        let run = self.ctx.gate.admit_legacy_run(BUILTIN_GATE_DEVICE, None);
        let r = self.ctx.gate.submit_legacy(gop, wire, Some(&run)).await;
        let outcome = serde_json::to_value(r.outcome).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        match outcome.as_str() {
            "ok" | "skipped_unchanged" => Ok(()),
            "blocked_readonly" => Err(dvhub_gate::legacy_read_only_message(if multi {
                dvhub_gate::LegacyFn::WriteRegisters
            } else {
                dvhub_gate::LegacyFn::WriteSingle
            })),
            "error" => Err(r.detail.unwrap_or_else(|| "Modbus-Fehler".into())),
            o => Err(format!(
                "Schreibtor: {o}{} {BUILTIN_GATE_DEVICE}/{}",
                r.detail.map_or(String::new(), |d| format!(" ({d})")),
                to_js_string(op.get("point"))
            )),
        }
    }
    fn state_load(&mut self) -> Option<String> {
        crate::text_of(&self.path()).ok()
    }
    fn state_save(&mut self, saved: Option<&Value>) -> Result<(), String> {
        let file = self.path();
        // Nur die erste Sicherung entscheidet, ob DVhub schreiben darf; später ändern sich darin nur Zeitstempel.
        if let Some(v) = saved
            && crate::text_of(&file).is_err()
        {
            return crate::secure_original(self.ctx, &file, v);
        }
        crate::store_later(self.ctx, &file, saved, "peak_shaving_builtin_persist_error");
        Ok(())
    }
    fn has_state_path(&mut self) -> bool {
        true
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        self.ctx.events.push(event, data, dvhub_core::events::severity_error_warn(level));
    }
}
