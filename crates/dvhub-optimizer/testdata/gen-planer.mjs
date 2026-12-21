// Golden-Fälle für den internen Planer (Node 84694cce, `services/optimizer/*`): battery-model, confidence-gate,
// forecast-normalizer, cost-model, multi-day, heuristic-optimizer, milp-battery-optimizer (mit HiGHS-Spion: LP-Text,
// Status, Zielwert, Spalten), index.js `estimateNetCost`/`applyDvForecastLogic` und ein Ganzlauf des echten
// Optimierer-Dienstes (`createOptimizerService`, primarySource internal/best ohne EOS) → lastSchedule + Regeln.
//   HIGHS_REAL=<ref>/dvhub/node_modules/highs/build/highs.mjs \
//   node --import ./highs-spy/register.mjs gen-planer.mjs <node-ref> <ausgabe.jsonl> [anzahl]
import fs from 'node:fs';
import crypto from 'node:crypto';
const ref = process.argv[2];
const out = process.argv[3];
const n = Number(process.argv[4] || 60);
const S = `${ref}/dvhub/services/optimizer`;
const bm = await import(`${S}/battery-model.js`);
const cg = await import(`${S}/confidence-gate.js`);
const fn = await import(`${S}/forecast-normalizer.js`);
const cm = await import(`${S}/cost-model.js`);
const md = await import(`${S}/multi-day.js`);
const ho = await import(`${S}/heuristic-optimizer.js`);
const mb = await import(`${S}/milp-battery-optimizer.js`);
const idx = await import(`${S}/index.js`);
const mt = await import(`${S}/mispel-tracker.js`);

