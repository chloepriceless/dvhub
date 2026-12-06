// test/eos-netzladen-freigabe.test.js — EOS-Netzladen: an der Ausführung dieselbe Freigabe wie beim Planen (29.11.2026).
//
// Fehler vorher: Der Plan-Abruf prüfte isGridChargeLicensed (Schalter UND MiSpeL-Option, „Nur Netzspeicher“ oder
// bewusst ohne). Die Ausführung prüfte nur allowGridCharge. Fiel die MiSpeL-Freigabe weg, lud eine bestehende
// EOS-Regel mit voller Leistung weiter, auch aus dem behaltenen Plan, über den §14a-Deckel, den erneut gesendeten
// Sollwert des Netzanschluss-Wächters und den im Sungrow-Aktuator gemerkten Sollwert.
//
// Echte Bausteine: ausgelieferte Herstellerprofile, echter Evaluator, echter Wächter, echter Optimierer-Dienst,
// echter Sungrow-Aktuator. Ausgewertet wird, was auf dem Draht landet (Modbus-Attrappe).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { loadVictronConfig, makeTelemetryState, makeEvaluator, gridSetpointWrites } from './helpers/peak-shaving-harness.js';
import { loadSungrowConfig, mockSungrow, sungrowDevice, sungrowImage } from './helpers/sungrow-fixture.js';
import { createScheduleEvaluator } from '../schedule-eval.js';
import { createGridConnectionGuard } from '../services/grid-connection/index.js';
import { createSungrowEms } from '../services/inverter/sungrow.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';
import { createOptimizerService, lastEosPlanPath, writeLastEosPlan } from '../services/optimizer/index.js';

const Q = 900_000;
// Genau die Werte der Anlage der Auftraggeberin (29.11.2026).
const ANLAGE = Object.freeze({ allowGridCharge: true, gridChargeWithoutMispel: true, mispel: { mode: 'none' }, gridStorageOnly: false });
const FREIGABEN = {
  'Anlage (bewusst ohne MiSpeL)': ANLAGE,
  Pauschaloption: { allowGridCharge: true, mispel: { mode: 'pauschal' } },
  Abgrenzungsoption: { allowGridCharge: true, mispel: { mode: 'abgrenzung' } },
  'Nur Netzspeicher': { allowGridCharge: true, gridStorageOnly: true },
};
const OHNE = Object.freeze({ allowGridCharge: true, gridChargeWithoutMispel: false, mispel: { mode: 'none' }, gridStorageOnly: false });

function planRule(cfg, { powerW = 12_000, optimizer = 'eos', ...slot } = {}) {
  const now = Date.now();
  return buildScheduleRules({
    slots: [{ ts: now - 60_000, endTs: now + Q - 60_000, lever: 'gridSetpointW', powerW, confidence: 0.7, planAction: 'eos_grid_charge', ...slot }],
    source: 'forecast_optimizer', optimizer, getCfg: () => cfg,
  });
}

function rig(optimizer, { defaultW = null, rules, extraCtx, schedule = {}, telemetry, transport, ...persisted } = {}) {
  const cfg = loadVictronConfig({
    ...persisted,
    schedule: { controlKeepaliveMs: 5000, defaultGridSetpointW: defaultW, ...schedule },
    optimizer: { enabled: true, allowGridDischarge: true, ...optimizer },
  });
  const state = makeTelemetryState({ soc: 50, loadW: 1000, importW: 1000, ...telemetry });
  state.schedule.config.defaultGridSetpointW = defaultW;
  state.schedule.rules = rules ? rules(cfg) : planRule(cfg);
  const h = makeEvaluator({ cfg, state, extraCtx, ...(transport ? { transport } : {}) });
  return { ...h, tick: () => h.evaluator.evaluateSchedule(), writes: () => gridSetpointWrites(h.transport) };
}

// --- Ausführung bestehender Regeln -----------------------------------------------------------------------------

