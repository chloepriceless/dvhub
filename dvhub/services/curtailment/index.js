// services/curtailment/index.js -- T-CURTAIL Increment 2b orchestrator.
// Wires the pure calibration engine to live prod data:
//   - GHI per slot         <- weather_observed (hourly; a 15-min slot uses its
//                             containing UTC hour; loxone_measured preferred)
//   - PV actual per slot   <- energy_slots_15m series_key='pv_total_w' (kWh/slot)
//   - spot price per slot  <- timeseries_samples series_key='price_ct_kwh' (15-min)
// CLEAN day = a local (Berlin) day with NO negative-price slot (= unthrottled) ->
// calibration reference. CURTAILED slot = negative-price slot -> curtailed =
// max(0, wouldHave - actual). Calibration slopes persist in pv_calibration.
//
// Deterministic: pure functions below + closed-form solar position + zero-random
// fit => same data yields the same numbers. See T-CURTAIL-IRRADIANCE-DESIGN.md.

import crypto from 'node:crypto';
import { solarElevationDeg, elevationBand } from './solar-position.js';
import { calibrateSteps, estimateWouldHaveW, binKeyFor, runSteps, runStepsYielding } from './calibration.js';
import { localDate } from '../../tz-fast.js';
import { controlPlantsKwp, forecastPlants } from '../forecast/effective-pv.js';

const ARRAY_ID = 'total'; // single aggregated array (prod has one plant)

// --- pure helpers (exported for testing) ---

/** Epoch ms truncated to the start of its UTC hour. */
export function hourKey(tsMs) {
  return Math.floor(tsMs / 3600000) * 3600000;
}

/** Start of the 15-min slot (ms) — for sub-hourly measured-GHI matching. */
export function slotKey(tsMs) {
  return Math.floor(tsMs / 900000) * 900000;
}

/** Local (Europe/Berlin) calendar date 'YYYY-MM-DD' for an instant. Deterministic. */
export function berlinDate(tsMs) {
  return localDate(tsMs, 'Europe/Berlin');
}

/**
 * GHI/temperature per UTC hour from weather_observed rows, preferring measured
 * sources over reanalysis when both cover the same hour.
 * @param {Array<{ts_utc,ghi_wm2,temperature_c,source}>} rows
 * @returns {Map<number,{ghi:number|null,temp:number|null,source:string}>}
 */
// Source-priority for GHI ranking, driven by forecast.ghiPrimarySource.
//   'measured' (default): local station > ERA5 archive > forecast.
//   'archive'           : ERA5 archive > local station > forecast.
// The forecast (source 'forecast:*') is always the last-resort gap-filler.
export function rankFor(primary) {
  if (primary === 'archive') {
    return (s) => (s === 'open_meteo_archive' ? 0 : s === 'loxone_measured' ? 1 : 2);
  }
  return (s) => (s === 'loxone_measured' ? 0 : s === 'open_meteo_archive' ? 1 : 2);
}

export function buildGhiByHour(rows, opts) {
  return runSteps(buildGhiByHourSteps(rows, opts));
}

function* buildGhiByHourSteps(rows, { primary = 'measured' } = {}) {
  const rank = rankFor(primary);
  const map = new Map();
  let i = 0;
  for (const r of rows) {
    if ((++i & 255) === 0) yield;
    const k = hourKey(new Date(r.ts_utc).getTime());
    const prev = map.get(k);
    if (!prev || rank(r.source) < rank(prev.source)) {
      map.set(k, { ghi: r.ghi_wm2 == null ? null : Number(r.ghi_wm2), temp: r.temperature_c == null ? null : Number(r.temperature_c), source: r.source });
    }
  }
  return map;
}

/**
 * Slot-aware GHI index. `byHour` is the hourly ranking above (all sources);
 * `bySlot` holds ONLY sub-hourly MEASURED GHI (source 'loxone_measured',
 * stamped at 15-min slots by the mqtt-weather tee — T-CURTAIL 1b) keyed by
 * 15-min slot. resolveGhi() prefers a per-slot measurement, falling back to the
 * hour — so when a fine measured source exists, each 15-min PV slot is paired
 * with its OWN irradiance instead of four quarters sharing one hourly value.
 * Archive/forecast (hourly) only ever populate byHour.
 * @param {Array<{ts_utc,ghi_wm2,temperature_c,source,resolution_seconds?}>} rows
 * @returns {{byHour: Map, bySlot: Map}}
 */
export function buildGhiIndex(rows, opts) {
  return runSteps(buildGhiIndexSteps(rows, opts));
}

