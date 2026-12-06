// test/market-automation-regelverlust.test.js — die Börsenautomatik schreibt nie einen alten Stand zurück (29.11.2026).
//
// Fehler vorher: regenerateSmallMarketAutomationRules las die Regelliste, wartete auf die Rechnung und setzte danach
// die ALTE Liste plus ihre Regeln ein. Ein neuer Plan, eine neue oder gelöschte Regel von Hand gingen dabei verloren.
//
// Drei Wege, gesteuert statt zufällig getroffen (echter HiGHS, helpers/highs-gate.mjs):
//   laden   — MILP, der Löser wird gerade geladen. Der Test hält das Laden an und ändert WÄHREND der Wartezeit.
//   geladen — MILP mit geladenem Löser. Die Änderung wird in solve() als Microtask beantragt.
//   greedy  — die Änderung wird beim Lesen der Sonnenzeiten als Microtask beantragt.
// Bei „geladen“ und „greedy“ gibt es kein Warten mehr: Die beantragte Änderung läuft erst NACH dem Speichern (vorher
// davor, und sie ging verloren). Das Protokoll `ereignisse` belegt in jedem Lauf, dass der Fall wirklich eintrat.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createHook } from 'node:async_hooks';
import './helpers/highs-gate-register.mjs';

const { insertOptimizerRules } = await import('../services/optimizer/schedule-builder.js');
const {
  createOptimizerRuleStore, createScheduleRuleStore, readOptimizerRules, readScheduleRules,
} = await import('../services/optimizer/rule-store.js');
const { mergeLoadedScheduleRules, sanitizePersistedScheduleRules } = await import('../schedule-runtime.js');
const { normalizeConfigInput } = await import('../config-model.js');
const { setEmergencyStop } = await import('../services/control-commands.js');
const { modbusWriteFenceGeneration } = await import('../transport-modbus.js');

const NOW = Date.parse('2026-01-15T12:00:00Z'); // 13:00 Berlin
const at = (hhmm, tag = '2026-01-15') => Date.parse(`${tag}T${hhmm}:00+01:00`);
const PREISE = [['17:00', 20], ['17:15', 25], ['17:30', 50], ['17:45', 30], ['18:00', 40], ['18:15', 10]];
const HAND = { id: 'm1', enabled: true, target: 'gridSetpointW', start: '20:00', end: '20:30', value: -500, source: 'manual' };
const plan = (id) => ({
  id, enabled: true, autoManaged: true, source: 'forecast_optimizer', optimizer: 'eos', target: 'gridSetpointW',
  start: '13:00', end: '13:15', slotTs: at('13:00'), slotEndTs: at('13:15'), value: -3000,
  planAt: NOW - 60_000, // abgelegte EOS-Regeln gelten nur mit Planzeitpunkt (plan-age.js, fix/eos-netzladen-freigabe)
});
const autoRegel = (hhmm) => ({
  id: `sma-${at(hhmm)}-1`, enabled: true, target: 'gridSetpointW', start: hhmm, end: hhmm, value: -1000,
  source: 'small_market_automation', slotTs: at(hhmm), slotEndTs: at(hhmm) + 900_000,
});
// Schon geplant, nichts geändert: ohne force gäbe es nichts zu tun. Ohne lastPriceSlotCount gälte „Preise geändert“,
// und das hebt die Plansperre auf.
const GEPLANT = { lastRunDate: '2026-01-15', lastOutcome: 'generated', lastPriceSlotCount: PREISE.length, lastSocPct: 50 };
const istAuto = (r) => r.source === 'small_market_automation';
const WEGE = ['laden', 'geladen', 'greedy'];

let frisch = 0;
/** Eigener Planer samt eigenem, noch nicht geladenem Löser. */
const neuesModul = () => import(`../market-automation-builder.js?frisch=${++frisch}`);

