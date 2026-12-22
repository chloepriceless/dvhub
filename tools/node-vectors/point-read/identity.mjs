// Kennungsprobe E10 (services/inverter/identity-probe.js der gepinnten Referenz, direkt importiert):
// * normalize: `normalizeIdentityProbe(raw)` → normalisierte Probe oder Fehlertext;
// * run: `runIdentityProbe(probe, read)` gegen ein Fake-Gerät → Anfragen (FC, Adresse, Menge, Unit-ID) und Ergebnis
//   (Status, ausgeblendete Werte, Prüfungen mit Wert/ok/Fehler, Text);
// * strings: `decodeRegisterString(regs)`.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/identity.mjs > testdata/vectors/point-read/identity.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/inverter/identity-probe.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const { normalizeIdentityProbe, runIdentityProbe, decodeRegisterString } = await import(path.join(REF, 'services/inverter/identity-probe.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const words = (s, n) => {
  const b = Buffer.alloc(n * 2);
  b.write(s, 'latin1');
  return Array.from({ length: n }, (_, i) => b.readUInt16BE(i * 2));
};
const profile = (name) => JSON.parse(fs.readFileSync(path.join(REF, 'hersteller', `${name}.json`), 'utf8')).victron.identityProbe;

// --- normalize ------------------------------------------------------------------------------------------------
const CHECK = { fc: 3, address: 40000, equals: [58332] };
const RAW = [
  null, 7, 'x', [], {}, { checks: [] }, { checks: 'x' },
  { checks: Array.from({ length: 9 }, () => CHECK) },
  { checks: Array.from({ length: 8 }, () => CHECK) },
  { checks: [CHECK] },
  { checks: [{ ...CHECK, label: '  E3/DC  ' }] },
  { checks: [{ ...CHECK, label: '   ' }] },
  { checks: [{ ...CHECK, label: 5 }] },
  { checks: [null] },
  { checks: [[1]] },
  { checks: [{ ...CHECK, address: '40000' }] },
  { checks: [{ ...CHECK, address: 70000 }] },
  { checks: [{ ...CHECK, address: 1.5 }] },
  { checks: [{ ...CHECK, fc: 4 }] },
  { checks: [{ ...CHECK, fc: '3' }] },
  { checks: [{ ...CHECK, fc: 1 }] },
  { checks: [{ ...CHECK, unitId: 0 }] },
  { checks: [{ ...CHECK, unitId: 255 }] },
  { checks: [{ ...CHECK, unitId: 256 }] },
  { checks: [{ ...CHECK, unitId: '1' }] },
  { checks: [{ fc: 3, address: 1 }] },
  { checks: [{ ...CHECK, range: [1, 2] }] },
  { checks: [{ fc: 3, address: 1, range: [5, 1] }] },
  { checks: [{ fc: 3, address: 1, range: [1, 5] }] },
  { checks: [{ fc: 3, address: 1, range: [1] }] },
  { checks: [{ fc: 3, address: 1, range: [1, '5'] }] },
  { checks: [{ fc: 3, address: 1, range: [-5, 5], signed: true }] },
  { checks: [{ fc: 3, address: 1, range: [0, 1e6], readType: 'UINT32', wordOrder: 'le' }] },
  { checks: [{ fc: 3, address: 1, range: [0, 1e6], readType: 'int32', quantity: 2 }] },
  { checks: [{ fc: 3, address: 1, range: [0, 1e6], readType: 'int32', quantity: 1 }] },
  { checks: [{ fc: 3, address: 1, range: [0, 1e6], readType: 'float32' }] },
  { checks: [{ fc: 3, address: 1, equals: [1], quantity: 1 }] },
  { checks: [{ fc: 3, address: 1, equals: [1], quantity: 2 }] },
  { checks: [{ fc: 3, address: 1, equals: [1], signed: 'ja' }] },
  { checks: [{ fc: 3, address: 1, equals: [] }] },
  { checks: [{ fc: 3, address: 1, equals: [1, Infinity] }] },
  { checks: [{ fc: 3, address: 1, equals: 1 }] },
  { checks: [{ fc: 3, address: 1, prefix: 'SolarEdge', quantity: 16 }] },
  { checks: [{ fc: 3, address: 1, prefix: 'SolarEdge', quantity: 4 }] },
  { checks: [{ fc: 3, address: 1, prefix: 'SolarEdge', quantity: 5 }] },
  { checks: [{ fc: 3, address: 1, prefix: '', quantity: 5 }] },
  { checks: [{ fc: 3, address: 1, prefix: 5, quantity: 5 }] },
  { checks: [{ fc: 3, address: 1, prefix: 'X' }] },
  { checks: [{ fc: 3, address: 1, prefix: 'X', quantity: 65 }] },
  { checks: [{ fc: 3, address: 1, prefix: 'X', quantity: 64, readType: 'int32' }] },
  { checks: [CHECK], hideOnMismatch: ['meter', ' soc ', 'meter', 'pvPowerW'] },
  { checks: [CHECK], hideOnMismatch: ['meter', ''] },
  { checks: [CHECK], hideOnMismatch: 'meter' },
  { checks: [CHECK], hideOnMismatch: [1] },
  { checks: [CHECK], everyMs: 60000 },
  { checks: [CHECK], everyMs: 59999 },
  { checks: [CHECK], everyMs: 86400000 },
  { checks: [CHECK], everyMs: 86400001 },
  { checks: [CHECK], everyMs: 600000.4 },
  { checks: [CHECK], everyMs: '600000' },
  { checks: [CHECK, { fc: 3, address: 2, range: [0, 0] }, { fc: 4, address: 3, prefix: 'AB', quantity: 1, unitId: 7 }] },
  profile('e3dc'), profile('kostal-plenticore'), profile('solaredge-storedge'),
];
const normalize = RAW.map((raw) => {
  try {
    return { raw, out: normalizeIdentityProbe(raw) };
  } catch (e) {
    return { raw, error: String(e?.message ?? e) };
  }
});

