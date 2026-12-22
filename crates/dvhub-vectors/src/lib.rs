//! Golden-Vektoren aus der Node-Testsuite (`testdata/vectors/*.jsonl`, Erzeuger `tools/node-vectors/hook`).
//!
//! Je Zeile ein Aufruf eines Node-Exports: `{modul, fn, args, result | throws, …}`. Fabrikfunktionen sind Sitzungen
//! (`events`): jeder Methodenaufruf mit Ergebnis und den Rückrufen in den Aufrufer (Senken, injizierte Uhr …) in
//! Reihenfolge (`ext`). Uhr-Lesungen stehen mit Wert in `ext` (`{clock, result}`). `impure` = nicht abspielbar
//! (Zufall, versteckter Zustand, …) — solche Vektoren sind nur Beleg, nie Soll.
//!
//! Gedacht als `dev-dependency`: ein Rust-Baustein lädt die Vektoren seines Node-Moduls mit [`load`] und spielt die
//! reinen ([`Vector::replayable`]) gegen die eigene Umsetzung ab; [`same`] vergleicht Werte wie Node (Zahlen nach
//! Wert, Schlüsselreihenfolge egal), [`Cursor`] bedient Rückrufe und Uhr in aufgezeichneter Reihenfolge.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

/// Formatkennung der Vektorzeilen (`v: 1`).
pub const FORMAT: &str = "dvhub.vector/1";

/// Ordner `testdata/vectors` im Workspace.
pub fn vectors_dir() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/vectors"))
}

/// Dateiname je Modul wie `merge.mjs` `fileNameOf`: `services/gate/index.js` → `services.gate.index.jsonl`.
pub fn file_name_of(modul: &str) -> String {
    let base = modul.strip_suffix(".mjs").or_else(|| modul.strip_suffix(".js")).unwrap_or(modul);
    format!("{}.jsonl", base.replace('/', "."))
}

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err(msg: impl Into<String>) -> Error {
    Error(msg.into())
}

// --- PIN.txt -------------------------------------------------------------------------------------------------------------

/// Eine `fn`-Zeile der PIN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinFn {
    pub name: String,
    pub rein: usize,
    pub unrein: usize,
    pub verworfen: usize,
    pub aufrufe: usize,
}

/// Eine `modul`-Zeile der PIN samt ihren `fn`-Zeilen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinModule {
    pub id: String,
    pub datei: String,
    pub vektoren: usize,
    pub rein: usize,
    pub unrein: usize,
    pub sha256: String,
    pub fns: Vec<PinFn>,
}

/// `PIN.txt`: Kopf (`schlüssel=wert`) und je Modul Anzahl und SHA-256.
#[derive(Debug, Clone, Default)]
pub struct Pin {
    pub kopf: BTreeMap<String, String>,
    pub module: Vec<PinModule>,
}

fn kv(parts: &[&str]) -> BTreeMap<String, String> {
    parts.iter().filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn num(m: &BTreeMap<String, String>, k: &str, line: &str) -> Result<usize, Error> {
    m.get(k).and_then(|v| v.parse().ok()).ok_or_else(|| err(format!("PIN: {k} fehlt/ungültig in `{line}`")))
}

impl Pin {
    pub fn parse(text: &str) -> Result<Pin, Error> {
        let mut pin = Pin::default();
        for line in text.lines() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = t.split_whitespace().collect();
            match parts.first().copied() {
                Some("modul") => {
                    let id = parts.get(1).ok_or_else(|| err(format!("PIN: Modul ohne Namen: `{t}`")))?;
                    let m = kv(&parts[2..]);
                    pin.module.push(PinModule {
                        id: (*id).to_string(),
                        datei: m.get("datei").cloned().ok_or_else(|| err(format!("PIN: datei fehlt: `{t}`")))?,
                        vektoren: num(&m, "vektoren", t)?,
                        rein: num(&m, "rein", t)?,
                        unrein: num(&m, "unrein", t)?,
                        sha256: m.get("sha256").cloned().ok_or_else(|| err(format!("PIN: sha256 fehlt: `{t}`")))?,
                        fns: Vec::new(),
                    });
                }
                Some("fn") => {
                    let full = parts.get(1).ok_or_else(|| err(format!("PIN: fn ohne Namen: `{t}`")))?;
                    let (modul, name) = full.rsplit_once('#').ok_or_else(|| err(format!("PIN: fn ohne #: `{t}`")))?;
                    let m = kv(&parts[2..]);
                    let last =
                        pin.module.last_mut().filter(|x| x.id == modul).ok_or_else(|| err(format!("PIN: fn vor ihrem Modul: `{t}`")))?;
                    last.fns.push(PinFn {
                        name: name.to_string(),
                        rein: num(&m, "rein", t)?,
                        unrein: num(&m, "unrein", t)?,
                        verworfen: num(&m, "verworfen", t)?,
                        aufrufe: num(&m, "aufrufe", t)?,
                    });
                }
                _ => {
                    if let Some((k, v)) = t.split_once('=') {
                        pin.kopf.insert(k.to_string(), v.to_string());
                    }
                }
            }
        }
        Ok(pin)
    }

    pub fn read() -> Result<Pin, Error> {
        let p = vectors_dir().join("PIN.txt");
        let text = std::fs::read_to_string(&p).map_err(|e| err(format!("{}: {e}", p.display())))?;
        Pin::parse(&text)
    }

    pub fn modul(&self, id: &str) -> Option<&PinModule> {
        self.module.iter().find(|m| m.id == id)
    }
}

