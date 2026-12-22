// test/market-premium-history.test.js — Übergabe 02.12., M34: eine Marktprämie in allen Anzeigen der Historie.
// Linke Karte (kpis.marketPremiumCtKwh/periodMarketValueCtKwh), „Tatsächlich (DV)“ (kpis.dvRevenueEur) und
// „Gesamteinnahmen“ (kpis.marketPremiumEur) lesen dieselben Felder; der Browser rechnet nichts mehr nach.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHistoryRuntime, createHistoryApiHandlers } from '../history-runtime.js';

const plant = { kwpSource: 'plant', kwp: 24.2, premiumKwp: 24.2, commissionedAt: '2024-05-01' };
const aw = (ct) => ({ updatedAt: 'x', applicableValueCtKwhByMonth: { '2024-05': ct }, getApplicableValueCtKwh: ({ commissionedAt }) => (String(commissionedAt).startsWith('2024-05') ? ct : null) });

function runtime({ slots, prices, pvPlants = [plant], mode = 'annual', market, awCt = 7, today = '2026-11-29' }) {
  return createHistoryRuntime({
    store: {
      listAggregatedEnergySlots: ({ start, end }) => slots.filter((s) => s.ts >= start && s.ts < end),
      listPriceSlots: () => prices
    },
    getPricingConfig: () => ({ pvPlants, marketValueMode: mode, dvCostMonthlyEur: 0 }),
    getSolarMarketValueSummary: () => market,
    getApplicableValueSummary: () => aw(awCt),
    getCurrentDate: () => today
  });
}
const slot = (ts, exportKwh) => ({ ts, importKwh: 0, exportKwh, pvKwh: exportKwh, gridKwh: 0, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0 });
const NOV = '2026-11-10T10:00:00.000Z';
const market2026 = { monthlyCtKwhByMonth: { '2026-10': 13.39 }, annualCtKwhByYear: {}, runningAnnualCtKwh: 5.784 };

test('November, Jahresmodus, AW 7, laufend 5,784: alle drei Anzeigen 1,216 (1,22) und vorläufig', async () => {
  const r = runtime({ slots: [slot(NOV, 83.69)], prices: [{ ts: NOV, priceCtKwh: 5, priceEurMwh: 50 }], market: market2026 });
  for (const view of ['month', 'week', 'year']) {
    const { kpis, meta } = await r.getSummary({ view, date: '2026-11-10' });
    assert.equal(kpis.marketPremium.premiumCtKwhExact, 1.216, view);
    assert.equal(kpis.marketPremiumCtKwh, 1.22, view);
    assert.equal(kpis.marketPremiumEur, 1.02, view);
    assert.equal(kpis.periodMarketValueCtKwh, 5.78, view);
    assert.equal(meta.marketPremium.provisional, true, view);
    assert.equal(meta.marketPremium.source, 'running_annual', view);
    // DV-Karte rechnet mit demselben Betrag.
    assert.equal(kpis.dvRevenueEur, Math.round((kpis.exportRevenueEur + kpis.marketPremiumEur) * 100) / 100, view);
  }
});

test('Jahreswert kommt erst nach dem Laden: dieselbe Antwort, kein zweiter Abruf im Browser nötig', async () => {
  const handlers = createHistoryApiHandlers({
    historyRuntime: runtime({ slots: [slot(NOV, 83.69)], prices: [{ ts: NOV, priceCtKwh: 5, priceEurMwh: 50 }], market: { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} } }),
    telemetryEnabled: true,
    getSolarMarketValueSummary: async () => market2026
  });
  const a = await handlers.getSummary({ view: 'month', date: '2026-11-10' });
  const b = await handlers.getSummary({ view: 'month', date: '2026-11-10' });
  assert.equal(a.body.kpis.marketPremiumCtKwh, 1.22);
  assert.deepEqual(a.body.kpis.marketPremium, b.body.kpis.marketPremium);
});

test('Ohne Inbetriebnahme: Marktwert sichtbar, Grund statt 0,00 €', async () => {
  const r = runtime({ slots: [slot(NOV, 10)], prices: [{ ts: NOV, priceCtKwh: 5, priceEurMwh: 50 }], market: market2026, pvPlants: [{ kwpSource: 'plant', kwp: 24.2, premiumKwp: 24.2 }] });
  const { kpis, meta } = await r.getSummary({ view: 'month', date: '2026-11-10' });
  assert.equal(kpis.periodMarketValueCtKwh, 5.78);
  assert.equal(kpis.marketPremiumEur, null);
  assert.equal(meta.marketPremium.reason, 'commissioning_missing');
  assert.equal(meta.applicableValue.status, 'commissioning_missing');
});

test('Monatsmodus AW 7 / MW 13,39 → 0,00 €, keine negative Prämie', async () => {
  const OCT = '2026-10-10T10:00:00.000Z';
  const r = runtime({ slots: [slot(OCT, 100)], prices: [{ ts: OCT, priceCtKwh: 5, priceEurMwh: 50 }], market: market2026, mode: 'monthly' });
  const { kpis } = await r.getSummary({ view: 'month', date: '2026-10-10' });
  assert.equal(kpis.marketPremiumEur, 0);
  assert.equal(kpis.marketPremiumCtKwh, 0);
  assert.equal(kpis.periodMarketValueCtKwh, 13.39);
});

test('Woche über Neujahr und „Alle“: jedes Jahr mit seinem eigenen Marktwert (Lader für weitere Jahre)', async () => {
  const DEC = '2025-12-31T10:00:00.000Z'; const JAN = '2026-01-01T10:00:00.000Z';
  const rt = runtime({ slots: [slot(DEC, 100), slot(JAN, 100)], prices: [{ ts: DEC, priceCtKwh: 5, priceEurMwh: 50 }, { ts: JAN, priceCtKwh: 5, priceEurMwh: 50 }], market: market2026, today: '2026-11-29' });
  const loader = async (year) => (year === 2025 ? { annualCtKwhByYear: { 2025: 4.508 }, monthlyCtKwhByMonth: {} } : market2026);
  const week = await rt.getSummary({ view: 'week', date: '2026-01-01', solarMarketValues: market2026, loadSolarMarketValues: loader });
  assert.equal(week.kpis.marketPremiumEur, Math.round((100 * (7 - 4.508) + 100 * (7 - 5.784)) / 100 * 100) / 100);
  assert.equal(week.meta.marketPremium.source, 'mixed');
  const ohneLader = await rt.getSummary({ view: 'week', date: '2026-01-01', solarMarketValues: market2026 });
  assert.equal(ohneLader.kpis.marketPremiumEur, null, 'ohne Wert für 2025 keine erfundene Prämie');
  assert.equal(ohneLader.meta.marketPremium.reason, 'market_value_missing');
});

test('Codex 36811eee: „Alle“ lädt nur Jahre mit Daten, nicht ab 2015', async () => {
  const rt = runtime({ slots: [slot(NOV, 10)], prices: [{ ts: NOV, priceCtKwh: 5, priceEurMwh: 50 }], market: market2026 });
  const asked = [];
  await rt.getSummary({ view: 'all', date: '2026-11-10', solarMarketValues: market2026, loadSolarMarketValues: async (y) => { asked.push(y); return {}; } });
  assert.deepEqual(asked, []);
});
