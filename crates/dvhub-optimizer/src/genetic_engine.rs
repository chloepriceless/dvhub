//! Rust-GENETIC im Prozess (A-P09-9/12): die Fassung, auf die der Dienst wechselt, wenn OHMRAKEL42 eine Anlage
//! nicht rechnen kann (`POST /v1/optimize` → 501 `{unsupported:true}`).
//!
//! In 1.0 sprach DVhub mit der GENETIC-Fassade `dvhub-optimize` (Crate `eos-genetic`, `facade::http`) über REST. Hier
//! beantwortet [`GeneticEngine::handle`] dieselben Anfragen im Prozess, mit der Ablage der Fassade
//! (`facade::store::Store`), ihrer wirksamen Konfiguration (`facade::config`) und dem Lauf `api::run_job` – aber mit
//! der Uhr des Dienstes (`now_ms` je Anfrage) statt der Systemuhr, damit Prognosen, Lauf und Lösungsstempel zur
//! Uhr von DVhub passen. Die Crate `eos-genetic` bleibt unverändert.
//!
//! | Anfrage | Verhalten (wie `facade::http::Facade::handle`) |
//! |---|---|
//! | `GET /v1/health` | `{status:"alive", pid, started_at, version, native:true, engine}` |
//! | `GET/PUT /v1/config[/<pfad>]` | Pfad prüfen (`check_config_path`), merken; wirksame Konfiguration der Fassade |
//! | `GET /v1/measurement/keys`, `PUT /v1/measurement/value` | wie die Fassade |
//! | `PUT /v1/prediction/import/<Provider>`, `DELETE /v1/prediction/range`, `GET /v1/prediction/series` | Prognosen |
//! | `POST /v1/optimize` | ein Lauf zur Zeit; Fehler 503 `{title, detail}` |
//! | `GET /v1/energy-management/{plan, optimization/solution}` | letzter Lauf, sonst 404 |

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use eos_genetic::api::{RunOptions, run_job};
use eos_genetic::facade::config::{self, EOS_HEALTH_VERSION};
use eos_genetic::facade::http::{percent_decode, query_pairs};
use eos_genetic::facade::store::{LastResult, Store};
use serde_json::{Value, json};

use crate::ohm_engine::Reply;

/// Fassung, unter der der Dienst GENETIC im Status führt (Node `EOS_FLAVOR.UPSTREAM_GENETIC`, so erkennt Node die
/// Fassade `dvhub-optimize`).
pub const EOS_FLAVOR_UPSTREAM_GENETIC: &str = "upstream-genetic";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn reply(status: u16, v: Value) -> Reply {
    Reply { status, body: Some(v) }
}

fn detail(status: u16, msg: impl Into<String>) -> Reply {
    reply(status, json!({"detail": msg.into()}))
}

/// Die GENETIC-Fassung im Prozess.
pub struct GeneticEngine {
    store: Mutex<Store>,
    /// Ein Lauf zur Zeit (wie die Fassade).
    run_lock: Mutex<()>,
    started_at: String,
    /// Rechen-Threads (0 = automatisch wie EOS: ein Kern bleibt frei, höchstens zwei).
    threads: usize,
    /// Je Anpassung der Eingabe nur einmal ins Protokoll (Auflösung, mehrere Autos, Gerät außerhalb des Horizonts).
    told: [AtomicBool; 3],
}

/// Was GENETIC nicht kann, fängt diese Schicht vorher ab (kleine Lösungen statt den Kern zu erweitern).
mod adapt {
    use serde_json::{Value, json};

    /// GENETIC kennt nur 900 und 3600 s: 1800 s (von DVhub angeboten) wird 900 s; alles andere bleibt, damit der Kern es ablehnt.
    pub fn interval_sec(value: &Value) -> Option<Value> {
        (value.as_i64() == Some(1800)).then(|| json!(900))
    }

