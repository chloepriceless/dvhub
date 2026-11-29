// test/plan-regeln-altersgrenze.test.js — abgelegte EOS-Regeln gelten nach einem Neustart nicht länger als ihr Plan
// (29.11.2026).
//
// Fehler vorher: optimizer-rules.json kannte keine Altersgrenze. Nach einem Neustart galt eine 40 h alte EOS-Regel
// wieder, solange ihr Slot lief; für den gemerkten Plan selbst gilt optimizer.eosPlanKeepHours (Standard 12 h).
// Echte Bausteine: echte Ablage, echter Evaluator mit ausgeliefertem Victron-Profil, echter Optimierer-Dienst.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';

import { loadVictronConfig, makeTelemetryState, makeEvaluator, gridSetpointWrites } from './helpers/peak-shaving-harness.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';
import { createOptimizerRuleStore, optimizerRulesPath, readOptimizerRules } from '../services/optimizer/rule-store.js';
import { createOptimizerService, lastEosPlanPath, writeLastEosPlan } from '../services/optimizer/index.js';

const H = 3_600_000;
const Q = 900_000;
// Genau die Werte der Anlage der Auftraggeberin (29.11.2026): Netzladen ist dort freigegeben.
const ANLAGE = Object.freeze({ enabled: true, allowGridDischarge: true, allowGridCharge: true, gridChargeWithoutMispel: true, mispel: { mode: 'none' }, gridStorageOnly: false });

function dirFor(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-regelalter-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  return dir;
}
const chargeSlot = (now, over = {}) => ({ ts: now - 60_000, endTs: now + Q - 60_000, lever: 'gridSetpointW', powerW: 12_000, confidence: 0.7, planAction: 'eos_grid_charge', ...over });
const rulesOf = (slots, { planAt = null, optimizer = 'eos' } = {}) => buildScheduleRules({
  slots, source: 'forecast_optimizer', optimizer, getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }), planAt,
});
// Datei wie vor dem 29.11.2026: Regeln ohne planAt.
const writeOldFile = (file, rules, savedAt) => fs.writeFileSync(file, JSON.stringify({ savedAt: new Date(savedAt).toISOString(), rules: rules.map(({ planAt: _p, ...r }) => r) }));

function evaluatorFor(rules, { optimizer = {}, defaultW = -100 } = {}) {
  const cfg = loadVictronConfig({ schedule: { controlKeepaliveMs: 5000, defaultGridSetpointW: defaultW }, optimizer: { ...ANLAGE, ...optimizer } });
  const state = makeTelemetryState({ soc: 50, loadW: 1000, importW: 1000 });
  state.schedule.config.defaultGridSetpointW = defaultW;
  state.schedule.rules = rules;
  const h = makeEvaluator({ cfg, state });
  return { ...h, cfg, tick: () => h.evaluator.evaluateSchedule(), writes: () => gridSetpointWrites(h.transport) };
}

// --- Einlesen beim Start ----------------------------------------------------------------------------------------

test('40 h alter Plan: Regel kommt nicht zurück, auch wenn die Datei eben erst gespeichert wurde', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(now)], { planAt: now - 40 * H }));
  const dropped = [];
  assert.deepEqual(readOptimizerRules(file, now, { onDrop: (d) => dropped.push(d) }), []);
  assert.deepEqual(dropped, [{ expired: 1, unknown: 0 }]);
});

test('Grenze ist eosPlanKeepHours ab planAt: 12 h Standard, kürzer wirkt, 0 = keine Regel kommt zurück', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  const count = (ageMs, opts) => {
    createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(now)], { planAt: now - ageMs }));
    return readOptimizerRules(file, now, opts).length;
  };
  assert.deepEqual([count(12 * H), count(12 * H + 1)], [1, 0], 'wie keepLastEosPlan: genau 12 h gilt noch');
  assert.deepEqual([count(H, { keepMs: H }), count(H + 1, { keepMs: H })], [1, 0]);
  assert.deepEqual([count(0, { keepMs: 0 }), count(60_000, { keepMs: 0 })], [0, 0]);
});

