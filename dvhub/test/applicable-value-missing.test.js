// test/applicable-value-missing.test.js — fehlende anzulegende Werte (AW) und Marktwerte bleiben
// unbekannt und werden nie zu 0 ct (M34, C4). Number(null) ist 0: Eine Anlage ohne BNetzA-Wert galt
// so als aufgelöst mit 0 ct, ein fehlender Marktwert ergab den vollen AW als Prämie.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHistoryRuntime, summarizeWeightedApplicableValue } from '../history-runtime.js';
import { createBundesnetzagenturApplicableValueService, selectApplicableValueCtKwh } from '../bundesnetzagentur-applicable-values.js';
import { createEnergyChartsMarketValueService, fetchCentralSolarMarketValues, fetchEnergyChartsSolarMarketValues } from '../energy-charts-market-values.js';
import { CONFIRMED_ZERO_SUFFIX, finiteOrNull, solarMarketValueSource, summarizeSolarMarketValueRows } from '../util.js';

const REF = {
  updatedAt: '2026-11-29T12:00:00.000Z',
  applicableValueTiersByMonth: { '2024-05': [{ upToKwp: 10, ctKwh: 8 }, { upToKwp: 40, ctKwh: 7 }] },
  fullFeedApplicableValueTiersByMonth: {}
};
// Wie der echte Dienst: getApplicableValueCtKwh liefert null, wenn der Monat fehlt.
const bnetza = (ref = REF) => ({
  updatedAt: ref.updatedAt ?? null,
  applicableValueCtKwhByMonth: {},
  getApplicableValueCtKwh: (a) => selectApplicableValueCtKwh(ref, a)
});
const bekannt = { kwp: 10, commissionedAt: '2024-05-01' };
const fehlt = { kwp: 24.2, commissionedAt: '2019-05-01' };

test('BNetzA-Monat fehlt: AW unbekannt statt 0 ct, Anlage nicht aufgelöst, Monat genannt', () => {
  const r = summarizeWeightedApplicableValue({ pvPlants: [fehlt], applicableValueSummary: bnetza() });
  assert.equal(r.weightedApplicableValueCtKwh, null);
  assert.equal(r.resolvedPlantCount, 0);
  assert.equal(r.status, 'aw_month_missing');
  assert.deepEqual(r.missingMonths, ['2019-05']);
});

test('eine von mehreren Anlagen ohne Wert: kein Durchschnitt, jeder fehlende Monat einmal', () => {
  const spaet = { kwp: 5, commissionedAt: '2018-01-01' };
  const r = summarizeWeightedApplicableValue({ pvPlants: [bekannt, fehlt, fehlt, spaet], applicableValueSummary: bnetza() });
  assert.equal(r.weightedApplicableValueCtKwh, null);
  assert.equal(r.configuredPlantCount, 4);
  assert.equal(r.resolvedPlantCount, 1);
  assert.deepEqual(r.missingMonths, ['2018-01', '2019-05']);
});

for (const leer of [null, undefined, '', '  ', 'abc', Number.NaN, false]) {
  test(`Wert ${JSON.stringify(leer) ?? 'undefined'} ist kein AW von 0 ct (Funktion und Monatsliste)`, () => {
    const plant = { kwp: 10, commissionedAt: '2024-05-01' };
    for (const summary of [
      { updatedAt: 'x', getApplicableValueCtKwh: () => leer },
      { updatedAt: 'x', applicableValueCtKwhByMonth: { '2024-05': leer } }
    ]) {
      const r = summarizeWeightedApplicableValue({ pvPlants: [plant], applicableValueSummary: summary });
      assert.equal(r.weightedApplicableValueCtKwh, null);
      assert.equal(r.status, 'aw_month_missing');
    }
  });
}

