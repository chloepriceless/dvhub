import path from 'node:path';
import { createHash } from 'node:crypto';
import { gzipSync, gunzipSync } from 'node:zlib';
import {
  resolveUserImportPriceCtKwhForSlot,
  resolveUserImportTariffModeForTimestamp,
  resolveComparisonFixedPriceForDate,
  resolveComparisonBaseFeeForDate,
  resolveBaseTariffValidFrom,
  describeUserImportTariffForSlot
} from './config-model.js';
import { providerModeInUse } from './services/tariff-provider/provider-pricing.js';
import { whenProviderPricesLoaded, providerSlotAt, firstProviderSlotMs, getProviderEstimate } from './services/tariff-provider/price-store.js';
import {
  createTariffSums,
  addSlotToTariffSums,
  tariffFlowsOf,
  finalizeTariffRow,
  finalizeTariffFits,
  finalizeSelfUse,
  buildScatterBins,
  buildScatterPoints
} from './history-tariff.js';
import { resolveBatteryCapacityWhForTimestamp, resolveBatteryCapacityWhForDate } from './battery-stages.js';
import {
  periodsForYear, plantForPeriod, pauschalLimits, sumPauschalSlots, pauschalYearEnd, abgrenzungMonths, FESTLEGUNG
} from './services/mispel/mispel-calc.js';
import { getEegNegativePriceRule, getFeedInCompensationCtKwh, isNegativePriceSlotAffected } from './eeg-rules.js';
import { vollastViertelstunden, extensionFromVollast } from './eeg-extension.js';
// Sweep package 6: shared 2-decimal rounding helper (was a local round2 duplicate).
import { round2 } from './server-utils.js';
import { finiteOrNull } from './util.js';
import { controlPlantsKwp, premiumKwpOf, premiumPlantsKwp, visiblePlants } from './services/forecast/effective-pv.js';
// WS3 (2026-05-30): PVGIS-derived monthly expected production (real array
// geometry) replaces the crude static monthly-distribution estimate.
import { readCachedPvgisMonthly } from './pvgis-expected-production.js';
import { localParts as fastLocalParts } from './tz-fast.js';
import { computeMarketPremium, mergeMarketValueSummaries } from './services/market-premium.js';

const PVGIS_EXPECTED_CACHE_PATH = path.join(
  process.env.DV_DATA_DIR || '.',
  'reference-data',
  'pvgis-expected-production.json',
);

const BERLIN_TIME_ZONE = 'Europe/Berlin';
const SUPPORTED_VIEWS = new Set(['day', 'week', 'month', 'year', 'all']);
const SLOT_BUCKET_SECONDS = 900;
const AGGREGATE_SUM_FIELDS = [
  'importKwh',
  'exportKwh',
  'loadKwh',
  'pvKwh',
  'pvAcKwh',
  'solarDirectUseKwh',
  'solarToBatteryKwh',
  'solarToGridKwh',
  'gridDirectUseKwh',
  'gridToBatteryKwh',
  'batteryDirectUseKwh',
  'batteryToGridKwh',
  'batteryChargeKwh',
  'batteryDischargeKwh',
  // Akku der zweiten GX-Anlage als eigene Groesse (21.10.2026, Chrissi:
  // „kannst die Akkus dort getrennt aufzeigen“). Die Felder ohne „second“
  // bleiben der Hauptakku.
  'secondSolarToBatteryKwh',
  'secondGridToBatteryKwh',
  'secondBatteryDirectUseKwh',
  'secondBatteryToGridKwh',
  'secondBatteryChargeKwh',
  'secondBatteryDischargeKwh',
  // Akku→Akku-Verschiebung bei gegenlaeufigen Akkus (Codex-Gegenpruefung 21.10.2026).
  'batteryToSecondBatteryKwh',
  'secondBatteryToBatteryKwh',
  'selfConsumptionKwh',
  'gridShareKwh',
  'pvShareKwh',
  'batteryShareKwh',
  'secondBatteryShareKwh',
  'importCostEur',
  'gridCostEur',
  'pvCostEur',
  'batteryCostEur',
  'avoidedImportGrossEur',
  'avoidedImportPvGrossEur',
  'avoidedImportBatteryGrossEur',
  'opportunityCostEur',
  'opportunityCostPvEur',
  'opportunityCostBatteryEur',
  'selfConsumptionCostEur',
  'exportRevenueEur',
  // Börsenerlös je Einspeisequelle (Speicher vs. PV-direkt) plus die dabei
  // BEWERTETEN kWh — Slots ohne Preis zählen weder im Betrag noch im Nenner,
  // sonst zöge ein preisloser Slot den ct/kWh-Satz nach unten.
  'exportPvRevenueEur',
  'exportBatteryRevenueEur',
  'exportPvValuedKwh',
  'exportBatteryValuedKwh',
  // Börsenerlös der Einspeisung aus Akku 2 — ein Teil von exportRevenueEur
  // (der kommt aus dem Zähler und enthält ihn schon), kein Zuschlag.
  'exportSecondBatteryRevenueEur',
  'exportSecondBatteryValuedKwh',
  'solarCompensationEur',
  'netEur',
  'premiumEligibleExportKwh',
  'premiumValuedExportKwh',
  'marketPremiumCtTotal',
  // Ø Arbeitspreis und Festpreis-Vergleich (Christin 13.11.2026, Ziel 1.0.11).
  // Nur Slots mit variablem Tarif (dynamisch oder Anbieterpreis) und bekanntem
  // Slotpreis. Summen in ct, ungerundet je Slot — gerundet wird erst am Ende,
  // sonst verschöbe die Cent-Rundung kleiner Viertelstunden-Beträge den Ø.
  'variableImportKwh',
  'variableImportCtTotal',
  'fixedCompareImportKwh',
  'fixedCompareActualCtTotal',
  'fixedCompareFixedCtTotal'
];

function roundCtKwh(value) {
  return round2(value);
}

function effectiveBatteryCostCtKwh(costs = {}) {
  const pvCtKwh = Number(costs?.pvCtKwh);
  const base = Number(costs?.batteryBaseCtKwh);
  if (!Number.isFinite(base) && !Number.isFinite(pvCtKwh)) return null;
  const markup = Number(costs?.batteryLossMarkupPct || 0);
  const combinedBase =
    (Number.isFinite(pvCtKwh) ? pvCtKwh : 0)
    + (Number.isFinite(base) ? base : 0);
  return roundCtKwh(combinedBase * (1 + markup / 100));
}

// Akku 2 (zweite GX-Anlage, 21.10.2026) ist eine eigene Quelle: der Hausverbrauch
// loadKwh enthält, was er ins Haus schiebt (polling.js zieht nur seine Lade-/
// Entladeleistung ab, die Versorgung des Hauses bleibt Verbrauch). Fehlte er
// unter den Quellen, würde seine Lieferung Netz/PV/Akku 1 zugeschlagen — bzw.
// nachts, wenn nur er liefert, gar nicht versorgt (alle Anteile 0). Ohne zweite
// Anlage ist secondBatteryKwh 0 und jede Rechnung bitgenau wie vorher.
function proportionalSourceShares(slot) {
  const loadKwh = Math.max(Number(slot.loadKwh || 0), 0);
  const gridKwh = Math.max(Number(slot.importKwh || 0), 0);
  const pvKwh = Math.max(Number(slot.pvKwh || 0), 0);
  // Was ein Akku in den anderen schiebt (gegenlaeufige Akkus, Codex-Gegenpruefung
  // 21.10.2026), versorgt das Haus nicht: Entladung ohne diese Verschiebung.
  // Ohne zweite Anlage ist die Verschiebung 0 und batteryKwh wie vorher.
  const batteryKwh = Math.max(Number(slot.batteryDischargeKwh ?? slot.batteryKwh ?? 0) - Number(slot.batteryToSecondBatteryKwh || 0), 0);
  const secondBatteryKwh = Math.max(Number(slot.secondBatteryDischargeKwh || 0) - Number(slot.secondBatteryToBatteryKwh || 0), 0);
  const totalSupplyKwh = gridKwh + pvKwh + batteryKwh + secondBatteryKwh;
  const servedLoadKwh = totalSupplyKwh > 0 ? Math.min(loadKwh, totalSupplyKwh) : 0;
  if (servedLoadKwh <= 0 || totalSupplyKwh <= 0) {
    return {
      gridShareKwh: 0,
      pvShareKwh: 0,
      batteryShareKwh: 0,
      secondBatteryShareKwh: 0
    };
  }
  return {
    gridShareKwh: servedLoadKwh * (gridKwh / totalSupplyKwh),
    pvShareKwh: servedLoadKwh * (pvKwh / totalSupplyKwh),
    batteryShareKwh: servedLoadKwh * (batteryKwh / totalSupplyKwh),
    secondBatteryShareKwh: servedLoadKwh * (secondBatteryKwh / totalSupplyKwh)
  };
}

function costForShareEur(kwh, ctKwh) {
  const shareKwh = Number(kwh || 0);
  if (shareKwh <= 0) return 0;
  const priceCtKwh = Number(ctKwh);
  if (!Number.isFinite(priceCtKwh)) return null;
  return round2((shareKwh * priceCtKwh) / 100);
}

function roundOrZero(value) {
  return round2(Number(value || 0));
}

/**
 * Lizenz-kWp-Cap für die ANGEZEIGTEN PV-KPI-Summen (T-LICENSE-KWP-GATING,
 * Christin 2026-07-02, Increment 3). Kappt NUR die erzeugungs-/einspeise-
 * bezogenen KPI-Headline-Summen auf ein physikalisch enges Energie-Ceiling:
 * pro Slot gilt `pvKwh ≤ capKwp × slotStunden` (= capKwp × 1000 W über die
 * Slot-Dauer). Die PV-abgeleiteten Flüsse (Direktverbrauch/→Akku/→Netz, pvAc)
 * werden proportional zum PV-Cap-Verhältnis mitskaliert, damit die Zerlegung
 * (direct+batt+grid ≈ pv) konsistent bleibt.
 *
 * BEWUSST UNBERÜHRT (Christin-Entscheid #6 „Rohdaten/Betreiberdaten echt"):
 * die Ökonomie (Euro-Felder), exportKwh/importKwh, alle Akku-/Netz-/Share-
 * Felder sowie die zurückgegebenen Roh-Slots/Charts. Der Cap ist ein reiner
 * Anzeige-Deckel auf die Erzeugungs-Summen; für eine ehrliche Anlage
 * (real ≤ deklariert) ist er wirkungslos. capKwp==null (Community/Legacy)
 * → No-op.
 *
 * @param {Array} slots  gemappte Slots (mit originalem slot.pvKwh aus dem Store)
 * @param {object} kpis  finale KPI-Summen (wird mutiert + zurückgegeben)
 * @param {number|null} capKwp  Lizenz-kWp-Cap, oder null = kein Cap
 * @param {number} slotHours  Slot-Dauer in Stunden (SLOT_BUCKET_SECONDS/3600)
 * @returns {object} dieselben (ggf. gekappten) kpis
 */
function capPvKpisForDisplay(slots, kpis, capKwp, slotHours) {
  if (!(Number.isFinite(capKwp) && capKwp > 0) || !Array.isArray(slots) || !kpis) return kpis;
  const capKwhSlot = capKwp * slotHours; // kWh-Ceiling je Slot
  let pv = 0;
  let pvAc = 0;
  let sDirect = 0;
  let sBatt = 0;
  let sBatt2 = 0;
  let sGrid = 0;
  for (const slot of slots) {
    const p = Number(slot?.pvKwh || 0);
    const ratio = p > capKwhSlot && p > 0 ? capKwhSlot / p : 1;
    pv += Math.min(p, capKwhSlot);
    pvAc += Number(slot?.pvAcKwh || 0) * ratio;
    sDirect += Number(slot?.solarDirectUseKwh || 0) * ratio;
    sBatt += Number(slot?.solarToBatteryKwh || 0) * ratio;
    sBatt2 += Number(slot?.secondSolarToBatteryKwh || 0) * ratio;
    sGrid += Number(slot?.solarToGridKwh || 0) * ratio;
  }
  kpis.pvKwh = round2(pv);
  kpis.pvAcKwh = round2(pvAc);
  kpis.solarDirectUseKwh = round2(sDirect);
  kpis.solarToBatteryKwh = round2(sBatt);
  // PV → Akku 2 gehört zur PV-Zerlegung (direkt + Akku 1 + Akku 2 + Netz ≈ PV).
  kpis.secondSolarToBatteryKwh = round2(sBatt2);
  kpis.solarToGridKwh = round2(sGrid);
  kpis.pvCapKwp = capKwp; // UI-Hinweis „auf Lizenz gekappt"
  return kpis;
}

function bucketTimestamp(value, bucketSeconds = SLOT_BUCKET_SECONDS) {
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return String(value || '');
  const bucketMs = bucketSeconds * 1000;
  return new Date(Math.floor(ms / bucketMs) * bucketMs).toISOString();
}

function isDateOnly(value) {
  return typeof value === 'string' && /^\d{4}-\d{2}-\d{2}$/.test(value);
}

function parseDateOnly(value) {
  if (!isDateOnly(value)) return null;
  const [year, month, day] = value.split('-').map(Number);
  return { year, month, day };
}

function dateOnlyToUtcMs(value) {
  const parts = parseDateOnly(value);
  if (!parts) return Number.NaN;
  return Date.UTC(parts.year, parts.month - 1, parts.day);
}

function addDays(value, days) {
  const utcMs = dateOnlyToUtcMs(value);
  if (!Number.isFinite(utcMs)) return null;
  return new Date(utcMs + days * 86400000).toISOString().slice(0, 10);
}

function startOfMonth(value) {
  const parts = parseDateOnly(value);
  return parts ? `${String(parts.year).padStart(4, '0')}-${String(parts.month).padStart(2, '0')}-01` : null;
}

function startOfYear(value) {
  const parts = parseDateOnly(value);
  return parts ? `${String(parts.year).padStart(4, '0')}-01-01` : null;
}

function startOfWeek(value) {
  const utcMs = dateOnlyToUtcMs(value);
  if (!Number.isFinite(utcMs)) return null;
  const day = new Date(utcMs).getUTCDay() || 7;
  return addDays(value, 1 - day);
}

// Lokale Zeitbestandteile über tz-fast.js: der Abstand zu UTC wird je
// UTC-Stunde einmal bestimmt, alles Weitere ist Arithmetik. Vorher kostete
// formatToParts je Slot (getSummary läuft die Slotliste mehrfach ab) auf dem
// eHive über 10 s pro Monatsansicht und blockierte die Event-Loop.
function getLocalParts(date, timeZone = BERLIN_TIME_ZONE) {
  // tz-fast statt formatToParts je Slot (Monatsansicht: >10 s auf dem eHive).
  return fastLocalParts(date, timeZone);
}

function localDateString(value, timeZone = BERLIN_TIME_ZONE) {
  const parts = getLocalParts(new Date(value), timeZone);
  return `${String(parts.year).padStart(4, '0')}-${String(parts.month).padStart(2, '0')}-${String(parts.day).padStart(2, '0')}`;
}

function localMonthString(value, timeZone = BERLIN_TIME_ZONE) {
  const parts = getLocalParts(new Date(value), timeZone);
  return `${String(parts.year).padStart(4, '0')}-${String(parts.month).padStart(2, '0')}`;
}

function localYearString(value, timeZone = BERLIN_TIME_ZONE) {
  const parts = getLocalParts(new Date(value), timeZone);
  return String(parts.year).padStart(4, '0');
}

function localTimeLabel(value, timeZone = BERLIN_TIME_ZONE) {
  const parts = getLocalParts(new Date(value), timeZone);
  return `${String(parts.hour).padStart(2, '0')}:${String(parts.minute).padStart(2, '0')}`;
}

function localDateTimeToUtcIso(dateString, hour = 0, minute = 0, timeZone = BERLIN_TIME_ZONE) {
  const parts = parseDateOnly(dateString);
  if (!parts) return null;
  let guess = new Date(Date.UTC(parts.year, parts.month - 1, parts.day, hour, minute));
  for (let index = 0; index < 5; index += 1) {
    const local = getLocalParts(guess, timeZone);
    const desired = Date.UTC(parts.year, parts.month - 1, parts.day, hour, minute);
    const current = Date.UTC(local.year, local.month - 1, local.day, local.hour, local.minute);
    const diffMinutes = Math.round((desired - current) / 60000);
    if (diffMinutes === 0) return guess.toISOString();
    guess = new Date(guess.getTime() + diffMinutes * 60000);
  }
  return guess.toISOString();
}

function normalizeViewRange(view, date) {
  if (!SUPPORTED_VIEWS.has(view)) throw new Error('unsupported view');
  if (!isDateOnly(date)) throw new Error('date must use YYYY-MM-DD');

  if (view === 'day') {
    return { startDate: date, endDateExclusive: addDays(date, 1) };
  }
  if (view === 'week') {
    const startDate = startOfWeek(date);
    return { startDate, endDateExclusive: addDays(startDate, 7) };
  }
  if (view === 'month') {
    const startDate = startOfMonth(date);
    const parts = parseDateOnly(startDate);
    const nextMonth = parts.month === 12
      ? `${parts.year + 1}-01-01`
      : `${String(parts.year).padStart(4, '0')}-${String(parts.month + 1).padStart(2, '0')}-01`;
    return { startDate, endDateExclusive: nextMonth };
  }
  if (view === 'all') {
    // "Alle" — the whole history. Buckets are per calendar year (years are to
    // 'all' what months are to 'year'). The window floors at a fixed early
    // bound (no DVhub appliance data predates 2015) and ends at the start of
    // next year, so it always covers the full history regardless of the
    // anchor date. createRowsAccumulator groups by year, so only years that actually
    // carry data produce a row — empty floor years never appear.
    const nowYear = parseDateOnly(currentBerlinDate())?.year
      ?? parseDateOnly(date)?.year;
    return { startDate: '2015-01-01', endDateExclusive: `${nowYear + 1}-01-01` };
  }
  const startDate = startOfYear(date);
  const parts = parseDateOnly(startDate);
  return { startDate, endDateExclusive: `${parts.year + 1}-01-01` };
}

function buildRowAccumulator(key, label) {
  return {
    key,
    label,
    importKwh: 0,
    exportKwh: 0,
    loadKwh: 0,
    pvKwh: 0,
    pvAcKwh: 0,
    solarDirectUseKwh: 0,
    solarToBatteryKwh: 0,
    solarToGridKwh: 0,
    gridDirectUseKwh: 0,
    gridToBatteryKwh: 0,
    batteryDirectUseKwh: 0,
    batteryToGridKwh: 0,
    batteryChargeKwh: 0,
    batteryDischargeKwh: 0,
    secondSolarToBatteryKwh: 0,
    secondGridToBatteryKwh: 0,
    secondBatteryDirectUseKwh: 0,
    secondBatteryToGridKwh: 0,
    secondBatteryChargeKwh: 0,
    secondBatteryDischargeKwh: 0,
    batteryToSecondBatteryKwh: 0,
    secondBatteryToBatteryKwh: 0,
    // Slot-genau akkumulierte Vollzyklen (Akku-Ausbaustufen). cyclesKnown
    // unterscheidet "0 Zyklen gefahren" von "keine Kapazität hinterlegt".
    cyclesAcc: 0,
    cyclesKnown: false,
    selfConsumptionKwh: 0,
    gridShareKwh: 0,
    pvShareKwh: 0,
    batteryShareKwh: 0,
    secondBatteryShareKwh: 0,
    importCostEur: 0,
    gridCostEur: 0,
    pvCostEur: 0,
    batteryCostEur: 0,
    avoidedImportGrossEur: 0,
    avoidedImportPvGrossEur: 0,
    avoidedImportBatteryGrossEur: 0,
    opportunityCostEur: 0,
    opportunityCostPvEur: 0,
    opportunityCostBatteryEur: 0,
    selfConsumptionCostEur: 0,
    exportRevenueEur: 0,
    exportPvRevenueEur: 0,
    exportBatteryRevenueEur: 0,
    exportPvValuedKwh: 0,
    exportBatteryValuedKwh: 0,
    exportSecondBatteryRevenueEur: 0,
    exportSecondBatteryValuedKwh: 0,
    exportPvCtKwh: null,
    exportBatteryCtKwh: null,
    exportSecondBatteryCtKwh: null,
    exportSpotCtKwh: null,
    // Zeitmittel des Börsenpreises (jede bepreiste Viertelstunde zählt gleich,
    // unabhängig von Einspeisung) — Vergleichslinie im DV-Jahreschart.
    spotPriceCtSum: 0,
    spotPriceSlotCount: 0,
    spotPriceAvgCtKwh: null,
    solarCompensationEur: 0,
    premiumEligibleExportKwh: 0,
    premiumValuedExportKwh: 0,
    marketPremiumCtTotal: 0,
    marketPremiumEur: null,
    marketPremiumCtKwh: null,
    grossReturnEur: null,
    solarMarketValueCtKwh: null,
    marketPriceWeightedCtKwh: null,
    userImportPriceWeightedCtKwh: null,
    marketPriceWeightKwh: 0,
    userImportPriceWeightKwh: 0,
    marketPriceWeightedCtTotal: 0,
    userImportPriceWeightedCtTotal: 0,
    ...buildTariffCompareAccumulator(),
    // Dynamischer Tarif je Zeile (history-tariff.js, 23.11.2026).
    tariffSums: createTariffSums(),
    netEur: 0,
    slotCount: 0,
    incompleteSlots: 0,
    estimatedSlots: 0,
    sourceKind: null,
    sourceKinds: []
  };
}

// Felder für Ø Arbeitspreis und Festpreis-Vergleich (Zeilen und Summe).
function buildTariffCompareAccumulator() {
  return {
    // Slots mit variablem Tarif (mit oder ohne Preis) — 0 heißt: Festtarif.
    variableTariffSlotCount: 0,
    variableImportKwh: 0,
    variableImportCtTotal: 0,
    variableImportCtKwh: null,
    // Zeitlicher Ø des variablen Arbeitspreises (jede bepreiste Viertelstunde
    // zählt gleich, unabhängig vom Bezug).
    variablePriceCtSum: 0,
    variablePriceSlotCount: 0,
    variablePriceAvgCtKwh: null,
    fixedCompareSlotCount: 0,
    fixedCompareImportKwh: 0,
    fixedCompareActualCtTotal: 0,
    fixedCompareFixedCtTotal: 0,
    fixedCompareActualEur: null,
    fixedCompareFixedEur: null,
    fixedCompareSavingsEur: null,
    fixedCompareCtKwh: null
  };
}

function addTariffCompareFields(target, slot) {
  if (slot.variableTariff) target.variableTariffSlotCount += 1;
  if (Number.isFinite(slot.variablePriceCtKwh)) {
    target.variablePriceCtSum += slot.variablePriceCtKwh;
    target.variablePriceSlotCount += 1;
  }
  if (slot.fixedCompareKey) target.fixedCompareSlotCount += 1;
}

function finalizeTariffCompare(target) {
  // Bezugskosten zum Ø Arbeitspreis: derselbe ungerundete Zähler (nur
  // bepreiste Viertelstunden), erst hier auf Cent gerundet — gridCostEur ist je
  // Viertelstunde gerundet und weicht bei kleinen Bezügen ab (Codex ec0c105c).
  if ('userImportPriceWeightedCtTotal' in target) {
    target.importPricedCostEur = round2(Number(target.userImportPriceWeightedCtTotal || 0) / 100);
  }
  const variableKwh = Number(target.variableImportKwh || 0);
  target.variableImportCtKwh = variableKwh > 0
    ? round2(Number(target.variableImportCtTotal || 0) / variableKwh)
    : null;
  const priceSlots = Number(target.variablePriceSlotCount || 0);
  target.variablePriceAvgCtKwh = priceSlots > 0
    ? round2(Number(target.variablePriceCtSum || 0) / priceSlots)
    : null;
  target.variablePriceCtSum = round2(Number(target.variablePriceCtSum || 0));
  // Ohne verglichene Viertelstunde (Festtarif, kein Vergleichspreis, kein
  // Slotpreis) gibt es keinen Betrag — null, nicht 0 €.
  const compared = Number(target.fixedCompareSlotCount || 0) > 0;
  const actualCt = Number(target.fixedCompareActualCtTotal || 0);
  const fixedCt = Number(target.fixedCompareFixedCtTotal || 0);
  const compareKwh = Number(target.fixedCompareImportKwh || 0);
  target.fixedCompareActualEur = compared ? round2(actualCt / 100) : null;
  target.fixedCompareFixedEur = compared ? round2(fixedCt / 100) : null;
  // Aus den gerundeten Beträgen, damit „hätte gekostet − bezahlt = gespart“
  // in der Anzeige auf den Cent aufgeht.
  target.fixedCompareSavingsEur = compared ? round2(target.fixedCompareFixedEur - target.fixedCompareActualEur) : null;
  target.fixedCompareCtKwh = compared && compareKwh > 0 ? round2(fixedCt / compareKwh) : null;
}

