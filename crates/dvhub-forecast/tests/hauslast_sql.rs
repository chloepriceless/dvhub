//! SQL-Baustein „Hauslast“ (`house_load.rs`, A-P13-54) gegen die Abfragen vor dem Umbau und gegen das Vergleichsskript.
#![allow(clippy::unwrap_used, clippy::expect_used)] // Testfälle

mod last_db;
use dvhub_forecast::house_load::{HouseLoad, judged_sql};
use dvhub_forecast::js::iso;
use dvhub_forecast::load_bias_corrector::{NIGHT_SOURCE, build_night_query, night_source};
use dvhub_forecast::load_forecast::{LoadProfile, format_load_slots, load_forecast_query};
use last_db::*;
use serde_json::{Map, Value, json};

/// `LOAD_FORECAST_QUERY` vor dem Umbau, wörtlich (`$3`: geplante Lasten abziehen).
const BISHER: &str = "
    SELECT
      EXTRACT(DOW FROM l.slot_start_utc AT TIME ZONE $1) AS day_of_week,
      EXTRACT(HOUR FROM l.slot_start_utc AT TIME ZONE $1) AS hour_of_day,
      AVG(GREATEST(l.value_num - COALESCE(p.kwh, 0), 0) * 4000) AS avg_power_w,
      COUNT(*) AS sample_count
    FROM energy_slots_15m l
    LEFT JOIN (
      SELECT a.slot_start_utc, GREATEST(a.value_num - b.value_num, 0) AS kwh
      FROM energy_slots_15m a
      JOIN energy_slots_15m b ON b.slot_start_utc = a.slot_start_utc
      WHERE a.series_key = 'load_power_w' AND b.series_key = 'load_power_w_ex_managed'
        AND a.source_kind = 'local_live' AND b.source_kind = 'local_live'
        AND a.unit = 'kWh' AND b.unit = 'kWh'
        AND a.slot_start_utc >= $2::timestamptz - INTERVAL '28 days'
        AND b.slot_start_utc >= $2::timestamptz - INTERVAL '28 days'
        AND b.slot_start_utc >= (SELECT since FROM load_separation_since)
    ) p ON $3::boolean AND p.slot_start_utc = l.slot_start_utc
    WHERE l.series_key = 'load_power_w'
      AND l.source_kind IN ('vrm_import', 'local_live')
      AND l.unit = 'kWh'
      AND l.slot_start_utc >= $2::timestamptz - INTERVAL '28 days'
      AND l.slot_start_utc < $2::timestamptz
    GROUP BY 1, 2
    ORDER BY 1, 2
  ";

async fn neu(db: &Db, load: HouseLoad, tz: &str, now: i64) -> Vec<Map<String, Value>> {
    db.sql(&load_forecast_query(load), &[json!(tz), json!(iso(now))]).await
}

async fn bisher(db: &Db, abzug: bool, tz: &str, now: i64) -> Vec<Map<String, Value>> {
    db.sql(BISHER, &[json!(tz), json!(iso(now)), json!(abzug)]).await
}

/// Unruhige Last in ganzen Zehntelwatt, wiederholbar.
fn unruhig(t: i64) -> f64 {
    let x = (t / VIERTEL).wrapping_mul(2_654_435_761).rem_euclid(1_000_003);
    if x % 11 == 0 { 9_000.0 + x as f64 / 100.0 } else { 200.0 + (x % 25_000) as f64 / 10.0 }
}

/// Mittelwerte auf 1 nW gerundet: Die Reihenfolge der Summanden ist in SQL offen, die letzte Binärstelle damit auch.
fn gerundet(zeilen: Vec<Map<String, Value>>) -> Vec<(String, String, String, String)> {
    let text = |z: &Map<String, Value>, k: &str| dvhub_forecast::js::to_js_string(z.get(k));
    let zeile = |z: &Map<String, Value>| {
        let w = z["avg_power_w"].as_f64().unwrap();
        (text(z, "day_of_week"), text(z, "hour_of_day"), format!("{w:.9}"), text(z, "sample_count"))
    };
    zeilen.iter().map(zeile).collect()
}