/// SHA-256 (hex) eines Dateiinhalts — wie in der PIN.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

// --- Vektoren ------------------------------------------------------------------------------------------------------------

/// Ausgang eines Aufrufs.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Returns(Value),
    Throws(Value),
    /// Beim Prozessende noch nicht erledigt — nur in Sitzungen mit `impure: ["unsettled", …]` (Beleg, kein Soll).
    Pending,
}

/// Eingang von außen während eines Aufrufs, in Reihenfolge.
#[derive(Debug, Clone, PartialEq)]
pub enum Ext {
    /// Rückruf in den Aufrufer (Etikett = Pfad im Argument, z. B. `0.sinks.inv.write`). `settled`: Zeitmarke, wann
    /// sein Promise erledigt wurde (je Sitzung mit `Event::start`/`end` durchgezählt) — für überlappende Abläufe.
    Callback { label: String, args: Vec<Value>, outcome: Outcome, late: bool, settled: Option<u64> },
    /// Uhr gelesen (`Date.now`, `new Date()`, `Date()`, `performance.now`) mit Wert.
    Clock { label: String, value: Value },
    /// Aufruf eines Zustandslesers (`read-only-guard.js#isReadOnlyMode`) mit Ergebnis.
    Call { target: String, args: Vec<Value>, outcome: Outcome },
}

/// Ein Methodenaufruf in einer Sitzung.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub i: u64,
    pub method: String,
    pub args: Vec<Value>,
    pub outcome: Outcome,
    pub args_after: Option<Vec<Value>>,
    pub is_async: bool,
    /// Reihenfolge Beginn/Ende je Sitzung (nur wenn die Sitzung asynchrone Ereignisse hat).
    pub start: Option<u64>,
    pub end: Option<u64>,
    /// Vor diesem Beginn gab der Aufrufer ab (Microtask-Punkt): erst Offenes weiterlaufen lassen, dann beginnen.
    pub yielded: bool,
    pub ext: Vec<Ext>,
    pub clock: Vec<String>,
    pub impure: Vec<String>,
}

/// Ein Vektor (eine JSONL-Zeile).
#[derive(Debug, Clone, PartialEq)]
pub struct Vector {
    pub modul: String,
    pub function: String,
    pub args: Vec<Value>,
    pub outcome: Outcome,
    pub args_after: Option<Vec<Value>>,
    pub is_async: bool,
    pub ext: Vec<Ext>,
    pub clock: Vec<String>,
    pub notes: Vec<String>,
    pub impure: Vec<String>,
    /// Sitzung (Fabrikfunktion): Methodenaufrufe auf dem Rückgabewert.
    pub events: Option<Vec<Event>>,
    /// Testdatei, aus der der Vektor stammt (nur zur Fehlersuche).
    pub src: String,
}

