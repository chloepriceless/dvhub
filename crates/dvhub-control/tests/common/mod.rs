//! Gemeinsame Hilfen der Abspieltests: Vektorwerte (`dvhub.vector/1`, Markierungen mit `$`) in einfaches JSON
//! umsetzen, wie es ein Rust-Baustein als Eingabe sieht.
#![allow(dead_code)]

use dvhub_vectors::{Vector, as_f64, is_undefined, tag};
use serde_json::{Map, Value, json};

/// Vektorwert → JSON, wie ein Leser in Node ihn sieht: `{"$undefined": true}` ist ein fehlender Wert (`None` oben,
/// in Objekten fehlt der Schlüssel, in Listen `null`), `{"$num": "-0"}` wird −0. Andere Markierungen (`NaN`,
/// `Infinity`, `$date`, `$fn`, `$map` …) haben kein JSON-Gegenstück → `Err`.
pub fn plain(v: &Value) -> Result<Option<Value>, String> {
    if is_undefined(v) {
        return Ok(None);
    }
    if let Some((k, _)) = tag(v) {
        if k == "$num" {
            let x = as_f64(v).ok_or("ungültige $num-Markierung")?;
            return if x.is_finite() { Ok(Some(Value::from(x))) } else { Err(format!("{v} ist kein JSON-Wert")) };
        }
        return Err(format!("Markierung {k} hat kein JSON-Gegenstück"));
    }
    Ok(Some(match v {
        Value::Object(m) => {
            let mut out = Map::new();
            for (k, x) in m {
                if let Some(p) = plain(x)? {
                    out.insert(k.clone(), p);
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| plain(x).map(|p| p.unwrap_or(Value::Null))).collect::<Result<_, _>>()?),
        other => other.clone(),
    }))
}

/// Argument `i` als einfaches JSON (`None` = fehlt oder `undefined`).
pub fn arg(v: &Vector, i: usize) -> Result<Option<Value>, String> {
    v.args.get(i).map_or(Ok(None), plain)
}

/// `String(x)` wie in JS (fehlend/`undefined` → `"undefined"`).
pub fn js_string(x: Option<&Value>) -> String {
    dvhub_config::js::to_js_string(x)
}

/// Kurzbeschreibung eines Vektors für Fehlermeldungen.
pub fn who(v: &Vector) -> String {
    let a = serde_json::to_string(&v.args).unwrap_or_default();
    let a = if a.len() > 160 { format!("{}…", &a[..a.char_indices().nth(160).map_or(a.len(), |(i, _)| i)]) } else { a };
    format!("{}({a}) aus {}", v.function, v.src)
}

/// Rust-Zahl → Vektorwert wie `serialize.mjs` (NaN, ±Infinity, −0 als `$num`).
pub fn num(x: f64) -> Value {
    if x.is_nan() {
        json!({"$num": "NaN"})
    } else if x.is_infinite() {
        json!({"$num": if x > 0.0 { "Infinity" } else { "-Infinity" }})
    } else if x == 0.0 && x.is_sign_negative() {
        json!({"$num": "-0"})
    } else {
        Value::from(x)
    }
}

/// `None` → `null`.
pub fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// `new Date(s).getTime()` für ISO-Zeichenketten mit eindeutiger Zone: `YYYY-MM-DD` (UTC laut Spezifikation) oder
/// `YYYY-MM-DDTHH:mm[:ss[.sss]]` mit `Z`/`±HH:mm`. Ohne Zone (Ortszeit des Prozesses) und andere Formen → `Err`
/// (in Rust nicht vorgesehen, Abspieltest soll dann laut scheitern).
pub fn parse_iso_utc(s: &str) -> Result<f64, String> {
    let bad = || format!("Zeitangabe {s:?} nicht als ISO mit Zone lesbar");
    let num = |t: &str| -> Result<i64, String> {
        if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        t.parse::<i64>().map_err(|_| bad())
    };
    let (date, rest) = s.split_at(s.find('T').unwrap_or(s.len()));
    let dp: Vec<&str> = date.split('-').collect();
    if dp.len() != 3 || dp[0].len() != 4 || dp[1].len() != 2 || dp[2].len() != 2 {
        return Err(bad());
    }
    let (y, m, d) = (num(dp[0])?, num(dp[1])?, num(dp[2])?);
    let (m, d) = (u32::try_from(m).map_err(|_| bad())?, u32::try_from(d).map_err(|_| bad())?);
    if !(1..=12).contains(&m) || d < 1 || d > dvhub_control::tz::days_in_month(y, m) {
        return Err(bad());
    }
    let day_ms = dvhub_control::tz::days_from_civil(y, m, d) as f64 * 86_400_000.0;
    if rest.is_empty() {
        return Ok(day_ms);
    }
    let t = &rest[1..];
    let (clock, off_ms) = if let Some(c) = t.strip_suffix('Z') {
        (c, 0i64)
    } else if let Some(p) = t.rfind(['+', '-']) {
        let (c, o) = t.split_at(p);
        let sign = if o.starts_with('-') { -1 } else { 1 };
        let hm: Vec<&str> = o[1..].split(':').collect();
        if hm.len() != 2 {
            return Err(bad());
        }
        (c, sign * (num(hm[0])? * 3_600_000 + num(hm[1])? * 60_000))
    } else {
        return Err(bad());
    };
    let (hms, frac) = clock.split_once('.').unwrap_or((clock, ""));
    let parts: Vec<&str> = hms.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return Err(bad());
    }
    let (h, mi) = (num(parts[0])?, num(parts[1])?);
    let sec = if parts.len() == 3 { num(parts[2])? } else { 0 };
    let ms = if frac.is_empty() { 0 } else { num(&format!("{frac:0<3}")[..3])? };
    if h > 24 || mi > 59 || sec > 59 {
        return Err(bad());
    }
    Ok(day_ms + ((h * 3600 + mi * 60 + sec) * 1000 + ms - off_ms) as f64)
}

