//! Fassade über HTTP: `dvhub-optimize serve` auf einem freien Port, jeder Endpunkt.
//! Der Erfolgsweg läuft mit `DVHUB_OPTIMIZE_FAKE_RESULT` (Kindprozess liefert ein festes
//! Ergebnis), `DVHUB_OPTIMIZE_FAKE_RECORD` zeigt, welchen Auftrag der Kindprozess bekam.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn scratch(name: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("dvhub-optimize-test-{}-{name}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Server {
    child: Child,
    addr: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(args: &[&str], env: &[(&str, String)]) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dvhub-optimize"));
    cmd.arg("serve").args(["--listen", "127.0.0.1:0"]).args(args).stdout(Stdio::piped()).stderr(Stdio::null());
    for k in ["DVHUB_OPTIMIZE_FAKE_RESULT", "DVHUB_OPTIMIZE_FAKE_ERROR", "DVHUB_OPTIMIZE_FAKE_DELAY_MS", "DVHUB_OPTIMIZE_FAKE_RECORD"] {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let v: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["event"], "listening");
    let addr = v["url"].as_str().unwrap().trim_start_matches("http://").to_string();
    Server { child, addr }
}

/// Kleiner HTTP/1.1-Aufruf; liefert (Status, Rumpf-Text).
fn raw(addr: &str, method: &str, path: &str, body: Option<&[u8]>) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let body = body.unwrap_or(b"");
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes());
    let _ = s.write_all(body);
    let mut buf = Vec::new();
    let _ = s.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf).into_owned();
    let status = text.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (status, body)
}

fn call(addr: &str, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let data = body.map(|b| serde_json::to_vec(&b).unwrap());
    let (st, text) = raw(addr, method, path, data.as_deref());
    let v = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).unwrap() };
    (st, v)
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn now_slot() -> i64 {
    let now = chrono::Utc::now().timestamp_millis();
    now - now.rem_euclid(900_000)
}

fn canned(dir: &Path, tag: &str) -> PathBuf {
    let t0 = now_slot();
    let out = json!({
        "optimize": { "tag": tag, "start_solution": [1.0, 0.0, 2.0], "start_solution_datetime": iso(t0) },
        "plan": { "id": format!("plan-{tag}"), "generated_at": iso(t0), "instructions": [
            { "execution_time": iso(t0), "resource_id": "battery1", "operation_mode_id": "SELF_CONSUMPTION", "operation_mode_factor": 1.0 }
        ] },
        "solution": { "id": format!("sol-{tag}"), "solution": { "data": { iso(t0): { "battery1_soc_factor": 0.48 } } } },
        "runMs": 7,
        "diagnostics": { "fake": true },
    });
    let p = dir.join(format!("canned-{tag}.json"));
    std::fs::write(&p, serde_json::to_vec(&out).unwrap()).unwrap();
    p
}

/// DVhub-artiger Abgleich: Geräte, Raster, Prognosehorizont.
fn sync_config(addr: &str) {
    let puts = [
        ("devices/max_batteries", json!(1)),
        ("devices/max_inverters", json!(1)),
        ("devices/batteries", json!({ "battery1": { "device_id": "battery1", "capacity_wh": 10000, "max_charge_power_w": 5000 } })),
        ("devices/inverters", json!({ "inverter1": { "device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery1" } })),
        ("devices/max_home_appliances", json!(1)),
        ("devices/home_appliances", json!({ "appl_dw": { "device_id": "appl_dw", "consumption_wh": 1500, "duration_h": 2 } })),
        ("optimization/genetic/interval_sec", json!(900)),
        ("prediction/hours", json!(60)),
        ("ems/mode", json!("DISABLED")),
    ];
    for (p, v) in puts {
        let (st, body) = call(addr, "PUT", &format!("/v1/config/{p}"), Some(v));
        assert_eq!(st, 200, "{p}");
        assert_eq!(body, json!({}));
    }
}