function finalizeAggregateSums(target, fields = AGGREGATE_SUM_FIELDS, options = {}) {
  // Zuerst, solange die ct-Summen noch ungerundet sind: sonst würde zweimal
  // gerundet (4,4985 ct → 4,50 ct → 0,05 € statt 0,04 €; Codex 7dc5e9e9).
  if ('fixedCompareSlotCount' in target) finalizeTariffCompare(target);
  if ('tariffSums' in target) {
    target.tariff = finalizeTariffRow(target.tariffSums, options);
    delete target.tariffSums;
  }
  // Mengengewichtete Mittel aus den UNGERUNDETEN Summen (Codex ddbea4c0): aus
  // gerundeten ergab 0,054 kWh × 30 ct einen Ø von 32,40 ct, unter 0,005 kWh
  // gar keinen.
  if ('marketPriceWeightedCtKwh' in target) {
    target.marketPriceWeightedCtKwh = Number(target.marketPriceWeightKwh || 0) > 0
      ? round2(Number(target.marketPriceWeightedCtTotal || 0) / Number(target.marketPriceWeightKwh))
      : null;
  }
  if ('userImportPriceWeightedCtKwh' in target) {
    target.userImportPriceWeightedCtKwh = Number(target.userImportPriceWeightKwh || 0) > 0
      ? round2(Number(target.userImportPriceWeightedCtTotal || 0) / Number(target.userImportPriceWeightKwh))
      : null;
  }
  for (const field of fields) {
    if (field in target) target[field] = round2(Number(target[field] || 0));
  }
  if ('marketPriceWeightKwh' in target) target.marketPriceWeightKwh = round2(Number(target.marketPriceWeightKwh || 0));
  if ('userImportPriceWeightKwh' in target) target.userImportPriceWeightKwh = round2(Number(target.userImportPriceWeightKwh || 0));
  if ('marketPriceWeightedCtTotal' in target) target.marketPriceWeightedCtTotal = round2(Number(target.marketPriceWeightedCtTotal || 0));
  if ('userImportPriceWeightedCtTotal' in target) target.userImportPriceWeightedCtTotal = round2(Number(target.userImportPriceWeightedCtTotal || 0));
  if ('netEur' in target) {
    target.netEur = round2(Number(target.exportRevenueEur || 0) - Number(target.selfConsumptionCostEur || 0));
  }
  // Akku-Ausbaustufen: aus der slot-genauen Summe wird der Zeilenwert. Die
  // Hilfsfelder fallen hier weg, damit sie nicht in der API-Antwort landen.
  if ('cyclesAcc' in target) {
    target.cycles = target.cyclesKnown ? Math.round(Number(target.cyclesAcc || 0) * 100) / 100 : null;
    delete target.cyclesAcc;
    delete target.cyclesKnown;
  }
  if ('marketPremiumEur' in target || 'marketPremiumCtTotal' in target || 'premiumValuedExportKwh' in target) {
    const premiumValuedExportKwh = Number(target.premiumValuedExportKwh || 0);
    const marketPremiumCtTotal = Number(target.marketPremiumCtTotal || 0);
    target.marketPremiumEur = premiumValuedExportKwh > 0 ? round2(marketPremiumCtTotal / 100) : null;
    target.marketPremiumCtKwh = premiumValuedExportKwh > 0 ? round2(marketPremiumCtTotal / premiumValuedExportKwh) : null;
  }
  if ('grossReturnEur' in target) {
    target.grossReturnEur = round2(Number(target.netEur || 0) + Number(target.avoidedImportGrossEur || 0));
  }
  // Erlössatz je Einspeisequelle: Betrag ÷ bewertete kWh. null heißt „nichts
  // bewertet eingespeist" (keine Einspeisung oder kein Preis) — nicht 0 ct.
  if ('exportPvRevenueEur' in target) {
    target.exportPvCtKwh = Number(target.exportPvValuedKwh || 0) > 0
      ? round2((Number(target.exportPvRevenueEur || 0) / Number(target.exportPvValuedKwh)) * 100)
      : null;
  }
  if ('exportBatteryRevenueEur' in target) {
    target.exportBatteryCtKwh = Number(target.exportBatteryValuedKwh || 0) > 0
      ? round2((Number(target.exportBatteryRevenueEur || 0) / Number(target.exportBatteryValuedKwh)) * 100)
      : null;
  }
  if ('exportSecondBatteryRevenueEur' in target) {
    target.exportSecondBatteryCtKwh = Number(target.exportSecondBatteryValuedKwh || 0) > 0
      ? round2((Number(target.exportSecondBatteryRevenueEur || 0) / Number(target.exportSecondBatteryValuedKwh)) * 100)
      : null;
  }
  // Kombinierter Satz PV direkt + Speicher: gemeinsamer Börsenerlös ÷ gemeinsam
  // bewertete kWh (kein Mittel der beiden Sätze — die Mengen sind ungleich).
  // Akku 2 (21.10.2026) gehört zur Einspeisung und damit in beide Summen.
  if ('exportSpotCtKwh' in target) {
    const valuedKwh = Number(target.exportPvValuedKwh || 0) + Number(target.exportBatteryValuedKwh || 0)
      + Number(target.exportSecondBatteryValuedKwh || 0);
    target.exportSpotCtKwh = valuedKwh > 0
      ? round2(((Number(target.exportPvRevenueEur || 0) + Number(target.exportBatteryRevenueEur || 0)
        + Number(target.exportSecondBatteryRevenueEur || 0)) / valuedKwh) * 100)
      : null;
  }
  if ('spotPriceCtSum' in target) {
    target.spotPriceAvgCtKwh = Number(target.spotPriceSlotCount || 0) > 0
      ? round2(Number(target.spotPriceCtSum || 0) / Number(target.spotPriceSlotCount))
      : null;
    delete target.spotPriceCtSum;
    delete target.spotPriceSlotCount;
  }
  return target;
}

// `resolveCapacityKwhForTs` löst die zum Slot-Zeitpunkt gültige Nennkapazität
// auf (Akku-Ausbaustufen, Christin 2026-08-07). Die Zyklen werden deshalb PRO
// SLOT gebildet und erst dann summiert: eine Jahres- oder Monatszeile kann
// einen Ausbau enthalten, und dann gibt es für die Zeile keine eine Kapazität,
// durch die man ihre Summe teilen dürfte. null ⇒ keine Kapazität bekannt ⇒
// cycles bleibt null (wie bisher), statt still mit einem Ratewert zu rechnen.
// Zeilen-Summen schrittweise (Jahr/Alle werden Monat für Monat gefüttert,
// damit nie die ganze Historie gleichzeitig im Speicher liegt). Reihenfolge
// der Additionen wie bei einem Durchlauf über alle Slots → identische Summen.
function createRowsAccumulator(view, resolveCapacityKwhForTs = null) {
  const groups = new Map();
  function add(slot) {
    let key = slot.ts;
    let label = localTimeLabel(slot.ts);
    if (view === 'week' || view === 'month') {
      key = localDateString(slot.ts);
      label = key;
    }
    if (view === 'year') {
      key = localMonthString(slot.ts);
      label = key;
    }
    if (view === 'all') {
      key = localYearString(slot.ts);
      label = key;
    }
    let row = groups.get(key);
    if (!row) {
      row = buildRowAccumulator(key, label);
      // Tagesansicht: Zeilen sind Viertelstunden — keine Tagesgebühr je Zeile (Codex 39d05c79).
      if (view === 'day') row.tariffSums = createTariffSums({ withFee: false });
    }
    for (const field of AGGREGATE_SUM_FIELDS) {
      if (field === 'solarCompensationEur' || field === 'netEur') continue;
      row[field] += Number(slot[field] || 0);
    }
    const marketWeight = Number(slot.pvShareKwh || 0) + Number(slot.batteryShareKwh || 0)
      + Number(slot.secondBatteryShareKwh || 0) + Number(slot.exportKwh || 0);
    if (Number.isFinite(Number(slot.marketPriceCtKwh)) && marketWeight > 0) {
      row.marketPriceWeightKwh += marketWeight;
      row.marketPriceWeightedCtTotal += marketWeight * Number(slot.marketPriceCtKwh);
    }
    if (slot.marketPriceCtKwh != null && Number.isFinite(Number(slot.marketPriceCtKwh))) {
      row.spotPriceCtSum += Number(slot.marketPriceCtKwh);
      row.spotPriceSlotCount += 1;
    }
    const importWeight = Number(slot.importKwh || 0);
    // Nur echt bepreiste Viertelstunden (Codex ec0c105c): Number(null) ist 0 und
    // zählte fehlende Preise mit 0 ct; dynamisch ohne Börsenpreis wären es nur
    // die Zuschläge.
    if (slot.importPriceKnown && importWeight > 0) {
      row.userImportPriceWeightKwh += importWeight;
      row.userImportPriceWeightedCtTotal += importWeight * Number(slot.userImportPriceCtKwh);
    }
    addTariffCompareFields(row, slot);
    addSlotToTariffSums(row.tariffSums, slot);
    if (typeof resolveCapacityKwhForTs === 'function') {
      const capKwh = resolveCapacityKwhForTs(slot.ts);
      if (Number.isFinite(capKwh) && capKwh > 0) {
        row.cyclesAcc += Math.max(0, Number(slot.batteryDischargeKwh) || 0) / capKwh;
        row.cyclesKnown = true;
      }
    }
    row.slotCount += 1;
    if (slot.incomplete) row.incompleteSlots += 1;
    if (slot.estimated) row.estimatedSlots += 1;
    const sourceKinds = new Set(Array.isArray(row.sourceKinds) ? row.sourceKinds : []);
    if (slot.sourceKind === 'local_live') sourceKinds.add('local_live');
    if (slot.sourceKind === 'vrm_import') sourceKinds.add('vrm_import');
    for (const kind of (Array.isArray(slot.sourceKinds) ? slot.sourceKinds : [])) {
      if (kind) sourceKinds.add(kind);
    }
    row.sourceKinds = [...sourceKinds].sort();
    row.sourceKind = row.sourceKinds.length === 1
      ? row.sourceKinds[0]
      : (row.sourceKinds.length > 1 ? 'mixed' : null);
    groups.set(key, row);
  }
  return {
    add,
    finish: (options = {}) => [...groups.values()].map((row) => finalizeAggregateSums(row, AGGREGATE_SUM_FIELDS, options)),
    // Für die vorberechnete Historie: Zeilen-Zwischenstände sichern und laden.
    exportState: () => [...groups.entries()],
    importState: (entries) => {
      groups.clear();
      for (const [key, row] of entries) groups.set(key, row);
    },
  };
}

// ── Vorberechnete Historie (Jahr/Alle) ────────────────────────────────────
// Der Rechenstand nach jedem ABGESCHLOSSENEN Monat wird gesondert abgelegt
// (history_summary_cache); ein Aufruf lädt den letzten gültigen Stand und
// rechnet nur die Monate danach — in der Regel den laufenden. Weil vom
// gesicherten Stand aus in derselben Reihenfolge weitergerechnet wird, sind
// die Ergebnisse bitgleich zur Rechnung ohne Ablage.
//
// Jeder Stand trägt einen Prüfwert über alles, was in ihn einfließt: Rohdaten
// und Preise bis einschließlich dieses Monats, Tarife/Kosten/Anlagen, die
// Monatsmarktwerte der enthaltenen Monate, Akku-Kapazitäten und diese
// Versionsnummer. Ändert sich etwas davon (z. B. der Monatsmarktwert wird
// veröffentlicht, ein VRM-Import ergänzt Daten), gilt der Stand ab diesem
// Monat nicht mehr und es wird ab dort neu aus den Rohdaten gerechnet.
// Die Rohdaten selbst werden nie verändert.
//
// SUMMARY_CACHE_VERSION bei JEDER Änderung an der Slot-Bewertung oder den
// Summen erhöhen — dann wird alles einmal neu aus den Rohdaten gerechnet.
// 2 (21.10.2026): Akku der zweiten GX-Anlage als eigene Felder und Quelle.
// 3 (25.10.2026): Stundenpreise (vor 10/2025) gelten fuer alle vier Viertelstunden.
// 4 (25.10.2026): VRM-Abschnitte im Zwischenstand (Akku-2-Ladestand-Uebertrag).
// 5 (05.11.2026): eigene Messwerte zuerst, VRM fuellt auf (energy-source-rule.js).
// 6 (13.11.2026): Ø Arbeitspreis und Festpreis-Vergleich je Slot (1.0.11).
// 7 (13.11.2026): Ø nur aus echt bepreisten Viertelstunden (Codex 7dc5e9e9).
// 8 (23.11.2026): dynamischer Tarif (Formel, Klassen, Grundgebühr, Eigenverbrauch,
//                 Monatszeilen in „Alle“) und Standard-Tarif „gilt ab“.
// 9 (23.11.2026): Tarif-Summen aus ungerundeten Flüssen (Codex 1e1ff5c4) — ein
//                 Zwischenstand mit Version 8 hätte die gerundeten behalten.
// 10 (23.11.2026): §14a-Fenster im Festpreis-Vergleich und „ohne §14a“ (T11).
// 11 (23.11.2026): Abweichung nur, wo DVhub das Netzentgelt einrechnet; MwSt leer = 0 (Codex 3cbbdef3).
// 12 (23.11.2026): δ auch beim Formel-Rückfall des Anbieter-Endpreises (Codex 90e9b9c4).
// 13 (23.11.2026): Eigenverbrauch mit Σ Netzladung·p (Wandlerverlust Laden in €, T12).
// 14 (24.11.2026): Eigenverbrauch mit gemessener Hauslast Σ Last·p (AC-Bewertung, T13 B).
// 15 (24.11.2026): Akku-Herkunft je Fluss, Entlade-Klassen, gemessene PV/Exporte (Codex a7e86f28/013298c7).
// 16 (05.12.2026): Akku-Leistung aus Entladen − Laden zählt nicht mehr als „geschätzt“.
// 17 (05.12.2026): … nur bei gleicher Quelle von Leistung, Laden, Entladen (Codex 1a99e33d/55fc25cd).
export const SUMMARY_CACHE_VERSION = 17;

// Hoechstens so viele VRM-Abschnitte einzeln auswerten (eine Abfrage je lokalem Abschnitt).
const MAX_SECOND_BATTERY_VRM_RUNS = 48;

const sha256 = (text) => createHash('sha256').update(text).digest('hex');

/** true, wenn der Wert JSON verlustfrei übersteht (kein NaN/Infinity). */
function isJsonSafe(value) {
  if (typeof value === 'number') return Number.isFinite(value);
  if (value === null || typeof value !== 'object') return true;
  if (Array.isArray(value)) return value.every(isJsonSafe);
  for (const key of Object.keys(value)) {
    if (!isJsonSafe(value[key])) return false;
  }
  return true;
}

function buildDayCharts(slots) {
  return {
    dayEnergyLines: slots.map((slot) => ({
      ts: slot.ts,
      label: localTimeLabel(slot.ts),
      pvKwh: round2(slot.pvKwh || 0),
      pvAcKwh: round2(slot.pvAcKwh || 0),
      solarDirectUseKwh: round2(slot.solarDirectUseKwh || 0),
      solarToBatteryKwh: round2(slot.solarToBatteryKwh || 0),
      solarToGridKwh: round2(slot.solarToGridKwh || 0),
      gridDirectUseKwh: round2(slot.gridDirectUseKwh || 0),
      gridToBatteryKwh: round2(slot.gridToBatteryKwh || 0),
      batteryDirectUseKwh: round2(slot.batteryDirectUseKwh || 0),
      batteryToGridKwh: round2(slot.batteryToGridKwh || 0),
      importKwh: slot.importKwh,
      selfConsumptionKwh: round2(slot.selfConsumptionKwh || 0),
      batteryKwh: round2(Math.max(Number(slot.batteryDischargeKwh ?? slot.batteryKwh ?? 0), 0)),
      batteryChargeKwh: round2(Math.max(Number(slot.batteryChargeKwh || 0), 0)),
      batteryDischargeKwh: round2(Math.max(Number(slot.batteryDischargeKwh || 0), 0)),
      secondSolarToBatteryKwh: round2(slot.secondSolarToBatteryKwh || 0),
      secondGridToBatteryKwh: round2(slot.secondGridToBatteryKwh || 0),
      secondBatteryDirectUseKwh: round2(slot.secondBatteryDirectUseKwh || 0),
      secondBatteryToGridKwh: round2(slot.secondBatteryToGridKwh || 0),
      secondBatteryChargeKwh: round2(Math.max(Number(slot.secondBatteryChargeKwh || 0), 0)),
      secondBatteryDischargeKwh: round2(Math.max(Number(slot.secondBatteryDischargeKwh || 0), 0)),
      batteryToSecondBatteryKwh: round2(slot.batteryToSecondBatteryKwh || 0),
      secondBatteryToBatteryKwh: round2(slot.secondBatteryToBatteryKwh || 0),
      exportKwh: slot.exportKwh,
      loadKwh: round2(slot.loadKwh || 0),
      estimated: Boolean(slot.estimated),
      incomplete: Boolean(slot.incomplete)
    })),
    dayPriceLines: slots.map((slot) => ({
      ts: slot.ts,
      label: localTimeLabel(slot.ts),
      marketPriceCtKwh: slot.marketPriceCtKwh,
      userImportPriceCtKwh: slot.userImportPriceCtKwh,
      estimated: Boolean(slot.estimated),
      incomplete: Boolean(slot.incomplete)
    })),
    dayFinancialLines: slots.map((slot) => ({
      ts: slot.ts,
      label: localTimeLabel(slot.ts),
      gridCostEur: slot.gridCostEur,
      pvCostEur: slot.pvCostEur,
      batteryCostEur: slot.batteryCostEur,
      avoidedImportGrossEur: slot.avoidedImportGrossEur,
      avoidedImportPvGrossEur: slot.avoidedImportPvGrossEur,
      avoidedImportBatteryGrossEur: slot.avoidedImportBatteryGrossEur,
      opportunityCostEur: slot.opportunityCostEur,
      opportunityCostPvEur: slot.opportunityCostPvEur,
      opportunityCostBatteryEur: slot.opportunityCostBatteryEur,
      selfConsumptionCostEur: slot.selfConsumptionCostEur,
      exportRevenueEur: slot.exportRevenueEur,
      netEur: slot.netEur,
      estimated: Boolean(slot.estimated),
      incomplete: Boolean(slot.incomplete)
    }))
  };
}

function buildPeriodCharts(rows) {
  return {
    periodFinancialBars: rows.map((row) => ({
      label: row.label,
      exportKwh: row.exportKwh,
      exportRevenueEur: row.exportRevenueEur,
      exportPvRevenueEur: row.exportPvRevenueEur,
      exportBatteryRevenueEur: row.exportBatteryRevenueEur,
      exportSecondBatteryRevenueEur: row.exportSecondBatteryRevenueEur,
      exportPvCtKwh: row.exportPvCtKwh,
      exportBatteryCtKwh: row.exportBatteryCtKwh,
      exportSecondBatteryCtKwh: row.exportSecondBatteryCtKwh,
      gridCostEur: row.gridCostEur,
      pvCostEur: row.pvCostEur,
      batteryCostEur: row.batteryCostEur,
      avoidedImportGrossEur: row.avoidedImportGrossEur,
      avoidedImportPvGrossEur: row.avoidedImportPvGrossEur,
      avoidedImportBatteryGrossEur: row.avoidedImportBatteryGrossEur,
      opportunityCostEur: row.opportunityCostEur,
      opportunityCostPvEur: row.opportunityCostPvEur,
      opportunityCostBatteryEur: row.opportunityCostBatteryEur,
      selfConsumptionCostEur: row.selfConsumptionCostEur,
      netEur: row.netEur,
      grossReturnEur: row.grossReturnEur,
      premiumEligibleExportKwh: row.premiumEligibleExportKwh,
      premiumValuedExportKwh: row.premiumValuedExportKwh,
      marketPremiumEur: row.marketPremiumEur,
      marketPremiumCtKwh: row.marketPremiumCtKwh,
      estimatedSlots: row.estimatedSlots,
      incompleteSlots: row.incompleteSlots
    })),
    periodCombinedBars: rows.map((row) => ({
      label: row.label,
      importKwh: row.importKwh,
      exportKwh: row.exportKwh,
      loadKwh: row.loadKwh,
      pvKwh: row.pvKwh,
      pvAcKwh: row.pvAcKwh,
      solarDirectUseKwh: row.solarDirectUseKwh,
      solarToBatteryKwh: row.solarToBatteryKwh,
      solarToGridKwh: row.solarToGridKwh,
      gridDirectUseKwh: row.gridDirectUseKwh,
      gridToBatteryKwh: row.gridToBatteryKwh,
      batteryDirectUseKwh: row.batteryDirectUseKwh,
      batteryToGridKwh: row.batteryToGridKwh,
      batteryChargeKwh: row.batteryChargeKwh,
      batteryDischargeKwh: row.batteryDischargeKwh,
      secondSolarToBatteryKwh: row.secondSolarToBatteryKwh,
      secondGridToBatteryKwh: row.secondGridToBatteryKwh,
      secondBatteryDirectUseKwh: row.secondBatteryDirectUseKwh,
      secondBatteryToGridKwh: row.secondBatteryToGridKwh,
      secondBatteryChargeKwh: row.secondBatteryChargeKwh,
      secondBatteryDischargeKwh: row.secondBatteryDischargeKwh,
      batteryToSecondBatteryKwh: row.batteryToSecondBatteryKwh,
      secondBatteryToBatteryKwh: row.secondBatteryToBatteryKwh,
      cycles: row.cycles,
      selfConsumptionKwh: row.selfConsumptionKwh,
      gridShareKwh: row.gridShareKwh,
      pvShareKwh: row.pvShareKwh,
      batteryShareKwh: row.batteryShareKwh,
      secondBatteryShareKwh: row.secondBatteryShareKwh,
      exportRevenueEur: row.exportRevenueEur,
      gridCostEur: row.gridCostEur,
      pvCostEur: row.pvCostEur,
      batteryCostEur: row.batteryCostEur,
      avoidedImportGrossEur: row.avoidedImportGrossEur,
      avoidedImportPvGrossEur: row.avoidedImportPvGrossEur,
      avoidedImportBatteryGrossEur: row.avoidedImportBatteryGrossEur,
      opportunityCostEur: row.opportunityCostEur,
      opportunityCostPvEur: row.opportunityCostPvEur,
      opportunityCostBatteryEur: row.opportunityCostBatteryEur,
      selfConsumptionCostEur: row.selfConsumptionCostEur,
      netEur: row.netEur,
      grossReturnEur: row.grossReturnEur,
      premiumEligibleExportKwh: row.premiumEligibleExportKwh,
      premiumValuedExportKwh: row.premiumValuedExportKwh,
      marketPremiumEur: row.marketPremiumEur,
      marketPremiumCtKwh: row.marketPremiumCtKwh,
      estimatedSlots: row.estimatedSlots,
      incompleteSlots: row.incompleteSlots
    })),
    periodEnergyBars: rows.map((row) => ({
      label: row.label,
      importKwh: row.importKwh,
      exportKwh: row.exportKwh,
      loadKwh: row.loadKwh,
      pvKwh: row.pvKwh,
      pvAcKwh: row.pvAcKwh,
      batteryChargeKwh: row.batteryChargeKwh,
      batteryDischargeKwh: row.batteryDischargeKwh,
      secondBatteryChargeKwh: row.secondBatteryChargeKwh,
      secondBatteryDischargeKwh: row.secondBatteryDischargeKwh,
      selfConsumptionKwh: row.selfConsumptionKwh,
      gridShareKwh: row.gridShareKwh,
      pvShareKwh: row.pvShareKwh,
      batteryShareKwh: row.batteryShareKwh,
      secondBatteryShareKwh: row.secondBatteryShareKwh,
      estimatedSlots: row.estimatedSlots,
      incompleteSlots: row.incompleteSlots
    }))
  };
}

function currentBerlinDate() {
  return localDateString(new Date());
}

