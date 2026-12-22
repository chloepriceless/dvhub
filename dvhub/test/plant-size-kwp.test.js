// test/plant-size-kwp.test.js — Größe der ganzen Anlage aus „Meine Anlage“ (M34, C1).
import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeConfigInput } from '../config-model.js';
import { effectivePvKwp, plantSizeKwp } from '../services/forecast/effective-pv.js';
import { forecastSolarKwp } from '../services/forecast/forecast-solar.js';
import { openMeteoSolarKwp } from '../services/forecast/open-meteo-solar.js';
import { buildPvlibInput } from '../services/forecast/pv-forecast.js';
import { resolvePlants } from '../services/forecast/pvnode-client.js';
import { fitsLicensedKwp } from '../services/license/kwp-tier.js';

const zweiterWr = { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '192.0.2.10', pvKwp: 11.88 } } };
const dach = [{ kwp: 12.32, tiltDeg: 40, azimuthDeg: 216 }, { kwp: 11.88, tiltDeg: 40, azimuthDeg: 25 }];

for (const configLevel of ['detailed', 'standard', 'simple', undefined]) {
  test(`Dachflächen decken beide WR ab: 24,2 statt 36,08 (configLevel ${configLevel ?? 'fehlt'})`, () => {
    assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: { configLevel, totalKwp: 24.2, strings: dach } } }), 24.2);
  });
}

test('ohne Dachflächen: Haupt-WR plus zweiter WR', () => {
  assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: { totalKwp: 12.32 } } }), 24.2);
  // Dachflächen ohne kWp sind keine Größe.
  assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: { totalKwp: 12.32, strings: [{ kwp: 0 }, { kwp: '' }, null] } } }), 24.2);
});

test('zweiter WR zählt nur bei Sungrow und mit Adresse', () => {
  assert.equal(plantSizeKwp({ ...zweiterWr, manufacturer: 'victron', forecast: { pv: { totalKwp: 12.32 } } }), 12.32);
  assert.equal(plantSizeKwp({ ...zweiterWr, sungrow: { secondInverter: { host: ' ', pvKwp: 11.88 } }, forecast: { pv: { totalKwp: 12.32 } } }), 12.32);
});

test('kein Kreis: pvPlants liefert nie die Größe, der zweite WR allein auch nicht', () => {
  const pvPlants = [{ kwp: 99, commissionedAt: '2024-05-01' }];
  assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: {} }, userEnergyPricing: { pvPlants } }), null);
  assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: { totalKwp: 12.32 } }, userEnergyPricing: { pvPlants } }), 24.2);
  for (const totalKwp of [null, undefined, '', 0, -5, 'abc', Number.NaN, Infinity]) {
    assert.equal(plantSizeKwp({ ...zweiterWr, forecast: { pv: { totalKwp } } }), null, String(totalKwp));
  }
  assert.equal(plantSizeKwp(undefined), null);
});

test('Lizenz „nur volle kWp“: 24,996 wird nicht zu 25, Rechenreste verschwinden', () => {
  const size = plantSizeKwp({ forecast: { pv: { totalKwp: 24.996 } } });
  assert.equal(size, 24.996);
  assert.equal(fitsLicensedKwp(size, 24), true);
  const summe = plantSizeKwp({ ...zweiterWr, sungrow: { secondInverter: { host: '192.0.2.10', pvKwp: 0.2 } }, forecast: { pv: { totalKwp: 0.1 } } });
  assert.equal(summe, 0.3);
});

test('Dachflächen: gleicher Wert wie das totalKwp, das DVhub daraus speichert', () => {
  for (const strings of [dach, [{ kwp: 10.005 }, { kwp: 14.991 }], [{ kwp: 0.1 }, { kwp: 0.2 }]]) {
    const { effectiveConfig } = normalizeConfigInput({ ...zweiterWr, forecast: { pv: { totalKwp: 1, strings } } });
    assert.equal(plantSizeKwp(effectiveConfig), effectiveConfig.forecast.pv.totalKwp);
  }
});

// Christin 29.11.2026 („überall korrigieren“): Prognosen zählten den zweiten WR doppelt.
const standort = { latitude: 48.1, longitude: 11.5 };
const groessen = (cfg) => ({
  effektiv: effectivePvKwp(cfg),
  forecastSolar: forecastSolarKwp(cfg),
  openMeteo: openMeteoSolarKwp(cfg),
  pvlib: buildPvlibInput(cfg).kwp
});

for (const configLevel of ['detailed', 'standard', 'simple', undefined]) {
  test(`Prognosen mit Dachflächen: überall 24,2, nie 36,08 (configLevel ${configLevel ?? 'fehlt'})`, () => {
    const cfg = normalizeConfigInput({ ...zweiterWr, forecast: { location: standort, pv: { ...(configLevel && { configLevel }), totalKwp: 12.32, strings: dach } } }).effectiveConfig;
    assert.deepEqual(groessen(cfg), { effektiv: 24.2, forecastSolar: 24.2, openMeteo: 24.2, pvlib: 24.2 });
    const pvnode = resolvePlants(cfg).reduce((sum, p) => sum + p.kwp, 0);
    assert.equal(Math.round(pvnode * 100) / 100, 24.2);
  });
}

test('Prognosen mit festen PV-Anlagen und ohne Gesamt-kWp: 24,2, nie 36,08', () => {
  const cfg = { ...zweiterWr, forecast: { location: standort, pv: {} }, userEnergyPricing: { pvPlants: [{ kwp: 24.2, commissionedAt: '2024-05-01' }] } };
  assert.deepEqual(groessen(cfg), { effektiv: 24.2, forecastSolar: 24.2, openMeteo: 24.2, pvlib: 24.2 });
});

test('Prognosen ohne Dachflächen: Haupt-WR plus zweiter WR wie bisher, pvPlants ändert daran nichts', () => {
  for (const pvPlants of [[], [{ kwp: 99, commissionedAt: '2024-05-01' }]]) {
    const cfg = { ...zweiterWr, forecast: { location: standort, pv: { totalKwp: 12.32 } }, userEnergyPricing: { pvPlants } };
    assert.deepEqual(groessen(cfg), { effektiv: 24.2, forecastSolar: 24.2, openMeteo: 24.2, pvlib: 24.2 });
    assert.equal(resolvePlants(cfg)[0].kwp, 24.2);
  }
});
