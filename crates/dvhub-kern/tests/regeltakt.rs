//! Regeltakt am Stück: Konfig + Zustand → Takt → was am Tor ankommt (Spur `GateOp`) und was der Zustand zeigt.
//!
//! Fälle nach den Node-Tests @84694cce (`schedule-eval*.test.js`, `nothalt-als-ob-aus.test.js`,
//! `control-commands.test.js`, `control-state-io.test.js`, `c2-write-safety-gate.test.js`, `curtailment-test.test.js`).

use async_trait::async_trait;
use dvhub_core::ports::{PriceSlot, PriceSource, UserPrice};
use dvhub_core::{Ctx, GatePort, Slice};
use dvhub_gate::{GateOp, HaltInfo, HaltReport, SubmitResult};
use dvhub_kern::regeltakt::Kern;
use dvhub_record::write::{Action, EngValue, Outcome, Tick};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// 2026-12-08 12:00 Berlin (11:00 UTC) – lokale Minute 720.
const NOON: i64 = 1_796_727_600_000;

#[derive(Default)]
struct Spur {
    ops: Mutex<Vec<GateOp>>,
    halted: Mutex<bool>,
    fail: Mutex<Option<String>>,
    /// Gerät antwortet erst, wenn der Test diese Sperre loslässt.
    geraet: tokio::sync::Mutex<()>,
    legacy: Mutex<Vec<(String, dvhub_core::LegacyWire)>>,
}

#[async_trait]
impl GatePort for Spur {
    async fn submit(&self, op: GateOp) -> SubmitResult {
        let fail = self.fail.lock().expect("Sperre").clone();
        self.ops.lock().expect("Sperre").push(op);
        drop(self.geraet.lock().await);
        SubmitResult {
            op_id: "t".into(),
            outcome: if fail.is_some() { Outcome::Error } else { Outcome::Ok },
            delivery: None,
            detail: None,
            blocked_by: None,
            reason: None,
            exception_code: None,
            error: fail,
        }
    }
    async fn submit_legacy(&self, op: GateOp, wire: dvhub_core::LegacyWire, _run: Option<&dvhub_core::LegacyRun>) -> SubmitResult {
        self.legacy.lock().expect("Sperre").push((op.point.clone(), wire));
        GatePort::submit(self, op).await
    }
    fn is_halted(&self) -> bool {
        *self.halted.lock().expect("Sperre")
    }
    fn is_read_only(&self) -> bool {
        false
    }
    fn force_read_only(&self) {}
    async fn halt_info(&self) -> Option<HaltInfo> {
        None
    }
    async fn alarms(&self) -> Vec<String> {
        vec![]
    }
    async fn enter_halt(&self, _by: &str, _tick: Tick) -> HaltReport {
        *self.halted.lock().expect("Sperre") = true;
        HaltReport { already_halted: false, results: vec![] }
    }
    async fn resume(&self, _by: &str) -> bool {
        std::mem::replace(&mut *self.halted.lock().expect("Sperre"), false)
    }
}

impl Spur {
    fn take(&self) -> Vec<(String, f64, String, Action)> {
        self.ops
            .lock()
            .expect("Sperre")
            .drain(..)
            .map(|o| {
                let v = match o.value {
                    EngValue::Number(x) => x,
                    _ => f64::NAN,
                };
                (o.point, v, o.source, o.action)
            })
            .collect()
    }
}

struct Preis(f64);
impl PriceSource for Preis {
    fn slots(&self, f: i64, _t: i64) -> Vec<PriceSlot> {
        vec![PriceSlot { ts_ms: f - 1, end_ts_ms: f + 900_000, ct_kwh: self.0, source: "test".into(), estimated: false }]
    }
    fn slot_price(&self, _ts: i64) -> Option<UserPrice> {
        None
    }
}

struct Lauf {
    kern: Arc<Kern>,
    spur: Arc<Spur>,
    clock: FakeClock,
    victron: dvhub_core::SliceWriter,
    dir: std::path::PathBuf,
}

fn grund_cfg() -> Value {
    json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {
            "gridSetpointW": {"enabled": true, "address": 2700, "fc": 6, "signed": true, "keepaliveMs": 30000},
            "chargeCurrentA": {"enabled": true, "address": 2705}
        },
        "schedule": {"rules": [], "defaultGridSetpointW": -50},
        "dvControl": {"enabled": false}
    })
}

async fn lauf(name: &str, cfg: Value) -> Lauf {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    lauf_in(dir, cfg).await
}

async fn lauf_in(dir: std::path::PathBuf, cfg: Value) -> Lauf {
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config = cfg.clone();
    lc.raw_config = cfg;
    let clock = FakeClock::new(NOON);
    let mut ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir));
    let spur = Arc::new(Spur::default());
    ctx.gate = spur.clone();
    let victron = ctx.state.writer(Slice::Victron).expect("Victron-Schreiber");
    victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON}}));
    let kern = dvhub_kern::service::boot(&ctx).await;
    Lauf { kern, spur, clock, victron, dir }
}

fn events(k: &Kern, name: &str) -> Vec<Value> {
    k.ctx.events.recent(1000).into_iter().filter(|e| e.event == name).map(|e| e.details).collect()
}

/// Node `saveAndApplyConfig` → `applyLoadedConfig` (`server.js:649–651`): nach dem Speichern der Config gelten die neuen
/// Standardwerte sofort im Zeitplan-Zustand (`state.schedule.config`); vorher blieb Rust beim alten Wert und schrieb ihn
/// weiter an den Wechselrichter (Bank 13.12.: −40 statt −55 W).
#[tokio::test]
async fn gespeicherte_standardwerte_gelten_sofort_wie_node() {
    let l = lauf("cfg-gespeichert", grund_cfg()).await;
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), -50.0, "default".into(), Action::Command)]);
    let mut neu = grund_cfg();
    neu["schedule"] = json!({"rules": [], "defaultGridSetpointW": -55, "defaultFeedExcessDcPv": null});
    for dienst in l.kern.ctx.ports.config_saved.all() {
        dienst.after_save(&["schedule.defaultGridSetpointW".into()], &neu);
    }
    let sc = l.kern.st.lock().await.schedule["config"].clone();
    // fehlt in der Config → Schlüssel fehlt (`undefined`), `defaultFeedExcessDcPv ?? 1`
    assert_eq!(sc, json!({"defaultGridSetpointW": -55, "defaultFeedExcessDcPv": 1}));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), -55.0, "default".into(), Action::Command)]);
    // der nächste Speicher-Abgleich (persist) darf die Config nicht auf den alten Wert zurückdrehen
    assert_eq!(l.kern.ctx.state.get(Slice::Schedule)["config"]["defaultGridSetpointW"], -55);
}

/// Ein Speichern der Config (wartender alter Stand in `pending_defaults`) darf eine Eingabe des Bedieners
/// (`POST /api/schedule/config`) nicht überschreiben, wenn die Eingabe zuerst an die Reihe kommt – sonst meldet die
/// Antwort −100, gespeichert und wirksam bleibt der alte Wert.
#[tokio::test]
async fn bediener_standardwert_wird_nicht_von_wartendem_alten_stand_verdraengt() {
    let l = lauf("cfg-bediener", grund_cfg()).await;
    let guard = l.kern.st.lock().await;
    let kern = l.kern.clone();
    let post = tokio::spawn(async move { kern.set_schedule_config(&json!({"defaultGridSetpointW": -100})).await });
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    let mut alt = grund_cfg();
    alt["schedule"] = json!({"rules": [], "defaultGridSetpointW": -40});
    for dienst in l.kern.ctx.ports.config_saved.all() {
        dienst.after_save(&["theme".into()], &alt);
    }
    drop(guard);
    let (status, body) = post.await.expect("join");
    assert_eq!((status, &body["config"]["defaultGridSetpointW"]), (200, &json!(-100)));
    for _ in 0..5 {
        tokio::task::yield_now().await;
    }
    let sc = l.kern.st.lock().await.schedule["config"].clone();
    assert_eq!(sc["defaultGridSetpointW"], -100, "Bediener-Wert muss bleiben: {sc}");
}

#[tokio::test]
async fn standardwert_wird_geschrieben_dann_gehalten_dann_keepalive() {
    let l = lauf("standard", grund_cfg()).await;
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert_eq!(ops, vec![("gridSetpointW".into(), -50.0, "default".into(), Action::Command)]);
    // gleicher Wert im nächsten Takt: nicht schreiben
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert!(l.spur.take().is_empty(), "unverändert → kein Write");
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["active"]["gridSetpointW"]["reason"], "unchanged");
    // nach keepaliveMs: Keepalive
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert_eq!(ops, vec![("gridSetpointW".into(), -50.0, "default".into(), Action::Keepalive)]);
}

#[tokio::test]
async fn regel_im_fenster_hand_vor_automatik() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["rules"] = json!([
        {"id": "sma-1", "source": "small_market_automation", "target": "gridSetpointW", "value": -3000, "start": "11:00", "end": "13:00"},
        {"id": "hand", "target": "gridSetpointW", "value": 1200, "start": "11:30", "end": "12:30"}
    ]);
    cfg["optimizer"] = json!({"allowGridCharge": true});
    let l = lauf("m15", cfg).await;
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), 1200.0, "rule:hand".into(), Action::Command)]);
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["rules"][1]["_wasActive"], NOON, "Treffer bekommt den Merker mit Zeitpunkt");
}

#[tokio::test]
async fn netzladen_ohne_freigabe_abgelehnt() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["rules"] = json!([{"id": "laden", "target": "gridSetpointW", "value": 4000, "start": "00:00", "end": "23:59"}]);
    let l = lauf("netzladen", cfg).await;
    l.kern.evaluate_schedule().await;
    // Die 4000 W gehen nicht ans Gerät; stattdessen gilt der Netz-Standard.
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), -50.0, "default".into(), Action::Command)]);
    let rej = events(&l.kern, "control_write_rejected");
    assert_eq!(rej.last().expect("abgelehnt")["reason"], "grid_charge_not_allowed");
}

#[tokio::test]
async fn fluechtiges_2716_braucht_keepalive() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["gridSetpointW"] = json!({"enabled": true, "address": 2716});
    let l = lauf("2716", cfg).await;
    l.kern.evaluate_schedule().await;
    assert!(l.spur.take().is_empty());
    assert_eq!(events(&l.kern, "control_write_blocked")[0]["reason"], "volatile_setpoint_requires_keepalive");
}

/// Node `control-commands.js:199/273`: `pushLog('emergency_stop_activated'|'emergency_stop_resumed', …, {...actor})` –
/// der Absender steht am Protokolleintrag (`dvhub-store` schreibt ihn nach `audit_log`).
#[tokio::test]
async fn not_halt_protokoll_traegt_absender() {
    let l = lauf("nothalt-absender", grund_cfg()).await;
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("10.0.0.9".into()), ua: Some("curl".into()), session: Some("s1".into()) };
    l.kern.set_emergency_stop(true, &actor).await;
    l.kern.set_emergency_stop(false, &actor).await;
    let log = l.kern.ctx.events.recent(500);
    for name in ["emergency_stop_activated", "emergency_stop_resumed"] {
        let e = log.iter().find(|e| e.event == name).unwrap_or_else(|| panic!("{name} fehlt"));
        assert_eq!(e.actor.as_ref(), Some(&actor), "{name}: Absender");
    }
    // Ohne Absender (Regeltakt, Wiederanlauf) kein leerer Absender
    let l2 = lauf("nothalt-ohne", grund_cfg()).await;
    l2.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    let e = l2.kern.ctx.events.recent(500).into_iter().find(|e| e.event == "emergency_stop_activated").expect("Eintrag");
    assert_eq!(e.actor, None);
}

#[tokio::test]
async fn not_halt_als_ob_aus_und_fortsetzen() {
    let l = lauf("nothalt", grund_cfg()).await;
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("10.0.0.9".into()), ..Default::default() };
    let (st, r) = l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(st, 200);
    assert_eq!(r["paused"], true);
    assert_eq!(r["neutralize"], json!({"ok": true, "skipped": true, "reason": "setpoint_unchanged"}));
    // `null` = die Platte war langsamer als die Antwort warten darf (50 ms); was zählt, ist die Datei.
    let gespeichert = |r: &Value| assert!(r["persisted"] == true || r["persisted"].is_null(), "{r}");
    gespeichert(&r);
    l.kern.flush_control_state().await;
    assert!(l.spur.is_halted(), "Tor im Halt");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(l.dir.join("control_state.json")).expect("Datei")).expect("JSON");
    assert_eq!(saved["discretionaryWritesPaused"], true);
    assert_eq!(saved["pausedBy"], "10.0.0.9");
    // zweimal: schon gestoppt
    let (_, r2) = l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r2["alreadyStopped"], true);
    // Takt schreibt nichts, meldet die Sperre genau einmal
    l.kern.evaluate_schedule().await;
    l.kern.evaluate_schedule().await;
    assert!(l.spur.take().is_empty(), "als ob aus");
    assert_eq!(events(&l.kern, "control_write_blocked_nothalt").len(), 1);
    // Write von Hand → 409
    let (code, w) = l.kern.apply_manual_control_write("gridSetpointW", -100.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!((code, w["error"].clone()), (409, json!("emergency_stop_active")));
    let es = l.kern.ctx.state.get(Slice::EmergencyStop);
    assert_eq!(es["active"], true);
    assert_eq!(es["reason"], "operator");
    assert!(es["suspended"].as_array().is_some_and(|a| a.len() >= 2));
    // Fortsetzen
    let (_, mut r3) = l.kern.set_emergency_stop(false, &actor).await;
    gespeichert(&r3);
    r3["persisted"] = json!(true);
    l.kern.flush_control_state().await;
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(l.dir.join("control_state.json")).expect("Datei")).expect("JSON");
    assert_ne!(saved["discretionaryWritesPaused"], true, "aufgehoben gespeichert: {saved}");
    // EEBUS-Dienst besteht in Node immer (server.js:2199) → ohne Hilfsprozess `not_running`.
    assert_eq!(r3, json!({"ok": true, "resumed": true, "persisted": true, "eebus": {"ok": true, "skipped": "not_running"}}));
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take().len(), 1, "nach dem Fortsetzen wird wieder geschrieben");
}

/// Brücke, die beim Not-Halt-Eintritt festhält, ob das Tor schon im Halt war und ob ein Rücknahme-Lauf bereitstand.
/// Wie `dvhub-ev` `CtxEvccBridge` legt der Port den Lauf selbst (`halt_release::run_once`); der Kern ruft ihn nur.
struct Bruecke {
    antwort: Value,
    aufrufe: Mutex<Vec<(bool, Option<String>)>>,
    tor: Arc<Spur>,
    ctx: Ctx,
}

#[async_trait]
impl dvhub_core::ports::EvccBridgePort for Bruecke {
    async fn emergency_stop(&self) -> Value {
        dvhub_core::halt_release::run_once(&self.ctx, "wallbox", "evccEmergencyStop", async {
            let lauf = dvhub_core::halt_release::current("wallbox").and_then(|r| r.in_halt);
            self.aufrufe.lock().expect("Sperre").push((self.tor.is_halted(), lauf));
            self.antwort.clone()
        })
        .await
    }
}

/// Node `control-commands.js:229`: Not-Halt nimmt die DVhub-eigene Ladung einmal über die evcc-Brücke zurück –
/// nach dem Tor-Halt, im Rücknahme-Lauf `wallbox`/`evccEmergencyStop`; ein Fehlschlag wird gemeldet, nicht wiederholt.
#[tokio::test]
async fn not_halt_stoppt_die_evcc_bruecke_einmal_durchs_tor() {
    let l = lauf("nothalt-evcc", grund_cfg()).await;
    let b = Arc::new(Bruecke {
        antwort: json!({"ok": true, "stopped": true}),
        aufrufe: Mutex::new(vec![]),
        tor: l.spur.clone(),
        ctx: l.kern.ctx.clone(),
    });
    l.kern.ctx.ports.evcc_bridge.install(b.clone());
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("10.0.0.9".into()), ..Default::default() };
    let (_, r) = l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r["devices"]["wallbox"], json!({"ok": true, "stopped": true}));
    assert_eq!(*b.aufrufe.lock().expect("Sperre"), vec![(true, Some("evccEmergencyStop".to_string()))]);
    // Ohne Brücke bleibt es `null` wie in Node (`ctx.eosEvccBridge?.emergencyStop?.()`).
    let l2 = lauf("nothalt-evcc-ohne", grund_cfg()).await;
    let (_, r2) = l2.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r2["devices"]["wallbox"], Value::Null);
    // Fehlschlag: gemeldet mit Ziel `wallbox`, Not-Halt bleibt.
    let l3 = lauf("nothalt-evcc-fehler", grund_cfg()).await;
    let b3 = Arc::new(Bruecke {
        antwort: json!({"ok": false, "error": "evcc down"}),
        aufrufe: Mutex::new(vec![]),
        tor: l3.spur.clone(),
        ctx: l3.kern.ctx.clone(),
    });
    l3.kern.ctx.ports.evcc_bridge.install(b3);
    let (_, r3) = l3.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r3["paused"], true);
    assert_eq!(r3["devices"]["wallbox"]["ok"], false);
    assert_eq!(events(&l3.kern, "emergency_stop_neutralize_failed"), vec![json!({"target": "wallbox", "error": "evcc down"})]);
}

