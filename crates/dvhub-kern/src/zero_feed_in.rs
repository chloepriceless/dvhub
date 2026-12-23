//! 5-s-Takt: Nulleinspeise-Deckel (`zeroFeedInTick`) und feste Einspeisegrenze als Regelschleife (`feedInCapTick`)
//! an SunSpec-Wechselrichtern (schedule-eval.js:3560–4150, services/feed-in-cap/index.js `capLoopStep` @84694cce).
//!
//! **Nulleinspeise-Deckel:** Während die PV-Sperre steht (`ctrl._lastDvFeedIn === false`) regelt DVhub die
//! Wirkleistungsgrenze `wMaxLimPct` so, dass das Haus leicht bezieht (`zeroFeedIn.targetGridImportW`), statt den
//! Wechselrichter ganz abzuschalten. Einstieg bei vollem Akku (SoC-Schwelle) oder Einspeisung über 3 Takte, Ausstieg
//! bei sinkendem SoC, aufgehobener Sperre oder (Export-Auslöser) dauerhaft 100 % ohne Einspeisung. Mit
//! `saveRestore` sichert DVhub die Kundengrenze (`zfi:*` in `dv_seq_saved.json`) und stellt sie zurück.
//!
//! **Feste Einspeisegrenze:** Liefert der Einspeisegrenzen-Dienst (`dvhub-watch`, Hook `feed_in_cap_limit_w`) eine Grenze,
//! regelt [`cap_loop_step`] `wMaxLimPct` so, dass die Einspeisung knapp darunter bleibt.

use crate::dv_flag::SubmitErr;
use crate::halt_retry::{FEED_IN_CAP, ZERO_FEED_IN};
use crate::regeltakt::{Kern, KernState, get_num, inverter_max_power_w, is_true, n, obj, transport_is_mqtt};
use crate::register_io::{ReadReq, decode, encode};
use dvhub_config::js::{to_js_string, to_number, truthy};
use dvhub_control::not_halt::{self, NotHaltClass};
use dvhub_control::schedule_eval as se;
use dvhub_core::Severity;
use dvhub_record::write::{Action, Kind, Loop};
use dvhub_types::js::round_fixed;
use serde_json::{Map, Value, json};

pub const ZFI_TICK_MS: u64 = 5000;
pub const ZFI_GAIN: f64 = 0.7;
pub const ZFI_EXPORT_ENTER_STREAK: f64 = 3.0;
pub const ZFI_READBACK_MS: f64 = 60_000.0;
pub const ZFI_ERRLOG_MS: f64 = 60_000.0;
pub const ZFI_EXPORT_CLEAR_TICKS: f64 = 6.0;
pub const ZFI_MIN_PCT: f64 = 1.0;
pub const ZFI_SAVED_PCT: &str = "zfi:wMaxLimPct";
pub const ZFI_SAVED_ENA: &str = "zfi:wMaxLimEna";
pub const ZFI_SAVED_OWNER: &str = "zfi:owner";
pub const ZFI_BELOW_MIN_RECHECK_MS: f64 = 15.0 * 60_000.0;
pub const ZFI_REASSERT_MS: f64 = 300_000.0;

/// JavaScript `Math.max`/`Math.min` (NaN steckt an).
fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
/// `Number(x) || 0`
use dvhub_config::js::to_number_or_zero as num_or0;

/// Node `capLoopStep(st, {exportW, importW, limitW, refW, pvW, meterFresh})`. `st` = `{capActive, limitPct, below}`.
pub fn cap_loop_step(
    st: &mut Map<String, Value>,
    export_w: Option<&Value>,
    import_w: Option<&Value>,
    limit_w: f64,
    ref_w: Option<&Value>,
    pv_w: Option<&Value>,
    meter_fresh: bool,
) -> Value {
    let r = to_number(ref_w);
    let refv = if r > 0.0 { r } else { 10_000.0 };
    let margin = jmax(100.0, 0.03 * limit_w);
    let target = jmax(0.0, limit_w - margin);
    let dead = jmax(50.0, 0.01 * limit_w);
    let clamp = |p: f64| jmin(100.0, jmax(1.0, p));
    let active = truthy(st.get("capActive"));
    if !meter_fresh {
        return if active { json!({"write": true, "limitPct": st.get("limitPct"), "ena": 1}) } else { json!({"write": false}) };
    }
    let exp = jmax(0.0, num_or0(export_w));
    if !active {
        if exp <= target {
            return json!({"write": false});
        }
        let pv = to_number(pv_w);
        let start_w = if pv.is_finite() && pv > 0.0 { pv - (exp - target) } else { refv - (exp - target) };
        let pct = clamp((100.0 * jmax(0.0, start_w)) / refv);
        st.insert("capActive".into(), json!(true));
        st.insert("limitPct".into(), n(pct));
        st.insert("below".into(), json!(0));
        return json!({"write": true, "enter": true, "limitPct": n(pct), "ena": 1});
    }
    let mut pct = to_number(st.get("limitPct"));
    let err = exp - jmax(0.0, num_or0(import_w)) - target;
    if err > 0.0 {
        pct = clamp(pct - (100.0 * err) / refv);
    } else if err < -dead {
        pct = clamp(pct + (100.0 * 0.3 * -err) / refv);
    }
    st.insert("limitPct".into(), n(pct));
    let below = if pct >= 100.0 && exp < target - 2.0 * dead { num_or0(st.get("below")) + 1.0 } else { 0.0 };
    st.insert("below".into(), n(below));
    if below >= 6.0 {
        st.insert("capActive".into(), json!(false));
        st.insert("limitPct".into(), Value::Null);
        st.insert("below".into(), json!(0));
        return json!({"write": true, "exit": true, "ena": 0});
    }
    json!({"write": true, "limitPct": n(pct), "ena": 1})
}

/// `${v?.host ?? ''}:${v?.port ?? ''}:${v?.unitId ?? ''}` (Node `endpointKeyOf`).
pub fn endpoint_key_of(v: Option<&Value>) -> String {
    let part = |k: &str| match v.and_then(|v| v.get(k)) {
        None | Some(Value::Null) => String::new(),
        Some(x) => to_js_string(Some(x)),
    };
    format!("{}:{}:{}", part("host"), part("port"), part("unitId"))
}

