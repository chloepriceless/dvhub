//! Port von `optimization/search/heatplan.py`: der Wärmeplan eines Wärmegeräts als exakte Lösung eines linearen
//! Programms (HiGHS 1.12.0 wie in scipy 1.17.1, `dvhub-highs`). Die Kostenkurve je Slot kommt aus
//! `dpkernel::thermal_cost_curve`; ihre untere konvexe Hülle steht als Epigraph im Programm. Die Reihenfolge der
//! Zeilen und Spalten ist die des Originals, damit HiGHS dieselbe Aufgabe sieht wie über scipy.
use crate::arr::Arr2;
use crate::devices::py_max;
use crate::devices::thermal::{ELECTRIC_LIMIT_TOLERANCE_W, RUN_TOLERANCE_W, ThermalParams, UNDER_TIER_WIDTHS_K, clip_heat_plan};

/// Wärme darunter gilt als numerischer Staub des Lösers und wird 0 [W].
pub const DUST_HEAT_W: f64 = 1e-3;

/// `np.maximum` für zwei Zahlen (NaN breitet sich aus).
fn np_maximum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a >= b {
        a
    } else {
        b
    }
}

/// `np.minimum` für zwei Zahlen (NaN breitet sich aus).
fn np_minimum(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a <= b {
        a
    } else {
        b
    }
}

/// Wärmestufen, bei denen die Kostenkurve jedes Slots gerechnet wird [W]: 0, die Hälfte der ersten Betriebswärme, die
/// Betriebspunkte und die Mitten dazwischen; ein Slot, in dem die Wärmepumpe nicht laufen darf, hat nur 0.
/// Liefert `(levels, counts)`: `levels` hat Form `(Slots, meiste Stufen)`, je Zeile aufsteigend, mit dem letzten Wert
/// aufgefüllt.
pub fn heat_levels(unit: &ThermalParams) -> Result<(Arr2<f64>, Vec<usize>), String> {
    let limit = unit.heat_limit_w();
    let mut rows: Vec<Vec<f64>> = Vec::with_capacity(unit.slots());
    for slot in 0..unit.slots() {
        if limit[slot] <= RUN_TOLERANCE_W {
            rows.push(vec![0.0]);
            continue;
        }
        let count = unit.operating_count[slot];
        let points: Vec<f64> = unit.operating_heat_w.row(slot)[..count].iter().copied().filter(|&p| p > RUN_TOLERANCE_W).collect();
        let Some(&first) = points.first() else {
            return Err("heat_levels: ein lauffähiger Slot ohne Betriebspunkt über der Toleranz.".to_string());
        };
        let mut row = vec![0.0, 0.5 * first];
        row.extend(&points);
        row.extend(points.windows(2).map(|w| 0.5 * (w[1] + w[0])));
        // np.unique: sortieren, gleiche Werte einmal
        row.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        row.dedup();
        rows.push(row);
    }
    let counts: Vec<usize> = rows.iter().map(Vec::len).collect();
    let width = counts.iter().copied().max().unwrap_or(1);
    let mut levels = Arr2::filled(unit.slots(), width, 0.0);
    for (slot, row) in rows.iter().enumerate() {
        for (k, &value) in row.iter().enumerate() {
            levels[(slot, k)] = value;
        }
        let last = row.last().copied().unwrap_or(0.0);
        for k in row.len()..width {
            levels[(slot, k)] = last;
        }
    }
    Ok((levels, counts))
}

/// Ecken (aufsteigend in x) der unteren konvexen Hülle der Punkte `(x, y)`.
pub fn lower_hull(x: &[f64], y: &[f64]) -> Vec<(f64, f64)> {
    let mut hull: Vec<(f64, f64)> = Vec::new();
    let mut order: Vec<usize> = (0..x.len()).collect();
    order.sort_by(|&a, &b| x[a].partial_cmp(&x[b]).unwrap_or(std::cmp::Ordering::Equal)); // stabil wie argsort(kind="stable")
    for index in order {
        let point = (x[index], y[index]);
        if let Some(last) = hull.last_mut()
            && (point.0 - last.0).abs() < 1e-12
        {
            if point.1 < last.1 {
                *last = point;
            }
            continue;
        }
        while hull.len() >= 2 {
            let (a, b) = (hull[hull.len() - 2], hull[hull.len() - 1]);
            if (b.0 - a.0) * (point.1 - a.1) - (b.1 - a.1) * (point.0 - a.0) <= 0.0 {
                hull.pop();
            } else {
                break;
            }
        }
        hull.push(point);
    }
    hull
}