impl Vector {
    /// Als Soll benutzbar: nicht unrein (Uhr mit Wert ist erlaubt — dann über [`Cursor`] bedienen).
    pub fn replayable(&self) -> bool {
        self.impure.is_empty()
    }
    /// Rein ohne Uhr und ohne Rückrufe: Ergebnis hängt nur von `args` ab.
    pub fn pure_function(&self) -> bool {
        self.replayable() && self.events.is_none() && self.ext.is_empty()
    }
    pub fn returns(&self) -> Option<&Value> {
        match &self.outcome {
            Outcome::Returns(v) => Some(v),
            Outcome::Throws(_) | Outcome::Pending => None,
        }
    }
}

fn obj<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, Error> {
    v.as_object().ok_or_else(|| err(format!("{what}: kein Objekt")))
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn args_of(v: Option<&Value>, what: &str) -> Result<Vec<Value>, Error> {
    v.and_then(Value::as_array).cloned().ok_or_else(|| err(format!("{what}: args fehlt oder keine Liste")))
}

fn outcome_of(m: &Map<String, Value>, what: &str) -> Result<Outcome, Error> {
    outcome_or_pending(m, what, false)
}

/// Wie [`outcome_of`]; `pending_ok`: ein unerledigtes Ereignis (weder result noch throws) ist erlaubt.
fn outcome_or_pending(m: &Map<String, Value>, what: &str, pending_ok: bool) -> Result<Outcome, Error> {
    match (m.get("result"), m.get("throws")) {
        (Some(r), None) => Ok(Outcome::Returns(r.clone())),
        (None, Some(t)) => Ok(Outcome::Throws(t.clone())),
        (None, None) if pending_ok => Ok(Outcome::Pending),
        _ => Err(err(format!("{what}: genau eines von result/throws erwartet"))),
    }
}

fn ext_of(v: Option<&Value>, what: &str) -> Result<Vec<Ext>, Error> {
    let Some(list) = v else { return Ok(Vec::new()) };
    let list = list.as_array().ok_or_else(|| err(format!("{what}: ext keine Liste")))?;
    list.iter()
        .map(|e| {
            let m = obj(e, what)?;
            if let Some(label) = m.get("cb").and_then(Value::as_str) {
                Ok(Ext::Callback {
                    label: label.to_string(),
                    args: args_of(m.get("args"), what)?,
                    outcome: outcome_of(m, what)?,
                    late: m.get("late").and_then(Value::as_bool).unwrap_or(false),
                    settled: m.get("settled").and_then(Value::as_u64),
                })
            } else if let Some(label) = m.get("clock").and_then(Value::as_str) {
                let value = m.get("result").cloned().ok_or_else(|| err(format!("{what}: Uhr ohne Wert")))?;
                Ok(Ext::Clock { label: label.to_string(), value })
            } else if let Some(target) = m.get("call").and_then(Value::as_str) {
                Ok(Ext::Call { target: target.to_string(), args: args_of(m.get("args"), what)?, outcome: outcome_of(m, what)? })
            } else {
                Err(err(format!("{what}: unbekannter ext-Eintrag {e}")))
            }
        })
        .collect()
}

fn u64_of(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_u64)
}

impl Vector {
    /// Eine JSONL-Zeile lesen (prüft die Pflichtfelder).
    pub fn parse(line: &str) -> Result<Vector, Error> {
        let v: Value = serde_json::from_str(line).map_err(|e| err(format!("kein JSON: {e}")))?;
        let m = obj(&v, "Vektor")?;
        if m.get("v").and_then(Value::as_u64) != Some(1) {
            return Err(err("Formatversion v != 1"));
        }
        let modul = m.get("modul").and_then(Value::as_str).ok_or_else(|| err("modul fehlt"))?.to_string();
        let function = m.get("fn").and_then(Value::as_str).ok_or_else(|| err("fn fehlt"))?.to_string();
        let what = format!("{modul}#{function}");
        let impure = strings(m.get("impure"));
        // Unerledigte Ereignisse schreibt der Hook nur in Sitzungen, die er als `unsettled` markiert.
        let pending_ok = impure.iter().any(|f| f == "unsettled");
        let events = match m.get("events") {
            None => None,
            Some(list) => {
                let list = list.as_array().ok_or_else(|| err(format!("{what}: events keine Liste")))?;
                let mut out = Vec::with_capacity(list.len());
                for e in list {
                    let em = obj(e, &what)?;
                    let ew = format!("{what} Ereignis");
                    out.push(Event {
                        i: u64_of(em.get("i")).ok_or_else(|| err(format!("{ew}: i fehlt")))?,
                        method: em.get("m").and_then(Value::as_str).ok_or_else(|| err(format!("{ew}: m fehlt")))?.to_string(),
                        args: args_of(em.get("args"), &ew)?,
                        outcome: outcome_or_pending(em, &ew, pending_ok)?,
                        args_after: em.get("argsAfter").and_then(Value::as_array).cloned(),
                        is_async: em.get("async").and_then(Value::as_bool).unwrap_or(false),
                        start: u64_of(em.get("start")),
                        end: u64_of(em.get("end")),
                        yielded: em.get("yield").and_then(Value::as_bool).unwrap_or(false),
                        ext: ext_of(em.get("ext"), &ew)?,
                        clock: strings(em.get("clock")),
                        impure: strings(em.get("impure")),
                    });
                }
                Some(out)
            }
        };
        Ok(Vector {
            args: args_of(m.get("args"), &what)?,
            outcome: outcome_of(m, &what)?,
            args_after: m.get("argsAfter").and_then(Value::as_array).cloned(),
            is_async: m.get("async").and_then(Value::as_bool).unwrap_or(false),
            ext: ext_of(m.get("ext"), &what)?,
            clock: strings(m.get("clock")),
            notes: strings(m.get("notes")),
            impure,
            events,
            src: m.get("src").and_then(Value::as_str).unwrap_or_default().to_string(),
            modul,
            function,
        })
    }
}

