//! Nutzer-Bezugspreise: Festpreis, dynamischer Tarif, Anbieterpreis, §14a Modul 3, Zeiträume mit „gilt ab“.
//!
//! Zwei Node-Vorlagen @84694cce:
//! * `user-energy-pricing.js` – Preis je Slot ohne Zeiträume (Preisvergleich `/api/status`), Kosten, Margen.
//! * `config-model.js` Z. 7256–7597 – Preis je Slot **mit** Zeiträumen und „gilt ab“ (Historie, EOS, Live-Kosten),
//!   Vergleichs-Festpreis, Grundgebühr, Tarif-Beschreibung (Besitz `dvhub-prices` laut Plan: Nutzerpreise mit `validFrom`).
//!
//! Gerechnet wird auf dem JSON der Einstellungen (`userEnergyPricing`) mit JS-Umwandlungen, damit Altbestände und
//! Teilangaben genauso wirken wie in Node.

use crate::js::{self, jnum, jopt, round_ct_kwh, truthy};
use crate::price_store::ProviderStore;
use crate::provider_pricing::{num_or0, provider_import_price_ct_kwh, round_ct};
use crate::time_bands::{TimeBand, find_band, parse_time_bands};
use crate::tz;
use serde_json::{Map, Value, json};

/// `BERLIN_TIME_ZONE`.
pub const BERLIN: &str = tz::BERLIN;

/// Ein §14a-Modul-3-Fenster.
#[derive(Debug, Clone, PartialEq)]
pub struct Module3Window {
    pub id: String,
    pub label: String,
    pub start: i64,
    pub end: i64,
    pub price_ct_kwh: f64,
}

impl Module3Window {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "label": self.label, "start": self.start, "end": self.end, "priceCtKwh": jnum(self.price_ct_kwh) })
    }
    fn matches(&self, minute: i64) -> bool {
        if self.start <= self.end { minute >= self.start && minute < self.end } else { minute >= self.start || minute < self.end }
    }
}

/// `parseHHMM` aus `schedule-runtime.js` (1–2 Ziffern Stunde, ohne Trim).
pub fn parse_hhmm_schedule(v: Option<&Value>) -> Option<i64> {
    let s = v?.as_str()?;
    let (h, m) = s.split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 23 && m <= 59).then_some(h * 60 + m)
}

/// `parseHHMM` aus `config-model.js` (genau 2 Ziffern, mit Trim).
pub fn parse_hhmm_config(v: Option<&Value>) -> Option<i64> {
    let s = v?.as_str()?.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 || !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 23 && m <= 59).then_some(h * 60 + m)
}

fn module3_windows_with(pricing: &Value, parse: fn(Option<&Value>) -> Option<i64>, round: fn(f64) -> f64) -> Vec<Module3Window> {
    if !truthy(pricing.get("usesParagraph14aModule3")) {
        return Vec::new();
    }
    let Some(map) = pricing.get("module3Windows").filter(|w| truthy(Some(w))) else { return Vec::new() };
    let entries: Vec<(String, &Value)> = match map {
        Value::Object(m) => js_object_entries(m),
        Value::Array(a) => a.iter().enumerate().map(|(i, v)| (i.to_string(), v)).collect(),
        Value::String(s) => s.chars().enumerate().map(|(i, _)| (i.to_string(), &Value::Null)).collect(),
        _ => Vec::new(),
    };
    entries
        .into_iter()
        .filter_map(|(id, w)| {
            let start = parse(w.get("start"));
            let end = parse(w.get("end"));
            let price = js::number(w.get("priceCtKwh"));
            if !js::is_true(w.get("enabled")) || !price.is_finite() {
                return None;
            }
            let (start, end) = (start?, end?);
            let label = if truthy(w.get("label")) { js::to_js_string(w.get("label")) } else { id.clone() };
            Some(Module3Window { id, label, start, end, price_ct_kwh: round(price) })
        })
        .collect()
}

/// `Object.entries` in JS-Reihenfolge: ganzzahlige Schlüssel (Array-Indizes) aufsteigend zuerst, dann der Rest in
/// Einfügereihenfolge.
pub fn js_object_entries(m: &Map<String, Value>) -> Vec<(String, &Value)> {
    let is_index = |k: &str| {
        !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_digit())
            && (k == "0" || !k.starts_with('0'))
            && k.parse::<u32>().is_ok_and(|n| n < u32::MAX)
    };
    let mut idx: Vec<(String, &Value)> = m.iter().filter(|(k, _)| is_index(k)).map(|(k, v)| (k.clone(), v)).collect();
    idx.sort_by_key(|(k, _)| k.parse::<u32>().unwrap_or(0));
    idx.extend(m.iter().filter(|(k, _)| !is_index(k)).map(|(k, v)| (k.clone(), v)));
    idx
}

/// `configuredModule3Windows` aus `user-energy-pricing.js`.
pub fn configured_module3_windows(pricing: &Value) -> Vec<Module3Window> {
    module3_windows_with(pricing, parse_hhmm_schedule, round_ct_kwh)
}

/// `configuredModule3Windows` aus `config-model.js` (strengeres Uhrzeit-Format).
pub fn configured_module3_windows_cfg(pricing: &Value) -> Vec<Module3Window> {
    module3_windows_with(pricing, parse_hhmm_config, round_ct)
}

fn components_of(pricing: &Value) -> Option<&Value> {
    pricing.get("dynamicComponents").filter(|c| truthy(Some(c)))
}

fn c_num(components: Option<&Value>, k: &str) -> f64 {
    num_or0(components.and_then(|c| c.get(k)))
}

use dvhub_types::js::nan_to_zero as or0;

/// Prozentualer Aufschlag auf den Börsenpreis (`energyMarkupPct`, 0–100, fehlt = 0; Rust-eigen). Vom Betrag, wie bei LUOX
/// (`luox_end_customer_gross_ct_kwh`): ein negativer Börsenpreis wird dadurch nicht noch negativer.
fn market_markup_ct(market_ct: f64, components: Option<&Value>) -> f64 {
    let pct = c_num(components, "energyMarkupPct");
    if pct > 0.0 && pct <= 100.0 { pct / 100.0 * or0(market_ct).abs() } else { 0.0 }
}