function anlage(t, modul, { engine = 'milp', regeln = [plan('alt'), HAND], preise = PREISE.map(([h, ct]) => ({ ts: at(h), ct_kwh: ct })), sma = {}, status = {} } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-regelverlust-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const ereignisse = [];
  const logs = [];
  const state = {
    victron: { soc: 50, minSocPct: 5, pvTotalW: 0 },
    epex: { data: preise }, forecast: {}, optimizer: {},
    ctrl: { discretionaryWritesPaused: false, pausedAt: 0 },
    schedule: { rules: regeln.map((r) => ({ ...r })), smallMarketAutomation: { ...status }, lastWrite: {} },
  };
  const cfg = {
    epex: { timezone: 'Europe/Berlin' }, optimizer: { enabled: false },
    schedule: {
      timezone: 'Europe/Berlin',
      smallMarketAutomation: {
        enabled: true, engine, searchWindowStart: '17:00', searchWindowEnd: '21:00', batteryCapacityKwh: 10,
        minSocPct: 30, inverterEfficiencyPct: 100, maxDischargeW: -4000, ...sma,
      },
    },
  };
  const dateien = { plan: path.join(dir, 'optimizer-rules.json'), hand: path.join(dir, 'schedule-rules.json') };
  const fehler = [];
  const planAblage = createOptimizerRuleStore({ file: dateien.plan, onError: (e) => fehler.push(e) });
  const handAblage = createScheduleRuleStore({ file: dateien.hand, onError: (e) => fehler.push(e) });
  const a = { state, cfg, ereignisse, logs, dateien, fehler, onCfg: null, onSonne: null, onGespeichert: null };
  // Ablauf wie persistConfig in server.js, mit den echten Ablagen.
  a.speichern = () => {
    planAblage.save(state.schedule.rules);
    const hand = normalizeConfigInput({ schedule: { rules: sanitizePersistedScheduleRules(state.schedule.rules) } }).persistedConfig.schedule.rules;
    if (handAblage.save(hand)) state.schedule.rules = mergeLoadedScheduleRules(state.schedule.rules, hand);
  };
  a.setze = (regelnNeu) => { state.schedule.rules = regelnNeu; a.speichern(); };
  a.ctx = {
    state,
    getCfg: () => { a.onCfg?.(); return cfg; },
    pushLog: (e, p) => logs.push({ e, p }),
    persistConfig: () => { a.speichern(); ereignisse.push('gespeichert'); a.onGespeichert?.(); },
    getSunTimesCacheForPlanning: () => { a.onSonne?.(); return { cache: {} }; },
    persistControlState: () => true,
  };
  a.planer = modul.createMarketAutomationBuilder(a.ctx).regenerateSmallMarketAutomationRules;
  a.speichern();
  return a;
}

const andere = (a) => a.state.schedule.rules.filter((r) => !istAuto(r)).map((r) => r.id);
const auto = (a) => a.state.schedule.rules.filter(istAuto);
const autoPlan = (a) => auto(a).map((r) => [r.start, r.value]);

/** Platte = Speicher, und ein Neustart liest genau diesen Stand. */
function pruefePlatte(a) {
  const ohne = (r) => r.id;
  assert.deepEqual(readOptimizerRules(a.dateien.plan, NOW).map(ohne), a.state.schedule.rules.filter((r) => r.source === 'forecast_optimizer').map(ohne));
  const json = (x) => JSON.parse(JSON.stringify(x)); // Felder mit undefined gibt es auf der Platte nicht
  assert.deepEqual(readScheduleRules(a.dateien.hand), json(sanitizePersistedScheduleRules(a.state.schedule.rules)));
}

/** Wartet höchstens 10 s: Ein hängender Aufruf macht den Test rot, statt den ganzen Lauf abzubrechen. */
function fertig(p, was = 'Aufruf') {
  let timer;
  const frist = new Promise((_, rej) => { timer = setTimeout(() => rej(new Error(`${was} hängt`)), 10_000); });
  return Promise.race([p, frist]).finally(() => clearTimeout(timer));
}

/** Hält jeden Ladevorgang an. `frei[i]()` gibt ihn frei, `frei[i](fehler)` lässt ihn scheitern. */
function haltePforte(t, ereignisse = []) {
  const frei = [];
  const warter = [];
  globalThis.__highsGate = {
    onLoad: () => new Promise((res, rej) => {
      ereignisse.push('laden');
      frei.push((e) => (e ? rej(e) : res()));
      warter.splice(0).forEach((w) => w());
    }),
  };
  t.after(() => { globalThis.__highsGate = null; });
  return { frei, bis: (n) => fertig((async () => { while (frei.length < n) await new Promise((r) => warter.push(r)); })(), `Ladevorgang ${n}`) };
}

/** Löser dieses Moduls laden, wie nach dem ersten Lauf. */
async function ladeLoeser(t, modul) {
  globalThis.__highsGate = null;
  const a = anlage(t, modul);
  await fertig(a.planer({ now: NOW, force: true }));
  assert.equal(auto(a).length, 2, 'Aufwärmen hat gerechnet');
}

/** Rechnet einmal und ändert dabei auf dem gewählten Weg; prüft am Protokoll, dass der Fall wirklich eintrat. */
async function rechneMitAenderung(t, weg, aendern, opts = {}, aufruf = { now: NOW, force: true }) {
  const modul = await neuesModul();
  const tun = (a) => { a.ereignisse.push('geaendert'); aendern(a); };
  if (weg === 'laden') {
    const a = anlage(t, modul, opts);
    const pforte = haltePforte(t, a.ereignisse);
    const lauf = a.planer(aufruf);
    await pforte.bis(1);
    tun(a);
    a.ereignisse.push('weiter');
    pforte.frei[0]();
    await fertig(lauf);
    t.diagnostic(`${weg}: ${a.ereignisse.join(' → ')}`);
    assert.deepEqual(a.ereignisse.filter((e) => e !== 'gespeichert').slice(0, 3), ['laden', 'geaendert', 'weiter'], 'Änderung in der Wartezeit');
    return a;
  }
  if (weg === 'geladen') await ladeLoeser(t, modul);
  const a = anlage(t, modul, { ...opts, engine: weg === 'greedy' ? 'greedy' : 'milp' });
  let beantragt = false;
  const beantrage = () => {
    if (beantragt) return;
    beantragt = true;
    a.ereignisse.push('beantragt');
    queueMicrotask(() => tun(a));
  };
  if (weg === 'geladen') {
    globalThis.__highsGate = { onSolve: beantrage };
    t.after(() => { globalThis.__highsGate = null; });
  } else a.onSonne = beantrage;
  await fertig(a.planer(aufruf));
  await new Promise((r) => setImmediate(r)); // auch Folgeaufrufe der Änderung sind durch
  t.diagnostic(`${weg}: ${a.ereignisse.join(' → ')}`);
  assert.deepEqual(a.ereignisse.slice(0, 3), ['beantragt', 'gespeichert', 'geaendert'], 'Rechnen und Speichern in einem Schritt, die Änderung erst danach');
  return a;
}

