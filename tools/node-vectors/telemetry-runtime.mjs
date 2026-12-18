// telemetry-runtime.js der gepinnten Referenz: buildLiveTelemetrySamples, liveSnapshotStale, acPvTotalW über
// handgemachte und gewürfelte Zustände (ohne monotone Marken: Wanduhr-Zweig).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/telemetry-runtime.mjs > testdata/vectors/telemetry_runtime.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'telemetry-runtime.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const T = await import(path.join(REF, 'telemetry-runtime.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const TS_MS = 1_765_000_000_000;
const ts = new Date(TS_MS).toISOString();
const FIELDS = ['soc', 'batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W', 'selfConsumptionW',
  'selfConsumptionMeasuredW', 'gridImportW', 'gridExportW', 'batteryChargeW', 'batteryDischargeW', 'pvTotalW', 'solarDirectUseW',
  'solarToBatteryW', 'solarToGridW', 'gridDirectUseW', 'gridToBatteryW', 'batteryDirectUseW', 'batteryToGridW', 'secondBatteryChargeW',
  'secondBatteryDischargeW', 'secondSolarToBatteryW', 'secondGridToBatteryW', 'secondBatteryToGridW', 'secondBatteryDirectUseW',
  'secondBatterySocPct', 'batteryToSecondBatteryW', 'secondBatteryToBatteryW', 'gridSetpointW', 'minSocPct', 'batteryGridShareWh',
  'batteryGridSharePct', 'batteryGridShareToHomeW', 'batteryGridShareToGridW'];
const ENERGY = ['batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W', 'selfConsumptionW'];

let seed = 7;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const age = () => (rnd() < 0.85 ? Math.floor(rnd() * 80_000) : 90_000 + Math.floor(rnd() * 30_000));
const VALUES = [null, undefined, 0, -0.5, 1234.5678, '17', '', 'x', true, 3e9, -250];

function randomCase(i) {
  const victron = { errors: {}, fieldUpdatedAt: {}, fieldSourceAt: {} };
  for (const f of FIELDS) { const v = pick(VALUES); if (v !== undefined) victron[f] = v; }
  for (const f of ENERGY) {
    if (rnd() < 0.03) victron.errors[f] = 'modbus timeout';
    if (rnd() < 0.6) victron.fieldUpdatedAt[f] = TS_MS - age();
    if (rnd() < 0.15) victron.fieldSourceAt[f] = TS_MS - age();
  }
  if (rnd() < 0.03) victron.unknownFields = [pick(ENERGY)];
  if (rnd() < 0.04) victron.freeze = { active: true, reasons: pick([[], ['identical_values'], ['soc_no_step'], undefined]) };
  if (rnd() < 0.05) victron.freezeSuspect = { active: rnd() < 0.5, reasons: ['identical_values'] };
  if (rnd() < 0.3) {
    victron.mppt = [{ n: 1, w: 512.25, v: pick([null, 401.5]), a: pick([null, 1.25]), wh: pick([null, 9876]) }, { n: pick([2, 0, 'x', 2.5]), w: 300, v: null, a: null, wh: null }];
    if (rnd() < 0.2) victron.errors.mppt = 'M160: modbus timeout';
    victron.fieldUpdatedAt.mppt = TS_MS - age();
  }
  const meter = { ok: rnd() < 0.97, updatedAt: TS_MS, grid_l1_w: pick(VALUES), grid_l2_w: pick(VALUES), grid_l3_w: 10, grid_total_w: pick(VALUES) };
  if (rnd() < 0.15) meter.sourceAt = TS_MS - age();
  const managed = rnd() < 0.3 ? { exManagedW: pick(VALUES) } : null;
  return { id: `zufall-${i}`, ts, resolutionSeconds: pick([1, 2, 5]), meter, victron, managed };
}

const CASES = [
  { id: 'leer', ts, resolutionSeconds: 1, meter: {}, victron: {}, managed: null },
  { id: 'zaehler-fehler', ts, resolutionSeconds: 1, meter: { ok: false, grid_total_w: 5 }, victron: { soc: 50 }, managed: null },
  { id: 'optionaler-ac-kanal-ohne-wert', ts, resolutionSeconds: 1, meter: { ok: true }, victron: { acPvL1W: null, errors: { acPvL1W: 'x' } }, managed: null },
  { id: 'optionaler-ac-kanal-mit-wert', ts, resolutionSeconds: 1, meter: { ok: true }, victron: { acPvL1W: 5, errors: { acPvL1W: 'x' } }, managed: null },
  { id: 'grenze-90s', ts, resolutionSeconds: 1, meter: { ok: true }, victron: { pvPowerW: 1, fieldUpdatedAt: { pvPowerW: TS_MS - 90_000 } }, managed: null },
  { id: 'grenze-90s-plus', ts, resolutionSeconds: 1, meter: { ok: true }, victron: { pvPowerW: 1, fieldUpdatedAt: { pvPowerW: TS_MS - 90_001 } }, managed: null },
  { id: 'ts-ungueltig', ts: 'kaputt', resolutionSeconds: 1, meter: { ok: true }, victron: { pvPowerW: 1, fieldUpdatedAt: { pvPowerW: 1 } }, managed: null },
  { id: 'mppt-alt', ts, resolutionSeconds: 1, meter: { ok: true }, victron: { mppt: [{ n: 1, w: 5, v: null, a: null, wh: null }], fieldUpdatedAt: { mppt: TS_MS - 90_001 } }, managed: null },
];
for (let i = 0; i < 200; i += 1) CASES.push(randomCase(i));
const cases = CASES.map((c) => ({
  ...c,
  stale: T.liveSnapshotStale({ ts: c.ts, meter: c.meter, victron: c.victron }),
  acPvTotalW: T.acPvTotalW(c.victron),
  rows: T.buildLiveTelemetrySamples(c),
}));
process.stdout.write(JSON.stringify({ source: 'telemetry-runtime.js', refCommit, cases }) + '\n');