/// Vorgaben eines Takts nach den Vorpruefungen (`zfi_tick_inner`).
struct Zfi {
    cfg: dvhub_core::SharedConfig,
    zc: Value,
    pct: Value,
    ena_conf: Option<Value>,
    out_conf: Option<Value>,
    rvrt_conf: Option<Value>,
    sr: bool,
    has_ena: bool,
    sr_ena: Option<Value>,
    ena_on: f64,
    owner: String,
    blocked: bool,
    now: f64,
}

/// Messwerte und Schwellen eines Takts bei gesperrter Einspeisung.
struct Meas {
    bs: f64,
    threshold: f64,
    hysteresis: f64,
    target_import: f64,
    deadband: f64,
    revert_s: f64,
    ref_w: f64,
    soc_fresh: bool,
    soc: f64,
    meter_fresh: bool,
    import_w: f64,
    export_w: f64,
    load_w: f64,
    load_known: bool,
    upper: f64,
    soc_val: Value,
}

/// Ziel eines Deckel-Writes.
struct W<'a> {
    source: &'a str,
    /// Konfig-Stand des Takts (Ziel und Kodierung aller seiner Writes).
    cfg: &'a Value,
    /// Lauf-Zulassung des Takts (Node `w.run`).
    run: dvhub_core::LegacyRun,
}

fn ctrl_map<'a>(st: &'a mut KernState, key: &str) -> &'a mut Map<String, Value> {
    obj(&mut st.ctrl, key)
}

fn zfi_default() -> Value {
    json!({"capActive": false, "limitPct": null, "exportStreak": 0, "blockedStreak": 0, "lastReadbackAt": 0, "lastErrLogAt": 0})
}

fn zfi(st: &mut KernState) -> &mut Map<String, Value> {
    if st.ctrl.get("_zfi").is_none_or(|z| !z.is_object()) {
        st.set_ctrl("_zfi", zfi_default());
    }
    ctrl_map(st, "_zfi")
}

fn zget(st: &mut KernState, k: &str) -> Value {
    zfi(st).get(k).cloned().unwrap_or(Value::Null)
}

fn zset(st: &mut KernState, k: &str, v: Value) {
    zfi(st).insert(k.into(), v);
}

fn saved(st: &KernState) -> Map<String, Value> {
    st.ctrl.get("_dvSeqSaved").and_then(Value::as_object).cloned().unwrap_or_default()
}

pub(crate) fn zfi_saved(st: &KernState) -> bool {
    let s = saved(st);
    s.contains_key(ZFI_SAVED_PCT) || s.contains_key(ZFI_SAVED_ENA)
}

/// Start im gespeicherten Not-Halt: der Takt stellt den Kundenwert nicht von selbst wieder her.
pub(crate) fn mark_halt_restored(st: &mut KernState) {
    let at = st.ctrl.get("pausedAt").cloned().unwrap_or(Value::Null);
    zset(st, "haltRestoreAt", at);
}

fn drop_saved(st: &mut KernState) {
    let s = ctrl_map(st, "_dvSeqSaved");
    s.remove(ZFI_SAVED_PCT);
    s.remove(ZFI_SAVED_ENA);
    s.remove(ZFI_SAVED_OWNER);
}

fn conf_ok(c: Option<&Value>) -> bool {
    c.is_some_and(|c| truthy(c.get("enabled")) && c.get("address").is_some_and(|a| !a.is_null()))
}

const NO_WAY: &str = "Rücknahme derzeit nicht möglich (Konfiguration oder Gerät nicht bereit)";

impl Kern {
    /// Ein Deckel-Write über das Tor (Node `zfiWrite`): Wert vorher kodieren wie `toRawForWrite`.
    async fn zfi_write(
        &self,
        st: &mut KernState,
        w: &W<'_>,
        point: &str,
        pconf: Option<&Value>,
        value: f64,
        action: Action,
    ) -> Result<(), String> {
        let Some(pconf) = pconf else { return Err(format!("{point}: not configured")) };
        if action == Action::ProtectiveLimit {
            let pct = (point == "wMaxLimPct").then_some(value);
            self.releases().sending(if w.source == "feed_in_cap" { FEED_IN_CAP } else { ZERO_FEED_IN }, pct);
        }
        let (raw, ..) = encode(point, value, pconf)?;
        self.zfi_submit(st, w, point, pconf, raw, value, action).await
    }

    /// Node `zfiWriteRaw` → `submitInverter`: genau ein Rohwort, FC 16 nur, wenn der Punkt ihn verlangt.
    #[allow(clippy::too_many_arguments)]
    async fn zfi_submit(
        &self,
        st: &mut KernState,
        w: &W<'_>,
        point: &str,
        pconf: &Value,
        raw: u16,
        value: f64,
        action: Action,
    ) -> Result<(), String> {
        let kind = if action == Action::HaltNeutralize { Kind::Neutralize } else { Kind::Write };
        let multiple = dvhub_config::js::to_number(pconf.get("fc")) == 16.0;
        let wire = crate::dv_flag::legacy_wire(pconf, vec![raw], multiple);
        self.submit_inverter(st, w.cfg, point, value, w.source, kind, action, Loop::Zfi, &w.run, wire)
            .await
            .map_err(|e: SubmitErr| e.message)
    }

    /// Node `zfiWriteRaw`: gesicherter Rohwert → Wert (das Tor kodiert ihn wieder zum selben Rohwert).
    async fn zfi_write_raw(
        &self,
        st: &mut KernState,
        w: &W<'_>,
        point: &str,
        pconf: &Value,
        raw: f64,
        action: Action,
    ) -> Result<(), String> {
        let word = (raw as i64 & 0xffff) as u16;
        let value = decode(&[word], pconf).unwrap_or(raw);
        self.zfi_submit(st, w, point, pconf, word, value, action).await
    }

    fn zfi_owner_key(cfg: &Value, pct: &Value, ena: Option<&Value>) -> String {
        let v = json!([
            cfg.get("manufacturer").cloned().unwrap_or(Value::Null),
            endpoint_key_of(cfg.get("victron")),
            pct.get("address").cloned().unwrap_or(Value::Null),
            ena.and_then(|e| e.get("address")).cloned().unwrap_or(Value::Null)
        ]);
        dvhub_core::http::json_text(&v)
    }