test('Neustart auf Neustart: erneutes Speichern verjüngt die Regel nicht', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const t0 = Date.now();
  const long = chargeSlot(t0, { endTs: t0 + 48 * H });
  createOptimizerRuleStore({ file, now: () => t0 }).save(rulesOf([long], { planAt: t0 }));
  for (const h of [5, 10]) {
    const back = readOptimizerRules(file, t0 + h * H);
    assert.equal(back.length, 1, `${h} h`);
    back[0].enabled = false; // von Hand abgeschaltet → Datei wird neu geschrieben
    createOptimizerRuleStore({ file, now: () => t0 + h * H }).save(back);
    const raw = JSON.parse(fs.readFileSync(file, 'utf8'));
    assert.equal(raw.rules[0].planAt, t0);
    assert.equal('_stored' in raw.rules[0], false, 'Laufzeit-Marke nie in der Datei');
  }
  assert.equal(readOptimizerRules(file, t0 + 12 * H + 1).length, 0);
});

test('frischer Neustart an der Anlage: Regeln sofort wieder da, Netzladen läuft im ersten Takt', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(now)], { planAt: now - 5 * 60_000 }));
  const back = readOptimizerRules(file, now);
  assert.equal(back[0].planAt, now - 5 * 60_000);
  const r = evaluatorFor(back);
  await r.tick();
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  assert.equal(r.state.schedule.rules.length, 1);
});

test('eingebauter Planer: unverändert ohne Altersgrenze und ohne planAt; ohne Angabe des Planers wie EOS', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  const intern = rulesOf([chargeSlot(now)], { optimizer: 'internal', planAt: now });
  assert.equal('planAt' in intern[0], false);
  createOptimizerRuleStore({ file, now: () => now - 40 * H }).save(intern);
  assert.deepEqual(readOptimizerRules(file, now, { keepMs: 0 }), JSON.parse(JSON.stringify(intern)));
  const { optimizer: _o, ...unknown } = rulesOf([chargeSlot(now)])[0];
  createOptimizerRuleStore({ file }).save([unknown]);
  assert.deepEqual(readOptimizerRules(file, now), []);
});

// --- Alte Dateien ohne planAt: der gemerkte EOS-Plan belegt das Alter --------------------------------------------

test('alte Datei: gilt so lange wie der gemerkte Plan, in dem genau diese Regel steht — sonst nicht', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  const s = chargeSlot(now);
  const gridSetpoints = [
    s,
    { ...chargeSlot(now), ts: s.endTs, endTs: s.endTs + Q, powerW: 3000, closedLoopHold: true, evPlanned: true, planAction: 'eos_grid_hold', peakShavingThresholdW: 9000 },
    { ts: s.endTs + Q, endTs: s.endTs + 2 * Q, lever: 'gridSetpointW', powerW: -5000, batteryShareW: 4000, closedLoopExport: true, confidence: 0.7 },
    { ts: s.endTs + 2 * Q, endTs: s.endTs + 3 * Q, lever: 'dcExportMode', chargeReserveW: 800, targetSocPct: 40, confidence: 0.7 },
  ];
  const rules = rulesOf(gridSetpoints);
  rules[1].enabled = false; // von Hand abgeschaltet: bleibt dieselbe Regel
  writeOldFile(file, rules, now);
  const read = (lastPlan) => readOptimizerRules(file, now, { lastPlan });

  const back = read({ at: now - 60_000, gridSetpoints });
  assert.deepEqual(back.map((r) => [r.value, r.enabled, r.planAt]), [
    [12000, true, now - 60_000], [3000, false, now - 60_000], [-5000, true, now - 60_000], [1, true, now - 60_000],
  ], 'Update-Neustart: der Plan läuft sofort weiter');
  assert.equal(read({ at: now - 11.9 * H, gridSetpoints }).length, 4);
  assert.equal(read({ at: now - 12.1 * H, gridSetpoints }).length, 0, 'Plan zu alt, obwohl eben gespeichert');
  assert.equal(read(null).length, 0, 'kein gemerkter Plan: Alter nicht nachweisbar');
  assert.equal(read({ at: now, gridSetpoints: [] }).length, 0);
  // Anderer Wert oder andere Art der Regel ist eine andere Regel.
  assert.equal(read({ at: now, gridSetpoints: [{ ...s, powerW: 11_000 }] }).length, 0);
  assert.equal(read({ at: now, gridSetpoints: [{ ...s, closedLoopHold: true }] }).length, 0);
});

test('kaputter Zeitstempel in der Datei gilt als nicht nachweisbar, auch wenn der Plan die Regel enthält', (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  const rule = rulesOf([chargeSlot(now)])[0];
  for (const planAt of [null, 'gestern', {}]) {
    fs.writeFileSync(file, JSON.stringify({ rules: [{ ...rule, planAt }] }));
    assert.deepEqual(readOptimizerRules(file, now, { lastPlan: { at: now, gridSetpoints: [chargeSlot(now)] } }), [], JSON.stringify(planAt));
  }
});

