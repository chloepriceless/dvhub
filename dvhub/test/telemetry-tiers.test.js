// test/telemetry-tiers.test.js — Datenstufen 1 min / 15 min ohne Datenbank:
// Wertregel je Reihenart, Nachzügler-Markierung, Rückfall-Grenzen.
// Die SQL-Seite prüft test/telemetry-tiers-pg.test.js gegen echtes PostgreSQL
// und test/timescale-docker.test.js gegen TimescaleDB (Community/Apache).
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  tierValueKind, tierRowValue, markTierDirty, readTierFallback, tierAggregateSql, gapIntervals,
  aggregatedUntil, tierCoverage, createTelemetryTiers, TIER_DIRTY_MARK_AGE_MS, TIER_1M_TABLE, TIER_15M_TABLE,
} from '../services/telemetry-tiers.js';
import { createTelemetryStorePg } from '../telemetry-store-pg.js';

test('Wertregel: Energie-Einheiten und Zustände → letzter Wert, sonst Mittelwert (herstellerunabhängig)', () => {
  assert.equal(tierValueKind('grid_l1_w', 'W'), 'avg');
  assert.equal(tierValueKind('battery_soc_pct', '%'), 'avg');
  assert.equal(tierValueKind('grid_voltage_l1_v', 'V'), 'avg');
  assert.equal(tierValueKind('battery_grid_share_wh', 'Wh'), 'last');
  assert.equal(tierValueKind('irgendein_zaehler', 'kWh'), 'last');
  assert.equal(tierValueKind('vrm_kwh_Pc', 'KWH'), 'last');
  assert.equal(tierValueKind('ess_mode', ''), 'last');
  assert.equal(tierValueKind('tesla_charging_state', null), 'last');
  assert.equal(tierValueKind('tesla_since', null), 'last');
  // Wert, Rückfall auf den anderen, Textreihe ohne Zahl
  assert.equal(tierRowValue({ value_avg: 5.5, value_last: 11, unit: 'W' }, 'grid_l1_w'), 5.5);
  assert.equal(tierRowValue({ value_avg: 1100, value_last: 1179, unit: 'Wh' }, 'battery_grid_share_wh'), 1179);
  assert.equal(tierRowValue({ value_avg: null, value_last: 3, unit: 'W' }, 'x_w'), 3);
  assert.equal(tierRowValue({ value_avg: null, value_last: null, value_text: 'zuhause' }, 'tesla_geofence'), null);
});

