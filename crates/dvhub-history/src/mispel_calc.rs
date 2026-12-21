//! `services/mispel/mispel-calc.js` @84694cce (MiSpeL, BNetzA-Festlegung 618-25-02) und der MiSpeL-Teil von
//! `history-runtime.js` (`loadMispelSlots`, `markAwZero`, `mispelNegPriceRule`, `getMispelOverview`).

use crate::eeg_rules::{NegPriceRule, get_eeg_negative_price_rule, is_negative_price_slot_affected};
use crate::history_runtime::{HistoryError, HistoryRuntime};
use crate::jsv::{add_days, date_utc_ms, jn, local_date_time_to_utc_ms, local_month, parse_ms, start_of_month};
use dvhub_config::js::to_js_string;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

pub const FESTLEGUNG: &str = "BNetzA Beschluss 618-25-02 vom 01.10.2026";
pub const PAUSCHAL_KWH_JE_KWP: f64 = 500.0;
pub const SOMMERTAGE: f64 = 183.0;
pub const PAUSCHAL_MAX_KWP: f64 = 30.0;
const DAY_MS: i64 = 86_400_000;

/// `isDate(v)` (V8 nimmt Tage bis 31 in jedem Monat an).
fn is_date(v: Option<&Value>) -> Option<&str> {
    let s = v?.as_str()?;
    let (y, m, d) = crate::jsv::parse_date_only(s)?;
    let _ = y;
    ((1..=12).contains(&m) && (1..=31).contains(&d)).then_some(s)
}

fn day_no(d: &str) -> i64 {
    crate::jsv::parse_date_only(d).map_or(0, |(y, m, dd)| date_utc_ms(y, i64::from(m), i64::from(dd)) / DAY_MS)
}

fn from_day_no(n: i64) -> String {
    crate::jsv::iso(n * DAY_MS)[..10].to_string()
}

/// `num(v)`: endliche Zahl, nicht null/leer.
fn num(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        _ => Some(dvhub_config::js::to_number(v)).filter(|x| x.is_finite()),
    }
}

pub fn days_in_year(year: i64) -> i64 {
    day_no(&format!("{}-01-01", year + 1)) - day_no(&format!("{year}-01-01"))
}

/// `periodDays(von, bis)` → (tr, trs).
pub fn period_days(von: &str, bis: &str) -> (i64, i64) {
    let (a, b) = (day_no(von), day_no(bis));
    let year = &von[..4];
    let (s0, s1) = (day_no(&format!("{year}-04-01")), day_no(&format!("{year}-09-30")));
    (b - a + 1, (b.min(s1) - a.max(s0) + 1).max(0))
}

/// `pauschalLimits({kwp, storageKwh, tr, trs, tk})`.
pub fn pauschal_limits(kwp: f64, storage_kwh: Option<f64>, tr: Option<f64>, trs: f64, tk: f64) -> Value {
    let p1_jahr = kwp * PAUSCHAL_KWH_JE_KWP;
    let p2 = storage_kwh.filter(|s| *s > 0.0).map(|s| 0.1 * kwp / s);
    let p3_jahr = p2.map_or(0.0, |p| p * p1_jahr);
    let rumpf = tr.is_some_and(|tr| !(tr == tk && trs == SOMMERTAGE));
    let p1 = if rumpf { trs * p1_jahr / SOMMERTAGE } else { p1_jahr };
    let p3 = if rumpf { tr.unwrap_or(0.0) * p3_jahr / tk } else { p3_jahr };
    json!({ "P1": jn(p1), "P2": p2.map_or(Value::Null, jn), "P3": jn(p3), "P4": jn(p1 + p3), "P1Jahr": jn(p1_jahr), "P3Jahr": jn(p3_jahr),
            "rumpf": rumpf, "anwendbar": kwp <= PAUSCHAL_MAX_KWP })
}

/// Ein Zeitraum aus `periodsForYear`.
#[derive(Debug, Clone)]
pub struct Period {
    pub von: String,
    pub bis: String,
    pub tr: i64,
    pub trs: i64,
    pub tk: i64,
    pub rumpf: bool,
    pub change: Value,
}