    fn zfi_discard_foreign_save(&self, st: &mut KernState, owner: &str) -> bool {
        let s = saved(st);
        if !zfi_saved(st) || s.get(ZFI_SAVED_OWNER).and_then(Value::as_str) == Some(owner) {
            return false;
        }
        self.log(
            "zero_feedin_saved_discarded",
            json!({"savedFor": s.get(ZFI_SAVED_OWNER).cloned().unwrap_or(Value::Null), "now": owner,
                "pctRaw": s.get(ZFI_SAVED_PCT).cloned().unwrap_or(Value::Null),
                "text": "DVhub: Die gesicherte Leistungsgrenze gehört zu einem anderen Gerät oder Profil und wird nicht zurückgeschrieben. Bitte die Grenze am früheren Gerät prüfen."}),
            Severity::Warn,
        );
        drop_saved(st);
        self.persist_dv_seq_saved(st);
        zset(st, "capActive", json!(false));
        zset(st, "limitPct", Value::Null);
        zset(st, "trigger", Value::Null);
        true
    }

    async fn zfi_read_raw(&self, pconf: &Value) -> Result<f64, String> {
        let req = ReadReq {
            fc: 3,
            host: pconf.get("host").cloned().unwrap_or(Value::Null),
            port: pconf.get("port").cloned().unwrap_or(Value::Null),
            unit_id: pconf.get("unitId").cloned().unwrap_or(Value::Null),
            address: get_num(pconf.get("address")) as u16,
            quantity: 1,
            timeout_ms: pconf.get("timeoutMs").cloned().unwrap_or(Value::Null),
        };
        let regs = self.reader().read(req).await?;
        regs.first().map(|r| f64::from(*r)).ok_or_else(|| format!("Kundenwert an {} nicht lesbar", to_js_string(pconf.get("address"))))
    }

    async fn zfi_save_customer(
        &self,
        st: &mut KernState,
        pct: &Value,
        ena: Option<&Value>,
        zc: &Value,
        owner: &str,
    ) -> Result<bool, String> {
        if zfi_saved(st) {
            return Ok(true);
        }
        let pct_raw = if zc.get("releaseValue").is_some_and(|v| !v.is_null()) { None } else { Some(self.zfi_read_raw(pct).await?) };
        let ena_raw = match ena {
            Some(e) => Some(self.zfi_read_raw(e).await?),
            None => None,
        };
        {
            let s = ctrl_map(st, "_dvSeqSaved");
            s.insert(ZFI_SAVED_PCT.into(), pct_raw.map_or(Value::Null, n));
            if ena.is_some() {
                s.insert(ZFI_SAVED_ENA.into(), ena_raw.map_or(Value::Null, n));
            }
            s.insert(ZFI_SAVED_OWNER.into(), json!(owner));
        }
        if !self.secure_dv_seq_saved(st) {
            drop_saved(st);
            self.persist_dv_seq_saved(st);
            self.log("zero_feedin_save_failed", json!({"reason": "persist"}), Severity::Warn);
            return Ok(false);
        }
        self.info("zero_feedin_saved", json!({"pctRaw": pct_raw.map_or(Value::Null, n), "enaRaw": ena_raw.map_or(Value::Null, n)}));
        Ok(true)
    }

    fn zfi_saved_pct(st: &KernState, pct: &Value, ena: Option<&Value>, zc: &Value) -> Option<f64> {
        let s = saved(st);
        let raw = s.get(ZFI_SAVED_PCT).filter(|v| !v.is_null())?;
        let ena_on = zc.get("enaOnValue").filter(|v| !v.is_null()).map_or(1.0, |v| to_number(Some(v)));
        if ena.is_some() && s.get(ZFI_SAVED_ENA).is_some_and(|v| !v.is_null()) && to_number(s.get(ZFI_SAVED_ENA)) != ena_on {
            return None;
        }
        Some(decode(&[(to_number(Some(raw)) as i64 & 0xffff) as u16], pct).unwrap_or(f64::NAN))
    }

    /// Node `zfiUpperPct`.
    fn zfi_upper_pct(st: &KernState, pct: &Value, ena: Option<&Value>, zc: &Value) -> f64 {
        match Self::zfi_saved_pct(st, pct, ena, zc) {
            Some(p) if p.is_finite() && (ZFI_MIN_PCT..=100.0).contains(&p) => p,
            _ => 100.0,
        }
    }

    /// Node `zfiCustomerBelowMin`.
    fn zfi_customer_below_min(st: &KernState, pct: &Value, ena: Option<&Value>, zc: &Value) -> bool {
        Self::zfi_saved_pct(st, pct, ena, zc).is_some_and(|p| p.is_finite() && (0.0..ZFI_MIN_PCT).contains(&p))
    }

    /// Node `zfiRestoreCustomer`.
    async fn zfi_restore_customer(
        &self,
        st: &mut KernState,
        w: &W<'_>,
        pct: &Value,
        ena: Option<&Value>,
        zc: &Value,
        action: Action,
    ) -> Result<bool, String> {
        if !zfi_saved(st) {
            return Ok(false);
        }
        let s = saved(st);
        let pct_raw = match s.get(ZFI_SAVED_PCT).filter(|v| !v.is_null()) {
            Some(r) => to_number(Some(r)),
            None => {
                let rv = zc.get("releaseValue").filter(|v| !v.is_null()).map_or(100.0, |v| to_number(Some(v)));
                f64::from(encode("wMaxLimPct", rv, pct)?.0)
            }
        };
        self.zfi_write_raw(st, w, "wMaxLimPct", pct, pct_raw, action).await?;
        if let Some(e) = ena
            && let Some(er) = s.get(ZFI_SAVED_ENA).filter(|v| !v.is_null())
        {
            self.zfi_write_raw(st, w, "wMaxLimEna", e, to_number(Some(er)), action).await?;
        }
        drop_saved(st);
        self.persist_dv_seq_saved(st);
        self.info("zero_feedin_restored", json!({"pctRaw": n(pct_raw), "action": action_name(action)}));
        Ok(true)
    }

    /// Ein Takt des Nulleinspeise-Deckels (Node `zeroFeedInTick`).
    pub async fn zero_feed_in_tick(&self) {
        let mut st = self.st.lock().await;
        if let Err(e) = self.zfi_tick_inner(&mut st).await {
            let now = self.ctx.clock.now_ms() as f64;
            if now - get_num(zfi(&mut st).get("lastErrLogAt")) >= ZFI_ERRLOG_MS {
                zset(&mut st, "lastErrLogAt", n(now));
                self.log("zero_feedin_write_error", json!({"error": e}), Severity::Warn);
            }
        }
        self.publish(&st);
    }

