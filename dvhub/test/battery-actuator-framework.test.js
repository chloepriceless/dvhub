// Rahmen für Akku-Aktuatoren weiterer Hersteller (services/inverter/battery-actuators.js + battery-actuator-host.js).
// Echter Evaluator (createScheduleEvaluator), echtes Schreibtor (createLegacyGate), echter Not-Halt
// (setEmergencyStop), echtes Registerbild mit Schreib-Semantik. Der Prüf-Aktuator „pruef-akku“ ist ein Registerbild
// (Modus-Register 500, Leistung 501) auf dem gemeinsamen Regler — getestet wird der Rahmen, nicht ein Hersteller.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { createScheduleEvaluator } from '../schedule-eval.js';
import { createLegacyGate } from '../services/gate/legacy.js';
import { setEmergencyStop } from '../services/control-commands.js';
import {
  registerBatteryActuator, getBatteryActuatorFactory, listBatteryActuators, configuredBatteryActuators,
  createRegulatedBatteryActuator, readbackMismatch,
} from '../services/inverter/battery-actuators.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { registerIdentifyKey } from '../services/inverter/register-identify.js';

const NAME = 'pruef-akku';
const MODE = 500;      // 0 = Eigenverbrauch, 1 = Laden, 2 = Entladen, 3 = Halten, 9 = fremdes EMS
const POWER = 501;     // W
const CMD = { charge: 1, discharge: 2, stop: 3 };

function pruefVendor() {
  return {
    name: NAME,
    defaults: { regulateEveryMs: 2000 },
    async readDevice(io) { const [mode, power] = await io.read(3, MODE, 2); return { mode, power }; },
    classify(dev, { owned }) {
      if (owned) return [1, 2, 3].includes(dev.mode) ? 'ours' : (dev.mode === 0 ? 'neutral' : 'foreign');
      return dev.mode === 0 ? 'neutral' : 'foreign';
    },
    async capture(io, dev) { return { mode: dev.mode, power: dev.power }; },
    async apply(io, cmd) {
      const words = [CMD[cmd.command], cmd.command === 'stop' ? 0 : cmd.powerW];
      await io.submit({ point: 'pruefMode', value: words[0], fn: 'mbWriteMultiple', args: [{ address: MODE, values: words }] });
      const back = await io.read(3, MODE, 2);
      if (back[0] !== words[0] || back[1] !== words[1]) throw readbackMismatch(NAME, '500/501', words, back);
      return { mode: back[0], power: back[1] };
    },
    async restore(io, saved) {
      await io.write(16, MODE, [saved.mode, saved.power]);
      const back = await io.read(3, MODE, 2);
      if (back[0] !== saved.mode || back[1] !== saved.power) throw readbackMismatch(NAME, '500/501', saved, back);
    },
  };
}
if (!getBatteryActuatorFactory(NAME)) registerBatteryActuator(NAME, (deps) => createRegulatedBatteryActuator(deps, pruefVendor()));

function imageTransport(image) {
  const regs = new Map(Object.entries(image).map(([a, v]) => [Number(a), v]));
  return {
    type: 'modbus', regs, writes: [],
    async mbRequest({ address, quantity = 1 }) {
      const out = [];
      for (let i = 0; i < quantity; i += 1) {
        if (!regs.has(Number(address) + i)) throw new Error('modbus exception 2');
        out.push(regs.get(Number(address) + i));
      }
      return out;
    },
    async mbWriteSingle({ address, value }) { this.writes.push({ fc: 6, address, value }); regs.set(address, value); },
    async mbWriteMultiple({ address, values }) { this.writes.push({ fc: 16, address, values: [...values] }); values.forEach((v, i) => regs.set(address + i, v)); },
  };
}

function cfgOf(over = {}) {
  return {
    manufacturer: 'pruef',
    victron: { transport: 'modbus', host: '192.0.2.9', port: 502, unitId: 7, timeoutMs: 1000 },
    gridPositiveMeans: 'grid_import',
    optimizer: { maxChargeW: 5000, maxDischargeW: 5000, allowGridCharge: false, allowGridDischarge: false },
    controlWrite: { gridSetpointW: { enabled: true, emulate: NAME, keepaliveMs: 30000 } },
    schedule: { evaluateMs: 15000 },
    identify: { requiredForWrites: true, kind: 'register', fc: 3, address: 600, quantity: 1 },
    ...over,
  };
}

