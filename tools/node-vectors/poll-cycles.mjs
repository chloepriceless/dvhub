// Differenzial-Vektoren für den Poll-Durchlauf: echter Node-`createPoller` (polling.js,
// release/1.0.10) mit Fake-Transport und Fake-Uhr. Je Szenario: effektive Config (über das echte
// loadConfigFile mit Herstellerprofil), je Takt die angefragten Register, die gelieferten
// Wörter/Fehler und der Zustand danach (state.meter, state.victron, nächste Verzögerung).
//   node tools/node-vectors/poll-cycles.mjs > testdata/vectors/poll_cycles.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const REF = process.env.DVHUB_NODE_REF || path.join(process.env.HOME, 'Projects/DVhub-release-110/dvhub');
let fakeNow = 1_762_780_000_000;
const realNow = Date.now;
Date.now = () => fakeNow;
// A24/A26 (84694cce): monotone Uhr (performance.now) läuft mit der Fake-Uhr.
let fakeMono = 50_000;
const realPerfNow = performance.now.bind(performance);
performance.now = () => fakeMono;
const { createPoller } = await import(path.join(REF, 'polling.js'));
const { loadConfigFile } = await import(path.join(REF, 'config-model.js'));

function effective(manufacturer, extra) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rs-vec-'));
  fs.mkdirSync(path.join(dir, 'hersteller'));
  fs.copyFileSync(path.join(REF, 'hersteller', `${manufacturer}.json`), path.join(dir, 'hersteller', `${manufacturer}.json`));
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ manufacturer, ...extra }));
  const loaded = loadConfigFile(path.join(dir, 'config.json'));
  fs.rmSync(dir, { recursive: true, force: true });
  if (!loaded.valid) throw new Error(`config ungültig: ${loaded.parseError}`);
  return loaded.effectiveConfig;
}

// Deterministische Wörter je (Takt, Unit, Adresse, Index).
function word(cycle, unit, addr, i) {
  let h = (cycle * 2654435761 + unit * 40503 + addr * 97 + i * 7919) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h ^= h >>> 15;
  const r = h % 100;
  if (r < 4) return 0xffff;
  if (r < 7) return 0;
  if (addr === 843) return 20 + (h % 80);          // SoC
  if (addr === 2714) return h % 2 ? 0xffff : 40;    // AcInputLimit (-1 = aus)
  if (addr >= 2616 && addr <= 2620) return 2300 + (h % 100);
  if (addr === 2644) return 4990 + (h % 20);
  return h & 0xffff;
}

const scenarios = [
  { id: 'prod-aehnlich', manufacturer: 'victron', cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1', acPvSource: 'output', alarms: { enabled: false } } }, failEvery: 0 },
  { id: 'bezug-positiv-acpv2-dc', manufacturer: 'victron', cfg: { gridPositiveMeans: 'grid_import', pvCoupling: 'dc', victron: { host: '127.0.0.1', acPvSource: 'output', acPvSource2: 'grid' } }, failEvery: 0 },
  { id: 'fehler-und-backoff', manufacturer: 'victron', cfg: { victron: { host: '127.0.0.1' } }, failEvery: 3 },
  { id: 'deye', manufacturer: 'deye-lv', cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, failEvery: 0 },
  { id: 'fronius-float', manufacturer: 'fronius', cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } }, failEvery: 0 },
];

const out = [];
for (const sc of scenarios) {
  fakeNow = 1_762_780_000_000;
  fakeMono = 50_000;
  const cfg = effective(sc.manufacturer, sc.cfg);
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0 },
    dvRegs: new Array(8).fill(0),
    energy: { day: '', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
    ctrl: {},
  };
  let cycle = 0;
  let reqs = [];
  const transport = {
    type: 'modbus',
    mbRequest: async (r) => {
      const rec = { unitId: r.unitId, fc: r.fc, address: r.address, quantity: r.quantity };
      // Fehlerbild: in jedem failEvery-ten Takt scheitern Zähler und SoC.
      let error = null;
      if (sc.failEvery && cycle % sc.failEvery === 0 && (r.address === cfg.meter?.address || r.address === 843)) error = 'modbus timeout';
      if (sc.id === 'fehler-und-backoff' && cycle >= 8 && cycle <= 13 && r.address === cfg.meter?.address) error = 'modbus timeout';
      const words = error ? null : Array.from({ length: r.quantity }, (_, i) => word(cycle, r.unitId, r.address, i));
      reqs.push({ ...rec, words, error });
      if (error) throw new Error(error);
      return words;
    },
  };
  const poller = createPoller({
    state, getCfg: () => cfg, transport, pushLog: () => {},
    energyPath: path.join(os.tmpdir(), `dvhub-rs-vec-energy-${process.pid}.json`),
    onPollComplete: () => {}, epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  const cycles = [];
  for (cycle = 0; cycle < 40; cycle += 1) {
    reqs = [];
    await poller.requestPoll();
    // Hintergrund-Lesung (Netzspannung) abschließen lassen.
    for (let i = 0; i < 20; i += 1) await new Promise((r) => setImmediate(r));
    const v = state.victron;
    const pick = (o, ks) => Object.fromEntries(ks.filter((k) => o[k] !== undefined).map((k) => [k, o[k]]));
    cycles.push({
      now: fakeNow,
      requests: reqs,
      meter: pick(state.meter, ['ok', 'grid_l1_w', 'grid_l2_w', 'grid_l3_w', 'grid_total_w', 'error', 'consecutiveErrors']),
      dvRegs: state.dvRegs.slice(0, 5),
      victron: {
        values: pick(v, ['soc', 'batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W', 'gridSetpointW', 'minSocPct', 'activeSocLimitPct', 'maxDischargeW', 'acInputLimitA', 'selfConsumptionW', 'feedExcessDcPv', 'dontFeedExcessAcPv']),
        fieldUpdatedAt: { ...(v.fieldUpdatedAt || {}) },
        errors: { ...(v.errors || {}) },
        derived: pick(v, ['pvAcW', 'pvTotalW', 'gridImportW', 'gridExportW', 'batteryChargeW', 'batteryDischargeW', 'solarDirectUseW', 'solarToBatteryW', 'solarToGridW', 'gridDirectUseW', 'gridToBatteryW', 'batteryDirectUseW', 'batteryToGridW']),
        gridVoltage: v.gridVoltage ? pick(v.gridVoltage, ['l1', 'l2', 'l3', 'frequencyHz', 'updatedAt', 'error']) : null,
      },
      nextDelayMs: state.meter.nextRetryAt != null ? state.meter.nextRetryAt - fakeNow : null,
    });
    fakeNow += 2000;
    fakeMono += 2000;
  }
  out.push({ id: sc.id, effectiveConfig: cfg, cycles });
}
Date.now = realNow;
performance.now = realPerfNow;
process.stdout.write(JSON.stringify({ source: 'polling.js createPoller (release/1.0.10), Fake-Transport, Fake-Uhr +2 s/Takt', scenarios: out }) + '\n');
