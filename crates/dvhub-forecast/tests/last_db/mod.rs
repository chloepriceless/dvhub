//! Lastprognose gegen eine echte Datenbank: je Test eine eigene, Tabelle wie `ensure-pg-schema.sql`.
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)] // Testhilfe

use async_trait::async_trait;
use dvhub_forecast::env::{DbFn, Env, SharedState, initial_forecast_state};
use dvhub_forecast::forecast_store::ForecastStore;
use dvhub_forecast::load_forecast::LoadForecast;
use dvhub_forecast::sql::{DbError, DbResult, Rows, Sql, client_query};
use dvhub_types::zones;
use serde_json::Value;
use std::sync::{Arc, Mutex};

pub const TAG: i64 = 86_400_000;
const VIERTEL: i64 = 900_000;

pub fn ms(s: &str) -> i64 {
    dvhub_types::jsdate::date_parse(s).unwrap()
}

/// Wochentag in Ortszeit (0 = Sonntag wie `EXTRACT(DOW …)`).
pub fn dow(t: i64, tz: &str) -> i64 {
    ((t + zones::offset_ms(t, tz)).div_euclid(TAG) + 4).rem_euclid(7)
}

pub fn stunde(t: i64, tz: &str) -> i64 {
    zones::local_minute_of_day(t, tz) / 60
}

struct ClientSql(tokio_postgres::Client);
#[async_trait]
impl Sql for ClientSql {
    async fn query(&self, sql: &str, params: &[Value]) -> DbResult<Rows> {
        client_query(&self.0, sql, params).await
    }
    async fn batch(&self, sql: &str) -> DbResult<()> {
        self.0.batch_execute(sql).await.map_err(DbError::from)
    }
}

async fn connect(spec: &str) -> tokio_postgres::Client {
    let (c, conn) = tokio_postgres::connect(spec, tokio_postgres::NoTls).await.expect("Datenbank");
    tokio::spawn(conn);
    c
}

/// `scripts/in-builder.sh` nennt die Datenbank `db=`, die Bibliothek erwartet `dbname=`.
fn libpq(spec: &str, db: &str) -> String {
    let rest: Vec<&str> = spec.split_whitespace().filter(|p| !p.starts_with("db=") && !p.starts_with("dbname=")).collect();
    format!("{} dbname={db}", rest.join(" "))
}

pub struct Db(Arc<ClientSql>);

impl Db {
    /// Anlage, die schon lange mit 1.1.1 läuft (die bereinigte Reihe gilt durchgehend).
    pub async fn neu(name: &str) -> Option<Self> {
        let db = Self::roh(name).await?;
        db.prognose(serde_json::json!({}), 0).await;
        Some(db)
    }

    /// Datenbank vor dem ersten Start.
    pub async fn roh(name: &str) -> Option<Self> {
        let Ok(spec) = std::env::var("DVHUB_P12_WEGWERF") else {
            assert!(std::env::var("DVHUB_WEGWERF").is_err(), "Bau-Container ohne Datenbank");
            eprintln!("ÜBERSPRUNGEN {name}: DVHUB_P12_WEGWERF fehlt");
            return None;
        };
        let admin = connect(&libpq(&spec, "postgres")).await;
        admin.batch_execute(&format!("DROP DATABASE IF EXISTS last_{name} WITH (FORCE)")).await.unwrap();
        admin.batch_execute(&format!("CREATE DATABASE last_{name}")).await.unwrap();
        // Angaben wie `host=… port=5432 db=postgres user=postgres`: nur Rechner, Port und Nutzer übernehmen.
        let c = connect(&libpq(&spec, &format!("last_{name}"))).await;
        c.batch_execute(
            "SET TIME ZONE 'UTC'; CREATE TABLE energy_slots_15m (id BIGSERIAL PRIMARY KEY, slot_start_utc TIMESTAMPTZ NOT NULL, series_key TEXT NOT NULL, \
             source_kind TEXT NOT NULL, quality TEXT NOT NULL DEFAULT 'ok', value_num DOUBLE PRECISION, unit TEXT, \
             UNIQUE(slot_start_utc, series_key, source_kind))",
        )
        .await
        .unwrap();
        eprintln!("Datenbank last_{name} angelegt");
        Some(Self(Arc::new(ClientSql(c))))
    }

    /// Viertelstunden `[von, bis)` mit Leistung in W füllen.
    pub async fn fuellen(&self, series: &str, source: &str, von: i64, bis: i64, f: impl Fn(i64) -> Option<f64>) {
        let mut werte = Vec::new();
        let mut t = von.div_euclid(VIERTEL) * VIERTEL;
        while t < bis {
            if let Some(w) = f(t) {
                werte.push(format!("(to_timestamp({}), '{series}', '{source}', {}::float8, 'kWh')", t / 1000, w / 4000.0));
            }
            t += VIERTEL;
        }
        for teil in werte.chunks(1000) {
            self.0
                .batch(&format!(
                    "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, value_num, unit) VALUES {}",
                    teil.join(",")
                ))
                .await
                .unwrap();
        }
    }

    /// Ein Lauf der Lastprognose: `(Zeit, W, Konfidenz)` je Slot.
    pub async fn prognose(&self, cfg: Value, now: i64) -> Vec<(i64, f64, f64)> {
        let env = Env { get_cfg: Arc::new(move || cfg.clone()), ..Env::fixed(Value::Null, now) };
        let store = Arc::new(ForecastStore::new(env.clone()));
        store.ensure_schema(self.0.clone()).await.unwrap();
        store.mark_load_separation().await.unwrap();
        let state: SharedState = Arc::new(Mutex::new(initial_forecast_state(1024)));
        let d = self.0.clone();
        let dbf: DbFn = Arc::new(move || Some(d.clone() as Arc<dyn Sql>));
        LoadForecast::new(env, dbf, store, Arc::clone(&state), Arc::new(|| {}), None, None).run_forecast().await.unwrap();
        let st = state.lock().unwrap()["load"]["data"].clone();
        st.as_array()
            .unwrap()
            .iter()
            .map(|s| (ms(s["ts_utc"].as_str().unwrap()), s["power_w"].as_f64().unwrap(), s["confidence"].as_f64().unwrap()))
            .collect()
    }
}
