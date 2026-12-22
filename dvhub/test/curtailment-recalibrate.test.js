// test/curtailment-recalibrate.test.js — Kalibrierung mit Pausen, kWp im Hash, Einzelsperre, Auslöser (M34).
import test from 'node:test';
import assert from 'node:assert/strict';
import {
  buildGhiIndex, buildDirtyDays, buildActualByTs, buildSamples, calibrationKwpTag, storedInputsHash,
  kwpFromInputsHash, calibrationMatchesKwp, createCurtailmentService,
  RECALIBRATE_AFTER_SIZE_CHANGE_MS, RECALIBRATE_SIZE_MIN_GAP_MS,
} from '../services/curtailment/index.js';
import { calibrate, calibrateSteps, runStepsYielding } from '../services/curtailment/calibration.js';

const START = Date.UTC(2026, 3, 1);
function daten(tage = 30) {
  const pv = [], price = [], ghi = [];
  for (let i = 0; i < tage * 96; i++) {
    const t = START + i * 900000;
    const ts = new Date(t).toISOString();
    const h = (t % 86400000) / 3600000;
    const g = h > 4 && h < 18 ? Math.max(0, 900 * Math.sin(((h - 4) / 14) * Math.PI)) : 0;
    pv.push({ slot_start_utc: ts, value_num: (g * 24.2 * 0.8 / 4000) * (0.9 + ((i * 7919) % 100) / 1000) });
    price.push({ ts_utc: ts, value_num: i % 997 === 0 ? -1 : 8 });
    ghi.push({ ts_utc: ts, ghi_wm2: g, temperature_c: 15, source: 'loxone_measured', resolution_seconds: 900 });
  }
  return { pv, price, ghi };
}

function storeMit(d, { verzoegerung = 0, fehler = false } = {}) {
  const geschrieben = [];
  let bins = [];
  let gleichzeitig = 0; let maxGleichzeitig = 0; let laeufe = 0;
  const imFenster = (rows, key, params) => rows.filter((r) => r[key] >= params[0] && r[key] < params[1]);
  return {
    geschrieben, stats: () => ({ maxGleichzeitig, laeufe }), setBins: (b) => { bins = b; },
    async query(sql, params) {
      if (verzoegerung) await new Promise((r) => setTimeout(r, verzoegerung));
      if (fehler) throw new Error('db weg');
      if (sql.includes('energy_slots_15m')) return { rows: imFenster(d.pv, 'slot_start_utc', params) };
      if (sql.includes('timeseries_samples')) return { rows: imFenster(d.price, 'ts_utc', params) };
      if (sql.includes('weather_observed')) return { rows: imFenster(d.ghi, 'ts_utc', params) };
      return { rows: [] };
    },
    async upsertCalibrationBins(rows) {
      gleichzeitig += 1; laeufe += 1; maxGleichzeitig = Math.max(maxGleichzeitig, gleichzeitig);
      await new Promise((r) => setTimeout(r, 5));
      geschrieben.push(...rows); bins = rows.map((r) => ({ ...r, updated_at: new Date().toISOString() }));
      gleichzeitig -= 1;
      return { written: rows.length };
    },
    async getCalibrationBins() { return bins; },
  };
}
const cfg = (kwp) => ({ forecast: { location: { latitude: 48.1, longitude: 9.4 } }, userEnergyPricing: { pvPlants: kwp ? [{ kwp, commissionedAt: '2025-06-01' }] : [] } });

test('Pausen ändern das Ergebnis nicht und kommen wirklich vor', async () => {
  const d = daten(20);
  const g = buildGhiIndex(d.ghi); const dd = buildDirtyDays(d.price); const a = buildActualByTs(d.pv);
  const samples = buildSamples({ actualByTs: a, ghiByHour: g, dirtyDays: dd, kWp: 24.2, lat: 48.1, lon: 9.4 });
  const direkt = calibrate(samples);
  let pausen = 0;
  const mitPausen = await runStepsYielding(calibrateSteps(samples), { budgetMs: 0, pause: async () => { pausen += 1; } });
  assert.ok(pausen > 10);
  assert.deepEqual([...mitPausen.bins.entries()], [...direkt.bins.entries()]);
  assert.deepEqual([...mitPausen.pAcRatedByArray], [...direkt.pAcRatedByArray]);
});