/// `computeDynamicGrossImportCtKwh` (`round`: `roundCtKwh` der jeweiligen Node-Datei – server-utils rundet über
/// `toFixed(2)`, config-model über `Math.round((v + EPSILON) · 100) / 100`; beide weichen bei x,xx5 voneinander ab).
pub fn dynamic_gross_import(market_ct: f64, components: Option<&Value>, round: fn(f64) -> f64) -> f64 {
    let base = or0(market_ct)
        + market_markup_ct(market_ct, components)
        + c_num(components, "energyMarkupCtKwh")
        + c_num(components, "gridChargesCtKwh")
        + c_num(components, "leviesAndFeesCtKwh");
    round(base * (1.0 + c_num(components, "vatPct") / 100.0))
}

/// `computeDynamicGrossImportWithModule3CtKwh`: Fensterpreis (brutto) ersetzt das Netzentgelt.
pub fn dynamic_gross_import_module3(market_ct: f64, components: Option<&Value>, window_gross: f64, round: fn(f64) -> f64) -> f64 {
    let base = or0(market_ct)
        + market_markup_ct(market_ct, components)
        + c_num(components, "energyMarkupCtKwh")
        + c_num(components, "leviesAndFeesCtKwh");
    round(base * (1.0 + c_num(components, "vatPct") / 100.0) + or0(window_gross))
}

/// Nur ein ausdrücklich gelieferter Nullpreis ist kostenlos.
fn row_ct(row: &Value) -> Option<f64> {
    row.get("ct_kwh").and_then(js::price_number)
}

/// `effectiveBatteryCostCtKwh(costs)`.
pub fn effective_battery_cost_ct_kwh(costs: Option<&Value>) -> Option<f64> {
    let pv = js::number(costs.and_then(|c| c.get("pvCtKwh")));
    let base = js::number(costs.and_then(|c| c.get("batteryBaseCtKwh")));
    if !base.is_finite() && !pv.is_finite() {
        return None;
    }
    let markup = num_or0(costs.and_then(|c| c.get("batteryLossMarkupPct")));
    let combined = (if pv.is_finite() { pv } else { 0.0 }) + if base.is_finite() { base } else { 0.0 };
    Some(round_ct_kwh(combined * (1.0 + markup / 100.0)))
}

/// `mixedCostCtKwh(costs)`.
pub fn mixed_cost_ct_kwh(costs: Option<&Value>) -> Option<f64> {
    let pv = js::number(costs.and_then(|c| c.get("pvCtKwh")));
    let battery = effective_battery_cost_ct_kwh(costs);
    match (pv.is_finite(), battery) {
        (true, Some(b)) if b.is_finite() => Some(round_ct_kwh((pv + b) / 2.0)),
        (true, _) => Some(round_ct_kwh(pv)),
        (false, Some(b)) if b.is_finite() => Some(round_ct_kwh(b)),
        _ => None,
    }
}

/// `resolveImportPriceCtKwhForSlot(row, pricing, timezone)` (ohne Zeiträume).
pub fn resolve_import_price_ct_kwh_for_slot(store: &ProviderStore, row: Option<&Value>, pricing: &Value, time_zone: &str) -> Option<f64> {
    let row = row.filter(|r| truthy(Some(r)))?;
    // localMinutesOfDay(new Date(row.ts)): ungültig → null, im Vergleich wie 0
    let minute = js::ts_of(row.get("ts")).map_or(0, |ms| tz::local_minute_of_day(ms, time_zone));
    let window = configured_module3_windows(pricing).into_iter().find(|w| w.matches(minute));
    let mode = pricing.get("mode").and_then(Value::as_str);
    if mode == Some("fixed") {
        if let Some(w) = window {
            return Some(w.price_ct_kwh);
        }
        // Zeitvariabler Festpreis (Rust-eigen, A-P14-22): erstes passendes Band vor dem Grundpreis.
        if let Some(ms) = js::ts_of(row.get("ts"))
            && let Some(b) = find_band(&parse_time_bands(pricing.get("timeBands")), ms, minute, time_zone)
        {
            return Some(round_ct_kwh(b.price_ct_kwh));
        }
        let fixed = js::number(pricing.get("fixedGrossImportCtKwh"));
        return fixed.is_finite().then(|| round_ct_kwh(fixed));
    }
    if mode == Some("provider") {
        return provider_import_price_ct_kwh(store, Some(row), pricing, window.map(|w| w.price_ct_kwh));
    }
    let components = components_of(pricing);
    let market = row_ct(row)?;
    Some(match window {
        Some(w) => dynamic_gross_import_module3(market, components, w.price_ct_kwh, round_ct_kwh),
        None => dynamic_gross_import(market, components, round_ct_kwh),
    })
}

/// `slotComparison(row, pricing, timezone)`.
pub fn slot_comparison(store: &ProviderStore, row: Option<&Value>, pricing: &Value, time_zone: &str) -> Value {
    let Some(row) = row.filter(|r| truthy(Some(r))) else { return Value::Null };
    let import = resolve_import_price_ct_kwh_for_slot(store, Some(row), pricing, time_zone);
    let costs = pricing.get("costs").filter(|c| truthy(Some(c)));
    let pv = js::number(costs.and_then(|c| c.get("pvCtKwh")));
    let battery = effective_battery_cost_ct_kwh(costs).filter(|b| b.is_finite());
    let mixed = mixed_cost_ct_kwh(costs).filter(|b| b.is_finite());
    let export = row_ct(row).map(round_ct_kwh);
    let pv = pv.is_finite().then_some(pv);
    let margin = |c: Option<f64>| export.zip(c).map(|(price, c)| round_ct_kwh(price - c));
    let mut best: Option<(&str, f64)> = None;
    for (src, m) in [("pv", margin(pv)), ("battery", margin(battery)), ("mixed", margin(mixed))] {
        if let Some(m) = m
            && best.is_none_or(|b| m > b.1)
        {
            best = Some((src, m));
        }
    }
    json!({
        "ts": row.get("ts").cloned().unwrap_or(Value::Null),
        "exportPriceCtKwh": jopt(export),
        "importPriceCtKwh": jopt(import),
        "spreadToImportCtKwh": jopt(margin(import.filter(|i| i.is_finite()))),
        "pvMarginCtKwh": jopt(margin(pv)),
        "batteryMarginCtKwh": jopt(margin(battery)),
        "mixedMarginCtKwh": jopt(margin(mixed)),
        "bestSource": best.map_or(Value::Null, |b| Value::from(b.0)),
        "bestMarginCtKwh": jopt(best.map(|b| b.1)),
    })
}

// --- config-model.js: Zeiträume und „gilt ab“ ----------------------------------------------------------------------

/// `isIsoDateOnly`.
pub fn is_iso_date_only(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str)
        .is_some_and(|s| s.len() == 10 && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() }))
}