test('Verdichtungs-SQL: Feinwerte < 900 s, ohne ungültige, Ersetzen nur mit mindestens so vielen Proben', () => {
  const sql = tierAggregateSql(TIER_1M_TABLE, 60);
  assert.match(sql, /resolution_seconds < 900/);
  assert.match(sql, /quality <> 'invalid'/);
  assert.match(sql, /date_bin\(interval '60 seconds'/);
  assert.match(sql, /WHERE EXCLUDED\.n >= t\.n/);
  assert.doesNotMatch(sql, /scope = ANY/);
  assert.match(tierAggregateSql(TIER_15M_TABLE, 900, { scopeFilter: true }), /scope = ANY\(\$3::text\[\]\)/);
});

function recorder({ failInsert = false } = {}) {
  const calls = [];
  return {
    calls,
    async query(sql, params) {
      calls.push({ sql: String(sql).trim().split(/\s+/).slice(0, 4).join(' '), params });
      if (failInsert && /INSERT INTO telemetry_tier_dirty/.test(sql)) { const e = new Error('relation does not exist'); e.code = '42P01'; throw e; }
      return { rows: [] };
    },
  };
}

test('markTierDirty: nur alte Feinwerte, frische Live-Werte kosten keine Abfrage', async () => {
  const now = Date.parse('2026-11-23T12:00:00Z');
  const c = recorder();
  const fresh = [{ ts: new Date(now - 60_000), resolutionSeconds: 5 }];
  assert.equal(await markTierDirty(c, fresh, now), 0);
  assert.equal(c.calls.length, 0, 'Live-Pfad: keine zusätzliche Abfrage');
  const coarse = [{ ts: new Date(now - 86400_000), resolutionSeconds: 900 }];
  assert.equal(await markTierDirty(c, coarse, now), 0, 'VRM/Preise (900 s) betreffen die Stufen nicht');
  assert.equal(c.calls.length, 0);
  const old = [{ ts: new Date(now - TIER_DIRTY_MARK_AGE_MS - 1000).toISOString(), resolutionSeconds: 5 }];
  assert.equal(await markTierDirty(c, old, now), 1);
  assert.deepEqual(c.calls.map((x) => x.sql.split(' ')[0]), ['SAVEPOINT', 'INSERT', 'RELEASE']);
});

test('markTierDirty: fehlt die Tabelle, bleibt die Schreib-Transaktion heil (ROLLBACK TO SAVEPOINT)', async () => {
  const c = recorder({ failInsert: true });
  await markTierDirty(c, [{ ts: '2026-01-01T00:00:00Z', resolutionSeconds: 5 }], Date.parse('2026-11-23T12:00:00Z'));
  assert.deepEqual(c.calls.map((x) => x.sql.split(' ').slice(0, 2).join(' ')), ['SAVEPOINT dvhub_tier_dirty', 'INSERT INTO', 'ROLLBACK TO']);
});

test('gapIntervals: nur ganze Raster-Eimer ohne Rohzeile, auch hinter einer einzelnen Rohprobe', () => {
  const H0 = Date.parse('2026-11-01T00:00:00Z');
  const M = 60_000;
  // Rohprobe bei 00:00:03 mitten in einer gelöschten Stunde: Lücke danach bleibt (Codex e6fed14e)
  assert.deepEqual(gapIntervals([H0 + 3000], H0, H0 + 60 * M, M), [[H0 + M, H0 + 60 * M]]);
  // vollständige Rohwerte: keine Lücke
  const dense = Array.from({ length: 720 }, (_, i) => H0 + i * 5000);
  assert.deepEqual(gapIntervals(dense, H0, H0 + 60 * M, M), []);
  // Anfang/Ende nicht auf dem Raster: Randeimer zählen nicht
  assert.deepEqual(gapIntervals([], H0 + 30_000, H0 + 3 * M + 10_000, M), [[H0 + M, H0 + 3 * M]]);
  // Lücke in der Mitte
  assert.deepEqual(gapIntervals([H0, H0 + 10 * M], H0, H0 + 11 * M, M), [[H0 + M, H0 + 10 * M]]);
  assert.deepEqual(gapIntervals([], H0, H0 + 30_000, M), [], 'kürzer als ein Eimer');
  // Stunden-Zeile belegt alle vier Viertelstunden (Codex d4f9ddc0)
  const Q = 15 * M;
  assert.deepEqual(gapIntervals([[H0, H0 + 4 * Q]], H0, H0 + 8 * Q, Q), [[H0 + 4 * Q, H0 + 8 * Q]]);
  assert.deepEqual(gapIntervals([[H0 + Q + 1000, H0 + Q + 6000]], H0, H0 + 3 * Q, Q), [[H0, H0 + Q], [H0 + 2 * Q, H0 + 3 * Q]]);
});

test('readTierFallback: Lücken je Reihe; wo Minutenwerte fehlen, 15-min-Werte', async () => {
  const calls = [];
  const H0 = Date.parse('2026-11-01T00:00:00Z');
  const db = {
    async query(sql, params) {
      calls.push({ table: /timeseries_samples_1m/.test(sql) ? '1m' : '15m', params });
      if (/timeseries_samples_1m/.test(sql)) {
        // Minutenwerte erst ab 00:30 (davor gelöscht)
        return { rows: Array.from({ length: 30 }, (_, i) => ({ series_key: 'a', b: new Date(H0 + (30 + i) * 60_000), value_avg: 1, unit: 'W' })) };
      }
      return { rows: [{ series_key: 'a', b: new Date(H0), value_avg: 2, unit: 'W' },
        { series_key: 'fremd', b: new Date(H0), value_avg: 9 }] };
    },
  };
  const out = await readTierFallback(db, {
    keys: ['a'], rawTimesByKey: new Map([['a', [H0 + 60 * 60_000 + 7000]]]),
    startMs: H0, endMs: H0 + 2 * 3600_000, bucketSec: 60, resLimit: 61,
  });
  assert.equal(calls[0].table, '1m');
  assert.deepEqual(calls[0].params.slice(0, 3), [['a', 'a'],
    ['2026-11-01T00:00:00.000Z', '2026-11-01T01:01:00.000Z'],
    ['2026-11-01T01:00:00.000Z', '2026-11-01T02:00:00.000Z']], 'Lücke vor und hinter dem Rohwert-Eimer');
  assert.equal(calls[0].params[5], 60);
  assert.equal(calls[0].params[6], 61, 'gleicher Auflösungsfilter wie roh');
  assert.equal(calls[1].table, '15m');
  assert.deepEqual(calls[1].params.slice(1, 3).map((x) => x[0]), ['2026-11-01T00:00:00.000Z', '2026-11-01T00:30:00.000Z'], '15-min-Werte nur vor der ersten Minute');
  assert.equal(calls[1].params[5], 900);
  assert.equal(out.filter((r) => r.tier === '15m').length, 1, 'fremde Reihe verworfen');
  assert.equal(out.filter((r) => r.tier === '1m').length, 30);
});

test('readTierFallback: ab 15-min-Raster nur die 15-min-Stufe; ohne Lücke keine Abfrage', async () => {
  const calls = [];
  const H0 = Date.parse('2026-11-01T00:00:00Z');
  const db = { async query(sql, params) { calls.push({ sql, params }); return { rows: [] }; } };
  await readTierFallback(db, { keys: ['a'], rawTimesByKey: new Map([['a', [H0 + 6 * 3600_000]]]), startMs: H0, endMs: H0 + 86400_000, bucketSec: 900 });
  assert.equal(calls.length, 1);
  assert.match(calls[0].sql, /timeseries_samples_15m/);
  calls.length = 0;
  const quarters = Array.from({ length: 96 }, (_, i) => H0 + i * 900_000);
  await readTierFallback(db, { keys: ['a'], rawTimesByKey: new Map([['a', quarters]]), startMs: H0, endMs: H0 + 86400_000, bucketSec: 900 });
  assert.equal(calls.length, 0, 'jeder Eimer hat einen Rohwert');
});

test('Verdichter: scope-Liste wird erst UNTER der Zustandssperre gelesen (Codex e6fed14e)', async () => {
  const order = [];
  const client = {
    async query(sql) {
      const t = String(sql);
      if (/FOR UPDATE SKIP LOCKED/.test(t)) { order.push('lock'); return { rows: [{ done_until: new Date('2026-11-20T00:00:00Z') }] }; }
      if (/WITH RECURSIVE s/.test(t)) { order.push('scopes'); return { rows: [{ scope: 'live' }] }; }
      if (/telemetry_tier_dirty ORDER BY/.test(t)) return { rows: [] };
      if (/INSERT INTO timeseries_samples_1m/.test(t)) return { rowCount: 5, rows: [] };
      return { rows: [], rowCount: 0 };
    },
    release() {},
  };
  const db = {
    async connect() { return client; },
    async query(sql) {
      if (/pg_extension/.test(sql)) return { rows: [] };          // ohne TimescaleDB
      if (/timescaledb_information/.test(sql)) throw new Error('keine TimescaleDB');
      if (/telemetry_tier_state s/.test(sql)) return { rows: [] };
      return { rows: [] };
    },
  };
  const tiers = createTelemetryTiers({ getDb: () => db, now: () => Date.parse('2026-11-20T03:00:00Z') });
  await tiers.runOnce({ budget: 0 });
  assert.deepEqual(order.slice(0, 2), ['lock', 'scopes']);
});

test('aggregatedUntil: min(Zeiger, ältester Nachzügler); ohne Tabelle null', async () => {
  const db = (row) => ({ async query() { return { rows: row ? [row] : [] }; } });
  assert.equal(await aggregatedUntil(db({ done_until: new Date('2026-11-23T10:00:00Z'), dirty_from: null, dirty_n: 0 })), '2026-11-23T10:00:00.000Z');
  assert.equal(await aggregatedUntil(db({ done_until: new Date('2026-11-23T10:00:00Z'), dirty_from: new Date('2026-11-20T08:15:00Z'), dirty_n: 2 })), '2026-11-20T08:15:00.000Z');
  assert.equal(await aggregatedUntil(db({ done_until: null, dirty_from: null, dirty_n: 0 })), null, 'noch kein Lauf');
  assert.equal(await aggregatedUntil(db(null)), null);
  const missing = { async query() { const e = new Error('relation "telemetry_tier_state" does not exist'); e.code = '42P01'; throw e; } };
  assert.deepEqual(await tierCoverage(missing), { available: false, cursor: null, dirtyFrom: null, dirtyCount: 0, startedFrom: null, until: null, updatedAt: null });
  await assert.rejects(tierCoverage({ async query() { throw new Error('Verbindung weg'); } }), /Verbindung weg/);
});

test('Store-Rückfall: fehlt die Stufen-Tabelle, bleibt die Roh-Antwort und es wird 10 min nicht erneut gefragt', async () => {
  let tierQueries = 0;
  const pool = {
    async query(sql) {
      if (/timeseries_samples_1m|timeseries_samples_15m/.test(sql)) { tierQueries += 1; const e = new Error('fehlt'); e.code = '42P01'; throw e; }
      return { rows: [{ series_key: 'a', ts_utc: new Date('2026-11-01T06:00:00Z'), resolution_seconds: 5, value_num: 3, unit: 'W' }] };
    },
  };
  const store = createTelemetryStorePg(pool);
  const q = { seriesKeys: ['a'], start: '2026-11-01T00:00:00Z', end: '2026-11-01T12:00:00Z', maxResolution: 900 };
  const r1 = await store.querySeries(q);
  assert.deepEqual(r1.map((r) => r.value), [3]);
  assert.equal(tierQueries, 1);
  await store.querySeries(q);
  assert.equal(tierQueries, 1, 'gemerkt: Tabelle fehlt');
});

// Codex 2fe0149f: TeslaMate schreibt ohne Einheit — Ladezähler und Ja/Nein-Zustände als letzter Wert.
test('tierValueKind: tesla_charge_energy_added und tesla_plugged_in ohne Einheit → letzter Wert', () => {
  assert.equal(tierValueKind('tesla_charge_energy_added', null), 'last');
  assert.equal(tierValueKind('tesla_plugged_in', null), 'last');
  assert.equal(tierValueKind('tesla_charger_power', null), 'avg');
});

// Codex 2fe0149f: gescheiterte Einrichtung (Sperr-Timeout) wird wiederholt — höchstens stündlich.
test('ensureTierStorage: Fehler wird nach einer Stunde erneut versucht', async () => {
  let t = Date.parse('2026-11-24T03:00:00Z'); let fail = true; let creates = 0;
  const db = {
    async connect() { return { query: (sql) => db.query(sql), release() {} }; },
    async query(sql) {
      if (/pg_extension/.test(sql)) return { rows: [{}] };
      if (/timescaledb\.license/.test(sql)) return { rows: [{ lic: 'apache' }] };
      if (/timescaledb_information\.hypertables/.test(sql)) return { rows: [] };
      if (/create_hypertable/.test(sql)) { creates += 1; if (fail) { const e = new Error('lock timeout'); e.code = '55P03'; throw e; } return { rows: [] }; }
      if (/telemetry_tier_state/.test(sql)) return { rows: [] };
      return { rows: [] };
    },
  };
  const tiers = createTelemetryTiers({ getDb: () => db, now: () => t });
  await tiers.runOnce({ budget: 0 });
  const first = creates;
  assert.ok(first > 0);
  t += 10 * 60_000; await tiers.runOnce({ budget: 0 });
  assert.equal(creates, first, 'nicht in jedem Lauf');
  fail = false; t += 60 * 60_000; await tiers.runOnce({ budget: 0 });
  assert.ok(creates > first, 'nach einer Stunde erneut');
  const after = creates;
  t += 2 * 60 * 60_000; await tiers.runOnce({ budget: 0 });
  assert.equal(creates, after, 'gelungen → nicht mehr');
});

// Codex 2fe0149f: später Rohwert mittendrin darf den Endwert aus den Stufen nicht verdrängen.
test('getSeriesBoundaryValues: spätere Stufen-Werte nach dem letzten Rohwert gewinnen', async () => {
  const start = '2026-11-01T00:00:00.000Z'; const end = '2026-11-02T00:00:00.000Z';
  const seen = [];
  const pool = {
    async query(sql, p) {
      if (/timeseries_samples_1m|timeseries_samples_15m/.test(sql)) {
        seen.push(p);
        return { rows: [{ v: Date.parse(p[1]) > Date.parse('2026-11-01T12:00:00Z') ? 80 : 50, b: '2026-11-01T23:45:00Z' }] };
      }
      // Rohwerte: Anfang und Ende getrennt (05.12.)
      return /ORDER BY ts_utc ASC/.test(sql)
        ? { rows: [{ value_num: 20, ts_utc: '2026-11-01T00:00:05Z' }] }
        : { rows: [{ value_num: 50, ts_utc: '2026-11-01T12:00:00Z' }] };
    },
  };
  const out = await createTelemetryStorePg(pool).getSeriesBoundaryValues({ seriesKey: 'battery_soc_pct', start, end });
  assert.deepEqual(out, { startValue: 20, endValue: 80 });
  assert.equal(seen.length, 1, 'nur das Ende aus den Stufen');
  assert.ok(Date.parse(seen[0][1]) > Date.parse('2026-11-01T12:00:00Z'), 'nach dem letzten Rohwert gesucht');
});

// E2E „kleine Platte“ (24.11.): ohne Hypertable nach dem DELETE ein VACUUM (Platz wieder nutzbar).
import { pruneOneMinuteTier as prune1m } from '../services/telemetry-tiers.js';
test('pruneOneMinuteTier ohne TimescaleDB: VACUUM (ANALYZE) nach dem Löschen, ohne Löschen keins', async () => {
  for (const n of [5000, 0]) {
    const calls = []; let left = n;
    const db = { async query(sql) {
      calls.push(sql.replace(/\s+/g, ' ').trim());
      if (/telemetry_tier_state s/.test(sql)) return { rows: [{ done_until: new Date('2026-11-24T00:00:00Z'), dirty_from: null, dirty_n: 0 }] };
      if (/timescaledb_information/.test(sql)) throw new Error('keine TimescaleDB');
      if (/^DELETE FROM timeseries_samples_1m/.test(sql.trim())) { const k = left; left = 0; return { rowCount: k }; }
      return { rows: [] };
    } };
    const r = await prune1m(db, { olderThan: '2026-06-01T00:00:00Z' });
    assert.equal(r.deletedRows, n);
    assert.equal(calls.includes('VACUUM (ANALYZE) timeseries_samples_1m'), n > 0, `n=${n}`);
  }
});

// E2E „kleine Platte“ S4: bei „kritisch“ ruht die Rückfüllung (sie schriebe den letzten Platz voll).
test('Rückfüllung ruht, solange isPaused() gilt', async () => {
  let paused = true; let queries = 0;
  const db = { async connect() { return db; }, release() {}, async query() { queries += 1; return { rows: [] }; } };
  const tiers = createTelemetryTiers({ getDb: () => db, isPaused: () => paused, now: () => Date.parse('2026-11-24T03:00:00Z') });
  await tiers.runOnce({ budget: 0 });
  assert.equal(queries, 0);
  paused = false;
  await tiers.runOnce({ budget: 0 });
  assert.ok(queries > 0);
});

// Codex ee43127e (P2): Notfall-Verdichten richtet erst die Stufen-Speicher ein.
test('aggregateRange richtet vorher Hypertable/Kompression ein (auch bei pausierter Rückfüllung)', async () => {
  const calls = [];
  const client = { async query(sql) { calls.push(sql); return { rows: [], rowCount: 0 }; }, release() {} };
  const db = {
    async connect() { return client; },
    async query(sql) {
      calls.push(sql);
      if (/pg_extension/.test(sql)) return { rows: [{}] };
      if (/timescaledb\.license/.test(sql)) return { rows: [{ lic: 'timescale' }] };
      if (/timescaledb_information\.hypertables WHERE hypertable_name = \$1/.test(sql)) return { rows: [] };
      return { rows: [], rowCount: 0 };
    },
  };
  const tiers = createTelemetryTiers({ getDb: () => db, isPaused: () => true });
  await tiers.aggregateRange(Date.parse('2026-10-10T00:00:00Z'), Date.parse('2026-10-11T00:00:00Z'));
  const iCreate = calls.findIndex((s) => /create_hypertable/.test(s));
  const iAgg = calls.findIndex((s) => /INSERT INTO timeseries_samples_1m/.test(s));
  assert.ok(iCreate >= 0 && iAgg > iCreate, 'erst einrichten, dann verdichten');
});

// Integration 24.11. (Prod-Hinweis): die Rückfüllung schreibt alte Tage in frische, unkomprimierte Blöcke; die
// Kompressions-Regel läuft nur alle 12 h. Bei Prod-Dichte (~17 MB/Tag 1-min-Werte) und ein paar hundert Tagen
// Altbestand lägen sonst Gigabytes unkomprimiert auf der Platte. Der Lauf komprimiert darum selbst, was die Regel
// ohnehin komprimieren würde — aber nur Blöcke, die ganz vor dem Stand der Stufen und vor compress_after enden.
function tierCompressDb({ lic = 'timescale', doneUntil = '2026-06-01T00:00:00Z', chunks = {} } = {}) {
  const calls = [];
  const db = {
    calls,
    async connect() { return { query: (sql, p) => db.query(sql, p), release() {} }; },
    async query(sql, p) {
      calls.push({ sql, p });
      if (/pg_extension/.test(sql)) return { rows: [{}] };
      if (/timescaledb\.license/.test(sql)) return { rows: [{ lic }] };
      if (/SELECT compression_enabled AS c FROM timescaledb_information\.hypertables/.test(sql)) return { rows: [{ c: lic === 'timescale' }] };
      if (/timescaledb_information\.hypertables/.test(sql)) return { rows: [{}] };
      if (/timescaledb_information\.jobs/.test(sql)) return { rows: [{ after: 'x' }] };
      if (/FOR UPDATE SKIP LOCKED/.test(sql)) return { rows: [] };
      if (/FROM telemetry_tier_state s/.test(sql)) return { rows: [{ done_until: new Date(doneUntil), dirty_from: null, dirty_n: 0 }] };
      if (/FROM timescaledb_information\.chunks/.test(sql)) return { rows: (chunks[p?.[0]] || []).map((c) => ({ c })) };
      return { rows: [], rowCount: 0 };
    },
  };
  return db;
}

test('Rückfüllung komprimiert fertige alte Blöcke der Stufen selbst (nur vor Stufen-Stand und compress_after)', async () => {
  const now = Date.parse('2026-11-24T03:00:00Z');
  const db = tierCompressDb({ chunks: { [TIER_1M_TABLE]: ['_timescaledb_internal._hyper_4_1_chunk', '_timescaledb_internal._hyper_4_2_chunk'], [TIER_15M_TABLE]: ['_timescaledb_internal._hyper_5_9_chunk'] } });
  const tiers = createTelemetryTiers({ getDb: () => db, now: () => now });
  const r = await tiers.runOnce({ budget: 0 });
  const list = db.calls.filter((c) => /FROM timescaledb_information\.chunks/.test(c.sql));
  assert.equal(list.length, 2, 'je Stufe eine Liste');
  // Grenze = min(Stufen-Stand, jetzt − compress_after): Stand 01.06. liegt vor jetzt − 2 d bzw. − 7 d.
  for (const c of list) assert.equal(new Date(c.p[1]).toISOString(), '2026-06-01T00:00:00.000Z');
  assert.match(list[0].sql, /NOT is_compressed/);
  assert.match(list[0].sql, /range_end <= \$2/);
  const comp = db.calls.filter((c) => /compress_chunk/.test(c.sql)).map((c) => c.p[0]);
  assert.deepEqual(comp, ['_timescaledb_internal._hyper_4_1_chunk', '_timescaledb_internal._hyper_4_2_chunk', '_timescaledb_internal._hyper_5_9_chunk']);
  assert.equal(r.compressed, 3);
});

test('Rückfüllung: Grenze nie jünger als jetzt − compress_after; Apache/ohne Kompression: nichts komprimieren', async () => {
  const now = Date.parse('2026-11-24T03:00:00Z');
  const db = tierCompressDb({ doneUntil: '2026-11-24T02:00:00Z' });
  await createTelemetryTiers({ getDb: () => db, now: () => now }).runOnce({ budget: 0 });
  const cut = Object.fromEntries(db.calls.filter((c) => /FROM timescaledb_information\.chunks/.test(c.sql)).map((c) => [c.p[0], new Date(c.p[1]).toISOString()]));
  assert.equal(cut[TIER_1M_TABLE], '2026-11-22T03:00:00.000Z');
  assert.equal(cut[TIER_15M_TABLE], '2026-11-17T03:00:00.000Z');
  const apache = tierCompressDb({ lic: 'apache', chunks: { [TIER_1M_TABLE]: ['x'] } });
  await createTelemetryTiers({ getDb: () => apache, now: () => now }).runOnce({ budget: 0 });
  assert.equal(apache.calls.filter((c) => /compress_chunk|timescaledb_information\.chunks/.test(c.sql)).length, 0);
});

// Codex 96409836 (P2): das Komprimieren läuft nach dem Rückfüll-Budget — es braucht eigene Grenzen, sonst hält ein
// gesperrter Block oder eine langsame Platte den Lauf (running) fest und künftige Läufe fallen aus.
test('Stufen-Kompression: je Block statement_timeout und lock_timeout, eigenes Zeitbudget', async () => {
  let t = Date.parse('2026-11-24T03:00:00Z');
  const chunks = { [TIER_1M_TABLE]: ['a', 'b', 'c'], [TIER_15M_TABLE]: ['d'] };
  const db = tierCompressDb({ chunks });
  const orig = db.query;
  db.query = async (sql, p) => { const r = await orig(sql, p); if (/compress_chunk/.test(sql)) t += 40_000; return r; };
  const r = await createTelemetryTiers({ getDb: () => db, now: () => t }).runOnce({ budget: 0 });
  const sqls = db.calls.map((c) => c.sql);
  const first = sqls.findIndex((s) => /compress_chunk/.test(s));
  assert.ok(first > 0);
  const before = sqls.slice(0, first).reverse();
  assert.ok(before.findIndex((s) => /SET LOCAL statement_timeout/.test(s)) >= 0 && before.findIndex((s) => /SET LOCAL statement_timeout/.test(s)) < before.findIndex((s) => /FROM timescaledb_information\.chunks/.test(s)), 'statement_timeout im selben Block');
  assert.ok(sqls.slice(0, first).some((s) => /SET LOCAL lock_timeout/.test(s)), 'lock_timeout');
  // Budget 60 s: nach zwei Blöcken à 40 s ist Schluss.
  assert.equal(r.compressed, 2);
});

// 05.12. (.60: Jahres-Zusammenfassung 6–10 s): Anfangswert vergangener Fenster gemerkt, Stufen-Suche mit
// abschnittsfähiger Obergrenze; ein Schreibvorgang VOR dem gefundenen Wert verwirft ihn.
test('getSeriesBoundaryValues: Anfangswert gemerkt, Stufen-Suche mit bucket_ts < Ende, Schreiben davor verwirft', async () => {
  const start = '2026-01-01T00:00:00.000Z'; const end = '2027-01-01T00:00:00.000Z';
  const sqls = [];
  const pool = {
    async query(sql) {
      sqls.push(sql);
      if (/timeseries_samples_1m|timeseries_samples_15m/.test(sql)) return { rows: [] };
      if (/ORDER BY ts_utc ASC/.test(sql)) return { rows: [{ value_num: 22, ts_utc: '2026-03-26T00:00:00Z' }] };
      if (/ORDER BY ts_utc DESC/.test(sql)) return { rows: [{ value_num: 60, ts_utc: new Date(Date.now() - 30_000).toISOString() }] };
      return { rows: [], rowCount: 0 };
    },
  };
  const store = createTelemetryStorePg(pool);
  const a = await store.getSeriesBoundaryValues({ seriesKey: 'battery_soc_pct', start, end });
  assert.equal(a.startValue, 22);
  const tierAsc = sqls.find((q) => /timeseries_samples_1m/.test(q) && /ASC/.test(q));
  assert.match(tierAsc, /bucket_ts >= \$2 AND bucket_ts < \$3/);
  const n = sqls.filter((q) => /ORDER BY ts_utc ASC|ORDER BY bucket_ts ASC/.test(q)).length;
  await store.getSeriesBoundaryValues({ seriesKey: 'battery_soc_pct', start, end });
  assert.equal(sqls.filter((q) => /ORDER BY ts_utc ASC|ORDER BY bucket_ts ASC/.test(q)).length, n, 'Anfang aus dem Merkspeicher');
  store.noteHistoryRangeChanged('2026-02-01T00:00:00Z');
  await store.getSeriesBoundaryValues({ seriesKey: 'battery_soc_pct', start, end });
  assert.ok(sqls.filter((q) => /ORDER BY ts_utc ASC|ORDER BY bucket_ts ASC/.test(q)).length > n, 'nach Schreiben davor neu gesucht');
});

// Codex 48a360c0: Schreiben genau auf den Fundzeitpunkt verwirft; eine Suche während eines Schreibvorgangs
// in die Vergangenheit merkt nichts; viele Teilstücke verdrängen den Jahreswert nicht.
test('getSeriesBoundaryValues: Merkspeicher — gleicher Zeitpunkt, laufendes Schreiben, Teilstücke', async () => {
  const start = '2026-01-01T00:00:00.000Z'; const end = '2027-01-01T00:00:00.000Z';
  let asc = 0; let gate = null;
  const pool = {
    async query(sql) {
      if (/timeseries_samples_1m|timeseries_samples_15m/.test(sql)) return { rows: [] };
      if (/ORDER BY ts_utc ASC/.test(sql)) { asc += 1; if (gate) await gate; return { rows: [{ value_num: 22, ts_utc: '2026-03-26T00:00:00Z' }] }; }
      if (/ORDER BY ts_utc DESC/.test(sql)) return { rows: [{ value_num: 60, ts_utc: new Date(Date.now() - 30_000).toISOString() }] };
      return { rows: [], rowCount: 0 };
    },
  };
  const store = createTelemetryStorePg(pool);
  const call = (s = start, e = end) => store.getSeriesBoundaryValues({ seriesKey: 'battery_soc_pct', start: s, end: e });
  await call(); assert.equal(asc, 1);
  store.noteHistoryRangeChanged('2026-03-26T00:00:00Z'); // genau der Fundzeitpunkt
  await call(); assert.equal(asc, 2, 'gleicher Zeitpunkt verwirft');
  // Suche läuft, währenddessen ein Schreiben in die Vergangenheit: Ergebnis nicht merken.
  store.noteHistoryRangeChanged('2026-03-01T00:00:00Z');
  let release; gate = new Promise((r) => { release = r; });
  const p = call();
  await new Promise((r) => setImmediate(r));
  store.noteHistoryRangeChanged('2026-02-01T00:00:00Z');
  release(); await p; gate = null;
  await call(); assert.equal(asc, 4, 'während des Schreibens gefunden ⇒ nicht gemerkt');
  await call(); assert.equal(asc, 4, 'danach gemerkt');
  // 49 Teilstücke (Akku 2) verdrängen den Jahreswert nicht.
  for (let i = 0; i < 49; i += 1) {
    await call(new Date(Date.parse('2026-04-01T00:00:00Z') + i * 86_400_000).toISOString(), '2026-06-01T00:00:00.000Z');
  }
  const before = asc;
  await call(); assert.equal(asc, before, 'Jahreswert noch gemerkt');
});
