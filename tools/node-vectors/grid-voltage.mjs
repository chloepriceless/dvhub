// services/grid-voltage.js der gepinnten Referenz: Victron-Modbus-Zweig von createGridVoltagePoller().onPoll mit
// Unit-Suche (GRID_SCAN_ORDER), verlorenem/wiedergefundenem Zähler, Drossel 30 s, Neusuche 30 min, Zählerfehler-Sperre.
// Fake-GX, Fake-Uhr (Wanduhr = Monotonuhr + Basis). Je Takt: Anfragen, gridVoltage, Protokoll, foundUnit.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/grid-voltage.mjs > testdata/vectors/grid_voltage.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/grid-voltage.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const G = await import(path.join(REF, 'services/grid-voltage.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const BASE = 1_765_000_000_000;
const METER = (l1, l2, l3, f) => ({ 2616: l1, 2617: 0, 2618: l2, 2619: 0, 2620: l3, 2644: f });

// gx(stepIndex) → { units: { unit: regs }, silent: [units] }
const SCEN = [
  { id: 'konfigurierte-unit', cfg: { victron: { host: '127.0.0.1', unitId: 31 } }, steps: 6, gx: () => ({ units: { 31: METER(2301, 2312, 0xffff, 5001) } }) },
  { id: 'vorgabe-100', cfg: { victron: { host: '127.0.0.1', port: 1502, timeoutMs: 700 } }, steps: 4, gx: () => ({ units: { 100: METER(2299, 2301, 2302, 4999) } }) },
  { id: 'suche-findet-31', cfg: { victron: { host: '127.0.0.1' } }, steps: 5, gx: () => ({ units: { 31: METER(2300, 2310, 2320, 5000) } }) },
  { id: 'treffer-ohne-spannung', cfg: { victron: { host: '127.0.0.1' } }, steps: 4, gx: () => ({ units: { 30: METER(0xffff, 0xffff, 0xffff, 5000), 33: METER(2300, 0xffff, 0xffff, 0xffff) } }) },
  { id: 'zaehler-wandert', cfg: { victron: { host: '127.0.0.1' } }, steps: 8, gx: (i) => ({ units: i < 3 ? { 31: METER(2300, 2300, 2300, 5000) } : { 35: METER(2310, 2310, 2310, 5000) } }) },
  { id: 'zaehler-kommt-zurueck', cfg: { victron: { host: '127.0.0.1' } }, steps: 8, gx: (i) => ({ units: (i < 2 || i > 3) ? { 31: METER(2300, 2300, 2300, 5000) } : {} }) },
  { id: 'nicht-gefunden-drossel', cfg: { victron: { host: '127.0.0.1' } }, steps: 70, gx: () => ({ units: {} }) },
  { id: 'gx-stumm', cfg: { victron: { host: '127.0.0.1', unitId: 31 } }, steps: 4, gx: (i) => ({ units: { 31: METER(2300, 2300, 2300, 5000) }, silent: i >= 2 ? 'all' : [] }) },
  { id: 'suche-stumm', cfg: { victron: { host: '127.0.0.1' } }, steps: 3, gx: () => ({ units: {}, silent: [30, 31, 32, 33] }) },
  { id: 'zaehlerfehler-sperre', cfg: { victron: { host: '127.0.0.1', unitId: 31 } }, steps: 6, meterErrors: [0, 0, 0, 2, 2, 0], gx: () => ({ units: { 31: METER(2300, 2300, 2300, 5000) } }) },
  { id: 'kurze-antwort', cfg: { victron: { host: '127.0.0.1', unitId: 31 } }, steps: 3, gx: () => ({ units: { 31: { 2616: 2300, 2617: 1 } }, short: true }) },
  { id: 'fremder-hersteller', cfg: { manufacturer: 'fronius', victron: { host: '127.0.0.1' } }, steps: 2, gx: () => ({ units: {} }) },
  { id: 'ohne-host', cfg: { victron: {} }, steps: 2, gx: () => ({ units: {} }) },
];

const out = [];
for (const sc of SCEN) {
  let mono = 0;
  let step = 0;
  const requests = [];
  const logs = [];
  const state = { victron: {}, meter: { consecutiveErrors: 0 } };
  const mbRequest = async (r) => {
    requests.push({ unitId: r.unitId, fc: r.fc, address: r.address, quantity: r.quantity, host: r.host, port: r.port, timeoutMs: r.timeoutMs });
    const gx = sc.gx(step);
    if (gx.silent === 'all' || (gx.silent || []).includes(r.unitId)) throw new Error('modbus timeout');
    const u = gx.units[r.unitId];
    if (!u) throw new Error('modbus exception 11 (gateway target device failed to respond)');
    const regs = [];
    for (let a = r.address; a < r.address + r.quantity; a += 1) {
      if (u[a] === undefined) {
        if (gx.short) return regs;
        throw new Error('modbus exception 2 (illegal data address)');
      }
      regs.push(u[a]);
    }
    return regs;
  };
  const transport = { type: 'modbus', mbRequest };
  const p = G.createGridVoltagePoller({ state, pushLog: (e, d) => logs.push({ e, d }), getTransport: () => transport, now: () => BASE + mono, monoNow: () => mono });
  const cycles = [];
  for (step = 0; step < sc.steps; step += 1) {
    mono += 30_000;
    state.meter.consecutiveErrors = sc.meterErrors ? sc.meterErrors[step] : 0;
    const r0 = requests.length;
    const l0 = logs.length;
    await p.onPoll(sc.cfg);
    const gv = state.victron.gridVoltage;
    cycles.push({ mono, now: BASE + mono, meterErrors: state.meter.consecutiveErrors, requests: requests.slice(r0), logs: logs.slice(l0), foundUnit: p.foundUnit,
      gridVoltage: gv === undefined ? 'undefined' : gv });
  }
  out.push({ id: sc.id, cfg: sc.cfg, gxByStep: Array.from({ length: sc.steps }, (_, i) => sc.gx(i)), cycles });
}
process.stdout.write(JSON.stringify({ source: 'services/grid-voltage.js', refCommit, base: BASE, scanOrder: G.GRID_SCAN_ORDER, scenarios: out }) + '\n');
