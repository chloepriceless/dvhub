//! Haushaltsgeräte (Port von `devices/models/appliance.py`).
use crate::arr::Arr2;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ApplianceParams {
    /// Energie je Slot eines vollen Laufs [Wh], ab seinem Startslot.
    pub run_energy_wh: Vec<f64>,
    /// Feste Last je Slot des Horizonts [Wh], z. B. der Rest eines laufenden Programms.
    pub pinned_load_wh: Option<Vec<f64>>,
}

/// Geräteparameter als flache Felder `(run_energy, run_slots, pinned)`.
pub fn pack_appliances(appliances: &[ApplianceParams], slots: usize) -> (Arr2<f64>, Vec<i64>, Arr2<f64>) {
    let count = appliances.len();
    let width = appliances.iter().map(|a| a.run_energy_wh.len()).max().unwrap_or(1);
    let mut run_energy = Arr2::filled(count, width.max(1), 0.0);
    let mut run_slots = vec![0i64; count];
    let mut pinned = Arr2::filled(count, slots, 0.0);
    for (index, appliance) in appliances.iter().enumerate() {
        run_energy.row_mut(index)[..appliance.run_energy_wh.len()].copy_from_slice(&appliance.run_energy_wh);
        run_slots[index] = appliance.run_energy_wh.len() as i64;
        if let Some(load) = &appliance.pinned_load_wh {
            let length = slots.min(load.len());
            pinned.row_mut(index)[..length].copy_from_slice(&load[..length]);
        }
    }
    (run_energy, run_slots, pinned)
}

/// Schreibt die Lastkurve eines Geräts [Wh je Slot] nach `out`.
///
/// Startslots ab `slots` fügen wie im Original (leere Schleife) nichts hinzu; negative heißen „nicht laufen“.
pub fn appliance_load_wh(
    run_energy: &Arr2<f64>,
    run_slots: &[i64],
    pinned: &Arr2<f64>,
    starts: &[i64],
    appliance: usize,
    slots: usize,
    out: &mut [f64],
) {
    out[..slots].copy_from_slice(&pinned.row(appliance)[..slots]);
    let energy = run_energy.row(appliance);
    for &start in starts {
        if start < 0 {
            continue;
        }
        let length = run_slots[appliance].min(slots as i64 - start);
        for offset in 0..length.max(0) as usize {
            out[start as usize + offset] += energy[offset];
        }
    }
}