function summarizeSolarMarketValue({ year, rows, solarMarketValues }) {
  const annualCtKwhByYear = solarMarketValues?.annualCtKwhByYear || {};
  const monthlyCtKwhByMonth = solarMarketValues?.monthlyCtKwhByMonth || {};
  const officialAnnual = Number(annualCtKwhByYear?.[year]);
  const availableMonths = rows.filter((row) => Number.isFinite(Number(monthlyCtKwhByMonth[row.label]))).length;

  if (Number.isFinite(officialAnnual)) {
    return {
      year,
      annualCtKwh: round2(officialAnnual),
      source: 'official_annual',
      availableMonths
    };
  }

  // Laufender Jahreswert deutschlandweit von dvhub.online (amtliche Monate ×
  // bundesweite Solarerzeugung, 21.10.2026). Nur wenn der fehlt (dvhub.online
  // nicht erreichbar, öffentliche Preisquelle), gewichtet DVhub selbst mit der
  // eigenen Einspeisung.
  const running = Number(solarMarketValues?.runningAnnualCtKwh);
  if (solarMarketValues?.runningAnnualCtKwh != null && Number.isFinite(running)) {
    return {
      year,
      annualCtKwh: round2(running),
      source: 'running_national',
      availableMonths
    };
  }

  const weighted = rows.reduce((acc, row) => {
    const ctKwh = Number(monthlyCtKwhByMonth[row.label]);
    const exportKwh = Number(row.exportKwh || 0);
    if (!Number.isFinite(ctKwh) || exportKwh <= 0) return acc;
    acc.weightedCt += ctKwh * exportKwh;
    acc.exportKwh += exportKwh;
    return acc;
  }, { weightedCt: 0, exportKwh: 0 });

  if (weighted.exportKwh <= 0) return null;
  return {
    year,
    annualCtKwh: round2(weighted.weightedCt / weighted.exportKwh),
    source: 'derived_monthly_weighted',
    availableMonths
  };
}

function applySolarMarketValues({ rows, view, date, kpis, meta, solarMarketValues }) {
  if (view !== 'year') return { rows, kpis, meta };
  const parts = parseDateOnly(startOfYear(date));
  const year = parts?.year;
  if (!year) return { rows, kpis, meta };
  const monthlyCtKwhByMonth = solarMarketValues?.monthlyCtKwhByMonth || {};

  const nextRows = rows.map((row) => {
    const solarMarketValueCtKwh = Number(monthlyCtKwhByMonth[row.label]);
    const solarCompensationEur = Number.isFinite(solarMarketValueCtKwh) && Number(row.exportKwh || 0) > 0
      ? round2((Number(row.exportKwh || 0) * solarMarketValueCtKwh) / 100)
      : 0;
    return {
      ...row,
      solarMarketValueCtKwh: Number.isFinite(solarMarketValueCtKwh) ? solarMarketValueCtKwh : null,
      solarCompensationEur
    };
  });

  const solarMarketValue = summarizeSolarMarketValue({
    year,
    rows: nextRows,
    solarMarketValues
  });
  const nextKpis = {
    ...kpis,
    solarCompensationEur: solarMarketValue?.source === 'official_annual'
      ? round2((Number(kpis.exportKwh || 0) * Number(solarMarketValue.annualCtKwh || 0)) / 100)
      : round2(nextRows.reduce((sum, row) => sum + Number(row.solarCompensationEur || 0), 0))
  };
  const nextMeta = {
    ...meta,
    solarMarketValue
  };
  return {
    rows: nextRows,
    kpis: nextKpis,
    meta: nextMeta
  };
}

/**
 * Nach kWp gewichteter anzulegender Wert (AW). Fehlt er, nennt status den Grund, der Wert bleibt null
 * und wird nie 0 (M34, C4):
 *   ok | override (AW von Hand) | commissioning_missing (keine PV-Anlage) | size_missing (keine kWp) |
 *   aw_data_missing (noch keine BNetzA-Werte) | aw_month_missing (Monate in missingMonths)
 */
export function summarizeWeightedApplicableValue({ pvPlants, applicableValueSummary, applicableValueOverrideCtKwh = null }) {
  const plants = Array.isArray(pvPlants) ? pvPlants : [];
  const unresolved = (status, resolvedPlantCount = 0, missingMonths = []) => ({
    weightedApplicableValueCtKwh: null,
    configuredPlantCount: plants.length,
    resolvedPlantCount,
    status,
    missingMonths,
    plantRates: []
  });
  const overrideValue = Number(applicableValueOverrideCtKwh);
  if (Number.isFinite(overrideValue) && overrideValue > 0) {
    return {
      weightedApplicableValueCtKwh: round2(overrideValue),
      configuredPlantCount: plants.length,
      resolvedPlantCount: plants.length,
      status: 'override',
      missingMonths: [],
      plantRates: [{ awCtKwh: overrideValue, weight: 1 }]
    };
  }
  const applicableValueCtKwhByMonth = applicableValueSummary?.applicableValueCtKwhByMonth || {};
  const applicableValueLookup = typeof applicableValueSummary?.getApplicableValueCtKwh === 'function'
    ? applicableValueSummary.getApplicableValueCtKwh
    : ({ commissionedAt }) => applicableValueCtKwhByMonth[String(commissionedAt || '').slice(0, 7)];
  if (!plants.length) return unresolved('commissioning_missing');

  let totalKwp = 0;
  let weightedApplicableValueCt = 0;
  let resolvedPlantCount = 0;
  const missingMonths = new Set();
  const plantRates = [];
  let commissioningMissing = false;

  for (const plant of plants) {
    const kwp = Number(premiumKwpOf(plant));
    const commissionedAt = typeof plant?.commissionedAt === 'string' ? plant.commissionedAt : '';
    if (!Number.isFinite(kwp) || kwp <= 0) continue;
    // Ohne Inbetriebnahme gibt es keinen AW: den Grund nennen, nicht „Monat fehlt“ (M34).
    if (!/^\d{4}-\d{2}/.test(commissionedAt)) {
      totalKwp += kwp;
      commissioningMissing = true;
      continue;
    }
    // Fehlt der Monat, kommt null: Number(null) wäre ein AW von 0 ct.
    const applicableValueCtKwh = finiteOrNull(applicableValueLookup({
      commissionedAt,
      kwp
    }));
    totalKwp += kwp;
    if (applicableValueCtKwh === null) {
      missingMonths.add(commissionedAt.slice(0, 7));
      continue;
    }
    weightedApplicableValueCt += kwp * applicableValueCtKwh;
    plantRates.push({ awCtKwh: applicableValueCtKwh, weight: kwp });
    resolvedPlantCount += 1;
  }

  if (totalKwp <= 0) return unresolved('size_missing');
  if (commissioningMissing) return unresolved('commissioning_missing', resolvedPlantCount);
  if (missingMonths.size > 0) {
    const hasData = applicableValueSummary?.updatedAt || Object.keys(applicableValueCtKwhByMonth).length > 0;
    return hasData
      ? unresolved('aw_month_missing', resolvedPlantCount, [...missingMonths].sort())
      : unresolved('aw_data_missing', resolvedPlantCount);
  }

  return {
    weightedApplicableValueCtKwh: round2(weightedApplicableValueCt / totalKwp),
    configuredPlantCount: plants.length,
    resolvedPlantCount,
    status: 'ok',
    missingMonths: [],
    plantRates
  };
}

// Anzeige (Volllaststunden, Ertrag ohne PVGIS): ohne eingetragene Größe nichts erfinden.
function summarizeConfiguredPvCapacity(pvPlants) {
  const configuredPvCapacityKwp = round2(controlPlantsKwp(visiblePlants(pvPlants)));
  return configuredPvCapacityKwp > 0 ? configuredPvCapacityKwp : null;
}

// §51 gilt wie die Marktprämie für die bestätigte Größe. Die verknüpfte Anlage (immer genau eine) wird nicht
// gerundet, sonst erreichten 1,996 kWp die 2-kWp-Schwelle. Feste Anlagen rechnen wie bisher.
function summarizePremiumCapacity(pvPlants) {
  const exact = premiumPlantsKwp(pvPlants);
  const linked = Array.isArray(pvPlants) && pvPlants.some((plant) => plant?.kwpSource === 'plant');
  const kwp = linked ? exact : round2(exact);
  return kwp > 0 ? kwp : null;
}

function resolveMarketValueMode(pricingConfig) {
  return pricingConfig?.marketValueMode === 'monthly' ? 'monthly' : 'annual';
}

function applyPvFullLoadHours({ kpis, pricingConfig }) {
  const configuredPvCapacityKwp = summarizeConfiguredPvCapacity(pricingConfig?.pvPlants);
  const pvFullLoadHours =
    Number.isFinite(configuredPvCapacityKwp)
    && configuredPvCapacityKwp > 0
    && Number(kpis?.pvKwh || 0) > 0
      ? round2(Number(kpis.pvKwh || 0) / configuredPvCapacityKwp)
      : null;
  return {
    ...kpis,
    configuredPvCapacityKwp,
    pvFullLoadHours
  };
}

// Erwartete PV-Erzeugung fuer den View-Zeitraum berechnen.
// Soll-Wert = pvPotentialKwhAnnual × Σ Monats-Anteil im Zeitraum.
// Liefert null wenn weder ein Annual-Potential noch eine kWp-basierte Schaetzung
// moeglich ist (kein pvPlants).
//
// view='all' bekommt KEINE Schaetzung — wir wissen nicht ob das Anlagenleistungs-
// Profil ueber die Jahre konstant war (Erweiterungen, Stilllegungen). Lieber
// "nicht verfuegbar" als irreführend.
function computeExpectedPvKwh({ view, range, pricingConfig }) {
  if (view === 'all') return null;

  // WS3: prefer the PVGIS-derived monthly expected production (real array
  // geometry — tilt/azimuth per plane, incl. the north-string penalty). Falls
  // back to the legacy pvPotentialKwhAnnual × static-distribution model when the
  // PVGIS cache is absent/stale (no geometry, or PVGIS unreachable at refresh).
  // The PVGIS service keeps this cache consistent with the user's configured
  // string geometry (forecast.pv.strings) on boot + every config save, so we
  // just read it. Present ⇒ this user's array was resolved; absent ⇒ no
  // geometry configured / PVGIS unreachable ⇒ legacy estimate.
  let pvgisMonthly = readCachedPvgisMonthly({ cachePath: PVGIS_EXPECTED_CACHE_PATH });
  // PVGIS PVcalc is computed without site horizon shading, so for a site with
  // hills/trees it overshoots the real yield. Use PVGIS for the geometry-
  // accurate monthly SHAPE (relative orientation/north-penalty distribution)
  // but calibrate the MAGNITUDE to the operator's known annual yield
  // (pvPotentialKwhAnnual) when set — best of both. Without that figure, use
  // PVGIS absolute.
  if (pvgisMonthly) {
    const annualSet = Number(pricingConfig?.pvPotentialKwhAnnual);
    const pvgisAnnual = pvgisMonthly.reduce((a, b) => a + (Number(b) || 0), 0);
    if (Number.isFinite(annualSet) && annualSet > 0 && pvgisAnnual > 0) {
      const f = annualSet / pvgisAnnual;
      pvgisMonthly = pvgisMonthly.map((v) => (Number(v) || 0) * f);
    }
  }

  const annualPotential = (() => {
    const raw = Number(pricingConfig?.pvPotentialKwhAnnual);
    if (Number.isFinite(raw) && raw > 0) return raw;
    // Fallback: kWp × 900 (Deutschland-Schnitt fuer ohne-spezifische-Daten)
    const kwp = summarizeConfiguredPvCapacity(pricingConfig?.pvPlants);
    return Number.isFinite(kwp) && kwp > 0 ? kwp * 900 : null;
  })();
  if (annualPotential == null && !pvgisMonthly) return null;

  const distArr = Array.isArray(pricingConfig?.pvMonthlyDistributionPct)
    && pricingConfig.pvMonthlyDistributionPct.length === 12
    ? pricingConfig.pvMonthlyDistributionPct.map((v) => Number(v) || 0)
    : [2.5, 4.5, 7.5, 11.0, 14.0, 14.5, 14.0, 12.0, 9.5, 6.0, 3.0, 1.5];
  const distSum = distArr.reduce((a, b) => a + b, 0) || 100;

  const start = range?.startDate ? parseDateOnly(range.startDate) : null;
  const endExcl = range?.endDateExclusive ? parseDateOnly(range.endDateExclusive) : null;
  if (!start || !endExcl) return null;

  // Tagesaufgeloeste Iteration: pro Tag = Monatsanteil / Tage-in-Monat.
  // So funktioniert auch eine Wochenansicht die ueber zwei Monate laeuft sauber.
  let expectedKwh = 0;
  let cursor = range.startDate;
  while (cursor < range.endDateExclusive) {
    const p = parseDateOnly(cursor);
    if (!p) break;
    const daysInMonth = new Date(Date.UTC(p.year, p.month, 0)).getUTCDate();
    const monthIdx = p.month - 1; // 0..11
    if (pvgisMonthly) {
      // PVGIS kWh for this calendar month, spread evenly across its days.
      expectedKwh += (Number(pvgisMonthly[monthIdx]) || 0) / daysInMonth;
      cursor = addDays(cursor, 1);
      continue;
    }
    const monthShare = (distArr[monthIdx] || 0) / distSum;
    expectedKwh += (annualPotential * monthShare) / daysInMonth;
    cursor = addDays(cursor, 1);
  }
  return round2(expectedKwh);
}

async function applyCurtailmentEstimate({ view, range, kpis, pricingConfig, curtailmentService = null, sections = null, cache = null }) {
  // expectedPvKwh stays the PVGIS whole-range expectation: it drives the card's
  // visibility + the curtailed/expected ratio accent. null (e.g. view='all')
  // hides the card and skips the (potentially expensive) calibrated query.
  const expectedPvKwh = computeExpectedPvKwh({ view, range, pricingConfig });
  if (expectedPvKwh == null) {
    return { ...kpis, expectedPvKwh: null, curtailedPvKwh: null };
  }
  const actualPvKwh = Number(kpis?.pvKwh || 0);
  // PVGIS fallback (weather-blind): the gap below the monthly-average Soll.
  const pvgisCurtailedPvKwh = round2(Math.max(0, expectedPvKwh - actualPvKwh));

  // T-CURTAIL Increment 3: prefer the irradiance-calibrated curtailment — a
  // per-slot, negative-price-gated estimate from measured GHI (no longer
  // conflating cloudy/missing-data days with curtailment). Falls back to PVGIS
  // when the service is absent, errors, or the window has neg-price slots that
  // could not be computed at all (no GHI / no calibration yet).
  if (curtailmentService?.computeForRange && range?.startDate && range?.endDateExclusive) {
    try {
      const from = localDateTimeToUtcIso(range.startDate, 0, 0);
      const to = localDateTimeToUtcIso(range.endDateExclusive, 0, 0);
      // Jahr: abgeschlossene Monate aus der Ablage (sections/cache), wie die übrigen Kennzahlen.
      const r = await curtailmentService.computeForRange(sections && cache ? { from, to, sections, cache } : { from, to });
      // negSlots===0 -> legitimately zero curtailment (not a fallback case);
      // computed/fallback>0 -> we produced a real estimate.
      if (r && r.ok && (r.negSlots === 0 || r.computedSlots > 0 || r.fallbackSlots > 0)) {
        return { ...kpis, expectedPvKwh, curtailedPvKwh: round2(r.curtailedKwh), curtailmentSource: 'calibrated' };
      }
    } catch {
      // fall through to PVGIS
    }
  }
  return { ...kpis, expectedPvKwh, curtailedPvKwh: pvgisCurtailedPvKwh, curtailmentSource: 'pvgis' };
}

// ── Eine Marktprämie für alle Anzeigen (M34, C5) ────────────────────────────
// Förderfähige kWh je Monat: Einspeisung in Viertelstunden ohne negativen Preis (wie bisher).
function eligibleExportKwhByMonth(slots) {
  const byMonth = new Map();
  for (const slot of slots) {
    const price = Number(slot?.marketPriceCtKwh);
    if (slot?.marketPriceCtKwh == null || !Number.isFinite(price) || price < 0) continue;
    const kwh = Number(slot?.exportKwh || 0);
    if (!(kwh > 0)) continue;
    const month = localMonthString(slot.ts);
    byMonth.set(month, (byMonth.get(month) || 0) + kwh);
  }
  return byMonth;
}

function monthsOfRange(range) {
  const out = [];
  const startParts = parseDateOnly(range?.startDate || '');
  const endParts = parseDateOnly(range?.endDateExclusive || '');
  if (!startParts || !endParts) return out;
  let y = startParts.year; let m = startParts.month;
  // Ende exklusiv: ein Bereich bis 01.MM. enthält den Monat MM nicht.
  const endKey = `${endParts.year}-${String(endParts.month).padStart(2, '0')}`;
  const endInclusive = endParts.day > 1;
  for (let guard = 0; guard < 1200; guard += 1) {
    const key = `${y}-${String(m).padStart(2, '0')}`;
    if (key > endKey || (key === endKey && !endInclusive)) break;
    out.push(key);
    m += 1; if (m > 12) { m = 1; y += 1; }
  }
  return out;
}

/**
 * Ergebnis der gemeinsamen Rechnung in kpis, meta und Zeilen schreiben. Ältere Felder behalten ihre
 * Namen und 2 Stellen, damit App, Familienansicht und Portal ohne Änderung dieselben Zahlen zeigen.
 */
export function applyMarketPremiumResult({ view, kpis, meta, rows, slots, range, mode, applicableValue, marketValues }) {
  if (view === 'day') return;
  const byMonth = eligibleExportKwhByMonth(slots);
  const displayMonths = view === 'all' ? [...byMonth.keys()].sort() : monthsOfRange(range);
  const months = [...byMonth.entries()].sort(([a], [b]) => (a < b ? -1 : 1)).map(([month, eligibleKwh]) => ({ month, eligibleKwh }));
  const result = computeMarketPremium({ mode, months, applicableValue, mv: marketValues, displayMonths });
  Object.assign(kpis, {
    marketPremium: result,
    premiumEligibleExportKwh: result.eligibleKwh,
    weightedApplicableValueCtKwh: result.applicableValueCtKwh == null ? null : round2(result.applicableValueCtKwh),
    periodMarketValueCtKwh: result.marketValueCtKwh == null ? null : round2(result.marketValueCtKwh),
    marketPremiumEur: result.premiumEur,
    marketPremiumCtKwh: result.premiumCtKwh,
    marketPremiumCtTotal: result.premiumEur == null ? 0 : round2(result.premiumEur * 100),
    premiumValuedExportKwh: result.premiumEur == null ? 0 : result.eligibleKwh
  });
  if (view === 'year' || view === 'all') {
    kpis.annualMarketValueCtKwh = kpis.periodMarketValueCtKwh;
  }
  meta.marketPremium = {
    ...(meta.marketPremium || {}),
    marketValueMode: result.mode,
    source: result.marketValueKind,
    displaySource: result.marketValueKind,
    provisional: result.provisional,
    runningMonths: result.runningMonths,
    reason: result.reason,
    unchecked: result.unchecked,
    premiumEligibleExportKwh: result.eligibleKwh,
    marketPremiumEur: result.premiumEur,
    marketPremiumCtKwh: result.premiumCtKwh,
    premiumCtKwhExact: result.premiumCtKwhExact,
    weightedApplicableValueCtKwh: kpis.weightedApplicableValueCtKwh,
    annualMarketValueCtKwh: kpis.periodMarketValueCtKwh
  };
  // Zeilen (und damit Diagramme): derselbe Satz je Zeile.
  for (const row of Array.isArray(rows) ? rows : []) {
    const key = String(row?.key ?? row?.label ?? '');
    let rowMonths;
    if (/^\d{4}$/.test(key)) rowMonths = months.filter((m) => m.month.startsWith(`${key}-`));
    else if (/^\d{4}-\d{2}$/.test(key)) rowMonths = [{ month: key, eligibleKwh: byMonth.get(key) || 0 }];
    else if (/^\d{4}-\d{2}-\d{2}$/.test(key)) rowMonths = [{ month: key.slice(0, 7), eligibleKwh: Number(row.premiumEligibleExportKwh || 0) }];
    else continue;
    const rowResult = computeMarketPremium({ mode, months: rowMonths, applicableValue, mv: marketValues, displayMonths: rowMonths.map((m) => m.month) });
    row.marketPremiumEur = rowResult.premiumEur;
    row.marketPremiumCtKwh = rowResult.premiumCtKwh;
    row.marketPremiumCtTotal = rowResult.premiumEur == null ? 0 : round2(rowResult.premiumEur * 100);
    row.premiumValuedExportKwh = rowResult.premiumEur == null ? 0 : rowResult.eligibleKwh;
  }
}

function applyAnnualMarketPremium({ view, slots, kpis, meta, pricingConfig, applicableValueSummary }) {
  if (view !== 'year') {
    return { kpis, meta };
  }

  const weightedApplicableValue = summarizeWeightedApplicableValue({
    pvPlants: pricingConfig?.pvPlants,
    applicableValueSummary,
    applicableValueOverrideCtKwh: pricingConfig?.applicableValueOverrideCtKwh
  });
  const selectedYear = parseDateOnly(startOfYear(meta?.selectedDate || ''))?.year;
  const currentYear = parseDateOnly(startOfYear(getCurrentDateValue(meta?.currentDate || '')))?.year;
  const officialAnnualMarketValueCtKwh = meta?.solarMarketValue?.source === 'official_annual'
    ? round2(Number(meta.solarMarketValue.annualCtKwh || 0))
    : null;
  const derivedRunningAnnualMarketValueCtKwh =
    ['derived_monthly_weighted', 'running_national'].includes(meta?.solarMarketValue?.source)
    && selectedYear != null
    && currentYear != null
    && selectedYear === currentYear
      ? round2(Number(meta.solarMarketValue.annualCtKwh || 0))
      : null;
  const annualMarketValueCtKwh = Number.isFinite(officialAnnualMarketValueCtKwh)
    ? officialAnnualMarketValueCtKwh
    : derivedRunningAnnualMarketValueCtKwh;
  const weightedApplicableValueCtKwh = weightedApplicableValue.weightedApplicableValueCtKwh;
  const monthlyCtKwhByMonth = meta?.solarMarketValueMonthlyCtKwhByMonth || {};
  const marketValueMode = resolveMarketValueMode(pricingConfig);
  const baselinePremiumEligibleExportKwh = round2(slots.reduce((sum, slot) => {
    const marketPriceCtKwh = Number(slot?.marketPriceCtKwh);
    if (!Number.isFinite(marketPriceCtKwh) || marketPriceCtKwh < 0) return sum;
    return sum + Number(slot?.exportKwh || 0);
  }, 0));

  const premiumEligibleExportKwh = baselinePremiumEligibleExportKwh;
  let premiumValuedExportKwh = 0;
  let marketPremiumEur = null;
  let marketPremiumCtKwh = null;
  let source = Number.isFinite(officialAnnualMarketValueCtKwh) ? 'official_annual' : null;

  if (marketValueMode === 'monthly' && Number.isFinite(weightedApplicableValueCtKwh)) {
    const configuredMonthly = slots.reduce((acc, slot) => {
      const marketPriceCtKwh = Number(slot?.marketPriceCtKwh);
      const exportKwh = Number(slot?.exportKwh || 0);
      const monthKey = localMonthString(slot?.ts);
      const monthlyMarketValueCtKwh = Number(monthlyCtKwhByMonth?.[monthKey]);
      if (!Number.isFinite(marketPriceCtKwh) || marketPriceCtKwh < 0 || exportKwh <= 0) return acc;
      if (!Number.isFinite(monthlyMarketValueCtKwh)) return acc;
      acc.premiumValuedExportKwh += exportKwh;
      acc.marketPremiumCt += exportKwh * (weightedApplicableValueCtKwh - monthlyMarketValueCtKwh);
      acc.weightedMarketValueCt += exportKwh * monthlyMarketValueCtKwh;
      return acc;
    }, {
      premiumValuedExportKwh: 0,
      marketPremiumCt: 0,
      weightedMarketValueCt: 0
    });
    premiumValuedExportKwh = round2(configuredMonthly.premiumValuedExportKwh);
    const configuredAnnualMarketValueCtKwh = premiumValuedExportKwh > 0
      ? round2(configuredMonthly.weightedMarketValueCt / premiumValuedExportKwh)
      : null;
    marketPremiumEur = premiumValuedExportKwh > 0 ? round2(configuredMonthly.marketPremiumCt / 100) : null;
    marketPremiumCtKwh = premiumValuedExportKwh > 0
      ? round2(configuredMonthly.marketPremiumCt / premiumValuedExportKwh)
      : null;
    source = premiumValuedExportKwh > 0 ? 'configured_monthly' : null;
    return {
      kpis: {
        ...kpis,
        annualMarketValueCtKwh: configuredAnnualMarketValueCtKwh,
        weightedApplicableValueCtKwh: Number.isFinite(weightedApplicableValueCtKwh) ? weightedApplicableValueCtKwh : null,
        premiumEligibleExportKwh,
        premiumValuedExportKwh,
        marketPremiumEur,
        marketPremiumCtKwh,
        marketPremiumCtTotal: premiumValuedExportKwh > 0 ? round2(configuredMonthly.marketPremiumCt) : 0
      },
      meta: {
        ...meta,
        marketPremium: {
          source,
          annualMarketValueCtKwh: configuredAnnualMarketValueCtKwh,
          weightedApplicableValueCtKwh: Number.isFinite(weightedApplicableValueCtKwh) ? weightedApplicableValueCtKwh : null,
          premiumEligibleExportKwh,
          premiumValuedExportKwh,
          marketPremiumEur,
          marketPremiumCtKwh,
          availableMarketValueMonths: Number(meta?.solarMarketValue?.availableMonths || 0),
          configuredPlantCount: weightedApplicableValue.configuredPlantCount,
          resolvedPlantCount: weightedApplicableValue.resolvedPlantCount
        }
      }
    };
  }

  if (Number.isFinite(officialAnnualMarketValueCtKwh) && Number.isFinite(weightedApplicableValueCtKwh)) {
    premiumValuedExportKwh = premiumEligibleExportKwh;
    marketPremiumEur = premiumEligibleExportKwh > 0
      ? round2((premiumEligibleExportKwh * (weightedApplicableValueCtKwh - officialAnnualMarketValueCtKwh)) / 100)
      : null;
    marketPremiumCtKwh = premiumEligibleExportKwh > 0
      ? round2(weightedApplicableValueCtKwh - officialAnnualMarketValueCtKwh)
      : null;
  } else if (Number.isFinite(derivedRunningAnnualMarketValueCtKwh) && Number.isFinite(weightedApplicableValueCtKwh)) {
    premiumValuedExportKwh = premiumEligibleExportKwh;
    marketPremiumCtKwh = premiumEligibleExportKwh > 0
      ? round2(weightedApplicableValueCtKwh - derivedRunningAnnualMarketValueCtKwh)
      : null;
    marketPremiumEur =
      premiumEligibleExportKwh > 0 && Number.isFinite(marketPremiumCtKwh)
        ? round2((premiumEligibleExportKwh * marketPremiumCtKwh) / 100)
        : null;
    source = premiumEligibleExportKwh > 0 ? 'derived_monthly_running' : null;
  }

  return {
    kpis: {
      ...kpis,
      annualMarketValueCtKwh: Number.isFinite(annualMarketValueCtKwh) ? annualMarketValueCtKwh : null,
      weightedApplicableValueCtKwh: Number.isFinite(weightedApplicableValueCtKwh) ? weightedApplicableValueCtKwh : null,
      premiumEligibleExportKwh,
      premiumValuedExportKwh,
      marketPremiumEur,
      marketPremiumCtKwh,
      marketPremiumCtTotal:
        premiumValuedExportKwh > 0 && Number.isFinite(marketPremiumCtKwh)
          ? round2(premiumValuedExportKwh * marketPremiumCtKwh)
          : 0
    },
    meta: {
      ...meta,
      marketPremium: {
        source,
        marketValueMode,
        annualMarketValueCtKwh: Number.isFinite(annualMarketValueCtKwh) ? annualMarketValueCtKwh : null,
        weightedApplicableValueCtKwh: Number.isFinite(weightedApplicableValueCtKwh) ? weightedApplicableValueCtKwh : null,
        premiumEligibleExportKwh,
        premiumValuedExportKwh,
        marketPremiumEur,
        marketPremiumCtKwh,
        availableMarketValueMonths: Number(meta?.solarMarketValue?.availableMonths || 0),
        configuredPlantCount: weightedApplicableValue.configuredPlantCount,
        resolvedPlantCount: weightedApplicableValue.resolvedPlantCount
      }
    }
  };
}

