//! `services/config-protected-keys.js` @84694cce: Schlüssel mit eigener Route (Portal, Datenspende, Handy-Kopplung,
//! Ortsnetz, Lizenz, Relay) kommen nie über `/api/config` herein; beim Geräte-Tausch reisen die gerätegebundenen mit.

use serde_json::{Map, Value};

pub const BOX_BOUND_KEYS: &[&str] = &["installerPortal", "datenspende", "mobileLink"];
pub const BOX_BOUND_PATHS: &[(&str, &str)] = &[("support", "relay")];
pub const LOCKED_KEYS: &[&str] = &["licensing"];
pub const OWN_ROUTE_KEYS: &[&str] = &["installerPortal", "datenspende", "mobileLink", "ortsnetz", "licensing"];

fn is_obj(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::Object(_)))
}

/// `protectOwnRouteKeys(incoming, current, { isImport })` → mitgebrachte Werte (`carried`).
pub fn protect_own_route_keys(incoming: &mut Map<String, Value>, current: &Value, is_import: bool) -> Map<String, Value> {
    let mut carried = Map::new();
    for key in OWN_ROUTE_KEYS {
        let locked = LOCKED_KEYS.contains(key);
        if is_import && !locked && is_obj(incoming.get(*key)) {
            carried.insert((*key).into(), incoming[*key].clone());
        }
        if is_import && !locked && !BOX_BOUND_KEYS.contains(key) {
            continue;
        }
        match current.get(*key) {
            None => {
                incoming.remove(*key);
            }
            Some(c) => {
                incoming.insert((*key).into(), c.clone());
            }
        }
    }
    for (parent, child) in BOX_BOUND_PATHS {
        let dotted = format!("{parent}.{child}");
        if is_import
            && let Some(Value::Object(p)) = incoming.get(*parent)
            && let Some(c) = p.get(*child)
        {
            carried.insert(dotted.clone(), c.clone());
        }
        match current.get(*parent).and_then(|p| p.get(*child)) {
            None => {
                if let Some(Value::Object(p)) = incoming.get_mut(*parent) {
                    p.remove(*child);
                }
            }
            Some(c) => {
                if !is_obj(incoming.get(*parent)) {
                    incoming.insert((*parent).into(), Value::Object(Map::new()));
                }
                if let Some(Value::Object(p)) = incoming.get_mut(*parent) {
                    p.insert((*child).into(), c.clone());
                }
            }
        }
    }
    carried
}

/// `applyCarriedKeys(incoming, carried)` → übernommene Schlüssel.
pub fn apply_carried_keys(incoming: &mut Map<String, Value>, carried: &Map<String, Value>) -> Vec<String> {
    let mut applied = Vec::new();
    for key in BOX_BOUND_KEYS {
        if !is_obj(carried.get(*key)) {
            continue;
        }
        incoming.insert((*key).into(), carried[*key].clone());
        applied.push((*key).to_string());
    }
    for (parent, child) in BOX_BOUND_PATHS {
        let dotted = format!("{parent}.{child}");
        let Some(v) = carried.get(&dotted) else { continue };
        if !is_obj(incoming.get(*parent)) {
            incoming.insert((*parent).into(), Value::Object(Map::new()));
        }
        if let Some(Value::Object(p)) = incoming.get_mut(*parent) {
            p.insert((*child).into(), v.clone());
        }
        applied.push(dotted);
    }
    applied
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn eigene_schluessel_bleiben() {
        let cur = json!({"licensing": {"k": 1}, "support": {"relay": {"id": "a"}}});
        let mut inc = json!({"licensing": {"k": 2}, "datenspende": {"x": 1}, "ortsnetz": {"y": 1}, "support": {"relay": {"id": "b"}}})
            .as_object()
            .cloned()
            .unwrap_or_default();
        let carried = protect_own_route_keys(&mut inc, &cur, true);
        assert_eq!(Value::Object(inc.clone()), json!({"licensing": {"k": 1}, "ortsnetz": {"y": 1}, "support": {"relay": {"id": "a"}}}));
        assert_eq!(Value::Object(carried.clone()), json!({"datenspende": {"x": 1}, "ortsnetz": {"y": 1}, "support.relay": {"id": "b"}}));
        assert_eq!(apply_carried_keys(&mut inc, &carried), vec!["datenspende", "support.relay"]);
    }
}
