// test/eos-ohmrakel-execution.test.js -- Was DVhub beim Ausführen eines
// OHMRAKEL42-Plans tut, wenn am Netzanschluss mehr anliegt, als erlaubt ist.
//
// OHM bestraft die Netzgrenze nur und liefert keine Schwelle für „Akku halten“.
// Diese Tests BESCHREIBEN das vorhandene Verhalten (an der Steuerung ist nichts
// geändert): echtes Victron-Profil, echter Schedule-Evaluator, echter Wächter.
// Geprüft wird, welchen Netz-Sollwert DVhub schreibt. Wie das Gerät ihn
// umsetzt, steht in gridAndBattery() und ist ein MODELL, kein Gerätetest:
// Victron hält den Sollwert als Bezug am Zähler, der Akku gleicht den Rest aus,
// lädt nur bis 24 kW und entlädt höchstens 24 kW über dem Mindest-SoC.
import test from 'node:test';
import assert from 'node:assert/strict';
import { loadVictronConfig, makeTelemetryState, makeEvaluator, gridSetpointWrites } from './helpers/peak-shaving-harness.js';
import { createGridConnectionGuard } from '../services/grid-connection/index.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';
import { createEosEvccBridge } from '../services/optimizer/eos-evcc-bridge.js';
import { createEvccAdapter } from '../services/wallbox/adapters.js';

const AC_W = 24_000;
const gridAndBattery = (setpointW, loadW) => {
  const batteryW = Math.max(-AC_W, Math.min(AC_W, setpointW - loadW)); // + laden, − entladen
  return { gridW: loadW + batteryW, batteryW };
};

function rig({ loadW, slot, gridConnection = { limitKw: 29 } }) {
  const cfg = loadVictronConfig({
    ...(gridConnection ? { gridConnection } : {}),
    // EOS-Netzladen braucht an der Ausführung auch MiSpeL (fix/eos-netzladen-freigabe).
    optimizer: { enabled: true, allowGridCharge: true, mispel: { mode: 'pauschal' }, allowGridDischarge: true, eosGridHoldEnabled: true },
  });
  const state = makeTelemetryState({ soc: 60, loadW, importW: loadW });
  state.victron.fieldUpdatedAt.pvTotalW = Date.now();
  const now = Date.now();
  state.schedule.rules = buildScheduleRules({
    // So liefert der Adapter OHM-Slots: ohne peakShavingThresholdW.
    slots: [{ ts: now - 60_000, endTs: now + 840_000, lever: 'gridSetpointW', confidence: 0.7, ...slot }],
    source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => cfg,
  });
  assert.ok(state.schedule.rules.length && state.schedule.rules.every((r) => r.peakShavingThresholdW === undefined));
  const guard = createGridConnectionGuard({ getCfg: () => cfg, state, pushLog: () => {} });
  return { state, ...makeEvaluator({ cfg, state, extraCtx: { gridConnection: guard, batteryAssist: guard.batteryAssist } }) };
}
const written = async (opts) => {
  const r = rig(opts);
  await r.evaluator.evaluateSchedule();
  return { ...r, setpointW: gridSetpointWrites(r.transport).at(-1) };
};
const HOLD = { planAction: 'eos_grid_hold', powerW: 20_000, closedLoopHold: true, evPlanned: false };
const CHARGE = { planAction: 'eos_grid_charge', powerW: 27_500 };

test('Akku halten, 35 kW Last, keine Schwelle im Plan: DVhub schreibt 28 kW — im Modell 28 kW Netz, 7 kW Akku', async () => {
  const r = await written({ loadW: 35_000, slot: HOLD });
  assert.equal(r.setpointW, 28_000);
  assert.deepEqual(gridAndBattery(r.setpointW, 35_000), { gridW: 28_000, batteryW: -7_000 });
});

test('Akku halten unter der Grenze: Bezug folgt der Last minus 300 W, der Akku wird praktisch nicht genutzt', async () => {
  const r = await written({ loadW: 20_000, slot: HOLD });
  assert.equal(r.setpointW, 19_700);
  assert.equal(gridAndBattery(r.setpointW, 20_000).batteryW, -300);
});

