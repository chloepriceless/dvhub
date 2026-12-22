// Golden-Fälle für den Prognose-Push der EOS-Brücke (eos-forecast-bridge.js `push`/`pushOnce`, Node 84694cce).
//   node gen-push.mjs <node-ref> <out.jsonl> <port> [anzahl]
// Je Fall: Konfig, Zustand vorher und 1–3 Pushes hintereinander (Merker der Brücke über Pushes). Je Push die Eingänge
// (Prognose, gespeicherte Preise, Preisausblick, Werte der Fremd-Bausteine) und die Ausgänge (EOS-Anfragen samt
// Antwort des Mock-EOS, Rückgabe, Protokoll, state.optimizer danach). Der Rust-Test spielt dieselben Eingänge ein,
// antwortet mit denselben EOS-Antworten und vergleicht alles.
// Nicht abgedeckt (eigene Ports, WUNSCH-P09-5): Heizstab-Reservierung, Netzspeicher (gridStorageOnly).
import fs from 'node:fs';
import http from 'node:http';

const [ref, out, portArg, nArg] = process.argv.slice(2);
const svc = `${ref}/dvhub/services/optimizer`;
const { createEosForecastBridge, collectPlanningDeadlines } = await import(`${svc}/eos-forecast-bridge.js`);
const { parseOutlook } = await import(`${svc}/price-outlook.js`);
const { resolveEvDeparture } = await import(`${svc}/ev-departure.js`);
const { evSocForEos } = await import(`${svc}/ev-registration.js`);
const { planningSocPct } = await import(`${ref}/dvhub/services/multi-gx/planning.js`);

const N = Number(nArg || 40);
const PORT = Number(portArg);
let seed = 9090;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const J = (x) => (x === undefined ? null : JSON.parse(JSON.stringify(x)));
const enc = (_k, v) => (typeof v === 'number' && !Number.isFinite(v) ? { $num: String(v) } : v);

let NOW = 0;
Date.now = () => NOW;
const RealDate = Date;
// new Date() ohne Argument = eingefrorene Zeit (pushSoc stempelt mit new Date()).
globalThis.Date = class extends RealDate {
  constructor(...a) { if (a.length === 0) super(NOW); else super(...a); }
  static now() { return NOW; }
};

// Mock-EOS: zeichnet jede Anfrage auf und antwortet nach den Regeln des Falls.
let rules = { keys: [], fail: [] };
let requests = [];
const server = http.createServer((req, res) => {
  let body = '';
  req.on('data', (c) => { body += c; });
  req.on('end', () => {
    let status = 200;
    let text = '{}';
    if (req.method === 'GET' && req.url === '/v1/measurement/keys') text = JSON.stringify(rules.keys);
    for (const f of rules.fail) {
      if (req.url.includes(f.match) && (!f.method || f.method === req.method)) { status = f.status; text = f.text; }
    }
    requests.push({ method: req.method, url: req.url, body: body ? JSON.parse(body) : null, status, text });
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(text);
  });
});
await new Promise((r) => server.listen(PORT, '127.0.0.1', r));

const H = 3_600_000;
const Q = 900_000;
function series({ now, step, field, from, hours, gap = false, nulls = false }) {
  const list = [];
  const t0 = Math.floor((now + from * H) / step) * step;
  for (let t = t0; t < now + hours * H; t += step) {
    if (gap && t > now + 3 * H && t < now + 4 * H) continue;
    let v = field === 'ctKwh' ? Math.round(rnd() * 4000 - 600) / 100 : Math.round(rnd() * (field === 'pv' ? 9000 : 1500));
    if (nulls && rnd() < 0.05) v = null;
    const s = { start: new RealDate(t).toISOString() };
    if (field === 'ctKwh') { s.end = new RealDate(t + step).toISOString(); s.ctKwh = v; } else s.powerW = v;
    list.push(s);
  }
  return list;
}

function outlookFor(now, kind) {
  if (kind === 'none') return null;
  const issued = now - pick([1, 5, 30]) * H;
  const hours = [];
  const h0 = Math.floor(now / H) * H - 2 * H;
  for (let i = 0; i < pick([40, 80, 140]); i++) {
    const p50 = Math.round(rnd() * 20000 - 2000) / 100;
    hours.push({ ts: new RealDate(h0 + i * H).toISOString(), price_eur_mwh: { p10: p50 - 10, p50, p90: p50 + 15 }, lead_days: Math.floor(i / 24) + 1 });
  }
  const parsed = parseOutlook({ schema_version: 1, issued_at: new RealDate(issued).toISOString(), bidding_zone: 'DE-LU', hours });
  const base = { issuedAt: parsed.outlook?.issuedAt ?? null, fetchedAt: new RealDate(issued + 60_000).toISOString(), unavailableSince: null };
  if (kind === 'unavailable') return { ...base, status: 'unavailable', reason: pick(['zone', 'too_old', 'fetch_failed']), outlook: null };
  return { ...base, status: pick(['live', 'stored']), reason: null, outlook: parsed.outlook };
}

