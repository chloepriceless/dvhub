//! Gestrecktes PV-Laden unter der Einspeisegrenze, Live-Seite (Zusatz, A-P09-39).
//!
//! Der EOS-Plan sagt, in welchen Slots gestreckt wird und wie viel der Akku mindestens bekommen soll. Wie viel
//! eingespeist wird, entscheidet hier allein der gemessene Überschuss: Netz-Sollwert = Überschuss minus
//! Mindestladeleistung, höchstens die Grenze. Was darüber liegt, lädt ein Victron von selbst in den Akku. Passt etwas
//! nicht, heißt die Antwort „normal laden“ (`Err` mit dem Grund).

use crate::schedule_eval::victron_field_stale;
use dvhub_config::js::{to_number, truthy};
use serde_json::Value;

/// Ältere Messwerte zählen nicht.
pub const MAX_AGE_MS: f64 = 30_000.0;
/// So lange bleibt es nach „normal laden“ dabei, damit Wolken den Sollwert nicht hin und her schalten.
pub const BACK_OFF_MS: f64 = 60_000.0;
/// DC-PV verliert auf dem Weg ins Netz etwa so viel; ohne den Abzug müsste der Akku den Verlust nachliefern. Annahme,
/// am Gerät zu messen.
const DC_LOSS: f64 = 0.05;
/// So weit darf der Ladestand hinter dem vorsichtigen Verlauf liegen [Prozentpunkte].
const SOC_SLACK_PCT: f64 = 2.0;
/// Ab hier gilt der Akku als voll.
const FULL_PCT: f64 = 99.0;
const PV_FIELDS: [&str; 8] = ["pvPowerW", "pvAcW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"];

/// Was außer Messwerten und Plan zählt.
#[derive(Debug, Clone, Copy)]
pub struct LiveInput {
    pub now_ms: f64,
    /// Wirksame Einspeisegrenze [W].
    pub limit_w: Option<f64>,
    pub price_negative: bool,
    pub p14a_active: bool,
    pub soc_pct: Option<f64>,
}

