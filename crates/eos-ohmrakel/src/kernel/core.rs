//! Simulation eines Plans: ein Durchlauf über die Slots (Port von `optimization/kernel/core.py`).
//!
//! Die Reihenfolge innerhalb eines Slots ist fest:
//!
//! 1. Feste Lasten: Grundlast, Haushaltsgeräte, Laden der E-Autos (samt Verlusten).
//! 2. PV-Direktverbrauch (Wahrscheinlichkeitstabelle).
//! 3. Akkus decken die Restlast in ihrer Reihenfolge, je bis zu Entladegrenze, Wechselrichter
//!    und Ladestand. Mit Bezugsgrenze decken danach die gehaltenen Akkus, die Spitzen kappen, nur die
//!    Last darüber.
//! 4. PV-Überschuss lädt der Reihe nach die Akkus, die aus PV laden dürfen (mit [`PV_CHARGE_OVERFLOW`] nur der
//!    Teil über der Einspeisegrenze).
//! 5. Der Rest wird bis zur Wechselrichterleistung eingespeist, darüber abgeregelt (Verlust).
//! 6. Direktvermarktung: Akkus mit Exportstufe entladen ins Netz.
//! 7. Netzladen der Akkus; seine AC-Energie ist Last und Netzbezug. Akkus, die Spitzen kappen, kommen
//!    zuletzt und laden nur mit dem, was von der Bezugsgrenze übrig ist.
//! 8. Direktvermarktung bei negativem Tarif: keine Einspeisung, die Energie ist Verlust.
//! 9. Eine Einspeisegrenze regelt ab (Verlust); eine Bezugsgrenze meldet nur die Überschreitung.
//!
//! Mehrere Wechselrichter teilen sich die Leistung: Der Direktverbrauch ist durch die Summe
//! begrenzt, der Rest wird nach ihrer Leistung aufgeteilt. Jeder Akku entlädt über seinen eigenen.
use crate::arr::{Arr2, Arr3};
use crate::devices::appliance::appliance_load_wh;
use crate::devices::{inverter as inv, storage as sto};
use crate::devices::{py_max, py_min};
use crate::kernel::problem::Plan;
use crate::kernel::selfconsumption::expected_direct_power_w;

// Einträge von `constants`.
pub const C_SLOT_H: usize = 0;
pub const C_FIRST_SLOT_FRACTION: usize = 1;
pub const C_DIRECT_MARKETING: usize = 2;
pub const C_IMPORT_LIMIT_W: usize = 3;
pub const C_EXPORT_LIMIT_W: usize = 4;

/// Werte von `battery_pv_charge` ab 2 (sonst 0 = aus, 1 = an): gestrecktes Laden. `2 + r` heißt, der Akku nimmt vom
/// PV-Überschuss das Größere aus dem Überlauf (Teil über der Einspeisegrenze) und der Mindestleistung `r` als Anteil
/// der Nennladeleistung (`0 ≤ r ≤ 1`). Zusatz gegenüber dem Original; die Suche erzeugt ihn nie, nur `search::stretch`.
pub const PV_CHARGE_OVERFLOW: f64 = 2.0;

/// Werte von `battery_export` ab 2: `2 + Stufe` speist auch ohne Direktvermarktung ein, um vor einem Überlauf Platz zu
/// schaffen. Zusatz gegenüber dem Original; die Suche erzeugt ihn nie, nur `search::stretch` mit eigener Freigabe.
pub const EXPORT_FOR_ROOM: f64 = 2.0;

// Zeilen des Ergebnisfelds `series` (ein Wert je simuliertem Slot).
pub const SR_LOAD: usize = 0;
pub const SR_FEED_IN: usize = 1;
pub const SR_IMPORT: usize = 2;
pub const SR_COST: usize = 3;
pub const SR_REVENUE: usize = 4;
pub const SR_LOSSES: usize = 5;
pub const SR_APPLIANCE: usize = 6;
pub const SR_IMPORT_EXCESS: usize = 7;
pub const SR_EXPORT_CURTAILED: usize = 8;
pub const SR_BALANCE_RESIDUAL: usize = 9;
pub const SR_VEHICLE_LOSS: usize = 10;
/// PV, die weder lädt noch durch die Wechselrichter passt (nur Zusatz für das gestreckte Laden, nicht in Python).
pub const SR_INVERTER_CURTAILED: usize = 11;
pub const N_SERIES: usize = 12;

