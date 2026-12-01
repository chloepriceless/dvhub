// test/storage-guard-pg.test.js — Platz-Wache gegen eine echte TimescaleDB, je
// Edition (Kundenfall 23.11.2026: Apache-Box lief voll, weil compress_chunk die
// Wache abbrach und sie weder löschte noch warnte).
//
// Läuft nur mit DVHUB_TEST_PG_URL (Community) bzw. DVHUB_TEST_PG_URL_APACHE
// (Apache), sonst übersprungen — CI hat keine Datenbank. Lokal z. B.:
//   docker run -d --rm -p 127.0.0.1:55442:5432 -e POSTGRES_PASSWORD=x timescale/timescaledb:2.30.2-pg17
//   docker run -d --rm -p 127.0.0.1:55441:5432 -e POSTGRES_PASSWORD=x timescale/timescaledb:2.30.2-pg17 -c timescaledb.license=apache
//   DVHUB_TEST_PG_URL=postgres://postgres:x@127.0.0.1:55442/postgres \
//   DVHUB_TEST_PG_URL_APACHE=postgres://postgres:x@127.0.0.1:55441/postgres node --test test/storage-guard-pg.test.js
// Jeder Lauf legt eine eigene Datenbank an und entfernt sie danach.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import pg from 'pg';

import { ensurePgSchema, runPendingMigrations } from '../telemetry-store-pg.js';
import { ensureTierStorage } from '../services/telemetry-tiers.js';
import { createStorageGuard, COMPRESSION_WARNING_ID } from '../services/storage-guard.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const SQL014 = fs.readFileSync(path.join(HERE, '..', 'db', 'migrations', '014-timescaledb.sql'), 'utf8');
const SQL027 = fs.readFileSync(path.join(HERE, '..', 'db', 'migrations', '027-telemetry-tiers.sql'), 'utf8');
const DAY = 86_400_000;

async function withFreshDb(url, fn) {
  const name = `sg_${process.pid}_${Math.random().toString(36).slice(2, 8)}`;
  const admin = new pg.Client({ connectionString: url });
  await admin.connect();
  await admin.query(`CREATE DATABASE ${name}`);
  const u = new URL(url); u.pathname = `/${name}`;
  const pool = new pg.Pool({ connectionString: u.toString(), max: 3 });
  try {
    return await fn(pool);
  } finally {
    await pool.end();
    await admin.query(`DROP DATABASE IF EXISTS ${name} WITH (FORCE)`);
    await admin.end();
  }
}

