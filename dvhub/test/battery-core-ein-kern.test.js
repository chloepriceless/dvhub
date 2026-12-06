// Ein Kern für alle Akku-Aktuatoren mit eigenem Regler (services/inverter/actuators/battery-core.js): Huawei, SolarEdge
// und Kostal laufen seit 06.12.2026 auf demselben Kern wie Deye, SolaX und Growatt (vorher eigener Kern battery-loop.js).
//   • Strukturwächter: es gibt keinen zweiten Kern mehr.
//   • Update: die gespeicherte Sicherung battery_actuator_<name>.json im Format des alten Kerns (Besitz, gesicherte
//     Kundenwerte, Konfig-Budget des Tages) liest der neue Kern weiter — DVhub vergisst seinen Besitz nicht und stellt
//     zurück (H-8). Echtes Modbus-TCP-Gerät auf 127.0.0.1, echter Host mit echter Datei, echtes Tor, echtes Profil.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { startModbusDevice, imageOf, buildActuatorRig } from './helpers/battery-actuator-rig.js';
import { createActuatorRig } from './helpers/battery-actuator-b-rig.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import '../services/inverter/actuators/index.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';

const ACTUATORS = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'services', 'inverter', 'actuators');

test('Ein Kern: battery-loop.js gibt es nicht mehr, alle Regler-Treiber bauen auf battery-core.js', () => {
  assert.equal(fs.existsSync(path.join(ACTUATORS, 'battery-loop.js')), false, 'kein zweiter Kern');
  for (const f of fs.readdirSync(ACTUATORS)) {
    const src = fs.readFileSync(path.join(ACTUATORS, f), 'utf8');
    assert.doesNotMatch(src, /from '\.\/battery-loop\.js'/, `${f} importiert keinen zweiten Kern`);
  }
  for (const f of ['huawei-sun2000.js', 'solaredge-storedge.js', 'kostal-plenticore.js', 'deye-hp3.js', 'deye-lv.js', 'solax-g4.js', 'growatt-sph.js']) {
    const src = fs.readFileSync(path.join(ACTUATORS, f), 'utf8');
    assert.match(src, /import \{ createBatteryActuator \} from '\.\/battery-core\.js';/, `${f} nutzt den einen Kern`);
  }
});

// Sicherung genau so, wie der alte Kern sie über den Host schrieb ({ actuator, owns, saved, budget, at } + endpointKey).
function oldLoopFile(name, cfg, saved, budget = { day: null, n: 0 }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'akku-ein-kern-'));
  const file = path.join(dir, `battery_actuator_${name}.json`);
  fs.writeFileSync(file, JSON.stringify({ actuator: name, owns: true, saved, budget, at: Date.UTC(2026, 11, 5, 22, 0, 0), endpointKey: endpointKeyOf(cfg.victron) }));
  return file;
}

async function restoreAfterUpdate({ name, holding, saved }) {
  const dev = await startModbusDevice(imageOf({ holding }));
  // Erst die Config des Prüfstands (Adresse des Testgeräts), dann die alte Datei an genau diese Verbindung binden.
  const probe = buildActuatorRig({ profile: name, name, dev, persistent: false });
  await probe.transport.destroy();
  const file = oldLoopFile(name, probe.cfg, saved);
  const rig = buildActuatorRig({ profile: name, name, dev, statePath: file });
  return { dev, rig, file, done: async () => { await rig.transport.destroy(); await dev.close(); } };
}

const f32le = (v) => { const b = Buffer.alloc(4); b.writeFloatBE(v); return [b.readUInt16BE(2), b.readUInt16BE(0)]; };