for (const [name, optimizer] of Object.entries(FREIGABEN)) {
  test(`gültige Freigabe (${name}): bestehende EOS-Regel lädt unverändert weiter, Takt für Takt`, async () => {
    const r = rig(optimizer, { defaultW: -100 });
    await r.tick();
    await r.tick();
    assert.deepEqual(r.writes(), [12000]);
    assert.equal(r.state.schedule.rules.length, 1);
    assert.equal(r.state.schedule.active.gridSetpointW.value, 12000);
    assert.equal(r.logs.some((l) => l.event === 'optimizer_rules_purged' || l.event === 'control_write_rejected'), false);
  });
}

test('keine MiSpeL-Freigabe: bestehende EOS-Regel wird nicht ausgeführt und entfernt', async () => {
  const r = rig(OHNE);
  await r.tick();
  assert.deepEqual(r.writes(), [], 'vorher: 12000 W');
  assert.equal(r.state.schedule.rules.length, 0);
  assert.deepEqual(r.logs.find((l) => l.event === 'optimizer_rules_purged')?.payload, { removed: 1, reason: 'grid_charge_not_released' });
});

test('Plan-Regel ohne Angabe des Planers zählt als EOS (strengere Freigabe)', async () => {
  const ohnePlaner = (cfg) => planRule(cfg).map(({ optimizer: _o, ...rest }) => rest);
  const aus = rig(OHNE, { rules: ohnePlaner });
  await aus.tick();
  assert.deepEqual(aus.writes(), []);
  const an = rig(ANLAGE, { rules: ohnePlaner });
  await an.tick();
  assert.deepEqual(an.writes(), [12000]);
});

// --- Freigabe während einer laufenden Netzladung entzogen ------------------------------------------------------

test('gridChargeWithoutMispel während der Netzladung aus → nächster Takt schreibt den Standard-Sollwert', async () => {
  const r = rig(ANLAGE, { defaultW: -100 });
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  const before = r.transport.writes.length;
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  await r.tick();
  assert.deepEqual(r.writes(), [12000, -100]);
  assert.equal(r.state.schedule.active.gridSetpointW.source, 'default');
  // Nur der Netz-Sollwert: kein Min-SoC, kein Ladestrom, keine Entladegrenze (H-8).
  assert.deepEqual(r.transport.writes.slice(before).map((w) => w.address), [2716]);
});

test('Freigabe entzogen ohne Standard-Sollwert → genau einmal 0 W, danach wie ohne Regel (kein Write)', async () => {
  const r = rig(ANLAGE, { defaultW: null });
  await r.tick();
  const before = r.transport.writes.length;
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  await r.tick();
  await r.tick();
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 0], 'vorher blieb ein dauerhafter Sollwert (2700, MQTT) auf 12 kW stehen');
  assert.deepEqual(r.transport.writes.slice(before).map((w) => w.address), [2716]);
  assert.deepEqual(r.logs.filter((l) => l.event === 'eos_setpoint_ended').map((l) => l.payload.reason), ['eos_grid_charge_revoked']);
});

test('Rücknahme scheitert am Gerät → nächster Takt versucht sie erneut', async () => {
  const r = rig(ANLAGE, { defaultW: null });
  await r.tick();
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  const write = r.transport.mbWriteMultiple;
  r.transport.mbWriteMultiple = async () => { throw new Error('timeout'); };
  await r.tick();
  r.transport.mbWriteMultiple = write;
  assert.deepEqual(r.writes(), [12000]);
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 0]);
});

test('Not-Halt: Entzug der Freigabe löst keinen Schreibbefehl aus (H-7)', async () => {
  for (const defaultW of [null, -100]) {
    const r = rig(ANLAGE, { defaultW });
    await r.tick();
    r.state.ctrl.discretionaryWritesPaused = true;
    r.state.ctrl.pausedAt = Date.now();
    r.cfg.optimizer.gridChargeWithoutMispel = false;
    await r.tick();
    await r.tick();
    assert.deepEqual(r.writes(), [12000], `Standard-Sollwert ${defaultW}`);
  }
});

