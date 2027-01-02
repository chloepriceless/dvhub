// Akku-Steuerung Huawei SUN2000 + LUNA2000 (services/inverter/actuators/huawei-sun2000.js) — echtes Modbus-TCP-Gerät
// auf 127.0.0.1, echter Transport, echtes Schreibtor, echtes mitgeliefertes Profil.
// Quelle der Register: Huawei „Solar Inverter Modbus Interface Definitions“ Issue 05 (2023-02-16), S. 61–67.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createActuatorRig } from './helpers/battery-actuator-b-rig.js';
import '../services/inverter/actuators/index.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';

const ID = 'huawei-sun2000';
const R = { PERIOD: 47083, CMD: 47100, SETTING: 47246, CHARGE: 47247, DISCHARGE: 47249, MAXC: 47075, MAXD: 47077 };

function ascii(text, regs) {
  const out = {};
  const b = Buffer.alloc(regs * 2); b.write(text, 'latin1');
  for (let i = 0; i < regs; i += 1) out[i] = b.readUInt16BE(i * 2);
  return out;
}

// Registerbild: Netz 0 W, Akku 0 W, PV 0 W, SoC 50 %, Grenzen 5000 W, kein Zwangsladen, Einstellmodus 0 (Dauer).
async function rig({ order = 'be', setting = 0, forcible = 0, editProfile = null, store = null, storeFails = false, soc = 500, config = {}, gridCharge = null } = {}) {
  const regs = {};
  for (const [i, w] of Object.entries(ascii('SUN2000-10KTL-M1', 15))) regs[30000 + Number(i)] = w;
  // Node ist nur Vergleichsmaßstab: Das ausgelieferte Profil erneuert inzwischen erst nach 3 min, die Node-Engine nach 1 min.
  const nodeStand = (p) => {
    p.controlWrite.gridSetpointW.batteryLoop.renewEveryMs = 60000;
    editProfile?.(p);
  };
  const r = await createActuatorRig({ profileId: ID, factory: getBatteryActuatorFactory(ID), regs, editProfile: nodeStand, store, storeFails, config });
  r.dev.set(37760, soc).set32(37113, 0).set32(37765, 0).set32(32064, 0)
    .set32(R.MAXC, 5000, order).set32(R.MAXD, 5000, order)
    .set(R.CMD, forcible).set(R.SETTING, setting);
  if (gridCharge != null) r.dev.set(47087, gridCharge);
  return r;
}
const writesOf = (r) => r.dev.writes.map((w) => [w.address, ...w.words]);

test('Huawei: Netzladen 3000 W → Zwangsladen 2100 W (Leistung, Dauer 5 min, Befehl 1), jeder Write zurückgelesen', async () => {
  const r = await rig();
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization', { noGridCharge: false });
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(writesOf(r), [[R.CHARGE, 0, 2100], [R.PERIOD, 5], [R.CMD, 1]]);
    assert.deepEqual(r.dev.writes.map((w) => w.fc), [16, 6, 6]);
    for (const w of r.dev.writes) {
      assert.ok(r.dev.reads.some((x) => x.address === w.address && x.quantity === w.words.length), `Rücklesen ${w.address}`);
    }
    assert.deepEqual(r.ops.map((o) => o.action), ['command', 'command', 'command']);
    assert.equal(r.act.status().owns, true);
    assert.equal(r.stored.owns, true, 'Besitz übersteht einen Neustart');
  } finally { await r.close(); }
});

test('Huawei: Einspeisen aus dem Akku → Zwangsentladen 47249, Wechsel schreibt Leistung, Dauer, Befehl 2', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0;
    const res = await r.act.applySetpoint('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(writesOf(r), [[R.DISCHARGE, 0, 1400], [R.PERIOD, 5], [R.CMD, 2]]);
  } finally { await r.close(); }
});

