// test/plan-ruecknahme.test.js — Rücknahme eines EOS-Sollwerts nach entzogener Freigabe oder Planende (29.11.2026).
//
//   1  nur die Vorgabe, die DVhub aus genau diesem Plan selbst geschrieben hat; kein anderes Register (H-8)
//   2  Handvorgabe, Not-Halt, §14a, §51, DV und Netzstrom-Sperre gehen vor, auch wenn sie währenddessen beginnen
//   3  je Herstellerprofil: was die Rücknahme schreibt, Wiederholung nach Fehlern ohne Dauerfeuer
//   4  kurzer EOS-Ausfall innerhalb der Plangültigkeit: nichts ändert sich, keine neue Einstellung

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';
import { fileURLToPath } from 'node:url';

import { loadConfigFile } from '../config-model.js';
import { createScheduleEvaluator } from '../schedule-eval.js';
import { stampMono } from '../services/mono-clock.js';
import { createSungrowEms, EMS_CMD, EMS_MODE, wire } from '../services/inverter/sungrow.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';
import { createOptimizerService } from '../services/optimizer/index.js';
import { loadVictronConfig, makeTelemetryState, makeEvaluator, gridSetpointWrites } from './helpers/peak-shaving-harness.js';
import { loadSungrowConfig, mockSungrow, sungrowDevice, sungrowImage } from './helpers/sungrow-fixture.js';

const H = 3_600_000;
const Q = 900_000;
const HERSTELLER = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', 'hersteller');
const ANLAGE = Object.freeze({ enabled: true, allowGridDischarge: true, allowGridCharge: true, gridChargeWithoutMispel: true, mispel: { mode: 'none' }, gridStorageOnly: false });
const flush = async (n = 5) => { for (let i = 0; i < n; i += 1) await new Promise((r) => setImmediate(r)); };

function chargeRules({ powerW = 12_000, stored = false } = {}) {
  const now = Date.now();
  const rules = buildScheduleRules({
    slots: [{ ts: now - 60_000, endTs: now + Q - 60_000, lever: 'gridSetpointW', powerW, confidence: 0.7, planAction: 'eos_grid_charge' }],
    source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }), planAt: now - 60_000,
  });
  return stored ? rules.map((r) => ({ ...r, _stored: { ageMs: 60_000, mono: performance.now() } })) : rules;
}

function rig({ defaultW = null, extraCtx, price, stored = false, keepalive = 5000, ...persisted } = {}) {
  const cfg = loadVictronConfig({ ...persisted, schedule: { controlKeepaliveMs: keepalive, defaultGridSetpointW: defaultW }, optimizer: { ...ANLAGE } });
  const state = makeTelemetryState({ soc: 50, loadW: 1000, importW: 1000 });
  state.schedule.config.defaultGridSetpointW = defaultW;
  state.schedule.rules = chargeRules({ stored });
  const priceRef = price || { ct_kwh: 12 };
  const h = makeEvaluator({ cfg, state, extraCtx, price: priceRef });
  return {
    ...h, price: priceRef, tick: () => h.evaluator.evaluateSchedule(), writes: () => gridSetpointWrites(h.transport),
    entzug: () => { cfg.optimizer.gridChargeWithoutMispel = false; },
    // Rücklesung desselben Registers (2716) wie vom Poller, gestempelt nach (oder vor) dem letzten Write.
    readback: (w, offsetMs = 1) => {
      state.victron.gridSetpointW = w;
      state.victron.fieldUpdatedAt.gridSetpointW = Date.now() + offsetMs;
      stampMono(state.victron.fieldUpdatedAt, 'gridSetpointW', { at: performance.now() + offsetMs });
    },
  };
}
// Hält Modbus-Writes an, bis sie freigegeben werden; die Reihenfolge bleibt wie in der echten Warteschlange.
function holdWrites(r) {
  const write = r.transport.mbWriteMultiple.bind(r.transport);
  let open;
  let gate = new Promise((res) => { open = res; });
  let chain = Promise.resolve();
  r.transport.mbWriteMultiple = (a) => { const g = gate; chain = chain.then(async () => { await g; return write(a); }); return chain; };
  return () => { open(); gate = Promise.resolve(); };
}

