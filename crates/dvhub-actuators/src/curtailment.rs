//! `services/curtailment/index.js` @84694cce — reine Teile der Abregelungs-Rechnung (T-CURTAIL 2b): GHI je Stunde/
//! Viertelstunde mit Quellen-Rangfolge, „schmutzige“ Tage (negativer Preis), Ist-PV je Viertelstunde, Proben sauberer
//! Tage, Größen-Kennung der Kalibrierung, Generationen-Filter, abgeregelte Energie je Zeitraum.
//!
//! **Offen** (A-P06-6): der Dienst über die Datenbank (`createCurtailmentService`: Lesen in
//! 14-Tage-Stücken, `pv_calibration`-Upsert, Monats-Cache, Neu-Kalibrieren nach Größenänderung,
//! `createRecalibrationRequester`) und die Routen `/api/curtailment/*` (in `schema/routes.json`).

use crate::curtailment_calibration::{Bin, OrdMap, Sample, bin_key, estimate_would_have_w};
use crate::curtailment_solar_position::{elevation_band, solar_elevation_deg};
use std::collections::{HashMap, HashSet};

/// Einziges (zusammengefasstes) Feld.
pub const ARRAY_ID: &str = "total";

/// Beginn der UTC-Stunde (ms).
pub fn hour_key(ts: f64) -> f64 {
    (ts / 3_600_000.0).floor() * 3_600_000.0
}

/// Beginn der Viertelstunde (ms).
pub fn slot_key(ts: f64) -> f64 {
    (ts / 900_000.0).floor() * 900_000.0
}

/// Lokales Datum Europe/Berlin `YYYY-MM-DD`.
pub fn berlin_date(ts: f64) -> String {
    dvhub_types::tz::local_date_berlin(ts).unwrap_or_default()
}

/// Rang einer GHI-Quelle (kleiner = besser) je `forecast.ghiPrimarySource`.
pub fn rank_for(primary: &str, source: &str) -> u8 {
    if primary == "archive" {
        match source {
            "open_meteo_archive" => 0,
            "loxone_measured" => 1,
            _ => 2,
        }
    } else {
        match source {
            "loxone_measured" => 0,
            "open_meteo_archive" => 1,
            _ => 2,
        }
    }
}

/// Zeile aus `weather_observed` (bzw. `weather_forecasts` als `forecast:<provider>`).
#[derive(Debug, Clone, PartialEq)]
pub struct GhiRow {
    pub ts: f64,
    pub ghi: Option<f64>,
    pub temp: Option<f64>,
    pub source: String,
    pub resolution_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Ghi {
    pub ghi: Option<f64>,
    pub temp: Option<f64>,
    pub source: String,
}

fn key(ts: f64) -> i64 {
    ts as i64
}

/// `buildGhiByHour(rows, { primary })`.
pub fn build_ghi_by_hour(rows: &[GhiRow], primary: &str) -> HashMap<i64, Ghi> {
    let mut map: HashMap<i64, Ghi> = HashMap::new();
    for r in rows {
        let k = key(hour_key(r.ts));
        // Eine Zeile ohne Einstrahlung verdeckt keine mit Wert.
        let better =
            map.get(&k).is_none_or(|p| (r.ghi.is_none(), rank_for(primary, &r.source)) < (p.ghi.is_none(), rank_for(primary, &p.source)));
        if better {
            map.insert(k, Ghi { ghi: r.ghi, temp: r.temp, source: r.source.clone() });
        }
    }
    map
}

/// Stunden- und Viertelstunden-Index (`buildGhiIndex`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GhiIndex {
    pub by_hour: HashMap<i64, Ghi>,
    pub by_slot: HashMap<i64, Ghi>,
}

