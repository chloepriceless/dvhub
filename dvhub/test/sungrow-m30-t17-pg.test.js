// M30 T17 (Entwurf 3.7, E8) gegen echtes PostgreSQL (DATABASE_URL-gated wie die Migrations-Tests): Rücknahmen des
// Box-Watchdogs und Wiedereintritte nur als neue Zeilen mit payload.portal = 1. Alte Zeilen dieser Namen (ohne das
// Feld, auch payload NULL) zählen nie als Fehler — sonst würden sie gebündelt und gelöscht (Codex 3266bad8 P2).
import { describe, it, before, after } from 'node:test';
import assert from 'node:assert/strict';
import { AUDIT_ERROR_SQL, AUDIT_NOISE_SQL, LOG_RETENTION_SQL } from '../services/log-retention.js';

const DATABASE_URL = process.env.DATABASE_URL;

describe('M30 T17: Fehlerweg ans Portal (PostgreSQL)', { skip: !DATABASE_URL }, () => {
  let client;
  const old = new Date(Date.now() - 2 * 86400_000).toISOString();
  // [Name, Event, Stufe, payload] — payload null = SQL NULL
  const ROWS = [
    ['release', 'sungrow_watchdog_release', 'error', { id: 'a1b2c3d4e5f60718', modeWritten: true, portal: 1 }],
    ['release-alt', 'sungrow_watchdog_release', 'error', { id: 'a1b2c3d4e5f60719', modeWritten: true }],
    ['release-null', 'sungrow_watchdog_release', 'error', null],
    ['reentry-portal', 'sungrow_ems_reentry', 'warn', { count1h: 1, portal: 1, suppressedBefore: 0 }],
    ['reentry-portal-text', 'sungrow_ems_reentry', 'warn', { count1h: 1, portal: '1' }],
    ['reentry-gedrosselt', 'sungrow_ems_reentry', 'warn', { count1h: 2, cause: 'unknown' }],
    ['reentry-null', 'sungrow_ems_reentry', 'warn', null],
    ['reentry-alt', 'sungrow_ems_reentry', 'warn', { count1h: 3, text: 'alte Meldung' }],
    ['reentry-portal-0', 'sungrow_ems_reentry', 'warn', { count1h: 4, portal: 0 }],
    ['rate-portal', 'sungrow_ems_reentry_rate', 'warn', { count1h: 6, portal: 1, causes: { unknown: 6 } }],
    ['rate-alt', 'sungrow_ems_reentry_rate', 'warn', { count1h: 6 }],
    ['rate-null', 'sungrow_ems_reentry_rate', 'warn', null],
    ['modbus', 'modbus_error', 'error', null],
    ['write', 'control_write', 'info', null],
  ];
  const ERRORS = ['release', 'reentry-portal', 'reentry-portal-text', 'rate-portal', 'modbus'];
  const ids = {};

  before(async () => {
    const pg = await import('pg');
    client = new pg.default.Client({ connectionString: DATABASE_URL });
    await client.connect();
    await client.query('DROP SCHEMA IF EXISTS m30_t17 CASCADE; CREATE SCHEMA m30_t17; SET search_path TO m30_t17');
    // Wie db/migrations/015 und 023.
    await client.query(`CREATE TABLE audit_log (id BIGSERIAL PRIMARY KEY, ts_utc TIMESTAMPTZ NOT NULL DEFAULT NOW(),
        event_type TEXT NOT NULL, payload JSONB, actor_ip TEXT, actor_ua TEXT, actor_session TEXT,
        severity TEXT DEFAULT 'info' CHECK (severity IN ('debug', 'info', 'warn', 'error', 'critical')));
      CREATE TABLE audit_error_15m (bucket TIMESTAMPTZ NOT NULL, event_type TEXT NOT NULL, severity TEXT NOT NULL DEFAULT 'error',
        n INTEGER NOT NULL, first_ts TIMESTAMPTZ NOT NULL, last_ts TIMESTAMPTZ NOT NULL, sample_payload JSONB, PRIMARY KEY (bucket, event_type))`);
    for (const [name, ev, sev, payload] of ROWS) {
      const r = await client.query('INSERT INTO audit_log (ts_utc, event_type, severity, payload) VALUES ($1, $2, $3, $4) RETURNING id',
        [old, ev, sev, payload == null ? null : JSON.stringify(payload)]);
      ids[name] = Number(r.rows[0].id);
    }
  });
  after(async () => { await client?.query('DROP SCHEMA IF EXISTS m30_t17 CASCADE'); await client?.end(); });

  const names = (rows) => rows.map((r) => Object.keys(ids).find((k) => ids[k] === Number(r.id))).sort();

  it('Fehlerfilter: Rücknahme immer, Wiedereintritt nur mit portal = 1; nie NULL', async () => {
    const r = await client.query(`SELECT id, ${AUDIT_ERROR_SQL} AS e, ${AUDIT_NOISE_SQL} AS n FROM audit_log ORDER BY id`);
    assert.deepEqual(names(r.rows.filter((x) => x.e === true)), [...ERRORS].sort());
    for (const x of r.rows) {
      assert.equal(typeof x.e, 'boolean', `Fehlerfilter NULL bei ${names([x])}`);
      assert.equal(typeof x.n, 'boolean', `Rauschfilter NULL bei ${names([x])}`);
    }
    assert.deepEqual(names(r.rows.filter((x) => x.n === true)), ['write']);
  });

  it('Portal-Abfrage ab Cursor liefert genau diese Zeilen (wie installer-portal-client.js)', async () => {
    const r = await client.query(`SELECT id FROM audit_log WHERE ${AUDIT_ERROR_SQL} AND id > $1 ORDER BY id LIMIT 300`, [0]);
    assert.deepEqual(names(r.rows), [...ERRORS].sort());
  });

  it('nach Quittung: nur gemeldete Zeilen werden gebündelt und gelöscht, alte Wiedereintritte bleiben', async () => {
    const ackId = Math.max(...Object.values(ids));
    await client.query('BEGIN');
    await client.query(LOG_RETENTION_SQL.bucketAckedErrors, [new Date().toISOString(), ackId]);
    const del = await client.query(LOG_RETENTION_SQL.deleteAckedErrors, [new Date().toISOString(), ackId]);
    await client.query('COMMIT');
    assert.equal(del.rowCount, ERRORS.length);
    const left = await client.query('SELECT id FROM audit_log ORDER BY id');
    assert.deepEqual(names(left.rows), Object.keys(ids).filter((k) => !ERRORS.includes(k)).sort());
    const b = await client.query('SELECT event_type, sum(n)::int AS n FROM audit_error_15m GROUP BY 1 ORDER BY 1');
    assert.deepEqual(b.rows, [
      { event_type: 'modbus_error', n: 1 },
      { event_type: 'sungrow_ems_reentry', n: 2 },
      { event_type: 'sungrow_ems_reentry_rate', n: 1 },
      { event_type: 'sungrow_watchdog_release', n: 1 },
    ]);
  });
});
