// Node-Seite des Historie-Vergleichs (P12): Node 84694cce rechnet über `createHistoryApiHandlers` an einer echten DB,
// misst die Zeit je Anfrage und legt die Antworten als JSON ab. Ergebnisse mit echten Daten bleiben lokal (nie einchecken).
// Aufruf: node historie-node.mjs <node-dvhub-dir> <postgres-url> <ausgabe.json> [kalt|warm]
import fs from 'node:fs';
const [W, url, outFile, mode = 'kalt'] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const { createTelemetryStorePg } = await import(`${W}/telemetry-store-pg.js`);
const { createHistoryRuntime, createHistoryApiHandlers } = await import(`${W}/history-runtime.js`);
const { storageEfficiencyCapability, loadStorageEfficiency } = await import(`${W}/services/inverter-efficiency/storage.js`);
const cfg = JSON.parse(fs.readFileSync(new URL('./historie-config.json', import.meta.url), 'utf8'));
const pool = new pg.Pool({ connectionString: url, max: 3 });
if (mode === 'kalt') await pool.query('TRUNCATE history_summary_cache');
const store = createTelemetryStorePg(pool, {});
await store.refreshLiveTables?.({ force: true });
const runtime = createHistoryRuntime({
  store,
  getPricingConfig: () => cfg.userEnergyPricing,
  getOptimizerConfig: () => cfg.optimizer,
  getApplicableValueSummary: () => cfg.applicableValueSummary,
  getCurrentDate: () => cfg.today,
  // wie server.js 2865–2875
  getSecondBatteryCapacityKwh: () => (Number(cfg.multiGx?.batteryCapacityWh) > 0 ? Number(cfg.multiGx.batteryCapacityWh) / 1000 : null),
  getForecastConfig: () => cfg.forecast || {},
  getStorageEfficiency: async ({ from, toExclusive, capacityKwhForDay }) => {
    const capability = storageEfficiencyCapability(cfg);
    if (!capability.measurable) return { capability, totals: null };
    const totals = await loadStorageEfficiency(pool, { from, toExclusive, capacityKwhForDay });
    return { capability, totals };
  },
});
const api = createHistoryApiHandlers({
  historyRuntime: runtime, historyImportManager: null, telemetryEnabled: true, defaultBzn: 'DE-LU', appVersion: 'vergleich',
  getSolarMarketValueSummary: async ({ year }) => (await store.listSolarMarketValuesForYear({ year }))?.summary
    ?? { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} },
});
const out = [];
for (const q of cfg.anfragen) {
  // DVHUB_P12_REPEAT=n: n−1 Vorläufe je Anfrage (warme Verbindungen und Puffer), gemessen wird der letzte.
  for (let i = 1; i < Number(process.env.DVHUB_P12_REPEAT || 1); i++) {
    try { await api[q.fn](q.args); } catch { /* wie unten */ }
  }
  const t0 = process.hrtime.bigint();
  let res;
  try { res = await api[q.fn](q.args); } catch (e) { res = { status: 'throw', body: String(e?.message || e) }; }
  const ms = Number(process.hrtime.bigint() - t0) / 1e6;
  out.push({ fn: q.fn, args: q.args, ms: Math.round(ms), status: res.status, body: JSON.parse(JSON.stringify(res.body ?? null)) });
  process.stderr.write(`${q.fn} ${JSON.stringify(q.args)} ${res.status} ${Math.round(ms)} ms\n`);
}
fs.writeFileSync(outFile, JSON.stringify(out));
await pool.end();