#[tokio::test]
async fn unlesbare_zustandsdatei_startet_im_not_halt() {
    let dir = std::env::temp_dir().join(format!("dvhub-kern-it-{}-failsafe", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("control_state.json"), "{kaputt").expect("schreiben");
    let l = lauf_in(dir, grund_cfg()).await;
    let es = l.kern.ctx.state.get(Slice::EmergencyStop);
    assert_eq!(es["active"], true);
    assert_eq!(es["reason"], "control_state_unreadable");
    assert!(l.spur.is_halted());
    assert!(l.kern.ctx.state.warnings_json().to_string().contains("control_state_unreadable"));
    l.kern.evaluate_schedule().await;
    assert!(l.spur.take().is_empty());
}

#[tokio::test]
async fn write_von_hand_grenzen_und_vorrang() {
    let l = lauf("hand", grund_cfg()).await;
    let (c, r) = l.kern.apply_manual_control_write("gridSetpointW", 200_000.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!((c, r["error"].clone()), (400, json!("value_out_of_range")));
    let (c, r) = l.kern.apply_manual_control_write("nix", 1.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!((c, r["error"].clone()), (400, json!("invalid target")));
    let (c, r) = l.kern.apply_manual_control_write("gridSetpointW", -500.0, true, false, "api_manual_write", &Default::default()).await;
    assert_eq!(c, 200, "{r}");
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), -500.0, "api_manual_write".into(), Action::Command)]);
    // Dauer-Vorgabe gilt im Takt vor dem Standardwert
    l.clock.advance(400_000);
    l.victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON + 400_000}}));
    l.kern.evaluate_schedule().await;
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["active"]["gridSetpointW"]["source"], "manual_override_persistent");
    assert_eq!(s["active"]["gridSetpointW"]["value"], -500);
    // gescheiterter Write stellt die vorige Vorgabe wieder her
    *l.spur.fail.lock().expect("Sperre") = Some("timeout".into());
    let (c, r) = l.kern.apply_manual_control_write("gridSetpointW", -700.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(c, 502, "{r} {:?}", l.spur.take());
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["manualOverride"]["gridSetpointW"]["value"], -500);
    // Löschen
    *l.spur.fail.lock().expect("Sperre") = None;
    let (c, r) = l.kern.apply_manual_control_write("gridSetpointW", f64::NAN, false, true, "api_manual_write", &Default::default()).await;
    assert_eq!((c, r), (200, json!({"ok": true, "cleared": true, "target": "gridSetpointW"})));
}

#[tokio::test]
async fn negativpreis_sperrt_einspeisung_und_pinnt_den_sollwert() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({
        "enabled": true,
        "negativePriceProtection": {"enabled": true, "gridSetpointW": -40},
        "feedExcessDcPv": {"enabled": true, "address": 2707},
        "dontFeedExcessAcPv": {"enabled": true, "address": 2708}
    });
    cfg["schedule"]["defaultGridSetpointW"] = json!(-2000);
    let l = lauf("negativ", cfg).await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-1.5)));
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert!(ops.contains(&("feedExcessDcPv".into(), 0.0, "negative_price_protection".into(), Action::ProtectiveLimit)), "{ops:?}");
    assert!(ops.contains(&("dontFeedExcessAcPv".into(), 1.0, "negative_price_protection".into(), Action::ProtectiveLimit)), "{ops:?}");
    assert!(ops.contains(&("gridSetpointW".into(), -40.0, "negative_price_protection".into(), Action::ProtectiveLimit)), "{ops:?}");
    assert_eq!(events(&l.kern, "negative_price_protection_on").len(), 1);
    // Preis wieder positiv: Freigabe + Meldung
    l.kern.ctx.ports.prices.install(Arc::new(Preis(5.0)));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert!(ops.iter().any(|o| o.0 == "feedExcessDcPv" && o.1 == 1.0), "{ops:?}");
    assert_eq!(events(&l.kern, "negative_price_protection_off").len(), 1);
}

#[tokio::test]
async fn entlade_boden_bei_unbekanntem_soc() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": 2704});
    let l = lauf("boden", cfg).await;
    l.victron.set(json!({}));
    let (c, _) = l.kern.apply_manual_control_write("maxDischargeW", 5000.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(c, 200);
    let ops = l.spur.take();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].1, 0.0, "SoC unbekannt → Entladen gesperrt");
    assert_eq!(events(&l.kern, "control_discharge_floor")[0]["reason"], "soc_unknown");
}

#[tokio::test]
async fn abregelungstest_negativpreis_laeuft_ab() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("abregeltest", cfg).await;
    let (c, r) = l.kern.curtailment_test_start("negativePrice", 2.0, false, Some("1.2.3.4")).await;
    assert_eq!(c, 200, "{r}");
    assert_eq!(r["test"]["active"], true);
    let (c, r) = l.kern.curtailment_test_start("negativePrice", 2.0, false, None).await;
    assert_eq!((c, r["error"].clone()), (409, json!("curtailment_test_already_running")));
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert!(ops.contains(&("feedExcessDcPv".into(), 0.0, "negative_price_protection".into(), Action::ProtectiveLimit)), "{ops:?}");
    // Wanduhr springt zurück: die monotone Frist zählt weiter
    l.clock.set(NOON - 3_600_000);
    l.clock.advance_mono(121_000);
    l.kern.curtailment_test_sample().await;
    let (_, s) = l.kern.curtailment_test_status().await;
    assert_eq!(s["test"]["active"], false);
    assert_eq!(s["test"]["stopReason"], "expired");
    let (c, r) = l.kern.curtailment_test_start("x", 2.0, false, None).await;
    assert_eq!((c, r["error"].clone()), (400, json!("mode must be negativePrice or dv")));
    let (c, r) = l.kern.curtailment_test_start("dv", 61.0, false, None).await;
    assert_eq!((c, r["error"].clone()), (400, json!("minutes must be 1..60")));
}

#[tokio::test]
async fn regeln_speichern_dc_regeln_und_datei() {
    let l = lauf("regeln", grund_cfg()).await;
    let (c, r) = l
        .kern
        .set_schedule_rules(&json!({"rules": [
            {"id": "a", "target": "gridSetpointW", "value": 100, "start": "10:00", "end": "11:00"},
            {"id": "dc", "target": "feedExcessDcPv", "value": 0, "start": "10:00", "end": "11:00"}
        ]}))
        .await;
    assert_eq!((c, r), (200, json!({"ok": true, "count": 2})));
    // ohne DC-Regel: die alte bleibt (Altverhalten), mit replaceDcFeedRules: weg
    let (_, r) = l
        .kern
        .set_schedule_rules(&json!({"rules": [{"id": "b", "target": "gridSetpointW", "value": 1, "start": "10:00", "end": "11:00"}]}))
        .await;
    assert_eq!(r["count"], 2);
    let (_, r) = l
        .kern
        .set_schedule_rules(&json!({"rules": [{"id": "b", "target": "gridSetpointW", "value": 1, "start": "10:00", "end": "11:00"}], "replaceDcFeedRules": true}))
        .await;
    assert_eq!(r["count"], 1);
    let (c, r) = l.kern.set_schedule_rules(&json!({"rules": [{"target": 5}]})).await;
    assert_eq!((c, r["error"].clone()), (400, json!("invalid rule structure")));
    let saved: Value = abgelegt(&l.dir, "schedule-rules.json");
    assert_eq!(saved["rules"].as_array().map(Vec::len), Some(1));
    let (c, r) = l.kern.toggle_schedule_rules(&json!({"ids": ["b"], "enabled": false})).await;
    assert_eq!((c, r), (200, json!({"ok": true, "toggled": 1})));
    let (c, _) = l.kern.toggle_schedule_rules(&json!({"ids": ["zz"], "enabled": false})).await;
    assert_eq!(c, 404);
    let (c, r) = l.kern.set_schedule_config(&json!({"defaultFeedExcessDcPv": 2})).await;
    assert_eq!((c, r["error"].clone()), (400, json!("defaultFeedExcessDcPv must be 0 or 1")));
    // Neustart liest die Datei (DVhub wartet beim Beenden auf sie, `durable::settle`).
    liegt(&l.dir.join("schedule-rules.json"));
    let l2 = lauf_in(l.dir.clone(), grund_cfg()).await;
    let s = l2.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["rules"][0]["id"], "b");
    assert_eq!(s["rules"][0]["enabled"], false);
}

#[tokio::test]
async fn alter_soc_sperrt_die_entladung_ueber_den_netz_sollwert() {
    let l = lauf("socalt", grund_cfg()).await;
    l.clock.advance(120_000);
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert_eq!(ops, vec![("gridSetpointW".into(), 0.0, "default".into(), Action::Command)], "T-0075: SoC älter als 90 s");
    assert_eq!(events(&l.kern, "control_discharge_floor")[0]["reason"], "soc_stale");
}

#[tokio::test]
async fn plan_regeln_ueber_den_bus_ersetzen() {
    let mut cfg = grund_cfg();
    cfg["optimizer"] = json!({"enabled": true, "allowGridDischarge": true});
    let l = lauf("planbus", cfg).await;
    let body = json!({"body": {"rules": [
        {"id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": -2500, "start": "11:45", "end": "12:15"},
        {"id": "fremd", "target": "gridSetpointW", "value": 1}
    ]}});
    let r = l.kern.handle_command("plan_rules_replace", &body).await.expect("Antwort");
    assert_eq!(r["body"]["count"], 1, "nur Plan-Regeln");
    l.kern.evaluate_schedule().await;
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), -2500.0, "rule:opt-1".into(), Action::Command)]);
    // ohne Optimierer verfallen Plan-Regeln im nächsten Takt
    let r = l.kern.handle_command("plan_rules_replace", &json!({"body": {"rules": []}})).await.expect("Antwort");
    assert_eq!(r["body"]["count"], 0);
    assert!(l.kern.handle_command("gibt_es_nicht", &json!({})).await.is_err());
}

/// S13-1 (Node `persistConfig`, server.js:811): auch Änderungen, die der Regeltakt selbst macht (Auto-Abschalten nach
/// Ablauf des Fensters), landen in `schedule-rules.json` und überstehen einen Neustart. Vorher rief der Takt nur den
/// leeren Hook `persist_config` — die Datei blieb auf dem Stand vom letzten Bedienen.
#[tokio::test]
async fn auto_abschaltung_ueberlebt_den_neustart() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["rules"] = json!([{"id": "hand", "target": "gridSetpointW", "value": 1200, "start": "11:30", "end": "12:30"}]);
    cfg["optimizer"] = json!({"allowGridCharge": true});
    let l = lauf("autoabschaltung", cfg).await;
    l.kern.evaluate_schedule().await;
    assert_eq!(l.kern.ctx.state.get(Slice::Schedule)["rules"][0]["_wasActive"], NOON);
    // Fenster vorbei (13:00): der Takt schaltet die Regel ab und legt den Stand ab.
    l.clock.advance(3_600_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(l.kern.ctx.state.get(Slice::Schedule)["rules"][0]["enabled"], false);
    let saved: Value = abgelegt(&l.dir, "schedule-rules.json");
    assert_eq!(saved["rules"][0]["enabled"], false, "{saved}");
    // Neustart ohne Regeln in der Config: die Datei trägt sie.
    let l2 = lauf_in(l.dir.clone(), grund_cfg()).await;
    let s = l2.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["rules"][0]["id"], "hand");
    assert_eq!(s["rules"][0]["enabled"], false);
}

/// Node server.js:781–796: erster Start mit eigener Ablage übernimmt die Regeln aus der Config und schreibt die Datei
/// (auch leer); beim zweiten Start gilt die Datei.
#[tokio::test]
async fn erster_start_uebernimmt_regeln_aus_der_config() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["rules"] = json!([{"id": "alt", "target": "gridSetpointW", "value": 100, "start": "10:00", "end": "11:00"}]);
    let l = lauf("migration", cfg).await;
    let saved: Value = abgelegt(&l.dir, "schedule-rules.json");
    assert_eq!(saved["rules"][0]["id"], "alt", "{saved}");
    let leer = lauf("migration-leer", grund_cfg()).await;
    let saved: Value = abgelegt(&leer.dir, "schedule-rules.json");
    assert_eq!(saved["rules"], json!([]));
}

/// Node `persistOptimizerRules` (server.js:749) + `plan_rules_replace`: Plan-Regeln liegen ohne Laufzeitfelder in
/// `optimizer-rules.json`; Hand-Regeln bleiben draußen.
#[tokio::test]
async fn plan_regeln_werden_fuer_den_neustart_abgelegt() {
    let mut cfg = grund_cfg();
    cfg["optimizer"] = json!({"enabled": true, "allowGridDischarge": true});
    let l = lauf("planablage", cfg).await;
    let body = json!({"body": {"rules": [
        {"id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": -2500,
         "start": "11:45", "end": "12:15", "planAt": 123, "_stored": {"ageMs": 0, "mono": 0}}
    ]}});
    l.kern.handle_command("plan_rules_replace", &body).await.expect("Antwort");
    let saved: Value = abgelegt(&l.dir, "optimizer-rules.json");
    assert_eq!(saved["rules"].as_array().map(Vec::len), Some(1), "{saved}");
    assert_eq!(saved["rules"][0]["id"], "opt-1");
    assert_eq!(saved["rules"][0]["planAt"], 123);
    assert!(saved["rules"][0].get("_stored").is_none(), "Laufzeitfelder bleiben draußen: {saved}");
}

/// Node `saveRules`/`retryFailedRuleSave`: ein gescheitertes Speichern kommt nur einmal ins Protokoll und wird im
/// nächsten Takt nachgeholt.
#[tokio::test]
async fn gescheitertes_speichern_wird_nachgeholt() {
    let l = lauf("nachholen", grund_cfg()).await;
    let file = l.dir.join("schedule-rules.json");
    liegt(&file);
    // Ordner statt Zwischendatei: Das Schreiben scheitert sofort, ohne auf die Platte zu warten.
    let sperre = l.dir.join("schedule-rules.json.tmp");
    std::fs::create_dir(&sperre).expect("Ordner");
    let regel = |v: i32| json!({"rules": [{"id": "a", "target": "gridSetpointW", "value": v, "start": "10:00", "end": "11:00"}]});
    l.kern.set_schedule_rules(&regel(1)).await;
    // Auf einem vollen Rechner scheitert das Schreiben erst nach der Antwort.
    let _ = dvhub_core::durable::outcome(&file, std::time::Duration::from_secs(60));
    l.kern.set_schedule_rules(&regel(2)).await;
    assert_eq!(events(&l.kern, "schedule_rules_store_error").len(), 1, "nur der erste Fehler einer Störung");
    std::fs::remove_dir(&sperre).expect("Ordner weg");
    l.kern.evaluate_schedule().await;
    let saved = abgelegt(&l.dir, "schedule-rules.json");
    assert_eq!(saved["rules"][0]["value"], 2, "{saved}");
}

/// Node `persistConfig` ruft den Schnappschuss nur bei einer Änderung (`if (!rulesChanged && !defaultsChanged) return`)
/// und gibt die Hand-Regeln (`getManualScheduleRules`) samt Quelle weiter.
#[tokio::test]
async fn schnappschuss_haken_nur_bei_aenderung() {
    #[derive(Default)]
    struct Rec(Mutex<Vec<(String, Value, Value)>>);
    impl dvhub_core::ports::SchedulePersist for Rec {
        fn persist(&self, source: &str, rules: &[Value], cfg: &Value) {
            self.0.lock().expect("Sperre").push((source.into(), Value::Array(rules.to_vec()), cfg.clone()));
        }
    }
    let l = lauf("schnappschuss", grund_cfg()).await;
    let rec = Arc::new(Rec::default());
    l.kern.ctx.ports.schedule_persist.install(rec.clone());
    let body = json!({"rules": [{"id": "a", "target": "gridSetpointW", "value": 100, "start": "10:00", "end": "11:00"}]});
    l.kern.set_schedule_rules(&body).await;
    l.kern.set_schedule_rules(&body).await;
    let calls = rec.0.lock().expect("Sperre").clone();
    assert_eq!(calls.len(), 1, "unverändert → kein zweiter Schnappschuss: {calls:?}");
    assert_eq!(calls[0].0, "operator_manual");
    assert_eq!(calls[0].1[0]["id"], "a");
    assert_eq!(calls[0].2["defaultGridSetpointW"], -50);
}