test('Recalibrate mit Pausen schreibt dieselben Werte wie die Rechnung ohne Pausen', async () => {
  const d = daten(30);
  const store = storeMit(d);
  const svc = createCurtailmentService({ getCfg: () => cfg(24.2), pushLog: () => {} }, { store, deps: { yieldOpts: { budgetMs: 0 } } });
  const r = await svc.recalibrate({ calFrom: '2026-04-01', calTo: '2026-05-01' });
  assert.equal(r.ok, true);
  const g = buildGhiIndex(d.ghi); const dd = buildDirtyDays(d.price); const a = buildActualByTs(d.pv);
  const ref = calibrate(buildSamples({ actualByTs: a, ghiByHour: g, dirtyDays: dd, kWp: 24.2, lat: 48.1, lon: 9.4 }));
  assert.deepEqual(store.geschrieben.map((b) => [b.month, b.elev_band, b.slope, b.sample_count]), [...ref.bins.values()].map((b) => [b.month, b.elevBand, b.slope, b.n]));
  assert.ok(store.geschrieben.every((b) => b.inputs_hash === `${r.inputsHash};kwp=24.20`), 'Hash mit fester kWp-Schreibweise');
  assert.doesNotMatch(r.inputsHash, /kwp=/, 'die Antwort bleibt wie bisher');
});

test('kWp-Schreibweise: gleiche Rundung beim Schreiben und Lesen, Vergleich als Zahl', () => {
  assert.equal(calibrationKwpTag(24.2), '24.20');
  assert.equal(calibrationKwpTag('24.20'), '24.20');
  assert.equal(calibrationKwpTag(24.204), '24.20');
  assert.equal(calibrationKwpTag(24.205 + 1e-9), '24.21');
  assert.equal(calibrationKwpTag(0), null);
  assert.equal(storedInputsHash('abc', 24.2), 'abc;kwp=24.20');
  assert.equal(kwpFromInputsHash('abc;kwp=24.20'), 24.2);
  assert.equal(kwpFromInputsHash('abc'), null);
  assert.equal(calibrationMatchesKwp([{ inputs_hash: 'x;kwp=24.2' }], 24.20).ok, true);
  assert.equal(calibrationMatchesKwp([{ inputs_hash: 'x;kwp=24.20' }], 30).ok, false);
  assert.equal(calibrationMatchesKwp([{ inputs_hash: 'x' }, { inputs_hash: null }], 30).ok, true, 'alte Zeilen gelten wie bisher');
});

test('Anwenden: kalibriert für eine andere Größe → keine Rechnung (die Historie nimmt PVGIS)', async () => {
  const d = daten(10);
  let kwp = 24.2;
  const store = storeMit(d);
  const svc = createCurtailmentService({ getCfg: () => cfg(kwp), pushLog: () => {} }, { store, deps: { yieldOpts: { budgetMs: 50 } } });
  await svc.recalibrate({ calFrom: '2026-04-01', calTo: '2026-04-11' });
  assert.equal((await svc.computeForRange({ from: '2026-04-01', to: '2026-04-11' })).ok, true);
  kwp = 30;
  assert.deepEqual(await svc.computeForRange({ from: '2026-04-01', to: '2026-04-11' }), { ok: false, error: 'calibration_kwp_mismatch', kWp: 30, calibratedKwp: 24.2 });
  store.setBins(store.geschrieben.map((b) => ({ ...b, inputs_hash: 'alt', updated_at: '2026-01-01T00:00:00Z' })));
  assert.equal((await svc.computeForRange({ from: '2026-04-01', to: '2026-04-11' })).ok, true, 'alte Zeilen ohne Größe gelten wie bisher');
});

test('Einzelsperre: nie zwei Läufe gleichzeitig, höchstens einer vorgemerkt, ein Fehler gibt frei', async () => {
  const store = storeMit(daten(10), { verzoegerung: 2 });
  const svc = createCurtailmentService({ getCfg: () => cfg(24.2), pushLog: () => {} }, { store, deps: { yieldOpts: { budgetMs: 1 } } });
  const w1 = { calFrom: '2026-04-01', calTo: '2026-04-11' };
  const w2 = { calFrom: '2026-04-02', calTo: '2026-04-11' };
  const p1 = svc.runRecalibration(w1);
  const p2 = svc.runRecalibration(w2);
  const p3 = svc.runRecalibration(w1);
  assert.equal(p2, p3, 'eine weitere Anfrage schließt sich dem vorgemerkten Lauf an');
  assert.deepEqual(await svc.runRecalibration(w1, { strict: true }), { ok: false, error: 'recalibration_busy' });
  const [r1, r2] = await Promise.all([p1, p2]);
  assert.equal(r1.ok && r2.ok, true);
  assert.deepEqual(store.stats(), { maxGleichzeitig: 1, laeufe: 2 });
  assert.equal(svc.isRunning(), false);

  const kaputt = createCurtailmentService({ getCfg: () => cfg(24.2), pushLog: () => {} }, { store: storeMit(daten(1), { fehler: true }) });
  await assert.rejects(kaputt.runRecalibration(w1), /db weg/);
  assert.equal(kaputt.isRunning(), false);
  const ok = createCurtailmentService({ getCfg: () => cfg(24.2), pushLog: () => {} }, { store: storeMit(daten(5)) });
  assert.equal((await ok.runRecalibration({ calFrom: '2026-04-01', calTo: '2026-04-06' })).ok, true);
});

