//! Platz-Wache gegen echte TimescaleDB je Edition (Node `test/storage-guard-pg.test.js` @84694cce, Fälle portiert).
//! Nur mit `DVHUB_TEST_PG=host:port:pw` (Community) bzw. `DVHUB_TEST_PG_APACHE=host:port:pw` (Apache), sonst
//! übersprungen. Jeder Test legt eine eigene Datenbank an.

#![allow(clippy::unwrap_used)]

use async_trait::async_trait;
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::raw_retention::{has_15m_for, merge_small_chunks, prune_raw_before};
use dvhub_store::sql::{Pool, Sql};
use dvhub_store::storage_guard::{COMPRESSION_WARNING_ID, GuardHooks, StorageGuard, timescale_too_old};
use dvhub_store::storage_mounts::{Fs, StatfsRaw};
use dvhub_store::telemetry_store_pg::{MIGRATIONS, ensure_pg_schema};
use dvhub_store::telemetry_tiers::{ensure_tier_storage, prune_one_minute_tier};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Die Tests hier legen je 500 Tage Daten in Hypertabellen an (hunderte Chunks). Zehn davon gleichzeitig sprengen die
/// Sperrtabelle der Wegwerf-Datenbank („out of shared memory“, 53200). Darum laufen sie in diesem Programm nacheinander,
/// egal mit wie vielen Threads der Aufrufer testet (23.12.2026; vorher ging es nur mit `--test-threads=1` gut).
static EINZELN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const DAY: i64 = 86_400_000;

fn env(name: &str) -> Option<(String, u16, String)> {
    let v = std::env::var(name).ok()?;
    let mut p = v.splitn(3, ':');
    Some((p.next()?.into(), p.next()?.parse().ok()?, p.next()?.into()))
}

async fn fresh(var: &str, name: &str) -> Option<Arc<PgDb>> {
    let (host, port, pw) = env(var)?;
    let cfg = |n: &str| DbConfig {
        host: host.clone(),
        port,
        name: n.into(),
        user: "postgres".into(),
        password: pw.clone(),
        ssl: false,
        pool_max: Some(3),
    };
    let admin = PgDb::new(cfg("postgres"), 1).ok()?;
    admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.expect("drop");
    admin.batch(&format!("CREATE DATABASE {name}")).await.expect("create");
    admin.close();
    PgDb::new(cfg(name), 3).ok()
}

