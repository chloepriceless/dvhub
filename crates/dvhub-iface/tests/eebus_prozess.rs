//! EEBUS-Dienst mit der echten Prozess-Schale ([`EebusProzess`]): ein Shell-Skript spielt `dvhub-eebus` (Zeilen-JSON
//! auf stdin/stdout wie `eebus/go/PROTOKOLL.md`). Geprüft werden Zertifikat (`--gen-cert`), Start bis `running`,
//! Antworten, stderr, sauberes Ende über `stdin.end()`, Ende per Signal mit Neustart und SIGKILL nach 5 s.
//! Kein Netz, kein Gerät: nur ein Kindprozess im Temp-Ordner.

use dvhub_iface::eebus::{BoxFut, ChildIo, ChildSink, EebusEnv, EebusService};
use dvhub_iface::eebus_limit_state::Now;
use dvhub_iface::eebus_prozess::{EebusProzess, mit_etxtbsy_wiederholung, mitgelieferte_helfer};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Umgebung {
    p: EebusProzess,
    cfg: Value,
    ctrl: Mutex<HashMap<String, Value>>,
    logs: Mutex<Vec<Value>>,
    helfer: Vec<String>,
}

impl EebusEnv for Umgebung {
    fn now(&self) -> Now {
        self.p.now()
    }
    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.cfg.clone().into()
    }
    fn ctrl_get(&self, key: &str) -> Option<Value> {
        self.ctrl.lock().expect("Sperre").get(key).cloned()
    }
    fn ctrl_set(&self, key: &str, v: Value) {
        self.ctrl.lock().expect("Sperre").insert(key.into(), v);
    }
    fn meter(&self) -> Value {
        json!({})
    }
    fn energy(&self) -> Value {
        json!({})
    }
    fn epex_data(&self) -> Value {
        Value::Null
    }
    fn log(&self, event: &str, data: Value, level: Option<&str>) {
        self.logs.lock().expect("Sperre").push(json!([event, data, level]));
    }
    fn read_only(&self) -> bool {
        false
    }
    fn extra_binary_candidates(&self) -> Vec<String> {
        self.helfer.clone()
    }
    fn set_timeout(&self, ms: f64, f: Box<dyn FnOnce() + Send>) -> u64 {
        self.p.set_timeout(ms, f)
    }
    fn clear_timeout(&self, id: u64) {
        self.p.clear_timeout(id);
    }
    fn set_interval(&self, ms: f64, f: Arc<dyn Fn() + Send + Sync>) -> u64 {
        self.p.set_interval(ms, f)
    }
    fn clear_interval(&self, id: u64) {
        self.p.clear_interval(id);
    }
    fn spawn(&self, bin: &str, args: &[String], sink: ChildSink) -> Result<Box<dyn ChildIo>, String> {
        self.p.spawn(bin, args, sink)
    }
    fn executable(&self, path: &str) -> bool {
        self.p.executable(path)
    }
    fn hostname(&self) -> String {
        self.p.hostname()
    }
    fn gen_cert(&self, bin: &str, args: Vec<String>) -> BoxFut<Result<(), String>> {
        self.p.gen_cert(bin, args)
    }
}

/// Antwortet auf jeden Befehl mit `ok`; `device_heartbeat` kennt es nicht (wie die C-Bridge).
const SKRIPT: &str = r#"#!/bin/sh
if [ "$1" = "--gen-cert" ]; then echo "cert $4" > "$2"; echo key > "$3"; exit 0; fi
echo '{"ev":"ready","ski":"dddddddddddddddddddddddddddddddddddddddd","ship_id":"DVhub-x","qr":"SHIP;SKI:dd;ENDSHIP;","port":4799}'
echo "dvhub-eebus: gestartet" >&2
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  cmd=$(printf '%s' "$line" | sed -n 's/.*"cmd":"\([a-z_]*\)".*/\1/p')
  [ -z "$id" ] && continue
  if [ "$cmd" = "device_heartbeat" ]; then
    printf '{"ev":"reply","id":%s,"cmd":"%s","ok":false,"error":"unknown command"}\n' "$id" "$cmd"
  else
    printf '{"ev":"reply","id":%s,"cmd":"%s","ok":true}\n' "$id" "$cmd"
  fi
done
exit 0
"#;

/// Wie oben, aber ignoriert stdin-Ende und SIGTERM: `stop()` muss nach 5 s SIGKILL schicken.
const STUR: &str = r#"#!/bin/sh
if [ "$1" = "--gen-cert" ]; then echo c > "$2"; echo k > "$3"; exit 0; fi
trap '' TERM
echo '{"ev":"ready","ski":"dddddddddddddddddddddddddddddddddddddddd","ship_id":"DVhub-x","qr":"Q","port":4799}'
while true; do sleep 0.2; done
"#;

