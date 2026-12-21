// services/energy-balance-battery.js der gepinnten Referenz für eine Anlage ohne Sungrow und ohne zweite GX:
// Kapazität, Ladestand, Untergrenze für die Kachel „Überschuss / Defizit“.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/energy-balance-battery.mjs > testdata/vectors/energy_balance_battery.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/energy-balance-battery.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const E = await import(path.join(REF, 'services/energy-balance-battery.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const CAPS = [undefined, null, '', 0, -5, 77000, '43000', 'x', true];
const FLOORS = [undefined, null, '', 3, 12, '15', 'x'];
const LIVE = [undefined, null, '', 10, 4, '20', 'x'];
const SOCS = [undefined, null, '', 55.5, '61', 'x', true];
const cases = [];
let i = 0;
for (const cap of CAPS) for (const floor of FLOORS) for (const live of LIVE) {
  const soc = SOCS[i++ % SOCS.length];
  const cfg = { manufacturer: 'victron', optimizer: {} };
  if (cap !== undefined) cfg.optimizer.batteryCapacityWh = cap;
  if (floor !== undefined) cfg.optimizer.hardFloorSocPct = floor;
  const victron = {};
  if (live !== undefined) victron.minSocPct = live;
  if (soc !== undefined) victron.soc = soc;
  const ctx = { getCfg: () => cfg, state: { victron } };
  cases.push({ cfg, victron, out: E.energyBalanceBattery(ctx) });
}
cases.push({ cfg: null, victron: {}, out: E.energyBalanceBattery(null) });
process.stdout.write(JSON.stringify({ source: 'services/energy-balance-battery.js', refCommit, cases }) + '\n');
