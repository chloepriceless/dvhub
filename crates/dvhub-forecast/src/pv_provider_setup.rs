//! Welche PV-Prognose-Dienste eingerichtet sind und abgefragt werden (Node `services/forecast/pv-provider-setup.js`
//! @84694cce): je Dienst `{configured, eligible, reason, hint}`, Plan mit Modell, Rückfall und Abrufliste.

use crate::js;
use serde_json::{Map, Value, json};

pub const PV_PROVIDERS: [&str; 6] = ["pvnode", "solcast", "pvlib", "vrm", "forecast_solar", "open_meteo"];
pub const AUTO_PROVIDERS: [&str; 5] = ["pvnode", "solcast", "vrm", "forecast_solar", "open_meteo"];
pub const SINGLE_PROVIDER_MODELS: [&str; 5] = ["solcast", "pvnode", "pvlib", "forecast_solar", "open_meteo"];

pub fn provider_label(k: &str) -> Option<&'static str> {
    Some(match k {
        "pvnode" => "pvnode",
        "solcast" => "Solcast",
        "pvlib" => "pvlib",
        "vrm" => "VRM",
        "forecast_solar" => "Forecast.Solar",
        "open_meteo" => "Open-Meteo",
        _ => return None,
    })
}

fn model_label(m: &str) -> &'static str {
    match m {
        "both" => "„Ensemble — alle aktiven Dienste“",
        "solcast" => "„Nur Solcast“",
        "pvnode" => "„Nur pvnode“",
        "pvlib" => "„Nur pvlib“",
        "forecast_solar" => "„Nur Forecast.Solar“",
        "open_meteo" => "„Nur Open-Meteo“",
        _ => "„Automatisch“",
    }
}

const WHERE_PROVIDERS: &str = "Integrationen → PV-Forecast-Provider";
const WHERE_PLANT: &str = "Einstellungen → Meine Anlage";

fn hint(provider: &str, reason: &str) -> Option<String> {
    let s = match (provider, reason) {
        ("solcast", "disabled") => "Solcast ist ausgeschaltet (Einstellungen → Prognosen → Solcast aktiv)".into(),
        ("solcast", "missing_api_key") => format!("kein API-Key hinterlegt ({WHERE_PROVIDERS} → Solcast)"),
        ("solcast", "missing_site_id") => format!("keine Site-ID hinterlegt ({WHERE_PROVIDERS} → Solcast)"),
        ("pvnode", "missing_api_key") => format!("kein API-Key hinterlegt ({WHERE_PROVIDERS} → pvnode)"),
        ("pvnode", "missing_location") => {
            format!("weder Standort-ID noch Standort für die Inline-Prognose ({WHERE_PLANT} → Standort)")
        }
        ("pvnode", "no_plants") => format!("weder Standort-ID noch eine PV-Fläche mit kWp, Neigung und Richtung ({WHERE_PLANT})"),
        ("pvlib", "no_python") => "die lokale Python-Umgebung für pvlib ist auf diesem Gerät nicht installiert".into(),
        ("pvlib" | "forecast_solar", "missing_location") => format!("kein Standort eingetragen ({WHERE_PLANT} → Standort)"),
        ("pvlib" | "forecast_solar" | "open_meteo", "no_kwp") => format!("keine PV-Größe (kWp) eingetragen ({WHERE_PLANT})"),
        ("vrm", "missing_token") => "kein VRM-Token hinterlegt (Integrationen → VRM Cloud)".into(),
        ("vrm", "missing_portal_id") => "keine VRM-Portal- oder Site-ID hinterlegt (Integrationen → VRM Cloud)".into(),
        ("vrm", "disabled") => "VRM-Anbindung ist ausgeschaltet (Integrationen → VRM Cloud: „History Import aktiv“)".into(),
        ("forecast_solar", "multi_plane_detailed") => {
            "Dachflächen zeigen in verschiedene Richtungen — die Gratis-Abfrage von Forecast.Solar rechnet nur eine Fläche".into()
        }
        ("open_meteo", "missing_location") => format!("kein Standort für die Wetterdaten eingetragen ({WHERE_PLANT} → Standort)"),
        _ => return None,
    };
    Some(s)
}

/// Einrichtungsstand eines Dienstes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub configured: bool,
    pub eligible: bool,
    pub reason: Option<String>,
    pub hint: Option<String>,
}