    /// Mehr als ein Auto: nur das erste (Reihenfolge der Liste) bleibt.
    pub fn first_vehicle_only(value: &Value) -> Option<Value> {
        let map = value.as_object().filter(|m| m.len() > 1)?;
        let (id, first) = map.iter().next()?;
        Some(json!({ id: first }))
    }

    /// `consumption_wh` ganzzahlig, mindestens 1 Wh (der Kern verlangt eine Ganzzahl).
    pub fn whole_wh(device: &mut Value) -> bool {
        let Some(wh) = device.get("consumption_wh").and_then(Value::as_f64).filter(|w| w.is_finite()) else {
            return false;
        };
        let whole = wh.round().max(1.0);
        if whole == wh && device["consumption_wh"].is_i64() {
            return false;
        }
        device["consumption_wh"] = json!(whole as i64);
        true
    }

    /// Haushaltsgeräte-Abschnitt (`devices/home_appliances`) oder ein einzelnes Gerät darin anpassen.
    pub fn appliances(path: &str, value: &mut Value) {
        if path == "devices/home_appliances" {
            if let Some(map) = value.as_object_mut() {
                map.values_mut().for_each(|d| {
                    whole_wh(d);
                });
            }
        } else if path.starts_with("devices/home_appliances/") {
            if path.ends_with("/consumption_wh") {
                let mut holder = json!({ "consumption_wh": value.clone() });
                whole_wh(&mut holder);
                *value = holder["consumption_wh"].clone();
            } else {
                whole_wh(value);
            }
        }
    }

    /// Kennung des Geräts, das der Kern im Horizont nicht planen kann (`Home appliance '<id>' [cycle n] has no …`).
    pub fn unplannable_appliance(message: &str) -> Option<String> {
        let rest = message.split_once("Home appliance '")?.1;
        let (id, tail) = rest.split_once('\'')?;
        (tail.contains("has no ") || tail.contains("no valid start")).then(|| id.to_string())
    }

    /// Das Gerät aus der Konfiguration eines Auftrags nehmen; `false`, wenn es dort nicht steht.
    pub fn drop_appliance(config: &mut Vec<(String, Value)>, id: &str) -> bool {
        let before = config.len();
        let leaf = format!("devices/home_appliances/{id}");
        config.retain(|(k, _)| *k != leaf);
        let mut found = config.len() != before;
        for (k, v) in config.iter_mut() {
            if k == "devices/home_appliances"
                && let Some(map) = v.as_object_mut()
            {
                found |= map.remove(id).is_some();
            }
        }
        found
    }

    /// Ein Warmstart mit weniger als zwei Genen ist ungültig (Mindestlänge des Kerns): kalt rechnen.
    pub fn usable_start(last: Option<(Vec<f64>, String)>) -> Option<(Vec<f64>, String)> {
        last.filter(|(genes, _)| genes.len() >= 2)
    }
}

impl GeneticEngine {
    pub fn new(now_ms: i64) -> Self {
        GeneticEngine {
            store: Mutex::default(),
            run_lock: Mutex::new(()),
            started_at: crate::jsdate::iso(now_ms),
            threads: 0,
            told: Default::default(),
        }
    }

    /// Meldet eine Anpassung nur beim ersten Mal.
    fn tell_once(&self, which: usize, what: &str) {
        if !self.told[which].swap(true, Ordering::Relaxed) {
            tracing::warn!("GENETIC: {what}");
        }
    }

    /// Wirksame Konfiguration (`GET /v1/config`).
    pub fn effective_config(&self) -> Value {
        config::effective_config(&lock(&self.store).config_job())
    }

