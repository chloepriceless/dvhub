// Einstellungen → Eigener Strompreis: „Aufschlag auf den Börsenpreis (%)“ (energyMarkupPct).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { loadSettingsPage, makeElement } from './helpers/settings-page.js';

const PCT = 'dynamicComponents.energyMarkupPct';
const DYN = { energyMarkupCtKwh: 2, gridChargesCtKwh: 10, leviesAndFeesCtKwh: 3, vatPct: 19 };

function period(extra = {}, mode = 'dynamic') {
  return { id: 'p', startDate: '2027-01-01', endDate: '2027-12-31', mode, dynamicComponents: { ...DYN, ...extra } };
}

function render(uep) {
  const { context } = loadSettingsPage();
  context.document.createElement = (tag) => Object.assign(makeElement(tag), { querySelectorAll: () => [], querySelector: () => null });
  context.__load = { config: { userEnergyPricing: uep }, effectiveConfig: { userEnergyPricing: uep }, definition: { fields: [] }, meta: {} };
  vm.runInContext('loadConfigPayloadState(__load)', context);
  return vm.runInContext('renderPricingPeriodsEditor().innerHTML', context);
}

const count = (html, needle) => html.split(needle).length - 1;

test('Feld mit Hilfetext steht beim eigenen dynamischen Tarif, Standard und Zeitraum', () => {
  const html = render({ mode: 'dynamic', dynamicComponents: { ...DYN, energyMarkupPct: 3 }, periods: [period({ energyMarkupPct: 4 })] });
  assert.match(html, /data-std-path="dynamicComponents\.energyMarkupPct"[^>]*min="0" max="100" value="3"/);
  assert.match(html, /data-period-path="dynamicComponents\.energyMarkupPct"[^>]*value="4"/);
  assert.equal(count(html, 'Aufschlag auf den Börsenpreis (%)'), 2);
  assert.match(html, /Börsenpreis plus 3 %\. Dann hier 3 eintragen/);
});

test('Kein Prozentfeld beim Festpreis und beim Preis vom Stromanbieter', () => {
  for (const mode of ['fixed', 'provider']) {
    const html = render({ mode, dynamicComponents: DYN, periods: [period({}, mode)] });
    assert.equal(count(html, PCT), 0, mode);
  }
});

test('Zeitraum: Prozentwert wird gespeichert, leer fällt weg und macht den Tarif nicht unvollständig', () => {
  const { context } = loadSettingsPage();
  const { validatePricingPeriods } = context.DVhubSettingsPricingPeriods;
  const mit = validatePricingPeriods([period({ energyMarkupPct: '3' })]);
  assert.equal(mit.valid, true);
  assert.equal(mit.periods[0].dynamicComponents.energyMarkupPct, 3);
  const leer = validatePricingPeriods([period({ energyMarkupPct: '' })]);
  assert.equal(leer.valid, true);
  assert.equal('energyMarkupPct' in leer.periods[0].dynamicComponents, false);
  for (const bad of ['-1', '101']) {
    const r = validatePricingPeriods([period({ energyMarkupPct: bad })]);
    assert.equal(r.valid, false, bad);
    assert.match(r.messages[0], /zwischen 0 und 100/);
  }
});

test('Das Feld ist nur im Preis-Editor, nicht zusätzlich im allgemeinen Formular', () => {
  const source = fs.readFileSync(fileURLToPath(new URL('../public/settings.js', import.meta.url)), 'utf8');
  assert.match(source, /'userEnergyPricing\.dynamicComponents\.energyMarkupPct',/);
  const definition = JSON.parse(fs.readFileSync(fileURLToPath(new URL('../../crates/dvhub-api/data/config-definition.json', import.meta.url)), 'utf8'));
  const field = definition.definition.fields.find((f) => f.path === `userEnergyPricing.${PCT}`);
  assert.deepEqual([field.type, field.min, field.max], ['number', 0, 100]);
});
