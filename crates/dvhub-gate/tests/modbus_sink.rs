//! Ganze Kette Tor → ModbusSink → Fake-GX: Not-Halt verwirft einen schon eingereihten Write,
//! die Neutralisierung (Freigabe-Literal 2707 = 1) erreicht das Gerät, danach kommt kein Schreibrahmen
//! mehr an. Bis 20.11.2026 lief der Test über den Netz-Sollwert 2716 → 0 W; der wird seit E14a/H-3 im
//! Not-Halt nie geschrieben (P1 T1, G1).

mod common;
use common::*;
use dvhub_gate::modbus_sink::ModbusSink;
use dvhub_gate::{Gate, Settings};
use dvhub_io::modbus::{ClientOptions, ModbusClient};
use dvhub_record::write::{Impl, Mode, Outcome};
use dvhub_types::FakeClock;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn gx(delay_ms: u64, frames: Arc<Mutex<Vec<Vec<u8>>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = l.local_addr().expect("addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            let frames = frames.clone();
            tokio::spawn(async move {
                loop {
                    let mut h = [0u8; 7];
                    if s.read_exact(&mut h).await.is_err() {
                        return;
                    }
                    let len = usize::from(u16::from_be_bytes([h[4], h[5]]));
                    let mut rest = vec![0u8; len - 1];
                    if s.read_exact(&mut rest).await.is_err() {
                        return;
                    }
                    let mut f = h.to_vec();
                    f.extend_from_slice(&rest);
                    frames.lock().expect("lock").push(f.clone());
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    let fc = f[7];
                    let r = if fc == 3 || fc == 4 {
                        let q = u16::from_be_bytes([f[10], f[11]]);
                        let mut r = vec![f[0], f[1], 0, 0];
                        r.extend_from_slice(&(3 + 2 * q).to_be_bytes());
                        r.extend_from_slice(&[f[6], fc, (2 * q) as u8]);
                        for _ in 0..q {
                            r.extend_from_slice(&0xfc18u16.to_be_bytes());
                        }
                        r
                    } else {
                        let mut a = f[..12].to_vec();
                        a[4] = 0;
                        a[5] = 6;
                        a
                    };
                    if s.write_all(&r).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    port
}

#[tokio::test]
async fn not_halt_ueber_echten_transport() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let frames = Arc::new(Mutex::new(Vec::new()));
    let port = gx(80, frames.clone()).await;
    let mut pol = victron_policies();
    // Ziel auf den Fake-GX umbiegen
    for p in ["feedExcessDcPv", "maxDischargeW"] {
        let mut x = pol.get("inverter", p).cloned().expect("pol");
        if let Some(w) = x.write.as_mut() {
            w.conn.host = Some("127.0.0.1".into());
            w.conn.port = Some(port);
        }
        pol.insert("inverter", p, x);
    }
    let (reader, writer) = ModbusClient::new(ClientOptions::default()).split();
    let sink = ModbusSink::new(writer, reader.clone(), Default::default());
    let out = Arc::new(Collect::default());
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let gate = Arc::new(Gate::new(sink, FakeClock::new(1), out.clone(), settings, pol));
    gate.set_release("inverter", dvhub_gate::ReleaseState::Open);
    // 1) DV-Sperre 2707 = 0 geht raus (DVhub besitzt das Ziel).
    assert_eq!(send(&gate, intent("inverter", "feedExcessDcPv", 0.0, "dv_forced_off")).await.outcome, Outcome::Ok);
    // 2) Verbindung beschäftigen, dann einen neuen Sollwert einreihen lassen …
    let busy = reader.start_read(&dvhub_io::modbus::ReadRequest {
        host: "127.0.0.1".into(),
        port,
        unit_id: 100,
        fc: 4,
        address: 843,
        quantity: 1,
        timeout_ms: Some(2000),
    });
    let g = gate.clone();
    let pending = tokio::spawn(async move { send(&g, intent("inverter", "maxDischargeW", 0.0, "peak_shaving")).await.outcome });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    // 3) … und jetzt Not-Halt. Der eingereihte 2704-Write darf nie ankommen.
    let g2 = gate.clone();
    let halt = tokio::spawn(async move { g2.enter_halt("api", tick(1)).await });
    let _ = busy.await;
    let o = pending.await.expect("join");
    assert_eq!(o, Outcome::Error, "eingereihter Write verworfen (nicht gesendet)");
    let r = halt.await.expect("join");
    let dv = r.results.iter().find(|x| x.point == "feedExcessDcPv").expect("2707");
    assert_eq!(dv.outcome, Outcome::Ok, "{dv:?}");
    // 4) Danach nichts mehr.
    assert_eq!(send(&gate, intent("inverter", "feedExcessDcPv", 0.0, "dv_forced_off")).await.outcome, Outcome::BlockedNothalt);
    let writes: Vec<Vec<u8>> = frames.lock().expect("lock").iter().filter(|f| matches!(f[7], 5 | 6 | 15 | 16)).cloned().collect();
    let addrs: Vec<u16> = writes.iter().map(|f| u16::from_be_bytes([f[8], f[9]])).collect();
    assert_eq!(addrs, vec![2707, 2707], "nur die Sperre und ihre Freigabe: {addrs:?}");
    assert_eq!(&writes[1][10..12], &[0, 1], "Freigabe-Literal 2707 = 1");
}

/// P03-Nachzug Legacy: der schon kodierte Aufruf geht über den echten Transport als FC 6 an Adresse/Wert des Aufrufs;
/// ohne Wort wird nichts gesendet (Node `modbus write multiple: empty values`).
#[tokio::test]
async fn legacy_ueber_echten_transport() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let frames = Arc::new(Mutex::new(Vec::new()));
    let port = gx(0, frames.clone()).await;
    let (reader, writer) = ModbusClient::new(ClientOptions::default()).split();
    let sink = ModbusSink::new(writer, reader, Default::default());
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let gate = Gate::new(sink, FakeClock::new(1), Arc::new(Collect::default()), settings, dvhub_gate::sungrow_policies());
    gate.set_release(dvhub_gate::SUNGROW_MASTER, dvhub_gate::ReleaseState::Open);
    let call = |words: Vec<u16>| dvhub_gate::LegacyCall {
        sink: dvhub_gate::SUNGROW_MASTER.into(),
        func: dvhub_gate::LegacyFn::WriteSingle,
        host: Some("127.0.0.1".into()),
        port: Some(port),
        unit_id: Some(1),
        address: 13050,
        words,
        timeout_ms: Some(2000),
    };
    let op = intent(dvhub_gate::SUNGROW_MASTER, "emsCmd", 204.0, "sungrow-ems");
    let r = gate.submit_legacy(op.clone(), call(vec![204]), None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let r = gate.submit_legacy(op, call(vec![]), None).await;
    assert_eq!((r.outcome, r.delivery), (Outcome::Error, Some(dvhub_gate::Delivery::NotSent)), "{r:?}");
    let writes: Vec<Vec<u8>> = frames.lock().expect("lock").iter().filter(|f| matches!(f[7], 6 | 16)).cloned().collect();
    assert_eq!(writes.len(), 1, "nur der eine Write");
    assert_eq!(
        (writes[0][7], u16::from_be_bytes([writes[0][8], writes[0][9]]), u16::from_be_bytes([writes[0][10], writes[0][11]])),
        (6, 13050, 204)
    );
}

/// WUNSCH-P06-8: Akku-Aktuator wie P06 – Richtlinien, Freigabe, Roh-Write ohne Host an das Gerät des Pollers
/// (`with_endpoint`), Not-Halt nur mit Lauf und Regel, Senkenfehler als `error` (Node `unwrapLegacyWrite`).
#[tokio::test]
async fn akku_aktuator_ueber_echten_transport() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let frames = Arc::new(Mutex::new(Vec::new()));
    let port = gx(0, frames.clone()).await;
    let (reader, writer) = ModbusClient::new(ClientOptions::default()).split();
    let ep: dvhub_gate::modbus_sink::Endpoint = Arc::new(move || {
        Some(dvhub_config::profile::Conn { host: Some("127.0.0.1".into()), port: Some(port), unit_id: Some(247), timeout_ms: Some(2000) })
    });
    let sink = Arc::new(ModbusSink::new(writer, reader, Default::default()).with_endpoint(ep));
    let router = dvhub_gate::sinks::SinkRouter::new();
    router.attach("battery-x", sink).expect("attach");
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let gate = Gate::new(router, FakeClock::new(1), Arc::new(Collect::default()), settings, dvhub_gate::Policies::default());
    let pol = dvhub_gate::PointPolicy::from_core(
        dvhub_gate::PolicyCore {
            class: dvhub_gate::TargetClass::BatteryGrid,
            resource: "batteryControl",
            unit: None,
            neutral: dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None },
        },
        dvhub_record::write::TargetKind::Modbus,
        None,
        0.0,
        false,
        dvhub_gate::DEFAULT_ORDER,
    );
    gate.set_device_policies("battery-x", [("reg1".to_string(), pol)].into_iter().collect()).await.expect("Richtlinien");
    gate.set_release("battery-x", dvhub_gate::ReleaseState::Open);
    let call = |address: u16, words: Vec<u16>, func| dvhub_gate::LegacyCall {
        sink: "battery-x".into(),
        func,
        host: None,
        port: None,
        unit_id: None,
        address: address.into(),
        words,
        timeout_ms: None,
    };
    let op = |a: dvhub_gate::Action| {
        let mut o = intent("battery-x", "reg1", 1.0, "battery_actuator");
        o.action = a;
        o
    };
    // Write ohne Host → Gerät des Pollers, FC 16, Unit aus dem Endpunkt.
    let r =
        gate.submit_legacy(op(dvhub_gate::Action::Command), call(47511, vec![0, 0xF830], dvhub_gate::LegacyFn::WriteRegisters), None).await;
    assert_eq!((r.outcome, r.error.as_deref()), (Outcome::Ok, None), "{r:?}");
    // Not-Halt: ohne Lauf gesperrt, mit Lauf + Regel genau die Rücknahme.
    gate.enter_halt("api", tick(1)).await;
    let back = call(47511, vec![0, 0], dvhub_gate::LegacyFn::WriteRegisters);
    let r = gate.submit_legacy(op(dvhub_gate::Action::HaltNeutralize), back.clone(), None).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt, "{r:?}");
    let run = gate.admit_legacy_run("battery-x", Some("battery_actuator_release")).expect("Lauf");
    let r = gate.submit_legacy(op(dvhub_gate::Action::HaltNeutralize), back, Some(&run)).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let r = gate.submit_legacy(op(dvhub_gate::Action::Command), call(47511, vec![1], dvhub_gate::LegacyFn::WriteSingle), Some(&run)).await;
    assert_eq!(r.outcome, Outcome::BlockedNothalt, "Befehl auch im Lauf gesperrt");
    let w: Vec<Vec<u8>> = frames.lock().expect("lock").iter().filter(|f| matches!(f[7], 6 | 16)).cloned().collect();
    assert_eq!(w.len(), 2, "Write + Rücknahme");
    assert!(w.iter().all(|f| f[6] == 247 && f[7] == 16 && u16::from_be_bytes([f[8], f[9]]) == 47511), "{w:?}");
}

