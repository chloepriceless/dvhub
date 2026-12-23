//! Mitschnitt des letzten Laufs für den EOS-Vergleich (`docs/EOS-VERGLEICH.md`).
//!
//! `tools/eos-vergleich` spielt denselben Lauf auf anderen EOS-Geräten nach und vergleicht die Rechenzeiten. Dafür hält der
//! Motor, nur wenn `optimizer.eosCompareEnabled` an ist, die Eingaben des letzten `POST /v1/optimize` und sein Ergebnis.
//!
//! Das Paket entsteht zu Beginn des Laufs aus dem Zustand des Motors, nicht aus einer Aufzeichnung der einzelnen Anfragen:
//! der Abgleich schickt nur Geändertes (Merker 30 min), eine Aufzeichnung wäre nach dem Einschalten also unvollständig. Der
//! Zustand enthält überlappende Pfade, zusammengeführte Importe und `DELETE /v1/prediction/range` schon fertig verrechnet.
//!
//! Der Release-Bau bricht bei einer Panik ab (`panic = "abort"`): hier darf nichts `unwrap`, `expect` oder ungeprüft indizieren.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::aufwand::Effort;
use super::{OHM_ENGINE_VERSION, Resolve, State};

/// Form des Pakets; steigt, wenn der Dienst etwas anders lesen muss.
pub const SCHEMA: u32 = 1;

/// Konfigurationsbereiche, die ganz ins Paket dürfen (Positivliste, dazu [`LIMITED`]).
const SECTIONS: [&str; 6] = ["devices", "measurement", "optimization", "prediction", "presence", "thermal"];

/// Bereiche, aus denen nur einzelne Werte mitgehen: daneben stehen Standort, Meldeadressen und Zugangsdaten von Anbietern.
const LIMITED: [(&str, &[&str]); 6] = [
    ("general", &["timezone_override"]),
    ("ems", &["mode", "interval"]),
    ("elecprice", &["provider"]),
    ("feedintariff", &["provider", "direct_marketing_enabled"]),
    ("load", &["provider"]),
    ("pvforecast", &["provider"]),
];

/// Vorgaben, mit denen DVhub rechnet, ohne sie zu senden. Auf einem fremden EOS können sie anders eingestellt sein.
const ASSUMED: [&str; 3] = ["optimization/search", "optimization/terminal_value_euro_per_kwh", "devices/heat_sources"];

/// Prognosereihe: Anbieter, Zeitzone des Rahmens, Spalten.
type Series = (String, String, Vec<(String, Vec<(i64, f64)>)>);

/// Eingaben eines Laufs, nach dem Anlegen unverändert.
struct Inputs {
    id: String,
    started_ms: i64,
    profiles: Vec<(String, Value)>,
    config: Vec<(String, Value)>,
    omitted: Vec<String>,
    predictions: Vec<Series>,
    /// Schlüssel, Zeit, Wert.
    measurements: Vec<(String, String, f64)>,
    soc: Map<String, Value>,
    vehicle_away: Map<String, Value>,
    drop_unplannable: bool,
    soft_memory: bool,
}

#[derive(Default)]
struct Slot {
    current: Option<(Arc<Inputs>, Option<Value>)>,
    /// Kennung und Ergebnis des Laufs davor, falls der Dienst es noch nicht gelesen hat.
    previous: Option<(String, Value)>,
}

/// DVhubs eigenes Ergebnis: Dauer, Rechenzeit, Zielwert, Warmstart oder Fehler.
fn result_of(native: Result<&Value, &Resolve>, took: Duration) -> Value {
    let ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
    match native {
        Ok(n) => {
            let at = |p: &str| n.pointer(p).cloned().unwrap_or(Value::Null);
            json!({
                "ok": true, "dauer_ms": ms, "rechnen_s": at("/statistics/seconds"), "ziel_eur": at("/objective/total_eur"),
                "warmstart": at("/warm_started"), "ende_suche": at("/statistics/stop"), "durchgaenge": at("/statistics/passes"), "beginn_raster": at("/start_datetime"), "fehler": null,
            })
        }
        Err(Resolve::Unsupported(why) | Resolve::Invalid(why)) => json!({"ok": false, "dauer_ms": ms, "fehler": why}),
    }
}

/// Hält höchstens ein Paket; aus = nichts.
#[derive(Default)]
pub(super) struct Recorder {
    on: AtomicBool,
    counter: AtomicU64,
    slot: Mutex<Slot>,
}

