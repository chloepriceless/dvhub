// Vektoren für market-automation-builder.js, milp-optimizer.js, sun-times-compute.js @84694cce (deterministisch).
// node tools/builder-vectors.mjs <node-dvhub-dir> <highs.mjs> <out.jsonl>
// Der echte HiGHS-Löser wird über einen Lade-Haken unter 'highs' bereitgestellt; jeder gelöste LP-Text wird mitgeschrieben.
import fs from 'node:fs';
import path from 'node:path';
import { register } from 'node:module';
import { pathToFileURL } from 'node:url';
const [dir, highsPath, outPath] = process.argv.slice(2);
const shim = 'data:text/javascript,' + encodeURIComponent(
  `import f from ${JSON.stringify(pathToFileURL(highsPath).href)};
   export default async (...a) => { const h = await f(...a); return { solve(lp, o) { globalThis.__lps?.push(lp); return h.solve(lp, o); } }; };`);
register('data:text/javascript,' + encodeURIComponent(
  `export async function resolve(s, c, n) { if (s === 'highs') return { url: ${JSON.stringify(shim)}, shortCircuit: true }; return n(s, c); }`));
const imp = (f) => import(pathToFileURL(path.join(dir, f)).href);
const B = await imp('market-automation-builder.js');
const M = await imp('milp-optimizer.js');
const S = await imp('sun-times-compute.js');
const solver = await M.loadMilpSolver();
if (!solver) throw new Error('HiGHS fehlt');

let seed = 1811;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));
const lines = [];
const out = (fn, args, result) => lines.push(JSON.stringify({ fn, args, result: result === undefined ? '__undefined__' : result }));
const clone = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));

// --- Sonnenzeiten
const LOCS = [[51.1657, 10.4515], [48.137, 11.575], [53.55, 9.993], [69.65, 18.96], [78.2, 15.6], [-33.9, 18.4], [0, 0], [40.7, -74.0], [64.1, -21.9]];
for (let i = 0; i < 400; i++) {
  const [lat, lon] = pick(LOCS); const y = pick([2024, 2025, 2026, 2027, 2028, 2100]); const m = int(1, 12); const d = int(1, m === 2 ? 28 : 30);
  const a = { year: y, month: m, day: d, latitude: lat, longitude: lon };
  out('computeSunriseSunset', [a], S.computeSunriseSunset(a));
}

// --- Hilfen
const optCfg = () => {
  const o = {};
  if (rnd() < 0.6) o.batteryCapacityWh = pick([77000, 10240, 0, -5, 'x', null, '30000', 24999]);
  if (rnd() < 0.6) o.maxDischargeW = pick([24000, -12000, 0, 'x', null, 8000.5]);
  if (rnd() < 0.5) o.inverterMaxPowerW = pick([27000, 6000, 0, null, -9000]);
  if (rnd() < 0.4) o.roundTripEfficiency = pick([0.9, 1, 1.2, 0, null, '0.81']);
  if (rnd() < 0.5) o.enabled = pick([true, false, 'true']);
  if (rnd() < 0.4) o.eosFallbackSma = pick([true, false, null]);
  if (rnd() < 0.3) o.inverterEfficiencyAuto = pick([true, false]);
  return rnd() < 0.1 ? pick([undefined, null]) : o;
};
const curveV = () => pick([null, undefined, { status: 'ok', points: [1, 2], referenceEta: pick([0.96, 0.9, 1, 1.1, 0, 'x', null]) },
  { status: 'pending', points: [1, 2], referenceEta: 0.95 }, { status: 'ok', points: [1], referenceEta: 0.95 }]);
