//! Protokoll-Aufbewahrung bei vorgehender Uhr (Gegenprüfung Runde 2, R2-3-3; A-P11-35): Nach Alter verdichtet und gelöscht
//! wird nur, wenn es zu „jetzt“ auch Lebenszeichen von vor gut einer Woche gibt. Ganze Läufe gegen eine nachgestellte
//! Datenbank, die alle Anweisungen mitschreibt.

#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_store::log_retention::LogRetention;
use dvhub_store::sql::{DbResult, Pool, Rows, Sql, iso, parse_iso_ms};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const DAY: i64 = 86_400_000;

fn heute() -> i64 {
    parse_iso_ms("2026-12-23T12:00:00Z").unwrap()
}

/// Anlage mit Protokoll-Einträgen (Schaltbefehle, Routine, Fehler) und Messwerten in je einem Zeitraum.
struct Db {
    log: Mutex<Vec<String>>,
    /// Protokoll-Einträge von … bis (ms).
    protokoll: (i64, i64),
    /// 15-Minuten-Werte von … bis (ms); `None` = keine.
    messwerte: Option<(i64, i64)>,
    /// Ältester noch nicht verdichteter Tag (ms) für Schaltbefehle, Fehler und Routine.
    aeltester: Mutex<[i64; 3]>,
}

impl Db {
    fn neu(protokoll: (i64, i64), messwerte: Option<(i64, i64)>) -> Arc<Self> {
        let tag = protokoll.0 - protokoll.0.rem_euclid(DAY);
        Arc::new(Self { log: Mutex::default(), protokoll, messwerte, aeltester: Mutex::new([tag; 3]) })
    }
    fn deletes(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().filter(|s| s.contains("DELETE")).cloned().collect()
    }
}

/// Welche der drei Arten meint die Anweisung? Routine schließt Fehler ausdrücklich aus (`AND NOT (…)`).
fn art(sql: &str) -> usize {
    if sql.contains("control_events") {
        0
    } else if sql.contains("AND NOT (") {
        2
    } else {
        1
    }
}

#[async_trait]
impl Sql for Db {
    async fn query(&self, sql: &str, p: &[Value]) -> DbResult<Rows> {
        self.log.lock().unwrap().push(sql.to_string());
        let ms = |i: usize| p[i].as_str().and_then(parse_iso_ms).unwrap();
        let one = |v: Value| Rows { rows: vec![v.as_object().unwrap().clone()], row_count: 1 };
        // Beleg für die Uhr: Lebenszeichen im gefragten Fenster, oder davor gar keins (die Box ist jünger)?
        if sql.contains("AS ok") {
            let trifft = |(von, bis): (i64, i64)| ms(0) <= bis && ms(1) > von;
            let davor = |(von, _): (i64, i64)| von < ms(0);
            let im_fenster = trifft(self.protokoll) || self.messwerte.is_some_and(trifft);
            let junge_box = sql.contains("ts_utc < $1") && !davor(self.protokoll) && !self.messwerte.is_some_and(davor);
            return Ok(one(json!({"ok": im_fenster || junge_box})));
        }
        // Kalendertag eines Zeitpunkts; die Zeitzone spielt für diese Tests keine Rolle.
        if sql.starts_with("SELECT (($1::timestamptz) AT TIME ZONE $2)::date::text AS day") {
            return Ok(one(json!({"day": p[0].as_str().unwrap()[..10]})));
        }
        // Ältester Tag mit Einträgen vor der Grenze.
        if sql.starts_with("SELECT (min(ts_utc) AT TIME ZONE $1)::date::text AS day") {
            let tag = self.aeltester.lock().unwrap()[art(sql)];
            let da = tag < ms(1) && tag <= self.protokoll.1;
            return Ok(one(json!({"day": da.then(|| iso(tag)[..10].to_string())})));
        }
        // Ein Tag wird gelöscht: Der nächste ist jetzt der älteste.
        if sql.starts_with("DELETE FROM") && sql.contains("$1::date + 1") {
            let tag = parse_iso_ms(&format!("{}T00:00:00Z", p[0].as_str().unwrap())).unwrap();
            self.aeltester.lock().unwrap()[art(sql)] = tag + DAY;
            return Ok(Rows { rows: Vec::new(), row_count: 24 });
        }
        Ok(Rows { rows: Vec::new(), row_count: 0 })
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.query(sql, &[]).await.map(|_| ())
    }
}
struct Conn<'a>(&'a Db);
#[async_trait]
impl Sql for Conn<'_> {
    async fn query(&self, sql: &str, p: &[Value]) -> DbResult<Rows> {
        self.0.query(sql, p).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch(sql).await
    }
}
#[async_trait]
impl Pool for Db {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(Conn(self)))
    }
}

