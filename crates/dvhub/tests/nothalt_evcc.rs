//! Not-Halt über die evcc-Brücke im Zusammenspiel `dvhub-kern` (Kern `set_emergency_stop`) + `dvhub-ev` (`CtxEvccBridge`) + echtes
//! Tor (`dvhub_gate::Gate`, liefert den Not-Halt-Beginn): genau **ein** `/stop` an die Attrappen-Box, im Rücknahme-Lauf
//! `wallbox`. Koordinator 08.12. (sicherheitsrelevant): `run_once` lag in `dvhub-kern` **und** im `dvhub-ev`-Port – verschachtelt
//! lieferte der innere Aufruf `halt_release_used` und es ging nichts raus. `run_once` gehört nur in den Port (`dvhub-ev`),
//! `dvhub-kern` ruft den Port direkt nach `gate.enter_halt`.
//!
//! Attrappe und Test-Treiber aus `crates/dvhub-ev/tests/bruecke_e2e.rs` (`dvhub-ev` 7774580), Port 31090, nur 127.0.0.1.

use async_trait::async_trait;
use dvhub_core::ports::{
    AdapterCaps, ChargeOpts, ChargerAdapter, ChargerAdapters, EosSolutionView, GridConstraints, GridLimits, LicenseStatus, LicenseView,
    P14aView, StopOpts,
};
use dvhub_core::{Ctx, Paths, empty_config};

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

/// Tor-Ereignisse verwerfen.
struct Still;
impl dvhub_gate::EventOut for Still {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

fn echtes_tor() -> Arc<dvhub_gate::Gate<dvhub_gate::sinks::SinkRouter, dvhub_core::SystemClock>> {
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::BatteryGrid, dvhub_gate::TargetClass::DvCurtail, dvhub_gate::TargetClass::Wallbox]
            .into_iter()
            .collect(),
        state_path: None,
        config_rev: None,
        license_pro: false,
    };
    Arc::new(dvhub_gate::Gate::new(
        dvhub_gate::sinks::SinkRouter::new(),
        dvhub_core::SystemClock,
        Arc::new(Still),
        settings,
        dvhub_gate::Policies::default(),
    ))
}

#[tokio::test]
async fn kern_not_halt_stoppt_eigene_ladung_genau_einmal_ueber_den_p10_port() {
    let port = 31090;
    let dir = std::env::temp_dir().join(format!("dvhub-nothalt-evcc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    let mut cfg = empty_config(dir.join("config.json"));
    let c = json!({"wallbox": {"type": "goe", "goe": {"host": "127.0.0.1"}},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11000, "evPhases": 3}});
    cfg.raw_config = c.clone();
    cfg.effective_config = c;
    let mut ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(T0 + 60_000)), Paths::for_tests(&dir));
    ctx.license = Arc::new(Pro);
    ctx.gate = echtes_tor();
    let boxs = start_box(port).await;
    let calls = Arc::new(Mutex::new(Vec::new()));
    let tb = Arc::new(TestBox { ctx: ctx.clone(), port, calls: calls.clone() });
    ctx.ports.charger_adapters.install(Arc::new(Adapters(tb)));
    ctx.ports.eos_solution.install(Arc::new(Solution));
    ctx.ports.grid.install(Arc::new(Grid(None)));
    ctx.ports.p14a_view.install(Arc::new(Limits(true)));
    let _services = dvhub_ev::services(&ctx);
    let victron = ctx.state.writer(dvhub_core::Slice::Victron).expect("Victron-Schreiber");
    victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": T0 + 60_000}}));
    let kern = dvhub_kern::service::boot(&ctx).await;
    let take_calls = || std::mem::take(&mut *calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    let take_box = || std::mem::take(&mut lk(&boxs).requests).into_iter().filter(|r| r != "/status").collect::<Vec<_>>();

    // DVhub startet die Ladung (EOS-Plan).
    let bridge = ctx.ports.evcc_bridge.get();
    assert!(bridge.available(), "P10 setzt den Port ein");
    bridge.tick().await;
    assert_eq!(take_box(), vec!["/charge?amps=16"], "Plan lädt mit 16 A");
    take_calls();

    // Not-Halt über den Kern (`dvhub-kern`): genau ein Stopp, im Rücknahme-Lauf.
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("127.0.0.1".into()), ..Default::default() };
    let (_, r) = kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r["devices"]["wallbox"], json!({"ok": true, "stopped": true}), "{r}");
    assert_eq!(take_box(), vec!["/stop"], "genau ein Stopp an die Box");
    assert_eq!(take_calls(), vec![("stop".to_string(), true)], "Stopp im Rücknahme-Lauf");
    // Zweiter Aufruf im selben Not-Halt: nichts mehr.
    assert_eq!(bridge.emergency_stop().await, dvhub_core::halt_release::already_released());
    assert!(take_box().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