test('Größenänderung: 60 s nach der letzten Änderung, höchstens alle 10 min, ohne Größe kein Lauf', async () => {
  let t = Date.parse('2026-06-01T10:00:00Z');
  let kwp = 24.2;
  const timer = [];
  const logs = [];
  const store = storeMit(daten(2));
  const svc = createCurtailmentService({ getCfg: () => cfg(kwp), pushLog: (e, d) => logs.push([e, d]) }, {
    store, deps: { now: () => t, setTimeout: (fn, ms) => { const x = { fn, ms, aktiv: true }; timer.push(x); return x; }, clearTimeout: (x) => { if (x) x.aktiv = false; } },
  });
  // Timer auslösen. Startet er einen Lauf, auf dessen Abschluss warten (der Protokolleintrag kommt erst am Ende) —
  // alle 5 ms nachsehen, höchstens 2 s; vorher wartete der Test fest 30 ms und war auf langsamen CI-Rechnern rot.
  const laufEnden = () => logs.filter(([e]) => e === 'curtail_recalibrate_size_change' || e === 'curtail_recalibrate_error').length;
  const ablaufen = async ({ lauf = true } = {}) => {
    const vorher = laufEnden();
    const x = timer.filter((y) => y.aktiv).at(-1); x.aktiv = false; t += x.ms; x.fn();
    if (!lauf) return;
    const bis = Date.now() + 2000;
    while (laufEnden() === vorher && Date.now() < bis) await new Promise((r) => setTimeout(r, 5));
    assert.ok(laufEnden() > vorher, 'Lauf nach 2 s nicht fertig');
  };
  assert.equal(svc.noteConfigChanged(), false, 'Ausgangsgröße');
  assert.equal(svc.noteConfigChanged(), false, 'unverändert');
  kwp = 24.20;
  assert.equal(svc.noteConfigChanged(), false, '24,2 und 24,20 sind gleich');
  kwp = 30; assert.equal(svc.noteConfigChanged(), true);
  kwp = 31; assert.equal(svc.noteConfigChanged(), true);
  assert.equal(timer.filter((x) => x.aktiv).length, 1, 'neu angesetzt, nicht doppelt');
  assert.equal(timer.at(-1).ms, RECALIBRATE_AFTER_SIZE_CHANGE_MS);
  await ablaufen();
  assert.equal(store.stats().laeufe, 1);
  assert.equal(logs.find(([e]) => e === 'curtail_recalibrate_size_change')[1].kWp, 31);
  kwp = 32; svc.noteConfigChanged();
  await ablaufen({ lauf: false });
  assert.equal(store.stats().laeufe, 1, 'innerhalb von 10 min kein zweiter Lauf');
  assert.equal(timer.filter((x) => x.aktiv).at(-1).ms, RECALIBRATE_SIZE_MIN_GAP_MS - RECALIBRATE_AFTER_SIZE_CHANGE_MS);
  await ablaufen();
  assert.equal(store.stats().laeufe, 2);
  kwp = 0; assert.equal(svc.noteConfigChanged(), false, 'ohne Größe kein Lauf');
  svc.stop();
});

// ── Anfordern über Route und Befehl (Codex 641c3213: Warteschlange frei halten, Zeitüberschreitung ≠ läuft) ──
import { EventEmitter } from 'node:events';
import { createRecalibrationRequester } from '../services/curtailment/index.js';
import { attachRuntimeCommandServer, RUNTIME_MESSAGE_TYPES } from '../runtime-worker-protocol.js';
import { createRuntimeCommandRequest } from '../runtime-commands.js';