    /// Eine Anfrage wie an die Fassade. `now_ms` = Uhr des Dienstes.
    pub fn handle(&self, method: &str, url: &str, body: Option<Value>, now_ms: i64) -> Reply {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let q = query_pairs(query);
        let param = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str()).filter(|s| !s.is_empty());
        let time = |k: &str| -> Result<Option<i64>, Reply> {
            match param(k) {
                None => Ok(None),
                Some(s) => crate::jsdate::date_parse(s).map(Some).ok_or_else(|| detail(400, format!("invalid datetime: {k}"))),
            }
        };
        match (method, path) {
            ("GET", "/v1/health") => {
                let last = lock(&self.store).last_run;
                reply(
                    200,
                    json!({
                        "status": "alive", "pid": std::process::id(), "started_at": self.started_at,
                        "version": EOS_HEALTH_VERSION,
                        "energy-management": {
                            "start_datetime": last.map(|(s, _)| crate::jsdate::iso(s)),
                            "last_run_datetime": last.map(|(_, e)| crate::jsdate::iso(e)),
                        },
                        "native": true,
                        "engine": "dvhub-optimize (im Prozess)",
                    }),
                )
            }
            ("GET", "/v1/config") => reply(200, self.effective_config()),
            ("PUT", "/v1/config/file") => reply(200, json!({})),
            ("PUT", p) if p.starts_with("/v1/config/") => {
                let key = percent_decode(&p["/v1/config/".len()..]);
                if key.is_empty() || key.split('/').any(str::is_empty) {
                    return detail(404, "Not Found");
                }
                if let Err(m) = eos_genetic::request::config::check_config_path(&key) {
                    return detail(400, m);
                }
                let mut body = body.unwrap_or(Value::Null);
                match key.as_str() {
                    "optimization/genetic/interval_sec" => {
                        if let Some(v) = adapt::interval_sec(&body) {
                            self.tell_once(0, "Auflösung 1800 s gibt es nicht, es gelten 900 s");
                            body = v;
                        }
                    }
                    "devices/electric_vehicles" => {
                        if let Some(v) = adapt::first_vehicle_only(&body) {
                            self.tell_once(1, "mehr als ein Auto: nur das erste wird geplant");
                            body = v;
                        }
                    }
                    _ => adapt::appliances(&key, &mut body),
                }
                lock(&self.store).set_config(&key, body);
                reply(200, json!({}))
            }
            ("GET", p) if p.starts_with("/v1/config/") => {
                let key = percent_decode(&p["/v1/config/".len()..]);
                match config::lookup(&self.effective_config(), &key) {
                    Some(v) => reply(200, v.clone()),
                    None => detail(404, "unknown key"),
                }
            }
            ("GET", "/v1/measurement/keys") => reply(200, json!(config::measurement_keys(&lock(&self.store).config_pairs()))),
            ("PUT", "/v1/measurement/value") => {
                let key = param("key").unwrap_or("");
                let mut store = lock(&self.store);
                if key == "date_time" || !config::measurement_keys(&store.config_pairs()).iter().any(|k| k == key) {
                    return detail(404, format!("Key '{key}' not found in measurements"));
                }
                let Some(value) = param("value").and_then(|v| v.trim().parse::<f64>().ok()).filter(|v| v.is_finite()) else {
                    return detail(400, "invalid value");
                };
                let datetime = match param("datetime") {
                    // Was die Prüfung annimmt, der Speicher aber nicht oder als anderen Zeitpunkt liest (Zeit ohne
                    // Sekunden; ohne Versatz liest er UTC, die Prüfung Ortszeit), geht in voller ISO-Form weiter.
                    // Sonst meldete die Antwort 200 und der Wert wäre verworfen oder läge am falschen Zeitpunkt.
                    Some(s) => match crate::jsdate::date_parse(s) {
                        Some(ms) if eos_genetic::facade::time::parse_ms(s) == Some(ms) => s.to_string(),
                        Some(ms) => crate::jsdate::iso(ms),
                        None => return detail(400, "invalid datetime"),
                    },
                    None => crate::jsdate::iso(now_ms),
                };
                store.set_measurement(key, datetime, value, now_ms);
                Reply { status: 200, body: None }
            }
            ("PUT", p) if p.starts_with("/v1/prediction/import/") => {
                let provider = percent_decode(&p["/v1/prediction/import/".len()..]);
                match lock(&self.store).import_prediction(&provider, &body.unwrap_or(Value::Null), now_ms) {
                    Ok(_) => Reply { status: 200, body: None },
                    Err(e) => detail(e.status, e.detail),
                }
            }
            ("DELETE", "/v1/prediction/range") => {
                let (from, to) = match (time("start_datetime"), time("end_datetime")) {
                    (Ok(f), Ok(t)) => (f, t),
                    (Err(r), _) | (_, Err(r)) => return r,
                };
                match lock(&self.store).delete_range(param("key").unwrap_or(""), from, to) {
                    Ok(v) => reply(200, v),
                    Err(e) => detail(e.status, e.detail),
                }
            }
            ("GET", "/v1/prediction/series") => {
                let (from, to) = match (time("start_datetime"), time("end_datetime")) {
                    (Ok(f), Ok(t)) => (f, t),
                    (Err(r), _) | (_, Err(r)) => return r,
                };
                match lock(&self.store).series(param("key").unwrap_or(""), from, to) {
                    Ok(v) => reply(200, v),
                    Err(e) => detail(e.status, e.detail),
                }
            }
            ("GET", "/v1/prediction/keys") => reply(200, json!(lock(&self.store).prediction_keys())),
            ("POST", "/v1/optimize") => self.optimize(body.unwrap_or(Value::Null), now_ms, None),
            ("GET", "/v1/energy-management/plan") => match &lock(&self.store).last {
                Some(l) => reply(200, l.output.plan.clone()),
                None => detail(404, "Did not find plan."),
            },
            ("GET", "/v1/energy-management/optimization/solution") => match &lock(&self.store).last {
                Some(l) => reply(200, l.output.solution.clone()),
                None => detail(404, "Did not find optimization solution."),
            },
            _ => detail(404, "Not Found"),
        }
    }

    /// `POST /v1/optimize` mit Abbruchmarke: setzt der Aufrufer sie (Frist abgelaufen, Lauf als gescheitert gemeldet), verwirft
    /// der fertige Lauf sein Ergebnis, statt es als neue Lösung abzulegen (S13-Planer P1, Befund „verspätete Lösung“).
    pub fn optimize_abandonable(&self, body: Value, now_ms: i64, abandoned: &std::sync::atomic::AtomicBool) -> Reply {
        self.optimize(body, now_ms, Some(abandoned))
    }

    /// `POST /v1/optimize` (Fassade `optimize`), Lauf mit der Uhr des Dienstes.
    fn optimize(&self, body: Value, now_ms: i64, abandoned: Option<&std::sync::atomic::AtomicBool>) -> Reply {
        let _turn = lock(&self.run_lock);
        let (job, last_start, slot_ms) = {
            let store = lock(&self.store);
            let slot_s = store.config.get("optimization/genetic/interval_sec").and_then(Value::as_i64).filter(|s| *s > 0);
            // Ohne Überlauf und nie 0 (sonst teilt `rem_euclid` durch null).
            let slot_ms = slot_s.unwrap_or(3600).saturating_mul(1000).max(1);
            (store.job(body, now_ms), adapt::usable_start(store.last.as_ref().and_then(|l| l.start_solution.clone())), slot_ms)
        };
        let mut job = job;
        let opts = RunOptions { now_ms: Some(now_ms), last_start_solution: last_start, threads: self.threads };
        let mut result = run_job(&job, &opts);
        // Ein Gerät, das im Horizont dieses Laufs nicht planbar ist, bleibt für diesen Lauf weg (Akku und Rest werden
        // trotzdem geplant); beim nächsten Lauf gilt es wieder.
        while let Err(e) = &result {
            let Some(id) = adapt::unplannable_appliance(&e.message) else { break };
            if !adapt::drop_appliance(&mut job.config, &id) {
                break;
            }
            self.tell_once(2, &format!("Gerät '{id}' ist im Horizont nicht planbar und fehlt in diesem Lauf"));
            result = run_job(&job, &opts);
        }
        let mut store = lock(&self.store);
        store.last_run = Some((now_ms - now_ms.rem_euclid(slot_ms), now_ms));
        if abandoned.is_some_and(|a| a.load(std::sync::atomic::Ordering::SeqCst)) {
            store.runs_failed += 1;
            return reply(503, json!({"title": "Optimierung verworfen", "detail": "Frist abgelaufen, Lösung wird verworfen"}));
        }
        match result {
            Ok(mut out) => {
                // `run_job` stempelt mit max(Systemuhr, Laufzeit); im Prozess gilt die Uhr des Dienstes (sonst passte
                // der Stempel nicht zum Lauf, `planControlFor`/`isFreshEosSolution`).
                let stamp = crate::jsdate::iso(now_ms);
                for doc in [&mut out.solution, &mut out.plan] {
                    if let Some(o) = doc.as_object_mut().filter(|o| o.contains_key("generated_at")) {
                        o.insert("generated_at".into(), json!(stamp));
                    }
                }
                let r = reply(200, out.optimize.clone());
                store.last = Some(LastResult::new(out, now_ms));
                store.last_error = None;
                store.runs_ok += 1;
                r
            }
            Err(e) => {
                store.runs_failed += 1;
                store.last_error = Some(json!({"code": e.code, "message": e.message, "at": crate::jsdate::iso(now_ms)}));
                reply(503, json!({"title": "Optimierung fehlgeschlagen", "detail": format!("{}: {}", e.code, e.message)}))
            }
        }
    }
}

