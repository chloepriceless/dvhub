//! `history-tariff.js` @84694cce – Auswertung „dynamischer Tarif in der Historie“ (Christin 23.11.2026).
//!
//! Reine Rechenfunktionen. Die Summen sind addierbar und JSON-fest; sie stehen im Zwischenstand der Monatsablage
//! (`history_summary_cache`) und haben deshalb dieselben Feldnamen wie Node (serde, camelCase). Reihenfolge der
//! Additionen wie Node, damit die Ergebnisse bitgleich sind (Golden-Vektoren `testdata/vectors/history-tariff.jsonl`).

use crate::jsv::{fin, jn, jo, number, round_d, truthy};
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Node `TARIFF_FIT_MIN_PAIRS`.
pub const TARIFF_FIT_MIN_PAIRS: f64 = 16.0;
/// Node `SCATTER_BIN_MIN_CT`.
pub const SCATTER_BIN_MIN_CT: i64 = -50;
/// Node `SCATTER_BIN_MAX_CT`.
pub const SCATTER_BIN_MAX_CT: i64 = 100;
/// Node `SCATTER_MAX_POINTS`.
pub const SCATTER_MAX_POINTS: usize = 3000;

fn round2(v: f64) -> f64 {
    round_d(v, 2)
}

/// Node `finite(value)`: nicht null/undefined/'' und `Number(value)` endlich.
fn finite(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::String(s)) if s.is_empty() => None,
        _ => fin(v),
    }
}

/// Node `kwhOf(value)` = `Math.max(Number(value) || 0, 0)`.
fn kwh_of(v: Option<&Value>) -> f64 {
    let x = number(v);
    if x.is_nan() { 0.0 } else { x.max(0.0) }
}

fn ratio(num: f64, den: f64) -> Value {
    if den > 0.0 { jn(round2(num / den)) } else { Value::Null }
}

fn min_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

fn max_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

// ── Summen ────────────────────────────────────────────────────────────────

/// Node `createPart()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Part {
    pub slots: f64,
    pub import_kwh: f64,
    pub import_ct: f64,
    pub price_ct_sum: f64,
    pub spot_kwh: f64,
    pub spot_ct: f64,
    pub spot_price_ct: f64,
    pub house_kwh: f64,
    pub house_ct: f64,
    pub battery_kwh: f64,
    pub battery_ct: f64,
    pub cmp_slots: f64,
    pub cmp_kwh: f64,
    pub cmp_actual_ct: f64,
    pub cmp_fixed_ct: f64,
    pub cmp_base_ct: f64,
    pub cmp_m3_delta_ct: f64,
    pub m3_slots: f64,
    pub m3_kwh: f64,
    pub m3_delta_ct: f64,
    pub m3_unknown_slots: f64,
}

impl Part {
    /// `mergeNumbers(a, b)`.
    fn merged(&self, b: &Part) -> Part {
        Part {
            slots: self.slots + b.slots,
            import_kwh: self.import_kwh + b.import_kwh,
            import_ct: self.import_ct + b.import_ct,
            price_ct_sum: self.price_ct_sum + b.price_ct_sum,
            spot_kwh: self.spot_kwh + b.spot_kwh,
            spot_ct: self.spot_ct + b.spot_ct,
            spot_price_ct: self.spot_price_ct + b.spot_price_ct,
            house_kwh: self.house_kwh + b.house_kwh,
            house_ct: self.house_ct + b.house_ct,
            battery_kwh: self.battery_kwh + b.battery_kwh,
            battery_ct: self.battery_ct + b.battery_ct,
            cmp_slots: self.cmp_slots + b.cmp_slots,
            cmp_kwh: self.cmp_kwh + b.cmp_kwh,
            cmp_actual_ct: self.cmp_actual_ct + b.cmp_actual_ct,
            cmp_fixed_ct: self.cmp_fixed_ct + b.cmp_fixed_ct,
            cmp_base_ct: self.cmp_base_ct + b.cmp_base_ct,
            cmp_m3_delta_ct: self.cmp_m3_delta_ct + b.cmp_m3_delta_ct,
            m3_slots: self.m3_slots + b.m3_slots,
            m3_kwh: self.m3_kwh + b.m3_kwh,
            m3_delta_ct: self.m3_delta_ct + b.m3_delta_ct,
            m3_unknown_slots: self.m3_unknown_slots + b.m3_unknown_slots,
        }
    }
}

/// Node `createFee()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Fee {
    pub last_date: Option<String>,
    pub days: f64,
    pub eur: f64,
    pub missing_days: f64,
    pub var_days: f64,
    pub var_eur: f64,
    pub var_missing_days: f64,
    pub cmp_days: f64,
    pub cmp_fixed_eur: f64,
    pub cmp_actual_eur: f64,
    pub cmp_missing_days: f64,
}

/// Node `createFit()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Fit {
    pub n: f64,
    pub sx: f64,
    pub sy: f64,
    pub sxx: f64,
    pub sxy: f64,
    pub syy: f64,
    pub kwh: f64,
    pub mk_min: Option<f64>,
    pub mk_max: Option<f64>,
}

impl Fit {
    fn add(&mut self, s: f64, p: f64, kwh: f64) {
        self.n += 1.0;
        self.sx += s;
        self.sy += p;
        self.sxx += s * s;
        self.sxy += s * p;
        self.syy += p * p;
        self.kwh += kwh;
        let markup = p - s;
        self.mk_min = Some(self.mk_min.map_or(markup, |m| m.min(markup)));
        self.mk_max = Some(self.mk_max.map_or(markup, |m| m.max(markup)));
    }

    /// `mergeFit(a, b)`.
    fn merged(&self, b: &Fit) -> Fit {
        Fit {
            n: self.n + b.n,
            sx: self.sx + b.sx,
            sy: self.sy + b.sy,
            sxx: self.sxx + b.sxx,
            sxy: self.sxy + b.sxy,
            syy: self.syy + b.syy,
            kwh: self.kwh + b.kwh,
            mk_min: min_opt(self.mk_min, b.mk_min),
            mk_max: max_opt(self.mk_max, b.mk_max),
        }
    }
}

/// Node `createBin()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Bin {
    pub n: f64,
    pub kwh: f64,
    pub sum_s: f64,
    pub sum_p: f64,
    pub min_p: Option<f64>,
    pub max_p: Option<f64>,
}

impl Bin {
    fn add(&mut self, s: f64, p: f64, kwh: f64) {
        self.n += 1.0;
        self.kwh += kwh;
        self.sum_s += s;
        self.sum_p += p;
        self.min_p = Some(self.min_p.map_or(p, |m| m.min(p)));
        self.max_p = Some(self.max_p.map_or(p, |m| m.max(p)));
    }

