// Akku-Aktuatoren GoodWe ET, SOFAR HYD, AlphaESS SMILE (Beta, am Gerät ungeprüft) an der Grenze: ausgeliefertes Profil
// über den echten Ladeweg (loadConfigFile), echter Evaluator (createScheduleEvaluator), echtes Schreibtor, echter
// Not-Halt (setEmergencyStop), Registerbild mit Schreib-Semantik. Erwartete Register und Werte aus den offiziellen
// Herstellerdokumenten (Quellen in den Aktuator-Dateien und docs/hersteller/<name>.md).
import test from 'node:test';
import assert from 'node:assert/strict';

import { createLegacyGate } from '../services/gate/legacy.js';
import { setEmergencyStop } from '../services/control-commands.js';
import { createScheduleEvaluator } from '../schedule-eval.js';
import { createBatteryActuatorHost } from '../services/inverter/battery-actuator-host.js';
import { s32Words } from '../services/inverter/battery-actuators.js';
import { loadProfile } from './helpers/read-only-profile-rig.js';
import { imageTransport, identifiedDevice } from './helpers/curtailment-profile-rig.js';

// Messwerte des Pollers: Netz 1500 W Bezug, Hauslast 3000 W, kein PV, Akku ruht → Sollwert −2000 W ergibt Entladen
// 0,7 · (1500 + 2000) = 2450 W. Netz −3000 W (Einspeisung) mit Sollwert −1000 W ergibt Laden 0,7 · 2000 = 1400 W.
function cfgOf(id) {
  const cfg = loadProfile(id).effectiveConfig;
  cfg.optimizer = { ...(cfg.optimizer || {}), maxChargeW: 5000, maxDischargeW: 5000, allowGridDischarge: true, allowGridCharge: false };
  return cfg;
}

function stateOf(cfg, { grid = 1500, load = 3000, pv = 0, battery = 0 } = {}) {
  const now = Date.now();
  return {
    victron: {
      soc: 60, batteryPowerW: battery, pvPowerW: pv, selfConsumptionW: load,
      fieldUpdatedAt: { batteryPowerW: now, pvPowerW: now, selfConsumptionW: now, soc: now },
      device: identifiedDevice(cfg),
    },
    meter: { ok: true, grid_total_w: grid, updatedAt: now },
    schedule: { rules: [], active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
}

function rig(id, image, telemetry) {
  const cfg = cfgOf(id);
  const t = imageTransport(image);
  const state = stateOf(cfg, telemetry);
  const logs = [];
  const events = [];
  const pushLog = (event, data, level) => logs.push({ event, data, level });
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (e) => events.push(e) });
  const ev = createScheduleEvaluator({
    state, getCfg: () => cfg, transport: t, pushLog, gate,
    telemetrySafeWrite: () => {}, persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null,
  });
  const ctx = { state, pushLog, getCfg: () => cfg, batteryActuators: ev.batteryActuators, sungrowEms: ev.sungrowEms, gate };
  return { cfg, t, state, ev, ctx, logs, events };
}

// Host allein mit Uhr in der Hand (Lebenszeichen, Ablauf): dasselbe Tor, derselbe Transport.
function hostRig(id, image, telemetry) {
  const cfg = cfgOf(id);
  const t = imageTransport(image);
  const state = stateOf(cfg, telemetry);
  const clock = { mono: 1000 };
  const events = [];
  const gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true, onEvent: (e) => events.push(e) });
  const host = createBatteryActuatorHost({ state, getCfg: () => cfg, transport: t, gate, monoNow: () => clock.mono });
  return { cfg, t, state, host, clock, events };
}

const fc16 = (address, values) => ({ fc: 16, address, values });
const okWrites = (events) => events.filter((e) => e.outcome === 'ok');

// --- GoodWe ET ----------------------------------------------------------------------------------------------------

const GW_IMAGE = { 47511: 0x0001, 47512: 0 }; // Kunde: Auto, EMS Power Set 0