/// `buildEffectiveUserEnergyPricing(pricing)`.
pub fn build_effective(pricing: &Value) -> Value {
    let clone_or_empty = |k: &str| pricing.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or_else(js::empty_obj);
    let mode = pricing.get("mode").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| Value::from("fixed"));
    let basis = if crate::provider_pricing::is_net_energy(pricing) { "net_energy" } else { "gross_total" };
    let mut out = json!({
        "mode": mode,
        "provider": { "priceBasis": basis },
        "fixedGrossImportCtKwh": pricing.get("fixedGrossImportCtKwh").cloned().unwrap_or(Value::Null),
        "dynamicComponents": clone_or_empty("dynamicComponents"),
        "usesParagraph14aModule3": js::is_true(pricing.get("usesParagraph14aModule3")),
        "module3Windows": clone_or_empty("module3Windows"),
        "costs": clone_or_empty("costs"),
    });
    // Zeitvariable Bänder (A-P14-22) nur, wenn der Standard-Tarif sie hat: ohne sie bleibt die Ausgabe wie in Node.
    if let (Some(bands), Value::Object(m)) = (pricing.get("timeBands"), &mut out) {
        m.insert("timeBands".into(), bands.clone());
    }
    out
}

/// `deepMerge(base, override)` aus `config-model.js`.
pub fn deep_merge(base: &Value, over: &Value) -> Value {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            let mut out = b.clone();
            for (k, v) in o {
                let merged = match (out.get(k), v) {
                    (_, Value::Array(_)) => v.clone(),
                    (Some(cur @ Value::Object(_)), Value::Object(_)) => deep_merge(cur, v),
                    _ => v.clone(),
                };
                out.insert(k.clone(), merged);
            }
            Value::Object(out)
        }
        (Value::Object(_), _) => base.clone(),
        _ => over.clone(),
    }
}

/// Zeitraum über den Standard-Tarif gelegt. Ein dynamischer Zeitraum ohne `energyMarkupPct` erbt den Prozentsatz des
/// Standard-Tarifs nicht: fehlt = 0, sonst änderte ein neuer Standard-Wert rückwirkend alte Zeiträume.
fn merge_period(pricing: &Value, period: &Value) -> Value {
    let mut out = deep_merge(&build_effective(pricing), period);
    if period.get("mode").and_then(Value::as_str) == Some("dynamic")
        && period.get("dynamicComponents").and_then(|d| d.get("energyMarkupPct")).is_none()
        && let Some(Value::Object(dc)) = out.get_mut("dynamicComponents")
    {
        dc.shift_remove("energyMarkupPct");
    }
    out
}

fn base_tariff_starts_after(pricing: &Value, local_date: Option<&str>) -> bool {
    let mode = pricing.get("mode").and_then(Value::as_str);
    if mode != Some("dynamic") && mode != Some("provider") {
        return false;
    }
    let from = pricing.get("validFrom");
    match (is_iso_date_only(from), local_date, from.and_then(Value::as_str)) {
        (true, Some(d), Some(f)) => !d.is_empty() && d < f,
        _ => false,
    }
}

fn before_valid_from_pricing(pricing: &Value) -> Value {
    let mut v = build_effective(pricing);
    if let Value::Object(m) = &mut v {
        m.insert("mode".into(), Value::from("fixed"));
        m.insert("usesParagraph14aModule3".into(), Value::Bool(false));
        m.insert("module3Windows".into(), js::empty_obj());
        m.shift_remove("timeBands");
    }
    v
}

fn periods(pricing: &Value) -> &[Value] {
    pricing.get("periods").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `a <= b` in JS, wenn `b` eine Zeichenkette ist: nur Zeichenketten vergleichen sich (sonst NaN → false).
fn str_le(a: Option<&Value>, b: &str) -> bool {
    a.and_then(Value::as_str).is_some_and(|a| a <= b)
}
fn str_ge(a: Option<&Value>, b: &str) -> bool {
    a.and_then(Value::as_str).is_some_and(|a| a >= b)
}

fn matching_period<'a>(pricing: &'a Value, local_date: &str) -> Option<(usize, &'a Value)> {
    periods(pricing).iter().enumerate().find(|(_, p)| str_le(p.get("startDate"), local_date) && str_ge(p.get("endDate"), local_date))
}

/// `formatLocalDate(ts, timeZone)` für einen JS-Zeitwert.
pub fn local_date_of_value(ts: Option<&Value>, time_zone: &str) -> Option<String> {
    js::ts_of(ts).map(|ms| tz::local_date(ms, time_zone))
}

/// `resolveActiveUserEnergyPricingForTimestamp(ts, pricing, {timeZone})`: Zeitraum (zusammengeführt) oder der
/// Festpreis vor „gilt ab“; sonst `None` (= Standard-Tarif).
pub fn resolve_active_for_timestamp(ts: Option<&Value>, pricing: &Value, time_zone: &str) -> Option<Value> {
    let local = local_date_of_value(ts, time_zone)?;
    match matching_period(pricing, &local) {
        None => base_tariff_starts_after(pricing, Some(&local)).then(|| before_valid_from_pricing(pricing)),
        Some((_, p)) => Some(merge_period(pricing, p)),
    }
}

/// `resolveBaseTariffValidFrom(pricing, {today, firstProviderPriceDate})` → `{date, source}`.
pub fn resolve_base_tariff_valid_from(pricing: &Value, today: Option<&Value>, first_provider_price_date: Option<&Value>) -> Value {
    let mode = pricing.get("mode").and_then(Value::as_str);
    if mode != Some("dynamic") && mode != Some("provider") {
        return json!({ "date": null, "source": null });
    }
    if is_iso_date_only(pricing.get("validFrom")) {
        return json!({ "date": pricing.get("validFrom"), "source": "configured" });
    }
    let mut best: Option<(String, &str)> = None;
    for p in periods(pricing) {
        if p.get("mode").and_then(Value::as_str) != Some("fixed") || !is_iso_date_only(p.get("endDate")) {
            continue;
        }
        let end = p.get("endDate").and_then(Value::as_str).unwrap_or_default();
        if truthy(today) {
            // !(endDate < today)
            let lt = match today {
                Some(Value::String(t)) => end < t.as_str(),
                other => js::string_to_number(end) < js::number(other),
            };
            if !lt {
                continue;
            }
        }
        let Some(next) = tz::add_days(end, 1) else { continue };
        if best.as_ref().is_none_or(|b| next > b.0) {
            best = Some((next, "fixed_period"));
        }
    }
    if mode == Some("provider")
        && is_iso_date_only(first_provider_price_date)
        && let Some(f) = first_provider_price_date.and_then(Value::as_str)
        && best.as_ref().is_none_or(|b| f > b.0.as_str())
    {
        best = Some((f.to_string(), "provider_data"));
    }
    match best {
        Some((d, s)) => json!({ "date": d, "source": s }),
        None => json!({ "date": null, "source": "none" }),
    }
}

