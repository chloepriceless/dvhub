// Node-Seite des Rohwerte-Vergleichs (/api/history/raw*, routes-api.js @84694cce 7852–8290): dieselbe SQL wie die Route
// (fineFrom je nach Minuten-Tabellen), dieselbe Zeilenform. Gibt je Anfrage NUR Zeilenzahl, SHA-256 und Zeit aus (keine
// Werte – die DB-Kopie ist vertraulich).
// Aufruf: node rohwerte-node.mjs <node-dvhub-dir> <postgres-url> [wiederholungen]
import crypto from 'node:crypto';
import { createRequire } from 'node:module';

const [W, URL, REP = '3'] = process.argv.slice(2);
const require = createRequire(`${W}/package.json`);
const pg = require('pg');
const Cursor = require('pg-cursor');
const lm = await import(`${W}/services/live-minutes.js`);
const { csvCell } = await import(`${W}/routes-api.js`);
const pool = new pg.Pool({ connectionString: URL, max: 4 });
lm.setLiveTablesReady((await pool.query(lm.LIVE_TABLES_SQL)).rows[0]?.ok === true);
console.error(`liveTablesReady ${(await pool.query(lm.LIVE_TABLES_SQL)).rows[0]?.ok}`);

function build({ sources = [], signals = [], from = null, to = null, cursor = null, limit = null }) {
  const params = []; let p = 0; const parts = [];
  parts.push(`SELECT s.ts_utc, s.series_key, s.value_num, s.unit FROM ${lm.fineFrom('s')}`);
  if (sources.length) { parts.push('JOIN series_metadata m ON s.series_key = m.series_key'); parts.push(`WHERE m.source = ANY($${++p}::text[])`); params.push(sources); }
  else parts.push('WHERE 1 = 1');
  if (signals.length) { parts.push(`AND s.series_key = ANY($${++p}::text[])`); params.push(signals); }
  if (from) { parts.push(`AND s.ts_utc >= $${++p}::timestamptz`); params.push(from); }
  if (to) { parts.push(`AND s.ts_utc < $${++p}::timestamptz`); params.push(to); }
  if (cursor) { parts.push(`AND s.ts_utc < $${++p}::timestamptz`); params.push(cursor); }
  parts.push('ORDER BY s.ts_utc DESC');
  if (limit != null) { parts.push(`LIMIT $${p + 1}`); params.push(limit + 1); }
  return [parts.join(' '), params];
}
const rowOf = (row) => [row.ts_utc instanceof Date ? row.ts_utc.toISOString() : String(row.ts_utc), row.series_key,
  row.value_num != null ? Number(row.value_num) : null, row.unit || null];
const sha = (s) => crypto.createHash('sha256').update(s).digest('hex').slice(0, 16);

export const QUERIES = JSON.parse((await import('node:fs')).readFileSync(new globalThis.URL('./rohwerte-anfragen.json', import.meta.url)));

for (const q of QUERIES) {
  let best = Infinity, out = null;
  for (let i = 0; i < Number(REP); i++) {
    const t0 = performance.now();
    if (q.kind === 'raw') {
      const limit = q.limit ?? 1000;
      const [sql, params] = build({ ...q, limit });
      const r = await pool.query(sql, params);
      const has = r.rows.length > limit;
      const rows = (has ? r.rows.slice(0, limit) : r.rows).map(rowOf);
      out = { n: rows.length, next: has && rows.length ? sha(rows[rows.length - 1][0]) : null, sha: sha(JSON.stringify(rows)) };
    } else {
      // Export: Seiten zu 500 wie pg-cursor; csv = Text wie die Route, rows = Zeilen wie Parquet.
      const [sql, params] = build(q);
      const client = await pool.connect();
      const cur = client.query(new Cursor(sql, params));
      const hc = crypto.createHash('sha256'), hr = crypto.createHash('sha256');
      hc.update('﻿ts_utc;series_key;value;unit\n');
      let n = 0;
      for (;;) {
        const rows = await new Promise((res, rej) => cur.read(500, (e, r) => (e ? rej(e) : res(r))));
        if (!rows.length) break;
        for (const row of rows) {
          hc.update([row.ts_utc.toISOString(), csvCell(row.series_key), row.value_num != null ? Number(row.value_num).toFixed(6) : '', csvCell(row.unit || '')].join(';') + '\n');
          hr.update(JSON.stringify(rowOf(row)) + '\n');
          n++;
        }
      }
      await new Promise((r) => cur.close(r));
      client.release();
      out = { n, csv: hc.digest('hex').slice(0, 16), rows: hr.digest('hex').slice(0, 16) };
    }
    best = Math.min(best, performance.now() - t0);
  }
  console.log(JSON.stringify({ name: q.name, ...out, ms: Math.round(best) }));
}
await pool.end();
