// Wirkungsgrad-Tagesjobs und Kurve an der DB-Kopie (Node @84694cce), OHNE zu schreiben: SELECTs gehen an die Datenbank,
// die INSERTs (Upserts) werden nur aufgezeichnet. Ausgabe je Tag nur Anzahl, Prüfsumme und Zeit (keine Werte).
// Aufruf: TZ=Europe/Berlin node wirkungsgrad-db-node.mjs <node-dvhub-dir> <pg-url>
import crypto from 'node:crypto';
const [W, url] = process.argv.slice(2);
const pg = (await import(`${W}/node_modules/pg/lib/index.js`)).default;
const daily = await import(`${W}/services/inverter-efficiency/daily.js`);
const storage = await import(`${W}/services/inverter-efficiency/storage.js`);
const calib = await import(`${W}/services/inverter-efficiency/calibrator.js`);
const pool = new pg.Pool({ connectionString: url, max: 2 });
const sha = (v) => crypto.createHash('sha256').update(JSON.stringify(v)).digest('hex').slice(0, 16);
let rec = [];
const db = {
  async query(sql, params) {
    if (/^\s*INSERT/.test(sql)) { rec.push(params); return { rows: [] }; }
    return pool.query(sql, params);
  },
};
await pool.query('SET statement_timeout = 120000');
const cfg = { manufacturer: 'victron' };
const opts = { getDb: () => db, getCfg: () => cfg, pushLog: () => {} };
const d = daily.createInverterEfficiencyDaily(opts);
const s = storage.createStorageEfficiencyDaily(opts);
const days = (process.env.P12_DAYS || '2026-03-26,2026-03-29,2026-06-15,2026-10-25,2026-11-15,2026-11-24,2026-11-25,2026-11-30').split(',');
for (const day of days) {
  for (const [name, job] of [['wr', d], ['speicher', s]]) {
    rec = [];
    const t = performance.now();
    await job.computeDay(db, day);
    console.log(`${name} ${day} ${rec.length} ${sha(rec)} ${Math.round(performance.now() - t)}ms`);
  }
}
const c = calib.createInverterCurveCalibrator({ getDb: () => db, getCfg: () => cfg, filePath: null });
for (const now of ['2026-12-01T10:00:00Z', '2026-11-20T10:00:00Z', '2026-07-01T10:00:00Z']) {
  const t = performance.now();
  const r = await c.refresh({ now: new Date(now) });
  const { computedAt, ...curve } = r.curve;
  console.log(`kurve ${now} ${curve.status} ${curve.points.length} ${sha(curve)} ${Math.round(performance.now() - t)}ms`);
}
await pool.end();
