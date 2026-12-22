// Poll-Takte im MQTT-Zweig: echter Node-`createPoller` (polling.js @84694cce) mit echtem `createMqttTransport`
// (transport-mqtt.js, ohne Broker: Nachrichten über `_onMessage`, HTTP-Push über `ingest`) und Fake-Uhren (Wanduhr
// und performance.now laufen +2 s je Takt, einzelne Sprünge lassen Werte veralten). Je Takt: eingespielte Nachrichten,
// Zustand danach (Zähler, Werte, Frische- und Empfangsstempel, Fehler, Ableitungen, Netzspannung, Alarme, Backoff).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/mqtt-poll-cycles.mjs > testdata/vectors/mqtt_poll_cycles.json
// Takte mit fehlenden/veralteten Werten warten wie Node 2 s echt (readPoint) – der Lauf dauert gut eine Minute.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { performance } from 'node:perf_hooks';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'polling.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
let fakeNow = 1_765_000_000_000;
let fakeMono = 50_000;
Date.now = () => fakeNow;
performance.now = () => fakeMono;
delete process.env.DVHUB_READ_ONLY;
console.warn = () => {};
console.log = () => {};
const { createPoller } = await import(path.join(REF, 'polling.js'));
const { loadConfigFile } = await import(path.join(REF, 'config-model.js'));
const { createMqttTransport } = await import(path.join(REF, 'transport-mqtt.js'));

// profilePatch: Blöcke, die im Profil ergänzt werden (eigenes Profil wie beim Kunden; das Profil besitzt z. B. die
// DV-Registeradressen, config.json kann sie nicht setzen).
function effective(manufacturer, extra, profilePatch) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rs-vec-'));
  fs.mkdirSync(path.join(dir, 'hersteller'));
  const prof = JSON.parse(fs.readFileSync(path.join(REF, 'hersteller', `${manufacturer}.json`), 'utf8'));
  for (const [k, v] of Object.entries(profilePatch || {})) {
    prof[k] = { ...(prof[k] || {}) };
    for (const [k2, v2] of Object.entries(v)) prof[k][k2] = { ...(prof[k][k2] || {}), ...v2 };
  }
  fs.writeFileSync(path.join(dir, 'hersteller', `${manufacturer}.json`), JSON.stringify(prof));
  fs.writeFileSync(path.join(dir, 'config.json'), JSON.stringify({ manufacturer, ...extra }));
  const loaded = loadConfigFile(path.join(dir, 'config.json'));
  fs.rmSync(dir, { recursive: true, force: true });
  if (!loaded.valid) throw new Error(`config ungültig: ${loaded.parseError}`);
  return loaded.effectiveConfig;
}

// Deterministische Werte je (Takt, Schlüssel).
function val(cycle, key, lo, hi) {
  let h = (cycle * 2654435761 + [...key].reduce((a, c) => (a * 31 + c.charCodeAt(0)) >>> 0, 7)) >>> 0;
  h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995) >>> 0; h ^= h >>> 15;
  return Math.round((lo + (h % 100000) / 100000 * (hi - lo)) * 10) / 10;
}

const VENUS = {
  'system/0/Ac/Grid/L1/Power': [-4000, 4000], 'system/0/Ac/Grid/L2/Power': [-4000, 4000], 'system/0/Ac/Grid/L3/Power': [-4000, 4000],
  'system/0/Dc/Battery/Soc': [5, 100], 'system/0/Dc/Battery/Power': [-8000, 8000], 'system/0/Dc/Pv/Power': [0, 9000],
  'system/0/Ac/PvOnGrid/L1/Power': [0, 3000], 'system/0/Ac/PvOnGrid/L2/Power': [0, 3000], 'system/0/Ac/PvOnGrid/L3/Power': [0, 3000],
  'system/0/Ac/Consumption/L1/Power': [100, 3000], 'system/0/Ac/Consumption/L3/Power': [100, 3000],
  'settings/0/Settings/CGwacs/AcPowerSetPoint': [-100, 100], 'settings/0/Settings/CGwacs/BatteryLife/MinimumSocLimit': [5, 50],
  'settings/0/Settings/CGwacs/BatteryLife/SocLimit': [5, 80], 'settings/0/Settings/CGwacs/AcInputLimit': [10, 63],
  'settings/0/Settings/CGwacs/MaxDischargePower': [-1, 20000], 'settings/0/Settings/CGwacs/OvervoltageFeedIn': [0, 1],
  'settings/0/Settings/CGwacs/PreventFeedback': [0, 1],
  'grid/31/Ac/L1/Voltage': [225, 240], 'grid/31/Ac/L2/Voltage': [225, 240], 'grid/31/Ac/L3/Voltage': [225, 240], 'grid/31/Ac/Frequency': [49.9, 50.1],
};
const DVHUB = {
  'input/grid/l1_w': [-4000, 4000], 'input/grid/l2_w': [-4000, 4000], 'input/grid/l3_w': [-4000, 4000],
  'input/battery/soc_pct': [5, 100], 'input/battery/power_w': [-8000, 8000], 'input/pv/total_w': [0, 9000],
  'input/pv/ac_l1_w': [0, 3000], 'input/control/grid_setpoint_w': [-100, 100], 'input/control/min_soc_pct': [5, 50],
  'input/control/max_discharge_w': [0, 20000],
};

