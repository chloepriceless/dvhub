//! Übersetzung für EOS mit OHMRAKEL42 (Node `services/optimizer/eos-ohmrakel.js` @84694cce).
//!
//! Baut die EOS-Dokumente (Profile, Geräte, Netzanschluss, Raster), liest sie zurück und vergleicht
//! (`verify_ohm_config`, `verify_ohm_solution`), gibt nur einen so geprüften Plan frei (`ohm_plan_rejection`) und
//! kürzt Slots auf die Netzbezugsgrenze (`limit_ohm_slot`). Rechnet nur um und vergleicht; die Aufrufe gegen den
//! Optimierer macht der Dienst über den Port `EosEngine` (in 1.1 im Prozess, A5: gleiche JSON-Grenze).
//!
//! Abweichungen zu Node (`docs/abweichungen/P09.md`):
//! * A-P09-1: Strafe der Netzbezugsgrenze **100 €/kWh** statt 10 (Christin, BAUPLAN §8 L3).
//! * A-P09-2 (Zusatz): Reserve für ungeplanten Verbrauch (`reserve_soc_percentage`, `reserve_soc_time_windows`)
//!   aus `optimizer.eosReserveSocPct`/`optimizer.eosReserveWindows` an den Akku (OHMRAKEL Release 5ac39467).

use crate::jsv::{at, date_parse, fin, iso, num, round, to_js_string, to_number};
use crate::terminal_value::derive_terminal_value;
use serde_json::{Map, Value, json};

pub const OHM_BATTERY_PROFILE: &str = "dvhub-battery";
pub const OHM_VEHICLE_PROFILE: &str = "dvhub-ev";
pub const OHM_INVERTER_PROFILE: &str = "dvhub-inverter";
/// Standard beider Fassungen; bei OHM ausdrücklich gesendet, weil dort eine leere Liste den Verkauf sperrt.
pub const OHM_GRID_EXPORT_RATES: [f64; 4] = [0.25, 0.5, 0.75, 1.0];
/// Node `OHM_IMPORT_LIMIT_PENALTY` = 10. **Abweichung A-P09-1:** Christin will 100 €/kWh (BAUPLAN §8 L3).
pub const OHM_IMPORT_LIMIT_PENALTY: f64 = 100.0;
/// Wert in Node @84694cce (für die Abweichungsprüfung in den Tests).
pub const NODE_OHM_IMPORT_LIMIT_PENALTY: f64 = 10.0;
pub const OHM_NATIVE_SOLUTION_PATH: &str = "/v1/energy-management/optimization/solution/OHMRAKEL42";
pub const DEFAULT_REFERENCE_FRACTION: f64 = 0.06;
pub const EOS_FLAVOR_OHMRAKEL42: &str = "ohmrakel42";
pub const EOS_FLAVOR_OHMRAKEL42_UNCLEAR: &str = "ohmrakel42-unclear";
pub const EOS_EV_CHARGE_START_FIELD: &str = "charge_start_datetime";
pub const EOS_EV_SOC_VALUE_FIELD: &str = "soc_value_steps";
/// Node `grid-connection` `EOS_GRID_IMPORT_OFF_W` (keine Grenze).
pub const EOS_GRID_IMPORT_OFF_W: f64 = 1_000_000_000.0;

/// `OHM_PENALTIES` (Werte unseres PROD-EOS).
pub fn ohm_penalties() -> Value {
    json!({"ev_soc_miss": 10, "ac_charge_break_even": 1.0, "battery_full_charge_miss": 10})
}

fn flavor(state: Option<&Value>) -> Option<&str> {
    at(state, &["optimizer", "eos", "flavor"]).and_then(Value::as_str)
}

/// Läuft laut letzter Erkennung ein OHMRAKEL42?
pub fn is_ohm_state(state: Option<&Value>) -> bool {
    flavor(state) == Some(EOS_FLAVOR_OHMRAKEL42)
}

/// Wie [`is_ohm_state`], auch bei nicht eindeutiger Erkennung.
pub fn is_ohm_like_state(state: Option<&Value>) -> bool {
    is_ohm_state(state) || flavor(state) == Some(EOS_FLAVOR_OHMRAKEL42_UNCLEAR)
}

fn id_text(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(x) => to_js_string(Some(x)),
    }
}

/// Stammt die Lösung bzw. der Plan laut eigener Kennung von OHMRAKEL42?
pub fn is_ohm_document(doc: Option<&Value>) -> bool {
    let has = |key| id_text(doc.and_then(|d| d.get(key))).to_lowercase().contains("ohmrakel42");
    has("id") || has("comment")
}

// ── Schreiben ────────────────────────────────────────────────────────────────

fn opt(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// Kurve über die C-Rate aus `[[c, η], …]` (mindestens zwei Punkte), sonst die feste Zahl.
fn power_curve(points: Option<&Value>, eta: Option<&Value>) -> Value {
    match points.and_then(Value::as_array).filter(|p| p.len() >= 2) {
        Some(p) => json!({
            "c_rate": p.iter().map(|x| opt(x.get(0))).collect::<Vec<_>>(),
            "efficiency": p.iter().map(|x| opt(x.get(1))).collect::<Vec<_>>(),
            "interpolation": "linear",
            "out_of_range_behavior": "clamp_to_nearest",
        }),
        None => flat_curve(eta),
    }
}

fn flat_curve(eta: Option<&Value>) -> Value {
    let e = opt(eta);
    json!({"c_rate": [0, 1], "efficiency": [e.clone(), e], "interpolation": "linear", "out_of_range_behavior": "clamp_to_nearest"})
}

/// Entladeleistung eines Geräts; ohne eigenes Feld (E-Autos) wie die Ladeleistung.
fn discharge_power(dev: &Value) -> Option<&Value> {
    dev.get("max_discharge_power_w").or_else(|| dev.get("max_charge_power_w"))
}

/// Batterieprofil mit festen Wirkungsgraden und fester Leistung (Node `ohmBatteryProfile`).
pub fn ohm_battery_profile(dev: &Value, model: &str) -> Value {
    let grid = |w: Option<&Value>| {
        let p = num(to_number(w));
        json!({"values": [[p.clone(), p.clone()], [p.clone(), p]]})
    };
    json!({
        "schema_version": "1.1",
        "battery_model": model,
        "technical_min_soc_percent": 0,
        "technical_max_soc_percent": 100,
        "nominal_capacity_wh": null,
        "max_charge_power_w": null,
        "max_discharge_power_w": null,
        "charge_efficiency": power_curve(dev.get("charging_efficiency_curve"), dev.get("charging_efficiency")),
        "discharge_efficiency": power_curve(dev.get("discharging_efficiency_curve"), dev.get("discharging_efficiency")),
        "units": {"temperature": "degC", "soc": "percent", "limit": "W"},
        "interpolation": "bilinear",
        "out_of_range_behavior": "clamp_to_nearest",
        "axes": {"temperature_degC": [-50, 100], "soc_percent": [0, 100]},
        "charge_limit_crate": grid(dev.get("max_charge_power_w")),
        "discharge_limit_crate": grid(discharge_power(dev)),
        "hard_cutoffs": {
            "charge_allowed_below_degC": -50, "charge_allowed_above_degC": 100,
            "discharge_allowed_below_degC": -50, "discharge_allowed_above_degC": 100,
        },
    })
}

/// Wechselrichterprofil: gemessene Kurve oder fester Wert (Node `ohmInverterProfile`).
pub fn ohm_inverter_profile(inv: &Value) -> Value {
    let eff = opt(inv.get("dc_to_ac_efficiency"));
    let points: Vec<Value> = match inv.get("dc_to_ac_efficiency_curve").and_then(Value::as_array) {
        Some(c) if c.len() >= 2 => c.clone(),
        _ => vec![json!([0, eff.clone()]), json!([1, eff])],
    };
    let col = |i: usize| -> Vec<Value> { points.iter().map(|p| opt(p.get(i))).collect() };
    let ac = opt(inv.get("ac_to_dc_efficiency"));
    // Ladeseite wie die Entladeseite: gemessene (oder gespiegelte) Kurve, sonst die feste Zahl.
    let ac_points: Vec<Value> = match inv.get("ac_to_dc_efficiency_curve").and_then(Value::as_array) {
        Some(c) if c.len() >= 2 => c.clone(),
        _ => vec![json!([0, ac.clone()]), json!([1, ac])],
    };
    let ac_col = |i: usize| -> Vec<Value> { ac_points.iter().map(|p| opt(p.get(i))).collect() };
    json!({
        "schema_version": "1.0",
        "inverter_model": "DVhub",
        "nominal_power_w": null,
        "max_ac_charge_power_w": null,
        "power_derating": null,
        "ac_charge_limits_total_charge": false,
        "dc_to_ac_efficiency": {"load_fraction": col(0), "efficiency": col(1)},
        "ac_to_dc_efficiency": {"load_fraction": ac_col(0), "efficiency": ac_col(1)},
    })
}

/// Wirkungsgrad der Profilkurve an einem Lastanteil (linear, außen gehalten; Node `curveValueAt`).
pub fn curve_value_at(profile_curve: &Value, x: f64) -> f64 {
    let xs = profile_curve.get("load_fraction").and_then(Value::as_array).cloned().unwrap_or_default();
    let ys = profile_curve.get("efficiency").and_then(Value::as_array).cloned().unwrap_or_default();
    let xn = |i: usize| to_number(xs.get(i));
    let yn = |i: usize| to_number(ys.get(i));
    if x <= xn(0) {
        return yn(0);
    }
    for i in 1..xs.len() {
        if x <= xn(i) {
            return yn(i - 1) + ((x - xn(i - 1)) / (xn(i) - xn(i - 1))) * (yn(i) - yn(i - 1));
        }
    }
    if ys.is_empty() { f64::NAN } else { yn(ys.len() - 1) }
}

fn put(m: &mut Map<String, Value>, key: &str, v: Option<&Value>) {
    if let Some(v) = v {
        m.insert(key.to_string(), v.clone());
    }
}

fn storage_device(dev: &Value, profile: &str) -> Map<String, Value> {
    let mut adj = Map::new();
    adj.insert("nominal_capacity_wh".into(), num(round(to_number(dev.get("capacity_wh")))));
    put(&mut adj, "max_charge_power_w", dev.get("max_charge_power_w"));
    put(&mut adj, "max_discharge_power_w", discharge_power(dev));
    let mut out = Map::new();
    put(&mut out, "device_id", dev.get("device_id"));
    out.insert("battery_profile".into(), json!(profile));
    out.insert("profile_adjustment".into(), Value::Object(adj));
    put(&mut out, "min_charge_power_w", dev.get("min_charge_power_w"));
    put(&mut out, "charge_rates", dev.get("charge_rates"));
    // OHM kennt die Grenzen nur als ganze Prozent (Python `batterysettings.py`: `int`). Eine Kommazahl (`maxSocPct` 85,5)
    // ginge sonst verloren (Standard 100) und der Abgleich schlüge dauerhaft fehl. Es wird nach innen gerundet: die
    // Untergrenze auf, die Obergrenze ab, damit der gewählte Bereich nie überschritten wird.
    put(&mut out, "min_soc_percentage", whole_pct(dev.get("min_soc_percentage"), true).as_ref());
    put(&mut out, "max_soc_percentage", whole_pct(dev.get("max_soc_percentage"), false).as_ref());
    out
}

/// Ganze Prozent für OHM: Kommazahlen nach innen runden (`up` = aufrunden), alles andere unverändert.
fn whole_pct(v: Option<&Value>, up: bool) -> Option<Value> {
    let v = v?;
    match v.as_f64().filter(|x| x.is_finite() && x.fract() != 0.0) {
        Some(x) => Some(num(if up { x.ceil() } else { x.floor() })),
        None => Some(v.clone()),
    }
}

/// Eingaben von Node `buildOhmDeviceTasks` (Gerätewerte wie DVhub sie für EOS 0.4 baut).
pub struct OhmDeviceInput<'a> {
    pub batteries: &'a [Value],
    pub inverters: &'a [Value],
    pub vehicles: Option<&'a [Value]>,
    /// Fertiger Schalter Direktvermarktung (Spot-Vergütung UND keine Netzstrom-Sperre).
    pub direct_marketing: Option<&'a Value>,
    /// Einspeisegrenze am Netzanschluss, 0 = keine.
    pub export_limit_w: f64,
    /// Zusatz-Felder für den Akku: Reserve (A-P09-2, [`ohm_reserve_fields`]), `adapter_supports_pv_charge_limit` (#1692), Einspeise-Stufen (A-P09-59).
    pub reserve: Option<Map<String, Value>>,
}

