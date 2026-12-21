//! `GeneticSolution.optimization_solution()` → `OptimizationSolution` (JSON wie
//! `GET /v1/energy-management/optimization/solution`).

use serde_json::{Map, Value};

use super::frame::{Column, Frame};
use super::model::GeneticSolution;
use super::{
    BatteryOperationMode, SolutionContext, SolutionError, add_seconds, battery_operation_from_solution, err, ev_device_id, format_pendulum,
    format_pydantic, num, slot_shaved_peak, soc_clamped_operation_factors, start_datetime, start_day_slot,
};
use crate::params::FeedInTariff;

/// Die ersten `n` Werte (`list[:n]`); kürzere Listen sind beim Einfügen in pandas ein Fehler.
fn head(v: &[f64], n: usize, what: &str) -> Result<Vec<f64>, SolutionError> {
    if v.len() < n {
        return err(format!("{what}: {} values, expected {n}", v.len()));
    }
    Ok(v[..n].to_vec())
}

fn index_err<T>(what: &str, i: usize) -> Result<T, SolutionError> {
    err(format!("list index out of range: {what}[{i}]"))
}

/// Spalten `<id>_<mode>_op_mode` / `_op_factor` für alle Betriebsarten, aus einer Liste je Slot.
fn push_mode_columns(frame: &mut Frame, device_id: &str, modes: &[(BatteryOperationMode, f64)]) -> Result<(), SolutionError> {
    for mode in BatteryOperationMode::ALL {
        let mut flag = Vec::with_capacity(modes.len());
        let mut factor = Vec::with_capacity(modes.len());
        for &(m, f) in modes {
            if m == mode {
                flag.push(1.0);
                factor.push(f);
            } else {
                flag.push(0.0);
                factor.push(0.0);
            }
        }
        let lower = mode.lower();
        frame.set_floats(format!("{device_id}_{lower}_op_mode"), flag)?;
        frame.set_floats(format!("{device_id}_{lower}_op_factor"), factor)?;
    }
    Ok(())
}

/// Prognosequellen des Altpfads: (Prognoseschlüssel, Spaltenname, Faktor-Art).
enum Factor {
    PowerToEnergy,
    PerKwh,
    One,
}

const PREDICTION_KEYS: [(&str, &str, Factor); 8] = [
    ("pvforecast_ac_power", "pvforecast_ac_energy_wh", Factor::PowerToEnergy),
    ("pvforecast_dc_power", "pvforecast_dc_energy_wh", Factor::PowerToEnergy),
    ("elecprice_marketprice_wh", "elec_price_amt_kwh", Factor::PerKwh),
    ("feed_in_tariff_wh", "feed_in_tariff_amt_kwh", Factor::PerKwh),
    ("weather_temp_air", "weather_air_temp_celcius", Factor::One),
    ("loadforecast_power_w", "loadforecast_energy_wh", Factor::PowerToEnergy),
    ("loadakkudoktor_std_power_w", "loadakkudoktor_std_energy_wh", Factor::PowerToEnergy),
    ("loadakkudoktor_mean_power_w", "loadakkudoktor_mean_energy_wh", Factor::PowerToEnergy),
];

