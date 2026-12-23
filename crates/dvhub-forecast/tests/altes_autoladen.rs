//! Altes Autoladen in der Verbrauchsprognose (A-P13-54): Plant DVhub das Auto, zählen auffällig hohe Viertelstunden vor der ersten
//! selbst gemessenen Ladung nicht mit. Echte Datenbank wie `lastprognose_wochentag.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

mod last_db;
use last_db::*;
use serde_json::{Value, json};

const TZ: &str = "Europe/Berlin";
const HAUS: f64 = 600.0;

fn cfg(ev: bool) -> Value {
    json!({"optimizer": {"enabled": true, "eosProxy": {"enabled": true}, "eosOptimizeEv": ev},
           "forecast": {"load": {"adaptiveNight": {"enabled": false}}}})
}

/// Montag, Mittwoch und Freitag von `ab` bis `bis` Uhr Ortszeit.
fn laedt(t: i64, ab: i64, bis: i64) -> bool {
    [1, 3, 5].contains(&dow(t, TZ)) && (ab..bis).contains(&stunde(t, TZ))
}

fn bereich(slots: &[(i64, f64, f64)]) -> (f64, f64) {
    slots.iter().fold((f64::MAX, 0.0_f64), |(l, h), s| (l.min(s.1), h.max(s.1)))
}

/// Trennung seit `update`; die Last kommt aus `last`, die geplante Last ab dem Update aus `geplant`.
async fn anlage(name: &str, update: i64, now: i64, last: impl Fn(i64) -> f64, geplant: impl Fn(i64) -> f64) -> Option<Db> {
    let db = Db::roh(name).await?;
    db.prognose(cfg(true), update).await;
    db.fuellen("load_power_w", "local_live", now - 57 * TAG, now, |t| Some(last(t))).await;
    db.fuellen("load_power_w_ex_managed", "local_live", update, now, |t| Some(last(t) - geplant(t))).await;
    Some(db)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn altes_laden_faellt_weg() {
    let update = ms("2026-12-10T11:07:00Z");
    // Zwei Autos: 11 kW abends, dazu 3,7 kW am Vormittag.
    for (name, abends, morgens) in [("alt_11", 11_000.0, 0.0), ("alt_37", 3_700.0, 0.0), ("alt_zwei", 11_000.0, 3_700.0)] {
        let auto = |t: i64| if laedt(t, 18, 21) { abends } else { 0.0 } + if laedt(t, 9, 12) { morgens } else { 0.0 };
        // Kurz nach dem Update (noch keine Ladung gemessen) und zwei Wochen später.
        for now in [update + 3 * 3_600_000, update + 14 * TAG] {
            let Some(db) = anlage(name, update, now, |t| HAUS + auto(t), auto).await else { return };
            assert_eq!(bereich(&db.prognose(cfg(true), now).await), (HAUS, HAUS), "{name}");
            // Ohne Auto-Planung zählt alles wie gemessen.
            assert_eq!(bereich(&db.prognose(cfg(false), now).await).1, HAUS + abends, "{name}");
        }
    }
}

/// Mehr als ein Fünftel hoher Werte (Gewerbe): alles bleibt drin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gewerbe_bleibt_unveraendert() {
    let (update, now) = (ms("2026-12-10T11:07:00Z"), ms("2026-12-10T14:00:00Z"));
    let last = |t| if (1..6).contains(&dow(t, TZ)) && (8..17).contains(&stunde(t, TZ)) { 9_000.0 } else { 1_000.0 };
    let Some(db) = anlage("alt_gewerbe", update, now, last, |_| 0.0).await else { return };
    assert_eq!(db.prognose(cfg(true), now).await, db.prognose(cfg(false), now).await);
}

/// Ab der ersten gemessenen Ladung zieht DVhub das Laden selbst ab. Hohe Hauslast danach (Sauna am Samstag) bleibt drin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nach_der_ersten_gemessenen_ladung_bleibt_hohe_hauslast() {
    let (update, now) = (ms("2026-11-20T11:07:00Z"), ms("2026-12-17T11:00:00Z"));
    let auto = |t: i64| if laedt(t, 18, 21) { 11_000.0 } else { 0.0 };
    let sauna = |t: i64| if dow(t, TZ) == 6 && stunde(t, TZ) == 20 { 6_000.0 } else { 0.0 };
    let Some(db) = anlage("alt_sauna", update, now, |t| HAUS + auto(t) + sauna(t), auto).await else { return };
    for (t, w, _) in db.prognose(cfg(true), now).await {
        assert_eq!(w, HAUS + sauna(t), "{}", dvhub_forecast::js::iso(t));
    }
}

/// Die Wallbox wird nie gemessen: Der Filter bleibt an.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_nie_gemessen() {
    let (update, now) = (ms("2026-12-01T11:07:00Z"), ms("2027-03-01T11:00:00Z"));
    let last = |t| HAUS + if laedt(t, 18, 21) { 11_000.0 } else { 0.0 };
    let Some(db) = anlage("alt_nie", update, now, last, |_| 0.0).await else { return };
    assert_eq!(bereich(&db.prognose(cfg(true), now).await), (HAUS, HAUS));
}