function* buildGhiIndexSteps(rows, { primary = 'measured' } = {}) {
  const bySlot = new Map();
  let i = 0;
  const hourlyRows = [];
  // When the operator prefers the ERA5 archive, the local 15-min station is
  // demoted to a fallback — so its fine measurements do NOT pre-empt the hourly
  // archive at slot level (bySlot stays empty for loxone_measured).
  const useFineMeasured = primary !== 'archive';
  for (const r of rows) {
    if ((++i & 255) === 0) yield;
    const res = r.resolution_seconds == null ? null : Number(r.resolution_seconds);
    const isFineMeasured = useFineMeasured && r.source === 'loxone_measured' && (res == null || res < 3600);
    if (isFineMeasured) {
      const k = slotKey(new Date(r.ts_utc).getTime());
      if (!bySlot.has(k)) {
        bySlot.set(k, {
          ghi: r.ghi_wm2 == null ? null : Number(r.ghi_wm2),
          temp: r.temperature_c == null ? null : Number(r.temperature_c),
          source: r.source,
        });
      }
    } else {
      // archive / forecast / hourly-measured (and ALL rows when primary=archive)
      // -> the hourly fallback bucket, ranked per the operator's preference.
      hourlyRows.push(r);
    }
  }
  return { byHour: yield* buildGhiByHourSteps(hourlyRows, { primary }), bySlot };
}

/**
 * Resolve GHI for a slot instant. Accepts EITHER a slot-aware index
 * ({byHour, bySlot}) — prefers a per-15-min measurement, else the hour — OR a
 * plain hourly Map (back-compat with callers/tests passing buildGhiByHour's
 * result directly).
 */
export function resolveGhi(g, ts) {
  if (!g) return undefined;
  if (g.byHour instanceof Map) {
    const fine = g.bySlot && g.bySlot.get(slotKey(ts));
    if (fine && fine.ghi != null) return fine;
    return g.byHour.get(hourKey(ts));
  }
  if (typeof g.get === 'function') return g.get(hourKey(ts));  // plain hourly Map
  return undefined;
}

/** Set of Berlin dates that contain at least one negative-price slot. */
export function buildDirtyDays(priceRows) {
  return runSteps(buildDirtyDaysSteps(priceRows));
}

function* buildDirtyDaysSteps(priceRows) {
  const dirty = new Set();
  let i = 0;
  for (const r of priceRows) {
    if ((++i & 255) === 0) yield;
    if (Number(r.value_num) < 0) dirty.add(berlinDate(new Date(r.ts_utc).getTime()));
  }
  return dirty;
}

/** ts(ms) -> actual PV kWh for the slot, dedup preferring local_live. */
export function buildActualByTs(pvRows) {
  return runSteps(buildActualByTsSteps(pvRows));
}

function* buildActualByTsSteps(pvRows) {
  const map = new Map();
  let i = 0;
  for (const r of pvRows) {
    if ((++i & 255) === 0) yield;
    const ts = new Date(r.slot_start_utc).getTime();
    if (!map.has(ts)) map.set(ts, Number(r.value_num)); // rows arrive local_live-first
  }
  return map;
}

/**
 * Build clean-day calibration samples (one per PV slot on a clean day that has
 * GHI). Pure given the resolved inputs.
 */
export function buildSamples(args) {
  return runSteps(buildSamplesSteps(args));
}

// Sonnenstand je Slot ist teuer: Haltepunkt alle 16 Slots.
function* buildSamplesSteps({ actualByTs, ghiByHour, dirtyDays, kWp, lat, lon }) {
  const samples = [];
  let i = 0;
  for (const [ts, actualKwh] of actualByTs) {
    if ((++i & 15) === 0) yield;
    if (dirtyDays.has(berlinDate(ts))) continue;           // skip throttled days
    const g = resolveGhi(ghiByHour, ts);
    if (!g || g.ghi == null) continue;
    const elev = solarElevationDeg(lat, lon, new Date(ts));
    const band = elevationBand(elev);
    if (band < 0) continue;                                 // night
    samples.push({
      ts,
      arrayId: ARRAY_ID,
      ghi: g.ghi,
      actualW: actualKwh * 4000,                            // kWh/15min -> avg W
      kWp,
      ambientC: g.temp,
      month: new Date(ts).getUTCMonth() + 1,
      elevBand: band,
    });
  }
  return samples;
}

/**
 * Anlagengröße der Kalibrierung, fest geschrieben (M34): immer zwei Nachkommastellen, beim Schreiben
 * und Lesen dieselbe Rundung. Verglichen wird als Zahl, nie als Text (24.2 und 24.20 sind gleich).
 */
export function calibrationKwpTag(kWp) {
  const n = Number(kWp);
  return Number.isFinite(n) && n > 0 ? (Math.round(n * 100) / 100).toFixed(2) : null;
}

/** Gespeicherter Hash: `<Hash>;kwp=<Größe>`. Alte Zeilen ohne Größe bleiben gültig. */
export function storedInputsHash(inputsHash, kWp) {
  const tag = calibrationKwpTag(kWp);
  return tag ? `${inputsHash};kwp=${tag}` : inputsHash;
}

