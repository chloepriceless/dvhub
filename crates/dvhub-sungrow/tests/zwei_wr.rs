//! Befunde 18-lesen-sungrow zu zwei Wechselrichtern: Ergebnis des Slave bei Not-Halt und Freigabe, Zielwechsel mitten im
//! Befehl, Freigabe ohne zweiten WR.

mod common;

use common::*;
use dvhub_gate::SinkError;
use dvhub_sungrow::sungrow::ems::Conn;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const STOP: u16 = 0xCC;
const FREMD: &str = "192.168.1.77";

fn conn(host: &str) -> Conn {
    Conn { host: host.into(), port: 502, unit_id: 1, timeout_ms: None }
}

/// Zwei WR im Split, Ziel des Slave umschaltbar.
fn rig_ziel(ziel: &Arc<Mutex<Option<Conn>>>) -> Rig {
    let base = rig(Opt::split());
    let (cfg, state) = (base.env.cfg.lock().expect("cfg").clone(), base.env.state.lock().expect("state").clone());
    let z = ziel.clone();
    build_with(cfg, state, Some(sungrow_image()), sungrow_image(), false, move |d| {
        d.mono_origin = d.mono_origin.checked_sub(std::time::Duration::from_millis(T0 as u64)).unwrap_or(d.mono_origin);
        if d.is_slave {
            let z = z.clone();
            d.conn_override = Some(Arc::new(move || z.lock().expect("ziel").clone()));
        }
    })
}

fn writes(r: &Rig, host: &str) -> Vec<(u16, u16)> {
    r.bus.with(host, |d| d.writes.iter().map(|w| (w.1, w.2[0])).collect())
}

#[tokio::test]
async fn not_halt_meldet_gescheiterte_ruecknahme_des_slave() {
    let r = rig(Opt::split());
    setpoint(&r, -3000.0, "rule:abend").await;
    let slave = r.slave.clone().expect("slave");
    assert!(slave.owns_control() && r.ems.owns_control());
    r.bus.with(SLAVE_HOST, |d| d.fail_read_at = Some(MODE));
    r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
    r.env.set_state(&["ctrl", "pausedAt"], json!(123));
    let out = r.ems.emergency_stop().await;
    assert_eq!(out["ok"], false, "{out}");
    assert!(out["error"].as_str().is_some_and(|e| e.starts_with("Slave: ")), "{out}");
    assert_eq!(out["slave"]["ok"], false);
    // Der Master ist trotzdem zurückgenommen, der Slave gilt weiter als DVhubs Betrieb.
    assert_eq!((dev_regs(&r, MASTER_HOST).0, dev_regs(&r, MASTER_HOST).1), (0, STOP));
    assert!(!r.ems.owns_control() && slave.owns_control());
}

#[tokio::test]
async fn zielwechsel_mitten_im_befehl_schreibt_nichts_auf_den_neuen_wr() {
    let ziel = Arc::new(Mutex::new(Some(conn(SLAVE_HOST))));
    let r = rig_ziel(&ziel);
    r.bus.add(FREMD, MockDev::new("F", sungrow_image()));
    let z = ziel.clone();
    *r.bus.on_write.lock().expect("hook") = Some(Box::new(move |e: &str| {
        if e.starts_with(&format!("S:{POWER}=")) {
            *z.lock().expect("ziel") = Some(conn(FREMD));
        }
    }));
    setpoint(&r, -3000.0, "rule:abend").await;
    assert_eq!(writes(&r, SLAVE_HOST).iter().map(|w| w.0).collect::<Vec<_>>(), [POWER], "{:?}", r.bus.log());
    assert_eq!(writes(&r, FREMD), [], "nie auf den ungeprüften WR");
}