fn mig(name: &str) -> &'static str {
    MIGRATIONS.iter().find(|(f, _)| f.starts_with(name)).map(|(_, s)| *s).expect("Migration")
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Wie Node `seed`: ein Live-Rohwert je Tag über 500 Tage, dazu Preise (live) und Altdaten (import), Stufen bis vor 2 Tagen.
async fn seed(db: &PgDb) {
    ensure_pg_schema(db).await.expect("schema");
    db.batch(mig("014")).await.expect("014");
    db.batch(mig("015")).await.expect("015"); // Protokoll: Beleg für die Uhr
    let now = now_ms();
    db.query(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
    SELECT k, s, 'test', 'raw', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 day', 5, g
      FROM generate_series(0, 500) g,
           (VALUES ('pv_total_w', 'live'), ('price_eur_mwh', 'live'), ('pv_total_w', 'import')) v(k, s)",
        &[json!(now)],
    )
    .await
    .expect("seed");
    db.batch(mig("027")).await.expect("027");
    ensure_tier_storage(db).await.expect("tiers");
    db.query(
        "UPDATE telemetry_tier_state SET done_until = to_timestamp($1::double precision / 1000), started_from = to_timestamp($2::double precision / 1000) WHERE id = 'tiers'",
        &[json!((now - 2 * DAY).div_euclid(900_000) * 900_000), json!(now - 501 * DAY)],
    )
    .await
    .expect("state");
    db.query(
        "INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, res_min, value_avg)
    SELECT 'pv_total_w', 'live', 'test', date_trunc('minute', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 day'), 12, 5, g
      FROM generate_series(3, 500) g",
        &[json!(now)],
    )
    .await
    .expect("1m");
}

async fn counts(db: &dyn Sql, older_than_days: i64) -> (i64, i64, i64) {
    let r = db
        .query(
            "SELECT
    count(*) FILTER (WHERE scope = 'live' AND series_key = 'pv_total_w')::int AS live,
    count(*) FILTER (WHERE series_key LIKE 'price%')::int AS price,
    count(*) FILTER (WHERE scope = 'import')::int AS import
  FROM timeseries_samples WHERE ts_utc < now() - $1 * INTERVAL '1 day'",
            &[json!(older_than_days)],
        )
        .await
        .expect("counts");
    let row = &r.rows[0];
    let n = |k: &str| row[k].as_i64().unwrap_or(-1);
    (n("live"), n("price"), n("import"))
}

struct FixedFs(StatfsRaw);
impl Fs for FixedFs {
    fn statfs(&self, _p: &Path) -> Option<StatfsRaw> {
        Some(self.0)
    }
    fn dev(&self, _p: &Path) -> Option<String> {
        Some("1".into())
    }
    fn exists(&self, _p: &Path) -> bool {
        false
    }
}

fn fs_mb(blocks: f64, bsize_mb: f64, bavail: f64) -> Arc<dyn Fs> {
    Arc::new(FixedFs(StatfsRaw { blocks, bsize: 1_048_576.0 * bsize_mb, bavail, files: f64::NAN, ffree: f64::NAN, fs_type: 0 }))
}

#[derive(Default)]
struct Hooks {
    db: Option<Arc<dyn Pool>>,
    warn: Mutex<HashMap<String, (Option<String>, String)>>,
    logs: Mutex<Vec<(String, Value)>>,
    dir: Option<PathBuf>,
    profile_change: bool,
    retunes: Mutex<u32>,
}

#[async_trait]
impl GuardHooks for Hooks {
    fn db(&self) -> Option<Arc<dyn Pool>> {
        self.db.clone()
    }
    fn data_dir(&self) -> Option<PathBuf> {
        self.dir.clone()
    }
    fn now(&self) -> i64 {
        now_ms()
    }
    fn log(&self, e: &str, d: Value, _l: &str) {
        self.logs.lock().unwrap().push((e.into(), d));
    }
    fn set_warning(&self, id: &str, m: Option<String>, s: &str) {
        self.warn.lock().unwrap().insert(id.into(), (m, s.into()));
    }
    fn has_profile_change(&self) -> bool {
        self.profile_change
    }
    async fn on_profile_change(&self, _profile: Value, _info: Value) -> Result<(), String> {
        *self.retunes.lock().unwrap() += 1;
        Ok(())
    }
}

fn editions() -> Vec<(&'static str, &'static str)> {
    vec![("apache", "DVHUB_TEST_PG_APACHE"), ("timescale", "DVHUB_TEST_PG")]
}

#[tokio::test]
async fn kritisch_wenig_platz_je_edition() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_krit_{edition}")).await else {
            eprintln!("{var} fehlt – übersprungen");
            continue;
        };
        let lic = db.query("SELECT current_setting('timescaledb.license', true) AS l", &[]).await.unwrap();
        assert_eq!(lic.rows[0]["l"], json!(edition), "richtige Instanz");
        seed(&db).await;
        let before = counts(db.as_ref(), 366).await;
        assert!(before.0 > 100);
        let hooks = Arc::new(Hooks { db: Some(db.clone()), ..Default::default() });
        let g = StorageGuard::new(hooks.clone(), fs_mb(1000.0, 3.0, 30.0), None);
        let r = g.check().await.expect("lauf");
        assert_eq!(r["level"], "kritisch");
        let actions = r["actions"].as_array().unwrap();
        let comp = actions.iter().find(|a| a["action"] == "compress");
        let drop = actions.iter().find(|a| a["action"] == "drop_raw").unwrap_or_else(|| panic!("{edition}: {actions:?}"));
        assert!(drop.get("error").is_none(), "{drop}");
        // Apache: Node 84694cce liefert hier ebenfalls 30 (dessen Test ist dort rot, „erwartet 365 statt 30“, siehe
        // Commit 047ae1c7 und Lauf gegen pg-11 am 08.12.): erst räumt der Notfall-Pfad bis 30 Tage, dann die Stufe.
        assert_eq!(drop["keepDays"], json!(if edition == "apache" { 30 } else { 365 }), "{edition}");
        assert_eq!(counts(db.as_ref(), 365 + 7).await.0, 0, "{edition}: Live-Rohwerte älter als 365 Tage entfernt");
        let after = counts(db.as_ref(), 366).await;
        assert!(after.0 < 7, "höchstens der Block über der Grenze bleibt: {}", after.0);
        assert_eq!((after.1, after.2), (before.1, before.2), "Preise und Altdaten bleiben");
        let warn = hooks.warn.lock().unwrap();
        assert!(warn["storage"].0.as_deref().unwrap_or_default().contains("Speicher kritisch"));
        if edition == "apache" {
            assert!(comp.is_none(), "kein compress_chunk unter Apache");
            assert_eq!(warn[COMPRESSION_WARNING_ID].1, "error");
            assert!(
                warn[COMPRESSION_WARNING_ID]
                    .0
                    .as_deref()
                    .unwrap_or_default()
                    .starts_with("Datenbank ohne Kompression: TimescaleDB läuft in der Apache-Edition")
            );
            assert!(hooks.logs.lock().unwrap().iter().any(|l| l.0 == "storage_compression_failed"));
            assert!(r["db"]["samplesMb"].is_number(), "hypertable_size geht auch unter Apache");
            assert!(r["db"]["tables"]["timeseries_samples_1m"].is_number(), "{}", r["db"]);
            assert_eq!(r["db"]["chunks"], Value::Null);
        } else {
            let c = comp.expect("compress");
            assert!(c.get("error").is_none() && c["chunks"].as_u64().unwrap_or(0) > 0, "{c}");
            assert!(warn.get(COMPRESSION_WARNING_ID).and_then(|w| w.0.clone()).is_none(), "Community mit Kompression: kein Hinweis");
            assert_eq!(r["compression"]["ok"], json!(true));
            assert!(r["db"]["chunks"].as_u64().unwrap_or(0) > 0 && r["db"]["compressedChunks"].as_u64().unwrap_or(0) > 0, "{}", r["db"]);
            assert!(r["db"]["tables"].get("energy_slots_15m").is_some());
            assert!(r["db"]["tables"]["timeseries_samples_15m"].is_number());
        }
        db.close();
    }
}

