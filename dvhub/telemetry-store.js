import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
// Sweep package 6: shared 2-decimal rounding helper (was a byte-identical local roundKwh).
import { round2 } from './server-utils.js';
import { summarizeSolarMarketValueRows } from './util.js';
import { resolutionFilterLimit } from './runtime-performance.js';
import { expandHourlyPriceRows, PRICE_COVERAGE_PAD_MS, sampleEnergyBySlot, vrmNextSampleStartLookup } from './telemetry-runtime.js';
// Historie: eigene Messwerte zuerst, VRM füllt auf (Christin 05.11.2026, „B“).
import { chooseRawEntries, dropExactBatteryPower, localSampleCreditSeconds, pickSlotSourceRow, PRIMARY_FLOW_SERIES, BATTERY_FLOW_SERIES, VRM_RAW_SCOPE } from './energy-source-rule.js';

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
const DEFAULT_TELEMETRY_BACKFILL_SERIES = [
  'grid_import_w',
  'grid_export_w',
  'grid_total_w',
  'pv_total_w',
  'battery_power_w'
];
// Zweite GX-Anlage: Reihe → kWh-Feld je Slot (gleich wie telemetry-store-pg.js).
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

const MATERIALIZED_ENERGY_SERIES = new Set([
  'grid_import_w',
  'grid_export_w',
  'grid_total_w',
  'pv_total_w',
  'pv_ac_w',
  'battery_power_w',
  'battery_charge_w',
  'battery_discharge_w',
  'load_power_w',
  'load_power_w_ex_managed',
  'vrm_solar_yield_w',
  'vrm_site_consumption_w',
  'vrm_grid_import_ref_w',
  'vrm_grid_export_ref_w',
  'vrm_consumption_input_w',
  'vrm_consumption_output_w',
  'self_consumption_w',
  'solar_direct_use_w',
  'solar_to_battery_w',
  'solar_to_grid_w',
  'grid_direct_use_w',
  'grid_to_battery_w',
  'battery_direct_use_w',
  'battery_to_grid_w',
  // Akku der zweiten GX-Anlage (21.10.2026), wie im PG-Store.
  ...SECOND_BATTERY_SERIES
]);

// T-MPPT-TELEMETRY: dynamische Per-MPPT-Leistungsreihen pv_mppt_<n>_w verdichten
// wie pv_total_w (Praefix-Muster, gespiegelt aus telemetry-store-pg.js). NUR _w.
const PV_MPPT_POWER_SERIES_RE = /^pv_mppt_[1-9]\d{0,2}_w$/;
function isMaterializedEnergySeries(seriesKey) {
  return MATERIALIZED_ENERGY_SERIES.has(seriesKey) || PV_MPPT_POWER_SERIES_RE.test(seriesKey);
}

// Je (Slot, Reihe) genau EINE Quelle (Reihenfolge preferredSourceKinds), nie
// gemittelt. Gespiegelt aus telemetry-store-pg.js (pvnode-Export je MPPT).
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

const roundKwh = round2;

function bucketIso(ts, seconds) {
  return floorToInterval(new Date(ts), seconds).toISOString();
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
  if (!value) return null;
  try {
    return JSON.parse(value);
  } catch {
    return null;
  }
}