// Ein Live-Rohwert je Tag über 500 Tage, dazu Preise (live) und Altdaten (import).
async function seed(pool) {
  await ensurePgSchema(pool);
  await pool.query(SQL014);
  const now = Date.now();
  await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
    SELECT k, s, 'test', 'raw', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 day', 5, g
      FROM generate_series(0, 500) g,
           (VALUES ('pv_total_w', 'live'), ('price_eur_mwh', 'live'), ('pv_total_w', 'import')) v(k, s)`, [now]);
  // Datenstufen (Migration 027): bis vor 2 Tagen sind 1-min- und 15-min-Werte vollständig.
  await pool.query(SQL027);
  await ensureTierStorage(pool);
  await pool.query("UPDATE telemetry_tier_state SET done_until = to_timestamp($1::double precision / 1000), started_from = to_timestamp($2::double precision / 1000) WHERE id = 'tiers'",
    [Math.floor((now - 2 * DAY) / 900_000) * 900_000, now - 501 * DAY]);
  // 1-min-Werte: einer je Tag über 500 Tage.
  await pool.query(`INSERT INTO timeseries_samples_1m (series_key, scope, source, bucket_ts, n, res_min, value_avg)
    SELECT 'pv_total_w', 'live', 'test', date_trunc('minute', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 day'), 12, 5, g
      FROM generate_series(3, 500) g`, [now]);
}

const counts = async (pool, olderThanDays) => (await pool.query(`SELECT
    count(*) FILTER (WHERE scope = 'live' AND series_key = 'pv_total_w') AS live,
    count(*) FILTER (WHERE series_key LIKE 'price%') AS price,
    count(*) FILTER (WHERE scope = 'import') AS import
  FROM timeseries_samples WHERE ts_utc < now() - $1 * INTERVAL '1 day'`, [olderThanDays])).rows[0];

// 3 % frei → Stufe „kritisch“ (Notfall-Löschen; seit Schritt 3 erst dort).
const stat3 = () => ({ blocks: 1000, bsize: 1048576 * 3, bavail: 30 });

for (const [edition, url] of [['apache', process.env.DVHUB_TEST_PG_URL_APACHE], ['timescale', process.env.DVHUB_TEST_PG_URL]]) {
  test(`echte TimescaleDB (${edition}), kritisch wenig Platz: Hinweise stehen, alte Live-Rohwerte weg, Preise/Altdaten bleiben`,
    { skip: url ? false : `DVHUB_TEST_PG_URL${edition === 'apache' ? '_APACHE' : ''} nicht gesetzt` }, async () => {
      await withFreshDb(url, async (pool) => {
        const lic = (await pool.query("SELECT current_setting('timescaledb.license', true) AS l")).rows[0].l;
        assert.equal(lic, edition, 'richtige Instanz');
        await seed(pool);
        const before = await counts(pool, 366);
        assert.ok(Number(before.live) > 100);
        const warn = {}; const logs = [];
        const r = await createStorageGuard({
          getDb: () => pool, statfs: stat3,
          setWarning: (id, m, s) => { warn[id] = { m, s }; },
          pushLog: (e, d) => logs.push({ e, d }),
        }).check();
        assert.equal(r.level, 'kritisch');
        const comp = r.actions.find((a) => a.action === 'compress');
        const drop = r.actions.find((a) => a.action === 'drop_raw');
        assert.ok(drop && !drop.error, JSON.stringify(r.actions));
        assert.equal(drop.keepDays, 365);
        // drop_chunks arbeitet blockweise (014: 7-Tage-Blöcke) — jenseits der Blockgrenze ist alles weg.
        assert.equal(Number((await counts(pool, 365 + 7)).live), 0, 'Live-Rohwerte älter als 365 Tage entfernt');
        const after = await counts(pool, 366);
        assert.ok(Number(after.live) < 7, `höchstens der Block über der Grenze bleibt: ${after.live}`);
        assert.equal(after.price, before.price, 'Preise bleiben');
        assert.equal(after.import, before.import, 'Altdaten bleiben');
        assert.match(warn.storage.m, /Speicher kritisch/);
        if (edition === 'apache') {
          assert.equal(comp, undefined, 'kein compress_chunk unter Apache');
          assert.equal(warn[COMPRESSION_WARNING_ID].s, 'error');
          assert.match(warn[COMPRESSION_WARNING_ID].m, /Datenbank ohne Kompression: TimescaleDB läuft in der Apache-Edition/);
          assert.ok(logs.some((l) => l.e === 'storage_compression_failed'));
          assert.ok(Number.isFinite(r.db.samplesMb), 'hypertable_size geht auch unter Apache');
          assert.ok(Number.isFinite(r.db.tables.timeseries_samples_1m), JSON.stringify(r.db.tables));
          assert.equal(r.db.chunks, null);
        } else {
          assert.ok(comp && !comp.error && comp.chunks > 0, JSON.stringify(comp));
          assert.equal(warn[COMPRESSION_WARNING_ID]?.m ?? null, null, 'Community mit Kompression: kein Hinweis');
          assert.equal(r.compression.ok, true);
          // Karte „Speicher“: Aufteilung aus echten TimescaleDB-Funktionen.
          assert.ok(Number.isFinite(r.db.samplesMb), JSON.stringify(r.db));
          assert.ok(r.db.chunks > 0 && r.db.compressedChunks > 0, JSON.stringify(r.db));
          assert.ok('energy_slots_15m' in r.db.tables);
          assert.ok(Number.isFinite(r.db.tables.timeseries_samples_1m) && Number.isFinite(r.db.tables.timeseries_samples_15m), JSON.stringify(r.db.tables));
        }
      });
    });
}

test('echte TimescaleDB (timescale): pausierter Kompressions-Job → Hinweis „pausiert“ (Codex 949b20f2)',
  { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
    await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
      await seed(pool);
      const warn = {};
      const g = createStorageGuard({ getDb: () => pool, setWarning: (id, m) => { warn[id] = m; } });
      await g.checkCompression();
      assert.equal(warn[COMPRESSION_WARNING_ID] ?? null, null, 'Regel aus 014 eingeplant');
      await pool.query(`SELECT alter_job(job_id, scheduled => false) FROM timescaledb_information.jobs
        WHERE proc_name = 'policy_compression' AND hypertable_name = 'timeseries_samples'`);
      await g.checkCompression();
      assert.match(warn[COMPRESSION_WARNING_ID], /nicht eingerichtet oder pausiert/);
    });
  });

for (const [edition, url] of [['apache', process.env.DVHUB_TEST_PG_URL_APACHE], ['timescale', process.env.DVHUB_TEST_PG_URL]]) {
  test(`echte TimescaleDB (${edition}): Profil „winzig“ entfernt 5-s-Rohwerte älter als 30 Tage, Preise/Altdaten bleiben`,
    { skip: url ? false : 'DB-URL nicht gesetzt' }, async () => {
      await withFreshDb(url, async (pool) => {
        await seed(pool);
        const before = await counts(pool, 31 + 7);
        const g = createStorageGuard({ getDb: () => pool, statfs: () => ({ blocks: 100000, bsize: 1048576, bavail: 90000 }),
          initialProfile: 'winzig', profileIo: { writeFile() {}, rename() {} } });
        g.chooseProfile('winzig');   // stößt selbst einen Lauf an
        for (let i = 0; i < 400 && !g.status()?.actions; i++) await new Promise((res) => setTimeout(res, 10));
        const r = g.status();
        const ret = r.actions.find((a) => a.action === 'retain_raw');
        assert.ok(ret && !ret.error, JSON.stringify(r.actions));
        const after = await counts(pool, 31 + 7);
        assert.equal(Number(after.live), 0, 'Live-Rohwerte jenseits 30 Tage + Block weg');
        assert.equal(after.price, before.price);
        assert.equal(after.import, before.import);
        // Nie jünger als der verdichtete Stand (Datenstufen: vor 2 Tagen).
        assert.ok(Number((await counts(pool, 3)).live) > 20, 'jüngere Rohwerte bleiben');
      });
    });
}

test('echte TimescaleDB (timescale): tuneTimescale mit Profil „klein“ — 12-h-Blöcke, Kompression nach 12 h, Lauf alle 2 h',
  { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
    const { tuneTimescale } = await import('../services/db-tuning.js');
    const { PROFILES } = await import('../services/storage-profile.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
      await seed(pool);
      const q = (s, p) => pool.query(s, p);
      const r = await tuneTimescale(q, PROFILES.klein);
      assert.deepEqual(r.changed.sort(), ['auto_sparse_indexes', 'chunk_interval', 'compress_after', 'compress_schedule']);
      const again = await tuneTimescale(q, PROFILES.klein);
      assert.deepEqual(again.changed, [], 'idempotent');
      const j = (await pool.query(`SELECT extract(epoch FROM schedule_interval)::bigint AS s, (config->>'compress_after')::interval AS a
        FROM timescaledb_information.jobs WHERE proc_name = 'policy_compression' AND hypertable_name = 'timeseries_samples'`)).rows[0];
      assert.equal(Number(j.s), 7200);
      const d = (await pool.query(`SELECT extract(epoch FROM time_interval)::bigint AS s FROM timescaledb_information.dimensions
        WHERE hypertable_name = 'timeseries_samples'`)).rows[0];
      assert.equal(Number(d.s), 43200);
      const back = await tuneTimescale(q, PROFILES.gross);
      assert.ok(back.changed.includes('compress_after') && back.changed.includes('chunk_interval'));
    });
  });

for (const [edition, url] of [['apache', process.env.DVHUB_TEST_PG_URL_APACHE], ['timescale', process.env.DVHUB_TEST_PG_URL]]) {
  test(`echte TimescaleDB (${edition}): 1-min-Stufe nach Profil gekürzt (D1 a, E3 b)`,
    { skip: url ? false : 'DB-URL nicht gesetzt' }, async () => {
      await withFreshDb(url, async (pool) => {
        await seed(pool);
        const g = createStorageGuard({ getDb: () => pool, statfs: () => ({ blocks: 100000, bsize: 1048576, bavail: 90000 }),
          initialProfile: 'klein', profileIo: { writeFile() {}, rename() {} } });
        g.chooseProfile('klein');
        for (let i = 0; i < 400 && !g.status()?.actions; i++) await new Promise((res) => setTimeout(res, 10));
        const r = g.status();
        const keep = edition === 'apache' ? 90 : 365;   // Apache: ohne Kompression → 90 Tage (E3 b)
        assert.equal(r.profile.effective, edition === 'apache' ? 'winzig' : 'klein');
        const old = Number((await pool.query(
          `SELECT count(*) AS n FROM timeseries_samples_1m WHERE bucket_ts < now() - ($1 + 2) * INTERVAL '1 day'`, [keep])).rows[0].n);
        assert.equal(old, 0, `1-min-Werte älter als ${keep} Tage (+ Block) weg: ${JSON.stringify(r.actions)}`);
        const kept = Number((await pool.query(
          `SELECT count(*) AS n FROM timeseries_samples_1m WHERE bucket_ts > now() - ($1 - 2) * INTERVAL '1 day'`, [keep])).rows[0].n);
        assert.ok(kept > keep - 10, 'jüngere 1-min-Werte bleiben');
      });
    });
}

// E2E „kleine Platte“ S3 (24.11.): reines PostgreSQL (DVHUB_TEST_PG_URL_PLAIN, ohne TimescaleDB).
test('reines PostgreSQL: Hinweis „ohne Kompression“, Löschen gibt den Platz innerhalb der DB frei (VACUUM)',
  { skip: process.env.DVHUB_TEST_PG_URL_PLAIN ? false : 'DVHUB_TEST_PG_URL_PLAIN nicht gesetzt' }, async () => {
    await withFreshDb(process.env.DVHUB_TEST_PG_URL_PLAIN, async (pool) => {
      await ensurePgSchema(pool);
      await pool.query(SQL027);
      const now = Date.now();
      await pool.query("UPDATE telemetry_tier_state SET done_until = to_timestamp($1::double precision / 1000) WHERE id = 'tiers'", [now - 2 * DAY]);
      // ~100 000 alte Live-Rohwerte (älter als 365 Tage) + junge.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (400 * INTERVAL '1 day') - g * INTERVAL '5 seconds', 5, g
          FROM generate_series(1, 100000) g`, [now]);
      // Junge Zeilen dahinter (wie im Betrieb) — sonst schneidet VACUUM die leere Tabelle einfach ab.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - (3 * INTERVAL '1 day') - g * INTERVAL '5 seconds', 5, g
          FROM generate_series(1, 20000) g`, [now]);
      const sizeBefore = Number((await pool.query("SELECT pg_relation_size('timeseries_samples') AS b")).rows[0].b);
      const warn = {};
      const r = await createStorageGuard({ getDb: () => pool, statfs: () => ({ blocks: 1000, bsize: 1048576 * 3, bavail: 30 }),
        setWarning: (id, m) => { warn[id] = m; } }).check();
      assert.equal(r.compression.ok, false);
      assert.equal(r.compression.reason, 'no_timescaledb');
      assert.match(warn[COMPRESSION_WARNING_ID], /TimescaleDB ist nicht installiert/);
      const del = r.actions.find((a) => a.mode === 'delete' && !a.error);
      assert.ok(del && del.rows > 0 && del.vacuumed, JSON.stringify(r.actions));
      const st = (await pool.query("SELECT last_vacuum FROM pg_stat_user_tables WHERE relname = 'timeseries_samples'")).rows[0];
      assert.ok(st.last_vacuum, 'VACUUM gelaufen');
      // Neue Zeilen nutzen den frei gewordenen Platz: die Tabelle wächst nicht über den Stand vor dem Löschen.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', now() - g * INTERVAL '5 seconds', 5, g FROM generate_series(1, 50000) g`);
      const after = Number((await pool.query("SELECT pg_relation_size('timeseries_samples') AS b")).rows[0].b);
      assert.ok(after <= sizeBefore, `wiederverwendet: ${sizeBefore} → ${after}`);
    });
  });

