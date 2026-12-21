//! 5-s-Live-Werte im RAM zu Minutenwerten und 15-min-Paketen (Node `services/live-minutes.js` @84694cce).
//!
//! Die eigenen 5-s-Werte (`scope 'live'`, `source 'local_poll'`) stehen nicht mehr einzeln in `timeseries_samples`:
//! Minutenwerte (dieselben Kennzahlen wie die Datenstufen) und alle 15 min ein verlustfreies Paket
//! (`telemetry_raw_packs`, Format 1: JSON spaltenweise, Zeiten als Abstände, brotli). Die SQL-Texte sind wortgleich.
//!
//! Abweichung zum Node-Modul: Der Zustand „Tabellen da“ ist kein Modul-Global, sondern wird als `ready` übergeben
//! (der Store hält ihn, [`crate::telemetry_store_pg::Store::live_tables_ready`]).

use crate::rows::{SampleRow, js_num};
use crate::sql::iso;
use crate::telemetry_tiers::TIER_SOURCE_MAX_RES_S;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};

pub const LIVE_SCOPE: &str = "live";
pub const LIVE_SOURCE: &str = "local_poll";
pub const MINUTE_MS: i64 = 60_000;
pub const QUARTER_MS: i64 = 900_000;
/// Pakete bleiben 7 Tage („Tag 0 - Tag 6“); die Zahl liegt in `dvhub_sql::live_packs` (auch `dvhub-history` braucht sie).
pub use dvhub_sql::live_packs::PACK_KEEP_DAYS;
/// Paket-Kennungen gegen doppeltes Zählen bleiben 2 Tage.
pub const BATCH_KEEP_DAYS: u32 = 2;
pub use dvhub_sql::live_packs::PACK_FORMAT;

/// Liegt in `dvhub_sql::live_sql` (`dvhub-store` und `dvhub-history` nutzen dieselbe Quelle).
pub use dvhub_sql::live_sql::{LIVE_TABLES_SQL, all_fine_samples_sql, fine_from, fine_from_between};

/// Lese-Seite der Pakete: jetzt in `dvhub_sql::live_packs` (`dvhub-history` liest dieselbe Quelle).
pub use dvhub_sql::live_packs::{
    LIVE_MINUTES_WHERE, PackedColumns, decode_pack, fine_plus_packed_sql, live_minute_bound_sql, load_packed_columns,
};

const ORIGIN_MS: i64 = 946_684_800_000;

/// Eigene Live-Werte (scope/source, fehlend = live/local_poll).
pub fn is_live_poll_row(row: &SampleRow) -> bool {
    row.scope() == LIVE_SCOPE && row.source() == LIVE_SOURCE
}

/// Geht den neuen Weg: eigener Live-Wert unter 15 min Auflösung (`Number(undefined) < 900` ist falsch).
pub fn is_minute_row(row: &SampleRow) -> bool {
    is_live_poll_row(row) && row.resolution_seconds.is_some_and(|r| r < TIER_SOURCE_MAX_RES_S)
}

/// Beginn der Minute (wie `date_bin('60 seconds', ts, '2000-01-01')`).
pub fn minute_start(ms: i64) -> i64 {
    ORIGIN_MS + (ms - ORIGIN_MS).div_euclid(MINUTE_MS) * MINUTE_MS
}
pub fn quarter_start(ms: i64) -> i64 {
    ORIGIN_MS + (ms - ORIGIN_MS).div_euclid(QUARTER_MS) * QUARTER_MS
}

/// Ein Minutenwert (Spalten wie `timeseries_samples_1m`).
#[derive(Debug, Clone, PartialEq)]
pub struct MinuteRow {
    pub series_key: String,
    pub scope: String,
    pub source: String,
    pub bucket_ms: i64,
    pub n: i64,
    pub n_num: i64,
    pub value_sum: Option<f64>,
    pub covered_s: Option<f64>,
    pub res_min: Option<f64>,
    pub value_avg: Option<f64>,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub value_first: Option<f64>,
    pub value_last: Option<f64>,
    pub value_text: Option<String>,
    pub unit: Option<String>,
}

