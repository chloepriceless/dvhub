// Deye LP1 (1-phasig): keine offizielle Registerkarte für die Akku-Steuerung → der Aktuator sagt ab und schreibt nie.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createDeyeLp1Actuator, DEYE_LP1_NO_SOURCE } from '../services/inverter/actuators/deye-lp1.js';
import { getBatteryActuatorFactory, listBatteryActuators } from '../services/inverter/battery-actuators.js';
import '../services/inverter/actuators/index.js';
import { startModbusDevice, imageOf, buildActuatorRig, runTicks } from './helpers/battery-actuator-rig.js';

test('Verzeichnis: alle vier Aktuatoren dieses Zweigs sind über actuators/index.js angemeldet', () => {
  for (const n of ['deye-hp3', 'deye-lp1', 'growatt-sph', 'solax-g4']) assert.ok(listBatteryActuators().includes(n), n);
  assert.equal(getBatteryActuatorFactory('deye-lp1'), createDeyeLp1Actuator);
});

test('deye-lp1: jeder Sollwert wird abgelehnt (keine offizielle Quelle), kein Write, ein Protokolleintrag', async () => {
  const dev = await startModbusDevice(imageOf({ holding: { 0: 0x0300, 142: 0, 1100: 0 } }));
  const rig = buildActuatorRig({ profile: 'deye-lp1', name: 'deye-lp1', dev });
  await rig.poll();
  try {
    for (const [t, v] of [['gridSetpointW', -2000], ['minSocPct', 30], ['maxDischargeW', 0], ['chargeCurrentA', 10]]) {
      const r = await rig.actuator.applySetpoint(t, v, 'eos');
      assert.deepEqual(r, { ok: false, deferred: true, refused: true, error: DEYE_LP1_NO_SOURCE });
    }
    assert.equal(rig.logs.filter((l) => l.event === 'battery_actuator_entry_blocked').length, 1, 'einmal je Instanz');
    await runTicks(rig, 3, { stepMs: 10000, setpointW: -2000 });
    assert.equal((await rig.actuator.release('manual')).ok, true);
    assert.deepEqual(dev.writes, []);
    assert.ok(!dev.frames.some((f) => [1100, 1104, 1109].includes(f.address)), 'nicht einmal den Remote-Block gelesen');
  } finally { await rig.transport.destroy(); await dev.close(); }
});
