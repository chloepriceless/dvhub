//! Verbindungs-Pool (Node `db-client.js` @84694cce) und die [`DbPort`]-Umsetzung für `ctx.db`.
//!
//! * Zugang aus `telemetry.database` wie Node (`host` Vorgabe `/var/run/postgresql`, `port` 5432, `name`/`database`
//!   `dvhub`, `user` `dvhub`, `password` leer). Verbindungsaufbau höchstens 5 s (`connectionTimeoutMillis`).
//! * Poolgröße: wie Node `dbPoolMax` (3 auf „winzig“, sonst 5), **aber höchstens 3** (BAUPLAN A4: jede Verbindung kostet
//!   RAM); `telemetry.database.pool.max` ausdrücklich gesetzt gewinnt wie in Node. Abweichung in `docs/abweichungen/P11.md`.
//! * Start mit Wiederholung ([`connect_with_retry`], Node `connectWithRetry`): Pausen 5/10/15/20/30/30/30 s.
//! * Große Ergebnisse (≥ 50 000 Zeilen) einmal je Stunde und SQL-Anfang ins Protokoll (Node `LARGE_RESULT_ROWS`).
//! * TLS zur Datenbank (`telemetry.database.ssl`) gibt es nicht: DVhub spricht nur mit der eigenen DB auf demselben
//!   Gerät (Socket/127.0.0.1). Ist `ssl` gesetzt, meldet der Start das als Fehler statt ohne TLS zu verbinden.

use crate::sql::{DbError, DbResult, PgConn, Pool, Rows, Sql};
use async_trait::async_trait;
use dvhub_core::ports::{DbPort, PortError, PortResult};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Node `LARGE_RESULT_ROWS`.
pub const LARGE_RESULT_ROWS: usize = 50_000;
/// Node `DB_CONNECT_RETRY_DELAYS_MS`.
pub const DB_CONNECT_RETRY_DELAYS_MS: [u64; 7] = [5_000, 10_000, 15_000, 20_000, 30_000, 30_000, 30_000];
/// Obergrenze der Poolgröße (BAUPLAN A4).
pub const POOL_MAX_CAP: usize = 3;

/// Leerlauf-Frist auf Kleinstgeräten (Profil „winzig“): eine Verbindung, die so lange nichts getan hat, wird geschlossen –
/// ihr PostgreSQL-Prozess gibt damit Relcache/Planer-Speicher (nach großen Abfragen 10–80 MB) zurück. Abweichung zu Node
/// (docs/abweichungen/S13-autarq.md S13-A4); größere Geräte behalten ihre Verbindungen.
pub const IDLE_CLOSE_WINZIG: Duration = Duration::from_secs(20);

/// Frist für Leerlauf-Verbindungen nach DB-Budget: nur „winzig“ (0 = unbekannt zählt wie „klein“).
pub fn idle_close_for_budget(budget_mb: u64) -> Option<Duration> {
    (budget_mb > 0 && budget_mb < 192).then_some(IDLE_CLOSE_WINZIG)
}

/// Abfragen über die ganze Historie einzeln hintereinander, danach die benutzten Verbindungen schließen: unter 384 MB
/// (Autarq 128 MB, Docker-Vorgabe 224 MB). An der Kopie der .60 fiel die Datenbank mit 224 MB sonst um (14.12.2026).
/// Jede solche Abfrage plant alle Blöcke und hält im PostgreSQL-Prozess 50–60 MB (1276 Blöcke); zwei zugleich sprengen die
/// 180-MB-Grenze des Autarq (docs/abweichungen/S13-autarq.md S13-A5). Größere Geräte laufen wie bisher parallel.
pub fn heavy_gate_for_budget(budget_mb: u64) -> bool {
    budget_mb > 0 && budget_mb < 384
}