/// Ohne Auto-Planung sind die Zeilen gleich: gemessene Last, und mit geplantem Heizstab ohne dessen Last.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ohne_auto_planung_dieselben_zeilen() {
    let Some(db) = Db::roh("sql_gleich").await else { return };
    let now = ms("2026-12-17T11:00:00Z");
    db.prognose(json!({}), now - 9 * TAG).await;
    // Zwei Wochen VRM, dann eigene Messung; einzelne Lücken.
    db.fuellen("load_power_w", "vrm_import", now - 40 * TAG, now - 14 * TAG, |t| (t / VIERTEL % 37 != 0).then(|| unruhig(t))).await;
    db.fuellen("load_power_w", "local_live", now - 14 * TAG, now, |t| (t / VIERTEL % 41 != 0).then(|| unruhig(t))).await;
    db.fuellen("load_power_w_ex_managed", "local_live", now - 14 * TAG, now, |t| Some((unruhig(t) - 1_500.0).max(0.0))).await;
    for tz in ["Europe/Berlin", "Europe/Helsinki"] {
        for (load, abzug) in [(HouseLoad::Measured, false), (HouseLoad::WithoutPlanned, true)] {
            let zeilen = gerundet(neu(&db, load, tz, now).await);
            assert_eq!(zeilen.len(), 168);
            assert_eq!(zeilen, gerundet(bisher(&db, abzug, tz, now).await), "{load:?} {tz}");
        }
    }
    assert_ne!(neu(&db, HouseLoad::Measured, "Europe/Berlin", now).await, neu(&db, HouseLoad::WithoutPlanned, "Europe/Berlin", now).await);
}

/// Auch die Nacht-Abfrage: dieselben Zeilen für Last und Netzbezug.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nacht_ohne_auto_planung_dieselben_zeilen() {
    let Some(db) = Db::neu("sql_nacht").await else { return };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    db.fuellen("load_power_w", "local_live", now - 20 * TAG, now - VIERTEL, |t| Some(unruhig(t))).await;
    db.fuellen("grid_import_w", "local_live", now - 20 * TAG, now - VIERTEL, |t| Some(unruhig(t + TAG))).await;
    let alt = build_night_query(Some(&json!(22)), Some(&json!(6)));
    assert_eq!(alt.matches(NIGHT_SOURCE).count(), 1);
    // Reihenfolge der Summanden ist in der alten Abfrage offen: auf 1 µW gerundet, nach Reihe geordnet.
    let zeilen = |sql: String| {
        let db = &db;
        async move {
            let sql = format!(
                "SELECT night_date::text AS d, h, series_key, ROUND(avg_w::numeric, 6)::text AS w, n FROM ({sql}) q ORDER BY 1, 2, 3"
            );
            db.sql(&sql, &[json!("10"), json!(22)]).await
        }
    };
    let soll = zeilen(alt.clone()).await;
    assert!(soll.len() > 150, "{}", soll.len());
    assert_eq!(zeilen(alt.replace(NIGHT_SOURCE, &night_source(HouseLoad::Measured))).await, soll);
}

