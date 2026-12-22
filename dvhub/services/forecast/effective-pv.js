// services/forecast/effective-pv.js — effektive PV-Gesamtgröße (kWp) über BEIDE WR.
//
// Bei zwei Sungrow-WR im Parallelbetrieb trägt auch der zweite WR PV (sungrow.secondInverter.pvKwp). Diese EINE
// Funktion bündelt: die konfigurierte Gesamtgröße (forecast.pv.totalKwp bzw. String-/pvPlants-Summe) plus die
// PV am zweiten WR. Prognose, MiSpeL-kWp und Plausibilitätsprüfung nutzen sie, damit die Hilfe des Feldes
// „PV-Größe zweiter WR" auch im Code greift (Punkt 5).

import { cleanKwp } from '../license/kwp-tier.js';

/** PV am zweiten Sungrow-WR (kWp), wenn ein zweiter WR konfiguriert ist; sonst 0. */
export function secondInverterPvKwp(cfg) {
  if (cfg?.manufacturer !== 'sungrow') return 0;
  const si = cfg?.sungrow?.secondInverter;
  if (!si || !String(si.host || '').trim()) return 0;
  const k = Number(si.pvKwp);
  return Number.isFinite(k) && k > 0 ? k : 0;
}

/**
 * Beschreiben die eingetragenen Strings bereits die GANZE Anlage (beide WR)?
 *
 * M13 (Feld 16.11.): Die Strings sind über BEIDE WR erfasst — totalKwp = String-Summe (von
 * migratePvTotalKwp synchron gehalten). Dann darf sungrow.secondInverter.pvKwp NICHT zusätzlich
 * addiert werden, sonst zählt der zweite WR doppelt (z. B. 24,2 + 11,88 = 36,08 statt 24,2).
 * M34 (Christin 29.11.2026, „überall korrigieren“): Das gilt bei jedem configLevel, denn auch
 * totalKwp wird immer aus den Strings gebildet. Ohne Strings mit kWp beschreibt totalKwp nur
 * den Master-WR → Zweit-WR addieren.
 */
export function stringsCoverWholePlant(cfg) {
  return stringsKwp(cfg?.forecast?.pv) > 0;
}

/**
 * Effektive PV-Gesamtgröße (kWp) für Prognose und Anzeige, auf zwei Stellen gerundet. Reihenfolge:
 *   1. plantSizeKwp(): Strings (beide WR) oder totalKwp plus zweiter WR.
 *   2. Summe der festen PV-Anlagen (userEnergyPricing.pvPlants). Sie beschreiben schon die ganze Anlage,
 *      der zweite WR kommt nicht noch einmal dazu (M34: 24,2 statt 36,08). Eine verknüpfte Anlage zählt
 *      hier nicht: Ihre Größe kommt selbst von hier.
 *   3. Nur der zweite WR, wenn sonst nichts eingetragen ist (wie bisher).
 */
export function effectivePvKwp(cfg) {
  const plants = cfg?.userEnergyPricing?.pvPlants;
  const total = plantSizeKwp(cfg)
    || (Array.isArray(plants) ? plants.reduce((sum, p) => sum + (p?.kwpSource !== 'plant' && Number(p?.kwp) > 0 ? Number(p.kwp) : 0), 0) : 0)
    || secondInverterPvKwp(cfg);
  return total > 0 ? Math.round(total * 100) / 100 : null;
}

/**
 * Größe der ganzen Anlage (kWp) aus „Meine Anlage“ (M34). Fragt nie userEnergyPricing.pvPlants: Eine mit
 * „Meine Anlage“ verknüpfte PV-Anlage bekommt ihre Größe von hier, sonst entstünde ein Kreis.
 *   - Dachflächen mit kWp (egal welcher configLevel) beschreiben beide WR: ihre Summe, auf zwei Stellen
 *     gerundet wie forecast.pv.totalKwp (migratePvTotalKwp).
 *   - Sonst beschreibt totalKwp den Haupt-WR, der zweite Sungrow-WR kommt dazu. Nicht auf zwei Stellen
 *     gerundet: Für die Lizenz zählen volle kWp, aus 24,996 darf nicht 25 werden (kwp-tier.js).
 *   - Ohne beides null, auch wenn ein zweiter WR eingetragen ist: Er allein ist nicht die Anlage.
 */
export function plantSizeKwp(cfg) {
  const pv = cfg?.forecast?.pv || {};
  const strings = stringsKwp(pv);
  if (strings > 0) return Math.round(strings * 100) / 100;
  const total = Number(pv.totalKwp);
  return Number.isFinite(total) && total > 0 ? cleanKwp(total + secondInverterPvKwp(cfg)) : null;
}

// ── Welche Größe gilt wofür? (M34, Entwurf 14.2) ────────────────────────────
// Feste Anlagen haben nur kwp und rechnen überall damit wie bisher. Eine mit „Meine Anlage“ verknüpfte
// Anlage hat drei Werte (services/pv-plants.js): kwp, premiumKwp und baseKwp.

const sumKwp = (plants, kwpOf) => (Array.isArray(plants) ? plants : [])
  .reduce((sum, p) => { const k = Number(kwpOf(p)); return sum + (Number.isFinite(k) && k > 0 ? k : 0); }, 0);

/** Marktprämie, anzulegender Wert, §51: bestätigte Größe, solange die Zubau-Frage offen ist. */
export function premiumKwpOf(plant) {
  return plant?.premiumKwp ?? plant?.kwp;
}

export function premiumPlantsKwp(plants) {
  return sumKwp(plants, premiumKwpOf);
}

/** Lizenz und Prozent-Deckel: ein Datum allein ändert diese Größe nicht. */
export function basePlantsKwp(plants) {
  return sumKwp(plants, (p) => p?.baseKwp ?? p?.kwp);
}

/** LUOX und EEBUS: aktuelle Größe (fehlt sie, die zuletzt eingetragene). */
export function controlPlantsKwp(plants) {
  return sumKwp(plants, (p) => p?.kwp);
}

/**
 * Prognosen, Anzeigen und Abregelung: Eine verknüpfte Anlage ohne eingetragene Größe fehlt hier. Ihre
 * gemerkte Größe gilt nur für Lizenz, Deckel, LUOX und EEBUS.
 */
export function forecastPlants(cfg) {
  return visiblePlants(cfg?.userEnergyPricing?.pvPlants);
}

export function visiblePlants(plants) {
  return Array.isArray(plants) ? plants.filter((p) => p?.sizeMissing !== true) : [];
}

/**
 * Wie plantSizeKwp(), aber ohne Dachflächen nur „Gesamt kWp“ (Haupt-WR). Das ist die Grundlage von Lizenz,
 * Prozent-Deckel und MiSpeL ohne eingetragene PV-Anlagen (M34 E3: Ein Datum allein ändert sie nicht).
 */
export function plantBaseKwp(cfg) {
  const pv = cfg?.forecast?.pv || {};
  const strings = stringsKwp(pv);
  if (strings > 0) return Math.round(strings * 100) / 100;
  const total = Number(pv.totalKwp);
  return Number.isFinite(total) && total > 0 ? cleanKwp(total) : null;
}

function stringsKwp(pv) {
  if (!Array.isArray(pv?.strings)) return 0;
  return pv.strings.reduce((sum, s) => sum + (Number(s?.kwp) > 0 ? Number(s.kwp) : 0), 0);
}