/// `buildGhiIndex(rows, { primary })`: feine Messwerte (`loxone_measured`, < 1 h) je Viertelstunde, sonst Stunde.
pub fn build_ghi_index(rows: &[GhiRow], primary: &str) -> GhiIndex {
    let use_fine = primary != "archive";
    let mut by_slot = HashMap::new();
    let mut hourly = Vec::new();
    for r in rows {
        let fine = use_fine && r.source == "loxone_measured" && r.resolution_seconds.is_none_or(|s| s < 3600.0);
        if fine {
            by_slot.entry(key(slot_key(r.ts))).or_insert_with(|| Ghi { ghi: r.ghi, temp: r.temp, source: r.source.clone() });
        } else {
            hourly.push(r.clone());
        }
    }
    GhiIndex { by_hour: build_ghi_by_hour(&hourly, primary), by_slot }
}

/// `resolveGhi(index, ts)`: Viertelstunden-Messung vor der Stunde.
pub fn resolve_ghi(g: &GhiIndex, ts: f64) -> Option<&Ghi> {
    if let Some(f) = g.by_slot.get(&key(slot_key(ts)))
        && f.ghi.is_some()
    {
        return Some(f);
    }
    g.by_hour.get(&key(hour_key(ts)))
}

/// `buildDirtyDays(priceRows)`: Berliner Tage mit mindestens einem negativen Preis. Zeilen: (ts, Preis).
pub fn build_dirty_days(price_rows: &[(f64, f64)]) -> HashSet<String> {
    price_rows.iter().filter(|(_, v)| *v < 0.0).map(|(ts, _)| berlin_date(*ts)).collect()
}

/// `buildActualByTs(pvRows)`: erste Zeile je Viertelstunde gewinnt (Zeilen kommen `local_live` zuerst). Ergebnis in
/// Einfügereihenfolge.
pub fn build_actual_by_ts(pv_rows: &[(f64, f64)]) -> Vec<(f64, f64)> {
    let mut seen = HashSet::new();
    pv_rows.iter().filter(|(ts, _)| seen.insert(key(*ts))).copied().collect()
}

/// `buildSamples({ actualByTs, ghiByHour, dirtyDays, kWp, lat, lon })`.
pub fn build_samples(actual_by_ts: &[(f64, f64)], ghi: &GhiIndex, dirty: &HashSet<String>, kwp: f64, lat: f64, lon: f64) -> Vec<Sample> {
    let mut out = Vec::new();
    for (ts, kwh) in actual_by_ts {
        if dirty.contains(&berlin_date(*ts)) {
            continue;
        }
        let Some(g) = resolve_ghi(ghi, *ts) else { continue };
        let Some(gv) = g.ghi else { continue };
        let band = elevation_band(solar_elevation_deg(lat, lon, *ts));
        if band < 0 {
            continue;
        }
        out.push(Sample {
            ts: *ts,
            array_id: ARRAY_ID.into(),
            ghi: gv,
            actual_w: kwh * 4000.0,
            kwp,
            ambient_c: g.temp,
            month: utc_month(*ts),
            elev_band: band,
        });
    }
    out
}

fn utc_month(ts: f64) -> u32 {
    dvhub_types::tz::civil_from_days((ts as i64).div_euclid(86_400_000)).1
}

/// `calibrationKwpTag(kWp)`: zwei Nachkommastellen, sonst `None`.
pub fn calibration_kwp_tag(kwp: f64) -> Option<String> {
    (kwp.is_finite() && kwp > 0.0).then(|| format!("{:.2}", dvhub_types::js::math_round(kwp * 100.0) / 100.0))
}

/// `storedInputsHash(inputsHash, kWp)`.
pub fn stored_inputs_hash(hash: &str, kwp: f64) -> String {
    calibration_kwp_tag(kwp).map_or_else(|| hash.to_string(), |t| format!("{hash};kwp={t}"))
}

