//! Zwei WR (Master + Slave): Aufteilung der Reglerentscheidung (Node `stepSplit`, `sungrow.js:2230–2537` @84694cce)
//! mit der Liefer- und Grenzerkennung M28 (Node `deliverEntry`, `judgeLimit`, `limitInfo`, `trackDelivery`,
//! `sungrow.js:2100–2228`).
//!
//! A27: alle Fristen hier sind monoton (Takt, Befehlszeit, Messzeit). Die Wanduhr-Messzeit dient nur als Kennung
//! „neue Messung“ (Gleichheit, kein Abstand).

use super::step::Out;
use super::step::SecondTel;
use super::*;
use crate::sungrow::EmsOptions;
use crate::sungrow::util::js_num_text;
use crate::sungrow::{
    SUNGROW_SPLIT_DISCHARGE_MARGIN_PCT, ShareArgs, resolve_second_inverter, split_strategy_shares, sungrow_charge_ceil_pct,
    sungrow_discharge_floor_pct, sungrow_effective_power_w, sungrow_real_soc_pct, sungrow_wr_at_limit,
};
use dvhub_config::js::{to_number, truthy};

const STALL_MIN_SHARE_W: f64 = 200.0;
const STALL_DELIVER_RATIO: f64 = 0.5;
const STALL_DETECT_MS: f64 = 10000.0;
const STALL_PROBE_MS: f64 = 60000.0;
const STALL_TRACK_MAX_GAP_MS: f64 = 15000.0;
const LIMIT_MIN_CMD_W: f64 = 100.0;
const LIMIT_ENTER_MIN_W: f64 = 100.0;
const LIMIT_ENTER_RATIO: f64 = 0.1;
const LIMIT_EXIT_MIN_W: f64 = 30.0;
const LIMIT_EXIT_RATIO: f64 = 0.05;
const LIMIT_SETTLE_MS: f64 = 1500.0;
const LIMIT_CONFIRM_MS: f64 = 2000.0;
const LIMIT_PROBE_W: f64 = 100.0;
const LIMIT_STALE_MS: f64 = 15000.0;

/// „Liefert nicht“ je WR und Richtung (Node `st.deliver[wr:direction]`).
#[derive(Debug, Clone, Default)]
pub(crate) struct DeliverEntry {
    pub under_since: Option<f64>,
    pub stalled_until: Option<f64>,
    pub episode: bool,
    pub cmd_w: f64,
    pub cmd_raised_at: Option<f64>,
    pub last_sample_at: f64,
    pub stall_delivered_w: Option<f64>,
}

/// Gemessene Lieferfähigkeit je WR und Richtung (Node `st.limit[wr:direction]`).
#[derive(Debug, Clone, Default)]
pub(crate) struct LimitEntry {
    pub limited: bool,
    pub limit_w: Option<f64>,
    pub under_since: Option<f64>,
    pub cmd_w: f64,
    pub cmd_raised_at: Option<f64>,
    pub last_sample_at: f64,
    pub judged_at: Option<f64>,
}

/// Zuletzt erfolgreich kommandierte Anteile (Node `st.splitLast`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SplitLast {
    pub direction: &'static str,
    pub master_w: f64,
    pub slave_w: f64,
    pub at: i64,
    pub mono: f64,
}

/// Eine Messung je WR: Leistung (+ = Laden), Wanduhr-Kennung, monotone Messzeit.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Sample {
    pub w: Option<f64>,
    pub at: f64,
    pub mono: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct LimInfo {
    limited: bool,
    limit_w: f64,
}

fn enter_tol_w(cmd_w: f64) -> f64 {
    LIMIT_ENTER_MIN_W.max(LIMIT_ENTER_RATIO * cmd_w)
}
fn exit_tol_w(cmd_w: f64) -> f64 {
    LIMIT_EXIT_MIN_W.max(LIMIT_EXIT_RATIO * cmd_w)
}
fn wr_label(wr: &str) -> &'static str {
    if wr == "master" { "Master" } else { "Slave" }
}
fn key(wr: &str, direction: &str) -> String {
    format!("{wr}:{direction}")
}
fn round(x: f64) -> f64 {
    dvhub_types::js::math_round(x)
}

/// Node-Filter `v != null && v !== '' && Number.isFinite(Number(v))`.
fn nv(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        x => Some(to_number(x)).filter(|n| n.is_finite()),
    }
}

/// `Number(v) || null`.
fn or_null(v: Option<&Value>) -> Option<f64> {
    let n = to_number(v);
    (n.is_finite() && n != 0.0).then_some(n)
}

/// `Number(v ?? d)` als Grenze (nicht endlich → keine Angabe).
fn num_default(v: Option<&Value>, d: f64) -> Option<f64> {
    match v {
        None | Some(Value::Null) => Some(d),
        x => Some(to_number(x)).filter(|n| n.is_finite()),
    }
}

/// Lesung als `Dev` (Slave-Rücklesung `readback: { mode, cmd, powerW }`).
fn dev_from_json(v: Option<&Value>) -> Option<Dev> {
    let v = v.filter(|v| v.is_object())?;
    let w = |k: &str| (to_number(v.get(k)) as i64 & 0xffff) as u16;
    Some(Dev { mode: w("mode"), cmd: w("cmd"), power_w: w("powerW"), at: to_number(v.get("at")) as i64 })
}

