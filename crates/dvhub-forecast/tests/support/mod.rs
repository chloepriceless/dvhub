//! Abspielen der `dvhub-forecast`-Golden-Vektoren (`testdata/forecast/vectors`, Node 84694cce, Format `dvhub.vector/1`).
#![allow(dead_code)]

use dvhub_vectors::{Ext, Outcome, Vector, diff, is_undefined, same};
use serde_json::Value;
use std::path::PathBuf;

pub fn dir() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/forecast/vectors"))
}

/// Alle Vektoren einer Funktion (Datei = Node-Modulpfad mit Punkten, wie `dvhub_vectors::file_name_of`).
pub fn load(modul: &str, function: &str) -> Vec<Vector> {
    let p = dir().join(dvhub_vectors::file_name_of(modul));
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Vector::parse(l).unwrap_or_else(|e| panic!("{}: {e}", p.display())))
        .filter(|v| v.function == function)
        .collect()
}

/// Argument `i`; `undefined` und fehlend → `None`.
pub fn arg(v: &Vector, i: usize) -> Option<&Value> {
    v.args.get(i).filter(|a| !is_undefined(a))
}

/// Feld eines Options-Objekts (`undefined` → `None`).
pub fn opt<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|o| o.get(key)).filter(|a| !is_undefined(a))
}

/// Ergebnis eines Rust-Aufrufs: Wert oder Wurf (Fehlertext).
pub enum Got {
    Ok(Value),
    Throws(String),
}

/// Spielt alle Vektoren ab und meldet jede Abweichung; `min` = Mindestzahl verglichener Vektoren (gegen leere Dateien).
pub fn replay(modul: &str, function: &str, min: usize, mut f: impl FnMut(&Vector) -> Option<Got>) -> usize {
    let list = load(modul, function);
    let mut checked = 0;
    let mut bad = Vec::new();
    for v in &list {
        if !v.replayable() {
            continue;
        }
        let Some(got) = f(v) else { continue };
        checked += 1;
        match (&v.outcome, got) {
            (Outcome::Returns(want), Got::Ok(have)) => {
                let want = &strip_undefined(want);
                if !same(want, &have) {
                    bad.push(format!(
                        "{} args={} → {}",
                        v.src,
                        short(&Value::Array(v.args.clone())),
                        diff(want, &have).unwrap_or_default()
                    ));
                }
            }
            (Outcome::Throws(_), Got::Throws(_)) => {}
            (Outcome::Throws(t), Got::Ok(have)) => {
                bad.push(format!("{} args={}: Node wirft {t}, Rust liefert {}", v.src, short(&Value::Array(v.args.clone())), short(&have)))
            }
            (Outcome::Returns(want), Got::Throws(e)) => {
                bad.push(format!("{} args={}: Node liefert {}, Rust wirft {e}", v.src, short(&Value::Array(v.args.clone())), short(want)))
            }
            (Outcome::Pending, _) => checked -= 1,
        }
    }
    assert!(
        bad.is_empty(),
        "{modul}#{function}: {} von {checked} weichen ab:\n{}",
        bad.len(),
        bad.iter().take(8).cloned().collect::<Vec<_>>().join("\n")
    );
    assert!(checked >= min, "{modul}#{function}: nur {checked} Vektoren verglichen (erwartet ≥ {min})");
    checked
}

/// JSON-Sicht: ein Objektfeld mit `undefined` gibt es in `JSON.stringify` nicht (Liste: `null`).
pub fn strip_undefined(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            Value::Object(m.iter().filter(|(_, x)| !is_undefined(x)).map(|(k, x)| (k.clone(), strip_undefined(x))).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(strip_undefined).collect()),
        other => other.clone(),
    }
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 400 { format!("{}…", s.chars().take(400).collect::<String>()) } else { s }
}

/// Wert eines Rückrufs (erster Eintrag mit diesem Etikett).
pub fn callback_result<'a>(v: &'a Vector, label: &str) -> Option<&'a Value> {
    v.ext.iter().find_map(|e| match e {
        Ext::Callback { label: l, outcome: Outcome::Returns(r), .. } if l == label => Some(r),
        _ => None,
    })
}

/// Hat der Vektor einen Rückruf mit diesem Etikett?
pub fn has_callback(v: &Vector, label: &str) -> bool {
    v.ext.iter().any(|e| matches!(e, Ext::Callback { label: l, .. } if l == label))
}

pub fn ok(v: Value) -> Option<Got> {
    Some(Got::Ok(v))
}

// ── Sitzungen (Fabriken) abspielen ───────────────────────────────────────────────────────────────────────────────