// --- 1: nur die eigene Vorgabe dieses Plans ----------------------------------------------------------------------

test('1: Wert am Gerät inzwischen von anderer Seite geändert → DVhub schreibt nichts und merkt sich nichts mehr', async () => {
  for (const reason of ['eos_grid_charge_revoked', 'eos_plan_expired']) {
    const r = rig({ stored: true });
    await r.tick();
    r.readback(3000);
    if (reason === 'eos_grid_charge_revoked') r.entzug(); else r.cfg.optimizer.eosPlanKeepHours = 0;
    await r.tick();
    await r.tick();
    assert.deepEqual(r.writes(), [12000], reason);
    assert.deepEqual(r.logs.filter((l) => l.event === 'eos_setpoint_superseded').map((l) => l.payload), [{ reason, value: 12000, readback: 3000 }]);
  }
});

test('1: Codex 87106ed3 P2: nach einer fremden Änderung erreicht derselbe, wieder freigegebene EOS-Wert das Gerät', async () => {
  const r = rig({ stored: true });
  // Dauerhaftes Register ohne Keepalive (2700): nur der Schreib-Merker entscheidet über „unverändert“.
  for (const conf of [r.cfg.controlWrite.gridSetpointW, r.cfg.points.gridSetpointW]) conf.address = 2700;
  r.cfg.controlWrite.gridSetpointW.keepaliveMs = 0;
  const addr = () => r.transport.writes.filter((w) => w.address === 2700).length;
  await r.tick();
  assert.equal(addr(), 1);
  const rules = r.state.schedule.rules;
  r.readback(3000);
  r.entzug();
  await r.tick();
  assert.equal(addr(), 1, 'fremder Wert bleibt unangetastet');
  r.cfg.optimizer.gridChargeWithoutMispel = true;
  r.state.schedule.rules = rules;
  await r.tick();
  assert.equal(addr(), 2, 'vorher: „unverändert“, das Gerät bliebe auf 3000 W');
});

test('1: Rücklesung gleich dem eigenen Wert, oder anders, aber von VOR dem eigenen Write → Rücknahme', async () => {
  for (const [value, offset] of [[12000, 1], [3000, -5000]]) {
    const r = rig();
    await r.tick();
    r.readback(value, offset);
    r.entzug();
    await r.tick();
    assert.deepEqual(r.writes(), [12000, 0], `Rücklesung ${value}, ${offset} ms zum Write`);
  }
});

test('1: übernimmt EOS einen von Hand gesetzten gleichen Wert, schreibt es ihn selbst — erst dann endet er mit dem Plan', async () => {
  const r = rig();
  const rules = r.state.schedule.rules;
  r.state.schedule.rules = [];
  r.state.schedule.manualOverride.gridSetpointW = { value: 12000, at: Date.now(), persistent: true };
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  assert.equal(r.state.schedule.lastWrite.gridSetpointW.eosGridCharge, undefined);
  r.state.schedule.rules = rules;
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 12000], 'EOS schreibt den Wert selbst');
  assert.equal(r.state.schedule.lastWrite.gridSetpointW.eosGridCharge, true);
  r.entzug();
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 12000, 0]);
});

test('1: nach dem Fortsetzen aus dem Not-Halt nur, wenn das Gerät nachweislich noch den eigenen Wert zeigt', async () => {
  for (const [value, want] of [[null, [12000]], [3000, [12000]], [12000, [12000, 0]]]) {
    const r = rig();
    await r.tick();
    delete r.state.schedule.lastWrite.gridSetpointW; // wie setEmergencyStop beim Fortsetzen
    r.entzug();
    if (value != null) r.readback(value);
    await r.tick();
    await r.tick();
    assert.deepEqual(r.writes(), want, `Rücklesung ${value}`);
  }
});

// --- 2: Vorrang, auch wenn er während der Rücknahme beginnt -------------------------------------------------------

test('2: Handvorgabe während der Rücknahme gewinnt, auch mit genau dem alten Wert', async () => {
  for (const value of [4500, 12000]) {
    const r = rig();
    await r.tick();
    r.entzug();
    const release = holdWrites(r);
    const tick = r.tick();
    await flush();
    const hand = r.evaluator.applyControlTarget('gridSetpointW', value, 'api_manual_write');
    await flush();
    release();
    await tick;
    assert.equal((await hand).ok, true);
    assert.deepEqual(r.writes(), [12000, 0, value], `von Hand ${value} W bleibt stehen`);
  }
});

