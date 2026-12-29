// Issue #60 (29.12.2026): Leitstand und Integrationen nennen den eingestellten
// Hersteller, nicht immer „Victron“; venus.local steht nur bei Victron.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const pub = (f) => fs.readFileSync(new URL(`../public/${f}`, import.meta.url), 'utf8');

function sandbox(extra = {}) {
  const s = {
    console, Date, Math, Number, JSON, Set, Map, Promise, URL, Headers, setTimeout() {}, setInterval() {}, clearInterval() {},
    navigator: {}, location: { href: 'http://box/', pathname: '/', hash: '' }, addEventListener() {}, dispatchEvent() {},
    localStorage: { getItem: () => null, setItem() {}, removeItem() {} }, history: { replaceState() {} },
    document: { readyState: 'loading', addEventListener() {}, getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], documentElement: {} },
    ...extra,
  };
  s.sessionStorage = s.localStorage;
  s.window = s;
  s.globalThis = s;
  vm.createContext(s);
  vm.runInContext(pub('common.js'), s);
  return s;
}

const profil = (id) => ({ manufacturer: id, label: JSON.parse(fs.readFileSync(new URL(`../hersteller/${id}.json`, import.meta.url), 'utf8')).label });

test('Kurzname des eingestellten Herstellers', () => {
  const { vendorName } = sandbox().DVhubCommon;
  assert.equal(vendorName(undefined), 'Victron');
  assert.equal(vendorName(profil('victron')), 'Victron');
  assert.equal(vendorName(profil('fronius')), 'Fronius GEN24');
  assert.equal(vendorName(profil('deye-hp3')), 'Deye SUN-…SG01HP3');
  assert.equal(vendorName(profil('bridge-mqtt')), 'Universal (MQTT-Bridge)');
  assert.equal(vendorName({ manufacturer: 'sofar', label: null }), 'Sofar');
});

test('Leitstand-Akkukarte: eingestellter Hersteller statt „Victron“', () => {
  const els = { sungrowWrCard: {}, batSourceName: {}, batSourceSub: {} };
  const s = sandbox();
  s.document.getElementById = (id) => els[id] || null;
  vm.runInContext(pub('sungrow-inverter-view.js'), s);
  s.DVhubSungrowInverters.render({ setup: { plant: profil('fronius') } }, s.document);
  assert.equal(els.batSourceName.textContent, 'Fronius GEN24');
  s.DVhubSungrowInverters.render({ setup: { plant: profil('victron') } }, s.document);
  assert.equal(els.batSourceName.textContent, 'Victron');
  assert.match(pub('index.html'), /id="batSourceName">&mdash;</);
});

test('Integrationen: Karte trägt Hersteller und Übertragungsweg, Victron unverändert', () => {
  const s = sandbox();
  vm.runInContext(pub('integrations.js'), s);
  const sys = { key: 'victron', label: 'Victron Wechselrichter', category: 'Wechselrichter · lokal (Modbus)', logo: 'V', accent: 'green' };
  const card = (data) => s.DVhubIntegrations.buildCard(sys, data, 'online');
  const fronius = card({ ...profil('fronius'), transport: 'modbus' });
  assert.match(fronius, /class="conn-name">Fronius GEN24 Wechselrichter</);
  assert.match(fronius, /class="conn-logo">F</);
  assert.doesNotMatch(fronius, /Victron/);
  const bridge = card({ ...profil('bridge-mqtt'), transport: 'mqtt' });
  assert.match(bridge, /class="conn-name">Universal \(MQTT-Bridge\)</);
  assert.match(bridge, /class="conn-cat">Wechselrichter · lokal \(MQTT\)</);
  // Dieses Profil liest je nach Einrichtung vom Broker oder nur per HTTP-Push.
  assert.match(card({ ...profil('dvhub-mqtt'), transport: 'mqtt' }), /class="conn-cat">Wechselrichter · lokal \(MQTT oder HTTP\)</);
  const victron = card({ ...profil('victron'), transport: 'modbus' });
  assert.match(victron, /class="conn-logo">V<\/div>.*class="conn-name">Victron Wechselrichter<\/div><div class="conn-cat">Wechselrichter · lokal \(Modbus\)</);
});