/// S13-2 (Node `getManualScheduleRules`/`replaceManualScheduleRules`, server.js:798–810): Der Kern trägt den Port
/// `schedule_rules` ein — Export liefert nur Hand-Regeln (ohne `_wasActive`, `days`, `oneTime`), Import ersetzt sie,
/// lässt Plan-Regeln stehen, speichert und zählt. Vorher blieb der Port leer: Export und Import ohne Regeln.
#[tokio::test]
async fn konfig_export_und_import_tragen_die_hand_regeln() {
    let mut cfg = grund_cfg();
    cfg["optimizer"] = json!({"enabled": true, "allowGridDischarge": true});
    let l = lauf("exportimport", cfg).await;
    l.kern
        .set_schedule_rules(
            &json!({"rules": [{"id": "hand", "target": "gridSetpointW", "value": 100, "start": "10:00", "end": "11:00", "days": [1]}]}),
        )
        .await;
    l.kern
        .handle_command(
            "plan_rules_replace",
            &json!({"body": {"rules": [{"id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "gridSetpointW", "value": -5, "start": "11:45", "end": "12:15"}]}}),
        )
        .await
        .expect("Antwort");
    let port = l.kern.ctx.ports.schedule_rules.get();
    let manual = port.manual_rules().await.expect("Dienst da");
    assert_eq!(manual.len(), 1, "Plan-Regeln gehören nicht in den Export: {manual:?}");
    assert_eq!(manual[0]["id"], "hand");
    assert!(manual[0].get("days").is_none(), "Node sanitizePersistedScheduleRules entfernt days");
    let n = port
        .replace_manual_rules(&[
            json!({"id": "neu", "target": "minSocPct", "value": 20}),
            json!({"id": "neu2", "target": "minSocPct", "value": 30}),
        ])
        .await;
    assert_eq!(n.map(|r| (r.count, r.persisted)), Some((2, true)));
    let s = l.kern.ctx.state.get(Slice::Schedule);
    let ids: Vec<&str> = s["rules"].as_array().expect("Regeln").iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(ids, vec!["opt-1", "neu", "neu2"], "Plan-Regeln bleiben vorn");
    let saved: Value = abgelegt(&l.dir, "schedule-rules.json");
    assert_eq!(saved["rules"].as_array().map(Vec::len), Some(2), "{saved}");
}

/// Sperr-Flaggen für die Akku-Aktuatoren wie Node (`battery-actuators.js` 164/170):
/// `charge_blocked` = Feldtest „Akku nicht laden“ läuft (nicht der Max-SoC-Netzladestopp),
/// `feed_in_blocked` = `feedInBlockedNow`, `paused_at_ms` = `ctrl.pausedAt`.
#[tokio::test]
async fn sperr_flaggen_fuer_akku_aktuatoren_wie_node() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("sperrflaggen", cfg).await;
    let flags = || l.kern.ctx.ports.control_state.get().flags();
    assert_eq!(flags(), dvhub_core::ports::ControlFlags::default(), "Ruhe: nichts gesperrt");

    // Einspeisesperre: Pflicht-Abregelung (forcedOff)
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["forcedOff"] = json!(true);
        l.kern.publish(&st);
    }
    assert!(flags().feed_in_blocked, "forcedOff → feed_in_blocked");
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["forcedOff"] = json!(false);
        st.ctrl["_lastDvFeedIn"] = json!(false);
        l.kern.publish(&st);
    }
    assert!(flags().feed_in_blocked, "_lastDvFeedIn false → feed_in_blocked");

    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["_lastDvFeedIn"] = json!(true);
        l.kern.publish(&st);
    }
    assert!(!flags().feed_in_blocked, "alles frei → keine Einspeisesperre");

    // Test ohne „Akku nicht laden“: keine Ladesperre, aber Negativpreis-Test → noch keine Einspeisesperre-Flagge
    let (c, r) = l.kern.curtailment_test_start("negativePrice", 2.0, false, None).await;
    assert_eq!(c, 200, "{r}");
    assert!(!flags().charge_blocked, "blockCharge false → keine Ladesperre");
    l.kern.curtailment_test_stop("operator").await;

    // Mit „Akku nicht laden“: Ladesperre, solange der Test läuft
    let (c, r) = l.kern.curtailment_test_start("dv", 2.0, true, None).await;
    assert_eq!(c, 200, "{r}");
    assert!(flags().charge_blocked, "Feldtest „Akku nicht laden“ → charge_blocked");
    // abgelaufen (monotone Frist), noch ohne Abtastung/Publish: Node prüft die Restzeit je Aufruf
    l.clock.advance_mono(121_000);
    l.clock.set(NOON + 121_000);
    assert!(!flags().charge_blocked, "Test abgelaufen → keine Ladesperre");

    // Not-Halt: pausedAt
    let (c, _) = l.kern.set_emergency_stop(true, &dvhub_core::Actor::default()).await;
    assert_eq!(c, 200);
    let at = flags().paused_at_ms.expect("pausedAt gesetzt");
    assert_eq!(at, l.kern.st.lock().await.ctrl["pausedAt"].as_i64().expect("ctrl.pausedAt"));
}

/// `plan_rules_replace` wie Node `insertOptimizerRules`: neue Plan-Regeln vorn, übrige Regeln
/// dahinter; eine alte, vom Bediener abgeschaltete Plan-Regel (`enabled:false`, gleicher `slotTs|target`) vererbt
/// `enabled:false` an die neue.
#[tokio::test]
async fn plan_regeln_vorn_und_abgeschaltete_slots_bleiben_aus() {
    let l = lauf("planregeln", grund_cfg()).await;
    {
        let mut st = l.kern.st.lock().await;
        st.set_rules(vec![
            json!({"id": "m1", "target": "gridSetpointW", "start": "10:00", "end": "11:00", "value": -100}),
            json!({"id": "p-alt-1", "source": "forecast_optimizer", "target": "gridSetpointW", "slotTs": 1000, "enabled": false}),
            json!({"id": "p-alt-2", "source": "forecast_optimizer", "target": "gridSetpointW", "slotTs": 2000}),
            json!({"id": "sma-1-1", "source": "small_market_automation", "target": "gridSetpointW"}),
            json!({"id": "p-alt-3", "source": "forecast_optimizer", "target": "chargeCurrentA", "slotTs": "x", "enabled": false}),
        ]);
    }
    let body = json!({"rules": [
        {"id": "p1", "source": "forecast_optimizer", "target": "gridSetpointW", "slotTs": 1000, "value": -500},
        {"id": "p2", "source": "forecast_optimizer", "target": "gridSetpointW", "slotTs": 2000, "value": -600},
        {"id": "p3", "source": "forecast_optimizer", "target": "chargeCurrentA", "slotTs": 1000, "value": 10},
        {"id": "p4", "source": "forecast_optimizer", "target": "chargeCurrentA", "slotTs": "x", "value": 5},
    ]});
    let r = l.kern.handle_command("plan_rules_replace", &json!({"body": body})).await.expect("Antwort");
    assert_eq!(r["status"], 200);
    let rules = l.kern.st.lock().await.rules();
    let ids: Vec<&str> = rules.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(ids, ["p1", "p2", "p3", "p4", "m1", "sma-1-1"], "Plan-Regeln vorn (Reihenfolge entscheidet)");
    assert_eq!(rules[0]["enabled"], false, "abgeschalteter Slot 1000|gridSetpointW bleibt aus");
    assert!(rules[1].get("enabled").is_none(), "Slot 2000 war nicht abgeschaltet");
    assert!(rules[2].get("enabled").is_none(), "anderes Ziel erbt nicht");
    assert!(rules[3].get("enabled").is_none(), "alte Regel ohne endliche slotTs vererbt nicht");
}

// ------------------------------------------------------------------------------------------------------------------
// (`dvhub`): Befehl `apply_control_target`, `CtrlView`, EOS-Schwelle, Mehr-GX-Übergabe,
// Planungs-Konfig Sungrow vor Mehr-GX.
// ------------------------------------------------------------------------------------------------------------------

/// Node `ctx.applyControlTarget(target, value, source, origin)` für den Netzanschluss-Wächter: Antwort ist das Ergebnis
/// selbst (`{ok, skipped, reason, error}`), nicht der Routen-Umschlag `{status, body}`.
#[tokio::test]
async fn apply_control_target_ueber_den_bus_wie_node() {
    let mut cfg = grund_cfg();
    cfg["optimizer"] = json!({"allowGridCharge": true});
    let l = lauf("p04-5", cfg).await;
    let cmd = json!({"target": "gridSetpointW", "value": 1200, "source": "grid_connection_reassert",
                     "origin": {"eosGridCharge": false, "storedPlan": null}});
    let r = l.kern.handle_command("apply_control_target", &cmd).await.expect("Befehl bekannt");
    assert_eq!(r["ok"], true, "Antwort: {r}");
    assert!(r.get("status").is_none() && r.get("body").is_none(), "kein Routen-Umschlag: {r}");
    assert_eq!(l.spur.take(), vec![("gridSetpointW".into(), 1200.0, "grid_connection_reassert".into(), Action::Command)]);
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["lastWrite"]["gridSetpointW"]["value"], 1200, "Zustand veröffentlicht");
    assert!(s["lastWrite"]["gridSetpointW"].get("eosGridCharge").is_none());
    // Herkunft wie Node `{eosGridCharge, storedPlan}`: EOS-Netzladen braucht die Netzlade-Lizenz – derselbe Wert, der
    // ohne Herkunft durchging, wird jetzt abgelehnt.
    let cmd = json!({"target": "gridSetpointW", "value": 1200, "source": "eos", "origin": {"eosGridCharge": true, "storedPlan": null}});
    let r = l.kern.handle_command("apply_control_target", &cmd).await.expect("Befehl bekannt");
    assert_eq!(r, json!({"ok": false, "error": "grid_charge_not_allowed"}));
    assert!(l.spur.take().is_empty());
    // Akku-Hilfe ohne freigeschaltetes Ziel: Node-Fehlertext, kein Write.
    let r = l
        .kern
        .handle_command(
            "apply_control_target",
            &json!({"target": "maxDischargeW", "value": 3200, "source": "grid_connection_assist", "origin": null}),
        )
        .await
        .expect("Befehl bekannt");
    assert_eq!(r, json!({"ok": false, "error": "write target not enabled in config"}));
    assert!(l.spur.take().is_empty());
}

/// `state.ctrl` lesbar für `dvhub-grid`/`dvhub-iface` über den Port `CtrlView` (der Kern setzt ihn beim Start ein).
#[tokio::test]
async fn ctrl_view_zeigt_den_kern_zustand() {
    let l = lauf("ctrlview", grund_cfg()).await;
    let view = l.kern.ctx.ports.ctrl_view.get();
    assert!(view.get("gibtEsNicht").is_none(), "fehlender Schlüssel = undefined");
    l.kern.handle_command("emergency_stop", &json!({})).await.expect("Not-Halt");
    assert_eq!(view.get("discretionaryWritesPaused"), Some(json!(true)));
    l.kern.handle_command("emergency_resume", &json!({})).await.expect("weiter");
    assert_eq!(view.get("discretionaryWritesPaused"), Some(json!(false)));
}

#[derive(Default)]
struct NetzHaken {
    regeln: Mutex<Vec<Option<Value>>>,
    antwort: Mutex<Value>,
    plan: Mutex<u32>,
}
impl dvhub_core::ports::GridHooks for NetzHaken {
    fn eos_threshold_tick(&self, rule: Option<&Value>) -> Value {
        self.regeln.lock().expect("Sperre").push(rule.cloned());
        self.antwort.lock().expect("Sperre").clone()
    }
    fn planning_cfg(&self, cfg: &Value) -> Value {
        *self.plan.lock().expect("Sperre") += 1;
        let mut c = cfg.clone();
        c["vonMehrGx"] = json!(true);
        c
    }
}

/// Node schedule-eval 3180–3185 (`eosThreshold.tick(eff.value == null ? null :
/// eff.rule)` nur für `gridSetpointW`, vor dem Schreiben); das Ergebnis steht in `state.ctrl.eosThreshold`, ohne Dienst
/// bleibt der Schlüssel weg.
#[tokio::test]
async fn eos_schwelle_je_takt() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["rules"] = json!([{"id": "r1", "target": "gridSetpointW", "value": -300, "start": "11:00", "end": "13:00"}]);
    let l = lauf("eosschwelle", cfg).await;
    let haken = Arc::new(NetzHaken::default());
    l.kern.ctx.ports.grid_hooks.install(haken.clone());
    l.kern.evaluate_schedule().await;
    let regeln = haken.regeln.lock().expect("Sperre").clone();
    assert_eq!(regeln.len(), 1, "nur für gridSetpointW");
    assert_eq!(regeln[0].as_ref().and_then(|r| r.get("id")), Some(&json!("r1")), "die wirksame Regel");
    let ctrl = l.kern.ctx.ports.ctrl_view.get();
    assert!(ctrl.get("eosThreshold").is_none(), "ohne Ergebnis bleibt der Schlüssel weg");
    // Dienst meldet eine Schwelle → state.ctrl.eosThreshold; danach wieder null → null (Node publish(null)).
    *haken.antwort.lock().expect("Sperre") = json!({"thresholdW": 5000, "requested": true});
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(ctrl.get("eosThreshold"), Some(json!({"thresholdW": 5000, "requested": true})));
    *haken.antwort.lock().expect("Sperre") = Value::Null;
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(ctrl.get("eosThreshold"), Some(Value::Null));
    // Standardwert ohne Regel: tick(undefined) → None
    l.kern.handle_command("rules_set", &json!({"body": {"rules": []}})).await.expect("Regeln");
    haken.regeln.lock().expect("Sperre").clear();
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(haken.regeln.lock().expect("Sperre").clone(), vec![None]);
}

struct SungrowHaken;
impl dvhub_core::ports::SocHooks for SungrowHaken {
    fn planning_cfg(&self, cfg: &Value) -> Option<Value> {
        let mut c = cfg.clone();
        c["vonSungrow"] = json!(true);
        Some(c)
    }
}

/// Node `multi-gx/planning.js#planningCfg`: der Sungrow-Zweig (zwei WR) gewinnt und schließt den Mehr-GX-Zweig aus;
/// ohne ihn rechnet Mehr-GX.
#[tokio::test]
async fn planungs_konfig_sungrow_vor_mehr_gx() {
    let ports = dvhub_core::ports::Ports::default();
    let grid = Arc::new(NetzHaken::default());
    ports.grid_hooks.install(grid.clone());
    let hooks = dvhub_kern::regeltakt::PortHooks(ports.clone());
    use dvhub_kern::regeltakt::ControlHooks;
    let c = hooks.planning_cfg(&json!({"a": 1}));
    assert_eq!(c, json!({"a": 1, "vonMehrGx": true}), "ohne Sungrow: Mehr-GX");
    ports.soc_hooks.install(Arc::new(SungrowHaken));
    let c = hooks.planning_cfg(&json!({"a": 1}));
    assert_eq!(c, json!({"a": 1, "vonSungrow": true}), "Sungrow schließt Mehr-GX aus");
    assert_eq!(*grid.plan.lock().expect("Sperre"), 1, "Mehr-GX im Sungrow-Fall nicht gefragt");
}

/// Was der Takt-Teil von `dvhub-grid` im Takt sieht und tut.
struct TaktProbe {
    spur: Arc<Spur>,
    log: Mutex<Vec<Value>>,
}
#[async_trait]
impl dvhub_core::ports::GridTakt for TaktProbe {
    async fn floor_handoff_maintain(&self, cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        let vorher: Vec<String> = self.spur.take().into_iter().map(|o| o.0).collect();
        let r = kern.apply_control_target("chargeCurrentA", 12.0, "multi_gx_handoff", &Value::Null).await;
        let lw = kern.last_write("chargeCurrentA");
        kern.ctrl_set("_probe", json!({"n": 1}));
        self.log.lock().expect("Sperre").push(json!({
            "teil": "uebergabe", "cfgDefault": cfg["schedule"]["defaultGridSetpointW"], "vorher": vorher, "r": [r["ok"].clone(), r["address"].clone()],
            "lw": lw.map(|v| json!([v["value"], v["source"]])), "probe": kern.ctrl_get("_probe"),
        }));
    }
    async fn after_setpoints(&self, _cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        let bis_hier: Vec<String> = self.spur.take().into_iter().map(|o| o.0).collect();
        self.log.lock().expect("Sperre").push(json!({
            "teil": "nach", "bisHier": bis_hier, "grid": kern.last_write("gridSetpointW").map(|v| v["value"].clone()),
            "hold": kern.ctrl_get("eosGridHold"), "fehlt": kern.ctrl_get("gibtEsNicht"),
        }));
    }
}

/// Node schedule-eval 3163 (`await floorHandoff.maintain(applyControlTarget)`, vor den Sollwerten) und 3452–3460
/// (`peakShavingDischargeTick()`, `peakShavingBuiltin.tick()` nach `eosGridHold`): `dvhub-grid` schreibt im selben Takt über
/// den Kern, liest `state.ctrl` und `lastWrite`; ein `ctrl`-Wert steht danach im Zustand.
#[tokio::test]
async fn netz_takt_mit_kern_zugang_an_den_node_stellen() {
    let l = lauf("netztakt", grund_cfg()).await;
    let probe = Arc::new(TaktProbe { spur: l.spur.clone(), log: Mutex::new(Vec::new()) });
    l.kern.ctx.ports.grid_takt.install(probe.clone());
    l.kern.evaluate_schedule().await;
    let log = probe.log.lock().expect("Sperre").clone();
    assert_eq!(
        log,
        vec![
            json!({"teil": "uebergabe", "cfgDefault": -50, "vorher": [], "r": [true, 2705],
                   "lw": [12, "multi_gx_handoff"], "probe": {"n": 1}}),
            json!({"teil": "nach", "bisHier": ["chargeCurrentA", "gridSetpointW"], "grid": -50, "hold": null,
                   "fehlt": null}),
        ]
    );
    assert_eq!(l.kern.ctx.ports.ctrl_view.get().get("_probe"), Some(json!({"n": 1})), "ctrl_set bleibt im Zustand");
}

/// EEBUS-Attrappe (`dvhub-iface`): Not-Halt-Rücknahme, Wiederaufnahme und `state.ctrl`-Felder.
struct EebusAttrappe {
    stop: Value,
    resume: Value,
    ctrl: Mutex<serde_json::Map<String, Value>>,
    aufrufe: Mutex<Vec<(String, bool)>>,
    tor: Arc<Spur>,
}

#[async_trait]
impl dvhub_core::ports::EebusPort for EebusAttrappe {
    fn limits(&self) -> dvhub_core::ports::EebusLimits {
        dvhub_core::ports::EebusLimits::default()
    }
    fn devices(&self) -> Vec<dvhub_core::ports::EebusDevice> {
        Vec::new()
    }
    async fn set_device_limit(&self, _ski: &str, _w: Option<f64>) -> dvhub_core::ports::PortResult<()> {
        Ok(())
    }
    async fn emergency_stop(&self) -> Value {
        self.aufrufe.lock().expect("Sperre").push(("stop".into(), self.tor.is_halted()));
        self.stop.clone()
    }
    fn resume_after_emergency_stop(&self) -> Value {
        self.aufrufe.lock().expect("Sperre").push(("resume".into(), self.tor.is_halted()));
        self.resume.clone()
    }
    fn ctrl_values(&self) -> serde_json::Map<String, Value> {
        self.ctrl.lock().expect("Sperre").clone()
    }
}

fn eebus_attrappe(l: &Lauf, stop: Value) -> Arc<EebusAttrappe> {
    let e = Arc::new(EebusAttrappe {
        stop,
        resume: json!({"ok": true, "resumed": 2}),
        ctrl: Mutex::default(),
        aufrufe: Mutex::default(),
        tor: l.spur.clone(),
    });
    l.kern.ctx.ports.eebus.install(e.clone());
    e
}

