// test/pv-plant-set.test.js — PV-Anlagen dieser Version: userEnergyPricing.pvPlantSet (M34, C2).
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadConfigFile, normalizeConfigInput, saveConfigFile } from '../config-model.js';
import { effectivePvKwp } from '../services/forecast/effective-pv.js';
import { mergeAgainstBaseWithConflicts } from '../services/config-base-merge.js';
import { resolvePlants } from '../services/forecast/pvnode-client.js';
import { resolvePlanesFromConfig } from '../pvgis-expected-production.js';
import { keepLastPlantSize, parsePvPlantSet, pvPlantSetSaveError } from '../services/pv-plants.js';

const clone = (v) => JSON.parse(JSON.stringify(v));
const HERSTELLER = fileURLToPath(new URL('../hersteller', import.meta.url));
const zweiterWr = { manufacturer: 'sungrow', sungrow: { secondInverter: { host: '192.0.2.10', pvKwp: 11.88 } } };
const dach = [{ kwp: 12.32, tiltDeg: 40, azimuthDeg: 216 }, { kwp: 11.88, tiltDeg: 40, azimuthDeg: 25 }];
const fest = { kwp: 20, commissionedAt: '2023-03-01', tiltDeg: 30, azimuthDeg: 180, skyObstructionConfig: 'h', shadingConfig: 's' };
const verknuepft = (confirmedKwp = 24.2, extra = {}) => ({ commissionedAt: '2024-05-01', kwpSource: 'plant', confirmedKwp, ...extra });
const satz = (plants, { legacy = [], ...rest } = {}) => ({ v: 1, legacy, plants, ...rest });
const config = ({ pv = { totalKwp: 24.2 }, pvPlants = [], set, ...rest } = {}) => ({
  ...rest, forecast: { pv }, userEnergyPricing: { pvPlants, ...(set !== undefined && { pvPlantSet: set }) }
});
const wirksam = (raw) => normalizeConfigInput(clone(raw)).effectiveConfig.userEnergyPricing;

test('ohne pvPlantSet bleibt alles Feld für Feld wie bisher', () => {
  const n = normalizeConfigInput(config({ pvPlants: [fest] }));
  assert.deepEqual(n.effectiveConfig.userEnergyPricing.pvPlants, [{
    kwp: 20, commissionedAt: '2023-03-01', tiltDeg: 30, azimuthDeg: 180, skyObstructionConfig: 'h', shadingConfig: 's'
  }]);
  for (const part of [n.rawConfig, n.effectiveConfig]) {
    assert.equal('pvPlantSet' in part.userEnergyPricing, false);
    assert.equal('pvPlantsState' in part.userEnergyPricing, false);
  }
  // Nie verknüpft und keine Größe: auch dann nichts erfinden.
  assert.deepEqual(wirksam(config({ pv: {} })).pvPlants, []);
});

test('verknüpft: 24,2 aus Dachflächen plus zweitem WR, nie 36,08; gespeichert wird keine feste kWp', () => {
  for (const configLevel of ['detailed', 'simple', undefined]) {
    const n = normalizeConfigInput({ ...zweiterWr, ...config({ pv: { ...(configLevel && { configLevel }), totalKwp: 1, strings: dach }, set: satz([verknuepft()]) }) });
    assert.deepEqual(n.effectiveConfig.userEnergyPricing.pvPlants, [
      { commissionedAt: '2024-05-01', kwpSource: 'plant', kwp: 24.2, premiumKwp: 24.2, baseKwp: 24.2 }
    ]);
    assert.deepEqual(n.rawConfig.userEnergyPricing.pvPlantSet, satz([verknuepft()], { lastSizeKwp: 24.2, lastBaseKwp: 24.2 }));
    assert.deepEqual(n.rawConfig.userEnergyPricing.pvPlants, []);
    assert.equal('pvPlantSet' in n.effectiveConfig.userEnergyPricing, false);
  }
});

