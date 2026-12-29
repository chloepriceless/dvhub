// Issue #59: Der Einrichtungs-Assistent bietet alle Hersteller an, ungetestete
// mit „(Beta)“. Gespeichert wird dasselbe wie bei der Wahl in den Einstellungen,
// für Victron ändert sich nichts.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { createDefaultConfig, getConfigDefinition } from '../config-model.js';

const sandbox = { console, window: { DVhubCommon: {}, addEventListener() {}, setTimeout() {} } };
sandbox.globalThis = sandbox;
vm.runInNewContext(fs.readFileSync(new URL('../public/connection-setup.js', import.meta.url), 'utf8'), sandbox);
vm.runInNewContext(fs.readFileSync(new URL('../public/setup.js', import.meta.url), 'utf8'), sandbox);
const api = sandbox.DVhubSetupWizard;

/** Definition so, wie sie `/api/config` liefert (crates/dvhub-api/src/config_routes.rs). */
function definition() {
  const d = JSON.parse(JSON.stringify(getConfigDefinition()));
  const field = (p) => d.fields.find((f) => f.path === p);
  const man = field('manufacturer');
  man.options = [
    { value: 'bridge-mqtt', label: 'Universal (MQTT-Bridge)', beta: false },
    { value: 'dvhub-mqtt', label: 'Universal (DVhub-MQTT-Schema)', beta: false },
    { value: 'sofar', label: 'SOFAR HYD (Beta)', beta: true },
    { value: 'victron', label: 'Victron', beta: false }
  ];
  man.betaHint = 'Beta: noch nicht an echter Hardware getestet.';
  field('victron.host').setup.hiddenWhenPath = { path: 'manufacturer', equals: 'dvhub-mqtt' };
  field('victron.mqtt.broker').setup = { stepId: 'transport', order: 30, manufacturers: ['bridge-mqtt', 'dvhub-mqtt'] };
  field('victron.mqtt.topicPrefix').setup = { stepId: 'transport', order: 31, manufacturers: ['dvhub-mqtt'] };
  return d;
}

/** Frische Box: keine config.json, der Entwurf ist die wirksame Vorgabe. */
function freshState() {
  return api.createSetupWizardState({
    definition: definition(), config: {}, effectiveConfig: createDefaultConfig(), meta: { needsSetup: true }
  });
}

const visible = (state) => Array.from(api.getVisibleSetupFieldsForStep(state, 'transport'), (f) => f.path);
const hostErrors = (state) => state.validation.summary.map((e) => e.path);
const plain = (v) => JSON.parse(JSON.stringify(v));

test('#59: alle Hersteller stehen zur Wahl, ungetestete mit „(Beta)“', () => {
  const field = api.getVisibleSetupFieldsForStep(freshState(), 'transport')[0];
  assert.deepEqual(plain(api.setupManufacturerOptions(field)).map((o) => o.label),
    ['Universal (MQTT-Bridge)', 'Universal (DVhub-MQTT-Schema)', 'SOFAR HYD (Beta)', 'Victron']);
  assert.match(api.setupBetaHint(field, 'sofar'), /noch nicht.*getestet/);
  assert.equal(api.setupBetaHint(field, 'victron'), '');
});

test('#59: ein Beta-Hersteller ist gültig, ein unbekannter nicht', () => {
  let state = api.updateSetupDraftValue(freshState(), 'manufacturer', 'sofar');
  state = api.updateSetupDraftValue(state, 'victron.host', '192.0.2.10');
  assert.equal(state.validation.isBlocking, false, JSON.stringify(state.validation.summary));
  assert.ok(hostErrors(api.updateSetupDraftValue(state, 'manufacturer', 'quatsch')).includes('manufacturer'));
});

test('#59: Verbindungsfelder je Hersteller', () => {
  const state = freshState();
  assert.deepEqual(visible(state), ['manufacturer', 'victron.host', 'pvCoupling']);
  assert.deepEqual(visible(api.updateSetupDraftValue(state, 'manufacturer', 'bridge-mqtt')),
    ['manufacturer', 'victron.host', 'pvCoupling', 'victron.mqtt.broker']);
  const hub = api.updateSetupDraftValue(state, 'manufacturer', 'dvhub-mqtt');
  assert.deepEqual(visible(hub), ['manufacturer', 'pvCoupling', 'victron.mqtt.broker', 'victron.mqtt.topicPrefix']);
  assert.ok(!hostErrors(hub).includes('victron.host'), 'ohne sichtbares Feld keine Pflicht');
});

test('#59: Netzwerksuche nur für Victron (nur dort gibt es sie)', () => {
  const state = freshState();
  const host = (s) => api.buildSetupFieldRenderModel(s, api.getVisibleSetupFieldsForStep(s, 'transport')[1]).discovery.visible;
  assert.equal(host(state), true);
  assert.equal(host(api.updateSetupDraftValue(state, 'manufacturer', 'sofar')), false);
});

