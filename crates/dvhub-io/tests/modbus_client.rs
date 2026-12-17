//! Modbus-Client gegen einen Fake-GX (wie test/read-only-guard.test.js und
//! test/transport-modbus.test.js in Node).

use dvhub_io::modbus::{ClientOptions, ModbusClient, ModbusError, ReadRequest};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Default)]
struct Seen {
    frames: Mutex<Vec<Vec<u8>>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

/// Fake-GX: merkt sich jeden Rahmen, beantwortet FC 3/4 mit dem Adresswert, FC 6/16 mit Echo.
/// Adresse 1 wird nie beantwortet (Zeitüberschreitung), Adresse 2 mit Ausnahme 2.
async fn fake_gx() -> (u16, Arc<Seen>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let seen = Arc::new(Seen::default());
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            let seen = s2.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 260];
                loop {
                    let mut head = [0u8; 7];
                    if sock.read_exact(&mut head).await.is_err() {
                        return;
                    }
                    let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
                    if sock.read_exact(&mut buf[..len - 1]).await.is_err() {
                        return;
                    }
                    let mut f = head.to_vec();
                    f.extend_from_slice(&buf[..len - 1]);
                    let n = seen.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    seen.max_in_flight.fetch_max(n, Ordering::SeqCst);
                    seen.frames.lock().expect("lock").push(f.clone());
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                    let fc = f[7];
                    let addr = u16::from_be_bytes([f[8], f[9]]);
                    let resp: Option<Vec<u8>> = if addr == 1 {
                        None
                    } else if addr == 2 {
                        Some(vec![f[0], f[1], 0, 0, 0, 3, f[6], fc | 0x80, 2])
                    } else if fc == 3 || fc == 4 {
                        let q = u16::from_be_bytes([f[10], f[11]]);
                        let mut r = vec![f[0], f[1], 0, 0];
                        r.extend_from_slice(&(3 + 2 * q).to_be_bytes());
                        r.extend_from_slice(&[f[6], fc, (2 * q) as u8]);
                        for i in 0..q {
                            r.extend_from_slice(&(addr + i).to_be_bytes());
                        }
                        Some(r)
                    } else {
                        Some(f[..12].to_vec())
                    };
                    seen.in_flight.fetch_sub(1, Ordering::SeqCst);
                    if let Some(r) = resp
                        && sock.write_all(&r).await.is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

fn req(port: u16, address: u16, timeout_ms: u64) -> ReadRequest {
    ReadRequest { host: "127.0.0.1".into(), port, unit_id: 100, fc: 3, address, quantity: 2, timeout_ms: Some(timeout_ms) }
}

#[tokio::test]
async fn im_lese_modus_erreicht_kein_schreib_telegramm_das_geraet() {
    let (port, seen) = fake_gx().await;
    let (c, w) = ModbusClient::new(ClientOptions { read_only: true, ..Default::default() }).split();
    let before = dvhub_io::guard::blocked_write_count();
    let e1 = w.write_single("127.0.0.1", port, 100, 2700, 1, Some(1000), None, None).await.expect_err("muss abgelehnt werden");
    let e2 =
        w.write_multiple("127.0.0.1", port, 100, 2716, &[0xffff, 0xffd8], Some(1000), None, None).await.expect_err("muss abgelehnt werden");
    assert!(e1.is_read_only() && e2.is_read_only(), "{e1:?} {e2:?}");
    assert_eq!(e2, ModbusError::ReadOnly(16));
    assert_eq!(seen.frames.lock().expect("lock").len(), 0, "kein einziges Byte darf ankommen");
    assert!(dvhub_io::guard::blocked_write_count() >= before + 2, "beide Versuche gezählt");
    // Lesen geht durch, und zwar als FC 3.
    let r = c.read(&req(port, 840, 2000)).await.expect("lesen");
    assert_eq!(r, vec![840, 841]);
    let frames = seen.frames.lock().expect("lock").clone();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][7], 3);
}

#[tokio::test]
async fn ohne_lese_modus_geht_der_schreibzugriff_raus() {
    if dvhub_io::guard::is_read_only() {
        return; // Prozess läuft mit DVHUB_READ_ONLY=1 – dann ist „blockiert“ richtig.
    }
    let (port, seen) = fake_gx().await;
    let (_r, w) = ModbusClient::new(ClientOptions::default()).split();
    w.write_single("127.0.0.1", port, 100, 2700, 1, Some(500), None, None).await.expect("ack");
    let frames = seen.frames.lock().expect("lock").clone();
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][7], 6, "als FC 6");
}

