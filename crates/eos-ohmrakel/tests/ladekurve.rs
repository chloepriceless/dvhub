//! Ladekurve des Wechselrichters (AC → Akku-DC) im Plan: Christins Morgen 18.12.2026 mit einer Prod-ähnlichen Kurve.
//!
//! Ohne Kurve kostete Laden mit 24 kW im Modell genauso viel wie mit 7 kW, und bei Preisunterschieden von Zehntel-Cent
//! packte der Planer die ganze Ladung in einzelne Viertelstunden mit voller Leistung. Mit der Kurve (η fällt zur Volllast
//! hin) lohnt gleichmäßiges Laden von selbst. Die Kurve ist die Prod-Entladekurve (24-kW-Anlage: η 0,93 bei 20–30 % Last,
//! 0,888 bei 92 %), wie DVhub sie gespiegelt als Ladekurve schickt, auf die 30-kW-Nennleistung umgerechnet.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use eos_ohmrakel::devices::inverter::InverterParams;
use eos_ohmrakel::devices::storage::StorageParams;
use eos_ohmrakel::kernel::problem::{GridConnection, Plan, PlanningProblem};
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::{Objective, ObjectiveSettings};
use eos_ohmrakel::search::search::DeviceSearch;
use eos_ohmrakel::search::settings::SearchSettings;
use eos_ohmrakel::softreserve::{SoftOccurrence, SoftReserve};
use serde_json::Value;

const RATED_W: f64 = 24_000.0;
const MAX_POWER_W: f64 = 30_000.0;
const RESERVE_EUR_PER_KWH: f64 = 0.45;

fn morning() -> Value {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/testdata/netzladen-2026-12-18.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}
fn list(v: &Value, key: &str) -> Vec<f64> {
    v[key].as_array().unwrap().iter().map(|x| x.as_f64().unwrap()).collect()
}

/// Prod-Entladekurve (Lastanteil der 24-kW-Messung, η), auf `MAX_POWER_W` umgerechnet wie `eos_charge_curve_fields`.
fn prod_curve() -> Vec<(f64, f64)> {
    let k = RATED_W / MAX_POWER_W;
    [(0.03, 0.85), (0.05, 0.89), (0.10, 0.92), (0.20, 0.93), (0.30, 0.93), (0.50, 0.915), (0.75, 0.90), (0.92, 0.888)]
        .iter()
        .map(|(x, y)| (((x * k) * 1e4_f64).round() / 1e4, *y))
        .collect()
}

/// Akku-η über die Leistung (Form upstream generic-lfp, höchster Wert = feste Zahl), als Tabelle über den Anteil der
/// Höchstleistung wie OHM sie an den Kern gibt (21 Punkte).
fn battery_curve(shape: &[(f64, f64)], eff: f64) -> Vec<(f64, f64)> {
    let at = |c: f64| -> f64 {
        if c <= shape[0].0 {
            return shape[0].1;
        }
        for w in shape.windows(2) {
            if c <= w[1].0 {
                return w[0].1 + (c - w[0].0) / (w[1].0 - w[0].0) * (w[1].1 - w[0].1);
            }
        }
        shape[shape.len() - 1].1
    };
    (0..=20).map(|i| (f64::from(i) / 20.0, at(f64::from(i) / 20.0 * RATED_W / 77_000.0) / 0.975 * eff)).collect()
}

