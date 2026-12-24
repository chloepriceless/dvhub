//! Schreibmenge der Monatsablage an einer echten Datenbank (`DVHUB_P12_WEGWERF`): Ein abgelegter Monat wird nur neu
//! geschrieben, wenn sich seine Daten geändert haben. Ein Trigger in der Testdatenbank zählt jede geschriebene Zeile.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_core::{Ctx, FakeClock, Paths};
use dvhub_history::pg::Sql;
use dvhub_history::routes::HistoryPackage;
use dvhub_prices::fetch::{FetchError, ScriptedFetch};
use dvhub_prices::runtime::{PricesRuntime, install_ports};
use dvhub_store::db_client::{DbConfig, PgDb};
use dvhub_store::live_minutes::NoPackCodec;
use dvhub_store::price_store_pg::PgPriceStore;
use dvhub_store::service::StoreRuntime;
use dvhub_store::telemetry_store_pg::{SlotWrite, Store, ensure_pg_schema, insert_energy_slots, run_pending_migrations};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const HEUTE: &str = "2026-06-15T10:00:00Z";
const MORGEN: &str = "2026-06-16T10:00:00Z";
const IM_APRIL: &str = "2026-04-15T11:00:00Z";

fn ms(ts: &str) -> i64 {
    dvhub_history::pg::parse_iso_ms(ts).unwrap()
}

/// Netzbezug einer Viertelstunde über den Schreibweg des Betriebs (gleicher Wert: kein Schreiben).
async fn schreibe(db: &PgDb, zeiten: impl Iterator<Item = i64>, kwh: f64) {
    let werte: Vec<SlotWrite> = zeiten
        .map(|t| SlotWrite {
            slot_start_ms: t,
            series_key: "grid_import_w".into(),
            source_kind: "local_live",
            quality: "raw_derived".into(),
            value_num: kwh,
            meta: None,
            replace: true,
        })
        .collect();
    insert_energy_slots(db, &werte).await.unwrap();
}

/// Frische Datenbank mit Werten von März bis Mai 2026 (alle sechs Stunden) und Schreibzähler an der Ablage.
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
    db.batch(
        "CREATE TABLE geschrieben (schluessel text);
         CREATE FUNCTION zaehlen() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO geschrieben VALUES (COALESCE(NEW.cache_key, OLD.cache_key)); RETURN NULL; END $$;
         CREATE TRIGGER zaehlen AFTER INSERT OR UPDATE OR DELETE ON history_summary_cache FOR EACH ROW EXECUTE FUNCTION zaehlen();",
    )
    .await
    .unwrap();
    schreibe(&db, (0..92 * 4).map(|i| ms("2026-03-01T05:00:00Z") + i * 6 * 3_600_000), 0.2).await;
    db
}

/// Seit dem letzten Aufruf in die Ablage geschriebene Zeilen als „Ansicht Monat“.
async fn geschrieben(db: &PgDb) -> Vec<String> {
    let sql = "WITH g AS (DELETE FROM geschrieben RETURNING schluessel)
               SELECT split_part(schluessel, '|', 2) || ' ' || split_part(schluessel, '|', 4) AS k FROM g ORDER BY k";
    db.query(sql, &[]).await.unwrap().rows.iter().map(|r| r["k"].as_str().unwrap().to_string()).collect()
}