function langsamerDienst() {
  let fertig;
  const lauf = new Promise((r) => { fertig = r; });
  let laeuft = false;
  return {
    fertig: (x) => fertig(x),
    runRecalibration(win, { strict = false } = {}) {
      if (laeuft && strict) return Promise.resolve({ ok: false, error: 'recalibration_busy' });
      laeuft = true;
      return lauf;
    },
  };
}

test('Befehl im Laufzeitprozess: sofort bestätigt, die Warteschlange bleibt frei, busy kommt direkt', async () => {
  const dienst = langsamerDienst();
  const req = createRecalibrationRequester({ service: dienst });
  const proc = new EventEmitter();
  const antworten = [];
  proc.send = (m) => antworten.push({ ...m, t: performance.now() });
  attachRuntimeCommandServer({ proc, handlers: { curtailment_recalibrate: (p) => req.commandHandler(p), grid_share_reset: () => ({ ok: true }) } });
  const anfrage = (type, payload) => { const command = createRuntimeCommandRequest(type, payload); proc.emit('message', { type: RUNTIME_MESSAGE_TYPES.COMMAND_REQUEST, requestId: command.requestId, command }); return command.requestId; };
  const a = anfrage('curtailment_recalibrate', { calFrom: '2026-01-01', calTo: '2026-02-01' });
  const b = anfrage('curtailment_recalibrate', { calFrom: '2026-01-02', calTo: '2026-02-01', strict: true });
  const c = anfrage('grid_share_reset', { reason: 'test' });
  await new Promise((r) => setTimeout(r, 50));
  const von = (id) => antworten.find((m) => m.requestId === id);
  assert.deepEqual(von(a).result, { ok: true, running: true });
  assert.deepEqual(von(b).result, { ok: false, error: 'recalibration_busy' });
  assert.deepEqual(von(c).result, { ok: true }, 'ein anderer Befehl wartet nicht auf die Kalibrierung');
  dienst.fertig({ ok: true });
});

test('Ein Fehler nach der Bestätigung landet im Protokoll, nicht als unbehandelte Ablehnung', async () => {
  const logs = [];
  let ablehnen;
  const req = createRecalibrationRequester({ service: { runRecalibration: () => new Promise((_, rej) => { ablehnen = rej; }) }, pushLog: (e, d) => logs.push([e, d]) });
  assert.deepEqual(await req.commandHandler({ calFrom: '2026-01-01', calTo: '2026-02-01' }), { ok: true, running: true });
  ablehnen(new Error('db weg'));
  await new Promise((r) => setTimeout(r, 10));
  assert.deepEqual(logs, [['curtail_recalibrate_error', { error: 'db weg' }]]);
});

test('Web-Prozess: nur eine Bestätigung heißt „läuft“, eine Zeitüberschreitung heißt nicht verfügbar', async () => {
  const mit = (antwort) => createRecalibrationRequester({ service: null, send: async () => antwort });
  const win = { calFrom: '2026-01-01', calTo: '2026-02-01' };
  assert.deepEqual(await mit({ ok: true, result: { ok: true, running: true } }).viaRuntime(win), { ok: true, running: true });
  assert.deepEqual(await mit({ ok: true, result: { ok: true, binCount: 3 } }).viaRuntime(win), { ok: true, binCount: 3 });
  assert.deepEqual(await mit({ ok: false, error: 'runtime_worker_timeout' }).viaRuntime(win), { ok: false, error: 'runtime_worker_timeout', runtimeUnavailable: true });
  assert.deepEqual(await mit({ ok: false, error: 'runtime_worker_exited' }).viaRuntime(win), { ok: false, error: 'runtime_worker_exited', runtimeUnavailable: true });
  assert.deepEqual(await mit({ ok: true }).viaRuntime(win), { ok: false, error: 'runtime_command_failed', runtimeUnavailable: true });
});

test('Gemeinsamer Betrieb: Ergebnis direkt, nach der Wartezeit „läuft“', async () => {
  const schnell = createRecalibrationRequester({ service: { runRecalibration: async () => ({ ok: true, binCount: 2 }) } });
  assert.deepEqual(await schnell.inProcess({}), { ok: true, binCount: 2 });
  const dienst = langsamerDienst();
  // Timer ohne unref: im Server halten andere Dinge die Ereignisschleife am Leben, hier nicht.
  const langsam = createRecalibrationRequester({ service: dienst, waitMs: 20, setTimer: (fn, ms) => ({ id: setTimeout(fn, ms) }), clearTimer: (x) => clearTimeout(x.id) });
  assert.deepEqual(await langsam.inProcess({}), { ok: true, running: true });
  dienst.fertig({ ok: true });
});