#[tokio::test]
async fn anfragen_strikt_nacheinander_und_fehlertexte() {
    let (port, seen) = fake_gx().await;
    let c = ModbusClient::read_only(ClientOptions::default());
    // Wie Promise.all: alle 17 Anfragen eines Prod-Takts gleichzeitig anstoßen.
    let hs: Vec<_> = (0..17u16)
        .map(|i| {
            let c = c.clone();
            tokio::spawn(async move { c.read(&req(port, 800 + i * 3, 1000)).await })
        })
        .collect();
    let mut res = Vec::new();
    for h in hs {
        res.push(h.await.expect("join"));
    }
    assert!(res.iter().all(Result::is_ok), "{res:?}");
    assert_eq!(seen.max_in_flight.load(Ordering::SeqCst), 1, "nie zwei Anfragen gleichzeitig auf einer Verbindung");
    assert_eq!(c.read(&req(port, 2, 1000)).await, Err(ModbusError::Exception(2)));
    assert_eq!(ModbusError::Exception(2).to_string(), "modbus exception 2");
}

#[tokio::test]
async fn zeitueberschreitung_trifft_nur_die_eine_anfrage() {
    // Node (release/1.0.10) lässt nach einer Zeitüberschreitung den Rest des Takts mit
    // „connection closed“ scheitern (close-Ereignis des alten Sockets ruft _fail auf dem neuen,
    // lokal mit Node 26 nachgestellt). Rust schließt nur die betroffene Verbindung und arbeitet
    // die Warteschlange mit neuer Verbindung ab – bewusste Abweichung (ABWEICHUNGEN.md).
    let (port, _seen) = fake_gx().await;
    let c = ModbusClient::read_only(ClientOptions::default());
    let (q1, q2, q3) = (req(port, 1, 150), req(port, 10, 1000), req(port, 20, 1000));
    let (ra, rb, rd) = tokio::join!(c.read(&q1), c.read(&q2), c.read(&q3));
    assert_eq!(ra, Err(ModbusError::Timeout));
    assert_eq!(ModbusError::Timeout.to_string(), "modbus timeout");
    assert_eq!(rb, Ok(vec![10, 11]));
    assert_eq!(rd, Ok(vec![20, 21]));
}

#[tokio::test]
async fn verbindung_verweigert_ist_ein_fehler_kein_haenger() {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    let c = ModbusClient::read_only(ClientOptions::default());
    let r = c.read(&req(port, 10, 500)).await;
    assert!(matches!(r, Err(ModbusError::Io(_))), "{r:?}");
}

#[tokio::test]
async fn lese_griff_kann_nicht_schreiben() {
    // FC 6 über den Lese-Griff wäre ein gültiger Write (quantity = Wert).
    let (port, seen) = fake_gx().await;
    let c = ModbusClient::read_only(ClientOptions::default());
    for fc in [5u8, 6, 15, 16, 22, 23, 43] {
        let mut r = req(port, 2716, 1000);
        r.fc = fc;
        assert_eq!(c.read(&r).await, Err(ModbusError::NotARead(fc)), "fc {fc}");
    }
    assert_eq!(seen.frames.lock().expect("lock").len(), 0, "kein Rahmen am Gerät");
}

