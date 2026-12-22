//! Beleg-Test: `build_compact_status` liest den Akku-Aktuator-Stand aus der Zustandsscheibe `batteryActuators`,
//! wenn `ctrl` ihn nicht trägt. Node ([`services/installer-portal-client.js` @84694cce], `buildControlsSummary`)
//! liest `ctrl.batteryActuators`; der Rust-Host veröffentlicht den Stand über [`HostEnv::publish_status`] in die
//! eigene Scheibe `Slice::BatteryActuators` (Besitzer `dvhub-actuators`, Schlüssel `"batteryActuators"`,
//! `crates/dvhub-core/src/state.rs` `Slice::key`), die [`dvhub_core::StateHub::status_map`] positionsgleich als
//! `/api/status`-Schlüssel trägt — `dvhub-mobile/src/compact_status.rs` `control_mode_info` setzt dahinter
//! `nn(ctrl.get("batteryActuators"), payload.get("batteryActuators"))` (ctrl gewinnt, Scheibe ist der Rückfall).
//!
//! Der Wert steht in genau dem Format von `BatteryActuatorHost::status_value()`
//! (`{<name>: {...act.status()}}`, `crates/dvhub-actuators/src/host.rs`); der deye-hp3-Stand (Vertrag A,
//! `crates/dvhub-actuators/src/battery_core.rs` `status()`) trägt u. a. `actuator`, `owns`, `error`.
//! Auswertung in `controls.controlMode`: `kind == "battery-actuator"`, `detail = {actuator, owns, foreign}`;
//! `foreign` ist `error` enthält `foreign_control`, und `writes` ist nur bei leerem `error` true.

use dvhub_mobile::compact_status::{Extras, build_compact_status};
use serde_json::{Value, json};

fn cfg() -> Value {
    json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "deye-hp3"}}})
}

const NOW_MS: i64 = 1_700_000_000_000;

/// `{<name>: {...act.status()}}` für einen besessenen deye-hp3 ohne Fehler (Standausschnitt wie
/// [`dvhub_actuators::battery_core::BatteryCore::status`], Vertrag A).
fn stand_owns() -> Value {
    json!({"deye-hp3": {
        "actuator": "deye-hp3",
        "owns": true,
        "target": null,
        "command": null,
        "lastDecision": null,
        "device": null,
        "blocked": null,
        "error": null,
        "pendingRestore": false,
        "writesToday": {}
    }})
}

/// `ctrl` ohne `batteryActuators`, dafür die Scheibe `batteryActuators` mit dem Stand → der Aktuator-Stand muss
/// `controls.controlMode` erreichen (owns aus der Scheibe, nicht null). Ohne den Scheiben-Rückfall in
/// `control_mode_info` wäre `detail.owns` null (Stand fehlt) — dann ist dieser Test rot.
#[test]
fn stand_kommt_aus_der_scheibe_wenn_ctrl_ihn_nicht_traegt() {
    let payload = json!({
        "ctrl": {},
        "batteryActuators": stand_owns(),
    })
    .as_object()
    .expect("payload")
    .clone();

    let out = build_compact_status(&cfg(), &payload, NOW_MS, false, &Extras::default());

    let cm = &out["controls"]["controlMode"];
    assert_eq!(cm["kind"], json!("battery-actuator"), "ems muss deye-hp3 als battery-actuator erkennen, war {cm}");
    assert_eq!(cm["detail"]["actuator"], json!("deye-hp3"), "war {cm}");
    assert_eq!(cm["detail"]["owns"], json!(true), "owns muss aus der Scheibe `batteryActuators` kommen, war {cm}");
    assert_eq!(cm["detail"]["foreign"], json!(false), "ohne foreign_control-Fehler, war {cm}");
    assert_eq!(cm["writes"], json!(true), "ohne Fehler darf geschrieben werden, war {cm}");
}

/// `ctrl.batteryActuators` ist gesetzt → dieser Wert gewinnt gegen die Scheibe (Node liest `ctrl.…` zuerst;
/// `nn(ctrl.get(…), payload.get(…))` in `control_mode_info`). Die Scheibe trägt hier einen anderen Stand
/// (owns:false, kein Fehler), `ctrl` den gegenteiligen (owns:true, Fehler `foreign_control`): der Output muss
/// `ctrl` zeigen. Würde die Scheibe VORrang haben, wären `owns`false und `foreign`false.
#[test]
fn ctrl_gewinnt_gegen_die_scheibe() {
    let payload = json!({
        "ctrl": {"batteryActuators": {"deye-hp3": {
            "actuator": "deye-hp3",
            "owns": true,
            "error": "foreign_control"
        }}},
        "batteryActuators": {"deye-hp3": {
            "actuator": "deye-hp3",
            "owns": false,
            "error": null
        }}
    })
    .as_object()
    .expect("payload")
    .clone();

    let out = build_compact_status(&cfg(), &payload, NOW_MS, false, &Extras::default());

    let cm = &out["controls"]["controlMode"];
    assert_eq!(cm["kind"], json!("battery-actuator"), "war {cm}");
    assert_eq!(cm["detail"]["owns"], json!(true), "ctrl.batteryActuators muss den Stand liefern, war {cm}");
    assert_eq!(cm["detail"]["foreign"], json!(true), "foreign_control aus ctrl muss auswerten, war {cm}");
    assert_eq!(cm["writes"], json!(false), "Fehler in ctrl.batteryActuators unterdrückt das Schreiben, war {cm}");
}

/// SMA (Vertrag P): Der Aktuator ist eingetragen, aber ohne beide Schalter nicht eingerichtet (`configured: false`),
/// oder er steht nach „Akku folgt nicht“ unter Sperre (`lockout`). Dann schreibt DVhub nicht, auch ohne `error`.
#[test]
fn sma_ohne_freigabe_oder_unter_sperre_schreibt_nicht() {
    let cfg = json!({"controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sma-speedwire"}}});
    for (name, st) in [
        ("aus", json!({"actuator": "sma-speedwire", "configured": false, "owns": false, "error": null})),
        (
            "sperre",
            json!({"actuator": "sma-speedwire", "configured": true, "owns": false, "error": null,
                   "lockout": {"reason": "Akku folgt nicht – anderes Energiemanagement?", "at": 1}}),
        ),
    ] {
        let payload = json!({"ctrl": {}, "batteryActuators": {"sma-speedwire": st}}).as_object().expect("payload").clone();
        let out = build_compact_status(&cfg, &payload, NOW_MS, false, &Extras::default());
        assert_eq!(out["controls"]["controlMode"]["writes"], json!(false), "{name}: {}", out["controls"]["controlMode"]);
    }
    let ok = json!({"ctrl": {}, "batteryActuators": {"sma-speedwire": {"actuator": "sma-speedwire", "configured": true, "owns": true, "error": null}}});
    let out = build_compact_status(&cfg, ok.as_object().expect("payload"), NOW_MS, false, &Extras::default());
    assert_eq!(out["controls"]["controlMode"]["writes"], json!(true));
}
