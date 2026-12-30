//! Speicherwächter: gelöscht wird nur bei gemessenem Platzmangel, nie wegen einer Hochrechnung (Vorfall 23.12.2026,
//! A-P11-34). Ganze Läufe der Platz-Wache gegen eine nachgestellte Datenbank, die alle Anweisungen mitschreibt.

#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_store::sql::{DbResult, Pool, Row, Rows, Sql, iso, parse_iso_ms};
use dvhub_store::storage_guard::{COMPRESSION_WARNING_ID, GuardHooks, StorageGuard};
use dvhub_store::storage_mounts::{Fs, StatfsRaw};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

const DAY: i64 = 86_400_000;
/// Messpunkte der betroffenen Anlage: Umzug am 18.12. auf eine Box, deren Karte schon anders belegt war.
const VORFALL: [(&str, i64); 12] = [
    ("2026-12-12", 21058),
    ("2026-12-13", 21081),
    ("2026-12-14", 21137),
    ("2026-12-15", 21462),
    ("2026-12-16", 21547),
    ("2026-12-17", 21846),
    ("2026-12-18", 21941),
    ("2026-12-19", 35194),
    ("2026-12-20", 34842),
    ("2026-12-21", 34982),
    ("2026-12-22", 35054),
    ("2026-12-23", 35089),
];

