//! Poll-Körper des Installateur-Portals (Node `doPoll` in `services/installer-portal-client.js` @84694cce): `runtime`,
//! `support`, `status` (nur mit Pro), `dayReport` (nur mit Pro, nachgeholt, höchstens 31 Tage zurück, einer je Poll) und
//! das Merken des gemeldeten Tages. Portal und Historie sind Attrappen auf 127.0.0.1 bzw. im Speicher.

use async_trait::async_trait;
use axum::extract::{Json, State};
use axum::response::Response;
use dvhub_core::http::json as http_json;
use dvhub_core::ports::{HistorySummaryRead, PortalCompactStatus};
use dvhub_core::{Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_poller::{InstallerPoller, LicenseGate};
use http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

const NOW_MS: i64 = 1_736_000_000_000; // 2025-01-04T14:13:20Z

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Pro(bool);
impl LicenseGate for Pro {
    fn pro_active(&self) -> bool {
        self.0
    }
    fn support_eligible(&self) -> bool {
        self.0
    }
}

struct Status;
impl PortalCompactStatus for Status {
    fn compact_status(&self) -> Option<Value> {
        Some(json!({ "soc": 55, "controls": {} }))
    }
}

#[derive(Default)]
struct Hist {
    asked: Mutex<Vec<(String, String)>>,
}
#[async_trait]
impl HistorySummaryRead for Hist {
    async fn summary(&self, view: &str, date: &str) -> Option<Value> {
        lock(&self.asked).push((view.to_string(), date.to_string()));
        Some(json!({ "kpis": { "netEur": 1.005, "exportRevenueEur": "2.5", "importCostEur": null, "exportKwh": 12.345, "pvKwh": 30,
                               "dvRevenueEur": null, "marketPremiumEur": 0.1234, "dvRevenueCtKwh": 7.777 }, "geheim": "nicht senden" }))
    }
}

async fn p_poll(State(st): State<Arc<Mutex<Vec<Value>>>>, Json(b): Json<Value>) -> Response {
    lock(&st).push(b);
    http_json(StatusCode::OK, &json!({ "ok": true, "approved": true, "commands": [] }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn poll_koerper_wie_node() {
    let dir = std::env::temp_dir().join(format!("dvhub-p16-pollbody-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp");
    std::fs::write(dir.join("appliance-id"), "appliance-body-01").expect("appliance-id");
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("listener");
    let addr = l.local_addr().expect("addr");
    let app = axum::Router::new().route("/api/poll", axum::routing::post(p_poll)).with_state(seen.clone());
    tokio::spawn(async move {
        let _ = axum::serve(l, app).await;
    });
    let cfg = json!({ "installerPortal": { "enabled": true } });
    std::fs::write(dir.join("config.json"), cfg.to_string()).expect("config");
    let mut lc = empty_config(dir.join("config.json"));
    lc.raw_config = cfg.clone();
    lc.effective_config = cfg;
    let ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(NOW_MS)), Paths::for_tests(&dir));
    let hist = Arc::new(Hist::default());
    ctx.ports.portal_compact_status.install(Arc::new(Status));
    ctx.ports.history_summary.install(hist.clone());
    let side = json!({ "portalUrl": format!("http://{addr}"), "applianceToken": "tok-b", "approved": true, "pairedAt": "2025-01-01T00:00:00.000Z",
                       "lastPollAt": null, "lastError": null, "lastDayReported": "2025-01-01" });
    std::fs::write(dir.join("installer-portal-client.json"), side.to_string()).expect("sidecar");

    // ── Ohne Pro: Lizenz, runtime, support – aber status null und kein dayReport ──
    let free = InstallerPoller::new(Arc::new(Pro(false)));
    assert_eq!(free.poll_once(&ctx).await["ok"], json!(true));
    let b = lock(&seen).pop().expect("poll");
    assert_eq!(b["applianceId"], json!("appliance-body-01"));
    assert!(b["license"].is_object() || b["license"].is_null());
    for k in ["kind", "label", "os", "arch", "version"] {
        assert!(b["runtime"].get(k).is_some(), "runtime.{k}");
    }
    assert_eq!(b["runtime"].as_object().expect("obj").len(), 5, "nur Nodes Felder");
    assert!(b.get("support").is_some());
    assert_eq!(b["status"], Value::Null, "ohne Pro kein Status");
    assert!(b.get("dayReport").is_none(), "ohne Pro kein Tagesbericht");
    assert!(lock(&hist.asked).is_empty());

    // ── Mit Pro: Status; Tagesbericht wird im Hintergrund gerechnet und mit dem NÄCHSTEN Poll mitgeschickt ──
    let pro = InstallerPoller::new(Arc::new(Pro(true)));
    pro.poll_once(&ctx).await;
    let b = lock(&seen).pop().expect("poll");
    assert_eq!(b["status"], json!({ "soc": 55, "controls": {} }));
    assert!(b.get("dayReport").is_none(), "der Poll wartet nie auf den Bericht");
    for _ in 0..100 {
        if !lock(&hist.asked).is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // Nächster zu meldender Tag nach 2025-01-01 ist der 02.01. (nachgeholt); kein Monatswert (nicht der neueste, kein Monatsende).
    assert_eq!(*lock(&hist.asked), vec![("day".to_string(), "2025-01-02".to_string())]);
    pro.poll_once(&ctx).await;
    let b = lock(&seen).pop().expect("poll");
    assert_eq!(
        b["dayReport"],
        json!({ "day": "2025-01-02", "netEur": 1, "exportRevenueEur": 2.5, "importCostEur": null, "exportKwh": 12.35, "pvKwh": 30, "month": null }),
        "gerundet wie Node (num2), keine weiteren Felder"
    );
    // Nach der Meldung gilt der Tag als gemeldet; der nächste ist der 03.01.
    let sc: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("installer-portal-client.json")).expect("sidecar")).expect("json");
    assert_eq!(sc["lastDayReported"], json!("2025-01-02"));
    pro.poll_once(&ctx).await;
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    // Der 03.01. ist gestern, also der neueste Tag: Tageswert und zusätzlich der Monatswert.
    assert_eq!(
        *lock(&hist.asked),
        vec![
            ("day".to_string(), "2025-01-02".to_string()),
            ("day".to_string(), "2025-01-03".to_string()),
            ("month".to_string(), "2025-01-01".to_string())
        ]
    );

    // ── Neuester Tag: der Bericht trägt den Monatswert ──
    let mut s2 = sc;
    s2["lastDayReported"] = json!("2025-01-02");
    std::fs::write(dir.join("installer-portal-client.json"), s2.to_string()).expect("sidecar");
    lock(&hist.asked).clear();
    pro.poll_once(&ctx).await; // der schon gerechnete Bericht liegt bereit
    let b = lock(&seen).pop().expect("poll");
    assert_eq!(b["dayReport"]["day"], json!("2025-01-03"));
    let m = &b["dayReport"]["month"];
    assert_eq!(m["month"], json!("2025-01"));
    assert_eq!(m["asOf"], json!("2025-01-04T14:13:20.000Z"));
    assert_eq!(m["dvRevenueEur"], json!(2.5), "dvRevenueEur ?? exportRevenueEur");
    assert_eq!(m["exportKwh"], json!(12), "exportKwh ganzzahlig (num0)");
    assert_eq!((m["marketPremiumEur"].clone(), m["dvRevenueCtKwh"].clone()), (json!(0.12), json!(7.78)));
    assert_eq!(m.as_object().expect("obj").len(), 7);
}
