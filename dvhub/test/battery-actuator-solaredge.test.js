// Akku-Steuerung SolarEdge StorEdge (services/inverter/actuators/solaredge-storedge.js) — echtes Modbus-TCP-Gerät auf
// 127.0.0.1, echter Transport, echtes Schreibtor, echtes mitgeliefertes Profil. Messwerte wie vom Rahmen (Poller).
// Quelle: SolarEdge „Technical Note – Power Control Protocol for SolarEdge Inverters“ v1.3, S. 16–18 und S. 26.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createActuatorRig } from './helpers/battery-actuator-b-rig.js';
import '../services/inverter/actuators/index.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';

const ID = 'solaredge-storedge';
const R = {
  F142: 0xf142, F104: 0xf104, E000: 0xe000, E004: 0xe004, E005: 0xe005, E00A: 0xe00a, E00B: 0xe00b, E00D: 0xe00d,
  E00E: 0xe00e, E010: 0xe010, E144: 0xe144,
};

// Registerbild: Installateur hat freigeschaltet (F142 = 1, F104 = 4), keine Einspeisebegrenzung, Kunde fährt
// Eigenverbrauch (E004 = 1), AC-Laden erlaubt (E005 = 1), Rückfallmodus 0. 32-bit-Werte in `order`.
async function rig({ order = 'le', e004 = 1, e005 = 1, e000 = 0, f142 = 1, tel = {}, editProfile = null, feedInBlocked = false } = {}) {
  const regs = {};
  const b = Buffer.alloc(32); b.write('SolarEdge', 'latin1');
  for (let i = 0; i < 16; i += 1) regs[40004 + i] = b.readUInt16BE(i * 2);
  const telemetry = { gridImportW: 0, batteryW: 0, pvW: 0, loadW: 0, socPct: 50, ...tel };
  const r = await createActuatorRig({ profileId: ID, factory: getBatteryActuatorFactory(ID), regs, telemetry: () => telemetry, editProfile });
  r.tel = telemetry;
  r.deps.feedInBlocked = () => feedInBlocked;
  // 0xE144/0xE146 sind zugleich die Profil-Lesepunkte deviceMaxChargeW/deviceMaxDischargeW (57668/57670).
  r.dev.setFloat(R.E144, 5000, order).setFloat(0xe146, 5000, order).set32(R.F142, f142, order).set32(R.F104, 4, order)
    .set(R.E000, e000).set(R.E004, e004).set(R.E005, e005).set(R.E00A, 0);
  return r;
}
const seq = (r) => r.dev.writes.map((w) => w.address);

test('SolarEdge: Netzladen → Eintritt (E00A Rückfall 7, E004 Remote), dann Zeitlimit 60 s, Ladegrenze 2100 W, Modus 3', async () => {
  const r = await rig();
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(seq(r), [R.E00A, R.E004, R.E00B, R.E00E, R.E00D]);
    assert.equal(r.dev.get(R.E00A), 7, 'Kunde fuhr Eigenverbrauch → Rückfall Eigenverbrauch');
    assert.equal(r.dev.get(R.E004), 4);
    assert.equal(r.dev.u32(R.E00B, 'le'), 60);
    assert.equal(r.dev.float(R.E00E, 'le'), 2100);
    assert.equal(r.dev.get(R.E00D), 3, 'aus PV + Netz laden');
    for (const w of r.dev.writes) assert.ok(r.dev.reads.some((x) => x.address === w.address), `Rücklesen ${w.address}`);
    assert.deepEqual(r.stored.saved, { wordOrder: 'le', storageControlMode: 1, defaultMode: 0, acChargePolicy: 1, defaultModeSet: 7, defaultModeWritten: true, storageControlModeWritten: true });
  } finally { await r.close(); }
});