function rig({ image = { [MODE]: 0, [POWER]: 777 }, cfg = cfgOf(), grid = 1500, battery = 0, pv = 0, load = 1500, identified = true, statePath = null } = {}) {
  const t = imageTransport(image);
  const now = Date.now();
  const state = {
    victron: {
      soc: 60, batteryPowerW: battery, pvPowerW: pv, selfConsumptionW: load,
      fieldUpdatedAt: { batteryPowerW: now, pvPowerW: now, selfConsumptionW: now, soc: now },
      ...(identified ? { device: { vendor: 'pruef', kind: 'register', supported: true, endpointKey: endpointKeyOf(cfg.victron), identifyKey: registerIdentifyKey(cfg) } } : {}),
    },
    meter: { ok: true, grid_total_w: grid, updatedAt: now },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  const logs = [];
  const events = [];
  const pushLog = (event, data, level) => logs.push({ event, data, level });
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (ev) => events.push(ev) });
  const ev = createScheduleEvaluator({
    state, getCfg: () => cfg, transport: t, pushLog, gate,
    telemetrySafeWrite: () => {}, persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null,
    batteryActuatorStatePath: statePath ? () => statePath : undefined,
  });
  const ctx = { state, pushLog, getCfg: () => cfg, batteryActuators: ev.batteryActuators, sungrowEms: ev.sungrowEms, applyControlTarget: ev.applyControlTarget, gate };
  return { t, state, ev, logs, events, cfg, ctx };
}

test('Registry: anmelden, finden, auflisten; sungrow-ems ist eingebaut, ein zweiter Name mit anderer Fabrik geht nicht', () => {
  assert.ok(listBatteryActuators().includes(NAME));
  assert.equal(typeof getBatteryActuatorFactory(NAME), 'function');
  assert.equal(getBatteryActuatorFactory('gibt-es-nicht'), null);
  assert.throws(() => registerBatteryActuator('sungrow-ems', () => ({})), /eingebaut/);
  assert.throws(() => registerBatteryActuator(NAME, () => ({})), /schon angemeldet/);
  assert.throws(() => registerBatteryActuator('Gross Buchstaben', () => ({})), /ungültiger Name/);
  assert.deepEqual(configuredBatteryActuators(cfgOf()), [NAME]);
  assert.deepEqual(configuredBatteryActuators({ controlWrite: { gridSetpointW: { enabled: true, emulate: 'sungrow-ems' } } }), []);
  assert.deepEqual(configuredBatteryActuators({ controlWrite: { gridSetpointW: { enabled: false, emulate: NAME } } }), []);
});

test('Sollwert über den Aktuator: Kundenwert gesichert, Befehl über das Tor am Gerät battery-<name>, zurückgelesen', async () => {
  // Netz 1500 W Bezug, Sollwert −2000 W → Akku entlädt ≈ 0,7 · 3500 = 2450 W (Regler wie Sungrow).
  const r = rig({ grid: 1500, load: 3000, pv: 0 });
  r.cfg.optimizer.allowGridDischarge = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.equal(res.writeType, NAME);
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [2, 2450] }]);
  const st = r.state.ctrl.batteryActuators[NAME];
  assert.equal(st.owns, true);
  assert.deepEqual(st.saved, { mode: 0, power: 777 }, 'Kundenwerte vor dem ersten Write gesichert');
  const w = r.events.filter((e) => e.outcome === 'ok');
  assert.equal(w.length, 1);
  assert.equal(w[0].target.device, `battery-${NAME}`);
  assert.equal(w[0].action, 'command');
  // Dieselbe Verbindung wie das Profil (host/port/unitId aus cfg.victron).
  assert.equal(r.state.schedule.lastWrite.gridSetpointW.writeType, NAME);
});

test('Sollwert im Band → Eigenverbrauch: genau die gesicherten Kundenwerte zurück, Besitz endet', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const res = await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [0, 777] }]);
  assert.equal(r.state.ctrl.batteryActuators[NAME].owns, false);
  assert.equal(r.events.at(-1).action, 'autoRestore');
});