    async fn zfi_tick_inner(&self, st: &mut KernState) -> Result<(), String> {
        let Some(z) = self.zfi_preconditions(st) else {
            self.tick_unreachable(st, ZERO_FEED_IN);
            return Ok(());
        };
        if self.zfi_halt_release(st, &z).await {
            return Ok(());
        }
        // Lauf-Zulassung direkt nach der Not-Halt-Prüfung: im Not-Halt läuft der Takt nur für eine weiterlaufende
        // Pflicht-Sperre – ihr Grund ist die Regel.
        let in_halt = st.paused().then(|| {
            st.ctrl.get("_dvBlockReason").filter(|v| truthy(Some(v))).map_or_else(|| "zero_feed_in".to_string(), |v| to_js_string(Some(v)))
        });
        let w = W { source: "zero_feed_in", cfg: &z.cfg, run: self.admit_inverter_run(st, in_halt.as_deref()) };
        if !z.blocked {
            return self.zfi_feed_in_restored(st, &z, &w).await;
        }
        let m = self.zfi_measure(st, &z);

        if !is_true(zfi(st).get("capActive")) {
            return self.zfi_cap_enter(st, &z, &m, &w).await;
        }

        // Deckel aktiv
        self.zfi_cap_active(st, &z, &m, &w).await
    }

    /// Vorpruefungen des Takts: Konfig, Freigaben, Kennung; `None` = nichts zu tun.
    fn zfi_preconditions(&self, st: &mut KernState) -> Option<Zfi> {
        st.inv_step = 0;
        let cfg = self.ctx.config.effective_resolved();
        let cw = |k: &str| cfg.get("controlWrite").and_then(|c| c.get(k)).filter(|c| !c.is_null()).cloned();
        let zc = cfg.get("dvControl").and_then(|d| d.get("zeroFeedIn")).cloned().unwrap_or(Value::Null);
        let (pct_conf, ena_conf, rvrt_conf, out_conf) = (cw("wMaxLimPct"), cw("wMaxLimEna"), cw("wMaxLimPctRvrtTms"), cw("outWRte"));
        let block_reason_allowed = |st: &KernState| {
            st.ctrl.get("_dvBlockReason").and_then(Value::as_str).is_some_and(|r| not_halt::allows_dv_reason(r, &self.policy))
        };
        let blocked = st.ctrl.get("_lastDvFeedIn") == Some(&Value::Bool(false));
        let halt_release = is_true(zfi(st).get("capActive")) && !(blocked && block_reason_allowed(st));
        if self.write_config_unsafe(st, &cfg, Some("zero_feed_in"), halt_release) {
            return None;
        }
        if !truthy(zc.get("enabled")) || transport_is_mqtt(&cfg) {
            return None;
        }
        let pct = pct_conf.filter(|p| truthy(p.get("enabled")) && p.get("address").is_some_and(|a| !a.is_null()))?;
        let sr = is_true(zc.get("saveRestore"));
        let has_ena = conf_ok(ena_conf.as_ref());
        if !sr && !has_ena {
            return None;
        }
        if is_true(cfg.get("identify").and_then(|i| i.get("requiredForWrites"))) {
            let v = self.victron();
            let ok = v.get("device").filter(|d| d.is_object()).is_some_and(|d| {
                d.get("endpointKey").and_then(Value::as_str) == Some(endpoint_key_of(cfg.get("victron")).as_str())
                    && d.get("identified") != Some(&Value::Bool(false))
                    && is_true(d.get("supported"))
            });
            if !ok {
                return None;
            }
        }
        let sr_ena = if sr && has_ena { ena_conf.clone() } else { None };
        let ena_on = if sr { zc.get("enaOnValue").filter(|v| !v.is_null()).map_or(1.0, |v| to_number(Some(v))) } else { 1.0 };
        let owner = if sr { Self::zfi_owner_key(&cfg, &pct, sr_ena.as_ref()) } else { String::new() };
        if sr {
            self.zfi_discard_foreign_save(st, &owner);
        }
        let now = self.ctx.clock.now_ms() as f64;
        Some(Zfi { cfg, zc, pct, ena_conf, out_conf, rvrt_conf, sr, has_ena, sr_ena, ena_on, owner, blocked, now })
    }

    /// Not-Halt: Deckel aus bzw. gesicherten Kundenwert zurueck.
    async fn zfi_release(&self, st: &mut KernState, z: &Zfi) -> Result<(), String> {
        let halt = W { source: "zero_feed_in", cfg: &z.cfg, run: self.admit_inverter_run(st, Some("emergency_stop_release")) };
        if z.sr {
            self.zfi_restore_customer(st, &halt, &z.pct, z.sr_ena.as_ref(), &z.zc, Action::HaltNeutralize).await.map(|_| ())
        } else {
            self.zfi_write(st, &halt, "wMaxLimEna", z.ena_conf.as_ref(), 0.0, Action::HaltNeutralize).await
        }
    }

    /// Wiederholung von [`Self::zfi_release`] (`halt_retry`).
    pub(crate) async fn zfi_release_again(&self, st: &mut KernState) -> Result<(), String> {
        let Some(z) = self.zfi_preconditions(st) else { return Err(NO_WAY.into()) };
        self.zfi_release(st, &z).await
    }

    /// Wiederholung der Rücknahme der geregelten Einspeisegrenze.
    pub(crate) async fn fic_release_again(&self, st: &mut KernState) -> Result<(), String> {
        st.inv_step = 0;
        let cfg = self.ctx.config.effective_resolved();
        self.fic_release(st, &cfg).await
    }

    async fn fic_release(&self, st: &mut KernState, cfg: &Value) -> Result<(), String> {
        let ena = cfg.get("controlWrite").and_then(|c| c.get("wMaxLimEna")).filter(|c| c.get("address").is_some_and(|a| !a.is_null()));
        if ena.is_none() {
            return Err(NO_WAY.into());
        }
        let halt = W { source: "feed_in_cap", cfg, run: self.admit_inverter_run(st, Some("emergency_stop_release")) };
        self.zfi_write(st, &halt, "wMaxLimEna", ena, 0.0, Action::HaltNeutralize).await
    }