/// `kwpFromInputsHash(stored)`.
pub fn kwp_from_inputs_hash(stored: &str) -> Option<f64> {
    let (_, tail) = stored.rsplit_once(";kwp=")?;
    let ok = {
        let mut parts = tail.splitn(2, '.');
        let a = parts.next().unwrap_or_default();
        let b = parts.next();
        !a.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.is_none_or(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
    };
    if ok { tail.parse().ok() } else { None }
}

/// `calibrationMatchesKwp(binRows, kWp)` → (passt, kalibrierte Größe).
pub fn calibration_matches_kwp<'a>(hashes: impl IntoIterator<Item = Option<&'a str>>, kwp: f64) -> (bool, Option<f64>) {
    let num = |t: Option<String>| t.and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0);
    let current = num(calibration_kwp_tag(kwp));
    for h in hashes {
        if let Some(cal) = h.and_then(kwp_from_inputs_hash)
            && num(calibration_kwp_tag(cal)) != current
        {
            return (false, Some(cal));
        }
    }
    (true, None)
}

/// `calibrationInputsHash({ kWp, samples })`: SHA-1 über `{"kWp","n","sx","sy"}`, 16 Hex-Zeichen.
pub fn calibration_inputs_hash(kwp_json: &serde_json::Value, samples: &[Sample]) -> String {
    let (sx, sy) = samples.iter().fold((0.0, 0.0), |(a, b), s| (a + s.ghi, b + s.actual_w));
    let mut m = serde_json::Map::new();
    m.insert("kWp".into(), kwp_json.clone());
    m.insert("n".into(), samples.len().into());
    m.insert("sx".into(), crate::js::num(dvhub_types::js::math_round(sx)));
    m.insert("sy".into(), crate::js::num(dvhub_types::js::math_round(sy)));
    // Node `JSON.stringify(...)`: Zahlen wie V8 (`27` statt `27.0`), sonst andere Kennung als die Node-Ablage.
    let canon = dvhub_core::http::json_text(&serde_json::Value::Object(m));
    sha1_hex(canon.as_bytes())[..16].to_string()
}

/// Zeile aus `pv_calibration` für den Generationen-Filter.
#[derive(Debug, Clone, PartialEq)]
pub struct BinRow {
    pub inputs_hash: Option<String>,
    pub updated_at_ms: Option<f64>,
}

