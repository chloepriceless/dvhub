//! Physische Leistungsgrenzen der Anlage – eine Quelle der Wahrheit (T-0126).
//!
//! Port von Node `services/power-limits.js` (`getPowerLimits`) @ `feat/vcl-tor` 8c0f34ea. Dieselbe Größe steht heute
//! an mehreren Stellen der Config (`optimizer.*`, `schedule.smallMarketAutomation.*`, `schedule.*`) mit
//! unterschiedlichen Einheiten und Vorzeichen. Je Feld gilt: kanonisch `system.power.<feld>` → Altwerte in fester
//! Reihenfolge → Vorgabe; jedes Feld meldet seine Herkunft.
//!
//! Regeln (nach Gegenprüfung): Leistungsgrenzen sind **positive Beträge** (W), das Vorzeichen setzt erst der
//! Schreibpfad; DC-Akku, AC-ESS, Wechselrichter, Netzanschluss und Ladestrom (A) bleiben getrennt; Wirkungsgrade
//! Round-Trip (EOS) und Wechselrichter (Kleine Marktautomatik) werden nie zusammengelegt.
//!
//! Eingabe ist die **effektive** Config als JSON ([`dvhub_config::EffectiveConfig`]); Zahlen werden wie in JS mit
//! `Number(v)` gelesen (auch `null` → 0, `""` → 0 – genau wie Node).

use dvhub_config::EffectiveConfig;
use dvhub_config::js::to_number;
use dvhub_types::js::math_round;
use serde_json::Value;

/// Herkunft eines Werts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    /// `system.power.<feld>`
    Canonical,
    /// ein Altwert (`optimizer.*`, `schedule.*`)
    Legacy,
    /// Vorgabe ([`DEFAULTS`])
    Default,
}

impl LimitSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Canonical => "canonical",
            Self::Legacy => "legacy",
            Self::Default => "default",
        }
    }
}

/// Ein aufgelöstes Feld.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resolved {
    pub value: f64,
    pub source: LimitSource,
}

/// Dokumentierte Vorgaben (Node `POWER_LIMIT_DEFAULTS`); gelten nur für eine unkonfigurierte Kiste.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Defaults {
    pub battery_nominal_voltage_v: f64,
    pub battery_capacity_wh: f64,
    pub battery_max_discharge_dc_w: f64,
    pub battery_max_charge_w: f64,
    pub battery_max_charge_current_a: f64,
    pub ess_max_discharge_ac_w: f64,
    pub inverter_max_power_w: f64,
    pub grid_connection_export_limit_w: f64,
    pub round_trip_efficiency_pct: f64,
    pub inverter_efficiency_pct: f64,
    pub hard_floor_soc_pct: f64,
    pub max_soc_pct: f64,
}

pub const DEFAULTS: Defaults = Defaults {
    battery_nominal_voltage_v: 55.2,
    battery_capacity_wh: 10000.0,
    battery_max_discharge_dc_w: 20000.0,
    battery_max_charge_w: 5000.0,
    battery_max_charge_current_a: 350.0,
    ess_max_discharge_ac_w: 0.0,
    inverter_max_power_w: 10000.0,
    grid_connection_export_limit_w: 0.0,
    round_trip_efficiency_pct: 88.0,
    inverter_efficiency_pct: 85.0,
    hard_floor_soc_pct: 5.0,
    max_soc_pct: 100.0,
};

/// Aufgelöste Grenzen (W / Wh / A / V / %, positive Beträge) samt Herkunft, dazu drei abgeleitete Werte.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PowerLimits {
    pub battery_nominal_voltage_v: Resolved,
    pub battery_capacity_wh: Resolved,
    pub battery_max_discharge_dc_w: Resolved,
    pub battery_max_charge_w: Resolved,
    pub battery_max_charge_current_a: Resolved,
    pub ess_max_discharge_ac_w: Resolved,
    pub inverter_max_power_w: Resolved,
    pub grid_connection_export_limit_w: Resolved,
    pub round_trip_efficiency_pct: Resolved,
    pub inverter_efficiency_pct: Resolved,
    pub hard_floor_soc_pct: Resolved,
    pub max_soc_pct: Resolved,
    /// abgeleitet: kWh auf 3 Stellen
    pub battery_capacity_kwh: f64,
    /// abgeleitet: Anteil auf 6 Stellen
    pub round_trip_efficiency_fraction: f64,
    /// abgeleitet (nur zur Information): Ladestrom × Nennspannung, gerundet
    pub battery_max_charge_current_implied_w: f64,
}

