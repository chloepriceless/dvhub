//! Fehlerbilder des Pollers.

use dvhub_config::EffectiveConfig;
use dvhub_drivers::plan::build_plan;
use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::FakeClock;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Antworten je Adresse: Wörter, Fehler oder Verzögerung (ms, mit der Fake-Uhr verrechnet).
#[derive(Clone, Default)]
struct Fake {
    words: Arc<Mutex<HashMap<u16, Result<Vec<u16>, String>>>>,
    delay_ms: Arc<Mutex<HashMap<u16, u64>>>,
    clock: Option<FakeClock>,
}

impl RegisterSource for Fake {
    fn read(&self, req: ReadRequest) -> impl std::future::Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let r = self.words.lock().expect("lock").get(&req.address).cloned().unwrap_or_else(|| Ok(vec![1; usize::from(req.quantity)]));
        let d = self.delay_ms.lock().expect("lock").get(&req.address).copied().unwrap_or(0);
        let clock = self.clock.clone();
        async move {
            if d > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(d)).await;
                if let Some(c) = clock {
                    c.advance(d as i64);
                }
            }
            r
        }
    }
}

fn cfg() -> EffectiveConfig {
    let mut prof: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/hersteller/victron.json")).expect("p");
    prof["victron"]["host"] = "192.0.2.1".into();
    for b in ["points"] {
        for v in prof[b].as_object_mut().expect("o").values_mut() {
            v["host"] = "192.0.2.1".into();
            v["port"] = 502.into();
            v["unitId"] = 100.into();
            v["timeoutMs"] = 1000.into();
        }
    }
    prof["meter"]["host"] = "192.0.2.1".into();
    prof["meter"]["unitId"] = 100.into();
    prof["meterPollMs"] = 2000.into();
    prof["manufacturer"] = "victron".into();
    EffectiveConfig::new(prof)
}

#[tokio::test]
async fn zu_kurze_zaehlerantwort_ist_fehler_nicht_null_watt() {
    let f = Fake::default();
    f.words.lock().expect("lock").insert(820, Ok(vec![500])); // nur L1 statt L1–L3
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f, FakeClock::new(1_000));
    p.poll_once().await;
    assert!(!p.meter.ok, "Zähler darf nicht ok sein");
    assert!(p.meter.error.as_deref().is_some_and(|e| e.contains("short response")), "{:?}", p.meter.error);
    assert_eq!(p.meter.consecutive_errors, 1);
}

#[tokio::test]
async fn frische_stempel_nach_eintreffen_nicht_nach_einsammeln() {
    // Ein früh eingereihter Punkt wartet 300 ms (andere Verbindung), ein später ist sofort da:
    // der schnelle Punkt bekommt seinen eigenen, frühen Stempel.
    let clock = FakeClock::new(10_000);
    let f = Fake { clock: Some(clock.clone()), ..Default::default() };
    f.delay_ms.lock().expect("lock").insert(843, 300); // soc langsam
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f, clock.clone());
    p.poll_once().await;
    let soc_at = p.victron.field_updated_at["soc"];
    let bat_at = p.victron.field_updated_at["batteryPowerW"];
    assert_eq!(bat_at, 10_000, "schneller Punkt sofort gestempelt");
    assert_eq!(soc_at, 10_300);
}

#[tokio::test]
async fn netzspannung_behaelt_letzte_gute_messung_bei_fehler() {
    let clock = FakeClock::new(0);
    let f = Fake::default();
    f.words.lock().expect("lock").insert(2616, Ok(vec![2301, 0, 2302, 0, 2303]));
    f.words.lock().expect("lock").insert(2644, Ok(vec![5001]));
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f.clone(), clock.clone());
    // 84694cce: der Takt der Netzspannung läuft monoton (Wanduhr und monotone Uhr laufen hier gemeinsam).
    clock.advance(10_000);
    p.poll_once().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    p.apply_background();
    let gv = p.victron.grid_voltage.clone().expect("gv");
    assert_eq!((gv.l1, gv.frequency_hz, gv.updated_at), (Some(230.1), Some(50.01), Some(10_000)));
    // Frequenz-Lesung scheitert: Node wirft → letzte Messung bleibt samt Zeit, Fehler gemeldet.
    f.words.lock().expect("lock").insert(2644, Err("modbus timeout".into()));
    clock.advance(30_000);
    p.poll_once().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    p.apply_background();
    let gv2 = p.victron.grid_voltage.clone().expect("gv");
    assert_eq!((gv2.l1, gv2.frequency_hz, gv2.updated_at), (Some(230.1), Some(50.01), Some(10_000)));
    assert_eq!(gv2.error.as_deref(), Some("modbus timeout"));
}

