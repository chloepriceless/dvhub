//! EOS-Slot → Zeitplan-Hebel (Anzeige im EOS-Fahrplan) und der live nachgeregelte Mit-Einspeise-Sollwert.
//!
//! Port von Node `co-export-setpoint.js` ([`co_export_setpoint`], `computeCoExportSetpointW`) und
//! `eos-zeitplan-map.js` ([`classify_slot`], `classifyEosSlotAction`) @ `feat/vcl-tor` 8c0f34ea, nachgezogen auf 84694cce (Akku-Halten 0affbfa5).
//!
//! Es gibt nur zwei Zeitplan-Hebel: `gridSetpointW` (Halten/Entladen) und `dcExportMode` (PV- bzw. PV+Akku-Einspeisung,
//! live nachgeregelt). Kein aktiver Lade-Hebel: „Laden“ heißt „nicht entladen, Akku lädt aus PV“ (Halten). Der
//! Sollwert ist nie positiv (kein Netzladen über diesen Weg).

use crate::js::{max as jmax, min as jmin};
use crate::power_limits::DEFAULTS;
use dvhub_types::js::math_round;

/// Unter so vielen Watt ist ein Fluss Rauschen (keine Einspeisung, kein Laden).
pub const EPS_W: f64 = 150.0;
/// Sollwert für „Halten“.
pub const HOLD_SETPOINT_W: f64 = -40.0;
/// AC-Grenze des Akkus beim Einspeisen (die der Multi selbst nicht kennt).
pub const AKKU_AC_LIMIT_W: f64 = 16_000.0;

/// `toFiniteNumber(v, fallback)`: `Number(v)` endlich → Zahl, sonst `fallback`. `None` = `undefined` (→ NaN).
fn finite_or(v: Option<f64>, fallback: f64) -> f64 {
    v.filter(|x| x.is_finite()).unwrap_or(fallback)
}

/// `Number(v) || 0`
fn or0(v: Option<f64>) -> f64 {
    crate::js::or_zero(v.unwrap_or(f64::NAN))
}

/// `Math.round(x)`, dann Vorzeichen umdrehen ohne −0 (Node `x === 0 ? 0 : -x`).
fn neg(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { -x }
}

/// Eingänge von `computeCoExportSetpointW`. Zahlen schon nach `Number()` gewandelt; `None` = `undefined` (Vorgabe).
/// `soc_pct`/`stop_soc_pct`: `None` = `null`/`undefined` (Boden aus).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CoExportInput {
    /// Live-PV (W, AC gesamt)
    pub pv_w: Option<f64>,
    /// Akku-Anteil oben drauf (W); Vorgabe 0
    pub battery_export_w: Option<f64>,
    pub soc_pct: Option<f64>,
    pub stop_soc_pct: Option<f64>,
    /// Eigenverbrauchs-Puffer; Vorgabe 100 W
    pub buffer_w: Option<f64>,
    /// Vorgabe 16 000 W
    pub akku_ac_limit_w: Option<f64>,
    /// Vorgabe `inverterMaxPowerW` der Leistungsgrenzen (10 000 W)
    pub connection_limit_w: Option<f64>,
}

/// Grund des Mit-Einspeise-Sollwerts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoExportReason {
    CoExport,
    SocFloorPvOnly,
    AkkuAcClamp,
    ConnectionClamp,
}

impl CoExportReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CoExport => "co_export",
            Self::SocFloorPvOnly => "soc_floor_pv_only",
            Self::AkkuAcClamp => "akku_ac_clamp",
            Self::ConnectionClamp => "connection_clamp",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CoExport {
    /// ≤ 0
    pub grid_setpoint_w: f64,
    pub battery_share_w: f64,
    pub export_w: f64,
    pub reason: CoExportReason,
}