fn profile_task(kind: &str, name: &str, body: Value) -> Map<String, Value> {
    let mut t = Map::new();
    t.insert("section".into(), json!(format!("profile/{kind}/{name}")));
    t.insert("path".into(), json!(format!("/v1/profile/{kind}/{name}")));
    t.insert("body".into(), body);
    t
}

fn task(section: &str, body: Value) -> Map<String, Value> {
    let mut t = Map::new();
    t.insert("section".into(), json!(section));
    t.insert("body".into(), body);
    t
}

/// Gerätewerte auf OHM abbilden (Node `buildOhmDeviceTasks`); Ergebnis `{tasks: [...]}`.
pub fn build_ohm_device_tasks(input: &OhmDeviceInput<'_>) -> Value {
    let null = Value::Null;
    let battery = input.batteries.first().unwrap_or(&null);
    let inverter = input.inverters.first().unwrap_or(&null);
    let ac_charge_w = crate::jsv::min(to_number(inverter.get("max_ac_charge_power_w")), to_number(inverter.get("max_power_w")));
    let mut battery_body = storage_device(battery, OHM_BATTERY_PROFILE);
    put(&mut battery_body, "levelized_cost_of_storage_amt_kwh", battery.get("levelized_cost_of_storage_kwh"));
    battery_body.insert("grid_export_rates".into(), json!(OHM_GRID_EXPORT_RATES));
    battery_body.insert("pv_charge_switchable".into(), json!(input.direct_marketing == Some(&Value::Bool(true))));
    battery_body.insert("adapter_supports_discharge_limit".into(), json!(false));
    // Ohne Intervall plant EOS keine periodische Vollladung (T16-4): DVhub hat dafür keine Einstellung und merkt sich die
    // letzte Vollladung nicht. Die folgenden Werte gelten erst mit einem Intervall, das jemand direkt in EOS setzt.
    battery_body.insert("full_charge_soc_percentage".into(), json!(100));
    battery_body.insert("full_charge_allow_grid".into(), json!(false));
    if let Some(Value::Object(adj)) = battery_body.get_mut("profile_adjustment") {
        adj.insert("full_charge_detect_percentage".into(), json!(99));
    }
    if let Some(reserve) = &input.reserve {
        for (k, v) in reserve {
            battery_body.insert(k.clone(), v.clone());
        }
    }
    let mut inverter_adj = Map::new();
    put(&mut inverter_adj, "nominal_power_w", inverter.get("max_power_w"));
    inverter_adj.insert("max_ac_charge_power_w".into(), num(ac_charge_w));
    let mut inverter_body = Map::new();
    put(&mut inverter_body, "device_id", inverter.get("device_id"));
    inverter_body.insert("inverter_profile".into(), json!(OHM_INVERTER_PROFILE));
    inverter_body.insert("profile_adjustment".into(), Value::Object(inverter_adj));
    inverter_body.insert(
        "dc_to_ac_efficiency_reference_load_fraction".into(),
        match inverter.get("dc_to_ac_efficiency_reference_load_fraction") {
            None | Some(Value::Null) => json!(DEFAULT_REFERENCE_FRACTION),
            Some(v) => v.clone(),
        },
    );
    put(&mut inverter_body, "battery_id", inverter.get("battery_id"));
    let key = |dev: &Value| to_js_string(dev.get("device_id").or(Some(&Value::Null)));
    let import_limit = match inverter.get("max_grid_import_power_w") {
        None | Some(Value::Null) => json!(EOS_GRID_IMPORT_OFF_W as i64),
        Some(v) => v.clone(),
    };
    let mut tasks = vec![
        profile_task("battery", OHM_BATTERY_PROFILE, ohm_battery_profile(battery, "DVhub")),
        profile_task("inverter", OHM_INVERTER_PROFILE, ohm_inverter_profile(inverter)),
        task("devices/max_batteries", json!(input.batteries.len())),
        task("devices/max_inverters", json!(input.inverters.len())),
        task("devices/grid_connection/import_limit_w", import_limit),
        task("devices/grid_connection/import_limit_penalty_eur_per_kwh", num(OHM_IMPORT_LIMIT_PENALTY)),
        task("devices/grid_connection/export_limit_w", if input.export_limit_w > 0.0 { num(input.export_limit_w) } else { Value::Null }),
        task("devices/batteries", json!({ key(battery): Value::Object(battery_body) })),
        task("devices/inverters", json!({ key(inverter): Value::Object(inverter_body) })),
    ];
    match input.vehicles.filter(|v| !v.is_empty()) {
        Some(vehicles) => {
            // Je Auto ein Profil (Leistung und Wirkungsgrad stehen im Profil) und ein Gerät; EOS bekommt die Anzahl.
            let mut bodies = Map::new();
            let mut profiles = Vec::new();
            for ev in vehicles {
                let mut p = profile_task("battery", &vehicle_profile_name(ev), ohm_battery_profile(ev, "DVhub E-Auto"));
                p.insert("evRegister".into(), json!(true));
                profiles.push(p);
                if let Value::Object(b) = ohm_vehicle_body(ev) {
                    bodies.extend(b);
                }
            }
            let mut m = task("devices/max_electric_vehicles", json!(vehicles.len()));
            m.insert("evRegister".into(), json!(true));
            let mut e = task("devices/electric_vehicles", Value::Object(bodies));
            e.insert("evRegister".into(), json!(true));
            tasks.extend(profiles);
            tasks.extend([m, e]);
        }
        None => {
            tasks.push(task("devices/max_electric_vehicles", json!(0)));
            tasks.push(task("devices/electric_vehicles", json!({})));
        }
    }
    json!({"tasks": tasks.into_iter().map(Value::Object).collect::<Vec<_>>()})
}

/// Profilname eines Autos: das erste (`ev11`) wie bisher, weitere mit ihrer Kennung (eigene Leistung und Wirkungsgrade).
pub fn vehicle_profile_name(ev: &Value) -> String {
    match ev.get("device_id").and_then(Value::as_str) {
        Some(id) if is_extra_car_id(id) => format!("{OHM_VEHICLE_PROFILE}-{id}"),
        _ => OHM_VEHICLE_PROFILE.to_string(),
    }
}

/// Kennung eines weiteren Autos (`ev2<Ladepunkt>`, z. B. `ev22`, Plan MEHRERE-AUTOS.md); jede andere Kennung ist das erste
/// Auto. Nur Ziffern nach `ev`, damit die Spaltenerkennung (`/(^|_)ev\d*_/`) sie weiter als Auto-Spalte kennt.
pub fn is_extra_car_id(id: &str) -> bool {
    id.strip_prefix("ev2")
        .is_some_and(|lp| !lp.is_empty() && lp.bytes().all(|b| b.is_ascii_digit()) && !lp.trim_start_matches('0').is_empty())
}

/// Fahrzeug für OHM (Node `ohmVehicleBody`).
pub fn ohm_vehicle_body(ev: &Value) -> Value {
    let mut body = storage_device(ev, &vehicle_profile_name(ev));
    for key in ["min_soc_deadline_datetime", EOS_EV_CHARGE_START_FIELD, EOS_EV_SOC_VALUE_FIELD] {
        put(&mut body, key, ev.get(key));
    }
    json!({ to_js_string(ev.get("device_id").or(Some(&Value::Null))): Value::Object(body) })
}