/// Node `control-commands.js:232/276`: Not-Halt gibt die DVhub-eigenen EEBUS-Grenzen einmal frei (nach dem Tor-Halt,
/// nach der Wallbox), das Aufheben lässt EEBUS wieder anlaufen. Der EEBUS-Dienst besteht in Node immer
/// (`server.js:2199`) – ohne laufenden Hilfsprozess meldet er `{ok:true, skipped:"not_running"}`.
#[tokio::test]
async fn not_halt_gibt_eebus_frei_und_nimmt_es_wieder_auf() {
    let actor = dvhub_kern::emergency_stop::Actor { ip: Some("10.0.0.9".into()), ..Default::default() };
    let l = lauf("nothalt-eebus", grund_cfg()).await;
    let e = eebus_attrappe(&l, json!({"ok": true, "released": 1, "heartbeat": "stopped"}));
    let (_, r) = l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r["devices"]["eebus"], json!({"ok": true, "released": 1, "heartbeat": "stopped"}));
    let (_, r) = l.kern.set_emergency_stop(false, &actor).await;
    assert_eq!(r["eebus"], json!({"ok": true, "resumed": 2}));
    let keys: Vec<&String> = r.as_object().expect("obj").keys().collect();
    assert_eq!(keys, ["ok", "resumed", "persisted", "eebus"]);
    assert_eq!(*e.aufrufe.lock().expect("Sperre"), vec![("stop".to_string(), true), ("resume".to_string(), false)]);
    // Ohne Dienst-Attrappe: Vorgabe des Ports wie Node ohne Hilfsprozess.
    let l2 = lauf("nothalt-eebus-ohne", grund_cfg()).await;
    let (_, r2) = l2.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r2["devices"]["eebus"], json!({"ok": true, "skipped": "not_running"}));
    let (_, r2) = l2.kern.set_emergency_stop(false, &actor).await;
    assert_eq!(r2["eebus"], json!({"ok": true, "skipped": "not_running"}));
    // Fehlschlag: gemeldet mit Ziel `eebus`, Not-Halt bleibt.
    let l3 = lauf("nothalt-eebus-fehler", grund_cfg()).await;
    eebus_attrappe(&l3, json!({"ok": false, "error": "abc: write failed", "released": 0}));
    let (_, r3) = l3.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(r3["paused"], true);
    assert_eq!(events(&l3.kern, "emergency_stop_neutralize_failed"), vec![json!({"target": "eebus", "error": "abc: write failed"})]);
}

/// Die Felder, die Node-EEBUS direkt in `state.ctrl` schreibt, liegen vor jedem Takt und beim
/// Veröffentlichen auf `state.ctrl` (Takt: §14a-Erzeugungssperre hält die DC-Einspeisung zu).
#[tokio::test]
async fn eebus_felder_liegen_auf_state_ctrl() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    let l = lauf("eebus-ctrl", cfg).await;
    let e = eebus_attrappe(&l, Value::Null);
    e.ctrl.lock().expect("Sperre").extend([
        ("eebusProductionBlock".to_string(), json!(true)),
        ("eebusConsumptionLimitW".to_string(), json!(4200)),
        ("eebusConsumptionLimitUntil".to_string(), Value::Null),
    ]);
    l.kern.evaluate_schedule().await;
    let s = l.kern.ctx.state.get(Slice::Schedule);
    assert_eq!(s["active"]["feedExcessDcPv"]["source"], "paragraph14a_production_block");
    let c = l.kern.ctx.state.get(Slice::Ctrl);
    assert_eq!((c["eebusConsumptionLimitW"].clone(), c["eebusConsumptionLimitUntil"].clone()), (json!(4200), Value::Null));
    assert!(c.get("eebusWallboxCapW").is_none(), "fehlendes Feld bleibt ungesetzt");
    // Beim Veröffentlichen ohne Takt (hier: Not-Halt) gilt der neue Stand.
    e.ctrl.lock().expect("Sperre").insert("eebusWallboxCapW".into(), json!(3680));
    let actor = dvhub_kern::emergency_stop::Actor::default();
    l.kern.set_emergency_stop(true, &actor).await;
    assert_eq!(l.kern.ctx.state.get(Slice::Ctrl)["eebusWallboxCapW"], 3680);
    assert_eq!(l.kern.ctrl_view().get("eebusWallboxCapW"), Some(json!(3680)));
}

/// Mehr-GX-Hooks mit Aufzeichnung.
#[derive(Default)]
struct Uebergabe {
    hold: Option<f64>,
    restore: Option<f64>,
    gesehen: Mutex<Vec<Value>>,
}

impl dvhub_core::ports::GridHooks for Uebergabe {
    fn floor_hold(&self, _cfg: &Value, req: &Value, kern_state: &Value) -> Option<f64> {
        self.gesehen.lock().expect("Sperre").push(json!({"req": req, "hatCtrl": kern_state["ctrl"].is_object(),
            "hatSchedule": kern_state["schedule"].is_object()}));
        self.hold
    }
    fn floor_stop_restore(&self, value: f64) -> bool {
        self.restore == Some(value)
    }
}

/// Node schedule-eval 2410: Am harten Boden (frischer SoC) darf die zweite Anlage übernehmen (`onFloorHold`);
/// bei unbekanntem SoC hält der Boden ohne Frage.
#[tokio::test]
async fn boden_uebergabe_an_die_zweite_anlage() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": 2704});
    let l = lauf("boden-uebergabe", cfg).await;
    let h = Arc::new(Uebergabe { hold: Some(1500.0), ..Default::default() });
    l.kern.ctx.ports.grid_hooks.install(h.clone());
    l.victron.set(json!({"soc": 3, "fieldUpdatedAt": {"soc": NOON}}));
    let (c, _) = l.kern.apply_manual_control_write("maxDischargeW", 5000.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(c, 200);
    assert_eq!(l.spur.take()[0].1, 1500.0, "Wert der Übergabe statt Boden");
    assert!(events(&l.kern, "control_discharge_floor").is_empty());
    assert_eq!(
        *h.gesehen.lock().expect("Sperre"),
        vec![json!({"req": {"target": "maxDischargeW", "requested": 5000, "original": 5000, "source": "api_manual_write"},
            "hatCtrl": true, "hatSchedule": true})]
    );
    // Netz-Sollwert mit Einspeise-Puffer (#12): `original` ist der Wunsch vor dem Puffer.
    l.kern.ctx.ports.prices.install(Arc::new(Preis(5.0)));
    h.gesehen.lock().expect("Sperre").clear();
    l.kern.apply_manual_control_write("gridSetpointW", -20.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(
        h.gesehen.lock().expect("Sperre")[0]["req"],
        json!({"target": "gridSetpointW", "requested": -50, "original": -20, "source": "api_manual_write"})
    );
    // Ohne Übergabe (None): Boden wie bisher.
    let l2 = lauf("boden-uebergabe-nein", grund_cfg_mit_entladen()).await;
    l2.kern.ctx.ports.grid_hooks.install(Arc::new(Uebergabe::default()));
    l2.victron.set(json!({"soc": 3, "fieldUpdatedAt": {"soc": NOON}}));
    l2.kern.apply_manual_control_write("maxDischargeW", 5000.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(l2.spur.take()[0].1, 0.0);
    assert_eq!(events(&l2.kern, "control_discharge_floor")[0]["reason"], "below_hard_floor");
    // SoC unbekannt: keine Übergabe, der Hook wird nicht gefragt.
    let l3 = lauf("boden-uebergabe-unbekannt", grund_cfg_mit_entladen()).await;
    let h3 = Arc::new(Uebergabe { hold: Some(1500.0), ..Default::default() });
    l3.kern.ctx.ports.grid_hooks.install(h3.clone());
    l3.victron.set(json!({}));
    l3.kern.apply_manual_control_write("maxDischargeW", 5000.0, false, false, "api_manual_write", &Default::default()).await;
    assert_eq!(l3.spur.take()[0].1, 0.0);
    assert!(h3.gesehen.lock().expect("Sperre").is_empty());
}

fn grund_cfg_mit_entladen() -> Value {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["maxDischargeW"] = json!({"enabled": true, "address": 2704});
    cfg
}

/// Node schedule-eval 1966: Im Not-Halt lässt das Tor die Rücknahme der Mehr-GX-Übergabe (`multi_gx_handoff_stop`)
/// genau einmal durch – nur den angemeldeten Wert (`isStopRestore`).
#[tokio::test]
async fn not_halt_laesst_die_uebergabe_ruecknahme_einmal_durch() {
    let actor = dvhub_kern::emergency_stop::Actor::default();
    let l = lauf("uebergabe-stop", grund_cfg_mit_entladen()).await;
    l.kern.ctx.ports.grid_hooks.install(Arc::new(Uebergabe { restore: Some(4000.0), ..Default::default() }));
    l.kern.set_emergency_stop(true, &actor).await;
    l.spur.take();
    let src = "multi_gx_handoff_stop";
    let (_, r) = l.kern.apply_manual_control_write("maxDischargeW", 3000.0, false, false, src, &Default::default()).await;
    assert_eq!(r["error"], "emergency_stop_active", "nicht angemeldeter Wert: gesperrt");
    let (c, r) = l.kern.apply_manual_control_write("maxDischargeW", 4000.0, false, false, src, &Default::default()).await;
    assert_eq!(c, 200, "{r}");
    assert_eq!(l.spur.take().iter().map(|o| o.1).collect::<Vec<_>>(), vec![4000.0]);
    let (_, r) = l.kern.apply_manual_control_write("maxDischargeW", 4000.0, false, false, src, &Default::default()).await;
    assert_eq!(r["error"], "emergency_stop_active", "nur einmal je Not-Halt");
    assert!(l.spur.take().is_empty());
}

// ---------------------------------------------------------------------------------------------------------------
// DV-Schnittstelle am Kern (`dvhub-iface`-Server → Bus): Lease und LUOX-Teilvorgabe (Node server.js:1486–1560,
// dv-interface-luox.js:131–230)
// ---------------------------------------------------------------------------------------------------------------

/// Begrenzer-Attrappe (Node `ctx.feedInLimit.set('dv', w)`).
#[derive(Default)]
struct Begrenzer {
    rufe: Arc<Mutex<Vec<Option<f64>>>>,
    fehler: Option<String>,
}

impl dvhub_kern::regeltakt::ControlHooks for Begrenzer {
    fn has_dv_source_limit(&self) -> bool {
        true
    }
    fn dv_source_limit(&self, w: Option<f64>) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>> {
        // Erst beim Ablauf festhalten: ein nie abgewartetes Begrenzer-Versprechen zählt nicht.
        let rufe = self.rufe.clone();
        let f = self.fehler.clone();
        Some(Box::pin(async move {
            rufe.lock().expect("Sperre").push(w);
            f.map_or(Ok(()), Err)
        }))
    }
}

async fn dv(l: &Lauf, name: &str, body: Value) -> Value {
    l.kern.dv_command(name, &body).await.expect("dv-Befehl")
}

fn ctrl(l: &Lauf) -> Value {
    (*l.kern.ctx.state.get(Slice::Ctrl)).clone()
}

/// A24: Die Restzeit des Leases läuft monoton ab – ein Sprung der Wanduhr verlängert oder verkürzt sie nicht;
/// abgelaufen erst, wenn mehr Zeit vergangen ist als die Restzeit (Node `>`).
#[tokio::test]
async fn dv_lease_laeuft_monoton_ab() {
    let l = lauf("dv-lease", grund_cfg()).await;
    let r = dv(&l, "dv_forced_off", json!({"reason": "fc16_addr0_0000", "until": NOON + 60_000})).await;
    assert_eq!((r["ok"].clone(), r["forcedOff"].clone(), r["luox"].clone()), (json!(true), json!(true), Value::Null));
    assert_eq!(ctrl(&l)["offUntil"], NOON + 60_000);
    // Wanduhr springt eine Stunde vor: kein Ablauf (monoton erst 0 ms vergangen).
    l.clock.set(NOON + 3_600_000);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(ctrl(&l)["forcedOff"], true);
    // Wanduhr zurück, monoton genau die Restzeit: noch nicht (Node `>`).
    l.clock.set(NOON - 3_600_000);
    l.clock.advance_mono(60_000);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(ctrl(&l)["forcedOff"], true);
    l.clock.advance_mono(1);
    l.kern.expire_lease_if_needed().await;
    let c = ctrl(&l);
    assert_eq!((c["forcedOff"].clone(), c["offUntil"].clone(), c["lastSignal"].clone()), (json!(false), json!(0), json!("lease_expired")));
    assert_eq!(events(&l.kern, "ctrl_lease_expired").len(), 1);
    // Ohne Marke (offUntil von außen gesetzt, z. B. aus dem gespeicherten Stand): Wanduhr, ebenfalls `>`.
    {
        let mut st = l.kern.st.lock().await;
        st.ctrl["forcedOff"] = json!(true);
        st.ctrl["offUntil"] = json!(NOON + 5_000);
    }
    l.clock.set(NOON + 5_000);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(l.kern.st.lock().await.ctrl["forcedOff"], true, "Wanduhr genau auf der Frist: noch nicht");
    l.clock.set(NOON + 5_001);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(ctrl(&l)["forcedOff"], false);
    let r = dv(&l, "dv_forced_on", json!({"reason": "fc16_addr3_0000"})).await;
    assert_eq!(r["forcedOff"], false);
    assert_eq!(events(&l.kern, "ctrl_on")[0]["reason"], "fc16_addr3_0000");
}

/// LUOX: 0 % = abregeln bis 15 min nach dem letzten Watchdog; der Watchdog schiebt die Frist; Ablauf setzt die
/// Vorgabe auf 100 %.
#[tokio::test]
async fn luox_watchdog_und_null_prozent() {
    let l = lauf("luox-null", grund_cfg()).await;
    let r = dv(&l, "dv_limit_pct", json!({"pct": 0, "reason": "luox_holding2_0", "refW": 20000})).await;
    assert_eq!((r["mode"].clone(), r["forcedOff"].clone()), (json!("off"), json!(true)));
    assert_eq!(r["luox"], json!({"setpointPct": 0, "watchdogAt": null}));
    assert_eq!(ctrl(&l)["offUntil"], NOON + 900_000);
    l.clock.advance(600_000);
    let r = dv(&l, "dv_watchdog_refresh", json!({})).await;
    assert_eq!(r["luox"]["watchdogAt"], NOON + 600_000);
    assert_eq!(ctrl(&l)["offUntil"], NOON + 600_000 + 900_000, "Watchdog schiebt das Lease");
    // Neue 0-%-Vorgabe 5 min nach dem Watchdog: Frist bleibt 15 min ab dem Watchdog (monoton), nicht ab jetzt.
    l.clock.advance(300_000);
    dv(&l, "dv_limit_pct", json!({"pct": 0, "reason": "luox_holding2_0", "refW": 20000})).await;
    assert_eq!(ctrl(&l)["offUntil"], NOON + 600_000 + 900_000);
    l.clock.advance(600_000);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(ctrl(&l)["forcedOff"], true, "genau 15 min: noch nicht");
    l.clock.advance(1);
    l.kern.expire_lease_if_needed().await;
    assert_eq!(ctrl(&l)["forcedOff"], false);
    let r = dv(&l, "dv_expire_lease", json!({})).await;
    assert_eq!(r["luox"]["setpointPct"], 100, "Lease-Ablauf → Vorgabe 100 %");
    // 100 %: frei
    dv(&l, "dv_limit_pct", json!({"pct": 0, "reason": "a", "refW": 20000})).await;
    let r = dv(&l, "dv_limit_pct", json!({"pct": 100, "reason": "luox_holding2_100", "refW": 20000})).await;
    assert_eq!((r["mode"].clone(), r["forcedOff"].clone()), (json!("full"), json!(false)));
    assert_eq!(events(&l.kern, "ctrl_on").last().expect("ctrl_on")["reason"], "luox_holding2_100");
}

/// T11-2: Schwieg der Vermarkter länger als 15 min, bekommt seine nächste Vorgabe eine frische Frist (wie ohne je
/// geschriebenen Watchdog) und fällt nicht im selben Takt wieder weg. Vorher gilt weiter: 15 min ab dem Watchdog, mindestens
/// aber eine Minute, damit der Watchdog des Vermarkters noch rechtzeitig folgen kann.
#[tokio::test]
async fn luox_vorgabe_nach_abgelaufenem_watchdog() {
    let teil_cfg = {
        let mut c = grund_cfg();
        c["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true});
        c
    };
    for (pause_s, rest_s) in [(300_i64, 600_i64), (840, 60), (870, 60), (899, 60), (900, 900), (1200, 900), (86_400, 900)] {
        for pct in [0, 40] {
            let l = lauf(&format!("luox-pause-{pause_s}-{pct}"), teil_cfg.clone()).await;
            dv(&l, "dv_watchdog_refresh", json!({})).await;
            l.clock.advance(pause_s * 1000);
            l.kern.expire_lease_if_needed().await;
            dv(&l, "dv_limit_pct", json!({"pct": pct, "reason": "luox", "refW": 20000})).await;
            let now = NOON + pause_s * 1000;
            let c = ctrl(&l);
            let until = if c["forcedOff"] == true { &c["offUntil"] } else { &c["dvLimitUntil"] };
            assert_eq!(*until, json!(now + rest_s * 1000), "Pause {pause_s} s, Vorgabe {pct} %: {c}");
            l.clock.advance(1000);
            l.kern.expire_lease_if_needed().await;
            let c = ctrl(&l);
            assert!(c["forcedOff"] == true || c["dvLimitPct"] == pct, "Vorgabe gilt weiter: {c}");
            // Schweigt der Vermarkter danach, endet sie nach der Frist.
            l.clock.advance(rest_s * 1000);
            l.kern.expire_lease_if_needed().await;
            let c = ctrl(&l);
            assert!(c["forcedOff"] == false && c["dvLimitPct"].is_null(), "Frist abgelaufen: {c}");
        }
    }
}

/// Teilvorgabe ohne Begrenzer, Steuerpunkt oder Referenzleistung: sicherheitshalber ganz abregeln.
#[tokio::test]
async fn luox_teilvorgabe_ohne_begrenzer_regelt_ab() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706});
    let l = lauf("luox-teil-ohne", cfg).await;
    let r = dv(&l, "dv_limit_pct", json!({"pct": 40, "reason": "luox_holding2_40", "refW": 20000})).await;
    assert_eq!((r["mode"].clone(), r["fallback"].clone(), r["forcedOff"].clone()), (json!("off"), json!(true), json!(true)));
    assert_eq!(
        events(&l.kern, "dv_partial_as_off"),
        vec![json!({"pct": 40, "reason": "luox_holding2_40", "refW": 20000, "limiter": true})]
    );
    assert_eq!(events(&l.kern, "ctrl_off")[0]["reason"], "luox_holding2_40_partial_as_off");
    // Mit Begrenzer, aber ohne Referenzleistung: ebenso.
    let l2 = lauf("luox-teil-ohne-ref", grund_cfg()).await;
    l2.kern.set_hooks(Arc::new(Begrenzer::default()));
    let r = dv(&l2, "dv_limit_pct", json!({"pct": 40, "reason": "x", "refW": 0})).await;
    assert_eq!(r["fallback"], true);
    assert_eq!(events(&l2.kern, "dv_partial_as_off")[0]["limiter"], false);
}