test('#59: gespeichert wird wie in den Einstellungen', () => {
  let state = api.updateSetupDraftValue(freshState(), 'manufacturer', 'sofar');
  state = api.updateSetupDraftValue(state, 'victron.host', '192.0.2.10');
  state = api.updateSetupDraftValue(state, 'optimizer.allowGridCharge', true); // Häkchen § 14a/EEG
  // Keine Victron-Vorgaben (Port, Unit-ID, Register) in der neuen config.json.
  assert.deepEqual(plain(api.buildSetupConfig(state)), {
    manufacturer: 'sofar',
    victron: { host: '192.0.2.10' },
    pvCoupling: createDefaultConfig().pvCoupling,
    optimizer: { allowGridCharge: true }
  });
  let mqtt = api.updateSetupDraftValue(freshState(), 'manufacturer', 'dvhub-mqtt');
  mqtt = api.updateSetupDraftValue(mqtt, 'victron.mqtt.broker', 'mqtt://192.0.2.20:1883');
  assert.deepEqual(plain(api.buildSetupConfig(mqtt)).victron, { mqtt: { broker: 'mqtt://192.0.2.20:1883' } });
});

test('#59: Victron-Weg unverändert, vorhandene Config bleibt ganz', () => {
  const victron = api.updateSetupDraftValue(freshState(), 'victron.host', '192.0.2.10');
  // Wie bisher: die wirksame Vorgabe plus die Eingabe.
  const before = createDefaultConfig();
  before.victron.host = '192.0.2.10';
  assert.deepEqual(plain(api.buildSetupConfig(victron)), plain(before));
  let box = api.createSetupWizardState({
    definition: definition(), config: { victron: { host: '192.0.2.10' }, httpPort: 80 },
    effectiveConfig: createDefaultConfig(), meta: {}
  });
  box = api.updateSetupDraftValue(box, 'manufacturer', 'bridge-mqtt');
  box = api.updateSetupDraftValue(box, 'victron.mqtt.broker', 'mqtt://192.0.2.20:1883');
  // Zurück auf Victron: das unsichtbare Broker-Feld wird nicht mitgespeichert.
  box = api.updateSetupDraftValue(box, 'manufacturer', 'victron');
  assert.deepEqual(plain(api.buildSetupConfig(box)), { victron: { host: '192.0.2.10' }, httpPort: 80, manufacturer: 'victron' });
});

test('#59: die Seite spricht nicht mehr nur von Victron', () => {
  const html = fs.readFileSync(new URL('../public/setup.html', import.meta.url), 'utf8');
  assert.doesNotMatch(html, /Victron-Anlage verbinden|richtet die Victron-Anbindung ein/);
});

test('#59: die Beispieladresse aus dem Victron-Profil belegt das Broker-Feld nicht vor', () => {
  const effectiveConfig = createDefaultConfig();
  effectiveConfig.victron.mqtt = { broker: 'mqtt://192.168.1.10:1883' };
  // Frische 1.1-Box: /api/config liefert schon einen kleinen Block.
  let state = api.createSetupWizardState({
    definition: definition(), config: { schedule: {} }, effectiveConfig, meta: { needsSetup: true }
  });
  state = api.updateSetupDraftValue(state, 'manufacturer', 'bridge-mqtt');
  const broker = api.getVisibleSetupFieldsForStep(state, 'transport').find((f) => f.path === 'victron.mqtt.broker');
  assert.equal(api.buildSetupFieldRenderModel(state, broker).value, '');
});

/** Quelltext einer benannten Funktion (Klammer-Abgleich ab `function name(`). */
function extractFunction(src, name) {
  const start = src.indexOf(`function ${name}(`);
  assert.ok(start >= 0, `${name} nicht gefunden`);
  let depth = 0;
  for (let i = src.indexOf('{', start); i < src.length; i++) {
    if (src[i] === '{') depth++;
    else if (src[i] === '}' && --depth === 0) return src.slice(start, i + 1);
  }
  throw new Error(`${name}: Ende nicht gefunden`);
}

test('#59: die Einstellungen zeigen bei einem Beta-Hersteller denselben Hinweis', () => {
  const src = extractFunction(fs.readFileSync(new URL('../public/settings.js', import.meta.url), 'utf8'), 'fieldInfoNote');
  const man = definition().fields.find((f) => f.path === 'manufacturer');
  const note = (value) => new Function('findFieldDefinition', 'getVisibilityValue', 'eosHorizonHint', `${src}\nreturn fieldInfoNote;`)(
    () => man, () => value, null)('manufacturer');
  assert.deepEqual(note('sofar'), { text: man.betaHint, warn: true });
  assert.equal(note('victron'), null);
  assert.equal(note(undefined), null);
});