impl MinuteRow {
    pub fn to_json(&self) -> Value {
        let n = |x: Option<f64>| x.map(js_num).unwrap_or(Value::Null);
        json!({
            "series_key": self.series_key, "scope": self.scope, "source": self.source, "bucket_ts": iso(self.bucket_ms),
            "n": self.n, "n_num": self.n_num, "value_sum": n(self.value_sum), "covered_s": n(self.covered_s), "res_min": n(self.res_min),
            "value_avg": n(self.value_avg), "value_min": n(self.value_min), "value_max": n(self.value_max),
            "value_first": n(self.value_first), "value_last": n(self.value_last), "value_text": self.value_text, "unit": self.unit,
        })
    }
}

#[derive(Clone, Copy)]
struct At {
    t: i64,
    res: f64,
}
/// b kommt nach a (Zeit, dann feinere Auflösung) – für den letzten Wert.
fn later(a: At, b: At) -> bool {
    if b.t != a.t { b.t > a.t } else { b.res < a.res }
}
fn earlier(a: At, b: At) -> bool {
    if b.t != a.t { b.t < a.t } else { b.res < a.res }
}

/// Minutenwerte aus Proben (Node `aggregateMinutes`); je Schlüssel eine Zeile, nach Schlüssel sortiert (UTF-16 wie JS
/// — für die vorkommenden ASCII-Schlüssel gleich der Byte-Ordnung).
pub fn aggregate_minutes(rows: &[SampleRow]) -> Vec<MinuteRow> {
    struct B {
        m: MinuteRow,
        weighted: Option<f64>,
        first: Option<(At, f64)>,
        last: Option<(At, f64)>,
        text: Option<(At, String)>,
        unit: Option<(i64, String)>,
    }
    let mut buckets: BTreeMap<(String, String, String, i64), B> = BTreeMap::new();
    for row in rows {
        let Some(resolution) = row.resolution_seconds.filter(|r| *r < TIER_SOURCE_MAX_RES_S) else { continue };
        if row.quality() == "invalid" {
            continue;
        }
        let value = row.value.filter(|v| v.is_finite());
        let text = row.value_text.clone();
        if value.is_none() && text.is_none() {
            continue;
        }
        let t = row.ts_ms;
        let res = resolution.max(1.0);
        let bucket = minute_start(t);
        let key = (row.series_key.clone(), row.scope().to_string(), row.source().to_string(), bucket);
        let b = buckets.entry(key).or_insert_with(|| B {
            m: MinuteRow {
                series_key: row.series_key.clone(),
                scope: row.scope().into(),
                source: row.source().into(),
                bucket_ms: bucket,
                n: 0,
                n_num: 0,
                value_sum: None,
                covered_s: None,
                res_min: None,
                value_avg: None,
                value_min: None,
                value_max: None,
                value_first: None,
                value_last: None,
                value_text: None,
                unit: None,
            },
            weighted: None,
            first: None,
            last: None,
            text: None,
            unit: None,
        });
        b.m.n += 1;
        b.m.res_min = Some(b.m.res_min.map_or(res, |x| x.min(res)));
        let at = At { t, res };
        if let Some(v) = value {
            b.m.n_num += 1;
            b.m.value_sum = Some(b.m.value_sum.map_or(v, |s| s + v));
            b.m.covered_s = Some(b.m.covered_s.map_or(res, |s| s + res));
            b.weighted = Some(b.weighted.map_or(v * res, |s| s + v * res));
            b.m.value_min = Some(b.m.value_min.map_or(v, |x| if v < x { v } else { x }));
            b.m.value_max = Some(b.m.value_max.map_or(v, |x| if v > x { v } else { x }));
            if b.first.is_none_or(|(f, _)| earlier(f, at)) {
                b.first = Some((at, v));
            }
            if b.last.is_none_or(|(l, _)| later(l, at)) {
                b.last = Some((at, v));
            }
        }
        if let Some(tx) = text
            && b.text.as_ref().is_none_or(|(a, _)| later(*a, at))
        {
            b.text = Some((at, tx));
        }
        if let Some(u) = &row.unit
            && b.unit.as_ref().is_none_or(|(ut, _)| *ut < t)
        {
            b.unit = Some((t, u.clone()));
        }
    }
    // Node sortiert nach dem Schlüsseltext `key\0scope\0source\0bucketMs` (Textvergleich, auch der Zahl).
    let mut out: Vec<(String, B)> = buckets
        .into_values()
        .map(|b| (format!("{}\u{0}{}\u{0}{}\u{0}{}", b.m.series_key, b.m.scope, b.m.source, b.m.bucket_ms), b))
        .collect();
    out.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    out.into_iter()
        .map(|(_, mut b)| {
            b.m.value_avg = match (b.weighted, b.m.covered_s) {
                (Some(w), Some(c)) if c != 0.0 => Some(w / c),
                _ => None,
            };
            b.m.value_first = b.first.map(|x| x.1);
            b.m.value_last = b.last.map(|x| x.1);
            b.m.value_text = b.text.map(|x| x.1);
            b.m.unit = b.unit.map(|x| x.1);
            b.m
        })
        .collect()
}

