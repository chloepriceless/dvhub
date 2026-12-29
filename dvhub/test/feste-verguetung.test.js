// Issue #49: fester Einspeisesatz in den Einstellungen und auf der Historie-Seite.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { loadSettingsPage } from './helpers/settings-page.js';

const read = (p) => fs.readFileSync(fileURLToPath(new URL(p, import.meta.url)), 'utf8');
const definition = JSON.parse(read('../../crates/dvhub-api/data/config-definition.json')).definition;
const RATE = 'optimizer.tariff.feedInCtKwh';

/** Seite laden, Felder zeichnen, Eingaben machen (je Runde wie beim Tippen in den Entwurf), Speichern auslesen. */
function save(config, ...rounds) {
  const { context, inputs } = loadSettingsPage();
  context.__p = { config, effectiveConfig: config, definition, meta: {} };
  vm.runInContext('loadConfigPayloadState(__p)', context);
  for (const field of definition.fields.filter((f) => f.path.startsWith('optimizer.tariff.feedIn'))) {
    const model = context.buildFieldRenderModel(field);
    const input = context.createConfigInput(field, model.value, model.inherited);
    inputs.set(input.id, input);
  }
  for (const edits of rounds) {
    for (const [path, value] of Object.entries(edits)) inputs.get(context.fieldId(path)).value = value;
    vm.runInContext('syncRenderedFieldsToDraft()', context);
  }
  return JSON.parse(JSON.stringify(vm.runInContext('collectConfigFromForm()', context))).optimizer.tariff;
}

test('Satz eintragen speichert den angezeigten Modus „Fest“ mit', () => {
  assert.deepEqual(save({}, { [RATE]: '28.74' }), { feedInCtKwh: 28.74, feedInMode: 'fixed' });
});

test('Nur das Datum ändern speichert „Fest“ ebenfalls mit', () => {
  const FROM = 'optimizer.tariff.feedInValidFrom';
  assert.deepEqual(save({ optimizer: { tariff: { feedInCtKwh: 9 } } }, { [FROM]: '2026-04-16' }),
    { feedInCtKwh: 9, feedInValidFrom: '2026-04-16', feedInMode: 'fixed' });
  // Ohne Satz gibt es nichts, was ab dem Datum gelten könnte.
  assert.deepEqual(save({}, { [FROM]: '2026-04-16' }), { feedInValidFrom: '2026-04-16' });
});

test('Datum setzen und wieder leeren speichert kein „Fest“ mit', () => {
  const FROM = 'optimizer.tariff.feedInValidFrom';
  assert.equal(save({ optimizer: { tariff: { feedInCtKwh: 9 } } }, { [FROM]: '2026-04-16' }, { [FROM]: '' }).feedInMode, undefined);
});

test('Ohne Eingabe wird nichts festgeschrieben, auch kein Modus zu einem alten Satz', () => {
  assert.equal(save({}), undefined);
  assert.deepEqual(save({ optimizer: { tariff: { feedInCtKwh: 9 } } }), { feedInCtKwh: 9 });
  assert.deepEqual(save({ optimizer: { tariff: { feedInMode: 'spot' } } }), { feedInMode: 'spot' });
});

test('Satz und Datum erscheinen nur ohne Direktvermarktung', () => {
  const { context } = loadSettingsPage();
  const visible = (config) => {
    context.__p = { config, effectiveConfig: config, definition, meta: {} };
    vm.runInContext('loadConfigPayloadState(__p)', context);
    return [RATE, 'optimizer.tariff.feedInValidFrom'].map((p) => context.isFieldVisible(definition.fields.find((f) => f.path === p)));
  };
  assert.deepEqual(visible({}), [true, true]);
  assert.deepEqual(visible({ optimizer: { tariff: { feedInMode: 'fixed' } } }), [true, true]);
  assert.deepEqual(visible({ optimizer: { tariff: { feedInMode: 'spot' } } }), [false, false]);
});