/// Teilvorgabe mit Begrenzer: Grenze = Prozent × Referenzleistung; Watchdog-Ablauf → 100 % und Grenze zurück;
/// Fehlschlag des Begrenzers → ganz abregeln.
#[tokio::test]
async fn luox_teilvorgabe_mit_begrenzer() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706});
    let l = lauf("luox-teil", cfg.clone()).await;
    let b = Arc::new(Begrenzer::default());
    l.kern.set_hooks(b.clone());
    dv(&l, "dv_forced_off", json!({"reason": "vorher"})).await;
    let r = dv(&l, "dv_limit_pct", json!({"pct": 40.4, "reason": "luox_holding2_40", "refW": 20001})).await;
    assert_eq!((r["mode"].clone(), r["limitW"].clone(), r["forcedOff"].clone()), (json!("limit"), json!(8000), json!(false)));
    let c = ctrl(&l);
    assert_eq!(
        (c["dvLimitPct"].clone(), c["dvLimitUntil"].clone(), c["lastSignal"].clone()),
        (json!(40), json!(NOON + 900_000), json!("luox_holding2_40"))
    );
    assert_eq!(events(&l.kern, "ctrl_limit"), vec![json!({"pct": 40, "limitW": 8000, "reason": "luox_holding2_40"})]);
    tokio::task::yield_now().await;
    for _ in 0..50 {
        if !b.rufe.lock().expect("Sperre").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(*b.rufe.lock().expect("Sperre"), vec![Some(8000.0)]);
    // Watchdog-Frist abgelaufen → 100 %, Grenze zurück.
    l.clock.advance(900_001);
    l.kern.expire_lease_if_needed().await;
    for _ in 0..50 {
        if b.rufe.lock().expect("Sperre").len() > 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(*b.rufe.lock().expect("Sperre"), vec![Some(8000.0), None]);
    assert_eq!(ctrl(&l)["dvLimitPct"], Value::Null);
    assert_eq!(l.kern.st.lock().await.dv_luox["setpointPct"], 100);
    // Begrenzer schlägt fehl → abregeln mit `_limit_failed`.
    let l2 = lauf("luox-teil-fehler", cfg).await;
    l2.kern.set_hooks(Arc::new(Begrenzer { fehler: Some("tor zu".into()), ..Default::default() }));
    dv(&l2, "dv_limit_pct", json!({"pct": 50, "reason": "r", "refW": 10000})).await;
    for _ in 0..100 {
        if ctrl(&l2)["forcedOff"] == true {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let c = ctrl(&l2);
    assert_eq!((c["forcedOff"].clone(), c["dvLimitPct"].clone()), (json!(true), Value::Null));
    assert_eq!(events(&l2.kern, "ctrl_off")[0]["reason"], "r_limit_failed");
    assert_eq!(events(&l2.kern, "dv_feedin_limit_error")[0]["error"], "tor zu");
}

/// Schiedsrichter-Attrappe (Port `feed_in_limit`).
#[derive(Default)]
struct Schiedsrichter {
    rufe: Arc<Mutex<Vec<(String, Option<f64>)>>>,
}

impl dvhub_core::ports::FeedInLimitHooks for Schiedsrichter {
    fn has_source_limit(&self) -> bool {
        true
    }
    fn set_source_limit(
        &self,
        source: &str,
        w: Option<f64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        let rufe = self.rufe.clone();
        let source = source.to_owned();
        Box::pin(async move {
            rufe.lock().expect("Sperre").push((source, w));
            Ok(())
        })
    }
}

/// Ohne Test-Hooks nimmt der Kern den Schiedsrichter aus `ctx.ports.feed_in_limit` (Quelle `dv`).
#[tokio::test]
async fn luox_teilvorgabe_ueber_den_schiedsrichter_port() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706});
    let l = lauf("luox-port", cfg).await;
    let s = Arc::new(Schiedsrichter::default());
    l.kern.ctx.ports.feed_in_limit.install(s.clone());
    let r = dv(&l, "dv_limit_pct", json!({"pct": 25, "reason": "luox_holding2_25", "refW": 20000})).await;
    assert_eq!(r["limitW"], 5000);
    for _ in 0..50 {
        if !s.rufe.lock().expect("Sperre").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    dv(&l, "dv_limit_pct", json!({"pct": 100, "reason": "luox_holding2_100", "refW": 20000})).await;
    for _ in 0..50 {
        if s.rufe.lock().expect("Sperre").len() > 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert_eq!(*s.rufe.lock().expect("Sperre"), vec![("dv".to_owned(), Some(5000.0)), ("dv".to_owned(), None)]);
}

/// Akku-Attrappe, die bei der Not-Halt-Rücknahme festhält, was andere Pakete in diesem Moment auf `state.ctrl` sehen.
struct AkkuBeobachter {
    ctx: Ctx,
    gesehen: Mutex<Vec<Value>>,
}

#[async_trait]
impl dvhub_core::ports::BatteryActuator for AkkuBeobachter {
    fn supports(&self, _name: &str) -> bool {
        true
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(
        &self,
        _name: &str,
        _t: dvhub_core::ports::BatteryTarget,
        _v: f64,
        _s: &str,
        _o: dvhub_core::ports::ApplyOptions,
    ) -> dvhub_core::ports::ActuatorApply {
        dvhub_core::ports::ActuatorApply::default()
    }
    async fn revoke(&self, _name: &str, _reason: &str, _u: Option<u64>) -> dvhub_core::ports::Revoke {
        dvhub_core::ports::Revoke::default()
    }
    async fn tick(&self) {}
    async fn release_all(&self, _reason: &str) {
        let c = self.ctx.ports.ctrl_view.get();
        let s = self.ctx.state.get(Slice::Ctrl);
        self.gesehen.lock().expect("Sperre").push(json!({
            "view": {"pausedAt": c.get("pausedAt"), "neutralizing": c.get("_notHaltNeutralizing")},
            "slice": {"pausedAt": s.get("pausedAt"), "paused": s.get("discretionaryWritesPaused")},
        }));
    }
    fn status(&self) -> Vec<dvhub_core::ports::ActuatorStatus> {
        vec![dvhub_core::ports::ActuatorStatus { actuator: "sungrow-ems".into(), ..Default::default() }]
    }
}

/// Node setzt `pausedAt` (und das Rücknahme-Fenster) auf `state.ctrl`, bevor die Geräte
/// zurückgenommen werden – sonst hielte ein Aktuator einen zweiten Not-Halt für schon erledigt.
#[tokio::test]
async fn not_halt_zeigt_den_zeitpunkt_vor_den_ruecknahmen() {
    let l = lauf("not-halt-zeitpunkt", grund_cfg()).await;
    let a = Arc::new(AkkuBeobachter { ctx: l.kern.ctx.clone(), gesehen: Mutex::default() });
    l.kern.ctx.ports.battery.install(a.clone());
    let (_, r) = l.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    assert_eq!(r["pausedAt"], NOON);
    assert_eq!(
        *a.gesehen.lock().expect("Sperre"),
        vec![json!({"view": {"pausedAt": NOON, "neutralizing": true}, "slice": {"pausedAt": NOON, "paused": true}})]
    );
    assert_eq!(ctrl(&l)["_notHaltNeutralizing"], false, "Fenster danach wieder zu");
}

// ---------------------------------------------------------------------------------------------------------------
// Akku-Port Not-Halt-Ergebnis, „zurückgestellt“/„Freigabe steht aus“, `idle`
// ---------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct SungrowAttrappe {
    antwort: Mutex<dvhub_core::ports::ActuatorApply>,
    ruecknahme: Mutex<dvhub_core::ports::Revoke>,
    halt: Mutex<Vec<(String, Value)>>,
    rufe: Mutex<Vec<Value>>,
}

#[async_trait]
impl dvhub_core::ports::BatteryActuator for SungrowAttrappe {
    fn supports(&self, name: &str) -> bool {
        name == "sungrow-ems"
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        Some(7)
    }
    async fn apply_setpoint(
        &self,
        name: &str,
        _t: dvhub_core::ports::BatteryTarget,
        v: f64,
        s: &str,
        _o: dvhub_core::ports::ApplyOptions,
    ) -> dvhub_core::ports::ActuatorApply {
        self.rufe.lock().expect("Sperre").push(json!(["apply", name, v, s]));
        self.antwort.lock().expect("Sperre").clone()
    }
    async fn revoke(&self, name: &str, reason: &str, u: Option<u64>) -> dvhub_core::ports::Revoke {
        self.rufe.lock().expect("Sperre").push(json!(["revoke", name, reason, u]));
        self.ruecknahme.lock().expect("Sperre").clone()
    }
    async fn tick(&self) {}
    async fn release_all(&self, reason: &str) {
        self.rufe.lock().expect("Sperre").push(json!(["release_all", reason]));
    }
    fn status(&self) -> Vec<dvhub_core::ports::ActuatorStatus> {
        vec![dvhub_core::ports::ActuatorStatus { actuator: "sungrow-ems".into(), ..Default::default() }]
    }
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        self.halt.lock().expect("Sperre").clone()
    }
}

fn sungrow_cfg() -> Value {
    json!({
        "victron": {"transport": "modbus"},
        "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sungrow-ems"}},
        "schedule": {"rules": []},
        "dvControl": {"enabled": false}
    })
}

/// Sungrow mit freigegebenem Netzladen (Netzbezug als Sollwert erlaubt).
fn netzladen_cfg() -> Value {
    let mut c = sungrow_cfg();
    c["optimizer"] = json!({"allowGridCharge": true, "gridStorageOnly": true});
    c
}

/// Node `control-commands.js:236–244`: `devices.batteryEms`/`batteryActuators` sind die Ergebnisse der Aktuatoren,
/// `ok: false` wird je Schlüssel protokolliert; Reihenfolge der Geräte wie Node.
#[tokio::test]
async fn not_halt_nimmt_die_akku_ergebnisse() {
    let l = lauf("not-halt-akku", sungrow_cfg()).await;
    let a = Arc::new(SungrowAttrappe::default());
    *a.halt.lock().expect("Sperre") = vec![
        ("batteryEms".into(), json!({"ok": false, "error": "modbus timeout"})),
        ("batteryActuators".into(), json!({"ok": true, "released": ["deye-hp3"]})),
    ];
    l.kern.ctx.ports.battery.install(a.clone());
    let (_, r) = l.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    assert_eq!(r["devices"]["batteryEms"], json!({"ok": false, "error": "modbus timeout"}));
    assert_eq!(r["devices"]["batteryActuators"], json!({"ok": true, "released": ["deye-hp3"]}));
    let keys: Vec<&String> = r["devices"].as_object().expect("Objekt").keys().collect();
    assert_eq!(keys, ["wallbox", "heater", "devices", "eebus", "feedInLimit", "batteryEms", "batteryActuators"]);
    let f: Vec<Value> = events(&l.kern, "emergency_stop_neutralize_failed").into_iter().filter(|e| e["target"] == "batteryEms").collect();
    assert_eq!(f, vec![json!({"target": "batteryEms", "error": "modbus timeout"})]);
    assert!(a.rufe.lock().expect("Sperre").is_empty(), "nur emergency_stop, kein zweites release_all");
    // Ohne Aktuator: beide `null`.
    let l2 = lauf("not-halt-akku-leer", grund_cfg()).await;
    let (_, r) = l2.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    assert_eq!((r["devices"]["batteryEms"].clone(), r["devices"]["batteryActuators"].clone()), (Value::Null, Value::Null));
    let keys: Vec<&String> = r["devices"].as_object().expect("Objekt").keys().collect();
    assert_eq!(
        keys,
        ["wallbox", "heater", "devices", "eebus", "feedInLimit", "batteryEms", "batteryActuators"],
        "Schlüssel auch ohne Aktuator"
    );
}

/// Node `schedule-eval.js:2546–2554, 2655`: „Freigabe steht aus“ und „zurückgestellt“ unterdrücken wie ein reiner
/// Lesefehler das `control_write_error`; nur der Lesefehler setzt `readError: true`. Der Sollwert bleibt (`emsFailure`).
#[tokio::test]
async fn sungrow_zurueckgestellt_ohne_schreibfehler() {
    use dvhub_core::ports::ActuatorApply;
    let faelle = [
        ("pending", ActuatorApply { release_pending: true, error: Some("sungrow_release_pending".into()), ..Default::default() }, false),
        ("deferred", ActuatorApply { deferred: true, error: Some("sungrow_ems_entry_deferred".into()), ..Default::default() }, false),
        ("lesefehler", ActuatorApply { read_error: true, error: Some("sungrow_ems_read_error".into()), ..Default::default() }, true),
    ];
    for (name, antwort, lese) in faelle {
        let l = lauf(&format!("sungrow-{name}"), netzladen_cfg()).await;
        let a = Arc::new(SungrowAttrappe::default());
        *a.antwort.lock().expect("Sperre") = antwort.clone();
        *a.ruecknahme.lock().expect("Sperre") = dvhub_core::ports::Revoke::default();
        l.kern.ctx.ports.battery.install(a.clone());
        let r = {
            let mut st = l.kern.st.lock().await;
            l.kern.apply_control_target(&mut st, "gridSetpointW", 2000.0, "manual", &Default::default()).await
        };
        let mut soll = json!({"ok": false, "error": antwort.error, "emsFailure": true});
        if lese {
            soll["readError"] = json!(true);
        }
        assert_eq!(r, soll, "{name}");
        assert!(events(&l.kern, "control_write_error").is_empty(), "{name}: kein control_write_error");
        // Sollwert bleibt: keine Rücknahme beim Aktuator (emsFailure).
        assert!(!a.rufe.lock().expect("Sperre").iter().any(|c| c[0] == "revoke"), "{name}");
    }
    // Gegenprobe: echter Fehlschlag protokolliert.
    let l = lauf("sungrow-fehler", netzladen_cfg()).await;
    let a = Arc::new(SungrowAttrappe::default());
    *a.antwort.lock().expect("Sperre") = ActuatorApply { error: Some("sungrow_ems_failed".into()), ..Default::default() };
    l.kern.ctx.ports.battery.install(a);
    {
        let mut st = l.kern.st.lock().await;
        l.kern.apply_control_target(&mut st, "gridSetpointW", 2000.0, "manual", &Default::default()).await;
    }
    assert_eq!(events(&l.kern, "control_write_error").len(), 1);
}

