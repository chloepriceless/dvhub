// services/history-viz/aggregator.js
import { gunzipSync, gzipSync } from 'node:zlib';
import { resolveBatteryCapacityWhForTimestamp } from '../../battery-stages.js';
import { bucketBoundsW, summarizeEfficiencyRows } from '../inverter-efficiency/daily.js';
import { hourlyPriceExpansionCteSql } from '../../telemetry-runtime.js';
// Eigene Messwerte zuerst, VRM füllt auf (Christin 05.11.2026, Entscheidung B):
// Rang je Zeile für DISTINCT ON (vollständig lokal, VRM, sonstiges lokal, Rest).
import { PRIMARY_FLOW_SERIES, slotSourceRankSql } from '../../energy-source-rule.js';

const SLOT_SOURCE_RANK_SQL = slotSourceRankSql();
// VRM-Slot (Akku 2 entfällt) nur, wenn eine gewählte HAUPTreihe aus dem
// VRM-Import kommt — VRM-Referenzreihen (vrm_solar_yield_w …) haben kein
// lokales Gegenstück und zählen nicht (Codex 633d1caf, P2; wie die Speicher).
const PRIMARY_FLOW_SERIES_SET = new Set(PRIMARY_FLOW_SERIES);

//
// T-09.3-19 / 2026-06-14: the PV heatmap (getHeatmap) used to bucket + LABEL its
// cells in UTC, while the negative-price overlay (getNegPrice) and price heatmap
// (getPheat) already extract their day/hour AT TIME ZONE 'Europe/Berlin'. That
// 1–2 h offset visibly shifted the neg-price overlay against the PV cells.
// `berlinParts(ts)` gives the Berlin-local calendar parts so getHeatmap labels in
// the same zone. Deterministic (Intl with a fixed zone), DST-correct.
const BERLIN_PARTS_DTF = new Intl.DateTimeFormat('en-CA', {
  timeZone: 'Europe/Berlin', year: 'numeric', month: '2-digit', day: '2-digit',
  hour: '2-digit', minute: '2-digit', hourCycle: 'h23',
});
function berlinParts(ts) {
  const o = {};
  for (const p of BERLIN_PARTS_DTF.formatToParts(ts)) {
    if (p.type !== 'literal') o[p.type] = p.value;
  }
  return {
    year: parseInt(o.year, 10),
    month: parseInt(o.month, 10), // 1..12
    day: parseInt(o.day, 10),
    hour: parseInt(o.hour, 10),   // 0..23 (hourCycle h23)
    minute: parseInt(o.minute, 10),
    date: `${o.year}-${o.month}-${o.day}`,
  };
}
// UTC epoch-ms of Berlin-local 00:00 on (y, m1[1..12], d). DST-safe: the Berlin
// offset (1 or 2 h) equals the Berlin hour observed at the corresponding UTC
// midnight, and DST never switches at midnight. Date.UTC handles month overflow
// (m1=13 → next-year January), so "next month" is berlinMidnightUtcMs(y, m+1, 1).
function berlinMidnightUtcMs(y, m1, d) {
  const guess = Date.UTC(y, m1 - 1, d, 0, 0, 0);
  const offH = berlinParts(new Date(guess)).hour; // 1 (CET) or 2 (CEST)
  return guess - offH * 3600000;
}
// Berliner Kalendertag eines Zeitpunkts als UTC-Mitternacht (Datumsdarstellung
// wie resolveRange) bzw. dessen Beginn (Berliner Mitternacht) als ISO-Zeitpunkt.
// Fuer UTC-Mitternacht und Berliner Mitternacht eines Datums gleich: beide
// liegen in Berlin auf diesem Datum.
function berlinDayLabelMs(ms) {
  const b = berlinParts(new Date(ms));
  return Date.UTC(b.year, b.month - 1, b.day);
}
function berlinDayStartIso(value) {
  const b = berlinParts(new Date(value));
  return new Date(berlinMidnightUtcMs(b.year, b.month, b.day)).toISOString();
}
//
// Plan 09.3-01 Wave 1 — Phase 09.3 Aurora History-Viz Cards aggregator
// foundation. Implements D-08 (factory under dvhub/services/history-viz),
// D-09 (5min in-memory cache, cap 200 entries, FIFO eviction, 3-segment key
// `${card}:${view}:${date}`, NEVER cache 4xx/5xx) and D-10 (14 stub builders
// returning a typed envelope so the front-end can wire against the contract
// from commit #1).
//
// Wave 1 shipped 14 stub builders returning a 501 `not_implemented` envelope;
// Waves 2–5 replaced each builder body with the real PG aggregation. As of
// Plan 09.3-05 ALL 14 builders are LIVE — the stub factory has been removed.
// The cache, validation, envelope, and dispatch have been LIVE since Wave 1.
//
// Validation contract (V5 / T-09.3-01):
//   view ∈ {'day','week','month','year','all'}
//   date matches /^\d{4}-\d{2}-\d{2}$/
//   invalid → { status: 400, body: { ok:false, error:'invalid view'|'invalid date' } }
//   400s NEVER hit the cache (Pitfall §cache-poisoning + Test 7).
//
// Cache contract (D-09 / T-09.3-02):
//   key  = `${card}:${view}:${date}` (3 colon-separated segments REQUIRED so
//          that getCached('sankey:day:2026-05-15') and
//          getCached('sankey:week:2026-05-15') never collide — RESEARCH §Pitfall 6)
//   ttl  = 5 * 60 * 1000 ms
//   cap  = 200 entries
//   evict = FIFO via cache.keys().next().value
//   bustCache(prefix) — Waves 2–5 call this after a successful refresh of the
//                       underlying PG row (e.g., after a backfill batch).

/**
 * @param {object} ctx - DI context { state, getCfg, pushLog, db, telemetryStore }
 * @returns {object} aggregator API
 */
