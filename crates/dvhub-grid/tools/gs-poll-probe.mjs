#!/usr/bin/env node
// Sonde für das Zählen „Netzstrom im Akku“ im zählenden Prozess (services/optimizer/grid-share-poll.js
// `createGridSharePollTick` + `createGridShareTracker({readOnly:false})` @84694cce): feste Folgen von Messwerten
// (Laden aus dem Netz, Entladen ins Haus/Netz, zweite GX), je Messwert die Felder `victron.batteryGridShare*`, am Ende
// Zustandsdatei und Protokoll. Vergleich: `crates/dvhub-grid/tests/grid_share_zaehlen.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/gs-poll-probe.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/grid-share-zaehlen.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => (a.includes(k) ? a[a.indexOf(k) + 1] : undefined);
const dvhub = path.resolve(opt('--dvhub'));
const { createGridShareTracker } = await import(pathToFileURL(path.join(dvhub, 'services/optimizer/grid-share.js')).href);
const { createGridSharePollTick } = await import(pathToFileURL(path.join(dvhub, 'services/optimizer/grid-share-poll.js')).href);

let seed = 515;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const W0 = Date.UTC(2026, 11, 8, 10, 0, 0);

// Der Zähler liest beim Laden die Systemuhr (`new Date()`): auf die Folgenuhr stellen.
let curWall = W0;
const RealDate = Date;
globalThis.Date = class extends RealDate {
  constructor(...x) { super(...(x.length ? x : [curWall])); }
  static now() { return curWall; }
};
const cases = [];
for (let s = 0; s < 12; s += 1) {
  const dir = fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'gs-probe-'));
  let mono = 0; let wall = W0; curWall = W0;
  const multi = s % 3 === 2;
  const cfg = {
    gridPositiveMeans: 'grid_import',
    optimizer: { batteryCapacityWh: pick([20000, 10000, '']), hardFloorSocPct: pick([undefined, 10]) },
    ...(multi ? { updateChannel: 'dev', multiGx: { enabled: true, host: '192.0.2.9', batteryCapacityWh: 10000, maxChargeW: 3000, maxDischargeW: 3000 } } : {}),
  };
  const logs = [];
  const state = { victron: {}, multiGx: null };
  const ctx = { getCfg: () => cfg, state, pushLog: (e, d, l) => logs.push([e, d ?? null, l ?? null]) };
  ctx.gridShare = createGridShareTracker({ getCfg: () => cfg, pushLog: ctx.pushLog, dataDir: dir, readOnly: false, monoNow: () => mono });
  const tick = createGridSharePollTick(ctx);
  const samples = [];
  let soc = s % 4 === 1 ? 9 : 40;
  for (let k = 0; k < 400; k += 1) {
    const dt = pick([1000, 1000, 2000, 5000]);
    mono += dt; wall += dt; curWall = wall;
    const phase = Math.floor(k / 100) % 4;
    const bat = phase === 0 ? pick([5000, 6000]) : phase === 1 ? pick([-3000, -2500]) : phase === 2 ? pick([4000, 200]) : pick([-6000, -1000]);
    const grid = phase === 0 ? pick([6000, 7000]) : phase === 1 ? pick([-500, 300]) : phase === 2 ? pick([-2000, 1000]) : pick([-4000, 500]);
    soc = Math.max(5, Math.min(100, soc + bat * dt / 3.6e6 / 200));
    const victron = {
      soc: Number(soc.toFixed(1)), minSocPct: s % 2 ? undefined : 10, batteryPowerW: bat, batteryChargeW: Math.max(0, bat), batteryDischargeW: Math.max(0, -bat),
      grid_total_w: grid, gridImportW: Math.max(0, grid), gridExportW: Math.max(0, -grid), pvTotalW: pick([0, 2000]),
      gridToBatteryW: phase === 0 ? bat - pick([0, 1000]) : 0, solarToBatteryW: bat > 0 && phase !== 0 ? bat : (phase === 0 ? pick([0, 1000]) : 0),
      batteryDirectUseW: bat < 0 ? -bat - (phase === 3 ? pick([0, 2000]) : 0) : 0, batteryToGridW: phase === 3 && bat < 0 ? pick([0, 2000]) : 0,
      fieldUpdatedAt: { batteryPowerW: wall, soc: wall, grid_total_w: wall },
    };
    state.victron = victron;
    if (multi) state.multiGx = { online: true, socPct: 50, batteryPowerW: pick([500, -500]), updatedAt: wall - (k % 50 === 0 ? 30000 : 0) };
    const input = JSON.parse(JSON.stringify({ victron, multiGx: state.multiGx, now: wall, mono }));
    tick(victron, wall, mono);
    samples.push({ ...input, out: { wh: victron.batteryGridShareWh ?? null, pct: victron.batteryGridSharePct ?? null, home: victron.batteryGridShareToHomeW ?? null, grid: victron.batteryGridShareToGridW ?? null } });
  }
  ctx.gridShare.flush?.();
  const read = (f) => { try { return fs.readFileSync(path.join(dir, f), 'utf8'); } catch { return null; } };
  cases.push({ cfg, samples, logs, stateFile: read('battery_grid_share.json'), protocol: read('battery_grid_share_log.jsonl') });
  fs.rmSync(dir, { recursive: true, force: true });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(cases) + '\n');
console.log(`${cases.length} Fälle`, cases.map((c) => `${c.samples.at(-1).out.wh}/${c.logs.length}/${(c.protocol || '').split('\n').length - 1}`).join(' '));
