//! `services/curtailment/calibration.js` @84694cce — Kalibrierung je (Feld, Monat, Höhenband): Steigung
//! „Wechselrichter-Leistung je GHI und kWp“ aus sauberen Tagen (obere Hülle), Temperatur-Abschlag, Kappung.
//!
//! Abweichung (A-P06-5): Node rechnet als Generator mit Haltepunkten (`calibrateSteps`/`runStepsYielding`, M34), damit
//! der Event-Loop frei bleibt. Rust rechnet in einem Zug; der Dienst legt die Rechnung auf `spawn_blocking`.
//! Ergebnis und Reihenfolge sind gleich.

use std::collections::HashMap;

pub const MIN_SLOTS_PER_BIN: usize = 20;
pub const GHI_MIN_FIT: f64 = 50.0;
pub const CLIP_FRACTION: f64 = 0.98;
pub const CLIP_PERCENTILE: f64 = 0.99;
pub const TEMP_REF_C: f64 = 25.0;
pub const TEMP_COEFF: f64 = -0.004;
pub const MAD_K: f64 = 3.0;
pub const ENV_PERCENTILE: f64 = 0.85;
pub const ENV_GHI_MIN: f64 = 200.0;
pub const SLOPE_MAX: f64 = 1.0;

fn sorted_finite(arr: &[f64]) -> Vec<f64> {
    let mut a: Vec<f64> = arr.iter().copied().filter(|x| x.is_finite()).collect();
    a.sort_by(f64::total_cmp);
    a
}

/// Median (NaN bei leer).
pub fn median(arr: &[f64]) -> f64 {
    let a = sorted_finite(arr);
    if a.is_empty() {
        return f64::NAN;
    }
    let m = a.len() >> 1;
    if a.len() % 2 == 1 { a[m] } else { (a[m - 1] + a[m]) / 2.0 }
}

/// Perzentil nach nächstem Rang, p in [0, 1].
pub fn percentile(arr: &[f64], p: f64) -> f64 {
    let a = sorted_finite(arr);
    if a.is_empty() {
        return f64::NAN;
    }
    let idx = ((p * a.len() as f64).ceil() - 1.0).max(0.0).min(a.len() as f64 - 1.0) as usize;
    a[idx]
}

/// Zelltemperatur (NOCT-Näherung).
pub fn cell_temp_c(ambient_c: f64, ghi: f64) -> f64 {
    ambient_c + 25.0 * (ghi / 1000.0)
}

