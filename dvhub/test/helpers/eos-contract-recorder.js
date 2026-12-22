// test/helpers/eos-contract-recorder.js -- zeichnet auf, was DVhub an EOS
// schickt (Reihenfolge, Pfad, Inhalt) und was es aus Lösung und Plan macht.
// Für den Vergleich vor/nach dem Umbau auf OHMRAKEL42: Die Vorlage
// test/fixtures/eos-contract-baseline.json.gz ist mit diesem Programm und dem
// Code von dc4bc4b1 erzeugt (ohne den Umbau). Alle Werte sind erfunden.
import http from 'node:http';
import { mock } from 'node:test';

export const NOW = Date.parse('2026-11-29T10:00:30Z');
const SLOT = 900_000;
const T0 = Math.floor(NOW / SLOT) * SLOT;
const iso = (k) => new Date(T0 + k * SLOT).toISOString();

const genetic = (extra = {}) => ({ interval_sec: 900, horizon_hours: 24, tail_horizon_hours: 48, generations: 200, individuals: 300, ...extra });
const config = ({ battery = {}, inverter = {}, gen = {}, rest = {}, optimization = {} } = {}) => ({
  optimization: { algorithm: 'GENETIC', genetic: genetic(gen), genetic0: {}, ...optimization },
  feedintariff: { provider: null, direct_marketing_enabled: false },
  devices: {
    batteries: { battery1: { device_id: 'battery1', ...battery } },
    inverters: { inverter1: { device_id: 'inverter1', ...inverter } },
    electric_vehicles: {}, home_appliances: {},
  },
  general: {}, ems: {}, ...rest,
});

/** Fassungen, an denen sich nichts ändern darf. */
export const EOS_VARIANTS = {
  // Wie der Prod-Stand af0059e5: mit Kurve, Netzgrenze und den E-Auto-Feldern.
  prod: config({
    battery: { charge_start_datetime: null, soc_value_steps: null },
    inverter: { dc_to_ac_efficiency_curve: null, max_grid_import_power_w: null },
    gen: { fitness_cache_max_entries: 0 },
    optimization: { self_consumption_interpolator: 'scipy' },
    rest: { general: { timezone_override: null }, ems: { notify_url: null } },
  }),
  vanillaRc3: config(),
  fork: config({ inverter: { dc_to_ac_efficiency_curve: null }, rest: { ems: { notify_url: null, start_on_interval_boundary: true } } }),
  // Wie main c563043a: Geräteprofile, aber weiter GENETIC.
  mainProfiles: config({ battery: { battery_profile: 'generic-lfp', profile_adjustment: {} }, inverter: { inverter_profile: 'generic-hybrid', profile_adjustment: {} } }),
  freshEmpty: { ...config(), devices: { batteries: {}, inverters: {}, electric_vehicles: {}, home_appliances: {} } },
  old03: { optimization: { interval: 900, hours: 48, genetic: {} }, feedintariff: {}, devices: { batteries: [], inverters: [] } },
  unknown: { optimization: {}, feedintariff: {}, devices: {} },
};