// Zeilen des Ergebnisfelds `device` (je Speicher und Slot).
pub const DV_SOC_PCT: usize = 0; // am Slotbeginn
pub const DV_SOC_WH: usize = 1; // am Slotbeginn
pub const DV_CHARGE_RAW: usize = 2; // aufgenommene Energie vor dem Ladewirkungsgrad
pub const DV_CHARGE_STORED: usize = 3;
pub const DV_DISCHARGE_RAW: usize = 4; // aus dem Speicher entnommen
pub const DV_DISCHARGE_DC: usize = 5; // auf der DC-Seite geliefert
pub const DV_DISCHARGE_AC: usize = 6; // auf der AC-Seite geliefert (Akkus)
pub const DV_PV_CHARGE_RAW: usize = 7; // Rohladeenergie aus PV-Überschuss
pub const DV_GRID_CHARGE_AC: usize = 8; // AC-Netzenergie für das Laden
pub const N_DEVICE: usize = 9;

// Einträge des Ergebnisfelds `totals`.
pub const TO_COST: usize = 0;
pub const TO_REVENUE: usize = 1;
pub const TO_BALANCE: usize = 2;
pub const TO_LOSSES: usize = 3;
pub const TO_IMPORT_EXCESS: usize = 4;
pub const TO_EXPORT_CURTAILED: usize = 5;
pub const N_TOTALS: usize = 6;

/// AC-Exportgrenze der Nennentladung eines Akkus auf der gewählten Stufe [Wh].
#[inline]
pub fn rated_export_energy_ac_wh(
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    battery: usize,
    export_factor: f64,
    slot_h: f64,
    scale: f64,
) -> f64 {
    let rated_dc = sto::rated_discharge_energy_dc_wh(s_fields, s_tables, battery, scale) * export_factor;
    rated_dc * inv::dc_to_ac_efficiency_at(i_fields, curve_x, curve_y, inverter, rated_dc, slot_h, scale)
}

/// Entlädt einen Akku über seinen Wechselrichter, um `requested_ac_wh` (AC-Seite) zu liefern.
/// `floor_wh` ist die Entladeuntergrenze des Akkus in diesem Slot (siehe `sto::discharge`).
/// Rückgabe: `(delivered_ac_wh, losses_wh)` samt Entlade- und Wechselrichterverlusten.
#[inline]
pub fn discharge_to_ac(
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    soc: &mut [f64],
    discharged_raw: &mut [f64],
    discharged_dc: &mut [f64],
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    inverter: usize,
    battery: usize,
    requested_ac_wh: f64,
    limit_factor: f64,
    slot_h: f64,
    scale: f64,
    floor_wh: f64,
) -> (f64, f64) {
    if requested_ac_wh <= 0.0 || limit_factor <= 0.0 {
        return (0.0, 0.0);
    }
    let points = i_fields[(inverter, inv::F_DC_TO_AC_POINTS)] as usize;
    let efficiency = if points == 0 {
        i_fields[(inverter, inv::F_DC_TO_AC_EFFICIENCY)]
    } else {
        inv::dc_to_ac_efficiency_at(i_fields, curve_x, curve_y, inverter, requested_ac_wh, slot_h, scale)
    };
    let dc_request = requested_ac_wh / efficiency;
    let (delivered_dc, discharge_losses) =
        sto::discharge(s_fields, s_tables, soc, discharged_raw, discharged_dc, battery, dc_request, slot_h, scale, limit_factor, floor_wh);
    // Eine begrenzte Entladung wird mit dem Wirkungsgrad der tatsächlich gelieferten AC-Energie gewandelt.
    let delivered_ac = if points > 0 && delivered_dc < dc_request * (1.0 - 1e-12) {
        let rated_wh = i_fields[(inverter, inv::F_MAX_POWER_W)] * slot_h * scale;
        inv::solve_ac_for_dc_energy(curve_x, curve_y, inverter, points, delivered_dc, rated_wh, requested_ac_wh)
    } else {
        delivered_dc * efficiency
    };
    (delivered_ac, discharge_losses + (delivered_dc - delivered_ac))
}

