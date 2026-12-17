// Sungrow lesend (services/inverter/sungrow.js und sungrow-second.js der gepinnten Referenz, direkt importiert):
// * identify: `identifySungrow(read)` gegen ein Fake-Gerät (Anfragen, Ergebnis oder Fehler);
// * info: `decodeSungrowInfoBlock(regs)`; strings: `decodeSungrowString(regs)`; running: `runningStateText`,
//   `isSungrowEmergencyCharge`; realSoc: `sungrowRealSocPct`;
// * second: `resolveSecondInverter(cfg)`, `secondInverterTelemetry(state, cfg, opts)`, `sungrowSystemSoc`,
//   `sungrowSocFloor`, `sungrowSystemTelemetry`, `sungrowSecondView`;
// * secondTicks: `createSungrowSecond(ctx).tick()` mit Fake-Transport und Fake-Uhr – Anfragen je Takt und
//   veröffentlichter Zustand (ohne `health`).
// * socGuard (M37): `createSungrowSocGuard().check(key, raw, { monoMs })` über feste Folgen (Sprung, Bestätigung,
//   Haltegrenze, Obergrenze 40, fehlende Werte, reset).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/point-read/sungrow.mjs > testdata/vectors/point-read/sungrow.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/inverter/sungrow.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const S = await import(path.join(REF, 'services/inverter/sungrow.js'));
const { createSungrowSecond } = await import(path.join(REF, 'services/inverter/sungrow-second.js'));
const { createSungrowSocGuard } = await import(path.join(REF, 'services/inverter/sungrow-soc-guard.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const hash = (seed, a) => {
  let h = (seed * 2654435761 + a * 40503) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h = (h ^ (h >>> 15)) >>> 0;
  return h;
};
const words = (s, n) => {
  const b = Buffer.alloc(n * 2);
  Buffer.from(s, 'utf8').copy(b);
  return Array.from({ length: n }, (_, i) => b.readUInt16BE(i * 2));
};

// --- identify ---------------------------------------------------------------------------------------------------
// Gerät: Wert je Drahtadresse (Liste = ab Adresse), `fail[addr]` = Fehlertext.
function device({ regs = {}, fail = {} }) {
  const log = [];
  const read = async (req) => {
    log.push({ ...req });
    if (fail[req.address] != null) throw new Error(fail[req.address]);
    const base = regs[req.address];
    return Array.from({ length: req.quantity }, (_, i) => (Array.isArray(base) ? (base[i] ?? 0) : i === 0 ? (base ?? 0) : 0));
  };
  return { read, log };
}
const SERIAL = words('A2341234567', 10);
const ID = [
  ['sh10rt', { regs: { 4999: [0xe03, 100], 4989: SERIAL, 5627: 100, 5638: 960 } }],
  ['sh6rs', { regs: { 4999: [0xd10, 60], 4989: words('B99', 10), 5627: 0, 5638: 0 } }],
  ['sg-unbekannt', { regs: { 4999: [0x0e7f, 120], 4989: SERIAL, 5627: 0xffff, 5638: 0xffff } }],
  ['typ-ffff', { regs: { 4999: [0xffff, 0xffff], 4989: words('', 10) } }],
  ['zusatz-fehlt', { regs: { 4999: [0xe28, 250] }, fail: { 4989: 'modbus timeout', 5627: 'modbus exception 2', 5638: 'modbus timeout' } }],
  ['seriennummer-utf8', { regs: { 4999: [0xe00, 50], 4989: words(' Ä1–ß ', 10), 5627: 50, 5638: 1 } }],
  ['seriennummer-ungueltig', { regs: { 4999: [0xe00, 50], 4989: [0x41c3, 0x2841, 0xff42, 0xe282, 0x0000], 5627: 50 } }],
  ['kopf-fehlt', { fail: { 4999: 'modbus timeout' } }],
];
const identify = [];
for (const [id, dev] of ID) {
  const d = device(dev);
  let result;
  try { result = { ok: await S.identifySungrow(d.read) }; } catch (e) { result = { error: String(e?.message ?? e) }; }
  identify.push({ id, device: dev, requests: d.log, result });
}

// --- reine Funktionen -------------------------------------------------------------------------------------------
const info = [];
for (let seed = 1; seed <= 12; seed += 1) {
  const regs = Array.from({ length: 46 }, (_, i) => {
    const h = hash(seed, i);
    const r = h % 10;
    return r === 0 ? 0xffff : r === 1 ? 0x7fff : r === 2 ? 0x8000 : h & 0xffff;
  });
  info.push({ regs, out: S.decodeSungrowInfoBlock(regs) });
}
info.push({ regs: Array.from({ length: 45 }, () => 1), out: S.decodeSungrowInfoBlock(Array.from({ length: 45 }, () => 1)) });
const statesRegs = Array.from({ length: 46 }, () => 0); statesRegs[0] = 0x4001; statesRegs[25] = 0xff9c;
info.push({ regs: statesRegs, out: S.decodeSungrowInfoBlock(statesRegs) });

const strings = [[], words('ABC', 3), [0x4100, 0x4242], words('  x  ', 4), [0xc3a4, 0xc3b6], [0xffff], [0x0041], words('€uro', 4), [0xe282]]
  .map((regs) => ({ regs, out: S.decodeSungrowString(regs) }));
const CODES = [0, 0x40, 0x400, 0x800, 0x1000, 0x4000, 0x4001, 0x8000, 1, 0x1300, 2, 0x1500, 4, 0x1400, 8, 0x1200, 0x10, 0x1600, 0x20, 0x9100,
  0x8100, 0x80, 0x8200, 0x5500, 0x100, 0x1234, 0xffff, 3, null];
const running = CODES.map((c) => ({ code: c, text: S.runningStateText(c), emergency: S.isSungrowEmergencyCharge(c) }));
const SOCS = [[50, 10, 100], [0, 10, 100], [100, 10, 100], [50, null, 100], [50, 10, null], [50, 60, 60], [50, 70, 60], [120, 0, 100],
  [-5, 0, 100], [null, 10, 100], [33.3, 5, 95], ['', 10, 100], [50, '', 100], [50, '10', '90'], [NaN, 10, 100], [50, 10.5, 99.5]];
const realSoc = SOCS.map(([r, mn, mx]) => ({ args: [r, mn, mx].map((x) => (Number.isNaN(x) ? 'NaN' : x)), out: S.sungrowRealSocPct(r, mn, mx) }));

const CFGS = [
  {}, { sungrow: {} }, { sungrow: { secondInverter: null } },
  { sungrow: { secondInverter: { host: ' 10.0.0.2 ', port: '1502', unitId: '3', timeoutMs: 800, aggregateTelemetry: true, batteryCapacityWh: 9600 } } },
  { sungrow: { secondInverter: { host: 'h', port: 0, unitId: 'x', timeoutMs: -1, aggregateTelemetry: 'true' } } },
  { sungrow: { secondInverter: { host: 'h', control: 'self-only', ratioMasterPct: 150, socBalanceDeadbandPct: 70 } } },
  { sungrow: { secondInverter: { host: 'h', control: 'split', strategyCharge: 'ratio', ratioMasterPct: 30, socBalanceDeadbandPct: -3 } } },
  { sungrow: { secondInverter: { host: 'h', strategyCharge: 'by-power', strategyDischarge: 'priority-slave', maxChargeW: '5000', maxDischargeW: 'x' } } },
  { sungrow: { secondInverter: { host: '' } } },
];
const resolve = CFGS.map((cfg) => ({ cfg, out: S.resolveSecondInverter(cfg) }));

const NOW = 1_763_600_000_000;
const SEC = { online: true, updatedAt: NOW - 1000, batteryPowerW: -1200, pvPowerW: 3000, socPct: 55.5, bdcRatedW: 5000, maxChargeWDevice: 4000, maxDischargeWDevice: 0, minSocPctDevice: 10, maxSocPctDevice: 95, runningState: 0, emergencyCharge: false };
const AGG = { sungrow: { secondInverter: { host: 'h', aggregateTelemetry: true } } };
const TEL = [
  ['aus', {}, { sungrowSecond: SEC }],
  ['ok', AGG, { sungrowSecond: SEC }],
  ['offline', AGG, { sungrowSecond: { ...SEC, online: false } }],
  ['alt', AGG, { sungrowSecond: { ...SEC, updatedAt: NOW - 20001 } }],
  ['grenze-alt', AGG, { sungrowSecond: { ...SEC, updatedAt: NOW - 20000 } }],
  ['notladung', AGG, { sungrowSecond: { ...SEC, runningState: 0x4001 } }],
  ['notladung-flag', AGG, { sungrowSecond: { ...SEC, emergencyCharge: true } }],
  ['werte-null', AGG, { sungrowSecond: { online: true, updatedAt: NOW, batteryPowerW: null, pvPowerW: 'x', socPct: null } }],
  ['ohne-zustand', AGG, {}],
];
const telemetry = TEL.map(([id, cfg, state]) => ({ id, cfg, state, out: S.secondInverterTelemetry(state, cfg, { nowMs: NOW }) }));
const SYS = [
  [{ batteryPowerW: 1000, pvPowerW: 2000, pvTotalW: 2500, soc: 40 }, { batteryPowerW: -300, pvPowerW: 1500, socPct: 60 }, { masterCapacityWh: 10000, secondCapacityWh: 5000 }],
  [{ batteryPowerW: 1000, pvPowerW: 2000, soc: 40 }, { batteryPowerW: null, pvPowerW: 1500, socPct: null }, {}],
  [{ batteryPowerW: null, pvPowerW: null, soc: null }, { batteryPowerW: 5, pvPowerW: 5, socPct: 20 }, {}],
  [{ batteryPowerW: 0.1, pvPowerW: 0.2, pvTotalW: 0.3, soc: 33.333 }, { batteryPowerW: 0.2, pvPowerW: 0.1, socPct: 66.667 }, { masterCapacityWh: 0, secondCapacityWh: 7 }],
  [{ batteryPowerW: 10, pvPowerW: 10, soc: 10 }, null, {}],
];
const system = SYS.map(([v, s, o]) => ({ victron: v, second: s, opts: o, out: S.sungrowSystemTelemetry(v, s, o) }));
const socs = [[40, 60, {}], [40, 60, { masterCapacityWh: 10000, secondCapacityWh: 5000 }], [null, 60, {}], [40, null, {}], [null, null, {}], [33.3, 66.7, { masterCapacityWh: 1 }]]
  .map(([m, s, o]) => ({ args: [m, s, o], soc: S.sungrowSystemSoc(m, s, o), floor: S.sungrowSocFloor(m, s) }));
const views = [
  ['aus', {}, {}],
  ['online', AGG, { sungrowSecond: { ...SEC, batteryCapacitySuggestionWh: 9600, batteryCapacityLimitWh: 9000, runningStateText: 'Betrieb (Netz)', reason: null, health: { x: 1 }, tickMs: 5000 } }],
  ['offline', AGG, { sungrowSecond: { ...SEC, online: false, reason: 'read_failed', tickMs: 'x' } }],
  ['start', { sungrow: { secondInverter: { host: 'h' } } }, { sungrowSecond: { online: null, reason: 'starting' } }],
].map(([id, cfg, state]) => ({ id, cfg, state, out: S.sungrowSecondView(state, cfg) }));

// --- zweiter WR: Takte -----------------------------------------------------------------------------------------
// Fake-Transport: Antwort je (FC, Adresse) aus `regs` (sonst Hash), Fehler nach Plan je Takt.
const SECOND_CFG = { sungrow: { secondInverter: { host: '10.0.0.2', port: 502, unitId: 1, timeoutMs: 1500, aggregateTelemetry: true } } };
const SECOND = [
  { id: 'gesund', cfg: SECOND_CFG, ticks: 8, step: 5000, fail: () => null },
  { id: 'block-ausnahme', cfg: SECOND_CFG, ticks: 6, step: 5000, fail: (t, r) => (r.fc === 3 && r.quantity > 1 ? 'modbus exception 2' : null) },
  { id: 'block-zeitueberschreitung', cfg: SECOND_CFG, ticks: 5, step: 5000, fail: (t, r) => (r.fc === 3 && r.quantity > 1 && t < 2 ? 'modbus timeout' : null) },
  { id: 'offline-und-zurueck', cfg: SECOND_CFG, ticks: 9, step: 5000, fail: (t, r) => (t >= 2 && t <= 5 && r.address === 5213 ? 'modbus timeout' : null) },
  { id: 'kurzer-zustandsblock', cfg: SECOND_CFG, ticks: 3, step: 5000, short: true, fail: () => null },
  { id: 'notladung', cfg: SECOND_CFG, ticks: 3, step: 5000, emergency: true, fail: () => null },
  { id: 'nicht-konfiguriert', cfg: {}, ticks: 2, step: 5000, fail: () => null },
];
const secondTicks = [];
for (const sc of SECOND) {
  let now = NOW;
  let tick = 0;
  const log = [];
  const transport = {
    type: 'modbus',
    mbRequest: async (r) => {
      const req = { host: r.host, port: r.port, unitId: r.unitId, fc: r.fc, address: r.address, quantity: r.quantity, timeoutMs: r.timeoutMs };
      const err = sc.fail(tick, req);
      let words = null;
      if (!err) {
        words = Array.from({ length: r.quantity }, (_, i) => {
          const a = r.address + i;
          if (sc.emergency && a === 12999) return 0x4001;
          if (a === 13057 || a === 13058) return 950;
          if (a === 13058 + 0 && r.quantity === 1) return 950;
          return hash(tick + 1, a * 7 + r.fc) & 0xffff;
        });
        if (sc.short && r.address === 12999) words = words.slice(0, 40);
      }
      log.push({ tick, ...req, words, error: err });
      if (err) throw new Error(err);
      return words;
    },
  };
  const state = {};
  const second = createSungrowSecond({ state, getCfg: () => sc.cfg, pushLog: () => {} }, { transport, now: () => now });
  const out = [];
  for (tick = 0; tick < sc.ticks; tick += 1) {
    await second.tick();
    const { health, ...pub } = state.sungrowSecond;
    out.push({ now, state: pub });
    now += sc.step;
  }
  secondTicks.push({ id: sc.id, cfg: sc.cfg, t0: NOW, step: sc.step, requests: log, ticks: out });
}

// --- M37: Plausibilität des Ladestands ------------------------------------------------------------------------------
const MIN = 60_000;
const GUARD = [
  ['ruhig', [[50, 0], [51, 5000], [52.5, 10000], [52, 15000]]],
  ['null-beim-wiederverbinden', [[63, 0], [0, 5000], [0, 10000], [63.4, 15000], [63, 20000]]],
  ['echter-sprung-bestaetigt', [[80, 0], [20, 60_000], [21, 2 * MIN], [20, 3 * MIN], [22, 4 * MIN], [21, 5 * MIN], [21, 6 * MIN], [21.5, 6.5 * MIN]]],
  ['bestaetigung-zu-kurz', [[80, 0], [20, 5000], [20, 10000], [20, 15000], [20, 20000], [20, 25000], [20, 30000]]],
  ['haltegrenze', [[70, 0], [5, MIN], [5.5, 4 * MIN], [30, 9 * MIN], [30, 10 * MIN], [30, 10 * MIN + 1], [31, 11 * MIN], [31, 12 * MIN]]],
  ['haltegrenze-genau', [[70, 0], [5, MIN], [5, 10 * MIN], [5, 10 * MIN + 1]]],
  ['obergrenze-40', [[90, 0], [45, 60 * MIN], [49, 60 * MIN + 1], [10, 120 * MIN]]],
  ['schnelle-rate', [[40, 0], [47, MIN], [55.1, 3 * MIN], [56, 3 * MIN]]],
  ['fehlende-werte', [[null, 0], [50, 1000], ['', 2000], ['x', 3000], [49, 4000], [10, null], [10, NaN], ['48', 5000]]],
  ['zeit-rueckwaerts', [[50, 100_000], [60, 90_000], [55, 95_000], [52, 120_000]]],
  ['schwankende-bestaetigung', [[80, 0], [20, MIN], [30, 2 * MIN], [20, 3 * MIN], [23, 4 * MIN], [26, 5 * MIN], [28.5, 6 * MIN], [30, 7 * MIN], [31, 8 * MIN]]],
];
const socGuard = GUARD.map(([id, seq]) => {
  const g = createSungrowSocGuard();
  const out = [];
  for (const [raw, monoMs] of seq) {
    out.push({ key: 'master', raw, monoMs: Number.isNaN(monoMs) ? 'NaN' : monoMs, out: g.check('master', raw, { monoMs }) });
    out.push({ key: 'slave', raw: 50, monoMs: Number.isNaN(monoMs) ? 'NaN' : monoMs, out: g.check('slave', 50, { monoMs }) });
  }
  g.reset('master');
  out.push({ key: 'master', raw: 7, monoMs: 1e9, reset: 'master', out: g.check('master', 7, { monoMs: 1e9 }) });
  out.push({ key: 'slave', raw: 7, monoMs: 1e9, out: g.check('slave', 7, { monoMs: 1e9 }) });
  g.reset();
  out.push({ key: 'slave', raw: 8, monoMs: 1e9 + 1, reset: 'alle', out: g.check('slave', 8, { monoMs: 1e9 + 1 }) });
  return { id, steps: out };
});

process.stdout.write(JSON.stringify({ source: 'services/inverter/sungrow.js, sungrow-second.js, sungrow-soc-guard.js', refCommit, identify, info, strings, running, realSoc, resolve, telemetry, system, socs, views, secondTicks, socGuard }) + '\n');