/// Wie [`plain`], aber nicht endliche Zahlen (`{"$num": "NaN" | "Infinity" | "-Infinity"}`) werden zu ihrer
/// JS-Zeichenkette (`"NaN"` …), denn `Number("NaN")` ist wieder NaN. Gilt nur für Stellen, die der Leser über
/// `Number(x)` liest – nie über den Wahrheitswert (`"NaN"` ist wahr, NaN falsch). Liefert die Pfade der ersetzten
/// Stellen (z. B. `victron.gridImportW`), damit der Abspieltest sie gegen eine Liste geprüfter Stellen halten kann.
pub fn plain_nonfinite_as_string(v: &Value) -> Result<(Option<Value>, Vec<String>), String> {
    fn walk(v: &Value, path: &str, out: &mut Vec<String>) -> Value {
        if let Some(("$num", _)) = tag(v)
            && let Some(x) = as_f64(v)
            && !x.is_finite()
        {
            out.push(path.to_string());
            return Value::String(dvhub_config::js::number_to_string(x));
        }
        match v {
            Value::Object(m) if tag(v).is_none() => {
                let sep = if path.is_empty() { "" } else { "." };
                Value::Object(m.iter().map(|(k, x)| (k.clone(), walk(x, &format!("{path}{sep}{k}"), out))).collect())
            }
            Value::Array(a) => Value::Array(a.iter().enumerate().map(|(i, x)| walk(x, &format!("{path}[{i}]"), out)).collect()),
            other => other.clone(),
        }
    }
    let mut paths = Vec::new();
    let replaced = walk(v, "", &mut paths);
    Ok((plain(&replaced)?, paths))
}

/// JS `toMs(value)` (tz-fast): Zahl → Zahl, `Date` (`$date`) → Zeit, `null` → 0, fehlend → NaN, Zeichenkette → ISO.
pub fn js_time_ms(v: Option<&Value>) -> Result<f64, String> {
    match v {
        None => Ok(f64::NAN),
        Some(x) if is_undefined(x) => Ok(f64::NAN),
        Some(Value::Null) => Ok(0.0),
        Some(Value::Bool(b)) => Ok(f64::from(u8::from(*b))),
        Some(Value::String(s)) => parse_iso_utc(s),
        Some(x) => match tag(x) {
            Some(("$date", Value::String(s))) => parse_iso_utc(s),
            Some(("$num", _)) => as_f64(x).ok_or_else(|| format!("{x}")),
            _ => x.as_f64().ok_or_else(|| format!("Zeitwert {x} nicht vorgesehen")),
        },
    }
}