const BASE = {
  timeZone: 'Europe/Berlin', httpPort: 28599, dcExportMode: { bufferW: 100 },
  userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: 30, costs: { batteryBaseCtKwh: 3 } },
};
const OPT = {
  batteryCapacityWh: 50_000, maxChargeW: 20_000, maxDischargeW: 20_000, inverterMaxPowerW: 18_000,
  roundTripEfficiency: 0.92, hardFloorSocPct: 5, maxSocPct: 100, eosOptimizationIntervalSec: 900,
};
export const DVHUB_CONFIGS = {
  fest: { ...BASE, optimizer: { ...OPT, tariff: { feedInMode: 'fixed' } } },
  spotNetzladen: {
    ...BASE, gridConnection: { limitKw: 22 },
    optimizer: { ...OPT, allowGridCharge: true, eosGridHoldEnabled: true, mispel: { mode: 'pauschal' }, tariff: { feedInMode: 'spot' }, eosGeneticGenerations: 100 },
  },
  eigenerTaktMitAuto: {
    ...BASE,
    optimizer: { ...OPT, tariff: { feedInMode: 'spot' }, eosStartAfterPreviousRun: true, eosOptimizeEv: true, evPlanOnlyWhenPlugged: false, evMinSocPct: 70 },
    car: { plugged: true, socPct: 40 },
  },
  autoVorplanung: {
    ...BASE,
    optimizer: {
      ...OPT, tariff: { feedInMode: 'spot' }, eosOptimizeEv: true, evPlanOnlyWhenPlugged: false, evCapacityWh: 75_000, evMaxChargeW: 11_000,
      evMinSocPct: 0, evMaxSocPct: 90, evTargetMode: 'percent', evTargetValue: 60, evDepartureEnabled: true,
      evWeeklyPlan: [1, 2, 3, 4, 5, 6, 7].map((day) => ({ day, arrival: '17:00', departure: '07:00', minSocPct: null, tripSocPct: 12 })),
    },
    car: { plugged: false, socPct: 40 },
  },
};

/** Lösung und Plan, wie GENETIC sie liefert — mit Lücken, um das Verhalten dabei festzuhalten. */
export const SOLUTION = (() => {
  const data = {};
  const pred = {};
  const add = (k, row, p) => { data[iso(k)] = row; pred[iso(k)] = p; };
  const p = (pv, load, price = 0.3, tariff = 0.1) => ({ pvforecast_ac_energy_wh: pv, loadforecast_energy_wh: load, elec_price_amt_kwh: price, feed_in_tariff_amt_kwh: tariff });
  const r = (imp, exp, dis, ac, dc = 1, extra = {}) => ({
    battery1_soc_factor: 0.5, grid_consumption_energy_wh: imp, grid_feedin_energy_wh: exp, costs_amt: 0.1, revenue_amt: 0,
    genetic_discharge_allowed_factor: dis, genetic_ac_charge_factor: ac, genetic_dc_charge_factor: dc, ...extra,
  });
  add(0, r(4000, 0, 0, 0.8), p(0, 400));
  add(1, r(400, 0, 0, 0), p(0, 400));
  add(2, r(0, 3000, 0, 0), p(0, 400, 0.4, 0.35));
  add(3, r(0, 2000, 1, 0), p(2500, 500));
  add(4, r(0, 1000, 1, 0), p(2500, 500));
  add(5, r(0, 2000, 1, 0), p(2500, 500, 0.3, -0.05));
  add(6, r(0, 2000, 1, 0), { elec_price_amt_kwh: 0.3 });
  add(7, { battery1_soc_factor: 0.4, grid_consumption_energy_wh: 900 }, p(0, 400));
  add(8, r(0, 1200, 1, 0, 0), p(1700, 500));
  return {
    id: 'optimization-genetic@x', generated_at: iso(0), comment: 'Optimization solution derived from GENETIC.',
    valid_from: iso(0), valid_until: iso(9), total_costs_amt: 1, total_revenues_amt: 2, total_losses_energy_wh: 3,
    terminal_value: { mode: 'FIXED', battery_energy_wh: 1000, credited_euro: 0.2 },
    solution: { data }, prediction: { data: pred },
  };
})();
export const PLAN = {
  id: 'plan-genetic@x', generated_at: iso(0), valid_until: iso(9),
  instructions: [[0, 'FORCED_CHARGE', 0.8], [1, 'NON_EXPORT', 1], [2, 'GRID_SUPPORT_EXPORT', 0.75], [3, 'SELF_CONSUMPTION', 1], [5, 'PEAK_SHAVING', 0.5], [7, 'IDLE', 1]]
    .map(([k, mode, f]) => ({ type: 'FRBCInstruction', actuator_id: 'battery1', resource_id: 'battery1', execution_time: iso(k), operation_mode_id: mode, operation_mode_factor: f, peak_shaving_threshold_w: k === 1 ? 20_000 : null })),
};

