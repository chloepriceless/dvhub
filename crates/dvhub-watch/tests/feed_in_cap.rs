//! Feste Einspeisegrenze – portiert aus Node `test/feed-in-cap.test.js` und `test/monotone-uhr-feed-in-cap.test.js`
//! @84694cce (gleiche Namen, gleiche Zahlen). Nicht portiert: die zwei Config-Modell-Tests (Felder/Optionen in
//! `config-model.js`, gehören zu `dvhub-config`) und die Regelschleife in schedule-eval (`dvhub-actuators`) – deren reiner Kern
//! [`cap_loop_step`] ist hier geprüft.

use dvhub_gate::sinks::BoxFut;
use dvhub_types::{Clock, FakeClock};
use dvhub_watch::feed_in_cap::*;
use dvhub_watch::feed_in_limit_arbiter::FeedInLimitArbiter;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

fn plants(kwp: f64) -> J {
    json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": kwp }] } })
}
fn merge(mut a: J, b: J) -> J {
    for (k, v) in b.as_object().expect("o") {
        a[k] = v.clone();
    }
    a
}

#[test]
fn ab_werk_keine_grenze_gesetzt() {
    let r = resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "" } }));
    assert!(!r.configured);
    assert_eq!(r.limit_w, None);
    assert!(!resolve_feed_in_cap(&json!({})).configured);
}

#[test]
fn grenze_berechnen_60_70_prozent_eigener_wert_keine() {
    assert_eq!(installed_kwp(&plants(10.0)), Some(10.0));
    assert_eq!(installed_kwp(&json!({ "forecast": { "pv": { "totalKwp": 8.5 } } })), Some(8.5));
    assert_eq!(resolve_feed_in_cap(&merge(plants(10.0), json!({ "feedInCap": { "mode": "pct60" } }))).limit_w, Some(6000.0));
    assert_eq!(resolve_feed_in_cap(&merge(plants(10.0), json!({ "feedInCap": { "mode": "pct70" } }))).limit_w, Some(7000.0));
    assert_eq!(resolve_feed_in_cap(&merge(plants(29.7), json!({ "feedInCap": { "mode": "pct", "percent": 50 } }))).limit_w, Some(14850.0));
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "watts", "watts": 4600 } })).limit_w, Some(4600.0));
    let none = resolve_feed_in_cap(&merge(plants(10.0), json!({ "feedInCap": { "mode": "none" } })));
    assert!(none.configured);
    assert_eq!(none.limit_w, None);
    // baseKwp vor kwp (Lizenz und Prozent-Deckel), nur positive Größen.
    assert_eq!(
        installed_kwp(&json!({ "userEnergyPricing": { "pvPlants": [{ "kwp": 12, "baseKwp": 10 }, { "kwp": -3 }, { "kwp": "x" }] } })),
        Some(10.0)
    );
}

#[test]
fn prozent_ohne_anlagengroesse_oder_ungueltiger_wert() {
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "pct60" } })).error, Some("kwp_missing"));
    assert_eq!(
        resolve_feed_in_cap(&merge(plants(10.0), json!({ "feedInCap": { "mode": "pct", "percent": 0 } }))).error,
        Some("percent_invalid")
    );
    assert_eq!(
        resolve_feed_in_cap(&merge(plants(10.0), json!({ "feedInCap": { "mode": "pct", "percent": 120 } }))).error,
        Some("percent_invalid")
    );
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "watts", "watts": -5 } })).error, Some("watts_invalid"));
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "watts", "watts": 0 } })).limit_w, Some(0.0), "0 W = Nulleinspeisung");
    // Leeres Feld bleibt leer (= ungültig), nicht 0 W.
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "watts", "watts": null } })).error, Some("watts_invalid"));
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "watts", "watts": "" } })).error, Some("watts_invalid"));
    assert_eq!(resolve_feed_in_cap(&json!({ "feedInCap": { "mode": "gibtsnicht" } })).mode, "");
}

#[test]
fn weg_zur_grenze() {
    let victron = json!({ "controlWrite": { "dvFeedInLimitW": { "enabled": true, "address": 2706 } } });
    let fronius = json!({ "controlWrite": { "wMaxLimPct": { "enabled": true, "address": 40232 }, "wMaxLimEna": { "enabled": true, "address": 40236 } } });
    assert_eq!(enforcement_path(&victron, Some("modbus")), EnforcementPath::Native);
    assert_eq!(enforcement_path(&fronius, Some("modbus")), EnforcementPath::Loop);
    assert_eq!(enforcement_path(&fronius, Some("mqtt")), EnforcementPath::Unsupported);
    assert_eq!(enforcement_path(&json!({ "controlWrite": {} }), Some("modbus")), EnforcementPath::Unsupported);
    // Victron über MQTT: Begrenzer nur per Modbus.
    assert_eq!(enforcement_path(&victron, Some("mqtt")), EnforcementPath::Unsupported);
    // Gesicherter Prozent-Deckel (04.12.2026): nicht unterstützt.
    let mut f2 = fronius.clone();
    f2["dvControl"] = json!({ "zeroFeedIn": { "saveRestore": true } });
    assert_eq!(enforcement_path(&f2, Some("modbus")), EnforcementPath::Unsupported);
}

