// Golden-Vektoren für P16 Ortsnetz aus Node @84694cce (services/ortsnetz/index.js, services/grid-voltage.js).
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/ortsnetz.mjs > crates/dvhub-ops/testdata/ortsnetz-vectors.json
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const { buildPayload, createOrtsnetz } = await imp('services/ortsnetz/index.js');
const { freshGridVoltage } = await imp('services/grid-voltage.js');

const NOW = 1796724000000; // 2026-12-08T10:40:00Z
const base = { nowMs: NOW + 123, latitude: 52.5200081234, longitude: '13.40495', l1: 231.04, l2: 229.96, l3: '230.55', frequencyHz: 50.004, plantKwp: 29.715, pvForecastKwh: 12.345, model: 'Victron GX Netzzähler', version: 'dvhub-1.1.0-dev' };
const payloadCases = [
  base,
  { ...base, latitude: null },
  { ...base, latitude: '' },
  { ...base, longitude: 181 },
  { ...base, l2: null },
  { ...base, l3: 149.9 },
  { ...base, l1: 300.01 },
  { ...base, frequencyHz: 55.1, plantKwp: 0, pvForecastKwh: -1, model: '', version: '' },
  { ...base, frequencyHz: '45', plantKwp: 1000, pvForecastKwh: 0, model: 'x'.repeat(130), version: 'v'.repeat(40) },
  { ...base, nowMs: NOW, latitude: -90, longitude: -180, l1: 150, l2: 300, l3: 299.95 },
].map((input) => ({ input, out: buildPayload(input) }));

const gvCases = [
  null, {}, { error: 'grid_meter_not_found' }, { l1: null, l2: null, l3: null, error: 'x' },
  { l1: 230, updatedAt: NOW - 120000, source: 'victron_modbus' },
  { l1: 230, updatedAt: NOW - 120001, source: 'victron_modbus' },
  { l1: 230, l2: 231, l3: 229, frequencyHz: 50, updatedAt: NOW - 1000, source: 'spine_http' },
  { l1: 230, updatedAt: 'kaputt' },
].map((gv) => ({ gv, out: freshGridVoltage(gv, NOW) }));

// Szenario: Ticks mit gestelltem fetch.
const steps = [];
const state = { victron: {} };
let cfg = {};
let now = NOW;
const answers = [];
const sent = [];
const fetchImpl = async (url, opt) => {
  sent.push({ url, method: opt.method, headers: opt.headers, body: JSON.parse(opt.body) });
  const a = answers.shift();
  if (a instanceof Error) throw a;
  return { status: a.status, json: async () => { if (a.body === undefined) throw new Error('no json'); return a.body; } };
};
let pvCalls = 0;
const forecastService = { buildForecastResponse: async () => { pvCalls += 1; return { dailyTotals: { today: { pvKwh: 7.256 } } }; } };
const on = createOrtsnetz({ getCfg: () => cfg, state, forecastService, getAppVersion: () => ({ version: '1.1.0-dev' }), pushLog: (e, d) => steps.at(-1)?.log.push([e, d]) }, { fetchImpl, now: () => now, getGridVoltage: () => state.victron.gridVoltage });
const step = async (name, prep) => {
  prep?.();
  steps.push({ name, cfg: JSON.parse(JSON.stringify(cfg)), gv: JSON.parse(JSON.stringify(state.victron.gridVoltage ?? null)), now, answers: JSON.parse(JSON.stringify(answers.map((a) => (a instanceof Error ? { error: a.message } : a)))), log: [] });
  const s = steps.at(-1);
  const before = sent.length;
  s.result = await on.tick();
  s.sent = sent.slice(before);
  s.status = on.status();
  s.pvCalls = pvCalls;
};
await step('aus');
await step('ohne Spannung', () => { cfg = { ortsnetz: { enabled: true } }; });
await step('Fehler vom Zähler', () => { state.victron.gridVoltage = { error: 'grid_meter_not_found' }; });
await step('veraltet', () => { state.victron.gridVoltage = { l1: 230, l2: 231, l3: 229, updatedAt: NOW - 200000, source: 'victron_modbus' }; });
await step('ohne Standort', () => { state.victron.gridVoltage = { l1: 230.04, l2: 231, l3: 229, frequencyHz: 49.987, updatedAt: NOW - 1000, source: 'victron_modbus' }; });
await step('Standort aus forecast, 202', () => {
  cfg = { ortsnetz: { enabled: true, sendPvForecast: false }, forecast: { location: { latitude: '48.1', longitude: 11.5 } }, userEnergyPricing: { pvPlants: [{ kwp: 9 }, { kwp: 18, baseKwp: 17.5 }, { kwp: -1 }] } };
  answers.push({ status: 202, body: { status: 'accepted', storage_recommendation: 'charge' } });
});
await step('403 gesperrt', () => { now += 300000; state.victron.gridVoltage.updatedAt = now - 500; answers.push({ status: 403, body: { error: 'blocked' } }); });
await step('500 ohne JSON', () => { answers.push({ status: 500 }); });
await step('Netzfehler', () => { answers.push(new Error('fetch failed')); });
await step('eigener Standort vor forecast, 200 leer', () => {
  cfg = { ...cfg, ortsnetz: { enabled: true, latitude: 52.1, longitude: '9.9' }, schedule: { smallMarketAutomation: { location: { latitude: 1, longitude: 2 } } } };
  state.victron.gridVoltage.source = 'spine_http';
  answers.push({ status: 200, body: {} });
});
await step('Standort aus schedule, Spannung außerhalb', () => {
  cfg = { ortsnetz: { enabled: true }, schedule: { smallMarketAutomation: { location: { latitude: 1, longitude: 2 } } } };
  state.victron.gridVoltage.l2 = 310;
});
await step('nach einer Stunde neue Prognose', () => {
  cfg = { ortsnetz: { enabled: true }, forecast: { location: { latitude: 47, longitude: 8 } }, schedule: { smallMarketAutomation: { location: { latitude: 1, longitude: 2 } } } };
  now += 3600000; state.victron.gridVoltage.l2 = 231; state.victron.gridVoltage.updatedAt = now - 10;
  answers.push({ status: 202, body: { status: 'ok' } });
});
console.log(JSON.stringify({ now: NOW, payloadCases, gvCases, steps }, null, 1));