fn ok() -> Setup {
    Setup { configured: true, eligible: true, reason: None, hint: None }
}
fn missing(p: &str, r: &str) -> Setup {
    Setup { configured: false, eligible: false, reason: Some(r.into()), hint: hint(p, r) }
}
fn not_applicable(p: &str, r: &str) -> Setup {
    Setup { configured: true, eligible: false, reason: Some(r.into()), hint: hint(p, r) }
}

fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}
fn filled(v: Option<&Value>) -> bool {
    v.is_some_and(|v| !v.is_null() && !js_trim(&js::to_js_string(Some(v))).is_empty())
}
fn finite_coord(v: Option<&Value>) -> bool {
    filled(v) && js::number(v).is_finite()
}
fn truthy_num(x: Option<f64>) -> bool {
    x.is_some_and(|x| x != 0.0 && !x.is_nan())
}

fn solcast_setup(cfg: &Value) -> Setup {
    let sc = cfg.pointer("/forecast/solcast");
    let g = |k: &str| sc.and_then(|s| s.get(k));
    if g("enabled") == Some(&Value::Bool(false)) {
        return missing("solcast", "disabled");
    }
    if !filled(g("apiKey")) {
        return missing("solcast", "missing_api_key");
    }
    if !filled(g("siteId")) {
        return missing("solcast", "missing_site_id");
    }
    ok()
}

fn pvnode_setup(cfg: &Value) -> Setup {
    let pn = cfg.pointer("/forecast/pvnode");
    if !filled(pn.and_then(|p| p.get("apiKey"))) {
        return missing("pvnode", "missing_api_key");
    }
    let site = pn.and_then(|p| p.get("siteId")).filter(|v| !v.is_null());
    if site.is_some_and(|s| !js_trim(&js::to_js_string(Some(s))).is_empty()) {
        return ok();
    }
    if crate::pvnode_client::resolve_location(cfg).is_none() {
        return missing("pvnode", "missing_location");
    }
    if crate::pvnode_client::resolve_plants(cfg).is_empty() {
        return missing("pvnode", "no_plants");
    }
    ok()
}

fn pvlib_setup(cfg: &Value, available: bool) -> Setup {
    if !available {
        return missing("pvlib", "no_python");
    }
    let loc = cfg.pointer("/forecast/location");
    if !finite_coord(loc.and_then(|l| l.get("latitude"))) || !finite_coord(loc.and_then(|l| l.get("longitude"))) {
        return missing("pvlib", "missing_location");
    }
    if !truthy_num(crate::effective_pv::effective_pv_kwp(cfg)) {
        return missing("pvlib", "no_kwp");
    }
    ok()
}

fn vrm_setup(cfg: &Value) -> Setup {
    let hi = cfg.pointer("/telemetry/historyImport");
    let g = |k: &str| hi.and_then(|h| h.get(k));
    if !filled(g("vrmToken")) {
        return missing("vrm", "missing_token");
    }
    if !filled(g("vrmPortalId")) {
        return missing("vrm", "missing_portal_id");
    }
    if !js::truthy(g("enabled")) {
        return missing("vrm", "disabled");
    }
    ok()
}

fn forecast_solar_setup(cfg: &Value) -> Setup {
    if crate::forecast_solar::forecast_solar_location(cfg).is_none() {
        return missing("forecast_solar", "missing_location");
    }
    if !truthy_num(crate::forecast_solar::forecast_solar_kwp(cfg)) {
        return missing("forecast_solar", "no_kwp");
    }
    if let Some(p) = crate::forecast_solar::resolve_forecast_solar_params(cfg)
        && let Some(skip) = p.get("skip").filter(|s| js::truthy(Some(s)))
    {
        return not_applicable("forecast_solar", &js::to_js_string(Some(skip)));
    }
    ok()
}

fn open_meteo_setup(cfg: &Value) -> Setup {
    if !truthy_num(crate::open_meteo_solar::open_meteo_solar_kwp(cfg)) {
        return missing("open_meteo", "no_kwp");
    }
    let mqtt = cfg.pointer("/forecast/weather/provider").and_then(Value::as_str) == Some("mqtt");
    if !mqtt && crate::weather_fetch::resolve_weather_location(cfg).is_none() {
        return missing("open_meteo", "missing_location");
    }
    ok()
}