pub(crate) fn optimization_solution(sol: &GeneticSolution, ctx: &SolutionContext) -> Result<Value, SolutionError> {
    let start = start_datetime(sol, ctx)?;
    let interval_s = sol.interval_seconds;
    let day_slot = start_day_slot(sol, &start, ctx);
    let power_to_energy = interval_s as f64 / 3600.0;

    let periods = (sol.result.costs_per_hour.len() as i64).min(sol.ac_charge.len() as i64 - day_slot);
    if periods < 0 {
        return err(format!("Number of periods must be non-negative, got {periods}"));
    }
    let n = periods as usize;
    let day_slot_u = day_slot.max(0) as usize;
    let index: Vec<_> = (0..n).map(|k| add_seconds(&start, interval_s * k as i64)).collect();
    let end = add_seconds(&start, interval_s * n as i64);

    let r = &sol.result;
    let mut frame = Frame::new(ctx.timezone, ctx.server_timezone, index.clone());
    frame.set_floats("load_energy_wh", head(&r.load_wh_per_hour, n, "load_wh_per_hour")?)?;
    frame.set_floats("grid_feedin_energy_wh", head(&r.grid_feed_in_wh_per_hour, n, "grid_feed_in_wh_per_hour")?)?;
    frame.set_floats("grid_consumption_energy_wh", head(&r.grid_consumption_wh_per_hour, n, "grid_consumption_wh_per_hour")?)?;
    frame.set_floats("costs_amt", head(&r.costs_per_hour, n, "costs_per_hour")?)?;
    frame.set_floats("revenue_amt", head(&r.revenue_per_hour, n, "revenue_per_hour")?)?;
    frame.set_floats("losses_energy_wh", head(&r.losses_per_hour, n, "losses_per_hour")?)?;

    // --- Hausakku
    if let Some(bat) = &sol.parameters.pv_battery {
        let bat_id = bat.device_id.as_str();
        let soc: Vec<f64> = r.battery_soc_per_hour.iter().take(n).map(|v| v / 100.0).collect();
        frame.set_floats(format!("{bat_id}_soc_factor"), soc)?;
        let mut g_ac = Vec::with_capacity(n);
        let mut g_dc = Vec::with_capacity(n);
        let mut g_dis = Vec::with_capacity(n);
        let mut g_exp = Vec::with_capacity(n);
        let mut modes = Vec::with_capacity(n);
        for hour_idx in day_slot_u..sol.ac_charge.len() {
            if hour_idx >= day_slot_u + n {
                break;
            }
            let ac = sol.ac_charge[hour_idx];
            let Some(&dc) = sol.dc_charge.get(hour_idx) else { return index_err("dc_charge", hour_idx) };
            let Some(&dis_raw) = sol.discharge_allowed.get(hour_idx) else {
                return index_err("discharge_allowed", hour_idx);
            };
            let dis = dis_raw != 0;
            let export = sol.battery_grid_export_allowed.get(hour_idx).is_some_and(|&v| v != 0);
            // Alte Lösungen ohne Faktor-Reihe exportierten mit voller Leistung.
            let export_factor = sol.battery_grid_export_factor.get(hour_idx).copied().unwrap_or(if export { 1.0 } else { 0.0 });
            g_ac.push(ac);
            g_dc.push(dc);
            g_dis.push(if dis { 1.0 } else { 0.0 });
            g_exp.push(export_factor);
            let result_idx = hour_idx - day_slot_u;
            let soc_pct = r.battery_soc_per_hour.get(result_idx).copied().unwrap_or(0.0);
            let shaved = slot_shaved_peak(sol, result_idx);
            let (e_ac, e_dc, e_dis, e_exp) = soc_clamped_operation_factors(sol, ac, dc, dis, soc_pct, export, shaved)?;
            modes.push(battery_operation_from_solution(e_ac, e_dc, e_dis, e_exp, export_factor)?);
        }
        if modes.len() != n {
            return err(format!("instruction genetic_ac_charge_factor has invalid length {} - expected {n}", modes.len()));
        }
        frame.set_floats("genetic_ac_charge_factor", g_ac)?;
        frame.set_floats("genetic_dc_charge_factor", g_dc)?;
        frame.set_floats("genetic_discharge_allowed_factor", g_dis)?;
        frame.set_floats("genetic_battery_grid_export_allowed_factor", g_exp)?;
        push_mode_columns(&mut frame, bat_id, &modes)?;
    }

    // --- E-Auto
    if let Some(ev_obj) = &sol.ev_obj {
        let ev_id = ev_device_id(sol, ctx);
        match &sol.ev_charge_hours_float {
            None => {
                // Voll genug: keine Ladezeiten.
                frame.set_floats(format!("{ev_id}_soc_factor"), vec![ev_obj.initial_soc_percentage as f64 / 100.0; n])?;
                frame.set_floats("genetic_ev_charge_factor", vec![0.0; n])?;
                for mode in BatteryOperationMode::ALL {
                    let on = mode == BatteryOperationMode::Idle;
                    let v = if on { 1.0 } else { 0.0 };
                    let lower = mode.lower();
                    frame.set_floats(format!("{ev_id}_{lower}_op_mode"), vec![v; n])?;
                    frame.set_floats(format!("{ev_id}_{lower}_op_factor"), vec![v; n])?;
                }
            }
            Some(rates) => {
                let soc: Vec<f64> = r.ev_soc_per_hour.iter().take(n).map(|v| v / 100.0).collect();
                frame.set_floats(format!("{ev_id}_soc_factor"), soc)?;
                let mut g = Vec::with_capacity(n);
                let mut modes = Vec::with_capacity(n);
                for (hour_idx, &rate) in rates.iter().enumerate() {
                    if hour_idx < day_slot_u {
                        continue;
                    }
                    if hour_idx >= day_slot_u + n {
                        break;
                    }
                    g.push(rate);
                    modes.push(battery_operation_from_solution(rate, 0.0, false, false, 1.0)?);
                }
                if g.len() != n {
                    return err(format!("instruction genetic_ev_charge_factor has invalid length {} - expected {n}", g.len()));
                }
                frame.set_floats("genetic_ev_charge_factor", g)?;
                push_mode_columns(&mut frame, &ev_id, &modes)?;
            }
        }
    }

    // --- Haushaltsgeräte (je Gerät ein Spaltenblock)
    for (device_id, energy_wh) in r.home_appliance_energy_wh.iter() {
        let energy = head(energy_wh, n, &format!("home_appliance_energy_wh[{device_id}]"))?;
        let running_slots = r.home_appliance_running.get(device_id).map_or(&[][..], |v| v.as_slice());
        let running: Vec<bool> = energy.iter().enumerate().map(|(i, &e)| running_slots.get(i).copied().unwrap_or(e > 0.0)).collect();
        frame.set_floats(format!("{device_id}_energy_wh"), energy)?;
        let on = |b: bool| if b { 1.0 } else { 0.0 };
        frame.set_floats(format!("{device_id}_run_op_mode"), running.iter().map(|&b| on(b)).collect())?;
        frame.set_floats(format!("{device_id}_run_op_factor"), running.iter().map(|&b| on(b)).collect())?;
        frame.set_floats(format!("{device_id}_off_op_mode"), running.iter().map(|&b| on(!b)).collect())?;
        frame.set_floats(format!("{device_id}_off_op_factor"), running.iter().map(|&b| on(!b)).collect())?;
    }

    // --- Prognosen
    let mut pred = Frame::new(ctx.timezone, ctx.server_timezone, index);
    if sol.controls_start_at_now {
        let ems = &sol.parameters.ems;
        pred.set_floats("pvforecast_ac_energy_wh", head(&ems.pv_forecast_wh, n, "pv_forecast_wh")?)?;
        pred.set_floats("loadforecast_energy_wh", head(&ems.total_load, n, "total_load")?)?;
        let price = head(&ems.electricity_price_per_wh, n, "electricity_price_per_wh")?;
        pred.set_floats("elec_price_amt_kwh", price.iter().map(|p| p * 1000.0).collect())?;
        let feed = match &ems.feed_in_tariff_per_wh {
            FeedInTariff::Series(s) => head(s, n, "feed_in_tariff_per_wh")?.iter().map(|p| p * 1000.0).collect(),
            FeedInTariff::Scalar(x) => vec![x * 1000.0; n],
        };
        pred.set_floats("feed_in_tariff_amt_kwh", feed)?;
        if let Some(temp) = &sol.parameters.temperature_forecast {
            if temp.len() < n {
                return err(format!("temperature_forecast: {} values, expected {n}", temp.len()));
            }
            pred.set("weather_air_temp_celcius", Column::OptFloat(temp[..n].to_vec()))?;
        }
    } else {
        // Altpfad: Prognosespeicher (key_to_array); Reihen mit NaN oder leer entfallen.
        for (key, column, factor) in PREDICTION_KEYS {
            if pred.has(column) {
                continue;
            }
            let Some((_, array)) = ctx.legacy_prediction.iter().find(|(k, _)| k == key) else { continue };
            if array.is_empty() || array.iter().any(|v| v.is_nan()) {
                continue;
            }
            let f = match factor {
                Factor::PowerToEnergy => power_to_energy,
                Factor::PerKwh => 1000.0,
                Factor::One => 1.0,
            };
            pred.set_floats(column, array.iter().map(|v| v * f).collect())?;
        }
    }

    let generated = ctx.generated_at_local();
    let mut m = Map::new();
    m.insert("id".into(), Value::String(format!("optimization-genetic@{}", format_pendulum(&generated))));
    m.insert("generated_at".into(), Value::String(format_pydantic(&generated)));
    m.insert("comment".into(), Value::String("Optimization solution derived from GeneticSolution.".into()));
    m.insert("valid_from".into(), Value::String(format_pydantic(&start)));
    m.insert("valid_until".into(), Value::String(format_pydantic(&end)));
    m.insert("total_losses_energy_wh".into(), num(r.total_losses));
    m.insert("total_revenues_amt".into(), num(r.total_revenue));
    m.insert("total_costs_amt".into(), num(r.total_costs));
    m.insert("fitness_score".into(), Value::Array(vec![num(r.total_costs)]));
    m.insert("prediction".into(), pred.to_json());
    m.insert("solution".into(), frame.to_json());
    Ok(Value::Object(m))
}
