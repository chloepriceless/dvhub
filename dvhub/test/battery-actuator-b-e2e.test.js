// Akku-Steuerung Huawei / SolarEdge / Kostal durch den ganzen Weg: echter Evaluator (createScheduleEvaluator mit dem
// Rahmen battery-actuator-host.js), echtes Schreibtor, echter Not-Halt (setEmergencyStop), echter Modbus-Transport an
// einem Modbus-TCP-Gerät auf 127.0.0.1, echtes mitgeliefertes Profil.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createScheduleEvaluator } from '../schedule-eval.js';
import { createLegacyGate } from '../services/gate/legacy.js';
import { setEmergencyStop } from '../services/control-commands.js';
import { createModbusTransport } from '../transport-modbus.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { registerIdentifyKey } from '../services/inverter/register-identify.js';
import { startModbusDevice } from './helpers/battery-actuator-b-rig.js';
import { loadProfile, TEST_HOST } from './helpers/read-only-profile-rig.js';

function ascii(text, n) {
  const b = Buffer.alloc(n * 2); b.write(text, 'latin1');
  return Array.from({ length: n }, (_, i) => b.readUInt16BE(i * 2));
}

// Je Hersteller: Kennung + Vorbedingungen im Registerbild, das Befehlsregister und sein Wert für „laden“ und „frei“.
const VENDORS = {
  'huawei-sun2000': {
    image(dev) {
      ascii('SUN2000-10KTL-M1', 15).forEach((w, i) => dev.set(30000 + i, w));
      dev.set32(47075, 5000).set32(47077, 5000).set(47100, 0).set(47246, 0);
    },
    charging: (dev) => dev.get(47100) === 1 && dev.u32(47247) > 0,
    released: (dev) => dev.get(47100) === 0,
  },
  'solaredge-storedge': {
    image(dev) {
      ascii('SolarEdge', 16).forEach((w, i) => dev.set(40004 + i, w));
      dev.setFloat(0xe144, 5000, 'le').setFloat(0xe146, 5000, 'le').set32(0xf142, 1, 'le').set32(0xf104, 4, 'le')
        .set(0xe000, 0).set(0xe004, 1).set(0xe005, 1).set(0xe00a, 0);
    },
    charging: (dev) => dev.get(0xe004) === 4 && dev.get(0xe00d) === 3 && dev.float(0xe00e, 'le') > 0,
    released: (dev) => dev.get(0xe004) === 1 && dev.get(0xe00a) === 0 && dev.get(0xe00d) === 7,
  },
  'kostal-plenticore': {
    image(dev) {
      ascii('KOSTAL', 16).forEach((w, i) => dev.set(535 + i, w));
      dev.set(0x05, 0).set(0x438, 2).setFloat(1076, 5000, 'le').setFloat(1078, 5000, 'le');
    },
    charging: (dev) => dev.float(1034, 'le') < 0,
    released: (dev) => dev.float(1034, 'le') === 0,
  },
};

function pointAtDevice(obj, port) {
  if (!obj || typeof obj !== 'object') return;
  if (obj.host === TEST_HOST) { obj.host = '127.0.0.1'; obj.port = port; }
  for (const v of Object.values(obj)) if (v && typeof v === 'object') pointAtDevice(v, port);
}

async function e2e(id) {
  const dev = await startModbusDevice();
  VENDORS[id].image(dev);
  const cfg = loadProfile(id, {
    config: { updateChannel: 'dev', optimizer: { allowGridCharge: true, mispel: { mode: 'pauschal' }, maxChargeW: 5000, maxDischargeW: 5000 } },
  }).effectiveConfig;
  pointAtDevice(cfg, dev.port);
  assert.equal(cfg.victron.host, '127.0.0.1');
  const transport = createModbusTransport();
  const now = Date.now();
  // Messwerte wie vom Poller frisch gestempelt: Netz 0 W, Akku 0 W, PV 0 W, Last 0 W, SoC 50 %; Gerät erkannt.
  const state = {
    victron: {
      soc: 50, batteryPowerW: 0, pvPowerW: 0, selfConsumptionW: 0,
      fieldUpdatedAt: { batteryPowerW: now, pvPowerW: now, selfConsumptionW: now, soc: now },
      device: { vendor: id, kind: 'register', supported: true, endpointKey: endpointKeyOf(cfg.victron), identifyKey: registerIdentifyKey(cfg) },
    },
    meter: { ok: true, grid_total_w: 0, updatedAt: now },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  const events = [];
  const logs = [];
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (e) => events.push(e) });
  const ev = createScheduleEvaluator({
    state, getCfg: () => cfg, transport, pushLog: (event, data, level) => logs.push({ event, data, level }), gate,
    telemetrySafeWrite: () => {}, persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null,
  });
  const ctx = { state, pushLog: () => {}, getCfg: () => cfg, batteryActuators: ev.batteryActuators, sungrowEms: ev.sungrowEms, applyControlTarget: ev.applyControlTarget, gate };
  return { dev, cfg, state, ev, ctx, events, logs, close: async () => { await transport.destroy?.(); await dev.close(); } };
}

for (const id of Object.keys(VENDORS)) {
  test(`${id}: Netz-Sollwert über den Rahmen → Akku lädt am Gerät; Not-Halt nimmt genau einmal zurück, danach kein Write`, async () => {
    const r = await e2e(id);
    try {
      const res = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization');
      assert.equal(res.ok, true, `${JSON.stringify(res)} ${JSON.stringify(r.logs.slice(-3))}`);
      assert.ok(VENDORS[id].charging(r.dev), `lädt: ${JSON.stringify(r.dev.writes)}`);
      assert.ok(r.events.filter((e) => e.outcome === 'ok').every((e) => e.target.device === `battery-${id}`));

      r.dev.writes.length = 0;
      const out = await setEmergencyStop(r.ctx, { on: true });
      assert.equal(out.ok, true, JSON.stringify(out));
      assert.ok(r.dev.writes.length > 0, 'eine Rücknahme');
      assert.ok(VENDORS[id].released(r.dev), `zurück: ${JSON.stringify(r.dev.writes)}`);
      const halts = r.events.filter((e) => e.outcome === 'ok').slice(-r.dev.writes.length);
      assert.ok(halts.every((e) => e.action === 'haltNeutralize'), JSON.stringify(halts.map((e) => e.action)));

      r.dev.writes.length = 0;
      await setEmergencyStop(r.ctx, { on: true });
      await r.ev.batteryActuators.tick();
      const again = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization');
      assert.equal(again.ok, false);
      await r.ev.batteryActuators.tick();
      assert.deepEqual(r.dev.writes, [], 'im Not-Halt nichts mehr');
    } finally { await r.close(); }
  });
}
