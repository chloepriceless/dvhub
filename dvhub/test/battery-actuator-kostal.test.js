// Akku-Steuerung KOSTAL PLENTICORE (services/inverter/actuators/kostal-plenticore.js) — echtes Modbus-TCP-Gerät auf
// 127.0.0.1, echter Transport, echtes Schreibtor, echtes mitgeliefertes Profil.
// Quelle: KOSTAL „Interface description MODBUS (TCP) & SunSpec“ Rev. 2.10 (12.11.2026), §3.4 S. 25–26.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createActuatorRig } from './helpers/battery-actuator-b-rig.js';
import '../services/inverter/actuators/index.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { kostalManagementMode } from '../services/inverter/actuators/kostal-plenticore.js';

const ID = 'kostal-plenticore';
const SETPOINT = 1034; // 0x40A

// Registerbild: Byte-Reihenfolge CDAB (0x05 = 0), externes Batteriemanagement über Modbus (0x438 = 2), Netz-Bezug
// 1000 W, Akku 0 W, PV 0 W, SoC 50 %, Grenzen 5000 W.
async function rig({ byteOrder = 0, mgmt = 2, gridW = 1000, setpoint = 0 } = {}) {
  const regs = {};
  const b = Buffer.alloc(32); b.write('KOSTAL', 'latin1');
  for (let i = 0; i < 16; i += 1) regs[535 + i] = b.readUInt16BE(i * 2);
  const r = await createActuatorRig({ profileId: ID, factory: getBatteryActuatorFactory(ID), regs });
  r.dev.set(0x05, byteOrder).set(0x438, mgmt).set(514, 50).set(582, 0)
    .setFloat(252, gridW, 'le').setFloat(1066, 0, 'le').setFloat(1076, 5000, 'le').setFloat(1078, 5000, 'le')
    .setFloat(SETPOINT, setpoint, 'le');
  return r;
}
const setpointWrites = (r) => r.dev.writtenAt(SETPOINT).map((w) => {
  const buf = Buffer.alloc(4); buf.writeUInt16BE(w.words[1], 0); buf.writeUInt16BE(w.words[0], 2);
  return buf.readFloatBE(0);
});

test('Kostal: Sollwert 0 bei 1000 W Bezug → Akku entlädt 700 W → 0x40A = +700 (Float CDAB, FC 16), zurückgelesen', async () => {
  const r = await rig();
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(r.dev.writes.map((w) => [w.fc, w.address]), [[16, SETPOINT]]);
    assert.deepEqual(setpointWrites(r), [700], 'positiv = entladen (Note 2)');
    assert.ok(r.dev.reads.some((x) => x.address === SETPOINT && x.quantity === 2), 'zurückgelesen');
    assert.deepEqual(r.ops.map((o) => o.action), ['command']);
  } finally { await r.close(); }
});

test('Kostal: Netzladen 3000 W bei 0 W Netz → 0x40A = −2100 (negativ = laden)', async () => {
  const r = await rig({ gridW: 0 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(setpointWrites(r), [-2100]);
  } finally { await r.close(); }
});

test('Kostal: alle 5 s neu geschrieben (Rückfallzeit des Webservers), sonst kehrt das Gerät zur internen Steuerung zurück', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    r.advance(4000);
    await r.act.tick();
    assert.equal(r.dev.writtenAt(SETPOINT).length, 1, 'vor 5 s nicht');
    r.advance(1000);
    await r.act.tick();
    assert.equal(r.dev.writtenAt(SETPOINT).length, 2);
  } finally { await r.close(); }
});

