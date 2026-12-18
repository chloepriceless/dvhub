//! `/api/history/raw*` ohne Datenbank: Parameter, SQL-Form, Zwischenspeicher, CSV-Zeilen, Seiten, Parquet-Datei.
//! Node `routes-api.js` @84694cce 1809–1840, 7852–8290.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::raw_export as rx;
use dvhub_history::raw_parquet::Writer;
use dvhub_history::routes::Query;
use parquet::file::reader::{FileReader, SerializedFileReader};
use parquet::record::Field;
use serde_json::{Map, Value, json};

fn q(s: &str) -> Result<rx::RawQuery, Value> {
    rx::parse_raw_query(&Query::parse(Some(s)))
}

#[test]
fn fine_from_wortgleich_zu_p11() {
    for ready in [true, false] {
        assert_eq!(rx::fine_from("s", ready), dvhub_store::live_minutes::fine_from("s", ready), "ready={ready}");
    }
    assert_eq!(rx::LIVE_TABLES_SQL, dvhub_store::live_minutes::LIVE_TABLES_SQL);
}

#[test]
fn parameter_wie_node() {
    let r = q("").unwrap();
    assert_eq!((r.limit, r.from.clone(), r.sources.len()), (1000, None, 0), "ohne limit 1000");
    assert_eq!(q("limit=").unwrap().limit, 1, "Number('') = 0 → mindestens 1");
    assert_eq!(q("limit=abc").unwrap().limit, 1000);
    assert_eq!(q("limit=12.9").unwrap().limit, 12);
    assert_eq!(q("limit=99999").unwrap().limit, 10000);
    assert_eq!(q("limit=-5").unwrap().limit, 1);
    let r = q("sources=%20vrm%20,,local_poll&signals=a,b%20&from=2026-11-01&to=2026-11-02T10:00:00%2B01:00").unwrap();
    assert_eq!(r.sources, ["vrm", "local_poll"]);
    assert_eq!(r.signals, ["a", "b"]);
    assert_eq!(r.from.as_deref(), Some("2026-11-01T00:00:00.000Z"));
    assert_eq!(r.to.as_deref(), Some("2026-11-02T09:00:00.000Z"));
    assert_eq!(q("from=gestern").unwrap_err(), json!({ "ok": false, "error": "invalid from/to timestamp (expect ISO 8601)" }));
    assert_eq!(q("to=x").unwrap_err()["error"], "invalid from/to timestamp (expect ISO 8601)");
    assert_eq!(q("cursor=x").unwrap_err(), json!({ "ok": false, "error": "invalid cursor timestamp (expect ISO 8601)" }));
    assert_eq!(q("from=").unwrap().from, None, "leer = nicht angegeben");
}

#[test]
fn sql_bindet_jeden_wert() {
    let r = q("sources=vrm&signals=x';DROP TABLE t;--&from=2026-11-01&cursor=2026-11-03&limit=10").unwrap();
    let (sql, params) = rx::raw_sql(&r, false, true);
    assert!(sql.starts_with("SELECT s.ts_utc, s.series_key, s.value_num, s.unit, s.scope, s.source, s.quality, s.resolution_seconds,"));
    assert!(
        sql.ends_with(
            "JOIN series_metadata m ON s.series_key = m.series_key WHERE m.source = ANY($1::text[]) AND s.series_key = ANY($2::text[]) \
         AND s.ts_utc >= $3::timestamptz AND s.ts_utc < $4::timestamptz ORDER BY s.ts_utc DESC, s.series_key DESC, s.scope DESC, s.source DESC, s.quality DESC, s.resolution_seconds DESC LIMIT $5"
        ),
        "{sql}"
    );
    assert!(!sql.contains("DROP"));
    assert_eq!(
        params,
        vec![
            json!(["vrm"]),
            json!(["x';DROP TABLE t;--"]),
            json!("2026-11-01T00:00:00.000Z"),
            json!("2026-11-03T00:00:00.000Z"),
            json!(11)
        ]
    );
    let (sql, params) = rx::raw_sql(&q("to=2026-11-02").unwrap(), true, false);
    assert!(sql.contains("UNION ALL"), "mit Minuten-Tabellen");
    assert!(sql.ends_with("AS s WHERE 1 = 1 AND s.ts_utc < $1::timestamptz ORDER BY s.ts_utc DESC"), "{sql}");
    assert_eq!(params.len(), 1);
}