    /// Der Takt kommt im Not-Halt nicht zur Rücknahme (Konfig, Kennung, Gerät): offen statt still stehen lassen.
    fn tick_unreachable(&self, st: &KernState, target: &str) {
        if st.paused() {
            self.tick_result(target, Err(NO_WAY.into()));
        }
    }

    /// Not-Halt: laufenden Deckel loesen und zuruecksetzen. `true` = Takt ist damit erledigt.
    async fn zfi_halt_release(&self, st: &mut KernState, z: &Zfi) -> bool {
        let sr = z.sr;
        let blocked = z.blocked;
        let block_reason_allowed = |st: &KernState| {
            st.ctrl.get("_dvBlockReason").and_then(Value::as_str).is_some_and(|r| not_halt::allows_dv_reason(r, &self.policy))
        };
        if st.paused() && !(blocked && block_reason_allowed(st)) {
            let paused_at = st.ctrl.get("pausedAt").cloned().unwrap_or(Value::Null);
            let cap_active = is_true(zfi(st).get("capActive"));
            let sr_orphan = sr && !cap_active && zfi_saved(st) && zget(st, "haltRestoreAt") != paused_at;
            if cap_active || sr_orphan {
                for (k, v) in
                    [("capActive", json!(false)), ("limitPct", Value::Null), ("exportStreak", json!(0)), ("blockedStreak", json!(0))]
                {
                    zset(st, k, v);
                }
                zset(st, "haltRestoreAt", paused_at);
                let r = self.zfi_release(st, z).await;
                if let Err(e) = &r {
                    self.log("zero_feedin_error", json!({"error": e, "phase": "nothalt_release"}), Severity::Warn);
                }
                self.tick_result(ZERO_FEED_IN, r);
                self.info("zero_feedin_cap_exit", json!({"reason": "emergency_stop"}));
            }
            return true;
        }
        false
    }

    /// Einspeisung nicht gesperrt: Deckel zuruecknehmen oder gespeicherten Kundenwert wiederherstellen.
    async fn zfi_feed_in_restored(&self, st: &mut KernState, z: &Zfi, w: &W<'_>) -> Result<(), String> {
        let sr = z.sr;
        let zc = &z.zc;
        let pct = &z.pct;
        let ena_conf = &z.ena_conf;
        let sr_ena = &z.sr_ena;
        zset(st, "exportStreak", json!(0));
        zset(st, "blockedStreak", json!(0));
        let cap_active = is_true(zfi(st).get("capActive"));
        if sr && !cap_active && zfi_saved(st) {
            self.zfi_restore_customer(st, w, pct, sr_ena.as_ref(), zc, Action::AutoRestore).await?;
            self.info("zero_feedin_cap_off", json!({"reason": "restored_after_restart"}));
            return Ok(());
        }
        if cap_active {
            if sr {
                self.zfi_restore_customer(st, w, pct, sr_ena.as_ref(), zc, Action::AutoRestore).await?;
            } else {
                self.zfi_write(st, w, "wMaxLimEna", ena_conf.as_ref(), 0.0, Action::AutoRestore).await?;
            }
            for (k, v) in [
                ("capActive", json!(false)),
                ("limitPct", Value::Null),
                ("trigger", Value::Null),
                ("clearStreak", json!(0)),
                ("entrySoc", Value::Null),
            ] {
                zset(st, k, v);
            }
            self.info("zero_feedin_cap_off", json!({"reason": "feedin_restored"}));
            self.control_event("zero_feedin_cap_off", "wMaxLimPct", None, "feedin_restored", "runtime", json!({}));
        }
        Ok(())
    }

    /// Messwerte und Schwellen des Takts (Zaehler, Victron, Nutzerwerte).
    fn zfi_measure(&self, st: &mut KernState, z: &Zfi) -> Meas {
        let sr = z.sr;
        let now = z.now;
        let cfg = &z.cfg;
        let zc = &z.zc;
        let pct = &z.pct;
        let sr_ena = &z.sr_ena;
        let bs = get_num(zfi(st).get("blockedStreak")) + 1.0;
        zset(st, "blockedStreak", n(bs));
        let uc = cfg.get("zeroFeedIn").cloned().unwrap_or(json!({}));
        let ucn = |k: &str, d: f64| uc.get(k).filter(|v| !v.is_null()).map_or(d, |v| to_number(Some(v)));
        let threshold = ucn("socThresholdPct", 95.0);
        let hysteresis = ucn("socHysteresisPct", 5.0);
        let target_import = ucn("targetGridImportW", 50.0);
        let deadband = ucn("deadbandW", 50.0);
        let revert_s = ucn("revertTimeoutS", 300.0);
        let ref_w = inverter_max_power_w(cfg);
        let max_age = {
            let m = to_number(cfg.get("victron").and_then(|v| v.get("telemetryMaxAgeMs")));
            if m.is_nan() || m == 0.0 { 90_000.0 } else { m }
        };
        let v = self.victron();
        let field_age = |f: &str| {
            let at = to_number(v.get("fieldUpdatedAt").and_then(|s| s.get(f)));
            (at > 0.0).then_some(now - at)
        };
        let soc_fresh = field_age("soc").is_some_and(|a| a <= max_age);
        let soc = to_number(v.get("soc"));
        let meter = self.ctx.state.get(dvhub_core::Slice::Meter);
        let meter_age = now - num_or0(meter.get("updatedAt"));
        let meter_fresh = is_true(meter.get("ok")) && meter_age < 15_000.0;
        let import_w = jmax(0.0, num_or0(v.get("gridImportW")));
        let export_w = jmax(0.0, num_or0(v.get("gridExportW")));
        let load_raw = v.get("selfConsumptionW").filter(|x| !x.is_null());
        let load_w = jmax(0.0, num_or0(load_raw));
        let verr = v.get("errors").cloned().unwrap_or(json!({}));
        let load_stamped = field_age("selfConsumptionW").is_some();
        let now_f = now;
        let load_known = load_raw.is_some_and(|x| to_number(Some(x)).is_finite())
            && !truthy(verr.get("selfConsumptionW"))
            && if load_stamped {
                !se::victron_field_stale(&v, "selfConsumptionW", max_age, now_f)
            } else {
                !truthy(verr.get("pvPowerW")) && !se::victron_field_stale(&v, "pvPowerW", max_age, now_f)
            };
        let upper = if sr { Self::zfi_upper_pct(st, pct, sr_ena.as_ref(), zc) } else { 100.0 };
        let soc_val = if soc.is_finite() { n(soc) } else { Value::Null };
        Meas {
            bs,
            threshold,
            hysteresis,
            target_import,
            deadband,
            revert_s,
            ref_w,
            soc_fresh,
            soc,
            meter_fresh,
            import_w,
            export_w,
            load_w,
            load_known,
            upper,
            soc_val,
        }
    }

