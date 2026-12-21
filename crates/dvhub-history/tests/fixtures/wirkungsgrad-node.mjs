// Node-Seite der Wirkungsgrad-Vektoren (services/inverter-efficiency/{daily,storage,curve,calibrator}.js @84694cce):
// Tagesjobs und Kurve gegen eine Attrappen-Datenbank (Abfragen mit SQL-Text und Parametern, Antworten nach Drehbuch)
// und reine Funktionen über synthetische Eingaben. Nur erfundene Werte. Aufruf:
//   TZ=Europe/Berlin node wirkungsgrad-node.mjs <node-dvhub-dir> ../data/wirkungsgrad-node.json.gz
import fs from 'node:fs';
import os from 'node:os';
import zlib from 'node:zlib';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, outFile] = process.argv.slice(2);
const imp = (p) => import(pathToFileURL(path.join(dir, p)).href);
const daily = await imp('services/inverter-efficiency/daily.js');
const storage = await imp('services/inverter-efficiency/storage.js');
const curve = await imp('services/inverter-efficiency/curve.js');
const calib = await imp('services/inverter-efficiency/calibrator.js');
const live = await imp('services/live-minutes.js');

// Fester Zufall (mulberry32), damit die Vektoren reproduzierbar sind.
function rng(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

// Ein Paket mit erfundenen Proben (zwei Reihen im Tag, eine außerhalb, eine ungültig, eine veraltet).
const t0 = Date.parse('2026-11-14T23:00:00Z');
const sample = (k, dt, v, extra = {}) => ({ seriesKey: k, scope: 'live', source: 'local_poll', quality: 'raw',
  ts: new Date(t0 + dt).toISOString(), resolutionSeconds: 5, value: v, unit: 'W', ...extra });
const pack = live.packRows([
  sample('battery_power_w', 5000, -2500), sample('battery_power_w', 10000, -2510.5),
  sample('load_power_w', 5000, 2300), sample('load_power_w', 10000, null),
  sample('grid_import_w', -5000, 1), sample('pv_dc_w', 15000, 7, { quality: 'invalid' }),
  sample('battery_soc_pct', 20000, 55, { meta: { stale: true } }), sample('unbekannt_w', 5000, 1),
]).toString('hex');

const binRows = [
  { bin: 0, ac_wh: 12.5, dc_wh: '14.25', seconds: 900, samples: 180 },
  { bin: 3, ac_wh: 40.125, dc_wh: 44, seconds: 1200.5, samples: 240 },
  { bin: 16, ac_wh: 800, dc_wh: 830.75, seconds: 600, samples: 120 },
  { bin: 17, ac_wh: null, dc_wh: 'x', seconds: 5, samples: 1 },
];
const storageRow = { charge_dc_wh: 5000.5, pv_to_batt_wh: '2000', conv_to_batt_wh: 3000.5, ac_in_wh: 3300, discharge_dc_wh: 4000,
  ac_out_wh: 3700.25, charge_all_wh: 5100, discharge_all_wh: 4100, converter_loss_wh: 640.125, soc_delta_pct: '-3.5',
  soc_intervals: 17000, soc_seconds: 85000, seconds: 86000, samples: 17200 };

// Drehbuch: erste passende Zeile (Teiltext im SQL) liefert rows bzw. wirft error; `times` begrenzt die Treffer.
const scenarios = [
  { name: 'daily-erster-lauf', kind: 'daily', ready: false, cfg: {}, now: '2026-11-15T10:30:00Z', runs: 2,
    script: [
      { match: 'AS a,', rows: [{ a: '2026-11-14T23:00:00.000Z', b: '2026-11-15T23:00:00.000Z' }] },
      { match: 'FROM telemetry_raw_packs', error: { code: '42P01', message: 'relation "telemetry_raw_packs" does not exist' } },
      { match: 'width_bucket', rows: binRows },
      { match: 'first_day', rows: [{ first_day: '2026-11-10' }] },
      { match: 'generate_series', rows: [{ day: '2026-11-13' }, { day: '2026-11-11' }], times: 1 },
      { match: 'generate_series', rows: [] },
    ] },
  { name: 'daily-pakete-utc', kind: 'daily', ready: true, cfg: { timeZone: 'UTC', optimizer: { inverterMaxPowerW: 5000 } },
    now: '2026-11-15T00:30:00Z', runs: 1,
    script: [
      { match: 'AS a,', rows: [{ a: '2026-11-14T23:00:00.000Z', b: '2026-11-15T23:00:00.000Z' }] },
      { match: 'FROM telemetry_raw_packs', rows: [{ hex: pack }, { hex: 'ffff00' }] },
      { match: 'width_bucket', rows: [] },
      { match: 'first_day', rows: [{ first_day: null }] },
    ] },
  { name: 'daily-fehler', kind: 'daily', ready: false, cfg: {}, now: '2026-03-29T01:30:00Z', runs: 2,
    script: [
      { match: 'AS a,', rows: [{ a: '2026-03-28T23:00:00.000Z', b: '2026-03-29T22:00:00.000Z' }] },
      { match: 'FROM telemetry_raw_packs', rows: [] },
      { match: 'width_bucket', rows: binRows, times: 2 },
      { match: 'width_bucket', error: { code: '57014', message: 'canceling statement due to statement timeout' } },
      { match: 'first_day', rows: [{ first_day: '2026-03-01' }] },
      { match: 'generate_series', rows: [{ day: '2026-03-20' }] },
    ] },
  { name: 'storage-messbar', kind: 'storage', ready: false, cfg: { manufacturer: 'victron' }, now: '2026-11-15T10:30:00Z', runs: 2,
    script: [
      { match: 'AS a,', rows: [{ a: '2026-11-14T23:00:00.000Z', b: '2026-11-15T23:00:00.000Z' }] },
      { match: 'FROM telemetry_raw_packs', rows: [] },
      { match: 'make_interval', rows: [storageRow], times: 2 },
      { match: 'make_interval', rows: [{}] },
      { match: 'first_day', rows: [{ first_day: '2026-11-10' }] },
      { match: 'generate_series', rows: [{ day: '2026-11-12' }] },
    ] },
  { name: 'storage-nicht-messbar', kind: 'storage', ready: false, cfg: { manufacturer: 'fronius' }, now: '2026-11-15T10:30:00Z',
    runs: 1, script: [] },
  { name: 'storage-alles-da', kind: 'storage', ready: true, cfg: {}, now: '2026-11-15T10:30:00Z', runs: 1,
    script: [
      { match: 'AS a,', rows: [{ a: null, b: null }] },
      { match: 'make_interval', rows: [storageRow] },
      { match: 'first_day', rows: [{ first_day: '2026-11-15' }] },
    ] },
];

// Kurven-Zeilen: 20 Tage × einige Bins, dazu Fremdzeilen außerhalb des Fensters.
function curveRows(seed, { days = 20, lowLoad = true, eta = 0.93 } = {}) {
  const r = rng(seed);
  const rows = [];
  for (let d = 0; d < days; d++) {
    const day = new Date(Date.parse('2026-10-01T00:00:00Z') + d * 86400000).toISOString().slice(0, 10);
    for (const bin of [0, 1, 2, 4, 7, 9, 12, 16]) {
      if (!lowLoad && bin < 3) continue;
      const dc = 50 + r() * 400;
      rows.push({ day, bin, ac_wh: dc * (eta - 0.05 * r()), dc_wh: dc, seconds: 600 + Math.floor(r() * 9000) });
    }
  }
  rows.push({ day: '2025-01-01', bin: 3, ac_wh: 1, dc_wh: 2, seconds: 5000 });
  return rows;
}
const win = { from: '2026-06-03', to: '2026-11-29' };
const calibScenarios = [
  { name: 'kurve-ok', cfg: {}, now: '2026-12-01T08:00:00Z', file: true,
    refreshes: [curveRows(1), curveRows(1), curveRows(2)] },
  { name: 'kurve-ohne-schwachlast', cfg: { optimizer: { inverterMaxPowerW: 24000 } }, now: '2026-12-01T08:00:00Z', file: false,
    refreshes: [curveRows(3, { lowLoad: false }), curveRows(3, { eta: 1.04 }), curveRows(4, { days: 10 })] },
  { name: 'kurve-ohne-datenbank', cfg: {}, now: '2026-12-01T08:00:00Z', file: false, refreshes: [null] },
];

async function runScenario(s) {
  live.setLiveTablesReady(s.ready);
  const rec = { name: s.name, kind: s.kind, ready: s.ready, cfg: s.cfg, now: s.now, runs: s.runs, script: s.script,
    calls: [], results: [], logs: [] };
  const used = s.script.map(() => 0);
  const db = {
    async query(sql, params = []) {
      rec.calls.push({ sql, params });
      const i = s.script.findIndex((e, k) => sql.includes(e.match) && (e.times == null || used[k] < e.times));
      if (i < 0) return { rows: [] };
      used[i] += 1;
      const e = s.script[i];
      if (e.error) throw Object.assign(new Error(e.error.message), { code: e.error.code });
      return { rows: (e.rows || []).map((r) => (r.hex ? { data: Buffer.from(r.hex, 'hex') } : r)) };
    },
  };
  const opts = { getDb: () => db, getCfg: () => s.cfg, pushLog: (event, data) => rec.logs.push({ event, data }) };
  const job = s.kind === 'daily' ? daily.createInverterEfficiencyDaily(opts) : storage.createStorageEfficiencyDaily(opts);
  for (let k = 0; k < s.runs; k++) {
    const res = await job.runOnce({ now: new Date(s.now) });
    rec.results.push(s.kind === 'storage' ? { ...res, backfillDone: job.isBackfillDone() } : res);
  }
  return rec;
}

async function runCalib(s) {
  const rec = { name: s.name, cfg: s.cfg, now: s.now, file: s.file, refreshes: s.refreshes, calls: [], results: [], logs: [],
    files: [], changes: 0 };
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'p12-kurve-'));
  const filePath = s.file ? path.join(tmp, 'inverter-curve.json') : null;
  let rows = null;
  const db = { async query(sql, params) { rec.calls.push({ sql, params }); return { rows }; } };
  const c = calib.createInverterCurveCalibrator({
    getDb: () => (rows === null ? null : db), getCfg: () => s.cfg, filePath,
    onChange: () => { rec.changes += 1; }, pushLog: (event, data) => rec.logs.push({ event, data }),
  });
  for (const r of s.refreshes) {
    rows = r;
    const res = await c.refresh({ now: new Date(s.now) });
    rec.results.push(res);
    rec.files.push(filePath ? fs.readFileSync(filePath, 'utf8') : null);
  }
  fs.rmSync(tmp, { recursive: true, force: true });
  return rec;
}