test('Codex cda7061f P2: Rücknahme überschreibt keine Vorgabe von Hand, die gerade geschrieben wird', async () => {
  const r = rig(ANLAGE, { defaultW: null });
  await r.tick();
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  let release;
  const gate = new Promise((res) => { release = res; });
  const write = r.transport.mbWriteMultiple.bind(r.transport);
  r.transport.mbWriteMultiple = async (a) => { await gate; return write(a); };
  const hand = r.evaluator.applyControlTarget('gridSetpointW', 4500, 'api_manual_write');
  const eos = r.evaluator.applyControlTarget('gridSetpointW', 6000, 'eos_optimization');
  await new Promise((res) => setImmediate(res));
  release();
  assert.equal((await hand).ok, true);
  assert.equal((await eos).error, 'grid_charge_not_allowed');
  assert.deepEqual(r.writes(), [12000, 4500], 'vorher: 4500 W, danach 0 W');
});

test('Codex cda7061f P2: scheitert die gleichzeitige Vorgabe, nimmt der nächste Takt das Netzladen zurück', async () => {
  const r = rig(ANLAGE, { defaultW: null });
  await r.tick();
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  const write = r.transport.mbWriteMultiple;
  r.transport.mbWriteMultiple = async () => { await new Promise((res) => setImmediate(res)); throw new Error('timeout'); };
  const [hand, eos] = await Promise.all([
    r.evaluator.applyControlTarget('gridSetpointW', 4500, 'api_manual_write'),
    r.evaluator.applyControlTarget('gridSetpointW', 6000, 'eos_optimization'),
  ]);
  assert.deepEqual([hand.ok, eos.ok], [false, false]);
  r.transport.mbWriteMultiple = write;
  await r.tick();
  assert.deepEqual(r.writes(), [12000, 0]);
});

test('Entzug beendet nur EOS-Netzladen: eine Vorgabe von Hand mit demselben Wert läuft weiter', async () => {
  const r = rig(ANLAGE, { defaultW: -100 });
  await r.tick();
  r.state.schedule.rules = [];
  r.state.schedule.manualOverride.gridSetpointW = { value: 12000, at: Date.now(), persistent: true };
  await r.tick();
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  await r.tick();
  // Der Wechsel EOS → von Hand schreibt denselben Wert einmal neu (nur ein selbst geschriebener Wert endet mit dem Plan).
  assert.deepEqual(r.writes(), [12000, 12000]);
  assert.equal(r.state.schedule.active.gridSetpointW.source, 'manual_override_persistent');
});

// --- Unverändert: andere Quellen, „Akku halten“, Netzstrom-Sperre, §14a -----------------------------------------

test('„Akku halten“ braucht keine Netzlade-Freigabe', async () => {
  const r = rig({ allowGridCharge: false, eosGridHoldMarginW: 300 }, {
    rules: (cfg) => planRule(cfg, { powerW: 3000, closedLoopHold: true, planAction: 'eos_grid_hold' }),
    telemetry: { loadW: 2000, importW: 0 },
  });
  await r.tick();
  assert.deepEqual(r.writes(), [1700], 'Last 2000 − 300 Puffer');
});

test('eingebauter Planer, Regel von Hand und Vorgabe von Hand: wie bisher nur „Netzladen erlaubt“', async () => {
  const intern = rig(OHNE, { rules: (cfg) => planRule(cfg, { powerW: 5000, optimizer: 'internal' }) });
  await intern.tick();
  assert.deepEqual(intern.writes(), [5000]);

  const hand = rig(OHNE, { rules: () => [{ id: 'hand', enabled: true, start: '00:00', end: '23:59', target: 'gridSetpointW', value: 4000 }] });
  const res = await hand.evaluator.applyControlTarget('gridSetpointW', 4000, 'rule:hand');
  assert.equal(res.ok, true);
  const api = await hand.evaluator.applyControlTarget('gridSetpointW', 4500, 'api_manual_write');
  assert.equal(api.ok, true);
  const emhass = await hand.evaluator.applyControlTarget('gridSetpointW', 4600, 'emhass_optimization');
  assert.equal(emhass.ok, true);
  assert.deepEqual(hand.writes(), [4000, 4500, 4600]);
});