/// Planbare Haushaltsgeräte: OHM nimmt nur ganze Wh an (Node `ohmHomeAppliances`).
pub fn ohm_home_appliances(map: &Value) -> Value {
    let Some(m) = map.as_object() else { return json!({}) };
    Value::Object(
        m.iter()
            .map(|(id, dev)| {
                let mut d = dev.as_object().cloned().unwrap_or_default();
                d.insert("consumption_wh".into(), num(crate::jsv::max(1.0, round(to_number(dev.get("consumption_wh"))))));
                (id.clone(), Value::Object(d))
            })
            .collect(),
    )
}

/// Raster, Restwert, Strafen unter `optimization` (Node `buildOhmOptimizationTasks`).
pub fn build_ohm_optimization_tasks(interval_sec: &Value, tail_hours: &Value) -> Vec<Value> {
    optimization_tasks_with_reserve(interval_sec, tail_hours, None)
}

pub(crate) fn optimization_tasks_with_reserve(interval_sec: &Value, tail_hours: &Value, value_ct: Option<f64>) -> Vec<Value> {
    let mut penalties = ohm_penalties();
    if let Some(ct) = value_ct {
        penalties["battery_reserve_value"] = json!(ct / 100.0);
    }
    vec![
        json!({"section": "optimization/interval_sec", "body": interval_sec}),
        json!({"section": "optimization/terminal_value_mode", "body": "AUTO"}),
        json!({"section": "optimization/terminal_value_window_hours", "body": 24}),
        json!({"section": "optimization/measurement_max_age_seconds", "body": 300}),
        json!({"section": "optimization/penalties", "body": penalties}),
        json!({"section": "optimization/tail_horizon_hours", "body": tail_hours}),
    ]
}

/// Config-Pfad des Steuerzeitraums bzw. Schwanzes je Fassung (Node `eosHorizonPath`).
pub fn eos_horizon_path(state: Option<&Value>, key: &str) -> String {
    if is_ohm_state(state) { format!("/v1/config/optimization/{key}") } else { format!("/v1/config/optimization/genetic/{key}") }
}

// ── Reserve (Zusatz A-P09-2) ───────────────────────────────────────────────────

/// `HH:MM` → Minuten nach Mitternacht.
fn hhmm(v: Option<&Value>) -> Option<i64> {
    let s = v?.as_str()?.trim();
    let (h, m) = s.split_once(':')?;
    let (h, m): (i64, i64) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

const RESERVE_WINDOWS_KEY: &str = "reserve_soc_time_windows";

/// Reserve-Felder für den Akku aus der DVhub-Konfig (neu gegenüber Node, A-P09-2):
/// * `optimizer.eosReserveSocPct` (Zahl 0–100; fehlt/null/keine Zahl = keine Reserve) → `reserve_soc_percentage`
///   (ganze Zahl, in `[min_soc, max_soc]` des Akkus gehalten, sonst lehnt OHM die ganze Konfig ab).
/// * `optimizer.eosReserveWindows` (Liste `{start: "HH:MM", end: "HH:MM", dayOfWeek?, month?, date?, value?}`;
///   leer/fehlt = OHM-Standard 06:00–22:00 täglich) → `reserve_soc_time_windows: {windows: [{start_time, end_time,
///   day_of_week?, month?, date?, value?}]}`. `end` ≤ `start` heißt über Mitternacht (`00:00`–`00:00` = ganzer Tag);
///   ungültige Fenster fallen weg. `dayOfWeek` geht unverändert durch: OHM zählt **0 = Montag … 6 = Sonntag** (nicht JS
///   `getDay`) oder nimmt einen englischen Wochentagsnamen. `month` (1–12, je Fenster genau einer) und `date`
///   (`YYYY-MM-DD`) gelten wie der Wochentag für den Starttag. `value` ist der eigene Prozentwert des Fensters (gerundet
///   und in `[min_soc, max_soc]` gehalten wie der globale); ohne ihn gilt im Fenster `eosReserveSocPct`.
///   Vorrang (Kern `slot_percents`/`soft_windows`): je Zeitpunkt gilt nur das **erste** passende Fenster der Liste, auch
///   wenn ein späteres einen höheren Wert hätte; außerhalb aller Fenster gibt es keine Reserve.
/// * `optimizer.eosReserveMode`: `window` = feste Reserve, wie bisher ohne weiteres Feld; `load_margin` = Aufschlag auf die
///   Lastprognose vor jedem Fenster (EOS #1761, A-P09-52) → `reserve_mode: "load_margin"`; sonst weich (Vorgabe) →
///   `reserve_mode: "planning_floor"` (A-P09-46).
pub fn ohm_reserve_fields(cfg: Option<&Value>, battery: &Value) -> Option<Map<String, Value>> {
    let pct = fin(at(cfg, &["optimizer", "eosReserveSocPct"]))?;
    let lo = fin(battery.get("min_soc_percentage")).unwrap_or(0.0);
    let hi = fin(battery.get("max_soc_percentage")).unwrap_or(100.0);
    // Ganze Prozent in [min_soc, max_soc] des Akkus: OHM lehnt sonst die ganze Konfig ab. Gilt für den globalen Wert und
    // für den eigenen Wert jedes Fensters.
    let bounded = |p: f64| round(p.clamp(0.0, 100.0)).max(lo.ceil()).min(hi.floor());
    let pct = bounded(pct);
    let mut out = Map::new();
    out.insert("reserve_soc_percentage".into(), num(pct));
    match at(cfg, &["optimizer", "eosReserveMode"]).and_then(Value::as_str) {
        Some("window") => {}
        Some("load_margin") => {
            out.insert("reserve_mode".into(), json!("load_margin"));
        }
        _ => {
            out.insert("reserve_mode".into(), json!("planning_floor"));
        }
    }
    let windows: Vec<Value> = at(cfg, &["optimizer", "eosReserveWindows"])
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|w| {
                    let (s, e) = (hhmm(w.get("start"))?, hhmm(w.get("end"))?);
                    let mut o = Map::new();
                    o.insert("start_time".into(), json!(format!("{:02}:{:02}", s / 60, s % 60)));
                    // Ende als Uhrzeit (`end_time`, Dauer 0): OHM löst es am jeweiligen Ortstag auf, auch an
                    // Zeitumstellungstagen (eine feste Dauer verschöbe das Ende dort um eine Stunde).
                    o.insert("end_time".into(), json!(format!("{:02}:{:02}", e / 60, e % 60)));
                    if let Some(d @ (Value::Number(_) | Value::String(_))) = w.get("dayOfWeek") {
                        o.insert("day_of_week".into(), d.clone());
                    }
                    // Monat (1–12) und Datum (YYYY-MM-DD) gelten wie der Wochentag für den Starttag des Fensters.
                    if let Some(m @ (Value::Number(_) | Value::String(_))) = w.get("month") {
                        o.insert("month".into(), m.clone());
                    }
                    if let Some(d @ Value::String(_)) = w.get("date") {
                        o.insert("date".into(), d.clone());
                    }
                    // Eigener Prozentwert des Fensters; ohne ihn gilt im Fenster der globale Wert.
                    match w.get("value") {
                        None | Some(Value::Null) => {}
                        Some(v) => {
                            o.insert("value".into(), num(bounded(fin(Some(v))?)));
                        }
                    }
                    // Was der Kern ablehnen würde (z. B. `dayOfWeek: 7`), fällt als Fenster weg, statt später
                    // jeden Lauf scheitern zu lassen.
                    let o = Value::Object(o);
                    crate::ohm_engine::resolve::ReserveIn::windows(Some(&json!({"windows": [o.clone()]}))).ok()?;
                    Some(o)
                })
                .collect()
        })
        .unwrap_or_default();
    if !windows.is_empty() {
        out.insert("reserve_soc_time_windows".into(), json!({"windows": windows}));
    }
    Some(out)
}

/// Schlüssel des Solls für die Revision (`OhmConfigSync::set_ohm_tasks`): Erwartung, Profile und die Reserve-Fenster der
/// Akkus in ihrer Reihenfolge. Die Fenster werden nicht zurückgelesen ([`build_ohm_expectation`]), eine Änderung an ihnen
/// (Wert, Monat, Datum, Zeiten) muss aber einen Plan gegen das alte Ziel ungültig machen.
pub fn ohm_revision_key(tasks: &[Value]) -> String {
    let windows: Vec<Value> = body_of(tasks, "devices/batteries")
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(id, dev)| json!([id, dev.get(RESERVE_WINDOWS_KEY)])).collect())
        .unwrap_or_default();
    json!([Value::Array(build_ohm_expectation(tasks)), ohm_profile_tasks(tasks), windows]).to_string()
}

// ── Rücklesen ────────────────────────────────────────────────────────────────

fn planning_section(section: &str) -> bool {
    let first = section.split('/').next().unwrap_or("");
    (section.contains('/') && matches!(first, "optimization" | "feedintariff" | "elecprice" | "load" | "pvforecast"))
        || section.starts_with("devices/grid_connection/")
        || section.starts_with("devices/max_")
        || section == "ems/mode"
        || section == "general/timezone_override"
}

fn is_instant_key(key: &str) -> bool {
    key.ends_with("_datetime")
}

fn body_of<'a>(tasks: &'a [Value], section: &str) -> Option<&'a Value> {
    tasks.iter().find(|t| t.get("section").and_then(Value::as_str) == Some(section)).and_then(|t| t.get("body"))
}

fn entry(path: String, want: Value) -> Value {
    json!({"path": path, "want": want})
}

