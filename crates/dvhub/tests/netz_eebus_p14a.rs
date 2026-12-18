//! §14a im Zusammenspiel der echten Dienste: EEBUS (`dvhub-iface`) + §14a/Netzanschluss (`dvhub-grid`) an einem `Ctx`, nur der
//! Hilfsprozess `dvhub-eebus` ist ein Shell-Skript, das jeden Befehl in eine Datei schreibt und mit `ok` beantwortet.
//! Geprüft wird, was wirklich am Gerät ankäme (`device_limit`). Kein Netz, kein Gerät.

use dvhub_core::bus::{Command, CommandOrigin};
use dvhub_core::ports::{CtrlView, EebusPort};
use dvhub_core::{Ctx, Paths, Service, Slice};
use dvhub_iface::eebus_anschluss::{EebusAnschluss, EebusDienst};
use dvhub_types::SystemClock;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const BOX: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HP: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const HP2: &str = "cccccccccccccccccccccccccccccccccccccccc";

const SKRIPT: &str = r#"#!/bin/sh
if [ "$1" = "--gen-cert" ]; then echo c > "$2"; echo k > "$3"; exit 0; fi
echo '{"ev":"ready","ski":"dddddddddddddddddddddddddddddddddddddddd","ship_id":"DVhub-x","qr":"Q","port":4799}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$0.log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  cmd=$(printf '%s' "$line" | sed -n 's/.*"cmd":"\([a-z_]*\)".*/\1/p')
  [ -z "$id" ] && continue
  printf '{"ev":"reply","id":%s,"cmd":"%s","ok":true}\n' "$id" "$cmd"
done
"#;

/// Kern-Sicht, die (wie zwischen zwei Takten) von selbst nie nachzieht.
#[derive(Default)]
struct Sicht(Mutex<Map<String, Value>>);
impl CtrlView for Sicht {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.lock().expect("Sperre").get(key).cloned()
    }
}

struct Lage {
    ctx: Ctx,
    sicht: Arc<Sicht>,
    a: Arc<EebusAnschluss>,
    dienst: Arc<EebusDienst>,
    log: PathBuf,
}

impl Lage {
    async fn neu(name: &str, extra: Value) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("dvhub-netz-eebus-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("Ordner");
        let bin = dir.join("dvhub-eebus");
        std::fs::write(&bin, SKRIPT).expect("Skript");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut cfg = json!({
            "manufacturer": "victron", "gridPositiveMeans": "grid_import",
            "eebus": {"enabled": true, "port": 4799, "binaryPath": bin.to_string_lossy(), "trusted": [
                {"ski": BOX, "name": "Steuerbox", "role": "grid"},
                {"ski": HP, "name": "Wärmepumpe", "role": "device"},
                {"ski": HP2, "name": "Klima", "role": "device"}]}
        });
        cfg.as_object_mut().expect("obj").extend(extra.as_object().cloned().expect("obj"));
        let mut lc = dvhub_core::empty_config(dir.join("config.json"));
        lc.raw_config = cfg.clone();
        lc.effective_config = cfg;
        let mut ctx = Ctx::for_tests(lc, Arc::new(SystemClock), Paths::for_tests(&dir));
        ctx.gate = tor();
        let sicht = Arc::new(Sicht::default());
        ctx.ports.ctrl_view.install(sicht.clone());
        let t = ctx.clock.now_ms();
        ctx.state.writer(Slice::Meter).expect("meter").set(json!({"ok": true, "updatedAt": t, "grid_total_w": 1000}));
        let _ = dvhub_grid::services(&ctx);
        let dienst = Arc::new(EebusDienst::default());
        dienst.clone().start(ctx.clone()).await.expect("Start");
        let a = dienst.anschluss().expect("Anschluss");
        for _ in 0..500 {
            if a.svc.status()["status"] == json!("running") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(a.svc.status()["status"], json!("running"));
        Self { ctx, sicht, a, dienst, log: dir.join("dvhub-eebus.log") }
    }

    fn ev(&self, v: Value) {
        self.a.svc.handle_event(&v).expect("Ereignis");
    }

    fn verbinden(&self, ski: &str) {
        self.ev(json!({"ev": "connected", "ski": ski}));
        self.ev(json!({"ev": "device_added", "uc": "lpc", "ski": ski, "entity": ent(ski)}));
    }

    /// Steuerbox verbunden, Bezugsgrenze `w`.
    fn dimmen(&self, w: f64) {
        self.ev(json!({"ev": "connected", "ski": BOX}));
        self.ev(json!({"ev": "grid_heartbeat_state", "lpc_ok": true, "lpp_ok": true}));
        self.ev(json!({"ev": "grid_limit", "uc": "lpc", "w": w, "duration_s": 7200, "active": true}));
    }

    fn p14a_takt(&self) {
        dvhub_grid::netz::lookup(&self.ctx).expect("Netz").p14a.update(&self.ctx);
    }

    /// `device_limit` ans Gerät, in Reihenfolge, als `(active, w)`; wartet, bis nichts mehr kommt.
    async fn grenzen(&self, ski: &str) -> Vec<(bool, f64)> {
        let mut alt = usize::MAX;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let text = std::fs::read_to_string(&self.log).unwrap_or_default();
            if text.len() == alt {
                return text
                    .lines()
                    .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                    .filter(|c| c["cmd"] == "device_limit" && c["entity"] == json!(ent(ski)))
                    .map(|c| (c["active"] == json!(true), c["w"].as_f64().unwrap_or(f64::NAN)))
                    .collect();
            }
            alt = text.len();
        }
    }
}

