// SunSpec-Scan (services/inverter/sunspec.js der gepinnten Referenz, direkt importiert):
// * scan: `scanSunspecModels(read)` gegen ein Fake-Gerät (Register je Adresse, Fehler je Adresse) → Anfragen und
//   Ergebnis (Basis, Modelle) bzw. Fehlertext;
// * resolve: `resolveSunspecAddresses(points, scan)` für Einträge mit/ohne sunspec, fehlende Modelle, Instanzen.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/sunspec.mjs > testdata/vectors/point-read/sunspec.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/inverter/sunspec.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const { scanSunspecModels, resolveSunspecAddresses } = await import(path.join(REF, 'services/inverter/sunspec.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

// Kette ab `base`: Marker, Modelle [id, len], Ende.
function chain(base, models, { end = true, marker = [0x5375, 0x6e53] } = {}) {
  const regs = {};
  regs[base] = marker[0]; regs[base + 1] = marker[1];
  let c = base + 2;
  for (const [id, len] of models) { regs[c] = id; regs[c + 1] = len; c += 2 + len; }
  if (end) { regs[c] = 0xffff; regs[c + 1] = 0; }
  return regs;
}
const DEVICES = [
  ['40000', { regs: chain(40000, [[1, 66], [103, 50], [160, 88], [124, 24], [160, 28]]) }],
  ['50000', { regs: chain(50000, [[1, 66], [203, 105]]), fail: { 40000: 'modbus exception 2' } }],
  ['null', { regs: chain(0, [[1, 66]]) }],
  ['kein-marker', { regs: { 40000: 1, 40001: 2 }, fail: { 50000: 'modbus timeout' } }],
  ['marker-falsch', { regs: chain(40000, [[1, 66]], { marker: [0x5375, 0x6e54] }) }],
  ['kopf-fehler', { regs: chain(40000, [[1, 66]]), fail: { 40070: 'modbus timeout' } }],
  ['kopf-kurz', { regs: chain(40000, [[1, 66]]), short: { 40070: 1 } }],
  ['laenge-null', { regs: chain(40000, [[1, 66], [103, 0]]) }],
  ['zu-viele', { regs: chain(40000, Array.from({ length: 33 }, (_, i) => [200 + i, 2]), { end: false }) }],
  ['32-modelle', { regs: chain(40000, Array.from({ length: 32 }, (_, i) => [200 + i, 2])) }],
  ['ueber-65535', { regs: chain(40000, [[1, 30000], [2, 30000]], { end: false }) }],
];
const scan = [];
const scans = {};
for (const [id, dev] of DEVICES) {
  const log = [];
  const read = async (address, quantity) => {
    log.push({ address, quantity });
    if (dev.fail?.[address] != null) throw new Error(dev.fail[address]);
    // Wie der Transport: Adresse > 0xFFFF wirft beim Rahmenbau (writeUInt16BE).
    if (address > 0xffff) throw new RangeError(`The value of "value" is out of range. It must be >= 0 and <= 65535. Received ${address}`);
    const out = Array.from({ length: quantity }, (_, i) => dev.regs[address + i] ?? 0);
    if (dev.short?.[address]) out.length -= dev.short[address];
    return out;
  };
  let result;
  try {
    const r = await scanSunspecModels(read);
    scans[id] = r;
    result = { base: r.base, models: r.models };
  } catch (e) {
    result = { error: String(e?.message ?? e) };
  }
  scan.push({ id, device: dev, requests: log, result });
}

const POINTS = {
  ohne: { fc: 3, address: 7 },
  kein: null,
  w: { fc: 3, sunspec: { model: 103, offset: 14 } },
  text: { fc: 3, sunspec: { model: '103', offset: '14' } },
  instanz1: { fc: 3, sunspec: { model: 160, offset: 3, instance: 1 } },
  instanz2: { fc: 3, sunspec: { model: 160, offset: 3, instance: 2 } },
  fehlt: { enabled: true, fc: 3, sunspec: { model: 999, offset: 1 } },
  offsetText: { fc: 3, sunspec: { model: 103, offset: 'x' } },
  offsetBruch: { fc: 3, sunspec: { model: 103, offset: 1.5 } },
  sfOffset: { fc: 3, sunspec: { model: 124, offset: 2, sfOffset: 20 } },
  sunspecKeinObjekt: { fc: 3, sunspec: 5 },
  instanzNeg: { fc: 3, sunspec: { model: 160, offset: 3, instance: -1 } },
};
const resolve = [];
for (const [sid, r] of Object.entries(scans)) {
  const out = resolveSunspecAddresses(POINTS, r);
  resolve.push({ scan: sid, points: POINTS, resolved: out.resolved, missing: out.missing });
}

process.stdout.write(JSON.stringify({ source: 'services/inverter/sunspec.js', refCommit, scan, resolve }) + '\n');
