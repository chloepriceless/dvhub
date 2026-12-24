//! Not-Halt: Nachweis der Treiber, dass eine Ladung von DVhub stammt (T4-1). Echte OCPP-Zentrale mit Box auf 127.0.0.1, SmartEVSE und
//! WARP gegen aufgezeichnete Antworten.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::FakeIo;
use dvhub_devices::ocpp::{OcppApi, create_ocpp_adapter};
use dvhub_devices::ocpp_server::{OcppDeps, OcppServer};
use dvhub_devices::wallbox_io::Io;
use dvhub_devices::wallbox_smartevse::create_smartevse_adapter;
use dvhub_devices::wallbox_steps::StepOpts;
use dvhub_devices::wallbox_warp::create_warp_adapter;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

/// Die Kennung aus `StartTransaction` entscheidet; auch nach einer Neuverbindung der Box. „Unknown“ beim Löschen gilt als gelöscht.
#[tokio::test]
async fn ocpp_kennung_entscheidet_ueber_den_stopp() {
    for (port, tag, erwartet, action) in [
        (30881, "DVhub", vec!["RemoteStopTransaction", "ClearChargingProfile"], "stopped"),
        // IdToken ist laut Norm ohne Groß-/Kleinschreibung (CiString20); manche Boxen melden ihn verändert zurück.
        (30883, "DVHUB", vec!["RemoteStopTransaction", "ClearChargingProfile"], "stopped"),
        (30884, "dvhub", vec!["RemoteStopTransaction", "ClearChargingProfile"], "stopped"),
        (30882, "KARTE-1", vec!["ClearChargingProfile"], "released"),
    ] {
        let io: Io = Arc::new(FakeIo::new(&json!({})));
        let srv = OcppServer::new(OcppDeps {
            cfg: Arc::new(move || json!({"enabled": true, "host": "127.0.0.1", "port": port})),
            log: Arc::new(|_, _| {}),
            io: io.clone(),
            paused: Arc::new(|| false),
            now_ms: Arc::new(|| 1_700_000_000_000),
            call_timeout_ms: 1500,
        });
        assert_eq!(srv.start().await["started"], true);
        let api: Arc<dyn OcppApi> = srv.clone();
        let a = create_ocpp_adapter(Arc::new(|| json!({})), io, Arc::new(move || Some(api.clone())));
        let verbinde = || async {
            let mut r = format!("ws://127.0.0.1:{port}/ocpp/WB1").into_client_request().unwrap();
            r.headers_mut().insert("sec-websocket-protocol", "ocpp1.6".parse().unwrap());
            tokio_tungstenite::connect_async(r).await.unwrap().0
        };
        let mut ws = verbinde().await;
        for (n, was, p) in [
            ("1", "StartTransaction", json!({"connectorId": 1, "idTag": tag, "meterStart": 0, "timestamp": "2026-12-21T10:00:00Z"})),
            ("2", "StatusNotification", json!({"connectorId": 1, "status": "Charging", "errorCode": "NoError"})),
        ] {
            ws.send(Message::Text(json!([2, n, was, p]).to_string().into())).await.unwrap();
            ws.next().await.unwrap().unwrap();
        }
        drop(ws);
        let mut ws = verbinde().await;
        let box_ = tokio::spawn(async move {
            let mut seen: Vec<String> = Vec::new();
            while let Some(Ok(Message::Text(t))) = ws.next().await {
                let m: Value = serde_json::from_str(&t).unwrap();
                let was = m[2].as_str().unwrap().to_string();
                let st = if was == "ClearChargingProfile" { "Unknown" } else { "Accepted" };
                ws.send(Message::Text(json!([3, m[1], {"status": st}]).to_string().into())).await.unwrap();
                seen.push(was);
                if st == "Unknown" {
                    break;
                }
            }
            seen
        });
        assert_eq!(a.halt_release().await, json!({"ok": true, "action": action}));
        assert_eq!(box_.await.unwrap(), erwartet, "{tag}");
        srv.stop().await;
    }
}