test('Fremdes EMS am Gerät → kein einziger Write, Sollwert bleibt (kein control_write_error je Auswertung)', async () => {
  const r = rig({ image: { [MODE]: 9, [POWER]: 1234 }, grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(res.error, /foreign_control/);
  assert.deepEqual(r.t.writes, []);
  assert.equal(r.logs.filter((l) => l.event === 'control_write_error').length, 0);
  assert.equal(r.logs.filter((l) => l.event === 'battery_actuator_foreign').length, 1);
});

test('Gerät nicht erkannt → kein Write, auch nicht im Takt', async () => {
  const r = rig({ identified: false, grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, []);
});

test('Not-Halt: EINE Rücknahme auf die Kundenwerte (haltNeutralize), danach weder Sollwert noch Takt schreibt', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const out = await setEmergencyStop(r.ctx, { on: true });
  assert.equal(out.ok, true);
  assert.equal(out.devices.batteryActuators.ok, true, JSON.stringify(out.devices.batteryActuators));
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [0, 777] }]);
  const rel = r.events.filter((e) => e.outcome === 'ok').at(-1);
  assert.equal(rel.action, 'haltNeutralize');
  assert.equal(rel.target.device, `battery-${NAME}`);
  r.t.writes.length = 0;
  // Kein zweiter Durchgang, kein Takt, kein Sollwert.
  await setEmergencyStop(r.ctx, { on: true });
  await r.ev.batteryActuators.emergencyStop();
  await r.ev.batteryActuators.tick();
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  r.t.regs.set(MODE, 0);
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, []);
});

test('Not-Halt ohne DVhub-Besitz: nichts zurückgesetzt, was DVhub nicht gesetzt hat (H-8)', async () => {
  const r = rig({ image: { [MODE]: 2, [POWER]: 3000 } });
  const out = await setEmergencyStop(r.ctx, { on: true });
  assert.equal(out.ok, true);
  assert.deepEqual(r.t.writes, []);
});

test('Tor-Absage (Netzladen nicht erlaubt) → der Aktuator gibt frei statt den alten Befehl weiterzuregeln', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const res = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.equal(res.error, 'grid_charge_not_allowed');
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [0, 777] }]);
  assert.equal(r.state.ctrl.batteryActuators[NAME].owns, false);
  assert.equal(r.state.schedule.lastWrite.gridSetpointW, undefined);
});

test('Neustart mit Besitz: der erste Takt stellt genau die gesicherten Werte zurück (Sicherung in der Datei)', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'akku-rahmen-'));
  const file = path.join(dir, 'battery_actuator_pruef-akku.json');
  try {
    const r1 = rig({ grid: 1500, load: 3000, statePath: file });
    r1.cfg.optimizer.allowGridDischarge = true;
    await r1.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    const saved = JSON.parse(fs.readFileSync(file, 'utf8'));
    assert.equal(saved.owned, true);
    assert.deepEqual(saved.saved, { mode: 0, power: 777 });
    // Neuer Prozess, Gerät steht noch auf DVhubs Befehl.
    const r2 = rig({ image: { [MODE]: 2, [POWER]: 2450 }, statePath: file });
    await r2.ev.batteryActuators.tick();
    assert.deepEqual(r2.t.writes, [{ fc: 16, address: MODE, values: [0, 777] }]);
    assert.equal(JSON.parse(fs.readFileSync(file, 'utf8')).owned, false);
    // Ohne Besitz schreibt der Takt nichts.
    r2.t.writes.length = 0;
    await r2.ev.batteryActuators.tick();
    assert.deepEqual(r2.t.writes, []);
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('Geordnetes Beenden: releaseAll stellt zurück; Rücklese-Abweichung meldet einen Fehler statt „frei“', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  // Gerät nimmt den Rückstellwert nicht an.
  const orig = r.t.mbWriteMultiple.bind(r.t);
  r.t.mbWriteMultiple = async (a) => { r.t.writes.push({ fc: 16, address: a.address, values: [...a.values] }); };
  const out = await r.ev.batteryActuators.releaseAll('shutdown');
  assert.equal(out[NAME].ok, false);
  assert.match(out[NAME].error, /Rücklesung/);
  assert.equal(r.state.ctrl.batteryActuators[NAME].owns, true, 'Besitz bleibt, der nächste Versuch stellt zurück');
  r.t.mbWriteMultiple = orig;
  const ok = await r.ev.batteryActuators.releaseAll('shutdown');
  assert.equal(ok[NAME].ok, true);
  assert.equal(r.t.regs.get(MODE), 0);
});

test('Unbekannter emulate-Name → unsupported emulate, kein Write', async () => {
  const r = rig({ cfg: cfgOf({ controlWrite: { gridSetpointW: { enabled: true, emulate: 'gibt-es-nicht' } } }) });
  r.cfg.optimizer.allowGridDischarge = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'api');
  assert.equal(res.ok, false);
  assert.match(res.error, /unsupported emulate: gibt-es-nicht/);
  assert.deepEqual(r.t.writes, []);
});