test('Netzstrom-Sperre im Akku setzt weder EOS-Netzladen noch „Akku halten“ aus', async () => {
  const gridShare = { isLocked: () => true };
  const laden = rig(ANLAGE, { extraCtx: { gridShare } });
  await laden.tick();
  assert.deepEqual(laden.writes(), [12000]);
  const halten = rig(ANLAGE, {
    extraCtx: { gridShare }, telemetry: { loadW: 2000, importW: 0 },
    rules: (cfg) => planRule(cfg, { powerW: 3000, closedLoopHold: true, planAction: 'eos_grid_hold' }),
  });
  await halten.tick();
  assert.deepEqual(halten.writes(), [1700]);
});

test('§14a: mit Freigabe bleibt der Deckel beim Speicher-Anteil, ohne Freigabe lädt nichts', async () => {
  for (const [optimizer, want] of [[ANLAGE, [4200]], [OHNE, []]]) {
    const r = rig(optimizer);
    r.state.p14a = { active: true, limitW: 8000, source: 'eebus' };
    r.state.ctrl.p14aBatteryGridW = 4200;
    await r.tick();
    assert.deepEqual(r.writes(), want);
  }
});

// --- POST /api/integration/eos/apply ---------------------------------------------------------------------------

test('eos/apply: positiver Sollwert braucht dieselbe Freigabe, negativer und 0 nicht', async () => {
  const aus = rig(OHNE, { rules: () => [] });
  const res = await aus.evaluator.applyControlTarget('gridSetpointW', 6000, 'eos_optimization');
  assert.equal(res.error, 'grid_charge_not_allowed', 'vorher: 6000 W geschrieben');
  assert.equal((await aus.evaluator.applyControlTarget('gridSetpointW', -3000, 'eos_optimization')).ok, true);
  assert.deepEqual(aus.writes(), [-3000]);

  const an = rig(ANLAGE, { rules: () => [] });
  assert.equal((await an.evaluator.applyControlTarget('gridSetpointW', 6000, 'eos_optimization')).ok, true);
  assert.deepEqual(an.writes(), [6000]);
});

// --- Gemerkter Sollwert 1: der Netzanschluss-Wächter sendet ihn erneut ------------------------------------------

async function reassert({ optimizer, entzug }) {
  const r = rig(optimizer, { defaultW: -100, gridConnection: { limitKw: 29 }, telemetry: { importW: 20000 }, rules: (cfg) => planRule(cfg, { powerW: 34_400 }) });
  const guardCtx = { getCfg: () => r.cfg, state: r.state, pushLog: () => {} };
  const guard = createGridConnectionGuard(guardCtx);
  const h = makeEvaluator({ cfg: r.cfg, state: r.state, extraCtx: { gridConnection: guard } });
  guardCtx.applyControlTarget = h.evaluator.applyControlTarget;
  await h.evaluator.evaluateSchedule();
  assert.deepEqual(gridSetpointWrites(h.transport), [28000]);
  if (entzug) r.cfg.optimizer.gridChargeWithoutMispel = false;
  // Regel ist im Plan schon ersetzt — der gemerkte Sollwert muss seine Herkunft selbst tragen.
  r.state.schedule.rules = [];
  r.state.meter.ok = false; // Fail-safe: Decke sinkt auf 27 000 W, der Wächter schickt den gemerkten Sollwert neu
  guard.tick();
  guard.tick();
  for (let i = 0; i < 10; i += 1) await new Promise((res) => setImmediate(res));
  return gridSetpointWrites(h.transport);
}

