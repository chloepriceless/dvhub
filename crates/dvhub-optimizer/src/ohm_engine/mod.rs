//! OHMRAKEL42 im Prozess (§8 Bauplan: „OHMRAKEL in Rust im Prozess als Standard, kein Python“).
//!
//! DVhub 1.0 sprach mit einem Python-EOS über REST. In 1.1 nimmt [`OhmEngine::handle`] genau diese Anfragen
//! (Methode, Pfad, Rumpf) an und rechnet im Prozess: Konfiguration, Profile, Prognosen und Messwerte wie EOS
//! (Ablage aus `eos_genetic::facade::store`), `POST /v1/optimize` löst die Dokumente mit [`resolve`] in die
//! Kern-Eingabe auf, der Rust-Kern (`eos-ohmrakel`) sucht den Plan, [`outcome`] baut Lösung, Plan und native Lösung.
//! So bleiben Abgleich, Prognose-Brücke, Lauf-Auslöser und Prüfungen der Node-Fassung unverändert anwendbar, und
//! „aufgezeichneter EOS-Austausch identisch aus Rust“ ist wörtlich prüfbar.
//!
//! | Anfrage | Verhalten |
//! |---|---|
//! | `GET /v1/health` | `{status:"alive", version, started_at, …}` |
//! | `GET /v1/config[/<pfad>]` | Vorgaben wie OHMRAKEL Release fab6332f + gesendete Werte |
//! | `PUT /v1/config/<pfad>` | Wert merken, Antwort: ganze Konfiguration (wie EOS) |
//! | `PUT/GET /v1/profile/<art>/<name>` | Profil merken / zeigen |
//! | `GET /v1/measurement/keys`, `PUT /v1/measurement/value` | `<id>-soc-factor` der Akkus und Fahrzeuge und der Vollladung-Zähler (`full_charge_completion == "measurement"`) |
//! | `PUT /v1/prediction/import/<Provider>`, `DELETE /v1/prediction/range`, `GET /v1/prediction/series` | Prognosen |
//! | `POST /v1/optimize` | Lauf; Fehler 503 `{detail}`; außerhalb der Teilmenge 501 `{detail, unsupported:true}` |
//! | `GET /v1/energy-management/{plan, optimization/solution, optimization/solution/OHMRAKEL42}` | letzter Lauf |

pub mod appliances;
mod aufwand;
pub mod heat_hold;
pub mod heatpump;
pub mod linalg;
pub mod outcome;
pub mod port;
pub mod presence;
pub mod resolve;
pub mod soft_reserve;
pub mod thermal;
mod vergleich;

use std::sync::{Mutex, MutexGuard};

use eos_genetic::facade::store::Store;
use eos_ohmrakel::kernel::problem::Plan;
use eos_ohmrakel::kernel::simulate::simulate;
use eos_ohmrakel::objective::Objective;
use eos_ohmrakel::search::actions::open_discharge;
use eos_ohmrakel::search::discharge_allowed::reserve_discharge_allowed;
use eos_ohmrakel::search::warmstart::shift_plan;
use serde_json::{Map, Value, json};

use crate::ohm_kernel::{KernelFailure, read_request, solve};
pub use outcome::Outputs;
// Presence-API des Anbieters `PresenceHistory`; produktiver Aufrufer ist `OhmEngine::resolve_with` (Verdrahtung
// des Anbieters wie Python `PresenceHistory.forecast_zone`), Begründung im Doku-Kommentar von [`presence::forecast_presence`].
pub use presence::{Absence, Correction, Estimate, Input, Sample, Settings, forecast_presence};
pub use resolve::{Resolve, Task};

/// Pfad der nativen Lösung.
pub const NATIVE_PATH: &str = "/v1/energy-management/optimization/solution/OHMRAKEL42";

/// Version, die die Fassade meldet (Python-Referenz + Rust).
pub const OHM_ENGINE_VERSION: &str = "0.3.0.dev2611151580227619+dvhub-rs";

/// Antwort einer Anfrage.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub status: u16,
    /// `None` = leerer Rumpf (Importe).
    pub body: Option<Value>,
}

impl Reply {
    fn json(status: u16, v: Value) -> Self {
        Reply { status, body: Some(v) }
    }
    fn detail(status: u16, msg: impl Into<String>) -> Self {
        Reply::json(status, json!({"detail": msg.into()}))
    }
}

/// Vorgaben der Konfiguration (Ausschnitt von OHMRAKEL fab6332f, ohne Pfade und Anbieter-Listen).
pub fn default_config() -> Value {
    json!({
        "general": {"latitude": 52.52, "longitude": 13.405, "timezone_override": null, "timezone": "Europe/Berlin"},
        "ems": {"startup_delay": 5.0, "interval": 300.0, "mode": "DISABLED", "notify_url": null},
        "devices": {"batteries": null, "max_batteries": 1, "electric_vehicles": null, "max_electric_vehicles": null,
                    "inverters": null, "max_inverters": null, "home_appliances": {}, "max_home_appliances": null,
                    "heat_sources": {}, "grid_connection": {"import_limit_w": null, "export_limit_w": null,
                    "import_limit_penalty_eur_per_kwh": 10.0}},
        "measurement": {"historic_hours": 17520},
        "optimization": {"interval_sec": 3600, "horizon_hours": 24, "measurement_max_age_seconds": 300,
                         "tail_horizon_hours": 48, "terminal_value_mode": "AUTO", "terminal_value_euro_per_kwh": 0.0,
                         "terminal_value_window_hours": 24,
                         "penalties": {"ev_soc_miss": 10, "ac_charge_break_even": 1.0, "battery_full_charge_miss": 10, "battery_reserve_miss": 10},
                         "search": {"time_budget_seconds": null, "effort": "NORMAL"}},
        "prediction": {"hours": 48, "historic_hours": 48},
        "feedintariff": {"direct_marketing_enabled": false, "provider": null},
        "elecprice": {"provider": null}, "load": {"provider": null}, "pvforecast": {"provider": null},
        "database": {"autosave_interval_sec": 10},
    })
}

fn set_path(tree: &mut Value, path: &str, value: Value) {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let Some((last, head)) = parts.split_last() else { return };
    let mut node = tree;
    for p in head {
        if !node.get(*p).is_some_and(Value::is_object) {
            if let Some(o) = node.as_object_mut() {
                o.insert((*p).to_string(), json!({}));
            } else {
                return;
            }
        }
        node = node.get_mut(*p).expect("eben angelegt");
    }
    if let Some(o) = node.as_object_mut() {
        o.insert((*last).to_string(), value);
    }
}

