// test/curtailment-month-cache.test.js — Abregelung mit Monatsablage wie die übrigen Kennzahlen (Christin 05.12.2026).
// Die Jahresansicht rechnete die Abregelung bei jedem Aufruf über das ganze Jahr neu (.60: ~7 s von ~11 s).
// Jetzt: abgeschlossene Monate einmal rechnen und ablegen; Prüfwert aus PV/Preisen (Historie), GHI,
// Kalibrierung, Anlagengröße und Ort. Ergebnis wie ohne Ablage.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { createCurtailmentService, CURTAIL_CACHE_VERSION } from '../services/curtailment/index.js';
import { createHistoryRuntime } from '../history-runtime.js';

const START = Date.UTC(2026, 3, 1);           // 1. April 2026 (UTC)
const MAY = '2026-05-01T00:00:00.000Z';
const JUNE = '2026-06-01T00:00:00.000Z';
function daten(tage = 61) {
  const pv = [], price = [], ghi = [];
  for (let i = 0; i < tage * 96; i++) {
    const t = START + i * 900000;
    const ts = new Date(t).toISOString();
    const h = (t % 86400000) / 3600000;
    const g = h > 4 && h < 18 ? Math.max(0, 900 * Math.sin(((h - 4) / 14) * Math.PI)) : 0;
    const neg = (i % 97) < 6 && h > 8 && h < 15;
    pv.push({ slot_start_utc: ts, value_num: (g * 24.2 * 0.8 / 4000) * (neg ? 0.3 : 0.9 + ((i * 7919) % 100) / 1000) });
    price.push({ ts_utc: ts, value_num: neg ? -1.5 : 8 });
    if (i % 4 === 0) ghi.push({ ts_utc: ts, ghi_wm2: g, temperature_c: 15, source: 'open_meteo_archive', resolution_seconds: 3600 });
  }
  return { pv, price, ghi };
}

function storeMit(d) {
  const reads = [];
  let bins = [];
  const inWin = (rows, key, a, b) => rows.filter((r) => r[key] >= a && r[key] < b);
  // Nachbildung von md5(string_agg(… ORDER BY ts_utc, source)) je Abschnitt.
  const buckets = (rows, bounds) => {
    const m = new Map();
    for (const r of [...rows].sort((x, y) => (x.ts_utc < y.ts_utc ? -1 : x.ts_utc > y.ts_utc ? 1 : String(x.source).localeCompare(String(y.source))))) {
      const i = bounds.findIndex((b, k) => k + 1 < bounds.length && r.ts_utc >= b && r.ts_utc < bounds[k + 1]);
      if (i < 0) continue;
      const e = m.get(i + 1) || { section: i + 1, n: 0, parts: [] };
      e.n += 1; e.parts.push([Date.parse(r.ts_utc), r.ghi_wm2, r.temperature_c, r.source, r.resolution_seconds].map((v) => (v == null ? '~' : String(v))).join(':'));
      m.set(i + 1, e);
    }
    return [...m.values()].map((e) => ({ section: e.section, n: e.n, h: createHash('md5').update(e.parts.join(',')).digest('hex') }));
  };
  return {
    reads,
    async query(sql, params) {
      if (sql.includes('width_bucket')) {
        const bounds = params[0].map((b) => new Date(b).toISOString());
        return { rows: sql.includes('weather_observed') ? buckets(d.ghi, bounds) : [] };
      }
      if (sql.includes('energy_slots_15m')) { reads.push(params[0]); return { rows: inWin(d.pv, 'slot_start_utc', params[0], params[1]) }; }
      if (sql.includes('timeseries_samples')) return { rows: inWin(d.price, 'ts_utc', params[0], params[1]) };
      if (sql.includes('weather_observed')) return { rows: inWin(d.ghi, 'ts_utc', params[0], params[1]) };
      return { rows: [] };
    },
    async upsertCalibrationBins(rows) { bins = rows.map((r) => ({ ...r })); return { written: rows.length }; },
    async getCalibrationBins() { return bins; },
    setSlope(f) { bins = bins.map((b) => ({ ...b, slope: b.slope == null ? null : b.slope * f })); },
  };
}
function cacheMit() {
  const m = new Map();
  return { m, puts: 0, get: async (prefix) => new Map([...m].filter(([k]) => k.startsWith(prefix))), async put(k, fp, payload) { this.puts += 1; m.set(k, { fingerprint: fp, payload }); } };
}
const cfg = () => ({ forecast: { location: { latitude: 48.1, longitude: 9.4 } }, userEnergyPricing: { totalKwp: 24.2 } });
const APRIL = [{ startUtc: new Date(START).toISOString(), endUtc: MAY, dataFp: 'april-1' }];