impl Recorder {
    fn slot(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn set_on(&self, on: bool) {
        // Unter der Sperre, damit ein laufendes `begin`/`finish` nach dem Ausschalten nichts mehr ablegt.
        let mut slot = self.slot();
        self.on.store(on, Ordering::SeqCst);
        if !on {
            *slot = Slot::default();
        }
    }

    /// Eingaben des Laufs festhalten. Rückgabe: laufender Mitschnitt für [`Self::finish`], `None` = aus.
    pub(super) fn begin(&self, st: &State, soc: &Map<String, Value>, now_ms: i64) -> Option<Recording> {
        if !self.on.load(Ordering::SeqCst) {
            return None;
        }
        let id = format!("{now_ms}-{}", self.counter.fetch_add(1, Ordering::SeqCst));
        let inputs = Arc::new(Inputs::take(id.clone(), st, soc, now_ms));
        let mut slot = self.slot();
        if !self.on.load(Ordering::SeqCst) {
            return None;
        }
        if let Some((old, Some(result))) = slot.current.replace((inputs, None)) {
            slot.previous = Some((old.id.clone(), result));
        }
        drop(slot);
        Some(Recording { id, began: Instant::now(), effort: Effort::start() })
    }

    /// Ergebnis des Laufs nachtragen (ein inzwischen ausgeschalteter Mitschnitt bleibt leer).
    pub(super) fn finish(&self, run: Recording, native: Result<&Value, &Resolve>) {
        let took = run.began.elapsed();
        let mut result = result_of(native, took);
        if let Some(o) = result.as_object_mut() {
            o.insert("aufwand".into(), run.effort.stop(took));
        }
        if let Some((inputs, slot)) = self.slot().current.as_mut()
            && inputs.id == run.id
        {
            *slot = Some(result);
        }
    }

    /// Antwort der Route; `None` = noch kein Lauf mitgeschnitten. Kennt der Dienst das Paket `known` schon, fehlen die
    /// Anfragen: er fragt alle paar Sekunden, ob das Ergebnis da ist.
    pub(super) fn packet(&self, known: Option<&str>) -> Option<Value> {
        let (inputs, result, previous) = {
            let slot = self.slot();
            let (inputs, result) = slot.current.as_ref()?;
            (inputs.clone(), result.clone(), slot.previous.clone())
        };
        let mut packet = if known == Some(inputs.id.as_str()) { json!({"kennung": inputs.id}) } else { inputs.json() };
        if let Some(o) = packet.as_object_mut() {
            o.insert("ergebnis".into(), result.unwrap_or(Value::Null));
        }
        Some(json!({
            "schema": SCHEMA, "paket": packet,
            "vorheriges": previous.map(|(id, result)| json!({"kennung": id, "ergebnis": result})),
        }))
    }
}

/// Ein laufender Mitschnitt.
pub(super) struct Recording {
    id: String,
    began: Instant,
    effort: Effort,
}

/// Der Teil eines Konfigurationswerts, der ins Paket darf; was nicht darf, steht danach mit Pfad in `omitted`.
fn shareable(path: &str, value: &Value, omitted: &mut Vec<String>) -> Option<Value> {
    let (section, rest) = path.split_once('/').map_or((path, None), |(a, b)| (a, Some(b)));
    if SECTIONS.contains(&section) {
        return Some(value.clone());
    }
    let allowed = LIMITED.iter().find(|(s, _)| *s == section).map_or(&[][..], |(_, keys)| keys);
    match (rest, value) {
        (Some(key), _) if allowed.contains(&key) => Some(value.clone()),
        (None, Value::Object(o)) if !allowed.is_empty() => {
            let (keep, drop): (Vec<_>, Vec<_>) = o.iter().partition(|(k, _)| allowed.contains(&k.as_str()));
            omitted.extend(drop.into_iter().map(|(k, _)| format!("{section}/{k}")));
            Some(Value::Object(keep.into_iter().map(|(k, v)| (k.clone(), v.clone())).collect()))
        }
        _ => {
            omitted.push(path.to_string());
            None
        }
    }
}

impl Inputs {
    fn take(id: String, st: &State, soc: &Map<String, Value>, now_ms: i64) -> Self {
        let mut omitted = Vec::new();
        let mut config: Vec<(String, Value)> = Vec::new();
        let tree = super::default_config();
        let covers = |a: &str, b: &str| a == b || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'));
        for path in ASSUMED {
            if !st.store.config.keys().any(|k| covers(k, path) || covers(path, k))
                && let Some(v) = tree.pointer(&format!("/{path}"))
            {
                config.push((path.to_string(), v.clone()));
            }
        }
        for (path, value) in &st.store.config {
            if let Some(v) = shareable(path, value, &mut omitted) {
                config.push((path.clone(), v));
            }
        }
        // Ein strenges EOS prüft Geräte gegen ihre Höchstzahl. Die Reihenfolge untereinander bleibt (überlappende Pfade).
        config.sort_by_key(|(path, _)| !path.starts_with("devices/max_"));
        let predictions = st
            .store
            .predictions
            .iter()
            .map(|(provider, p)| {
                let columns = p.columns.iter().map(|(c, rows)| (c.clone(), rows.iter().map(|(ms, v)| (*ms, *v)).collect())).collect();
                (provider.clone(), p.tz.clone(), columns)
            })
            .collect();
        Inputs {
            id,
            started_ms: now_ms,
            profiles: st.profiles.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            config,
            omitted,
            predictions,
            measurements: measurements(st),
            soc: soc.clone(),
            vehicle_away: st.vehicle_away.clone(),
            drop_unplannable: st.drop_unplannable,
            soft_memory: !st.soft_memory.is_empty(),
        }
    }