for (let i = 0; i < 200; i++) {
  const cfg = { optimizer: optCfg() }; const curve = curveV();
  out('resolvePlantBattery', [cfg, curve], B.resolvePlantBattery(cfg, curve));
  out('measuredDischargeEfficiencyPct', [cfg, curve], B.measuredDischargeEfficiencyPct(cfg, curve));
  const ac = pick([undefined, null, {}, { enabled: true, batteryCapacityKwh: 30, maxDischargeW: -12000, inverterEfficiencyPct: 85, minSocPct: 30 }, { maxDischargeW: -5000, x: 1 }]);
  out('withPlantBattery', [{ ac, cfg, curve }], B.withPlantBattery(ac, cfg, curve));
  const st = { optimizer: pick([undefined, { eosWaiting: true }, { eosWaiting: false }, { eosWaiting: 'true' }]) };
  out('isEosFallbackActive', [cfg, st], B.isEosFallbackActive(cfg, st));
  const sm = pick([undefined, null, {}, { forecastSafetyMarginKwh: pick([null, '', 0, -1, 3, 150, '2.5', 'x', true]) }]);
  out('resolveForecastSafetyMarginKwh', [sm], B.resolveForecastSafetyMarginKwh(sm));
  const r = pick([null, 'x', 5, [], { source: 'small_market_automation' }, { id: 'sma-1-1' }, { id: 'smax' }, { id: 5 }, { source: 'manual', id: 'a' }]);
  out('isSmallMarketAutomationRule', [r], B.isSmallMarketAutomationRule(r));
  const ls = pick([undefined, null, {}, { lastRunDate: '2026-12-08', lastPriceSlotCount: 96, lastSocPct: 50, lastOutcome: 'no_slots' },
    { lastRunDate: '2026-12-07', lastPriceSlotCount: 0, lastSocPct: null, lastOutcome: 'generated' }, { lastRunDate: '2026-12-08', lastPriceSlotCount: 96, lastSocPct: 44.9 }]);
  const a = { runDate: '2026-12-08', lastState: ls, priceSlotCount: pick([0, 96, 120]), currentSocPct: pick([undefined, null, 50, 55, 39.9, '60']),
    previousAutomationRules: pick([[], [{ id: 'sma-1-1' }]]), batteryCapacityKwh: pick([undefined, 0, 30, '30', null]), planIsLocked: pick([true, false]) };
  out('buildNeedsRegeneration', [a], B.buildNeedsRegeneration(a));
}

// --- MILP (Modell-Text + Lösung)
const T0 = Date.UTC(2026, 11, 8, 13, 0);
const priceSlots = (t0, n, opts = {}) => Array.from({ length: n }, (_, k) => {
  const base = opts.flat ? 20 : 8 + 25 * Math.sin((k / n) * Math.PI * 2 + rnd()) + rnd() * 6;
  return { ts: t0 + k * 900000, ct_kwh: Math.round((opts.neg && rnd() < 0.1 ? -base : base) * 100) / 100 };
}).filter(() => !opts.gaps || rnd() > 0.06);
const stageV = () => ({ dischargeSlots: int(1, 4), dischargeW: pick([-12000, -6000, -24000, undefined, -3000]), ...(rnd() < 0.5 ? { cooldownSlots: int(0, 2), cooldownW: pick([-3000, -1000, 0]) } : {}) });
for (let i = 0; i < 160; i++) {
  const t0 = Math.floor((T0 + int(-30, 30) * 3600000) / 900000) * 900000;
  const slots = priceSlots(t0, int(0, 70), { gaps: rnd() < 0.4, neg: rnd() < 0.3, flat: rnd() < 0.05 });
  const stages = rnd() < 0.4 ? [{ dischargeW: -12000, dischargeSlots: 1, cooldownSlots: 0 }] : Array.from({ length: int(0, 3) }, stageV);
  const a = { slots, stages, maxDischargeW: pick([-12000, -24000, -6000]), slotDurationMs: 900000, slotDurationH: 0.25 };
  if (rnd() < 0.6) a.availableKwh = pick([null, 0, 3, 7.5, 12, 25, 60]);
  if (rnd() < 0.5 && slots.length) {
    const cap = pick([30, 77]); let soc = int(20, 95);
    a.perSlotBudgets = slots.map((s) => s.ts).sort((x, y) => x - y).map((ts, k) => ({ ts, budgetKwh: Math.round(cap * Math.max(0, soc - 30 + k * 0.3) * 0.85 / 100 * 100) / 100 }));
  }
  globalThis.__lps = [];
  const r = M.pickMilpPlanSync(a, solver);
  out('pickMilpPlanSync', [a], { lp: globalThis.__lps[0] ?? null, plan: r });
}