async function svcMit(d) {
  const store = storeMit(d);
  const svc = createCurtailmentService({ getCfg: cfg, pushLog: () => {} }, { store, deps: { yieldOpts: { budgetMs: 50 } } });
  const r = await svc.recalibrate({ calFrom: '2026-04-01', calTo: '2026-06-01' });
  assert.equal(r.ok, true);
  return { store, svc };
}
const gleich = (a, b) => {
  for (const k of ['negSlots', 'computedSlots', 'fallbackSlots', 'skippedSlots']) assert.equal(a[k], b[k], k);
  for (const k of ['curtailedKwh', 'expectedKwh']) assert.ok(Math.abs(a[k] - b[k]) <= 0.011, `${k}: ${a[k]} ≠ ${b[k]}`);
};

test('Abregelung: mit Monatsablage wie ohne; warm wird der abgelegte Monat nicht mehr gelesen', async () => {
  const d = daten();
  const { store, svc } = await svcMit(d);
  const ohne = await svc.computeForRange({ from: START, to: JUNE });
  assert.ok(ohne.ok && ohne.negSlots > 50 && ohne.curtailedKwh > 1, 'Testdaten tragen');
  const cache = cacheMit();
  store.reads.length = 0;
  const kalt = await svc.computeForRange({ from: START, to: JUNE, sections: APRIL, cache });
  gleich(kalt, ohne);
  assert.equal(cache.puts, 1);
  assert.ok([...cache.m.keys()].every((k) => k.startsWith(`curtail|v${CURTAIL_CACHE_VERSION}|`)));
  store.reads.length = 0;
  const warm = await svc.computeForRange({ from: START, to: JUNE, sections: APRIL, cache });
  gleich(warm, ohne);
  assert.deepEqual(store.reads, [MAY], 'nur der Mai (nicht abgelegt) wird gelesen');
  assert.equal(cache.puts, 1, 'nichts neu abgelegt');
});

test('Abregelung: geänderte PV/Preise, GHI oder Kalibrierung → Monat neu gerechnet', async () => {
  const d = daten();
  const { store, svc } = await svcMit(d);
  const cache = cacheMit();
  await svc.computeForRange({ from: START, to: JUNE, sections: APRIL, cache });

  store.reads.length = 0;
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'neuer Prüfwert der Historie');

  d.ghi[100] = { ...d.ghi[100], ghi_wm2: d.ghi[100].ghi_wm2 + 50 }; // nachgereichtes Archiv
  store.reads.length = 0;
  const neuGhi = await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'GHI geändert');
  gleich(neuGhi, await svc.computeForRange({ from: START, to: JUNE }));

  // Codex 97b3da64 P2: gleiche Summen, andere Lage — Stunden vertauscht bzw. Auflösung geändert.
  const pos = d.ghi.findIndex((r) => r.ghi_wm2 > 300);
  const g1 = d.ghi[pos].ghi_wm2; d.ghi[pos] = { ...d.ghi[pos], ghi_wm2: d.ghi[pos + 1].ghi_wm2 }; d.ghi[pos + 1] = { ...d.ghi[pos + 1], ghi_wm2: g1 };
  store.reads.length = 0;
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'Stunden vertauscht');
  d.ghi[pos] = { ...d.ghi[pos], resolution_seconds: 900, source: 'loxone_measured' };
  store.reads.length = 0;
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'Quelle/Auflösung geändert');
  d.ghi[pos] = { ...d.ghi[pos], resolution_seconds: 3600 };
  store.reads.length = 0;
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'nur Auflösung geändert');

  // Codex 2b8d0dd2 P2: leere Werte behalten ihre Stelle (NULL/20 ≠ 20/NULL).
  d.ghi[pos] = { ...d.ghi[pos], ghi_wm2: null, temperature_c: 20 };
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  d.ghi[pos] = { ...d.ghi[pos], ghi_wm2: 20, temperature_c: null };
  store.reads.length = 0;
  await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'Strahlung und Temperatur getauscht, je einmal leer');

  store.setSlope(1.2); // neue Kalibrierung
  store.reads.length = 0;
  const neuKal = await svc.computeForRange({ from: START, to: JUNE, sections: [{ ...APRIL[0], dataFp: 'april-2' }], cache });
  assert.equal(store.reads[0], APRIL[0].startUtc, 'Kalibrierung geändert');
  gleich(neuKal, await svc.computeForRange({ from: START, to: JUNE }));
});