test('2: Not-Halt beginnt während der Rücknahme → ein noch wartender Write entfällt, danach kein Write mehr', async () => {
  for (const defaultW of [null, -100]) {
    const r = rig({ defaultW });
    await r.tick();
    r.entzug();
    const before = r.transport.writes.length;
    // Wie transport-modbus.js: ein vor dem Not-Halt eingereihter Write wird verworfen.
    r.transport.mbWriteMultiple = async () => {
      Object.assign(r.state.ctrl, { discretionaryWritesPaused: true, pausedAt: Date.now() });
      throw new Error('modbus write verworfen (Not-Halt seit dem Einreihen)');
    };
    await r.tick();
    let attempts = 0;
    r.transport.mbWriteMultiple = async () => { attempts += 1; };
    r.transport.mbWriteSingle = async () => { attempts += 1; };
    for (let i = 0; i < 5; i += 1) await r.tick();
    assert.deepEqual([attempts, r.transport.writes.length - before], [0, 0], `Standard-Sollwert ${defaultW}`);
  }
});

test('2: §14a, §51, Direktvermarkter und Netzstrom-Sperre gelten während und nach der Rücknahme weiter', async () => {
  const cases = {
    '§14a': (r) => { r.state.p14a = { active: true, limitW: 4200, source: 'eebus' }; r.state.ctrl.p14aBatteryGridW = 0; },
    '§51': (r) => { r.price.ct_kwh = -3; },
    Direktvermarkter: (r) => { r.state.ctrl.forcedOff = true; },
    Netzstrom: (r) => { r.locked = true; },
  };
  for (const [name, begin] of Object.entries(cases)) {
    for (const defaultW of [null, -100]) {
      const gridShare = { isLocked: () => r.locked === true };
      const r = rig({ defaultW, extraCtx: { gridShare } });
      await r.tick();
      const before = r.transport.writes.length;
      r.entzug();
      const release = holdWrites(r);
      const tick = r.tick();
      await flush();
      begin(r);
      release();
      await tick;
      await r.tick();
      const later = r.writes().slice(1);
      const label = `${name}, Standard-Sollwert ${defaultW}`;
      assert.ok(later.length >= 1 && later.every((w) => w <= 0 && w >= -100), `${label}: ${later}`);
      const feedIn = r.transport.writes.slice(before).filter((w) => w.address === 2707 || w.address === 2708).map((w) => [w.address, w.value]);
      // Einspeise-Sperre bei §51 und Direktvermarkter gesetzt, sonst unverändert — die Rücknahme hebt sie nie auf.
      assert.deepEqual(feedIn, name === '§51' || name === 'Direktvermarkter' ? [[2707, 0], [2708, 1]] : [], label);
      assert.ok(r.transport.writes.slice(before).every((w) => [2716, 2707, 2708].includes(w.address)), label);
    }
  }
});

test('„100 % Einspeisung“ ohne PV, in der Preis-Pause oder mit gescheitertem Write → die Rücknahme läuft trotzdem', async () => {
  for (const [name, pvW, ct] of [['ohne PV', 0, 12], ['Preis-Pause', 3000, -3]]) {
    const r = rig();
    await r.tick();
    r.entzug();
    r.state.schedule.rules = r.state.schedule.rules.map((x) => ({ ...x, id: 'opt-dc', target: 'dcExportMode', value: 1 }));
    Object.assign(r.state.victron, { pvTotalW: pvW, pvPowerW: pvW });
    r.price.ct_kwh = ct;
    await r.tick();
    await r.tick();
    assert.deepEqual(r.writes(), [12000, 0], name);
  }
  // Ihr eigener Write scheitert: dann nimmt DVhub das Netzladen selbst zurück.
  const f = rig();
  await f.tick();
  f.entzug();
  f.state.schedule.rules = f.state.schedule.rules.map((x) => ({ ...x, id: 'opt-dc', target: 'dcExportMode', value: 1 }));
  Object.assign(f.state.victron, { pvTotalW: 3000, pvPowerW: 3000 });
  const write = f.transport.mbWriteMultiple.bind(f.transport);
  f.transport.mbWriteMultiple = async (a) => { if (a.values[1] !== 0) throw new Error('timeout'); return write(a); };
  await f.tick();
  assert.deepEqual(f.writes(), [12000, 0], 'Write von „100 % Einspeisung“ gescheitert');
  // Mit PV führt sie den Sollwert selbst; die Rücknahme mischt sich nicht ein.
  const r = rig();
  await r.tick();
  r.entzug();
  r.state.schedule.rules = r.state.schedule.rules.map((x) => ({ ...x, id: 'opt-dc', target: 'dcExportMode', value: 1 }));
  Object.assign(r.state.victron, { pvTotalW: 3000, pvPowerW: 3000 });
  await r.tick();
  await r.tick();
  assert.deepEqual(r.writes(), [12000, -1820]);
});

