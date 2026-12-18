// Erzeugt Golden-Vektoren für pointFromRegs (polling.js, release/1.0.10) aus dem echten Node-Code.
// pointFromRegs ist nicht exportiert (lokal in createPoller) – der Funktionstext wird aus polling.js
// herausgeschnitten und mit denselben Hilfsfunktionen ausgewertet. Nur lesend.
//   node tools/node-vectors/point-from-regs.mjs > testdata/vectors/point_from_regs.json
import fs from 'node:fs';
import path from 'node:path';

const REF = process.env.DVHUB_NODE_REF || path.join(process.env.HOME, 'Projects/DVhub-release-110/dvhub');
const { s16 } = await import(path.join(REF, 'server-utils.js'));
const { decodeSunspecFloat32 } = await import(path.join(REF, 'services/inverter/sunspec.js'));
const src = fs.readFileSync(path.join(REF, 'polling.js'), 'utf8');
const start = src.indexOf('function pointFromRegs(regs, conf) {');
if (start < 0) throw new Error('pointFromRegs nicht gefunden');
let depth = 0, end = -1;
for (let i = src.indexOf('{', start); i < src.length; i += 1) {
  if (src[i] === '{') depth += 1;
  else if (src[i] === '}') { depth -= 1; if (depth === 0) { end = i + 1; break; } }
}
const pointFromRegs = new Function('s16', 'decodeSunspecFloat32', `${src.slice(start, end)}; return pointFromRegs;`)(s16, decodeSunspecFloat32);

// Deterministischer Zufall (mulberry32), damit die Datei reproduzierbar ist.
let seed = 20261110;
const rnd = () => { seed |= 0; seed = (seed + 0x6D2B79F5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const word = () => { const r = rnd(); if (r < 0.05) return 0xffff; if (r < 0.1) return 0; if (r < 0.15) return 32767; if (r < 0.2) return 0x8000; return Math.floor(rnd() * 65536); };

const confs = [];
for (const f of fs.readdirSync(path.join(REF, 'hersteller')).filter((n) => n.endsWith('.json') && !n.startsWith('.'))) {
  const p = JSON.parse(fs.readFileSync(path.join(REF, 'hersteller', f), 'utf8'));
  for (const [name, c] of Object.entries(p.points || {})) if (c && c.fc) confs.push({ id: `${f}:${name}`, conf: c });
}
// Zusätzliche Grenzfälle
confs.push(
  { id: 'uint32-le', conf: { quantity: 2, readType: 'uint32', wordOrder: 'le', scale: 0.001, offset: 0 } },
  { id: 'int32-scale', conf: { quantity: 2, readType: 'int32', scale: 0.1, offset: -5 } },
  { id: 'sum-signed', conf: { quantity: 3, sumRegisters: true, signed: true, scale: 1, offset: 0 } },
  { id: 'scale-1-3', conf: { quantity: 1, signed: true, scale: 1 / 3, offset: 0 } },
  { id: 'scale-0.0625', conf: { quantity: 1, signed: false, scale: 0.0625, offset: 0.0005 } },
  { id: 'float32-be', conf: { quantity: 2, readType: 'float32', scale: 1, offset: 0 } },
  { id: 'float32-le-scale', conf: { quantity: 2, readType: 'float32', wordOrder: 'le', scale: 0.01, offset: 0 } },
  { id: 'offset-neg', conf: { quantity: 1, signed: false, scale: 0.1, offset: -273.15 } },
);
const vectors = [];
for (const { id, conf } of confs) {
  for (let i = 0; i < 40; i += 1) {
    const q = Math.max(1, Number(conf.quantity || 1));
    const regs = Array.from({ length: q }, word);
    const out = pointFromRegs(regs, conf);
    vectors.push({ id, conf, regs, out: Object.is(out, -0) ? '-0' : out });
  }
}
process.stdout.write(JSON.stringify({ source: 'polling.js pointFromRegs (release/1.0.10)', count: vectors.length, vectors }, null, 0) + '\n');