/** Größe aus einem gespeicherten Hash, sonst null (alte Zeile ohne Größe). */
export function kwpFromInputsHash(stored) {
  const m = /;kwp=(\d+(?:\.\d+)?)$/.exec(String(stored ?? ''));
  return m ? Number(m[1]) : null;
}

/** Passt die Kalibrierung zur aktuellen Größe? Alte Zeilen ohne Größe gelten wie bisher. */
export function calibrationMatchesKwp(binRows, kWp) {
  const current = Number(calibrationKwpTag(kWp));
  for (const row of binRows) {
    const cal = kwpFromInputsHash(row.inputs_hash);
    if (cal != null && Number(calibrationKwpTag(cal)) !== current) return { ok: false, calibratedKwp: cal };
  }
  return { ok: true, calibratedKwp: null };
}

/** Deterministic hash of the calibration inputs (for refit-skip + audit). */
export function calibrationInputsHash({ kWp, samples }) {
  let sx = 0, sy = 0;
  for (const s of samples) { sx += s.ghi; sy += s.actualW; }
  const canon = JSON.stringify({ kWp, n: samples.length, sx: Math.round(sx), sy: Math.round(sy) });
  return crypto.createHash('sha1').update(canon).digest('hex').slice(0, 16);
}

/**
 * Keep only the bins from the MOST-RECENT calibration generation.
 *
 * recalibrate() upserts and never deletes, so when the recency window or the
 * fit method changes, bins for months the latest run did NOT cover linger from
 * an older run. Seen on prod: a sub-1-year recency window anchored "now" starts
 * in September, so it never re-fits July/August — those months keep the OLD
 * full-history bins whose summer slopes had collapsed to ~0.07 (exactly the
 * pre-2026-06-14 fit that the recency + upper-envelope change repaired).
 * Applying them would massively UNDER-estimate curtailment for Jul/Aug. A bin
 * is "current" iff it shares the inputs_hash of the most-recently-written row —
 * every bin from one recalibrate run shares one inputs_hash AND one write
 * timestamp (the upsert stamps updated_at = NOW() across the whole batch).
 * Stale months then correctly fall back to the current global slope in
 * computeCurtailment. No deletion needed — the stale rows just stop being read.
 * Back-compat: a single generation (one shared hash, or legacy null-hash rows)
 * passes through unchanged.
 * @param {Array<{inputs_hash?:string|null, updated_at?:string|Date}>} binRows
 * @returns {Array} subset of binRows belonging to the latest generation
 */
export function latestGenerationBins(binRows) {
  if (!Array.isArray(binRows) || binRows.length === 0) return [];
  let best = null;
  for (const r of binRows) {
    const t = r.updated_at ? new Date(r.updated_at).getTime() : 0;
    if (best == null || t > best.t) best = { t, hash: r.inputs_hash ?? null };
  }
  if (best && best.hash != null) return binRows.filter(r => (r.inputs_hash ?? null) === best.hash);
  // Legacy rows without inputs_hash -> group by the newest write timestamp.
  const newest = best ? best.t : 0;
  return binRows.filter(r => (r.updated_at ? new Date(r.updated_at).getTime() : 0) === newest);
}

/**
 * Compute calibrated curtailment over the negative-price slots in range.
 * Fallback ladder per slot: trusted (month,band) slope -> array-global trusted
 * slope -> skipped (counted). Pure given resolved inputs.
 * @returns {{curtailedKwh, expectedKwh, negSlots, computedSlots, fallbackSlots, skippedSlots}}
 */
export function computeCurtailment(args) {
  const r = computeCurtailmentRaw(args);
  return { ...r, curtailedKwh: Math.round(r.curtailedKwh * 100) / 100, expectedKwh: Math.round(r.expectedKwh * 100) / 100 };
}

