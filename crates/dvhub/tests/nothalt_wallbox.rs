//! Not-Halt an der Wallbox (T4-1, QUER-03): Kern + Brücke + echtes Tor + echter OCPP-Treiber gegen eine Attrappe der Zentrale.
//! Genau das, was DVhub hinterlassen hat, geht zurück; Fremdes bleibt; `ok:true` nur, wenn es geklappt hat.
#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_core::ports::{ChargerAdapter, ChargerAdapters, EosSolutionView, LicenseStatus, LicenseView, P14aView};
use dvhub_core::{Ctx, Paths, Slice, empty_config};
use dvhub_devices::ocpp::{OcppApi, create_ocpp_adapter};
use dvhub_devices::wallbox_bridge::BridgeCharger;
use dvhub_devices::wallbox_ctx::CtxIo;
use dvhub_devices::wallbox_io::{Charger, ChargerRef, Io};
use dvhub_devices::wallbox_steps::StepOpts;
use dvhub_kern::regeltakt::Kern;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const T0: i64 = 1_790_071_200_000; // 2026-09-22T10:00:00Z

/// OCPP-Zentrale: Connector 1, Herkunft des Vorgangs, gesendete Aufrufe.
struct Zentrale {
    conn: Mutex<Value>,
    own: Mutex<Option<bool>>,
    da: AtomicBool,
    antwortet: AtomicBool,
    calls: Mutex<Vec<String>>,
}
impl Zentrale {
    fn neu(conn: Value, own: Option<bool>) -> Arc<Self> {
        Arc::new(Self { conn: conn.into(), own: own.into(), da: true.into(), antwortet: true.into(), calls: Mutex::default() })
    }
    fn setze(&self, conn: Value, own: Option<bool>) {
        *self.conn.lock().unwrap() = conn;
        *self.own.lock().unwrap() = own;
    }
    fn nimm(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}
#[async_trait]
impl OcppApi for Zentrale {
    async fn call_action(&self, _cp: &str, action: &str, p: Value) -> Value {
        let lim = p.pointer("/csChargingProfiles/chargingSchedule/chargingSchedulePeriod/0/limit").cloned();
        self.calls.lock().unwrap().push(lim.map_or_else(|| action.to_string(), |l| format!("{action} {l}A")));
        if !self.antwortet.load(SeqCst) {
            return json!({"ok": false, "error": format!("{action}: keine Antwort")});
        }
        json!({"ok": true, "payload": {"status": "Accepted"}})
    }
    fn charge_point(&self, _id: &str) -> Option<Value> {
        Some(json!({"id": "WB1", "connected": self.da.load(SeqCst), "connectors": {"1": self.conn.lock().unwrap().clone()}}))
    }
    fn list(&self) -> Vec<Value> {
        vec![self.charge_point("WB1").unwrap()]
    }
    fn own_transaction(&self, _cp: &str, _c: u32, _tx: &Value) -> Option<bool> {
        *self.own.lock().unwrap()
    }
}

/// Box ohne Nachweis, wer lädt (wie KEBA, ABL, …).
struct Stumm(Arc<Mutex<Vec<String>>>, bool);
#[async_trait]
impl Charger for Stumm {
    fn kind(&self) -> &'static str {
        "keba"
    }
    fn is_configured(&self) -> bool {
        true
    }
    async fn charge(&self, _a: f64, _o: &StepOpts) -> Value {
        self.0.lock().unwrap().push("charge".into());
        json!({"ok": true})
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.0.lock().unwrap().push("stop".into());
        json!({"ok": true})
    }
    async fn release(&self) -> Value {
        self.0.lock().unwrap().push("release".into());
        json!({"ok": true})
    }
    async fn status(&self, _f: bool) -> Value {
        json!({"ok": true, "connected": self.1, "charging": self.1})
    }
}

