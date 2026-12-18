//! Schema-Vertrag `dvhub.write/2` (gemeinsam mit Node, `schema/dvhub.write.2.json` im Repo-Wurzelordner):
//!
//! 1. Hash: jede Änderung an der Datei bricht hier (Vertragssprung – Node und Rust ziehen nach).
//! 2. Wertemengen der Rust-Typen = Wertemengen im Schema.
//! 3. Was Rust schreibt, ist gültig und kommt verlustfrei zurück.
//! 4. Jedes Ereignis, das das Node-Tor @ 84694cce (`testdata/vectors/PIN.txt`) in den Golden-Vektoren erzeugt hat, ist
//!    gültig und kommt durch die Rust-Typen unverändert zurück (Node schreibt noch die Kennung `dvhub.write/1`, Inhalt
//!    = `dvhub.write/2`).
//! 5. Gegenproben: verfälschte Zeilen sind ungültig – für das Schema und für die Rust-Typen.
//!
//! `dvhub.input/1` (Entwurf) bleibt aus den Rust-Typen erzeugt.

use dvhub_record::write::*;
use serde_json::{Value as J, json};

const SCHEMA: &[u8] = include_bytes!("../../../schema/dvhub.write.2.json");
const SCHEMA_SHA_DATEI: &str = include_str!("../../../schema/dvhub.write.2.json.sha256");
/// SHA-256 von `schema/dvhub.write.2.json`. Nur bewusst nachziehen: eine Änderung ist ein Vertragssprung.
const SCHEMA_SHA256: &str = "c84ff168503dfd59a1b6724a91d1e6340921ef47207a389407121a8e5878ea3c";
const INPUT_SCHEMA_FILE: &str = include_str!("../schema/dvhub.input-1.schema.json");
const NODE_TOR_VEKTOREN: &str = include_str!("../../../testdata/vectors/services.gate.index.jsonl");

