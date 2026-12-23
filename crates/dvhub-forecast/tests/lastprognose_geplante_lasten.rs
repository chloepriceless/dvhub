//! PL-4 (Gesamtreview 21.12.2026): Laden, das DVhub selbst plant, steht nicht noch einmal in der Lastprognose. Echte
//! Datenbank wie `lastprognose_wochentag.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

mod last_db;
use last_db::*;
use serde_json::{Value, json};

const TZ: &str = "Europe/Berlin";
const HAUS: f64 = 600.0;
const AUTO: f64 = 11_000.0;

fn laedt(t: i64) -> bool {
    [22, 23, 0].contains(&stunde(t, TZ))
}

fn cfg(ev: bool, nacht: bool, mehr: Value) -> Value {
    let mut c = json!({"optimizer": {"enabled": true, "eosProxy": {"enabled": true}, "eosOptimizeEv": ev},
           "forecast": {"load": {"adaptiveNight": {"enabled": nacht}}}});
    c.as_object_mut().unwrap().extend(mehr.as_object().unwrap().clone());
    c
}

/// Vier Wochen: jede Nacht 22 bis 1 Uhr lädt das Auto; die bereinigte Reihe kennt es.
async fn vier_wochen(name: &str) -> Option<(Db, i64)> {
    let db = Db::neu(name).await?;
    let now = ms("2026-12-17T11:00:00Z");
    let von = now - 27 * TAG;
    db.fuellen("load_power_w", "local_live", von, now, |t| Some(HAUS + if laedt(t) { AUTO } else { 0.0 })).await;
    db.fuellen("load_power_w_ex_managed", "local_live", von, now, |_| Some(HAUS)).await;
    Some((db, now))
}

fn spitze(slots: &[(i64, f64, f64)]) -> f64 {
    slots.iter().map(|s| s.1).fold(0.0, f64::max)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geplantes_laden_steckt_nicht_in_der_prognose() {
    let Some((db, now)) = vier_wochen("ev_an").await else { return };
    assert_eq!(spitze(&db.prognose(cfg(true, false, json!({})), now).await), HAUS);
}

/// Auch die Nacht-Korrektur bringt das Auto nicht zurück.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nacht_korrektur_ohne_geplantes_laden() {
    // Die Nacht-Abfrage rechnet mit der Uhr der Datenbank.
    let Some(db) = Db::neu("ev_nacht").await else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    db.fuellen("load_power_w", "local_live", now - 27 * TAG, now, |t| Some(HAUS + if laedt(t) { AUTO } else { 0.0 })).await;
    db.fuellen("load_power_w_ex_managed", "local_live", now - 27 * TAG, now, |_| Some(HAUS)).await;
    assert_eq!(spitze(&db.prognose(cfg(true, true, json!({})), now).await), HAUS);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_planung_bleibt_die_gemessene_last() {
    let Some((db, now)) = vier_wochen("ev_aus").await else { return };
    assert_eq!(spitze(&db.prognose(cfg(false, false, json!({})), now).await), HAUS + AUTO);
    // Planung des Autos eingeschaltet, aber DVhub plant gar nicht mit EOS.
    let mut ohne_eos = cfg(true, false, json!({}));
    ohne_eos["optimizer"]["eosProxy"]["enabled"] = json!(false);
    assert_eq!(spitze(&db.prognose(ohne_eos, now).await), HAUS + AUTO);
}

/// Tage ohne bereinigte Reihe (vor 1.1.1, VRM-Import) zählen mit ihrer gemessenen Last weiter; eine Viertelstunde mit
/// lückenhaften eigenen Werten verfälscht den VRM-Wert nicht.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_bereinigte_reihe_gilt_die_rohreihe() {
    let Some(db) = Db::neu("ev_alt").await else { return };
    let now = ms("2026-12-17T11:00:00Z");
    db.fuellen("load_power_w", "vrm_import", now - 27 * TAG, now, |_| Some(900.0)).await;
    // Nur ein Drittel der Viertelstunde gemessen: beide Reihen gleich unvollständig.
    db.fuellen("load_power_w_ex_managed", "local_live", now - 5 * TAG, now, |_| Some(300.0)).await;
    assert_eq!(spitze(&db.prognose(cfg(true, false, json!({})), now).await), 900.0);
}