/// Vorfall 23.12.2026 gegen die echte Datenbank: Umzug (einmaliger Sprung) und stetiges Wachstum bei 41 % freiem Platz
/// entfernen keine einzige Zeile (A-P11-34). Nur Community: ohne Kompression gilt
/// unabhängig vom Platz mindestens „winzig“ mit 30 Tagen Rohwerten. Basisprofil „mittel“: eine Stufe härter würde nach 365 Tagen löschen.
#[tokio::test]
async fn hochrechnung_entfernt_keine_messwerte() {
    let Some(db) = fresh("DVHUB_TEST_PG", "sg_hoch").await else {
        eprintln!("DVHUB_TEST_PG fehlt – übersprungen");
        return;
    };
    seed(&db).await;
    let dir = std::env::temp_dir().join(format!("dvhub-pg-hochrechnung-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let minuten = |db: Arc<PgDb>| async move {
        db.query("SELECT count(*)::int AS n FROM timeseries_samples_1m", &[]).await.unwrap().rows[0]["n"].clone()
    };
    let before = (counts(db.as_ref(), 0).await, minuten(db.clone()).await);
    let umzug = [21_547, 21_846, 21_941, 35_194, 34_842, 34_982, 35_054, 35_089];
    let stetig = [21_153, 23_153, 25_153, 27_153, 29_153, 31_153, 33_153, 35_153];
    for (reihe, stufe) in [(umzug, "ok"), (stetig, "wenig")] {
        let samples: Vec<Value> = reihe
            .iter()
            .zip((0..8).rev())
            .map(|(u, d)| json!({"day": dvhub_store::sql::iso(now_ms() - d * DAY)[..10], "used": {"db": u, "data": u}}))
            .collect();
        std::fs::write(dir.join("storage-samples.json"), json!({"version": 1, "samples": samples}).to_string()).unwrap();
        std::fs::write(dir.join("storage-profile.json"), r#"{"version":1,"mode":"fixed","base":"mittel","origin":"install"}"#).unwrap();
        let hooks = Arc::new(Hooks { db: Some(db.clone()), dir: Some(dir.clone()), ..Default::default() });
        let r = StorageGuard::new(hooks.clone(), fs_mb(59_788.0, 1.0, 24_635.0), None).check().await.expect("lauf");
        assert_eq!((&r["level"], &r["measuredLevel"]), (&json!(stufe), &json!("ok")), "{r}");
        assert_eq!((counts(db.as_ref(), 0).await, minuten(db.clone()).await), before, "{stufe}: {}", r["actions"]);
        assert!(hooks.warn.lock().unwrap()["storage"].1 != "error");
    }
    let _ = std::fs::remove_dir_all(&dir);
    db.close();
}

/// Kompression nicht eingerichtet + Profil-Haken: Neuversuch beim ersten Lauf (Node `retuneAt = -Infinity`), danach
/// höchstens stündlich. Fund der Vergleichsbank 08.12.: `now - i64::MIN` lief über (Panik, Platz-Wache ohne Stand).
#[tokio::test]
async fn neuversuch_kompression_beim_ersten_lauf() {
    let _einzeln = EINZELN.lock().await;
    let Some(db) = fresh("DVHUB_TEST_PG", "sg_retune").await else { return };
    seed(&db).await;
    db.batch(
        "SELECT remove_compression_policy('timeseries_samples', if_exists => true);
         ALTER TABLE timeseries_samples SET (timescaledb.compress = false);",
    )
    .await
    .unwrap();
    let hooks = Arc::new(Hooks { db: Some(db.clone()), profile_change: true, ..Default::default() });
    let g = StorageGuard::new(hooks.clone(), fs_mb(1000.0, 1.0, 900.0), None);
    let r = g.check().await.expect("lauf");
    assert_eq!(r["compression"]["reason"], "not_enabled", "{}", r["compression"]);
    assert_eq!(*hooks.retunes.lock().unwrap(), 1, "Neuversuch beim ersten Lauf");
    g.check().await.expect("zweiter lauf");
    assert_eq!(*hooks.retunes.lock().unwrap(), 1, "nicht vor Ablauf einer Stunde");
    db.close();
}

#[tokio::test]
async fn pausierter_kompressions_job() {
    let _einzeln = EINZELN.lock().await;
    let Some(db) = fresh("DVHUB_TEST_PG", "sg_pause").await else { return };
    seed(&db).await;
    let hooks = Arc::new(Hooks { db: Some(db.clone()), ..Default::default() });
    let g = StorageGuard::new(hooks.clone(), fs_mb(1000.0, 1.0, 900.0), None);
    g.check_compression().await;
    assert!(hooks.warn.lock().unwrap().get(COMPRESSION_WARNING_ID).and_then(|w| w.0.clone()).is_none(), "Regel aus 014 eingeplant");
    db.batch(
        "SELECT alter_job(job_id, scheduled => false) FROM timescaledb_information.jobs
        WHERE proc_name = 'policy_compression' AND hypertable_name = 'timeseries_samples'",
    )
    .await
    .unwrap();
    g.check_compression().await;
    assert!(
        hooks.warn.lock().unwrap()[COMPRESSION_WARNING_ID].0.as_deref().unwrap_or_default().contains("nicht eingerichtet oder pausiert")
    );
    db.close();
}

/// Issue #57: Nach vielen Fehlschlägen wartet TimescaleDB lange bis zum nächsten Versuch. Die Wache zieht ihn vor, angemeldet wie im
/// Betrieb als gewöhnliche Rolle. Gehört der Job einer anderen Rolle, bleibt es beim Hinweis.
#[tokio::test]
async fn gescheiterter_kompressionsjob_wird_vorgezogen() {
    let _einzeln = EINZELN.lock().await;
    let Some(admin) = fresh("DVHUB_TEST_PG", "sg_job").await else { return };
    let rolle = |n: &str| format!("DROP ROLE IF EXISTS {n}; CREATE ROLE {n} LOGIN PASSWORD 'wegwerf'");
    for n in ["sg_job_dvhub", "sg_job_fremd"] {
        // Reste eines abgebrochenen Laufs: die Datenbank ist neu, die Rolle besitzt also nichts mehr.
        admin.batch(&rolle(n)).await.expect("rolle");
    }
    admin
        .batch("CREATE EXTENSION IF NOT EXISTS timescaledb; ALTER DATABASE sg_job OWNER TO sg_job_dvhub; ALTER SCHEMA public OWNER TO sg_job_dvhub")
        .await
        .expect("eigentümer");
    let (host, port, _) = env("DVHUB_TEST_PG").unwrap();
    let als = |user: &str| {
        let cfg = DbConfig {
            host: host.clone(),
            port,
            name: "sg_job".into(),
            user: user.into(),
            password: "wegwerf".into(),
            ssl: false,
            pool_max: Some(3),
        };
        PgDb::new(cfg, 3).unwrap()
    };
    let db = als("sg_job_dvhub");
    seed(&db).await;
    let job = "(SELECT job_id FROM timescaledb_information.jobs WHERE proc_name = 'policy_compression' AND hypertable_name = 'timeseries_samples')";
    let stand = async || {
        let q = format!(
            "SELECT next_start > now() + INTERVAL '10 hours' AS spaeter FROM timescaledb_information.job_stats WHERE job_id = {job}"
        );
        admin.query(&q, &[]).await.unwrap().rows.first().cloned().unwrap_or_default()
    };
    // Ohne Hintergrunddienst: Er teilt sich 16 Arbeiter mit allen Test-Datenbanken und liefe mal sofort, mal gar nicht.
    admin.query("SELECT _timescaledb_functions.stop_background_workers()", &[]).await.expect("Dienst anhalten");
    let stelle = async |start_vor: &str, naechster: &str| {
        let q = format!(
            "INSERT INTO _timescaledb_internal.bgw_job_stat (job_id, last_start, last_finish, next_start, last_successful_finish,
                 last_run_success, total_runs, total_duration, total_duration_failures, total_successes, total_failures, total_crashes,
                 consecutive_failures, consecutive_crashes)
               SELECT {job}, now() - INTERVAL '{start_vor}', now() - INTERVAL '{start_vor}', {naechster}, now() - INTERVAL '20 days',
                 false, 60, '0', '0', 3, 57, 0, 57, 0
               ON CONFLICT (job_id) DO UPDATE SET last_start = excluded.last_start, last_finish = excluded.last_finish,
                 next_start = excluded.next_start, last_successful_finish = excluded.last_successful_finish, last_run_success = false"
        );
        assert_eq!(admin.query(&q, &[]).await.expect("nachstellen").row_count, 1, "Job hat einen Stand");
    };
    let lauf = async |user: &str| {
        let hooks = Arc::new(Hooks { db: Some(als(user)), ..Default::default() });
        let r = StorageGuard::new(hooks.clone(), fs_mb(1000.0, 1.0, 900.0), None).check().await.expect("lauf");
        let ereignis = |e: &str| hooks.logs.lock().unwrap().iter().any(|l| l.0 == e);
        (r["compression"]["reason"].clone(), ereignis("storage_compression_job_restarted"), ereignis("storage_guard_error"))
    };
    // Wie gemeldet: letzter Fehlschlag vor wenigen Stunden, nächster Versuch erst in 20.
    stelle("3 hours", "now() + INTERVAL '20 hours'").await;
    let v = admin
        .query(
            "SELECT extversion AS ts, current_setting('server_version_num')::int AS pg FROM pg_extension WHERE extname = 'timescaledb'",
            &[],
        )
        .await
        .unwrap();
    if timescale_too_old(v.rows[0]["ts"].as_str().unwrap(), v.rows[0]["pg"].as_f64().unwrap()) {
        assert_eq!(lauf("sg_job_dvhub").await, (json!("timescale_too_old"), false, false));
        assert_eq!(stand().await["spaeter"], json!(true), "zwecklos: Termin bleibt");
        db.close();
        admin.close();
        return;
    }
    admin.batch("GRANT USAGE ON SCHEMA public TO sg_job_fremd").await.unwrap();
    assert_eq!(lauf("sg_job_fremd").await, (json!("job_failing"), false, true), "ohne Recht am Job: Hinweis und Protokoll");
    assert_eq!(stand().await["spaeter"], json!(true), "ohne Recht am Job bleibt der Termin");

    assert!(lauf("sg_job_dvhub").await.1, "angestoßen");
    assert_eq!(stand().await["spaeter"], json!(false), "Termin vorgezogen");
    // Schon fällig, eben erst gelaufen, bald dran oder angehalten: nichts zu tun, auch nicht direkt nach einem Neustart.
    for (start_vor, naechster) in [
        ("3 hours", "now()"),
        ("10 minutes", "now() + INTERVAL '20 hours'"),
        ("3 hours", "now() + INTERVAL '30 minutes'"),
        ("3 hours", "'infinity'"),
    ] {
        stelle(start_vor, naechster).await;
        assert!(!lauf("sg_job_dvhub").await.1, "{start_vor}, {naechster}");
    }
    db.close();
    admin.close();
}

#[tokio::test]
async fn profil_winzig_entfernt_rohwerte_ueber_30_tage() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_winzig_{edition}")).await else { continue };
        seed(&db).await;
        // 15-Minuten-Werte von vor gut einer Woche, wie sie jede Anlage nach den Datenstufen hat: ohne sie wird nach Alter
        // nicht gelöscht (Uhr-Prüfung).
        db.query(
            "INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, res_min)
          VALUES ('pv_total_w', 'live', 'test', date_bin('15 minutes', now() - INTERVAL '8 days', TIMESTAMPTZ '2000-01-01'), 180, 5)",
            &[],
        )
        .await
        .expect("15m");
        let before = counts(db.as_ref(), 31 + 7).await;
        let hooks = Arc::new(Hooks { db: Some(db.clone()), ..Default::default() });
        let g = StorageGuard::new(hooks.clone(), fs_mb(100_000.0, 1.0, 90_000.0), Some("winzig".into()));
        g.choose_profile("winzig").expect("wahl");
        for _ in 0..400 {
            if g.status().is_some_and(|s| s.get("actions").is_some()) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let r = g.status().expect("status");
        let ret = r["actions"].as_array().unwrap().iter().find(|a| a["action"] == "retain_raw").cloned();
        assert!(ret.as_ref().is_some_and(|a| a.get("error").is_none()), "{edition}: {}", r["actions"]);
        let after = counts(db.as_ref(), 31 + 7).await;
        assert_eq!(after.0, 0, "{edition}: Live-Rohwerte jenseits 30 Tage + Block weg");
        assert_eq!((after.1, after.2), (before.1, before.2));
        assert!(counts(db.as_ref(), 3).await.0 > 20, "jüngere Rohwerte bleiben");
        db.close();
    }
}