// E2E „kleine Platte“ S4 (24.11.): Community, Stufen noch nicht rückgefüllt (aggregatedUntil null), Platte kritisch.
test('echte TimescaleDB (timescale) S4: ohne Stufen-Stand ältesten Tag verdichten, dann löschen — bis 30 Tage',
  { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
    const { tuneTimescale } = await import('../services/db-tuning.js');
    const { createTelemetryTiers } = await import('../services/telemetry-tiers.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
      await ensurePgSchema(pool);
      await pool.query(SQL014);
      await tuneTimescale((q, p) => pool.query(q, p));   // Tagesblöcke
      await pool.query(SQL027);
      await ensureTierStorage(pool);
      const now = Date.now();
      // 45 Tage Rohwerte, alle 5 min, zwei Reihen; dazu Preise.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT k, 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) - g * INTERVAL '5 minutes', 5, g
          FROM generate_series(1, 45 * 288) g, (VALUES ('grid_total_w'), ('battery_soc_pct')) v(k)`, [now]);
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'price_eur_mwh', 'live', 'epex', 'raw', to_timestamp($1::double precision / 1000) - g * INTERVAL '1 hour', 3600, g
          FROM generate_series(1, 45 * 24) g`, [now]);
      const tierState = (await pool.query("SELECT done_until FROM telemetry_tier_state WHERE id = 'tiers'")).rows[0];
      assert.equal(tierState.done_until, null, 'Stufen noch nicht rückgefüllt');
      const tiers = createTelemetryTiers({ getDb: () => pool });
      let freed = 0;
      const wrapped = { query: async (q, p) => { const r = await pool.query(q, p); if (/^\s*SELECT (count\(\*\)::int AS n FROM )?drop_chunks\('timeseries_samples'/.test(q)) freed += 31; return r; },
        connect: () => pool.connect() };
      const r = await createStorageGuard({ getDb: () => wrapped, now: () => now,
        statfs: () => ({ blocks: 4096, bsize: 1048576, bavail: 93 + freed }),
        aggregateRange: (a, b) => tiers.aggregateRange(a, b) }).check();
      const em = r.actions.filter((a) => a.action === 'emergency_raw' && a.day);
      assert.ok(em.length >= 14, JSON.stringify(r.actions));
      assert.ok(em.every((a) => a.aggregated && !a.error), JSON.stringify(em));
      const oldestLive = (await pool.query("SELECT min(ts_utc) AS t FROM timeseries_samples WHERE scope = 'live' AND series_key NOT LIKE 'price%'")).rows[0].t;
      assert.ok(Date.parse(oldestLive) >= now - 31 * 86_400_000, `ältester Rohwert ${oldestLive}`);
      // Die gelöschten Tage stehen als 1-min- und 15-min-Werte da, Preise bleiben roh.
      const cut = Date.parse(oldestLive);
      const m1 = Number((await pool.query('SELECT count(*) AS n FROM timeseries_samples_1m WHERE bucket_ts < $1', [new Date(cut).toISOString()])).rows[0].n);
      const m15 = Number((await pool.query('SELECT count(*) AS n FROM timeseries_samples_15m WHERE bucket_ts < $1', [new Date(cut).toISOString()])).rows[0].n);
      assert.ok(m1 > 1000 && m15 > 100, `1 min ${m1}, 15 min ${m15}`);
      const prices = Number((await pool.query("SELECT count(*) AS n FROM timeseries_samples WHERE series_key = 'price_eur_mwh'")).rows[0].n);
      assert.equal(prices, 45 * 24, 'Preise bleiben');
    });
  });

