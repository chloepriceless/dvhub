// Issue #59: ein gemeinsamer Baustein für Ersteinrichtung und Assistent —
// welche Verbindungsfelder ein Hersteller hat und wann sie gültig sind.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { createDefaultConfig, getConfigDefinition } from '../config-model.js';

const pub = (f) => fs.readFileSync(new URL(`../public/${f}`, import.meta.url), 'utf8');
const sandbox = { console, window: { DVhubCommon: {}, addEventListener() {}, setTimeout() {} } };
sandbox.globalThis = sandbox;
vm.runInNewContext(pub('connection-setup.js'), sandbox);
vm.runInNewContext(pub('setup.js'), sandbox);
const c = sandbox.window.DVhubConnection;
const api = sandbox.DVhubSetupWizard;
const plain = (v) => JSON.parse(JSON.stringify(v));

test('#59: Anlagenadresse nur Pflicht, wenn kein Broker sie ersetzt', () => {
  const v = (o) => plain(c.validate(o));
  assert.ok(v({ manufacturer: 'sofar', host: '' }).host);
  assert.ok(v({ manufacturer: 'bridge-mqtt', host: '', broker: '' }).host);
  assert.deepEqual(v({ manufacturer: 'bridge-mqtt', host: '', broker: 'mqtt://broker.local:1883' }), {});
  assert.deepEqual(v({ manufacturer: 'dvhub-mqtt', host: '', broker: '' }), {});
  // Ein Broker hilft Modbus-Profilen nicht.
  assert.ok(v({ manufacturer: 'victron', host: '', broker: 'mqtt://broker.local' }).host);
});

test('#59: die Broker-Adresse muss eine nutzbare Adresse sein', () => {
  const bad = (broker) => c.validate({ manufacturer: 'dvhub-mqtt', broker }).broker;
  for (const b of ['192.168.1.5', 'broker.local:1883', 'http://broker.local', 'mqtt://', 'mqtt://a b', 'mqtt://h:99999']) assert.ok(bad(b), b);
  for (const b of ['mqtt://192.168.1.5:1883', 'mqtts://nutzer:pw@broker.local', 'ws://[fd00::1]:9001/mqtt', 'wss://b.example']) assert.equal(bad(b), undefined, b);
});

test('#59: Hinweis bei Beta und bei nicht ladbarem Profil', () => {
  const options = [{ value: 'a', beta: true }, { value: 'b', error: 'Datei ungültig' }, { value: 'victron' }];
  assert.equal(c.hint(options, 'Beta-Text', 'a'), 'Beta-Text');
  assert.match(c.hint(options, 'Beta-Text', 'b'), /lässt sich nicht laden.*Datei ungültig/);
  assert.equal(c.hint(options, 'Beta-Text', 'victron'), '');
});

/** Definition wie von /api/config. */
function definition() {
  const d = JSON.parse(JSON.stringify(getConfigDefinition()));
  const f = (p) => d.fields.find((x) => x.path === p);
  f('manufacturer').options = ['victron', 'bridge-mqtt', 'dvhub-mqtt'].map((value) => ({ value, label: value }));
  f('victron.mqtt.broker').setup = { stepId: 'transport', order: 30 };
  f('victron.mqtt.topicPrefix').setup = { stepId: 'transport', order: 31 };
  return d;
}
const box = (config) => api.createSetupWizardState({ definition: definition(), config, effectiveConfig: createDefaultConfig(), meta: {} });

test('#59: Assistent — eigener Broker genügt ohne Anlagenadresse', () => {
  let s = api.updateSetupDraftValue(box({ schedule: {} }), 'manufacturer', 'bridge-mqtt');
  s = api.updateSetupDraftValue(s, 'victron.mqtt.broker', 'mqtt://broker.local:1883');
  assert.equal(s.validation.isBlocking, false, JSON.stringify(s.validation.summary));
  s = api.updateSetupDraftValue(s, 'victron.mqtt.broker', '192.168.1.5');
  assert.equal(s.validation.summary[0].path, 'victron.mqtt.broker');
});

test('#59: ein versteckt gewordenes Adressfeld behält den geladenen Wert', () => {
  let s = box({ victron: { host: '192.0.2.10' } });
  s = api.updateSetupDraftValue(s, 'victron.host', '192.0.2.99');
  s = api.updateSetupDraftValue(s, 'manufacturer', 'dvhub-mqtt');
  assert.equal(api.buildSetupConfig(s).victron.host, '192.0.2.10');
});

test('#59: Topic-Prefix ohne Platzhalter; fehlerhafte Profile sind keine gültige Wahl', () => {
  for (const topicPrefix of ['haus/#', 'a+b', 'a\u0000b']) assert.ok(c.validate({ manufacturer: 'dvhub-mqtt', topicPrefix }).topicPrefix, topicPrefix);
  assert.deepEqual(plain(c.validate({ manufacturer: 'dvhub-mqtt', topicPrefix: 'haus/eg' })), {});
  const d = definition();
  d.fields.find((x) => x.path === 'manufacturer').options.push({ value: 'sofar', label: 'SOFAR', error: 'Profil fehlt' });
  let s = api.createSetupWizardState({ definition: d, config: { manufacturer: 'sofar', victron: { host: 'h' } }, effectiveConfig: createDefaultConfig(), meta: {} });
  assert.equal(s.validation.summary[0]?.path, 'manufacturer');
  s = api.updateSetupDraftValue(api.updateSetupDraftValue(s, 'manufacturer', 'dvhub-mqtt'), 'victron.mqtt.topicPrefix', 'x/#');
  assert.equal(s.validation.summary[0]?.path, 'victron.mqtt.topicPrefix');
});
