//! Was eine Antwort der Historie die Datenbank kostet (`DVHUB_P12_WEGWERF`). Auf kleinen Geräten entscheidet das über die
//! Wartezeit: Randwerte öffnen nur Tagesblöcke am Rand, Prüfwerte lesen jede Seite und jede Monatsgrenze einmal. Die Werte
//! bleiben gleich.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use dvhub_history::pg::{DbResult, Pool, PortDb, Rows, Sql, parse_iso_ms};
use dvhub_history::store::{HistoryStore, PgHistoryStore, timed_query};
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::telemetry_store_pg::{ensure_pg_schema, run_pending_migrations};
use dvhub_store::telemetry_tiers::ensure_tier_storage;
use dvhub_types::jsdate::iso;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex};

const JETZT: &str = "2026-06-15T10:00:00Z";
const VIERTEL: i64 = 900_000;
const TAG: i64 = 96 * VIERTEL;

fn ms(ts: &str) -> i64 {
    parse_iso_ms(ts).unwrap()
}

/// Leere Datenbank mit allen Tabellen.
async fn datenbank(name: &str) -> Arc<PgDb> {
    let spec =
        std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt – scripts/in-builder.sh startet die Wegwerf-Datenbank selbst");
    let mut o = Map::new();
    for part in spec.split_whitespace() {
        if let Some((k, v)) = part.split_once('=') {
            let k = if k == "db" { "name" } else { k };
            o.insert(k.into(), if k == "port" { json!(v.parse::<u64>().unwrap()) } else { json!(v) });
        }
    }
    assert!(o.get("host").and_then(Value::as_str).is_some_and(|h| h.contains("wegwerf")), "nur gegen den Wegwerf-Server");
    let admin = PgDb::new(DbConfig::from_json(&Value::Object(o.clone())), 1).unwrap();
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {name}")).await.unwrap();
    admin.close();
    o.insert("name".into(), json!(name));
    let db = PgDb::new(DbConfig::from_json(&Value::Object(o)), 3).unwrap();
    ensure_pg_schema(db.as_ref()).await.unwrap();
    run_pending_migrations(db.as_ref(), true).await.unwrap();
    ensure_tier_storage(db.as_ref()).await.unwrap();
    db
}

/// Ein knappes Jahr Ladestand: Einzelwerte nur der letzten zwei Wochen, davor Minutenwerte mit einer langen Lücke, davor nur
/// Viertelstundenwerte. „kurz“ hat dazu einen leeren ersten Einzelwert, „nie“ hat keine Werte.
async fn mit_ladestand(name: &str) -> Arc<PgDb> {
    let db = datenbank(name).await;
    let stufe = |tabelle: &str, serie: &str, von: &str, bis: &str, schritt: &str| {
        format!(
            "INSERT INTO {tabelle} (series_key, scope, source, bucket_ts, n, n_num, res_min, value_first, value_last)
             SELECT '{serie}', 'live', 'local_poll', t, 1, 1, 60, extract(epoch from t) / 60, extract(epoch from t) / 60 + 0.5
             FROM generate_series('{von}'::timestamptz, '{bis}'::timestamptz, '{schritt}') t;"
        )
    };
    let roh = |serie: &str, wert: &str, von: &str, schritt: &str| {
        format!(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
             SELECT '{serie}', 'live', 'local_poll', 'raw', t, 60, {wert}
             FROM generate_series('{von}'::timestamptz, '{JETZT}'::timestamptz - interval '20 seconds', '{schritt}') t;"
        )
    };
    let (minuten, viertel, soc) = ("timeseries_samples_1m", "timeseries_samples_15m", "battery_soc_pct");
    let sql = [
        stufe(viertel, soc, "2025-09-01T00:00:00Z", "2025-12-31T23:45:00Z", "15 minutes"),
        stufe(minuten, soc, "2026-01-01T03:07:00Z", "2026-02-10T11:20:00Z", "11 minutes"),
        stufe(viertel, soc, "2026-02-20T00:00:00Z", "2026-02-20T06:00:00Z", "15 minutes"),
        stufe(minuten, soc, "2026-02-20T00:05:00Z", "2026-02-20T00:05:00Z", "1 day"),
        stufe(minuten, soc, "2026-03-20T16:42:00Z", "2026-06-10T00:00:00Z", "11 minutes"),
        roh(soc, "extract(epoch from t) / 60 + 0.25", "2026-06-01T00:00:20Z", "7 minutes"),
        roh("kurz", "NULLIF(extract(epoch from t), 1780444800) / 60", "2026-06-03T00:00:00Z", "7 minutes"),
        roh("andere", "1", "2025-09-01T00:00:00Z", "1 day"),
        stufe(minuten, "kurz", "2026-06-03T00:00:00Z", "2026-06-10T00:00:00Z", "7 minutes"),
    ];
    db.batch(&sql.concat()).await.unwrap();
    db
}