// --- Änderungen während der Rechnung, auf allen drei Wegen --------------------

for (const weg of WEGE) {
  test(`${weg}: ein neuer Plan bleibt`, async (t) => {
    const a = await rechneMitAenderung(t, weg, (x) => x.setze(insertOptimizerRules(x.state.schedule.rules, [plan('neu')], 'forecast_optimizer')));
    assert.deepEqual(andere(a), ['neu', 'm1']);
    assert.equal(auto(a).length, 2);
    pruefePlatte(a);
  });

  test(`${weg}: Regeln von Hand anlegen, ändern und löschen`, async (t) => {
    const angelegt = await rechneMitAenderung(t, weg, (x) => x.setze([...x.state.schedule.rules, { ...HAND, id: 'm2', start: '21:00', end: '21:15' }]));
    assert.ok(andere(angelegt).includes('m2'));
    pruefePlatte(angelegt);

    const geaendert = await rechneMitAenderung(t, weg, (x) => x.setze(x.state.schedule.rules.map((r) => (r.id === 'm1' ? { ...r, value: -900 } : r))));
    assert.equal(geaendert.state.schedule.rules.find((r) => r.id === 'm1').value, -900);
    pruefePlatte(geaendert);

    const geloescht = await rechneMitAenderung(t, weg, (x) => x.setze(x.state.schedule.rules.filter((r) => r.id !== 'm1')));
    assert.deepEqual(andere(geloescht), ['alt']);
    pruefePlatte(geloescht);
  });

  test(`${weg}: abgeschaltete Automatik setzt keine Regeln mehr`, async (t) => {
    const a = await rechneMitAenderung(t, weg, (x) => {
      x.cfg.schedule.smallMarketAutomation.enabled = false;
      x.planer({ now: NOW }); // wie die Route nach dem Speichern
    }, { regeln: [HAND, autoRegel('19:00')] });
    assert.equal(auto(a).length, 0);
    assert.equal(a.state.schedule.smallMarketAutomation.lastOutcome, 'disabled');
    pruefePlatte(a);
  });

  test(`${weg}: entfernte Planregeln (Optimierer aus) kommen nicht zurück`, async (t) => {
    const a = await rechneMitAenderung(t, weg, (x) => x.setze(x.state.schedule.rules.filter((r) => r.source !== 'forecast_optimizer')));
    assert.deepEqual(andere(a), ['m1']);
    pruefePlatte(a);
  });

  test(`${weg}: scheitert das Speichern, gilt im Speicher der neue Stand, das nächste Speichern bringt ihn auf die Platte`, async (t) => {
    const a = await rechneMitAenderung(t, weg, (x) => {
      fs.mkdirSync(`${x.dateien.hand}.tmp`); // Schreiben scheitert (EISDIR)
      x.setze([...x.state.schedule.rules, { ...HAND, id: 'm2' }]);
      assert.ok(x.fehler.length > 0, 'der Schreibfehler trat ein');
    });
    assert.ok(andere(a).includes('m2'));
    assert.ok(!readScheduleRules(a.dateien.hand).some((r) => r.id === 'm2'), 'Platte noch alt');
    fs.rmdirSync(`${a.dateien.hand}.tmp`);
    a.speichern();
    assert.ok(readScheduleRules(a.dateien.hand).some((r) => r.id === 'm2'));
    pruefePlatte(a);
  });
}

test('laden: eine neue Regel von Hand auf dem besten Slot wird ausgespart', async (t) => {
  const a = await rechneMitAenderung(t, 'laden', (x) => x.setze([...x.state.schedule.rules, { ...HAND, id: 'm2', start: '17:15', end: '17:45' }]));
  assert.ok(andere(a).includes('m2'));
  assert.deepEqual(autoPlan(a), [['18:00', -4000], ['18:15', -3600]]);
  pruefePlatte(a);
});

test('laden: ein neuer Plan auf dem besten Slot wird ausgespart', async (t) => {
  const neu = { ...plan('neu'), start: '17:15', end: '17:45', slotTs: at('17:15'), slotEndTs: at('17:45') };
  const a = await rechneMitAenderung(t, 'laden', (x) => x.setze(insertOptimizerRules(x.state.schedule.rules, [neu], 'forecast_optimizer')));
  assert.deepEqual(autoPlan(a), [['18:00', -4000], ['18:15', -3600]]);
  assert.equal(a.state.schedule.rules[0].id, 'neu', 'Plan steht weiter vor der Automatik');
});

