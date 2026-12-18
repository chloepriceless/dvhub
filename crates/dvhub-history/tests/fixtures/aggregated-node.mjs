// Rohdaten-Ausweichpfad der Historie (Node @84694cce `telemetry-store-pg.js` `listAggregatedEnergySlots`, 1339–1420):
// erfundene Rohzeilen über eine Attrappen-Datenbank, aufgezeichnet werden SQL-Text, Parameter und Ergebnis.
// Nur erfundene Werte. Aufruf:
//   TZ=Europe/Berlin node aggregated-node.mjs <node-dvhub-dir> ../data/aggregated-node.json.gz
import fs from 'node:fs';
import zlib from 'node:zlib';

const [W, outFile] = process.argv.slice(2);
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const { setLiveTablesReady } = await import(`${W}/services/live-minutes.js`);

const SERIES = [
  'grid_import_w', 'grid_export_w', 'grid_total_w', 'pv_total_w', 'pv_ac_w',
  'battery_power_w', 'battery_charge_w', 'battery_discharge_w', 'load_power_w',
  'vrm_solar_yield_w', 'vrm_site_consumption_w', 'vrm_grid_import_ref_w', 'vrm_grid_export_ref_w',
  'vrm_consumption_input_w', 'vrm_consumption_output_w', 'self_consumption_w',
  'solar_direct_use_w', 'solar_to_battery_w', 'solar_to_grid_w',
  'grid_direct_use_w', 'grid_to_battery_w', 'battery_direct_use_w', 'battery_to_grid_w',
  'second_battery_charge_w', 'second_battery_discharge_w', 'second_solar_to_battery_w', 'second_grid_to_battery_w',
  'second_battery_to_grid_w', 'second_battery_direct_use_w', 'battery_to_second_battery_w', 'second_battery_to_battery_w'
];
const T0 = Date.parse('2026-11-15T10:00:00.000Z');

// Deterministischer Zufall (mulberry32).
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
const pick = (r, list) => list[Math.floor(r() * list.length)];

function row(series, scope, ms, res, value, meta = null) {
  return { series_key: series, scope, ts_utc: new Date(ms).toISOString(), resolution_seconds: res, value_num: value, meta_json: meta };
}

// Vollständige eigene Viertelstunde: 5-s-Proben.
function fullLocal(series, start, value, { step = 5, meta = null, count = null } = {}) {
  const out = [];
  const n = count ?? Math.floor(900 / step);
  for (let i = 0; i < n; i += 1) out.push(row(series, 'live', start + i * step * 1000, step, value + (i % 7) * 0.5, meta));
  return out;
}

const scenarios = [];
function add(name, rows, { ready = false, bucket = 900, scopes = ['history', 'live'], start = T0 - 3600_000, end = T0 + 7200_000 } = {}) {
  scenarios.push({ name, rows, ready, bucket, scopes, start: new Date(start).toISOString(), end: new Date(end).toISOString() });
}