/// Prüfungen beim Schreiben, die Python-OHMRAKEL macht und DVhub treffen kann (A-P09-13: nur diese, nicht das ganze
/// pydantic-Modell). `Some(Text)` = 400.
fn validate_config(key: &str, body: &Value) -> Option<String> {
    if key != "devices/batteries" {
        return None;
    }
    for dev in body.as_object()?.values() {
        let n = |k: &str, d: f64| dev.get(k).and_then(Value::as_f64).unwrap_or(d);
        if let Some(r) = dev.get("reserve_soc_percentage").and_then(Value::as_f64)
            && (r < n("min_soc_percentage", 0.0) || r > n("max_soc_percentage", 100.0))
        {
            return Some(format!(
                "Error updating model: 1 validation error for DevicesCommonSettings\nbatteries.{}\n  Value error, reserve_soc_percentage must be between min_soc_percentage and max_soc_percentage",
                dev.get("device_id").and_then(Value::as_str).unwrap_or("?")
            ));
        }
    }
    None
}

/// Haushaltsgeräte: 48 h Rückblick der Planung plus Reserve (Zeitumstellung, Uhrabweichung).
const APPLIANCE_HISTORY_KEEP_MS: i64 = 72 * 3600 * 1000;

/// Wie lange die Meldungen der Wärme-Messkanäle gehalten werden: `state_history_hours` ist höchstens 168 h (7 Tage).
/// Anwesenheits-Bindungsschlüssel (`presence.zones.<fläche>.measurement_key`) halten länger: `PresenceHistory`
/// liest `presence.history_days` Tage (Python `prediction/presence.py:120` erlaubt 7–89, Vorgabe 56;
/// `forecast_zone`, presence.py:649–653, holt die Messwerte aus `now − history_days` bis `now + 1 s`).
const THERMAL_HISTORY_KEEP_MS: i64 = 8 * 24 * 3600 * 1000;

/// Obergrenze von `presence.history_days` in Python (presence.py:120: 7–89).
const PRESENCE_HISTORY_DAYS_MAX: i64 = 89;

/// Mess-Bindungsschlüssel der Anwesenheits-Zonen (`presence.zones.<fläche>.measurement_key`): deren Historie
/// muss für `PresenceHistory` die Tage von `presence.history_days` abdecken (siehe [`THERMAL_HISTORY_KEEP_MS`]).
fn presence_zone_keys(tree: &Value) -> Vec<String> {
    tree.pointer("/presence/zones")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|z| z.values())
        .filter_map(|b| b.get("measurement_key").and_then(Value::as_str))
        .filter(|k| !k.is_empty())
        .map(str::to_string)
        .collect()
}

/// Messkanäle der Wärmeplanung aus der Konfiguration: jeder `*measurement_key` der Zonen und Wärmequellen und alle
/// Schlüssel von `measurement.channels` (der Messspeicher kennt sonst nur Akku, Auto und Haushaltsgeräte).
fn thermal_keys_of(tree: &Value) -> Vec<String> {
    fn walk(v: &Value, out: &mut Vec<String>) {
        if let Some(o) = v.as_object() {
            for (k, x) in o {
                match x.as_str() {
                    Some(key) if k.ends_with("measurement_key") && !key.is_empty() => out.push(key.to_string()),
                    _ => walk(x, out),
                }
            }
        } else if let Some(a) = v.as_array() {
            a.iter().for_each(|x| walk(x, out));
        }
    }
    let mut keys = Vec::new();
    for path in ["/thermal/zones", "/devices/heat_sources"] {
        if let Some(v) = tree.pointer(path) {
            walk(v, &mut keys);
        }
    }
    if let Some(c) = tree.pointer("/measurement/channels").and_then(Value::as_object) {
        keys.extend(c.keys().cloned());
    }
    keys.sort();
    keys.dedup();
    keys
}

/// Ob der Dienst den Anwesenheits-Anbieter `PresenceHistory` an die Wärmeplanung hängt: nur wenn die
/// Konfiguration den Anbieter wählt (`presence.provider`, thermal.py:656) **und** mindestens eine Fläche einen
/// Messkanal mit Meldungen im Messspeicher hat. Ohne Daten bleibt `presence: None`, und die Wärmeplanung lehnt
/// den Lauf mit `Resolve::Unsupported` ab wie bisher (kein stiller Ersatz); Beleg: `tests/ohm_presence_dienst.rs`.
fn presence_provider_ready(tree: &Value, history: &std::collections::BTreeMap<String, std::collections::BTreeMap<i64, f64>>) -> bool {
    if tree.pointer("/presence/provider").and_then(Value::as_str) != Some("PresenceHistory") {
        return false;
    }
    tree.pointer("/presence/zones")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|z| z.values())
        .any(|b| b.get("measurement_key").and_then(Value::as_str).is_some_and(|k| history.get(k).is_some_and(|h| !h.is_empty())))
}

/// ISO-Zeitpunkt wie Python `PresenceAbsence.resolve` (presence.py:96–111): mit Versatz (`Z`/`+HH:MM`) exakt;
/// ohne Versatz ist die Wandzeit in der Ortszeit `tz` zu lesen – doppelte Uhrzeiten nehmen die frühere, eine
/// fehlende Uhrzeit schiebt nach vorn (wie `zones::local_to_utc_first`, dort für `general.timezone` berechnet).
fn iso_instant_ms(text: &str, tz: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let zoned = t.ends_with('Z') || t.ends_with('z') || t.find(['T', 't']).is_some_and(|i| t[i + 1..].contains(['+', '-']));
    if zoned {
        // Mit Versatz: `date_parse` rechnet den Versatz selbst heraus (exakt wie `Time.fromisoformat`).
        crate::jsdate::date_parse(t)
    } else {
        // Ohne Versatz ist die Wandzeit in der Ortszeit `tz` zu lesen: das angehängte "+00:00" macht die
        // Wandzeit zu einer UTC-Zahl ("local as UTC"), und `local_candidates` wendet den Versatz der Zone an
        // (doppelte Uhrzeit = die frühere, Lücke = nach vorn geschoben, wie `zones::local_to_utc_first`).
        let local = crate::jsdate::date_parse(&format!("{t}+00:00"))?;
        dvhub_types::zones::local_candidates(local, tz).first().copied()
    }
}

