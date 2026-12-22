// Node-Seite des Preis-/Marktwert-Vergleichs: Eingaben schreiben, Abfragen ausführen, alles als JSON ablegen.
import fs from 'node:fs';
const W = process.env.NODE_REF_DIR;
if (!W) throw new Error('NODE_REF_DIR fehlt');
const { default: pg } = await import(`${W}/node_modules/pg/lib/index.js`);
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const [url, outFile] = process.argv.slice(2);
let seed = 7; const rnd = () => (seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648;
const iso = (ms) => new Date(ms).toISOString();
const r2 = (x) => Math.round(x * 100) / 100;

const samples = [];
// Preise: Stundenwerte bis 30.09.2025 22:00 UTC, danach Viertelstunden; zwei Quellen an einigen Stellen.
for (let t = Date.UTC(2025, 8, 29, 0); t < Date.UTC(2025, 8, 30, 22); t += 3600_000) {
  const v = r2(5 + rnd() * 30);
  samples.push({ seriesKey: 'price_ct_kwh', scope: 'forecast', source: 'price_api', quality: 'raw', ts: iso(t), resolutionSeconds: 3600, value: v, unit: 'ct/kWh' });
  samples.push({ seriesKey: 'price_eur_mwh', scope: 'forecast', source: 'price_api', quality: 'raw', ts: iso(t), resolutionSeconds: 3600, value: r2(v * 10), unit: 'EUR/MWh' });
  if (rnd() < 0.2) samples.push({ seriesKey: 'price_ct_kwh', scope: 'forecast', source: 'epex', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: r2(v + 1.37), unit: 'ct/kWh' });
}
for (let t = Date.UTC(2025, 8, 30, 22); t < Date.UTC(2025, 9, 1, 6); t += 900_000) {
  const v = r2(-3 + rnd() * 40);
  samples.push({ seriesKey: 'price_ct_kwh', scope: 'forecast', source: 'price_api', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: v, unit: 'ct/kWh' });
  if (rnd() < 0.7) samples.push({ seriesKey: 'price_eur_mwh', scope: 'forecast', source: 'price_api', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: r2(v * 10), unit: 'EUR/MWh' });
}
// Einzelne Stundenzeile mit Viertelstunden-Nachbarn (wird nicht erweitert) und eine NULL-Zeile.
samples.push({ seriesKey: 'price_ct_kwh', scope: 'forecast', source: 'price_api', quality: 'raw', ts: '2025-09-30T23:00:00.000Z', resolutionSeconds: 3600, value: 99.9, unit: 'ct/kWh' });
samples.push({ seriesKey: 'tariff_import_ct_kwh', scope: 'tariff', source: 'luox', quality: 'raw', ts: '2025-10-01T00:00:00.000Z', resolutionSeconds: 900, value: null, unit: 'ct/kWh' });
for (let t = Date.UTC(2025, 9, 1, 0); t < Date.UTC(2025, 9, 1, 3); t += 900_000) {
  samples.push({ seriesKey: 'tariff_import_ct_kwh', scope: 'tariff', source: 'luox', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: r2(20 + rnd() * 10), unit: 'ct/kWh' });
  samples.push({ seriesKey: 'luox_settlement_kwh', scope: 'settlement', source: 'luox', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: r2(rnd() * 3), unit: 'kWh', meta: { invoice: 'R-1' } });
}
// Energie: VRM-Import (scope history) je 15 min mit Schätz-/Unvollständig-Kennung, dazu eigene Werte (60 s).
const series = ['grid_import_w', 'grid_export_w', 'pv_total_w', 'battery_power_w', 'battery_charge_w', 'battery_discharge_w', 'load_power_w', 'solar_to_grid_w', 'second_battery_charge_w'];
const e0 = Date.UTC(2026, 11, 1, 10);
for (let s = 0; s < 8; s++) {
  const t = e0 + s * 900_000;
  for (const k of series) {
    const meta = rnd() < 0.3 ? { estimated: true } : (rnd() < 0.2 ? { incomplete: true } : null);
    if (k === 'second_battery_charge_w' && s % 2) continue;
    samples.push({ seriesKey: k, scope: 'history', source: 'vrm_import', quality: 'raw', ts: iso(t), resolutionSeconds: 900, value: Math.round(rnd() * 5000), unit: 'W', meta });
  }
  // eigene Werte: Slots 0–3 vollständig (15 × 60 s), 4–5 lückenhaft, 6–7 keine
  const n = s < 4 ? 15 : (s < 6 ? 6 : 0);
  for (let i = 0; i < n; i++) {
    for (const k of ['grid_import_w', 'grid_export_w', 'pv_total_w', 'load_power_w', 'battery_charge_w', 'second_battery_charge_w']) {
      samples.push({ seriesKey: k, scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(t + i * 60_000), resolutionSeconds: 60, value: Math.round(rnd() * 4000), unit: 'W', meta: null });
    }
  }
}

// Entdoppelung je Auflösung: mehrere 900-s-Zeilen in einem Viertelstunden-Fenster (Nicht-Energie-Reihe).
for (const [m, v] of [[0, 41], [5, 42], [7, 43], [20, 44], [31, 45]]) {
  samples.push({ seriesKey: 'soc_pct', scope: 'live', source: 'local_poll', quality: 'raw', ts: iso(e0 + m * 60_000), resolutionSeconds: 900, value: v, unit: '%' });
}
const marketUpserts = [];
for (let m = 1; m <= 12; m++) marketUpserts.push({ scope: 'monthly', key: `2025-${String(m).padStart(2, '0')}`, ctKwh: m === 3 ? 0 : r2(2 + rnd() * 6), source: m === 4 ? 'netztransparenz:confirmed-zero' : 'energy_charts', fetchedAt: '2026-01-05T10:00:00.000Z' });
marketUpserts[3].ctKwh = 0;
marketUpserts.push({ scope: 'annual', key: '2024', ctKwh: 6.24, source: 'energy_charts', fetchedAt: '2025-01-03T10:00:00.000Z' });
marketUpserts.push({ scope: 'annual', key: '2025', ctKwh: 4.61, source: 'netztransparenz', fetchedAt: '2026-01-05T10:00:00.000Z', lastAttemptAt: '2026-01-05T09:00:00.000Z', cooldownUntil: '2026-01-06T09:00:00.000Z' });
marketUpserts.push({ scope: 'running', key: '2026', ctKwh: 5.05, source: 'energy_charts', fetchedAt: '2026-12-01T10:00:00.000Z' });
marketUpserts.push({ scope: 'monthly', key: '2026-01', ctKwh: 7.7, source: 'energy_charts', fetchedAt: '2026-02-03T10:00:00.000Z', status: 'error', error: 'kaputt' });
marketUpserts.push({ scope: 'monthly', key: '2026-02', ctKwh: 3.3, fetchedAt: '2026-03-03T10:00:00.000Z' });
marketUpserts.push({ scope: 'monthly', key: '2025-05', ctKwh: 4.44, source: 'netztransparenz', fetchedAt: '2026-01-06T10:00:00.000Z' }); // Überschreiben
const attempts = [
  { year: 2025, attemptedAt: '2026-01-05T09:00:00.000Z', status: 'official', error: null },
  { year: 2026, attemptedAt: '2026-12-01T09:00:00.000Z', cooldownUntil: '2026-12-01T15:00:00.000Z', status: 'error', error: 'timeout' },
  { year: 2026, attemptedAt: '2026-12-02T09:00:00.000Z', cooldownUntil: '2026-12-02T15:00:00.000Z', status: 'error', error: 'HTTP 503' },
  { year: 'kein Jahr', attemptedAt: '2026-12-02T09:00:00.000Z' },
];

const calls = [
  ['listSeriesSamples', { seriesKey: 'price_ct_kwh', scope: 'forecast', start: '2025-09-30T20:00:00.000Z', end: '2025-10-01T01:00:00.000Z' }],
  ['listSeriesSamples', { seriesKey: 'price_ct_kwh' }],
  ['listSeriesSamples', { seriesKey: 'tariff_import_ct_kwh', scope: 'tariff', start: '2025-10-01T00:00:00Z' }],
  ['listSeriesSamples', { seriesKey: 'luox_settlement_kwh', scope: 'settlement', end: '2025-10-01T02:00:00+02:00' }],
  ['listSeriesSamples', { seriesKey: 'grid_import_w', start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T10:30:00.000Z' }],
  ['listPriceSlots', { start: '2025-09-30T18:00:00.000Z', end: '2025-10-01T02:00:00.000Z' }],
  ['listPriceSlots', { start: '2025-09-29T00:00:00.000Z', end: '2025-10-01T06:00:00.000Z', bucketSeconds: 3600 }],
  ['listPriceSlots', { start: '2025-09-30T21:10:00.000Z', end: '2025-09-30T23:40:00.000Z', bucketSeconds: 1800 }],
  ['listPriceSlots', { start: '2024-01-01T00:00:00.000Z', end: '2024-01-02T00:00:00.000Z' }],
  ['listMaterializedEnergySlots', { start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T12:00:00.000Z' }],
  ['listMaterializedEnergySlots', { start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T12:00:00.000Z', sourceKinds: ['local_live', 'vrm_import'] }],
  ['listMaterializedEnergySlots', { start: '2026-12-01T10:30:00.000Z', end: '2026-12-01T11:00:00.000Z', sourceKinds: ['vrm_import'] }],
  ['getTelemetryBounds', {}],
  ['listSolarMarketValuesForYear', { year: 2024 }],
  ['listSolarMarketValuesForYear', { year: 2025 }],
  ['listSolarMarketValuesForYear', { year: 2026 }],
  ['listSolarMarketValuesForYear', { year: 2027 }],
];

const pool = new pg.Pool({ connectionString: url, max: 3 });
const store = createTelemetryStorePg(pool, {});
await store.refreshLiveTables({ force: true });
await store.writeSamples(samples);
for (const u of marketUpserts) await store.upsertSolarMarketValue(u);
for (const a of attempts) await store.markSolarMarketValueAttempt(a);
const qs = [
  { seriesKeys: ['grid_import_w', 'pv_total_w'], start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T12:00:00.000Z' },
  { seriesKeys: ['grid_import_w', 'pv_total_w', 'grid_export_w'], start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T12:00:00.000Z', bucketSec: 300 },
  { seriesKeys: ['grid_import_w', 'load_power_w'], start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T11:00:00.000Z', maxResolution: 60 },
  { seriesKeys: ['load_power_w', 'grid_export_w'], start: '2026-12-01T07:30:00.000Z', end: '2026-12-01T11:00:00.000Z' },
  { seriesKeys: ['load_power_w', 'grid_export_w', 'soc_pct'], start: '2026-12-01T07:30:00.000Z', end: '2026-12-01T11:00:00.000Z', bucketSec: 900 },
  { seriesKeys: ['load_power_w', 'grid_export_w'], start: '2026-12-01T08:00:00.000Z', end: '2026-12-01T08:20:00.000Z', bucketSec: 60, maxResolution: 60 },
  { seriesKeys: ['price_ct_kwh'], start: '2025-09-29T00:00:00.000Z', end: '2025-09-29T06:00:00.000Z', maxResolution: 3600 },
  { seriesKeys: ['soc_pct', 'grid_import_w'], start: '2026-12-01T10:00:00.000Z', end: '2026-12-01T10:45:00.000Z' },
  { seriesKeys: [], start: '2025-09-29T00:00:00.000Z', end: '2025-09-29T06:00:00.000Z' },
];
const out = [];
if (process.env.TIERS_SQL) await pool.query(fs.readFileSync(process.env.TIERS_SQL, 'utf8'));
for (const a of qs) out.push({ fn: 'querySeries', args: a, out: JSON.parse(JSON.stringify(await store.querySeries(a))) });
for (const [fn, args] of calls) out.push({ fn, args, out: await store[fn](args) });
fs.writeFileSync(outFile, JSON.stringify({ samples, marketUpserts, attempts, calls: out }, null, 1));
console.log('ok', samples.length, 'Zeilen,', out.length, 'Abfragen');
await pool.end();
