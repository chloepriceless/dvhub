//! `createHistoryApiHandlers` (history-runtime.js @84694cce): Zusammenfassung, Tarif-Streuung, CSV, MiSpeL.
//! Antwort als (Status, Körper) wie Node `{status, body}`; CSV als Rohtext mit Kopfzeilen.

use crate::history_runtime::{HistoryRuntime, MarketValueLoader, SUPPORTED_VIEWS, SummaryArgs};
use crate::jsv::{is_date_only, parse_date_only, start_of_year};
use dvhub_config::js::to_js_string;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `getSolarMarketValueSummary({year})`.
pub type SolarSummaryFn =
    Arc<dyn Fn(Option<i64>) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Value>> + Send>> + Send + Sync>;

/// Antwort eines Handlers.
#[derive(Debug, Clone, PartialEq)]
pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
    /// CSV: Rohtext statt JSON, mit Kopfzeilen.
    pub raw: Option<(Vec<(String, String)>, String)>,
}

impl ApiResponse {
    pub fn json(status: u16, body: Value) -> Self {
        Self { status, body, raw: None }
    }
    pub fn err(status: u16, msg: &str) -> Self {
        Self::json(status, json!({ "ok": false, "error": msg }))
    }
}

/// Node-Argumente von `createHistoryApiHandlers`.
pub struct HistoryApi {
    pub runtime: Option<Arc<HistoryRuntime>>,
    pub telemetry_enabled: bool,
    pub app_version: Value,
    pub solar_summary: Option<SolarSummaryFn>,
}

fn q<'a>(query: &'a Map<String, Value>, k: &str) -> Option<&'a Value> {
    query.get(k)
}

/// `String(query.x || fallback)`.
fn qs(query: &Map<String, Value>, k: &str, fallback: &str) -> String {
    match q(query, k) {
        Some(v) if dvhub_config::js::truthy(Some(v)) => to_js_string(Some(v)),
        _ => fallback.to_string(),
    }
}

fn flag(query: &Map<String, Value>, k: &str) -> bool {
    matches!(q(query, k), Some(Value::Bool(true))) || matches!(q(query, k).and_then(Value::as_str), Some("1" | "true"))
}

/// `parseEstimatedParam` → `Some(exclude)`; `None` = ungültig.
fn parse_estimated(v: Option<&Value>) -> Option<bool> {
    match v {
        None | Some(Value::Null) => Some(false),
        Some(Value::String(s)) if s.is_empty() => Some(false),
        Some(v) => match to_js_string(Some(v)).as_str() {
            "include" => Some(false),
            "exclude" => Some(true),
            _ => None,
        },
    }
}

impl HistoryApi {
    fn ready(&self) -> Option<&Arc<HistoryRuntime>> {
        if self.telemetry_enabled { self.runtime.as_ref() } else { None }
    }

    async fn market_value_args(&self, view: &str, date: &str, a: &mut SummaryArgs) {
        let Some(f) = &self.solar_summary else { return };
        if view != "day" {
            let year = start_of_year(date).and_then(|s| parse_date_only(&s)).map(|p| p.0);
            a.solar_market_values = f(year).await;
        }
        let f2 = f.clone();
        let loader: MarketValueLoader = Arc::new(move |y| f2(Some(y)));
        a.load_solar_market_values = Some(loader);
    }

    fn disabled() -> ApiResponse {
        ApiResponse::err(503, "internal telemetry store disabled")
    }

    /// `getMispel(query)`.
    pub async fn get_mispel(&self, query: &Map<String, Value>) -> ApiResponse {
        let Some(rt) = self.ready() else { return Self::disabled() };
        let year = dvhub_config::js::to_number(q(query, "year"));
        if year.fract() != 0.0 || !year.is_finite() || !(2026.0..=2100.0).contains(&year) {
            return ApiResponse::err(400, "year must be an integer from 2026");
        }
        match rt.get_mispel_overview(year as i64).await {
            Ok(v) => ApiResponse::json(200, v),
            Err(e) => ApiResponse::err(500, &e.0),
        }
    }