function venusOps(P, cycle, { skip = [], nulls = [], alarms = false, invalidGrid = false } = {}) {
  const ops = [];
  for (const [k, [lo, hi]] of Object.entries(VENUS)) {
    if (skip.some((s) => k.includes(s))) continue;
    let v = val(cycle, k, lo, hi);
    if (k.includes('OvervoltageFeedIn') || k.includes('PreventFeedback')) v = Math.round(v);
    const isNull = nulls.some((s) => k.includes(s)) || (invalidGrid && k.startsWith('grid/31/Ac/L'));
    ops.push({ op: 'msg', topic: `N/${P}/${k}`, payload: JSON.stringify({ value: isNull ? null : v }) });
  }
  if (alarms) {
    ops.push({ op: 'msg', topic: `N/${P}/vebus/276/Alarms/HighTemperature`, payload: JSON.stringify({ value: cycle % 7 === 3 ? 2 : 0 }) });
    ops.push({ op: 'msg', topic: `N/${P}/vebus/276/Alarms/L1/Overload`, payload: JSON.stringify({ value: cycle >= 6 && cycle < 9 ? 1 : 0 }) });
    ops.push({ op: 'msg', topic: `N/${P}/battery/512/Alarms/LowVoltage`, payload: JSON.stringify({ value: cycle % 5 === 0 ? null : 0 }) });
  }
  return ops;
}

function dvhubOps(prefix, cycle, { skip = [], push = [] } = {}) {
  const ops = [];
  for (const [k, [lo, hi]] of Object.entries(DVHUB)) {
    if (skip.some((s) => k.includes(s))) continue;
    ops.push({ op: 'msg', topic: `${prefix}/${k}`, payload: String(val(cycle, k, lo, hi)) });
  }
  for (const [input, lo, hi] of push) ops.push({ op: 'ingest', input, value: val(cycle, input, lo, hi) });
  return ops;
}

const scenarios = [
  {
    id: 'bridge-venus-standard', manufacturer: 'bridge-mqtt',
    cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1' } },
    cycles: 22,
    ops: (c) => {
      if (c === 3) return [{ op: 'msg', topic: 'N/dvhub/system/0/Dc/Battery/Soc', payload: '{"value":99}', retain: true }];
      if (c === 9) return venusOps('dvhub', c, { skip: ['Battery/Soc', 'Consumption', 'Grid/L2'] });
      if (c >= 12 && c <= 13) return [];
      if (c === 16) return venusOps('dvhub', c, { nulls: ['Dc/Pv/Power', 'Grid/L1/Power'] });
      if (c === 18) return [{ op: 'msg', topic: 'N/dvhub/system/0/Ac/Grid/L1/Power', payload: '-952' }, ...venusOps('dvhub', c, { skip: ['Grid/L1/Power'] })];
      return venusOps('dvhub', c);
    },
    jump: (c) => (c === 12 ? 95_000 : 0),
  },
  {
    id: 'victron-gx-mqtt', manufacturer: 'bridge-mqtt',
    cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1', mqtt: { portalId: 'c0619ab1' }, alarms: { enabled: true } } },
    // DV-Rücklesung über MQTT braucht eine Registeradresse (buildDvControlReadbackPollConfig); die kommt nur aus dem
    // Profil – die ausgelieferten MQTT-Profile haben keine, darum hier ein ergänztes.
    profilePatch: { dvControl: { feedExcessDcPv: { address: 2707 }, dontFeedExcessAcPv: { address: 2708 } } },
    cycles: 20,
    ops: (c) => {
      if (c === 10) return venusOps('c0619ab1', c, { alarms: true, invalidGrid: true });
      if (c === 14) return venusOps('c0619ab1', c, { alarms: false, skip: ['grid/31'] });
      return venusOps('c0619ab1', c, { alarms: c < 14 });
    },
    jump: (c) => (c === 15 ? 91_000 : 0),
  },
  {
    id: 'dvhub-schema-push', manufacturer: 'dvhub-mqtt',
    cfg: { gridPositiveMeans: 'grid_import', victron: { host: '127.0.0.1' } },
    cycles: 20,
    ops: (c) => {
      if (c < 5) return dvhubOps('dvhub', c);
      if (c < 10) return dvhubOps('dvhub', c, { skip: ['grid/l', 'pv/total'], push: [['grid_total', -3000, 3000], ['pv_total', 0, 6000], ['consumption_total', 100, 4000]] });
      if (c === 12) return [];
      return dvhubOps('dvhub', c, { skip: ['battery/soc'] });
    },
    jump: (c) => (c === 12 ? 92_000 : 0),
  },
  {
    id: 'dvhub-schema-praefix-eigener-broker', manufacturer: 'dvhub-mqtt',
    cfg: { gridPositiveMeans: 'feed_in', victron: { host: '127.0.0.1', mqtt: { topicPrefix: 'haus/pv', broker: 'mqtt://127.0.0.1:30599' } } },
    cycles: 8,
    ops: (c) => dvhubOps('haus/pv', c, { skip: c % 3 === 0 ? ['grid/l3'] : [] }),
    jump: () => 0,
  },
];