    /// Deckel noch nicht aktiv: Einstieg pruefen und die Grenze setzen.
    async fn zfi_cap_enter(&self, st: &mut KernState, z: &Zfi, m: &Meas, w: &W<'_>) -> Result<(), String> {
        let sr = z.sr;
        let has_ena = z.has_ena;
        let ena_on = z.ena_on;
        let now = z.now;
        let zc = &z.zc;
        let pct = &z.pct;
        let ena_conf = &z.ena_conf;
        let out_conf = &z.out_conf;
        let rvrt_conf = &z.rvrt_conf;
        let sr_ena = &z.sr_ena;
        let owner = &z.owner;
        let bs = m.bs;
        let threshold = m.threshold;
        let target_import = m.target_import;
        let deadband = m.deadband;
        let revert_s = m.revert_s;
        let ref_w = m.ref_w;
        let soc_fresh = m.soc_fresh;
        let soc = m.soc;
        let meter_fresh = m.meter_fresh;
        let export_w = m.export_w;
        let load_w = m.load_w;
        let load_known = m.load_known;
        let soc_val = &m.soc_val;
        let upper = m.upper;
        let clamp_pct = |p: f64| jmin(upper, jmax(ZFI_MIN_PCT, p));
        let soc_enter = soc_fresh && soc.is_finite() && soc >= threshold;
        let es = if meter_fresh && export_w > deadband { get_num(zfi(st).get("exportStreak")) + 1.0 } else { 0.0 };
        zset(st, "exportStreak", n(es));
        let export_enter = es >= ZFI_EXPORT_ENTER_STREAK;
        let trigger = if soc_enter && load_known { "soc" } else { "export" };
        let resume = sr && zfi_saved(st);
        if ((soc_enter && load_known) || export_enter || resume) && bs >= 2.0 && meter_fresh {
            if sr && !resume && now < num_or0(zfi(st).get("belowMinUntil")) {
                return Ok(());
            }
            if sr && !resume && !self.zfi_save_customer(st, pct, sr_ena.as_ref(), zc, owner).await? {
                return Ok(());
            }
            if sr && !resume && Self::zfi_customer_below_min(st, pct, sr_ena.as_ref(), zc) {
                drop_saved(st);
                self.persist_dv_seq_saved(st);
                zset(st, "belowMinUntil", n(now + ZFI_BELOW_MIN_RECHECK_MS));
                self.info(
                        "zero_feedin_customer_limit_below_min",
                        json!({"text": "DVhub: Am Wechselrichter steht eine Leistungsgrenze unter 1 % — DVhub regelt nicht und lässt sie stehen."}),
                    );
                return Ok(());
            }
            let enter_upper = if sr { Self::zfi_upper_pct(st, pct, sr_ena.as_ref(), zc) } else { 100.0 };
            let limit =
                if load_known { jmin(enter_upper, clamp_pct((100.0 * jmax(0.0, load_w - target_import)) / ref_w)) } else { ZFI_MIN_PCT };
            zset(st, "limitPct", n(limit));
            if conf_ok(out_conf.as_ref()) {
                self.zfi_write(st, w, "outWRte", out_conf.as_ref(), 100.0, Action::ProtectiveLimit).await?;
            }
            if conf_ok(rvrt_conf.as_ref()) {
                self.zfi_write(st, w, "wMaxLimPctRvrtTms", rvrt_conf.as_ref(), revert_s, Action::ProtectiveLimit).await?;
            }
            self.zfi_write(st, w, "wMaxLimPct", Some(pct), limit, Action::ProtectiveLimit).await?;
            if has_ena {
                self.zfi_write(st, w, "wMaxLimEna", ena_conf.as_ref(), ena_on, Action::ProtectiveLimit).await?;
            }
            for (k, val) in [
                ("lastPctWritten", n(limit)),
                ("lastWriteAt", n(now)),
                ("capActive", json!(true)),
                ("exportStreak", json!(0)),
                ("trigger", json!(trigger)),
                ("clearStreak", json!(0)),
                ("entrySoc", if soc_fresh && soc.is_finite() { n(soc) } else { Value::Null }),
            ] {
                zset(st, k, val);
            }
            let mut d = json!({"trigger": trigger, "soc": soc_val});
            if resume {
                d["resumed"] = json!(true);
            }
            d["limitPct"] = n(round_fixed(limit, 2));
            d["loadW"] = if load_known { n(load_w) } else { Value::Null };
            d["exportW"] = n(export_w);
            self.info("zero_feedin_cap_on", d);
            self.control_event(
                "zero_feedin_cap_on",
                "wMaxLimPct",
                Some(round_fixed(limit, 2)),
                trigger,
                "runtime",
                json!({"soc": soc_val, "loadW": if load_known { n(load_w) } else { Value::Null }, "exportW": n(export_w)}),
            );
        }
        Ok(())
    }