/// Soll nach dem Abgleich (Node `buildOhmExpectation`): `[{path, want}]`; fehlende Werte (`undefined`) als
/// `{"$undefined": true}` wie in den Node-Vektoren (gleiche Bedeutung: fehlt).
pub fn build_ohm_expectation(tasks: &[Value]) -> Vec<Value> {
    let undef = || json!({"$undefined": true});
    let mut out: Vec<Value> = Vec::new();
    fn sent(out: &mut Vec<Value>, path: &str, dev: &Value) {
        let Some(m) = dev.as_object() else { return };
        for (key, value) in m {
            if key == "profile_adjustment" {
                sent(out, &format!("{path}.{key}"), value);
            } else if key == RESERVE_WINDOWS_KEY {
                // Zusatz A-P09-2: ein Objekt verglich Node nie gleich (`want === got`), und wie OHM die Fenster
                // zurückmeldet, ist noch nicht an einem laufenden OHM geprüft. Die Fenster gehen deshalb nicht in die
                // Prüfung ein, nur `reserve_soc_percentage`.
            } else if is_instant_key(key) {
                out.push(entry(format!("{path}.{key}"), json!({"instant": value})));
            } else {
                out.push(entry(format!("{path}.{key}"), value.clone()));
            }
        }
    }
    for t in tasks {
        let section = t.get("section").and_then(Value::as_str).unwrap_or("");
        if planning_section(section) {
            let want = match t.get("body") {
                None => undef(),
                Some(v @ Value::Object(_)) => json!({"exact": v}),
                Some(v) => v.clone(),
            };
            out.push(entry(section.replace('/', "."), want));
        }
    }
    let ids = |out: &mut Vec<Value>, group: &str| -> Vec<(String, Value)> {
        let map = body_of(tasks, &format!("devices/{group}")).and_then(Value::as_object).cloned().unwrap_or_default();
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        out.push(entry(format!("devices.{group}"), json!({"deviceIds": keys})));
        map.iter()
            .map(|(id, dev)| {
                let p = format!("devices.{group}.{id}");
                sent(out, &p, dev);
                (p, dev.clone())
            })
            .collect()
    };
    let storage = |out: &mut Vec<Value>, p: &str, dev: &Value| {
        for key in ["nominal_capacity_wh", "max_charge_power_w", "max_discharge_power_w"] {
            out.push(entry(format!("{p}.effective_{key}"), at(Some(dev), &["profile_adjustment", key]).cloned().unwrap_or_else(undef)));
        }
        out.push(entry(format!("{p}.effective_min_soc_percentage"), dev.get("min_soc_percentage").cloned().unwrap_or_else(undef)));
        out.push(entry(format!("{p}.effective_max_soc_percentage"), dev.get("max_soc_percentage").cloned().unwrap_or_else(undef)));
    };
    let first_eff = |v: Option<&Value>, curve: &str| at(v, &[curve, "efficiency", "0"]).cloned().unwrap_or_else(undef);
    for (p, dev) in ids(&mut out, "batteries") {
        storage(&mut out, &p, &dev);
        let profile = body_of(tasks, &format!("profile/battery/{OHM_BATTERY_PROFILE}"));
        // OHM liest den Wirkungsgrad bei der höchsten Lade- bzw. Entladeleistung (C-Rate = Leistung / Kapazität) aus der
        // Kurve; bei einer festen Zahl ist das ihr erster Wert.
        let capacity = to_number(at(Some(&dev), &["profile_adjustment", "nominal_capacity_wh"]));
        let at_power = |curve: &str, key: &str| -> Value {
            let power = to_number(at(Some(&dev), &["profile_adjustment", key]));
            let c = profile.and_then(|p| p.get(curve)).cloned().unwrap_or(Value::Null);
            if capacity > 0.0 && power > 0.0 {
                let xs = c.get("c_rate").and_then(Value::as_array).cloned().unwrap_or_default();
                let curve_json = json!({"load_fraction": xs, "efficiency": c.get("efficiency").cloned().unwrap_or(Value::Null)});
                num(curve_value_at(&curve_json, power / capacity))
            } else {
                first_eff(profile, curve)
            }
        };
        out.push(entry(format!("{p}.effective_charging_efficiency"), at_power("charge_efficiency", "max_charge_power_w")));
        out.push(entry(format!("{p}.effective_discharging_efficiency"), at_power("discharge_efficiency", "max_discharge_power_w")));
    }
    for (p, dev) in ids(&mut out, "inverters") {
        let profile = body_of(tasks, &format!("profile/inverter/{OHM_INVERTER_PROFILE}"));
        out.push(entry(
            format!("{p}.effective_max_ac_charge_power_w"),
            at(Some(&dev), &["profile_adjustment", "max_ac_charge_power_w"]).cloned().unwrap_or_else(undef),
        ));
        out.push(entry(
            format!("{p}.effective_max_power_w"),
            at(Some(&dev), &["profile_adjustment", "nominal_power_w"]).cloned().unwrap_or_else(undef),
        ));
        // OHM liest `ac_to_dc_efficiency` bei der Netzlade-Leistung (`max_ac_charge_power_w`, ohne sie bei Nennleistung)
        // aus der Kurve; bei einer festen Zahl ist das ihr erster Wert.
        let nominal = to_number(at(Some(&dev), &["profile_adjustment", "nominal_power_w"]));
        let max_ac = to_number(at(Some(&dev), &["profile_adjustment", "max_ac_charge_power_w"]));
        let ac_curve = profile.and_then(|p| p.get("ac_to_dc_efficiency")).cloned().unwrap_or(Value::Null);
        let ac_power = if max_ac > 0.0 { max_ac } else { nominal };
        let ac_eff = if nominal > 0.0 && ac_power.is_finite() {
            num(curve_value_at(&ac_curve, ac_power / nominal))
        } else {
            first_eff(profile, "ac_to_dc_efficiency")
        };
        out.push(entry(format!("{p}.effective_ac_to_dc_efficiency"), ac_eff));
        let curve = profile.and_then(|p| p.get("dc_to_ac_efficiency")).cloned().unwrap_or(Value::Null);
        let x = to_number(dev.get("dc_to_ac_efficiency_reference_load_fraction"));
        out.push(entry(format!("{p}.effective_dc_to_ac_efficiency"), num(curve_value_at(&curve, x))));
    }
    for (p, dev) in ids(&mut out, "electric_vehicles") {
        storage(&mut out, &p, &dev);
        if let Some(profile) = body_of(tasks, &format!("profile/battery/{OHM_VEHICLE_PROFILE}")) {
            out.push(entry(format!("{p}.effective_charging_efficiency"), first_eff(Some(profile), "charge_efficiency")));
        }
    }
    ids(&mut out, "home_appliances");
    out
}

/// Profile, die der Abgleich sendet (Node `ohmProfileTasks`).
pub fn ohm_profile_tasks(tasks: &[Value]) -> Vec<Value> {
    tasks
        .iter()
        .filter(|t| t.get("section").and_then(Value::as_str).is_some_and(|s| s.starts_with("profile/")))
        .map(|t| {
            let mut m = Map::new();
            for k in ["section", "path", "body"] {
                put(&mut m, k, t.get(k));
            }
            Value::Object(m)
        })
        .collect()
}

fn is_undef(v: Option<&Value>) -> bool {
    match v {
        None => true,
        Some(x) => x.as_object().is_some_and(|m| m.len() == 1 && m.get("$undefined") == Some(&Value::Bool(true))),
    }
}

/// Node `sameValue(want, got)`: fehlend, null und andere Typen sind nie gleich; Zahlen bis auf Rundung.
pub fn same_value(want: Option<&Value>, got: Option<&Value>) -> bool {
    let got = if is_undef(got) { None } else { got };
    if is_undef(want) {
        return false;
    }
    let want = want.expect("geprüft");
    if let Some(w) = fin(Some(want)) {
        return fin(got).is_some_and(|g| (w - g).abs() <= f64::max(1e-6, w.abs() * 1e-9));
    }
    if let Value::Array(ws) = want {
        return match got {
            Some(Value::Array(gs)) => gs.len() == ws.len() && ws.iter().zip(gs).all(|(w, g)| same_value(Some(w), Some(g))),
            _ => false,
        };
    }
    if let Value::Object(wm) = want {
        if let Some(Value::Array(ids)) = wm.get("deviceIds") {
            if got == Some(&Value::Null) && ids.is_empty() {
                return true;
            }
            return match got {
                Some(Value::Object(gm)) => {
                    let mut keys: Vec<Value> = gm.keys().map(|k| json!(k)).collect();
                    keys.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
                    same_value(Some(&Value::Array(ids.clone())), Some(&Value::Array(keys)))
                }
                _ => false,
            };
        }
        if let Some(Value::Object(exact)) = wm.get("exact") {
            return match got {
                Some(Value::Object(gm)) => gm.len() == exact.len() && exact.iter().all(|(k, w)| same_value(Some(w), gm.get(k))),
                _ => false,
            };
        }
        if wm.contains_key("instant") {
            let instant = wm.get("instant");
            if instant.is_none() || instant == Some(&Value::Null) || is_undef(instant) {
                return got == Some(&Value::Null);
            }
            let a = date_parse(instant);
            let b = date_parse(got.filter(|g| g.is_string()));
            return matches!((a, b), (Some(a), Some(b)) if (a - b).abs() < 1000);
        }
    }
    // `want === got` (Objekte nur bei gleicher Identität – zwei JSON-Objekte nie).
    match (want, got) {
        (Value::Object(_) | Value::Array(_), _) => false,
        (Value::Number(w), Some(Value::Number(g))) => w.as_f64() == g.as_f64(),
        (w, Some(g)) => w == g,
        (_, None) => false,
    }
}

/// Node `shown(v)`: was in einer Abweichung als Soll/Ist steht.
pub fn shown(v: Option<&Value>) -> Value {
    if is_undef(v) {
        return json!("fehlt");
    }
    let v = v.expect("geprüft");
    if let Value::Object(m) = v {
        if let Some(Value::Array(ids)) = m.get("deviceIds") {
            return Value::Array(ids.clone());
        }
        if m.contains_key("instant") {
            return m.get("instant").cloned().unwrap_or_else(|| json!({"$undefined": true}));
        }
        if let Some(Value::Object(exact)) = m.get("exact") {
            return Value::Array(exact.keys().map(|k| json!(k)).collect());
        }
        return Value::Array(m.keys().map(|k| json!(k)).collect());
    }
    v.clone()
}

fn mismatch(field: String, want: Value, got: Value) -> Value {
    json!({"field": field, "want": want, "got": got})
}