#[tokio::test]
async fn reines_postgres_ohne_kompression_loescht_mit_vacuum() {
    let _einzeln = EINZELN.lock().await;
    let Some(db) = fresh("DVHUB_TEST_PG", "sg_plain").await else { return };
    // Das Image legt timescaledb schon in template1 an: für „reines PostgreSQL“ wieder entfernen.
    db.batch("DROP EXTENSION IF EXISTS timescaledb CASCADE").await.unwrap();
    ensure_pg_schema(db.as_ref()).await.unwrap();
    db.batch(mig("015")).await.unwrap(); // Protokoll: Beleg für die Uhr
    db.batch(mig("027")).await.unwrap();
    let now = now_ms();
    db.query(
        "UPDATE telemetry_tier_state SET done_until = to_timestamp($1::double precision / 1000) WHERE id = 'tiers'",
        &[json!(now - 2 * DAY)],
    )
    .await
    .unwrap();
    db.query(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (400 * INTERVAL '1 day') - g * INTERVAL '5 seconds', 5, g
          FROM generate_series(1, 100000) g",
        &[json!(now)],
    )
    .await
    .unwrap();
    db.query(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (3 * INTERVAL '1 day') - g * INTERVAL '5 seconds', 5, g
          FROM generate_series(1, 20000) g",
        &[json!(now)],
    )
    .await
    .unwrap();
    let size = |db: Arc<PgDb>| async move {
        db.query("SELECT pg_relation_size('timeseries_samples')::text AS b", &[]).await.unwrap().rows[0]["b"]
            .as_str()
            .unwrap()
            .parse::<i64>()
            .unwrap()
    };
    let before = size(db.clone()).await;
    let hooks = Arc::new(Hooks { db: Some(db.clone()), ..Default::default() });
    let r = StorageGuard::new(hooks.clone(), fs_mb(1000.0, 3.0, 30.0), None).check().await.unwrap();
    assert_eq!(r["compression"]["ok"], json!(false));
    assert_eq!(r["compression"]["reason"], "no_timescaledb");
    assert!(
        hooks.warn.lock().unwrap()[COMPRESSION_WARNING_ID].0.as_deref().unwrap_or_default().contains("TimescaleDB ist nicht installiert")
    );
    let del = r["actions"].as_array().unwrap().iter().find(|a| a["mode"] == "delete" && a.get("error").is_none()).cloned();
    assert!(del.as_ref().is_some_and(|d| d["rows"].as_u64().unwrap_or(0) > 0 && d["vacuumed"] == json!(true)), "{}", r["actions"]);
    let st = db.query("SELECT last_vacuum FROM pg_stat_user_tables WHERE relname = 'timeseries_samples'", &[]).await.unwrap();
    assert!(!st.rows[0]["last_vacuum"].is_null(), "VACUUM gelaufen");
    db.batch(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', now() - g * INTERVAL '5 seconds', 5, g FROM generate_series(1, 50000) g",
    )
    .await
    .unwrap();
    let after = size(db.clone()).await;
    assert!(after <= before, "wiederverwendet: {before} → {after}");
    db.close();
}