    /// Deckel aktiv: Ausstieg pruefen, Grenze nachregeln, schreiben und zurueckLesen.
    async fn zfi_cap_active(&self, st: &mut KernState, z: &Zfi, m: &Meas, w: &W<'_>) -> Result<(), String> {
        let sr = z.sr;
        let has_ena = z.has_ena;
        let ena_on = z.ena_on;
        let now = z.now;
        let zc = &z.zc;
        let pct = &z.pct;
        let ena_conf = &z.ena_conf;
        let out_conf = &z.out_conf;
        let sr_ena = &z.sr_ena;
        let threshold = m.threshold;
        let hysteresis = m.hysteresis;
        let target_import = m.target_import;
        let deadband = m.deadband;
        let ref_w = m.ref_w;
        let soc_fresh = m.soc_fresh;
        let soc = m.soc;
        let meter_fresh = m.meter_fresh;
        let import_w = m.import_w;
        let export_w = m.export_w;
        let upper = m.upper;
        let soc_val = &m.soc_val;
        let clamp_pct = |p: f64| jmin(upper, jmax(ZFI_MIN_PCT, p));
        let soc_ok = soc_fresh && soc.is_finite();
        let trig = zget(st, "trigger");
        if trig == json!("export") && soc_ok && soc >= threshold {
            zset(st, "trigger", json!("soc"));
        }
        if zget(st, "trigger") == json!("export") && soc_ok {
            let e = to_number(zfi(st).get("entrySoc"));
            let entry = if e.is_finite() && zfi(st).get("entrySoc").is_some_and(|x| !x.is_null()) { e.max(soc) } else { soc };
            zset(st, "entrySoc", n(entry));
            if soc <= entry - hysteresis {
                return self
                    .zfi_cap_off(
                        st,
                        w,
                        pct,
                        sr,
                        sr_ena.as_ref(),
                        ena_conf.as_ref(),
                        out_conf.as_ref(),
                        zc,
                        "soc_dropped",
                        json!({"soc": n(soc), "entrySoc": n(entry)}),
                    )
                    .await;
            }
        }
        if zget(st, "trigger") != json!("export") && soc_ok && soc <= threshold - hysteresis {
            return self
                .zfi_cap_off(
                    st,
                    w,
                    pct,
                    sr,
                    sr_ena.as_ref(),
                    ena_conf.as_ref(),
                    out_conf.as_ref(),
                    zc,
                    "soc_recovered",
                    json!({"soc": n(soc)}),
                )
                .await;
        }
        let mut limit = to_number(zfi(st).get("limitPct"));
        if meter_fresh {
            let err = target_import - (import_w - export_w);
            if err.abs() > deadband {
                limit = clamp_pct(limit - (100.0 * ZFI_GAIN * err) / ref_w);
                zset(st, "limitPct", n(limit));
            }
        }
        if zget(st, "trigger") == json!("export") {
            let cs = if meter_fresh && limit >= upper && export_w <= deadband { num_or0(zfi(st).get("clearStreak")) + 1.0 } else { 0.0 };
            zset(st, "clearStreak", n(cs));
            if cs >= ZFI_EXPORT_CLEAR_TICKS {
                return self
                    .zfi_cap_off(
                        st,
                        w,
                        pct,
                        sr,
                        sr_ena.as_ref(),
                        ena_conf.as_ref(),
                        out_conf.as_ref(),
                        zc,
                        "export_cleared",
                        json!({"soc": soc_val}),
                    )
                    .await;
            }
        }
        let last_pct = to_number(zfi(st).get("lastPctWritten"));
        let last_pct_ok = zfi(st).get("lastPctWritten").is_some_and(|x| !x.is_null()) && last_pct.is_finite();
        if !sr || !last_pct_ok || (limit - last_pct).abs() >= 1.0 || now - num_or0(zfi(st).get("lastWriteAt")) >= ZFI_REASSERT_MS {
            self.zfi_write(st, w, "wMaxLimPct", Some(pct), limit, Action::ProtectiveLimit).await?;
            if has_ena {
                self.zfi_write(st, w, "wMaxLimEna", ena_conf.as_ref(), ena_on, Action::ProtectiveLimit).await?;
            }
            zset(st, "lastPctWritten", n(limit));
            zset(st, "lastWriteAt", n(now));
        }
        if now - num_or0(zfi(st).get("lastReadbackAt")) >= ZFI_READBACK_MS {
            zset(st, "lastReadbackAt", n(now));
            // Rücklesen ist Diagnose: nie den Takt brechen
            if let Ok(raw) = self.zfi_read_raw(pct).await {
                let scale = pct.get("scale").filter(|v| !v.is_null()).map_or(1.0, |v| to_number(Some(v)));
                let read_pct = raw * scale;
                let lp = to_number(zfi(st).get("lastPctWritten"));
                let wrote = if sr && lp.is_finite() && zfi(st).get("lastPctWritten").is_some_and(|x| !x.is_null()) { lp } else { limit };
                if read_pct.is_finite() && (read_pct - wrote).abs() > 1.0 {
                    self.log(
                        "zero_feedin_readback_mismatch",
                        json!({"wrotePct": n(round_fixed(wrote, 2)), "readPct": n(round_fixed(read_pct, 2))}),
                        Severity::Warn,
                    );
                }
            }
        }
        Ok(())
    }