/// Ein bewusst geleerter Zähler (E8 Richtung unbekannt, E10 ausgeblendet) zählt nicht als
/// Lesefehler im Takt-Bericht und nicht für den Backoff; ein echter Lesefehler schon (Node: Fehlermetrik nur dort).
#[tokio::test]
async fn geleerter_zaehler_ist_kein_lesefehler() {
    // E8: Zähler als Lesepunkt mit Richtungsregister, das einen unbekannten Wert meldet.
    let mut c = cfg().get("").cloned().expect("cfg");
    c["meter"] = serde_json::json!({"fc": 3, "address": 100, "layout": "point", "host": "192.0.2.1", "port": 502, "unitId": 100,
                                    "direction": {"address": 101, "values": {"0": 1}}});
    let f = Fake::default();
    f.words.lock().expect("lock").insert(100, Ok(vec![500, 7]));
    let mut p = Poller::new(build_plan(&EffectiveConfig::new(c)).expect("plan"), f, FakeClock::new(1_000));
    let rep = p.poll_once().await;
    assert!(!p.meter.ok && p.meter.grid_total_w.is_none(), "{:?}", p.meter);
    assert_eq!((rep.errors, p.meter.consecutive_errors), (0, 0), "E8: kein Lesefehler");

    // E10: Kennungsprobe passt nicht, Zähler ausgeblendet.
    let mut c = cfg().get("").cloned().expect("cfg");
    c["victron"]["identityProbe"] =
        serde_json::json!({"checks": [{"fc": 3, "address": 40000, "equals": [58332]}], "hideOnMismatch": ["meter"]});
    let mut p = Poller::new(build_plan(&EffectiveConfig::new(c)).expect("plan"), Fake::default(), FakeClock::new(1_000));
    let rep = p.poll_once().await;
    assert!(!p.meter.ok && p.meter.error.as_deref().is_some_and(|e| e.starts_with("Kennungsprobe passt nicht")), "{:?}", p.meter);
    assert_eq!((rep.errors, p.meter.consecutive_errors), (0, 0), "E10: kein Lesefehler");

    // Echter Lesefehler: zählt.
    let f = Fake::default();
    f.words.lock().expect("lock").insert(820, Err("modbus timeout".into()));
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f, FakeClock::new(1_000));
    let rep = p.poll_once().await;
    assert_eq!((rep.errors, p.meter.consecutive_errors), (1, 1), "Zeitüberschreitung ist ein Lesefehler");
}

/// A24 (84694cce): ein Rücksprung der Wanduhr hält die Netzspannung nicht an; ein Sprung vorwärts zieht sie nicht vor.
#[tokio::test]
async fn netzspannung_takt_monoton_bei_uhrsprung() {
    let clock = FakeClock::new(1_000_000);
    let f = Fake::default();
    f.words.lock().expect("lock").insert(2616, Ok(vec![2301, 0, 2302, 0, 2303]));
    f.words.lock().expect("lock").insert(2644, Ok(vec![5001]));
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f.clone(), clock.clone());
    // Wanduhr springt 2 h vor, monoton erst 5 s vergangen: noch keine Lesung (erste nach 10 s).
    clock.set(1_000_000 + 7_200_000);
    clock.advance_mono(5_000);
    p.poll_once().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    p.apply_background();
    assert!(p.victron.grid_voltage.is_none(), "Sprung vorwärts darf die erste Lesung nicht vorziehen");
    // Wanduhr springt 1 h zurück, monoton 10 s vergangen: Lesung fällig.
    clock.set(1_000_000 - 3_600_000);
    clock.advance_mono(5_000);
    p.poll_once().await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    p.apply_background();
    let gv = p.victron.grid_voltage.clone().expect("Rücksprung darf die Lesung nicht anhalten");
    assert_eq!(gv.updated_at, Some(1_000_000 - 3_600_000), "Stempel bleibt Wanduhr (Anzeige)");
    assert!(gv.updated_mono.is_some(), "monotone Marke gesetzt");
}