/// Fake-GX, der jede Anfrage erst nach `delay` beantwortet (damit Writes in der Schlange warten).
async fn slow_gx(delay_ms: u64) -> (u16, Arc<Seen>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let seen = Arc::new(Seen::default());
    let s2 = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            let seen = s2.clone();
            tokio::spawn(async move {
                loop {
                    let mut head = [0u8; 7];
                    if sock.read_exact(&mut head).await.is_err() {
                        return;
                    }
                    let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
                    let mut rest = vec![0u8; len - 1];
                    if sock.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let mut f = head.to_vec();
                    f.extend_from_slice(&rest);
                    seen.frames.lock().expect("lock").push(f.clone());
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    let fc = f[7];
                    let r = if fc == 3 || fc == 4 {
                        vec![f[0], f[1], 0, 0, 0, 7, f[6], fc, 4, 0, 1, 0, 2]
                    } else {
                        let mut a = f[..12].to_vec();
                        a[4] = 0;
                        a[5] = 6;
                        a
                    };
                    if sock.write_all(&r).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, seen)
}

#[tokio::test]
async fn eingereihter_write_geht_nach_not_halt_nicht_mehr_raus() {
    // Sperre nur beim Einreihen reichte nicht – ein in der Schlange wartender Sollwert
    // ging Sekunden nach dem Not-Halt noch auf den Draht. Jetzt verwirft der Verbindungs-Task ihn.
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (port, seen) = slow_gx(150).await;
    let (r, w) = ModbusClient::new(ClientOptions::default()).split();
    let w = Arc::new(w);
    let busy = r.start_read(&req(port, 900, 2000)); // belegt die Verbindung 150 ms
    let w2 = w.clone();
    let pending =
        tokio::spawn(async move { w2.write_multiple("127.0.0.1", port, 100, 2716, &[0xffff, 0xf830], Some(2000), None, None).await });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    w.fence(); // Not-Halt
    assert!(busy.await.is_ok());
    assert_eq!(pending.await.expect("join"), Err(ModbusError::Fenced));
    // Nach dem Not-Halt eingereiht (Neutralisierung) geht durch.
    w.write_multiple("127.0.0.1", port, 100, 2716, &[0, 0], Some(2000), None, None).await.expect("neutralisierung");
    let frames = seen.frames.lock().expect("lock").clone();
    assert_eq!(frames.iter().filter(|f| f[7] == 16).count(), 1, "nur die Neutralisierung erreichte das Gerät");
    let last = frames.last().expect("frame");
    assert_eq!(&last[13..17], &[0, 0, 0, 0]);
}

#[tokio::test]
async fn abgelaufene_frist_wird_nicht_gesendet() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (port, seen) = slow_gx(120).await;
    let (r, w) = ModbusClient::new(ClientOptions::default()).split();
    let busy = r.start_read(&req(port, 900, 2000));
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(40);
    let res = w.write_single("127.0.0.1", port, 100, 2705, 10, Some(2000), Some(deadline), None).await;
    assert!(busy.await.is_ok());
    assert_eq!(res, Err(ModbusError::Expired));
    assert!(seen.frames.lock().expect("lock").iter().all(|f| f[7] != 6));
}

#[tokio::test]
async fn verbindungen_schliessen_bricht_wartende_ab() {
    // drop_connections ließ den alten Aktor weiterarbeiten.
    let (port, seen) = slow_gx(100).await;
    let c = ModbusClient::read_only(ClientOptions::default());
    let a = c.start_read(&req(port, 900, 2000));
    let b = c.start_read(&req(port, 901, 2000));
    // Auf das erste Frame am Gerät warten statt 20 ms zu raten (qemu-armv7 braucht fürs Verbinden länger).
    for _ in 0..500 {
        if !seen.frames.lock().expect("lock").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(c.drop_connections(), 1);
    assert_eq!(a.await, Err(ModbusError::PoolCleanup));
    assert_eq!(b.await, Err(ModbusError::Unsent("pool cleanup".into())), "wartete noch: nie gesendet");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(seen.frames.lock().expect("lock").len(), 1, "die zweite Anfrage ging nie raus");
}

/// Verbindungsfehler im Wortlaut von Node (`connect ECONNREFUSED host:port`): Zähler-Scan-Zeilen, `gx_unreachable`,
/// Gesundheits-Einordnung nach Code (Befund Eigen-Schatten 08.12.).
#[tokio::test]
async fn verbindungsfehler_wie_node() {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    let r = ModbusClient::read_only(ClientOptions::default());
    let req = ReadRequest { host: "127.0.0.1".into(), port, unit_id: 1, fc: 3, address: 0, quantity: 1, timeout_ms: Some(500) };
    let e = r.read(&req).await.expect_err("abgelehnt");
    assert_eq!(e.to_string(), format!("connect ECONNREFUSED 127.0.0.1:{port}"));
}

/// FC 5 (Write Single Coil) wie Node `transport-modbus.js` `mbWriteCoil` (Phoenix EV Charge Control, Coil 400):
/// ein = 0xFF00, aus = 0x0000, die Antwort spiegelt Adresse und Wert; Ausnahme wie bei FC 6.
#[tokio::test]
async fn fc5_spule_ein_aus_mit_echo() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let (port, seen) = fake_gx().await;
    let (_r, w) = ModbusClient::new(ClientOptions::default()).split();
    w.write_coil("127.0.0.1", port, 255, 400, true, Some(1000), None, None).await.expect("ein");
    w.write_coil("127.0.0.1", port, 255, 400, false, Some(1000), None, None).await.expect("aus");
    let frames = seen.frames.lock().expect("lock").clone();
    let got: Vec<(u8, u16, u16)> =
        frames.iter().map(|f| (f[7], u16::from_be_bytes([f[8], f[9]]), u16::from_be_bytes([f[10], f[11]]))).collect();
    assert_eq!(got, vec![(5, 400, 0xff00), (5, 400, 0)]);
    assert!(frames.iter().all(|f| f[6] == 255 && u16::from_be_bytes([f[4], f[5]]) == 6), "{frames:?}");
    let e = w.write_coil("127.0.0.1", port, 255, 2, true, Some(1000), None, None).await.expect_err("Ausnahme");
    assert!(matches!(e, ModbusError::Exception(2)), "{e:?}");
}

/// Gerät, das jede Verbindung nach der ersten Antwort schließt (Befund P1 03-aktoren).
async fn schliesst_nach_antwort() -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let a2 = accepted.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            a2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut head = [0u8; 7];
                if sock.read_exact(&mut head).await.is_err() {
                    return;
                }
                let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
                let mut rest = vec![0u8; len - 1];
                if sock.read_exact(&mut rest).await.is_err() {
                    return;
                }
                let q = u16::from_be_bytes([rest[3], rest[4]]);
                let mut r = vec![head[0], head[1], 0, 0];
                r.extend_from_slice(&(3 + 2 * q).to_be_bytes());
                r.extend_from_slice(&[head[6], rest[0], (2 * q) as u8]);
                r.extend(std::iter::repeat_n(0u8, usize::from(2 * q)));
                let _ = sock.write_all(&r).await;
                // Verbindung schließen (Drop).
            });
        }
    });
    (port, accepted)
}