/// TimescaleDB mit Kompression, Rohwerte seit 400 Tagen, größter unkomprimierter Block `big_mb`. Schreibt alles mit.
struct Db {
    log: Mutex<Vec<String>>,
    big_mb: f64,
    aeltester: Mutex<Option<String>>,
    /// Wie weit die Uhr der Box vorgeht (ms). Die echte Datenbank läuft auf derselben Box mit derselben Uhr.
    vor: AtomicI64,
    /// Seit wann die Box läuft (ms): Beginn der 15-Minuten-Werte und des Protokolls.
    seit: AtomicI64,
    /// Kompressionsjob scheitert seit Tagen, mit (TimescaleDB, server_version_num).
    job_kaputt: Mutex<Option<(&'static str, i64)>>,
    /// Der Neuanstoß trifft gerade keinen Job (zum Beispiel, weil er läuft).
    kein_treffer: AtomicBool,
    /// Unkomprimierte Blöcke jenseits der Kompressionsfrist.
    offene: AtomicI64,
}

impl Db {
    fn deletes(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().filter(|s| s.contains("DELETE") || s.contains("drop_chunks")).cloned().collect()
    }
}

fn antwort(sql: &str, big_mb: f64) -> Rows {
    let one = |v: Value| -> Vec<Row> { vec![v.as_object().unwrap().clone()] };
    let rows = if sql.contains("pg_extension") {
        one(json!({"x": 1}))
    } else if sql.contains("timescaledb.license") {
        one(json!({"lic": "timescale"}))
    } else if sql.contains("compression_enabled") {
        one(json!({"on": true, "policies": 1, "failing": false}))
    } else if sql.contains("NOT c.is_compressed") {
        one(json!({"b": big_mb * 1_048_576.0}))
    } else if sql.contains("telemetry_tier_state") {
        one(json!({"done_until": "2026-12-22T00:00:00.000Z", "started_from": "2025-11-18T00:00:00.000Z", "dirty_n": 0}))
    } else if sql.ends_with("86400 AS d") {
        one(json!({"d": 400.0}))
    } else if sql.contains("min(ts_utc) AS t") {
        one(json!({"t": "2025-11-18T00:00:00.000Z"}))
    } else {
        Vec::new()
    };
    let row_count = rows.len() as u64;
    Rows { rows, row_count }
}

#[async_trait]
impl Sql for Db {
    async fn query(&self, sql: &str, p: &[Value]) -> DbResult<Rows> {
        self.log.lock().unwrap().push(sql.to_string());
        // Beleg für die Uhr: 15-Minuten-Werte und Protokoll gibt es von `seit` bis zum 23.12.2026. Lebenszeichen im Fenster, oder
        // davor gar keins (die Box ist jünger)?
        if sql.contains("AS ok") && sql.contains("timeseries_samples_15m") {
            let ms = |i: usize| p[i].as_str().and_then(parse_iso_ms).unwrap();
            let seit = self.seit.load(Ordering::SeqCst);
            let ok = ms(0) <= parse_iso_ms("2026-12-23T12:00:00Z").unwrap() && ms(1) > seit || seit >= ms(0);
            return Ok(Rows { rows: vec![json!({"ok": ok}).as_object().unwrap().clone()], row_count: 1 });
        }
        if let (true, Some(t)) = (sql.contains("min(ts_utc) AS t"), self.aeltester.lock().unwrap().clone()) {
            return Ok(Rows { rows: vec![json!({"t": t}).as_object().unwrap().clone()], row_count: 1 });
        }
        if sql.ends_with("86400 AS d") {
            let d = 400 + self.vor.load(Ordering::SeqCst) / DAY;
            return Ok(Rows { rows: vec![json!({"d": d}).as_object().unwrap().clone()], row_count: 1 });
        }
        if sql.contains("compress_after") && sql.contains("is_compressed") {
            let n = self.offene.load(Ordering::SeqCst);
            return Ok(Rows { rows: vec![json!({"n": n}).as_object().unwrap().clone()], row_count: 1 });
        }
        if sql.contains("alter_job") && self.kein_treffer.load(Ordering::SeqCst) {
            return Ok(Rows { rows: Vec::new(), row_count: 0 });
        }
        if let Some((ts, pg)) = *self.job_kaputt.lock().unwrap() {
            let row = if sql.contains("alter_job") {
                Some(json!({"job_id": 1003}))
            } else if sql.contains("compression_enabled") {
                Some(json!({"on": true, "policies": 1, "failing": true}))
            } else if sql.contains("pg_extension") {
                Some(json!({"extversion": ts, "pg": pg}))
            } else {
                None
            };
            if let Some(r) = row {
                return Ok(Rows { rows: vec![r.as_object().unwrap().clone()], row_count: 1 });
            }
        }
        Ok(antwort(sql, self.big_mb))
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

/// Eine Platte, freier Platz zur Laufzeit änderbar (MB).
struct Platte {
    total: f64,
    free: AtomicI64,
}
impl Fs for Platte {
    fn statfs(&self, _p: &Path) -> Option<StatfsRaw> {
        let bavail = self.free.load(Ordering::SeqCst) as f64;
        Some(StatfsRaw { blocks: self.total, bsize: 1_048_576.0, bavail, files: f64::NAN, ffree: f64::NAN, fs_type: 0 })
    }
    fn dev(&self, _p: &Path) -> Option<String> {
        Some("1".into())
    }
    fn exists(&self, _p: &Path) -> bool {
        false
    }
}

struct Hooks {
    db: Arc<Db>,
    dir: PathBuf,
    warn: Mutex<Option<(String, String)>>,
    logs: Mutex<Vec<(String, String)>>,
    stages: Mutex<Vec<String>>,
    notes: Mutex<Vec<Value>>,
    tuning: Mutex<Option<Value>>,
    komp: Mutex<Option<String>>,
}
#[async_trait]
impl GuardHooks for Hooks {
    fn db(&self) -> Option<Arc<dyn Pool>> {
        Some(self.db.clone())
    }
    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.dir.clone())
    }
    fn now(&self) -> i64 {
        parse_iso_ms("2026-12-23T12:00:00Z").unwrap() + self.db.vor.load(Ordering::SeqCst)
    }
    fn tuning(&self) -> Option<Value> {
        self.tuning.lock().unwrap().clone()
    }
    fn is_container(&self) -> bool {
        true
    }
    fn log(&self, e: &str, _d: Value, l: &str) {
        self.logs.lock().unwrap().push((e.into(), l.into()));
    }
    fn set_warning(&self, id: &str, m: Option<String>, s: &str) {
        if id == COMPRESSION_WARNING_ID {
            *self.komp.lock().unwrap() = m.clone();
        }
        if id == "storage" {
            *self.warn.lock().unwrap() = m.map(|m| (m, s.to_string()));
        }
    }
    fn on_stage_change(&self, level: &str, _prev: Option<&str>, _out: &Value) {
        self.stages.lock().unwrap().push(level.into());
    }
    fn notify(&self, m: Value) {
        self.notes.lock().unwrap().push(m);
    }
}

struct Anlage {
    hooks: Arc<Hooks>,
    platte: Arc<Platte>,
    guard: Arc<StorageGuard>,
}

impl Anlage {
    fn neu(name: &str, samples: &[(String, i64)], base: &str, total: f64, free: i64, big_mb: f64) -> Self {
        let dir = std::env::temp_dir().join(format!("dvhub-speicherwaechter-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let list: Vec<Value> = samples.iter().map(|(d, u)| json!({"day": d, "used": {"db": u, "data": u}, "dbMb": 9000})).collect();
        std::fs::write(dir.join("storage-samples.json"), json!({"version": 1, "samples": list}).to_string()).unwrap();
        let state = json!({"version": 1, "mode": "fixed", "base": base, "origin": "install", "decidedAt": null, "effective": base});
        std::fs::write(dir.join("storage-profile.json"), state.to_string()).unwrap();
        let hooks = Arc::new(Hooks {
            db: Arc::new(Db {
                log: Mutex::default(),
                big_mb,
                aeltester: Mutex::default(),
                vor: AtomicI64::new(0),
                seit: AtomicI64::new(parse_iso_ms("2025-11-18T00:00:00Z").unwrap()),
                job_kaputt: Mutex::default(),
                kein_treffer: AtomicBool::new(false),
                offene: AtomicI64::new(0),
            }),
            dir,
            warn: Mutex::default(),
            logs: Mutex::default(),
            stages: Mutex::default(),
            notes: Mutex::default(),
            tuning: Mutex::default(),
            komp: Mutex::default(),
        });
        let platte = Arc::new(Platte { total, free: AtomicI64::new(free) });
        let guard = StorageGuard::new(hooks.clone(), platte.clone(), None);
        Self { hooks, platte, guard }
    }
    async fn lauf(&self) -> Value {
        self.guard.check().await.expect("lauf")
    }
    fn warnung(&self) -> Option<(String, String)> {
        self.hooks.warn.lock().unwrap().clone()
    }
    fn ereignis(&self, e: &str) -> bool {
        self.hooks.logs.lock().unwrap().iter().any(|l| l.0 == e)
    }
}

impl Drop for Anlage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.hooks.dir);
    }
}

