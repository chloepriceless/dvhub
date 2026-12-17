// Node-Seite des Diagramm-Vergleichs (P12): Node 84694cce `createHistoryVizAggregator` an einer echten DB. Je Anfrage ein
// frischer Aggregator (kein Speicher im Prozess), die Ablage `history_summary_cache` bleibt (kalt: vorher viz-* gelöscht).
// Gibt je Anfrage nur Status, Prüfsumme (ohne generatedAt) und Zeit aus; die Antworten (echte Werte) gehen nach <aus.json>
// – nie einchecken. Aufruf: node viz-node.mjs <node-dvhub-dir> <postgres-url> <aus.json> [kalt|warm]
import fs from 'node:fs';
import crypto from 'node:crypto';
const [W, url, outFile, mode = 'kalt'] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const { createHistoryVizAggregator } = await import(`${W}/services/history-viz/aggregator.js`);
const cfg = JSON.parse(fs.readFileSync(new URL('./historie-config.json', import.meta.url), 'utf8'));
const anfragen = JSON.parse(fs.readFileSync(new URL('./viz-anfragen.json', import.meta.url), 'utf8'))
  // DVHUB_P12_VIZ_NUR=<karte>, DVHUB_P12_REPEAT=n: nur diese Karte, jede Anfrage n-mal (Zeitmessung).
  .filter((q) => !process.env.DVHUB_P12_VIZ_NUR || q.card === process.env.DVHUB_P12_VIZ_NUR)
  .flatMap((q) => Array(Number(process.env.DVHUB_P12_REPEAT || 1)).fill(q));
const pool = new pg.Pool({ connectionString: url, max: 4 });
if (mode === 'kalt') await pool.query("DELETE FROM history_summary_cache WHERE cache_key LIKE 'viz-%'");
const store = createTelemetryStorePg(pool, {});
await store.refreshLiveTables?.({ force: true });
const getCfg = () => ({ optimizer: cfg.optimizer, multiGx: cfg.multiGx });
const out = [];
for (const q of anfragen) {
  const agg = createHistoryVizAggregator({ getCfg, pushLog: () => {}, db: pool, telemetryStore: store });
  const fn = 'get' + q.card.split('-').map((s) => s.charAt(0).toUpperCase() + s.slice(1)).join('');
  const t0 = process.hrtime.bigint();
  let res;
  if (typeof agg[fn] !== 'function') res = { status: 404, body: { ok: false, error: `unknown viz card: ${q.card}` } };
  else res = await agg[fn]({ view: q.view, date: q.date, granularity: q.granularity ?? null });
  // Wie die Route (`json(res, status, body)`): die Antwort als Text gehört zur gemessenen Zeit.
  const text = JSON.stringify(res.body);
  const ms = Number(process.hrtime.bigint() - t0) / 1e6;
  const body = JSON.parse(text);
  delete body.generatedAt;
  const sha = crypto.createHash('sha256').update(JSON.stringify(body)).digest('hex').slice(0, 16);
  out.push({ ...q, status: res.status, ms: Math.round(ms), sha, body });
  process.stdout.write(`${JSON.stringify({ card: q.card, view: q.view, date: q.date, g: q.granularity, status: res.status, sha, ms: Math.round(ms) })}\n`);
}
fs.writeFileSync(outFile, JSON.stringify(out));
await pool.end();
