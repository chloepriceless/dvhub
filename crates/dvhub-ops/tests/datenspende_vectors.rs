//! Datenspende wie Node @84694cce (`tools/node-vectors/datenspende.mjs`): Fehlerklassen, Spalten-Format, Bereinigung,
//! Quellen-Zustimmung, Bestandsdaten-Umrechnung, `collectSources` und ein Ablauf mit gestelltem Projekt-Server
//! (Einrichtung, Sammeln, Senden mit Fehlern, Nachversand, Trennen, API-Key) – je Schritt Ergebnis, gesendete
//! Anfragen, Protokoll, Sidecar, Warteschlange und Status.

use async_trait::async_trait;
use dvhub_core::state::Slice;
use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_ops::datenspende::{self as ds, Datenspende, LinkArgs, SourceHooks, WallboxView};
use dvhub_ops::datenspende_client::{DsClient, DsError, DsRequest, DsTransport, classify_error, columnar_payload, normalize_client_type};
use dvhub_ops::datenspende_history::{self as hist, Bounds, HistoryDb};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Mutex};

fn vectors() -> Value {
    serde_json::from_str(include_str!("../testdata/datenspende-vectors.json")).expect("json")
}

fn err_info(e: &DsError) -> Value {
    json!({
        "name": e.name(), "code": e.code, "status": e.status, "message": e.message, "serverMessage": e.server_message,
        "step": e.step, "reason": e.reason, "responseKeys": e.response_keys,
    })
}