test('Netzanschluss-Wächter: mit Freigabe sendet er das EOS-Netzladen wie bisher mit der neuen Decke', async () => {
  assert.deepEqual(await reassert({ optimizer: ANLAGE, entzug: false }), [28000, 27000]);
});

test('Netzanschluss-Wächter: Freigabe entzogen → kein erneutes Netzladen, sofort Rücknahme', async () => {
  // 0 W geht durch dieselben Tore; der Einspeise-Puffer (Standard-Sollwert −100 W) macht daraus wie immer −100 W.
  assert.deepEqual(await reassert({ optimizer: ANLAGE, entzug: true }), [28000, -100], 'vorher: erneut 27 000 W');
});

// --- Gemerkter Sollwert 2: Sungrow-Aktuator ---------------------------------------------------------------------

function sungrowRig(optimizer, { p14a = null } = {}) {
  const cfg = loadSungrowConfig({
    gridPositiveMeans: 'grid_import', sungrow: { controlMode: 'forced' },
    optimizer: { enabled: true, allowGridDischarge: true, ...optimizer },
  });
  const transport = mockSungrow(sungrowImage());
  const now = Date.now();
  const state = {
    victron: {
      soc: 60, batteryPowerW: 0, pvPowerW: 0, pvTotalW: 0, selfConsumptionW: 2000, errors: {},
      fieldUpdatedAt: { soc: now, batteryPowerW: now, pvPowerW: now, pvTotalW: now, selfConsumptionW: now },
      device: sungrowDevice(),
    },
    meter: { ok: true, updatedAt: now, grid_total_w: 0 },
    schedule: { rules: planRule(cfg, { powerW: 5000 }), active: {}, lastWrite: {}, manualOverride: {}, config: {}, lastEvalAt: 0 },
    ctrl: {},
  };
  if (p14a) { state.p14a = { active: true, limitW: 8000, source: 'eebus' }; state.ctrl.p14aBatteryGridW = p14a; }
  const calls = [];
  const ctx = {
    state, getCfg: () => cfg, transport, pushLog: () => {}, telemetrySafeWrite: () => {}, persistConfig: async () => {},
    telemetryStore: null, epexNowNext: () => null, regenerateSmallMarketAutomationRules: async () => {},
  };
  const real = createSungrowEms({ state, getCfg: () => cfg, transport, pushLog: () => {} });
  ctx.sungrowEms = { ...real, applySetpoint: (v, s, opts) => { calls.push({ v, s, noGridCharge: opts.noGridCharge }); return real.applySetpoint(v, s, opts); } };
  return { cfg, state, transport, calls, ems: real, evaluator: createScheduleEvaluator(ctx) };
}

test('Sungrow: mit Freigabe geht der Netzlade-Sollwert unverändert an den Aktuator', async () => {
  const r = sungrowRig(ANLAGE);
  await r.evaluator.evaluateSchedule();
  assert.deepEqual(r.calls.map(({ v, noGridCharge }) => [v, noGridCharge]), [[5000, false]]);
  assert.equal(r.state.ctrl.sungrowEms.decision.command, 'charge');
});

test('Sungrow: ohne Freigabe höchstens die Hauslast und keine Netzladung — auch über den §14a-Deckel', async () => {
  const r = sungrowRig(OHNE);
  await r.evaluator.evaluateSchedule();
  assert.deepEqual(r.calls.map(({ v, noGridCharge }) => [v, noGridCharge]), [[1700, true]], 'vorher: 5000 W mit Netzladen');
  const p = sungrowRig(OHNE, { p14a: 4200 });
  await p.evaluator.evaluateSchedule();
  assert.deepEqual(p.calls, [{ v: 1700, s: 'paragraph14a_limit', noGridCharge: true }], 'vorher: 4200 W mit Netzladen');
});