test('GoodWe: Entladen → 47511/47512 = Discharge-BAT (0x0C) mit 2450 W in einem FC-16-Block, Kundenwerte gesichert', async () => {
  const r = rig('goodwe-et', { ...GW_IMAGE });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [fc16(47511, [0x0c, 2450])]);
  const st = r.state.ctrl.batteryActuators['goodwe-et'];
  assert.equal(st.owns, true);
  assert.deepEqual(st.saved, { mode: 1, set: 0 });
  assert.equal(okWrites(r.events)[0].target.device, 'battery-goodwe-et');
});

test('GoodWe: Laden aus PV-Überschuss → Charge-BAT (0x0B) 1400 W; Band → genau Auto/0 zurück', async () => {
  const r = rig('goodwe-et', { ...GW_IMAGE }, { grid: -3000, load: 500, pv: 3500 });
  assert.equal((await r.ev.applyControlTarget('gridSetpointW', -1000, 'eos_optimization')).ok, true);
  assert.deepEqual(r.t.writes, [fc16(47511, [0x0b, 1400])]);
  r.t.writes.length = 0;
  assert.equal((await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization')).ok, true);
  assert.deepEqual(r.t.writes, [fc16(47511, [0x01, 0])]);
  assert.equal(r.state.ctrl.batteryActuators['goodwe-et'].owns, false);
});

test('GoodWe: Gerät nicht in „Auto“ (App: Import-AC 0x04) → DVhub übernimmt nicht, kein Write', async () => {
  const r = rig('goodwe-et', { 47511: 0x0004, 47512: 3000 });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(res.error, /foreign_control/);
  assert.deepEqual(r.t.writes, []);
});

test('GoodWe: Leistung auf 47512-Bereich [0,10000] begrenzt', async () => {
  const r = rig('goodwe-et', { ...GW_IMAGE }, { grid: 15000, load: 16000 });
  r.cfg.optimizer.maxDischargeW = 20000;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.deepEqual(r.t.writes, [fc16(47511, [0x0c, 10000])]);
});

test('GoodWe: Not-Halt → genau eine Rücknahme auf Auto/0 (haltNeutralize), danach kein Write mehr', async () => {
  const r = rig('goodwe-et', { ...GW_IMAGE });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  const out = await setEmergencyStop(r.ctx, { on: true });
  assert.equal(out.ok, true);
  assert.deepEqual(r.t.writes, [fc16(47511, [0x01, 0])]);
  assert.equal(okWrites(r.events).at(-1).action, 'haltNeutralize');
  r.t.writes.length = 0;
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  await r.ev.batteryActuators.tick();
  assert.deepEqual(r.t.writes, []);
});

test('GoodWe: Gerät übernimmt den Befehl nicht (Rücklesung) → Fehler statt „ok“', async () => {
  const r = rig('goodwe-et', { ...GW_IMAGE });
  r.t.mbWriteMultiple = async function ({ address, values }) { this.writes.push(fc16(address, [...values])); };
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(res.error, /Rücklesung 47511\/47512/);
});

test('GoodWe: kein Lebenszeichen nötig — gleicher Befehl schreibt nicht neu; Sollwert 2 min nicht aufgefrischt → zurück', async () => {
  const r = hostRig('goodwe-et', { ...GW_IMAGE });
  await r.host.applySetpoint('goodwe-et', 'gridSetpointW', -2000, 'eos_optimization', {});
  assert.equal(r.t.writes.length, 1);
  r.clock.mono += 60000;
  r.state.meter.grid_total_w = -1950; r.state.victron.batteryPowerW = -2450; // geregelt: Netz ≈ Sollwert
  r.state.meter.updatedAt = Date.now(); r.state.victron.fieldUpdatedAt.batteryPowerW = Date.now();
  await r.host.applySetpoint('goodwe-et', 'gridSetpointW', -2000, 'eos_optimization', {});
  await r.host.tick();
  assert.equal(r.t.writes.length, 1, 'Leistung gleich (Abweichung < 100 W) → kein Write');
  r.clock.mono += 121000;
  await r.host.tick();
  assert.deepEqual(r.t.writes.at(-1), fc16(47511, [0x01, 0]));
});

// --- SOFAR HYD ----------------------------------------------------------------------------------------------------

const SF = { MODE: 0x1110, TO: 0x1184, PB: 0x1187 };
// Kunde: Self-use, Passiv-Frist 0 (aus), Aktion 0, Passiv-Block 0.
const SF_IMAGE = { [SF.MODE]: 0, [SF.TO]: 0, [SF.TO + 1]: 0, ...Object.fromEntries([0, 1, 2, 3, 4, 5].map((i) => [SF.PB + i, 0])) };
const passive = (gdes, batt) => [...s32Words(gdes), ...s32Words(batt), ...s32Words(batt)];

test('SOFAR: Eintritt = Rückfall (0x1184 120 s, 0x1185 vorheriger Modus) → Passiv-Block (Blo = Bup = −2450 W) → 0x1110 = 3', async () => {
  const r = rig('sofar', { ...SF_IMAGE });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [
    fc16(SF.TO, [120, 1]),
    fc16(SF.PB, passive(-2000, -2450)),
    fc16(SF.MODE, [3]),
  ]);
  assert.ok(r.t.writes.every((w) => w.fc === 16), 'SOFAR nimmt nur FC 16 an');
  assert.deepEqual(r.state.ctrl.batteryActuators.sofar.saved, { mode: 0, timeoutS: 0, timeoutAction: 0, passive: [0, 0, 0, 0, 0, 0] });
});

test('SOFAR: Nachführen schreibt nur den Passiv-Block; Band → Modus, Frist und Passiv-Block genau wie vorgefunden', async () => {
  const r = rig('sofar', { ...SF_IMAGE, [SF.TO]: 30, [SF.PB + 1]: 77 });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  r.state.meter.grid_total_w = 3500; r.state.meter.updatedAt = Date.now();
  await r.ev.applyControlTarget('gridSetpointW', -3000, 'eos_optimization');
  assert.deepEqual(r.t.writes, [fc16(SF.PB, passive(-3000, -4550))]);
  r.t.writes.length = 0;
  await r.ev.applyControlTarget('gridSetpointW', -40, 'eos_optimization');
  assert.deepEqual(r.t.writes, [fc16(SF.MODE, [0]), fc16(SF.TO, [30, 0]), fc16(SF.PB, [0, 77, 0, 0, 0, 0])]);
  assert.equal(r.state.ctrl.batteryActuators.sofar.owns, false);
});

test('SOFAR: Time of Use, Peak Shaving oder fremder Passiv-Betrieb → keine Übernahme, kein Write', async () => {
  for (const mode of [1, 2, 3, 4]) {
    const r = rig('sofar', { ...SF_IMAGE, [SF.MODE]: mode });
    const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(res.ok, false, String(mode));
    assert.match(res.error, /sofar_foreign_control/, String(mode));
    assert.deepEqual(r.t.writes, [], String(mode));
  }
});

test('SOFAR: Lebenszeichen alle 45 s (Passiv-Block, Tor-Klasse keepalive) — die 120-s-Frist des Geräts läuft nie ab', async () => {
  const r = hostRig('sofar', { ...SF_IMAGE });
  await r.host.applySetpoint('sofar', 'gridSetpointW', -2000, 'eos_optimization', {});
  assert.equal(r.t.writes.length, 3);
  r.clock.mono += 20000;
  await r.host.tick();
  assert.equal(r.t.writes.length, 3, 'nach 20 s noch kein Lebenszeichen');
  r.clock.mono += 26000;
  await r.host.applySetpoint('sofar', 'gridSetpointW', -2000, 'eos_optimization', {});
  assert.deepEqual(r.t.writes.slice(3), [fc16(SF.PB, passive(-2000, -2450))]);
  assert.equal(okWrites(r.events).at(-1).action, 'keepalive');
});

test('SOFAR: Gerät fällt selbst zurück (Frist) → Modus bleibt, nur Frist/Passiv-Block zurück, dann neuer Eintritt', async () => {
  const r = hostRig('sofar', { ...SF_IMAGE });
  await r.host.applySetpoint('sofar', 'gridSetpointW', -2000, 'eos_optimization', {});
  r.t.regs.set(SF.MODE, 0); // Rückfall in Self-use
  r.t.writes.length = 0;
  r.clock.mono += 31000;    // Nachlesen fällig
  await r.host.applySetpoint('sofar', 'gridSetpointW', -2000, 'eos_optimization', {});
  // Den Modus stellt DVhub nicht zurück (das Gerät steht schon auf dem Kundenmodus); nur seine Hilfsregister
  // (Frist, Passiv-Block) gehen auf die gesicherten Werte. Dann ein neuer Eintritt.
  assert.deepEqual(r.t.writes, [
    fc16(SF.TO, [0, 0]), fc16(SF.PB, [0, 0, 0, 0, 0, 0]),
    fc16(SF.TO, [120, 1]), fc16(SF.PB, passive(-2000, -2450)), fc16(SF.MODE, [3]),
  ]);
  assert.deepEqual(r.host.status().sofar.saved, { mode: 0, timeoutS: 0, timeoutAction: 0, passive: [0, 0, 0, 0, 0, 0] }, 'neue Sicherung = Kundenstand');
});

test('SOFAR: Gerät zurückgefallen, Kunde hat die Passiv-Frist per App neu gesetzt → bleibt, nur DVhubs Passiv-Block zurück (H-8 streng)', async () => {
  const r = hostRig('sofar', { ...SF_IMAGE });
  await r.host.applySetpoint('sofar', 'gridSetpointW', -2000, 'eos_optimization', {});
  r.t.regs.set(SF.MODE, 0);
  r.t.regs.set(SF.TO, 300); // Kunde: 300 s
  r.t.writes.length = 0;
  r.clock.mono += 31000;
  await r.host.applySetpoint('sofar', 'gridSetpointW', -100, 'eos_optimization', {});
  assert.deepEqual(r.t.writes, [fc16(SF.PB, [0, 0, 0, 0, 0, 0])]);
  assert.equal(r.t.regs.get(SF.TO), 300);
});

test('SOFAR: Not-Halt → einmal Modus/Frist/Passiv-Block zurück, danach nichts', async () => {
  const r = rig('sofar', { ...SF_IMAGE });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  assert.equal((await setEmergencyStop(r.ctx, { on: true })).ok, true);
  assert.deepEqual(r.t.writes, [fc16(SF.MODE, [0]), fc16(SF.TO, [0, 0]), fc16(SF.PB, [0, 0, 0, 0, 0, 0])]);
  assert.ok(okWrites(r.events).slice(-3).every((e) => e.action === 'haltNeutralize'));
  r.t.writes.length = 0;
  await r.ev.batteryActuators.tick();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.deepEqual(r.t.writes, []);
});

// --- AlphaESS SMILE: Dispatch-Block 0x0880 (Alpha2MQTT) -----------------------------------------------------------

const AL = { START: 0x0880, POWER: 0x0881, MODE: 0x0885, SOC: 0x0886, TIME: 0x0887 };
// Kunde: kein Dispatch (Start 0), Parameter aus einer früheren Steuerung stehen noch drin.
const AL_IMAGE = { 0x0880: 0, 0x0881: 0, 0x0882: 32000, 0x0883: 0, 0x0884: 32000, 0x0885: 5, 0x0886: 0, 0x0887: 0, 0x0888: 0 };
const alWords = (w) => [Math.floor(w / 65536), w % 65536];

test('AlphaESS: Entladen 2450 W → Start, Leistung 34450, Dauer 300 s, SoC 10 % (25), Modus 2 — einzeln per FC 16 wie Alpha2MQTT', async () => {
  const r = rig('alphaess-smile', { ...AL_IMAGE });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, true, res.error);
  assert.deepEqual(r.t.writes, [
    fc16(AL.START, [1]), fc16(AL.POWER, alWords(32000 + 2450)), fc16(AL.TIME, [0, 300]), fc16(AL.SOC, [25]), fc16(AL.MODE, [2]),
  ]);
  assert.equal(r.state.ctrl.batteryActuators['alphaess-smile'].owns, true);
});