struct Still;
impl dvhub_gate::EventOut for Still {
    fn emit(&self, _ev: &dvhub_record::write::WriteEvent) {}
}

/// Echtes Tor ohne jede Geräte-Senke: nur, damit der Prozess nicht „nur lesend“ ist.
fn tor() -> Arc<dvhub_gate::Gate<dvhub_gate::sinks::SinkRouter, SystemClock>> {
    Arc::new(dvhub_gate::Gate::new(
        dvhub_gate::sinks::SinkRouter::new(),
        SystemClock,
        Arc::new(Still),
        dvhub_gate::Settings {
            implementation: dvhub_record::write::Impl::Rust,
            mode: dvhub_record::write::Mode::Live,
            read_only: false,
            released: Default::default(),
            state_path: None,
            config_rev: None,
            license_pro: false,
        },
        dvhub_gate::Policies::default(),
    ))
}

fn ent(ski: &str) -> String {
    format!("d:{}/1", &ski[..2])
}

/// Neue Bezugsgrenze der Steuerbox: gilt sofort, ohne auf Kern-Schnappschuss oder 5-s-Takt zu warten (Node
/// `services/eebus/index.js:1335–1339`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neue_bezugsgrenze_wirkt_sofort() {
    let l = Lage::neu("sofort", json!({})).await;
    l.verbinden(HP);
    l.dimmen(4200.0);
    assert_eq!(l.grenzen(HP).await.last(), Some(&(true, 4200.0)), "gedimmt ohne §14a-Takt");
    l.dienst.stop().await;
}

/// `w: null` ist in Node `Number(null)` = 0 W, nie eine Freigabe (`services/eebus/index.js:1613–1627`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handbefehl_null_hebt_die_dimmung_nicht_auf() {
    let l = Lage::neu("null", json!({})).await;
    l.verbinden(HP);
    l.dimmen(4200.0);
    l.sicht.0.lock().expect("Sperre").extend(l.a.ctrl_values());
    l.p14a_takt();
    assert_eq!(l.grenzen(HP).await.last(), Some(&(true, 4200.0)));
    let cmd = Command::new("device_limit", json!({"ski": HP, "w": null, "durationS": 0}), CommandOrigin::Internal("test"));
    let r = l.ctx.bus.call("eebus", cmd, Duration::from_secs(5)).await.expect("Antwort");
    assert_eq!(r["ok"], json!(true));
    assert_eq!(l.grenzen(HP).await.last(), Some(&(true, 0.0)), "0 W wie Node, keine Freigabe");
    l.dienst.stop().await;
}

/// Gerät fällt während der Dimmung aus und kommt wieder: nie eine Freigabe dazwischen (Node `resumeDevice`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wieder_verbundenes_geraet_bleibt_gedimmt() {
    let l = Lage::neu("wieder", json!({})).await;
    l.verbinden(HP);
    l.dimmen(4200.0);
    l.sicht.0.lock().expect("Sperre").extend(l.a.ctrl_values());
    l.p14a_takt();
    assert_eq!(l.grenzen(HP).await.last(), Some(&(true, 4200.0)));
    l.ev(json!({"ev": "device_removed", "uc": "lpc", "ski": HP, "entity": ent(HP)}));
    l.ev(json!({"ev": "disconnected", "ski": HP}));
    l.p14a_takt();
    let vorher = l.grenzen(HP).await.len();
    l.verbinden(HP);
    let neu = l.grenzen(HP).await.split_off(vorher);
    assert_eq!(neu, vec![(true, 4200.0)], "gleich wieder die Grenze, keine Freigabe");
    l.dienst.stop().await;
}