fn finite_fee_or_null(v: Option<&Value>) -> Option<f64> {
    if js::nullish_or_empty(v) {
        return None;
    }
    let n = js::number(v);
    (n.is_finite() && n >= 0.0).then_some(n)
}

fn finite_ct_or_null(v: Option<&Value>) -> Option<f64> {
    if js::nullish_or_empty(v) {
        return None;
    }
    let n = js::number(v);
    n.is_finite().then_some(n)
}

/// Tarif eines Ortstages (Node `cachedTariffContextForTimestamp`).
#[derive(Debug, Clone, PartialEq)]
pub struct TariffContext {
    pub effective: Value,
    pub tariff_key: String,
    pub tariff_label: String,
    pub base_fee_eur_month: Option<f64>,
    pub before_valid_from: bool,
    /// Modul-3-Fenster des wirksamen Tarifs (config-model-Format).
    pub windows: Vec<Module3Window>,
    /// Zeitvariable Bänder (`timeBands`, A-P14-22); nur im Modus `fixed`, sonst leer.
    pub bands: Vec<TimeBand>,
}

impl TariffContext {
    fn new(effective: Value, key: String, label: String, fee: Option<f64>, before: bool) -> Self {
        let windows = configured_module3_windows_cfg(&effective);
        let bands = if effective.get("mode").and_then(Value::as_str) == Some("fixed") {
            parse_time_bands(effective.get("timeBands"))
        } else {
            Vec::new()
        };
        Self { effective, tariff_key: key, tariff_label: label, base_fee_eur_month: fee, before_valid_from: before, windows, bands }
    }

    fn is_fixed(&self) -> bool {
        self.effective.get("mode").and_then(Value::as_str) == Some("fixed")
    }

    /// Festpreis im Modus `fixed`: Modul-3-Fenster, sonst erstes Band, sonst Grundpreis (`None` = kein Preis).
    fn fixed_price(&self, ms: Option<i64>, minute: Option<i64>, time_zone: &str) -> Option<f64> {
        if let Some(w) = minute.and_then(|m| self.windows.iter().find(|w| w.matches(m))) {
            return Some(w.price_ct_kwh);
        }
        if let Some(b) = self.band(ms, minute, time_zone) {
            return Some(round_ct(b.price_ct_kwh));
        }
        let f = self.effective.get("fixedGrossImportCtKwh");
        if js::nullish_or_empty(f) {
            return None;
        }
        let fixed = js::number(f);
        fixed.is_finite().then(|| round_ct(fixed))
    }

    /// Wirksames Band (ein Modul-3-Fenster geht vor).
    fn band(&self, ms: Option<i64>, minute: Option<i64>, time_zone: &str) -> Option<&TimeBand> {
        let (ms, minute) = (ms?, minute?);
        if self.bands.is_empty() || self.windows.iter().any(|w| w.matches(minute)) {
            return None;
        }
        find_band(&self.bands, ms, minute, time_zone)
    }
}

/// Höchstens so weit sucht `describe` den nächsten Preiswechsel.
const NEXT_CHANGE_HORIZON_MS: i64 = 8 * 86_400_000;

/// Vorberechnete Preis-Einstellungen (Node: `SLOT_PRICING_CACHE` je Konfigurationsobjekt). Für Abfragen über viele
/// Slots einmal bauen und wiederverwenden.
#[derive(Debug, Clone)]
pub struct CompiledPricing {
    pricing: Value,
    base: TariffContext,
    before: TariffContext,
    periods: Vec<Option<TariffContext>>,
    /// Irgendein Tarif hat wirksame Bänder: nur dann trägt `describe` die Band-Felder (sonst Ausgabe wie Node).
    any_bands: bool,
}

impl CompiledPricing {
    pub fn new(pricing: &Value) -> Self {
        let pricing = if pricing.is_object() || pricing.is_array() { pricing.clone() } else { js::empty_obj() };
        let base = TariffContext::new(
            build_effective(&pricing),
            "base".into(),
            "Standard-Tarif".into(),
            finite_fee_or_null(pricing.get("baseFeeEurMonth")),
            false,
        );
        let before = TariffContext::new(
            before_valid_from_pricing(&pricing),
            "base:before".into(),
            "Standard-Tarif vor „gilt ab“".into(),
            None,
            true,
        );
        let periods = periods(&pricing)
            .iter()
            .map(|p| {
                if !p.is_object() {
                    // Nur Zeichenketten-Grenzen treffen je ein Datum; ein Nicht-Objekt hat keine.
                    return None;
                }
                let key = format!("period:{}", p.get("id").filter(|v| !v.is_null()).map_or(String::new(), |v| js::to_js_string(Some(v))));
                let label = if truthy(p.get("label")) {
                    js::to_js_string(p.get("label"))
                } else {
                    format!("Zeitraum {}–{}", js::to_js_string(p.get("startDate")), js::to_js_string(p.get("endDate")))
                };
                Some(TariffContext::new(merge_period(&pricing, p), key, label, finite_fee_or_null(p.get("baseFeeEurMonth")), false))
            })
            .collect::<Vec<Option<TariffContext>>>();
        let any_bands = !base.bands.is_empty() || periods.iter().flatten().any(|c| !c.bands.is_empty());
        Self { pricing, base, before, periods, any_bands }
    }

    /// Hat irgendein Tarif wirksame zeitvariable Bänder?
    pub fn has_time_bands(&self) -> bool {
        self.any_bands
    }

    /// Wirksames Band zum Zeitpunkt `ms` (nur Modus `fixed`; ein Modul-3-Fenster geht vor).
    pub fn band_at(&self, ms: i64, time_zone: &str) -> Option<&TimeBand> {
        let ctx = self.context_at_ms(Some(ms), time_zone);
        ctx.band(Some(ms), Some(tz::local_minute_of_day(ms, time_zone)), time_zone)
    }

    /// Festpreis zum Zeitpunkt; `None` = kein Festpreis-Tarif oder kein Preis.
    fn fixed_price_at(&self, ms: i64, time_zone: &str) -> Option<f64> {
        let ctx = self.context_at_ms(Some(ms), time_zone);
        if !ctx.is_fixed() {
            return None;
        }
        ctx.fixed_price(Some(ms), Some(tz::local_minute_of_day(ms, time_zone)), time_zone)
    }