/// Was eine Abfrage kostet.
#[derive(Clone, Copy, Debug, Default)]
struct Kosten {
    /// Geöffnete Datenblöcke; Planen sperrt jeden bis zum Ende der Transaktion.
    bloecke: i64,
    /// In `energy_slots_15m` gelesene Seiten.
    seiten: i64,
    /// Stellen im Plan, die Text für jede Zeile neu in Zeiten umwandeln.
    umwandeln: usize,
}
type Kostenliste = Arc<Mutex<Vec<Kosten>>>;

/// Datenbank, die zu jeder Abfrage die Kosten festhält.
struct Messend {
    db: PortDb,
    kosten: Kostenliste,
}

struct Verbindung<'a> {
    innen: Box<dyn Sql + 'a>,
    kosten: Kostenliste,
}

impl Verbindung<'_> {
    async fn stand(&self) -> DbResult<(i64, i64)> {
        let sql = "SELECT pg_stat_get_xact_blocks_fetched('energy_slots_15m'::regclass)::int AS seiten,
                     (SELECT count(DISTINCT c.oid)::int FROM pg_locks l JOIN pg_class c ON c.oid = l.relation
                      WHERE l.pid = pg_backend_pid() AND c.relkind = 'r' AND c.relname LIKE '\\_hyper%') AS bloecke";
        let r = self.innen.query(sql, &[]).await?;
        Ok((r.rows[0]["bloecke"].as_i64().unwrap(), r.rows[0]["seiten"].as_i64().unwrap()))
    }
}

#[async_trait]
impl Sql for Verbindung<'_> {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        let plan = self.innen.query(&format!("EXPLAIN (VERBOSE, COSTS OFF) {sql}"), params).await?.rows;
        let je_zeile = |z: &str| z.contains("width_bucket(") && z.contains("::text[]");
        let umwandeln = plan.iter().filter(|z| z["QUERY PLAN"].as_str().is_some_and(je_zeile)).count();
        let vorher = self.stand().await?;
        let r = self.innen.query(sql, params).await?;
        let nachher = self.stand().await?;
        self.kosten.lock().unwrap().push(Kosten { bloecke: nachher.0, seiten: nachher.1 - vorher.1, umwandeln });
        Ok(r)
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.innen.batch(sql).await
    }
}

#[async_trait]
impl Sql for Messend {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        self.db.query(sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.db.batch(sql).await
    }
}

#[async_trait]
impl Pool for Messend {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(Verbindung { innen: self.db.connect_sql().await?, kosten: self.kosten.clone() }))
    }
}

/// Datenzugriff der Historie über die messende Datenbank.
fn speicher(db: &Arc<PgDb>) -> (Arc<PgHistoryStore>, Kostenliste) {
    let kosten = Kostenliste::default();
    let messend = Messend { db: PortDb(db.clone() as dvhub_core::Db), kosten: kosten.clone() };
    let preise = Arc::new(|| Arc::new(dvhub_core::ports::NoPriceStore) as Arc<dyn dvhub_core::ports::PriceStore>);
    (PgHistoryStore::new(Arc::new(messend), preise, Arc::new(|| ms(JETZT))), kosten)
}

/// Teuerste Abfrage, je Größe einzeln.
fn hoechstens(kosten: &Kostenliste) -> Kosten {
    kosten.lock().unwrap().iter().fold(Kosten::default(), |a, b| Kosten {
        bloecke: a.bloecke.max(b.bloecke),
        seiten: a.seiten.max(b.seiten),
        umwandeln: a.umwandeln.max(b.umwandeln),
    })
}

