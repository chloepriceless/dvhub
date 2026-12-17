// PV-Strings an der DB-Kopie (Node @84694cce), NUR lesend (jede Nicht-SELECT-Anweisung bricht ab). Ausgabe je Schritt
// nur Anzahl, Prüfsumme und Zeit (keine Werte). Konfig erfunden, Reihen-IDs wie in der Kopie.
// Aufruf: TZ=Europe/Berlin node pv-strings-db-node.mjs <node-dvhub-dir> <pg-url>
import crypto from 'node:crypto';
const [W, url] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const pv = await import(`${W}/services/pv-strings/index.js`);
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
const cfg = JSON.parse(process.env.P12_PV_CFG);
let now = Date.parse('2026-12-01T10:00:00Z');
const store = createTelemetryStorePg(pool, {});
const svc = pv.createPvStringsService({ getCfg: () => cfg, pushLog: () => {}, fetchImpl: () => { throw new Error('kein Netz'); }, now: () => now, telemetryStore: store });
const t = () => performance.now();
async function step(name, f) {
  const a = t();
  const r = await f();
  console.log(`${name} ${r.n} ${sha(r.v)} ${Math.round(t() - a)}ms`);
}
await step('uebersicht-kalt', async () => { const v = await svc.overview({ wait: true }); return { n: v.sources.length, v }; });
now += 3600_000;
await step('uebersicht-warm', async () => { const v = await svc.overview({ wait: true }); return { n: v.sources.length, v }; });
for (const id of [...cfg.pvStrings.sources.map((s) => s.id), ...cfg.pvStrings.groups.map((g) => g.id)]) {
  await step(`csv-${id}`, async () => {
    const end = new Date(now).toISOString();
    const r = await svc.readSeries(id, { start: new Date(now - 730 * 86400000).toISOString(), end });
    const csv = pv.buildPvnodeCsv(r.rows, { timeZone: 'Europe/Berlin' });
    return { n: r.rows.length, v: csv };
  });
}
await step('mppt', async () => { const v = await svc.mpptOverview([1, 2]); return { n: v.length, v }; });
await step('mppt-csv', async () => {
  const r = await svc.readMpptSeries(1, { start: '2025-01-01T00:00:00.000Z', end: '2026-12-02T00:00:00.000Z' });
  return { n: r.rows.length, v: pv.buildMpptPvnodeCsv(r.rows, { timeZone: 'Europe/Berlin' }) };
});
await pool0.end();
