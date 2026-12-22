// test/effective-pv.test.js — effektive PV-Gesamtgröße über beide Sungrow-WR (Punkt 5).
import test from 'node:test';
import assert from 'node:assert/strict';
import { effectivePvKwp, secondInverterPvKwp, stringsCoverWholePlant } from '../services/forecast/effective-pv.js';

const twoWr = {
  manufacturer: 'sungrow',
  forecast: { pv: { totalKwp: 12.32 } },
  sungrow: { secondInverter: { host: '192.168.68.83', pvKwp: 11.88 } },
};

test('effectivePvKwp: totalKwp + PV des zweiten WR (Feldbox 12,32 + 11,88 = 24,2)', () => {
  assert.equal(effectivePvKwp(twoWr), 24.2);
  assert.equal(secondInverterPvKwp(twoWr), 11.88);
});

test('effectivePvKwp: ohne zweiten WR nur die Basis', () => {
  assert.equal(effectivePvKwp({ manufacturer: 'sungrow', forecast: { pv: { totalKwp: 10 } }, sungrow: {} }), 10);
  // Nicht-Sungrow: Slave-PV zählt nicht.
  assert.equal(effectivePvKwp({ manufacturer: 'victron', forecast: { pv: { totalKwp: 10 } }, sungrow: { secondInverter: { host: 'x', pvKwp: 5 } } }), 10);
  // Host leer → kein zweiter WR.
  assert.equal(effectivePvKwp({ manufacturer: 'sungrow', forecast: { pv: { totalKwp: 10 } }, sungrow: { secondInverter: { host: '', pvKwp: 5 } } }), 10);
});

test('effectivePvKwp: pvPlants-Summe ist schon die ganze Anlage, wenn totalKwp fehlt (M34: 24,2 statt 36,08)', () => {
  const cfg = { manufacturer: 'sungrow', forecast: { pv: {} }, userEnergyPricing: { pvPlants: [{ kwp: 12.32 }, { kwp: 11.88 }] }, sungrow: { secondInverter: { host: 'x', pvKwp: 11.88 } } };
  assert.equal(effectivePvKwp(cfg), 24.2);
  // Ganz ohne Größe bleibt es beim zweiten WR.
  assert.equal(effectivePvKwp({ ...cfg, userEnergyPricing: { pvPlants: [] } }), 11.88);
  // Keine Basis und kein Slave → null.
  assert.equal(effectivePvKwp({ forecast: { pv: {} } }), null);
});

// M13 (Feld 16.11.): keine Doppelzählung, wenn die Strings schon BEIDE WR beschreiben.
const twoWrDetailed = {
  manufacturer: 'sungrow',
  forecast: {
    pv: {
      configLevel: 'detailed',
      totalKwp: 24.2, // = String-Summe (von migratePvTotalKwp synchron gehalten)
      strings: [
        { kwp: 12.32, tiltDeg: 40, azimuthDeg: 216 },
        { kwp: 11.88, tiltDeg: 40, azimuthDeg: 25 },
      ],
    },
  },
  sungrow: { secondInverter: { host: '192.168.68.83', pvKwp: 11.88 } },
};

test('effectivePvKwp: detaillierte Strings decken BEIDE WR → Zweit-WR NICHT addieren (24,2 statt 36,08)', () => {
  assert.equal(stringsCoverWholePlant(twoWrDetailed), true);
  assert.equal(effectivePvKwp(twoWrDetailed), 24.2);        // Basis aus String-Summe
});

test('effectivePvKwp: simple/kein strings → Zweit-WR wie bisher addieren (12,32 + 11,88 = 24,2)', () => {
  const simple = {
    manufacturer: 'sungrow',
    forecast: { pv: { configLevel: 'simple', totalKwp: 12.32 } },
    sungrow: { secondInverter: { host: '192.168.68.84', pvKwp: 11.88 } },
  };
  assert.equal(stringsCoverWholePlant(simple), false);
  assert.equal(effectivePvKwp(simple), 24.2);
});

test('stringsCoverWholePlant: Strings mit kWp, egal welcher configLevel (M34)', () => {
  assert.equal(stringsCoverWholePlant({ forecast: { pv: { configLevel: 'detailed', strings: [] } } }), false);
  assert.equal(stringsCoverWholePlant({ forecast: { pv: { configLevel: 'detailed', strings: [{ kwp: 0 }] } } }), false);
  assert.equal(stringsCoverWholePlant({ forecast: { pv: { configLevel: 'simple', strings: [{ kwp: 5 }] } } }), true);
  assert.equal(stringsCoverWholePlant({ forecast: { pv: { configLevel: 'standard' } } }), false);
  assert.equal(stringsCoverWholePlant({ forecast: { pv: {} } }), false);
});