test('Ungültige Konfiguration (C2) → kein Write des Aktuators', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  r.cfg.writeSafety = { ok: false, reason: 'manufacturer_profile_error' };
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, []);
});

// --- Gegenprüfung Codex f375e314 ------------------------------------------------------------------------------------

test('Codex f375e314 P1: Verbindung gewechselt, während DVhub steuert → kein Write an die neue Adresse, auch nicht bei Absage', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  r.cfg.victron = { ...r.cfg.victron, host: '192.0.2.77' };
  r.state.victron.device = { ...r.state.victron.device, endpointKey: endpointKeyOf(r.cfg.victron) }; // neues Gerät erkannt
  const res = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization'); // Absage → revoke
  assert.equal(res.ok, false);
  await r.ev.batteryActuators.tick();
  await r.ev.batteryActuators.releaseAll('shutdown');
  assert.deepEqual(r.t.writes, [], 'gesicherte Werte des alten Geräts nie an das neue');
  assert.equal(r.logs.filter((l) => l.event === 'battery_actuator_abandoned').length, 1);
});

test('Codex f375e314 P1: Entlade-Boden im Regler — SoC unter hardFloorSocPct → Halten statt Entladen; SoC unbekannt → kein Entladen', async () => {
  const r = rig({ grid: 3000, load: 3000 });
  r.cfg.optimizer.allowGridCharge = true;
  r.cfg.optimizer.mispel = { mode: 'pauschal' }; // EOS-Netzladen braucht an der Ausführung auch MiSpeL (fix/eos-netzladen-freigabe)
  r.cfg.optimizer.hardFloorSocPct = 5;
  r.state.victron.soc = 1;
  const res = await r.ev.applyControlTarget('gridSetpointW', 1000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [CMD.stop, 0] }], 'Halten, nicht 1400 W entladen');
  const u = rig({ grid: 1500, load: 3000 });
  u.cfg.optimizer.allowGridDischarge = true;
  u.state.victron.fieldUpdatedAt.soc = 0; // SoC veraltet
  await u.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.deepEqual(u.t.writes, []);
});

test('Codex f375e314 P1: hat inzwischen ein anderes EMS übernommen, schreibt die Freigabe nichts zurück', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.regs.set(MODE, 9);
  r.t.writes.length = 0;
  const out = await r.ev.batteryActuators.releaseAll('shutdown');
  assert.equal(out[NAME].ok, true);
  assert.deepEqual(r.t.writes, []);
  assert.equal(r.state.ctrl.batteryActuators[NAME].owns, false);
  // Not-Halt ebenso.
  const h = rig({ grid: 1500, load: 3000 });
  h.cfg.optimizer.allowGridDischarge = true;
  await h.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  h.t.regs.set(MODE, 9);
  h.t.writes.length = 0;
  await setEmergencyStop(h.ctx, { on: true });
  assert.deepEqual(h.t.writes, []);
});

test('Codex f375e314 P1: Ziel abgeschaltet → einmal zurückstellen, danach regelt der alte Aktuator nicht weiter', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  r.cfg.controlWrite.gridSetpointW.enabled = false;
  r.state.meter.grid_total_w = 3000; // Regelabweichung: ein aktiver Regler würde nachführen
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, [{ fc: 16, address: MODE, values: [0, 777] }]);
  r.t.writes.length = 0;
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, []);
});

test('Codex f375e314 P1: Sicherung nicht speicherbar → keine Übernahme, kein Write', async () => {
  const r = rig({ grid: 1500, load: 3000, statePath: '/nonexistent-dvhub-test-dir/x/battery_actuator.json' });
  r.cfg.optimizer.allowGridDischarge = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(res.error, /store_failed/);
  assert.deepEqual(r.t.writes, []);
});

test('Codex f375e314 P2: ohne keepaliveMs kommt auch ein gleicher Sollwert beim Aktuator an (kein „unchanged“-Festhalten)', async () => {
  const r = rig({ grid: 1500, load: 3000 });
  r.cfg.optimizer.allowGridDischarge = true;
  r.cfg.controlWrite.gridSetpointW.keepaliveMs = 0;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  const seq = r.ev.batteryActuators.acceptSeq(NAME);
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true);
  assert.notEqual(res.skipped, true);
  assert.equal(r.ev.batteryActuators.acceptSeq(NAME), seq + 1);
});