test('Huawei: Sollwert im Band (±300 W) und nicht im Besitz → kein einziger Write', async () => {
  const r = await rig();
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 100, 'api');
    assert.equal(res.ok, true);
    r.advance(60000);
    await r.act.tick();
    assert.deepEqual(r.dev.writes, []);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('Huawei: Freigabe → nur 47100 = 0 (Stop, autoRestore); danach still', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    assert.equal((await r.act.release('test')).ok, true);
    assert.deepEqual(writesOf(r), [[R.CMD, 0]]);
    assert.deepEqual(r.ops.map((o) => o.action), ['autoRestore']);
    assert.equal(r.act.status().owns, false);
    r.dev.writes.length = 0;
    r.advance(120000);
    await r.act.tick();
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('Huawei: Einstellmodus 47246 ≠ 0 wird gesichert, auf 0 gestellt und bei der Freigabe genau zurückgestellt', async () => {
  const r = await rig({ setting: 1 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(writesOf(r)[0], [R.SETTING, 0]);
    assert.equal(r.stored.saved.settingMode, 1);
    r.dev.writes.length = 0;
    await r.act.release('test');
    assert.deepEqual(writesOf(r), [[R.CMD, 0], [R.SETTING, 1]]);
    assert.equal(r.dev.get(R.SETTING), 1);
  } finally { await r.close(); }
});

test('Huawei: fremdes Zwangsladen (47100 ≠ 0) → DVhub übernimmt nicht und schreibt nichts (H-8)', async () => {
  const r = await rig({ forcible: 2 });
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.equal(res.blocked, true);
    assert.match(res.error, /huawei_foreign_control/);
    await r.act.release('test');
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('Huawei: Wortreihenfolge aus 47075 — Low-Wort zuerst wird erkannt, unplausibel sperrt', async () => {
  const le = await rig({ order: 'le' });
  try {
    await le.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(writesOf(le)[0], [R.CHARGE, 2100, 0]);
  } finally { await le.close(); }
  const bad = await rig();
  try {
    bad.dev.set(R.MAXC, 0).set(R.MAXC + 1, 50); // 50 W bzw. 3,3 MW: keine Lesart plausibel
    const res = await bad.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.blocked, true);
    assert.match(res.error, /huawei_word_order_unknown/);
    assert.deepEqual(bad.dev.writes, []);
  } finally { await bad.close(); }
});

test('Huawei: Gerät verwirft den Befehl → Rücklesen erkennt es (readback_mismatch), nächster Takt schreibt neu', async () => {
  const r = await rig();
  try {
    r.dev.hooks.onWrite = ({ address }) => (address === R.CMD ? 'ignore' : null);
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.match(res.error, /47100/);
    assert.ok(r.logs.some((l) => l.event === 'battery_huawei_sun2000_write_error'));
    r.dev.hooks.onWrite = null;
    r.dev.writes.length = 0;
    r.advance(10000);
    await r.act.tick();
    assert.deepEqual(writesOf(r), [[R.CHARGE, 0, 2100], [R.PERIOD, 5], [R.CMD, 1]]);
  } finally { await r.close(); }
});

test('Huawei: Lebenszeichen — nach 60 s Dauer und Befehl neu (keepalive), Leistung nicht', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    r.advance(10000);
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(r.dev.writes, [], 'gleicher Befehl innerhalb von 60 s: nichts');
    r.advance(50000);
    await r.act.tick();
    assert.deepEqual(writesOf(r), [[R.PERIOD, 5], [R.CMD, 1]]);
    assert.deepEqual(r.ops.map((o) => o.action), ['keepalive', 'keepalive']);
  } finally { await r.close(); }
});

test('Huawei: ohne frischen Sollwert (120 s) gibt DVhub das Gerät zurück', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0;
    r.advance(121000);
    await r.act.tick();
    assert.deepEqual(writesOf(r), [[R.CMD, 0]]);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('Huawei: Not-Halt — genau eine Rücknahme (Stop + Einstellmodus zurück, haltNeutralize), danach kein Write', async () => {
  const r = await rig({ setting: 1 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0; r.ops.length = 0;
    const res = await r.halt();
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(writesOf(r), [[R.CMD, 0], [R.SETTING, 1]]);
    assert.deepEqual(r.ops.map((o) => o.action), ['haltNeutralize', 'haltNeutralize']);
    r.dev.writes.length = 0;
    const again = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(again.blocked, true);
    assert.equal(again.error, 'emergency_stop_active');
    r.advance(120000);
    await r.act.tick();
    await r.act.release('again');
    assert.deepEqual(r.dev.writes, [], 'im Not-Halt nach der Rücknahme nichts mehr');
    r.resume();
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(writesOf(r).at(-1), [R.CMD, 1], 'nach dem Aufheben regelt DVhub wieder');
  } finally { await r.close(); }
});

test('Huawei: Neustart im Besitz — der neue Prozess stellt den gesicherten Einstellmodus zurück', async () => {
  const first = await rig({ setting: 1 });
  let stored;
  try {
    await first.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    stored = first.stored;
  } finally { await first.close(); }
  const r = await rig({ setting: 0, forcible: 1, store: stored });
  try {
    assert.equal(r.act.status().owns, true);
    await r.act.tick();
    assert.deepEqual(writesOf(r), [[R.CMD, 0], [R.SETTING, 1]]);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('Huawei: Ladestrom, Min-SoC und Entladegrenze schreibt der Aktuator nicht', async () => {
  const r = await rig();
  try {
    for (const [t, v] of [['chargeCurrentA', 10], ['minSocPct', 20], ['maxDischargeW', 0]]) {
      const res = await r.act.applySetpoint(t, v, 'eos_optimization');
      assert.equal(res.ok, false); assert.equal(res.blocked, true);
      assert.match(res.error, new RegExp(`${t}_not_supported`));
    }
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('Huawei: Dauer abgelaufen (47100 vom Gerät auf 0) → Freigabe schreibt keinen Befehl, nur 47246 zurück', async () => {
  const r = await rig({ setting: 1 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.CMD, 0);
    r.dev.writes.length = 0;
    const res = await r.act.release('test');
    assert.equal(res.ok, true);
    assert.deepEqual(writesOf(r), [[R.SETTING, 1]]);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('Huawei: im Besitz nach 60 s nachgesehen — selbst zurückgefallen → Besitz endet, Neueintritt mit frischem Stand', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.CMD, 0);
    r.dev.writes.length = 0;
    r.advance(60000);
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.ok(r.logs.some((l) => l.event === 'battery_huawei_sun2000_device_left'));
    r.advance(10000);
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.deepEqual(writesOf(r), [[R.CHARGE, 0, 2100], [R.PERIOD, 5], [R.CMD, 1]], 'neu übernommen');
  } finally { await r.close(); }
});

test('Huawei: Entlade-Boden — SoC unter optimizer.hardFloorSocPct (5 %) → Halten statt Entladen', async () => {
  const r = await rig({ soc: 40 });
  try {
    await r.act.applySetpoint('gridSetpointW', -2000, 'eos_optimization');
    assert.deepEqual(writesOf(r), [[R.CHARGE, 0, 0], [R.PERIOD, 5], [R.CMD, 1]], 'Zwangsladen 0 W = Halten');
    assert.equal(r.act.status().decision.reason, 'discharge_floor');
  } finally { await r.close(); }
});

test('Huawei: Sicherung nicht speicherbar → keine Übernahme, kein Write', async () => {
  const r = await rig({ setting: 1, storeFails: true });
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.match(res.error, /store_failed/);
    assert.deepEqual(r.dev.writes, []);
    assert.equal(r.act.status().owns, false);
  } finally { await r.close(); }
});

test('Huawei: abandon (Verbindung gewechselt) → Besitz weg ohne Write', async () => {
  const r = await rig();
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.writes.length = 0;
    r.act.abandon('endpoint_changed');
    assert.equal(r.act.status().owns, false);
    await r.act.release('x');
    r.advance(130000);
    await r.act.tick();
    assert.deepEqual(r.dev.writes, []);
  } finally { await r.close(); }
});

test('Huawei: 47246-Write beim Eintritt scheitert → zurück (Stop, 47246 Kundenwert), kein Zwangsbefehl ohne Dauer-Modus', async () => {
  const r = await rig({ setting: 1 });
  try {
    let fail = true;
    r.dev.hooks.onWrite = ({ address, words }) => (fail && address === R.SETTING && words[0] === 0 ? 'fail' : null);
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.equal(r.act.status().owns, false);
    assert.equal(r.dev.writtenAt(R.CHARGE).length, 0, 'keine Leistung');
    assert.ok(r.dev.writtenAt(R.CMD).every((w) => w.words[0] === 0), 'nie Befehl 1/2');
    fail = false;
    r.advance(10000);
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(r.dev.get(R.SETTING), 0);
    assert.equal(r.dev.get(R.CMD), 1);
  } finally { await r.close(); }
});

test('Huawei: Kunde hat 47246 nach dem Eintritt selbst geändert → Freigabe lässt seinen Wert (H-8)', async () => {
  const r = await rig({ setting: 1 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(R.SETTING, 2);
    r.dev.writes.length = 0;
    assert.equal((await r.act.release('test')).ok, true);
    assert.deepEqual(r.dev.writes.map((w) => [w.address, ...w.words]), [[R.CMD, 0]]);
    assert.equal(r.dev.get(R.SETTING), 2);
  } finally { await r.close(); }
});

// „Charge from grid“ 47087: Plexlog und Community setzen es vor dem Zwangsladen auf 1. DVhub nur bei erlaubtem
// Netzladen, mit Sicherung und Rückstellung (H-8).
test('Huawei: Netzladen erlaubt, 47087 = 0 → vor dem Zwangsladen 47087 = 1, Freigabe stellt 0 zurück', async () => {
  const r = await rig({ config: { optimizer: { allowGridCharge: true } }, gridCharge: 0 });
  try {
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.deepEqual(writesOf(r), [[47087, 1], [R.CHARGE, 0, 2100], [R.PERIOD, 5], [R.CMD, 1]]);
    r.dev.writes.length = 0;
    assert.equal((await r.act.release('manual')).ok, true);
    assert.deepEqual(writesOf(r), [[R.CMD, 0], [47087, 0]]);
  } finally { await r.close(); }
});

test('Huawei: 47087 nicht angefasst ohne erlaubtes Netzladen, bei schon aktivem 47087 und beim Entladen', async () => {
  for (const [config, gridCharge, setpoint] of [[{}, 0, 3000], [{ optimizer: { allowGridCharge: true } }, 1, 3000], [{ optimizer: { allowGridCharge: true } }, 0, -2000]]) {
    const r = await rig({ config, gridCharge });
    try {
      assert.equal((await r.act.applySetpoint('gridSetpointW', setpoint, 'eos_optimization')).ok, true);
      await r.act.release('manual');
      assert.ok(r.dev.writes.every((w) => w.address !== 47087), JSON.stringify([config, gridCharge, setpoint]));
    } finally { await r.close(); }
  }
});

test('Huawei: Kunde ändert 47087 während DVhub führt → Freigabe lässt seinen Wert stehen (H-8)', async () => {
  const r = await rig({ config: { optimizer: { allowGridCharge: true } }, gridCharge: 0 });
  try {
    await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    r.dev.set(47087, 0); // Kunde schaltet Laden aus dem Netz in der App aus
    r.dev.writes.length = 0;
    await r.act.release('manual');
    assert.ok(r.dev.writes.every((w) => w.address !== 47087));
  } finally { await r.close(); }
});