    /// `mergeBin(a, b)`.
    fn merged(&self, b: &Bin) -> Bin {
        Bin {
            n: self.n + b.n,
            kwh: self.kwh + b.kwh,
            sum_s: self.sum_s + b.sum_s,
            sum_p: self.sum_p + b.sum_p,
            min_p: min_opt(self.min_p, b.min_p),
            max_p: max_opt(self.max_p, b.max_p),
        }
    }
}

/// `{ real, est }`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Pair<T> {
    pub real: T,
    pub est: T,
}

/// Formel-Gruppe je Tarif und Modul-3-Fenster.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Group {
    pub tariff_key: Value,
    pub tariff_label: Value,
    pub mode: Value,
    pub window_id: Value,
    pub window_label: Value,
    pub vat_pct: f64,
    pub pos: Pair<Fit>,
    pub neg: Pair<Fit>,
}

/// Gruppen in Einfügereihenfolge (JS-Objekt mit Zeichenketten-Schlüsseln).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Groups(pub Vec<(String, Group)>);

impl Serialize for Groups {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de> Deserialize<'de> for Groups {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Groups;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("Objekt")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Groups, A::Error> {
                let mut out = Vec::new();
                while let Some((k, v)) = a.next_entry::<String, Group>()? {
                    out.push((k, v));
                }
                Ok(Groups(out))
            }
        }
        d.deserialize_map(V)
    }
}

/// Klasse der Entladung nach Anteil Akku→Netz.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DischargeBin {
    pub dc: f64,
    pub btg: f64,
    pub value_ct: f64,
    pub dc_p_ct: f64,
    pub dc_s_ct: f64,
}

/// Node `createSelfUse()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct SelfUse {
    pub slots: f64,
    pub skipped_no_price_slots: f64,
    pub skipped_no_flow_slots: f64,
    pub load_kwh: f64,
    pub load_ct: f64,
    pub grid_kwh: f64,
    pub grid_ct: f64,
    pub load_measured_kwh: f64,
    pub load_measured_ct: f64,
    pub charge_grid_local_kwh: f64,
    pub charge_grid_local_ct: f64,
    pub pv_measured_ct: f64,
    pub solar_export_ct: f64,
    pub battery_export_ct: f64,
    /// Schlüssel 0–100 (JS: ganzzahlige Schlüssel aufsteigend).
    pub discharge_bins: BTreeMap<u32, DischargeBin>,
    pub pv_direct_kwh: f64,
    pub pv_direct_gain_ct: f64,
    pub charge_pv_kwh: f64,
    pub charge_grid_kwh: f64,
    pub charge_cost_ct: f64,
    pub charge_grid_ct: f64,
    pub discharge_house_kwh: f64,
    pub discharge_grid_kwh: f64,
    pub discharge_value_ct: f64,
    pub export_kwh: f64,
    pub export_ct: f64,
    pub pv_kwh: f64,
    pub pv_ct: f64,
}

/// Bezug je Zone eines Zeitzonen-Tarifs (Rust-eigen, A-P14-23): Band-Beschriftung, ohne Band „Standard“.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Zone {
    pub label: String,
    /// Kennungen der Bänder dieser Zone in Reihenfolge des ersten Auftretens (leer = Standard-Preis).
    pub band_ids: Vec<String>,
    pub slots: f64,
    pub import_kwh: f64,
    pub import_ct: f64,
}

/// Beschriftung der Zone ohne Band (Standard-Preis des Zeitzonen-Tarifs).
pub const STANDARD_ZONE_LABEL: &str = "Standard";

/// Node `createTariffSums({detail, withFee})`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TariffSums {
    pub variable_slots: f64,
    pub unpriced_slots: f64,
    pub all_import_kwh: f64,
    pub all_import_ct: f64,
    pub real: Part,
    pub est: Part,
    pub fee: Option<Fee>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Groups>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bins: Option<BTreeMap<i64, Pair<Bin>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_use: Option<SelfUse>,
    /// Zonen eines Zeitzonen-Tarifs (A-P14-23); erst mit der ersten bewerteten Viertelstunde eines solchen Tarifs da,
    /// sonst fehlt das Feld (Monatsablage und Antwort wie Node).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zones: Option<Vec<Zone>>,
}

/// `createTariffSums({ detail = false, withFee = true })`.
pub fn create_tariff_sums(detail: bool, with_fee: bool) -> TariffSums {
    TariffSums {
        fee: with_fee.then(Fee::default),
        groups: detail.then(Groups::default),
        bins: detail.then(BTreeMap::new),
        self_use: detail.then(SelfUse::default),
        ..TariffSums::default()
    }
}

/// `scatterBinIndex(spotCt)`.
pub fn scatter_bin_index(spot_ct: f64) -> i64 {
    let f = spot_ct.floor();
    (f.max(SCATTER_BIN_MIN_CT as f64).min(SCATTER_BIN_MAX_CT as f64)) as i64
}

fn add_fee(fee: &mut Fee, slot: &Map<String, Value>) {
    let date = match slot.get("tariffDate") {
        Some(Value::String(s)) if !s.is_empty() => s.as_str(),
        _ => return,
    };
    if fee.last_date.as_deref() == Some(date) {
        return;
    }
    fee.last_date = Some(date.to_string());
    let day_fee = finite(slot.get("tariffFeeEurDay"));
    fee.days += 1.0;
    match day_fee {
        None => fee.missing_days += 1.0,
        Some(f) => fee.eur += f,
    }
    if truthy(slot.get("tariffVariable")) {
        fee.var_days += 1.0;
        match day_fee {
            None => fee.var_missing_days += 1.0,
            Some(f) => fee.var_eur += f,
        }
    }
    if truthy(slot.get("tariffCompareDay")) {
        let cmp_fee = finite(slot.get("tariffCompareFeeEurDay"));
        match (cmp_fee, day_fee) {
            (Some(c), Some(d)) => {
                fee.cmp_days += 1.0;
                fee.cmp_fixed_eur += c;
                fee.cmp_actual_eur += d;
            }
            _ => fee.cmp_missing_days += 1.0,
        }
    }
}

/// `tariffFlowsOf(slot)`: [PV direkt, Netz direkt, Akku→Haus, PV→Akku, Netz→Akku, Akku→Netz, PV→Netz].
pub fn tariff_flows_of(slot: &Map<String, Value>) -> [f64; 7] {
    if let Some(Value::Array(a)) = slot.get("tariffFlows") {
        let mut out = [0.0; 7];
        for (i, v) in a.iter().take(7).enumerate() {
            out[i] = kwh_of(Some(v));
        }
        return out;
    }
    let k = |f: &str| kwh_of(slot.get(f));
    [
        k("solarDirectUseKwh"),
        k("gridDirectUseKwh"),
        k("batteryDirectUseKwh") + k("secondBatteryDirectUseKwh"),
        k("solarToBatteryKwh") + k("secondSolarToBatteryKwh"),
        k("gridToBatteryKwh") + k("secondGridToBatteryKwh"),
        k("batteryToGridKwh") + k("secondBatteryToGridKwh"),
        k("solarToGridKwh"),
    ]
}

