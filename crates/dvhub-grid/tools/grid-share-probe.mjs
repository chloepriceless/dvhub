// Soll für tests/grid_share_routes.rs aus Node @84694cce (nur lesend gegen einen Wegwerf-Worktree):
//   node crates/dvhub-grid/tools/grid-share-probe.mjs <node-worktree>/dvhub crates/dvhub-grid/tests/data/grid-share
// (vorher tests/data/grid-share/dir leeren; Node 22, DVHUB_TEST_NUR_LOCALHOST=1).
import fs from 'node:fs';
import path from 'node:path';
const [base, out] = process.argv.slice(2);
const m = await import(base + '/services/optimizer/grid-share.js');
const dir = path.join(out, 'dir');
const cfg = { optimizer: { allowGridCharge: true, gridChargeWithoutMispel: true }, schedule: { timezone: 'Europe/Berlin' } };
const t = m.createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir });
const t0 = Date.parse('2026-12-01T09:00:00Z');
const tick = (s, victron, soc = 50) => t.tick({ nowMs: t0 + s * 1000, monoMs: s * 1000, victron, socPct: soc, capacityWh: 77_000 });
for (let s = 0; s <= 1800; s += 2) tick(s, { gridToBatteryW: 6000, gridImportW: 7000 }, 50 + s / 180);
for (let s = 1802; s <= 3600; s += 2) tick(s, { batteryDirectUseW: 3000, batteryDischargeW: 3000 }, 60 - (s - 1800) / 360);
// nächster Tag
for (let s = 86400; s <= 86400 + 600; s += 2) tick(s, { gridToBatteryW: 2000, gridImportW: 2000 }, 55);
t.reset({ reason: '=Zählertausch; "neu"', actor: '192.168.1.5', nowMs: t0 + 86400_000 + 700_000 });
for (let s = 86400 + 702; s <= 86400 + 900; s += 2) tick(s, { gridToBatteryW: 3000, gridImportW: 3000 }, 56);
// Zustand sicher auf der Platte
t.flush?.();
const r = m.createGridShareTracker({ getCfg: () => cfg, pushLog: () => {}, dataDir: dir, readOnly: true });
const want = {
  cfg,
  summary: r.summary(),
  protocol400: r.protocol(400),
  protocol3: r.protocol(3),
  range: r.homeFromGridInRange('2026-11-01', '2026-12-31'),
  rangeBad: r.homeFromGridInRange('2026-13-01', 'x'),
  csv: '﻿' + r.protocolCsv(),
  reset: r.reset({ reason: 'x', actor: null }),
};
fs.writeFileSync(path.join(out, 'want.json'), JSON.stringify(want, null, 1));
console.log(Object.keys(t), fs.readdirSync(dir));