#[tokio::test]
async fn smartevse_nur_eigener_strom_im_ladebetrieb_zaehlt() {
    let lage = |mode: i64, set: i64| {
        let d = json!({"mode_id": mode, "settings": {"current_min": 6, "current_max": 16, "override_current": set}});
        let io: Io = Arc::new(FakeIo::new(&json!({"http": {"GET /settings": [{"status": 200, "json": d}]}})));
        create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), io)
    };
    for (mode, set, active) in [(1, 160, true), (3, 160, true), (1, 100, false), (1, 0, false), (0, 160, false)] {
        assert_eq!(lage(mode, set).dvhub_state(&[16.0]).await, json!({"known": true, "active": active}), "{mode} {set}");
    }
    assert_eq!(lage(1, 160).dvhub_state(&[]).await["known"], false);
}

#[tokio::test]
async fn warp_nur_mit_eigenem_steuerplatz_und_strom() {
    let warp = |allowed: i64| {
        let http = json!({"GET /evse/state": [{"status": 200, "json": {"charger_state": 3, "allowed_charging_current": allowed}}],
            "POST /evse/external_enabled": [{"status": 200, "json": null}], "POST /evse/external_current": [{"status": 200, "json": null}]});
        let io: Io = Arc::new(FakeIo::new(&json!({"http": http})));
        create_warp_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), io)
    };
    let a = warp(16_000);
    assert_eq!(a.dvhub_state(&[16.0]).await["known"], false, "nach einem Neustart fehlt der Nachweis");
    assert_eq!(a.charge(16.0, &StepOpts::default()).await["ok"], true);
    assert_eq!(a.dvhub_state(&[16.0]).await, json!({"known": true, "active": true}));
    let b = warp(10_000);
    b.charge(16.0, &StepOpts::default()).await;
    assert_eq!(b.dvhub_state(&[16.0]).await["known"], false, "ein anderer Platz bestimmt den Strom");
}

/// Einmal gescheitertes Freigeben: der Nachweis bleibt, die Wiederholung gibt den Steuerplatz frei.
#[tokio::test]
async fn warp_gescheitertes_freigeben_laesst_sich_wiederholen() {
    let http = json!({"GET /evse/state": [{"status": 200, "json": {"charger_state": 3, "allowed_charging_current": 10_000}}],
        "POST /evse/external_enabled": [{"status": 200, "json": null}, {"status": 500, "text": ""}, {"status": 200, "json": null}],
        "POST /evse/external_current": [{"status": 200, "json": null}]});
    let fake = Arc::new(FakeIo::new(&json!({"http": http})));
    let a = create_warp_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
    let limited = StepOpts { limited: true, ..StepOpts::default() };
    assert_eq!(a.charge(10.0, &limited).await["ok"], true);
    assert_eq!(a.release().await["ok"], false);
    assert_eq!(a.dvhub_state(&[10.0]).await, json!({"known": true, "active": true}), "die Vorgabe steht noch");
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(a.dvhub_state(&[10.0]).await["known"], false, "freigegeben: nichts mehr von DVhub");
    let platz: Vec<Value> =
        fake.trace.lock().unwrap().iter().filter(|e| e["path"] == "/evse/external_enabled").map(|e| e["body"].clone()).collect();
    assert_eq!(platz, [json!({"enabled": true}), json!({"enabled": false}), json!({"enabled": false})]);
}

/// Nach einem gescheiterten Freigeben ist offen, ob der Steuerplatz noch belegt ist (Antwort verloren): die nächste begrenzte Ladung
/// setzt den Strom wie beim ersten Belegen auch nach dem Einschalten.
#[tokio::test]
async fn warp_nach_unklarem_freigeben_gilt_der_strom_auch_nach_dem_einschalten() {
    let http = json!({"POST /evse/external_enabled": [{"status": 200, "json": null}, {"destroy": true}, {"status": 200, "json": null}],
        "POST /evse/external_current": [{"status": 200, "json": null}]});
    let fake = Arc::new(FakeIo::new(&json!({"http": http})));
    let a = create_warp_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
    let limited = StepOpts { limited: true, ..StepOpts::default() };
    assert_eq!(a.charge(10.0, &limited).await["ok"], true);
    assert_eq!(a.release().await["ok"], false);
    fake.trace.lock().unwrap().clear();
    assert_eq!(a.charge(8.0, &limited).await["ok"], true);
    let wege: Vec<Value> = fake.trace.lock().unwrap().iter().map(|e| e["path"].clone()).collect();
    assert_eq!(wege, ["/evse/external_current", "/evse/external_enabled", "/evse/external_current"]);
}

