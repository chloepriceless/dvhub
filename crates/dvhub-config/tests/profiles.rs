//! Alle ausgelieferten Herstellerprofile (testdata/hersteller, Pin siehe PIN.txt) müssen laden,
//! die Prüfung bestehen und zum erzeugten JSON-Schema passen.

use dvhub_config::ManufacturerProfile;
use std::path::PathBuf;

fn profile_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testdata/hersteller")
}

fn profiles() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(profile_dir())
        .expect("testdata/hersteller")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    v.sort();
    v
}

/// Die fünf Profile des alten Pins (970ebf36); seit 8c0f34ea nur ohne `beta` und Label-Zusatz.
const ALTE_FUENF: [&str; 5] = ["bridge-mqtt", "deye-lv", "dvhub-mqtt", "fronius", "victron"];

#[test]
fn pin_hat_21_profile() {
    let all = profiles();
    assert_eq!(all.len(), 21, "Pin 84694cce: 21 Profile {all:?}");
}

#[test]
fn alte_fuenf_profile_laden_und_pruefen() {
    let all: Vec<PathBuf> = ALTE_FUENF.iter().map(|n| profile_dir().join(format!("{n}.json"))).collect();
    rundlauf(&all);
}

/// Alle 21 Profile laden, bestehen Positivliste und Prüfung (vorher lehnte `validate()` u. a. alphaess-smile
/// ab: `combine`-Punkte ohne `address`, und neue Schlüssel lagen ungeprüft in `extra`).
#[test]
fn alle_profile_laden_und_pruefen() {
    rundlauf(&profiles());
}

fn rundlauf(all: &[PathBuf]) {
    for p in all {
        let prof = ManufacturerProfile::load(p).unwrap_or_else(|e| panic!("{e}"));
        // Rundlauf über die Typen verliert nichts (unbekannte Felder in `extra`).
        let orig: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).expect("read")).expect("json");
        let back = serde_json::to_value(&prof).expect("ser");
        assert_eq!(strip_defaults(back), strip_defaults(orig), "{}: Rundlauf verliert Felder", p.display());
    }
}