/// Konfig-Abwesenheiten der `presence`-Sektion wie Python `PresenceAbsence`/`forecast_zone`: `start`/`end` als
/// ISO-Zeit (mit Versatz exakt, naive Werte in `general.timezone` aufgelöst wie `PresenceAbsence.resolve`,
/// presence.py:96–111), `end` weglassen/`null` = „bis auf Widerruf“, `zone_ids` begrenzt den Eintrag auf
/// einzelne Anwesenheitsflächen (leer = alle, presence.py:663–670). Ungültige Einträge lassen den Lauf mit dem
/// Grund scheitern (Python lehnt die Configuration ab), statt sie still zu verwerfen.
fn configured_absences(presence_cfg: Option<&Value>, area: &str, tz: &str) -> Result<Vec<presence::Absence>, String> {
    let mut out = Vec::new();
    for item in presence_cfg.and_then(|c| c.pointer("/absences")).and_then(Value::as_array).into_iter().flatten() {
        let zone_ids: Vec<String> = item
            .get("zone_ids")
            .and_then(Value::as_array)
            .map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        if !zone_ids.is_empty() && !zone_ids.iter().any(|z| z == area) {
            continue;
        }
        let start_text = item
            .get("start")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("Presence absence without start (presence.absences): {item}"))?;
        let end_text = match item.get("end") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_str().ok_or_else(|| format!("Presence absence end is not ISO text: {item}"))?),
        };
        let start_ms = iso_instant_ms(start_text, tz).ok_or_else(|| format!("Presence absence start is not ISO: {start_text:?}"))?;
        let end_ms = match end_text {
            Some(t) => Some(iso_instant_ms(t, tz).ok_or_else(|| format!("Presence absence end is not ISO: {t:?}"))?),
            None => None,
        };
        if let Some(e) = end_ms
            && e <= start_ms
        {
            return Err(format!("Absence end must be after its start in the configured time zone ({start_text})"));
        }
        out.push(presence::Absence { start_s: start_ms.div_euclid(1000), end_s: end_ms.map(|e| e.div_euclid(1000)) });
    }
    Ok(out)
}

/// Warmstart des nächsten Laufs (`planner.WarmStart`).
#[derive(Clone)]
struct Warm {
    plan: Plan,
    start_s: i64,
    signature: (Vec<String>, Vec<String>, Vec<String>, usize, i64),
}

/// Merkzettel der weichen Reserve je Akku-Kennung (A-P09-46).
type SoftMemory = std::collections::BTreeMap<String, soft_reserve::Memory>;

#[derive(Default)]
struct State {
    store: Store,
    profiles: Map<String, Value>,
    warm: Option<Warm>,
    last: Option<Outputs>,
    /// Grund, warum der letzte Lauf die Teilmenge verlassen hat (→ GENETIC).
    last_unsupported: Option<String>,
    /// Alle Meldungen der Geräte-Messwerte (`<id>.cycles_completed`, `<id>.run_started_at`) und der
    /// Speicher-Kanäle mit Verlauf (`<id>-soc-factor`, Vollladung-Zähler): ms → Wert.
    history: std::collections::BTreeMap<String, std::collections::BTreeMap<i64, f64>>,
    /// Zeiten, in denen ein Auto nicht da ist: Auto-Kennung → Liste `[von_ms, bis_ms]`. Der Dienst setzt sie vor dem Lauf
    /// ([`OhmEngine::set_vehicle_away`]); die Auflösung macht daraus `vehicle_available` je Slot (wie EOS es vorsieht).
    vehicle_away: Map<String, Value>,
    /// DVhub-Dienst: nicht planbare Haushaltsgeräte fallen weg, statt den Lauf scheitern zu lassen (Standard aus = Python).
    drop_unplannable: bool,
    /// DVhub-Dienst: die Lösung nennt die Slots an der Reserve (`genetic_battery_reserve_hold_factor`, `<id>_discharge_allowed`) und gibt die PV-Ladegrenze
    /// zusätzlich in den Spalten des gestreckten Ladens aus (`<id>_pv_stretch_*`, Ausführungsweg im Regeltakt; Standard aus = Python).
    mark_reserve: bool,
    /// Merkzettel der weichen Reserve je Akku-Kennung (A-P09-46).
    soft_memory: SoftMemory,
}

/// Die In-Prozess-Fassung. `started_at` für die Neustart-Erkennung des Monitors.
pub struct OhmEngine {
    /// Nur kurz halten, nie während der Suche: async-Tasks (Regeltakt-Nachbarn, Status, E-Auto) greifen synchron darauf zu.
    state: Mutex<State>,
    /// Ein Lauf zur Zeit. Nimmt nur [`OhmEngine::optimize`].
    running: Mutex<()>,
    started_at: String,
    /// Mitschnitt für den EOS-Vergleich (`optimizer.eosCompareEnabled`, ab Werk aus).
    recorder: vergleich::Recorder,
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn query_pairs(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (eos_genetic::facade::http::percent_decode(k), eos_genetic::facade::http::percent_decode(v))
        })
        .collect()
}

impl OhmEngine {
    pub fn new(now_ms: i64) -> Self {
        OhmEngine {
            state: Mutex::new(State::default()),
            running: Mutex::new(()),
            started_at: crate::jsdate::iso(now_ms),
            recorder: vergleich::Recorder::default(),
        }
    }

    /// Wirksame Konfiguration: Vorgaben + gesendete Pfade (in Eingangsreihenfolge).
    /// Abwesenheiten der Autos für die nächsten Läufe (leer = alle Autos durchgehend da, wie bisher).
    /// Schaltet das Weglassen nicht planbarer Haushaltsgeräte ein (nur der DVhub-Dienst; Aufnahmen-Vergleiche bleiben aus).
    pub fn set_drop_unplannable_appliances(&self, on: bool) {
        lock(&self.state).drop_unplannable = on;
    }

    /// Nimmt die Slots an der Reserve und die Ausführungsspalten der PV-Ladegrenze in die Lösung auf (nur der DVhub-Dienst, A-P09-43).
    pub fn set_mark_reserve(&self, on: bool) {
        lock(&self.state).mark_reserve = on;
    }

    /// Das Gerät unter dieser Kennung wurde ersetzt: Läufe und Zähler des alten gelten für das neue nicht (A-P09-44).
    pub fn forget_appliance(&self, eos_id: &str) {
        let mut st = lock(&self.state);
        for key in ["cycles_completed", "run_started_at"].map(|k| format!("{eos_id}.{k}")) {
            st.history.remove(&key);
            st.store.measurements.remove(&key);
        }
    }

    /// Mitschnitt für den EOS-Vergleich an oder aus; aus verwirft auch das gehaltene Paket.
    pub fn set_compare(&self, on: bool) {
        self.recorder.set_on(on);
    }

    /// Paket des letzten Laufs für `GET /api/eos/vergleichspaket`; `None` = aus oder noch kein Lauf seit dem Einschalten.
    /// `known`: Kennung, die der Aufrufer schon hat (dann nur Kennung und Ergebnis).
    pub fn compare_packet(&self, known: Option<&str>) -> Option<Value> {
        self.recorder.packet(known)
    }

    pub fn set_vehicle_away(&self, away: Map<String, Value>) {
        lock(&self.state).vehicle_away = away;
    }

    pub fn effective_config(&self) -> Value {
        let st = lock(&self.state);
        Self::tree_with(&st.store, &st.profiles)
    }

    fn tree_with(store: &Store, profiles: &Map<String, Value>) -> Value {
        let mut t = Self::tree(store);
        for (group, vehicle) in [("batteries", Some(false)), ("electric_vehicles", Some(true)), ("inverters", None)] {
            let Some(devs) = t.pointer_mut(&format!("/devices/{group}")).and_then(Value::as_object_mut) else { continue };
            for dev in devs.values_mut() {
                let fields = match vehicle {
                    Some(v) => resolve::effective_storage_fields(dev, profiles, v),
                    None => resolve::effective_inverter_fields(dev, profiles),
                };
                if let Some(o) = dev.as_object_mut() {
                    o.extend(fields);
                }
            }
        }
        t
    }