/// Not-Halt aufheben: Der Kern ruft EEBUS, bevor er seinen neuen Stand veröffentlicht. Die Geräte bekommen trotzdem
/// die laufende Dimmung, keine Freigabe.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn aufheben_des_not_halts_gibt_kein_geraet_frei() {
    let l = Lage::neu("nothalt", json!({})).await;
    l.verbinden(HP);
    l.dimmen(4200.0);
    l.sicht.0.lock().expect("Sperre").extend(l.a.ctrl_values());
    l.p14a_takt();
    l.a.emergency_stop().await;
    l.sicht.0.lock().expect("Sperre").insert("discretionaryWritesPaused".into(), json!(true));
    l.p14a_takt();
    let vorher = l.grenzen(HP).await.len();
    l.a.resume_after_emergency_stop();
    let neu = l.grenzen(HP).await.split_off(vorher);
    assert_eq!(neu, vec![(true, 4200.0)], "Dimmung wieder da, ohne Freigabe");
    l.dienst.stop().await;
}

/// Ohne eigenen Wert ist die EEBUS-Ausfallgrenze die Mindestleistung nach § 14a (Node `autoFailsafeConsumptionW`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ausfallgrenze_ist_die_mindestleistung_aller_geraete() {
    let l = Lage::neu("pmin", json!({})).await;
    l.verbinden(HP);
    l.verbinden(HP2);
    for ski in [HP, HP2] {
        l.ev(json!({"ev": "device_nominal_max", "uc": "lpc", "ski": ski, "w": 9000}));
    }
    l.dimmen(9000.0);
    l.p14a_takt();
    let pmin = dvhub_grid::netz::lookup(&l.ctx).expect("Netz").p14a.summary(&l.ctx)["pminW"].as_f64().expect("pmin");
    assert!(pmin > 4200.0, "zwei Verbraucher: {pmin}");
    let svc = l.a.svc.clone();
    let fertig = tokio::time::timeout(
        Duration::from_secs(45),
        tokio::task::spawn_blocking(move || {
            // Abgleich höchstens alle 30 s (`FAILSAFE_SYNC_MS`); der 1-s-Takt läuft im Dienst mit.
            for _ in 0..400 {
                if svc.status()["grid"]["lpc"]["failsafeW"].as_f64() == Some(pmin) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            false
        }),
    )
    .await;
    assert!(matches!(fertig, Ok(Ok(true))), "Ausfallgrenze {} statt {pmin}", l.a.svc.status()["grid"]["lpc"]);
    l.dienst.stop().await;
}

/// Handgrenze an der EEBUS-Hauptwallbox, Netzanschluss-Takt, §14a-Takt und EEBUS-Takt gleichzeitig: keine Verklemmung
/// (alle fragen sich gegenseitig ab).
#[test]
fn handbefehl_und_netzanschluss_verklemmen_sich_nicht() {
    let (tx, rx) = std::sync::mpsc::channel();
    // Eigener Faden: bei einer Verklemmung ließe sich die Laufzeit nicht mehr beenden.
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().expect("Laufzeit");
        rt.block_on(async {
            let l = Lage::neu(
                "sperren",
                json!({"gridConnection": {"limitKw": 29}, "wallbox": {"enabled": true, "type": "eebus", "eebus": {"ski": HP}}}),
            )
            .await;
            l.verbinden(HP);
            l.verbinden(HP2);
            l.dimmen(6000.0);
            let n = dvhub_grid::netz::lookup(&l.ctx).expect("Netz");
            let mut faeden = Vec::new();
            for art in 0..4 {
                let (a, n, ctx) = (l.a.clone(), n.clone(), l.ctx.clone());
                let h = tokio::runtime::Handle::current();
                faeden.push(std::thread::spawn(move || {
                    let _g = h.enter();
                    for _ in 0..300 {
                        match art {
                            0 => {
                                // Nur der Schreibschritt, ohne auf die Antwort des Hilfsprozesses zu warten.
                                let w = json!(3000);
                                let mut f = Box::pin(a.svc.set_device_limit(HP, Some(&w), None));
                                let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
                                let _ = std::future::Future::poll(f.as_mut(), &mut cx);
                            }
                            1 => {
                                let _ = n.gc.poll_tick(&ctx);
                            }
                            2 => n.p14a.update(&ctx),
                            _ => a.svc.tick(),
                        }
                    }
                }));
            }
            for f in faeden {
                f.join().expect("Faden");
            }
            l.dienst.stop().await;
        });
        let _ = tx.send(());
    });
    assert!(rx.recv_timeout(Duration::from_secs(60)).is_ok(), "Verklemmung zwischen EEBUS, Netzanschluss und §14a");
}