/// Ohne Kurven (`None`): feste Zahlen wie bisher. Mit Wechselrichter-Ladekurve auch die Akku-Kurven.
fn problem(ac_to_dc: Option<Vec<(f64, f64)>>) -> PlanningProblem {
    let m = morning();
    let prices = list(&m, "price_ct_kwh");
    let slots = prices.len();
    let mut inverter = InverterParams { max_power_w: MAX_POWER_W, max_ac_charge_power_w: Some(RATED_W), ..InverterParams::default() };
    let with_curves = ac_to_dc.is_some();
    if let Some(curve) = ac_to_dc {
        inverter.ac_to_dc_efficiency = 0.91; // Bezugs-η wie `referenceEta`
        // DVhub spiegelt die Entladekurve auch auf die Ladeseite; die Entladeseite behält sie (Codex Sammel Runde 2, P3).
        inverter.dc_to_ac_efficiency = 0.91;
        inverter.dc_to_ac_efficiency_curve = Some(curve.clone());
        inverter.ac_to_dc_efficiency_curve = Some(curve);
    }
    let (charge_curve, discharge_curve) = if with_curves {
        (
            Some(battery_curve(&[(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96), (0.75, 0.95), (1.0, 0.94)], 0.95)),
            Some(battery_curve(&[(0.05, 0.975), (0.1, 0.975), (0.25, 0.97), (0.5, 0.96)], 0.95)),
        )
    } else {
        (None, None)
    };
    PlanningProblem {
        slot_duration_h: 0.25,
        pv_wh: list(&m, "pv_wh"),
        load_wh: list(&m, "load_wh"),
        import_price_per_wh: prices.iter().map(|ct| ct / 100_000.0).collect(),
        feed_in_tariff_per_wh: vec![0.07 / 1000.0; slots],
        batteries: vec![StorageParams {
            capacity_wh: 77_000.0,
            initial_soc_pct: m["initial_soc_pct"].as_f64().unwrap(),
            min_soc_pct: 5.0,
            charging_efficiency: 0.95,
            discharging_efficiency: 0.95,
            max_charge_power_w: RATED_W,
            max_discharge_power_w: RATED_W,
            charge_rates: (0..=10).map(|i| f64::from(i) / 10.0).collect(),
            charging_efficiency_curve: charge_curve,
            discharging_efficiency_curve: discharge_curve,
            ..StorageParams::default()
        }],
        inverters: vec![inverter],
        grid: GridConnection { import_limit_w: Some(28_000.0), export_limit_w: None },
        first_slot_fraction: m["first_slot_fraction"].as_f64().unwrap(),
        ..PlanningProblem::default()
    }
    .validated()
    .unwrap()
}

/// Linear zwischen den Stützstellen, außerhalb der nächste Wert (wie `curve_at` im Auflöser).
fn interp(curve: &[(f64, f64)], x: f64) -> f64 {
    if x <= curve[0].0 {
        return curve[0].1;
    }
    for w in curve.windows(2) {
        if x <= w[1].0 {
            return w[0].1 + (x - w[0].0) / (w[1].0 - w[0].0) * (w[1].1 - w[0].1);
        }
    }
    curve[curve.len() - 1].1
}

/// Preisgrenze der weichen Reserve [EUR/kWh] so, wie DVhub sie liefert (`soft_reserve::resolve` mit den aufgelösten
/// Wirkungsgraden von `reserve_efficiencies`): Wert · Wirkungsgrad Netz → Akku · Wirkungsgrad Akku → Haus. Netz → Akku ist der
/// beste Punkt, den Wechselrichter und Akku zugleich erreichen (AC-Last bis zur AC-Grenze, nicht mehr als die Ladegrenze
/// des Akkus im Akku); Akku → Haus der beste Punkt der Akku-Entladekurve mal der feste Wechselrichterwert. Ohne Kurven
/// bleibt es bei den festen Zahlen.
fn production_ceiling(p: &PlanningProblem) -> f64 {
    let (battery, inverter) = (&p.batteries[0], &p.inverters[0]);
    let charge = match (&inverter.ac_to_dc_efficiency_curve, &battery.charging_efficiency_curve) {
        (Some(inv), Some(bat)) => {
            let ac_limit = inverter.max_ac_charge_power_w.unwrap_or(inverter.max_power_w).min(inverter.max_power_w);
            (0..=2000)
                .map(|i| f64::from(i) / 2000.0 * ac_limit / inverter.max_power_w)
                .filter_map(|x| {
                    let eta = interp(inv, x);
                    let dc = x * inverter.max_power_w * eta;
                    (dc <= battery.max_charge_power_w).then(|| eta * interp(bat, dc / battery.max_charge_power_w))
                })
                .fold(0.0, f64::max)
        }
        _ => inverter.ac_to_dc_efficiency * battery.charging_efficiency,
    };
    // Akku → Haus: bester Punkt der Akku-Entladekurve mal bester Punkt der Wechselrichter-Entladekurve (`best_of` im Auflöser),
    // ohne Kurve der feste Wert.
    let best = |c: &[(f64, f64)]| c.iter().map(|(_, e)| *e).fold(0.0, f64::max);
    let discharge = battery.discharging_efficiency_curve.as_ref().map_or(battery.discharging_efficiency, |c| best(c))
        * inverter.dc_to_ac_efficiency_curve.as_ref().map_or(inverter.dc_to_ac_efficiency, |c| best(c));
    RESERVE_EUR_PER_KWH * charge * discharge
}

