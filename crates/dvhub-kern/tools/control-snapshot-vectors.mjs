// Vektoren für services/control-snapshot.js @84694cce (deterministisch).
// node tools/control-snapshot-vectors.mjs <node-dvhub-dir> > tests/data/control-snapshot.jsonl
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const dir = process.argv[2];
const m = await import(pathToFileURL(path.join(dir, 'services/control-snapshot.js')).href);
let seed = 42;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const vals = [null, undefined, 0, -500, 1200.5, '300', 'x', NaN, true];
const srcs = [null, undefined, '', 'default', 'runtime', 'none', 'manual_override', 'manual_override_persistent', 'rule:a', 'rule:opt-1', 'rule:sma-2', 'rule:zz', 'eos_grid_hold', 0, 7];
const rules = [
  { id: 'a', optimizer: 'eos' }, { id: 'b', source: 'forecast_optimizer' }, { id: 'c', optimizer: 'internal' },
  { id: 'd', source: 'small_market_automation' }, { id: 'e' }, null, { id: 7 },
];
const out = (fn, args, result) => process.stdout.write(JSON.stringify({ fn, args, result }) + '\n');
for (let i = 0; i < 200; i++) {
  const s = pick(srcs); const rs = rnd() < 0.8 ? rules.map((r) => (r && rnd() < 0.3 ? { ...r, id: pick(['a', 'b', 'c', 'd', 'e', 'opt-1', 'zz']) } : r)) : pick([undefined, null, 'x']);
  out('resolveControlOrigin', [s === undefined ? null : s, rs ?? null], m.resolveControlOrigin(s, rs));
}
for (let i = 0; i < 250; i++) {
  const active = {}; const victron = {};
  for (const k of m.CONTROL_KEYS) {
    if (rnd() < 0.6) active[k] = rnd() < 0.1 ? null : { value: pick(vals), source: pick(srcs), at: pick([0, null, 1796727600000 + Math.floor(rnd() * 1e6), 'x']) };
    if (rnd() < 0.5) victron[k] = pick(vals);
  }
  const state = { schedule: { active: rnd() < 0.9 ? active : null, rules: rules.filter(Boolean) }, victron: rnd() < 0.9 ? victron : null,
    ctrl: { discretionaryWritesPaused: pick([true, false, undefined, 1]), forcedOff: pick([true, false, undefined]) } };
  const snap = m.buildControlSnapshot(state, 1796727600000);
  const clean = JSON.parse(JSON.stringify(state));
  out('buildControlSnapshot', [clean], JSON.parse(JSON.stringify(snap)));
  out('controlSnapshotFlat', [JSON.parse(JSON.stringify(snap))], JSON.parse(JSON.stringify(m.controlSnapshotFlat(snap))));
}
for (let i = 0; i < 150; i++) {
  const p14a = rnd() < 0.2 ? null : { active: pick([true, false, 1]), limitW: pick(vals), source: pick(['eebus', 'modbus', '', null]), belowPmin: pick([true, false]), budgetW: pick(vals),
    shares: rnd() < 0.5 ? { wb1: pick(vals), hp: pick(vals) } : pick([null, 'x']) };
  const eebus = rnd() < 0.3 ? null : { applied: rnd() < 0.2 ? null : { productionLimitW: pick(vals), productionBlock: pick([true, false, 1]) } };
  const state = JSON.parse(JSON.stringify({ p14a, eebus }));
  const snap = m.buildGridLimitSnapshot(state);
  out('buildGridLimitSnapshot', [state], JSON.parse(JSON.stringify(snap)));
  out('gridLimitSnapshotFlat', [snap], JSON.parse(JSON.stringify(m.gridLimitSnapshotFlat(snap))));
}
