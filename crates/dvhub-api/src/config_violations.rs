//! Ungültige Werte beim Speichern und Laden (T9-1/T13-1) für Menschen: Feldname, erlaubter Bereich, Einheit.

use crate::config_model;
use dvhub_config::Violation;
use dvhub_config::js::{num, number_to_string, to_js_string};
use serde_json::{Value, json};

/// Grund: ein Feld, das nicht leer sein darf.
pub const REQUIRED: &str = "required";

/// `10000000` → `10.000.000`, `0.5` → `0,5`.
pub(crate) fn de_number(n: f64) -> String {
    let s = number_to_string(n);
    let (int, frac) = s.split_once('.').map_or((s.as_str(), None), |(a, b)| (a, Some(b)));
    let (sign, digits) = int.strip_prefix('-').map_or(("", int), |d| ("-", d));
    let mut out = String::from(sign);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) && digits.bytes().all(|b| b.is_ascii_digit()) {
            out.push('.');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push(',');
        out.push_str(f);
    }
    out
}

/// Klammerzusätze in Beschriftungen, die keine Einheit sind.
const NOT_UNITS: [&str; 10] = ["0/1", "Anzahl", "Auslöser", "Nr.", "optional", "SHIP", "System", "Uhrzeit", "VE.Bus", "α"];

/// Name und Einheit aus einer Feldbeschriftung `Bezugsgrenze (W)`.
fn label_unit(label: &str) -> (&str, Option<&str>) {
    match label.strip_suffix(')').and_then(|l| l.rsplit_once(" (")) {
        Some((name, unit)) if unit.chars().count() <= 12 && !NOT_UNITS.contains(&unit) => (name, Some(unit)),
        _ => (label, None),
    }
}

/// Ein Befund als Objekt für die Oberfläche: `{path, label?, unit?, min?, max?, options?, value?, message}`.
/// `cfg` ist der geprüfte Stand (für den eingegebenen Wert); Werte erscheinen nur bei Zahl- und Auswahlfeldern.
fn field_json(v: &Violation, cfg: &Value) -> Value {
    let def = config_model::config_definition();
    let field = def["fields"].as_array().and_then(|a| a.iter().find(|f| f["path"].as_str() == Some(v.path.as_str())).cloned());
    let strict = v.reason == dvhub_config::sanitize::NOT_A_STRICT_BOOLEAN;
    let boolean = strict || v.reason == dvhub_config::sanitize::NOT_A_BOOLEAN;
    let Some(field) = field else {
        if boolean {
            let given = clip(&to_js_string(v.value.as_ref()));
            return json!({ "path": v.path, "message": format!("{}: „{given}“ ist nicht erlaubt. Erlaubt: ja oder nein.", v.path) });
        }
        if v.protected {
            return json!({ "path": v.path, "message": format!("Abschnitt {} ist unlesbar.", v.path) });
        }
        return json!({ "path": v.path, "message": format!("{}: ungültig ({})", v.path, v.reason) });
    };
    let (name, unit) = label_unit(field["label"].as_str().unwrap_or(&v.path));
    let kind = field["type"].as_str().unwrap_or("");
    let value = v.value.clone().or_else(|| cfg.pointer(&format!("/{}", v.path.replace('.', "/"))).cloned());
    let suffix = unit.map(|u| format!(" {u}")).unwrap_or_default();
    let shown =
        |x: &Value| x.as_f64().map_or_else(|| format!("„{}“", clip(&to_js_string(Some(x)))), |n| format!("{}{suffix}", de_number(n)));
    let mut out = json!({ "path": v.path, "label": name });
    if v.reason == REQUIRED {
        out["message"] = format!("{name}: darf nicht leer sein. Bitte eine Zahl eintragen (0 ist erlaubt).").into();
        return out;
    }
    let rule = match kind {
        "number" => {
            let (lo, hi) = (field["min"].as_f64(), field["max"].as_f64());
            match (lo, hi) {
                (Some(a), Some(b)) => format!("Erlaubt sind {} bis {}{suffix}.", de_number(a), de_number(b)),
                (Some(a), None) => format!("Erlaubt sind Werte ab {}{suffix}.", de_number(a)),
                (None, Some(b)) => format!("Erlaubt sind Werte bis {}{suffix}.", de_number(b)),
                (None, None) => "Erlaubt ist eine Zahl.".to_string(),
            }
        }
        "select" => {
            let o: Vec<String> = field["options"].as_array().into_iter().flatten().map(|o| to_js_string(o.get("value"))).collect();
            out["options"] = json!(o);
            format!("Erlaubt: {}.", o.iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", "))
        }
        _ if strict => "Erlaubt: nur true oder false (Schalter an oder aus).".to_string(),
        _ if boolean => "Erlaubt: ja oder nein.".to_string(),
        _ => format!("({})", v.reason),
    };
    if let Some(u) = unit {
        out["unit"] = u.into();
    }
    for k in ["min", "max"] {
        if let Some(n) = field[k].as_f64() {
            out[k] = num(n);
        }
    }
    let given = value.filter(|x| (boolean || matches!(kind, "number" | "select")) && !x.is_object() && !x.is_array());
    let what = given.as_ref().map_or_else(|| "ungültiger Wert".to_string(), |x| format!("{} ist nicht erlaubt", shown(x)));
    if let Some(x) = given {
        out["value"] = x;
    }
    out["message"] = format!("{name}: {what}. {rule}").into();
    out
}