/// Platz für eine schwere Abfrage. Beim Freigeben schließt er die inzwischen benutzten, wieder freien Verbindungen:
/// PostgreSQL behält den Speicher für geöffnete Chunks (30–60 MB) bis zum Ende der Verbindung.
struct HeavySlot {
    pool: deadpool_postgres::Pool,
    since: Instant,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl Drop for HeavySlot {
    fn drop(&mut self) {
        let held = self.since.elapsed();
        self.pool.retain(|_, m| m.last_used() > held);
    }
}

fn idle_expired(last_used: Duration, limit: Duration) -> bool {
    last_used >= limit
}

/// Aufräumen höchstens alle halbe Frist.
fn reap_due(now_ms: i64, last_ms: i64, limit: Duration) -> bool {
    now_ms - last_ms >= (limit.as_millis() / 2) as i64
}

/// Zugang aus `telemetry.database` (Node `createPool(config)`).
#[derive(Debug, Clone, PartialEq)]
pub struct DbConfig {
    pub host: String,
    pub port: u16,
    pub name: String,
    pub user: String,
    pub password: String,
    pub ssl: bool,
    /// `pool.max` ausdrücklich gesetzt (> 0).
    pub pool_max: Option<usize>,
}

impl DbConfig {
    /// Aus dem Objekt `telemetry.database` (fehlende Felder → Node-Vorgaben).
    pub fn from_json(db: &Value) -> Self {
        let s = |k: &str| db.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
        let port = db.get("port").and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|x| x.parse().ok()))).unwrap_or(5432);
        let ssl = match db.get("ssl") {
            None | Some(Value::Null) | Some(Value::Bool(false)) => false,
            Some(Value::String(x)) => !x.is_empty(),
            Some(_) => true,
        };
        Self {
            host: s("host").unwrap_or_else(|| "/var/run/postgresql".into()),
            port: u16::try_from(port).unwrap_or(5432),
            name: s("name").or_else(|| s("database")).unwrap_or_else(|| "dvhub".into()),
            user: s("user").unwrap_or_else(|| "dvhub".into()),
            password: db.get("password").and_then(Value::as_str).unwrap_or_default().to_string(),
            ssl,
            pool_max: db.pointer("/pool/max").and_then(Value::as_f64).filter(|x| *x > 0.0).map(|x| x as usize),
        }
    }

    /// Aus der wirksamen Konfig (`telemetry.database`).
    pub fn from_config(effective: &Value) -> Self {
        Self::from_json(effective.pointer("/telemetry/database").unwrap_or(&Value::Null))
    }

    /// Node `state.telemetry.dbPath`.
    pub fn db_path(&self, raw: &Value) -> String {
        let host = raw.get("host").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("localhost");
        let port = raw.get("port").map(|p| p.to_string().trim_matches('"').to_string()).unwrap_or_else(|| "5432".into());
        let name = raw.get("name").and_then(Value::as_str).filter(|x| !x.is_empty()).unwrap_or("dvhub");
        format!("postgresql://{host}:{port}/{name}")
    }

    fn pg_config(&self, application_name: &str) -> tokio_postgres::Config {
        let mut c = tokio_postgres::Config::new();
        c.host(&self.host).port(self.port).dbname(&self.name).user(&self.user).application_name(application_name);
        if !self.password.is_empty() {
            c.password(&self.password);
        }
        c.connect_timeout(Duration::from_secs(5));
        c
    }
}

/// Poolgröße: ausdrücklich gesetzt gewinnt, sonst Node-Regel nach DB-Budget, höchstens [`POOL_MAX_CAP`].
pub fn pool_size(cfg: &DbConfig, budget_mb: u64) -> usize {
    cfg.pool_max.unwrap_or_else(|| crate::db_tuning::db_pool_max(budget_mb).min(POOL_MAX_CAP))
}

/// So alt wird eine Verbindung höchstens: PostgreSQL merkt sich je Verbindung jede geöffnete Tabelle (bei Jahren an
/// Historie Hunderte Chunks, 30–60 MB) und gibt das erst beim Schließen frei.
pub const MAX_CONNECTION_AGE: Duration = Duration::from_secs(600);

/// Fehlerkennung „keine Verbindung bekommen“ (SQLSTATE-Klasse 08): Die Anweisung ist nicht gelaufen.
pub const NO_CONNECTION: &str = "08001";

/// Der Pool samt Zustand „Schema bereit“ (Node `telemetryReady`).
pub struct PgDb {
    pool: deadpool_postgres::Pool,
    ready: AtomicBool,
    large: Mutex<HashMap<String, Instant>>,
    pub config: DbConfig,
    idle_close: Option<Duration>,
    max_age: Duration,
    last_age_reap_ms: std::sync::atomic::AtomicI64,
    heavy: Option<Arc<tokio::sync::Semaphore>>,
    last_reap_ms: std::sync::atomic::AtomicI64,
    born: Instant,
}

