//! Gleichzeitige Änderungen der Konfig über die Netz-Routen (§14a-Geräteliste, EEBUS-Vertrauen, Börsenautomatik) mit dem
//! echten Speicherweg (`dvhub_api::config_routes::save_and_apply`). Node ist einfädig: Lesen, Ändern und Speichern
//! laufen dort ohne Unterbrechung, keine Änderung geht verloren.

use axum::body::Body;
use dvhub_core::http::PathMatch;
use dvhub_core::ports::ConfigWriter;
use dvhub_core::{Ctx, SystemClock};
use serde_json::{Value, json};
use std::sync::Arc;

struct Speicher;
#[async_trait::async_trait]
impl ConfigWriter for Speicher {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        dvhub_api::config_routes::save_and_apply(ctx, next, false).await.map(|_| json!({"ok": true})).map_err(|e| format!("{e:?}"))
    }
}

fn ctx(name: &str, raw: Value) -> Ctx {
    let dir = std::env::temp_dir().join(format!("dvhub-netz-konfig-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("config.json"), raw.to_string()).expect("schreiben");
    let lc = dvhub_config::load_config_file(dir.join("config.json")).expect("Konfig");
    let c = Ctx::for_tests(lc, Arc::new(SystemClock), dvhub_core::paths::Paths::for_tests(&dir));
    c.ports.config_writer.install(Arc::new(Speicher));
    c
}

async fn ruf(ctx: Ctx, method: &'static str, uri: String, body: Value) -> u16 {
    let path = uri.split('?').next().unwrap_or_default().to_owned();
    let mut routes = dvhub_grid::routes(&ctx);
    routes.extend(dvhub_iface::routes(&ctx));
    let r = routes
        .iter()
        .find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, PathMatch::Exact(p) if p == path))
        .expect("Route")
        .handler
        .clone();
    let req = http::Request::builder().method(method).uri(uri).body(Body::from(body.to_string())).expect("Anfrage");
    r.call(req, ctx).await.status().as_u16()
}

fn ski(i: usize) -> String {
    format!("{i:040x}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gleichzeitige_aenderungen_bleiben_alle_erhalten() {
    let weg = ski(999);
    let c = ctx("gleichzeitig", json!({"eebus": {"trusted": [{"ski": weg, "name": "weg", "role": "device"}]}}));
    for runde in 0..10 {
        let mut t = Vec::new();
        for i in 0..3 {
            t.push(tokio::spawn(ruf(c.clone(), "POST", "/api/eebus/trust".into(), json!({"ski": ski(runde * 3 + i), "name": "x"}))));
        }
        t.push(tokio::spawn(ruf(c.clone(), "DELETE", format!("/api/eebus/trust?ski={weg}"), Value::Null)));
        let geraete = json!({"devices": [{"name": format!("WP {runde}"), "kind": "waermepumpe", "powerW": 5000}]});
        t.push(tokio::spawn(ruf(c.clone(), "PUT", "/api/p14a/devices".into(), geraete)));
        let c2 = c.clone();
        t.push(tokio::spawn(async move {
            let p = json!({"minProfitCt": runde}).as_object().expect("Objekt").clone();
            dvhub_iface::market_service::save_sma_patch(&c2, &p).await.map_or(500, |_| 200)
        }));
        for h in t {
            assert_eq!(h.await.expect("Aufgabe"), 200, "Runde {runde}");
        }
        let platte: Value = serde_json::from_slice(&std::fs::read(&c.config.current().path).expect("lesen")).expect("JSON");
        for raw in [&platte, &c.config.current().raw_config] {
            let skis: Vec<_> = raw["eebus"]["trusted"].as_array().expect("Liste").iter().map(|t| t["ski"].clone()).collect();
            assert_eq!(skis.len(), (runde + 1) * 3, "Runde {runde}: Vertrauen verloren oder entzogenes zurück");
            assert!(!skis.contains(&json!(weg)));
            assert_eq!(raw["paragraph14a"]["devices"][0]["name"], json!(format!("WP {runde}")));
            assert_eq!(raw["schedule"]["smallMarketAutomation"]["minProfitCt"], json!(runde));
        }
    }
}

/// Der Regeltakt speichert geänderte Standardwerte über denselben Weg: Ein gleichzeitiges Speichern verliert weder
/// seine Änderung noch die des Bedieners, und die Folge-Dienste laufen (Node `persistConfig` → `saveAndApplyConfig`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn standardwerte_des_zeitplans_gehen_nicht_verloren() {
    struct Hoerer(std::sync::Mutex<Vec<String>>);
    impl dvhub_core::ports::ConfigSaved for Hoerer {
        fn after_save(&self, changed: &[String], _: &Value) {
            self.0.lock().expect("Sperre").extend(changed.iter().cloned());
        }
    }
    let c = ctx("standardwerte", json!({"schedule": {"defaultGridSetpointW": -40, "defaultChargeCurrentA": 20}}));
    let hoerer = Arc::new(Hoerer(Default::default()));
    c.ports.config_saved.add("test", hoerer.clone());
    let kern = dvhub_kern::service::boot(&c).await;
    let (gelesen, warte) = tokio::sync::oneshot::channel();
    let c2 = c.clone();
    let sperre = c.config.clone();
    let anderes = tokio::spawn(async move {
        sperre
            .with_edit_lock(async move {
                let mut next = c2.config.current().raw_config.clone();
                let _ = gelesen.send(());
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                next["schedule"]["defaultChargeCurrentA"] = json!(33);
                next["paragraph14a"] = json!({"devices": [{"name": "WP", "kind": "waermepumpe", "powerW": 5000}]});
                c2.ports.config_writer.get().save_and_apply(&c2, next).await
            })
            .await
    });
    warte.await.expect("gelesen");
    let (status, _) = kern.set_schedule_config(&json!({"defaultGridSetpointW": -100})).await;
    assert_eq!(status, 200);
    anderes.await.expect("Aufgabe").expect("gespeichert");
    let platte: Value = serde_json::from_slice(&std::fs::read(&c.config.current().path).expect("lesen")).expect("JSON");
    for raw in [&platte, &c.config.current().raw_config] {
        assert_eq!(raw["schedule"]["defaultGridSetpointW"], json!(-100), "Eingabe des Bedieners");
        assert_eq!(raw["schedule"]["defaultChargeCurrentA"], json!(33), "gleichzeitige Änderung");
        assert_eq!(raw["paragraph14a"]["devices"][0]["name"], json!("WP"));
    }
    let sc = kern.st.lock().await.schedule["config"].clone();
    assert_eq!((sc["defaultGridSetpointW"].clone(), sc["defaultChargeCurrentA"].clone()), (json!(-100), json!(33)), "Takt rechnet damit");
    assert!(hoerer.0.lock().expect("Sperre").iter().any(|p| p == "schedule.defaultGridSetpointW"), "Folge-Dienste");
}