/// WUNSCH-P08-1: Spule (FC 5) über den Roh-Register-Weg an die Wallbox-Senke – Node `phoenix.js` `mbWriteCoil`
/// (Coil 400 „Ladevorgang freigeben“). Wort 1 = ein (0xFF00 auf dem Draht), 0 = aus; Not-Halt sperrt den Befehl.
#[tokio::test]
async fn spule_fc5_ueber_echten_transport() {
    if dvhub_io::guard::is_read_only() {
        return;
    }
    let frames = Arc::new(Mutex::new(Vec::new()));
    let port = gx(0, frames.clone()).await;
    let (reader, writer) = ModbusClient::new(ClientOptions::default()).split();
    let ep: dvhub_gate::modbus_sink::Endpoint = Arc::new(move || {
        Some(dvhub_config::profile::Conn { host: Some("127.0.0.1".into()), port: Some(port), unit_id: Some(255), timeout_ms: Some(2000) })
    });
    let router = dvhub_gate::sinks::SinkRouter::new();
    router.attach("wallbox", Arc::new(ModbusSink::new(writer, reader, Default::default()).with_endpoint(ep))).expect("attach");
    let settings = Settings {
        implementation: Impl::Rust,
        mode: Mode::Live,
        read_only: false,
        released: all_classes(),
        state_path: None,
        config_rev: None,
        license_pro: true,
    };
    let gate = Gate::new(router, FakeClock::new(1), Arc::new(Collect::default()), settings, dvhub_gate::Policies::default());
    let pol = dvhub_gate::PointPolicy::from_core(
        dvhub_gate::PolicyCore {
            class: dvhub_gate::TargetClass::Wallbox,
            resource: "wallboxCurrent",
            unit: None,
            neutral: dvhub_gate::NeutralPolicy::RestoreBefore { fallback: None },
        },
        dvhub_record::write::TargetKind::Modbus,
        None,
        0.0,
        false,
        dvhub_gate::DEFAULT_ORDER,
    );
    gate.set_device_policies("wallbox", [("coil400".to_string(), pol)].into_iter().collect()).await.expect("Richtlinien");
    gate.set_release("wallbox", dvhub_gate::ReleaseState::Open);
    let call = |on: u16| dvhub_gate::LegacyCall {
        sink: "wallbox".into(),
        func: dvhub_gate::LegacyFn::WriteCoil,
        host: None,
        port: None,
        unit_id: None,
        address: 400,
        words: vec![on],
        timeout_ms: None,
    };
    let op = || intent("wallbox", "coil400", 1.0, "wallbox:phoenix");
    for on in [1, 0] {
        let r = gate.submit_legacy(op(), call(on), None).await;
        assert_eq!((r.outcome, r.error.as_deref()), (Outcome::Ok, None), "{r:?}");
    }
    gate.enter_halt("api", tick(1)).await;
    assert_eq!(gate.submit_legacy(op(), call(1), None).await.outcome, Outcome::BlockedNothalt);
    let w: Vec<(u8, u16, u16)> =
        frames.lock().expect("lock").iter().map(|f| (f[7], u16::from_be_bytes([f[8], f[9]]), u16::from_be_bytes([f[10], f[11]]))).collect();
    assert_eq!(w, vec![(5, 400, 0xff00), (5, 400, 0)]);
    assert_eq!(dvhub_gate::LegacyFn::WriteCoil.fc(), Some(5));
    assert_eq!(dvhub_gate::LegacyFn::from_node_name("mbWriteCoil"), Some(dvhub_gate::LegacyFn::WriteCoil));
}