test('AlphaESS: Laden 1400 W → Leistung 30600 (unter dem Offset), Ziel-SoC 100 % (250); Band → Start = 0, dann Kundenparameter zurück', async () => {
  const r = rig('alphaess-smile', { ...AL_IMAGE });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  Object.assign(r.state.meter, { grid_total_w: -3000, updatedAt: Date.now() });
  Object.assign(r.state.victron, { batteryPowerW: 0, pvPowerW: 3500, selfConsumptionW: 500 });
  assert.equal((await r.ev.applyControlTarget('gridSetpointW', -1000, 'eos_optimization')).ok, true);
  assert.deepEqual(r.t.writes, [fc16(AL.POWER, alWords(32000 - 1400)), fc16(AL.SOC, [250])]);
  r.t.writes.length = 0;
  assert.equal((await r.ev.applyControlTarget('gridSetpointW', -100, 'eos_optimization')).ok, true);
  assert.deepEqual(r.t.writes, [fc16(AL.START, [0]), fc16(AL.POWER, [0, 32000]), fc16(AL.TIME, [0, 0]), fc16(AL.SOC, [0]), fc16(AL.MODE, [5])]);
});

test('AlphaESS: Lebenszeichen — gleicher Befehl nach 60 s erneuert Leistung und Dauer (Gerät gibt sonst nach 300 s frei)', async () => {
  const r = hostRig('alphaess-smile', { ...AL_IMAGE });
  await r.host.applySetpoint('alphaess-smile', 'gridSetpointW', -2000, 'eos_optimization', {});
  r.state.meter.grid_total_w = -2000; r.state.victron.batteryPowerW = -2450;
  r.t.writes.length = 0;
  r.clock.mono += 30000; await r.host.tick();
  assert.deepEqual(r.t.writes, [], 'vor 60 s nichts');
  r.clock.mono += 31000; await r.host.tick();
  assert.deepEqual(r.t.writes.map((w) => w.address), [AL.POWER, AL.SOC, AL.TIME]);
});

