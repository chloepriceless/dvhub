//! Regler der zweiten Victron-GX am selben Netzanschluss: Port von Node `services/multi-gx/follower-controller.js`
//! @84694cce.
//!
//! Die Hauptanlage regelt das Netz, die zweite nur ihren Anteil an der gemeinsamen Akkuleistung (gemittelt, mit
//! Totband, Rampe und halber Abweichung je Takt). Der Anteil folgt der nutzbaren Energie beider Akkus. Vorzeichen:
//! + = Laden/Bezug, − = Entladen/Einspeisen; ganze Watt, kein −0. `nowMs` ist eine monotone Uhr.

use dvhub_config::js::{num, prop, to_js_string, to_number};
use dvhub_types::js::{math_round, to_fixed};
use serde_json::{Value, json};

pub const DEFAULT_RAMP_W_PER_S: f64 = 200.0;
pub const DEFAULT_DEADBAND_W: f64 = 300.0;
pub const DEFAULT_GAIN: f64 = 0.5;
pub const DEFAULT_FILTER_S: f64 = 30.0;
const LEASH_W: f64 = 1000.0;

/// Node `power(value, name)`: Zahl oder nicht-leerer Text ≥ 0, sonst Fehler.
fn power(v: Option<&Value>, name: &str) -> Result<f64, String> {
    let n = match v {
        Some(Value::Number(x)) => x.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) if !s.trim().is_empty() => to_number(v),
        _ => f64::NAN,
    };
    if !n.is_finite() || n < 0.0 {
        let shown = match v {
            None => "undefined".to_string(),
            x => to_js_string(x),
        };
        return Err(format!("multi-gx: {name} muss eine Zahl >= 0 sein (ist {shown})"));
    }
    Ok(n)
}

/// Node `nonNeg(value, fallback)`.
fn non_neg(v: Option<&Value>, fallback: f64) -> f64 {
    let n = to_number(v);
    if v.is_some_and(|x| !x.is_null()) && n.is_finite() && n >= 0.0 { n } else { fallback }
}

/// Node `watt(v)`: gerundet, ohne −0.
fn watt(v: f64) -> f64 {
    let r = math_round(v);
    if r == 0.0 { 0.0 } else { r }
}

/// Node `finite` dieser Datei (`v != null && Number.isFinite(Number(v))` – `''` zählt als 0).
fn finite(v: Option<&Value>) -> bool {
    v.is_some_and(|x| !x.is_null()) && to_number(v).is_finite()
}

/// Nutzbare Energie einer Seite (Wh): Entladen über Min-SoC, Laden bis Max-SoC; `None` ohne Angaben.
fn usable_wh(side: Option<&Value>, charging: bool) -> Option<f64> {
    let g = |k: &str| prop(side, k);
    if !dvhub_config::js::truthy(side) || !finite(g("socPct")) || !finite(g("capacityWh")) {
        return None;
    }
    let soc = to_number(g("socPct"));
    let min = if finite(g("minSocPct")) { to_number(g("minSocPct")) } else { 0.0 };
    let max = if finite(g("maxSocPct")) { to_number(g("maxSocPct")) } else { 100.0 };
    let pct = if charging { max - soc } else { soc - min };
    Some(pct.max(0.0) / 100.0 * to_number(g("capacityWh")))
}

/// Wirksame Einstellungen (Node `controller.config`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FollowerConfig {
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub ramp_w_per_s: f64,
    pub deadband_w: f64,
    pub gain: f64,
    pub filter_s: f64,
}

impl FollowerConfig {
    pub fn to_json(&self) -> Value {
        json!({"maxChargeW": num(self.max_charge_w), "maxDischargeW": num(self.max_discharge_w),
            "rampWPerS": num(self.ramp_w_per_s), "deadbandW": num(self.deadband_w), "gain": num(self.gain), "filterS": num(self.filter_s)})
    }
}

/// Regler (Node `createFollowerController`).
#[derive(Debug, Clone)]
pub struct FollowerController {
    pub config: FollowerConfig,
    setpoint: f64,
    last_ms: Option<f64>,
    total_avg: Option<f64>,
    last: Option<Value>,
}

impl FollowerController {
    /// `Err` wie Node `TypeError` (Lade-/Entladeleistung fehlt oder < 0).
    pub fn new(config: &Value) -> Result<Self, String> {
        let c = Some(config);
        let max_charge_w = power(prop(c, "maxChargeW"), "maxChargeW")?;
        let max_discharge_w = power(prop(c, "maxDischargeW"), "maxDischargeW")?;
        let ramp_raw = non_neg(prop(c, "rampWPerS"), DEFAULT_RAMP_W_PER_S);
        let gain_raw = non_neg(prop(c, "gain"), DEFAULT_GAIN);
        Ok(Self {
            config: FollowerConfig {
                max_charge_w,
                max_discharge_w,
                ramp_w_per_s: if ramp_raw > 0.0 { ramp_raw } else { DEFAULT_RAMP_W_PER_S },
                deadband_w: non_neg(prop(c, "deadbandW"), DEFAULT_DEADBAND_W),
                gain: if gain_raw > 0.0 && gain_raw <= 1.0 { gain_raw } else { DEFAULT_GAIN },
                filter_s: non_neg(prop(c, "filterS"), DEFAULT_FILTER_S),
            },
            setpoint: 0.0,
            last_ms: None,
            total_avg: None,
            last: None,
        })
    }