/// Das Auto kommt drei Monate nach dem Update in die Planung.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_spaeter_eingeplant() {
    let (update, geplant_ab) = (ms("2026-12-01T11:07:00Z"), ms("2027-03-01T11:00:00Z"));
    let now = geplant_ab + 10 * TAG;
    let auto = |t: i64| if laedt(t, 18, 21) { 11_000.0 } else { 0.0 };
    let Some(db) = anlage("alt_spaeter", update, now, |t| HAUS + auto(t), |t| if t >= geplant_ab { auto(t) } else { 0.0 }).await else {
        return;
    };
    assert_eq!(bereich(&db.prognose(cfg(true), now).await), (HAUS, HAUS));
}

/// Beide Zeitumstellungen zwischen altem Laden und heute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn altes_laden_ueber_die_zeitumstellung() {
    for (name, update) in [("alt_herbst", "2027-10-28T11:07:00Z"), ("alt_fruehjahr", "2027-03-25T11:07:00Z")] {
        let update = ms(update);
        let auto = |t: i64| if laedt(t, 1, 4) { 11_000.0 } else { 0.0 };
        let Some(db) = anlage(name, update, update + 6 * TAG, |t| HAUS + auto(t), auto).await else { return };
        assert_eq!(bereich(&db.prognose(cfg(true), update + 6 * TAG).await), (HAUS, HAUS), "{name}");
    }
}

/// Eigene Messung und VRM derselben Viertelstunde zählen einmal, die eigene gilt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn je_viertelstunde_zaehlt_eine_quelle() {
    let Some(db) = Db::neu("alt_quellen").await else { return };
    let now = ms("2026-12-17T11:00:00Z");
    db.fuellen("load_power_w", "local_live", now - 14 * TAG, now, |_| Some(1_000.0)).await;
    db.fuellen("load_power_w", "vrm_import", now - 28 * TAG, now, |t| Some(if t < now - 14 * TAG { 1_000.0 } else { 3_000.0 })).await;
    let p = db.prognose(cfg(false), now).await;
    assert_eq!(bereich(&p), (1_000.0, 1_000.0));
    // Vier Viertelstunden je Woche: 16 Messwerte, nicht 24 oder 32.
    assert!(p.iter().all(|s| s.2 == 0.7), "{:?}", p[0]);
}

/// Die Nacht-Korrektur holt das alte Laden nicht zurück.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nacht_korrektur_ohne_altes_laden() {
    // Die Nacht-Abfrage rechnet mit der Uhr der Datenbank.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let auto = |t: i64| if stunde(t, TZ) == 1 + t.div_euclid(TAG) % 4 { 11_000.0 } else { 0.0 };
    let Some(db) = anlage("alt_nacht", now, now, |t| HAUS + auto(t), |_| 0.0).await else { return };
    let mut c = cfg(true);
    c["forecast"]["load"]["adaptiveNight"]["enabled"] = json!(true);
    assert_eq!(bereich(&db.prognose(c, now).await), (HAUS, HAUS));
}

/// Der Ist-Wert der Genauigkeit ist dieselbe Hauslast: Geplantes und altes Laden zählen nicht als Prognosefehler.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn genauigkeit_ohne_auto() {
    let now = ms("2026-12-17T03:00:00Z");
    let auto = |t: i64| if (18..21).contains(&stunde(t, TZ)) { 11_000.0 } else { 0.0 };
    // Gestern war die Ladung geplant und gemessen.
    let Some(db) = anlage("alt_ist", now - 10 * TAG, now, |t| HAUS + auto(t), auto).await else { return };
    assert_eq!(db.genauigkeit(cfg(true), now, HAUS).await, Some((0.0, 24)));
    let ohne = db.genauigkeit(cfg(false), now, HAUS).await.unwrap();
    assert_eq!((ohne.0.round(), ohne.1), (1_375.0, 24), "ohne Auto-Planung wie gemessen");
    // Gestern noch altes Laden: Diese drei Stunden und die Viertelstunde danach werden nicht bewertet.
    let Some(db) = anlage("alt_ist_vor", now, now, |t| HAUS + auto(t), |_| 0.0).await else { return };
    assert_eq!(db.genauigkeit(cfg(true), now, HAUS).await, Some((0.0, 20)));
}

/// Leere Datenbank: Standardlast, kein Abbruch. Fehlt die Tabelle mit dem Zeitpunkt, legt der Lauf sie an.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leere_datenbank_und_fehlende_tabelle() {
    let Some(db) = Db::roh("alt_leer").await else { return };
    let now = ms("2026-12-17T11:00:00Z");
    assert_eq!(bereich(&db.prognose(cfg(true), now).await), (800.0, 800.0));
    assert_eq!(db.genauigkeit(cfg(true), now, HAUS).await, None);
    db.sql("DROP TABLE IF EXISTS load_separation_since", &[]).await;
    db.fuellen("load_power_w", "vrm_import", now - 28 * TAG, now, |t| Some(HAUS + if laedt(t, 18, 21) { 11_000.0 } else { 0.0 })).await;
    assert!(db.genauigkeit(cfg(true), now, HAUS).await.is_some());
    db.sql("DROP TABLE IF EXISTS load_separation_since", &[]).await;
    assert_eq!(bereich(&db.prognose(cfg(true), now).await), (HAUS, HAUS));
}

