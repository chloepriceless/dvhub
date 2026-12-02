// test/market-premium.test.js — eine gemeinsame Marktprämie (M34, C5), Fälle aus der Übergabe 02.12.
import test from 'node:test';
import assert from 'node:assert/strict';
import { computeMarketPremium, mergeMarketValueSummaries, resolveMarketValue, isCheckedMonth, isCheckedYear } from '../services/market-premium.js';

const aw = (ct) => ({ status: 'ok', plantRates: [{ awCtKwh: ct, weight: 1 }] });
const mv2026 = (extra = {}) => mergeMarketValueSummaries([{ year: 2026, monthlyCtKwhByMonth: { '2026-10': 13.39, '2026-11': 3.1 }, runningAnnualCtKwh: 5.784, ...extra }]);

test('November im Jahresmodus, AW 7, laufend 5,784 → 1,216 (1,22), vorläufig', () => {
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2026-11', eligibleKwh: 83.69 }], applicableValue: aw(7), mv: mv2026() });
  assert.equal(r.premiumCtKwhExact, 1.216);
  assert.equal(r.premiumCtKwh, 1.22);
  assert.equal(r.premiumEur, 1.02);
  assert.equal(r.marketValueCtKwh, 5.784);
  assert.equal(r.marketValueKind, 'running_annual');
  assert.equal(r.provisional, true);
  assert.equal(r.runningMonths, 2, 'zählt die gespeicherten Monatswerte');
});

test('Ohne AW: Marktwert sichtbar, Grund statt 0', () => {
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2026-11', eligibleKwh: 50 }], applicableValue: { status: 'commissioning_missing' }, mv: mv2026() });
  assert.equal(r.marketValueCtKwh, 5.784);
  assert.equal(r.premiumEur, null);
  assert.equal(r.premiumCtKwh, null);
  assert.equal(r.reason, 'commissioning_missing');
});

test('Monatsmodus AW 7 / MW 13,39 → 0', () => {
  const r = computeMarketPremium({ mode: 'monthly', months: [{ month: '2026-10', eligibleKwh: 100 }], applicableValue: aw(7), mv: mv2026() });
  assert.equal(r.premiumEur, 0);
  assert.equal(r.premiumCtKwh, 0);
  assert.equal(r.marketValueKind, 'official_monthly');
  assert.equal(r.provisional, false);
});

test('Ein positiver und ein negativer Monat: Null-Grenze je Monat', () => {
  const mv = mergeMarketValueSummaries([{ year: 2026, monthlyCtKwhByMonth: { '2026-05': 5, '2026-06': 13.39 } }]);
  const r = computeMarketPremium({ mode: 'monthly', months: [{ month: '2026-05', eligibleKwh: 100 }, { month: '2026-06', eligibleKwh: 100 }], applicableValue: aw(7), mv });
  assert.equal(r.premiumEur, 2);
});

test('AW unter dem Jahresmarktwert → 0', () => {
  const mv = mergeMarketValueSummaries([{ year: 2025, annualCtKwhByYear: { 2025: 7.5 } }]);
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2025-06', eligibleKwh: 1000 }], applicableValue: aw(7), mv });
  assert.equal(r.premiumEur, 0);
  assert.equal(r.marketValueKind, 'official_annual');
});

test('Wechsel vom laufenden zum amtlichen Jahreswert', () => {
  const months = [{ month: '2026-11', eligibleKwh: 100 }];
  const vorher = computeMarketPremium({ mode: 'annual', months, applicableValue: aw(7), mv: mv2026() });
  const nachher = computeMarketPremium({ mode: 'annual', months, applicableValue: aw(7), mv: mv2026({ annualCtKwhByYear: { 2026: 5.9 } }) });
  assert.equal(vorher.provisional, true);
  assert.equal(nachher.premiumCtKwhExact, 1.1);
  assert.equal(nachher.provisional, false);
  assert.equal(nachher.marketValueKind, 'official_annual');
});

test('Monatsmodus ohne Monatswert: Rückfall auf den laufenden Jahreswert, vorläufig', () => {
  const r = computeMarketPremium({ mode: 'monthly', months: [{ month: '2026-12', eligibleKwh: 10 }], applicableValue: aw(7), mv: mv2026() });
  assert.equal(r.marketValueCtKwh, 5.784);
  assert.equal(r.marketValueKind, 'running_annual_fallback');
  assert.equal(r.provisional, true);
  assert.equal(r.premiumEur, 0.12);
});