/// Die Randwerte so, wie sie über den ganzen Zeitraum am Stück gesucht werden.
async fn ueber_alles(db: &PortDb, serie: &str, start: i64, ende: i64) -> (Option<f64>, Option<f64>) {
    let mut werte = [None, None];
    for (i, (spalte, richtung)) in [("value_first", "ASC"), ("value_last", "DESC")].into_iter().enumerate() {
        let zeile = |rows: Vec<Map<String, Value>>, zeit: &str| {
            rows.first().map(|r| (r["v"].as_f64(), parse_iso_ms(r[zeit].as_str().unwrap()).unwrap()))
        };
        let roh = format!(
            "SELECT value_num AS v, ts_utc AS t FROM timeseries_samples WHERE series_key = $1 AND ts_utc >= $2 AND ts_utc < $3
             ORDER BY ts_utc {richtung} LIMIT 1"
        );
        let p = |a: i64, b: i64| [json!(serie), json!(iso(a)), json!(iso(b))];
        let einzeln = zeile(timed_query(db, &roh, &p(start, ende)).await.unwrap(), "t");
        werte[i] = einzeln.and_then(|(v, _)| v);
        let (von, bis, luecke) = match einzeln {
            None => (start, ende, i64::MAX),
            Some((_, t)) if i == 0 => (start, t, t - start),
            Some((_, t)) => (t + 1, ende, ende - t),
        };
        if luecke >= 60_000 {
            let teil = |tabelle: &str, laenge: u32| {
                format!(
                    "(SELECT {spalte} AS v, bucket_ts AS b FROM {tabelle} WHERE series_key = $1 AND bucket_ts >= $2 AND bucket_ts < $3
                      AND bucket_ts + interval '{laenge} seconds' <= $3 AND {spalte} IS NOT NULL ORDER BY bucket_ts {richtung} LIMIT 1)"
                )
            };
            let stufen = format!(
                "SELECT v, b FROM ({} UNION ALL {}) x ORDER BY b {richtung} LIMIT 1",
                teil("timeseries_samples_1m", 60),
                teil("timeseries_samples_15m", 900)
            );
            if let Some((v, _)) = zeile(timed_query(db, &stufen, &p(von, bis)).await.unwrap(), "b") {
                werte[i] = v;
            }
        }
    }
    (werte[0], werte[1])
}

/// Auf einem eHive kostete die Suche nach dem ersten und letzten Ladestand eines Jahres 9,7 s, fast alles davon für das Planen
/// von über 350 Tagesblöcken. Gesucht ist je eine Zeile am Rand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jahr_oeffnet_nur_bloecke_am_rand() {
    let db = mit_ladestand("p12_lesen_rand").await;
    let (store, kosten) = speicher(&db);
    let (a, b) = store.get_series_boundary_values("battery_soc_pct", "2025-12-31T23:00:00Z", "2026-12-31T23:00:00Z").await.unwrap();
    assert_eq!(a, Some(ms("2025-12-31T23:00:00Z") as f64 / 60_000.0));
    assert!(b.is_some_and(|b| ms(JETZT) as f64 / 60_000.0 - b < 8.0), "letzter Einzelwert: {b:?}");
    let bloecke = hoechstens(&kosten).bloecke;
    assert!(bloecke <= 4, "geöffnete Datenblöcke einer Abfrage: {bloecke}");
}

