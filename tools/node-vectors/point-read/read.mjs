// Lese-Szenarien für `readPointValue` (services/inverter/point-read.js der gepinnten Referenz, direkt importiert):
// je Szenario eine Folge von Lesungen mit gemeinsamem Takt-Zustand (sfCache je Takt, sfBlockUnsupported je Poller)
// gegen ein Fake-Gerät. Aufgezeichnet wird jede Anfrage in Reihenfolge (Unit, FC, Adresse, Menge, atomic) mit
// Antwort (Wörter oder Fehler) und das Ergebnis (Wert bzw. Fehlertext + valueUnknown).
// Abgedeckt: combine/combineBlock (E4/E7), sfAddress Block und vorher/nachher mit Cache (E5), direction (E8),
// split (E9), quantityOf, notAvailableRaw, Fehlerwege – an den Profilen und synthetisch.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/read.mjs > testdata/vectors/point-read/read.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/inverter/point-read.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const { readPointValue } = await import(path.join(REF, 'services/inverter/point-read.js'));
const { createModbusTransport } = await import(path.join(REF, 'transport-modbus.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const CONN = { host: '127.0.0.1', port: 502, unitId: 1, timeoutMs: 1000 };
const hash = (seed, unit, fc, addr) => {
  let h = (seed * 2654435761 + unit * 40503 + fc * 7919 + addr * 97) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h = (h ^ (h >>> 15)) >>> 0; // vorzeichenlos (Codex da386b6 P2)
  const r = h % 100;
  if (r < 5) return 0xffff;
  if (r < 9) return 0;
  if (r < 12) return 0x7fff;
  return h & 0xffff;
};

// Fake-Gerät: Wort je (Unit, FC, Adresse); `seq[addr]` = Werte für die 1., 2., … Lesung dieses Registers (danach der
// letzte); `fail` = Fehler für passende Anfragen (`times` mal, dann normal). `cap` (E7): Registerdeckel der Verbindung
// – eine atomare Lesung darüber lehnt der echte Transport ab (MODBUS_ATOMIC_OVER_CAP, ohne Netz: die Prüfung läuft vor
// dem Verbindungsaufbau); die Bedingung hier ist die aus transport-modbus.js mbRequest.
function device({ seed = 1, seq = {}, fail = [], cap = 0 }) {
  const capped = cap ? createModbusTransport({ pacingFor: () => ({ maxRegistersPerRequest: cap }) }) : null;
  const count = new Map();
  const log = [];
  // Wie der Rahmenbau im Transport (Buffer.writeUInt16BE/UInt8: `+v`, NaN → 0, Nachkommastellen fallen).
  const wire = (v) => { const n = +v; return Number.isNaN(n) ? 0 : Math.trunc(n); };
  const read = (conf, opts) => {
    // transport.mbRequest: nur Lese-Funktionen (A6).
    if (![1, 2, 3, 4].includes(Number(conf.fc))) return Promise.reject(new Error(`modbus read: fc ${conf.fc} ist keine Lese-Funktion`));
    const req = { unitId: wire(conf.unitId), fc: wire(conf.fc), address: wire(conf.address), quantity: wire(conf.quantity), atomic: opts?.atomic === true };
    const total = Number(conf.quantity);
    if (capped && opts?.atomic && [3, 4].includes(Number(conf.fc)) && Number.isInteger(total) && total > cap
      && Number.isInteger(conf.address) && conf.address >= 0 && conf.address + total - 1 <= 0xffff) {
      return capped.mbRequest(conf, opts).catch((e) => {
        if (e?.code !== 'MODBUS_ATOMIC_OVER_CAP') throw new Error(`Generator: Transport lehnte anders ab: ${e?.message}`);
        log.push({ ...req, words: null, error: e.message, code: e.code });
        throw e;
      });
    }
    const f = fail.find((x) => !x.short && (x.address == null || x.address === req.address) && (x.quantity == null || x.quantity === req.quantity) && (x.times ?? 1) > 0);
    if (f) {
      f.times = (f.times ?? 1) - 1;
      log.push({ ...req, words: null, error: f.error });
      return Promise.reject(new Error(f.error));
    }
    const words = [];
    for (let i = 0; i < req.quantity; i += 1) {
      const a = req.address + i;
      const n = count.get(a) ?? 0;
      count.set(a, n + 1);
      const s = seq[a];
      words.push(s ? s[Math.min(n, s.length - 1)] & 0xffff : hash(seed, req.unitId, req.fc, a));
    }
    if (fail.some((x) => x.short && x.address === req.address)) words.pop();
    log.push({ ...req, words, error: null });
    return Promise.resolve(words);
  };
  return { read, log };
}

async function run(id, steps, dev) {
  const d = device(dev);
  const sfBlockUnsupported = new Set();
  let sfCache = new Map();
  const out = [];
  for (const st of steps) {
    if (st.newCycle) sfCache = new Map();
    const from = d.log.length;
    let result;
    try {
      const v = await readPointValue(st.conf, d.read, { sfCache, sfBlockUnsupported });
      result = { value: v === null ? null : Object.is(v, -0) ? '-0' : Number.isNaN(v) ? 'NaN' : v };
    } catch (e) {
      result = { error: String(e?.message ?? e), valueUnknown: e?.valueUnknown === true };
    }
    out.push({ conf: st.conf, newCycle: !!st.newCycle, requests: d.log.slice(from), result });
  }
  return { id, steps: out };
}

const scenarios = [];
const add = async (id, steps, dev = {}) => scenarios.push(await run(id, steps, dev));
const c = (o) => ({ ...CONN, ...o });

// --- Profile: alle Punkte/Zähler/Phasen mit Lese-Erweiterungen, je drei Gerätezustände -----------------------------
const PHASE_INHERIT = ['fc', 'host', 'port', 'unitId', 'timeoutMs', 'readType', 'wordOrder', 'signed', 'notAvailableRaw', 'scale', 'sign', 'sfAddress'];
const phase = (m, p) => { const o = {}; for (const k of PHASE_INHERIT) if (m[k] !== undefined) o[k] = m[k]; return Object.assign(o, p); };
const profDir = path.join(REF, 'hersteller');
for (const f of fs.readdirSync(profDir).filter((n) => n.endsWith('.json') && !n.startsWith('.')).sort()) {
  const p = JSON.parse(fs.readFileSync(path.join(profDir, f), 'utf8'));
  const prof = f.slice(0, -5);
  const unitId = Number(p.victron?.unitId ?? 1);
  const list = [];
  for (const [name, pc] of Object.entries(p.points || {})) {
    if (!pc || typeof pc !== 'object' || name.startsWith('_') || pc.sunspec || (!pc.fc && !pc.combine)) continue;
    list.push([`points.${name}`, { ...CONN, unitId, ...pc }]);
  }
  const m = p.meter;
  if (m && String(m.layout || '').toLowerCase() === 'point' && !m.sunspec) {
    const mc = { ...CONN, unitId, ...m };
    list.push(['meter', mc]);
    (Array.isArray(m.phases) ? m.phases : []).forEach((ph, i) => list.push([`meter.phases[${i}]`, phase(mc, ph)]));
  }
  for (const [name, conf] of list) {
    // Skalenfaktor- und Richtungsregister mit gültigen Werten belegen.
    const seq = {};
    const sfs = [conf.sfAddress, ...(conf.combine || []).map((t) => t.sfAddress)].filter((x) => x != null);
    for (const a of sfs) seq[a] = [0xfffe];
    if (conf.direction) seq[conf.direction.address] = [Number(Object.keys(conf.direction.values)[0])];
    for (const seed of [1, 2, 3]) await add(`${prof}:${name}#${seed}`, [{ conf }], { seed, seq });
  }
}

// --- Synthetisch -------------------------------------------------------------------------------------------------
const s16 = (x) => x & 0xffff;
// E5 Skalenfaktor
await add('sf-block', [{ conf: c({ fc: 3, address: 100, signed: true, sfAddress: 101 }) }], { seq: { 100: [1234], 101: [s16(-2)] } });
await add('sf-block-int32-vorher', [{ conf: c({ fc: 3, address: 102, readType: 'int32', sfAddress: 100 }) }], { seq: { 100: [s16(-1)] } });
await add('sf-not-implemented', [{ conf: c({ fc: 3, address: 100, sfAddress: 101 }) }], { seq: { 101: [0x8000] } });
await add('sf-ausserhalb', [{ conf: c({ fc: 3, address: 100, sfAddress: 101 }) }], { seq: { 101: [20] } });
await add('sf-block-ausnahme-dann-stabil', [
  { conf: c({ fc: 3, address: 200, sfAddress: 203 }) },
  { conf: c({ fc: 3, address: 200, sfAddress: 203 }), newCycle: true },
], { seq: { 203: [s16(-3)] }, fail: [{ address: 200, quantity: 4, error: 'modbus exception 2', times: 1 }] });
await add('sf-block-ausnahme-4', [{ conf: c({ fc: 3, address: 200, sfAddress: 203 }) }], { fail: [{ address: 200, quantity: 4, error: 'modbus exception 4', times: 1 }] });
await add('sf-block-zeitueberschreitung', [{ conf: c({ fc: 3, address: 200, sfAddress: 203 }) }], { fail: [{ address: 200, error: 'modbus timeout', times: 1 }] });
await add('sf-weit-stabil', [{ conf: c({ fc: 3, address: 300, quantity: 2, readType: 'uint32', sfAddress: 320 }) }], { seq: { 320: [1] } });
await add('sf-weit-wechselt-einmal', [{ conf: c({ fc: 4, address: 300, sfAddress: 320, scale: 2, sign: -1, offset: 1 }) }], { seq: { 320: [s16(-1), 0, 0] } });
await add('sf-weit-wechselt-immer', [{ conf: c({ fc: 4, address: 300, sfAddress: 320 }) }], { seq: { 320: [0, 1, 2, 3, 4, 5] } });
await add('sf-weit-not-implemented-nachher', [{ conf: c({ fc: 4, address: 300, sfAddress: 320 }) }], { seq: { 320: [1, 0x8000, 0x8000] } });
await add('sf-cache-im-takt', [
  { conf: c({ fc: 3, address: 300, sfAddress: 340 }) },
  { conf: c({ fc: 3, address: 310, sfAddress: 340 }) },
  { conf: c({ fc: 3, address: 310, sfAddress: 340 }), newCycle: true },
], { seq: { 340: [s16(-2)] } });
await add('sf-adresse-ungueltig', [{ conf: c({ fc: 3, address: 300, sfAddress: '340' }) }]);
await add('sf-ohne-antwort', [{ conf: c({ fc: 3, address: 300, sfAddress: 340 }) }], { fail: [{ address: 340, short: true }] });
await add('sf-split', [{ conf: c({ fc: 3, readType: 'int32', split: { low: 10, high: 30 }, sfAddress: 50 }) }], { seq: { 50: [s16(-1)] } });
// E9 split
await add('split-int32', [{ conf: c({ fc: 3, readType: 'int32', split: { low: 10, high: 30 }, scale: 0.1, wordOrder: 'le' }) }], { seq: { 10: [0xfffe], 30: [0xffff] } });
await add('split-high-wechselt-einmal', [{ conf: c({ fc: 3, readType: 'uint32', split: { low: 10, high: 30 } }) }], { seq: { 10: [5, 6], 30: [0, 1, 1] } });
await add('split-high-wechselt-immer', [{ conf: c({ fc: 3, readType: 'uint32', split: { low: 10, high: 30 } }) }], { seq: { 30: [0, 1, 2, 3, 4] } });
await add('split-ohne-readtype', [{ conf: c({ fc: 3, split: { low: 10, high: 30 } }) }]);
await add('split-adressen-fehlen', [{ conf: c({ fc: 3, readType: 'int32', split: { low: 10 } }) }]);
await add('split-ohne-antwort', [{ conf: c({ fc: 3, readType: 'int32', split: { low: 10, high: 30 } }) }], { fail: [{ address: 30, short: true }] });
// E4/E7 combine
await add('combine-zwei', [{ conf: c({ fc: 4, signed: true, scale: 0.1, offset: 2, combine: [{ address: 10 }, { address: 20, sign: -1, readType: 'uint32' }] }) }]);
await add('combine-na', [{ conf: c({ fc: 4, notAvailableRaw: [65535], combine: [{ address: 10 }, { address: 20 }] }) }], { seq: { 20: [65535] } });
await add('combine-erbt-readtype', [{ conf: c({ fc: 3, readType: 'int32', wordOrder: 'swap', combine: [{ address: 10 }, { address: 12, readType: '' }] }) }]);
await add('combine-exact', [{ conf: c({ fc: 3, scale: 1e6, combine: [{ address: 10, scale: 0.000001 }, { address: 11, scale: 0.000001 }] }) }], { seq: { 10: [1234], 11: [2345] } });
await add('combine-leer', [{ conf: c({ fc: 3, combine: [] }) }]);
await add('combine-zu-viele', [{ conf: c({ fc: 3, combine: Array.from({ length: 17 }, (_, i) => ({ address: i })) }) }]);
await add('combine-verschachtelt', [{ conf: c({ fc: 3, combine: [{ address: 1, combine: [] }] }) }]);
await add('combine-kein-objekt', [{ conf: c({ fc: 3, combine: [5] }) }]);
await add('combine-adresse-ungueltig', [{ conf: c({ fc: 3, combine: [{ address: '7' }] }) }]);
await add('combine-kein-array', [{ conf: c({ fc: 3, combine: { address: 1 } }) }]);
await add('combine-term-split', [{ conf: c({ fc: 3, combine: [{ readType: 'int32', split: { low: 1, high: 3 } }, { address: 5, signed: true }] }) }]);
await add('combine-term-fehler', [{ conf: c({ fc: 3, combine: [{ address: 1 }, { address: 2 }] }) }], { fail: [{ address: 2, error: 'modbus timeout' }] });
await add('combine-mit-sf', [{ conf: c({ fc: 3, sfAddress: 90, combine: [{ address: 10 }, { address: 20, sign: -1 }] }) }], { seq: { 90: [s16(-1)] } });
await add('combine-mit-sf-null', [{ conf: c({ fc: 3, sfAddress: 90, combine: [{ address: 10 }] }) }], { seq: { 90: [0x8000] } });
await add('combine-term-direction', [{ conf: c({ fc: 3, combine: [{ address: 10, direction: { address: 11, values: { 0: 1, 1: -1 } } }] }) }], { seq: { 11: [1] } });
await add('combineblock', [{ conf: c({ fc: 4, combineBlock: true, readType: 'int32', notAvailableRaw: [2147483648], combine: [{ address: 30, quantity: 2 }, { address: 40, quantity: 2, sign: -1 }] }) }]);
await add('combineblock-na', [{ conf: c({ fc: 4, combineBlock: true, readType: 'uint32', notAvailableRaw: [4294967295], combine: [{ address: 30 }, { address: 34 }] }) }], { seq: { 34: [0xffff], 35: [0xffff] } });
await add('combineblock-eigener-fc', [{ conf: c({ fc: 4, combineBlock: true, combine: [{ address: 30 }, { address: 40, fc: 3 }] }) }]);
await add('combineblock-gleicher-fc', [{ conf: c({ fc: 4, combineBlock: true, combine: [{ address: 30, fc: 4, unitId: 1 }, { address: 31 }] }) }]);
await add('combineblock-spanne', [{ conf: c({ fc: 4, combineBlock: true, combine: [{ address: 0 }, { address: 125 }] }) }]);
await add('combineblock-split', [{ conf: c({ fc: 4, combineBlock: true, combine: [{ address: 0 }, { split: { low: 1, high: 2 }, readType: 'int32' }] }) }]);
await add('combineblock-kurz', [{ conf: c({ fc: 4, combineBlock: true, combine: [{ address: 50 }, { address: 52 }] }) }], { fail: [{ address: 50, short: true }] });
await add('combineblock-mit-sf', [{ conf: c({ fc: 4, combineBlock: 'ja', sfAddress: 70, combine: [{ address: 50 }, { address: 52 }] }) }], { seq: { 70: [2] } });
// E8 direction
const DIR = { address: 61, values: { 0: 1, 1: -1 } };
await add('direction-block', [{ conf: c({ fc: 3, address: 60, scale: 10, direction: DIR }) }], { seq: { 60: [s16(-50)], 61: [1] } });
await add('direction-block-signed', [{ conf: c({ fc: 3, address: 60, signed: true, direction: DIR }) }], { seq: { 60: [s16(-50)], 61: [0] } });
await add('direction-null-wert', [{ conf: c({ fc: 3, address: 60, notAvailableRaw: [65535], direction: DIR }) }], { seq: { 60: [65535], 61: [7] } });
await add('direction-unbekannt', [{ conf: c({ fc: 3, address: 60, direction: DIR }) }], { seq: { 61: [7] } });
await add('direction-null', [{ conf: c({ fc: 3, address: 60, direction: DIR }) }], { seq: { 60: [0], 61: [1] } });
await add('direction-block-ausnahme', [
  { conf: c({ fc: 3, address: 60, direction: DIR }) },
  { conf: c({ fc: 3, address: 60, direction: DIR }), newCycle: true },
], { seq: { 61: [1] }, fail: [{ address: 60, quantity: 2, error: 'modbus exception 3', times: 1 }] });
await add('direction-weit-wechselt', [{ conf: c({ fc: 4, address: 10, readType: 'int32', direction: { address: 90, values: { 2: -1, 3: 1 } } }) }], { seq: { 90: [2, 3, 3] } });
await add('direction-weit-wechselt-immer', [{ conf: c({ fc: 4, address: 10, direction: { address: 90, values: { 0: 1, 1: -1 } } }) }], { seq: { 90: [0, 1, 0, 1, 0] } });
await add('direction-combine', [{ conf: c({ fc: 4, combine: [{ address: 10 }, { address: 12 }], direction: { address: 11, values: { 1: -1, 0: 1 } } }) }], { seq: { 11: [0] } });
await add('direction-mit-sign', [{ conf: c({ fc: 3, address: 60, sign: -1, direction: DIR }) }]);
await add('direction-kein-objekt', [{ conf: c({ fc: 3, address: 60, direction: [61] }) }]);
await add('direction-adresse', [{ conf: c({ fc: 3, address: 60, direction: { address: -1, values: { 0: 1 } } }) }]);
await add('direction-werte-leer', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: {} } }) }]);
await add('direction-rohwert', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: { 'x1': 1 } } }) }]);
await add('direction-rohwert-gross', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: { 70000: 1 } } }) }]);
await add('direction-faktor', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: { 0: 2 } } }) }]);
await add('direction-faktor-text', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: { 0: '1' } } }) }]);
await add('direction-doppelt', [{ conf: c({ fc: 3, address: 60, direction: { address: 61, values: { '01': -1, 1: 1, 0: 1 } } }) }], { seq: { 61: [3] } });
await add('direction-zeitueberschreitung', [{ conf: c({ fc: 3, address: 60, direction: DIR }) }], { fail: [{ address: 60, error: 'modbus timeout' }] });
await add('direction-weit-ohne-antwort', [{ conf: c({ fc: 3, address: 60, direction: { address: 99, values: { 0: 1 } } }) }], { fail: [{ address: 99, short: true }] });
// quantityOf, einfache Punkte, Fehler
await add('int32-ohne-quantity', [{ conf: c({ fc: 3, address: 400, readType: 'INT32', wordOrder: 'swapped' }) }]);
await add('float32-ohne-quantity', [{ conf: c({ fc: 3, address: 400, readType: 'float32' }) }], { seq: { 400: [0x3fc0], 401: [0] } });
await add('quantity-text', [{ conf: c({ fc: 3, address: 400, quantity: '3', sumRegisters: true, signed: true }) }]);
await add('adresse-text', [{ conf: c({ fc: 3, address: '843' }) }]);
await add('fc-schreiben', [{ conf: c({ fc: 6, address: 400 }) }]);
await add('fc-fehlt', [{ conf: { host: '127.0.0.1', port: 502, unitId: 1, address: 400 } }]);
await add('zeitueberschreitung', [{ conf: c({ fc: 4, address: 400 }) }], { fail: [{ address: 400, error: 'modbus timeout' }] });
// E7: Registerdeckel der Verbindung (maxRegistersPerRequest) – atomare Lesungen darüber
await add('e7-direction-block-ueber-deckel', [
  { conf: c({ fc: 3, address: 60, direction: DIR }) },
  { conf: c({ fc: 3, address: 60, direction: DIR }), newCycle: true },
], { cap: 1, seq: { 60: [1200], 61: [1] } });
await add('e7-direction-weit-ueber-deckel', [{ conf: c({ fc: 4, address: 10, readType: 'int32', direction: { address: 90, values: { 0: 1, 1: -1 } } }) }], { cap: 1, seq: { 90: [1] } });
await add('e7-sf-block-ueber-deckel', [{ conf: c({ fc: 3, address: 100, sfAddress: 101 }) }], { cap: 1, seq: { 101: [s16(-1)] } });
await add('e7-sf-weit-unter-deckel', [{ conf: c({ fc: 3, address: 100, sfAddress: 120 }) }], { cap: 1, seq: { 120: [s16(-1)] } });
await add('e7-combineblock-ueber-deckel', [{ conf: c({ fc: 4, combineBlock: true, readType: 'int32', combine: [{ address: 30 }, { address: 32, sign: -1 }] }) }], { cap: 2 });
await add('e7-combineblock-am-deckel', [{ conf: c({ fc: 4, combineBlock: true, readType: 'int32', combine: [{ address: 30 }, { address: 32, sign: -1 }] }) }], { cap: 4 });
await add('e7-punkt-ueber-deckel', [{ conf: c({ fc: 3, address: 400, readType: 'int32' }) }], { cap: 1 });
await add('e7-punkt-am-deckel', [{ conf: c({ fc: 3, address: 400, readType: 'int32' }) }], { cap: 2 });
await add('e7-punkt-fc1-ohne-deckel', [{ conf: c({ fc: 1, address: 400, quantity: 16 }) }], { cap: 2 });
await add('e7-split-unter-deckel', [{ conf: c({ fc: 3, readType: 'int32', split: { low: 10, high: 30 } }) }], { cap: 1 });
await add('e7-combine-einzeln-unter-deckel', [{ conf: c({ fc: 3, combine: [{ address: 10, readType: 'int32' }, { address: 20 }] }) }], { cap: 2 });

process.stdout.write(JSON.stringify({ source: 'services/inverter/point-read.js readPointValue', refCommit, count: scenarios.length, scenarios }) + '\n');