fn ordner(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dvhub-eebus-prozess-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("Ordner");
    d
}

fn bauen(dir: &Path, skript: &str) -> (Arc<Umgebung>, Arc<EebusService>) {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("dvhub-eebus");
    std::fs::write(&bin, skript).expect("Skript");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let cfg = json!({"eebus": {"enabled": true, "port": 4799, "binaryPath": bin.to_string_lossy(), "trusted": []}});
    let env = Arc::new(Umgebung { p: EebusProzess::new(), cfg, ctrl: Mutex::default(), logs: Mutex::default(), helfer: Vec::new() });
    let svc = EebusService::new(env.clone(), dir);
    (env, svc)
}

/// Natives Paket ohne `binaryPath`: der Helfer aus `releases/<version>/dvhub/eebus/dist` wird gefunden (19-pakete P0).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn helfer_aus_dem_nativen_paket_ohne_binary_path() {
    use std::os::unix::fs::PermissionsExt;
    let dir = ordner("paket");
    let rel = dir.join("releases/1.1.0");
    let dist = rel.join("dvhub/eebus/dist");
    std::fs::create_dir_all(&dist).expect("Ordner");
    let bin = dist.join("dvhub-eebus");
    std::fs::write(&bin, SKRIPT).expect("Skript");
    std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let env = Arc::new(Umgebung {
        p: EebusProzess::new(),
        cfg: json!({"eebus": {"enabled": true, "port": 4799, "trusted": []}}),
        ctrl: Mutex::default(),
        logs: Mutex::default(),
        helfer: mitgelieferte_helfer(&rel.join("bin/dvhub")),
    });
    let svc = EebusService::new(env, &dir);
    svc.start().await;
    assert!(warte_auf(&svc, "running", Duration::from_secs(5)).await, "{}", svc.status());
    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

