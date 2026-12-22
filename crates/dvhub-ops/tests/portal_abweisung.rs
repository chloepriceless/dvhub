//! Ein 401 des Portals trennt die Anlage nicht sofort (Gesamtreview O2-1, Box-Seite). Portal = Attrappe auf 127.0.0.1.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::extract::{Json, State};
use dvhub_core::http::json as http_json;
use dvhub_core::{Clock, Ctx, FakeClock, Paths, empty_config};
use dvhub_ops::installer_client;
use dvhub_ops::installer_poller::InstallerPoller;
use http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const T0: i64 = 1_735_689_600_000; // 2025-01-01T00:00:00Z
const MIN: i64 = 60_000;
const STD: i64 = 60 * MIN;

#[derive(Default)]
struct Portal {
    antwort: Mutex<Option<(u16, Value)>>,
    anfragen: Mutex<Vec<Value>>,
}
async fn poll(State(p): State<Arc<Portal>>, Json(b): Json<Value>) -> axum::response::Response {
    p.anfragen.lock().unwrap().push(b);
    let (s, v) = p.antwort.lock().unwrap().clone().unwrap_or((200, json!({ "ok": true, "approved": true, "commands": [] })));
    http_json(StatusCode::from_u16(s).unwrap(), &v)
}

struct Rig {
    ctx: Ctx,
    clock: Arc<FakeClock>,
    portal: Arc<Portal>,
    dir: std::path::PathBuf,
}
impl Rig {
    async fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("dvhub-portal-abweisung-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("appliance-id"), format!("appliance-{tag}")).unwrap();
        let portal = Arc::new(Portal::default());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let app = axum::Router::new().route("/api/poll", axum::routing::post(poll)).with_state(portal.clone());
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        let sc = json!({ "portalUrl": url, "applianceToken": format!("tok-{tag}"), "approved": true, "pairedAt": "2024-12-31T00:00:00.000Z",
                         "lastPollAt": null, "lastError": null, "zukunft": 1 });
        std::fs::write(dir.join("installer-portal-client.json"), sc.to_string()).unwrap();
        let cfg = json!({ "installerPortal": { "enabled": true } });
        let mut c = empty_config(dir.join("config.json"));
        c.raw_config = cfg.clone();
        c.effective_config = cfg;
        let clock = Arc::new(FakeClock::new(T0));
        let ctx = Ctx::for_tests(c, clock.clone(), Paths::for_tests(&dir));
        Self { ctx, clock, portal, dir }
    }
    fn antwort(&self, a: Option<(u16, Value)>) {
        *self.portal.antwort.lock().unwrap() = a;
    }
    fn anfragen(&self) -> usize {
        self.portal.anfragen.lock().unwrap().len()
    }
    fn datei(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.dir.join("installer-portal-client.json")).unwrap()).unwrap()
    }
    fn ereignisse(&self, name: &str) -> usize {
        self.ctx.events.recent(500).iter().filter(|e| e.event == name).count()
    }
    /// `dauer` lang im 30-s-Takt abrufen; jeder Takt mit neuem Abrufer (wie nach einem Neustart).
    async fn takte(&self, dauer: i64) -> Value {
        let ende = self.clock.now_ms() + dauer;
        let mut letzte = Value::Null;
        while self.clock.now_ms() < ende {
            self.clock.set(self.clock.now_ms() + 30_000);
            let r = InstallerPoller::default().poll_once(&self.ctx).await;
            if r.get("skipped").is_none() || r["reason"] == "revoked" {
                letzte = r;
            }
        }
        letzte
    }
}
fn nein() -> Option<(u16, Value)> {
    Some((401, json!({ "ok": false, "error": "appliance_token_invalid" })))
}