test('eine echte 0 bleibt 0, ein bekannter Wert bleibt gleich', () => {
  const null0 = summarizeWeightedApplicableValue({ pvPlants: [bekannt], applicableValueSummary: { updatedAt: 'x', getApplicableValueCtKwh: () => 0 } });
  assert.equal(null0.weightedApplicableValueCtKwh, 0);
  assert.equal(null0.status, 'ok');
  const r = summarizeWeightedApplicableValue({ pvPlants: [{ ...bekannt, kwp: 20 }], applicableValueSummary: bnetza() });
  // M34 C5: plantRates je Anlage für die Null-Grenze je Anlage (E6).
  assert.deepEqual(r, { weightedApplicableValueCtKwh: 7.5, configuredPlantCount: 1, resolvedPlantCount: 1, status: 'ok', missingMonths: [], plantRates: [{ awCtKwh: 7.5, weight: 20 }] });
});

test('Gründe: keine Anlage, keine Größe, noch keine BNetzA-Werte, AW von Hand', () => {
  const status = (pvPlants, summary = bnetza(), override = null) =>
    summarizeWeightedApplicableValue({ pvPlants, applicableValueSummary: summary, applicableValueOverrideCtKwh: override });
  assert.equal(status([]).status, 'commissioning_missing');
  assert.equal(status([{ commissionedAt: '2024-05-01', kwp: null }]).status, 'size_missing');
  // M34 C5: Anlage mit Größe, aber ohne Inbetriebnahme → der Grund ist die fehlende Inbetriebnahme.
  assert.equal(status([{ kwp: 24.2 }]).status, 'commissioning_missing');
  assert.equal(status([{ kwp: 24.2, commissionedAt: '' }, bekannt]).status, 'commissioning_missing');
  assert.equal(status([bekannt], { updatedAt: null, applicableValueCtKwhByMonth: {}, getApplicableValueCtKwh: () => null }).status, 'aw_data_missing');
  assert.equal(status([bekannt], null).status, 'aw_data_missing');
  const hand = status([fehlt], bnetza(), 7.5);
  assert.equal(hand.weightedApplicableValueCtKwh, 7.5);
  assert.equal(hand.status, 'override');
});

function historie({ pvPlants, applicableValueOverrideCtKwh = null, summary = bnetza() }) {
  const ts = '2026-10-10T10:00:00.000Z';
  return createHistoryRuntime({
    store: {
      listAggregatedEnergySlots: () => [{ ts, importKwh: 0, exportKwh: 60, pvKwh: 80, gridKwh: 0, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20 }],
      listPriceSlots: () => [{ ts, priceCtKwh: 5, priceEurMwh: 50 }]
    },
    getPricingConfig: () => ({ pvPlants, applicableValueOverrideCtKwh, marketValueMode: 'monthly', dvCostMonthlyEur: 8.5 }),
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: { '2026-10': 13.39 }, annualCtKwhByYear: {} }),
    getApplicableValueSummary: () => summary,
    getCurrentDate: () => '2026-11-29'
  }).getSummary({ view: 'month', date: '2026-10-10' });
}

test('Historie, Monat ohne BNetzA-Wert: keine Prämie und keine negative Vergütung, Grund steht dabei', async () => {
  const { kpis, meta } = await historie({ pvPlants: [fehlt] });
  assert.equal(kpis.weightedApplicableValueCtKwh, null);
  assert.equal(kpis.marketPremiumEur, null);
  assert.equal(kpis.marketPremiumCtKwh, null);
  assert.equal(kpis.hypSurplusFeedInEur, null);
  assert.equal(kpis.hypSurplusFeedInCtKwh, null); // vorher −0,40 ct/kWh
  assert.equal(kpis.hypFullFeedInEur, null);
  assert.deepEqual(meta.applicableValue, {
    status: 'aw_month_missing', missingMonths: ['2019-05'], fullFeedStatus: 'aw_month_missing', fullFeedMissingMonths: ['2019-05']
  });
});

