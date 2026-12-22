import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
// Sweep package 6: shared 2-decimal rounding helper (was a byte-identical local roundKwh).
import { round2 } from './server-utils.js';
import { summarizeSolarMarketValueRows } from './util.js';
import { resolutionFilterLimit } from './runtime-performance.js';
import { expandHourlyPriceRows, hourlyPriceExpansionCteSql, PRICE_COVERAGE_PAD_MS, sampleEnergyBySlot, vrmNextSampleStartLookup } from './telemetry-runtime.js';
// Historie: eigene Messwerte zuerst, VRM füllt auf (Christin 05.11.2026, „B“).
import { chooseRawEntries, dropExactBatteryPower, localCoverageCompleteSql, localSampleCreditSeconds, pickSlotSourceRow, PRIMARY_FLOW_SERIES, BATTERY_FLOW_SERIES, VRM_RAW_SCOPE } from './energy-source-rule.js';
// Datenstufen 1 min / 15 min für alle Reihen (Christin 23.11.2026, S3 a+c).
import { markTierDirty, readTierFallback, tierRowValue, TIER_1M_TABLE, TIER_15M_TABLE } from './services/telemetry-tiers.js';
import { aggregateMinutes, BATCH_KEEP_DAYS, fineFrom, isLiveTablesReady, loadPackedColumns, minuteStart, LIVE_TABLES_SQL, liveMinuteBoundSql, setLiveTablesReady, isMinuteRow, LIVE_SOURCE, packRows, PACK_FORMAT, PACK_KEEP_DAYS } from './services/live-minutes.js';


// Plan 08-01 Task 3: resolve dvhub/db/migrations/ relative to this module file
// so the runner works regardless of where node is invoked from (systemd CWD,
// tests, Docker entrypoints etc.).
const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

// Auflösungen, die der Explorer fein (gestreamt) abfragt; alle teilen 6 h.
// Laufzeitgrenze der zusammenfassenden Reihen-Abfrage (Strix H-0003).
export const SERIES_QUERY_TIMEOUT_MS = 30_000;

export const STREAM_BUCKET_SECONDS = new Set([5, 10, 15, 30, 60, 300]);

// Quelle der für einen Bucket gewählten Rohwerte (chooseRawEntries liefert nur eine Quelle).
function rawEntriesKind(entries) {
  if (!entries || !entries.length) return null;
  return entries[0].scope === VRM_RAW_SCOPE ? 'vrm_import' : 'local_live';
}

function isoTimestamp(input = new Date()) {
  if (input instanceof Date) return input.toISOString();
  return new Date(input).toISOString();
}

function floorToInterval(date, seconds) {
  const bucketMs = seconds * 1000;
  return new Date(Math.floor(date.getTime() / bucketMs) * bucketMs);
}

const DEFAULT_PRICE_BUCKET_SECONDS = 900;
const MATERIALIZED_SLOT_BUCKET_SECONDS = 900;
// Zweite GX-Anlage: Reihe → kWh-Feld je Slot. Eine Quelle fuer alle Pfade
// (vorberechnete Slots, JS-Pivot, Rohdaten-Ausweichpfad).
const SECOND_BATTERY_SLOT_FIELDS = [
  ['secondBatteryChargeKwh', 'second_battery_charge_w'],
  ['secondBatteryDischargeKwh', 'second_battery_discharge_w'],
  ['secondSolarToBatteryKwh', 'second_solar_to_battery_w'],
  ['secondGridToBatteryKwh', 'second_grid_to_battery_w'],
  ['secondBatteryToGridKwh', 'second_battery_to_grid_w'],
  ['secondBatteryDirectUseKwh', 'second_battery_direct_use_w'],
  // Akku→Akku-Verschiebung bei gegenlaeufigen Akkus (Codex-Gegenpruefung 21.10.2026)
  ['batteryToSecondBatteryKwh', 'battery_to_second_battery_w'],
  ['secondBatteryToBatteryKwh', 'second_battery_to_battery_w']
];
const SECOND_BATTERY_SERIES = SECOND_BATTERY_SLOT_FIELDS.map(([, seriesKey]) => seriesKey);
// VRM kennt die zweite Anlage nicht (Codex-Gegenpruefung 21.10.2026, P2): der
// Import verteilt die ganze gemessene Einspeisung/Ladung schon auf die Fluesse
// der Hauptanlage. Kommt in einem Slot eine dieser Hauptreihen aus dem
// VRM-Import, zaehlen die lokalen Akku-2-Reihen desselben Slots nicht mit —
// sonst waeren z. B. 0,5 kWh (VRM) + 0,2 kWh (lokal Akku 2) bewertet statt 0,5.
// PRIMARY_FLOW_SERIES: energy-source-rule.js (gemeinsam mit den Diagrammen).
// dropLocal = true: Werte werden gelesen (gleiche Quellen-Buchfuehrung), aber als 0 ausgegeben.
// Der Slot traegt dann vrmFlows: true — die Historie zieht den Ladestand-Uebertrag
// von Akku 2 nur fuer lokale Abschnitte ab (Review 25.10.2026).
const secondBatteryKwhFields = (energyForSeries, dropLocal = false) => {
  const fields = Object.fromEntries(
    SECOND_BATTERY_SLOT_FIELDS.map(([field, seriesKey]) => {
      const value = energyForSeries(seriesKey);
      return [field, dropLocal ? 0 : value];
    })
  );
  if (dropLocal) fields.vrmFlows = true;
  return fields;
};
// Gewaehlte Quelle einer Reihe im Slot, ohne Seiteneffekt (wie pickSeriesRow).
const preferredSourceKindOf = (bySource, preferredSourceKinds) => (
  pickSlotSourceRow(bySource, preferredSourceKinds)?.source_kind ?? null
);
const slotFlowsFromVrm = (bucket, preferredSourceKinds, series = PRIMARY_FLOW_SERIES) => series
  .some((seriesKey) => preferredSourceKindOf(bucket.get(seriesKey), preferredSourceKinds) === 'vrm_import');
// Rohdaten-Ausweichpfad: VRM-Import landet mit scope 'history' in timeseries_samples.
// Je Reihe gilt die gewaehlte Quelle (chooseRawEntries), nie ein Mittel aus beiden.
const rawBucketHasVrmFlows = (bucket, bucketSeconds, series = PRIMARY_FLOW_SERIES) => series
  .some((seriesKey) => chooseRawEntries(bucket.get(seriesKey), bucketSeconds).some((entry) => entry.scope === VRM_RAW_SCOPE));

export const MATERIALIZED_ENERGY_SERIES = new Set([
  'grid_import_w', 'grid_export_w', 'grid_total_w',
  'pv_total_w', 'pv_ac_w',
  'battery_power_w', 'battery_charge_w', 'battery_discharge_w',
  'load_power_w', 'load_power_w_ex_managed',
  'vrm_solar_yield_w', 'vrm_site_consumption_w',
  'vrm_grid_import_ref_w', 'vrm_grid_export_ref_w',
  'vrm_consumption_input_w', 'vrm_consumption_output_w',
  'self_consumption_w',
  'solar_direct_use_w', 'solar_to_battery_w', 'solar_to_grid_w',
  'grid_direct_use_w', 'grid_to_battery_w',
  'battery_direct_use_w', 'battery_to_grid_w',
  // Akku der zweiten GX-Anlage (21.10.2026): eigene Energie-Reihen, verdichtet
  // wie die des Hauptakkus. Der Ladestand second_battery_soc_pct ist keine
  // Energie und bleibt draussen (wie battery_soc_pct).
  ...SECOND_BATTERY_SERIES
]);

// T-MPPT-TELEMETRY: Per-MPPT/String-Leistungsreihen pv_mppt_<n>_w werden wie
// pv_total_w zu 15-min-kWh-Slots verdichtet. <n> ist dynamisch (M160-N), daher
// ein Praefix-Muster statt fester Set-Eintraege. NUR die _w-Leistungsreihe zaehlt
// als Energie — die optionalen _v/_a/_wh-Reihen bleiben Rohdaten (keine Slots).
const PV_MPPT_POWER_SERIES_RE = /^pv_mppt_[1-9]\d{0,2}_w$/;
function isMaterializedEnergySeries(seriesKey) {
  return MATERIALIZED_ENERGY_SERIES.has(seriesKey) || PV_MPPT_POWER_SERIES_RE.test(seriesKey);
}

