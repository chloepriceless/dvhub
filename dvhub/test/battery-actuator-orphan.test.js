// Besitz aus einem früheren Lauf, dessen Aktuator nach einem Neustart nicht mehr konfiguriert ist (Prüfung akku-sammel
// P3): gleicher Hersteller → DVhub stellt zurück; anderer Hersteller → keine fremden Register, eine Meldung.
// GoodWe ist der harte Fall: kein geräteeigener Rückfall.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { createLegacyGate } from '../services/gate/legacy.js';
import { createBatteryActuatorHost } from '../services/inverter/battery-actuator-host.js';
import '../services/inverter/actuators/index.js';
import { loadProfile } from './helpers/read-only-profile-rig.js';
import { imageTransport, identifiedDevice } from './helpers/curtailment-profile-rig.js';

function cfgOf(id, { battery = true } = {}) {
  const cfg = structuredClone(loadProfile(id).effectiveConfig);
  cfg.manufacturer = id;
  cfg.optimizer = { ...(cfg.optimizer || {}), maxChargeW: 5000, maxDischargeW: 5000, allowGridDischarge: true };
  if (!battery) cfg.controlWrite.gridSetpointW.enabled = false;
  return cfg;
}

function host(cfg, t, dir, logs = []) {
  const now = Date.now();
  const state = {
    victron: {
      soc: 60, batteryPowerW: 0, pvPowerW: 0, selfConsumptionW: 3000,
      fieldUpdatedAt: { batteryPowerW: now, pvPowerW: now, selfConsumptionW: now, soc: now },
      device: identifiedDevice(cfg),
    },
    meter: { ok: true, grid_total_w: 1500, updatedAt: now },
    ctrl: {},
  };
  const gate = createLegacyGate({ isHalted: () => false });
  return createBatteryActuatorHost({
    state, getCfg: () => cfg, transport: t, gate, pushLog: (event, data) => logs.push({ event, data }),
    statePathFor: (n) => path.join(dir, `battery_actuator_${n}.json`), monoNow: () => 1e6,
  });
}

async function ownedGoodwe() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-orphan-'));
  const t = imageTransport({ 47511: 0x0001, 47512: 0 }); // Kunde: Auto
  const h = host(cfgOf('goodwe-et'), t, dir);
  const r = await h.applySetpoint('goodwe-et', 'gridSetpointW', -2000, 'eos_optimization', {});
  assert.equal(r.ok, true, r.error);
  assert.equal(t.regs.get(47511), 0x0c, 'DVhub entlädt');
  t.writes.length = 0;
  return { dir, t };
}

test('Neustart, Akku-Steuerung im selben GoodWe-Profil abgeschaltet → DVhub stellt Auto zurück', async () => {
  const { dir, t } = await ownedGoodwe();
  const h2 = host(cfgOf('goodwe-et', { battery: false }), t, dir);
  await h2.tick();
  assert.equal(t.regs.get(47511), 0x0001, 'Kundenwert Auto zurück');
  const st = JSON.parse(fs.readFileSync(path.join(dir, 'battery_actuator_goodwe-et.json'), 'utf8'));
  assert.notEqual(st.owned, true);
});

test('Neustart mit anderem Hersteller an derselben Adresse → keine GoodWe-Register, eine Meldung', async () => {
  const { dir, t } = await ownedGoodwe();
  const logs = [];
  const h2 = host(cfgOf('sofar', { battery: false }), t, dir, logs);
  await h2.tick();
  await h2.tick();
  assert.deepEqual(t.writes, []);
  assert.equal(logs.filter((l) => l.event === 'battery_actuator_orphan').length, 1);
});