/// Gespeichertes Profil mit dem gesendeten vergleichen, jeden Wert einzeln (Node `verifyOhmProfile`).
pub fn verify_ohm_profile(task: &Value, got: Option<&Value>) -> Vec<Value> {
    let mut out = Vec::new();
    fn walk(out: &mut Vec<Value>, field: String, want: Option<&Value>, have: Option<&Value>) {
        if let Some(Value::Object(wm)) = want {
            match have {
                Some(Value::Object(hm)) => {
                    for (k, w) in wm {
                        walk(out, format!("{field}.{k}"), Some(w), hm.get(k));
                    }
                }
                _ => out.push(mismatch(field, json!("vorhanden"), shown(have))),
            }
        } else if !same_value(want, have) {
            out.push(mismatch(field, want.cloned().unwrap_or_else(|| json!({"$undefined": true})), shown(have)));
        }
    }
    let section = to_js_string(task.get("section").or(Some(&Value::Null)));
    walk(&mut out, section, task.get("body"), got);
    out
}

fn value_at<'a>(config: Option<&'a Value>, path: &str) -> Option<&'a Value> {
    let mut node = config?;
    for key in path.split('.') {
        node = node.as_object()?.get(key)?;
    }
    Some(node)
}

/// Zurückgelesene Konfig mit dem Soll vergleichen (Node `verifyOhmConfig`); leer = alles gilt.
pub fn verify_ohm_config(config: Option<&Value>, expectation: Option<&Value>, horizon_hours: Option<&Value>) -> Vec<Value> {
    let list = expectation.and_then(Value::as_array).filter(|l| !l.is_empty());
    let Some(list) = list else {
        return vec![mismatch("abgleich".into(), json!("abgeschlossen"), json!("fehlt"))];
    };
    let mut all: Vec<Value> = list.clone();
    if let Some(h) = fin(horizon_hours) {
        all.push(entry("optimization.horizon_hours".into(), num(h)));
    }
    let mut out = Vec::new();
    for e in &all {
        let path = to_js_string(e.get("path").or(Some(&Value::Null)));
        let want = e.get("want");
        let got = value_at(config, &path);
        if !same_value(want, got) {
            out.push(mismatch(path, shown(want), shown(got)));
        }
    }
    out
}

/// Eingaben von Node `verifyOhmSolution` (zweites Argument).
pub struct SolutionCheck<'a> {
    pub expectation: &'a [Value],
    pub soc: Option<&'a Value>,
    pub started_at: f64,
    pub done_at: f64,
    pub slack_ms: f64,
}

/// Werte, mit denen der Lauf wirklich gerechnet hat, mit dem Soll vergleichen (Node `verifyOhmSolution`).
/// Ergebnis `{mismatches, approved}`.
pub fn verify_ohm_solution(native: Option<&Value>, p: &SolutionCheck<'_>) -> Value {
    let Some(native) = native.filter(|n| n.is_object()) else {
        return json!({"mismatches": [mismatch("loesung".into(), json!("vorhanden"), json!("fehlt"))], "approved": null});
    };
    let mut bad: Vec<Value> = Vec::new();
    let want_of = |path: &str| -> Option<&Value> {
        p.expectation.iter().rev().find(|e| e.get("path").and_then(Value::as_str) == Some(path)).and_then(|e| e.get("want"))
    };
    let device_ids = |path: &str| -> Vec<String> {
        want_of(path)
            .and_then(|w| w.get("deviceIds"))
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|x| to_js_string(Some(x))).collect())
            .unwrap_or_default()
    };
    let check = |bad: &mut Vec<Value>, id: &str, key: &str, wanted: Option<&Value>| {
        let got = at(Some(native), &["storage_limits", id, key]);
        if !same_value(wanted, got) {
            solution_mismatch(
                bad,
                &format!("storage_limits.{id}.{key}"),
                wanted.cloned().unwrap_or_else(|| json!({"$undefined": true})),
                got,
            );
        }
    };
    let battery_ids = device_ids("devices.batteries");
    let vehicle_ids = device_ids("devices.electric_vehicles");
    let sorted = |key: &str| -> Value {
        let mut list: Vec<Value> = native.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        list.sort_by_key(|x| to_js_string(Some(x)));
        Value::Array(list)
    };
    let ids_value = |ids: &[String]| Value::Array(ids.iter().map(|s| json!(s)).collect());
    if !same_value(Some(&ids_value(&battery_ids)), Some(&sorted("battery_ids"))) {
        solution_mismatch(&mut bad, "battery_ids", ids_value(&battery_ids), native.get("battery_ids"));
    }
    if !same_value(Some(&ids_value(&vehicle_ids)), Some(&sorted("vehicle_ids"))) {
        solution_mismatch(&mut bad, "vehicle_ids", ids_value(&vehicle_ids), native.get("vehicle_ids"));
    }
    let eff = |group: &str, id: &str, key: &str| want_of(&format!("devices.{group}.{id}.effective_{key}")).cloned();
    let inverter_id = device_ids("devices.inverters").first().cloned().unwrap_or_else(|| "undefined".into());
    let mut max_grid_charge_dc_w: Option<f64> = None;
    for id in &battery_ids {
        for (k, e) in [
            ("capacity_wh", "nominal_capacity_wh"),
            ("min_soc_percentage", "min_soc_percentage"),
            ("max_charge_power_w", "max_charge_power_w"),
            ("max_discharge_power_w", "max_discharge_power_w"),
        ] {
            check(&mut bad, id, k, eff("batteries", id, e).as_ref());
        }
        let x = to_number(eff("inverters", &inverter_id, "max_ac_charge_power_w").as_ref())
            * to_number(eff("inverters", &inverter_id, "ac_to_dc_efficiency").as_ref());
        max_grid_charge_dc_w = Some(x);
        let want = if x.is_finite() { num(x) } else { json!({"$num": "NaN"}) };
        check(&mut bad, id, "max_grid_charge_power_dc_w", Some(&want));
    }
    for id in &vehicle_ids {
        check(&mut bad, id, "capacity_wh", eff("electric_vehicles", id, "nominal_capacity_wh").as_ref());
        check(&mut bad, id, "max_charge_power_w", eff("electric_vehicles", id, "max_charge_power_w").as_ref());
    }
    for id in battery_ids.iter().chain(&vehicle_ids) {
        let sent = p.soc.and_then(Value::as_object).and_then(|m| m.get(id.as_str()));
        if fin(sent).is_none() {
            solution_mismatch(&mut bad, &format!("storage_limits.{id}.initial_soc_percentage"), json!("mitgeschickter Ladestand"), sent);
        } else {
            check(&mut bad, id, "initial_soc_percentage", sent);
        }
    }
    let interval = want_of("optimization.interval_sec");
    if !same_value(interval, native.get("interval_seconds")) {
        solution_mismatch(
            &mut bad,
            "interval_seconds",
            interval.cloned().unwrap_or_else(|| json!({"$undefined": true})),
            native.get("interval_seconds"),
        );
    }
    for key in ["optimization_solution_id", "energy_management_plan_id"] {
        if !native.get(key).and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
            solution_mismatch(&mut bad, key, json!("Kennung"), native.get(key));
        }
    }
    let generated = date_parse(native.get("generated_at")).map(|x| x as f64);
    if !generated.is_some_and(|g| g >= p.started_at - p.slack_ms && g <= p.done_at + p.slack_ms) {
        solution_mismatch(&mut bad, "generated_at", json!("aus diesem Lauf"), native.get("generated_at"));
    }
    let start_ms = date_parse(native.get("start_datetime"));
    if start_ms.is_none() {
        solution_mismatch(&mut bad, "start_datetime", json!("Zeitpunkt"), native.get("start_datetime"));
    }
    let fraction = fin(native.get("first_slot_fraction"));
    if !fraction.is_some_and(|f| f > 0.0 && f <= 1.0) {
        solution_mismatch(&mut bad, "first_slot_fraction", json!("0 < Wert ≤ 1"), native.get("first_slot_fraction"));
    }
    let direct_marketing = want_of("feedintariff.direct_marketing_enabled") == Some(&Value::Bool(true));
    let battery_export = check_battery_controls(&mut bad, native, &battery_ids, direct_marketing, &want_of);
    if !bad.is_empty() {
        return json!({"mismatches": bad, "approved": null});
    }
    let warnings = solution_warnings(native);
    // Alle Autos (weitere Autos, Plan MEHRERE-AUTOS.md); `vehicle` bleibt das einzelne Auto wie bisher.
    let vehicles_info: Vec<Value> = vehicle_ids.iter().map(|id| vehicle_info(&want_of, id)).collect();
    let vehicle =
        if vehicle_ids.len() == 1 && !is_extra_car_id(&vehicle_ids[0]) { vehicle_info(&want_of, &vehicle_ids[0]) } else { Value::Null };
    let mut out = json!({
        "mismatches": [],
        "approved": {
            "solutionId": native.get("optimization_solution_id"),
            "planId": native.get("energy_management_plan_id"),
            "generatedAt": native.get("generated_at"),
            "startMs": start_ms,
            "firstSlotFraction": fraction.map(num),
            "vehicleIds": vehicle_ids,
            "maxGridChargeDcW": max_grid_charge_dc_w.map(num),
            "importLimitW": want_of("devices.grid_connection.import_limit_w").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
            "applianceIds": device_ids("devices.home_appliances"),
            "vehicle": vehicle,
            "directMarketing": direct_marketing,
            "batteryExport": battery_export,
            "terminalValue": derive_terminal_value(native.get("terminal_value")),
            "warnings": warnings,
        }
    });
    // Nur bei mehreren Autos (ein Auto: Ausgabe unverändert).
    if vehicle_ids.iter().any(|v| is_extra_car_id(v)) {
        out["approved"]["vehicles"] = Value::Array(vehicles_info);
    }
    out
}

/// Mismatch-Eintrag der Lösungsprüfung (Feld mit Vorsatz `loesung.`).
fn solution_mismatch(bad: &mut Vec<Value>, field: &str, want: Value, got: Option<&Value>) {
    bad.push(mismatch(format!("loesung.{field}"), want, shown(got)));
}

/// Höchstleistung und Ladestufen eines Autos aus dem Soll.
fn vehicle_info<'a>(want_of: &impl Fn(&str) -> Option<&'a Value>, id: &str) -> Value {
    json!({
        "id": id,
        "maxW": want_of(&format!("devices.electric_vehicles.{id}.profile_adjustment.max_charge_power_w")).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
        "rates": want_of(&format!("devices.electric_vehicles.{id}.charge_rates")).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null),
    })
}