test('AlphaESS: anderes EMS führt den Dispatch (Start 1) → keine Übernahme, kein Write', async () => {
  const r = rig('alphaess-smile', { ...AL_IMAGE, 0x0880: 1, 0x0885: 3 });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.match(res.error, /alphaess-smile_foreign_control/);
  assert.deepEqual(r.t.writes, []);
});

test('AlphaESS: Firmware ohne 0x0880-Block (V1.17) → Lesefehler, kein einziger Write', async () => {
  const r = rig('alphaess-smile', { 0x0722: 0, 0x072d: 0, 0x072e: 0 });
  const res = await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.equal(res.ok, false);
  assert.deepEqual(r.t.writes, []);
});

test('AlphaESS: Dispatch abgelaufen (Gerät gibt selbst frei, Start 0) → Parameter zurück, nächster Befehl tritt neu ein', async () => {
  const r = hostRig('alphaess-smile', { ...AL_IMAGE });
  await r.host.applySetpoint('alphaess-smile', 'gridSetpointW', -2000, 'eos_optimization', {});
  r.t.regs.set(AL.START, 0);
  r.t.writes.length = 0;
  r.clock.mono += 31000;
  await r.host.applySetpoint('alphaess-smile', 'gridSetpointW', -2000, 'eos_optimization', {});
  const starts = r.t.writes.filter((w) => w.address === AL.START).map((w) => w.values[0]);
  assert.deepEqual(starts, [1], 'kein Start = 0 (Gerät war schon frei), dann neuer Eintritt');
  assert.equal(r.t.regs.get(AL.START), 1);
  assert.equal(r.t.regs.get(AL.MODE), 2);
});

