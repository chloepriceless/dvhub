// Referenzwerte der Abregelungs-Rechnung aus Node @84694cce. Aufruf (Node 22, im Wegwerf-Worktree):
//   node crates/dvhub-actuators/tools/curtailment-referenz.mjs <node-worktree>/dvhub crates/dvhub-actuators/tests/data/curtailment-referenz.json
import fs from 'node:fs';
const base = process.argv[2];
const sp = await import(`${base}/services/curtailment/solar-position.js`);
const cal = await import(`${base}/services/curtailment/calibration.js`);
const idx = await import(`${base}/services/curtailment/index.js`);
let seed = 12345;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const lat = 52.52, lon = 13.405, kWp = 24.2;
const start = Date.UTC(2026, 4, 20); // 20.05.2026
const days = 40;
const ghiRows = [], pvRows = [], priceRows = [];
for (let d = 0; d < days; d++) {
  for (let h = 0; h < 24; h++) {
    const ts = start + d * 86400000 + h * 3600000;
    const elev = sp.solarElevationDeg(lat, lon, new Date(ts + 1800000));
    const clear = Math.max(0, 1000 * Math.sin(Math.max(0, elev) * Math.PI / 180));
    const ghi = Math.round(clear * (0.4 + 0.6 * rnd()));
    const src = (d % 7 === 3) ? 'open_meteo_archive' : 'loxone_measured';
    ghiRows.push({ ts_utc: new Date(ts).toISOString(), ghi_wm2: ghi, temperature_c: Math.round(10 + 15 * rnd()), source: src, resolution_seconds: 3600 });
    if (d % 5 === 0) ghiRows.push({ ts_utc: new Date(ts).toISOString(), ghi_wm2: ghi + 7, temperature_c: 20, source: 'open_meteo_archive', resolution_seconds: 3600 });
    for (let q = 0; q < 4; q++) {
      const t = ts + q * 900000;
      if (d % 9 === 2 && q === 1) ghiRows.push({ ts_utc: new Date(t).toISOString(), ghi_wm2: ghi + 13, temperature_c: 18, source: 'loxone_measured', resolution_seconds: 900 });
      const pvW = Math.min(17000, ghi * kWp * 0.8 * (0.85 + 0.15 * rnd()));
      const neg = (d % 6 === 1) && h >= 10 && h <= 14;
      const throttled = neg ? pvW * 0.3 : pvW;
      pvRows.push({ slot_start_utc: new Date(t).toISOString(), value_num: Math.round(throttled / 4) / 1000 });
      if (q === 0 && d % 11 === 4) pvRows.push({ slot_start_utc: new Date(t).toISOString(), value_num: 99 });
      priceRows.push({ ts_utc: new Date(t).toISOString(), value_num: neg ? -1.5 - rnd() : 5 + 10 * rnd() });
    }
  }
}
const out = { lat, lon, kWp, ghiRows, pvRows, priceRows, results: {} };
for (const primary of ['measured', 'archive']) {
  const g = idx.buildGhiIndex(ghiRows, { primary });
  const dirty = idx.buildDirtyDays(priceRows);
  const actual = idx.buildActualByTs(pvRows);
  const samples = idx.buildSamples({ actualByTs: actual, ghiByHour: g, dirtyDays: dirty, kWp, lat, lon });
  const fit = cal.calibrate(samples);
  const pAc = fit.pAcRatedByArray.get('total');
  const res = idx.computeCurtailment({ priceRows, actualByTs: actual, ghiByHour: g, bins: fit.bins, pAcRated: pAc, kWp, lat, lon });
  const bins2 = new Map([...fit.bins].filter((_, i) => i % 3 !== 0).map(([k, b], i) => [k, i === 0 ? { ...b, trusted: false } : b]));
  const res2 = idx.computeCurtailment({ priceRows, actualByTs: actual, ghiByHour: g, bins: bins2, pAcRated: pAc, kWp, lat, lon });
  out.results[primary] = {
    fallbackKeys: [...bins2.keys()], fallbackUntrusted: [...bins2.keys()][0], curtailmentFallback: res2,
    byHour: g.byHour.size, bySlot: g.bySlot.size,
    dirty: [...dirty].sort(), actualN: actual.size,
    samplesN: samples.length, samplesHead: samples.slice(0, 3),
    sumActualW: samples.reduce((a, s) => a + s.actualW, 0),
    bins: [...fit.bins.entries()].map(([k, b]) => ({ k, ...b })),
    pAc, hash: idx.calibrationInputsHash({ kWp, samples }), curtailment: res,
  };
}
out.elev = [[52.52, 13.405, Date.UTC(2026, 5, 21, 11, 0, 0)], [48.1, 11.6, Date.UTC(2026, 11, 8, 7, 30, 15)], [-33.9, 18.4, Date.UTC(2027, 0, 1, 0, 0, 0)], [52.52, 13.405, Date.UTC(2026, 2, 29, 23, 59, 59)]]
  .map(([a, b, t]) => ({ lat: a, lon: b, t, e: sp.solarElevationDeg(a, b, new Date(t)), band: sp.elevationBand(sp.solarElevationDeg(a, b, new Date(t))) }));
out.median = [cal.median([3, 1, 2]), cal.median([4, 1, 3, 2]), cal.percentile([5, 1, 4, 2, 3], 0.99), cal.percentile([5, 1, 4, 2, 3], 0.5)];
const zp = Array.from({ length: 30 }, (_, i) => ({ ts: 1000 * (30 - i), x: 100 + 20 * i, y: (100 + 20 * i) * 0.8 + (i === 7 ? 500 : (rnd() - 0.5) * 10) }));
out.zero = { pts: zp, fit: cal.fitZeroIntercept(zp) };
out.would = [cal.estimateWouldHaveW({ ghi: 800, slope: 0.8, kWp: 24.2, ambientC: 30, pAcRated: 15000 }), cal.estimateWouldHaveW({ ghi: 800, slope: 0.8, kWp: 24.2, ambientC: null, pAcRated: null })];
out.latest = idx.latestGenerationBins([{ inputs_hash: 'a', updated_at: '2026-06-01T00:00:00Z' }, { inputs_hash: 'b', updated_at: '2026-07-01T00:00:00Z' }, { inputs_hash: 'b', updated_at: '2026-06-15T00:00:00Z' }]).map((r) => r.updated_at);
fs.writeFileSync(process.argv[3], JSON.stringify(out));
console.log(JSON.stringify(out.results.measured.curtailment), out.results.measured.samplesN, out.results.measured.bins.length, out.results.measured.hash);
