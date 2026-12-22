// Node-Seite für den Port `SlotStore` (WUNSCH-P13-3 Nr. 1/2): `listPvActualSlots`/`listLoadActualSlots`/
// `listBatteryActualSlots` (telemetry-store-pg.js:2638/2666/2686 @84694cce) und `writeForecastPoints` (:2561) gegen eine
// frische Datenbank (Schema + Migrationen wie server.js). Rust-Seite: tests/pg_slots.rs (gleiche Eingaben, eigene DB).
//   TZ=Europe/Berlin DVHUB_NODE_REF=<node-worktree>/dvhub node slots-node.mjs postgres://postgres:pw@127.0.0.1:32054/slots_node slots-node.json
import fs from 'node:fs';
import path from 'node:path';
const W = process.env.DVHUB_NODE_REF;
if (!W) throw new Error('DVHUB_NODE_REF fehlt');
const pg = (await import(path.join(W, 'node_modules/pg/lib/index.js'))).default;
const { createTelemetryStorePg, ensurePgSchema, runPendingMigrations } = await import(path.join(W, 'telemetry-store-pg.js'));
const [url, outFile] = process.argv.slice(2);

// energy_slots_15m: drei Reihen, je Slot teils local_live und vrm_import (local_live gewinnt), andere Quellen
// (werden gefiltert), NULL-Werte, Grenzen (start inklusive, end exklusive), krumme kWh-Werte.
const SLOTS = `
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit)
SELECT TIMESTAMPTZ '2026-12-07 22:00:00+00' + make_interval(mins => 15 * q), k, s, 'raw',
       CASE WHEN q % 11 = 7 THEN NULL ELSE round((0.0001 + q * 0.0137 + length(k) * 0.01 + length(s) * 0.001)::numeric, 6)::float8 END,
       'kWh'
FROM generate_series(0, 23) q, unnest(ARRAY['pv_total_w', 'load_power_w', 'battery_power_w', 'grid_import_w']) k,
     unnest(ARRAY['local_live', 'vrm_import', 'estimate']) s
WHERE NOT (s = 'local_live' AND q % 3 = 0) AND NOT (s = 'vrm_import' AND q % 5 = 1);
INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit)
VALUES ('2026-12-08 03:00:00+00', 'battery_power_w', 'vrm_import', 'raw', -0.30000000000000004, 'kWh'),
       ('2026-12-08 03:00:00+00', 'pv_total_w', 'vrm_import', 'raw', 1e-7, 'kWh')
ON CONFLICT (slot_start_utc, series_key, source_kind) DO UPDATE SET value_num = EXCLUDED.value_num;`;

const calls = [
  { fn: 'listPvActualSlots', series: 'pv_total_w', args: { start: '2026-12-07T22:00:00.000Z', end: '2026-12-08T04:00:00.000Z' } },
  { fn: 'listLoadActualSlots', series: 'load_power_w', args: { start: '2026-12-07T23:00:00Z', end: '2026-12-08T02:15:00.000Z' } },
  { fn: 'listBatteryActualSlots', series: 'battery_power_w', args: { start: '2026-12-08T00:00:00+01:00', end: '2026-12-08T05:00:00+01:00' } },
  { fn: 'listPvActualSlots', series: 'pv_total_w', args: { start: '2026-12-09T00:00:00.000Z', end: '2026-12-10T00:00:00.000Z' } },
  { fn: 'listLoadActualSlots', series: 'load_power_w', args: { start: 'kaputt', end: '2026-12-08T02:15:00.000Z' } },
];

// writeForecastPoints: Upsert über (forecast_type, ts_utc, forecast_for_date), meta mit Zahlen, die V8 anders schreibt
// als serde (1e21, 1.2345678901234568e20, 0.1 + 0.2), falsche Werte (fetchedAt null, source '', meta 0).
const FETCHED = '2026-12-08T09:00:00.000Z';
const batches = [
  [
    { forecastType: 'solar', tsUtc: '2026-12-08T11:00:00.000Z', valueW: 1234.5, fetchedAt: FETCHED, forecastForDate: '2026-12-08', meta: { big: 1e21, mid: 123456789012345680000, f: 0.1 + 0.2, n: 101, s: 'ä"x' } },
    { forecastType: 'solar', tsUtc: '2026-12-08T12:00:00+01:00', valueW: 0.1 + 0.2, fetchedAt: FETCHED, forecastForDate: '2026-12-08', source: 'vrm-x', meta: '' },
    { forecastType: 'consumption', tsUtc: '2026-12-08T11:15:00.000Z', valueW: null, fetchedAt: FETCHED, forecastForDate: null, source: '', meta: 0 },
    { forecastType: 'consumption', tsUtc: '2026-12-08T11:30:00.000Z', valueW: -7, fetchedAt: FETCHED, meta: [1, 2.5, 'a'] },
  ],
  // Zweiter Lauf: gleicher Schlüssel → value_w/fetched_at/source neu, meta_json bleibt.
  [
    { forecastType: 'solar', tsUtc: '2026-12-08T11:00:00.000Z', valueW: 999, fetchedAt: '2026-12-08T10:00:00.000Z', forecastForDate: '2026-12-08', source: 'neu', meta: { anders: true } },
  ],
  // Fehler im zweiten Punkt (forecast_type NOT NULL) → nichts geschrieben.
  [
    { forecastType: 'solar', tsUtc: '2026-12-08T13:00:00.000Z', valueW: 1, fetchedAt: FETCHED, forecastForDate: '2026-12-08' },
    { tsUtc: '2026-12-08T13:15:00.000Z', valueW: 2, fetchedAt: FETCHED, forecastForDate: '2026-12-08' },
  ],
  [],
];

const pool = new pg.Pool({ connectionString: url, max: 3 });
await ensurePgSchema(pool);
await runPendingMigrations(pool);
await pool.query(SLOTS);
const store = createTelemetryStorePg(pool, {});
const out = [];
for (const c of calls) {
  try {
    out.push({ ...c, out: JSON.parse(JSON.stringify(await store[c.fn](c.args))) });
  } catch (e) {
    out.push({ ...c, error: String(e.message) });
  }
}
const writes = [];
for (const b of batches) {
  try {
    writes.push({ points: b, out: await store.writeForecastPoints(b) });
  } catch (e) {
    writes.push({ points: b, error: e.code || String(e.message) });
  }
}
const table = (await pool.query(
  'SELECT forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source, meta_json FROM vrm_forecasts ORDER BY forecast_type, ts_utc'
)).rows.map((r) => ({ ...r, ts_utc: r.ts_utc.toISOString(), fetched_at: r.fetched_at.toISOString() }));
await pool.end();
fs.writeFileSync(outFile, JSON.stringify({ slots: SLOTS, calls: out, writes, table }, null, 1) + '\n');
console.log(`calls ${out.length}, writes ${writes.length}, table ${table.length}`);