test('Sungrow: Freigabe entzogen → schon der nächste Nachführtakt des Aktuators lädt nicht mehr aus dem Netz', async () => {
  let mono = 1_000_000;
  const cfg = loadSungrowConfig({
    gridPositiveMeans: 'grid_import', sungrow: { controlMode: 'forced' }, optimizer: { enabled: true, ...ANLAGE },
  });
  const state = {
    victron: { soc: 60, batteryPowerW: 0, pvPowerW: 0, selfConsumptionW: 2000, errors: {}, fieldUpdatedAt: {}, device: sungrowDevice() },
    meter: { ok: true, updatedAt: 0, grid_total_w: 0 }, ctrl: {},
  };
  const now = () => mono;
  const fresh = () => { for (const f of ['soc', 'batteryPowerW', 'pvPowerW', 'selfConsumptionW']) state.victron.fieldUpdatedAt[f] = mono; state.meter.updatedAt = mono; };
  for (const [eosGridCharge, want] of [[true, false], [false, true]]) {
    cfg.optimizer.gridChargeWithoutMispel = true;
    fresh();
    const ems = createSungrowEms({ state, getCfg: () => cfg, transport: mockSungrow(sungrowImage()), pushLog: () => {}, now });
    await ems.applySetpoint(5000, 'rule:opt-1', { eosGridCharge });
    assert.equal(state.ctrl.sungrowEms.decision.command, 'charge', 'mit Freigabe lädt er');
    cfg.optimizer.gridChargeWithoutMispel = false;
    mono += 20_000;
    fresh();
    await ems.tick();
    assert.equal(state.ctrl.sungrowEms.decision.command === 'charge', want,
      eosGridCharge ? 'EOS-Sollwert: kein Netzladen mehr' : 'andere Quelle: unverändert');
  }
});

test('Sungrow: Freigabe entzogen, kein neuer Sollwert → der Aktuator vergisst den gemerkten, genau einmal', async () => {
  const r = sungrowRig(ANLAGE);
  r.state.schedule.config.defaultGridSetpointW = null;
  await r.evaluator.evaluateSchedule();
  assert.equal(r.state.ctrl.sungrowEms.target.setpointW, 5000);
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  r.state.schedule.rules = [];
  await r.evaluator.evaluateSchedule();
  assert.equal(r.state.ctrl.sungrowEms.target, null);
  assert.equal(r.state.schedule.active.gridSetpointW.eosGridCharge, undefined);
  assert.equal(r.calls.length, 1, 'kein Ersatz-Sollwert');
});

test('Codex cda7061f P2, Sungrow: von Hand derselbe Wert → der Aktuator prüft sofort die Freigabe der neuen Quelle', async () => {
  const r = sungrowRig(ANLAGE);
  await r.evaluator.evaluateSchedule();
  // Vorgabe von Hand mit demselben Wert, noch vor dem 30-s-Keepalive.
  await r.evaluator.applyControlTarget('gridSetpointW', 5000, 'api_manual_write');
  r.cfg.optimizer.gridChargeWithoutMispel = false;
  assert.equal(r.calls.length, 2, 'vorher: Aktuator erfuhr nichts vom Wechsel');
  assert.deepEqual([r.calls[1].s, r.state.schedule.lastWrite.gridSetpointW.source], ['api_manual_write', 'api_manual_write']);
  const charge = () => r.state.ctrl.sungrowEms.target.source;
  assert.equal(charge(), 'api_manual_write');
  // Dieselbe Quelle noch einmal: wieder „unverändert“, kein weiterer Aufruf.
  const same = await r.evaluator.applyControlTarget('gridSetpointW', 5000, 'api_manual_write');
  assert.equal(same.reason, 'unchanged');
  assert.equal(r.calls.length, 2);
  // Umgekehrt: übernimmt EOS denselben Wert, gilt die strengere Freigabe sofort wieder.
  r.cfg.optimizer.gridChargeWithoutMispel = true;
  await r.evaluator.evaluateSchedule();
  assert.equal(r.calls.length, 3);
  assert.equal(charge(), r.state.schedule.active.gridSetpointW.source);
});

