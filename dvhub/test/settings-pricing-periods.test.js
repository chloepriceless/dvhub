import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

function loadPricingHelpers() {
  const settingsPath = fileURLToPath(new URL('../public/settings.js', import.meta.url));
  const source = fs.readFileSync(settingsPath, 'utf8');
  const sandbox = {
    console,
    globalThis: {},
    window: {
      DVhubCommon: {},
      addEventListener() {},
      setTimeout() {}
    }
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(source, sandbox, { filename: path.basename(settingsPath) });
  return sandbox.DVhubSettingsPricingPeriods;
}

const {
  addPricingPeriod,
  createEmptyPricingPeriod,
  removePricingPeriod,
  serializePricingPeriods,
  validatePricingPeriods
} = loadPricingHelpers();

test('pricing period rows can be added and removed', () => {
  const added = addPricingPeriod([]);
  const addedTwice = addPricingPeriod(added);
  const removed = removePricingPeriod(addedTwice, addedTwice[0].id);

  assert.equal(added.length, 1);
  assert.equal(addedTwice.length, 2);
  assert.equal(removed.length, 1);
  assert.equal(removed[0].id, addedTwice[1].id);
});

test('pricing periods serialize into userEnergyPricing.periods payloads', () => {
  const serialized = serializePricingPeriods([
    {
      ...createEmptyPricingPeriod(0),
      id: 'winter-fixed',
      label: 'Winter',
      startDate: '2026-01-01',
      endDate: '2026-03-31',
      mode: 'fixed',
      fixedGrossImportCtKwh: '31.5'
    },
    {
      ...createEmptyPricingPeriod(1),
      id: 'summer-dynamic',
      label: 'Sommer',
      startDate: '2026-04-01',
      endDate: '2026-12-31',
      mode: 'dynamic',
      dynamicComponents: {
        energyMarkupCtKwh: '0',
        gridChargesCtKwh: '8.5',
        leviesAndFeesCtKwh: '3',
        vatPct: '19'
      }
    }
  ]);

  assert.equal(serialized[0].fixedGrossImportCtKwh, 31.5);
  assert.equal(serialized[1].dynamicComponents.gridChargesCtKwh, 8.5);
  assert.equal(serialized[1].dynamicComponents.vatPct, 19);
});

test('pricing period validation reports overlaps and missing fields before save', () => {
  const result = validatePricingPeriods([
    {
      ...createEmptyPricingPeriod(0),
      id: 'winter-fixed',
      startDate: '2026-01-01',
      endDate: '2026-03-31',
      mode: 'fixed',
      fixedGrossImportCtKwh: '31.5'
    },
    {
      ...createEmptyPricingPeriod(1),
      id: 'overlap-fixed',
      startDate: '2026-03-15',
      endDate: '2026-04-30',
      mode: 'fixed',
      fixedGrossImportCtKwh: '32'
    },
    {
      ...createEmptyPricingPeriod(2),
      id: 'missing-fixed',
      startDate: '2026-05-01',
      endDate: '2026-05-31',
      mode: 'fixed',
      fixedGrossImportCtKwh: ''
    }
  ]);

  assert.equal(result.valid, false);
  assert.match(result.messages.join('\n'), /Bruttopreis fehlt/i);
  assert.match(result.messages.join('\n'), /überschneidet/i);
});

test('config definition exposes the small market automation fields and advanced stages', async () => {
  const { getConfigDefinition } = await import('../config-model.js');
  const definition = getConfigDefinition();
  const paths = definition.fields.map((field) => field.path).filter(Boolean);

  assert.ok(paths.includes('schedule.smallMarketAutomation.enabled'));
  assert.ok(paths.includes('schedule.smallMarketAutomation.searchWindowStart'));
  assert.ok(paths.includes('schedule.smallMarketAutomation.location.latitude'));
  // aggressivePremiumPct hatte nie eine Wirkung und steht nicht mehr in der Oberfläche.
  assert.equal(paths.includes('schedule.smallMarketAutomation.aggressivePremiumPct'), false);
  assert.ok(paths.includes('schedule.smallMarketAutomation.minSocPct'));
  assert.ok(paths.includes('schedule.smallMarketAutomation.forecastAware'));
  assert.ok(paths.includes('schedule.smallMarketAutomation.stages'));
});

test('Kleine Börsenautomatik: eigener Abschnitt für die Reserve; alles sichtbar', async () => {
  const { getConfigDefinition } = await import('../config-model.js');
  const fields = getConfigDefinition().fields.filter((f) => String(f.path).startsWith('schedule.smallMarketAutomation.'));
  const by = (key) => fields.find((f) => f.path === `schedule.smallMarketAutomation.${key}`);
  assert.equal(by('minSocPct').group, 'smaReserve');
  assert.equal(by('forecastAware').group, 'smaReserve');
  assert.match(by('minSocPct').groupLabel, /Reserve \(wird nicht verkauft\)/);
  // Immer sichtbar: die Seite hebt je nach Betriebsart hervor, statt zu verstecken.
  // Einzige Ausnahme: der Sicherheitspuffer gehört zur Prognose-Anpassung.
  for (const f of fields.filter((x) => x !== by('forecastSafetyMarginKwh'))) {
    assert.equal(f.visibleWhenPath, undefined, f.path);
    assert.equal(f.visibleWhenAny, undefined, f.path);
  }
  assert.deepEqual(by('forecastSafetyMarginKwh').visibleWhenPath, { path: 'schedule.smallMarketAutomation.forecastAware', equals: true });
  assert.equal(by('forecastSafetyMarginKwh').group, 'smaReserve');
  const groups = [...new Set(fields.map((f) => f.group))];
  assert.deepEqual(groups, ['smallMarketAutomation', 'smaReserve', 'smaBattery', 'smaLocation', 'smaAdvanced']);
});

// Audit 2026-10-14, Befund 4: Speichern in den Einstellungen warf die §14a-
// Modul-3-Angaben und die Kosten eines Zeitraums weg (die Seite hat dafür keine
// eigenen Felder, schickte sie aber auch nicht zurück).
test('pricing periods keep §14a module 3 and costs through save', () => {
  const windows = { window1: { enabled: true, label: 'NT', start: '00:00', end: '06:00', priceCtKwh: 12.3 } };
  const costs = { baseFeeEurMonth: 9.9 };
  const saved = JSON.parse(JSON.stringify(serializePricingPeriods([{
    id: 'p1', label: '2026', startDate: '2026-01-01', endDate: '2026-12-31', mode: 'fixed',
    fixedGrossImportCtKwh: '26.9', usesParagraph14aModule3: true, module3Windows: windows, costs,
  }])));
  assert.deepEqual(saved, [{
    id: 'p1', label: '2026', startDate: '2026-01-01', endDate: '2026-12-31', mode: 'fixed',
    fixedGrossImportCtKwh: 26.9, usesParagraph14aModule3: true, module3Windows: windows, costs,
  }]);
});

test('Zeitraum „Vom Stromanbieter“: Bestandteile freiwillig, leere Felder fallen weg (2026-10-21)', () => {
  const period = {
    ...createEmptyPricingPeriod(0),
    startDate: '2026-11-01',
    endDate: '2027-10-31',
    mode: 'provider',
    dynamicComponents: { energyMarkupCtKwh: '', gridChargesCtKwh: '9.5', leviesAndFeesCtKwh: '', vatPct: '19' }
  };
  const [serialized] = serializePricingPeriods([period]);
  assert.equal(serialized.mode, 'provider');
  assert.equal(serialized.fixedGrossImportCtKwh, undefined);
  assert.deepEqual({ ...serialized.dynamicComponents }, { gridChargesCtKwh: 9.5, vatPct: 19 });
  const result = validatePricingPeriods([{ ...period, dynamicComponents: {} }]);
  assert.equal(result.valid, true, result.messages.join('; '));
  assert.equal(result.periods[0].dynamicComponents, undefined);
});

// Codex 0e8cff4c P2 (23.11.2026): die Grundgebühr eines Zeitraums ging beim
// Speichern verloren, weil der Serializer den Zeitraum neu aufbaut.
test('Zeitraum-Grundgebühr übersteht das Speichern; leer fällt weg', () => {
  const [kept] = JSON.parse(JSON.stringify(serializePricingPeriods([{
    id: 'p1', label: 'Stadtwerke', startDate: '2025-01-01', endDate: '2026-03-14', mode: 'fixed',
    fixedGrossImportCtKwh: '30', baseFeeEurMonth: '11.5'
  }])));
  assert.equal(kept.baseFeeEurMonth, 11.5);
  const [dyn] = serializePricingPeriods([{
    id: 'p2', startDate: '2026-03-15', endDate: '2026-12-31', mode: 'dynamic',
    dynamicComponents: { energyMarkupCtKwh: 1, gridChargesCtKwh: 10, leviesAndFeesCtKwh: 3, vatPct: 19 }, baseFeeEurMonth: 0
  }]);
  assert.equal(dyn.baseFeeEurMonth, 0);
  const [empty] = serializePricingPeriods([{ id: 'p3', startDate: '2026-01-01', endDate: '2026-01-31', mode: 'fixed', fixedGrossImportCtKwh: 30, baseFeeEurMonth: '' }]);
  assert.equal('baseFeeEurMonth' in empty, false);
});

test('Dynamischer Zeitraum: leere Preisfelder bleiben leer und sperren das Speichern, eine 0 bleibt 0 (T13-2)', () => {
  const period = { ...createEmptyPricingPeriod(0), startDate: '2027-01-01', endDate: '2027-12-31', mode: 'dynamic' };
  const leer = validatePricingPeriods([period]);
  assert.equal(leer.valid, false);
  assert.match(leer.messages[0], /unvollständig/);
  assert.match(leer.messages[0], /Energie-Aufschlag, Netzentgelte, Umlagen & Abgaben/);
  assert.match(leer.messages[0], /0 eintragen/);
  assert.deepEqual({ ...leer.periods[0].dynamicComponents }, { vatPct: 19 }, 'leer wird nicht zu 0 ct');

  const nullen = validatePricingPeriods([{ ...period, dynamicComponents: { energyMarkupCtKwh: '0', gridChargesCtKwh: 0, leviesAndFeesCtKwh: '0', vatPct: 0 } }]);
  assert.equal(nullen.valid, true);
  assert.deepEqual({ ...nullen.periods[0].dynamicComponents }, { energyMarkupCtKwh: 0, gridChargesCtKwh: 0, leviesAndFeesCtKwh: 0, vatPct: 0 });
});
