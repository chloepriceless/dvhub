'use strict';
const assert = require('node:assert/strict');
global.window = {};
require('../ui-1.1/kosten.js');
const k = window.DVhubKosten;
const note = {};
k.anzeigen(note, {missingSeconds: 1800, unpricedImportWh: 150, unpricedExportWh: 0.1});
assert.equal(note.hidden, false);
assert.equal(note.textContent, 'Tagesbilanz unvollständig – 30 min ohne Messung, 150 Wh Bezug ohne Preis, 1 Wh Einspeisung ohne Preis');
k.anzeigen(note, {estimatedSlots: 3});
assert.equal(note.hidden, false);
assert.equal(note.textContent, 'Tagesbilanz: 3 Viertelstunden aus der Leistung davor und danach geschätzt');
k.anzeigen(note, {estimatedSlots: 1, missingSeconds: 60});
assert.equal(note.textContent, 'Tagesbilanz unvollständig – 1 min ohne Messung; 1 Viertelstunde aus der Leistung davor und danach geschätzt');
k.anzeigen(note, {});
assert.equal(note.hidden, true);
assert.equal(note.textContent, '');
const leer = {hasData: false, v: 0};
assert.deepEqual(k.preisDaten([leer]), []);
for (const v of [-10, 0, 3]) {
  const zelle = {hasData: true, v};
  assert.deepEqual(k.preisDaten([leer, zelle]), [zelle]);
}
assert.equal(k.farbwert(0, {min: 0, max: 0}), 0.5);
assert.equal(k.farbwert(-5, {min: -10, max: 0}), 0.5);
assert.equal(k.farbwert(-5, {min: -10, max: 10}), 0.25);