/// Frisch gestartetes DVhub: Verbindungen und Daten bleiben, Uhr, Merkspeicher und Laufzeit sind neu.
fn starte(db: &Arc<PgDb>, jetzt: &str) -> (Arc<HistoryPackage>, Arc<PricesRuntime>) {
    let jetzt = ms(jetzt);
    let dir = std::env::temp_dir().join(format!("dvhub-monatsablage-{}", std::process::id()));
    let mut lc = dvhub_core::empty_config(dir.join("config.json"));
    lc.effective_config =
        json!({ "telemetry": { "enabled": true }, "userEnergyPricing": { "mode": "fixed", "fixedGrossImportCtKwh": 30.0 } });
    let mut ctx = Ctx::for_tests(lc, Arc::new(FakeClock::new(jetzt)), Paths::for_tests(dir));
    ctx.db = Some(db.clone() as dvhub_core::Db);
    let rt = StoreRuntime::new(Some(db.clone()));
    let _ = rt.store.set(Arc::new(Store::new(db.clone(), Arc::new(NoPackCodec), false, Arc::new(move || jetzt), 14.0)));
    let ablage = Arc::new(PgPriceStore(rt));
    ctx.ports.price_store.install(ablage.clone());
    ctx.ports.market_value_store.install(ablage);
    let no_net = Arc::new(ScriptedFetch::new(|r, _| Err(FetchError::Network(format!("kein Netz: {}", r.url)))));
    let prt = Arc::new(PricesRuntime::new(&ctx, no_net, None));
    install_ports(&ctx, &prt);
    (HistoryPackage::new(&ctx), prt)
}

/// Jeden abgeschlossenen Monat und das Jahr öffnen; liefert den Netzbezug je Ansicht.
async fn alles_oeffnen(dvhub: &HistoryPackage) -> Vec<f64> {
    let mut bezug = Vec::new();
    for (view, date) in [("month", "2026-03-01"), ("month", "2026-04-01"), ("month", "2026-05-01"), ("year", "2026-01-01")] {
        let r = dvhub.api.get_summary(json!({ "view": view, "date": date }).as_object().unwrap()).await;
        assert_eq!(r.status, 200, "{view} {date}: {}", r.body);
        bezug.push(r.body["kpis"]["importKwh"].as_f64().unwrap());
    }
    bezug
}

/// Abgeschlossene Monate zweimal geöffnet: Geschrieben wird nur beim ersten Mal, auch nach einem Neustart am nächsten Tag.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn erneutes_oeffnen_schreibt_nichts() {
    let db = datenbank("p12_ablage_erneut").await;
    let (dvhub, _preise) = starte(&db, HEUTE);
    let erst = alles_oeffnen(&dvhub).await;
    let jeder_monat_einmal = ["month 2026-03", "month 2026-04", "month 2026-05", "year 2026-03", "year 2026-04", "year 2026-05"];
    assert_eq!(geschrieben(&db).await, jeder_monat_einmal, "erstes Öffnen");
    assert_eq!(alles_oeffnen(&dvhub).await, erst);
    assert_eq!(geschrieben(&db).await, [""; 0], "zweites Öffnen");
    let (dvhub, _preise) = starte(&db, MORGEN);
    assert_eq!(alles_oeffnen(&dvhub).await, erst);
    assert_eq!(geschrieben(&db).await, [""; 0], "nach Neustart am nächsten Tag");
}

/// Eine Viertelstunde im April geändert: Von den Monaten wird genau der April neu geschrieben. In der Jahresansicht
/// enthält jeder Eintrag die Summen seit Jahresbeginn, dort folgt deshalb der Mai; der März bleibt unberührt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn geaenderte_viertelstunde_schreibt_nur_ihren_monat() {
    let db = datenbank("p12_ablage_geaendert").await;
    let erst = alles_oeffnen(&starte(&db, HEUTE).0).await;
    geschrieben(&db).await;
    // Derselbe Wert noch einmal, z. B. aus einem wiederholten Import, ist keine Änderung.
    schreibe(&db, [ms(IM_APRIL)].into_iter(), 0.2).await;
    assert_eq!(alles_oeffnen(&starte(&db, HEUTE).0).await, erst);
    assert_eq!(geschrieben(&db).await, [""; 0], "gleicher Wert");
    schreibe(&db, [ms(IM_APRIL)].into_iter(), 1.2).await;
    let neu = alles_oeffnen(&starte(&db, HEUTE).0).await;
    let mehr: Vec<i64> = neu.iter().zip(&erst).map(|(n, e)| (n - e).round() as i64).collect();
    assert_eq!(mehr, [0, 1, 0, 1], "März, April, Mai, Jahr: {erst:?} → {neu:?}");
    assert_eq!(geschrieben(&db).await, ["month 2026-04", "year 2026-04", "year 2026-05"], "geänderter Wert");
}
