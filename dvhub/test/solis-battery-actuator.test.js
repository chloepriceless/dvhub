// Solis Hybrid — Akku-Steuerung über die Fernsteuerung V0000 (services/inverter/actuators/solis.js, Beta, am Gerät
// ungeprüft). Echter Ladeweg des mitgelieferten Profils (loadConfigFile), echter Evaluator (createScheduleEvaluator),
// echtes Schreibtor (createLegacyGate), echter Not-Halt (setEmergencyStop), Registerbild der Holding-Register mit
// Schreib-Semantik (FC 6, Rücklesen über FC 3). Quelle der Register: Solis „Communication Protocol for Energy Storage
// Inverters“ Ver 3.5, S. 54–56 (43129, 43132, 43135, 43136), S. 60 (43282), S. 105–107 (V0000).
import test from 'node:test';
import assert from 'node:assert/strict';

import { loadConfigFile } from '../config-model.js';
import { createScheduleEvaluator } from '../schedule-eval.js';
import { createLegacyGate } from '../services/gate/legacy.js';
import { setEmergencyStop } from '../services/control-commands.js';
import { createBatteryActuatorHost } from '../services/inverter/battery-actuator-host.js';
import { getBatteryActuatorFactory } from '../services/inverter/battery-actuators.js';
import { endpointKeyOf } from '../services/inverter/sungrow.js';
import { registerIdentifyKey } from '../services/inverter/register-identify.js';
import { setupProfile } from './helpers/readonly-profile-rig.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';

const DISCHARGE = 43129;
const GRID_REG = 43132;
const MODE = 43135;
const CHARGE = 43136;

function profileCfg() {
  const loaded = loadConfigFile(setupProfile('solis', {
    host: '192.0.2.74',
    config: { optimizer: { maxChargeW: 5000, maxDischargeW: 5000, allowGridCharge: true, mispel: { mode: 'pauschal' }, allowGridDischarge: true } },
  }));
  assert.equal(loaded.valid, true, loaded.manufacturerProfileError);
  return loaded.effectiveConfig;
}

// Holding 43128–43136 lückenlos (Solis liest 43129–43132 in einem Block); 43135 = 0 → lokaler Betrieb.
function image(over = {}, { type = 0x2070 } = {}) {
  const input = new Map([[35000, type]]); // S6-EH3P(3-12)K-H
  const regs = new Map();
  for (let a = 43128; a <= 43136; a += 1) regs.set(a, 0);
  regs.set(DISCHARGE, 150);  // Kundenwert 1,5 kW (in 10 W)
  regs.set(CHARGE, 220);     // Kundenwert 2,2 kW
  for (const [a, v] of Object.entries(over)) regs.set(Number(a), v);
  return {
    type: 'modbus', regs, input, writes: [], ignoreWrites: false,
    async mbRequest({ fc, address, quantity = 1 }) {
      const map = Number(fc) === 3 ? regs : (Number(fc) === 4 ? input : null);
      if (!map) throw new Error(`modbus exception 1 (fc ${fc})`);
      const out = [];
      for (let i = 0; i < quantity; i += 1) {
        if (!map.has(Number(address) + i)) throw new Error('modbus exception 2');
        out.push(map.get(Number(address) + i));
      }
      return out;
    },
    async mbWriteSingle({ address, value }) { this.writes.push([address, value]); if (!this.ignoreWrites) regs.set(address, value); },
    async mbWriteMultiple() { throw new Error('Solis: nur FC 6 erwartet'); },
  };
}

function rig({ over = {}, grid = 1500, load = 3000, pv = 0, battery = 0, mono = null, type } = {}) {
  const cfg = profileCfg();
  const t = image(over, type == null ? {} : { type });
  const now = Date.now();
  const state = {
    victron: {
      soc: 60, batteryPowerW: battery, pvPowerW: pv, selfConsumptionW: load,
      fieldUpdatedAt: { batteryPowerW: now, pvPowerW: now, selfConsumptionW: now, soc: now },
      device: { vendor: 'solis', kind: 'register', supported: true, endpointKey: endpointKeyOf(cfg.victron), identifyKey: registerIdentifyKey(cfg) },
    },
    meter: { ok: true, grid_total_w: grid, updatedAt: now },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  const logs = [];
  const events = [];
  const pushLog = (event, data, level) => logs.push({ event, data, level });
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (e) => events.push(e) });
  const host = mono ? createBatteryActuatorHost({ state, getCfg: () => cfg, transport: t, gate, pushLog, monoNow: () => mono.t }) : undefined;
  const ev = createScheduleEvaluator({
    state, getCfg: () => cfg, transport: t, pushLog, gate, batteryActuatorHost: host,
    telemetrySafeWrite: () => {}, persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null,
    regenerateSmallMarketAutomationRules: async () => {}, onEvalComplete: () => {},
  });
  const ctx = { state, pushLog, getCfg: () => cfg, batteryActuators: ev.batteryActuators, sungrowEms: ev.sungrowEms, applyControlTarget: ev.applyControlTarget, gate };
  return { t, state, ev, logs, events, cfg, ctx };
}