impl Run<'_> {
    fn deliver_entry(&mut self, wr: &str, direction: &str) -> &mut DeliverEntry {
        self.st.deliver.entry(key(wr, direction)).or_default()
    }

    fn is_stalled(&mut self, wr: &str, direction: &str, t_mono: f64) -> bool {
        self.deliver_entry(wr, direction).stalled_until.is_some_and(|u| u > t_mono)
    }

    /// M28 Grundsatz 0: gemessene Lieferfähigkeit beurteilen (Node `judgeLimit`). Rein zustandsbehaftet, kein I/O.
    fn judge_limit(&mut self, wr: &str, direction: &str, cmd_w: f64, sample: Sample, commanded_mono: f64, probe_w: f64) {
        let l = self.st.limit.entry(key(wr, direction)).or_default();
        if cmd_w > l.cmd_w + enter_tol_w(cmd_w) {
            l.cmd_raised_at = Some(commanded_mono);
            l.under_since = None;
        }
        l.cmd_w = cmd_w;
        let at = if sample.at.is_finite() { sample.at } else { 0.0 };
        let (Some(m_at), Some(w)) = (sample.mono, sample.w.filter(|w| w.is_finite())) else { return };
        if at == 0.0 || at == l.last_sample_at {
            return;
        }
        l.last_sample_at = at;
        if l.cmd_raised_at.is_some_and(|r| m_at < r + LIMIT_SETTLE_MS) {
            return;
        }
        if !(cmd_w >= LIMIT_MIN_CMD_W) {
            l.under_since = None;
            return;
        }
        l.judged_at = Some(m_at);
        let delivered = if direction == "charge" { w.max(0.0) } else { (-w).max(0.0) };
        let deficit = cmd_w - delivered;
        let rounded = round(delivered / 10.0) * 10.0;
        if l.limited {
            let prev = l.limit_w.filter(|x| x.is_finite()).unwrap_or(0.0);
            if deficit <= exit_tol_w(cmd_w) && cmd_w >= prev + probe_w / 2.0 {
                l.limited = false;
                l.limit_w = None;
                l.under_since = None;
                return;
            }
            l.limit_w = Some(if deficit > exit_tol_w(cmd_w) { rounded } else { prev.max(rounded) });
            return;
        }
        if deficit > enter_tol_w(cmd_w) {
            let since = *l.under_since.get_or_insert(m_at);
            if m_at - since >= LIMIT_CONFIRM_MS {
                l.limited = true;
                l.limit_w = Some(rounded);
                l.under_since = None;
            }
        } else {
            l.under_since = None;
        }
    }

    /// Node `limitInfo`: eine zu alte Beurteilung verfällt.
    fn limit_info(&mut self, wr: &str, direction: &str, t_mono: f64) -> LimInfo {
        let none = LimInfo { limited: false, limit_w: 0.0 };
        let Some(l) = self.st.limit.get_mut(&key(wr, direction)) else { return none };
        if !l.limited {
            return none;
        }
        if l.judged_at.is_none_or(|j| t_mono - j > LIMIT_STALE_MS) {
            l.limited = false;
            l.limit_w = None;
            return none;
        }
        LimInfo { limited: true, limit_w: l.limit_w.filter(|x| x.is_finite()).unwrap_or(0.0).max(0.0) }
    }

    /// Node `trackDelivery`: Messung gegen den im vorigen Takt kommandierten Anteil.
    fn track_delivery(&mut self, t_mono: f64, master: Sample, slave: Sample, probe_w: f64) {
        let Some(last) = self.st.split_last.clone().filter(|l| t_mono - l.mono <= STALL_TRACK_MAX_GAP_MS) else {
            for e in self.st.deliver.values_mut() {
                e.under_since = None;
            }
            for l in self.st.limit.values_mut() {
                l.under_since = None;
            }
            return;
        };
        let suffix = format!(":{}", last.direction);
        for (k, e) in &mut self.st.deliver {
            if !k.ends_with(&suffix) {
                e.under_since = None;
                e.cmd_w = 0.0;
            }
        }
        for (k, l) in &mut self.st.limit {
            if !k.ends_with(&suffix) {
                l.under_since = None;
                l.cmd_w = 0.0;
            }
        }
        for (wr, sample) in [("master", master), ("slave", slave)] {
            let share_w = (if wr == "master" { last.master_w } else { last.slave_w }).max(0.0);
            let share_w = if share_w.is_finite() { share_w } else { 0.0 };
            self.judge_limit(wr, last.direction, share_w, sample, last.mono, probe_w);
            let dir = last.direction;
            let mut log: Option<(&'static str, Value)> = None;
            'w: {
                let e = self.st.deliver.entry(key(wr, dir)).or_default();
                if share_w > e.cmd_w + enter_tol_w(share_w) {
                    e.cmd_raised_at = Some(last.mono);
                    e.under_since = None;
                }
                e.cmd_w = share_w;
                let at = if sample.at.is_finite() { sample.at } else { 0.0 };
                let (Some(m), Some(m_at)) = (sample.w.filter(|w| w.is_finite()), sample.mono) else {
                    e.under_since = None;
                    break 'w;
                };
                if !(share_w > STALL_MIN_SHARE_W) || at == 0.0 {
                    e.under_since = None;
                    break 'w;
                }
                if at == e.last_sample_at {
                    break 'w;
                }
                e.last_sample_at = at;
                if e.cmd_raised_at.is_some_and(|r| m_at < r + LIMIT_SETTLE_MS) {
                    break 'w;
                }
                let delivered_w = if dir == "charge" { m.max(0.0) } else { (-m).max(0.0) };
                let dir_text = if dir == "charge" { "Lade" } else { "Entlade" };
                let dw = round(delivered_w);
                if delivered_w >= STALL_DELIVER_RATIO * share_w {
                    e.under_since = None;
                    if e.episode {
                        e.episode = false;
                        e.stalled_until = None;
                        log = Some((
                            "sungrow_ems_share_recovered",
                            json!({
                                "wr": wr, "direction": dir, "shareW": num(share_w), "deliveredW": num(dw),
                                "text": format!("Sungrow: {} liefert seinen {dir_text}-Anteil wieder ({} von {} W).", wr_label(wr), js_num_text(dw), js_num_text(share_w)),
                            }),
                        ));
                    }
                    break 'w;
                }
                let since = *e.under_since.get_or_insert(m_at);
                if m_at - since < STALL_DETECT_MS {
                    break 'w;
                }
                e.under_since = None;
                e.stalled_until = Some(t_mono + STALL_PROBE_MS);
                e.stall_delivered_w = Some(dw);
                if !e.episode {
                    e.episode = true;
                    let other = if wr == "master" { "slave" } else { "master" };
                    let probe_s = STALL_PROBE_MS / 1000.0;
                    log = Some((
                        "sungrow_ems_share_stalled",
                        json!({
                            "wr": wr, "direction": dir, "shareW": num(share_w), "deliveredW": num(dw), "takeover": other, "probeAfterS": num(probe_s),
                            "text": format!(
                                "Sungrow: {} liefert seinen {dir_text}-Anteil nicht ({} von {} W) — an der Grenze, der {} übernimmt. Probe etwa alle {} s.",
                                wr_label(wr), js_num_text(dw), js_num_text(share_w), wr_label(other), js_num_text(probe_s)
                            ),
                        }),
                    ));
                }
            }
            if let Some((event, data)) = log {
                self.push_log(event, data, Level::Info);
            }
        }
    }

    /// Die Fallback-Meldung erst nach dem Ergebnis des Masters.
    fn log_fallback(&mut self, fb: &mut Option<(String, Value)>, master_runs: bool) {
        let Some((k, data)) = fb.take() else { return };
        let data = if master_runs {
            data
        } else {
            let mut d = data;
            d["masterW"] = Value::from(0);
            d["text"] = Value::from(
                "Sungrow: Slave-Fehler im Split — der Master steuert in diesem Takt nicht (Eintritt zurückgestellt bzw. zurückgetreten oder Master-Fehler, siehe folgende Meldung).",
            );
            d
        };
        let k = format!("{k}|{}", if master_runs { "run" } else { "stop" });
        self.log_once(&k, "sungrow_ems_split_slave_fallback", data, Level::Warn);
    }

    /// Split-Steuerung (Node `stepSplit`): Self → Master Self + Slave zurückziehen. Forced → Leistung nach Grenzen und
    /// SoC aufteilen, Slave zuerst, dann Master; scheitert der Master → beide sicher in Self-consumption.
    #[allow(clippy::too_many_arguments)]
    pub async fn step_split(
        &mut self,
        conf: &Value,
        ctl: &Control,
        decision: &Decision,
        gap: bool,
        second: &SecondTel,
        reason: &str,
        t: i64,
        opts: &EmsOptions,
    ) -> Out {
        let cfg = self.cfg();
        let state = self.state();
        let Some(slave) = self.slave() else { return json!({ "ok": false, "error": "no_slave" }) };
        if decision.mode == "self" {
            return self.split_self(conf, ctl, decision, gap, &slave).await;
        }

        // Forced: Aufteilung nach Strategie (Punkt 1).
        let lim = split_limits(&cfg, &state, decision, second);
        let trk = self.split_track_limits(&state, &lim, second, t, opts);
        let shares = self.split_shares(&lim, decision, opts, &trk);
        let (master_w, slave_w, slave_uncommanded) = (shares.master_w, shares.slave_w, shares.slave_uncommanded);
        let (master_out, slave_out) = (shares.master_out, shares.slave_out);
        let cmd = decision.command.unwrap_or("stop");
        let mk = |w: f64| {
            if w >= opts.min_power_w {
                Decision { mode: "forced", command: Some(cmd), power_w: Some(w), reason: decision.reason.clone() }
            } else {
                Decision { mode: "forced", command: Some("stop"), power_w: Some(0.0), reason: decision.reason.clone() }
            }
        };
        // M27: auch während einer Sperre bekommt der Slave seinen normalen Anteil; nicht kommandiert nur bei
        // master-only oder Notladung.
        let skip_slave = slave_uncommanded || lim.slave_emergency;
        let (master_cmd_w, slave_cmd_w, transfer_w, transfer_to) = self.split_transfer(&lim, &trk, &shares, skip_slave);
        let slave_decision = if skip_slave {
            Decision { mode: "self", command: Some("stop"), power_w: Some(0.0), reason: decision.reason.clone() }
        } else {
            mk(slave_cmd_w)
        };
        let mut master_decision = mk(master_cmd_w);
        let sw =
            self.split_write_slave(&slave, &cfg, ctl, decision, &lim, &slave_decision, skip_slave, (master_cmd_w, slave_cmd_w), t).await;
        if sw.fell_back {
            master_decision = mk(sw.eff_master_w);
        }
        let (eff_master_w, eff_slave_w) = (sw.eff_master_w, sw.eff_slave_w);
        let (slave_fell_back, slave_wrote) = (sw.fell_back, sw.wrote);
        let mut fallback_log = sw.fallback_log;
        let (takeover, takeover_reason) = if master_out.is_some() && eff_slave_w > 0.0 {
            (Some("slave"), master_out)
        } else if slave_out.is_some() && eff_master_w > 0.0 {
            (Some("master"), slave_out)
        } else if transfer_to.is_some() && !slave_fell_back {
            (transfer_to, Some("partial"))
        } else {
            (None, None)
        };
        let shown_transfer_w = if transfer_to.is_some() && !slave_fell_back { transfer_w } else { 0.0 };
        let split_detail = json!({
            "masterW": num(eff_master_w), "slaveW": num(eff_slave_w), "strategy": lim.strategy, "charge": lim.charge,
            "masterMaxW": num(lim.master_max), "slaveMaxW": num(lim.slave_max),
            "masterFloorPct": num(lim.master_floor_pct), "slaveFloorPct": num(lim.slave_floor_pct),
            "masterCeilPct": num(lim.master_ceil_pct), "slaveCeilPct": num(lim.slave_ceil_pct),
            "masterLimitPct": num(if lim.charge { lim.master_ceil_pct } else { lim.master_floor_pct }),
            "slaveLimitPct": num(if lim.charge { lim.slave_ceil_pct } else { lim.slave_floor_pct }),
            "slaveEmergencyCharge": lim.slave_emergency,
            "slaveFellBack": slave_fell_back,
            "masterOut": master_out, "slaveOut": slave_out,
            "masterBaseW": num(master_w), "slaveBaseW": num(slave_w),
            "masterLimitW": if trk.m_lim.limited { num(trk.m_lim.limit_w) } else { Value::Null },
            "slaveLimitW": if trk.s_lim.limited { num(trk.s_lim.limit_w) } else { Value::Null },
            "transferW": num(shown_transfer_w),
            "takeover": takeover, "takeoverReason": takeover_reason,
        });
        let write = SplitWrite {
            decision,
            reason,
            opts,
            gap,
            t,
            cmd,
            direction: lim.direction,
            t_mono: trk.t_mono,
            strategy: lim.strategy.clone(),
            master_decision,
            eff_master_w,
            eff_slave_w,
            shown_transfer_w,
            slave_fell_back,
            slave_wrote,
            slave_emergency: lim.slave_emergency,
            slave_uncommanded,
            skip_or_fell: skip_slave || slave_fell_back,
            slave_readback: sw.readback,
            split_detail,
        };

        // Master-Anteil. Scheitert er → beide sicher in Self.
        let mut master_mode_seen: Option<u16> = None;
        let res = self.split_write_master(conf, ctl, &write, &mut fallback_log, &mut master_mode_seen).await;
        let e = match res {
            Ok(o) => return o,
            Err(e) => e,
        };
        self.split_master_failed(e, conf, ctl, t, master_mode_seen, &mut fallback_log).await
    }

    /// Entscheidung „Self“ im Split: Master auf Self, Slave zurückziehen.
    async fn split_self(&mut self, conf: &Value, ctl: &Control, decision: &Decision, gap: bool, slave: &Arc<SungrowEms>) -> Out {
        self.st.split_last = None;
        let need = !ems_matches(self.st.dev.as_ref(), decision, 0.0, ctl.mode_value, false) || gap;
        let r = if need {
            self.write_decision(conf, decision, WriteOpts { force_all: gap, ..WriteOpts::from_ctl(ctl) }).await.map(|_| ())
        } else {
            self.set_owns(None);
            Ok(())
        };
        if let Err(e) = r {
            self.st.error = Some(e.message.clone());
            self.st.dev = None;
            self.publish();
            self.log_once(
                &e.message.clone(),
                "sungrow_ems_error",
                json!({ "error": e.message, "decision": decision.to_json() }),
                Level::Warn,
            );
            return json!({ "ok": false, "error": e.message });
        }
        let _ = slave.neutralize("self").await;
        self.st.error = None;
        self.publish();
        json!({ "ok": true, "split": true, "decision": decision.to_json() })
    }

    /// M28: gemessene Akku-Leistung je WR gegen den zuletzt kommandierten Anteil; liefert die Grenzen je WR.
    fn split_track_limits(&mut self, state: &Value, lim: &SplitLimits, second: &SecondTel, t: i64, opts: &EmsOptions) -> SplitTrack {
        let vic = &lim.vic;
        let direction = lim.direction;
        let fua = vic.get("fieldUpdatedAt");
        let master_batt_at = or_null(fua.and_then(|f| f.get("batteryPowerW"))).unwrap_or(0.0);
        let t_mono = self.mono();
        let master_batt_age = if master_batt_at > 0.0 {
            mono_stamp_of(fua, "batteryPowerW").map_or(t as f64 - master_batt_at, |m| t_mono - m)
        } else {
            f64::INFINITY
        };
        let mbw = vic.get("sungrowMasterBatteryW");
        let master_meas_w =
            (fin_loose(mbw) && master_batt_at > 0.0 && master_batt_age <= opts.telemetry_max_age_ms).then(|| to_number(mbw));
        let ss = state.get("sungrowSecond");
        let slave_sample_at = or_null(ss.and_then(|s| s.get("updatedAt"))).unwrap_or(0.0);
        let sample_mono = |bx: Option<&Value>, k: &str, wall_at: f64| -> Option<f64> {
            if !(wall_at > 0.0) {
                return None;
            }
            Some(mono_stamp_of(bx, k).unwrap_or(t_mono - (t as f64 - wall_at).max(0.0)))
        };
        let step_w = if opts.step_w.is_finite() { opts.step_w } else { 0.0 };
        let probe_w = LIMIT_PROBE_W.max(step_w + 10.0);
        let m_sample = Sample {
            w: master_meas_w,
            at: if master_meas_w.is_none() { 0.0 } else { master_batt_at },
            mono: if master_meas_w.is_none() { None } else { sample_mono(fua, "batteryPowerW", master_batt_at) },
        };
        let s_sample = Sample { w: second.battery_power_w, at: slave_sample_at, mono: sample_mono(ss, "updatedAt", slave_sample_at) };
        self.track_delivery(t_mono, m_sample, s_sample, probe_w);
        let m_lim = self.limit_info("master", direction, t_mono);
        let s_lim = self.limit_info("slave", direction, t_mono);
        SplitTrack { t_mono, probe_w, m_lim, s_lim }
    }

    /// Anteile je WR nach Strategie; ein WR, der nicht liefert („stalled“), wird nur herausgenommen, wenn der andere die
    /// Restlieferung übernehmen kann.
    fn split_shares(&mut self, lim: &SplitLimits, decision: &Decision, opts: &EmsOptions, trk: &SplitTrack) -> crate::sungrow::Shares {
        let (direction, t_mono, probe_w, m_lim, s_lim) = (lim.direction, trk.t_mono, trk.probe_w, trk.m_lim, trk.s_lim);
        let (master_max, slave_max, slave_emergency) = (lim.master_max, lim.slave_max, lim.slave_emergency);
        let share_args = ShareArgs {
            power_w: decision.power_w.unwrap_or(0.0),
            charge: lim.charge,
            master_max,
            slave_max,
            master_soc: lim.master_soc,
            slave_soc: lim.slave_soc,
            master_capacity_wh: nv(lim.opt_master.get("batteryCapacityWh")),
            slave_capacity_wh: nv(lim.si.get("batteryCapacityWh")),
            ratio_master_pct: lim.ratio_master_pct,
            min_power_w: opts.min_power_w,
            master_floor_pct: Some(lim.master_floor_pct),
            slave_floor_pct: Some(lim.slave_floor_pct),
            master_ceil_pct: Some(lim.master_ceil_pct),
            slave_ceil_pct: Some(lim.slave_ceil_pct),
            discharge_margin_pct: SUNGROW_SPLIT_DISCHARGE_MARGIN_PCT,
            master_stalled: false,
            slave_stalled: false,
        };
        // Herausnehmen nur, wenn der andere die Restlieferung übernehmen kann.
        let base = split_strategy_shares(&lim.strategy, &share_args);
        let slave_room_w =
            if base.slave_uncommanded || slave_emergency || base.slave_out.is_some() || self.is_stalled("slave", direction, t_mono) {
                0.0
            } else {
                room_of(probe_w, s_lim, slave_max, base.slave_w)
            };
        let master_room_w = if base.master_out.is_some() || self.is_stalled("master", direction, t_mono) {
            0.0
        } else {
            room_of(probe_w, m_lim, master_max, base.master_w)
        };
        let stalled_out = |run: &mut Self, wr: &str, other: LimInfo, other_room_w: f64| {
            if !run.is_stalled(wr, direction, t_mono) {
                return false;
            }
            let dw = run.deliver_entry(wr, direction).stall_delivered_w.filter(|x| x.is_finite()).unwrap_or(0.0);
            dw < LIMIT_MIN_CMD_W || (!other.limited && other_room_w >= dw)
        };
        let master_stalled = stalled_out(self, "master", s_lim, slave_room_w);
        let slave_stalled = stalled_out(self, "slave", m_lim, master_room_w);
        split_strategy_shares(&lim.strategy, &ShareArgs { master_stalled, slave_stalled, ..share_args })
    }

    /// M28 Grundsatz 0: das Fehlende eines begrenzten WR geht an den anderen (eine Richtung je Takt). Liefert
    /// Master-Leistung, Slave-Leistung, verschobene Leistung und Empfänger.
    fn split_transfer(
        &mut self,
        lim: &SplitLimits,
        trk: &SplitTrack,
        shares: &crate::sungrow::Shares,
        skip_slave: bool,
    ) -> (f64, f64, f64, Option<&'static str>) {
        let (direction, t_mono, probe_w, m_lim, s_lim) = (lim.direction, trk.t_mono, trk.probe_w, trk.m_lim, trk.s_lim);
        let (master_max, slave_max) = (lim.master_max, lim.slave_max);
        let (master_w, slave_w) = (shares.master_w, shares.slave_w);
        let (master_out, slave_out) = (shares.master_out, shares.slave_out);
        let short_of = |lim: LimInfo, base_w: f64| if lim.limited { (base_w - lim.limit_w).max(0.0) } else { 0.0 };
        let master_short_w = short_of(m_lim, master_w);
        let slave_short_w = short_of(s_lim, slave_w);
        let (mut master_cmd_w, mut slave_cmd_w, mut transfer_w) = (master_w, slave_w, 0.0);
        let mut transfer_to: Option<&'static str> = None;
        if master_short_w > 0.0
            && slave_short_w == 0.0
            && !skip_slave
            && slave_out.is_none()
            && !self.is_stalled("slave", direction, t_mono)
        {
            transfer_w = master_short_w.min(room_of(probe_w, s_lim, slave_max, slave_w));
            if transfer_w > 0.0 {
                slave_cmd_w = slave_w + transfer_w;
                transfer_to = Some("slave");
            }
        } else if slave_short_w > 0.0 && master_short_w == 0.0 && master_out.is_none() && !self.is_stalled("master", direction, t_mono) {
            transfer_w = slave_short_w.min(room_of(probe_w, m_lim, master_max, master_w));
            if transfer_w > 0.0 {
                master_cmd_w = master_w + transfer_w;
                transfer_to = Some("master");
            }
        }
        (master_cmd_w, slave_cmd_w, transfer_w, transfer_to)
    }

    /// Slave zuerst kommandieren (oder neutralisieren). Scheitert er, übernimmt der Master den Anteil (kein Modus 0).
    #[allow(clippy::too_many_arguments)]
    async fn split_write_slave(
        &mut self,
        slave: &Arc<SungrowEms>,
        cfg: &Value,
        ctl: &Control,
        decision: &Decision,
        lim: &SplitLimits,
        slave_decision: &Decision,
        skip_slave: bool,
        cmd_w: (f64, f64),
        t: i64,
    ) -> SlaveWrite {
        let (master_cmd_w, slave_cmd_w) = cmd_w;
        let (mut eff_master_w, mut eff_slave_w) = (master_cmd_w, slave_cmd_w);
        let (mut slave_fell_back, mut slave_wrote) = (false, false);
        let mut slave_readback: Option<Dev> = None;
        // Befund 2: übernimmt der Master den Slave-Anteil, gilt sein eigener SoC-Boden/Deckel.
        let master_at_limit = sungrow_wr_at_limit(
            lim.charge,
            lim.master_soc,
            Some(lim.master_floor_pct),
            Some(lim.master_ceil_pct),
            SUNGROW_SPLIT_DISCHARGE_MARGIN_PCT,
        );
        let master_takeover_w = if master_at_limit { 0.0 } else { lim.master_max };
        let mut fallback_log: Option<(String, Value)> = None;
        if skip_slave {
            self.st.slave_neutralize_tick = Some(t);
            let _ = slave.neutralize("self").await;
        } else {
            // N3: den Slave mit dem wirksamen Master-Takt kommandieren.
            slave.set_driven_regulate_ms(self.adaptive_regulate_ms(cfg)).await;
            let sr = slave.apply_direct_command(slave_decision, Some(ctl)).await;
            let ok = is_true(sr.get("ok"));
            if ok {
                slave_readback = dev_from_json(sr.get("readback"));
                self.st.slave_foreign_notified = false;
                self.end_master_alone();
            }
            slave_wrote = ok && sr.get("unchanged") != Some(&Value::Bool(true));
            if !ok {
                // Absicherung C6: ein Slave-Fehler wirft nicht beide WR auf Modus 0 – Master-only.
                self.st.slave_neutralize_tick = Some(t);
                let _ = slave.neutralize("split_slave_failed").await;
                eff_slave_w = 0.0;
                eff_master_w = decision.power_w.unwrap_or(0.0).min(master_takeover_w);
                slave_fell_back = true;
                let g = |k: &str| sr.get(k).cloned().unwrap_or(Value::Null);
                let err_key = match sr.get("error") {
                    None | Some(Value::Null) => "undefined".to_string(),
                    Some(Value::String(s)) => s.clone(),
                    Some(v) => v.to_string(),
                };
                let err_val = sr.get("error").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
                fallback_log = Some((
                    err_key,
                    json!({
                        "side": "slave", "error": err_val, "readError": sr.get("readError") == Some(&Value::Bool(true)),
                        "register": g("register"), "wireAddress": g("wireAddress"), "value": g("value"), "kind": g("kind"), "code": g("code"),
                        "masterW": num(eff_master_w),
                        "text": "Sungrow: Slave-Fehler im Split — Anteil auf den Master verlagert, der Master steuert weiter (kein Modus 0).",
                    }),
                ));
            }
        }
        SlaveWrite { eff_master_w, eff_slave_w, fell_back: slave_fell_back, wrote: slave_wrote, readback: slave_readback, fallback_log }
    }

    /// Master-Anteil schreiben (Schreibdrossel, Übernahme, Rücklesen) und den Split-Zustand nachführen.
    async fn split_write_master(
        &mut self,
        conf: &Value,
        ctl: &Control,
        w: &SplitWrite<'_>,
        fallback_log: &mut Option<(String, Value)>,
        master_mode_seen: &mut Option<u16>,
    ) -> Result<Out, EmsErr> {
        let (decision, reason, opts, gap, t, cmd) = (w.decision, w.reason, w.opts, w.gap, w.t, w.cmd);
        let (eff_master_w, eff_slave_w, strategy) = (w.eff_master_w, w.eff_slave_w, &w.strategy);
        let (slave_fell_back, shown_transfer_w) = (w.slave_fell_back, w.shown_transfer_w);
        let master_decision = &w.master_decision;
        let mdev = match self.dev_cached(opts.device_recheck_ms) {
            Some(d) => d,
            None => self.read_device(conf).await?,
        };
        *master_mode_seen = Some(mdev.mode);
        if self.is_foreign_mode(mdev.mode, Some(&mdev)) {
            return Err(self.foreign_mode_error(mdev.mode));
        }
        // H-9: Master in Modus 2 ohne Forced-Besitz → mit DVhubs eigenem Anteil übernehmen.
        let adopt_master = self.needs_adoption(Some(&mdev), master_decision, ctl.mode_value);
        let slave_not_led = w.skip_or_fell;
        let enter_master = !adopt_master && mdev.mode != ctl.mode_value && slave_not_led;
        if (adopt_master || enter_master) && (!w.slave_emergency || w.slave_uncommanded) {
            self.stop_slave_before_takeover(if adopt_master { "adopt" } else { "entry" }, ctl.mode_value, t).await?;
        } else if !adopt_master && slave_not_led && mdev.mode == ctl.mode_value {
            self.stop_slave_before_takeover("running", ctl.mode_value, t).await?;
        }
        // Schreibdrossel (N4/Aufgabe 5): nur bei echter Änderung schreiben und protokollieren.
        if !gap && !adopt_master && ems_matches(Some(&mdev), master_decision, opts.step_w, ctl.mode_value, false) {
            self.st.error = None;
            self.st.split_last = Some(w.commanded_with(Some(&mdev)));
            self.st.decision = Some(w.st_decision(decision));
            if w.slave_wrote {
                self.push_log(
                    "sungrow_ems_split_write",
                    json!({
                        "command": cmd, "systemW": decision.power_w.map_or(Value::Null, num), "masterW": num(eff_master_w), "slaveW": num(eff_slave_w),
                        "strategy": strategy, "slaveFellBack": slave_fell_back, "side": "slave", "reason": decision.reason, "trigger": reason,
                        "readback": { "mode": mdev.mode, "cmd": mdev.cmd, "powerW": mdev.power_w },
                    }),
                    Level::Info,
                );
            }
            self.log_fallback(fallback_log, true);
            self.publish();
            return Ok(json!({
                "ok": true, "split": true, "unchanged": !w.slave_wrote, "decision": decision.to_json(),
                "masterW": num(eff_master_w), "slaveW": num(eff_slave_w), "slaveFellBack": slave_fell_back,
            }));
        }
        let found = adopt_master.then(|| self.adoption_found(&mdev));
        let back = self
            .write_decision(conf, master_decision, WriteOpts { force_all: gap, adopt: adopt_master, ..WriteOpts::from_ctl(ctl) })
            .await?;
        if let Some(f) = found {
            self.log_adoption(&f, master_decision);
        }
        self.log_fallback(fallback_log, true);
        self.st.error = None;
        self.st.log_keys.clear();
        self.st.split_last = Some(w.commanded_with(Some(&back)));
        self.st.decision = Some(w.st_decision(decision));
        self.push_log(
            "sungrow_ems_split_write",
            json!({
                "command": cmd, "systemW": decision.power_w.map_or(Value::Null, num), "masterW": num(eff_master_w), "slaveW": num(eff_slave_w),
                "transferW": num(shown_transfer_w), "strategy": strategy, "slaveFellBack": slave_fell_back, "reason": decision.reason, "trigger": reason,
                "readback": { "mode": back.mode, "cmd": back.cmd, "powerW": back.power_w },
            }),
            Level::Info,
        );
        self.publish();
        Ok(json!({
            "ok": true, "split": true, "decision": decision.to_json(),
            "masterW": num(eff_master_w), "slaveW": num(eff_slave_w), "slaveFellBack": slave_fell_back,
        }))
    }

    /// Der MASTER ist nicht sicher steuerbar → beide sicher in Self (der einzige Weg zu Modus 0 im Split).
    async fn split_master_failed(
        &mut self,
        e: EmsErr,
        conf: &Value,
        ctl: &Control,
        t: i64,
        master_mode_seen: Option<u16>,
        fallback_log: &mut Option<(String, Value)>,
    ) -> Out {
        self.st.split_last = None;
        self.log_fallback(fallback_log, false);
        match e.code {
            // Not-Halt während des Takts: nichts zurücknehmen (der Not-Halt-Durchgang tut es genau einmal).
            "emergency_stop_active" => {
                self.st.dev = None;
                self.publish();
                return json!({ "ok": false, "blocked": true, "error": "emergency_stop_active" });
            }
            "entry_slave_unconfirmed" => return self.defer_entry(conf, ctl, &e, t, master_mode_seen).await,
            "running_slave_unconfirmed" => return self.step_back_for_slave(conf, ctl, &e, t, None).await,
            "adopt_slave_unconfirmed" => {
                self.st.dev = None;
                return self.entry_deferred(&e, t, false, None, true);
            }
            _ => {}
        }
        self.neutralize_both("split_master_failed").await;
        self.st.error = Some(e.message.clone());
        let event = if e.code == "foreign_ems_mode" { "sungrow_ems_foreign_mode" } else { "sungrow_ems_split_aborted" };
        let mut data = Run::write_error_info(&e);
        data.insert("side".into(), Value::from("master"));
        data.insert("error".into(), Value::from(e.message.clone()));
        self.log_once(&e.message.clone(), event, Value::Object(data), Level::Warn);
        self.st.decision = Some(StDecision::new(Decision::self_("split_master_failed"), t));
        self.publish();
        json!({ "ok": false, "readError": e.code == "heartbeat_mismatch" || e.code == "ems_read_error", "error": e.message })
    }
}

