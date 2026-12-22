// services/live-minutes.js — 5-s-Live-Werte im RAM zu Minutenwerten und Paketen (Christin 01./02.12.2026).
//
// „Tag 0 - Tag 6 - 5s Werte komprimiert …, 1min Werte auf der Platte“ und „wir sollten schon in regelmäßigen
// abständen auf die platte schreiben“: Die eigenen 5-s-Werte (scope 'live', source 'local_poll') stehen nicht mehr
// einzeln in timeseries_samples. DVhub schreibt alle 5 Minuten ihre Minutenwerte (dieselben Kennzahlen wie die
// Datenstufen, telemetry-tiers.js tierAggregateSql) und alle 15 Minuten die 5-s-Werte selbst als ein komprimiertes,
// verlustfreies Paket. Die 15-min-Energie (energy_slots_15m) entsteht weiter aus denselben 5-s-Werten.
//
// Ein Eimer hat dieselben Regeln wie in SQL: nur Proben unter 15 min Auflösung, nicht 'invalid', mit Zahl oder Text;
// Gewicht GREATEST(resolution_seconds, 1); erster/letzter Wert nach Zeit (bei Gleichstand die feinere Auflösung).
import { brotliCompressSync, brotliDecompressSync, constants as zlibConstants } from 'node:zlib';

import { TIER_SOURCE_MAX_RES_S, tierLastValueSql } from './telemetry-tiers.js';

export const LIVE_SCOPE = 'live';
export const LIVE_SOURCE = 'local_poll';
export const MINUTE_MS = 60_000;
export const QUARTER_MS = 900_000;
/** Pakete der 5-s-Werte bleiben so lange (Christin: „Tag 0 - Tag 6“). */
export const PACK_KEEP_DAYS = 7;
/** Paket-Kennungen gegen doppeltes Zählen bleiben so lange (länger als jede Wiederholung im RAM). */
export const BATCH_KEEP_DAYS = 2;
export const PACK_FORMAT = 1;

// Sind die Tabellen der Minutenwerte da (Migrationen 027/028)? Erst dann schreiben und lesen alle den neuen Weg; sonst
// gilt alles wie vorher (Migration gescheitert, z. B. volle Platte). Der Store prüft beim Start und danach alle
// 10 Minuten, solange sie fehlen (refreshLiveTables).
let liveTablesReady = false;
export function setLiveTablesReady(ready) { liveTablesReady = ready === true; }
export function isLiveTablesReady() { return liveTablesReady; }
export const LIVE_TABLES_SQL = `SELECT to_regclass('telemetry_live_since') IS NOT NULL AND to_regclass('telemetry_live_batches') IS NOT NULL
  AND to_regclass('telemetry_raw_packs') IS NOT NULL AND to_regclass('timeseries_samples_1m') IS NOT NULL AS ok`;

/**
 * Ersatz für `FROM timeseries_samples` in Lesern. Zusatzspalten sample_n/sample_sum: Mittelwerte über Eimer als
 * SUM(sample_sum) / SUM(sample_n), dann zählt jede 5-s-Probe gleich, auch in Minutenwerten. weight_s: Sekunden für die
 * Energie (Σ Wert·weight_s); resolution_seconds ist bei Minutenwerten höchstens 60 (Zeitraster).
 */
export function fineFrom(alias = 'timeseries_samples') {
  return liveTablesReady ? `${ALL_FINE_SAMPLES_SQL} AS ${alias}` : `${RAW_ONLY_SQL} AS ${alias}`;
}

// Ohne die Tabellen: nur die Einzelzeilen, mit denselben Zusatzspalten sample_n/sample_sum (Gewicht eines Mittels).
const RAW_ONLY_SQL = `(SELECT t.*, CASE WHEN t.value_num IS NULL THEN 0 ELSE 1 END AS sample_n, t.value_num AS sample_sum,
  t.resolution_seconds AS weight_s FROM timeseries_samples t)`;

/** Früheste/späteste direkt geschriebene Minute (optional einer Reihe), oder NULL ohne die Tabellen. */
export function liveMinuteBoundSql(fn, seriesKey = null) {
  if (!liveTablesReady) return 'NULL::timestamptz';
  const key = seriesKey ? ` AND series_key = '${String(seriesKey).replace(/'/g, "''")}'` : '';
  return `(SELECT ${fn === 'MAX' ? 'MAX' : 'MIN'}(bucket_ts) FROM timeseries_samples_1m WHERE ${LIVE_MINUTES_WHERE}${key})`;
}

/** Direkt geschriebene Minutenwerte der eigenen Live-Werte (für schnelle MIN/MAX über den Zeitindex). */
export const LIVE_MINUTES_WHERE = `scope = 'live' AND source = 'local_poll'
  AND bucket_ts >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)`;