test('ohne Dachflächen: Prämie 24,2, Grundlage für Lizenz und Deckel 12,32; nach einer festen Anlage 24,2', () => {
  const neu = wirksam({ ...zweiterWr, ...config({ pv: { totalKwp: 12.32 }, set: satz([verknuepft()]) }) }).pvPlants[0];
  assert.deepEqual([neu.kwp, neu.premiumKwp, neu.baseKwp], [24.2, 24.2, 12.32]);
  const vorherFest = wirksam({ ...zweiterWr, ...config({ pv: { totalKwp: 12.32 }, pvPlants: [fest], set: satz([verknuepft()], { legacy: [fest] }) }) }).pvPlants;
  assert.equal(vorherFest.length, 1, 'die alte feste Anlage zählt nicht zusätzlich');
  assert.deepEqual([vorherFest[0].kwp, vorherFest[0].baseKwp], [24.2, 24.2]);
});

test('Größe geändert: Prämie nimmt die bestätigte, sonst gilt sofort die aktuelle; 24,996 bleibt genau', () => {
  for (const [neu, zeigt] of [[30, true], [20, true], [24.2, false]]) {
    const u = wirksam(config({ pv: { totalKwp: neu }, set: satz([verknuepft()]) }));
    assert.deepEqual([u.pvPlants[0].kwp, u.pvPlants[0].premiumKwp, u.pvPlants[0].baseKwp], [neu, 24.2, neu]);
    assert.deepEqual(u.pvPlantsState.sizeChange, zeigt ? { confirmedKwp: 24.2, currentKwp: neu } : null);
  }
  const genau = normalizeConfigInput(config({ pv: { totalKwp: 24.996 }, set: satz([verknuepft(24.996)]) }));
  assert.equal(genau.effectiveConfig.userEnergyPricing.pvPlants[0].baseKwp, 24.996);
  assert.equal(genau.rawConfig.userEnergyPricing.pvPlantSet.lastBaseKwp, 24.996);
  assert.equal(genau.effectiveConfig.userEnergyPricing.pvPlantsState.sizeChange, null);
});

test('Größe fehlt: zuletzt eingetragene für alles außer der Prämie, dort die bestätigte; die Prognose erfindet nichts', () => {
  const raw = config({ pv: {}, set: satz([verknuepft(12)], { lastSizeKwp: 30, lastBaseKwp: 30 }) });
  const n = normalizeConfigInput(raw);
  const u = n.effectiveConfig.userEnergyPricing;
  assert.deepEqual([u.pvPlants[0].kwp, u.pvPlants[0].premiumKwp, u.pvPlants[0].baseKwp], [30, 12, 30]);
  assert.equal(u.pvPlantsState.sizeMissing, true);
  assert.equal(effectivePvKwp(n.effectiveConfig), null);
  assert.deepEqual([n.rawConfig.userEnergyPricing.pvPlantSet.lastSizeKwp, n.rawConfig.userEnergyPricing.pvPlantSet.lastBaseKwp], [30, 30]);
});

test('feste Anlagen (Zubau, zweite Anlage): nur der Satz zählt, Nachkommastellen und Zusatzfelder bleiben', () => {
  const plants = [{ ...fest, kwp: 24.996 }, { commissionedAt: '2026-02-01', kwp: 5.8, kwpSource: 'manual' }];
  const u = wirksam(config({ pvPlants: [fest], set: satz(plants, { legacy: [fest] }) }));
  assert.deepEqual(u.pvPlants, [
    { commissionedAt: '2023-03-01', kwp: 24.996, tiltDeg: 30, azimuthDeg: 180, skyObstructionConfig: 'h', shadingConfig: 's', premiumKwp: 24.996 },
    { commissionedAt: '2026-02-01', kwp: 5.8, premiumKwp: 5.8 }
  ]);
});

