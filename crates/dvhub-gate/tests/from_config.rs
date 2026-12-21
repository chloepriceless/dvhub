//! `Policies::from_config` für alle Hersteller-Profile (WUNSCH-P02-3 L2/L3, Abweichung P03-20): jeder Schreibpunkt
//! bekommt eine Richtlinie wie Node `inverterLegacyPolicy`. Punkte mit Merkmalen ohne Rust-Schreib-Semantik („M3“)
//! schreibt nur der Bestandsweg; MQTT-Transport → Zielart MQTT ohne Modbus-Kodierung.

mod common;
use common::*;
use dvhub_config::EffectiveConfig;
use dvhub_gate::{Action, LegacyCall, LegacyFn, Policies};
use dvhub_record::write::{Kind, Outcome, TargetKind};
use serde_json::Value as J;

fn profil(name: &str) -> J {
    let p = format!("{}/../../testdata/hersteller/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(p).expect("Profil")).expect("JSON")
}

fn alle_profile() -> Vec<String> {
    let d = format!("{}/../../testdata/hersteller", env!("CARGO_MANIFEST_DIR"));
    let mut v: Vec<String> = std::fs::read_dir(d)
        .expect("Ordner")
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".json").map(str::to_string))
        .collect();
    v.sort();
    v
}

fn m3(cfg: &EffectiveConfig, path: &str) -> bool {
    cfg.support().write_unsupported.iter().any(|u| u.path == path || u.path.strip_prefix(path).is_some_and(|r| r.starts_with('.')))
}

#[test]
fn jedes_profil_ergibt_ein_vollstaendiges_tor() {
    let mut m3_punkte = Vec::new();
    for name in alle_profile() {
        let prof = profil(&name);
        let cfg = EffectiveConfig::new(prof.clone());
        let pol = Policies::from_config(&cfg).unwrap_or_else(|e| panic!("{name}: {}: {}", e.path, e.msg));
        let mqtt = prof.pointer("/victron/transport").and_then(J::as_str) == Some("mqtt");
        let punkte = prof["controlWrite"].as_object().cloned().unwrap_or_default();
        for (p, w) in punkte.iter().filter(|(k, _)| !dvhub_config::profile_keys::is_comment(k)) {
            let r = pol.get("inverter", p).unwrap_or_else(|| panic!("{name}: {p} fehlt"));
            if mqtt {
                assert_eq!((r.target_kind, r.write.is_none()), (TargetKind::Mqtt, true), "{name}.{p}: MQTT-Ziel");
            } else if m3(&cfg, &format!("controlWrite.{p}")) {
                let wc = r.write.as_ref().expect("Verbindung");
                assert_eq!((wc.address, wc.sunspec.is_none()), (None, true), "{name}.{p}: nur Bestandsweg");
                m3_punkte.push(format!("{name}.{p}"));
            } else {
                assert_eq!(r.target_kind, TargetKind::Modbus);
                let adr = w.get("address").and_then(J::as_u64).map(|a| a as u16);
                assert_eq!(r.write.as_ref().and_then(|x| x.address), adr, "{name}.{p}: Adresse wie im Profil");
            }
        }
    }
    // Belegt, dass der M3-Zweig überhaupt läuft (Deye `workMode` ist M3, siehe dvhub-config `profile_keys`).
    assert!(m3_punkte.iter().any(|p| p.ends_with(".workMode")), "{m3_punkte:?}");
}

#[test]
fn fronius_sungrow_deye_hersteller_ziele_sind_bekannt() {
    for (name, punkte) in [
        ("fronius", &["storCtlMod", "outWRte", "wMaxLimPct", "wMaxLimEna", "chaGriSet"][..]),
        ("sungrow", &["feedInLimitRatio", "feedInLimitEnable", "feedInLimitW"][..]),
        ("deye-hp3", &["workMode"][..]),
    ] {
        let pol = Policies::from_config(&EffectiveConfig::new(profil(name))).expect("Tor");
        for p in punkte {
            assert!(pol.get("inverter", p).is_some(), "{name}.{p}");
        }
    }
}

#[tokio::test]
async fn m3_punkt_nur_ueber_den_bestandsweg() {
    let mut prof = profil("deye-hp3");
    prof["controlWrite"]["workMode"]["host"] = "192.0.2.20".into();
    prof["controlWrite"]["workMode"]["port"] = 502.into();
    let cfg = EffectiveConfig::new(prof);
    assert!(m3(&cfg, "controlWrite.workMode"), "Voraussetzung: workMode ist M3");
    let h = Harness::from_policies(|_| {}, Policies::from_config(&cfg).expect("Tor"));
    let mut op = intent("inverter", "workMode", 2.0, "dv_control");
    op.kind = Kind::Write;
    op.action = Action::Command;
    let r = send(&h.gate, op.clone()).await;
    assert_eq!((r.outcome, r.detail.as_deref()), (dvhub_record::write::Outcome::BlockedGate, Some("encode")), "{r:?}");
    assert!(h.sink.writes().is_empty(), "nie falsch kodiert");
    let call = LegacyCall {
        sink: "inverter".into(),
        func: LegacyFn::WriteSingle,
        host: None,
        port: None,
        unit_id: Some(1),
        address: 142,
        words: vec![2],
        timeout_ms: None,
    };
    let r = h.gate.submit_legacy(op, call, None).await;
    assert_eq!(r.outcome, Outcome::Ok, "{r:?}");
    let w = h.sink.writes().pop().expect("Write");
    assert_eq!((w.wire.host.as_deref(), w.wire.port, w.wire.address), (Some("192.0.2.20"), Some(502), Some(142)));
}
