// Rohdaten-Ausweichpfad (`listAggregatedEnergySlots`, Node @84694cce) an der DB-Kopie, NUR lesend (jede
// Nicht-SELECT-Anweisung bricht ab). Ausgabe je Zeitraum und Lauf nur Anzahl, Prüfsumme und Zeit (keine Werte).
// Aufruf: TZ=Europe/Berlin node --max-old-space-size=8192 aggregated-db-node.mjs <node-dvhub-dir> <pg-url>
import crypto from 'node:crypto';
import fs from 'node:fs';
const [W, url] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const pool0 = new pg.Pool({ connectionString: url, max: 2 });
const pool = {
  query(sql, params) {
    const t = typeof sql === 'string' ? sql : sql.text;
    if (!/^\s*(SELECT|WITH)/i.test(t)) throw new Error(`nur lesen: ${t.trim().slice(0, 40)}`);
    return pool0.query(sql, params);
  },
  connect: () => { throw new Error('nur lesen: connect'); },
};
const sha = (v) => crypto.createHash('sha256').update(JSON.stringify(v)).digest('hex').slice(0, 16);
const store = createTelemetryStorePg(pool, {});
const ranges = JSON.parse(fs.readFileSync(new URL('./aggregated-db-zeitraeume.json', import.meta.url), 'utf8'));
const only = process.env.P12_NUR ? process.env.P12_NUR.split(',') : null;
for (const [name, start, end] of ranges) {
  if (only && !only.includes(name)) continue;
  for (const run of [1, 2]) {
    const a = performance.now();
    const v = await store.listAggregatedEnergySlots({ start, end, bucketSeconds: 900, scopes: ['history', 'live'] });
    const ms = Math.round(performance.now() - a);
    console.log(`${name} lauf${run} ${v.length} ${sha(v)} ${ms}ms rss=${Math.round(process.memoryUsage().rss / 1048576)}MB`);
  }
}
await pool0.end();