    /// Node `capOff(reason, meta)` im aktiven Deckel.
    #[allow(clippy::too_many_arguments)]
    async fn zfi_cap_off(
        &self,
        st: &mut KernState,
        w: &W<'_>,
        pct: &Value,
        sr: bool,
        sr_ena: Option<&Value>,
        ena: Option<&Value>,
        out: Option<&Value>,
        zc: &Value,
        reason: &str,
        meta: Value,
    ) -> Result<(), String> {
        if conf_ok(out) {
            self.zfi_write(st, w, "outWRte", out, -100.0, Action::ProtectiveLimit).await?;
        }
        if sr {
            self.zfi_restore_customer(st, w, pct, sr_ena, zc, Action::ProtectiveLimit).await?;
        } else {
            self.zfi_write(st, w, "wMaxLimEna", ena, 0.0, Action::ProtectiveLimit).await?;
        }
        for (k, v) in [
            ("capActive", json!(false)),
            ("limitPct", Value::Null),
            ("trigger", Value::Null),
            ("clearStreak", json!(0)),
            ("entrySoc", Value::Null),
        ] {
            zset(st, k, v);
        }
        let mut d = json!({"reason": reason});
        if let Some(m) = meta.as_object() {
            for (k, v) in m {
                d[k] = v.clone();
            }
        }
        self.info("zero_feedin_cap_off", d);
        self.control_event("zero_feedin_cap_off", "wMaxLimPct", None, reason, "runtime", meta);
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------------------
    // feedInCapTick
    // ------------------------------------------------------------------------------------------------------------

    /// Ein Takt der festen Einspeisegrenze (Node `feedInCapTick`).
    pub async fn feed_in_cap_tick(&self) {
        let mut st = self.st.lock().await;
        if st.ctrl.get("_fic").is_none_or(|f| !f.is_object()) {
            st.set_ctrl("_fic", json!({"capActive": false, "limitPct": null, "below": 0, "lastErrLogAt": 0}));
        }
        if let Err(e) = self.fic_inner(&mut st).await {
            let now = self.ctx.clock.now_ms() as f64;
            if now - get_num(ctrl_map(&mut st, "_fic").get("lastErrLogAt")) >= ZFI_ERRLOG_MS {
                ctrl_map(&mut st, "_fic").insert("lastErrLogAt".into(), n(now));
                self.log("feed_in_cap_loop_error", json!({"error": e}), Severity::Warn);
            }
        }
        self.publish(&st);
    }

    fn fic_reset(st: &mut KernState) {
        let f = ctrl_map(st, "_fic");
        f.insert("capActive".into(), json!(false));
        f.insert("limitPct".into(), Value::Null);
        f.insert("below".into(), json!(0));
    }

    async fn fic_inner(&self, st: &mut KernState) -> Result<(), String> {
        st.inv_step = 0;
        let cfg = self.ctx.config.effective_resolved();
        let hooks = self.hooks();
        let limit_w = hooks.feed_in_cap_limit_w();
        let cw = |k: &str| cfg.get("controlWrite").and_then(|c| c.get(k)).filter(|c| !c.is_null()).cloned();
        let (pct, ena, rvrt) = (cw("wMaxLimPct"), cw("wMaxLimEna"), cw("wMaxLimPctRvrtTms"));
        let ena_addr = ena.as_ref().is_some_and(|e| e.get("address").is_some_and(|a| !a.is_null()));
        let blocked = st.ctrl.get("_lastDvFeedIn") == Some(&Value::Bool(false))
            || st.ctrl.get("_zfi").and_then(|z| z.get("capActive")) == Some(&Value::Bool(true));
        let active = is_true(ctrl_map(st, "_fic").get("capActive"));
        if st.paused() && !self.policy.continues(NotHaltClass::FeedInCapLoop) {
            if active {
                Self::fic_reset(st);
                if !blocked && ena_addr {
                    let r = self.fic_release(st, &cfg).await;
                    if let Err(e) = &r {
                        self.log("feed_in_cap_loop_error", json!({"error": e, "phase": "nothalt_release"}), Severity::Warn);
                    }
                    self.tick_result(FEED_IN_CAP, r);
                } else {
                    // Die PV-Sperre geht vor; die Wiederholung löst die Grenze danach.
                    self.tick_unreachable(st, FEED_IN_CAP);
                }
                self.info("feed_in_cap_loop_off", json!({"reason": "emergency_stop"}));
            }
            return Ok(());
        }
        let in_halt = st.paused().then_some("feedInCapLoop");
        let w = W { source: "feed_in_cap", cfg: &cfg, run: self.admit_inverter_run(st, in_halt) };
        let Some(limit) = limit_w.filter(|_| !blocked && !transport_is_mqtt(&cfg)) else {
            if active && limit_w.is_none() && !blocked && ena_addr {
                self.zfi_write(st, &w, "wMaxLimEna", ena.as_ref(), 0.0, Action::AutoRestore).await?;
            }
            if active {
                self.info("feed_in_cap_loop_off", json!({"reason": if blocked { "blocked" } else { "no_limit" }}));
            }
            Self::fic_reset(st);
            return Ok(());
        };
        let meter_fresh = hooks.feed_in_cap_meter_fresh().unwrap_or_else(|| {
            let m = self.ctx.state.get(dvhub_core::Slice::Meter);
            is_true(m.get("ok")) && (self.ctx.clock.now_ms() as f64 - num_or0(m.get("updatedAt"))) < 15_000.0
        });
        let v = self.victron();
        let ref_w = n(inverter_max_power_w(&cfg));
        let act = cap_loop_step(
            ctrl_map(st, "_fic"),
            v.get("gridExportW"),
            v.get("gridImportW"),
            limit,
            Some(&ref_w),
            v.get("pvTotalW"),
            meter_fresh,
        );
        if !is_true(act.get("write")) {
            return Ok(());
        }
        if act.get("ena") == Some(&json!(0)) {
            self.zfi_write(st, &w, "wMaxLimEna", ena.as_ref(), 0.0, Action::AutoRestore).await?;
            self.info("feed_in_cap_loop_off", json!({"reason": "below_limit", "limitW": n(limit)}));
            return Ok(());
        }
        let enter = is_true(act.get("enter"));
        let lp = to_number(act.get("limitPct"));
        let r = async {
            if enter && conf_ok(rvrt.as_ref()) {
                let rs = cfg
                    .get("zeroFeedIn")
                    .and_then(|z| z.get("revertTimeoutS"))
                    .filter(|v| !v.is_null())
                    .map_or(300.0, |v| to_number(Some(v)));
                self.zfi_write(st, &w, "wMaxLimPctRvrtTms", rvrt.as_ref(), rs, Action::ProtectiveLimit).await?;
            }
            self.zfi_write(st, &w, "wMaxLimPct", pct.as_ref(), lp, Action::ProtectiveLimit).await?;
            self.zfi_write(st, &w, "wMaxLimEna", ena.as_ref(), 1.0, Action::ProtectiveLimit).await
        }
        .await;
        if let Err(e) = r {
            if enter {
                Self::fic_reset(st);
            }
            return Err(e);
        }
        if enter {
            self.info(
                "feed_in_cap_loop_on",
                json!({"limitW": n(limit), "limitPct": n(round_fixed(lp, 2)), "exportW": v.get("gridExportW").cloned().unwrap_or(Value::Null)}),
            );
            self.control_event(
                "feed_in_cap_loop_on",
                "wMaxLimPct",
                Some(round_fixed(lp, 2)),
                "feed_in_cap",
                "runtime",
                json!({"limitW": n(limit)}),
            );
        }
        Ok(())
    }
}

fn action_name(a: Action) -> Value {
    serde_json::to_value(a).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Node `JSON.stringify([manufacturer, endpoint, pct.address, ena?.address])` (Besitzer des gesicherten Deckels).
    #[test]
    fn besitzer_schluessel_wie_json_stringify() {
        let k = Kern::zfi_owner_key(&json!({"manufacturer": "sma"}), &json!({"address": 40242.0}), Some(&json!({"address": 1e21})));
        assert_eq!(k, r#"["sma","::",40242,1e+21]"#);
    }

    #[test]
    fn endpunkt_wie_node() {
        assert_eq!(endpoint_key_of(Some(&json!({"host": "10.0.0.5", "port": 502, "unitId": 1}))), "10.0.0.5:502:1");
        assert_eq!(endpoint_key_of(None), "::");
    }

    #[test]
    fn js_max_steckt_nan_an() {
        assert!(jmax(1.0, f64::NAN).is_nan());
        assert_eq!(jmin(100.0, 5.0), 5.0);
    }
}
