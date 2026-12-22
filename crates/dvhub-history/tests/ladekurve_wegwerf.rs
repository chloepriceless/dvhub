//! Ladekurven-Abfragen gegen eine eigene Wegwerf-Datenbank (`DVHUB_P12_WEGWERF`), Codex Sammel 20.12.:
//! offene Tage (vorläufige Tageswerte zählen nicht als fertig) und Probenfilter (kleine Wechselrichter, abgeleitete Last).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::efficiency_charger::{ChargerEfficiencyDaily, charger_efficiency_sql, missing_charger_days_sql};
use dvhub_history::efficiency_daily::{EFFICIENCY_BIN_EDGES, EFFICIENCY_SERIES_KEYS};
use dvhub_history::pg::{PortDb, Sql};
use dvhub_store::db_client::{DbConfig, PgDb};
use serde_json::{Map, Value, json};

async fn port(name: &str) -> PortDb {
    let spec = std::env::var("DVHUB_P12_WEGWERF").expect("DVHUB_P12_WEGWERF fehlt");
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
    PortDb(PgDb::new(DbConfig::from_json(&Value::Object(o)), 2).unwrap())
}

const TABLE: &str =
    "CREATE TABLE charger_efficiency_bins_daily (day date NOT NULL, bin smallint NOT NULL, ac_wh double precision NOT NULL DEFAULT 0,
           dc_wh double precision NOT NULL DEFAULT 0, seconds double precision NOT NULL DEFAULT 0, samples integer NOT NULL DEFAULT 0,
           pnom_w double precision NOT NULL, computed_at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (day, bin));
         CREATE TABLE timeseries_samples (id bigserial, series_key text, scope text, source text, ts_utc timestamptz,
           resolution_seconds integer, value_num double precision, meta_json text);";

/// Feste Bezugszeit: 10.11.2026 12:00 UTC (Winterzeit, keine Zeitumstellung in der Nähe). Fenster: Tagesbeginn jünger als
/// 04.11. 12:00 UTC (7 Tage Pakete minus ein Tag Abstand).
const NOW: &str = "2026-11-10T12:00:00.000Z";

