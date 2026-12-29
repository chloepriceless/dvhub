// Issue #59: die Ersteinrichtung unter „/“ (onboarding.html) bietet alle Hersteller an
// und schickt die gewählte Verbindung an /api/setup/complete.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const pub = (f) => fs.readFileSync(new URL(`../public/${f}`, import.meta.url), 'utf8');
const html = pub('onboarding.html');

async function box(state = {}, answer = {}) {
  const posts = [];
  const node = () => ({
    value: '', hidden: false, textContent: '', innerHTML: '', className: '', children: [], listeners: {},
    addEventListener(type, fn) { this.listeners[type] = fn; }, appendChild(c) { this.children.push(c); },
    focus() {}, setAttribute() {}, classList: { add() {}, remove() {} }
  });
  const els = new Map();
  const byId = (id) => {
    if (!html.includes(`id="${id}"`)) return null;
    if (!els.has(id)) els.set(id, node());
    return els.get(id);
  };
  let found;
  const apiFetch = async (path, init) => {
    if (path.startsWith('/api/discovery')) return new Promise((r) => { found = () => r({ ok: true, json: async () => ({ systems: [{ ip: '192.0.2.5' }] }) }); });
    if (path === '/api/setup/state') {
      return { ok: true, json: async () => ({ needsSetup: true, chooseManufacturer: true, manufacturer: 'victron', betaHint: 'Beta: ungetestet.', manufacturers: [
        { value: 'bridge-mqtt', label: 'MQTT-Bridge' }, { value: 'dvhub-mqtt', label: 'DVhub-MQTT' },
        { value: 'sofar', label: 'SOFAR (Beta)', beta: true }, { value: 'victron', label: 'Victron' }], ...state }) };
    }
    posts.push(JSON.parse(init.body));
    return { ok: true, status: 200, json: async () => ({ ok: true, ...answer }) };
  };
  const sandbox = {
    window: { DVhubCommon: { apiFetch }, addEventListener() {}, setTimeout() {}, confirm: () => true },
    document: { readyState: 'complete', getElementById: byId, querySelectorAll: () => [], querySelector: () => null, createElement: node, addEventListener() {} }
  };
  vm.runInNewContext(pub('connection-setup.js'), sandbox);
  vm.runInNewContext(pub('onboarding.js'), sandbox);
  await new Promise((r) => setImmediate(r));
  const set = (id, value) => { byId(id).value = value; (byId(id).listeners.change || byId(id).listeners.input)?.(); };
  const finish = async () => { byId('obFinish').listeners.click(); await new Promise((r) => setImmediate(r)); };
  return { byId, set, finish, posts, found: async () => { found(); await new Promise((r) => setImmediate(r)); } };
}

test('#59: die Seite lädt den gemeinsamen Baustein', () => {
  assert.ok(html.indexOf('/connection-setup.js') > 0 && html.indexOf('/connection-setup.js') < html.indexOf('/onboarding.js'));
});

test('#59: alle Hersteller zur Wahl, Beta mit Hinweis, Suche nur bei Victron', async () => {
  const b = await box();
  assert.deepEqual(b.byId('obVendor').children.map((o) => o.value), ['bridge-mqtt', 'dvhub-mqtt', 'sofar', 'victron']);
  assert.equal(b.byId('obVendor').value, 'victron');
  assert.equal(b.byId('obDiscover').hidden, false);
  b.set('obVendor', 'sofar');
  assert.equal(b.byId('obVendorHint').textContent, 'Beta: ungetestet.');
  assert.equal(b.byId('obDiscover').hidden, true);
  assert.equal(b.byId('obBrokerField').hidden, true);
  b.set('obHost', '192.168.1.30');
  await b.finish();
  assert.deepEqual(b.posts, [{ manufacturer: 'sofar', victronHost: '192.168.1.30' }]);
});

test('#59: MQTT-Profile mit Broker und Topic-Prefix, ohne Pflicht zur Anlagenadresse', async () => {
  const b = await box();
  b.set('obVendor', 'dvhub-mqtt');
  assert.equal(b.byId('obHostField').hidden, true);
  assert.equal(b.byId('obTopicField').hidden, false);
  b.set('obBroker', 'mqtt://broker.local');
  b.set('obTopic', 'haus');
  await b.finish();
  assert.deepEqual(b.posts, [{ manufacturer: 'dvhub-mqtt', mqttBroker: 'mqtt://broker.local', topicPrefix: 'haus' }]);
  const c = await box();
  c.set('obVendor', 'bridge-mqtt');
  await c.finish();
  assert.deepEqual(c.posts, []);
  assert.match(c.byId('obHostErr').textContent, /Broker-Adresse/);
  c.set('obBroker', '192.168.1.5');
  await c.finish();
  assert.match(c.byId('obBrokerErr').textContent, /mqtt:\/\//);
});

test('#59: fertige Box mit verlorenem Profil — keine Herstellerwahl, gesendet wird wie bisher', async () => {
  const b = await box({ chooseManufacturer: false, manufacturer: 'sofar.v2' });
  assert.equal(b.byId('obVendorField').hidden, true);
  assert.equal(b.byId('obBrokerField').hidden, true);
  assert.equal(b.byId('obTopicField').hidden, true);
  b.set('obHost', '192.168.1.30');
  await b.finish();
  assert.deepEqual(b.posts, [{ victronHost: '192.168.1.30' }]);
});

test('#59: ein spätes Suchergebnis landet nicht unter einem anderen Hersteller', async () => {
  const b = await box();
  b.byId('obDiscover').listeners.click();
  b.set('obVendor', 'sofar');
  await b.found();
  assert.equal(b.byId('obDiscovery').children.length, 0);
});

test('#59: MQTT-Felder gehen nur mit, wenn der Nutzer sie angefasst hat; geleert heißt leer', async () => {
  const b = await box({ manufacturer: 'dvhub-mqtt' });
  await b.finish();
  assert.deepEqual(b.posts, [{ manufacturer: 'dvhub-mqtt' }]);
  const c = await box({ manufacturer: 'dvhub-mqtt' });
  c.set('obBroker', '');
  await c.finish();
  assert.deepEqual(c.posts, [{ manufacturer: 'dvhub-mqtt', mqttBroker: '' }]);
});

test('#59: fertige Box ohne Profil — Fehler sichtbar, nach dem Speichern nicht „fertig“', async () => {
  const b = await box({ chooseManufacturer: false, profileError: 'Datei fehlt' }, { needsSetup: true });
  assert.match(b.byId('obBanner').textContent, /Datei fehlt.*Einstellungen/);
  b.set('obHost', 'h');
  await b.finish();
  assert.match(b.byId('obBanner').textContent, /Gespeichert.*Datei fehlt.*Einstellungen/);
  assert.equal(b.byId('obFinish').disabled, false);
  assert.equal(b.byId('obDoneSub').textContent, '');
});

test('#60: venus.local steht nur bei Victron im Adressfeld', async () => {
  const b = await box();
  assert.match(b.byId('obHost').placeholder, /venus\.local/);
  b.set('obVendor', 'sofar');
  assert.doesNotMatch(b.byId('obHost').placeholder, /venus/);
  b.set('obVendor', 'victron');
  assert.match(b.byId('obHost').placeholder, /venus\.local/);
});
