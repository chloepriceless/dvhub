// test/settings-m34-inbetriebnahme.test.js — M34 C7: Inbetriebnahme in „Meine Anlage“, Liste, Zubau,
// „Aus Meine Anlage übernehmen“, ein Marktwert-Modus. Weg wie im Browser: GET /api/config laden
// (loadConfigPayloadState), Felder zeichnen, Entwurf ändern, collectConfigFromForm, dann normalisieren wie der
// Server (normalizeConfigInput) und wieder laden.
import test from 'node:test';
import assert from 'node:assert/strict';
import vm from 'node:vm';
import { getConfigDefinition, normalizeConfigInput } from '../config-model.js';
import { plantSizeKwp, premiumPlantsKwp } from '../services/forecast/effective-pv.js';
import { loadSettingsPage } from './helpers/settings-page.js';

const clone = (v) => JSON.parse(JSON.stringify(v));

// Feldbox-Form: Strings 12,32 + 11,88 über beide WR, zweiter Sungrow-WR 11,88 → Anlage 24,2 (nie 36,08).
function sungrowConfig(extra = {}) {
  return {
    manufacturer: 'sungrow',
    sungrow: { secondInverter: { host: '192.0.2.2', pvKwp: 11.88 } },
    forecast: { pv: { totalKwp: 24.2, strings: [{ label: 'Nord', kwp: 12.32, tiltDeg: 25, azimuthDeg: 0 }, { label: 'Süd', kwp: 11.88, tiltDeg: 40, azimuthDeg: 180 }] } },
    userEnergyPricing: { marketValueMode: 'annual', pvPlants: [], ...extra },
  };
}

function open(rawConfig) {
  const page = loadSettingsPage();
  const normalized = normalizeConfigInput(clone(rawConfig));
  page.context.__payload = { config: clone(normalized.persistedConfig), effectiveConfig: normalized.effectiveConfig, definition: getConfigDefinition(), meta: {} };
  vm.runInContext('loadConfigPayloadState(__payload)', page.context);
  const hidden = vm.runInContext('HIDDEN_FIELD_PATHS', page.context);
  for (const field of page.context.__payload.definition.fields) {
    if (field.type === 'array' || field.type === 'json' || hidden.includes(field.path)) continue;
    const model = page.context.buildFieldRenderModel(field);
    const input = page.context.createConfigInput(field, model.value, model.inherited);
    page.inputs.set(input.id, input);
  }
  return page;
}
const state = (page) => vm.runInContext('pvPlantState', page.context);
const setState = (page, patch) => { page.context.__patch = patch; vm.runInContext('pvPlantState = { ...pvPlantState, ...__patch }', page.context); };
const action = (page, name) => { page.context.__a = name; vm.runInContext('handlePvPlantAction(__a)', page.context); };
function save(page) {
  const out = JSON.parse(JSON.stringify(vm.runInContext('collectConfigFromForm()', page.context)));
  return { config: out, messages: JSON.parse(JSON.stringify(vm.runInContext('pvPlantApplyMessages', page.context))) };
}
const effective = (raw) => normalizeConfigInput(clone(raw)).effectiveConfig;

// Der Ersatz-Browser kennt kein Neuzeichnen; Aktionen zeichnen über renderSettingsShell.
function stubRender(page) { page.context.setTimeout = () => 0; vm.runInContext('renderSettingsShell = () => {}; jumpToCommissioning = () => false;', page.context); }

test('Größe im Browser = Größe des Servers (plantSizeKwp)', () => {
  const page = open(sungrowConfig());
  const cases = [
    sungrowConfig(),
    { manufacturer: 'sungrow', sungrow: { secondInverter: { host: 'x', pvKwp: 11.88 } }, forecast: { pv: { totalKwp: 12.32 } } },
    { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '', pvKwp: 11.88 } }, forecast: { pv: { totalKwp: 12.32 } } },
    { manufacturer: 'victron', sungrow: { secondInverter: { host: 'x', pvKwp: 11.88 } }, forecast: { pv: { totalKwp: 9.995 } } },
    { manufacturer: 'victron', forecast: { pv: { totalKwp: 0 } } },
    { manufacturer: 'victron', forecast: { pv: {} } },
  ];
  for (const cfg of cases) assert.equal(page.context.draftPlantSizeKwp(cfg), plantSizeKwp(cfg), JSON.stringify(cfg));
  assert.equal(page.context.draftPlantSizeKwp(cases[1]), 24.2, 'ohne Strings: Master + zweiter WR');
});