test('alte Liste anderswo geändert: die Liste gilt, beide Stände bleiben gespeichert', () => {
  const set = satz([verknuepft()], { legacy: [fest] });
  for (const pvPlants of [[{ ...fest, kwp: 19 }], [], [fest, { kwp: 5, commissionedAt: '2026-01-01' }], [{ ...fest, commissionedAt: '2023-04-01' }]]) {
    const n = normalizeConfigInput(config({ pvPlants, set }));
    assert.deepEqual(n.effectiveConfig.userEnergyPricing.pvPlantsState, { active: 'list', reason: 'legacy_changed' });
    assert.deepEqual(n.effectiveConfig.userEnergyPricing.pvPlants, n.rawConfig.userEnergyPricing.pvPlants);
    assert.equal(n.rawConfig.userEnergyPricing.pvPlants.length, pvPlants.length);
    assert.deepEqual(n.rawConfig.userEnergyPricing.pvPlantSet.plants, set.plants);
  }
  // Nur die Rundung alter Versionen (24,996 → 25) ist keine Änderung.
  const gerundet = { ...fest, kwp: 24.996 };
  assert.equal(wirksam(config({ pvPlants: [{ ...fest, kwp: 25 }], set: satz([verknuepft()], { legacy: [gerundet] }) })).pvPlantsState.active, 'set');
});

const UNGUELTIG = {
  kein_objekt: [], neuere_fassung: { v: 2, legacy: [], plants: [verknuepft()], neu: 1 }, ohne_legacy: { v: 1, plants: [verknuepft()] },
  leer: satz([]), ohne_datum: satz([{ kwp: 5 }]), kein_kalendertag: satz([{ kwp: 5, commissionedAt: '2024-02-31' }]),
  kwp_null: satz([{ kwp: 0, commissionedAt: '2024-05-01' }]), kwp_text: satz([{ kwp: '5', commissionedAt: '2024-05-01' }]),
  unbestaetigt: satz([{ commissionedAt: '2024-05-01', kwpSource: 'plant' }]), quelle: satz([{ ...verknuepft(), kwpSource: 'x' }]),
  zwei_verknuepft: satz([verknuepft(), verknuepft()]), verknuepft_plus_fest: satz([verknuepft(), fest]),
  neigung: satz([verknuepft(24.2, { tiltDeg: 91 })])
};
for (const [name, set] of Object.entries(UNGUELTIG)) {
  test(`ungültiger Satz (${name}): bleibt unverändert, pvPlants gilt, die API lehnt ihn ab`, () => {
    const raw = config({ pvPlants: [fest], set });
    const n = normalizeConfigInput(clone(raw));
    assert.deepEqual(n.rawConfig.userEnergyPricing.pvPlantSet, set);
    assert.deepEqual(n.effectiveConfig.userEnergyPricing.pvPlantsState, { active: 'list', reason: 'invalid' });
    assert.equal(n.effectiveConfig.userEnergyPricing.pvPlants[0].kwp, 20);
    assert.ok(n.warnings.some((w) => w.startsWith('userEnergyPricing.pvPlantSet:')));
    assert.match(pvPlantSetSaveError(raw, config()), /^pv_plant_set_/);
    // Schon so gespeichert: andere Einstellungen lassen sich weiter speichern.
    assert.equal(pvPlantSetSaveError(clone(raw), raw), null);
  });
}

test('API: eine Verknüpfung braucht eine eingetragene oder schon bekannte Größe', () => {
  const ohne = config({ pv: {}, set: satz([verknuepft()]) });
  assert.equal(pvPlantSetSaveError(ohne, config({ pv: {} })), 'pv_plant_set_size_missing');
  assert.equal(pvPlantSetSaveError(ohne, config()), null, 'Größe wird gerade gelöscht, die Box kennt sie');
  assert.equal(pvPlantSetSaveError(config({ set: satz([verknuepft()]) }), config({ pv: {} })), null);
  assert.equal(pvPlantSetSaveError(config({ pv: {}, set: satz([fest]) }), undefined), null, 'feste Anlagen brauchen sie nicht');
  assert.equal(pvPlantSetSaveError(config(), config()), null);
});