/// Befund P1 03-aktoren: Schließt das Gerät die Modbus-TCP-Verbindung im Leerlauf, baut der nächste Auftrag neu auf
/// (Node `close`-Handler), statt auf dem toten Socket zu scheitern.
#[tokio::test]
async fn tcp_verbindung_im_leerlauf_vom_geraet_geschlossen_wird_neu_aufgebaut() {
    let (port, accepted) = schliesst_nach_antwort().await;
    let (reader, _w) = ModbusClient::new(ClientOptions::default()).split();
    reader.read(&req(port, 10, 1000)).await.expect("erste Antwort");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    reader.read(&req(port, 11, 1000)).await.expect("zweiter Auftrag nach Leerlauf-Ende");
    assert_eq!(accepted.load(Ordering::SeqCst), 2, "zweite Verbindung");
}

/// AC THOR: Lese- und Schreibclient am selben Gerät teilen über den Geräte-Bus eine Verbindung
/// (das Gerät lässt nur einen Modbus-Teilnehmer zu); ohne den Bus öffnet jeder Client seine eigene.
async fn zaehlendes_geraet() -> (u16, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let accepts = Arc::new(AtomicUsize::new(0));
    let a2 = accepts.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = l.accept().await else { return };
            a2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                loop {
                    let mut head = [0u8; 7];
                    if sock.read_exact(&mut head).await.is_err() {
                        return;
                    }
                    let len = usize::from(u16::from_be_bytes([head[4], head[5]]));
                    let mut body = vec![0u8; len - 1];
                    if sock.read_exact(&mut body).await.is_err() {
                        return;
                    }
                    let resp = if body[0] == 6 {
                        let mut r = head.to_vec();
                        r.extend_from_slice(&body);
                        r
                    } else {
                        let mut r = vec![head[0], head[1], 0, 0, 0, 5, head[6], body[0], 2, 0, 7];
                        r[5] = 5;
                        r
                    };
                    if sock.write_all(&resp).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, accepts)
}

#[tokio::test]
async fn lesen_und_schreiben_am_geraet_teilen_eine_verbindung() {
    let (port, accepts) = zaehlendes_geraet().await;
    let bus = dvhub_io::modbus::SharedBus::default();
    let opts = ClientOptions { device_bus: Some(bus), ..Default::default() };
    let reader = ModbusClient::read_only(ClientOptions { read_only: true, ..opts.clone() });
    let (_r2, writer) = ModbusClient::new(opts).split();
    let rr = ReadRequest { host: "127.0.0.1".into(), port, unit_id: 1, fc: 3, address: 1000, quantity: 1, timeout_ms: Some(500) };
    assert_eq!(reader.read(&rr).await.expect("lesen"), vec![7]);
    writer.write_single("127.0.0.1", port, 1, 1000, 5, Some(500), None, None).await.expect("schreiben");
    assert_eq!(reader.read(&rr).await.expect("lesen"), vec![7]);
    assert_eq!(accepts.load(Ordering::SeqCst), 1, "eine Verbindung für Lesen und Schreiben");
}

#[tokio::test]
async fn ohne_geraete_bus_hat_jeder_client_seine_verbindung() {
    let (port, accepts) = zaehlendes_geraet().await;
    let reader = ModbusClient::read_only(ClientOptions { read_only: true, ..Default::default() });
    let (_r2, writer) = ModbusClient::new(ClientOptions::default()).split();
    let rr = ReadRequest { host: "127.0.0.1".into(), port, unit_id: 1, fc: 3, address: 1000, quantity: 1, timeout_ms: Some(500) };
    reader.read(&rr).await.expect("lesen");
    writer.write_single("127.0.0.1", port, 1, 1000, 5, Some(500), None, None).await.expect("schreiben");
    assert_eq!(accepts.load(Ordering::SeqCst), 2);
}