/// `(Steigung, Achsenabschnitt)` der Strecken einer Hülle.
pub fn hull_segments(hull: &[(f64, f64)]) -> Vec<(f64, f64)> {
    hull.windows(2)
        .map(|w| {
            let slope = (w[1].1 - w[0].1) / (w[1].0 - w[0].0);
            (slope, w[0].1 - slope * w[0].0)
        })
        .collect()
}

/// Zeilen einer dünnbesetzten Nebenbedingungsmatrix mit rechten Seiten.
#[derive(Default)]
struct Rows {
    entries: Vec<Vec<(usize, f64)>>,
    rhs: Vec<f64>,
}

impl Rows {
    fn add(&mut self, entries: &[(usize, f64)], rhs: f64) {
        self.entries.push(entries.to_vec());
        self.rhs.push(rhs);
    }
}

/// Spaltenweise Matrix beider Blöcke übereinander (erst Ungleichungen, dann Gleichungen), wie scipy sie HiGHS gibt:
/// je Spalte nach Zeile aufsteigend, doppelte Einträge addiert, ausdrückliche Nullen bleiben.
fn csc(columns: usize, blocks: [&Rows; 2]) -> (Vec<i32>, Vec<i32>, Vec<f64>) {
    let mut per_column: Vec<Vec<(i32, f64)>> = vec![Vec::new(); columns];
    let mut row_offset = 0usize;
    for block in blocks {
        for (r, entries) in block.entries.iter().enumerate() {
            let row = (row_offset + r) as i32;
            for &(column, value) in entries {
                match per_column[column].last_mut() {
                    Some(last) if last.0 == row => last.1 += value,
                    _ => per_column[column].push((row, value)),
                }
            }
        }
        row_offset += block.entries.len();
    }
    let mut start = vec![0i32];
    let (mut index, mut data) = (Vec::new(), Vec::new());
    for column in per_column {
        for (row, value) in column {
            index.push(row);
            data.push(value);
        }
        start.push(index.len() as i32);
    }
    (start, index, data)
}

/// Einstellungen des Heizplans (Python: Schlüsselwortargumente von `plan_heat`).
#[derive(Clone, Copy, Debug)]
pub struct HeatPrices {
    /// Preis je Kelvinstunde außerhalb des Komfortbands [EUR/Kh]
    pub comfort_price: f64,
    /// Preis je Kelvinstunde unter dem Schutzminimum [EUR/Kh]
    pub protection_price: f64,
    /// Endwert je Wh Wärme unter dem Bezugszustand [EUR/Wh]
    pub heat_value_per_wh: f64,
}

/// `first_heat_w` (EOS d461b80d): Wärme des ersten Betriebspunkts mit Wärme je Slot [W]. Ohne Mindestmodulation beginnt
/// die Tabelle eines Slots bei 0 W; der Maßstab der Laufzeit im Programm ist dann der nächste Punkt. Ein Slot ohne
/// Wärme bekommt die Toleranz `RUN_TOLERANCE_W` (vorher zählte jede Wärme relativ zu 0 W als Tausende Starts).
pub fn first_heat_w(unit: &ThermalParams) -> Vec<f64> {
    (0..unit.slots())
        .map(|slot| {
            let count = unit.operating_count[slot];
            unit.operating_heat_w.row(slot)[..count].iter().copied().find(|&p| p > RUN_TOLERANCE_W).unwrap_or(RUN_TOLERANCE_W)
        })
        .collect()
}