/// `periodsForYear(year, {startDate, changes})`.
pub fn periods_for_year(year: i64, start_date: Option<&Value>, changes: &[Value]) -> Vec<Period> {
    let (y0, y1) = (format!("{year}-01-01"), format!("{year}-12-31"));
    let tk = days_in_year(year);
    let mut von = y0.clone();
    if let Some(sd) = is_date(start_date) {
        if sd > y1.as_str() {
            return Vec::new();
        }
        if sd > y0.as_str() {
            von = sd.to_string();
        }
    }
    let mut cuts: Vec<String> = changes
        .iter()
        .filter_map(|c| is_date(c.get("date")))
        .filter(|d| *d >= von.as_str() && *d < y1.as_str())
        .map(str::to_string)
        .collect();
    cuts.sort();
    cuts.dedup();
    cuts.push(y1);
    let mut out = Vec::new();
    for bis in cuts {
        if bis < von {
            continue;
        }
        let (tr, trs) = period_days(&von, &bis);
        let change = changes.iter().find(|c| c.get("date").and_then(Value::as_str) == Some(bis.as_str())).cloned().unwrap_or(Value::Null);
        let next = from_day_no(day_no(&bis) + 1);
        out.push(Period { von: von.clone(), bis, tr, trs, tk, rumpf: tr != tk, change });
        von = next;
    }
    out
}

/// `plantForPeriod(period, {kwp, storageKwhAt, changes})` → (kwp, storageKwh).
pub fn plant_for_period(
    period: &Period,
    kwp: Option<f64>,
    storage_kwh_at: &dyn Fn(&str) -> Option<f64>,
    changes: &[Value],
) -> (Option<f64>, Option<f64>) {
    let mut k = kwp.filter(|x| x.is_finite());
    let mut sk = None;
    let mut list: Vec<&Value> = changes.iter().filter(|c| is_date(c.get("date")).is_some_and(|d| d < period.von.as_str())).collect();
    list.sort_by_key(|c| to_js_string(c.get("date")));
    for c in list {
        if let Some(x) = num(c.get("kwp")) {
            k = Some(x);
        }
        sk = num(c.get("storageKwh"));
    }
    if sk.is_none() {
        sk = storage_kwh_at(&period.von).filter(|x| x.is_finite());
    }
    (k, sk)
}

/// Viertelstunde für MiSpeL.
#[derive(Debug, Clone)]
pub struct MSlot {
    pub ts: String,
    pub month: String,
    pub import_kwh: f64,
    pub export_kwh: f64,
    pub charge_kwh: f64,
    pub discharge_kwh: f64,
    pub price: Option<f64>,
    pub aw_zero: Option<bool>,
}

fn aw_zero_of(s: &MSlot) -> bool {
    s.aw_zero.unwrap_or_else(|| s.price.is_some_and(|p| p < 0.0))
}

fn pos(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x.max(0.0) }
}

/// `sumPauschalSlots(slots)` → (P7, P9, P14, slots, ohnePreis).
pub fn sum_pauschal_slots(slots: &[MSlot]) -> (f64, f64, f64, f64, f64) {
    let (mut p7, mut p9, mut p14, mut ohne, mut n) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for s in slots {
        let ne = pos(s.export_kwh);
        let nb = pos(s.import_kwh);
        if s.price.is_none() {
            ohne += 1.0;
        }
        if s.price.is_none_or(|p| p >= 0.0) {
            p7 += ne;
        }
        if !aw_zero_of(s) {
            p14 += ne;
        }
        p9 += nb;
        n += 1.0;
    }
    (p7, p9, p14, n, ohne)
}

/// `pauschalYearEnd(L, {P7, P9, P14})`.
pub fn pauschal_year_end(l: &Value, p7: f64, p9: f64, p14: f64) -> Value {
    let g = |k: &str| dvhub_config::js::to_number(l.get(k));
    let p8 = (p7 - g("P4")).max(0.0);
    let p10 = p8.min(p9);
    let p11 = p9 - p10;
    let p15 = p14.min(g("P1"));
    json!({ "P1": l.get("P1"), "P2": l.get("P2"), "P3": l.get("P3"), "P4": l.get("P4"), "P7": jn(p7), "P8": jn(p8), "P9": jn(p9),
            "P10": jn(p10), "P11": jn(p11), "P14": jn(p14), "P15": jn(p15) })
}

