// Poll-Takte mit Anfrage-Taktung E7: echter Node-Poller (`createPoller().start()`, polling.js der gepinnten Referenz)
// über den echten Transport (`createModbusTransport({ pacingFor: modbusPacingFromConfig(getCfg) })`) mit Fake-Socket und
// virtueller Uhr (sim.mjs). Effektive Config je Profil über das echte `loadConfigFile`. Je Takt: Start, Ende, nächste
// Verzögerung (minPollIntervalMs, Backoff), Zählerzustand, dvRegs, Werte, Stempel, Fehler, unknownFields, abgeleitete
// Größen; dazu alle Verbindungsaufbauten und Rahmen auf dem Draht mit Zeit und Antwort (Rust spielt sie ab).
//   DVHUB_NODE_REF=<worktree>/dvhub TMPDIR=… node tools/node-vectors/point-read/pacing-poll.mjs > testdata/vectors/point-read/pacing_poll.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { install, reset, advanceUntil, rel, device, T0 } from './sim.mjs';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'polling.js'))) throw new Error('DVHUB_NODE_REF (Ordner dvhub/ der gepinnten Ref) fehlt');
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
install();
// Takt-Planung des Pollers mitschreiben (pollMeterWithBackoff plant sich selbst per setTimeout).
const vSetTimeout = globalThis.setTimeout;
let schedule = [];
globalThis.setTimeout = (fn, ms, ...a) => {
  if (fn?.name === 'pollMeterWithBackoff') schedule.push({ at: rel(), delay: ms });
  return vSetTimeout(fn, ms, ...a);
};
const { createPoller } = await import(path.join(REF, 'polling.js'));
const { loadConfigFile } = await import(path.join(REF, 'config-model.js'));
const { createModbusTransport, modbusPacingFromConfig } = await import(path.join(REF, 'transport-modbus.js'));

function effective(manufacturer, extra) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rs-p3d-'));
  fs.mkdirSync(path.join(dir, 'hersteller'));
  fs.copyFileSync(path.join(REF, 'hersteller', `${manufacturer}.json`), path.join(dir, 'hersteller', `${manufacturer}.json`));
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ manufacturer, ...extra }));
  const loaded = loadConfigFile(path.join(dir, 'config.json'));
  fs.rmSync(dir, { recursive: true, force: true });
  if (!loaded.valid) throw new Error(`config ungültig: ${loaded.parseError}`);
  return loaded.effectiveConfig;
}

// Register mit Bedeutung (Richtung, Skalenfaktor) gültig belegen (wie poll-cycles.mjs).
function specialRegs(cfg) {
  const dirs = new Map();
  const sfs = new Set();
  const walk = (c) => {
    if (!c || typeof c !== 'object') return;
    if (c.direction?.address != null) dirs.set(c.direction.address, Object.keys(c.direction.values || {}).map(Number));
    if (c.sfAddress != null) sfs.add(c.sfAddress);
    for (const t of Array.isArray(c.combine) ? c.combine : []) walk(t);
    for (const t of Array.isArray(c.phases) ? c.phases : []) walk(t);
  };
  for (const p of Object.values(cfg.points || {})) walk(p);
  walk(cfg.meter);
  return { dirs, sfs };
}

function word(seed, n, unit, a, special) {
  let h = (seed * 7 + n * 2654435761 + unit * 40503 + a * 97) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h = (h ^ (h >>> 15)) >>> 0;
  if (special.dirs.has(a)) {
    const vals = special.dirs.get(a);
    return h % 17 === 0 ? 7 : vals[h % vals.length];
  }
  if (special.sfs.has(a)) return [0xfffe, 0xffff, 0, 1][h % 4];
  const r = h % 100;
  if (r < 4) return 0xffff;
  if (r < 7) return 0;
  if (r < 9) return 0x7fff;
  if (r < 11) return 0x8000;
  if (r < 60) return h % 3000;
  return h & 0xffff;
}

const PACED = ['alphaess-smile', 'huawei-sun2000', 'sma-speedwire', 'solis'];
const SCENARIOS = [];
for (const m of [...PACED, 'foxess-h1']) {
  SCENARIOS.push({ id: `${m}-takt`, manufacturer: m, cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } }, seed: 1, fail: false, cycles: 10 });
  SCENARIOS.push({ id: `${m}-fehler`, manufacturer: m, cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, seed: 2, fail: true, cycles: 12 });
}
SCENARIOS.push({ id: 'sma-speedwire-meterpoll-15000', manufacturer: 'sma-speedwire', cfg: { meterPollMs: 15000, victron: { host: '127.0.0.1' } }, seed: 3, fail: false, cycles: 4 });
SCENARIOS.push({ id: 'sma-speedwire-meterpoll-500', manufacturer: 'sma-speedwire', cfg: { meterPollMs: 500, victron: { host: '127.0.0.1' } }, seed: 4, fail: false, cycles: 3 });
// Leerlauf > 30 s zwischen den Takten: Verbindung baut jedes Mal neu auf, die Pause nach dem Aufbau gilt jedes Mal.
SCENARIOS.push({ id: 'huawei-sun2000-leerlauf', manufacturer: 'huawei-sun2000', cfg: { meterPollMs: 40000, victron: { host: '127.0.0.1' } }, seed: 5, fail: false, cycles: 4 });
// Gerät antwortet gar nicht: Zeitüberschreitungen, Backoff bis zur Obergrenze, Abstand über jeden Neuaufbau.
SCENARIOS.push({ id: 'solis-stumm', manufacturer: 'solis', cfg: { victron: { host: '127.0.0.1' } }, seed: 6, fail: 'all', cycles: 9 });
// Registerdeckel 8 statt 50: der Wert+Richtung-Block des Akkus (33135–33150, 16 Register) ist atomar zu groß → Richtung
// vorher/Wert/nachher, eingereiht erst nach den ersten Anfragen der übrigen Punkte (abgelehntes Promise, Codex 45f686e).
SCENARIOS.push({ id: 'solis-deckel-8', manufacturer: 'solis', cfg: { victron: { host: '127.0.0.1' } }, seed: 7, fail: false, cycles: 10, cap: 8 });