    /// Nächster Wechsel des Festpreises ab `ms` (Zeitpunkt, neuer Preis) innerhalb von 8 Tagen; nur für Festpreis-Tarife.
    /// Geprüft wird an jeder Band-/Fenstergrenze, jeder Ortsmitternacht (Zeitraum, Tag, Monat) und jeder Zeitumstellung.
    pub fn next_price_change(&self, ms: i64, time_zone: &str) -> Option<(i64, Option<f64>)> {
        self.next_change_with(ms, time_zone, &mut |t| self.fixed_price_at(t, time_zone), &mut |_| Vec::new())
    }

    /// Wie `next_price_change`, mit eigenem Preis je Zeitpunkt und zusätzlichen Grenzminuten (Status-Preisvergleich
    /// nach `user-energy-pricing.js`-Regeln).
    pub fn next_change_with(
        &self,
        ms: i64,
        time_zone: &str,
        price_at: &mut dyn FnMut(i64) -> Option<f64>,
        extra_edges: &mut dyn FnMut(i64) -> Vec<i64>,
    ) -> Option<(i64, Option<f64>)> {
        if !self.context_at_ms(Some(ms), time_zone).is_fixed() {
            return None;
        }
        let current = price_at(ms);
        let limit = ms + NEXT_CHANGE_HORIZON_MS;
        let mut t = ms;
        loop {
            let ctx = self.context_at_ms(Some(t), time_zone);
            let minute = tz::local_minute_of_day(t, time_zone);
            let mut delta = 1440 - minute;
            let edges = ctx
                .bands
                .iter()
                .flat_map(|b| [b.start, b.end])
                .chain(ctx.windows.iter().flat_map(|w| [w.start, w.end]))
                .chain(extra_edges(t));
            for e in edges {
                let d = (e - minute).rem_euclid(1440);
                if d > 0 && d < delta {
                    delta = d;
                }
            }
            let base = t - t.rem_euclid(60_000);
            let mut next = base + delta * 60_000;
            let offset = tz::offset_ms(t, time_zone);
            if tz::offset_ms(next, time_zone) != offset {
                // Zeitumstellung dazwischen: auf die erste Minute mit neuem Versatz.
                let (mut lo, mut hi) = (base / 60_000, next / 60_000);
                while hi - lo > 1 {
                    let mid = lo + (hi - lo) / 2;
                    if tz::offset_ms(mid * 60_000, time_zone) == offset { lo = mid } else { hi = mid }
                }
                next = hi * 60_000;
            }
            if next > limit {
                return None;
            }
            let price = price_at(next);
            if price != current {
                return Some((next, price));
            }
            t = next;
        }
    }

    /// Die rohen Einstellungen.
    pub fn pricing(&self) -> &Value {
        &self.pricing
    }

    /// Tarif-Kontext eines Zeitpunkts (ms).
    pub fn context_at_ms(&self, ms: Option<i64>, time_zone: &str) -> &TariffContext {
        let local = ms.map(|ms| tz::local_date(ms, time_zone));
        let m = local.as_deref().and_then(|d| matching_period(&self.pricing, d));
        match m {
            Some((i, _)) => self.periods.get(i).and_then(Option::as_ref).unwrap_or(&self.base),
            None if base_tariff_starts_after(&self.pricing, local.as_deref()) => &self.before,
            None => &self.base,
        }
    }

    /// `resolveUserImportTariffModeForTimestamp`.
    pub fn tariff_mode_at(&self, ms: Option<i64>, time_zone: &str) -> &'static str {
        match self.context_at_ms(ms, time_zone).effective.get("mode").and_then(Value::as_str) {
            Some("dynamic") => "dynamic",
            Some("provider") => "provider",
            _ => "fixed",
        }
    }

    /// `describeUserImportTariffForSlot`.
    pub fn describe(&self, ms: Option<i64>, time_zone: &str) -> Value {
        self.describe_with(ms, time_zone, true)
    }

    /// Wie `describe`, mit Bändern aber ohne den Blick nach vorn (`nextChangeAt`, `nextPriceCtKwh`): für die
    /// Historie je Viertelstunde, die ihn nicht zeigt (bis zu Hunderte Schritte je Slot gespart).
    pub fn describe_brief(&self, ms: Option<i64>, time_zone: &str) -> Value {
        self.describe_with(ms, time_zone, false)
    }

    fn describe_with(&self, ms: Option<i64>, time_zone: &str, lookahead: bool) -> Value {
        let ctx = self.context_at_ms(ms, time_zone);
        let eff = &ctx.effective;
        let mode = match eff.get("mode").and_then(Value::as_str) {
            Some("dynamic") => "dynamic",
            Some("provider") => "provider",
            _ => "fixed",
        };
        let minute = ms.map(|ms| tz::local_minute_of_day(ms, time_zone));
        let window = minute.and_then(|m| ctx.windows.iter().find(|w| w.matches(m)));
        let comps = eff.get("dynamicComponents");
        let vat_raw = comps.and_then(|c| c.get("vatPct"));
        let vat = js::number(vat_raw);
        let vat_pct = if !js::nullish_or_empty(vat_raw) && vat.is_finite() { vat } else { 19.0 };
        let uses_grid = mode == "dynamic" || (mode == "provider" && crate::provider_pricing::is_net_energy(eff));
        let grid = comps.and_then(|c| c.get("gridChargesCtKwh"));
        let delta_vat = num_or0(comps.and_then(|c| c.get("vatPct")));
        let formula = match window {
            Some(w) if !js::nullish_or_empty(grid) && js::number(grid).is_finite() && delta_vat.is_finite() => {
                Some(js::round_plain(w.price_ct_kwh - js::number(grid) * (1.0 + delta_vat / 100.0), 4))
            }
            _ => None,
        };
        let mut out = json!({
            "mode": mode,
            "tariffKey": ctx.tariff_key,
            "tariffLabel": ctx.tariff_label,
            "vatPct": jnum(vat_pct),
            "baseFeeEurMonth": jopt(ctx.base_fee_eur_month),
            "windowId": window.map_or(Value::Null, |w| Value::from(w.id.clone())),
            "windowLabel": window.map_or(Value::Null, |w| Value::from(w.label.clone())),
            "module3Active": window.is_some(),
            "module3DeltaCtKwh": jopt(if uses_grid { formula } else { None }),
            "module3FormulaDeltaCtKwh": jopt(formula),
            "beforeValidFrom": ctx.before_valid_from,
        });
        if self.any_bands
            && let Value::Object(m) = &mut out
        {
            let band = ctx.band(ms, minute, time_zone);
            m.insert("bandId".into(), band.map_or(Value::Null, |b| Value::from(b.id.clone())));
            m.insert("bandLabel".into(), band.map_or(Value::Null, |b| Value::from(b.label.clone())));
            m.insert("tariffKind".into(), Value::from(if ctx.bands.is_empty() { mode } else { "tou" }));
            if lookahead {
                let next = ms.and_then(|ms| self.next_price_change(ms, time_zone));
                m.insert("nextChangeAt".into(), next.map_or(Value::Null, |(t, _)| Value::from(js::iso(t))));
                m.insert("nextPriceCtKwh".into(), jopt(next.and_then(|(_, p)| p)));
            }
        }
        out
    }

    /// `resolveUserImportPriceCtKwhForSlot(row, pricing, {timeZone})`.
    pub fn import_price(&self, store: &ProviderStore, row: Option<&Value>, time_zone: &str) -> Option<f64> {
        let row = row?;
        let ts = row.get("ts");
        if !truthy(ts) {
            return None;
        }
        let ms = js::ts_of(ts);
        let ctx = self.context_at_ms(ms, time_zone);
        let eff = &ctx.effective;
        let minute = ms.map(|ms| tz::local_minute_of_day(ms, time_zone));
        let window = minute.and_then(|m| ctx.windows.iter().find(|w| w.matches(m)));
        match eff.get("mode").and_then(Value::as_str) {
            Some("fixed") => ctx.fixed_price(ms, minute, time_zone),
            Some("provider") => provider_import_price_ct_kwh(store, Some(row), eff, window.map(|w| w.price_ct_kwh)),
            _ => {
                // Ohne Marktpreis kann ein dynamischer Tarif nicht berechnet werden.
                let market = row_ct(row)?;
                let comps = components_of(eff);
                Some(match window {
                    Some(w) => dynamic_gross_import_module3(market, comps, w.price_ct_kwh, round_ct),
                    None => dynamic_gross_import(market, comps, round_ct),
                })
            }
        }
    }
}