const MONTH_KEYS: [&str; 8] = ["f3", "f4", "f5", "f6", "f9", "f11", "f26", "f29"];
const YEAR_KEYS: [&str; 19] =
    ["f3", "f4", "f5", "f6", "f9", "f10", "f11", "f12", "f13", "f15", "f16", "f17", "f19", "f20", "f21", "f26", "f28", "f31", "f32"];

/// `abgrenzungMonths(slots)`.
pub fn abgrenzung_months(slots: &[MSlot]) -> Value {
    let mut by: BTreeMap<String, BTreeMap<&str, f64>> = BTreeMap::new();
    for s in slots {
        if s.month.is_empty() {
            continue;
        }
        let m = by.entry(s.month.clone()).or_insert_with(|| {
            let mut m = BTreeMap::new();
            for k in MONTH_KEYS {
                m.insert(k, 0.0);
            }
            m.insert("slots", 0.0);
            m.insert("ohnePreis", 0.0);
            m
        });
        let (nb, ne, v, e) = (pos(s.import_kwh), pos(s.export_kwh), pos(s.charge_kwh), pos(s.discharge_kwh));
        if s.price.is_none() {
            *m.entry("ohnePreis").or_default() += 1.0;
        }
        let f1 = nb.min(v);
        let f2 = ne.min(e);
        let aw = if aw_zero_of(s) { 0.0 } else { 1.0 };
        for (k, x) in [("f3", nb), ("f4", ne), ("f5", v), ("f6", e), ("f9", f1), ("f11", f2), ("f26", aw * (ne - f2)), ("f29", aw * f2)] {
            *m.entry(k).or_default() += x;
        }
        *m.entry("slots").or_default() += 1.0;
    }
    let mut monate = Vec::new();
    let mut jahr: Vec<f64> = vec![0.0; YEAR_KEYS.len()];
    for (key, m) in by {
        let f = |k: &str| m.get(k).copied().unwrap_or(0.0);
        let mut o = Map::new();
        o.insert("monat".into(), json!(key));
        for k in MONTH_KEYS {
            o.insert(k.into(), jn(f(k)));
        }
        o.insert("slots".into(), jn(f("slots")));
        o.insert("ohnePreis".into(), jn(f("ohnePreis")));
        let (f3, f5, f6, f9, f11, f26, f29) = (f("f3"), f("f5"), f("f6"), f("f9"), f("f11"), f("f26"), f("f29"));
        let f10 = f5 - f9;
        let f12 = (f6 - f5).max(0.0);
        let f13 = (f11 - f12).max(0.0);
        let f14 = if f5 > 0.0 { f6 / f5 } else { 0.0 };
        let f15 = f14 * f10;
        let f16 = (f13 - f15).max(0.0);
        let f17 = (f5 - f6).max(0.0);
        let f18 = if f6 > 0.0 { f16 / f6 } else { 0.0 };
        let f19 = f18 * f17;
        let f20 = (f16 + f19).min(f3);
        let f21 = f3 - f20;
        let f28 = f13.min(f15);
        let f30 = if f11 > 0.0 { f29 / f11 } else { 0.0 };
        let f31 = f30 * f28;
        let f32 = f26 + f31;
        for (k, x) in [
            ("f10", f10),
            ("f12", f12),
            ("f13", f13),
            ("f14", f14),
            ("f15", f15),
            ("f16", f16),
            ("f17", f17),
            ("f18", f18),
            ("f19", f19),
            ("f20", f20),
            ("f21", f21),
            ("f28", f28),
            ("f30", f30),
            ("f31", f31),
            ("f32", f32),
        ] {
            o.insert(k.into(), jn(x));
        }
        for (i, k) in YEAR_KEYS.iter().enumerate() {
            jahr[i] += dvhub_config::js::to_number(o.get(*k));
        }
        monate.push(Value::Object(o));
    }
    let mut j = Map::new();
    for (i, k) in YEAR_KEYS.iter().enumerate() {
        j.insert((*k).into(), jn(jahr[i]));
    }
    j.insert("f22".into(), j.get("f21").cloned().unwrap_or(json!(0)));
    j.insert("f33".into(), j.get("f32").cloned().unwrap_or(json!(0)));
    json!({ "monate": monate, "jahr": j })
}

/// Börsenpreise je Stunde (ms / 3,6 Mio.): Summe und Anzahl der Viertelstunden.
type HourPrices = std::collections::HashMap<i64, (f64, u32)>;