/// Rohinhalt der Vektordatei eines Moduls.
pub fn read_module_file(modul: &str) -> Result<String, Error> {
    let p = vectors_dir().join(file_name_of(modul));
    std::fs::read_to_string(&p).map_err(|e| err(format!("{}: {e}", p.display())))
}

/// Alle Vektoren eines Node-Moduls (z. B. `services/gate/delivery.js`).
pub fn load(modul: &str) -> Result<Vec<Vector>, Error> {
    let text = read_module_file(modul)?;
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(n, l)| Vector::parse(l).map_err(|e| err(format!("{} Zeile {}: {e}", file_name_of(modul), n + 1))))
        .collect()
}

/// Nur die Vektoren einer Funktion.
pub fn load_fn(modul: &str, function: &str) -> Result<Vec<Vector>, Error> {
    Ok(load(modul)?.into_iter().filter(|v| v.function == function).collect())
}

// --- Werte ---------------------------------------------------------------------------------------------------------------

/// Zahl wie in JS: auch `{"$num": "NaN" | "Infinity" | "-Infinity" | "-0"}`.
pub fn as_f64(v: &Value) -> Option<f64> {
    if let Some(x) = v.as_f64() {
        return Some(x);
    }
    match v.as_object()?.get("$num")?.as_str()? {
        "NaN" => Some(f64::NAN),
        "Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        "-0" => Some(-0.0),
        _ => None,
    }
}

/// `{"$undefined": true}`?
pub fn is_undefined(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.len() == 1 && m.get("$undefined") == Some(&Value::Bool(true)))
}

/// Markierter Wert (`$`-Schlüssel), z. B. `tag(v) == Some(("$error", inner))`.
pub fn tag(v: &Value) -> Option<(&str, &Value)> {
    let m = v.as_object()?;
    let (k, x) = m.iter().find(|(k, _)| k.starts_with('$'))?;
    Some((k.as_str(), x))
}

/// Wertgleichheit wie Node: Zahlen nach Wert (1 == 1.0; NaN == NaN; -0 ≠ 0 wie die Kodierung), Objekte ohne
/// Rücksicht auf die Schlüsselreihenfolge, Listen in Reihenfolge.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(_), _) | (_, Value::Number(_)) => match (as_f64(a), as_f64(b)) {
            (Some(x), Some(y)) => (x.is_nan() && y.is_nan()) || (x == y && x.is_sign_negative() == y.is_sign_negative()),
            _ => false,
        },
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same(p, q)),
        (Value::Object(x), Value::Object(y)) => {
            if let (Some(p), Some(q)) = (as_f64(a), as_f64(b)) {
                return (p.is_nan() && q.is_nan()) || (p == q && p.is_sign_negative() == q.is_sign_negative());
            }
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| same(v, w)))
        }
        _ => a == b,
    }
}