/// `resolveUserImportPriceCtKwhForSlot(row, pricing, {timeZone})` (ohne Vorberechnung).
pub fn resolve_user_import_price_ct_kwh_for_slot(
    store: &ProviderStore,
    row: Option<&Value>,
    pricing: &Value,
    time_zone: &str,
) -> Option<f64> {
    CompiledPricing::new(pricing).import_price(store, row, time_zone)
}

/// `describeUserImportTariffForSlot(ts, pricing, {timeZone})`.
pub fn describe_user_import_tariff_for_slot(ts: Option<&Value>, pricing: &Value, time_zone: &str) -> Value {
    CompiledPricing::new(pricing).describe(js::ts_of(ts), time_zone)
}

/// `resolveUserImportTariffModeForTimestamp(ts, pricing, {timeZone})`.
pub fn resolve_user_import_tariff_mode_for_timestamp(ts: Option<&Value>, pricing: &Value, time_zone: &str) -> &'static str {
    CompiledPricing::new(pricing).tariff_mode_at(js::ts_of(ts), time_zone)
}

/// Zeitzonen-Tarif (`timeBands`, A-P14-23) am Ortsdatum: wirksame Einstellungen und, falls ein Zeitraum gilt, dieser.
/// `None` = an diesem Tag gilt kein Festpreis-Tarif mit Bändern.
fn tou_tariff_on<'a>(local: &str, pricing: &'a Value) -> Option<(Value, Option<&'a Value>)> {
    let (eff, period) = match matching_period(pricing, local) {
        Some((_, p)) => (deep_merge(&build_effective(pricing), p), Some(p)),
        // Ein Festpreis-Standard-Tarif hat kein „gilt ab“ (`base_tariff_starts_after` nur dynamisch/Anbieter).
        None => (build_effective(pricing), None),
    };
    (eff.get("mode").and_then(Value::as_str) == Some("fixed") && !parse_time_bands(eff.get("timeBands")).is_empty())
        .then_some((eff, period))
}

/// `resolveComparisonFixedPriceForDate(localDate, pricing)` → `{ctKwh, source, periodId, label}` oder `null`.
///
/// Rust-eigen (A-P14-23): gilt am Tag ein Zeitzonen-Tarif, vergleicht die Historie mit dessen eigenem Standard-Preis
/// (Grundpreis außerhalb der Bänder, „was hätte ein Einheitspreis gekostet“); ein eingestellter Vergleichspreis geht vor.
/// Ohne Standard-Preis gibt es keinen Vergleich. Ohne Bänder wie Node.
pub fn resolve_comparison_fixed_price_for_date(local_date: Option<&Value>, pricing: &Value) -> Value {
    if let Some(c) = finite_ct_or_null(pricing.get("comparisonFixedCtKwh"))
        && c >= 0.0
    {
        return json!({ "ctKwh": jnum(round_ct(c)), "source": "configured", "periodId": null, "label": null });
    }
    if let Some(local) = local_date.and_then(Value::as_str)
        && let Some((eff, period)) = tou_tariff_on(local, pricing)
    {
        let Some(ct) = finite_ct_or_null(eff.get("fixedGrossImportCtKwh")) else { return Value::Null };
        return match period {
            Some(p) => {
                let id = p.get("id").filter(|v| !v.is_null()).map_or(Value::Null, |v| Value::from(js::to_js_string(Some(v))));
                let label = if truthy(p.get("label")) { Value::from(js::to_js_string(p.get("label"))) } else { Value::Null };
                // `startDate` unterscheidet Zeiträume mit gleicher Kennung (Schlüssel der Vergleichsquellen).
                let start = p.get("startDate").filter(|v| !v.is_null()).map_or(Value::Null, |v| Value::from(js::to_js_string(Some(v))));
                json!({ "ctKwh": jnum(round_ct(ct)), "source": "period", "periodId": id, "label": label, "startDate": start })
            }
            None => json!({ "ctKwh": jnum(round_ct(ct)), "source": "base", "periodId": null, "label": null }),
        };
    }
    let local = js::to_js_string(Some(local_date.filter(|v| truthy(Some(v))).unwrap_or(&Value::String(String::new()))));
    let end_of = |p: &Value| js::to_js_string(Some(p.get("endDate").filter(|v| truthy(Some(v))).unwrap_or(&Value::String(String::new()))));
    let mut best: Option<(&Value, f64)> = None;
    for p in periods(pricing) {
        if p.get("mode").and_then(Value::as_str) != Some("fixed") || end_of(p).as_str() >= local.as_str() {
            continue;
        }
        let Some(ct) = finite_ct_or_null(p.get("fixedGrossImportCtKwh")) else { continue };
        // String(period.endDate) > String(best.endDate)
        if best.is_none_or(|(b, _)| js::to_js_string(p.get("endDate")) > js::to_js_string(b.get("endDate"))) {
            best = Some((p, ct));
        }
    }
    if let Some((p, ct)) = best {
        let id = p.get("id").filter(|v| !v.is_null()).map_or(Value::Null, |v| Value::from(js::to_js_string(Some(v))));
        let label = if truthy(p.get("label")) { Value::from(js::to_js_string(p.get("label"))) } else { Value::Null };
        // Abgelaufener Zeitzonen-Zeitraum: dieselbe Kennung wie an seinen eigenen Tagen (`startDate`, A-P14-23).
        if !parse_time_bands(deep_merge(&build_effective(pricing), p).get("timeBands")).is_empty() {
            let start = p.get("startDate").filter(|v| !v.is_null()).map_or(Value::Null, |v| Value::from(js::to_js_string(Some(v))));
            return json!({ "ctKwh": jnum(round_ct(ct)), "source": "period", "periodId": id, "label": label, "startDate": start });
        }
        return json!({ "ctKwh": jnum(round_ct(ct)), "source": "period", "periodId": id, "label": label });
    }
    match finite_ct_or_null(pricing.get("fixedGrossImportCtKwh")) {
        Some(b) => json!({ "ctKwh": jnum(round_ct(b)), "source": "base", "periodId": null, "label": null }),
        None => Value::Null,
    }
}