test('echte TimescaleDB (timescale): Löschen bei fast voller Platte ohne Temp-Tabelle, Preise/Altdaten bleiben',
  { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
    const { pruneRawBefore } = await import('../services/raw-retention.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
      await seed(pool);
      const before = await counts(pool, 400);
      const r = await pruneRawBefore(pool, { before: new Date(Date.now() - 400 * DAY), timescale: true, lowSpace: true });
      assert.equal(r.mode, 'drop_chunks_low_space');
      assert.ok(!r.restoreError, r.restoreError);
      const after = await counts(pool, 400 + 7);
      assert.equal(Number(after.live), 0);
      const kept = await counts(pool, 400);
      assert.equal(kept.price, before.price, 'Preise zurückgeschrieben');
      assert.equal(kept.import, before.import, 'Altdaten zurückgeschrieben');
    });
  });

// 30.11.2026 (EnergyLink-Container): 6-h-Blöcke („winzig“) + Preise für immer = 1.460 Blöcke im Jahr; nach Monaten
// scheiterten Löschen und lange Abfragen mit „out of shared memory“.
async function seedSmallChunks(pool, { days = 200 } = {}) {
  await ensurePgSchema(pool);
  await pool.query(SQL014);
  await pool.query("SELECT set_chunk_time_interval('timeseries_samples', INTERVAL '6 hours')");
  for (let d = days; d > 0; d -= 10) {
    await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
      SELECT k, s, 'test', 'raw', t, r, extract(epoch FROM t)::bigint % 100000
        FROM (VALUES ('price_eur_mwh', 'live', 900), ('pv_total_w', 'import', 900), ('grid_total_w', 'live', 5)) v(k, s, r),
             generate_series(date_trunc('hour', now()) - $1 * INTERVAL '1 day',
                             date_trunc('hour', now()) - $2 * INTERVAL '1 day' - INTERVAL '1 hour', INTERVAL '1 hour') t`, [d, Math.max(0, d - 10)]);
  }
}
const chunkCount = async (pool) => Number((await pool.query("SELECT count(*) AS n FROM show_chunks('timeseries_samples')")).rows[0].n);
const intervalOf = async (pool) => Number((await pool.query("SELECT extract(epoch FROM time_interval) AS s FROM timescaledb_information.dimensions WHERE hypertable_name = 'timeseries_samples'")).rows[0].s);
const keptRows = async (pool) => (await pool.query(`SELECT id, series_key, scope, ts_utc, resolution_seconds, value_num FROM timeseries_samples
  WHERE series_key <> 'grid_total_w' ORDER BY series_key, scope, ts_utc`)).rows;

for (const [edition, url] of [['apache', process.env.DVHUB_TEST_PG_URL_APACHE], ['timescale', process.env.DVHUB_TEST_PG_URL]]) {
  for (const lowSpace of [false, true]) {
    test(`echte TimescaleDB (${edition}): kleine Blöcke werden zu 30-Tage-Blöcken, jede aufbewahrte Zeile bleibt gleich (lowSpace=${lowSpace})`,
      { skip: url ? false : `DVHUB_TEST_PG_URL${edition === 'apache' ? '_APACHE' : ''} nicht gesetzt` }, async () => {
        const { pruneRawBefore, smallChunksBefore } = await import('../services/raw-retention.js');
        await withFreshDb(url, async (pool) => {
          await seedSmallChunks(pool);
          if (edition === 'timescale') {
            await pool.query("SELECT compress_chunk(c, if_not_compressed => true) FROM show_chunks('timeseries_samples', older_than => INTERVAL '100 days') c");
          }
          const rows = await keptRows(pool);
          const young = Number((await pool.query("SELECT count(*) AS n FROM timeseries_samples WHERE series_key = 'grid_total_w' AND ts_utc >= now() - INTERVAL '30 days'")).rows[0].n);
          assert.ok(await chunkCount(pool) >= 800, 'Ausgangslage: vier Blöcke je Tag');
          // Vier Tage hintereinander, wie die tägliche Aufbewahrung.
          for (const d of [33, 32, 31, 30]) {
            const before = new Date(Date.now() - d * DAY);
            const r = await pruneRawBefore(pool, { before, timescale: true, lowSpace });
            assert.ok(!r.restoreError, r.restoreError);
            assert.equal(r.mode, lowSpace ? 'drop_chunks_low_space' : 'drop_chunks');
            assert.equal(await intervalOf(pool), 6 * 3600, 'normale Blocklänge gilt weiter');
          }
          assert.deepEqual(await keptRows(pool), rows, 'Preise und Importe unverändert, Zeile für Zeile');
          const old = Number((await pool.query("SELECT count(*) AS n FROM timeseries_samples WHERE series_key = 'grid_total_w' AND ts_utc < now() - INTERVAL '30 days 6 hours'")).rows[0].n);
          assert.equal(old, 0, 'alte feine Rohwerte weg');
          assert.equal(Number((await pool.query("SELECT count(*) AS n FROM timeseries_samples WHERE series_key = 'grid_total_w' AND ts_utc >= now() - INTERVAL '30 days'")).rows[0].n), young, 'junge bleiben');
          const cutoff = new Date(Date.now() - 30 * DAY);
          if (!lowSpace) {
            assert.ok(await smallChunksBefore((q, p) => pool.query(q, p), cutoff) <= 3, 'alt: nur noch Randblöcke kleiner als 30 Tage');
            assert.ok(await chunkCount(pool) <= 30 * 4 + 12, `Blöcke: ${await chunkCount(pool)}`);
          } else {
            assert.ok(await chunkCount(pool) < 30 * 4 + 60, `Blöcke: ${await chunkCount(pool)}`);
          }
          // Neue Messwerte landen wieder in einem 6-h-Block.
          await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
            VALUES ('grid_total_w', 'live', 'test', 'raw', now() + INTERVAL '2 days', 5, 1)`);
          const last = (await pool.query(`SELECT extract(epoch FROM range_end - range_start) AS s FROM timescaledb_information.chunks
            WHERE hypertable_name = 'timeseries_samples' ORDER BY range_end DESC LIMIT 1`)).rows[0].s;
          assert.equal(Number(last), 6 * 3600);
        });
      });
  }
}