/// `markAwZero(slots, rule, streak)`.
fn mark_aw_zero(slots: &mut [MSlot], rule: &NegPriceRule, streak: &mut f64, last_hour: &mut Option<i64>, preise: &HourPrices) {
    match rule.rule {
        "none" => slots.iter_mut().for_each(|s| s.aw_zero = Some(false)),
        "15min" => slots.iter_mut().for_each(|s| s.aw_zero = Some(s.price.is_some_and(|p| p < 0.0))),
        _ => {
            let mut by: BTreeMap<String, Vec<usize>> = BTreeMap::new();
            for (i, s) in slots.iter().enumerate() {
                by.entry(s.ts.chars().take(13).collect()).or_default().push(i);
            }
            for (key, idx) in by {
                // Abweichung S13-Historie (auch in Node): Stunden ohne Energiewert zählen nach dem Börsenpreis (negativ = die
                // Folge läuft weiter, sonst oder ohne Preis = Unterbrechung), wie in der Historie. Das Gesetz fragt nach dem
                // Preis, nicht nach unserer Messung: ein Ausfall darf eine lange Negativphase nicht in kurze teilen.
                let hour = parse_ms(&format!("{}:00:00Z", key.replace(' ', "T"))).map(|ms| ms / 3_600_000);
                if let (Some(prev), Some(h)) = (*last_hour, hour)
                    && h > prev + 1
                {
                    for g in (prev + 1).max(h - 24 * 366)..h {
                        let neg = preise.get(&g).is_some_and(|(sum, n)| *n > 0 && sum / f64::from(*n) < 0.0);
                        *streak = if neg { *streak + 1.0 } else { 0.0 };
                    }
                }
                if hour.is_some() {
                    *last_hour = hour;
                }
                let prices: Vec<f64> = idx.iter().filter_map(|i| slots[*i].price).collect();
                let neg = !prices.is_empty() && prices.iter().sum::<f64>() / (prices.len() as f64) < 0.0;
                *streak = if neg { *streak + 1.0 } else { 0.0 };
                let affected = is_negative_price_slot_affected(rule, f64::NAN, *streak, key.get(0..4).and_then(|y| y.parse().ok()));
                for i in idx {
                    slots[i].aw_zero = Some(affected);
                }
            }
        }
    }
}

fn bucket_ts(ts: &str) -> String {
    match parse_ms(ts) {
        Some(ms) => crate::jsv::iso(ms.div_euclid(900_000) * 900_000),
        None => ts.to_string(),
    }
}