/**
 * Alle feinen Werte wie bisher, als Ersatz für `FROM timeseries_samples` in Lesern: die Einzelzeilen und dazu die
 * Minutenwerte der eigenen Live-Werte als Zeilen (Wert = zeitgewichteter Mittelwert, bei Zählern und Zuständen der
 * letzte; Auflösung höchstens 60 s; weight_s = abgedeckte Sekunden, Σ Wert·weight_s bleibt die Energie). Eine Minute zählt nur, wenn es für diese Reihe in dieser Minute keine
 * Einzelzeile gibt: Sonst zählte sie doppelt (Minutenwerte, die die Datenstufen aus Einzelzeilen gebildet haben, die
 * Minute des Wechsels, Betrieb mit `telemetry.liveMinutes = false` oder nach einem Rückweg). Nur ab dem ersten direkt
 * geschriebenen Minutenwert (telemetry_live_since); davor stehen alle Werte einzeln da. Bewusst keine Datenbank-Sicht:
 * Sie würde spätere Tabellenänderungen sperren.
 */
export const ALL_FINE_SAMPLES_SQL = `(
  -- Ohne id: Ältere Installationen haben die Spalte nicht (Migration 014), gelesen wird sie nie.
  SELECT series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, value_text, unit, meta_json,
         CASE WHEN value_num IS NULL THEN 0 ELSE 1 END AS sample_n, value_num AS sample_sum, resolution_seconds AS weight_s
    FROM timeseries_samples
  UNION ALL
  SELECT m.series_key, m.scope, m.source, 'raw'::text, m.bucket_ts,
         -- Breite der Minute (Zusammenfassen, Anzeige): höchstens 60 s. Bei unregelmäßiger Abfrage deckt eine Minute auch
         -- einmal 61 s ab; das Energiegewicht dafür steht in weight_s.
         LEAST(GREATEST(ROUND(COALESCE(m.covered_s, 60))::int, 1), 60),
         -- Zähler und Zustände: letzter Wert der Minute (wie tierValueKind), sonst das Mittel.
         CASE WHEN ${tierLastValueSql('m.series_key', 'm.unit')} THEN m.value_last ELSE m.value_avg END,
         m.value_text, m.unit, NULL,
         -- Für Mittelwerte über mehrere Minuten: Zahl und Summe der Proben (AVG über Zeilen gewichtete sonst jede Minute gleich).
         m.n_num, m.value_sum, GREATEST(ROUND(COALESCE(m.covered_s, 60))::int, 1)
    FROM timeseries_samples_1m m
   WHERE m.scope = 'live' AND m.source = 'local_poll'
     AND m.bucket_ts >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
     -- Nur Einzelzeilen, die selbst in eine Minute gehören würden (gültig, unter 15 min Auflösung), ersetzen sie.
     -- Abgleich über die Minute als Gleichheit (Hash-Anti-Join), nie je Minute einzeln suchen: Jede Einzelsuche entpackt
     -- in komprimierten Blöcken, ein Tag einer Reihe brauchte so an der .60-Kopie über 3 min statt 0,05 s (02.12.2026).
     -- Einzelzeilen vor dem Start der Minutenwerte können keine Minute ersetzen (die gibt es dort nicht).
     AND NOT EXISTS (SELECT 1 FROM timeseries_samples r
                      WHERE r.series_key = m.series_key AND r.scope = 'live' AND r.source = 'local_poll'
                        AND r.ts_utc >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
                        AND date_bin(interval '60 seconds', r.ts_utc, TIMESTAMPTZ 'epoch') = m.bucket_ts
                        AND r.resolution_seconds < 900 AND r.quality <> 'invalid')
)`;

/**
 * Die eigenen Live-Einzelwerte eines Zeitraums aus den 15-min-Paketen, als Spalten für `unnest` (Wirkungsgrad-Auswertungen
 * brauchen die echten 5-s-Abstände und den Vermerk „veraltet“). Sparsam: Zeiten als Epoch-Sekunden, „veraltet“ als
 * Ja/Nein, nur die gewünschten Reihen, ohne Objekte je Probe (ein Tag mit 13 Reihen ≈ 225.000 Werte). Fehlt die Tabelle
 * (Migration 028 nicht gelaufen): leer. Ein beschädigtes Paket fällt allein weg.
 * @returns {Promise<{keys: string[], ts: number[], values: (number|null)[], stale: boolean[]}>}
 */
