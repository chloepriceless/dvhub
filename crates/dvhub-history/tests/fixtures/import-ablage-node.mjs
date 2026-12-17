// Ablage-Abfragen des Imports an der DB-Kopie (Node): listMissingPriceBuckets und listImportJobRanges.
// Ausgabe nur Anzahl und Prüfsumme. Aufruf: node import-ablage-node.mjs <node-dvhub-dir> <pg-url>
import crypto from 'node:crypto';
const [W, url] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const pool = new pg.Pool({ connectionString: url, max: 2 });
const store = createTelemetryStorePg(pool, {});
const sha = (v) => crypto.createHash('sha256').update(JSON.stringify(v)).digest('hex').slice(0, 16);
for (const [s, e] of [['2025-05-20T00:00:00.000Z', '2025-06-10T00:00:00.000Z'], ['2025-09-25T00:00:00.000Z', '2025-10-05T00:00:00.000Z'], ['2026-11-01T00:00:00.000Z', '2026-12-02T00:00:00.000Z']]) {
  const t = performance.now();
  const r = await store.listMissingPriceBuckets({ start: s, end: e });
  console.log(`missing ${s} ${r.length} ${sha(r)} ${Math.round(performance.now() - t)}ms`);
}
for (const acc of [null, '__keins__']) {
  const r = await store.listImportJobRanges({ jobTypes: ['vrm_history_import', 'vrm_history_backfill', 'vrm_history_full_backfill', 'vrm_history_gap_backfill', 'price_backfill'], statuses: ['completed', 'completed_with_gaps'], sourceAccount: acc, requestedFrom: '2025-01-01T00:00:00.000Z', requestedTo: '2026-12-02T00:00:00.000Z' });
  const slim = r.map((x) => [x.jobType, x.status, x.requestedFrom, x.requestedTo, x.importedRows, x.sourceAccount]);
  console.log(`jobs ${acc} ${slim.length} ${sha(slim)}`);
}
await pool.end();