test('Profil: Netz-Sollwert läuft über den Aktuator „solis“, die anderen Akku-Ziele bleiben aus, Abregelung bleibt', () => {
  const cfg = profileCfg();
  assert.equal(cfg.controlWrite.gridSetpointW.enabled, true);
  assert.equal(cfg.controlWrite.gridSetpointW.emulate, 'solis');
  for (const k of ['chargeCurrentA', 'minSocPct', 'maxDischargeW']) assert.notEqual(cfg.controlWrite[k]?.enabled, true, k);
  assert.equal(cfg.controlWrite.wMaxLimPct.enabled, true, 'Abregelung 43052 unverändert');
  assert.equal(typeof getBatteryActuatorFactory('solis'), 'function');
});

test('Entladen: erst Leistung 43129, dann Modus 43135 = 2 (FC 6, je zurückgelesen); Kundenwerte vorher gesichert', async () => {
  // Netz 1500 W Bezug, Sollwert −2000 W → Regler wie Sungrow: 0,7 · 3500 = 2450 W → 245 (10 W).
  const r = rig();
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.equal(res.writeType, 'solis');
  assert.deepEqual(r.t.writes, [[DISCHARGE, 245], [MODE, 2]]);
  const st = r.state.ctrl.batteryActuators.solis;
  assert.equal(st.owns, true);
  assert.deepEqual(st.saved, { mode: 0, chargeWord: 220, dischargeWord: 150 });
  const ok = r.events.filter((e) => e.outcome === 'ok');
  assert.equal(ok.length, 2);
  assert.ok(ok.every((e) => e.target.device === 'battery-solis'));
});

test('Laden aus dem Netz: Leistung 43136, dann 43135 = 1', async () => {
  const r = rig({ grid: 500, load: 500 });
  const res = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  const [[reg, word], [modeReg, mode]] = r.t.writes;
  assert.equal(reg, CHARGE);
  assert.ok(word > 0, `Ladeleistung ${word}`);
  assert.deepEqual([modeReg, mode], [MODE, 1]);
});

test('Freigabe (Sollwert im Band): zuerst 43135 = 0 (lokaler Betrieb), dann nur das veränderte Leistungsregister zurück', async () => {
  const r = rig();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const res = await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [[MODE, 0], [DISCHARGE, 150]], '43136 war unverändert → nicht geschrieben');
  assert.equal(r.state.ctrl.batteryActuators.solis.owns, false);
});

test('Fremde Fernsteuerung (43132 = 2 AC-Port oder 43135 = 1 ohne DVhub) → kein einziger Write', async () => {
  for (const over of [{ [GRID_REG]: 2 }, { [MODE]: 1 }]) {
    const r = rig({ over });
    const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, false, JSON.stringify(over));
    assert.match(res.error, /foreign_control/);
    assert.deepEqual(r.t.writes, []);
  }
});

test('Lebenszeichen im Takt: gleicher Befehl nach 60 s → nur 43135 erneut (Leistung nicht), vorher nichts', async () => {
  // Der Sollwert bleibt gleich (die Auswertung verwirft ihn als „unchanged“) — das Lebenszeichen kommt aus tick().
  // Messwerte so, dass der Regler beim Befehl bleibt: Akku entlädt bereits 2450 W, Netz steht auf −2000 W.
  const mono = { t: 1_000_000 };
  const r = rig({ mono });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.state.meter.grid_total_w = -2000;
  r.state.victron.batteryPowerW = -2450;
  r.t.writes.length = 0;
  for (let i = 0; i < 5; i += 1) { mono.t += 10_000; await r.ev.batteryActuators.tick(); }
  assert.deepEqual(r.t.writes, [], 'vor der Frist (50 s) kein Write');
  mono.t += 12_000;
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, [[MODE, 2]]);
  assert.equal(r.events.filter((e) => e.outcome === 'ok').at(-1).action, 'keepalive');
});

test('Rücklese-Abweichung (Gerät nimmt 43135 nicht an) → Fehler, kein „ok“', async () => {
  const r = rig();
  r.t.ignoreWrites = true;
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(String(res.error), /Rücklesung|readback/i);
});

