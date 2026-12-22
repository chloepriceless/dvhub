//! EEBUS am Kern: Umgebung aus `ctx`, Port `ports.eebus`, Dienst-Anmeldung und die Routen
//! `/api/eebus/*`, `/dv/control-value` (Node `routes-api.js:5999–6044`, `:3617`).

use dvhub_core::http::{PathMatch, Request};
use dvhub_core::ports::{CtrlView, EebusPort};
use dvhub_core::{Ctx, Service};
use dvhub_iface::eebus::EebusEnv;
use dvhub_iface::eebus_anschluss::{CtxEebusEnv, EebusDienst};
use dvhub_types::FakeClock;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

const NOW: i64 = 1_796_738_820_000;
const SKI: &str = "0123456789abcdef0123456789abcdef01234567";

#[derive(Default)]
struct Sicht(Mutex<Map<String, Value>>);
impl CtrlView for Sicht {
    fn get(&self, key: &str) -> Option<Value> {
        self.0.lock().expect("Sperre").get(key).cloned()
    }
    /// Wie der Kern: die Frist misst er selbst; hier vom Test gesetzt.
    fn dv_lease_expired(&self) -> bool {
        self.get("_abgelaufen") == Some(json!(true))
    }
}
impl Sicht {
    fn set(&self, k: &str, v: Value) {
        self.0.lock().expect("Sperre").insert(k.into(), v);
    }
}

#[derive(Default)]
struct Schreiber(Mutex<Vec<Value>>);
#[async_trait::async_trait]
impl dvhub_core::ports::ConfigWriter for Schreiber {
    async fn save_and_apply(&self, ctx: &Ctx, next: Value) -> Result<Value, String> {
        self.0.lock().expect("Sperre").push(next.clone());
        let mut lc = (*ctx.config.current()).clone();
        lc.raw_config = next.clone();
        lc.effective_config = next;
        ctx.config.publish(lc);
        Ok(json!({"ok": true}))
    }
}