test('Ein laufender Wert gilt nie für ein anderes Jahr', () => {
  assert.equal(resolveMarketValue({ mode: 'annual', monthKey: '2027-01', mv: mv2026() }), null);
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2027-01', eligibleKwh: 10 }], applicableValue: aw(7), mv: mv2026() });
  assert.equal(r.reason, 'market_value_missing');
  assert.equal(r.premiumEur, null);
});

test('Zwei Anlagen AW 8 und 5, MW 6, 1000 kWh → Null-Grenze je Anlage (E6): 10,00 €', () => {
  const mv = mergeMarketValueSummaries([{ year: 2025, annualCtKwhByYear: { 2025: 6 } }]);
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2025-06', eligibleKwh: 1000 }], applicableValue: { status: 'ok', plantRates: [{ awCtKwh: 8, weight: 10 }, { awCtKwh: 5, weight: 10 }] }, mv });
  assert.equal(r.premiumEur, 10);
  assert.equal(r.applicableValueCtKwh, 6.5);
});

test('Keine förderfähigen kWh: Satz sichtbar, 0,00 €', () => {
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2026-11', eligibleKwh: 0 }], applicableValue: aw(7), mv: mv2026() });
  assert.equal(r.premiumEur, 0);
  assert.equal(r.premiumCtKwhExact, 1.216);
});

test('Ungeprüfte Zeiträume rechnen wie bisher (ohne Null-Grenze) und sind gekennzeichnet', () => {
  assert.equal(isCheckedMonth('2013-08'), false);
  assert.equal(isCheckedMonth('2014-07'), false);
  assert.equal(isCheckedMonth('2014-08'), true);
  assert.equal(isCheckedMonth('2021-07'), false);
  assert.equal(isCheckedMonth('2021-08'), true);
  assert.equal(isCheckedYear(2021), false);
  assert.equal(isCheckedYear(2022), true);
  const mvM = mergeMarketValueSummaries([{ year: 2021, monthlyCtKwhByMonth: { '2021-03': 9, '2021-09': 9 } }]);
  const alt = computeMarketPremium({ mode: 'monthly', months: [{ month: '2021-03', eligibleKwh: 100 }], applicableValue: aw(7), mv: mvM });
  assert.equal(alt.premiumEur, -2);
  assert.equal(alt.unchecked, true);
  const neu = computeMarketPremium({ mode: 'monthly', months: [{ month: '2021-09', eligibleKwh: 100 }], applicableValue: aw(7), mv: mvM });
  assert.equal(neu.premiumEur, 0);
  assert.equal(neu.unchecked, false);
  const jahr = computeMarketPremium({ mode: 'annual', months: [{ month: '2021-09', eligibleKwh: 100 }], applicableValue: aw(7), mv: mergeMarketValueSummaries([{ year: 2021, annualCtKwhByYear: { 2021: 7.552 } }]) });
  assert.equal(jahr.unchecked, true, 'im Jahresmodus bleibt das ganze Jahr 2021 unverändert');
  assert.equal(jahr.premiumEur, -0.55);
});

test('„Alle“: jedes Jahr mit seinem eigenen Marktwert', () => {
  const mv = mergeMarketValueSummaries([{ year: 2025, annualCtKwhByYear: { 2025: 4.508 } }, { year: 2026, runningAnnualCtKwh: 5.784 }]);
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2025-06', eligibleKwh: 100 }, { month: '2026-06', eligibleKwh: 100 }], applicableValue: aw(7), mv });
  assert.equal(r.premiumEur, round2((100 * (7 - 4.508) + 100 * (7 - 5.784)) / 100));
  assert.equal(r.marketValueKind, 'mixed');
  assert.equal(r.provisional, true);
});
function round2(v) { return Math.round(v * 100) / 100; }

test('Codex 36811eee: ein laufender Wert 0 oder negativ bleibt gültig (nicht „fehlt“)', () => {
  const mv = mergeMarketValueSummaries([{ year: 2026, runningAnnualCtKwh: 0 }, { year: 2027, runningAnnualCtKwh: -0.5 }]);
  assert.equal(mv.runningAnnualCtKwhByYear[2026], 0);
  assert.equal(mv.runningAnnualCtKwhByYear[2027], -0.5);
  const r = computeMarketPremium({ mode: 'annual', months: [{ month: '2026-05', eligibleKwh: 100 }], applicableValue: { status: 'ok', plantRates: [{ awCtKwh: 7, weight: 1 }] }, mv });
  assert.equal(r.marketValueKind, 'running_annual');
  assert.equal(r.premiumEur, 7);
});
