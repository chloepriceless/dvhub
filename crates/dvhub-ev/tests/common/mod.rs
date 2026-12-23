//! Abspielhilfen für die `dvhub-ev`-Vektoren (`testdata/p10/vectors/`, gezogen mit dem Hook @84694cce, siehe
//! `testdata/p10/vectors/PIN-p10.txt`).
#![allow(dead_code)]

use dvhub_ev::sources::EvSources;
use dvhub_vectors::{Ext, Outcome, Vector};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

/// Alle Vektoren einer `dvhub-ev`-Datei.
pub fn load(file: &str) -> Vec<Vector> {
    let p = format!("{}/../../testdata/p10/vectors/{file}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&p)
        .unwrap_or_else(|e| panic!("{p}: {e}"))
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Vector::parse(l).expect("Vektor"))
        .collect()
}

/// Nur reine Vektoren einer Funktion.
pub fn pure(file: &str, function: &str) -> Vec<Vector> {
    load(file).into_iter().filter(|v| v.function == function && v.replayable()).collect()
}

/// `{"$undefined":true}` → `None`.
pub fn undef(v: &Value) -> bool {
    dvhub_vectors::is_undefined(v)
}

/// Erste aufgezeichnete Uhr (`Date.now`).
pub fn clock(ext: &[Ext]) -> Option<f64> {
    ext.iter().find_map(|e| match e {
        Ext::Clock { value, .. } => dvhub_vectors::as_f64(value),
        _ => None,
    })
}

/// Rückgabe eines Vektors.
pub fn result(v: &Vector) -> &Value {
    match &v.outcome {
        Outcome::Returns(r) => r,
        o => panic!("{}: kein Ergebnis ({o:?})", v.src),
    }
}

/// `EvSources` aus einem aufgezeichneten `ctx`: Rückrufe liefern die aufgezeichneten Antworten je Etikett+Argumente
/// in Reihenfolge (danach die letzte erneut), Zustand (`state.optimizer`, `teslamateService.lastUpdateAt`) direkt.
pub struct VecSources {
    ctx: Value,
    prefix: String,
    answers: Mutex<HashMap<String, (VecDeque<Value>, Value)>>,
}

fn key(label: &str, args: &[Value]) -> String {
    format!("{label}|{}", serde_json::to_string(args).unwrap_or_default())
}

fn clean(v: &Value) -> Value {
    if undef(v) { Value::Null } else { v.clone() }
}

impl VecSources {
    /// `prefix` = Etikett-Anfang des ctx-Arguments (`0` für das erste Argument, `@1.0` für Ereignis 1).
    pub fn new(ctx: &Value, prefix: &str, ext: &[Ext]) -> Self {
        let mut answers: HashMap<String, (VecDeque<Value>, Value)> = HashMap::new();
        for e in ext {
            if let Ext::Callback { label, args, outcome: Outcome::Returns(r), .. } = e {
                let ent = answers.entry(key(label, args)).or_insert_with(|| (VecDeque::new(), Value::Null));
                ent.0.push_back(clean(r));
                ent.1 = clean(r);
            }
        }
        Self { ctx: ctx.clone(), prefix: prefix.to_string(), answers: Mutex::new(answers) }
    }

    /// Etikett des Rückrufs an `path` (`{"$cb": "<etikett>"}`), sonst `None` (Methode fehlt).
    fn label(&self, path: &str) -> Option<String> {
        let mut v = &self.ctx;
        for p in path.split('.') {
            v = v.get(p)?;
        }
        v.get("$cb").and_then(Value::as_str).map(str::to_string)
    }

    fn call(&self, path: &str, args: &[Value]) -> Option<Value> {
        let label = self.label(path)?;
        let mut a = self.answers.lock().expect("lock");
        Some(match a.get_mut(&key(&label, args)) {
            Some((q, last)) => q.pop_front().unwrap_or_else(|| last.clone()),
            None => Value::Null,
        })
    }

    fn plain(&self, path: &str) -> Value {
        let mut v = &self.ctx;
        for p in path.split('.') {
            match v.get(p) {
                Some(x) => v = x,
                None => return Value::Null,
            }
        }
        clean(v)
    }
}

impl EvSources for VecSources {
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.call("getCfg", &[]).unwrap_or(Value::Null).into()
    }
    fn optimizer_state(&self) -> Value {
        self.plain("state.optimizer")
    }
    fn teslamate_state(&self) -> Option<Value> {
        self.call("teslamateService.getState", &[])
    }
    fn teslamate_field_updated_at(&self) -> Option<Value> {
        self.call("teslamateService.getFieldUpdatedAt", &[])
    }
    fn teslamate_last_update_at(&self) -> Value {
        self.plain("teslamateService.lastUpdateAt")
    }
    fn main_wallbox_state(&self) -> Option<Value> {
        self.call("mainWallbox.state", &[])
    }
    fn main_wallbox_is_direct(&self) -> bool {
        self.call("mainWallbox.isDirect", &[]) == Some(Value::Bool(true))
    }
    fn main_wallbox_label(&self) -> Value {
        self.call("mainWallbox.label", &[]).unwrap_or(Value::Null)
    }
    fn evcc_loadpoints(&self) -> Option<Value> {
        self.call("evccIntegration.getLoadpoints", &[])
    }
    fn evcc_status(&self) -> Option<Value> {
        self.call("evccIntegration.getStatus", &[])
    }
    fn vehicle_evcc_state(&self) -> Option<Value> {
        self.call("vehicleEvcc.getState", &[])
    }
    fn vehicle_mqtt_state(&self) -> Option<Value> {
        self.call("vehicleMqtt.getState", &[])
    }
    fn vehicle_pull_state(&self, kind: &str) -> Option<Value> {
        self.call("vehiclePull.getState", &[Value::String(kind.into())])
    }
    fn charger_fresh(&self) -> Option<Value> {
        self.call("chargerStatus.fresh", &[])
    }
    fn ev_soc_memory(&self) -> Option<Value> {
        self.call("evSocMemory.get", &[])
    }
}

/// Vergleich mit Node (Schlüsselreihenfolge egal, `$`-Markierungen wie `dvhub_vectors::same`).
pub fn check(v: &Vector, got: &Value, want: &Value, fails: &mut Vec<String>) {
    if !dvhub_vectors::same(got, want) {
        fails.push(format!("{} ({}): {}", v.function, v.src, dvhub_vectors::diff(got, want).unwrap_or_default()));
    }
}

/// Alle Fehler auf einmal melden (höchstens 8 im Text).
pub fn finish(name: &str, n: usize, fails: &[String]) {
    assert!(n > 0, "{name}: keine Vektoren");
    assert!(fails.is_empty(), "{name}: {}/{n} rot:\n{}", fails.len(), fails.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
}
