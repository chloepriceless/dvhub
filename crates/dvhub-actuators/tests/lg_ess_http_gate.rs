//! LG-ESS-Schreibweg durchs **echte** Tor: `CtxEnv::lgess_write` (Richtlinie, Freigabe, `submit_raw`, Sendeaufruf) mit dem
//! echten HTTPS-Client gegen das simulierte Gerät (127.0.0.1). Belegt, was das Prüf-Tor in `lg_ess_http.rs` nur nachstellt:
//! Lese-Modus sperrt, Not-Halt sperrt alles außer der einen zugelassenen Rücknahme, das Ereignis nennt `http` und den
//! PUT, aber nie das Passwort; das Zertifikat wird beim ersten Kontakt im Datenordner gemerkt.
#![allow(clippy::unwrap_used)]

use dvhub_actuators::host::{CtxEnv, HostEnv, LGESS_PIN_FILE};
use dvhub_core::{Ctx, GateHandle, Paths, ReadOnlyGate};
use dvhub_gate::{EventOut, Gate, ReadBack, Settings, Sink, SinkError, TargetClass, WireOp};
use dvhub_io::lgess::sim::{self, SimState};
use dvhub_record::write::{Impl, Loop, Mode, WriteEvent};
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const PW: &str = "example-lg-pw-0a1b";

struct Rec(Arc<Mutex<Vec<Value>>>);
impl EventOut for Rec {
    fn emit(&self, e: &WriteEvent) {
        self.0.lock().unwrap().push(serde_json::to_value(e).unwrap());
    }
}
struct KeineSenke;
impl Sink for KeineSenke {
    async fn write(&self, _: &WireOp) -> Result<(), SinkError> {
        Err(SinkError::NotSent("nicht benutzt".into()))
    }
    async fn read_back(&self, _: &str, _: &str) -> ReadBack {
        ReadBack::Unsupported
    }
}

fn op(st: (bool, u8, bool), action: &str, kind: &str, seq: u64, port: u16) -> Value {
    json!({
        "x-lgessDevice": {"endpoint": format!("127.0.0.1:{port}"), "cert": sim::cert_fingerprint(0)},
        "x-lgessRestore": kind == "neutralize",
        "device": "battery-lg-ess-home-http", "point": "lgEssBattSettings", "value": st.1, "source": "lg-ess-home-http", "kind": kind,
        "action": action, "lease": null, "constraints": {"set": {}, "caps": {}, "enforcedBy": []}, "validUntilMs": null,
        "tick": {"loop": "eval", "seq": seq}, "step": 0,
        "x-devicePolicies": {"lgEssBattSettings": {}}, "x-release": "open",
    })
}

struct Aufbau {
    env: CtxEnv,
    gate: GateHandle,
    events: Arc<Mutex<Vec<Value>>>,
    sim: sim::Sim,
    dir: std::path::PathBuf,
    config: dvhub_core::ConfigHandle,
}

impl Aufbau {
    fn env_config(&self) -> Arc<dvhub_config::LoadedConfig> {
        self.config.current()
    }
    fn env_publish(&self, lc: dvhub_config::LoadedConfig) {
        self.config.publish(lc);
    }
}

