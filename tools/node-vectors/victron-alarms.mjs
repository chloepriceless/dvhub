// victron-alarms.js der gepinnten Referenz: decodeAlarmValue, buildActiveAlarms (Registerblöcke),
// buildActiveAlarmsFromDbus (MQTT-Pfade), maxSeverity, buildVictronAlarmsPayload.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/victron-alarms.mjs > testdata/vectors/victron_alarms.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'victron-alarms.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const A = await import(path.join(REF, 'victron-alarms.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

let seed = 5;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const RAW = [0, 1, 2, 3, -1, 0xffff, 26, 99, 7, '2', 'x', null, 1.5];
const pick = (a) => a[Math.floor(rnd() * a.length)];

const decode = [];
for (const kind of ['ova', 'pre', 'na', 'bool', 'vebusError', 'sonst']) for (const raw of RAW.concat([undefined, true, '', 14, 16, 25])) decode.push({ kind, raw: raw ?? null, out: A.decodeAlarmValue({ kind }, raw) });

const NOW = 1_765_000_000_000;
const block = (n, p) => Array.from({ length: n }, () => (rnd() < p ? pick([1, 2, 3, 0xffff, 5]) : 0));
const blocks = [];
let prev = [];
for (let i = 0; i < 80; i += 1) {
  const units = {
    vebus: rnd() < 0.15 ? null : block(rnd() < 0.1 ? 10 : A.VEBUS_BLOCK.count, 0.08),
    battery: rnd() < 0.15 ? null : block(rnd() < 0.1 ? 20 : A.BATTERY_BLOCK.count, 0.08),
  };
  const now = NOW + i * 120_000;
  const active = A.buildActiveAlarms(units, prev, now);
  blocks.push({ units, prev, now, active });
  prev = rnd() < 0.2 ? [] : active;
}
const dbus = [];
prev = [];
for (let i = 0; i < 80; i += 1) {
  const mk = (cat) => {
    if (rnd() < 0.1) return null;
    const m = {};
    for (const e of cat) if (rnd() < 0.7) m[e.path] = rnd() < 0.15 ? null : (rnd() < 0.2 ? pick([1, 2, 3, 17, '2', 'x']) : 0);
    return m;
  };
  const values = { vebus: mk(A.VEBUS_DBUS_CATALOG), battery: mk(A.BATTERY_DBUS_CATALOG) };
  const now = NOW + i * 5_000;
  const active = A.buildActiveAlarmsFromDbus(values, prev, now);
  dbus.push({ values, prev, now, active });
  prev = rnd() < 0.2 ? [] : active;
}
const payload = [];
const STATES = [null, 5, { configured: false, active: [{ severity: 2 }] }, { configured: true, active: 'x' },
  { configured: true, active: [{ key: 'a', severity: 1 }, { key: 'b', severity: 2 }, null], updatedAt: new Date(NOW - 50_000).toISOString() },
  { active: [], updatedAt: new Date(NOW - 90_000).toISOString() }, { active: [], updatedAt: new Date(NOW - 90_001).toISOString() },
  { active: [], updatedAt: new Date(NOW + 10_000).toISOString() }, { active: [] }, { active: [{ severity: 1 }], updatedAt: new Date(NOW - 200_000).toISOString() }, { active: [], updatedAt: new Date(NOW - 150_000).toISOString() }, { active: [], updatedAt: NOW - 100_000 }, { active: [], updatedAt: 'kaputt' }];
for (const st of STATES) for (const iv of [undefined, null, 0, 30000, 60000, 'x', 100000]) payload.push({ state: st, pollIntervalMs: iv ?? null, now: NOW, out: A.buildVictronAlarmsPayload(st, NOW, iv) });
process.stdout.write(JSON.stringify({ source: 'victron-alarms.js', refCommit, decode, blocks, dbus, payload,
  catalogs: { VEBUS_BLOCK: A.VEBUS_BLOCK, BATTERY_BLOCK: A.BATTERY_BLOCK, VEBUS_CATALOG: A.VEBUS_CATALOG, BATTERY_CATALOG: A.BATTERY_CATALOG, VEBUS_DBUS_CATALOG: A.VEBUS_DBUS_CATALOG, BATTERY_DBUS_CATALOG: A.BATTERY_DBUS_CATALOG, VEBUS_ERROR_TEXT: A.VEBUS_ERROR_TEXT } }) + '\n');
