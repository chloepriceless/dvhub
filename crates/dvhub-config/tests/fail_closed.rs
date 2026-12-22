//! Nicht-Victron fail-closed (Abgleich 20.11. §1.2 C2, C8, C9, C12; VCL v6 D.1 R-T2.1).
//!
//! Kern: Ein fremder Hersteller fällt nie still auf die Victron-Werkskarte zurück. Fehlt sein Profil,
//! ist es kaputt, leer oder die ID ungültig, sind Lese- und Schreibblöcke leer und `writeSafety` sperrt.

use dvhub_config::effective::{WriteBlockReason, WriteSafety};
use dvhub_config::{ParseErrorKind, load_config_file_at};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const NOW: i64 = 1_794_312_000_000; // 2026-11-10T12:00:00Z

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn work(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fail-closed").join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(d.join("hersteller")).expect("mkdir");
    d
}

fn with_profile(dir: &Path, id: &str, text: &str) {
    std::fs::write(dir.join("hersteller").join(format!("{id}.json")), text).expect("profil");
}

fn shipped(dir: &Path, id: &str) {
    std::fs::copy(repo().join(format!("testdata/hersteller/{id}.json")), dir.join("hersteller").join(format!("{id}.json"))).expect("copy");
}

fn write_cfg(dir: &Path, v: &Value) -> PathBuf {
    let p = dir.join("config.json");
    std::fs::write(&p, serde_json::to_string_pretty(v).expect("json")).expect("config");
    p
}

/// Victron-Register der Werkskarte, die an einem fremden Gerät nie adressiert werden dürfen.
const VICTRON_WRITE_REGS: [u64; 7] = [2716, 2705, 2901, 2704, 2706, 2707, 2708];

