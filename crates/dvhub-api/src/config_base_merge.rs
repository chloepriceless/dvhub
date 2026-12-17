//! `services/config-base-merge.js` @84694cce: drei-Wege-Abgleich beim Speichern (Stand beim Öffnen = `base`,
//! Eingabe = `incoming`, Box = `current`); Konflikte, wo beide geändert haben.

use serde_json::{Map, Value, json};

fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    // `JSON.stringify(a) === JSON.stringify(b)` (undefined === undefined; Schlüsselfolge zählt).
    dvhub_config::js::stringify(a) == dvhub_config::js::stringify(b) && a.is_some() == b.is_some()
}

fn merge(incoming: Option<&Value>, base: Option<&Value>, current: Option<&Value>, conflicts: &mut Vec<Value>, path: &str) -> Option<Value> {
    if same(incoming, base) {
        return current.cloned();
    }
    let (Some(Value::Object(i)), Some(Value::Object(b)), Some(Value::Object(c))) = (incoming, base, current) else {
        if !same(current, base) && !same(current, incoming) {
            let mut o = Map::new();
            o.insert("path".into(), Value::String(path.into()));
            if let Some(v) = incoming {
                o.insert("yours".into(), v.clone());
            }
            if let Some(v) = current {
                o.insert("box".into(), v.clone());
            }
            if let Some(v) = base {
                o.insert("base".into(), v.clone());
            }
            conflicts.push(Value::Object(o));
        }
        return incoming.cloned();
    };
    let mut keys: Vec<&String> = Vec::new();
    for k in c.keys().chain(b.keys()).chain(i.keys()) {
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut out = Map::new();
    for k in keys {
        let p = if path.is_empty() { k.clone() } else { format!("{path}.{k}") };
        if let Some(v) = merge(i.get(k), b.get(k), c.get(k), conflicts, &p) {
            out.insert(k.clone(), v);
        }
    }
    Some(Value::Object(out))
}

/// `mergeAgainstBaseWithConflicts(incoming, base, current)` → `(config, conflicts)`.
pub fn merge_against_base_with_conflicts(incoming: &Value, base: &Value, current: &Value) -> (Value, Vec<Value>) {
    if !incoming.is_object() || !base.is_object() || !current.is_object() {
        return (incoming.clone(), Vec::new());
    }
    let mut conflicts = Vec::new();
    let cfg = merge(Some(incoming), Some(base), Some(current), &mut conflicts, "").unwrap_or(json!({}));
    (cfg, conflicts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drei_wege() {
        let base = json!({"a": 1, "b": 1, "c": {"x": 1}});
        let cur = json!({"a": 2, "b": 1, "c": {"x": 1}, "neu": true});
        let inc = json!({"a": 1, "b": 3, "c": {"x": 1}});
        let (m, k) = merge_against_base_with_conflicts(&inc, &base, &cur);
        assert_eq!(m, json!({"a": 2, "b": 3, "c": {"x": 1}, "neu": true}));
        assert!(k.is_empty());
        let (_, k) = merge_against_base_with_conflicts(&json!({"a": 5}), &base, &cur);
        assert_eq!(k, vec![json!({"path": "a", "yours": 5, "box": 2, "base": 1})]);
    }
}