/// Weiche Reserve 40 % von 06 bis 22 Uhr Ortszeit (Slot 8 bis 72 ab 04:00). Der Wert je fehlender kWh ist so gewählt, dass das
/// Netzladen auch mit den Wandlerverlusten der Kurve lohnt (33,3 ct / (0,93 · 0,95) = 37,7 ct); bei 35 ct lehnt der Planer das
/// Laden mit Kurve ab, ohne Kurve (33,3 / 0,95 = 35,1 ct) lag es an der Kante.
fn reserve(p: &PlanningProblem, search: &SearchSettings) -> ObjectiveSettings {
    let mut settings = ObjectiveSettings {
        soft_reserves: vec![Some(SoftReserve {
            occurrences: vec![SoftOccurrence { first: 8, floor_pct: vec![40.0; 65] }],
            value_eur_per_kwh: RESERVE_EUR_PER_KWH,
            // Wie in Produktion: `soft_reserve::resolve` liefert immer die Preisgrenze mit den aufgelösten Wirkungsgraden (Codex
            // Sammel 20.12., P3). Mit `None` hätte `prepare_reserves` die Grenze Wert · η_Akku² (40,6 ct) genommen und
            // `drop_losing_charge` sie als unendlich behandelt: die Grenze, an der das Nachladen in Produktion scheitern kann,
            // wäre ungeprüft geblieben.
            max_charge_price_eur_per_kwh: Some(production_ceiling(p)),
        })],
        ..ObjectiveSettings::default()
    };
    eos_ohmrakel::softreserve::prepare_reserves(p, search, &mut settings.soft_reserves).unwrap();
    settings
}

struct Planned {
    plan: Plan,
    kw: Vec<f64>,
    cost_eur: f64,
    grid_charge_kwh: f64,
    reserve_penalty_eur: f64,
}

fn kw_of(plan: &Plan, slots: usize) -> Vec<f64> {
    (0..slots).map(|t| (plan.battery_grid_charge[(0, t)] * RATED_W / 100.0).round() / 10.0).collect()
}

/// Plant mit der Suche und bewertet den Plan im Modell `eval` (kann ein anderes sein als das, womit geplant wurde).
fn plan_with(model: &PlanningProblem, eval: &PlanningProblem) -> Planned {
    let search = SearchSettings::default();
    let settings = reserve(model, &search);
    let objective = Objective::new(model, Some(settings.clone())).unwrap();
    let found = DeviceSearch::new(model, &objective, None, Some(search)).unwrap().solve(None, &[]).unwrap();
    assert!(found.violations.is_empty());
    let eval_objective = Objective::new(eval, Some(settings)).unwrap();
    let sim = simulate(eval, &found.plan, 0, None, None).unwrap();
    let value = eval_objective.evaluate(&found.plan, &sim, None);
    let grid_charge_kwh = (0..eval.slots()).map(|t| sim.battery_grid_charge_ac_wh[(0, t)]).sum::<f64>() / 1000.0;
    Planned {
        kw: kw_of(&found.plan, eval.slots()),
        plan: found.plan,
        cost_eur: value.total_eur,
        grid_charge_kwh,
        reserve_penalty_eur: value.reserve_penalty_eur,
    }
}