// --- 3: je Herstellerprofil ----------------------------------------------------------------------------------------

function loadProfile(name, persisted = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-ruecknahme-'));
  fs.mkdirSync(path.join(root, 'hersteller'));
  fs.copyFileSync(path.join(HERSTELLER, `${name}.json`), path.join(root, 'hersteller', `${name}.json`));
  const file = path.join(root, 'config.json');
  fs.writeFileSync(file, JSON.stringify({ manufacturer: name, updateChannel: 'dev', victron: { host: '192.0.2.10' }, ...persisted }));
  try {
    const loaded = loadConfigFile(file);
    assert.equal(loaded.manufacturerProfileError ?? null, null, name);
    return loaded.effectiveConfig;
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
}

test('3: nur Victron, Sungrow, die beiden MQTT-Profile und die Akku-Aktuatoren (1.0.12) können einen Netz-Sollwert tragen — sonst gibt es nichts zurückzunehmen', async () => {
  const names = fs.readdirSync(HERSTELLER).filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5)).sort();
  const capable = [];
  for (const name of names) {
    const cfg = loadProfile(name, { optimizer: { ...ANLAGE }, schedule: { defaultGridSetpointW: null } });
    if (cfg.controlWrite?.gridSetpointW?.enabled === true) { capable.push(name); continue; }
    const state = makeTelemetryState({ soc: 50 });
    const h = makeEvaluator({ cfg, state });
    const res = await h.evaluator.applyControlTarget('gridSetpointW', 12000, 'rule:opt-1', { eosGridCharge: true });
    assert.deepEqual([res.ok, state.schedule.active.gridSetpointW, gridSetpointWrites(h.transport)], [false, undefined, []], name);
  }
  // Akku-Aktuatoren (1.0.12): ihre Plan-Rücknahme (0 W im Band → Freigabe) prüft test/solis-battery-actuator.test.js.
  assert.deepEqual(capable, ['alphaess-smile', 'bridge-mqtt', 'deye-hp3', 'deye-lv', 'dvhub-mqtt', 'goodwe-et', 'growatt-sph',
    'huawei-sun2000', 'kostal-plenticore', 'sofar', 'solaredge-storedge', 'solax-g4', 'solis', 'sungrow', 'victron']);
});

test('3: MQTT-Profile (bridge-mqtt, dvhub-mqtt): genau einmal 0 auf den Netz-Sollwert (laut MQTT-SCHEMA „Nulleinspeisung“)', async () => {
  for (const name of ['bridge-mqtt', 'dvhub-mqtt']) {
    const cfg = loadProfile(name, { optimizer: { ...ANLAGE }, schedule: { defaultGridSetpointW: null } });
    cfg.schedule.defaultGridSetpointW = null;
    const state = makeTelemetryState({ soc: 50 });
    state.schedule.rules = chargeRules();
    const sent = [];
    let fail = false;
    const transport = { type: 'mqtt', mqttWrite: async (target, value) => { if (fail) throw new Error('MQTT nicht verbunden'); sent.push([target, value]); return { ok: true }; } };
    const h = makeEvaluator({ cfg, state, transport });
    await h.evaluator.evaluateSchedule();
    const setpoints = () => sent.filter(([t]) => t === 'gridSetpointW').map(([, v]) => v);
    assert.deepEqual(setpoints(), [12000], name);
    const before = sent.length;
    // Eine fremde oder alte Rückmeldung über MQTT zählt nicht als Beleg für eine Änderung.
    state.victron.gridSetpointW = 0;
    cfg.optimizer.gridChargeWithoutMispel = false;
    fail = true;
    await h.evaluator.evaluateSchedule();
    fail = false;
    await h.evaluator.evaluateSchedule();
    await h.evaluator.evaluateSchedule();
    assert.deepEqual(sent.slice(before), [['gridSetpointW', 0]], name);
  }
});

