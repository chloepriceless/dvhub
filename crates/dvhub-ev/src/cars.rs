//! Weitere E-Autos neben dem ersten (Umfangsliste Punkt 1, dvhub#34; Plan: `.planning/pakete/MEHRERE-AUTOS.md`).
//!
//! Auto 1 bleibt, wie es ist (Gerät `ev11`, alle `optimizer.ev*`-Schlüssel). Weitere Autos stehen in der optionalen Liste
//! `optimizer.evCars` (`{loadpoint, <Felder wie beim ersten Auto>}`); alles andere kommt aus dem evcc-Ladepunkt. Für jedes
//! Auto gibt es eine Config-Sicht ([`car_cfg`]): darauf laufen Anmeldung, Ziele, Abfahrt, Ladestufen und Brücke unverändert.
use serde_json::{Map, Value, json};

pub use dvhub_config::MAX_EXTRA_CARS;
/// Geräte-Kennung des ersten Autos.
pub const FIRST_CAR_ID: &str = "ev11";
/// Anlagenweite Schlüssel, die jedes Auto vom ersten übernimmt (sonst gehört ein `ev*`-Schlüssel dem Auto allein).
const SHARED_KEYS: [&str; 5] = ["evEvccControl", "evStopMode", "evPlanOnlyWhenPlugged", "evPhaseSwitch", "evOnePhaseMaxCurrentA"];
const VOLTAGE_V: f64 = 230.0;

/// Ein weiteres Auto.
#[derive(Debug, Clone, PartialEq)]
pub struct CarDef {
    /// `ev2<Ladepunkt>` (`ev22`, `ev23` …): stabil, hängt nur am Ladepunkt, nicht an der Listenposition. Nur Ziffern, damit
    /// die Spaltenerkennung der Planauswertung (`ev\d*`) sie kennt; nie `ev11` (erstes Auto).
    pub id: String,
    pub loadpoint: f64,
    /// Eigene Felder des Eintrags (ohne `loadpoint`).
    pub settings: Map<String, Value>,
}

fn is_car_key(k: &str) -> bool {
    k.strip_prefix("ev").and_then(|r| r.chars().next()).is_some_and(char::is_uppercase)
}

/// Zahl als JSON, ganzzahlig ohne Nachkomma.
fn jn(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9e15 { json!(x as i64) } else { json!(x) }
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Ladepunkt des ersten Autos (`Number(evEvccLoadpoint) || 1`, wie die Brücke).
pub fn first_loadpoint(cfg: &Value) -> f64 {
    let lp = num(cfg.pointer("/optimizer/evEvccLoadpoint")).unwrap_or(1.0);
    if lp.fract() == 0.0 && lp >= 1.0 { lp } else { 1.0 }
}

/// Die weiteren Autos aus `optimizer.evCars`: ganze Ladepunkte ≥ 1, nicht der des ersten Autos, keiner doppelt.
pub fn extra_cars(cfg: &Value) -> Vec<CarDef> {
    let Some(list) = cfg.pointer("/optimizer/evCars").and_then(Value::as_array) else { return Vec::new() };
    let first = first_loadpoint(cfg);
    let mut out: Vec<CarDef> = Vec::new();
    for entry in list.iter().take(MAX_EXTRA_CARS) {
        let Some(m) = entry.as_object() else { continue };
        let Some(lp) = num(m.get("loadpoint")).filter(|l| l.fract() == 0.0 && *l >= 1.0) else { continue };
        if lp == first || out.iter().any(|c| c.loadpoint == lp) {
            continue;
        }
        let settings = m.iter().filter(|(k, _)| k.as_str() != "loadpoint").map(|(k, v)| (k.clone(), v.clone())).collect();
        out.push(CarDef { id: format!("ev2{}", lp as u64), loadpoint: lp, settings });
    }
    out
}

/// Werte des Ladepunkts, die evcc ohnehin meldet, als Vorgaben für das Auto.
fn from_loadpoint(lp: &Value) -> Map<String, Value> {
    let mut m = Map::new();
    let phases = num(lp.get("phasesConfigured"));
    let ph = if phases == Some(1.0) { 1.0 } else { 3.0 };
    if let Some(a) = num(lp.get("maxCurrentA")).filter(|a| *a > 0.0) {
        m.insert("evMaxChargeW".into(), jn((a * VOLTAGE_V * ph).round()));
    }
    if let Some(a) = num(lp.get("minCurrentA")).filter(|a| *a > 0.0) {
        m.insert("evMinCurrentA".into(), jn(a));
    }
    if phases == Some(1.0) {
        m.insert("evPhases".into(), json!(1));
    }
    if let Some(wh) = num(lp.get("vehicleCapacityWh")).filter(|w| *w > 0.0) {
        m.insert("evCapacityWh".into(), jn(wh));
    }
    let limit = num(lp.get("limitSocPct")).filter(|l| *l > 0.0 && *l <= 100.0);
    if let Some(l) = limit {
        m.insert("evMaxSocPct".into(), jn(l));
    }
    if let Some(at) = lp.get("planTimeAt").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        m.insert("evDepartureOnce".into(), json!(at));
        // Ziel der evcc-Planung; nur ohne es (ältere evcc) die Ladegrenze.
        let plan_soc = num(lp.get("planSocPct")).filter(|l| *l > 0.0 && *l <= 100.0);
        if let Some(l) = plan_soc.or(limit) {
            m.insert("evDepartureOnceMinSocPct".into(), jn(l));
        }
    }
    m
}

