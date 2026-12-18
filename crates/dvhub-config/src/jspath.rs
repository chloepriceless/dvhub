//! `hasPath` / `getPath` / `setPath` / `deletePath` aus config-model.js (Punkt-Pfade).
//!
//! Löschen nutzt `shift_remove`, damit die Reihenfolge der übrigen Schlüssel bleibt wie in JS
//! (`delete` verschiebt nichts; ein später neu gesetzter Schlüssel landet hinten).

use crate::js;
use serde_json::{Map, Value};

fn parts(path: &str) -> impl Iterator<Item = &str> {
    path.split('.').filter(|p| !p.is_empty())
}

/// `hasPath(obj, path)`: jeder Teil per `in` in Objekt oder Array.
pub fn has(obj: &Value, path: &str) -> bool {
    let ps: Vec<&str> = parts(path).collect();
    let mut cur = obj;
    for (i, part) in ps.iter().enumerate() {
        if !matches!(cur, Value::Object(_) | Value::Array(_)) || !js::value_in(cur, part) {
            return false;
        }
        match js::prop(Some(cur), part) {
            Some(next) => cur = next,
            // `in` über Object.prototype/length: der Wert ist kein Objekt, ein weiterer Teil
            // dahinter fände nichts mehr.
            None => return i + 1 == ps.len(),
        }
    }
    true
}

/// `getPath(obj, path)` (`undefined` = `None`).
pub fn get<'a>(obj: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = obj;
    for part in parts(path) {
        if !matches!(cur, Value::Object(_) | Value::Array(_)) {
            return None;
        }
        cur = js::prop(Some(cur), part)?;
    }
    Some(cur)
}

/// `setPath(obj, path, value)`: fehlende oder nicht-objektige Zwischenstufen werden zu `{}`.
pub fn set(obj: &mut Map<String, Value>, path: &str, value: Value) {
    let ps: Vec<&str> = parts(path).collect();
    let Some((last, init)) = ps.split_last() else {
        return;
    };
    let mut cur = obj;
    for part in init {
        let slot = cur.entry((*part).to_string()).or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        let Value::Object(m) = slot else { return };
        cur = m;
    }
    cur.insert((*last).to_string(), value);
}

/// `deletePath(obj, path)`: nur über einfache Objekte.
pub fn delete(obj: &mut Map<String, Value>, path: &str) {
    let ps: Vec<&str> = parts(path).collect();
    let Some((last, init)) = ps.split_last() else {
        return;
    };
    let mut cur = obj;
    for part in init {
        match cur.get_mut(*part) {
            Some(Value::Object(m)) => cur = m,
            _ => return,
        }
    }
    cur.shift_remove(*last);
}

/// Mutable Sicht auf ein einfaches Objekt unter `path` (alle Stufen einfache Objekte).
pub fn get_obj_mut<'a>(obj: &'a mut Map<String, Value>, path: &str) -> Option<&'a mut Map<String, Value>> {
    let mut cur = obj;
    for part in parts(path) {
        match cur.get_mut(part) {
            Some(Value::Object(m)) => cur = m,
            _ => return None,
        }
    }
    Some(cur)
}