// mulberry32 (32-Bit-Ganzzahlen; die LCG der anderen Generatoren verliert in Doubles Stellen und wiederholt sich).
let seed = 909;
const rnd = () => {
  seed = (seed + 0x6d2b79f5) | 0;
  let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const pick = (a) => a[Math.floor(rnd() * a.length)];
const maybe = (v, p = 0.5) => (rnd() < p ? v : undefined);
const r2 = (x) => Math.round(x * 100) / 100;
const iso = (ms) => new Date(ms).toISOString();
const STARTS = ['2026-12-09T14:00:00Z', '2026-12-09T05:15:00Z', '2026-06-21T03:45:00Z', '2026-10-24T20:00:00Z',
  '2026-03-28T21:30:00Z', '2026-07-01T10:00:00Z'].map(Date.parse);
const lines = [];
const emit = (f, args, outv) => lines.push(JSON.stringify({ fn: f, args, out: outv === undefined ? { $undefined: true } : outv }));

// Prognose wie buildForecastResponse(): Preis 15 min, PV 15 min, Last 1 h oder 15 min.
function forecast(start, N, kind) {
  const price = [], pv = [], load = [];
  const pvPeak = pick([0, 2000, 8000, 15000, 27000]);
  const confMode = pick(['hoch', 'tief', 'mix', 'mitte']);
  const conf = () => (confMode === 'hoch' ? r2(0.75 + rnd() * 0.25) : confMode === 'tief' ? r2(0.2 + rnd() * 0.3)
    : confMode === 'mitte' ? r2(0.5 + rnd() * 0.2) : r2(0.2 + rnd() * 0.8));
  const flat = kind === 'flach' ? pick([10, 25, -3]) : null;
  for (let i = 0; i < N; i++) {
    const ts = start + i * 900_000;
    const h = new Date(ts).getUTCHours() + new Date(ts).getUTCMinutes() / 60;
    let ct = flat ?? r2(8 + 14 * Math.sin((h - 6) / 24 * 2 * Math.PI) + (rnd() - 0.5) * 12);
    if (kind === 'negativ' && h > 9 && h < 15) ct = r2(-5 - rnd() * 55);
    price.push({ start: iso(ts), end: iso(ts + 900_000), ctKwh: ct, confidence: conf() });
    const sun = Math.max(0, Math.sin((h - 6) / 12 * Math.PI));
    pv.push({ start: iso(ts), end: iso(ts + 900_000), powerW: Math.round(pvPeak * sun * (0.6 + 0.4 * rnd())), confidence: conf() });
  }
  const loadRes = pick(['1h', '1h', '15min']);
  const step = loadRes === '1h' ? 3_600_000 : 900_000;
  const loadStart = start - (loadRes === '1h' ? start % 3_600_000 : 0);
  const loadN = Math.ceil((N * 900_000) / step) - (rnd() < 0.2 ? 2 : 0);
  for (let i = 0; i < loadN; i++) {
    const ts = loadStart + i * step;
    load.push({ start: iso(ts), end: iso(ts + step), powerW: Math.round(200 + rnd() * pick([600, 2500, 6000])), confidence: conf() });
  }
  return { meta: {}, price: { resolution: '15min', slots: price }, pv: { resolution: '15min', slots: pv }, load: { resolution: loadRes, slots: load } };
}
function battery() {
  const capacityWh = pick([5000, 10000, 20000, 77000]);
  const maxChargeW = pick([3000, 5000, 11000, 24000]);
  return {
    capacityWh, maxSocPct: pick([100, 100, 90, 80]), maxChargeW, maxDischargeW: pick([maxChargeW, 3000, 8000]),
    currentSocPct: pick([r2(rnd() * 100), 5, 50, 95, 100, 0]), minSocPct: pick([5, 10, 20, 30])
  };
}
const PRICING = [undefined, {}, { mode: 'fixed', fixedGrossImportCtKwh: 31.5 }, { mode: 'fixed' },
  { mode: 'dynamic', dynamicComponents: { energyMarkupCtKwh: 2.1, gridChargesCtKwh: 9.26, leviesAndFeesCtKwh: 3.1, vatPct: 19 } },
  { mode: 'dynamic', dynamicComponents: { gridChargesCtKwh: 11, vatPct: 7 } }];

// --- reine Bausteine ----------------------------------------------------------------------------------------------
for (let i = 0; i < n * 3; i++) {
  const b = battery();
  const N = pick([1, 4, 8, 20]);
  const schedule = Array.from({ length: N }, (_, k) => ({ ts: 1_000 + k * 900_000, powerW: Math.round((rnd() - 0.5) * 2 * pick([1000, 5000, 30000])), dtHours: pick([0.25, 0.25, 1, 0]) }));
  const p = { initialSocPct: b.currentSocPct, capacityWh: b.capacityWh, roundTripEfficiency: maybe(pick([0.92, 0.85, 1])),
    maxChargeW: maybe(b.maxChargeW, 0.8), maxDischargeW: maybe(b.maxDischargeW, 0.8), minSocPct: maybe(b.minSocPct, 0.8), maxSocPct: maybe(b.maxSocPct, 0.8), schedule };
  emit('simulateSoc', [p], bm.simulateSoc(p));
  const base = { minSocPct: b.minSocPct, maxSocPct: b.maxSocPct, maxChargeW: b.maxChargeW, maxDischargeW: b.maxDischargeW };
  const c = pick([0, 0.3, 0.5, 0.55, 0.56, 0.6, 0.65, 0.7, 0.9, r2(rnd())]);
  emit('applyConfidenceGating', [base, c], cg.applyConfidenceGating(base, c));
  const csArgs = [r2((rnd() - 0.3) * 40), {
    type: pick(['dynamic', 'fixed', 'mixed']), fixedCtKwh: 30, minCtKwh: maybe(20), netzentgeltCtKwh: maybe(8),
    vatPct: maybe(pick([19, 7])), feedInMode: pick(['fixed', 'spot']), feedInCtKwh: maybe(pick([7.78, 0])), feedInSpotFactor: maybe(0.9)
  }, { enabled: pick([true, false]), reductionCtKwh: maybe(2) }];
  emit('computeSlotCosts', csArgs, cm.computeSlotCosts(...csArgs));
}
// Eine Zeile je Fall („kette“): Eingaben einmal, dazu die Node-Ergebnisse jeder Stufe. Der Rust-Test baut die Eingaben
// der nächsten Stufe aus den Node-Ergebnissen der vorigen (Fehler bleiben ihrer Stufe zugeordnet). LP-Text als SHA-256
// (Länge dazu), voll nur in den ersten drei Fällen.
for (let i = 0; i < n; i++) {
  const start = pick(STARTS);
  const fc = forecast(start, pick([4, 13, 96, 200]), pick(['normal', 'negativ', 'flach']));
  const norm = fn.normalizeForecast(fc);
  const cfg = { userEnergyPricing: pick(PRICING), optimizer: { timezone: maybe('Europe/Berlin', 0.3), tariff: maybe({ feedInMode: maybe(pick(['spot', 'SPOT', 'fixed'])), feedInCtKwh: maybe(8.1), feedInSpotFactor: maybe(0.95) }) } };
  const av = maybe(6.5, 0.3);
  const enriched = cm.enrichPriceSlotsWithCosts(norm.price.slots, cfg, av != null ? { applicableValueCtKwh: av } : {});
  const b = battery();
  const opts = { timeZone: pick(['Europe/Berlin', 'Europe/London']), nowMs: start + pick([0, 3_600_000 * 5]) };
  const mdIn = [pick([7.78, 0, 30]), pick([30, 10, 45]), pick([0.92, 0.85])];
  const conf = fn.averageSlotConfidence([...norm.pv.slots, ...enriched]);
  const gate = cg.applyConfidenceGating(b, conf);
  const raw = rnd() < 0.2;
  const flags = { allowGridCharge: maybe(pick([true, false]), 0.8), allowGridDischarge: maybe(pick([true, false]), 0.8) };
  const hArgs = { priceSlots: raw ? norm.price.slots : enriched, pvSlots: norm.pv.slots, loadSlots: norm.load.slots,
    batteryModel: b, confidenceGate: gate, ...flags };
  globalThis.__highsLog = [];
  const milp = await mb.buildMilpSchedule(hArgs);
  const highs = globalThis.__highsLog.map((h, k) => ({ status: h.status, objective: h.objective, lpLen: h.lp.length,
    lpSha: crypto.createHash('sha256').update(h.lp).digest('hex'), ...(i < 3 && k === 0 ? { lp: h.lp } : {}) }));
  const nowSave = Date.now;
  Date.now = () => opts.nowMs;
  const dv = idx.applyDvForecastLogic(norm, {}, () => ({}));
  Date.now = nowSave;
  const eosLike = (milp ?? []).map((s, k) => (k % 2 ? { ...s, gridSetpointW: Math.round((rnd() - 0.5) * 8000) } : s));
  emit('kette', [{ fc, cfg, av: av ?? null, battery: b, opts, mdIn, raw, flags, eosLike }], {
    norm, avgPv: fn.averageSlotConfidence(norm.pv.slots), agg: fn.aggregateTo1h(norm.price.slots, 'ctKwh'),
    enriched, strompreis: cm.toEosStrompreisArray(enriched),
    multiDay: md.assessMultiDayHold(norm.pv.slots, norm.load.slots, b.capacityWh, ...mdIn, opts),
    confidence: conf, gate, heuristic: ho.buildHeuristicSchedule(hArgs), milp, highs, dv,
    costMilp: idx.estimateNetCost(milp ?? [], enriched, norm.pv.slots, norm.load.slots),
    costEos: idx.estimateNetCost(eosLike, norm.price.slots, norm.pv.slots, norm.load.slots)
  });
}
// MiSpeL: isGridChargeProfitable mit gesetztem Jahresstand.
for (let i = 0; i < 12; i++) {
  const mode = pick(['none', 'pauschal', 'abgrenzung', undefined]);
  const state = { optimizer: {} };
  const mcfg = { optimizer: { mispel: { mode, pvKwp: maybe(pick([5, 10])) } }, forecast: maybe({ pv: { totalKwp: 8 } }) };
  const tr = mt.createMispelTracker(state, () => mcfg, () => {});
  const feedWh = pick([0, 2_000_000, 9_000_000]);
  const wdWh = pick([0, 500_000, 8_000_000]);
  tr.update(feedWh, wdWh);
  const ct = r2(rnd() * 40);
  emit('mispel', [{ mode, cfg: mcfg, feedInWh: feedWh, gridWithdrawalWh: wdWh, importCtKwh: ct }],
    { state: { ...tr.getState(), lastUpdateAt: null, lastResetYear: null }, check: tr.isGridChargeProfitable(ct) });
}

// --- Ganzlauf: echter Optimierer-Dienst ohne EOS ----------------------------------------------------------------
for (let i = 0; i < n; i++) {
  const start = pick(STARTS);
  const fc = forecast(start, pick([8, 96, 192, 210]), pick(['normal', 'normal', 'negativ', 'flach']));
  const b = battery();
  const mispelMode = pick(['none', 'none', 'pauschal']);
  const opt = {
    enabled: true, strategy: maybe(pick(['heuristic', 'auto', 'milp'])), primarySource: maybe(pick(['internal', 'best'])),
    batteryCapacityWh: maybe(b.capacityWh, 0.9), maxChargeW: maybe(b.maxChargeW, 0.9), maxDischargeW: maybe(b.maxDischargeW, 0.9),
    minSocPct: maybe(b.minSocPct, 0.4), hardFloorSocPct: maybe(pick([5, 12]), 0.5), maxSocPct: maybe(b.maxSocPct, 0.7),
    roundTripEfficiency: maybe(pick([0.92, 0.85])), allowGridCharge: maybe(pick([true, false]), 0.8),
    allowGridDischarge: maybe(pick([true, false]), 0.8), gridChargeWithoutMispel: maybe(true, 0.15),
    mispel: { mode: mispelMode }, eosProxy: { enabled: false }, tariff: maybe({ feedInMode: pick(['spot', 'fixed']) }, 0.5)
  };
  const cfg = { optimizer: opt, schedule: { timezone: pick(['Europe/Berlin', 'Europe/Berlin', 'Europe/London']) }, userEnergyPricing: pick(PRICING) };
  const soc = maybe(b.currentSocPct, 0.9);
  const locked = rnd() < 0.15;
  const logs = [];
  const state = { victron: { soc }, schedule: { rules: [], config: {} }, forecast: {}, log: [] };
  const nowSave = Date.now;
  const nowMs = start + 60_000;
  Date.now = () => nowMs;
  const ctx = {
    state, getCfg: () => cfg, pushLog: (k, d) => logs.push([k, d ?? null]),
    forecastService: { buildForecastResponse: async () => fc, forecastVersion: 7 },
    gridShare: { isLocked: () => locked },
    eosAdapter: { getOptimizationSolution: async () => null, setEmsIntervalSec: async () => {} }
  };
  globalThis.__highsLog = [];
  const svc = idx.createOptimizerService(ctx);
  await svc.start();
  for (let k = 0; k < 400 && state.optimizer.runCount === 0 && state.optimizer.error == null; k++) await new Promise((r) => setTimeout(r, 5));
  await svc.close();
  Date.now = nowSave;
  emit('runOptimization', [{ cfg, forecast: fc, soc: soc ?? null, gridShareLocked: locked, nowMs }], {
    lastSchedule: state.optimizer.lastSchedule, source: state.optimizer.source, error: state.optimizer.error,
    rules: state.schedule.rules, logs: logs.filter(([k]) => !k.startsWith('eos_')), highs: globalThis.__highsLog.map((h) => ({ status: h.status, objective: h.objective }))
  });
}
fs.writeFileSync(out, lines.join('\n') + '\n');
console.log(`${lines.length} Fälle → ${out}`);