add('leer', []);
add('nur-lokal-vollstaendig', [
  ...fullLocal('grid_import_w', T0, 1200),
  ...fullLocal('pv_total_w', T0, 5400, { meta: { provenance: 'estimated' } }),
  ...fullLocal('second_battery_charge_w', T0, 800),
  ...fullLocal('battery_power_w', T0, -300, { meta: { incomplete: true } })
]);
add('vrm-fuellt-luecke', [
  ...fullLocal('grid_import_w', T0, 1000, { count: 60 }),
  row('grid_import_w', 'history', T0, 900, 777),
  ...fullLocal('second_battery_discharge_w', T0, 400),
  row('battery_charge_w', 'history', T0 + 900_000, 900, 2500),
  ...fullLocal('battery_charge_w', T0 + 900_000, 2000, { count: 100 })
]);
add('lokal-vollstaendig-schlaegt-vrm', [
  ...fullLocal('grid_export_w', T0, 3000),
  row('grid_export_w', 'history', T0, 900, 9999, { provenance: 'estimated' }),
  ...fullLocal('second_battery_to_grid_w', T0, 100)
]);
add('veraltet-zaehlt-nicht', [
  ...fullLocal('load_power_w', T0, 600, { meta: { stale: true } }),
  row('load_power_w', 'history', T0, 900, 650),
  ...fullLocal('load_power_w', T0 + 900_000, 600, { meta: '{"stale":false}' }),
  row('load_power_w', 'history', T0 + 900_000, 900, 650)
]);
add('akku-leistung-exakt', [
  row('battery_power_w', 'history', T0, 900, -500, { provenance: 'estimated' }),
  row('battery_charge_w', 'history', T0, 900, 500),
  row('battery_discharge_w', 'history', T0, 900, 0),
  row('battery_power_w', 'history', T0 + 900_000, 900, -500, { provenance: 'estimated' }),
  row('battery_charge_w', 'history', T0 + 900_000, 900, 500),
  ...fullLocal('battery_discharge_w', T0 + 900_000, 0)
]);
add('rundung-und-gewichte', [
  row('battery_power_w', 'live', T0, 5, -0.01),
  row('grid_total_w', 'live', T0, null, 120.5),
  row('grid_total_w', 'live', T0 + 5000, 0, 80.25),
  row('pv_ac_w', 'live', T0, 91, 4000),
  row('pv_ac_w', 'history', T0, 900, 3000),
  row('self_consumption_w', 'live', T0, 60, 1234.5678),
  row('self_consumption_w', 'live', T0 + 60_000, 30, 1300.12)
]);
add('unsortiert-und-text-meta', [
  row('grid_import_w', 'live', T0 + 1800_000, 60, 200, '{"provenance":"estimated"}'),
  row('grid_import_w', 'live', T0, 60, 100, 'kaputt'),
  row('grid_import_w', 'live', T0 + 900_000, 60, 150, { incomplete: true }),
  row('vrm_solar_yield_w', 'history', T0 - 900_000, 900, 42)
]);
add('bereit-eine-scope', [...fullLocal('grid_import_w', T0, 1000)], { ready: true, scopes: ['live'] });
add('ohne-scopes-stunden-bucket', [...fullLocal('grid_import_w', T0, 1000), row('grid_import_w', 'history', T0, 900, 5)], { scopes: null, bucket: 3600 });

const RES = [null, 0, 1, 5, 5, 5, 10, 60, 61, 90, 91, 300, 900];
const METAS = [null, null, null, { provenance: 'estimated' }, { incomplete: true }, { stale: true }, '{"stale":true}', { provenance: 'measured' }, '"x"'];
for (let seed = 1; seed <= 40; seed += 1) {
  const r = rng(seed);
  const rows = [];
  const keys = SERIES.slice(0, 3 + Math.floor(r() * SERIES.length));
  const n = 20 + Math.floor(r() * 600);
  for (let i = 0; i < n; i += 1) {
    const ms = T0 + Math.floor(r() * 4 * 900) * 1000;
    const res = pick(r, RES);
    const value = Math.round((r() * 8000 - 2000) * 1000) / 1000;
    rows.push(row(pick(r, keys), r() < 0.25 ? 'history' : 'live', ms, res, value, pick(r, METAS)));
  }
  // Dichte eigene Strecken, damit die Abdeckung auch einmal reicht.
  if (seed % 3 === 0) rows.push(...fullLocal(pick(r, keys), T0 + 900_000, 1500));
  if (seed % 4 === 0) rows.push(...fullLocal('battery_charge_w', T0, 900), ...fullLocal('battery_discharge_w', T0, 0), ...fullLocal('battery_power_w', T0, -900, { meta: { provenance: 'estimated' } }));
  rows.sort((a, b) => a.ts_utc.localeCompare(b.ts_utc));
  add(`zufall-${seed}`, rows, { bucket: seed % 5 === 0 ? 300 : 900 });
}

const out = [];
for (const s of scenarios) {
  const calls = [];
  const pool = {
    async query(sql, params) {
      calls.push({ sql, params });
      if (sql.includes('weight_s AS resolution_seconds')) {
        return { rows: s.rows.map((x) => ({ ...x, ts_utc: new Date(x.ts_utc) })) };
      }
      return { rows: [] };
    },
    connect() { throw new Error('kein connect'); }
  };
  setLiveTablesReady(s.ready);
  const store = createTelemetryStorePg(pool, {});
  const args = { start: s.start, end: s.end, bucketSeconds: s.bucket };
  if (s.scopes) args.scopes = s.scopes;
  const result = await store.listAggregatedEnergySlots(args);
  out.push({ ...s, calls, result });
}
setLiveTablesReady(false);
fs.writeFileSync(outFile, zlib.gzipSync(JSON.stringify(out)));
console.log(`${out.length} Szenarien, ${out.reduce((a, s) => a + s.result.length, 0)} Slots`);