/// Auto wochenlang weg (Urlaub, Werkstatt): Solange die letzte geplante Ladung keine 56 Tage her ist, bleibt hohe Hauslast drin.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_wochenlang_weg() {
    let (update, now) = (ms("2026-12-01T11:07:00Z"), ms("2027-03-01T11:00:00Z"));
    let sauna = |t: i64| if stunde(t, TZ) == 17 + dow(t, TZ) % 4 { 6_000.0 } else { 0.0 };
    for (name, tage, hoch) in [("alt_weg_29", 29, HAUS + 6_000.0), ("alt_weg_52", 52, HAUS + 6_000.0), ("alt_weg_57", 57, HAUS)] {
        let auto = |t: i64| if t < now - tage * TAG && laedt(t, 18, 21) { 11_000.0 } else { 0.0 };
        let Some(db) = anlage(name, update, now, |t| HAUS + auto(t) + sauna(t), auto).await else { return };
        // Nach 56 Tagen gilt das Auto als nie gemessen: Der Filter schützt wieder vor ungemessenem Laden.
        assert_eq!(bereich(&db.prognose(cfg(true), now).await).1, hoch, "{name}");
    }
}

/// Jede Nacht zur selben Uhrzeit geladen: Die leeren Stunden liegen zwischen ihren Nachbarn, die Reihe ist kein Kaltstart.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn taeglich_dieselbe_ladezeit() {
    let now = ms("2026-12-17T11:00:00Z");
    // 0 Uhr 600 W, 4 Uhr 1000 W: dazwischen 700, 800, 900 W. Auch über Mitternacht.
    let haus = |t: i64| HAUS + 100.0 * stunde(t, TZ).min(4) as f64;
    for (name, ab, ausnahme) in [("alt_taeglich", 1, false), ("alt_ausnahme", 1, true), ("alt_mitternacht", 23, false)] {
        // Mit Ausnahme: In einer Nacht wurde nicht geladen, es bleiben vier Messwerte je Stunde.
        let laden = |t: i64| (stunde(t, TZ) - ab).rem_euclid(24) < 3 && !(ausnahme && (now - 8 * TAG..now - 7 * TAG).contains(&t));
        let Some(db) = anlage(name, now, now, |t| haus(t) + if laden(t) { 11_000.0 } else { 0.0 }, |_| 0.0).await else { return };
        for (t, w, c) in db.prognose(cfg(true), now).await {
            let soll = match (ab, stunde(t, TZ)) {
                // 22 Uhr 1000 W, 2 Uhr 800 W.
                (23, h @ (23 | 0 | 1)) => 1_000.0 - 50.0 * ((h + 2) % 24) as f64,
                _ => haus(t),
            };
            assert_eq!((w, c >= 0.5), (soll, true), "{name} {}", dvhub_forecast::js::iso(t));
        }
    }
}

/// Wenige Daten bleiben ein Kaltstart: neue Anlage mit zehn Stunden Messung, und eine Lücke, die kein Laden erklärt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wenige_daten_bleiben_kaltstart() {
    let now = ms("2026-12-17T20:00:00Z");
    for (name, tage, von, bis) in [("alt_kalt_neu", 1, 9, 19), ("alt_kalt_luecke", 28, 6, 23)] {
        let Some(db) = Db::neu(name).await else { return };
        db.fuellen("load_power_w", "local_live", now - tage * TAG, now, |t| (von..bis).contains(&stunde(t, TZ)).then_some(HAUS)).await;
        for (t, w, c) in db.prognose(cfg(true), now).await.into_iter().filter(|s| !(von..bis).contains(&stunde(s.0, TZ))) {
            assert_eq!((w, c), (800.0, 0.3), "{name} {}", dvhub_forecast::js::iso(t));
        }
    }
}

// ── Fälle, die die Regel nicht ideal behandelt (Bericht); festgehalten ist das Verhalten des freigegebenen Entwurfs ──

/// Eine nur teilweise gemessene eigene Viertelstunde gilt vor dem vollständigen VRM-Wert (die Historie nimmt dort VRM).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grenzfall_eigene_messung_unvollstaendig() {
    let Some(db) = Db::neu("alt_teil").await else { return };
    let now = ms("2026-12-17T11:00:00Z");
    db.fuellen("load_power_w", "local_live", now - 28 * TAG, now, |_| Some(300.0)).await;
    db.fuellen("load_power_w", "vrm_import", now - 28 * TAG, now, |_| Some(900.0)).await;
    assert_eq!(bereich(&db.prognose(cfg(false), now).await), (300.0, 300.0));
}