test('3: gescheiterter Write: drei Versuche im Takt, dann höchstens einer je Minute, nie aufgegeben', async (t) => {
  const r = rig();
  await r.tick();
  r.entzug();
  const write = r.transport.mbWriteMultiple;
  let attempts = 0;
  r.transport.mbWriteMultiple = async () => { attempts += 1; throw new Error('timeout'); };
  for (let i = 0; i < 20; i += 1) await r.tick();
  assert.equal(attempts, 3);
  // Auch eine abgelehnte EOS-Vorgabe über die API löst keinen zusätzlichen Versuch aus.
  for (let i = 0; i < 5; i += 1) await r.evaluator.applyControlTarget('gridSetpointW', 6000, 'eos_optimization');
  assert.equal(attempts, 3);
  let mono = performance.now();
  t.mock.method(performance, 'now', () => mono);
  for (let minute = 1; minute <= 3; minute += 1) {
    mono += 61_000;
    for (let i = 0; i < 5; i += 1) await r.tick();
    assert.equal(attempts, 3 + minute, `nach ${minute} min`);
  }
  r.transport.mbWriteMultiple = write;
  mono += 61_000;
  await r.tick();
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 0]);
});

test('3: Schreibprüfung an, Gerät hat die 0 W nicht übernommen → erneut; hat jemand anderes geschrieben → nicht', async () => {
  for (const [other, want] of [[null, 2], [3000, 1]]) {
    const r = rig();
    r.cfg.schedule.controlWriteVerify = { enabled: true, delayMs: 5, minIntervalMs: 5, toleranceAbs: 0 };
    await r.tick();
    await new Promise((res) => setTimeout(res, 40));
    r.entzug();
    const apply = r.transport.mbWriteMultiple.bind(r.transport);
    let zero = 0;
    const int32 = (w) => [(w >> 16) & 0xffff, w & 0xffff];
    r.transport.mbWriteMultiple = async (a) => {
      if (a.address !== 2716 || a.values.some((v) => v !== 0)) return apply(a);
      zero += 1;
      if (zero > 1) return apply(a);
      if (other != null) int32(other).forEach((v, i) => { r.transport.registers[2716 + i] = v; });
    };
    for (let i = 0; i < 4; i += 1) { await r.tick(); await new Promise((res) => setTimeout(res, 40)); }
    assert.equal(zero, want, other == null ? 'alter Wert noch da' : 'fremder Wert');
  }
});