// Ungerundete Summen: Jede Viertelstunde zählt für sich (GHI je Stunde/Slot, PV und Preis je Slot), daher
// lassen sich Monate einzeln rechnen und addieren — gerundet wird erst die Summe (Monatsablage).
function computeCurtailmentRaw({ priceRows, actualByTs, ghiByHour, bins, pAcRated, kWp, lat, lon }) {
  // array-global fallback slope = sample-weighted mean of trusted bin slopes.
  let wsum = 0, nsum = 0;
  for (const b of bins.values()) {
    if (b.trusted && Number.isFinite(b.slope)) { wsum += b.slope * b.n; nsum += b.n; }
  }
  const globalSlope = nsum > 0 ? wsum / nsum : null;

  let curtailedKwh = 0, expectedKwh = 0;
  let negSlots = 0, computedSlots = 0, fallbackSlots = 0, skippedSlots = 0;

  for (const r of priceRows) {
    if (!(Number(r.value_num) < 0)) continue;               // only curtailed (neg-price) slots
    negSlots++;
    const ts = new Date(r.ts_utc).getTime();
    const g = resolveGhi(ghiByHour, ts);
    if (!g || g.ghi == null) { skippedSlots++; continue; }
    const elev = solarElevationDeg(lat, lon, new Date(ts));
    const band = elevationBand(elev);
    if (band < 0) { skippedSlots++; continue; }             // night -> no PV anyway
    const month = new Date(ts).getUTCMonth() + 1;
    const bin = bins.get(binKeyFor(ARRAY_ID, month, band));
    let slope = (bin && bin.trusted) ? bin.slope : null;
    if (slope == null) { slope = globalSlope; if (slope != null) fallbackSlots++; }
    else computedSlots++;
    if (slope == null) { skippedSlots++; continue; }

    const wouldHaveW = estimateWouldHaveW({ ghi: g.ghi, slope, kWp, ambientC: g.temp, pAcRated });
    if (wouldHaveW == null) { skippedSlots++; continue; }
    const wouldHaveKwh = wouldHaveW / 4000;                  // avg W -> kWh/15min
    const actualKwh = actualByTs.get(ts) ?? 0;
    expectedKwh += wouldHaveKwh;
    curtailedKwh += Math.max(0, wouldHaveKwh - actualKwh);
  }
  return { curtailedKwh, expectedKwh, negSlots, computedSlots, fallbackSlots, skippedSlots };
}

// Monatsablage der Abregelung (05.12.2026): wie die übrigen Kennzahlen der Jahresansicht. Version
// erhöhen, wenn sich die Rechnung ändert.
export const CURTAIL_CACHE_VERSION = 1;
const CURTAIL_CACHE_PREFIX = `curtail|v${CURTAIL_CACHE_VERSION}|`;
const CURTAIL_SUM_KEYS = ['curtailedKwh', 'expectedKwh', 'negSlots', 'computedSlots', 'fallbackSlots', 'skippedSlots'];

// --- orchestrator (DB-bound) ---

function isoTs(d) { return new Date(d).toISOString(); }

/**
 * Kalibrierung anfordern (Route und Befehl, M34).
 * - inProcess: gemeinsamer Betrieb. Wartet bis waitMs auf das Ergebnis, danach { ok:true, running:true }.
 * - commandHandler: Laufzeitprozess im getrennten Betrieb. Bestätigt sofort, damit die serielle
 *   Befehlswarteschlange frei bleibt (Codex 641c3213). Nur eine sofort feststehende Antwort (z. B.
 *   recalibration_busy) kommt direkt zurück.
 * - viaRuntime: Web-Prozess. Nur eine Bestätigung des Laufzeitprozesses ergibt „läuft“. Eine
 *   Zeitüberschreitung oder ein anderer Fehler der Verbindung heißt: nicht verfügbar.
 */
export function createRecalibrationRequester({ service, send = null, pushLog = () => {}, waitMs = 9_000, setTimer = setTimeout, clearTimer = clearTimeout } = {}) {
  const watch = (run) => { run.catch((e) => pushLog('curtail_recalibrate_error', { error: e?.message ?? String(e) })); return run; };
  function raceWith(run, delayFn) {
    let timer = null;
    const late = new Promise((resolve) => { timer = delayFn(() => resolve({ ok: true, running: true })); });
    return Promise.race([run, late]).finally(() => { if (timer != null) clearTimer(timer); });
  }
  return {
    inProcess(win, opts = {}) {
      const run = watch(service.runRecalibration(win, opts));
      return raceWith(run, (fn) => { const t = setTimer(fn, waitMs); t?.unref?.(); return t; });
    },
    commandHandler(payload = {}) {
      const run = watch(service.runRecalibration({ calFrom: payload.calFrom, calTo: payload.calTo }, { strict: payload.strict === true }));
      // Sofort feststehende Antworten sind schon aufgelöst und gewinnen gegen setImmediate.
      return raceWith(run, (fn) => { setImmediate(fn); return null; });
    },
    async viaRuntime(win, opts = {}) {
      if (typeof send !== 'function') return { ok: false, error: 'runtime_unavailable', runtimeUnavailable: true };
      const r = await send('curtailment_recalibrate', { calFrom: win.calFrom, calTo: win.calTo, strict: opts.strict === true });
      if (r?.ok && r.result && typeof r.result === 'object') return r.result;
      return { ok: false, error: r?.error || 'runtime_command_failed', runtimeUnavailable: true };
    },
  };
}

// Kalibrierung: Fenster in Stücken lesen (M34), damit keine Abfrage den Prozess lange blockiert.
const READ_CHUNK_DAYS = 14;
export const RECALIBRATE_AFTER_SIZE_CHANGE_MS = 60_000;
export const RECALIBRATE_SIZE_MIN_GAP_MS = 10 * 60_000;