test('SolarEdge: Freigabe → Modus 7, dann E004 und E00A genau auf die Kundenwerte (autoRestore)', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    assert.equal((await r.act.release('test')).ok, true);
    assert.deepEqual(r.dev.writes.map((w) => [w.address, ...w.words]), [[R.E00D, 7], [R.E004, 1], [R.E00A, 0]]);
    assert.deepEqual(r.ops.map((o) => o.action), ['autoRestore', 'autoRestore', 'autoRestore']);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('SolarEdge: Entladen ins Netz → Modus 4 mit Entladegrenze; Einspeisung gesperrt → Modus 5 (nur Last)', async () => {
  const r = await rig({ tel: { gridImportW: 0, loadW: 1500 } });
  try {
    await r.act.applySetpoint('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(r.dev.get(R.E00D), 4);
    assert.equal(r.dev.float(R.E010, 'le'), 1400);
  } finally { await r.close(); }
  const b = await rig({ tel: { gridImportW: 0, loadW: 1500 }, feedInBlocked: true });
  try {
    await b.act.applySetpoint('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(b.dev.get(R.E00D), 5, 'Einspeisung gesperrt → nur für die Last');
    assert.equal(b.dev.float(R.E010, 'le'), 1400);
  } finally { await b.close(); }
});

test('SolarEdge: AC-Laden im Gerät nicht erlaubt (E005 ≠ 1) → nur aus PV (Modus 2), E005 bleibt unberührt', async () => {
  const r = await rig({ e005: 0 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(r.dev.get(R.E00D), 2);
    assert.equal(r.dev.writtenAt(R.E005).length, 0);
    assert.ok(r.logs.some((l) => l.event === 'battery_solaredge_storedge_ac_charge_policy_off'));
  } finally { await r.close(); }
});

test('SolarEdge: Vorbedingungen — Einspeisebegrenzung aktiv, fremde Fernsteuerung, Leistungssteuerung aus → kein Write', async () => {
  for (const [opts, re] of [
    [{ e000: 1 }, /solaredge_export_control_active/],
    [{ e004: 4 }, /solaredge_foreign_control/],
    [{ f142: 0 }, /solaredge_power_control_not_enabled/],
  ]) {
    const r = await rig(opts);
    try {
      const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
      assert.equal(res.blocked, true, JSON.stringify(res));
      assert.match(res.error, re);
      await r.act.release('test');
      assert.deepEqual(r.dev.writes, []);
    } finally { await r.close(); }
  }
});

test('SolarEdge: Wortreihenfolge aus 0xE144 — High-Wort zuerst wird erkannt und für alle 32-bit-Writes genutzt', async () => {
  const r = await rig({ order: 'be' });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(r.dev.u32(R.E00B, 'be'), 60);
    assert.equal(r.dev.float(R.E00E, 'be'), 2100);
  } finally { await r.close(); }
});

test('SolarEdge: Sollwert im Band → im Besitz Modus 7 (Eigenverbrauch des Geräts), ohne Besitz gar nichts', async () => {
  const fresh = await rig();
  try {
    await fresh.act.applySetpoint('gridSetpointW', 100, 'api');
    assert.deepEqual(fresh.dev.writes, []);
  } finally { await fresh.close(); }
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0;
    r.advance(10000);
    await r.act.applySetpoint('gridSetpointW', 100, 'api');
    assert.deepEqual(seq(r), [R.E00B, R.E00D]);
    assert.equal(r.dev.get(R.E00D), 7);
  } finally { await r.close(); }
});

test('SolarEdge: Zeitlimit und Modus alle 20 s erneuert (keepalive), Grenze nicht', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    r.advance(10000);
    await r.act.tick();
    assert.deepEqual(r.dev.writes, []);
    r.advance(10000);
    await r.act.tick();
    assert.deepEqual(seq(r), [R.E00B, R.E00D]);
    assert.deepEqual(r.ops.map((o) => o.action), ['keepalive', 'keepalive']);
  } finally { await r.close(); }
});