/// `tariffFlowsOf` als JSON-Liste (Länge wie die Eingabe, wenn `tariffFlows` schon da ist).
pub fn tariff_flows_value(slot: &Map<String, Value>) -> Value {
    if let Some(Value::Array(a)) = slot.get("tariffFlows") {
        return Value::Array(a.iter().map(|v| jn(kwh_of(Some(v)))).collect());
    }
    Value::Array(tariff_flows_of(slot).iter().map(|x| jn(*x)).collect())
}

fn add_self_use(su: &mut SelfUse, slot: &Map<String, Value>, flows: &[f64; 7]) {
    let p = number(slot.get("userImportPriceCtKwh"));
    // Wert der Einspeisung: fester Satz der Viertelstunde, sonst Börse.
    let feed_in = crate::feed_in::slot_price(slot);
    let s = number(feed_in);
    let [solar_direct, grid_direct, batt_direct, solar_to_batt, grid_to_batt, batt_to_grid, solar_to_grid] = *flows;
    let load = solar_direct + grid_direct + batt_direct;
    let any_flow = load + solar_to_batt + grid_to_batt + batt_to_grid + solar_to_grid > 0.0;
    if !truthy(slot.get("importPriceKnown")) || !p.is_finite() || finite(feed_in).is_none() {
        if any_flow || kwh_of(slot.get("loadKwh")) > 0.0 {
            su.skipped_no_price_slots += 1.0;
        }
        return;
    }
    if !any_flow {
        if kwh_of(slot.get("loadKwh")) > 0.001 {
            su.skipped_no_flow_slots += 1.0;
        }
        return;
    }
    su.slots += 1.0;
    su.load_kwh += load;
    su.load_ct += load * p;
    su.load_measured_kwh += kwh_of(slot.get("loadKwh"));
    su.load_measured_ct += kwh_of(slot.get("loadKwh")) * p;
    let from_vrm = match slot.get("batteryFlowsVrm") {
        Some(Value::Bool(b)) => *b,
        _ => slot.get("vrmFlows") == Some(&Value::Bool(true)) || slot.get("sourceKind").and_then(Value::as_str) == Some("vrm_import"),
    };
    if !from_vrm {
        su.charge_grid_local_kwh += grid_to_batt;
        su.charge_grid_local_ct += grid_to_batt * p;
        let dc = batt_direct + batt_to_grid;
        if dc > 0.0 {
            let k = ((batt_to_grid / dc) * 100.0 + 1e-9).floor().clamp(0.0, 100.0) as u32;
            let bin = su.discharge_bins.entry(k).or_default();
            bin.dc += dc;
            bin.btg += batt_to_grid;
            bin.value_ct += batt_direct * p + batt_to_grid * s;
            bin.dc_p_ct += dc * p;
            bin.dc_s_ct += dc * s;
        }
    }
    su.pv_measured_ct += kwh_of(slot.get("pvKwh")) * s;
    su.solar_export_ct += solar_to_grid * s;
    su.battery_export_ct += batt_to_grid * s;
    su.grid_kwh += grid_direct + grid_to_batt;
    su.grid_ct += (grid_direct + grid_to_batt) * p;
    su.pv_direct_kwh += solar_direct;
    su.pv_direct_gain_ct += solar_direct * (p - s);
    su.charge_pv_kwh += solar_to_batt;
    su.charge_grid_kwh += grid_to_batt;
    su.charge_cost_ct += solar_to_batt * s + grid_to_batt * p;
    su.charge_grid_ct += grid_to_batt * p;
    su.discharge_house_kwh += batt_direct;
    su.discharge_grid_kwh += batt_to_grid;
    su.discharge_value_ct += batt_direct * p + batt_to_grid * s;
    su.export_kwh += solar_to_grid + batt_to_grid;
    su.export_ct += (solar_to_grid + batt_to_grid) * s;
    su.pv_kwh += solar_direct + solar_to_batt + solar_to_grid;
    su.pv_ct += (solar_direct + solar_to_batt + solar_to_grid) * s;
}

fn nullish_or(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        Some(x) => x.clone(),
    }
}

/// Bewertete Viertelstunde eines Zeitzonen-Tarifs in ihre Zone (Band-Beschriftung) zählen.
fn add_zone(zones: &mut Vec<Zone>, slot: &Map<String, Value>, imp: f64, p: f64) {
    let band_id = slot.get("tariffBandId").and_then(Value::as_str);
    let label = match (band_id, slot.get("tariffBandLabel").and_then(Value::as_str)) {
        (Some(_), Some(l)) => l,
        (Some(id), None) => id,
        (None, _) => STANDARD_ZONE_LABEL,
    };
    // Bänder mit gleicher Beschriftung zusammen, der Standard-Preis außerhalb der Bänder (keine Kennung) immer für sich.
    let zone = match zones.iter().position(|z| z.label == label && z.band_ids.is_empty() == band_id.is_none()) {
        Some(i) => &mut zones[i],
        None => {
            zones.push(Zone { label: label.to_string(), ..Zone::default() });
            zones.last_mut().expect("eben angelegt")
        }
    };
    if let Some(id) = band_id
        && !zone.band_ids.iter().any(|b| b == id)
    {
        zone.band_ids.push(id.to_string());
    }
    zone.slots += 1.0;
    zone.import_kwh += imp;
    zone.import_ct += imp * p;
}

/// Zonen für die Antwort: kWh, Kosten, Durchschnittspreis und Mengenanteil je Zone.
fn finalize_zones(zones: &[Zone]) -> Value {
    let total: f64 = zones.iter().map(|z| z.import_kwh).sum();
    Value::Array(
        zones
            .iter()
            .map(|z| {
                json!({
                    "label": z.label,
                    "bandIds": z.band_ids,
                    "slots": jn(z.slots),
                    "importKwh": jn(round2(z.import_kwh)),
                    "importCostCt": jn(round_d(z.import_ct, 4)),
                    "importCostEur": jn(round2(z.import_ct / 100.0)),
                    "avgCtKwh": ratio(z.import_ct, z.import_kwh),
                    "sharePct": if total > 0.0 { jn(round2(z.import_kwh / total * 100.0)) } else { Value::Null },
                })
            })
            .collect(),
    )
}