test('Nur Datum eintragen → verknüpfte Anlage 24,2 (nie 36,08), nach dem Neuladen ist das Datum da', () => {
  const page = open(sungrowConfig());
  stubRender(page);
  assert.equal(page.context.pvPlantModeOf(state(page)), 'simple');
  setState(page, { linkedDate: '2024-05-01' });
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.deepEqual(config.userEnergyPricing.pvPlants, []);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.plants, [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }]);
  const eff = effective(config);
  assert.equal(premiumPlantsKwp(eff.userEnergyPricing.pvPlants), 24.2);
  const again = open(normalizeConfigInput(config).persistedConfig);
  assert.equal(page.context.pvPlantModeOf(state(again)), 'linked');
  assert.equal(state(again).linkedDate, '2024-05-01');
});

test('Datum leer → „Meine Anlage“ lässt sich speichern, nichts angelegt', () => {
  const page = open(sungrowConfig());
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.equal(config.userEnergyPricing.pvPlantSet, undefined);
  assert.deepEqual(config.userEnergyPricing.pvPlants, []);
});

test('Datum ohne Anlagengröße → Speichern wird mit Hinweis angehalten, Datum bleibt im Entwurf', () => {
  const page = open({ manufacturer: 'victron', forecast: { pv: {} }, userEnergyPricing: { pvPlants: [] } });
  setState(page, { linkedDate: '2024-05-01' });
  const { messages } = save(page);
  assert.match(messages[0], /fehlt noch die Anlagengröße/);
  assert.equal(state(page).linkedDate, '2024-05-01');
});

test('Datum einer verknüpften Anlage löschen → nur diese Anlage entfällt', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open(sungrowConfig({ pvPlantSet: linked }));
  setState(page, { linkedDate: '' });
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.equal(config.userEnergyPricing.pvPlantSet, undefined);
});

test('Alte Anlagen bleiben unverändert sichtbar und gespeichert (Speichern ohne Änderung)', () => {
  const plants = [{ kwp: 9.8, commissionedAt: '2021-04-15', tiltDeg: 30 }, { kwp: 4.2, commissionedAt: '2023-09-01' }];
  const page = open(sungrowConfig({ pvPlants: plants }));
  assert.equal(page.context.pvPlantModeOf(state(page)), 'list');
  assert.equal(state(page).list.length, 2);
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.deepEqual(config.userEnergyPricing.pvPlants, plants);
  assert.equal(config.userEnergyPricing.pvPlantSet, undefined);
});

test('Feldbox: fester Eintrag 24,2 → „Aus Meine Anlage übernehmen“ → verknüpft, pvPlants bleibt für alte Versionen', () => {
  const fixed = [{ kwp: 24.2, commissionedAt: '2024-05-01', tiltDeg: 30 }];
  const page = open(sungrowConfig({ pvPlants: fixed }));
  stubRender(page);
  const size = page.context.draftPlantSizeKwp(page.context.currentDraftConfigWithStrings());
  assert.equal(page.context.canLinkPvPlant(state(page), size), true);
  action(page, 'link');
  assert.equal(page.context.pvPlantModeOf(state(page)), 'linked');
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.deepEqual(config.userEnergyPricing.pvPlants, fixed);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.legacy, fixed);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.plants, [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2, tiltDeg: 30 }]);
  const eff = effective(config).userEnergyPricing;
  assert.equal(eff.pvPlantsState.active, 'set');
  assert.equal(premiumPlantsKwp(eff.pvPlants), 24.2);
});

test('„Übernehmen“ nur bei genau einer Anlage', () => {
  const page = open(sungrowConfig({ pvPlants: [{ kwp: 9.8, commissionedAt: '2021-04-15' }, { kwp: 4.2, commissionedAt: '2023-09-01' }] }));
  assert.equal(page.context.canLinkPvPlant(state(page), 24.2), false);
  const none = open(sungrowConfig());
  assert.equal(none.context.canLinkPvPlant(state(none), 24.2), false);
});

test('Zubau 24,2 → 30: Frage, „Ja, Zubau“ → zwei feste Anlagen, Datum der zweiten Pflicht', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const raw = { manufacturer: 'victron', forecast: { pv: { totalKwp: 30 } }, userEnergyPricing: { pvPlants: [], pvPlantSet: linked } };
  const page = open(raw);
  stubRender(page);
  assert.deepEqual(JSON.parse(JSON.stringify(page.context.pvSizeChangeOf(state(page), 30))), { confirmedKwp: 24.2, currentKwp: 30 });
  action(page, 'extension');
  assert.equal(page.context.pvPlantModeOf(state(page)), 'list');
  const blocked = save(page);
  assert.match(blocked.messages.join(' '), /Anlage 2: Inbetriebnahme fehlt/);
  setState(page, { list: state(page).list.map((p, i) => (i === 1 ? { ...p, commissionedAt: '2026-11-20' } : p)) });
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.plants, [{ kwp: 24.2, commissionedAt: '2024-05-01' }, { kwp: 5.8, commissionedAt: '2026-11-20' }]);
  assert.deepEqual(config.userEnergyPricing.pvPlants, []);
  assert.equal(premiumPlantsKwp(effective(config).userEnergyPricing.pvPlants), 30);
});