function historyPage() {
  const elements = new Map();
  const el = () => ({ value: '', hidden: true, innerHTML: '', textContent: '', style: {}, dataset: {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    addEventListener() {}, setAttribute() {}, querySelector: () => null, querySelectorAll: () => [], appendChild() {} });
  const never = () => new Promise(() => {});
  const sandbox = {
    console, URL, setTimeout, clearTimeout, setInterval: () => 0, fetch: never,
    window: { __DVHUB_HISTORY_TEST__: true, DVhubCommon: { apiFetch: never } },
    document: { readyState: 'complete', documentElement: { style: { setProperty() {} } }, addEventListener() {},
      getElementById(id) { if (!elements.has(id)) elements.set(id, el()); return elements.get(id); },
      querySelectorAll: () => [], querySelector: () => null },
  };
  sandbox.globalThis = sandbox;
  vm.createContext(sandbox);
  try { vm.runInContext(read('../public/history.js'), sandbox); } catch { /* Bootstrap braucht einen Browser */ }
  return { render: sandbox.renderKpis, text: (id) => sandbox.document.getElementById(id).textContent, hidden: (id) => sandbox.document.getElementById(id).hidden };
}

const month = (kpis) => ({ view: 'month', kpis: { exportKwh: 100, exportRevenueEur: 28.74, dvRevenueEur: 28.74, ...kpis },
  meta: { marketPremium: { reason: 'commissioning_missing' }, applicableValue: {} }, rows: [], slots: [], charts: {} });

test('Historie-Karte nennt den festen Satz statt Börse und Direktvermarktung', () => {
  const page = historyPage();
  page.render(month({ fixedFeedIn: { ctKwh: 28.74, validFrom: '2026-04-16', exportKwh: 100 }, dvRevenueEur: null, marketPremiumEur: null }));
  assert.equal(page.text('historyDvCardTitle'), 'Einspeisung');
  assert.equal(page.text('historyDvSpotRevenueLabel'), 'Einspeiseerlös');
  assert.equal(page.text('historyKpiDvNetAdvantage'), '—');
  assert.equal(page.text('historyPremiumHint'), 'Feste Einspeisevergütung 28,74 ct/kWh seit 16.04.2026. Dazu gibt es keine Marktprämie.');
  // Beim Wechsel auf einen Zeitraum mit Direktvermarktung steht wieder der alte Text.
  page.render(month({ marketPremiumEur: 1 }));
  assert.equal(page.text('historyDvCardTitle'), 'Direktvermarktung');
  assert.equal(page.text('historyDvSpotRevenueLabel'), 'Börsenerlös');
  assert.match(page.text('historyPremiumHint'), /Inbetriebnahme/);
});

test('Rein feste Vergütung: Karte ohne Marktprämie und Vergleich', () => {
  const page = historyPage();
  page.render(month({ fixedFeedIn: { ctKwh: 28.74, validFrom: null, exportKwh: 100 }, fixedFeedInCtKwh: 28.74, dvRevenueEur: null,
    exportPvRevenueEur: 28.74, exportPvCtKwh: 28.74 }));
  assert.equal(page.text('historyKpiDvRevenue').replace(/\s/g, ' '), '28,74 €');
  assert.match(page.text('historyKpiDvSpotPv'), /28,74/);
  assert.equal(page.hidden('historyDvPremiumSection'), true);
  assert.equal(page.hidden('historyDvHypSection'), true);
  assert.equal(page.hidden('historyDvCompareSection'), true);
  page.render(month({ marketPremiumEur: 1 }));
  assert.equal(page.hidden('historyDvPremiumSection'), false);
  assert.equal(page.hidden('historyDvCompareSection'), false);
});

test('Gemischter Zeitraum: eigener Hinweis und der Durchschnitt des Servers', () => {
  const page = historyPage();
  // 0,02 kWh zu 0 ct und 0,02 kWh zu 28,74 ct: Aus den gerundeten Summen kämen 25 ct heraus.
  page.render(month({ exportKwh: 0.04, exportRevenueEur: 0.01, dvRevenueEur: 0.01, avgSpotPriceCtKwh: 14.37,
    fixedFeedIn: { ctKwh: 28.74, validFrom: '2026-04-16', exportKwh: 0.02 } }));
  assert.match(page.text('historyKpiDvSpotRate'), /14,37/);
  assert.equal(page.text('historyPremiumHint'), 'Seit 16.04.2026 gilt die feste Einspeisevergütung von 28,74 ct/kWh, ab dann ohne Marktprämie.'
    + ' Für den anzulegenden Wert fehlt nur noch die Inbetriebnahme.');
});