/// Live PV + Akku zusammen einspeisen: Akku-Anteil auf die AC-Grenze, Gesamt auf den Netzanschluss (Akku zuerst
/// gekürzt, PV hat Vorrang), am/unter dem Slot-Boden nur PV. Ergebnis nie positiv. Node `computeCoExportSetpointW`.
pub fn co_export_setpoint(p: &CoExportInput) -> CoExport {
    let pv = jmax(0.0, finite_or(p.pv_w, 0.0));
    let buffer = jmax(0.0, finite_or(Some(p.buffer_w.unwrap_or(100.0)), 0.0));
    let akku_cap = jmax(0.0, finite_or(Some(p.akku_ac_limit_w.unwrap_or(AKKU_AC_LIMIT_W)), AKKU_AC_LIMIT_W));
    let conn_default = DEFAULTS.inverter_max_power_w;
    let conn_cap = jmax(0.0, finite_or(Some(p.connection_limit_w.unwrap_or(conn_default)), conn_default));
    let mut share = jmax(0.0, finite_or(Some(p.battery_export_w.unwrap_or(0.0)), 0.0));
    let mut reason = CoExportReason::CoExport;
    let soc = p.soc_pct.map_or(f64::NAN, |x| finite_or(Some(x), f64::NAN));
    let floor = p.stop_soc_pct.map_or(f64::NAN, |x| finite_or(Some(x), f64::NAN));
    if soc.is_finite() && floor.is_finite() && soc <= floor {
        share = 0.0;
        reason = CoExportReason::SocFloorPvOnly;
    }
    if share > akku_cap {
        share = akku_cap;
        reason = CoExportReason::AkkuAcClamp;
    }
    let mut export_w = pv + share - buffer;
    if export_w > conn_cap {
        let overshoot = export_w - conn_cap;
        share = jmax(0.0, share - overshoot);
        export_w = pv + share - buffer;
        if export_w > conn_cap {
            export_w = conn_cap;
        }
        reason = CoExportReason::ConnectionClamp;
    }
    export_w = jmax(0.0, export_w);
    let rounded = math_round(export_w);
    CoExport { grid_setpoint_w: neg(rounded), battery_share_w: math_round(share), export_w: rounded, reason }
}

/// Eingänge von `classifyEosSlotAction` (Leistungen in W je Slot). `None` = `undefined` (Vorgabe); Zahlen schon nach
/// `Number()` gewandelt (`null` → 0), außer `load_w`/`soc_pct`/`stop_soc_pct`, wo `null` wie fehlend zählt.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SlotInput {
    pub pv_w: Option<f64>,
    pub feedin_w: Option<f64>,
    /// EOS-Hauslast; `None` = altes Verhalten (kein „Akku lädt + Überschuss“)
    pub load_w: Option<f64>,
    /// Lade-Erkennung; Vorgabe 300 W
    pub band_w: Option<f64>,
    pub import_w: Option<f64>,
    /// `genetic_discharge_allowed_factor > 0` (JS-Wahrheitswert)
    pub discharge_allowed: bool,
    pub dc_charge_factor: Option<f64>,
    pub soc_pct: Option<f64>,
    pub stop_soc_pct: Option<f64>,
    pub buffer_w: Option<f64>,
    pub akku_ac_limit_w: Option<f64>,
    pub connection_limit_w: Option<f64>,
    /// EOS hält den Akku (Entladen verboten, kein Netzladen; Node `batteryHold === true`)
    pub battery_hold: bool,
}

/// Aktion eines Slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotAction {
    CoExport,
    BatteryExport,
    PvChargeExport,
    PvExport,
    Charge,
    /// Echtes Akku-Halten (Node 24.11.2026, 0affbfa5): Akku steht, das Netz deckt die Last
    BatteryHold,
    GridDraw,
    /// Eigenverbrauch (Akku bzw. PV deckt das Haus); ID `hold` bleibt für ältere Oberflächen
    Hold,
}