/// `resolveComparisonBaseFeeForDate(localDate, pricing)` → `{eurMonth, source}` oder `null`.
pub fn resolve_comparison_base_fee_for_date(local_date: Option<&Value>, pricing: &Value) -> Value {
    if let Some(c) = finite_fee_or_null(pricing.get("comparisonFixedBaseFeeEurMonth")) {
        return json!({ "eurMonth": jnum(c), "source": "configured" });
    }
    let cmp = resolve_comparison_fixed_price_for_date(local_date, pricing);
    // Zeitzonen-Tarif (A-P14-23): derselbe Vertrag mit Einheitspreis, also dieselbe Grundgebühr – aus dem Zeitraum des
    // Tages (Kennungen dürfen sich wiederholen) bzw. dem Standard-Tarif.
    if matches!(cmp.get("source").and_then(Value::as_str), Some("base" | "period"))
        && let Some(local) = local_date.and_then(Value::as_str)
        && let Some((_, period)) = tou_tariff_on(local, pricing)
    {
        let (fee, source) = match period {
            Some(p) => (p.get("baseFeeEurMonth"), "period"),
            None => (pricing.get("baseFeeEurMonth"), "base"),
        };
        return match finite_fee_or_null(fee) {
            Some(f) => json!({ "eurMonth": jnum(f), "source": source }),
            None => Value::Null,
        };
    }
    if cmp.get("source").and_then(Value::as_str) != Some("period") {
        return Value::Null;
    }
    let pid = cmp.get("periodId").cloned().unwrap_or(Value::Null);
    // Abgelaufener Zeitzonen-Zeitraum (A-P14-23): Kennungen dürfen sich wiederholen, `startDate` gehört zur Quelle des
    // Vergleichspreises. Ohne Bänder steht kein `startDate` im Ergebnis – dann wie Node nur nach Kennung.
    let start = cmp.get("startDate").and_then(Value::as_str);
    // String(entry?.id) === cmp.periodId (periodId null → nie gleich einer Zeichenkette)
    let period = periods(pricing).iter().find(|e| {
        pid.as_str().is_some_and(|p| js::to_js_string(e.get("id")) == p)
            && start.is_none_or(|s| e.get("startDate").filter(|v| !v.is_null()).is_some_and(|v| js::to_js_string(Some(v)) == s))
    });
    match finite_fee_or_null(period.and_then(|p| p.get("baseFeeEurMonth"))) {
        Some(f) => json!({ "eurMonth": jnum(f), "source": "period" }),
        None => Value::Null,
    }
}