test('Korrektur 24,2 → 30: „Nein, nur korrigiert“ → Prämie mit 30', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open({ manufacturer: 'victron', forecast: { pv: { totalKwp: 30 } }, userEnergyPricing: { pvPlants: [], pvPlantSet: linked } });
  stubRender(page);
  action(page, 'correction');
  const { config } = save(page);
  assert.equal(config.userEnergyPricing.pvPlantSet.plants[0].confirmedKwp, 30);
  const eff = effective(config).userEnergyPricing;
  assert.equal(eff.pvPlantsState.sizeChange, null);
  assert.equal(premiumPlantsKwp(eff.pvPlants), 30);
});

test('Zweite Anlage („Weitere PV-Anlage mit anderer Inbetriebnahme“) → zwei feste Anlagen', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open(sungrowConfig({ pvPlantSet: linked }));
  stubRender(page);
  action(page, 'more');
  setState(page, { list: state(page).list.map((p, i) => (i === 1 ? { ...p, kwp: '5', commissionedAt: '2026-01-10' } : p)) });
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.plants, [{ kwp: 24.2, commissionedAt: '2024-05-01' }, { kwp: 5, commissionedAt: '2026-01-10' }]);
});

test('In einer älteren Version geänderte Liste: Frage; „Gespeicherte Anlagen verwenden“ setzt nur legacy', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open(sungrowConfig({ pvPlants: [{ kwp: 20, commissionedAt: '2020-01-01' }], pvPlantSet: linked }));
  stubRender(page);
  assert.equal(state(page).lockReason, 'legacy_changed');
  const untouched = save(page).config;
  assert.deepEqual(untouched.userEnergyPricing.pvPlantSet, normalizeConfigInput(sungrowConfig({ pvPlants: [{ kwp: 20, commissionedAt: '2020-01-01' }], pvPlantSet: linked })).persistedConfig.userEnergyPricing.pvPlantSet, 'ohne Antwort bleibt alles');
  action(page, 'use-set');
  const { config } = save(page);
  assert.deepEqual(config.userEnergyPricing.pvPlants, [{ kwp: 20, commissionedAt: '2020-01-01' }]);
  assert.deepEqual(config.userEnergyPricing.pvPlantSet.legacy, [{ kwp: 20, commissionedAt: '2020-01-01' }]);
  assert.equal(effective(config).userEnergyPricing.pvPlantsState.active, 'set');
  const list = open(sungrowConfig({ pvPlants: [{ kwp: 20, commissionedAt: '2020-01-01' }], pvPlantSet: linked }));
  stubRender(list);
  action(list, 'use-list');
  assert.equal(save(list).config.userEnergyPricing.pvPlantSet, undefined);
});

test('Marktwert-Modus: genau ein Feld; ändern + gleichzeitig anderes Feld → gespeichert wird der neue Modus', () => {
  const fields = getConfigDefinition().fields.filter((f) => f.path === 'userEnergyPricing.marketValueMode');
  assert.equal(fields.length, 1);
  const page = open(sungrowConfig());
  const select = [...page.inputs.values()].find((el) => el.tagName === 'SELECT' && el.children.some((o) => o.value === 'monthly') && el.children.some((o) => o.value === 'annual') && el.children.length === 2);
  assert.ok(select, 'Auswahlfeld des Modus');
  select.value = 'monthly';
  setState(page, { linkedDate: '2024-05-01' });
  const { config } = save(page);
  assert.equal(config.userEnergyPricing.marketValueMode, 'monthly');
  assert.equal(config.userEnergyPricing.pvPlantSet.plants[0].commissionedAt, '2024-05-01');
  assert.equal(vm.runInContext('typeof marketValueModeDraft', page.context), 'undefined');
});

test('Export/Import: die Verknüpfung bleibt (Datei → Server → Seite → Speichern)', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const exported = normalizeConfigInput(sungrowConfig({ pvPlantSet: linked })).persistedConfig;
  const imported = normalizeConfigInput(JSON.parse(JSON.stringify(exported))).persistedConfig;
  const page = open(imported);
  const { config } = save(page);
  assert.deepEqual(normalizeConfigInput(config).persistedConfig.userEnergyPricing.pvPlantSet, exported.userEnergyPricing.pvPlantSet);
});

