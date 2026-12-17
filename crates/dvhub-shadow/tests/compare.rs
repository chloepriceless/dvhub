use dvhub_record::write::*;
use dvhub_shadow::{Tail, compare};

fn ev(seq: u64, point: &str, v: f64, outcome: Outcome, source: &str, imp: Impl) -> WriteEvent {
    WriteEvent {
        schema: SchemaTag::V2,
        implementation: imp,
        mode: if imp == Impl::Rust { Mode::Shadow } else { Mode::Live },
        ts_ms: 1,
        tick: Tick { loop_: Loop::Eval, seq },
        decision_id: format!("eval-{seq}-{point}"),
        op_id: format!("eval-{seq}-inverter-{point}-0"),
        layer: Layer::Semantic,
        target: Target { kind: Some(TargetKind::Modbus), device: "inverter".into() },
        point: point.into(),
        value: Value { eng: EngValue::Number(v), unit: Some("W".into()), requested: None },
        cause: Cause { source: source.into(), gates: vec![], rule_id: None },
        kind: Kind::Write,
        action: Action::Command,
        step: 0,
        lease: None,
        outcome,
        delivery: matches!(outcome, Outcome::Ok).then_some(Delivery::Acked),
        error: None,
        detail: None,
        trust: Trust::Contract,
        inputs_ref: None,
        config_rev: None,
        state_flags: StateFlags::default(),
        wire: None,
    }
}

#[test]
fn gleich_toleriert_abweichend_und_sicherheitsklasse() {
    let node = vec![
        ev(1, "gridSetpointW", -40.0, Outcome::Ok, "rule:a", Impl::Node),
        ev(2, "gridSetpointW", -40.4, Outcome::Ok, "rule:a", Impl::Node),
        ev(3, "gridSetpointW", -500.0, Outcome::Ok, "negative_price_protection", Impl::Node),
        ev(4, "gridSetpointW", 0.0, Outcome::SkippedUnchanged, "rule:a", Impl::Node),
        ev(5, "x", 1.0, Outcome::Ok, "rule:a", Impl::Node),
    ];
    let rust = vec![
        ev(1, "gridSetpointW", -40.0, Outcome::ShadowSuppressed, "rule:a", Impl::Rust),
        ev(2, "gridSetpointW", -40.0, Outcome::ShadowSuppressed, "rule:a", Impl::Rust),
        ev(3, "gridSetpointW", -500.0, Outcome::BlockedNothalt, "negative_price_protection", Impl::Rust),
        ev(4, "gridSetpointW", 0.0, Outcome::SkippedUnchanged, "rule:a", Impl::Rust),
    ];
    let r = compare(&node, &rust);
    assert_eq!((r.keys, r.gleich, r.toleriert, r.abweichend), (5, 2, 1, 2));
    assert_eq!(r.safety_deviations, 1, "Node schreibt §51 im Not-Halt, Rust nicht → Sicherheitsklasse");
    assert!(r.rows.iter().any(|x| x.reason == "nur Node"));
}

#[test]
fn tail_liest_nur_vollstaendige_neue_zeilen() {
    let p = std::env::temp_dir().join(format!("dvhub-tail-{}.ndjson", std::process::id()));
    std::fs::write(&p, "a\nb\nhal").expect("w");
    let mut t = Tail::new(&p);
    assert_eq!(t.poll().expect("p"), vec!["a", "b"]);
    let mut f = std::fs::OpenOptions::new().append(true).open(&p).expect("o");
    std::io::Write::write_all(&mut f, b"b\nc\n").expect("w");
    assert_eq!(t.poll().expect("p"), vec!["halb", "c"]);
    std::fs::write(&p, "neu\n").expect("rotiert");
    assert_eq!(t.poll().expect("p"), vec!["neu"]);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn codex_1bf4e88_modi_klassen_mehrfach_und_rotation() {
    // Sentinels: 2704 −1 (unbegrenzt) gegen 0 (gesperrt) ist nie „Rundung“.
    let r = compare(
        &[ev(1, "maxDischargeW", -1.0, Outcome::Ok, "rule:a", Impl::Node)],
        &[ev(1, "maxDischargeW", 0.0, Outcome::ShadowSuppressed, "rule:a", Impl::Rust)],
    );
    assert_eq!((r.toleriert, r.abweichend), (0, 1));
    // Rust blockiert im Not-Halt, Node schreibt eine Regel → Sicherheitsklasse (Klasse beider Seiten).
    let mut y = ev(2, "gridSetpointW", -40.0, Outcome::BlockedNothalt, "rule:a", Impl::Rust);
    y.state_flags.not_halt = true;
    let r = compare(&[ev(2, "gridSetpointW", -40.0, Outcome::Ok, "rule:a", Impl::Node)], &[y]);
    assert_eq!(r.safety_deviations, 1);
    // Mehrere Entscheidungen je Schlüssel: Node schreibt falsch und dann richtig, Rust nur richtig.
    let r = compare(
        &[
            ev(3, "gridSetpointW", -900.0, Outcome::Ok, "rule:a", Impl::Node),
            ev(3, "gridSetpointW", -40.0, Outcome::Ok, "rule:a", Impl::Node),
        ],
        &[ev(3, "gridSetpointW", -40.0, Outcome::ShadowSuppressed, "rule:a", Impl::Rust)],
    );
    assert_eq!(r.abweichend, 1);
    // Rotation per rename auf eine gleich große Datei.
    let d = std::env::temp_dir().join(format!("dvhub-tail2-{}", std::process::id()));
    std::fs::create_dir_all(&d).expect("d");
    let p = d.join("w.ndjson");
    std::fs::write(&p, "alt1\nalt2\n").expect("w");
    let mut t = Tail::new(&p);
    assert_eq!(t.poll().expect("p").len(), 2);
    let q = d.join("neu.tmp");
    std::fs::write(&q, "neu1\nneu2\nneu3\n").expect("w");
    std::fs::rename(&q, &p).expect("rename");
    assert_eq!(t.poll().expect("p"), vec!["neu1", "neu2", "neu3"]);
    let _ = std::fs::remove_dir_all(&d);
}