export async function loadPackedColumns(db, fromIso, toIso, seriesKeys) {
  const out = { keys: [], ts: [], values: [], stale: [] };
  let rows;
  try {
    rows = (await db.query(`SELECT data FROM telemetry_raw_packs
      WHERE bucket_start < $2::timestamptz AND last_ts >= $1::timestamptz ORDER BY bucket_start, id`, [fromIso, toIso])).rows || [];
  } catch (e) {
    if (e?.code === '42P01') return out;
    throw e;
  }
  const want = new Set(seriesKeys);
  const a = Date.parse(fromIso);
  const b = Date.parse(toIso);
  for (const { data } of rows) {
    let parsed;
    try { parsed = data ? JSON.parse(brotliDecompressSync(data).toString('utf8')) : null; } catch { parsed = null; }
    if (!parsed || parsed[0] !== PACK_FORMAT) continue;
    const [, fields, body] = parsed;
    const fi = (name) => fields.indexOf(name);
    for (const [head, dt, , v] of body) {
      const key = head[fi('seriesKey')];
      if (!want.has(key) || head[fi('quality')] === 'invalid') continue;
      let stale;
      try { stale = head[fi('meta')] != null && JSON.parse(head[fi('meta')])?.stale === true; } catch { stale = false; }
      let t = 0;
      for (let k = 0; k < dt.length; k++) {
        t += dt[k];
        if (!(t >= a && t < b)) continue;
        out.keys.push(key); out.ts.push(t / 1000); out.values.push(v[k]); out.stale.push(stale);
      }
    }
  }
  return out;
}

/**
 * Quelle für Auswertungen über Einzelwerte: die Einzelzeilen und die Einzelwerte aus den Paketen ($a…$a+3 aus
 * loadPackedColumns). Nur die Spalten, die die Wirkungsgrad-Auswertungen brauchen.
 */
export function finePlusPackedSql(firstParam) {
  const p = (k) => `$${firstParam + k}`;
  return `(
  -- meta_json ist je nach Installation TEXT oder JSONB.
  SELECT series_key, scope, ts_utc, value_num, meta_json::text AS meta_json FROM timeseries_samples
  UNION ALL
  SELECT x.k, 'live', to_timestamp(x.t), x.v, CASE WHEN x.s THEN '{"stale": true}' END
    FROM unnest(${p(0)}::text[], ${p(1)}::float8[], ${p(2)}::float8[], ${p(3)}::boolean[]) AS x(k, t, v, s)
)`;
}

const ORIGIN_MS = Date.UTC(2000, 0, 1);
const tsMs = (row) => (row.ts instanceof Date ? row.ts.getTime() : Date.parse(row.ts));
const num = (v) => (v == null || v === '' || !Number.isFinite(Number(v)) ? null : Number(v));

/** Eigene Live-Werte (scope/source). */
export function isLivePollRow(row) {
  return (row?.scope || LIVE_SCOPE) === LIVE_SCOPE && (row?.source || LIVE_SOURCE) === LIVE_SOURCE;
}

/**
 * Geht den neuen Weg (Minutenwert + Paket): eigener Live-Wert unter 15 min Auflösung. Längere (z. B. nach einem
 * Stillstand der Abfrage) bleiben Einzelzeilen, die Minutenwerte nehmen sie nicht auf.
 */
export function isMinuteRow(row) {
  return isLivePollRow(row) && Number(row?.resolutionSeconds) < TIER_SOURCE_MAX_RES_S;
}

/** Beginn der Minute (wie date_bin('60 seconds', ts, '2000-01-01')). */
export const minuteStart = (ms) => ORIGIN_MS + Math.floor((ms - ORIGIN_MS) / MINUTE_MS) * MINUTE_MS;
export const quarterStart = (ms) => ORIGIN_MS + Math.floor((ms - ORIGIN_MS) / QUARTER_MS) * QUARTER_MS;

function later(a, b) {
  // true, wenn b in der Reihenfolge (Zeit, dann feinere Auflösung zuerst) nach a kommt — für den letzten Wert.
  if (b.t !== a.t) return b.t > a.t;
  return b.res < a.res;
}
function earlier(a, b) {
  if (b.t !== a.t) return b.t < a.t;
  return b.res < a.res;
}

/**
 * Minutenwerte aus Proben, Felder wie timeseries_samples_1m.
 * @param {Array<object>} rows  Proben wie writeSamples sie bekommt (seriesKey, scope, source, quality, ts, resolutionSeconds, value, valueText, unit)
 * @returns {Array<object>} je (series_key, scope, source, bucket_ts) eine Zeile, nach Schlüssel sortiert
 */