test('laden: geänderte Einstellung, neue Preise und anderer Rechenweg gelten sofort', async (t) => {
  const leistung = await rechneMitAenderung(t, 'laden', (x) => { x.cfg.schedule.smallMarketAutomation.maxDischargeW = -2000; });
  assert.ok(auto(leistung).length > 0 && auto(leistung).every((r) => r.value >= -2000));

  const preise = await rechneMitAenderung(t, 'laden', (x) => {
    x.state.epex = { data: PREISE.map(([h, ct]) => ({ ts: at(h), ct_kwh: h === '17:00' ? 90 : ct })) };
  });
  assert.equal(autoPlan(preise)[0][0], '17:00');

  let geloest = 0;
  const weg = await rechneMitAenderung(t, 'laden', (x) => {
    x.cfg.schedule.smallMarketAutomation.engine = 'greedy';
    globalThis.__highsGate.onSolve = () => { geloest++; };
  });
  assert.deepEqual(autoPlan(weg), [['17:30', -4000], ['18:00', -3600]]);
  assert.equal(geloest, 0, 'nach dem Wechsel rechnet Greedy');
});

test('laden: EOS liefert wieder (Rückfall endet) → keine Automatikregeln', async (t) => {
  const a = await rechneMitAenderung(t, 'laden', (x) => {
    x.state.optimizer.eosWaiting = false;
    x.planer({ now: NOW, force: true }); // wie services/optimizer/index.js
  }, { sma: { enabled: true } });
  assert.equal(auto(a).length, 2, 'Gegenkontrolle: selbst eingeschaltet bleibt sie an');

  const modul = await neuesModul();
  const r = anlage(t, modul, { sma: { enabled: false } });
  r.cfg.optimizer.enabled = true;
  r.state.optimizer.eosWaiting = true;
  const pforte = haltePforte(t, r.ereignisse);
  const lauf = r.planer({ now: NOW, force: true });
  await pforte.bis(1);
  r.state.optimizer.eosWaiting = false;
  pforte.frei[0]();
  await fertig(lauf);
  assert.equal(auto(r).length, 0);
  assert.equal(r.state.schedule.smallMarketAutomation.lastOutcome, 'disabled');
});

// --- Fehler -------------------------------------------------------------------

test('laden scheitert: Greedy rechnet wie bisher, aber mit dem aktuellen Stand; der nächste Lauf lädt neu', async (t) => {
  const stumm = t.mock.method(console, 'error', () => {});
  t.mock.method(console, 'warn', () => {});
  const a = anlage(t, await neuesModul());
  const pforte = haltePforte(t, a.ereignisse);
  const lauf = a.planer({ now: NOW, force: true });
  await pforte.bis(1);
  a.setze([...a.state.schedule.rules, { ...HAND, id: 'm2', start: '17:15', end: '17:45' }]);
  pforte.frei[0](new Error('kein Löser'));
  await fertig(lauf);
  assert.ok(stumm.mock.calls.length > 0, 'der Ladefehler trat ein');
  assert.ok(andere(a).includes('m2'));
  assert.deepEqual(autoPlan(a), [['18:00', -4000], ['18:15', -3600]]);
  pruefePlatte(a);

  const zweiter = a.planer({ now: NOW, force: true });
  await pforte.bis(2);
  pforte.frei[1]();
  await fertig(zweiter);
  assert.deepEqual(a.ereignisse.filter((e) => e === 'laden').length, 2);
});

for (const weg of ['laden', 'geladen']) {
  test(`${weg}: Fehler in solve() → Greedy wie bisher, nichts geht verloren`, async (t) => {
    t.mock.method(console, 'error', () => {});
    const modul = await neuesModul();
    if (weg === 'geladen') await ladeLoeser(t, modul);
    const a = anlage(t, modul);
    const pforte = weg === 'laden' ? haltePforte(t, a.ereignisse) : null;
    globalThis.__highsGate ??= {};
    globalThis.__highsGate.onSolve = () => { throw new Error('solve kaputt'); };
    t.after(() => { globalThis.__highsGate = null; });
    const lauf = a.planer({ now: NOW, force: true });
    if (pforte) {
      await pforte.bis(1);
      a.setze([...a.state.schedule.rules, { ...HAND, id: 'm2' }]);
      pforte.frei[0]();
    }
    await fertig(lauf);
    assert.deepEqual(andere(a), pforte ? ['alt', 'm1', 'm2'] : ['alt', 'm1']);
    assert.equal(auto(a).length, 2, 'Greedy hat gerechnet');
  });
}

for (const weg of WEGE) {
  test(`${weg}: wirft die Rechnung, bleibt der aktuelle Stand`, async (t) => {
    const modul = await neuesModul();
    if (weg === 'geladen') await ladeLoeser(t, modul);
    const a = anlage(t, modul, { engine: weg === 'greedy' ? 'greedy' : 'milp', regeln: [plan('alt'), HAND, autoRegel('19:00')] });
    const kaputt = () => { throw new Error('Rechnung kaputt'); };
    let lauf;
    if (weg === 'laden') {
      const pforte = haltePforte(t, a.ereignisse);
      lauf = a.planer({ now: NOW, force: true });
      await pforte.bis(1);
      a.setze(insertOptimizerRules(a.state.schedule.rules, [plan('neu')], 'forecast_optimizer'));
      a.onSonne = kaputt;
      pforte.frei[0]();
    } else {
      a.onSonne = kaputt;
      lauf = a.planer({ now: NOW, force: true });
    }
    await assert.rejects(fertig(lauf), /Rechnung kaputt/);
    assert.deepEqual(andere(a), [weg === 'laden' ? 'neu' : 'alt', 'm1']);
    assert.deepEqual(auto(a).map((r) => r.id), [`sma-${at('19:00')}-1`], 'alte Automatikregeln gelten weiter, keine leere Phase');
    pruefePlatte(a);
  });
}

