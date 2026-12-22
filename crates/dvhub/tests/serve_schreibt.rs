//! Das echte Programm (`dvhub serve`) gegen eine Modbus-Attrappe auf 127.0.0.1: ohne `DVHUB_READ_ONLY` kommt der
//! Schreibbefehl (Netz-Sollwert, FC 6/16) an, mit `DVHUB_READ_ONLY=1` keiner. Findet eine feste Schreibsperre in `main.rs`
//! (Bank 13.12.: sie war bis 5b368268 eingebaut und kein Test fiel auf).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").expect("Port").local_addr().expect("Adr").port()
}

/// Attrappe: Lesen liefert Nullwörter, Schreiben (FC 5/6/15/16) wird protokolliert und wie ein Gerät quittiert.
fn start_sim(writes: Arc<Mutex<Vec<(u8, Vec<u8>)>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("Attrappe");
    let port = l.local_addr().expect("Adr").port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let w = writes.clone();
            std::thread::spawn(move || serve(s, w));
        }
    });
    port
}

fn serve(mut s: TcpStream, writes: Arc<Mutex<Vec<(u8, Vec<u8>)>>>) {
    let _ = s.set_nodelay(true);
    loop {
        let mut h = [0u8; 7];
        if s.read_exact(&mut h).is_err() {
            return;
        }
        let len = usize::from(u16::from_be_bytes([h[4], h[5]]));
        let mut pdu = vec![0u8; len.saturating_sub(1)];
        if s.read_exact(&mut pdu).is_err() {
            return;
        }
        let fc = pdu[0];
        let mut out = vec![h[0], h[1], 0, 0, 0, 0, h[6]];
        if fc == 3 || fc == 4 {
            let qty = usize::from(u16::from_be_bytes([pdu[3], pdu[4]])).min(125);
            out.extend_from_slice(&[fc, (2 * qty) as u8]);
            out.extend(std::iter::repeat_n(0u8, 2 * qty));
        } else {
            if matches!(fc, 5 | 6 | 15 | 16) {
                writes.lock().expect("Sperre").push((fc, pdu.clone()));
            }
            // Echo der ersten fünf PDU-Bytes (Adresse + Wert/Anzahl) wie ein Gerät
            out.extend_from_slice(&pdu[..pdu.len().min(5)]);
        }
        let n = (out.len() - 6) as u16;
        out[4..6].copy_from_slice(&n.to_be_bytes());
        if s.write_all(&out).is_err() {
            return;
        }
    }
}

struct Instanz {
    child: std::process::Child,
}
impl Drop for Instanz {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn starte(name: &str, sim_port: u16, read_only: bool) -> (Instanz, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("dvhub-serve-schreibt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("hersteller")).expect("Ordner");
    std::fs::create_dir_all(dir.join("data")).expect("Ordner");
    std::fs::create_dir_all(dir.join("public")).expect("Ordner");
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller");
    for e in std::fs::read_dir(&src).expect("Profile").flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "json") {
            let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("lesen")).expect("json");
            if let Some(vic) = v.get_mut("victron") {
                vic["port"] = sim_port.into();
            }
            std::fs::write(dir.join("hersteller").join(p.file_name().expect("Name")), serde_json::to_string(&v).expect("s"))
                .expect("schreiben");
        }
    }
    let cfg = serde_json::json!({
        "manufacturer": "victron", "setupCompleted": true, "httpsPort": 0, "modbusListenHost": "127.0.0.1", "modbusListenPort": free_port(),
        "apiToken": "test-token-0123456789abcdef0123456789abcdef", "meterPollMs": 500, "gridPositiveMeans": "feed_in",
        "victron": {"host": "127.0.0.1", "port": sim_port, "unitId": 100, "timeoutMs": 1000},
        "schedule": {"timezone": "Europe/Berlin", "evaluateMs": 1000, "defaultGridSetpointW": -40, "rules": []},
        "telemetry": {"enabled": false}, "epex": {"enabled": false}, "vpn": {"enabled": false}, "datenspende": {"enabled": false},
        "ortsnetz": {"enabled": false}, "mobileLink": {"enabled": false, "useRelay": false}, "installerPortal": {"enabled": false},
        "eebus": {"enabled": false}, "configSchemaVersion": 1
    });
    std::fs::write(dir.join("config.json"), serde_json::to_string(&cfg).expect("s")).expect("cfg");
    // Unter qemu-user (armv7-Teil der CI) startet der Kernel kein fremdes Programm: dann über denselben Emulator.
    let mut cmd = match std::env::var("DVHUB_TEST_EMULATOR").ok().filter(|e| !e.is_empty()) {
        Some(emu) => {
            let mut c = std::process::Command::new(emu);
            c.arg(env!("CARGO_BIN_EXE_dvhub"));
            c
        }
        None => std::process::Command::new(env!("CARGO_BIN_EXE_dvhub")),
    };
    cmd.arg("serve")
        .args(["--listen", &format!("127.0.0.1:{}", free_port())])
        .arg("--config")
        .arg(dir.join("config.json"))
        .arg("--profiles")
        .arg(dir.join("hersteller"))
        .arg("--public")
        .arg(dir.join("public"))
        .env("DV_DATA_DIR", dir.join("data"))
        .env("DVHUB_LISTEN_HOST", "127.0.0.1")
        .env("DVHUB_SUPPORT_WEB_PORT", free_port().to_string())
        .env("DVHUB_PRUEF_AUSFUEHRER", "1")
        .env_remove("DVHUB_READ_ONLY")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if read_only {
        cmd.env("DVHUB_READ_ONLY", "1");
    }
    (Instanz { child: cmd.spawn().expect("dvhub serve") }, dir)
}

fn warte_auf_schreiben(writes: &Arc<Mutex<Vec<(u8, Vec<u8>)>>>, frist: Duration) -> Vec<(u8, Vec<u8>)> {
    let t0 = Instant::now();
    while t0.elapsed() < frist {
        if !writes.lock().expect("Sperre").is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    writes.lock().expect("Sperre").clone()
}

#[test]
fn ohne_read_only_kommt_der_schreibbefehl_an() {
    let w = Arc::new(Mutex::new(Vec::new()));
    let port = start_sim(w.clone());
    let (_i, _d) = starte("schreibt", port, false);
    let got = warte_auf_schreiben(&w, Duration::from_secs(40));
    assert!(!got.is_empty(), "kein Schreibbefehl an der Attrappe angekommen (feste Lese-Sperre?)");
}

#[test]
fn mit_read_only_kommt_kein_schreibbefehl() {
    let w = Arc::new(Mutex::new(Vec::new()));
    let port = start_sim(w.clone());
    let (_i, _d) = starte("lesend", port, true);
    let got = warte_auf_schreiben(&w, Duration::from_secs(12));
    assert!(got.is_empty(), "DVHUB_READ_ONLY=1 darf nichts schreiben: {got:?}");
}
