//! Pydantic-Lax-Wandlungen für Werte aus JSON (so, wie EOS sie bei `PUT /v1/config/<pfad>` und
//! beim `POST /v1/optimize`-Rumpf annimmt). Gemessen an pydantic 2 (Python-Eingabe, Lax-Modus):
//! * `int`: ganze Zahl, Gleitkommazahl ohne Nachkommaanteil, Zeichenkette mit ganzer Zahl
//!   (auch "5.0"), `true`/`false` → 1/0; `5.5` wird abgelehnt.
//! * `float`: Zahl, numerische Zeichenkette, `true`/`false`.
//! * `bool`: `true`/`false`, 0/1 (auch 0.0/1.0), Zeichenketten wie "true", "yes", "off".
//! * `str`: nur Zeichenketten.
//! * `Literal[900, 3600]`: Zahl gleichen Werts (900.0 geht), keine Zeichenkette.

use serde_json::Value;

/// `int` (Lax).
pub fn py_int(v: &Value) -> Result<i64, String> {
    match v {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Ok(i);
            }
            let f = n.as_f64().ok_or("Input should be a valid integer")?;
            float_to_int(f)
        }
        Value::String(s) => {
            let t = s.trim();
            if let Ok(i) = t.parse::<i64>() {
                return Ok(i);
            }
            match t.parse::<f64>() {
                Ok(f) if f.is_finite() => float_to_int(f),
                _ => Err("Input should be a valid integer, unable to parse string as an integer".into()),
            }
        }
        _ => Err("Input should be a valid integer".into()),
    }
}

fn float_to_int(f: f64) -> Result<i64, String> {
    if !f.is_finite() {
        return Err("Input should be a finite number".into());
    }
    if f.fract() != 0.0 {
        return Err("Input should be a valid integer, got a number with a fractional part".into());
    }
    Ok(f as i64)
}

/// `Optional[int]`.
pub fn py_opt_int(v: &Value) -> Result<Option<i64>, String> {
    if v.is_null() { Ok(None) } else { py_int(v).map(Some) }
}

/// `float` (Lax).
pub fn py_float(v: &Value) -> Result<f64, String> {
    match v {
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                // Python wandelt int → float korrekt gerundet, wie `as f64`.
                return Ok(i as f64);
            }
            if let Some(u) = n.as_u64() {
                return Ok(u as f64);
            }
            n.as_f64().ok_or_else(|| "Input should be a valid number".into())
        }
        Value::String(s) => {
            let t = s.trim();
            parse_py_float(t).ok_or_else(|| "Input should be a valid number, unable to parse string as a number".into())
        }
        _ => Err("Input should be a valid number".into()),
    }
}

/// `float("…")` wie Python (inkl. "inf", "nan").
fn parse_py_float(t: &str) -> Option<f64> {
    let l = t.to_ascii_lowercase();
    match l.as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        "nan" | "+nan" | "-nan" => Some(f64::NAN),
        _ => t.parse::<f64>().ok(),
    }
}

/// `Optional[float]`.
pub fn py_opt_float(v: &Value) -> Result<Option<f64>, String> {
    if v.is_null() { Ok(None) } else { py_float(v).map(Some) }
}

/// `bool` (Lax).
pub fn py_bool(v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => match n.as_f64() {
            Some(f) if f == 0.0 => Ok(false),
            Some(f) if f == 1.0 => Ok(true),
            _ => Err("Input should be a valid boolean".into()),
        },
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err("Input should be a valid boolean, unable to interpret input".into()),
        },
        _ => Err("Input should be a valid boolean".into()),
    }
}

/// `str`.
pub fn py_str(v: &Value) -> Result<String, String> {
    match v {
        Value::String(s) => Ok(s.clone()),
        _ => Err("Input should be a valid string".into()),
    }
}

/// `Optional[str]`.
pub fn py_opt_str(v: &Value) -> Result<Option<String>, String> {
    if v.is_null() { Ok(None) } else { py_str(v).map(Some) }
}

/// `list[float]`.
pub fn py_float_list(v: &Value) -> Result<Vec<f64>, String> {
    match v {
        Value::Array(items) => items.iter().enumerate().map(|(i, x)| py_float(x).map_err(|e| format!("{i}: {e}"))).collect(),
        _ => Err("Input should be a valid list".into()),
    }
}

/// `Literal[a, b, …]` aus ganzen Zahlen.
pub fn py_int_literal(v: &Value, allowed: &[i64]) -> Result<i64, String> {
    let msg = || {
        let list: Vec<String> = allowed.iter().map(|a| a.to_string()).collect();
        format!("Input should be {}", list.join(" or "))
    };
    match v {
        Value::Bool(_) | Value::String(_) => Err(msg()),
        Value::Number(n) => {
            let f = n.as_f64().ok_or_else(msg)?;
            allowed.iter().copied().find(|a| *a as f64 == f).ok_or_else(msg)
        }
        _ => Err(msg()),
    }
}

/// Zeichenkette aus einer festen Auswahl (Enum mit `use_enum_values`).
pub fn py_str_enum(v: &Value, allowed: &[&str]) -> Result<String, String> {
    match v {
        Value::String(s) if allowed.contains(&s.as_str()) => Ok(s.clone()),
        _ => {
            let list: Vec<String> = allowed.iter().map(|a| format!("'{a}'")).collect();
            Err(format!("Input should be {}", list.join(", ")))
        }
    }
}

/// Feld-Schranken wie `Field(gt=…, ge=…, le=…, lt=…)`.
pub fn check_ge(name: &str, x: f64, bound: f64) -> Result<(), String> {
    if x >= bound { Ok(()) } else { Err(format!("{name}: Input should be greater than or equal to {}", py_num(bound))) }
}
pub fn check_gt(name: &str, x: f64, bound: f64) -> Result<(), String> {
    if x > bound { Ok(()) } else { Err(format!("{name}: Input should be greater than {}", py_num(bound))) }
}
pub fn check_le(name: &str, x: f64, bound: f64) -> Result<(), String> {
    if x <= bound { Ok(()) } else { Err(format!("{name}: Input should be less than or equal to {}", py_num(bound))) }
}
pub fn check_lt(name: &str, x: f64, bound: f64) -> Result<(), String> {
    if x < bound { Ok(()) } else { Err(format!("{name}: Input should be less than {}", py_num(bound))) }
}
pub fn check_finite(name: &str, x: f64) -> Result<(), String> {
    if x.is_finite() { Ok(()) } else { Err(format!("{name}: Input should be a finite number")) }
}

/// Zahl wie Python `str()` für Schranken (0 statt 0.0 bei ganzen Werten aus `ge=0`).
fn py_num(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 { format!("{}", x as i64) } else { format!("{x}") }
}

/// Python-`repr` einer Zeichenkettenliste (`['a', 'b']`).
pub fn py_list_repr(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))).collect();
    format!("[{}]", parts.join(", "))
}