const REF: f64 = 10_000.0;
fn inp(exp: f64, limit: f64, pv: f64, fresh: bool) -> LoopInput {
    LoopInput { export_w: Some(exp), import_w: None, limit_w: limit, ref_w: Some(REF), pv_w: Some(pv), meter_fresh: fresh }
}

#[test]
fn schleife_ueber_der_grenze_sofort_drosseln_nie_auf_0() {
    let mut st = LoopState::default();
    let a = cap_loop_step(&mut st, inp(7500.0, 6000.0, 9000.0, true));
    assert!(a.write);
    assert_eq!(a.ena, Some(1));
    assert!(st.cap_active);
    assert_eq!((a.limit_pct.expect("p") * 10.0).round() / 10.0, 73.2);
    let b = cap_loop_step(&mut st, inp(20000.0, 0.0, 100.0, true));
    assert!(b.limit_pct.expect("p") >= 1.0);
}

#[test]
fn schleife_unter_der_grenze_nichts_aktiv_nachregeln_langsam_hoch_dann_aus() {
    let mut st = LoopState::default();
    assert!(!cap_loop_step(&mut st, inp(3000.0, 6000.0, 5000.0, true)).write);
    cap_loop_step(&mut st, inp(6500.0, 6000.0, 9000.0, true));
    let p1 = st.limit_pct.expect("p");
    cap_loop_step(&mut st, inp(6200.0, 6000.0, 9000.0, true));
    assert!(st.limit_pct.expect("p") < p1);
    let p2 = st.limit_pct.expect("p");
    cap_loop_step(&mut st, inp(4000.0, 6000.0, 9000.0, true));
    assert!(st.limit_pct.expect("p") > p2);
    assert!(st.limit_pct.expect("p") - p2 < 100.0 * (5820.0 - 4000.0) / REF);
    let acts: Vec<LoopStep> = (0..40).map(|_| cap_loop_step(&mut st, inp(1000.0, 6000.0, 2000.0, true))).collect();
    assert!(!st.cap_active);
    assert_eq!(acts.iter().filter(|a| a.ena == Some(0)).count(), 1);
    assert!(!acts.last().expect("a").write);
}

#[test]
fn schleife_zaehler_veraltet_wert_halten() {
    let mut st = LoopState::default();
    cap_loop_step(&mut st, inp(7000.0, 6000.0, 8000.0, true));
    let held = st.limit_pct;
    let a = cap_loop_step(&mut st, inp(0.0, 6000.0, 0.0, false));
    assert!(a.write);
    assert_eq!(a.limit_pct, held);
}

#[test]
fn schleife_bei_0_w_bezug_geht_drosselung_hoch() {
    let mut st = LoopState::default();
    cap_loop_step(&mut st, inp(3000.0, 0.0, 4000.0, true));
    for _ in 0..5 {
        cap_loop_step(&mut st, inp(2000.0, 0.0, 3000.0, true));
    }
    let low = st.limit_pct.expect("p");
    cap_loop_step(&mut st, LoopInput { import_w: Some(1500.0), ..inp(0.0, 0.0, 500.0, true) });
    assert!(st.limit_pct.expect("p") > low);
}

fn uhr() -> (FakeClock, Arc<dyn Clock>) {
    let c = FakeClock::new(1_800_000_000_000);
    (c.clone(), Arc::new(c))
}

#[test]
fn ueberwachung_60_s_drueber_30_s_drunter() {
    let (c, a) = uhr();
    let mut m = ExceedMonitor::new(a);
    let mut obs = |w: f64| m.observe(Some(w), Some(6000.0));
    assert_eq!(obs(6100.0), None, "innerhalb der Toleranz");
    for _ in 0..11 {
        assert_eq!(obs(6500.0), None);
        c.advance(5000);
    }
    c.advance(5000); // 60 s
    assert!(matches!(obs(6800.0), Some(MonitorEvent::Exceeded(_))));
    c.advance(5000);
    assert_eq!(obs(6800.0), None, "nur einmal je Überschreitung");
    c.advance(5000);
    obs(5000.0);
    c.advance(30_000);
    assert!(matches!(obs(5000.0), Some(MonitorEvent::Recovered(_))));
    let s = m.status();
    assert_eq!(s["episodes"], 1);
    assert_eq!(s["lastEpisode"]["maxW"], 6800);
}

