//! V-DB P1: Wiederherstellung und Aufräumen mit echten Programmen (pg_dump/pg_restore/psql) gegen die Wegwerf-Datenbank.
//! Nur mit `DVHUB_TEST_PG=host:port:pw` UND `DVHUB_TEST_PG_BIN=<Ordner mit pg_dump, pg_restore, psql>`, sonst übersprungen.

#![allow(clippy::unwrap_used)]

use dvhub_core::service::Service;
use dvhub_store::db_backup::{PgRuntime, SysRunner, cleanup_restore_leftovers, dump_to_file, run_db_restore};
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::service::{StoreRuntime, StoreService, open_db};
use dvhub_store::sql::Sql;
use dvhub_types::telemetry::{LiveSample, SampleSource};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Env {
    host: String,
    port: u16,
    pw: String,
    rt: PgRuntime,
}

fn env() -> Option<Env> {
    let v = std::env::var("DVHUB_TEST_PG").ok()?;
    let bin = std::env::var("DVHUB_TEST_PG_BIN").ok()?;
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next()?.to_string(), p.next()?.parse().ok()?, p.next()?.to_string());
    let rt = PgRuntime { direct: true, bin_dir: bin, admin_user: "postgres".into(), admin_password: pw.clone(), ..Default::default() };
    Some(Env { host, port, pw, rt })
}

fn db(e: &Env, name: &str) -> Arc<PgDb> {
    PgDb::new(
        DbConfig {
            host: e.host.clone(),
            port: e.port,
            name: name.into(),
            user: "postgres".into(),
            password: e.pw.clone(),
            ssl: false,
            pool_max: Some(2),
        },
        2,
    )
    .unwrap()
}

fn dbj(e: &Env, name: &str) -> Value {
    json!({"host": e.host, "port": e.port, "name": name, "user": "postgres", "password": e.pw})
}

async fn names(admin: &PgDb) -> Vec<String> {
    admin
        .query("SELECT datname FROM pg_database", &[])
        .await
        .unwrap()
        .rows
        .iter()
        .filter_map(|r| r["datname"].as_str().map(str::to_string))
        .collect()
}

async fn count(d: &PgDb) -> i64 {
    d.query("SELECT count(*)::int AS n FROM messwerte", &[]).await.unwrap().rows[0]["n"].as_i64().unwrap()
}