async fn missing(p: &PortDb, from: &str, to: &str) -> Vec<String> {
    let rows =
        p.query(&missing_charger_days_sql(), &[json!(from), json!(to), json!(40), json!("Europe/Berlin"), json!(NOW)]).await.unwrap();
    rows.rows.iter().map(|r| r["day"].as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn offene_tage_nur_ohne_zeile_oder_vorlaeufig_im_fenster() {
    let p = port("ladekurve_offene_tage").await;
    p.batch(&format!(
        "{TABLE}
         -- Berlin = UTC+1. 03.11.: vorläufig, Tagesbeginn (02.11. 23:00 UTC) vor der Grenze (04.11. 12:00 UTC) → bleibt;
         -- 04.11.: fertig → zu; 05.11.: vorläufig im Fenster → offen; 06.11.: fertig → zu; 07.11.: keine Zeile → offen;
         -- 08.11.: fertig → zu.
         INSERT INTO charger_efficiency_bins_daily (day, bin, pnom_w, computed_at) VALUES
           ('2026-11-03', 0, 10000, '2026-11-03T12:00:00Z'),
           ('2026-11-04', 0, 10000, '2026-11-05T00:30:00Z'),
           ('2026-11-05', 0, 10000, '2026-11-05T12:00:00Z'),
           ('2026-11-06', 0, 10000, '2026-11-07T00:30:00Z'),
           ('2026-11-08', 0, 10000, '2026-11-09T00:30:00Z');"
    ))
    .await
    .unwrap();
    assert_eq!(missing(&p, "2026-11-03", "2026-11-08").await, vec!["2026-11-07", "2026-11-05"]);
}

#[tokio::test]
async fn fenster_haengt_nicht_von_der_sommerzeit_des_laufs_ab() {
    // Feste Bezugszeit statt `now()`: der Test hängt nicht vom Tag seines Laufs ab (Zeitumstellung am 29.03.2027). 28.03.2027
    // 12:00 UTC (Winterzeit noch bis 03:00 UTC am 28.03.; danach Sommerzeit UTC+2): Grenze = 22.03. 12:00 UTC.
    let p = port("ladekurve_sommerzeit").await;
    p.batch(&format!(
        "{TABLE}
         INSERT INTO charger_efficiency_bins_daily (day, bin, pnom_w, computed_at) VALUES
           ('2027-03-21', 0, 10000, '2027-03-21T12:00:00Z'),
           ('2027-03-23', 0, 10000, '2027-03-23T12:00:00Z');"
    ))
    .await
    .unwrap();
    let rows = p
        .query(
            &missing_charger_days_sql(),
            &[json!("2027-03-20"), json!("2027-03-24"), json!(40), json!("Europe/Berlin"), json!("2027-03-28T12:00:00.000Z")],
        )
        .await
        .unwrap();
    let days: Vec<&str> = rows.rows.iter().map(|r| r["day"].as_str().unwrap()).collect();
    // 21.03. (vorläufig) beginnt 20.03. 23:00 UTC (vor der Grenze, bleibt); 23.03. (vorläufig) beginnt 22.03. 23:00 UTC (nach der
    // Grenze: neu rechnen); 20., 22. und 24.03. haben keine Zeile.
    assert_eq!(days, vec!["2027-03-24", "2027-03-23", "2027-03-22", "2027-03-20"]);
}

/// Zehn Minuten 5-s-Proben eines Tags mit festen Werten: Akku lädt `bp` W, Last `ld`, Bezug `gi`, keine PV.
async fn seed_day(p: &PortDb, day: &str, (bp, ld, gi): (f64, f64, f64)) {
    p.batch(&format!(
        "INSERT INTO timeseries_samples (series_key, scope, source, ts_utc, resolution_seconds, value_num)
         SELECT k.key, 'live', 'local_poll', ('{day}T10:00:00Z'::timestamptz + i * interval '5 seconds'), 5, k.v
         FROM generate_series(0, 119) i,
              (VALUES ('battery_power_w', {bp}::float8), ('load_measured_w', {ld}::float8), ('grid_import_w', {gi}::float8),
                      ('grid_export_w', 0::float8), ('battery_soc_pct', 50::float8)) AS k(key, v)"
    ))
    .await
    .unwrap();
}

async fn proben(p: &PortDb, day: &str, pnom: f64) -> Vec<Map<String, Value>> {
    let edges: Vec<Value> = EFFICIENCY_BIN_EDGES.iter().map(|e| json!(e)).collect();
    p.query(
        &charger_efficiency_sql(),
        &[
            json!(day),
            json!("Europe/Berlin"),
            json!(EFFICIENCY_SERIES_KEYS),
            json!(pnom),
            Value::Array(edges),
            json!([]),
            json!([]),
            json!([]),
            json!([]),
        ],
    )
    .await
    .unwrap()
    .rows
    .into_iter()
    .filter(|r| r["bin"].as_f64().is_some_and(|b| b >= 0.0))
    .collect()
}

#[tokio::test]
async fn probenfilter_kleiner_wechselrichter_und_abgeleitete_last() {
    let p = port("ladekurve_proben").await;
    p.batch(
        "CREATE TABLE timeseries_samples (id bigserial, series_key text, scope text, source text, ts_utc timestamptz,
           resolution_seconds integer, value_num double precision, meta_json text);",
    )
    .await
    .unwrap();
    // 2,4-kW-Gerät lädt mit 200 W in den Akku (AC 220 W = 9,2 % Last): die feste 300-W-Schwelle ließ es nie in die Kurve.
    seed_day(&p, "2026-11-01", (200.0, 100.0, 320.0)).await;
    let klein = proben(&p, "2026-11-01", 2400.0).await;
    assert_eq!(klein.len(), 1, "{klein:?}");
    assert_eq!(klein[0]["bin"].as_f64(), Some(6.0), "{klein:?}");
    // Bei 10 kW bleibt es bei 300 W: 200 W Laden zählt dort weiter nicht.
    assert!(proben(&p, "2026-11-01", 10000.0).await.is_empty());
    // Abgeleitete Last (Last = Bezug − Akku): AC-Aufnahme == Akku-DC, „Wirkungsgrad“ genau 1 → keine Probe.
    seed_day(&p, "2026-11-02", (2000.0, 500.0, 2500.0)).await;
    assert!(proben(&p, "2026-11-02", 10000.0).await.is_empty(), "abgeleitete Hauslast zählt nicht");
    // Gemessene Last mit echtem Verlust bleibt drin.
    seed_day(&p, "2026-11-03", (2000.0, 500.0, 2600.0)).await;
    assert_eq!(proben(&p, "2026-11-03", 10000.0).await.len(), 1);
}

async fn bins_of(p: &PortDb, day: &str) -> (f64, i64) {
    let r = p
        .query(
            "SELECT coalesce(sum(ac_wh), 0)::float8 AS ac, count(*)::bigint AS n FROM charger_efficiency_bins_daily WHERE day = $1::date",
            &[json!(day)],
        )
        .await
        .unwrap();
    let num = |v: &Value| v.as_f64().or_else(|| v.as_str().and_then(|t| t.parse().ok())).unwrap();
    (num(&r.rows[0]["ac"]), num(&r.rows[0]["n"]) as i64)
}

async fn put_day(p: &PortDb, day: &str, bins: std::ops::Range<i32>) {
    let rows: Vec<String> =
        bins.map(|b| format!("('{day}', {b}, {}, 10000, '{day}T12:00:00Z')", if b == 10 { 2200.0 } else { 0.0 })).collect();
    p.batch(&format!("INSERT INTO charger_efficiency_bins_daily (day, bin, ac_wh, pnom_w, computed_at) VALUES {}", rows.join(",")))
        .await
        .unwrap();
}

/// Eine vorhandene Tageszeile wird nur ersetzt, wenn FEIN aufgelöste Proben gelesen wurden (Codex Sammel Runde 6); Null-Zeilen
/// entstehen nur für einen Tag ohne jede Zeile.
#[tokio::test]
async fn vorhandene_zeile_wird_nur_bei_feinen_proben_ersetzt() {
    let p = port("ladekurve_regel").await;
    p.batch(TABLE).await.unwrap();
    let cfg = json!({ "optimizer": { "inverterMaxPowerW": 10000 } });
    let job = ChargerEfficiencyDaily::default();
    // 01.11.: vorhandener Tag, es gibt nur grobe 900-s-Zeilen → unverändert.
    put_day(&p, "2026-11-01", 0..18).await;
    p.batch(
        "INSERT INTO timeseries_samples (series_key, scope, source, ts_utc, resolution_seconds, value_num)
             SELECT k, 'live', 'local_poll', '2026-11-01T10:00:00Z'::timestamptz + i * interval '15 minutes', 900, v
             FROM generate_series(0, 20) i, (VALUES ('battery_power_w', 2000.0), ('load_measured_w', 500.0), ('grid_import_w', 2600.0),
                  ('grid_export_w', 0.0), ('battery_soc_pct', 50.0)) AS t(k, v)",
    )
    .await
    .unwrap();
    job.compute_day(&p, &cfg, "2026-11-01").await.unwrap();
    assert_eq!(bins_of(&p, "2026-11-01").await, (2200.0, 18), "nur grobe Zeilen: unverändert");
    // 02.11.: teilweise gefüllter Tag (nur Bin 0 und 10), keine Eingabe → bleibt, ohne weitere Null-Zeilen.
    p.batch(
        "INSERT INTO charger_efficiency_bins_daily (day, bin, ac_wh, pnom_w, computed_at) VALUES
             ('2026-11-02', 0, 5, 10000, '2026-11-02T12:00:00Z'), ('2026-11-02', 10, 2200, 10000, '2026-11-02T12:00:00Z')",
    )
    .await
    .unwrap();
    job.compute_day(&p, &cfg, "2026-11-02").await.unwrap();
    assert_eq!(bins_of(&p, "2026-11-02").await, (2205.0, 2), "Tagesebene: nichts ergänzt, nichts ersetzt");
    // 03.11.: vorläufiger Tag mit feinen Werten → neu gerechnet.
    put_day(&p, "2026-11-03", 0..18).await;
    seed_day(&p, "2026-11-03", (2000.0, 500.0, 2600.0)).await;
    job.compute_day(&p, &cfg, "2026-11-03").await.unwrap();
    let (ac, n) = bins_of(&p, "2026-11-03").await;
    assert!(ac > 0.0 && (ac - 2200.0).abs() > 1.0 && n == 18, "{ac} {n}");
    // 04.11.: feine Proben da, aber alle verworfen (abgeleitete Hauslast) → ersetzt, mit Nullen.
    put_day(&p, "2026-11-04", 0..18).await;
    seed_day(&p, "2026-11-04", (2000.0, 500.0, 2500.0)).await;
    job.compute_day(&p, &cfg, "2026-11-04").await.unwrap();
    assert_eq!(bins_of(&p, "2026-11-04").await, (0.0, 18), "gelesen, aber verworfen: ersetzt");
    // 05.11.: Tag ohne jede Zeile und ohne Eingabe → Null-Zeilen.
    job.compute_day(&p, &cfg, "2026-11-05").await.unwrap();
    assert_eq!(bins_of(&p, "2026-11-05").await, (0.0, 18));
}

/// Zweimal derselbe fehlende Tag nacheinander (wie zwei Läufer, die beide „fehlt“ gesehen haben): kein Fehler, nichts doppelt.
#[tokio::test]
async fn fehlender_tag_zweimal_einfuegen_ohne_fehler() {
    let p = port("ladekurve_doppelt").await;
    p.batch(TABLE).await.unwrap();
    let sql = dvhub_history::efficiency_charger::insert_new_day_charger_bins_sql(18);
    let mut params = vec![json!("2026-11-06"), json!(10000.0)];
    for b in 0..18 {
        params.extend([json!(b), json!(0.0), json!(0.0), json!(0.0), json!(0)]);
    }
    p.query(&sql, &params).await.unwrap();
    p.query(&sql, &params).await.unwrap();
    assert_eq!(bins_of(&p, "2026-11-06").await, (0.0, 18));
}
