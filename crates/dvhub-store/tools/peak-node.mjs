#!/usr/bin/env node
// Soll für `crates/dvhub-store/tests/pg_spitzen.rs`: Node `createTelemetryStorePg(pool)` @84694cce –
// `getGridImportPeak` und `getPeakBillingMonths` auf einer frischen Datenbank (Tabelle `energy_slots_15m` wie
// Node ensureSchema) mit festen Viertelstunden (zwei Quellen je Slot, NULL-Werte, Akku-Entladung nur in manchen
// Slots, Monatsgrenze in Ortszeit, andere Reihen/Quellen, die nicht zählen dürfen).
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-store/tools/peak-node.mjs <…/dvhub> 127.0.0.1:30440:<pw> \
//     > crates/dvhub-store/tests/fixtures/spitzen-node.json
import path from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const dvhub = path.resolve(process.argv[2]);
const [host, port, password] = process.argv[3].split(':');
const require = createRequire(path.join(dvhub, 'package.json'));
const pg = require('pg');
const { createTelemetryStorePg } = await import(pathToFileURL(path.join(dvhub, 'telemetry-store-pg.js')).href);
const admin = new pg.Client({ host, port: Number(port), user: 'postgres', password, database: 'postgres' });
await admin.connect();
await admin.query('DROP DATABASE IF EXISTS p04_peak_node WITH (FORCE)');
await admin.query('CREATE DATABASE p04_peak_node');
await admin.end();
const pool = new pg.Pool({ host, port: Number(port), user: 'postgres', password, database: 'p04_peak_node', max: 2 });
await pool.query(`CREATE TABLE energy_slots_15m (
      id BIGSERIAL PRIMARY KEY, slot_start_utc TIMESTAMPTZ NOT NULL, series_key TEXT NOT NULL, source_kind TEXT NOT NULL,
      quality TEXT NOT NULL, value_num DOUBLE PRECISION, unit TEXT, meta_json TEXT,
      created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
      UNIQUE(slot_start_utc, series_key, source_kind))`);
let seed = 4404;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const rows = [];
// 30.09. 20:00 UTC … 02.11. 04:00 UTC: Monatswechsel Sep/Okt und Okt/Nov in Ortszeit, Zeitumstellung 25.10.
const t0 = Date.UTC(2026, 8, 30, 20, 0, 0);
const t1 = Date.UTC(2026, 10, 2, 4, 0, 0);
for (let t = t0; t < t1; t += 900_000 * (1 + Math.floor(rnd() * 7))) {
  const slot = new Date(t).toISOString();
  const local = Math.round(rnd() * 3000) / 1000;
  if (rnd() < 0.8) rows.push([slot, 'grid_import_w', 'local_live', rnd() < 0.03 ? null : local]);
  if (rnd() < 0.4) rows.push([slot, 'grid_import_w', 'vrm_import', Math.round((local + (rnd() - 0.3)) * 1000) / 1000]);
  if (rnd() < 0.1) rows.push([slot, 'grid_import_w', 'estimated', 9.999]);
  if (rnd() < 0.5) rows.push([slot, 'battery_discharge_w', pick(['local_live', 'vrm_import']), Math.round(rnd() * 2000) / 1000]);
  if (rnd() < 0.05) rows.push([slot, 'grid_export_w', 'local_live', 7.5]);
}
function pick(xs) { return xs[Math.floor(rnd() * xs.length)]; }
// gleiche Spitze zweimal: der frühere Slot gewinnt
// Spitze ohne Akku-Wert in derselben Viertelstunde: zählt mit Akku 0 (COALESCE)
rows.push(['2026-10-22T12:00:00.000Z', 'grid_import_w', 'vrm_import', 5.5]);
rows.push(['2026-10-14T10:00:00.000Z', 'grid_import_w', 'vrm_import', 4.25], ['2026-10-03T07:15:00.000Z', 'grid_import_w', 'vrm_import', 4.25]);
for (const r of rows) {
  await pool.query(`INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
    VALUES ($1, $2, $3, 'raw', $4) ON CONFLICT DO NOTHING`, r);
}
const store = createTelemetryStorePg(pool);
const calls = [
  ['getGridImportPeak', { start: '2026-09-30T22:00:00.000Z', end: '2026-10-31T23:00:00.000Z' }],
  ['getGridImportPeak', { start: '2026-10-01T00:00:00.000Z', end: '2026-10-03T00:00:00.000Z' }],
  ['getGridImportPeak', { start: Date.UTC(2026, 9, 20), end: Date.UTC(2026, 9, 21) }],
  ['getGridImportPeak', { start: '2027-01-01T00:00:00.000Z', end: '2027-02-01T00:00:00.000Z' }],
  ['getPeakBillingMonths', { start: '2026-01-01T00:00:00.000Z', end: '2027-01-01T00:00:00.000Z' }],
  ['getPeakBillingMonths', { start: '2026-09-30T22:00:00.000Z', end: '2026-10-31T23:00:00.000Z', timeZone: 'UTC' }],
  ['getPeakBillingMonths', { start: '2026-10-05T00:00:00.000Z', end: '2026-10-06T00:00:00.000Z', timeZone: 'Europe/Berlin' }],
  ['getPeakBillingMonths', { start: '2027-01-01T00:00:00.000Z', end: '2027-02-01T00:00:00.000Z' }],
  ['getGridImportPeak', { start: 'kaputt', end: '2027-02-01T00:00:00.000Z' }],
];
const out = [];
for (const [fn, args] of calls) {
  let result; let error = null;
  try { result = await store[fn](args); } catch (e) { error = e?.message || String(e); }
  out.push({ fn, args, result: result === undefined ? null : JSON.parse(JSON.stringify(result)), error });
}
await pool.end();
console.log(JSON.stringify({ rows, calls: out }, null, 1));