async function fakeEos(cfg) {
  const requests = [];
  const server = http.createServer((req, res) => {
    let raw = '';
    req.on('data', (c) => { raw += c; });
    req.on('end', () => {
      requests.push({ method: req.method, url: req.url, body: raw });
      const send = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(body)); };
      if (req.url === '/v1/config') return send(200, cfg);
      if (req.url === '/v1/health') return send(200, { status: 'alive', version: 'test', pid: 1 });
      if (req.url === '/v1/measurement/keys') return send(200, ['battery1-soc-factor',
        ...(requests.filter((r) => r.url === '/v1/config/devices/max_electric_vehicles').at(-1)?.body === '1' ? ['ev11-soc-factor'] : [])]);
      if (req.url === '/v1/energy-management/optimization/solution') return send(200, SOLUTION);
      if (req.url === '/v1/energy-management/plan') return send(200, PLAN);
      if (req.url === '/v1/optimize') return send(200, { start_solution: [1, 2, 3], start_solution_datetime: iso(0) });
      return send(200, {});
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  return { requests, port: server.address().port, close: () => new Promise((r) => { server.closeAllConnections?.(); server.close(r); }) };
}

const forecast = () => {
  const slots = (f, key) => Array.from({ length: 192 }, (_, k) => ({ start: iso(k - 4), end: iso(k - 3), [key]: f(k) }));
  return { pv: { slots: slots((k) => (k % 96 < 24 ? 6000 : 0), 'powerW') }, load: { slots: slots(() => 800, 'powerW') }, price: { slots: slots((k) => 10 + (k % 40), 'ctKwh') } };
};

/**
 * @param {string|URL} root  Ordner dvhub/ des zu prüfenden Standes (file://…/)
 */
export async function recordEosContract(root) {
  const load = (file) => import(new URL(`services/optimizer/${file}`, root).href);
  const { createEosConfigSync } = await load('eos-config-sync.js');
  const { createEosForecastBridge } = await load('eos-forecast-bridge.js');
  const { createEosAdapter } = await load('eos-adapter.js');
  const { createEosRunTrigger } = await load('eos-run-trigger.js');
  const { detectEosCapabilities } = await load('eos-capabilities.js');
  mock.timers.enable({ apis: ['Date'], now: NOW });
  const out = {};
  try {
    for (const [variant, eosConfig] of Object.entries(EOS_VARIANTS)) {
      const caps = detectEosCapabilities(eosConfig, { version: 'test' });
      out[variant] = { caps, runs: {} };
      for (const [name, cfg0] of Object.entries(DVHUB_CONFIGS)) {
        for (const locked of [false, true]) {
          const eos = await fakeEos(eosConfig);
          try {
            const { car, ...plain } = cfg0;
            const cfg = { ...plain, optimizer: { ...plain.optimizer, eosProxy: { enabled: true, url: `http://127.0.0.1:${eos.port}` } } };
            const state = { victron: { soc: 55, minSocPct: 5, evSocPct: 40 }, optimizer: {}, ctrl: {}, schedule: {} };
            const logs = [];
            const ctx = {
              getCfg: () => cfg, state, pushLog: (type) => logs.push(type),
              gridShare: { isLocked: () => locked },
              ...(car ? { vehicleMqtt: { getState: () => ({ ...car, socAt: NOW }) } } : {}),
              inverterCurve: { get: () => ({ status: 'ok', pnomW: 18_000, points: [[0.1, 0.91], [0.5, 0.93], [0.9, 0.9]], referenceFrac: 0.5, referenceEta: 0.92 }) },
              forecastService: { buildForecastResponse: async () => forecast() },
            };
            const sync = createEosConfigSync(ctx);
            ctx.eosConfigSync = sync;
            const bridge = createEosForecastBridge(ctx);
            const adapter = createEosAdapter(ctx, { timeoutMs: 5000 });
            const results = {};
            results.sync = await sync.sync();
            results.syncEv = await sync.syncEv();
            const trigger = createEosRunTrigger({
              isActive: () => true, getIntervalSec: () => 900, getSlotSec: () => 900,
              getHorizonHours: () => state.optimizer.eosControlHorizonH ?? null,
              collectSoc: () => bridge.socForRun(), postOptimize: (b, t) => adapter.triggerOptimization(b, Math.min(t, 5000)),
              prepareRun: () => bridge.prepareRun(), getControlInfo: () => state.optimizer.eosControl ?? null, state,
              ...(typeof sync.verifyBeforeRun === 'function'
                ? { verifyBeforeRun: () => sync.verifyBeforeRun(), verifyAfterRun: (r) => sync.verifyAfterRun(r) } : {}),
            });
            results.run = await trigger.trigger('test');
            results.persist = await sync.persist();
            results.solution = await adapter.getOptimizationSolution(800);
            results.plan = await adapter.pullSchedule({ solution: results.solution });
            results.setpoints = await adapter.pullGridSetpoints(undefined, { solution: results.solution, planSlots: results.plan });
            results.eos = state.optimizer.eos;
            results.hasOhm = 'eosOhm' in state.optimizer;
            trigger.stop();
            const key = `${name}${locked ? '+gesperrt' : ''}`;
            out[variant].runs[key] = JSON.parse(JSON.stringify({ requests: eos.requests, results, logs })
              .replaceAll(`127.0.0.1:${eos.port}`, '127.0.0.1:PORT'));
          } finally { await eos.close(); }
        }
      }
    }
  } finally { mock.timers.reset(); }
  return JSON.parse(JSON.stringify(out));
}

/**
 * Abgleich-Knopf (POST /api/eos/sync-from-dvhub) je Fassung, Zustand wie direkt
 * nach dem Start: Fassung noch unbekannt, EOS lesbar. Liefert alle Anfragen.
 */
export async function recordSyncButton(root, { known = false } = {}) {
  const { call, mockCtx } = await import(new URL('test/helpers/api-routes-harness.js', root).href);
  const { createEosConfigSync } = await import(new URL('services/optimizer/eos-config-sync.js', root).href);
  const { detectEosCapabilities } = await import(new URL('services/optimizer/eos-capabilities.js', root).href);
  const out = {};
  for (const [variant, eosConfig] of Object.entries(EOS_VARIANTS)) {
    for (const ev of [false, true]) {
      const eos = await fakeEos(eosConfig);
      try {
        const raw = {
          ...DVHUB_CONFIGS.spotNetzladen,
          optimizer: { ...DVHUB_CONFIGS.spotNetzladen.optimizer, eosOptimizeEv: ev, evCapacityWh: 75_000, evMaxChargeW: 11_000, eosProxy: { enabled: true, url: `http://127.0.0.1:${eos.port}` } },
          schedule: { timezone: 'Europe/Berlin', smallMarketAutomation: { batteryCapacityKwh: 50, inverterEfficiencyPct: 90, location: { latitude: 50, longitude: 10 } } },
        };
        const ctx = mockCtx({ raw });
        ctx.state.victron = { ...(ctx.state.victron || {}), soc: 55, minSocPct: 5 };
        ctx.state.optimizer = known ? { eos: detectEosCapabilities(eosConfig, {}) } : {};
        ctx.eosConfigSync = createEosConfigSync({ state: ctx.state, getCfg: () => raw, pushLog: () => {} });
        const res = await call(ctx, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
        out[`${variant}${ev ? '+auto' : ''}`] = { status: res.status, requests: eos.requests };
      } finally { await eos.close(); }
    }
  }
  return JSON.parse(JSON.stringify(out));
}