#[test]
fn ueberwachung_ruecksprung_nach_60_s_laufzeit_start_bleibt_wanduhr() {
    let (c, a) = uhr();
    let mut m = ExceedMonitor::new(a);
    let start = c.now_ms() as f64;
    assert_eq!(m.observe(Some(7000.0), Some(6000.0)), None);
    c.advance(30_000);
    c.set(c.now_ms() - 3_600_000);
    m.observe(Some(7000.0), Some(6000.0));
    c.advance(30_000);
    match m.observe(Some(7000.0), Some(6000.0)) {
        Some(MonitorEvent::Exceeded(ep)) => assert_eq!(ep.start, start),
        x => panic!("{x:?}"),
    }
}

#[test]
fn ueberwachung_sprung_vorwaerts_keine_meldung_nach_10_s_erholung_nach_30_s() {
    let (c, a) = uhr();
    let mut m = ExceedMonitor::new(a);
    m.observe(Some(7000.0), Some(6000.0));
    c.advance(5000);
    c.set(c.now_ms() + 3_600_000);
    c.advance(5000);
    assert_eq!(m.observe(Some(7000.0), Some(6000.0)), None);
    c.advance(60_000);
    assert!(matches!(m.observe(Some(7000.0), Some(6000.0)), Some(MonitorEvent::Exceeded(_))));
    m.observe(Some(5000.0), Some(6000.0));
    c.advance(5000);
    c.set(c.now_ms() + 3_600_000);
    c.advance(5000);
    assert_eq!(m.observe(Some(5000.0), Some(6000.0)), None, "erst 10 s darunter");
    c.advance(25_000);
    match m.observe(Some(5000.0), Some(6000.0)) {
        Some(MonitorEvent::Recovered(ep)) => assert_eq!(ep.end, Some(c.now_ms() as f64)),
        x => panic!("{x:?}"),
    }
}

// ── Dienst ──

#[derive(Default)]
struct EnvState {
    cfg: J,
    transport: Option<String>,
    export_w: Option<f64>,
    meter: MeterView,
    warnings: BTreeMap<String, String>,
    logs: Vec<(String, J)>,
    reads: usize,
    regs: Vec<u16>,
}

#[derive(Clone, Default)]
struct Env(Arc<Mutex<EnvState>>);
impl Env {
    fn s(&self) -> std::sync::MutexGuard<'_, EnvState> {
        self.0.lock().expect("l")
    }
}
impl FeedInCapEnv for Env {
    fn config(&self) -> J {
        self.s().cfg.clone()
    }
    fn transport_type(&self) -> Option<String> {
        self.s().transport.clone()
    }
    fn read_holding(&self, _p: &J) -> Option<BoxFut<'static, Result<Vec<u16>, String>>> {
        let mut s = self.s();
        s.reads += 1;
        let r = s.regs.clone();
        Some(Box::pin(async move { Ok(r) }))
    }
    fn grid_export_w(&self) -> Option<f64> {
        self.s().export_w
    }
    fn meter(&self) -> MeterView {
        self.s().meter
    }
    fn set_warning(&self, id: &str, msg: Option<String>) {
        match msg {
            Some(m) => self.s().warnings.insert(id.into(), m),
            None => self.s().warnings.remove(id),
        };
    }
    fn push_log(&self, e: &str, d: J, _l: Option<&str>) {
        self.s().logs.push((e.into(), d));
    }
    fn time_de(&self, _ms: f64) -> String {
        "12:00:00".into()
    }
}

struct Svc {
    svc: FeedInCap,
    env: Env,
    writes: Arc<Mutex<Vec<Option<f64>>>>,
    arb: Arc<FeedInLimitArbiter>,
    clock: FakeClock,
}

fn svc(cfg: J) -> Svc {
    let (clock, a) = uhr();
    let writes = Arc::new(Mutex::new(Vec::new()));
    let w = writes.clone();
    let arb = Arc::new(FeedInLimitArbiter::new(
        Arc::new(move |x, _| {
            w.lock().expect("l").push(x);
            Box::pin(async { Ok(()) })
        }),
        None,
        None,
    ));
    let env = Env::default();
    {
        let mut s = env.s();
        s.cfg = cfg;
        s.transport = Some("modbus".into());
        s.export_w = Some(0.0);
        s.meter = MeterView { ok: true, updated_at: Some(clock.now_ms() as f64), updated_at_mono: None };
        s.regs = vec![6000];
    }
    let svc = FeedInCap::new(Arc::new(env.clone()), Some(arb.clone()), a);
    Svc { svc, env, writes, arb, clock }
}