test('Ohne Datum kein BNetzA-Abruf, mit Datum (verknüpft) schon', async () => {
  const { applicableValuesNeeded } = await import('../bundesnetzagentur-applicable-values.js');
  const page = open(sungrowConfig());
  assert.equal(applicableValuesNeeded(effective(save(page).config)), false);
  setState(page, { linkedDate: '2024-05-01' });
  assert.equal(applicableValuesNeeded(effective(save(page).config)), true);
});

test('Codex b1352130: Zubau-Größe aus dem Entwurf (Gesamt kWp gerade auf 35 geändert → 24,2 + 10,8)', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open({ manufacturer: 'victron', forecast: { pv: { totalKwp: 30 } }, userEnergyPricing: { pvPlants: [], pvPlantSet: linked } });
  stubRender(page);
  vm.runInContext("currentDraftConfig.forecast.pv.totalKwp = 35", page.context);
  action(page, 'extension');
  assert.deepEqual(JSON.parse(JSON.stringify(state(page).list.map((p) => p.kwp))), [24.2, 10.8]);
});

test('Codex b1352130: alle festen Anlagen entfernt → die frühere Liste lebt nicht wieder auf', () => {
  const set = { v: 1, legacy: [{ kwp: 9.8, commissionedAt: '2021-04-15' }], plants: [{ kwp: 24.2, commissionedAt: '2024-05-01' }, { kwp: 5.8, commissionedAt: '2026-11-20' }] };
  const page = open(sungrowConfig({ pvPlants: [{ kwp: 9.8, commissionedAt: '2021-04-15' }], pvPlantSet: set }));
  assert.equal(state(page).listTarget, 'set');
  setState(page, { list: [] });
  const { config, messages } = save(page);
  assert.deepEqual(messages, []);
  assert.equal(config.userEnergyPricing.pvPlantSet, undefined);
  assert.deepEqual(config.userEnergyPricing.pvPlants, []);
});

test('Codex b1352130: nur das Datum geändert → die Seite meldet eine ungespeicherte Änderung', () => {
  const page = open(sungrowConfig());
  stubRender(page);
  const wrap = page.context.renderPlantCommissioningRow();
  const find = (el) => (el.id === 'plantCommissionedAt' ? el : (el.children || []).map(find).find(Boolean));
  const input = find(wrap);
  assert.ok(input, 'Datumsfeld');
  let changed = false;
  page.context.document.body.classList.toggle = (name, on) => { if (name === 'has-changes') changed = on; };
  input.value = '2024-05-01';
  input.fire('change');
  assert.equal(state(page).dirty, true);
  assert.equal(changed, true);
  // Codex 43f21982: zurückgenommen → keine Änderung mehr.
  input.value = '';
  input.fire('change');
  assert.equal(changed, false);
});

test('Codex 43f21982: verknüpfte Anlage, Datum geändert und zurück → nichts geändert', () => {
  const linked = { v: 1, legacy: [], plants: [{ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp: 24.2 }] };
  const page = open(sungrowConfig({ pvPlantSet: linked }));
  stubRender(page);
  const find = (el) => (el.id === 'plantCommissionedAt' ? el : (el.children || []).map(find).find(Boolean));
  const input = find(page.context.renderPlantCommissioningRow());
  let changed = null;
  page.context.document.body.classList.toggle = (name, on) => { if (name === 'has-changes') changed = on; };
  input.value = '2024-06-01'; input.fire('change');
  assert.equal(changed, true);
  input.value = '2024-05-01'; input.fire('change');
  assert.equal(changed, false);
});

test('Codex af618340: Datum ohne Anlagengröße (noch nicht speicherbar) zählt trotzdem als Änderung', () => {
  const page = open({ manufacturer: 'victron', userEnergyPricing: { pvPlants: [] } });
  stubRender(page);
  const find = (el) => (el.id === 'plantCommissionedAt' ? el : (el.children || []).map(find).find(Boolean));
  const input = find(page.context.renderPlantCommissioningRow());
  assert.ok(input, 'Datumsfeld');
  let changed = null;
  page.context.document.body.classList.toggle = (name, on) => { if (name === 'has-changes') changed = on; };
  input.value = '2024-05-01'; input.fire('change');
  assert.equal(changed, true);
  input.value = ''; input.fire('change');
  assert.equal(changed, false);
});