    fn out(&mut self, reason: &str, desired: f64, weight: Option<f64>) -> Value {
        let setpoint_w = watt(self.setpoint);
        if setpoint_w == 0.0 {
            self.setpoint = 0.0;
        }
        let last = json!({
            "setpointW": num(setpoint_w),
            "desiredFollowerBatteryW": num(watt(desired)),
            "followerWeightPct": weight.map_or(Value::Null, |w| num(to_fixed(w * 100.0, 1).parse().unwrap_or(f64::NAN))),
            "totalBatteryW": self.total_avg.map_or(Value::Null, |t| num(watt(t))),
            "reason": reason,
        });
        self.last = Some(last.clone());
        last
    }

    fn ramp_toward(&mut self, target: f64, dt_s: f64) {
        let max = self.config.ramp_w_per_s * dt_s;
        self.setpoint += (target - self.setpoint).clamp(-max, max);
    }

    /// Ein Regeltakt (Node `tick(input)`).
    pub fn tick(&mut self, input: &Value) -> Value {
        let i = Some(input);
        let g = |k: &str| prop(i, k);
        let c = self.config;
        let now_ms = to_number(g("nowMs"));
        let mut dt_s = 0.0;
        if now_ms.is_finite() {
            dt_s = self.last_ms.map_or(0.0, |l| ((now_ms - l) / 1000.0).max(0.0));
            self.last_ms = Some(now_ms);
        }
        if g("online") == Some(&Value::Bool(false)) {
            self.setpoint = 0.0;
            self.total_avg = None;
            return self.out("follower_offline", 0.0, None);
        }
        if g("stop") == Some(&Value::Bool(true)) {
            self.setpoint = 0.0;
            return self.out("stop", 0.0, None);
        }
        let export_blocked = g("exportBlocked") == Some(&Value::Bool(true));
        if !finite(g("primaryBatteryW")) || !finite(g("followerBatteryW")) {
            self.ramp_toward(0.0, dt_s);
            if export_blocked {
                self.setpoint = self.setpoint.max(0.0);
            }
            return self.out("no_data", 0.0, None);
        }
        let follower_w = to_number(g("followerBatteryW"));
        let unmet_w = if finite(g("unmetW")) { to_number(g("unmetW")) } else { 0.0 };
        let total_w = to_number(g("primaryBatteryW")) + follower_w - unmet_w;
        let ac_in_w = finite(g("followerAcInW")).then(|| to_number(g("followerAcInW")));
        let local_load_w = ac_in_w.map_or(0.0, |a| (a - follower_w).max(0.0));
        let avg = match self.total_avg {
            Some(t) if c.filter_s != 0.0 => t + (total_w - t) * (1.0 - (-dt_s / c.filter_s).exp()),
            _ => total_w,
        };
        self.total_avg = Some(avg);

        let charging = avg > 0.0;
        let f = usable_wh(g("follower"), charging);
        let p = usable_wh(g("primary"), charging);
        let weight = match (f, p) {
            (Some(f), Some(p)) if f + p > 0.0 => f / (f + p),
            _ => 0.0,
        };
        let mut share = avg * weight;
        let primary = g("primary");
        let p_dis = finite(prop(primary, "maxDischargeW")).then(|| to_number(prop(primary, "maxDischargeW")));
        let p_ch = finite(prop(primary, "maxChargeW")).then(|| to_number(prop(primary, "maxChargeW")));
        if avg < 0.0
            && let Some(d) = p_dis
        {
            share = share.min(avg + d);
        }
        if avg > 0.0
            && let Some(ch) = p_ch
        {
            share = share.max(avg - ch);
        }
        let f_pos = f.is_some_and(|f| f > 0.0);
        if share < 0.0 && !f_pos {
            share = 0.0;
        }
        if share > 0.0 && !f_pos {
            share = 0.0;
        }
        let desired = share.min(c.max_charge_w).max(-c.max_discharge_w);

        let mut reason = "ok";
        let err = desired - follower_w;
        if err.abs() < c.deadband_w {
            reason = "deadband";
        } else if dt_s > 0.0 {
            let max = c.ramp_w_per_s * dt_s;
            self.setpoint += (err * c.gain).min(max).max(-max);
            reason = "follow";
        }
        if let Some(a) = ac_in_w {
            let leash = LEASH_W.max(2.0 * c.deadband_w);
            self.setpoint = self.setpoint.min(a + leash).max(a - leash);
        }
        self.setpoint = self.setpoint.min(c.max_charge_w + local_load_w).max(-c.max_discharge_w);
        if export_blocked {
            if self.setpoint < 0.0 {
                self.setpoint = 0.0;
            }
            reason = "export_blocked";
        }
        self.out(reason, desired, Some(weight))
    }

    pub fn reset(&mut self) {
        self.setpoint = 0.0;
        self.last_ms = None;
        self.total_avg = None;
        self.last = None;
    }

    /// Letztes Ergebnis (Node `status()`).
    pub fn status(&self) -> Value {
        self.last.clone().unwrap_or(Value::Null)
    }
}