fn sha256_hex(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn schema() -> J {
    serde_json::from_slice(SCHEMA).expect("Schema ist JSON")
}

/// Validator für eine Definition aus `$defs` (Wurzel = `WriteEvent`).
fn validator(def: &str) -> jsonschema::Validator {
    let mut s = schema();
    s["$ref"] = J::String(format!("#/$defs/{def}"));
    jsonschema::validator_for(&s).expect("Schema ist gültig")
}

fn errors(v: &jsonschema::Validator, inst: &J) -> Vec<String> {
    v.iter_errors(inst).map(|e| format!("{} bei {}", e, e.instance_path)).collect()
}

#[test]
fn hash_unveraendert() {
    let sha = sha256_hex(SCHEMA);
    assert_eq!(
        sha, SCHEMA_SHA256,
        "schema/dvhub.write.2.json wurde geändert. Ist das gewollt, ist es ein Vertragssprung: Node-Seite nachziehen, \
         schema/dvhub.write.2.json.sha256 und SCHEMA_SHA256 auf {sha} setzen."
    );
    assert_eq!(SCHEMA_SHA_DATEI, format!("{SCHEMA_SHA256}  dvhub.write.2.json\n"), "Prüfsummendatei passt nicht");
    assert_eq!(schema()["$defs"]["WriteEvent"]["properties"]["schema"]["const"], SCHEMA_ID);
    assert_eq!(schema()["$ref"], "#/$defs/WriteEvent", "Wurzel = ein Ereignis (eine NDJSON-Zeile)");
}

fn names<T: serde::Serialize>(xs: &[T]) -> Vec<J> {
    xs.iter().map(|x| serde_json::to_value(x).expect("ser")).collect()
}

fn schema_enum(path: &[&str]) -> Vec<J> {
    let mut v = schema();
    for p in path {
        v = v[*p].clone();
    }
    v["enum"].as_array().cloned().unwrap_or_else(|| panic!("kein enum unter {path:?}"))
}

/// Erzwingt beim Übersetzen, dass die Listen unten jede Variante enthalten (neue Variante = Übersetzungsfehler hier).
#[allow(dead_code, clippy::too_many_arguments)]
fn vollstaendig(o: Outcome, k: Kind, a: Action, d: Delivery, t: Trust, l: Loop, y: Layer, m: Mode, i: Impl, g: TargetKind) {
    use Outcome as O;
    match o {
        O::Ok
        | O::Error
        | O::SkippedUnchanged
        | O::SkippedNotOwned
        | O::BlockedReadonly
        | O::BlockedNothalt
        | O::BlockedGate
        | O::ShadowSuppressed => {}
    }
    match k {
        Kind::Write | Kind::Keepalive | Kind::Restore | Kind::SequenceStep | Kind::Neutralize | Kind::Heartbeat => {}
    }
    match a {
        Action::Command
        | Action::Keepalive
        | Action::ProtectiveLimit
        | Action::AutoRestore
        | Action::SafetyRelease
        | Action::HaltNeutralize
        | Action::ManualForceRelease => {}
    }
    match d {
        Delivery::Acked | Delivery::Rejected | Delivery::NotSent | Delivery::Unknown => {}
    }
    match t {
        Trust::Legacy | Trust::Contract => {}
    }
    match l {
        Loop::Poll
        | Loop::Eval
        | Loop::Zfi
        | Loop::Multigx
        | Loop::EvBridge
        | Loop::DeviceBridge
        | Loop::Eebus
        | Loop::Mypv
        | Loop::Event => {}
    }
    match y {
        Layer::Semantic | Layer::Wire => {}
    }
    match m {
        Mode::Live | Mode::Shadow | Mode::Replay => {}
    }
    match i {
        Impl::Node | Impl::Rust => {}
    }
    match g {
        TargetKind::Modbus | TargetKind::Mqtt | TargetKind::Http | TargetKind::Ocpp | TargetKind::Eebus | TargetKind::Ws => {}
    }
}

const OUTCOMES: [Outcome; 8] = [
    Outcome::Ok,
    Outcome::Error,
    Outcome::SkippedUnchanged,
    Outcome::SkippedNotOwned,
    Outcome::BlockedReadonly,
    Outcome::BlockedNothalt,
    Outcome::BlockedGate,
    Outcome::ShadowSuppressed,
];
const KINDS: [Kind; 6] = [Kind::Write, Kind::Keepalive, Kind::Restore, Kind::SequenceStep, Kind::Neutralize, Kind::Heartbeat];
const DELIVERIES: [Delivery; 4] = [Delivery::Acked, Delivery::Rejected, Delivery::NotSent, Delivery::Unknown];
const LOOPS: [Loop; 9] =
    [Loop::Poll, Loop::Eval, Loop::Zfi, Loop::Multigx, Loop::EvBridge, Loop::DeviceBridge, Loop::Eebus, Loop::Mypv, Loop::Event];
const TARGET_KINDS: [TargetKind; 6] =
    [TargetKind::Modbus, TargetKind::Mqtt, TargetKind::Http, TargetKind::Ocpp, TargetKind::Eebus, TargetKind::Ws];

#[test]
fn wertemengen_wie_schema() {
    assert_eq!(names(&OUTCOMES), schema_enum(&["$defs", "Outcome"]));
    assert_eq!(names(&KINDS), schema_enum(&["$defs", "Kind"]));
    assert_eq!(names(&Action::ALL), schema_enum(&["$defs", "Action"]));
    assert_eq!(names(&DELIVERIES), schema_enum(&["$defs", "Delivery"]));
    assert_eq!(names(&[Trust::Legacy, Trust::Contract]), schema_enum(&["$defs", "Trust"]));
    assert_eq!(names(&LOOPS), schema_enum(&["$defs", "Loop"]));
    let we = ["$defs", "WriteEvent", "properties"];
    assert_eq!(names(&[Layer::Semantic, Layer::Wire]), schema_enum(&[we[0], we[1], we[2], "layer"]));
    assert_eq!(names(&[Mode::Live, Mode::Shadow, Mode::Replay]), schema_enum(&[we[0], we[1], we[2], "mode"]));
    assert_eq!(names(&[Impl::Node, Impl::Rust]), schema_enum(&[we[0], we[1], we[2], "impl"]));
    let tk = &schema()["$defs"]["WriteEvent"]["properties"]["target"]["properties"]["kind"]["anyOf"][0]["enum"];
    assert_eq!(&J::Array(names(&TARGET_KINDS)), tk);
    for a in Action::ALL {
        assert_eq!(Action::parse(a.as_str()), Some(a));
        assert_eq!(serde_json::to_value(a).expect("ser"), a.as_str());
    }
    for d in DELIVERIES {
        assert_eq!(serde_json::to_value(d).expect("ser"), d.as_str());
    }
}

fn beispiel() -> WriteEvent {
    WriteEvent {
        schema: SchemaTag::V2,
        implementation: Impl::Rust,
        mode: Mode::Live,
        ts_ms: 1_762_780_000_123,
        tick: Tick { loop_: Loop::Eval, seq: 123_456 },
        decision_id: "eval-123456-gridSetpointW".into(),
        op_id: "eval-123456-inverter-gridSetpointW-0".into(),
        layer: Layer::Semantic,
        target: Target { kind: Some(TargetKind::Modbus), device: "inverter".into() },
        point: "gridSetpointW".into(),
        value: Value { eng: EngValue::Number(-40.0), unit: Some("W".into()), requested: Some(EngValue::Number(-250.0)) },
        cause: Cause { source: "negative_price_protection".into(), gates: vec!["eeg_gate:pass".into()], rule_id: Some("r1".into()) },
        kind: Kind::Write,
        action: Action::Command,
        step: 0,
        lease: Some(Lease { resource: "gridSetpoint".into(), epoch: 3 }),
        outcome: Outcome::Ok,
        delivery: Some(Delivery::Acked),
        error: None,
        detail: None,
        trust: Trust::Contract,
        inputs_ref: Some("snap-sha256:00".into()),
        config_rev: Some("sha256:00".into()),
        state_flags: StateFlags { not_halt: false, forced_off: false, read_only: false, license_pro: true },
        wire: None,
    }
}

fn draht(ev: &WriteEvent) -> WriteEvent {
    WriteEvent {
        layer: Layer::Wire,
        wire: Some(Wire {
            host: Some("192.0.2.10".into()),
            port: Some(502),
            unit_id: Some(100),
            fc: Some(16),
            address: Some(2716),
            values: Some(vec![0xffff, 0xffd8]),
            ..Default::default()
        }),
        ..ev.clone()
    }
}

/// Je Variante ein Ereignis: jede Wertemenge kommt mindestens einmal vor, auch die Draht-Ebene.
fn rust_ereignisse() -> Vec<WriteEvent> {
    let b = beispiel();
    let mut v = vec![b.clone(), draht(&b)];
    for (i, o) in OUTCOMES.into_iter().enumerate() {
        let d = if matches!(o, Outcome::Ok | Outcome::Error) { Some(DELIVERIES[i % 4]) } else { None };
        v.push(WriteEvent {
            outcome: o,
            delivery: d,
            detail: (d.is_none()).then(|| "not_halt".to_string()),
            error: (o == Outcome::Error).then(|| "modbus exception 2".to_string()),
            ..b.clone()
        });
    }
    for k in KINDS {
        v.push(WriteEvent { kind: k, ..b.clone() });
    }
    for a in Action::ALL {
        v.push(WriteEvent { action: a, lease: None, ..b.clone() });
    }
    for l in LOOPS {
        v.push(WriteEvent { tick: Tick { loop_: l, seq: 0 }, ..b.clone() });
    }
    for t in TARGET_KINDS {
        v.push(WriteEvent { target: Target { kind: Some(t), device: "d".into() }, ..b.clone() });
    }
    v.push(WriteEvent { target: Target { kind: None, device: "d".into() }, ..b.clone() });
    for (m, i) in [(Mode::Shadow, Impl::Rust), (Mode::Replay, Impl::Rust), (Mode::Live, Impl::Node)] {
        v.push(WriteEvent { mode: m, implementation: i, trust: Trust::Legacy, ..b.clone() });
    }
    for eng in [EngValue::Bool(true), EngValue::Text("pv".into()), EngValue::Number(12.5), EngValue::Number(-0.0)] {
        v.push(WriteEvent {
            value: Value { eng, unit: None, requested: None },
            cause: Cause { rule_id: None, gates: vec![], ..b.cause.clone() },
            inputs_ref: None,
            config_rev: None,
            ..b.clone()
        });
    }
    v.push(draht(&WriteEvent { target: Target { kind: Some(TargetKind::Mqtt), device: "gx".into() }, ..b.clone() }));
    if let Some(w) = v.last_mut() {
        w.wire = Some(Wire { topic: Some("W/x/settings/0/Settings/CGwacs/AcPowerSetPoint".into()), ..Default::default() });
    }
    v
}

#[test]
fn rust_ereignisse_sind_gueltig_und_kommen_zurueck() {
    let v = validator("WriteEvent");
    for ev in rust_ereignisse() {
        let line = dvhub_record::to_line(&ev).expect("ser");
        let inst: J = serde_json::from_str(&line).expect("json");
        assert_eq!(errors(&v, &inst), Vec::<String>::new(), "{line}");
        assert_eq!(parse_event(&line).expect("lesbar"), ev, "{line}");
    }
    // Ganze Zahlen wie JavaScript: dieselbe Zeile wie Node (`-40`, nicht `-40.0`; `-0` als `0`).
    let line = dvhub_record::to_line(&beispiel()).expect("ser");
    assert!(line.contains(r#""eng":-40,"#) && line.contains(r#""requested":-250}"#), "{line}");
    let z = dvhub_record::to_line(&WriteEvent { value: Value { eng: EngValue::Number(-0.0), unit: None, requested: None }, ..beispiel() })
        .expect("ser");
    assert!(z.contains(r#""eng":0}"#), "{z}");
    assert!(line.starts_with(r#"{"schema":"dvhub.write/2","impl":"rust","mode":"live","ts_ms":"#), "Feldreihenfolge wie Node: {line}");
}

/// `(Sitzung, Ereignis)` aller `onEvent`-Rückrufe des Node-Tors in den Golden-Vektoren.
fn node_ereignisse() -> Vec<(usize, J)> {
    let mut out = Vec::new();
    for (n, line) in NODE_TOR_VEKTOREN.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        let v: J = serde_json::from_str(line).expect("Vektor ist JSON");
        for e in v["events"].as_array().into_iter().flatten() {
            for x in e["ext"].as_array().into_iter().flatten() {
                if x["cb"] == "0.onEvent" {
                    out.push((n + 1, x["args"][0].clone()));
                }
            }
        }
    }
    out
}

/// Ohne die Vektor-Markierung `{"$undefined": true}`: ein Feld mit `undefined` gibt es in JSON nicht (Node
/// `JSON.stringify` lässt es weg, das Tor prüft `!== undefined`) – der Hook hält es nur fest (`dvhub` 84694cce).
fn ohne_undefined(v: &J) -> J {
    match v {
        J::Object(m) => J::Object(
            m.iter()
                .filter(|(_, x)| !(x.as_object().is_some_and(|o| o.len() == 1 && o.get("$undefined") == Some(&J::Bool(true)))))
                .map(|(k, x)| (k.clone(), ohne_undefined(x)))
                .collect(),
        ),
        J::Array(a) => J::Array(a.iter().map(ohne_undefined).collect()),
        x => x.clone(),
    }
}

#[test]
fn node_ereignisse_84694cce_sind_gueltig_und_verlustfrei_lesbar() {
    let v = validator("WriteEvent");
    let evs = node_ereignisse();
    // 611 beim ersten Zug (P2), 622 nach dem Neuzug 0aa475d (P5b, Node 8c0f34ea); 553 nach dem Neuzug auf 84694cce
    // (08.12.: 48 Sitzungen jetzt unrein „mocked:performance.now“ – deren Ereignisse zählen hier trotzdem mit,
    // andere Sitzungsauswahl); 846 nach dem Neuzug (08.12.: `performance.now` aufgezeichnet, `max: 300` je Modul).
    // Die Zahl bindet den Test an genau diese Vektordatei.
    assert_eq!(evs.len(), 846, "Anzahl onEvent-Rückrufe in services.gate.index.jsonl (PIN 84694cce)");
    let (mut legacy, mut contract) = (0, 0);
    for (zeile, mut ev) in evs {
        // Node 84694cce schreibt die alte Kennung; der Inhalt ist `dvhub.write/2` (Christin 20.11.).
        assert_eq!(ev["schema"], "dvhub.write/1", "Zeile {zeile}");
        ev["schema"] = J::String(SCHEMA_ID.into());
        assert_eq!(errors(&v, &ev), Vec::<String>::new(), "Zeile {zeile}: {ev}");
        let line = ev.to_string();
        let rust = parse_event(&line).unwrap_or_else(|e| panic!("Zeile {zeile}: {e}: {line}"));
        assert_eq!(serde_json::to_value(&rust).expect("ser"), ev, "Zeile {zeile}: Rundlauf verändert das Ereignis");
        match rust.trust {
            Trust::Legacy => legacy += 1,
            Trust::Contract => contract += 1,
        }
    }
    assert!(legacy > 0 && contract > 0, "beide Vertrauensklassen geprüft ({legacy}/{contract})");
}

#[test]
fn node_taille_84694cce_passt_zum_schema() {
    // GateOp (Argument von submit) und SubmitResult (Rückgabe) aus den Vektoren gegen $defs – ohne die
    // prozessinternen Referenzen result/error, die das Schema nur benennt.
    let (gop, sres) = (validator("GateOp"), validator("SubmitResult"));
    let (mut ops, mut res) = (0, 0);
    for line in NODE_TOR_VEKTOREN.lines().filter(|l| !l.trim().is_empty()) {
        let v: J = serde_json::from_str(line).expect("json");
        for e in v["events"].as_array().into_iter().flatten().filter(|e| e["m"] == "submit") {
            let op = &ohne_undefined(&e["args"][0]);
            let r = &e["result"];
            // Ungültige Operationen (Formprüfung) prüft Node selbst gegen das Schema; hier nur gültige.
            if r["detail"] != "invalid_op" {
                assert_eq!(errors(&gop, op), Vec::<String>::new(), "{op}");
                ops += 1;
            }
            let mut r = r.clone();
            if let Some(o) = r.as_object_mut() {
                o.remove("result");
                o.remove("error");
            }
            assert_eq!(errors(&sres, &r), Vec::<String>::new(), "{r}");
            res += 1;
        }
    }
    // @84694cce (Neuzug 08.12.): 1165 gültige Operationen, 1182 Ergebnisse (erster Zug 84694cce 774/794, 8c0f34ea > 700 / > 800).
    // Genau, damit ein Neuzug auffällt.
    assert_eq!((ops, res), (1165, 1182), "{ops} Operationen, {res} Ergebnisse");
}

#[test]
fn falsche_zeilen_sind_ungueltig() {
    let v = validator("WriteEvent");
    let gut = serde_json::to_value(beispiel()).expect("ser");
    let draht_gut = serde_json::to_value(draht(&beispiel())).expect("ser");
    let mut faelle: Vec<(&str, J)> = Vec::new();
    let mut f = |name: &'static str, basis: &J, patch: &dyn Fn(&mut J)| {
        let mut x = basis.clone();
        patch(&mut x);
        assert_ne!(&x, basis, "{name}: Änderung griff nicht");
        faelle.push((name, x));
    };
    f("alte Kennung", &gut, &|x| x["schema"] = json!("dvhub.write/1"));
    f("unbekanntes outcome", &gut, &|x| x["outcome"] = json!("maybe"));
    f("unbekannter Takt", &gut, &|x| x["tick"]["loop"] = json!("sometimes"));
    f("Rust-v1-kind", &gut, &|x| x["kind"] = json!("sequence_step"));
    f("Rust-v1-tick.started_ms", &gut, &|x| x["tick"]["started_ms"] = json!(1));
    f("Draht-Feld im target", &gut, &|x| x["target"]["host"] = json!("192.0.2.1"));
    f("unbekannter Schlüssel", &gut, &|x| x["extra"] = json!(1));
    f("wire auf der Bedeutungs-Ebene", &gut, &|x| x["wire"] = json!({"address": 1}));
    f("Draht-Ebene ohne wire", &draht_gut, &|x| {
        x.as_object_mut().expect("obj").remove("wire");
    });
    f("unbekanntes Draht-Feld", &draht_gut, &|x| x["wire"]["unit_id"] = json!(1));
    f("Wort über 16 Bit", &draht_gut, &|x| x["wire"]["values"] = json!([65536]));
    f("eng fehlt", &gut, &|x| {
        x["value"].as_object_mut().expect("obj").remove("eng");
    });
    f("negative Epoche", &gut, &|x| x["lease"]["epoch"] = json!(-1));
    f("unbekannte Zustellung", &gut, &|x| x["delivery"] = json!("vielleicht"));
    f("leeres detail", &gut, &|x| x["detail"] = json!(""));
    for k in ["op_id", "action", "step", "lease", "delivery", "error", "trust", "inputs_ref", "config_rev", "state_flags"] {
        f("Pflichtfeld fehlt", &gut, &move |x| {
            x.as_object_mut().expect("obj").remove(k);
        });
    }
    // Null in optionalen, nicht-nullbaren Feldern ist kein „fehlt“.
    f("wire null", &gut, &|x| x["wire"] = J::Null);
    f("detail null", &gut, &|x| x["detail"] = J::Null);
    f("requested null", &gut, &|x| x["value"]["requested"] = J::Null);
    f("unit null", &gut, &|x| x["value"]["unit"] = J::Null);
    f("rule_id null", &gut, &|x| x["cause"]["rule_id"] = J::Null);
    f("wire.host null", &draht_gut, &|x| x["wire"]["host"] = J::Null);
    f("wire.values null", &draht_gut, &|x| x["wire"]["values"] = J::Null);
    for (name, inst) in faelle {
        assert!(!v.is_valid(&inst), "Schema: {name} müsste ungültig sein: {inst}");
        let line = inst.to_string();
        assert!(parse_event(&line).is_err(), "Rust-Typen: {name} müsste ungültig sein: {inst}");
        // Jeder Lesepfad prüft die Form, auch der allgemeine (Schatten liest so).
        assert!(dvhub_record::parse_line::<WriteEvent>(&line).is_err(), "parse_line: {name} müsste ungültig sein: {inst}");
        assert!(serde_json::from_value::<WriteEvent>(inst.clone()).is_err(), "from_value: {name} müsste ungültig sein");
    }
}

#[test]
fn input_schema_datei_passt_zu_den_typen() {
    assert_eq!(
        INPUT_SCHEMA_FILE,
        dvhub_record::input::json_schema(),
        "schema/dvhub.input-1.schema.json veraltet: cargo run -p dvhub-record --example gen-record-schema"
    );
}

#[test]
fn input_beispiele_sind_gueltig() {
    let v: J = serde_json::from_str(INPUT_SCHEMA_FILE).expect("json");
    let v = jsonschema::validator_for(&v).expect("Schema ist gültig");
    for line in [
        r#"{"schema":"dvhub.input/1","impl":"node","ts_ms":1,"seq":1,"kind":"modbus_read","device":"victron-gx","host":"10.0.0.2","port":502,"unit_id":100,"fc":4,"address":820,"quantity":3,"words":[1,2,3],"latency_ms":4.2}"#,
        r#"{"schema":"dvhub.input/1","impl":"node","ts_ms":2,"seq":2,"kind":"modbus_read","device":"victron-gx","host":"10.0.0.2","port":502,"unit_id":100,"fc":4,"address":843,"quantity":1,"error":"modbus timeout","latency_ms":1000}"#,
        r#"{"schema":"dvhub.input/1","impl":"node","ts_ms":3,"seq":3,"kind":"tick","loop":"poll","tick_seq":7}"#,
        r#"{"schema":"dvhub.input/1","impl":"node","ts_ms":4,"seq":4,"kind":"state_file","name":"control_state.json","content":{"discretionaryWritesPaused":true}}"#,
    ] {
        let inst: J = serde_json::from_str(line).expect("json");
        let errs: Vec<String> = v.iter_errors(&inst).map(|e| e.to_string()).collect();
        assert!(errs.is_empty(), "{line}: {errs:?}");
        let _ev: dvhub_record::input::InputEvent = serde_json::from_value(inst).expect("typisiert");
    }
}