    /// `getSummary(query)`.
    pub async fn get_summary(&self, query: &Map<String, Value>) -> ApiResponse {
        let Some(rt) = self.ready() else { return Self::disabled() };
        let view = qs(query, "view", "day");
        let date = qs(query, "date", "");
        if !SUPPORTED_VIEWS.contains(&view.as_str()) {
            return ApiResponse::err(400, "view must be one of day, week, month, year, all");
        }
        if !is_date_only(&date) {
            return ApiResponse::err(400, "date must use YYYY-MM-DD");
        }
        let include_slots = flag(query, "slots");
        let Some(exclude) = parse_estimated(q(query, "estimated")) else {
            return ApiResponse::err(400, "estimated must be include or exclude");
        };
        let mut a = SummaryArgs { view: view.clone(), date, include_slots, exclude_estimated: exclude, ..Default::default() };
        self.market_value_args(&view, &a.date.clone(), &mut a).await;
        let mut summary = match rt.get_summary(a).await {
            Ok(Value::Object(m)) => m,
            Ok(_) => Map::new(),
            Err(e) => return ApiResponse::err(500, &e.0),
        };
        if flag(query, "lean") {
            summary.insert("slots".into(), json!([]));
            summary.insert("series".into(), json!({ "financial": [], "energy": [], "prices": [] }));
            if view == "day" {
                summary.insert("rows".into(), json!([]));
            }
        }
        summary.insert("app".into(), self.app_version.clone());
        ApiResponse::json(200, Value::Object(summary))
    }

    /// `getTariffScatter(query)`.
    pub async fn get_tariff_scatter(&self, query: &Map<String, Value>) -> ApiResponse {
        let Some(rt) = self.ready() else { return Self::disabled() };
        let view = qs(query, "view", "month");
        let date = qs(query, "date", "");
        if !["week", "month", "year", "all"].contains(&view.as_str()) {
            return ApiResponse::err(400, "view must be one of week, month, year, all");
        }
        if !is_date_only(&date) {
            return ApiResponse::err(400, "date must use YYYY-MM-DD");
        }
        let Some(exclude) = parse_estimated(q(query, "estimated")) else {
            return ApiResponse::err(400, "estimated must be include or exclude");
        };
        let mut a = SummaryArgs {
            view: view.clone(),
            date: date.clone(),
            exclude_estimated: exclude,
            include_tariff_scatter: true,
            ..Default::default()
        };
        self.market_value_args(&view, &date, &mut a).await;
        let summary = match rt.get_summary(a).await {
            Ok(v) => v,
            Err(e) => return ApiResponse::err(500, &e.0),
        };
        let tariff = summary.get("kpis").and_then(|k| k.get("tariff"));
        let tget = |k: &str| tariff.and_then(|t| t.get(k)).filter(|v| !v.is_null()).cloned();
        let mut out = Map::new();
        out.insert("ok".into(), json!(true));
        out.insert("view".into(), json!(view));
        out.insert("date".into(), json!(date));
        out.insert("range".into(), summary.get("range").cloned().unwrap_or(Value::Null));
        out.insert("validFrom".into(), tget("validFrom").unwrap_or(Value::Null));
        out.insert("estimatedSlots".into(), tget("estimatedSlots").unwrap_or(json!(0)));
        out.insert("estimatedSharePct".into(), tget("estimatedSharePct").unwrap_or(Value::Null));
        if let Some(Value::Object(sc)) = summary.get("tariffScatter") {
            for (k, v) in sc {
                out.insert(k.clone(), v.clone());
            }
        }
        out.insert("app".into(), self.app_version.clone());
        ApiResponse::json(200, Value::Object(out))
    }