fn ctx(name: &str, raw: Value) -> (Ctx, FakeClock, Arc<Sicht>) {
    let dir = std::env::temp_dir().join(format!("dvhub-p18-eebus-anschluss-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("Ordner");
    std::fs::write(dir.join("config.json"), serde_json::to_vec_pretty(&raw).expect("json")).expect("schreiben");
    let lc = dvhub_config::load_config_file_at(dir.join("config.json"), NOW).expect("Konfig");
    let clock = FakeClock::new(NOW);
    let ctx = Ctx::for_tests(lc, Arc::new(clock.clone()), dvhub_core::paths::Paths::for_tests(&dir));
    let sicht = Arc::new(Sicht::default());
    ctx.ports.ctrl_view.install(sicht.clone());
    (ctx, clock, sicht)
}

async fn rufen(ctx: &Ctx, method: &str, uri: &str, body: &str) -> (u16, String) {
    let path = uri.split('?').next().unwrap_or(uri);
    let routes = dvhub_iface::routes(ctx);
    let r =
        routes.iter().find(|r| r.meta.method.as_str() == method && matches!(r.meta.path, PathMatch::Exact(p) if p == path)).expect("Route");
    let req: Request = http::Request::builder().method(method).uri(uri).body(axum::body::Body::from(body.to_owned())).expect("Anfrage");
    let res = r.handler.call(req, ctx.clone()).await;
    let st = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.expect("Körper");
    (st, String::from_utf8_lossy(&bytes).into_owned())
}

fn j(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or(Value::Null)
}

/// `state.ctrl`: eigene Felder hält der Anschluss, den Rest liest er beim Kern; im Not-Halt-Übergang gilt der eigene
/// Stand, bis der Kern nachzieht.
#[tokio::test]
async fn umgebung_ctrl_und_not_halt_uebergang() {
    let (c, _clock, sicht) = ctx("ctrl", json!({}));
    let d = Arc::new(EebusDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    let a = d.anschluss().expect("Anschluss");
    assert!(
        Arc::ptr_eq(&(c.ports.eebus.get() as Arc<dyn EebusPort>), &(a.clone() as Arc<dyn EebusPort>)) || {
            // Port ist der Anschluss: Zusammenfassung kommt aus dem Dienst.
            c.ports.eebus.get().summary() == a.svc.summary()
        }
    );
    let env = CtxEebusEnv::new(c.clone());
    env.ctrl_set("eebusProductionBlock", json!(true));
    env.ctrl_set("forcedOff", json!(true));
    assert_eq!(env.ctrl_values(), json!({"eebusProductionBlock": true}).as_object().cloned().expect("obj"));
    sicht.set("forcedOff", json!(true));
    assert_eq!(env.ctrl_get("forcedOff"), Some(json!(true)), "fremde Felder liest der Kern");
    assert_eq!(env.ctrl_get("eebusConsumptionLimitW"), None);
    // Not-Halt über den Port: Kern hat noch nicht veröffentlicht → Anschluss meldet „pausiert“.
    let r = a.emergency_stop().await;
    assert_eq!(r, json!({"ok": true, "skipped": "not_running"}));
    let aenv = &a.env;
    assert_eq!(aenv.ctrl_get("discretionaryWritesPaused"), Some(json!(true)));
    assert_eq!(aenv.ctrl_get("_notHaltNeutralizing"), Some(json!(false)), "Fenster nur während der Rücknahme");
    sicht.set("discretionaryWritesPaused", json!(true));
    assert_eq!(aenv.ctrl_get("discretionaryWritesPaused"), Some(json!(true)));
    // Aufheben: eigener Stand „frei“, bis der Kern es ebenfalls zeigt.
    a.resume_after_emergency_stop();
    assert_eq!(aenv.ctrl_get("discretionaryWritesPaused"), Some(json!(false)));
    sicht.set("discretionaryWritesPaused", json!(false));
    assert_eq!(aenv.ctrl_get("discretionaryWritesPaused"), Some(json!(false)));
    // Kern pausiert später von sich aus (z. B. Zustandsdatei): der alte eigene Stand gilt nicht mehr.
    sicht.set("discretionaryWritesPaused", json!(true));
    assert_eq!(aenv.ctrl_get("discretionaryWritesPaused"), Some(json!(true)));
    d.stop().await;
}

#[tokio::test]
async fn routen_ohne_dienst_503_und_status() {
    let (c, _clock, _s) = ctx("routen", json!({"eebus": {"enabled": false}}));
    let (st, body) = rufen(&c, "GET", "/api/eebus/status", "").await;
    assert_eq!((st, j(&body)), (503, json!({"ok": false, "error": "eebus not available"})));
    let (st, _) = rufen(&c, "POST", "/api/eebus/pairing", "{kaputt").await;
    assert_eq!(st, 503, "Node prüft ctx.eebus vor dem Körper");
    let d = Arc::new(EebusDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    let (st, body) = rufen(&c, "GET", "/api/eebus/status", "").await;
    let v = j(&body);
    assert_eq!(st, 200, "{body}");
    assert_eq!((v["ok"].clone(), v["enabled"].clone()), (json!(true), json!(false)));
    assert_eq!(v, {
        let mut e = json!({"ok": true});
        e.as_object_mut().expect("obj").extend(d.anschluss().expect("a").svc.status().as_object().cloned().expect("obj"));
        e
    });
    let (st, body) = rufen(&c, "POST", "/api/eebus/device-limit", r#"{"ski":"x","w":-1}"#).await;
    assert_eq!((st, j(&body)), (400, json!({"ok": false, "error": "invalid_w"})));
    let (st, body) = rufen(&c, "POST", "/api/eebus/device-limit", r#"{"ski":"x","w":"abc"}"#).await;
    assert_eq!((st, j(&body)["error"].clone()), (400, json!("invalid_w")));
    d.stop().await;
}

#[tokio::test]
async fn vertrauen_anlegen_und_entfernen() {
    let (c, _clock, _s) = ctx("trust", json!({"eebus": {"enabled": false, "trusted": [{"ski": SKI.to_uppercase(), "role": "grid"}]}}));
    let w = Arc::new(Schreiber::default());
    c.ports.config_writer.install(w.clone());
    let (st, body) = rufen(&c, "POST", "/api/eebus/trust", r#"{"ski":"12:34"}"#).await;
    assert_eq!((st, j(&body)), (400, json!({"ok": false, "error": "invalid_ski"})));
    // Zweiter Netz-Partner: 409 (der alte gleiche SKI fällt vorher heraus).
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    let (st, body) = rufen(&c, "POST", "/api/eebus/trust", &json!({"ski": other, "role": "grid"}).to_string()).await;
    assert_eq!((st, j(&body)), (409, json!({"ok": false, "error": "grid_peer_exists"})));
    let ski_sp = format!("{} {}", &SKI[..20], &SKI[20..]).to_uppercase();
    let name = "ä".repeat(90);
    let (st, body) = rufen(&c, "POST", "/api/eebus/trust", &json!({"ski": ski_sp, "role": "grid", "name": name}).to_string()).await;
    assert_eq!(st, 200, "{body}");
    let v = j(&body);
    assert_eq!(v["trusted"].as_array().map(Vec::len), Some(1));
    assert_eq!(v["trusted"][0]["ski"], SKI);
    assert_eq!(v["trusted"][0]["name"].as_str().map(|s| s.chars().count()), Some(80));
    assert_eq!(v["trusted"][0]["addedAt"], "2026-12-08T14:07:00.000Z");
    assert_eq!(w.0.lock().expect("Sperre").last().expect("gespeichert")["eebus"]["trusted"], v["trusted"]);
    let ev: Vec<_> = c.events.recent(50).into_iter().filter(|e| e.event == "eebus_trusted").collect();
    assert_eq!(ev[0].details["ski"], SKI);
    assert_eq!(ev[0].details["role"], "grid");
    // Entfernen über die Anfrage-Zeile (Prozent-Kodierung, Doppelpunkte).
    let q = format!("/api/eebus/trust?ski={}%3A{}", &SKI[..2], &SKI[2..]);
    let (st, body) = rufen(&c, "DELETE", &q, "").await;
    assert_eq!((st, j(&body)), (200, json!({"ok": true, "trusted": []})));
    // Ohne Speicher-Anschluss: 500 mit dem Fehlertext.
    let (c2, _, _) = ctx("trust-ohne", json!({}));
    let (st, body) = rufen(&c2, "POST", "/api/eebus/trust", &json!({"ski": SKI}).to_string()).await;
    assert_eq!((st, j(&body)["ok"].clone()), (500, json!(false)));
}

#[test]
fn anfrage_parameter_wie_url_search_params() {
    use dvhub_iface::eebus_routes::search_param;
    assert_eq!(search_param("a=1&ski=ab%3Acd&ski=zz", "ski").as_deref(), Some("ab:cd"));
    assert_eq!(search_param("ski=a+b%2", "ski").as_deref(), Some("a b%2"));
    assert_eq!(search_param("ski", "ski").as_deref(), Some(""));
    assert_eq!(search_param("x=1", "ski"), None);
    assert_eq!(search_param("%73ki=1", "ski").as_deref(), Some("1"));
}

#[tokio::test]
async fn dv_steuerwert() {
    let (c, clock, sicht) = ctx("dv", json!({}));
    assert_eq!(rufen(&c, "GET", "/dv/control-value", "").await, (200, "1".into()));
    sicht.set("forcedOff", json!(true));
    sicht.set("offUntil", json!(NOW + 60_000));
    assert_eq!(rufen(&c, "GET", "/dv/control-value", "").await, (200, "0".into()));
    clock.set(NOW + 1_200_000);
    assert_eq!(rufen(&c, "GET", "/dv/control-value", "").await, (200, "0".into()), "Zeitsprung der Wanduhr gibt nicht frei");
    sicht.set("_abgelaufen", json!(true));
    assert_eq!(rufen(&c, "GET", "/dv/control-value", "").await, (200, "1".into()), "Lease abgelaufen");
    // Mit Kern: Node `controlValue()` = `expireLeaseIfNeeded()` und dann `forcedOff` – der Kern entscheidet.
    let rufe = Arc::new(std::sync::Mutex::new(Vec::new()));
    let r2 = rufe.clone();
    let mut inbox = c.bus.register("scheduler", 8).expect("anmelden");
    tokio::spawn(async move {
        while let Some(env) = inbox.recv().await {
            r2.lock().expect("Sperre").push(env.cmd.name.clone());
            env.respond(Ok(json!({"status": 200, "body": {"ok": true, "forcedOff": true, "luox": null}})));
        }
    });
    assert_eq!(rufen(&c, "GET", "/dv/control-value", "").await, (200, "0".into()), "Kern meldet abgeregelt");
    assert_eq!(*rufe.lock().expect("Sperre"), vec!["dv_expire_lease".to_owned()]);
    let r = dvhub_iface::routes(&c);
    let dv = r.iter().find(|r| matches!(r.meta.path, PathMatch::Exact("/dv/control-value"))).expect("Route");
    assert_eq!((dv.meta.pro, dv.meta.lan_group), (Some("dv-interface"), Some("status")));
}

/// Port-Sicht für andere Pakete: Geräte aus der Vertrauensliste, Grenzen aus den LPC/LPP-Maschinen.
#[tokio::test]
async fn port_geraete_und_grenzen() {
    let (c, _clock, _s) = ctx(
        "port",
        json!({"eebus": {"enabled": false, "trusted": [{"ski": SKI, "role": "device", "name": "Wärmepumpe"}, {"ski": "fedcba9876543210fedcba9876543210fedcba98", "role": "grid"}]}}),
    );
    let d = Arc::new(EebusDienst::default());
    d.clone().start(c.clone()).await.expect("Start");
    let p = c.ports.eebus.get();
    let devs = p.devices();
    assert_eq!(devs.len(), 2);
    assert_eq!((devs[0].ski.as_str(), devs[0].name.as_deref(), devs[0].trusted, devs[0].connected), (SKI, Some("Wärmepumpe"), true, false));
    assert_eq!(devs[1].name, None);
    let l = p.limits();
    assert_eq!((l.lpc, l.lpp), (None, None), "ohne laufenden Dienst kein Zustand");
    use dvhub_iface::eebus_anschluss::limit_of;
    let snap = json!({"state": "limited", "limitW": 4200, "since": 17, "failsafeW": 8000, "limit": {"w": 4200, "durationS": 900}});
    let x = limit_of(Some(&snap)).expect("Grenze");
    assert_eq!((x.active, x.limit_w, x.duration_s, x.failsafe_w, x.ts_ms), (true, Some(4200.0), Some(900), Some(8000.0), 17));
    let frei = limit_of(Some(&json!({"state": "unlimited", "limitW": null, "since": 5}))).expect("Grenze");
    assert_eq!((frei.active, frei.limit_w), (false, None));
    assert_eq!(limit_of(Some(&Value::Null)), None);
    assert_eq!(p.resume_after_emergency_stop(), json!({"ok": true, "skipped": "not_running"}));
    assert_eq!(p.status()["enabled"], false);
    // Scheibe `eebus` (/api/status) trägt die Zusammenfassung des Dienstes.
    for _ in 0..100 {
        if !c.state.get(dvhub_core::Slice::Eebus).is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(*c.state.get(dvhub_core::Slice::Eebus), p.summary());
    d.stop().await;
}

#[derive(Default)]
struct Schiedsrichter(Arc<Mutex<Vec<(String, Option<f64>)>>>);
impl dvhub_core::ports::FeedInLimitHooks for Schiedsrichter {
    fn has_source_limit(&self) -> bool {
        true
    }
    fn set_source_limit(
        &self,
        source: &str,
        w: Option<f64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send>> {
        let r = self.0.clone();
        let s = source.to_owned();
        Box::pin(async move {
            r.lock().expect("Sperre").push((s, w));
            Err("tor zu".into())
        })
    }
}

#[derive(Default)]
struct P14a(Mutex<u32>);
impl dvhub_core::ports::GridHooks for P14a {
    fn p14a_update(&self) -> bool {
        *self.0.lock().expect("Sperre") += 1;
        true
    }
    fn p14a_pmin_w(&self) -> f64 {
        4200.0
    }
}

/// EEBUS nimmt `ctx.feedInLimit` (Quelle `eebus_lpp`) und `ctx.p14a` aus den Ports.
#[tokio::test]
async fn umgebung_begrenzer_und_p14a_aus_den_ports() {
    let (c, _clock, _s) = ctx("ports-p18-3", json!({}));
    let env = CtxEebusEnv::new(c.clone());
    assert!(!env.has_feed_in_limit());
    assert!(!env.p14a_update());
    assert!(env.p14a_pmin_w().is_nan());
    let s = Arc::new(Schiedsrichter::default());
    c.ports.feed_in_limit.install(s.clone());
    let p = Arc::new(P14a::default());
    c.ports.grid_hooks.install(p.clone());
    assert!(env.has_feed_in_limit());
    assert_eq!(env.feed_in_limit_set("eebus_lpp", Some(6000.0)).await, Err("tor zu".to_owned()));
    assert_eq!(*s.0.lock().expect("Sperre"), vec![("eebus_lpp".to_owned(), Some(6000.0))]);
    assert!(env.p14a_update());
    assert_eq!(*p.0.lock().expect("Sperre"), 1);
    assert_eq!(env.p14a_pmin_w(), 4200.0);
}