function applyPeriodPremiumDisplay({ view, date, slots, kpis, meta, pricingConfig, weightedApplicableValueCtKwh = null }) {
  if (view === 'day') {
    return { kpis, meta };
  }

  const annualCtKwhByYear = meta?.solarMarketValueAnnualCtKwhByYear || {};
  const monthlyCtKwhByMonth = meta?.solarMarketValueMonthlyCtKwhByMonth || {};
  const marketValueMode = resolveMarketValueMode(pricingConfig);
  // Ride marketValueMode along in meta.marketPremium so every branch below
  // (each spreads `...(meta?.marketPremium || {})`) carries it to the
  // frontend — computeMarketPremium only runs for the year view, so
  // week/month would otherwise lose it.
  meta = { ...meta, marketPremium: { ...(meta?.marketPremium || {}), marketValueMode } };
  const premiumEligibleExportKwh = round2(slots.reduce((sum, slot) => {
    const marketPriceCtKwh = Number(slot?.marketPriceCtKwh);
    if (!Number.isFinite(marketPriceCtKwh) || marketPriceCtKwh < 0) return sum;
    return sum + Number(slot?.exportKwh || 0);
  }, 0));

  if (view === 'year') {
    return {
      kpis: {
        ...kpis,
        weightedApplicableValueCtKwh: Number.isFinite(weightedApplicableValueCtKwh) ? round2(weightedApplicableValueCtKwh) : null,
        periodMarketValueCtKwh: Number.isFinite(Number(kpis?.annualMarketValueCtKwh))
          ? round2(Number(kpis.annualMarketValueCtKwh))
          : null
      },
      meta: {
        ...meta,
        marketPremium: {
          ...(meta?.marketPremium || {}),
          displaySource: meta?.marketPremium?.source || null
        }
      }
    };
  }

  if (!Number.isFinite(weightedApplicableValueCtKwh)) {
    return {
      kpis: {
        ...kpis,
        weightedApplicableValueCtKwh: null,
        premiumEligibleExportKwh,
        periodMarketValueCtKwh: null,
        marketPremiumEur: null,
        marketPremiumCtKwh: null
      },
      meta: {
        ...meta,
        marketPremium: {
          ...(meta?.marketPremium || {}),
          premiumEligibleExportKwh,
          displaySource: null
        }
      }
    };
  }

  const selectedYear = parseDateOnly(startOfYear(date))?.year;
  if (view === 'month') {
    const selectedMonth = startOfMonth(date)?.slice(0, 7);
    const monthlyMarketValueCtKwh = Number(monthlyCtKwhByMonth?.[selectedMonth]);
    if (marketValueMode === 'monthly') {
      const marketPremiumCtKwh = Number.isFinite(monthlyMarketValueCtKwh)
        ? round2(weightedApplicableValueCtKwh - monthlyMarketValueCtKwh)
        : null;
      const marketPremiumEur =
        premiumEligibleExportKwh > 0 && Number.isFinite(marketPremiumCtKwh)
          ? round2((premiumEligibleExportKwh * marketPremiumCtKwh) / 100)
          : null;
      return {
        kpis: {
          ...kpis,
          weightedApplicableValueCtKwh: round2(weightedApplicableValueCtKwh),
          premiumEligibleExportKwh,
          periodMarketValueCtKwh: Number.isFinite(monthlyMarketValueCtKwh) ? round2(monthlyMarketValueCtKwh) : null,
          marketPremiumEur,
          marketPremiumCtKwh
        },
        meta: {
          ...meta,
          marketPremium: {
            ...(meta?.marketPremium || {}),
            premiumEligibleExportKwh,
            displaySource: Number.isFinite(monthlyMarketValueCtKwh) ? 'official_monthly_configured' : null
          }
        }
      };
    }

    const officialAnnualMarketValueCtKwh = Number(annualCtKwhByYear?.[selectedYear]);
    if (Number.isFinite(officialAnnualMarketValueCtKwh)) {
      const marketPremiumCtKwh = round2(weightedApplicableValueCtKwh - officialAnnualMarketValueCtKwh);
      const marketPremiumEur = premiumEligibleExportKwh > 0
        ? round2((premiumEligibleExportKwh * marketPremiumCtKwh) / 100)
        : null;
      return {
        kpis: {
          ...kpis,
          weightedApplicableValueCtKwh: round2(weightedApplicableValueCtKwh),
          premiumEligibleExportKwh,
          periodMarketValueCtKwh: round2(officialAnnualMarketValueCtKwh),
          marketPremiumEur,
          marketPremiumCtKwh
        },
        meta: {
          ...meta,
          marketPremium: {
            ...(meta?.marketPremium || {}),
            premiumEligibleExportKwh,
            displaySource: 'official_annual'
          }
        }
      };
    }

    const marketPremiumCtKwh = Number.isFinite(monthlyMarketValueCtKwh)
      ? round2(weightedApplicableValueCtKwh - monthlyMarketValueCtKwh)
      : null;
    const marketPremiumEur =
      premiumEligibleExportKwh > 0 && Number.isFinite(marketPremiumCtKwh)
        ? round2((premiumEligibleExportKwh * marketPremiumCtKwh) / 100)
        : null;
    return {
      kpis: {
        ...kpis,
        weightedApplicableValueCtKwh: round2(weightedApplicableValueCtKwh),
        premiumEligibleExportKwh,
        periodMarketValueCtKwh: Number.isFinite(monthlyMarketValueCtKwh) ? round2(monthlyMarketValueCtKwh) : null,
        marketPremiumEur,
        marketPremiumCtKwh
      },
      meta: {
        ...meta,
        marketPremium: {
          ...(meta?.marketPremium || {}),
          premiumEligibleExportKwh,
          displaySource: Number.isFinite(monthlyMarketValueCtKwh) ? 'official_monthly' : null
        }
      }
    };
  }

  if (view === 'week') {
    const eligibleSlots = slots.filter((slot) => {
      const marketPriceCtKwh = Number(slot?.marketPriceCtKwh);
      return Number.isFinite(marketPriceCtKwh) && marketPriceCtKwh >= 0 && Number(slot?.exportKwh || 0) > 0;
    });
    const weightedMonthly = eligibleSlots.reduce((acc, slot) => {
      const monthlyMarketValueCtKwh = Number(monthlyCtKwhByMonth?.[localMonthString(slot?.ts)]);
      const exportKwh = Number(slot?.exportKwh || 0);
      if (!Number.isFinite(monthlyMarketValueCtKwh)) {
        acc.missingValue = true;
        return acc;
      }
      acc.exportKwh += exportKwh;
      acc.weightedCt += exportKwh * monthlyMarketValueCtKwh;
      return acc;
    }, {
      exportKwh: 0,
      weightedCt: 0,
      missingValue: false
    });
    const periodMarketValueCtKwh =
      !weightedMonthly.missingValue && weightedMonthly.exportKwh > 0
        ? round2(weightedMonthly.weightedCt / weightedMonthly.exportKwh)
        : null;
    const marketPremiumCtKwh = Number.isFinite(periodMarketValueCtKwh)
      ? round2(weightedApplicableValueCtKwh - periodMarketValueCtKwh)
      : null;
    const marketPremiumEur =
      premiumEligibleExportKwh > 0 && Number.isFinite(marketPremiumCtKwh)
        ? round2((premiumEligibleExportKwh * marketPremiumCtKwh) / 100)
        : null;
    return {
      kpis: {
        ...kpis,
        weightedApplicableValueCtKwh: round2(weightedApplicableValueCtKwh),
        premiumEligibleExportKwh,
        periodMarketValueCtKwh,
        marketPremiumEur,
        marketPremiumCtKwh
      },
      meta: {
        ...meta,
        marketPremium: {
          ...(meta?.marketPremium || {}),
          premiumEligibleExportKwh,
          displaySource: Number.isFinite(periodMarketValueCtKwh) ? 'weighted_monthly' : null
        }
      }
    };
  }

  return { kpis, meta };
}

function getCurrentDateValue(value) {
  if (isDateOnly(value)) return value;
  return currentBerlinDate();
}

function buildSummarySeries(view, slots) {
  if (view === 'year' || view === 'all') {
    return {
      financial: [],
      energy: [],
      prices: []
    };
  }
  return {
    financial: slots.map((slot) => ({
      ts: slot.ts,
      gridCostEur: slot.gridCostEur,
      pvCostEur: slot.pvCostEur,
      batteryCostEur: slot.batteryCostEur,
      avoidedImportGrossEur: slot.avoidedImportGrossEur,
      avoidedImportPvGrossEur: slot.avoidedImportPvGrossEur,
      avoidedImportBatteryGrossEur: slot.avoidedImportBatteryGrossEur,
      opportunityCostEur: slot.opportunityCostEur,
      opportunityCostPvEur: slot.opportunityCostPvEur,
      opportunityCostBatteryEur: slot.opportunityCostBatteryEur,
      selfConsumptionCostEur: slot.selfConsumptionCostEur,
      importCostEur: slot.importCostEur,
      exportRevenueEur: slot.exportRevenueEur,
      netEur: slot.netEur
    })),
    energy: slots.map((slot) => ({
      ts: slot.ts,
      importKwh: slot.importKwh,
      exportKwh: slot.exportKwh,
      loadKwh: slot.loadKwh,
      pvKwh: roundOrZero(slot.pvKwh),
      pvAcKwh: roundOrZero(slot.pvAcKwh),
      solarDirectUseKwh: roundOrZero(slot.solarDirectUseKwh),
      solarToBatteryKwh: roundOrZero(slot.solarToBatteryKwh),
      solarToGridKwh: roundOrZero(slot.solarToGridKwh),
      gridDirectUseKwh: roundOrZero(slot.gridDirectUseKwh),
      gridToBatteryKwh: roundOrZero(slot.gridToBatteryKwh),
      batteryDirectUseKwh: roundOrZero(slot.batteryDirectUseKwh),
      batteryToGridKwh: roundOrZero(slot.batteryToGridKwh),
      batteryChargeKwh: roundOrZero(slot.batteryChargeKwh),
      batteryDischargeKwh: roundOrZero(slot.batteryDischargeKwh),
      secondSolarToBatteryKwh: roundOrZero(slot.secondSolarToBatteryKwh),
      secondGridToBatteryKwh: roundOrZero(slot.secondGridToBatteryKwh),
      secondBatteryDirectUseKwh: roundOrZero(slot.secondBatteryDirectUseKwh),
      secondBatteryToGridKwh: roundOrZero(slot.secondBatteryToGridKwh),
      secondBatteryChargeKwh: roundOrZero(slot.secondBatteryChargeKwh),
      secondBatteryDischargeKwh: roundOrZero(slot.secondBatteryDischargeKwh),
      batteryToSecondBatteryKwh: roundOrZero(slot.batteryToSecondBatteryKwh),
      secondBatteryToBatteryKwh: roundOrZero(slot.secondBatteryToBatteryKwh),
      selfConsumptionKwh: roundOrZero(slot.selfConsumptionKwh),
      gridShareKwh: round2(slot.gridShareKwh || 0),
      pvShareKwh: round2(slot.pvShareKwh || 0),
      batteryShareKwh: round2(slot.batteryShareKwh || 0),
      secondBatteryShareKwh: round2(slot.secondBatteryShareKwh || 0)
    })),
    prices: slots.map((slot) => ({
      ts: slot.ts,
      marketPriceCtKwh: slot.marketPriceCtKwh,
      userImportPriceCtKwh: slot.userImportPriceCtKwh
    }))
  };
}