for (const [edition, url] of [['apache', process.env.DVHUB_TEST_PG_URL_APACHE], ['timescale', process.env.DVHUB_TEST_PG_URL]]) {
  test(`echte TimescaleDB (${edition}): mergeSmallChunks verliert nichts, auch nicht bei gleichzeitigem Schreiben, und fasst feine Rohwerte nicht an`,
    { skip: url ? false : `DVHUB_TEST_PG_URL${edition === 'apache' ? '_APACHE' : ''} nicht gesetzt` }, async () => {
      const { mergeSmallChunks, smallChunksBefore } = await import('../services/raw-retention.js');
      await withFreshDb(url, async (pool) => {
        await seedSmallChunks(pool, { days: 200 });
        // Feine Rohwerte nur in den letzten 60 Tagen, davor nur Preise und Importe.
        await pool.query("DELETE FROM timeseries_samples WHERE series_key = 'grid_total_w' AND ts_utc < now() - INTERVAL '60 days'");
        const all = async () => (await pool.query(`SELECT id, series_key, scope, ts_utc, value_num FROM timeseries_samples
          WHERE source = 'test' ORDER BY series_key, scope, ts_utc`)).rows;
        const rows = await all(); const q = (s, p) => pool.query(s, p);
        const before = new Date(Date.now() - 30 * DAY);
        const small = await smallChunksBefore(q, before);
        // Gleichzeitig schreibt ein Import alte Werte, quer durch die Zeiträume, die gerade zusammengelegt werden.
        let stop = false; let written = 0;
        const writer = (async () => {
          while (!stop) {
            const r = await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
              SELECT 'vrm_' || $1::int, 'import', 'parallel', 'raw', date_trunc('hour', now()) - d * INTERVAL '1 day', 900, d FROM generate_series(35, 195, 5) d`, [written]);
            assert.equal(r.rowCount, 33);
            written += 1;
          }
        })();
        const compress = edition === 'timescale';
        const r1 = await mergeSmallChunks(pool, { before, compress });
        const r2 = await mergeSmallChunks(pool, { before, compress });
        stop = true; await writer;
        if (compress) {
          const open = Number((await pool.query(`SELECT count(*) AS n FROM timescaledb_information.chunks WHERE hypertable_name = 'timeseries_samples'
            AND NOT is_compressed AND range_end - range_start > INTERVAL '2 days'`)).rows[0].n);
          assert.equal(open, 0, 'jeder zusammengelegte Block ist wieder komprimiert');
        }
        const none = await mergeSmallChunks(pool, { before, compress, hasRoom: () => false });
        assert.equal(none.merged, 0, 'ohne Platz wird nichts umgeschrieben');
        assert.ok(r1.merged > 400 && written > 3, JSON.stringify({ r1, r2, written }));
        const parallel = (await pool.query("SELECT count(*) AS n, sum(value_num) AS s FROM timeseries_samples WHERE source = 'parallel'")).rows[0];
        assert.deepEqual([Number(parallel.n), Number(parallel.s)], [33 * written, 115 * 33 * written], 'jede gleichzeitig geschriebene Zeile ist da');
        assert.deepEqual(await all(), rows, 'alle vorhandenen Zeilen unverändert, auch die feinen Rohwerte');
        assert.ok(await smallChunksBefore(q, before) < small - 400, 'deutlich weniger kleine Blöcke');
        assert.equal(await intervalOf(pool), 6 * 3600);
      });
    });
}

test('echte TimescaleDB (timescale): Fehler beim Zurückschreiben → nichts gelöscht, Blocklänge bleibt, nächster Lauf klappt',
  { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
    const { pruneRawBefore } = await import('../services/raw-retention.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
      await seedSmallChunks(pool, { days: 60 });
      const all = async () => (await pool.query('SELECT count(*) AS n, sum(value_num) AS s FROM timeseries_samples')).rows[0];
      const rows = await keptRows(pool); const total = await all(); const chunks = await chunkCount(pool);
      const failing = {
        query: (q, p) => pool.query(q, p),
        connect: async () => {
          const c = await pool.connect();
          return { query: (q, p) => (/^INSERT INTO timeseries_samples/.test(q) ? Promise.reject(new Error('Strom weg')) : c.query(q, p)), release: () => c.release() };
        },
      };
      const before = new Date(Date.now() - 30 * DAY);
      await assert.rejects(pruneRawBefore(failing, { before, timescale: true }), /Strom weg/);
      assert.deepEqual(await all(), total, 'alles noch da');
      assert.equal(await chunkCount(pool), chunks);
      assert.equal(await intervalOf(pool), 6 * 3600);
      await pruneRawBefore(pool, { before, timescale: true });
      assert.deepEqual(await keptRows(pool), rows);
    });
  });

// Codex ee43127e (P1): EIN 15-min-Wert reicht nicht — jede Viertelstunde mit Rohwerten muss abgedeckt sein
// (Energie-Slot derselben Reihe; je Reihe siehe den Test darunter).
test('reines PostgreSQL: has15mFor verlangt die ganze Einheit',
  { skip: process.env.DVHUB_TEST_PG_URL_PLAIN ? false : 'DVHUB_TEST_PG_URL_PLAIN nicht gesetzt' }, async () => {
    const { has15mFor } = await import('../services/raw-retention.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL_PLAIN, async (pool) => {
      await ensurePgSchema(pool);
      const day = Date.parse('2026-10-10T00:00:00Z');
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'grid_total_w', 'live', 'test', 'raw', to_timestamp($1::double precision / 1000) + g * INTERVAL '5 minutes', 5, g
          FROM generate_series(0, 287) g`, [day]);
      const q = (s, p) => pool.query(s, p);
      // nur die erste Stunde hat 15-min-Werte
      await pool.query(`INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
        SELECT to_timestamp($1::double precision / 1000) + g * INTERVAL '15 minutes', 'grid_total_w', 'live', 'raw', 1 FROM generate_series(0, 3) g`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), false, 'nur 1 h abgedeckt');
      await pool.query(`INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
        SELECT to_timestamp($1::double precision / 1000) + g * INTERVAL '15 minutes', 'grid_total_w', 'live', 'raw', 1 FROM generate_series(4, 95) g`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), true, 'ganzer Tag');
    });
  });

// Codex Integration 24.11. (P1): Ersatz zählt JE REIHE — ein Energie-Slot einer anderen Reihe deckt Spannungen,
// Phasen usw. nicht ab (aufgerüstete Box: energy_slots_15m voll, Datenstufen noch nicht nachgefüllt).
test('reines PostgreSQL: has15mFor verlangt 15-min-Werte je Reihe, nicht irgendeine Zeile der Viertelstunde',
  { skip: process.env.DVHUB_TEST_PG_URL_PLAIN ? false : 'DVHUB_TEST_PG_URL_PLAIN nicht gesetzt' }, async () => {
    const { has15mFor } = await import('../services/raw-retention.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL_PLAIN, async (pool) => {
      await ensurePgSchema(pool);
      await runPendingMigrations(pool, {});
      const day = Date.parse('2026-10-10T00:00:00Z');
      const q = (s, p) => pool.query(s, p);
      // Zwei Reihen mit Rohwerten: eine Energie-Reihe und eine Spannung (ohne Energie-Slot).
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT k, 'live', 'local_poll', 'raw', to_timestamp($1::double precision / 1000) + g * INTERVAL '5 minutes', 5, g
          FROM generate_series(0, 287) g, unnest(ARRAY['grid_import_w', 'grid_voltage_l1_v']) k`, [day]);
      // Ungültige Proben verdichten die Stufen nie — sie dürfen das Löschen nicht für immer sperren.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        VALUES ('grid_voltage_l2_v', 'live', 'local_poll', 'invalid', to_timestamp($1::double precision / 1000), 5, 1)`, [day]);
      // Energie-Slots für den ganzen Tag, aber nur für die Energie-Reihe.
      await pool.query(`INSERT INTO energy_slots_15m (slot_start_utc, series_key, source_kind, quality, value_num)
        SELECT to_timestamp($1::double precision / 1000) + g * INTERVAL '15 minutes', 'grid_import_w', 'local_live', 'raw', 1
          FROM generate_series(0, 95) g`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), false, 'Spannung ohne Ersatz → nicht löschen');
      // Stufen-Werte für die Spannung, aber nur für einen anderen scope/source → zählt nicht.
      await pool.query(`INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, n_num, res_min)
        SELECT 'grid_voltage_l1_v', 'live', 'vrm', to_timestamp($1::double precision / 1000) + g * INTERVAL '15 minutes', 1, 1, 5
          FROM generate_series(0, 95) g`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), false, 'fremde Quelle ist kein Ersatz');
      await pool.query(`INSERT INTO timeseries_samples_15m (series_key, scope, source, bucket_ts, n, n_num, res_min)
        SELECT 'grid_voltage_l1_v', 'live', 'local_poll', to_timestamp($1::double precision / 1000) + g * INTERVAL '15 minutes', 1, 1, 5
          FROM generate_series(0, 95) g`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), true, 'jede Reihe hat ihren Ersatz');
      // Grobe Live-Probe (≥ 900 s): die Stufen verdichten sie nicht, pruneRawBefore behält sie (Codex f66da2c5 P1,
      // Codex Integration 24.11.) — sie braucht keinen Ersatz und sperrt das Löschen nicht.
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        VALUES ('grid_voltage_l3_v', 'live', 'local_poll', 'raw', to_timestamp($1::double precision / 1000) + INTERVAL '1 hour', 900, 230)`, [day]);
      assert.equal(await has15mFor(q, day, day + 86_400_000), true, 'grobe Probe bleibt ohnehin erhalten');
    });
  });

// Codex Integration 24.11. (P2): grobe Live-Proben (≥ 900 s, z. B. nach einer langen Abfragepause) verdichten die
// Stufen nicht — keine Aufbewahrung darf sie löschen (wie Preise und Altdaten), und sie zählen nicht als „ältester
// Rohwert“ (sonst liefe der Notfall-Pfad an ihnen ins Leere).
async function seedCoarse(pool) {
  await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
    SELECT 'battery_soc_pct', 'live', 'local_poll', 'raw', now() - g * INTERVAL '1 day' - INTERVAL '3 hours', 1800, 50
      FROM generate_series(450, 460) g`);
}
const coarseLeft = async (pool) => Number((await pool.query(
  "SELECT count(*) AS n FROM timeseries_samples WHERE series_key = 'battery_soc_pct' AND resolution_seconds >= 900")).rows[0].n);