    /// `getExportCsv(query)`.
    pub async fn get_export_csv(&self, query: &Map<String, Value>) -> ApiResponse {
        let Some(rt) = self.ready() else { return Self::disabled() };
        let view = qs(query, "view", "day");
        let date = qs(query, "date", "");
        if !SUPPORTED_VIEWS.contains(&view.as_str()) {
            return ApiResponse::err(400, "view must be one of day, week, month, year, all");
        }
        if !is_date_only(&date) {
            return ApiResponse::err(400, "date must use YYYY-MM-DD");
        }
        let mut a = SummaryArgs { view: view.clone(), date: date.clone(), ..Default::default() };
        self.market_value_args(&view, &date, &mut a).await;
        let summary = match rt.get_summary(a).await {
            Ok(v) => v,
            Err(e) => return ApiResponse::err(500, &e.0),
        };
        let rows: Vec<Map<String, Value>> = summary
            .get("rows")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|r| r.as_object().cloned()).collect())
            .unwrap_or_default();
        let csv = export_csv(&view, &rows);
        let filename = format!("dvhub-history-{view}-{date}.csv");
        ApiResponse {
            status: 200,
            body: Value::Null,
            raw: Some((
                vec![
                    ("content-type".into(), "text/csv; charset=utf-8".into()),
                    ("content-disposition".into(), format!("attachment; filename=\"{filename}\"")),
                ],
                csv,
            )),
        }
    }
}

/// `Number(v).toFixed(4)` mit Komma; nicht endlich → leer.
fn fmt_number(v: Option<&Value>) -> String {
    let x = dvhub_config::js::to_number(v);
    if !x.is_finite() {
        return String::new();
    }
    dvhub_types::js::to_fixed(x, 4).replacen('.', ",", 1)
}

fn csv_cell(s: &str) -> String {
    if s.contains([';', '\n', '"']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.to_string() }
}

const SECOND_BATTERY_COLS: [(&str, &str); 10] = [
    ("Akku2_PV_zu_Akku_kWh", "secondSolarToBatteryKwh"),
    ("Akku2_Netz_zu_Akku_kWh", "secondGridToBatteryKwh"),
    ("Akku2_direkt_kWh", "secondBatteryDirectUseKwh"),
    ("Akku2_zu_Netz_kWh", "secondBatteryToGridKwh"),
    ("Akku2_geladen_kWh", "secondBatteryChargeKwh"),
    ("Akku2_entladen_kWh", "secondBatteryDischargeKwh"),
    ("Akku1_zu_Akku2_kWh", "batteryToSecondBatteryKwh"),
    ("Akku2_zu_Akku1_kWh", "secondBatteryToBatteryKwh"),
    ("Eigenverbrauch_Akku2_kWh", "secondBatteryShareKwh"),
    ("Erloes_Akku2_EUR", "exportSecondBatteryRevenueEur"),
];