test('Update: alte Sicherung Huawei (Besitz, Einstellmodus 47246 gesichert) → neuer Kern stellt zurück', async () => {
  const { dev, rig, file, done } = await restoreAfterUpdate({
    name: 'huawei-sun2000',
    holding: { 47100: 1, 47246: 0, 47087: 0 }, // DVhubs Zwangsladen läuft noch, 47246 trägt DVhubs 0
    saved: { wordOrder: 'be', settingMode: 1, settingModeWritten: true },
  });
  try {
    assert.equal(rig.actuator.status().owns, true, 'Besitz aus der alten Datei');
    assert.ok(rig.logs.some((l) => l.event === 'battery_huawei_sun2000_owned_after_restart'));
    await rig.host.tick();
    assert.deepEqual(dev.writes.map((w) => [w.address, ...w.words]), [[47100, 0], [47246, 1]]);
    assert.ok(rig.events.filter((e) => e.outcome === 'ok').every((e) => e.action === 'autoRestore'));
    assert.equal(rig.actuator.status().owns, false);
    const after = JSON.parse(fs.readFileSync(file, 'utf8'));
    assert.deepEqual(Object.keys(after).sort(), ['actuator', 'at', 'budget', 'endpointKey', 'owns', 'saved'], 'Format bleibt (Rückweg auf ältere Versionen)');
    assert.equal(after.owns, false);
    assert.deepEqual(after.saved, {});
    assert.equal(after.budget.n, 1, 'Rückstellung von 47246 als Konfig-Write gezählt');
  } finally { await done(); }
});

test('Update: alte Sicherung SolarEdge (Remote, Rückfallmodus gesetzt) → neuer Kern stellt E004 und E00A zurück', async () => {
  const { dev, rig, done } = await restoreAfterUpdate({
    name: 'solaredge-storedge',
    holding: { 0xe004: 4, 0xe00a: 7, 0xe00d: 3 },
    saved: { wordOrder: 'le', storageControlMode: 1, defaultMode: 0, acChargePolicy: 1, defaultModeSet: 7, defaultModeWritten: true, storageControlModeWritten: true },
  });
  try {
    assert.equal(rig.actuator.status().owns, true);
    await rig.host.tick();
    assert.deepEqual(dev.writes.map((w) => [w.address, ...w.words]), [[0xe00d, 7], [0xe004, 1], [0xe00a, 0]]);
    assert.equal(rig.actuator.status().owns, false);
  } finally { await done(); }
});

test('Update: alte Sicherung Kostal (Besitz) → neuer Kern schreibt einmal 0 W und gibt frei', async () => {
  const [lo, hi] = f32le(-2100);
  const { dev, rig, done } = await restoreAfterUpdate({
    name: 'kostal-plenticore',
    holding: { 0x438: 2, 1034: lo, 1035: hi },
    saved: {},
  });
  try {
    assert.equal(rig.actuator.status().owns, true);
    await rig.host.tick();
    assert.deepEqual(dev.writes.map((w) => [w.address, ...w.words]), [[1034, 0, 0]]);
    assert.equal(rig.actuator.status().owns, false);
  } finally { await done(); }
});

test('Update: Konfig-Budget des Tages aus der alten Sicherung gilt weiter (Huawei 47246, 19 von 20 verbraucht)', async () => {
  const d = new Date(Date.UTC(2026, 11, 6, 12, 0, 0)); // Wanduhr des Prüfstands
  const day = `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
  const stored = { actuator: 'huawei-sun2000', owns: false, saved: { wordOrder: 'be' }, budget: { day, n: 19 }, at: 0 };
  const regs = {};
  const b = Buffer.alloc(30); b.write('SUN2000-10KTL-M1', 'latin1');
  for (let i = 0; i < 15; i += 1) regs[30000 + i] = b.readUInt16BE(i * 2);
  const r = await createActuatorRig({ profileId: 'huawei-sun2000', factory: getBatteryActuatorFactory('huawei-sun2000'), regs, store: stored });
  try {
    r.dev.set(37760, 500).set32(37113, 0).set32(37765, 0).set32(32064, 0).set32(47075, 5000).set32(47077, 5000)
      .set(47100, 0).set(47246, 1);
    const res = await r.act.applySetpoint('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.blocked, true, JSON.stringify(res));
    assert.match(res.error, /huawei_config_write_budget/);
    assert.deepEqual(r.dev.writes, []);
    assert.equal(r.act.status().configWritesToday, 19);
  } finally { await r.close(); }
});