/// Je Tag ein Messpunkt bis einschließlich 23.12., Belegung am letzten Tag `end`, davor je Tag `per_day` weniger.
fn stetig(end: i64, per_day: i64) -> Vec<(String, i64)> {
    let last = parse_iso_ms("2026-12-23T00:00:00Z").unwrap();
    (0..10).rev().map(|i| (iso(last - i * DAY)[..10].to_string(), end - i * per_day)).collect()
}

fn aktionen(r: &Value, namen: &[&str]) -> Vec<Value> {
    r["actions"].as_array().unwrap().iter().filter(|a| namen.contains(&a["action"].as_str().unwrap_or(""))).cloned().collect()
}
const LOESCHEND: [&str; 4] = ["drop_raw", "emergency_raw", "retain_raw", "retain_1m"];

#[tokio::test]
async fn umzug_auf_andere_box_loescht_nichts() {
    let samples: Vec<_> = VORFALL.iter().map(|(d, u)| (d.to_string(), *u)).collect();
    let a = Anlage::neu("vorfall", &samples, "gross", 59_788.0, 24_635, 50.0);
    let r = a.lauf().await;
    assert_eq!(r["reserveMb"], 2790);
    assert_eq!(aktionen(&r, &LOESCHEND), Vec::<Value>::new(), "{} · Wachstum {}", r["level"], r["growthMbPerDay"]);
    assert_eq!(r["level"], "ok", "41 % frei, der Umzug zählt nicht als Wachstum: {r}");
    // Die Tage vor und nach dem Umzug: (299+95-352+140+72+35)/6 MB je Tag, (24 635 - 2790) / 48,2 Tage.
    assert_eq!((&r["growthMbPerDay"], &r["daysLeft"]), (&json!(48.2), &json!(453.2)));
    assert_eq!(a.hooks.db.deletes(), Vec::<String>::new());
    assert_eq!(r["profile"]["effective"], "gross");
    assert_eq!(a.warnung(), None);
    assert!(a.hooks.notes.lock().unwrap().is_empty());
}