#[tokio::test]
async fn has15m_je_reihe_und_ganze_einheit() {
    let _einzeln = EINZELN.lock().await;
    let Some(db) = fresh("DVHUB_TEST_PG", "sg_has15").await else { return };
    ensure_pg_schema(db.as_ref()).await.unwrap();
    db.batch(mig("027")).await.unwrap();
    let t0 = 1_796_194_800_000i64;
    db.query(
        "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
     VALUES ('grid_import_w','live','local_poll','raw', to_timestamp($1::double precision/1000), 5, 1),
            ('grid_l1_v','live','local_poll','raw', to_timestamp($1::double precision/1000), 5, 230),
            ('grid_import_w','live','local_poll','raw', to_timestamp(($1::double precision + 1800000)/1000), 5, 1)",
        &[json!(t0)],
    )
    .await
    .unwrap();
    db.query("INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num) VALUES (to_timestamp($1::double precision/1000), 'grid_import_w', 'local_live', 'raw_derived', 1)", &[json!(t0)])
        .await
        .unwrap();
    assert!(!has_15m_for(db.as_ref(), t0, t0 + 3_600_000).await.unwrap(), "Spannung ohne Ersatz, zweite Viertelstunde fehlt");
    db.query(
        "INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, res_min) VALUES ('grid_l1_v','live','local_poll', to_timestamp($1::double precision/1000), 1, 5)",
        &[json!(t0)],
    )
    .await
    .unwrap();
    assert!(!has_15m_for(db.as_ref(), t0, t0 + 3_600_000).await.unwrap(), "ganze Einheit nötig");
    assert!(has_15m_for(db.as_ref(), t0, t0 + 900_000).await.unwrap());
    db.close();
}