test('SolarEdge: Not-Halt — genau eine Rücknahme (Modus 7, E004/E00A zurück als haltNeutralize), danach kein Write', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    const res = await r.halt();
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(seq(r), [R.E00D, R.E004, R.E00A]);
    assert.deepEqual(r.ops.map((o) => o.action), ['haltNeutralize', 'haltNeutralize', 'haltNeutralize']);
    assert.deepEqual([r.dev.get(R.E004), r.dev.get(R.E00A)], [1, 0]);
    r.dev.writes.length = 0;
    for (let i = 0; i < 3; i += 1) {
      r.advance(20000);
      await r.act.tick();
      await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    }
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('SolarEdge: Tagesbudget für Konfig-Writes erschöpft → kein Eintritt', async () => {
  const r = await rig({
    editProfile: (p) => { p.controlWrite.gridSetpointW.batteryLoop.configWritesPerDay = 1; },
  });
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.blocked, true);
    assert.match(res.error, /solaredge_config_write_budget/);
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('SolarEdge: Kunde hat den Steuermodus umgestellt (E004 ≠ 4) → kein Akku-Befehl, nur DVhubs Rückfallmodus E00A zurück', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.E004, 2);
    r.dev.writes.length = 0;
    const res = await r.act.release('test');
    assert.equal(res.ok, true);
    assert.deepEqual(r.dev.writes.map((w) => [w.address, ...w.words]), [[R.E00A, 0]], 'E004/E00D unberührt, E00A (von DVhub) zurück');
    assert.equal(r.act.status().owns, false);
    assert.equal(r.dev.get(R.E004), 2);
  } finally { await r.close(); }
});

test('SolarEdge: E004-Write beim Eintritt scheitert → sofort zurück (E00A), kein Befehl ohne Remote, nächster Schritt tritt neu ein', async () => {
  const r = await rig();
  try {
    let fail = true;
    r.dev.hooks.onWrite = ({ address }) => (fail && address === R.E004 ? 'fail' : null);
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.equal(r.act.status().owns, false, 'kein Besitz ohne Remote');
    assert.equal(r.dev.get(R.E00A), 0, 'Rückfallmodus zurück');
    assert.equal(r.dev.writtenAt(R.E00D).length, 0, 'kein Befehl, solange E004 nicht 4 ist');
    fail = false;
    r.advance(10000);
    await r.act.tick();
    assert.equal(r.dev.get(R.E004), 4);
    assert.equal(r.dev.get(R.E00D), 3);
  } finally { await r.close(); }
});

test('SolarEdge: E004 = 4 wirkt, aber das Rücklesen scheitert → Freigabe stellt E004 trotzdem zurück', async () => {
  const r = await rig();
  try {
    let written = false;
    r.dev.hooks.onWrite = ({ address }) => { if (address === R.E004) written = true; return null; };
    r.dev.hooks.onRead = ({ address }) => (written && address === R.E004 && !r.allowRead ? 'fail' : null);
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    r.allowRead = true;
    r.advance(10000);
    await r.act.release('test');
    assert.equal(r.dev.get(R.E004), 1, 'Kundenwert zurück');
    assert.equal(r.dev.get(R.E00A), 0);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('SolarEdge: Kunde hat E00A nach dem Eintritt selbst geändert → Freigabe lässt seinen Wert (H-8), E004 zurück', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.E00A, 2);
    r.dev.writes.length = 0;
    assert.equal((await r.act.release('test')).ok, true);
    assert.deepEqual(r.dev.writes.map((w) => [w.address, ...w.words]), [[R.E00D, 7], [R.E004, 1]]);
    assert.equal(r.dev.get(R.E00A), 2);
  } finally { await r.close(); }
});

test('SolarEdge: fremd übernommen, Aufräumen von E00A scheitert → kein Befehl mehr an das fremd gesteuerte Gerät, nächster Schritt prüft neu', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.E004, 2);
    let fail = true;
    r.dev.hooks.onWrite = ({ address }) => (fail && address === R.E00A ? 'fail' : null);
    r.dev.writes.length = 0;
    r.advance(60000);
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.advance(10000);
    await r.act.applySetpoint('gridSetpointW', 2500, 'eos_optimization');
    r.advance(10000);
    await r.act.tick();
    assert.deepEqual(r.dev.writes.filter((w) => w.address !== R.E00A), [], 'kein E00B/E00D/E00E an E004 = 2');
    fail = false;
    r.advance(10000);
    await r.act.tick();
    assert.equal(r.dev.get(R.E00A), 0, 'Rückfallmodus zurück');
    assert.equal(r.act.status().owns, false);
    assert.equal(r.dev.get(R.E004), 2, 'Kundenmodus unberührt');
  } finally { await r.close(); }
});