test('AlphaESS: Dauer abgelaufen, Kunde hat den Dispatch-SoC inzwischen anders gesetzt → bleibt stehen (H-8 streng)', async () => {
  const r = hostRig('alphaess-smile', { ...AL_IMAGE });
  await r.host.applySetpoint('alphaess-smile', 'gridSetpointW', -2000, 'eos_optimization', {});
  r.t.regs.set(AL.START, 0);
  r.t.regs.set(AL.SOC, 200); // Kunde: 80 %
  r.t.writes.length = 0;
  r.clock.mono += 31000;
  await r.host.release?.('alphaess-smile', 'manual');
  await r.host.applySetpoint('alphaess-smile', 'gridSetpointW', -100, 'eos_optimization', {});
  assert.ok(!r.t.writes.some((w) => w.address === AL.SOC && w.values[0] !== 200 && r.t.regs.get(AL.START) === 0), JSON.stringify(r.t.writes));
  assert.equal(r.t.regs.get(AL.SOC), 200, 'Kundenwert bleibt');
  assert.equal(r.t.regs.get(AL.MODE), 5, 'DVhubs Modus 2 zurück auf 5');
});

test('AlphaESS: Not-Halt → genau eine Rücknahme (Start = 0, Parameter zurück), danach kein Write', async () => {
  const r = rig('alphaess-smile', { ...AL_IMAGE });
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  r.t.writes.length = 0;
  assert.equal((await setEmergencyStop(r.ctx, { on: true })).ok, true);
  assert.deepEqual(r.t.writes[0], fc16(AL.START, [0]));
  assert.equal(r.t.regs.get(AL.START), 0);
  r.t.writes.length = 0;
  await r.ev.batteryActuators.tick();
  await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
  assert.deepEqual(r.t.writes, []);
});