#[tokio::test]
async fn slave_ohne_ziel_schreibt_nie_auf_den_master() {
    let ziel: Arc<Mutex<Option<Conn>>> = Arc::default();
    let r = rig_ziel(&ziel);
    let out = r.ems.force_release("manual_release", None).await;
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(writes(&r, MASTER_HOST), [(CMD, STOP), (MODE, 0)], "0xCC genau einmal");
    let s = r.slave.clone().expect("slave");
    let d = dvhub_sungrow::sungrow::Decision::stop("test");
    assert_eq!(s.apply_direct_command(&d, None).await["ok"], false);
    assert_eq!(writes(&r, MASTER_HOST).len(), 2);
}

#[tokio::test]
async fn freigabe_meldet_fehler_des_nicht_gefuehrten_slave() {
    let r = rig(Opt::split());
    fail(&r, SLAVE_HOST, CMD, SinkError::Unknown("modbus timeout".into()));
    let out = r.ems.force_release("manual_release", None).await;
    assert_eq!(out["ok"], false, "{out}");
    assert_ne!(out["pending"], Value::Bool(true), "kein eigener Betrieb, keine Wiederholung");
    assert!(out["error"].as_str().is_some_and(|e| e.starts_with("Slave: ")), "{out}");
    assert_eq!(dev_regs(&r, MASTER_HOST).1, STOP);
}

/// Auch die Freigabe außerhalb des Not-Halts (Dienstende, Abschalten der Steuerung) meldet einen gescheiterten Slave.
#[tokio::test]
async fn ruecknahme_meldet_gescheiterten_slave() {
    for grund in ["disabled", "shutdown"] {
        let r = rig(Opt::split());
        setpoint(&r, -3000.0, "rule:abend").await;
        r.bus.with(SLAVE_HOST, |d| d.fail_read_at = Some(MODE));
        let out = r.ems.release_control(grund).await;
        assert_eq!(out["ok"], false, "{grund}: {out}");
        assert!(out["error"].as_str().is_some_and(|e| e.starts_with("Slave: ")), "{out}");
        assert_eq!(dev_regs(&r, MASTER_HOST).1, STOP, "Master trotzdem zurückgenommen");
    }
}

/// Gescheiterte Rücknahme (Entscheidung 21.12.2026): die Wiederholung schreibt nur am noch besessenen Gerät und nur den
/// Abschaltbefehl; danach kommt nichts mehr.
#[tokio::test]
async fn wiederholung_der_ruecknahme_nur_am_noch_besessenen_wr() {
    for seite in [SLAVE_HOST, MASTER_HOST] {
        let r = rig(Opt::split());
        setpoint(&r, -3000.0, "rule:abend").await;
        assert_eq!(r.ems.emergency_stop_retry().await["reason"], "not_halted");
        for a in [MODE, CMD] {
            r.bus.with(seite, |d| d.fail_write.insert(a, SinkError::Unknown("modbus timeout".into())));
        }
        r.env.set_state(&["ctrl", "discretionaryWritesPaused"], json!(true));
        r.env.set_state(&["ctrl", "pausedAt"], json!(123));
        assert_eq!(r.ems.emergency_stop().await["ok"], false);
        let andere = if seite == SLAVE_HOST { MASTER_HOST } else { SLAVE_HOST };
        r.bus.with(SLAVE_HOST, |d| d.writes.clear());
        r.bus.with(MASTER_HOST, |d| d.writes.clear());
        assert_eq!(r.ems.emergency_stop_retry().await["ok"], false);
        r.bus.with(seite, |d| d.fail_write.clear());
        let out = r.ems.emergency_stop_retry().await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(dev_regs(&r, seite).1, STOP);
        assert!(!r.ems.owns_control() && !r.slave.as_ref().expect("slave").owns_control());
        let n = writes(&r, seite);
        assert!(n.iter().all(|w| [(CMD, STOP), (MODE, 0)].contains(w)), "{n:?}");
        assert_eq!(writes(&r, andere), [], "der schon zurückgesetzte WR bleibt unberührt");
        r.ems.emergency_stop_retry().await;
        assert_eq!(writes(&r, seite), n, "nach Erfolg kein weiterer Write");
    }
}