#[tokio::test]
async fn portal_stoerung_trennt_nicht() {
    let rig = Rig::new("stoerung").await;
    rig.antwort(nein());
    let r = InstallerPoller::default().poll_once(&rig.ctx).await;
    assert_eq!(r, json!({ "ok": false, "error": "token_rejected", "count": 1 }));
    // Anzeige: noch gekoppelt, mit Grund.
    let st = installer_client::status(&rig.ctx);
    assert_eq!((&st["paired"], &st["revoked"]), (&json!(true), &json!(false)), "{st}");
    assert!(st["lastError"].as_str().unwrap().contains("versucht es weiter"));
    assert_eq!(st["authRejected"], json!({ "since": "2025-01-01T00:00:00.000Z", "count": 1, "endsAt": "2025-01-02T00:00:00.000Z" }));
    // 20 Stunden gestört: weiter gekoppelt, aber nicht alle 30 s gefragt und ohne Anlagendaten.
    rig.takte(20 * STD).await;
    assert_eq!(installer_client::status(&rig.ctx)["revoked"], false);
    let n = rig.anfragen();
    assert!((10..=60).contains(&n), "{n} Anfragen in 20 h");
    let erste = rig.portal.anfragen.lock().unwrap()[0].clone();
    assert!(erste.get("license").is_some());
    let spaeter = rig.portal.anfragen.lock().unwrap()[n - 1].clone();
    assert_eq!(spaeter, json!({ "applianceId": "appliance-stoerung" }));
    assert_eq!(rig.ereignisse("installer_portal_token_rejected"), 1, "nur ein Eintrag");
    // Portal repariert: spätestens nach 30 min von selbst wieder da, die Zählung ist gelöscht.
    rig.antwort(None);
    rig.takte(31 * MIN).await;
    let st = installer_client::status(&rig.ctx);
    assert_eq!((&st["revoked"], &st["lastError"], st.get("authRejected")), (&json!(false), &Value::Null, None), "{st}");
    assert_eq!(rig.datei()["zukunft"], 1);
    assert_eq!(rig.ereignisse("installer_portal_token_accepted_again"), 1);
    // Ein neues 401 beginnt von vorn.
    rig.antwort(nein());
    rig.takte(30_000).await;
    assert_eq!(installer_client::status(&rig.ctx)["authRejected"]["count"], 1);
    assert_eq!(installer_client::status(&rig.ctx)["revoked"], false);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[tokio::test]
async fn bestaetigte_ablehnung_beendet_die_kopplung() {
    let rig = Rig::new("bestaetigt").await;
    rig.antwort(nein());
    rig.takte(25 * STD).await;
    let st = installer_client::status(&rig.ctx);
    assert_eq!((&st["revoked"], &st["lastError"], st.get("authRejected")), (&json!(true), &json!("token_invalid"), None), "{st}");
    assert_eq!(rig.ereignisse("installer_portal_poll_revoked"), 1);
    let n = rig.anfragen();
    assert_eq!(InstallerPoller::default().poll_once(&rig.ctx).await["reason"], "revoked");
    assert_eq!(rig.anfragen(), n);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Zeit allein genügt nicht: Box lag nach dem ersten 401 zwei Tage aus.
#[tokio::test]
async fn lange_aus_zaehlt_nicht_als_bestaetigung() {
    let rig = Rig::new("aus").await;
    rig.antwort(nein());
    rig.takte(30_000).await;
    rig.clock.set(rig.clock.now_ms() + 48 * STD);
    rig.takte(MIN).await;
    assert_eq!(installer_client::status(&rig.ctx)["revoked"], false);
    // Die Zählung beginnt von vorn, also auch der Abstand (30 s): zwei Abrufe in dieser Minute.
    assert_eq!(rig.anfragen(), 3);
    assert_eq!(installer_client::status(&rig.ctx)["authRejected"]["count"], 2);
    let _ = std::fs::remove_dir_all(&rig.dir);
}

#[tokio::test]
async fn abgelehnt_im_portal_gilt_sofort_fremdes_410_nicht() {
    let rig = Rig::new("abgelehnt").await;
    rig.antwort(Some((410, json!({ "ok": false }))));
    rig.takte(30_000).await;
    assert_eq!(installer_client::status(&rig.ctx)["revoked"], false);
    rig.antwort(Some((410, json!({ "ok": false, "error": "pairing_declined" }))));
    rig.takte(MIN).await;
    let st = installer_client::status(&rig.ctx);
    assert_eq!((&st["revoked"], &st["lastError"]), (&json!(true), &json!("pairing_declined")));
    let _ = std::fs::remove_dir_all(&rig.dir);
}

/// Nur eine zusammenhängende Ablehnung zählt: 3 h abgelehnt, dann 30 h etwas anderes, dann wieder abgelehnt.
#[tokio::test]
async fn unterbrochene_ablehnung_beginnt_von_vorn() {
    let gestoert = || Some((503, json!({ "ok": false, "error": "portal_data_lost" })));
    for (tag, dazwischen) in [("stoerung503", gestoert()), ("boxaus", None)] {
        let rig = Rig::new(tag).await;
        rig.antwort(nein());
        rig.takte(3 * STD).await;
        assert!(installer_client::status(&rig.ctx)["authRejected"]["count"].as_i64() >= Some(10), "genug Ablehnungen, nur zu kurz");
        if dazwischen.is_some() {
            rig.antwort(dazwischen);
            rig.takte(30 * STD).await;
            assert_eq!(installer_client::status(&rig.ctx).get("authRejected"), None, "andere Antwort beendet die Zählung");
        } else {
            rig.clock.set(rig.clock.now_ms() + 30 * STD);
        }
        rig.antwort(nein());
        rig.takte(30_000).await;
        let st = installer_client::status(&rig.ctx);
        assert_eq!((&st["revoked"], &st["authRejected"]["count"]), (&json!(false), &json!(1)), "{tag}: {st}");
        rig.takte(22 * STD).await;
        assert_eq!(installer_client::status(&rig.ctx)["revoked"], false, "{tag}: neue Frist");
        rig.takte(3 * STD).await;
        assert_eq!(installer_client::status(&rig.ctx)["revoked"], true, "{tag}: jetzt bestätigt");
        assert_eq!(rig.ereignisse("installer_portal_token_rejected"), 1, "{tag}: nicht bei jedem Wechsel ein Eintrag");
        let _ = std::fs::remove_dir_all(&rig.dir);
    }
}

/// Uhr springt vor (Start ohne Uhrzeit) oder zurück: Der Sprung zählt nicht zur Frist.
#[tokio::test]
async fn uhrsprung_verkuerzt_die_frist_nicht() {
    for (tag, start) in [("uhrvor", T0 - 1000 * 24 * STD), ("uhrzurueck", T0 + 1000 * 24 * STD)] {
        let rig = Rig::new(tag).await;
        rig.antwort(nein());
        rig.clock.set(start);
        rig.takte(4 * STD).await;
        rig.clock.set(T0);
        rig.takte(4 * STD).await;
        let st = installer_client::status(&rig.ctx);
        assert_eq!(st["revoked"], false, "{tag}: {st}");
        rig.takte(21 * STD).await;
        assert_eq!(installer_client::status(&rig.ctx)["revoked"], true, "{tag}: Frist läuft ab dem Sprung neu");
        let _ = std::fs::remove_dir_all(&rig.dir);
    }
}
