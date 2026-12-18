// Node-Seite des DB-Vergleichs (tests/pg_szenario.rs): forecast-store.js (Node 84694cce) gegen eine eigene,
// frische Datenbank, Ergebnisse je Schritt als JSON. Aufnahme 09.12.2026 mit Node 22 und TZ=Europe/Berlin (wie der
// Betrieb) gegen timescale/timescaledb:2.30.2-pg17 (nur 127.0.0.1); danach `.res` mit Insert-Ergebnis nur als
// rowCount → pg_szenario_node.json (DATE bleibt das JS-Date der Orts-Mitternacht, NOW()-Spalten kürzt der Test).
//   TZ=Europe/Berlin node pg_szenario_node.mjs <node-dvhub-dir> <port> <passwortdatei> p13_node <out.json>
import fs from 'node:fs';
const [, , nodeDir, port, pwFile, dbName, out] = process.argv;
const { createForecastStore } = await import(`${nodeDir}/services/forecast/forecast-store.js`);
const pg = (await import(`${nodeDir}/node_modules/pg/lib/index.js`)).default;
const pw = fs.readFileSync(pwFile, 'utf8').trim();
const admin = new pg.Client({ host: '127.0.0.1', port: +port, user: 'postgres', password: pw, database: 'postgres' });
await admin.connect();
await admin.query(`DROP DATABASE IF EXISTS ${dbName} WITH (FORCE)`);
await admin.query(`CREATE DATABASE ${dbName}`);
await admin.end();
const pool = new pg.Pool({ host: '127.0.0.1', port: +port, user: 'postgres', password: pw, database: dbName, max: 2 });
const logs = [];
const store = createForecastStore({ getCfg: () => ({}), pushLog: (e, d) => logs.push([e, d]) });
const steps = JSON.parse(fs.readFileSync(new URL('./pg_szenario.json', import.meta.url)));
const res = [];
for (const [m, ...args] of steps) {
  try {
    const a = m === 'ensureSchema' ? [pool] : args;
    const r = await store[m](...a);
    res.push({ m, ok: r === undefined ? null : (m === 'query' ? { rows: r.rows, rowCount: r.rowCount } : r) });
  } catch (e) { res.push({ m, err: String(e.message) }); }
}
await pool.end();
fs.writeFileSync(out, JSON.stringify({ res, logs }, null, 1));