for (const lowSpace of [false, true]) {
  test(`echte TimescaleDB (timescale): pruneRawBefore behält grobe Live-Proben (lowSpace=${lowSpace})`,
    { skip: process.env.DVHUB_TEST_PG_URL ? false : 'DVHUB_TEST_PG_URL nicht gesetzt' }, async () => {
      const { pruneRawBefore, oldestLiveRawMs } = await import('../services/raw-retention.js');
      await withFreshDb(process.env.DVHUB_TEST_PG_URL, async (pool) => {
        await seed(pool);
        await seedCoarse(pool);
        await pruneRawBefore(pool, { before: new Date(Date.now() - 400 * DAY), timescale: true, lowSpace });
        assert.equal(await coarseLeft(pool), 11, 'grobe Proben bleiben');
        assert.equal(Number((await counts(pool, 400 + 7)).live), 0, 'feine Rohwerte weg');
        const oldest = await oldestLiveRawMs((q, p) => pool.query(q, p));
        assert.ok(oldest >= Date.now() - 408 * DAY, 'ältester Rohwert ohne grobe Proben (Block um die Grenze bleibt)');
      });
    });
}

test('reines PostgreSQL: pruneRawBefore behält grobe Live-Proben',
  { skip: process.env.DVHUB_TEST_PG_URL_PLAIN ? false : 'DVHUB_TEST_PG_URL_PLAIN nicht gesetzt' }, async () => {
    const { pruneRawBefore, oldestLiveRawDays } = await import('../services/raw-retention.js');
    await withFreshDb(process.env.DVHUB_TEST_PG_URL_PLAIN, async (pool) => {
      await ensurePgSchema(pool);
      await pool.query(`INSERT INTO timeseries_samples (series_key, scope, source, quality, ts_utc, resolution_seconds, value_num)
        SELECT 'pv_total_w', 'live', 'test', 'raw', now() - g * INTERVAL '1 day', 5, g FROM generate_series(0, 500) g`);
      await seedCoarse(pool);
      const r = await pruneRawBefore(pool, { before: new Date(Date.now() - 400 * DAY), timescale: false });
      assert.equal(r.mode, 'delete');
      assert.equal(await coarseLeft(pool), 11, 'grobe Proben bleiben');
      const d = await oldestLiveRawDays((q, p) => pool.query(q, p));
      assert.ok(d < 401, `ältester Rohwert ${d} Tage — ohne grobe Proben`);
    });
  });