/// SmartEVSE, vom Kunden auf `kunde` gestellt, von DVhub auf Normal; `posts` = Antworten auf „Freigeben“, `danach` = Modus der Box beim
/// zweiten Versuch.
fn smartevse_mit_modus(kunde: i64, danach: &[i64], posts: Value) -> (Arc<FakeIo>, dvhub_devices::wallbox_io::ChargerRef) {
    let lage = |m: i64| json!({"status": 200, "json": {"mode_id": m, "settings": {"current_min": 6, "current_max": 16, "override_current": if m == 1 { 100 } else { 0 }}}});
    let mut gets = vec![lage(kunde), lage(1)];
    gets.extend(danach.iter().map(|m| lage(*m)));
    let gut = json!([{"status": 200, "json": {}}]);
    let http = json!({"GET /settings": gets, "POST /settings?mode=1&override_current=100": gut,
        "POST /settings?disable_override_current=1": gut, "POST /settings?disable_override_current=1&mode=2": posts,
        "POST /settings?disable_override_current=1&mode=3": gut});
    let fake = Arc::new(FakeIo::new(&json!({"http": http})));
    let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
    (fake, a)
}

/// Einmal gescheitertes Freigeben: die Wiederholung stellt den Modus des Kunden trotzdem her.
#[tokio::test]
async fn smartevse_gescheitertes_freigeben_behaelt_den_modus_des_kunden() {
    let (fake, a) = smartevse_mit_modus(2, &[1, 1], json!([{"status": 500, "text": ""}, {"status": 200, "json": {}}]));
    assert_eq!(a.charge(10.0, &StepOpts::default()).await["ok"], true);
    assert_eq!(a.release().await["ok"], false);
    assert_eq!(a.dvhub_state(&[10.0]).await, json!({"known": true, "active": true}));
    assert_eq!(a.release().await["ok"], true);
    let letzter = fake.trace.lock().unwrap().last().unwrap()["path"].clone();
    assert_eq!(letzter, "/settings?disable_override_current=1&mode=2", "zurück auf „Solar“");
}

/// Freigeben kam an, nur die Antwort ging verloren: die Box steht wieder im Modus des Kunden, der Merker ist erledigt. Sonst stellte ein
/// späteres Freigeben auf einen längst überholten Modus.
#[tokio::test]
async fn smartevse_verlorene_antwort_laesst_keinen_alten_modus_zurueck() {
    // Danach stellt der Kunde auf „Smart“ (3); DVhub lädt dort und gibt frei.
    let (fake, a) = smartevse_mit_modus(2, &[2, 3], json!([{"destroy": true}]));
    assert_eq!(a.charge(10.0, &StepOpts::default()).await["ok"], true);
    assert_eq!(a.release().await["ok"], false);
    assert_eq!(a.dvhub_state(&[10.0]).await, json!({"known": true, "active": false}));
    assert_eq!(a.release().await["ok"], true);
    let letzter = fake.trace.lock().unwrap().last().unwrap()["path"].clone();
    assert_eq!(letzter, "/settings?disable_override_current=1", "der Modus des Kunden bleibt");
}