/// Prüft die Steuerkurven des Akkus (Verkaufssperre, PV-Laden) und liefert, ob der Plan Akku-Verkauf vorsieht.
/// Fehlen die Exportkurven oder sind Werte nicht lesbar, gilt vorsichtig `true` (Verkauf möglich oder unbekannt).
fn check_battery_controls<'a>(
    bad: &mut Vec<Value>,
    native: &Value,
    battery_ids: &[String],
    direct_marketing: bool,
    want_of: &impl Fn(&str) -> Option<&'a Value>,
) -> bool {
    let series = |suffix: &str| -> Vec<Option<&Value>> {
        battery_ids.iter().map(|id| at(Some(native), &["controls", &format!("{id}{suffix}")])).collect()
    };
    let export_series = series("_export");
    let battery_export = export_series.is_empty()
        || export_series.iter().any(|s| match s.and_then(|s| s.as_array()) {
            Some(a) => a.iter().any(|v| fin(Some(v)).is_none_or(|x| x > 0.0)),
            None => true,
        });
    // Ohne Einspeise-Stufen (`allowGridDischarge` aus) darf der Akku ebenso wenig verkaufen wie ohne Direktvermarktung.
    let export_locked = !battery_ids.is_empty()
        && battery_ids
            .iter()
            .all(|id| want_of(&format!("devices.batteries.{id}.grid_export_rates")).and_then(Value::as_array).is_some_and(Vec::is_empty));
    if (!direct_marketing || export_locked) && battery_export {
        solution_mismatch(bad, "controls.battery_export", json!("kein Akku-Verkauf (Sperre)"), Some(&json!("Akku-Verkauf oder unbekannt")));
    }
    let pv_series = series("_pv_charge");
    // Kann der Akku eine PV-Ladegrenze ausführen (#1692), ist `*_pv_charge` ein Anteil der Ladeleistung (0 bis 1) und gehört zum Plan.
    let limitable = |id: &str| want_of(&format!("devices.batteries.{id}.adapter_supports_pv_charge_limit")) == Some(&Value::Bool(true));
    let pv_always_on = !pv_series.is_empty()
        && pv_series.iter().zip(battery_ids).all(|(s, id)| {
            if limitable(id) {
                return s
                    .and_then(|s| s.as_array())
                    .is_some_and(|a| a.iter().all(|v| fin(Some(v)).is_some_and(|x| (0.0..=1.0).contains(&x))));
            }
            // Ohne Fähigkeit ist ein Wert unter 1 eine ausdrückliche Obergrenze (#1692), die der Akku nicht ausführt: nur „an“ (1, in der
            // Toleranz des Planers) gilt als PV-Laden immer an.
            s.and_then(|s| s.as_array()).is_some_and(|a| a.iter().all(|v| fin(Some(v)).is_some_and(|x| x >= 1.0 - 1e-9)))
        });
    if !direct_marketing && !pv_always_on {
        solution_mismatch(bad, "controls.pv_charge", json!("PV-Laden immer an"), Some(&json!("abgeschaltet oder unbekannt")));
    }
    battery_export
}

/// Warnungen der Lösung als `{code, devices}` (Code leer, wenn keiner gesetzt ist).
fn solution_warnings(native: &Value) -> Vec<Value> {
    native
        .get("warnings")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|w| {
                    let code = match w.get("code") {
                        None | Some(Value::Null) => String::new(),
                        Some(c) => to_js_string(Some(c)),
                    };
                    let devices: Vec<Value> = w
                        .get("devices")
                        .and_then(Value::as_array)
                        .map(|d| d.iter().map(|x| json!(to_js_string(Some(x)))).collect())
                        .unwrap_or_default();
                    json!({"code": code, "devices": devices})
                })
                .collect()
        })
        .unwrap_or_default()
}

// ── Netzbezugsgrenze im Plan ─────────────────────────────────────────────────

const LIMIT_TOLERANCE_W: f64 = 1.0;

/// Auto im Slot: `max_w` = Leistung, mit der EOS gerechnet hat; `exec_w(r)` = was die Wallbox bei Anteil `r`
/// wirklich zieht; `rates` = gesendete Stufen.
#[derive(Clone, Copy)]
pub struct SlotEv<'a> {
    pub max_w: Option<&'a Value>,
    pub exec_w: Option<&'a dyn Fn(f64) -> f64>,
    pub rates: Option<&'a Value>,
}

/// Wirksame Netzbezugsgrenze (W): die strengere aus der des geprüften Laufs und der jetzt gültigen (Netzanschluss samt
/// Victron-Grenze, Peak Shaving; Node `ohmImportLimitW`). `None` = nicht sicher bekannt. `held` = Hysterese-Merker
/// der Victron-Grenze (Node `WeakMap` je Zustand). `peak_target`: Ziel des Peak-Shaving-Dienstes (Node
/// `ctx.peakShaving.eosTargetW(planCfg)`; `Err` = Dienst warf → `None` wie Node `catch`), `None` = aus der Konfig
/// rechnen (Node `eosPeakShavingTargetW(planCfg)`).
pub fn ohm_import_limit_w(
    state: Option<&Value>,
    plan_cfg: Option<&Value>,
    approved: Option<&Value>,
    now_ms: f64,
    peak_target: Option<Result<Option<f64>, ()>>,
    held: &mut Option<dvhub_control::grid_connection::VictronHeld>,
) -> Option<f64> {
    use dvhub_control::grid_connection::{VictronView, eos_grid_import_limit_w, victron_limit_extra};
    let approved_w = fin(approved.and_then(|a| a.get("importLimitW")))?;
    let target = match peak_target {
        Some(Ok(t)) => t,
        Some(Err(())) => return None,
        None => dvhub_control::peak_shaving::eos_peak_shaving_target_w(plan_cfg),
    };
    let mut input = victron_limit_extra(&VictronView::from_json(state), now_ms, plan_cfg, held).input();
    input.peak_shaving_target_w = target.filter(|w| w.is_finite() && *w > 0.0);
    let current = eos_grid_import_limit_w(plan_cfg, &input);
    current.is_finite().then(|| crate::jsv::min(approved_w, current))
}

/// Einen Slot auf die Grenze kürzen (Node `limitOhmSlot`); `None` = Slot hält die Grenze ein.
pub fn limit_ohm_slot(
    import_wh: f64,
    grid_charge_wh: f64,
    ev_factor: Option<f64>,
    ev: Option<&SlotEv<'_>>,
    hours: f64,
    limit_w: f64,
) -> Option<Value> {
    let tol_wh = LIMIT_TOLERANCE_W * hours;
    let limit_wh = limit_w * hours;
    let over_wh = import_wh - limit_wh;
    // Node `if (!(overWh > tolWh)) return null` (NaN = einhalten).
    if over_wh.partial_cmp(&tol_wh) != Some(std::cmp::Ordering::Greater) {
        return None;
    }
    let grid_charge_cut_wh = crate::jsv::min(crate::jsv::max(0.0, grid_charge_wh), over_wh);
    let rest_wh = over_wh - grid_charge_cut_wh;
    let mut factor = ev_factor;
    let mut ev_cut_wh: Option<f64> = Some(0.0);
    if let Some(evf) = ev_factor.filter(|f| rest_wh > tol_wh && *f != 0.0) {
        let rates: Option<Vec<f64>> = ev
            .and_then(|e| e.rates)
            .and_then(Value::as_array)
            .filter(|a| a.iter().all(|r| fin(Some(r)).is_some_and(|x| (0.0..=1.0).contains(&x))))
            .map(|a| a.iter().filter_map(|r| r.as_f64()).collect());
        let max_w = ev.and_then(|e| fin(e.max_w)).filter(|m| *m > 0.0);
        match (max_w, ev.and_then(|e| e.exec_w), rates) {
            (Some(max_w), Some(exec), Some(rates)) => {
                let planned_wh = evf * max_w * hours;
                let allowed_w = (planned_wh - rest_wh) / hours;
                let draw_w = |r: f64| crate::jsv::max(r * max_w, exec(r));
                let mut best = 0.0_f64;
                for r in rates {
                    if r > 0.0 && r < evf && draw_w(r) <= allowed_w + LIMIT_TOLERANCE_W {
                        best = best.max(r);
                    }
                }
                factor = Some(best);
                ev_cut_wh = Some(planned_wh - best * max_w * hours);
            }
            _ => {
                factor = None;
                ev_cut_wh = None;
            }
        }
    }
    let left_wh = crate::jsv::max(0.0, import_wh - grid_charge_cut_wh - ev_cut_wh.unwrap_or(0.0));
    let unresolved_wh = crate::jsv::max(0.0, left_wh - limit_wh);
    let ev_max = ev.and_then(|e| fin(e.max_w));
    let ev_left_w = match (factor, ev_max) {
        (Some(f), Some(m)) if f != 0.0 && !f.is_nan() => f * m + crate::jsv::max(0.0, limit_wh - left_wh) / hours,
        _ => 0.0,
    };
    Some(json!({
        "evLimitW": num(ev_left_w.floor()),
        "importWh": num(left_wh),
        "evFactor": factor.map(num),
        "evCutWh": ev_cut_wh.map(num),
        "gridChargeCutWh": num(grid_charge_cut_wh),
        "gridChargeLeftWh": num(crate::jsv::max(0.0, grid_charge_wh) - grid_charge_cut_wh),
        "unresolvedWh": num(if unresolved_wh > tol_wh { unresolved_wh } else { 0.0 }),
    }))
}

/// Ein weiteres Auto im Slot für die Kürzung auf die Netzbezugsgrenze.
pub struct CarSlot<'a> {
    pub factor: Option<f64>,
    pub ev: Option<SlotEv<'a>>,
}