/// `addSlotToTariffSums(sums, slot)` (ändert `sums`).
pub fn add_slot_to_tariff_sums(sums: &mut TariffSums, slot: &Map<String, Value>) {
    if let Some(fee) = sums.fee.as_mut() {
        add_fee(fee, slot);
    }
    let flows = tariff_flows_of(slot);
    let p = number(slot.get("userImportPriceCtKwh"));
    let imp = kwh_of(slot.get("importKwh"));
    if truthy(slot.get("importPriceKnown")) && p.is_finite() {
        sums.all_import_kwh += imp;
        sums.all_import_ct += imp * p;
    }
    if truthy(slot.get("tariffVariable")) {
        sums.variable_slots += 1.0;
        if !truthy(slot.get("tariffPriced")) {
            sums.unpriced_slots += 1.0;
        } else {
            let estimated = slot.get("priceSource").and_then(Value::as_str) == Some("estimate");
            let part = if estimated { &mut sums.est } else { &mut sums.real };
            part.slots += 1.0;
            part.import_kwh += imp;
            part.import_ct += imp * p;
            part.price_ct_sum += p;
            let s = finite(slot.get("marketPriceCtKwh"));
            if let Some(s) = s {
                part.spot_kwh += imp;
                part.spot_ct += imp * s;
                part.spot_price_ct += imp * p;
            }
            let house = flows[1];
            let battery = flows[4];
            part.house_kwh += house;
            part.house_ct += house * p;
            part.battery_kwh += battery;
            part.battery_ct += battery * p;
            let m3_active = truthy(slot.get("tariffM3Active"));
            let m3_known = finite(slot.get("tariffM3DeltaCtKwh"));
            let m3_delta = if m3_active { m3_known.unwrap_or(0.0) } else { 0.0 };
            if m3_active {
                if m3_known.is_some() {
                    part.m3_slots += 1.0;
                    part.m3_kwh += imp;
                    part.m3_delta_ct += imp * m3_delta;
                } else {
                    part.m3_unknown_slots += 1.0;
                }
            }
            if let Some(fixed_ct) = finite(slot.get("tariffCompareCtKwh")) {
                part.cmp_slots += 1.0;
                part.cmp_kwh += imp;
                part.cmp_actual_ct += imp * p;
                part.cmp_fixed_ct += imp * (fixed_ct + m3_delta);
                part.cmp_base_ct += imp * fixed_ct;
                part.cmp_m3_delta_ct += imp * m3_delta;
            }
            let tou = slot.get("tariffKind").and_then(Value::as_str) == Some("tou");
            if tou {
                add_zone(sums.zones.get_or_insert_with(Vec::new), slot, imp, p);
            }
            // Formel p = a + b·s und Streuung nur für börsengebundene Preise; ein Zeitzonen-Tarif hängt nicht am Spot.
            if let (Some(groups), Some(s), false) = (sums.groups.as_mut(), s, tou) {
                let key = match slot.get("tariffGroupKey") {
                    Some(v) if truthy(Some(v)) => dvhub_config::js::to_js_string(Some(v)),
                    _ => "base|std".to_string(),
                };
                let idx = match groups.0.iter().position(|(k, _)| *k == key) {
                    Some(i) => i,
                    None => {
                        groups.0.push((
                            key,
                            Group {
                                tariff_key: nullish_or(slot.get("tariffKey")),
                                tariff_label: nullish_or(slot.get("tariffLabel")),
                                mode: nullish_or(slot.get("tariffMode")),
                                window_id: nullish_or(slot.get("tariffWindowId")),
                                window_label: nullish_or(slot.get("tariffWindowLabel")),
                                vat_pct: finite(slot.get("tariffVatPct")).unwrap_or(19.0),
                                ..Group::default()
                            },
                        ));
                        groups.0.len() - 1
                    }
                };
                let group = &mut groups.0[idx].1;
                let side = if s >= 0.0 { &mut group.pos } else { &mut group.neg };
                let fit = if estimated { &mut side.est } else { &mut side.real };
                fit.add(s, p, imp);
                if let Some(bins) = sums.bins.as_mut() {
                    let bin = bins.entry(scatter_bin_index(s)).or_default();
                    let b = if estimated { &mut bin.est } else { &mut bin.real };
                    b.add(s, p, imp);
                }
            }
        }
    }
    if let Some(su) = sums.self_use.as_mut() {
        add_self_use(su, slot, &flows);
    }
}

// ── Formel p = a + b·s ────────────────────────────────────────────────────

/// `computeTariffFit(fit, vatPct = 19)`.
pub fn compute_tariff_fit(fit: &Fit, vat_pct: f64) -> Value {
    let n = fit.n;
    if n.partial_cmp(&TARIFF_FIT_MIN_PAIRS).is_none_or(std::cmp::Ordering::is_lt) {
        return Value::Null;
    }
    let sxx_c = fit.sxx - (fit.sx * fit.sx) / n;
    if sxx_c / n < 1e-6 {
        return Value::Null;
    }
    let sxy_c = fit.sxy - (fit.sx * fit.sy) / n;
    let syy_c = fit.syy - (fit.sy * fit.sy) / n;
    let b = sxy_c / sxx_c;
    let a = (fit.sy - b * fit.sx) / n;
    let r2 = if syy_c > 1e-9 { ((b * sxy_c) / syy_c).clamp(0.0, 1.0) } else { 1.0 };
    let vat = if vat_pct.is_finite() { vat_pct } else { 19.0 };
    let to_net = 1.0 / (1.0 + vat / 100.0);
    json!({
        "gross": { "interceptCtKwh": jn(round_d(a, 3)), "slope": jn(round_d(b, 4)) },
        "net": { "interceptCtKwh": jn(round_d(a * to_net, 3)), "slope": jn(round_d(b * to_net, 4)) },
        "markupPctGross": jn(round_d((b - 1.0) * 100.0, 2)),
        "markupPctNet": jn(round_d((b * to_net - 1.0) * 100.0, 2)),
        "r2": jn(round_d(r2, 4)),
    })
}

fn fit_summary(fit: &Fit, out: &mut Map<String, Value>) {
    let n = fit.n;
    out.insert("n".into(), jn(n));
    out.insert("importKwh".into(), jn(round2(fit.kwh)));
    out.insert("avgMarkupCtKwh".into(), if n > 0.0 { jn(round2((fit.sy - fit.sx) / n)) } else { Value::Null });
    out.insert("markupMinCtKwh".into(), jo(fit.mk_min.map(round2)));
    out.insert("markupMaxCtKwh".into(), jo(fit.mk_max.map(round2)));
}

/// Eintrag der Klassenliste (`{idx, ...bin, estimatedN}`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct BinItem {
    pub idx: i64,
    pub n: f64,
    pub kwh: f64,
    pub sum_s: f64,
    pub sum_p: f64,
    pub min_p: Option<f64>,
    pub max_p: Option<f64>,
    pub estimated_n: f64,
}

fn spot_percentile(bins: &[BinItem], q: f64) -> Option<f64> {
    let positive: Vec<&BinItem> = bins.iter().filter(|b| b.idx >= 0 && b.n > 0.0).collect();
    let total: f64 = positive.iter().map(|b| b.n).sum();
    if total == 0.0 {
        return None;
    }
    let target = q * total;
    let mut cum = 0.0;
    for b in &positive {
        cum += b.n;
        if cum >= target {
            return Some(round2(b.sum_s / b.n));
        }
    }
    positive.last().map(|b| round2(b.sum_s / b.n))
}