// --- Parallele Rechnungen ------------------------------------------------------

for (const reihenfolge of [[0, 1], [1, 0]]) {
  test(`parallel: Reihenfolge ${reihenfolge.join(' dann ')} — es zählt der Stand beim Schreiben`, async (t) => {
    const a = anlage(t, await neuesModul());
    const pforte = haltePforte(t, a.ereignisse);
    const erster = a.planer({ now: NOW, force: true });
    await pforte.bis(1);
    a.setze([...a.state.schedule.rules, { ...HAND, id: 'm2', start: '17:15', end: '17:45' }]);
    const zweiter = a.planer({ now: NOW, force: true });
    await new Promise((r) => setTimeout(r, 100)); // ein eigener Ladevorgang des zweiten hätte jetzt begonnen
    a.setze(insertOptimizerRules(a.state.schedule.rules, [plan('neu')], 'forecast_optimizer'));
    const geladen = pforte.frei.length;
    for (const i of reihenfolge) if (pforte.frei[i]) { pforte.frei[i](); await new Promise((r) => setTimeout(r, 30)); }
    await fertig(Promise.all([erster, zweiter]));
    t.diagnostic(`Ladevorgänge: ${geladen}, ${a.ereignisse.join(' → ')}`);
    assert.deepEqual(andere(a), ['neu', 'm1', 'm2']);
    assert.deepEqual(autoPlan(a), [['18:00', -4000], ['18:15', -3600]]);
    assert.equal(geladen, 1, 'beide teilen sich einen Ladevorgang');
    pruefePlatte(a);
  });
}

test('parallel: der zweite Aufruf ist zuerst fertig (Wechsel auf Greedy), der erste überschreibt ihn nicht', async (t) => {
  const a = anlage(t, await neuesModul());
  const pforte = haltePforte(t, a.ereignisse);
  let ersterFertig = false;
  const erster = a.planer({ now: NOW, force: true }).then(() => { ersterFertig = true; });
  await pforte.bis(1);
  a.cfg.schedule.smallMarketAutomation.engine = 'greedy';
  a.cfg.schedule.smallMarketAutomation.maxDischargeW = -2000;
  await fertig(a.planer({ now: NOW, force: true }));
  const ergebnis = autoPlan(a);
  assert.equal(ersterFertig, false);
  assert.ok(ergebnis.length > 0 && ergebnis.every(([, w]) => w >= -2000));
  pforte.frei[0]();
  await fertig(erster);
  assert.deepEqual(autoPlan(a), ergebnis);
  pruefePlatte(a);
});

// --- Uhrzeit nach dem Laden ----------------------------------------------------

/** Wartet mit gesteuerter Uhr auf das Laden: start = Uhr vorher, danach = Uhr nach dem Laden. */
async function mitUhr(t, { start, danach, ...opts }, aufruf = {}) {
  t.mock.timers.enable({ apis: ['Date'], now: start });
  const a = anlage(t, await neuesModul(), opts);
  const pforte = haltePforte(t, a.ereignisse);
  const lauf = a.planer(aufruf);
  await pforte.bis(1);
  t.mock.timers.setTime(danach);
  pforte.frei[0]();
  await fertig(lauf);
  assert.equal(a.ereignisse[0], 'laden');
  return a;
}

test('Uhr: beginnt in der Wartezeit ein Automatik-Slot, gilt die Plansperre', async (t) => {
  const laufend = autoRegel('17:15');
  const a = await mitUhr(t, { start: at('17:14'), danach: at('17:16'), regeln: [HAND, laufend], status: GEPLANT }, { force: true });
  assert.deepEqual(auto(a).map((r) => r.id), [laufend.id], 'der laufende Slot bleibt');
});

test('Uhr: Viertelstundenwechsel in der Wartezeit — kein Slot, der schon begonnen hat', async (t) => {
  const a = await mitUhr(t, { start: at('17:29'), danach: at('17:31') });
  assert.deepEqual(autoPlan(a).map(([s]) => s), ['18:00', '18:15']);
});

test('Uhr: Tageswechsel in der Wartezeit — Regeln und Status tragen den neuen Tag', async (t) => {
  const neuerTag = '2026-01-16';
  const a = await mitUhr(t, {
    start: at('23:59'), danach: at('00:01', neuerTag),
    preise: [['01:00', 30], ['02:00', 50], ['03:00', 20]].map(([h, ct]) => ({ ts: at(h, neuerTag), ct_kwh: ct })),
    sma: { searchWindowStart: '22:00', searchWindowEnd: '06:00' },
  });
  assert.ok(auto(a).length > 0);
  assert.ok(auto(a).every((r) => r.activeDate === neuerTag && r.slotTs > at('00:01', neuerTag)));
  assert.equal(a.state.schedule.smallMarketAutomation.lastRunDate, neuerTag);
});