impl PowerLimits {
    /// Die zwölf aufgelösten Felder mit ihrem Node-Namen, in Node-Reihenfolge.
    pub fn fields(&self) -> [(&'static str, Resolved); 12] {
        [
            ("batteryNominalVoltageV", self.battery_nominal_voltage_v),
            ("batteryCapacityWh", self.battery_capacity_wh),
            ("batteryMaxDischargeDcW", self.battery_max_discharge_dc_w),
            ("batteryMaxChargeW", self.battery_max_charge_w),
            ("batteryMaxChargeCurrentA", self.battery_max_charge_current_a),
            ("essMaxDischargeAcW", self.ess_max_discharge_ac_w),
            ("inverterMaxPowerW", self.inverter_max_power_w),
            ("gridConnectionExportLimitW", self.grid_connection_export_limit_w),
            ("roundTripEfficiencyPct", self.round_trip_efficiency_pct),
            ("inverterEfficiencyPct", self.inverter_efficiency_pct),
            ("hardFloorSocPct", self.hard_floor_soc_pct),
            ("maxSocPct", self.max_soc_pct),
        ]
    }

    /// Die drei abgeleiteten Werte mit ihrem Node-Namen.
    pub fn derived(&self) -> [(&'static str, f64); 3] {
        [
            ("batteryCapacityKwh", self.battery_capacity_kwh),
            ("roundTripEfficiencyFraction", self.round_trip_efficiency_fraction),
            ("batteryMaxChargeCurrentImpliedW", self.battery_max_charge_current_implied_w),
        ]
    }
}

/// Node `finite(v)`: `Number(v)`, wenn endlich (auch `null` → 0).
fn finite(v: Option<&Value>) -> Option<f64> {
    Some(to_number(v)).filter(|n| n.is_finite())
}

/// Betrag (z. B. SMA speichert `maxDischargeW` negativ).
fn mag(v: Option<&Value>) -> Option<f64> {
    finite(v).map(f64::abs)
}

/// Betrag, aber 0 / leer = nicht konfiguriert.
fn positive_mag(v: Option<&Value>) -> Option<f64> {
    mag(v).filter(|n| *n > 0.0)
}

type Norm = fn(Option<&Value>) -> Option<f64>;

fn resolve(canonical: Option<&Value>, legacy: &[(Option<&Value>, Option<Norm>)], dflt: f64, normalize: Norm) -> Resolved {
    if let Some(c) = normalize(canonical) {
        return Resolved { value: c, source: LimitSource::Canonical };
    }
    for (value, norm) in legacy {
        if let Some(v) = norm.unwrap_or(normalize)(*value) {
            return Resolved { value: v, source: LimitSource::Legacy };
        }
    }
    Resolved { value: dflt, source: LimitSource::Default }
}

/// Eigenschaft eines JS-Werts (`v?.key`): nur Objekte haben die hier gelesenen Schlüssel.
fn at<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(Value::as_object).and_then(|m| m.get(key))
}

/// Grenzen aus einer Config (JSON). `None` = keine Config (Node `getPowerLimits()` → alles Vorgabe).
pub fn get_power_limits(cfg: Option<&Value>) -> PowerLimits {
    let sp = at(at(cfg, "system"), "power");
    let opt = at(cfg, "optimizer");
    let sched = at(cfg, "schedule");
    let sma = at(sched, "smallMarketAutomation");
    let d = DEFAULTS;
    let sma_kwh: Norm = |v| finite(v).map(|n| n * 1000.0);
    let rte_fraction: Norm = |v| finite(v).filter(|n| *n > 0.0 && *n <= 1.0).map(|n| n * 100.0);

    let battery_nominal_voltage_v = resolve(at(sp, "batteryNominalVoltageV"), &[], d.battery_nominal_voltage_v, finite);
    let battery_capacity_wh = resolve(
        at(sp, "batteryCapacityWh"),
        &[(at(opt, "batteryCapacityWh"), None), (at(sma, "batteryCapacityKwh"), Some(sma_kwh))],
        d.battery_capacity_wh,
        finite,
    );
    let battery_max_discharge_dc_w = resolve(
        at(sp, "batteryMaxDischargeDcW"),
        &[(at(opt, "maxDischargeW"), Some(mag)), (at(sma, "maxDischargeW"), Some(mag))],
        d.battery_max_discharge_dc_w,
        mag,
    );
    let battery_max_charge_w = resolve(at(sp, "batteryMaxChargeW"), &[(at(opt, "maxChargeW"), Some(mag))], d.battery_max_charge_w, mag);
    let battery_max_charge_current_a = resolve(
        at(sp, "batteryMaxChargeCurrentA"),
        &[(at(sched, "defaultChargeCurrentA"), Some(mag))],
        d.battery_max_charge_current_a,
        mag,
    );
    let ess_max_discharge_ac_w = resolve(at(sp, "essMaxDischargeAcW"), &[], d.ess_max_discharge_ac_w, mag);
    let inverter_max_power_w =
        resolve(at(sp, "inverterMaxPowerW"), &[(at(opt, "inverterMaxPowerW"), Some(positive_mag))], d.inverter_max_power_w, positive_mag);
    let grid_connection_export_limit_w =
        resolve(at(sp, "gridConnectionExportLimitW"), &[(at(opt, "gridExportLimitW"), Some(mag))], d.grid_connection_export_limit_w, mag);
    let round_trip_efficiency_pct = resolve(
        at(sp, "roundTripEfficiencyPct"),
        &[(at(opt, "roundTripEfficiency"), Some(rte_fraction))],
        d.round_trip_efficiency_pct,
        finite,
    );
    let inverter_efficiency_pct =
        resolve(at(sp, "inverterEfficiencyPct"), &[(at(sma, "inverterEfficiencyPct"), None)], d.inverter_efficiency_pct, finite);
    let hard_floor_soc_pct = resolve(at(sp, "hardFloorSocPct"), &[(at(opt, "hardFloorSocPct"), None)], d.hard_floor_soc_pct, finite);
    let max_soc_pct = resolve(at(sp, "maxSocPct"), &[(at(opt, "maxSocPct"), None)], d.max_soc_pct, finite);

    PowerLimits {
        battery_capacity_kwh: math_round((battery_capacity_wh.value / 1000.0) * 1000.0) / 1000.0,
        round_trip_efficiency_fraction: math_round((round_trip_efficiency_pct.value / 100.0) * 1e6) / 1e6,
        battery_max_charge_current_implied_w: math_round(battery_max_charge_current_a.value * battery_nominal_voltage_v.value),
        battery_nominal_voltage_v,
        battery_capacity_wh,
        battery_max_discharge_dc_w,
        battery_max_charge_w,
        battery_max_charge_current_a,
        ess_max_discharge_ac_w,
        inverter_max_power_w,
        grid_connection_export_limit_w,
        round_trip_efficiency_pct,
        inverter_efficiency_pct,
        hard_floor_soc_pct,
        max_soc_pct,
    }
}

/// Grenzen aus der effektiven Config (Konfig-Sicht von `dvhub-config`).
pub fn power_limits(cfg: &EffectiveConfig) -> PowerLimits {
    get_power_limits(Some(&cfg.value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Node test/power-limits.test.js: leere Config → nur Vorgaben, abgeleitete Werte daraus.
    #[test]
    fn leere_config_nur_vorgaben() {
        let l = get_power_limits(None);
        assert!(l.fields().iter().all(|(_, r)| r.source == LimitSource::Default));
        assert_eq!(l.battery_capacity_kwh, 10.0);
        assert_eq!(l.round_trip_efficiency_fraction, 0.88);
        assert_eq!(l.battery_max_charge_current_implied_w, 19320.0);
    }

    #[test]
    fn kanonisch_vor_alt_vor_vorgabe_und_betraege() {
        let cfg = json!({
            "system": {"power": {"batteryCapacityWh": 64000}},
            "optimizer": {"batteryCapacityWh": 43000, "maxDischargeW": -9000, "roundTripEfficiency": 0.92, "inverterMaxPowerW": ""},
            "schedule": {"smallMarketAutomation": {"maxDischargeW": -12000, "batteryCapacityKwh": 30}},
        });
        let l = power_limits(&EffectiveConfig::new(cfg));
        assert_eq!(l.battery_capacity_wh, Resolved { value: 64000.0, source: LimitSource::Canonical });
        assert_eq!(l.battery_max_discharge_dc_w, Resolved { value: 9000.0, source: LimitSource::Legacy }, "Betrag, optimizer vor SMA");
        assert_eq!(l.round_trip_efficiency_pct, Resolved { value: 92.0, source: LimitSource::Legacy });
        assert_eq!(l.inverter_max_power_w.source, LimitSource::Default, "geleertes Feld ist kein 0-W-Wechselrichter");
    }

    // Lücke der Vektoren (nur 3 von 12 Feldern kanonisch, `gridExportLimitW` nie als Altwert): jedes Feld einmal
    // kanonisch, Beträge positiv, Altwert der Einspeisegrenze.
    #[test]
    fn jedes_feld_kanonisch() {
        let sp = json!({
            "batteryNominalVoltageV": 51.2, "batteryCapacityWh": 30000, "batteryMaxDischargeDcW": -15000, "batteryMaxChargeW": -8000,
            "batteryMaxChargeCurrentA": -200, "essMaxDischargeAcW": -6000, "inverterMaxPowerW": -12000,
            "gridConnectionExportLimitW": -7000, "roundTripEfficiencyPct": 91, "inverterEfficiencyPct": 96,
            "hardFloorSocPct": 7, "maxSocPct": 95,
        });
        let l = get_power_limits(Some(&json!({"system": {"power": sp}, "optimizer": {"maxSocPct": 80}})));
        assert!(l.fields().iter().all(|(_, r)| r.source == LimitSource::Canonical), "{l:?}");
        let v: Vec<f64> = l.fields().iter().map(|(_, r)| r.value).collect();
        assert_eq!(v, [51.2, 30000.0, 15000.0, 8000.0, 200.0, 6000.0, 12000.0, 7000.0, 91.0, 96.0, 7.0, 95.0]);
        assert_eq!(l.battery_max_charge_current_implied_w, 10240.0);
        let l = get_power_limits(Some(&json!({"optimizer": {"gridExportLimitW": -16000}})));
        assert_eq!(l.grid_connection_export_limit_w, Resolved { value: 16000.0, source: LimitSource::Legacy });
    }

    // Node „roundTrip fraction out of (0,1] is rejected, falls to default“ – dazu die Grenzen 1 (gültig) und 0.
    #[test]
    fn round_trip_anteil_halboffen() {
        let rte = |x: Value| get_power_limits(Some(&json!({"optimizer": {"roundTripEfficiency": x}}))).round_trip_efficiency_pct;
        assert_eq!(rte(json!(1)), Resolved { value: 100.0, source: LimitSource::Legacy });
        assert_eq!(rte(json!(0)), Resolved { value: 88.0, source: LimitSource::Default });
        assert_eq!(rte(json!(90)), Resolved { value: 88.0, source: LimitSource::Default });
    }

    #[test]
    fn null_zaehlt_wie_in_js_als_null_watt() {
        // Number(null) = 0 → kanonisch 0 (Node-Verhalten, bewusst gleich).
        let l = get_power_limits(Some(&json!({"system": {"power": {"batteryNominalVoltageV": null}}})));
        assert_eq!(l.battery_nominal_voltage_v, Resolved { value: 0.0, source: LimitSource::Canonical });
    }
}