/// Node `endInvalidPlanSetpoint` mit Sungrow-EMS (`schedule-eval.js:1871–1876`): Rücknahme beim Aktuator; bei
/// `revoked` oder `idle` ist der Plan-Sollwert beendet, sonst bleibt alles (der Aktuator führt die Rückgabe zu Ende).
#[tokio::test]
async fn plan_sollwert_ende_ueber_den_sungrow_aktuator() {
    for (name, rv, beendet) in [
        ("revoked", dvhub_core::ports::Revoke { revoked: true, idle: false }, true),
        ("idle", dvhub_core::ports::Revoke { revoked: false, idle: true }, true),
        ("offen", dvhub_core::ports::Revoke::default(), false),
    ] {
        let l = lauf(&format!("plan-ende-{name}"), sungrow_cfg()).await;
        let a = Arc::new(SungrowAttrappe::default());
        *a.ruecknahme.lock().expect("Sperre") = rv;
        l.kern.ctx.ports.battery.install(a.clone());
        {
            let mut st = l.kern.st.lock().await;
            st.schedule["active"]["gridSetpointW"] = json!({"value": -3000, "source": "eos_optimization", "eosGridCharge": true});
            st.schedule["lastWrite"]["gridSetpointW"] =
                json!({"value": -3000, "source": "eos_optimization", "eosGridCharge": true, "at": NOON});
        }
        l.kern.evaluate_schedule().await;
        let rufe = a.rufe.lock().expect("Sperre").clone();
        assert_eq!(rufe, vec![json!(["revoke", "sungrow-ems", "eos_grid_charge_revoked", 7])], "{name}: nur die Rücknahme, kein 0-W-Write");
        let st = l.kern.st.lock().await;
        let held = &st.schedule["active"]["gridSetpointW"];
        assert_eq!(st.schedule["lastWrite"].get("gridSetpointW").is_none_or(Value::is_null), beendet, "{name}");
        assert_eq!(held.get("eosGridCharge").is_none(), beendet, "{name}");
        drop(st);
        assert_eq!(events(&l.kern, "eos_setpoint_ended").len(), usize::from(beendet), "{name}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// P04-23/P04-27: der Kern ruft die echten `dvhub-grid`-Teile (`dvhub_grid::services`) im Takt auf – kein Haken-Ersatz.
// ---------------------------------------------------------------------------------------------------------------

/// Node schedule-eval 3163/3180: Boden-Übergabe der zweiten GX. Ein Einspeise-Sollwert am Entlade-Boden (SoC 4 % ≤ 5 %,
/// frisch) geht als `onFloorHold` an `dvhub-grid` (Sicherung von 2704 in `mgx_handoff_saved.json`, Phase „arming“); im nächsten
/// Takt schreibt `maintain(applyControlTarget)` über Kern und Tor die 0 mit Quelle `multi_gx_handoff`.
#[tokio::test]
async fn boden_uebergabe_ruft_der_kern_mit_dem_echten_netz() {
    let mut cfg = grund_cfg_mit_entladen();
    cfg["updateChannel"] = json!("dev"); // Mehr-GX ist nur im dev-Kanal frei
    cfg["victron"] = json!({"transport": "mqtt", "telemetryMaxAgeMs": 90000});
    cfg["optimizer"] = json!({"hardFloorSocPct": 5, "allowGridDischarge": true});
    cfg["multiGx"] = json!({"enabled": true, "host": "192.168.1.20", "minSocPct": 10, "exportHandoffAtFloor": true});
    let l = lauf("uebergabe-echt", cfg).await;
    let _netz = dvhub_grid::services(&l.kern.ctx);
    let mgx = l.kern.ctx.state.writer(Slice::MultiGx).expect("MehrGX");
    let setze = |t: i64| {
        l.victron.set(json!({"soc": 4, "maxDischargeW": -1, "fieldUpdatedAt": {"soc": t, "maxDischargeW": t}}));
        mgx.set(json!({"online": true, "socPct": 80, "minSocPct": 10, "updatedAt": t}));
    };
    setze(NOON);
    // Einspeise-Sollwert am Boden.
    let r = l
        .kern
        .handle_command("apply_control_target", &json!({"target": "gridSetpointW", "value": -3000, "source": "rule:eos", "origin": null}))
        .await
        .expect("Befehl bekannt");
    let saved = l.kern.ctx.paths.data_dir.join("mgx_handoff_saved.json");
    assert!(saved.exists(), "onFloorHold hat 2704 gesichert (Kern → P04): {r:?}");
    l.spur.take();
    l.clock.advance(5_000);
    setze(NOON + 6_000);
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert!(
        ops.iter().any(|o| o.0 == "maxDischargeW" && o.1 == 0.0 && o.2 == "multi_gx_handoff"),
        "maintain schreibt die 0 über den Kern: {ops:?}"
    );
}

/// Node schedule-eval 3180–3185: `eosThreshold.tick(rule)` je Takt mit dem echten Wächter; das Ergebnis steht in
/// `state.ctrl.eosThreshold`.
#[tokio::test]
async fn eos_schwelle_ruft_der_kern_mit_dem_echten_netz() {
    let mut cfg = grund_cfg();
    cfg["manufacturer"] = json!("victron");
    cfg["gridPositiveMeans"] = json!("grid_import");
    cfg["gridConnection"] = json!({"limitKw": 29});
    cfg["optimizer"] = json!({"enabled": true});
    let l = lauf("schwelle-echt", cfg).await;
    let _netz = dvhub_grid::services(&l.kern.ctx);
    // Plan-Regel des EOS (Quelle `forecast_optimizer`, steht nie in der Config): „Netz halten“ mit Schwelle 9 kW.
    l.kern.st.lock().await.schedule["rules"] = json!([{"id": "eos-1", "source": "forecast_optimizer", "optimizer": "eos",
        "closedLoopHold": true, "peakShavingThresholdW": 9000, "target": "gridSetpointW", "value": 0, "start": "00:00", "end": "23:59"}]);
    l.kern.ctx.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": NOON, "grid_total_w": 9000}));
    l.kern.evaluate_schedule().await;
    let info = l.kern.ctx.ports.ctrl_view.get().get("eosThreshold").expect("ctrl.eosThreshold gesetzt");
    assert_eq!((info["requested"].clone(), info["thresholdW"].clone()), (json!(true), json!(9000)), "{info}");
    assert_eq!(l.kern.ctx.ports.grid_hooks.get().battery_ceiling_w(), Some(9000.0), "beim Wächter angemeldet");
}

/// Gestrecktes PV-Laden speist nichts ein, solange die EEBUS-Erzeugungssperre (`ctrl.eebusProductionBlock`) gilt
/// (Befund 1800404b4 P1): der Sollwert bleibt beim Standardwert.
#[tokio::test]
async fn gestrecktes_laden_beachtet_die_eebus_erzeugungssperre() {
    let mut cfg = grund_cfg();
    cfg["optimizer"] = json!({"enabled": true});
    cfg["feedInCap"] = json!({"mode": "watts", "watts": 6000});
    cfg["schedule"]["rules"] = json!([{
        "id": "opt-1", "source": "forecast_optimizer", "optimizer": "eos", "target": "dcExportMode", "value": 1,
        "autoManaged": true, "start": "00:00", "end": "23:59", "planAt": NOON,
        "pvStretch": {"minChargeW": 0, "minSocPct": 40, "minPvW": 3000},
        "slotTs": NOON - 300_000, "slotEndTs": NOON + 600_000
    }]);
    let setpoints = |l: &Lauf| -> Vec<f64> {
        l.spur
            .ops
            .lock()
            .expect("Sperre")
            .drain(..)
            .filter(|o| o.point == "gridSetpointW")
            .filter_map(|o| match o.value {
                dvhub_record::write::EngValue::Number(x) => Some(x),
                _ => None,
            })
            .collect()
    };
    for (sperre, want) in [(false, -6000.0), (true, -50.0)] {
        let l = lauf(&format!("stretch-eebus-{sperre}"), cfg.clone()).await;
        l.kern.ctx.ports.prices.install(Arc::new(Preis(8.0)));
        let e = eebus_attrappe(&l, Value::Null);
        e.ctrl.lock().expect("Sperre").insert("eebusProductionBlock".into(), json!(sperre));
        let now = NOON;
        let f = ["soc", "pvAcW", "pvTotalW", "selfConsumptionW", "batteryPowerW"];
        l.victron.set(json!({"soc": 50, "pvAcW": 9000, "pvTotalW": 9000, "selfConsumptionW": 500, "batteryPowerW": 0,
            "fieldUpdatedAt": f.iter().map(|k| (k.to_string(), json!(now))).collect::<serde_json::Map<_, _>>()}));
        l.kern.evaluate_schedule().await;
        assert_eq!(setpoints(&l), vec![want], "Sperre {sperre}");
    }
}

struct WallboxDeckel;
impl dvhub_core::ports::GridHooks for WallboxDeckel {
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        Some(3200.0)
    }
}

/// Der §14a-Deckel der Wallbox liegt wie in Node auf `state.ctrl.p14aWallboxCapW`: Wallbox-Brücke und EEBUS lesen ihn
/// über die Lesesicht (Befund 38e0ff1bb P1).
#[tokio::test]
async fn p14a_wallbox_deckel_liegt_auf_ctrl() {
    let l = lauf("p14a-wallbox", grund_cfg()).await;
    l.kern.evaluate_schedule().await;
    assert_eq!(l.kern.ctx.ports.ctrl_view.get().get("p14aWallboxCapW"), None);
    l.kern.ctx.ports.grid_hooks.install(Arc::new(WallboxDeckel));
    l.kern.evaluate_schedule().await;
    assert_eq!(l.kern.ctx.ports.ctrl_view.get().get("p14aWallboxCapW"), Some(json!(3200.0)));
}

// ------------------------------------------------------------------------------------------------------------------
// Schreibrahmen des Direktvermarkters (`dv_frame`)
// ------------------------------------------------------------------------------------------------------------------

fn sperr_cfg() -> Value {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["feedExcessDcPv"] = json!({"enabled": true, "address": 2707});
    cfg["dvControl"] = json!({"enabled": true, "feedExcessDcPv": {"enabled": true, "address": 2707}});
    cfg
}

fn sperren() -> Value {
    json!({"steps": [{"cmd": "dv_forced_off", "reason": "fc16_addr3_0001"}]})
}

/// Der Kern antwortet nach der Übernahme, nicht erst nach dem Gerät (Node wartet `applyDvVictronControl` nicht ab).
#[tokio::test]
async fn dv_rahmen_antwortet_vor_dem_geraet() {
    let l = lauf("dv-rahmen", sperr_cfg()).await;
    let haengt = l.spur.geraet.lock().await;
    let r = tokio::time::timeout(std::time::Duration::from_secs(5), l.kern.dv_frame(&sperren(), || true))
        .await
        .expect("wartet nicht aufs Gerät");
    assert_eq!((r["ok"].clone(), r["forcedOff"].clone()), (json!(true), json!(true)));
    assert_eq!(ctrl(&l)["forcedOff"], true, "veröffentlicht");
    drop(haengt);
    for _ in 0..200 {
        if !l.spur.ops.lock().expect("Sperre").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let w = l.spur.take();
    assert!(w.iter().any(|o| o.0 == "feedExcessDcPv" && o.1 == 0.0 && o.2 == "dv_forced_off"), "Sperre ans Gerät: {w:?}");
}

/// Not-Halt oder abgelaufene Wartezeit erst unter der Kern-Sperre sichtbar: nichts wird übernommen.
#[tokio::test]
async fn dv_rahmen_wirkt_nicht_verspaetet() {
    let l = lauf("dv-rahmen-spaet", sperr_cfg()).await;
    assert_eq!(l.kern.dv_frame(&sperren(), || false).await["ok"], false);
    l.kern.st.lock().await.ctrl["discretionaryWritesPaused"] = json!(true);
    assert_eq!(l.kern.dv_frame(&sperren(), || true).await, json!({"ok": false, "error": "nothalt"}));
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_ne!(l.kern.st.lock().await.ctrl["forcedOff"], json!(true));
    assert!(events(&l.kern, "ctrl_off").is_empty() && l.spur.take().is_empty());
}

/// Über das Postfach: Der Server wartet nicht mehr (Zeitüberschreitung), der Kern kommt erst danach dran.
#[tokio::test]
async fn dv_rahmen_nach_zeitueberschreitung_verworfen() {
    let l = lauf("dv-rahmen-postfach", sperr_cfg()).await;
    let dienst = Arc::new(dvhub_kern::service::Scheduler::default());
    dvhub_core::Service::start(dienst.clone(), l.kern.ctx.clone()).await.expect("Start");
    let kern = dienst.kern().expect("Kern");
    let ruf = |ms| {
        let cmd = dvhub_core::bus::Command::new("dv_frame", sperren(), dvhub_core::bus::CommandOrigin::Internal("test"));
        l.kern.ctx.bus.call("scheduler", cmd, std::time::Duration::from_millis(ms))
    };
    let belegt = kern.st.lock().await;
    assert!(ruf(50).await.is_err());
    drop(belegt);
    let r = l.kern.ctx.bus.call(
        "scheduler",
        dvhub_core::bus::Command::new("dv_frame", json!({"steps": []}), dvhub_core::bus::CommandOrigin::Internal("test")),
        std::time::Duration::from_secs(5),
    );
    assert_eq!(r.await.expect("Antwort")["body"]["forcedOff"], false, "alter Befehl nicht übernommen");
    assert_eq!(ruf(5000).await.expect("Antwort")["body"]["forcedOff"], true);
    dvhub_core::Service::stop(&*dienst).await;
}

/// Abgelaufene Vorgabe: Die Lesesicht zeigt sofort 100 %, auch wenn der Kern noch nicht dran war.
#[tokio::test]
async fn dv_luox_lesesicht_kennt_die_frist() {
    let l = lauf("dv-luox-sicht", grund_cfg()).await;
    let sicht = || l.kern.ctrl_view().get("dvLuox").map(|v| v["setpointPct"].clone());
    assert_eq!(sicht(), None);
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706});
    let l2 = lauf("dv-luox-sicht-teil", cfg).await;
    l2.kern.set_hooks(Arc::new(Begrenzer::default()));
    for (l, pct, felder) in [(&l, 0, "offUntil"), (&l2, 40, "dvLimitUntil")] {
        let rahmen = json!({"steps": [{"cmd": "dv_watchdog_refresh"}, {"cmd": "dv_limit_pct", "pct": pct, "reason": "r", "refW": 20000}]});
        assert_eq!(l.kern.dv_frame(&rahmen, || true).await["ok"], true);
        let sicht = || l.kern.ctrl_view().get("dvLuox").expect("Vorgabe")["setpointPct"].clone();
        l.clock.advance(900_000);
        assert_eq!(sicht(), json!(pct), "{felder}: genau auf der Frist");
        l.clock.advance(1);
        assert_eq!(sicht(), json!(100), "{felder}");
        assert_eq!(ctrl(l)[felder], json!(NOON + 900_000), "Kern war noch nicht dran");
    }
}

struct EreignisSpur(std::sync::Mutex<Vec<dvhub_core::ports::ControlEvent>>);
impl dvhub_core::ports::TelemetrySink for EreignisSpur {
    fn push(&self, _samples: &[dvhub_types::telemetry::LiveSample]) {}
    fn push_event(&self, ev: dvhub_core::ports::ControlEvent) {
        self.0.lock().expect("spur").push(ev);
    }
}

/// V-DB P2: der Absender eines manuellen Schreibbefehls erreicht `manual_override` (und das Ereignisprotokoll).
#[tokio::test]
async fn absender_des_handbefehls_erreicht_manual_override() {
    let l = lauf("hand-absender", grund_cfg()).await;
    let spur = Arc::new(EreignisSpur(Default::default()));
    l.kern.ctx.ports.telemetry_sink.install(spur.clone());
    let payload = json!({"body": {"target": "gridSetpointW", "value": -500}, "actor": {"actor_ip": "192.0.2.7", "actor_ua": "Browser", "actor_session": "s1"}});
    let r = l.kern.handle_command("control_write", &payload).await.expect("Antwort");
    assert_eq!(r["status"], 200, "{r}");
    let evs = spur.0.lock().expect("spur");
    let mo = evs.iter().find(|e| e.event_type == "manual_override").expect("manual_override");
    let a = mo.actor.clone().expect("Absender");
    assert_eq!((a.ip.as_deref(), a.ua.as_deref(), a.session.as_deref()), (Some("192.0.2.7"), Some("Browser"), Some("s1")));
    let log = l
        .kern
        .ctx
        .events
        .recent(100)
        .into_iter()
        .find(|e| e.event == "control_write" && e.details.get("result").is_some())
        .expect("control_write");
    assert_eq!(log.actor.and_then(|a| a.ip).as_deref(), Some("192.0.2.7"));
}

/// Befund Akku-Host ohne Geräteprüfung (voll-1.1/03): Der Port, den der Akku-Host befragt, liefert dieselbe Sperre wie
/// der Regeltakt (Node `deviceWriteGate`): ohne erkanntes Gerät, bei anderem Endpunkt, bei nicht unterstütztem Gerät.
#[tokio::test]
async fn akku_host_sieht_die_geraetesperre_des_kerns() {
    let mut cfg = grund_cfg();
    cfg["victron"] = json!({"transport": "modbus", "host": "192.0.2.10", "port": 502, "unitId": 247});
    cfg["identify"] = json!({"requiredForWrites": true});
    let l = lauf("geraetesperre-port", cfg.clone()).await;
    let port = l.kern.ctx.ports.control_state.get();
    assert_eq!(port.device_gate(&cfg).as_deref(), Some("device_not_identified"));
    l.victron.set(json!({"device": {"endpointKey": "192.0.2.99:502:247", "supported": true}}));
    assert_eq!(port.device_gate(&cfg).as_deref(), Some("device_not_identified"));
    l.victron.set(json!({"device": {"endpointKey": "192.0.2.10:502:247", "supported": false}}));
    assert_eq!(port.device_gate(&cfg).as_deref(), Some("device_not_supported"));
    l.victron.set(json!({"device": {"endpointKey": "192.0.2.10:502:247", "supported": true}}));
    assert_eq!(port.device_gate(&cfg), None);
    cfg["writeSafety"] = json!({"ok": false, "reason": "manufacturer_profile_error"});
    assert_eq!(port.device_gate(&cfg).as_deref(), Some("config_unsafe_manufacturer_profile_error"));
}

/// Befund Fronius-SunSpec (voll-1.1/03, P0): Die vom Poller-Scan aufgelöste Adresse von `controlWrite.wMaxLimPct` muss
/// beim Regler ankommen (Node: derselbe `cfg`-Zeiger). Vorher: „sunspec address not resolved yet“ für immer.
#[tokio::test]
async fn sunspec_adresse_aus_dem_scan_erreicht_den_regler() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["wMaxLimPct"] = json!({"enabled": true, "fc": 6, "sunspec": {"model": 123, "offset": 5}});
    let l = lauf("sunspec-scan", cfg.clone()).await;
    let ziel = json!({"target": "wMaxLimPct", "value": 50, "source": "test", "origin": null});
    let r = l.kern.handle_command("apply_control_target", &ziel).await;
    assert!(format!("{r:?}").contains("sunspec address not resolved"), "{r:?}");
    // Poller meldet die aufgelöste Adresse zum Stand, aus dem er seinen Plan gebaut hat.
    let basis = l.kern.ctx.config.current();
    let mut aufgeloest = cfg["controlWrite"]["wMaxLimPct"].as_object().expect("Objekt").clone();
    aufgeloest.insert("address".into(), json!(40_232));
    let mut m = serde_json::Map::new();
    m.insert("wMaxLimPct".into(), Value::Object(aufgeloest));
    assert!(l.kern.ctx.config.publish_resolved_control_write(&basis, m));
    let r = l.kern.handle_command("apply_control_target", &ziel).await;
    assert!(!format!("{r:?}").contains("sunspec address not resolved"), "{r:?}");
    assert_eq!(l.spur.take().len(), 1, "der Wert erreicht das Tor");
}

/// `POST /api/schedule/config`: erst alles prüfen, dann übernehmen. Ein ungültiger Wert lehnt die ganze Eingabe ab (Node
/// übernahm die Werte davor schon in den Zeitplan und schrieb sie an den Wechselrichter).
#[tokio::test]
async fn ungueltige_standardwerte_uebernehmen_nichts() {
    let l = lauf("cfg-teilweise", grund_cfg()).await;
    let vorher = l.kern.st.lock().await.schedule["config"].clone();
    for body in [
        json!({"defaultGridSetpointW": -777, "defaultChargeCurrentA": "x"}),
        json!({"defaultGridSetpointW": -777, "defaultChargeCurrentA": 11, "defaultFeedExcessDcPv": 2}),
    ] {
        let (status, r) = l.kern.set_schedule_config(&body).await;
        assert_eq!(status, 400, "{r}");
        assert_eq!(l.kern.st.lock().await.schedule["config"], vorher, "{body}");
    }
    assert!(events(&l.kern, "schedule_config_updated").is_empty());
}

/// Begrenzer, dessen erster Auftrag erst nach dem Freigeben scheitert.
struct SpaeterFehler {
    tor: Arc<tokio::sync::Notify>,
}

impl dvhub_kern::regeltakt::ControlHooks for SpaeterFehler {
    fn has_dv_source_limit(&self) -> bool {
        true
    }
    fn dv_source_limit(&self, w: Option<f64>) -> Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>>> {
        let tor = self.tor.clone();
        Some(Box::pin(async move {
            if w.is_some() {
                tor.notified().await;
                return Err("spät gescheitert".to_owned());
            }
            Ok(())
        }))
    }
}