function normalizeMaterializedMeta(meta) {
  if (!meta || typeof meta !== 'object') return null;
  const estimated = meta.estimated === true || meta.provenance === 'estimated';
  const incomplete = meta.incomplete === true;
  if (!estimated && !incomplete) return null;
  return {
    estimated,
    incomplete
  };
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

export function createTelemetryStore({ dbPath, rawRetentionDays = 45, rollupIntervals = [300, 900, 3600] }) {
  fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  const db = new DatabaseSync(dbPath);
  function assertSqlIdentifier(value, label) {
    if (typeof value !== 'string' || !/^[A-Za-z_][A-Za-z0-9_]*$/.test(value)) {
      throw new Error(`Invalid SQL ${label}: ${value}`);
    }
    return value;
  }
  // Plan 08-08 Task 1 (REPOLENS database/data-integrity/001-001): SQLite ignores
  // declared FOREIGN KEY constraints by default — they only fire when this PRAGMA
  // is set, and it is per-connection so the file-level migration would be a no-op.
  // Setting it before any DDL/DML guarantees that ON DELETE CASCADE on
  // optimizer_run_series → optimizer_runs(id) actually executes.
  db.exec('PRAGMA foreign_keys = ON;');
  db.exec('PRAGMA journal_mode = WAL;');
  db.exec('PRAGMA synchronous = NORMAL;');
  db.exec(`
    CREATE TABLE IF NOT EXISTS timeseries_samples (
      id INTEGER PRIMARY KEY,
      series_key TEXT NOT NULL,
      scope TEXT NOT NULL,
      source TEXT NOT NULL,
      quality TEXT NOT NULL,
      ts_utc TEXT NOT NULL,
      resolution_seconds INTEGER NOT NULL,
      value_num REAL,
      value_text TEXT,
      unit TEXT,
      meta_json TEXT,
      created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
      UNIQUE(series_key, scope, source, quality, ts_utc, resolution_seconds)
    );
    CREATE INDEX IF NOT EXISTS idx_timeseries_series_ts ON timeseries_samples(series_key, ts_utc);
    CREATE INDEX IF NOT EXISTS idx_timeseries_scope_ts ON timeseries_samples(scope, ts_utc);

    CREATE TABLE IF NOT EXISTS control_events (
      id INTEGER PRIMARY KEY,
      event_type TEXT NOT NULL,
      target TEXT,
      value_num REAL,
      value_text TEXT,
      reason TEXT,
      source TEXT NOT NULL,
      ts_utc TEXT NOT NULL,
      meta_json TEXT
    );

    CREATE TABLE IF NOT EXISTS schedule_snapshots (
      id INTEGER PRIMARY KEY,
      ts_utc TEXT NOT NULL,
      rules_json TEXT NOT NULL,
      default_grid_setpoint_w REAL,
      default_charge_current_a REAL,
      source TEXT NOT NULL
    );

    CREATE TABLE IF NOT EXISTS optimizer_runs (
      id INTEGER PRIMARY KEY,
      optimizer TEXT NOT NULL,
      run_started_at TEXT NOT NULL,
      run_finished_at TEXT,
      status TEXT NOT NULL,
      input_json TEXT,
      result_json TEXT,
      source TEXT NOT NULL,
      external_run_id TEXT
    );

    CREATE TABLE IF NOT EXISTS optimizer_run_series (
      id INTEGER PRIMARY KEY,
      optimizer_run_id INTEGER NOT NULL,
      series_key TEXT NOT NULL,
      scope TEXT NOT NULL,
      ts_utc TEXT NOT NULL,
      resolution_seconds INTEGER NOT NULL,
      value_num REAL,
      unit TEXT,
      FOREIGN KEY(optimizer_run_id) REFERENCES optimizer_runs(id) ON DELETE CASCADE
    );

    CREATE TABLE IF NOT EXISTS import_jobs (
      id INTEGER PRIMARY KEY,
      job_type TEXT NOT NULL,
      started_at TEXT NOT NULL,
      finished_at TEXT,
      status TEXT NOT NULL,
      requested_from TEXT,
      requested_to TEXT,
      imported_rows INTEGER NOT NULL DEFAULT 0,
      source_account TEXT,
      meta_json TEXT
    );

    CREATE TABLE IF NOT EXISTS data_gaps (
      id INTEGER PRIMARY KEY,
      series_key TEXT NOT NULL,
      gap_start TEXT NOT NULL,
      gap_end TEXT NOT NULL,
      detected_at TEXT NOT NULL,
      status TEXT NOT NULL,
      fill_source TEXT
    );

    CREATE TABLE IF NOT EXISTS energy_slots_15m (
      id INTEGER PRIMARY KEY,
      slot_start_utc TEXT NOT NULL,
      series_key TEXT NOT NULL,
      source_kind TEXT NOT NULL,
      quality TEXT NOT NULL,
      value_num REAL,
      unit TEXT,
      meta_json TEXT,
      created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
      updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
      UNIQUE(slot_start_utc, series_key, source_kind)
    );
    CREATE INDEX IF NOT EXISTS idx_energy_slots_15m_slot_start ON energy_slots_15m(slot_start_utc);

    CREATE TABLE IF NOT EXISTS solar_market_values (
      id INTEGER PRIMARY KEY,
      scope TEXT NOT NULL,
      key TEXT NOT NULL,
      ct_kwh REAL NOT NULL,
      source TEXT NOT NULL,
      fetched_at TEXT NOT NULL,
      last_attempt_at TEXT,
      cooldown_until TEXT,
      status TEXT NOT NULL DEFAULT 'ready',
      error TEXT,
      UNIQUE(scope, key)
    );
    CREATE INDEX IF NOT EXISTS idx_solar_market_values_scope_key ON solar_market_values(scope, key);

    CREATE TABLE IF NOT EXISTS solar_market_value_year_attempts (
      year INTEGER PRIMARY KEY,
      last_attempt_at TEXT NOT NULL,
      cooldown_until TEXT,
      status TEXT NOT NULL,
      error TEXT
    );
  `);

  const insertSampleStmt = db.prepare(`
    INSERT INTO timeseries_samples (
      series_key, scope, source, quality, ts_utc, resolution_seconds, value_num, value_text, unit, meta_json
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(series_key, scope, source, quality, ts_utc, resolution_seconds)
    DO UPDATE SET value_num=excluded.value_num, value_text=excluded.value_text, unit=excluded.unit, meta_json=excluded.meta_json
  `);
  const insertControlEventStmt = db.prepare(`
    INSERT INTO control_events (event_type, target, value_num, value_text, reason, source, ts_utc, meta_json)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertScheduleSnapshotStmt = db.prepare(`
    INSERT INTO schedule_snapshots (ts_utc, rules_json, default_grid_setpoint_w, default_charge_current_a, source)
    VALUES (?, ?, ?, ?, ?)
  `);
  const insertOptimizerRunStmt = db.prepare(`
    INSERT INTO optimizer_runs (optimizer, run_started_at, run_finished_at, status, input_json, result_json, source, external_run_id)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertOptimizerSeriesStmt = db.prepare(`
    INSERT INTO optimizer_run_series (optimizer_run_id, series_key, scope, ts_utc, resolution_seconds, value_num, unit)
    VALUES (?, ?, ?, ?, ?, ?, ?)
  `);
  const insertImportJobStmt = db.prepare(`
    INSERT INTO import_jobs (job_type, started_at, finished_at, status, requested_from, requested_to, imported_rows, source_account, meta_json)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
  `);
  const insertAccumulatedEnergySlotStmt = db.prepare(`
    INSERT INTO energy_slots_15m (
      slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json
    ) VALUES (?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(slot_start_utc, series_key, source_kind)
    DO UPDATE SET
      quality=excluded.quality,
      value_num=COALESCE(energy_slots_15m.value_num, 0) + COALESCE(excluded.value_num, 0),
      unit=excluded.unit,
      -- Abdeckung der eigenen Werte aufaddieren (energy-source-rule.js); ein Slot
      -- von vor 1.0.10 ohne Abdeckung zaehlt ab jetzt nur den neuen Teil.
      meta_json=CASE
        WHEN json_extract(excluded.meta_json, '$.coverageS') IS NOT NULL THEN json_set(excluded.meta_json,
          '$.coverageS', COALESCE(json_extract(energy_slots_15m.meta_json, '$.coverageS'), 0) + json_extract(excluded.meta_json, '$.coverageS'),
          '$.samples', COALESCE(json_extract(energy_slots_15m.meta_json, '$.samples'), 0) + COALESCE(json_extract(excluded.meta_json, '$.samples'), 0),
          '$.maxResS', max(COALESCE(json_extract(energy_slots_15m.meta_json, '$.maxResS'), 0), COALESCE(json_extract(excluded.meta_json, '$.maxResS'), 0)))
        ELSE excluded.meta_json
      END,
      updated_at=CURRENT_TIMESTAMP
  `);
  const insertReplacedEnergySlotStmt = db.prepare(`
    INSERT INTO energy_slots_15m (
      slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json
    ) VALUES (?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(slot_start_utc, series_key, source_kind)
    DO UPDATE SET
      quality=excluded.quality,
      value_num=excluded.value_num,
      unit=excluded.unit,
      meta_json=excluded.meta_json,
      updated_at=CURRENT_TIMESTAMP
  `);
  const upsertSolarMarketValueStmt = db.prepare(`
    INSERT INTO solar_market_values (
      scope, key, ct_kwh, source, fetched_at, last_attempt_at, cooldown_until, status, error
    ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT(scope, key)
    DO UPDATE SET
      ct_kwh=excluded.ct_kwh,
      source=excluded.source,
      fetched_at=excluded.fetched_at,
      last_attempt_at=excluded.last_attempt_at,
      cooldown_until=excluded.cooldown_until,
      status=excluded.status,
      error=excluded.error
  `);
  const getSolarMarketValueStmt = db.prepare(`
    SELECT scope, key, ct_kwh, source, fetched_at, last_attempt_at, cooldown_until, status, error
    FROM solar_market_values
    WHERE scope = ? AND key = ?
  `);
  const listSolarMarketValuesForYearStmt = db.prepare(`
    SELECT scope, key, ct_kwh, source, fetched_at, last_attempt_at, cooldown_until, status, error
    FROM solar_market_values
    WHERE status = 'ready'
      AND (
        (scope = 'monthly' AND key >= ? AND key < ?)
        OR (scope = 'annual' AND CAST(key AS INTEGER) <= ?)
        OR (scope = 'running' AND key = ?)
      )
    ORDER BY scope ASC, key ASC
  `);
  const upsertSolarMarketValueAttemptStmt = db.prepare(`
    INSERT INTO solar_market_value_year_attempts (year, last_attempt_at, cooldown_until, status, error)
    VALUES (?, ?, ?, ?, ?)
    ON CONFLICT(year)
    DO UPDATE SET
      last_attempt_at=excluded.last_attempt_at,
      cooldown_until=excluded.cooldown_until,
      status=excluded.status,
      error=excluded.error
  `);
  const getSolarMarketValueAttemptStmt = db.prepare(`
    SELECT year, last_attempt_at, cooldown_until, status, error
    FROM solar_market_value_year_attempts
    WHERE year = ?
  `);

  function buildMaterializedEnergySlotWrites(rows) {
    const writes = new Map();
    const nextVrmStart = vrmNextSampleStartLookup(rows);
    for (const row of rows) {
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

      // VRM-Proben laenger als ein Slot verteilen sich anteilig auf alle Slots,
      // die sie ueberdecken; Live-Proben bleiben auf einen Slot gekappt (T-0079).
      // Gemeinsame Regel mit dem PG-Store (sampleEnergyBySlot).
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
        writes.set(key, {
          slotStartUtc,
          seriesKey,
          sourceKind,
          quality,
          valueNum,
          unit: 'kWh',
          meta: mergeMaterializedMeta(null, row.meta),
          writeMode,
          coverageS: credit,
          samples: 1,
          maxResS: resS
        });
      }
    }
    return [...writes.values()].map(({ coverageS, samples, maxResS, ...write }) => (
      write.sourceKind === 'local_live'
        ? { ...write, meta: { ...(write.meta || {}), coverageS, samples, maxResS } }
        : write
    ));
  }

  function writeSamples(rows) {
    db.exec('BEGIN');
    try {
      for (const row of rows) {
        insertSampleStmt.run(
          row.seriesKey,
          row.scope || 'live',
          row.source || 'local_poll',
          row.quality || 'raw',
          isoTimestamp(row.ts),
          Number(row.resolutionSeconds || 1),
          row.value == null ? null : Number(row.value),
          row.valueText ?? null,
          row.unit ?? null,
          row.meta == null ? null : JSON.stringify(row.meta)
        );
      }
      for (const slotRow of buildMaterializedEnergySlotWrites(rows)) {
        const stmt = slotRow.writeMode === 'replace'
          ? insertReplacedEnergySlotStmt
          : insertAccumulatedEnergySlotStmt;
        stmt.run(
          slotRow.slotStartUtc,
          slotRow.seriesKey,
          slotRow.sourceKind,
          slotRow.quality,
          slotRow.valueNum,
          slotRow.unit,
          slotRow.meta == null ? null : JSON.stringify(slotRow.meta)
        );
      }
      db.exec('COMMIT');
    } catch (error) {
      db.exec('ROLLBACK');
      throw error;
    }
  }

  function writeControlEvent(event) {
    insertControlEventStmt.run(
      event.eventType,
      event.target ?? null,
      event.valueNum ?? null,
      event.valueText ?? null,
      event.reason ?? null,
      event.source || 'runtime',
      isoTimestamp(event.ts),
      event.meta == null ? null : JSON.stringify(event.meta)
    );
  }

  function writeScheduleSnapshot(snapshot) {
    insertScheduleSnapshotStmt.run(
      isoTimestamp(snapshot.ts),
      JSON.stringify(snapshot.rules || []),
      snapshot.defaultGridSetpointW ?? null,
      snapshot.defaultChargeCurrentA ?? null,
      snapshot.source || 'runtime'
    );
  }

  function writeOptimizerRun(run) {
    insertOptimizerRunStmt.run(
      run.optimizer,
      isoTimestamp(run.runStartedAt || new Date()),
      isoTimestamp(run.runFinishedAt || new Date()),
      run.status || 'applied',
      run.inputJson == null ? null : JSON.stringify(run.inputJson),
      run.resultJson == null ? null : JSON.stringify(run.resultJson),
      run.source || 'runtime',
      run.externalRunId ?? null
    );
    const rowId = Number(db.prepare('SELECT last_insert_rowid() AS id').get().id);

    db.exec('BEGIN');
    try {
      for (const row of (run.series || [])) {
        insertOptimizerSeriesStmt.run(
          rowId,
          row.seriesKey,
          row.scope || 'output',
          isoTimestamp(row.ts),
          Number(row.resolutionSeconds || 3600),
          row.value == null ? null : Number(row.value),
          row.unit ?? null
        );
      }
      db.exec('COMMIT');
    } catch (error) {
      db.exec('ROLLBACK');
      throw error;
    }
    return rowId;
  }

  function buildRollups({ now = new Date() } = {}) {
    const current = new Date(now);
    let inserted = 0;
    for (const interval of rollupIntervals) {
      const end = floorToInterval(current, interval);
      const start = new Date(end.getTime() - interval * 1000);
      const rows = db.prepare(`
        SELECT series_key, AVG(value_num) AS avg_value, unit
        FROM timeseries_samples
        WHERE scope != 'rollup'
          AND value_num IS NOT NULL
          AND ts_utc >= ?
          AND ts_utc < ?
        GROUP BY series_key, unit
      `).all(start.toISOString(), end.toISOString());

      for (const row of rows) {
        insertSampleStmt.run(
          row.series_key,
          'rollup',
          'rollup',
          'aggregated',
          start.toISOString(),
          Number(interval),
          Number(row.avg_value),
          null,
          row.unit ?? null,
          JSON.stringify({ bucketStart: start.toISOString(), bucketEnd: end.toISOString() })
        );
        inserted += 1;
      }
    }
    return { inserted };
  }

  function cleanupRawSamples({ now = new Date() } = {}) {
    const cutoff = new Date(new Date(now).getTime() - rawRetentionDays * 24 * 60 * 60 * 1000).toISOString();
    const result = db.prepare(`
      DELETE FROM timeseries_samples
      WHERE scope != 'rollup'
        AND ts_utc < ?
    `).run(cutoff);
    return Number(result.changes || 0);
  }

  function getTelemetryBounds() {
    const row = db.prepare(`
      SELECT MIN(ts_utc) AS earliest, MAX(ts_utc) AS latest
      FROM timeseries_samples
      WHERE series_key NOT LIKE 'price_%'
    `).get();
    return {
      earliest: row?.earliest || null,
      latest: row?.latest || null
    };
  }

  function listMissingPriceBuckets({ start = null, end = null, seriesKeys = DEFAULT_TELEMETRY_BACKFILL_SERIES } = {}) {
    const keys = Array.isArray(seriesKeys) && seriesKeys.length ? seriesKeys : DEFAULT_TELEMETRY_BACKFILL_SERIES;
    const placeholders = keys.map(() => '?').join(', ');
    const telemetryRows = db.prepare(`
      SELECT ts_utc
      FROM timeseries_samples
      WHERE series_key IN (${placeholders})
        ${start ? 'AND ts_utc >= ?' : ''}
        ${end ? 'AND ts_utc < ?' : ''}
    `).all(...keys, ...(start ? [isoTimestamp(start)] : []), ...(end ? [isoTimestamp(end)] : []));
    // Eine Stunde Rand, damit Stundenpreise am Bereichsrand ihre Nachbarn sehen
    // und ein :00-Preis vor `start` seine :15/:30/:45 deckt.
    const priceRows = db.prepare(`
      SELECT series_key, ts_utc, MAX(resolution_seconds) AS resolution_seconds
      FROM timeseries_samples
      WHERE series_key = 'price_ct_kwh'
        AND value_num IS NOT NULL
        ${start ? 'AND ts_utc >= ?' : ''}
        ${end ? 'AND ts_utc < ?' : ''}
      GROUP BY series_key, ts_utc
    `).all(
      ...(start ? [new Date(new Date(isoTimestamp(start)).getTime() - PRICE_COVERAGE_PAD_MS).toISOString()] : []),
      ...(end ? [new Date(new Date(isoTimestamp(end)).getTime() + PRICE_COVERAGE_PAD_MS).toISOString()] : [])
    );

    const telemetryBuckets = new Set(telemetryRows.map((row) => bucketIso(row.ts_utc, DEFAULT_PRICE_BUCKET_SECONDS)));
    const pricedBuckets = new Set(expandHourlyPriceRows(priceRows).map((row) => bucketIso(row.ts_utc, DEFAULT_PRICE_BUCKET_SECONDS)));

    return [...telemetryBuckets].filter((ts) => !pricedBuckets.has(ts)).sort();
  }

  function listAggregatedEnergySlots({ start, end, bucketSeconds = DEFAULT_PRICE_BUCKET_SECONDS, scopes = null }) {
    const scopeList = Array.isArray(scopes)
      ? scopes.map((scope) => String(scope || '').trim()).filter(Boolean)
      : [];
    const scopeClause = scopeList.length
      ? ` AND scope IN (${scopeList.map(() => '?').join(', ')})`
      : '';
    const rows = db.prepare(`
      SELECT series_key, scope, ts_utc, resolution_seconds, value_num, meta_json
      FROM timeseries_samples
      WHERE series_key IN (
        'grid_import_w',
        'grid_export_w',
        'grid_total_w',
        'pv_total_w',
        'pv_ac_w',
        'battery_power_w',
        'battery_charge_w',
        'battery_discharge_w',
        'load_power_w',
        'vrm_solar_yield_w',
        'vrm_site_consumption_w',
        'vrm_grid_import_ref_w',
        'vrm_grid_export_ref_w',
        'vrm_consumption_input_w',
        'vrm_consumption_output_w',
        'self_consumption_w',
        'solar_direct_use_w',
        'solar_to_battery_w',
        'solar_to_grid_w',
        'grid_direct_use_w',
        'grid_to_battery_w',
        'battery_direct_use_w',
        'battery_to_grid_w',
        ${SECOND_BATTERY_SERIES.map((k) => `'${k}'`).join(', ')}
      )
        AND value_num IS NOT NULL
        AND ts_utc >= ?
        AND ts_utc < ?
        ${scopeClause}
      ORDER BY ts_utc ASC
    `).all(isoTimestamp(start), isoTimestamp(end), ...scopeList);

    const buckets = new Map();
    for (const row of rows) {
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
        const trackedSeries = [
          'grid_import_w',
          'grid_export_w',
          'pv_total_w',
          'battery_power_w',
          'battery_charge_w',
          'battery_discharge_w',
          'load_power_w'
        ];
        const estimatedSeriesKeys = dropExactBatteryPower(trackedSeries.filter((seriesKey) => flagsForSeries(seriesKey).estimated), {
          powerKind: rawEntriesKind(chosenEntries('battery_power_w')),
          chargeKind: rawEntriesKind(chosenEntries('battery_charge_w')),
          dischargeKind: rawEntriesKind(chosenEntries('battery_discharge_w'))
        });
        const incompleteSeriesKeys = trackedSeries.filter((seriesKey) => flagsForSeries(seriesKey).incomplete);
        return {
          ts,
          importKwh: energyForSeries('grid_import_w'),
          exportKwh: energyForSeries('grid_export_w'),
          gridKwh: energyForSeries('grid_total_w'),
          pvKwh: energyForSeries('pv_total_w'),
          pvAcKwh: energyForSeries('pv_ac_w'),
          batteryKwh: energyForSeries('battery_power_w'),
          batteryChargeKwh: energyForSeries('battery_charge_w'),
          batteryDischargeKwh: energyForSeries('battery_discharge_w'),
          loadKwh: energyForSeries('load_power_w'),
          vrmSolarYieldKwh: energyForSeries('vrm_solar_yield_w'),
          vrmSiteConsumptionKwh: energyForSeries('vrm_site_consumption_w'),
          vrmGridImportRefKwh: energyForSeries('vrm_grid_import_ref_w'),
          vrmGridExportRefKwh: energyForSeries('vrm_grid_export_ref_w'),
          vrmConsumptionInputKwh: energyForSeries('vrm_consumption_input_w'),
          vrmConsumptionOutputKwh: energyForSeries('vrm_consumption_output_w'),
          selfConsumptionKwh: energyForSeries('self_consumption_w'),
          solarDirectUseKwh: energyForSeries('solar_direct_use_w'),
          solarToBatteryKwh: energyForSeries('solar_to_battery_w'),
          solarToGridKwh: energyForSeries('solar_to_grid_w'),
          gridDirectUseKwh: energyForSeries('grid_direct_use_w'),
          gridToBatteryKwh: energyForSeries('grid_to_battery_w'),
          batteryDirectUseKwh: energyForSeries('battery_direct_use_w'),
          batteryToGridKwh: energyForSeries('battery_to_grid_w'),
          ...secondBatteryKwhFields(energyForSeries, rawBucketHasVrmFlows(bucket, bucketSeconds)),
          batteryFlowsVrm: rawBucketHasVrmFlows(bucket, bucketSeconds, BATTERY_FLOW_SERIES),
          estimated: estimatedSeriesKeys.length > 0,
          incomplete: incompleteSeriesKeys.length > 0,
          estimatedSeriesCount: estimatedSeriesKeys.length,
          incompleteSeriesCount: incompleteSeriesKeys.length,
          estimatedSeriesKeys,
          incompleteSeriesKeys
        };
      });
  }

  function listPriceSlots({ start, end, bucketSeconds = DEFAULT_PRICE_BUCKET_SECONDS }) {
    const startIso = isoTimestamp(start);
    const endIso = isoTimestamp(end);
    const startMs = new Date(startIso).getTime();
    const endMs = new Date(endIso).getTime();
    const rows = db.prepare(`
      SELECT series_key, ts_utc, resolution_seconds, value_num
      FROM timeseries_samples
      WHERE series_key IN ('price_ct_kwh', 'price_eur_mwh')
        AND value_num IS NOT NULL
        AND ts_utc >= ?
        AND ts_utc < ?
      ORDER BY ts_utc ASC
    `).all(new Date(startMs - PRICE_COVERAGE_PAD_MS).toISOString(), new Date(endMs + PRICE_COVERAGE_PAD_MS).toISOString());

    const buckets = new Map();
    for (const row of expandHourlyPriceRows(rows)) {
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

  // T-MPPT-TELEMETRY: rohe 15-min-kWh-Slots einzelner Reihen (pvnode-Export je
  // MPPT). Je (Slot, Reihe) genau eine Quelle. Spiegel des PG-Store-Readers.
  function readMaterializedSeries({ seriesKeys, start, end, sourceKinds = ['local_live', 'vrm_import'] }) {
    const keys = (Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys]).map((k) => String(k || '').trim()).filter(Boolean);
    if (!keys.length) return [];
    const kinds = (Array.isArray(sourceKinds) ? sourceKinds : [sourceKinds]).map((k) => String(k || '').trim()).filter(Boolean);
    const kindClause = kinds.length ? ` AND source_kind IN (${kinds.map(() => '?').join(', ')})` : '';
    const rows = db.prepare(`
      SELECT slot_start_utc, series_key, source_kind, value_num, unit
      FROM energy_slots_15m
      WHERE series_key IN (${keys.map(() => '?').join(', ')})
        AND slot_start_utc >= ?
        AND slot_start_utc < ?
        AND value_num IS NOT NULL
        ${kindClause}
      ORDER BY slot_start_utc ASC, series_key ASC
    `).all(...keys, isoTimestamp(start), isoTimestamp(end), ...kinds);
    return dedupeMaterializedSeries(rows.map((r) => ({
      seriesKey: r.series_key,
      ts: new Date(r.slot_start_utc).toISOString(),
      sourceKind: r.source_kind,
      kWh: Number(r.value_num),
      unit: r.unit || 'kWh'
    })), kinds);
  }

  function listMaterializedEnergySlots({
    start,
    end,
    sourceKinds = ['vrm_import', 'local_live']
  }) {
    const preferredSourceKinds = Array.isArray(sourceKinds)
      ? sourceKinds.map((kind) => String(kind || '').trim()).filter(Boolean)
      : ['vrm_import', 'local_live'];
    const sourceClause = preferredSourceKinds.length
      ? ` AND source_kind IN (${preferredSourceKinds.map(() => '?').join(', ')})`
      : '';
    const seriesList = [...MATERIALIZED_ENERGY_SERIES];
    const rows = db.prepare(`
      SELECT slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json
      FROM energy_slots_15m
      WHERE series_key IN (${seriesList.map(() => '?').join(', ')})
        AND slot_start_utc >= ?
        AND slot_start_utc < ?
        ${sourceClause}
      ORDER BY slot_start_utc ASC, series_key ASC, source_kind ASC
    `).all(
      ...seriesList,
      isoTimestamp(start),
      isoTimestamp(end),
      ...preferredSourceKinds
    );

    const buckets = new Map();
    for (const row of rows) {
      const bucket = buckets.get(row.slot_start_utc) || new Map();
      const bySeries = bucket.get(row.series_key) || new Map();
      bySeries.set(row.source_kind, row);
      bucket.set(row.series_key, bySeries);
      buckets.set(row.slot_start_utc, bucket);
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
          if (row) {
            selectedSourceKinds.add(row.source_kind);
            for (const key of bySource.keys()) availableSourceKinds.add(key);
          }
          return row;
        };
        const energyForSeries = (seriesKey) => Number(pickSeriesRow(seriesKey)?.value_num || 0);
        const flagsForSeries = (seriesKey) => {
          const meta = parseMetaJson(pickSeriesRow(seriesKey)?.meta_json);
          return {
            estimated: meta?.estimated === true,
            incomplete: meta?.incomplete === true
          };
        };
        const trackedSeries = [
          'grid_import_w',
          'grid_export_w',
          'pv_total_w',
          'battery_power_w',
          'battery_charge_w',
          'battery_discharge_w',
          'load_power_w'
        ];
        const estimatedSeriesKeys = dropExactBatteryPower(trackedSeries.filter((seriesKey) => flagsForSeries(seriesKey).estimated), {
          powerKind: pickSeriesRow('battery_power_w')?.source_kind ?? null,
          chargeKind: pickSeriesRow('battery_charge_w')?.source_kind ?? null,
          dischargeKind: pickSeriesRow('battery_discharge_w')?.source_kind ?? null
        });
        const incompleteSeriesKeys = trackedSeries.filter((seriesKey) => flagsForSeries(seriesKey).incomplete);
        const selectedKinds = [...selectedSourceKinds];
        const overallSourceKind = selectedKinds.length === 1 ? selectedKinds[0] : (selectedKinds.length > 1 ? 'mixed' : null);
        return {
          ts,
          importKwh: energyForSeries('grid_import_w'),
          exportKwh: energyForSeries('grid_export_w'),
          gridKwh: energyForSeries('grid_total_w'),
          pvKwh: energyForSeries('pv_total_w'),
          pvAcKwh: energyForSeries('pv_ac_w'),
          batteryKwh: energyForSeries('battery_power_w'),
          batteryChargeKwh: energyForSeries('battery_charge_w'),
          batteryDischargeKwh: energyForSeries('battery_discharge_w'),
          loadKwh: energyForSeries('load_power_w'),
          vrmSolarYieldKwh: energyForSeries('vrm_solar_yield_w'),
          vrmSiteConsumptionKwh: energyForSeries('vrm_site_consumption_w'),
          vrmGridImportRefKwh: energyForSeries('vrm_grid_import_ref_w'),
          vrmGridExportRefKwh: energyForSeries('vrm_grid_export_ref_w'),
          vrmConsumptionInputKwh: energyForSeries('vrm_consumption_input_w'),
          vrmConsumptionOutputKwh: energyForSeries('vrm_consumption_output_w'),
          selfConsumptionKwh: energyForSeries('self_consumption_w'),
          solarDirectUseKwh: energyForSeries('solar_direct_use_w'),
          solarToBatteryKwh: energyForSeries('solar_to_battery_w'),
          solarToGridKwh: energyForSeries('solar_to_grid_w'),
          gridDirectUseKwh: energyForSeries('grid_direct_use_w'),
          gridToBatteryKwh: energyForSeries('grid_to_battery_w'),
          batteryDirectUseKwh: energyForSeries('battery_direct_use_w'),
          batteryToGridKwh: energyForSeries('battery_to_grid_w'),
          ...secondBatteryKwhFields(energyForSeries, slotFlowsFromVrm(bucket, preferredSourceKinds)),
          batteryFlowsVrm: slotFlowsFromVrm(bucket, preferredSourceKinds, BATTERY_FLOW_SERIES),
          sourceKind: overallSourceKind,
          sourceKinds: [...availableSourceKinds].sort(),
          estimated: estimatedSeriesKeys.length > 0,
          incomplete: incompleteSeriesKeys.length > 0,
          estimatedSeriesCount: estimatedSeriesKeys.length,
          incompleteSeriesCount: incompleteSeriesKeys.length,
          estimatedSeriesKeys,
          incompleteSeriesKeys
        };
      });
  }

  function listImportJobRanges({
    jobTypes = [],
    statuses = ['completed'],
    sourceAccount = null,
    requestedFrom = null,
    requestedTo = null
  } = {}) {
    const typeList = Array.isArray(jobTypes)
      ? jobTypes.map((value) => String(value || '').trim()).filter(Boolean)
      : [];
    const statusList = Array.isArray(statuses)
      ? statuses.map((value) => String(value || '').trim()).filter(Boolean)
      : [];
    const clauses = ['requested_from IS NOT NULL', 'requested_to IS NOT NULL'];
    const params = [];

    if (typeList.length) {
      clauses.push(`job_type IN (${typeList.map(() => '?').join(', ')})`);
      params.push(...typeList);
    }
    if (statusList.length) {
      clauses.push(`status IN (${statusList.map(() => '?').join(', ')})`);
      params.push(...statusList);
    }
    if (sourceAccount) {
      clauses.push('source_account = ?');
      params.push(String(sourceAccount));
    }
    if (requestedFrom) {
      clauses.push('requested_to > ?');
      params.push(isoTimestamp(requestedFrom));
    }
    if (requestedTo) {
      clauses.push('requested_from < ?');
      params.push(isoTimestamp(requestedTo));
    }

    return db.prepare(`
      SELECT job_type, status, requested_from, requested_to, imported_rows, source_account, meta_json
      FROM import_jobs
      WHERE ${clauses.join(' AND ')}
      ORDER BY requested_from ASC, requested_to ASC
    `).all(...params).map((row) => ({
      jobType: row.job_type,
      status: row.status,
      requestedFrom: row.requested_from,
      requestedTo: row.requested_to,
      importedRows: Number(row.imported_rows || 0),
      sourceAccount: row.source_account || null,
      meta: parseMetaJson(row.meta_json)
    }));
  }

  function mapSolarMarketValueRow(row) {
    if (!row) return null;
    return {
      scope: row.scope,
      key: row.key,
      ctKwh: Number(row.ct_kwh),
      source: row.source,
      fetchedAt: row.fetched_at,
      lastAttemptAt: row.last_attempt_at || null,
      cooldownUntil: row.cooldown_until || null,
      status: row.status,
      error: row.error || null
    };
  }

  function mapSolarMarketValueAttemptRow(row) {
    if (!row) return null;
    return {
      year: Number(row.year),
      lastAttemptAt: row.last_attempt_at,
      cooldownUntil: row.cooldown_until || null,
      status: row.status,
      error: row.error || null
    };
  }

  // Query arbitrary telemetry series (e.g. battery_soc_pct) with rollup preference
  function querySeries({ seriesKeys, start, end, maxResolution = 900, bucketSec = null }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    if (!keys.length) return [];
    const placeholders = keys.map(() => '?').join(', ');
    const rows = db.prepare(`
      SELECT series_key, ts_utc, resolution_seconds, value_num, unit
      FROM timeseries_samples
      WHERE series_key IN (${placeholders})
        AND ts_utc >= ? AND ts_utc < ?
        AND resolution_seconds <= ?
      ORDER BY ts_utc ASC, resolution_seconds DESC
    `).all(...keys, isoTimestamp(start), isoTimestamp(end), resolutionFilterLimit(maxResolution));
    // Deduplicate: prefer higher resolution for each (series_key, ts bucket)
    const seen = new Map();
    const result = [];
    for (const row of rows) {
      // bucketSec (Strix H-0003): auf das angefragte Fenster zusammenfassen.
      const win = Number.isInteger(bucketSec) && bucketSec > 0 ? bucketSec : Math.min(row.resolution_seconds, 900);
      const bucket = `${row.series_key}|${bucketIso(row.ts_utc, win)}`;
      if (!seen.has(bucket)) {
        seen.set(bucket, true);
        result.push({
          key: row.series_key,
          ts: row.ts_utc,
          value: row.value_num,
          unit: row.unit,
          resolution: row.resolution_seconds
        });
      }
    }
    return result;
  }

  // Abdeckung von Reihen in genau einer Aufloesung, ohne die Zeilen zu laden
  // (PV-Strings-Uebersicht: bis zu 2 Jahre 5-Minuten-Werte je Reihe).
  function seriesStats({ seriesKeys, resolution, start = null, end = null }) {
    const keys = Array.isArray(seriesKeys) ? seriesKeys : [seriesKeys];
    const out = Object.fromEntries(keys.map((k) => [k, { count: 0, firstTs: null, lastTs: null }]));
    if (!keys.length) return out;
    const params = [...keys, resolution];
    let range = '';
    if (start) { params.push(new Date(start).toISOString()); range += ' AND ts_utc >= ?'; }
    if (end) { params.push(new Date(end).toISOString()); range += ' AND ts_utc < ?'; }
    const rows = db.prepare(`
      SELECT series_key, COUNT(*) AS n, MIN(ts_utc) AS first_ts, MAX(ts_utc) AS last_ts
      FROM timeseries_samples WHERE series_key IN (${keys.map(() => '?').join(', ')}) AND resolution_seconds = ?${range}
      GROUP BY series_key
    `).all(...params);
    for (const r of rows) out[r.series_key] = { count: Number(r.n || 0), firstTs: r.first_ts || null, lastTs: r.last_ts || null };
    return out;
  }

  return {
    dbPath,
    querySeries,
    seriesStats,
    listTables() {
      return db.prepare(`SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name`).all().map((row) => row.name);
    },
    countRows(table, filters = {}) {
      const tableName = assertSqlIdentifier(table, 'table');
      const knownTables = this.listTables();
      if (!knownTables.includes(tableName)) {
        throw new Error(`Unknown table: ${tableName}`);
      }

      // Legacy string support: validate safe WHERE patterns (column = 'value' or column LIKE 'pattern')
      if (typeof filters === 'string') {
        const safeWherePattern = /^[A-Za-z_][A-Za-z0-9_]*\s+(=|LIKE|!=|<>|<|>|<=|>=)\s+'[^']*'(\s+AND\s+[A-Za-z_][A-Za-z0-9_]*\s+(=|LIKE|!=|<>|<|>|<=|>=)\s+'[^']*')*$/i;
        if (filters === '1=1') {
          return Number(db.prepare(`SELECT COUNT(*) AS count FROM ${tableName}`).get().count);
        }
        if (!safeWherePattern.test(filters.trim())) {
          throw new Error(`unsafe WHERE clause: ${filters}`);
        }
        return Number(db.prepare(`SELECT COUNT(*) AS count FROM ${tableName} WHERE ${filters}`).get().count);
      }

      if (filters == null || typeof filters !== 'object' || Array.isArray(filters)) {
        throw new Error('filters must be an object');
      }
      const clauses = [];
      const params = [];
      for (const [column, value] of Object.entries(filters)) {
        const columnName = assertSqlIdentifier(column, 'column');
        clauses.push(`${columnName} = ?`);
        params.push(value);
      }
      const whereClause = clauses.length ? ` WHERE ${clauses.join(' AND ')}` : '';
      return Number(db.prepare(`SELECT COUNT(*) AS count FROM ${tableName}${whereClause}`).get(...params).count);
    },
    writeSamples,
    writeControlEvent,
    writeScheduleSnapshot,
    writeOptimizerRun,
    writeImportJob(job) {
      insertImportJobStmt.run(
        job.jobType,
        isoTimestamp(job.startedAt || new Date()),
        isoTimestamp(job.finishedAt || new Date()),
        job.status || 'completed',
        job.requestedFrom ?? null,
        job.requestedTo ?? null,
        Number(job.importedRows || 0),
        job.sourceAccount ?? null,
        job.meta == null ? null : JSON.stringify(job.meta)
      );
      return Number(db.prepare('SELECT last_insert_rowid() AS id').get().id);
    },
    buildRollups,
    cleanupRawSamples,
    getTelemetryBounds,
    listMissingPriceBuckets,
    listAggregatedEnergySlots,
    listMaterializedEnergySlots,
    readMaterializedSeries,
    listImportJobRanges,
    listPriceSlots,
    upsertSolarMarketValue(entry = {}) {
      const fetchedAt = isoTimestamp(entry.fetchedAt || new Date());
      upsertSolarMarketValueStmt.run(
        String(entry.scope || ''),
        String(entry.key || ''),
        Number(entry.ctKwh),
        String(entry.source || 'energy_charts'),
        fetchedAt,
        entry.lastAttemptAt ? isoTimestamp(entry.lastAttemptAt) : fetchedAt,
        entry.cooldownUntil ? isoTimestamp(entry.cooldownUntil) : null,
        entry.status || 'ready',
        entry.error ?? null
      );
    },
    getSolarMarketValue({ scope, key } = {}) {
      return mapSolarMarketValueRow(getSolarMarketValueStmt.get(String(scope || ''), String(key || '')));
    },
    listSolarMarketValuesForYear({ year } = {}) {
      const numericYear = Number(year);
      if (!Number.isInteger(numericYear)) {
        return {
          hasAny: false,
          summary: { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} },
          cooldownUntil: null
        };
      }
      const yearPrefix = `${numericYear}-`;
      const nextYearPrefix = `${numericYear + 1}-`;
      const rows = listSolarMarketValuesForYearStmt.all(yearPrefix, nextYearPrefix, numericYear, String(numericYear));
      const summary = summarizeSolarMarketValueRows(rows.map((row) => mapSolarMarketValueRow(row)));
      const attempt = mapSolarMarketValueAttemptRow(getSolarMarketValueAttemptStmt.get(numericYear));
      const monthlyKeys = Object.keys(summary.monthlyCtKwhByMonth);
      const annualKeys = Object.keys(summary.annualCtKwhByYear);
      return {
        hasAny: rows.length > 0,
        hasComplete: isCompleteHistoricalSolarMarketValueYear({
          year: numericYear,
          monthlyKeys,
          annualKeys
        }),
        summary,
        cooldownUntil: attempt?.cooldownUntil || null,
        attempt
      };
    },
    markSolarMarketValueAttempt(entry = {}) {
      const numericYear = Number(entry.year);
      if (!Number.isInteger(numericYear)) return;
      upsertSolarMarketValueAttemptStmt.run(
        numericYear,
        isoTimestamp(entry.attemptedAt || new Date()),
        entry.cooldownUntil ? isoTimestamp(entry.cooldownUntil) : null,
        String(entry.status || 'ready'),
        entry.error ?? null
      );
    },
    getSolarMarketValueAttempt({ year } = {}) {
      const numericYear = Number(year);
      if (!Number.isInteger(numericYear)) return null;
      return mapSolarMarketValueAttemptRow(getSolarMarketValueAttemptStmt.get(numericYear));
    },
    hasCompleteSolarMarketValueYear({ year } = {}) {
      return this.listSolarMarketValuesForYear({ year }).hasComplete === true;
    },
    getStatus() {
      const lastSample = db.prepare(`SELECT MAX(ts_utc) AS value FROM timeseries_samples`).get().value;
      const lastEvent = db.prepare(`SELECT MAX(ts_utc) AS value FROM control_events`).get().value;
      return {
        dbPath,
        rawRetentionDays,
        rollupIntervals: [...rollupIntervals],
        lastWriteAt: lastEvent || lastSample || null,
        sampleRows: Number(db.prepare(`SELECT COUNT(*) AS count FROM timeseries_samples`).get().count),
        eventRows: Number(db.prepare(`SELECT COUNT(*) AS count FROM control_events`).get().count)
      };
    },
    close() {
      db.close();
    }
  };
}