#[tokio::test]
async fn zusammenlegen_verliert_nichts_und_prune_behaelt_grobe() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_merge_{edition}")).await else { continue };
        ensure_pg_schema(db.as_ref()).await.unwrap();
        db.batch(mig("014")).await.unwrap();
        db.batch("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '6 hours')").await.unwrap();
        let now = now_ms();
        // Preise stündlich über 120 Tage (viele 6-h-Blöcke), keine feinen Rohwerte.
        db.query(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
      SELECT 'price_eur_mwh', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (60 + g) * INTERVAL '1 hour', 3600, g
        FROM generate_series(0, 120 * 24) g",
            &[json!(now)],
        )
        .await
        .unwrap();
        let n0 = db.query("SELECT count(*)::int AS n FROM timeseries_samples", &[]).await.unwrap().rows[0]["n"].clone();
        let r = merge_small_chunks(db.as_ref(), now - 30 * DAY, false, &|_| true).await.expect("merge");
        assert!(r["merged"].as_u64().unwrap_or(0) > 40, "{edition}: {r}");
        let n1 = db.query("SELECT count(*)::int AS n FROM timeseries_samples", &[]).await.unwrap().rows[0]["n"].clone();
        assert_eq!(n0, n1, "{edition}: nichts verloren");
        let iv = db.query("SELECT extract(epoch FROM time_interval)::int AS s FROM timescaledb_information.dimensions WHERE hypertable_name = 'timeseries_samples'", &[]).await.unwrap();
        assert_eq!(iv.rows[0]["s"], json!(21600), "normale Blocklänge zurück");
        // Grobe Live-Probe (≥ 15 min) und feine: prune behält die grobe.
        db.query(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
       VALUES ('pv_total_w','live','test','raw', to_timestamp($1::double precision/1000), 900, 1),
              ('pv_total_w','live','test','raw', to_timestamp($1::double precision/1000) + interval '1 minute', 5, 1)",
            &[json!(now - 200 * DAY)],
        )
        .await
        .unwrap();
        for low in [false, true] {
            let r = prune_raw_before(db.as_ref(), now - 100 * DAY, true, low).await.expect("prune");
            assert!(r.get("restoreError").is_none(), "{r}");
        }
        let left = db.query("SELECT resolution_seconds AS r FROM timeseries_samples WHERE series_key = 'pv_total_w'", &[]).await.unwrap();
        assert_eq!(left.rows.len(), 1, "{edition}: nur die grobe bleibt");
        assert_eq!(left.rows[0]["r"], json!(900));
        let n2 =
            db.query("SELECT count(*)::int AS n FROM timeseries_samples WHERE series_key LIKE 'price%'", &[]).await.unwrap().rows[0]["n"]
                .clone();
        assert_eq!(n2, n0, "Preise bleiben");
        db.close();
    }
}