async fn warte_auf(svc: &EebusService, status: &str, max: Duration) -> bool {
    let ende = tokio::time::Instant::now() + max;
    while tokio::time::Instant::now() < ende {
        if svc.status()["status"] == json!(status) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

fn ereignisse(env: &Umgebung, name: &str) -> Vec<Value> {
    env.logs.lock().expect("Sperre").iter().filter(|l| l[0] == json!(name)).map(|l| l[1].clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn start_antwort_und_sauberes_ende() {
    let dir = ordner("normal");
    let (env, svc) = bauen(&dir, SKRIPT);
    svc.start().await;
    assert!(warte_auf(&svc, "running", Duration::from_secs(5)).await, "läuft: {}", svc.status());
    // Zertifikat über `--gen-cert` mit Seriennummer aus dem Rechnernamen.
    let cert = std::fs::read_to_string(dir.join("eebus").join("cert.pem")).expect("cert.pem");
    assert!(cert.starts_with("cert DVhub-"), "{cert}");
    assert_eq!(ereignisse(&env, "eebus_cert_created").len(), 1);
    // Antwort des Kindes kommt an.
    assert_eq!(svc.set_pairing(true).await["ok"], json!(true));
    assert_eq!(svc.status()["ski"], json!("d".repeat(40)));
    // stderr-Zeilen landen im Status.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(svc.status()["stderr"], json!(["dvhub-eebus: gestartet"]));
    // Ende: stdin zu, das Skript endet von selbst – kein Neustart, kein SIGKILL.
    let t = std::time::Instant::now();
    svc.stop().await;
    assert!(t.elapsed() < Duration::from_secs(4), "ohne SIGKILL-Frist: {:?}", t.elapsed());
    assert_eq!(svc.status()["status"], json!("stopped"));
    assert!(ereignisse(&env, "eebus_exit").is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sigterm_im_not_halt_und_neustart() {
    let dir = ordner("sigterm");
    let (env, svc) = bauen(&dir, SKRIPT);
    svc.start().await;
    assert!(warte_auf(&svc, "running", Duration::from_secs(5)).await);
    // Not-Halt: Herzschlag-Befehl unbekannt → Hilfsprozess per SIGTERM neu starten (Node `stopDeviceHeartbeat`).
    let r = svc.emergency_stop().await;
    assert_eq!(r["heartbeat"], json!("restarted"), "{r}");
    assert!(warte_auf(&svc, "restarting", Duration::from_secs(3)).await, "{}", svc.status());
    let exit = ereignisse(&env, "eebus_exit");
    assert_eq!(exit.len(), 1);
    assert_eq!((exit[0]["code"].clone(), exit[0]["signal"].clone()), (Value::Null, json!("SIGTERM")));
    // Neustart nach 5 s (RESTART_DELAYS_MS[0]).
    assert!(warte_auf(&svc, "running", Duration::from_secs(8)).await, "{}", svc.status());
    svc.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sturer_prozess_bekommt_sigkill() {
    let dir = ordner("stur");
    let (env, svc) = bauen(&dir, STUR);
    svc.start().await;
    assert!(warte_auf(&svc, "running", Duration::from_secs(5)).await);
    let t = std::time::Instant::now();
    svc.stop().await;
    let d = t.elapsed();
    assert!(d >= Duration::from_millis(4900) && d < Duration::from_secs(8), "SIGKILL nach 5 s: {d:?}");
    // Wie Node: `stop()` kehrt nach dem SIGKILL zurück, `stopped` setzt erst das Prozessende danach.
    assert!(warte_auf(&svc, "stopped", Duration::from_secs(2)).await, "{}", svc.status());
    assert!(ereignisse(&env, "eebus_exit").is_empty());
    assert_eq!(env.p.offene_zeitgeber(), 0, "kein Zeitgeber bleibt hängen");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fehlendes_programm_und_zeitgeber() {
    let p = EebusProzess::new();
    let sink: ChildSink = Arc::new(|_| {});
    let e = p.spawn("/nicht/da/dvhub-eebus", &[], sink).err().expect("Fehler");
    assert_eq!(e, "spawn /nicht/da/dvhub-eebus ENOENT");
    assert!(!p.executable("/nicht/da"));
    // Zeitgeber: abgebrochen feuert nicht, ein anderer schon.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
    let t1 = tx.clone();
    let id = p.set_timeout(
        30.0,
        Box::new(move || {
            let _ = t1.send(1);
        }),
    );
    p.clear_timeout(id);
    p.set_timeout(
        10.0,
        Box::new(move || {
            let _ = tx.send(2);
        }),
    );
    assert_eq!(tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.expect("Zeit"), Some(2));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(rx.try_recv().is_err(), "abgebrochener Zeitgeber feuert nicht");
    assert_eq!(p.offene_zeitgeber(), 0);
    // Intervall zählt, bis es gestoppt wird.
    let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let n2 = n.clone();
    let iv = p.set_interval(
        10.0,
        Arc::new(move || {
            n2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    p.clear_interval(iv);
    let stand = n.load(std::sync::atomic::Ordering::SeqCst);
    assert!(stand >= 3, "Intervall lief: {stand}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), stand, "gestoppt");
}

/// errno 26 (ETXTBSY, „Text file busy“) wie beim Schreibkonflikt auf das Testskript.
fn txtbusy() -> std::io::Error {
    std::io::Error::from_raw_os_error(26)
}

#[test]
fn retry_helfer_erfolg_nach_zwei_oder_drei_etsxtbsy() {
    // Erfolg nach 2 ETXTBSY-Fehlern: der 3. Versuch kommt durch.
    let versuche = std::cell::Cell::new(0);
    let r = mit_etxtbsy_wiederholung(|i| {
        versuche.set(i);
        if i <= 2 { Err(txtbusy()) } else { Ok(i) }
    });
    assert!(r.is_ok(), "kein Fehlerpfad: {:?}", r.err());
    assert_eq!(r.ok(), Some(3));
    assert_eq!(versuche.get(), 3);
    // Erfolg nach 3 ETXTBSY-Fehlern: der 4. Versuch kommt noch durch.
    let versuche = std::cell::Cell::new(0);
    let r = mit_etxtbsy_wiederholung(|i| {
        versuche.set(i);
        if i <= 3 { Err(txtbusy()) } else { Ok(i) }
    });
    assert!(r.is_ok(), "kein Fehlerpfad: {:?}", r.err());
    assert_eq!(r.ok(), Some(4));
    assert_eq!(versuche.get(), 4);
}

#[test]
fn retry_helfer_gibt_nach_fuenf_etsxtbsy_auf() {
    let versuche = std::cell::Cell::new(0);
    let e = mit_etxtbsy_wiederholung(|i| -> std::io::Result<usize> {
        versuche.set(i);
        Err(txtbusy())
    })
    .expect_err("ETXTBSY bleibt bis zum letzten Versuch");
    assert_eq!(e.raw_os_error(), Some(26));
    assert_eq!(versuche.get(), 5, "höchstens 5 Versuche, nicht mehr");
}

#[test]
fn retry_helfer_lass_anderfeehler_sofort_durch() {
    // Kein ETXTBSY: kein Wiederholen, der Fehler geht unverändert durch.
    let versuche = std::cell::Cell::new(0);
    let e = mit_etxtbsy_wiederholung(|i| -> std::io::Result<usize> {
        versuche.set(i);
        Err(std::io::Error::from(std::io::ErrorKind::NotFound))
    })
    .expect_err("ENOENT");
    assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
    assert_eq!(versuche.get(), 1);
}