test('API: Größe schon länger gelöscht, Aufrufer schickt das Serverfeld nicht mit: Speichern geht (Codex 7148ff42, P2)', () => {
  const box = normalizeConfigInput(config({ pv: {}, set: satz([verknuepft(12)], { lastSizeKwp: 30, lastBaseKwp: 30 }) })).rawConfig;
  const next = config({ pv: {}, set: satz([verknuepft(12)]) });
  assert.equal(pvPlantSetSaveError(next, box), null);
  keepLastPlantSize(next, box);
  assert.deepEqual([wirksam(next).pvPlants[0].kwp, wirksam(next).pvPlants[0].baseKwp], [30, 30]);
  // Ohne bekannte Größe auf der Box bleibt es bei der Ablehnung, auch wenn dort nur feste Anlagen stehen.
  assert.equal(pvPlantSetSaveError(config({ pv: {}, set: satz([verknuepft(12)]) }), config({ pv: {}, set: satz([fest]) })), 'pv_plant_set_size_missing');
});

test('Größe fehlt, Anlage mit Neigung und Richtung: pvnode und PVGIS bekommen keine gemerkte Größe (Codex 7148ff42, P2)', () => {
  const geometrie = { tiltDeg: 30, azimuthDeg: 180 };
  const mit = (pv) => normalizeConfigInput(config({ pv, set: satz([verknuepft(24.2, geometrie)], { lastSizeKwp: 30, lastBaseKwp: 30 }) })).effectiveConfig;
  const ohneGroesse = mit({});
  assert.equal(ohneGroesse.userEnergyPricing.pvPlants[0].kwp, 30, 'Lizenz, LUOX und EEBUS behalten sie');
  assert.deepEqual(resolvePlants(ohneGroesse), []);
  assert.deepEqual(resolvePlanesFromConfig(ohneGroesse), []);
  // Mit Größe gilt die Geometrie der verknüpften Anlage mit der aktuellen Größe, feste Anlagen wie bisher.
  const mitGroesse = mit({ totalKwp: 24.2 });
  assert.deepEqual(resolvePlants(mitGroesse), [{ kwp: 24.2, ...geometrie }]);
  assert.equal(resolvePlanesFromConfig(mitGroesse)[0].kwp ?? resolvePlanesFromConfig(mitGroesse)[0].peakpower, 24.2);
  const feste = normalizeConfigInput(config({ pv: {}, pvPlants: [fest] })).effectiveConfig;
  assert.deepEqual(resolvePlants(feste), [{ kwp: 20, ...geometrie }]);
  assert.equal(resolvePlanesFromConfig(feste).length, 1);
});

test('Lizenzschutz: Größe löschen umgeht die Grenze nicht, mitgeschickte kleinere Werte zählen nicht', () => {
  // Bestätigt 12, auf 30 geändert, Frage offen, dann gelöscht und „5“ mitgeschickt.
  let box = normalizeConfigInput(config({ pv: { totalKwp: 12 }, set: satz([verknuepft(12)]) })).rawConfig;
  const speichern = (next) => { keepLastPlantSize(next, box); box = normalizeConfigInput(next).rawConfig; return wirksam(box).pvPlants[0]; };
  let next = clone(box); next.forecast.pv.totalKwp = 30;
  assert.equal(speichern(next).baseKwp, 30);
  for (const gefaelscht of [5, 0, null, undefined]) {
    next = clone(box); delete next.forecast.pv.totalKwp;
    next.userEnergyPricing.pvPlantSet.lastSizeKwp = gefaelscht;
    next.userEnergyPricing.pvPlantSet.lastBaseKwp = gefaelscht;
    const p = speichern(next);
    assert.deepEqual([p.kwp, p.premiumKwp, p.baseKwp], [30, 12, 30], String(gefaelscht));
  }
  // Wer wirklich eine neue Größe einträgt, bekommt sie auch.
  next = clone(box); next.forecast.pv.totalKwp = 18;
  assert.equal(speichern(next).baseKwp, 18, 'eine echte neue Größe gilt weiter');
});