/// Entlädt die gehaltenen Akkus, die Spitzen kappen, um den Bezug über der Grenze zu decken.
/// Ohne Grenze ist `import_cap` NaN, und jeder Vergleich damit ist falsch. `s_floor` ist die
/// Entladeuntergrenze je Speicher in diesem Slot.
/// Rückgabe: `(import_wh, losses_wh)`, also der verbleibende Bezug und die Verluste.
#[inline]
fn shave_peak(
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    soc: &mut [f64],
    discharged_raw: &mut [f64],
    discharged_dc: &mut [f64],
    discharged_ac: &mut [f64],
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    plan_discharge_limit: &Arr2<f64>,
    spare: &mut [f64],
    slot: usize,
    mut import_wh: f64,
    import_cap: f64,
    slot_h: f64,
    scale: f64,
    s_floor: &Arr2<f64>,
) -> (f64, f64) {
    let mut losses_wh = 0.0;
    for inverter in 0..i_fields.rows {
        let Some(battery) = attached_battery(i_fields, inverter) else { continue };
        let over_limit = import_wh > import_cap;
        if s_fields[(battery, sto::F_PEAK_SHAVING)] == 0.0
            || plan_discharge_limit[(battery, slot)] > 0.0
            || spare[inverter] <= 0.0
            || !over_limit
        {
            continue;
        }
        let excess = import_wh - import_cap;
        let (delivered, losses) = discharge_to_ac(
            s_fields,
            s_tables,
            soc,
            discharged_raw,
            discharged_dc,
            i_fields,
            curve_x,
            curve_y,
            inverter,
            battery,
            if spare[inverter] < excess { spare[inverter] } else { excess },
            1.0,
            slot_h,
            scale,
            s_floor[(battery, slot)],
        );
        discharged_ac[battery] += delivered;
        if delivered >= excess * (1.0 - 1e-12) {
            import_wh = import_cap; // kein Rundungsrest über der Grenze
        } else {
            import_wh -= delivered;
        }
        spare[inverter] = py_max(spare[inverter] - delivered, 0.0);
        losses_wh += losses;
    }
    (import_wh, losses_wh)
}

/// Arbeitsfelder je Speicher bzw. Wechselrichter.
const WORK_ARRAYS: usize = 11;
/// Bis zu so vielen Geräten liegen die Arbeitsfelder auf dem Stapel (die Suche ruft `run_plan`
/// millionenfach für einzelne Slots auf, da wäre jede Allokation spürbar).
const STACK_DEVICES: usize = 4;

