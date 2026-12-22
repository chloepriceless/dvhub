//! Befund V-REST1 (Sungrow-Tageszähler): `LocalZone::process()` folgt der gemerkten Systemzeitzone, nicht nur `TZ`.
use dvhub_core::time::LocalZone;

#[test]
fn prozesszone_folgt_der_konfigurierten_zone() {
    let mut cfg = serde_json::json!({"schedule": {"timezone": "UTC"}});
    dvhub_config::system_timezone::apply_system_time_zone(&mut cfg, dvhub_config::system_timezone::process_time_zone());
    assert_eq!(LocalZone::process(), LocalZone::Utc);
    let mut cfg = serde_json::json!({"schedule": {"timezone": "Europe/Berlin"}});
    dvhub_config::system_timezone::apply_system_time_zone(&mut cfg, dvhub_config::system_timezone::process_time_zone());
    assert_eq!(LocalZone::process(), LocalZone::Berlin);
}