/// Zwischenstände (Profil-Schatten, SMA mit 10 s je Anfrage): Node schreibt Zähler und jeden Punkt sofort in
/// `state`. Erst der Zähler, dann jeder Punkt in Reihenfolge mit seinem Wert und `updatedAt` bis dahin.
#[tokio::test]
async fn zwischenstaende_wie_node_state() {
    use dvhub_drivers::poller::Progress;
    let clock = FakeClock::new(10_000);
    let f = Fake { clock: Some(clock.clone()), ..Default::default() };
    f.words.lock().expect("lock").insert(843, Ok(vec![55]));
    f.words.lock().expect("lock").insert(820, Ok(vec![500, 0, 0]));
    let mut p = Poller::new(build_plan(&cfg()).expect("plan"), f, clock.clone());
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = std::sync::Arc::default();
    let s2 = seen.clone();
    p.set_progress(Some(std::sync::Arc::new(move |pr: Progress<'_>| {
        let line = match pr {
            Progress::Meter { meter, victron } => format!("meter ok={} import={}", meter.ok, victron.grid_import_w),
            Progress::Point { name, victron } => {
                format!("{name}={:?} at={:?}", victron.values.get(name).copied().flatten(), victron.updated_at)
            }
        };
        s2.lock().expect("l").push(line);
    })));
    p.poll_once().await;
    let seen = seen.lock().expect("l").clone();
    // Bezug/Einspeisung schon zum Zählerstand (Node deriveGridFlows direkt nach pollMeter).
    assert!(seen[0].starts_with("meter ok=true import=500"), "{seen:?}");
    assert!(seen.iter().any(|l| l.starts_with("soc=Some(55") && l.ends_with("at=Some(10000)")), "{seen:?}");
    let points: Vec<&str> = seen[1..].iter().map(|l| l.split('=').next().expect("name")).collect();
    assert!(points.len() >= 3 && points[0] == "soc", "Reihenfolge des Plans: {points:?}");
}

/// Profil ohne Netzzähler (`meter.absent`, z. B. Sunny Island: Netz misst ein anderes Gerät): der Poller liest keinen
/// Zähler, Netzwerte bleiben leer, und das ist kein Lesefehler je Takt (kein Backoff, keine Fehlerzählung).
#[tokio::test]
async fn profil_ohne_zaehler_ist_kein_lesefehler() {
    let mut c = cfg().get("").cloned().expect("cfg");
    c["meter"] = serde_json::json!({"absent": true});
    let f = Fake::default();
    // Jeder Zählerversuch würde hier scheitern; die Punkte lesen normal.
    f.words.lock().expect("lock").insert(0, Err("kein Zähler".into()));
    let mut p = Poller::new(build_plan(&EffectiveConfig::new(c)).expect("plan"), f, FakeClock::new(1_000));
    for _ in 0..3 {
        let rep = p.poll_once().await;
        assert_eq!((rep.errors, p.meter.consecutive_errors), (0, 0), "{:?}", p.meter);
    }
    assert!(!p.meter.ok && p.meter.grid_total_w.is_none(), "{:?}", p.meter);
    assert!(p.meter.error.as_deref().is_some_and(|e| e.contains("ohne Netzzähler")), "{:?}", p.meter.error);
    assert!(p.victron.values.get("soc").copied().flatten().is_some(), "Punkte lesen weiter");
}

/// Hauslast aus PV und Netz: Steht der PV-Wert, ist auch die daraus gerechnete Last so alt.
#[tokio::test]
async fn hauslast_aus_pv_und_netz_traegt_das_alter_der_pv() {
    let mut prof = cfg().value.clone();
    prof["points"]["selfConsumptionW"] = serde_json::json!({"enabled": false, "derive": "pv_plus_grid"});
    let clock = FakeClock::new(10_000);
    let f = Fake::default();
    let pv_reg = u16::try_from(prof["points"]["pvPowerW"]["address"].as_u64().expect("Adresse")).expect("u16");
    let mut p = Poller::new(build_plan(&EffectiveConfig::new(prof)).expect("plan"), f.clone(), clock.clone());
    p.poll_once().await;
    assert!(!p.victron.field_updated_at.contains_key("selfConsumptionW"), "gerade gerechnet");
    f.words.lock().expect("lock").insert(pv_reg, Err("timeout".into()));
    clock.advance(600_000);
    p.poll_once().await;
    assert_eq!(p.victron.field_updated_at["selfConsumptionW"], 10_000, "Last so alt wie der älteste Eingang");
    f.words.lock().expect("lock").remove(&pv_reg);
    p.poll_once().await;
    assert!(!p.victron.field_updated_at.contains_key("selfConsumptionW"), "wieder frisch");
}