/// Netzbezugsgrenze für die Summe aller Autos: erst die weiteren Autos kürzen (in der gegebenen Reihenfolge), dann das
/// erste, jeweils wie [`limit_ohm_slot`] mit dem noch offenen Rest. Ergebnis: das Ergebnis für das erste Auto (mit
/// aufsummierten Kürzungen) und die Anteile der weiteren Autos; `None` = der Slot hält die Grenze ein.
pub fn limit_ohm_slot_cars(
    import_wh: f64,
    grid_charge_wh: f64,
    extras: &[CarSlot<'_>],
    first_factor: Option<f64>,
    first_ev: Option<&SlotEv<'_>>,
    hours: f64,
    limit_w: f64,
) -> Option<(Value, Vec<Option<f64>>)> {
    let (mut import, mut grid_charge) = (import_wh, grid_charge_wh);
    let mut factors = Vec::new();
    let mut extra_cut: Option<f64> = Some(0.0);
    let mut grid_cut = 0.0;
    let mut any = false;
    for c in extras {
        match limit_ohm_slot(import, grid_charge, c.factor, c.ev.as_ref(), hours, limit_w) {
            None => factors.push(c.factor),
            Some(r) => {
                any = true;
                factors.push(fin(r.get("evFactor")));
                extra_cut = match (extra_cut, fin(r.get("evCutWh"))) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
                grid_cut += to_number(r.get("gridChargeCutWh"));
                import = to_number(r.get("importWh"));
                grid_charge = to_number(r.get("gridChargeLeftWh"));
            }
        }
    }
    let last = limit_ohm_slot(import, grid_charge, first_factor, first_ev, hours, limit_w);
    if !any && last.is_none() {
        return None;
    }
    let limit_wh = limit_w * hours;
    let mut out = last.unwrap_or_else(|| {
        let max = first_ev.and_then(|e| fin(e.max_w));
        let left = match (first_factor, max) {
            (Some(f), Some(m)) if f != 0.0 && !f.is_nan() => f * m + crate::jsv::max(0.0, limit_wh - import) / hours,
            _ => 0.0,
        };
        json!({"evLimitW": num(left.floor()), "importWh": num(import), "evFactor": first_factor.map(num), "evCutWh": 0,
               "gridChargeCutWh": 0, "gridChargeLeftWh": num(grid_charge), "unresolvedWh": 0})
    });
    out["evCutWh"] = match (fin(out.get("evCutWh")), extra_cut) {
        (Some(a), Some(b)) => num(a + b),
        _ => Value::Null,
    };
    out["gridChargeCutWh"] = num(to_number(out.get("gridChargeCutWh")) + grid_cut);
    Some((out, factors))
}

fn limited_num(r: &Value, key: &str) -> f64 {
    // `r.limited[key] || 0`
    let v = at(Some(r), &["limited", key]);
    let x = to_number(v);
    if v.is_none() || v == Some(&Value::Null) || x == 0.0 || x.is_nan() { 0.0 } else { x }
}

/// Kürzungen in noch offenen Slots für Anzeige und Log (Node `summarizeOhmImportLimit`), sonst `null`.
pub fn summarize_ohm_import_limit(
    rows: &[Value],
    limit_w: Option<&Value>,
    slot_ms: f64,
    vehicle: Option<&Value>,
    solution_id: Option<&Value>,
    now_ms: f64,
) -> Value {
    let is_limited = |r: &Value| crate::jsv::truthy(r.get("limited"));
    let sid = solution_id.cloned().unwrap_or(Value::Null);
    if limit_w == Some(&Value::Null) {
        return if crate::jsv::truthy(vehicle) || rows.iter().any(is_limited) {
            json!({"solutionId": sid, "limitW": null, "unknown": true, "evSlots": 0, "evCutKwh": 0, "gridChargeSlots": 0, "gridChargeCutKwh": 0, "unresolvedSlots": 0, "exportSlots": 0, "exportCutKwh": 0, "from": null, "until": null})
        } else {
            Value::Null
        };
    }
    let slot = if slot_ms > 0.0 { slot_ms } else { 0.0 };
    let open: Vec<&Value> =
        rows.iter().filter(|r| is_limited(r) && date_parse(r.get("ts_utc")).is_some_and(|t| t as f64 + slot > now_ms)).collect();
    if open.is_empty() {
        return Value::Null;
    }
    let kwh = |key: &str| round(open.iter().fold(0.0, |s, r| s + limited_num(r, key)) / 10.0) / 100.0;
    let lim = |r: &Value, key: &str| at(Some(r), &["limited", key]).cloned();
    let ev_rows: Vec<&&Value> =
        open.iter().filter(|r| !matches!(lim(r, "evCutWh"), Some(Value::Number(n)) if n.as_f64() == Some(0.0))).collect();
    let is_null = |v: Option<Value>| v == Some(Value::Null);
    let not_zero = |v: Option<Value>| !matches!(v, Some(Value::Number(n)) if n.as_f64() == Some(0.0));
    let gt0 = |v: Option<Value>| fin(v.as_ref()).is_some_and(|x| x > 0.0);
    let first = open[0].get("ts_utc").cloned().unwrap_or(Value::Null);
    let last = date_parse(open[open.len() - 1].get("ts_utc"));
    let until = last.map(|t| iso(t + slot as i64));
    let slots: Vec<Value> = open
        .iter()
        .take(24)
        .map(|r| {
            let mut m = Map::new();
            m.insert("ts".into(), r.get("ts_utc").cloned().unwrap_or(Value::Null));
            if let Some(Value::Object(l)) = r.get("limited") {
                for (k, v) in l {
                    m.insert(k.clone(), v.clone());
                }
            }
            // `{...r.limited, evFactor: r.evChargeFactor}`: fehlt evChargeFactor, fällt evFactor ganz weg (undefined).
            match r.get("evChargeFactor") {
                Some(v) => {
                    m.insert("evFactor".into(), v.clone());
                }
                None => {
                    m.remove("evFactor");
                }
            }
            Value::Object(m)
        })
        .collect();
    let mut out = json!({
        "solutionId": sid,
        "unknown": ev_rows.iter().any(|r| is_null(lim(r, "evCutWh"))),
        "evSlots": ev_rows.len(),
        "evCutKwh": num(kwh("evCutWh")),
        "gridChargeUnknown": open.iter().any(|r| is_null(lim(r, "gridChargeCutWh"))),
        "gridChargeSlots": open.iter().filter(|r| not_zero(lim(r, "gridChargeCutWh"))).count(),
        "gridChargeCutKwh": num(kwh("gridChargeCutWh")),
        "unresolvedSlots": open.iter().filter(|r| gt0(lim(r, "unresolvedWh"))).count(),
        "exportSlots": open.iter().filter(|r| gt0(lim(r, "exportCutWh"))).count(),
        "exportCutKwh": num(kwh("exportCutWh")),
        "from": first,
        "until": until,
        "slots": slots,
    });
    // `limitW` undefined fällt in JSON weg.
    if let Some(l) = limit_w {
        out["limitW"] = l.clone();
    }
    out
}

// ── Plan übernehmen ──────────────────────────────────────────────────────────

/// Muss diese Antwort freigegeben sein, bevor DVhub sie nutzt? (Node `needsOhmApproval`)
pub fn needs_ohm_approval(doc: Option<&Value>, state: Option<&Value>) -> bool {
    is_ohm_like_state(state) || is_ohm_document(doc)
}

/// Grund, warum DVhub diese Lösung bzw. diesen Plan NICHT übernimmt, sonst `None` (Node `ohmPlanRejection`).
/// `kind`: `solution` | `plan`; `locked` = Netzstrom-Sperre jetzt.
pub fn ohm_plan_rejection(doc: Option<&Value>, kind: &str, state: Option<&Value>, locked: bool) -> Option<Value> {
    let approved = at(state, &["optimizer", "eosOhm", "approved"]).filter(|a| crate::jsv::truthy(Some(a)));
    let id = doc.and_then(|d| d.get("id")).and_then(Value::as_str);
    let wanted = approved.and_then(|a| a.get(if kind == "plan" { "planId" } else { "solutionId" }));
    let ok = match (approved, id, wanted) {
        (Some(_), Some(id), Some(Value::String(w))) => id == w,
        _ => false,
    };
    if !ok {
        return Some(json!({"reason": "not_verified", "field": "abgleich"}));
    }
    if locked && approved.and_then(|a| a.get("batteryExport")) != Some(&Value::Bool(false)) {
        return Some(json!({"reason": "battery_export_locked", "field": "feedintariff.direct_marketing_enabled"}));
    }
    None
}

// ── Melden ───────────────────────────────────────────────────────────────────

/// Zahl wie `toLocaleString('de-DE', {minimumFractionDigits: d, maximumFractionDigits: d})`: Intl rundet die
/// kürzeste Dezimaldarstellung halb vom Nullpunkt weg (`halfExpand`), Tausenderpunkt, Dezimalkomma.
pub fn de_number(v: f64, digits: usize) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "NaN".into()
        } else if v > 0.0 {
            "∞".into()
        } else {
            "-∞".into()
        };
    }
    let shortest = format!("{}", v.abs());
    let (int, frac) = shortest.split_once('.').unwrap_or((shortest.as_str(), ""));
    let mut digits_all: Vec<u8> = int.bytes().map(|b| b - b'0').collect();
    let int_len = digits_all.len();
    let mut f: Vec<u8> = frac.bytes().map(|b| b - b'0').collect();
    let round_up = f.len() > digits && f[digits] >= 5;
    f.resize(digits.max(f.len()), 0);
    f.truncate(digits);
    digits_all.extend(f);
    if round_up {
        let mut i = digits_all.len();
        loop {
            if i == 0 {
                digits_all.insert(0, 1);
                break;
            }
            i -= 1;
            if digits_all[i] == 9 {
                digits_all[i] = 0;
            } else {
                digits_all[i] += 1;
                break;
            }
        }
    }
    let split = digits_all.len() - digits;
    let int_part: String = digits_all[..split].iter().map(|d| char::from(b'0' + d)).collect();
    let frac_part: String = digits_all[split..].iter().map(|d| char::from(b'0' + d)).collect();
    let _ = int_len;
    let mut grouped = String::new();
    for (i, c) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i).is_multiple_of(3) {
            grouped.push('.');
        }
        grouped.push(c);
    }
    let zero = digits_all.iter().all(|d| *d == 0);
    let mut out = String::new();
    if v < 0.0 && !zero {
        out.push('-');
    }
    out.push_str(&grouped);
    if digits > 0 {
        out.push(',');
        out.push_str(&frac_part);
    }
    out
}