/// Die Box steht im Modus des Kunden, trägt aber noch den Strom von DVhub: der Merker bleibt, Freigeben schaltet das Laden nicht ein.
#[tokio::test]
async fn smartevse_freigeben_laesst_aus_und_pause_des_kunden_stehen() {
    for (kunde, dvhub_stoppt) in [(0, true), (4, false)] {
        let lage = |m: i64, set: i64| json!({"status": 200, "json": {"mode_id": m, "settings": {"current_min": 6, "current_max": 16, "override_current": set}}});
        let gut = json!([{"status": 200, "json": {}}]);
        // Aus: DVhub stoppt selbst. Pause: der Kunde stellt sie während der Ladung an der Box ein.
        let mut gets = vec![lage(kunde, 0)];
        if dvhub_stoppt {
            gets.push(lage(1, 100));
        }
        gets.push(lage(kunde, 100));
        let http = json!({"GET /settings": gets, "POST /settings?mode=1&override_current=100": gut, "POST /settings?mode=0": gut,
            "POST /settings?disable_override_current=1": gut, "POST /settings?disable_override_current=1&mode=1": gut});
        let fake = Arc::new(FakeIo::new(&json!({"http": http})));
        let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
        assert_eq!(a.charge(10.0, &StepOpts::default()).await["ok"], true);
        if dvhub_stoppt {
            assert_eq!(a.stop(&StepOpts::default()).await["ok"], true);
        }
        assert_eq!(a.dvhub_state(&[10.0]).await, json!({"known": true, "active": false}));
        assert_eq!(a.release().await["ok"], true);
        let letzter = fake.trace.lock().unwrap().last().unwrap()["path"].clone();
        assert_eq!(letzter, "/settings?disable_override_current=1", "Modus {kunde} des Kunden");
    }
}

/// R2-1-4: Steht die Box nicht mehr in einem Modus, den DVhub gesetzt hat, hat der Kunde inzwischen selbst gewählt. Ein späteres
/// Freigeben lässt diese Wahl stehen und holt nicht den früher gemerkten Modus zurück.
#[tokio::test]
async fn smartevse_spaetere_wahl_des_kunden_bleibt_stehen() {
    let lage = |m: i64, set: i64| json!({"status": 200, "json": {"mode_id": m, "settings": {"current_min": 6, "current_max": 16, "override_current": set}}});
    let gut = json!([{"status": 200, "json": {}}]);
    let box_mit = |gets: Value, zurueck: Value| {
        let http = json!({"GET /settings": gets, "POST /settings?mode=1&override_current=100": gut, "POST /settings?override_current=100": gut,
            "POST /settings?mode=0": [{"status": 500, "text": ""}], "POST /settings?disable_override_current=1&mode=2": zurueck,
            "POST /settings?disable_override_current=1": gut});
        let fake = Arc::new(FakeIo::new(&json!({"http": http})));
        let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
        (fake, a)
    };
    let letzter = |fake: &FakeIo| fake.trace.lock().unwrap().last().unwrap()["path"].clone();
    let o = StepOpts::default();

    // Kunde „Solar“ (2), DVhub lädt (Normal), Freigeben scheitert. Der Kunde stellt auf „Smart“ (3), DVhub lädt dort nur über den Strom.
    let (fake, a) = box_mit(
        json!([lage(2, 0), lage(1, 100), lage(3, 0), lage(3, 100)]),
        json!([{"status": 500, "text": ""}, {"status": 200, "json": {}}]),
    );
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.release().await["ok"], false);
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(letzter(&fake), "/settings?disable_override_current=1", "„Smart“ des Kunden bleibt");

    // Der Kunde pausiert (4) während der Ladung: Freigeben schaltet weder „Solar“ noch das Laden ein.
    let (fake, a) = box_mit(json!([lage(2, 0), lage(4, 100)]), gut.clone());
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(letzter(&fake), "/settings?disable_override_current=1", "Pause des Kunden bleibt");

    // DVhubs Stopp kommt nicht an, die Box bleibt auf Normal: Der Merker „Solar“ gilt weiter.
    let (fake, a) = box_mit(json!([lage(2, 0), lage(1, 100), lage(1, 100)]), gut.clone());
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.stop(&o).await["ok"], false);
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(letzter(&fake), "/settings?disable_override_current=1&mode=2", "zurück auf „Solar“");
}

