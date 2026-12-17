// Node-Seite für `iterateSeriesBuckets` (telemetry-store-pg.js:2057 @84694cce, WUNSCH-P05-2 Nr. 3b): frische Datenbank,
// Schema und Migrationen wie server.js, feine Werte über 6-h-Fenstergrenzen, Stufen-Zeilen für Lücken; je Aufruf die
// Pakete (oder der Fehlertext) als JSON. Rust-Seite: tests/pg_stream.rs (gleiche Eingaben in eine eigene Datenbank).
//   DVHUB_NODE_REF=<node-worktree>/dvhub node serien-stream-node.mjs postgres://postgres:pw@127.0.0.1:30550/p05_stream_node serien-stream-node.json
import fs from 'node:fs';
import path from 'node:path';
const W = process.env.DVHUB_NODE_REF;
if (!W) throw new Error('DVHUB_NODE_REF fehlt');
const pg = (await import(path.join(W, 'node_modules/pg/lib/index.js'))).default;
const { createTelemetryStorePg, ensurePgSchema, runPendingMigrations } = await import(path.join(W, 'telemetry-store-pg.js'));
const [url, outFile] = process.argv.slice(2);
let seed = 11; const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
const iso = (ms) => new Date(ms).toISOString();

const samples = [];
// 03:00–13:00 UTC je 5 s zwei Reihen (über die Fenstergrenzen 06:00 und 12:00), mit Lücken und NULL-Werten.
for (let t = Date.UTC(2026, 11, 1, 3); t < Date.UTC(2026, 11, 1, 13); t += 5000) {
  const m = new Date(t).getUTCMinutes();
  if (m >= 20 && m < 25) continue; // Lücke je Stunde
  samples.push({ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(t), resolutionSeconds: 5, value: rnd() < 0.02 ? null : Math.round(rnd() * 9000) / 10, unit: 'W' });
  if (t % 15000 === 0) samples.push({ seriesKey: 'battery_soc_pct', scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(t), resolutionSeconds: 15, value: Math.round(400 + rnd() * 400) / 10, unit: '%' });
}
// Gröbere Zeilen (60 s / 900 s): nur sichtbar, wenn das Fenster sie zulässt (resolutionFilterLimit).
for (let t = Date.UTC(2026, 11, 1, 5); t < Date.UTC(2026, 11, 1, 7); t += 60_000) {
  samples.push({ seriesKey: 'grid_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(t), resolutionSeconds: 60, value: Math.round(rnd() * 4000 - 2000), unit: 'W' });
}
// Auflösung knapp über dem Fenster (6 s bei 5-s-Eimern): nur mit dem Schlupf von resolutionFilterLimit sichtbar.
for (let t = Date.UTC(2026, 11, 1, 5, 59); t < Date.UTC(2026, 11, 1, 6, 2); t += 6000) {
  samples.push({ seriesKey: 'load_power_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(t), resolutionSeconds: 6, value: 500 + (t / 6000) % 7, unit: 'W' });
}
samples.push({ seriesKey: 'grid_total_w', scope: 'history', source: 'vrm_import', quality: 'raw', ts: '2026-12-01T05:00:00.000Z', resolutionSeconds: 900, value: 1234, unit: 'W' });
const TIERS = `
INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min, value_avg, value_min, value_max, value_first, value_last, unit)
SELECT 'pv_total_w', 'live', 'local_poll', TIMESTAMPTZ '2026-12-01 01:00:00+00' + make_interval(mins => m), 12, 12, 12 * (100 + m), 60, 5,
       100 + m, 90, 140, 100, 101 + m, 'W'
FROM generate_series(0, 89) m;
INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min, value_avg, value_min, value_max, value_first, value_last, unit)
SELECT 'battery_soc_pct', 'live', 'local_poll', TIMESTAMPTZ '2026-12-01 00:00:00+00' + make_interval(mins => 15 * q), 60, 60, 60 * (50 + q), 900, 15,
       50 + q, 40, 60, 50, 51 + q, '%'
FROM generate_series(0, 15) q;`;
const calls = [
  { seriesKeys: ['pv_total_w', 'battery_soc_pct', 'load_power_w'], start: '2026-12-01T05:58:00.000Z', end: '2026-12-01T06:03:00.000Z', bucketSec: 5 },
  { seriesKeys: ['pv_total_w', 'battery_soc_pct', 'grid_total_w'], start: '2026-12-01T00:00:00.000Z', end: '2026-12-01T14:00:00.000Z', bucketSec: 300 },
  { seriesKeys: ['pv_total_w', 'grid_total_w'], start: '2026-12-01T04:55:00+01:00', end: '2026-12-01T06:10:00.000Z', bucketSec: 60 },
  { seriesKeys: ['battery_soc_pct'], start: '2026-12-01T11:50:00.000Z', end: '2026-12-01T12:20:00.000Z', bucketSec: 30 },
  { seriesKeys: ['pv_total_w'], start: '2026-12-01T03:20:00.000Z', end: '2026-12-01T03:26:00.000Z', bucketSec: 10 },
  { seriesKeys: ['pv_total_w'], start: '2026-12-01T06:00:00.000Z', end: '2026-12-01T06:00:00.000Z', bucketSec: 5 },
  { seriesKeys: [], start: '2026-12-01T06:00:00.000Z', end: '2026-12-01T07:00:00.000Z', bucketSec: 5 },
  { seriesKeys: ['pv_total_w'], start: '2026-12-01T06:00:00.000Z', end: '2026-12-01T07:00:00.000Z', bucketSec: 120 },
  { seriesKeys: ['pv_total_w'], start: 'gestern', end: '2026-12-01T07:00:00.000Z', bucketSec: 5 },
];

const pool = new pg.Pool({ connectionString: url, max: 3 });
await ensurePgSchema(pool);
const mig = await runPendingMigrations(pool, { telemetry: { timescale: true } });
const store = createTelemetryStorePg(pool, {});
await store.refreshLiveTables({ force: true });
await store.writeSamples(samples);
await pool.query(TIERS);
const out = [];
for (const a of calls) {
  const packets = [];
  let error = null;
  try {
    for await (const rows of store.iterateSeriesBuckets(a)) packets.push(JSON.parse(JSON.stringify(rows)));
  } catch (e) {
    error = e.message;
  }
  out.push({ args: a, packets, error });
}
fs.writeFileSync(outFile, JSON.stringify({ samples, tiers: TIERS, calls: out }));
console.log('ok', samples.length, 'Zeilen,', out.length, 'Aufrufe; Migrationen', JSON.stringify(mig?.failed ?? null));
await pool.end();
