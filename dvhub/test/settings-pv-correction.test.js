import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

const source = fs.readFileSync(path.resolve(import.meta.dirname, '../public/settings.js'), 'utf8');

function rows(payload) {
  const start = source.indexOf('function pvCorrectionRows');
  const end = source.indexOf('function renderPvCorrection(');
  const sandbox = {};
  vm.createContext(sandbox);
  vm.runInContext(source.slice(start, end), sandbox);
  return JSON.parse(JSON.stringify(sandbox.pvCorrectionRows(payload)));
}

test('Prognose-Korrektur: Faktor, Gewicht in Prozent und Beginn je Anbieter', () => {
  assert.deepEqual(rows({ correction: [
    { provider: 'pvnode', label: 'pvnode', factor: 0.9234, days: 14, weight: 0.755, since: '2026-12-01' },
    { provider: 'pvlib', label: 'pvlib', factor: null, days: 3, weight: 0, since: '2026-12-30' },
    { provider: 'vrm', label: 'VRM', factor: null, days: 9, weight: null, since: '2026-12-01' },
  ] }), [
    ['pvnode', '0,92', '76 %', '01.12.26'],
    ['pvlib', 'lernt 3/5 Tage', '0 %', '30.12.26'],
    ['VRM', '–', '–', '01.12.26'],
  ]);
});

test('Prognose-Korrektur: ohne Angaben keine Zeilen', () => {
  assert.deepEqual(rows({}), []);
});