/// Nachgestellte Reihen des Vergleichsskripts: gleiche Grenze, gleich viele weggelassene Viertelstunden, Profil auf 0,01 W.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wie_das_vergleichsskript() {
    let faelle: Vec<Value> = serde_json::from_str(include_str!("daten/hauslast.json")).unwrap();
    assert_eq!(faelle.len(), 10);
    let mut verglichen = 0;
    for (i, f) in faelle.iter().enumerate() {
        let zeit = |k: &str| ms(f[k].as_str().unwrap());
        let (name, now, beginn, tz) = (&f["name"], zeit("jetzt"), zeit("beginn"), f["zone"].as_str().unwrap());
        let Some(db) = Db::roh(&format!("sql_skript_{i}")).await else { return };
        db.getrennt_seit(zeit("trennung")).await;
        let last: Vec<f64> = f["last_w"].as_array().unwrap().iter().map(|w| w.as_f64().unwrap()).collect();
        let mut haus = last.clone();
        for g in f["geplant_w"].as_array().unwrap() {
            haus[g[0].as_u64().unwrap() as usize] -= g[1].as_f64().unwrap();
        }
        let wert = |reihe: &[f64], t: i64| reihe.get(((t - beginn) / VIERTEL) as usize).copied();
        db.fuellen("load_power_w", "local_live", beginn, now, |t| wert(&last, t)).await;
        db.fuellen("load_power_w_ex_managed", "local_live", beginn, now, |t| wert(&haus, t)).await;
        let judged = judged_sql("$1::timestamptz", "$1::timestamptz - INTERVAL '28 days'");
        let sql = format!(
            "SELECT EXTRACT(EPOCH FROM MIN(boundary))::float8 AS g, COUNT(*) FILTER (WHERE dropped AND slot_start_utc >= $1::timestamptz - \
             INTERVAL '28 days')::int AS weg FROM ({judged}) j"
        );
        let r = db.sql(&sql, &[json!(iso(now))]).await;
        assert_eq!(iso((r[0]["g"].as_f64().unwrap() * 1000.0) as i64), iso(zeit("grenze")), "{name}: Grenze");
        assert_eq!(r[0]["weg"], f["weggelassen"], "{name}: weggelassen");
        let zeilen = neu(&db, HouseLoad::WithoutPlannedAndOldCharging, tz, now).await;
        let profil = f["profil"].as_array().unwrap();
        assert_eq!(zeilen.len(), profil.len(), "{name}");
        for (z, p) in zeilen.iter().zip(profil) {
            let n = |k: &str| dvhub_forecast::js::number(z.get(k));
            assert_eq!(
                (n("day_of_week"), n("hour_of_day"), n("sample_count")),
                (p[0].as_f64().unwrap(), p[1].as_f64().unwrap(), p[3].as_f64().unwrap()),
                "{name}"
            );
            assert!((n("avg_power_w") - p[2].as_f64().unwrap()).abs() <= 0.01, "{name} {p}: {}", n("avg_power_w"));
            verglichen += 1;
        }
        // Täglich zur selben Zeit geladen: leere Stunden wie im Skript aus den Nachbarstunden.
        if let Some(woche) = f["woche"].as_array() {
            assert!(zeilen.len() < 168, "{name}: keine leere Stunde");
            let profil = LoadProfile::from_rows(&zeilen.into_iter().map(Value::Object).collect::<Vec<_>>());
            for s in format_load_slots(&profil, Some(&json!(800)), now, Some(&json!(168)), tz) {
                let t = ms(s["ts_utc"].as_str().unwrap());
                let soll = woche[(dow(t, tz) * 24 + stunde(t, tz)) as usize].as_f64().unwrap();
                assert!((s["power_w"].as_f64().unwrap() - soll).abs() <= 0.02, "{name} {s}: {soll}");
            }
        }
    }
    eprintln!("{} Reihen, {verglichen} Profilwerte gegen das Skript geprüft", faelle.len());
    assert_eq!(verglichen, 9 * 168 + 147);
}