fn clip(s: &str) -> String {
    if s.chars().count() > 40 { s.chars().take(40).chain(['…']).collect() } else { s.to_string() }
}

fn messages(list: &[Value]) -> String {
    list.iter().filter_map(|f| f["message"].as_str()).collect::<Vec<_>>().join(" ")
}

/// 400-Antwort des Speicherns: `{ok:false, error:"invalid_config_values", detail, fields}`.
pub fn invalid_values_body(v: &[Violation], cfg: &Value) -> Value {
    let fields: Vec<Value> = v.iter().map(|x| field_json(x, cfg)).collect();
    let detail = format!("Es wurde nichts gespeichert, die bisherigen Einstellungen gelten weiter. {}", messages(&fields));
    json!({ "ok": false, "error": "invalid_config_values", "detail": detail, "fields": fields })
}

/// Meldung eines Befunds der geladenen Datei samt dem Wert, der jetzt gilt.
fn message_in_use(v: &Violation, loaded: &dvhub_config::LoadedConfig) -> String {
    let f = field_json(v, &Value::Null);
    let unit = f["unit"].as_str().map(|u| format!(" {u}")).unwrap_or_default();
    let path = if v.path == "security" { "security.lanTrust" } else { &v.path };
    let used = match loaded.effective_config.pointer(&format!("/{}", path.replace('.', "/"))) {
        Some(x) if v.protected && !x.is_null() && !x.is_object() => {
            format!(" Zum Schutz gilt {}{unit}.", x.as_f64().map_or_else(|| to_js_string(Some(x)), de_number))
        }
        _ => " Es gilt die Vorgabe.".to_string(),
    };
    format!("{}{used}", f["message"].as_str().unwrap_or(""))
}

/// Schutzgrenzen, deren Ersatzwert der Kunde noch nicht bestätigt oder geändert hat: `[{path, message}]`.
pub fn open_fields(loaded: &dvhub_config::LoadedConfig) -> Vec<Value> {
    let open = loaded.violations.iter().filter(|v| v.protected);
    open.map(|v| json!({ "path": v.path, "message": message_in_use(v, loaded) })).collect()
}

/// Systemhinweis zu ungültigen Werten in der geladenen Datei, `None` = alles gültig.
pub fn load_warning(loaded: &dvhub_config::LoadedConfig) -> Option<Value> {
    if loaded.violations.is_empty() {
        return None;
    }
    let parts: Vec<String> = loaded.violations.iter().map(|v| message_in_use(v, loaded)).collect();
    let mut w = json!({
        "id": "config_values",
        "message": format!("In der gespeicherten Konfiguration stehen ungültige Werte. Bitte in den Einstellungen prüfen und speichern; bei Schutzgrenzen bleibt der Hinweis, bis genau dieses Feld geändert oder übernommen ist. {}", parts.join(" ")),
    });
    if loaded.violations.iter().any(|v| v.protected) {
        w["severity"] = "error".into();
    }
    Some(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zahlen_und_einheiten() {
        assert_eq!(de_number(10_000_000.0), "10.000.000");
        assert_eq!(de_number(-1000.5), "-1.000,5");
        assert_eq!(de_number(999.0), "999");
        assert_eq!(label_unit("Bezugsgrenze (W)"), ("Bezugsgrenze", Some("W")));
        assert_eq!(label_unit("EOS Generationen"), ("EOS Generationen", None));
        assert_eq!(label_unit("Grenze (nur für Anlagen mit Zähler)").1, None);
        assert_eq!(label_unit("Verkaufs-Viertelstunden (optional)"), ("Verkaufs-Viertelstunden (optional)", None));
    }

    #[test]
    fn geheimnisse_stehen_nie_in_der_meldung() {
        let v = Violation { path: "apiToken".into(), value: None, reason: "is not a string".into(), protected: false };
        let b = invalid_values_body(&[v], &json!({ "apiToken": 123_456_789 }));
        assert!(!b.to_string().contains("123456789"), "{b}");
    }
}