impl PgDb {
    /// Pool anlegen (verbindet noch nicht – wie `new pg.Pool`).
    pub fn new(cfg: DbConfig, max_size: usize) -> DbResult<Arc<Self>> {
        if cfg.ssl {
            return Err(DbError::msg("telemetry.database.ssl wird nicht unterstützt (nur lokale Datenbank ohne TLS)"));
        }
        let mgr = deadpool_postgres::Manager::from_config(
            cfg.pg_config("dvhub"),
            tokio_postgres::NoTls,
            deadpool_postgres::ManagerConfig { recycling_method: deadpool_postgres::RecyclingMethod::Fast },
        );
        let pool = deadpool_postgres::Pool::builder(mgr)
            .max_size(max_size.max(1))
            .runtime(deadpool_postgres::Runtime::Tokio1)
            .wait_timeout(Some(Duration::from_secs(30)))
            .create_timeout(Some(Duration::from_secs(5)))
            .build()
            .map_err(|e| DbError::msg(e.to_string()))?;
        Ok(Arc::new(Self {
            pool,
            ready: AtomicBool::new(false),
            large: Mutex::new(HashMap::new()),
            config: cfg,
            idle_close: None,
            max_age: MAX_CONNECTION_AGE,
            last_age_reap_ms: std::sync::atomic::AtomicI64::new(0),
            heavy: None,
            last_reap_ms: std::sync::atomic::AtomicI64::new(0),
            born: Instant::now(),
        }))
    }

    /// Leerlauf-Verbindungen schließen (nur Kleinstgeräte, siehe [`idle_close_for_budget`]). Vor dem ersten Gebrauch setzen.
    pub fn with_idle_close(self: Arc<Self>, limit: Option<Duration>) -> Arc<Self> {
        match Arc::try_unwrap(self) {
            Ok(mut me) => {
                me.idle_close = limit;
                Arc::new(me)
            }
            Err(shared) => shared,
        }
    }

    /// Höchstalter einer Verbindung ([`MAX_CONNECTION_AGE`]). Vor dem ersten Gebrauch setzen.
    pub fn with_max_age(self: Arc<Self>, limit: Duration) -> Arc<Self> {
        match Arc::try_unwrap(self) {
            Ok(mut me) => {
                me.max_age = limit;
                Arc::new(me)
            }
            Err(shared) => shared,
        }
    }

    /// Nur ein Platz für Abfragen über die ganze Historie (Kleinstgeräte, [`heavy_gate_for_budget`]). Vor dem ersten Gebrauch setzen.
    pub fn with_heavy_gate(self: Arc<Self>, on: bool) -> Arc<Self> {
        match Arc::try_unwrap(self) {
            Ok(mut me) => {
                me.heavy = on.then(|| Arc::new(tokio::sync::Semaphore::new(1)));
                Arc::new(me)
            }
            Err(shared) => shared,
        }
    }

    /// Verbindungen, die schon [`Self::idle_close`] nichts getan haben, schließen (höchstens alle halbe Frist).
    fn reap_idle(&self) {
        let now = self.born.elapsed().as_millis() as i64;
        let last = self.last_age_reap_ms.load(Ordering::Relaxed);
        if reap_due(now, last, self.max_age)
            && self.last_age_reap_ms.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok()
        {
            self.pool.retain(|_, m| m.created.elapsed() < self.max_age);
        }
        let Some(limit) = self.idle_close else { return };
        let last = self.last_reap_ms.load(Ordering::Relaxed);
        if !reap_due(now, last, limit) || self.last_reap_ms.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        self.pool.retain(|_, m| !idle_expired(m.last_used(), limit));
    }

    async fn heavy_slot_inner(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        let sem = self.heavy.clone()?;
        let permit = sem.acquire_owned().await.ok()?;
        Some(Box::new(HeavySlot { pool: self.pool.clone(), since: Instant::now(), _permit: permit }))
    }

    pub fn set_ready(&self, ready: bool) {
        self.ready.store(ready, Ordering::SeqCst);
    }

    pub fn pool(&self) -> &deadpool_postgres::Pool {
        &self.pool
    }

    /// Eine Verbindung (für Transaktionen: alle Abfragen über dieselbe).
    pub async fn connect(&self) -> DbResult<PgConn> {
        self.reap_idle();
        self.pool.get().await.map(PgConn::new).map_err(|e| DbError::with_code(NO_CONNECTION, format!("keine Datenbankverbindung: {e}")))
    }