/// Erste Abweichung zweier Werte als Pfad (für Fehlermeldungen).
pub fn diff(a: &Value, b: &Value) -> Option<String> {
    fn walk(a: &Value, b: &Value, path: &str) -> Option<String> {
        if same(a, b) {
            return None;
        }
        match (a, b) {
            (Value::Object(x), Value::Object(y)) => {
                for k in x.keys().chain(y.keys()) {
                    match (x.get(k), y.get(k)) {
                        (Some(p), Some(q)) => {
                            if let Some(d) = walk(p, q, &format!("{path}.{k}")) {
                                return Some(d);
                            }
                        }
                        (p, q) => return Some(format!("{path}.{k}: {} ≠ {}", show(p), show(q))),
                    }
                }
                Some(format!("{path}: {a} ≠ {b}"))
            }
            (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
                x.iter().zip(y).enumerate().find_map(|(i, (p, q))| walk(p, q, &format!("{path}[{i}]")))
            }
            _ => Some(format!("{path}: {a} ≠ {b}")),
        }
    }
    fn show(v: Option<&Value>) -> String {
        v.map_or_else(|| "–".to_string(), Value::to_string)
    }
    walk(a, b, "$")
}

// --- Abspielen: Rückrufe und Uhr -----------------------------------------------------------------------------------------

/// Bedient Rückrufe, Uhr und Zustandsleser eines Aufrufs/Ereignisses in aufgezeichneter Reihenfolge (wie `verify.mjs`).
/// [`Cursor::new`]: Zustandsleser (`Ext::Call`) werden übersprungen — die eigene Umsetzung bekommt ihren Zustand
/// anders. [`Cursor::strict`]: auch Zustandsleser müssen in Reihenfolge über [`Cursor::call`] abgerufen werden.
#[derive(Debug)]
pub struct Cursor<'a> {
    ext: &'a [Ext],
    pos: usize,
    name: String,
    strict: bool,
}

impl<'a> Cursor<'a> {
    pub fn new(name: impl Into<String>, ext: &'a [Ext]) -> Self {
        Self { ext, pos: 0, name: name.into(), strict: false }
    }

    pub fn strict(name: impl Into<String>, ext: &'a [Ext]) -> Self {
        Self { ext, pos: 0, name: name.into(), strict: true }
    }