// Reine Funktionen.
const fns = [];
const r = rng(42);
for (let k = 0; k < 400; k++) {
  const y = new Date(Date.parse('2025-06-01T00:00:00Z') + Math.floor(r() * 900) * 86400000).toISOString().slice(0, 10);
  fns.push({ fn: 'curveWindow', args: [y], result: curve.curveWindow(y) });
}
const pick = (a) => a[Math.floor(r() * a.length)];
for (let k = 0; k < 300; k++) {
  const days = Math.floor(r() * 40);
  const rows = [];
  for (let d = 0; d < days; d++) {
    const day = `2026-${pick(['05', '06', '09', '11'])}-${String(1 + Math.floor(r() * 28)).padStart(2, '0')}`;
    for (let n = Math.floor(r() * 6); n > 0; n--) {
      const dc = r() < 0.05 ? pick([0, -3, null, '17.5']) : r() * 900;
      const ac = typeof dc === 'number' && dc > 0 ? dc * (0.5 + r() * 0.6) : pick([5, '3', null]);
      rows.push({ day: r() < 0.03 ? `${day}T00:00:00` : day, bin: r() < 0.03 ? '4.7' : Math.floor(r() * 18),
        ac_wh: ac, dc_wh: dc, seconds: r() < 0.05 ? pick([0, null, -1]) : Math.floor(r() * (r() < 0.5 ? 4000 : 60000)) / 3 });
    }
  }
  const pnomW = pick([24000, 24000, 10000, '5000', 0, null, 3333.3]);
  const window = r() < 0.4 ? null : win;
  fns.push({ fn: 'fitInverterCurve', args: [rows, pnomW, window], result: curve.fitInverterCurve(rows, { pnomW, window }) });
}
for (let k = 0; k < 200; k++) {
  const n = Math.floor(r() * 5);
  const pts = [];
  let x = 0;
  for (let i = 0; i < n; i++) { x += 0.01 + r() * 0.3; pts.push([Math.round(x * 1e4) / 1e4, Math.round((0.7 + r() * 0.29) * 1e3) / 1e3]); }
  const f = r() * 1.3 - 0.1;
  fns.push({ fn: 'etaAt', args: [pts, f], result: curve.etaAt(pts, f) });
}
for (const cfg of [{}, { optimizer: { inverterMaxPowerW: 24000 } }, { optimizer: { inverterEfficiencyAuto: false } }]) {
  fns.push({ fn: 'bucketBoundsW', args: [cfg], result: daily.bucketBoundsW(cfg) });
}
for (let b = -1; b <= 18; b++) fns.push({ fn: 'bucketOfBin', args: [b], result: daily.bucketOfBin(b) ?? null });
for (const [ms, tz] of [[Date.parse('2026-03-29T00:59:59Z'), 'Europe/Berlin'], [Date.parse('2026-10-24T22:00:00Z'), 'Europe/Berlin'],
  [Date.parse('2026-10-24T21:59:59Z'), 'Europe/Berlin'], [Date.parse('2026-12-31T23:30:00Z'), 'UTC']]) {
  fns.push({ fn: 'localDateString', args: [ms, tz], result: daily.localDateString(new Date(ms), tz) });
}

const out = { scenarios: [], calib: [], fns };
for (const s of scenarios) out.scenarios.push(await runScenario(s));
for (const s of calibScenarios) out.calib.push(await runCalib(s));
fs.writeFileSync(outFile, zlib.gzipSync(JSON.stringify(out), { level: 9 }));
console.log(`Szenarien ${out.scenarios.length}, Kurve ${out.calib.length}, Funktionen ${fns.length}`);