/// R3-2-2: Neue Box, am zweiten Tag die Sicherung eingespielt (+13 GB), am dritten Nacharbeit (+1,1 GB). Aus drei Tagen wird nicht
/// hochgerechnet: keine Meldung „voll in etwa 39 Tagen“, es gelten nur die festen Schwellen für freien Platz.
#[tokio::test]
async fn umzug_in_den_ersten_tagen_gibt_keinen_alarm() {
    let samples = [("2026-12-20", 21_043), ("2026-12-21", 21_053), ("2026-12-22", 34_053)].map(|(d, u)| (d.to_string(), u));
    let a = Anlage::neu("erste-tage", &samples, "gross", 59_788.0, 24_635, 50.0);
    let r = a.lauf().await;
    assert_eq!((&r["growthMbPerDay"], &r["daysLeft"]), (&Value::Null, &Value::Null), "{r}");
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("ok"), &json!("ok")), "{r}");
    assert_eq!(a.warnung(), None);
    assert!(a.hooks.notes.lock().unwrap().is_empty());
    assert_eq!(a.hooks.db.deletes(), Vec::<String>::new());
}

/// Reichweite 10 Tage bei 24 GB frei, Basisprofil „mittel“: „klein“ (eine Stufe härter) würde nach 365 Tagen löschen.
#[tokio::test]
async fn hochrechnung_allein_warnt_nur() {
    let a = Anlage::neu("hochrechnung", &stetig(35_153, 2000), "mittel", 59_788.0, 24_635, 50.0);
    let r = a.lauf().await;
    assert_eq!(r["growthMbPerDay"], 2000, "stetig schnelles Wachstum ist kein Sprung");
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("wenig"), &json!("ok")), "{r}");
    assert_eq!(aktionen(&r, &LOESCHEND), Vec::<Value>::new());
    assert_eq!(a.hooks.db.deletes(), Vec::<String>::new());
    assert_eq!((&r["profile"]["effective"], &r["profile"]["temporary"]), (&json!("mittel"), &json!(false)));
    let (text, schwere) = a.warnung().expect("Warnung");
    assert_eq!(schwere, "warn");
    assert_eq!(
        text,
        "Speicher: bei gleichem Zuwachs voll in etwa 11 Tagen (24,1 GB frei). Speicher erweitern: USB-Stick oder SD-Karte als Datenspeicher einrichten."
    );
    let notes = a.hooks.notes.lock().unwrap().clone();
    assert_eq!(notes.len(), 1);
    assert_eq!((&notes[0]["level"], &notes[0]["body"]), (&json!("warning"), &json!(text)));
    assert!(!notes[0]["title"].as_str().unwrap().contains("wenig"), "{}", notes[0]);
    assert!(a.ereignis("storage_forecast") && !a.ereignis("storage_space_error"));
    assert!(!a.hooks.logs.lock().unwrap().iter().any(|l| l.1 == "error"));
    // Der Haken kürzt die Protokolle, wenn „Vollständig“ gewählt ist: er bekommt nur die gemessene Stufe.
    assert_eq!(*a.hooks.stages.lock().unwrap(), ["ok"]);
}

/// Der größte unkomprimierte Block passt nicht zweimal auf die Platte (kein Komprimieren möglich), gemessen ist aber noch
/// nicht „wenig“ Platz: auch dann löscht die Notbereinigung nicht auf eine Hochrechnung hin.
#[tokio::test]
async fn grosser_block_und_hochrechnung_loesen_keine_notbereinigung_aus() {
    let a = Anlage::neu("block", &stetig(50_000, 400), "gross", 59_788.0, 9_000, 5000.0);
    let r = a.lauf().await;
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("wenig"), &json!("knapp")), "{r}");
    assert_eq!(aktionen(&r, &LOESCHEND), Vec::<Value>::new());
    assert_eq!(a.hooks.db.deletes(), Vec::<String>::new());
}