/// `pvProviderSetup(cfg, {pvlibAvailable})` als Liste in der Reihenfolge von [`PV_PROVIDERS`].
pub fn pv_provider_setup(cfg: &Value, pvlib_available: bool) -> Vec<(&'static str, Setup)> {
    vec![
        ("pvnode", pvnode_setup(cfg)),
        ("solcast", solcast_setup(cfg)),
        ("pvlib", pvlib_setup(cfg, pvlib_available)),
        ("vrm", vrm_setup(cfg)),
        ("forecast_solar", forecast_solar_setup(cfg)),
        ("open_meteo", open_meteo_setup(cfg)),
    ]
}

fn setup_json(s: &Setup) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("configured".into(), json!(s.configured));
    m.insert("eligible".into(), json!(s.eligible));
    m.insert("reason".into(), json!(s.reason));
    m.insert("hint".into(), json!(s.hint));
    m
}

pub fn pv_provider_setup_json(cfg: &Value, pvlib_available: bool) -> Value {
    Value::Object(
        pv_provider_setup(cfg, pvlib_available).into_iter().map(|(k, s)| (k.to_string(), Value::Object(setup_json(&s)))).collect(),
    )
}

/// Ergebnis von `planPvProviders`.
#[derive(Debug, Clone)]
pub struct PvPlan {
    pub requested_model: String,
    pub model: String,
    /// `{model, reason, hint}`.
    pub fallback: Option<Value>,
    pub fetch: Vec<String>,
    pub providers: Value,
    pub model_label: String,
}

impl PvPlan {
    pub fn to_json(&self) -> Value {
        json!({
            "requestedModel": self.requested_model,
            "model": self.model,
            "fallback": self.fallback,
            "fetch": self.fetch,
            "providers": self.providers,
            "modelLabel": self.model_label,
        })
    }
    pub fn wants(&self, k: &str) -> bool {
        self.fetch.iter().any(|f| f == k)
    }
}

/// `planPvProviders(cfg, {pvlibAvailable})`.
pub fn plan_pv_providers(cfg: &Value, pvlib_available: bool) -> PvPlan {
    let setup = pv_provider_setup(cfg, pvlib_available);
    let get = |k: &str| &setup.iter().find(|(n, _)| *n == k).expect("Dienst").1;
    let m = cfg.pointer("/forecast/pv/model").filter(|v| js::truthy(Some(v)));
    let requested = m.map_or_else(|| "auto".to_string(), |v| js::to_js_string(Some(v)));
    let (model, candidates, fallback): (String, Vec<&str>, Option<Value>) = if requested == "both" {
        ("both".into(), PV_PROVIDERS.to_vec(), None)
    } else if SINGLE_PROVIDER_MODELS.contains(&requested.as_str()) {
        let s = get(&requested);
        if s.eligible {
            (requested.clone(), vec![SINGLE_PROVIDER_MODELS.iter().copied().find(|x| *x == requested).unwrap_or("auto")], None)
        } else {
            ("auto".into(), AUTO_PROVIDERS.to_vec(), Some(json!({ "model": requested, "reason": s.reason, "hint": s.hint })))
        }
    } else {
        ("auto".into(), AUTO_PROVIDERS.to_vec(), None)
    };
    let fetch: Vec<String> = candidates.iter().filter(|k| get(k).eligible).map(|k| (*k).to_string()).collect();
    let label = model_label(&model);
    let mut providers = Map::new();
    for k in PV_PROVIDERS {
        let s = get(k);
        let selected = candidates.contains(&k);
        let mut o = setup_json(s);
        if s.eligible && !selected {
            o.insert("reason".into(), json!("mode_excludes"));
            o.insert(
                "hint".into(),
                json!(format!("nicht Teil der gewählten PV-Prognose-Quelle {label} (Einstellungen → Meine Anlage → PV-Prognose-Quelle)")),
            );
        }
        o.insert("selected".into(), json!(selected));
        o.insert("willFetch".into(), json!(selected && s.eligible));
        providers.insert(k.into(), Value::Object(o));
    }
    PvPlan { requested_model: requested, model, fallback, fetch, providers: Value::Object(providers), model_label: label.into() }
}