/// Eingänge einer Sitzung in Aufnahme-Reihenfolge, getrennt nach Art: Rückrufe (Etikett, Argumente, Ergebnis) und
/// Uhr-Lesungen. Rust verbraucht sie in seiner Reihenfolge je Art.
#[derive(Default)]
pub struct Feed {
    pub callbacks: std::sync::Mutex<std::collections::VecDeque<(String, Vec<Value>, Result<Value, Value>)>>,
    pub clocks: std::sync::Mutex<std::collections::VecDeque<f64>>,
    pub mismatches: std::sync::Mutex<Vec<String>>,
}

/// `{"$promise": {"resolved": x}}` → `Ok(x)`, `{"$promise": {"rejected": e}}` → `Err(e)`, sonst der Wert.
pub fn settle(v: &Value) -> Result<Value, Value> {
    match v.get("$promise") {
        Some(p) => match (p.get("resolved"), p.get("rejected")) {
            (Some(r), _) => Ok(r.clone()),
            (_, Some(e)) => Err(e.clone()),
            _ => Ok(Value::Null),
        },
        None => Ok(v.clone()),
    }
}

impl Feed {
    pub fn of(ext: &[Ext]) -> std::sync::Arc<Self> {
        let f = Self::default();
        for e in ext {
            match e {
                Ext::Callback { label, args, outcome, .. } => {
                    let r = match outcome {
                        Outcome::Returns(v) => settle(v),
                        Outcome::Throws(e) => Err(e.clone()),
                        Outcome::Pending => Ok(Value::Null),
                    };
                    f.callbacks.lock().unwrap().push_back((label.clone(), args.clone(), r));
                }
                Ext::Clock { value, .. } => f.clocks.lock().unwrap().push_back(dvhub_vectors::as_f64(value).unwrap_or(f64::NAN)),
                Ext::Call { .. } => {}
            }
        }
        std::sync::Arc::new(f)
    }
    /// Nächster Rückruf mit diesem Etikett-Ende (z. B. `.query`); vergleicht die Argumente mit `check`.
    pub fn next_cb(&self, suffix: &str, got: &[Value]) -> Option<Result<Value, Value>> {
        let mut q = self.callbacks.lock().unwrap();
        let pos = q.iter().position(|(l, _, _)| l.ends_with(suffix))?;
        let (l, want, r) = q.remove(pos)?;
        if !args_match(&want, got) {
            self.mismatches.lock().unwrap().push(format!("{l}: soll {} ist {}", Value::Array(want), Value::Array(got.to_vec())));
        }
        Some(r)
    }
    pub fn now(&self, fallback: f64) -> f64 {
        self.clocks.lock().unwrap().pop_front().unwrap_or(fallback)
    }
}

/// SQL-Texte ohne Rücksicht auf Leerraum vergleichen, sonst wie `same`.
pub fn args_match(want: &[Value], got: &[Value]) -> bool {
    want.len() == got.len()
        && want.iter().zip(got).all(|(w, g)| match (w, g) {
            (Value::String(a), Value::String(b)) => squash(a) == squash(b),
            _ => same(&strip_undefined(w), g),
        })
}

pub fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Datenbank-Attrappe: bedient `query` aus den aufgenommenen `.query`-Rückrufen.
pub struct FeedSql(pub std::sync::Arc<Feed>);

#[async_trait::async_trait]
impl dvhub_forecast::sql::Sql for FeedSql {
    async fn query(&self, sql: &str, params: &[Value]) -> dvhub_forecast::sql::DbResult<dvhub_forecast::sql::Rows> {
        let mut args = vec![serde_json::json!(sql)];
        if !params.is_empty() || !sql.contains("CREATE TABLE") {
            args.push(Value::Array(params.to_vec()));
        }
        let r = self.0.next_cb(".query", &args).ok_or_else(|| dvhub_forecast::sql::DbError::msg("kein Rückruf mehr"))?;
        match r {
            Ok(v) => Ok(dvhub_forecast::sql::Rows {
                rows: v
                    .get("rows")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|x| x.as_object().cloned()).collect())
                    .unwrap_or_default(),
                row_count: v.get("rowCount").and_then(Value::as_u64).unwrap_or(0),
            }),
            Err(e) => Err(dvhub_forecast::sql::DbError::msg(
                e.pointer("/$error/message").and_then(Value::as_str).map_or_else(|| e.to_string(), String::from),
            )),
        }
    }
    /// Node `pool.query(ddl)` ohne Werte: derselbe `.query`-Rückruf, nur der Text.
    async fn batch(&self, sql: &str) -> dvhub_forecast::sql::DbResult<()> {
        self.query(sql, &[]).await.map(|_| ())
    }
}