export function createHistoryRuntime({
  store,
  getPricingConfig = () => ({}),
  getOptimizerConfig = () => ({}),
  getSolarMarketValueSummary = () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} }),
  getApplicableValueSummary = () => ({ applicableValueCtKwhByMonth: {} }),
  getCurrentDate = currentBerlinDate,
  // T-CURTAIL Increment 3: irradiance-calibrated curtailment. Returns the
  // curtailment service (or null). When present, the "Abgeregelte Energie" KPI
  // uses the per-slot, negative-price-gated calibrated estimate instead of the
  // weather-blind PVGIS gap. null (e.g. in tests) => PVGIS fallback, unchanged.
  getCurtailmentService = () => null,
  // T-LICENSE-KWP-GATING Increment 3: Lizenz-kWp-Cap für die PV-KPI-Summen.
  // Liefert den lizenzierten kWp-Deckel (Pro S/M/L, Abo-Sitze) oder null (Community/Legacy/
  // Legacy = kein Cap). Lazy gelesen, damit es zur Request-Zeit verdrahtet ist.
  getCapKwp = () => null,
  // Kapazität des Akkus der zweiten GX-Anlage in kWh (multi-gx), null = keine.
  getSecondBatteryCapacityKwh = () => null,
  // MiSpeL-Übersicht (2026-10-18): PV-Gesamtleistung aus der Prognose als Rückfall.
  getForecastConfig = () => ({}),
  // T12 (23.11.2026): Speicherweg mit Wandlung für [from, toExclusive) aus dem
  // Tagesjob services/inverter-efficiency/storage.js → { capability, totals };
  // capacityKwhForDay(day) = Nennkapazität des Tages für ΔSoC.
  // null (ohne Datenbank, in Tests) ⇒ kein Systemwirkungsgrad auf der Karte.
  getStorageEfficiency = null
}) {
  function batteryNominalCapacityKwh() {
    const cfg = getOptimizerConfig() || {};
    const totalWh = Number(cfg.batteryCapacityWh);
    if (!Number.isFinite(totalWh) || totalWh <= 0) return null;
    return totalWh / 1000;
  }
  // Nennkapazität, die zum Zeitpunkt `ts` galt (Akku-Ausbaustufen,
  // Christin 2026-08-07). Ohne Stufen liefert der Resolver den manuell
  // gepflegten Einzelwert — Verhalten wie vor der Zeitleiste.
  function batteryNominalCapacityKwhAt(ts) {
    const cfg = getOptimizerConfig() || {};
    const wh = resolveBatteryCapacityWhForTimestamp(cfg.batteryStages, ts, cfg.batteryCapacityWh);
    if (!Number.isFinite(wh) || wh <= 0) return null;
    return wh / 1000;
  }
  // 1 Zyklus = kumulierte Entladung in Höhe einer Nennkapazität (0%→100%).
  // 43 kWh rein + 43 kWh raus an einem Tag = 1 Zyklus (die Entladehälfte zählt
  // — das mentale Modell des Betreibers). Mehrtägig: 90% + 10% Entladung =
  // 100% kumuliert = 1,0 Zyklen.
  //
  // Die Rechnung selbst sitzt jetzt slot-genau in createRowsAccumulator(): dieselbe
  // Entladung ergibt bei 43 kWh Nennkapazität doppelt so viele Zyklen wie bei
  // 77 kWh, also braucht jeder Slot seine eigene Kapazität. Eine
  // Zeilen-/Summen-Rechnung mit EINER Kapazität ginge über einen Ausbau hinweg
  // schief — genau der Fehler, den die Ausbaustufen beheben.
  // Rohdaten-Ausweichpfad: beide Quellen in einer Abfrage; der Speicher waehlt je
  // Reihe und Viertelstunde (eigene Messwerte zuerst, VRM fuellt auf —
  // energy-source-rule.js, Christin 05.11.2026). Bis 1.0.9 galt hier fuer
  // vergangene Tage nur der VRM-Import und fuer heute nur die eigenen Werte.
  async function listRawFallbackSlotsForRange({ start, end }) {
    return await store.listAggregatedEnergySlots({
      start,
      end,
      bucketSeconds: SLOT_BUCKET_SECONDS,
      scopes: ['history', 'live']
    });
  }

  async function listEnergySlotsForRange({ start, end }) {
    if (typeof store.listMaterializedEnergySlots === 'function') {
      const materialized = await store.listMaterializedEnergySlots({
        start,
        end,
        sourceKinds: ['vrm_import', 'local_live']
      });
      if (materialized.length > 0 || typeof store.listAggregatedEnergySlots !== 'function') {
        return materialized;
      }
    }
    return await listRawFallbackSlotsForRange({ start, end });
  }

  // Hand the event loop back between the heavy aggregation passes of a
  // Jahr/Alle report.
  //
  // Everything here runs on the SAME event loop as the Modbus control path,
  // and the passes below are ~1-2s each of uninterrupted synchronous work. Run
  // back to back they blocked the loop for ~5.5s (measured), which is longer
  // than schedule.controlKeepaliveMs (5000ms on prod) — so a report could make
  // the hub miss a keepalive re-assert of Victron reg 2700, a TRANSIENT
  // register with a Venus-side watchdog that reverts the setpoint when it is
  // not re-written. A report must never be able to drop the grid setpoint.
  //
  // setImmediate yields after the current macrotask, so pending I/O and timers
  // (the schedule tick among them) get to run. Results are untouched: the same
  // passes run in the same order on the same data, they just no longer form one
  // unbroken block.
  const yieldToEventLoop = () => new Promise((resolve) => setImmediate(resolve));

  async function getSummary({
    view = 'day',
    date,
    solarMarketValues = null,
    includeSlots = false,
    // T3 (Christin 23.11.2026): geschätzte Anbieter-Endpreise zählen mit, ihr
    // Anteil wird gezeigt; 'exclude' rechnet Ø, Vergleich und Formel ohne sie.
    // Wirkt nur auf das Abschließen der Summen, nicht auf die Ablage.
    estimated = 'include',
    includeTariffScatter = false,
    // Marktwerte weiterer Jahre (Woche über Neujahr, „Alle“, E9). Ohne Lader nur das gewählte Jahr.
    loadSolarMarketValues = null
  }) {
    const range = normalizeViewRange(view, date);
    const start = localDateTimeToUtcIso(range.startDate, 0, 0);
    const end = localDateTimeToUtcIso(range.endDateExclusive, 0, 0);
    const excludeEstimated = estimated === 'exclude';
    // Jahr/Alle werden Monat für Monat geladen UND bewertet (processByMonth
    // unten) — der Speicherbedarf folgt dem größten Monat, nicht dem Zeitraum.
    const configuredPricing = getPricingConfig() || {};
    // Bezugspreis vom Stromanbieter: erst rechnen, wenn die gespeicherten Preise
    // nach dem Start geladen sind — sonst landeten Schätzwerte in der Ablage.
    if (providerModeInUse(configuredPricing)) await whenProviderPricesLoaded();
    // Standard-Tarif „gilt ab“ (T1): eingetragen oder für Konfigurationen ohne
    // Datum aus den Daten abgeleitet (erster Anbieterpreis, Ende des letzten
    // Festpreis-Zeitraums). Das abgeleitete Datum steckt in pricingConfig und
    // damit im Prüfwert der Ablage.
    const firstProviderMs = configuredPricing?.mode === 'provider' ? firstProviderSlotMs() : null;
    const tariffValidFrom = resolveBaseTariffValidFrom(configuredPricing, {
      today: getCurrentDate(),
      firstProviderPriceDate: firstProviderMs == null ? null : localDateString(new Date(firstProviderMs))
    });
    const pricingConfig = tariffValidFrom.date && tariffValidFrom.source !== 'configured'
      ? { ...configuredPricing, validFrom: tariffValidFrom.date }
      : configuredPricing;
    const applicableValueSummary = getApplicableValueSummary({
      year: parseDateOnly(startOfYear(date))?.year ?? parseDateOnly(currentBerlinDate())?.year,
      pvPlants: pricingConfig?.pvPlants || []
    });
    const weightedApplicableValue = summarizeWeightedApplicableValue({
      pvPlants: pricingConfig?.pvPlants,
      applicableValueSummary,
      applicableValueOverrideCtKwh: pricingConfig?.applicableValueOverrideCtKwh
    });
    const weightedApplicableValueCtKwh = weightedApplicableValue.weightedApplicableValueCtKwh;
    // Ein AW von Hand ersetzt nur die Teileinspeisung — der Grund für die
    // Volleinspeisung kommt weiter aus PV-Anlagen und BNetzA-Werten.
    const automaticApplicableValue = summarizeWeightedApplicableValue({
      pvPlants: pricingConfig?.pvPlants,
      applicableValueSummary
    });

    // Compute weighted AW for Volleinspeisung (full feed) using feedType='full'
    // For pre-EEG 2023 plants, getApplicableValueCtKwh returns null for feedType='full'
    // -> fall back to partial AW
    const awFullCtKwh = (() => {
      const plants = pricingConfig?.pvPlants;
      if (!Array.isArray(plants) || plants.length === 0) return null;
      const avSummary = applicableValueSummary;
      if (typeof avSummary?.getApplicableValueCtKwh !== 'function') return weightedApplicableValueCtKwh;
      let totalKwp = 0;
      let weightedCt = 0;
      let resolved = 0;
      for (const plant of plants) {
        const kwp = Number(premiumKwpOf(plant));
        if (!Number.isFinite(kwp) || kwp <= 0) continue;
        const ctFull = avSummary.getApplicableValueCtKwh({ commissionedAt: plant.commissionedAt, kwp, feedType: 'full' });
        const ctPartial = avSummary.getApplicableValueCtKwh({ commissionedAt: plant.commissionedAt, kwp, feedType: 'partial' });
        // If full-feed AW is null (pre-EEG 2023 plant), fall back to partial AW
        // Explicit null check: Number(null) === 0 which is finite, so we must check null first
        const ctFullVal = (ctFull != null && Number.isFinite(Number(ctFull))) ? Number(ctFull) : null;
        const ctPartialVal = (ctPartial != null && Number.isFinite(Number(ctPartial))) ? Number(ctPartial) : null;
        const ct = ctFullVal ?? ctPartialVal;
        if (ct == null) return null;
        totalKwp += kwp;
        weightedCt += kwp * ct;
        resolved += 1;
      }
      if (totalKwp <= 0 || resolved === 0) return weightedApplicableValueCtKwh;
      return round2(weightedCt / totalKwp);
    })();

    // EV feed-in compensation (AW minus 0.4 ct/kWh)
    const evFullCtKwh = getFeedInCompensationCtKwh({ applicableValueCtKwh: awFullCtKwh });
    const evPartialCtKwh = getFeedInCompensationCtKwh({ applicableValueCtKwh: weightedApplicableValueCtKwh });

    // Negative price curtailment rule for the configured plants.
    // Use the EARLIEST-commissioned plant deterministically (ISO dates sort
    // chronologically) — NOT pvPlants[0], whose array order is arbitrary and
    // could flip the §51 rule between saves on a multi-plant site. The oldest
    // plant defines the site's longest-standing funding regime.
    const earliestCommissionedAt = (() => {
      const plants = Array.isArray(pricingConfig?.pvPlants) ? pricingConfig.pvPlants : [];
      const dates = plants
        .map((p) => (typeof p?.commissionedAt === 'string' ? p.commissionedAt : ''))
        .filter(Boolean)
        .sort();
      return dates[0] || pricingConfig?.pvPlants?.[0]?.commissionedAt;
    })();
    const negPriceRule = getEegNegativePriceRule({
      commissionedAt: earliestCommissionedAt,
      kwp: summarizePremiumCapacity(pricingConfig?.pvPlants)
    });

    const solarMarketValueSummary = solarMarketValues || getSolarMarketValueSummary({
      year: parseDateOnly(startOfYear(date))?.year ?? parseDateOnly(currentBerlinDate())?.year
    });
    const solarMarketValueMonthlyCtKwhByMonth = solarMarketValueSummary?.monthlyCtKwhByMonth || {};
    const pvCostCtKwh = Number(pricingConfig?.costs?.pvCtKwh);
    const batteryCostCtKwh = effectiveBatteryCostCtKwh(pricingConfig?.costs || {});

    // ── Preise, §51-Negativpreis-Markierung, Slot-Bewertung, Summen ─────────
    // Jahr/Alle laufen MONAT FÜR MONAT durch (Christin 2026-09-29): vorher lag
    // die ganze Historie als bewertete 15-min-Slots (~60 Felder je Slot)
    // gleichzeitig im Speicher — gemessen ~100 MB Heap für ein Jahr, auf prod
    // bis ~1 GB Prozess-Spitze bei „Alle“. Jetzt wird je Monat geladen,
    // bewertet, in die laufenden Summen gefüttert und verworfen. Die Summen
    // laufen in derselben Reihenfolge wie vorher → bit-identische Ergebnisse
    // (Golden-Vergleich gegen die alte Fassung auf Echtdaten).
    const inRange = (ts) => {
      const localDate = localDateString(ts);
      return localDate >= range.startDate && localDate < range.endDateExclusive;
    };
    const buildPriceIndex = (rows) => ({
      byTs: new Map(rows.map((row) => [row.ts, row])),
      byBucketTs: new Map(rows.map((row) => [bucketTimestamp(row.ts), row]))
    });
    const priceFor = (index, ts) => index.byTs.get(ts) || index.byBucketTs.get(bucketTimestamp(ts)) || {};
    const priceCtOf = (price) => (Number.isFinite(Number(price.priceCtKwh)) ? Number(price.priceCtKwh) : null);
    const hourBasedRule = negPriceRule.rule !== 'none' && negPriceRule.rule !== '15min';

    // §51 stundenbasierte Regeln (6h/4h/gestaffelt): Zähler aufeinanderfolgender
    // Negativstunden. Wird in zeitlicher Reihenfolge gefüttert und trägt den
    // Zähler über Monatsgrenzen (die fallen auf lokale Mitternacht = volle
    // UTC-Stunde, keine Stunde wird geteilt). Warm-up-Slots vor dem Zeitraum
    // speisen NUR den Zähler — ein Ergebnis wird nur für Slots im Zeitraum
    // geschrieben, damit kein §51-Status in Nachbartage leckt (Fix #6, 26-06).
    let consecutiveNegHours = 0;
    function feedNegPriceStreak(prePassSlots, priceIndex, result) {
      const slotsByHour = new Map();
      for (const slot of prePassSlots) {
        const ts = new Date(slot.ts);
        // Review 2026-06-10 (P2-1): keys MUST sort chronologically — the
        // unpadded form ("2026-9-30-2") sorted lexicographically as
        // 0,1,10,…,19,2,20,…, breaking the consecutive-negative-hour count
        // (§51 EEG hourly rules, plants ≥ 400 kWp). Zero-pad all parts.
        const hourKey = `${ts.getUTCFullYear()}-${String(ts.getUTCMonth() + 1).padStart(2, '0')}-${String(ts.getUTCDate()).padStart(2, '0')}-${String(ts.getUTCHours()).padStart(2, '0')}`;
        if (!slotsByHour.has(hourKey)) slotsByHour.set(hourKey, []);
        slotsByHour.get(hourKey).push(slot);
      }
      const sortedHourKeys = [...slotsByHour.keys()].sort();
      for (const hourKey of sortedHourKeys) {
        let priceSum = 0;
        let priceCount = 0;
        for (const slot of slotsByHour.get(hourKey)) {
          const priceCtKwh = priceCtOf(priceFor(priceIndex, slot.ts));
          if (priceCtKwh != null) { priceSum += priceCtKwh; priceCount += 1; }
        }
        const isNeg = priceCount > 0 && (priceSum / priceCount) < 0;
        consecutiveNegHours = isNeg ? consecutiveNegHours + 1 : 0;
        const affected = isNegativePriceSlotAffected({
          rule: negPriceRule.rule,
          consecutiveNegativeHours: consecutiveNegHours,
          year: Number(hourKey.split('-')[0]),
          tiers: negPriceRule.tiers
        });
        for (const slot of slotsByHour.get(hourKey)) {
          if (inRange(slot.ts)) result.set(slot.ts, affected);
        }
      }
    }

    // §51-Status je Slot eines Abschnitts (15-min-Regel: Slotpreis < 0).
    function negPriceAffectedFor(sectionSlots, priceIndex) {
      const result = new Map();
      if (negPriceRule.rule === 'none') return result;
      if (negPriceRule.rule === '15min') {
        for (const slot of sectionSlots) {
          if (!inRange(slot.ts)) continue;
          const priceCtKwh = priceCtOf(priceFor(priceIndex, slot.ts));
          result.set(slot.ts, priceCtKwh != null && priceCtKwh < 0);
        }
        return result;
      }
      feedNegPriceStreak(sectionSlots, priceIndex, result);
      return result;
    }

    // Ø Arbeitspreis und Festpreis-Vergleich je Slot (Christin 13.11.2026,
    // Ziel 1.0.11). Verglichen wird nur, wo ein variabler Tarif galt (Zeitraum
    // oder Standard-Tarif „dynamisch“ bzw. „vom Stromanbieter“) — so stimmen
    // auch Monate mit Tarifwechsel. Ein dynamischer Slot ohne Börsenpreis hat
    // keinen echten Arbeitspreis (der Rechner setzte 0 ct ein) und bleibt außen
    // vor. Grundgebühren gehören nicht dazu: nur Arbeitspreis.
    const comparisonByDate = new Map();
    const comparisonSourceByKey = new Map();
    function comparisonForDate(localDate) {
      if (!comparisonByDate.has(localDate)) {
        const cmp = resolveComparisonFixedPriceForDate(localDate, pricingConfig);
        if (cmp) {
          const key = `${cmp.source}|${cmp.periodId ?? ''}|${cmp.ctKwh}`;
          if (!comparisonSourceByKey.has(key)) comparisonSourceByKey.set(key, cmp);
          comparisonByDate.set(localDate, { ...cmp, key });
        } else {
          comparisonByDate.set(localDate, null);
        }
      }
      return comparisonByDate.get(localDate);
    }
    // Preislogik hängt nur am lokalen Tag (Zeiträume sind tageweise) — je Tag
    // einmal auflösen statt je Viertelstunde.
    const tariffModeByDate = new Map();
    function tariffCompareForSlot(slot, userImportPriceCtKwh, marketPriceCtKwh, desc = null) {
      const localDate = localDateString(slot.ts);
      let mode = tariffModeByDate.get(localDate);
      if (mode === undefined) {
        mode = resolveUserImportTariffModeForTimestamp(slot.ts, pricingConfig);
        tariffModeByDate.set(localDate, mode);
      }
      const variableTariff = mode !== 'fixed';
      // Ein echter Arbeitspreis: eine Zahl (nicht null) und beim dynamischen
      // Tarif mit Börsenpreis — sonst setzt der Rechner 0 ct Börse ein.
      const importPriceKnown = Number.isFinite(userImportPriceCtKwh)
        && (mode !== 'dynamic' || Number.isFinite(marketPriceCtKwh));
      const priceKnown = variableTariff && importPriceKnown;
      const cmp = priceKnown ? comparisonForDate(localDate) : null;
      const importKwh = Math.max(Number(slot.importKwh || 0), 0);
      return {
        importPriceKnown,
        variableTariff,
        variablePriceCtKwh: priceKnown ? userImportPriceCtKwh : null,
        variableImportKwh: priceKnown ? importKwh : 0,
        variableImportCtTotal: priceKnown ? importKwh * userImportPriceCtKwh : 0,
        fixedCompareKey: cmp ? cmp.key : null,
        fixedCompareImportKwh: cmp ? importKwh : 0,
        fixedCompareActualCtTotal: cmp ? importKwh * userImportPriceCtKwh : 0,
        // T11: im aktiven §14a-Fenster hätte auch der Festpreis-Tarif die
        // Netzentgelt-Abweichung gehabt (F + δ, gleiche Mengen).
        fixedCompareFixedCtTotal: cmp ? importKwh * (cmp.ctKwh + (desc?.module3Active && Number.isFinite(desc.module3DeltaCtKwh) ? desc.module3DeltaCtKwh : 0)) : 0
      };
    }

    // Auswertung dynamischer Tarif (history-tariff.js, 23.11.2026): Tarif,
    // Zeitraum, Modul-3-Fenster und Herkunft des Preises je Viertelstunde, dazu
    // die Grundgebühr je lokalem Tag (Monatsgebühr ÷ Tage des Monats).
    const tariffDayByDate = new Map();
    function tariffDayInfo(localDate, desc) {
      let info = tariffDayByDate.get(localDate);
      if (!info) {
        const parts = parseDateOnly(localDate);
        const daysInMonth = parts ? new Date(Date.UTC(parts.year, parts.month, 0)).getUTCDate() : 30;
        const variable = desc.mode !== 'fixed';
        const cmp = variable ? comparisonForDate(localDate) : null;
        const cmpFee = cmp ? resolveComparisonBaseFeeForDate(localDate, pricingConfig) : null;
        info = {
          tariffDate: localDate,
          tariffFeeEurDay: desc.baseFeeEurMonth == null ? null : desc.baseFeeEurMonth / daysInMonth,
          tariffCompareDay: Boolean(cmp),
          tariffCompareCtKwh: cmp ? cmp.ctKwh : null,
          tariffCompareFeeEurDay: cmpFee ? cmpFee.eurMonth / daysInMonth : null
        };
        tariffDayByDate.set(localDate, info);
      }
      return info;
    }
    function slotPriceSource(slot, desc, userImportPriceCtKwh) {
      if (desc.mode === 'dynamic') return 'tariff';
      if (desc.mode === 'fixed') return 'fixed';
      return providerSlotAt(slot.ts) ? 'provider' : (Number.isFinite(userImportPriceCtKwh) ? 'estimate' : null);
    }
    // §14a-Abweichung, die zum tatsächlichen Rechenweg des Slotpreises passt:
    // Fehlen Anbieterpreis und Schätzmodell, rechnet DVhub den Anbieter-Endpreis
    // nach der dynamischen Formel mit Fenster → δ ist bekannt (Codex 90e9b9c4).
    function slotModule3Delta(slot, desc, userImportPriceCtKwh) {
      if (desc.mode === 'provider' && desc.module3DeltaCtKwh == null
        && slotPriceSource(slot, desc, userImportPriceCtKwh) === 'estimate' && !getProviderEstimate()) {
        return desc.module3FormulaDeltaCtKwh;
      }
      return desc.module3DeltaCtKwh;
    }
    function tariffFieldsForSlot(slot, userImportPriceCtKwh, tariffCompare, desc) {
      const day = tariffDayInfo(localDateString(slot.ts), desc);
      const priceSource = slotPriceSource(slot, desc, userImportPriceCtKwh);
      const priced = tariffCompare.variableTariff && Number.isFinite(tariffCompare.variablePriceCtKwh);
      return {
        priceSource,
        tariffVariable: tariffCompare.variableTariff,
        tariffPriced: priced,
        tariffMode: desc.mode,
        tariffKey: desc.tariffKey,
        tariffLabel: desc.tariffLabel,
        tariffWindowId: desc.windowId,
        tariffWindowLabel: desc.windowLabel,
        tariffVatPct: desc.vatPct,
        tariffGroupKey: `${desc.tariffKey}|${desc.windowId || 'std'}`,
        tariffDate: day.tariffDate,
        tariffFeeEurDay: day.tariffFeeEurDay,
        tariffCompareDay: day.tariffCompareDay,
        tariffCompareFeeEurDay: day.tariffCompareFeeEurDay,
        tariffCompareCtKwh: priced ? day.tariffCompareCtKwh : null,
        tariffM3Active: desc.module3Active,
        tariffM3DeltaCtKwh: desc.module3DeltaCtKwh,
        // Ungerundete Flüsse für Gewichte und Eigenverbrauch (Codex 39d05c79);
        // die Slot-Felder rundet enrichSlot auf 2 Stellen.
        tariffFlows: tariffFlowsOf(slot)
      };
    }

    // Ein Slot → bewerteter Slot (Kosten, Erlöse, Prämie, §51, DV-Vergleich).
    function enrichSlot(slot, priceIndex, negPriceAffectedByTs) {
        const price = priceFor(priceIndex, slot.ts);
        const marketPriceCtKwh = Number.isFinite(Number(price.priceCtKwh)) ? Number(price.priceCtKwh) : null;
        const userImportPriceCtKwh = resolveUserImportPriceCtKwhForSlot({
          ts: slot.ts,
          ct_kwh: marketPriceCtKwh
        }, pricingConfig);
        const monthKey = localMonthString(slot.ts);
        const monthlyMarketValueCtKwh = Number(solarMarketValueMonthlyCtKwhByMonth?.[monthKey]);
        const tariffDesc = describeUserImportTariffForSlot(slot.ts, pricingConfig);
        tariffDesc.module3DeltaCtKwh = slotModule3Delta(slot, tariffDesc, userImportPriceCtKwh);
        const tariffCompare = tariffCompareForSlot(slot, userImportPriceCtKwh, marketPriceCtKwh, tariffDesc);
        const tariffFields = tariffFieldsForSlot(slot, userImportPriceCtKwh, tariffCompare, tariffDesc);
        const shares = proportionalSourceShares(slot);
        const flowValues = {
          solarDirectUseKwh: round2(Number(slot.solarDirectUseKwh || 0)),
          pvAcKwh: round2(Number(slot.pvAcKwh || 0)),
          solarToBatteryKwh: round2(Number(slot.solarToBatteryKwh || 0)),
          solarToGridKwh: round2(Number(slot.solarToGridKwh || 0)),
          gridDirectUseKwh: round2(Number(slot.gridDirectUseKwh || 0)),
          gridToBatteryKwh: round2(Number(slot.gridToBatteryKwh || 0)),
          batteryDirectUseKwh: round2(Number(slot.batteryDirectUseKwh || 0)),
          batteryToGridKwh: round2(Number(slot.batteryToGridKwh || 0)),
          secondSolarToBatteryKwh: round2(Number(slot.secondSolarToBatteryKwh || 0)),
          secondGridToBatteryKwh: round2(Number(slot.secondGridToBatteryKwh || 0)),
          secondBatteryDirectUseKwh: round2(Number(slot.secondBatteryDirectUseKwh || 0)),
          secondBatteryToGridKwh: round2(Number(slot.secondBatteryToGridKwh || 0)),
          secondBatteryChargeKwh: round2(Number(slot.secondBatteryChargeKwh || 0)),
          secondBatteryDischargeKwh: round2(Number(slot.secondBatteryDischargeKwh || 0)),
          batteryToSecondBatteryKwh: round2(Number(slot.batteryToSecondBatteryKwh || 0)),
          secondBatteryToBatteryKwh: round2(Number(slot.secondBatteryToBatteryKwh || 0))
        };
        const pvExportKwh = Math.max(Number(slot.solarToGridKwh || 0), 0);
        const batteryExportKwh = Math.max(Number(slot.batteryToGridKwh || 0), 0);
        const secondBatteryExportKwh = Math.max(Number(slot.secondBatteryToGridKwh || 0), 0);
        // Akku 2 zählt bei Kosten und vermiedenem Bezug als Speicher: derselbe
        // Speicher-Kostensatz (batteryCostCtKwh) und derselbe Bezugspreis. Ohne
        // zweite Anlage ist sein Anteil 0 und jede Summe unverändert.
        const storageShareKwh = Number(shares.batteryShareKwh || 0) + Number(shares.secondBatteryShareKwh || 0);
        const localSelfConsumptionKwh = round2(Number(shares.pvShareKwh || 0) + storageShareKwh);
        const selfConsumptionKwh = round2(Number(shares.gridShareKwh || 0) + localSelfConsumptionKwh);
        const missingImportPrice = Number(slot.importKwh || 0) > 0 && !Number.isFinite(userImportPriceCtKwh);
        const missingMarketPrice = slot.exportKwh > 0 && !Number.isFinite(marketPriceCtKwh);
        const gridCostEur = costForShareEur(slot.importKwh, userImportPriceCtKwh);
        const pvCostEur = costForShareEur(Number(shares.pvShareKwh || 0) + pvExportKwh, pvCostCtKwh);
        const batteryCostEur = costForShareEur(storageShareKwh + batteryExportKwh + secondBatteryExportKwh, batteryCostCtKwh);
        const avoidedImportPvGrossEur = costForShareEur(shares.pvShareKwh, userImportPriceCtKwh);
        const avoidedImportBatteryGrossEur = costForShareEur(storageShareKwh, userImportPriceCtKwh);
        const avoidedImportGrossEur = round2((avoidedImportPvGrossEur || 0) + (avoidedImportBatteryGrossEur || 0));
        const importCostEur = gridCostEur;
        const opportunityCostEur = costForShareEur(localSelfConsumptionKwh, marketPriceCtKwh);
        const opportunityCostPvEur = costForShareEur(shares.pvShareKwh, marketPriceCtKwh);
        const opportunityCostBatteryEur = costForShareEur(storageShareKwh, marketPriceCtKwh);
        const selfConsumptionCostEur = round2((gridCostEur || 0) + (pvCostEur || 0) + (batteryCostEur || 0));
        const exportRevenueEur = missingMarketPrice ? null : round2((slot.exportKwh * Number(marketPriceCtKwh || 0)) / 100);
        // Derselbe Slotpreis, aufgeteilt nach Herkunft der eingespeisten kWh
        // (Flow-Zerlegung solarToGrid / batteryToGrid). Was der Speicher in
        // teuren Stunden erlöst, soll neben dem PV-Direkt-Satz sichtbar sein —
        // der gemeinsame Schnitt (avgSpotPriceCtKwh) verdeckt genau das.
        // „Preis fehlt" hängt hier am Preis selbst, nicht an slot.exportKwh > 0
        // (wie bei missingMarketPrice): ein Slot mit Quell-Export-kWh, aber
        // inkonsistentem exportKwh <= 0 fällt so aus dem Nenner, statt mit 0 ct
        // bewertet zu werden (Codex-Hinweis 2026-09-06).
        // Summe der beiden Teilbeträge kann vom Gesamterlös um Rundungscents
        // abweichen: alle drei werden je Slot einzeln auf 2 Stellen gerundet,
        // und exportRevenueEur basiert auf exportKwh, die Teile auf den Flows
        // solarToGrid/batteryToGrid. Das wird bewusst NICHT abgeglichen — die
        // Teile sollen die Flows ehrlich wiedergeben, nicht den Gesamterlös
        // nachbauen.
        const splitPriceKnown = Number.isFinite(marketPriceCtKwh);
        const exportPvRevenueEur = splitPriceKnown ? round2((pvExportKwh * marketPriceCtKwh) / 100) : null;
        const exportBatteryRevenueEur = splitPriceKnown ? round2((batteryExportKwh * marketPriceCtKwh) / 100) : null;
        const exportPvValuedKwh = splitPriceKnown ? round2(pvExportKwh) : 0;
        const exportBatteryValuedKwh = splitPriceKnown ? round2(batteryExportKwh) : 0;
        // Einspeisung aus Akku 2: gleicher Slotpreis, eigener Teilbetrag. Er ist
        // wie die beiden anderen ein Teil von exportRevenueEur (Zähler-kWh) —
        // dort steckt er schon drin und wird NICHT noch einmal addiert.
        const exportSecondBatteryRevenueEur = splitPriceKnown ? round2((secondBatteryExportKwh * marketPriceCtKwh) / 100) : null;
        const exportSecondBatteryValuedKwh = splitPriceKnown ? round2(secondBatteryExportKwh) : 0;
        const netEur = round2((exportRevenueEur || 0) - (selfConsumptionCostEur || 0));
        const premiumEligibleExportKwh =
          Number.isFinite(marketPriceCtKwh) && marketPriceCtKwh >= 0
            ? round2(Number(slot.exportKwh || 0))
            : 0;
        const premiumValuedExportKwh =
          premiumEligibleExportKwh > 0
          && Number.isFinite(weightedApplicableValueCtKwh)
          && Number.isFinite(monthlyMarketValueCtKwh)
            ? premiumEligibleExportKwh
            : 0;
        const marketPremiumCtTotal = premiumValuedExportKwh > 0
          ? round2(premiumValuedExportKwh * (weightedApplicableValueCtKwh - monthlyMarketValueCtKwh))
          : 0;
        const marketPremiumEur = premiumValuedExportKwh > 0 ? round2(marketPremiumCtTotal / 100) : null;
        const marketPremiumCtKwh = premiumValuedExportKwh > 0 ? round2(marketPremiumCtTotal / premiumValuedExportKwh) : null;
        const grossReturnEur = round2(netEur + avoidedImportGrossEur);

        // DV comparison: negative price curtailment per slot
        const isNegPriceAffected = Boolean(negPriceAffectedByTs.get(slot.ts));
        const negPriceEligiblePvKwh = isNegPriceAffected ? 0 : round2(Number(slot.pvKwh || 0));
        const negPriceEligibleExportKwh = isNegPriceAffected ? 0 : round2(Number(slot.exportKwh || 0));
        // Accumulate in ct to avoid EUR rounding per slot — divide by 100 at the end
        const hypFullFeedInCtTotal = evFullCtKwh != null
          ? round2(negPriceEligiblePvKwh * evFullCtKwh)
          : null;
        const hypSurplusFeedInCtTotal = evPartialCtKwh != null
          ? round2(negPriceEligibleExportKwh * evPartialCtKwh)
          : null;

        return {
          ...slot,
          ...flowValues,
          ...shares,
          selfConsumptionKwh,
          marketPriceCtKwh,
          userImportPriceCtKwh,
          gridCostEur,
          pvCostEur,
          batteryCostEur,
          avoidedImportGrossEur,
          avoidedImportPvGrossEur,
          avoidedImportBatteryGrossEur,
          opportunityCostEur,
          opportunityCostPvEur,
          opportunityCostBatteryEur,
          selfConsumptionCostEur,
          importCostEur,
          exportRevenueEur,
          exportPvRevenueEur,
          exportBatteryRevenueEur,
          exportPvValuedKwh,
          exportBatteryValuedKwh,
          exportSecondBatteryRevenueEur,
          exportSecondBatteryValuedKwh,
          netEur,
          grossReturnEur,
          premiumEligibleExportKwh,
          premiumValuedExportKwh,
          marketPremiumCtTotal,
          marketPremiumEur,
          marketPremiumCtKwh,
          negPriceEligiblePvKwh,
          negPriceEligibleExportKwh,
          isNegPriceAffected,
          hypFullFeedInCtTotal,
          hypSurplusFeedInCtTotal,
          ...tariffCompare,
          ...tariffFields,
          estimated: Boolean(slot.estimated),
          incomplete: Boolean(slot.incomplete) || missingImportPrice || missingMarketPrice
        };
    }

    // Laufende Summen über alle bewerteten Slots des Zeitraums.
    // In place: je Slot ein neues Objekt mit ~60 Feldern kostete in der
    // Jahresansicht (≈30 000 Slots) spürbar Speicherbereinigung. Jede Zeile
    // liest nur ihr eigenes Feld, die Summen sind dieselben.
    const addSlotToKpiTotals = (totals, slot) => {
      totals.importKwh = totals.importKwh + slot.importKwh;
      totals.exportKwh = totals.exportKwh + slot.exportKwh;
      totals.loadKwh = totals.loadKwh + Number(slot.loadKwh || 0);
      totals.pvKwh = totals.pvKwh + Number(slot.pvKwh || 0);
      totals.pvAcKwh = totals.pvAcKwh + Number(slot.pvAcKwh || 0);
      totals.solarDirectUseKwh = totals.solarDirectUseKwh + Number(slot.solarDirectUseKwh || 0);
      totals.solarToBatteryKwh = totals.solarToBatteryKwh + Number(slot.solarToBatteryKwh || 0);
      totals.solarToGridKwh = totals.solarToGridKwh + Number(slot.solarToGridKwh || 0);
      totals.gridDirectUseKwh = totals.gridDirectUseKwh + Number(slot.gridDirectUseKwh || 0);
      totals.gridToBatteryKwh = totals.gridToBatteryKwh + Number(slot.gridToBatteryKwh || 0);
      totals.batteryDirectUseKwh = totals.batteryDirectUseKwh + Number(slot.batteryDirectUseKwh || 0);
      totals.batteryToGridKwh = totals.batteryToGridKwh + Number(slot.batteryToGridKwh || 0);
      totals.batteryChargeKwh = totals.batteryChargeKwh + Number(slot.batteryChargeKwh || 0);
      totals.batteryDischargeKwh = totals.batteryDischargeKwh + Number(slot.batteryDischargeKwh || 0);
      totals.secondSolarToBatteryKwh = totals.secondSolarToBatteryKwh + Number(slot.secondSolarToBatteryKwh || 0);
      totals.secondGridToBatteryKwh = totals.secondGridToBatteryKwh + Number(slot.secondGridToBatteryKwh || 0);
      totals.secondBatteryDirectUseKwh = totals.secondBatteryDirectUseKwh + Number(slot.secondBatteryDirectUseKwh || 0);
      totals.secondBatteryToGridKwh = totals.secondBatteryToGridKwh + Number(slot.secondBatteryToGridKwh || 0);
      totals.secondBatteryChargeKwh = totals.secondBatteryChargeKwh + Number(slot.secondBatteryChargeKwh || 0);
      totals.secondBatteryDischargeKwh = totals.secondBatteryDischargeKwh + Number(slot.secondBatteryDischargeKwh || 0);
      totals.batteryToSecondBatteryKwh = totals.batteryToSecondBatteryKwh + Number(slot.batteryToSecondBatteryKwh || 0);
      totals.secondBatteryToBatteryKwh = totals.secondBatteryToBatteryKwh + Number(slot.secondBatteryToBatteryKwh || 0);
      totals.selfConsumptionKwh = totals.selfConsumptionKwh + Number(slot.selfConsumptionKwh || 0);
      totals.gridShareKwh = totals.gridShareKwh + Number(slot.gridShareKwh || 0);
      totals.pvShareKwh = totals.pvShareKwh + Number(slot.pvShareKwh || 0);
      totals.batteryShareKwh = totals.batteryShareKwh + Number(slot.batteryShareKwh || 0);
      totals.secondBatteryShareKwh = totals.secondBatteryShareKwh + Number(slot.secondBatteryShareKwh || 0);
      totals.importCostEur = totals.importCostEur + (slot.importCostEur || 0);
      totals.gridCostEur = totals.gridCostEur + (slot.gridCostEur || 0);
      totals.pvCostEur = totals.pvCostEur + (slot.pvCostEur || 0);
      totals.batteryCostEur = totals.batteryCostEur + (slot.batteryCostEur || 0);
      totals.avoidedImportGrossEur = totals.avoidedImportGrossEur + (slot.avoidedImportGrossEur || 0);
      totals.avoidedImportPvGrossEur = totals.avoidedImportPvGrossEur + (slot.avoidedImportPvGrossEur || 0);
      totals.avoidedImportBatteryGrossEur = totals.avoidedImportBatteryGrossEur + (slot.avoidedImportBatteryGrossEur || 0);
      totals.opportunityCostEur = totals.opportunityCostEur + (slot.opportunityCostEur || 0);
      totals.opportunityCostPvEur = totals.opportunityCostPvEur + (slot.opportunityCostPvEur || 0);
      totals.opportunityCostBatteryEur = totals.opportunityCostBatteryEur + (slot.opportunityCostBatteryEur || 0);
      totals.selfConsumptionCostEur = totals.selfConsumptionCostEur + (slot.selfConsumptionCostEur || 0);
      totals.exportRevenueEur = totals.exportRevenueEur + (slot.exportRevenueEur || 0);
      totals.exportPvRevenueEur = totals.exportPvRevenueEur + (slot.exportPvRevenueEur || 0);
      totals.exportBatteryRevenueEur = totals.exportBatteryRevenueEur + (slot.exportBatteryRevenueEur || 0);
      totals.exportPvValuedKwh = totals.exportPvValuedKwh + (slot.exportPvValuedKwh || 0);
      totals.exportBatteryValuedKwh = totals.exportBatteryValuedKwh + (slot.exportBatteryValuedKwh || 0);
      totals.exportSecondBatteryRevenueEur = totals.exportSecondBatteryRevenueEur + (slot.exportSecondBatteryRevenueEur || 0);
      totals.exportSecondBatteryValuedKwh = totals.exportSecondBatteryValuedKwh + (slot.exportSecondBatteryValuedKwh || 0);
      totals.solarCompensationEur = 0;
      totals.netEur = totals.netEur + slot.netEur;
      totals.grossReturnEur = null;
      totals.configuredPvCapacityKwp = null;
      totals.pvFullLoadHours = null;
      totals.annualMarketValueCtKwh = null;
      totals.weightedApplicableValueCtKwh = null;
      totals.premiumEligibleExportKwh = totals.premiumEligibleExportKwh + (slot.premiumEligibleExportKwh || 0);
      totals.premiumValuedExportKwh = totals.premiumValuedExportKwh + (slot.premiumValuedExportKwh || 0);
      totals.marketPremiumCtTotal = totals.marketPremiumCtTotal + (slot.marketPremiumCtTotal || 0);
      totals.marketPremiumEur = null;
      totals.marketPremiumCtKwh = null;
      totals.negPriceEligiblePvKwh = totals.negPriceEligiblePvKwh + (slot.negPriceEligiblePvKwh || 0);
      totals.negPriceEligibleExportKwh = totals.negPriceEligibleExportKwh + (slot.negPriceEligibleExportKwh || 0);
      // §51-EEG: count of slots whose feed-in compensation is curtailed to 0 by
      // negative prices — drives the Förder-Verlängerung KPI (see below). Plain
      // integer; not in AGGREGATE_SUM_FIELDS so finalizeAggregateSums leaves it.
      totals.negPriceAffectedSlots = totals.negPriceAffectedSlots + (slot.isNegPriceAffected ? 1 : 0);
      totals.hypFullFeedInCtTotal = slot.hypFullFeedInCtTotal != null
        ? (totals.hypFullFeedInCtTotal || 0) + slot.hypFullFeedInCtTotal
        : totals.hypFullFeedInCtTotal;
      totals.hypSurplusFeedInCtTotal = slot.hypSurplusFeedInCtTotal != null
        ? (totals.hypSurplusFeedInCtTotal || 0) + slot.hypSurplusFeedInCtTotal
        : totals.hypSurplusFeedInCtTotal;
      // Ø Arbeitspreis über den ganzen Zeitraum (alle Tarife, nur bepreister Bezug).
      const importWeight = Number(slot.importKwh || 0);
      if (slot.importPriceKnown && importWeight > 0) {
        totals.userImportPriceWeightKwh += importWeight;
        totals.userImportPriceWeightedCtTotal += importWeight * Number(slot.userImportPriceCtKwh);
      }
      totals.variableImportKwh += slot.variableImportKwh || 0;
      totals.variableImportCtTotal += slot.variableImportCtTotal || 0;
      totals.fixedCompareImportKwh += slot.fixedCompareImportKwh || 0;
      totals.fixedCompareActualCtTotal += slot.fixedCompareActualCtTotal || 0;
      totals.fixedCompareFixedCtTotal += slot.fixedCompareFixedCtTotal || 0;
      addTariffCompareFields(totals, slot);
      addSlotToTariffSums(totals.tariffDetailSums, slot);
      if (tariffMonthSums) {
        const monthKey = localMonthString(slot.ts);
        addSlotToTariffSums(tariffMonthSums[monthKey] || (tariffMonthSums[monthKey] = createTariffSums()), slot);
      }
      // Welche Vergleichspreise im Zeitraum galten (für den Hinweis in der
      // Oberfläche). Steht im Zwischenstand der Ablage, damit vorberechnete
      // Monate ihre Quelle behalten.
      if (slot.fixedCompareKey) {
        const known = totals.fixedCompareSources[slot.fixedCompareKey];
        if (known) {
          known.importKwh += slot.fixedCompareImportKwh || 0;
        } else {
          const cmp = comparisonSourceByKey.get(slot.fixedCompareKey) || {};
          totals.fixedCompareSources[slot.fixedCompareKey] = {
            ctKwh: cmp.ctKwh ?? null,
            source: cmp.source ?? null,
            periodId: cmp.periodId ?? null,
            label: cmp.label ?? null,
            importKwh: slot.fixedCompareImportKwh || 0
          };
        }
      }
      return totals;
    };
    let kpiTotals = {
      importKwh: 0,
      exportKwh: 0,
      loadKwh: 0,
      pvKwh: 0,
      pvAcKwh: 0,
      solarDirectUseKwh: 0,
      solarToBatteryKwh: 0,
      solarToGridKwh: 0,
      gridDirectUseKwh: 0,
      gridToBatteryKwh: 0,
      batteryDirectUseKwh: 0,
      batteryToGridKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      secondSolarToBatteryKwh: 0,
      secondGridToBatteryKwh: 0,
      secondBatteryDirectUseKwh: 0,
      secondBatteryToGridKwh: 0,
      secondBatteryChargeKwh: 0,
      secondBatteryDischargeKwh: 0,
      batteryToSecondBatteryKwh: 0,
      secondBatteryToBatteryKwh: 0,
      selfConsumptionKwh: 0,
      gridShareKwh: 0,
      pvShareKwh: 0,
      batteryShareKwh: 0,
      secondBatteryShareKwh: 0,
      importCostEur: 0,
      gridCostEur: 0,
      pvCostEur: 0,
      batteryCostEur: 0,
      avoidedImportGrossEur: 0,
      avoidedImportPvGrossEur: 0,
      avoidedImportBatteryGrossEur: 0,
      opportunityCostEur: 0,
      opportunityCostPvEur: 0,
      opportunityCostBatteryEur: 0,
      selfConsumptionCostEur: 0,
      exportRevenueEur: 0,
      exportPvRevenueEur: 0,
      exportBatteryRevenueEur: 0,
      exportPvValuedKwh: 0,
      exportBatteryValuedKwh: 0,
      exportSecondBatteryRevenueEur: 0,
      exportSecondBatteryValuedKwh: 0,
      solarCompensationEur: 0,
      netEur: 0,
      grossReturnEur: null,
      configuredPvCapacityKwp: null,
      pvFullLoadHours: null,
      annualMarketValueCtKwh: null,
      weightedApplicableValueCtKwh: null,
      premiumEligibleExportKwh: 0,
      premiumValuedExportKwh: 0,
      marketPremiumCtTotal: 0,
      marketPremiumEur: null,
      marketPremiumCtKwh: null,
      negPriceEligiblePvKwh: 0,
      negPriceEligibleExportKwh: 0,
      negPriceAffectedSlots: 0,
      hypFullFeedInCtTotal: evFullCtKwh != null ? 0 : null,
      hypSurplusFeedInCtTotal: evPartialCtKwh != null ? 0 : null,
      userImportPriceWeightKwh: 0,
      userImportPriceWeightedCtTotal: 0,
      userImportPriceWeightedCtKwh: null,
      ...buildTariffCompareAccumulator(),
      fixedCompareSources: {},
      // Dynamischer Tarif über den Zeitraum mit Formel, Klassen, Eigenverbrauch.
      tariffDetailSums: createTariffSums({ detail: true })
    };
    // „Alle“: Zeilen sind Jahre; für den Monatsvergleich zusätzlich schlanke
    // Tarif-Summen je Monat (in „Jahr“ sind die Zeilen schon Monate).
    let tariffMonthSums = view === 'all' ? {} : null;
    let missingImportPriceSlots = 0;
    let missingMarketPriceSlots = 0;
    let incompleteSlots = 0;
    let estimatedSlots = 0;
    let slotCount = 0;
    const rowsAcc = createRowsAccumulator(view, batteryNominalCapacityKwhAt);
    const activeExportMonths = new Set();
    const sourceSummary = { localLiveSlots: 0, vrmImportSlots: 0 };
    // Abschnitte aufeinanderfolgender VRM-Slots (Review 25.10.2026): dort steckt
    // Akku 2 schon im VRM-Verbrauch, sein Ladestand-Uebertrag zaehlt nicht.
    let secondBatteryVrmRuns = [];
    let secondBatteryVrmSlots = 0;
    let lastSlotFromVrm = false;
    // Tag–Monat: alle bewerteten Slots (Tages-Charts, Reihen, Antwort).
    // Jahr/Alle: nur die schlanken Felder, die die Prämien-Rechnung und der
    // kWp-Deckel brauchen (ts, Preis, Einspeisung, PV-Flüsse).
    const keepFullSlots = !(view === 'year' || view === 'all');
    const slots = [];
    function accumulate(slot) {
      kpiTotals = addSlotToKpiTotals(kpiTotals, slot);
      if (slot.importKwh > 0 && !Number.isFinite(slot.userImportPriceCtKwh)) missingImportPriceSlots += 1;
      if (slot.exportKwh > 0 && !Number.isFinite(slot.marketPriceCtKwh)) missingMarketPriceSlots += 1;
      if (slot.incomplete) incompleteSlots += 1;
      if (slot.estimated) estimatedSlots += 1;
      slotCount += 1;
      rowsAcc.add(slot);
      if (Number(slot.exportKwh || 0) > 0) activeExportMonths.add(localMonthString(slot.ts));
      const kinds = Array.isArray(slot?.sourceKinds) ? slot.sourceKinds : null;
      if (slot?.sourceKind === 'local_live' || kinds?.includes('local_live')) sourceSummary.localLiveSlots += 1;
      if (slot?.sourceKind === 'vrm_import' || kinds?.includes('vrm_import')) sourceSummary.vrmImportSlots += 1;
      const fromVrm = slot?.vrmFlows === true || slot?.sourceKind === 'vrm_import';
      if (fromVrm) {
        const slotStartMs = new Date(slot.ts).getTime();
        const slotEndMs = slotStartMs + SLOT_BUCKET_SECONDS * 1000;
        const lastRun = secondBatteryVrmRuns[secondBatteryVrmRuns.length - 1];
        if (lastSlotFromVrm && lastRun) lastRun.endMs = slotEndMs;
        else secondBatteryVrmRuns.push({ startMs: slotStartMs, endMs: slotEndMs });
        secondBatteryVrmSlots += 1;
      }
      lastSlotFromVrm = fromVrm;
      slots.push(keepFullSlots ? slot : {
        ts: slot.ts,
        exportKwh: slot.exportKwh,
        marketPriceCtKwh: slot.marketPriceCtKwh,
        pvKwh: slot.pvKwh,
        pvAcKwh: slot.pvAcKwh,
        solarDirectUseKwh: slot.solarDirectUseKwh,
        solarToBatteryKwh: slot.solarToBatteryKwh,
        secondSolarToBatteryKwh: slot.secondSolarToBatteryKwh,
        solarToGridKwh: slot.solarToGridKwh
      });
    }

    // Ganzer Zeitraum auf einmal (Tag/Woche/Monat — und Jahr/Alle, wenn keine
    // materialisierten 15-min-Werte existieren und roh aggregiert werden muss).
    async function processWholeRange(energySlots) {
      const priceIndex = buildPriceIndex(await store.listPriceSlots({ start, end }));
      let prePassSlots = energySlots;
      let prePassIndex = priceIndex;
      if (hourBasedRule) {
        // Warm-up: ein ganzer Vortag (≥ 6 h) vor dem Zeitraum für den Zähler.
        const lookbackStart = addDays(range.startDate, -1);
        const lookbackStartUtc = localDateTimeToUtcIso(lookbackStart, 0, 0);
        const lookbackSlots = await listEnergySlotsForRange({ start: lookbackStartUtc, end });
        prePassIndex = buildPriceIndex(await store.listPriceSlots({ start: lookbackStartUtc, end }));
        prePassSlots = lookbackSlots.filter((slot) => {
          const localDate = localDateString(slot.ts);
          return localDate >= lookbackStart && localDate < range.endDateExclusive;
        });
      }
      const negAffected = negPriceAffectedFor(prePassSlots, prePassIndex);
      for (const slot of energySlots) {
        if (!inRange(slot.ts)) continue;
        accumulate(enrichSlot(slot, priceIndex, negAffected));
      }
    }

    // Abgeschlossene Monate mit ihrem Prüfwert (PV + Preise) für die Monatsablage der Abregelung.
    let curtailSections = null;
    // Jahr/Alle: Monat für Monat (materialisierte 15-min-Werte). Abgeschlossene
    // Monate kommen aus der vorberechneten Ablage, soweit ihr Prüfwert passt.
    async function processByMonth() {
      const months = [];
      {
        let cursor = startOfMonth(range.startDate);
        while (cursor < range.endDateExclusive) {
          const monthEnd = normalizeViewRange('month', cursor).endDateExclusive;
          const chunkStart = cursor < range.startDate ? range.startDate : cursor;
          const chunkEnd = monthEnd < range.endDateExclusive ? monthEnd : range.endDateExclusive;
          months.push({
            key: String(cursor).slice(0, 7),
            chunkStart,
            chunkEnd,
            startUtc: localDateTimeToUtcIso(chunkStart, 0, 0),
            endUtc: localDateTimeToUtcIso(chunkEnd, 0, 0)
          });
          cursor = monthEnd;
        }
      }

      const snapshotState = () => ({
        kpiTotals,
        missingImportPriceSlots,
        missingMarketPriceSlots,
        incompleteSlots,
        estimatedSlots,
        slotCount,
        rows: rowsAcc.exportState(),
        activeExportMonths: [...activeExportMonths],
        sourceSummary: { ...sourceSummary },
        consecutiveNegHours,
        secondBatteryVrmRuns: secondBatteryVrmRuns.map((run) => ({ ...run })),
        secondBatteryVrmSlots,
        lastSlotFromVrm,
        tariffMonthSums
      });
      const restoreState = (state) => {
        kpiTotals = state.kpiTotals;
        missingImportPriceSlots = state.missingImportPriceSlots;
        missingMarketPriceSlots = state.missingMarketPriceSlots;
        incompleteSlots = state.incompleteSlots;
        estimatedSlots = state.estimatedSlots;
        slotCount = state.slotCount;
        rowsAcc.importState(state.rows);
        activeExportMonths.clear();
        for (const month of state.activeExportMonths) activeExportMonths.add(month);
        sourceSummary.localLiveSlots = state.sourceSummary.localLiveSlots;
        sourceSummary.vrmImportSlots = state.sourceSummary.vrmImportSlots;
        consecutiveNegHours = state.consecutiveNegHours;
        secondBatteryVrmRuns = Array.isArray(state.secondBatteryVrmRuns) ? state.secondBatteryVrmRuns.map((run) => ({ ...run })) : [];
        secondBatteryVrmSlots = Number(state.secondBatteryVrmSlots) || 0;
        lastSlotFromVrm = state.lastSlotFromVrm === true;
        tariffMonthSums = state.tariffMonthSums ?? (view === 'all' ? {} : null);
      };

      // Ablage vorbereiten: Prüfwerte der abgeschlossenen Monate, letzter
      // gültiger Stand. Jeder Fehler hier heißt nur: ohne Ablage rechnen.
      const cachePrefix = `v${SUMMARY_CACHE_VERSION}|${view}|${range.startDate}|`;
      const cacheKeyOf = (month) => `${cachePrefix}${month.key}`;
      const chain = new Array(months.length).fill(null);
      const empty = new Array(months.length).fill(false);
      let completeCount = 0;
      let entries = null;
      let restoreIndex = -1;
      const cacheUsable = typeof store.historySectionFingerprints === 'function'
        && typeof store.getHistoryCacheEntries === 'function'
        && typeof store.putHistoryCacheEntry === 'function';
      if (cacheUsable) {
        try {
          const currentMonthStart = startOfMonth(getCurrentDate());
          while (completeCount < months.length && months[completeCount].chunkEnd <= currentMonthStart) completeCount += 1;
          if (completeCount > 0) {
            const lookbackStartUtc = hourBasedRule ? localDateTimeToUtcIso(addDays(range.startDate, -1), 0, 0) : null;
            const boundaries = [
              ...(lookbackStartUtc ? [lookbackStartUtc] : []),
              ...months.slice(0, completeCount).map((month) => month.startUtc),
              months[completeCount - 1].endUtc
            ];
            const fps = await store.historySectionFingerprints({ boundaries, sourceKinds: ['vrm_import', 'local_live'] });
            const offset = lookbackStartUtc ? 1 : 0;
            const optimizerCfg = getOptimizerConfig() || {};
            let link = sha256(JSON.stringify({
              v: SUMMARY_CACHE_VERSION,
              view,
              rangeStart: range.startDate,
              pricingConfig,
              weightedApplicableValueCtKwh,
              evFullCtKwh,
              evPartialCtKwh,
              pvCostCtKwh,
              batteryCostCtKwh,
              negPriceRule,
              battery: { stages: optimizerCfg.batteryStages ?? null, capacityWh: optimizerCfg.batteryCapacityWh ?? null },
              warmup: lookbackStartUtc ? fps[0].fp : null
            }));
            for (let i = 0; i < completeCount; i++) {
              const fp = fps[i + offset];
              empty[i] = fp.slotRows === 0;
              link = sha256(`${link}|${months[i].key}|${fp.fp}|${JSON.stringify(solarMarketValueMonthlyCtKwhByMonth?.[months[i].key] ?? null)}`);
              chain[i] = link;
            }
            curtailSections = months.slice(0, completeCount).map((m, i) => ({ startUtc: m.startUtc, endUtc: m.endUtc, dataFp: chain[i] }));
            entries = await store.getHistoryCacheEntries(cachePrefix);
            for (let i = 0; i < completeCount; i++) {
              if (empty[i]) continue; // Monat ohne Slots: nichts zu laden, Stand bleibt gültig
              const entry = entries.get(cacheKeyOf(months[i]));
              if (!entry || entry.fingerprint !== chain[i]) break;
              restoreIndex = i;
            }
          }
        } catch {
          entries = null;
          restoreIndex = -1;
          completeCount = 0;
          curtailSections = null;
        }
      }

      if (restoreIndex >= 0) {
        try {
          const restoredSlots = [];
          let state = null;
          for (let i = 0; i <= restoreIndex; i++) {
            if (empty[i]) continue;
            const payload = JSON.parse(gunzipSync(entries.get(cacheKeyOf(months[i])).payload).toString('utf8'));
            for (const slot of payload.slots) restoredSlots.push(slot);
            state = payload.state;
          }
          restoreState(state);
          for (const slot of restoredSlots) slots.push(slot);
        } catch {
          // Beschädigter Eintrag: alles verwerfen und ohne Ablage von vorn.
          // (Bis hier wurde nichts am Rechenstand verändert außer ggf. restoreState
          // — das passiert erst nach dem fehlerfreien Lesen aller Einträge.)
          restoreIndex = -1;
        }
      }

      if (restoreIndex < 0 && hourBasedRule) {
        const lookbackStart = addDays(range.startDate, -1);
        const lookbackStartUtc = localDateTimeToUtcIso(lookbackStart, 0, 0);
        const warmup = (await store.listMaterializedEnergySlots({
          start: lookbackStartUtc,
          end: start,
          sourceKinds: ['vrm_import', 'local_live']
        })).filter((slot) => localDateString(slot.ts) >= lookbackStart);
        feedNegPriceStreak(warmup, buildPriceIndex(await store.listPriceSlots({ start: lookbackStartUtc, end: start })), new Map());
      }

      for (let i = restoreIndex + 1; i < months.length; i++) {
        const month = months[i];
        const slotsBefore = slots.length;
        const monthSlots = await store.listMaterializedEnergySlots({
          start: month.startUtc,
          end: month.endUtc,
          sourceKinds: ['vrm_import', 'local_live']
        });
        if (monthSlots.length > 0) {
          const priceIndex = buildPriceIndex(await store.listPriceSlots({ start: month.startUtc, end: month.endUtc }));
          const negAffected = negPriceAffectedFor(monthSlots, priceIndex);
          for (const slot of monthSlots) {
            if (!inRange(slot.ts)) continue;
            accumulate(enrichSlot(slot, priceIndex, negAffected));
          }
          // Abgeschlossener Monat: Stand ablegen. Nur wenn die Ablage den
          // Stand verlustfrei wiedergeben kann und der Prüfwert zu genau diesen
          // Daten gehört (der Monat hatte beim Prüfen Slots).
          if (i < completeCount && chain[i] && !empty[i]) {
            try {
              const payload = { state: snapshotState(), slots: slots.slice(slotsBefore) };
              if (isJsonSafe(payload)) {
                await store.putHistoryCacheEntry(cacheKeyOf(month), chain[i], gzipSync(Buffer.from(JSON.stringify(payload), 'utf8')));
              }
            } catch { /* Ablage ist nur eine Beschleunigung */ }
          }
          // Zwischen den Monaten den Event-Loop freigeben (Modbus-Steuerpfad).
          await yieldToEventLoop();
        }
      }
    }

    if ((view === 'year' || view === 'all') && typeof store.listMaterializedEnergySlots === 'function') {
      await processByMonth();
      if (slotCount === 0 && typeof store.listAggregatedEnergySlots === 'function') {
        // Keine materialisierten Werte im ganzen Zeitraum → roh aggregieren wie bisher.
        consecutiveNegHours = 0;
        await processWholeRange(await listRawFallbackSlotsForRange({ start, end }));
      }
    } else {
      await processWholeRange(await listEnergySlotsForRange({ start, end }));
    }

    const tariffDetailSums = kpiTotals.tariffDetailSums;
    delete kpiTotals.tariffDetailSums;
    const kpis = finalizeAggregateSums(kpiTotals);
    kpis.fixedCompareSources = Object.values(kpis.fixedCompareSources || {})
      .map((entry) => ({ ...entry, importKwh: round2(Number(entry.importKwh || 0)) }));

    // §51 EEG (Solarspitzengesetz) Förder-Verlängerung. Jede negativ-bepreiste
    // Viertelstunde, in der die EEG-Vergütung auf 0 gekürzt wird, verlängert den
    // 20-Jahre-Anspruchszeitraum um genau diese Dauer (§51 Abs. 2 EEG 2023 i.d.F.
    // Solarspitzengesetz). Der "Verlust" ist also aufgeschoben, nicht endgültig.
    // Summe der betroffenen Slots × Slot-Dauer → Stunden; Monats-Näherung mit
    // 730,5 h/Monat (8766 h/Jahr ÷ 12). negPriceRule='none' ⇒ Anlage nicht §51-
    // betroffen ⇒ Karte blendet die Zeile aus (Frontend prüft die rule).
    const eegExtensionSlotHours = SLOT_BUCKET_SECONDS / 3600; // 0,25 h bei 15-min Slots
    const negSlotCount = Number(kpis.negPriceAffectedSlots || 0);
    const eegExtensionHours = round2(negSlotCount * eegExtensionSlotHours);
    kpis.negPriceRule = negPriceRule.rule;
    kpis.negPriceRuleDescription = negPriceRule.description || null;
    kpis.eegExtensionHours = eegExtensionHours;
    kpis.eegExtensionMonths = eegExtensionHours > 0 ? round2(eegExtensionHours / 730.5) : 0;
    // §51a-Solarspitzengesetz-Mechanik (Karte „§51 Förderverlängerung", 2026-06-14):
    //   Volllastviertelstunden = ceil(Negativ-15min × 0,5); Förderverlängerung in
    //   Monaten via gesetzlicher Monatstabelle (extensionFromVollast). Die
    //   Monatszahl ist nur über ein VOLLES Jahr sinnvoll (die VVL-Verteilung auf
    //   Monate ist stark ungleich) → nur in der Jahresansicht gesetzt.
    const vlv = vollastViertelstunden(negSlotCount);
    kpis.negPriceQuarterHourCount = negSlotCount;
    kpis.volllastViertelstunden = vlv;
    kpis.eegExtensionMonthsVlv = view === 'year' ? round2(extensionFromVollast(vlv).accruedMonths) : null;
    // Börse Ø als Bewertungsbasis für den Pot. Erlös der abgeregelten Energie
    // (Christin 2026-06-14, mehrfach präzisiert): Der Wert muss dem in der DV-
    // Karte gezeigten Börsenpreis ENTSPRECHEN — das ist der export-GEWICHTETE
    // Spotpreis (Börsenerlös ÷ exportierte kWh = was real je kWh erlöst wurde),
    // NICHT das flache Zeitmittel (das wich ab: Mai 9,75 statt 10,78). Es wird
    // über die VIEW-Periode gerechnet — identisch zur DV-Karte (die ebenfalls
    // kpis.exportRevenueEur/kpis.exportKwh nutzt) → beide Karten zeigen denselben
    // Börsenpreis. Der avgSpotPriceBasis-Hinweis steuert nur das Label.
    const weightedExpKwh = Number(kpis.exportKwh || 0);
    const weightedExpRev = Number(kpis.exportRevenueEur || 0);
    kpis.avgSpotPriceCtKwh = weightedExpKwh > 0
      ? round2((weightedExpRev / weightedExpKwh) * 100)
      : null;
    kpis.avgSpotPriceBasis = view; // 'day'|'week'|'month'|'year'|'all'
    // Getrennte Sätze: Speicher-Einspeisung vs. PV-Direkt-Einspeisung, jeweils
    // Börsenerlös ÷ bewertete kWh der Quelle (siehe AGGREGATE_SUM_FIELDS).
    kpis.exportPvRevenueEur = round2(Number(kpis.exportPvRevenueEur || 0));
    kpis.exportBatteryRevenueEur = round2(Number(kpis.exportBatteryRevenueEur || 0));
    kpis.exportPvValuedKwh = round2(Number(kpis.exportPvValuedKwh || 0));
    kpis.exportBatteryValuedKwh = round2(Number(kpis.exportBatteryValuedKwh || 0));
    kpis.exportPvCtKwh = kpis.exportPvValuedKwh > 0
      ? round2((kpis.exportPvRevenueEur / kpis.exportPvValuedKwh) * 100)
      : null;
    kpis.exportBatteryCtKwh = kpis.exportBatteryValuedKwh > 0
      ? round2((kpis.exportBatteryRevenueEur / kpis.exportBatteryValuedKwh) * 100)
      : null;
    kpis.exportSecondBatteryRevenueEur = round2(Number(kpis.exportSecondBatteryRevenueEur || 0));
    kpis.exportSecondBatteryValuedKwh = round2(Number(kpis.exportSecondBatteryValuedKwh || 0));
    kpis.exportSecondBatteryCtKwh = kpis.exportSecondBatteryValuedKwh > 0
      ? round2((kpis.exportSecondBatteryRevenueEur / kpis.exportSecondBatteryValuedKwh) * 100)
      : null;

    // DV comparison KPIs: week, month and year views (data exists from the
    // week view onward); null for day / all.
    if (view === 'week' || view === 'month' || view === 'year') {
      const hypFullFeedInEur = kpis.hypFullFeedInCtTotal != null
        ? round2(kpis.hypFullFeedInCtTotal / 100)
        : null;
      const hypSurplusFeedInEur = kpis.hypSurplusFeedInCtTotal != null
        ? round2(kpis.hypSurplusFeedInCtTotal / 100)
        : null;
      const dvRevenueEur = round2((kpis.exportRevenueEur || 0) + (kpis.marketPremiumCtTotal ? round2(kpis.marketPremiumCtTotal / 100) : 0));
      const dvExcessEur = hypSurplusFeedInEur != null
        ? round2(dvRevenueEur - hypSurplusFeedInEur)
        : null;

      const dvCostMonthlyEurVal = Number(pricingConfig?.dvCostMonthlyEur);
      let dvCostEur = null;
      if (Number.isFinite(dvCostMonthlyEurVal)) {
        if (view === 'month') {
          dvCostEur = round2(dvCostMonthlyEurVal);
        } else if (view === 'week') {
          // The DV provider fee is billed monthly — for the week view we
          // prorate it per day: daily rate = monthly fee / days in that
          // day's month, summed over the week's days up to (and including)
          // today. A fully elapsed week → 7 daily rates; the current week
          // → only the days already elapsed; a cross-month week uses each
          // day's own month length.
          const today = currentBerlinDate();
          let cost = 0;
          let cursor = range.startDate;
          while (cursor < range.endDateExclusive && cursor <= today) {
            const p = parseDateOnly(cursor);
            const daysInMonth = new Date(Date.UTC(p.year, p.month, 0)).getUTCDate();
            cost += dvCostMonthlyEurVal / daysInMonth;
            cursor = addDays(cursor, 1);
          }
          dvCostEur = round2(cost);
        } else {
          // Year view: count distinct months with export > 0
          const activeMonths = activeExportMonths.size > 0 ? activeExportMonths.size : 1;
          dvCostEur = round2(dvCostMonthlyEurVal * activeMonths);
        }
      }

      const dvNetAdvantageEur = dvExcessEur != null && dvCostEur != null
        ? round2(dvExcessEur - dvCostEur)
        : null;

      const dvExportKwh = Number(kpis.exportKwh || 0);
      const dvRevenueCtKwh = dvExportKwh > 0
        ? round2((dvRevenueEur / dvExportKwh) * 100)
        : null;

      Object.assign(kpis, {
        dvRevenueEur,
        dvRevenueCtKwh,
        hypFullFeedInEur,
        hypSurplusFeedInEur,
        dvExcessEur,
        dvCostEur,
        dvNetAdvantageEur,
        awFullCtKwh: awFullCtKwh ?? null,
        awPartialCtKwh: weightedApplicableValueCtKwh ?? null,
        // Effective EEG-Vergütung rate (AW − Pauschalabzug §50e) — the
        // actual ct/kWh multiplied per slot. Useful for the UI to show
        // "1.640 kWh × 7,56 ct/kWh = 124 €" instead of just the Euro total.
        hypFullFeedInCtKwh: evFullCtKwh ?? null,
        hypSurplusFeedInCtKwh: evPartialCtKwh ?? null
        // kWh-basis fields (negPriceEligiblePvKwh / negPriceEligibleExportKwh)
        // are already aggregated into kpis by the reducer above, no need to
        // re-assign here — they come through via the kpis surface.
      });
    } else {
      Object.assign(kpis, {
        dvRevenueEur: null,
        dvRevenueCtKwh: null,
        hypFullFeedInEur: null,
        hypSurplusFeedInEur: null,
        dvExcessEur: null,
        dvCostEur: null,
        dvNetAdvantageEur: null,
        awFullCtKwh: null,
        awPartialCtKwh: null,
        hypFullFeedInCtKwh: null,
        hypSurplusFeedInCtKwh: null
      });
    }

    const capacityAppliedKpis = applyPvFullLoadHours({
      kpis,
      pricingConfig
    });
    // Akku-Ausbaustufen: Zeilen UND Summe entstehen aus derselben slot-genauen
    // Akkumulation. Die frühere Summe (Gesamtentladung ÷ heutige Kapazität) war
    // über einen Ausbau hinweg falsch und stimmte nicht mit der Summe ihrer
    // eigenen Zeilen überein.
    // Yield between the per-slot map, the row roll-up and the premium pass —
    // the three long synchronous stretches (see yieldToEventLoop).
    await yieldToEventLoop();
    const baseRows = rowsAcc.finish({ excludeEstimated });
    await yieldToEventLoop();
    const rowsWithCycles = baseRows.filter((row) => row.cycles != null);
    capacityAppliedKpis.cycles = rowsWithCycles.length
      ? Math.round(rowsWithCycles.reduce((sum, row) => sum + Number(row.cycles || 0), 0) * 100) / 100
      : null;
    // Der KPI-Kachel-Wert bleibt die HEUTE gültige Nennkapazität — er
    // beschriftet den Akku, nicht den Zeitraum.
    capacityAppliedKpis.batteryNominalCapacityKwh = batteryNominalCapacityKwh();
    const solarApplied = applySolarMarketValues({
      rows: baseRows,
      view,
      date,
      kpis: capacityAppliedKpis,
      meta: {
        selectedDate: date,
        currentDate: getCurrentDate(),
        unresolved: {
          missingImportPriceSlots,
          missingMarketPriceSlots,
          incompleteSlots,
          estimatedSlots,
          slotCount
        }
      },
      solarMarketValues: solarMarketValueSummary
    });
    const solarMeta = {
      ...solarApplied.meta,
      solarMarketValueMonthlyCtKwhByMonth: solarMarketValueSummary?.monthlyCtKwhByMonth || {},
      solarMarketValueAnnualCtKwhByYear: solarMarketValueSummary?.annualCtKwhByYear || {}
    };
    const annualPremiumApplied = applyAnnualMarketPremium({
      view,
      slots,
      kpis: solarApplied.kpis,
      meta: solarMeta,
      pricingConfig,
      applicableValueSummary
    });
    const periodPremiumApplied = applyPeriodPremiumDisplay({
      view,
      date,
      slots,
      kpis: annualPremiumApplied.kpis,
      meta: annualPremiumApplied.meta,
      pricingConfig,
      weightedApplicableValueCtKwh
    });

    // Gemeinsame Marktprämie (M34, C5): ersetzt die Werte der beiden Funktionen oben für alle Anzeigen.
    if (view !== 'day') {
      const selectedYear = parseDateOnly(startOfYear(date))?.year;
      // „Alle“ beginnt künstlich 2015: nur Jahre mit Daten laden, nicht elf leere (Codex 36811eee).
      const rangeMonths = view === 'all' ? [] : monthsOfRange(range);
      const years = new Set([...eligibleExportKwhByMonth(slots).keys(), ...rangeMonths].map((m) => Number(m.slice(0, 4))));
      const summaries = [{ ...(await Promise.resolve(solarMarketValueSummary).catch(() => null) || {}), year: selectedYear }];
      for (const y of [...years].sort()) {
        if (y === selectedYear || typeof loadSolarMarketValues !== 'function') continue;
        try { summaries.push({ ...((await loadSolarMarketValues(y)) || {}), year: y }); } catch { /* Jahr ohne Werte */ }
      }
      const marketValues = mergeMarketValueSummaries(summaries);
      applyMarketPremiumResult({
        view,
        kpis: periodPremiumApplied.kpis,
        meta: periodPremiumApplied.meta,
        rows: solarApplied.rows,
        slots,
        range,
        mode: resolveMarketValueMode(pricingConfig),
        applicableValue: weightedApplicableValue,
        marketValues
      });
    }

    // DV-Recompute: dvRevenueEur wurde weiter oben mit der Slot-Summe
    // marketPremiumCtTotal berechnet, BEVOR applyAnnualMarketPremium die
    // Jahres-Fallback-Prämie hochzieht (für Monate ohne konfigurierten
    // Monatsmarktwert). Spalte 1 der DV-Karte zeigt aber den finalen
    // marketPremiumEur. Damit beide Spalten sich gegenseitig erklären,
    // recompute dvRevenueEur/-CtKwh/-Excess/-NetAdvantage hier mit dem
    // finalen marketPremiumEur.
    if (view === 'week' || view === 'month' || view === 'year' || view === 'all') {
      const finalK = periodPremiumApplied.kpis;
      const finalMarketPremiumEur = Number(finalK.marketPremiumEur || 0);
      const dvExportKwh = Number(finalK.exportKwh || 0);
      const dvRevenueEur = round2(Number(finalK.exportRevenueEur || 0) + finalMarketPremiumEur);
      const dvRevenueCtKwh = dvExportKwh > 0 ? round2((dvRevenueEur / dvExportKwh) * 100) : null;
      const dvExcessEur = finalK.hypSurplusFeedInEur != null
        ? round2(dvRevenueEur - Number(finalK.hypSurplusFeedInEur))
        : null;
      const dvNetAdvantageEur = dvExcessEur != null && finalK.dvCostEur != null
        ? round2(dvExcessEur - Number(finalK.dvCostEur))
        : null;
      Object.assign(finalK, { dvRevenueEur, dvRevenueCtKwh, dvExcessEur, dvNetAdvantageEur });
    }
    // Abregelungs-Schaetzung: erwartete vs. tatsaechliche PV-Erzeugung.
    // Schreibt expectedPvKwh / curtailedPvKwh ins finalK direkt (statt eines
    // neuen kpis-Spreads, weil periodPremiumApplied.kpis bereits die Quelle ist).
    const curtailKpis = await applyCurtailmentEstimate({
      view,
      range,
      kpis: periodPremiumApplied.kpis,
      pricingConfig,
      curtailmentService: getCurtailmentService(),
      sections: curtailSections,
      cache: typeof store.getHistoryCacheEntries === 'function' && typeof store.putHistoryCacheEntry === 'function'
        ? { get: (prefix) => store.getHistoryCacheEntries(prefix), put: (key, fp, payload) => store.putHistoryCacheEntry(key, fp, payload) }
        : null
    });
    if (curtailKpis.expectedPvKwh != null || curtailKpis.curtailedPvKwh != null) {
      Object.assign(periodPremiumApplied.kpis, {
        expectedPvKwh: curtailKpis.expectedPvKwh,
        curtailedPvKwh: curtailKpis.curtailedPvKwh,
        curtailmentSource: curtailKpis.curtailmentSource ?? null
      });
    }

    // SoC-Randkorrektur (Christin 2026-06-14): Akku-/Gesamt-Verlust = geladen −
    // entladen vergleicht ZWEI Energieflüsse über ein festes Fenster, ignoriert
    // aber den SoC-Übertrag an den Rändern (abends voll aus dem Vormonat / Akku
    // mit in den Folgemonat). batteryStoredDeltaKwh = (SoC_Ende − SoC_Start) ×
    // Kapazität; das Frontend zieht es von Akku- UND Gesamtverlust ab und
    // korrigiert den Wirkungsgrad. Kein SoC (z.B. vor 2026-03-26) ⇒ Feld fehlt ⇒
    // unkorrigiert wie bisher.
    try {
      const cap = batteryNominalCapacityKwh();
      if (cap != null && typeof store.getSeriesBoundaryValues === 'function'
          && range?.startDate && range?.endDateExclusive) {
        const soc = await store.getSeriesBoundaryValues({
          seriesKey: 'battery_soc_pct',
          start: localDateTimeToUtcIso(range.startDate, 0, 0),
          end: localDateTimeToUtcIso(range.endDateExclusive, 0, 0)
        });
        if (soc.startValue != null && soc.endValue != null) {
          Object.assign(periodPremiumApplied.kpis, {
            batterySocStartPct: round2(soc.startValue),
            batterySocEndPct: round2(soc.endValue),
            batteryStoredDeltaKwh: round2(((soc.endValue - soc.startValue) / 100) * cap)
          });
        }
      }
    } catch {
      // no SoC series for this window -> leave KPIs uncorrected (legacy behaviour)
    }
    // Akku der zweiten GX-Anlage (Codex Runde 4, 21.10.2026): er ist aus dem
    // Hausverbrauch herausgerechnet, sein Ladestand-Übertrag muss deshalb in den
    // GESAMTverlust (nicht in den Akku-Verlust der Hauptanlage).
    try {
      const cap2 = Number(getSecondBatteryCapacityKwh());
      if (Number.isFinite(cap2) && cap2 > 0 && typeof store.getSeriesBoundaryValues === 'function'
          && range?.startDate && range?.endDateExclusive) {
        const soc2 = await store.getSeriesBoundaryValues({
          seriesKey: 'second_battery_soc_pct',
          start: localDateTimeToUtcIso(range.startDate, 0, 0),
          end: localDateTimeToUtcIso(range.endDateExclusive, 0, 0)
        });
        if (soc2?.startValue != null && soc2?.endValue != null) {
          // Nur die lokalen Abschnitte (Review 25.10.2026): in VRM-Slots ist
          // Akku 2 schon im Verbrauch enthalten. Summiert wird je lokalem
          // Abschnitt (zwischen den VRM-Abschnitten) erster bis letzter
          // Ladestand darin; die Aenderung ueber einen VRM-Abschnitt hinweg
          // faellt heraus. Abschnitte ohne Ladestand zaehlen 0 — nie doppelt.
          let localDeltaPct = soc2.endValue - soc2.startValue;
          if (secondBatteryVrmRuns.length > 0) {
            if (secondBatteryVrmRuns.length <= MAX_SECOND_BATTERY_VRM_RUNS) {
              const windowStartMs = new Date(localDateTimeToUtcIso(range.startDate, 0, 0)).getTime();
              const windowEndMs = new Date(localDateTimeToUtcIso(range.endDateExclusive, 0, 0)).getTime();
              const localPieces = [];
              let cursorMs = windowStartMs;
              for (const run of secondBatteryVrmRuns) {
                if (run.startMs > cursorMs) localPieces.push([cursorMs, Math.min(run.startMs, windowEndMs)]);
                cursorMs = Math.max(cursorMs, run.endMs);
              }
              if (cursorMs < windowEndMs) localPieces.push([cursorMs, windowEndMs]);
              localDeltaPct = 0;
              for (const [fromMs, toMs] of localPieces) {
                if (!(toMs > fromMs)) continue;
                const piece = await store.getSeriesBoundaryValues({
                  seriesKey: 'second_battery_soc_pct',
                  start: new Date(fromMs).toISOString(),
                  end: new Date(toMs).toISOString()
                });
                if (piece?.startValue != null && piece?.endValue != null) localDeltaPct += piece.endValue - piece.startValue;
              }
            } else {
              // Sehr zersplittert: nach Anteil der lokalen Slots.
              localDeltaPct *= slotCount > 0 ? Math.max(0, slotCount - secondBatteryVrmSlots) / slotCount : 0;
            }
          }
          Object.assign(periodPremiumApplied.kpis, {
            secondBatterySocStartPct: round2(soc2.startValue),
            secondBatterySocEndPct: round2(soc2.endValue),
            secondBatteryStoredDeltaKwh: round2((localDeltaPct / 100) * cap2)
          });
        }
      }
    } catch {
      // keine Akku-2-Ladestände für das Fenster → unkorrigiert
    }
    // Dynamischer Tarif (Christin 23.11.2026): Ø-Bezugspreis, Formel je Tarif
    // und Modul-3-Fenster, Festpreis-Vergleich, Grundgebühr, Eigenverbrauch
    // bewertet. Nach dem Ladestand-Block, weil das Akku-Ergebnis ΔSoC braucht.
    const finalKpis = periodPremiumApplied.kpis;
    const storedDeltas = [finalKpis.batteryStoredDeltaKwh, finalKpis.secondBatteryStoredDeltaKwh]
      .filter((value) => Number.isFinite(Number(value)) && value != null);
    // T12: Speicherweg mit Wandlung (Tagesjob). Ein Fehler hier kostet nur den
    // Systemwirkungsgrad, nie die Karte.
    let storage = null;
    if (typeof getStorageEfficiency === 'function' && range?.startDate && range?.endDateExclusive) {
      try {
        const optimizerCfg = getOptimizerConfig() || {};
        const capacityKwhForDay = (day) => {
          const wh = resolveBatteryCapacityWhForDate(optimizerCfg.batteryStages, day, optimizerCfg.batteryCapacityWh);
          return Number.isFinite(wh) && wh > 0 ? wh / 1000 : null;
        };
        const loaded = await getStorageEfficiency({ from: range.startDate, toExclusive: range.endDateExclusive, capacityKwhForDay });
        if (loaded) {
          storage = {
            ...loaded,
            secondBattery: Number(finalKpis.secondBatteryChargeKwh || 0) > 0 || Number(finalKpis.secondBatteryDischargeKwh || 0) > 0
          };
        }
      } catch {
        storage = null;
      }
    }
    const tariffFits = finalizeTariffFits(tariffDetailSums, { excludeEstimated });
    finalKpis.tariff = {
      ...finalizeTariffRow(tariffDetailSums, { excludeEstimated }),
      validFrom: tariffValidFrom,
      fits: tariffFits.fits,
      overallFit: tariffFits.overall,
      spotP10CtKwh: tariffFits.spotP10CtKwh,
      spotP90CtKwh: tariffFits.spotP90CtKwh,
      selfUse: finalizeSelfUse(tariffDetailSums.selfUse, {
        storedDeltaKwh: storedDeltas.length ? storedDeltas.reduce((sum, value) => sum + Number(value), 0) : null,
        storage
      })
    };
    let tariffMonthRows = null;
    if (view === 'year') {
      tariffMonthRows = baseRows.map((row) => ({ key: row.key, ...row.tariff }));
    } else if (view === 'all') {
      tariffMonthRows = Object.keys(tariffMonthSums || {}).sort()
        .map((key) => ({ key, ...finalizeTariffRow(tariffMonthSums[key], { excludeEstimated }) }));
    }

    // T-LICENSE-KWP-GATING Increment 3: PV-KPI-Summen auf die lizenzierte kWp
    // kappen (Pro-Tier-Enforcement). Als LETZTER Schritt auf das finale
    // kpis-Objekt, damit kein nachgelagerter Spread den Deckel überschreibt.
    // Trifft NUR die Erzeugungs-Summen (pvKwh/pvAcKwh/solar*Kwh) — Ökonomie,
    // exportKwh/importKwh, Akku-/Netz-/Share-Felder und die Roh-Slots/Charts
    // bleiben echt (Christin #6). No-op ohne Pro-max_kwp / für ehrliche Anlagen.
    capPvKpisForDisplay(slots, periodPremiumApplied.kpis, getCapKwp(), SLOT_BUCKET_SECONDS / 3600);

    const rows = solarApplied.rows;
    const charts = view === 'day'
      ? buildDayCharts(slots)
      : buildPeriodCharts(rows);

    return {
      view,
      date,
      range: {
        startDate: range.startDate,
        endDateExclusive: range.endDateExclusive,
        start,
        end
      },
      kpis: periodPremiumApplied.kpis,
      // 15-min-Daten nur in der Tagesansicht (oder auf ausdrücklichen Wunsch,
      // ?slots=1): die Woche-/Monatsansicht der Oberfläche liest nur kpis/rows/
      // charts. Ein Monat mit allen Slots war 7,5 MB JSON — auf schwacher
      // Hardware Sekunden fürs Serialisieren, im Browser fürs Einlesen.
      // Die PV-/Negativpreis-Heatmap hat ihren eigenen Endpunkt (viz/heatmap).
      series: (view === 'day' || includeSlots) ? buildSummarySeries(view, slots) : buildSummarySeries('year', []),
      charts,
      rows,
      slots: (view === 'day' || (includeSlots && view !== 'year' && view !== 'all')) ? slots : [],
      // Monatsvergleich dynamischer Tarif (Jahr: Monate des Jahres, Alle: alle Monate).
      ...(tariffMonthRows ? { tariffMonthRows } : {}),
      // Nur für /api/history/tariff-scatter (nicht in der Zusammenfassung).
      ...(includeTariffScatter ? {
        tariffScatter: {
          excludeEstimated,
          bins: buildScatterBins(tariffFits.binList),
          ...(view === 'week' || view === 'month' || view === 'day'
            ? buildScatterPoints(slots, { excludeEstimated })
            : { points: null, thinned: false }),
          fits: tariffFits.fits,
          overallFit: tariffFits.overall,
          spotP10CtKwh: tariffFits.spotP10CtKwh,
          spotP90CtKwh: tariffFits.spotP90CtKwh
        }
      } : {}),
      meta: {
        ...periodPremiumApplied.meta,
        sourceSummary,
        // Warum AW bzw. Volleinspeisung fehlen (Anzeige statt „0,00 €“, M34).
        applicableValue: {
          status: weightedApplicableValue.status,
          missingMonths: weightedApplicableValue.missingMonths,
          fullFeedStatus: awFullCtKwh != null ? 'ok' : automaticApplicableValue.status,
          fullFeedMissingMonths: awFullCtKwh != null ? [] : automaticApplicableValue.missingMonths
        }
      }
    };
  }

  // ── MiSpeL-Übersicht (Christin 2026-10-18) ──────────────────────────────────
  // Pauschaloption je (Rumpf-)Jahr aus den gemessenen Viertelstunden, bei der
  // Abgrenzungsoption zusätzlich Formelsatz A1 je Monat. Rechenkern:
  // services/mispel/mispel-calc.js. Geladen wird Monat für Monat wie bei der
  // Jahresansicht, damit der Speicher nicht mit dem Zeitraum wächst.
  // §51 EEG je Anlage wie in getSummary(): bei Stundenregeln zählt die Folge
  // negativer Stunden (in zeitlicher Reihenfolge, über Monatsgrenzen hinweg;
  // je Abrechnungszeitraum beginnt sie neu).
  function mispelNegPriceRule() {
    const plants = getPricingConfig()?.pvPlants;
    const dates = (Array.isArray(plants) ? plants : []).map((p) => (typeof p?.commissionedAt === 'string' ? p.commissionedAt : '')).filter(Boolean).sort();
    return getEegNegativePriceRule({ commissionedAt: dates[0], kwp: summarizePremiumCapacity(plants) });
  }

  function markAwZero(slots, rule, streak) {
    if (rule.rule === 'none') { for (const s of slots) s.awZero = false; return; }
    if (rule.rule === '15min') {
      for (const s of slots) s.awZero = Number.isFinite(Number(s.priceCtKwh)) && s.priceCtKwh !== null && Number(s.priceCtKwh) < 0;
      return;
    }
    const byHour = new Map();
    for (const s of slots) {
      const key = String(s.ts).slice(0, 13);
      if (!byHour.has(key)) byHour.set(key, []);
      byHour.get(key).push(s);
    }
    for (const key of [...byHour.keys()].sort()) {
      const prices = byHour.get(key).map((s) => s.priceCtKwh).filter((p) => p !== null && Number.isFinite(Number(p)));
      const neg = prices.length > 0 && prices.reduce((a, b) => a + Number(b), 0) / prices.length < 0;
      streak.hours = neg ? streak.hours + 1 : 0;
      const affected = isNegativePriceSlotAffected({ rule: rule.rule, consecutiveNegativeHours: streak.hours, year: Number(key.slice(0, 4)), tiers: rule.tiers });
      for (const s of byHour.get(key)) s.awZero = affected;
    }
  }

  async function loadMispelSlots(von, bisInclusive, today) {
    const out = [];
    const negRule = mispelNegPriceRule();
    const streak = { hours: 0 };
    let cursor = von;
    const last = bisInclusive < today ? bisInclusive : today;
    while (cursor <= last) {
      const monthEnd = addDays(startOfMonth(addDays(startOfMonth(cursor), 32)), -1);
      const chunkEnd = monthEnd < last ? monthEnd : last;
      const start = localDateTimeToUtcIso(cursor, 0, 0);
      const end = localDateTimeToUtcIso(addDays(chunkEnd, 1), 0, 0);
      const [energy, prices] = await Promise.all([
        listEnergySlotsForRange({ start, end }),
        typeof store.listPriceSlots === 'function' ? store.listPriceSlots({ start, end }) : []
      ]);
      const priceByTs = new Map((prices || []).map((row) => [bucketTimestamp(row.ts), row.priceCtKwh]));
      const chunk = [];
      for (const slot of [...(energy || [])].sort((a, b) => String(a.ts).localeCompare(String(b.ts)))) {
        const ts = bucketTimestamp(slot.ts);
        chunk.push({
          ts,
          month: localMonthString(slot.ts),
          importKwh: slot.importKwh, exportKwh: slot.exportKwh,
          batteryChargeKwh: slot.batteryChargeKwh, batteryDischargeKwh: slot.batteryDischargeKwh,
          priceCtKwh: priceByTs.has(ts) ? priceByTs.get(ts) : (slot.priceCtKwh ?? null)
        });
      }
      markAwZero(chunk, negRule, streak);
      out.push(...chunk);
      await yieldToEventLoop();
      cursor = addDays(chunkEnd, 1);
    }
    return out;
  }

  function mispelKwp(mispel) {
    const own = Number(mispel?.pvKwp);
    if (Number.isFinite(own) && own > 0) return own;
    const fc = Number(getForecastConfig()?.pv?.totalKwp);
    if (Number.isFinite(fc) && fc > 0) return fc;
    const plants = getPricingConfig()?.pvPlants;
    // Nur feste Anlagen: Eine Verknüpfung allein ändert die MiSpeL-Größe nicht (Entwurf 14.2).
    const sum = controlPlantsKwp(Array.isArray(plants) ? plants.filter((p) => p?.kwpSource !== 'plant') : []);
    return sum > 0 ? sum : null;
  }

  async function getMispelOverview({ year }) {
    const opt = getOptimizerConfig() || {};
    const mispel = opt.mispel || {};
    const mode = mispel.mode === 'pauschal' || mispel.mode === 'abgrenzung' ? mispel.mode : 'none';
    const changes = Array.isArray(mispel.changes) ? mispel.changes : [];
    const kwp = mispelKwp(mispel);
    const today = getCurrentDate();
    const storageKwhAt = (date) => {
      const own = Number(mispel.storageKwh);
      if (Number.isFinite(own) && own > 0) return own;
      const wh = resolveBatteryCapacityWhForDate(opt.batteryStages, date, opt.batteryCapacityWh);
      return Number.isFinite(wh) && wh > 0 ? wh / 1000 : null;
    };
    const base = { ok: true, festlegung: FESTLEGUNG, mode, year, startDate: mispel.startDate || null, kwp, changes };
    if (mode === 'none') return { ...base, perioden: [] };
    const hinweise = [];
    if (!kwp) hinweise.push('PV-Leistung (kWp) fehlt — unter Einstellungen → Netz → MiSpeL eintragen.');
    if (!mispel.startDate) hinweise.push('Kein Startdatum der Option eingetragen — gerechnet wird ab dem 01.01.');
    const perioden = [];
    const yearSlots = [];
    for (const period of periodsForYear(year, { startDate: mispel.startDate, changes })) {
      const plant = plantForPeriod(period, { kwp, storageKwhAt, changes });
      const grenzen = plant.kwp ? pauschalLimits({ ...plant, ...period }) : null;
      const slots = period.von <= today ? await loadMispelSlots(period.von, period.bis, today) : [];
      if (mode === 'abgrenzung') yearSlots.push(...slots);
      const sums = sumPauschalSlots(slots);
      perioden.push({
        von: period.von, bis: period.bis, tr: period.tr, trs: period.trs, rumpf: period.rumpf,
        change: period.change, plant, grenzen,
        werte: grenzen ? pauschalYearEnd(grenzen, sums) : null,
        slots: sums.slots, ohnePreis: sums.ohnePreis,
        laufend: period.von <= today && today <= period.bis,
        zukunft: period.von > today
      });
    }
    if (perioden.some((p) => p.grenzen && !p.grenzen.anwendbar)) {
      hinweise.push('Über 30 kWp gibt es die Pauschaloption nicht — die Werte dienen nur zum Vergleich.');
    }
    const result = { ...base, perioden, hinweise };
    if (mode === 'abgrenzung') result.abgrenzung = abgrenzungMonths(yearSlots);
    return result;
  }

  return {
    getSummary,
    getMispelOverview
  };
}