/// Grenzen und Ladestände je WR für einen Forced-Takt im Split (aus Konfiguration und Zustand).
struct SplitLimits {
    opt_master: Value,
    si: Value,
    vic: Value,
    strategy: String,
    ratio_master_pct: f64,
    charge: bool,
    direction: &'static str,
    master_soc: Option<f64>,
    slave_soc: Option<f64>,
    master_floor_pct: f64,
    slave_floor_pct: f64,
    master_ceil_pct: f64,
    slave_ceil_pct: f64,
    master_max: f64,
    slave_max: f64,
    slave_emergency: bool,
}

/// Messzeit, Prüfschwelle und erkannte Leistungsgrenze je WR.
struct SplitTrack {
    t_mono: f64,
    probe_w: f64,
    m_lim: LimInfo,
    s_lim: LimInfo,
}

/// Ergebnis des Slave-Schreibens im Split.
struct SlaveWrite {
    eff_master_w: f64,
    eff_slave_w: f64,
    fell_back: bool,
    wrote: bool,
    readback: Option<Dev>,
    fallback_log: Option<(String, Value)>,
}

/// Alles, was der Master-Schreibschritt und die Zustandsführung aus dem Split-Takt brauchen.
struct SplitWrite<'a> {
    decision: &'a Decision,
    reason: &'a str,
    opts: &'a EmsOptions,
    gap: bool,
    t: i64,
    cmd: &'static str,
    direction: &'static str,
    t_mono: f64,
    strategy: String,
    master_decision: Decision,
    eff_master_w: f64,
    eff_slave_w: f64,
    shown_transfer_w: f64,
    slave_fell_back: bool,
    slave_wrote: bool,
    slave_emergency: bool,
    slave_uncommanded: bool,
    skip_or_fell: bool,
    slave_readback: Option<Dev>,
    split_detail: Value,
}

