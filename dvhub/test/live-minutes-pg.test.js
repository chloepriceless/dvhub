// test/live-minutes-pg.test.js — neuer Speicherweg der eigenen 5-s-Live-Werte gegen den bisherigen, echtes PostgreSQL.
// Christin 01./02.12.2026: 5-s-Werte im RAM, Minutenwerte alle 5 Minuten auf die Platte, 5-s-Werte als 15-min-Paket.
//
// Dieselben Messwerte gehen einmal den alten Weg (Einzelzeilen, Datenstufen verdichten) und einmal den neuen
// (writeSamples mit batchId: Minutenwerte + Energie + Paket). Minuten- und Viertelstundenwerte, Energie je Slot und
// die Energie über die Lesesicht ALL_FINE_SAMPLES_SQL müssen gleich sein; eine Wiederholung ändert nichts.
//
// Läuft nur mit DVHUB_TEST_PG_URL oder DATABASE_URL.
import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import pg from 'pg';

import { ensurePgSchema, runPendingMigrations, createTelemetryStorePg } from '../telemetry-store-pg.js';
import { createTelemetryTiers, floorQuarterMs, ensureTierStorage } from '../services/telemetry-tiers.js';
import { ALL_FINE_SAMPLES_SQL, isLivePollRow, quarterStart, unpackRows } from '../services/live-minutes.js';
import { STORAGE_EFFICIENCY_SQL, STORAGE_SERIES_KEYS, STORAGE_MIN_BATTERY_W, STORAGE_MAX_GAP_SECONDS } from '../services/inverter-efficiency/storage.js';
import { packedColumnsForDay } from '../services/inverter-efficiency/daily.js';

const URL = process.env.DVHUB_TEST_PG_URL || process.env.DATABASE_URL;
const MIN = 60_000;
const H = 60 * MIN;
const BASE = floorQuarterMs(Date.now()) - 24 * H;
const at = (ms) => new Date(ms).toISOString();

