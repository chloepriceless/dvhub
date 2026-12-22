// Node-Seite des Karten-Vergleichs an der Wegwerf-Datenbank (`viz_db_vergleich.rs`): Node 84694cce
// `createHistoryVizAggregator` je Anfrage frisch, `history_summary_cache` vorher geleert. Schreibt die Antworten
// (ohne generatedAt) nach <aus.json>. Aufruf (in einem Node-22-Container im Netz rs-wegwerf):
//   node viz-db-node.mjs <node-dvhub-dir> <postgres-url> <anfragen.json> <aus.json>
import fs from 'node:fs';
import crypto from 'node:crypto';
const [W, url, inFile, outFile] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const { createHistoryVizAggregator } = await import(`${W}/services/history-viz/aggregator.js`);
const cfg = JSON.parse(fs.readFileSync(new URL('./historie-config.json', import.meta.url), 'utf8'));
const anfragen = JSON.parse(fs.readFileSync(inFile, 'utf8'));
const pool = new pg.Pool({ connectionString: url, max: 4 });
await pool.query('DELETE FROM history_summary_cache');
const store = createTelemetryStorePg(pool, {});
await store.refreshLiveTables?.({ force: true });
const getCfg = () => ({ optimizer: cfg.optimizer, multiGx: cfg.multiGx });
// Lange Listen (> 1000 Einträge, z. B. Preisdauerlinie eines Jahres) werden als Länge + SHA-256 des JSON-Textes
// abgelegt, damit die Aufnahme klein bleibt; der Test bildet dieselbe Kurzform aus der Rust-Antwort.
const kompakt = (v) => {
  if (Array.isArray(v)) {
    if (v.length > 1000) return { $laenge: v.length, $sha: crypto.createHash('sha256').update(JSON.stringify(v)).digest('hex') };
    return v.map(kompakt);
  }
  if (v && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, kompakt(x)]));
  return v;
};
const out = [];
for (const q of anfragen) {
  const agg = createHistoryVizAggregator({ getCfg, pushLog: () => {}, db: pool, telemetryStore: store });
  const fn = 'get' + q.card.split('-').map((s) => s.charAt(0).toUpperCase() + s.slice(1)).join('');
  let res;
  if (typeof agg[fn] !== 'function') res = { status: 404, body: { ok: false, error: `unknown viz card: ${q.card}` } };
  else res = await agg[fn]({ view: q.view ?? null, date: q.date ?? null, granularity: q.granularity ?? null });
  const body = JSON.parse(JSON.stringify(res.body));
  delete body.generatedAt;
  out.push({ ...q, status: res.status, body: kompakt(body) });
}
fs.writeFileSync(outFile, JSON.stringify(out));
await pool.end();