impl SlotAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CoExport => "co_export",
            Self::BatteryExport => "battery_export",
            Self::PvChargeExport => "pv_charge_export",
            Self::PvExport => "pv_export",
            Self::Charge => "charge",
            Self::BatteryHold => "battery_hold",
            Self::GridDraw => "grid_draw",
            Self::Hold => "hold",
        }
    }

    /// Beschriftung im EOS-Fahrplan. `BatteryHold` hängt am Netzbezug: siehe [`SlotPlan::label`].
    pub fn label(self) -> &'static str {
        match self {
            Self::CoExport => "PV+Akku einspeisen",
            Self::BatteryExport => "Akku einspeisen",
            Self::PvChargeExport => "Akku lädt + Überschuss einspeisen",
            Self::PvExport => "PV-Überschuss einspeisen",
            Self::Charge => "Akku lädt (PV)",
            Self::BatteryHold => "Akku halten",
            Self::GridDraw => "Netzbezug",
            Self::Hold => "Eigenverbrauch",
        }
    }

    /// Zeitplan-Hebel: `dcExportMode` oder `gridSetpointW`.
    pub fn target(self) -> &'static str {
        match self {
            Self::CoExport | Self::PvChargeExport | Self::PvExport => "dcExportMode",
            _ => "gridSetpointW",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotPlan {
    pub action: SlotAction,
    /// Beschriftung (wie [`SlotAction::label`], beim Akku-Halten mit Netzbezug „Akku halten (Netz deckt Last)“)
    pub label: &'static str,
    pub battery_export_w: f64,
    pub grid_setpoint_w: f64,
}

/// Einen EOS-Slot einem Zeitplan-Hebel zuordnen (nur Anzeige). Node `classifyEosSlotAction`.
pub fn classify_slot(p: &SlotInput) -> SlotPlan {
    let pv = jmax(0.0, or0(Some(p.pv_w.unwrap_or(0.0))));
    let feedin = jmax(0.0, or0(Some(p.feedin_w.unwrap_or(0.0))));
    let imp = jmax(0.0, or0(Some(p.import_w.unwrap_or(0.0))));
    let charging = or0(Some(p.dc_charge_factor.unwrap_or(0.0))) > 0.0;
    let battery_share = jmax(0.0, feedin - pv);
    let pv_present = pv > EPS_W;
    let buffer = p.buffer_w.unwrap_or(100.0);
    let akku = p.akku_ac_limit_w.unwrap_or(AKKU_AC_LIMIT_W);
    let conn = p.connection_limit_w.unwrap_or(DEFAULTS.inverter_max_power_w);
    let plan = |action: SlotAction, battery_export_w, grid_setpoint_w| SlotPlan {
        action,
        label: action.label(),
        battery_export_w,
        grid_setpoint_w,
    };

    if p.discharge_allowed && feedin > EPS_W && battery_share > EPS_W {
        if pv_present {
            let co = co_export_setpoint(&CoExportInput {
                pv_w: Some(pv),
                battery_export_w: Some(battery_share),
                soc_pct: p.soc_pct,
                stop_soc_pct: p.stop_soc_pct,
                buffer_w: p.buffer_w,
                akku_ac_limit_w: p.akku_ac_limit_w,
                connection_limit_w: p.connection_limit_w,
            });
            return plan(SlotAction::CoExport, co.battery_share_w, co.grid_setpoint_w);
        }
        // Keine PV → reine Akku-Entladung ins Netz über einen negativen Sollwert, Anteil auf die AC-Grenze.
        let mut share = jmin(battery_share, akku);
        if share > conn {
            share = conn;
        }
        let export_w = math_round(share);
        return plan(SlotAction::BatteryExport, export_w, neg(export_w));
    }
    if feedin > EPS_W {
        // EOS lädt im selben Überschuss-Slot aus PV (PV − Last − Einspeisung über dem Band): zeigen, was die Box tut.
        if let Some(load) = p.load_w {
            let load = jmax(0.0, crate::js::or_zero(load));
            let charge_reserve = jmax(0.0, pv - load - feedin);
            if charge_reserve > p.band_w.unwrap_or(300.0) {
                let export_w = jmax(0.0, math_round(feedin - buffer));
                return plan(SlotAction::PvChargeExport, 0.0, neg(export_w));
            }
        }
        let export_w = jmax(0.0, math_round(pv - buffer));
        return plan(SlotAction::PvExport, 0.0, neg(export_w));
    }
    // Nur mit fließender PV „Akku lädt“ (T-0118: nachts lässt der GA das Lade-Gen an, es lädt aber nichts).
    if charging && pv_present {
        return plan(SlotAction::Charge, 0.0, HOLD_SETPOINT_W);
    }
    // Echtes Akku-Halten (Node 24.11.2026): Entladen verboten, kein Netzladen – der Akku steht, das Netz deckt die Last.
    if p.battery_hold {
        let mut r = plan(SlotAction::BatteryHold, 0.0, HOLD_SETPOINT_W);
        if imp > EPS_W {
            r.label = "Akku halten (Netz deckt Last)";
        }
        return r;
    }
    if imp > EPS_W {
        return plan(SlotAction::GridDraw, 0.0, HOLD_SETPOINT_W);
    }
    plan(SlotAction::Hold, 0.0, HOLD_SETPOINT_W)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Node test/eos-zeitplan-map.test.js: Grenzen der Hebel, die die Vektoren nicht genau treffen.
    #[test]
    fn grenzen_bei_150_w_und_band() {
        let slot = |pv: f64, feedin: f64| SlotInput { pv_w: Some(pv), feedin_w: Some(feedin), ..Default::default() };
        assert_eq!(classify_slot(&slot(0.0, 150.0)).action, SlotAction::Hold, "150 W sind noch Rauschen");
        assert_eq!(classify_slot(&slot(0.0, 150.1)).action, SlotAction::PvExport);
        let mut s = slot(2000.0, 1000.0);
        s.load_w = Some(700.0);
        assert_eq!(classify_slot(&s).action, SlotAction::PvExport, "Reserve 300 W = Band → kein Laden");
        s.load_w = Some(699.0);
        let p = classify_slot(&s);
        assert_eq!((p.action, p.grid_setpoint_w), (SlotAction::PvChargeExport, -900.0));
        let charge = SlotInput { pv_w: Some(150.0), dc_charge_factor: Some(1.0), ..Default::default() };
        assert_eq!(classify_slot(&charge).action, SlotAction::Hold, "ohne PV über 150 W kein „Akku lädt“");
        assert_eq!(classify_slot(&SlotInput::default()).label, "Eigenverbrauch", "Durchfallen heißt nicht „Halten“");
    }

    // Node 0affbfa5 (24.11.2026): echtes Akku-Halten eigens benannt, Netzbezug-Schwelle 150 W wie überall.
    #[test]
    fn akku_halten_eigens_benannt() {
        let hold = |imp: f64| SlotInput { import_w: Some(imp), battery_hold: true, ..Default::default() };
        let p = classify_slot(&hold(150.0));
        assert_eq!((p.action.as_str(), p.label, p.grid_setpoint_w), ("battery_hold", "Akku halten", HOLD_SETPOINT_W));
        assert_eq!(classify_slot(&hold(150.1)).label, "Akku halten (Netz deckt Last)");
        // PV-Laden geht vor dem Halten (Reihenfolge wie Node)
        let mut s = hold(0.0);
        (s.pv_w, s.dc_charge_factor) = (Some(500.0), Some(1.0));
        assert_eq!(classify_slot(&s).action, SlotAction::Charge);
    }

    #[test]
    fn mit_einspeisung_nie_positiv_und_ohne_minus_null() {
        let r = co_export_setpoint(&CoExportInput { pv_w: Some(50.0), ..Default::default() });
        assert_eq!((r.grid_setpoint_w.to_bits(), r.export_w), (0.0f64.to_bits(), 0.0));
        let r = co_export_setpoint(&CoExportInput {
            pv_w: Some(12_000.0),
            battery_export_w: Some(5_000.0),
            connection_limit_w: Some(10_000.0),
            ..Default::default()
        });
        assert_eq!((r.grid_setpoint_w, r.battery_share_w, r.reason), (-10_000.0, 0.0, CoExportReason::ConnectionClamp));
        // SoC genau am Boden → nur PV; `null` (fehlend) ist kein 0-%-Boden
        let at_floor = CoExportInput {
            pv_w: Some(1000.0),
            battery_export_w: Some(500.0),
            soc_pct: Some(5.0),
            stop_soc_pct: Some(5.0),
            ..Default::default()
        };
        assert_eq!(co_export_setpoint(&at_floor).reason, CoExportReason::SocFloorPvOnly);
        let no_soc = CoExportInput { soc_pct: None, stop_soc_pct: Some(5.0), ..at_floor };
        assert_eq!(co_export_setpoint(&no_soc).reason, CoExportReason::CoExport);
    }
}
