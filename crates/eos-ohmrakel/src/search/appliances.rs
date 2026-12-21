//! Port von `optimization/search/appliances.py` (Startslots der Haushaltsgeräte).
use crate::search::settings::ApplianceSchedule;

/// Obergrenze der Startkombinationen (Python rechnet beliebig groß, hier gesättigt).
pub fn joint_size(schedule: &ApplianceSchedule, cycles: usize) -> usize {
    let (count, windows) = schedule.runnable(cycles);
    windows[..count].iter().fold(1usize, |size, window| size.saturating_mul(window.len().max(1)))
}

/// Alle zulässigen Startkombinationen eines Geräts, in der Reihenfolge des Originals.
pub fn joint_rows(schedule: &ApplianceSchedule, cycles: usize) -> Vec<Vec<i64>> {
    fn extend(
        prefix: &mut Vec<i64>,
        previous: Option<i64>,
        cycles: usize,
        count: usize,
        windows: &[Vec<i64>],
        schedule: &ApplianceSchedule,
        rows: &mut Vec<Vec<i64>>,
    ) {
        let cycle = prefix.len();
        if cycle == cycles {
            rows.push(prefix.clone());
            return;
        }
        if cycle >= count {
            prefix.push(-1);
            extend(prefix, previous, cycles, count, windows, schedule, rows);
            prefix.pop();
            return;
        }
        for &start in &windows[cycle] {
            if previous.is_none_or(|p| start >= schedule.next_start(p)) {
                prefix.push(start);
                extend(prefix, Some(start), cycles, count, windows, schedule, rows);
                prefix.pop();
            }
        }
    }
    let (count, windows) = schedule.runnable(cycles);
    let mut rows = Vec::new();
    extend(&mut Vec::new(), None, cycles, count, &windows, schedule, &mut rows);
    rows
}

/// Reihen, in denen nur ein Lauf auf einen anderen zulässigen Startslot wechselt.
pub fn cycle_rows(schedule: &ApplianceSchedule, current: &[i64], cycle: usize) -> Vec<Vec<i64>> {
    let (count, windows) = schedule.runnable(current.len());
    if cycle >= count {
        return Vec::new();
    }
    let mut options: Vec<i64> = windows[cycle].clone();
    if cycle > 0 {
        let earliest = schedule.next_start(current[cycle - 1]);
        options.retain(|&start| start >= earliest);
    }
    if cycle + 1 < count {
        options = schedule.starts_before(&options, current[cycle + 1]);
    }
    let mut rows = Vec::new();
    for start in options {
        if start != current[cycle] {
            let mut row = current.to_vec();
            row[cycle] = start;
            rows.push(row);
        }
    }
    rows
}