impl SplitWrite<'_> {
    /// Beurteilt wird der Wert, der AM GERÄT steht.
    fn commanded_with(&self, master_dev: Option<&Dev>) -> SplitLast {
        let wanted = cmd_by_name(self.cmd);
        let cmd = self.cmd;
        let dev_share_w = |dev: Option<&Dev>, fallback_w: f64| -> f64 {
            if cmd != "charge" && cmd != "discharge" {
                return 0.0;
            }
            let Some(dev) = dev else { return fallback_w };
            if Some(dev.cmd) == wanted { f64::from(dev.power_w).max(0.0) } else { 0.0 }
        };
        SplitLast {
            direction: self.direction,
            master_w: dev_share_w(master_dev, self.eff_master_w),
            slave_w: if self.skip_or_fell { 0.0 } else { dev_share_w(self.slave_readback.as_ref(), self.eff_slave_w) },
            at: self.t,
            mono: self.t_mono,
        }
    }

    fn st_decision(&self, d: &Decision) -> StDecision {
        StDecision::new(d.clone(), self.t).with("trigger", Value::from(self.reason)).with("split", self.split_detail.clone())
    }
}

/// Grenzen, Ladestände und Höchstleistung je WR für den Split (Punkt 1) aus Konfiguration, Zustand und Entscheidung.
fn split_limits(cfg: &Value, state: &Value, decision: &Decision, second: &SecondTel) -> SplitLimits {
    let opt_master = at(cfg, &["optimizer"]).cloned().unwrap_or(Value::Null);
    let si = at(cfg, &["sungrow", "secondInverter"]).cloned().unwrap_or(Value::Null);
    let second_cfg = resolve_second_inverter(cfg);
    let vic = state.get("victron").cloned().unwrap_or(Value::Null);
    let master_dev = vic.get("device").filter(|d| d.is_object()).cloned().unwrap_or(json!({}));
    let slave_dev = state.get("sungrowSecond").filter(|d| d.is_object()).cloned().unwrap_or(json!({}));
    let master_bdc = or_null(master_dev.get("bdcRatedW"));
    let charge = decision.command == Some("charge");
    let floor = num_default(opt_master.get("hardFloorSocPct"), 5.0);
    let max_soc = num_default(opt_master.get("maxSocPct"), 100.0);
    let md = |k: &str| nv(master_dev.get(k));
    let sd = |k: &str| nv(slave_dev.get(k));
    let master_soc_raw = match vic.get("sungrowMasterSocPct") {
        None | Some(Value::Null) => vic.get("soc"),
        x => x,
    };
    let master_soc = sungrow_real_soc_pct(nv(master_soc_raw), md("minSocPctDevice"), md("maxSocPctDevice"));
    let slave_soc = sungrow_real_soc_pct(second.soc_pct, sd("minSocPctDevice"), sd("maxSocPctDevice"));
    let buffer = crate::sungrow::sungrow_soc_floor_buffer_pct(cfg);
    let master_floor_pct = sungrow_discharge_floor_pct(floor, md("minSocPctDevice"), Some(buffer));
    let slave_floor_pct = sungrow_discharge_floor_pct(floor, sd("minSocPctDevice"), Some(buffer));
    let master_ceil_pct = sungrow_charge_ceil_pct(max_soc, md("maxSocPctDevice"));
    let slave_ceil_pct = sungrow_charge_ceil_pct(max_soc, sd("maxSocPctDevice"));
    // M37: unsicherer Ladestand → dieser WR bekommt keinen Anteil.
    let master_soc_uncertain = truthy(at(&vic, &["sungrowSocUncertain", "master"]));
    let slave_soc_uncertain = second.soc_uncertain;
    let (fk, dk) = if charge { ("maxChargeW", "maxChargeWDevice") } else { ("maxDischargeW", "maxDischargeWDevice") };
    let master_max = if master_soc_uncertain { 0.0 } else { sungrow_effective_power_w(nv(opt_master.get(fk)), md(dk), master_bdc) };
    let slave_emergency = second.emergency_charge;
    let slave_max =
        if slave_emergency || slave_soc_uncertain { 0.0 } else { sungrow_effective_power_w(nv(si.get(fk)), sd(dk), second.bdc_rated_w) };
    let strategy = if charge { second_cfg.strategy_charge.clone() } else { second_cfg.strategy_discharge.clone() };
    let direction: &'static str = if charge { "charge" } else { "discharge" };
    SplitLimits {
        opt_master,
        si,
        vic,
        strategy,
        ratio_master_pct: second_cfg.ratio_master_pct,
        charge,
        direction,
        master_soc,
        slave_soc,
        master_floor_pct,
        slave_floor_pct,
        master_ceil_pct,
        slave_ceil_pct,
        master_max,
        slave_max,
        slave_emergency,
    }
}

/// Platz, den ein WR über seinen Anteil hinaus noch liefern kann (Obergrenze: erkannte Leistungsgrenze plus Prüfschwelle).
fn room_of(probe_w: f64, lim: LimInfo, max_w: f64, base_w: f64) -> f64 {
    ((if lim.limited { max_w.min(lim.limit_w + probe_w) } else { max_w }) - base_w).max(0.0)
}