#[test]
fn zwischenspeicher_wie_node() {
    let a = rx::cache_key(&q("signals=b,a&sources=y,x").unwrap());
    let b = rx::cache_key(&q("sources=x,y&signals=a,b").unwrap());
    assert_eq!(a, b);
    assert_eq!(a, r#"{"sources":["x","y"],"signals":["a","b"],"from":null,"to":null,"limit":1000,"cursor":null}"#);
    let c = rx::RawCache::default();
    c.put("k".into(), 1000, json!(1));
    assert_eq!(c.get("k", 999), Some(json!(1)));
    assert_eq!(c.get("k", 1000), None, "abgelaufen");
    for i in 0..=rx::RAW_CACHE_CAP {
        c.put(format!("e{i}"), 5000, json!(i));
    }
    assert_eq!(c.get("e0", 0), None, "ältester fällt beim 101. Eintrag");
    assert_eq!(c.get("e1", 0), Some(json!(1)));
    // Treffer frischt auf: e1 ist jetzt der jüngste, beim nächsten fällt e2.
    c.put("neu".into(), 5000, json!(0));
    assert_eq!(c.get("e2", 0), None);
    assert_eq!(c.get("e1", 0), Some(json!(1)));
}

fn row(ts: &str, key: &str, v: Value, unit: Value) -> Map<String, Value> {
    json!({ "ts_utc": ts, "series_key": key, "value_num": v, "unit": unit }).as_object().unwrap().clone()
}

#[test]
fn seite_und_csv_zeilen() {
    let rows = vec![
        row("2026-11-02T10:00:00.000Z", "grid_total_w", json!(1.5), json!("W")),
        row("2026-11-02T09:59:55.000Z", "a;b\"c", Value::Null, json!("")),
        row("2026-11-02T09:59:50.000Z", "x", json!(-0.0000004), Value::Null),
    ];
    let p = rx::raw_page(&rows, 2, 7);
    assert_eq!(
        p,
        json!({ "ok": true, "rows": [["2026-11-02T10:00:00.000Z", "grid_total_w", 1.5, "W"], ["2026-11-02T09:59:55.000Z", "a;b\"c", null, null]],
                          "next_cursor": "2026-11-02T09:59:55.000Z", "total": 2, "query_ms": 7 })
    );
    assert_eq!(rx::raw_page(&rows, 3, 0)["next_cursor"], Value::Null);
    assert_eq!(rx::csv_line(&rows[0]), "2026-11-02T10:00:00.000Z;grid_total_w;1.500000;W\n");
    assert_eq!(rx::csv_line(&rows[1]), "2026-11-02T09:59:55.000Z;\"a;b\"\"c\";;\n");
    assert_eq!(rx::csv_line(&rows[2]), "2026-11-02T09:59:50.000Z;x;-0.000000;\n", "toFixed(6) wie JS");
    assert_eq!(rx::export_date_stamp(Some("Europe/Berlin"), 1_793_919_600_000), "2026-11-06");
    assert_eq!(rx::export_date_stamp(Some("Mars/Olymp"), 1_793_919_600_000), "2026-11-06", "unbekannte Zone → Berlin");
    // 2026-11-05T22:30Z: Berlin noch der 5., Helsinki schon der 6. (Rust kennt nur europäische Zonen, P5-3)
    assert_eq!(rx::export_date_stamp(Some("Europe/Berlin"), 1_793_917_800_000), "2026-11-05");
    assert_eq!(rx::export_date_stamp(Some("Europe/Helsinki"), 1_793_917_800_000), "2026-11-06");
    assert_eq!(rx::export_date_stamp(None, 1_793_917_800_000), "2026-11-05");
}

#[test]
fn parquet_datei_mit_schema_und_gruppen() {
    let mut w = Writer::new();
    let n = rx::PARQUET_ROW_GROUP + 17;
    let mut out = Vec::new();
    for i in 0..n {
        let v = (i % 3 != 0).then_some(i as f64 / 4.0);
        let unit = (i % 5 != 0).then(|| "W".to_string());
        w.push(format!("t{i}"), format!("k{}", i % 7), v, unit);
        if i % 500 == 499 {
            out.extend(w.take_full_groups().unwrap());
        }
    }
    out.extend(w.take_full_groups().unwrap());
    assert!(out.len() > 4, "erste volle Gruppe schon vor dem Ende abgegeben");
    out.extend(w.finish().unwrap());
    assert_eq!(&out[..4], b"PAR1");
    assert_eq!(&out[out.len() - 4..], b"PAR1");
    let r = SerializedFileReader::new(bytes::Bytes::from(out)).unwrap();
    let md = r.metadata();
    assert_eq!(md.num_row_groups(), 2);
    assert_eq!(md.row_group(0).num_rows() as usize, rx::PARQUET_ROW_GROUP);
    let names: Vec<String> = md.file_metadata().schema_descr().columns().iter().map(|c| c.name().to_string()).collect();
    assert_eq!(names, ["ts_utc", "series_key", "value", "unit"]);
    let schema = format!("{:?}", md.file_metadata().schema());
    assert!(schema.contains("REQUIRED") && schema.contains("OPTIONAL"), "{schema}");
    let rows: Vec<_> = r.get_row_iter(None).unwrap().map(Result::unwrap).collect();
    assert_eq!(rows.len(), n);
    for i in [0usize, 1, 5, 32_767, 32_768, n - 1] {
        let j: Map<String, Value> = rows[i]
            .get_column_iter()
            .map(|(k, f)| {
                let v = match f {
                    Field::Str(s) => json!(s),
                    Field::Double(d) => json!(d),
                    Field::Null => Value::Null,
                    other => panic!("Feld {other:?}"),
                };
                (k.clone(), v)
            })
            .collect();
        let j = Value::Object(j);
        let v = (i % 3 != 0).then_some(i as f64 / 4.0);
        let unit = (i % 5 != 0).then_some("W");
        assert_eq!(j, json!({ "ts_utc": format!("t{i}"), "series_key": format!("k{}", i % 7), "value": v, "unit": unit }), "Zeile {i}");
    }
    // leer: gültige Datei ohne Zeilen
    let out = Writer::new().finish().unwrap();
    let r = SerializedFileReader::new(bytes::Bytes::from(out)).unwrap();
    assert_eq!(r.metadata().file_metadata().num_rows(), 0);
}

#[test]
fn cursor_bei_gleichem_zeitpunkt_bindet_den_ganzen_schluessel() {
    let mut last = row("2026-11-02T10:00:00.000Z", "grid_total_w", json!(1.5), json!("W"));
    let ts = "2026-11-02T10:00:00.000002Z";
    last.extend(
        json!({"cursor_ts":ts,"scope":"history","source":"meter","quality":"measured","resolution_seconds":5}).as_object().unwrap().clone(),
    );
    let mut next = last.clone();
    next.insert("quality".into(), json!("estimated"));
    let page = rx::raw_page(&[last, next], 1, 0);
    let cursor = page["next_cursor"].as_str().unwrap();
    assert!(cursor.starts_with("v1."));
    let r = q(&format!("cursor={cursor}&limit=1")).unwrap();
    let (sql, params) = rx::raw_sql(&r, true, true);
    assert!(sql.contains("s.quality, s.resolution_seconds) < (($1::text[])[1]::timestamptz"));
    assert_eq!(params, vec![json!([ts, "grid_total_w", "history", "meter", "measured", 5]), json!(2)]);
    assert!(q("cursor=v1.123z").is_err());
}