test('Uhr springt vor: keine Regel für vergangene Slots', async (t) => {
  const a = await mitUhr(t, { start: at('13:00'), danach: at('17:50') });
  assert.deepEqual(autoPlan(a).map(([s]) => s), ['18:00', '18:15']);
  assert.equal(a.state.schedule.smallMarketAutomation.plan.computedAt, new Date(at('17:50')).toISOString());
});

test('Uhr springt zurück: es gilt die neue Zeit, keine Regel für vergangene Slots', async (t) => {
  const a = await mitUhr(t, { start: at('17:40'), danach: at('17:20') });
  assert.ok(auto(a).length > 0);
  assert.ok(auto(a).every((r) => r.slotTs >= at('17:20')));
  assert.equal(autoPlan(a)[0][0], '17:30', 'liegt nach der neuen Zeit wieder in der Zukunft');
  assert.equal(a.state.schedule.smallMarketAutomation.plan.computedAt, new Date(at('17:20')).toISOString());
});

test('Uhr springt zurück in einen Automatik-Slot: die Plansperre gilt nach der neuen Zeit', async (t) => {
  const laufend = autoRegel('17:15');
  const a = await mitUhr(t, { start: at('17:50'), danach: at('17:20'), regeln: [HAND, laufend], status: GEPLANT }, { force: true });
  assert.deepEqual(auto(a).map((r) => r.id), [laufend.id]);
});

// --- Not-Halt ------------------------------------------------------------------

const notHalt = (a, on) => setEmergencyStop(a.ctx, { on });

test('Not-Halt: der Zähler steigt bei jedem Beginn, auch im Lese-Modus, aber nicht beim Aufheben', async (t) => {
  const a = anlage(t, await neuesModul());
  const start = modbusWriteFenceGeneration();
  await notHalt(a, true);
  assert.equal(modbusWriteFenceGeneration(), start + 1);
  await notHalt(a, true); // schon aktiv
  await notHalt(a, false);
  assert.equal(modbusWriteFenceGeneration(), start + 1);
  const vorher = process.env.DVHUB_READ_ONLY;
  process.env.DVHUB_READ_ONLY = '1';
  t.after(() => { if (vorher === undefined) delete process.env.DVHUB_READ_ONLY; else process.env.DVHUB_READ_ONLY = vorher; });
  await notHalt(a, true);
  assert.equal(modbusWriteFenceGeneration(), start + 2);
});

test('Not-Halt aus dem letzten Lauf wird vor dem ersten Regeltakt geladen', () => {
  const src = fs.readFileSync(new URL('../server.js', import.meta.url), 'utf8');
  const laden = src.indexOf('if (IS_RUNTIME_PROCESS) loadControlState();');
  const takt = src.indexOf('scheduler.start();');
  assert.ok(laden > 0 && takt > laden);
  const cmds = fs.readFileSync(new URL('../services/control-commands.js', import.meta.url), 'utf8');
  assert.equal(cmds.split('discretionaryWritesPaused = true').length - 1, 1, 'nur eine Stelle setzt den Not-Halt');
  assert.match(cmds, /discretionaryWritesPaused = true;[\s\S]{0,300}?fenceModbusWrites\(\);/);
});

async function notHaltBeimLaden(t, { force, schritte }) {
  const a = anlage(t, await neuesModul(), { regeln: [HAND, autoRegel('19:00')] });
  // Ohne force muss ebenfalls eine Rechnung fällig sein (noch nie geplant).
  const pforte = haltePforte(t, a.ereignisse);
  const lauf = a.planer({ now: NOW, force });
  await pforte.bis(1);
  for (const on of schritte) await notHalt(a, on);
  a.ereignisse.push('weiter');
  pforte.frei[0]();
  await fertig(lauf);
  assert.deepEqual(a.ereignisse, ['laden', 'weiter'], 'nichts gesetzt, nichts gespeichert');
  assert.deepEqual(auto(a).map((r) => r.id), [`sma-${at('19:00')}-1`], 'die alten Regeln bleiben');
  let geloest = 0;
  globalThis.__highsGate.onSolve = () => { geloest++; };
  return { a, geloest: () => geloest };
}

for (const schritte of [[true], [true, false], [true, false, true]]) {
  test(`Not-Halt beim Laden (${schritte.map((on) => (on ? 'an' : 'aus')).join(', ')}): der Aufruf setzt nichts, force wird einmal nachgeholt`, async (t) => {
    const { a, geloest } = await notHaltBeimLaden(t, { force: true, schritte });
    a.state.schedule.smallMarketAutomation = { ...GEPLANT };
    if (a.state.ctrl.discretionaryWritesPaused) {
      await fertig(a.planer({ now: NOW }));
      assert.equal(geloest(), 0, 'solange der Not-Halt läuft, wird force nicht nachgeholt');
      await notHalt(a, false);
    }
    await fertig(a.planer({ now: NOW }));
    assert.equal(geloest(), 1, 'nachgeholt');
    assert.equal(auto(a).length, 2);
    await fertig(a.planer({ now: NOW }));
    assert.equal(geloest(), 1, 'nur einmal');
    pruefePlatte(a);
  });
}