test('Historie: AW von Hand ersetzt nur die Teileinspeisung, der Grund für die Volleinspeisung bleibt', async () => {
  const ohne = await historie({ pvPlants: [], applicableValueOverrideCtKwh: 7 });
  assert.equal(ohne.kpis.weightedApplicableValueCtKwh, 7);
  assert.deepEqual(ohne.meta.applicableValue, {
    status: 'override', missingMonths: [], fullFeedStatus: 'commissioning_missing', fullFeedMissingMonths: []
  });
  const monat = await historie({ pvPlants: [fehlt], applicableValueOverrideCtKwh: 7 });
  assert.equal(monat.meta.applicableValue.status, 'override');
  assert.equal(monat.meta.applicableValue.fullFeedStatus, 'aw_month_missing');
  assert.deepEqual(monat.meta.applicableValue.fullFeedMissingMonths, ['2019-05']);
  const gut = await historie({ pvPlants: [bekannt] });
  assert.equal(gut.meta.applicableValue.status, 'ok');
  assert.equal(gut.meta.applicableValue.fullFeedStatus, 'ok'); // Rückfall auf Teileinspeisung wie bisher
});

test('echter BNetzA-Dienst ohne Werte: „noch keine Werte“, nicht „Monat fehlt“', () => {
  const service = createBundesnetzagenturApplicableValueService({ cachePath: null, fetchImpl: async () => { throw new Error('kein Netz im Test'); } });
  const r = summarizeWeightedApplicableValue({ pvPlants: [bekannt], applicableValueSummary: service.getApplicableValueSummary({ year: 2026, pvPlants: [] }) });
  assert.equal(r.status, 'aw_data_missing');
});

test('finiteOrNull: fehlend ist nie 0, eine echte 0 bleibt 0', () => {
  for (const leer of [null, undefined, '', ' ', 'abc', true, false, [], {}, Number.NaN, Infinity]) {
    assert.equal(finiteOrNull(leer), null);
  }
  assert.equal(finiteOrNull(0), 0);
  assert.equal(finiteOrNull('7.5'), 7.5);
  assert.equal(finiteOrNull(-0.125), -0.125);
});

test('Marktwerte: null und leer fehlen; 0 ist bei amtlichen Monaten und beim laufenden Wert echt, bei Energy-Charts nicht', async () => {
  const central = await fetchCentralSolarMarketValues({
    year: 2026, baseUrl: 'http://127.0.0.1:9',
    fetchImpl: async () => ({ ok: true, json: async () => ({
      monthlyCtKwhByMonth: { '2026-07': -0.5, '2026-08': 0, '2026-09': 8.177, '2026-10': '13.39', '2026-11': null, '2026-12': '' },
      annualCtKwhByYear: { 2026: null }, runningAnnualCtKwh: ''
    }) })
  });
  assert.deepEqual(central.monthlyCtKwhByMonth, { '2026-07': -0.5, '2026-08': 0, '2026-09': 8.177, '2026-10': 13.39 });
  assert.deepEqual(Object.keys(central.monthlySourceByMonth), ['2026-07', '2026-08', '2026-09', '2026-10']);
  assert.deepEqual(central.annualCtKwhByYear, {});
  assert.equal(central.runningAnnualCtKwh, null);

  const ec = await fetchEnergyChartsSolarMarketValues({ year: 2026, fetchImpl: ecFetch });
  assert.deepEqual(ec.monthlyCtKwhByMonth, { '2026-01': 11.019 });
  assert.deepEqual(ec.annualCtKwhByYear, { 2025: 4.508 });

  const laufend0 = await fetchCentralSolarMarketValues({
    year: 2026, baseUrl: 'http://127.0.0.1:9',
    fetchImpl: async () => ({ ok: true, json: async () => ({ annualCtKwhByYear: { 2025: 0 }, runningAnnualCtKwh: 0 }) })
  });
  assert.equal(laufend0.runningAnnualCtKwh, 0);
  assert.deepEqual(laufend0.annualCtKwhByYear, {}); // Jahreswert kommt von Energy-Charts
});