pub const PACK_FIELDS: [&str; 6] = ["seriesKey", "scope", "source", "quality", "unit", "meta"];

fn opt(s: &Option<String>) -> Value {
    s.as_ref().map(|x| Value::String(x.clone())).unwrap_or(Value::Null)
}

/// Paket-JSON (vor der Kompression), Zeichen für Zeichen wie Node `JSON.stringify([PACK_FORMAT, PACK_FIELDS, body])`.
pub fn pack_json(rows: &[SampleRow]) -> String {
    struct G {
        head: Value,
        t: Vec<i64>,
        r: Vec<Value>,
        v: Vec<Value>,
        x: Vec<Option<String>>,
    }
    let mut order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, G> = HashMap::new();
    for row in rows {
        // `JSON.stringify(row.meta)` mit Zahlen wie V8 (Spalte/Paket liest Node).
        let meta = row.meta.as_ref().map(|m| Value::String(dvhub_core::http::json_text(m))).unwrap_or(Value::Null);
        let head = json!([row.series_key, opt(&row.scope), opt(&row.source), opt(&row.quality), opt(&row.unit), meta]);
        let key = head.to_string();
        let g = groups.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            G { head, t: Vec::new(), r: Vec::new(), v: Vec::new(), x: Vec::new() }
        });
        g.t.push(row.ts_ms);
        g.r.push(row.resolution_seconds.map(js_num).unwrap_or(Value::Null));
        g.v.push(row.value.filter(|v| v.is_finite()).map(js_num).unwrap_or(Value::Null));
        g.x.push(row.value_text.clone());
    }
    let body: Vec<Value> = order
        .iter()
        .filter_map(|k| groups.remove(k))
        .map(|g| {
            let delta: Vec<Value> = g.t.iter().enumerate().map(|(i, t)| Value::from(if i == 0 { *t } else { t - g.t[i - 1] })).collect();
            let x = if g.x.iter().all(Option::is_none) { json!(0) } else { Value::Array(g.x.iter().map(opt).collect()) };
            json!([g.head, delta, g.r, g.v, x])
        })
        .collect();
    dvhub_core::http::json_text(&json!([PACK_FORMAT, PACK_FIELDS, body]))
}

/// Kompression der Pakete (Node: brotli Qualität 6). Eigener Trait, bis die Abhängigkeit `brotli` in der
/// Workspace-Liste steht.
pub trait PackCodec: Send + Sync {
    fn compress(&self, json: &[u8]) -> Result<Vec<u8>, String>;
    fn decompress(&self, data: &[u8]) -> Result<Vec<u8>, String>;
}

/// brotli wie Node `brotliCompressSync(json, {params: {BROTLI_PARAM_QUALITY: 6}})` (Fenster 22 = Node-Vorgabe,
/// Modus generisch). Lesen: jeder gültige brotli-Strom (Node-Pakete eingeschlossen).
pub struct BrotliQ6;

