// test/history-marktpraemie-anzeige.test.js — M34 C6: linke Karte, „Tatsächlich (DV)“ und „Gesamteinnahmen“
// zeigen dieselbe Zahl des Servers; ohne Wert steht der Grund dort, nie „0,00 €“; kein zweiter Abruf.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

function loadPage() {
  const source = fs.readFileSync(fileURLToPath(new URL('../public/history.js', import.meta.url)), 'utf8');
  const elements = new Map();
  const el = () => ({
    value: '', hidden: true, innerHTML: '', textContent: '', style: {}, dataset: {},
    classList: { add() {}, remove() {}, toggle() {}, contains: () => false },
    addEventListener() {}, setAttribute() {}, querySelector: () => null, querySelectorAll: () => [], appendChild() {},
  });
  const fetches = [];
  const sandbox = {
    console, URL, setTimeout, clearTimeout, setInterval: () => 0,
    fetch: (...a) => { fetches.push(a); return new Promise(() => {}); },
    window: { __DVHUB_HISTORY_TEST__: true, DVhubCommon: { apiFetch: (...a) => { fetches.push(a); return new Promise(() => {}); } } },
    document: {
      readyState: 'complete', documentElement: { style: { setProperty() {} } },
      getElementById(id) { if (!elements.has(id)) elements.set(id, el()); return elements.get(id); },
      addEventListener() {}, querySelectorAll: () => [], querySelector: () => null,
    },
  };
  sandbox.globalThis = sandbox;
  sandbox.window.fetch = sandbox.fetch;
  vm.createContext(sandbox);
  try { vm.runInContext(source, sandbox, { filename: 'history.js' }); } catch { /* Bootstrap braucht einen Browser */ }
  return { sandbox, text: (id) => sandbox.document.getElementById(id).textContent, el: (id) => sandbox.document.getElementById(id), fetches };
}

const summary = (kpis, meta) => ({
  view: 'month', range: { startDate: '2026-11-01', endDateExclusive: '2026-12-01' },
  kpis: { exportKwh: 83.69, exportRevenueEur: 4, importKwh: 0, ...kpis },
  meta: { applicableValue: { status: 'ok', fullFeedStatus: 'ok' }, ...meta },
  rows: [], slots: [], charts: {},
});

test('Eine Zahl in allen drei Anzeigen, vorläufig gekennzeichnet, kein zweiter Abruf', () => {
  const page = loadPage();
  page.sandbox.renderKpis(summary(
    { marketPremiumEur: 1.02, marketPremiumCtKwh: 1.22, periodMarketValueCtKwh: 5.78, weightedApplicableValueCtKwh: 7, premiumEligibleExportKwh: 83.69, dvRevenueEur: 5.02, dvRevenueCtKwh: 6, hypFullFeedInEur: 3, hypSurplusFeedInEur: 2 },
    { marketPremium: { source: 'running_annual', provisional: true, runningMonths: 10, marketValueMode: 'annual', reason: null } }
  ));
  assert.equal(page.text('historyKpiMarketPremium'), '1,02 €');
  assert.equal(page.text('historyKpiDvMarketPremiumEur'), '1,02 €');
  assert.equal(page.text('historyKpiBilanzMarketRevenue'), '1,02 €');
  assert.equal(page.text('historyPremiumMarketValueLabel'), 'Jahresmarktwert, vorläufig, laufend (10 Monate)');
  assert.match(page.text('historyPremiumHint'), /laufender Jahresmarktwert \(10 Monate\)/);
  assert.equal(page.el('historyPremiumHint').hidden, false);
  assert.equal(page.fetches.length, 0, 'keine Jahresansicht nachladen');
});

test('Ohne Inbetriebnahme: Grund statt 0,00 €, Marktwert sichtbar, Link zu Meine Anlage', () => {
  const page = loadPage();
  page.sandbox.renderKpis(summary(
    { marketPremiumEur: null, marketPremiumCtKwh: null, periodMarketValueCtKwh: 5.78, weightedApplicableValueCtKwh: null, premiumEligibleExportKwh: 83.69, dvRevenueEur: 4, hypFullFeedInEur: null, hypSurplusFeedInEur: null },
    { marketPremium: { source: 'running_annual', provisional: true, runningMonths: 10, reason: 'commissioning_missing' },
      applicableValue: { status: 'commissioning_missing', fullFeedStatus: 'commissioning_missing', fullFeedMissingMonths: [] } }
  ));
  assert.equal(page.text('historyKpiMarketPremium'), 'Inbetriebnahme fehlt');
  assert.equal(page.text('historyKpiDvMarketPremiumEur'), 'Inbetriebnahme fehlt');
  assert.equal(page.text('historyKpiBilanzMarketRevenue'), 'Inbetriebnahme fehlt');
  assert.equal(page.text('historyKpiAnnualMarketValue').includes('5,78'), true);
  assert.equal(page.text('historyKpiHypFullFeedIn'), 'Nicht berechenbar, Inbetriebnahme fehlt');
  assert.match(page.text('historyPremiumHint'), /fehlt nur noch die Inbetriebnahme/);
  assert.equal(page.el('historyPremiumPlantLink').hidden, false);
});

test('Volleinspeisung ohne Wert für einen Monat: Monat steht dabei', () => {
  const page = loadPage();
  page.sandbox.renderKpis(summary(
    { marketPremiumEur: 0, marketPremiumCtKwh: 0, periodMarketValueCtKwh: 13.39, weightedApplicableValueCtKwh: 7, premiumEligibleExportKwh: 10, dvRevenueEur: 4, hypFullFeedInEur: null },
    { marketPremium: { source: 'official_monthly', provisional: false, marketValueMode: 'monthly', reason: null },
      applicableValue: { status: 'ok', fullFeedStatus: 'aw_month_missing', fullFeedMissingMonths: ['2024-05'] } }
  ));
  assert.equal(page.text('historyKpiMarketPremium'), '0,00 €');
  assert.equal(page.text('historyKpiHypFullFeedIn'), 'Nicht berechenbar, kein Wert für 05/2024');
  assert.equal(page.el('historyPremiumPlantLink').hidden, true);
});

test('Codex d6a0ad59: Jahresmodus „mixed“ vorläufig nennt den laufenden Jahreswert, nicht einen fehlenden Monatswert', () => {
  const page = loadPage();
  page.sandbox.renderKpis({ ...summary(
    { marketPremiumEur: 3, marketPremiumCtKwh: 1.5, periodMarketValueCtKwh: 5, weightedApplicableValueCtKwh: 7, premiumEligibleExportKwh: 200, dvRevenueEur: 9 },
    { marketPremium: { source: 'mixed', provisional: true, marketValueMode: 'annual', reason: null } }
  ), view: 'all' });
  assert.match(page.text('historyPremiumHint'), /laufender oder geschätzter Jahresmarktwert/);
  assert.doesNotMatch(page.text('historyPremiumHint'), /Monatsmarktwert fehlt/);
});