/// Nur von Hand: Vergleich heute gegen neu auf einer eigenen Datenbank. `DVHUB_LAST_ECHT` = Zugang, Reihen wie im Betrieb
/// (`load_power_w` und `load_power_w_ex_managed` als `local_live`, letztere über die ganze Zeit = Ziel „Haus ohne Auto“).
/// `DVHUB_LAST_ECHT_STARTS` = gedachte Update-Zeitpunkte (Komma). Schreibt nichts: Der Zeitpunkt steht in einer temporären Tabelle.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "nur von Hand: braucht eine eigene Datenbank (DVHUB_LAST_ECHT, DVHUB_LAST_ECHT_STARTS)"]
async fn eigene_datenbank_heute_gegen_neu() {
    let (Ok(spec), Ok(starts)) = (std::env::var("DVHUB_LAST_ECHT"), std::env::var("DVHUB_LAST_ECHT_STARTS")) else {
        panic!("DVHUB_LAST_ECHT oder DVHUB_LAST_ECHT_STARTS fehlt: nichts geprüft");
    };
    let db = Db::vorhanden(&spec).await;
    db.sql("CREATE TEMP TABLE load_separation_since (since TIMESTAMPTZ NOT NULL)", &[]).await;
    db.sql("INSERT INTO load_separation_since VALUES (NOW())", &[]).await;
    let tz = "Europe/Berlin";
    for (fall, gemessen) in [("Auto gemessen", true), ("Auto nie gemessen", false)] {
        // Fehlersumme, Richtung, Tagesfehler (kWh), Werte, Tage: heute und neu.
        let mut summen = [[0.0_f64; 5]; 2];
        for start in starts.split(',').map(ms) {
            let ab = if gemessen { iso(start) } else { "2100-01-01T00:00:00Z".into() };
            db.sql("UPDATE load_separation_since SET since = $1::timestamptz", &[json!(ab)]).await;
            for tage in [1, 4, 8, 12, 16, 20, 24, 27] {
                // 0 Uhr Ortszeit.
                let mittag = start + tage * TAG;
                let now = mittag - dvhub_types::zones::local_minute_of_day(mittag, tz) * 60_000;
                let ziel: std::collections::HashMap<i64, f64> = db
                    .sql(
                        "SELECT EXTRACT(EPOCH FROM slot_start_utc)::float8 AS t, value_num * 4000 AS w FROM energy_slots_15m WHERE series_key = \
                         'load_power_w_ex_managed' AND slot_start_utc >= $1::timestamptz AND slot_start_utc < $1::timestamptz + INTERVAL '120 hours'",
                        &[json!(iso(now))],
                    )
                    .await
                    .iter()
                    .map(|r| ((r["t"].as_f64().unwrap() * 1000.0) as i64, r["w"].as_f64().unwrap()))
                    .collect();
                for (summe, zeilen) in summen
                    .iter_mut()
                    .zip([bisher(&db, true, tz, now).await, neu(&db, HouseLoad::WithoutPlannedAndOldCharging, tz, now).await])
                {
                    let profil = LoadProfile::from_rows(&zeilen.into_iter().map(Value::Object).collect::<Vec<_>>());
                    let slots = format_load_slots(&profil, Some(&json!(800)), now, Some(&json!(120)), tz);
                    for tag in slots.chunks(24) {
                        let mut energie = 0.0;
                        for s in tag {
                            let (t, p) = (ms(s["ts_utc"].as_str().unwrap()), s["power_w"].as_f64().unwrap());
                            for d in (0..4).filter_map(|q| ziel.get(&(t + q * VIERTEL))).map(|w| p - w) {
                                energie += d / 4000.0;
                                *summe = [summe[0] + d.abs(), summe[1] + d, summe[2], summe[3] + 1.0, summe[4]];
                            }
                        }
                        summe[2] += energie.abs();
                        summe[4] += 1.0;
                    }
                }
            }
        }
        for (wie, s) in ["heute", "neu"].iter().zip(summen) {
            eprintln!(
                "{fall}, {wie}: Fehler {:.0} W, Richtung {:+.0} W, Tag {:.1} kWh ({} Werte)",
                s[0] / s[3],
                s[1] / s[3],
                s[2] / s[4],
                s[3]
            );
        }
        assert!(summen[1][0] < summen[0][0], "{fall}");
    }
}