// --- Baukasten: buildRules + replan über einen Ersatz-ctx
const sunCacheFor = (() => {
  const memo = new Map();
  return ({ now, config }) => {
    const loc = config?.schedule?.smallMarketAutomation?.location || null;
    let lat = Number(loc?.latitude); let lon = Number(loc?.longitude);
    if (!Number.isFinite(lat) || !Number.isFinite(lon)) return null;
    if (lat === 0 && lon === 0) { lat = 51.1657; lon = 10.4515; }
    const year = new Date(now).getUTCFullYear(); const key = `${lat}:${lon}:${year}`;
    if (!memo.has(key)) memo.set(key, { key, year, location: { latitude: lat, longitude: lon }, cache: S.buildSunTimesYearCache({ year, latitude: lat, longitude: lon }) });
    return memo.get(key);
  };
})();
const NOWS = [Date.UTC(2026, 11, 8, 13, 7), Date.UTC(2026, 11, 8, 20, 30), Date.UTC(2026, 11, 9, 4, 45), Date.UTC(2026, 5, 21, 12, 0),
  Date.UTC(2026, 2, 28, 23, 50), Date.UTC(2026, 9, 25, 0, 30), Date.UTC(2026, 11, 31, 15, 0), Date.UTC(2026, 11, 31, 23, 30),
  Date.UTC(2027, 0, 1, 5, 0), Date.UTC(2026, 6, 15, 18, 0), Date.UTC(2026, 3, 1, 6, 15)];
const fcRows = (t0, n, step, conf) => Array.from({ length: n }, (_, k) => {
  const r = {}; const t = t0 + k * step;
  if (rnd() < 0.5) r.ts = new Date(t).toISOString(); else if (rnd() < 0.7) r.ts_utc = t; else r.ts = t;
  const p = pick([0, 200, 900, 2500, 6000]);
  if (rnd() < 0.5) r.powerW = p; else if (rnd() < 0.5) r.power_w = p; else r.expected_w = p;
  if (rnd() < conf) r.confidence = pick([0.2, 0.3, 0.6, 0.9]);
  return r;
});
const smaCfg = () => {
  const c = {
    enabled: rnd() < 0.85, engine: pick(['milp', 'milp', 'greedy', undefined, '']),
    searchWindowStart: pick(['14:00', '17:00', '00:00', '20:00', 'x']), searchWindowEnd: pick(['09:00', '22:00', '23:45', '06:00']),
    targetSlotCount: pick([null, 0, 4, 8, undefined]), maxDischargeW: pick([-12000, -24000, -6000, undefined]),
    batteryCapacityKwh: pick([30, 77, 10, undefined, 0]), inverterEfficiencyPct: pick([85, 95, undefined, null]),
    minSocPct: pick([30, 20, 50, undefined]), forecastAware: rnd() < 0.3, forecastSafetyMarginKwh: pick([1.5, 0, 4, undefined]),
    location: pick([{ label: 'Deutschland', latitude: 51.1657, longitude: 10.4515 }, { latitude: 0, longitude: 0 }, undefined, { latitude: 48.137, longitude: 11.575 }, { latitude: 'x' }]),
    stages: rnd() < 0.6 ? [] : Array.from({ length: int(1, 3) }, stageV),
  };
  for (const k of Object.keys(c)) if (c[k] === undefined) delete c[k];
  return c;
};
const manualRules = (now) => Array.from({ length: int(0, 3) }, (_, k) => ({ id: `m${k}`, enabled: pick([true, true, false, undefined]), target: 'gridSetpointW',
  start: pick(['18:00', '19:30', '02:00', '9:5', undefined, '24:00']), end: pick(['19:00', '21:00', '04:00', '23:00', undefined]), value: -3000 }));
