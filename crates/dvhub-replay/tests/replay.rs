//! Replay-Gerüst: Aufzeichnung aus Node-Vektoren (prod-ähnlich) → Poll-Zustand wie Node, Absicht,
//! Not-Halt, Absicht danach blockiert. Die Datei testdata/replay/mini.ndjson ist das CLI-Beispiel.

use dvhub_record::input::{InputEvent, InputPayload, SchemaTag};
use dvhub_record::write::{Impl, Loop, Outcome};
use serde_json::json;

fn inp(seq: u64, ts: i64, p: InputPayload) -> InputEvent {
    InputEvent { schema: SchemaTag::V1, implementation: Impl::Node, ts_ms: ts, seq, payload: p }
}

pub fn mini() -> Vec<InputEvent> {
    let d: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/vectors/poll_cycles.json")).expect("json");
    let sc = &d["scenarios"][0];
    let t0 = sc["cycles"][0]["now"].as_i64().expect("now");
    let mut v = vec![
        inp(0, t0, InputPayload::StateFile { name: "control_state.json".into(), content: None, error: None }),
        inp(1, t0, InputPayload::ConfigRev { rev: "sha256:test".into(), redacted: Some(sc["effectiveConfig"].clone()) }),
    ];
    let mut seq = 2;
    for (ti, c) in sc["cycles"].as_array().expect("c").iter().take(3).enumerate() {
        let ts = c["now"].as_i64().expect("now");
        for r in c["requests"].as_array().expect("r") {
            v.push(inp(
                seq,
                ts,
                InputPayload::ModbusRead {
                    device: "victron-gx".into(),
                    host: "127.0.0.1".into(),
                    port: 502,
                    unit_id: r["unitId"].as_u64().unwrap_or(0) as u8,
                    fc: r["fc"].as_u64().unwrap_or(0) as u8,
                    address: r["address"].as_u64().unwrap_or(0) as u16,
                    quantity: r["quantity"].as_u64().unwrap_or(0) as u16,
                    words: serde_json::from_value(r["words"].clone()).ok(),
                    error: r["error"].as_str().map(str::to_string),
                    latency_ms: 3.0,
                },
            ));
            seq += 1;
        }
        v.push(inp(seq, ts, InputPayload::Tick { loop_: Loop::Poll, tick_seq: ti as u64 }));
        seq += 1;
    }
    let ts = 1_762_780_010_000;
    v.push(inp(
        seq,
        ts,
        InputPayload::Event {
            source: "control".into(),
            name: "intent".into(),
            data: json!({"device":"inverter","point":"gridSetpointW","value":-800.0,"source":"rule:r1"}),
        },
    ));
    v.push(inp(seq + 1, ts + 1, InputPayload::Event { source: "control".into(), name: "emergency_stop".into(), data: json!({}) }));
    v.push(inp(
        seq + 2,
        ts + 2,
        InputPayload::Event {
            source: "control".into(),
            name: "intent".into(),
            data: json!({"device":"inverter","point":"gridSetpointW","value":-40.0,"source":"negative_price_protection"}),
        },
    ));
    v
}

#[tokio::test]
async fn replay_poll_absicht_not_halt() {
    let inputs = mini();
    // Beispieldatei für die Kommandozeile aktuell halten.
    let lines: String = inputs.iter().map(|e| dvhub_record::to_line(e).expect("ser") + "\n").collect();
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/replay/mini.ndjson");
    assert_eq!(std::fs::read_to_string(&p).unwrap_or_default(), lines, "testdata/replay/mini.ndjson veraltet: DVHUB_REGEN=1");
    let d: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/vectors/poll_cycles.json")).expect("json");
    let node_total = d["scenarios"][0]["cycles"][2]["meter"]["grid_total_w"].as_f64();
    let (rep, evs) = dvhub_replay::replay(inputs).await.expect("replay");
    assert_eq!(rep.poll_ticks, 3);
    assert_eq!(rep.unanswered_reads, 0, "jede Lesung kam aus der Aufzeichnung");
    assert_eq!(rep.last_grid_total_w, node_total, "Zählerstand nach Takt 3 wie Node");
    let outcomes: Vec<Outcome> =
        evs.iter().filter(|e| e.layer == dvhub_record::write::Layer::Semantic && e.point == "gridSetpointW").map(|e| e.outcome).collect();
    // Seit 20.11.2026 (P1 T1, E14a/H-3): der Netz-Sollwert wird im Not-Halt nie neutralisiert – auch nicht
    // auf 0 W. Vorher: [Ok, Ok, BlockedNothalt] und 2 Draht-Writes.
    assert_eq!(
        outcomes,
        vec![Outcome::Ok, Outcome::SkippedNotOwned, Outcome::BlockedNothalt],
        "Absicht, Netz-Sollwert bleibt im Not-Halt, danach blockiert"
    );
    assert_eq!(rep.wire_ops, 1, "nur die Absicht ging auf den Draht");
}