// Je (Slot, Reihe) genau EINE Quelle wählen (Reihenfolge preferredSourceKinds),
// nie zwei Quellen mitteln. Eingabe nach ts,series sortiert; Ausgabe behält die
// Reihenfolge. Reine Funktion (readMaterializedSeries, pvnode-Export).
function dedupeMaterializedSeries(rows, preferredSourceKinds = []) {
  const rank = new Map((preferredSourceKinds || []).map((k, i) => [k, i]));
  const rankOf = (kind) => (rank.has(kind) ? rank.get(kind) : Number.MAX_SAFE_INTEGER);
  const best = new Map();
  for (const row of rows) {
    const key = `${row.ts}\u0000${row.seriesKey}`;
    const cur = best.get(key);
    if (!cur || rankOf(row.sourceKind) < rankOf(cur.sourceKind)) best.set(key, row);
  }
  const seen = new Set();
  const out = [];
  for (const row of rows) {
    const key = `${row.ts}\u0000${row.seriesKey}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(best.get(key));
  }
  return out;
}

// The 29 series that become value fields on a returned slot (23 + the 6
// second-battery series). NOTE this is
// deliberately NOT all of MATERIALIZED_ENERGY_SERIES: 'load_power_w_ex_managed'
// is stored and queried but never read out, so it must not contribute to a
// slot's source-kind sets either (the JS pivot only ever recorded the kinds of
// series it actually picked). Order is irrelevant here; the emitted
// estimated/incomplete key arrays are ordered by MATERIALIZED_TRACKED_SERIES.
const MATERIALIZED_SLOT_FIELDS = [
  ['importKwh', 'grid_import_w'], ['exportKwh', 'grid_export_w'], ['gridKwh', 'grid_total_w'],
  ['pvKwh', 'pv_total_w'], ['pvAcKwh', 'pv_ac_w'],
  ['batteryKwh', 'battery_power_w'], ['batteryChargeKwh', 'battery_charge_w'],
  ['batteryDischargeKwh', 'battery_discharge_w'], ['loadKwh', 'load_power_w'],
  ['vrmSolarYieldKwh', 'vrm_solar_yield_w'], ['vrmSiteConsumptionKwh', 'vrm_site_consumption_w'],
  ['vrmGridImportRefKwh', 'vrm_grid_import_ref_w'], ['vrmGridExportRefKwh', 'vrm_grid_export_ref_w'],
  ['vrmConsumptionInputKwh', 'vrm_consumption_input_w'], ['vrmConsumptionOutputKwh', 'vrm_consumption_output_w'],
  ['selfConsumptionKwh', 'self_consumption_w'],
  ['solarDirectUseKwh', 'solar_direct_use_w'], ['solarToBatteryKwh', 'solar_to_battery_w'],
  ['solarToGridKwh', 'solar_to_grid_w'], ['gridDirectUseKwh', 'grid_direct_use_w'],
  ['gridToBatteryKwh', 'grid_to_battery_w'], ['batteryDirectUseKwh', 'battery_direct_use_w'],
  ['batteryToGridKwh', 'battery_to_grid_w'],
  ...SECOND_BATTERY_SLOT_FIELDS
];

// Series whose estimated/incomplete meta flags are surfaced per slot.
const MATERIALIZED_TRACKED_SERIES = [
  'grid_import_w', 'grid_export_w', 'pv_total_w', 'battery_power_w',
  'battery_charge_w', 'battery_discharge_w', 'load_power_w'
];

const roundKwh = round2;

function bucketIso(ts, seconds) {
  return floorToInterval(new Date(ts), seconds).toISOString();
}

// Peak Shaving (GitHub #28): höchste Viertelstunden-Bezugsleistung in [$1, $2).
// RLM-Leistungspreis = höchster 15-min-Mittelwert; energy_slots_15m hält je
// Viertelstunde die Bezugsenergie (kWh), der Mittelwert ist kWh × 4 000 W. Je
// Slot zählt die GRÖSSERE der beiden Quellen: der eigene Messwert (local_live)
// wird Probe für Probe aufaddiert und ist nach einem Neustart mitten in der
// Viertelstunde unvollständig — eine Spitzenanzeige darf nicht unterschätzen.
export const GRID_IMPORT_PEAK_SQL = `
      WITH per_slot AS (
        SELECT slot_start_utc, MAX(value_num) AS value_num
        FROM energy_slots_15m
        WHERE series_key = 'grid_import_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      )
      SELECT slot_start_utc, value_num FROM per_slot
      ORDER BY value_num DESC, slot_start_utc ASC
      LIMIT 1
    `;

// Peak Shaving P4 (Christin 24.11.2026): Monatswerte für das Leistungsentgelt.
// Je Viertelstunde zählt wie bei der Spitze die größere Quelle (eigener
// Messwert oder VRM-Import). Je Monat (Ortszeit $3): Arbeit (kWh), Spitze
// (kWh je Viertelstunde → × 4 000 = W) samt Zeitpunkt, Spitze OHNE Akku-Beitrag
// (Bezug + Akku-Entladung derselben Viertelstunde) und wie viele
// Viertelstunden Akku-Werte haben (0 = nicht ermittelbar).
export const PEAK_BILLING_MONTHS_SQL = `
      WITH g AS (
        SELECT slot_start_utc, MAX(value_num) AS imp
        FROM energy_slots_15m
        WHERE series_key = 'grid_import_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      ), b AS (
        SELECT slot_start_utc, MAX(value_num) AS dis
        FROM energy_slots_15m
        WHERE series_key = 'battery_discharge_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
          AND value_num IS NOT NULL
        GROUP BY slot_start_utc
      ), j AS (
        SELECT g.slot_start_utc, g.imp, b.dis,
               to_char(g.slot_start_utc AT TIME ZONE $3, 'YYYY-MM') AS ym
        FROM g LEFT JOIN b USING (slot_start_utc)
      )
      SELECT ym,
             SUM(imp) AS energy_kwh,
             MAX(imp) AS peak_kwh,
             (ARRAY_AGG(slot_start_utc ORDER BY imp DESC, slot_start_utc ASC))[1] AS peak_slot,
             -- Fehlender Akku-Wert zählt als 0 (Untergrenze): sonst läge die Spitze „ohne Akku“ unter der gemessenen,
             -- wenn gerade die Spitzen-Viertelstunde keinen Akku-Wert hat (Codex Integration 24.11.). Ganz ohne
             -- Akku-Werte bleibt sie unbekannt.
             CASE WHEN COUNT(dis) > 0 THEN MAX(imp + COALESCE(dis, 0)) END AS uncapped_kwh,
             COUNT(*) AS slots,
             COUNT(dis) AS battery_slots
      FROM j
      GROUP BY ym
      ORDER BY ym
    `;

// Gemessener PV-Peak für die Under-Report-Erkennung (getRecentPvPeakW): je
// 5-Minuten-Fenster das 75-%-Perzentil, davon das Tagesmaximum, davon das
// Perzentil $2 über $1 Tage. Statt des Rohwerts (Support-Fall 2026-10-15,
// Loxone: +20 kW für 10–60 s): Sprünge bis 75 s belegen höchstens ein Viertel
// eines Fensters und heben den Wert nicht an; eine dauerhaft größere Anlage zählt
// voll. Gegen das rohe Maximum liegt der Wert auf einer sauberen Anlage ~7 %
// tiefer (eHive 15.10.: 20,7 statt 22,3 kW; Median wären 20,0). Fenster mit
// weniger als 3 Werten fallen weg (ein Einzelwert wäre wieder der Rohwert).
/**
 * $1 Tage, $2 Perzentil. Mit Minutenwerten (services/live-minutes.js) zusätzlich $3/$4 die 5-s-Werte aus den Paketen
 * (Epoch-Sekunden, Watt) und $5 die Minuten, die die Pakete abdecken. Ohne Paket (älter als 7 Tage, laufende
 * Viertelstunde) zählt das Minimum jeder Minute: Eine kurze Spitze hebt so nie den Wert (lieber zu niedrig, die
 * Lizenzprüfung soll keine richtig lizenzierte Anlage treffen).
 */
/** Zeitlimit für Auswertungen im Hintergrund (Lizenzspitze): lieber kein Ergebnis als blockierte Verbindungen. */
export const BACKGROUND_QUERY_TIMEOUT_MS = 60_000;

export function recentPvPeakSql({ withPacks = false } = {}) {
  const source = withPacks ? `(
          SELECT ts_utc, value_num FROM timeseries_samples WHERE series_key = 'pv_total_w'
             AND ts_utc >= now() - ($1 * interval '1 day')
          UNION ALL
          SELECT to_timestamp(x.t), x.v FROM unnest($3::float8[], $4::float8[]) AS x(t, v)
          UNION ALL
          -- je Probe der Minute einmal (wie die Einzelwerte gewichtet, sonst zählte eine Minute wie eine Probe)
          SELECT m.bucket_ts, m.value_min FROM ${TIER_1M_TABLE} m CROSS JOIN generate_series(1, GREATEST(m.n_num, 1))
           WHERE m.series_key = 'pv_total_w' AND m.scope = 'live' AND m.source = 'local_poll'
             -- nur gut abgedeckte Minuten: In einer angebrochenen (Neustart) wäre das Minimum womöglich die Spitze selbst
             AND m.covered_s >= 30
             AND m.bucket_ts >= now() - ($1 * interval '1 day')
             -- Erst ab dem Start der Minutenwerte (davor stehen alle Werte einzeln da, wie in fineFrom). Ohne diese Grenze
             -- prüfte die Abfrage alle Minuten der 14 Tage einzeln gegen komprimierte Blöcke und endete auf der .60 nie
             -- (02.12.2026, alle Verbindungen belegt, 5 h nichts gespeichert).
             AND m.bucket_ts >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
             -- je Minute: nach einem Absturz kann ein Paket nur einen Teil der Viertelstunde haben
             AND NOT EXISTS (SELECT 1 FROM unnest($5::timestamptz[]) AS p(b) WHERE p.b = m.bucket_ts)
             -- Abgleich als Gleichheit (Hash-Anti-Join), nie je Minute einzeln suchen
             AND NOT EXISTS (SELECT 1 FROM timeseries_samples r WHERE r.series_key = 'pv_total_w' AND r.scope = 'live'
                               AND r.source = 'local_poll'
                               AND r.ts_utc >= COALESCE((SELECT started_at FROM telemetry_live_since WHERE id = 'local_poll'), 'infinity'::timestamptz)
                               AND r.ts_utc >= now() - ($1 * interval '1 day') - interval '60 seconds'
                               AND date_bin(interval '60 seconds', r.ts_utc, TIMESTAMPTZ 'epoch') = m.bucket_ts
                               AND r.resolution_seconds < 900 AND r.quality <> 'invalid')
        ) AS pv` : `timeseries_samples`;
  return `
      WITH windows AS (
        SELECT date_trunc('day', ts_utc) AS day,
               percentile_cont(0.75) WITHIN GROUP (ORDER BY value_num) AS window_w,
               COUNT(*) AS n
        FROM ${source}
        WHERE ${withPacks ? '' : "series_key = 'pv_total_w'\n          AND "}value_num IS NOT NULL
          AND ts_utc >= now() - ($1 * interval '1 day')
        GROUP BY 1, floor(extract(epoch FROM ts_utc) / 300)
      ),
      daily AS (
        SELECT MAX(window_w) AS day_max
        FROM windows
        WHERE n >= 3
        GROUP BY day
      )
      SELECT percentile_cont($2) WITHIN GROUP (ORDER BY day_max) AS peak,
             COUNT(*)::int AS day_count
      FROM daily
    `;
}
/** Nur Einzelzeilen (ohne Minutenwerte), z. B. für Tests. */
export const RECENT_PV_PEAK_SQL = recentPvPeakSql();

export function energyKwhForSample(value, resolutionSeconds, maxSeconds = MATERIALIZED_SLOT_BUCKET_SECONDS) {
  const numeric = Number(value);
  let seconds = Number(resolutionSeconds || 0);
  if (!Number.isFinite(numeric) || !Number.isFinite(seconds) || seconds <= 0) return null;
  // T-0079 (P0-5): cap a single sample's contribution at one slot's worth. A
  // sample whose resolution_seconds exceeds the 15-min materialized slot (e.g. a
  // gap-fill artifact, or a sample stamped with an oversized resolution) must not
  // over-fill the slot it buckets into — buildMaterializedEnergySlotWrites assigns
  // the whole sample to ONE 900s slot via bucketIso, so an uncapped 1h-resolution
  // sample would inflate that slot 4×. Capping bounds the per-sample contribution.
  // Seit 25.10.2026 schreiben beide Stores die Slots ueber sampleEnergyBySlot
  // (telemetry-runtime.js): Live-Proben bleiben so gekappt, VRM-Proben ueber
  // mehrere Slots werden anteilig verteilt statt abgeschnitten.
  if (Number.isFinite(maxSeconds) && maxSeconds > 0 && seconds > maxSeconds) seconds = maxSeconds;
  return (numeric * seconds) / 3600000;
}

function weightedAverage(entries) {
  let weightedTotal = 0;
  let totalWeight = 0;
  for (const entry of entries) {
    const value = Number(entry.value_num);
    const weight = Number(entry.resolution_seconds || 1);
    if (!Number.isFinite(value) || !Number.isFinite(weight) || weight <= 0) continue;
    weightedTotal += value * weight;
    totalWeight += weight;
  }
  if (totalWeight <= 0) return null;
  return weightedTotal / totalWeight;
}

function parseMetaJson(value) {
  if (!value || typeof value === 'object') return value || null;
  try { return JSON.parse(value); } catch { return null; }
}

function normalizeMaterializedMeta(meta) {
  if (!meta || typeof meta !== 'object') return null;
  const estimated = meta.estimated === true || meta.provenance === 'estimated';
  const incomplete = meta.incomplete === true;
  if (!estimated && !incomplete) return null;
  return { estimated, incomplete };
}

function mergeMaterializedMeta(current, incoming) {
  const left = normalizeMaterializedMeta(current);
  const right = normalizeMaterializedMeta(incoming);
  if (!left && !right) return null;
  return {
    estimated: Boolean(left?.estimated || right?.estimated),
    incomplete: Boolean(left?.incomplete || right?.incomplete)
  };
}

function isCompleteHistoricalSolarMarketValueYear({ year, monthlyKeys = [], annualKeys = [] }) {
  const numericYear = Number(year);
  const currentYear = new Date().getUTCFullYear();
  if (!Number.isInteger(numericYear) || numericYear >= currentYear) return false;
  return monthlyKeys.length >= 12 && annualKeys.includes(String(numericYear));
}

function assertSqlIdentifier(value, label) {
  if (typeof value !== 'string' || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(value)) {
    throw new Error(`Invalid SQL ${label}: ${value}`);
  }
  return value;
}

export function buildMaterializedEnergySlotWrites(rows, isNewSample = () => true) {
  const writes = new Map();
  const nextVrmStart = vrmNextSampleStartLookup(rows);
  for (let i = 0; i < rows.length; i++) {
    const row = rows[i];
    const seriesKey = String(row.seriesKey || '').trim();
    if (!isMaterializedEnergySeries(seriesKey)) continue;

    let sourceKind = null;
    let writeMode = null;
    let quality = null;

    if ((row.scope || 'live') === 'live' && (row.source || 'local_poll') === 'local_poll') {
      sourceKind = 'local_live';
      writeMode = 'accumulate';
      quality = 'raw_derived';
    } else if ((row.scope || '') === 'history' && (row.source || '') === 'vrm_import') {
      sourceKind = 'vrm_import';
      writeMode = 'replace';
      quality = row.quality || 'backfilled';
    }

    if (!sourceKind || !writeMode) continue;

    // T-0079 (P0-5) replay idempotency: the accumulate path ADDS to the existing
    // slot value, so it must count each raw sample exactly once. Skip an
    // accumulate-mode sample that was NOT newly inserted into timeseries_samples
    // (a replay/gap re-run upserts the same raw row → no new energy, must not be
    // re-added). The replace path (vrm_import) SETS the slot to the full batch
    // total and is idempotent by construction, so it always includes every row.
    if (writeMode === 'accumulate' && !isNewSample(row, i)) continue;

    // VRM-Proben laenger als ein Slot verteilen sich anteilig auf alle Slots, die
    // sie ueberdecken; Live-Proben bleiben auf einen Slot gekappt (T-0079).
    // Gemeinsame Regel mit dem SQLite-Store (sampleEnergyBySlot).
    const spread = sourceKind === 'vrm_import';
    const shares = sampleEnergyBySlot({
      ts: row.ts,
      value: row.value,
      resolutionSeconds: row.resolutionSeconds,
      spread,
      slotSeconds: MATERIALIZED_SLOT_BUCKET_SECONDS,
      nextStartMs: spread ? nextVrmStart(row) : null
    });
    // Eigene Werte: Abdeckung je Slot mitzaehlen (energy-source-rule.js).
    const credit = sourceKind === 'local_live' ? localSampleCreditSeconds(row.resolutionSeconds, MATERIALIZED_SLOT_BUCKET_SECONDS, { stale: row.meta?.stale === true }) : 0;
    const resS = Number(row.resolutionSeconds) || 0;
    for (const { slotStartMs, valueNum } of shares) {
      if (!Number.isFinite(valueNum)) continue;
      const slotStartUtc = new Date(slotStartMs).toISOString();
      const key = `${slotStartUtc}\u0000${seriesKey}\u0000${sourceKind}`;
      const existing = writes.get(key);
      if (existing) {
        existing.valueNum += valueNum;
        existing.meta = mergeMaterializedMeta(existing.meta, row.meta);
        existing.coverageS += credit;
        existing.samples += 1;
        existing.maxResS = Math.max(existing.maxResS, resS);
        continue;
      }
      writes.set(key, { slotStartUtc, seriesKey, sourceKind, quality, valueNum, unit: 'kWh', meta: mergeMaterializedMeta(null, row.meta), writeMode, coverageS: credit, samples: 1, maxResS: resS });
    }
  }
  return [...writes.values()].map(({ coverageS, samples, maxResS, ...write }) => (
    write.sourceKind === 'local_live'
      ? { ...write, meta: { ...(write.meta || {}), coverageS, samples, maxResS } }
      : write
  ));
}

const KNOWN_TABLES = new Set([
  'timeseries_samples', 'energy_slots_15m', 'control_events',
  'schedule_snapshots', 'optimizer_runs', 'optimizer_run_series',
  'import_jobs', 'data_gaps', 'solar_market_values', 'solar_market_value_year_attempts'
]);

export async function ensurePgSchema(pool) {
  await pool.query(`
    CREATE TABLE IF NOT EXISTS timeseries_samples (
      id BIGSERIAL PRIMARY KEY,
      series_key TEXT NOT NULL,
      scope TEXT NOT NULL,
      source TEXT NOT NULL,
      quality TEXT NOT NULL,
      ts_utc TIMESTAMPTZ NOT NULL,
      resolution_seconds INTEGER NOT NULL,
      value_num DOUBLE PRECISION,
      value_text TEXT,
      unit TEXT,
      meta_json TEXT,
      created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
      UNIQUE(series_key, scope, source, quality, ts_utc, resolution_seconds)
    );
    CREATE INDEX IF NOT EXISTS idx_timeseries_series_ts ON timeseries_samples(series_key, ts_utc);
    CREATE INDEX IF NOT EXISTS idx_timeseries_scope_ts ON timeseries_samples(scope, ts_utc);

    CREATE TABLE IF NOT EXISTS control_events (
      id BIGSERIAL PRIMARY KEY,
      event_type TEXT NOT NULL,
      target TEXT,
      value_num DOUBLE PRECISION,
      value_text TEXT,
      reason TEXT,
      source TEXT NOT NULL,
      ts_utc TIMESTAMPTZ NOT NULL,
      meta_json TEXT
    );

    CREATE TABLE IF NOT EXISTS schedule_snapshots (
      id BIGSERIAL PRIMARY KEY,
      ts_utc TIMESTAMPTZ NOT NULL,
      rules_json TEXT NOT NULL,
      default_grid_setpoint_w DOUBLE PRECISION,
      default_charge_current_a DOUBLE PRECISION,
      source TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS optimizer_runs (
      id BIGSERIAL PRIMARY KEY,
      optimizer TEXT NOT NULL,
      run_started_at TIMESTAMPTZ NOT NULL,
      run_finished_at TIMESTAMPTZ,
      status TEXT NOT NULL,
      input_json TEXT,
      result_json TEXT,
      source TEXT NOT NULL,
      external_run_id TEXT
    );

    CREATE TABLE IF NOT EXISTS optimizer_run_series (
      id BIGSERIAL PRIMARY KEY,
      optimizer_run_id BIGINT NOT NULL REFERENCES optimizer_runs(id) ON DELETE CASCADE,
      series_key TEXT NOT NULL,
      scope TEXT NOT NULL,
      ts_utc TIMESTAMPTZ NOT NULL,
      resolution_seconds INTEGER NOT NULL,
      value_num DOUBLE PRECISION,
      unit TEXT
    );

    CREATE TABLE IF NOT EXISTS import_jobs (
      id BIGSERIAL PRIMARY KEY,
      job_type TEXT NOT NULL,
      started_at TIMESTAMPTZ NOT NULL,
      finished_at TIMESTAMPTZ,
      status TEXT NOT NULL,
      requested_from TEXT,
      requested_to TEXT,
      imported_rows INTEGER NOT NULL DEFAULT 0,
      source_account TEXT,
      meta_json TEXT
    );

    CREATE TABLE IF NOT EXISTS data_gaps (
      id BIGSERIAL PRIMARY KEY,
      series_key TEXT NOT NULL,
      gap_start TIMESTAMPTZ NOT NULL,
      gap_end TIMESTAMPTZ NOT NULL,
      detected_at TIMESTAMPTZ NOT NULL,
      status TEXT NOT NULL,
      fill_source TEXT
    );

    CREATE TABLE IF NOT EXISTS energy_slots_15m (
      id BIGSERIAL PRIMARY KEY,
      slot_start_utc TIMESTAMPTZ NOT NULL,
      series_key TEXT NOT NULL,
      source_kind TEXT NOT NULL,
      quality TEXT NOT NULL,
      value_num DOUBLE PRECISION,
      unit TEXT,
      meta_json TEXT,
      created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
      updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
      UNIQUE(slot_start_utc, series_key, source_kind)
    );
    CREATE INDEX IF NOT EXISTS idx_energy_slots_15m_slot_start ON energy_slots_15m(slot_start_utc);

    -- Vorberechnete Historie (Jahr/Alle): Rechenstand nach jedem abgeschlossenen
    -- Monat, gesondert von den Rohdaten (die bleiben unangetastet und sind die
    -- Quelle, aus der jederzeit neu gerechnet werden kann). fingerprint deckt
    -- alles ab, was in den Stand einfließt; passt er nicht, wird neu gerechnet.
    CREATE TABLE IF NOT EXISTS history_summary_cache (
      cache_key TEXT PRIMARY KEY,
      fingerprint TEXT NOT NULL,
      payload BYTEA NOT NULL,
      updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );

    CREATE TABLE IF NOT EXISTS solar_market_values (
      id BIGSERIAL PRIMARY KEY,
      scope TEXT NOT NULL,
      key TEXT NOT NULL,
      ct_kwh DOUBLE PRECISION NOT NULL,
      source TEXT NOT NULL,
      fetched_at TIMESTAMPTZ NOT NULL,
      last_attempt_at TIMESTAMPTZ,
      cooldown_until TIMESTAMPTZ,
      status TEXT NOT NULL DEFAULT 'ready',
      error TEXT,
      UNIQUE(scope, key)
    );
    CREATE INDEX IF NOT EXISTS idx_solar_market_values_scope_key ON solar_market_values(scope, key);

    CREATE TABLE IF NOT EXISTS vrm_forecasts (
      id BIGSERIAL PRIMARY KEY,
      forecast_type TEXT NOT NULL,
      ts_utc TIMESTAMPTZ NOT NULL,
      value_w DOUBLE PRECISION,
      fetched_at TIMESTAMPTZ NOT NULL,
      forecast_for_date TEXT,
      source TEXT,
      meta_json TEXT,
      -- Plan 08-01 Task 3 (CRITICAL #6): UNIQUE must cover the same 3 columns
      -- the INSERT uses in ON CONFLICT (forecast_type, ts_utc, forecast_for_date).
      -- Migration 001-vrm-forecasts-unique.sql realigns pre-existing databases.
      UNIQUE(forecast_type, ts_utc, forecast_for_date)
    );
    CREATE INDEX IF NOT EXISTS idx_vrm_forecasts_ts ON vrm_forecasts(ts_utc);

    CREATE TABLE IF NOT EXISTS solar_market_value_year_attempts (
      year INTEGER PRIMARY KEY,
      last_attempt_at TIMESTAMPTZ NOT NULL,
      cooldown_until TIMESTAMPTZ,
      status TEXT NOT NULL,
      error TEXT
    );

    -- Plan 08-01 Task 3: schema_migrations tracks which SQL migration files
    -- under dvhub/db/migrations/ have been applied. Runner defined below
    -- (runPendingMigrations) inserts rows after a successful apply.
    CREATE TABLE IF NOT EXISTS schema_migrations (
      version INTEGER PRIMARY KEY,
      description TEXT NOT NULL,
      applied_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
    );
  `);
  // Best-effort: make the connected user own public tables created by a different
  // user (e.g. postgres) so later migration DDL on OUR tables works.
  //
  // T-0106 (incident 2026-06-06): this MUST be non-fatal PER TABLE. `ALTER TABLE
  // ... OWNER TO` requires being the table's current owner (or superuser). On a
  // multi-owner DB the app user is neither for foreign tables (e.g. a
  // postgres-owned `victron_internals`), so the ALTER raises "must be owner of
  // table X". Without the try/catch that single error aborted ALL of
  // ensurePgSchema → createTelemetryStoreIfEnabled() threw → dbPool stayed null →
  // the ENTIRE telemetry + forecast-store DB layer went dark after a restart
  // (live telemetry persistence stopped; Forecast Inspector returned query_failed;
  // forecast-store.pool null was also the real root of the T-0105 snapshot
  // boot-race). The ownership normalisation is genuinely best-effort: foreign
  // tables we cannot re-own are not OUR tables and no DVhub migration touches them,
  // so skipping them is safe. Re-own what we can; never let it kill init.
  const { rows } = await pool.query(`
    SELECT tablename FROM pg_tables
    WHERE schemaname = 'public' AND tableowner <> current_user
  `);
  // NOTE: no explicit BEGIN here — each pool.query is its own implicit
  // single-statement transaction, so a failed ALTER rolls back only itself and
  // the next iteration runs cleanly (no aborted-transaction cascade).
  let reowned = 0;
  const skipped = [];
  for (const row of rows) {
    const safeName = assertSqlIdentifier(row.tablename, 'tablename');
    try {
      await pool.query(`ALTER TABLE public.${safeName} OWNER TO current_user`);
      reowned++;
    } catch {
      // Not owner/superuser for this (foreign) table — skip it. Collect for one
      // summary line rather than spamming one warning per table at boot.
      skipped.push(row.tablename);
    }
  }
  if (skipped.length) {
    // Low-level module: pushLog is not wired here; console.warn lands in the journal.
    const sample = skipped.slice(0, 5).join(', ');
    console.warn(`[schema] ownership normalisation: re-owned ${reowned}, left ${skipped.length} foreign-owned public table(s) under another owner (not owner/superuser) — continuing; DVhub tables unaffected. e.g.: ${sample}`);
  }
}

/**
 * Plan 08-01 Task 3: apply pending SQL migrations from dvhub/db/migrations/.
 *
 * Scans for files matching ^\d{3}-.+\.sql$, sorts them by version number,
 * and runs each file whose version number is not yet recorded in
 * schema_migrations. Each file is responsible for its own transaction and
 * for inserting its schema_migrations row (ON CONFLICT DO NOTHING).
 *
 * Wired from server.js startup, immediately after ensurePgSchema(pool) —
 * that is the single canonical call site so ordering is deterministic.
 */
// Ergebnis (Codex-Review R1, 2026-10-18): applied/failed/skipped und am Ende
// `missing` = Versionen, die danach nicht in schema_migrations stehen. Der Lauf
// bleibt best-effort (kein throw); server.js legt das Ergebnis in den Status.
export async function runPendingMigrations(pool, cfg = {}) {
  const result = { applied: [], failed: [], skipped: [], missing: [] };
  const migDir = path.join(__dirname, 'db', 'migrations');
  if (!fs.existsSync(migDir)) return result;
  const files = fs.readdirSync(migDir)
    .filter(f => /^\d{3}-.+\.sql$/.test(f))
    .sort();
  for (const f of files) {
    // D-09: Migration 014 (TimescaleDB) is opt-in. Skip unless explicitly enabled.
    if (f === '014-timescaledb.sql' && cfg?.telemetry?.database?.timescaledb !== true) {
      // eslint-disable-next-line no-console
      console.log(`[migration] skipping 014-timescaledb.sql (cfg.telemetry.database.timescaledb !== true)`);
      result.skipped.push(f);
      continue;
    }
    const version = parseInt(f.slice(0, 3), 10);
    const { rows } = await pool.query(
      'SELECT 1 FROM schema_migrations WHERE version = $1',
      [version]
    );
    if (rows.length > 0) continue;
    const sql = fs.readFileSync(path.join(migDir, f), 'utf8');
    // eslint-disable-next-line no-console
    console.log(`[migration] applying ${f}`);
    // T-0106-Doktrin (vgl. ensurePgSchema-Per-Item-try/catch oben): ein einzelner
    // Migrationsfehler darf NIE die ganze Kette killen. best-effort-continue —
    // KEIN throw, sodass die Folge-Migrationen (z.B. 019/020) trotzdem laufen.
    // Sichtbarkeit kommt über die Diagnose-Zeile + 23-04 (deploy-test Versionsprüfung).
    try {
      await pool.query(sql);
      result.applied.push(f);
    } catch (err) {
      // eslint-disable-next-line no-console
      console.error(`[migration] FAILED ${f} (v${version}): ${err.code || ''} ${err.message}`);
      result.failed.push({ file: f, version, code: err.code || null, error: String(err.message || err).slice(0, 300) });
    }
  }
  try {
    const { rows } = await pool.query('SELECT version FROM schema_migrations');
    const have = new Set((rows || []).map((r) => Number(r.version)));
    result.missing = files
      .filter((f) => !result.skipped.includes(f))
      .filter((f) => !have.has(parseInt(f.slice(0, 3), 10)));
  } catch (err) {
    result.missing = null;   // Stand nicht lesbar — nicht als „alles fehlt“ melden
    result.checkError = String(err.message || err).slice(0, 300);
  }
  return result;
}

// Zeilen je INSERT beim Messwert-Schreiben (Parameter sind Arrays, die Zahl
// der Platzhalter bleibt 10 — die Grenze haelt nur die Abfragegroesse klein).
const SAMPLE_INSERT_CHUNK = 5000;
// Ab diesem Alter wird vor dem Schreiben geprüft, ob der Wert schon genau so gespeichert ist (withoutUnchanged).
// Über dem Schreibtakt der Live-Werte, damit für sie nie eine Abfrage anfällt.
const UNCHANGED_CHECK_AGE_MS = 30 * 60_000;
/** Spalten eines Messwert-Pakets für unnest($1 … $10), gleiche Reihenfolge für Prüfung und INSERT. */
const sampleColumns = (chunk) => [
  chunk.map((row) => row.seriesKey),
  chunk.map((row) => row.scope || 'live'),
  chunk.map((row) => row.source || 'local_poll'),
  chunk.map((row) => row.quality || 'raw'),
  chunk.map((row) => isoTimestamp(row.ts)),
  chunk.map((row) => Number(row.resolutionSeconds || 1)),
  chunk.map((row) => (row.value == null ? null : Number(row.value))),
  chunk.map((row) => row.valueText ?? null),
  chunk.map((row) => row.unit ?? null),
  chunk.map((row) => (row.meta == null ? null : JSON.stringify(row.meta)))
];
function sampleKey(seriesKey, scope, source, quality, tsIso, resolutionSeconds) {
  return `${seriesKey}\u0000${scope}\u0000${source}\u0000${quality}\u0000${tsIso}\u0000${resolutionSeconds}`;
}

// Fehlt Migration 027 (Tabellen der Datenstufen), so lange nicht erneut fragen.
const TIERS_MISSING_RETRY_MS = 10 * 60_000;

export function createTelemetryStorePg(pool, { rawRetentionDays = 45 } = {}) {
  let tiersMissingUntil = 0;

  /**
   * Datenstufen als Rückfall (23.11.2026): In jedem Raster-Eimer der Antwort
   * OHNE Rohzeile (Rohwerte gelöscht) die 1-min- bzw. 15-min-Werte. Eimer mit
   * Rohzeile bekommen nichts dazu — Antworten mit Rohwerten bleiben
   * unverändert. Fehler (Tabelle fehlt, Attrappe) lassen die Roh-Antwort stehen.
   * @param {object} o
   * @param {string[]} o.keys
   * @param {Map<string, number[]>} o.rawTimesByKey  key → Zeitpunkte der Rohzeilen (ms)
   * @returns {Promise<Array<{key, tsMs, row, resolution, tier}>>}
   */
  async function tierFallback({ keys, rawTimesByKey, startMs, endMs, bucketSec = null, resLimit }) {
    if (Date.now() < tiersMissingUntil) return [];
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs - startMs < 60_000) return [];
    try {
      return await readTierFallback(pool, { keys, rawTimesByKey, startMs, endMs, bucketSec, resLimit });
    } catch (e) {
      if (e?.code === '42P01') tiersMissingUntil = Date.now() + TIERS_MISSING_RETRY_MS;
      return [];
    }
  }
  const tsMsOf = (v) => (v instanceof Date ? v.getTime() : Date.parse(v));
  // Belegte Spannen der Rohzeilen: [Zeitpunkt, Zeitpunkt + Dauer) — eine
  // Stunden-Zeile belegt die ganze Stunde (Codex d4f9ddc0).
  const timesByKey = (rows, keyOf, tsOf, durSecOf) => {
    const m = new Map();
    for (const r of rows) {
      const t = tsMsOf(tsOf(r));
      if (!Number.isFinite(t)) continue;
      const k = keyOf(r);
      if (!m.has(k)) m.set(k, []);
      const d = Number(durSecOf(r));
      m.get(k).push([t, t + (Number.isFinite(d) && d > 0 ? d * 1000 : 1)]);
    }
    return m;
  };
  // Reihen, deren series_metadata-Zeile sicher existiert (nach COMMIT gemerkt).
  // Spart den Upsert je Zeile: vorher 1 Abfrage pro Messwert, obwohl die Reihe
  // praktisch immer schon bekannt ist.
  const knownSeriesKeys = new Set();

  /**
   * Nachgeladene Werte, die genau so schon gespeichert sind, weglassen. Ein ON CONFLICT … DO UPDATE schreibt auch
   * Unverändertes neu (mit WHERE sperrt es die Zeile, auch das schreibt), markiert die Viertelstunde als Nachzügler,
   * und die Datenstufen rechnen dann ALLE Reihen dieser Viertelstunde neu (PV-Strings: alle 15 min die letzten 3 h).
   * Geprüft wird nur, was älter als UNCHANGED_CHECK_AGE_MS ist: Live-Werte sind immer neu, für sie wäre es eine
   * unnötige Abfrage. Eigener SAVEPOINT: scheitert die Prüfung, wird wie früher alles geschrieben.
   */
  async function withoutUnchanged(client, unique) {
    const limit = Date.now() - UNCHANGED_CHECK_AGE_MS;
    const old = unique.filter((row) => new Date(row.ts).getTime() < limit);
    if (!old.length) return unique;
    const same = new Set();
    await client.query('SAVEPOINT dvhub_unchanged');
    try {
      for (let off = 0; off < old.length; off += SAMPLE_INSERT_CHUNK) {
        const chunk = old.slice(off, off + SAMPLE_INSERT_CHUNK);
        const times = chunk.map((row) => new Date(row.ts).getTime());
        // min/max zusätzlich als Grenze: TimescaleDB öffnet so nur die betroffenen Blöcke.
        const res = await client.query(`
          SELECT t.i
            FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::timestamptz[], $6::int[], $7::float8[], $8::text[], $9::text[], $10::text[])
                 WITH ORDINALITY AS t(k, sc, so, q, ts, r, v, vt, u, m, i)
            JOIN timeseries_samples s
              ON s.series_key = t.k AND s.scope = t.sc AND s.source = t.so AND s.quality = t.q
             AND s.ts_utc = t.ts AND s.resolution_seconds = t.r
           WHERE s.ts_utc >= $11::timestamptz AND s.ts_utc <= $12::timestamptz
             AND s.value_num IS NOT DISTINCT FROM t.v AND s.value_text IS NOT DISTINCT FROM t.vt
             AND s.unit IS NOT DISTINCT FROM t.u AND s.meta_json::jsonb IS NOT DISTINCT FROM t.m::jsonb
        `, [...sampleColumns(chunk), new Date(Math.min(...times)).toISOString(), new Date(Math.max(...times)).toISOString()]);
        for (const r of res.rows || []) if (r.i != null) same.add(chunk[Number(r.i) - 1]);
      }
      await client.query('RELEASE SAVEPOINT dvhub_unchanged');
    } catch {
      await client.query('ROLLBACK TO SAVEPOINT dvhub_unchanged');
      return unique;
    }
    return same.size ? unique.filter((row) => !same.has(row)) : unique;
  }

  /** Energie-Slots schreiben (in der laufenden Transaktion), je Modus eine Abfrage. */
  async function insertEnergySlots(client, slotWrites) {
    // buildMaterializedEnergySlotWrites fasst bereits je (Slot, Reihe, Quelle) zusammen — kein Schluessel doppelt.
    for (const mode of ['replace', 'accumulate']) {
      const list = slotWrites.filter((w) => (mode === 'replace' ? w.writeMode === 'replace' : w.writeMode !== 'replace'));
      if (!list.length) continue;
      const valueExpr = mode === 'replace'
        ? 'EXCLUDED.value_num'
        : 'COALESCE(energy_slots_15m.value_num, 0) + COALESCE(EXCLUDED.value_num, 0)';
      // Abdeckung der eigenen Werte aufaddieren (energy-source-rule.js); ein
      // Slot von vor 1.0.10 ohne Abdeckung zaehlt ab jetzt nur den neuen Teil.
      // Beide Zweige liefern jsonb: passt in meta_json TEXT (ensurePgSchema,
      // Zuweisung jsonb → text) und JSONB (Migration 0007) — Codex 607fa4b2.
      const metaExpr = mode === 'replace' ? 'EXCLUDED.meta_json' : `CASE
          WHEN (EXCLUDED.meta_json::jsonb ->> 'coverageS') IS NOT NULL THEN (EXCLUDED.meta_json::jsonb || jsonb_build_object(
            'coverageS', COALESCE((energy_slots_15m.meta_json::jsonb ->> 'coverageS')::float8, 0) + (EXCLUDED.meta_json::jsonb ->> 'coverageS')::float8,
            'samples', COALESCE((energy_slots_15m.meta_json::jsonb ->> 'samples')::float8, 0) + COALESCE((EXCLUDED.meta_json::jsonb ->> 'samples')::float8, 0),
            'maxResS', GREATEST(COALESCE((energy_slots_15m.meta_json::jsonb ->> 'maxResS')::float8, 0), COALESCE((EXCLUDED.meta_json::jsonb ->> 'maxResS')::float8, 0))))
          ELSE EXCLUDED.meta_json::jsonb
        END`;
      await client.query(`
        INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json)
        SELECT st, k, sk, q, v, u, m::jsonb
        FROM unnest($1::timestamptz[], $2::text[], $3::text[], $4::text[], $5::float8[], $6::text[], $7::text[])
          AS t(st, k, sk, q, v, u, m)
        ${mode === 'replace' ? `WHERE NOT EXISTS (
          SELECT 1 FROM energy_slots_15m e
           WHERE e.slot_start_utc = t.st AND e.series_key = t.k AND e.source_kind = t.sk
             AND e.quality IS NOT DISTINCT FROM t.q AND e.value_num IS NOT DISTINCT FROM t.v
             AND e.unit IS NOT DISTINCT FROM t.u AND e.meta_json::jsonb IS NOT DISTINCT FROM t.m::jsonb)` : ''}
        ON CONFLICT (slot_start_utc, series_key, source_kind)
        DO UPDATE SET quality = EXCLUDED.quality, value_num = ${valueExpr}, unit = EXCLUDED.unit, meta_json = ${metaExpr}, updated_at = now()
      `, [
        list.map((w) => w.slotStartUtc),
        list.map((w) => w.seriesKey),
        list.map((w) => w.sourceKind),
        list.map((w) => w.quality),
        list.map((w) => w.valueNum),
        list.map((w) => w.unit),
        list.map((w) => (w.meta == null ? null : JSON.stringify(w.meta)))
      ]);
    }
  }

  async function writeRawSamples(rows) {
    const client = await pool.connect();
    try {
      await client.query('BEGIN');
      // Phase 09.2 D-09: defensive metadata upsert. Any series_key the codebase
      // writes for the first time lands in series_metadata with source='unknown',
      // so the Explorer source-chip JOIN never has orphaned rows. Manual
      // reclassification (UPDATE series_metadata SET source='X' WHERE …) happens
      // out-of-band when an operator notices a grey chip in the UI. Inside the
      // existing transaction so a rollback on the timeseries INSERT also rolls
      // back the metadata row (no leak). $1 placeholder, no string concat
      // (T-09.2-INJ mitigation). ON CONFLICT DO NOTHING means re-writes of
      // known keys are a no-op (cheap, no UPDATE).
      // Nur neue Reihen, alle in einer Abfrage (unnest statt Schleife).
      const newKeys = [...new Set(rows.map((row) => row.seriesKey))].filter((k) => k != null && !knownSeriesKeys.has(k));
      if (newKeys.length) {
        await client.query(`
          INSERT INTO series_metadata (series_key, source)
          SELECT k, 'unknown' FROM unnest($1::text[]) AS k
          ON CONFLICT (series_key) DO NOTHING
        `, [newKeys]);
      }
      // T-0079 (P0-5): track which raw samples were genuinely INSERTed vs UPDATEd
      // on conflict (a replay/gap re-run). `RETURNING (xmax = 0)` is the standard
      // Postgres upsert discriminator — xmax = 0 ⇒ this txn inserted the row;
      // xmax != 0 ⇒ it was an ON CONFLICT update. Only newly-inserted samples feed
      // the accumulate-mode materialized-slot writes below, so re-processing the
      // same samples never double-counts the slot energy.
      //
      // Ein INSERT je Paket statt je Zeile (unnest ueber Spalten-Arrays): ein
      // Live-Schreibvorgang hat ~14 Zeilen, ein Nachladen Tausende. ON CONFLICT
      // darf dieselbe Zeile nicht zweimal treffen — doppelte Schluessel im Paket
      // werden vorher zusammengefasst: gespeichert wird der LETZTE Wert, als
      // "neu" zaehlt nur das ERSTE Vorkommen (genau wie frueher zeilenweise:
      // erstes INSERT, danach UPDATE).
      noteHistoryWrite(rows);
      const insertedFlags = new Array(rows.length).fill(false);
      const firstIndexByKey = new Map();
      const lastRowByKey = new Map();
      rows.forEach((row, i) => {
        const key = sampleKey(row.seriesKey, row.scope || 'live', row.source || 'local_poll', row.quality || 'raw', isoTimestamp(row.ts), Number(row.resolutionSeconds || 1));
        if (!firstIndexByKey.has(key)) firstIndexByKey.set(key, i);
        lastRowByKey.set(key, row);
      });
      const unique = await withoutUnchanged(client, [...lastRowByKey.values()]);
      for (let off = 0; off < unique.length; off += SAMPLE_INSERT_CHUNK) {
        const chunk = unique.slice(off, off + SAMPLE_INSERT_CHUNK);
        const res = await client.query(`
          INSERT INTO timeseries_samples
            (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, value_text, unit, meta_json)
          SELECT k, sc, so, q, ts, r, v, vt, u, m::jsonb
          FROM unnest($1::text[], $2::text[], $3::text[], $4::text[], $5::timestamptz[], $6::int[], $7::float8[], $8::text[], $9::text[], $10::text[])
            AS t(k, sc, so, q, ts, r, v, vt, u, m)
          ON CONFLICT (series_key, scope, source, quality, ts_utc, resolution_seconds)
          DO UPDATE SET value_num = EXCLUDED.value_num, value_text = EXCLUDED.value_text, unit = EXCLUDED.unit, meta_json = EXCLUDED.meta_json
          RETURNING series_key, scope, source, quality, ts_utc, resolution_seconds, (xmax = 0) AS inserted
        `, sampleColumns(chunk));
        for (const r of res.rows || []) {
          if (r.inserted !== true) continue;
          const idx = firstIndexByKey.get(sampleKey(r.series_key, r.scope, r.source, r.quality, isoTimestamp(r.ts_utc), Number(r.resolution_seconds)));
          if (idx !== undefined) insertedFlags[idx] = true;
        }
      }

      // Datenstufen: Feinwerte hinter dem Verdichter-Zeiger als Nachzügler
      // markieren (nur bei alten Zeitstempeln, sonst keine Abfrage; eigener
      // SAVEPOINT — fehlt die Tabelle, geht kein Messwert verloren).
      await markTierDirty(client, unique);

      await insertEnergySlots(client, buildMaterializedEnergySlotWrites(rows, (row, i) => insertedFlags[i] === true));

      await client.query('COMMIT');
      noteHistoryWrite(rows); // nach dem COMMIT noch einmal: Suchen, die währenddessen liefen (Codex 48a360c0 P2)
      for (const k of newKeys) knownSeriesKeys.add(k);
    } catch (error) {
      await client.query('ROLLBACK');
      throw error;
    } finally {
      client.release();
    }
  }

  /**
   * Proben speichern. Mit batchId (Schreibpuffer, services/live-minutes.js) gehen die eigenen 5-s-Live-Werte als
   * Minutenwerte und Energie in einer Transaktion samt Paket-Kennung in die Datenbank, alles andere wie bisher als
   * Einzelzeilen. Ohne batchId (Importe, PV-Strings, Preise) unverändert.
   * @param {Array<object>} rows
   * @param {{batchId?: string, pack?: Array<object>|null}} [opts]
   */
  async function writeSamples(rows, opts = {}) {
    if (!opts?.batchId) return writeRawSamples(rows);
    // Ein Paket bleibt auf dem Weg seines ersten Versuchs (opts.path, vom Puffer bei Wiederholungen mitgegeben): Kämen
    // die Tabellen zwischen zwei Versuchen dazu, zählte die Energie eines schon gespeicherten Pakets sonst doppelt.
    if (!opts.path) opts.path = (await refreshLiveTables()) ? 'minutes' : 'raw';
    if (opts.path === 'raw') return writeRawSamples(rows);
    const live = rows.filter(isMinuteRow);
    const other = rows.filter((row) => !isMinuteRow(row));
    if (other.length) await writeRawSamples(other);
    if (live.length || opts.pack?.length) return writeLiveBatch({ batchId: opts.batchId, rows: live, pack: opts.pack || null });
    return null;
  }

  // Tabellen der Minutenwerte da? Beim Start (server.js nach den Migrationen) und danach alle 10 Minuten, solange nicht.
  let liveTablesCheckedAt = 0;
  let liveTablesOk = false;
  async function refreshLiveTables({ force = false } = {}) {
    if (liveTablesOk && !force) return true;
    if (!force && Date.now() - liveTablesCheckedAt < 600_000) return false;
    liveTablesCheckedAt = Date.now();
    try { liveTablesOk = (await pool.query(LIVE_TABLES_SQL)).rows?.[0]?.ok === true; } catch { liveTablesOk = false; }
    setLiveTablesReady(liveTablesOk);
    return liveTablesOk;
  }

  // Nach einem Pakete-Schreiben räumt DVhub höchstens so oft alte Pakete und Kennungen auf.
  let liveCleanupAt = 0;

  /**
   * Eigene 5-s-Live-Werte als Minutenwerte, Energie und (optional) 15-min-Paket, in EINER Transaktion mit der
   * Paket-Kennung. Ist die Kennung schon gespeichert (Wiederholung nach einem Fehler, dessen COMMIT doch ankam),
   * ändert sich nichts.
   * @returns {Promise<{written: boolean, minutes: number, packRows: number}>}
   */
  async function writeLiveBatch({ batchId, rows, pack = null }) {
    const client = await pool.connect();
    try {
      await client.query('BEGIN');
      const fresh = await client.query(
        'INSERT INTO telemetry_live_batches (batch_id) VALUES ($1) ON CONFLICT (batch_id) DO NOTHING RETURNING 1', [String(batchId)]);
      if (!fresh.rows?.length) {
        await client.query('ROLLBACK');
        return { written: false, minutes: 0, packRows: 0 };
      }
      const minutes = aggregateMinutes(rows);
      if (minutes.length) {
        // Frühester direkt geschriebener Minutenwert, auch wenn ein älteres Paket erst später ankommt (Wiederholung).
        await client.query(
          `INSERT INTO telemetry_live_since AS s (id, started_at) VALUES ($1, $2)
           ON CONFLICT (id) DO UPDATE SET started_at = EXCLUDED.started_at WHERE EXCLUDED.started_at < s.started_at`,
          [LIVE_SOURCE, minutes.reduce((low, m) => (m.bucket_ts < low ? m.bucket_ts : low), minutes[0].bucket_ts)]);
        const newKeys = [...new Set(minutes.map((m) => m.series_key))].filter((k) => !knownSeriesKeys.has(k));
        if (newKeys.length) {
          await client.query(`INSERT INTO series_metadata (series_key, source)
            SELECT k, 'unknown' FROM unnest($1::text[]) AS k ON CONFLICT (series_key) DO NOTHING`, [newKeys]);
        }
        const col = (name) => minutes.map((m) => m[name]);
        // Eine Minute kann in zwei Paketen stehen (Beenden mitten in der Minute): dann zusammenführen.
        await client.query(`
          INSERT INTO ${TIER_1M_TABLE} AS t (series_key, scope, source, bucket_ts, n, n_num, value_sum, covered_s, res_min,
                                             value_avg, value_min, value_max, value_first, value_last, value_text, unit)
          SELECT * FROM unnest($1::text[], $2::text[], $3::text[], $4::timestamptz[], $5::int[], $6::int[], $7::float8[],
                               $8::float8[], $9::int[], $10::float8[], $11::float8[], $12::float8[], $13::float8[], $14::float8[],
                               $15::text[], $16::text[])
          ON CONFLICT (series_key, scope, source, bucket_ts) DO UPDATE SET
            n = t.n + EXCLUDED.n,
            n_num = t.n_num + EXCLUDED.n_num,
            value_sum = CASE WHEN t.value_sum IS NULL THEN EXCLUDED.value_sum WHEN EXCLUDED.value_sum IS NULL THEN t.value_sum
                             ELSE t.value_sum + EXCLUDED.value_sum END,
            covered_s = CASE WHEN t.covered_s IS NULL THEN EXCLUDED.covered_s WHEN EXCLUDED.covered_s IS NULL THEN t.covered_s
                             ELSE t.covered_s + EXCLUDED.covered_s END,
            res_min = LEAST(t.res_min, EXCLUDED.res_min),
            value_avg = CASE WHEN COALESCE(t.covered_s, 0) + COALESCE(EXCLUDED.covered_s, 0) > 0 THEN
                          (COALESCE(t.value_avg * t.covered_s, 0) + COALESCE(EXCLUDED.value_avg * EXCLUDED.covered_s, 0))
                          / (COALESCE(t.covered_s, 0) + COALESCE(EXCLUDED.covered_s, 0)) END,
            value_min = LEAST(t.value_min, EXCLUDED.value_min),
            value_max = GREATEST(t.value_max, EXCLUDED.value_max),
            value_first = COALESCE(t.value_first, EXCLUDED.value_first),
            value_last = COALESCE(EXCLUDED.value_last, t.value_last),
            value_text = COALESCE(EXCLUDED.value_text, t.value_text),
            unit = COALESCE(EXCLUDED.unit, t.unit)
        `, ['series_key', 'scope', 'source', 'bucket_ts', 'n', 'n_num', 'value_sum', 'covered_s', 'res_min', 'value_avg',
          'value_min', 'value_max', 'value_first', 'value_last', 'value_text', 'unit'].map(col));
        // Minuten hinter dem Zeiger der Datenstufen (Pakete nach einem Datenbank-Ausfall): Viertelstunde neu verdichten.
        await markTierDirty(client, minutes.map((m) => ({ ts: m.bucket_ts })));
      }
      await insertEnergySlots(client, buildMaterializedEnergySlotWrites(rows, () => true));
      let packed = 0;
      if (pack?.length) {
        // Schon als Einzelzeile gespeichert (Teil der Viertelstunde lief noch den alten Weg): nicht noch einmal ins Paket.
        const t0 = Math.min(...pack.map((row) => new Date(row.ts).getTime()));
        const t1 = Math.max(...pack.map((row) => new Date(row.ts).getTime()));
        const dup = await client.query(`SELECT series_key, ts_utc FROM timeseries_samples
          WHERE scope = 'live' AND source = 'local_poll' AND ts_utc >= $1 AND ts_utc <= $2
            AND resolution_seconds < 900`, [new Date(t0).toISOString(), new Date(t1).toISOString()]);
        if (dup.rows?.length) {
          const seen = new Set(dup.rows.map((r) => `${r.series_key}|${new Date(r.ts_utc).getTime()}`));
          pack = pack.filter((row) => !seen.has(`${row.seriesKey}|${new Date(row.ts).getTime()}`));
        }
      }
      if (pack?.length) {
        const times = pack.map((row) => new Date(row.ts).getTime());
        const first = Math.min(...times);
        await client.query(`INSERT INTO telemetry_raw_packs (bucket_start, first_ts, last_ts, rows, format, data)
          VALUES (date_bin(interval '15 minutes', $1::timestamptz, TIMESTAMPTZ '2000-01-01 00:00:00+00'), $1, $2, $3, $4, $5)`,
        [new Date(first).toISOString(), new Date(Math.max(...times)).toISOString(), pack.length, PACK_FORMAT, packRows(pack)]);
        packed = pack.length;
        if (Date.now() - liveCleanupAt > 3_600_000) {
          liveCleanupAt = Date.now();
          await client.query(`DELETE FROM telemetry_raw_packs WHERE bucket_start < now() - interval '${PACK_KEEP_DAYS} days'`);
          await client.query(`DELETE FROM telemetry_live_batches WHERE written_at < now() - interval '${BATCH_KEEP_DAYS} days'`);
        }
      }
      await client.query('COMMIT');
      for (const m of minutes) knownSeriesKeys.add(m.series_key);
      noteHistoryWrite(rows);
      return { written: true, minutes: minutes.length, packRows: packed };
    } catch (error) {
      await client.query('ROLLBACK').catch(() => {});
      throw error;
    } finally {
      client.release();
    }
  }

  /** Mehrere Ereignisse in einer Abfrage (gesammelte Steuerbefehle, siehe createControlEventBuffer). */
  async function writeControlEvents(events) {
    if (!events?.length) return;
    const col = (fn) => events.map((e) => fn(e) ?? null);
    await pool.query(`
      INSERT INTO control_events (event_type, target, value_num, value_text, reason, source, ts_utc, meta_json, actor_ip, actor_ua, actor_session)
      SELECT et, ta, v, vt, re, so, ts, m::jsonb, ip, ua, se
        FROM unnest($1::text[], $2::text[], $3::float8[], $4::text[], $5::text[], $6::text[], $7::timestamptz[], $8::text[], $9::text[], $10::text[], $11::text[])
          AS t(et, ta, v, vt, re, so, ts, m, ip, ua, se)
    `, [
      col((e) => e.eventType), col((e) => e.target), col((e) => e.valueNum),
      col((e) => e.valueText), col((e) => e.reason),
      col((e) => e.source || 'runtime'), col((e) => isoTimestamp(e.ts)),
      col((e) => (e.meta == null ? null : JSON.stringify(e.meta))),
      col((e) => e.actor_ip), col((e) => e.actor_ua), col((e) => e.actor_session)
    ]);
  }

  async function writeControlEvent(event) {
    // Plan 08-09 Task 1: persist actor_ip / actor_ua / actor_session into the
    // new columns added by migration 016. Backwards-compatible: callers that
    // do not pass actor fields get NULLs (no schema break).
    await pool.query(`
      INSERT INTO control_events (event_type, target, value_num, value_text, reason, source, ts_utc, meta_json, actor_ip, actor_ua, actor_session)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
    `, [
      event.eventType, event.target ?? null, event.valueNum ?? null,
      event.valueText ?? null, event.reason ?? null,
      event.source || 'runtime', isoTimestamp(event.ts),
      event.meta == null ? null : JSON.stringify(event.meta),
      event.actor_ip ?? null,
      event.actor_ua ?? null,
      event.actor_session ?? null
    ]);
  }

  // Plan 08-09 Task 1: durable mirror for pushLog() entries. Fire-and-forget
  // from server.js — failures are logged locally and never propagated, since
  // an audit-write failure must NEVER kill the request that triggered it.
  // M30 T13: Ergebnis zurückgeben (true = gespeichert, false = gescheitert, null = keine Datenbank). Aufrufer, die es
  // nicht brauchen, ignorieren es wie bisher.
  async function writeAuditEntry(entry) {
    if (!pool) return null;
    try {
      await pool.query(
        `INSERT INTO audit_log (ts_utc, event_type, payload, actor_ip, actor_ua, actor_session, severity)
         VALUES (NOW(), $1, $2::jsonb, $3, $4, $5, COALESCE($6, 'info'))`,
        [
          entry.eventType,
          JSON.stringify(entry.payload || {}),
          entry.actor_ip || null,
          entry.actor_ua || null,
          entry.actor_session || null,
          entry.severity || null,
        ]
      );
      return true;
    } catch (err) {
      // eslint-disable-next-line no-console
      console.error('[audit] writeAuditEntry failed', err.message);
      return false;
    }
  }

  // Plan 08-09 Task 2: persist manual /api/control/write entries to
  // exec.manual_overrides so regulators have a durable, structured log of
  // operator-initiated control writes (separate from the generic audit_log).
  // Maps plan-named columns to existing schema:
  //   - plan target           → existing target_key
  //   - plan ts_utc           → existing created_at
  //   - actor_ip/_ua/_session → new columns added by migration 016
  // site_id is left NULL (made nullable in migration 016) until a per-site
  // provisioning workflow lands. Best-effort: silently no-op if the exec
  // schema does not exist (single-tenant SQLite/early Postgres deployments).
  async function writeManualOverride({ target, value_num, ts_utc, actor_ip, actor_ua, actor_session, reason, created_by }) {
    if (!pool) return;
    try {
      // Defensive: check schema exists before attempting INSERT. avoids 42P01
      // errors when running against a Postgres that hasn't had Phase 8.1
      // migrations applied.
      const probe = await pool.query(
        `SELECT 1 FROM information_schema.tables
         WHERE table_schema = 'exec' AND table_name = 'manual_overrides' LIMIT 1`
      );
      if (probe.rows.length === 0) return;
      await pool.query(
        `INSERT INTO exec.manual_overrides
           (target_key, value_num, created_at, actor_ip, actor_ua, actor_session, reason, created_by)
         VALUES ($1, $2, COALESCE($3, NOW()), $4, $5, $6, $7, $8)`,
        [
          target,
          value_num,
          ts_utc ? isoTimestamp(ts_utc) : null,
          actor_ip || null,
          actor_ua || null,
          actor_session || null,
          reason || null,
          created_by || 'api_manual_write',
        ]
      );
    } catch (err) {
      // eslint-disable-next-line no-console
      console.error('[audit] writeManualOverride failed', err.message);
    }
  }

  async function writeScheduleSnapshot(snapshot) {
    await pool.query(`
      INSERT INTO schedule_snapshots (ts_utc, rules_json, default_grid_setpoint_w, default_charge_current_a, source)
      VALUES ($1, $2, $3, $4, $5)
    `, [
      isoTimestamp(snapshot.ts), JSON.stringify(snapshot.rules || []),
      snapshot.defaultGridSetpointW ?? null, snapshot.defaultChargeCurrentA ?? null,
      snapshot.source || 'runtime'
    ]);
  }

  async function writeOptimizerRun(run) {
    // Review 2026-06-10 (P2-12): the parent INSERT used to run on pool.query
    // (autocommit) BEFORE the series transaction — a failing series insert
    // rolled back the series but left an orphaned optimizer_runs row that
    // getLatestOptimizerRun() could then return without any series. Parent +
    // series now share one transaction.
    const client = await pool.connect();
    try {
      await client.query('BEGIN');
      const result = await client.query(`
        INSERT INTO optimizer_runs (optimizer, run_started_at, run_finished_at, status, input_json, result_json, source, external_run_id)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING id
      `, [
        run.optimizer, isoTimestamp(run.runStartedAt || new Date()),
        isoTimestamp(run.runFinishedAt || new Date()), run.status || 'applied',
        run.inputJson == null ? null : JSON.stringify(run.inputJson),
        run.resultJson == null ? null : JSON.stringify(run.resultJson),
        run.source || 'runtime', run.externalRunId ?? null
      ]);
      const rowId = Number(result.rows[0].id);
      for (const row of (run.series || [])) {
        await client.query(`
          INSERT INTO optimizer_run_series (optimizer_run_id, series_key, scope, ts_utc, resolution_seconds, value_num, unit)
          VALUES ($1, $2, $3, $4, $5, $6, $7)
        `, [rowId, row.seriesKey, row.scope || 'output', isoTimestamp(row.ts), Number(row.resolutionSeconds || 3600), row.value == null ? null : Number(row.value), row.unit ?? null]);
      }
      await client.query('COMMIT');
      return rowId;
    } catch (error) {
      await client.query('ROLLBACK');
      throw error;
    } finally {
      client.release();
    }
  }

  async function writeImportJob(job) {
    const result = await pool.query(`
      INSERT INTO import_jobs (job_type, started_at, finished_at, status, requested_from, requested_to, imported_rows, source_account, meta_json)
      VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
      RETURNING id
    `, [
      job.jobType, isoTimestamp(job.startedAt || new Date()),
      isoTimestamp(job.finishedAt || new Date()), job.status || 'completed',
      job.requestedFrom ?? null, job.requestedTo ?? null,
      Number(job.importedRows || 0), job.sourceAccount ?? null,
      job.meta == null ? null : JSON.stringify(job.meta)
    ]);
    return Number(result.rows[0].id);
  }

  // buildRollups is a no-op — TimescaleDB continuous aggregates handle this
  async function buildRollups() {
    return { inserted: 0 };
  }

  // cleanupRawSamples is a no-op — TimescaleDB retention policy handles this
  async function cleanupRawSamples() {
    return 0;
  }

  async function getTelemetryBounds() {
    const result = await pool.query(`
      SELECT LEAST(MIN(ts_utc), ${liveMinuteBoundSql('MIN')}) AS earliest,
             GREATEST(MAX(ts_utc), ${liveMinuteBoundSql('MAX')}) AS latest
      FROM timeseries_samples
      WHERE series_key NOT LIKE 'price_%'
    `);
    const row = result.rows[0];
    return {
      earliest: row?.earliest ? new Date(row.earliest).toISOString() : null,
      latest: row?.latest ? new Date(row.latest).toISOString() : null
    };
  }

  // Fehlende Preise je 15-min-Slot — vollständig in SQL (2026-10-01): früher
  // holte das alle Zeitstempel der Mess- UND Preisreihen nach DVhub (ohne
  // Zeitgrenze Millionen Zeilen, mehrere 100 MB Speicher) und verglich in JS.
  // Jetzt liefert die Datenbank nur die Slots mit Messdaten, aber ohne Preis.
  async function listMissingPriceBuckets({ start = null, end = null, seriesKeys = ['grid_import_w', 'grid_export_w', 'grid_total_w', 'pv_total_w', 'battery_power_w'] } = {}) {
    const keys = Array.isArray(seriesKeys) && seriesKeys.length ? seriesKeys : ['grid_import_w', 'grid_export_w', 'grid_total_w', 'pv_total_w', 'battery_power_w'];
    const bucket = `${DEFAULT_PRICE_BUCKET_SECONDS} seconds`;
    const origin = "TIMESTAMPTZ '2000-01-01 00:00:00+00'";
    const params = [keys, start ? isoTimestamp(start) : null, end ? isoTimestamp(end) : null];
    const range = (col) => `($2::timestamptz IS NULL OR ${col} >= $2) AND ($3::timestamptz IS NULL OR ${col} < $3)`;
    const res = await pool.query(`
      WITH measured AS (
        SELECT DISTINCT date_bin('${bucket}', ts_utc, ${origin}) AS b
          FROM timeseries_samples WHERE series_key = ANY($1::text[]) AND ${range('ts_utc')}
        UNION
        SELECT DISTINCT date_bin('${bucket}', slot_start_utc, ${origin})
          FROM energy_slots_15m WHERE series_key = ANY($1::text[]) AND ${range('slot_start_utc')}
      ), ${hourlyPriceExpansionCteSql({
        seriesKey: 'price_ct_kwh',
        // Eine Stunde Rand fuer die Nachbarn am Bereichsrand.
        rangeSql: "($2::timestamptz IS NULL OR ts_utc >= $2::timestamptz - interval '1 hour') AND ($3::timestamptz IS NULL OR ts_utc < $3::timestamptz + interval '1 hour')"
      })}, priced AS (
        -- Stundenpreise (vor 10/2025) decken auch :15/:30/:45 ihrer Stunde.
        SELECT DISTINCT date_bin('${bucket}', ts, ${origin}) AS b FROM price_expanded
      )
      SELECT m.b FROM measured m LEFT JOIN priced p ON p.b = m.b WHERE p.b IS NULL ORDER BY m.b`, params);
    return (res.rows || []).map((r) => bucketIso(r.b, DEFAULT_PRICE_BUCKET_SECONDS));
  }

  // T-MPPT-TELEMETRY: materialisierte 15-min-Slots einzelner Reihen (kWh), roh.
  // Für den pvnode-Export je MPPT: liefert je (Slot, Reihe) genau EINE Quelle
  // (Reihenfolge sourceKinds), nie ein Mittel aus mehreren. Langzeit-Tier
  // (energy_slots_15m hält Jahre, der Rohdaten-Tier nur Wochen) — deshalb hier
  // und nicht über querySeries.
  async function readMaterializedSeries({ seriesKeys, start, end, sourceKinds = ['local_live', 'vrm_import'] }) {
    const keys = (Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys]).map((k) => String(k || '').trim()).filter(Boolean);
    if (!keys.length) return [];
    const kinds = (Array.isArray(sourceKinds) ? sourceKinds : [sourceKinds]).map((k) => String(k || '').trim()).filter(Boolean);
    const params = [keys, isoTimestamp(start), isoTimestamp(end)];
    let kindClause = '';
    if (kinds.length) {
      params.push(kinds);
      kindClause = ` AND source_kind = ANY($${params.length}::text[])`;
    }
    const res = await pool.query(`
      SELECT slot_start_utc, series_key, source_kind, value_num, unit
      FROM energy_slots_15m
      WHERE series_key = ANY($1::text[])
        AND slot_start_utc >= $2 AND slot_start_utc < $3
        AND value_num IS NOT NULL
        ${kindClause}
      ORDER BY slot_start_utc ASC, series_key ASC
    `, params);
    return dedupeMaterializedSeries(res.rows.map((r) => ({
      seriesKey: r.series_key,
      ts: r.slot_start_utc instanceof Date ? r.slot_start_utc.toISOString() : new Date(r.slot_start_utc).toISOString(),
      sourceKind: r.source_kind,
      kWh: Number(r.value_num),
      unit: r.unit || 'kWh'
    })), kinds);
  }

  async function listAggregatedEnergySlots({ start, end, bucketSeconds = DEFAULT_PRICE_BUCKET_SECONDS, scopes = null }) {
    const scopeList = Array.isArray(scopes) ? scopes.map((s) => String(s || '').trim()).filter(Boolean) : [];
    const params = [isoTimestamp(start), isoTimestamp(end)];
    let scopeClause = '';
    if (scopeList.length) {
      scopeClause = ` AND scope IN (${scopeList.map((_, i) => `$${i + 3}`).join(', ')})`;
      params.push(...scopeList);
    }

    const energySeries = [
      'grid_import_w', 'grid_export_w', 'grid_total_w', 'pv_total_w', 'pv_ac_w',
      'battery_power_w', 'battery_charge_w', 'battery_discharge_w', 'load_power_w',
      'vrm_solar_yield_w', 'vrm_site_consumption_w', 'vrm_grid_import_ref_w', 'vrm_grid_export_ref_w',
      'vrm_consumption_input_w', 'vrm_consumption_output_w', 'self_consumption_w',
      'solar_direct_use_w', 'solar_to_battery_w', 'solar_to_grid_w',
      'grid_direct_use_w', 'grid_to_battery_w', 'battery_direct_use_w', 'battery_to_grid_w',
      ...SECOND_BATTERY_SERIES
    ];
    const seriesPlaceholders = energySeries.map((_, i) => `$${params.length + i + 1}`).join(', ');
    params.push(...energySeries);

    const result = await pool.query(`
      SELECT series_key, scope, ts_utc, weight_s AS resolution_seconds, value_num, meta_json
      FROM ${fineFrom()}
      WHERE series_key IN (${seriesPlaceholders})
        AND value_num IS NOT NULL
        AND ts_utc >= $1 AND ts_utc < $2
        ${scopeClause}
      ORDER BY ts_utc ASC
    `, params);

    const buckets = new Map();
    for (const row of result.rows) {
      const ts = bucketIso(row.ts_utc, bucketSeconds);
      const bucket = buckets.get(ts) || new Map();
      const entries = bucket.get(row.series_key) || [];
      entries.push(row);
      bucket.set(row.series_key, entries);
      buckets.set(ts, bucket);
    }

    return [...buckets.entries()]
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([ts, bucket]) => {
        // Je Reihe EINE Quelle (eigene Werte zuerst, VRM fuellt auf), nie gemittelt.
        const chosenEntries = (seriesKey) => chooseRawEntries(bucket.get(seriesKey), bucketSeconds);
        const energyForSeries = (seriesKey) => {
          const avgPower = weightedAverage(chosenEntries(seriesKey));
          if (!Number.isFinite(avgPower)) return 0;
          return roundKwh((avgPower * bucketSeconds) / 3600000);
        };
        const flagsForSeries = (seriesKey) => {
          const entries = chosenEntries(seriesKey);
          const meta = entries.map((entry) => parseMetaJson(entry.meta_json)).filter(Boolean);
          return {
            estimated: meta.some((item) => item.provenance === 'estimated'),
            incomplete: meta.some((item) => item.incomplete === true)
          };
        };
        const trackedSeries = ['grid_import_w', 'grid_export_w', 'pv_total_w', 'battery_power_w', 'battery_charge_w', 'battery_discharge_w', 'load_power_w'];
        const estimatedSeriesKeys = dropExactBatteryPower(trackedSeries.filter((sk) => flagsForSeries(sk).estimated), {
          powerKind: rawEntriesKind(chosenEntries('battery_power_w')),
          chargeKind: rawEntriesKind(chosenEntries('battery_charge_w')),
          dischargeKind: rawEntriesKind(chosenEntries('battery_discharge_w'))
        });
        const incompleteSeriesKeys = trackedSeries.filter((sk) => flagsForSeries(sk).incomplete);
        return {
          ts,
          importKwh: energyForSeries('grid_import_w'), exportKwh: energyForSeries('grid_export_w'),
          gridKwh: energyForSeries('grid_total_w'), pvKwh: energyForSeries('pv_total_w'),
          pvAcKwh: energyForSeries('pv_ac_w'), batteryKwh: energyForSeries('battery_power_w'),
          batteryChargeKwh: energyForSeries('battery_charge_w'), batteryDischargeKwh: energyForSeries('battery_discharge_w'),
          loadKwh: energyForSeries('load_power_w'),
          vrmSolarYieldKwh: energyForSeries('vrm_solar_yield_w'), vrmSiteConsumptionKwh: energyForSeries('vrm_site_consumption_w'),
          vrmGridImportRefKwh: energyForSeries('vrm_grid_import_ref_w'), vrmGridExportRefKwh: energyForSeries('vrm_grid_export_ref_w'),
          vrmConsumptionInputKwh: energyForSeries('vrm_consumption_input_w'), vrmConsumptionOutputKwh: energyForSeries('vrm_consumption_output_w'),
          selfConsumptionKwh: energyForSeries('self_consumption_w'),
          solarDirectUseKwh: energyForSeries('solar_direct_use_w'), solarToBatteryKwh: energyForSeries('solar_to_battery_w'),
          solarToGridKwh: energyForSeries('solar_to_grid_w'), gridDirectUseKwh: energyForSeries('grid_direct_use_w'),
          gridToBatteryKwh: energyForSeries('grid_to_battery_w'), batteryDirectUseKwh: energyForSeries('battery_direct_use_w'),
          batteryToGridKwh: energyForSeries('battery_to_grid_w'),
          ...secondBatteryKwhFields(energyForSeries, rawBucketHasVrmFlows(bucket, bucketSeconds)),
          batteryFlowsVrm: rawBucketHasVrmFlows(bucket, bucketSeconds, BATTERY_FLOW_SERIES),
          estimated: estimatedSeriesKeys.length > 0, incomplete: incompleteSeriesKeys.length > 0,
          estimatedSeriesCount: estimatedSeriesKeys.length, incompleteSeriesCount: incompleteSeriesKeys.length,
          estimatedSeriesKeys, incompleteSeriesKeys
        };
      });
  }

  /**
   * Prüfwert der Rohdaten je Abschnitt (für die vorberechnete Historie).
   * boundaries = aufsteigende UTC-Grenzen; Abschnitt i = [b[i], b[i+1]).
   * Je Abschnitt: Anzahl + letztes updated_at der 15-min-Energiewerte (gleiche
   * Reihen und Quellen wie listMaterializedEnergySlots) und Anzahl + Summe +
   * letztes created_at der Preise. slotRows = 0 ⇒ der Abschnitt hat keine Slots.
   * @returns {Promise<Array<{slotRows:number, fp:string}>>}
   */
  // Die Prüfwert-Abfragen zählen alle Zeilen der Abschnitte (eHive: ~8 s für
  // neun Monate). Abgeschlossene Monate ändern sich nur, wenn nachträglich in
  // sie geschrieben wird — und alles Schreiben läuft über diesen Prozess
  // (writeSamples). Darum gemerkt, und verworfen, sobald ein Schreibvorgang
  // einen gemerkten Zeitraum trifft. Die Frist ist nur die Rückfallebene für
  // Änderungen an dieser Funktion vorbei (z. B. Aufräumen alter Rohwerte).
  const FINGERPRINT_MEMO_TTL_MS = 6 * 3600_000;
  const fingerprintMemo = new Map(); // key -> { at, value }
  let fingerprintMemoEndMs = 0;      // spätestes Ende aller gemerkten Zeiträume
  function noteHistoryWrite(rows) {
    let earliest = Infinity;
    for (const row of rows) { const t = new Date(row.ts).getTime(); if (t < earliest) earliest = t; }
    // Schreiben in die Vergangenheit: laufende Anfangswert-Suchen dürfen ihr Ergebnis nicht mehr merken
    // (sie sehen evtl. noch den Stand vor dem COMMIT, Codex 48a360c0 P2). Live-Schreiben (jüngste Stunde)
    // betrifft keinen gemerkten Wert (die liegen alle ≥ 1 h zurück).
    if (earliest < Date.now() - 3600_000) historyWriteGen += 1;
    // <=: auch ein Schreiben genau auf den gefundenen Zeitpunkt (bzw. in seine Stufe) kann ihn ändern (P3).
    for (const [k, v] of boundaryStartMemo) if (earliest <= v.foundMs) boundaryStartMemo.delete(k);
    if (fingerprintMemo.size === 0) return;
    for (const row of rows) {
      const t = new Date(row.ts).getTime();
      if (Number.isFinite(t) && t < fingerprintMemoEndMs) {
        fingerprintMemo.clear();
        fingerprintMemoEndMs = 0;
        return;
      }
    }
  }

  async function historySectionFingerprints({ boundaries, sourceKinds = ['vrm_import', 'local_live'] }) {
    const bounds = (Array.isArray(boundaries) ? boundaries : []).map((b) => isoTimestamp(b));
    const sections = Math.max(0, bounds.length - 1);
    if (sections === 0) return [];
    const memoKey = `${bounds.join(',')}|${sourceKinds.join(',')}`;
    const memo = fingerprintMemo.get(memoKey);
    if (memo && Date.now() - memo.at < FINGERPRINT_MEMO_TTL_MS) return memo.value;
    const value = await queryHistorySectionFingerprints(bounds, sections, sourceKinds);
    if (fingerprintMemo.size >= 32) fingerprintMemo.clear();
    fingerprintMemo.set(memoKey, { at: Date.now(), value });
    fingerprintMemoEndMs = Math.max(fingerprintMemoEndMs, new Date(bounds[bounds.length - 1]).getTime());
    return value;
  }

  async function queryHistorySectionFingerprints(bounds, sections, sourceKinds) {
    const out = Array.from({ length: sections }, () => ({ slotRows: 0, fp: '0||0||' }));
    const first = bounds[0];
    const last = bounds[bounds.length - 1];
    const [energy, prices] = await Promise.all([
      pool.query(`
        SELECT width_bucket(slot_start_utc, $1::timestamptz[]) AS section,
               COUNT(*)::bigint AS n,
               (EXTRACT(EPOCH FROM MAX(updated_at)) * 1000000)::bigint AS last_us
        FROM energy_slots_15m
        WHERE series_key = ANY($2::text[])
          AND slot_start_utc >= $3 AND slot_start_utc < $4
          AND source_kind = ANY($5::text[])
        GROUP BY 1
      `, [bounds, [...MATERIALIZED_ENERGY_SERIES], first, last, sourceKinds]),
      pool.query(`
        SELECT width_bucket(ts_utc, $1::timestamptz[]) AS section,
               COUNT(*)::bigint AS n,
               SUM(value_num::numeric)::text AS total,
               (EXTRACT(EPOCH FROM MAX(created_at)) * 1000000)::bigint AS last_us
        FROM timeseries_samples
        WHERE series_key IN ('price_ct_kwh', 'price_eur_mwh', 'tariff_import_ct_kwh')
          AND value_num IS NOT NULL
          AND ts_utc >= $2 AND ts_utc < $3
        GROUP BY 1
      `, [bounds, first, last])
    ]);
    const parts = out.map(() => ({ e: '0|', p: '0||' }));
    for (const row of energy.rows) {
      const i = Number(row.section) - 1;
      if (i < 0 || i >= sections) continue;
      out[i].slotRows = Number(row.n);
      parts[i].e = `${row.n}|${row.last_us}`;
    }
    for (const row of prices.rows) {
      const i = Number(row.section) - 1;
      if (i < 0 || i >= sections) continue;
      parts[i].p = `${row.n}|${row.total}|${row.last_us}`;
    }
    for (let i = 0; i < sections; i++) out[i].fp = `${parts[i].e}|${parts[i].p}`;
    return out;
  }

  /** Alle abgelegten Rechenstände, deren Schlüssel mit prefix beginnt. */
  async function getHistoryCacheEntries(prefix) {
    const result = await pool.query(
      `SELECT cache_key, fingerprint, payload FROM history_summary_cache
       WHERE starts_with(cache_key, $1)`,
      [String(prefix)]
    );
    return new Map(result.rows.map((row) => [row.cache_key, { fingerprint: row.fingerprint, payload: row.payload }]));
  }

  async function putHistoryCacheEntry(cacheKey, fingerprint, payload) {
    await pool.query(
      `INSERT INTO history_summary_cache (cache_key, fingerprint, payload, updated_at)
       VALUES ($1, $2, $3, now())
       ON CONFLICT (cache_key)
       DO UPDATE SET fingerprint = EXCLUDED.fingerprint, payload = EXCLUDED.payload, updated_at = now()`,
      [String(cacheKey), String(fingerprint), payload]
    );
  }

  // Eine Reihe roh lesen (z. B. tariff_import_ct_kwh, Bezugspreis vom
  // Stromanbieter: ~35 000 Zeilen je Jahr) — ohne Zeitgrenzen alles.
  async function listSeriesSamples({ seriesKey, scope = null, start = null, end = null, limit = 500000 } = {}) {
    const result = await pool.query(`
      SELECT ts_utc, source, resolution_seconds, value_num
      FROM ${fineFrom()}
      WHERE series_key = $1
        AND ($2::text IS NULL OR scope = $2)
        AND ($3::timestamptz IS NULL OR ts_utc >= $3)
        AND ($4::timestamptz IS NULL OR ts_utc < $4)
        AND value_num IS NOT NULL
      ORDER BY ts_utc ASC
      LIMIT $5
    `, [String(seriesKey), scope, start ? isoTimestamp(start) : null, end ? isoTimestamp(end) : null, Number(limit)]);
    return result.rows.map((row) => ({
      ts: new Date(row.ts_utc).toISOString(),
      source: row.source,
      resolutionSeconds: Number(row.resolution_seconds),
      value: Number(row.value_num)
    }));
  }

  async function listPriceSlots({ start, end, bucketSeconds = DEFAULT_PRICE_BUCKET_SECONDS }) {
    // Eine Stunde Rand: Stundenpreise (vor 10/2025) brauchen ihre Nachbarn, und
    // ein :00-Preis vor `start` deckt noch :15/:30/:45 (expandHourlyPriceRows).
    const startMs = new Date(isoTimestamp(start)).getTime();
    const endMs = new Date(isoTimestamp(end)).getTime();
    const result = await pool.query(`
      SELECT series_key, ts_utc, resolution_seconds, value_num
      FROM timeseries_samples
      WHERE series_key IN ('price_ct_kwh', 'price_eur_mwh')
        AND value_num IS NOT NULL
        AND ts_utc >= $1 AND ts_utc < $2
      ORDER BY ts_utc ASC
    `, [new Date(startMs - PRICE_COVERAGE_PAD_MS).toISOString(), new Date(endMs + PRICE_COVERAGE_PAD_MS).toISOString()]);

    const buckets = new Map();
    for (const row of expandHourlyPriceRows(result.rows)) {
      const rowMs = new Date(row.ts_utc).getTime();
      if (!(rowMs >= startMs && rowMs < endMs)) continue;
      const ts = bucketIso(row.ts_utc, bucketSeconds);
      const bucket = buckets.get(ts) || new Map();
      const entries = bucket.get(row.series_key) || [];
      entries.push(row);
      bucket.set(row.series_key, entries);
      buckets.set(ts, bucket);
    }

    return [...buckets.entries()]
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([ts, bucket]) => ({
        ts,
        priceCtKwh: weightedAverage(bucket.get('price_ct_kwh') || []),
        priceEurMwh: weightedAverage(bucket.get('price_eur_mwh') || [])
      }))
      .filter((row) => row.priceCtKwh != null || row.priceEurMwh != null);
  }

  // Pivots per slot IN POSTGRES rather than shipping one row per
  // (slot, series, source) and folding them in JS.
  //
  // The table holds ~35 rows per 15-minute slot (24 series × sources), so a
  // single year meant ~725k rows on the wire and ~725k driver row objects to
  // yield ~24k slots. Measured on prod that was ~11.5s of query+transfer and
  // several hundred MB resident — the reason a Jahr/Alle report ran for ~20s
  // and, for 'Alle', exhausted RAM. GROUP BY slot_start_utc returns ONE row per
  // slot instead, so the row count matches the answer size (~30x fewer).
  //
  // Source preference is reproduced exactly: ROW_NUMBER over
  // array_position(preferred, source_kind) picks the same row the JS loop's
  // first-match-wins did, and every value/flag aggregate reads only rn=1 rows.
  // Davor (05.11.2026, Entscheidung B): ein vollstaendig abgedeckter eigener
  // Wert (local_live, energy-source-rule.js) gewinnt immer — wie pickSlotSourceRow.
  // The kind sets deliberately ignore series outside MATERIALIZED_SLOT_FIELDS
  // (see that constant) so they stay identical to the JS behaviour.
  async function listMaterializedEnergySlots({ start, end, sourceKinds = ['vrm_import', 'local_live'] }) {
    const preferredSourceKinds = Array.isArray(sourceKinds) ? sourceKinds.map((k) => String(k || '').trim()).filter(Boolean) : ['vrm_import', 'local_live'];
    const seriesList = [...MATERIALIZED_ENERGY_SERIES];
    // $1 series list, $2 start, $3 end, $4 preferred source kinds (ordered),
    // $5 the read-out series (kind sets + flags ignore everything else).
    const params = [
      seriesList,
      isoTimestamp(start),
      isoTimestamp(end),
      preferredSourceKinds,
      MATERIALIZED_SLOT_FIELDS.map(([, seriesKey]) => seriesKey),
      MATERIALIZED_TRACKED_SERIES,
      PRIMARY_FLOW_SERIES,
      BATTERY_FLOW_SERIES
    ];

    const valueColumns = MATERIALIZED_SLOT_FIELDS
      .map(([, seriesKey]) => `MAX(value_num) FILTER (WHERE rn = 1 AND series_key = '${seriesKey}') AS "${seriesKey}"`)
      .join(',\n        ');

    const result = await pool.query(`
      WITH ranked AS (
        SELECT slot_start_utc, series_key, source_kind, value_num, meta_json,
               ROW_NUMBER() OVER (
                 PARTITION BY slot_start_utc, series_key
                 ORDER BY CASE WHEN source_kind = 'local_live' AND ${localCoverageCompleteSql('meta_json')} THEN 0 ELSE 1 END,
                   array_position($4::text[], source_kind)
               ) AS rn
        FROM energy_slots_15m
        WHERE series_key = ANY($1::text[])
          AND slot_start_utc >= $2
          AND slot_start_utc < $3
          AND source_kind = ANY($4::text[])
      )
      SELECT slot_start_utc,
        ${valueColumns},
        array_agg(DISTINCT source_kind) FILTER (WHERE series_key = ANY($5::text[])) AS available_kinds,
        -- Quirk preserved from the JS pivot, which the golden-diff surfaced:
        -- 'sourceKind' is narrower than 'sourceKinds'. In the original the
        -- overall kind was computed BEFORE the returned object literal, so at
        -- that point only the 7 tracked series had been picked (via the
        -- estimated/incomplete flag pass); the other 16 (22 with the second
        -- battery, 21.10.2026) were picked later, while
        -- the literal was being evaluated, and so never influenced it. Widening
        -- this to all 29 read-out series would flip many slots from a concrete
        -- kind to 'mixed', so selected_kinds stays scoped to the tracked series
        -- ($6) while available_kinds ($5) covers all of them.
        array_agg(DISTINCT source_kind) FILTER (WHERE rn = 1 AND series_key = ANY($6::text[])) AS selected_kinds,
        -- Akku 2 (21.10.2026): kommt eine Hauptreihe ($7) aus dem VRM-Import,
        -- gelten die lokalen Akku-2-Reihen des Slots nicht (siehe PRIMARY_FLOW_SERIES).
        COALESCE(bool_or(rn = 1 AND source_kind = 'vrm_import' AND series_key = ANY($7::text[])), false) AS vrm_selected,
        -- Akku-Flüsse ($8) aus dem VRM-Import: schon AC-normiert (T13, Codex 013298c7).
        COALESCE(bool_or(rn = 1 AND source_kind = 'vrm_import' AND series_key = ANY($8::text[])), false) AS battery_vrm,
        array_agg(series_key) FILTER (
          WHERE rn = 1 AND (meta_json::jsonb ->> 'estimated') = 'true'
        ) AS estimated_keys,
        -- Quelle der gewählten Akku-Zeilen (Akku-Leistung exakt nur bei gleicher Quelle, Codex 1a99e33d P2).
        array_agg(series_key || '=' || source_kind) FILTER (
          WHERE rn = 1 AND series_key IN ('battery_power_w', 'battery_charge_w', 'battery_discharge_w')
        ) AS battery_kinds,
        array_agg(series_key) FILTER (
          WHERE rn = 1 AND (meta_json::jsonb ->> 'incomplete') = 'true'
        ) AS incomplete_keys
      FROM ranked
      GROUP BY slot_start_utc
      ORDER BY slot_start_utc ASC
    `, params);

    return result.rows.map((row) => {
      const availableSourceKinds = (row.available_kinds || []).slice().sort();
      const selectedKinds = row.selected_kinds || [];
      // Same rule as the JS pivot: one kind across all picked series names it,
      // several make the slot 'mixed', none (no data at all) leaves it null.
      const overallSourceKind = selectedKinds.length === 1
        ? selectedKinds[0]
        : (selectedKinds.length > 1 ? 'mixed' : null);
      // Re-derive in MATERIALIZED_TRACKED_SERIES order — array_agg order is
      // not guaranteed, and the emitted arrays are order-sensitive.
      const estimatedSet = new Set(row.estimated_keys || []);
      const batteryKinds = new Map((row.battery_kinds || []).map((entry) => {
        const at = String(entry).indexOf('=');
        return [String(entry).slice(0, at), String(entry).slice(at + 1)];
      }));
      const incompleteSet = new Set(row.incomplete_keys || []);
      const estimatedSeriesKeys = dropExactBatteryPower(MATERIALIZED_TRACKED_SERIES.filter((sk) => estimatedSet.has(sk)), {
        powerKind: batteryKinds.get('battery_power_w') ?? null,
        chargeKind: batteryKinds.get('battery_charge_w') ?? null,
        dischargeKind: batteryKinds.get('battery_discharge_w') ?? null
      });
      const incompleteSeriesKeys = MATERIALIZED_TRACKED_SERIES.filter((sk) => incompleteSet.has(sk));
      const slot = {
        ts: new Date(row.slot_start_utc).toISOString(),
        sourceKind: overallSourceKind,
        sourceKinds: availableSourceKinds,
        estimated: estimatedSeriesKeys.length > 0,
        incomplete: incompleteSeriesKeys.length > 0,
        estimatedSeriesCount: estimatedSeriesKeys.length,
        incompleteSeriesCount: incompleteSeriesKeys.length,
        estimatedSeriesKeys,
        incompleteSeriesKeys
      };
      for (const [field, seriesKey] of MATERIALIZED_SLOT_FIELDS) {
        slot[field] = Number(row[seriesKey] || 0);
      }
      slot.batteryFlowsVrm = row.battery_vrm === true;
      if (row.vrm_selected === true) {
        for (const [field] of SECOND_BATTERY_SLOT_FIELDS) slot[field] = 0;
        slot.vrmFlows = true;
      }
      return slot;
    });
  }

  async function listMaterializedEnergySlotsJsPivot({ start, end, sourceKinds = ['vrm_import', 'local_live'] }) {
    const preferredSourceKinds = Array.isArray(sourceKinds) ? sourceKinds.map((k) => String(k || '').trim()).filter(Boolean) : ['vrm_import', 'local_live'];
    const seriesList = [...MATERIALIZED_ENERGY_SERIES];
    const params = [...seriesList, isoTimestamp(start), isoTimestamp(end), ...preferredSourceKinds];
    const seriesPlaceholders = seriesList.map((_, i) => `$${i + 1}`).join(', ');
    const sourceOffset = seriesList.length + 2;
    const sourcePlaceholders = preferredSourceKinds.map((_, i) => `$${sourceOffset + i + 1}`).join(', ');

    const result = await pool.query(`
      SELECT slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json
      FROM energy_slots_15m
      WHERE series_key IN (${seriesPlaceholders})
        AND slot_start_utc >= $${seriesList.length + 1}
        AND slot_start_utc < $${seriesList.length + 2}
        AND source_kind IN (${sourcePlaceholders})
      ORDER BY slot_start_utc ASC, series_key ASC, source_kind ASC
    `, params);

    const buckets = new Map();
    for (const row of result.rows) {
      const tsKey = new Date(row.slot_start_utc).toISOString();
      const bucket = buckets.get(tsKey) || new Map();
      const bySeries = bucket.get(row.series_key) || new Map();
      bySeries.set(row.source_kind, row);
      bucket.set(row.series_key, bySeries);
      buckets.set(tsKey, bucket);
    }

    return [...buckets.entries()]
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([ts, bucket]) => {
        const selectedSourceKinds = new Set();
        const availableSourceKinds = new Set();
        // Vollstaendiger eigener Wert zuerst, sonst die Reihenfolge preferredSourceKinds.
        const pickSeriesRow = (seriesKey) => {
          const bySource = bucket.get(seriesKey);
          if (!bySource) return null;
          const row = pickSlotSourceRow(bySource, preferredSourceKinds);
          if (row) { selectedSourceKinds.add(row.source_kind); for (const key of bySource.keys()) availableSourceKinds.add(key); }
          return row;
        };
        const energyForSeries = (seriesKey) => Number(pickSeriesRow(seriesKey)?.value_num || 0);
        const flagsForSeries = (seriesKey) => {
          const meta = parseMetaJson(pickSeriesRow(seriesKey)?.meta_json);
          return { estimated: meta?.estimated === true, incomplete: meta?.incomplete === true };
        };
        const trackedSeries = ['grid_import_w', 'grid_export_w', 'pv_total_w', 'battery_power_w', 'battery_charge_w', 'battery_discharge_w', 'load_power_w'];
        const estimatedSeriesKeys = dropExactBatteryPower(trackedSeries.filter((sk) => flagsForSeries(sk).estimated), {
          powerKind: pickSeriesRow('battery_power_w')?.source_kind ?? null,
          chargeKind: pickSeriesRow('battery_charge_w')?.source_kind ?? null,
          dischargeKind: pickSeriesRow('battery_discharge_w')?.source_kind ?? null
        });
        const incompleteSeriesKeys = trackedSeries.filter((sk) => flagsForSeries(sk).incomplete);
        const selectedKinds = [...selectedSourceKinds];
        const overallSourceKind = selectedKinds.length === 1 ? selectedKinds[0] : (selectedKinds.length > 1 ? 'mixed' : null);
        return {
          ts, importKwh: energyForSeries('grid_import_w'), exportKwh: energyForSeries('grid_export_w'),
          gridKwh: energyForSeries('grid_total_w'), pvKwh: energyForSeries('pv_total_w'), pvAcKwh: energyForSeries('pv_ac_w'),
          batteryKwh: energyForSeries('battery_power_w'), batteryChargeKwh: energyForSeries('battery_charge_w'),
          batteryDischargeKwh: energyForSeries('battery_discharge_w'), loadKwh: energyForSeries('load_power_w'),
          vrmSolarYieldKwh: energyForSeries('vrm_solar_yield_w'), vrmSiteConsumptionKwh: energyForSeries('vrm_site_consumption_w'),
          vrmGridImportRefKwh: energyForSeries('vrm_grid_import_ref_w'), vrmGridExportRefKwh: energyForSeries('vrm_grid_export_ref_w'),
          vrmConsumptionInputKwh: energyForSeries('vrm_consumption_input_w'), vrmConsumptionOutputKwh: energyForSeries('vrm_consumption_output_w'),
          selfConsumptionKwh: energyForSeries('self_consumption_w'),
          solarDirectUseKwh: energyForSeries('solar_direct_use_w'), solarToBatteryKwh: energyForSeries('solar_to_battery_w'),
          solarToGridKwh: energyForSeries('solar_to_grid_w'), gridDirectUseKwh: energyForSeries('grid_direct_use_w'),
          gridToBatteryKwh: energyForSeries('grid_to_battery_w'), batteryDirectUseKwh: energyForSeries('battery_direct_use_w'),
          batteryToGridKwh: energyForSeries('battery_to_grid_w'),
          ...secondBatteryKwhFields(energyForSeries, slotFlowsFromVrm(bucket, preferredSourceKinds)),
          batteryFlowsVrm: slotFlowsFromVrm(bucket, preferredSourceKinds, BATTERY_FLOW_SERIES),
          sourceKind: overallSourceKind, sourceKinds: [...availableSourceKinds].sort(),
          estimated: estimatedSeriesKeys.length > 0, incomplete: incompleteSeriesKeys.length > 0,
          estimatedSeriesCount: estimatedSeriesKeys.length, incompleteSeriesCount: incompleteSeriesKeys.length,
          estimatedSeriesKeys, incompleteSeriesKeys
        };
      });
  }

  async function listImportJobRanges({ jobTypes = [], statuses = ['completed'], sourceAccount = null, requestedFrom = null, requestedTo = null } = {}) {
    const typeList = Array.isArray(jobTypes) ? jobTypes.map((v) => String(v || '').trim()).filter(Boolean) : [];
    const statusList = Array.isArray(statuses) ? statuses.map((v) => String(v || '').trim()).filter(Boolean) : [];
    const clauses = ['requested_from IS NOT NULL', 'requested_to IS NOT NULL'];
    const params = [];
    let idx = 0;

    if (typeList.length) { clauses.push(`job_type IN (${typeList.map(() => `$${++idx}`).join(', ')})`); params.push(...typeList); }
    if (statusList.length) { clauses.push(`status IN (${statusList.map(() => `$${++idx}`).join(', ')})`); params.push(...statusList); }
    if (sourceAccount) { clauses.push(`source_account = $${++idx}`); params.push(String(sourceAccount)); }
    if (requestedFrom) { clauses.push(`requested_to > $${++idx}`); params.push(isoTimestamp(requestedFrom)); }
    if (requestedTo) { clauses.push(`requested_from < $${++idx}`); params.push(isoTimestamp(requestedTo)); }

    const result = await pool.query(`
      SELECT job_type, status, requested_from, requested_to, imported_rows, source_account, meta_json
      FROM import_jobs WHERE ${clauses.join(' AND ')}
      ORDER BY requested_from ASC, requested_to ASC
    `, params);

    return result.rows.map((row) => ({
      jobType: row.job_type, status: row.status,
      requestedFrom: row.requested_from ? new Date(row.requested_from).toISOString() : null,
      requestedTo: row.requested_to ? new Date(row.requested_to).toISOString() : null,
      importedRows: Number(row.imported_rows || 0),
      sourceAccount: row.source_account || null,
      meta: parseMetaJson(row.meta_json)
    }));
  }

  function mapSolarMarketValueRow(row) {
    if (!row) return null;
    return {
      scope: row.scope, key: row.key, ctKwh: Number(row.ct_kwh),
      source: row.source, fetchedAt: row.fetched_at ? new Date(row.fetched_at).toISOString() : null,
      lastAttemptAt: row.last_attempt_at ? new Date(row.last_attempt_at).toISOString() : null,
      cooldownUntil: row.cooldown_until ? new Date(row.cooldown_until).toISOString() : null,
      status: row.status, error: row.error || null
    };
  }

  function mapSolarMarketValueAttemptRow(row) {
    if (!row) return null;
    return {
      year: Number(row.year),
      lastAttemptAt: row.last_attempt_at ? new Date(row.last_attempt_at).toISOString() : null,
      cooldownUntil: row.cooldown_until ? new Date(row.cooldown_until).toISOString() : null,
      status: row.status, error: row.error || null
    };
  }

  // Fetch the most recent optimizer run with its series data.
  async function getLatestOptimizerRun({ optimizer = null } = {}) {
    let runSql = `
      SELECT id, optimizer, run_started_at, run_finished_at, status, source, input_json, result_json
      FROM optimizer_runs
    `;
    const params = [];
    if (optimizer) {
      runSql += ` WHERE optimizer = $1`;
      params.push(optimizer);
    }
    runSql += ` ORDER BY run_started_at DESC LIMIT 1`;

    const runResult = await pool.query(runSql, params);
    if (runResult.rows.length === 0) return null;

    const run = runResult.rows[0];
    const seriesResult = await pool.query(`
      SELECT series_key, scope, ts_utc, resolution_seconds, value_num, unit
      FROM optimizer_run_series
      WHERE optimizer_run_id = $1
      ORDER BY ts_utc ASC, series_key ASC
    `, [run.id]);

    return {
      id: Number(run.id),
      optimizer: run.optimizer,
      runStartedAt: run.run_started_at instanceof Date ? run.run_started_at.toISOString() : run.run_started_at,
      runFinishedAt: run.run_finished_at instanceof Date ? run.run_finished_at.toISOString() : run.run_finished_at,
      status: run.status,
      source: run.source,
      inputJson: run.input_json,
      resultJson: run.result_json,
      series: seriesResult.rows.map(row => ({
        seriesKey: row.series_key,
        scope: row.scope,
        ts: row.ts_utc instanceof Date ? row.ts_utc.toISOString() : row.ts_utc,
        resolutionSeconds: row.resolution_seconds,
        value: row.value_num == null ? null : Number(row.value_num),
        unit: row.unit
      }))
    };
  }

  // Allowed PG interval literals for queryBucketedSeries. The bucket interval
  // is interpolated straight into the SQL string (time_bucket cannot take it as
  // a bind parameter alongside a timestamptz column in all PG versions), so it
  // MUST be an exact match against this allow-list — never user input.
  const BUCKET_INTERVAL_SECONDS = {
    '5 minutes': 300, '10 minutes': 600, '15 minutes': 900, '30 minutes': 1800,
    '1 hour': 3600, '1 day': 86400,
  };
  const BUCKET_INTERVALS = new Set(Object.keys(BUCKET_INTERVAL_SECONDS));

  // queryBucketedSeries — SQL-side downsampled telemetry query.
  //
  // RC-1 fix (Phase 09.3): the history-viz aggregator used to pull every raw
  // 5-10 s sample for a whole month/year window and dedup/bucket in JS, which
  // saturated the PG pool. This pushes the downsampling into SQL via
  // TimescaleDB `time_bucket()`, so a year returns ~hundreds-thousands of rows
  // instead of millions.
  //
  // Each returned row is ONE bucket with:
  //   key        — series_key
  //   ts         — bucket start (ISO)
  //   value      — energy-equivalent average power over the bucket, in W
  //                (= SUM(value_num × resolution_seconds) / bucketSeconds).
  //                Downstream `value × resolution / 3_600_000` therefore equals
  //                the EXACT integrated bucket energy in kWh; for an avg-power
  //                consumer (bucketSeriesByHour) it is the mean power.
  //   value_avg  — plain AVG(value_num) over the bucket (mean of the samples,
  //                ignores Δt weighting) — used by ratio/percentage series
  //                (e.g. battery_soc_pct) where an energy integral is wrong.
  //   resolution — the bucket width in seconds (so the energy identity holds).
  //   unit       — unit of the series.
  //
  // The shared querySeries (raw, per-sample) is UNCHANGED — only the
  // history-viz aggregator switches to this bucketed variant.
  async function queryBucketedSeries({ seriesKeys, start, end, bucketInterval = '1 hour' }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    if (!keys.length) return [];
    if (!BUCKET_INTERVALS.has(bucketInterval)) {
      throw new Error(`queryBucketedSeries: unsupported bucketInterval '${bucketInterval}'`);
    }
    const placeholders = keys.map((_, i) => `$${i + 1}`).join(', ');
    // bucketInterval is allow-list-checked above → safe to interpolate.
    // timeseries_samples stores BOTH raw fine-grained samples AND a 900s
    // (15-min) rollup tier covering the same time span. Summing
    // value_num × resolution_seconds across all tiers double-counts the
    // energy. Dedup by tier: integrate the raw tier (resolution < 900s) and
    // the rollup tier (>= 900s) per bucket separately, then FULL OUTER JOIN
    // and prefer raw — fall back to the rollup only where raw is absent
    // (e.g. data older than the retained raw window).
    //
    // Datenstufen (23.11.2026): Fehlen die Rohwerte (gelöscht), kommen die
    // eigenen Werte aus timeseries_samples_15m bzw. _1m (Eimer < 15 min) —
    // vor dem VRM-Import, denn sie sind die verdichteten Rohwerte. Je Eimer
    // gilt roh zuerst; nur wenn die Stufe MEHR Zeit abdeckt (Rohwerte des
    // Eimers teilweise gelöscht, z. B. Tageseimer an der Löschgrenze), gilt
    // die Stufe. Nur Stufen-Eimer ganz in [start, end) zählen (Codex
    // e6fed14e: sonst Werte nach end); das Mittel ist wie roh ungewichtet
    // (value_sum / n_num). Mit vollständigen Rohwerten ist die Abdeckung gleich → roh,
    // die Antwort bleibt unverändert. Σ(value_avg·covered_s) = Σ(v·res), die
    // Energie bleibt exakt.
    // date_bin statt time_bucket: läuft auch ohne TimescaleDB; Ursprung
    // 2000-01-03 = Standard von time_bucket → dieselben Eimer wie bisher.
    const bucketExpr = (col) => `date_bin('${bucketInterval}'::interval, ${col}, TIMESTAMPTZ '2000-01-03 00:00:00+00')`;
    const tierTable = BUCKET_INTERVAL_SECONDS[bucketInterval] < 900 ? TIER_1M_TABLE : TIER_15M_TABLE;
    const withTier = Date.now() >= tiersMissingUntil;
    const sql = (tier) => `
      WITH raw AS (
        SELECT series_key,
               ${bucketExpr('ts_utc')} AS bucket_ts,
               SUM(value_num * COALESCE(weight_s, 0)) AS energy,
               SUM(sample_sum) / NULLIF(SUM(sample_n), 0) AS mean_value,
               MAX(unit) AS unit${tier ? `,
               SUM(GREATEST(weight_s, 1)) FILTER (WHERE value_num IS NOT NULL AND quality <> 'invalid') AS covered` : ''}
        FROM ${fineFrom()}
        WHERE series_key IN (${placeholders})
          AND ts_utc >= $${keys.length + 1} AND ts_utc < $${keys.length + 2}
          AND COALESCE(resolution_seconds, 0) < 900
        GROUP BY series_key, bucket_ts
      ),
      roll AS (
        SELECT series_key,
               ${bucketExpr('ts_utc')} AS bucket_ts,
               SUM(value_num * COALESCE(resolution_seconds, 0)) AS energy,
               AVG(value_num) AS mean_value,
               MAX(unit) AS unit
        FROM timeseries_samples
        WHERE series_key IN (${placeholders})
          AND ts_utc >= $${keys.length + 1} AND ts_utc < $${keys.length + 2}
          AND COALESCE(resolution_seconds, 0) >= 900
        GROUP BY series_key, bucket_ts
      )${tier ? `,
      tier AS (
        SELECT series_key,
               ${bucketExpr('bucket_ts')} AS bucket_ts,
               SUM(value_avg * covered_s) AS energy,
               SUM(value_sum) / NULLIF(SUM(n_num), 0) AS mean_value,
               MAX(unit) AS unit,
               SUM(covered_s) AS covered
        FROM ${tierTable}
        WHERE series_key IN (${placeholders})
          AND bucket_ts >= $${keys.length + 1} AND bucket_ts < $${keys.length + 2}
          AND bucket_ts + interval '${tierTable === TIER_1M_TABLE ? 60 : 900} seconds' <= $${keys.length + 2}
        GROUP BY 1, 2
      ),
      own AS (
        SELECT COALESCE(raw.series_key, tier.series_key) AS series_key,
               COALESCE(raw.bucket_ts, tier.bucket_ts) AS bucket_ts,
               CASE WHEN tier.covered > COALESCE(raw.covered, 0) THEN tier.energy ELSE COALESCE(raw.energy, tier.energy) END AS energy,
               CASE WHEN tier.covered > COALESCE(raw.covered, 0) THEN tier.mean_value ELSE COALESCE(raw.mean_value, tier.mean_value) END AS mean_value,
               COALESCE(raw.unit, tier.unit) AS unit
        FROM raw FULL OUTER JOIN tier
          ON raw.series_key = tier.series_key AND raw.bucket_ts = tier.bucket_ts
      )` : `,
      own AS (SELECT series_key, bucket_ts, energy, mean_value, unit FROM raw)`}
      SELECT
        COALESCE(own.series_key, roll.series_key) AS series_key,
        COALESCE(own.bucket_ts, roll.bucket_ts) AS bucket_ts,
        EXTRACT(EPOCH FROM '${bucketInterval}'::interval)::bigint AS bucket_seconds,
        COALESCE(own.energy, roll.energy)
          / NULLIF(EXTRACT(EPOCH FROM '${bucketInterval}'::interval), 0) AS energy_power_w,
        COALESCE(own.mean_value, roll.mean_value) AS mean_value,
        COALESCE(own.unit, roll.unit) AS unit
      FROM own
      FULL OUTER JOIN roll
        ON own.series_key = roll.series_key AND own.bucket_ts = roll.bucket_ts
      ORDER BY bucket_ts ASC, series_key ASC
    `;
    const params = [...keys, isoTimestamp(start), isoTimestamp(end)];
    let result;
    try {
      result = await pool.query(sql(withTier), params);
    } catch (e) {
      if (!withTier || e?.code !== '42P01') throw e;
      tiersMissingUntil = Date.now() + TIERS_MISSING_RETRY_MS;   // Migration 027 fehlt
      result = await pool.query(sql(false), params);
    }
    return result.rows.map((row) => ({
      key: row.series_key,
      ts: row.bucket_ts instanceof Date ? row.bucket_ts.toISOString() : row.bucket_ts,
      value: row.energy_power_w == null ? 0 : Number(row.energy_power_w),
      value_avg: row.mean_value == null ? 0 : Number(row.mean_value),
      unit: row.unit,
      resolution: Number(row.bucket_seconds),
    }));
  }

  // Feine Explorer-Reihen (5 s … 5 min) in Zeitfenstern statt am Stück.
  // Christin 2026-10-02: 7 Tage × 5 s × 8 Reihen sind ~970.000 Zeilen —
  // querySeries hielt sie alle gleichzeitig (pg-Ergebnis + Dedup-Map + Zeilen
  // + JSON) und Node lief im 192-MB-Container in „heap out of memory“.
  // Hier rechnet die DB auf genau die gewünschte Auflösung (date_bin, auch
  // ohne TimescaleDB) und liefert je Fenster ein kleines Paket; der Aufrufer
  // schreibt es sofort weg. Fenstergrenzen liegen auf dem Bucket-Raster, ein
  // Bucket wird also nie zwischen zwei Fenstern geteilt.
  async function* iterateSeriesBuckets({ seriesKeys, start, end, bucketSec, chunkMs = 6 * 3_600_000 }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    if (!keys.length) return;
    if (!STREAM_BUCKET_SECONDS.has(bucketSec)) throw new Error(`iterateSeriesBuckets: unsupported bucketSec ${bucketSec}`);
    const startMs = Date.parse(isoTimestamp(start));
    const endMs = Date.parse(isoTimestamp(end));
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs <= startMs) return;
    let from = startMs;
    while (from < endMs) {
      const to = Math.min(endMs, (Math.floor(from / chunkMs) + 1) * chunkMs);
      const { rows } = await pool.query(`
        SELECT series_key,
               date_bin(make_interval(secs => $2), ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS bucket_ts,
               SUM(sample_sum) / NULLIF(SUM(sample_n), 0) AS value,
               MAX(unit) AS unit
        FROM ${fineFrom()}
        WHERE series_key = ANY($1)
          AND ts_utc >= $3 AND ts_utc < $4
          AND resolution_seconds <= $5
        GROUP BY 1, 2
        ORDER BY 2, 1
      `, [keys, bucketSec, new Date(from).toISOString(), new Date(to).toISOString(), resolutionFilterLimit(bucketSec)]);
      const out = rows.map((row) => ({
        key: row.series_key,
        ts: row.bucket_ts instanceof Date ? row.bucket_ts.toISOString() : row.bucket_ts,
        value: Number(row.value),
        unit: row.unit,
        resolution: bucketSec,
      }));
      // Datenstufen: Eimer des Fensters ohne Rohwert aus den 1-min-/15-min-Werten.
      const fill = await tierFallback({
        keys, rawTimesByKey: timesByKey(rows, (r) => r.series_key, (r) => r.bucket_ts, () => bucketSec),
        startMs: from, endMs: to, bucketSec, resLimit: resolutionFilterLimit(bucketSec),
      });
      if (fill.length) {
        for (const f of fill) {
          out.push({ key: f.key, ts: new Date(f.tsMs).toISOString(), value: Number(tierRowValue(f.row, f.key)), unit: f.row.unit, resolution: f.resolution, tier: f.tier });
        }
        out.sort((a, b) => Date.parse(a.ts) - Date.parse(b.ts) || String(a.key).localeCompare(String(b.key)));
      }
      yield out;
      from = to;
    }
  }

  // Query arbitrary telemetry series (e.g. battery_soc_pct)
  async function querySeries({ seriesKeys, start, end, maxResolution = 900, bucketSec = null }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    if (!keys.length) return [];
    const placeholders = keys.map((_, i) => `$${i + 1}`).join(', ');
    // Strix H-0003: mit bucketSec fasst die Datenbank zusammen — je Reihe und
    // Fenster die früheste, feinste Zeile (wie das Dedup unten, aber ohne jede
    // Rohzeile in den Web-Prozess zu laden). Ohne bucketSec unverändert
    // (interne Aufrufer: EEG-Verlängerung, PV-Strings, Verlauf, Familie).
    if (Number.isInteger(bucketSec) && bucketSec > 0) {
      const n = keys.length;
      // Gegenprüfung 8e7bb8ef (P2): die Abfrage liest alle Rohzeilen des
      // Zeitraums — mit Laufzeitgrenze, damit eine Jahresabfrage den Pool nicht
      // minutenlang belegt. Eigene Verbindung, SET LOCAL gilt nur hier.
      const runQuery = async (text, values) => {
        if (typeof pool.connect !== 'function') return pool.query(text, values);
        const client = await pool.connect();
        try {
          await client.query('BEGIN');
          await client.query(`SET LOCAL statement_timeout = '${SERIES_QUERY_TIMEOUT_MS}ms'`);
          const r = await client.query(text, values);
          await client.query('COMMIT');
          return r;
        } catch (e) {
          try { await client.query('ROLLBACK'); } catch { /* Verbindung hin */ }
          throw e;
        } finally { client.release(); }
      };
      const result = await runQuery(`
        SELECT series_key, ts_utc, resolution_seconds, value_num, unit FROM (
          SELECT DISTINCT ON (series_key, bucket_ts) series_key, ts_utc, resolution_seconds, value_num, unit
          FROM (
            SELECT series_key, ts_utc, resolution_seconds, value_num, unit,
                   date_bin(make_interval(secs => $${n + 4}), ts_utc, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS bucket_ts
            FROM ${fineFrom()}
            WHERE series_key IN (${placeholders})
              AND ts_utc >= $${n + 1} AND ts_utc < $${n + 2}
              AND resolution_seconds <= $${n + 3}
          ) s
          ORDER BY series_key, bucket_ts, ts_utc ASC, resolution_seconds ASC
        ) b
        ORDER BY ts_utc ASC, series_key ASC
      `, [...keys, isoTimestamp(start), isoTimestamp(end), resolutionFilterLimit(maxResolution), bucketSec]);
      const out = result.rows.map((row) => ({
        key: row.series_key, ts: row.ts_utc, value: Number(row.value_num), unit: row.unit, resolution: row.resolution_seconds,
      }));
      // Datenstufen: Eimer ohne Rohzeile (Rohwerte gelöscht).
      const fill = await tierFallback({
        keys, rawTimesByKey: timesByKey(result.rows, (r) => r.series_key, (r) => r.ts_utc, (r) => r.resolution_seconds),
        startMs: tsMsOf(isoTimestamp(start)), endMs: tsMsOf(isoTimestamp(end)), bucketSec, resLimit: resolutionFilterLimit(maxResolution),
      });
      for (const f of fill) {
        out.push({ key: f.key, ts: new Date(f.tsMs), value: Number(tierRowValue(f.row, f.key)), unit: f.row.unit, resolution: f.resolution, tier: f.tier });
      }
      // Die Datenbank sortiert schon; für Attrappen/Altstände nachziehen.
      return out.sort((a, b) => Date.parse(isoTimestamp(a.ts)) - Date.parse(isoTimestamp(b.ts)) || String(a.key).localeCompare(String(b.key)));
    }
    const result = await pool.query(`
      SELECT series_key, ts_utc, resolution_seconds, value_num, unit
      FROM ${fineFrom()}
      WHERE series_key IN (${placeholders})
        AND ts_utc >= $${keys.length + 1} AND ts_utc < $${keys.length + 2}
        AND resolution_seconds <= $${keys.length + 3}
      ORDER BY ts_utc ASC, resolution_seconds ASC
    `, [...keys, isoTimestamp(start), isoTimestamp(end), resolutionFilterLimit(maxResolution)]);
    // Deduplicate by (series_key, per-row-resolution bucket) — fine-grain rows
    // get fine-grain buckets so granular queries (5s/10s/15s/30s/1min/5min)
    // return all samples, not just 1-per-15min. Cap at 900s so coarse rollups
    // (1h/day) still collapse to a 15min window.
    const seen = new Map();
    const rows = [];
    for (const row of result.rows) {
      const bucketSec = Math.min(Number(row.resolution_seconds) || 900, 900);
      const bucket = `${row.series_key}|${bucketIso(row.ts_utc, bucketSec)}`;
      if (!seen.has(bucket)) {
        seen.set(bucket, true);
        rows.push({
          key: row.series_key,
          ts: row.ts_utc,
          value: Number(row.value_num),
          unit: row.unit,
          resolution: row.resolution_seconds
        });
      }
    }
    // Datenstufen: Minuten ohne Rohzeile (Rohwerte gelöscht). Belegt ist nur,
    // was die Entdoppelung übrig lässt (Codex b1b1eb6e). Ohne Rückfall bleibt
    // die Antwort Zeile für Zeile wie bisher.
    const fill = await tierFallback({
      keys, rawTimesByKey: timesByKey(rows, (r) => r.key, (r) => r.ts, (r) => r.resolution),
      startMs: tsMsOf(isoTimestamp(start)), endMs: tsMsOf(isoTimestamp(end)), resLimit: resolutionFilterLimit(maxResolution),
    });
    if (!fill.length) return rows;
    for (const f of fill) {
      rows.push({ key: f.key, ts: new Date(f.tsMs), value: Number(tierRowValue(f.row, f.key)), unit: f.row.unit, resolution: f.resolution, tier: f.tier });
    }
    return rows.sort((a, b) => tsMsOf(a.ts) - tsMsOf(b.ts));
  }

  // Geschaetzte Zeilenzahl aus der Statistik statt COUNT(*). Hypertables
  // (TimescaleDB) tragen ihre Zeilen in den Chunks, dafuer gibt es
  // approximate_row_count(); ohne TimescaleDB reicht pg_class.reltuples.
  async function estimateRowCount(table) {
    try {
      const r = await pool.query('SELECT approximate_row_count($1::regclass) AS n', [table]);
      return Math.max(0, Number(r.rows[0]?.n || 0));
    } catch {
      const r = await pool.query('SELECT reltuples AS n FROM pg_class WHERE oid = $1::regclass', [table]);
      return Math.max(0, Number(r.rows[0]?.n || 0));
    }
  }

  // Abdeckung von Reihen in genau einer Aufloesung, ohne die Zeilen zu laden
  // (PV-Strings-Uebersicht: bis zu 2 Jahre 5-Minuten-Werte je Reihe).
  // start/end (optional, [start, end)) grenzen den Zeitraum ein — damit muss
  // nur der junge Teil gelesen werden statt aller komprimierten Bloecke.
  async function seriesStats({ seriesKeys, resolution, start = null, end = null }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    const out = Object.fromEntries(keys.map((k) => [k, { count: 0, firstTs: null, lastTs: null }]));
    if (!keys.length) return out;
    const params = [keys, resolution];
    let range = '';
    if (start) { params.push(isoTimestamp(start)); range += ` AND ts_utc >= $${params.length}`; }
    if (end) { params.push(isoTimestamp(end)); range += ` AND ts_utc < $${params.length}`; }
    const { rows } = await pool.query(`
      SELECT series_key, COUNT(*) AS n, MIN(ts_utc) AS first_ts, MAX(ts_utc) AS last_ts
      FROM timeseries_samples WHERE series_key = ANY($1) AND resolution_seconds = $2${range}
      GROUP BY series_key
    `, params);
    for (const r of rows) {
      out[r.series_key] = { count: Number(r.n || 0), firstTs: r.first_ts ? isoTimestamp(r.first_ts) : null, lastTs: r.last_ts ? isoTimestamp(r.last_ts) : null };
    }
    return out;
  }

  // T-CURTAIL/SoC: first + last value of a series within [start, end). Used by
  // the history battery-loss KPI to read the boundary SoC so the round-trip
  // loss/efficiency can be ΔSoC-corrected (charge carried across the window
  // boundary must not be mistaken for loss). Returns nulls if no samples exist.
  // Datenstufen (23.11.2026): Liegt die erste Rohzeile mehr als eine Minute
  // nach start (Rohwerte gelöscht) bzw. fehlt die letzte, kommen Start- und
  // Endwert aus den 1-min-/15-min-Werten (erster bzw. letzter Wert des Eimers).
  // Anfangswert vergangener Fenster merken (05.12.): die Suche nach dem ersten Ladestand eines Jahres
  // läuft über alle (leeren) Monate davor und kostete auf der A7S je Jahresansicht 2–5 s. Verworfen,
  // sobald etwas VOR dem gefundenen Wert geschrieben wird (noteHistoryWrite), sonst nach 10 min.
  const BOUNDARY_START_MEMO_TTL_MS = 10 * 60_000;
  const boundaryStartMemo = new Map(); // key -> { at, value, foundMs }, älteste zuerst
  const BOUNDARY_START_MEMO_MAX = 64;  // Akku 2 fragt bis zu 49 Teilstücke je Aufruf ab (Codex 48a360c0 P3)
  let historyWriteGen = 0;
  const tierEdgeSql = (dir) => {
    const col = dir === 'ASC' ? 'value_first' : 'value_last';
    // bucket_ts < $3 zusätzlich: nur so schließt TimescaleDB die Abschnitte nach dem Fensterende aus
    // (die Bedingung mit „+ interval“ allein kann es nicht).
    return `
      SELECT v, b FROM (
        (SELECT ${col} AS v, bucket_ts AS b FROM ${TIER_1M_TABLE}
          WHERE series_key = $1 AND bucket_ts >= $2 AND bucket_ts < $3 AND bucket_ts + interval '60 seconds' <= $3
            AND ${col} IS NOT NULL
          ORDER BY bucket_ts ${dir} LIMIT 1)
        UNION ALL
        (SELECT ${col}, bucket_ts FROM ${TIER_15M_TABLE}
          WHERE series_key = $1 AND bucket_ts >= $2 AND bucket_ts < $3 AND bucket_ts + interval '900 seconds' <= $3
            AND ${col} IS NOT NULL
          ORDER BY bucket_ts ${dir} LIMIT 1)
      ) x ORDER BY b ${dir} LIMIT 1`;
  };
  async function tierEdgeValue(dir, seriesKey, fromIso, untilIso) {
    if (Date.now() < tiersMissingUntil) return null;
    try {
      const t = (await pool.query(tierEdgeSql(dir), [seriesKey, fromIso, untilIso])).rows?.[0];
      return t && t.v != null ? { value: Number(t.v), ms: tsMsOf(t.b) } : null;
    } catch (e) {
      if (e?.code === '42P01') tiersMissingUntil = Date.now() + TIERS_MISSING_RETRY_MS;
      return null;
    }
  }

  async function boundaryStart(seriesKey, startIso, endIso) {
    const key = `${seriesKey}|${startIso}|${endIso}`;
    const hit = boundaryStartMemo.get(key);
    if (hit && Date.now() - hit.at < BOUNDARY_START_MEMO_TTL_MS) {
      boundaryStartMemo.delete(key); // zuletzt benutzt ans Ende
      boundaryStartMemo.set(key, hit);
      return hit.value;
    }
    const gen = historyWriteGen;
    const { rows } = await pool.query(`SELECT value_num, ts_utc FROM timeseries_samples
       WHERE series_key = $1 AND ts_utc >= $2 AND ts_utc < $3 ORDER BY ts_utc ASC LIMIT 1`, [seriesKey, startIso, endIso]);
    const r = rows[0];
    const startMs = tsMsOf(startIso);
    const endMs = tsMsOf(endIso);
    const firstRaw = r?.ts_utc == null ? null : tsMsOf(r.ts_utc);
    let value = r?.value_num == null ? null : Number(r.value_num);
    let foundMs = firstRaw;
    if (firstRaw == null || firstRaw - startMs >= 60_000) {
      const until = firstRaw == null ? endMs : firstRaw;
      const t = await tierEdgeValue('ASC', seriesKey, startIso, new Date(until).toISOString());
      // Stufen-Treffer: Ende seines Abschnitts (15 min deckt beide Stufen), ein Rohwert darin ändert das Ergebnis.
      if (t) { value = t.value; foundMs = t.ms + 900_000; }
    }
    // Nur einen Wert merken, der mindestens eine Stunde zurückliegt (live kann noch ein früherer kommen).
    if (value != null && foundMs != null && foundMs < Date.now() - 3600_000 && gen === historyWriteGen) {
      boundaryStartMemo.delete(key);
      boundaryStartMemo.set(key, { at: Date.now(), value, foundMs });
      while (boundaryStartMemo.size > BOUNDARY_START_MEMO_MAX) boundaryStartMemo.delete(boundaryStartMemo.keys().next().value);
    }
    return value;
  }

  async function getSeriesBoundaryValues({ seriesKey, start, end }) {
    const startIso = isoTimestamp(start);
    const endIso = isoTimestamp(end);
    const [startValue, endRow] = await Promise.all([
      boundaryStart(seriesKey, startIso, endIso),
      pool.query(`SELECT value_num, ts_utc FROM timeseries_samples
         WHERE series_key = $1 AND ts_utc >= $2 AND ts_utc < $3 ORDER BY ts_utc DESC LIMIT 1`, [seriesKey, startIso, endIso])
        .then((res) => res.rows?.[0] || null),
    ]);
    const out = { startValue, endValue: endRow?.value_num == null ? null : Number(endRow.value_num) };
    const endMs = tsMsOf(endIso);
    const lastRaw = endRow?.ts_utc == null ? null : tsMsOf(endRow.ts_utc);
    // Endwert: auch mit Rohwert nachsehen, ob die Stufen SPÄTERE Werte haben
    // (verdichtet + gelöscht, dann ein spät nachgeschriebener Rohwert mittendrin,
    // Codex 2fe0149f) — sonst wäre der Endwert der des Nachzüglers.
    if (lastRaw == null || endMs - lastRaw >= 60_000) {
      const from = lastRaw == null ? startIso : new Date(lastRaw + 1).toISOString();
      const t = await tierEdgeValue('DESC', seriesKey, from, endIso);
      if (t) out.endValue = t.value;
    }
    return out;
  }


  /**
   * getRecentPvPeakW: robuster GEMESSENER PV-Peak (Watt) für die Lizenz-Under-
   * Report-Erkennung (T-LICENSE-KWP-GATING Increment 5). Bildet je Tag das
   * Maximum der 5-min-Fensterwerte (P75) der echten, ungekappten `pv_total_w` (siehe
   * RECENT_PV_PEAK_SQL) und nimmt davon das `percentile`
   * (Default P95) über die letzten `days` Tage — d.h. näherungsweise die
   * Klarhimmel-Spitze, unempfindlich gegen einzelne Ausreißertage. Unter `minDays`
   * ausgewerteten Tagen → peakW=null (zu wenig Signal, NIE flaggen; fail-open).
   *
   * @param {object} [o]
   * @param {number} [o.days=14]       Beobachtungsfenster in Tagen
   * @param {number} [o.percentile=0.95]  Perzentil der Tages-Maxima (0..1)
   * @param {number} [o.minDays=5]     Mindestanzahl Tage mit Daten
   * @returns {Promise<{ peakW: number|null, dayCount: number }>}
   */
  /**
   * Hintergrund-Abfrage mit eigenem Zeitlimit: Eine hängende Abfrage darf nie die Kompression und dahinter alle
   * Verbindungen blockieren (.60, 02.12.2026). Läuft in einer eigenen Transaktion, damit SET LOCAL nur hier gilt.
   */
  async function queryWithTimeout(sql, params, timeoutMs = BACKGROUND_QUERY_TIMEOUT_MS) {
    const client = await pool.connect();
    try {
      await client.query('BEGIN');
      await client.query(`SET LOCAL statement_timeout = ${Math.max(1000, Math.floor(timeoutMs))}`);
      const result = await client.query(sql, params);
      await client.query('COMMIT');
      return result;
    } catch (e) {
      try { await client.query('ROLLBACK'); } catch { /* Verbindung ohnehin kaputt */ }
      throw e;
    } finally {
      client.release();
    }
  }

  async function getRecentPvPeakW({ days = 14, percentile = 0.95, minDays = 5 } = {}) {
    const d = Number.isFinite(days) && days > 0 ? Math.floor(days) : 14;
    const p = Number.isFinite(percentile) && percentile > 0 && percentile <= 1 ? percentile : 0.95;
    let rows;
    if (isLiveTablesReady()) {
      const packed = await loadPackedColumns(pool, new Date(Date.now() - d * 86_400_000).toISOString(), new Date(Date.now() + 60_000).toISOString(), ['pv_total_w']);
      const minutes = [...new Set(packed.ts.map((t) => minuteStart(t * 1000)))].map((ms) => new Date(ms).toISOString());
      ({ rows } = await queryWithTimeout(recentPvPeakSql({ withPacks: true }), [d, p, packed.ts, packed.values, minutes]));
    } else {
      ({ rows } = await queryWithTimeout(recentPvPeakSql(), [d, p]));
    }
    const r = rows[0] || {};
    const dayCount = Number(r.day_count || 0);
    if (dayCount < minDays || r.peak == null) return { peakW: null, dayCount };
    return { peakW: Number(r.peak), dayCount };
  }

  return {
    dbPath: 'postgresql',
    querySeries,
    seriesStats,
    getSeriesBoundaryValues,
    getRecentPvPeakW,
    queryBucketedSeries,
    iterateSeriesBuckets,
    async listTables() {
      const result = await pool.query(`SELECT tablename AS name FROM pg_tables WHERE schemaname = 'public' ORDER BY tablename`);
      return result.rows.map((row) => row.name);
    },
    async countRows(table, filters = {}) {
      const tableName = assertSqlIdentifier(table, 'table');
      if (!KNOWN_TABLES.has(tableName)) throw new Error(`Unknown table: ${tableName}`);

      if (typeof filters === 'string') {
        const safeWherePattern = /^[A-Za-z_][A-Za-z0-9_]*\s+(=|LIKE|!=|<>|<|>|<=|>=)\s+'[^']*'(\s+AND\s+[A-Za-z_][A-Za-z0-9_]*\s+(=|LIKE|!=|<>|<|>|<=|>=)\s+'[^']*')*$/i;
        if (filters === '1=1') {
          const r = await pool.query(`SELECT COUNT(*) AS count FROM ${tableName}`);
          return Number(r.rows[0].count);
        }
        if (!safeWherePattern.test(filters.trim())) throw new Error(`unsafe WHERE clause: ${filters}`);
        const r = await pool.query(`SELECT COUNT(*) AS count FROM ${tableName} WHERE ${filters}`);
        return Number(r.rows[0].count);
      }

      if (filters == null || typeof filters !== 'object' || Array.isArray(filters)) throw new Error('filters must be an object');
      const clauses = [];
      const params = [];
      let idx = 0;
      for (const [column, value] of Object.entries(filters)) {
        const columnName = assertSqlIdentifier(column, 'column');
        clauses.push(`${columnName} = $${++idx}`);
        params.push(value);
      }
      const whereClause = clauses.length ? ` WHERE ${clauses.join(' AND ')}` : '';
      const r = await pool.query(`SELECT COUNT(*) AS count FROM ${tableName}${whereClause}`, params);
      return Number(r.rows[0].count);
    },
    writeSamples,
    writeLiveBatch,
    refreshLiveTables,
    writeControlEvent,
    writeControlEvents,
    // Plan 08-09 Task 1+2: durable audit mirror + manual_override persistence.
    writeAuditEntry,
    writeManualOverride,
    writeScheduleSnapshot,
    writeOptimizerRun,
    getLatestOptimizerRun,
    writeImportJob,
    buildRollups,
    cleanupRawSamples,
    getTelemetryBounds,
    listMissingPriceBuckets,
    listAggregatedEnergySlots,
    listMaterializedEnergySlots,
    readMaterializedSeries,
    historySectionFingerprints,
    // Nachträgliche Änderung an gespeicherten Viertelstunden ab `ts` (T14-Rückfüllung):
    // den Prüfwert-Speicher verwerfen wie nach writeSamples.
    noteHistoryRangeChanged(ts) { noteHistoryWrite([{ ts }]); },
    getHistoryCacheEntries,
    putHistoryCacheEntry,
    // Pre-pivot reference implementation, kept only so the SQL pivot can be
    // golden-diffed against it on real data. Not used by the app.
    listMaterializedEnergySlotsJsPivot,
    listImportJobRanges,
    listPriceSlots,
    listSeriesSamples,
    async upsertSolarMarketValue(entry = {}) {
      const fetchedAt = isoTimestamp(entry.fetchedAt || new Date());
      await pool.query(`
        INSERT INTO solar_market_values (scope, key, ct_kwh, source, fetched_at, last_attempt_at, cooldown_until, status, error)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        ON CONFLICT (scope, key)
        DO UPDATE SET ct_kwh = EXCLUDED.ct_kwh, source = EXCLUDED.source, fetched_at = EXCLUDED.fetched_at,
          last_attempt_at = EXCLUDED.last_attempt_at, cooldown_until = EXCLUDED.cooldown_until, status = EXCLUDED.status, error = EXCLUDED.error
      `, [
        String(entry.scope || ''), String(entry.key || ''), Number(entry.ctKwh),
        String(entry.source || 'energy_charts'), fetchedAt,
        entry.lastAttemptAt ? isoTimestamp(entry.lastAttemptAt) : fetchedAt,
        entry.cooldownUntil ? isoTimestamp(entry.cooldownUntil) : null,
        entry.status || 'ready', entry.error ?? null
      ]);
    },
    async getSolarMarketValue({ scope, key } = {}) {
      const result = await pool.query(`SELECT * FROM solar_market_values WHERE scope = $1 AND key = $2`, [String(scope || ''), String(key || '')]);
      return mapSolarMarketValueRow(result.rows[0]);
    },
    async listSolarMarketValuesForYear({ year } = {}) {
      const numericYear = Number(year);
      if (!Number.isInteger(numericYear)) return { hasAny: false, summary: { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} }, cooldownUntil: null };
      const yearPrefix = `${numericYear}-`;
      const nextYearPrefix = `${numericYear + 1}-`;
      const result = await pool.query(`
        SELECT * FROM solar_market_values
        WHERE status = 'ready' AND (
          (scope = 'monthly' AND key >= $1 AND key < $2)
          OR (scope = 'annual' AND CAST(key AS INTEGER) <= $3)
          OR (scope = 'running' AND key = $4)
        ) ORDER BY scope ASC, key ASC
      `, [yearPrefix, nextYearPrefix, numericYear, String(numericYear)]);

      const summary = summarizeSolarMarketValueRows(result.rows.map(mapSolarMarketValueRow));
      const attemptResult = await pool.query(`SELECT * FROM solar_market_value_year_attempts WHERE year = $1`, [numericYear]);
      const attempt = mapSolarMarketValueAttemptRow(attemptResult.rows[0]);
      const monthlyKeys = Object.keys(summary.monthlyCtKwhByMonth);
      const annualKeys = Object.keys(summary.annualCtKwhByYear);
      return {
        hasAny: result.rows.length > 0,
        hasComplete: isCompleteHistoricalSolarMarketValueYear({ year: numericYear, monthlyKeys, annualKeys }),
        summary, cooldownUntil: attempt?.cooldownUntil || null, attempt
      };
    },
    async markSolarMarketValueAttempt(entry = {}) {
      const numericYear = Number(entry.year);
      if (!Number.isInteger(numericYear)) return;
      await pool.query(`
        INSERT INTO solar_market_value_year_attempts (year, last_attempt_at, cooldown_until, status, error)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (year)
        DO UPDATE SET last_attempt_at = EXCLUDED.last_attempt_at, cooldown_until = EXCLUDED.cooldown_until, status = EXCLUDED.status, error = EXCLUDED.error
      `, [numericYear, isoTimestamp(entry.attemptedAt || new Date()), entry.cooldownUntil ? isoTimestamp(entry.cooldownUntil) : null, String(entry.status || 'ready'), entry.error ?? null]);
    },
    async getSolarMarketValueAttempt({ year } = {}) {
      const numericYear = Number(year);
      if (!Number.isInteger(numericYear)) return null;
      const result = await pool.query(`SELECT * FROM solar_market_value_year_attempts WHERE year = $1`, [numericYear]);
      return mapSolarMarketValueAttemptRow(result.rows[0]);
    },
    async hasCompleteSolarMarketValueYear({ year } = {}) {
      return (await this.listSolarMarketValuesForYear({ year })).hasComplete === true;
    },
    async getStatus() {
      // Seit den Minutenwerten (services/live-minutes.js) stehen die eigenen Live-Werte in der Minutenstufe.
      const lastSample = (await pool.query(`SELECT GREATEST((SELECT MAX(ts_utc) FROM timeseries_samples),
        ${liveMinuteBoundSql('MAX')}) AS value`)).rows[0]?.value;
      const lastEvent = (await pool.query(`SELECT MAX(ts_utc) AS value FROM control_events`)).rows[0]?.value;
      // Zeilenzahlen nur geschaetzt: COUNT(*) kostete auf prod 2,8 s (81 Mio.
      // Zeilen) und wird von niemandem gelesen.
      const sampleCount = await estimateRowCount('timeseries_samples');
      const eventCount = await estimateRowCount('control_events');
      return {
        dbPath: 'postgresql',
        rawRetentionDays,
        rollupIntervals: [],
        lastWriteAt: (lastEvent || lastSample) ? new Date(lastEvent || lastSample).toISOString() : null,
        sampleRows: Number(sampleCount || 0),
        eventRows: Number(eventCount || 0)
      };
    },
    async listControlEvents({ limit = 200, eventType = null } = {}) {
      let query = 'SELECT event_type, target, value_num, value_text, reason, source, ts_utc, meta_json FROM control_events';
      const params = [];
      if (eventType) {
        params.push(eventType);
        query += ` WHERE event_type = $${params.length}`;
      }
      params.push(Math.min(Math.max(1, Number(limit) || 200), 2000));
      query += ` ORDER BY ts_utc DESC LIMIT $${params.length}`;
      const result = await pool.query(query, params);
      return result.rows.map(r => ({
        event: r.event_type,
        target: r.target,
        value: r.value_num,
        valueText: r.value_text,
        reason: r.reason,
        source: r.source,
        ts: r.ts_utc,
        meta: r.meta_json ? (typeof r.meta_json === "string" ? JSON.parse(r.meta_json) : r.meta_json) : null
      }));
    },
    async writeForecastPoints(points = []) {
      if (!points.length) return 0;
      const client = await pool.connect();
      try {
        await client.query('BEGIN');
        let upserted = 0;
        for (const pt of points) {
          await client.query(`
            INSERT INTO vrm_forecasts (forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source, meta_json)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (forecast_type, ts_utc, forecast_for_date)
            DO UPDATE SET value_w = EXCLUDED.value_w, fetched_at = EXCLUDED.fetched_at, source = EXCLUDED.source
          `, [pt.forecastType, pt.tsUtc, pt.valueW, pt.fetchedAt || new Date().toISOString(), pt.forecastForDate, pt.source || 'vrm', pt.meta ? JSON.stringify(pt.meta) : null]);
          upserted++;
        }
        await client.query('COMMIT');
        return upserted;
      } catch (e) {
        await client.query('ROLLBACK').catch(() => {});
        throw e;
      } finally {
        client.release();
      }
    },
    async listForecasts({ start, end, forecastType = null } = {}) {
      let query = 'SELECT forecast_type, ts_utc, value_w, fetched_at, forecast_for_date, source FROM vrm_forecasts WHERE ts_utc >= $1 AND ts_utc <= $2';
      const params = [start, end];
      if (forecastType) {
        params.push(forecastType);
        query += ` AND forecast_type = $${params.length}`;
      }
      query += ' ORDER BY ts_utc ASC';
      const result = await pool.query(query, params);
      return result.rows.map(r => ({
        type: r.forecast_type,
        ts: r.ts_utc,
        valueW: r.value_w,
        fetchedAt: r.fetched_at,
        forecastForDate: r.forecast_for_date,
        source: r.source
      }));
    },
    /**
     * Peak Shaving: höchste Viertelstunden-Bezugsleistung in [start, end).
     * @returns {Promise<{slotStart: string, powerW: number, energyKwh: number}|null>}
     */
    /**
     * Peak Shaving P4: Monatswerte (Arbeit, Spitze, Spitze ohne Akku) in [start, end), Monate in Ortszeit.
     * @returns {Promise<Array<{ym:string, energyKwh:number, peakW:number, peakSlot:string|null, uncappedPeakW:number|null, slots:number, batterySlots:number}>>}
     */
    async getPeakBillingMonths({ start, end, timeZone = 'Europe/Berlin' } = {}) {
      const result = await pool.query(PEAK_BILLING_MONTHS_SQL, [isoTimestamp(start), isoTimestamp(end), String(timeZone || 'Europe/Berlin')]);
      return (result.rows || []).map((r) => ({
        ym: String(r.ym),
        energyKwh: Number(r.energy_kwh) || 0,
        peakW: Math.round(Number(r.peak_kwh) * 4000),
        peakSlot: r.peak_slot ? new Date(r.peak_slot).toISOString() : null,
        uncappedPeakW: r.uncapped_kwh == null ? null : Math.round(Number(r.uncapped_kwh) * 4000),
        slots: Number(r.slots) || 0,
        batterySlots: Number(r.battery_slots) || 0
      }));
    },
    async getGridImportPeak({ start, end } = {}) {
      const result = await pool.query(GRID_IMPORT_PEAK_SQL, [isoTimestamp(start), isoTimestamp(end)]);
      const row = result.rows?.[0];
      if (!row || row.value_num == null || !Number.isFinite(Number(row.value_num))) return null;
      const energyKwh = Number(row.value_num);
      return { slotStart: new Date(row.slot_start_utc).toISOString(), powerW: Math.round(energyKwh * 4000), energyKwh };
    },
    /**
     * List measured PV actual values from energy_slots_15m for a time range.
     * Used by forecast/index.js to inject actual[] into /api/forecast response (D-B1).
     * Returns [{start: ISO, powerW: number}] with kWh->W conversion (* 4000).
     * Deduplicates by slot (prefers local_live over vrm_import via ORDER BY source_kind ASC).
     */
    async listPvActualSlots({ start, end } = {}) {
      const result = await pool.query(`
        SELECT slot_start_utc, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = 'pv_total_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
        ORDER BY slot_start_utc ASC, source_kind ASC
      `, [isoTimestamp(start), isoTimestamp(end)]);
      // Deduplicate by slot timestamp (prefer local_live first due to ASC ordering)
      const byTs = new Map();
      for (const row of result.rows) {
        const ts = new Date(row.slot_start_utc).toISOString();
        if (!byTs.has(ts)) {
          // Unit conversion: kWh/15min * 4000 = average Watts (kWh / 0.25h * 1000)
          byTs.set(ts, { start: ts, powerW: Number(row.value_num) * 4000 });
        }
      }
      return [...byTs.values()];
    },
    /**
     * List measured Load actual values from energy_slots_15m for a time range.
     * Phase 19 Plan 19-03 (B2 Load-Forecast inspector). Verbatim analog of
     * listPvActualSlots with series_key='load_power_w'. Same kWh/15min → W
     * conversion (* 4000), same dedupe-by-slot semantics (prefers local_live
     * over vrm_import via ORDER BY source_kind ASC).
     * Returns [{start: ISO, powerW: number}].
     */
    async listLoadActualSlots({ start, end } = {}) {
      const result = await pool.query(`
        SELECT slot_start_utc, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = 'load_power_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
        ORDER BY slot_start_utc ASC, source_kind ASC
      `, [isoTimestamp(start), isoTimestamp(end)]);
      const byTs = new Map();
      for (const row of result.rows) {
        const ts = new Date(row.slot_start_utc).toISOString();
        if (!byTs.has(ts)) {
          byTs.set(ts, { start: ts, powerW: Number(row.value_num) * 4000 });
        }
      }
      return [...byTs.values()];
    },
    /**
     * List measured Battery actual values from energy_slots_15m for a time range.
     * Phase 19 Plan 19-03 (added pre-emptively for Plan 19-06 — Stage-2 backtest).
     * Same shape as listLoadActualSlots; series_key='battery_power_w'.
     * Returns [{start: ISO, powerW: number}].
     */
    async listBatteryActualSlots({ start, end } = {}) {
      const result = await pool.query(`
        SELECT slot_start_utc, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = 'battery_power_w'
          AND source_kind IN ('local_live', 'vrm_import')
          AND slot_start_utc >= $1 AND slot_start_utc < $2
        ORDER BY slot_start_utc ASC, source_kind ASC
      `, [isoTimestamp(start), isoTimestamp(end)]);
      const byTs = new Map();
      for (const row of result.rows) {
        const ts = new Date(row.slot_start_utc).toISOString();
        if (!byTs.has(ts)) {
          byTs.set(ts, { start: ts, powerW: Number(row.value_num) * 4000 });
        }
      }
      return [...byTs.values()];
    },
    /**
     * Query the latest schedule_snapshot row for a given calendar day (UTC).
     * Phase 19 Plan 19-06 (B5 Stage-2 Backtest inspector).
     *
     * Day window is `ts_utc >= $1::date AND ts_utc < ($1::date + INTERVAL '1 day')` —
     * Postgres `::date` cast normalises the input to a calendar day under server timezone
     * (postgres conf defaults to UTC on dvhub). Returns the LATEST row in the window
     * (ORDER BY ts_utc DESC LIMIT 1) since the optimizer typically writes multiple
     * snapshots per day; we surface the freshest one for backtest evaluation.
     *
     * Returns `{id, ts:ISO, rules: parsed JSON array | [], source}` on success or
     * `null` when no row exists for the day. JSON.parse failures fall back to `rules:[]`
     * (T-19-24 mitigation: defensive parse on untrusted DB content).
     *
     * Caller (route handler in Plan 19-01 routes-api.js:3037) regex-validates
     * `^\d{4}-\d{2}-\d{2}$`; this method defensively re-validates as a second layer
     * (T-19-08 SQL injection mitigation — two-layer validation).
     */
    async querySnapshotsForDate(date) {
      if (typeof date !== 'string' || !/^\d{4}-\d{2}-\d{2}$/.test(date)) {
        throw new Error('invalid_date_format');
      }
      // 19.1-06: return ALL snapshots of the day (sorted ascending by ts) so
      // the Stage-2 Backtest can reconstruct the rule-state-over-time and pick
      // up operator_manual edits that were later overwritten by automation.
      // Soft cap LIMIT 500 — even at one snapshot per minute (highly unusual)
      // that covers most of a day.
      const result = await pool.query(`
        SELECT id, ts_utc, rules_json, source
        FROM schedule_snapshots
        WHERE ts_utc >= $1::date AND ts_utc < ($1::date + INTERVAL '1 day')
        ORDER BY ts_utc ASC
        LIMIT 500
      `, [date]);
      if (result.rows.length === 0) return null;
      const snapshots = result.rows.map(row => {
        let rules;
        try { rules = JSON.parse(row.rules_json || '[]'); } catch (_) { rules = []; }
        return {
          id: Number(row.id),
          ts: row.ts_utc instanceof Date ? row.ts_utc.toISOString() : String(row.ts_utc),
          rules: Array.isArray(rules) ? rules : [],
          source: row.source,
        };
      });
      // Back-compat: callers that expect the old single-snapshot shape get the
      // latest snapshot's top-level fields PLUS .snapshots[] array of all rows.
      const latest = snapshots[snapshots.length - 1];
      return Object.assign({}, latest, { snapshots });
    },
    async close() {
      await pool.end();
    }
  };
}