/// Gemessen „wenig“ (4 GB von 58 GB frei) und kein Platz zum Komprimieren: Notbereinigung wie bisher.
#[tokio::test]
async fn gemessen_wenig_und_grosser_block_raeumt_wie_bisher() {
    let a = Anlage::neu("block-wenig", &stetig(55_788, 50), "mittel", 59_788.0, 4_000, 5000.0);
    let r = a.lauf().await;
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("wenig"), &json!("wenig")), "{r}");
    assert!(!aktionen(&r, &["emergency_raw"]).is_empty(), "{r}");
    assert_eq!(r["profile"]["effective"], "klein");
    assert_eq!(*a.hooks.stages.lock().unwrap(), ["wenig"]);
}

#[tokio::test]
async fn gemessener_mangel_loescht_und_meldet_rot() {
    for (name, total, free) in [("reserve", 59_788.0, 2_700), ("schwelle", 20_000.0, 900)] {
        let a = Anlage::neu(name, &stetig(total as i64 - free, 0), "gross", total, free, 50.0);
        let r = a.lauf().await;
        assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("kritisch"), &json!("kritisch")), "{name}: {r}");
        let drop = aktionen(&r, &["drop_raw"]);
        assert_eq!(drop.len(), 1, "{name}: {r}");
        assert_eq!(drop[0]["keepDays"], 365);
        assert!(!a.hooks.db.deletes().is_empty());
        assert_eq!(r["profile"]["effective"], "mittel");
        let (text, schwere) = a.warnung().expect("Warnung");
        assert_eq!(schwere, "error");
        assert!(text.starts_with("Speicher kritisch: "), "{text}");
        assert_eq!(a.hooks.notes.lock().unwrap()[0]["level"], "critical");
        assert!(a.ereignis("storage_space_error"));
    }
}

/// Aus der Hochrechnung wird echter Mangel: Meldung, Nachricht und Aufräumen kommen dann, auch ohne neue Anzeigestufe.
#[tokio::test]
async fn aus_hochrechnung_wird_gemessener_mangel() {
    let a = Anlage::neu("uebergang", &stetig(35_153, 2000), "mittel", 59_788.0, 24_635, 50.0);
    a.lauf().await;
    a.platte.free.store(5_000, Ordering::SeqCst);
    let r = a.lauf().await;
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("wenig"), &json!("wenig")), "{r}");
    assert!(a.warnung().unwrap().0.starts_with("Speicher wenig: "));
    assert_eq!(a.hooks.notes.lock().unwrap().len(), 2, "zweite Nachricht");
    assert_eq!(*a.hooks.stages.lock().unwrap(), ["ok", "wenig"]);
    assert_eq!(r["profile"]["effective"], "klein");
    // Wieder Platz: alles zurück, die Hochrechnung warnt weiter.
    a.platte.free.store(24_635, Ordering::SeqCst);
    let r = a.lauf().await;
    assert_eq!((&r["level"], &r["measuredLevel"]), (&json!("wenig"), &json!("ok")), "{r}");
    assert_eq!(r["profile"]["effective"], "mittel");
}

/// F2-4: Springt die Uhr zwei Jahre vor, sehen alle Werte uralt aus. Nach Alter gelöscht wird dann nicht: Zu dieser Uhr
/// gibt es keine Messwerte von vor einer Woche. Mit richtiger Uhr räumt das Profil wie bisher.
#[tokio::test]
async fn uhr_in_der_zukunft_loescht_nichts_nach_alter() {
    for (name, vor, loescht) in [("uhr-richtig", 0, true), ("uhr-vor", 2 * 365 * DAY, false)] {
        let a = Anlage::neu(name, &stetig(20_000, 10), "klein", 59_788.0, 40_000, 50.0);
        a.hooks.db.vor.store(vor, Ordering::SeqCst);
        let r = a.lauf().await;
        assert_eq!(r["level"], "ok", "{r}");
        let sql = a.hooks.db.deletes();
        assert_eq!(!sql.is_empty(), loescht, "{name}: {sql:?}");
        assert_eq!(a.ereignis("storage_retention_deferred_clock"), !loescht, "{name}");
    }
}