test('Akku halten, 60 kW Last: der Akku hilft nur bis 24 kW, der Rest kommt aus dem Netz', async () => {
  const r = await written({ loadW: 60_000, slot: HOLD });
  assert.equal(r.setpointW, 28_000);
  assert.deepEqual(gridAndBattery(r.setpointW, 60_000), { gridW: 36_000, batteryW: -24_000 });
});

test('Netzladen: Haus, E-Auto und Laden zusammen bleiben bei 28 kW, das Laden weicht', async () => {
  // Last = Haus + E-Auto, geplant ist mehr Bezug, als der Anschluss erlaubt.
  for (const [loadW, batteryW] of [[4_000, 24_000], [10_000, 18_000], [21_000, 7_000], [28_000, 0]]) {
    const r = await written({ loadW, slot: { ...CHARGE, powerW: 24_000 + loadW } });
    assert.equal(r.setpointW, 28_000, `Last ${loadW}`);
    assert.deepEqual(gridAndBattery(r.setpointW, loadW), { gridW: 28_000, batteryW }, `Last ${loadW}`);
  }
});

test('Netzladen unter der Grenze: kommt ungeplante Last dazu, bleibt der Bezug am Sollwert', async () => {
  const r = await written({ loadW: 12_000, slot: CHARGE }); // geplant: 24 kW Laden + 3,5 kW Last
  assert.equal(r.setpointW, 27_500);
  assert.deepEqual(gridAndBattery(r.setpointW, 12_000), { gridW: 27_500, batteryW: 15_500 });
});

test('Ohne eingetragenen Netzanschluss schützt beim OHM-Plan nichts: 35 kW Last beim Halten werden bezogen', async () => {
  const r = await written({ loadW: 35_000, slot: HOLD, gridConnection: null });
  assert.equal(r.setpointW, 34_700);
});

test('Not-Halt: kein Sollwert, also auch keine Hilfe von DVhub', async () => {
  const r = rig({ loadW: 35_000, slot: HOLD });
  r.state.ctrl.discretionaryWritesPaused = true;
  await r.evaluator.evaluateSchedule();
  assert.deepEqual(gridSetpointWrites(r.transport), []);
});

// Laden nach der Abfahrt: EOS hält das Auto weiter für angesteckt.
async function bridgeCommands({ connected, factor }) {
  const calls = [];
  const t = Date.now();
  const evcc = {
    getStatus: () => ({ url: 'http://evcc.local:7070' }),
    getLoadpoints: () => [{ id: 2, mode: 'off', connected, charging: false }],
    setMaxCurrent: async (lp, a) => { calls.push(['maxcurrent', a]); return { ok: true }; },
    setMode: async (lp, m) => { calls.push(['mode', m]); return { ok: true }; },
  };
  const bridge = createEosEvccBridge({
    getCfg: () => ({ evcc: { url: 'http://evcc.local:7070' }, optimizer: { eosOptimizeEv: true, evEvccControl: true, evEvccLoadpoint: 2, evMaxChargeW: 11_000, evPhases: 3 } }),
    getSolution: async () => ({ generatedAt: new Date(t).toISOString(), slotMinutes: 15, rows: [{ ts_utc: new Date(t - 60_000).toISOString(), evChargeFactor: factor }] }),
    getCharger: (cfg, bc) => createEvccAdapter(evcc, () => bc.loadpoint, () => bc.stopMode),
    getEvccLoadpoints: () => evcc.getLoadpoints(), pushLog: () => {}, now: () => t,
  });
  const res = await bridge.tick({ force: true });
  return { res, modes: calls.filter((c) => c[0] === 'mode').map((c) => c[1]) };
}

test('Plan will laden, Auto nicht angesteckt: die Brücke sendet trotzdem „now“ — DVhub hat hier keine eigene Sperre', async () => {
  const r = await bridgeCommands({ connected: false, factor: 1 });
  assert.equal(r.res.ok, true, JSON.stringify(r.res));
  assert.deepEqual(r.modes, ['now']); // ohne Auto fließt nichts; beim Wiederanstecken lädt es sofort
});

test('Kein Autowert (abgemeldet, so liefert es der OHM-Adapter): die Brücke sendet kein Laden', async () => {
  const r = await bridgeCommands({ connected: false, factor: null });
  assert.equal(r.res.ok, true, JSON.stringify(r.res));
  assert.ok(!r.modes.includes('now'), JSON.stringify(r.modes));
});