fn merged_bins(sums: &TariffSums, exclude: bool) -> Vec<BinItem> {
    let Some(bins) = sums.bins.as_ref() else { return Vec::new() };
    bins.iter()
        .map(|(idx, pair)| {
            let b = if exclude { pair.real.clone() } else { pair.real.merged(&pair.est) };
            BinItem {
                idx: *idx,
                n: b.n,
                kwh: b.kwh,
                sum_s: b.sum_s,
                sum_p: b.sum_p,
                min_p: b.min_p,
                max_p: b.max_p,
                estimated_n: pair.est.n,
            }
        })
        .collect()
}

fn markup_at(fit: &Value, spot: Option<f64>) -> Value {
    let (Some(g), Some(spot)) = (fit.get("gross"), spot) else { return Value::Null };
    let a = number(g.get("interceptCtKwh"));
    let b = number(g.get("slope"));
    json!({ "spotCtKwh": jn(spot), "markupCtKwh": jn(round2(a + (b - 1.0) * spot)) })
}

/// Ergebnis von [`finalize_tariff_fits`].
pub struct TariffFits {
    pub fits: Value,
    pub overall: Value,
    pub spot_p10: Option<f64>,
    pub spot_p90: Option<f64>,
    pub bin_list: Vec<BinItem>,
}

impl TariffFits {
    /// Wie Node `{fits, overall, spotP10CtKwh, spotP90CtKwh, binList}`.
    pub fn to_json(&self) -> Value {
        json!({
            "fits": self.fits, "overall": self.overall, "spotP10CtKwh": jo(self.spot_p10),
            "spotP90CtKwh": jo(self.spot_p90), "binList": serde_json::to_value(&self.bin_list).unwrap_or(Value::Null),
        })
    }
}

/// `finalizeTariffFits(sums, { excludeEstimated })`.
pub fn finalize_tariff_fits(sums: &TariffSums, exclude: bool) -> TariffFits {
    let bin_list = merged_bins(sums, exclude);
    let p10 = spot_percentile(&bin_list, 0.1);
    let p90 = spot_percentile(&bin_list, 0.9);
    let mut overall = Fit::default();
    let mut fits: Vec<(f64, Value)> = Vec::new();
    for (key, group) in sums.groups.as_ref().map(|g| g.0.as_slice()).unwrap_or_default() {
        let pos = if exclude { group.pos.real.clone() } else { group.pos.real.merged(&group.pos.est) };
        let neg = if exclude { group.neg.real.clone() } else { group.neg.real.merged(&group.neg.est) };
        overall = overall.merged(&pos);
        let fit = compute_tariff_fit(&pos, group.vat_pct);
        let mut e = Map::new();
        e.insert("key".into(), Value::String(key.clone()));
        e.insert("tariffKey".into(), group.tariff_key.clone());
        e.insert("tariffLabel".into(), group.tariff_label.clone());
        e.insert("mode".into(), group.mode.clone());
        e.insert("windowId".into(), group.window_id.clone());
        e.insert("windowLabel".into(), group.window_label.clone());
        e.insert("vatPct".into(), jn(group.vat_pct));
        fit_summary(&pos, &mut e);
        let a10 = markup_at(&fit, p10);
        let a90 = markup_at(&fit, p90);
        e.insert("fit".into(), fit);
        e.insert("atP10".into(), a10);
        e.insert("atP90".into(), a90);
        let negative = if neg.n > 0.0 {
            let mut m = Map::new();
            fit_summary(&neg, &mut m);
            m.insert("fit".into(), compute_tariff_fit(&neg, group.vat_pct));
            Value::Object(m)
        } else {
            Value::Null
        };
        let keep = pos.n > 0.0 || !negative.is_null();
        e.insert("negative".into(), negative);
        if keep {
            fits.push((pos.n, Value::Object(e)));
        }
    }
    // Stabile Sortierung nach n absteigend.
    fits.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let vat = sums.groups.as_ref().and_then(|_| fits.first().map(|(_, f)| number(f.get("vatPct")))).unwrap_or(19.0);
    let overall_v = if overall.n > 0.0 {
        let mut m = Map::new();
        fit_summary(&overall, &mut m);
        m.insert("fit".into(), compute_tariff_fit(&overall, vat));
        Value::Object(m)
    } else {
        Value::Null
    };
    TariffFits {
        fits: Value::Array(fits.into_iter().map(|(_, v)| v).collect()),
        overall: overall_v,
        spot_p10: p10,
        spot_p90: p90,
        bin_list,
    }
}

// ── Zeile / Zeitraum ──────────────────────────────────────────────────────