    fn note_large(&self, sql_text: &str, n: usize, took: Duration) {
        if n < LARGE_RESULT_ROWS {
            return;
        }
        let key: String = sql_text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(160).collect();
        let mut m = self.large.lock().unwrap_or_else(|p| p.into_inner());
        if m.get(&key).is_some_and(|t| t.elapsed() < Duration::from_secs(3600)) {
            return;
        }
        m.insert(key.clone(), Instant::now());
        tracing::warn!("[db] großes Ergebnis: {n} Zeilen in {} ms — {key}", took.as_millis());
    }

    /// Pool schließen (Node `pool.end()`).
    pub fn close(&self) {
        self.pool.close();
    }
}

#[async_trait]
impl Sql for PgDb {
    /// Wie `pool.query`: eine freie Verbindung, eine Anweisung.
    async fn query(&self, sql_text: &str, params: &[Value]) -> DbResult<Rows> {
        let started = Instant::now();
        let c = self.connect().await?;
        let r = Sql::query(&c, sql_text, params).await?;
        self.note_large(sql_text, r.rows.len(), started.elapsed());
        Ok(r)
    }
    async fn batch(&self, sql_text: &str) -> DbResult<()> {
        self.connect().await?.batch(sql_text).await
    }
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        self.heavy_slot_inner().await
    }
    fn heavy_one_at_a_time(&self) -> bool {
        self.heavy.is_some()
    }
}

#[async_trait]
impl Pool for PgDb {
    async fn connect_sql<'a>(&'a self) -> DbResult<Box<dyn Sql + 'a>> {
        Ok(Box::new(self.connect().await?))
    }
}

#[async_trait]
impl DbPort for PgDb {
    async fn conn(&self) -> PortResult<deadpool_postgres::Object> {
        self.reap_idle();
        self.pool.get().await.map_err(|e| PortError::Unavailable(e.to_string()))
    }
    fn ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst)
    }
    async fn heavy_slot(&self) -> Option<Box<dyn std::any::Any + Send + Sync>> {
        self.heavy_slot_inner().await
    }
    fn heavy_one_at_a_time(&self) -> bool {
        self.heavy.is_some()
    }
}