    fn next(&mut self) -> Option<&'a Ext> {
        while !self.strict && matches!(self.ext.get(self.pos), Some(Ext::Call { .. })) {
            self.pos += 1;
        }
        self.ext.get(self.pos)
    }

    /// Nächster Eintrag muss dieser Zustandsleser (`modul#fn`) mit diesen Argumenten sein (nur im strengen Modus).
    pub fn call(&mut self, target: &str, args: &[Value]) -> Result<&'a Outcome, Error> {
        match self.next() {
            Some(Ext::Call { target: t, args: a, outcome }) if t == target => {
                self.pos += 1;
                if a.len() != args.len() || !a.iter().zip(args).all(|(p, q)| same(p, q)) {
                    return Err(err(format!("{}: Zustandsleser {target} mit anderen Argumenten", self.name)));
                }
                Ok(outcome)
            }
            other => Err(err(format!("{}: Zustandsleser {target} erwartet, aufgezeichnet {other:?}", self.name))),
        }
    }

    /// Nächster Eintrag muss dieser Rückruf mit diesen Argumenten sein; liefert den aufgezeichneten Ausgang.
    pub fn callback(&mut self, label: &str, args: &[Value]) -> Result<&'a Outcome, Error> {
        match self.next() {
            Some(Ext::Callback { label: l, args: a, outcome, .. }) if l == label => {
                self.pos += 1;
                if a.len() != args.len() || !a.iter().zip(args).all(|(p, q)| same(p, q)) {
                    let d = a.iter().zip(args).find_map(|(p, q)| diff(p, q)).unwrap_or_else(|| "Anzahl".into());
                    return Err(err(format!("{}: Rückruf {label} mit anderen Argumenten ({d})", self.name)));
                }
                Ok(outcome)
            }
            other => Err(err(format!("{}: Rückruf {label} erwartet, aufgezeichnet {other:?}", self.name))),
        }
    }

    /// Nächster Eintrag muss eine Uhr-Lesung dieser Art sein; liefert den aufgezeichneten Wert.
    pub fn clock(&mut self, label: &str) -> Result<&'a Value, Error> {
        match self.next() {
            Some(Ext::Clock { label: l, value }) if l == label => {
                self.pos += 1;
                Ok(value)
            }
            other => Err(err(format!("{}: Uhr {label} erwartet, aufgezeichnet {other:?}", self.name))),
        }
    }

    /// Alles Aufgezeichnete verbraucht?
    pub fn finish(mut self) -> Result<(), Error> {
        match self.next() {
            None => Ok(()),
            Some(rest) => Err(err(format!("{}: aufgezeichnet, aber nicht abgerufen: {rest:?}", self.name))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gleichheit_wie_node() {
        assert!(same(&json!(1), &json!(1.0)));
        assert!(same(&json!({"a": 1, "b": [1, 2]}), &json!({"b": [1.0, 2], "a": 1})));
        assert!(same(&json!({"$num": "NaN"}), &json!({"$num": "NaN"})));
        assert!(!same(&json!({"$num": "-0"}), &json!(0)));
        assert!(!same(&json!([1, 2]), &json!([2, 1])));
        assert!(!same(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
        assert_eq!(diff(&json!({"a": {"b": 1}}), &json!({"a": {"b": 2}})).as_deref(), Some("$.a.b: 1 ≠ 2"));
    }

    #[test]
    fn dateiname_wie_merge() {
        assert_eq!(file_name_of("services/gate/index.js"), "services.gate.index.jsonl");
        assert_eq!(file_name_of("battery-stages.js"), "battery-stages.jsonl");
    }

    #[test]
    fn zeile_lesen_und_cursor() {
        let line = r#"{"args":[{"$cb":"0"},4],"ext":[{"call":"m.js#x","args":[],"result":false},{"cb":"0","args":[4],"result":40},{"clock":"Date.now","result":5}],"fn":"apply","modul":"mod.js","result":41,"v":1}"#;
        let v = Vector::parse(line).expect("Zeile");
        assert!(v.replayable());
        assert!(!v.pure_function());
        let mut c = Cursor::new("apply", &v.ext);
        assert_eq!(c.callback("0", &[json!(4)]).expect("Rückruf"), &Outcome::Returns(json!(40)));
        assert_eq!(c.clock("Date.now").expect("Uhr"), &json!(5));
        c.finish().expect("verbraucht");
        let mut c = Cursor::new("apply", &v.ext);
        assert!(c.callback("0", &[json!(5)]).is_err());
        let mut c = Cursor::strict("apply", &v.ext);
        assert!(c.callback("0", &[json!(4)]).is_err(), "streng: erst der Zustandsleser");
        let mut c = Cursor::strict("apply", &v.ext);
        assert_eq!(c.call("m.js#x", &[]).expect("Zustandsleser"), &Outcome::Returns(json!(false)));
        c.callback("0", &[json!(4)]).expect("Rückruf");
        c.clock("Date.now").expect("Uhr");
        c.finish().expect("verbraucht");
        assert!(Vector::parse(r#"{"v":1,"modul":"m","fn":"f","args":[],"result":1,"throws":2}"#).is_err());
        // Unerledigtes Ereignis: nur in `unsettled`-Sitzungen.
        let offen = r#"{"v":1,"modul":"m","fn":"f","args":[],"result":{},"events":[{"i":1,"m":"put","args":[],"async":true,"start":1,"end":null}],"impure":["unsettled"]}"#;
        let v = Vector::parse(offen).expect("unsettled lesbar");
        assert_eq!(v.events.as_ref().map(|e| &e[0].outcome), Some(&Outcome::Pending));
        assert!(!v.replayable());
        assert!(Vector::parse(&offen.replace(r#""impure":["unsettled"]"#, r#""impure":[]"#)).is_err());
    }

    #[test]
    fn pin_lesen() {
        let p = Pin::parse(
            "# Kopf\nref=abc\nmodul a.js datei=a.jsonl vektoren=2 rein=1 unrein=1 sha256=00\n  fn a.js#f rein=1 unrein=1 verworfen=0 eindeutig=2 aufrufe=9 zugross=0\n",
        )
        .expect("PIN");
        assert_eq!(p.kopf.get("ref").map(String::as_str), Some("abc"));
        assert_eq!(p.module[0].fns[0], PinFn { name: "f".into(), rein: 1, unrein: 1, verworfen: 0, aufrufe: 9 });
    }
}