async fn aufbau(name: &str, read_only: bool) -> Aufbau {
    let sim = sim::start(SimState::default()).await.unwrap();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = json!({
        "manufacturer": "lg-ess-home-http", "victron": {"host": "127.0.0.1", "port": 6502, "unitId": 255},
        "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "httpsPort": sim.addr.port(), "password": PW},
        "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "lg-ess-home-http"}},
    });
    let dir = std::env::temp_dir().join(format!("dvhub-lgess-gate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(0)), Paths::for_tests(dir.clone()));
    let events = Arc::new(Mutex::new(Vec::new()));
    let gate: GateHandle = if read_only {
        Arc::new(ReadOnlyGate::new("test"))
    } else {
        let settings = Settings {
            implementation: Impl::Rust,
            mode: Mode::Live,
            read_only: false,
            released: [TargetClass::BatteryGrid].into_iter().collect(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        };
        Arc::new(Gate::new(KeineSenke, FakeClock::new(1), Arc::new(Rec(events.clone())), settings, Default::default()))
    };
    ctx.gate = gate.clone();
    let config = ctx.config.clone();
    Aufbau { env: CtxEnv::new(ctx), gate, events, sim, dir, config }
}

fn sim_st(a: &Aufbau) -> (bool, u8, bool) {
    let s = a.sim.lock();
    (s.backup_mode, s.backup_soc, s.auto_charge)
}

#[tokio::test]
async fn schreibt_durchs_tor_mit_ereignis_ohne_passwort_und_merkt_das_zertifikat() {
    let a = aufbau("ok", false).await;
    let r = a.env.lgess_write(op((true, 95, true), "command", "write", 1, a.sim.addr.port()), (true, 95, true), false).await.unwrap();
    assert_eq!(r["outcome"], "ok", "{r}");
    assert_eq!(sim_st(&a), (true, 95, true));
    let r = a.env.lgess_write(op((true, 100, false), "command", "write", 2, a.sim.addr.port()), (true, 100, false), false).await.unwrap();
    assert_eq!(r["outcome"], "ok", "{r}");
    assert_eq!(sim_st(&a), (true, 100, false));
    let ev = a.events.lock().unwrap().clone();
    let text = Value::Array(ev).to_string();
    assert!(text.contains("\"http\""), "Ziel-Art http im Ereignis: {text}");
    assert!(text.contains("PUT /v1/user/setting/batt backupmode=on backup_soc=95 autocharge=1"), "{text}");
    assert!(!text.contains(PW), "Passwort im Ereignis: {text}");
    // Lesen über denselben Weg (Positivliste der Config).
    let b = a.env.lgess_read("batt").await.unwrap();
    let dev = json!({"endpoint": format!("127.0.0.1:{}", a.sim.addr.port()), "cert": sim::cert_fingerprint(0)});
    assert_eq!(b, json!({"backupMode": true, "backupSoc": 100, "autoCharge": false, "device": dev}), "Gerät mit Fingerabdruck");
    let si = a.env.lgess_read("system").await.unwrap();
    assert_eq!(si["firmwarePatch"], 7437, "{si}");
    let pins = std::fs::read_to_string(a.dir.join(LGESS_PIN_FILE)).unwrap();
    assert!(pins.contains(&sim::cert_fingerprint(0)), "Zertifikat gemerkt: {pins}");
    assert!(!pins.contains(PW));
}

#[tokio::test]
async fn lese_modus_sendet_nichts() {
    let a = aufbau("ro", true).await;
    let r = a.env.lgess_write(op((true, 95, true), "command", "write", 1, a.sim.addr.port()), (true, 95, true), false).await.unwrap();
    assert_eq!(r["outcome"], "blocked_readonly", "{r}");
    assert!(a.sim.lock().sets.is_empty());
}

#[tokio::test]
async fn not_halt_sperrt_alles_ausser_der_zugelassenen_ruecknahme() {
    let a = aufbau("halt", false).await;
    a.env.lgess_write(op((true, 95, true), "command", "write", 1, a.sim.addr.port()), (true, 95, true), false).await.unwrap();
    a.gate.enter_halt("test", dvhub_record::write::Tick { loop_: Loop::Event, seq: 9 }).await;
    let r = a.env.lgess_write(op((true, 100, false), "command", "write", 2, a.sim.addr.port()), (true, 100, false), false).await.unwrap();
    assert_eq!(r["outcome"], "blocked_nothalt", "{r}");
    assert_eq!(a.sim.lock().sets.len(), 1);
    a.env.release_begin("battery-lg-ess-home-http", true);
    let mut n = op((true, 20, false), "haltNeutralize", "neutralize", 3, a.sim.addr.port());
    n["tick"] = json!({"loop": "event", "seq": 3});
    let r = a.env.lgess_write(n, (true, 20, false), true).await.unwrap();
    assert_eq!(r["outcome"], "ok", "{r}");
    assert_eq!(sim_st(&a), (true, 20, false));
    a.env.release_end("battery-lg-ess-home-http");
    let r = a.env.lgess_write(op((true, 95, true), "command", "write", 4, a.sim.addr.port()), (true, 95, true), false).await.unwrap();
    assert_eq!(r["outcome"], "blocked_nothalt", "{r}");
    assert_eq!(sim_st(&a), (true, 20, false));
}

#[tokio::test]
async fn fehlendes_passwort_oder_falscher_fingerabdruck_schreiben_nicht() {
    let a = aufbau("leer", false).await;
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = json!({"victron": {"host": "127.0.0.1"}, "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "httpsPort": a.sim.addr.port()}});
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(0)), Paths::for_tests(a.dir.join("leer")));
    let env = CtxEnv::new(ctx);
    let e = env.lgess_write(op((true, 95, true), "command", "write", 1, a.sim.addr.port()), (true, 95, true), false).await.unwrap_err();
    assert!(e.code_is("lgess_config"), "{e:?}");
    // Fester Fingerabdruck, der nicht passt: kein Write, das Passwort geht nie hinaus.
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = json!({"victron": {"host": "127.0.0.1"},
        "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "httpsPort": a.sim.addr.port(), "password": PW, "certSha256": "ab".repeat(32)}});
    let mut ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(0)), Paths::for_tests(a.dir.join("pin")));
    ctx.gate = a.gate.clone();
    let env = CtxEnv::new(ctx);
    let r = env.lgess_write(op((true, 95, true), "command", "write", 2, a.sim.addr.port()), (true, 95, true), false).await.unwrap();
    assert_ne!(r["outcome"], "ok", "{r}");
    assert!(a.sim.lock().sets.is_empty());
    assert!(a.sim.lock().requests.is_empty(), "kein Login über ein fremdes Zertifikat");
}

/// Das Passwort wird wörtlich übernommen – Leerzeichen am Rand gehören dazu (Adresse und Fingerabdruck dürfen getrimmt werden;
/// Codex-Sammelprüfung 21.12.2026, P2).
#[tokio::test]
async fn passwort_mit_leerzeichen_am_rand_bleibt_woertlich() {
    let pw = " example lg pw ";
    let sim = sim::start(SimState { password: pw.into(), ..SimState::default() }).await.unwrap();
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = json!({"victron": {"host": " 127.0.0.1 "}, "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "httpsPort": sim.addr.port(), "password": pw}});
    let dir = std::env::temp_dir().join(format!("dvhub-lgess-gate-pw-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let env = CtxEnv::new(Ctx::for_tests(lc, Arc::new(FakeClock::new(0)), Paths::for_tests(dir)));
    let b = env.lgess_read("batt").await.unwrap();
    assert_eq!(b["backupSoc"], 20, "{b}");
}

/// Scheitert der erste Write an der Config (Passwort fehlt), muss die Richtlinie trotzdem angemeldet sein: nach dem
/// Nachtragen gehen spätere Writes (ohne erneute Anmeldung der Richtlinie) durch (Codex 205a31b4 P2).
#[tokio::test]
async fn richtlinie_auch_nach_config_fehler_angemeldet() {
    let a = aufbau("richtlinie", false).await;
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = json!({"victron": {"host": "127.0.0.1"}, "lgEss": {"controlEnabled": true, "alleinigerSteuerer": true, "httpsPort": a.sim.addr.port()},
        "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "lg-ess-home-http"}}});
    let mut ctx = Ctx::for_tests(lc.clone(), Arc::new(FakeClock::new(0)), Paths::for_tests(a.dir.join("r")));
    ctx.gate = a.gate.clone();
    let env = CtxEnv::new(ctx.clone());
    assert!(env.lgess_write(op((true, 95, true), "command", "write", 1, a.sim.addr.port()), (true, 95, true), false).await.is_err());
    lc.effective_config["lgEss"]["password"] = PW.into();
    ctx.config.publish(lc);
    let mut o = op((true, 95, true), "command", "write", 2, a.sim.addr.port());
    o.as_object_mut().unwrap().remove("x-devicePolicies");
    let r = env.lgess_write(o, (true, 95, true), false).await.unwrap();
    assert_eq!(r["outcome"], "ok", "{r}");
    assert_eq!(sim_st(&a), (true, 95, true));
}

/// Der Sendeaufruf prüft die lebende Config selbst (nicht nur der Tor-Eingang): ausgeschaltet → kein PUT, außer der
/// Rücknahme; und nur an das beim Sichern gebundene Gerät (Codex Runde 2, R2-4/R2-5).
#[tokio::test]
async fn sendeaufruf_prueft_schalter_und_geraet() {
    let a = aufbau("send", false).await;
    let port = a.sim.addr.port();
    // Anderes Zertifikat als gebunden: nichts senden.
    let mut o = op((true, 95, true), "command", "write", 1, port);
    o["x-lgessDevice"]["cert"] = sim::cert_fingerprint(1).into();
    let r = a.env.lgess_write(o, (true, 95, true), false).await.unwrap();
    assert_eq!(r["delivery"], "notSent", "{r}");
    assert!(a.sim.lock().sets.is_empty());
    // Ohne gebundenes Gerät: nichts senden.
    let mut o = op((true, 95, true), "command", "write", 2, port);
    o["x-lgessDevice"] = Value::Null;
    let r = a.env.lgess_write(o, (true, 95, true), false).await.unwrap();
    assert_eq!(r["delivery"], "notSent", "{r}");
    // Schalter in der lebenden Config aus: gewöhnlicher Befehl nicht, Rücknahme schon.
    let mut lc = (*a.env_config()).clone();
    lc.effective_config["lgEss"]["controlEnabled"] = false.into();
    a.env_publish(lc);
    let r = a.env.lgess_write(op((true, 95, true), "command", "write", 3, port), (true, 95, true), false).await.unwrap();
    assert_eq!(r["delivery"], "notSent", "{r}");
    assert!(a.sim.lock().sets.is_empty());
    // Ebenso ohne die Bestätigung „kein anderes Energiemanagement“.
    let mut lc = (*a.env_config()).clone();
    lc.effective_config["lgEss"]["controlEnabled"] = true.into();
    lc.effective_config["lgEss"]["alleinigerSteuerer"] = "true".into();
    a.env_publish(lc);
    let r = a.env.lgess_write(op((true, 95, true), "command", "write", 5, port), (true, 95, true), false).await.unwrap();
    assert_eq!(r["delivery"], "notSent", "{r}");
    assert!(a.sim.lock().sets.is_empty());
    let r = a.env.lgess_write(op((true, 30, false), "autoRestore", "neutralize", 4, port), (true, 30, false), false).await.unwrap();
    assert_eq!(r["outcome"], "ok", "{r}");
    assert_eq!(sim_st(&a), (true, 30, false));
}

// ---- Gegenprüfung von 21090ba6 (21.12.2026) ------------------------------------------------------------------------------

#[tokio::test]
async fn gp_f_not_halt_mit_abgelaufener_sitzung() {
    let a = aufbau("gpf", false).await;
    let port = a.sim.addr.port();
    a.env.lgess_write(op((true, 95, true), "command", "write", 1, port), (true, 95, true), false).await.unwrap();
    assert_eq!(sim_st(&a), (true, 95, true));
    let saved = json!({"backupMode": true, "backupSoc": 20, "autoCharge": false,
        "device": {"endpoint": format!("127.0.0.1:{port}"), "cert": sim::cert_fingerprint(0)}});
    std::fs::write(
        a.env.state_path_for("lg-ess-home-http").unwrap(),
        json!({"actuator": "lg-ess-home-http", "owns": true, "saved": saved, "endpointKey": "127.0.0.1:6502:255",
            "driverState": {"backup": saved, "parked": [], "budget": {"day": 0, "n": 1}}})
        .to_string(),
    )
    .unwrap();
    a.sim.lock().expire_next = true; // z. B. Anmeldung der LG-App hat den Schluessel verworfen
    a.gate.enter_halt("test", dvhub_record::write::Tick { loop_: Loop::Event, seq: 9 }).await;
    let Aufbau { env, sim, .. } = a;
    let host = dvhub_actuators::host::BatteryActuatorHost::new(Arc::new(env));
    let r = host.emergency_stop().await;
    let r2 = host.emergency_stop().await;
    let s = sim.lock();
    assert_eq!((s.backup_mode, s.backup_soc, s.auto_charge), (true, 20, false), "{r} / {r2} sets {:?}", s.sets);
}

/// P2-4/P2-5: Ein Gerät, das die Verbindung annimmt und dann schweigt, hält einen Befehl höchstens rund 5 s auf, die Rückgabe
/// beim Beenden höchstens rund 4 s (Schrittfrist beim Herunterfahren: 5 s).
#[tokio::test]
async fn schweigendes_geraet_haelt_nur_kurz_auf() {
    let a = aufbau("schweigt", false).await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let mut lc = (*a.env_config()).clone();
    lc.effective_config["lgEss"]["httpsPort"] = port.into();
    a.env_publish(lc);
    for (quick, max) in [(false, 5_300), (true, 4_300)] {
        let mut o = op((true, 20, false), "autoRestore", "neutralize", 1, port);
        o["x-lgessQuick"] = quick.into();
        let t = std::time::Instant::now();
        let r = a.env.lgess_write(o, (true, 20, false), false).await.unwrap();
        assert_eq!(r["delivery"], "notSent", "{r}");
        assert!(t.elapsed().as_millis() < max, "quick={quick}: {} ms", t.elapsed().as_millis());
    }
}

/// Das Gerät hat eine neue Adresse: dasselbe Zertifikat bekommt seinen Befehl, ein fremdes nicht einmal die Anmeldung.
#[tokio::test]
async fn neue_adresse_zaehlt_nur_mit_demselben_zertifikat() {
    for (name, cert, ok) in [("umzug", 0, true), ("fremd", 1, false)] {
        let a = aufbau(name, false).await;
        a.sim.lock().cert = cert;
        // Gesichert unter der alten Adresse, eingetragen ist die neue.
        let r = a.env.lgess_write(op((true, 20, false), "autoRestore", "neutralize", 1, 1), (true, 20, false), false).await.unwrap();
        assert_eq!(r["outcome"] == "ok", ok, "{name}: {r}");
        if !ok {
            assert_eq!(r["error"]["code"], "lgess_other_device", "{r}");
            assert!(a.sim.lock().requests.is_empty(), "kein Passwort an ein fremdes Gerät: {:?}", a.sim.lock().requests);
        }
    }
}