test('Kostal: Batteriemanagement nicht „extern über Modbus“ oder Byte-Reihenfolge ABCD → gesperrt, kein Write', async () => {
  for (const [opts, re] of [[{ mgmt: 0 }, /kostal_battery_management_not_modbus/], [{ byteOrder: 1 }, /kostal_byte_order_not_cdab/]]) {
    const r = await rig(opts);
    try {
      const res = await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
      assert.equal(res.blocked, true);
      assert.match(res.error, re);
      await r.act.release('test');
      assert.deepEqual(r.dev.writes, []);
    } finally { await r.close(); }
  }
  assert.equal(kostalManagementMode(0x0200), 2, 'U8 im oberen Byte');
  assert.equal(kostalManagementMode(0x0002), 2);
  assert.equal(kostalManagementMode(0x0102), null);
});

test('Kostal: Netzzähler nicht lesbar → einmal 0 W (Freigabe), danach still; mit Messwert übernimmt DVhub wieder', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    r.dev.hooks.onRead = ({ address }) => (address === 252 ? 'fail' : null);
    r.advance(5000);
    const res = await r.act.tick();
    assert.equal(res.readError, true);
    assert.deepEqual(setpointWrites(r), [700, 0]);
    assert.equal(r.act.status().owns, false);
    r.advance(5000);
    await r.act.tick();
    assert.equal(r.dev.writtenAt(SETPOINT).length, 2, 'ohne Messwert kein weiterer Write');
    r.dev.hooks.onRead = null;
    r.advance(5000);
    await r.act.tick();
    assert.deepEqual(setpointWrites(r), [700, 0, 700]);
  } finally { await r.close(); }
});

test('Kostal: Gerät lehnt ab (Ausnahme, z. B. Note 9) → Fehler gemeldet, kein Absturz', async () => {
  const r = await rig();
  try {
    r.dev.hooks.onWrite = () => 'fail';
    const res = await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.ok(r.logs.some((l) => l.event === 'battery_kostal_plenticore_write_error' && l.data.address === SETPOINT));
  } finally { await r.close(); }
});

test('Kostal: Not-Halt — genau einmal 0 W (haltNeutralize), danach weder Takt noch Sollwert schreiben', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.ops.length = 0;
    const res = await r.halt();
    assert.equal(res.ok, true);
    assert.deepEqual(setpointWrites(r).at(-1), 0);
    assert.deepEqual(r.ops.map((o) => o.action), ['haltNeutralize']);
    const n = r.dev.writes.length;
    for (let i = 0; i < 3; i += 1) {
      r.advance(5000);
      await r.act.tick();
      await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    }
    assert.equal(r.dev.writes.length, n);
  } finally { await r.close(); }
});

test('Kostal: ohne frischen Sollwert (120 s) einmal 0 W und Besitz endet', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    for (let i = 0; i < 24; i += 1) { r.advance(5000); await r.act.tick(); }
    const before = r.dev.writes.length;
    r.advance(5000);
    await r.act.tick();
    assert.equal(r.act.status().owns, false);
    assert.deepEqual(setpointWrites(r).at(-1), 0);
    assert.equal(r.ops.at(-1).action, 'autoRestore');
    assert.equal(r.dev.writes.length, before + 1);
    r.advance(5000);
    await r.act.tick();
    assert.equal(r.dev.writes.length, before + 1);
  } finally { await r.close(); }
});

test('Kostal: externe Batteriesteuerung im Webserver abgeschaltet → Freigabe schreibt nichts', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    r.dev.set(0x438, 0);
    r.dev.writes.length = 0;
    const res = await r.act.release('test');
    assert.equal(res.ok, true);
    assert.deepEqual(r.dev.writes, []);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

// Regel 4 (Prüfung akku-sammel P3): 0x438 = 2 heißt nur „extern erlaubt“ — schreibt schon ein anderes EMS in 0x40A,
// übernimmt DVhub nicht.
test('Kostal: 0x40A trägt schon −1500 W (anderes EMS) → kein Eintritt, kein Write', async () => {
  const r = await rig({ setpoint: -1500 });
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 0, 'eos_optimization');
    assert.equal(res.ok, false, JSON.stringify(res));
    assert.match(String(res.error), /kostal_foreign_control/);
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});
