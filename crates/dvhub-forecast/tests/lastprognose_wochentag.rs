//! PL-5 (Gesamtreview 21.12.2026): Die Lastprognose nimmt je Zielzeitpunkt den passenden Wochentag in Ortszeit, auch
//! über eine Zeitumstellung und mit wenig Daten. Läuft gegen eine echte Datenbank (`DVHUB_P12_WEGWERF`, setzt
//! `scripts/in-builder.sh`); ohne Datenbank übersprungen, im Bau-Container ist das ein Fehler.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

mod last_db;
use last_db::*;
use serde_json::json;

const WERKTAG: f64 = 500.0;
const WOCHENENDE: f64 = 3000.0;

/// Werktags 500 W, am Wochenende 3000 W, je Stunde 10 W mehr, je Wochentag 1 W mehr.
fn muster(dow: i64, h: i64) -> f64 {
    (if dow == 0 || dow == 6 { WOCHENENDE } else { WERKTAG }) + 10.0 * h as f64 + dow as f64
}

async fn alle_slots_passen(name: &str, now: i64, tz: &str) {
    let Some(db) = Db::neu(name).await else { return };
    db.fuellen("load_power_w", "local_live", now - 27 * TAG, now, |t| Some(muster(dow(t, tz), stunde(t, tz)))).await;
    let slots = db.prognose(json!({"schedule": {"timezone": tz}, "forecast": {"load": {"adaptiveNight": {"enabled": false}}}}), now).await;
    assert_eq!(slots.len(), 72);
    let mut falsch = Vec::new();
    for (t, w, c) in &slots {
        let soll = muster(dow(*t, tz), stunde(*t, tz));
        if (w - soll).abs() > 0.5 || *c < 0.5 {
            falsch.push(format!("{}: ist {w} soll {soll} (Konfidenz {c})", dvhub_forecast::js::iso(*t)));
        }
    }
    assert!(falsch.is_empty(), "{} von 72 Stunden falsch, z. B. {}", falsch.len(), falsch[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jeder_tag_bekommt_seinen_wochentag() {
    let jetzt = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    alle_slots_passen("wt_heute", jetzt, "Europe/Berlin").await;
}

/// Freitag vor der Umstellung am 25.10.2026 (Sonntag mit 25 Stunden); 22–24 Uhr UTC liegt in Ortszeit am Folgetag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zeitumstellung_im_herbst() {
    alle_slots_passen("wt_herbst", ms("2026-10-23T12:20:00Z"), "Europe/Berlin").await;
}

/// Freitag vor der Umstellung am 28.03.2027 (Sonntag mit 23 Stunden), Anlage in Helsinki.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn zeitumstellung_im_fruehjahr_in_helsinki() {
    alle_slots_passen("wt_fruehjahr", ms("2027-03-26T12:20:00Z"), "Europe/Helsinki").await;
}

/// Wenig Daten: Fehlt der Wochentag, gelten die ähnlichen Tage (Werktag/Wochenende), sonst alle Tage – nie der feste
/// Standardwert, solange es Messwerte gibt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wenig_daten_nehmen_aehnliche_tage() {
    let Some(db) = Db::neu("wt_wenig").await else { return };
    // Donnerstag 17.12.2026 12:00; Daten nur Montag bis Mittwoch.
    let (now, tz) = (ms("2026-12-17T11:00:00Z"), "Europe/Berlin");
    db.fuellen("load_power_w", "local_live", ms("2026-12-13T23:00:00Z"), ms("2026-12-16T23:00:00Z"), |t| {
        Some(WERKTAG + 10.0 * stunde(t, tz) as f64)
    })
    .await;
    let slots = db.prognose(json!({"forecast": {"load": {"adaptiveNight": {"enabled": false}}}}), now).await;
    for (t, w, c) in &slots {
        assert_eq!(*w, WERKTAG + 10.0 * stunde(*t, tz) as f64, "{}", dvhub_forecast::js::iso(*t));
        let wochenende = [0, 6].contains(&dow(*t, tz));
        assert_eq!(*c, if wochenende { 0.3 } else { 0.5 }, "{}", dvhub_forecast::js::iso(*t));
    }
}

/// Ein einzelner Ausfalltag macht die Reihe nicht unbrauchbar: Die dünn belegten Stunden nehmen die übrigen Werktage.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn luecke_an_einem_wochentag() {
    let Some(db) = Db::neu("wt_luecke").await else { return };
    let (now, tz) = (ms("2026-12-17T11:00:00Z"), "Europe/Berlin");
    // Freitags zwischen 8 und 12 Uhr nie Messwerte.
    db.fuellen("load_power_w", "local_live", now - 27 * TAG, now, |t| {
        (!(dow(t, tz) == 5 && (8..12).contains(&stunde(t, tz)))).then_some(700.0 + stunde(t, tz) as f64)
    })
    .await;
    let slots = db.prognose(json!({"forecast": {"load": {"adaptiveNight": {"enabled": false}}}}), now).await;
    for (t, w, c) in &slots {
        assert_eq!(*w, 700.0 + stunde(*t, tz) as f64, "{}", dvhub_forecast::js::iso(*t));
        assert!(*c >= 0.5, "{}: Konfidenz {c}", dvhub_forecast::js::iso(*t));
    }
}
