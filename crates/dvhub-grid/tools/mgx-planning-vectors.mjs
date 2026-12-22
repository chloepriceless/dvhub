#!/usr/bin/env node
// Vektoren für die Mehr-GX-Planung (services/multi-gx/planning.js @84694cce): zufällige (fester Samen) Konfigs und
// Zustände mit/ohne Folge-GX; je Fall planningCfg, planningSocPct, planningMinSocPct, secondGxMissing,
// followerBatteryForFlow. Vergleich: `crates/dvhub-grid/tests/multi_gx_planning_vectors.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/mgx-planning-vectors.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/multi-gx-planning.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => a[a.indexOf(k) + 1];
const dvhub = path.resolve(opt('--dvhub'));
const P = await import(pathToFileURL(path.join(dvhub, 'services/multi-gx/planning.js')).href);

let seed = 4711;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const maybe = (p, v) => (rnd() < p ? v : undefined);
const T = 1_800_000_000_000;
const clean = (o) => JSON.parse(JSON.stringify(o));

const cases = [];
for (let i = 0; i < 400; i += 1) {
  const cfg = clean({
    updateChannel: pick(['dev', 'dev', 'dev', 'stable', undefined]),
    manufacturer: pick(['victron', 'victron', 'victron', undefined, 'deye', 'sungrow']),
    multiGx: maybe(0.9, {
      enabled: pick([true, true, true, false]),
      host: pick(['192.0.2.7', '  ', '', undefined]),
      batteryCapacityWh: pick([10000, 5000, 0, '7500', undefined]),
      maxChargeW: pick([3000, '2500', undefined]),
      maxDischargeW: pick([4000, undefined, 0]),
      minSocPct: pick([undefined, 15, '20']),
    }),
    optimizer: maybe(0.8, { batteryCapacityWh: pick([20000, undefined, 0]), maxChargeW: pick([6000, undefined]), maxDischargeW: pick([7000, undefined, '8000']) }),
    system: maybe(0.6, { power: maybe(0.8, { batteryCapacityWh: pick([20000, undefined, '15000']), batteryMaxChargeW: pick([6000, undefined]), batteryMaxDischargeDcW: pick([9000, undefined]), inverterMaxPowerW: pick([10000, 15000, undefined]) }), other: 1 }),
  });
  const state = clean({
    victron: { soc: pick([55, 80.5, null, '40', undefined]) },
    multiGx: maybe(0.85, {
      online: pick([true, true, true, false]),
      socPct: pick([30, 72.3, null, '50']),
      minSocPct: pick([undefined, 12, null]),
      batteryPowerW: pick([-1500, 2000, null, undefined]),
      updatedAt: pick([T - 5000, T - 30000, undefined]),
    }),
  });
  const ctx = { getCfg: () => cfg, state };
  const primaryMin = pick([10, 25, null, '15']);
  cases.push({
    cfg, state, primaryMin, now: T,
    planningCfg: P.planningCfg(ctx, cfg),
    planningSocPct: P.planningSocPct(ctx) ?? null,
    planningMinSocPct: P.planningMinSocPct(ctx, primaryMin) ?? null,
    secondGxMissing: P.secondGxMissing(ctx, cfg),
    flow: P.followerBatteryForFlow(ctx, T),
  });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(cases) + '\n');
console.log(`${cases.length} Fälle, ${cases.filter((c) => c.flow).length} mit Folge-GX-Fluss, ${cases.filter((c) => c.planningCfg !== c.cfg && JSON.stringify(c.planningCfg) !== JSON.stringify(c.cfg)).length} mit geänderter Planung`);