/// Entfernt Felder, die serde mit Vorgabe ergänzt (`enabled:false`, `signed:false`, leere Maps …),
/// damit der Vergleich nur echte Verluste zeigt.
fn strip_defaults(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match v {
        Value::Object(m) => Value::Object(
            m.into_iter()
                .filter(|(k, v)| {
                    !(matches!(k.as_str(), "beta" | "signed" | "sumRegisters" | "allowAddressZero" | "enabled") && *v == Value::Bool(false))
                        && !(matches!(k.as_str(), "points" | "controlWrite") && v.as_object().is_some_and(|o| o.is_empty()))
                })
                .map(|(k, v)| (k, strip_defaults(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(strip_defaults).collect()),
        // 1 und 1.0 sind in JSON dieselbe Zahl.
        Value::Number(n) => serde_json::json!(n.as_f64()),
        other => other,
    }
}

#[test]
fn schema_datei_aktuell_und_profile_gueltig() {
    let file = include_str!("../schema/hersteller.schema.json");
    assert_eq!(file, dvhub_config::profile::json_schema(), "veraltet: cargo run -p dvhub-config --example gen-schema");
    let schema: serde_json::Value = serde_json::from_str(file).expect("json");
    let v = jsonschema::validator_for(&schema).expect("schema");
    for p in profiles() {
        let inst: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("read")).expect("json");
        let errs: Vec<String> = v.iter_errors(&inst).map(|e| e.to_string()).collect();
        assert!(errs.is_empty(), "{}: {errs:?}", p.display());
    }
}

#[test]
fn kaputte_profile_werden_abgelehnt() {
    for (name, text) in [
        ("wurzel kein objekt", "[]"),
        ("schreib-fc 3", r#"{"controlWrite":{"x":{"enabled":true,"fc":3,"address":2716}}}"#),
        ("adresse 0", r#"{"controlWrite":{"gridSetpointW":{"enabled":true,"fc":6,"address":0}}}"#),
        ("lese-fc 16", r#"{"points":{"soc":{"enabled":true,"fc":16,"address":843}}}"#),
        ("quantity 0", r#"{"points":{"soc":{"enabled":true,"fc":4,"address":843,"quantity":0}}}"#),
        ("transport", r#"{"victron":{"transport":"can"}}"#),
        ("adresse negativ", r#"{"points":{"soc":{"enabled":true,"fc":4,"address":-1}}}"#),
        ("zähler fc 16", r#"{"meter":{"fc":16,"address":820,"quantity":3}}"#),
        ("zähler quantity 0", r#"{"meter":{"fc":4,"address":820,"quantity":0}}"#),
        ("dv-punkt fc 3", r#"{"dvControl":{"feedExcessDcPv":{"enabled":true,"fc":3,"address":2707}}}"#),
        ("dv-punkt adresse 0", r#"{"dvControl":{"dontFeedExcessAcPv":{"enabled":true,"fc":6,"address":0}}}"#),
        ("zahl unsinn", r#"{"points":{"soc":{"enabled":true,"fc":"vier","address":843}}}"#),
    ] {
        assert!(ManufacturerProfile::from_json_str(name, text).is_err(), "{name} müsste abgelehnt werden");
    }
    // Abgeschaltete Punkte dürfen unvollständig sein; eine leere Datei ist kein Profil (C12, Node 8c0f34ea).
    assert!(ManufacturerProfile::from_json_str("aus", r#"{"controlWrite":{"x":{"enabled":false,"fc":3}}}"#).is_ok());
    assert!(ManufacturerProfile::from_json_str("leer", "  ").is_err(), "C12: leeres Profil ist ungültig");
    // `dvhub-read` (84694cce): ein schreibgesperrtes Hersteller-Ziel an Adresse 0 (SolaX `modbusUnlock`) lädt wie in Node; die
    // Adresse 0 blockt erst das Tor beim Schreiben (schedule-eval.js:1920, dvhub-gate policy.rs).
    let unlock = r#"{"controlWrite":{"modbusUnlock":{"enabled":true,"fc":16,"address":0,"writeType":"uint16"}}}"#;
    let (_, rep) = ManufacturerProfile::parse_checked("unlock", &serde_json::from_str(unlock).expect("json")).expect("lädt");
    assert!(!rep.write_ok(), "Hersteller-Ziel bleibt schreibgesperrt: {rep:?}");
    // SPiNE-HTTP-Zähler hat keine Register; DV-Sequenz (Deye) braucht kein fc.
    assert!(ManufacturerProfile::from_json_str("spine", r#"{"meter":{"readType":"spine-http","host":"1.2.3.4"}}"#).is_ok());
    assert!(
        ManufacturerProfile::from_json_str(
            "seq",
            r#"{"dvControl":{"dontFeedExcessAcPv":{"enabled":true,"sequence":{"1":[{"point":"workMode","value":2}]}}}}"#
        )
        .is_ok()
    );
}

#[test]
fn zahlen_als_text_und_wahrheitswerte_wie_node() {
    // Node liest diese Werte über Number(...) bzw. `if (conf.enabled)` – Rust muss sie genauso nehmen.
    let p = ManufacturerProfile::from_json_str(
        "text",
        r#"{"victron":{"transport":"modbus","port":"502","unitId":"100","timeoutMs":"1000","mqtt":{"keepaliveIntervalMs":"30000"}},
            "points":{"soc":{"enabled":1,"fc":"4","address":"843","quantity":"1","signed":"","scale":"0.1","offset":null}}}"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let v = p.victron.as_ref().expect("victron");
    assert_eq!((v.port, v.unit_id, v.timeout_ms), (Some(502), Some(100), Some(1000)));
    assert_eq!(v.mqtt.as_ref().and_then(|m| m.keepalive_interval_ms), Some(30_000));
    let soc = &p.points["soc"];
    assert!(soc.enabled && !soc.signed);
    assert_eq!((soc.fc, soc.address, soc.scale, soc.offset), (Some(4), Some(843), Some(0.1), None));
}

#[test]
fn codex_dedefa5_sicherheitsschalter_leere_zahlen_null_punkte() {
    // allowAddressZero muss echt `true` sein (Node: === true); "false" schaltet nicht frei.
    for v in [r#""false""#, "1", r#""true""#] {
        let t = format!(r#"{{"controlWrite":{{"minSocPct":{{"enabled":true,"fc":6,"address":0,"allowAddressZero":{v}}}}}}}"#);
        assert!(ManufacturerProfile::from_json_str("az", &t).is_err(), "allowAddressZero {v} darf nicht freischalten");
    }
    assert!(
        ManufacturerProfile::from_json_str(
            "az",
            r#"{"controlWrite":{"minSocPct":{"enabled":true,"fc":6,"address":0,"allowAddressZero":true}}}"#
        )
        .is_ok()
    );
    // scale "" ist Number("") = 0, nicht „fehlt“ (= 1).
    let p = ManufacturerProfile::from_json_str("s", r#"{"points":{"soc":{"enabled":true,"fc":4,"address":843,"scale":"","offset":" "}}}"#)
        .expect("ok");
    assert_eq!((p.points["soc"].scale, p.points["soc"].offset), (Some(0.0), Some(0.0)));
    // dvControl-Punkt null = nicht vorhanden (wie Node), kein Ladefehler.
    assert!(ManufacturerProfile::from_json_str("n", r#"{"dvControl":{"feedExcessDcPv":null}}"#).is_ok());
}

#[test]
fn kaputter_block_wird_gemeldet_nicht_verschluckt() {
    use dvhub_config::EffectiveConfig;
    let cfg = EffectiveConfig::new(serde_json::json!({
        "victron": {"host": "10.0.0.2", "transport": "modbus", "port": "kaputt"},
        "points": {"soc": {"enabled": true, "fc": 4, "address": 843}, "x": {"address": "nein"}}
    }));
    let e = cfg.transport().expect_err("Port-Unsinn muss auffallen");
    assert_eq!(e.path, "victron");
    let e = cfg.points().expect_err("ein kaputter Punkt muss auffallen");
    assert_eq!(e.path, "points.x");
    // Fehlende Blöcke sind dagegen normal (Vorgabe).
    let leer = EffectiveConfig::new(serde_json::json!({}));
    assert!(leer.transport().is_ok() && leer.points().expect("ok").is_empty() && leer.meter().expect("ok").is_none());
}

/// Welche der 21 Profile (Pin 84694cce, `dvhub-read`) Rust lesen bzw. schreiben darf. Seit 84694cce tragen 12 Profile Akku-Aktoren
/// (`emulate`/`batteryActuator`/`batteryLoop`, `dvhub-actuators`), Kennungsregister (`identify.kind = "register"`) und eingebautes Peak
/// Shaving (`dvhub-grid`): dort ist Schreiben gesperrt, bis `dvhub-actuators`/`dvhub-grid` sie umsetzen; Lesen bleibt frei. Lesen ist frei, seit `dvhub-read` sie liest (Lese-Engine,
/// Zähler-Layouts, Energiebilanz E6, Gerätegrenzen E13; Beleg `dvhub-drivers/tests/point_read_poll_cycles.rs`):
/// foxess-h1, goodwe-et, growatt-sph, lg-ess-home, sofar, solax-g4; seit P3d mit Taktung E7 (Beleg
/// `dvhub-io/tests/pacing_vectors.rs`, `dvhub-drivers/tests/pacing_poll_cycles.rs`): alphaess-smile, huawei-sun2000,
/// sma-speedwire, solis; mit Kennungsprobe E10 (Beleg `identity_vectors.rs`, Profil-Takte mit Probe): e3dc,
/// kostal-plenticore; Sungrow lesend (Erkennung, Info-Block, Zustand, zweiter WR; Beleg `sungrow_vectors.rs`,
/// Profil-Takte); SunSpec-Scan und M160 (fronius, solaredge-storedge; Beleg `sunspec_vectors.rs`, Profil-Takte).
/// MQTT-Zweig (bridge-mqtt, dvhub-mqtt mit Energiebilanz) lesend frei seit `dvhub-read` (Beleg
/// `dvhub-drivers/tests/mqtt_poll_cycles.rs`, `dvhub-io/tests/transport_mqtt.rs`). Schreiben: M3.
/// Geprüft auf beiden Ebenen: Profildatei (Positivliste) und wirksame Config (`read_support`/`write_support`,
/// die `points()`/`meter()`/`control_write()` verweigern).
const SPERREN: [(&str, bool, bool); 21] = [
    // (Profil, lesen erlaubt, schreiben erlaubt)
    ("alphaess-smile", true, false),
    ("bridge-mqtt", true, true),
    ("deye-hp3", true, false),
    ("deye-lp1", true, false),
    ("deye-lv", true, false),
    ("dvhub-mqtt", true, true),
    ("e3dc", true, true),
    ("foxess-h1", true, true),
    ("fronius", true, false),
    ("goodwe-et", true, false),
    ("growatt-sph", true, false),
    ("huawei-sun2000", true, false),
    ("kostal-plenticore", true, false),
    ("lg-ess-home", true, true),
    ("sma-speedwire", true, true),
    ("sofar", true, false),
    ("solaredge-storedge", true, false),
    ("solax-g4", true, false),
    ("solis", true, false),
    ("sungrow", true, false),
    ("victron", true, true),
];

#[test]
fn gesperrte_profile_wie_erwartet() {
    let names: Vec<String> = profiles().iter().map(|p| p.file_stem().expect("n").to_string_lossy().into_owned()).collect();
    assert_eq!(names, SPERREN.iter().map(|(n, ..)| n.to_string()).collect::<Vec<_>>(), "Liste deckt den Pin ab");
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("sperren");
    for (name, read_ok, write_ok) in SPERREN {
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(profile_dir().join(format!("{name}.json"))).expect("read")).expect("json");
        let (_, rep) = ManufacturerProfile::parse_checked(name, &v).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!((rep.read_ok(), rep.write_ok()), (read_ok, write_ok), "{name} (Profil): {rep:?}");

        // Wirksame Config über das echte Laden.
        let dir = tmp.join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("hersteller")).expect("mkdir");
        std::fs::copy(profile_dir().join(format!("{name}.json")), dir.join(format!("hersteller/{name}.json"))).expect("copy");
        let cfg = dir.join("config.json");
        std::fs::write(&cfg, format!(r#"{{"manufacturer":"{name}","victron":{{"host":"192.0.2.40"}}}}"#)).expect("w");
        let l = dvhub_config::load_config_file_at(&cfg, 1_794_312_000_000).expect("load");
        assert!(l.valid, "{name}: {:?}", l.parse_error);
        assert_eq!(l.profile_report.as_ref(), Some(&rep), "{name}: Bericht beim Laden");
        let eff = l.effective();
        assert_eq!(eff.read_support().is_ok(), read_ok, "{name} (wirksam): {:?}", eff.read_support());
        assert_eq!(eff.points().is_ok() && eff.meter().is_ok(), read_ok, "{name}: points()/meter() müssen sperren");
        // readOnly-Profile haben nach C10 gar keine Schreibziele mehr: dann gibt es nichts zu sperren.
        assert_eq!(eff.write_support().is_ok(), write_ok, "{name} (wirksam): {:?}", eff.write_support());
        assert_eq!(eff.control_write().is_ok(), write_ok, "{name}: control_write() muss sperren");
        if !read_ok {
            let e = eff.points().expect_err("gesperrt");
            assert!(e.msg.starts_with("lesen nicht unterstützt"), "{name}: {e}");
        }
    }
}

#[test]
fn positivliste_lehnt_unbekanntes_ab() {
    for (name, text) in [
        ("unbekannter wurzelschlüssel", r#"{"label":"x","contract":4}"#),
        ("unbekannter punktschlüssel", r#"{"points":{"soc":{"enabled":true,"fc":3,"address":1,"exact":true}}}"#),
        ("unbekannter punktname", r#"{"points":{"gridW":{"enabled":true,"fc":3,"address":1}}}"#),
        ("unbekannter zählerschlüssel", r#"{"meter":{"fc":3,"address":1,"layout":"point","phasen":[]}}"#),
        ("unbekanntes layout", r#"{"meter":{"fc":3,"address":1,"layout":"block"}}"#),
        ("unbekannte ableitung", r#"{"points":{"selfConsumptionW":{"derive":"magic"}}}"#),
        ("falscher typ", r#"{"points":{"soc":{"enabled":true,"fc":3,"address":1,"notAvailableRaw":"65535"}}}"#),
        ("combine ohne liste", r#"{"points":{"pvPowerW":{"enabled":true,"fc":3,"combine":{"address":1}}}}"#),
        ("transport-schlüssel", r#"{"victron":{"transport":"modbus","rtu":true}}"#),
        ("schreibziel-schlüssel", r#"{"controlWrite":{"gridSetpointW":{"enabled":true,"fc":6,"address":1,"heartbeat":1}}}"#),
        ("sequenz-schritt", r#"{"dvControl":{"feedExcessDcPv":{"enabled":true,"sequence":{"1":[{"point":"x","value":1,"wait":5}]}}}}"#),
    ] {
        let e = ManufacturerProfile::from_json_str(name, text).expect_err(name);
        assert!(e.to_string().contains(':'), "{name}: {e}");
    }
    // Schreibkodierungen wie Node normWriteType / dvhub-gate wire.rs.
    for wt in ["float32", "S16", "signed", "u16", "UINT32"] {
        let t = format!(r#"{{"controlWrite":{{"gridSetpointW":{{"enabled":true,"fc":16,"address":1,"writeType":"{wt}"}}}}}}"#);
        ManufacturerProfile::from_json_str(wt, &t).unwrap_or_else(|e| panic!("{wt}: {e}"));
        let eff = dvhub_config::EffectiveConfig::new(serde_json::from_str(&t).expect("json"));
        assert!(eff.control_write().is_ok() && eff.read_support().is_ok(), "{wt} darf nichts sperren");
    }
    assert!(
        ManufacturerProfile::from_json_str("int64", r#"{"controlWrite":{"x":{"enabled":true,"fc":16,"address":1,"writeType":"int64"}}}"#)
            .is_err()
    );
    // Kommentar-Eintrag als Text direkt in einem Namens-Block: kein Punkt, kein Ladefehler, kein Sichtfehler.
    let t = r#"{"points":{"_comment":"Notiz","soc":{"enabled":true,"fc":3,"address":1}},"controlWrite":{"x-hinweis":"h"}}"#;
    let p = ManufacturerProfile::from_json_str("kommentar", t).expect("Kommentar im Block ist erlaubt");
    assert_eq!(p.points.keys().collect::<Vec<_>>(), ["soc"]);
    let eff = dvhub_config::EffectiveConfig::new(serde_json::from_str(t).expect("json"));
    assert_eq!(eff.points().expect("Sicht").keys().collect::<Vec<_>>(), ["soc"]);
    assert!(eff.control_write().expect("Sicht").is_empty());
    // Kommentare (`_…`, `x-…`) sind erlaubt und werden gemeldet.
    let v =
        serde_json::json!({"_doc": "d", "x-hinweis": "h", "points": {"soc": {"_comment": "c", "enabled": true, "fc": 3, "address": 1}}});
    let (_, rep) = ManufacturerProfile::parse_checked("k", &v).expect("ok");
    assert_eq!(rep.ignored, ["_doc", "x-hinweis", "points.soc._comment"]);
}
