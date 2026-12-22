//! E2E der EOS-evcc-Brücke im Dienst-Aufbau (`dvhub_ev::services`): Treiber über `ctx.ports.charger_adapters`,
//! Lösung über `ctx.ports.eos_solution`, Deckel über `ctx.ports.grid`/`p14a_view`, Not-Halt über
//! `ctx.ports.evcc_bridge.emergency_stop()` – gegen eine Attrappen-Box (HTTP auf 127.0.0.1, Port 310xx).
//!
//! Der Test-Treiber steht für `dvhub-devices`: er spricht die Box über HTTP an und verhält sich am Not-Halt wie das Tor
//! (`haltNeutralize` nur mit dem Lauf aus `halt_release::current("wallbox")`, sonst gesperrt und nichts gesendet).
//! Nie ein echtes Gerät, nie eine echte evcc-Instanz.

use async_trait::async_trait;
use dvhub_core::ports::{
    AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, EosSolutionView, GridConstraints, GridLimits, LicenseStatus, LicenseView,
    P14aView, StopOpts,
};
use dvhub_core::{Ctx, Paths, empty_config};
use dvhub_record::write::{Loop, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const T0: i64 = 1_790_071_200_000; // 2026-09-22T10:00:00Z

/// Attrappen-Box: merkt jede Anfrage, Zustand `charging`/`currentA`.
#[derive(Default)]
struct BoxState {
    charging: bool,
    current_a: Option<f64>,
    requests: Vec<String>,
}
type Shared = Arc<Mutex<BoxState>>;

fn lk(s: &Shared) -> std::sync::MutexGuard<'_, BoxState> {
    s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn start_box(port: u16) -> Shared {
    let st: Shared = Arc::default();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.expect("Port frei");
    let s = st.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let s = s.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let body = {
                    let mut g = lk(&s);
                    g.requests.push(path.clone());
                    if let Some(a) = path.strip_prefix("/charge?amps=") {
                        g.charging = true;
                        g.current_a = a.parse().ok();
                    } else if path == "/stop" {
                        g.charging = false;
                    }
                    json!({"ok": true, "connected": true, "charging": g.charging, "currentA": g.current_a})
                };
                let b = body.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
                    b.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    st
}

async fn http_get(port: u16, path: &str) -> Result<Value, String> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.map_err(|e| e.to_string())?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n").as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    let mut out = String::new();
    s.read_to_string(&mut out).await.map_err(|e| e.to_string())?;
    let body = out.split("\r\n\r\n").nth(1).unwrap_or("");
    serde_json::from_str(body).map_err(|e| e.to_string())
}

/// Treiber wie `dvhub-devices` (go-e-artig, mit `dvhubState`), Writes am Not-Halt wie das Tor.
struct TestBox {
    ctx: Ctx,
    port: u16,
    /// Je Aufruf: Methode, gesendet?
    calls: Arc<Mutex<Vec<(String, bool)>>>,
}

impl TestBox {
    async fn write(&self, m: &str, path: &str) -> Result<Value, String> {
        let pass = !self.ctx.gate.is_halted() || dvhub_core::halt_release::current("wallbox").is_some();
        self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((m.to_string(), pass));
        if !pass {
            return Ok(json!({"ok": false, "error": "not_halt"}));
        }
        http_get(self.port, path).await
    }
}

