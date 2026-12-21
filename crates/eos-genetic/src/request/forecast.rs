//! `optimization/genetic/forecast.py` `bounded_forecast_array`: gespeicherte Intervallmittel
//! über vollständig abgedeckte Ziel-Slots integrieren, ohne Lücken zu füllen oder den Schwanz
//! fortzuschreiben. Rechenweg und Reihenfolge der Gleitkommaoperationen wie NumPy/Python.

/// Fehler wie Python (`ValueError`).
pub const BOUNDS_ERROR: &str = "Forecast bounds must contain a positive whole number of slots.";

/// `series`: (Unix-Sekunden, Wert) aus `key_to_raw_series(dropna=False)`, aufsteigend und ohne
/// doppelte Zeitpunkte; fehlende Werte als NaN. `None` = Schlüssel unbekannt (`KeyError`).
pub fn bounded_forecast_array(series: Option<&[(f64, f64)]>, start: f64, end: f64, seconds: i64) -> Result<Vec<f64>, String> {
    let sec = seconds as f64;
    if seconds <= 0 || end <= start || (end - start) % sec != 0.0 {
        return Err(BOUNDS_ERROR.into());
    }
    let n = ((end - start) / sec) as usize;
    let mut result = vec![f64::NAN; n];
    let Some(series) = series else {
        return Ok(result);
    };
    if series.is_empty() {
        return Ok(result);
    }
    let stamps: Vec<f64> = series.iter().map(|p| p.0).collect();
    let values: Vec<f64> = series.iter().map(|p| p.1).collect();
    let cadence = if stamps.len() > 1 {
        let mut m = f64::INFINITY;
        for w in stamps.windows(2) {
            let d = w[1] - w[0];
            if d < m {
                m = d;
            }
        }
        3600.0_f64.min(m)
    } else {
        3600.0
    };
    for (slot, out) in result.iter_mut().enumerate() {
        let left = start + (slot as i64 * seconds) as f64;
        let right = left + sec;
        // np.searchsorted(stamps, left, side="right") − 1
        let pos_right = stamps.partition_point(|s| *s <= left);
        let mut position = pos_right.saturating_sub(1);
        let mut covered = 0.0_f64;
        let mut weighted = 0.0_f64;
        while position < stamps.len() && stamps[position] < right {
            let mut source_end = stamps[position] + cadence;
            if position + 1 < stamps.len() {
                source_end = source_end.min(stamps[position + 1]);
            }
            let overlap = 0.0_f64.max(right.min(source_end) - left.max(stamps[position]));
            if overlap != 0.0 && values[position].is_finite() {
                covered += overlap;
                weighted += (overlap / sec) * values[position];
            }
            position += 1;
        }
        if (covered - sec).abs() < 1e-6 {
            *out = weighted;
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stuendlich_auf_viertelstunden() {
        let s = [(0.0, 100.0), (3600.0, 200.0)];
        let r = bounded_forecast_array(Some(&s), 0.0, 3.0 * 3600.0, 900).unwrap_or_default();
        assert_eq!(&r[..8], &[100.0, 100.0, 100.0, 100.0, 200.0, 200.0, 200.0, 200.0]);
        assert!(r[8].is_nan());
    }

    #[test]
    fn viertelstunden_auf_stunde() {
        let s = [(0.0, 1.0), (900.0, 2.0), (1800.0, 3.0), (2700.0, 4.0)];
        let r = bounded_forecast_array(Some(&s), 0.0, 3600.0, 3600).unwrap_or_default();
        assert_eq!(r, vec![0.25 * 1.0 + 0.25 * 2.0 + 0.25 * 3.0 + 0.25 * 4.0]);
    }

    #[test]
    fn luecke_bleibt_nan() {
        let s = [(0.0, 1.0), (900.0, f64::NAN), (1800.0, 3.0)];
        let r = bounded_forecast_array(Some(&s), 0.0, 2700.0, 900).unwrap_or_default();
        assert_eq!(r[0], 1.0);
        assert!(r[1].is_nan());
        assert_eq!(r[2], 3.0);
        assert!(bounded_forecast_array(Some(&s), 0.0, 1000.0, 900).is_err());
    }
}