/// Simuliert die Slots `start_slot … slots - 1` eines Plans.
///
/// `soc` ist der Ladestand je Speicher [Wh] zu Beginn und danach nach dem letzten Slot.
/// Ergebnisse: `series` `(N_SERIES, slots - start_slot)`, `device` `(Speicher, N_DEVICE, …)`,
/// `totals` `(N_TOTALS,)`. Mit `slot_soc_wh` beginnt jeder Slot mit diesem Bezugsladestand.
/// `s_floor` `(Speicher, Slots)`: gespeicherte Energie, bei der geplantes Entladen und Export stoppen,
/// wo sie über dem Mindestladestand liegt (eine Reserve); 0 für keine. Indiziert mit dem absoluten Slot.
/// `rated_export_limit_wh` ist die AC-Exportgrenze des Paars Akku/Wechselrichter [Wh]; der Lookahead
/// gibt sie vor, wenn er mehrere physische Paare als ein gemeinsames Gerät simuliert (sonst unendlich).
pub fn run_plan(
    start_slot: usize,
    soc: &mut [f64],
    constants: &[f64],
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    s_available: &Arr2<f64>,
    s_floor: &Arr2<f64>,
    batteries: usize,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    run_energy: &Arr2<f64>,
    run_slots: &[i64],
    pinned: &Arr2<f64>,
    plan_grid_charge: &Arr2<f64>,
    plan_discharge_limit: &Arr2<f64>,
    plan_pv_charge: &Arr2<f64>,
    plan_export: &Arr2<f64>,
    plan_vehicle_charge: &Arr2<f64>,
    plan_starts: &Arr2<i64>,
    series: &mut Arr2<f64>,
    device: &mut Arr3<f64>,
    totals: &mut [f64],
    slot_soc_wh: Option<&Arr2<f64>>,
    rated_export_limit_wh: f64,
) {
    let slots = pv.len();
    let storages = s_fields.rows;
    let inverters = i_fields.rows;
    let slot_h = constants[C_SLOT_H];
    let first_slot_fraction = constants[C_FIRST_SLOT_FRACTION];
    let direct_marketing = constants[C_DIRECT_MARKETING] != 0.0;
    let import_limit_w = constants[C_IMPORT_LIMIT_W];
    let export_limit_w = constants[C_EXPORT_LIMIT_W];

    // Last der Haushaltsgeräte je Slot, der Reihe nach summiert (leer ohne Geräte).
    let appliances = run_slots.len();
    let mut appliance_total = Vec::new();
    if appliances > 0 {
        appliance_total = vec![0.0; slots];
        let mut appliance_curve = vec![0.0; slots];
        for appliance in 0..appliances {
            appliance_load_wh(run_energy, run_slots, pinned, plan_starts.row(appliance), appliance, slots, &mut appliance_curve);
            for slot in 0..slots {
                appliance_total[slot] += appliance_curve[slot];
            }
        }
    }

    let devices = storages.max(inverters).max(1);
    let mut stack = [0.0; WORK_ARRAYS * STACK_DEVICES];
    let mut heap = Vec::new();
    let work: &mut [f64] = if devices <= STACK_DEVICES {
        &mut stack[..WORK_ARRAYS * devices]
    } else {
        heap.resize(WORK_ARRAYS * devices, 0.0);
        &mut heap
    };
    let (discharged_raw, work) = work.split_at_mut(devices);
    let (discharged_dc, work) = work.split_at_mut(devices);
    let (charged_raw, work) = work.split_at_mut(devices);
    let (charged_stored, work) = work.split_at_mut(devices);
    let (charge_cap, work) = work.split_at_mut(devices);
    let (pv_charged_raw, work) = work.split_at_mut(devices);
    let (grid_charged_ac, work) = work.split_at_mut(devices);
    let (grid_factor, work) = work.split_at_mut(devices);
    let (spare, work) = work.split_at_mut(devices);
    let (discharged_ac, soc_before) = work.split_at_mut(devices);

    let mut total_cost = 0.0;
    let mut total_revenue = 0.0;
    let mut total_losses = 0.0;
    let mut total_import_excess = 0.0;
    let mut total_export_curtailed = 0.0;

    for slot in start_slot..slots {
        let index = slot - start_slot;
        let scale = if slot == 0 { first_slot_fraction } else { 1.0 };
        for storage in 0..storages {
            if let Some(reference) = slot_soc_wh {
                soc[storage] = reference[(storage, index)];
            }
            discharged_raw[storage] = 0.0;
            discharged_dc[storage] = 0.0;
            charged_raw[storage] = 0.0;
            charged_stored[storage] = 0.0;
            charge_cap[storage] = f64::INFINITY;
            pv_charged_raw[storage] = 0.0;
            grid_charged_ac[storage] = 0.0;
            discharged_ac[storage] = 0.0;
            soc_before[storage] = soc[storage];
            let capacity = s_fields[(storage, sto::F_CAPACITY_WH)];
            device[(storage, DV_SOC_WH, index)] = soc[storage];
            device[(storage, DV_SOC_PCT, index)] = if capacity > 0.0 { soc[storage] / capacity * 100.0 } else { 0.0 };
        }

        let mut consumption = load[slot];
        let mut slot_losses = 0.0;
        let mut vehicle_loss = 0.0;
        let mut vehicle_input = 0.0;
        if appliances > 0 {
            consumption += appliance_total[slot];
        }
        let base_and_appliance = consumption;
        for vehicle in 0..storages - batteries {
            let storage = batteries + vehicle;
            let mut factor = plan_vehicle_charge[(vehicle, slot)];
            if s_available[(storage, slot)] == 0.0 {
                factor = 0.0;
            }
            if factor > 0.0 {
                let (stored, losses) = sto::charge(
                    s_fields,
                    s_tables,
                    s_rates,
                    soc,
                    charged_raw,
                    charged_stored,
                    charge_cap,
                    storage,
                    0.0,
                    factor,
                    true,
                    slot_h,
                    scale,
                );
                // Die Wallbox nimmt die Rohenergie auf, nicht nur die gespeicherte.
                consumption += stored + losses;
                vehicle_input += stored + losses;
                slot_losses += losses;
                vehicle_loss += losses;
            }
        }

        // Netzladestufe des Akkus je Wechselrichter, begrenzt durch dessen AC-Ladegrenze.
        for inverter in 0..inverters {
            grid_factor[inverter] = 0.0;
            let Some(battery) = attached_battery(i_fields, inverter) else { continue };
            let mut factor = plan_grid_charge[(battery, slot)];
            if factor != 0.0 {
                factor = inv::ac_charge_factor(i_fields, s_fields[(battery, sto::F_MAX_CHARGE_W)], inverter, factor);
            }
            grid_factor[inverter] = factor;
            if factor > 0.0 && i_fields[(inverter, inv::F_AC_LIMITS_TOTAL_CHARGE)] != 0.0 {
                // Die Vorgabe begrenzt die gesamte Ladeleistung, PV eingeschlossen.
                let mut cap = s_fields[(battery, sto::F_MAX_CHARGE_W)] * slot_h * scale * factor;
                cap = py_max(cap, 0.0);
                if cap < charge_cap[battery] {
                    charge_cap[battery] = cap;
                }
            }
        }

        // --- Wechselrichter: Direktverbrauch, Entladen, PV-Laden, Einspeisung ---
        let generation = py_max(pv[slot], 0.0);
        let demand = py_max(consumption, 0.0);
        let mut capacity_total = 0.0;
        for inverter in 0..inverters {
            capacity_total += i_fields[(inverter, inv::F_MAX_POWER_W)] * slot_h * scale;
        }
        let slot_hours = slot_h * scale;
        let mut direct_pv = 0.0;
        if generation > 0.0 && demand > 0.0 {
            let expected_w = expected_direct_power_w(demand / slot_hours, generation / slot_hours, load_axis, load_levels, load_values);
            direct_pv = expected_w * slot_hours;
        }
        direct_pv = py_max(direct_pv, 0.0);
        direct_pv = py_min(direct_pv, generation);
        direct_pv = py_min(direct_pv, demand);
        direct_pv = py_min(direct_pv, capacity_total);
        let mut remaining_load = py_max(demand - direct_pv, 0.0);
        let pv_surplus = py_max(generation - direct_pv, 0.0);
        let capacity_left = py_max(capacity_total - direct_pv, 0.0);
        for inverter in 0..inverters {
            if inverters == 1 {
                spare[inverter] = capacity_left;
            } else if capacity_total == 0.0 {
                spare[inverter] = 0.0; // alle Wechselrichter sind auf null abgeregelt
            } else {
                let share = i_fields[(inverter, inv::F_MAX_POWER_W)] * slot_h * scale / capacity_total;
                spare[inverter] = capacity_left * share;
            }
        }

        let mut losses_inverter = 0.0;
        let mut inverter_curtailed = 0.0;
        let mut feed_in = 0.0;
        // Die Einspeisegrenze ist physikalisch (NaN: keine, jeder Vergleich damit ist falsch).
        let export_cap = export_limit_w * slot_h * scale;
        // Akkus decken die Restlast.
        for inverter in 0..inverters {
            let Some(battery) = attached_battery(i_fields, inverter) else { continue };
            if remaining_load <= 0.0 || spare[inverter] <= 0.0 {
                continue;
            }
            let requested = if spare[inverter] < remaining_load { spare[inverter] } else { remaining_load };
            let (delivered, losses) = discharge_to_ac(
                s_fields,
                s_tables,
                soc,
                discharged_raw,
                discharged_dc,
                i_fields,
                curve_x,
                curve_y,
                inverter,
                battery,
                requested,
                plan_discharge_limit[(battery, slot)],
                slot_h,
                scale,
                s_floor[(battery, slot)],
            );
            discharged_ac[battery] += delivered;
            remaining_load = py_max(remaining_load - delivered, 0.0);
            spare[inverter] = py_max(spare[inverter] - delivered, 0.0);
            losses_inverter += losses;
        }
        // Gehaltene Akkus, die Spitzen kappen, decken nur die Last über der Bezugsgrenze (NaN: keine), bevor PV
        // lädt oder eingespeist wird. Das Netzladen anderer Akkus decken sie nicht: Es bleibt eine
        // Überschreitung mit ihrer Strafe.
        let import_cap = import_limit_w * slot_h * scale;
        let (left, losses) = shave_peak(
            s_fields,
            s_tables,
            soc,
            discharged_raw,
            discharged_dc,
            discharged_ac,
            i_fields,
            curve_x,
            curve_y,
            plan_discharge_limit,
            spare,
            slot,
            remaining_load,
            import_cap,
            slot_h,
            scale,
            s_floor,
        );
        remaining_load = left;
        losses_inverter += losses;
        let mut grid_import = remaining_load;

        if pv_surplus != 0.0 {
            let mut remaining_surplus = pv_surplus;
            for inverter in 0..inverters {
                let Some(battery) = attached_battery(i_fields, inverter) else { continue };
                let pv_charge = plan_pv_charge[(battery, slot)];
                if remaining_surplus <= 0.0 || pv_charge == 0.0 {
                    continue;
                }
                let mut offered = remaining_surplus;
                if pv_charge >= PV_CHARGE_OVERFLOW {
                    // Nur der Teil, den weder Einspeisegrenze noch Wechselrichter durchlassen (NaN: keine Grenze).
                    let mut feedable: f64 = spare[..inverters].iter().sum();
                    if export_cap < feedable {
                        feedable = export_cap;
                    }
                    let base = (pv_charge - PV_CHARGE_OVERFLOW) * s_fields[(battery, sto::F_MAX_CHARGE_W)] * slot_h * scale;
                    offered = py_max(remaining_surplus - feedable, py_min(base, remaining_surplus));
                    if offered <= 0.0 {
                        continue;
                    }
                }
                let (stored, losses) = sto::charge(
                    s_fields,
                    s_tables,
                    s_rates,
                    soc,
                    charged_raw,
                    charged_stored,
                    charge_cap,
                    battery,
                    offered,
                    0.0,
                    false,
                    slot_h,
                    scale,
                );
                remaining_surplus = remaining_surplus - stored - losses;
                if remaining_surplus < 0.0 {
                    remaining_surplus = 0.0;
                }
                losses_inverter += losses;
                pv_charged_raw[battery] += stored + losses;
            }
            let mut spare_total = 0.0;
            for inverter in 0..inverters {
                spare_total += spare[inverter];
            }
            let pv_feed_in = if spare_total < remaining_surplus { spare_total } else { remaining_surplus };
            feed_in += pv_feed_in;
            for inverter in 0..inverters {
                if inverters == 1 {
                    spare[inverter] = py_max(spare[inverter] - pv_feed_in, 0.0);
                } else if spare_total > 0.0 {
                    spare[inverter] = py_max(spare[inverter] - pv_feed_in * spare[inverter] / spare_total, 0.0);
                }
            }
            // PV, die weder lädt noch durch den Wechselrichter passt, wird abgeregelt (Verlust).
            let curtailed = py_max(remaining_surplus - pv_feed_in, 0.0);
            losses_inverter += curtailed;
            inverter_curtailed = curtailed;
        }

        // Akkus speisen ins Netz ein (Direktvermarktung oder Platz schaffen, positiver Tarif).
        for inverter in 0..inverters {
            let Some(battery) = attached_battery(i_fields, inverter) else { continue };
            let mut export_factor = plan_export[(battery, slot)];
            let for_room = export_factor >= EXPORT_FOR_ROOM;
            if !(direct_marketing || for_room) || tariff[slot] <= 0.0 {
                continue;
            }
            if for_room {
                export_factor -= EXPORT_FOR_ROOM;
            }
            if export_factor <= 0.0 || spare[inverter] <= 0.0 {
                continue;
            }
            export_factor = py_min(export_factor, 1.0);
            let remaining_dc = sto::remaining_discharge_energy_dc_wh(
                s_fields,
                s_tables,
                soc[battery],
                discharged_raw[battery],
                battery,
                slot_h,
                scale,
                s_floor[(battery, slot)],
            );
            let remaining_ac =
                remaining_dc * inv::dc_to_ac_efficiency_at(i_fields, curve_x, curve_y, inverter, remaining_dc, slot_h, scale);
            let rated_ac =
                rated_export_energy_ac_wh(s_fields, s_tables, i_fields, curve_x, curve_y, inverter, battery, export_factor, slot_h, scale);
            // min() mit vier Werten wie in numba: der Reihe nach, ein Wert ersetzt nur, wenn er kleiner ist.
            let mut export_capacity = py_min(py_min(py_min(spare[inverter], remaining_ac), rated_ac), rated_export_limit_wh);
            // Der Wechselrichter entnimmt keine Akkuenergie, die die Grenze abregeln würde.
            if export_cap - feed_in < export_capacity {
                export_capacity = export_cap - feed_in;
            }
            let (delivered, losses) = discharge_to_ac(
                s_fields,
                s_tables,
                soc,
                discharged_raw,
                discharged_dc,
                i_fields,
                curve_x,
                curve_y,
                inverter,
                battery,
                export_capacity,
                1.0,
                slot_h,
                scale,
                s_floor[(battery, slot)],
            );
            discharged_ac[battery] += delivered;
            spare[inverter] = py_max(spare[inverter] - delivered, 0.0);
            feed_in += delivered;
            losses_inverter += losses;
        }

        // Netzladen: seine AC-Energie ist Last und Netzbezug. Akkus, die Spitzen kappen, kommen zuletzt,
        // denn nur sie werden auf den Rest der Grenze gekürzt.
        for last in [false, true] {
            for inverter in 0..inverters {
                let mut factor = grid_factor[inverter];
                if factor <= 0.0 {
                    continue;
                }
                // Ohne Akku ist der Faktor 0 (siehe oben).
                let Some(battery) = attached_battery(i_fields, inverter) else { continue };
                let cut = s_fields[(battery, sto::F_PEAK_SHAVING)] != 0.0 && !import_cap.is_nan();
                if cut != last {
                    continue;
                }
                let points = i_fields[(inverter, inv::F_AC_TO_DC_POINTS)] as usize;
                let limits_total = i_fields[(inverter, inv::F_AC_LIMITS_TOTAL_CHARGE)] != 0.0;
                let mut headroom = f64::INFINITY;
                if cut {
                    // Die Stufe vor dem Laden kürzen, damit eine kleinere weiter als angefordert gilt.
                    headroom = py_max(import_cap - grid_import, 0.0);
                    let rated_wh = i_fields[(inverter, inv::F_MAX_POWER_W)] * slot_h * scale;
                    let dc_headroom = if points > 0 {
                        // Ohne Nennleistung rechnet das Laden unten mit dem letzten Kurvenpunkt
                        // (solve_ac_for_charge_dc_energy); die Kappung ebenso (Fix e6e56592).
                        let headroom_load = if rated_wh > 0.0 { headroom / rated_wh } else { f64::INFINITY };
                        headroom * inv::interpolate_curve_points(curve_x, curve_y, inverter, inv::AC_TO_DC, points, headroom_load)
                    } else {
                        headroom * i_fields[(inverter, inv::F_AC_TO_DC_EFFICIENCY)]
                    };
                    let mut level_wh = s_fields[(battery, sto::F_MAX_CHARGE_W)] * slot_h * scale;
                    if !limits_total {
                        // Die Stufe gilt für das, was das PV-Laden vom Slot übrig lässt.
                        level_wh = py_min(level_wh, charge_cap[battery]) - charged_raw[battery];
                    }
                    if level_wh * factor > dc_headroom {
                        factor = dc_headroom / level_wh;
                    }
                    if factor <= 0.0 {
                        continue;
                    }
                }
                let (request_wh, level) =
                    if limits_total { (s_fields[(battery, sto::F_MAX_CHARGE_W)] * slot_h * scale * factor, 0.0) } else { (0.0, factor) };
                let (stored, battery_losses) = sto::charge(
                    s_fields,
                    s_tables,
                    s_rates,
                    soc,
                    charged_raw,
                    charged_stored,
                    charge_cap,
                    battery,
                    request_wh,
                    level,
                    !limits_total,
                    slot_h,
                    scale,
                );
                let dc_energy = stored + battery_losses;
                let mut ac_energy = if points > 0 {
                    let rated_wh = i_fields[(inverter, inv::F_MAX_POWER_W)] * slot_h * scale;
                    inv::solve_ac_for_charge_dc_energy(curve_x, curve_y, inverter, points, dc_energy, rated_wh)
                } else {
                    dc_energy / i_fields[(inverter, inv::F_AC_TO_DC_EFFICIENCY)]
                };
                if headroom < ac_energy && ac_energy <= headroom * (1.0 + 1e-9) {
                    ac_energy = headroom; // kein Rundungsrest über der Grenze
                }
                consumption += ac_energy;
                grid_import += ac_energy;
                slot_losses += battery_losses + (ac_energy - dc_energy);
                grid_charged_ac[battery] += ac_energy;
            }
        }

        // Direktvermarktung: bei negativem Tarif wird nichts eingespeist.
        if direct_marketing && tariff[slot] < 0.0 && feed_in > 0.0 {
            slot_losses += feed_in;
            feed_in = 0.0;
        }

        // Der Wechselrichter regelt PV über der Einspeisegrenze ab (Verlust).
        let mut export_curtailed = 0.0;
        if feed_in > export_cap {
            export_curtailed = feed_in - export_cap;
            feed_in = export_cap;
            slot_losses += export_curtailed;
        }

        let slot_total_losses = slot_losses + losses_inverter;
        let grid_cost = grid_import * price[slot];
        let mut lcos_cost = 0.0;
        for battery in 0..batteries {
            lcos_cost += discharged_dc[battery] * s_fields[(battery, sto::F_LCOS_PER_KWH)] / 1000.0;
        }
        let cost = grid_cost + lcos_cost;
        let revenue = feed_in * tariff[slot];

        // Energiebilanz des Slots: Quellen minus Senken, bis auf Rundung null.
        let mut sources = generation + grid_import;
        let sinks = base_and_appliance + vehicle_input + feed_in + (slot_total_losses - vehicle_loss);
        for battery in 0..batteries {
            sources += soc_before[battery] - soc[battery];
        }

        series[(SR_LOAD, index)] = consumption;
        series[(SR_FEED_IN, index)] = feed_in;
        series[(SR_IMPORT, index)] = grid_import;
        series[(SR_COST, index)] = cost;
        series[(SR_REVENUE, index)] = revenue;
        series[(SR_LOSSES, index)] = slot_total_losses;
        series[(SR_APPLIANCE, index)] = if appliances > 0 { appliance_total[slot] } else { 0.0 };
        let mut import_excess = 0.0;
        if !import_limit_w.is_nan() {
            import_excess = py_max(grid_import - import_limit_w * slot_h * scale, 0.0);
        }
        series[(SR_IMPORT_EXCESS, index)] = import_excess;
        series[(SR_EXPORT_CURTAILED, index)] = export_curtailed;
        series[(SR_BALANCE_RESIDUAL, index)] = sources - sinks;
        series[(SR_VEHICLE_LOSS, index)] = vehicle_loss;
        series[(SR_INVERTER_CURTAILED, index)] = inverter_curtailed;
        for storage in 0..storages {
            device[(storage, DV_CHARGE_RAW, index)] = charged_raw[storage];
            device[(storage, DV_CHARGE_STORED, index)] = charged_stored[storage];
            device[(storage, DV_DISCHARGE_RAW, index)] = discharged_raw[storage];
            device[(storage, DV_DISCHARGE_DC, index)] = discharged_dc[storage];
            device[(storage, DV_DISCHARGE_AC, index)] = discharged_ac[storage];
            device[(storage, DV_PV_CHARGE_RAW, index)] = pv_charged_raw[storage];
            device[(storage, DV_GRID_CHARGE_AC, index)] = grid_charged_ac[storage];
        }

        total_cost += cost;
        total_revenue += revenue;
        total_losses += slot_total_losses;
        total_import_excess += import_excess;
        total_export_curtailed += export_curtailed;
    }

    totals[TO_COST] = total_cost;
    totals[TO_REVENUE] = total_revenue;
    totals[TO_BALANCE] = total_cost - total_revenue;
    totals[TO_LOSSES] = total_losses;
    totals[TO_IMPORT_EXCESS] = total_import_excess;
    totals[TO_EXPORT_CURTAILED] = total_export_curtailed;
}