// --- gemeinsam ----------------------------------------------------------------------------------------------------

for (const [id, image] of [['goodwe-et', GW_IMAGE], ['sofar', SF_IMAGE], ['alphaess-smile', AL_IMAGE]]) {
  test(`${id}: Ladestrom, Min-SoC und Entladegrenze bleiben aus — kein Write auf diesen Wegen`, async () => {
    const r = rig(id, { ...image });
    assert.equal(r.cfg.controlWrite.gridSetpointW.emulate, id, 'Netz-Sollwert über den Aktuator');
    for (const k of ['chargeCurrentA', 'minSocPct', 'maxDischargeW']) assert.equal(r.cfg.controlWrite[k]?.enabled, false, k);
    await r.ev.applyControlTarget('chargeCurrentA', 10, 'api').catch(() => {});
    await r.ev.applyControlTarget('minSocPct', 20, 'eos_optimization').catch(() => {});
    await r.ev.applyControlTarget('maxDischargeW', 0, 'eos_optimization').catch(() => {});
    assert.deepEqual(r.t.writes, []);
  });

  test(`${id}: Netzladen nicht erlaubt → positiver Sollwert abgelehnt, laufende Steuerung gibt frei`, async () => {
    const r = rig(id, { ...image });
    await r.ev.applyControlTarget('gridSetpointW', -2000, 'eos_optimization');
    assert.equal(r.state.ctrl.batteryActuators[id].owns, true);
    const res = await r.ev.applyControlTarget('gridSetpointW', 3000, 'eos_optimization');
    assert.equal(res.ok, false);
    assert.equal(res.error, 'grid_charge_not_allowed');
    assert.equal(r.state.ctrl.batteryActuators[id].owns, false);
    for (const [a, v] of Object.entries(image)) assert.equal(r.t.regs.get(Number(a)), v, `Register ${a} zurück`);
  });
}