/// Alle `address`-Werte unter `controlWrite`, `dvControl`, `meter`, `points`.
fn addresses(eff: &Value) -> Vec<u64> {
    fn walk(v: &Value, out: &mut Vec<u64>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "address"
                        && let Some(a) = x.as_u64()
                    {
                        out.push(a);
                    }
                    walk(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for key in ["controlWrite", "dvControl", "meter", "points"] {
        if let Some(v) = eff.get(key) {
            walk(v, &mut out);
        }
    }
    out
}

fn assert_no_victron_map(tag: &str, eff: &Value) {
    let a = addresses(eff);
    assert!(a.iter().all(|x| !VICTRON_WRITE_REGS.contains(x)), "{tag}: Victron-Register an fremdem Gerät: {a:?}");
    assert_eq!(eff["controlWrite"], json!({}), "{tag}: controlWrite muss leer sein");
    assert_eq!(eff["meter"], json!({}), "{tag}: meter muss leer sein");
    assert_eq!(eff["points"], json!({}), "{tag}: points müssen leer sein");
    for k in ["feedExcessDcPv", "dontFeedExcessAcPv", "zeroFeedIn"] {
        assert!(eff["dvControl"].get(k).is_none(), "{tag}: dvControl.{k} darf nicht stehen bleiben");
    }
}

#[test]
fn unbekannter_hersteller_faellt_nie_auf_victron() {
    // Abgleich-Beleg C8: manufacturer "e3dc" ergab im 970-Stand die Victron-Karte 2716/2705/2901/2704/2706 + DV 2707/2708.
    let d = work("e3dc-ohne-profil");
    shipped(&d, "victron");
    let cfg = write_cfg(&d, &json!({"manufacturer": "e3dc", "victron": {"host": "192.0.2.13"}, "dvControl": {"enabled": true}}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(!l.valid);
    assert_eq!(l.parse_error_kind, Some(ParseErrorKind::ProfileIo));
    assert_eq!(l.effective().manufacturer(), "e3dc", "ID bleibt stehen, nie victron");
    assert_eq!(l.manufacturer_profile_path.as_deref(), Some(d.join("hersteller/e3dc.json").as_path()));
    assert_no_victron_map("e3dc", &l.effective_config);
    assert_eq!(
        l.effective().write_safety(),
        WriteSafety::Blocked { reason: WriteBlockReason::ManufacturerProfileError, manufacturer: Some("e3dc".into()) }
    );
    // Der Betreiber-Schalter bleibt, schreibt aber nichts: es gibt keine Ziele.
    assert_eq!(l.effective_config["dvControl"]["enabled"], json!(true));
    assert!(l.effective().control_write().expect("typed").is_empty());
}

#[test]
fn ungueltige_id_liest_keine_datei_ausserhalb_von_hersteller() {
    let d = work("ungueltige-id");
    shipped(&d, "victron");
    // Läge eine Datei unter dem Pfad, den eine naive Verkettung bauen würde, darf sie nicht geladen werden.
    std::fs::write(d.join("victron.json"), std::fs::read(repo().join("testdata/hersteller/victron.json")).expect("r")).expect("w");
    let cfg = write_cfg(&d, &json!({"manufacturer": "../victron"}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(!l.valid);
    assert_eq!(l.parse_error_kind, Some(ParseErrorKind::ProfileId));
    assert_eq!(l.manufacturer_profile_path, None);
    assert!(l.manufacturer_profile.is_none());
    assert_no_victron_map("../victron", &l.effective_config);
    assert!(l.warnings.iter().any(|w| w.starts_with("manufacturer: not a valid profile id")), "{:?}", l.warnings);
    assert!(matches!(l.effective().write_safety(), WriteSafety::Blocked { reason: WriteBlockReason::ManufacturerProfileError, .. }));
}

#[test]
fn id_wird_getrimmt_und_klein_geschrieben() {
    let d = work("id-schreibweise");
    shipped(&d, "e3dc");
    let cfg = write_cfg(&d, &json!({"manufacturer": "  E3DC "}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert_eq!(l.raw_config["manufacturer"], json!("e3dc"));
    assert!(l.valid, "{:?}", l.parse_error);
    assert!(l.manufacturer_profile.is_some());
}

#[test]
fn leeres_profil_ist_ungueltig() {
    for (id, keeps_victron_map) in [("victron", true), ("acme", false)] {
        let d = work(&format!("leer-{id}"));
        with_profile(&d, id, " \n\t ");
        let cfg = write_cfg(&d, &json!({"manufacturer": id}));
        let l = load_config_file_at(&cfg, NOW).expect("load");
        assert!(!l.valid, "{id}: leeres Profil muss ungültig sein");
        assert_eq!(l.parse_error_kind, Some(ParseErrorKind::ProfileEmpty), "{id}");
        assert_eq!(l.manufacturer_profile_error.as_deref(), Some("manufacturer profile is empty"));
        assert!(matches!(l.effective().write_safety(), WriteSafety::Blocked { .. }), "{id}");
        if keeps_victron_map {
            // Victron behält die Werkskarte zum Lesen; Schreiben sperrt writeSafety (Node R-T2.1).
            assert_eq!(l.effective_config["meter"]["address"], json!(820));
        } else {
            assert_no_victron_map(id, &l.effective_config);
        }
    }
}

#[test]
fn nicht_victron_ohne_schreibbloecke_erbt_keine_werkskarte() {
    let d = work("ohne-bloecke");
    with_profile(
        &d,
        "acme",
        r#"{"victron":{"transport":"modbus","port":502,"unitId":1},"points":{"soc":{"enabled":true,"fc":3,"address":100}}}"#,
    );
    let cfg = write_cfg(&d, &json!({"manufacturer": "acme", "victron": {"host": "192.0.2.11"}, "dvControl": {"enabled": true}}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(l.valid);
    let eff = &l.effective_config;
    assert_eq!(eff["controlWrite"], json!({}));
    // Leerer Block; applyVictronDefaults trägt nur die Verbindung nach (wie Node), kein Register.
    assert_eq!(eff["meter"], json!({"host": "192.0.2.11", "port": 502, "unitId": 1}));
    assert_eq!(
        eff["dvControl"],
        json!({"enabled": true, "negativePriceProtection": {"enabled": true}}),
        "nur die Betreiber-Entscheidungen, keine Ziele"
    );
    assert!(addresses(eff).iter().all(|a| !VICTRON_WRITE_REGS.contains(a)), "{:?}", addresses(eff));
    assert_eq!(l.effective().write_safety(), WriteSafety::Open);
}

#[test]
fn gueltige_victron_config_ist_offen_und_victron_ohne_profil_gesperrt() {
    let d = work("victron-ok");
    shipped(&d, "victron");
    let cfg = write_cfg(&d, &json!({"victron": {"host": "192.0.2.1"}}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(l.valid);
    assert!(l.effective_config.get("writeSafety").is_none(), "gültig = kein Feld (wie Node)");
    assert_eq!(l.effective().write_safety(), WriteSafety::Open);

    let d = work("victron-ohne-profil");
    let cfg = write_cfg(&d, &json!({"victron": {"host": "192.0.2.1"}}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(!l.valid);
    assert_eq!(l.effective_config["writeSafety"], json!({"ok": false, "reason": "manufacturer_profile_error", "manufacturer": "victron"}));
}

#[test]
fn write_safety_im_zweifel_gesperrt() {
    use dvhub_config::EffectiveConfig;
    let ws = |v: Value| EffectiveConfig::new(json!({ "writeSafety": v })).write_safety();
    assert_eq!(
        ws(json!({"ok": false, "reason": "config_broken", "manufacturer": "victron"})),
        WriteSafety::Blocked { reason: WriteBlockReason::ConfigBroken, manufacturer: Some("victron".into()) }
    );
    assert_eq!(
        ws(json!({"ok": false, "reason": "config_invalid"})),
        WriteSafety::Blocked { reason: WriteBlockReason::ConfigInvalid, manufacturer: None }
    );
    assert_eq!(ws(json!({"ok": true})), WriteSafety::Open);
    // Node (`ws?.ok !== false` → open) wäre hier offen; Rust sperrt Unlesbares (sichere Seite).
    for bad in [json!({}), json!({"ok": "false"}), json!("kaputt"), json!(null), json!({"ok": false, "reason": "neu"})] {
        assert!(matches!(ws(bad.clone()), WriteSafety::Blocked { reason: WriteBlockReason::Unrecognized, .. }), "{bad} muss sperren");
    }
}

/// C10: `readOnly` im Profil – jeder gesetzte Wert außer `false`/`null` macht das Profil zum Nur-Lese-Profil
/// (Node config-model.js:485-490 @ 8c0f34ea, sichere Seite, bei der Durchsicht vom 18.11. festgelegt).
#[test]
fn read_only_profil_hat_keine_schreibziele() {
    let profile = |ro: &str| {
        format!(
            r#"{{{ro}"victron":{{"transport":"modbus","port":502,"unitId":1}},
               "controlWrite":{{"gridSetpointW":{{"enabled":true,"fc":6,"address":4000,"writeType":"int16"}}}},
               "dvControl":{{"enabled":true,"feedExcessDcPv":{{"enabled":true,"fc":6,"address":4001}}}}}}"#
        )
    };
    for (ro, read_only) in [
        (r#""readOnly":true,"#, true),
        (r#""readOnly":"true","#, true),
        (r#""readOnly":1,"#, true),
        (r#""readOnly":0,"#, true),
        (r#""readOnly":"","#, true),
        (r#""readOnly":"nein","#, true),
        (r#""readOnly":false,"#, false),
        (r#""readOnly":null,"#, false),
        ("", false),
    ] {
        let d = work(&format!("readonly-{}", ro.len()));
        with_profile(&d, "acme", &profile(ro));
        let cfg = write_cfg(&d, &json!({"manufacturer": "acme", "dvControl": {"enabled": true}}));
        let l = load_config_file_at(&cfg, NOW).expect("load");
        assert!(l.valid, "{ro}");
        let eff = &l.effective_config;
        if read_only {
            assert_eq!(eff["controlWrite"], json!({}), "{ro}");
            assert_eq!(eff["dvControl"], json!({"enabled": false, "negativePriceProtection": {"enabled": false}}), "{ro}");
        } else {
            assert_eq!(eff["controlWrite"]["gridSetpointW"]["address"], json!(4000), "{ro}");
            assert_eq!(eff["dvControl"]["feedExcessDcPv"]["address"], json!(4001), "{ro}");
        }
    }
}

/// C11: Das Victron-Punktmodell (acPv-Adressen 808–816, pvCoupling) gilt nur für Victron oder MQTT. Bei
/// Fronius/Deye las die Zwangsadresse sonst Register 808 am fremden Gerät, und „Nur AC“ schaltete PV ab.
#[test]
fn victron_punktmodell_nur_fuer_victron_oder_mqtt() {
    for (id, model) in [("victron", true), ("bridge-mqtt", true), ("fronius", false), ("deye-lv", false)] {
        let d = work(&format!("punktmodell-{id}"));
        shipped(&d, id);
        let cfg = write_cfg(&d, &json!({"manufacturer": id, "pvCoupling": "ac", "victron": {"host": "192.0.2.15", "acPvSource": "grid"}}));
        let l = load_config_file_at(&cfg, NOW).expect("load");
        assert!(l.valid, "{id}: {:?}", l.parse_error);
        let prof: Value = serde_json::from_str(&std::fs::read_to_string(d.join(format!("hersteller/{id}.json"))).expect("r")).expect("j");
        let pts = &l.effective_config["points"];
        if model {
            assert_eq!(pts["acPvL1W"]["address"], json!(811), "{id}: acPvSource grid");
            assert_eq!(pts["pvPowerW"]["enabled"], json!(false), "{id}: Nur AC schaltet pvPowerW ab");
        } else {
            assert_eq!(pts["acPvL1W"].get("address"), prof["points"]["acPvL1W"].get("address"), "{id}: Profiladresse bleibt");
            assert_eq!(pts["pvPowerW"]["enabled"], prof["points"]["pvPowerW"]["enabled"], "{id}: pvCoupling greift nicht");
        }
    }
}

/// C3: kaputte config.json wird als `config.json.broken-<Zeit>` (0600) gesichert, gleicher Inhalt nur einmal,
/// ein anderer Inhalt zur selben Zeit bekommt `-1`; Speichern ist ohne `overwrite_broken` gesperrt.
#[test]
fn kaputte_config_wird_gesichert_und_nicht_ueberschrieben() {
    use dvhub_config::{SaveError, SaveOptions, is_config_file_broken, save_config_file_at, save_config_file_with};
    let d = work("kaputt");
    shipped(&d, "victron");
    let cfg = d.join("config.json");
    let list = |d: &Path| {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .expect("dir")
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("config.json.broken-"))
            .collect();
        v.sort();
        v
    };
    std::fs::write(&cfg, "{ kaputt").expect("w");
    assert!(is_config_file_broken(&cfg));
    let a = load_config_file_at(&cfg, NOW).expect("load");
    assert!(a.broken && !a.valid);
    assert!(matches!(a.effective().write_safety(), WriteSafety::Blocked { reason: WriteBlockReason::ConfigBroken, .. }));
    assert_eq!(a.broken_copy_path, Some(d.join("config.json.broken-2026-11-10T12-00-00")));
    load_config_file_at(&cfg, NOW).expect("load 2");
    assert_eq!(list(&d), ["config.json.broken-2026-11-10T12-00-00"], "gleicher Inhalt nur einmal");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(d.join("config.json.broken-2026-11-10T12-00-00")).expect("meta").permissions().mode() & 0o777;
        assert_eq!(m, 0o600);
    }
    std::fs::write(&cfg, "[1, 2]").expect("w");
    load_config_file_at(&cfg, NOW).expect("load 3");
    assert_eq!(list(&d), ["config.json.broken-2026-11-10T12-00-00", "config.json.broken-2026-11-10T12-00-00-1"]);

    let e = save_config_file_at(&cfg, &json!({}), NOW).expect_err("ohne Bestätigung gesperrt");
    assert!(matches!(e, SaveError::ConfigBroken { broken_copy_path: Some(_), .. }), "{e}");
    assert_eq!(std::fs::read_to_string(&cfg).expect("r"), "[1, 2]", "kaputte Datei bleibt unangetastet");
    let ok = save_config_file_with(
        &cfg,
        &json!({"victron": {"host": "192.0.2.1"}}),
        NOW,
        SaveOptions { overwrite_broken: true, ..Default::default() },
    )
    .expect("mit Bestätigung");
    assert!(ok.valid && !ok.broken);
    assert_eq!(list(&d).len(), 2, "beim Überschreiben keine weitere Kopie");
}

/// Positivliste beim Laden: ein Profil mit unbekanntem Schlüssel zählt wie ein kaputtes (nur Rust; Node lädt
/// es und übergeht den Schlüssel still). Ungültig, `writeSafety` gesperrt, für Nicht-Victron keine Werkskarte.
#[test]
fn profil_mit_unbekanntem_schluessel_ist_ungueltig() {
    let d = work("positivliste");
    with_profile(
        &d,
        "acme",
        r#"{"victron":{"transport":"modbus","port":502,"unitId":1},
            "points":{"soc":{"enabled":true,"fc":3,"address":100,"zukunft":1}},
            "controlWrite":{"gridSetpointW":{"enabled":true,"fc":6,"address":4000}}}"#,
    );
    let cfg = write_cfg(&d, &json!({"manufacturer": "acme"}));
    let l = load_config_file_at(&cfg, NOW).expect("load");
    assert!(!l.valid);
    assert_eq!(l.parse_error_kind, Some(ParseErrorKind::ProfileSchema));
    let mpe = l.manufacturer_profile_error.clone().unwrap_or_default();
    assert!(mpe.starts_with("manufacturer profile invalid: points.soc.zukunft"), "{mpe}");
    assert!(l.manufacturer_profile.is_none() && l.profile_report.is_none());
    assert_no_victron_map("acme", &l.effective_config);
    assert!(matches!(l.effective().write_safety(), WriteSafety::Blocked { reason: WriteBlockReason::ManufacturerProfileError, .. }));
}