/// R3-1-3: Nach einer bestätigten Vorgabe steht die Box in genau diesem Modus. Ein früherer Modus von DVhub (hier der eigene Stopp)
/// zählt dann nicht mehr als „von DVhub“: Schaltet der Kunde die Box während der Ladung aus, bleibt sie beim Freigeben aus.
#[tokio::test]
async fn smartevse_aus_des_kunden_nach_eigenem_stopp_bleibt_stehen() {
    let lage = |m: i64, set: i64| json!({"status": 200, "json": {"mode_id": m, "settings": {"current_min": 6, "current_max": 16, "override_current": set}}});
    let gut = json!([{"status": 200, "json": {}}]);
    // Kunde „Solar“ (2): DVhub stoppt (0), lädt wieder (1), dann schaltet der Kunde an der Box aus (0).
    let http = json!({"GET /settings": [lage(2, 0), lage(0, 0), lage(0, 100)], "POST /settings?mode=0": gut,
        "POST /settings?mode=1&override_current=100": gut, "POST /settings?disable_override_current=1": gut,
        "POST /settings?disable_override_current=1&mode=2": gut});
    let fake = Arc::new(FakeIo::new(&json!({"http": http})));
    let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
    let o = StepOpts::default();
    assert_eq!(a.stop(&o).await["ok"], true);
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.release().await["ok"], true);
    let letzter = fake.trace.lock().unwrap().last().unwrap()["path"].clone();
    assert_eq!(letzter, "/settings?disable_override_current=1", "„Aus“ des Kunden bleibt, kein „Solar“");

    // Absicherung: Kam DVhubs Stopp an und nur die Antwort fehlt, ist „Aus“ weiter der Modus von DVhub (beide bleiben offen).
    let http = json!({"GET /settings": [lage(2, 0), lage(1, 100), lage(0, 100)], "POST /settings?mode=0": [{"status": 500, "text": ""}],
        "POST /settings?mode=1&override_current=100": gut, "POST /settings?disable_override_current=1&mode=2": gut});
    let fake = Arc::new(FakeIo::new(&json!({"http": http})));
    let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
    assert_eq!(a.charge(10.0, &o).await["ok"], true);
    assert_eq!(a.stop(&o).await["ok"], false);
    assert_eq!(a.release().await["ok"], true);
    let letzter = fake.trace.lock().unwrap().last().unwrap()["path"].clone();
    assert_eq!(letzter, "/settings?disable_override_current=1&mode=2", "zurück auf „Solar“");
}

/// R3-1-4: Fehlt der Modus in der Antwort der Box, schreibt das Freigeben nie `mode=null`. Mit Merker geht es zurück auf den Modus des
/// Kunden, ohne Merker bleibt der Modus unberührt. Ein Merker bleibt, bis die Box ihn angenommen hat.
#[tokio::test]
async fn smartevse_freigeben_ohne_lesbaren_modus_schreibt_keinen_unsinn() {
    let lage = |m: i64, set: i64| json!({"status": 200, "json": {"mode_id": m, "settings": {"current_min": 6, "current_max": 16, "override_current": set}}});
    let ohne = json!({"status": 200, "json": {"settings": {}}});
    let gut = json!([{"status": 200, "json": {}}]);
    let box_mit = |gets: Value| {
        let http = json!({"GET /settings": gets, "POST /settings?mode=1&override_current=100": gut,
            "POST /settings?disable_override_current=1": gut, "POST /settings?disable_override_current=1&mode=2": gut,
            "POST /settings?disable_override_current=1&mode=null": gut});
        let fake = Arc::new(FakeIo::new(&json!({"http": http})));
        let a = create_smartevse_adapter(Arc::new(|| json!({"host": "127.0.0.1"})), fake.clone());
        (fake, a)
    };
    let letzter = |fake: &FakeIo| fake.trace.lock().unwrap().last().unwrap()["path"].clone();

    // Kunde „Solar“ (2), DVhub lädt (Normal); beim Freigeben fehlt der Modus.
    let (fake, a) = box_mit(json!([lage(2, 0), ohne]));
    assert_eq!(a.charge(10.0, &StepOpts::default()).await["ok"], true);
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(letzter(&fake), "/settings?disable_override_current=1&mode=2", "zurück auf „Solar“");

    // Kein Merker (etwa nach einem Neustart): nur der Strom geht zurück.
    let (fake, a) = box_mit(json!([ohne]));
    assert_eq!(a.release().await["ok"], true);
    assert_eq!(letzter(&fake), "/settings?disable_override_current=1", "Modus bleibt unberührt");
}