test('Not-Halt: eine Rücknahme (43135 = 0, Leistung zurück), danach schreibt weder Sollwert noch Takt', async () => {
  const r = rig();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const out = await setEmergencyStop(r.ctx, { on: true });
  assert.equal(out.ok, true);
  assert.deepEqual(r.t.writes, [[MODE, 0], [DISCHARGE, 150]]);
  r.t.writes.length = 0;
  await r.ev.batteryActuators.tick();
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.deepEqual(r.t.writes, []);
});

test('Not-Halt ohne DVhub-Besitz: nichts zurückgesetzt (H-8)', async () => {
  const r = rig({ over: { [MODE]: 2, [DISCHARGE]: 300 } });
  const out = await setEmergencyStop(r.ctx, { on: true });
  assert.equal(out.ok, true);
  assert.deepEqual(r.t.writes, []);
});

test('Gerät selbst zurückgefallen (43135 = 0 nach der Frist): Freigabe stellt nur die Leistung zurück, kein Modus-Write', async () => {
  const r = rig();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.regs.set(MODE, 0); // Frist abgelaufen, Solis im lokalen Betrieb; 43129 steht noch auf DVhubs 245
  r.t.writes.length = 0;
  const res = await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [[DISCHARGE, 150]]);
  assert.equal(r.state.ctrl.batteryActuators.solis.owns, false);
});

// Regel 6: Die Fernsteuerung V0000 ist laut Solis-Doku (Abschn. 6.1.3) nur für RHI-3P-HVES-5G und S6-EH3P freigegeben.
test('Gerätetyp 35000 nicht freigegeben (einphasig S6-EH1P 0x2090, unbekannt 0x0000) → kein einziger Write, Meldung', async () => {
  for (const type of [0x2090, 0x2080, 0x0000]) {
    const r = rig({ type });
    const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, false, type.toString(16));
    assert.match(String(res.error), /device_not_supported/);
    assert.deepEqual(r.t.writes, []);
    assert.ok(r.logs.some((l) => l.event === 'battery_actuator_device_not_supported'), 'gemeldet');
  }
});

test('Gerätetyp 35000 freigegeben (0x2060, 0x2171, 0x2273) → DVhub übernimmt', async () => {
  for (const type of [0x2060, 0x2171, 0x2273]) {
    const r = rig({ type });
    const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, true, `${type.toString(16)}: ${res.error}`);
  }
});

test('Gerät selbst zurückgefallen, Kunde hat 43129 per App neu gesetzt → DVhub lässt den neuen Wert stehen (H-8 streng)', async () => {
  const r = rig();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.regs.set(MODE, 0);
  r.t.regs.set(DISCHARGE, 400); // Kunde: 4 kW per App
  r.t.writes.length = 0;
  const res = await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, []);
  assert.equal(r.t.regs.get(DISCHARGE), 400);
});

// Zusammenführung 1.0.13 (fix/eos-netzladen-freigabe + Akku-Aktuatoren), Schutztest: Fällt die Netzlade-Freigabe weg,
// während ein EOS-Netzlade-Sollwert über den Aktuator steht, und kommt kein neuer Sollwert, schreibt die Plan-Rücknahme
// 0 W. Beim Aktuator liegt 0 W im Band (±300 W) → Freigabe: Modus 0, Kundenwert zurück. (Kostal ohne selfNative regelt
// 0 W bewusst selbst als Eigenverbrauch.) Der Test war schon vor der Zusammenführung grün; er hält das Verhalten fest.
test('EOS-Netzladen nicht mehr freigegeben → Plan-Rücknahme 0 W liegt im Band, Aktuator gibt frei (43135 = 0, Kundenwert zurück)', async () => {
  const r = rig({ grid: 500, load: 500 });
  r.cfg.optimizer.enabled = true;
  r.cfg.schedule.defaultGridSetpointW = null;
  r.state.schedule.config.defaultGridSetpointW = null;
  const now = Date.now();
  r.state.schedule.rules = buildScheduleRules({
    slots: [{ ts: now - 60_000, endTs: now + 840_000, lever: 'gridSetpointW', powerW: 3000, confidence: 0.7, planAction: 'eos_grid_charge' }],
    source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }), planAt: now - 60_000,
  });
  await r.ev.evaluateSchedule();
  assert.equal(r.state.ctrl.batteryActuators.solis.owns, true, JSON.stringify(r.t.writes));
  assert.equal(r.t.regs.get(MODE), 1);
  r.t.writes.length = 0;
  delete r.cfg.optimizer.mispel;          // Freigabe weg (kein MiSpeL-Modus mehr) …
  r.state.schedule.rules = [];             // … und kein neuer Sollwert
  await r.ev.evaluateSchedule();
  assert.deepEqual(r.t.writes, [[MODE, 0], [CHARGE, 220]]);
  assert.equal(r.state.ctrl.batteryActuators.solis.owns, false);
  assert.ok(r.logs.some((l) => l.event === 'eos_setpoint_ended'));
});