#[tokio::test]
async fn wiederherstellung_erfolg_und_abgeschnittener_dump() {
    let Some(e) = env() else { return };
    let admin = db(&e, "postgres");
    let main = "vdb_rs_main";
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {main}")).await.unwrap();
    let d = db(&e, main);
    d.batch("CREATE EXTENSION IF NOT EXISTS timescaledb").await.unwrap();
    d.batch("CREATE TABLE messwerte (ts timestamptz NOT NULL, v double precision)").await.unwrap();
    d.batch("SELECT create_hypertable('messwerte', 'ts')").await.unwrap();
    d.batch("INSERT INTO messwerte SELECT now() - g * interval '1 hour', g FROM generate_series(1, 100) g").await.unwrap();
    let file = std::env::temp_dir().join(format!("vdb-restore-{}.dump", std::process::id()));
    let f = file.to_string_lossy().to_string();
    let r = dump_to_file("full", &dbj(&e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    // Zustand nach dem Dump ändern: nur eine echte Wiederherstellung bringt die 100 Zeilen zurück.
    d.batch("DELETE FROM messwerte WHERE v > 10").await.unwrap();
    assert_eq!(count(&d).await, 10);
    d.close();

    // 1) Erfolg. Währenddessen gibt es die Hauptdatenbank in jedem Augenblick: Fällt der Strom aus, gilt die alte oder die neue. Vorher
    // fehlte sie zwischen den Umbenennungen, das Startskript legte dann eine leere an.
    let (ziel, da) = (dbj(&e, main), "SELECT count(*)::text AS n FROM pg_database WHERE datname = 'vdb_rs_main'");
    let mut lauf = std::pin::pin!(run_db_restore(&ziel, &f, &e.rt, &SysRunner));
    let (mut geprueft, mut ohne) = (0, 0);
    let r = loop {
        tokio::select! {
            r = &mut lauf => break r,
            n = text(&admin, da) => { geprueft += 1; ohne += usize::from(n != "1"); }
        }
    };
    assert_eq!(r["ok"], json!(true), "{r}");
    assert_eq!(ohne, 0, "ohne Hauptdatenbank: {ohne} von {geprueft} Blicken");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 100, "Daten aus dem Dump");
    let n = names(&admin).await;
    assert!(!n.iter().any(|x| x.starts_with("vdb_rs_main_")), "keine Reste: {n:?}");
    d.batch("DELETE FROM messwerte WHERE v > 20").await.unwrap();
    assert_eq!(count(&d).await, 20);
    d.close();

    // 2) abgeschnittener Dump: Inhaltsverzeichnis lesbar, Daten fehlen
    let bytes = std::fs::read(&file).unwrap();
    std::fs::write(&file, &bytes[..bytes.len() * 6 / 10]).unwrap();
    let r = run_db_restore(&dbj(&e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(false), "{r}");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 20, "bisherige Datenbank unverändert");
    let n = names(&admin).await;
    assert!(!n.iter().any(|x| x.starts_with("vdb_rs_main_")), "keine Reste: {n:?}");
    d.close();

    // 3) Aufräumen: Reste neben vorhandener Hauptdatenbank
    admin.batch("CREATE DATABASE vdb_rs_main_restore_5").await.unwrap();
    admin.batch("CREATE DATABASE vdb_rs_main_vor_restore_4").await.unwrap();
    for n in ["vdb_rs_main_restore_5", "vdb_rs_main_vor_restore_4"] {
        admin.batch(&format!("COMMENT ON DATABASE {n} IS 'dvhub-restore:{main}'")).await.unwrap();
    }
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["dropped"].as_array().unwrap().len(), 2, "{c}");
    assert!(!names(&admin).await.iter().any(|x| x.starts_with("vdb_rs_main_")));
    // 4) Hauptdatenbank fehlt, beiseite gelegte da → zurückbenannt
    admin.batch(&format!("ALTER DATABASE {main} RENAME TO vdb_rs_main_vor_restore_7")).await.unwrap();
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["restored"], json!("vdb_rs_main_vor_restore_7"), "{c}");
    assert!(names(&admin).await.contains(&main.to_string()));
    // 5) Strom weg beim Umschalten, danach legt das Startskript eine LEERE Hauptdatenbank an: die beiseite gelegte kommt zurück
    admin.batch(&format!("ALTER DATABASE {main} RENAME TO vdb_rs_main_vor_restore_8")).await.unwrap();
    admin.batch(&format!("COMMENT ON DATABASE vdb_rs_main_vor_restore_8 IS 'dvhub-restore:{main}'")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {main}")).await.unwrap();
    let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
    assert_eq!(c["restored"], json!("vdb_rs_main_vor_restore_8"), "{c}");
    let d = db(&e, main);
    assert_eq!(count(&d).await, 20, "die Daten sind wieder da");
    d.close();
    assert!(!names(&admin).await.iter().any(|x| x.starts_with("vdb_rs_main_")));
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    let _ = std::fs::remove_file(&file);
}

async fn text(d: &PgDb, sql: &str) -> String {
    let r = d.query(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {}", e.message));
    r.rows[0].values().next().map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string)).unwrap_or_default()
}

fn probe() -> LiveSample {
    let ts_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    LiveSample {
        series: "grid_import_w".into(),
        ts_ms,
        mono: Instant::now(),
        value: Some(3600.0),
        unit: Some("W".into()),
        source: SampleSource::LocalPoll,
        stale: false,
    }
}