export function createCurtailmentService(ctx, { store, deps = {} } = {}) {
  const { getCfg, pushLog } = ctx;
  const now = deps.now || (() => Date.now());
  const setTimer = deps.setTimeout || setTimeout;
  const clearTimer = deps.clearTimeout || clearTimeout;
  const yieldOpts = deps.yieldOpts || {};

  function resolveInputs() {
    const cfg = getCfg();
    const kWp = Number(cfg.userEnergyPricing?.totalKwp) || controlPlantsKwp(forecastPlants(cfg));
    const lat = cfg.forecast?.location?.latitude ?? cfg.schedule?.smallMarketAutomation?.location?.latitude;
    const lon = cfg.forecast?.location?.longitude ?? cfg.schedule?.smallMarketAutomation?.location?.longitude;
    return { kWp, lat, lon };
  }

  // includeForecast: merge weather_forecasts GHI as a low-priority fallback.
  // ONLY for the APPLY path (computeForRange) — NOT for calibration, because
  // weather_forecasts mutates (ON CONFLICT UPDATE per fetch) + is pruned, which
  // would make the fitted slopes non-deterministic. The fit stays on the
  // immutable observed/archive GHI only.
  async function readWindow(fromIso, toIso, { includeForecast = false } = {}) {
    const queries = [
      store.query(
        `SELECT slot_start_utc, value_num FROM energy_slots_15m
           WHERE series_key='pv_total_w' AND source_kind IN ('local_live','vrm_import')
             AND slot_start_utc >= $1 AND slot_start_utc < $2
           ORDER BY slot_start_utc ASC, source_kind ASC`, [fromIso, toIso]),
      store.query(
        `SELECT ts_utc, value_num FROM timeseries_samples
           WHERE series_key='price_ct_kwh' AND value_num IS NOT NULL
             AND ts_utc >= $1 AND ts_utc < $2 ORDER BY ts_utc ASC`, [fromIso, toIso]),
      store.query(
        `SELECT ts_utc, ghi_wm2, temperature_c, source, resolution_seconds FROM weather_observed
           WHERE ts_utc >= $1 AND ts_utc < $2 ORDER BY ts_utc ASC`, [fromIso, toIso]),
    ];
    // GHI fallback (T-CURTAIL §10): recent days the ERA5 archive hasn't reached
    // get the Open-Meteo forecast GHI so neg-price slots aren't skipped (which
    // would drop the KPI to the weather-blind PVGIS estimate). Ranked below
    // measured/archive in buildGhiByHour -> only fills gaps.
    if (includeForecast) {
      queries.push(store.query(
        `SELECT ts_utc, ghi_wm2, temperature_c, provider FROM weather_forecasts
           WHERE ghi_wm2 IS NOT NULL AND ts_utc >= $1 AND ts_utc < $2 ORDER BY ts_utc ASC`, [fromIso, toIso]));
    }
    const res = await Promise.all(queries);
    const [pv, price, ghi] = res;
    let ghiRows = ghi.rows;
    if (includeForecast && res[3]) {
      ghiRows = ghiRows.concat(res[3].rows.map((r) => ({
        ts_utc: r.ts_utc, ghi_wm2: r.ghi_wm2, temperature_c: r.temperature_c,
        source: `forecast:${r.provider || 'open_meteo'}`,
      })));
    }
    return { pvRows: pv.rows, priceRows: price.rows, ghiRows };
  }

  /**
   * Recalibrate over [calFrom, calTo] and persist bins. Returns a summary.
   */
  // Das Fenster in Stücken nacheinander lesen; die Zeilen kommen in derselben Reihenfolge wie in
  // einer einzigen Abfrage (halboffene Stücke, nach Zeit sortiert).
  async function readWindowChunked(fromIso, toIso) {
    const out = { pvRows: [], priceRows: [], ghiRows: [] };
    const end = Date.parse(toIso);
    for (let t = Date.parse(fromIso); t < end; t += READ_CHUNK_DAYS * 86400000) {
      const part = await readWindow(isoTs(t), isoTs(Math.min(end, t + READ_CHUNK_DAYS * 86400000)));
      for (const k of ['pvRows', 'priceRows', 'ghiRows']) for (const row of part[k]) out[k].push(row);
    }
    return out;
  }

  /**
   * Recalibrate over [calFrom, calTo] and persist bins. Returns a summary. Rechnet mit Pausen
   * (höchstens ~4 ms am Stück, M34). Nur über runRecalibration() aufrufen, sonst gilt die Sperre nicht.
   */
  async function recalibrateNow({ calFrom, calTo }) {
    const { kWp, lat, lon } = resolveInputs();
    if (!kWp || lat == null || lon == null) return { ok: false, error: 'missing_kwp_or_location' };
    if (isNaN(Date.parse(calFrom)) || isNaN(Date.parse(calTo))) return { ok: false, error: 'invalid_window' };
    const { pvRows, priceRows, ghiRows } = await readWindowChunked(isoTs(calFrom), isoTs(calTo));
    const primary = getCfg()?.forecast?.ghiPrimarySource || 'measured';
    const steps = function* () {
      const ghiByHour = yield* buildGhiIndexSteps(ghiRows, { primary });
      const dirtyDays = yield* buildDirtyDaysSteps(priceRows);
      const actualByTs = yield* buildActualByTsSteps(pvRows);
      const samples = yield* buildSamplesSteps({ actualByTs, ghiByHour, dirtyDays, kWp, lat, lon });
      const fit = yield* calibrateSteps(samples);
      return { dirtyDays, samples, ...fit };
    };
    const { dirtyDays, samples, bins, pAcRatedByArray } = await runStepsYielding(steps(), yieldOpts);
    const inputsHash = calibrationInputsHash({ kWp, samples });
    const fromStr = isoTs(calFrom).slice(0, 10);
    const toStr = isoTs(calTo).slice(0, 10);
    const rows = [];
    for (const b of bins.values()) {
      rows.push({
        array_id: b.arrayId, month: b.month, elev_band: b.elevBand,
        slope: b.slope, sample_count: b.n, trusted: b.trusted, p_ac_rated: b.pAcRated,
        inputs_hash: storedInputsHash(inputsHash, kWp), computed_from: fromStr, computed_to: toStr,
      });
    }
    if (rows.length) await store.upsertCalibrationBins(rows);
    const trusted = rows.filter(r => r.trusted).length;
    pushLog('curtail_recalibrate', { bins: rows.length, trusted, samples: samples.length, dirtyDays: dirtyDays.size, kWp });
    return {
      ok: true, kWp, lat, lon, inputsHash,
      sampleCount: samples.length, dirtyDayCount: dirtyDays.size,
      binCount: rows.length, trustedBins: trusted,
      pAcRated: pAcRatedByArray.get(ARRAY_ID) ?? null,
    };
  }

  /**
   * Compute calibrated curtailment for [from, to] using persisted bins.
   * Optional Monatsablage (05.12.2026, wie die übrigen Kennzahlen der Jahresansicht): `sections` sind
   * abgeschlossene Monate [{ startUtc, endUtc, dataFp }] am Anfang des Fensters, `dataFp` deckt PV und
   * Preise des Monats ab (Prüfwert der Historie). Dazu kommen hier GHI (gemessen + Prognose),
   * Kalibrierung, Anlagengröße, Ort und GHI-Vorrang. Passt der Prüfwert, kommt der Monat aus der
   * Ablage; sonst wird er gerechnet und abgelegt. Der Rest des Fensters wird immer frisch gerechnet.
   */
  async function computeForRange({ from, to, sections = null, cache = null }) {
    const { kWp, lat, lon } = resolveInputs();
    if (!kWp || lat == null || lon == null) return { ok: false, error: 'missing_kwp_or_location' };
    const primary = getCfg()?.forecast?.ghiPrimarySource || 'measured';
    // Only the latest calibration generation — recalibrate upserts (never
    // deletes), so months the current recency window doesn't cover (e.g.
    // Jul/Aug under a <1y window) would otherwise keep stale collapsed-slope
    // bins from the old full-history fit. latestGenerationBins drops them; those
    // months then fall back to the current global slope.
    const binRows = latestGenerationBins(await store.getCalibrationBins(ARRAY_ID));
    // Kalibriert für eine andere Anlagengröße: nicht anwenden, die Historie nimmt dann PVGIS, bis neu
    // kalibriert ist (M34).
    const match = calibrationMatchesKwp(binRows, kWp);
    if (!match.ok) return { ok: false, error: 'calibration_kwp_mismatch', kWp, calibratedKwp: match.calibratedKwp };
    const bins = new Map();
    let pAcRated = null;
    for (const r of binRows) {
      bins.set(binKeyFor(ARRAY_ID, r.month, r.elev_band), { arrayId: ARRAY_ID, month: r.month, elevBand: r.elev_band, slope: r.slope == null ? null : Number(r.slope), n: r.sample_count, trusted: r.trusted });
      if (r.p_ac_rated != null) pAcRated = Number(r.p_ac_rated);
    }
    const computeWindow = async (f, t) => {
      const { pvRows, priceRows, ghiRows } = await readWindow(f, t, { includeForecast: true });
      return computeCurtailmentRaw({ priceRows, actualByTs: buildActualByTs(pvRows), ghiByHour: buildGhiIndex(ghiRows, { primary }), bins, pAcRated, kWp, lat, lon });
    };
    const fromIso = isoTs(from);
    const toIso = isoTs(to);
    const parts = [];
    let liveFrom = fromIso;
    const cached = usableSections(sections, cache, fromIso, toIso);
    if (cached.length) {
      try {
        const weatherFps = await weatherFingerprints(cached);
        const base = crypto.createHash('sha256').update(JSON.stringify({
          v: CURTAIL_CACHE_VERSION, kWp, lat, lon, primary, pAcRated,
          bins: binRows.map((r) => [r.month, r.elev_band, r.slope == null ? null : Number(r.slope), r.sample_count, r.trusted, r.p_ac_rated == null ? null : Number(r.p_ac_rated)])
            .sort((x, y) => (x[0] - y[0]) || (x[1] - y[1])),
        })).digest('hex');
        const entries = await cache.get(CURTAIL_CACHE_PREFIX);
        for (let i = 0; i < cached.length; i++) {
          const sec = cached[i];
          const key = `${CURTAIL_CACHE_PREFIX}${sec.startUtc}|${sec.endUtc}`;
          const fp = crypto.createHash('sha256').update(`${base}|${sec.dataFp}|${weatherFps[i]}`).digest('hex');
          const entry = entries?.get(key);
          let part = null;
          if (entry && entry.fingerprint === fp) {
            try { part = JSON.parse(Buffer.from(entry.payload).toString('utf8')); } catch { part = null; }
            if (!part || !CURTAIL_SUM_KEYS.every((k) => Number.isFinite(part[k]))) part = null;
          }
          if (!part) {
            part = await computeWindow(sec.startUtc, sec.endUtc);
            try { await cache.put(key, fp, Buffer.from(JSON.stringify(part), 'utf8')); } catch { /* Ablage ist nur eine Beschleunigung */ }
          }
          parts.push(part);
          liveFrom = sec.endUtc;
        }
      } catch {
        // Ablage oder Prüfwert nicht lesbar: alles frisch rechnen wie bisher.
        parts.length = 0;
        liveFrom = fromIso;
      }
    }
    if (Date.parse(liveFrom) < Date.parse(toIso)) parts.push(await computeWindow(liveFrom, toIso));
    const sum = Object.fromEntries(CURTAIL_SUM_KEYS.map((k) => [k, 0]));
    for (const p of parts) for (const k of CURTAIL_SUM_KEYS) sum[k] += p[k];
    sum.curtailedKwh = Math.round(sum.curtailedKwh * 100) / 100;
    sum.expectedKwh = Math.round(sum.expectedKwh * 100) / 100;
    return { ok: true, from: fromIso, to: toIso, kWp, ...sum };
  }

  // Abgeschlossene Monate am Anfang des Fensters, lückenlos aneinander; alles andere rechnet frisch.
  function usableSections(sections, cache, fromIso, toIso) {
    if (!Array.isArray(sections) || !sections.length) return [];
    if (typeof cache?.get !== 'function' || typeof cache?.put !== 'function') return [];
    const out = [];
    let cursor = Date.parse(fromIso);
    for (const sec of sections) {
      const s0 = Date.parse(sec?.startUtc);
      const s1 = Date.parse(sec?.endUtc);
      if (!Number.isFinite(s0) || !Number.isFinite(s1) || s0 !== cursor || s1 <= s0 || s1 > Date.parse(toIso) || !sec.dataFp) break;
      out.push({ startUtc: isoTs(s0), endUtc: isoTs(s1), dataFp: String(sec.dataFp) });
      cursor = s1;
    }
    return out;
  }

  // GHI-Prüfwert je Monat (gemessen + Prognose, beide gehen in die Rechnung ein). Billig: wenige tausend
  // Zeilen je Jahr (.60: ~8 000 gemessen + ~8 000 Prognose). Ein nachgereichtes Archiv oder gekürzte Prognosen ändern ihn → der Monat rechnet neu.
  async function weatherFingerprints(secs) {
    const bounds = [secs[0].startUtc, ...secs.map((s) => s.endUtc)];
    const first = bounds[0];
    const last = bounds[bounds.length - 1];
    // Je Zeile mit Zeitpunkt (Codex 97b3da64 P2): vertauschte Stunden oder eine geänderte Auflösung
    // (Viertelstunde ↔ Stunde in buildGhiIndex) ändern die Abregelung, aber nicht Anzahl und Summen.
    // Leere Werte als „~“, sonst ließe concat_ws sie weg (Codex 2b8d0dd2 P2: NULL/20 = 20/NULL).
    const [obs, fc] = await Promise.all([
      store.query(
        `SELECT width_bucket(ts_utc, $1::timestamptz[]) AS section, COUNT(*)::bigint AS n,
                md5(string_agg(concat_ws(':', (EXTRACT(EPOCH FROM ts_utc) * 1000)::bigint, COALESCE(ghi_wm2::text, '~'), COALESCE(temperature_c::text, '~'), COALESCE(source, '~'), COALESCE(resolution_seconds::text, '~')),
                               ',' ORDER BY ts_utc, source)) AS h
           FROM weather_observed WHERE ts_utc >= $2 AND ts_utc < $3 GROUP BY 1`, [bounds, first, last]),
      store.query(
        `SELECT width_bucket(ts_utc, $1::timestamptz[]) AS section, COUNT(*)::bigint AS n,
                md5(string_agg(concat_ws(':', (EXTRACT(EPOCH FROM ts_utc) * 1000)::bigint, COALESCE(ghi_wm2::text, '~'), COALESCE(temperature_c::text, '~'), COALESCE(provider, '~')),
                               ',' ORDER BY ts_utc, provider)) AS h
           FROM weather_forecasts WHERE ghi_wm2 IS NOT NULL AND ts_utc >= $2 AND ts_utc < $3 GROUP BY 1`, [bounds, first, last]),
    ]);
    const bySection = (rows) => new Map((rows || []).map((r) => [Number(r.section), `${r.n}|${r.h}`]));
    const o = bySection(obs.rows);
    const f = bySection(fc.rows);
    return secs.map((_, i) => `${o.get(i + 1) ?? '0'}#${f.get(i + 1) ?? '0'}`);
  }

  // ── Einzelsperre (M34): Tageslauf, Route und Größenänderung teilen sich einen Lauf. Höchstens ein Lauf
  // ist vorgemerkt. Ein Fehler gibt die Sperre frei. Kein Schutz zwischen zwei Prozessen: Kalibriert wird
  // nur im Laufzeitprozess (server.js).
  let running = null;
  let queued = null;
  function startRun(win) {
    const p = (async () => recalibrateNow(win))();
    running = { win, promise: p };
    const done = () => {
      running = null;
      if (queued) {
        const next = queued;
        queued = null;
        startRun(next.win).promise.then(next.resolve, next.reject);
      }
    };
    p.then(done, done);
    return running;
  }
  const sameWindow = (a, b) => String(a.calFrom) === String(b.calFrom) && String(a.calTo) === String(b.calTo);

  /**
   * Kalibrierung anfordern. strict (Route mit eigenem Fenster): Ist schon ein anderes Fenster vorgemerkt,
   * kommt { ok:false, error:'recalibration_busy' }. Sonst schließt sich die Anfrage dem vorgemerkten Lauf an.
   */
  function runRecalibration(win, { strict = false } = {}) {
    if (!running) return startRun(win).promise;
    if (queued) {
      if (strict && !sameWindow(queued.win, win)) return Promise.resolve({ ok: false, error: 'recalibration_busy' });
      return queued.promise;
    }
    let resolve, reject;
    const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
    queued = { win, promise, resolve, reject };
    return promise;
  }

  function defaultWindow() {
    const lookbackDays = Number(getCfg()?.forecast?.ghiCalibrationLookbackDays) || 270;
    const t = now();
    return { calFrom: new Date(t - lookbackDays * 86400000).toISOString().slice(0, 10), calTo: new Date(t).toISOString().slice(0, 10) };
  }

  // ── Neu kalibrieren, wenn sich die Anlagengröße ändert (nur im gemeinsamen Betrieb, server.js).
  // 60 s nach der letzten Änderung, höchstens alle 10 min.
  let sizeTimer = null;
  let lastSizeTag;
  let lastSizeRunAt = -Infinity;
  function scheduleSizeRun(delayMs) {
    if (sizeTimer) clearTimer(sizeTimer);
    sizeTimer = setTimer(() => {
      sizeTimer = null;
      const wait = lastSizeRunAt + RECALIBRATE_SIZE_MIN_GAP_MS - now();
      if (wait > 0) { scheduleSizeRun(wait); return; }
      lastSizeRunAt = now();
      runRecalibration(defaultWindow())
        .then((r) => pushLog('curtail_recalibrate_size_change', { ok: Boolean(r?.ok), kWp: r?.kWp ?? null, error: r?.error ?? null }))
        .catch((e) => pushLog('curtail_recalibrate_error', { error: e?.message ?? String(e) }));
    }, delayMs);
    sizeTimer?.unref?.();
  }
  function noteConfigChanged() {
    const tag = calibrationKwpTag(resolveInputs().kWp);
    if (lastSizeTag === undefined) { lastSizeTag = tag; return false; }
    if (tag === lastSizeTag) return false;
    lastSizeTag = tag;
    if (!tag) return false;
    scheduleSizeRun(RECALIBRATE_AFTER_SIZE_CHANGE_MS);
    return true;
  }
  function stop() {
    if (sizeTimer) { clearTimer(sizeTimer); sizeTimer = null; }
  }

  const recalibrate = (win) => runRecalibration(win);
  return { recalibrate, runRecalibration, defaultWindow, noteConfigChanged, stop, computeForRange, readWindow, resolveInputs, isRunning: () => Boolean(running) };
}
