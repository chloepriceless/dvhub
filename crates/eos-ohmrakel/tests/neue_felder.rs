//! Felder aus EOS v0.4.2, deren Kern-Logik noch nicht portiert ist (#1750 Standby; die PV-Ladegrenze #1692 ist portiert): der Leser nimmt den
//! Standardwert an (so liefert Python ihn bei DVhub-Standardwerten) und lehnt jeden anderen Wert ab.
#![allow(clippy::unwrap_used)]

use eos_ohmrakel::io::{inverter_params, search_settings};
use serde_json::{Value, json};

fn inverter() -> Value {
    json!({
        "max_power_w": "10000.0", "battery_index": 0, "dc_to_ac_efficiency": "0.95", "ac_to_dc_efficiency": "0.95",
        "dc_to_ac_efficiency_curve": null, "ac_to_dc_efficiency_curve": null, "max_ac_charge_power_w": null,
        "ac_charge_limits_total_charge": false, "dc_to_ac_efficiency_reference_load_fraction": "0.06",
    })
}

#[test]
fn standby_standardwert_gilt_anderer_wert_nicht() {
    assert!(inverter_params(&inverter(), "i").is_ok(), "ohne Feld (d461b80d)");
    let mut v = inverter();
    v["standby_power_w"] = json!("0.0");
    assert!(inverter_params(&v, "i").is_ok(), "0.0 wie v0.4.2");
    v["standby_power_w"] = json!("15.0");
    let e = inverter_params(&v, "i").unwrap_err();
    assert!(e.contains("standby_power_w") && e.contains("noch nicht portiert"), "{e}");
}

#[test]
fn pv_ladegrenze_je_akku_wird_gelesen() {
    // Ein gültiger Aufbau liegt in den Aufnahmen; hier genügt: das Feld wird je Akku gelesen (#1692), die Prüfung fällt erst an den
    // fehlenden Feldern.
    let e = search_settings(&json!({"battery_pv_limitable": [false, true]}), "s").unwrap_err();
    assert!(!e.contains("noch nicht portiert") && !e.contains("battery_pv_limitable"), "{e}");
    let e = search_settings(&json!({"battery_pv_limitable": [true, "ja"]}), "s").unwrap_err();
    assert!(e.contains("battery_pv_limitable"), "ein Wert, der kein Bool ist, wird abgelehnt: {e}");
}