const TARIFF_SCATTER_VIEWS = new Set(['week', 'month', 'year', 'all']);

// ?estimated=include|exclude (leer = include); sonst null → 400.
function parseEstimatedParam(value) {
  if (value == null || value === '') return 'include';
  const text = String(value);
  return text === 'include' || text === 'exclude' ? text : null;
}

export function createHistoryApiHandlers({
  historyRuntime,
  historyImportManager,
  telemetryEnabled,
  defaultBzn = 'DE-LU',
  appVersion = null,
  getSolarMarketValueSummary = null
}) {
  // Marktwerte für getSummary — für Zusammenfassung, Tarif-Streuung und Export GLEICH. Sie gehen in den
  // Prüfwert der Monatsablage ein: Fehlten sie bei der Streuung (bis 05.12.2026), passten die Prüfwerte nie
  // zur Zusammenfassung — beide rechneten jedes Mal alle Monate neu und überschrieben sich die Ablage
  // (.60: Streuung Jahr 7 s warm, Jahresansicht danach 67 s).
  async function marketValueArgs(view, date) {
    let solarMarketValues = null;
    if (view !== 'day' && typeof getSolarMarketValueSummary === 'function') {
      try {
        solarMarketValues = await getSolarMarketValueSummary({
          year: parseDateOnly(startOfYear(date))?.year
        });
      } catch (_error) {
        solarMarketValues = null;
      }
    }
    const loadSolarMarketValues = typeof getSolarMarketValueSummary === 'function' ? (year) => getSolarMarketValueSummary({ year }) : null;
    return { solarMarketValues, loadSolarMarketValues };
  }
  return {
    async getMispel(query = {}) {
      if (!telemetryEnabled || !historyRuntime) {
        return { status: 503, body: { ok: false, error: 'internal telemetry store disabled' } };
      }
      const year = Number(query.year);
      if (!Number.isInteger(year) || year < 2026 || year > 2100) {
        return { status: 400, body: { ok: false, error: 'year must be an integer from 2026' } };
      }
      return { status: 200, body: await historyRuntime.getMispelOverview({ year }) };
    },
    async getSummary(query = {}) {
      if (!telemetryEnabled || !historyRuntime) {
        return { status: 503, body: { ok: false, error: 'internal telemetry store disabled' } };
      }
      const view = String(query.view || 'day');
      const date = String(query.date || '');
      if (!SUPPORTED_VIEWS.has(view)) {
        return { status: 400, body: { ok: false, error: 'view must be one of day, week, month, year, all' } };
      }
      if (!isDateOnly(date)) {
        return { status: 400, body: { ok: false, error: 'date must use YYYY-MM-DD' } };
      }
      const includeSlots = query.slots === true || query.slots === '1' || query.slots === 'true';
      const estimated = parseEstimatedParam(query.estimated);
      if (!estimated) {
        return { status: 400, body: { ok: false, error: 'estimated must be include or exclude' } };
      }
      let summary = await historyRuntime.getSummary({ view, date, includeSlots, estimated, ...(await marketValueArgs(view, date)) });
      // Schlanke Antwort (?lean=1, Handy-App): Kennzahlen, Diagramm-Reihen und
      // Perioden-Zeilen, aber nicht dieselben Viertelstunden noch einmal als
      // slots/series/rows. Ein Tag wog sonst über 550 KB und stieß an die
      // Rahmengrenze der Handy-Verbindung (rund 750 KiB JSON).
      const lean = query.lean === true || query.lean === '1' || query.lean === 'true';
      if (lean) {
        // Kopie — das Ergebnis der Laufzeit kann aus einem Zwischenspeicher stammen.
        summary = {
          ...summary,
          slots: [],
          series: { financial: [], energy: [], prices: [] },
          rows: view === 'day' ? [] : summary.rows
        };
      }
      return {
        status: 200,
        body: {
          ...summary,
          app: appVersion
        }
      };
    },
    // Streudiagramm „Endpreis gegen Börse“ (Christin 23.11.2026): Klassen je
    // 1 ct Börse, in Woche/Monat zusätzlich Rohpunkte (≤ 3000), Formel je Tarif
    // und Modul-3-Fenster. Eigene Route, damit die Zusammenfassung nicht wächst;
    // Woche/Monat/Jahr/Alle wie die Zusammenfassung (Pro-Gate in routes-api.js).
    async getTariffScatter(query = {}) {
      if (!telemetryEnabled || !historyRuntime) {
        return { status: 503, body: { ok: false, error: 'internal telemetry store disabled' } };
      }
      const view = String(query.view || 'month');
      const date = String(query.date || '');
      if (!TARIFF_SCATTER_VIEWS.has(view)) {
        return { status: 400, body: { ok: false, error: 'view must be one of week, month, year, all' } };
      }
      if (!isDateOnly(date)) {
        return { status: 400, body: { ok: false, error: 'date must use YYYY-MM-DD' } };
      }
      const estimated = parseEstimatedParam(query.estimated);
      if (!estimated) {
        return { status: 400, body: { ok: false, error: 'estimated must be include or exclude' } };
      }
      const summary = await historyRuntime.getSummary({ view, date, estimated, includeTariffScatter: true, ...(await marketValueArgs(view, date)) });
      return {
        status: 200,
        body: {
          ok: true,
          view,
          date,
          range: summary.range,
          validFrom: summary.kpis?.tariff?.validFrom ?? null,
          estimatedSlots: summary.kpis?.tariff?.estimatedSlots ?? 0,
          estimatedSharePct: summary.kpis?.tariff?.estimatedSharePct ?? null,
          ...summary.tariffScatter,
          app: appVersion
        }
      };
    },
    async getExportCsv(query = {}) {
      if (!telemetryEnabled || !historyRuntime) {
        return { status: 503, body: { ok: false, error: 'internal telemetry store disabled' } };
      }
      const view = String(query.view || 'day');
      const date = String(query.date || '');
      if (!SUPPORTED_VIEWS.has(view)) {
        return { status: 400, body: { ok: false, error: 'view must be one of day, week, month, year, all' } };
      }
      if (!isDateOnly(date)) {
        return { status: 400, body: { ok: false, error: 'date must use YYYY-MM-DD' } };
      }
      const summary = await historyRuntime.getSummary({ view, date, ...(await marketValueArgs(view, date)) });
      const rows = Array.isArray(summary?.rows) ? summary.rows : [];
      const includeSolar = view === 'year';
      // German Excel: semicolon separator + UTF-8 BOM. Use comma decimals.
      const fmtNumber = (v) => Number.isFinite(Number(v)) ? Number(v).toFixed(4).replace('.', ',') : '';
      const csvCell = (v) => {
        const s = v == null ? '' : String(v);
        return /[;\n"]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
      };
      const headers = [
        'Periode', 'Import_kWh', 'Verbrauch_kWh', 'PV_erzeugt_kWh', 'PV_AC_kWh',
        'PV_direkt_kWh', 'PV_zu_Akku_kWh', 'PV_zu_Netz_kWh',
        'Netz_direkt_kWh', 'Netz_zu_Akku_kWh', 'Akku_direkt_kWh', 'Akku_zu_Netz_kWh',
        'Akku_geladen_kWh', 'Akku_entladen_kWh', 'Akku_Zyklen',
        'Eigenverbrauch_kWh', 'Eigenverbrauch_Netz_kWh', 'Eigenverbrauch_PV_kWh', 'Eigenverbrauch_Akku_kWh',
        'Export_kWh',
        'Netzkosten_EUR', 'PV_Kosten_EUR', 'Akku_Kosten_EUR', 'Vermiedener_Bezug_EUR',
        'Erloes_Einspeisung_EUR', 'Kosten_EUR', 'Netto_EUR', 'Brutto_Erloes_EUR'
      ];
      if (includeSolar) headers.push('Marktwert_Solar_ct_kWh', 'Solar_Ausgleich_EUR');
      // Akku der zweiten GX-Anlage (21.10.2026): eigene Spalten, aber nur wenn
      // der Zeitraum Werte hat — ohne zweite Anlage bleibt die Datei, wie sie war.
      const secondBatteryCols = [
        ['Akku2_PV_zu_Akku_kWh', 'secondSolarToBatteryKwh'], ['Akku2_Netz_zu_Akku_kWh', 'secondGridToBatteryKwh'],
        ['Akku2_direkt_kWh', 'secondBatteryDirectUseKwh'], ['Akku2_zu_Netz_kWh', 'secondBatteryToGridKwh'],
        ['Akku2_geladen_kWh', 'secondBatteryChargeKwh'], ['Akku2_entladen_kWh', 'secondBatteryDischargeKwh'],
        ['Akku1_zu_Akku2_kWh', 'batteryToSecondBatteryKwh'], ['Akku2_zu_Akku1_kWh', 'secondBatteryToBatteryKwh'],
        ['Eigenverbrauch_Akku2_kWh', 'secondBatteryShareKwh'], ['Erloes_Akku2_EUR', 'exportSecondBatteryRevenueEur']
      ];
      const includeSecondBattery = rows.some((row) => secondBatteryCols.some(([, key]) => Number(row?.[key] || 0) !== 0));
      if (includeSecondBattery) headers.push(...secondBatteryCols.map(([header]) => header));
      headers.push('estimatedSlots', 'incompleteSlots', 'sourceKind');
      const lines = [headers.map(csvCell).join(';')];
      for (const row of rows) {
        const cost = Number(row.gridCostEur ?? row.importCostEur ?? 0)
          + Number(row.pvCostEur || 0) + Number(row.batteryCostEur || 0);
        const net = Number(row.exportRevenueEur || 0) - cost;
        const cells = [
          row.label || row.key || '',
          fmtNumber(row.importKwh), fmtNumber(row.loadKwh), fmtNumber(row.pvKwh), fmtNumber(row.pvAcKwh),
          fmtNumber(row.solarDirectUseKwh), fmtNumber(row.solarToBatteryKwh), fmtNumber(row.solarToGridKwh),
          fmtNumber(row.gridDirectUseKwh), fmtNumber(row.gridToBatteryKwh),
          fmtNumber(row.batteryDirectUseKwh), fmtNumber(row.batteryToGridKwh),
          fmtNumber(row.batteryChargeKwh), fmtNumber(row.batteryDischargeKwh), fmtNumber(row.cycles),
          fmtNumber(row.selfConsumptionKwh), fmtNumber(row.gridShareKwh),
          fmtNumber(row.pvShareKwh), fmtNumber(row.batteryShareKwh),
          fmtNumber(row.exportKwh),
          fmtNumber(row.gridCostEur ?? row.importCostEur), fmtNumber(row.pvCostEur), fmtNumber(row.batteryCostEur),
          fmtNumber(row.avoidedImportGrossEur),
          fmtNumber(row.exportRevenueEur), fmtNumber(cost), fmtNumber(net), fmtNumber(row.grossReturnEur)
        ];
        if (includeSolar) {
          cells.push(fmtNumber(row.solarMarketValueCtKwh), fmtNumber(row.solarCompensationEur));
        }
        if (includeSecondBattery) cells.push(...secondBatteryCols.map(([, key]) => fmtNumber(row[key])));
        cells.push(
          String(row.estimatedSlots ?? ''),
          String(row.incompleteSlots ?? ''),
          row.sourceKind || ''
        );
        lines.push(cells.map(csvCell).join(';'));
      }
      const bom = '﻿';
      const csv = bom + lines.join('\r\n') + '\r\n';
      const filename = `dvhub-history-${view}-${date}.csv`;
      return {
        status: 200,
        headers: {
          'content-type': 'text/csv; charset=utf-8',
          'content-disposition': `attachment; filename="${filename}"`
        },
        rawBody: csv
      };
    },
    async postPriceBackfill(body = {}) {
      if (!telemetryEnabled || !historyImportManager) {
        return { status: 503, body: { ok: false, error: 'internal telemetry store disabled' } };
      }
      const explicitStart = body.start ?? body.requestedFrom ?? null;
      const explicitEnd = body.end ?? body.requestedTo ?? null;
      let start = explicitStart;
      let end = explicitEnd;
      if ((!start || !end) && (body.view || body.date)) {
        const view = SUPPORTED_VIEWS.has(String(body.view || '')) ? String(body.view) : 'day';
        const date = isDateOnly(String(body.date || '')) ? String(body.date) : currentBerlinDate();
        const range = normalizeViewRange(view, date);
        start = localDateTimeToUtcIso(range.startDate, 0, 0);
        end = localDateTimeToUtcIso(range.endDateExclusive, 0, 0);
      }
      try {
        const result = await historyImportManager.backfillMissingPriceHistory({
          bzn: String(body.bzn || defaultBzn),
          start,
          end
        });
        return { status: result.ok ? 200 : 400, body: result };
      } catch (error) {
        return { status: 502, body: { ok: false, error: error.message } };
      }
    }
  };
}