/// `finalizeTariffRow(sums, { excludeEstimated })`.
pub fn finalize_tariff_row(sums: &TariffSums, exclude: bool) -> Map<String, Value> {
    let part = if exclude { sums.real.clone() } else { sums.real.merged(&sums.est) };
    let all_est_kwh = sums.est.import_kwh;
    let all_kwh = sums.real.import_kwh + sums.est.import_kwh;
    let fee = sums.fee.as_ref();
    let import_cost_eur = round2(part.import_ct / 100.0);
    let compared = part.cmp_slots > 0.0;
    let has_p14a = part.m3_slots > 0.0;
    struct Cmp {
        actual: f64,
        fixed: f64,
        without: Option<(f64, f64)>,
    }
    let fixed_compare = compared.then(|| {
        let actual = round2(part.cmp_actual_ct / 100.0);
        let fixed = round2(part.cmp_fixed_ct / 100.0);
        let without = (has_p14a && part.cmp_m3_delta_ct != 0.0)
            .then(|| (round2((part.cmp_actual_ct - part.cmp_m3_delta_ct) / 100.0), round2(part.cmp_base_ct / 100.0)));
        Cmp { actual, fixed, without }
    });
    let fixed_compare_v = fixed_compare.as_ref().map_or(Value::Null, |c| {
        json!({
            "slots": jn(part.cmp_slots),
            "importKwh": jn(round2(part.cmp_kwh)),
            "ctKwh": ratio(part.cmp_base_ct, part.cmp_kwh),
            "ctKwhWithP14a": ratio(part.cmp_fixed_ct, part.cmp_kwh),
            "actualEur": jn(c.actual),
            "fixedEur": jn(c.fixed),
            "savingsEur": jn(round2(c.fixed - c.actual)),
            "withoutP14a": c.without.map_or(Value::Null, |(a, f)| json!({ "actualEur": jn(a), "fixedEur": jn(f), "savingsEur": jn(round2(f - a)) })),
        })
    });
    let p14a = if part.m3_slots > 0.0 || part.m3_unknown_slots > 0.0 {
        json!({
            "slots": jn(part.m3_slots),
            "importKwh": jn(round2(part.m3_kwh)),
            "unknownSlots": jn(part.m3_unknown_slots),
            "savedDynamicEur": jn(round2(-part.m3_delta_ct / 100.0)),
            "savedFixedEur": if compared { jn(round2(-part.cmp_m3_delta_ct / 100.0)) } else { Value::Null },
            "avgImportCtKwhWithout": ratio(part.import_ct - part.m3_delta_ct, part.import_kwh),
        })
    } else {
        Value::Null
    };
    let base_fee = fee.map_or(Value::Null, |f| {
        json!({
            "eur": jn(round2(f.eur)), "days": jn(f.days), "missingDays": jn(f.missing_days),
            "variableEur": jn(round2(f.var_eur)), "variableDays": jn(f.var_days), "variableMissingDays": jn(f.var_missing_days),
        })
    });
    let variable_cost_with_fee = match fee {
        Some(f) if f.var_days > 0.0 && f.var_missing_days == 0.0 && part.slots > 0.0 => jn(round2(import_cost_eur + f.var_eur)),
        _ => Value::Null,
    };
    let all_cost_with_fee = match fee {
        Some(f) if f.days > 0.0 && f.missing_days == 0.0 => jn(round2(sums.all_import_ct / 100.0 + f.eur)),
        _ => Value::Null,
    };
    let mut fixed_compare_with_fee = Value::Null;
    if let (Some(f), Some(c)) = (fee, fixed_compare.as_ref())
        && f.cmp_days > 0.0
        && f.cmp_missing_days == 0.0
    {
        let fee_fixed = round2(f.cmp_fixed_eur);
        let fee_actual = round2(f.cmp_actual_eur);
        let fixed = round2(c.fixed + fee_fixed);
        let actual = round2(c.actual + fee_actual);
        let without = c.without.map_or(Value::Null, |(wa, wf)| {
            let w_fixed = round2(wf + fee_fixed);
            let w_actual = round2(wa + fee_actual);
            json!({ "actualEur": jn(w_actual), "fixedEur": jn(w_fixed), "savingsEur": jn(round2(w_fixed - w_actual)) })
        });
        fixed_compare_with_fee = json!({
            "days": jn(f.cmp_days), "feeFixedEur": jn(fee_fixed), "feeActualEur": jn(fee_actual), "fixedEur": jn(fixed),
            "actualEur": jn(actual), "savingsEur": jn(round2(fixed - actual)), "withoutP14a": without,
        });
    }
    let v = json!({
        "excludeEstimated": exclude,
        "variableSlots": jn(sums.variable_slots),
        "unpricedSlots": jn(sums.unpriced_slots),
        "pricedSlots": jn(part.slots),
        "estimatedSlots": jn(sums.est.slots),
        "estimatedImportKwh": jn(round2(all_est_kwh)),
        "estimatedSharePct": if all_kwh > 0.0 { jn(round2((all_est_kwh / all_kwh) * 100.0)) } else { Value::Null },
        "importKwh": jn(round2(part.import_kwh)),
        "importCostEur": jn(import_cost_eur),
        "avgImportCtKwh": ratio(part.import_ct, part.import_kwh),
        "avgSlotCtKwh": ratio(part.price_ct_sum, part.slots),
        "avgSpotWeightedCtKwh": ratio(part.spot_ct, part.spot_kwh),
        "avgMarkupCtKwh": ratio(part.spot_price_ct - part.spot_ct, part.spot_kwh),
        "house": { "importKwh": jn(round2(part.house_kwh)), "avgCtKwh": ratio(part.house_ct, part.house_kwh) },
        "battery": { "importKwh": jn(round2(part.battery_kwh)), "avgCtKwh": ratio(part.battery_ct, part.battery_kwh) },
        "fixedCompare": fixed_compare_v,
        "p14a": p14a,
        "baseFee": base_fee,
        "variableCostWithFeeEur": variable_cost_with_fee,
        "allImportKwh": jn(round2(sums.all_import_kwh)),
        "allImportCostEur": jn(round2(sums.all_import_ct / 100.0)),
        "allCostWithFeeEur": all_cost_with_fee,
        "fixedCompareWithFee": fixed_compare_with_fee,
        "compareFeeMissingDays": fee.map_or(Value::Null, |f| jn(f.cmp_missing_days)),
    });
    match v {
        Value::Object(mut m) => {
            if let Some(z) = sums.zones.as_deref() {
                m.insert("zones".into(), finalize_zones(z));
            }
            m
        }
        _ => Map::new(),
    }
}

// ── Eigenverbrauch bewertet (T4/T7) ───────────────────────────────────────

#[derive(Clone, Copy, Default)]
struct Valued {
    charge_cost_ct: f64,
    discharge_value_ct: f64,
    charge_grid_kwh: f64,
    discharge_house_kwh: f64,
    discharge_grid_kwh: f64,
    load_kwh: f64,
    load_ct: f64,
    stored_ct: Option<f64>,
    soc_correction_ct: f64,
    battery_result_ct: f64,
    advantage_ct: f64,
}

/// `storageUsable(storage)`.
fn storage_usable(storage: Option<&Value>) -> bool {
    let Some(s) = storage else { return false };
    truthy(s.get("capability").and_then(|c| c.get("measurable")))
        && !truthy(s.get("secondBattery"))
        && truthy(s.get("totals"))
        && s.get("totals").and_then(|t| t.get("status")).and_then(Value::as_str) == Some("ok")
}