// --- Im Betrieb: ohne neuen Optimizer-Lauf (z. B. keine Preise) läuft die Grenze weiter ---------------------------

test('wiederhergestellte Regel läuft 12 h nach dem Plan ab, auch wenn kein Optimizer-Lauf sie ersetzt', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const t0 = Date.now();
  const planAt = t0 - 12 * H + 60_000;
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(t0, { endTs: t0 + 4 * H })], { planAt }));
  const r = evaluatorFor(readOptimizerRules(file, t0));
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  t.mock.timers.enable({ apis: ['Date'], now: t0 + 61_000 });
  const before = r.transport.writes.length;
  await r.tick();
  assert.equal(r.state.schedule.rules.length, 0);
  assert.deepEqual(r.transport.writes.slice(before).map((w) => w.address), [2716], 'nur der Netz-Sollwert (H-8)');
  assert.equal(r.writes().at(-1), -100);
  assert.deepEqual(r.logs.find((l) => l.event === 'optimizer_rules_expired')?.payload, { removed: 1, keepHours: 12 });
  assert.equal(r.logs.some((l) => l.event === 'optimizer_rules_purged'), false);
});

test('auch „100 % Einspeisung“ (dcExportMode) aus einem abgelaufenen Plan gilt nicht mehr', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const t0 = Date.now();
  createOptimizerRuleStore({ file }).save(rulesOf([{ ...chargeSlot(t0, { endTs: t0 + 4 * H }), lever: 'dcExportMode' }], { planAt: t0 - 12 * H + 60_000 }));
  const r = evaluatorFor(readOptimizerRules(file, t0));
  assert.equal(r.state.schedule.rules.length, 1);
  t.mock.timers.enable({ apis: ['Date'], now: t0 + 61_000 });
  await r.tick();
  assert.equal(r.state.schedule.rules.length, 0);
});

test('Codex d6bc28a6 P1: ohne Standard-Sollwert endet mit der Regel auch ihr stehender Sollwert — genau einmal 0 W', async (t) => {
  const t0 = Date.now();
  const kinds = {
    Netzladen: [{ powerW: 12_000 }, 12000],
    Einspeisung: [{ powerW: -5000, planAction: 'eos_grid_export' }, -5000],
    'Akku halten': [{ powerW: 3000, closedLoopHold: true, planAction: 'eos_grid_hold' }, 700],
    '100 % Einspeisung': [{ lever: 'dcExportMode' }, -1820], // 3000 PV − 1000 Last − 100 Puffer − 80 Verlustaufschlag (8 %)
  };
  for (const [name, [over, want]] of Object.entries(kinds)) {
    const file = optimizerRulesPath(dirFor(t));
    createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(t0, { endTs: t0 + 4 * H, ...over })], { planAt: t0 - 12 * H + 30_000 }));
    const r = evaluatorFor(readOptimizerRules(file, t0), { defaultW: null });
    if (over.lever) Object.assign(r.state.victron, { pvTotalW: 3000, pvPowerW: 3000 });
    await r.tick();
    assert.deepEqual(r.writes(), [want], name);
    t.mock.timers.enable({ apis: ['Date'], now: t0 + 31_000 });
    const before = r.transport.writes.length;
    await r.tick();
    await r.tick();
    t.mock.timers.reset();
    assert.deepEqual(r.writes(), [want, 0], `${name}: vorher blieb der Wert stehen`);
    assert.deepEqual(r.transport.writes.slice(before).map((w) => w.address), [2716], `${name}: nur der Netz-Sollwert (H-8)`);
    assert.deepEqual(r.logs.filter((l) => l.event === 'eos_setpoint_ended').map((l) => l.payload.reason), ['eos_plan_expired']);
  }
});

test('Ablauf im Not-Halt: kein Schreibbefehl (H-7)', async (t) => {
  for (const defaultW of [null, -100]) {
    const file = optimizerRulesPath(dirFor(t));
    const t0 = Date.now();
    createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(t0, { endTs: t0 + 4 * H })], { planAt: t0 - 12 * H + 30_000 }));
    const r = evaluatorFor(readOptimizerRules(file, t0), { defaultW });
    await r.tick();
    Object.assign(r.state.ctrl, { discretionaryWritesPaused: true, pausedAt: t0 });
    t.mock.timers.enable({ apis: ['Date'], now: t0 + 31_000 });
    await r.tick();
    await r.tick();
    t.mock.timers.reset();
    assert.deepEqual(r.writes(), [12000], `Standard-Sollwert ${defaultW}`);
  }
});