/// Einzuspeisende Leistung [W] (> 0) oder der Grund für normales Laden. `plan` = Feld `pvStretch` der Plan-Regel.
pub fn live_export_w(cfg: &Value, victron: &Value, plan: &Value, i: LiveInput) -> Result<f64, &'static str> {
    let fin = |v: Option<&Value>| v.filter(|x| !x.is_null()).map(|x| to_number(Some(x))).filter(|x| x.is_finite());
    let limit = i.limit_w.filter(|w| *w > 0.0).ok_or("no_limit")?;
    if crate::grid_connection::manufacturer_of(Some(cfg)) != "victron" {
        return Err("manufacturer");
    }
    if i.price_negative {
        return Err("negative_price");
    }
    if i.p14a_active {
        return Err("paragraph14a");
    }
    let active = |k: &str| victron.get(k).is_some_and(|x| truthy(x.get("active")));
    if active("freeze") || active("freezeSuspect") || active("sourceMismatch") {
        return Err("telemetry_untrusted");
    }
    // Nur nachweislich frische Werte: ohne Stempel gilt ein Feld als alt.
    let stamped = |f: &str| fin(victron.get("fieldUpdatedAt").and_then(|s| s.get(f))).is_some_and(|at| at > 0.0);
    let source_old = |f: &str| {
        fin(victron.get("fieldSourceAt").and_then(|s| s.get(f)))
            .is_some_and(|at| at > 0.0 && i.now_ms - at > crate::grid_share::FIELD_MAX_AGE_MS)
    };
    let old = |f: &str| victron_field_stale(victron, f, MAX_AGE_MS, i.now_ms) || source_old(f);
    if !PV_FIELDS.iter().any(|f| stamped(f))
        || !stamped("selfConsumptionW")
        || !stamped("soc")
        || PV_FIELDS.iter().chain(&["selfConsumptionW", "soc", "batteryPowerW"]).any(|f| old(f))
    {
        return Err("telemetry_stale");
    }
    let (Some(load), Some(soc)) = (fin(victron.get("selfConsumptionW")), i.soc_pct.filter(|s| s.is_finite())) else {
        return Err("telemetry_missing");
    };
    let dc = fin(victron.get("pvPowerW")).unwrap_or(0.0).max(0.0);
    let pv = fin(victron.get("pvTotalW")).unwrap_or(dc).max(0.0);
    let dc = dc.min(pv);
    let want = |k: &str| fin(plan.get(k)).ok_or("plan_incomplete");
    let (least_w, least_soc, least_pv) = (want("minChargeW")?, want("minSocPct")?, want("minPvW")?);
    let max_soc = fin(cfg.pointer("/optimizer/maxSocPct")).filter(|m| *m > 0.0).unwrap_or(100.0);
    if soc >= max_soc.min(FULL_PCT) {
        return Err("battery_full");
    }
    if soc < least_soc - SOC_SLACK_PCT {
        return Err("soc_behind_plan");
    }
    if pv < least_pv {
        return Err("pv_below_cautious");
    }
    // Entlädt der Akku gerade, hat der letzte Sollwert zu viel verlangt.
    let discharge = (-fin(victron.get("batteryPowerW")).unwrap_or(0.0)).max(0.0);
    let buffer = fin(cfg.pointer("/dcExportMode/bufferW")).unwrap_or(100.0).max(0.0);
    let surplus = pv - dc * DC_LOSS - load.max(0.0) - discharge - buffer;
    let export = (surplus - least_w.max(0.0)).min(limit);
    if export > 0.0 { Ok(dvhub_types::js::math_round(export)) } else { Err("no_surplus") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: f64 = 1_000_000.0;
    fn cfg() -> Value {
        json!({"dcExportMode": {"bufferW": 100}})
    }
    fn plan() -> Value {
        json!({"minChargeW": 0, "minSocPct": 40, "minPvW": 4000})
    }
    fn live(pv_ac: f64, load: f64, battery: f64) -> Value {
        json!({"pvTotalW": pv_ac, "pvAcW": pv_ac, "pvPowerW": 0, "selfConsumptionW": load, "batteryPowerW": battery,
            "fieldUpdatedAt": {"pvAcW": NOW, "pvPowerW": NOW, "selfConsumptionW": NOW, "batteryPowerW": NOW, "soc": NOW}})
    }
    fn input() -> LiveInput {
        LiveInput { now_ms: NOW, limit_w: Some(6000.0), price_negative: false, p14a_active: false, soc_pct: Some(50.0) }
    }

    #[test]
    fn sollwert_ist_der_gemessene_ueberschuss_bis_zur_grenze() {
        assert_eq!(live_export_w(&cfg(), &live(5000.0, 500.0, 0.0), &plan(), input()), Ok(4400.0));
        // Über der Grenze: genau die Grenze, der Rest geht in den Akku.
        assert_eq!(live_export_w(&cfg(), &live(9000.0, 500.0, 2500.0), &plan(), input()), Ok(6000.0));
        // Mindestladeleistung geht vor Einspeisung, im Überlauf zählt das Größere.
        let p = json!({"minChargeW": 1500, "minSocPct": 40, "minPvW": 4000});
        assert_eq!(live_export_w(&cfg(), &live(5000.0, 500.0, 0.0), &p, input()), Ok(2900.0));
        assert_eq!(live_export_w(&cfg(), &live(9000.0, 500.0, 0.0), &p, input()), Ok(6000.0));
    }

    #[test]
    fn der_akku_wird_nie_zum_einspeisen_entladen() {
        assert_eq!(live_export_w(&cfg(), &live(5000.0, 500.0, -800.0), &plan(), input()), Ok(3600.0));
        // DC-PV: der Wandlungsverlust geht ab.
        let mut v = live(5000.0, 500.0, 0.0);
        v["pvPowerW"] = json!(5000);
        assert_eq!(live_export_w(&cfg(), &v, &plan(), input()), Ok(4150.0));
    }

    #[test]
    fn im_zweifel_normal_laden() {
        let v = live(5000.0, 500.0, 0.0);
        let with = |f: &dyn Fn(&mut LiveInput)| {
            let mut i = input();
            f(&mut i);
            live_export_w(&cfg(), &v, &plan(), i)
        };
        assert_eq!(with(&|i| i.limit_w = None), Err("no_limit"));
        assert_eq!(with(&|i| i.price_negative = true), Err("negative_price"));
        assert_eq!(with(&|i| i.p14a_active = true), Err("paragraph14a"));
        assert_eq!(with(&|i| i.soc_pct = Some(37.9)), Err("soc_behind_plan"));
        assert_eq!(with(&|i| i.soc_pct = Some(99.0)), Err("battery_full"));
        assert_eq!(with(&|i| i.soc_pct = None), Err("telemetry_missing"));
        assert_eq!(with(&|i| i.now_ms = NOW + MAX_AGE_MS + 1.0), Err("telemetry_stale"));
        assert_eq!(live_export_w(&cfg(), &live(3900.0, 500.0, 0.0), &plan(), input()), Err("pv_below_cautious"));
        assert_eq!(live_export_w(&cfg(), &live(5000.0, 4950.0, 0.0), &plan(), input()), Err("no_surplus"));
        assert_eq!(live_export_w(&json!({"manufacturer": "sungrow"}), &v, &plan(), input()), Err("manufacturer"));
        assert_eq!(live_export_w(&cfg(), &v, &json!({}), input()), Err("plan_incomplete"));
        for k in ["freeze", "freezeSuspect", "sourceMismatch"] {
            let mut w = v.clone();
            w[k] = json!({"active": true});
            assert_eq!(live_export_w(&cfg(), &w, &plan(), input()), Err("telemetry_untrusted"));
        }
        let mut w = v.clone();
        w["fieldUpdatedAt"] = json!({});
        assert_eq!(live_export_w(&cfg(), &w, &plan(), input()), Err("telemetry_stale"));
    }
}
