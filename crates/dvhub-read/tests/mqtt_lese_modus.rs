//! Lese-Modus: der MQTT-Schreibgriff sendet nie (eigener Prozess, weil `force_read_only` prozessweit gilt).

use dvhub_io::mqtt::{MqttTransport, TransportConfig, system_time_source};
use dvhub_read::mqtt_broker::MiniBroker;
use serde_json::json;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transport_lese_modus_schreibt_nie() {
    let b = MiniBroker::start(0).await.expect("start");
    let port = b.local_addr().port();
    let victron = json!({"mqtt": {"schema": "dvhub", "broker": format!("mqtt://127.0.0.1:{port}")}});
    let t = MqttTransport::new(TransportConfig::from_victron(&victron, None, None), system_time_source(), None);
    t.init().await.expect("init");
    dvhub_io::guard::force_read_only();
    let wr = t.writer();
    let e = wr.publish("dvhub/control/grid_setpoint_w/set", b"-40".to_vec(), 0).expect_err("Lese-Modus");
    assert!(e.0, "nachweislich nicht gesendet");
    assert!(e.1.contains("Lese-Modus"), "{}", e.1);
    t.destroy();
}