#[test]
fn beispieldatei_erzeugen() {
    if std::env::var("DVHUB_REGEN").as_deref() == Ok("1") {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testdata/replay/mini.ndjson");
        std::fs::create_dir_all(p.parent().expect("dir")).expect("mkdir");
        let lines: String = mini().iter().map(|e| dvhub_record::to_line(e).expect("ser") + "\n").collect();
        std::fs::write(p, lines).expect("write");
    }
}

#[tokio::test]
async fn codex_1bf4e88_not_halt_ueberlebt_neue_config_und_struktur_fail_closed() {
    let d: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/vectors/poll_cycles.json")).expect("json");
    let cfg = d["scenarios"][0]["effectiveConfig"].clone();
    let intent = |seq, v: f64| {
        inp(
            seq,
            10,
            InputPayload::Event {
                source: "control".into(),
                name: "intent".into(),
                data: json!({"device":"inverter","point":"gridSetpointW","value":v,"source":"rule:r1"}),
            },
        )
    };
    let ev = vec![
        inp(0, 1, InputPayload::ConfigRev { rev: "a".into(), redacted: Some(cfg.clone()) }),
        inp(1, 2, InputPayload::Event { source: "control".into(), name: "emergency_stop".into(), data: json!({}) }),
        inp(2, 3, InputPayload::ConfigRev { rev: "b".into(), redacted: Some(cfg.clone()) }),
        intent(3, -500.0),
    ];
    let (_, evs) = dvhub_replay::replay(ev).await.expect("replay");
    assert_eq!(evs.last().map(|e| e.outcome), Some(Outcome::BlockedNothalt), "Not-Halt gilt nach Config-Wechsel weiter");
    for content in [json!({}), json!({"discretionaryWritesPaused":"ja"}), json!([])] {
        let ev = vec![
            inp(0, 1, InputPayload::StateFile { name: "control_state.json".into(), content: Some(content.clone()), error: None }),
            inp(1, 1, InputPayload::ConfigRev { rev: "a".into(), redacted: Some(cfg.clone()) }),
            intent(2, -500.0),
        ];
        let (_, evs) = dvhub_replay::replay(ev).await.expect("replay");
        assert_eq!(evs.last().map(|e| e.outcome), Some(Outcome::BlockedNothalt), "{content} → fail-closed");
    }
}

#[tokio::test]
async fn codex_5a01c0b_neue_config_meldet_neue_geraete_als_freigegeben() {
    // Erste Config ohne Schreibpunkte, zweite mit: das Gerät `inverter` darf danach nicht als
    // setupIncomplete hängen bleiben.
    let d: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/vectors/poll_cycles.json")).expect("json");
    let cfg = d["scenarios"][0]["effectiveConfig"].clone();
    let mut leer = cfg.clone();
    leer["controlWrite"] = json!({});
    leer["dvControl"] = json!({ "enabled": false });
    let ev = vec![
        inp(0, 1, InputPayload::ConfigRev { rev: "a".into(), redacted: Some(leer) }),
        inp(1, 2, InputPayload::ConfigRev { rev: "b".into(), redacted: Some(cfg) }),
        inp(
            2,
            3,
            InputPayload::Event {
                source: "control".into(),
                name: "intent".into(),
                data: json!({"device":"inverter","point":"gridSetpointW","value":-500.0,"source":"rule:r1"}),
            },
        ),
    ];
    let (_, evs) = dvhub_replay::replay(ev).await.expect("replay");
    let last = evs.iter().rev().find(|e| e.layer == dvhub_record::write::Layer::Semantic).expect("ereignis");
    assert_eq!((last.outcome, last.detail.as_deref()), (Outcome::Ok, None), "{last:?}");
}

/// V-DB P2: fehlt zwischen zwei Absichten die Zeile mit dem Not-Halt (seq-Lücke), wird die Aufzeichnung abgelehnt statt
/// mit offenem Tor „erfolgreich“ abgespielt.
#[tokio::test]
async fn aufzeichnung_mit_luecke_wird_abgelehnt() {
    let mut inputs = mini();
    let i =
        inputs.iter().position(|e| matches!(&e.payload, InputPayload::Event { name, .. } if name == "emergency_stop")).expect("not-halt");
    inputs.remove(i);
    let e = dvhub_replay::replay(inputs).await.expect_err("Lücke");
    assert!(e.contains("seq springt"), "{e}");
    assert!(dvhub_replay::replay(mini()).await.is_ok(), "lückenlose Aufzeichnung läuft");
}
