// test/plant-size-kwp.test.js — Größe der ganzen Anlage aus „Meine Anlage“ (M34, C1).
import test from 'node:test';
import assert from 'node:assert/strict';
import { normalizeConfigInput } from '../config-model.js';
import { plantSizeKwp } from '../services/forecast/effective-pv.js';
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