/// Ein Lauf der Aufbewahrung zur Uhrzeit `jetzt`: Ergebnis und gemeldete Ereignisse. Das Portal hat alle Fehler bestätigt.
async fn lauf(db: &Arc<Db>, jetzt: i64) -> (Value, Vec<String>) {
    let ereignisse = Arc::new(Mutex::new(Vec::<String>::new()));
    let (e2, pool): (_, Arc<dyn Pool>) = (ereignisse.clone(), db.clone());
    let lr = LogRetention::new(
        Arc::new(move || Some(pool.clone())),
        Arc::new(|| json!({"timeZone": "Europe/Berlin"})),
        Arc::new(move |e: &str, _d: Value| e2.lock().unwrap().push(e.into())),
        Arc::new(|| Some(1e9)),
        Arc::new(move || jetzt),
        Arc::new(|| None),
    );
    let out = lr.run_once().await;
    let gemeldet = ereignisse.lock().unwrap().clone();
    (out, gemeldet)
}

/// R2-3-3: Die Uhr springt gut zwei Jahre vor. Ohne Prüfung sähe das ganze Protokoll uralt aus und würde verdichtet,
/// die Einzelzeilen gelöscht, gleich wie viel Platz frei ist.
#[tokio::test]
async fn uhr_zwei_jahre_vor_loescht_nichts_aus_dem_protokoll() {
    let db = Db::neu((heute() - 30 * DAY, heute()), Some((heute() - 400 * DAY, heute())));
    let (out, gemeldet) = lauf(&db, heute() + 731 * DAY).await;
    assert_eq!(db.deletes(), Vec::<String>::new(), "{out}");
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(gemeldet, ["log_retention_deferred_clock"]);
}

/// Mit richtiger Uhr bleibt alles beim Alten: Schaltbefehle und Routine nach 14 Tagen, Fehler nach 60.
#[tokio::test]
async fn richtige_uhr_raeumt_weiter_auf() {
    let db = Db::neu((heute() - 30 * DAY, heute()), Some((heute() - 400 * DAY, heute())));
    let (out, gemeldet) = lauf(&db, heute()).await;
    // 23.11. bis 08.12. sind 16 Tage; die Fehler sind jünger als 60 Tage.
    assert_eq!((&out["controlDays"], &out["auditDays"], &out["errorDays"]), (&json!(16), &json!(16), &json!(0)), "{out}");
    assert!(!db.deletes().is_empty());
    assert_eq!(gemeldet, ["log_retention"]);
}

/// Das Gerät ist seit Wochen nicht erreichbar: keine Messwerte, aber das Protokoll füllt sich. Die Einträge selbst belegen
/// die Uhr, sonst wüchse das Protokoll ohne Ende. Umgekehrt genügen Messwerte, wenn eine ruhige Anlage tagelang nichts
/// ins Protokoll schreibt.
#[tokio::test]
async fn messwerte_oder_protokoll_belegen_die_uhr() {
    let db = Db::neu((heute() - 30 * DAY, heute()), None);
    let (out, _) = lauf(&db, heute()).await;
    assert_eq!(out["controlDays"], 16, "ohne Messwerte: {out}");
    let db = Db::neu((heute() - 30 * DAY, heute() - 20 * DAY), Some((heute() - 400 * DAY, heute())));
    let (out, _) = lauf(&db, heute()).await;
    assert_eq!(out["controlDays"], 11, "ohne Protokoll-Einträge im Fenster: {out}");
}

/// Grenze (A-P11-35): Nach einer Pause ohne jedes Lebenszeichen setzt das Aufräumen aus, bis es wieder Einträge oder
/// Messwerte von vor gut einer Woche gibt. Hier war die Box zehn Tage aus.
#[tokio::test]
async fn nach_langer_pause_setzt_das_aufraeumen_aus() {
    let bis = heute() - 10 * DAY;
    let db = Db::neu((heute() - 40 * DAY, bis), Some((heute() - 400 * DAY, bis)));
    let (out, _) = lauf(&db, heute()).await;
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(db.deletes(), Vec::<String>::new());
}

/// R3-2-7: Eine neue Box hat aus der Woche davor noch nichts. Ihre Uhr geht trotzdem richtig: keine Meldung „Uhr passt nicht“ bei
/// jedem Lauf, und vom Portal bestätigte Fehler werden wie sonst nach einem Tag verdichtet. Springt die Uhr auf so einer Box
/// vor, sehen ihre Einträge alt aus, und der Lauf setzt aus.
#[tokio::test]
async fn neue_box_raeumt_auf_ohne_die_uhr_zu_melden() {
    let seit = heute() - 3 * DAY;
    let db = Db::neu((seit, heute()), Some((seit, heute())));
    let (out, gemeldet) = lauf(&db, heute()).await;
    assert_eq!(gemeldet, Vec::<String>::new(), "{out}");
    assert_eq!((&out["skipped"], &out["done"]), (&Value::Null, &json!(true)), "{out}");
    assert!(db.deletes().iter().any(|s| s.contains("audit_log") && s.contains("id <= $2")), "bestätigte Fehler: {:?}", db.deletes());
    assert_eq!((&out["controlDays"], &out["auditDays"], &out["errorDays"]), (&json!(0), &json!(0), &json!(0)), "{out}");

    let db = Db::neu((seit, heute()), Some((seit, heute())));
    let (out, gemeldet) = lauf(&db, heute() + 731 * DAY).await;
    assert_eq!(out, json!({"skipped": "clock"}));
    assert_eq!(gemeldet, ["log_retention_deferred_clock"]);
    assert_eq!(db.deletes(), Vec::<String>::new());
}