fn limitation(field: &str, want: Value, effective: Value, text: String) -> Value {
    json!({"field": field, "want": want, "effective": effective, "text": text})
}

/// Optionen von Node `ohmLimitations` (zweites Argument).
pub struct LimitationInput<'a> {
    pub inverter: &'a Value,
    pub peak_shaving_target_w: Option<&'a Value>,
    pub triggers_runs: bool,
    pub ev: Option<&'a Value>,
    pub charge_start: bool,
    pub soc_value: bool,
}

/// Was OHM nicht abbilden kann, solange es die Anlage gerade betrifft (Node `ohmLimitations`).
pub fn ohm_limitations(cfg: Option<&Value>, p: &LimitationInput<'_>) -> Vec<Value> {
    let o = |k: &str| at(cfg, &["optimizer", k]);
    let mut out = Vec::new();
    let js = |v: f64| dvhub_config::js::number_to_string(v);
    if let Some(limit) = fin(p.inverter.get("max_grid_import_power_w")).filter(|l| *l < EOS_GRID_IMPORT_OFF_W) {
        out.push(limitation(
            "max_grid_import_power_w",
            num(limit),
            json!("nur Strafe"),
            format!(
                "Netzbezugsgrenze {} W: OHMRAKEL42 bestraft eine Überschreitung nur ({} €/kWh) und kürzt das Netzladen nicht selbst.",
                js(limit),
                js(OHM_IMPORT_LIMIT_PENALTY)
            ),
        ));
        out.push(limitation(
            "peak_shaving_threshold_w",
            num(limit),
            Value::Null,
            "Spitzen kappen, während der Plan den Akku hält: OHMRAKEL42 plant das nicht und liefert dafür keine Schwelle.".into(),
        ));
    }
    if let Some(t) = fin(p.peak_shaving_target_w) {
        out.push(limitation(
            "peak_shaving_target_w",
            num(t),
            Value::Null,
            "Peak Shaving: Das Ziel geht nur als Netzbezugsgrenze an OHMRAKEL42, ohne Schwelle im Plan.".into(),
        ));
    }
    let optimize_ev = o("eosOptimizeEv") == Some(&Value::Bool(true));
    if optimize_ev && !p.charge_start {
        out.push(limitation(
            "charge_start_datetime",
            json!("frühester Ladestart"),
            Value::Null,
            "E-Auto: OHMRAKEL42 kennt keinen frühesten Ladestart. DVhub meldet das Auto deshalb nur an, wenn es angesteckt ist (keine Vorplanung).".into(),
        ));
    }
    if optimize_ev && !p.soc_value {
        out.push(limitation(
            "soc_value_steps",
            json!("Wertstufen"),
            Value::Null,
            "E-Auto: OHMRAKEL42 kennt keine Wertstufen. Es plant nur bis zum Mindest-Ladestand, „günstig laden“ bis zum Max-Ladestand entfällt.".into(),
        ));
        let ev = p.ev.filter(|e| crate::jsv::truthy(Some(e)));
        if let (Some(min), Some(soc), Some(max)) =
            (fin(ev.and_then(|e| e.get("minSocPct"))), fin(ev.and_then(|e| e.get("socPct"))), fin(ev.and_then(|e| e.get("maxSocPct"))))
            && soc >= min
            && soc < max
        {
            {
                out.push(limitation(
                    "min_soc_percentage",
                    num(min),
                    num(soc),
                    format!(
                        "ACHTUNG E-Auto: Mit diesen Einstellungen lädt OHMRAKEL42 das Auto nicht günstig. Der Mindest-Ladestand ({} %) ist mit {} % schon erreicht; weiter bis {} % lädt es nur in Ausnahmefällen, z. B. bei negativem Strompreis.",
                        js(min),
                        js(soc),
                        js(max)
                    ),
                ));
            }
        }
    }
    let generations = to_number(o("eosGeneticGenerations"));
    if generations > 0.0 {
        out.push(limitation("generations", num(generations), Value::Null, "Generationen: ohne Wirkung, OHMRAKEL42 sucht anders.".into()));
    }
    let cache = to_number(o("eosFitnessCacheMaxEntries"));
    if cache > 0.0 {
        out.push(limitation("fitness_cache_max_entries", num(cache), Value::Null, "Fitness-Cache: gibt es bei OHMRAKEL42 nicht.".into()));
    }
    if !p.triggers_runs {
        out.push(limitation(
            "eosStartAfterPreviousRun",
            json!(true),
            json!(false),
            "EOS-eigener Takt: Bei OHMRAKEL42 gibt es so keinen Plan, weil DVhub nur selbst angestoßene Läufe prüfen kann. Bitte die Einstellung ausschalten.".into(),
        ));
    }
    out
}

fn berlin_hhmm(ms: i64) -> String {
    let local = ms + crate::tz::offset_ms(ms, crate::tz::BERLIN);
    let minute = local.div_euclid(60_000).rem_euclid(1440);
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn import_limit_text(cut: &Value) -> String {
    if cut.get("limitW") == Some(&Value::Null) {
        return "Netzbezugsgrenze nicht sicher bekannt: Nach Plan lädt weder das E-Auto noch der Akku aus dem Netz.".into();
    }
    let n = |v: f64| de_number(v, 1);
    let f = |k: &str| to_number(cut.get(k));
    let slots = |c: f64| format!("{} {}", dvhub_config::js::number_to_string(c), if c == 1.0 { "Slot" } else { "Slots" });
    let time = |k: &str| date_parse(cut.get(k)).map_or_else(|| "Invalid Date".to_string(), berlin_hhmm);
    let head = format!(
        "EOS plant über der Netzbezugsgrenze ({} kW), DVhub kürzt zwischen {} und {}:",
        n(f("limitW") / 1000.0),
        time("from"),
        time("until")
    );
    let t = |k: &str| crate::jsv::truthy(cut.get(k));
    let mut parts: Vec<String> = Vec::new();
    if t("evSlots") {
        parts.push(format!(
            "E-Auto in {} ({} kWh weniger{}), es erreicht sein Ziel eventuell nicht",
            slots(f("evSlots")),
            n(f("evCutKwh")),
            if t("unknown") { ", teils Menge unbekannt" } else { "" }
        ));
    }
    if t("gridChargeSlots") {
        let amount = if t("gridChargeUnknown") {
            if f("gridChargeCutKwh") > 0.0 {
                format!("{} kWh weniger, teils Menge unbekannt", n(f("gridChargeCutKwh")))
            } else {
                "Menge unbekannt".into()
            }
        } else {
            format!("{} kWh weniger", n(f("gridChargeCutKwh")))
        };
        parts.push(format!("Netzladen des Akkus in {} ({amount})", slots(f("gridChargeSlots"))));
    }
    if t("exportSlots") {
        parts.push(format!(
            "Akku-Verkauf danach ausgesetzt ({} kWh in {}), bis EOS neu gerechnet hat",
            n(f("exportCutKwh")),
            slots(f("exportSlots"))
        ));
    }
    if t("unresolvedSlots") {
        parts.push(format!("in {} bleibt der geplante Bezug trotzdem darüber (z. B. Hauslast)", slots(f("unresolvedSlots"))));
    }
    format!("{head} {}.", parts.join("; "))
}

/// Text für Leitstand und Inspektor, bei OHM immer mit „(Beta)“; `null`, wenn kein OHM läuft (Node `ohmNotice`).
pub fn ohm_notice(state: Option<&Value>) -> Value {
    if !is_ohm_state(state) {
        return Value::Null;
    }
    let ohm = at(state, &["optimizer", "eosOhm"]).filter(|v| crate::jsv::truthy(Some(v)));
    let mut parts = vec!["EOS mit OHMRAKEL42 (Beta).".to_string()];
    let blocked = at(ohm, &["check", "ok"]) == Some(&Value::Bool(false));
    if blocked {
        let list: Vec<String> = at(ohm, &["check", "mismatches"])
            .and_then(Value::as_array)
            .map(|l| {
                l.iter()
                    .map(|m| {
                        format!(
                            "{} (Soll {}, Ist {})",
                            to_js_string(m.get("field")),
                            dvhub_config::js::stringify(m.get("want")),
                            dvhub_config::js::stringify(m.get("got"))
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let detail = if list.is_empty() {
            match at(ohm, &["check", "error"]).filter(|e| crate::jsv::truthy(Some(e))) {
                Some(e) => to_js_string(Some(e)),
                None => "unbekannt".into(),
            }
        } else {
            list.join("; ")
        };
        parts.push(format!("Kein neuer Plan, Werte in EOS stimmen nicht: {detail}."));
    }
    if at(ohm, &["rejected", "reason"]).and_then(Value::as_str) == Some("battery_export_locked") {
        parts.push("Plan mit Akku-Verkauf nicht übernommen (Netzstrom-Sperre, feedintariff.direct_marketing_enabled).".into());
    }
    let cut = at(ohm, &["importLimit"]).filter(|c| crate::jsv::truthy(Some(c)));
    if let Some(cut) = cut {
        parts.push(import_limit_text(cut));
    }
    let limits: Vec<&Value> = at(ohm, &["limitations"]).and_then(Value::as_array).map(|l| l.iter().collect()).unwrap_or_default();
    let is_min = |l: &&Value| l.get("field").and_then(Value::as_str) == Some("min_soc_percentage");
    let mut ordered = limits.clone();
    ordered.sort_by_key(|l| u8::from(!is_min(l)));
    if !limits.is_empty() {
        let texts: Vec<String> = ordered.iter().map(|l| to_js_string(l.get("text"))).collect();
        parts.push(format!("Nicht abbildbar: {}", texts.join(" ")));
    }
    let warn = cut.is_some() || limits.iter().any(is_min);
    json!({"text": parts.join(" "), "severity": if blocked { "error" } else if warn { "warn" } else { "info" }})
}