/// Geplanter Heizstab ohne E-Auto-Planung: abgezogen, aber nicht mit TeslaMate – dort enthielt die Reihe bis 1.1.0 auch
/// das nicht geplante Auto.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geplanter_heizstab() {
    let Some((db, now)) = vier_wochen("stab").await else { return };
    let stab = json!({"devices": [{"id": "stab", "name": "Heizstab", "schedulable": true, "kind": "modulating",
        "plan": {"maxPowerW": 3000, "capacityWh": 9000}, "endpoint": {"type": "mypv", "host": "127.0.0.1"}}]});
    assert_eq!(spitze(&db.prognose(cfg(false, false, stab.clone()), now).await), HAUS);
    let mut mit_tesla = cfg(false, false, stab);
    mit_tesla["integrations"] = json!({"tesla": {"enabled": true}});
    assert_eq!(spitze(&db.prognose(mit_tesla, now).await), HAUS + AUTO);
}

/// Gegenprüfung P3-2: Bis 1.1.0 zog die bereinigte Reihe jedes Gerät mit `managed` ab, auch ungeplante (Wärmepumpe). Sie gilt
/// deshalb erst ab dem ersten Start mit 1.1.1; davor zählt die gemessene Last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bereinigte_reihe_gilt_erst_ab_dem_update() {
    let Some(db) = Db::roh("ev_update").await else { return };
    let update = ms("2026-12-10T11:07:00Z");
    // Erster Start mit 1.1.1; ein späterer Start verschiebt den Zeitpunkt nicht.
    db.prognose(cfg(true, false, json!({})), update).await;
    let now = update + 14 * TAG;
    let von = update - 13 * TAG;
    db.fuellen("load_power_w", "local_live", von, now, |_| Some(2_600.0)).await;
    db.fuellen("load_power_w_ex_managed", "local_live", von, now, |t| Some(if t < update { 600.0 } else { 2_000.0 })).await;
    let p = db.prognose(cfg(true, false, json!({})), now).await;
    // Je Wochentag und Stunde gleich viele Tage davor (2600 W gemessen) und danach (2000 W ohne geplantes Laden).
    let (lo, hi) = p.iter().fold((f64::MAX, 0.0_f64), |(l, h), s| (l.min(s.1), h.max(s.1)));
    assert!(lo >= 1_999.0 && hi <= 2_601.0, "{lo} bis {hi} W: Werte vor dem Update abgezogen");
    assert!(lo < 2_400.0, "{lo} W: Werte nach dem Update nicht abgezogen");
}

/// N-4: Ging die Uhr beim ersten Start vor, läge der Zeitpunkt in der Zukunft und nichts würde abgezogen. Eine Uhr weit in der
/// Vergangenheit (Gerät ohne Uhrenbatterie beim Hochfahren) verschiebt ihn nicht.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn falsche_uhr_beim_ersten_start() {
    let (update, alt) = (ms("2026-12-10T11:07:00Z"), ms("2020-01-01T00:00:00Z"));
    // E-3: Die alte Uhr kann auch beim allerersten Start laufen; dann zählt der erste Start mit richtiger Zeit.
    for (name, starts) in [("ev_uhr", vec![update + 400 * TAG, update, alt]), ("ev_uhr_alt", vec![alt, update, alt])] {
        let Some(db) = Db::roh(name).await else { return };
        let c = || cfg(true, false, json!({}));
        for start in starts {
            db.prognose(c(), start).await;
        }
        let now = update + 14 * TAG;
        let von = update - 13 * TAG;
        db.fuellen("load_power_w", "local_live", von, now, |_| Some(2_600.0)).await;
        db.fuellen("load_power_w_ex_managed", "local_live", von, now, |t| Some(if t < update { 600.0 } else { 2_000.0 })).await;
        let p = db.prognose(c(), now).await;
        let (lo, hi) = p.iter().fold((f64::MAX, 0.0_f64), |(l, h), s| (l.min(s.1), h.max(s.1)));
        assert!(lo >= 1_999.0 && hi <= 2_601.0 && lo < 2_400.0, "{name}: {lo} bis {hi} W");
    }
}
