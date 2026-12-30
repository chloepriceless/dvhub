// test/integrationen-formular-laden.test.js — Jedes Formular lädt seine Werte beim Öffnen, egal auf welchem Weg.
// Bis 1.1.0 luden VRM, Benachrichtigungen und Prognose-Anbieter nur beim Klick auf die Karte: Nach F5 waren sie leer,
// „Speichern“ löschte dann Kennungen und Adressen (Prüfung 30.12.2026).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const src = fs.readFileSync(new URL('../public/integrations.js', import.meta.url), 'utf8');
const from = src.indexOf('  function openDrawerForSystem(key, keepFields) {');
const body = src.slice(from, src.indexOf('\n  }\n', from) + 4);

function opened(key, keepFields) {
  const calls = [];
  const loaders = [...body.matchAll(/setTimeout\((load[A-Za-z]+), 0\)/g)].map((m) => m[1]);
  const sandbox = {
    window: { DVhubP14a: { load: () => calls.push('p14a') }, DVhubEebus: { load: () => calls.push('eebus') }, DVhubPvStrings: { load: () => calls.push('pv') } },
    getOrCreateDrawer: () => ({ open: () => calls.push('open') }),
    openMqttDrawer: () => calls.push('open', 'mqtt'),
    setTimeout: (fn) => fn(),
  };
  for (const name of loaders) sandbox[name] = () => calls.push(name);
  vm.runInNewContext(`${body}\nthis.run = openDrawerForSystem;`, sandbox);
  assert.equal(sandbox.run(key, keepFields), true, key);
  return calls;
}

test('VRM, Benachrichtigungen und Prognose-Anbieter laden beim Öffnen, genau einmal', () => {
  assert.deepEqual(opened('vrm'), ['open', 'loadVrmDrawer']);
  assert.deepEqual(opened('notifications'), ['open', 'loadNotificationsDrawer']);
  assert.deepEqual(opened('forecast-providers'), ['open', 'loadForecastTabs']);
});

test('Fenster verbreitert, Tablet gedreht oder Protokoll geschlossen: Eingaben bleiben stehen', () => {
  for (const key of ['vrm', 'notifications', 'forecast-providers']) assert.deepEqual(opened(key, true), ['open'], key);
  assert.match(src, /selectSystem\(key \|\| SYSTEMS\[0\]\.key, !!key\)/);
  assert.match(src, /openDrawerForSystem\(intgSelectedKey, true\)/);
  assert.match(src, /var opened = openDrawerForSystem\(key, keepFields\)/);
});

test('Der Klick auf die Karte lädt nicht noch einmal', () => {
  for (const key of ['vrm', 'notifications', 'forecast-providers']) {
    assert.doesNotMatch(src, new RegExp(`closest\\('\\.conn-card\\[data-system="${key}"\\]'\\)`), key);
  }
});

test('Benachrichtigungen laden alle vier Reiter', () => {
  const at = src.indexOf('function loadNotificationsDrawer()');
  const fn = src.slice(at, src.indexOf('\n  }\n', at));
  for (const tab of ['Pushover', 'Ntfy', 'Telegram', 'Kuma']) assert.match(fn, new RegExp(`load${tab}Tab\\(\\)`));
});