#[async_trait]
impl ChargerAdapter for TestBox {
    fn kind(&self) -> String {
        "goe".into()
    }
    fn caps(&self) -> AdapterCaps {
        AdapterCaps { dvhub_state: true, ..AdapterCaps::BASIC }
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn status(&self, _fresh: bool) -> Result<Value, String> {
        http_get(self.port, "/status").await
    }
    async fn charge(&self, amps: f64, _o: ChargeOpts) -> Result<Value, String> {
        self.write("charge", &format!("/charge?amps={amps}")).await
    }
    async fn stop(&self, _o: StopOpts) -> Result<Value, String> {
        self.write("stop", "/stop").await
    }
    async fn release(&self) -> Result<Value, String> {
        self.write("release", "/release").await
    }
    async fn dvhub_state(&self, _r: &Value) -> Result<Value, String> {
        let st = http_get(self.port, "/status").await?;
        Ok(json!({"known": true, "active": st["charging"] == json!(true)}))
    }
}

struct Adapters(Arc<TestBox>);
impl ChargerAdapters for Adapters {
    fn get(&self, cfg: &Value, bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        // Node `directWallboxAdapter(bc.charger)`: nur die eingestellte Box.
        (bc["charger"] == json!("goe") && cfg.pointer("/wallbox/type") == Some(&json!("goe")))
            .then(|| self.0.clone() as Arc<dyn ChargerAdapter>)
    }
}

struct Solution;
#[async_trait]
impl EosSolutionView for Solution {
    async fn latest_solution(&self) -> Option<Value> {
        Some(json!({"generatedAt": "2026-09-22T09:58:00Z", "slotMinutes": 15, "rows": [
            {"ts_utc": "2026-09-22T10:00:00.000Z", "evChargeFactor": 1, "evSocPct": 40},
            {"ts_utc": "2026-09-22T10:15:00.000Z", "evChargeFactor": 1, "evSocPct": 41}]}))
    }
    fn is_up(&self) -> bool {
        true
    }
}

struct Pro;
impl LicenseView for Pro {
    fn status(&self) -> LicenseStatus {
        LicenseStatus { pro: true, ..LicenseStatus::default() }
    }
}

struct Grid(Option<f64>);
impl GridConstraints for Grid {
    fn limits(&self) -> GridLimits {
        GridLimits::default()
    }
    fn cap_w(&self, id: &str) -> Option<f64> {
        (id == "wallbox").then_some(self.0).flatten()
    }
}

struct Limits(bool);
impl P14aView for Limits {
    fn limits_known(&self) -> bool {
        self.0
    }
}

struct Rig {
    ctx: Ctx,
    boxs: Shared,
    calls: Arc<Mutex<Vec<(String, bool)>>>,
}

impl Rig {
    fn calls(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut *self.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
    fn box_requests(&self) -> Vec<String> {
        std::mem::take(&mut lk(&self.boxs).requests).into_iter().filter(|r| r != "/status").collect()
    }
    async fn halt(&self) {
        self.ctx.gate.enter_halt("e2e", Tick { loop_: Loop::Event, seq: 0 }).await;
    }
}

async fn rig(name: &str, port: u16, cap_w: Option<f64>, limits_known: bool) -> Rig {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("p10-e2e-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut cfg = empty_config(dir.join("config.json"));
    let c = json!({"wallbox": {"type": "goe", "goe": {"host": "127.0.0.1"}},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evPhases": 3}});
    cfg.raw_config = c.clone();
    cfg.effective_config = c;
    let mut ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(T0 + 60_000)), Paths::for_tests(dir));
    ctx.license = Arc::new(Pro);
    let boxs = start_box(port).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tb = Arc::new(TestBox { ctx: ctx.clone(), port, calls: calls.clone() });
    ctx.ports.charger_adapters.install(Arc::new(Adapters(tb)));
    ctx.ports.eos_solution.install(Arc::new(Solution));
    ctx.ports.grid.install(Arc::new(Grid(cap_w)));
    ctx.ports.p14a_view.install(Arc::new(Limits(limits_known)));
    let _services = dvhub_ev::services(&ctx);
    Rig { ctx, boxs, calls }
}

/// DVhub startet die Ladung (EOS-Plan), Not-Halt: genau ein Stopp an die Box, im Rücknahme-Lauf; danach nichts mehr.
#[tokio::test]
async fn nothalt_stoppt_eigene_ladung_genau_einmal() {
    let r = rig("eigene", 31060, None, true).await;
    let port = r.ctx.ports.evcc_bridge.get();
    port.tick().await;
    assert_eq!(r.box_requests(), vec!["/charge?amps=16"], "Plan lädt mit 16 A");
    assert_eq!(r.calls(), vec![("charge".to_string(), true)]);
    let owned: Value =
        serde_json::from_str(&std::fs::read_to_string(r.ctx.paths.data_dir.join("ev_owned.json")).expect("ev_owned.json")).expect("JSON");
    assert_eq!(owned[0]["cmd"], json!("charge"));

    // Vor dem Not-Halt: kein Lauf, nichts.
    assert_eq!(port.emergency_stop().await, json!({"ok": true, "skipped": "not_halted"}));
    assert!(r.box_requests().is_empty());

    r.halt().await;
    let out = port.emergency_stop().await;
    assert_eq!(out, json!({"ok": true, "stopped": true}));
    assert_eq!(r.box_requests(), vec!["/stop"], "genau ein Stopp");
    assert_eq!(r.calls(), vec![("stop".to_string(), true)], "Stopp im Rücknahme-Lauf");

    // Zweiter Aufruf im selben Not-Halt, Takte, erneute Anwendung: nichts geht mehr raus.
    assert_eq!(port.emergency_stop().await, dvhub_core::halt_release::already_released());
    for _ in 0..3 {
        port.tick().await;
    }
    assert!(r.box_requests().is_empty(), "nach dem Stopp keine Writes");
    assert!(r.calls().is_empty(), "nicht einmal Versuche");
    // Node: `lastSent.key = null` (nächster Plan-Befehl wird nach dem Not-Halt neu gesendet).
    assert_eq!(port.status()["lastSent"]["key"], Value::Null);
}

/// Von Hand gestartete Ladung (DVhub hat nichts gesendet): Not-Halt sendet nichts (Node `not_controlled`).
#[tokio::test]
async fn nothalt_laesst_hand_ladung_stehen() {
    let r = rig("hand", 31061, None, true).await;
    {
        let mut g = lk(&r.boxs);
        g.charging = true;
        g.current_a = Some(16.0);
    }
    r.halt().await;
    let out = r.ctx.ports.evcc_bridge.get().emergency_stop().await;
    assert_eq!(out, json!({"ok": true, "skipped": "not_controlled"}));
    assert!(r.box_requests().is_empty());
    assert!(r.calls().is_empty());
    assert!(lk(&r.boxs).charging, "Hand-Ladung läuft weiter");
}

/// Kunde stoppt nach DVhubs Start selbst an der Box: Not-Halt sendet nichts (Node `not_dvhub_state`).
#[tokio::test]
async fn nothalt_nach_kunden_stopp_sendet_nichts() {
    let r = rig("kunde", 31062, None, true).await;
    let port = r.ctx.ports.evcc_bridge.get();
    port.tick().await;
    assert_eq!(r.box_requests(), vec!["/charge?amps=16"]);
    r.calls();
    lk(&r.boxs).charging = false;
    r.halt().await;
    assert_eq!(port.emergency_stop().await, json!({"ok": true, "skipped": "not_dvhub_state"}));
    assert!(r.box_requests().is_empty());
}

/// Netzanschluss-Deckel aus `ctx.ports.grid.cap_w("wallbox")` (`dvhub-grid`) begrenzt den Ladestrom; §14a unbekannt → nichts.
#[tokio::test]
async fn deckel_und_p14a_aus_den_ports() {
    let r = rig("deckel", 31063, Some(4140.0), true).await;
    r.ctx.ports.evcc_bridge.get().tick().await;
    assert_eq!(r.box_requests(), vec!["/charge?amps=6"], "4140 W / (230 V × 3) = 6 A");

    let r = rig("p14a", 31064, None, false).await;
    r.ctx.ports.evcc_bridge.get().tick().await;
    assert!(r.box_requests().is_empty(), "§14a-Grenzen unbekannt: nichts freigeben");
}

/// `EvPlanInput` (`dvhub-optimizer` liest): die Port-Methoden liefern die Funktionen von `dvhub-ev`, nicht die leeren Vorgaben.
#[tokio::test]
async fn ev_plan_input_ueber_den_port() {
    let r = rig("evplan", 31065, None, true).await;
    let p = r.ctx.ports.ev_plan.get();
    let cfg = r.ctx.config.current().effective_config.clone();
    assert!(p.available());
    let bc = p.bridge_config(&cfg);
    assert_eq!(bc, dvhub_ev::eos_evcc_bridge::resolve_evcc_bridge_config(&cfg).to_value());
    assert_eq!(p.power_to_current_a(11_000.0, &bc), Some(16.0));
    assert_eq!(p.power_to_current_a(1_000.0, &bc), Some(6.0), "mindestens der Mindeststrom");
    assert_eq!(p.effective_max_charge_w(&cfg), Some(11_000.0));
    assert!(!p.departure(&cfg, (T0 + 60_000) as f64).is_null());
    assert!(!p.registration(&cfg, true, None, (T0 + 60_000) as f64).is_null());
    assert!(!p.targets(&cfg, None, false, (T0 + 60_000) as f64).is_null());
    assert_eq!(p.configured_max_soc_pct(&json!({"evMaxSocPct": 80})), Some(80.0));
    assert!(!p.charge_rates(&json!({"maxChargeW": 11000})).is_empty());
    assert!(!p.one_phase_charging_available(&cfg, &[]));
}

/// `/api/ev/override` ohne Pro (A-P10-3 gestrichen): Router prüft nichts vorab (`pro: null`), der Handler wie Node –
/// `DELETE` beendet immer (200), `POST` → 403 `{error:"pro_required", feature:"eos"}` (`ctx.license.pro_denied_body`).
#[tokio::test]
async fn override_ohne_pro_wie_node() {
    let r = rig("override", 31066, None, true).await;
    let mut ctx = r.ctx.clone();
    ctx.license = Arc::new(dvhub_core::ports::NoLicense);
    let routes = dvhub_ev::routes::all();
    let find =
        |m: http::Method| routes.iter().find(|d| d.meta.method == m && d.meta.path.as_str() == "/api/ev/override").expect("Route").clone();
    let (post, del) = (find(http::Method::POST), find(http::Method::DELETE));
    assert_eq!((post.meta.pro, del.meta.pro), (None, None), "keine Vorab-Prüfung im Router");
    let req = |m: &str, body: &str| {
        http::Request::builder().method(m).uri("/api/ev/override").body(axum::body::Body::from(body.to_string())).expect("Anfrage")
    };
    let body = |resp: axum::response::Response| async move {
        let status = resp.status().as_u16();
        let b = http_body_util::BodyExt::collect(resp.into_body()).await.expect("Body").to_bytes();
        (status, serde_json::from_slice::<Value>(&b).expect("JSON"))
    };
    let (s, v) = body(post.handler.call(req("POST", r#"{"powerW":5000}"#), ctx.clone()).await).await;
    assert_eq!((s, v), (403, json!({"error": "pro_required", "feature": "eos"})));
    let (s, v) = body(del.handler.call(req("DELETE", ""), ctx.clone()).await).await;
    assert_eq!((s, v), (200, json!({"ok": true, "override": null, "result": null, "error": null})));
    assert!(r.box_requests().is_empty());
}