/// CSV-Text wie Node (BOM, `;`, CRLF).
pub fn export_csv(view: &str, rows: &[Map<String, Value>]) -> String {
    let include_solar = view == "year";
    let mut headers: Vec<&str> = vec![
        "Periode",
        "Import_kWh",
        "Verbrauch_kWh",
        "PV_erzeugt_kWh",
        "PV_AC_kWh",
        "PV_direkt_kWh",
        "PV_zu_Akku_kWh",
        "PV_zu_Netz_kWh",
        "Netz_direkt_kWh",
        "Netz_zu_Akku_kWh",
        "Akku_direkt_kWh",
        "Akku_zu_Netz_kWh",
        "Akku_geladen_kWh",
        "Akku_entladen_kWh",
        "Akku_Zyklen",
        "Eigenverbrauch_kWh",
        "Eigenverbrauch_Netz_kWh",
        "Eigenverbrauch_PV_kWh",
        "Eigenverbrauch_Akku_kWh",
        "Export_kWh",
        "Netzkosten_EUR",
        "PV_Kosten_EUR",
        "Akku_Kosten_EUR",
        "Vermiedener_Bezug_EUR",
        "Erloes_Einspeisung_EUR",
        "Kosten_EUR",
        "Netto_EUR",
        "Brutto_Erloes_EUR",
    ];
    if include_solar {
        headers.extend(["Marktwert_Solar_ct_kWh", "Solar_Ausgleich_EUR"]);
    }
    let num0 = |r: &Map<String, Value>, k: &str| crate::jsv::num0(r.get(k));
    let include_second = rows.iter().any(|r| SECOND_BATTERY_COLS.iter().any(|(_, k)| num0(r, k) != 0.0));
    if include_second {
        headers.extend(SECOND_BATTERY_COLS.iter().map(|(h, _)| *h));
    }
    headers.extend(["estimatedSlots", "incompleteSlots", "sourceKind"]);
    let mut lines = vec![headers.iter().map(|h| csv_cell(h)).collect::<Vec<_>>().join(";")];
    let nullish = |v: Option<&Value>| v.is_none_or(Value::is_null);
    for r in rows {
        let grid = if nullish(r.get("gridCostEur")) { r.get("importCostEur") } else { r.get("gridCostEur") };
        let grid_n = if nullish(grid) { 0.0 } else { dvhub_config::js::to_number(grid) };
        let cost = grid_n + num0(r, "pvCostEur") + num0(r, "batteryCostEur");
        let net = num0(r, "exportRevenueEur") - cost;
        let f = |k: &str| fmt_number(r.get(k));
        let label = match r
            .get("label")
            .filter(|v| dvhub_config::js::truthy(Some(v)))
            .or_else(|| r.get("key").filter(|v| dvhub_config::js::truthy(Some(v))))
        {
            Some(v) => to_js_string(Some(v)),
            None => String::new(),
        };
        let mut cells = vec![label];
        for k in [
            "importKwh",
            "loadKwh",
            "pvKwh",
            "pvAcKwh",
            "solarDirectUseKwh",
            "solarToBatteryKwh",
            "solarToGridKwh",
            "gridDirectUseKwh",
            "gridToBatteryKwh",
            "batteryDirectUseKwh",
            "batteryToGridKwh",
            "batteryChargeKwh",
            "batteryDischargeKwh",
            "cycles",
            "selfConsumptionKwh",
            "gridShareKwh",
            "pvShareKwh",
            "batteryShareKwh",
            "exportKwh",
        ] {
            cells.push(f(k));
        }
        cells.push(fmt_number(grid));
        cells.push(f("pvCostEur"));
        cells.push(f("batteryCostEur"));
        cells.push(f("avoidedImportGrossEur"));
        cells.push(f("exportRevenueEur"));
        cells.push(fmt_number(Some(&dvhub_config::js::num(cost))));
        cells.push(fmt_number(Some(&dvhub_config::js::num(net))));
        cells.push(f("grossReturnEur"));
        if include_solar {
            cells.push(f("solarMarketValueCtKwh"));
            cells.push(f("solarCompensationEur"));
        }
        if include_second {
            cells.extend(SECOND_BATTERY_COLS.iter().map(|(_, k)| f(k)));
        }
        let s = |k: &str| match r.get(k) {
            None | Some(Value::Null) => String::new(),
            v => to_js_string(v),
        };
        cells.push(s("estimatedSlots"));
        cells.push(s("incompleteSlots"));
        cells.push(match r.get("sourceKind").filter(|v| dvhub_config::js::truthy(Some(v))) {
            Some(v) => to_js_string(Some(v)),
            None => String::new(),
        });
        lines.push(cells.iter().map(|c| csv_cell(c)).collect::<Vec<_>>().join(";"));
    }
    format!("\u{feff}{}\r\n", lines.join("\r\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_wie_node() {
        let row = json!({ "label": "2026-11", "importKwh": 1.23456, "gridCostEur": null, "importCostEur": 2, "pvCostEur": 1,
                          "exportRevenueEur": 5, "estimatedSlots": 3, "incompleteSlots": 0, "sourceKind": "mixed" });
        let csv = export_csv("month", &[row.as_object().cloned().unwrap_or_default()]);
        assert!(csv.starts_with("\u{feff}Periode;Import_kWh;"));
        assert!(csv.ends_with(";3;0;mixed\r\n"));
        assert!(csv.contains("\r\n2026-11;1,2346;"));
        // Kosten 2 + 1 = 3, Netto 5 − 3 = 2
        assert!(csv.contains(";3,0000;2,0000;"));
        assert_eq!(parse_estimated(Some(&json!("bogus"))), None);
        assert_eq!(parse_estimated(Some(&json!("exclude"))), Some(true));
    }
}