    fn tree(store: &Store) -> Value {
        let mut t = default_config();
        for (k, v) in &store.config {
            set_path(&mut t, k, v.clone());
        }
        if let Some(tz) = t.pointer("/general/timezone_override").and_then(Value::as_str).map(str::to_string) {
            set_path(&mut t, "general/timezone", json!(tz));
        }
        t
    }

    /// Grund des letzten „nicht unterstützt“ (für den Wechsel auf GENETIC, A-P09-9/-12).
    pub fn last_unsupported(&self) -> Option<String> {
        lock(&self.state).last_unsupported.clone()
    }

    /// Eine Anfrage wie an das Python-EOS. `now_ms` = Uhr des Laufs.
    pub fn handle(&self, method: &str, url: &str, body: Option<Value>, now_ms: i64) -> Reply {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let q = query_pairs(query);
        let qv = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        match (method, path) {
            ("GET", "/v1/health") => Reply::json(
                200,
                json!({
                    "status": "alive", "pid": std::process::id(), "started_at": self.started_at, "version": OHM_ENGINE_VERSION,
                }),
            ),
            ("GET", "/v1/config") => Reply::json(200, self.effective_config()),
            ("PUT", "/v1/config/file") => Reply::json(200, json!({})),
            ("PUT", p) if p.starts_with("/v1/config/") => {
                let key = eos_genetic::facade::http::percent_decode(&p["/v1/config/".len()..]);
                let body = body.unwrap_or(Value::Null);
                if let Some(detail) = validate_config(&key, &body) {
                    return Reply::json(
                        400,
                        json!({"type": "about:blank", "title": "Error on update of configuration", "status": 400, "detail": detail}),
                    );
                }
                let mut st = lock(&self.state);
                let before = Self::appliance_keys_in(&Self::tree(&st.store));
                st.store.set_config(&key, body);
                // Meldungen entfernter Geräte bleiben nicht liegen (und fließen nicht in ein später gleichnamiges Gerät).
                if !before.is_empty() {
                    let after = Self::tree(&st.store);
                    let still: Vec<String> = Self::appliance_keys_in(&after);
                    let other = |k: &String| thermal_keys_of(&after).contains(k) || Self::storage_measurement_keys_in(&after).contains(k);
                    for k in before.iter().filter(|k| !still.contains(k) && !other(k)) {
                        st.history.remove(k);
                    }
                }
                Reply::json(200, Self::tree_with(&st.store, &st.profiles))
            }
            ("GET", p) if p.starts_with("/v1/config/") => {
                let key = eos_genetic::facade::http::percent_decode(&p["/v1/config/".len()..]);
                let t = self.effective_config();
                let parts: Vec<&str> = key.split('/').collect();
                match resolve::at(&t, &parts) {
                    Some(v) => Reply::json(200, v.clone()),
                    None if parts.iter().try_fold(&t, |n, p| n.get(*p)).is_some() => Reply::json(200, Value::Null),
                    None => Reply::detail(404, "unknown key"),
                }
            }
            ("PUT", p) if p.starts_with("/v1/profile/") => {
                let key = p["/v1/profile/".len()..].to_string();
                let v = body.unwrap_or(Value::Null);
                lock(&self.state).profiles.insert(key, v.clone());
                Reply::json(200, v)
            }
            ("GET", p) if p.starts_with("/v1/profile/") => match lock(&self.state).profiles.get(&p["/v1/profile/".len()..]) {
                Some(v) => Reply::json(200, v.clone()),
                None => Reply::detail(404, "unknown profile"),
            },
            ("GET", "/v1/measurement/keys") => Reply::json(200, json!(self.measurement_keys())),
            ("PUT", "/v1/measurement/value") => self.put_measurement_value(qv("key"), qv("value"), qv("datetime"), now_ms),
            ("PUT", p) if p.starts_with("/v1/prediction/import/") => {
                let provider = eos_genetic::facade::http::percent_decode(&p["/v1/prediction/import/".len()..]);
                match lock(&self.state).store.import_prediction(&provider, &body.unwrap_or(Value::Null), now_ms) {
                    Ok(_) => Reply { status: 200, body: None },
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("DELETE", "/v1/prediction/range") => {
                let parse = |k: &str| qv(k).map(|s| crate::jsdate::date_parse(&s).ok_or(()));
                let (Some(key), Ok(from), Ok(to)) = (qv("key"), parse("start_datetime").transpose(), parse("end_datetime").transpose())
                else {
                    return Reply::detail(400, "invalid range");
                };
                match lock(&self.state).store.delete_range(&key, from, to) {
                    Ok(v) => Reply::json(200, v),
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("GET", "/v1/prediction/series") => {
                let parse = |k: &str| qv(k).and_then(|s| crate::jsdate::date_parse(&s));
                let Some(key) = qv("key") else { return Reply::detail(400, "key required") };
                match lock(&self.state).store.series(&key, parse("start_datetime"), parse("end_datetime")) {
                    Ok(v) => Reply::json(200, v),
                    Err(e) => Reply::detail(e.status, e.detail),
                }
            }
            ("POST", "/v1/optimize") => self.optimize(body.unwrap_or(json!({})), now_ms),
            ("GET", "/v1/energy-management/plan") => match &lock(&self.state).last {
                Some(o) => Reply::json(200, o.plan.clone()),
                None => Reply::detail(404, "Did not find plan."),
            },
            ("GET", "/v1/energy-management/optimization/solution") => match &lock(&self.state).last {
                Some(o) => Reply::json(200, o.solution.clone()),
                None => Reply::detail(404, "Did not find optimization solution."),
            },
            ("GET", "/v1/energy-management/optimization/solution/OHMRAKEL42") => match &lock(&self.state).last {
                Some(o) => Reply::json(200, o.native.clone()),
                None => Reply::detail(404, "Did not find OHMRAKEL42 solution."),
            },
            ("GET", "/v1/energy-management/thermal-plan") => match &lock(&self.state).last {
                Some(o) => Reply::json(200, o.thermal_plans.clone()),
                None => Reply::detail(404, "Did not find thermal plans."),
            },
            _ => Reply::detail(404, "Not Found"),
        }
    }

    /// `PUT /v1/measurement/value`: ein Messwert (Schlüssel, endliche Zahl, Zeit); Verläufe von Geräten, Wärme und Speichern
    /// bleiben für die Planung stehen.
    fn put_measurement_value(&self, key: Option<String>, value: Option<String>, dt: Option<String>, now_ms: i64) -> Reply {
        let (Some(key), Some(value), dt) = (key, value, dt) else {
            return Reply::detail(422, "key and value required");
        };
        let tree = self.effective_config();
        if !Self::measurement_keys_in(&tree).contains(&key) {
            return Reply::detail(404, format!("Key '{key}' not found in measurements"));
        }
        let Ok(x) = value.parse::<f64>() else { return Reply::detail(422, "value must be a number") };
        // Nicht-endliche Werte ("nan", "inf") sind ungültige Eingabe: Node lässt sie nie durch
        // (Node 84694cce `dvhub/services/optimizer/eos-forecast-bridge.js`, `pushSoc` Z. 1039–1042:
        // `const socPct = Number(planningSocPct(ctx)); if (!Number.isFinite(socPct))` mit Early-Return
        // „no live battery soc in state“, bevor ein Messwert geschrieben wird), und NaN wäre in der
        // Wärme- und Anwesenheitsprognose ein stiller Wertverschieber.
        if !x.is_finite() {
            return Reply::detail(422, "value must be a finite number");
        }
        let dt = dt.unwrap_or_else(|| crate::jsdate::iso(now_ms));
        if crate::jsdate::date_parse(&dt).is_none() {
            return Reply::detail(400, "invalid datetime");
        }
        let is_appliance = Self::appliance_keys_in(&tree).contains(&key);
        let is_thermal = thermal_keys_of(&tree).contains(&key);
        // SoC-Verlauf und Vollladung-Zähler der Speicher bleiben als Verlauf stehen (ms → Wert),
        // damit die periodische Vollladung (`fullcharge.py`) ihn in `resolve` lesen kann.
        let is_storage = Self::storage_measurement_keys_in(&tree).contains(&key);
        let mut st = lock(&self.state);
        if (is_appliance || is_thermal || is_storage)
            && let Some(ms) = crate::jsdate::date_parse(&dt)
        {
            let h = st.history.entry(key.clone()).or_default();
            h.insert(ms, x);
            if is_appliance {
                // Die Planung liest nur die letzten 48 h (`RUN_STARTED_LOOKBACK_HOURS`) und den laufenden Tag.
                let newest = h.keys().next_back().copied().unwrap_or(ms);
                *h = h.split_off(&(newest - APPLIANCE_HISTORY_KEEP_MS));
            } else if is_thermal {
                // Wärme-Messkanäle melden im Sekunden- bis Minutentakt: nur die Zeit halten, die die Planung liest.
                // Anwesenheits-Bindungsschlüssel halten die `presence.history_days`-Tage des Anbieters
                // (`PresenceHistory`, Python presence.py:120/649–653); ohne Konfig gilt der Prognose-Default
                // 56 (presence.py:120), damit Prognosefenster und Aufbewahrung nicht auseinanderlaufen.
                let keep_ms = if presence_zone_keys(&tree).contains(&key) {
                    // Python erlaubt 7–89 Tage (presence.py:120); Rust prüft die Konfiguration nicht – die Obergrenze
                    // hält den Speicher auch bei einem ungültigen Wert begrenzt.
                    let days = tree.pointer("/presence/history_days").and_then(Value::as_f64).map(|v| v as i64).unwrap_or(56);
                    THERMAL_HISTORY_KEEP_MS.max(days.clamp(0, PRESENCE_HISTORY_DAYS_MAX) * 86_400_000)
                } else {
                    THERMAL_HISTORY_KEEP_MS
                };
                let newest = h.keys().next_back().copied().unwrap_or(ms);
                *h = h.split_off(&(newest - keep_ms));
            }
        }
        let latest = if key.ends_with(".cycles_completed") { x.trunc() } else { x };
        st.store.set_latest_measurement(&key, dt.clone(), latest);
        Reply::json(200, json!({"data": {dt: x}, "dtype": "float64", "tz": "UTC"}))
    }

    fn measurement_keys(&self) -> Vec<String> {
        Self::measurement_keys_in(&self.effective_config())
    }

    /// Messkanäle der Speicher (`BatteriesCommonSettings.measurement_keys`, `batterysettings.py:1532-1556`):
    /// `<id>-soc-factor` je Akku/Fahrzeug und – bei `full_charge_completion == "measurement"` – der
    /// Vollladung-Zähler `full_charge_completed_measurement_key` (Default `<id>-full-charge-completed`,
    /// `batterysettings.py:1532-1541`). Diese Kanäle tragen Verlauf wie die Geräte-Messwerte der
    /// Haushaltsgeräte: die periodische Vollladung liest den SoC-Verlauf und den Zähler (`fullcharge.py`).
    fn storage_measurement_keys_in(t: &Value) -> Vec<String> {
        let mut keys = Vec::new();
        for group in ["batteries", "electric_vehicles"] {
            if let Some(o) = t.pointer(&format!("/devices/{group}")).and_then(Value::as_object) {
                for (name, d) in o {
                    // Die Geräte-ID ist der Objekt-Schlüssel der Gruppe (Python `configured_devices`
                    // kennt sie immer); fehlt oder ist sie null das `device_id`-Feld, gilt der
                    // Schlüssel wie der `keyed`-Verschluss von `resolve::resolve`.
                    let id = match d.get("device_id") {
                        None | Some(Value::Null) => name.as_str(),
                        Some(v) => v.as_str().unwrap_or_default(),
                    };
                    if id.is_empty() {
                        continue;
                    }
                    keys.push(format!("{id}-soc-factor"));
                    if d.get("full_charge_completion").and_then(Value::as_str) == Some("measurement") {
                        // Python: `full_charge_completed_measurement_key or f"{device_id}-full-charge-completed"`
                        // (leerer Text zählt wie null).
                        let counter = d
                            .get("full_charge_completed_measurement_key")
                            .and_then(Value::as_str)
                            .filter(|k| !k.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("{id}-full-charge-completed"));
                        keys.push(counter);
                    }
                }
            }
        }
        keys
    }

    fn measurement_keys_in(t: &Value) -> Vec<String> {
        let mut keys = Self::storage_measurement_keys_in(t);
        keys.extend(Self::appliance_keys_in(t));
        keys.extend(thermal_keys_of(t));
        keys
    }

    fn appliance_keys_in(t: &Value) -> Vec<String> {
        t.pointer("/devices/home_appliances")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|o| o.values())
            .flat_map(appliances::measurement_keys_of)
            .collect()
    }

    /// Ein Lauf (`POST /v1/optimize`), rechnet bis zu mehreren Sekunden: aus async-Code nur über [`crate::plan_thread::spawn`].
    /// Die Eingabe wird unter der Sperre zusammengestellt, gerechnet wird ohne sie (PL-1). Was währenddessen an
    /// Einstellungen, Prognosen und Messwerten ankommt, gilt ab dem nächsten Lauf, so als wäre es danach gekommen; Warmstart
    /// und Merkzettel der Reserve ändert nur ein Lauf, und davon läuft einer zur Zeit.
    pub fn optimize(&self, body: Value, now_ms: i64) -> Reply {
        if let Some(o) = body.as_object()
            && let Some(k) = o.keys().find(|k| !["soc", "start_solution", "start_solution_datetime"].contains(&k.as_str()))
        {
            return Reply::json(501, json!({"detail": format!("nicht unterstützt: Feld {k} im Lauf-Aufruf"), "unsupported": true}));
        }
        let soc = body.get("soc").and_then(Value::as_object).cloned().unwrap_or_default();
        // Python `OptimizationRequest.soc: dict[str, Annotated[float, Field(ge=0, le=100)]]` (FastAPI 422): seit
        // d461b80d kappt der Kern den Start-SoC nicht mehr an max_soc, also darf kein Wert über 100 % hinein.
        if let Some((id, v)) = soc.iter().find(|(_, v)| v.as_f64().is_some_and(|x| !(0.0..=100.0).contains(&x))) {
            return Reply::detail(422, format!("soc.{id}: Input should be between 0 and 100 (got {v})"));
        }
        let _one = self.running.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let (recorded, input) = {
            let st = lock(&self.state);
            let recorded = self.recorder.begin(&st, &soc, now_ms);
            (recorded, Self::resolve_with(&st, &soc, now_ms).map(|task| (task, st.warm.clone(), st.mark_reserve)))
        };
        let result = input.and_then(|(task, warm, mark_reserve)| Self::run(task, warm.as_ref(), mark_reserve, now_ms));
        if let Some(run) = recorded {
            self.recorder.finish(run, result.as_ref().map(|(out, ..)| &out.native));
        }
        let mut st = lock(&self.state);
        match result {
            Ok((out, warm, soft_memory)) => {
                st.warm = Some(warm);
                st.soft_memory = soft_memory;
                st.last_unsupported = None;
                let r = Reply::json(200, out.optimize.clone());
                st.last = Some(out);
                r
            }
            Err(Resolve::Unsupported(why)) => {
                st.last_unsupported = Some(why.clone());
                Reply::json(501, json!({"detail": format!("nicht unterstützt: {why}"), "unsupported": true}))
            }
            Err(Resolve::Invalid(why)) => Reply::detail(503, why),
        }
    }

    /// Auflösen ohne zu rechnen (Prüfungen, Tests).
    pub fn task(&self, soc: &Map<String, Value>, now_ms: i64) -> Result<Task, Resolve> {
        let st = lock(&self.state);
        Self::resolve_with(&st, soc, now_ms)
    }

    fn resolve_with(st: &State, soc: &Map<String, Value>, now_ms: i64) -> Result<Task, Resolve> {
        let tree = Self::tree(&st.store);
        let series = |key: &str| -> Option<Vec<(f64, f64)>> {
            st.store
                .predictions
                .values()
                .find_map(|p| p.columns.get(key))
                .map(|c| c.iter().map(|(ms, v)| (*ms as f64 / 1000.0, *v)).collect())
        };
        let measurement = |key: &str| -> resolve::Measurement {
            let m = st.store.measurements.get(key)?;
            let ms = crate::jsdate::date_parse(m.get("datetime")?.as_str()?)?;
            Some((ms, m.get("value")?.as_f64()?))
        };
        let history = |key: &str| -> Vec<(f64, f64)> {
            st.history.get(key).map(|h| h.iter().map(|(ms, v)| (*ms as f64 / 1000.0, *v)).collect()).unwrap_or_default()
        };
        // `/v1/optimize` kennt kein `vehicle_available` (Python: nur Geplante-Haushaltsgeräte-
        // Läufe): leere Map = Verhalten wie bisher (`available` bleibt null ohne `charge_start`).
        let vehicle_available = Map::new();
        let vehicle_away = st.vehicle_away.clone();
        // Wärmeplanung (Python `ThermalResolver`): Meldungen der Wärme-Messkanäle aus dem Messspeicher; Sperren und
        // gemeldete Abwesenheiten sind Felder des Lauf-Aufrufs, den dieser Dienst nicht annimmt (leer).
        let thermal_keys = thermal_keys_of(&tree);
        let samples = |key: &str| -> Option<Vec<(f64, f64)>> { thermal_keys.iter().any(|k| k == key).then(|| history(key)) };
        let blocks = std::collections::BTreeMap::new();
        // Anbieter `PresenceHistory` (Python `PresenceHistory.forecast_zone`, presence.py:624–675): je Zone die
        // Messwerte des Bindungs-Schlüssels aus dem Messspeicher (`now - history_days` bis `now + 1 s`, das
        // Fenster wendet [`presence::forecast_presence`] selbst an), Zeitzone (`general.timezone`, sonst UTC),
        // Einstellungen aus der `presence`-Konfiguration, ohne Korrektur und mit den gemeldeten Konfig-
        // Abwesenheiten (`presence.absences`, nach `zone_ids` gefiltert; der REST-Abwesenheitsspeicher gibt es
        // in Rust nicht → leer, Doku `docs/abweichungen/P09.md`), die Störfenster der
        // Zone und das Ende der teilschrittenen ersten Viertelstunde (thermal.py:692–697). Aktiv nur, wenn
        // `presence.provider == "PresenceHistory"` und die Fläche Messdaten hat (thermal.py:656); sonst bleibt
        // `presence: None` und die Wärmeplanung lehnt den Lauf mit `Resolve::Unsupported` ab wie bisher
        // (thermal.rs `_presence`, kein stiller Ersatz).
        let presence_fn: Option<Box<thermal::PresenceFn>> =
            presence_provider_ready(&tree, &st.history).then(|| -> Box<thermal::PresenceFn> {
                Box::new(|area: &str, obs: f64, starts: &[f64]| -> Result<Vec<thermal::PresenceEstimate>, String> {
                    let cfg = tree.pointer("/presence");
                    let zone = cfg
                        .and_then(|c| c.pointer(&format!("/zones/{area}")))
                        .ok_or_else(|| format!("Presence area {area:?} has no binding (presence.zones)"))?;
                    let key = zone
                        .get("measurement_key")
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("Presence area {area:?} has no measurement_key (presence.zones)"))?;
                    let samples: Vec<presence::Sample> = st
                        .history
                        .get(key)
                        .map(|h| {
                            h.iter()
                                .map(|(ms, v)| presence::Sample {
                                    time_s: ms.div_euclid(1000),
                                    key: (*key).to_string(),
                                    value: Some(*v),
                                    status: "measured".into(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    // Störfenster der Zone: `["HH:MM", "HH:MM"]`-Paare der Ortszeit (presence.py:49–55).
                    let ignore_windows: Vec<(String, String)> = zone
                        .get("ignore_windows")
                        .and_then(Value::as_array)
                        .map(|list| {
                            list.iter()
                                .filter_map(|w| {
                                    let w = w.as_array()?;
                                    Some((w.first()?.as_str()?.to_owned(), w.get(1)?.as_str()?.to_owned()))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    // Vorgaben wie `PresenceCommonSettings` (presence.py:114–158); die gemeldeten Abwesenheiten
                    // kommen aus `presence.absences` (nach `zone_ids` der Fläche gefiltert, presence.py:663–670;
                    // der REST-Abwesenheitsspeicher fehlt in Rust: P09.md).
                    // JSON-Pointer brauchen das führende „/“ (RFC 6901): ohne ihn liefert `pointer` still `None`
                    // und jede Vorgabe fiele auf den Programm-Default zurück.
                    let tz = tree.pointer("/general/timezone").and_then(Value::as_str).unwrap_or("UTC").to_string();
                    let absences = configured_absences(cfg, area, &tz)?;
                    let num = |path: &str, d: f64| cfg.and_then(|c| c.pointer(path)).and_then(Value::as_f64).unwrap_or(d);
                    let int = |path: &str, d: i64| num(path, d as f64) as i64;
                    let settings = presence::Settings {
                        history_days: int("/history_days", 56),
                        minimum_support_days: int("/minimum_support_days", 7),
                        allow_provisional_setback: cfg
                            .and_then(|c| c.get("allow_provisional_setback"))
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        sample_max_age_seconds: int("/sample_max_age_seconds", 90),
                        occupancy_hold_seconds: int("/occupancy_hold_seconds", 600),
                        absence_delay_seconds: int("/absence_delay_seconds", 1800),
                        local_correction_seconds: int("/local_correction_seconds", 3600),
                        recency_half_life_days: num("/recency_half_life_days", 21.0),
                        minimum_bucket_coverage: num("/minimum_bucket_coverage", 0.8),
                        absence_probability_threshold: num("/absence_probability_threshold", 0.2),
                        absence_return_hold_minutes: int("/absence_return_hold_minutes", 120),
                        absences,
                    };
                    // Ende der teilschrittenen ersten Viertelstunde (thermal.py:697), Raster wie thermal.rs `_presence`.
                    let first_quarter = (obs / 900.0).floor() * 900.0;
                    let estimates = forecast_presence(&presence::Input {
                        samples,
                        measurement_key: key.to_string(),
                        now_s: obs.floor() as i64,
                        starts_s: starts.iter().map(|s| s.floor() as i64).collect(),
                        timezone_name: tz,
                        settings,
                        correction: None, // Manuelle Korrekturen sind REST-Laufzustand; in Rust ohne Ablage.
                        absences: None,
                        ignore_windows,
                        first_interval_end_s: Some((first_quarter + 900.0) as i64),
                    })?;
                    Ok(estimates
                        .into_iter()
                        .map(|e| thermal::PresenceEstimate {
                            probability: e.probability,
                            history_is_provisional: e.history_is_provisional,
                            source: e.source,
                        })
                        .collect())
                })
            });
        let thermal_world = thermal::ThermalWorld { samples: &samples, presence: presence_fn.as_deref(), blocks: &blocks };
        resolve::resolve(&resolve::Input {
            config: &tree,
            profiles: &st.profiles,
            series: &series,
            measurement: &measurement,
            history: &history,
            soc,
            now_ms,
            strict_compat: true,
            drop_unplannable_appliances: st.drop_unplannable,
            vehicle_available: &vehicle_available,
            vehicle_away: &vehicle_away,
            thermal: Some(&thermal_world),
            soft_memory: &st.soft_memory,
        })
    }

    /// Suche und Ausgabe zu einer aufgelösten Aufgabe; liefert dazu Warmstart und Merkzettel für den nächsten Lauf.
    fn run(task: Task, last: Option<&Warm>, mark_reserve: bool, now_ms: i64) -> Result<(Outputs, Warm, SoftMemory), Resolve> {
        outcome::check_output_names(&task.battery_ids, &task.vehicle_ids, &task.appliance_ids, &task.thermal_ids)
            .map_err(Resolve::Invalid)?;
        let mut req = read_request(&task.kernel).map_err(|e| match e {
            KernelFailure::Unsupported(m) => Resolve::Unsupported(m),
            KernelFailure::Invalid(m) => Resolve::Invalid(m),
        })?;
        eos_ohmrakel::softreserve::prepare_reserves(&req.problem, &req.search_settings, &mut req.objective_settings.soft_reserves)
            .map_err(Resolve::Invalid)?;
        let slots = req.problem.slots();
        let signature = (task.battery_ids.clone(), task.vehicle_ids.clone(), task.appliance_ids.clone(), slots, task.grid.interval);
        let mut warm_started = false;
        if let Some(w) = last {
            let elapsed = task.grid.start_s - w.start_s;
            if w.signature == signature && elapsed >= 0 {
                let shift = elapsed / task.grid.interval;
                if (shift as usize) < slots {
                    let start = shift_plan(&req.problem, &w.plan, shift, Some(&req.search_space), Some(&req.search_settings))
                        .map_err(Resolve::Invalid)?;
                    req.start = Some(start);
                    warm_started = true;
                }
            }
        }
        let found = solve(&req).map_err(|e| match e {
            KernelFailure::Unsupported(m) => Resolve::Unsupported(m),
            KernelFailure::Invalid(m) => Resolve::Invalid(m),
        })?;
        let objective = Objective::new(&req.problem, Some(req.objective_settings.clone())).map_err(Resolve::Invalid)?;
        // Python `_plan`: ungültige Wärmepläne ersetzt `_hold_valid_heat` (Eingang `start` ist der
        // verschobene Warmstart-Plan), bevor Verstöße einen Lauf beenden; die Zahl der Verstöße
        // trägt die Ersatz-Warnung.
        let mut found = found;
        let mut held: std::collections::BTreeMap<usize, usize> = std::collections::BTreeMap::new();
        if found.violations.iter().any(|v| v.device == "thermal") {
            let (replaced, h) =
                heat_hold::hold_valid_heat(&req.problem, &objective, &req.search_space, &req.search_settings, found, req.start.as_ref())
                    .map_err(Resolve::Invalid)?;
            found = replaced;
            held = h;
        }
        if let Some(v) = found.violations.first() {
            return Err(Resolve::Invalid(format!(
                "The plan violates the allowed values ({} times), first: {} {}, slot {}: {}.",
                found.violations.len(),
                v.device,
                v.index,
                v.slot,
                v.reason
            )));
        }
        if !found.objective.total_eur.is_finite() {
            return Err(Resolve::Invalid("The objective of the plan is not finite. Check for very large prices, penalties and values of vehicle energy (soc_value_steps).".into()));
        }
        // Der Warmstart ist der Plan der Suche.
        let warm = Warm { plan: found.plan.clone(), start_s: task.grid.start_s, signature };
        let result = simulate(&req.problem, &found.plan, 0, None, None).map_err(Resolve::Invalid)?;
        // Nur der DVhub-Dienst bekommt die Reserve-Spalten (A-P09-43, A-P09-46).
        let marks = if mark_reserve && (task.reserve || task.soft) {
            let allowed = |b| reserve_discharge_allowed(&req.problem, &objective, &found.plan, &req.search_settings, b);
            Some((0..task.battery_ids.len()).map(allowed).collect::<Result<Vec<_>, String>>().map_err(Resolve::Invalid)?)
        } else {
            None
        };
        // Lastaufschlag der Reserve (EOS #1761, A-P09-52): Er ist kein echter Verbrauch. Für DVhub rechnet der Dienst die
        // gefundene Steuerung mit der echten Last nach, bewertet mit einem Ziel über diese Last; Flüsse, Ladestand, Kosten und
        // Zielwert der Ausgabe stammen daraus, sonst stünde der Aufschlag als Bezug im Netz-Sollwert, in der Ladereserve und
        // in den Kosten. `start_objective_eur` bleibt der Wert der Suche (ihr Startplan ist hier nicht mehr da). Die Ausgabe
        // für die Python-Vergleiche (`mark_reserve` aus) bleibt die der Suche.
        let real = if mark_reserve && req.problem.load_margin_wh.iter().any(|m| *m != 0.0) {
            let mut problem = req.problem.clone();
            for (load, margin) in problem.load_wh.iter_mut().zip(&req.problem.load_margin_wh) {
                *load -= margin;
            }
            problem.load_margin_wh.clear();
            let sim = simulate(&problem, &found.plan, 0, None, None).map_err(Resolve::Invalid)?;
            // Eigenes Ziel über die echte Last: ohne Ausblick hängt die Netzlade-Schwelle (`break_even_best`) an der Last.
            let real_objective = Objective::new(&problem, Some(req.objective_settings.clone())).map_err(Resolve::Invalid)?;
            let mut shown = found.clone();
            shown.objective = real_objective.evaluate(&found.plan, &sim, None);
            Some((problem, sim, shown, real_objective))
        } else {
            None
        };
        let (shown_problem, shown_result, shown_found, shown_objective) =
            real.as_ref().map_or((&req.problem, &result, &found, &objective), |(p, s, f, o)| (p, s, f, o));
        let out = outcome::build_with_marks(
            &task,
            shown_problem,
            shown_objective,
            shown_found,
            shown_result,
            warm_started,
            now_ms,
            &held,
            marks.as_deref(),
            mark_reserve,
        )
        .map_err(Resolve::Invalid)?;
        // Eine Freigabe kann in mehreren aufeinanderfolgenden Slots genutzt werden.
        // Ein gemeinsamer zweiter Lauf liefert dann den anderen Rand des erwarteten Bereichs.
        let mut released = None;
        for (b, flags) in marks.iter().flatten().enumerate() {
            let Some(flags) = flags else { continue };
            if task.soft_memory[b].is_none() {
                continue;
            }
            let Some(&top) = req.search_settings.discharge_levels_of(b).last() else { continue };
            for (slot, &allowed) in flags.discharge_allowed.iter().enumerate() {
                if allowed && found.plan.battery_discharge_limit[(b, slot)] == 0.0 {
                    let plan = released.get_or_insert_with(|| found.plan.clone());
                    open_discharge(&req.problem, &req.search_settings, plan, b, slot, top);
                }
            }
        }
        let allowed = released.as_ref().map(|plan| simulate(&req.problem, plan, 0, None, None)).transpose().map_err(Resolve::Invalid)?;
        let soft_memory = soft_memory_after(&task, &result, allowed.as_ref());
        Ok((out, warm, soft_memory))
    }
}

/// Merkzettel der weichen Reserve nach einem Lauf: was die Auflösung festgelegt hat und der Ladestand laut Plan.
fn soft_memory_after(
    task: &Task,
    result: &eos_ohmrakel::kernel::simulate::SimulationResult,
    allowed: Option<&eos_ohmrakel::kernel::simulate::SimulationResult>,
) -> std::collections::BTreeMap<String, soft_reserve::Memory> {
    let mut out = std::collections::BTreeMap::new();
    for (b, memory) in task.soft_memory.iter().enumerate() {
        let Some(mut memory) = memory.clone() else { continue };
        let grid = &task.grid;
        let at = |slot: usize| if slot == 0 { grid.observation_ms as f64 / 1000.0 } else { grid.slot_start_s(slot as i64) as f64 };
        memory.expected = result.soc_pct.row(b).iter().enumerate().map(|(slot, soc)| (at(slot), *soc)).collect();
        memory.expected.push((at(grid.control), result.final_soc_wh[b] / task.storages[b].capacity_wh * 100.0));
        if let Some(allowed) = allowed {
            memory.allowed = allowed.soc_pct.row(b).to_vec();
            memory.allowed.push(allowed.final_soc_wh[b] / task.storages[b].capacity_wh * 100.0);
        }
        out.insert(task.battery_ids[b].clone(), memory);
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod history_tests {
    use super::*;

    const KEY: &str = "appl_dw_1.run_started_at";

    fn engine_with_device() -> OhmEngine {
        let e = OhmEngine::new(0);
        let dev = json!({"appl_dw_1": {"device_id": "appl_dw_1", "consumption_wh": 1000, "duration_h": 1}});
        assert_eq!(e.handle("PUT", "/v1/config/devices/max_home_appliances", Some(json!(1)), 0).status, 200);
        assert_eq!(e.handle("PUT", "/v1/config/devices/home_appliances", Some(dev), 0).status, 200);
        e
    }

    fn put(e: &OhmEngine, ms: i64, v: f64) {
        let dt = crate::jsdate::iso(ms);
        let r = e.handle("PUT", &format!("/v1/measurement/value?key={KEY}&value={v}&datetime={dt}"), None, ms);
        assert_eq!(r.status, 200, "{:?}", r.body);
    }

    fn len(e: &OhmEngine) -> usize {
        lock(&e.state).history.get(KEY).map_or(0, std::collections::BTreeMap::len)
    }

    /// Befund 06-ohm-dienst P2-10: Die Geräte-Meldungen wuchsen für die ganze Laufzeit; nur die letzten 48 h werden gelesen.
    #[test]
    fn geraete_meldungen_werden_auf_drei_tage_begrenzt() {
        let e = engine_with_device();
        let t0 = 1_800_000_000_000_i64;
        for k in 0..(10 * 24 * 4) {
            put(&e, t0 + k * 900_000, 0.0);
        }
        assert_eq!(len(&e), 72 * 4 + 1, "nur drei Tage bleiben");
    }

    /// Befund 06-ohm-dienst P2-8 (Reste): Entfernt die Konfiguration das Gerät, geht auch seine Meldehistorie.
    #[test]
    fn meldungen_entfernter_geraete_werden_verworfen() {
        let e = engine_with_device();
        put(&e, 1_800_000_000_000, 1_799_999_000.0);
        assert_eq!(len(&e), 1);
        e.handle("PUT", "/v1/config/devices/max_home_appliances", Some(json!(0)), 0);
        e.handle("PUT", "/v1/config/devices/home_appliances", Some(json!({})), 0);
        assert_eq!(len(&e), 0);
    }
}