/// R3-2-7: Eine Box, die erst drei Tage läuft, hat aus der Woche davor nichts. Das ist kein Zeichen für eine falsche Uhr:
/// kein Eintrag „ausgesetzt“ in den Aktionen. Springt die Uhr auf so einer Box vor, wird ausgesetzt und nichts gelöscht.
#[tokio::test]
async fn junge_box_gilt_nicht_als_falsche_uhr() {
    for (name, vor, ausgesetzt) in [("jung-richtig", 0, false), ("jung-vor", 2 * 365 * DAY, true)] {
        let a = Anlage::neu(name, &stetig(20_000, 10), "klein", 59_788.0, 40_000, 50.0);
        a.hooks.db.vor.store(vor, Ordering::SeqCst);
        a.hooks.db.seit.store(parse_iso_ms("2026-12-20T12:00:00Z").unwrap(), Ordering::SeqCst);
        let r = a.lauf().await;
        let eintraege: Vec<_> = aktionen(&r, &["retain_raw", "retain_1m"]).into_iter().filter(|x| x["deferred"] == "clock").collect();
        assert_eq!(!eintraege.is_empty(), ausgesetzt, "{name}: {}", r["actions"]);
        if ausgesetzt {
            assert_eq!(a.hooks.db.deletes(), Vec::<String>::new(), "{name}");
        }
    }
}

/// F2-9: Ein Messpunkt aus der Zukunft (Uhr sprang kurz vor) sortiert sich für immer ans Ende, das Wachstum blieb dann
/// für immer unbekannt. Beim nächsten Lauf fliegt er hinaus.
#[tokio::test]
async fn messpunkt_aus_der_zukunft_verschwindet() {
    let mut samples = stetig(35_153, 2000);
    samples.push(("2036-01-01".into(), 100));
    // Heute fehlt noch, wie beim ersten Lauf des Tages.
    samples.retain(|s| s.0 != "2026-12-23");
    let a = Anlage::neu("zukunft", &samples, "gross", 59_788.0, 24_635, 50.0);
    let r = a.lauf().await;
    let datei: Value = serde_json::from_str(&std::fs::read_to_string(a.hooks.dir.join("storage-samples.json")).unwrap()).unwrap();
    let tage: Vec<&str> = datei["samples"].as_array().unwrap().iter().map(|s| s["day"].as_str().unwrap()).collect();
    assert_eq!(tage.last(), Some(&"2026-12-23"), "{tage:?}");
    assert!(tage.contains(&"2026-12-22"), "die echten Messpunkte bleiben: {tage:?}");
    assert!(r["growthMbPerDay"].is_number(), "{r}");
}

fn anstoesse(a: &Anlage) -> usize {
    a.hooks.db.log.lock().unwrap().iter().filter(|s| s.contains("alter_job")).count()
}