/// Node-Vorgabe `BROTLI_DEFAULT_WINDOW`.
const BROTLI_WINDOW: i32 = 22;
impl PackCodec for BrotliQ6 {
    fn compress(&self, json: &[u8]) -> Result<Vec<u8>, String> {
        let params = brotli::enc::BrotliEncoderParams { quality: 6, lgwin: BROTLI_WINDOW, ..Default::default() };
        let mut out = Vec::with_capacity(json.len() / 8 + 64);
        brotli::BrotliCompress(&mut std::io::Cursor::new(json), &mut out, &params).map_err(|e| e.to_string())?;
        Ok(out)
    }

    fn decompress(&self, data: &[u8]) -> Result<Vec<u8>, String> {
        dvhub_sql::live_packs::unbrotli(data)
    }
}

/// Kein Codec verfügbar: Pakete werden nicht geschrieben (die Minutenwerte und die Energie schon).
pub struct NoPackCodec;
impl PackCodec for NoPackCodec {
    fn compress(&self, _json: &[u8]) -> Result<Vec<u8>, String> {
        Err("brotli fehlt (WUNSCH-P11-1)".into())
    }
    fn decompress(&self, _data: &[u8]) -> Result<Vec<u8>, String> {
        Err("brotli fehlt (WUNSCH-P11-1)".into())
    }
}

/// Paket bauen (Node `packRows`).
pub fn pack_rows(rows: &[SampleRow], codec: &dyn PackCodec) -> Result<Vec<u8>, String> {
    codec.compress(pack_json(rows).as_bytes())
}