// --- Planung: behaltener EOS-Plan (auch nach einem Neustart aus der Datei) ---------------------------------------

function optimizerRig(optimizer, { fresh = null } = {}) {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-netzladen-'));
  const now = Date.now();
  const s0 = Math.floor(now / Q) * Q;
  const slot = (i, extra) => ({ ts: s0 + i * Q, endTs: s0 + (i + 1) * Q, lever: 'gridSetpointW', confidence: 0.7, ...extra });
  const gridSetpoints = [
    slot(0, { powerW: 12_000, planAction: 'eos_grid_charge' }),
    slot(1, { powerW: 3000, closedLoopHold: true, planAction: 'eos_grid_hold' }),
    slot(2, { powerW: -5000, closedLoopExport: true, batteryShareW: 5000, planAction: 'eos_grid_export' }),
    { ...slot(3, { planAction: 'eos_pv_export' }), lever: 'dcExportMode' },
  ];
  const schedule = gridSetpoints.map((s) => ({ ts: s.ts, endTs: s.endTs, powerW: 0 }));
  writeLastEosPlan(lastEosPlanPath(dataDir), { schedule, gridSetpoints, at: now - 60_000 });
  const cfg = {
    schedule: { timezone: 'Europe/Berlin' },
    optimizer: {
      enabled: true, strategy: 'heuristic', primarySource: 'eos', eosProxy: { enabled: true, url: 'http://127.0.0.1:1' },
      batteryCapacityWh: 10000, maxChargeW: 3000, maxDischargeW: 3000, allowGridDischarge: true, tariff: { type: 'dynamic' }, ...optimizer,
    },
  };
  const slots = [0, 1, 2, 3].map((i) => ({ start: new Date(s0 + i * Q).toISOString(), end: new Date(s0 + (i + 1) * Q).toISOString(), ctKwh: 10, powerW: 100, confidence: 0.8 }));
  const state = { victron: { soc: 50 }, schedule: { rules: [], config: {} }, forecast: {}, log: [] };
  const svc = createOptimizerService({
    state, getCfg: () => cfg, dataDir, pushLog: () => {},
    forecastService: { forecastVersion: 0, buildForecastResponse: () => ({ meta: {}, price: { resolution: '15min', slots }, pv: { resolution: '15min', slots }, load: { resolution: '15min', slots } }) },
    eosForecastBridge: { push: async () => ({ ok: true, pushed: [], errors: {} }) },
    eosAdapter: {
      pullSchedule: async () => (fresh ? schedule : null), pullGridSetpoints: async () => (fresh ? gridSetpoints : null),
      getOptimizationSolution: async () => null, setEmsIntervalSec: async () => ({ ok: true }),
    },
  });
  return {
    state, cfg, dataDir,
    async run() { await svc.start(); for (let i = 0; i < 200 && !state.optimizer.lastRunAt; i += 1) await new Promise((r) => setTimeout(r, 10)); await svc.close(); },
    cleanup: () => fs.rmSync(dataDir, { recursive: true, force: true }),
  };
}

test('behaltener Plan aus der Datei: Netzlade-Slots nur mit Freigabe, Halten und Einspeisung bleiben', async () => {
  for (const [optimizer, want] of [[ANLAGE, [12000, 3000, -5000, 1]], [OHNE, [3000, -5000, 1]]]) {
    const r = optimizerRig(optimizer);
    try {
      await r.run();
      assert.equal(r.state.optimizer.source, 'eos');
      assert.deepEqual(r.state.schedule.rules.map((x) => x.value), want);
      // Der gemerkte Plan bleibt vollständig: kommt die Freigabe zurück, gelten seine Netzlade-Slots wieder.
      const saved = JSON.parse(fs.readFileSync(lastEosPlanPath(r.dataDir), 'utf8'));
      assert.equal(saved.gridSetpoints.length, 4);
    } finally { r.cleanup(); }
  }
});