/// `finalizeSelfUse(selfUse, { storedDeltaKwh, storage })`.
pub fn finalize_self_use(su: Option<&SelfUse>, stored_delta_kwh: Option<&Value>, storage: Option<&Value>) -> Value {
    let Some(su) = su else { return Value::Null };
    let discharge = su.discharge_house_kwh + su.discharge_grid_kwh;
    let charge = su.charge_pv_kwh + su.charge_grid_kwh;
    let delta = finite(stored_delta_kwh);
    let net_charge = charge - delta.unwrap_or(0.0);
    let value = |mut v: Valued| -> Valued {
        let stored_ct = if charge > 0.0 {
            Some(v.charge_cost_ct / charge)
        } else if discharge > 0.0 {
            Some(v.discharge_value_ct / discharge)
        } else {
            None
        };
        let soc_correction_ct = match (delta, stored_ct) {
            (Some(d), Some(s)) => d * s,
            _ => 0.0,
        };
        let battery_result_ct = v.discharge_value_ct - v.charge_cost_ct + soc_correction_ct;
        v.stored_ct = stored_ct;
        v.soc_correction_ct = soc_correction_ct;
        v.battery_result_ct = battery_result_ct;
        v.advantage_ct = su.pv_direct_gain_ct + battery_result_ct;
        v
    };
    let flows = value(Valued {
        charge_cost_ct: su.charge_cost_ct,
        discharge_value_ct: su.discharge_value_ct,
        charge_grid_kwh: su.charge_grid_kwh,
        discharge_house_kwh: su.discharge_house_kwh,
        discharge_grid_kwh: su.discharge_grid_kwh,
        load_kwh: su.load_kwh,
        load_ct: su.load_ct,
        ..Valued::default()
    });
    let totals = if storage_usable(storage) { storage.and_then(|s| s.get("totals")) } else { None };
    // (valued, etaD, etaCh, otherCt)
    let ac = match totals {
        Some(t) if su.load_measured_kwh > 0.0 => {
            let eta_d = number(t.get("dischargeEta"));
            let eta_ch_raw = t.get("chargerEta").filter(|v| !v.is_null());
            let eta_ch = eta_ch_raw.map_or(1.0, |v| number(Some(v)));
            let loss_d = 1.0 - eta_d;
            let extra_ch = 1.0 / eta_ch - 1.0;
            let mut house = su.discharge_house_kwh;
            let mut grid = su.discharge_grid_kwh;
            let mut dvc = su.discharge_value_ct;
            for b in su.discharge_bins.values() {
                if b.dc.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
                    continue;
                }
                let q = b.btg / b.dc;
                if q <= eta_d {
                    house -= loss_d * b.dc;
                    dvc -= loss_d * b.dc_p_ct;
                } else {
                    house -= b.dc - b.btg;
                    grid -= b.btg - eta_d * b.dc;
                    dvc += eta_d * b.dc_s_ct - b.value_ct;
                }
            }
            let valued = value(Valued {
                charge_cost_ct: su.charge_cost_ct + su.charge_grid_local_ct * extra_ch,
                discharge_value_ct: dvc,
                charge_grid_kwh: su.charge_grid_kwh + su.charge_grid_local_kwh * extra_ch,
                discharge_house_kwh: house.max(0.0),
                discharge_grid_kwh: grid.max(0.0),
                load_kwh: su.load_measured_kwh,
                load_ct: su.load_measured_ct,
                ..Valued::default()
            });
            let cost_ct = su.grid_ct + su.pv_measured_ct - su.solar_export_ct - su.battery_export_ct - valued.soc_correction_ct;
            let components_ct = valued.advantage_ct;
            let mut out = valued;
            out.advantage_ct = valued.load_ct - cost_ct;
            let other = components_ct - (valued.load_ct - cost_ct);
            Some((out, eta_d, eta_ch_raw.map(|v| number(Some(v))), other))
        }
        _ => None,
    };
    let v = ac.map_or(flows, |a| a.0);
    let out = v.discharge_house_kwh + v.discharge_grid_kwh;
    let r = |x: f64| jn(round2(x));
    let system = match storage {
        Some(s) => finalize_storage_system(su, s, v.stored_ct),
        None => Value::Null,
    };
    json!({
        "exportValueBasis": "spot",
        "valuation": if ac.is_some() { "ac" } else { "flows" },
        "slots": jn(su.slots),
        "skippedNoPriceSlots": jn(su.skipped_no_price_slots),
        "skippedNoFlowSlots": jn(su.skipped_no_flow_slots),
        "loadKwh": r(v.load_kwh),
        "loadCostAtPriceEur": r(v.load_ct / 100.0),
        "loadAvgCtKwh": ratio(v.load_ct, v.load_kwh),
        "gridImportKwh": r(su.grid_kwh),
        "gridCostEur": r(su.grid_ct / 100.0),
        "pvDirectKwh": r(su.pv_direct_kwh),
        "pvDirectGainEur": r(su.pv_direct_gain_ct / 100.0),
        "pvDirectGainCtKwh": ratio(su.pv_direct_gain_ct, su.pv_direct_kwh),
        "battery": {
            "chargedPvKwh": r(su.charge_pv_kwh),
            "chargedGridKwh": r(v.charge_grid_kwh),
            "dischargedHouseKwh": r(v.discharge_house_kwh),
            "dischargedGridKwh": r(v.discharge_grid_kwh),
            "chargeCostEur": r(v.charge_cost_ct / 100.0),
            "dischargeValueEur": r(v.discharge_value_ct / 100.0),
            "inCtKwh": if out > 0.0 { r(v.charge_cost_ct / out) } else { Value::Null },
            "outCtKwh": ratio(v.discharge_value_ct, out),
            "etaPct": if discharge > 0.0 && net_charge > 0.0 { r((discharge / net_charge) * 100.0) } else { Value::Null },
            "storedDeltaKwh": delta.map_or(Value::Null, r),
            "storedValueCtKwh": v.stored_ct.map_or(Value::Null, r),
            "socCorrectionEur": r(v.soc_correction_ct / 100.0),
            "resultEur": r(v.battery_result_ct / 100.0),
            "acBasis": ac.map_or(Value::Null, |(_, d, ch, _)| json!({
                "dischargeEtaPct": r(d * 100.0),
                "chargerEtaPct": ch.map_or(Value::Null, |c| r(c * 100.0)),
            })),
            "system": system,
        },
        "exportKwh": r(su.export_kwh),
        "exportValueEur": r(su.export_ct / 100.0),
        "advantageEur": r(v.advantage_ct / 100.0),
        "otherConversionCostEur": ac.map_or(Value::Null, |a| r(a.3 / 100.0)),
        "peffCtKwh": ratio(v.load_ct - v.advantage_ct, v.load_kwh),
        "peffWithoutOpportunityCtKwh": ratio(su.grid_ct, v.load_kwh),
        "flowsValuation": {
            "loadKwh": r(flows.load_kwh),
            "advantageEur": r(flows.advantage_ct / 100.0),
            "batteryResultEur": r(flows.battery_result_ct / 100.0),
            "peffCtKwh": ratio(flows.load_ct - flows.advantage_ct, flows.load_kwh),
            "peffWithoutOpportunityCtKwh": ratio(su.grid_ct, flows.load_kwh),
        },
    })
}

fn or_null(v: Option<&Value>) -> Value {
    nullish_or(v)
}