/// Temperatur-Abschlag (1 ohne Außentemperatur), begrenzt auf 0,5…1,2.
pub fn temp_derate(ambient_c: Option<f64>, ghi: f64) -> f64 {
    let Some(a) = ambient_c.filter(|x| x.is_finite()) else { return 1.0 };
    (1.0 + TEMP_COEFF * (cell_temp_c(a, ghi) - TEMP_REF_C)).clamp(0.5, 1.2)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pt {
    pub ts: f64,
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    pub slope: Option<f64>,
    pub n: usize,
}

/// y = slope·x ohne Achsenabschnitt, ein MAD-Ausreißerschnitt.
pub fn fit_zero_intercept(pts: &[Pt]) -> Fit {
    if pts.is_empty() {
        return Fit { slope: None, n: 0 };
    }
    let mut s = pts.to_vec();
    s.sort_by(|a, b| {
        let d = a.ts - b.ts;
        let d = if d == 0.0 || d.is_nan() { a.x - b.x } else { d };
        let d = if d == 0.0 || d.is_nan() { a.y - b.y } else { d };
        d.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
    });
    let (sxx, sxy) = s.iter().fold((0.0, 0.0), |(a, b), p| (a + p.x * p.x, b + p.x * p.y));
    if sxx == 0.0 {
        return Fit { slope: None, n: s.len() };
    }
    let slope1 = sxy / sxx;
    let resids: Vec<f64> = s.iter().map(|p| p.y - slope1 * p.x).collect();
    let med_r = median(&resids);
    let mad = median(&resids.iter().map(|r| (r - med_r).abs()).collect::<Vec<_>>());
    let survivors: Vec<Pt> = if mad.is_finite() && mad > 0.0 {
        s.iter().zip(&resids).filter(|(_, r)| (*r - med_r).abs() <= MAD_K * mad).map(|(p, _)| *p).collect()
    } else {
        s
    };
    if survivors.is_empty() {
        return Fit { slope: Some(slope1), n: 0 };
    }
    let (sxx2, sxy2) = survivors.iter().fold((0.0, 0.0), |(a, b), p| (a + p.x * p.x, b + p.x * p.y));
    if sxx2 == 0.0 {
        return Fit { slope: Some(slope1), n: survivors.len() };
    }
    Fit { slope: Some(sxy2 / sxx2), n: survivors.len() }
}

/// Obere Hülle der Einzelverhältnisse y/x (Perzentil `p_env`), Decke `slope_max`.
pub fn fit_upper_envelope(pts: &[Pt], p_env: f64, ghi_min: f64, slope_max: f64) -> Fit {
    if pts.is_empty() {
        return Fit { slope: None, n: 0 };
    }
    let ok = |p: &&Pt| p.x > 0.0 && p.y.is_finite() && p.y >= 0.0;
    let mut ratios: Vec<f64> = pts.iter().filter(|p| p.x >= ghi_min).filter(ok).map(|p| p.y / p.x).collect();
    if ratios.len() < 5 {
        ratios = pts.iter().filter(ok).map(|p| p.y / p.x).collect();
    }
    if ratios.is_empty() {
        return Fit { slope: None, n: pts.len() };
    }
    let mut slope = percentile(&ratios, p_env);
    if !slope.is_finite() {
        return Fit { slope: None, n: pts.len() };
    }
    if slope > slope_max {
        slope = slope_max;
    }
    Fit { slope: Some(slope), n: pts.len() }
}

/// Schlüssel eines Bins.
pub fn bin_key(array_id: &str, month: u32, elev_band: i32) -> String {
    format!("{array_id}|{month}|{elev_band}")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub ts: f64,
    pub array_id: String,
    pub ghi: f64,
    pub actual_w: f64,
    pub kwp: f64,
    pub ambient_c: Option<f64>,
    pub month: u32,
    pub elev_band: i32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bin {
    pub array_id: String,
    pub month: u32,
    pub elev_band: i32,
    pub slope: Option<f64>,
    pub n: usize,
    pub trusted: bool,
    pub p_ac_rated: Option<f64>,
}

/// Map in Einfügereihenfolge (wie JavaScript `Map`).
#[derive(Debug, Clone, PartialEq)]
pub struct OrdMap<V> {
    pub entries: Vec<(String, V)>,
    idx: HashMap<String, usize>,
}

impl<V> Default for OrdMap<V> {
    fn default() -> Self {
        Self { entries: Vec::new(), idx: HashMap::new() }
    }
}

impl<V> OrdMap<V> {
    pub fn get(&self, k: &str) -> Option<&V> {
        self.idx.get(k).map(|i| &self.entries[*i].1)
    }
    fn entry_or(&mut self, k: &str, f: impl FnOnce() -> V) -> &mut V {
        let i = match self.idx.get(k) {
            Some(i) => *i,
            None => {
                self.entries.push((k.to_string(), f()));
                self.idx.insert(k.to_string(), self.entries.len() - 1);
                self.entries.len() - 1
            }
        };
        &mut self.entries[i].1
    }
    pub fn insert(&mut self, k: &str, v: V) {
        match self.idx.get(k) {
            Some(i) => self.entries[*i].1 = v,
            None => {
                self.entries.push((k.to_string(), v));
                self.idx.insert(k.to_string(), self.entries.len() - 1);
            }
        }
    }
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    pub bins: OrdMap<Bin>,
    pub p_ac_rated_by_array: OrdMap<f64>,
}

/// Einstellungen von `calibrate(samples, opts)`.
#[derive(Debug, Clone, Copy)]
pub struct CalOpts {
    pub min_slots_per_bin: usize,
    pub ghi_min_fit: f64,
    pub clip_fraction: f64,
    pub clip_percentile: f64,
    pub env_percentile: f64,
}

impl Default for CalOpts {
    fn default() -> Self {
        Self {
            min_slots_per_bin: MIN_SLOTS_PER_BIN,
            ghi_min_fit: GHI_MIN_FIT,
            clip_fraction: CLIP_FRACTION,
            clip_percentile: CLIP_PERCENTILE,
            env_percentile: ENV_PERCENTILE,
        }
    }
}

/// `calibrate(samples, opts)`.
pub fn calibrate(samples: &[Sample], o: CalOpts) -> Calibration {
    let mut by_array: OrdMap<Vec<f64>> = OrdMap::default();
    for s in samples {
        by_array.entry_or(&s.array_id, Vec::new).push(s.actual_w);
    }
    let mut p_ac: OrdMap<f64> = OrdMap::default();
    for (id, arr) in &by_array.entries {
        p_ac.insert(id, percentile(arr, o.clip_percentile));
    }
    struct Bucket {
        array_id: String,
        month: u32,
        elev_band: i32,
        pts: Vec<Pt>,
    }
    let mut buckets: OrdMap<Bucket> = OrdMap::default();
    for s in samples {
        if !s.ghi.is_finite() || s.ghi < o.ghi_min_fit {
            continue;
        }
        if !s.actual_w.is_finite() || !s.kwp.is_finite() || s.kwp <= 0.0 {
            continue;
        }
        if s.elev_band < 0 {
            continue;
        }
        if let Some(pac) = p_ac.get(&s.array_id).copied()
            && pac.is_finite()
            && pac > 0.0
            && s.actual_w >= o.clip_fraction * pac
        {
            continue;
        }
        let y = (s.actual_w / s.kwp) / temp_derate(s.ambient_c, s.ghi);
        let key = bin_key(&s.array_id, s.month, s.elev_band);
        buckets
            .entry_or(&key, || Bucket { array_id: s.array_id.clone(), month: s.month, elev_band: s.elev_band, pts: Vec::new() })
            .pts
            .push(Pt { ts: s.ts, x: s.ghi, y });
    }
    let mut bins: OrdMap<Bin> = OrdMap::default();
    for (key, b) in &buckets.entries {
        let fit = fit_upper_envelope(&b.pts, o.env_percentile, ENV_GHI_MIN, SLOPE_MAX);
        let bin = Bin {
            array_id: b.array_id.clone(),
            month: b.month,
            elev_band: b.elev_band,
            slope: fit.slope,
            n: fit.n,
            trusted: fit.slope.is_some() && fit.n >= o.min_slots_per_bin,
            p_ac_rated: p_ac.get(&b.array_id).copied(),
        };
        bins.insert(key, bin);
    }
    Calibration { bins, p_ac_rated_by_array: p_ac }
}

/// Was die Anlage bei dieser Einstrahlung erzeugt HÄTTE (W), mit Temperatur-Abschlag und Kappung; `None` bei
/// unbrauchbarer Eingabe.
pub fn estimate_would_have_w(ghi: f64, slope: f64, kwp: f64, ambient_c: Option<f64>, p_ac_rated: Option<f64>) -> Option<f64> {
    if !ghi.is_finite() || !slope.is_finite() || !kwp.is_finite() || kwp <= 0.0 {
        return None;
    }
    let mut w = slope * ghi * kwp * temp_derate(ambient_c, ghi);
    if !w.is_finite() {
        return None;
    }
    if w < 0.0 {
        w = 0.0;
    }
    if let Some(p) = p_ac_rated.filter(|p| p.is_finite() && *p > 0.0) {
        w = w.min(p);
    }
    Some(w)
}