const prevSma = (now) => {
  if (rnd() < 0.6) return [];
  const s0 = Math.floor(now / 900000) * 900000 + int(-6, 6) * 900000;
  return Array.from({ length: int(1, 4) }, (_, k) => ({ id: `sma-${s0 + k * 900000}-${k + 1}`, source: 'small_market_automation', slotTs: s0 + k * 900000, slotEndTs: s0 + (k + 1) * 900000, value: -12000 }));
};
const scenario = () => {
  const now = pick(NOWS) + int(-4, 4) * 900000 + pick([0, 7000]);
  const cfg = { epex: { timezone: 'Europe/Berlin' }, schedule: { timezone: 'Europe/Berlin', smallMarketAutomation: smaCfg() }, optimizer: rnd() < 0.5 ? optCfg() : {} };
  const t0 = Math.floor(now / 900000) * 900000 - pick([0, 4, 12]) * 900000;
  const epexData = rnd() < 0.05 ? undefined : priceSlots(t0, int(40, 140), { neg: rnd() < 0.2, gaps: rnd() < 0.1 });
  const victron = { soc: pick([80, 60, 35, 95, null, undefined, 31]), minSocPct: pick([5, 10, null, undefined]), pvTotalW: pick([0, 3000, null, undefined, 12000]) };
  if (rnd() < 0.2) victron.pvPowerW = 1500;
  for (const k of Object.keys(victron)) if (victron[k] === undefined) delete victron[k];
  const fct = now - 3600000;
  const state = {
    victron, epex: epexData === undefined ? {} : { data: epexData },
    forecast: rnd() < 0.8 ? { pv: { data: fcRows(fct, int(0, 110), 900000, 0.5), confidence: pick([0.25, 0.3, undefined]) }, load: { data: fcRows(fct, int(0, 30), 3600000, 0.5), confidence: pick([0.25, 0.3, 0.5, undefined]) } } : {},
    optimizer: { eosWaiting: rnd() < 0.3 },
    schedule: { rules: [...manualRules(now), ...prevSma(now)], smallMarketAutomation: pick([{ lastRunDate: null, lastOutcome: 'idle', generatedRuleCount: 0 },
      { lastRunDate: new Date(now).toISOString().slice(0, 10), lastPriceSlotCount: epexData?.length ?? 0, lastSocPct: 60, lastOutcome: 'generated', selectedSlotTimestamps: [] }]) },
  };
  return { cfg, state, curve: rnd() < 0.3 ? curveV() : null, now, force: rnd() < 0.4 };
};
const mkCtx = (sc, logs, persists) => ({
  state: sc.state, getCfg: () => sc.cfg, pushLog: (e, d) => logs.push([e, clone(d) ?? null]), persistConfig: () => { persists.n++; },
  inverterCurve: { get: () => sc.curve }, getSunTimesCacheForPlanning: ({ now }) => sunCacheFor({ now, config: sc.cfg }),
});
for (let i = 0; i < 260; i++) {
  const sc = scenario(); const args = clone(sc); const logs = []; const persists = { n: 0 };
  const b = B.createMarketAutomationBuilder(mkCtx(sc, logs, persists));
  const occupied = sc.state.schedule.rules.filter((r) => !B.isSmallMarketAutomationRule(r));
  const sun = sunCacheFor({ now: sc.now, config: sc.cfg });
  globalThis.__lps = [];
  const rules = await b.buildSmallMarketAutomationRules({ now: sc.now, automationConfig: sc.cfg.schedule.smallMarketAutomation, priceSlots: sc.state.epex?.data, occupiedRules: occupied, sunTimesCache: sun });
  out('buildRules', [args], { rules: [...rules], meta: rules._planMeta ?? null, logs, lps: globalThis.__lps.length });
}
for (let i = 0; i < 300; i++) {
  const sc = scenario(); const args = clone(sc); const logs = []; const persists = { n: 0 };
  const b = B.createMarketAutomationBuilder(mkCtx(sc, logs, persists));
  await b.regenerateSmallMarketAutomationRules({ now: sc.now, force: sc.force });
  out('replan', [args], { schedule: sc.state.schedule, persists: persists.n, logs });
}
// --- Grenzfälle (fest, hinter den Zufallsfällen, damit deren Zeilen gleich bleiben)
const C = await imp('services/inverter-efficiency/calibrator.js');
for (const cfg of [{}, { optimizer: { inverterEfficiencyAuto: false } }, { optimizer: { inverterEfficiencyAuto: true } }]) {
  for (const curve of [null, { status: 'ok', points: [] }, { status: 'ok', points: [1] }, { status: 'ok', points: [1, 2] }, { status: 'pending', points: [1, 2] }, { status: 'ok' }]) {
    out('effectiveInverterCurve', [cfg, curve], C.effectiveInverterCurve(cfg, curve) ?? null);
  }
}
for (const [cur, last] of [[55, 50], [54.9, 50], [45, 50], [45.1, 50], ['55', 50], [55, '50']]) {
  for (const locked of [false, true]) {
    const a = { runDate: '2026-12-08', lastState: { lastRunDate: '2026-12-08', lastPriceSlotCount: 96, lastSocPct: last, lastOutcome: 'generated' },
      priceSlotCount: 96, currentSocPct: cur, previousAutomationRules: [{ id: 'sma-1-1' }], batteryCapacityKwh: 30, planIsLocked: locked };
    out('buildNeedsRegeneration', [a], B.buildNeedsRegeneration(a));
  }
}
// MILP: Energiegrenze genau auf und knapp unter einem Block (3 kWh je 12-kW-Viertelstunde); gleiche Budgets je Schnitt
for (const availableKwh of [3, 2.9999, 6, 5.9999, 9.0001]) {
  const slots = priceSlots(T0, 24);
  const a = { slots, stages: [{ dischargeW: -12000, dischargeSlots: 1, cooldownSlots: 0 }], maxDischargeW: -12000, slotDurationMs: 900000, slotDurationH: 0.25, availableKwh };
  globalThis.__lps = [];
  const r = M.pickMilpPlanSync(a, solver);
  out('pickMilpPlanSync', [a], { lp: globalThis.__lps[0] ?? null, plan: r });
}
for (const budgetKwh of [6, 3, 8.5]) {
  const slots = priceSlots(T0, 20);
  const a = { slots, stages: [{ dischargeW: -12000, dischargeSlots: 1, cooldownSlots: 0 }, { dischargeW: -6000, dischargeSlots: 2 }], maxDischargeW: -12000,
    slotDurationMs: 900000, slotDurationH: 0.25, perSlotBudgets: slots.map((s) => ({ ts: s.ts, budgetKwh })) };
  globalThis.__lps = [];
  const r = M.pickMilpPlanSync(a, solver);
  out('pickMilpPlanSync', [a], { lp: globalThis.__lps[0] ?? null, plan: r });
}
// Baukasten: PV speist vor Sonnenuntergang ein (pvAdjustedKwh), ohne Stufen und ohne Slot-Zahl
for (const engine of ['milp', 'greedy']) for (const [pv, now] of [[6000, Date.UTC(2026, 5, 21, 10, 0)], [11000, Date.UTC(2026, 5, 21, 10, 0)], [3000, Date.UTC(2026, 5, 21, 18, 30)], [12000, Date.UTC(2026, 5, 21, 9, 0)], [0, Date.UTC(2026, 5, 21, 10, 0)]]) {
  const t0 = Math.floor(now / 900000) * 900000;
  const sc = {
    cfg: { epex: { timezone: 'Europe/Berlin' }, schedule: { timezone: 'Europe/Berlin', smallMarketAutomation: { enabled: true, engine, searchWindowStart: '14:00',
      searchWindowEnd: '09:00', maxDischargeW: -12000, batteryCapacityKwh: 30, inverterEfficiencyPct: 90, minSocPct: 30, stages: [],
      location: { label: 'Deutschland', latitude: 51.1657, longitude: 10.4515 } } }, optimizer: {} },
    state: { victron: { soc: 60, minSocPct: 10, pvTotalW: pv }, epex: { data: priceSlots(t0, 96) }, forecast: {}, optimizer: { eosWaiting: false },
      schedule: { rules: [], smallMarketAutomation: { lastRunDate: null, lastOutcome: 'idle', generatedRuleCount: 0 } } },
    curve: null, now, force: true,
  };
  const args = clone(sc); const logs = []; const persists = { n: 0 };
  const b = B.createMarketAutomationBuilder(mkCtx(sc, logs, persists));
  const sun = sunCacheFor({ now: sc.now, config: sc.cfg });
  globalThis.__lps = [];
  const rules = await b.buildSmallMarketAutomationRules({ now: sc.now, automationConfig: sc.cfg.schedule.smallMarketAutomation, priceSlots: sc.state.epex.data, occupiedRules: [], sunTimesCache: sun });
  out('buildRules', [args], { rules: [...rules], meta: rules._planMeta ?? null, logs, lps: globalThis.__lps.length });
}
fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
