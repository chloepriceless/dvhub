//! Prognosestände mit Vorlauf: Was sagte ein Dienst am Vortag, am Morgen, eine Stunde vorher über eine Viertelstunde?
//! Nur so lässt sich die Güte je Vorlauf ehrlich messen. Gespeichert werden nur Viertelstunden mit Sonne über dem Horizont,
//! bis sieben Tage voraus; ein unveränderter Stand wird nicht noch einmal geschrieben.

use crate::env::Env;
use crate::forecast_store::ForecastStore;
use crate::js;
use crate::pvlib::solar_position;
use crate::tz;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const Q: i64 = 15 * 60_000;
const HOUR: i64 = 60 * 60_000;
const DAY: i64 = 24 * HOUR;
const HORIZON: i64 = 7 * DAY;
/// Spalten in der Reihenfolge der Ablage.
pub const COLUMNS: [&str; 13] =
    ["d0", "d1", "d2", "d3", "d4", "d5", "i09", "i12", "r60", "r0", "d0_issued_at", "r60_issued_at", "r0_issued_at"];

/// `forecast.pv.vintages.retentionDays`: 30 bis 60 Tage, ab Werk 45.
pub fn retention_days(cfg: &Value) -> i64 {
    let v = cfg.pointer("/forecast/pv/vintages/retentionDays").filter(|v| !v.is_null() && v.as_str() != Some(""));
    let n = v.map(|v| js::number(Some(v))).filter(|x| x.is_finite());
    n.map_or(45, |n| (n.round() as i64).clamp(30, 60))
}

/// Zeilen aus einem Stand `issued_at` (Epoch-ms) einer Reihe: je Viertelstunde die Vorläufe, für die er zählt.
pub fn rows_for(layer: &str, slots: &[Value], issued_at: i64, location: (f64, f64), zone: &str) -> Vec<Value> {
    let local = |day_ms: i64, hour: i64| {
        let date = tz::local_date(day_ms, "UTC");
        js::date_parse_tag_ueberlauf(&format!("{date}T{hour:02}:00:00Z")).map(|wall| tz::local_wall_to_utc(wall, zone))
    };
    let mut rows = Vec::new();
    for s in slots {
        let (Some(t), w) = (js::ts_of(s.get("ts_utc")), js::number(s.get("power_w"))) else { continue };
        // Vorbei (kein Vorlauf mehr), zu weit weg oder kein Viertelstundenbeginn.
        if !w.is_finite() || t.rem_euclid(Q) != 0 || t - issued_at > HORIZON || t <= issued_at - Q {
            continue;
        }
        if solar_position((t + Q / 2) as f64 / 1000.0, location.0, location.1, 1013.25, 12.0).0 >= 90.0 {
            continue;
        }
        let Some(noon) = js::date_parse_tag_ueberlauf(&format!("{}T12:00:00Z", tz::local_date(t, zone))) else { continue };
        let v = js::jnum((w * 10.0).round() / 10.0);
        let issued = json!(js::iso(issued_at));
        let mut row = Map::new();
        for k in 0..6 {
            if local(noon - k * DAY, 6).is_some_and(|cut| issued_at < cut) {
                row.insert(format!("d{k}"), v.clone());
            }
        }
        if row.contains_key("d0") {
            row.insert("d0_issued_at".into(), issued.clone());
        }
        for (name, hour) in [("i09", 9), ("i12", 12)] {
            if t > issued_at && local(noon, hour).is_some_and(|cut| issued_at < cut) {
                row.insert(name.into(), v.clone());
            }
        }
        if issued_at <= t - HOUR {
            row.insert("r60".into(), v.clone());
            row.insert("r60_issued_at".into(), issued.clone());
        }
        if issued_at < t {
            row.insert("r0".into(), v.clone());
            row.insert("r0_issued_at".into(), issued.clone());
        }
        if !row.is_empty() {
            row.insert("layer".into(), json!(layer));
            row.insert("slot_utc".into(), json!(js::iso(t)));
            rows.push(Value::Object(row));
        }
    }
    rows
}

/// Fingerabdruck einer Reihe: jede Viertelstunde mit ihrem Wert.
fn signature(slots: &[Value]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for s in slots {
        s.get("ts_utc").and_then(Value::as_str).hash(&mut h);
        ((js::number(s.get("power_w")) * 10.0).round() as i64).hash(&mut h);
    }
    h.finish()
}

pub struct PvVintages {
    env: Env,
    store: Arc<ForecastStore>,
    written: Mutex<HashMap<String, u64>>,
    pruned: Mutex<Option<String>>,
}

impl PvVintages {
    pub fn new(env: Env, store: Arc<ForecastStore>) -> Self {
        Self { env, store, written: Mutex::default(), pruned: Mutex::default() }
    }

    /// Legt die Reihen (`Name → Viertelstunden`) als Stand von jetzt ab. Fehler werden protokolliert, beim nächsten Stand
    /// wird es erneut versucht.
    pub async fn record(&self, layers: &Map<String, Value>) {
        let cfg = self.env.cfg();
        let now = self.env.now();
        let zone = tz::process_tz();
        self.prune(&cfg, now, &zone).await;
        let Some(location) = crate::weather_fetch::resolve_weather_location(&cfg)
            .map(|l| (js::number(l.get("lat")), js::number(l.get("lon"))))
            .filter(|(a, b)| a.is_finite() && b.is_finite())
        else {
            return;
        };
        let (mut rows, mut changed) = (Vec::new(), Vec::new());
        {
            let written = self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            for (layer, slots) in layers {
                let Some(slots) = slots.as_array().filter(|s| !s.is_empty()) else { continue };
                let sig = signature(slots);
                if written.get(layer) != Some(&sig) {
                    rows.extend(rows_for(layer, slots, now, location, &zone));
                    changed.push((layer.clone(), sig));
                }
            }
        }
        if rows.is_empty() {
            return;
        }
        match self.store.upsert_vintages(&rows).await {
            Ok(()) => self.written.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(changed),
            Err(e) => self.env.log("pv_vintages_write_error", json!({ "error": e.message })),
        }
    }

    /// Einmal je Ortstag: alles vor der Aufbewahrungsfrist löschen.
    async fn prune(&self, cfg: &Value, now: i64, zone: &str) {
        let today = tz::local_date(now, zone);
        if self.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() == Some(&today) {
            return;
        }
        match self.store.prune_vintages(&js::iso(now - retention_days(cfg) * DAY)).await {
            Ok(()) => *self.pruned.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(today),
            Err(e) => self.env.log("pv_vintages_prune_error", json!({ "error": e.message })),
        }
    }
}