test('Lizenzschutz: auch beim ersten Verknüpfen zählt die bisherige Größe der Box; ein neues Gerät nimmt die Datei', () => {
  const box = config({ pv: { totalKwp: 30 } });
  const next = config({ pv: {}, set: satz([verknuepft(5)], { lastSizeKwp: 5, lastBaseKwp: 5 }) });
  keepLastPlantSize(next, box);
  assert.equal(wirksam(next).pvPlants[0].baseKwp, 30);
  const datei = config({ pv: {}, set: satz([verknuepft(12)], { lastSizeKwp: 30, lastBaseKwp: 30 }) });
  keepLastPlantSize(datei, {});
  assert.equal(wirksam(datei).pvPlants[0].baseKwp, 30);
  const ohneStand = config({ set: satz([fest]) });
  const vorher = clone(ohneStand);
  keepLastPlantSize(ohneStand, undefined);
  assert.deepEqual(ohneStand, vorher);
});

test('speichern, neu starten, exportieren und importieren: Verknüpfung und Zusatzfelder bleiben', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-pvset-'));
  try {
    fs.cpSync(HERSTELLER, path.join(dir, 'hersteller'), { recursive: true });
    const file = path.join(dir, 'config.json');
    const set = satz([verknuepft(24.2, { tiltDeg: 30, azimuthDeg: 180, skyObstructionConfig: 'h', shadingConfig: 's' })], { legacy: [fest] });
    const erwartet = { ...set, lastSizeKwp: 24.2, lastBaseKwp: 24.2 };
    saveConfigFile(file, { manufacturer: 'victron', ...config({ pvPlants: [fest], set }) });
    for (let start = 0; start < 3; start++) {
      const geladen = loadConfigFile(file);
      assert.equal(geladen.valid, true);
      assert.equal(geladen.effectiveConfig.userEnergyPricing.pvPlantsState.active, 'set');
      assert.equal(geladen.effectiveConfig.userEnergyPricing.pvPlants[0].kwp, 24.2);
      assert.equal('kwp' in geladen.rawConfig.userEnergyPricing.pvPlantSet.plants[0], false);
      saveConfigFile(file, JSON.parse(JSON.stringify(geladen.rawConfig))); // Export → Import
    }
    const platte = JSON.parse(fs.readFileSync(file, 'utf8')).userEnergyPricing;
    assert.deepEqual(platte.pvPlantSet, erwartet);
    assert.deepEqual(platte.pvPlants, [fest]);
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('offene Einstellungsseite: andere Änderung kein Konflikt, beidseitig geänderte Anlagen schon', () => {
  const base = normalizeConfigInput(config({ set: satz([verknuepft()]) })).rawConfig;
  const box = clone(base); box.forecast.pv.totalKwp = 30;
  const boxNeu = normalizeConfigInput(box).rawConfig;
  const formular = clone(base); formular.userEnergyPricing.dvCostMonthlyEur = 9;
  const ok = mergeAgainstBaseWithConflicts(formular, base, boxNeu);
  assert.deepEqual(ok.conflicts, []);
  assert.equal(ok.config.userEnergyPricing.pvPlantSet.lastBaseKwp, 30);
  const a = clone(base); a.userEnergyPricing.pvPlantSet.plants[0].commissionedAt = '2024-06-01';
  const b = clone(base); b.userEnergyPricing.pvPlantSet.plants[0].commissionedAt = '2024-07-01';
  assert.deepEqual(mergeAgainstBaseWithConflicts(a, base, b).conflicts.map((c) => c.path), ['userEnergyPricing.pvPlantSet.plants']);
});

test('parsePvPlantSet verändert die Eingabe nicht', () => {
  const eingabe = satz([verknuepft(24.2, { shadingConfig: 's' })], { legacy: [fest], lastSizeKwp: 24.2, lastBaseKwp: 24.2 });
  const vorher = clone(eingabe);
  assert.equal(parsePvPlantSet(eingabe).error, null);
  assert.deepEqual(eingabe, vorher);
});