const SLOTS: &str = "SELECT count(*)::text || ' Zeilen, ' || (SELECT count(*) FROM pg_indexes WHERE tablename = 'energy_slots_15m')
    || ' Indizes, Summe ' || coalesce(sum(value_num), 0)::bigint FROM energy_slots_15m WHERE slot_start_utc < '2026-06-01'";
const MINUTEN: &str = "SELECT count(*)::text FROM timeseries_samples_1m";

/// QUER-11/T8-1: Ein gescheiterter Restore der 15-Minuten-Werte lässt den alten Stand stehen, und die Aufzeichnung läuft
/// weiter. Mit laufendem Dienst, echten Programmen und vollem Schema samt Migrationen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn viertelstunden_restore_ganz_oder_gar_nicht() {
    let Some(e) = env() else {
        eprintln!("DVHUB_TEST_PG/DVHUB_TEST_PG_BIN fehlt – ÜBERSPRUNGEN");
        return;
    };
    for timescale in [false, true] {
        viertelstunden_restore(&e, timescale).await;
    }
}

async fn viertelstunden_restore(e: &Env, timescale: bool) {
    let admin = db(e, "postgres");
    let main = "vdb_rs_slots";
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    admin.batch(&format!("CREATE DATABASE {main} TEMPLATE template0")).await.unwrap();
    if timescale {
        let d = db(e, main);
        d.batch("CREATE EXTENSION timescaledb").await.unwrap();
        d.close();
    }
    let mut conn = dbj(e, main);
    conn["timescaledb"] = json!(timescale);
    conn["pool"] = json!({"max": 3});
    let cfg = json!({"telemetry": {"enabled": true, "database": conn}});
    let mut lc = dvhub_core::empty_config("/x/config.json");
    lc.effective_config = cfg.clone();
    let paths = dvhub_core::Paths::for_tests(std::env::temp_dir().join("dvhub-vdb-slots"));
    let ctx = dvhub_core::Ctx::for_tests(lc, Arc::new(dvhub_core::SystemClock), paths);
    let rt = StoreRuntime::new(open_db(&cfg));
    let svc = StoreService::new(rt.clone());
    svc.clone().start(ctx.clone()).await.unwrap();
    rt.wait_init(Duration::from_secs(60)).await;
    let d = db(e, main);
    d.batch(
        "INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, meta_json)
         SELECT '2025-01-01Z'::timestamptz + g * interval '15 min', 'grid_import_w', 'local_live', 'raw', 1, to_jsonb(md5(random()::text))
           FROM generate_series(1, 35000) g",
    )
    .await
    .unwrap();
    let file = std::env::temp_dir().join(format!("vdb-slots-{}.dump", std::process::id()));
    let f = file.to_string_lossy().to_string();
    let r = dump_to_file("energy15m", &dbj(e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let heil = std::fs::read(&file).unwrap();
    // Stand nach der Sicherung, erkennbar an der Summe.
    d.batch("UPDATE energy_slots_15m SET value_num = 2").await.unwrap();
    let vorher = text(&d, SLOTS).await;
    assert!(vorher.starts_with("35000 Zeilen") && vorher.ends_with("Summe 70000"), "{vorher}");

    let mut kipp = heil.clone();
    let mitte = kipp.len() / 2;
    for b in &mut kipp[mitte..mitte + 64] {
        *b ^= 0xff;
    }
    let ab = |n: usize| heil[..n].to_vec();
    for (was, inhalt) in [("60 %", ab(heil.len() * 6 / 10)), ("letzte 200 Byte fehlen", ab(heil.len() - 200)), ("Bytes gekippt", kipp)] {
        std::fs::write(&file, inhalt).unwrap();
        let r = run_db_restore(&dbj(e, main), &f, &e.rt, &SysRunner).await;
        eprintln!("{was}: {r}");
        assert_eq!(r["ok"], json!(false), "{was}: {r}");
        assert_eq!(text(&d, SLOTS).await, vorher, "{was}: alter Stand");
        assert!(r["stderr"].as_str().unwrap().contains("bisherige"), "{was}: {r}");
    }
    // Heile Datei, aber die Datenbank lässt das Ersetzen nicht zu (abhängige Sicht): ebenfalls unverändert.
    std::fs::write(&file, &heil).unwrap();
    d.batch("CREATE VIEW eigene_sicht AS SELECT * FROM energy_slots_15m").await.unwrap();
    let r = run_db_restore(&dbj(e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(false), "{r}");
    assert_eq!(text(&d, SLOTS).await, vorher, "Sicht: alter Stand");
    d.batch("DROP VIEW eigene_sicht").await.unwrap();

    // Die Aufzeichnung läuft weiter.
    let minuten = text(&d, MINUTEN).await;
    assert_eq!(minuten, "0");
    ctx.ports.telemetry_sink.get().push_polled(&[probe()], 1.0);
    svc.stop().await;
    assert_eq!(text(&d, MINUTEN).await, "1", "Messwert nach gescheitertem Restore gespeichert");

    // Heile Datei: der gesicherte Stand ist zurück, samt Schlüsseln, und wieder beschreibbar.
    let r = run_db_restore(&dbj(e, main), &f, &e.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let nachher = text(&d, SLOTS).await;
    eprintln!("TimescaleDB={timescale}: vorher {vorher}; nach heilem Restore {nachher}");
    assert_eq!(nachher, vorher.replace("Summe 70000", "Summe 35000"));
    if !timescale {
        // Volle Sicherung ohne TimescaleDB nimmt denselben Weg.
        let r = dump_to_file("full", &dbj(e, main), &f, &e.rt, &SysRunner).await;
        assert_eq!(r["ok"], json!(true), "{r}");
        d.batch("DELETE FROM energy_slots_15m").await.unwrap();
        let r = run_db_restore(&dbj(e, main), &f, &e.rt, &SysRunner).await;
        assert_eq!(r["ok"], json!(true), "voll: {r}");
        assert_eq!(text(&d, SLOTS).await, nachher, "voll");
    }
    d.close();
    admin.batch(&format!("DROP DATABASE IF EXISTS {main} WITH (FORCE)")).await.unwrap();
    let _ = std::fs::remove_file(&file);
}

/// Eine Datenbank, zu der die Sicherung nicht passt (PostgreSQL 16 mit Programmen von 17; TimescaleDB fehlt): verständliche
/// Meldung, die bisherigen Daten bleiben. Ziel in `DVHUB_TEST_PG16=host:port:pw` (ohne TimescaleDB).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_gegen_postgresql_16_meldet_verstaendlich() {
    let (Some(e17), Ok(v)) = (env(), std::env::var("DVHUB_TEST_PG16")) else {
        eprintln!("DVHUB_TEST_PG/DVHUB_TEST_PG_BIN/DVHUB_TEST_PG16 fehlt – ÜBERSPRUNGEN");
        return;
    };
    let mut p = v.splitn(3, ':');
    let (host, port, pw) = (p.next().unwrap().to_string(), p.next().unwrap().parse().unwrap(), p.next().unwrap().to_string());
    let rt = PgRuntime {
        direct: true,
        bin_dir: e17.rt.bin_dir.clone(),
        admin_user: "postgres".into(),
        admin_password: pw.clone(),
        ..Default::default()
    };
    let e16 = Env { host, port, pw, rt };
    let name = "vdb_rs_pg16";
    for e in [&e16, &e17] {
        let admin = db(e, "postgres");
        admin.batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
        admin.batch(&format!("CREATE DATABASE {name} TEMPLATE template0")).await.unwrap();
        admin.close();
    }
    let (d16, d17) = (db(&e16, name), db(&e17, name));
    d17.batch("CREATE EXTENSION timescaledb").await.unwrap();
    for d in [&d16, &d17] {
        d.batch("CREATE TABLE energy_slots_15m (id int PRIMARY KEY, v int); INSERT INTO energy_slots_15m SELECT g, g FROM generate_series(1, 500) g").await.unwrap();
    }
    let f = std::env::temp_dir().join(format!("vdb-pg16-{}.dump", std::process::id())).to_string_lossy().to_string();
    let r = dump_to_file("energy15m", &dbj(&e16, name), &f, &e16.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    d16.batch("UPDATE energy_slots_15m SET v = 0").await.unwrap();
    let r = run_db_restore(&dbj(&e16, name), &f, &e16.rt, &SysRunner).await;
    let t = r["stderr"].as_str().unwrap().to_string();
    eprintln!("PG16: {t}");
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(t.starts_with("Die Programme zum Wiederherstellen sind neuer als die Datenbank") && t.contains("bisherige"), "{t}");
    assert_eq!(text(&d16, "SELECT sum(v)::text FROM energy_slots_15m").await, "0");
    // Volle TimescaleDB-Sicherung auf einem Server ohne die Erweiterung.
    let r = dump_to_file("full", &dbj(&e17, name), &f, &e17.rt, &SysRunner).await;
    assert_eq!(r["ok"], json!(true), "{r}");
    let r = run_db_restore(&dbj(&e16, name), &f, &e16.rt, &SysRunner).await;
    let t = r["stderr"].as_str().unwrap().to_string();
    eprintln!("ohne TimescaleDB: {t}");
    assert_eq!(r["ok"], json!(false), "{r}");
    assert!(t.starts_with("Auf dem Datenbank-Server fehlt die Erweiterung TimescaleDB") && t.contains("bisherige"), "{t}");
    assert_eq!(text(&d16, "SELECT sum(v)::text FROM energy_slots_15m").await, "0");
    d16.close();
    d17.close();
    for e in [&e16, &e17] {
        db(e, "postgres").batch(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)")).await.unwrap();
    }
    let _ = std::fs::remove_file(&f);
}

/// QUER-12: Eine von Hand angelegte Kopie mit passendem Namen bleibt beim Start stehen und wird genannt; auch eine leere
/// Hauptdatenbank wird ihretwegen nicht ersetzt.
#[tokio::test]
async fn fremde_kopie_bleibt_beim_start_stehen() {
    let Some(e) = env() else {
        eprintln!("DVHUB_TEST_PG/DVHUB_TEST_PG_BIN fehlt – ÜBERSPRUNGEN");
        return;
    };
    let admin = db(&e, "postgres");
    let (main, kopie, alt) = ("vdb_rs_fremd", "vdb_rs_fremd_restore_20261221", "vdb_rs_fremd_vor_restore_20261220");
    for n in [main, kopie, alt] {
        admin.batch(&format!("DROP DATABASE IF EXISTS {n} WITH (FORCE)")).await.unwrap();
        admin.batch(&format!("CREATE DATABASE {n}")).await.unwrap();
    }
    let k = db(&e, kopie);
    k.batch("CREATE TABLE sicherung (x int); INSERT INTO sicherung VALUES (1)").await.unwrap();
    k.close();
    for leer in [true, false] {
        if !leer {
            let m = db(&e, main);
            m.batch("CREATE TABLE a (x int)").await.unwrap();
            m.close();
        }
        let c = cleanup_restore_leftovers(&dbj(&e, main), &e.rt, &SysRunner).await;
        eprintln!("leer={leer}: {c}");
        assert_eq!((c["dropped"].clone(), c["restored"].clone()), (json!([]), Value::Null), "{c}");
        assert_eq!(c["kept"], json!([kopie, alt]), "{c}");
        let n = names(&admin).await;
        assert!([main, kopie, alt].iter().all(|x| n.contains(&(*x).to_string())), "{n:?}");
    }
    for n in [main, kopie, alt] {
        admin.batch(&format!("DROP DATABASE IF EXISTS {n} WITH (FORCE)")).await.unwrap();
    }
}