/// Port-Zugang der Test-Umgebungen: die Produktions-Umsetzung des MQTT-Tunnel-Ports aus `dvhub-iface`
/// ([`dvhub_iface::mqtt_tunnel_port::IoMqttTunnel`], Dev-Abhängigkeit) – der echte Weg
/// (`parse_broker_url` + `mqtt_tunnel::{Endpoint, Tunnel}`), den die TLS-Tests (`mqtt_wetter_tls.rs`)
/// unverändert sehen (TLS-Prüfung, `Fail.twice`).
pub fn io_tunnel() -> dvhub_forecast::env::MqttTunnelGet {
    std::sync::Arc::new(|| -> std::sync::Arc<dyn dvhub_core::ports::MqttTunnelPort> {
        std::sync::Arc::new(dvhub_iface::mqtt_tunnel_port::IoMqttTunnel)
    })
}

/// Umgebung aus einer Sitzung: `getCfg`, `pushLog` und Uhr aus der Aufnahme.
pub fn feed_env(feed: &std::sync::Arc<Feed>) -> dvhub_forecast::env::Env {
    let (a, b, c) = (std::sync::Arc::clone(feed), std::sync::Arc::clone(feed), std::sync::Arc::clone(feed));
    dvhub_forecast::env::Env {
        get_cfg: std::sync::Arc::new(move || a.next_cb("getCfg", &[]).and_then(Result::ok).unwrap_or(Value::Null)),
        now: std::sync::Arc::new(move || b.now(0.0) as i64),
        log: std::sync::Arc::new(move |e, d, level| {
            // Node: `pushLog(event, details[, level])` – die Stufe steht nur da, wo Node sie mitgibt.
            if level == "info" {
                c.next_cb("pushLog", &[serde_json::json!(e), d]);
            } else {
                c.next_cb("pushLog", &[serde_json::json!(e), d, serde_json::json!(level)]);
            }
        }),
        mqtt_tunnel: io_tunnel(),
    }
}

/// Datenbank-Attrappe: merkt sich alle Abfragen, antwortet leer (oder mit `rows` für passende SQL-Teiltexte).
#[derive(Default)]
pub struct RecordSql {
    pub answers: Vec<(String, Vec<Value>)>,
    pub calls: std::sync::Mutex<Vec<(String, Vec<Value>)>>,
}

impl RecordSql {
    pub fn with(answers: Vec<(&str, Vec<Value>)>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { answers: answers.into_iter().map(|(a, b)| (a.to_string(), b)).collect(), ..Self::default() })
    }
    pub fn calls_with(&self, needle: &str) -> Vec<Vec<Value>> {
        self.calls.lock().unwrap().iter().filter(|(s, _)| s.contains(needle)).map(|(_, p)| p.clone()).collect()
    }
}

#[async_trait::async_trait]
impl dvhub_forecast::sql::Sql for RecordSql {
    async fn query(&self, sql: &str, params: &[Value]) -> dvhub_forecast::sql::DbResult<dvhub_forecast::sql::Rows> {
        self.calls.lock().unwrap().push((squash(sql), params.to_vec()));
        for (needle, rows) in &self.answers {
            if sql.contains(needle.as_str()) {
                return Ok(dvhub_forecast::sql::Rows {
                    rows: rows.iter().filter_map(|r| r.as_object().cloned()).collect(),
                    row_count: rows.len() as u64,
                });
            }
        }
        Ok(dvhub_forecast::sql::Rows::default())
    }
    async fn batch(&self, sql: &str) -> dvhub_forecast::sql::DbResult<()> {
        self.query(sql, &[]).await.map(|_| ())
    }
}

/// Umgebung mit fester Konfig/Uhr; Protokoll wird mitgeschrieben.
pub fn test_env(cfg: Value, now: i64) -> (dvhub_forecast::env::Env, std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
    let logs = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let l2 = std::sync::Arc::clone(&logs);
    let env = dvhub_forecast::env::Env {
        get_cfg: std::sync::Arc::new(move || cfg.clone()),
        now: std::sync::Arc::new(move || now),
        log: std::sync::Arc::new(move |e, d, _| l2.lock().unwrap().push((e.to_string(), d))),
        mqtt_tunnel: io_tunnel(),
    };
    (env, logs)
}

/// Ablage über einer Attrappe.
pub async fn test_store(
    env: &dvhub_forecast::env::Env,
    sql: std::sync::Arc<RecordSql>,
) -> std::sync::Arc<dvhub_forecast::forecast_store::ForecastStore> {
    let s = std::sync::Arc::new(dvhub_forecast::forecast_store::ForecastStore::new(env.clone()));
    s.ensure_schema(sql).await.unwrap();
    s
}