export function createHistoryVizAggregator(ctx) {
  // The destructure is intentionally permissive — Wave 1 stubs do not call
  // pool/telemetryStore at all, but the references are captured here so Waves
  // 2-5 can use them without touching this signature.
  const { getCfg, pushLog, db, telemetryStore } = ctx; // eslint-disable-line no-unused-vars

  const CACHE_TTL_MS = 5 * 60 * 1000;
  // A period that still contains "now" (today / current week-month-year / all)
  // keeps accumulating slots + prices every ~15 min. Caching it for the full
  // 5 min freezes the live view (VIZ-CACHE-TIME-OMITTED). Such keys get a short
  // TTL so the latest slots surface; immutable past periods keep the full TTL.
  const CACHE_LIVE_TTL_MS = 45 * 1000;
  const CACHE_CAP = 200;
  const VALID_VIEWS = new Set(['day', 'week', 'month', 'year', 'all']);
  const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;

  // Map preserves insertion order — that gives us FIFO eviction without a
  // separate timestamp ledger. Each value is `{ payload, expiresAt }`.
  const cache = new Map();

  function getCached(key) {
    const entry = cache.get(key);
    if (!entry) return null;
    if (entry.expiresAt <= Date.now()) {
      cache.delete(key);
      return null;
    }
    return entry.payload;
  }

  // True when the key's period still contains "now" (so it is still mutating).
  // Parses the trailing `:${view}:${date}` of the cache key; any mismatch falls
  // back to "not live" (full TTL) — never throws.
  function isLivePeriodKey(key) {
    const parts = String(key).split(':');
    const date = parts[parts.length - 1];
    const view = parts[parts.length - 2];
    if (!VALID_VIEWS.has(view) || !DATE_RE.test(date)) return false;
    try {
      const { start, end } = resolveRange(view, date);
      const now = Date.now();
      return Date.parse(start) <= now && now < Date.parse(end);
    } catch (_) { return false; }
  }

  function putCached(key, payload) {
    if (cache.size >= CACHE_CAP) {
      // FIFO eviction — Map preserves insertion order, so .keys().next().value
      // is the oldest entry (the one inserted first).
      const oldest = cache.keys().next().value;
      cache.delete(oldest);
    }
    const ttl = isLivePeriodKey(key) ? CACHE_LIVE_TTL_MS : CACHE_TTL_MS;
    cache.set(key, { payload, expiresAt: Date.now() + ttl });
  }

  function bustCache(prefix) {
    if (!prefix) {
      cache.clear();
      return;
    }
    for (const k of cache.keys()) {
      if (k.startsWith(prefix)) cache.delete(k);
    }
  }

  function envelope(card, view, date, payload, cached) {
    return {
      ok: true,
      card,
      view,
      date,
      generatedAt: new Date().toISOString(),
      cached,
      ...payload,
    };
  }

  // -------------------------------------------------------------------------
  // Plan 09.3-02 Wave 2 helpers — shared across all 5 builders.
  // -------------------------------------------------------------------------

  // resolveRange(view, anchorDate)
  //
  // anchorDate: YYYY-MM-DD. Returns ISO start/end in UTC, inclusive-start,
  // exclusive-end (matches telemetryStore.querySeries `ts_utc >= start AND
  // < end` semantics). 'month' / 'year' are CALENDAR-aligned and independent of
  // the anchor's day-of-month — they mirror history-runtime.js normalizeViewRange
  // so the viz charts and the /api/history/summary KPIs cover the same window.
  // (Operator 2026-06-01: picking the 25th must still show all of May, not a
  // rolling ~30-day window ending on the 25th.)
  function resolveRange(view, anchorDate) {
    const anchor = new Date(`${anchorDate}T00:00:00Z`);
    const DAY_MS = 86_400_000;
    let start;
    let end;
    if (view === 'day') {
      start = anchor;
      end = new Date(anchor.getTime() + DAY_MS);
    } else if (view === 'week') {
      // 7-day window ending at the anchor day (inclusive)
      start = new Date(anchor.getTime() - 6 * DAY_MS);
      end = new Date(anchor.getTime() + DAY_MS);
    } else if (view === 'month') {
      // Full calendar month containing the anchor (day-of-month ignored).
      const y = anchor.getUTCFullYear();
      const m = anchor.getUTCMonth(); // 0..11
      start = new Date(Date.UTC(y, m, 1));
      end = new Date(Date.UTC(y, m + 1, 1));
    } else if (view === 'year') {
      // Full calendar year containing the anchor (month/day ignored).
      const y = anchor.getUTCFullYear();
      start = new Date(Date.UTC(y, 0, 1));
      end = new Date(Date.UTC(y + 1, 0, 1));
    } else if (view === 'all') {
      // "Alle" — full history. Buckets are per calendar year (years are to
      // 'all' what months are to 'year'). Floor at a fixed early bound (no
      // appliance data predates 2015), end at the start of next year. The
      // SQL builders GROUP BY, and getStack derives the year set from the
      // fetched rows — so the empty floor years never surface as buckets.
      const y = anchor.getUTCFullYear();
      start = new Date(Date.UTC(2015, 0, 1));
      end = new Date(Date.UTC(y + 1, 0, 1));
    } else {
      start = anchor;
      end = new Date(anchor.getTime() + DAY_MS);
    }
    return { start: start.toISOString(), end: end.toISOString() };
  }

  function round3(n) {
    if (!Number.isFinite(n)) return 0;
    return Math.round(n * 1000) / 1000;
  }

  // ISO-8601 week number + ISO week-year for a Date (UTC). Week 1 is the week
  // containing the first Thursday; weeks start on Monday. The week-year can
  // differ from the calendar year for the first/last days of a year — we
  // return both so the spaghetti grouping key never collides across years.
  function isoWeek(date) {
    // Copy at UTC midnight so getUTCDay is stable.
    const d = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth(), date.getUTCDate()));
    // ISO day-of-week: Mon=1..Sun=7.
    const dayNum = d.getUTCDay() === 0 ? 7 : d.getUTCDay();
    // Shift to the Thursday of this week — its calendar year is the ISO year.
    d.setUTCDate(d.getUTCDate() + 4 - dayNum);
    const year = d.getUTCFullYear();
    const yearStart = Date.UTC(year, 0, 1);
    const week = Math.ceil(((d.getTime() - yearStart) / 86_400_000 + 1) / 7);
    return { year, week };
  }

  // Bucket rows of `key` by hour-of-day (UTC). Returns Array<{h:0..23, w:avgPower}>.
  // Average power, not energy — DayProfile renders W on the y-axis.
  function bucketSeriesByHour(rows, key) {
    const sums = new Array(24).fill(0);
    const counts = new Array(24).fill(0);
    for (const r of rows) {
      if (r.key !== key) continue;
      const w = Number(r.value);
      if (!Number.isFinite(w)) continue;
      const d = new Date(r.ts);
      const h = d.getUTCHours();
      sums[h] += w;
      counts[h] += 1;
    }
    const out = [];
    for (let h = 0; h < 24; h++) {
      out.push({ h, w: counts[h] > 0 ? Math.round(sums[h] / counts[h]) : 0 });
    }
    return out;
  }

  // Bucket rows of `key` into N kWh-per-bucket cells, where N is determined by
  // view (24 = hours, 7 = day-of-week, 30 = day-of-month, 12 = month-of-year).
  // Each row contributes (W × dt/3_600_000) kWh into the bucket selected by ts.
  function bucketSeriesKwh(rows, key, view, rangeStart) {
    const startMs = Date.parse(rangeStart);
    let buckets;
    let bucketOf;
    if (view === 'day') {
      buckets = new Array(24).fill(0);
      bucketOf = (ts) => new Date(ts).getUTCHours();
    } else if (view === 'week') {
      buckets = new Array(7).fill(0);
      bucketOf = (ts) => {
        const days = Math.floor((Date.parse(ts) - startMs) / 86_400_000);
        return Math.max(0, Math.min(6, days));
      };
    } else if (view === 'month') {
      // 30-day rolling window → 30 buckets (one per day from rangeStart)
      buckets = new Array(30).fill(0);
      bucketOf = (ts) => {
        const days = Math.floor((Date.parse(ts) - startMs) / 86_400_000);
        return Math.max(0, Math.min(29, days));
      };
    } else if (view === 'year') {
      buckets = new Array(12).fill(0);
      const startDate = new Date(rangeStart);
      const startY = startDate.getUTCFullYear();
      const startM = startDate.getUTCMonth();
      bucketOf = (ts) => {
        const d = new Date(ts);
        const idx = (d.getUTCFullYear() - startY) * 12 + (d.getUTCMonth() - startM);
        return Math.max(0, Math.min(11, idx));
      };
    } else {
      buckets = [];
      bucketOf = () => 0;
    }
    for (const r of rows) {
      if (r.key !== key) continue;
      const w = Number(r.value);
      const dt = Number(r.resolution || 0);
      if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
      const idx = bucketOf(r.ts);
      if (idx < 0 || idx >= buckets.length) continue;
      buckets[idx] += (w * dt) / 3_600_000;
    }
    return buckets.map(round3);
  }

  // -------------------------------------------------------------------------
  // RC-1 — SQL-side downsampling.
  //
  // The shared telemetryStore.querySeries pulls every raw 5-10 s sample for the
  // whole window and dedups in JS — a month/year query returns millions of rows
  // and saturates the PG pool. The history-viz builders now fetch via
  // telemetryStore.queryBucketedSeries, which pushes a TimescaleDB time_bucket
  // GROUP BY into SQL so a year returns ~hundreds-thousands of rows.
  //
  // bucketIntervalForView — picks the SQL bucket width so the resulting bucket
  // rows are sub-multiples of the JS buckets that bucketSeriesKwh /
  // bucketSeriesByHour / per-day aggregations already expect:
  //   day   → 15 minutes  (downstream buckets into 24 hours-of-day)
  //   week  → 1 hour      (downstream buckets into 7 day-of-week)
  //   month → 1 hour      (downstream buckets into 30 days)
  //   year  → 1 day       (downstream buckets into 12 months)
  function bucketIntervalForView(view) {
    if (view === 'day') return '15 minutes';
    if (view === 'year' || view === 'all') return '1 day';
    return '1 hour'; // week + month
  }

  // Fetch downsampled telemetry for the history-viz aggregator. Energy-type
  // series (power in W) keep `value` as the energy-equivalent average power so
  // `value × resolution / 3_600_000` stays the exact integrated bucket kWh.
  // Ratio/percentage series (e.g. battery_soc_pct) must use the plain
  // per-bucket mean — pass `meanSeries` so those rows carry value_avg in value.
  async function fetchBucketed({ seriesKeys, start, end, view, meanSeries = [], intervalOverride = null }) {
    // intervalOverride lets a builder request a finer SQL bucket than the
    // view default (e.g. the heatmap 15-min granularity option on week/month,
    // where the view default is '1 hour'). Must be an allow-listed literal —
    // queryBucketedSeries rejects anything else.
    const bucketInterval = intervalOverride || bucketIntervalForView(view);
    const rows = await telemetryStore.queryBucketedSeries({
      seriesKeys, start, end, bucketInterval,
    });
    if (!meanSeries.length) return rows;
    const meanSet = new Set(meanSeries);
    return rows.map((r) => (
      meanSet.has(r.key)
        ? { ...r, value: (r.value_avg == null ? r.value : r.value_avg) }
        : r
    ));
  }

  // -------------------------------------------------------------------------
  // Plan 09.4 — energy series from the 15-min aggregate table.
  //
  // The viz energy cards used to read raw power samples from
  // `timeseries_samples` (pv_total_w etc.) — but on prod those samples only
  // retain ~7 weeks (ingestion started 2026-03-26), so a 'year'/'all' view
  // showed almost no history. The full history lives in
  // `public.energy_slots_15m` — the VRM-imported 15-minute aggregates,
  // `value_num` already in kWh, back to 2025-05. Reading that table instead
  // makes the energy cards show data from the very beginning, and it is far
  // lighter than scanning the high-frequency sample table.
  //
  // energy_slots_15m is EAV keyed by (slot_start_utc, series_key,
  // source_kind). Recent slots carry BOTH a `vrm_import` and a `local_live`
  // row — summing both double-counts, so we DISTINCT ON (slot, series). Seit
  // 05.11.2026 gilt der eigene Wert, wenn er die Viertelstunde vollständig
  // abdeckt, sonst der VRM-Import, sonst der eigene (energy-source-rule.js). `unit='kWh'` excludes the legacy pre-Sept-2025 `unit='W'`
  // grid rows — grid metering started later, so early buckets simply have no
  // grid energy (the decomposition treats that as zero, as intended).
  //
  // Returns the SAME row shape as fetchBucketed — { key, ts, value,
  // resolution } — where `value` is the energy-equivalent average power so
  // the downstream `value × resolution / 3_600_000` integration still yields
  // the exact bucket kWh.
  const BUCKET_SECONDS = { '15 minutes': 900, '1 hour': 3600, '1 day': 86400 };

  // Gemeinsamer Abruf für Tag/Woche/Monat (2026-10-03): die Karten einer
  // Ansicht fragten energy_slots_15m für denselben Zeitraum je einzeln ab, nur
  // mit anderen Reihen — auf dem eHive (Cortex-A55) 3–15 s pro Karte, alle
  // gleichzeitig. Jetzt einmal alle Reihen (deduppt wie unten) für den
  // Zeitraum laden, 2 min vorhalten, je Karte in JS bündeln. 15 min / 1 h
  // sind in time_bucket auf UTC ausgerichtet — Bündeln per floor(ts / Raster)
  // ist identisch; 1 Tag geht in beiden Pfaden nach Berliner Kalendertag.
  // Jahr/Alle bleiben in SQL (Datenmenge).
  const SHARED_SLOTS_TTL_MS = 120_000;
  const SHARED_SLOTS_MAX = 3;
  const sharedSlots = new Map(); // `${start}|${end}` → { at, promise }

  function loadSharedEnergySlots(start, end) {
    const key = `${new Date(start).toISOString()}|${new Date(end).toISOString()}`;
    const now = Date.now();
    const hit = sharedSlots.get(key);
    if (hit && now - hit.at < SHARED_SLOTS_TTL_MS) return hit.promise;
    const promise = (async () => {
      const result = await db.query(`
        /* history-viz shared energy slots */
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          ${SLOT_SOURCE_RANK_SQL}
      `, [start, end]);
      const bySeries = new Map(); // series → { ts: number[], kwh: number[] }
      const all = (result && Array.isArray(result.rows)) ? result.rows : [];
      const tsOf = (r) => (r.slot_start_utc instanceof Date ? r.slot_start_utc.getTime() : Date.parse(r.slot_start_utc));
      // VRM kennt die zweite Anlage nicht (Codex-Gegenpruefung 21.10.2026, P2):
      // in Slots, deren Hauptreihen aus dem VRM-Import kommen, fallen die
      // lokalen Akku-2-Reihen weg — VRM hat dort schon alles der Hauptanlage
      // zugeschlagen.
      const vrmSlots = new Set(all
        .filter((r) => r.source_kind === 'vrm_import' && PRIMARY_FLOW_SERIES_SET.has(r.series_key))
        .map(tsOf));
      for (const r of all) {
        if (SECOND_BATTERY_SERIES_SET.has(r.series_key) && vrmSlots.has(tsOf(r))) continue;
        let e = bySeries.get(r.series_key);
        if (!e) { e = { ts: [], kwh: [] }; bySeries.set(r.series_key, e); }
        e.ts.push(tsOf(r));
        e.kwh.push(Number(r.value_num) || 0);
      }
      return bySeries;
    })();
    sharedSlots.delete(key);
    sharedSlots.set(key, { at: now, promise });
    while (sharedSlots.size > SHARED_SLOTS_MAX) sharedSlots.delete(sharedSlots.keys().next().value);
    promise.catch(() => { if (sharedSlots.get(key)?.promise === promise) sharedSlots.delete(key); });
    return promise;
  }

  // ── Stundenablage für Jahr/Alle (Christin 05.12.2026) ────────────────────
  // Vorher las jede Jahreskarte (Sankey, Stapel, Heatmap, Autarkie, Zyklen, …)
  // das ganze Jahr Viertelstunden selbst — auf .60 je 3–11 s, zusammen ~1 min
  // SD-Last bei jedem Öffnen. Jetzt: je Berliner Monat EINMAL Stundensummen
  // aller kWh-Reihen (dieselbe Quellen- und Akku-2-Regel wie Woche/Monat);
  // abgeschlossene Monate liegen in history_summary_cache (Prüfwert wie die
  // Zusammenfassung: Zeilen + letzte Änderung je Monat, auch Preise), frisch
  // gelesen wird nur der laufende Monat. Alle Karten bucketen daraus (1 h / Tag).
  const HOURLY_CACHE_VERSION = 1;
  const HOURLY_LIVE_TTL_MS = 45_000;
  // Speicher (512-MB-Boxen): je Monat ~30 Reihen × 744 Stunden. Im Speicher
  // bleiben ein Jahr plus laufender Monat; ältere kommen gepackt aus der Ablage.
  const HOURLY_MEMO_MAX = 14;
  const hourlyMemo = new Map(); // `${startMs}|${endMs}` → { fp, at, promise }
  // Die Karten laufen parallel: EIN zusammengesetzter Zeitraum für alle.
  const hourlyRangeMemo = new Map(); // `${start}|${end}` → { at, promise }

  function hourlyChunks(startIso, endIso) {
    const out = [];
    const endMs = Date.parse(endIso);
    let cur = Date.parse(startIso);
    const b = berlinParts(new Date(cur));
    let y = b.year;
    let m = b.month;
    while (cur < endMs) {
      const monthStart = berlinMidnightUtcMs(y, m, 1);
      const next = berlinMidnightUtcMs(y, m + 1, 1);
      const chunkEnd = Math.min(next, endMs);
      out.push({ startMs: cur, endMs: chunkEnd, fullMonth: cur === monthStart && chunkEnd === next });
      cur = chunkEnd;
      m += 1;
      if (m > 12) { m = 1; y += 1; }
    }
    return out;
  }

  async function queryHourlyChunk(startMs, endMs) {
    const result = await db.query(`
      /* history-viz hourly energy */
      WITH dedup AS (
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          ${SLOT_SOURCE_RANK_SQL}
      ),
      vrm_slots AS (
        SELECT DISTINCT slot_start_utc FROM dedup
        WHERE source_kind = 'vrm_import' AND series_key = ANY($4)
      )
      SELECT series_key AS key,
             (EXTRACT(EPOCH FROM date_trunc('hour', slot_start_utc AT TIME ZONE 'UTC')) * 1000)::bigint AS hour_ms,
             SUM(value_num) AS kwh
      FROM dedup d
      WHERE NOT (d.series_key = ANY($3)
        AND EXISTS (SELECT 1 FROM vrm_slots v WHERE v.slot_start_utc = d.slot_start_utc))
      GROUP BY 1, 2
      ORDER BY 2
    `, [new Date(startMs).toISOString(), new Date(endMs).toISOString(), SECOND_BATTERY_SERIES, PRIMARY_FLOW_SERIES]);
    // Kompakt: je Reihe Stunden-Index (ab Abschnittsbeginn) und kWh — nur
    // Stunden mit Daten, damit „keine Daten“ ≠ „0 kWh“ bleibt wie im SQL-Pfad.
    const series = {};
    for (const r of (result && Array.isArray(result.rows)) ? result.rows : []) {
      const e = series[r.key] || (series[r.key] = [[], []]);
      e[0].push(Math.round((Number(r.hour_ms) - startMs) / 3_600_000));
      e[1].push(Number(r.kwh) || 0);
    }
    return series;
  }

  // Ladestand (Mittel je Stunde) für die Ladestand-Kurven im Jahr — aus den
  // Messwert-Stufen wie Woche/Monat (queryBucketedSeries), je Monat abgelegt.
  async function querySocHourlyChunk(startMs, endMs) {
    const rows = await telemetryStore.queryBucketedSeries({
      seriesKeys: ['battery_soc_pct'],
      start: new Date(startMs).toISOString(),
      end: new Date(endMs).toISOString(),
      bucketInterval: '1 hour',
    });
    const idx = [];
    const val = [];
    for (const r of rows || []) {
      if (r.key !== 'battery_soc_pct') continue;
      const v = Number(r.value_avg == null ? r.value : r.value_avg);
      if (!Number.isFinite(v)) continue;
      idx.push(Math.round((Date.parse(r.ts) - startMs) / 3_600_000));
      val.push(v);
    }
    return idx.length ? { battery_soc_pct: [idx, val] } : {};
  }
  // Prüfwert je Monat für den Ladestand aus SEINEN Quellen (Codex 7ece5526 P2): 15-min-Stufe (wird bei
  // nachgereichten Rohwerten neu verdichtet → Anzahl/Proben/Summe ändern sich) und 15-min-Rohwerte (Import).
  // .60: Tier-Teil 0,6 s, Import-Teil über scope='history' 0,9 s (über resolution allein 4,4 s: alle 5-s-Werte
  // des Jahres). 10 min gemerkt — die Zusammenfassung merkt ihre Prüfwerte sogar 6 h.
  const SOC_FP_MEMO_MS = 10 * 60_000;
  const socFpMemo = new Map();
  async function socSectionFingerprints({ boundaries }) {
    const memoKey = boundaries.join(',');
    const memo = socFpMemo.get(memoKey);
    if (memo && Date.now() - memo.at < SOC_FP_MEMO_MS) return memo.value;
    const value = await querySocSectionFingerprints(boundaries);
    if (socFpMemo.size >= 8) socFpMemo.clear();
    socFpMemo.set(memoKey, { at: Date.now(), value });
    return value;
  }
  async function querySocSectionFingerprints(boundaries) {
    const sections = boundaries.length - 1;
    const out = Array.from({ length: sections }, () => ({ slotRows: 0, fp: '0|0|0|0|0' }));
    const first = boundaries[0];
    const last = boundaries[sections];
    const [tier, roll] = await Promise.all([
      db.query(`
        SELECT width_bucket(bucket_ts, $1::timestamptz[]) AS section, COUNT(*)::bigint AS n,
               SUM(n_num)::bigint AS samples, SUM(value_sum::numeric)::text AS total,
               -- zeitgewichtet: getauschte Stunden ändern den Wert (Codex abc514b7 P2); numeric = exakt,
               -- unabhängig von der Summierreihenfolge (Codex bcddca6a P3)
               SUM((value_sum * EXTRACT(EPOCH FROM bucket_ts))::numeric)::text AS weighted
        FROM timeseries_samples_15m
        WHERE series_key = 'battery_soc_pct' AND bucket_ts >= $2 AND bucket_ts < $3
        GROUP BY 1
      `, [boundaries, first, last]),
      db.query(`
        SELECT width_bucket(ts_utc, $1::timestamptz[]) AS section, COUNT(*)::bigint AS n,
               SUM(value_num::numeric)::text AS total,
               SUM((value_num * EXTRACT(EPOCH FROM ts_utc))::numeric)::text AS weighted
        FROM timeseries_samples
        WHERE series_key = 'battery_soc_pct' AND scope = 'history' AND ts_utc >= $2 AND ts_utc < $3
          AND COALESCE(resolution_seconds, 0) >= 900
        GROUP BY 1
      `, [boundaries, first, last]),
    ]);
    const parts = out.map(() => ({ t: '0|0|0', r: '0|0', n: 0 }));
    for (const row of tier?.rows || []) {
      const i = Number(row.section) - 1;
      if (i < 0 || i >= sections) continue;
      parts[i].t = `${row.n}|${row.samples}|${row.total}|${row.weighted}`;
      parts[i].n += Number(row.n);
    }
    for (const row of roll?.rows || []) {
      const i = Number(row.section) - 1;
      if (i < 0 || i >= sections) continue;
      parts[i].r = `${row.n}|${row.total}|${row.weighted}`;
      parts[i].n += Number(row.n);
    }
    return out.map((_, i) => ({ slotRows: parts[i].n, fp: `${parts[i].t}|${parts[i].r}` }));
  }
  const HOURLY_KINDS = {
    energy: {
      prefix: 'viz-hourly',
      skipEmpty: true, // Prüfwert zählt genau die gelesenen Zeilen
      query: (a, b) => queryHourlyChunk(a, b),
      fingerprints: typeof telemetryStore?.historySectionFingerprints === 'function'
        ? ({ boundaries }) => telemetryStore.historySectionFingerprints({ boundaries, sourceKinds: ['vrm_import', 'local_live'] })
        : null,
    },
    soc: {
      prefix: 'viz-soc-hourly',
      // Ohne 15-min-Stufe (frisch, Verdichtung aus) gibt es evtl. nur Rohwerte: „leer“ heißt hier nur
      // „nicht ablegen“, nie „überspringen“.
      skipEmpty: false,
      query: (a, b) => querySocHourlyChunk(a, b),
      fingerprints: db && typeof db.query === 'function' ? socSectionFingerprints : null,
    },
  };

  async function loadHourlyChunk(chunk, fp, cacheEntries, kind = HOURLY_KINDS.energy) {
    const memoKey = `${kind.prefix}|${chunk.startMs}|${chunk.endMs}`;
    const now = Date.now();
    const hit = hourlyMemo.get(memoKey);
    if (hit && (fp ? hit.fp === fp : now - hit.at < HOURLY_LIVE_TTL_MS)) return hit.promise;
    const cacheKey = `${kind.prefix}|v${HOURLY_CACHE_VERSION}|${new Date(chunk.startMs).toISOString()}`;
    const promise = (async () => {
      const stored = fp && cacheEntries ? cacheEntries.get(cacheKey) : null;
      if (stored && stored.fingerprint === fp) {
        try { return JSON.parse(gunzipSync(stored.payload).toString('utf8')); } catch { /* neu rechnen */ }
      }
      const series = await kind.query(chunk.startMs, chunk.endMs);
      if (fp && typeof telemetryStore?.putHistoryCacheEntry === 'function') {
        try {
          await telemetryStore.putHistoryCacheEntry(cacheKey, fp, gzipSync(Buffer.from(JSON.stringify(series), 'utf8')));
        } catch { /* Ablage ist nur eine Beschleunigung */ }
      }
      return series;
    })();
    hourlyMemo.delete(memoKey);
    hourlyMemo.set(memoKey, { fp, at: now, promise });
    while (hourlyMemo.size > HOURLY_MEMO_MAX) hourlyMemo.delete(hourlyMemo.keys().next().value);
    promise.catch(() => { if (hourlyMemo.get(memoKey)?.promise === promise) hourlyMemo.delete(memoKey); });
    return promise;
  }

  // Geteilt wird nur bis ~1 Jahr (Codex 8ea9424a P2): „Alle“ über viele Jahre bliebe sonst als Ganzes im
  // Speicher (11 Jahre ~58 MB). Abgelaufene Einträge werden aktiv freigegeben.
  const HOURLY_RANGE_SHARE_MAX_CHUNKS = 14;
  function loadHourlyEnergy(startIso, endIso, kind = HOURLY_KINDS.energy) {
    const key = `${kind.prefix}|${startIso}|${endIso}`;
    const now = Date.now();
    const drop = (k) => {
      const entry = hourlyRangeMemo.get(k);
      if (!entry) return;
      if (entry.timer) clearTimeout(entry.timer); // sonst hielte der Zeitgeber die Daten fest (Codex abc514b7 P2)
      hourlyRangeMemo.delete(k);
    };
    for (const [k, v] of hourlyRangeMemo) if (!v.pending && now - v.at >= HOURLY_LIVE_TTL_MS) drop(k);
    const hit = hourlyRangeMemo.get(key);
    if (hit) return hit.promise;
    const promise = assembleHourlyEnergy(startIso, endIso, kind);
    const entry = { at: now, promise, timer: null, pending: false };
    if (hourlyChunks(startIso, endIso).length > HOURLY_RANGE_SHARE_MAX_CHUNKS) {
      // Lange Zeiträume: nur WÄHREND des Ladens teilen (parallele Karten), danach sofort freigeben
      // (Codex abc514b7 P1 — sonst doppelte Prüfwert-/Monatsabfragen auf dem kleinen Pool).
      entry.pending = true;
      hourlyRangeMemo.set(key, entry);
      promise.then(() => { if (hourlyRangeMemo.get(key) === entry) drop(key); }, () => { if (hourlyRangeMemo.get(key) === entry) drop(key); });
      return promise;
    }
    hourlyRangeMemo.set(key, entry);
    // Laufende lange Ladungen zählen nicht und werden nie verdrängt (Codex bcddca6a P3).
    const finished = () => [...hourlyRangeMemo].filter(([, v]) => !v.pending);
    while (finished().length > 3) drop(finished()[0][0]);
    entry.timer = setTimeout(() => { if (hourlyRangeMemo.get(key) === entry) drop(key); }, HOURLY_LIVE_TTL_MS);
    entry.timer.unref?.();
    promise.catch(() => { if (hourlyRangeMemo.get(key) === entry) drop(key); });
    return promise;
  }

  async function assembleHourlyEnergy(startIso, endIso, kind) {
    const nowParts = berlinParts(new Date());
    const currentMonthStart = berlinMidnightUtcMs(nowParts.year, nowParts.month, 1);
    // Monate nach dem laufenden haben keine Daten — nicht abfragen (Codex 8ea9424a P2).
    const nextMonthStart = berlinMidnightUtcMs(nowParts.year, nowParts.month + 1, 1);
    const chunks = hourlyChunks(startIso, endIso).filter((c) => c.startMs < nextMonthStart);
    let done = 0;
    while (done < chunks.length && chunks[done].fullMonth && chunks[done].endMs <= currentMonthStart) done += 1;
    let fps = null;
    let cacheEntries = null;
    if (done > 0 && kind.fingerprints) {
      try {
        const boundaries = [...chunks.slice(0, done).map((c) => new Date(c.startMs).toISOString()), new Date(chunks[done - 1].endMs).toISOString()];
        fps = await kind.fingerprints({ boundaries });
        if (typeof telemetryStore.getHistoryCacheEntries === 'function') {
          cacheEntries = await telemetryStore.getHistoryCacheEntries(`${kind.prefix}|v${HOURLY_CACHE_VERSION}|`);
        }
      } catch {
        fps = null;
        cacheEntries = null;
      }
    }
    // Monat für Monat NACHEINANDER (Codex 8ea9424a P1): parallel belegten die Monatsabfragen alle
    // Verbindungen des Pools (3–5), weitere Abfragen liefen nach 5 s in den Zeitablauf.
    const parts = [];
    for (let i = 0; i < chunks.length; i += 1) {
      const fpEntry = fps && i < done ? fps[i] : null;
      if (fpEntry && fpEntry.slotRows === 0 && kind.skipEmpty) { parts.push(null); continue; } // leerer Monat (z. B. „Alle“ ab 2015)
      const fp = fpEntry && fpEntry.slotRows > 0 ? `v${HOURLY_CACHE_VERSION}|${fpEntry.fp}` : null;
      parts.push(await loadHourlyChunk(chunks[i], fp, cacheEntries, kind));
    }
    const bySeries = new Map();
    chunks.forEach((chunk, i) => {
      const series = parts[i];
      if (!series) return;
      for (const [key, [idx, kwh]] of Object.entries(series)) {
        let e = bySeries.get(key);
        if (!e) { e = { ts: [], kwh: [] }; bySeries.set(key, e); }
        for (let j = 0; j < idx.length; j += 1) {
          e.ts.push(chunk.startMs + idx[j] * 3_600_000);
          e.kwh.push(kwh[j]);
        }
      }
    });
    return bySeries;
  }

  async function fetchBucketedEnergySlots({ seriesKeys, start: rangeStart, end: rangeEnd, view, intervalOverride = null }) {
    const bucket = intervalOverride || bucketIntervalForView(view);
    const bucketSeconds = BUCKET_SECONDS[bucket] || 900;
    // Tages-Buckets (Jahr/Alle) nach BERLINER Kalendertag (Review 25.10.2026):
    // time_bucket('1 day') schnitt in UTC, die ersten 1–2 Stunden eines Tages
    // landeten so am Monatsersten im Vormonat. Der Zeitraum beginnt und endet
    // dann an Berliner Mitternacht; bucket_ts ist der Berliner Kalendertag als
    // UTC-Mitternacht (dieselbe Datumsdarstellung wie resolveRange), damit die
    // Monats-/Jahres-/Wochentagszuordnung der Karten unveraendert stimmt.
    // 15 min und 1 h liegen in UTC und Berlin auf denselben Grenzen. Jahr/Alle
    // laufen auch mit Stunden-Buckets (Sankey, Autarkie) ueber das Berliner
    // Jahr, damit alle Karten einer Ansicht denselben Zeitraum zeigen.
    const berlinDays = bucket === '1 day';
    const berlinWindow = berlinDays || view === 'year' || view === 'all';
    const start = berlinWindow ? berlinDayStartIso(rangeStart) : rangeStart;
    const end = berlinWindow ? berlinDayStartIso(rangeEnd) : rangeEnd;
    const longView = view === 'year' || view === 'all';
    // Jahr/Alle aus der Stundenablage — außer bei feiner als 1 h (Heatmap 15 min).
    if (db && typeof db.query === 'function' && (!longView || bucketSeconds >= 3600)) {
      const bySeries = longView ? await loadHourlyEnergy(start, end) : await loadSharedEnergySlots(start, end);
      const bucketMs = bucketSeconds * 1000;
      const dayLabelByHour = new Map(); // UTC-Stunde → Berliner Tag (Intl ist teuer)
      const floorBucket = berlinDays
        ? (ms) => {
          const hour = Math.floor(ms / 3_600_000);
          let label = dayLabelByHour.get(hour);
          if (label == null) { label = berlinDayLabelMs(ms); dayLabelByHour.set(hour, label); }
          return label;
        }
        : (ms) => Math.floor(ms / bucketMs) * bucketMs;
      const sums = new Map(); // `${bucketMs}|${key}` → { key, t, kwh }
      for (const key of seriesKeys) {
        const e = bySeries.get(key);
        if (!e) continue;
        for (let i = 0; i < e.ts.length; i += 1) {
          const t = floorBucket(e.ts[i]);
          const k = `${t}|${key}`;
          const acc = sums.get(k);
          if (acc) acc.kwh += e.kwh[i];
          else sums.set(k, { key, t, kwh: e.kwh[i] });
        }
      }
      return [...sums.values()]
        .sort((a, b) => a.t - b.t)
        .map(({ key, t, kwh }) => ({
          key,
          ts: new Date(t).toISOString(),
          value: (kwh * 3_600_000) / bucketSeconds,
          resolution: bucketSeconds,
        }));
    }
    // `bucket` is one of three fixed literals (bucketIntervalForView /
    // intervalOverride) — never user input — so it is safe to inline.
    const bucketExpr = berlinDays
      ? "(date_trunc('day', slot_start_utc AT TIME ZONE 'Europe/Berlin') AT TIME ZONE 'UTC')"
      : `time_bucket('${bucket}', slot_start_utc)`;
    const sql = `
      WITH dedup AS (
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num, source_kind
        FROM energy_slots_15m
        WHERE series_key = ANY($1)
          AND unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $2::timestamptz
          AND slot_start_utc <  $3::timestamptz
        ORDER BY slot_start_utc, series_key,
          ${SLOT_SOURCE_RANK_SQL}
      ),
      -- Akku 2 (21.10.2026): Slots mit VRM-Hauptreihen ($5) ohne lokale Akku-2-Reihen ($4).
      vrm_slots AS (
        SELECT DISTINCT slot_start_utc FROM dedup
        WHERE source_kind = 'vrm_import' AND series_key = ANY($5)
      )
      SELECT series_key AS key,
             ${bucketExpr} AS bucket_ts,
             SUM(value_num) AS kwh
      FROM dedup d
      WHERE NOT (d.series_key = ANY($4)
        AND EXISTS (SELECT 1 FROM vrm_slots v WHERE v.slot_start_utc = d.slot_start_utc))
      GROUP BY series_key, bucket_ts
      ORDER BY bucket_ts
    `;
    let rows = [];
    if (db && typeof db.query === 'function') {
      const result = await db.query(sql, [seriesKeys, start, end, SECOND_BATTERY_SERIES, PRIMARY_FLOW_SERIES]);
      rows = (result && Array.isArray(result.rows)) ? result.rows : [];
    }
    return rows.map((r) => {
      const kwh = Number(r.kwh) || 0;
      const ts = (r.bucket_ts instanceof Date)
        ? r.bucket_ts.toISOString()
        : String(r.bucket_ts);
      return {
        key: r.key,
        ts,
        value: (kwh * 3_600_000) / bucketSeconds,
        resolution: bucketSeconds,
      };
    });
  }

  // -------------------------------------------------------------------------
  // Plan 09.4-A — EPEX spot price source.
  //
  // The Phase-08.1 `shared.market_price_slots` table is 0 rows on prod —
  // nothing ever populated it (no `INSERT INTO shared.market_price` anywhere
  // in the codebase). The live EPEX prices land in `public.timeseries_samples`
  // via epex-fetch.js → buildPriceTelemetrySamples → telemetryStore.writeSamples
  // as `series_key='price_ct_kwh'` (forecast scope) + the price_backfill job
  // (history scope) — ~25k rows / 359 days. `price_ct_kwh` is a ratio series
  // (ct/kWh), NOT energy, so consumers take the per-slot value / AVG directly —
  // never a W×Δt integral.
  //
  // priceRowsSql() — parameterized SELECT mirroring the old market_price_slots
  // query 1:1: `slot_start`→`ts_utc`, `price_ct_kwh` is the row column name
  // `value_num` aliased back to `price_ct_kwh` so callers' row handling is
  // unchanged. No `price_kind` filter — `series_key='price_ct_kwh'` is the
  // selector. Both scopes (forecast + history) are included so the full
  // 359-day window is covered.
  const PRICE_SERIES_KEY = 'price_ct_kwh';
  function priceRowsSql() {
    return `
      SELECT value_num AS price_ct_kwh
      FROM timeseries_samples
      WHERE series_key = '${PRICE_SERIES_KEY}'
        AND value_num IS NOT NULL
        AND ts_utc >= $1::timestamptz
        AND ts_utc <  $2::timestamptz
      ORDER BY value_num DESC
    `;
  }

  // -------------------------------------------------------------------------
  // Resolve the optimizer's "charge battery from grid" permission. This is the
  // EEG/§14a-relevant `optimizer.allowGridCharge` flag (a flat-rate / Pauschal-
  // tariff feature). Default OFF — matches schedule-eval.js:
  // `cfg.optimizer?.allowGridCharge ?? false`.
  //
  // It governs energy-flow ATTRIBUTION in the Sankey / Autarky-donut: when the
  // setting is OFF, the battery is charged from PV only and ALL grid import
  // serves self-consumption — there is no Netzbezug→Akku-Laden flow.
  function isGridChargeAllowed() {
    let opt;
    try { opt = (getCfg && getCfg().optimizer) || {}; } catch (_) { opt = {}; }
    return opt.allowGridCharge === true;
  }

  // -------------------------------------------------------------------------
  // Plan 09.3 / 09.4 — energy-flow decomposition.
  //
  // The Sankey / Autarky-day builders must conserve energy. We ALWAYS use a
  // PER-BUCKET decomposition — it preserves the time dimension, so night-time
  // base load is correctly attributed to the battery (PV is 0 at night). A
  // period-total decomposition wrongly assumes all PV can serve all load
  // regardless of time, over-attributing PV-direct consumption and erasing the
  // battery→load flow.
  //
  // Per bucket, with PV-priority: PV → load, then battery, then export;
  // battery → load, then export; grid → load. `residualCharge` is the
  // per-bucket `batteryCharge − pvToBattery` left over after PV is exhausted.
  //
  //  A) gridChargeAllowed === false (DEFAULT):
  //     `gridToBattery = 0`. `residualCharge` is a 15-min-bucketing artifact
  //     (PV dipped within the bucket while the battery kept charging) — it is
  //     NOT grid energy, so it is dropped (emitted as no flow). Conservation
  //     still holds exactly for the PV and load nodes; only the battery node's
  //     in-total is under-counted by Σ residualCharge (acceptable — the
  //     battery node never balances within a day anyway, due to SOC change).
  //
  //  B) gridChargeAllowed === true (flat-rate / Pauschal tariff):
  //     Grid→battery charging is legitimate, so `gridToBattery = residualCharge`
  //     and is emitted as a Netzbezug→Akku-Laden flow.
  //
  // Both modes return the same 7-flow shape + totals; the flag only toggles
  // whether the per-bucket residual charge becomes a grid→battery flow.
  //
  // `rows` is the fetchBucketed output for the 6 energy series; this groups
  // them by bucket ts, integrates W×Δt → kWh per bucket, then decomposes.
  //
  // Zweite GX-Anlage am selben Anschluss (21.10.2026, Chrissi: „kannst die Akkus
  // dort getrennt aufzeigen“): ihr Akku kommt als eigene Reihen
  // second_battery_charge_w / second_battery_discharge_w. Zerlegt wird mit der
  // SUMME beider Akkus (PV und Netz verteilen sich auf beide), danach je Bucket
  // nach Lade- bzw. Entladeanteil auf Akku 1 und Akku 2 aufgeteilt. Ohne die
  // Reihen ist Akku 2 = 0, mainShare gibt den Wert unveraendert zurueck und
  // alle bisherigen Fluesse sind bitgenau wie vorher.
  function decomposeEnergyFlows(rows, gridChargeAllowed = false) {
    // bucket ts → { pv, load, gridImport, gridExport, batteryCharge, batteryDischarge,
    //               secondBatteryCharge, secondBatteryDischarge } in kWh
    const buckets = new Map();
    const KEY_FIELD = {
      pv_total_w: 'pv',
      load_power_w: 'load',
      grid_import_w: 'gridImport',
      grid_export_w: 'gridExport',
      battery_charge_w: 'batteryCharge',
      battery_discharge_w: 'batteryDischarge',
      second_battery_charge_w: 'secondBatteryCharge',
      second_battery_discharge_w: 'secondBatteryDischarge',
      // Von polling.js aufgezeichnete Akku→Akku-Verschiebung (Codex Runde 4).
      battery_to_second_battery_w: 'transfer12',
      second_battery_to_battery_w: 'transfer21',
    };
    for (const r of rows) {
      const field = KEY_FIELD[r.key];
      if (!field) continue;
      const w = Number(r.value);
      const dt = Number(r.resolution || 0);
      if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
      let b = buckets.get(r.ts);
      if (!b) {
        b = { pv: 0, load: 0, gridImport: 0, gridExport: 0, batteryCharge: 0, batteryDischarge: 0, secondBatteryCharge: 0, secondBatteryDischarge: 0, transfer12: 0, transfer21: 0 };
        buckets.set(r.ts, b);
      }
      b[field] += (w * dt) / 3_600_000;
    }
    // Guard tiny negatives from floating-point rounding.
    const clamp0 = (n) => (n > 0 ? n : 0);

    // --- Per-bucket PV-priority decomposition (both modes) ------------------
    // Per bucket: PV → load → battery → export; battery → load → export;
    // grid → load. `residualCharge` (batteryCharge − pvToBattery) is the
    // charge PV did not cover within this bucket. When grid charging is
    // disallowed it is a bucketing artifact and is dropped; when allowed it
    // is the legitimate Netzbezug→Akku-Laden flow.
    let pvToLoad = 0;
    let pvToBattery = 0;
    let pvToExport = 0;
    let gridToBattery = 0;
    let batteryToLoad = 0;
    let batteryToExport = 0;
    let gridToLoad = 0;
    let pvToSecondBattery = 0;
    let gridToSecondBattery = 0;
    let secondBatteryToLoad = 0;
    let secondBatteryToExport = 0;
    let batteryToSecondBattery = 0;
    let secondBatteryToBattery = 0;
    let totalPv = 0;
    let totalLoad = 0;
    const mainShare = (total, mine, all) => (mine >= all ? total : (all > 0 ? total * (mine / all) : 0));
    for (const b of buckets.values()) {
      const { pv, load } = b;
      // Gegenlaeufige Akkus (Codex-Gegenpruefung 21.10.2026, P2): was der eine
      // an den anderen abgibt, ist weder Netzladung noch Hausversorgung/
      // Einspeisung — vorher abziehen. Nur die von polling.js AUFGEZEICHNETE
      // Verschiebung zaehlt (Runde 4): Laden und Entladen im selben Bucket
      // koennen zeitlich nacheinander liegen.
      const t12 = Math.min(b.transfer12, b.batteryDischarge, b.secondBatteryCharge);
      const t21 = Math.min(b.transfer21, b.secondBatteryDischarge, b.batteryCharge);
      const c1 = b.batteryCharge - t21;
      const d1 = b.batteryDischarge - t12;
      batteryToSecondBattery += t12;
      secondBatteryToBattery += t21;
      // Beide Akkus gemeinsam; ohne Akku 2 ist das exakt der Hauptakku.
      const batteryCharge = c1 + (b.secondBatteryCharge - t12);
      const batteryDischarge = d1 + (b.secondBatteryDischarge - t21);
      totalPv += pv;
      totalLoad += load;
      const pvL = Math.min(pv, load);
      const loadRem1 = load - pvL;
      const pvRem1 = pv - pvL;
      const pvB = Math.min(pvRem1, batteryCharge);
      const pvE = pvRem1 - pvB;
      const residualCharge = batteryCharge - pvB;
      const battL = Math.min(batteryDischarge, loadRem1);
      const loadRem2 = loadRem1 - battL;
      const battE = batteryDischarge - battL;
      const gridL = loadRem2;
      const pvB1 = mainShare(pvB, c1, batteryCharge);
      const residual1 = mainShare(residualCharge, c1, batteryCharge);
      const battL1 = mainShare(battL, d1, batteryDischarge);
      const battE1 = mainShare(battE, d1, batteryDischarge);
      pvToLoad += pvL;
      pvToBattery += pvB1;
      pvToExport += pvE;
      // gridChargeAllowed toggles whether the per-bucket residual charge
      // becomes a Netzbezug→Akku-Laden flow (true) or is dropped (false).
      if (gridChargeAllowed) gridToBattery += residual1;
      batteryToLoad += battL1;
      batteryToExport += battE1;
      gridToLoad += gridL;
      pvToSecondBattery += pvB - pvB1;
      if (gridChargeAllowed) gridToSecondBattery += residualCharge - residual1;
      secondBatteryToLoad += battL - battL1;
      secondBatteryToExport += battE - battE1;
    }
    return {
      pvToLoad: clamp0(pvToLoad),
      pvToBattery: clamp0(pvToBattery),
      pvToExport: clamp0(pvToExport),
      gridToBattery: clamp0(gridToBattery),
      batteryToLoad: clamp0(batteryToLoad),
      batteryToExport: clamp0(batteryToExport),
      gridToLoad: clamp0(gridToLoad),
      pvToSecondBattery: clamp0(pvToSecondBattery),
      gridToSecondBattery: clamp0(gridToSecondBattery),
      secondBatteryToLoad: clamp0(secondBatteryToLoad),
      secondBatteryToExport: clamp0(secondBatteryToExport),
      batteryToSecondBattery: clamp0(batteryToSecondBattery),
      secondBatteryToBattery: clamp0(secondBatteryToBattery),
      totalPv: clamp0(totalPv),
      totalLoad: clamp0(totalLoad),
    };
  }

  // Energie-Reihen fuer Sankey und Autarkie (dieselbe Zerlegung → beide
  // stimmen ueberein). Die Akku-2-Reihen fehlen ohne zweite Anlage einfach.
  const SECOND_BATTERY_SERIES = ['second_battery_charge_w', 'second_battery_discharge_w', 'battery_to_second_battery_w', 'second_battery_to_battery_w'];
  const SECOND_BATTERY_SERIES_SET = new Set(SECOND_BATTERY_SERIES);
  const FLOW_SERIES_KEYS = [
    'pv_total_w', 'grid_import_w', 'grid_export_w',
    'load_power_w', 'battery_charge_w', 'battery_discharge_w',
    'second_battery_charge_w', 'second_battery_discharge_w',
    'battery_to_second_battery_w', 'second_battery_to_battery_w',
  ];

  // German short labels per view (matches mockup expectations from D-15).
  const DOW_DE_SHORT = ['Mo', 'Di', 'Mi', 'Do', 'Fr', 'Sa', 'So'];
  const MONTH_DE_SHORT = ['Jan', 'Feb', 'Mär', 'Apr', 'Mai', 'Jun', 'Jul', 'Aug', 'Sep', 'Okt', 'Nov', 'Dez'];

  function bucketLabelsForView(view, rangeStart) {
    if (view === 'day') {
      return Array.from({ length: 24 }, (_, h) => String(h).padStart(2, '0'));
    }
    if (view === 'week') {
      // Map calendar day-of-week to German short label, starting from rangeStart.
      const out = [];
      const startMs = Date.parse(rangeStart);
      for (let i = 0; i < 7; i++) {
        const d = new Date(startMs + i * 86_400_000);
        // getUTCDay: 0=Sunday..6=Saturday; map to Mo=0..So=6
        const dow = (d.getUTCDay() + 6) % 7;
        out.push(DOW_DE_SHORT[dow]);
      }
      return out;
    }
    if (view === 'month') {
      // Day-of-month labels DD.MM. for each of 30 days starting at rangeStart.
      const out = [];
      const startMs = Date.parse(rangeStart);
      for (let i = 0; i < 30; i++) {
        const d = new Date(startMs + i * 86_400_000);
        out.push(`${String(d.getUTCDate()).padStart(2, '0')}.${String(d.getUTCMonth() + 1).padStart(2, '0')}.`);
      }
      return out;
    }
    if (view === 'year') {
      const out = [];
      const sd = new Date(rangeStart);
      const startM = sd.getUTCMonth();
      for (let i = 0; i < 12; i++) {
        const m = (startM + i) % 12;
        out.push(MONTH_DE_SHORT[m]);
      }
      return out;
    }
    return [];
  }

  // -------------------------------------------------------------------------

  function validate({ view, date }) {
    if (!VALID_VIEWS.has(view)) {
      return { status: 400, body: { ok: false, error: 'invalid view' }, cached: false };
    }
    const ds = String(date || '');
    if (!DATE_RE.test(ds)) {
      return { status: 400, body: { ok: false, error: 'invalid date' }, cached: false };
    }
    // Pattern-shape passes ⇒ also verify the date components form a real
    // calendar day (rejects 2026-99-99, 2026-13-01, 2026-02-30, etc).
    // Build via UTC to avoid TZ overflow ambiguity, then sanity-check that
    // the Date round-trips through the same Y-M-D triple. Parameterless
    // construction is intentional — Date.UTC accepts JS-month (0-indexed).
    const [y, mo, d] = ds.split('-').map(n => parseInt(n, 10));
    const ts = Date.UTC(y, mo - 1, d);
    if (!Number.isFinite(ts)) {
      return { status: 400, body: { ok: false, error: 'invalid date' }, cached: false };
    }
    const back = new Date(ts);
    if (back.getUTCFullYear() !== y || back.getUTCMonth() !== mo - 1 || back.getUTCDate() !== d) {
      return { status: 400, body: { ok: false, error: 'invalid date' }, cached: false };
    }
    return null;
  }

  // NOTE: Wave 1 shipped a stub-builder factory here that returned a 501
  // `not_implemented` envelope for every card. Waves 2-5 replaced each stub
  // site with a dedicated live builder; Plan 09.3-05 (this wave) lit the final
  // three (top10 / cal-year / scatter), so the factory had no remaining call
  // sites and was removed. All 14 builders are now LIVE — see the api object.

  // -------------------------------------------------------------------------
  // Plan 09.3-02 Wave 2 — 5 LIVE builders.
  // Pattern (per the plan template):
  //   1. validate() returns 400-envelope on bad input → NEVER cached
  //   2. view-specific guard (e.g. heatmap rejects 'day', ledger rejects ≠'day')
  //   3. cache key = `${card}:${view}:${date}`; HIT returns 200 with body.cached=true
  //   4. resolveRange() → telemetryStore.querySeries (or db.query for ledger)
  //   5. Build payload (typed envelope), putCached(key, payload), return 200
  //   6. try/catch → pushLog + 500 envelope (never cached)
  // -------------------------------------------------------------------------

  async function getSankey({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `sankey:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: FLOW_SERIES_KEYS,
        start, end, view,
        // decomposeEnergyFlows needs SUB-DAILY buckets to keep the day/night
        // structure — at a 1-day bucket PV "covers" the whole day's load and
        // the night-time battery discharge is misattributed to export. Force
        // hourly for week/month/year/all (15-min for day).
        intervalOverride: view === 'day' ? '15 minutes' : '1 hour',
      });
      // Plan 09.4 — energy-flow attribution depends on optimizer.allowGridCharge.
      // The per-bucket decomposition runs either way (it preserves the time
      // dimension, so night base load is attributed to the battery). DEFAULT
      // (flag OFF): the per-bucket residual charge is dropped — NO
      // Netzbezug→Akku-Laden flow. Flag ON (flat-rate / Pauschal tariff):
      // grid→battery charging is legitimate — the residual becomes that flow.
      // Either way the Sankey self-conserves (it does not use the meter's
      // grid_import/grid_export for flows — the meter is its own measurement).
      const gridChargeAllowed = isGridChargeAllowed();
      const f = decomposeEnergyFlows(rows, gridChargeAllowed);
      const pvKwh = f.totalPv;
      const eigenverbrauchKwh = f.pvToLoad + f.batteryToLoad + f.secondBatteryToLoad + f.gridToLoad;
      const einspeisungKwh = f.pvToExport + f.batteryToExport + f.secondBatteryToExport;
      // 7 flow types — conserves: sum(from PV) = totalPv,
      // sum(to Eigenverbrauch) = eigenverbrauchKwh (= totalLoad), by construction.
      const flows = [
        { from: 'PV',            to: 'Eigenverbrauch', flow: round3(f.pvToLoad) },
        { from: 'PV',            to: 'Akku-Laden',     flow: round3(f.pvToBattery) },
        { from: 'PV',            to: 'Einspeisung',    flow: round3(f.pvToExport) },
        { from: 'Netzbezug',     to: 'Eigenverbrauch', flow: round3(f.gridToLoad) },
        { from: 'Netzbezug',     to: 'Akku-Laden',     flow: round3(f.gridToBattery) },
        { from: 'Akku-Entladen', to: 'Eigenverbrauch', flow: round3(f.batteryToLoad) },
        { from: 'Akku-Entladen', to: 'Einspeisung',    flow: round3(f.batteryToExport) },
        // Akku der zweiten GX-Anlage als eigene Knoten (nur mit Werten > 0,01 kWh,
        // ohne zweite Anlage also nie).
        { from: 'PV',              to: 'Akku 2-Laden',   flow: round3(f.pvToSecondBattery) },
        { from: 'Netzbezug',       to: 'Akku 2-Laden',   flow: round3(f.gridToSecondBattery) },
        { from: 'Akku 2-Entladen', to: 'Eigenverbrauch', flow: round3(f.secondBatteryToLoad) },
        { from: 'Akku 2-Entladen', to: 'Einspeisung',    flow: round3(f.secondBatteryToExport) },
        // Akku→Akku bei gegenlaeufigen Akkus — eigener Fluss, kein Netz/Haus.
        { from: 'Akku-Entladen',   to: 'Akku 2-Laden',   flow: round3(f.batteryToSecondBattery) },
        { from: 'Akku 2-Entladen', to: 'Akku-Laden',     flow: round3(f.secondBatteryToBattery) },
      ].filter(fl => fl.flow > 0.01);
      // breakdown: the 7 raw decomposed flow magnitudes (kWh). The flat `flows`
      // above splits the battery into two disconnected nodes (Akku-Laden sink /
      // Akku-Entladen source) so the DAG renders left→right. The frontend's
      // "Mehrlagig" toggle rebuilds links from this breakdown with a single
      // Akku hub node (PV→Akku→Verbrauch/Netz) — no refetch needed since both
      // layouts are derivable from the same numbers.
      const breakdown = {
        pvToLoad: round3(f.pvToLoad),
        pvToBattery: round3(f.pvToBattery),
        pvToExport: round3(f.pvToExport),
        gridToLoad: round3(f.gridToLoad),
        gridToBattery: round3(f.gridToBattery),
        batteryToLoad: round3(f.batteryToLoad),
        batteryToExport: round3(f.batteryToExport),
        pvToSecondBattery: round3(f.pvToSecondBattery),
        gridToSecondBattery: round3(f.gridToSecondBattery),
        secondBatteryToLoad: round3(f.secondBatteryToLoad),
        secondBatteryToExport: round3(f.secondBatteryToExport),
        batteryToSecondBattery: round3(f.batteryToSecondBattery),
        secondBatteryToBattery: round3(f.secondBatteryToBattery),
      };
      const payload = {
        ok: true,
        card: 'sankey',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        flows,
        breakdown,
        totals: {
          pvKwh: round3(pvKwh),
          eigenverbrauchKwh: round3(eigenverbrauchKwh),
          einspeisungKwh: round3(einspeisungKwh),
        },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_sankey_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getDayProfile({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view !== 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (day-profile is day-only)' }, cached: false };
    }
    const key = `day-profile:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: ['pv_total_w', 'load_power_w'],
        start, end, view,
      });
      const pv = bucketSeriesByHour(rows, 'pv_total_w');
      const load = bucketSeriesByHour(rows, 'load_power_w');
      const payload = {
        ok: true,
        card: 'day-profile',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        hours: 24,
        pv,
        load,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_day_profile_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getStack({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `stack:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // Akku 2 der zweiten GX-Anlage (Review 25.10.2026): die Hauslast enthaelt
      // seine Versorgung, also gehoert er zu den Quellen. Akku-Entladung = beide
      // Akkus ohne die aufgezeichnete Akku→Akku-Verschiebung (die versorgt das
      // Haus nicht), wie Sankey und Autarkie. Ohne zweite Anlage unveraendert.
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: [
          'pv_total_w', 'battery_discharge_w', 'grid_import_w', 'load_power_w',
          'second_battery_discharge_w', 'battery_to_second_battery_w', 'second_battery_to_battery_w',
        ],
        start, end, view,
      });
      // RC-E fix — PV-direct ≈ min(pv, load) per TIME BUCKET, not per exact
      // timestamp. The old code joined raw PV + load samples on the exact `ts`
      // string; PV and load are sampled at different ts_utc, so the join almost
      // never matched and pvDirectKwh collapsed to all-zeros.
      //
      // Here PV and load are first bucket-integrated to kWh independently (the
      // same bucketSeriesKwh the other series use), then PV-direct is the
      // per-bucket min of those two energy arrays. min(pvBucketKwh,
      // loadBucketKwh) is the share of PV that the load could consume directly
      // within that bucket — the PV-self-consumption proxy.
      let pvKwh;
      let batteryDischargeKwh;
      let secondBatteryDischargeKwh;
      let transfer12Kwh;
      let transfer21Kwh;
      let gridImportKwh;
      let loadKwh;
      let bucketLabels;
      if (view === 'all') {
        // "Alle" — one bucket per calendar year. The year set is derived
        // from the fetched rows so empty floor years never appear (years
        // are to 'all' what months are to 'year').
        const years = [...new Set(rows.map((r) => new Date(r.ts).getUTCFullYear()))]
          .filter(Number.isFinite)
          .sort((a, b) => a - b);
        const idxOf = new Map(years.map((y, i) => [y, i]));
        const sumByYear = (k) => {
          const out = new Array(years.length).fill(0);
          for (const r of rows) {
            if (r.key !== k) continue;
            const w = Number(r.value);
            const dt = Number(r.resolution || 0);
            if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
            const i = idxOf.get(new Date(r.ts).getUTCFullYear());
            if (i == null) continue;
            out[i] += (w * dt) / 3_600_000;
          }
          return out.map(round3);
        };
        pvKwh = sumByYear('pv_total_w');
        batteryDischargeKwh = sumByYear('battery_discharge_w');
        secondBatteryDischargeKwh = sumByYear('second_battery_discharge_w');
        transfer12Kwh = sumByYear('battery_to_second_battery_w');
        transfer21Kwh = sumByYear('second_battery_to_battery_w');
        gridImportKwh = sumByYear('grid_import_w');
        loadKwh = sumByYear('load_power_w');
        bucketLabels = years.map(String);
      } else {
        pvKwh = bucketSeriesKwh(rows, 'pv_total_w', view, start);
        batteryDischargeKwh = bucketSeriesKwh(rows, 'battery_discharge_w', view, start);
        secondBatteryDischargeKwh = bucketSeriesKwh(rows, 'second_battery_discharge_w', view, start);
        transfer12Kwh = bucketSeriesKwh(rows, 'battery_to_second_battery_w', view, start);
        transfer21Kwh = bucketSeriesKwh(rows, 'second_battery_to_battery_w', view, start);
        gridImportKwh = bucketSeriesKwh(rows, 'grid_import_w', view, start);
        loadKwh = bucketSeriesKwh(rows, 'load_power_w', view, start);
        bucketLabels = bucketLabelsForView(view, start);
      }
      // Je Bucket: Verschiebung hoechstens so viel, wie der abgebende Akku entladen hat.
      // Akku 2 einzeln ebenfalls netto (ohne seine Abgabe an Akku 1), damit
      // secondBatteryDischargeKwh <= batteryDischargeKwh bleibt.
      const mainDischargeKwh = batteryDischargeKwh;
      const secondNetKwh = secondBatteryDischargeKwh.map((d2, i) => Math.max(0, d2 - Math.min(transfer21Kwh[i] || 0, d2)));
      batteryDischargeKwh = mainDischargeKwh.map((d1, i) => {
        const t12 = Math.min(transfer12Kwh[i] || 0, d1);
        return round3(Math.max(0, d1 - t12) + (secondNetKwh[i] || 0));
      });
      secondBatteryDischargeKwh = secondNetKwh;
      const pvDirectKwh = pvKwh.map((pvB, i) => round3(Math.min(pvB, loadKwh[i] || 0)));
      const buckets = bucketLabels.length;
      const payload = {
        ok: true,
        card: 'stack',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        buckets,
        bucketLabels,
        pvDirectKwh,
        batteryDischargeKwh,
        secondBatteryDischargeKwh: secondBatteryDischargeKwh.map(round3),
        gridImportKwh,
        loadKwh,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_stack_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getHeatmap({ view, date, granularity } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view === 'day' || view === 'all') {
      return { status: 400, body: { ok: false, error: 'view not supported (heatmap is week|month|year only)' }, cached: false };
    }
    // Round-2 — optional value-axis granularity. '1h' (default) keeps the
    // hourly rows; '15min' subdivides the day axis into 96 fifteen-minute
    // slots (week/month only — year rows are day-of-month, granularity n/a).
    const gran = granularity === '15min' ? '15min' : '1h';
    // Cache key MUST include granularity so 1h and 15min payloads never collide.
    const key = `heatmap:${view}:${date}:${gran}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      // T-09.3-19 (2026-06-14): Berlin-aligned window so cells line up with
      // wall-clock time AND fill the grid (resolveRange is UTC-aligned, which left
      // the first 1–2 Berlin hours empty + spilled past the end). week/month/year
      // only (validated above). Day/all are rejected earlier.
      const [ay, am, ad] = date.split('-').map(Number);
      let startMsB; let endMsB;
      if (view === 'week') {
        const sUtc = Date.UTC(ay, am - 1, ad) - 6 * 86_400_000;
        const eUtc = Date.UTC(ay, am - 1, ad) + 86_400_000;
        const sD = new Date(sUtc); const eD = new Date(eUtc);
        startMsB = berlinMidnightUtcMs(sD.getUTCFullYear(), sD.getUTCMonth() + 1, sD.getUTCDate());
        endMsB = berlinMidnightUtcMs(eD.getUTCFullYear(), eD.getUTCMonth() + 1, eD.getUTCDate());
      } else if (view === 'month') {
        startMsB = berlinMidnightUtcMs(ay, am, 1);
        endMsB = berlinMidnightUtcMs(ay, am + 1, 1);
      } else { // year
        startMsB = berlinMidnightUtcMs(ay, 1, 1);
        endMsB = berlinMidnightUtcMs(ay + 1, 1, 1);
      }
      const start = new Date(startMsB).toISOString();
      const end = new Date(endMsB).toISOString();
      // For 15-min week/month rows, fetch at a 15-minute SQL bucket so each
      // slot maps to one cell (the view default for week/month is '1 hour').
      const fineGran = gran === '15min' && (view === 'week' || view === 'month');
      // Plan 09.4 — fetch the EPEX spot price alongside PV in the SAME bucketed
      // query so the per-bucket mean price is aligned 1:1 with the PV buckets
      // (same bucketInterval). `price_ct_kwh` is a ratio series → meanSeries, so
      // its `value` carries the plain per-bucket AVG, not an energy integral.
      // Plan 09.4 — PV comes from the 15-min aggregate table (full history);
      // the EPEX spot price stays in timeseries_samples (price has its own
      // long backfill). Both use the SAME bucket width so the cells align.
      const heatmapInterval = fineGran ? '15 minutes' : null;
      const pvRows = await fetchBucketedEnergySlots({
        seriesKeys: ['pv_total_w'],
        start, end, view,
        intervalOverride: heatmapInterval,
      });
      // Jahr: Preise stuendlich holen und unten je Berliner Tag mitteln wie die
      // PV (queryBucketedSeries buendelt '1 day' in UTC, Gegenpruefung aa6a1602).
      const priceRows = await fetchBucketed({
        seriesKeys: [PRICE_SERIES_KEY],
        start, end, view,
        meanSeries: [PRICE_SERIES_KEY],
        intervalOverride: view === 'year' ? '1 hour' : heatmapInterval,
      });
      const rows = pvRows.concat(priceRows);
      let xLabels;
      let yLabels;
      let matrix;
      let domainMax = 0;
      const startMs = Date.parse(start);
      const endMs = Date.parse(end);
      if (view === 'week' || view === 'month') {
        // x = day (YYYY-MM-DD); y = hour 0..23 ('1h') OR 15-min slot 0..95
        // ('15min', labelled HH:MM); v = PV-kWh integrated. Iterate BERLIN
        // calendar days (stepping a noon cursor — DST-safe, never near the
        // 02:00/03:00 switch) so a 23h/25h DST day still yields one column.
        xLabels = [];
        {
          const sB = berlinParts(new Date(startMs));
          let cur = Date.UTC(sB.year, sB.month - 1, sB.day, 12, 0, 0);
          while (true) {
            const cb = berlinParts(new Date(cur));
            if (berlinMidnightUtcMs(cb.year, cb.month, cb.day) >= endMs) break;
            xLabels.push(cb.date);
            cur += 86_400_000;
          }
        }
        const slots = gran === '15min' ? 96 : 24;
        // slotOf(ts) → 0..(slots-1) row index for a timestamp (Berlin-local hour).
        const slotOf = gran === '15min'
          ? (ts) => { const b = berlinParts(ts); return b.hour * 4 + Math.floor(b.minute / 15); }
          : (ts) => berlinParts(ts).hour;
        yLabels = gran === '15min'
          ? Array.from({ length: 96 }, (_, i) => (
            `${String(Math.floor(i / 4)).padStart(2, '0')}:${String((i % 4) * 15).padStart(2, '0')}`
          ))
          : Array.from({ length: 24 }, (_, h) => String(h).padStart(2, '0'));
        // Energy buckets: cell[xLabel][slot] kWh
        const cells = new Map(); // key=`${xLabel}:${y}` → kWh
        // Plan 09.4 — price buckets: per-cell running mean of the EPEX spot
        // price (ct/kWh). `priceCells` accumulates {sum,count}; a cell's mean
        // price < 0 → `neg` true → curtailment overlay on the frontend.
        const priceCells = new Map(); // key=`${xLabel}:${y}` → { sum, count }
        for (const r of rows) {
          const ts = new Date(r.ts);
          const xLabel = berlinParts(ts).date; // Berlin-local day (was UTC)
          const y = slotOf(ts);
          const k = `${xLabel}:${y}`;
          if (r.key === PRICE_SERIES_KEY) {
            const p = Number(r.value);
            if (!Number.isFinite(p)) continue;
            const pc = priceCells.get(k) || { sum: 0, count: 0 };
            pc.sum += p;
            pc.count += 1;
            priceCells.set(k, pc);
            continue;
          }
          if (r.key !== 'pv_total_w') continue;
          const w = Number(r.value);
          const dt = Number(r.resolution || 0);
          if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
          const kwh = (w * dt) / 3_600_000;
          cells.set(k, (cells.get(k) || 0) + kwh);
        }
        matrix = [];
        for (const x of xLabels) {
          for (let y = 0; y < slots; y++) {
            const k = `${x}:${y}`;
            const v = round3(cells.get(k) || 0);
            if (v > domainMax) domainMax = v;
            const pc = priceCells.get(k);
            const neg = !!(pc && pc.count > 0 && pc.sum / pc.count < 0);
            // RC-2 — cell coords MUST be the exact label strings the
            // type:'category' Chart.js scale matches by `===`.
            matrix.push({ x, y: yLabels[y], v, neg });
          }
        }
      } else { // view === 'year'
        // x = month label (Jan..Dez), y = day-of-month 1..31, v = daily PV-kWh.
        // Note: cells outside actual month length stay 0; client treats as empty.
        // Beschriftung ab Januar: `start` ist hier Berliner Mitternacht
        // (31.12. 23:00 UTC), bucketLabelsForView liest den UTC-Monat und
        // begann sonst mit „Dez“ — alle Spalten einen Monat verschoben.
        xLabels = bucketLabelsForView('year', new Date(Date.UTC(ay, 0, 1)).toISOString());
        yLabels = Array.from({ length: 31 }, (_, i) => String(i + 1).padStart(2, '0'));
        const cells = new Map(); // key=`${monthIdx}:${day}` → kWh
        // Plan 09.4 — per-cell mean spot price (see week/month branch).
        const priceCells = new Map(); // key=`${monthIdx}:${day}` → { sum, count }
        const startBer = berlinParts(new Date(start));
        const startY = startBer.year;
        const startM = startBer.month - 1; // 0..11
        for (const r of rows) {
          const b = berlinParts(new Date(r.ts)); // Berlin-local (was UTC)
          const monthIdx = (b.year - startY) * 12 + ((b.month - 1) - startM);
          if (monthIdx < 0 || monthIdx > 11) continue;
          const day = b.day;
          const k = `${monthIdx}:${day}`;
          if (r.key === PRICE_SERIES_KEY) {
            const p = Number(r.value);
            if (!Number.isFinite(p)) continue;
            const pc = priceCells.get(k) || { sum: 0, count: 0 };
            pc.sum += p;
            pc.count += 1;
            priceCells.set(k, pc);
            continue;
          }
          if (r.key !== 'pv_total_w') continue;
          const w = Number(r.value);
          const dt = Number(r.resolution || 0);
          if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
          const kwh = (w * dt) / 3_600_000;
          cells.set(k, (cells.get(k) || 0) + kwh);
        }
        matrix = [];
        for (let m = 0; m < 12; m++) {
          const xLabel = xLabels[m];
          for (let d = 1; d <= 31; d++) {
            const k = `${m}:${d}`;
            const v = round3(cells.get(k) || 0);
            if (v > domainMax) domainMax = v;
            const pc = priceCells.get(k);
            const neg = !!(pc && pc.count > 0 && pc.sum / pc.count < 0);
            // RC-2 — emit cell y as the exact yLabels string (zero-padded
            // day-of-month "01".."31"); yLabels[d - 1] aligns with day d.
            matrix.push({ x: xLabel, y: yLabels[d - 1], v, neg });
          }
        }
      }
      const payload = {
        ok: true,
        card: 'heatmap',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        granularity: gran,
        xLabels,
        yLabels,
        matrix,
        domain: { min: 0, max: round3(domainMax), unit: 'kWh' },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_heatmap_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getLedger({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view !== 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (ledger is day-only)' }, cached: false };
    }
    const key = `ledger:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // NOTE (Plan 09.4): the Spot-Ledger card was removed from the frontend
      // (public/history-viz.js — the `ledger` slug is intentionally absent), so
      // this builder is dead code on the request path and was NOT re-pointed in
      // 09.4. Its SQL still references the Phase-08.1 multi-schema tables
      // `opt.plan_slots` / `shared.market_price_slots`, which are 0 rows on prod
      // — nothing ever populated them. The earlier "verified column names"
      // claims against migrations 011/009 were schema-shape checks only; the
      // tables were never written to. If the Ledger card is ever revived,
      // re-point it the same way as getTop10 (dispatchSlotsCte()).
      //
      // Test shape (W2-7) supplies a flat row shape with these columns. The
      // production SQL below is the authoritative path; the test double bypasses
      // it and feeds rows directly through `dbQueryFn`.
      const sql = `
        SELECT
          ps.slot_start,
          ps.grid_import_wh,
          ps.grid_export_wh,
          ps.battery_charge_grid_wh,
          ps.battery_charge_pv_wh,
          ps.battery_discharge_load_wh,
          ps.battery_discharge_export_wh,
          ps.expected_profit_eur,
          mps.price_ct_kwh
        FROM opt.plan_slots ps
        LEFT JOIN shared.market_price_slots mps
          ON mps.slot_start = ps.slot_start
         AND mps.price_kind = 'market'
        WHERE ps.slot_start >= $1::timestamptz
          AND ps.slot_start <  $2::timestamptz
        ORDER BY ps.slot_start DESC
        LIMIT 12
      `;
      const result = await db.query(sql, [start, end]);
      const allRows = (result && Array.isArray(result.rows)) ? result.rows : [];
      // SQL LIMIT 12 is the production cap, but the mock adapter (and any future
      // adapter that ignores LIMIT) might return more — enforce in JS so the
      // envelope contract holds regardless of the data source's adherence.
      // Also re-sort DESC defensively in case the SQL ORDER was bypassed.
      const sortedRows = allRows
        .slice()
        .sort((a, b) => {
          const at = typeof a.slot_start === 'string' ? a.slot_start : new Date(a.slot_start).toISOString();
          const bt = typeof b.slot_start === 'string' ? b.slot_start : new Date(b.slot_start).toISOString();
          return bt.localeCompare(at);
        })
        .slice(0, 12);
      const slots = sortedRows.map((row) => {
        const importWh = Number(row.grid_import_wh) || 0;
        const exportWh = Number(row.grid_export_wh) || 0;
        // Action heuristic: net positive export → 'sell', net positive import → 'buy',
        // both ~0 → 'hold' (curtailment slot or pure self-consumption).
        let action = 'hold';
        if (exportWh > importWh && exportWh > 0) action = 'sell';
        else if (importWh > exportWh && importWh > 0) action = 'buy';
        const kwh = Math.max(importWh, exportWh) / 1000;
        const priceCt = Number(row.price_ct_kwh) || 0;
        const revenueEur = Number(row.expected_profit_eur) || 0;
        return {
          ts: typeof row.slot_start === 'string' ? row.slot_start : new Date(row.slot_start).toISOString(),
          action,
          kwh: round3(kwh),
          priceCt: round3(priceCt),
          revenueEur: round3(revenueEur),
        };
      });
      const totalEur = round3(slots.reduce((s, x) => s + x.revenueEur, 0));
      const payload = {
        ok: true,
        card: 'ledger',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        slots,
        totalEur,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_ledger_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  // -------------------------------------------------------------------------
  // Plan 09.3-03 Wave 3 — 3 LIVE builders (Autarky-Calendar / Ring / Duration).
  // CONTEXT D-04 Gruppe B Tier-1 — simpler per-day / per-hour aggregations.
  // Same 6-step template as Wave 2 (validate → guard → cache → fetch → build →
  // putCached). Plan 09.4-A — spot prices for ring + duration come from
  // `public.timeseries_samples` (series_key='price_ct_kwh', columns ts_utc +
  // value_num) via priceRowsSql(). The earlier `shared.market_price_slots`
  // source was never populated on prod (0 rows); the multi-schema table was
  // created additively and its cutover deferred.
  // -------------------------------------------------------------------------

  function round1(n) {
    if (!Number.isFinite(n)) return 0;
    return Math.round(n * 10) / 10;
  }

  // Resolve the optimizer price thresholds (charge-below / sell-above ct/kWh).
  // The project's config-model.js `optimizer` section (verified) carries
  // enabled / allowGridCharge / batteryCapacityWh / maxChargeW / minSocPct etc.
  // but NO chargeBelowCt / sellAboveCt keys — so the plan's documented fallback
  // {chargeBelowCt: 5, sellAboveCt: 12} is used. A one-time pushLog records
  // that the default was applied (so an operator can wire real keys later).
  let __durationThresholdsDefaultLogged = false;
  function resolveDurationThresholds() {
    let opt;
    try { opt = (getCfg && getCfg().optimizer) || {}; } catch (_) { opt = {}; }
    const charge = Number.isFinite(Number(opt.chargeBelowCt)) ? Number(opt.chargeBelowCt) : null;
    const sell = Number.isFinite(Number(opt.sellAboveCt)) ? Number(opt.sellAboveCt) : null;
    if (charge === null || sell === null) {
      if (!__durationThresholdsDefaultLogged && typeof pushLog === 'function') {
        pushLog('history_viz_duration_thresholds_default', {
          reason: 'optimizer.chargeBelowCt/sellAboveCt not configured',
          fallback: { chargeBelowCt: 5, sellAboveCt: 12 },
        });
        __durationThresholdsDefaultLogged = true;
      }
    }
    return {
      chargeBelowCt: charge !== null ? charge : 5,
      sellAboveCt: sell !== null ? sell : 12,
    };
  }

  // Build the donut summary { autarkyPct, shares: { pvDirect, battery, grid } }
  // from a decomposed-energy-flow result (decomposeEnergyFlows output). The
  // three shares are the kWh of household load covered by each source; they
  // sum to totalLoad. autarkyPct = (pvDirect + battery) / totalLoad × 100.
  // Day-Autarky and day-Sankey agree because both run decomposeEnergyFlows.
  function autarkyDonutFromFlows(f) {
    const pvDirect = f.pvToLoad;
    // Beide Akkus versorgen das Haus aus Eigenerzeugung (Akku 2: 21.10.2026).
    const battery = f.batteryToLoad + f.secondBatteryToLoad;
    const grid = f.gridToLoad;
    const totalLoad = pvDirect + battery + grid;
    const autarkyPct = totalLoad > 0
      ? Math.max(0, Math.min(100, ((pvDirect + battery) / totalLoad) * 100))
      : 0;
    return {
      autarkyPct: round1(autarkyPct),
      shares: {
        pvDirect: round3(pvDirect),
        battery: round3(battery),
        grid: round3(grid),
      },
    };
  }

  async function getAutarkyCalendar({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `autarky-calendar:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // Round-2 fix — fetch all 6 energy series so the autarky split uses the
      // SAME decomposition as the Sankey (pvToLoad / batteryToLoad /
      // gridToLoad). Day-Autarky and day-Sankey therefore agree by construction.
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: FLOW_SERIES_KEYS,
        start, end, view,
        // Sub-daily buckets so decomposeEnergyFlows keeps the day/night
        // structure (see getSankey) — hourly for week/month/year/all.
        intervalOverride: view === 'day' ? '15 minutes' : '1 hour',
      });
      // Plan 09.4 — the autarky donut follows the SAME grid-charge rule as the
      // Sankey: with optimizer.allowGridCharge OFF (default) ALL grid import is
      // a load source (grid share), the battery is PV-charged, and autarky =
      // (pvDirect + battery) / load. Pass the flag so both agree.
      const gridChargeAllowed = isGridChargeAllowed();
      // --- day view → donut payload --------------------------------------
      if (view === 'day') {
        const donut = autarkyDonutFromFlows(decomposeEnergyFlows(rows, gridChargeAllowed));
        const payload = {
          ok: true,
          card: 'autarky-calendar',
          view,
          date,
          generatedAt: new Date().toISOString(),
          cached: false,
          mode: 'donut',
          autarkyPct: donut.autarkyPct,
          shares: donut.shares,
        };
        putCached(key, payload);
        return { status: 200, body: payload, cached: false };
      }
      // --- week / month / year → per-day calendar matrix + periodTotal ---
      // Group rows by day, then decompose each day's buckets independently.
      // Jahr/Alle: Berliner Kalendertag (der Zeitraum beginnt dort an Berliner
      // Mitternacht, fetchBucketedEnergySlots); Woche/Monat: UTC-Tag wie ihr Zeitraum.
      const berlinDayKeys = view === 'year' || view === 'all';
      const rowsByDay = new Map(); // YYYY-MM-DD → rows[]
      for (const r of rows) {
        const dk = berlinDayKeys ? berlinParts(new Date(r.ts)).date : new Date(r.ts).toISOString().slice(0, 10);
        if (!rowsByDay.has(dk)) rowsByDay.set(dk, []);
        rowsByDay.get(dk).push(r);
      }
      const dates = [...rowsByDay.keys()].sort();
      const matrix = [];
      const weekKeys = [];
      for (const d of dates) {
        const donut = autarkyDonutFromFlows(decomposeEnergyFlows(rowsByDay.get(d), gridChargeAllowed));
        // dow mapping: JS getUTCDay() is 0=Sunday..6=Saturday; the y-axis
        // labels are Mo=0..So=6, so shift by +6 mod 7.
        const dayDate = new Date(`${d}T12:00:00Z`);
        const jsDow = dayDate.getUTCDay();
        const dowIdx = (jsDow + 6) % 7;
        // Calendar-matrix fix (operator screenshot 2026-06-12): the x cell must
        // be the WEEK column (its Monday date), not the day itself — one column
        // per day put every cell in its own column and the "calendar" rendered
        // as a diagonal staircase. `d` keeps the real date for the tooltip.
        const monday = new Date(dayDate.getTime() - dowIdx * 86400000).toISOString().slice(0, 10);
        if (!weekKeys.includes(monday)) weekKeys.push(monday);
        matrix.push({ x: monday, y: DOW_DE_SHORT[dowIdx], v: round1(donut.autarkyPct), d });
      }
      // periodTotal — decompose the WHOLE range's buckets in one pass.
      const periodDonut = autarkyDonutFromFlows(decomposeEnergyFlows(rows, gridChargeAllowed));
      const payload = {
        ok: true,
        card: 'autarky-calendar',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        mode: 'calendar',
        xLabels: weekKeys,
        yLabels: DOW_DE_SHORT.slice(),
        matrix,
        domain: { min: 0, max: 100, unit: '%' },
        periodTotal: {
          autarkyPct: periodDonut.autarkyPct,
          shares: periodDonut.shares,
        },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_autarky_calendar_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getRing({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view !== 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (ring is day-only)' }, cached: false };
    }
    const key = `ring:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: ['pv_total_w', 'load_power_w'],
        start, end, view,
      });
      // Per-hour kWh (integrate each row's W×Δt) and per-hour average spot price.
      const pvKwhByHour = new Array(24).fill(0);
      const loadKwhByHour = new Array(24).fill(0);
      for (const r of rows) {
        const w = Number(r.value);
        const dt = Number(r.resolution || 0);
        if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
        const h = new Date(r.ts).getUTCHours();
        const kwh = (w * dt) / 3_600_000;
        if (r.key === 'pv_total_w') pvKwhByHour[h] += kwh;
        else if (r.key === 'load_power_w') loadKwhByHour[h] += kwh;
      }
      // Spot price per hour from timeseries_samples price_ct_kwh (Plan 09.4-A,
      // parameterized). price_ct_kwh is a ratio series → take the per-hour MEAN
      // (AVG of value_num), never a W×Δt integral. Missing hours fall back to 0.
      const spotByHour = new Array(24).fill(0);
      try {
        const priceSql = `
          SELECT EXTRACT(HOUR FROM ts_utc) AS h, AVG(value_num) AS avg_ct
          FROM timeseries_samples
          WHERE series_key = '${PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY 1
          ORDER BY 1
        `;
        if (db && typeof db.query === 'function') {
          const pr = await db.query(priceSql, [start, end]);
          for (const row of (pr && Array.isArray(pr.rows) ? pr.rows : [])) {
            const h = Math.trunc(Number(row.h));
            if (h >= 0 && h < 24) spotByHour[h] = round3(Number(row.avg_ct) || 0);
          }
        }
      } catch (priceErr) {
        // Spot price is a non-critical overlay — log and continue with zeros.
        if (typeof pushLog === 'function') pushLog('history_viz_ring_price_error', { error: priceErr.message, view, date });
      }
      const hourly = [];
      for (let h = 0; h < 24; h++) {
        hourly.push({
          h,
          pvKwh: round3(pvKwhByHour[h]),
          loadKwh: round3(loadKwhByHour[h]),
          spotCt: spotByHour[h],
        });
      }
      const pvTotal = pvKwhByHour.reduce((s, x) => s + x, 0);
      const loadTotal = loadKwhByHour.reduce((s, x) => s + x, 0);
      // Autarky = share of load NOT met by grid. Per-hour deficit = max(0, load - pv).
      const deficit = hourly.reduce((s, hr) => s + Math.max(0, hr.loadKwh - hr.pvKwh), 0);
      const autarkyPct = loadTotal > 0
        ? Math.max(0, Math.min(100, Math.round(((loadTotal - deficit) / loadTotal) * 100)))
        : 0;
      const payload = {
        ok: true,
        card: 'ring',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        hourly,
        totals: {
          pvKwh: round3(pvTotal),
          loadKwh: round3(loadTotal),
          autarkyPct,
        },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_ring_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getDuration({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `duration:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // T-09.3-14 — parameterized; ORDER BY DESC server-side. The payload only
      // ships {rank, priceCt} per slot; a year window (~8760 slots) stays well
      // under 50KB (~8760 × ~25B ≈ 220KB raw → but per-rank objects are small;
      // realistically week/month dominate the UI — year is gated by the 5-min
      // cache which prevents storms, T-09.3-15).
      // Plan 09.4-A — EPEX spot prices are sourced from timeseries_samples
      // (series_key='price_ct_kwh'); the row column is aliased back to
      // `price_ct_kwh` so the downstream sort/map is unchanged.
      const sql = priceRowsSql();
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      // Defensive re-sort DESC in case the adapter ignored ORDER BY.
      const prices = rows
        .map((r) => Number(r.price_ct_kwh))
        .filter((n) => Number.isFinite(n))
        .sort((a, b) => b - a);
      const slots = prices.map((p, i) => ({ rank: i + 1, priceCt: round3(p) }));
      const thresholds = resolveDurationThresholds();
      // stats: meanCt + hour-equivalent counts above/below the thresholds.
      // We count SLOTS (not hour-weighted) — documented choice: the duration
      // curve x-axis is rank, and the consumer (Aurora card) labels the stat
      // "N h" loosely; for view='day' a slot is 15min so the label is an
      // upper-ish proxy. A future plan can hour-weight if precision matters.
      const meanCt = prices.length > 0
        ? round3(prices.reduce((s, p) => s + p, 0) / prices.length)
        : 0;
      const stats = {
        meanCt,
        hoursBelowChargeThreshold: prices.filter((p) => p < thresholds.chargeBelowCt).length,
        hoursAboveSellThreshold: prices.filter((p) => p > thresholds.sellAboveCt).length,
      };
      const payload = {
        ok: true,
        card: 'duration',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        slots,
        thresholds,
        stats,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_duration_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  // -------------------------------------------------------------------------
  // Plan 09.3-04 Wave 4 — 3 LIVE builders (Pheat / Spaghetti / Cycles).
  // CONTEXT D-04 Gruppe B Tier-2 + D-05 (cycle-counter). Same 6-step template
  // as Waves 2-3. Plan 09.4-A — Pheat's spot-price source is
  // `public.timeseries_samples` (series_key='price_ct_kwh', columns ts_utc +
  // value_num). The earlier `shared.market_price_slots` source was never
  // populated on prod (0 rows).
  // -------------------------------------------------------------------------

  // Battery nominal capacity (kWh) for the cycles charged/discharged kWh axis.
  // The project's canonical key is `optimizer.batteryCapacityWh` (verified in
  // config-model.js:858 + history-runtime.js batteryNominalCapacityKwh() uses
  // exactly this path). Fallback 10 kWh (typical home battery) when unset.
  function batteryNominalKwh() {
    let opt;
    try { opt = (getCfg && getCfg().optimizer) || {}; } catch (_) { opt = {}; }
    const wh = Number(opt.batteryCapacityWh);
    if (Number.isFinite(wh) && wh > 0) return wh / 1000;
    return 10;
  }

  // Akku-Ausbaustufen (Christin 2026-08-07): Nennkapazität, die zum Zeitpunkt
  // `ts` galt. Ohne gepflegte Stufen fällt der Resolver auf den Einzelwert
  // zurück, also auf batteryNominalKwh() — Verhalten wie vorher.
  function batteryNominalKwhAt(ts) {
    let opt;
    try { opt = (getCfg && getCfg().optimizer) || {}; } catch (_) { opt = {}; }
    const wh = resolveBatteryCapacityWhForTimestamp(opt.batteryStages, ts, opt.batteryCapacityWh);
    if (Number.isFinite(wh) && wh > 0) return wh / 1000;
    return batteryNominalKwh();
  }

  async function getPheat({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `pheat:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // dow×hour average spot price. Bucket server-side via EXTRACT in the
      // Europe/Berlin zone (a SQL literal, not user input — T-09.3-19); the
      // BETWEEN bounds are parameterized. PG-DOW: 0=Sunday..6=Saturday.
      // Plan 09.4-A — EPEX spot prices are sourced from timeseries_samples
      // (series_key='price_ct_kwh'). price_ct_kwh is a ratio series → the
      // per-cell aggregate is the MEAN (AVG of value_num), never an integral.
      const sql = `
        SELECT
          EXTRACT(DOW  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dow,
          EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS hr,
          AVG(value_num) AS avg_ct
        FROM timeseries_samples
        WHERE series_key = '${PRICE_SERIES_KEY}'
          AND value_num IS NOT NULL
          AND ts_utc >= $1::timestamptz
          AND ts_utc <  $2::timestamptz
        GROUP BY dow, hr
        ORDER BY dow, hr
      `;
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      // Build a full 7×24 grid (matrix is always 168 cells, gaps → 0).
      const grid = Array.from({ length: 7 }, () => new Array(24).fill(0));
      let domainMax = 0;
      for (const r of rows) {
        const pgDow = Math.trunc(Number(r.dow));
        const hr = Math.trunc(Number(r.hr));
        const avg = Number(r.avg_ct);
        if (!Number.isFinite(pgDow) || !Number.isFinite(hr) || hr < 0 || hr > 23) continue;
        // PG-DOW 0=Sun..6=Sat → German Mo=0..So=6.
        const dowIdx = (pgDow + 6) % 7;
        if (dowIdx < 0 || dowIdx > 6) continue;
        const v = Number.isFinite(avg) ? Math.max(0, avg) : 0;
        grid[dowIdx][hr] = round3(v);
        if (v > domainMax) domainMax = v;
      }
      // RC-2 — cell x/y MUST be the exact label strings the type:'category'
      // Chart.js scale matches by `===`. xLabels = zero-padded hour strings,
      // yLabels = German DOW labels.
      const xLabels = Array.from({ length: 24 }, (_, h) => String(h).padStart(2, '0'));
      const yLabels = DOW_DE_SHORT.slice();
      const matrix = [];
      for (let y = 0; y < 7; y++) {
        for (let x = 0; x < 24; x++) {
          matrix.push({ x: xLabels[x], y: yLabels[y], v: grid[y][x] });
        }
      }
      const payload = {
        ok: true,
        card: 'pheat',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        xLabels,
        yLabels,
        matrix,
        domain: { min: 0, max: round3(domainMax), unit: 'ct/kWh' },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_pheat_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  // -------------------------------------------------------------------------
  // Plan 09.4 — Negativpreis-Heatmap (slug: neg-price). A dedicated matrix
  // card visualising WHEN the EPEX spot price was negative (grid pays you to
  // consume — curtailment-relevant). month + year only.
  //
  //   month view: x = day-of-month "01".."31", y = hour-of-day "00".."23",
  //               cell v = MEAN spot price (ct/kWh) for that day-hour.
  //   year  view: x = month "Jan".."Dez", y = day-of-month "1".."31",
  //               cell v = that day's MINIMUM spot price (deeply-negative
  //               days stand out).
  //
  // price_ct_kwh is a ratio series → the per-cell aggregate is AVG / MIN of
  // value_num, NEVER an energy integral (same source path as getPheat). The
  // raw SIGNED price is emitted as `v` (negatives included, never clamped);
  // the frontend owns the diverging colour scale centred at 0. domain exposes
  // the true signed min/max so the client can size the scale.
  // -------------------------------------------------------------------------
  async function getNegPrice({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view !== 'month' && view !== 'year') {
      return { status: 400, body: { ok: false, error: 'view not supported (neg-price is month|year only)' }, cached: false };
    }
    const key = `neg-price:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // Bucket server-side via EXTRACT in the Europe/Berlin zone (a SQL
      // literal, not user input — T-09.3-19); the BETWEEN bounds are
      // parameterized. month → AVG per day×hour; year → MIN per month×day.
      let sql;
      if (view === 'month') {
        sql = `
          SELECT
            EXTRACT(DAY  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dom,
            EXTRACT(HOUR FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS hr,
            AVG(value_num) AS agg_ct
          FROM timeseries_samples
          WHERE series_key = '${PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY dom, hr
          ORDER BY dom, hr
        `;
      } else {
        sql = `
          SELECT
            EXTRACT(YEAR  FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS yr,
            EXTRACT(MONTH FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS mon,
            EXTRACT(DAY   FROM ts_utc AT TIME ZONE 'Europe/Berlin') AS dom,
            MIN(value_num) AS agg_ct
          FROM timeseries_samples
          WHERE series_key = '${PRICE_SERIES_KEY}'
            AND value_num IS NOT NULL
            AND ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
          GROUP BY yr, mon, dom
          ORDER BY yr, mon, dom
        `;
      }
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      let xLabels;
      let yLabels;
      const matrix = [];
      let domainMin = Infinity;
      let domainMax = -Infinity;
      // `present` keys mark cells that actually carry a price — cells outside
      // the data window stay `null` so the frontend can render them empty
      // (a true 0 ct/kWh price reads identically to a missing cell otherwise).
      const cells = new Map();
      if (view === 'month') {
        // x = day-of-month "01".."31", y = hour-of-day "00".."23".
        xLabels = Array.from({ length: 31 }, (_, i) => String(i + 1).padStart(2, '0'));
        yLabels = Array.from({ length: 24 }, (_, h) => String(h).padStart(2, '0'));
        for (const r of rows) {
          const dom = Math.trunc(Number(r.dom));
          const hr = Math.trunc(Number(r.hr));
          const v = Number(r.agg_ct);
          if (!Number.isFinite(dom) || dom < 1 || dom > 31) continue;
          if (!Number.isFinite(hr) || hr < 0 || hr > 23) continue;
          if (!Number.isFinite(v)) continue;
          cells.set(`${dom}:${hr}`, round3(v));
        }
        for (let d = 1; d <= 31; d++) {
          for (let h = 0; h < 24; h++) {
            const raw = cells.get(`${d}:${h}`);
            const v = raw == null ? null : raw;
            if (v != null) {
              if (v < domainMin) domainMin = v;
              if (v > domainMax) domainMax = v;
            }
            // RC-2 — cell x/y MUST be the exact label strings the
            // type:'category' Chart.js scale matches by `===`.
            matrix.push({ x: xLabels[d - 1], y: yLabels[h], v });
          }
        }
      } else {
        // year — x = month "Jan".."Dez", y = day-of-month "1".."31".
        xLabels = bucketLabelsForView('year', start);
        yLabels = Array.from({ length: 31 }, (_, i) => String(i + 1));
        const startDate = new Date(start);
        const startY = startDate.getUTCFullYear();
        const startM = startDate.getUTCMonth(); // 0..11
        for (const r of rows) {
          const yr = Math.trunc(Number(r.yr));
          const mon = Math.trunc(Number(r.mon)); // 1..12
          const dom = Math.trunc(Number(r.dom)); // 1..31
          const v = Number(r.agg_ct);
          if (!Number.isFinite(yr) || !Number.isFinite(mon) || !Number.isFinite(dom)) continue;
          if (!Number.isFinite(v)) continue;
          // monthIdx 0..11 relative to the 12-month window start.
          const monthIdx = (yr - startY) * 12 + ((mon - 1) - startM);
          if (monthIdx < 0 || monthIdx > 11) continue;
          if (dom < 1 || dom > 31) continue;
          cells.set(`${monthIdx}:${dom}`, round3(v));
        }
        for (let m = 0; m < 12; m++) {
          for (let d = 1; d <= 31; d++) {
            const raw = cells.get(`${m}:${d}`);
            const v = raw == null ? null : raw;
            if (v != null) {
              if (v < domainMin) domainMin = v;
              if (v > domainMax) domainMax = v;
            }
            matrix.push({ x: xLabels[m], y: yLabels[d - 1], v });
          }
        }
      }
      // Empty-window guard — no priced samples in range → flat 0 domain so the
      // frontend renders the friendly placeholder instead of an Infinity scale.
      if (!Number.isFinite(domainMin)) domainMin = 0;
      if (!Number.isFinite(domainMax)) domainMax = 0;
      const payload = {
        ok: true,
        card: 'neg-price',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        xLabels,
        yLabels,
        matrix,
        domain: { min: round3(domainMin), max: round3(domainMax), unit: 'ct/kWh' },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_neg_price_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getSpaghetti({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view === 'day' || view === 'all') {
      return { status: 400, body: { ok: false, error: 'view not supported (spaghetti is week|month|year only)' }, cached: false };
    }
    const key = `spaghetti:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // RESEARCH §Pitfall 5 — ONE bucketed query for the full range; group in
      // JS by date. battery_soc_pct is a percentage series, so it is fetched as
      // the per-bucket MEAN (meanSeries) — an energy integral is meaningless
      // for a ratio. SQL-side time_bucket caps the row count (RC-1).
      // Jahr (05.12.2026): vorher Tageswerte (bucketIntervalForView) nach Stunde
      // einsortiert → nur 0 Uhr belegt, 23 Stunden 0 %; dazu 22 s je Öffnen.
      // Jetzt Stundenmittel je Berliner Monat aus der Ablage.
      let rows;
      if (view === 'year' && typeof telemetryStore?.queryBucketedSeries === 'function') {
        const bySeries = await loadHourlyEnergy(berlinDayStartIso(start), berlinDayStartIso(end), HOURLY_KINDS.soc);
        const e = bySeries.get('battery_soc_pct') || { ts: [], kwh: [] };
        rows = e.ts.map((t, i) => ({ key: 'battery_soc_pct', ts: new Date(t).toISOString(), value: e.kwh[i] }));
      } else {
        // Berliner Tagesgrenzen, damit Woche/Monat genau ihre Tage zeigen.
        rows = await fetchBucketed({
          seriesKeys: ['battery_soc_pct'],
          start: berlinDayStartIso(start), end: berlinDayStartIso(end), view,
          meanSeries: ['battery_soc_pct'],
          intervalOverride: '1 hour',
        });
      }
      // Stunde und Tag nach BERLINER Zeit (vorher UTC: Kurven 1–2 h verschoben).
      const berlinHourDay = (ts) => {
        const b = berlinParts(new Date(ts));
        return { h: b.hour, day: new Date(Date.UTC(b.year, b.month - 1, b.day)) };
      };
      // todayDate: the anchor `date` (the day the user is "viewing now").
      const todayDate = date;
      let series;
      if (view === 'year') {
        // Round-2 fix — year view aggregates SOC to ISO calendar week. One day
        // per line over a year is hundreds of sparse lines; instead emit ~52
        // lines, each = the average 24h SOC profile across that week's days.
        // groupKey = ISO `${year}-W${week}` so weeks never collide year-over-year.
        const byWeek = new Map(); // isoKey → { week, sums:[24], counts:[24] }
        for (const r of rows) {
          if (r.key !== 'battery_soc_pct') continue;
          const v = Number(r.value);
          if (!Number.isFinite(v)) continue;
          const { h, day } = berlinHourDay(r.ts);
          const { year, week } = isoWeek(day);
          const isoKey = `${year}-W${String(week).padStart(2, '0')}`;
          if (!byWeek.has(isoKey)) {
            byWeek.set(isoKey, { week, sums: new Array(24).fill(0), counts: new Array(24).fill(0) });
          }
          const bucket = byWeek.get(isoKey);
          bucket.sums[h] += v;
          bucket.counts[h] += 1;
        }
        const weekKeys = [...byWeek.keys()].sort();
        series = weekKeys.map((isoKey) => {
          const bucket = byWeek.get(isoKey);
          const points = [];
          for (let h = 0; h < 24; h++) {
            const soc = bucket.counts[h] > 0 ? round1(bucket.sums[h] / bucket.counts[h]) : 0;
            points.push({ h, soc });
          }
          return { date: isoKey, label: `KW ${bucket.week}`, isToday: false, points };
        });
      } else {
        // week / month → one line per UTC day; per-day bucket into 24 hourly slots.
        const byDate = new Map(); // dateKey → { sums:[24], counts:[24] }
        for (const r of rows) {
          if (r.key !== 'battery_soc_pct') continue;
          const v = Number(r.value);
          if (!Number.isFinite(v)) continue;
          const { h, day } = berlinHourDay(r.ts);
          const dateKey = day.toISOString().slice(0, 10);
          if (!byDate.has(dateKey)) {
            byDate.set(dateKey, { sums: new Array(24).fill(0), counts: new Array(24).fill(0) });
          }
          const bucket = byDate.get(dateKey);
          bucket.sums[h] += v;
          bucket.counts[h] += 1;
        }
        // Most-recent 30 days, sorted ascending by date.
        const allDates = [...byDate.keys()].sort();
        const recentDates = allDates.slice(-30);
        series = recentDates.map((dateKey) => {
          const bucket = byDate.get(dateKey);
          const points = [];
          for (let h = 0; h < 24; h++) {
            const soc = bucket.counts[h] > 0 ? round1(bucket.sums[h] / bucket.counts[h]) : 0;
            points.push({ h, soc });
          }
          return { date: dateKey, isToday: dateKey === todayDate, points };
        });
      }
      const payload = {
        ok: true,
        card: 'spaghetti',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        series,
        todayDate,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_spaghetti_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  async function getCycles({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view === 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (cycles is week|month|year only)' }, cached: false };
    }
    const key = `cycles:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // Plan 09.4 — cycles are sourced from the 15-min aggregate table's
      // realized battery_charge_w / battery_discharge_w energy (kWh per slot),
      // which has the full VRM-imported history. The earlier SOC-delta walk
      // read battery_soc_pct from timeseries_samples, which only retains
      // ~7 weeks on prod. Equivalent-full-cycles = discharged kWh / nominal
      // capacity — the project-canonical computeCycles() formula.
      const rows = await fetchBucketedEnergySlots({
        seriesKeys: ['battery_charge_w', 'battery_discharge_w'],
        start, end, view,
      });
      // Per-DOW charge / discharge energy, attributed to the bucket's DOW
      // (Mo=0..So=6). Each row's value×resolution integrates back to the
      // bucket kWh (fetchBucketedEnergySlots expresses kWh as equiv. power).
      const perDowCharged = new Array(7).fill(0);    // kWh charged
      const perDowDischarged = new Array(7).fill(0); // kWh discharged
      // Akku-Ausbaustufen: die Zyklen werden PRO BUCKET mit der damals
      // gültigen Kapazität gebildet und erst dann pro Wochentag summiert. Nach
      // der DOW-Gruppierung ist das Datum weg — eine Division am Ende könnte
      // nur noch EINE Kapazität benutzen und wäre über einen Ausbau hinweg
      // falsch (Jahresansicht trifft das garantiert).
      const perDowCycles = new Array(7).fill(0);
      for (const r of rows) {
        const w = Number(r.value);
        const dt = Number(r.resolution || 0);
        if (!Number.isFinite(w) || !Number.isFinite(dt) || dt <= 0) continue;
        const kwh = (w * dt) / 3_600_000;
        const jsDow = new Date(r.ts).getUTCDay(); // 0=Sun..6=Sat
        const dowIdx = (jsDow + 6) % 7;            // Mo=0..So=6
        if (r.key === 'battery_charge_w') {
          perDowCharged[dowIdx] += kwh;
        } else if (r.key === 'battery_discharge_w') {
          perDowDischarged[dowIdx] += kwh;
          const capAtKwh = batteryNominalKwhAt(r.ts);
          if (capAtKwh > 0) perDowCycles[dowIdx] += kwh / capAtKwh;
        }
      }
      const perDow = [];
      for (let d = 0; d < 7; d++) {
        perDow.push({
          dow: d,
          label: DOW_DE_SHORT[d],
          chargedKwh: round3(perDowCharged[d]),
          dischargedKwh: round3(perDowDischarged[d]),
          cycles: round3(perDowCycles[d]),
        });
      }
      const totals = {
        chargedKwh: round3(perDow.reduce((s, x) => s + x.chargedKwh, 0)),
        dischargedKwh: round3(perDow.reduce((s, x) => s + x.dischargedKwh, 0)),
        cycles: round3(perDow.reduce((s, x) => s + x.cycles, 0)),
      };
      const payload = {
        ok: true,
        card: 'cycles',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        perDow,
        totals,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_cycles_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  // -------------------------------------------------------------------------
  // Plan 09.3-05 Wave 5 — 3 LIVE builders (Top10 / CalYear / Scatter).
  // CONTEXT D-05 (Top10 / Cal-Year) + D-06 (14th card — Wetter×Erlös-Scatter).
  //
  // SCHEMA NOTE (Plan 09.4-B): the Phase-08.1 `opt.plan_slots` table is 0 rows
  // on prod — no `INSERT INTO opt.` writer exists anywhere; the multi-schema
  // cutover was deferred. There is NO `expected_profit_eur` column anywhere in
  // the legacy schema. The realized per-slot economics are reconstructed from
  // `public.energy_slots_15m` — an EAV table keyed by (slot_start_utc,
  // series_key, source_kind) where `value_num` already holds the per-15-min
  // ENERGY in kWh (despite the `_w` suffix on the series_key; `unit='kWh'`).
  // The dispatch cards read the `grid_import_w` / `grid_export_w` series and
  // join the EPEX price (`timeseries_samples` series_key='price_ct_kwh').
  //
  // Per-slot net € is DERIVED — there is no stored profit column. Consistent
  // with the legacy net-€ in history-runtime.js:1332-1333
  //   exportRevenueEur = exportKwh × marketPriceCtKwh / 100
  //   netEur           = exportRevenueEur − selfConsumptionCostEur
  // the dispatch cards value export at the EPEX price and import cost at the
  // same EPEX price (the per-slot market price is the only price the
  // aggregator's DI ctx exposes — the full pricingConfig LCOE breakdown lives
  // in history-runtime, out of scope here):
  //   netEur = (exportKwh − importKwh) × price_ct_kwh / 100
  // This is a signed market-value cashflow per slot; SUM per day = daily net.
  // -------------------------------------------------------------------------

  // Action heuristic: net export → sell, net import → buy, both ~0 → hold.
  // kWh = max(import, export) — energy_slots_15m value_num is already in kWh.
  function slotActionAndKwh(importKwh, exportKwh) {
    let action = 'hold';
    if (exportKwh > importKwh && exportKwh > 0) action = 'sell';
    else if (importKwh > exportKwh && importKwh > 0) action = 'buy';
    const kwh = Math.max(importKwh, exportKwh);
    return { action, kwh };
  }

  // SQL for the realized-dispatch source. energy_slots_15m is EAV, so the
  // per-slot import/export kWh are pivoted with FILTER aggregates and joined to
  // the 15-min EPEX price from timeseries_samples. source_kind IN
  // ('vrm_import','local_live') = the realized telemetry tiers; `unit='kWh'`
  // excludes the legacy pre-Sept-2025 `unit='W'` rows so the energy stays
  // consistent. Derived per-slot net € = (export−import)×price/100.
  function dispatchSlotsCte() {
    return `
      WITH slot_src AS (
        -- Recent slots carry BOTH a vrm_import and a local_live row — sum
        -- those and the per-slot energy doubles. DISTINCT ON keeps one row
        -- per (slot, series): eigener Wert, wenn vollständig, sonst VRM-Import.
        SELECT DISTINCT ON (slot_start_utc, series_key)
          slot_start_utc, series_key, value_num
        FROM energy_slots_15m
        WHERE series_key IN ('grid_import_w', 'grid_export_w')
          AND unit = 'kWh'
          AND value_num IS NOT NULL
          AND slot_start_utc >= $1::timestamptz
          AND slot_start_utc <  $2::timestamptz
        ORDER BY slot_start_utc, series_key,
          ${SLOT_SOURCE_RANK_SQL}
      ),
      slot_flows AS (
        SELECT
          slot_start_utc AS ts,
          SUM(value_num) FILTER (WHERE series_key = 'grid_import_w') AS import_kwh,
          SUM(value_num) FILTER (WHERE series_key = 'grid_export_w') AS export_kwh
        FROM slot_src
        GROUP BY slot_start_utc
      ),
      -- Stundenpreise (vor 10/2025) gelten fuer alle vier Viertelstunden ihrer
      -- Stunde (gleiche Regel wie listPriceSlots, telemetry-runtime.js).
      ${hourlyPriceExpansionCteSql({
        seriesKey: PRICE_SERIES_KEY,
        rangeSql: "ts_utc >= $1::timestamptz - interval '1 hour' AND ts_utc < $2::timestamptz + interval '1 hour'"
      })},
      slot_price AS (
        SELECT
          date_bin('15 minutes', ts, TIMESTAMPTZ '2000-01-01 00:00:00+00') AS ts,
          AVG(value_num) AS price_ct_kwh
        FROM price_expanded
        WHERE ts >= $1::timestamptz
          AND ts <  $2::timestamptz
        GROUP BY 1
      ),
      slot_net AS (
        SELECT
          f.ts,
          COALESCE(f.import_kwh, 0) AS import_kwh,
          COALESCE(f.export_kwh, 0) AS export_kwh,
          COALESCE(p.price_ct_kwh, 0) AS price_ct_kwh,
          (COALESCE(f.export_kwh, 0) - COALESCE(f.import_kwh, 0))
            * COALESCE(p.price_ct_kwh, 0) / 100.0 AS net_eur
        FROM slot_flows f
        LEFT JOIN slot_price p ON p.ts = f.ts
      )`;
  }

  // Pearson correlation coefficient between two equal-length numeric arrays.
  // Returns 0 when n < 2 or either series has zero variance (avoids NaN).
  function pearsonR(xs, ys) {
    const n = Math.min(xs.length, ys.length);
    if (n < 2) return 0;
    let sx = 0, sy = 0, sxy = 0, sx2 = 0, sy2 = 0;
    for (let i = 0; i < n; i++) {
      const x = Number(xs[i]);
      const y = Number(ys[i]);
      sx += x; sy += y; sxy += x * y; sx2 += x * x; sy2 += y * y;
    }
    const num = n * sxy - sx * sy;
    const den = Math.sqrt((n * sx2 - sx * sx) * (n * sy2 - sy * sy));
    if (!Number.isFinite(den) || den === 0) return 0;
    return num / den;
  }

  async function getTop10({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    // Top-10 is a period roll-up — a single day has at most ~96 slots and the
    // "top 10 of the period" framing only makes sense for week|month|year.
    if (view === 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (top10 is week|month|year only)' }, cached: false };
    }
    const key = `top10:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const { start, end } = resolveRange(view, date);
      // The 10 highest-revenue sell slots in the period. Plan 09.4-B — realized
      // per-slot import/export kWh come from energy_slots_15m, joined to the
      // 15-min EPEX price; per-slot net € is DERIVED (no stored profit column).
      // Parameterized BETWEEN bounds; ORDER BY net_eur DESC LIMIT 10 server-side.
      // The export>import filter keeps this a "best SELLING slots" ranking.
      const sql = `
        ${dispatchSlotsCte()}
        SELECT ts, import_kwh, export_kwh, price_ct_kwh, net_eur
        FROM slot_net
        WHERE export_kwh > import_kwh
        ORDER BY net_eur DESC NULLS LAST
        LIMIT 10
      `;
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      // Defensive re-sort DESC + re-cap in case the adapter ignored ORDER/LIMIT.
      const slots = rows
        .map((row) => {
          const importKwh = Number(row.import_kwh) || 0;
          const exportKwh = Number(row.export_kwh) || 0;
          const { action, kwh } = slotActionAndKwh(importKwh, exportKwh);
          return {
            ts: typeof row.ts === 'string' ? row.ts : new Date(row.ts).toISOString(),
            action,
            kwh: round3(kwh),
            priceCt: round3(Number(row.price_ct_kwh) || 0),
            revenueEur: round3(Number(row.net_eur) || 0),
          };
        })
        .sort((a, b) => b.revenueEur - a.revenueEur)
        .slice(0, 10);
      const totalEur = round3(slots.reduce((s, x) => s + x.revenueEur, 0));
      const payload = {
        ok: true,
        card: 'top10',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        slots,
        totalEur,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_top10_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, card: 'top10', error: e.message }, cached: false };
    }
  }

  async function getCalYear({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view !== 'year') {
      return { status: 400, body: { ok: false, error: 'view not supported (cal-year is year-only)' }, cached: false };
    }
    const key = `cal-year:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    try {
      const range = resolveRange(view, date);
      // Berliner Jahr und Berliner Kalendertage wie die Energie-Karten der
      // Jahresansicht (Gegenpruefung 6f8226b5): sonst landete 01.10. 00:00–02:00
      // im 30.09. und Neujahr 00:00–01:00 im Vorjahr.
      const start = berlinDayStartIso(range.start);
      const end = berlinDayStartIso(range.end);
      // Per-day signed net-€ over the 12-month window. Plan 09.4-B — the
      // per-slot net € is DERIVED ((export−import)×price/100, signed: a slot
      // that nets a cost carries a negative value), so SUM per day yields a
      // signed daily net. The matrix is plotted month×day.
      const sql = `
        ${dispatchSlotsCte()}
        SELECT
          to_char(date_trunc('day', ts AT TIME ZONE 'Europe/Berlin'), 'YYYY-MM-DD') AS d,
          SUM(net_eur) AS net_eur
        FROM slot_net
        GROUP BY 1
        ORDER BY 1
      `;
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      // x = month short label (Jan..Dez), y = day-of-month-1 (0..30).
      // RESEARCH Q2 — the matrix plugin tolerates arbitrary x-label arrays, so
      // short months simply leave their high-y cells absent (leap years OK).
      const xLabels = MONTH_DE_SHORT.slice();
      const yLabels = Array.from({ length: 31 }, (_, i) => String(i + 1));
      const matrix = [];
      let minVal = 0;
      let maxVal = 0;
      for (const row of rows) {
        const d = String(row.d || '');
        const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(d);
        if (!m) continue;
        const monthIdx = parseInt(m[2], 10) - 1; // 0..11
        const dayIdx = parseInt(m[3], 10) - 1;   // 0..30
        if (monthIdx < 0 || monthIdx > 11 || dayIdx < 0 || dayIdx > 30) continue;
        const v = round3(Number(row.net_eur) || 0);
        if (v < minVal) minVal = v;
        if (v > maxVal) maxVal = v;
        // RC-2 — emit cell y as the exact yLabels string ("1".."31"); the
        // type:'category' scale matches xLabels/yLabels by `===`. yLabels[dayIdx]
        // is the day-of-month label for dayIdx (0-based).
        matrix.push({ x: xLabels[monthIdx], y: yLabels[dayIdx], v });
      }
      // Force 0 into the domain so the diverging palette has a true midpoint
      // (red below 0, faded at 0, green above 0). domain straddles 0 even when
      // every observed day happens to be the same sign.
      const payload = {
        ok: true,
        card: 'cal-year',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        xLabels,
        yLabels,
        matrix,
        domain: { min: Math.min(0, minVal), max: Math.max(0, maxVal), unit: '€' },
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_cal_year_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, card: 'cal-year', error: e.message }, cached: false };
    }
  }

  async function getScatter({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    if (view === 'day') {
      return { status: 400, body: { ok: false, error: 'view not supported (scatter is week|month|year only)' }, cached: false };
    }
    const key = `scatter:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    // MANDATORY try/catch + pushLog wrapper (Test W5-9 / T-09.3-21). On ANY
    // thrown exception — e.g. a missing-column SQLSTATE 42703 from schema
    // drift — catch, log via pushLog, and return a structured 500 envelope.
    // NEVER let an exception escape. This is the SQL-throw path; it is NOT the
    // same as the 0-rows path below (which returns 200 weatherDataAvailable
    // false). Matches the error-envelope shape used by every other builder.
    try {
      const range = resolveRange(view, date);
      // Jahr: Berliner Jahr und Berliner Tage wie die Energie-Karten
      // (Gegenpruefung 6f8226b5); Woche/Monat bleiben bei UTC wie ihr Zeitraum.
      const berlinYear = view === 'year';
      const start = berlinYear ? berlinDayStartIso(range.start) : range.start;
      const end = berlinYear ? berlinDayStartIso(range.end) : range.end;
      const dayZone = berlinYear ? 'Europe/Berlin' : 'UTC';
      // Daily net-€ (Plan 09.4-B: derived from energy_slots_15m realized flows
      // × EPEX price) JOIN daily-mean GHI (from weather_forecasts, ghi_wm2 IS
      // NOT NULL — the open_meteo_archive provider holds a full year of
      // historical GHI). The INNER JOIN means days with no GHI row are omitted
      // (T-09.3-24 graceful path). Both daily aggregates cap the JOIN at ~365
      // rows per side. import_kwh/export_kwh drive the daily autarky %.
      const sql = `
        ${dispatchSlotsCte()},
        daily_net AS (
          SELECT
            to_char(date_trunc('day', ts AT TIME ZONE '${dayZone}'), 'YYYY-MM-DD') AS d,
            SUM(net_eur) AS net_eur,
            SUM(import_kwh) AS import_kwh,
            SUM(export_kwh) AS export_kwh
          FROM slot_net
          GROUP BY 1
        ),
        daily_weather AS (
          SELECT
            to_char(date_trunc('day', ts_utc AT TIME ZONE '${dayZone}'), 'YYYY-MM-DD') AS d,
            AVG(ghi_wm2) AS ghi
          FROM weather_forecasts
          WHERE ts_utc >= $1::timestamptz
            AND ts_utc <  $2::timestamptz
            AND ghi_wm2 IS NOT NULL
          GROUP BY 1
        )
        SELECT
          n.d,
          w.ghi,
          n.net_eur,
          n.import_kwh,
          n.export_kwh
        FROM daily_net n
        JOIN daily_weather w ON w.d = n.d
        ORDER BY n.d
      `;
      let rows = [];
      if (db && typeof db.query === 'function') {
        const result = await db.query(sql, [start, end]);
        rows = (result && Array.isArray(result.rows)) ? result.rows : [];
      }
      // 0-rows path (T-09.3-24): no weather backfill yet → 200, not 500.
      if (rows.length === 0) {
        const emptyPayload = {
          ok: true,
          card: 'scatter',
          view,
          date,
          generatedAt: new Date().toISOString(),
          cached: false,
          points: [],
          correlation: { r: 0, n: 0 },
          weatherDataAvailable: false,
        };
        putCached(key, emptyPayload);
        return { status: 200, body: emptyPayload, cached: false };
      }
      const points = [];
      for (const row of rows) {
        const ghi = Number(row.ghi);
        if (!Number.isFinite(ghi)) continue; // defensive — JOIN should exclude
        const netEur = round3(Number(row.net_eur) || 0);
        // Autarky % per day. The test double supplies autarky_pct directly;
        // the production SQL computes it from realized export vs (export +
        // import) kWh — a grid-flow self-sufficiency proxy (Plan 09.4-B; the
        // energy_slots_15m value_num is already kWh).
        let autarkyPct;
        if (Number.isFinite(Number(row.autarky_pct))) {
          autarkyPct = Math.max(0, Math.min(100, Math.round(Number(row.autarky_pct))));
        } else {
          const importKwh = Number(row.import_kwh) || 0;
          const exportKwh = Number(row.export_kwh) || 0;
          const totalKwh = exportKwh + importKwh;
          autarkyPct = totalKwh > 0
            ? Math.max(0, Math.min(100, Math.round((exportKwh / totalKwh) * 100)))
            : 0;
        }
        points.push({
          date: String(row.d || ''),
          ghi: round1(ghi),
          netEur,
          autarkyPct,
        });
      }
      const r = round3(pearsonR(points.map((p) => p.ghi), points.map((p) => p.netEur)));
      const payload = {
        ok: true,
        card: 'scatter',
        view,
        date,
        generatedAt: new Date().toISOString(),
        cached: false,
        points,
        correlation: { r, n: points.length },
        weatherDataAvailable: points.length > 0,
      };
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      // SQL-throw path (Test W5-9): structured 500 envelope, never cached,
      // pushLog the underlying error. The envelope error string is the fixed
      // 'aggregator failed' marker the contract test asserts.
      if (typeof pushLog === 'function') {
        pushLog('history-viz', 'scatter aggregator failed', e);
      }
      return {
        status: 500,
        body: { ok: false, card: 'scatter', error: 'aggregator failed', cached: false },
        cached: false,
      };
    }
  }

  // Wechselrichter-Wirkungsgrad (Christin 2026-09-27). Liest ausschließlich das
  // Tagesaggregat inverter_efficiency_daily (Migration 021, befüllt von
  // services/inverter-efficiency/daily.js) — nie die 5-s-Rohwerte. η je Periode
  // = Σ AC / Σ DC, energiegewichtet. Verlauf: Woche/Monat je Tag, Jahr je Monat,
  // „Alle" je Jahr.
  async function getInverterEfficiency({ view, date } = {}) {
    const bad = validate({ view, date });
    if (bad) return bad;
    const key = `inverter-efficiency:${view}:${date}`;
    const hit = getCached(key);
    if (hit) return { status: 200, body: { ...hit, cached: true }, cached: true };
    if (!db || typeof db.query !== 'function') {
      return { status: 503, body: { ok: false, error: 'database unavailable' }, cached: false };
    }
    try {
      const { start, end } = resolveRange(view, date);
      const result = await db.query(
        `SELECT to_char(day, 'YYYY-MM-DD') AS day, bucket, ac_wh, dc_wh, seconds
           FROM inverter_efficiency_daily
          WHERE day >= $1::date AND day < $2::date
          ORDER BY day`,
        [start.slice(0, 10), end.slice(0, 10)]
      );
      const rows = result.rows || [];
      const periodLen = view === 'year' ? 7 : view === 'all' ? 4 : 10;
      const groups = new Map();
      for (const r of rows) {
        const k = String(r.day).slice(0, periodLen);
        if (!groups.has(k)) groups.set(k, []);
        groups.get(k).push(r);
      }
      const series = view === 'day' ? [] : [...groups.entries()].map(([period, rs]) => {
        const s = summarizeEfficiencyRows(rs);
        return { period, base: s.base.etaPct, full: s.full.etaPct };
      });
      const payload = envelope('inverter-efficiency', view, date, {
        totals: summarizeEfficiencyRows(rows),
        series,
        buckets: bucketBoundsW(typeof getCfg === 'function' ? getCfg() : null),
      }, false);
      putCached(key, payload);
      return { status: 200, body: payload, cached: false };
    } catch (e) {
      if (typeof pushLog === 'function') pushLog('history_viz_inverter_efficiency_error', { error: e.message, view, date });
      return { status: 500, body: { ok: false, error: e.message }, cached: false };
    }
  }

  const api = {
    getSankey,
    getHeatmap,
    getLedger,
    getDayProfile,
    getStack,
    getAutarkyCalendar,
    getRing,
    getDuration,
    getPheat,
    getNegPrice,
    getSpaghetti,
    getCycles,
    getTop10,
    getCalYear,
    getScatter,
    getInverterEfficiency,
    bustCache,
    // Exposed for unit tests only — DO NOT consume from route handlers. The
    // routes-api dispatcher calls the public getXxx methods exclusively.
    __test_internals: {
      cache,
      getCached,
      putCached,
      validate,
      envelope,
      CACHE_TTL_MS,
      CACHE_CAP,
    },
  };
  return api;
}