const NOW0 = RealDate.UTC(2026, 11, 9, 7, 7, 13);
const lines = [];
for (let c = 0; c < N; c++) {
  const now0 = NOW0 + Math.floor(rnd() * 64) * Q + pick([0, 13_000, 450_000]);
  const triggers = rnd() < 0.7;
  const cfg = {
    timeZone: 'Europe/Berlin',
    optimizer: {
      eosProxy: { enabled: rnd() < 0.95, url: `http://127.0.0.1:${PORT}` },
      ...(triggers ? {} : { eosStartAfterPreviousRun: true }),
      ...(rnd() < 0.5 ? { eosControlHorizonMaxHours: pick([6, 12, 24, 'auto', 'forecast', 'forecast']) } : {}),
      ...(rnd() < 0.4 ? { eosPredictionHours: pick([24, 48, 96, 120]) } : {}),
      ...(rnd() < 0.3 ? { eosTailHours: pick([12, 24, 72]) } : {}),
      ...(rnd() < 0.3 ? { eosOptimizationIntervalSec: pick([900, 1800, 3600]) } : {}),
      tariff: {
        feedInMode: pick(['spot', 'spot', 'fixed']),
        ...(rnd() < 0.5 ? { feedInSpotFactor: pick([1, 0.9, 1.1]) } : {}),
        ...(rnd() < 0.4 ? { feedInIncludeMarketPremium: true } : {}),
        ...(rnd() < 0.5 ? { feedInCtKwh: pick([8.2, 7.78, 0]) } : {}),
      },
      ...(rnd() < 0.4 ? { eosOptimizeEv: true, evMaxSocPct: pick([80, 90, null]), evTargetValue: 80, evCapacityWh: 60000 } : {}),
      ...(rnd() < 0.3 ? { evDepartureOnce: new RealDate(now0 + pick([5, 20, 40]) * H).toISOString() } : {}),
    },
    userEnergyPricing: pick([
      {},
      { mode: 'fixed', fixedGrossImportCtKwh: 26.9 },
      { mode: 'dynamic', dynamicComponents: { energyMarkupCtKwh: 2, gridChargesCtKwh: 8, leviesAndFeesCtKwh: 3, vatPct: 19 } },
      { applicableValueOverrideCtKwh: 9.1 },
    ]),
  };
  if (cfg.optimizer.tariff.feedInIncludeMarketPremium && rnd() < 0.5) cfg.userEnergyPricing.applicableValueOverrideCtKwh = 11.3;
  const flavor = rnd() < 0.05 ? 'ohmrakel42_unclear' : 'ohmrakel42';
  const state = {
    victron: { soc: pick([55, 12.6, null, 99.5]), ...(rnd() < 0.3 ? { evSocPct: pick([40.7, 63]) } : {}) },
    meter: { ok: false },
    optimizer: {
      eos: { flavor, supported: rnd() < 0.9, ...(rnd() < 0.5 ? { evSocValue: true } : {}) },
      ...(rnd() < 0.3 ? { eosEv: { register: true, mode: 'plugged' } } : {}),
      ...(rnd() < 0.5 ? { applianceCyclesToday: { appl1: pick([0, 1, 3, 2.7]) } } : {}),
      ...(rnd() < 0.2 ? { eosEstimatesClearedAt: now0 - H, eosEstimatesClearedTarget: '["local","http://127.0.0.1:1",""]' } : {}),
      ...(rnd() < 0.2 ? { eosRealPriceEnds: [{ at: now0 - 2 * H, end: '2026-12-09T23:00:00.000Z' }] } : {}),
    },
  };
  const stateBefore = J(state);
  const cfgJ = J(cfg);
  const logs = [];
  const io = {};
  const mw = rnd() < 0.7 ? 7.95 : null;
  const fcMissing = rnd() < 0.04;
  const ctx = {
    getCfg: () => cfg,
    pushLog: (type, data) => logs.push([type, J(data)]),
    state,
    getSolarMarketValueSummary: async ({ year }) => (mw === null ? null : { annualCtKwhByYear: { [year]: mw } }),
    getApplicableValueSummary: async () => null,
    forecastService: fcMissing ? undefined : { buildForecastResponse: async () => { if (io.forecast?.$throw) throw new Error(io.forecast.$throw); return J(io.forecast); } },
    get telemetryStore() { return { querySeries: async () => { if (io.storedErr) throw new Error(io.storedErr); return J(io.storedRows); } }; },
    get priceOutlook() { return io.outlook === null ? undefined : { ensureFresh: async () => {}, current: () => J(io.outlook) }; },
  };
  NOW = now0; // bridgeStartedAt
  const bridge = createEosForecastBridge(ctx);
  const pushes = [];
  const n = pick([1, 1, 2, 3]);
  let now = now0;
  for (let p = 0; p < n; p++) {
    NOW = now;
    const step = pick([Q, Q, H]);
    const priceHours = pick([6, 14, 17, 30, 40]);
    const forecast = fcMissing ? undefined : rnd() < 0.03 ? { $throw: 'kaputt' } : {
      pv: { slots: series({ now, step: Q, field: 'pv', from: pick([0, 0.5, 1]), hours: pick([20, 36, 48]) }) },
      load: { slots: series({ now, step: H, field: 'load', from: pick([-1, 0, 1]), hours: pick([20, 36, 48]) }) },
      price: { slots: rnd() < 0.05 ? [] : series({ now, step, field: 'ctKwh', from: pick([-1, 0, 0.25]), hours: priceHours, gap: rnd() < 0.1, nulls: rnd() < 0.1 }) },
    };
    const stored = rnd() < 0.3;
    const storedRows = stored ? series({ now, step: Q, field: 'ctKwh', from: pick([-4, -2]), hours: priceHours + pick([-4, 0, 10]) })
      .map((s) => ({ key: 'price_ct_kwh', ts: s.start, value: s.ctKwh })) : [];
    const storedErr = rnd() < 0.05 ? 'db weg' : null;
    const outlook = outlookFor(now, pick(['live', 'live', 'none', 'unavailable']));
    Object.assign(io, { forecast, storedRows, storedErr, outlook });
    rules = {
      keys: pick([['battery1-soc-factor'], ['battery1-soc-factor', 'ev11-soc-factor', 'appl1.cycles_completed'], []]),
      fail: rnd() < 0.3 ? [pick([
        { match: '/v1/prediction/import/ElecPriceImport', status: 500, text: '{"detail":"boom"}' },
        { match: '/v1/prediction/import/FeedInTariffImport', status: 422, text: '{"detail":"bad"}' },
        { match: '/v1/prediction/range', method: 'DELETE', status: pick([404, 500]), text: '{"detail":"nope"}' },
        { match: '/horizon_hours', status: 500, text: 'x'.repeat(400) },
        { match: '/v1/config/prediction/hours', status: 503, text: '{"detail":"busy"}' },
        { match: '/tail_horizon_hours', status: 404, text: '{"detail":"unknown"}' },
        { match: '/v1/measurement/keys', status: 500, text: '{}' },
        { match: '/v1/measurement/value', status: 500, text: '{"detail":"m"}' },
      ])] : [],
    };
    requests = [];
    logs.length = 0;
    // Werte der Fremd-Bausteine zu genau diesem Zeitpunkt (der Rust-Test bekommt sie über die Ports).
    const evSoc = evSocForEos(ctx, now);
    const appl = collectPlanningDeadlines({ ...cfg, optimizer: { ...cfg.optimizer, eosOptimizeEv: false } }, state, now);
    const deps = {
      planningSocPct: J(planningSocPct(ctx)),
      evSoc: J(evSoc),
      evDeparture: J(resolveEvDeparture(cfg, now)),
      applianceDeadlines: appl.filter((d) => d.kind === 'appliance').map((d) => [d.id, d.atMs]),
      annualMarketValueCtKwh: mw,
      applicableValueCtKwh: null,
    };
    const result = await bridge.push();
    pushes.push({
      now,
      input: { forecast: J(forecast) ?? null, forecastMissing: forecast === undefined, storedRows, storedErr, outlook: J(outlook), keys: rules.keys, deps },
      requests: J(requests),
      result: J(result),
      logs: J(logs),
      optimizer: J(state.optimizer),
    });
    now += pick([60_000, Q, 3 * H, 7 * H]);
  }
  lines.push(JSON.stringify({ case: c, cfg: cfgJ, stateBefore, pushes }, enc));
}
fs.writeFileSync(out, `${lines.join('\n')}\n`);
server.close();
console.log(`${lines.length} Fälle → ${out}`);
