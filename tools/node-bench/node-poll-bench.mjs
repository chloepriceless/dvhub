// Vergleichsmessung: der echte Node-Poller (polling.js + transport-modbus.js aus dem DVhub-Image)
// pollt denselben Simulator mit derselben Config wie `dvhub poll-bench`. Nur lesend
// (DVHUB_READ_ONLY=1). Misst RSS/Heap/CPU/Takt-Latenz je 10 s und am Ende.
//   node node-poll-bench.mjs APPDIR CONFIG HOST PORT SECONDS
import path from 'node:path';
import os from 'node:os';
process.env.DVHUB_READ_ONLY = '1';
const [APP, CFG, HOST, PORT, SECS] = process.argv.slice(2);
const t0 = Date.now();
const rss0 = process.memoryUsage().rss;
const { loadConfigFile } = await import(path.join(APP, 'config-model.js'));
const { createPoller } = await import(path.join(APP, 'polling.js'));
const { createModbusTransport } = await import(path.join(APP, 'transport-modbus.js'));
const cfg = loadConfigFile(CFG).effectiveConfig;
const set = (e) => { if (e && typeof e === 'object') { e.host = HOST; e.port = Number(PORT); } };
set(cfg.victron); set(cfg.meter);
for (const b of ['points', 'controlWrite', 'dvControl']) for (const [k, e] of Object.entries(cfg[b] || {})) if (k !== 'negativePriceProtection') set(e);
const state = {
  meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
  victron: { errors: {}, updatedAt: 0 }, dvRegs: { 0: 0, 1: 0, 3: 0, 4: 0 },
  energy: { day: '', importWh: 0, exportWh: 0, costEur: 0, revenueEur: 0, lastTs: 0 }, ctrl: {},
};
const ring = []; const lat = []; let cycles = 0;
const poller = createPoller({
  state, getCfg: () => cfg, transport: createModbusTransport({}), pushLog: () => {},
  energyPath: path.join(os.tmpdir(), 'node-bench-energy.json'),
  onPollComplete: (s) => { ring.push(s); if (ring.length > 1800) ring.shift(); },
  epexNowNext: () => ({ current: { ct_kwh: 0 } }),
});
// Takt wie pollMeterWithBackoff, aber mit Zeitmessung je Durchlauf.
const pct = (a, p) => { const s = [...a].sort((x, y) => x - y); return s.length ? s[Math.min(s.length - 1, Math.round((s.length - 1) * p))] : 0; };
let cpu0 = process.cpuUsage(); let tStat = Date.now(); const all = [];
console.log(JSON.stringify({ event: 'start', node: process.version, rss_kb_start: Math.round(rss0 / 1024), rss_kb_after_load: Math.round(process.memoryUsage().rss / 1024), startup_ms: Date.now() - t0 }));
const end = Date.now() + Number(SECS) * 1000; let maxRss = 0;
while (Date.now() < end) {
  const s = process.hrtime.bigint();
  await poller.requestPoll();
  const us = Number(process.hrtime.bigint() - s) / 1000; lat.push(us); all.push(us); cycles += 1;
  if (Date.now() - tStat >= 10000) {
    const c = process.cpuUsage(cpu0); const m = process.memoryUsage(); maxRss = Math.max(maxRss, m.rss);
    console.log(JSON.stringify({ event: 'stats', t_s: Math.round((Date.now() - t0) / 1000), cycles, cycle_us_p50: Math.round(pct(lat, 0.5)), cycle_us_p95: Math.round(pct(lat, 0.95)), rss_kb: Math.round(m.rss / 1024), heap_kb: Math.round(m.heapUsed / 1024), cpu_pct: Math.round((c.user + c.system) / 10 / (Date.now() - tStat) * 100) / 100, meter_ok: state.meter.ok }));
    cpu0 = process.cpuUsage(); tStat = Date.now(); lat.length = 0; cycles = 0;
  }
  await new Promise((r) => setTimeout(r, 2000));
}
const m = process.memoryUsage(); const c = process.cpuUsage();
console.log(JSON.stringify({ event: 'end', seconds: Math.round((Date.now() - t0) / 1000), cycles: all.length, cycle_us_p50: Math.round(pct(all, 0.5)), cycle_us_p95: Math.round(pct(all, 0.95)), cycle_us_max: Math.round(Math.max(...all)), rss_kb: Math.round(m.rss / 1024), max_rss_kb_seen: Math.round(Math.max(maxRss, m.rss) / 1024), heap_kb: Math.round(m.heapUsed / 1024), cpu_ms_total: Math.round((c.user + c.system) / 1000), cpu_pct_avg: Math.round((c.user + c.system) / 10 / (Date.now() - t0) * 100) / 100 }));
process.exit(0);