// --- run ------------------------------------------------------------------------------------------------------
// Gerät: Wert je Adresse (Liste = Register ab der Adresse), `fail[address]` = Fehlertext, `short[address]` = weniger
// Register.
function device({ regs = {}, fail = {}, short = {} }) {
  const log = [];
  const read = (req) => {
    log.push({ ...req });
    if (fail[req.address] != null) return Promise.reject(new Error(fail[req.address]));
    const base = regs[req.address];
    const out = Array.from({ length: req.quantity }, (_, i) => (Array.isArray(base) ? (base[i] ?? 0) : i === 0 ? (base ?? 0) : 0));
    if (short[req.address]) out.length = Math.max(0, req.quantity - short[req.address]);
    return Promise.resolve(out);
  };
  return { read, log };
}

const SE = words('SolarEdge ', 16);
const RUNS = [
  ['e3dc-ok', profile('e3dc'), { regs: { 40000: 0xe3dc } }],
  ['e3dc-fremd', profile('e3dc'), { regs: { 40000: 0x5375 } }],
  ['e3dc-zeitueberschreitung', profile('e3dc'), { fail: { 40000: 'modbus timeout' } }],
  ['e3dc-ausnahme', profile('e3dc'), { fail: { 40000: 'modbus exception 2' } }],
  ['e3dc-kurz', profile('e3dc'), { short: { 40000: 1 } }],
  ['kostal-ok', profile('kostal-plenticore'), { regs: { 5: 0 } }],
  ['kostal-abcd', profile('kostal-plenticore'), { regs: { 5: 1 } }],
  ['solaredge-ok', profile('solaredge-storedge'), { regs: { 40004: SE } }],
  ['solaredge-fremd', profile('solaredge-storedge'), { regs: { 40004: words('SunSpec Inc', 16) } }],
  ['solaredge-kurz', profile('solaredge-storedge'), { regs: { 40004: words('SolarEd', 16) } }],
  ['solaredge-nul', profile('solaredge-storedge'), { regs: { 40004: words('SolarEdge\u0000xyz', 16) } }],
  ['solaredge-leer', profile('solaredge-storedge'), { regs: { 40004: words('', 16) } }],
  ['bereich-int32-le', { checks: [{ fc: 4, address: 10, range: [-100000, -1], readType: 'int32', wordOrder: 'le', label: 'neg' }] }, { regs: { 10: [0xfffe, 0xffff] } }],
  ['bereich-uint32', { checks: [{ fc: 4, address: 10, range: [65536, 65536], readType: 'uint32' }] }, { regs: { 10: [1, 0] } }],
  ['bereich-signed', { checks: [{ fc: 3, address: 10, range: [-5, -1], signed: true }] }, { regs: { 10: 0xfffd } }],
  ['bereich-unsigned', { checks: [{ fc: 3, address: 10, range: [-5, -1] }] }, { regs: { 10: 0xfffd } }],
  ['gleich-mehrere', { checks: [{ fc: 3, address: 10, equals: [1, 2, 3] }], hideOnMismatch: ['soc'] }, { regs: { 10: 2 } }],
  ['gemischt-fremd-und-unlesbar', {
    checks: [{ fc: 3, address: 10, equals: [1], label: 'A' }, { fc: 3, address: 11, equals: [1], label: 'B' }, { fc: 3, address: 12, prefix: 'Hi', quantity: 1 }],
    hideOnMismatch: ['meter', 'pvPowerW', 'deviceMaxChargeA', 'gridSetpointW'],
  }, { regs: { 10: 1, 11: 2, 12: words('Hi', 1) }, fail: { 12: 'modbus timeout' } }],
  ['unlesbar-zwei', { checks: [{ fc: 3, address: 10, equals: [1] }, { fc: 4, address: 11, equals: [1], unitId: 9 }] }, { fail: { 10: 'modbus timeout', 11: 'modbus exception 3' } }],
  ['fremd-ohne-ausblenden', { checks: [{ fc: 3, address: 10, equals: [1] }] }, { regs: { 10: 0 } }],
  ['gleich-ganz-gross', { checks: [{ fc: 3, address: 10, equals: [4294967295], readType: 'uint32' }] }, { regs: { 10: [0xffff, 0xffff] } }],
  ['prefix-latin1', { checks: [{ fc: 3, address: 10, prefix: 'Ä', quantity: 2 }] }, { regs: { 10: [0xc4c4, 0x2020] } }],
  ['text-wert-fremd', { checks: [{ fc: 3, address: 10, prefix: 'AB', quantity: 2 }] }, { regs: { 10: [0x4142, 0x2009] } }],
];
const run = [];
for (const [id, raw, dev] of RUNS) {
  const probe = normalizeIdentityProbe(raw);
  const d = device(dev);
  const result = await runIdentityProbe(probe, d.read);
  run.push({ id, raw, requests: d.log, responses: dev, result });
}

// --- strings --------------------------------------------------------------------------------------------------
const STR = [[], [0x4142], [0x4100], [0x0041], [0x4142, 0x4320, 0x2020], [0x4142, 0x0943], [0xc4e4, 0xdf20], [0x2020], [0x410a, 0x0d20], [0x41a0]];
const strings = STR.map((regs) => ({ regs, out: decodeRegisterString(regs) }));

process.stdout.write(JSON.stringify({ source: 'services/inverter/identity-probe.js', refCommit, normalize, run, strings }) + '\n');