/// V-DB P1: scheitert das Zurückschreiben der Preise/Importe, darf das Löschen nicht bestehen bleiben.
#[tokio::test]
async fn notbereinigung_rollt_loeschen_zurueck_wenn_rueckschreiben_scheitert() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_notrb_{edition}")).await else { continue };
        ensure_pg_schema(db.as_ref()).await.unwrap();
        db.batch(mig("014")).await.unwrap();
        db.batch("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '6 hours')").await.unwrap();
        let now = now_ms();
        db.query(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
      SELECT 'price_eur_mwh', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (200 * 24 + g) * INTERVAL '1 hour', 3600, g
        FROM generate_series(0, 48) g",
            &[json!(now)],
        )
        .await
        .unwrap();
        db.query(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
      SELECT 'pv_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (200 * 24 + g) * INTERVAL '1 hour' + INTERVAL '1 minute', 5, g
        FROM generate_series(0, 48) g",
            &[json!(now)],
        )
        .await
        .unwrap();
        db.batch(
            "CREATE FUNCTION pg_voll() RETURNS trigger AS $$ BEGIN RAISE EXCEPTION 'Platte voll'; END $$ LANGUAGE plpgsql;
             CREATE TRIGGER pg_voll BEFORE INSERT ON timeseries_samples FOR EACH ROW EXECUTE FUNCTION pg_voll()",
        )
        .await
        .unwrap();
        let n0 = db.query("SELECT count(*)::int AS n FROM timeseries_samples", &[]).await.unwrap().rows[0]["n"].clone();
        assert_eq!(n0, json!(98));
        let r = prune_raw_before(db.as_ref(), now - 100 * DAY, true, true).await.expect("prune");
        assert!(r.get("restoreError").is_some(), "{edition}: {r}");
        let n1 = db.query("SELECT count(*)::int AS n FROM timeseries_samples", &[]).await.unwrap().rows[0]["n"].clone();
        assert_eq!(n1, n0, "{edition}: nichts verloren");
        db.close();
    }
}