// Energy-Charts liefert null für noch nicht veröffentlichte Werte; netztransparenz ist nicht erreichbar.
async function ecFetch(url) {
  if (String(url).includes('netztransparenz')) throw new Error('ECONNRESET');
  return { ok: true, json: async () => (String(url).includes('month_cent_kwh_')
    ? [{ name: { de: 'Marktwert Solar' }, data: [11.019, null, '', 0] }]
    : [{ name: { de: 'Jahresmarktwert Solar' }, xAxisValues: [2024, 2025, 2026], data: [0, 4.508, null] }]) };
}

// Speicher wie die echten Datenbanken: Zeilen je scope/key, Lesen über summarizeSolarMarketValueRows.
function speicher(rows = []) {
  const map = new Map(rows.map((r) => [`${r.scope}:${r.key}`, r]));
  return {
    map,
    listSolarMarketValuesForYear: async () => ({ hasAny: map.size > 0, hasComplete: false, summary: summarizeSolarMarketValueRows([...map.values()]), attempt: null }),
    upsertSolarMarketValue: async (row) => { map.set(`${row.scope}:${row.key}`, row); },
    markSolarMarketValueAttempt: async () => {}
  };
}
const dienst = (marketValueStore) => createEnergyChartsMarketValueService({
  marketValueStore, fetchImpl: ecFetch, nowIso: () => '2026-11-29T12:00:00.000Z',
  getCentralBaseUrl: () => 'http://127.0.0.1:9', centralFetchImpl: async () => { throw new Error('dvhub.online nicht erreichbar'); }
});

test('direkte Quelle: kein laufender Jahreswert wird als 0 gespeichert', async () => {
  const store = speicher();
  const s = await dienst(store).getSolarMarketValueSummary({ year: 2026 });
  assert.equal(store.map.has('running:2026'), false);
  assert.equal(s.runningAnnualCtKwh, null);
  assert.ok([...store.map.values()].every((r) => r.ctKwh !== 0));
});

test('dvhub.online fällt aus: der laufende Wert 5,784 bleibt gespeichert und in der Antwort', async () => {
  const store = speicher([{ scope: 'running', key: '2026', ctKwh: 5.784 }]);
  const s = await dienst(store).getSolarMarketValueSummary({ year: 2026 });
  assert.equal(store.map.get('running:2026').ctKwh, 5.784);
  assert.equal(s.runningAnnualCtKwh, 5.784);
});

test('gespeicherte 0: ohne Bestätigung fehlt sie, mit Bestätigung gilt sie', () => {
  const zeilen = (zusatz) => [
    { scope: 'monthly', key: '2026-10', ctKwh: 13.39, source: 'netztransparenz' },
    { scope: 'monthly', key: '2026-11', ctKwh: 0, source: `netztransparenz${zusatz}` },
    { scope: 'annual', key: '2025', ctKwh: 4.508, source: 'energy_charts' },
    { scope: 'annual', key: '2026', ctKwh: 0, source: 'energy_charts' },
    { scope: 'running', key: '2026', ctKwh: 0, source: `dvhub_online${zusatz}` },
    { scope: 'running', key: '2026', ctKwh: null }
  ];
  assert.deepEqual(summarizeSolarMarketValueRows(zeilen('')), {
    monthlyCtKwhByMonth: { '2026-10': 13.39 }, annualCtKwhByYear: { 2025: 4.508 }
  });
  assert.deepEqual(summarizeSolarMarketValueRows(zeilen(CONFIRMED_ZERO_SUFFIX)), {
    monthlyCtKwhByMonth: { '2026-10': 13.39, '2026-11': 0 }, annualCtKwhByYear: { 2025: 4.508 }, runningAnnualCtKwh: 0
  });
  assert.equal(solarMarketValueSource(0, 'netztransparenz'), 'netztransparenz:confirmed-zero');
  assert.equal(solarMarketValueSource(5.784, 'dvhub_online'), 'dvhub_online');
});