impl HistoryRuntime {
    fn mispel_neg_price_rule(&self) -> NegPriceRule {
        let pricing = (self.deps.pricing)();
        let plants = pricing.get("pvPlants");
        let mut dates: Vec<String> = plants
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|p| p.get("commissionedAt").and_then(Value::as_str))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        dates.sort();
        let kwp = crate::history_runtime::summarize_premium_capacity_pub(plants);
        get_eeg_negative_price_rule(dates.first().map(|d| json!(d)).as_ref(), kwp)
    }

    /// `loadMispelSlots(von, bisInclusive, today)`.
    async fn load_mispel_slots(&self, von: &str, bis: &str, today: &str) -> Result<Vec<MSlot>, HistoryError> {
        let mut out = Vec::new();
        let rule = self.mispel_neg_price_rule();
        let mut streak = 0.0;
        let mut last_hour: Option<i64> = None;
        let mut hour_prices = HourPrices::new();
        let mut cursor = von.to_string();
        let last = if bis < today { bis } else { today }.to_string();
        while cursor <= last {
            let month_end = start_of_month(&cursor)
                .and_then(|s| add_days(&s, 32))
                .and_then(|s| start_of_month(&s))
                .and_then(|s| add_days(&s, -1))
                .unwrap_or_default();
            let chunk_end = if month_end < last { month_end } else { last.clone() };
            let start = local_date_time_to_utc_ms(&cursor, 0, 0).map(crate::jsv::iso).unwrap_or_default();
            let end = add_days(&chunk_end, 1).and_then(|d| local_date_time_to_utc_ms(&d, 0, 0)).map(crate::jsv::iso).unwrap_or_default();
            let energy = self.list_energy_slots_pub(&start, &end).await?;
            let mut prices = self.deps.store.list_price_slots(&start, &end).await?;
            crate::history_runtime::fill_ct_from_eur(&mut prices);
            let mut price_by: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
            for p in prices {
                price_by.insert(bucket_ts(&to_js_string(p.get("ts"))), p.get("priceCtKwh").cloned().unwrap_or(Value::Null));
            }
            for (ts, v) in &price_by {
                if let (Some(ms), Some(ct)) = (parse_ms(ts), num(Some(v))) {
                    let h = hour_prices.entry(ms.div_euclid(3_600_000)).or_default();
                    *h = (h.0 + ct, h.1 + 1);
                }
            }
            let mut energy = energy;
            energy.sort_by_key(|s| to_js_string(s.get("ts")));
            let mut chunk: Vec<MSlot> = energy
                .iter()
                .map(|s| {
                    let raw = to_js_string(s.get("ts"));
                    let ts = bucket_ts(&raw);
                    let price = match price_by.get(&ts) {
                        Some(v) => num(Some(v)),
                        None => num(s.get("priceCtKwh")),
                    };
                    let n = |k: &str| dvhub_config::js::to_number(s.get(k));
                    MSlot {
                        month: local_month(parse_ms(&raw).unwrap_or(0)),
                        ts,
                        import_kwh: n("importKwh"),
                        export_kwh: n("exportKwh"),
                        charge_kwh: n("batteryChargeKwh"),
                        discharge_kwh: n("batteryDischargeKwh"),
                        price,
                        aw_zero: None,
                    }
                })
                .collect();
            mark_aw_zero(&mut chunk, &rule, &mut streak, &mut last_hour, &hour_prices);
            out.extend(chunk);
            tokio::task::yield_now().await;
            cursor = add_days(&chunk_end, 1).unwrap_or_else(|| "9999".into());
        }
        Ok(out)
    }
}