// Sungrow hat keinen Netz-Sollwert. Echte Aktuatoren für Master und Slave, aufgeteilte Ladung.
function sungrowPair(controlMode) {
  const slaveHost = '192.168.68.83';
  const cfg = loadSungrowConfig({
    gridPositiveMeans: 'grid_import',
    sungrow: { controlMode, heartbeatTimeoutS: 30, secondInverter: { host: slaveHost, aggregateTelemetry: true, control: 'split', maxChargeW: 5000, maxDischargeW: 5000, batteryCapacityWh: 10000 } },
    optimizer: { ...ANLAGE, maxChargeW: 5000, maxDischargeW: 5000, batteryCapacityWh: 10000 },
  });
  cfg.schedule.defaultGridSetpointW = null;
  let clock = 1_000_000;
  const now = () => clock;
  const masterT = mockSungrow(sungrowImage());
  const slaveT = mockSungrow(sungrowImage());
  const state = {
    victron: { soc: 50, sungrowMasterSocPct: 50, batteryPowerW: 0, pvPowerW: 0, pvTotalW: 0, selfConsumptionW: 1000, errors: {}, fieldUpdatedAt: {}, device: sungrowDevice({ bdcRatedW: 10000 }) },
    sungrowSecond: { online: true, host: slaveHost, aggregate: true, batteryPowerW: 0, pvPowerW: 0, socPct: 50, bdcRatedW: 10000 },
    meter: { ok: true, grid_total_w: 0 },
    schedule: { rules: chargeRules({ powerW: 8000 }), active: {}, lastWrite: {}, manualOverride: {}, config: { defaultGridSetpointW: null }, lastEvalAt: 0 },
    ctrl: {},
  };
  const advance = (ms) => {
    clock += ms;
    for (const f of ['batteryPowerW', 'pvPowerW', 'selfConsumptionW']) state.victron.fieldUpdatedAt[f] = clock;
    state.meter.updatedAt = clock;
    state.sungrowSecond.updatedAt = clock;
  };
  advance(0);
  const common = { state, getCfg: () => cfg, pushLog: () => {}, now, sleep: async () => {} };
  const slaveEms = createSungrowEms({ ...common, transport: slaveT, statusKey: 'sungrowEmsSlave', isSlave: true, connOverride: () => ({ host: slaveHost, port: 502, unitId: 1, timeoutMs: 1500 }) });
  const ems = createSungrowEms({ ...common, transport: masterT, slaveActuator: slaveEms });
  const evaluator = createScheduleEvaluator({
    state, getCfg: () => cfg, transport: masterT, sungrowEms: ems, sungrowSlaveEms: slaveEms, pushLog: () => {}, telemetrySafeWrite: () => {},
    persistConfig: async () => {}, telemetryStore: null, epexNowNext: () => null, regenerateSmallMarketAutomationRules: async () => {},
  });
  return { cfg, state, ems, evaluator, masterT, slaveT, advance };
}

test('3: Sungrow (Master und Slave, beide Steuerarten): eigener Rückweg statt 0 W, keine verbotenen Register', async () => {
  for (const controlMode of ['forced', 'external']) {
    const r = sungrowPair(controlMode);
    await r.evaluator.evaluateSchedule();
    assert.equal(r.state.ctrl.sungrowEms.target?.setpointW, 8000, controlMode);
    assert.equal(r.masterT.writes.some((w) => w.address === wire(13051) && w.value === EMS_CMD.CHARGE), true, `${controlMode}: lädt vorher`);
    r.masterT.writes.length = 0;
    r.slaveT.writes.length = 0;
    r.cfg.optimizer.gridChargeWithoutMispel = false;
    r.state.schedule.rules = [];
    for (let i = 0; i < 4; i += 1) {
      r.advance(20_000);
      await r.evaluator.evaluateSchedule();
      await r.ems.tick();
    }
    const all = [...r.masterT.writes, ...r.slaveT.writes];
    assert.equal(r.state.ctrl.sungrowEms.target, null, controlMode);
    assert.equal(all.some((w) => w.address === wire(13051) && w.value === EMS_CMD.CHARGE), false, `${controlMode}: kein Ladebefehl mehr`);
    assert.equal(r.slaveT.writes.some((w) => w.address === wire(13050)), false, `${controlMode}: 13050 nie am Slave`);
    assert.equal(all.some((w) => [wire(13058), wire(13059), wire(33047), wire(33048)].includes(w.address)), false, `${controlMode}: keine Kunden-Register`);
    // Forced bleibt in Modus 2 und regelt ohne Netzladen auf den Standard-Puffer, External geht in Modus 0 (der
    // Wechselrichter macht selbst Eigenverbrauch).
    const modes = r.masterT.writes.filter((w) => w.address === wire(13050)).map((w) => w.value);
    assert.deepEqual(modes, controlMode === 'forced' ? [] : [EMS_MODE.SELF], controlMode);
  }
});