/// Fähigkeiten der GENETIC-Fassung wie Node `detectEosCapabilities` sie an der Fassade `dvhub-optimize` erkennt
/// (`upstream-genetic`, Geräte als Abbildung; Kurve, Bezugsgrenze, Ladestart, Wertstufen und Fitness-Cache-Grenze an
/// den Vorlagen der Fassade; keine Meldung nach dem Lauf, kein Start auf der Taktgrenze).
pub fn genetic_caps(engine_cfg: &Value) -> serde_json::Map<String, Value> {
    let mut m = crate::eos_capabilities::ohm_caps(engine_cfg);
    m.insert("fitnessCacheLimit".into(), Value::Bool(true));
    m.insert("evChargeStart".into(), Value::Bool(true));
    m.insert("evSocValue".into(), Value::Bool(true));
    m.insert("timezoneOverride".into(), Value::Bool(true));
    m.insert("selfConsumptionInterpolator".into(), Value::Bool(true));
    m.insert("version".into(), json!(EOS_HEALTH_VERSION));
    m
}

#[cfg(test)]
mod tests {
    use super::adapt;

    #[test]
    fn warmstart_unter_zwei_genen_wird_verworfen() {
        let one = Some((vec![1.0], "2026-12-14T23:00:00Z".to_string()));
        let two = Some((vec![1.0, 0.0], "2026-12-14T23:00:00Z".to_string()));
        assert_eq!(adapt::usable_start(one), None);
        assert_eq!(adapt::usable_start(two.clone()), two);
        assert_eq!(adapt::usable_start(None), None);
    }

    #[test]
    fn geraet_aus_der_fehlermeldung() {
        let m = "Home appliance 'appl_dw' cycle 0 has no valid start within its windows, deadline and control horizon.";
        assert_eq!(adapt::unplannable_appliance(m).as_deref(), Some("appl_dw"));
        assert_eq!(adapt::unplannable_appliance("Home appliance 'x' has no feasible cycle start.").as_deref(), Some("x"));
        assert_eq!(adapt::unplannable_appliance("SoC supplied for unconfigured devices"), None);
    }
}