/// Akku des Wechselrichters oder `None` (im Original Index -1).
#[inline]
fn attached_battery(i_fields: &Arr2<f64>, inverter: usize) -> Option<usize> {
    let battery = i_fields[(inverter, inv::F_BATTERY)];
    (battery >= 0.0).then_some(battery as usize)
}

/// Simuliert viele Pläne ab Slot 0 und schreibt nur ihre Summen `(Pläne, N_TOTALS)`.
/// Statt gestapelter Felder stehen hier die Pläne selbst; fehlende Startslots
/// zählen wie im Original als -1 (nicht laufen).
pub fn run_batch(
    soc_start: &[f64],
    constants: &[f64],
    pv: &[f64],
    load: &[f64],
    price: &[f64],
    tariff: &[f64],
    load_axis: &[f64],
    load_levels: &[f64],
    load_values: &Arr2<f64>,
    s_fields: &Arr2<f64>,
    s_tables: &Arr3<f64>,
    s_rates: &Arr2<f64>,
    s_available: &Arr2<f64>,
    s_floor: &Arr2<f64>,
    batteries: usize,
    i_fields: &Arr2<f64>,
    curve_x: &Arr3<f64>,
    curve_y: &Arr3<f64>,
    run_energy: &Arr2<f64>,
    run_slots: &[i64],
    pinned: &Arr2<f64>,
    plans: &[Plan],
    totals: &mut Arr2<f64>,
) {
    let slots = pv.len();
    let mut series = Arr2::filled(N_SERIES, slots, 0.0);
    let mut device = Arr3::filled(s_fields.rows, N_DEVICE, slots, 0.0);
    let mut soc = soc_start.to_vec();
    for (position, plan) in plans.iter().enumerate() {
        soc.copy_from_slice(soc_start);
        run_plan(
            0,
            &mut soc,
            constants,
            pv,
            load,
            price,
            tariff,
            load_axis,
            load_levels,
            load_values,
            s_fields,
            s_tables,
            s_rates,
            s_available,
            s_floor,
            batteries,
            i_fields,
            curve_x,
            curve_y,
            run_energy,
            run_slots,
            pinned,
            &plan.battery_grid_charge,
            &plan.battery_discharge_limit,
            &plan.battery_pv_charge,
            &plan.battery_export,
            &plan.vehicle_charge,
            &plan.appliance_starts,
            &mut series,
            &mut device,
            totals.row_mut(position),
            None,
            f64::INFINITY,
        );
    }
}