/// Ein späterer Fehler einer alten Teilvorgabe überschreibt nicht die neuere Freigabe (100 %): die Anlage bleibt frei.
#[tokio::test]
async fn spaeter_fehler_einer_alten_teilvorgabe_ueberschreibt_die_freigabe_nicht() {
    let mut cfg = grund_cfg();
    cfg["controlWrite"]["dvFeedInLimitW"] = json!({"enabled": true, "address": 2706});
    let l = lauf("luox-teil-spaet", cfg).await;
    let tor = Arc::new(tokio::sync::Notify::new());
    l.kern.set_hooks(Arc::new(SpaeterFehler { tor: tor.clone() }));
    let r = dv(&l, "dv_limit_pct", json!({"pct": 50, "reason": "r", "refW": 10000})).await;
    assert_eq!(r["mode"], "limit");
    // Neuere Vorgabe: freigeben.
    let r = dv(&l, "dv_limit_pct", json!({"pct": 100, "reason": "frei", "refW": 10000})).await;
    assert_eq!(r["mode"], "full");
    // Jetzt scheitert der alte Auftrag.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    tor.notify_waiters();
    for _ in 0..50 {
        if !events(&l.kern, "dv_feedin_limit_error").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert!(!events(&l.kern, "dv_feedin_limit_error").is_empty(), "alter Auftrag ist nie gescheitert");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let c = ctrl(&l);
    assert_eq!(c["forcedOff"], false, "alter Fehler hat die Freigabe überschrieben: {c}");
    assert!(events(&l.kern, "ctrl_off").is_empty());
}

/// Fällt der Preis während einer laufenden Abregelung weg, hebt DVhub den Schutz auf (ohne Preis kein Schutz,
/// Christin 29.11.2026), meldet aber „Preis unbekannt“ statt „Preis wieder positiv“ (16.12.2026).
#[tokio::test]
async fn negativpreis_freigabe_ohne_preis_meldet_preis_unbekannt() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({
        "enabled": true,
        "negativePriceProtection": {"enabled": true, "gridSetpointW": -40},
        "feedExcessDcPv": {"enabled": true, "address": 2707},
        "dontFeedExcessAcPv": {"enabled": true, "address": 2708}
    });
    let l = lauf("negativ-unbekannt", cfg).await;
    let spur = Arc::new(EreignisSpur(Default::default()));
    l.kern.ctx.ports.telemetry_sink.install(spur.clone());
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-1.5)));
    l.kern.evaluate_schedule().await;
    assert_eq!(events(&l.kern, "negative_price_protection_on").len(), 1);
    l.kern.ctx.ports.prices.install(Arc::new(dvhub_core::ports::NoPrices));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    let ops = l.spur.take();
    assert!(ops.iter().any(|o| o.0 == "feedExcessDcPv" && o.1 == 1.0), "Schutz wird ohne Preis aufgehoben: {ops:?}");
    let evs = spur.0.lock().expect("spur");
    let off = evs.iter().find(|e| e.event_type == "negative_price_protection_off").expect("Freigabe gemeldet");
    assert_eq!(off.reason.as_deref(), Some("price_unknown"));
    assert_eq!(off.value_num, None);
}

/// Bei bekanntem positivem Preis bleibt der Grund „price_positive“.
#[tokio::test]
async fn negativpreis_freigabe_mit_preis_meldet_preis_positiv() {
    let mut cfg = grund_cfg();
    cfg["dvControl"] = json!({
        "enabled": true,
        "negativePriceProtection": {"enabled": true, "gridSetpointW": -40},
        "feedExcessDcPv": {"enabled": true, "address": 2707}
    });
    let l = lauf("negativ-positiv", cfg).await;
    let spur = Arc::new(EreignisSpur(Default::default()));
    l.kern.ctx.ports.telemetry_sink.install(spur.clone());
    l.kern.ctx.ports.prices.install(Arc::new(Preis(-1.5)));
    l.kern.evaluate_schedule().await;
    l.kern.ctx.ports.prices.install(Arc::new(Preis(5.0)));
    l.clock.advance(15_000);
    l.kern.evaluate_schedule().await;
    let evs = spur.0.lock().expect("spur");
    let off = evs.iter().find(|e| e.event_type == "negative_price_protection_off").expect("Freigabe gemeldet");
    assert_eq!((off.reason.as_deref(), off.value_num), (Some("price_positive"), Some(5.0)));
}

/// T12-1: Ein geleerter Ladestrom-Standard (null) ist aufgehoben, kein Wert 0. Das Gerät behält die zuletzt geschriebene
/// Grenze – dafür kennt DVhub keine Rücknahme –, und die Antwort sagt das.
#[tokio::test]
async fn geleerter_ladestrom_bleibt_am_geraet_und_die_antwort_sagt_es() {
    // Beleg für „keine Rücknahme“: auch der Not-Halt nimmt diesen Punkt bei keinem Hersteller zurück.
    assert_eq!(dvhub_gate::policy::inverter_point("chargeCurrentA").neutral, dvhub_gate::NeutralPolicy::Never);
    let mut cfg = grund_cfg();
    cfg["schedule"]["defaultChargeCurrentA"] = json!(100);
    let l = lauf("ladestrom-leeren", cfg).await;
    l.kern.evaluate_schedule().await;
    assert!(l.spur.take().iter().any(|o| o.0 == "chargeCurrentA" && o.1 == 100.0));
    let (status, r) = l.kern.set_schedule_config(&json!({"defaultChargeCurrentA": null})).await;
    assert_eq!((status, &r["config"]["defaultChargeCurrentA"]), (200, &Value::Null), "{r}");
    let t = r["notice"].as_str().expect("Hinweis");
    assert!(
        t.starts_with("Die Grenze von 100 A bleibt im Wechselrichter. Soll der Akku schneller laden, trage hier einen höheren Wert ein."),
        "{t}"
    );
    for i in 1..5 {
        l.clock.advance(i * 60_000);
        l.kern.evaluate_schedule().await;
        let w: Vec<_> = l.spur.take().into_iter().filter(|o| o.0.contains("chargeCurrent")).collect();
        assert!(w.is_empty(), "{w:?}");
    }
    // Nie von DVhub geschrieben: kein Hinweis. Neuer Wert statt leer: auch keiner.
    let l = lauf("ladestrom-leeren-ohne", grund_cfg()).await;
    for body in [json!({"defaultChargeCurrentA": null}), json!({"defaultChargeCurrentA": 20})] {
        let r = l.kern.set_schedule_config(&body).await.1;
        assert!(!r["notice"].as_str().unwrap_or("").contains("bleibt im Wechselrichter"), "{r}");
    }
    for body in [json!({"defaultChargeCurrentA": ""}), json!({"defaultFeedExcessDcPv": null})] {
        assert_eq!(l.kern.set_schedule_config(&body).await.0, 400, "{body}");
    }
}

/// Der Netz-Standard lässt sich nicht leeren: nach einer Regel bliebe sonst ihr Sollwert am Gerät.
#[tokio::test]
async fn netzstandard_laesst_sich_nicht_leeren() {
    let l = lauf("netz-leeren", grund_cfg()).await;
    for body in [
        json!({"defaultGridSetpointW": null}),
        json!({"defaultGridSetpointW": " "}),
        json!({"defaultGridSetpointW": null, "defaultChargeCurrentA": 5}),
    ] {
        let (s, r) = l.kern.set_schedule_config(&body).await;
        assert_eq!((s, &r["error"]), (400, &json!("defaultGridSetpointW_required")), "{body}");
        assert!(r["detail"].as_str().is_some_and(|d| d.contains("0")), "{r}");
    }
    let sc = l.kern.ctx.state.get(Slice::Schedule)["config"].clone();
    assert_eq!((&sc["defaultGridSetpointW"], sc.get("defaultChargeCurrentA").is_none_or(Value::is_null)), (&json!(-50), true));
    assert_eq!(l.kern.set_schedule_config(&json!({"defaultGridSetpointW": 0})).await.0, 200);
}

/// Ein Netz-Standard, den die Freigaben nicht zulassen, beendet eine Regel mit 0 W statt gar nicht.
#[tokio::test]
async fn nicht_erlaubter_netz_standard_beendet_die_regel_mit_null_watt() {
    for (standard, wert, entladen) in [(50, -5000, true), (50, -150, false), (-1500, -150, false)] {
        let mut cfg = grund_cfg();
        cfg["schedule"]["defaultGridSetpointW"] = json!(standard);
        cfg["schedule"]["rules"] = json!([{"id": "hand", "target": "gridSetpointW", "value": wert, "start": "11:30", "end": "12:30"}]);
        cfg["optimizer"] = json!({"allowGridDischarge": entladen});
        let l = lauf(&format!("standard-verboten-{standard}-{wert}"), cfg).await;
        l.kern.evaluate_schedule().await;
        assert_eq!(netz(&l)[0].0, f64::from(wert));
        let mut danach = vec![];
        for min in [31, 32, 60] {
            l.clock.set(NOON + min * 60_000);
            l.clock.advance_mono(60_000);
            l.victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON + min * 60_000}}));
            l.kern.evaluate_schedule().await;
            danach.extend(netz(&l));
        }
        assert!(!danach.is_empty() && danach.iter().all(|w| w.0 == 0.0), "{standard}/{wert}: {danach:?}");
        assert_eq!(events(&l.kern, "grid_default_not_allowed").len(), 1, "eine Meldung, nicht jeden Takt");
    }
}

/// Sungrow deckt mit dem Netz-Standard auch ohne Netzladen die Hauslast. 0 W gilt nur, wenn die Last unbekannt ist.
#[tokio::test]
async fn sungrow_netz_standard_deckt_die_last_statt_null() {
    let frisch = json!({"soc": NOON, "selfConsumptionW": NOON, "pvTotalW": NOON});
    // Puffer gegen Netzladen: 300 W, auch wenn die Vorgabe fürs Halten (50 W) in der Konfiguration steht; eigene Werte gelten.
    for (last, abstand, soll) in [
        (json!(3000), None, 2000),
        (json!(1300), None, 1000),
        (json!(1300), Some(50), 1000),
        (json!(1300), Some(100), 1200),
        (Value::Null, None, 0),
    ] {
        let mut c = sungrow_cfg();
        if let Some(w) = abstand {
            c["optimizer"]["eosGridHoldMarginW"] = json!(w);
        }
        let l = lauf(&format!("sungrow-standard-{last}-{abstand:?}"), c).await;
        let a = Arc::new(SungrowAttrappe::default());
        *a.antwort.lock().expect("Sperre") = dvhub_core::ports::ActuatorApply { ok: true, ..Default::default() };
        l.kern.ctx.ports.battery.install(a.clone());
        l.victron.set(json!({"soc": 60, "selfConsumptionW": last, "pvTotalW": 0, "fieldUpdatedAt": frisch}));
        {
            let mut st = l.kern.st.lock().await;
            l.kern.apply_control_target(&mut st, "gridSetpointW", 2000.0, "default", &Default::default()).await;
        }
        let rufe = a.rufe.lock().expect("Sperre").clone();
        assert_eq!(rufe.iter().map(|r| r[2].as_f64().expect("Zahl")).collect::<Vec<_>>(), vec![f64::from(soll)], "Last {last}: {rufe:?}");
    }
}

fn netz(l: &Lauf) -> Vec<(f64, String)> {
    l.spur.take().into_iter().filter(|o| o.0 == "gridSetpointW").map(|o| (o.1, o.2)).collect()
}

/// Steht in einer alten oder von Hand geänderten config.json kein Netz-Standard, endet eine Regel oder Handvorgabe mit
/// genau einem Write auf 0 W.
#[tokio::test]
async fn ohne_netzstandard_bleibt_nach_regelende_kein_sollwert_stehen() {
    for (standard, wert) in [(Some(-50), 4000), (None, 4000), (None, -8000)] {
        let mut cfg = grund_cfg();
        cfg["schedule"]["defaultGridSetpointW"] = json!(standard);
        cfg["schedule"]["rules"] = json!([{"id": "hand", "target": "gridSetpointW", "value": wert, "start": "11:30", "end": "12:30"}]);
        cfg["optimizer"] = json!({"allowGridCharge": true, "allowGridDischarge": true, "gridChargeWithoutMispel": true});
        let l = lauf(&format!("ohne-standard-{standard:?}-{wert}"), cfg).await;
        l.kern.evaluate_schedule().await;
        assert_eq!(netz(&l)[0].0, f64::from(wert));
        let mut danach = vec![];
        for min in [31, 32, 60, 300] {
            l.clock.set(NOON + min * 60_000);
            l.clock.advance_mono(if min == 31 { 31 * 60_000 } else { 60_000 });
            l.victron.set(json!({"soc": 60, "fieldUpdatedAt": {"soc": NOON + min * 60_000}}));
            l.kern.evaluate_schedule().await;
            danach.extend(netz(&l));
        }
        match standard {
            Some(s) => assert!(danach.iter().all(|w| w.0 == f64::from(s)) && !danach.is_empty(), "{danach:?}"),
            None => assert_eq!(danach, vec![(0.0, "default_missing".to_string())]),
        }
    }
    // Handvorgabe läuft ab.
    let mut cfg = grund_cfg();
    cfg["schedule"]["defaultGridSetpointW"] = Value::Null;
    cfg["optimizer"] = json!({"allowGridDischarge": true});
    let l = lauf("ohne-standard-hand", cfg).await;
    let a = dvhub_core::Actor::default();
    assert_eq!(l.kern.apply_manual_control_write("gridSetpointW", -3000.0, false, false, "test", &a).await.0, 200);
    l.kern.evaluate_schedule().await;
    netz(&l);
    l.clock.advance(6 * 60_000);
    l.kern.evaluate_schedule().await;
    assert_eq!(netz(&l), vec![(0.0, "default_missing".to_string())]);
}

/// Die Rücknahme ohne Standard: bei einem Fehler begrenzt wiederholt, im Not-Halt gar nicht, ohne eigenen Write nie.
#[tokio::test]
async fn ruecknahme_ohne_netzstandard_begrenzt_und_nicht_im_not_halt() {
    let mut cfg = grund_cfg();
    cfg["schedule"]["defaultGridSetpointW"] = Value::Null;
    cfg["optimizer"] = json!({"allowGridDischarge": true});
    let l = lauf("ohne-standard-nie", cfg.clone()).await;
    l.kern.evaluate_schedule().await;
    assert!(netz(&l).is_empty(), "ohne eigenen Write nichts senden");

    let a = dvhub_core::Actor::default();
    let l = lauf("ohne-standard-fehler", cfg.clone()).await;
    l.kern.apply_manual_control_write("gridSetpointW", -3000.0, false, false, "test", &a).await;
    netz(&l);
    l.clock.advance(6 * 60_000);
    *l.spur.fail.lock().expect("Sperre") = Some("timeout".into());
    for _ in 0..6 {
        l.kern.evaluate_schedule().await;
        l.clock.advance(5_000);
    }
    assert_eq!(netz(&l).len(), 3, "drei Versuche, dann Pause");
    *l.spur.fail.lock().expect("Sperre") = None;
    l.clock.advance(61_000);
    l.kern.evaluate_schedule().await;
    l.kern.evaluate_schedule().await;
    assert_eq!(netz(&l).len(), 1);

    let l = lauf("ohne-standard-halt", cfg).await;
    l.kern.apply_manual_control_write("gridSetpointW", -3000.0, false, false, "test", &a).await;
    l.kern.set_emergency_stop(true, &dvhub_kern::emergency_stop::Actor::default()).await;
    netz(&l);
    l.clock.advance(6 * 60_000);
    l.kern.evaluate_schedule().await;
    assert!(netz(&l).is_empty(), "Not-Halt: keine Writes");
}

/// Sungrow-EMS: statt 0 W die Rückgabe über den Aktuator, einmal.
#[tokio::test]
async fn ruecknahme_ohne_netzstandard_sungrow_gibt_zurueck() {
    let mut cfg = sungrow_cfg();
    cfg["optimizer"] = json!({"allowGridDischarge": true});
    let l = lauf("ohne-standard-sungrow", cfg).await;
    let akku = Arc::new(SungrowAttrappe::default());
    *akku.antwort.lock().expect("Sperre") = dvhub_core::ports::ActuatorApply { ok: true, ..Default::default() };
    *akku.ruecknahme.lock().expect("Sperre") = dvhub_core::ports::Revoke { revoked: true, idle: false };
    l.kern.ctx.ports.battery.install(akku.clone());
    let (s, r) = l.kern.apply_manual_control_write("gridSetpointW", -3000.0, false, false, "test", &dvhub_core::Actor::default()).await;
    assert_eq!(s, 200, "{r}");
    akku.rufe.lock().expect("Sperre").clear();
    l.clock.advance(6 * 60_000);
    l.kern.evaluate_schedule().await;
    l.kern.evaluate_schedule().await;
    assert_eq!(*akku.rufe.lock().expect("Sperre"), vec![json!(["revoke", "sungrow-ems", "default_missing", 7])]);
}