test('Abregelung: kaputter Eintrag oder Lücke in den Abschnitten → richtig ohne Ablage', async () => {
  const d = daten();
  const { svc } = await svcMit(d);
  const ohne = await svc.computeForRange({ from: START, to: JUNE });
  const cache = cacheMit();
  await svc.computeForRange({ from: START, to: JUNE, sections: APRIL, cache });
  for (const [k, e] of cache.m) cache.m.set(k, { ...e, payload: Buffer.from('{"kaputt":', 'utf8') });
  gleich(await svc.computeForRange({ from: START, to: JUNE, sections: APRIL, cache }), ohne);
  const luecke = [{ startUtc: MAY, endUtc: JUNE, dataFp: 'x' }]; // beginnt nicht am Fensteranfang
  gleich(await svc.computeForRange({ from: START, to: JUNE, sections: luecke, cache }), ohne);
});

test('Historie Jahr: Abregelung bekommt die abgeschlossenen Monate und die Ablage, Monat nicht', async () => {
  const calls = [];
  const curtail = { async computeForRange(args) { calls.push(args); return { ok: true, negSlots: 0, computedSlots: 0, fallbackSlots: 0, curtailedKwh: 0 }; } };
  const slots = [];
  for (let t = Date.UTC(2026, 0, 1); t < Date.UTC(2026, 8, 5); t += 6 * 3600_000) {
    slots.push({ ts: new Date(t).toISOString(), importKwh: 1, exportKwh: 0.5, gridKwh: 0.5, pvKwh: 2, pvAcKwh: 2, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 2.5,
      solarDirectUseKwh: 1.5, solarToBatteryKwh: 0, solarToGridKwh: 0.5, gridDirectUseKwh: 1, gridToBatteryKwh: 0, batteryDirectUseKwh: 0, batteryToGridKwh: 0, selfConsumptionKwh: 1.5,
      sourceKind: 'local_live', sourceKinds: ['local_live'], estimated: false, incomplete: false, estimatedSeriesCount: 0, incompleteSeriesCount: 0, estimatedSeriesKeys: [], incompleteSeriesKeys: [] });
  }
  const cache = new Map();
  const store = {
    listMaterializedEnergySlots: ({ start, end }) => slots.filter((s) => s.ts >= start && s.ts < end).map((s) => ({ ...s })),
    listAggregatedEnergySlots: ({ start, end }) => slots.filter((s) => s.ts >= start && s.ts < end).map((s) => ({ ...s })),
    listPriceSlots: () => [],
    historySectionFingerprints: async ({ boundaries }) => boundaries.slice(1).map((b) => ({ slotRows: 1, fp: `fp-${b}` })),
    getHistoryCacheEntries: async (prefix) => new Map([...cache].filter(([k]) => k.startsWith(prefix))),
    putHistoryCacheEntry: async (k, fp, payload) => { cache.set(k, { fingerprint: fp, payload }); },
  };
  const runtime = createHistoryRuntime({
    store,
    getPricingConfig: () => ({ pvPlants: [{ kwp: 14.4, commissionedAt: '2023-04-01' }] }),
    getOptimizerConfig: () => ({}),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: {}, getApplicableValueCtKwh: () => null }),
    getCurrentDate: () => '2026-09-05',
    getCurtailmentService: () => curtail,
  });
  await runtime.getSummary({ view: 'year', date: '2026-09-05' });
  assert.equal(calls.length, 1);
  const { sections, cache: c } = calls[0];
  assert.equal(sections?.length, 8, 'Jan–Aug abgeschlossen');
  assert.equal(sections[0].startUtc, calls[0].from, 'beginnt am Fensteranfang');
  assert.ok(sections.every((s, i) => i === 0 || s.startUtc === sections[i - 1].endUtc), 'lückenlos');
  assert.ok(sections.every((s) => typeof s.dataFp === 'string' && s.dataFp.length > 10), 'Prüfwert der Historie');
  assert.equal(typeof c?.get, 'function');
  calls.length = 0;
  await runtime.getSummary({ view: 'month', date: '2026-08-15' });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].sections, undefined, 'Monat rechnet direkt');
});