test('Not-Halt beim Laden: ist die Automatik danach aus, verfällt das gemerkte force', async (t) => {
  const { a, geloest } = await notHaltBeimLaden(t, { force: true, schritte: [true] });
  await notHalt(a, false);
  a.cfg.schedule.smallMarketAutomation.enabled = false;
  await fertig(a.planer({ now: NOW }));
  assert.equal(auto(a).length, 0);
  a.cfg.schedule.smallMarketAutomation.enabled = true;
  a.setze([HAND, autoRegel('19:00')]);
  a.state.schedule.smallMarketAutomation = { ...GEPLANT };
  await fertig(a.planer({ now: NOW }));
  assert.equal(geloest(), 0);
});

test('Not-Halt beim Laden ohne force: nichts gemerkt; spätere Aufrufe rechnen im Not-Halt wie bisher', async (t) => {
  const { a, geloest } = await notHaltBeimLaden(t, { force: false, schritte: [true] });
  await fertig(a.planer({ now: NOW })); // im Not-Halt, Plan noch fällig (wie bisher)
  assert.equal(geloest(), 1);
  assert.equal(auto(a).length, 2);
  await notHalt(a, false);
  await fertig(a.planer({ now: NOW }));
  assert.equal(geloest(), 1, 'kein Nachholen');
});

test('Not-Halt schon aktiv (auch nach einem Neustart): der Aufruf rechnet wie bisher', async (t) => {
  const a = anlage(t, await neuesModul());
  a.state.ctrl.discretionaryWritesPaused = true; // wie loadControlState: ohne neuen Beginn
  const pforte = haltePforte(t, a.ereignisse);
  const lauf = a.planer({ now: NOW, force: true });
  await pforte.bis(1);
  pforte.frei[0]();
  await fertig(lauf);
  assert.equal(auto(a).length, 2);
});

test('Not-Halt schon aktiv, endet beim Laden und beginnt neu: der Aufruf setzt nichts', async (t) => {
  const a = anlage(t, await neuesModul(), { regeln: [HAND] });
  await notHalt(a, true);
  const pforte = haltePforte(t, a.ereignisse);
  const lauf = a.planer({ now: NOW, force: true });
  await pforte.bis(1);
  await notHalt(a, false);
  await notHalt(a, true);
  pforte.frei[0]();
  await fertig(lauf);
  assert.equal(auto(a).length, 0);
});

test('Not-Halt immer wieder beim Laden: höchstens ein Ladeversuch je Aufruf, danach genau ein Nachholen', async (t) => {
  t.mock.method(console, 'error', () => {});
  t.mock.method(console, 'warn', () => {});
  const a = anlage(t, await neuesModul(), { regeln: [HAND] });
  let laden = 0;
  let geloest = 0;
  globalThis.__highsGate = {
    onLoad: async () => { laden++; if (laden <= 20) { await notHalt(a, true); await notHalt(a, false); throw new Error('lädt nicht'); } },
    onSolve: () => { geloest++; },
  };
  t.after(() => { globalThis.__highsGate = null; });
  for (let i = 1; i <= 20; i++) {
    await fertig(a.planer({ now: NOW, force: i === 1 }));
    assert.equal(laden, i, 'ein Ladeversuch je Aufruf');
  }
  assert.equal(auto(a).length, 0);
  await fertig(a.planer({ now: NOW }));
  assert.deepEqual([laden, geloest, auto(a).length], [21, 1, 2]);
  await fertig(a.planer({ now: NOW }));
  assert.deepEqual([laden, geloest], [21, 1]);
});

// --- Ein Schritt: kein Warten zwischen Sperrprüfung und Speichern ------------------

test('ein Schritt: mit geladenem Löser und Greedy ist beim Rückkehren des Aufrufs schon alles gespeichert', async (t) => {
  for (const engine of ['milp', 'greedy']) {
    const modul = await neuesModul();
    if (engine === 'milp') await ladeLoeser(t, modul);
    const a = anlage(t, modul, { engine });
    const lauf = a.planer({ now: NOW, force: true });
    assert.equal(auto(a).length, 2, `${engine}: gesetzt, bevor irgendetwas anderes laufen kann`);
    assert.deepEqual(a.ereignisse, ['gespeichert']);
    pruefePlatte(a);
    a.cfg.schedule.smallMarketAutomation.enabled = false;
    const aus = a.planer({ now: NOW });
    assert.equal(auto(a).length, 0);
    await fertig(Promise.all([lauf, aus]));
  }
});