/// Der Wärmeplan, der das lineare Programm des Moduls minimiert [W], und die Zahl der Slots, die das Zurückschneiden
/// auf das Machbare geändert hat. `None`: das Gerät kann nie laufen, der Löser scheitert oder die Eingabe ist nicht endlich.
pub fn plan_heat(
    unit: &ThermalParams,
    levels: &Arr2<f64>,
    counts: &[usize],
    curve: &crate::arr::Arr3<f64>,
    prices: HeatPrices,
    time_limit_s: Option<f64>,
) -> Option<(Vec<f64>, usize)> {
    let slots = unit.slots();
    let states = unit.states();
    let top = unit.heat_limit_w();
    if !top.iter().any(|&t| t > RUN_TOLERANCE_W) {
        return None;
    }
    let hours = &unit.slot_hours;
    let protection = &unit.protection_min_c;
    let fixed = &unit.fixed_power_w;
    let limit_w = unit.max_electric_power_w;
    // Reihenfolge der Variablen: Wärme, Epigraph, Rampe, unter, über, Schutz (je Slot), zweite und dritte Stufe der
    // Unterschreitung eines gewichteten Geräts, die Temperaturen (zustandsweise), der Endwert-Schlupf je Zustand.
    let (q0, z0, s0, un0, ov0, pr0, un1, un2) = (0, slots, 2 * slots, 3 * slots, 4 * slots, 5 * slots, 6 * slots, 7 * slots);
    let tiered = unit.tiered();
    let t0 = (if tiered { 8 } else { 6 }) * slots;
    let short0 = t0 + states * slots;
    let count = short0 + states;
    let mut cost = vec![0.0; count];
    let mut lower = vec![0.0; count];
    let mut upper = vec![f64::INFINITY; count];
    lower[z0..z0 + slots].fill(f64::NEG_INFINITY);
    lower[t0..short0].fill(f64::NEG_INFINITY);
    if tiered {
        upper[un0..un0 + slots].fill(UNDER_TIER_WIDTHS_K[0]);
        upper[un1..un1 + slots].fill(UNDER_TIER_WIDTHS_K[1]);
    }
    let mut inequality = Rows::default();
    let mut equality = Rows::default();
    let mut start_w = vec![0.0; slots];
    let scalars = unit.running_auxiliary_power_w;
    let first = first_heat_w(unit);
    for slot in 0..slots {
        let n_levels = counts[slot];
        let slot_levels = &levels.row(slot)[..n_levels];
        let no_start: Vec<f64> = (0..n_levels).map(|k| curve[(slot, k, 0)] - curve[(slot, 0, 0)]).collect();
        let runnable = top[slot] > RUN_TOLERANCE_W && (!limit_w.is_finite() || fixed[slot] <= limit_w + ELECTRIC_LIMIT_TOLERANCE_W);
        upper[q0 + slot] = if runnable { top[slot] } else { 0.0 };
        cost[z0 + slot] = 1.0;
        let hull = lower_hull(slot_levels, &no_start);
        if hull.len() == 1 {
            inequality.add(&[(z0 + slot, -1.0)], -hull[0].1);
        }
        for (slope, intercept) in hull_segments(&hull) {
            inequality.add(&[(q0 + slot, slope), (z0 + slot, -1.0)], -intercept);
        }
        upper[s0 + slot] = top[slot] / first[slot];
        if runnable {
            let top_level = n_levels - 1;
            // Preis der Energie eines vollen Starts je Einheit Rampe (Energie kostet nur).
            cost[s0 + slot] = py_max(curve[(slot, top_level, 1)] - curve[(slot, top_level, 0)], 0.0);
            start_w[slot] = (unit.startup_energy_wh + unit.startup_warmup_s / 3600.0 * unit.operating_electric_w[(slot, 0)]) / hours[slot];
            // Rampe: s[t] >= Q[t] / Q_erste[t] - Q[t-1] / Q_erste[t-1].
            let mut entries = vec![(q0 + slot, 1.0 / first[slot]), (s0 + slot, -1.0)];
            let mut right = 0.0;
            if slot == 0 {
                right = if unit.initial_running { 1.0 } else { 0.0 };
            } else if top[slot - 1] > RUN_TOLERANCE_W {
                entries.push((q0 + slot - 1, -1.0 / first[slot - 1]));
            }
            inequality.add(&entries, right);
            if limit_w.is_finite() {
                let count_points = unit.operating_count[slot];
                let mut points_x = vec![0.0];
                points_x.extend(&unit.operating_heat_w.row(slot)[..count_points]);
                let mut points_y = vec![0.0];
                points_y.extend(&unit.operating_electric_w.row(slot)[..count_points]);
                for (slope, intercept) in hull_segments(&lower_hull(&points_x, &points_y)) {
                    inequality
                        .add(&[(q0 + slot, slope + scalars / first[slot]), (s0 + slot, start_w[slot])], limit_w - fixed[slot] - intercept);
                }
            }
        }
        // Dynamik: T[i, t] = Summe_j A[t, i, j] T[j, t-1] + B[t, i] Q[t] + E[t, i] T_aussen[t].
        for state in 0..states {
            let mut entries = vec![(t0 + state * slots + slot, 1.0), (q0 + slot, -unit.dynamics_b[(slot, state)])];
            let mut right = unit.dynamics_e[(slot, state)] * unit.outdoor_c[slot];
            for other in 0..states {
                let factor = unit.dynamics_a[(slot, state, other)];
                if slot == 0 {
                    right += factor * unit.initial_temperature_c[other];
                } else {
                    entries.push((t0 + other * slots + slot - 1, -factor));
                }
            }
            equality.add(&entries, right);
        }
        // Das Komfortband des nächsten Slots hält den Raum am Ende dieses Slots.
        let band = (slot + 1).min(slots - 1);
        let room = t0 + slot;
        let mut under = vec![(un0 + slot, -1.0)];
        if tiered {
            under.push((un1 + slot, -1.0));
            under.push((un2 + slot, -1.0));
        }
        let mut entries = vec![(room, -1.0)];
        entries.extend(&under);
        inequality.add(&entries, -unit.comfort_min_c[band]);
        inequality.add(&[(room, 1.0), (ov0 + slot, -1.0)], unit.comfort_max_c[band]);
        if protection[band].is_finite() {
            inequality.add(&[(room, -1.0), (pr0 + slot, -1.0)], -protection[band]);
        }
        for (tier, &(variable, _)) in under.iter().enumerate() {
            cost[variable] = hours[slot] * prices.comfort_price * unit.under_weight[(band, tier)];
        }
        cost[ov0 + slot] = hours[slot] * prices.comfort_price;
        cost[pr0 + slot] = hours[slot] * prices.protection_price;
    }
    for state in 0..states {
        let capacity = unit.capacity_wh_per_k[state];
        inequality
            .add(&[(t0 + state * slots + slots - 1, -capacity), (short0 + state, -1.0)], -unit.reference_temperature_c[state] * capacity);
        cost[short0 + state] = py_max(prices.heat_value_per_wh, 0.0); // ein Wärmedefizit bringt nie etwas
    }
    let (start, index, value) = csc(count, [&inequality, &equality]);
    let finite = cost.iter().all(|v| v.is_finite())
        && inequality.rhs.iter().all(|v| v.is_finite())
        && equality.rhs.iter().all(|v| v.is_finite())
        && value.iter().all(|v| v.is_finite());
    if !finite {
        return None; // „nicht endliche Eingabe“: der Plan bleibt
    }
    let mut row_lower = vec![f64::NEG_INFINITY; inequality.rhs.len()];
    row_lower.extend(&equality.rhs);
    let mut row_upper = inequality.rhs.clone();
    row_upper.extend(&equality.rhs);
    let lp = dvhub_highs::Lp {
        cost: &cost,
        col_lower: &lower,
        col_upper: &upper,
        row_lower: &row_lower,
        row_upper: &row_upper,
        start: &start,
        index: &index,
        value: &value,
    };
    let solution = dvhub_highs::solve(&lp, time_limit_s.map(|t| py_max(t, 1e-3)))?;
    if solution.model_status != dvhub_highs::MODEL_STATUS_OPTIMAL {
        return None;
    }
    // np.clip(x, 0.0, top)
    let mut heat: Vec<f64> = (0..slots).map(|slot| np_minimum(np_maximum(solution.x[q0 + slot], 0.0), top[slot])).collect();
    for value in &mut heat {
        if *value < DUST_HEAT_W {
            *value = 0.0;
        }
    }
    let clipped = clip_heat_plan(unit, &heat);
    let changed = clipped.iter().zip(&heat).filter(|(a, b)| (**a - **b).abs() > 1e-6).count();
    Some((clipped, changed))
}