/// Config-Sicht des Autos: `optimizer` ohne die `ev*`-Schlüssel des ersten Autos (außer den anlagenweiten), dann
/// Ladepunkt und Quelle, dann die Werte aus evcc, zuletzt die eigenen Felder. Der Rest der Config bleibt gleich.
pub fn car_cfg(cfg: &Value, car: &CarDef, loadpoints: &[Value]) -> Value {
    let mut opt = Map::new();
    if let Some(src) = cfg.get("optimizer").and_then(Value::as_object) {
        for (k, v) in src {
            if k == "evCars" || (is_car_key(k) && !SHARED_KEYS.contains(&k.as_str())) {
                continue;
            }
            opt.insert(k.clone(), v.clone());
        }
    }
    if let Some(lp) = loadpoints.iter().find(|l| num(l.get("id")) == Some(car.loadpoint)) {
        opt.extend(from_loadpoint(lp));
    }
    opt.extend(car.settings.clone());
    // Tagesziel einer Abfahrt ohne `minSocPct`: ein `targetValue` (Einheit `evTargetMode`) in Prozent – der Wochenplan liest
    // nur `minSocPct` (Codex dev/1.1, P2) –, sonst der Mindest-Ladestand des Autos (dvhub#34, Oberfläche „Abfahrt täglich“).
    // Ohne beides gälte die Vorgabe 80 % (`buildEvTrips`) und höbe auch den Höchst-Ladestand darauf an.
    let min = car.settings.get("evMinSocPct").and_then(|v| num(Some(v))).filter(|m| (0.0..=100.0).contains(m));
    let view = Value::Object(opt.clone());
    if let Some(Value::Array(rows)) = opt.get_mut("evWeeklyDepartures") {
        for r in rows.iter_mut().filter_map(Value::as_object_mut) {
            // `minSocPct: null` oder `""` (Normalform eines leeren Tages) heißt „kein Ziel“ wie ein fehlendes Feld.
            let row = Value::Object(r.clone());
            if crate::ev_departure::row_min_soc_pct(&row).is_some() {
                continue;
            }
            if let Some(pct) = crate::ev_departure::target_value_soc_pct(&view, &row).or(min) {
                r.insert("minSocPct".into(), jn(pct));
            }
        }
    }
    // Ein eingetragener Wochenplan gilt, solange er nicht ausdrücklich abgeschaltet ist.
    if !opt.contains_key("evDepartureEnabled") && opt.get("evWeeklyDepartures").and_then(Value::as_array).is_some_and(|r| !r.is_empty()) {
        opt.insert("evDepartureEnabled".into(), json!(true));
    }
    // Ladepunkt und Quelle stehen fest; ein abweichendes Feld im Eintrag darf das Auto nicht auf einen fremden Ladepunkt lenken.
    opt.insert("evEvccLoadpoint".into(), jn(car.loadpoint));
    opt.insert("evSocSource".into(), json!("evcc"));
    let mut out = cfg.as_object().cloned().unwrap_or_default();
    // Weitere Autos laden immer über ihren evcc-Ladepunkt; die Hauptwallbox gehört dem ersten Auto.
    let mut wallbox = out.get("wallbox").and_then(Value::as_object).cloned().unwrap_or_default();
    wallbox.insert("type".into(), json!("evcc"));
    out.insert("wallbox".into(), Value::Object(wallbox));
    out.insert("optimizer".into(), Value::Object(opt));
    Value::Object(out)
}

/// Höchststrom eines evcc-Ladepunkts vor DVhub. DVhub stellt beim Laden `maxcurrent` selbst um, evcc meldet danach diesen
/// Wert; ohne das Merken würde der eigene kleinere Strom zum neuen Leistungsmaximum des Autos.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadpointMax {
    pub orig_a: f64,
    /// Zuletzt von DVhub gesendete Werte (neuester hinten; mehrere, weil die Abfrage nachhängt).
    pub sent_a: Vec<f64>,
}

const SENT_KEEP: usize = 3;

fn same_a(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.05
}

impl LoadpointMax {
    pub fn from_value(v: &Value) -> Option<Self> {
        let orig_a = num(v.get("origA")).filter(|a| *a > 0.0)?;
        let sent_a = v.get("sentA").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_f64).collect()).unwrap_or_default();
        Some(Self { orig_a, sent_a })
    }
    pub fn to_value(&self) -> Value {
        json!({"origA": jn(self.orig_a), "sentA": self.sent_a.iter().map(|a| jn(*a)).collect::<Vec<_>>()})
    }
    /// Gemeldeter Wert stammt von DVhub oder ist der ursprüngliche (sonst hat ihn jemand in evcc umgestellt).
    pub fn explains(&self, reported_a: f64) -> bool {
        same_a(reported_a, self.orig_a) || self.sent_a.iter().any(|a| same_a(*a, reported_a))
    }
    /// DVhub sendet gleich `amps`; `true` = geändert.
    pub fn note(&mut self, amps: f64) -> bool {
        if self.sent_a.last().is_some_and(|a| same_a(*a, amps)) {
            return false;
        }
        self.sent_a.retain(|a| !same_a(*a, amps));
        self.sent_a.push(amps);
        let n = self.sent_a.len();
        self.sent_a.drain(..n.saturating_sub(SENT_KEEP));
        true
    }
}