/// Prüfwert eines Monats: Auf der Anlage lagen die 30 Reihen eines Tages nacheinander in der Tabelle. Über den Index nach der Zeit
/// fasste die Datenbank dieselben Seiten zigfach an; zwölf Monate kosteten auf einem eHive 32 statt 16 s. Die Monatsgrenzen
/// kommen als Text; für jede Zeile neu umgewandelt, kostete ein Monat mit 13 Grenzen dort 4,8 statt 0,6 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pruefwert_liest_seiten_und_grenzen_einmal() {
    let db = datenbank("p12_lesen_pruefwert").await;
    let reihen = dvhub_store::telemetry_store_pg::materialized_energy_series();
    let liste = reihen.iter().map(|s| format!("'{s}'")).collect::<Vec<_>>().join(",");
    db.batch(&format!(
        "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
         SELECT '2026-03-01T00:00:00Z'::timestamptz + tag * interval '1 day' + viertel * interval '15 minutes', reihe, 'local_live', 'raw_derived', viertel
         FROM generate_series(0, 91) tag, unnest(ARRAY[{liste}]) WITH ORDINALITY r(reihe, nr), generate_series(0, 95) viertel
         ORDER BY tag, nr, viertel"
    ))
    .await
    .unwrap();
    db.batch("VACUUM ANALYZE energy_slots_15m").await.unwrap();
    let seiten =
        db.query("SELECT (pg_relation_size('energy_slots_15m') / 8192)::int AS n", &[]).await.unwrap().rows[0]["n"].as_i64().unwrap();
    let (store, kosten) = speicher(&db);
    let fp = store.history_section_fingerprints(&["2026-03-31T22:00:00Z".into(), "2026-04-30T22:00:00Z".into()]).await.unwrap();
    assert_eq!(fp[0].slot_rows, (30 * 96 * reihen.len()) as f64);
    let k = hoechstens(&kosten);
    assert_eq!(k.umwandeln, 0, "Monatsgrenzen je Zeile umgewandelt");
    assert!(k.seiten < seiten / 2, "gelesene Seiten für einen von drei Monaten: {}, Tabelle: {seiten}", k.seiten);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn randwerte_wie_ueber_den_ganzen_zeitraum() {
    let db = mit_ladestand("p12_lesen_gleich").await;
    let (store, _) = speicher(&db);
    let direkt = PortDb(db.clone() as dvhub_core::Db);
    let mut bereiche: Vec<(i64, i64)> = [
        ("2025-12-31T23:00:00Z", "2026-12-31T23:00:00Z"), // laufendes Jahr
        ("2026-05-31T22:00:00Z", "2026-06-30T22:00:00Z"), // laufender Monat
        ("2026-06-14T22:00:00Z", "2026-06-15T22:00:00Z"), // heute
        ("2026-02-09T23:00:00Z", "2026-03-31T22:00:00Z"), // beginnt vor, endet nach der Lücke
        ("2026-02-12T23:00:00Z", "2026-02-28T23:00:00Z"), // nur eine Insel in der Lücke
        ("2026-02-19T00:07:00Z", "2026-02-25T00:00:00Z"), // ein Tag nach Beginn läuft gerade eine Viertelstunde
        ("2026-02-21T23:00:00Z", "2026-03-15T23:00:00Z"), // ganz in der Lücke
        ("2026-07-01T22:00:00Z", "2026-07-31T22:00:00Z"), // Zukunft
        ("2025-01-01T00:00:00Z", "2025-08-31T00:00:00Z"), // vor allen Werten
        ("2026-06-01T00:00:00Z", "2026-06-01T00:00:00Z"), // leer
    ]
    .iter()
    .map(|(a, b)| (ms(a), ms(b)))
    .collect();
    // Dazu feste „zufällige“ Zeiträume: Minuten bis über ein Jahr, jeder vierte nicht auf der Viertelstunde.
    let mut z: u64 = 20_261_223;
    let mut naechste = |n: i64| {
        z = z.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (z >> 33) as i64 % n
    };
    for i in 0..80 {
        let krumm = if i % 4 == 0 { naechste(VIERTEL) } else { 0 };
        let start = ms("2025-08-20T00:00:00Z") + naechste(310 * 96) * VIERTEL + krumm;
        let laenge = [2 * VIERTEL, TAG, 3 * TAG, 40 * TAG, 400 * TAG][i % 5];
        bereiche.push((start, start + 1 + naechste(laenge)));
    }
    let mut mit_wert = 0;
    for (start, ende) in bereiche {
        for serie in ["battery_soc_pct", "kurz", "nie"] {
            let erwartet = ueber_alles(&direkt, serie, start, ende).await;
            let ist = store.get_series_boundary_values(serie, &iso(start), &iso(ende)).await.unwrap();
            assert_eq!(ist, erwartet, "{serie} {} bis {}", iso(start), iso(ende));
            mit_wert += usize::from(erwartet.0.is_some() && erwartet.1.is_some());
        }
    }
    assert!(mit_wert > 60, "Vergleich braucht genug Zeiträume mit Werten: {mit_wert}");
}