fn pv_frame(t0: i64, n: usize, w: f64) -> Value {
    let data: serde_json::Map<String, Value> =
        (0..n).map(|i| (iso(t0 + i as i64 * 900_000), json!({ "pvforecast_ac_power": w + i as f64 }))).collect();
    json!({ "data": data, "dtypes": { "pvforecast_ac_power": "float64" }, "tz": "Europe/Berlin", "datetime_columns": [] })
}

#[test]
fn health_config_und_fehlerfaelle() {
    let dir = scratch("cfg");
    let s = start(&["--state-dir", dir.to_str().unwrap()], &[]);
    let (st, h) = call(&s.addr, "GET", "/v1/health", None);
    assert_eq!(st, 200);
    assert_eq!(h["status"], "alive");
    assert!(h["pid"].as_u64().is_some() && h["started_at"].is_string());
    assert_eq!(h["version"], "0.4.0rc3", "wie EOS v0.4.0rc3");
    assert!(h["energy-management"]["last_run_datetime"].is_null());

    // Frisch: wie EOS 0.4 erkennbar (eos-capabilities.js).
    let (_, c) = call(&s.addr, "GET", "/v1/config", None);
    assert!(c["optimization"]["genetic"].get("interval_sec").is_some());
    assert!(c["optimization"].get("interval").is_none());
    assert!(c["devices"]["batteries"].is_object());
    assert!(c["feedintariff"].get("direct_marketing_enabled").is_some());
    assert!(c["general"].get("timezone_override").is_some());
    assert!(c["ems"].get("notify_url").is_none());

    sync_config(&s.addr);
    let (st, v) = call(&s.addr, "GET", "/v1/config/prediction/hours", None);
    assert_eq!((st, v), (200, json!(60)));
    let (_, inv) = call(&s.addr, "GET", "/v1/config/devices/inverters/inverter1", None);
    assert_eq!(inv["max_power_w"], json!(10000));
    assert!(inv.as_object().unwrap().contains_key("dc_to_ac_efficiency_curve"));
    let (st, v) = call(&s.addr, "GET", "/v1/config/gibt/es/nicht", None);
    assert_eq!(st, 404);
    assert!(v["detail"].is_string());

    // Konfiguration sichern.
    let (st, _) = call(&s.addr, "PUT", "/v1/config/file", None);
    assert_eq!(st, 200);
    let saved: Value = serde_json::from_slice(&std::fs::read(dir.join("config.json")).unwrap()).unwrap();
    assert_eq!(saved["config"]["prediction/hours"], json!(60));

    // Messwerte.
    let (_, keys) = call(&s.addr, "GET", "/v1/measurement/keys", None);
    assert_eq!(keys, json!(["date_time", "battery1-soc-factor", "appl_dw.cycles_completed"]));
    let (st, v) =
        call(&s.addr, "PUT", "/v1/measurement/value?datetime=2026-11-10T12%3A00%3A00Z&key=appl_dw.cycles_completed&value=1", None);
    assert_eq!((st, v), (200, Value::Null));
    let (st, v) = call(&s.addr, "PUT", "/v1/measurement/value?key=ev11-soc-factor&value=0.5", None);
    assert_eq!(st, 404);
    assert!(v["detail"].as_str().unwrap().contains("ev11-soc-factor"));
    let (st, _) = call(&s.addr, "PUT", "/v1/measurement/value?key=battery1-soc-factor&value=abc", None);
    assert_eq!(st, 400);

    // Rumpf-Fehler, unbekannter Endpunkt.
    let (st, v) = raw(&s.addr, "PUT", "/v1/config/ems/interval", Some(b"{kaputt"));
    assert_eq!(st, 400, "{v}");
    let big = vec![b' '; 8 * 1024 * 1024 + 10];
    let (st, _) = raw(&s.addr, "PUT", "/v1/prediction/import/PVForecastImport", Some(&big));
    assert_eq!(st, 413);
    let (st, v) = call(&s.addr, "GET", "/v1/prediction/list", None);
    assert_eq!((st, v), (404, json!({ "detail": "Not Found" })));
    // Noch kein Lauf: kein Plan, wie EOS.
    assert_eq!(call(&s.addr, "GET", "/v1/energy-management/plan", None).0, 404);
    assert_eq!(call(&s.addr, "GET", "/v1/energy-management/optimization/solution", None).0, 404);
    // Server lebt nach allem noch.
    assert_eq!(call(&s.addr, "GET", "/v1/health", None).0, 200);
}