/// Reicht alles durch, lässt aber die Hypertabellen-Erkennung scheitern (vorübergehender Fehler).
struct ErkennungKaputt(Arc<PgDb>);
#[async_trait]
impl Sql for ErkennungKaputt {
    async fn query(&self, sql: &str, p: &[Value]) -> dvhub_store::sql::DbResult<dvhub_store::sql::Rows> {
        if sql.contains("timescaledb_information.hypertables") {
            return Err(dvhub_store::sql::DbError::msg("vorübergehend"));
        }
        self.0.query(sql, p).await
    }
    async fn batch(&self, sql: &str) -> dvhub_store::sql::DbResult<()> {
        self.0.batch(sql).await
    }
}

/// V-DB P1: wird die Minutenstufe fälschlich als gewöhnliche Tabelle behandelt, dürfen junge Zeilen nicht
/// über gleiche `ctid` in anderen Blöcken mitgelöscht werden.
#[tokio::test]
async fn minutenstufe_loescht_bei_erkennungsfehler_keine_jungen_zeilen() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_ctid_{edition}")).await else { continue };
        seed(db.as_ref()).await;
        let now = now_ms();
        let cut = now - 10 * DAY;
        let young = |db: Arc<PgDb>| async move {
            db.query(
                "SELECT count(*)::int AS n FROM timeseries_samples_1m WHERE bucket_ts >= to_timestamp($1::double precision / 1000)",
                &[json!(now - 10 * DAY)],
            )
            .await
            .unwrap()
            .rows[0]["n"]
                .clone()
        };
        let before = young(db.clone()).await;
        assert!(before.as_i64().unwrap() > 0);
        let r = prune_one_minute_tier(&ErkennungKaputt(db.clone()), Some(cut), 20_000, 10).await.expect("prune");
        assert!(r["deletedRows"].as_u64().unwrap_or(0) > 0, "{edition}: {r}");
        assert_eq!(young(db.clone()).await, before, "{edition}: junge Minutenwerte bleiben");
        db.close();
    }
}

/// V-DB P2: TimescaleDB installiert, die Rohwerttabelle aber gewöhnlich (Migration 014 nie gelaufen): bereinigt wird normal.
#[tokio::test]
async fn bereinigung_gewoehnliche_tabelle_trotz_erweiterung() {
    let _einzeln = EINZELN.lock().await;
    for (edition, var) in editions() {
        let Some(db) = fresh(var, &format!("sg_plain_{edition}")).await else { continue };
        ensure_pg_schema(db.as_ref()).await.unwrap();
        db.batch("CREATE EXTENSION IF NOT EXISTS timescaledb").await.unwrap();
        let now = now_ms();
        db.query(
            "INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
      SELECT 'pv_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 day', 5, g FROM generate_series(1, 20) g",
            &[json!(now)],
        )
        .await
        .unwrap();
        let r = prune_raw_before(db.as_ref(), now - 10 * DAY, true, false).await.expect("prune");
        assert_eq!(r["mode"], json!("delete"), "{edition}: {r}");
        let n = db.query("SELECT count(*)::int AS n FROM timeseries_samples", &[]).await.unwrap().rows[0]["n"].clone();
        assert_eq!(n, json!(10), "{edition}: nur ältere als 10 Tage weg");
        db.close();
    }
}