const NAMES = ['soc', 'batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W', 'gridSetpointW', 'minSocPct',
  'activeSocLimitPct', 'maxDischargeW', 'acInputLimitA', 'selfConsumptionW', 'deviceMaxChargeW', 'deviceMaxDischargeW', 'deviceMaxChargeA',
  'deviceMaxDischargeA', 'feedExcessDcPv', 'dontFeedExcessAcPv'];
const out = [];
for (const sc of SCENARIOS) {
  reset();
  schedule = [];
  const cfg = effective(sc.manufacturer, sc.cfg);
  if (sc.cap) cfg.victron.requestPacing = { ...cfg.victron.requestPacing, maxRegistersPerRequest: sc.cap };
  const special = specialRegs(cfg);
  device.script = {
    connect: () => ({ latency: 3 }),
    respond: (req, n) => {
      if (sc.fail === 'all') return { none: true };
      if (sc.fail && n % 13 === 5) return { none: true };
      if (sc.fail && n % 17 === 9) return { exception: 2, latency: 7 };
      return { words: Array.from({ length: req.quantity }, (_, i) => word(sc.seed, n, req.unitId, req.address + i, special)), latency: 7 };
    },
  };
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0 },
    dvRegs: new Array(8).fill(0),
    energy: { day: '', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
    ctrl: {},
  };
  const transport = createModbusTransport({ pacingFor: modbusPacingFromConfig(() => cfg) });
  const snaps = [];
  const pick = (o, ks) => Object.fromEntries(ks.filter((k) => o[k] !== undefined).map((k) => [k, o[k]]));
  const num = (x) => (typeof x === 'number' && Number.isNaN(x) ? 'NaN' : x);
  const poller = createPoller({
    state, getCfg: () => cfg, transport, pushLog: () => {},
    energyPath: path.join(os.tmpdir(), `dvhub-rs-p3d-energy-${process.pid}.json`),
    epexNowNext: () => ({ current: { ct_kwh: 0 } }),
    onPollComplete: () => {
      const v = state.victron;
      snaps.push({
        at: rel(),
        meter: pick(state.meter, ['ok', 'raw', 'grid_l1_w', 'grid_l2_w', 'grid_l3_w', 'grid_total_w', 'error', 'consecutiveErrors', 'source']),
        dvRegs: state.dvRegs.slice(0, 5),
        victron: {
          values: Object.fromEntries(NAMES.filter((k) => v[k] !== undefined).map((k) => [k, num(v[k])])),
          fieldUpdatedAt: { ...(v.fieldUpdatedAt || {}) },
          errors: { ...(v.errors || {}) },
          unknownFields: v.unknownFields ?? [],
          derived: pick(v, ['pvAcW', 'pvTotalW', 'gridImportW', 'gridExportW', 'batteryChargeW', 'batteryDischargeW', 'selfConsumptionDerived',
            'solarDirectUseW', 'solarToBatteryW', 'solarToGridW', 'gridDirectUseW', 'gridToBatteryW', 'batteryDirectUseW', 'batteryToGridW']),
        },
      });
    },
  });
  poller.start();
  await advanceUntil(() => schedule.length >= sc.cycles, 24 * 3_600_000);
  poller.stop();
  await transport.destroy();
  const starts = [0, ...schedule.map((s) => s.at + Math.trunc(s.delay))];
  const cycles = snaps.slice(0, sc.cycles).map((s, i) => ({
    start: starts[i],
    end: schedule[i].at,
    nextDelayMs: schedule[i].delay,
    ...s,
  }));
  const until = schedule[sc.cycles - 1].at;
  out.push({
    id: sc.id, manufacturer: sc.manufacturer, effectiveConfig: cfg, t0: T0, cycles,
    connects: device.connects.filter((c) => c.at <= until), wire: device.log.filter((w) => w.at <= until),
  });
}
reset();
process.stdout.write(JSON.stringify({ source: 'polling.js createPoller().start() + transport-modbus.js (Taktung aus der Config), Fake-Socket, virtuelle Uhr (sim.mjs)', refCommit, scenarios: out }) + '\n');