/// Gegenstück zum Paket-JSON: Proben, nach `ts` (ISO-Text) stabil sortiert (Node `unpackRows`).
pub fn unpack_json(text: &str) -> Result<Vec<Value>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let arr = v.as_array().ok_or("kein Paket")?;
    if arr.first().and_then(Value::as_i64) != Some(PACK_FORMAT) {
        return Err(format!("Unbekanntes Paketformat {}", arr.first().unwrap_or(&Value::Null)));
    }
    let fields: Vec<String> =
        arr.get(1).and_then(Value::as_array).ok_or("Felder fehlen")?.iter().map(|f| f.as_str().unwrap_or_default().to_string()).collect();
    let mut out: Vec<(String, Value)> = Vec::new();
    for g in arr.get(2).and_then(Value::as_array).ok_or("Inhalt fehlt")? {
        let head = g.get(0).and_then(Value::as_array).ok_or("Kopf fehlt")?;
        let dt = g.get(1).and_then(Value::as_array).ok_or("Zeiten fehlen")?;
        let r = g.get(2).and_then(Value::as_array).ok_or("Auflösungen fehlen")?;
        let vals = g.get(3).and_then(Value::as_array).ok_or("Werte fehlen")?;
        let x = g.get(4).and_then(Value::as_array);
        let mut t: f64 = 0.0;
        for (i, step) in dt.iter().enumerate() {
            t += step.as_f64().unwrap_or(f64::NAN);
            let mut row = Map::new();
            for (k, f) in fields.iter().enumerate() {
                let hv = head.get(k).cloned().unwrap_or(Value::Null);
                let val = if f == "meta" {
                    match hv {
                        Value::String(s) => serde_json::from_str(&s).map_err(|e| e.to_string())?,
                        other => other,
                    }
                } else {
                    hv
                };
                row.insert(f.clone(), val);
            }
            let ts = iso(t as i64);
            row.insert("ts".into(), Value::String(ts.clone()));
            row.insert("resolutionSeconds".into(), r.get(i).cloned().unwrap_or(Value::Null));
            row.insert("value".into(), vals.get(i).cloned().unwrap_or(Value::Null));
            row.insert("valueText".into(), x.and_then(|x| x.get(i)).cloned().unwrap_or(Value::Null));
            out.push((ts, Value::Object(row)));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

/// Node `unpackRows`.
pub fn unpack_rows(data: &[u8], codec: &dyn PackCodec) -> Result<Vec<Value>, String> {
    let json = codec.decompress(data)?;
    unpack_json(std::str::from_utf8(&json).map_err(|e| e.to_string())?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Node-Pakete (Vektor `packRows`, brotli Q6 aus Node 22) entpacken; eigene Pakete im Rundlauf; der frühere
    /// unkomprimierte Strom (StoredBrotli bis 08.12.) bleibt lesbar.
    #[test]
    fn brotli_wie_node() {
        let vs = load(MODUL).unwrap_or_default();
        let fx: Value = serde_json::from_str(include_str!("../tests/fixtures/live-minutes-packs.json")).unwrap_or_default();
        let node = vs.iter().find(|v| v.function == "packRows").and_then(|v| v.returns().cloned()).unwrap_or_default();
        let hex_bytes = node.get("$bytes").and_then(Value::as_str).expect("packRows liefert Bytes");
        let bytes = hex::decode(hex_bytes).unwrap();
        let json = String::from_utf8(BrotliQ6.decompress(&bytes).unwrap()).unwrap();
        assert_eq!(json, fx["packRows"]["json"].as_str().unwrap(), "Node-Paket gelesen");
        let own = BrotliQ6.compress(json.as_bytes()).unwrap();
        assert_eq!(BrotliQ6.decompress(&own).unwrap(), json.as_bytes());
        // Größe wie Node (gleiche Stufe; Bytes dürfen abweichen, die Länge kaum).
        let (n, r) = (bytes.len() as f64, own.len() as f64);
        assert!((r - n).abs() <= n * 0.05 + 8.0, "Node {n} B, Rust {r} B");
        // unkomprimierter Meta-Block (ISLAST=0, MNIBBLES=4, MLEN-1=2, ISUNCOMPRESSED=1) + Schluss: „abc“
        assert_eq!(BrotliQ6.decompress(&[0x20, 0x00, 0x10, b'a', b'b', b'c', 0x03]).unwrap(), b"abc");
        assert!(BrotliQ6.decompress(&[0xff, 0xff, 0xff]).is_err());
    }
    use dvhub_vectors::{Outcome, load, same};

    const MODUL: &str = "services/live-minutes.js";

    fn rows_of(v: &Value) -> Vec<SampleRow> {
        v.as_array().map(|a| a.iter().filter_map(SampleRow::from_json).collect()).unwrap_or_default()
    }

    /// Alle reinen Vektoren des Moduls (außer den beiden brotli-Bytes, siehe `pakete_json_wie_node`).
    #[test]
    fn vektoren_wie_node() {
        let vs = load(MODUL).unwrap_or_default();
        assert_eq!(vs.len(), 430, "Vektoren @84694cce");
        let mut checked = 0;
        for v in &vs {
            let a = &v.args;
            let got: Value = match v.function.as_str() {
                "isLivePollRow" => json!(SampleRow::from_json(&a[0]).is_some_and(|r| is_live_poll_row(&r))),
                "isMinuteRow" => json!(SampleRow::from_json(&a[0]).is_some_and(|r| is_minute_row(&r))),
                "minuteStart" => json!(minute_start(a[0].as_i64().unwrap_or_default())),
                "quarterStart" => json!(quarter_start(a[0].as_i64().unwrap_or_default())),
                // Vektoren entstanden ohne Minuten-Tabellen (Modulzustand „nicht bereit“).
                "liveMinuteBoundSql" => {
                    json!(live_minute_bound_sql(a[0].as_str().unwrap_or_default(), a.get(1).and_then(Value::as_str), false))
                }
                "fineFrom" => json!(fine_from(a.first().and_then(Value::as_str).unwrap_or("timeseries_samples"), false)),
                "finePlusPackedSql" => json!(fine_plus_packed_sql(a[0].as_u64().unwrap_or_default() as u32)),
                "aggregateMinutes" => Value::Array(aggregate_minutes(&rows_of(&a[0])).iter().map(MinuteRow::to_json).collect()),
                "setLiveTablesReady" => json!({"$undefined": true}),
                "packRows" | "unpackRows" => continue,
                other => panic!("unbekannte Funktion {other}"),
            };
            let Outcome::Returns(want) = &v.outcome else { panic!("{}: wirft", v.function) };
            assert!(same(&got, want), "{} ({}): {:?}", v.function, v.src, dvhub_vectors::diff(&got, want));
            checked += 1;
        }
        assert_eq!(checked, 428);
    }

    /// Paket-JSON Zeichen für Zeichen wie Node (Bytes der Vektoren mit Node-brotli entpackt:
    /// `tests/fixtures/live-minutes-packs.json`), und Entpacken wie Node.
    #[test]
    fn pakete_json_wie_node() {
        let fx: Value = serde_json::from_str(include_str!("../tests/fixtures/live-minutes-packs.json")).unwrap_or_default();
        let vs = load(MODUL).unwrap_or_default();
        let pack = vs.iter().find(|v| v.function == "packRows").map(|v| v.args[0].clone()).unwrap_or_default();
        assert_eq!(pack_json(&rows_of(&pack)), fx["packRows"]["json"].as_str().unwrap_or_default());
        let un = vs.iter().find(|v| v.function == "unpackRows").and_then(|v| v.returns().cloned()).unwrap_or_default();
        let got = unpack_json(fx["unpackRows"]["json"].as_str().unwrap_or_default()).unwrap_or_default();
        assert!(same(&Value::Array(got.clone()), &un), "{:?}", dvhub_vectors::diff(&Value::Array(got), &un));
        // Rundlauf: was Rust packt, kommt gleich wieder heraus.
        let rows = rows_of(&pack);
        let back = unpack_json(&pack_json(&rows)).unwrap_or_default();
        assert_eq!(back.len(), rows.len());
    }

    /// Zahlen im Paket und in `meta` wie `JSON.stringify` (V8: `1e+21`, `1.5e-7`, `123456789012345680000`); Erwartung
    /// aus Node 84694cce `packRows` + `brotliDecompressSync` (serde schrieb `1e21` bzw. `1.2345678901234568e20`).
    #[test]
    fn pakete_zahlen_wie_v8() {
        let rows: Value = serde_json::from_str(
            r#"[{"seriesKey":"a_w","scope":"live","source":"local_poll","quality":"raw","unit":"W","ts":"2026-12-08T10:00:00.000Z","resolutionSeconds":5,"value":1e+21,"meta":{"f":1e+21,"g":1.5e-7,"h":123456789012345680000,"n":101}},{"seriesKey":"a_w","scope":"live","source":"local_poll","quality":"raw","unit":"W","ts":"2026-12-08T10:00:05.000Z","resolutionSeconds":5,"value":1.5e-7,"meta":{"f":1e+21,"g":1.5e-7,"h":123456789012345680000,"n":101}},{"seriesKey":"a_w","scope":"live","source":"local_poll","quality":"raw","unit":"W","ts":"2026-12-08T10:00:10.000Z","resolutionSeconds":0.5,"value":123456789012345680000}]"#,
        )
        .unwrap_or_default();
        let want = r#"[1,["seriesKey","scope","source","quality","unit","meta"],[[["a_w","live","local_poll","raw","W","{\"f\":1e+21,\"g\":1.5e-7,\"h\":123456789012345680000,\"n\":101}"],[1796724000000,5000],[5,5],[1e+21,1.5e-7],0],[["a_w","live","local_poll","raw","W",null],[1796724010000],[0.5],[123456789012345680000],0]]]"#;
        assert_eq!(pack_json(&rows_of(&rows)), want);
    }

    #[test]
    fn bereit_formen() {
        assert!(fine_from("x", true).starts_with("(\n  -- Ohne id"));
        assert!(fine_from("x", true).ends_with(") AS x"));
        assert_eq!(
            live_minute_bound_sql("MAX", Some("a'b"), true),
            format!("(SELECT MAX(bucket_ts) FROM timeseries_samples_1m WHERE {LIVE_MINUTES_WHERE} AND series_key = 'a''b')")
        );
    }
}