/// Rest von `getMispelOverview` für Pauschal/Abgrenzung (ergänzt `base`).
pub(crate) async fn overview(
    rt: &HistoryRuntime,
    base: &mut Value,
    opt_cfg: &Value,
    mispel: &Value,
    mode: &str,
    year: i64,
    kwp: Option<f64>,
) -> Result<(), HistoryError> {
    let changes: Vec<Value> = mispel.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
    let today = (rt.deps.current_date)();
    let mut warn = Vec::new();
    let stages = dvhub_control::battery_stages::sanitize_battery_stages(opt_cfg.get("batteryStages"), &mut warn);
    let fallback = crate::jsv::fin(opt_cfg.get("batteryCapacityWh"));
    let own = dvhub_config::js::to_number(mispel.get("storageKwh"));
    let storage_at = |date: &str| -> Option<f64> {
        if own.is_finite() && own > 0.0 {
            return Some(own);
        }
        dvhub_control::battery_stages::resolve_capacity_wh_for_date(&stages, Some(date), fallback)
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w / 1000.0)
    };
    let mut hinweise: Vec<Value> = Vec::new();
    if kwp.is_none() {
        hinweise.push(json!("PV-Leistung (kWp) fehlt — unter Einstellungen → Netz → MiSpeL eintragen."));
    }
    if !dvhub_config::js::truthy(mispel.get("startDate")) {
        hinweise.push(json!("Kein Startdatum der Option eingetragen — gerechnet wird ab dem 01.01."));
    }
    let mut perioden = Vec::new();
    let mut year_slots = Vec::new();
    let mut any_not_applicable = false;
    for p in periods_for_year(year, mispel.get("startDate"), &changes) {
        let (pk, ps) = plant_for_period(&p, kwp, &storage_at, &changes);
        let grenzen = match pk {
            Some(k) if k != 0.0 => pauschal_limits(k, ps, Some(p.tr as f64), p.trs as f64, p.tk as f64),
            _ => Value::Null,
        };
        if grenzen.get("anwendbar") == Some(&Value::Bool(false)) {
            any_not_applicable = true;
        }
        let slots = if p.von <= today { rt.load_mispel_slots(&p.von, &p.bis, &today).await? } else { Vec::new() };
        let (p7, p9, p14, n, ohne) = sum_pauschal_slots(&slots);
        if mode == "abgrenzung" {
            year_slots.extend(slots);
        }
        let werte = if grenzen.is_null() { Value::Null } else { pauschal_year_end(&grenzen, p7, p9, p14) };
        perioden.push(json!({
            "von": p.von, "bis": p.bis, "tr": p.tr, "trs": p.trs, "rumpf": p.rumpf, "change": p.change,
            "plant": { "kwp": pk.map_or(Value::Null, jn), "storageKwh": ps.map_or(Value::Null, jn) },
            "grenzen": grenzen, "werte": werte, "slots": jn(n), "ohnePreis": jn(ohne),
            "laufend": p.von <= today && today <= p.bis, "zukunft": p.von > today,
        }));
    }
    if any_not_applicable {
        hinweise.push(json!("Über 30 kWp gibt es die Pauschaloption nicht — die Werte dienen nur zum Vergleich."));
    }
    base["perioden"] = Value::Array(perioden);
    base["hinweise"] = Value::Array(hinweise);
    if mode == "abgrenzung" {
        base["abgrenzung"] = abgrenzung_months(&year_slots);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S13-Historie: eine Stunde ohne Energiewert zählt nach dem Börsenpreis. Positiv oder unbekannt trennt die Folge,
    /// negativ setzt sie fort (4-h-Regel: ab der vierten Stunde betroffen).
    #[test]
    fn messluecke_zaehlt_nach_dem_boersenpreis() {
        let slot = |h: u32, p: f64| MSlot {
            ts: format!("2026-06-02T{h:02}:00:00.000Z"),
            month: "2026-06".into(),
            import_kwh: 0.0,
            export_kwh: 1.0,
            charge_kwh: 0.0,
            discharge_kwh: 0.0,
            price: Some(p),
            aw_zero: None,
        };
        let rule = get_eeg_negative_price_rule(Some(&json!("2021-06-01")), Some(450.0));
        assert_eq!(rule.rule, "4h");
        let lauf = |luecke: Option<f64>| {
            let mut slots = vec![slot(0, -5.0), slot(1, -5.0), slot(3, -5.0), slot(4, -5.0)];
            let h2 = parse_ms("2026-06-02T02:00:00Z").expect("Zeit") / 3_600_000;
            let preise: HourPrices = luecke.map(|p| (h2, (4.0 * p, 4))).into_iter().collect();
            let (mut streak, mut last) = (0.0, None);
            mark_aw_zero(&mut slots, &rule, &mut streak, &mut last, &preise);
            (streak, slots.iter().map(|s| s.aw_zero == Some(true)).collect::<Vec<_>>())
        };
        assert_eq!(lauf(Some(5.0)), (2.0, vec![false; 4]));
        assert_eq!(lauf(None), (2.0, vec![false; 4]));
        let (folge, betroffen) = lauf(Some(-5.0));
        assert_eq!(folge, 5.0);
        assert!(betroffen[3], "fünf negative Stunden am Stück: {betroffen:?}");
    }

    #[test]
    fn zeitraeume_und_grenzen() {
        assert_eq!(days_in_year(2028), 366);
        assert_eq!(period_days("2026-01-01", "2026-12-31"), (365, 183));
        let ps = periods_for_year(2026, Some(&json!("2026-03-01")), &[json!({"date": "2026-06-30", "kwp": 12})]);
        assert_eq!(ps.len(), 2);
        assert_eq!((ps[0].von.as_str(), ps[0].bis.as_str(), ps[1].von.as_str()), ("2026-03-01", "2026-06-30", "2026-07-01"));
        let l = pauschal_limits(10.0, Some(10.0), Some(365.0), 183.0, 365.0);
        assert_eq!(l["P1"], json!(5000));
        assert_eq!(l["P4"], json!(5500));
        assert_eq!(l["rumpf"], json!(false));
        let s = MSlot {
            ts: "x".into(),
            month: "2026-05".into(),
            import_kwh: 1.0,
            export_kwh: 2.0,
            charge_kwh: 1.0,
            discharge_kwh: 0.5,
            price: Some(-1.0),
            aw_zero: None,
        };
        assert_eq!(sum_pauschal_slots(std::slice::from_ref(&s)), (0.0, 1.0, 0.0, 1.0, 0.0));
        let a = abgrenzung_months(&[s]);
        assert_eq!(a["monate"][0]["f9"], json!(1));
        assert_eq!(a["jahr"]["f22"], a["jahr"]["f21"]);
    }
}