export function aggregateMinutes(rows) {
  const buckets = new Map();
  for (const row of rows) {
    const resolution = Number(row.resolutionSeconds);
    if (!(resolution < TIER_SOURCE_MAX_RES_S)) continue;
    if ((row.quality || 'raw') === 'invalid') continue;
    const value = num(row.value);
    const text = row.valueText == null ? null : String(row.valueText);
    if (value == null && text == null) continue;
    const t = tsMs(row);
    if (!Number.isFinite(t)) continue;
    const res = Math.max(resolution, 1);
    const scope = row.scope || LIVE_SCOPE;
    const source = row.source || LIVE_SOURCE;
    const bucket = minuteStart(t);
    const key = `${row.seriesKey}\u0000${scope}\u0000${source}\u0000${bucket}`;
    let b = buckets.get(key);
    if (!b) {
      b = {
        series_key: row.seriesKey, scope, source, bucket_ms: bucket,
        n: 0, n_num: 0, value_sum: null, covered_s: null, res_min: null, weighted: null,
        value_min: null, value_max: null, first: null, last: null, text: null, unit: null,
      };
      buckets.set(key, b);
    }
    b.n += 1;
    b.res_min = b.res_min == null ? res : Math.min(b.res_min, res);
    const at = { t, res };
    if (value != null) {
      b.n_num += 1;
      b.value_sum = b.value_sum == null ? value : b.value_sum + value;
      b.covered_s = b.covered_s == null ? res : b.covered_s + res;
      b.weighted = b.weighted == null ? value * res : b.weighted + value * res;
      b.value_min = b.value_min == null || value < b.value_min ? value : b.value_min;
      b.value_max = b.value_max == null || value > b.value_max ? value : b.value_max;
      if (!b.first || earlier(b.first, at)) b.first = { ...at, v: value };
      if (!b.last || later(b.last, at)) b.last = { ...at, v: value };
    }
    if (text != null && (!b.text || later(b.text, at))) b.text = { ...at, v: text };
    if (row.unit != null && (!b.unit || b.unit.t < t)) b.unit = { t, v: String(row.unit) };
  }
  return [...buckets.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([, b]) => ({
      series_key: b.series_key, scope: b.scope, source: b.source, bucket_ts: new Date(b.bucket_ms).toISOString(),
      n: b.n, n_num: b.n_num, value_sum: b.value_sum, covered_s: b.covered_s, res_min: b.res_min,
      value_avg: b.covered_s ? b.weighted / b.covered_s : null,
      value_min: b.value_min, value_max: b.value_max,
      value_first: b.first ? b.first.v : null, value_last: b.last ? b.last.v : null,
      value_text: b.text ? b.text.v : null, unit: b.unit ? b.unit.v : null,
    }));
}

const PACK_FIELDS = ['seriesKey', 'scope', 'source', 'quality', 'unit', 'meta'];

/**
 * 5-s-Werte verlustfrei als ein Paket (JSON spaltenweise, Zeiten als Abstände, brotli). Jede Probe kommt mit allen
 * Feldern zurück, die writeSamples speichert.
 * @returns {Buffer}
 */
export function packRows(rows) {
  const groups = new Map();
  for (const row of rows) {
    const head = PACK_FIELDS.map((f) => (f === 'meta' ? (row.meta == null ? null : JSON.stringify(row.meta)) : (row[f] ?? null)));
    const key = JSON.stringify(head);
    if (!groups.has(key)) groups.set(key, { head, t: [], r: [], v: [], x: [] });
    const g = groups.get(key);
    g.t.push(tsMs(row)); g.r.push(Number(row.resolutionSeconds)); g.v.push(num(row.value));
    g.x.push(row.valueText == null ? null : String(row.valueText));
  }
  const delta = (a) => a.map((x, i) => (i ? x - a[i - 1] : x));
  const body = [...groups.values()].map((g) => [g.head, delta(g.t), g.r, g.v, g.x.every((x) => x == null) ? 0 : g.x]);
  return brotliCompressSync(Buffer.from(JSON.stringify([PACK_FORMAT, PACK_FIELDS, body]), 'utf8'),
    { params: { [zlibConstants.BROTLI_PARAM_QUALITY]: 6 } });
}

/** Gegenstück zu packRows: Proben mit ts als ISO-Text. */
export function unpackRows(buffer) {
  const [format, fields, body] = JSON.parse(brotliDecompressSync(buffer).toString('utf8'));
  if (format !== PACK_FORMAT) throw new Error(`Unbekanntes Paketformat ${format}`);
  const out = [];
  for (const [head, dt, r, v, x] of body) {
    let t = 0;
    dt.forEach((step, i) => {
      t += step;
      const row = {};
      fields.forEach((f, k) => { row[f] = f === 'meta' ? (head[k] == null ? null : JSON.parse(head[k])) : head[k]; });
      out.push({ ...row, ts: new Date(t).toISOString(), resolutionSeconds: r[i], value: v[i], valueText: x ? x[i] : null });
    });
  }
  return out.sort((a, b) => (a.ts < b.ts ? -1 : a.ts > b.ts ? 1 : 0));
}