/// Issue #57 (timescale/timescaledb#11038): PostgreSQL 17.12 lässt jeden Hintergrundjob einer älteren TimescaleDB scheitern. Das sagt der
/// Hinweis, auch wenn die Einrichtung beim Start scheiterte; ein Neuanstoß wäre zwecklos. Sonst stößt die Wache den Job an, höchstens
/// einmal am Tag. Ein Versuch ohne Treffer verbraucht die Pause nicht.
#[tokio::test]
async fn gescheiterter_kompressionsjob_je_version() {
    for (ts, pg, zu_alt) in [("2.30.2", 170_012, true), ("2.32.3", 170_012, false), ("2.30.2", 170_011, false)] {
        let a = Anlage::neu(&format!("job-{ts}-{pg}"), &stetig(20_000, 1), "mittel", 59_788.0, 40_000, 1.0);
        *a.hooks.db.job_kaputt.lock().unwrap() = Some((ts, pg));
        *a.hooks.tuning.lock().unwrap() = Some(json!({"error": "Einrichtung gescheitert"}));
        a.hooks.db.kein_treffer.store(true, Ordering::SeqCst);
        let k = a.lauf().await["compression"].clone();
        a.hooks.db.kein_treffer.store(false, Ordering::SeqCst);
        a.lauf().await;
        a.lauf().await;
        assert_eq!(anstoesse(&a), if zu_alt { 0 } else { 2 }, "{ts}/{pg}: ohne Treffer, mit Treffer, Pause");
        assert_eq!(k["reason"], json!(if zu_alt { "timescale_too_old" } else { "job_failing" }), "{ts}/{pg}: {k}");
        assert_eq!(k["detail"], json!(if zu_alt { "TimescaleDB 2.30.2, PostgreSQL 17.12" } else { "Einrichtung gescheitert" }), "{k}");
    }
}

/// Issue #57: Die Wachstumszahl nur, wenn wirklich fällige Blöcke offen liegen. Sonst meldet die Datenbank Fehler, komprimiert aber.
#[tokio::test]
async fn wachstumssatz_nur_bei_offenen_bloecken() {
    for (ts, pg) in [("2.30.2", 170_012), ("2.32.3", 170_012)] {
        for offen in [0, 3] {
            let a = Anlage::neu(&format!("offen-{ts}-{offen}"), &stetig(20_000, 1), "mittel", 59_788.0, 40_000, 1.0);
            *a.hooks.db.job_kaputt.lock().unwrap() = Some((ts, pg));
            a.hooks.db.offene.store(offen, Ordering::SeqCst);
            a.guard.check_compression().await;
            let w = a.hooks.komp.lock().unwrap().clone().unwrap();
            assert_eq!(w.contains("110–230 MB pro Tag"), offen > 0, "{ts}, {offen} offen: {w}");
            assert_eq!(w.starts_with("Die Datenbank meldet Fehler, komprimiert aber weiter"), offen == 0, "{ts}: {w}");
            // Dieselbe Auskunft für die Karten in den Einstellungen.
            let k = a.lauf().await["compression"].clone();
            assert_eq!((&k["ok"], &k["keepsUp"]), (&json!(false), &json!(offen == 0)), "{ts}, {offen} offen: {k}");
        }
    }
}

/// Komprimieren braucht vorübergehend Platz: kein Neuanstoß vor der Messung, bei kritisch vollem Datenträger oder ohne Platz für den
/// größten Block. Sobald Platz da ist, holt der nächste Lauf ihn nach.
#[tokio::test]
async fn neuanstoss_nur_mit_platz() {
    for (name, free, big) in [("kritisch", 500, 1.0), ("block", 20_000, 15_000.0)] {
        let a = Anlage::neu(&format!("platz-{name}"), &stetig(20_000, 1), "mittel", 59_788.0, free, big);
        *a.hooks.db.job_kaputt.lock().unwrap() = Some(("2.32.3", 170_012));
        a.guard.check_compression().await;
        assert_eq!(anstoesse(&a), 0, "{name}: vor der Messung");
        a.lauf().await;
        assert_eq!(anstoesse(&a), 0, "{name}: ohne Platz");
        a.platte.free.store(40_000, Ordering::SeqCst);
        a.lauf().await;
        assert_eq!(anstoesse(&a), 1, "{name}: mit Platz");
    }
}

/// Auch in der Notlage bleiben die letzten 30 Tage Einzelwerte stehen.
#[tokio::test]
async fn notbereinigung_laesst_die_letzten_30_tage_stehen() {
    let a = Anlage::neu("dreissig", &stetig(55_788, 50), "mittel", 59_788.0, 4_000, 5000.0);
    *a.hooks.db.aeltester.lock().unwrap() = Some("2026-12-10T00:00:00.000Z".into());
    let r = a.lauf().await;
    assert_eq!(aktionen(&r, &["emergency_raw"]), [json!({"action": "emergency_raw", "stopped": "keep_30_days"})], "{r}");
}