test('Ablauf nimmt nur den Plan-Sollwert zurück: frischer Plan oder Vorgabe von Hand mit demselben Wert läuft weiter', async (t) => {
  const t0 = Date.now();
  for (const takeover of ['frischer Plan', 'von Hand']) {
    const file = optimizerRulesPath(dirFor(t));
    createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(t0, { endTs: t0 + 4 * H })], { planAt: t0 - 12 * H + 30_000 }));
    const r = evaluatorFor(readOptimizerRules(file, t0), { defaultW: null });
    await r.tick();
    r.state.schedule.rules = takeover === 'frischer Plan' ? rulesOf([chargeSlot(t0, { endTs: t0 + 4 * H })], { planAt: t0 }) : [];
    if (takeover === 'von Hand') r.state.schedule.manualOverride.gridSetpointW = { value: 12000, at: t0, persistent: true };
    await r.tick();
    t.mock.timers.enable({ apis: ['Date'], now: t0 + 31_000 });
    await r.tick();
    t.mock.timers.reset();
    // Der Wechsel der Herkunft schreibt denselben Wert einmal neu; danach kommt keine 0 W.
    assert.deepEqual(r.writes(), [12000, 12000], takeover);
    assert.equal(r.logs.some((l) => l.event === 'eos_setpoint_ended'), false, takeover);
  }
});

test('erneut gesendeter Sollwert (Netzanschluss-Wächter) aus einem abgelaufenen Plan wird abgelehnt und zurückgenommen', async (t) => {
  const t0 = Date.now();
  const stored = { planAt: t0 - 13 * H, _stored: { ageMs: 0, mono: performance.now() } };
  const r = evaluatorFor([], { defaultW: null });
  r.state.schedule.active.gridSetpointW = { value: 12000, source: 'rule:opt-1', at: t0, storedPlan: stored };
  r.state.schedule.lastWrite.gridSetpointW = { value: 12000, source: 'rule:opt-1', at: t0, storedPlan: stored };
  const res = await r.evaluator.applyControlTarget('gridSetpointW', 11000, 'rule:opt-1', { eosGridCharge: true, storedPlan: stored });
  assert.equal(res.error, 'eos_plan_expired');
  assert.deepEqual(r.writes(), [0]);
});

test('zurückgestellte Uhr verlängert nichts: es zählt die monotone Zeit seit dem Start', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const t0 = Date.now();
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(t0, { ts: t0 - 30 * H, endTs: t0 + 30 * H })], { planAt: t0 - 11 * H }));
  const r = evaluatorFor(readOptimizerRules(file, t0));
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  // 2 h Laufzeit vergangen, die Wanduhr steht aber wieder bei t0 − 3 h (Plan scheinbar erst 8 h alt).
  const mono = performance.now();
  t.mock.method(performance, 'now', () => mono + 2 * H);
  t.mock.timers.enable({ apis: ['Date'], now: t0 - 3 * H });
  await r.tick();
  assert.equal(r.state.schedule.rules.length, 0);
});

test('Zukunftszeitstempel: Regel ruht, läuft nach dem Zeitabgleich sofort, verfällt spätestens nach der Haltedauer', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const real = Date.now();
  const planAt = real - 10 * 60_000;
  const boot = real - 50 * 60_000; // Uhr des Boards steht beim Start 40 min vor dem Plan
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(real, { ts: real - 2 * H, endTs: real + 2 * H })], { planAt }));
  const back = readOptimizerRules(file, boot);
  assert.equal(back.length, 1, 'nicht verworfen: nach dem Zeitabgleich sofort wieder gültig');
  const late = structuredClone(back);

  const r = evaluatorFor(back);
  t.mock.timers.enable({ apis: ['Date'], now: boot });
  await r.tick();
  assert.equal(r.writes().includes(12000), false, 'Alter nicht nachweisbar → ruht');
  assert.equal(r.state.schedule.rules.length, 1);
  t.mock.timers.setTime(real);
  await r.tick();
  assert.equal(r.writes().at(-1), 12000);

  // Kommt der Abgleich nie, endet es nach der Haltedauer.
  t.mock.timers.setTime(boot);
  const mono = performance.now();
  t.mock.method(performance, 'now', () => mono + 12 * H + 60_000);
  const l = evaluatorFor(late);
  await l.tick();
  assert.equal(l.state.schedule.rules.length, 0);
});