const pick = (o, ks) => Object.fromEntries(ks.filter((k) => o?.[k] !== undefined).map((k) => [k, o[k]]));
const out = [];
for (const sc of scenarios) {
  fakeNow = 1_765_000_000_000;
  fakeMono = 50_000;
  const cfg = effective(sc.manufacturer, sc.cfg, sc.profilePatch);
  const transport = createMqttTransport(cfg.victron, {});
  const state = {
    meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
    victron: { errors: {}, updatedAt: 0 },
    dvRegs: new Array(8).fill(0),
    energy: { day: '', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 },
    ctrl: {},
  };
  const poller = createPoller({
    state, getCfg: () => cfg, transport, pushLog: () => {},
    energyPath: path.join(os.tmpdir(), `dvhub-rs-vec-energy-${process.pid}.json`),
    onPollComplete: () => {}, epexNowNext: () => ({ current: { ct_kwh: 0 } }),
  });
  const cycles = [];
  for (let c = 0; c < sc.cycles; c += 1) {
    const jump = sc.jump(c);
    fakeNow += jump;
    fakeMono += jump;
    const ops = sc.ops(c);
    for (const o of ops) {
      if (o.op === 'msg') transport._onMessage(o.topic, Buffer.from(o.payload), { retain: !!o.retain });
      else transport.ingest(o.input, o.value);
    }
    await poller.requestPoll();
    for (let i = 0; i < 20; i += 1) await new Promise((r) => setImmediate(r));
    const v = state.victron;
    cycles.push({
      now: fakeNow, mono: fakeMono, jump, ops,
      meter: pick(state.meter, ['ok', 'raw', 'grid_l1_w', 'grid_l2_w', 'grid_l3_w', 'grid_total_w', 'error', 'consecutiveErrors', 'sourceAt', 'updatedAt']),
      dvRegs: state.dvRegs.slice(0, 5),
      victron: {
        values: pick(v, ['soc', 'batteryPowerW', 'pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'gridSetpointW', 'minSocPct', 'activeSocLimitPct', 'maxDischargeW', 'acInputLimitA', 'selfConsumptionW', 'feedExcessDcPv', 'dontFeedExcessAcPv']),
        fieldUpdatedAt: { ...(v.fieldUpdatedAt || {}) },
        fieldSourceAt: { ...(v.fieldSourceAt || {}) },
        errors: { ...(v.errors || {}) },
        derived: pick(v, ['pvAcW', 'pvTotalW', 'gridImportW', 'gridExportW', 'batteryChargeW', 'batteryDischargeW', 'selfConsumptionDerived', 'solarDirectUseW', 'solarToBatteryW', 'solarToGridW', 'gridDirectUseW', 'gridToBatteryW', 'batteryDirectUseW', 'batteryToGridW']),
        gridVoltage: v.gridVoltage ? { ...v.gridVoltage } : null,
        alarms: v.alarms ? JSON.parse(JSON.stringify(v.alarms)) : null,
        identityProbe: v.identityProbe ?? null,
        device: v.device ?? null,
      },
      nextDelayMs: state.meter.nextRetryAt != null ? state.meter.nextRetryAt - fakeNow : null,
    });
    fakeNow += 2000;
    fakeMono += 2000;
  }
  await transport.destroy();
  out.push({ id: sc.id, effectiveConfig: cfg, cycles });
}
process.stdout.write(`${JSON.stringify({ refCommit, source: 'polling.js createPoller + transport-mqtt.js createMqttTransport, Fake-Uhren +2 s/Takt', scenarios: out })}\n`);
process.exit(0);