/// `finalizeStorageSystem(selfUse, storage, { storedCt })`.
fn finalize_storage_system(su: &SelfUse, storage: &Value, stored_ct: Option<f64>) -> Value {
    let empty = Map::new();
    let cap = storage.get("capability").and_then(Value::as_object).unwrap_or(&empty);
    let mut base = Map::new();
    base.insert("measurable".into(), Value::Bool(truthy(cap.get("measurable"))));
    base.insert("verified".into(), Value::Bool(truthy(cap.get("verified"))));
    base.insert("label".into(), or_null(cap.get("label")));
    base.insert("note".into(), or_null(cap.get("note")));
    base.insert("reason".into(), or_null(cap.get("reason")));
    base.insert("status".into(), Value::Null);
    base.insert("basis".into(), Value::Null);
    let with = |mut b: Map<String, Value>, kv: Vec<(&str, Value)>| {
        for (k, v) in kv {
            b.insert(k.into(), v);
        }
        Value::Object(b)
    };
    if !truthy(cap.get("measurable")) {
        return with(base, vec![("status", json!("not_measurable"))]);
    }
    if truthy(storage.get("secondBattery")) {
        return with(
            base,
            vec![
                ("measurable", Value::Bool(false)),
                ("status", json!("not_measurable")),
                ("reason", json!("nicht messbar mit Akku der zweiten GX-Anlage: deren Wechselrichter misst DVhub nicht")),
            ],
        );
    }
    let t = match storage.get("totals") {
        Some(t) if truthy(Some(t)) => t,
        _ => {
            return with(
                base,
                vec![("status", json!("insufficient_data")), ("reason", json!("noch keine Messwerte (Tagesjob läuft stündlich)"))],
            );
        }
    };
    let basis = json!({ "days": or_null(t.get("days")), "firstDay": or_null(t.get("firstDay")), "lastDay": or_null(t.get("lastDay")), "hours": or_null(t.get("hours")) });
    if t.get("status").and_then(Value::as_str) != Some("ok") {
        return with(base, vec![("status", or_null(t.get("status"))), ("reason", or_null(t.get("reason"))), ("basis", basis)]);
    }
    let raw = t.get("raw").cloned().unwrap_or(Value::Null);
    let rn = |k: &str| number(raw.get(k));
    let dc_loss = rn("chargeAllKwh") - rn("storedDeltaKwh") - rn("dischargeAllKwh");
    let charge_loss = rn("inputKwh") - rn("chargeKwh");
    let discharge_loss = rn("dischargeKwh") - rn("acOutKwh");
    let charge_ct = if su.charge_grid_kwh > 0.0 {
        Some(su.charge_grid_ct / su.charge_grid_kwh)
    } else if su.pv_kwh > 0.0 {
        Some(su.pv_ct / su.pv_kwh)
    } else {
        None
    };
    let eur = |kwh: f64, ct: Option<f64>| ct.map(|c| (kwh * c) / 100.0);
    let r = |x: f64| jn(round2(x));
    let dc_eur = eur(dc_loss, stored_ct);
    let charge_eur = eur(charge_loss, charge_ct);
    let discharge_eur = eur(discharge_loss, stored_ct);
    let tn = |k: &str| number(t.get(k));
    let charger = t.get("chargerEta").filter(|v| !v.is_null());
    with(
        base,
        vec![
            ("status", json!("ok")),
            ("basis", basis),
            ("dcEtaPct", r(tn("dcEta") * 100.0)),
            ("chargeEtaPct", r(tn("chargeEta") * 100.0)),
            ("dischargeEtaPct", r(tn("dischargeEta") * 100.0)),
            ("chargerEtaPct", charger.map_or(Value::Null, |c| r(number(Some(c)) * 100.0))),
            ("systemEtaPct", r(tn("chargeEta") * tn("dcEta") * tn("dischargeEta") * 100.0)),
            (
                "energy",
                json!({
                    "inputKwh": r(rn("inputKwh")), "chargedKwh": r(rn("chargeAllKwh")), "dischargedKwh": r(rn("dischargeAllKwh")),
                    "acOutKwh": r(rn("acOutKwh")), "storedDeltaKwh": r(rn("storedDeltaKwh")),
                }),
            ),
            (
                "losses",
                json!({
                    "dcKwh": r(dc_loss), "dcEur": dc_eur.map_or(Value::Null, r),
                    "chargeKwh": r(charge_loss), "chargeEur": charge_eur.map_or(Value::Null, r),
                    "dischargeKwh": r(discharge_loss), "dischargeEur": discharge_eur.map_or(Value::Null, r),
                    "totalKwh": r(dc_loss + charge_loss + discharge_loss),
                    "totalEur": match (dc_eur, charge_eur, discharge_eur) { (Some(a), Some(b), Some(c)) => r(a + b + c), _ => Value::Null },
                    "complete": t.get("socComplete") != Some(&Value::Bool(false)),
                    "dcCoveragePct": or_null(t.get("socCoveragePct")),
                }),
            ),
            (
                "prices",
                json!({
                    "storedCtKwh": stored_ct.map_or(Value::Null, r),
                    "chargeCtKwh": charge_ct.map_or(Value::Null, r),
                    "chargeBasis": if su.charge_grid_kwh > 0.0 { "grid" } else { "pv" },
                }),
            ),
            ("converterLossKwh", t.get("converterLossKwh").cloned().unwrap_or(Value::Null)),
        ],
    )
}

// ── Streudiagramm ─────────────────────────────────────────────────────────

/// `buildScatterBins(binList)`.
pub fn build_scatter_bins(bins: &[BinItem]) -> Value {
    Value::Array(
        bins.iter()
            .filter(|b| b.n > 0.0)
            .map(|b| {
                json!({
                    "spotFromCt": if b.idx == SCATTER_BIN_MIN_CT { Value::Null } else { jn(b.idx as f64) },
                    "spotToCt": if b.idx == SCATTER_BIN_MAX_CT { Value::Null } else { jn((b.idx + 1) as f64) },
                    "n": jn(b.n),
                    "estimatedN": jn(b.estimated_n),
                    "importKwh": jn(round2(b.kwh)),
                    "avgSpotCt": jn(round2(b.sum_s / b.n)),
                    "avgCt": jn(round2(b.sum_p / b.n)),
                    "minCt": jn(round2(b.min_p.unwrap_or(0.0))),
                    "maxCt": jn(round2(b.max_p.unwrap_or(0.0))),
                })
            })
            .collect(),
    )
}

/// `buildScatterPoints(slots, { excludeEstimated })` → `{points, thinned}`.
pub fn build_scatter_points<'a>(slots: impl IntoIterator<Item = &'a Map<String, Value>>, exclude: bool) -> Value {
    let mut points: Vec<Value> = Vec::new();
    for slot in slots {
        if !truthy(slot.get("tariffVariable")) || !truthy(slot.get("tariffPriced")) {
            continue;
        }
        // Wie Formel und Bins: ein Zeitzonen-Tarif hängt nicht am Spot (A-P14-23).
        if slot.get("tariffKind").and_then(Value::as_str) == Some("tou") {
            continue;
        }
        let Some(s) = finite(slot.get("marketPriceCtKwh")) else { continue };
        let estimated = slot.get("priceSource").and_then(Value::as_str) == Some("estimate");
        if exclude && estimated {
            continue;
        }
        points.push(json!([
            jn(round2(s)),
            jn(round2(number(slot.get("userImportPriceCtKwh")))),
            jn(round_d(kwh_of(slot.get("importKwh")), 3)),
            if estimated { 1 } else { 0 }
        ]));
    }
    if points.len() <= SCATTER_MAX_POINTS {
        return json!({ "points": points, "thinned": false });
    }
    let step = points.len() as f64 / SCATTER_MAX_POINTS as f64;
    let thinned: Vec<Value> = (0..SCATTER_MAX_POINTS).map(|i| points[(i as f64 * step).floor() as usize].clone()).collect();
    json!({ "points": thinned, "thinned": true })
}