fn victron(mode: &str) -> J {
    merge(
        plants(10.0),
        json!({ "manufacturer": "victron", "controlWrite": { "dvFeedInLimitW": { "enabled": true, "address": 2706, "host": "gx", "port": 502, "unitId": 100 } }, "feedInCap": { "mode": mode } }),
    )
}

#[tokio::test]
async fn dienst_nicht_angegeben_hinweis_keine_hinweis_weg() {
    let r = svc(victron(""));
    r.svc.tick().await;
    assert!(r.env.s().warnings.contains_key("feed_in_cap_unset"));
    assert!(r.writes.lock().expect("l").is_empty());
    r.env.s().cfg = victron("none");
    r.svc.tick().await;
    assert!(!r.env.s().warnings.contains_key("feed_in_cap_unset"));
    assert!(r.writes.lock().expect("l").is_empty());
}

#[tokio::test]
async fn dienst_victron_60_prozent_dv_nur_tiefer_keine_zurueck() {
    let r = svc(victron("pct60"));
    r.svc.tick().await;
    assert_eq!(*r.writes.lock().expect("l"), vec![Some(6000.0)]);
    r.arb.set("dv", Some(1000.0)).await.expect("ok");
    r.arb.set("dv", None).await.expect("ok");
    assert_eq!(*r.writes.lock().expect("l"), vec![Some(6000.0), Some(1000.0), Some(6000.0)]);
    r.svc.tick().await;
    assert_eq!(r.writes.lock().expect("l").len(), 3, "unverändert → nicht neu schreiben");
    r.env.s().cfg = victron("none");
    r.svc.tick().await;
    assert_eq!(*r.writes.lock().expect("l"), vec![Some(6000.0), Some(1000.0), Some(6000.0), None]);
    assert_eq!(r.svc.status()["path"], "native");
}

async fn zeitreihe(r: &Svc, bis_ms: i64) {
    let t0 = r.clock.now_ms();
    loop {
        r.env.s().meter.updated_at = Some(r.clock.now_ms() as f64);
        r.svc.tick().await;
        if r.clock.now_ms() - t0 >= bis_ms {
            break;
        }
        r.clock.advance(5000);
    }
}

#[tokio::test]
async fn dienst_einspeisung_zu_hoch_warnung_wieder_darunter_weg() {
    let r = svc(victron("pct60"));
    r.env.s().export_w = Some(7000.0);
    zeitreihe(&r, 60_000).await;
    let w = r.env.s().warnings.get("feed_in_cap_exceeded").cloned().unwrap_or_default();
    assert!(w.contains("7000 W") && w.contains("6000 W"), "{w}");
    r.env.s().export_w = Some(2000.0);
    r.clock.advance(5000);
    zeitreihe(&r, 35_000).await;
    assert!(!r.env.s().warnings.contains_key("feed_in_cap_exceeded"));
}

#[tokio::test]
async fn dienst_prozent_ohne_kwp_oder_ohne_begrenzer_klarer_hinweis() {
    let r = svc(
        json!({ "manufacturer": "victron", "controlWrite": { "dvFeedInLimitW": { "enabled": true } }, "feedInCap": { "mode": "pct60" } }),
    );
    r.svc.tick().await;
    assert!(r.env.s().warnings["feed_in_cap_config"].contains("kWp"));
    assert!(r.writes.lock().expect("l").is_empty());
    r.env.s().cfg = merge(plants(10.0), json!({ "manufacturer": "deye-lv", "controlWrite": {}, "feedInCap": { "mode": "pct60" } }));
    r.svc.tick().await;
    assert!(r.env.s().warnings["feed_in_cap_config"].contains("Wechselrichter"));
}

#[tokio::test]
async fn ueberwachung_grenze_aufgehoben_waehrend_ueberschreitung() {
    let r = svc(victron("pct60"));
    r.env.s().export_w = Some(7000.0);
    zeitreihe(&r, 60_000).await;
    assert!(r.env.s().warnings.contains_key("feed_in_cap_exceeded"));
    r.env.s().cfg = victron("none");
    r.clock.advance(5000);
    r.env.s().meter.updated_at = Some(r.clock.now_ms() as f64);
    r.svc.tick().await;
    assert!(!r.env.s().warnings.contains_key("feed_in_cap_exceeded"));
    assert_eq!(r.svc.status()["monitor"]["exceeding"], false);
    let ep = r.env.s().logs.iter().find(|l| l.0 == "feed_in_cap_recovered").expect("Meldung").1.clone();
    assert_eq!(ep["reason"], "limit_removed");
}

