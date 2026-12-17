//! Der Netz-Sollwert-Regler `decideEmsCommand` aus `services/inverter/sungrow.js:314` @84694cce.
//!
//! Gemeinsam für die Akku-Kerne (`dvhub-actuators`: battery-core, Regler-Rahmen) und den Sungrow-EMS (`dvhub-sungrow`);
//! reine Logik, darum hier in `dvhub-control`. Übersetzung Zeile für Zeile aus `dvhub-actuators`.

use serde_json::Value;

/// JS-Zahl als JSON: ganze Zahlen als Ganzzahl, nicht endliche/`-0` wie die Aufzeichnung (`{"$num": …}`).
use dvhub_types::jsvalue::num_aufzeichnung as num;

fn obj(pairs: impl IntoIterator<Item = (&'static str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

/// Eingaben (`undefined`/`null` = `None`).
#[derive(Debug, Clone, Default)]
pub struct EmsInput {
    pub setpoint_w: Option<f64>,
    pub grid_import_w: Option<f64>,
    pub battery_w: Option<f64>,
    pub pv_w: Option<f64>,
    pub load_w: Option<f64>,
    /// `Number(maxChargeW)`; `None` = `undefined`/`null`.
    pub max_charge_w: Option<f64>,
    pub max_discharge_w: Option<f64>,
    pub band_w: f64,
    pub gain: f64,
    pub min_power_w: f64,
    pub no_grid_charge: bool,
    pub forced: bool,
    pub soc_pct: Option<f64>,
    pub floor_soc_pct: Option<f64>,
    pub no_charge: bool,
    pub discharge_load_only: bool,
}

impl EmsInput {
    pub fn new() -> Self {
        Self { band_w: 300.0, gain: 0.7, min_power_w: 50.0, ..Self::default() }
    }
}

/// Befehl des Reglers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmsCommand {
    Charge,
    Discharge,
    Stop,
}

impl EmsCommand {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Charge => "charge",
            Self::Discharge => "discharge",
            Self::Stop => "stop",
        }
    }
}