/// Eine Viertelstunde mit (fast) voller Leistung direkt neben einer mit 0.
fn full_next_to_zero(kw: &[f64]) -> Vec<usize> {
    (0..kw.len())
        .filter(|&t| kw[t] >= 0.9 * RATED_W / 1000.0)
        .filter(|&t| (t > 0 && kw[t - 1] == 0.0) || kw.get(t + 1).is_some_and(|&n| n == 0.0))
        .collect()
}

/// Hauptbeleg: Christins Morgen, Preise 33,11 … 33,64 ct (0,5 ct Spanne). Vorher (feste Zahl 1,0) Volllast neben 0; nachher
/// (Prod-Kurve) gleichmäßig, bei plausiblen Kosten.
#[test]
fn christins_morgen_mit_ladekurve_laedt_gleichmaessig() {
    // Die Regression prüft die Preisgrenze der Produktion: mit Kurven liegt sie unter der Grenze ohne (40,6 ct).
    let plain = RESERVE_EUR_PER_KWH * 0.95 * 0.95;
    assert!((production_ceiling(&problem(None)) - plain).abs() < 1e-12);
    assert!(production_ceiling(&problem(Some(prod_curve()))) < plain - 0.01, "{}", production_ceiling(&problem(Some(prod_curve()))));
    let flat = problem(None);
    let curved = problem(Some(prod_curve()));
    let before = plan_with(&flat, &curved); // alter Plan, bewertet mit der Kurve
    let after = plan_with(&curved, &curved);
    let before_own = plan_with(&flat, &flat); // derselbe alte Plan, bewertet im alten Modell
    eprintln!("Kosten alt im alten Modell: {:.4} EUR bei {:.1} kWh", before_own.cost_eur, before_own.grid_charge_kwh);
    eprintln!("VORHER (feste Zahl 1,0) kW je Viertelstunde, Slot 0-15: {:?}", &before.kw[..16]);
    eprintln!("NACHHER (Ladekurve)     kW je Viertelstunde, Slot 0-15: {:?}", &after.kw[..16]);
    eprintln!(
        "Kosten (Modell mit Kurve): vorher {:.4} EUR bei {:.1} kWh (Reservestrafe {:.4}), nachher {:.4} EUR bei {:.1} kWh (Reservestrafe {:.4})",
        before.cost_eur,
        before.grid_charge_kwh,
        before.reserve_penalty_eur,
        after.cost_eur,
        after.grid_charge_kwh,
        after.reserve_penalty_eur
    );
    assert!(!full_next_to_zero(&before.kw[..16]).is_empty(), "ohne Kurve: Volllast neben 0 (das Problem): {:?}", &before.kw[..16]);
    let window = &after.kw[..8];
    assert!(full_next_to_zero(&after.kw[..16]).is_empty(), "keine Volllast neben 0: {:?}", &after.kw[..16]);
    assert!(window.iter().cloned().fold(0.0, f64::max) < 0.9 * RATED_W / 1000.0, "nirgends Volllast im Preisfenster: {window:?}");
    // Der Plan mit Kurve ist im Modell mit Kurve nicht teurer als der alte; die Kosten steigen nicht unplausibel.
    assert!(after.cost_eur <= before.cost_eur + 1e-6, "{} > {}", after.cost_eur, before.cost_eur);
    // Die Reserve wird nicht schlechter bedient, und es wird nicht mehr aus dem Netz geladen als vorher.
    assert!(after.reserve_penalty_eur <= before.reserve_penalty_eur + 1e-6);
    assert!(after.grid_charge_kwh <= before.grid_charge_kwh + 1e-6);
}
