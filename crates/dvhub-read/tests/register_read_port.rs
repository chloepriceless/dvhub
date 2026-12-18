//! Port `RegisterRead` von `dvhub-read` (Koordinator 08.12.: „vom Modbus-Client aus setzen“).

use dvhub_core::ports::{PortError, RegisterRead, RegisterReadRequest, RegisterTarget};
use dvhub_core::{Ctx, Service};
use dvhub_io::modbus::{ClientOptions, ModbusClient};
use dvhub_read::register_read::RegisterReadPort;
use dvhub_read::victron_gx_devices::SharedReader;
use dvhub_types::FakeClock;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// FC 3/4: Wort = Adresse + i, Unit im Wort 0 nicht; zählt Anfragen und merkt die letzte Unit-ID.
async fn device() -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    let (n, unit) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(999)));
    let (n2, u2) = (n.clone(), unit.clone());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let (n3, u3) = (n2.clone(), u2.clone());
            tokio::spawn(async move {
                let mut h = [0u8; 12];
                while s.read_exact(&mut h).await.is_ok() {
                    n3.fetch_add(1, Ordering::SeqCst);
                    u3.store(usize::from(h[6]), Ordering::SeqCst);
                    let addr = u16::from_be_bytes([h[8], h[9]]);
                    let q = u16::from_be_bytes([h[10], h[11]]);
                    let mut r = h[..8].to_vec();
                    r.push((q * 2) as u8);
                    for i in 0..q {
                        r.extend(addr.wrapping_add(i).to_be_bytes());
                    }
                    let len = (r.len() - 6) as u16;
                    r[4..6].copy_from_slice(&len.to_be_bytes());
                    if s.write_all(&r).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, n, unit)
}

fn ctx(cfg: Value) -> Ctx {
    let mut c = dvhub_core::empty_config("/nicht/da/config.json");
    c.effective_config = cfg;
    Ctx::for_tests(c, Arc::new(FakeClock::new(1_765_000_000_000)), dvhub_core::paths::Paths::for_tests("/tmp/p05-regread"))
}

fn req(fc: u8, address: u16, quantity: u16) -> RegisterReadRequest {
    RegisterReadRequest { target: None, fc, address, quantity, unit_id: None, timeout_ms: Some(500) }
}

#[tokio::test]
async fn lesen_ueber_den_poller_griff() {
    let (port, n, unit) = device().await;
    let c = ctx(json!({"victron": {"host": "127.0.0.1", "port": port, "unitId": 100}}));
    let shared = SharedReader::default();
    let p = RegisterReadPort::new(shared.clone(), c.config.clone());
    assert!(matches!(p.read(req(3, 2600, 2)).await, Err(PortError::Unavailable(_))), "ohne Poller-Griff");
    shared.set(Some(ModbusClient::read_only(ClientOptions { read_only: true, ..Default::default() })));
    assert_eq!(p.read(req(4, 2600, 3)).await, Ok(vec![2600, 2601, 2602]));
    assert_eq!(unit.load(Ordering::SeqCst), 100, "Unit des Geräts");
    let mut r = req(3, 10, 1);
    r.unit_id = Some(7);
    assert_eq!(p.read(r).await, Ok(vec![10]));
    assert_eq!(unit.load(Ordering::SeqCst), 7);
    let before = n.load(Ordering::SeqCst);
    for (bad, code) in [
        (req(6, 1, 1), "invalid_fc"),
        (req(16, 1, 1), "invalid_fc"),
        (req(1, 1, 1), "invalid_fc"),
        (req(3, 1, 0), "invalid_quantity"),
        (req(3, 1, 126), "invalid_quantity"),
    ] {
        match p.read(bad).await {
            Err(PortError::Rejected { code: c, .. }) => assert_eq!(c, code),
            other => panic!("{other:?}"),
        }
    }
    let mut netz = req(3, 1, 1);
    netz.target = Some(RegisterTarget { host: "8.8.8.8".into(), port: 502 });
    assert!(matches!(p.read(netz).await, Err(PortError::Rejected { code, .. }) if code == "host_not_in_rfc1918"));
    assert_eq!(n.load(Ordering::SeqCst), before, "abgelehnte Anfragen erreichen das Gerät nie");
    // Fremdes, nicht eingetragenes Heimnetz-Ziel über den eigenen Client (Node `scanTransport`).
    let c2 = ctx(json!({"victron": {"host": "10.9.9.9"}, "scan": {"host": ""}}));
    let p2 = RegisterReadPort::new(SharedReader::default(), c2.config.clone());
    let mut ok = req(3, 40, 2);
    ok.target = Some(RegisterTarget { host: "127.0.0.1".into(), port });
    ok.unit_id = Some(1);
    assert_eq!(p2.read(ok).await, Ok(vec![40, 41]));
}

#[tokio::test]
async fn poll_dienst_setzt_den_port() {
    let c = ctx(json!({"manufacturer": "victron", "victron": {"host": "127.0.0.1", "port": 9, "unitId": 100}}));
    assert!(matches!(c.ports.register_read.get().read(req(3, 1, 1)).await, Err(PortError::NotYet(_))));
    let svc = Arc::new(dvhub_read::poller_service::PollerService::new(SharedReader::default()));
    svc.clone().start(c.clone()).await.expect("start");
    let r = c.ports.register_read.get().read(req(3, 1, 1)).await;
    assert!(!matches!(r, Err(PortError::NotYet(_))), "Port nicht gesetzt: {r:?}");
}

/// Node `transport.dropConnections()`: Sitzungen des Poll-Griffs verwerfen, Zahl zurück; der
/// nächste Lesezugriff baut neu auf. Ohne Modbus-Griff (MQTT, nicht gestartet) `None` wie Node ohne die Funktion.
#[tokio::test]
async fn sitzungen_verwerfen() {
    let (port, _n, _unit) = device().await;
    let c = ctx(json!({"victron": {"host": "127.0.0.1", "port": port, "unitId": 1}}));
    let shared = SharedReader::default();
    let p = RegisterReadPort::new(shared.clone(), c.config.clone());
    assert_eq!(p.drop_connections(), None, "ohne Poller-Griff");
    shared.set(Some(ModbusClient::read_only(ClientOptions { read_only: true, ..Default::default() })));
    assert_eq!(p.drop_connections(), Some(0), "noch keine Sitzung");
    assert_eq!(p.read(req(3, 5, 1)).await, Ok(vec![5]));
    assert_eq!(p.drop_connections(), Some(1));
    assert_eq!(p.drop_connections(), Some(0), "schon verworfen");
    assert_eq!(p.read(req(3, 6, 1)).await, Ok(vec![6]), "Neuaufbau beim nächsten Lesen");
    assert_eq!(p.drop_connections(), Some(1));
    // Über den Kern-Port: `dvhub-watch` ruft `ctx.ports.register_read.get().drop_connections()`.
    let port: std::sync::Arc<dyn dvhub_core::ports::RegisterRead> = std::sync::Arc::new(p);
    assert_eq!(port.drop_connections(), Some(0), "über den Port, nicht die Vorgabe None");
}

/// (Entscheidung Koordinator): der zweite Sungrow-WR liest über `target` =
/// `sungrow.secondInverter.host`. Node liest ihn über einen eigenen Transport (`ctx.sungrowSlaveTransport`) mit
/// `resolveSecondInverter(cfg)` – Ziele wörtlich aus Node 22 (`host` getrimmt, leer = kein zweiter WR).
#[tokio::test]
async fn zweiter_sungrow_wr_ist_erlaubtes_ziel_wie_node() {
    let (port, _n, unit) = device().await;
    // Node: {host:"  127.0.0.1  "} → host "127.0.0.1", enabled true.
    let c = ctx(json!({"manufacturer": "sungrow", "victron": {"host": "10.9.9.9"},
        "sungrow": {"secondInverter": {"host": "  127.0.0.1  ", "unitId": 3}}}));
    let p = RegisterReadPort::new(SharedReader::default(), c.config.clone());
    let mut r = req(4, 5214, 2);
    r.target = Some(RegisterTarget { host: "127.0.0.1".into(), port });
    r.unit_id = Some(3);
    assert_eq!(p.read(r).await, Ok(vec![5214, 5215]), "Slave-Ziel muss erlaubt sein");
    assert_eq!(unit.load(Ordering::SeqCst), 3);
}

/// Ein Lesen am eigenen Gerät (Host der Config, auch als Name) läuft über den Poller-Griff und wird nicht als fremdes
/// Ziel abgewiesen (Befund dd74c4d1b P1).
#[tokio::test]
async fn lesen_am_eigenen_host_namen_nimmt_den_poller_griff() {
    let c = ctx(json!({"victron": {"host": "gx.example", "port": 1502, "unitId": 100}}));
    let p = RegisterReadPort::new(SharedReader::default(), c.config.clone());
    let mut r = req(3, 2600, 1);
    r.target = Some(RegisterTarget { host: "GX.example".into(), port: 1502 });
    assert!(matches!(p.read(r.clone()).await, Err(PortError::Unavailable(_))), "eigenes Gerät: kein Poller-Griff statt Abweisung");
    r.target = Some(RegisterTarget { host: "gx.example".into(), port: 502 });
    assert!(matches!(p.read(r).await, Err(PortError::Rejected { code, .. }) if code == "host_not_in_rfc1918"), "anderer Port bleibt fremd");
}

/// Befund P1 18-lesen-sungrow: der zweite WR darf ein Name sein (Node löst ihn auf); nur genau dieses Ziel.
#[tokio::test]
async fn zweiter_sungrow_wr_als_hostname() {
    let c = ctx(json!({"manufacturer": "sungrow", "victron": {"host": "10.9.9.9"},
        "sungrow": {"secondInverter": {"host": " wr2.invalid ", "port": 1503}}}));
    let p = RegisterReadPort::new(SharedReader::default(), c.config.clone());
    let mut r = req(4, 5214, 2);
    r.target = Some(RegisterTarget { host: "wr2.invalid".into(), port: 1503 });
    let got = p.read(r.clone()).await;
    assert!(matches!(got, Err(PortError::Unavailable(_) | PortError::Timeout)), "Namen auflösen statt abweisen: {got:?}");
    for (host, port) in [("wr2.invalid", 502), ("wr3.invalid", 1503)] {
        r.target = Some(RegisterTarget { host: host.into(), port });
        assert!(matches!(p.read(r.clone()).await, Err(PortError::Rejected { code, .. }) if code == "host_not_in_rfc1918"), "{host}:{port}");
    }
}

/// Befund P2 03-aktoren: Bei Transport MQTT liest der installierte Port einen Punkt nach dem Write zurück
/// (Schreibprüfung, Entladewächter); vorher meldete er „nicht unterstützt“ und die Prüfung entfiel.
#[tokio::test]
async fn mqtt_punktlesung_nach_dem_write() {
    use dvhub_io::mqtt::{MqttTransport, TransportConfig, system_time_source};
    use dvhub_read::transport::MqttShared;
    use std::time::Duration;
    let c = ctx(json!({"victron": {"host": "127.0.0.1", "transport": "mqtt"}}));
    let ohne = RegisterReadPort::new(SharedReader::default(), c.config.clone());
    assert!(!ohne.supports_point_read());
    assert!(matches!(ohne.read_point_since("soc", 0).await, Err(PortError::Unavailable(_))), "ohne Transport kein Wert");

    let shared = Arc::new(MqttShared::default());
    let p = RegisterReadPort::new(SharedReader::default(), c.config.clone()).with_mqtt(shared.clone());
    assert!(!p.supports_point_read(), "kein Transport gestartet");
    assert!(matches!(p.read_point_since("soc", 0).await, Err(PortError::Unavailable(_))));

    let victron = json!({"host": "127.0.0.1", "transport": "mqtt", "mqtt": {"portalId": "c0619ab1", "broker": "mqtt://127.0.0.1:1"}});
    let cfg = TransportConfig::from_victron(&victron, None, None);
    let t = MqttTransport::with_read_wait(cfg.clone(), system_time_source(), None, Duration::from_millis(50));
    *shared.transport.lock().expect("lock") = Some((cfg, t.clone(), tokio::spawn(async {})));
    assert!(p.supports_point_read());
    // Noch kein Wert: Fehler wie Node.
    let e = p.read_point_since("soc", 0).await.expect_err("noch kein Wert");
    assert_eq!(e, PortError::Other("Kein Nach-Write-Wert empfangen für: soc".into()));
    // Wert kommt an (GX-Ersatz): wer nach dem Write fragt, bekommt ihn; wer nach „später“ fragt, nicht.
    let before = chrono_free_now_ms();
    t.on_message("N/c0619ab1/system/0/Dc/Battery/Soc", br#"{"value":55.5}"#, false);
    assert_eq!(p.read_point_since("soc", before - 1000).await, Ok(55.5));
    assert!(p.read_point_since("soc", before + 600_000).await.is_err(), "Wert von vor dem Write zählt nicht");
    assert!(p.read_point_since("gibtsnicht", 0).await.is_err());
}

fn chrono_free_now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("Uhr").as_millis() as i64
}

/// Ein Hostname, der nur auf Loopback/Heimnetz zeigt, wird gelesen (Node liest und schreibt über
/// denselben Namen); ein Name, der sich nicht auflösen lässt, bleibt abgewiesen.
#[tokio::test]
async fn hostname_im_heimnetz_wird_gelesen() {
    let (port, _n, _unit) = device().await;
    let c = ctx(json!({"victron": {"host": "10.9.9.9"}}));
    let p = RegisterReadPort::new(SharedReader::default(), c.config.clone());
    let mut r = req(3, 100, 1);
    r.target = Some(RegisterTarget { host: "localhost".into(), port });
    assert_eq!(p.read(r.clone()).await, Ok(vec![100]));
    r.target = Some(RegisterTarget { host: "gibt-es-nicht.invalid".into(), port });
    assert!(matches!(p.read(r).await, Err(PortError::Rejected { code, .. }) if code == "host_not_in_rfc1918"));
}