struct Eine(ChargerRef);
impl ChargerAdapters for Eine {
    fn get(&self, _cfg: &Value, _bc: &Value) -> Option<Arc<dyn ChargerAdapter>> {
        Some(Arc::new(BridgeCharger::direct(self.0.clone())))
    }
}
struct Plan(f64);
#[async_trait]
impl EosSolutionView for Plan {
    async fn latest_solution(&self) -> Option<Value> {
        Some(json!({"generatedAt": "2026-09-22T09:58:00Z", "slotMinutes": 15, "rows": [
            {"ts_utc": "2026-09-22T10:00:00.000Z", "evChargeFactor": self.0, "evSocPct": 40},
            {"ts_utc": "2026-09-22T10:15:00.000Z", "evChargeFactor": self.0, "evSocPct": 41}]}))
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
struct Bekannt;
impl P14aView for Bekannt {
    fn limits_known(&self) -> bool {
        true
    }
}
struct Still;
impl dvhub_gate::EventOut for Still {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

fn tor() -> dvhub_core::GateHandle {
    let settings = dvhub_gate::Settings {
        implementation: dvhub_record::write::Impl::Rust,
        mode: dvhub_record::write::Mode::Live,
        read_only: false,
        released: [dvhub_gate::TargetClass::Wallbox].into_iter().collect(),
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

struct Anlage {
    ctx: Ctx,
    kern: Arc<Kern>,
    _d: Vec<Arc<dyn dvhub_core::service::Service>>,
}
impl Anlage {
    async fn takt(&self) {
        self.ctx.ports.evcc_bridge.get().tick().await;
    }
    async fn halt(&self) -> Value {
        self.kern.set_emergency_stop(true, &Default::default()).await.1
    }
    fn stand(&self) -> Value {
        self.ctx.state.get(Slice::EmergencyStop)["release"].clone()
    }
}

async fn anlage(name: &str, typ: &str, faktor: f64, box_: impl FnOnce(Io) -> ChargerRef) -> Anlage {
    let dir = std::env::temp_dir().join(format!("dvhub-nothalt-wb-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cfg = empty_config(dir.join("config.json"));
    let c = json!({"wallbox": {"type": typ, typ: {"host": "127.0.0.1"}},
        "optimizer": {"eosOptimizeEv": true, "evEvccControl": true, "evEvccLoadpoint": 1, "evMaxChargeW": 11040, "evPhases": 3, "evStopMode": "off"}});
    cfg.raw_config = c.clone();
    cfg.effective_config = c;
    let mut ctx = Ctx::for_tests(cfg, Arc::new(FakeClock::new(T0 + 60_000)), Paths::for_tests(&dir));
    ctx.license = Arc::new(Pro);
    ctx.gate = tor();
    let io: Io = Arc::new(CtxIo::new(ctx.clone()));
    ctx.ports.charger_adapters.install(Arc::new(Eine(box_(io))));
    ctx.ports.eos_solution.install(Arc::new(Plan(faktor)));
    ctx.ports.p14a_view.install(Arc::new(Bekannt));
    let d = dvhub_ev::services(&ctx);
    let v = ctx.state.writer(Slice::Victron).unwrap();
    v.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": T0 + 60_000}}));
    let kern = dvhub_kern::service::boot(&ctx).await;
    Anlage { ctx, kern, _d: d }
}
async fn ocpp(name: &str, faktor: f64, z: &Arc<Zentrale>) -> Anlage {
    let api: Arc<dyn OcppApi> = z.clone();
    anlage(name, "ocpp", faktor, |io| create_ocpp_adapter(Arc::new(|| json!({})), io, Arc::new(move || Some(api.clone())))).await
}
async fn warte(s: u64) {
    tokio::time::sleep(Duration::from_secs(s)).await;
}

/// DVhub hat die Ladung gestartet: einmal beenden und das eigene Profil löschen, danach nichts mehr.
#[tokio::test(start_paused = true)]
async fn eigene_ocpp_ladung_endet_genau_einmal() {
    let z = Zentrale::neu(json!({"status": "Preparing"}), None);
    let a = ocpp("eigen", 1.0, &z).await;
    a.takt().await;
    assert_eq!(z.nimm(), ["SetChargingProfile 16A", "RemoteStartTransaction"]);
    z.setze(json!({"status": "Charging", "transactionId": 7}), Some(true));
    let r = a.halt().await;
    assert_eq!(r["devices"]["wallbox"], json!({"ok": true, "stopped": true}), "{r}");
    assert_eq!(z.nimm(), ["RemoteStopTransaction", "ClearChargingProfile"]);
    assert_eq!((a.stand()["open"].clone(), a.stand()["devices"][0]["label"].clone()), (json!(false), json!("Wallbox")));
    warte(600).await;
    a.halt().await;
    assert!(z.nimm().is_empty(), "nach der einen Rücknahme kommt nichts mehr");
}

/// DVhub hält mit 0 A an, geladen hatte der Kunde: nur das Profil geht zurück, seine Ladung läuft weiter.
#[tokio::test(start_paused = true)]
async fn eigenes_null_ampere_profil_wird_geloescht() {
    let z = Zentrale::neu(json!({"status": "Charging", "transactionId": 7}), Some(false));
    let a = ocpp("profil", 0.0, &z).await;
    a.takt().await;
    assert_eq!(z.nimm(), ["SetChargingProfile 0A"]);
    let r = a.halt().await;
    assert_eq!(r["devices"]["wallbox"]["ok"], true, "{r}");
    assert_eq!(z.nimm(), ["ClearChargingProfile"]);
}

/// Von Hand gestartet, DVhub hat nichts vorgegeben: kein Befehl.
#[tokio::test(start_paused = true)]
async fn von_hand_gestartete_ladung_bleibt() {
    let z = Zentrale::neu(json!({"status": "Charging", "transactionId": 7}), Some(false));
    let a = ocpp("hand", 1.0, &z).await;
    let r = a.halt().await;
    assert_eq!(r["devices"]["wallbox"]["ok"], true, "{r}");
    assert!(z.nimm().is_empty());
}

/// Box beim Not-Halt nicht verbunden: kein `ok:true`, Anzeige „Wallbox“, Rücknahme sobald sie wieder da ist – genau eine.
#[tokio::test(start_paused = true)]
async fn getrennte_box_wird_nachgeholt() {
    let z = Zentrale::neu(json!({"status": "Preparing"}), None);
    let a = ocpp("weg", 1.0, &z).await;
    a.takt().await;
    z.setze(json!({"status": "Charging", "transactionId": 7}), Some(true));
    z.nimm();
    z.da.store(false, SeqCst);
    let r = a.halt().await;
    assert_eq!((r["devices"]["wallbox"]["ok"].clone(), r["releasePending"].clone()), (json!(false), json!(true)), "{r}");
    let d = a.stand()["devices"][0].clone();
    assert_eq!((d["kind"].clone(), d["state"].clone()), (json!("Wallbox"), json!("retrying")), "{d}");
    z.da.store(true, SeqCst);
    warte(600).await;
    assert_eq!(z.nimm(), ["RemoteStopTransaction", "ClearChargingProfile"]);
    assert_eq!(a.stand()["open"], false, "{}", a.stand());
}

/// Box nimmt den Befehl nie an: sechs Versuche, dann Schluss mit bleibender Anzeige; ein erneuter Druck beginnt neu.
#[tokio::test(start_paused = true)]
async fn abweisende_box_begrenzt_wiederholt() {
    let z = Zentrale::neu(json!({"status": "Preparing"}), None);
    let a = ocpp("taub", 1.0, &z).await;
    a.takt().await;
    z.setze(json!({"status": "Charging", "transactionId": 7}), Some(true));
    z.nimm();
    z.antwortet.store(false, SeqCst);
    a.halt().await;
    warte(3600).await;
    assert_eq!(z.nimm(), vec!["RemoteStopTransaction"; 6]);
    assert_eq!(a.stand()["devices"][0]["state"], "failed", "{}", a.stand());
    z.antwortet.store(true, SeqCst);
    a.halt().await;
    assert_eq!(z.nimm(), ["RemoteStopTransaction", "ClearChargingProfile"]);
    assert_eq!(a.stand()["open"], false);
}

/// Herkunft des Vorgangs unbekannt (DVhub neu gestartet): nichts senden, ehrlich melden, nicht wiederholen.
#[tokio::test(start_paused = true)]
async fn unbekannter_vorgang_nichts_senden() {
    let z = Zentrale::neu(json!({"status": "Preparing"}), None);
    let a = ocpp("unklar", 1.0, &z).await;
    a.takt().await;
    z.setze(json!({"status": "Charging", "transactionId": 7}), None);
    z.nimm();
    let r = a.halt().await;
    assert_eq!(r["devices"]["wallbox"]["ok"], false, "{r}");
    warte(600).await;
    assert!(z.nimm().is_empty());
    assert_eq!(a.stand()["devices"][0]["state"], "failed", "{}", a.stand());
}

/// Treiber ohne Nachweis: nichts senden und nicht „ok“ melden; ohne Auto an der Box ist nichts offen.
#[tokio::test(start_paused = true)]
async fn box_ohne_nachweis_wird_ehrlich_gemeldet() {
    for (name, steckt) in [("stumm", true), ("leer", false)] {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let b = Arc::new(Stumm(calls.clone(), steckt));
        let a = anlage(name, "keba", 1.0, |_| b).await;
        a.takt().await;
        assert_eq!(std::mem::take(&mut *calls.lock().unwrap()), ["charge"]);
        let r = a.halt().await;
        assert_eq!(r["devices"]["wallbox"]["ok"], !steckt, "{r}");
        assert_eq!(a.stand()["open"], steckt, "{}", a.stand());
        warte(600).await;
        assert!(calls.lock().unwrap().is_empty(), "nichts gesendet");
    }
}