/// Verbindung beim Start prüfen, bei Fehlschlag mit wachsenden Pausen erneut (Node `connectWithRetry`). Liefert die
/// Zahl der Versuche; nach dem letzten den letzten Fehler. `on_retry(versuch, fehler, nächster_in_ms)`.
pub async fn connect_with_retry<F, S, Fut>(db: &dyn Sql, delays_ms: &[u64], mut sleep: S, mut on_retry: F) -> DbResult<u32>
where
    F: FnMut(u32, &str, u64),
    S: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut attempt: u32 = 1;
    loop {
        match db.query("SELECT 1", &[]).await {
            Ok(_) => return Ok(attempt),
            Err(e) => {
                let Some(&next) = delays_ms.get(attempt as usize - 1) else { return Err(e) };
                on_retry(attempt, &e.message, next);
                sleep(next).await;
                attempt += 1;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn zugang_wie_node() {
        let c = DbConfig::from_json(&json!({}));
        assert_eq!(
            (c.host.as_str(), c.port, c.name.as_str(), c.user.as_str(), c.password.as_str()),
            ("/var/run/postgresql", 5432, "dvhub", "dvhub", "")
        );
        let c = DbConfig::from_json(&json!({"host": "db", "port": "5433", "database": "x", "pool": {"max": 7}}));
        assert_eq!((c.host.as_str(), c.port, c.name.as_str(), c.pool_max), ("db", 5433, "x", Some(7)));
        assert_eq!(pool_size(&c, 100), 7);
        let c = DbConfig::from_json(&json!({"pool": {"max": 0}}));
        assert_eq!(pool_size(&c, 100), 3, "winzig → 3");
        assert_eq!(pool_size(&c, 4096), 3, "Node 5, gekappt auf 3 (A4)");
        assert_eq!(DbConfig::from_json(&json!({})).db_path(&json!({})), "postgresql://localhost:5432/dvhub");
        assert!(DbConfig::from_json(&json!({"ssl": true})).ssl);
        assert!(PgDb::new(DbConfig::from_json(&json!({"ssl": {"rejectUnauthorized": false}})), 1).is_err());
    }

    #[test]
    fn leerlauf_verbindungen_schliessen_nur_auf_kleinen_geraeten() {
        let lim = Duration::from_secs(20);
        assert!(idle_expired(Duration::from_secs(20), lim));
        assert!(!idle_expired(Duration::from_secs(19), lim));
        // Aufräumen höchstens alle halbe Frist
        assert!(reap_due(10_000, 0, lim));
        assert!(!reap_due(9_999, 0, lim));
        // nur „winzig“ (Budget < 192 MB) schließt; größere Geräte (EnergyLink) behalten ihre Verbindungen
        assert_eq!(idle_close_for_budget(128), Some(IDLE_CLOSE_WINZIG));
        assert_eq!(idle_close_for_budget(45), Some(IDLE_CLOSE_WINZIG));
        assert_eq!(idle_close_for_budget(192), None);
        assert_eq!(idle_close_for_budget(0), None, "Budget unbekannt = wie bisher");
        assert_eq!(idle_close_for_budget(4096), None);
    }

    #[test]
    fn historien_abfragen_einzeln_nur_auf_kleinen_geraeten() {
        assert!(heavy_gate_for_budget(128));
        assert!(heavy_gate_for_budget(224), "Docker-Vorgabe");
        assert!(!heavy_gate_for_budget(384) && !heavy_gate_for_budget(512), "größere Geräte bleiben parallel");
        assert!(!heavy_gate_for_budget(0));
        assert!(!heavy_gate_for_budget(4096));
    }

    #[tokio::test]
    async fn historien_platz_ist_einzeln_mit_gate_und_frei_ohne() {
        let cfg = DbConfig::from_config(&serde_json::json!({}));
        let klein = PgDb::new(cfg.clone(), 3).unwrap().with_heavy_gate(true);
        let a = klein.heavy_slot_inner().await;
        assert!(a.is_some());
        let zweiter = tokio::time::timeout(Duration::from_millis(100), klein.heavy_slot_inner()).await;
        assert!(zweiter.is_err(), "zweiter Platz muss warten, solange der erste gehalten wird");
        drop(a);
        assert!(tokio::time::timeout(Duration::from_millis(100), klein.heavy_slot_inner()).await.unwrap().is_some());
        let gross = PgDb::new(cfg, 5).unwrap();
        assert!(gross.heavy_slot_inner().await.is_none(), "ohne Gate kein Warten und kein Platz");
    }

    struct Flaky(AtomicU32, u32);
    #[async_trait]
    impl Sql for Flaky {
        async fn query(&self, _s: &str, _p: &[Value]) -> DbResult<Rows> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= self.1 { Err(DbError::msg(format!("weg {n}"))) } else { Ok(Rows::default()) }
        }
        async fn batch(&self, _s: &str) -> DbResult<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn wiederholt_mit_pausen() {
        let db = Flaky(AtomicU32::new(0), 2);
        let mut seen = Vec::new();
        let mut slept = Vec::new();
        let n = connect_with_retry(
            &db,
            &DB_CONNECT_RETRY_DELAYS_MS,
            |ms| {
                slept.push(ms);
                async {}
            },
            |a, e, next| seen.push((a, e.to_string(), next)),
        )
        .await;
        assert_eq!(n, Ok(3));
        assert_eq!(slept, vec![5_000, 10_000]);
        assert_eq!(seen[1], (2, "weg 2".to_string(), 10_000));
        let db = Flaky(AtomicU32::new(0), 99);
        let r = connect_with_retry(&db, &[1, 2], |_| async {}, |_, _, _| {}).await;
        assert_eq!(r.map_err(|e| e.message), Err("weg 3".to_string()), "nach dem letzten Versuch der letzte Fehler");
    }

    /// `pool_timeout` erkennt die Wartezeit am Text von deadpool: Ändert ein Update den Text, fällt es hier auf.
    #[tokio::test]
    async fn text_der_abgelaufenen_wartezeit_wird_erkannt() {
        // Nimmt an und antwortet nie, wie eine völlig überlastete Datenbank.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = DbConfig::from_json(&json!({"host": "127.0.0.1", "port": l.local_addr().unwrap().port()}));
        let db = PgDb::new(cfg, 1).unwrap();
        let Err(e) = db.connect().await else { panic!("verbunden?") };
        assert!(crate::sql::pool_timeout(&e.message), "{e}");
        assert_eq!(e.code.as_deref(), Some(NO_CONNECTION));
        assert!(crate::sql::pool_timeout(&deadpool_postgres::PoolError::Timeout(deadpool_postgres::TimeoutType::Wait).to_string()));
    }
}