    fn json(&self) -> Value {
        let put = |path: String, body: Option<Value>| {
            let mut o = Map::new();
            o.insert("method".into(), json!("PUT"));
            o.insert("path".into(), Value::String(path));
            if let Some(b) = body {
                o.insert("body".into(), b);
            }
            Value::Object(o)
        };
        let mut requests: Vec<Value> = self.profiles.iter().map(|(k, v)| put(format!("/v1/profile/{k}"), Some(v.clone()))).collect();
        requests.extend(self.config.iter().map(|(k, v)| put(format!("/v1/config/{k}"), Some(v.clone()))));
        for (provider, tz, columns) in &self.predictions {
            let mut rows: BTreeMap<i64, Map<String, Value>> = BTreeMap::new();
            for (col, values) in columns {
                for (ms, v) in values {
                    rows.entry(*ms).or_default().insert(col.clone(), json!(v));
                }
            }
            let data: Map<String, Value> = rows.into_iter().map(|(ms, row)| (crate::jsdate::iso(ms), Value::Object(row))).collect();
            let dtypes: Map<String, Value> = columns.iter().map(|(c, _)| (c.clone(), json!("float64"))).collect();
            let body = json!({"data": data, "dtypes": dtypes, "tz": tz, "datetime_columns": []});
            requests.push(put(format!("/v1/prediction/import/{provider}?force_enable=true"), Some(body)));
        }
        requests.extend(self.measurements.iter().map(|(key, at, v)| {
            put(format!("/v1/measurement/value?datetime={}&key={}&value={v}", super::port::enc(at), super::port::enc(key)), None)
        }));
        json!({
            "kennung": self.id, "beginn": crate::jsdate::iso(self.started_ms), "engine": OHM_ENGINE_VERSION,
            "anfragen": requests, "lauf": {"soc": self.soc}, "abwesenheiten": self.vehicle_away, "ausgelassen": self.omitted,
            "dienst": {"nicht_planbare_geraete_weglassen": self.drop_unplannable, "weiche_reserve_merker": self.soft_memory},
        })
    }
}

/// Messwerte in Zeitfolge: aus dem Verlauf nur Wertwechsel und der letzte Wert (die Geräte melden alle paar Minuten
/// dasselbe), dazu der jeweils aktuelle Wert.
fn measurements(st: &State) -> Vec<(String, String, f64)> {
    let mut out = Vec::new();
    for (key, rows) in &st.history {
        let mut before = None;
        for (ms, v) in rows {
            if before != Some(*v) || rows.keys().next_back() == Some(ms) {
                out.push((key.clone(), crate::jsdate::iso(*ms), *v));
            }
            before = Some(*v);
        }
    }
    for (key, m) in &st.store.measurements {
        if let (Some(at), Some(v)) = (m.get("datetime").and_then(Value::as_str), m.get("value").and_then(Value::as_f64)) {
            let same = |ms: i64| crate::jsdate::date_parse(at) == Some(ms);
            if !st.history.get(key).and_then(|h| h.keys().next_back()).is_some_and(|ms| same(*ms)) {
                out.push((key.clone(), at.to_string(), v));
            }
        }
    }
    out
}