/// `store.writePvForecasts` aus der Aufnahme.
pub struct FeedWriter(pub std::sync::Arc<Feed>);

#[async_trait::async_trait]
impl dvhub_forecast::forecast_store::PvForecastWriter for FeedWriter {
    async fn write_pv_forecasts(&self, rows: &[Value]) -> Result<(), String> {
        match self.0.next_cb("writePvForecasts", &[Value::Array(rows.to_vec())]) {
            Some(Ok(_)) | None => Ok(()),
            Some(Err(e)) => Err(e.pointer("/$error/message").and_then(Value::as_str).unwrap_or("").to_string()),
        }
    }
}

// ── Gewollte Abweichung: Forecast.Solar bei mehreren Dachflächen ────────────────────────────────────────────────
// Node setzte den Dienst bei verschieden ausgerichteten Flächen aus (`multi_plane_detailed`), weil der kostenlose
// Zugang je Abruf nur eine Fläche rechnet. DVhub fragt jetzt jede Fläche einzeln ab; er ist damit eingerichtet wie jeder
// andere. Die Node-Aufnahmen bleiben, nur diese eine Aussage wird hier umgeschrieben.

pub const NODE_SKIP: &str = "multi_plane_detailed";

/// Fügt `forecast_solar` an seiner Stelle in eine Liste von Diensten ein.
fn add_forecast_solar(list: &mut Value) {
    let Value::Array(a) = list else { return };
    let order = dvhub_forecast::pv_provider_setup::PV_PROVIDERS;
    let rank = |v: &Value| order.iter().position(|p| v == p);
    let me = Value::from("forecast_solar");
    let at = a.iter().position(|v| rank(v) > rank(&me)).unwrap_or(a.len());
    a.insert(at, me);
}

/// `pvProviderSetup` / `planPvProviders` aus Node so, wie DVhub es jetzt sagt.
pub fn multi_plane_allowed(want: &Value) -> Value {
    let mut w = want.clone();
    let label = w.get("modelLabel").and_then(Value::as_str).unwrap_or_default().to_string();
    let top = if w.get("providers").is_some() { "/providers/forecast_solar" } else { "/forecast_solar" };
    let Some(Value::Object(fs)) = w.pointer_mut(top) else { return w };
    if fs.get("reason") != Some(&Value::from(NODE_SKIP)) {
        return w;
    }
    fs.insert("eligible".into(), true.into());
    fs.insert("reason".into(), Value::Null);
    fs.insert("hint".into(), Value::Null);
    match fs.get("selected").and_then(Value::as_bool) {
        Some(true) => {
            fs.insert("willFetch".into(), true.into());
            add_forecast_solar(&mut w["fetch"]);
        }
        Some(false) => {
            fs.insert("reason".into(), "mode_excludes".into());
            fs.insert(
                "hint".into(),
                format!("nicht Teil der gewählten PV-Prognose-Quelle {label} (Einstellungen → Meine Anlage → PV-Prognose-Quelle)").into(),
            );
        }
        None => {}
    }
    w
}

/// Dieselbe Abweichung in den aufgezeichneten Protokollzeilen einer Sitzung.
pub fn multi_plane_allowed_in_logs(feed: &Feed) {
    let mut fetched = false;
    for (label, args, _) in feed.callbacks.lock().unwrap().iter_mut() {
        if !label.ends_with("pushLog") || args.len() < 2 {
            continue;
        }
        let event = args[0].as_str().unwrap_or_default().to_string();
        let details = &mut args[1];
        if event == "pv_forecast_providers" {
            let excluded = details["excluded"].as_object_mut().unwrap();
            fetched = false;
            if excluded.get("forecast_solar") == Some(&Value::from(NODE_SKIP)) {
                if excluded.values().any(|r| r == "mode_excludes") {
                    excluded.insert("forecast_solar".into(), "mode_excludes".into());
                } else {
                    excluded.remove("forecast_solar");
                    add_forecast_solar(&mut details["active"]);
                    fetched = true;
                }
            }
        } else if event == "pv_forecast_complete" && fetched {
            add_forecast_solar(&mut details["providers"]);
        } else if event == "pv_forecast_setup_changed" && fetched {
            // Wechselt ein anderer Dienst, war Forecast.Solar vorher wie nachher dabei.
            add_forecast_solar(&mut details["before"]);
            add_forecast_solar(&mut details["after"]);
        }
    }
}
