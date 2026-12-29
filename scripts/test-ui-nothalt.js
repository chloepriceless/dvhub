// Prüft ui-1.1/nothalt.js: Texte und das Umhüllen von renderEmergencyStop. Aufruf: node scripts/test-ui-nothalt.js
'use strict';
const assert = require('node:assert/strict');
const el = { emergencyStopMeta: {}, emergencyStopBannerText: {}, emergencyStopBtn: {} };
global.document = { getElementById: (id) => el[id] || null };
global.window = {
  // Sätze wie app.js @84694cce
  renderEmergencyStop(es) {
    el.emergencyStopBtn.hidden = es.active;
    el.emergencyStopMeta.textContent = 'Not-Halt aktiv — DVhub steuert nichts (als wäre es aus). Ausgesetzt: §14a.';
    el.emergencyStopBannerText.textContent = 'NOT-HALT aktiv DVhub steuert nichts, nur Messwerte und Protokoll laufen. Ausgesetzt: §14a';
  },
};
require('../ui-1.1/nothalt.js');
const zeige = (release, active = true) => {
  window.renderEmergencyStop({ active, release });
  return [el.emergencyStopMeta.textContent, el.emergencyStopBannerText.textContent];
};
const akku = (state) => ({ open: true, devices: [{ device: 'goodwe-et', label: 'Akku (goodwe-et)', kind: 'Akku', state, attempts: 2, maxAttempts: 6, error: 'ETIMEDOUT $& <b>' }] });
for (const t of zeige(akku('retrying'))) {
  assert.match(t, /Akku nicht zurückgesetzt!/);
  assert.match(t, /am Gerät selbst abschalten/);
  assert.match(t, /Versuch 2 von 6, ETIMEDOUT \$& <b>/);
  assert.doesNotMatch(t, /steuert nichts/);
  assert.match(t, /Ausgesetzt: §14a/);
}
assert.equal(el.emergencyStopBtn.hidden, false, 'erneut auslösbar');
for (const t of zeige(akku('failed'))) assert.match(t, /aufgegeben.*versucht es nicht weiter.*unten in der Karte/);
// Außerhalb des Leitstands (kein Not-Halt-Knopf) zeigt „unten“ ins Leere.
const knopf = el.emergencyStopBtn; delete el.emergencyStopBtn;
assert.match(window.DVhubNotHalt.warnung(akku('failed')), /im Leitstand in der Karte „Steuerung“/);
el.emergencyStopBtn = knopf;
for (const t of zeige({ open: false, devices: [], pending: true })) {
  assert.match(t, /setzt die Geräte gerade zurück/);
  assert.doesNotMatch(t, /steuert nichts/);
}
// Rücknahme läuft: je Gerät, noch ohne „steuert nichts“ und ohne Warnung.
const laeuft = { open: false, pending: true, devices: [{ device: 'batteryActuators', label: 'Akku', kind: 'Akku', state: 'running' },
  { device: 'wallbox', label: 'Wallbox', kind: 'Wallbox', state: 'released' }] };
for (const t of zeige(laeuft)) {
  assert.match(t, /Gesperrt.*läuft: Akku\).*zurückgesetzt: Wallbox\)/);
  assert.doesNotMatch(t, /steuert nichts|nicht zurückgesetzt/);
}
// Offener Akku neben zurückgesetzter Wallbox: nur der Akku steht in der Warnung.
const gemischt = akku('failed'); gemischt.devices.push({ device: 'wallbox', label: 'Wallbox', kind: 'Wallbox', state: 'released' });
assert.doesNotMatch(window.DVhubNotHalt.warnung(gemischt), /Wallbox/);
// Alles zurückgesetzt oder älterer Server ohne das Feld: Text wie Node.
for (const r of [{ open: false, devices: [] }, { open: false, devices: [{ device: 'x', state: 'released' }] }, undefined]) {
  for (const t of zeige(r)) assert.match(t, /steuert nichts/);
  assert.equal(el.emergencyStopBtn.hidden, true);
}
// Angenommen, aber nicht nachweisbar (SMA), nicht feststellbar (LG getauscht): etwas anderes als „kam nicht an“.
const SMA_TEXT = 'Abschaltbefehl angenommen, Bestätigung ist bei SMA nicht möglich';
const sma = { open: true, devices: [{ device: 'sma-speedwire', label: 'Akku (sma-speedwire)', kind: 'Akku', state: 'failed', outcome: 'accepted', attempts: 1, maxAttempts: 6, error: SMA_TEXT }] };
for (const t of zeige(sma)) {
  assert.ok(t.includes('Akku (sma-speedwire): ' + SMA_TEXT), t);
  assert.match(t, /am Gerät prüfen/);
  assert.doesNotMatch(t, /nicht zurückgesetzt|aufgegeben|steuert nichts|kam nicht an/);
}
assert.equal(el.emergencyStopBtn.hidden, false, 'erneut auslösbar');
const fort = akku('failed'); fort.devices[0].outcome = 'notDelivered';
assert.match(window.DVhubNotHalt.warnung(fort), /nicht zurückgesetzt!.*\(Befehl kam nicht an, aufgegeben, ETIMEDOUT/);
// Beides zusammen: jede Aussage nur beim eigenen Gerät.
fort.devices[0].kind = 'Wallbox'; fort.devices.push(sma.devices[0]);
assert.match(window.DVhubNotHalt.warnung(fort), /^Wallbox nicht zurückgesetzt!.*Akku \(sma-speedwire\): Abschaltbefehl angenommen/);
// Zwei Arten von Geräten, und ein Text ohne den bekannten Satz.
const zwei = akku('failed'); zwei.devices.push({ device: 'wallbox', label: 'Wallbox', kind: 'Wallbox', state: 'failed' });
assert.match(window.DVhubNotHalt.warnung(zwei), /^Akku und Wallbox nicht zurückgesetzt!/);
assert.equal(window.DVhubNotHalt.mitWarnung('neu', 'W'), 'W neu');
console.log('test-ui-nothalt: ok');
