// Golden-Vektoren für den Dekoder der Lese-Engine: `decodePointRegs` aus services/inverter/point-read.js der
// gepinnten Node-Referenz (testdata/hersteller/PIN.txt), direkt importiert – kein ausgeschnittener Code.
// Abgedeckt: alle Lesepunkte, Zähler (auch Phasen) und combine-Einträge der 21 Profile, dazu Grenzfälle für
// notAvailableRaw (16/32 Bit), sign, Skalenfaktor sf (−10…10), exact (ohne toFixed(3)), Wortfolge-Aliase
// (swap/swapped, Groß-/Kleinschreibung), rawSentinels/rawSentinelMap mit Vorzeichen, Summen.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/decode.mjs > testdata/vectors/point-read/decode.json
// Nur lesend: die Referenz wird importiert, nichts wird geschrieben.
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/inverter/point-read.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const { decodePointRegs } = await import(path.join(REF, 'services/inverter/point-read.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

// Deterministischer Zufall (mulberry32).
let seed = 20261120;
const rnd = () => { seed |= 0; seed = (seed + 0x6D2B79F5) | 0; let t = Math.imul(seed ^ (seed >>> 15), 1 | seed); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
const word = () => {
  const r = rnd();
  if (r < 0.06) return 0xffff;
  if (r < 0.1) return 0;
  if (r < 0.14) return 0x7fff;
  if (r < 0.18) return 0x8000;
  if (r < 0.22) return 1;
  return Math.floor(rnd() * 65536);
};

const COMBINE_INHERIT = ['fc', 'host', 'port', 'unitId', 'timeoutMs', 'readType', 'wordOrder', 'signed', 'notAvailableRaw'];
const merge = (parent, term) => {
  const out = {};
  for (const k of COMBINE_INHERIT) if (parent[k] !== undefined) out[k] = parent[k];
  Object.assign(out, term);
  delete out.combine;
  return out;
};
const PHASE_INHERIT = ['fc', 'host', 'port', 'unitId', 'timeoutMs', 'readType', 'wordOrder', 'signed', 'notAvailableRaw', 'scale', 'sign', 'sfAddress'];
const phase = (m, p) => { const out = {}; for (const k of PHASE_INHERIT) if (m[k] !== undefined) out[k] = m[k]; return Object.assign(out, p); };
const WIDE = new Set(['int32', 'uint32', 'float32']);
const qty = (c) => { const q = Number(c.quantity); if (Number.isInteger(q) && q > 0) return q; return WIDE.has(String(c.readType || '').toLowerCase()) ? 2 : 1; };

const confs = [];
const profDir = path.join(REF, 'hersteller');
for (const f of fs.readdirSync(profDir).filter((n) => n.endsWith('.json') && !n.startsWith('.')).sort()) {
  const p = JSON.parse(fs.readFileSync(path.join(profDir, f), 'utf8'));
  const id = f.slice(0, -5);
  for (const [name, c] of Object.entries(p.points || {})) {
    if (!c || typeof c !== 'object' || name.startsWith('_')) continue;
    if (Array.isArray(c.combine)) c.combine.forEach((t, i) => confs.push({ id: `${id}:${name}.combine[${i}]`, conf: merge(c, t) }));
    else if (c.fc != null) confs.push({ id: `${id}:${name}`, conf: c });
  }
  const m = p.meter;
  if (m && typeof m === 'object') {
    if (Array.isArray(m.combine)) m.combine.forEach((t, i) => confs.push({ id: `${id}:meter.combine[${i}]`, conf: merge(m, t) }));
    else confs.push({ id: `${id}:meter`, conf: m });
    (Array.isArray(m.phases) ? m.phases : []).forEach((ph, i) => confs.push({ id: `${id}:meter.phases[${i}]`, conf: phase(m, ph) }));
    if (m.fallback && typeof m.fallback === 'object') confs.push({ id: `${id}:meter.fallback`, conf: { ...m, ...m.fallback } });
  }
}
// Grenzfälle
const syn = (id, conf) => confs.push({ id, conf });
for (const wo of ['be', 'big', 'BE', 'le', 'little', 'LE', 'Little', 'swap', 'swapped', 'SWAP', 'Swapped', 'x', '', 'lo']) {
  syn(`wordOrder-${wo || 'leer'}-int32`, { quantity: 2, readType: 'int32', wordOrder: wo, scale: 1 });
  syn(`wordOrder-${wo || 'leer'}-float32`, { quantity: 2, readType: 'float32', wordOrder: wo });
}
for (const s of [-1, 1, -2, 0, '-1', '1']) {
  syn(`sign-${s}-s16`, { quantity: 1, signed: true, scale: 0.1, sign: s });
  syn(`sign-${s}-uint32`, { quantity: 2, readType: 'uint32', scale: 10, sign: s, offset: 3 });
}
syn('na-16-ffff', { quantity: 1, signed: true, notAvailableRaw: [65535] });
syn('na-16-text', { quantity: 1, notAvailableRaw: ['32767', 65535], scale: 0.01 });
syn('na-16-sum', { quantity: 3, sumRegisters: true, signed: true, notAvailableRaw: [32768] });
syn('na-16-quantity2-no-sum', { quantity: 2, signed: false, notAvailableRaw: [0] });
syn('na-32-int32', { quantity: 2, readType: 'int32', notAvailableRaw: [2147483647, 4294967295], scale: 1 });
syn('na-32-uint32-le', { quantity: 2, readType: 'uint32', wordOrder: 'le', notAvailableRaw: [4294967295] });
syn('na-32-swapped', { quantity: 2, readType: 'int32', wordOrder: 'swapped', notAvailableRaw: [2147483647] });
syn('na-float32-ignored', { quantity: 2, readType: 'float32', notAvailableRaw: [65535] });
syn('int32-ein-wort', { quantity: 1, readType: 'int32', signed: true, notAvailableRaw: [65535] });
syn('sentinel-sign', { quantity: 1, signed: true, scale: 10, sign: -1, rawSentinels: [-1, 0], rawSentinelMap: { '-1': 32767 } });
syn('sentinel-map-two', { quantity: 1, signed: false, scale: 2, rawSentinelMap: { 7: 1, 3: 1, b: 2, '-2': 3 } });
syn('sum-uint', { quantity: 4, sumRegisters: true, scale: 0.5, sign: -1 });
syn('sum-quantity-text', { quantity: '3', sumRegisters: 1, signed: 'ja' });
syn('scale-text', { quantity: 1, scale: '0.001', offset: '-2.5' });
syn('scale-null', { quantity: 1, scale: null, offset: null, sign: null });

const SF = [null, -10, -4, -3, -2, -1, 0, 1, 2, 3, 10];
const vectors = [];
for (const { id, conf } of confs) {
  for (let i = 0; i < 24; i += 1) {
    const n = Math.max(1, qty(conf), Number(conf.quantity) || 0);
    const regs = Array.from({ length: n }, word);
    // Ein paar Vektoren genau auf den notAvailableRaw-Werten.
    if (Array.isArray(conf.notAvailableRaw) && i % 6 === 5) {
      const na = Number(conf.notAvailableRaw[i % conf.notAvailableRaw.length]);
      if (n >= 2 && WIDE.has(String(conf.readType || '').toLowerCase())) {
        const le = /^l|^swap/i.test(String(conf.wordOrder || ''));
        const hi = Math.floor(na / 0x10000) & 0xffff; const lo = na & 0xffff;
        regs[0] = le ? lo : hi; regs[1] = le ? hi : lo;
      } else regs[n - 1] = na & 0xffff;
    }
    const opts = {};
    if (i % 3 === 1) opts.exact = true;
    if (i % 4 === 2) opts.sf = SF[i % SF.length];
    const out = decodePointRegs(regs, conf, opts);
    vectors.push({ id, conf, regs, opts, out: out === null ? null : Object.is(out, -0) ? '-0' : Number.isNaN(out) ? 'NaN' : out });
  }
}
// Leere Register
vectors.push({ id: 'leer', conf: { quantity: 1 }, regs: [], opts: {}, out: null });
process.stdout.write(JSON.stringify({ source: 'services/inverter/point-read.js decodePointRegs', refCommit, count: vectors.length, vectors }) + '\n');