/// Ergebnis: `{ mode: 'self', reason }` bzw. `{ mode: 'forced', command, powerW, reason }`.
#[derive(Debug, Clone, PartialEq)]
pub enum EmsDecision {
    SelfMode { reason: &'static str },
    Forced { command: EmsCommand, power_w: f64, reason: &'static str },
}

impl EmsDecision {
    pub fn reason(&self) -> &'static str {
        match self {
            Self::SelfMode { reason } | Self::Forced { reason, .. } => reason,
        }
    }
    pub fn to_value(&self) -> Value {
        match self {
            Self::SelfMode { reason } => obj([("mode", "self".into()), ("reason", (*reason).into())]),
            Self::Forced { command, power_w, reason } => obj([
                ("mode", "forced".into()),
                ("command", command.as_str().into()),
                ("powerW", num(*power_w)),
                ("reason", (*reason).into()),
            ]),
        }
    }
}

use dvhub_types::js::nan_to_zero as or0;

/// `decideEmsCommand(...)`.
pub fn decide_ems_command(i: &EmsInput) -> EmsDecision {
    let fin = |v: Option<f64>| v.is_some_and(f64::is_finite);
    let Some(s) = i.setpoint_w.filter(|x| x.is_finite()) else {
        return EmsDecision::SelfMode { reason: "no_setpoint" };
    };
    if !i.forced && s.abs() <= or0(i.band_w).max(0.0) {
        return EmsDecision::SelfMode { reason: "band" };
    }
    let (Some(grid), Some(bat)) = (i.grid_import_w.filter(|x| x.is_finite()), i.battery_w.filter(|x| x.is_finite())) else {
        return EmsDecision::SelfMode { reason: "telemetry_missing" };
    };
    let max_c = i.max_charge_w.unwrap_or(f64::NAN);
    let max_d = i.max_discharge_w.unwrap_or(f64::NAN);
    if max_c.is_nan() || max_c <= 0.0 || max_d.is_nan() || max_d <= 0.0 {
        return EmsDecision::SelfMode { reason: "power_limit_unknown" };
    }
    let g = if i.gain.is_nan() || i.gain == 0.0 { 0.7 } else { i.gain };
    let k = g.clamp(0.1, 1.0);
    let mut p = bat + k * (s - grid);
    let mut reason = "regulate";
    let below_floor = i.forced && fin(i.soc_pct) && fin(i.floor_soc_pct) && i.soc_pct < i.floor_soc_pct;
    let mut bound: Option<f64> = None;
    let surplus = || match (i.pv_w.filter(|x| x.is_finite()), i.load_w.filter(|x| x.is_finite())) {
        (Some(pv), Some(load)) => (pv - load).max(0.0),
        _ => 0.0,
    };
    if p > 0.0 && i.no_charge {
        p = 0.0;
        reason = "charge_blocked";
    } else if p > 0.0 {
        let mut b = max_c;
        if s <= 0.0 || i.no_grid_charge {
            let sp = surplus();
            b = b.min(sp);
            if p.min(max_c) > sp {
                reason = "charge_pv_only";
            }
        }
        bound = Some(b);
        p = p.min(b);
    } else if p < 0.0 {
        if below_floor {
            p = 0.0;
            reason = "discharge_floor";
        } else {
            let mut b = max_d;
            if s >= 0.0 || i.discharge_load_only {
                let net_load = match (i.pv_w.filter(|x| x.is_finite()), i.load_w.filter(|x| x.is_finite())) {
                    (Some(pv), Some(load)) => (load - pv).max(0.0),
                    _ => 0.0,
                };
                b = b.min(net_load);
                if (-p).min(max_d) > net_load {
                    reason = "discharge_load_only";
                }
            }
            bound = Some(b);
            p = p.max(-b);
        }
    }
    let q = p.abs() / 10.0;
    let mut power_w = dvhub_types::js::math_round(q) * 10.0;
    if bound.is_some_and(|b| power_w > b) {
        power_w = q.floor() * 10.0;
    }
    let min_p = or0(i.min_power_w).max(0.0);
    if power_w < min_p {
        return EmsDecision::Forced { command: EmsCommand::Stop, power_w: 0.0, reason };
    }
    EmsDecision::Forced { command: if p > 0.0 { EmsCommand::Charge } else { EmsCommand::Discharge }, power_w, reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> EmsInput {
        EmsInput {
            setpoint_w: Some(-2000.0),
            grid_import_w: Some(0.0),
            battery_w: Some(-1500.0),
            pv_w: Some(500.0),
            load_w: Some(2000.0),
            max_charge_w: Some(8000.0),
            max_discharge_w: Some(8000.0),
            forced: true,
            band_w: 0.0,
            ..EmsInput::new()
        }
    }

    #[test]
    fn regelt_wie_sungrow() {
        // Vektor 5 (deye-lv): batteryW −1500 + 0,7·(−2000 − 0) = −2900.
        assert_eq!(
            decide_ems_command(&base()),
            EmsDecision::Forced { command: EmsCommand::Discharge, power_w: 2900.0, reason: "regulate" }
        );
    }

    #[test]
    fn band_und_fehlende_werte() {
        let mut i = base();
        i.forced = false;
        i.band_w = 300.0;
        i.setpoint_w = Some(200.0);
        assert_eq!(decide_ems_command(&i).reason(), "band");
        // Genau auf der Bandgrenze (|Sollwert| = bandW) bleibt es beim Eigenverbrauch (Node: `<=`).
        i.setpoint_w = Some(-300.0);
        assert_eq!(decide_ems_command(&i).reason(), "band");
        i.setpoint_w = Some(-301.0);
        assert_ne!(decide_ems_command(&i).reason(), "band");
        let mut i = base();
        i.grid_import_w = None;
        assert_eq!(decide_ems_command(&i).reason(), "telemetry_missing");
        let mut i = base();
        i.max_charge_w = None;
        assert_eq!(decide_ems_command(&i).reason(), "power_limit_unknown");
    }

    #[test]
    fn grenzen_boden_und_pv_laden() {
        let mut i = base();
        i.soc_pct = Some(4.0);
        i.floor_soc_pct = Some(5.0);
        assert_eq!(decide_ems_command(&i), EmsDecision::Forced { command: EmsCommand::Stop, power_w: 0.0, reason: "discharge_floor" });
        let mut i = base();
        i.setpoint_w = Some(0.0);
        i.battery_w = Some(0.0);
        i.grid_import_w = Some(-3000.0);
        i.pv_w = Some(4000.0);
        i.load_w = Some(1000.0);
        // p = 0,7·3000 = 2100, Überschuss 3000 → regulate.
        assert_eq!(decide_ems_command(&i), EmsDecision::Forced { command: EmsCommand::Charge, power_w: 2100.0, reason: "regulate" });
        i.pv_w = Some(2000.0);
        // Überschuss 1000 < 2100 → nur PV.
        assert_eq!(decide_ems_command(&i), EmsDecision::Forced { command: EmsCommand::Charge, power_w: 1000.0, reason: "charge_pv_only" });
        i.no_charge = true;
        assert_eq!(decide_ems_command(&i), EmsDecision::Forced { command: EmsCommand::Stop, power_w: 0.0, reason: "charge_blocked" });
    }

    #[test]
    fn rundung_nie_ueber_die_grenze() {
        let mut i = base();
        i.setpoint_w = Some(1.0);
        i.battery_w = Some(0.0);
        i.grid_import_w = Some(-10_000.0);
        // 1235 W: gerundet 1240 W läge über der Grenze → abgerundet 1230 W.
        i.max_charge_w = Some(1235.0);
        i.pv_w = Some(20_000.0);
        i.load_w = Some(0.0);
        assert_eq!(decide_ems_command(&i), EmsDecision::Forced { command: EmsCommand::Charge, power_w: 1230.0, reason: "regulate" });
    }
}