test('3: Sungrow: scheitert der Rückweg am Gerät, holt ihn der Takt des Aktuators nach', async () => {
  const r = sungrowPair('external');
  await r.evaluator.evaluateSchedule();
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  r.state.schedule.rules = [];
  const write = r.masterT.mbWriteSingle.bind(r.masterT);
  let failed = 0;
  r.masterT.mbWriteSingle = async () => { failed += 1; throw new Error('modbus timeout'); };
  r.advance(20_000);
  await r.evaluator.evaluateSchedule();
  assert.ok(failed >= 1);
  const afterFirst = failed;
  await r.evaluator.evaluateSchedule();
  assert.equal(failed, afterFirst, 'kein zweiter Versuch im selben Regeltakt');
  r.masterT.mbWriteSingle = write;
  r.masterT.writes.length = 0;
  for (let i = 0; i < 3; i += 1) { r.advance(20_000); await r.ems.tick(); }
  assert.equal(r.masterT.writes.some((w) => w.address === wire(13050) && w.value === EMS_MODE.SELF), true);
  assert.equal(r.state.ctrl.sungrowEms.target, null);
});

// --- 4: kurzer EOS-Ausfall innerhalb der Plangültigkeit ------------------------------------------------------------

test('4: EOS fällt kurz aus → Regeln, Sollwert und Schreibbefehle bleiben gleich, auch nach einem Neustart mittendrin', async (t) => {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-ausfall-'));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));
  const now = Date.now();
  const gridSetpoints = [{ ts: now - 60_000, endTs: now + 4 * H, lever: 'gridSetpointW', powerW: 12_000, confidence: 0.7, planAction: 'eos_grid_charge' }];
  const schedule = [{ ts: now - 60_000, endTs: now + 4 * H, powerW: 5000 }];
  const slots = [0, 1, 2, 3].map((i) => ({ start: new Date(now + i * Q).toISOString(), end: new Date(now + (i + 1) * Q).toISOString(), ctKwh: 10, powerW: 100, confidence: 0.8 }));
  const r = rig();
  Object.assign(r.cfg.optimizer, { strategy: 'heuristic', primarySource: 'eos', eosProxy: { enabled: true, url: 'http://127.0.0.1:1' }, batteryCapacityWh: 10000, maxChargeW: 3000, maxDischargeW: 3000 });
  r.state.schedule.rules = [];
  let online = true;
  const service = () => createOptimizerService({
    state: r.state, getCfg: () => r.cfg, dataDir, pushLog: () => {},
    forecastService: { forecastVersion: 0, buildForecastResponse: () => ({ meta: {}, price: { resolution: '15min', slots }, pv: { resolution: '15min', slots }, load: { resolution: '15min', slots } }) },
    eosForecastBridge: { push: async () => ({ ok: true, pushed: [], errors: {} }) },
    eosAdapter: {
      pullSchedule: async () => (online ? schedule : null), pullGridSetpoints: async () => (online ? gridSetpoints : null),
      getOptimizationSolution: async () => null, setEmsIntervalSec: async () => ({ ok: true }),
    },
  });
  const runs = async (svc, n) => { for (let i = 0; i < 300 && r.state.optimizer.runCount < n; i += 1) await new Promise((res) => setTimeout(res, 10)); assert.ok(r.state.optimizer.runCount >= n); };
  const plain = () => r.state.schedule.rules.map((rule) => Object.fromEntries(Object.entries(rule).filter(([k]) => !k.startsWith('_'))));

  const first = service();
  await first.start();
  await runs(first, 1);
  await r.tick();
  const before = plain();
  assert.deepEqual(r.writes(), [12000]);

  online = false;
  first.notifyEosRestart();
  await runs(first, 2);
  await first.close();
  assert.deepEqual(plain(), before, 'Ausfall im Betrieb: dieselben Regeln, planAt unverändert');
  assert.equal('_stored' in r.state.schedule.rules[0], false);
  await r.tick();
  assert.equal(r.state.optimizer.eosWaiting, false);

  const second = service(); // Neustart, EOS weiter aus
  await second.start();
  await runs(second, 1);
  await second.close();
  assert.deepEqual(plain(), before);
  await r.tick();
  assert.equal(r.state.optimizer.eosWaiting, false, 'keine Rückfallebene');
  assert.ok(r.writes().every((w) => w === 12000), `nie ein anderer Wert: ${r.writes()}`);
  assert.equal(r.logs.some((l) => ['eos_setpoint_ended', 'optimizer_rules_expired', 'optimizer_rules_purged'].includes(l.event)), false);
});