for (const weg of WEGE) {
  test(`ein Schritt (${weg}): bis zum Speichern entsteht kein Promise, Timer oder Dateizugriff im Hintergrund`, async (t) => {
    const modul = await neuesModul();
    if (weg === 'geladen') await ladeLoeser(t, modul);
    const a = anlage(t, modul, { engine: weg === 'greedy' ? 'greedy' : 'milp' });
    let aktiv = false;
    let entstanden = [];
    const hook = createHook({ init: (_id, typ) => { if (aktiv) entstanden.push(typ); } }).enable();
    t.after(() => hook.disable());
    let durchgang = 0;
    // Zählt ab dem ersten Config-Zugriff eines Durchgangs (dort beginnt er) bis nach dem Speichern.
    const starte = () => { entstanden = []; aktiv = true; durchgang++; a.onCfg = null; };
    a.onGespeichert = () => { aktiv = false; };
    if (weg === 'laden') {
      const pforte = haltePforte(t, a.ereignisse);
      const lauf = a.planer({ now: NOW, force: true });
      await pforte.bis(1);
      a.onCfg = starte;
      pforte.frei[0]();
      await fertig(lauf);
    } else {
      a.onCfg = starte;
      await fertig(a.planer({ now: NOW, force: true }));
    }
    assert.deepEqual([durchgang, aktiv], [1, false], 'vom ersten Zugriff bis zum Speichern beobachtet');
    assert.equal(auto(a).length, 2);
    assert.deepEqual(entstanden, []);
  });
}

test('ein Schritt: die Funktionen darin und alles, was sie aufrufen, sind synchron', () => {
  const lies = (f) => fs.readFileSync(new URL(`../${f}`, import.meta.url), 'utf8');
  const WARTEN = /\bawait\b|\basync\b|\bPromise\b|\.then\(/;
  const ohneKommentare = (s) => s.replace(/\/\*[\s\S]*?\*\//g, '').replace(/(^|\s)\/\/.*$/gm, '$1');
  const funktion = (datei, name) => {
    const m = new RegExp(`^( *)((?:export )?(?:async )?function ${name}\\([\\s\\S]*?^)\\1\\}`, 'm').exec(lies(datei));
    assert.ok(m, `${datei}: ${name} nicht gefunden`);
    return ohneKommentare(m[2]);
  };
  for (const [datei, namen] of [
    ['market-automation-builder.js', ['replanNow', 'buildRulesSync', 'computeDefaultDischargeSlots', 'buildDefaultAutomationChain', 'formatLocalHHMM', 'normalizeForecastRows', 'withPlantBattery', 'resolvePlantBattery', 'buildNeedsRegeneration', 'isEosFallbackActive']],
    ['milp-optimizer.js', ['pickMilpPlanSync', 'loadedMilpSolver', 'estimateSlotRevenueCt']],
    ['services/inverter-efficiency/calibrator.js', ['effectiveInverterCurve']],
    ['server-utils.js', ['berlinDateString']],
    ['server.js', ['persistConfig', 'saveRules', 'persistOptimizerRules', 'retryFailedRuleSave', 'normalizeManualScheduleRules', 'getManualScheduleRules', 'saveAndApplyConfig', 'applyLoadedConfig', 'getSunTimesCacheForPlanning', 'getSmallMarketAutomationLocation']],
  ]) for (const name of namen) assert.doesNotMatch(funktion(datei, name), WARTEN, `${datei}: ${name}`);
  for (const datei of ['small-market-automation.js', 'sun-times-cache.js', 'sun-times-compute.js', 'util.js', 'tz-fast.js', 'schedule-runtime.js', 'services/optimizer/rule-store.js', 'config-model.js']) {
    assert.doesNotMatch(ohneKommentare(lies(datei)), WARTEN, datei);
  }
});

// --- Gegenkontrollen ohne Änderung (Werte wie auf der Basis 6bdbc5c5) -------------------

for (const weg of WEGE) {
  test(`Gegenkontrolle ${weg}: ohne Änderung dasselbe Ergebnis wie bisher`, async (t) => {
    t.mock.timers.enable({ apis: ['Date'], now: NOW });
    const modul = await neuesModul();
    if (weg === 'geladen') await ladeLoeser(t, modul);
    const a = anlage(t, modul, { engine: weg === 'greedy' ? 'greedy' : 'milp' });
    await fertig(a.planer({ now: NOW, force: true }));
    assert.deepEqual(a.state.schedule.rules.map((r) => r.id), ['alt', 'm1', `sma-${at('17:30')}-1`, `sma-${at('18:00')}-2`]);
    assert.deepEqual(autoPlan(a), [['17:30', -4000], ['18:00', -3600]]);
    const s = a.state.schedule.smallMarketAutomation;
    assert.deepEqual([s.lastRunDate, s.lastOutcome, s.generatedRuleCount, s.lastPriceSlotCount, s.availableEnergyKwh, s.plan.computedAt],
      ['2026-01-15', 'generated', 2, 6, 1.9, new Date(NOW).toISOString()]);
    assert.deepEqual(a.logs.map((l) => l.e), ['sma_plan_applied']);
    assert.deepEqual(a.ereignisse, ['gespeichert']);
    pruefePlatte(a);
  });
}

test('Gegenkontrolle: ohne freie Slots wird der Löser gar nicht geladen', async (t) => {
  const a = anlage(t, await neuesModul(), { preise: [] });
  haltePforte(t, a.ereignisse);
  await fertig(a.planer({ now: NOW, force: true }));
  assert.deepEqual(a.ereignisse, ['gespeichert']);
  assert.equal(a.state.schedule.smallMarketAutomation.lastOutcome, 'no_slots');
});