test('kleine Uhrkorrektur (2 min) ist kein Zukunftszeitstempel', async (t) => {
  const file = optimizerRulesPath(dirFor(t));
  const now = Date.now();
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(now)], { planAt: now + 120_000 }));
  const back = readOptimizerRules(file, now);
  assert.equal(back[0]._stored.ageMs, 0);
  const r = evaluatorFor(back);
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
});

test('eosPlanKeepHours 0: frische Regeln dieses Prozesses laufen weiter, wiederhergestellte enden im nächsten Takt', async (t) => {
  const now = Date.now();
  const fresh = evaluatorFor(rulesOf([chargeSlot(now)], { planAt: now - 60_000 }), { optimizer: { eosPlanKeepHours: 0 } });
  await fresh.tick();
  assert.deepEqual(fresh.writes(), [12000]);

  const file = optimizerRulesPath(dirFor(t));
  createOptimizerRuleStore({ file }).save(rulesOf([chargeSlot(now)], { planAt: now - 60_000 }));
  const restored = evaluatorFor(readOptimizerRules(file, now));
  await restored.tick();
  restored.cfg.optimizer.eosPlanKeepHours = 0;
  await restored.tick();
  assert.deepEqual(restored.writes(), [12000, -100]);
});

// --- Optimierer-Dienst: planAt ist der Zeitpunkt des Plans, nicht des Laufs ---------------------------------------

async function runService(t, { fresh = false, planAgeH = 5, primarySource = 'eos', prepare = () => {} } = {}) {
  const dataDir = dirFor(t);
  const now = Date.now();
  const gridSetpoints = [chargeSlot(now, { endTs: now + 4 * H })];
  const schedule = [{ ts: now - 60_000, endTs: now + 4 * H, powerW: 5000 }];
  const at = now - planAgeH * H;
  writeLastEosPlan(lastEosPlanPath(dataDir), { schedule, gridSetpoints, at });
  const cfg = {
    schedule: { timezone: 'Europe/Berlin' },
    optimizer: {
      ...ANLAGE, strategy: 'heuristic', primarySource, eosProxy: { enabled: true, url: 'http://127.0.0.1:1' },
      batteryCapacityWh: 10000, maxChargeW: 3000, maxDischargeW: 3000, tariff: { type: 'dynamic' },
    },
  };
  const slots = [0, 1, 2, 3].map((i) => ({ start: new Date(now + i * Q).toISOString(), end: new Date(now + (i + 1) * Q).toISOString(), ctKwh: 10, powerW: 100, confidence: 0.8 }));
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
  prepare();
  await svc.start();
  for (let i = 0; i < 200 && !state.optimizer.lastRunAt && !state.optimizer.error; i += 1) await new Promise((r) => setTimeout(r, 10));
  await svc.close();
  assert.equal(state.optimizer.error ?? null, null);
  return { state, at, now };
}

test('frischer EOS-Plan: planAt = Abruf, keine Marke „aus der Datei“', async (t) => {
  const { state, now } = await runService(t, { fresh: true });
  const [rule] = state.schedule.rules;
  assert.ok(rule.planAt >= now && rule.planAt <= Date.now());
  assert.equal('_stored' in rule, false);
});

test('behaltener Plan aus der Datei: planAt bleibt der alte Zeitpunkt, Regeln werden je Takt geprüft', async (t) => {
  const { state, at } = await runService(t);
  const [rule] = state.schedule.rules;
  assert.equal(rule.planAt, at, 'nicht der Zeitpunkt des Laufs');
  assert.ok(Math.abs(rule._stored.ageMs - 5 * H) < 60_000);
  // Danach gibt es keinen Lauf mehr (keine Preise): 7 h später ist der Plan abgelaufen.
  const r = evaluatorFor(state.schedule.rules);
  await r.tick();
  assert.deepEqual(r.writes(), [12000]);
  t.mock.timers.enable({ apis: ['Date'], now: at + 12 * H + 1 });
  r.state.schedule.rules[0].slotEndTs = at + 24 * H;
  await r.tick();
  assert.equal(r.state.schedule.rules.length, 0);
});

test('Plan aus der Datei: läuft er nach der monotonen Uhr ab, wartet DVhub auf EOS, auch bei zurückgestellter Uhr', async (t) => {
  const { state } = await runService(t, {
    prepare: () => { const mono = performance.now(); t.mock.method(performance, 'now', () => mono + 8 * H); },
  });
  assert.equal(state.optimizer.eosWaiting, true, 'Rückfallebene (Kleine Börsenautomatik) wie bei jedem abgelaufenen Plan');
  assert.equal(state.schedule.rules.length, 0);
});