/// Map für JSON-Ausgaben (`{...}`).
pub fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// `userEnergyPricingSummary()` (routes-api.js) für `/api/status` (`userEnergyPricing`): Konfiguration des gültigen
/// Zeitraums plus Vergleich je Day-Ahead-Slot. `current_ts` = `epexNowNext().current.ts`.
pub fn user_energy_pricing_summary(
    store: &ProviderStore,
    cfg: &Value,
    epex_data: Option<&Value>,
    current_ts: Option<&Value>,
    now_ms: i64,
    time_zone: &str,
) -> Value {
    let base = cfg.get("userEnergyPricing").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!({}));
    let mut by_hour: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
    let mut pricing_at = |ts: &Value| -> Value {
        let k = js::ts_of(Some(ts)).map(|ms| js::iso(ms)[..13].to_string()).unwrap_or_default();
        by_hour.entry(k).or_insert_with(|| resolve_active_for_timestamp(Some(ts), &base, time_zone).unwrap_or_else(|| base.clone())).clone()
    };
    let valid = |ts: Option<&Value>| js::ts_of(ts).is_some();
    let slots: Vec<Value> = epex_data
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    let ts = row.get("ts");
                    if valid(ts) {
                        let p = pricing_at(ts.unwrap_or(&Value::Null));
                        slot_comparison(store, Some(row), &p, time_zone)
                    } else {
                        slot_comparison(store, Some(row), &base, time_zone)
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    // Zeitvariable Bänder (A-P14-22): dann gilt „jetzt“ (nicht der Beginn des Marktslots, der bei einer überbrückten
    // Lücke bis 1 h alt sein kann) für Tarif, Zone, Preis und nächsten Wechsel. Ohne Bänder wie Node.
    let mentions_bands = base.get("timeBands").is_some() || periods(&base).iter().any(|p| p.get("timeBands").is_some());
    let banded = mentions_bands.then(|| CompiledPricing::new(&base)).filter(CompiledPricing::has_time_bands);
    let pricing =
        if banded.is_none() && valid(current_ts) { pricing_at(current_ts.unwrap_or(&Value::Null)) } else { pricing_at(&json!(now_ms)) };
    let costs = pricing.get("costs").filter(|c| truthy(Some(c))).cloned().unwrap_or_else(|| json!({}));
    let mut current =
        slots.iter().find(|r| current_ts.is_some_and(|c| r.get("ts") == Some(c) && !r.is_null())).cloned().unwrap_or(Value::Null);
    // Ohne Marktslot (EPEX aus, nicht erreichbar, Lücke über 1 h) bestimmt ein fester Zonen-Tarif Preis, Zone und
    // nächsten Wechsel trotzdem; marktabhängige Werte bleiben leer. Nur Anzeige: Regeltakt und Negativpreisschutz
    // lesen den Status nicht (ohne Preise kein Schutz, A-P14-21).
    if let Some(compiled) = &banded
        && current.is_null()
        && pricing.get("mode").and_then(Value::as_str) == Some("fixed")
        && compiled.describe_brief(Some(now_ms), time_zone).get("tariffKind").and_then(Value::as_str) == Some("tou")
    {
        let ts = Value::from(js::iso(now_ms));
        let import = resolve_import_price_ct_kwh_for_slot(store, Some(&json!({ "ts": ts })), &pricing, time_zone);
        current = json!({
            "ts": ts, "exportPriceCtKwh": null, "importPriceCtKwh": jopt(import), "spreadToImportCtKwh": null,
            "pvMarginCtKwh": null, "batteryMarginCtKwh": null, "mixedMarginCtKwh": null,
            "bestSource": null, "bestMarginCtKwh": null,
        });
    }
    if let (Some(compiled), Value::Object(m)) = (&banded, &mut current) {
        // Ohne Blick nach vorn: den rechnet der Status unten nach seinen eigenen Regeln.
        let desc = compiled.describe_brief(Some(now_ms), time_zone);
        m.insert("tariffKind".into(), desc.get("tariffKind").cloned().unwrap_or(Value::Null));
        // Vergleich zur jetzigen Zeit (Tarif, Kosten, Margen); Marktpreis und Slot-Zeit aus dem (ggf. überbrückten) Slot.
        let row =
            epex_data.and_then(Value::as_array).and_then(|rows| rows.iter().find(|r| current_ts.is_some_and(|c| r.get("ts") == Some(c))));
        if let Some(Value::Object(row)) = row {
            let mut row_now = row.clone();
            row_now.insert("ts".into(), Value::from(js::iso(now_ms)));
            if let Value::Object(cmp) = slot_comparison(store, Some(&Value::Object(row_now)), &pricing, time_zone) {
                for (k, v) in cmp {
                    if k != "ts" {
                        m.insert(k, v);
                    }
                }
            }
        }
        // Nächster Wechsel nach den Regeln dieses Preisvergleichs (Fenster auch „2:00“, Rundung toFixed).
        let effective_at = |t: i64| resolve_active_for_timestamp(Some(&json!(t)), &base, time_zone).unwrap_or_else(|| base.clone());
        let next = compiled.next_change_with(
            now_ms,
            time_zone,
            &mut |t| {
                let p = effective_at(t);
                if p.get("mode").and_then(Value::as_str) != Some("fixed") {
                    return None;
                }
                resolve_import_price_ct_kwh_for_slot(store, Some(&json!({ "ts": js::iso(t) })), &p, time_zone)
            },
            &mut |t| configured_module3_windows(&effective_at(t)).iter().flat_map(|w| [w.start, w.end]).collect(),
        );
        m.insert("nextChangeAt".into(), next.map_or(Value::Null, |(t, _)| Value::from(js::iso(t))));
        m.insert("nextPriceCtKwh".into(), jopt(next.and_then(|(_, p)| p)));
        // Zone nach den Regeln dieses Preisvergleichs (wie `resolve_import_price_ct_kwh_for_slot`): nur im Modus fest,
        // ein Modul-3-Fenster (Format `schedule-runtime.js`, auch „2:00“) geht vor.
        let minute = tz::local_minute_of_day(now_ms, time_zone);
        let band = if pricing.get("mode").and_then(Value::as_str) == Some("fixed")
            && !configured_module3_windows(&pricing).iter().any(|w| w.matches(minute))
        {
            find_band(&parse_time_bands(pricing.get("timeBands")), now_ms, minute, time_zone).cloned()
        } else {
            None
        };
        m.insert("bandId".into(), band.as_ref().map_or(Value::Null, |b| Value::from(b.id.clone())));
        m.insert("bandLabel".into(), band.as_ref().map_or(Value::Null, |b| Value::from(b.label.clone())));
    }
    let mode = pricing.get("mode").and_then(Value::as_str);
    let fixed = js::number(pricing.get("fixedGrossImportCtKwh"));
    let configured = (mode == Some("fixed") && fixed.is_finite()) || mode == Some("dynamic") || mode == Some("provider");
    let dc = |k: &str| jnum(js::round_ct_kwh_value(pricing.get("dynamicComponents").and_then(|d| d.get(k))));
    let fin = |v: Option<&Value>| {
        let n = js::number(v);
        if n.is_finite() { jnum(js::round_ct_kwh(n)) } else { Value::Null }
    };
    let mut out = json!({
        "configured": configured,
        "mode": pricing.get("mode").filter(|m| truthy(Some(m))).cloned().unwrap_or_else(|| json!("fixed")),
        "usesParagraph14aModule3": pricing.get("usesParagraph14aModule3") == Some(&Value::Bool(true)),
        "dynamicComponents": {
            "energyMarkupCtKwh": dc("energyMarkupCtKwh"), "gridChargesCtKwh": dc("gridChargesCtKwh"),
            "leviesAndFeesCtKwh": dc("leviesAndFeesCtKwh"), "vatPct": dc("vatPct"),
        },
        "fixedGrossImportCtKwh": fin(pricing.get("fixedGrossImportCtKwh")),
        "module3Windows": configured_module3_windows(&pricing).iter().map(Module3Window::to_json).collect::<Vec<_>>(),
        "costs": {
            "pvCtKwh": fin(costs.get("pvCtKwh")),
            "batteryBaseCtKwh": fin(costs.get("batteryBaseCtKwh")),
            "batteryLossMarkupPct": jnum(js::round_ct_kwh_value(costs.get("batteryLossMarkupPct"))),
            "batteryEffectiveCtKwh": effective_battery_cost_ct_kwh(Some(&costs)).map_or(Value::Null, jnum),
            "mixedCtKwh": mixed_cost_ct_kwh(Some(&costs)).map_or(Value::Null, jnum),
        },
        "current": current,
        "slots": slots,
    });
    // Nur wenn gesetzt: ohne das Feld bleibt die Ausgabe wie bisher.
    let pct = pricing.get("dynamicComponents").and_then(|d| d.get("energyMarkupPct"));
    if num_or0(pct) > 0.0
        && let Some(Value::Object(dc_out)) = out.get_mut("dynamicComponents")
    {
        dc_out.insert("energyMarkupPct".into(), dc("energyMarkupPct"));
    }
    out
}