#[test]
fn prognosen_import_reihe_loeschen() {
    let s = start(&[], &[]);
    let t0 = now_slot();
    let (st, v) = call(&s.addr, "PUT", "/v1/prediction/import/PVForecastImport?force_enable=true", Some(pv_frame(t0, 8, 100.0)));
    assert_eq!((st, v), (200, Value::Null));
    // Upsert: zweiter Import überschreibt nur seine Zeitstempel.
    let (st, _) = call(&s.addr, "PUT", "/v1/prediction/import/PVForecastImport", Some(pv_frame(t0 + 900_000, 1, 500.0)));
    assert_eq!(st, 200);
    let (_, ser) = call(&s.addr, "GET", "/v1/prediction/series?key=pvforecast_ac_power", None);
    let data = ser["data"].as_object().unwrap();
    assert_eq!(data.len(), 8);
    assert_eq!(data[&iso(t0)], json!(100.0));
    assert_eq!(data[&iso(t0 + 900_000)], json!(500.0));
    // Mit Datumsgrenze [start, end).
    let q = format!(
        "/v1/prediction/series?key=pvforecast_ac_power&start_datetime={}&end_datetime={}",
        iso(t0 + 900_000),
        iso(t0 + 3 * 900_000)
    );
    let (_, ser) = call(&s.addr, "GET", &q, None);
    assert_eq!(ser["data"].as_object().unwrap().len(), 2);
    // Reihen-Form (start_datetime + interval).
    let reihe = json!({ "start_datetime": iso(t0), "interval": "15 minutes", "elecprice_marketprice_wh": [0.0003, 0.0002, 0.0001] });
    assert_eq!(call(&s.addr, "PUT", "/v1/prediction/import/ElecPriceImport", Some(reihe)).0, 200);
    let (_, keys) = call(&s.addr, "GET", "/v1/prediction/keys", None);
    assert_eq!(keys, json!(["elecprice_marketprice_wh", "pvforecast_ac_power"]));
    // Löschen wie eos-forecast-bridge (alte Preis-Schätzwerte).
    let q = format!(
        "/v1/prediction/range?key=elecprice_marketprice_wh&start_datetime={}&end_datetime={}",
        iso(t0 + 900_000),
        iso(t0 + 10 * 900_000)
    );
    let (st, rest) = call(&s.addr, "DELETE", &q, None);
    assert_eq!(st, 200);
    assert_eq!(rest["data"].as_object().unwrap().len(), 1);
    let (st, _) = call(&s.addr, "DELETE", "/v1/prediction/range?key=feed_in_tariff_wh", None);
    assert_eq!(st, 404, "unbekannter Schlüssel wie EOS (die Bridge nimmt 404 hin)");
    let (st, _) = call(&s.addr, "DELETE", "/v1/prediction/range?key=elecprice_marketprice_wh&start_datetime=morgen", None);
    assert_eq!(st, 400);
    let (st, v) = call(&s.addr, "PUT", "/v1/prediction/import/PVForecastAkkudoktor", Some(pv_frame(t0, 1, 1.0)));
    assert_eq!(st, 404);
    assert_eq!(v["detail"], "Provider 'PVForecastAkkudoktor' not found.");
    assert_eq!(call(&s.addr, "GET", "/v1/prediction/series?key=gibtsnicht", None).0, 404);
}