/// Ein Import hält die Speichersperre und wartet auf den Kern (Hand-Regeln). Der Kern wartet nie umgekehrt auf die
/// Speichersperre, solange er gesperrt ist: kein Stillstand, und der Regeltakt läuft weiter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kern_wartet_nicht_gesperrt_auf_die_speichersperre() {
    let c = ctx("stillstand", json!({"schedule": {"defaultGridSetpointW": -40}}));
    let kern = dvhub_kern::service::boot(&c).await;
    let (k2, c2) = (kern.clone(), c.clone());
    let lauf = async move {
        let mut befehl = None;
        c2.config
            .with_edit_lock(async {
                let k = k2.clone();
                befehl = Some(tokio::spawn(async move { k.set_schedule_config(&json!({"defaultGridSetpointW": -100})).await }));
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let st = k2.st.lock().await;
                assert_eq!(st.schedule["config"]["defaultGridSetpointW"], json!(-100));
            })
            .await;
        befehl.expect("gestartet").await.expect("Befehl")
    };
    let (status, _) = tokio::time::timeout(std::time::Duration::from_secs(10), lauf).await.expect("Stillstand");
    assert_eq!(status, 200);
    assert_eq!(c.config.current().raw_config["schedule"]["defaultGridSetpointW"], json!(-100));
}

/// Scheitert das Speichern der Standardwerte, holt es das nächste `persistConfig` nach (Node vergleicht dort erneut).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gescheitertes_speichern_der_standardwerte_wird_nachgeholt() {
    let c = ctx("nachholen", json!({"schedule": {"defaultGridSetpointW": -40}}));
    let kern = dvhub_kern::service::boot(&c).await;
    c.ports.config_writer.install(Arc::new(dvhub_core::ports::NoConfigWriter));
    assert_eq!(kern.set_schedule_config(&json!({"defaultGridSetpointW": -100})).await.0, 200);
    assert_eq!(c.config.current().raw_config["schedule"]["defaultGridSetpointW"], json!(-40));
    c.ports.config_writer.install(Arc::new(Speicher));
    let _ = kern.set_schedule_rules(&json!({"rules": []})).await;
    for _ in 0..200 {
        if c.config.current().raw_config["schedule"]["defaultGridSetpointW"] == json!(-100) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("nicht nachgeholt");
}

/// T12-1: Ein geleerter Standard steht auch nach dem Speichern und Neuladen auf „kein Standard“.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn geleerter_standard_bleibt_gespeichert() {
    let c = ctx("leeren", json!({"schedule": {"defaultGridSetpointW": -40, "defaultChargeCurrentA": 100}}));
    let kern = dvhub_kern::service::boot(&c).await;
    assert_eq!(kern.set_schedule_config(&json!({"defaultChargeCurrentA": null})).await.0, 200);
    let now = dvhub_config::load::now_ms();
    let neu = dvhub_config::load_config_file_at(&c.config.current().path, now).expect("laden");
    assert_eq!(neu.effective_config["schedule"]["defaultChargeCurrentA"], Value::Null);
    assert_eq!(neu.effective_config["schedule"]["defaultGridSetpointW"], json!(-40));
}