/// `latestGenerationBins(binRows)` → Indizes der Zeilen der jüngsten Generation.
pub fn latest_generation_bins(rows: &[BinRow]) -> Vec<usize> {
    if rows.is_empty() {
        return Vec::new();
    }
    let t_of = |r: &BinRow| r.updated_at_ms.unwrap_or(0.0);
    let mut best: Option<(f64, Option<&str>)> = None;
    for r in rows {
        let t = t_of(r);
        if best.is_none_or(|(bt, _)| t > bt) {
            best = Some((t, r.inputs_hash.as_deref()));
        }
    }
    match best {
        Some((_, Some(h))) => rows.iter().enumerate().filter(|(_, r)| r.inputs_hash.as_deref() == Some(h)).map(|(i, _)| i).collect(),
        Some((t, None)) => rows.iter().enumerate().filter(|(_, r)| t_of(r) == t).map(|(i, _)| i).collect(),
        None => Vec::new(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Curtailment {
    pub curtailed_kwh: f64,
    pub expected_kwh: f64,
    pub neg_slots: u32,
    pub computed_slots: u32,
    pub fallback_slots: u32,
    pub skipped_slots: u32,
}

/// `computeCurtailment(...)`: wie [`compute_curtailment_raw`], Summen auf 0,01 kWh gerundet.
#[allow(clippy::too_many_arguments)]
pub fn compute_curtailment(
    price_rows: &[(f64, f64)],
    actual_by_ts: &[(f64, f64)],
    ghi: &GhiIndex,
    bins: &OrdMap<Bin>,
    p_ac_rated: Option<f64>,
    kwp: f64,
    lat: f64,
    lon: f64,
) -> Curtailment {
    let mut c = compute_curtailment_raw(price_rows, actual_by_ts, ghi, bins, p_ac_rated, kwp, lat, lon);
    c.curtailed_kwh = round2(c.curtailed_kwh);
    c.expected_kwh = round2(c.expected_kwh);
    c
}

/// `Math.round(x * 100) / 100`.
pub fn round2(x: f64) -> f64 {
    dvhub_types::js::math_round(x * 100.0) / 100.0
}

/// `computeCurtailmentRaw(...)`: abgeregelte Energie über die Viertelstunden mit negativem Preis.
#[allow(clippy::too_many_arguments)]
pub fn compute_curtailment_raw(
    price_rows: &[(f64, f64)],
    actual_by_ts: &[(f64, f64)],
    ghi: &GhiIndex,
    bins: &OrdMap<Bin>,
    p_ac_rated: Option<f64>,
    kwp: f64,
    lat: f64,
    lon: f64,
) -> Curtailment {
    curtailment_of_slots(&negative_slots(price_rows, actual_by_ts, ghi), bins, p_ac_rated, kwp, lat, lon)
}

/// Viertelstunde mit negativem Preis und die Messwerte dazu: alles, was die Rechnung aus der Datenbank braucht. Hängt nicht an
/// der Kalibrierung.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NegativeSlot {
    pub ts: f64,
    pub ghi: Option<f64>,
    pub temp: Option<f64>,
    pub actual_kwh: f64,
}

/// Messwerte eines Zeitraums auf die Viertelstunden mit negativem Preis eindampfen.
pub fn negative_slots(price_rows: &[(f64, f64)], actual_by_ts: &[(f64, f64)], ghi: &GhiIndex) -> Vec<NegativeSlot> {
    let actual: HashMap<i64, f64> = actual_by_ts.iter().map(|(t, v)| (key(*t), *v)).collect();
    price_rows
        .iter()
        .filter(|(_, price)| *price < 0.0)
        .map(|(ts, _)| {
            let g = resolve_ghi(ghi, *ts);
            NegativeSlot {
                ts: *ts,
                ghi: g.and_then(|g| g.ghi),
                temp: g.and_then(|g| g.temp),
                actual_kwh: actual.get(&key(*ts)).copied().unwrap_or(0.0),
            }
        })
        .collect()
}

/// Abgeregelte Energie dieser Viertelstunden; Stufen: vertrauter Bin → gewichtete globale Steigung → übersprungen.
/// Ungerundet (Monate lassen sich addieren).
pub fn curtailment_of_slots(
    slots: &[NegativeSlot],
    bins: &OrdMap<Bin>,
    p_ac_rated: Option<f64>,
    kwp: f64,
    lat: f64,
    lon: f64,
) -> Curtailment {
    let (mut wsum, mut nsum) = (0.0, 0.0);
    for b in bins.values() {
        if b.trusted
            && let Some(s) = b.slope.filter(|s| s.is_finite())
        {
            wsum += s * b.n as f64;
            nsum += b.n as f64;
        }
    }
    let global = (nsum > 0.0).then(|| wsum / nsum);
    let mut c = Curtailment::default();
    for s in slots {
        c.neg_slots += 1;
        let Some(ghi) = s.ghi else {
            c.skipped_slots += 1;
            continue;
        };
        let band = elevation_band(solar_elevation_deg(lat, lon, s.ts));
        if band < 0 {
            c.skipped_slots += 1;
            continue;
        }
        let bin = bins.get(&bin_key(ARRAY_ID, utc_month(s.ts), band));
        let slope = match bin.filter(|b| b.trusted).and_then(|b| b.slope) {
            Some(s) => {
                c.computed_slots += 1;
                Some(s)
            }
            None => {
                if global.is_some() {
                    c.fallback_slots += 1;
                }
                global
            }
        };
        let Some(slope) = slope else {
            c.skipped_slots += 1;
            continue;
        };
        let Some(w) = estimate_would_have_w(ghi, slope, kwp, s.temp, p_ac_rated) else {
            c.skipped_slots += 1;
            continue;
        };
        let would = w / 4000.0;
        c.expected_kwh += would;
        c.curtailed_kwh += (would - s.actual_kwh).max(0.0);
    }
    c
}

/// SHA-1 (FIPS 180-4), nur für die Kennung der Kalibrier-Eingaben (wie Node `crypto.createHash('sha1')`).
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h: [u32; 5] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[4 * i], chunk[4 * i + 1], chunk[4 * i + 2], chunk[4 * i + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e]) {
            *x = x.wrapping_add(y);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prüfsumme wie Node `calibrationInputsHash` (`JSON.stringify` mit V8-Zahlen); Erwartungen aus Node 84694cce.
    #[test]
    fn kalibrier_kennung_zahlen_wie_v8() {
        let s = |ghi: f64, actual_w: f64| crate::curtailment_calibration::Sample {
            ts: 0.0,
            array_id: String::new(),
            ghi,
            actual_w,
            kwp: 0.0,
            ambient_c: None,
            month: 1,
            elev_band: 0,
        };
        let samples = [s(100.4, 2500.6), s(250.2, 7000.1)];
        assert_eq!(calibration_inputs_hash(&serde_json::json!(27), &samples), "29e5e86ae8fe079b");
        // Ganzzahl als Double (serde `27.0`) und große Zahl (serde `1.2345678901234568e+20`) wie V8.
        assert_eq!(calibration_inputs_hash(&serde_json::json!(27.0), &samples), "29e5e86ae8fe079b");
        assert_eq!(calibration_inputs_hash(&serde_json::json!(123_456_789_012_345_680_000.0_f64), &samples), "670b1658c3b4fb9e");
    }

    #[test]
    fn sha1_pruefwerte() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    }

    #[test]
    fn mehr_ist_als_erwartet_zaehlt_nicht_negativ() {
        // Zwei negative Viertelstunden am Mittag: eine mit Ist weit über dem Erwarteten (zählt 0), eine ohne Ist.
        let ts = 1_781_524_800_000.0; // 15.06.2026 12:00 UTC
        let g = build_ghi_index(
            &[GhiRow { ts, ghi: Some(800.0), temp: None, source: "loxone_measured".into(), resolution_seconds: Some(3600.0) }],
            "measured",
        );
        let band = elevation_band(solar_elevation_deg(52.5, 13.4, ts));
        let mut bins = OrdMap::default();
        bins.insert(
            &bin_key(ARRAY_ID, 6, band),
            Bin { array_id: ARRAY_ID.into(), month: 6, elev_band: band, slope: Some(0.5), n: 30, trusted: true, p_ac_rated: None },
        );
        let price = [(ts, -1.0), (ts + 900_000.0, -1.0)];
        let r = compute_curtailment(&price, &[(ts, 50.0)], &g, &bins, None, 10.0, 52.5, 13.4);
        // Erwartet je Viertelstunde 0,5·800·10/4000 = 1 kWh; erste: 1 − 50 → 0, zweite: 1 − 0 = 1.
        assert_eq!((r.expected_kwh, r.curtailed_kwh, r.computed_slots), (2.0, 1.0, 2));
    }

    #[test]
    fn zeile_ohne_einstrahlung_verdeckt_keine_mit_wert() {
        let row = |ghi: Option<f64>, source: &str| GhiRow { ts: 0.0, ghi, temp: None, source: source.into(), resolution_seconds: None };
        let g = build_ghi_index(&[row(None, "open_meteo_archive"), row(Some(500.0), "forecast:open_meteo")], "measured");
        assert_eq!(resolve_ghi(&g, 0.0).and_then(|g| g.ghi), Some(500.0));
    }

    #[test]
    fn groessen_kennung() {
        assert_eq!(calibration_kwp_tag(24.2).as_deref(), Some("24.20"));
        assert_eq!(calibration_kwp_tag(0.0), None);
        assert_eq!(stored_inputs_hash("abc", 36.075), "abc;kwp=36.08");
        assert_eq!(kwp_from_inputs_hash("abc;kwp=36.08"), Some(36.08));
        assert_eq!(kwp_from_inputs_hash("abc"), None);
        assert_eq!(kwp_from_inputs_hash("abc;kwp=1."), None);
        assert_eq!(calibration_matches_kwp([Some("h;kwp=24.20"), None], 24.2), (true, None));
        assert_eq!(calibration_matches_kwp([Some("h;kwp=36.08")], 27.0), (false, Some(36.08)));
    }
}