#[test]
fn lauf_erfolg_warmstart_und_neustart() {
    let dir = scratch("run");
    let state = dir.join("state");
    let rec = dir.join("record.json");
    let env = [
        ("DVHUB_OPTIMIZE_FAKE_RESULT", canned(&dir, "a").display().to_string()),
        ("DVHUB_OPTIMIZE_FAKE_RECORD", rec.display().to_string()),
    ];
    let s = start(&["--state-dir", state.to_str().unwrap(), "--threads", "1"], &env);
    sync_config(&s.addr);
    let t0 = now_slot();
    assert_eq!(call(&s.addr, "PUT", "/v1/prediction/import/PVForecastImport", Some(pv_frame(t0 - 7 * 3_600_000, 40, 1.0))).0, 200);
    let q = format!("/v1/measurement/value?datetime={}&key=appl_dw.cycles_completed&value=1.7", iso(t0));
    assert_eq!(call(&s.addr, "PUT", &q, None).0, 200);

    let (st, opt) = call(&s.addr, "POST", "/v1/optimize", Some(json!({ "soc": { "battery1": 55 } })));
    assert_eq!(st, 200, "{opt}");
    assert_eq!(opt["tag"], "a");
    let (st, plan) = call(&s.addr, "GET", "/v1/energy-management/plan", None);
    assert_eq!((st, plan["id"].clone()), (200, json!("plan-a")));
    let (st, sol) = call(&s.addr, "GET", "/v1/energy-management/optimization/solution", None);
    assert_eq!((st, sol["id"].clone()), (200, json!("sol-a")));

    // Was der Kindprozess bekam: alle Pfade, Prognose-Fenster, Zähler, optimize-Rumpf.
    let first: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    let job = &first["job"];
    let paths: Vec<&str> = job["config"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(paths[0], "devices/max_batteries");
    assert!(paths.contains(&"prediction/hours") && paths.contains(&"ems/mode"));
    let pv = job["predictions"]["PVForecastImport"]["data"].as_object().unwrap();
    // 40 Zeilen ab 7 h zurück; älter als jetzt − 6 h fällt weg (4 oder 5, je nach Minute im Slot).
    assert!((35..=36).contains(&pv.len()), "Zeilen älter als 6 h fallen aus dem Auftrag: {}", pv.len());
    assert_eq!(job["predictions"]["PVForecastImport"]["tz"], "Europe/Berlin");
    assert_eq!(job["measurements"], json!([{ "key": "appl_dw.cycles_completed", "datetime": iso(t0), "value": 1.0 }]));
    assert_eq!(job["optimize"], json!({ "soc": { "battery1": 55 } }));
    assert_eq!(first["options"]["threads"], json!(1));
    assert!(first["options"]["lastStartSolution"].is_null());

    // Zweiter Lauf: Warmstart aus dem ersten Ergebnis (EOS verschiebt seine eigene Lösung).
    let (st, _) = call(&s.addr, "POST", "/v1/optimize", None);
    assert_eq!(st, 200);
    let second: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    assert_eq!(second["options"]["lastStartSolution"]["genes"], json!([1.0, 0.0, 2.0]));
    assert_eq!(second["options"]["lastStartSolution"]["datetime"], json!(iso(t0)));
    assert_eq!(second["job"]["optimize"], json!({}));
    assert!(state.join("last-result.json").exists() && state.join("last-job.json").exists());
    let (st, _) = call(&s.addr, "PUT", "/v1/config/file", None);
    assert_eq!(st, 200);
    let (_, h) = call(&s.addr, "GET", "/v1/health", None);
    assert!(h["energy-management"]["last_run_datetime"].is_string());
    assert_eq!(h["energy-management"]["start_datetime"], json!(iso(t0)), "Laufbeginn auf das 15-min-Raster");
    let pid_before = h["pid"].clone();
    drop(s);

    // Neustart mit demselben Zustandsordner: Plan, Warmstart und gesicherte Konfiguration bleiben.
    let s = start(&["--state-dir", state.to_str().unwrap()], &env);
    let (_, h) = call(&s.addr, "GET", "/v1/health", None);
    assert_ne!(h["pid"], pid_before, "neue pid → DVhub erkennt den Neustart und schickt alles neu");
    let (st, plan) = call(&s.addr, "GET", "/v1/energy-management/plan", None);
    assert_eq!((st, plan["id"].clone()), (200, json!("plan-a")));
    assert_eq!(call(&s.addr, "GET", "/v1/config/prediction/hours", None).1, json!(60));
    let (st, _) = call(&s.addr, "POST", "/v1/optimize", Some(json!({ "soc": { "battery1": 50 } })));
    assert_eq!(st, 200);
    let third: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    assert_eq!(third["options"]["lastStartSolution"]["genes"], json!([1.0, 0.0, 2.0]));
}

#[test]
fn lauf_fehler_frist_und_reihenfolge() {
    // Fehler des Laufs → 503 mit EOS-artigem detail, letzter Plan bleibt.
    let dir = scratch("err");
    let s = start(&[], &[("DVHUB_OPTIMIZE_FAKE_ERROR", "no_solution:keine Lösung gefunden".into())]);
    let (st, v) = call(&s.addr, "POST", "/v1/optimize", Some(json!({})));
    assert_eq!(st, 503);
    assert_eq!(v["detail"], "no_solution: keine Lösung gefunden");
    assert_eq!(call(&s.addr, "GET", "/v1/energy-management/plan", None).0, 404);
    drop(s);

    // Frist: Lauf wird nach --run-timeout-s beendet.
    let env =
        [("DVHUB_OPTIMIZE_FAKE_RESULT", canned(&dir, "slow").display().to_string()), ("DVHUB_OPTIMIZE_FAKE_DELAY_MS", "5000".to_string())];
    let s = start(&["--run-timeout-s", "1"], &env);
    let t = Instant::now();
    let (st, v) = call(&s.addr, "POST", "/v1/optimize", Some(json!({})));
    assert_eq!(st, 503);
    assert!(v["detail"].as_str().unwrap().starts_with("run_timeout"), "{v}");
    assert!(t.elapsed() < Duration::from_secs(4), "abgebrochen statt abgewartet: {:?}", t.elapsed());
    drop(s);

    // Ein Lauf zur Zeit; Gesundheit antwortet währenddessen sofort.
    let env =
        [("DVHUB_OPTIMIZE_FAKE_RESULT", canned(&dir, "b").display().to_string()), ("DVHUB_OPTIMIZE_FAKE_DELAY_MS", "700".to_string())];
    let s = start(&[], &env);
    let addr = s.addr.clone();
    let t = Instant::now();
    let runs: Vec<_> = (0..2)
        .map(|_| {
            let a = addr.clone();
            std::thread::spawn(move || call(&a, "POST", "/v1/optimize", Some(json!({}))).0)
        })
        .collect();
    std::thread::sleep(Duration::from_millis(150));
    let th = Instant::now();
    assert_eq!(call(&addr, "GET", "/v1/health", None).0, 200);
    assert!(th.elapsed() < Duration::from_millis(500), "Gesundheit blockiert: {:?}", th.elapsed());
    for r in runs {
        assert_eq!(r.join().unwrap(), 200);
    }
    assert!(t.elapsed() >= Duration::from_millis(1400), "Läufe nacheinander: {:?}", t.elapsed());
}

fn frame(col: &str, t0: i64, n: usize, f: impl Fn(usize) -> f64) -> Value {
    let data: serde_json::Map<String, Value> = (0..n).map(|i| (iso(t0 + i as i64 * 900_000), json!({ col: f(i) }))).collect();
    json!({ "data": data, "dtypes": { col: "float64" }, "tz": "Europe/Berlin", "datetime_columns": [] })
}

/// E (#1532) bietet die Fassade wie DVhub-EOS an der Akku- und E-Auto-Vorlage an (DVhub erkennt
/// es an `soc_value_steps`, eos-capabilities.js), D braucht kein eigenes Feld
/// (`max_grid_import_power_w` am Wechselrichter). Die main-Felder (#1486) bietet sie nicht an:
/// rc3 verwirft `full_charge_*`/`cell_chemistry`, also zeigt `GET /v1/config` sie nicht.
#[test]
fn geraete_vorlagen_bieten_e_an_ohne_vollladung() {
    let s = start(&[], &[]);
    sync_config(&s.addr);
    let (_, bat) = call(&s.addr, "GET", "/v1/config/devices/batteries/battery1", None);
    assert!(bat.get("soc_value_steps").is_some_and(Value::is_null), "{bat}");
    assert!(bat.get("charge_start_datetime").is_some());
    let ev = json!({ "ev11": { "device_id": "ev11", "capacity_wh": 50000, "soc_value_steps": [[85, 0.25]],
        "full_charge_soc_percentage": 100, "full_charge_interval_days": 14, "cell_chemistry": "LFP" } });
    assert_eq!(call(&s.addr, "PUT", "/v1/config/devices/max_electric_vehicles", Some(json!(1))).0, 200);
    assert_eq!(call(&s.addr, "PUT", "/v1/config/devices/electric_vehicles", Some(ev)).0, 200);
    // Auch über ein einzelnes Gerät nicht. Einen Tiefpfad auf ein main-Feld lehnt rc3 schon beim PUT ab
    // (400, „Field … does not exist in model …“, Referenzfall fullcharge_deep_path_rejected) – die
    // Fassade ebenso, statt ihn zu speichern und am nächsten Lauf zu scheitern (Review 5710e17 [P2]).
    let one = json!({ "device_id": "battery1", "capacity_wh": 10000, "full_charge_allow_grid": true });
    assert_eq!(call(&s.addr, "PUT", "/v1/config/devices/batteries/battery1", Some(one)).0, 200);
    let (st, v) = call(&s.addr, "PUT", "/v1/config/devices/electric_vehicles/ev11/full_charge_detect_percentage", Some(json!(98)));
    assert_eq!(st, 400, "{v}");
    assert_eq!(v["detail"], "Field 'full_charge_detect_percentage' does not exist in model 'BatteriesCommonSettings'.");
    // rc3 antwortet auf jeden abgelehnten PUT mit 400 (Referenzfall err_put_unknown_paths, Review 00dd9e7).
    let (st, v) = call(&s.addr, "PUT", "/v1/config/gibt/es/nicht", Some(json!(1)));
    assert_eq!((st, v["detail"].clone()), (400, json!("Field 'gibt' does not exist in model 'ConfigEOS'.")));
    let (st, v) = call(&s.addr, "PUT", "/v1/config/optimization/genetic/nonsense", Some(json!(5)));
    assert_eq!((st, v["detail"].clone()), (400, json!("Field 'nonsense' does not exist in model 'GeneticCommonSettings'.")));
    assert_eq!(call(&s.addr, "PUT", "/v1/config/devices/electric_vehicles/ev11/max_soc_percentage", Some(json!(90))).0, 200);
    let (_, c) = call(&s.addr, "GET", "/v1/config", None);
    let ev11 = &c["devices"]["electric_vehicles"]["ev11"];
    assert_eq!(ev11["soc_value_steps"], json!([[85, 0.25]]));
    assert_eq!(ev11["max_soc_percentage"], json!(90));
    for (dev, k) in [
        (ev11, "full_charge_soc_percentage"),
        (ev11, "full_charge_interval_days"),
        (ev11, "full_charge_detect_percentage"),
        (ev11, "cell_chemistry"),
        (&c["devices"]["batteries"]["battery1"], "full_charge_allow_grid"),
    ] {
        assert!(dev.get(k).is_none(), "{k} angeboten: {dev}");
    }
    let (_, inv) = call(&s.addr, "GET", "/v1/config/devices/inverters/inverter1", None);
    assert!(inv.get("max_grid_import_power_w").is_some());
}

/// Ein vor 00dd9e7 gespeicherter, von EOS abgelehnter Pfad (`config.json` im Zustandsordner) wird beim
/// Start verworfen; sonst ließe er jeden Lauf scheitern und ließe sich per PUT nicht mehr ersetzen
/// (Review 00dd9e7 [P3]).
#[test]
fn gespeicherter_abgelehnter_pfad_wird_beim_start_verworfen() {
    let dir = scratch("stale");
    let state = dir.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let cfg = json!({ "version": 1, "config": {
        "prediction/hours": 60,
        "devices": { "max_batteries": 1, "batteries": { "battery1": { "capacity_wh": 10000 } } },
        "devices/electric_vehicles/ev11/full_charge_detect_percentage": 98,
        "gibt/es/nicht": 1
    } });
    std::fs::write(state.join("config.json"), serde_json::to_vec(&cfg).unwrap()).unwrap();
    let rec = dir.join("record.json");
    let env = [
        ("DVHUB_OPTIMIZE_FAKE_RESULT", canned(&dir, "s").display().to_string()),
        ("DVHUB_OPTIMIZE_FAKE_RECORD", rec.display().to_string()),
    ];
    let s = start(&["--state-dir", state.to_str().unwrap()], &env);
    assert_eq!(call(&s.addr, "GET", "/v1/config/prediction/hours", None).1, json!(60));
    assert_eq!(call(&s.addr, "POST", "/v1/optimize", Some(json!({}))).0, 200);
    let first: Value = serde_json::from_slice(&std::fs::read(&rec).unwrap()).unwrap();
    let paths: Vec<&str> = first["job"]["config"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(paths, ["prediction/hours", "devices"], "der ganze Abschnitt devices bleibt (Review 9f70eb5)");
    let (st, _) = call(&s.addr, "PUT", "/v1/config/devices", Some(json!({ "max_batteries": 1 })));
    assert_eq!(st, 200);
}

/// `serve` rechnet D und E durch (echtes run_job, kleiner GA): Grenze 2 kW am Wechselrichter,
/// Wertstufen am E-Auto. Plan: jede Akku-Anweisung trägt die Schwelle, jede E-Auto-Anweisung
/// `null`; Ergebnis mit `peak_shaving_wh_per_hour`; Parameter mit den Stufen.
#[test]
fn echter_lauf_mit_netzbezugsgrenze_und_wertstufen() {
    let s = start(&["--threads", "1"], &[]);
    let puts = [
        ("devices/max_batteries", json!(1)),
        ("devices/max_inverters", json!(1)),
        ("devices/max_electric_vehicles", json!(1)),
        ("devices/max_home_appliances", json!(0)),
        (
            "devices/batteries",
            json!({ "battery1": { "device_id": "battery1", "capacity_wh": 10000, "max_charge_power_w": 5000, "min_soc_percentage": 5 } }),
        ),
        (
            "devices/inverters",
            json!({ "inverter1": { "device_id": "inverter1", "max_power_w": 10000, "battery_id": "battery1", "max_grid_import_power_w": 2000 } }),
        ),
        (
            "devices/electric_vehicles",
            json!({ "ev11": { "device_id": "ev11", "capacity_wh": 50000, "max_charge_power_w": 11000,
            "min_soc_percentage": 40, "soc_value_steps": [[85, 0.25]] } }),
        ),
        ("devices/home_appliances", json!({})),
        ("general/timezone_override", json!("Europe/Berlin")),
        ("optimization/genetic/interval_sec", json!(900)),
        ("optimization/genetic/horizon_hours", json!(4)),
        ("optimization/genetic/individuals", json!(10)),
        ("optimization/genetic/generations", json!(10)),
        ("optimization/genetic/seed", json!(7)),
        ("prediction/hours", json!(8)),
        ("pvforecast/provider", json!("PVForecastImport")),
        ("load/provider", json!("LoadImport")),
        ("elecprice/provider", json!("ElecPriceImport")),
        ("feedintariff/provider", json!("FeedInTariffImport")),
    ];
    for (p, v) in puts {
        assert_eq!(call(&s.addr, "PUT", &format!("/v1/config/{p}"), Some(v)).0, 200, "{p}");
    }
    let t0 = now_slot() - 3_600_000;
    let n = 48;
    for (provider, col, f) in [
        ("PVForecastImport", "pvforecast_ac_power", (|i: usize| (i % 8) as f64 * 300.0) as fn(usize) -> f64),
        ("LoadImport", "loadforecast_power_w", |i| 1500.0 + (i % 5) as f64 * 700.0),
        ("ElecPriceImport", "elecprice_marketprice_wh", |i| (25.0 + (i % 7) as f64) / 100_000.0),
        ("FeedInTariffImport", "feed_in_tariff_wh", |_| 0.000_08),
    ] {
        let (st, v) = call(&s.addr, "PUT", &format!("/v1/prediction/import/{provider}"), Some(frame(col, t0, n, f)));
        assert_eq!(st, 200, "{provider}: {v}");
    }
    let (st, opt) = call(&s.addr, "POST", "/v1/optimize", Some(json!({ "soc": { "battery1": 50, "ev11": 30 } })));
    assert_eq!(st, 200, "{opt}");
    assert_eq!(opt["parameters"]["ev"]["soc_value_steps"], json!([[85.0, 0.25]]));
    assert_eq!(opt["parameters"]["inverter"]["max_grid_import_power_w"], json!(2000.0));
    let shaved = opt["result"]["peak_shaving_wh_per_hour"].as_array().map(Vec::len);
    assert_eq!(shaved, opt["result"]["load_wh_per_hour"].as_array().map(Vec::len), "{}", opt["result"]);
    let (st, plan) = call(&s.addr, "GET", "/v1/energy-management/plan", None);
    assert_eq!(st, 200);
    let ins = plan["instructions"].as_array().cloned().unwrap_or_default();
    let of = |id: &str| ins.iter().filter(|i| i["resource_id"] == id).cloned().collect::<Vec<_>>();
    assert!(!of("battery1").is_empty() && !of("ev11").is_empty(), "{plan}");
    assert!(of("battery1").iter().all(|i| i["peak_shaving_threshold_w"] == json!(2000.0)), "{plan}");
    assert!(of("ev11").iter().all(|i| i.get("peak_shaving_threshold_w").is_some_and(Value::is_null)), "{plan}");
}

#[test]
fn echter_lauf_ohne_daten_scheitert_sauber() {
    // Ohne Prüf-Hilfen rechnet run_job; ein leerer Auftrag muss mit 503 + detail scheitern
    // (fehlende Geräte/Prognosen).
    let s = start(&[], &[]);
    let (st, v) = call(&s.addr, "POST", "/v1/optimize", Some(json!({})));
    assert_eq!(st, 503, "{v}");
    assert!(!v["detail"].as_str().unwrap_or("").is_empty());
    assert_eq!(call(&s.addr, "GET", "/v1/health", None).0, 200);
}

/// Befund 08 (14.12.): ein Speicherfehler wird nicht als Erfolg bestätigt.
#[test]
fn fehlgeschlagenes_speichern_der_konfiguration_ist_ein_fehler() {
    let dir = scratch("speichern");
    let s = start(&["--state-dir", dir.to_str().unwrap()], &[]);
    assert_eq!(call(&s.addr, "PUT", "/v1/config/file", None).0, 200);
    // Die Zwischendatei ist ein Ordner: Schreiben scheitert auch als Administrator.
    std::fs::remove_file(dir.join("config.json")).unwrap();
    std::fs::create_dir(dir.join("config.json.tmp")).unwrap();
    assert_eq!(call(&s.addr, "PUT", "/v1/config/file", None).0, 500);
}

/// Befund 08 (14.12.): ein Intervall, dessen Millisekunden überlaufen, beendet den Dienst nicht.
#[test]
fn ueberlaufendes_intervall_beendet_den_dienst_nicht() {
    let s = start(&[], &[]);
    // 2^61 s × 1000 läuft über und ergibt 0.
    assert_eq!(call(&s.addr, "PUT", "/v1/config/optimization/genetic/interval_sec", Some(json!(2_305_843_009_213_693_952_i64))).0, 200);
    assert_eq!(call(&s.addr, "POST", "/v1/optimize", Some(json!({}))).0, 503);
    assert_eq!(call(&s.addr, "GET", "/v1/health", None).0, 200);
}
