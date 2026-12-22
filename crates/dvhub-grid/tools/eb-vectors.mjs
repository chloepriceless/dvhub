#!/usr/bin/env node
// Vektoren für den Planungs-Akku der Leitstand-Kachel (services/energy-balance-battery.js `energyBalanceBattery`
// @84694cce) mit zweiter GX: zufällige Konfig und Zustände (fester Samen), Ergebnis wie Node. Vergleich:
// `crates/dvhub-grid/tests/eb_vectors.rs`.
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/eb-vectors.mjs --dvhub <…/dvhub> \
//     --out crates/dvhub-grid/tests/data/eb-vectors.json && gzip -9 -f crates/dvhub-grid/tests/data/eb-vectors.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => a[a.indexOf(k) + 1];
const { energyBalanceBattery } = await import(pathToFileURL(path.join(path.resolve(opt('--dvhub')), 'services/energy-balance-battery.js')).href);
let seed = 4242;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const now = 1_800_000_000_000;
const RealDate = Date;
globalThis.Date = class extends RealDate { constructor(...x) { super(...(x.length ? x : [now])); } static now() { return now; } };
const cases = [];
for (let i = 0; i < 600; i += 1) {
  const cfg = {
    manufacturer: pick(['victron', 'victron', undefined, 'fronius', 'sungrow']), updateChannel: pick(['dev', 'dev', 'stable']),
    optimizer: { batteryCapacityWh: pick([undefined, 0, 10000, 77000, '20000', '', null, -5]), hardFloorSocPct: pick([undefined, 5, 10, '8', '']),
      maxChargeW: pick([undefined, 5000, 24000]), maxDischargeW: pick([undefined, 5000, 24000]) },
    multiGx: { enabled: pick([true, true, false]), host: pick(['192.168.1.20', '']), batteryCapacityWh: pick([10000, 0, '15000', undefined]),
      maxChargeW: pick([3000, undefined]), maxDischargeW: pick([3000, '4000']), minSocPct: pick([undefined, 15, '20']) },
    system: pick([undefined, { power: { inverterMaxPowerW: 10000, batteryCapacityWh: 20000 } }]),
  };
  const state = {
    victron: { soc: pick([50, '60', null, undefined, 12.5]), minSocPct: pick([undefined, 10, 20, '']) },
    multiGx: pick([undefined, null, { online: true, socPct: pick([80, '40', null]), minSocPct: pick([undefined, 12]), updatedAt: now - pick([1000, 30000]) },
      { online: false, socPct: 50, updatedAt: now }]),
  };
  const r = energyBalanceBattery({ getCfg: () => cfg, state });
  cases.push({ cfg: JSON.parse(JSON.stringify(cfg)), state: JSON.parse(JSON.stringify(state)), want: r === undefined ? null : JSON.parse(JSON.stringify(r)) });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(cases) + '\n');
console.log(`${cases.length} Fälle, Sungrow ${cases.filter((c) => c.cfg.manufacturer === 'sungrow').length}, mit Folge-GX-Gewichtung ${cases.filter((c) => c.want && c.state.multiGx?.online && c.want.capacityWh > Number(c.cfg.optimizer.batteryCapacityWh)).length}`);
