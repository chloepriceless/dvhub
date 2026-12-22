//! Vorgabe-Zeitraum von `/api/telemetry/series` folgt der Anlagenzeitzone (Befund P2 18-lesen-sungrow). Eigene Datei, weil
//! die Zone für den ganzen Prozess gilt.

use dvhub_core::Ctx;
use dvhub_core::ports::{PortResult, TelemetryQuery};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Abfrage(Mutex<Vec<(String, String)>>);

#[async_trait::async_trait]
impl TelemetryQuery for Abfrage {
    async fn query_series(&self, _k: &[String], start: &str, end: &str, _m: Option<i64>, _b: Option<i64>) -> PortResult<Vec<Value>> {
        self.0.lock().expect("l").push((start.into(), end.into()));
        Ok(vec![])
    }
}

#[tokio::test]
async fn heutiger_tag_in_der_anlagenzeitzone() {
    // 2025-12-05T23:30Z: in Berlin schon der 6., in UTC noch der 5.
    let now = dvhub_types::jsdate::date_parse("2025-12-05T23:30:00Z").expect("t");
    for (zone, start, end) in [
        ("UTC", "2025-12-05T00:00:00.000Z", "2025-12-06T00:00:00.000Z"),
        ("Europe/Berlin", "2025-12-05T23:00:00.000Z", "2025-12-06T23:00:00.000Z"),
    ] {
        let mut l = dvhub_core::empty_config("/nicht/da/config.json");
        l.effective_config = json!({ "schedule": { "timezone": zone } });
        let c = Ctx::for_tests(l.clone(), Arc::new(dvhub_types::FakeClock::new(now)), dvhub_core::paths::Paths::for_tests("/tmp/p05-zone"));
        c.config.publish(l);
        let q = Arc::new(Abfrage::default());
        c.ports.telemetry_query.install(q.clone());
        let routes = dvhub_read::routes(&c);
        let r = routes.iter().find(|r| matches!(r.meta.path, dvhub_core::http::PathMatch::Exact("/api/telemetry/series"))).expect("Route");
        let req = http::Request::get("/api/telemetry/series").body(axum::body::Body::empty()).expect("Anfrage");
        assert_eq!(r.handler.call(req, c.clone()).await.status(), 200);
        assert_eq!(q.0.lock().expect("l")[0], (start.to_string(), end.to_string()), "{zone}");
    }
}