#[tokio::test]
async fn dienst_ruecksprung_ruecklesung_nach_10_min_laufzeit_faellig() {
    let r = svc(victron("pct60"));
    r.svc.tick().await;
    assert_eq!(r.env.s().reads, 1);
    let at1 = r.svc.status()["readback"]["at"].clone();
    r.clock.set(r.clock.now_ms() - 3_600_000);
    r.clock.advance(11 * 60_000);
    r.env.s().meter.updated_at = Some(r.clock.now_ms() as f64);
    r.svc.tick().await;
    assert_eq!(r.env.s().reads, 2);
    assert_ne!(r.svc.status()["readback"]["at"], at1);
}

#[tokio::test]
async fn dienst_sprung_vorwaerts_keine_vorzeitige_ruecklesung() {
    let r = svc(victron("pct60"));
    r.svc.tick().await;
    r.clock.set(r.clock.now_ms() + 3_600_000);
    r.clock.advance(5000);
    r.env.s().meter.updated_at = Some(r.clock.now_ms() as f64);
    r.svc.tick().await;
    assert_eq!(r.env.s().reads, 1);
}

#[tokio::test]
async fn dienst_ruecklesung_abweichend_schreibt_neu() {
    let r = svc(victron("pct60"));
    r.env.s().regs = vec![5000];
    r.svc.tick().await;
    assert_eq!(*r.writes.lock().expect("l"), vec![Some(6000.0), Some(6000.0)], "abweichend → reapply");
    assert!(r.env.s().logs.iter().any(|l| l.0 == "feed_in_cap_readback_mismatch"));
    assert_eq!(r.svc.status()["readback"]["readW"], 5000);
}

#[tokio::test]
async fn dienst_ruecksprung_stehender_zaehler_veraltet_nach_15_s() {
    let r = svc(victron("pct60"));
    r.env.s().export_w = Some(7000.0);
    r.clock.set(r.clock.now_ms() - 3_600_000);
    for _ in 0..=16 {
        r.svc.tick().await;
        r.clock.advance(5000);
    }
    assert!(!r.env.s().warnings.contains_key("feed_in_cap_exceeded"));
    assert!(!r.svc.meter_fresh());
}

#[tokio::test]
async fn dienst_frischer_zaehler_auch_mit_stempel_in_der_zukunft() {
    let r = svc(victron("pct60"));
    assert!(r.svc.meter_fresh());
    r.clock.set(r.clock.now_ms() - 3_600_000);
    r.clock.advance(1000);
    assert!(r.svc.meter_fresh(), "1 s alt");
    r.env.s().meter.ok = false;
    assert!(!r.svc.meter_fresh());
}

#[tokio::test]
async fn erzeuger_marke_gilt_vor_schaetzung() {
    let r = svc(victron("pct60"));
    // Stempel nach Wanduhr frisch, Erzeuger-Marke aber 20 s alt → veraltet.
    let m = r.svc.mono_ms();
    r.clock.advance(20_000);
    let now = r.clock.now_ms() as f64;
    r.env.s().meter = MeterView { ok: true, updated_at: Some(now), updated_at_mono: Some(m) };
    assert!(!r.svc.meter_fresh());
}

#[test]
fn iso_wie_javascript() {
    assert_eq!(iso(1_800_000_000_000.0), "2027-01-15T08:00:00.000Z");
    assert_eq!(iso(0.0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(951_782_400_123.0), "2000-02-29T00:00:00.123Z");
}

// ── Route GET /api/feed-in-cap/status (Node routes-api.js:5754) ──

#[tokio::test]
async fn route_status_ohne_dienst_503_sonst_ok_mit_zustand() {
    use dvhub_watch::routes::status_response;
    let (code, body) = status_response(None);
    assert_eq!(code.as_u16(), 503);
    assert_eq!(body, json!({ "ok": false, "error": "feed_in_cap_unavailable" }));
    let r = svc(victron("pct60"));
    r.svc.tick().await;
    let (code, body) = status_response(Some(&r.svc));
    assert_eq!(code.as_u16(), 200);
    let mut want = serde_json::Map::new();
    want.insert("ok".into(), J::Bool(true));
    want.extend(r.svc.status().as_object().expect("obj").clone());
    assert_eq!(body, J::Object(want));
    assert_eq!(body.as_object().expect("o").keys().next().map(String::as_str), Some("ok"));
    assert_eq!(body["limitW"], 6000);
}