/** 2 h Betrieb: Leistungen mit Nachkommastellen, Lücke, Nullwerte, Text, ungültig, 5-min-Reihe, fremde Quellen. */
function makeSamples(fromMs, toMs) {
  const rows = [];
  let i = 0;
  for (let t = fromMs; t < toMs; t += 5000, i++) {
    if (t >= fromMs + 37 * MIN && t < fromMs + 39 * MIN + 20_000) continue; // Lücke (Neustart)
    const p = (k, v, extra = {}) => rows.push({ seriesKey: k, scope: 'live', source: 'local_poll', quality: 'raw', ts: at(t), resolutionSeconds: 5, value: v, unit: 'W', ...extra });
    p('grid_import_w', Math.max(0, 800 + 700 * Math.sin(i / 17)) + 0.123456789);
    p('grid_export_w', Math.max(0, -800 - 700 * Math.sin(i / 17)) + 0.000001);
    p('pv_total_w', 3000 + (i % 37) * 13.37);
    p('battery_power_w', (i % 2 ? 1 : -1) * (i % 400) * 2.5);
    p('load_power_w', i % 11 === 0 ? null : 1500.25 + i % 7);
    p('battery_soc_pct', 40 + i / 1000, { unit: '%' });
    if (i % 13 === 0) p('ess_state', null, { valueText: `zustand-${i % 3}`, unit: null });
    if (i % 97 === 0) p('grid_total_w', 99999, { quality: 'invalid' });
  }
  for (let t = fromMs; t < toMs; t += 5 * MIN) {
    rows.push({ seriesKey: 'pv_string_ost_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(t + 1000), resolutionSeconds: 300, value: 1234.5, unit: 'W' });
    rows.push({ seriesKey: 'tesla_w', scope: 'live', source: 'teslamate', quality: 'raw', ts: at(t + 2000), resolutionSeconds: 1, value: 11000, unit: 'W' });
  }
  return rows.sort((a, b) => (a.ts < b.ts ? -1 : a.ts > b.ts ? 1 : 0));
}

/** Wie der Schreibpuffer: alle 5 Minuten die fertigen Minuten, das Paket einer Viertelstunde danach. */
function batchesLikeBuffer(rows, fromMs, toMs, { splitMinuteAt = null } = {}) {
  const out = [];
  let packQueue = [];
  let nr = 0;
  const cuts = [];
  for (let t = fromMs + 5 * MIN; t <= toMs + 5 * MIN; t += 5 * MIN) cuts.push(t);
  if (splitMinuteAt != null) cuts.push(splitMinuteAt);
  cuts.sort((a, b) => a - b);
  let last = -Infinity;
  for (const cut of cuts) {
    const minuteCut = cut === splitMinuteAt ? cut : Math.floor(cut / MIN) * MIN;
    const part = rows.filter((r) => { const ms = Date.parse(r.ts); return ms >= last && ms < minuteCut; });
    last = minuteCut;
    for (const r of part) if (isLivePollRow(r)) packQueue.push(r);
    const quarterCut = cut === splitMinuteAt ? cut : quarterStart(cut);
    const pack = packQueue.filter((r) => Date.parse(r.ts) < quarterCut);
    packQueue = packQueue.filter((r) => Date.parse(r.ts) >= quarterCut);
    if (part.length || pack.length) out.push({ id: `test-${++nr}`, rows: part, pack: pack.length ? pack : null });
  }
  return out;
}

describe('Live-Werte als Minutenwerte und Pakete (PostgreSQL)', { skip: !URL && 'DVHUB_TEST_PG_URL/DATABASE_URL nicht gesetzt' }, () => {
  let admin;
  const dbs = [];
  async function freshDb() {
    const name = `dvhub_live_${process.pid}_${dbs.length}`;
    await admin.query(`DROP DATABASE IF EXISTS ${name}`);
    await admin.query(`CREATE DATABASE ${name}`);
    const u = new globalThis.URL(URL);
    u.pathname = `/${name}`;
    const pool = new pg.Pool({ connectionString: u.toString(), max: 4 });
    dbs.push({ name, pool });
    await ensurePgSchema(pool);
    // Mit TimescaleDB wie im Betrieb (.60: Community): Rohwerte als Hypertable (Migration 014), Stufen komprimierbar.
    const ts = (await pool.query("SELECT 1 FROM pg_extension WHERE extname = 'timescaledb'")).rows.length > 0;
    const m = await runPendingMigrations(pool, ts ? { telemetry: { database: { timescaledb: true } } } : {});
    assert.deepEqual(m.failed, [], JSON.stringify(m.failed));
    await ensureTierStorage(pool);
    return pool;
  }
  before(async () => { admin = new pg.Client({ connectionString: URL }); await admin.connect(); });
  after(async () => {
    for (const { name, pool } of dbs) {
      await pool.end().catch(() => {});
      await admin.query(`DROP DATABASE IF EXISTS ${name}`).catch(() => {});
    }
    await admin?.end();
  });

  async function runAll(pool) {
    const t = createTelemetryTiers({ getDb: () => pool });
    for (let i = 0; i < 500; i++) {
      const r = await t.runOnce({ budget: 60_000 });
      assert.equal(r.error, undefined, r.error);
      if (r.done) return;
    }
    throw new Error('Stufen wurden nicht fertig');
  }
  const tierRows = async (pool, table) => (await pool.query(`SELECT * FROM ${table} ORDER BY series_key, scope, source, bucket_ts`)).rows
    .map((r) => ({ ...r, bucket_ts: r.bucket_ts.toISOString() }));
  const slots = async (pool) => (await pool.query(`SELECT slot_start_utc, series_key, source_kind, quality, value_num, unit, meta_json
    FROM energy_slots_15m ORDER BY 1, 2, 3`)).rows.map((r) => ({ ...r, slot_start_utc: r.slot_start_utc.toISOString() }));

  const close = (a, b) => (a == null || b == null ? a === b : Math.abs(Number(a) - Number(b)) <= 1e-9 * Math.max(1, Math.abs(Number(a)), Math.abs(Number(b))));
  function sameRows(actual, expected, label) {
    assert.equal(actual.length, expected.length, `${label}: Zeilenzahl`);
    for (let i = 0; i < expected.length; i++) {
      for (const [k, v] of Object.entries(expected[i])) {
        const w = actual[i][k];
        const ok = typeof v === 'number' || typeof w === 'number' ? close(w, v) : JSON.stringify(w) === JSON.stringify(v);
        assert.ok(ok, `${label} Zeile ${i} (${expected[i].series_key} ${expected[i].bucket_ts || expected[i].slot_start_utc}) ${k}: ${JSON.stringify(w)} statt ${JSON.stringify(v)}`);
      }
    }
  }

  async function oldWay(samples, batches) {
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    for (const b of batches) if (b.rows.length) await store.writeSamples(b.rows);
    await runAll(pool);
    return { pool, store, samples };
  }
  async function newWay(batches) {
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    for (const b of batches) await store.writeSamples(b.rows, { batchId: b.id, pack: b.pack });
    await runAll(pool);
    return { pool, store };
  }

  it('gleiche Minuten-, Viertelstunden- und Slotwerte wie die Einzelzeilen, Energie über die Lesesicht gleich', async () => {
    const from = BASE - 3 * H;
    const to = from + 2 * H;
    const samples = makeSamples(from, to);
    const batches = batchesLikeBuffer(samples, from, to, { splitMinuteAt: from + 52 * MIN + 30_000 });
    const a = await oldWay(samples, batches);
    const b = await newWay(batches);
    const liveOnly = (rows) => rows.filter((r) => r.scope === 'live' && r.source === 'local_poll');
    // Minute des Teil-Schreibens (Beenden mitten in der Minute) wird zusammengeführt.
    sameRows(liveOnly(await tierRows(b.pool, 'timeseries_samples_1m')), liveOnly(await tierRows(a.pool, 'timeseries_samples_1m')), '1 min');
    sameRows(await tierRows(b.pool, 'timeseries_samples_15m'), await tierRows(a.pool, 'timeseries_samples_15m'), '15 min');
    sameRows(await slots(b.pool), await slots(a.pool), 'energy_slots_15m');
    // Teslamate bleibt Einzelzeile, eigene Live-Werte stehen nicht mehr einzeln da.
    const rawB = (await b.pool.query("SELECT source, count(*)::int AS n FROM timeseries_samples GROUP BY 1 ORDER BY 1")).rows;
    assert.deepEqual(rawB, [{ source: 'teslamate', n: 24 }]);
    // Lesesicht: Σ Wert·Auflösung je Reihe wie aus den Einzelzeilen.
    const energy = async (pool) => (await pool.query(`SELECT series_key, sum(value_num * weight_s) AS e, count(*) > 0 AS any
      FROM ${ALL_FINE_SAMPLES_SQL} AS timeseries_samples WHERE quality <> 'invalid' AND resolution_seconds < 900 AND value_num IS NOT NULL
      GROUP BY 1 ORDER BY 1`)).rows;
    sameRows(await energy(b.pool), await energy(a.pool), 'Energie über ALL_FINE_SAMPLES_SQL');
    // Pakete: alle 5-s-Werte verlustfrei.
    const packs = (await b.pool.query('SELECT data, rows FROM telemetry_raw_packs ORDER BY bucket_start, id')).rows;
    const unpacked = packs.flatMap((p) => unpackRows(p.data));
    assert.equal(unpacked.length, samples.filter(isLivePollRow).length);
    assert.equal(packs.reduce((n, p) => n + p.rows, 0), unpacked.length);
    const key = (r) => `${r.seriesKey}|${r.ts}|${r.quality}|${r.value ?? ''}|${r.valueText ?? ''}`;
    assert.deepEqual(unpacked.map(key).sort(), samples.filter(isLivePollRow).map(key).sort());
  });

  it('Wiederholung mit derselben Kennung ändert nichts (Fehler nach dem COMMIT)', async () => {
    const from = BASE - 6 * H;
    const to = from + H;
    const batches = batchesLikeBuffer(makeSamples(from, to), from, to);
    const b = await newWay(batches);
    const before1m = await tierRows(b.pool, 'timeseries_samples_1m');
    const beforeSlots = await slots(b.pool);
    const r = await b.store.writeSamples(batches[3].rows, { batchId: batches[3].id, pack: batches[3].pack });
    assert.equal(r.written, false);
    assert.deepEqual(await tierRows(b.pool, 'timeseries_samples_1m'), before1m);
    assert.deepEqual(await slots(b.pool), beforeSlots);
  });

  it('Wechsel mitten im Betrieb: alte Einzelzeilen davor, Minutenwerte danach — Viertelstunden wie ganz alt', async () => {
    const from = BASE - 10 * H;
    const to = from + H;
    const samples = makeSamples(from, to);
    const batches = batchesLikeBuffer(samples, from, to);
    const a = await oldWay(samples, batches);
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const switchAt = from + 22 * MIN; // mitten in der zweiten Viertelstunde
    const before = batches.map((x) => ({ ...x, rows: x.rows.filter((r) => Date.parse(r.ts) < switchAt) })).filter((x) => x.rows.length);
    for (const x of before) await store.writeSamples(x.rows);
    const after = batchesLikeBuffer(samples.filter((r) => Date.parse(r.ts) >= switchAt), switchAt, to);
    for (const x of after) await store.writeSamples(x.rows, { batchId: x.id, pack: x.pack });
    await runAll(pool);
    sameRows(await tierRows(pool, 'timeseries_samples_15m'), await tierRows(a.pool, 'timeseries_samples_15m'), '15 min nach Wechsel');
    sameRows(await slots(pool), await slots(a.pool), 'Slots nach Wechsel');
    const energy = async (p) => (await p.query(`SELECT series_key, sum(value_num * weight_s) AS e
      FROM ${ALL_FINE_SAMPLES_SQL} AS timeseries_samples WHERE quality <> 'invalid' AND resolution_seconds < 900 AND value_num IS NOT NULL
      GROUP BY 1 ORDER BY 1`)).rows;
    sameRows(await energy(pool), await energy(a.pool), 'Energie über ALL_FINE_SAMPLES_SQL nach Wechsel');
  });

  it('Nachzügler hinter dem Zeiger (Paket nach Datenbank-Ausfall): Viertelstunde wird neu verdichtet', async () => {
    const from = BASE - 14 * H;
    const to = from + H;
    const samples = makeSamples(from, to);
    const batches = batchesLikeBuffer(samples, from, to);
    const a = await oldWay(samples, batches);
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const late = batches[5];
    for (const x of batches) if (x !== late) await store.writeSamples(x.rows, { batchId: x.id, pack: x.pack });
    await runAll(pool);
    await store.writeSamples(late.rows, { batchId: late.id, pack: late.pack });
    await runAll(pool);
    sameRows(await tierRows(pool, 'timeseries_samples_15m'), await tierRows(a.pool, 'timeseries_samples_15m'), '15 min mit Nachzügler');
  });

  const fineEnergy = async (p) => (await p.query(`SELECT series_key, sum(value_num * weight_s) AS e, count(*)::int AS n
    FROM ${ALL_FINE_SAMPLES_SQL} AS timeseries_samples WHERE quality <> 'invalid' AND resolution_seconds < 900 AND value_num IS NOT NULL
    GROUP BY 1 ORDER BY 1`)).rows.map(({ n, ...r }) => r);

  it('Ab- und wieder Einschalten (liveMinutes = false, Rückweg): Viertelstunden und Lesesicht wie ganz alt', async () => {
    const from = BASE - 18 * H;
    const to = from + 90 * MIN;
    const samples = makeSamples(from, to);
    const a = await oldWay(samples, batchesLikeBuffer(samples, from, to));
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const inRange = (x, y) => samples.filter((r) => { const ms = Date.parse(r.ts); return ms >= x && ms < y; });
    const on1 = [from + 10 * MIN, from + 40 * MIN];
    const on2 = [from + 65 * MIN, to];
    for (const x of batchesLikeBuffer(inRange(from, on1[0]), from, on1[0])) await store.writeSamples(x.rows);
    for (const x of batchesLikeBuffer(inRange(...on1), ...on1)) await store.writeSamples(x.rows, { batchId: `an1-${x.id}`, pack: x.pack });
    for (const x of batchesLikeBuffer(inRange(on1[1], on2[0]), on1[1], on2[0])) await store.writeSamples(x.rows);
    for (const x of batchesLikeBuffer(inRange(...on2), ...on2)) await store.writeSamples(x.rows, { batchId: `an2-${x.id}`, pack: x.pack });
    await runAll(pool);
    sameRows(await tierRows(pool, 'timeseries_samples_15m'), await tierRows(a.pool, 'timeseries_samples_15m'), '15 min');
    sameRows(await slots(pool), await slots(a.pool), 'Slots');
    sameRows(await fineEnergy(pool), await fineEnergy(a.pool), 'Energie über ALL_FINE_SAMPLES_SQL');
  });

  it('Älteres Paket kommt nach einem jüngeren an (Wiederholung): zählt trotzdem überall', async () => {
    const from = BASE - 22 * H;
    const to = from + H;
    const samples = makeSamples(from, to);
    const batches = batchesLikeBuffer(samples, from, to);
    const a = await oldWay(samples, batches);
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    for (const x of [...batches.slice(1), batches[0]]) await store.writeSamples(x.rows, { batchId: x.id, pack: x.pack });
    await runAll(pool);
    sameRows(await tierRows(pool, 'timeseries_samples_15m'), await tierRows(a.pool, 'timeseries_samples_15m'), '15 min');
    sameRows(await fineEnergy(pool), await fineEnergy(a.pool), 'Energie über ALL_FINE_SAMPLES_SQL');
  });

  it('Speicherweg-Wirkungsgrad rechnet aus den Paketen wie aus den Einzelzeilen (echte 5-s-Abstände, veraltet bleibt veraltet)', async () => {
    const day = new Date(BASE - 30 * H).toISOString().slice(0, 10);
    const from = Date.parse(`${day}T10:00:00Z`);
    const to = from + 2 * H;
    const samples = makeSamples(from, to).map((r, i) => (r.seriesKey === 'battery_power_w' && i % 50 === 0 ? { ...r, meta: { stale: true } } : r));
    const batches = batchesLikeBuffer(samples, from, to);
    const a = await oldWay(samples, batches);
    const b = await newWay(batches);
    const run = async (p) => {
      const packed = await packedColumnsForDay(p, day, STORAGE_SERIES_KEYS, 'Europe/Berlin');
      return (await p.query(STORAGE_EFFICIENCY_SQL, [day, 'Europe/Berlin', STORAGE_SERIES_KEYS, STORAGE_MIN_BATTERY_W, STORAGE_MAX_GAP_SECONDS,
        packed.keys, packed.ts, packed.values, packed.stale])).rows;
    };
    const ra = await run(a.pool);
    const rb = await run(b.pool);
    assert.ok(Number(ra[0].samples) > 100, `Auswertung nicht leer (${ra[0].samples})`);
    sameRows(rb, ra, 'Speicherweg');
  });

  it('Zähler zeigen den letzten Wert der Minute, Werte mit 15 min Auflösung bleiben Einzelzeilen', async () => {
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const t = BASE - 26 * H;
    const row = (k, ms, v, extra = {}) => ({ seriesKey: k, scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: 5, value: v, unit: 'W', ...extra });
    const rows = [
      row('battery_grid_share_wh', t, 1000, { unit: 'Wh' }), row('battery_grid_share_wh', t + 30_000, 1100, { unit: 'Wh' }),
      row('grid_import_w', t, 100), row('grid_import_w', t + 30_000, 300),
      row('grid_import_w', t + 2 * MIN, 500, { resolutionSeconds: 900 }),
    ];
    const r = await store.writeSamples(rows, { batchId: 'zaehler-1', pack: rows.slice(0, 4) });
    assert.equal(r.written, true);
    const read = async (k) => (await pool.query(`SELECT ts_utc, value_num, resolution_seconds FROM ${ALL_FINE_SAMPLES_SQL} AS timeseries_samples
      WHERE series_key = $1 ORDER BY ts_utc`, [k])).rows.map((x) => [x.ts_utc.toISOString(), Number(x.value_num), x.resolution_seconds]);
    assert.deepEqual(await read('battery_grid_share_wh'), [[at(t), 1100, 10]], 'Zähler: letzter Wert');
    assert.deepEqual(await read('grid_import_w'), [[at(t), 200, 10], [at(t + 2 * MIN), 500, 900]], 'Leistung: Mittel; 900 s als Einzelzeile');
    const raw = (await pool.query("SELECT count(*)::int AS n FROM timeseries_samples WHERE resolution_seconds = 900")).rows[0].n;
    assert.equal(raw, 1);
  });

  it('Verlauf in Eimern: Mittel gewichtet je Probe wie aus den Einzelzeilen (auch angebrochene Minuten)', async () => {
    const from = BASE - 30 * H;
    const to = from + 2 * H;
    const samples = makeSamples(from, to);
    const batches = batchesLikeBuffer(samples, from, to);
    const a = await oldWay(samples, batches);
    const b = await newWay(batches);
    for (const bucketInterval of ['5 minutes', '15 minutes', '1 hour']) {
      const q = { seriesKeys: ['battery_soc_pct', 'grid_import_w', 'load_power_w'], start: at(from), end: at(to), bucketInterval };
      const norm = (rows) => rows.map((r) => ({ ...r, ts: new Date(r.ts ?? r.bucket_ts ?? r.time).toISOString() }));
      sameRows(norm(await b.store.queryBucketedSeries(q)), norm(await a.store.queryBucketedSeries(q)), `Eimer ${bucketInterval}`);
    }
  });

  it('Lizenz-Spitze: eine kurze PV-Spitze hebt den Wert nicht, mit Paketen wie aus den Einzelzeilen', async () => {
    const rowsFor = (dayAgo) => {
      const start = floorQuarterMs(Date.now() - dayAgo * 86_400_000 - 2 * H);
      const out = [];
      for (let s = 0; s < 1800; s += 5) {
        const spike = s >= 600 && s < 660;     // 60 s Spitze über zwei Minuten verteilt
        out.push({ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(start + s * 1000 + 30_000),
          resolutionSeconds: 5, value: spike ? 50000 : 30000, unit: 'W' });
      }
      return { start, rows: out };
    };
    const a = await freshDb();
    const b = await freshDb();
    const sa = createTelemetryStorePg(a);
    const sb = createTelemetryStorePg(b);
    for (let d = 1; d <= 6; d++) {
      const { start, rows } = rowsFor(d);
      const batches = batchesLikeBuffer(rows, start, start + 31 * MIN);
      for (const x of batches) if (x.rows.length) await sa.writeSamples(x.rows);
      for (const x of batches) await sb.writeSamples(x.rows, { batchId: `pv-${d}-${x.id}`, pack: x.pack });
    }
    const pa = await sa.getRecentPvPeakW({ days: 14, minDays: 5 });
    const pb = await sb.getRecentPvPeakW({ days: 14, minDays: 5 });
    assert.equal(pa.peakW, 30000);
    assert.equal(pb.peakW, 30000, 'aus den Paketen');
    assert.equal(pb.dayCount, 6);
    // Ohne Pakete (älter als 7 Tage): Minimum je Minute, ebenfalls ohne die Spitze.
    await b.query('DELETE FROM telemetry_raw_packs');
    const pc = await sb.getRecentPvPeakW({ days: 14, minDays: 5 });
    assert.equal(pc.peakW, 30000, 'aus den Minutenwerten');
    // Angebrochene Minute (Neustart) mit einer einzigen 60-kW-Probe vor drei vollen Minuten: zählt nicht.
    for (let d = 1; d <= 6; d++) {
      const s0 = floorQuarterMs(Date.now() - d * 86_400_000 - 5 * H) + 55_000;
      const rows = [{ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(s0), resolutionSeconds: 5, value: 60000, unit: 'W' }];
      for (let s = 5; s < 185; s += 5) rows.push({ ...rows[0], ts: at(s0 + s * 1000), value: 30000 });
      await sb.writeSamples(rows, { batchId: `pv-neustart-${d}`, pack: null });
    }
    const pd = await sb.getRecentPvPeakW({ days: 14, minDays: 5 });
    assert.equal(pd.peakW, 30000, 'angebrochene Minute zählt nicht');
    // Fenster über den Wechsel: eine Minute Einzelzeilen mit 60 kW, danach vier volle Minuten mit 30 kW (ohne Pakete).
    const c = await freshDb();
    const sc = createTelemetryStorePg(c);
    for (let d = 1; d <= 6; d++) {
      const s0 = floorQuarterMs(Date.now() - d * 86_400_000 - 7 * H);
      const mk = (ms, v) => ({ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: 5, value: v, unit: 'W' });
      await sc.writeSamples(Array.from({ length: 12 }, (_, k) => mk(s0 + k * 5000, 60000)));
      await sc.writeSamples(Array.from({ length: 48 }, (_, k) => mk(s0 + MIN + k * 5000, 30000)), { batchId: `pv-wechsel-${d}`, pack: null });
    }
    const pe = await sc.getRecentPvPeakW({ days: 14, minDays: 5 });
    assert.equal(pe.peakW, 30000, 'Minuten wie ihre Proben gewichtet');
    // Absturz: Minutenwerte der ersten Minuten stehen, ihr Paket fehlt; nach dem Neustart ein Teilpaket für den Rest.
    const e = await freshDb();
    const se = createTelemetryStorePg(e);
    for (let d = 1; d <= 6; d++) {
      const s0 = floorQuarterMs(Date.now() - d * 86_400_000 - 9 * H);
      const mk = (ms, v) => ({ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: 5, value: v, unit: 'W' });
      // Absturz mitten im 5-min-Fenster: Minuten 0–2 nur als Minutenwerte, Minuten 3–4 im Teilpaket mit 55 s Spitze.
      const vorher = Array.from({ length: 36 }, (_, k) => mk(s0 + k * 5000, 30000));
      const nachher = Array.from({ length: 24 }, (_, k) => mk(s0 + 3 * MIN + k * 5000, k < 11 ? 60000 : 30000));
      await se.writeSamples(vorher, { batchId: `absturz-a-${d}`, pack: null });
      await se.writeSamples(nachher, { batchId: `absturz-b-${d}`, pack: nachher });
    }
    const pf = await se.getRecentPvPeakW({ days: 14, minDays: 5 });
    assert.equal(pf.peakW, 30000, 'Minuten ohne Paket zählen weiter mit ihrem Minimum');
  });

  it('Unregelmäßige Abfrage: eine Minute mit 61 s Abdeckung verschluckt nicht die nächste, die Energie bleibt genau', async () => {
    const from = BASE - 34 * H;
    const rows = [];
    for (let k = 0; k < 24; k++) {  // je Minute 12 Proben, eine davon mit 6 s → 61 s
      rows.push({ seriesKey: 'grid_import_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(from + k * 5000),
        resolutionSeconds: k % 12 === 11 ? 6 : 5, value: 1000 + k, unit: 'W' });
    }
    const batches = batchesLikeBuffer(rows, from, from + 2 * MIN);
    const a = await oldWay(rows, batches);
    const b = await newWay(batches);
    const q = { seriesKeys: ['grid_import_w'], start: at(from), end: at(from + 2 * MIN), maxResolution: 900 };
    const rb = await b.store.querySeries(q);
    assert.deepEqual(rb.map((r) => new Date(r.ts).toISOString()), [at(from), at(from + MIN)], 'zwei Minuten');
    sameRows(await fineEnergy(b.pool), await fineEnergy(a.pool), 'Energie');
  });

  it('Eine grobe Einzelzeile nach einem Stillstand verdeckt nicht die feinen Werte derselben Minute', async () => {
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const t = BASE - 38 * H;
    const mk = (ms, v, res) => ({ seriesKey: 'grid_import_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: res, value: v, unit: 'W' });
    await store.writeSamples([mk(t, 900, 1200), mk(t + 5000, 100, 5), mk(t + 10_000, 300, 5)], { batchId: 'stillstand-1', pack: null });
    const rows = (await pool.query(`SELECT resolution_seconds, value_num FROM ${ALL_FINE_SAMPLES_SQL} AS timeseries_samples
      WHERE series_key = 'grid_import_w' ORDER BY resolution_seconds`)).rows.map((x) => [x.resolution_seconds, Number(x.value_num)]);
    assert.deepEqual(rows, [[10, 200], [1200, 900]]);
  });

  it('Halbe Viertelstunde noch den alten Weg: diese Werte kommen nicht noch einmal ins Paket', async () => {
    const pool = await freshDb();
    const store = createTelemetryStorePg(pool);
    const t = BASE - 42 * H;
    const mk = (ms, v) => ({ seriesKey: 'pv_total_w', scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: 5, value: v, unit: 'W' });
    const first = Array.from({ length: 60 }, (_, k) => mk(t + k * 5000, 30000));
    const second = Array.from({ length: 60 }, (_, k) => mk(t + 5 * MIN + k * 5000, 30000));
    await store.writeSamples(first, { batchId: 'mitte-1', pack: null, path: 'raw' });
    await store.writeSamples(second, { batchId: 'mitte-2', pack: [...first, ...second] });
    const packs = (await pool.query('SELECT data FROM telemetry_raw_packs')).rows.flatMap((r) => unpackRows(r.data));
    assert.equal(packs.length, 60, 'nur die Werte, die nicht schon einzeln da sind');
  });
});