fn arr(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

#[test]
fn reine_teile_wie_node() {
    let v = vectors();
    for c in arr(&v["classify"]) {
        let got = err_info(&classify_error(c["status"].as_u64().expect("s") as u16, &c["body"]));
        assert_eq!(got, c["out"], "classifyError {c}");
    }
    for c in arr(&v["columnar"]) {
        assert_eq!(columnar_payload(&arr(&c["readings"])), c["out"], "columnarPayload {}", c["readings"]);
    }
    for c in arr(&v["redact"]) {
        let secrets: Vec<Option<String>> = arr(&c["secrets"]).iter().map(|s| s.as_str().map(str::to_string)).collect();
        let text = match &c["text"] {
            Value::Null => String::new(),
            t => t.as_str().expect("t").to_string(),
        };
        assert_eq!(json!(ds::redact_secrets(&text, &secrets)), c["out"], "redactSecrets {c}");
    }
    for c in arr(&v["clientTypes"]) {
        assert_eq!(json!(normalize_client_type(c.get("v"))), c["out"], "normalizeClientType {c}");
    }
    for c in arr(&v["sources"]) {
        let s = Some(&c["sources"]).filter(|x| !x.is_null());
        assert_eq!(ds::enabled_sources(s), c["enabled"], "enabledSources {c}");
        let cons: Vec<bool> = ["gridL1", "gridL3", "grid", "tile:x"].iter().map(|k| ds::reading_consented(s, k)).collect();
        assert_eq!(json!(cons), c["consented"], "readingConsented {c}");
    }
    let rows = arr(&v["slotRows"]);
    let complete: Vec<bool> = rows.iter().map(hist::is_complete_local_slot_row).collect();
    assert_eq!(json!(complete), v["complete"], "isCompleteLocalSlotRow");
    for c in arr(&v["slotCases"]) {
        assert_eq!(json!(hist::slot_rows_to_readings(&rows, &c["sources"])), c["out"], "slotRowsToReadings {}", c["sources"]);
    }
    let live = arr(&v["liveRows"]);
    for c in arr(&v["liveCases"]) {
        assert_eq!(json!(hist::live_rows_to_readings(&live, &c["sources"])), c["out"], "liveRowsToReadings {}", c["sources"]);
    }
    for c in arr(&v["seriesFor"]) {
        assert_eq!(json!(hist::slot_series_for(&c["sources"])), c["slot"]);
        assert_eq!(json!(hist::live_series_for(&c["sources"], &["a".into(), "b".into()])), c["live"]);
    }
}

fn hooks(f: &Value, wallbox: Option<&str>) -> SourceHooks {
    let devices = arr(&f["devices"]);
    let tiles = arr(&f["tiles"]);
    let lps = arr(&f["evccLps"]);
    let wb: Option<WallboxView> = match wallbox {
        Some("evcc") => Some(WallboxView { direct: false, kind: String::new(), label: String::new(), loadpoints: lps }),
        Some("direct") => Some(WallboxView {
            direct: true,
            kind: "goe".into(),
            label: "go-e".into(),
            loadpoints: vec![json!({ "id": 1, "title": null, "chargePowerW": 3700 })],
        }),
        _ => None,
    };
    SourceHooks {
        devices: Some(Arc::new(move || devices.clone())),
        tiles: Some(Arc::new(move || tiles.clone())),
        wallbox: wb.map(|w| Arc::new(move || Some(w.clone())) as Arc<dyn Fn() -> Option<WallboxView> + Send + Sync>),
    }
}

#[test]
fn quellen_wie_node() {
    let v = vectors();
    let now = v["fixtures"]["now"].as_i64().expect("now");
    for c in arr(&v["collectCases"]) {
        let h = hooks(&v["fixtures"], c.get("extra").and_then(Value::as_str));
        let got = ds::collect_sources(&c["payload"], &c["cfg"], now, &h);
        assert_eq!(json!(got), c["out"], "collectSources {}", c["name"]);
    }
}

/// Gestellter Projekt-Server.
#[derive(Default)]
struct Stub {
    answers: Mutex<VecDeque<Value>>,
    sent: Mutex<Vec<DsRequest>>,
    auto: Mutex<u64>,
    on_send: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[async_trait]
impl DsTransport for Stub {
    async fn send(&self, r: DsRequest) -> Result<(u16, String), String> {
        if let Some(f) = self.on_send.lock().expect("l").take() {
            f();
        }
        self.sent.lock().expect("l").push(r.clone());
        let mut a = self.answers.lock().expect("l");
        if a.front().is_some_and(|x| x.get("autoMeters").is_some()) {
            if r.url.ends_with("/meters") {
                let mut n = self.auto.lock().expect("l");
                *n += 1;
                return Ok((201, json!({ "meterId": format!("M-auto-{n}") }).to_string()));
            }
            a.pop_front();
        }
        match a.pop_front() {
            None => Err("ECONNREFUSED".into()),
            Some(x) if x.get("conn").is_some() => Err(x["conn"].as_str().expect("c").into()),
            Some(x) => {
                let body = match x.get("body") {
                    None => String::new(),
                    Some(Value::String(s)) => s.clone(),
                    Some(b) => b.to_string(),
                };
                Ok((x["status"].as_u64().expect("s") as u16, body))
            }
        }
    }
}

/// Abweichung von Node (30.12.2026): Selbst vergebene Namen gehen nicht hinaus, nur Art und laufende Nummer. Verglichen wird die
/// Art; die Nummern prüft `datenspende_betrieb.rs`.
fn only_kind(sent: &Value, node: bool) -> Value {
    let mut sent = sent.clone();
    for request in sent.as_array_mut().expect("Liste") {
        if !request["url"].as_str().is_some_and(|u| u.ends_with("/meters")) {
            continue;
        }
        let kind = match request["body"]["model"].as_str().expect("model") {
            "DVhub-Gerät" => "Gerät",
            "MQTT-Kachel" => "MQTT-Kachel",
            "Wallbox-Ladeleistung" => "Ladepunkt",
            _ => continue,
        };
        let name = request["body"]["name"].as_str().expect("name");
        let number = name.strip_prefix(kind).and_then(|n| n.strip_prefix(' '));
        assert!(node || number.is_some_and(|n| n.parse::<u32>().is_ok()), "eigener Name geht hinaus: {name}");
        request["body"]["name"] = json!(kind);
    }
    sent
}

fn req_json(r: &DsRequest) -> Value {
    let h: Map<String, Value> = r.headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let gzip = r.headers.iter().any(|(k, v)| k == "content-encoding" && v == "gzip");
    let body = r.body.as_ref().map(|b| {
        let bytes = if gzip {
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&b[..]).read_to_end(&mut out).expect("gunzip");
            out
        } else {
            b.clone()
        };
        serde_json::from_slice::<Value>(&bytes).expect("body json")
    });
    json!({ "method": r.method, "url": r.url, "headers": h, "body": body, "gzip": gzip, "redirect": "error" })
}

struct FakeHistory {
    slot: Vec<Value>,
    live: Vec<Value>,
}

fn in_window(ts: Option<&Value>, from: &str, to: &str) -> bool {
    let p = |s: &str| dvhub_ops::jsdate::date_parse(s);
    match (ts.and_then(Value::as_str).and_then(p), p(from), p(to)) {
        (Some(t), Some(f), Some(e)) => t >= f && t < e,
        _ => false,
    }
}

#[async_trait]
impl HistoryDb for FakeHistory {
    async fn bounds(&self, _k: &[String]) -> Result<Bounds, String> {
        Ok(Bounds { first_slot: Some("2026-12-08T09:45:00Z".into()), live_start: Some("2026-12-08T10:15:00Z".into()) })
    }
    async fn slot_rows(&self, from: &str, to: &str, _k: &[String]) -> Result<Vec<Value>, String> {
        Ok(self.slot.iter().filter(|r| in_window(r.get("slot_start_utc"), from, to)).cloned().collect())
    }
    async fn live_rows(&self, from: &str, to: &str, _k: &[String]) -> Result<Vec<Value>, String> {
        Ok(self.live.iter().filter(|r| in_window(r.get("ts_utc"), from, to)).cloned().collect())
    }
}

fn set_cfg(ctx: &Ctx, cfg: &Value) {
    let mut l = (*ctx.config.current()).clone();
    l.raw_config = cfg.clone();
    l.effective_config = cfg.clone();
    ctx.config.publish(l);
}

fn read(dir: &std::path::Path, n: &str) -> Value {
    std::fs::read_to_string(dir.join(n)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

#[tokio::test]
async fn ablauf_wie_node() {
    let v = vectors();
    let dir = std::env::temp_dir().join(format!("dvhub-p16-ds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let clock = Arc::new(FakeClock::new(v["fixtures"]["now"].as_i64().expect("now")));
    let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock.clone(), Paths::for_tests(&dir));
    let victron = ctx.state.writer(Slice::Victron).expect("v");
    let gv = ctx.state.writer(Slice::GridVoltage).expect("gv");
    let meter = ctx.state.writer(Slice::Meter).expect("m");
    let stub = Arc::new(Stub::default());
    let d = Datenspende::with_client(ctx.clone(), DsClient::new("http://127.0.0.1:31699/", stub.clone()), Box::new(|| 0.5), false);
    d.set_hooks(hooks(&v["fixtures"], Some("evcc")));
    let history: Arc<dyn HistoryDb> = Arc::new(FakeHistory { slot: arr(&v["slotRows"]), live: arr(&v["liveRows"]) });
    for s in arr(&v["steps"]) {
        let name = s["name"].as_str().expect("n");
        for a in arr(&s["pre"]) {
            if let Some(n) = a.get("now").and_then(Value::as_i64) {
                clock.set(n);
            }
            if let Some(c) = a.get("cfg") {
                set_cfg(&ctx, c);
            }
            if let Some(p) = a.get("payload") {
                victron.set(p.get("victron").cloned().unwrap_or(Value::Null));
                gv.set(p.get("victron").and_then(|x| x.get("gridVoltage")).cloned().unwrap_or(Value::Null));
                meter.set(p.get("meter").cloned().unwrap_or(Value::Null));
            }
            if a.get("sample") == Some(&json!(true)) {
                d.sample();
            }
            if let Some(b) = a.get("db") {
                d.set_history(if b == true { Some(history.clone()) } else { None });
            }
        }
        stub.answers.lock().expect("l").extend(arr(&s["answers"]));
        let sent_before = stub.sent.lock().expect("l").len();
        let ev_before = ctx.events.recent(10_000).len();
        let call = &s["call"];
        let args = &call["args"];
        let api = |a: &Value| (a["apiKey"].as_str().unwrap_or("").to_string(), a["consent"] == true);
        let r: Result<Value, DsError> = match call["op"].as_str().expect("op") {
            "status" => Ok(d.status()),
            "settings" => Ok(d.settings()),
            "sample" => Ok(d.sample()),
            "flush" => Ok(d.flush().await),
            "link" => d.link(&LinkArgs::from_body(args)).await,
            "linkApiKey" => {
                let (k, c) = api(args);
                d.link_api_key(&k, c).await
            }
            "linkApiKeyCancel" => {
                let d2 = d.clone();
                *stub.on_send.lock().expect("l") = Some(Box::new(move || d2.cancel_pending_link()));
                let (k, c) = api(args);
                d.link_api_key(&k, c).await
            }
            "unlink" => Ok(d.unlink()),
            "startBackfill" => d.start_backfill(),
            "startBackfillRun" => {
                let r = d.start_backfill();
                d.run_backfill().await;
                r
            }
            "stopBackfill" => Ok(d.stop_backfill()),
            op => panic!("{op}"),
        };
        match r {
            Ok(x) => assert_eq!(x, s["result"], "{name}: Ergebnis"),
            Err(e) => assert_eq!(err_info(&e), s["error"], "{name}: Fehler"),
        }
        let sent: Vec<Value> = stub.sent.lock().expect("l")[sent_before..].iter().map(req_json).collect();
        assert_eq!(only_kind(&Value::Array(sent), false), only_kind(&s["sent"], true), "{name}: gesendet");
        let log: Vec<Value> = ctx.events.recent(10_000)[ev_before..].iter().map(|e| json!([e.event, e.details])).collect();
        assert_eq!(Value::Array(log), s["log"], "{name}: Protokoll");
        dvhub_core::durable::settle(std::time::Duration::from_secs(10));
        assert_eq!(read(&dir, ds::SIDECAR_NAME), s["sidecar"], "{name}: Sidecar");
        assert_eq!(read(&dir, ds::QUEUE_NAME), s["queue"], "{name}: Warteschlange");
        assert_eq!(d.status(), s["status"], "{name}: Status");
        assert_eq!(stub.answers.lock().expect("l").len() as u64, s["leftoverAnswers"].as_u64().expect("n"), "{name}: übrige Antworten");
        stub.answers.lock().expect("l").clear();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(ds::SIDECAR_NAME)).expect("sidecar").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "Sidecar nur für den Besitzer");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