/// QUER-20: Lässt sich eine Datei nicht schreiben, gilt die Änderung nur bis zum Neustart – und die Antwort sagt es,
/// auch beim zweiten Mal.
#[tokio::test]
async fn nicht_gespeicherte_regeln_und_standards_melden_es() {
    let l = lauf("quer20", grund_cfg()).await;
    // Über das Postfach wie im Betrieb: Erst dort wartet die Antwort auf die Platte.
    let dienst = Arc::new(dvhub_kern::service::Scheduler::default());
    dvhub_core::Service::start(dienst.clone(), l.kern.ctx.clone()).await.expect("Start");
    let kern = dienst.kern().expect("Kern");
    let ruf = async |name: &str, body: Value| {
        let cmd = dvhub_core::bus::Command::new(name, json!({"body": body}), dvhub_core::bus::CommandOrigin::Internal("test"));
        l.kern.ctx.bus.call("scheduler", cmd, std::time::Duration::from_secs(30)).await.expect("Antwort")["body"].clone()
    };
    let regel = |id: &str| json!({"id": id, "target": "gridSetpointW", "value": 5, "start": "10:00", "end": "11:00"});
    let r = ruf("rules_set", json!({"rules": [regel("a")]})).await;
    assert!(r.get("persisted").is_none(), "{r}");
    liegt(&l.dir.join("schedule-rules.json"));
    let sperre = l.dir.join("schedule-rules.json.tmp");
    std::fs::create_dir_all(&sperre).expect("Sperre");
    let unsicher = |r: &Value| {
        assert_eq!((&r["ok"], &r["persisted"]), (&json!(true), &json!(false)), "{r}");
        assert!(r["notice"].as_str().is_some_and(|t| t.contains("bis zum Neustart")), "{r}");
    };
    unsicher(&ruf("rules_set", json!({"rules": [regel("b")]})).await);
    unsicher(&ruf("rules_set", json!({"rules": [regel("b")]})).await);
    unsicher(&ruf("rules_toggle", json!({"ids": ["b"], "enabled": false})).await);
    let port = kern.ctx.ports.schedule_rules.get();
    let r = port.replace_manual_rules(&[regel("c")]).await.expect("Dienst");
    assert_eq!((r.count, r.persisted), (1, false));
    std::fs::remove_dir(&sperre).expect("frei");
    // Ein noch ausstehender Stand wird alle 5 s wiederholt.
    let datei = l.dir.join("schedule-rules.json");
    let t = std::time::Instant::now();
    while dvhub_core::durable::outcome(&datei, std::time::Duration::from_secs(60)).is_err() && t.elapsed().as_secs() < 60 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let r = port.replace_manual_rules(&[regel("c")]).await.expect("Dienst");
    assert_eq!((r.count, r.persisted), (1, true));
    let r = ruf("rules_toggle", json!({"ids": ["c"], "enabled": false})).await;
    assert!(r.get("persisted").is_none(), "{r}");

    struct Kaputt;
    #[async_trait]
    impl dvhub_core::ports::ConfigWriter for Kaputt {
        async fn save_and_apply(&self, _c: &Ctx, _n: Value) -> Result<Value, String> {
            Err("voll".into())
        }
    }
    l.kern.ctx.ports.config_writer.install(Arc::new(Kaputt));
    unsicher(&kern.set_schedule_config(&json!({"defaultGridSetpointW": -70})).await.1);
    dvhub_core::Service::stop(&*dienst).await;
}

/// `chargeReserveW` (Lade-Vorrang) einer Handregel mit `dcExportMode` übersteht Speichern und Import.
#[tokio::test]
async fn lade_vorrang_einer_handregel_bleibt_gespeichert() {
    let l = lauf("lade-vorrang", grund_cfg()).await;
    let r = json!({"id": "dc", "target": "dcExportMode", "value": 1, "start": "11:00", "end": "13:00", "chargeReserveW": 2500});
    l.kern.set_schedule_rules(&json!({"rules": [r]})).await;
    let datei = || -> Value { abgelegt(&l.dir, "schedule-rules.json") };
    assert!(datei().to_string().contains("\"chargeReserveW\":2500"), "{}", datei());
    let port = l.kern.ctx.ports.schedule_rules.get();
    let export = port.manual_rules().await.expect("Regeln");
    assert_eq!(export[0]["chargeReserveW"], 2500);
    port.replace_manual_rules(&export).await;
    assert!(datei().to_string().contains("\"chargeReserveW\":2500"), "{}", datei());
}

/// Hand-Regel −8000 W bis 12:30, kein Netz-Standard.
fn regel_ohne_netzstandard() -> Value {
    let mut cfg = grund_cfg();
    cfg["schedule"]["defaultGridSetpointW"] = Value::Null;
    cfg["optimizer"] = json!({"enabled": true, "allowGridCharge": true, "allowGridDischarge": true, "gridChargeWithoutMispel": true});
    cfg["schedule"]["rules"] = json!([{"id": "a", "target": "gridSetpointW", "value": -8000, "start": "11:30", "end": "12:30"}]);
    cfg
}

/// Takte zu den Minuten nach 12:00; alle Netz-Sollwerte, die dabei geschrieben wurden.
async fn netz_zu(l: &Lauf, minuten: &[i64]) -> Vec<f64> {
    let mut w = vec![];
    for m in minuten {
        l.clock.set(NOON + m * 60_000);
        l.clock.advance_mono(60_000);
        l.victron.set(json!({"soc": 60.0, "fieldUpdatedAt": {"soc": NOON + m * 60_000}}));
        l.kern.evaluate_schedule().await;
        w.extend(netz(l).into_iter().map(|o| o.0));
    }
    w
}

/// Gegenprüfung R2: Neustart, während die Regel noch läuft – danach endet sie mit einmal 0 W.
#[tokio::test]
async fn gegen2_neustart_in_der_regel_ohne_netzstandard() {
    let l = lauf("g2-neustart-in-der-regel", regel_ohne_netzstandard()).await;
    assert_eq!(netz_zu(&l, &[0]).await, [-8000.0]);
    let dir = l.dir.clone();
    drop(l);
    let l = lauf_in(dir, regel_ohne_netzstandard()).await;
    assert_eq!(netz_zu(&l, &[5]).await, [-8000.0]);
    assert_eq!(netz_zu(&l, &[31, 32, 60]).await, [0.0]);
}

/// Gegenprüfung R2: Die Regel endet, während DVhub steht.
#[tokio::test]
async fn gegen2_regel_endet_im_neustart_ohne_netzstandard() {
    let l = neustart_mit_sollwert("g2-endet-im-neustart", regel_ohne_netzstandard()).await;
    assert_eq!(netz_zu(&l, &[31, 32, 60]).await, [0.0]);
    // Erledigt: ein weiterer Neustart weiß nichts mehr davon.
    warte_auf_datei(&l.dir, false).await;
    let l = lauf_in(l.dir.clone(), regel_ohne_netzstandard()).await;
    assert_eq!(netz_zu(&l, &[90, 91]).await, [0.0; 0]);
}

/// Ohne Netz-Standard steht der eigene Sollwert auf der Platte, aber höchstens einmal je Minute (Speicherkarte): die erste Änderung und
/// das Ende sofort, dazwischen der jüngste Stand nach der Pause, auch ohne neuen Sollwert (der Takt ruft `persist_own_setpoint`).
#[tokio::test]
async fn eigener_sollwert_hoechstens_jede_minute_auf_die_platte() {
    let mut cfg = regel_ohne_netzstandard();
    cfg["schedule"]["rules"] = json!([]);
    let l = lauf("sollwert-bremse", cfg).await;
    let gemerkt = async || {
        // Erst lesen, wenn alles Vorgemerkte liegt: auch ein nicht erwarteter Schreibvorgang wäre dann da.
        l.kern.flush_control_state().await;
        let t = std::fs::read_to_string(l.dir.join("control_state.json")).unwrap_or_else(|_| "{}".into());
        let v: Value = serde_json::from_str(&t).expect("JSON");
        v["releaseOpen"][0]["values"].as_array().and_then(|a| a.last()).cloned().unwrap_or(Value::Null)
    };
    let setze = async |w: f64| {
        l.clock.advance(5000);
        let mut st = l.kern.st.lock().await;
        let r = l.kern.apply_control_target(&mut st, "gridSetpointW", w, "manual", &Default::default()).await;
        assert_eq!(r["ok"], true, "{r}");
    };
    setze(1000.0).await;
    assert_eq!(gemerkt().await, 1000.0, "die erste sofort");
    for i in 1..=5 {
        setze(1000.0 + f64::from(i) * 500.0).await;
        assert_eq!(gemerkt().await, 1000.0, "gebremst");
    }
    l.clock.advance(60_000);
    l.kern.persist_own_setpoint(&*l.kern.st.lock().await);
    assert_eq!(gemerkt().await, 3500.0, "der jüngste nachgeholt");
    setze(4000.0).await;
    setze(0.0).await;
    assert_eq!(gemerkt().await, Value::Null, "das Ende sofort");
}

/// Wartet, bis zu dieser Datei nichts mehr aussteht. Nicht `durable::settle`: das wartet auch auf absichtlich gesperrte Dateien der
/// anderen Tests.
fn liegt(datei: &std::path::Path) {
    dvhub_core::durable::outcome(datei, std::time::Duration::from_secs(60)).expect("gespeichert");
}

/// Datei lesen, nachdem ihr ausstehender Stand geschrieben ist (geschrieben wird in einem eigenen Faden).
fn abgelegt(dir: &std::path::Path, datei: &str) -> Value {
    liegt(&dir.join(datei));
    serde_json::from_str(&std::fs::read_to_string(dir.join(datei)).expect("Datei")).expect("JSON")
}

/// Merkstand auf der Platte (`da`: mit bzw. ohne eigenen Netz-Sollwert); geschrieben wird in einem eigenen Faden.
async fn warte_auf_datei(dir: &std::path::Path, da: bool) {
    for _ in 0..500 {
        let t = std::fs::read_to_string(dir.join("control_state.json")).unwrap_or_default();
        if t.contains("gridSetpointW") == da {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("control_state.json: eigener Netz-Sollwert gemerkt = {da} erwartet");
}

/// Die Regel gibt −8000 W vor, dann startet DVhub neu.
async fn neustart_mit_sollwert(name: &str, cfg: Value) -> Lauf {
    let l = lauf(name, cfg.clone()).await;
    assert_eq!(netz_zu(&l, &[0]).await, [-8000.0]);
    warte_auf_datei(&l.dir, true).await;
    lauf_in(l.dir.clone(), cfg).await
}

/// Register 2716 liefert einen festen Wert.
struct Steht(i32);
#[async_trait]
impl dvhub_core::ports::RegisterRead for Steht {
    async fn read(&self, _r: dvhub_core::ports::RegisterReadRequest) -> dvhub_core::ports::PortResult<Vec<u16>> {
        Ok(vec![(self.0 >> 16) as u16, self.0 as u16])
    }
}

/// Nach dem Neustart steht am Gerät etwas anderes: von Hand gesetzt bzw. schon 0. DVhub schreibt nicht. Der eigene Wert wird zu 0.
#[tokio::test]
async fn regelende_nach_neustart_nimmt_nur_den_eigenen_wert_zurueck() {
    for (steht, soll) in [(-3000, vec![]), (0, vec![]), (-8000, vec![0.0])] {
        let mut cfg = regel_ohne_netzstandard();
        cfg["controlWrite"]["gridSetpointW"]["writeType"] = json!("int32");
        cfg["controlWrite"]["gridSetpointW"]["fc"] = json!(16);
        cfg["controlWrite"]["gridSetpointW"]["signed"] = json!(true);
        let l = neustart_mit_sollwert(&format!("g2-steht{steht}"), cfg).await;
        l.kern.ctx.ports.register_read.install(Arc::new(Steht(steht)));
        assert_eq!(netz_zu(&l, &[31, 32, 60]).await, soll, "am Gerät {steht} W");
        warte_auf_datei(&l.dir, false).await;
    }
}

/// Mit Netz-Standard landet kein Sollwert in der Datei: der Standard löst ihn nach jedem Neustart ab.
#[tokio::test]
async fn mit_netzstandard_wird_kein_sollwert_gespeichert() {
    let mut cfg = regel_ohne_netzstandard();
    cfg["schedule"]["defaultGridSetpointW"] = json!(-50);
    let l = lauf("g2-mit-standard-datei", cfg).await;
    assert_eq!(netz_zu(&l, &[0]).await, [-8000.0]);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    warte_auf_datei(&l.dir, false).await;
}

/// Gegenprüfung R2: Not-Halt über das Regelende. Ob die 0 W im Halt oder nach „Fortsetzen“ kommen, ist hier offen: genau
/// einmal, und danach steht kein alter Sollwert mehr.
async fn not_halt_ueber_das_regelende(name: &str, cfg: Value) -> Vec<f64> {
    let l = lauf(name, cfg).await;
    assert_eq!(netz_zu(&l, &[0]).await, [-8000.0]);
    let a = dvhub_kern::emergency_stop::Actor::default();
    l.kern.set_emergency_stop(true, &a).await;
    let mut w = netz_zu(&l, &[31]).await;
    l.kern.set_emergency_stop(false, &a).await;
    w.extend(netz_zu(&l, &[32, 33, 60, 600]).await);
    w
}

#[tokio::test]
async fn gegen2_not_halt_ueber_das_regelende_ohne_netzstandard() {
    assert_eq!(not_halt_ueber_das_regelende("g2-halt-ohne", regel_ohne_netzstandard()).await, [0.0]);
}

/// Gegenprobe mit Netz-Standard: nach „Fortsetzen“ gilt der Standard.
#[tokio::test]
async fn gegen2_not_halt_ueber_das_regelende_mit_netzstandard() {
    let mut cfg = regel_ohne_netzstandard();
    cfg["schedule"]["defaultGridSetpointW"] = json!(-50);
    assert_eq!(not_halt_ueber_das_regelende("g2-halt-mit", cfg).await.last(), Some(&-50.0));
}

/// Langsame Aktoren (SMA, `deferred`) nehmen den Sollwert nur an (`pending`): Der Kern führt ihn als angenommen, nicht
/// als geschrieben (`pending: true` in Antwort und `lastWrite`, Codex 553a91ed).
#[tokio::test]
async fn aktor_nimmt_nur_an_und_der_kern_sagt_das() {
    use dvhub_core::ports::ActuatorApply;
    let l = lauf("aktor-vorgemerkt", netzladen_cfg()).await;
    let a = Arc::new(SungrowAttrappe::default());
    *a.antwort.lock().expect("Sperre") = ActuatorApply { ok: true, pending: true, ..Default::default() };
    l.kern.ctx.ports.battery.install(a.clone());
    let mut st = l.kern.st.lock().await;
    let r = l.kern.apply_control_target(&mut st, "gridSetpointW", 2000.0, "manual", &Default::default()).await;
    assert_eq!((r["ok"].clone(), r["pending"].clone()), (json!(true), json!(true)), "{r}");
    assert_eq!(st.schedule["lastWrite"]["gridSetpointW"]["pending"], true, "{}", st.schedule["lastWrite"]);
    // Gegenprobe: ein bestätigter Write trägt kein `pending`.
    *a.antwort.lock().expect("Sperre") = ActuatorApply { ok: true, ..Default::default() };
    let r = l.kern.apply_control_target(&mut st, "gridSetpointW", 2500.0, "manual", &Default::default()).await;
    assert!(r.get("pending").is_none(), "{r}");
}

/// Dauer-Vorgabe von Hand: am Boden (10 %) und bei unbekanntem SoC kein Entladen ins Netz.
#[tokio::test]
async fn dauervorgabe_haelt_den_boden() {
    for (name, v) in [("am", json!({"soc": 9, "fieldUpdatedAt": {"soc": NOON + 400_000}})), ("unbekannt", json!({}))] {
        let l = lauf(&format!("dauer-boden-{name}"), grund_cfg()).await;
        let (c, r) = l.kern.apply_manual_control_write("gridSetpointW", -500.0, true, false, "api_manual_write", &Default::default()).await;
        assert_eq!(c, 200, "{r}");
        l.spur.take();
        l.clock.advance(400_000);
        l.victron.set(v);
        l.kern.evaluate_schedule().await;
        let w = l.spur.take();
        assert_eq!(w.last().map(|x| (x.1, x.2.as_str())), Some((0.0, "manual_override_soc_floor")), "{name}: {w:?}");
    }
}

/// Auffrischungen ohne Wertwechsel: höchstens eine Zeile je 15 min; der erste Write und jede Änderung bleiben einzeln, die
/// Anzahl geht nicht verloren.
#[tokio::test]
async fn auffrischungen_stehen_gebuendelt_im_schreibprotokoll() {
    let l = lauf("buendel", grund_cfg()).await;
    let spur = Arc::new(EreignisSpur(Default::default()));
    l.kern.ctx.ports.telemetry_sink.install(spur.clone());
    let mut writes = 0;
    for _ in 0..=240 {
        l.kern.evaluate_schedule().await;
        writes += l.spur.take().len();
        l.clock.advance(30_000);
    }
    let evs = spur.0.lock().expect("spur");
    let zeilen: Vec<_> = evs.iter().filter(|e| e.event_type == "control_write" && e.target.as_deref() == Some("gridSetpointW")).collect();
    assert!(writes > 200, "{writes}");
    assert!(zeilen.len() <= 14, "{} Zeilen für {writes} Writes", zeilen.len());
    assert_eq!(zeilen.first().expect("erste").value_num, Some(-50.0));
    assert!(zeilen.first().expect("erste").meta.get("count").is_none());
    // Die Auffrischungen des ersten Werts stehen vor der Änderung, die Änderung steht einzeln.
    let i = zeilen.iter().position(|e| e.value_num == Some(0.0)).expect("Änderung");
    assert!(zeilen[i].meta.get("count").is_none(), "{}", zeilen[i].meta);
    assert!(i == 2 && zeilen[1].meta.get("count").is_some());
    let summe: usize = zeilen.iter().map(|e| e.meta.get("count").and_then(Value::as_u64).unwrap_or(1) as usize).sum();
    // Noch offen ist höchstens der laufende Zeitraum.
    assert!(summe <= writes && writes - summe <= 30, "{summe} von {writes}");
}

/// Beim Beenden wird die offene Sammelzeile abgelegt; jede Sammelzeile trägt den Zeitpunkt des letzten Befehls.
#[tokio::test]
async fn offene_sammelzeile_geht_beim_beenden_nicht_verloren() {
    let l = lauf("buendel-ende", grund_cfg()).await;
    let spur = Arc::new(EreignisSpur(Default::default()));
    l.kern.ctx.ports.telemetry_sink.install(spur.clone());
    let (mut writes, mut letzter) = (0, NOON);
    for i in 0..5 {
        l.kern.evaluate_schedule().await;
        let n = l.spur.take().len();
        writes += n;
        if n > 0 {
            letzter = NOON + i * 30_000;
        }
        l.clock.advance(30_000);
    }
    l.clock.advance(300_000);
    for _ in 0..2 {
        l.kern.flush_keepalive_rows().await;
    }
    let evs = spur.0.lock().expect("spur");
    let zeilen: Vec<_> = evs.iter().filter(|e| e.event_type == "control_write" && e.target.as_deref() == Some("gridSetpointW")).collect();
    let summe: u64 = zeilen.iter().map(|e| e.meta.get("count").and_then(Value::as_u64).unwrap_or(1)).sum();
    assert_eq!(summe, writes as u64, "nichts verloren, nichts doppelt");
    assert_eq!(zeilen.last().expect("Sammelzeile").ts_ms, letzter);
}
