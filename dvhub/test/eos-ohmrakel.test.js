// test/eos-ohmrakel.test.js -- Übersetzung für EOS mit OHMRAKEL42.
//
// Das Test-EOS verhält sich wie d3745ea0: Es lehnt entfallene Pfade mit 400 ab,
// nimmt alte Gerätefelder mit 200 an und verwirft sie still, und es rechnet die
// effective_*-Werte aus Profil und profile_adjustment selbst aus. Alle Werte
// sind erfunden bzw. gerundete Anlagengrößen.
import { describe, it, afterEach } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';

import { buildEosElectricVehicles, createEosConfigSync } from '../services/optimizer/eos-config-sync.js';
import { buildEvValueInputs } from '../services/optimizer/ev-targets.js';
import { createEosForecastBridge } from '../services/optimizer/eos-forecast-bridge.js';
import { createEosAdapter } from '../services/optimizer/eos-adapter.js';
import { createEosRunTrigger } from '../services/optimizer/eos-run-trigger.js';
import { buildEvPlan, createEosEvccBridge } from '../services/optimizer/eos-evcc-bridge.js';
import { createEvccAdapter } from '../services/wallbox/adapters.js';
import { expectedSocPctAt, socDriftReplan } from '../services/optimizer/eos-replan-triggers.js';
import { loadSchedulableDevices } from '../services/devices/schedulable.js';
import { createOptimizerService } from '../services/optimizer/index.js';
import { detectEosCapabilities, EOS_FLAVOR } from '../services/optimizer/eos-capabilities.js';
import { curveValueAt, ohmNotice, ohmPlanRejection, verifyOhmConfig } from '../services/optimizer/eos-ohmrakel.js';
import { computeEvRegistration, PREPLAN_NEEDS_CHARGE_START } from '../services/optimizer/ev-registration.js';
import { applyRuntimeEosRun, buildRuntimeSnapshot } from '../runtime-state.js';
import { evMaxStopSocPct } from '../services/optimizer/ev-targets.js';
import { createEosMonitor } from '../services/optimizer/eos-monitor.js';
import { call, mockCtx } from './helpers/api-routes-harness.js';
import * as ohmModule from '../services/optimizer/eos-ohmrakel.js';

const SLOT = 900_000;
const freshConfig = () => ({
  optimization: {
    interval_sec: 3600, horizon_hours: 24, tail_horizon_hours: 48, measurement_max_age_seconds: 300,
    terminal_value_mode: 'AUTO', terminal_value_euro_per_kwh: 0, terminal_value_window_hours: 24, penalties: {},
    search: { effort: 'NORMAL', time_budget_seconds: null }, self_consumption_interpolator: 'scipy',
  },
  feedintariff: { provider: null, direct_marketing_enabled: false },
  devices: {
    batteries: {}, inverters: {}, electric_vehicles: {}, home_appliances: {},
    max_batteries: null, max_inverters: null, max_electric_vehicles: null, max_home_appliances: null,
    grid_connection: { import_limit_w: null, export_limit_w: null, import_limit_penalty_eur_per_kwh: 10 },
  },
  general: { timezone_override: null, latitude: null, longitude: null }, ems: { mode: 'DISABLED', interval: 300, notify_url: null },
  prediction: { hours: 48 }, elecprice: { provider: null }, load: { provider: null }, pvforecast: { provider: null },
  measurement: { historic_hours: 100 }, database: { autosave_interval_sec: 10 },
});
// Wie d3745ea0: Zeitpunkte kommen in Ortszeit ohne Millisekunden zurück.
const localTimes = (dev) => Object.fromEntries(Object.entries(dev).map(([k, v]) => [k, k.endsWith('_datetime') && typeof v === 'string'
  ? new Date(Date.parse(v) + 3600_000).toISOString().replace(/\.\d+Z$/, '+01:00') : v]));
const pick = (o, keys) => Object.fromEntries(keys.filter((k) => k in o).map((k) => [k, o[k]]));
const STORAGE_KEYS = ['device_id', 'battery_profile', 'profile_adjustment', 'levelized_cost_of_storage_amt_kwh', 'min_charge_power_w',
  'charge_rates', 'grid_export_rates', 'pv_charge_switchable', 'adapter_supports_discharge_limit', 'min_soc_percentage',
  'max_soc_percentage', 'full_charge_soc_percentage', 'full_charge_allow_grid', 'min_soc_deadline_datetime'];
const INVERTER_KEYS = ['device_id', 'inverter_profile', 'profile_adjustment', 'battery_id', 'dc_to_ac_efficiency_reference_load_fraction'];

// evFields: Felder, die das Schema zusätzlich kennt (gemeinsames Speichermodell:
// GET /v1/config zeigt sie auch mit null und auch am Hausakku).
async function createOhm({ evFields = [] } = {}) {
  const ohm = {
    evFields,
    cfg: freshConfig(), profiles: { battery: {}, inverter: {} }, puts: [], gets: [], optimizeBodies: [], rejected: [],
    rawText: {}, tamperConfig: null, tamperNative: null, tamperSolution: null, tamperPlan: null, tamperProfile: null, onOptimize: null, ignorePut: () => false,
    writes: [], runNo: 0, native: null, plan: null, fraction: 1, controls: null, rows: null, down: false,
  };
  const effective = (cfg) => {
    const out = structuredClone(cfg);
    for (const group of ['batteries', 'electric_vehicles']) {
      for (const d of Object.values(out.devices[group] || {})) {
        const prof = ohm.profiles.battery[d.battery_profile];
        const adj = d.profile_adjustment || {};
        const ok = prof && adj.nominal_capacity_wh;
        const lim = (map, cap) => (ok ? Math.min(prof[map].values[0][0], cap ?? 5000) : null);
        d.effective_nominal_capacity_wh = ok ? adj.nominal_capacity_wh : null;
        d.effective_max_charge_power_w = lim('charge_limit_crate', adj.max_charge_power_w);
        d.effective_max_discharge_power_w = lim('discharge_limit_crate', adj.max_discharge_power_w);
        d.effective_charging_efficiency = ok ? prof.charge_efficiency.efficiency[0] : null;
        d.effective_discharging_efficiency = ok ? prof.discharge_efficiency.efficiency[0] : null;
        d.effective_min_soc_percentage = ok ? d.min_soc_percentage : null;
        d.effective_max_soc_percentage = ok ? d.max_soc_percentage : null;
      }
    }
    for (const d of Object.values(out.devices.inverters || {})) {
      const prof = ohm.profiles.inverter[d.inverter_profile || 'generic-hybrid'];
      const adj = d.profile_adjustment || {};
      const ok = prof && adj.nominal_power_w;
      d.effective_max_power_w = ok ? adj.nominal_power_w : null;
      d.effective_max_ac_charge_power_w = ok ? Math.min(adj.nominal_power_w, adj.max_ac_charge_power_w ?? Infinity) : null;
      d.effective_ac_to_dc_efficiency = ok ? prof.ac_to_dc_efficiency.efficiency[0] : null;
      d.effective_dc_to_ac_efficiency = ok ? curveValueAt(prof.dc_to_ac_efficiency, d.dc_to_ac_efficiency_reference_load_fraction) : null;
    }
    return out;
  };
  ohm.effective = () => effective(ohm.cfg);
  const put = (path, value) => {
    const keys = path.split('/');
    let node = ohm.cfg;
    for (const k of keys.slice(0, -1)) { node = node[k]; if (!node || typeof node !== 'object') return false; }
    const last = keys[keys.length - 1];
    if (!(last in node)) return false;
    let v = value;
    if (keys[0] === 'devices' && (last === 'batteries' || last === 'electric_vehicles')) {
      if (Array.isArray(v)) return false;
      v = Object.fromEntries(Object.entries(v).map(([id, d]) => [id, {
        ...localTimes(pick(d, STORAGE_KEYS)), // Rest still verworfen
        ...localTimes(Object.fromEntries(ohm.evFields.map((k) => [k, d[k] ?? null]))),
      }]));
    } else if (path === 'devices/home_appliances') {
      if (Object.values(v).some((d) => !Number.isInteger(d.consumption_wh))) return false;
      v = Object.fromEntries(Object.entries(v).map(([id, d]) => [id, { deadline_datetime: null, earliest_start_datetime: null, ...localTimes(d) }]));
    } else if (path === 'devices/inverters') {
      v = Object.fromEntries(Object.entries(v).map(([id, d]) => [id, pick(d, INVERTER_KEYS)]));
    }
    node[last] = v;
    return true;
  };
  const run = (body) => {
    ohm.runNo += 1;
    const e = effective(ohm.cfg);
    const b = e.devices.batteries.battery1;
    const inv = e.devices.inverters.inverter1;
    const start = Math.floor(Date.now() / SLOT) * SLOT;
    const iso = (k) => new Date(start + k * SLOT).toISOString();
    const dm = e.feedintariff.direct_marketing_enabled;
    const controls = ohm.controls || { battery1_export: dm ? [0, 0.5] : [0, 0], battery1_pv_charge: [1, 1] };
    const vehicles = Object.keys(e.devices.electric_vehicles);
    const now = new Date().toISOString();
    ohm.native = {
      id: `ohmrakel42@${ohm.runNo}`, generated_at: now, start_datetime: iso(0), observation_datetime: now,
      interval_seconds: e.optimization.interval_sec, first_slot_fraction: ohm.fraction,
      battery_ids: ['battery1'], vehicle_ids: vehicles, appliance_ids: [], thermal_ids: [],
      optimization_solution_id: `optimization-ohmrakel42@${ohm.runNo}`, energy_management_plan_id: `plan-ohmrakel42@${ohm.runNo}`,
      storage_limits: {
        battery1: {
          capacity_wh: b.effective_nominal_capacity_wh, initial_soc_percentage: body.soc?.battery1 ?? 0,
          min_soc_percentage: b.effective_min_soc_percentage, max_charge_power_w: b.effective_max_charge_power_w,
          max_discharge_power_w: b.effective_max_discharge_power_w,
          max_grid_charge_power_dc_w: inv.effective_max_ac_charge_power_w * inv.effective_ac_to_dc_efficiency, discharging_efficiency: 0.97,
        },
        ...Object.fromEntries(vehicles.map((id) => [id, {
          capacity_wh: e.devices.electric_vehicles[id].effective_nominal_capacity_wh, initial_soc_percentage: body.soc?.[id] ?? 0,
          min_soc_percentage: 0, max_charge_power_w: e.devices.electric_vehicles[id].effective_max_charge_power_w,
        }])),
      },
      controls, terminal_value: { mode: 'TAIL', battery_energy_wh: 5000, credited_euro: 1, curve: { energy_wh: [0, 10000], marginal_euro_per_kwh: [0.25] } }, warnings: [],
    };
    const rows = ohm.rows || [
      [{ imp: 4800 * ohm.fraction, exp: 0, dis: 0, ac: 0.9 }, { pv: 0, load: 400 }],
      [{ imp: 0, exp: 3000, dis: 1, ac: 0, pvc: 0 }, { pv: 0, load: 400 }],
    ];
    ohm.solution = {
      id: ohm.native.optimization_solution_id, generated_at: now, comment: 'OHMRAKEL42 optimization solution.', valid_from: iso(0), valid_until: iso(rows.length),
      total_costs_amt: 1, total_revenues_amt: 1, total_losses_energy_wh: 1,
      solution: { data: Object.fromEntries(rows.map(([r], k) => [iso(k), {
        battery1_soc_factor: 0.5, grid_consumption_energy_wh: r.imp, grid_feedin_energy_wh: r.exp, costs_amt: 0, revenue_amt: 0,
        genetic_discharge_allowed_factor: r.dis, genetic_ac_charge_factor: r.ac, genetic_dc_charge_factor: r.pvc ?? 1,
        genetic_ev_charge_factor: vehicles.length ? (r.ev ?? 0.5) : 0, ...(vehicles.length ? { ev11_soc_factor: 0.4 } : {}),
        ...(r.extra || {}),
      }])) },
      prediction: { data: Object.fromEntries(rows.map(([, p], k) => [iso(k), {
        pvforecast_ac_energy_wh: p.pv, loadforecast_energy_wh: p.load, elec_price_amt_kwh: 0.3, feed_in_tariff_amt_kwh: 'feedIn' in p ? p.feedIn : 0.1,
      }])) },
    };
    ohm.plan = {
      id: ohm.native.energy_management_plan_id, generated_at: now, comment: 'OHMRAKEL42 energy management plan.',
      valid_until: iso(rows.length),
      instructions: [['FORCED_CHARGE', 1], ['GRID_SUPPORT_EXPORT', 0.5]].map(([m, f], k) => ({
        type: 'FRBCInstruction', actuator_id: 'battery1', resource_id: 'battery1', execution_time: iso(k), operation_mode_id: m, operation_mode_factor: f,
      })),
    };
  };
  const server = http.createServer((req, res) => {
    let raw = '';
    req.on('data', (c) => { raw += c; });
    req.on('end', () => {
      const send = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(body)); };
      const body = raw ? JSON.parse(raw) : undefined;
      if (ohm.down) return send(503, {});
      if (req.method !== 'GET') ohm.writes.push(`${req.method} ${req.url}`);
      // Rohtext je Pfad, z. B. ungültiges JSON mit nacktem NaN.
      if (req.method === 'GET' && ohm.rawText[req.url]) { res.writeHead(200, { 'Content-Type': 'application/json' }); return res.end(ohm.rawText[req.url]()); }
      if (req.method === 'GET') {
        ohm.gets.push(req.url);
        if (req.url === '/v1/config') { const c = effective(ohm.cfg); ohm.tamperConfig?.(c); return send(200, c); }
        if (req.url.startsWith('/v1/profile/')) {
          const [, , , kind, name] = req.url.split('/');
          const doc = ohm.profiles[kind]?.[name];
          if (!doc) return send(404, {});
          const d = structuredClone(doc); ohm.tamperProfile?.(d, name); return send(200, d);
        }
        if (req.url === '/v1/health') return send(200, { status: 'alive', version: 'ohm' });
        if (req.url === '/v1/measurement/keys') return send(200, ['battery1-soc-factor', ...Object.keys(ohm.cfg.devices.electric_vehicles).map((id) => `${id}-soc-factor`)]);
        if (req.url === '/v1/energy-management/optimization/solution') {
          if (!ohm.solution) return send(404, {});
          const s = structuredClone(ohm.solution); ohm.tamperSolution?.(s); return send(200, s);
        }
        if (req.url === '/v1/energy-management/plan') {
          if (!ohm.plan) return send(404, {});
          const p = structuredClone(ohm.plan); ohm.tamperPlan?.(p); return send(200, p);
        }
        if (req.url === '/v1/energy-management/optimization/solution/OHMRAKEL42') {
          if (!ohm.native) return send(404, {});
          const n = structuredClone(ohm.native); ohm.tamperNative?.(n); return send(200, n);
        }
        return send(404, {});
      }
      if (req.method === 'PUT' && req.url.startsWith('/v1/profile/')) {
        const [, , , kind, name] = req.url.split('/');
        ohm.puts.push({ section: `profile/${kind}/${name}`, body });
        if (!ohm.ignorePut(`profile/${kind}/${name}`)) ohm.profiles[kind][name] = body;
        return send(200, body);
      }
      if (req.method === 'PUT' && req.url === '/v1/config/file') return send(200, {});
      if (req.method === 'PUT' && req.url.startsWith('/v1/config/')) {
        const section = req.url.slice('/v1/config/'.length);
        ohm.puts.push({ section, body });
        // Wie d3745ea0 (und PROD, main): Die Antwort ist die ganze Config.
        if (ohm.ignorePut(section)) return send(200, effective(ohm.cfg)); // 200, aber wirkungslos
        if (!put(section, body)) { ohm.rejected.push(section); return send(400, { detail: section }); }
        return send(200, effective(ohm.cfg));
      }
      if (req.method === 'POST' && req.url === '/v1/optimize') {
        ohm.optimizeBodies.push(body);
        // Wie d3745ea0: ein Ladestand für ein nicht angemeldetes Gerät bricht den Lauf ab.
        const known = [...Object.keys(ohm.cfg.devices.batteries), ...Object.keys(ohm.cfg.devices.electric_vehicles)];
        const unknown = Object.keys(body.soc || {}).filter((id) => !known.includes(id));
        if (unknown.length) return send(503, { detail: `SoC supplied for unconfigured devices: ['${unknown.join("', '")}'].` });
        run(body);
        Promise.resolve(ohm.onOptimize?.()).then(() => send(200, { start_solution: null }));
        return undefined;
      }
      return send(200, {});
    });
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  ohm.url = `http://127.0.0.1:${server.address().port}`;
  ohm.close = () => new Promise((r) => { server.closeAllConnections?.(); server.close(r); });
  ohm.last = (section) => ohm.puts.filter((p) => p.section === section).at(-1)?.body;
  return ohm;
}

const CURVE = { status: 'ok', pnomW: 24_000, points: [[0.05, 0.9], [0.5, 0.93], [0.9, 0.89]], referenceFrac: 0.5725, referenceEta: 0.906 };
function setup(ohm, over = {}, top = {}, car = null) {
  const lock = { on: false };
  const logs = [];
  const state = { victron: { soc: 37, minSocPct: 5, evSocPct: 40 }, optimizer: {}, ctrl: {}, schedule: {} };
  const cfg = {
    timeZone: 'Europe/Berlin', httpPort: 28599, gridConnection: { limitKw: 29 },
    userEnergyPricing: { costs: { batteryBaseCtKwh: 3 } }, ...top,
    optimizer: {
      eosProxy: { enabled: true, url: ohm.url }, batteryCapacityWh: 77_000, maxChargeW: 27_000, maxDischargeW: 27_000,
      inverterMaxPowerW: 24_000, roundTripEfficiency: 0.9504, hardFloorSocPct: 5, maxSocPct: 100, eosOptimizationIntervalSec: 900,
      allowGridCharge: true, eosGridHoldEnabled: true, mispel: { mode: 'pauschal' }, tariff: { feedInMode: 'spot' }, ...over,
    },
  };
  const ctx = {
    state, getCfg: () => cfg, pushLog: (type, data) => logs.push({ type, data }),
    gridShare: { isLocked: () => lock.on }, inverterCurve: { get: () => CURVE },
    vehicleMqtt: { getState: () => (car ? { ...car, socAt: Date.now() } : null) },
  };
  const sync = createEosConfigSync(ctx);
  ctx.eosConfigSync = sync;
  const adapter = createEosAdapter(ctx, { timeoutMs: 5000 });
  const trigger = createEosRunTrigger({
    // Wie index.js: Läufe nur, wenn ein unterstütztes EOS erkannt ist.
    isActive: () => state.optimizer?.eos?.supported === true, getIntervalSec: () => 900, getSlotSec: () => 900, getHorizonHours: () => null,
    collectSoc: () => createEosForecastBridge(ctx).socForRun(),
    postOptimize: (b) => adapter.triggerOptimization(b, 5000),
    verifyBeforeRun: () => sync.verifyBeforeRun(), verifyAfterRun: (r) => sync.verifyAfterRun(r), state, pushLog: ctx.pushLog,
  });
  return { ctx, cfg, state, logs, lock, sync, adapter, trigger };
}
const pull = async ({ adapter }) => {
  const solution = await adapter.getOptimizationSolution(800);
  const plan = await adapter.pullSchedule({ solution });
  return { solution, plan, setpoints: await adapter.pullGridSetpoints(undefined, { solution, planSlots: plan }) };
};

let ohm;
afterEach(async () => { if (ohm) { await ohm.close(); ohm = null; } });

describe('OHMRAKEL42 erkennen', () => {
  it('an allen Merkmalen zusammen, auch ohne Geräte', () => {
    const caps = detectEosCapabilities(freshConfig());
    assert.equal(caps.flavor, EOS_FLAVOR.OHMRAKEL42);
    assert.equal(caps.supported, true);
    assert.equal(caps.inverterEfficiencyCurve, true);
    assert.equal(caps.gridImportLimit, true);
    assert.equal(caps.evChargeStart, false);
    assert.equal(caps.evSocValue, false);
  });
  // Unsere OHM-Version bringt alte rc3-Felder als veraltet zurück (KOMPAT). Sie
  // zeigt sie und nimmt sie an, rechnet aber weiter mit OHMRAKEL42.
  const legacy = (c) => {
    Object.assign(c.optimization, {
      algorithm: 'GENETIC', interval: 900,
      genetic: { interval_sec: 900, horizon_hours: 24, tail_horizon_hours: 48, generations: 400, individuals: 300, fitness_cache_max_entries: 0, penalties: {} },
      genetic0: { interval_sec: 3600 },
    });
    return c;
  };
  const genetic = (extra = {}) => ({
    optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900, horizon_hours: 24, tail_horizon_hours: 48, penalties: {}, ...extra }, genetic0: {}, self_consumption_interpolator: 'scipy' },
    feedintariff: { provider: null, direct_marketing_enabled: false },
    devices: { batteries: { battery1: { charge_start_datetime: null, soc_value_steps: null } }, inverters: { inverter1: { max_grid_import_power_w: null } }, electric_vehicles: {}, home_appliances: {} },
  });

  it('OHM mit und ohne alte Felder, rc3, af0059e5 und unbekanntes EOS sind eindeutig', () => {
    const rc3 = genetic();
    rc3.devices = { batteries: { battery1: {} }, inverters: {}, electric_vehicles: {}, home_appliances: {} };
    for (const [name, config, flavor, supported] of [
      ['OHM ohne alte Felder', freshConfig(), 'ohmrakel42', true],
      ['OHM mit alten Feldern', legacy(freshConfig()), 'ohmrakel42', true],
      ['GENETIC 0.4.0rc3', rc3, 'upstream-genetic', true],
      ['unser af0059e5', genetic({ fitness_cache_max_entries: 0 }), 'upstream-genetic', true],
      ['unbekanntes EOS', { optimization: {}, feedintariff: {}, devices: {} }, 'unknown', false],
    ]) {
      const caps = detectEosCapabilities(config);
      assert.deepEqual([caps.flavor, caps.supported], [flavor, supported], name);
    }
    // Ein GENETIC-Schalter gibt es bei OHM nicht, auch wenn EOS das Feld zeigt.
    assert.equal(detectEosCapabilities(legacy(freshConfig())).fitnessCacheLimit, false);
    assert.equal(detectEosCapabilities(genetic({ fitness_cache_max_entries: 0 })).fitnessCacheLimit, true);
  });

  it('nur ein Teil der OHM-Merkmale, mit oder ohne alte Felder: nicht eindeutig, nie GENETIC', () => {
    const changes = [
      (c) => { delete c.optimization.search; }, (c) => { delete c.optimization.search.effort; }, (c) => { delete c.optimization.interval_sec; },
      (c) => { delete c.optimization.penalties; }, (c) => { delete c.devices.grid_connection; },
      (c) => { delete c.devices.grid_connection.import_limit_w; }, (c) => { delete c.feedintariff; },
    ];
    for (const change of changes) {
      for (const base of [freshConfig(), legacy(freshConfig())]) {
        change(base);
        const caps = detectEosCapabilities(base);
        assert.deepEqual([caps.flavor, caps.supported], ['ohmrakel42-unclear', false], change.toString());
        assert.match(caps.reason, /OHMRAKEL42/);
      }
    }
  });

  it('OHM mit alten Feldern: nie ein GENETIC-Feld, weder im Abgleich noch per Knopf, Lauf und Plan geprüft', async () => {
    ohm = await createOhm();
    legacy(ohm.cfg);
    const before = structuredClone({ genetic: ohm.cfg.optimization.genetic, genetic0: ohm.cfg.optimization.genetic0, algorithm: ohm.cfg.optimization.algorithm });
    const t = setup(ohm, { eosGeneticGenerations: 100, eosFitnessCacheMaxEntries: 5000 });
    assert.equal((await t.sync.sync()).ok, true);
    const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } });
    c.state.optimizer = t.state.optimizer;
    t.ctx.state = c.state;
    await call(c, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.deepEqual(ohm.puts.filter((p) => /genetic|algorithm|optimization\/interval$/.test(p.section)), []);
    assert.deepEqual({ genetic: ohm.cfg.optimization.genetic, genetic0: ohm.cfg.optimization.genetic0, algorithm: ohm.cfg.optimization.algorithm }, before);
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    assert.ok((await pull(t)).solution);
  });

  it('nicht eindeutig: nichts schreiben (Abgleich, Auto, Knopf), kein Lauf, kein Plan', async () => {
    for (const known of [false, true]) {
      ohm = await createOhm();
      legacy(ohm.cfg);
      const t = setup(ohm, { eosOptimizeEv: true, evCapacityWh: 75_000, evMaxChargeW: 11_000 }, {}, { plugged: true, socPct: 40 });
      if (known) { // vorher sicher erkannt, dann hinter derselben Adresse getauscht
        t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
      }
      delete ohm.cfg.optimization.search;
      const res = await t.sync.sync();
      assert.equal(res.skipped, 'eos_unsupported');
      await t.sync.syncEv();
      assert.deepEqual(ohm.puts, []);
      assert.equal(t.state.optimizer.eos.flavor, 'ohmrakel42-unclear');
      const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } });
      c.state.optimizer = t.state.optimizer;
      t.ctx.state = c.state;
      const pressed = await call(c, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
      assert.equal(pressed.status, 409);
      assert.deepEqual(ohm.puts, []);
      assert.equal((await t.trigger.trigger('test')).ok, false);
      assert.deepEqual(ohm.optimizeBodies, []);
      ohm.solution = { id: 'optimization-genetic@1', generated_at: new Date().toISOString(), solution: { data: { [new Date().toISOString()]: {} } } };
      assert.equal(await t.adapter.getOptimizationSolution(10), null, 'auch ein Plan mit fremder Kennung bleibt draußen');
      await ohm.close();
    }
    ohm = null;
  });

  it('Knopf bei altem GENETIC-Merker: verrät die erste Antwort ein nicht eindeutiges EOS, hört er auf', async () => {
    ohm = await createOhm();
    legacy(ohm.cfg);
    delete ohm.cfg.optimization.search;
    const t = setup(ohm);
    t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
    const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } });
    c.state.optimizer = t.state.optimizer;
    t.ctx.state = c.state;
    const pressed = await call(c, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
    assert.equal(pressed.status, 409);
    // Die Geräteliste lehnt EOS ab (400). Die erste angenommene Anfrage verrät es, danach kommt keine mehr.
    assert.deepEqual(ohm.puts.map((p) => p.section).filter((x) => !ohm.rejected.includes(x)), ['devices/max_batteries']);
    assert.equal(ohm.puts.at(-1).section, 'devices/max_batteries');
    assert.deepEqual(ohm.puts.filter((p) => p.section === 'ems/mode'), []);
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
  });

  it('nicht eindeutig: auch Prognose-Brücke, Takt, Lauf und Speichern schreiben nichts (Codex a7705378)', async () => {
    const t0 = Math.floor(Date.now() / SLOT) * SLOT;
    const mk = (key, v) => Array.from({ length: 4 * 48 }, (_, k) => ({ start: new Date(t0 + k * SLOT).toISOString(), end: new Date(t0 + (k + 1) * SLOT).toISOString(), [key]: v }));
    const forecastService = { buildForecastResponse: async () => ({ pv: { slots: mk('powerW', 1000) }, load: { slots: mk('powerW', 500) }, price: { slots: mk('ctKwh', 20) } }) };
    for (const unclear of [false, true]) {
      ohm = await createOhm();
      legacy(ohm.cfg);
      if (unclear) delete ohm.cfg.optimization.search;
      const t = setup(ohm);
      t.ctx.forecastService = forecastService;
      // Alter Stand im selben Prozess: supported war einmal true.
      t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
      const bridge = createEosForecastBridge(t.ctx);
      // Wie server.js (Start, Takt, Speichern): erst abgleichen, dann pushen.
      await t.sync.sync();
      const push = await bridge.push();
      const prep = await bridge.prepareRun();
      await bridge.pushFreshSoc();
      const interval = await t.adapter.setEmsIntervalSec(300);
      const saved = await t.sync.persist();
      const run = await t.adapter.triggerOptimization({ soc: { battery1: 50 } }, 2000);
      if (!unclear) {
        assert.ok(ohm.writes.some((w) => w.includes('/v1/prediction/import/')), 'Gegenprobe: sonst schreibt die Brücke');
        assert.equal(prep.ok, true, JSON.stringify(prep));
      } else {
        assert.deepEqual(ohm.writes, []);
        for (const r of [push, prep, interval, run]) assert.equal(r.ok, false, JSON.stringify(r));
        assert.notEqual(saved?.ok, true);
      }
      await ohm.close();
    }
    ohm = null;
  });

  it('EOS getauscht, GENETIC noch gemerkt: die Brücke merkt es an der ersten Antwort, kein weiteres GENETIC-Feld', async () => {
    const t0 = Math.floor(Date.now() / SLOT) * SLOT;
    const mk = (key, v) => Array.from({ length: 4 * 48 }, (_, k) => ({ start: new Date(t0 + k * SLOT).toISOString(), end: new Date(t0 + (k + 1) * SLOT).toISOString(), [key]: v }));
    for (const unclear of [false, true]) {
      ohm = await createOhm();
      legacy(ohm.cfg);
      if (unclear) delete ohm.cfg.optimization.search;
      const t = setup(ohm);
      t.ctx.forecastService = { buildForecastResponse: async () => ({ pv: { slots: mk('powerW', 1000) }, load: { slots: mk('powerW', 500) }, price: { slots: mk('ctKwh', 20) } }) };
      t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
      const bridge = createEosForecastBridge(t.ctx);
      const prep = await bridge.prepareRun();
      assert.equal(prep.ok, false, 'dieser Lauf fällt aus');
      const config = ohm.writes.filter((w) => w.includes('/v1/config/'));
      assert.equal(config.length, 1, JSON.stringify(config));
      assert.equal(t.state.optimizer.eos.flavor, unclear ? 'ohmrakel42-unclear' : 'ohmrakel42');
      assert.equal(t.state.optimizer.eos.supported, !unclear);
      await ohm.close();
    }
    ohm = null;
  });

  it('Web-Prozess: `supported` und Grund passen immer zur Fassung (Codex a7705378)', () => {
    const state = { optimizer: { eos: { flavor: 'upstream-genetic', supported: true, reason: null } } };
    const eos = () => [state.optimizer.eos.flavor, state.optimizer.eos.supported, Boolean(state.optimizer.eos.reason)];
    const apply = (args) => applyRuntimeEosRun(state, buildRuntimeSnapshot(args));
    apply({ eosFlavor: 'ohmrakel42-unclear', eosSupported: false });
    assert.deepEqual(eos(), ['ohmrakel42-unclear', false, true]);
    apply({ eosFlavor: null, eosSupported: null });
    assert.deepEqual(eos(), ['ohmrakel42-unclear', false, true], 'unbekannt ist keine Entwarnung');
    apply({ eosFlavor: 'upstream-genetic', eosSupported: true });
    assert.deepEqual(eos(), ['upstream-genetic', true, false]);
    apply({ eosFlavor: 'ohmrakel42-unclear', eosSupported: false });
    apply({ eosFlavor: 'ohmrakel42', eosSupported: true, eosOhm: { check: null } });
    assert.deepEqual(eos(), ['ohmrakel42', true, false]);
    apply({ eosFlavor: 'ohmrakel42-unclear', eosSupported: false });
    apply({ eosFlavor: 'old-03', eosSupported: false });
    assert.deepEqual(eos().slice(0, 2), ['old-03', false]);
  });

  it('Web-Prozess erholt sich auch nach einem Zwischenstand „unbekannt“ (Codex 0a7545f2)', () => {
    const run = (start, steps) => {
      const state = { optimizer: { eos: { ...start } } };
      return steps.map((args) => {
        applyRuntimeEosRun(state, buildRuntimeSnapshot(args));
        return [state.optimizer.eos.flavor, state.optimizer.eos.supported];
      });
    };
    const ohmState = { flavor: 'ohmrakel42', supported: true };
    // Runtime startet neu, EOS gerade nicht erreichbar (unknown/null), dann GENETIC.
    assert.deepEqual(run(ohmState, [{ eosFlavor: 'unknown', eosSupported: null }, { eosFlavor: 'upstream-genetic', eosSupported: true }]),
      [['ohmrakel42', true], ['upstream-genetic', true]]);
    assert.deepEqual(run({ flavor: 'ohmrakel42-unclear', supported: false }, [{ eosFlavor: 'unknown', eosSupported: null }, { eosFlavor: 'upstream-genetic', eosSupported: true }]),
      [['ohmrakel42-unclear', false], ['upstream-genetic', true]]);
    // Erreichbar, aber fremd (unknown/false), danach GENETIC, dann wieder OHM.
    assert.deepEqual(run(ohmState, [
      { eosFlavor: 'unknown', eosSupported: false }, { eosFlavor: 'upstream-genetic', eosSupported: true },
      { eosFlavor: 'unknown', eosSupported: null }, { eosFlavor: 'ohmrakel42', eosSupported: true, eosOhm: { check: null } },
    ]), [['unknown', false], ['upstream-genetic', true], ['upstream-genetic', true], ['ohmrakel42', true]]);
    // Auch mit mitgelieferten OHM-Daten ändert „nicht erreichbar“ nichts.
    assert.deepEqual(run(ohmState, [{ eosFlavor: 'unknown', eosSupported: null, eosOhm: { check: null } }]), [['ohmrakel42', true]]);
    // Gleiche Fassung, nur „unterstützt“ ändert sich.
    assert.deepEqual(run({ flavor: 'ohmrakel42', supported: null }, [{ eosFlavor: 'ohmrakel42', eosSupported: true }, { eosFlavor: 'ohmrakel42', eosSupported: null }]),
      [['ohmrakel42', true], ['ohmrakel42', true]]);
    assert.deepEqual(run(ohmState, [{ eosFlavor: 'upstream-genetic', eosSupported: false }, { eosFlavor: 'upstream-genetic', eosSupported: true }]),
      [['upstream-genetic', false], ['upstream-genetic', true]]);
    // Nie etwas mit OHM: der eigene Stand des Web-Prozesses bleibt wie bisher unberührt.
    assert.deepEqual(run({ flavor: 'upstream-genetic', supported: true }, [{ eosFlavor: 'unknown', eosSupported: false }, { eosFlavor: 'dv-fork', eosSupported: false }]),
      [['upstream-genetic', true], ['upstream-genetic', true]]);
  });

  it('Web-Prozess übernimmt „nicht eindeutig“ und gibt es nach einem Wechsel wieder frei', () => {
    const state = { optimizer: { eos: { flavor: 'upstream-genetic' } } };
    applyRuntimeEosRun(state, { eosFlavor: 'ohmrakel42-unclear', eosOhm: null });
    assert.equal(state.optimizer.eos.flavor, 'ohmrakel42-unclear');
    applyRuntimeEosRun(state, { eosFlavor: null, eosOhm: null });
    assert.equal(state.optimizer.eos.flavor, 'ohmrakel42-unclear', 'unbekannt ist keine Entwarnung');
    applyRuntimeEosRun(state, { eosFlavor: 'upstream-genetic', eosOhm: null });
    assert.equal(state.optimizer.eos.flavor, 'upstream-genetic');
  });
});

describe('OHMRAKEL42: Werte schreiben', () => {
  it('alle Werte auf OHM-Pfaden, nichts abgelehnt, keine entfallenen Schlüssel', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    const res = await t.sync.sync();
    assert.equal(res.ok, true, JSON.stringify(res.errors));
    assert.deepEqual(ohm.rejected, []);
    assert.deepEqual(ohm.puts.filter((p) => /genetic|algorithm|generations|individuals|fitness_cache/.test(p.section)), []);
    const b = ohm.last('devices/batteries').battery1;
    assert.deepEqual(b.profile_adjustment, { nominal_capacity_wh: 77_000, max_charge_power_w: 27_000, max_discharge_power_w: 27_000, full_charge_detect_percentage: 99 });
    assert.equal(b.levelized_cost_of_storage_amt_kwh, 0.03);
    assert.deepEqual(b.grid_export_rates, [0.25, 0.5, 0.75, 1]);
    assert.equal(b.charge_rates.length, 11);
    assert.equal(b.capacity_wh, undefined);
    const inv = ohm.last('devices/inverters').inverter1;
    assert.deepEqual(inv.profile_adjustment, { nominal_power_w: 24_000, max_ac_charge_power_w: 24_000 });
    assert.equal(inv.dc_to_ac_efficiency_reference_load_fraction, 0.5725);
    const ip = ohm.last('profile/inverter/dvhub-inverter');
    assert.deepEqual(ip.dc_to_ac_efficiency, { load_fraction: [0.05, 0.5, 0.9], efficiency: [0.9, 0.93, 0.89] });
    assert.deepEqual(ip.ac_to_dc_efficiency.efficiency, [1, 1]);
    assert.equal(ip.power_derating, null);
    const bp = ohm.last('profile/battery/dvhub-battery');
    assert.ok(Math.abs(bp.charge_efficiency.efficiency[0] - Math.sqrt(0.9504)) < 1e-12);
    assert.deepEqual(bp.units, { temperature: 'degC', soc: 'percent', limit: 'W' });
    assert.equal(ohm.last('devices/grid_connection/import_limit_w'), 28_000);
    assert.equal(ohm.last('devices/grid_connection/import_limit_penalty_eur_per_kwh'), 10);
    assert.equal(ohm.last('optimization/interval_sec'), 900);
    assert.equal(ohm.last('optimization/terminal_value_mode'), 'AUTO');
    assert.deepEqual(ohm.last('optimization/penalties'), { ev_soc_miss: 10, ac_charge_break_even: 1, battery_full_charge_miss: 10 });
    const order = ohm.puts.map((p) => p.section);
    assert.ok(order.indexOf('profile/inverter/dvhub-inverter') < order.indexOf('devices/inverters'));
    assert.ok(order.indexOf('devices/grid_connection/import_limit_w') < order.indexOf('devices/inverters'));
  });

  it('Netzlade-Sperre steht als 0 in profile_adjustment und wirkt', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { allowGridCharge: false });
    await t.sync.sync();
    assert.equal(ohm.last('devices/inverters').inverter1.profile_adjustment.max_ac_charge_power_w, 0);
    assert.equal(ohm.effective().devices.inverters.inverter1.effective_max_ac_charge_power_w, 0);
    assert.equal((await t.trigger.trigger('test')).ok, true);
  });

  it('Netzstrom-Sperre: Direktvermarktung und PV-Schalter wechseln immer zusammen', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    for (const locked of [false, true, false]) {
      t.lock.on = locked;
      await t.sync.sync();
      assert.equal(ohm.cfg.feedintariff.direct_marketing_enabled, !locked);
      assert.equal(ohm.cfg.devices.batteries.battery1.pv_charge_switchable, !locked);
      assert.deepEqual(ohm.cfg.devices.batteries.battery1.grid_export_rates, [0.25, 0.5, 0.75, 1]);
      assert.equal((await t.trigger.trigger('test')).ok, true);
      assert.equal(t.state.optimizer.eosOhm.approved.directMarketing, !locked);
    }
  });

  it('feste Vergütung: keine Direktvermarktung, kein PV-Schalter', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { tariff: { feedInMode: 'fixed' } });
    await t.sync.sync();
    assert.equal(ohm.cfg.feedintariff.direct_marketing_enabled, false);
    assert.equal(ohm.cfg.devices.batteries.battery1.pv_charge_switchable, false);
  });

  it('Steuerzeitraum und Schwanz gehen auf die OHM-Pfade', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    const now = Date.now();
    const slots = (value, key) => Array.from({ length: 160 }, (_, k) => {
      const s = Math.floor(now / SLOT) * SLOT + (k - 4) * SLOT;
      return { start: new Date(s).toISOString(), end: new Date(s + SLOT).toISOString(), [key]: value };
    });
    t.ctx.forecastService = { buildForecastResponse: async () => ({ pv: { slots: slots(0, 'powerW') }, load: { slots: slots(800, 'powerW') }, price: { slots: slots(20, 'ctKwh') } }) };
    await t.sync.sync();
    await createEosForecastBridge(t.ctx).push();
    assert.deepEqual(ohm.rejected, []);
    assert.equal(ohm.cfg.optimization.horizon_hours, t.state.optimizer.eosControlHorizonH);
    assert.ok(ohm.puts.some((p) => p.section === 'optimization/tail_horizon_hours'));
    assert.ok(!ohm.puts.some((p) => p.section.includes('genetic')));
    // Der Steuerzeitraum zählt beim Rücklesen mit.
    ohm.ignorePut = (s) => s === 'optimization/horizon_hours';
    ohm.cfg.optimization.horizon_hours += 1;
    const res = await t.trigger.trigger('test');
    assert.match(res.skipped, /optimization\.horizon_hours/);
  });

  it('EOS rechnet bei OHM nie nach eigenem Takt; die Einstellung wird gemeldet', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { eosStartAfterPreviousRun: true });
    await t.sync.sync();
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    assert.match(ohmNotice(t.state).text, /EOS-eigener Takt/);
  });
});

describe('OHMRAKEL42: E-Auto', () => {
  // Werte wie in Christins Einstellung: 75 kWh, 11 kW, Min 0 %, Max 90 %.
  const EV = { eosOptimizeEv: true, evPlanOnlyWhenPlugged: false, evCapacityWh: 75_000, evMaxChargeW: 11_000, evMinSocPct: 0, evMaxSocPct: 90 };
  const hhmm = (ms) => new Intl.DateTimeFormat('en-GB', { timeZone: 'Europe/Berlin', hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }).format(new Date(ms));
  const week = (arrivalH, departureH, minSocPct = 60) => ({
    evDepartureEnabled: true, evTargetMode: 'percent', evTargetValue: 60,
    evWeeklyPlan: [1, 2, 3, 4, 5, 6, 7].map((day) => ({
      day, arrival: hhmm(Date.now() + arrivalH * 3600_000), departure: hhmm(Date.now() + departureH * 3600_000), minSocPct, tripSocPct: 12,
    })),
  });

  it('angesteckt: alle Werte auf OHM-Pfaden, zurückgelesen und im Lauf', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { ...EV, ...week(-3, 10) }, {}, { plugged: true, socPct: 40 });
    assert.equal((await t.sync.sync()).ok, true);
    assert.deepEqual(ohm.rejected, []);
    assert.equal(ohm.cfg.devices.max_electric_vehicles, 1);
    const ev = ohm.last('devices/electric_vehicles').ev11;
    assert.deepEqual(ev.profile_adjustment, { nominal_capacity_wh: 75_000, max_charge_power_w: 11_000, max_discharge_power_w: 11_000 });
    assert.equal(ev.battery_profile, 'dvhub-ev');
    assert.equal(ohm.profiles.battery['dvhub-ev'].charge_efficiency.efficiency[0], 0.88);
    assert.deepEqual(ev.charge_rates, [0, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1]); // nur fahrbare Stufen (ab 6 A)
    assert.deepEqual([ev.min_soc_percentage, ev.max_soc_percentage], [60, 90]);
    assert.ok(Date.parse(ev.min_soc_deadline_datetime) > Date.now());
    assert.equal('charge_start_datetime' in ev || 'soc_value_steps' in ev, false);
    assert.equal((await t.sync.syncEv()).ok, true);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.deepEqual(ohm.optimizeBodies.at(-1).soc, { battery1: 37, ev11: 40 });
    const p = await pull(t);
    assert.deepEqual(p.solution.rows.map((r) => [r.evChargeFactor, r.evSocPct]), [[0.5, 40], [0.5, 40]]);
    const fields = t.state.optimizer.eosOhm.limitations.map((l) => l.field);
    assert.ok(fields.includes('charge_start_datetime') && fields.includes('soc_value_steps'));
    assert.match(ohmNotice(t.state).text, /keine Wertstufen.*nur bis zum Mindest-Ladestand/);
  });

  it('Mindestziel schon erreicht: klare Warnung, kein Ersatzziel, Einstellungen unverändert', async () => {
    ohm = await createOhm();
    const t = setup(ohm, EV, {}, { plugged: true, socPct: 40 });
    const before = JSON.stringify(t.cfg);
    await t.sync.sync();
    const ev = ohm.last('devices/electric_vehicles').ev11;
    assert.deepEqual([ev.min_soc_percentage, ev.max_soc_percentage, ev.min_soc_deadline_datetime], [0, 100, null]);
    assert.equal(JSON.stringify(t.cfg), before);
    const notice = ohmNotice(t.state);
    assert.equal(notice.severity, 'warn');
    assert.match(notice.text, /Nicht abbildbar: ACHTUNG E-Auto: .* lädt OHMRAKEL42 das Auto nicht günstig\. Der Mindest-Ladestand \(0 %\) ist mit 40 % schon erreicht; weiter bis 90 %/);
    t.cfg.optimizer.evMinSocPct = 60; // echtes Ziel über dem Ladestand: keine Warnung
    await t.sync.sync();
    assert.doesNotMatch(ohmNotice(t.state).text, /ACHTUNG/);
  });

  it('Meldung „nicht günstig“ genau bei Min ≤ Ladestand < Max mit eingestelltem Max', async () => {
    // Ziel 50/90 aus dem Wochenplan wie auf Prod (29.11., 04:57), evMinSocPct bleibt 0.
    for (const [socPct, over, warns] of [[80, {}, true], [50, {}, true], [89, {}, true], [49, {}, false], [40, {}, false], [90, {}, false], [80, { evMaxSocPct: null }, false]]) {
      ohm = await createOhm();
      const t = setup(ohm, { ...EV, ...week(-3, 5, 50), ...over }, {}, { plugged: true, socPct });
      t.cfg.optimizer.evWeeklyPlan.forEach((d) => { d.tripSocPct = 0; });
      await t.sync.sync();
      const ev = ohm.last('devices/electric_vehicles').ev11;
      assert.equal(ev.min_soc_percentage, 50);
      assert.equal(/ACHTUNG E-Auto/.test(ohmNotice(t.state).text), warns, `SoC ${socPct}, ${JSON.stringify(over)}`);
      assert.match(ohmNotice(t.state).text, /keine Wertstufen/); // der allgemeine Hinweis bleibt immer
      await ohm.close();
    }
    ohm = null;
  });

  it('Anteil im angebrochenen ersten Slot bleibt gleich (Leistung, keine Energie)', async () => {
    ohm = await createOhm();
    const t = setup(ohm, EV, {}, { plugged: true, socPct: 40 });
    await t.sync.sync();
    ohm.fraction = 0.1;
    ohm.rows = [[{ imp: 275, exp: 0, dis: 0, ac: 0, ev: 1 }, { pv: 0, load: 0 }], [{ imp: 0, exp: 0, dis: 0, ac: 0, ev: 0 }, { pv: 0, load: 0 }]];
    assert.equal((await t.trigger.trigger('test')).ok, true);
    const { solution } = await pull(t);
    assert.equal(solution.rows[0].evChargeFactor, 1);
    assert.equal(solution.rows[0].dvhubSetpointW, 11_000);
    assert.equal(solution.rows[1].evChargeFactor, 0);
  });

  it('Mindestziel über dem Max-Ladestand hebt die Obergrenze; ohne Max gelten 100 %', async () => {
    // Wie auf Prod wirkt die Obergrenze nur mit Wochenplan; sonst bleibt es bei 100 %.
    for (const [over, want] of [[week(-3, 10, 95), [95, 95]], [week(-3, 10, 50), [50, 90]], [{ evMinSocPct: 0 }, [0, 100]], [{ ...week(-3, 10, 50), evMaxSocPct: null }, [50, 100]]]) {
      ohm = await createOhm();
      const t = setup(ohm, { ...EV, ...over }, {}, { plugged: true, socPct: 40 });
      await t.sync.sync();
      const ev = ohm.last('devices/electric_vehicles').ev11;
      assert.deepEqual([ev.min_soc_percentage, ev.max_soc_percentage], want);
      // DVhubs vorhandener Stopp am Max-Ladestand gilt genau dann, wenn EOS die Grenze hat (Codex a7abb7f8, P2).
      assert.equal(evMaxStopSocPct(t.state), want[1] < 100 ? want[1] : null);
      await ohm.close();
    }
    ohm = null;
  });

  it('nicht sicher angesteckt: bei OHM nie angemeldet, mit Grund — auch nach der Ankunftszeit', async () => {
    for (const [name, over, car] of [
      ['Ankunft in 3 h', week(3, 12), { plugged: false, socPct: 40 }],
      ['Ankunft in 3 h, Steckzustand unbekannt', week(3, 12), { socPct: 40 }],
      ['Ankunft vor 2 h, Auto fehlt noch', week(-2, 10), { plugged: false, socPct: 40 }],
      ['kein Wochenplan', {}, { plugged: false, socPct: 40 }],
      ['kein Wochenplan, Steckzustand unbekannt', {}, { socPct: 40 }],
    ]) {
      ohm = await createOhm();
      const t = setup(ohm, { ...EV, ...over }, {}, car);
      await t.sync.sync();
      assert.equal(ohm.cfg.devices.max_electric_vehicles, 0, name);
      assert.deepEqual(ohm.cfg.devices.electric_vehicles, {}, name);
      assert.equal(t.state.optimizer.eosEv.register, false, name);
      assert.equal(t.state.optimizer.eosEv.preplanBlocked, PREPLAN_NEEDS_CHARGE_START, name);
      assert.equal((await t.trigger.trigger('test')).ok, true, name);
      assert.deepEqual(Object.keys(ohm.optimizeBodies.at(-1).soc), ['battery1'], name);
      await ohm.close();
    }
    ohm = null;
  });

  describe('Ladestart und Wertstufen: jedes Feld nur, wenn das Schema es kennt', () => {
    const START = 'charge_start_datetime';
    const STEPS = 'soc_value_steps';
    const evBody = () => ohm.last('devices/electric_vehicles')?.ev11;
    const steps = [[60, 0.3], [90, 0.2]];

    for (const fields of [[], [START], [STEPS], [START, STEPS]]) {
      it(`Schema kennt ${fields.join(' und ') || 'keins von beiden'}: genau diese gehen mit, auch als null`, async () => {
        ohm = await createOhm({ evFields: fields });
        const t = setup(ohm, { ...EV, ...week(-3, 10) }, {}, { plugged: true, socPct: 40 });
        await t.sync.sync(); // erster Abgleich: das Schema zeigt sich erst am angelegten Akku
        assert.equal((await t.trigger.trigger('test')).ok, true);
        assert.deepEqual([START, STEPS].filter((k) => k in evBody()), fields);
        for (const k of fields) assert.equal(evBody()[k], null);
        for (const p of ohm.puts.filter((x) => x.section === 'devices/batteries')) {
          assert.equal(START in p.body.battery1 || STEPS in p.body.battery1, false, 'nie am Hausakku');
        }
        const missing = t.state.optimizer.eosOhm.limitations.map((l) => l.field).filter((f) => f === START || f === STEPS);
        assert.deepEqual(missing, [START, STEPS].filter((k) => !fields.includes(k)));
      });
    }

    it('nicht angesteckt: mit Ladestart-Feld Vorplanung ab Ankunft, ohne das Feld keine Anmeldung', async () => {
      for (const [fields, register] of [[[START], true], [[START, STEPS], true], [[STEPS], false], [[], false]]) {
        ohm = await createOhm({ evFields: fields });
        const t = setup(ohm, { ...EV, ...week(3, 12) }, {}, { plugged: false, socPct: 40 });
        await t.sync.sync();
        assert.equal((await t.trigger.trigger('test')).ok, true, fields.join());
        assert.equal(t.state.optimizer.eosEv.register, register, fields.join());
        assert.equal(ohm.cfg.devices.max_electric_vehicles, register ? 1 : 0, fields.join());
        if (register) {
          assert.equal(t.state.optimizer.eosEv.mode, 'preplan');
          const at = Date.parse(evBody()[START]);
          assert.ok(at > Date.now() + 2 * 3600_000 && at < Date.now() + 4 * 3600_000, `Ladestart ${evBody()[START]}`);
        } else assert.deepEqual(ohm.cfg.devices.electric_vehicles, {});
        await ohm.close();
      }
      ohm = null;
    });

    it('Auto kommt an: der Ladestart wird gelöscht (null), nichts bleibt stehen', async () => {
      ohm = await createOhm({ evFields: [START] });
      const car = { plugged: false, socPct: 40 };
      const t = setup(ohm, { ...EV, ...week(3, 12) }, {}, car);
      await t.sync.sync();
      await t.trigger.trigger('test');
      assert.ok(ohm.cfg.devices.electric_vehicles.ev11[START]);
      car.plugged = true;
      t.ctx.vehicleMqtt.getState = () => ({ ...car, socAt: Date.now() });
      assert.equal((await t.trigger.trigger('test')).ok, true);
      assert.equal(ohm.cfg.devices.electric_vehicles.ev11[START], null);
    });

    it('Rücklesen: anderer, fehlender oder ungültiger Wert heißt kein Lauf; derselbe Zeitpunkt in anderer Zeitzone ist gleich', async () => {
      const at = new Date(Date.now() + 3 * 3600_000).toISOString();
      const { buildOhmExpectation, verifyOhmConfig: verify } = ohmModule;
      const tasks = ohmModule.buildOhmDeviceTasks({
        batteries: [{ device_id: 'battery1', capacity_wh: 10_000, max_charge_power_w: 5000, charging_efficiency: 0.95, discharging_efficiency: 0.95, min_soc_percentage: 5, max_soc_percentage: 100, charge_rates: [0, 1], min_charge_power_w: 50 }],
        inverters: [{ device_id: 'inverter1', battery_id: 'battery1', max_power_w: 5000, max_ac_charge_power_w: 5000, ac_to_dc_efficiency: 1, dc_to_ac_efficiency: 0.95, max_grid_import_power_w: 20_000 }],
        vehicles: [{ device_id: 'ev11', capacity_wh: 50_000, max_charge_power_w: 11_000, charging_efficiency: 0.88, discharging_efficiency: 0.88, min_soc_percentage: 20, max_soc_percentage: 90, charge_rates: [0, 1], min_charge_power_w: 50, min_soc_deadline_datetime: null, [START]: at, [STEPS]: steps }],
        directMarketing: false,
      });
      const want = buildOhmExpectation(tasks.tasks ?? tasks).filter((e) => e.path.endsWith(START) || e.path.endsWith(STEPS));
      assert.deepEqual(want.map((e) => e.path), [`devices.electric_vehicles.ev11.${START}`, `devices.electric_vehicles.ev11.${STEPS}`]);
      const check = (ev) => verify({ devices: { electric_vehicles: { ev11: ev } } }, want).map((m) => m.field.split('.').at(-1));
      const local = new Date(Date.parse(at) + 3600_000).toISOString().replace('Z', '+01:00');
      assert.deepEqual(check({ [START]: local, [STEPS]: [[60.0, 0.3], [90.0, 0.2]] }), []);
      for (const bad of [null, undefined, 'NaN', '', 0, new Date(Date.parse(at) + 60_000).toISOString()]) assert.deepEqual(check({ [START]: bad, [STEPS]: steps }), [START], String(bad));
      for (const bad of [null, undefined, 'NaN', [], [[60, 0.3]], [[60, 0.3], [90, null]], [[60, 0.3], [90, 0.25]]]) assert.deepEqual(check({ [START]: at, [STEPS]: bad }), [STEPS], JSON.stringify(bad));
    });

    it('echte Wertstufen über den ganzen Weg: gesendet, zurückgelesen, verfälscht heißt kein Lauf', async () => {
      ohm = await createOhm({ evFields: [START, STEPS] });
      const t = setup(ohm, { ...EV, ...week(-3, 10, 50) }, {}, { plugged: true, socPct: 40 });
      const t0 = Math.floor(Date.now() / SLOT) * SLOT;
      t.state.optimizer.evValueInputs = buildEvValueInputs({
        priceSlots: Array.from({ length: 4 * 96 }, (_, k) => ({ start: new Date(t0 + k * SLOT).toISOString(), ctKwh: k % 96 < 24 ? 5 : 35 })),
        importCtOf: (s) => s.ctKwh, feedInCtOf: () => 8, nowMs: t0,
      });
      await t.sync.sync();
      assert.equal((await t.trigger.trigger('test')).ok, true);
      const sent = evBody()[STEPS];
      assert.ok(Array.isArray(sent) && sent.length > 0 && sent.every(([soc, v]) => soc > 50 && soc <= 90 && v > 0), JSON.stringify(sent));
      assert.deepEqual(ohm.cfg.devices.electric_vehicles.ev11[STEPS], sent);
      ohm.optimizeBodies.length = 0;
      for (const bad of [null, [], [[90, 99]]]) {
        ohm.tamperConfig = (c) => { c.devices.electric_vehicles.ev11[STEPS] = bad; };
        const res = await t.trigger.trigger('test');
        assert.ok(res.skipped?.includes(`devices.electric_vehicles.ev11.${STEPS}`), `${JSON.stringify(bad)}: ${JSON.stringify(res)}`);
      }
      assert.equal(ohm.optimizeBodies.length, 0);
    });

    it('ungültige oder fehlende Wertstufen gehen als null, nie als leere oder halbe Liste', () => {
      const cfg = { optimizer: { ...EV, evCapacityWh: 50_000 } };
      for (const bad of [undefined, null, [], [[90, 0.2], [60, 0.3]], [[60, 'NaN']], [[60, -1]], [[0, 1]], [[60, 0.1], [90, 0.2]]]) {
        const [ev] = buildEosElectricVehicles(cfg, { supportsDeadline: true, supportsChargeStart: true, supportsSocValue: true, targets: { minSocPct: 20, maxSocPct: 90, steps: bad } });
        const body = ohmModule.ohmVehicleBody(ev).ev11;
        assert.deepEqual([body[START], body[STEPS]], [null, null], JSON.stringify(bad));
      }
      const [ok] = buildEosElectricVehicles(cfg, { supportsChargeStart: true, supportsSocValue: true, chargeStartAt: '2026-11-29T17:00:00.000Z', targets: { minSocPct: 20, maxSocPct: 90, steps } });
      const body = ohmModule.ohmVehicleBody(ok).ev11;
      assert.deepEqual([body[START], body[STEPS]], ['2026-11-29T17:00:00.000Z', steps]);
    });

    it('Feld verschwindet nach einem EOS-Tausch: kein Lauf mit altem Schema, es wird nicht mehr gesendet', async () => {
      ohm = await createOhm({ evFields: [START, STEPS] });
      const t = setup(ohm, { ...EV, ...week(-3, 10) }, {}, { plugged: true, socPct: 40 });
      await t.sync.sync();
      assert.equal((await t.trigger.trigger('test')).ok, true);
      ohm.evFields = [];
      for (const group of ['batteries', 'electric_vehicles']) for (const d of Object.values(ohm.cfg.devices[group])) { delete d[START]; delete d[STEPS]; }
      ohm.puts.length = 0;
      assert.equal((await t.trigger.trigger('test')).ok, true);
      assert.equal(START in evBody() || STEPS in evBody(), false);
    });
  });

  it('andere Fassung ohne Ladestart: Anmeldung wie bisher', () => {
    const cfg = { optimizer: { ...EV, ...week(3, 12) } };
    const ctx = { getCfg: () => cfg, state: { optimizer: { eos: { flavor: 'upstream-genetic' } } }, vehicleMqtt: { getState: () => ({ plugged: false, socPct: 40, socAt: Date.now() }) } };
    const r = computeEvRegistration(ctx, cfg, { chargeStartSupported: false });
    assert.deepEqual([r.register, r.mode, r.preplanBlocked], [true, 'always', PREPLAN_NEEDS_CHARGE_START]);
    ctx.state.optimizer.eos.flavor = 'ohmrakel42';
    assert.equal(computeEvRegistration(ctx, cfg, { chargeStartSupported: false }).register, false);
  });

  it('abgezogen: abgemeldet, alter Plan ohne Autowerte, neuer Plan ohne Auto', async () => {
    ohm = await createOhm();
    const car = { plugged: true, socPct: 40 };
    const t = setup(ohm, EV, {}, car);
    await t.sync.sync();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal((await pull(t)).solution.rows[0].evChargeFactor, 0.5);
    car.plugged = false;
    await t.sync.sync();
    assert.equal(ohm.cfg.devices.max_electric_vehicles, 0);
    assert.deepEqual(ohm.cfg.devices.electric_vehicles, {});
    let rows = (await pull(t)).solution.rows; // noch der Plan von vorher
    assert.deepEqual(rows.map((r) => [r.evChargeFactor, r.evSocPct]), [[null, null], [null, null]]);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.deepEqual(t.state.optimizer.eosOhm.approved.vehicleIds, []);
    rows = (await pull(t)).solution.rows;
    assert.deepEqual(rows.map((r) => r.evChargeFactor), [null, null]);
    car.plugged = true;
    await t.sync.sync();
    assert.equal(ohm.cfg.devices.max_electric_vehicles, 1);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal((await pull(t)).solution.rows[0].evChargeFactor, 0.5);
  });

  it('abgemeldetes Auto taucht in EOS wieder auf: erst aufräumen, sonst kein Lauf', async () => {
    ohm = await createOhm();
    const t = setup(ohm, EV, {}, { plugged: false, socPct: 40 });
    await t.sync.sync();
    ohm.cfg.devices.electric_vehicles = { ev11: { device_id: 'ev11' } };
    const run = await t.trigger.trigger('test');
    assert.equal(run.ok, true, JSON.stringify(run));
    assert.deepEqual(ohm.cfg.devices.electric_vehicles, {});
    assert.deepEqual(Object.keys(ohm.optimizeBodies.at(-1).soc), ['battery1'], 'Ladestände erst nach dem Aufräumen gelesen');
    ohm.cfg.devices.electric_vehicles = { ev11: { device_id: 'ev11' } };
    ohm.ignorePut = (s) => s === 'devices/electric_vehicles';
    ohm.optimizeBodies.length = 0;
    assert.match((await t.trigger.trigger('test')).skipped, /devices\.electric_vehicles \(Soll \[\], Ist \["ev11"\]\)/);
    assert.equal(ohm.optimizeBodies.length, 0);
  });

  it('falscher Autowert beim Rücklesen oder im Lauf: kein Lauf bzw. kein Plan', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { ...EV, ...week(-3, 10) }, {}, { plugged: true, socPct: 40 });
    await t.sync.sync();
    for (const [key, value] of Object.entries({
      effective_max_charge_power_w: 22_000, effective_nominal_capacity_wh: null, effective_min_soc_percentage: 0,
      effective_max_soc_percentage: 100, min_soc_deadline_datetime: null, charge_rates: [0, 1], effective_charging_efficiency: 1, min_charge_power_w: undefined,
    })) {
      ohm.tamperConfig = (c) => { c.devices.electric_vehicles.ev11[key] = value; };
      const res = await t.trigger.trigger('test');
      assert.ok(res.skipped?.includes(`devices.electric_vehicles.ev11.${key}`), `${key}: ${JSON.stringify(res)}`);
    }
    ohm.tamperConfig = null;
    for (const [field, tamper] of Object.entries({
      'storage_limits.ev11.initial_soc_percentage': (n) => { n.storage_limits.ev11.initial_soc_percentage = 0; },
      'storage_limits.ev11.max_charge_power_w': (n) => { n.storage_limits.ev11.max_charge_power_w = 22_000; },
      vehicle_ids: (n) => { n.vehicle_ids = []; },
    })) {
      ohm.tamperNative = tamper;
      assert.ok((await t.trigger.trigger('test')).error?.includes(field), field);
      assert.equal((await pull(t)).solution, null);
    }
  });
});

describe('OHMRAKEL42: Knopf „EOS abgleichen“ (POST /api/eos/sync-from-dvhub)', () => {
  const routeCtx = (t) => { const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } }); c.state.optimizer = t.state.optimizer; t.ctx.state = c.state; return c; };

  for (const when of ['nach der Erkennung', 'direkt nach dem Start (Fassung noch unbekannt)', 'nach einer gescheiterten Erkennung']) {
    it(`${when}: nur die Übersetzung, nie die alte Schreibweise und nie OPTIMIZATION`, async () => {
      ohm = await createOhm();
      const t = setup(ohm);
      if (when === 'nach der Erkennung') await t.sync.sync();
      if (when === 'nach einer gescheiterten Erkennung') {
        ohm.down = true; await t.sync.sync(); ohm.down = false;
        assert.equal(t.state.optimizer.eos.reachable, false);
      }
      const res = await call(routeCtx(t), '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
      const body = typeof res.body === 'string' ? JSON.parse(res.body) : res.body;
      assert.equal(body.ohmrakel42, true, JSON.stringify(body).slice(0, 300));
      assert.equal(body.ok, true);
      assert.deepEqual(ohm.rejected, []);
      assert.ok(ohm.puts.filter((p) => p.section === 'ems/mode').every((p) => p.body === 'DISABLED'), JSON.stringify(ohm.puts.filter((p) => p.section === 'ems/mode')));
      assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    });
  }

  it('erkannte andere Fassung: keine zusätzliche Anfrage, alte Schreibweise wie bisher', async () => {
    ohm = await createOhm();
    ohm.cfg = { optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900 } }, feedintariff: { provider: null, direct_marketing_enabled: false }, devices: { batteries: {}, inverters: {}, electric_vehicles: {}, max_batteries: 0, max_electric_vehicles: 0 }, general: {}, ems: { mode: null }, pvforecast: { provider: null }, load: { provider: null }, elecprice: { provider: null } };
    const t = setup(ohm);
    t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
    await call(routeCtx(t), '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
    assert.deepEqual(ohm.gets, []);
    assert.equal(ohm.last('ems/mode'), 'OPTIMIZATION');
  });

  it('EOS nicht lesbar und Fassung unbekannt: nichts schreiben, denn es könnte OHM sein', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    ohm.down = true;
    const res = await call(routeCtx(t), '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
    assert.equal(res.status, 503);
    assert.deepEqual(ohm.puts, []);
  });

  it('EOS startet neu, DVhub läuft weiter: 503 nur, solange EOS nicht antwortet', async () => {
    for (const kind of ['ohm', 'genetic']) {
      for (const before of ['Fassung erkannt', 'noch nie erreicht', 'Erkennung nach Ausfall verworfen']) {
        ohm = await createOhm();
        const t = setup(ohm);
        const name = `${kind}, ${before}`;
        if (kind === 'genetic') ohm.cfg = { optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900 } }, feedintariff: { provider: null, direct_marketing_enabled: false }, devices: { batteries: {}, inverters: {}, electric_vehicles: {}, home_appliances: {}, max_batteries: 0, max_electric_vehicles: 0 }, general: {}, ems: { mode: null }, pvforecast: {}, load: {}, elecprice: {} };
        const press = async () => (await call(routeCtx(t), '/api/eos/sync-from-dvhub', { method: 'POST', body: {} })).status;
        if (before !== 'noch nie erreicht') await t.sync.sync();
        ohm.down = true;
        if (before === 'Erkennung nach Ausfall verworfen' && kind === 'ohm') {
          assert.equal((await t.sync.verifyBeforeRun()).ok, false, name);
          assert.equal(t.state.optimizer.eos.reachable, false, name);
        }
        for (let i = 0; i < 3; i += 1) assert.notEqual(await press(), 200, `${name}: EOS ist aus`);
        ohm.down = false;
        ohm.puts.length = 0;
        const status = await press();
        assert.notEqual(status, 503, `${name}: sofort wieder nutzbar`);
        assert.equal(ohm.puts.filter((p) => p.section === 'ems/mode').at(-1)?.body, kind === 'ohm' ? 'DISABLED' : 'OPTIMIZATION', name);
        assert.equal(t.state.optimizer.eos?.reachable ?? null, true, name);
        await ohm.close();
      }
    }
    ohm = null;
  });
});

describe('OHMRAKEL42 steht plötzlich hinter der Adresse eines erkannten anderen EOS', () => {
  const geneticCfg = () => ({ optimization: { algorithm: 'GENETIC', genetic: { interval_sec: 900, horizon_hours: 24, tail_horizon_hours: 48 } }, feedintariff: { provider: null, direct_marketing_enabled: false }, devices: { batteries: {}, inverters: {}, electric_vehicles: {}, home_appliances: {}, max_batteries: 0, max_inverters: 0, max_electric_vehicles: 0, max_home_appliances: 0 }, general: {}, ems: { mode: null, interval: 300 }, pvforecast: {}, load: {}, elecprice: {}, prediction: { hours: 48 }, measurement: {}, database: {} });
  const asGenetic = async (over = {}) => {
    ohm = await createOhm();
    ohm.cfg = geneticCfg();
    const t = setup(ohm, over);
    await t.sync.sync();
    assert.equal(t.state.optimizer.eos.flavor, 'upstream-genetic');
    ohm.cfg = freshConfig(); // Wechsel, DVhub läuft weiter und hält die alte Fassung (5 min)
    ohm.puts.length = 0; ohm.rejected.length = 0; ohm.gets.length = 0;
    return t;
  };

  it('Abgleich: schon die erste Antwort verrät OHM, danach nur noch die Übersetzung', async () => {
    const t = await asGenetic({ eosStartAfterPreviousRun: true }); // alte Form schickte hier OPTIMIZATION
    t.sync.invalidateSentConfig(); // wie nach einem erkannten EOS-Neustart
    const res = await t.sync.sync();
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.equal(t.state.optimizer.eos.flavor, 'ohmrakel42');
    assert.deepEqual(ohm.rejected, [], 'kein alter Schlüssel mehr');
    // Nach dem Leeren gehen die Schutzwerte zuerst raus (fix/eos-neustart-abgleich): erste Anfrage devices/max_inverters
    // (gleiche Form in beiden Fassungen), ihre Antwort verrät OHM; die Übersetzung beginnt mit ems/mode DISABLED, und die
    // Profile kommen vor den Geräten, die sie nennen.
    assert.equal(ohm.puts[0].section, 'devices/max_inverters');
    assert.deepEqual([ohm.puts[1].section, ohm.puts[1].body], ['ems/mode', 'DISABLED']);
    const sections = ohm.puts.map((p) => p.section);
    assert.ok(sections.indexOf('profile/battery/dvhub-battery') < sections.indexOf('devices/batteries'), sections.join(', '));
    assert.deepEqual([...new Set(ohm.puts.filter((p) => p.section === 'ems/mode').map((p) => p.body))], ['DISABLED']);
    assert.equal(ohm.cfg.devices.inverters.inverter1.profile_adjustment.max_ac_charge_power_w, 24_000);
  });

  it('Knopf: bricht vor ems/mode ab und nimmt die Übersetzung', async () => {
    const t = await asGenetic();
    const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } });
    c.state.optimizer = t.state.optimizer; t.ctx.state = c.state;
    const res = await call(c, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
    const body = typeof res.body === 'string' ? JSON.parse(res.body) : res.body;
    assert.equal(body.ohmrakel42, true);
    assert.equal(body.ok, true, JSON.stringify(body).slice(0, 300));
    assert.ok(ohm.puts.filter((p) => p.section === 'ems/mode').every((p) => p.body === 'DISABLED'));
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    assert.equal(t.state.optimizer.eos.flavor, 'ohmrakel42');
  });

  it('nächster regulärer Abgleich setzt ems.mode zurück, obwohl DISABLED schon ans alte EOS ging', async () => {
    ohm = await createOhm();
    let caps = { ...detectEosCapabilities(geneticCfg()), version: 'alt' };
    ohm.cfg = geneticCfg();
    const t = setup(ohm);
    t.ctx.eosCapabilityProbe = { get: async () => caps, reset: () => {} };
    const sync = createEosConfigSync(t.ctx); // Erkennung über die abgelaufene Merkzeit nachgestellt
    await sync.sync();
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    ohm.cfg = freshConfig(); ohm.cfg.ems.mode = 'OPTIMIZATION'; ohm.puts.length = 0;
    caps = { ...detectEosCapabilities(freshConfig()), version: 'neu' };
    assert.equal((await sync.sync()).ok, true);
    assert.equal(ohm.cfg.ems.mode, 'DISABLED');
    assert.equal(ohm.cfg.devices.batteries.battery1.profile_adjustment.nominal_capacity_wh, 77_000);
  });

  it('vor der Neuerkennung startet DVhub auf OHM keinen Lauf, und kein OHM-Plan wird übernommen', async () => {
    const t = await asGenetic();
    const now = Date.now();
    const slots = (value, key) => Array.from({ length: 160 }, (_, k) => { const s = Math.floor(now / SLOT) * SLOT + (k - 4) * SLOT; return { start: new Date(s).toISOString(), end: new Date(s + SLOT).toISOString(), [key]: value }; });
    t.ctx.forecastService = { buildForecastResponse: async () => ({ pv: { slots: slots(0, 'powerW') }, load: { slots: slots(800, 'powerW') }, price: { slots: slots(20, 'ctKwh') } }) };
    const prep = await createEosForecastBridge(t.ctx).prepareRun();
    assert.equal(prep.ok, false, JSON.stringify(prep));
    assert.match(prep.error, /eos_flavor_changed/); // die erste Antwort verrät OHM
    assert.equal(t.state.optimizer.eos.flavor, 'ohmrakel42');
    // Auch mit noch gemerkter GENETIC-Fassung (ohne solche Antwort) bleibt der OHM-Plan draußen.
    t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
    ohm.cfg = freshConfig();
    const fresh = setup(ohm); await fresh.sync.sync(); // Geräte anlegen, damit OHM überhaupt rechnen kann
    await fetch(`${ohm.url}/v1/optimize`, { method: 'POST', body: JSON.stringify({ soc: { battery1: 37 } }) });
    assert.equal(t.state.optimizer.eos.flavor, 'upstream-genetic');
    assert.equal(await t.adapter.getOptimizationSolution(10), null);
  });
});

describe('OHMRAKEL42: vor dem Lauf zurücklesen', () => {
  const FAKES = {
    'devices.inverters.inverter1.effective_max_ac_charge_power_w': (c) => { c.devices.inverters.inverter1.effective_max_ac_charge_power_w = 27_000; },
    'devices.inverters.inverter1.profile_adjustment.max_ac_charge_power_w': (c) => { c.devices.inverters.inverter1.profile_adjustment.max_ac_charge_power_w = null; },
    'devices.grid_connection.import_limit_w': (c) => { c.devices.grid_connection.import_limit_w = null; },
    'devices.batteries.battery1.effective_nominal_capacity_wh': (c) => { c.devices.batteries.battery1.effective_nominal_capacity_wh = 8000; },
    'devices.batteries.battery1.effective_min_soc_percentage': (c) => { c.devices.batteries.battery1.effective_min_soc_percentage = 0; },
    'devices.batteries.battery1.effective_max_soc_percentage': (c) => { delete c.devices.batteries.battery1.effective_max_soc_percentage; },
    'devices.batteries.battery1.effective_max_charge_power_w': (c) => { c.devices.batteries.battery1.effective_max_charge_power_w = '27000'; },
    'devices.batteries.battery1.pv_charge_switchable': (c) => { c.devices.batteries.battery1.pv_charge_switchable = false; },
    'devices.batteries.battery1.grid_export_rates': (c) => { c.devices.batteries.battery1.grid_export_rates = []; },
    'feedintariff.direct_marketing_enabled': (c) => { c.feedintariff.direct_marketing_enabled = false; },
    'devices.batteries': (c) => { c.devices.batteries.battery2 = {}; },
    'optimization.interval_sec': (c) => { c.optimization.interval_sec = 3600; },
  };
  for (const [field, tamper] of Object.entries(FAKES)) {
    it(`${field} weicht ab: kein Lauf, Feldname sichtbar`, async () => {
      ohm = await createOhm();
      const t = setup(ohm);
      await t.sync.sync();
      ohm.tamperConfig = tamper;
      const blocked = await t.trigger.trigger('test');
      assert.equal(blocked.ok, false);
      assert.ok(blocked.skipped.includes(field), blocked.skipped);
      assert.equal(ohm.optimizeBodies.length, 0);
      assert.equal(t.state.optimizer.eosOhm.check.ok, false);
      assert.ok(t.state.optimizer.eosOhm.check.mismatches.some((m) => m.field === field));
      assert.ok(t.state.optimizer.eosRun.lastError.includes(field));
      assert.ok(t.logs.some((l) => l.type === 'eos_ohm_check_failed' && l.data.fields.includes(field)));
      const notice = ohmNotice(t.state);
      assert.equal(notice.severity, 'error');
      assert.ok(notice.text.includes(field));
    });
  }

  it('Sperre: ein fehlender Wert (null) zählt nie als 0', async () => {
    ohm = await createOhm();
    const t = setup(ohm, { allowGridCharge: false });
    await t.sync.sync();
    for (const value of [null, undefined, '0', false]) {
      ohm.tamperConfig = (c) => { c.devices.inverters.inverter1.effective_max_ac_charge_power_w = value; };
      assert.equal((await t.trigger.trigger('test')).ok, false, String(value));
    }
    assert.equal(ohm.optimizeBodies.length, 0);
  });

  it('Netzladen: kleinerer Wert aus Ladeleistung und Wechselrichter, wirksam ist genau der gesendete', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    assert.equal(ohm.effective().devices.inverters.inverter1.effective_max_ac_charge_power_w, 24_000);
    assert.equal(ohm.effective().devices.inverters.inverter1.effective_max_power_w, 24_000);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(t.state.optimizer.eosOhm.limitations.some((l) => l.field === 'max_ac_charge_power_w'), false);
    const notice = ohmNotice(t.state);
    assert.equal(notice.severity, 'info');
    assert.match(notice.text, /28000 W: OHMRAKEL42 bestraft/);
    for (const w of [23_999, 24_001, 27_000, 0]) {
      ohm.tamperConfig = (c) => { c.devices.inverters.inverter1.effective_max_ac_charge_power_w = w; };
      assert.equal((await t.trigger.trigger('test')).ok, false, `wirksam ${w} W`);
    }
    ohm.tamperConfig = null;
    t.cfg.optimizer.maxChargeW = 10_000; // kleiner als der Wechselrichter
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(ohm.cfg.devices.inverters.inverter1.profile_adjustment.max_ac_charge_power_w, 10_000);
  });

  it('Einspeisegrenze: gesetzt, entfernt, nach Neustart wieder da und nicht entfernbar', async () => {
    ohm = await createOhm();
    const t = setup(ohm, {}, { system: { power: { gridConnectionExportLimitW: 27_000 } } });
    await t.sync.sync();
    const limit = () => ohm.cfg.devices.grid_connection.export_limit_w;
    assert.equal(limit(), 27_000);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    // Nicht mehr eingetragen: ausdrücklich null, keine erfundene Grenze.
    t.cfg.system.power.gridConnectionExportLimitW = 0;
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(limit(), null);
    assert.equal(ohm.last('devices/grid_connection/export_limit_w'), null);
    // Alter Wert kommt nach einem EOS-Neustart aus dessen Datei zurück: aufheben, dann rechnen.
    ohm.cfg.devices.grid_connection.export_limit_w = 27_000;
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(limit(), null);
    // Lässt er sich nicht aufheben, startet kein Lauf.
    ohm.cfg.devices.grid_connection.export_limit_w = 27_000;
    ohm.ignorePut = (section) => section === 'devices/grid_connection/export_limit_w';
    ohm.optimizeBodies.length = 0;
    assert.match((await t.trigger.trigger('test')).skipped, /export_limit_w \(Soll null, Ist 27000\)/);
    assert.equal(ohm.optimizeBodies.length, 0);
    // Ein fehlendes Feld ist nicht dasselbe wie null.
    ohm.ignorePut = () => false;
    ohm.tamperConfig = (c) => { delete c.devices.grid_connection.export_limit_w; };
    assert.equal((await t.trigger.trigger('test')).ok, false);
  });

  it('verlorene Werte (EOS-Neustart) schickt DVhub einmal neu und rechnet dann', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    ohm.cfg = freshConfig();
    ohm.profiles = { battery: {}, inverter: {} };
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(ohm.cfg.devices.batteries.battery1.profile_adjustment.nominal_capacity_wh, 77_000);
  });

  it('PUT mit 200 ohne Wirkung: kein Lauf', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    ohm.ignorePut = (s) => s === 'devices/inverters';
    t.cfg.optimizer.allowGridCharge = false; // Sperre gewünscht, kommt nicht an
    ohm.optimizeBodies.length = 0;
    const res = await t.trigger.trigger('test');
    assert.match(res.skipped, /max_ac_charge_power_w \(Soll 0, Ist 24000\)/);
    assert.equal(ohm.optimizeBodies.length, 0);
  });

  it('EOS nicht lesbar: kein Lauf', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    ohm.down = true;
    assert.equal((await t.trigger.trigger('test')).ok, false);
  });

  it('ohne Soll gilt nichts als geprüft, und ganze Abschnitte werden nie ausgegeben', () => {
    assert.equal(verifyOhmConfig({}, null).length, 1);
    const [m] = verifyOhmConfig({ devices: { batteries: { b: { geheim: 'x' } } } }, [{ path: 'devices.batteries', want: { deviceIds: [] } }]);
    assert.deepEqual(m.got, ['b']);
  });
});

describe('OHMRAKEL42: nach dem Lauf prüfen und Plan übernehmen', () => {
  it('nur der geprüfte Plan wird übernommen; fremde, alte und unbekannte nicht', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    await fetch(`${ohm.url}/v1/optimize`, { method: 'POST', body: JSON.stringify({ soc: { battery1: 37 } }) }); // fremder Lauf
    let p = await pull(t);
    assert.deepEqual([p.solution, p.plan, p.setpoints], [null, null, null]);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    p = await pull(t);
    assert.equal(p.solution.planner, 'ohmrakel42');
    assert.ok(p.plan.length && p.setpoints.length);
    await fetch(`${ohm.url}/v1/optimize`, { method: 'POST', body: JSON.stringify({ soc: { battery1: 37 } }) });
    assert.equal((await pull(t)).solution, null);
    // Neuer DVhub-Prozess, Fassung noch unbekannt: am Plan selbst erkannt.
    const fresh = createEosAdapter({ getCfg: t.ctx.getCfg, state: { optimizer: {} } });
    assert.equal(await fresh.getOptimizationSolution(10), null);
    assert.equal(await fresh.pullSchedule({ solution: null }), null);
  });

  const NATIVE = {
    'storage_limits.battery1.capacity_wh': (n) => { n.storage_limits.battery1.capacity_wh = 8000; },
    'storage_limits.battery1.max_grid_charge_power_dc_w': (n) => { n.storage_limits.battery1.max_grid_charge_power_dc_w = null; },
    'storage_limits.battery1.min_soc_percentage': (n) => { n.storage_limits.battery1.min_soc_percentage = 0; },
    'storage_limits.battery1.initial_soc_percentage': (n) => { n.storage_limits.battery1.initial_soc_percentage = 0; },
    first_slot_fraction: (n) => { delete n.first_slot_fraction; },
    optimization_solution_id: (n) => { n.optimization_solution_id = null; },
    generated_at: (n) => { n.generated_at = '2026-01-01T00:00:00Z'; },
    interval_seconds: (n) => { n.interval_seconds = 3600; },
  };
  for (const [field, tamper] of Object.entries(NATIVE)) {
    it(`Lauf mit falschem Wert ${field}: Plan bleibt draußen`, async () => {
      ohm = await createOhm();
      const t = setup(ohm);
      await t.sync.sync();
      ohm.tamperNative = tamper;
      const res = await t.trigger.trigger('test');
      assert.equal(res.ok, false);
      assert.ok(res.error.includes(`loesung.${field}`), res.error);
      assert.equal(t.state.optimizer.eosOhm.approved, null);
      assert.equal((await pull(t)).solution, null);
    });
  }

  it('Wert ändert sich während des Laufs — auch hin und zurück: Plan bleibt draußen', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    ohm.onOptimize = async () => { t.lock.on = true; await t.sync.sync(); t.lock.on = false; await t.sync.sync(); };
    const res = await t.trigger.trigger('test');
    assert.match(res.error, /während des Laufs unverändert/);
    assert.equal((await pull(t)).solution, null);
    ohm.onOptimize = () => { ohm.cfg.devices.grid_connection.import_limit_w = 50_000; };
    assert.match((await t.trigger.trigger('test')).error, /import_limit_w/);
  });

  it('Sperre gilt: Lauf mit Akku-Verkauf oder abgeschaltetem PV-Laden bleibt draußen', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    t.lock.on = true;
    await t.sync.sync();
    for (const [controls, field] of [
      [{ battery1_export: [0, 0.25], battery1_pv_charge: [1, 1] }, 'controls.battery_export'],
      [{ battery1_pv_charge: [1, 1] }, 'controls.battery_export'],
      [{ battery1_export: [0, 0], battery1_pv_charge: [1, 0] }, 'controls.pv_charge'],
      [{ battery1_export: [0, 0] }, 'controls.pv_charge'],
    ]) {
      ohm.controls = controls;
      const res = await t.trigger.trigger('test');
      assert.ok(res.error?.includes(field), `${JSON.stringify(controls)}: ${res.error}`);
      assert.equal((await pull(t)).solution, null);
    }
  });

  it('Sperre nicht angekommen oder nur einer der beiden Werte umgestellt: kein Lauf', async () => {
    for (const section of ['feedintariff/direct_marketing_enabled', 'devices/batteries']) {
      ohm = await createOhm();
      const t = setup(ohm);
      await t.sync.sync();
      t.lock.on = true;
      ohm.ignorePut = (s) => s === section;
      const res = await t.trigger.trigger('test');
      assert.equal(res.ok, false, section);
      assert.match(res.skipped, section === 'devices/batteries' ? /pv_charge_switchable/ : /direct_marketing_enabled/);
      assert.equal(ohm.optimizeBodies.length, 0);
      await ohm.close();
    }
    ohm = null;
  });

  it('Sperre kommt nach der Freigabe: Plan mit Akku-Verkauf wird nicht mehr übernommen', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(t.state.optimizer.eosOhm.approved.batteryExport, true);
    assert.ok((await pull(t)).solution);
    t.lock.on = true;
    const p = await pull(t);
    assert.deepEqual([p.solution, p.plan], [null, null]);
    assert.equal(t.state.optimizer.eosOhm.rejected.field, 'feedintariff.direct_marketing_enabled');
    assert.match(ohmNotice(t.state).text, /Netzstrom-Sperre/);
    assert.equal((await t.trigger.trigger('test')).ok, true); // neuer Lauf ohne Verkauf
    assert.ok((await pull(t)).solution);
    assert.equal(t.state.optimizer.eosOhm.rejected, null);
  });

  it('Plan ohne Akku-Verkauf darf auch während der Sperre gelten', () => {
    const state = { optimizer: { eosOhm: { approved: { solutionId: 's', planId: 'p', batteryExport: false } } } };
    assert.equal(ohmPlanRejection({ id: 's' }, 'solution', state, { locked: true }), null);
    assert.equal(ohmPlanRejection({ id: 's' }, 'plan', state, {}).reason, 'not_verified');
  });

  it('Prozesse getrennt: der Web-Prozess übernimmt Fassung und Freigabe', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    await t.trigger.trigger('test');
    const snap = JSON.parse(JSON.stringify(buildRuntimeSnapshot({ eosOhm: t.state.optimizer.eosOhm, eosFlavor: t.state.optimizer.eos.flavor })));
    const web = { optimizer: {} };
    applyRuntimeEosRun(web, snap);
    assert.ok(await createEosAdapter({ getCfg: t.ctx.getCfg, state: web }).getOptimizationSolution(10));
    applyRuntimeEosRun(web, JSON.parse(JSON.stringify(buildRuntimeSnapshot({}))));
    assert.equal(web.optimizer.eosOhm, undefined);
  });

  it('Prozesse getrennt: nach dem Wechsel zu GENETIC lehnt der Web-Prozess nichts mehr ab (Codex a7abb7f8, P2)', () => {
    const web = { optimizer: {} };
    const ohmSnap = buildRuntimeSnapshot({ eosOhm: { approved: { solutionId: 's' } }, eosFlavor: 'ohmrakel42' });
    applyRuntimeEosRun(web, JSON.parse(JSON.stringify(ohmSnap)));
    assert.equal(ohmModule.needsOhmApproval({ id: 'optimization-genetic@1' }, web), true);
    // Runtime gerade neu gestartet, Fassung noch unbekannt: vorsichtig bleiben.
    applyRuntimeEosRun(web, JSON.parse(JSON.stringify(buildRuntimeSnapshot({}))));
    assert.equal(ohmModule.needsOhmApproval({ id: 'optimization-genetic@1' }, web), true);
    applyRuntimeEosRun(web, JSON.parse(JSON.stringify(buildRuntimeSnapshot({ eosFlavor: 'upstream-genetic' }))));
    assert.equal(web.optimizer.eos.flavor, 'upstream-genetic');
    assert.equal(ohmModule.needsOhmApproval({ id: 'optimization-genetic@1' }, web), false);
    assert.equal(ohmModule.needsOhmApproval({ id: 'optimization-ohmrakel42@1' }, web), true);
  });

  it('Prozesse getrennt: kommt die Freigabe nach der Meldung, holt der Web-Prozess den Plan neu (Codex a7abb7f8, P2)', async () => {
    let approved = 'alt';
    let release;
    const served = [];
    const monitor = createEosMonitor({
      isEnabled: () => true, getHealth: async () => ({ ok: true, data: {} }),
      fetchSolution: async () => {
        const mine = approved; // Stand der Freigabe beim Abruf
        if (!served.length) { served.push(mine); return { generatedAt: 'alt', solutionId: 'alt', rows: [] }; }
        served.push(mine);
        if (mine === 'alt') { await new Promise((r) => { release = r; }); return null; } // neuer Plan, noch nicht freigegeben
        return { generatedAt: mine, solutionId: mine, rows: [] };
      },
    });
    await monitor.refreshSolution({ force: true });
    const early = monitor.notifySolutionReady(); // Meldung vor der Freigabe, Abruf hängt noch
    await new Promise((r) => setImmediate(r));
    const web = { optimizer: {} };
    const snap = (id) => JSON.parse(JSON.stringify(buildRuntimeSnapshot({ eosOhm: { approved: { solutionId: id } }, eosFlavor: 'ohmrakel42' })));
    assert.equal(applyRuntimeEosRun(web, snap('alt')), 'alt');
    assert.equal(applyRuntimeEosRun(web, snap('alt')), null, 'unverändert: kein Abruf je Snapshot');
    approved = 'neu';
    const changed = applyRuntimeEosRun(web, snap('neu'));
    assert.equal(changed, 'neu');
    const done = ohmModule.fetchApprovedOhmPlan(monitor, changed);
    release();
    await early; await done;
    assert.equal(monitor.peekPlan().data.solutionId, 'neu');
    const count = served.length;
    await ohmModule.fetchApprovedOhmPlan(monitor, 'neu');
    assert.equal(served.length, count, 'schon da: kein weiterer Abruf');
  });

  it('anderes EOS hinter derselben Adresse: alte Freigabe fällt weg', async () => {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    await t.trigger.trigger('test');
    ohm.cfg = { optimization: { genetic: { interval_sec: 900 }, algorithm: 'GENETIC' }, feedintariff: {}, devices: { batteries: {}, inverters: {} } };
    const again = createEosConfigSync(t.ctx);
    await again.sync();
    assert.equal(t.state.optimizer.eosOhm, undefined);
    assert.deepEqual(await again.verifyBeforeRun(), { ok: true, applies: false });
  });
});

describe('OHMRAKEL42: Plan lesen', () => {
  async function planned(over, prepare) {
    ohm = await createOhm();
    const t = setup(ohm, over);
    await t.sync.sync();
    prepare?.(ohm);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    return { t, ...(await pull(t)) };
  }

  it('angebrochener erster Slot: Sollwert über die Restzeit, spätere Slots voll', async () => {
    for (const fraction of [1, 0.5, 0.1]) {
      const p = await planned({}, (o) => { o.fraction = fraction; });
      assert.equal(p.solution.rows[0].dvhubSetpointW, 19_200, `Anteil ${fraction}`);
      assert.equal(p.solution.rows[0].zeitplanGridSetpointW, 19_200);
      assert.equal(p.solution.rows[1].dvhubSetpointW, -12_000);
      assert.deepEqual(p.setpoints.map((s) => [s.planAction, s.powerW]), [['eos_grid_charge', 19_200], ['eos_grid_export', -12_000]]);
      await ohm.close();
    }
    ohm = null;
  });

  it('Export im angebrochenen Slot: Akku-Anteil aus voller PV- und Last-Prognose', async () => {
    const p = await planned({}, (o) => {
      o.fraction = 0.2;
      // 8 kW PV, 2 kW Last, 10 kW Akku → 16 kW Einspeisung in 20 % des Slots.
      o.rows = [[{ imp: 0, exp: 800, dis: 1, ac: 0, pvc: 0 }, { pv: 2000, load: 500 }], [{ imp: 0, exp: 0, dis: 1, ac: 0 }, { pv: 0, load: 0 }]];
    });
    assert.equal(p.setpoints[0].powerW, -16_000);
    assert.equal(p.setpoints[0].batteryShareW, 10_000);
  });

  it('Akku halten, kein PV-Laden (IDLE), Netzladen und Auto', async () => {
    const p = await planned({}, (o) => {
      o.rows = [
        [{ imp: 400, exp: 0, dis: 0, ac: 0 }, { pv: 0, load: 400 }], // NON_EXPORT: halten
        [{ imp: 0, exp: 1500, dis: 0, ac: 0, pvc: 0 }, { pv: 2000, load: 500 }], // IDLE: PV ganz ins Netz
        [{ imp: 0, exp: 500, dis: 1, ac: 0 }, { pv: 2000, load: 500 }], // PV lädt 1 kWh, Rest ins Netz
        [{ imp: 6000, exp: 0, dis: 0, ac: 1 }, { pv: 0, load: 0 }],
      ];
    });
    assert.deepEqual(p.solution.rows.map((r) => r.batteryHold), [true, true, false, false]);
    assert.deepEqual(p.solution.rows.map((r) => r.gridCharge), [false, false, false, true]);
    assert.deepEqual(p.solution.rows.map((r) => r.evChargeFactor), [null, null, null, null]);
    assert.deepEqual(p.setpoints.map((s) => [s.planAction, s.chargeReserveW ?? null]),
      [['eos_grid_hold', null], ['eos_pv_export', null], ['eos_pv_export', 4000], ['eos_grid_charge', null]]);
  });

  it('fehlende Felder sind weder 0 noch Freigabe', async () => {
    const p = await planned({}, (o) => {
      o.rows = [
        [{ imp: 4000, exp: undefined, dis: 0, ac: 1 }, { pv: 0, load: 0 }], // Einspeisung fehlt
        [{ imp: 0, exp: 3000, dis: 1, ac: 0 }, { pv: 0, load: 0, feedIn: undefined }], // Preis fehlt
        [{ imp: 0, exp: 3000, dis: 1, ac: 0 }, { pv: undefined, load: 0 }], // PV fehlt
        [{ imp: 4000, exp: 0, dis: 0, ac: undefined }, { pv: 0, load: 0 }], // Ladeanteil fehlt
        [{ imp: 4000, exp: 0, dis: undefined, ac: undefined }, { pv: 0, load: 0 }],
      ];
    });
    assert.equal(p.solution.rows[0].dvhubSetpointW, null);
    assert.equal(p.solution.rows[3].batteryHold, null);
    // Auch nach 0affbfa5 (eigenes Etikett „Akku halten“): nie aus einer fehlenden Angabe.
    assert.notEqual(p.solution.rows[3].zeitplanAction, 'battery_hold');
    assert.notEqual(p.solution.rows[4].zeitplanAction, 'battery_hold');
    assert.equal(p.solution.rows[3].gridCharge, false);
    assert.deepEqual(p.setpoints, []);
  });

  it('passt der erste Slot nicht zum geprüften Lauf, gibt es dort keinen Sollwert', async () => {
    const p = await planned();
    p.t.state.optimizer.eosOhm.approved.startMs -= SLOT;
    const again = await pull(p.t);
    assert.equal(again.solution.rows[0].dvhubSetpointW, null);
    assert.equal(again.solution.rows[1].dvhubSetpointW, -12_000);
  });

  it('Akkuplan zeigt höchstens die wirksame Netzladeleistung; Restwert kommt aus dem geprüften Lauf', async () => {
    const p = await planned();
    assert.equal(p.plan[0].planAction, 'FORCED_CHARGE');
    assert.equal(p.plan[0].powerW, 24_000);
    assert.equal(p.plan[1].powerW, -13_500);
    assert.equal(p.solution.terminalValue.ctPerKwh, 25);
  });
});

describe('OHMRAKEL42: unbekannte Werte (NaN) sind nie 0, kein Sollwert, keine Freigabe', () => {
  // OHM schickt NaN und Infinity als null (an d3745ea0 mit echter Antwortklasse
  // geprüft). Text und fehlendes Feld sind für andere Server-Versionen dabei.
  const FORMS = { null: null, 'Text NaN': 'NaN', fehlt: undefined, 'Text Infinity': 'Infinity', leer: '' };
  const ROWS = () => [
    [{ imp: 5000, exp: 0, dis: 0, ac: 1, ev: 1 }, { pv: 0, load: 400 }], // Netzladen + Auto
    [{ imp: 0, exp: 3000, dis: 1, ac: 0, ev: 1 }, { pv: 0, load: 400 }], // Akku-Verkauf
    [{ imp: 0, exp: 1000, dis: 1, ac: 0, ev: 1 }, { pv: 2000, load: 500 }], // PV-Einspeisung
    [{ imp: 3150, exp: 0, dis: 0, ac: 0, ev: 1 }, { pv: 0, load: 400 }], // Halten + Auto
    [{ imp: 0, exp: 0, dis: 1, ac: 0, ev: 0 }, { pv: 0, load: 0 }],
  ];
  const ACTIONS = ['eos_grid_charge', 'eos_grid_export', 'eos_pv_export', 'eos_grid_hold'];
  const SOLUTION = ['grid_consumption_energy_wh', 'grid_feedin_energy_wh', 'battery1_soc_factor', 'genetic_discharge_allowed_factor', 'genetic_ac_charge_factor', 'genetic_dc_charge_factor'];
  const PREDICTION = ['pvforecast_ac_energy_wh', 'loadforecast_energy_wh', 'elec_price_amt_kwh', 'feed_in_tariff_amt_kwh'];
  async function planned() {
    ohm = await createOhm();
    const t = setup(ohm, { eosOptimizeEv: true, evCapacityWh: 75_000, evMaxChargeW: 11_000, evMinSocPct: 60 }, {}, { plugged: true, socPct: 40 });
    await t.sync.sync();
    ohm.rows = ROWS();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    return t;
  }

  it('Gegenprobe ohne unbekannte Werte: alle vier Regeln und das Auto sind da', async () => {
    const t = await planned();
    const p = await pull(t);
    assert.deepEqual(p.setpoints.map((s) => s.planAction), ACTIONS);
    assert.deepEqual(p.solution.rows.map((r) => r.evChargeFactor), [1, 1, 1, 1, 0]);
  });

  for (const key of [...SOLUTION, ...PREDICTION]) {
    it(`${key}: keine Regel, kein Autoladen, kein Etikett — in jeder Form und jeder Slot-Art`, async () => {
      const t = await planned();
      for (const [form, value] of Object.entries(FORMS)) {
        for (let slot = 0; slot < ACTIONS.length; slot += 1) {
          const name = `${form}, Slot ${slot}`;
          ohm.tamperSolution = (s) => {
            const frame = SOLUTION.includes(key) ? s.solution.data : s.prediction.data;
            const row = frame[Object.keys(frame)[slot]];
            if (value === undefined) delete row[key]; else row[key] = value;
          };
          const p = await pull(t);
          const row = p.solution.rows[slot];
          const ts = Date.parse(row.ts_utc);
          assert.equal(p.setpoints.some((s) => s.ts === ts), false, `${name}: Regel trotz unbekanntem Wert`);
          assert.equal(row.dvhubSetpointW, null, name);
          assert.equal(row.evChargeFactor, null, name);
          assert.equal(row.zeitplanAction, 'unknown', name);
          assert.equal(row.zeitplanGridSetpointW, null, name);
          assert.equal(row.zeitplanBatteryExportW, null, name);
          assert.equal(row.batteryHold, null, name);
          assert.equal(row.gridCharge, false, name);
          const others = ACTIONS.filter((_, k) => k !== slot && !(key === 'battery1_soc_factor' && k === slot - 1 && ACTIONS[k] === 'eos_pv_export'));
          assert.deepEqual(p.setpoints.map((s) => s.planAction), others, `${name}: übrige Slots bleiben`);
        }
      }
    });
  }

  it('Auto: unbekannter Anteil oder Ladestand heißt kein Laden, nicht 0 %', async () => {
    const t = await planned();
    for (const key of ['genetic_ev_charge_factor', 'ev11_soc_factor']) {
      for (const [form, value] of Object.entries(FORMS)) {
        ohm.tamperSolution = (s) => { const row = Object.values(s.solution.data)[3]; if (value === undefined) delete row[key]; else row[key] = value; };
        const row = (await pull(t)).solution.rows[3];
        assert.equal(row.evChargeFactor, null, `${key} ${form}`);
        if (key === 'ev11_soc_factor') assert.equal(row.evSocPct, null, form);
        const [slot] = buildEvPlan({ slotMinutes: 15, rows: [row] }, { maxChargeW: 11_000 });
        assert.deepEqual([slot.action, slot.chargePowerW], [null, null]); // die Brücke sendet dann Stopp
      }
    }
  });

  it('unbekannter Faktor, Modus oder Zeitpunkt im Plan: ganzer Plan bleibt draußen statt 0 W', async () => {
    const t = await planned();
    for (const [key, values] of Object.entries({ operation_mode_factor: Object.values(FORMS), operation_mode_id: [null, undefined, ''], execution_time: [null, undefined, 'NaN'] })) {
      for (const value of values) {
        ohm.tamperPlan = (p) => { if (value === undefined) delete p.instructions[0][key]; else p.instructions[0][key] = value; };
        assert.equal((await pull(t)).plan, null, `${key} = ${value}`);
      }
    }
    ohm.tamperPlan = null;
    assert.ok((await pull(t)).plan.length);
  });

  it('ungültiges JSON (nacktes NaN) an jeder Stelle, die DVhub liest: kein Lauf bzw. kein Plan', async () => {
    const bad = () => '{"x": NaN}';
    const urls = { solution: '/v1/energy-management/optimization/solution', plan: '/v1/energy-management/plan', native: '/v1/energy-management/optimization/solution/OHMRAKEL42' };
    let t = await planned();
    ohm.rawText = { [urls.solution]: bad };
    const p = await pull(t);
    assert.deepEqual([p.solution, p.setpoints], [null, null]);
    ohm.rawText = { [urls.plan]: bad };
    assert.equal((await pull(t)).plan, null);
    ohm.rawText = { [urls.native]: bad };
    assert.equal((await t.trigger.trigger('test')).ok, false);
    ohm.rawText = {};
    assert.equal((await pull(t)).solution, null, 'nicht freigegeben');
    for (const url of ['/v1/config', '/v1/measurement/keys']) {
      await ohm.close();
      t = await planned();
      ohm.optimizeBodies.length = 0;
      ohm.rawText = { [url]: bad };
      assert.equal((await t.trigger.trigger('test')).ok, false, url);
      assert.equal(ohm.optimizeBodies.length, 0, url);
    }
  });

  it('unbekannte Werte in Config oder Detaillösung: kein Lauf bzw. keine Freigabe', async () => {
    for (const [form, value] of Object.entries(FORMS)) {
      const t = await planned(); // je Form frisch, sauberer Lauf davor (sonst bewiese die Ablehnung nichts)
      assert.equal(t.state.optimizer.eos.flavor, 'ohmrakel42', form);
      for (const tamper of [
        (n) => { n.first_slot_fraction = value; }, (n) => { n.storage_limits.battery1.max_grid_charge_power_dc_w = value; },
        (n) => { n.storage_limits.battery1.initial_soc_percentage = value; }, (n) => { n.storage_limits.ev11.initial_soc_percentage = value; },
      ]) {
        ohm.tamperNative = tamper;
        assert.equal((await t.trigger.trigger('test')).ok, false, `${form} ${tamper}`);
        assert.equal((await pull(t)).solution, null);
      }
      ohm.tamperNative = null;
      ohm.tamperConfig = (c) => { c.devices.grid_connection.import_limit_w = value; };
      ohm.optimizeBodies.length = 0;
      assert.equal((await t.trigger.trigger('test')).ok, false, form);
      assert.equal(ohm.optimizeBodies.length, 0, form);
      // Danach immer noch kein ungeprüfter Lauf, auch wenn das fehlende Feld
      // EOS vorübergehend „unbekannt“ macht.
      assert.equal((await t.trigger.trigger('test')).ok, false, form);
      assert.equal(ohm.optimizeBodies.length, 0, form);
      ohm.tamperConfig = null;
      await ohm.close();
    }
    ohm = null;
  });
});

describe('OHMRAKEL42: alle Planungswerte und ganze Profile zurücklesen (Codex 10f1105c)', () => {
  const expectBlocked = async (t, field, name) => {
    ohm.optimizeBodies.length = 0;
    const res = await t.trigger.trigger('test');
    assert.equal(res.ok, false, name);
    assert.ok(res.skipped?.includes(field), `${name}: ${JSON.stringify(res)}`);
    assert.equal(ohm.optimizeBodies.length, 0, name);
  };
  async function ready() {
    ohm = await createOhm();
    const t = setup(ohm);
    await t.sync.sync();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    return t;
  }

  it('abweichender, fehlender oder unbekannter Planungswert: kein Lauf, mit Feldname', async () => {
    for (const [path, values] of Object.entries({
      'optimization.penalties': [{ ev_soc_miss: 0, ac_charge_break_even: 1, battery_full_charge_miss: 10 }, { ev_soc_miss: 10, ac_charge_break_even: 1 }, { ev_soc_miss: 10, ac_charge_break_even: 1, battery_full_charge_miss: 10, fremd: 5 }, null, undefined],
      'optimization.terminal_value_window_hours': [12, null, 'NaN', undefined],
      'optimization.tail_horizon_hours': [0, 24, null, undefined],
      'optimization.measurement_max_age_seconds': [3600, null, undefined],
      'elecprice.provider': ['ElecPriceAkkudoktor', null, undefined],
      'feedintariff.provider': ['FeedInTariffFixed', null],
      'load.provider': [null], 'pvforecast.provider': [null],
      'devices.batteries.battery1.min_charge_power_w': [500, null, undefined],
      'devices.batteries.battery1.full_charge_allow_grid': [true, null],
      'devices.inverters.inverter1.dc_to_ac_efficiency_reference_load_fraction': [0.1, null],
    })) {
      const t = await ready(); // je Feld frisch: ein fehlendes Merkmal beendet die OHM-Erkennung
      for (const value of values) {
        ohm.tamperConfig = (c) => {
          const keys = path.split('.');
          const node = keys.slice(0, -1).reduce((n, k) => n[k], c);
          if (value === undefined) delete node[keys.at(-1)]; else node[keys.at(-1)] = value;
        };
        await expectBlocked(t, path, `${path} = ${JSON.stringify(value)}`);
      }
      await ohm.close();
    }
    ohm = null;
  });

  it('ein verstellter Ausblick wird vor dem Lauf berichtigt, nicht dauerhaft gesperrt', async () => {
    const t = await ready();
    ohm.cfg.optimization.tail_horizon_hours = 0;
    ohm.cfg.optimization.penalties = { ev_soc_miss: 0 };
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.equal(ohm.cfg.optimization.tail_horizon_hours, 48);
    assert.equal(ohm.cfg.optimization.penalties.ev_soc_miss, 10);
  });

  it('das ganze Profil zählt, nicht nur der Bezugspunkt: verstellt → neu gesendet, bleibt es falsch → kein Lauf', async () => {
    const t = await ready();
    const own = ohm.profiles.inverter['dvhub-inverter'];
    const atRef = curveValueAt(own.dc_to_ac_efficiency, 0.5725);
    const worse = structuredClone(own);
    worse.dc_to_ac_efficiency.efficiency[0] = 0.5; // weit weg vom Bezugspunkt
    assert.equal(curveValueAt(worse.dc_to_ac_efficiency, 0.5725), atRef);
    ohm.profiles.inverter['dvhub-inverter'] = structuredClone(worse);
    assert.equal((await t.trigger.trigger('test')).ok, true);
    assert.deepEqual(ohm.profiles.inverter['dvhub-inverter'], own);

    ohm.profiles.inverter['dvhub-inverter'] = worse;
    ohm.ignorePut = (s) => s === 'profile/inverter/dvhub-inverter';
    await expectBlocked(t, 'profile/inverter/dvhub-inverter', 'Kurve verstellt');
    ohm.ignorePut = () => false;
    assert.equal((await t.trigger.trigger('test')).ok, true);

    for (const [name, tamper] of Object.entries({
      'Abregelung eingetragen': (d) => { if ('inverter_model' in d) d.power_derating = { temperature_degC: [0, 1], fraction: [0, 0] }; },
      'Ladegrenze im Profil': (d) => { if ('inverter_model' in d) d.max_ac_charge_power_w = 1; },
      'Wirkungsgrad null': (d) => { if ('battery_model' in d) d.charge_efficiency.efficiency[1] = null; },
      'Leistungskennfeld fehlt': (d) => { if ('battery_model' in d) delete d.discharge_limit_crate; },
      'Akkuleistung im Profil': (d) => { if ('battery_model' in d) d.max_discharge_power_w = 1; },
    })) {
      ohm.tamperProfile = tamper;
      await expectBlocked(t, 'profile/', name);
    }
    ohm.tamperProfile = null;
    ohm.rawText = { '/v1/profile/inverter/dvhub-inverter': () => '{"x": NaN}' };
    await expectBlocked(t, 'profile/inverter/dvhub-inverter', 'ungültiges JSON');
  });

  it('Kurve oder Steuerzeitraum ändern sich während des Laufs: Plan wird nicht übernommen', async () => {
    const t = await ready();
    const curve = { ...CURVE, points: [[0.05, 0.6], ...CURVE.points.slice(1)] }; // gleicher Wert am Bezugspunkt
    ohm.onOptimize = async () => { t.ctx.inverterCurve = { get: () => curve }; await t.sync.sync(); };
    let res = await t.trigger.trigger('test');
    assert.equal(res.ok, false);
    assert.match(res.error, /nicht übernommen/);
    assert.equal((await pull(t)).solution, null);

    ohm.onOptimize = null;
    t.state.optimizer.eosControlHorizonH = 24;
    assert.equal((await t.trigger.trigger('test')).ok, true);
    ohm.onOptimize = () => { ohm.cfg.optimization.horizon_hours = 12; t.state.optimizer.eosControlHorizonH = 12; };
    res = await t.trigger.trigger('test');
    assert.equal(res.ok, false);
    assert.match(res.error, /horizon_hours/);
    assert.equal((await pull(t)).solution, null);
  });
});

describe('OHMRAKEL42: planbare Haushaltsgeräte (Codex d88eb01b)', () => {
  const device = (id, plan) => ({
    id, name: id, schedulable: true, kind: 'deferrable', enabled: true, plan, endpoint: { type: 'mqtt_expose' },
  });
  const devices = [
    device('spuel-1', { energyWh: 1200, durationH: 1.5, earliestStart: '08:00', deadline: '18:00' }),
    device('wasch', { energyWh: 900.4, durationH: 2, deadline: '22:30' }),
    device('ohne-zeit', { energyWh: 0.3, durationH: 1 }),
  ];

  it('Zeitfenster in anderer Zeitzone zurück und Verbrauch mit Nachkommastellen: der Lauf geht', async () => {
    assert.equal(loadSchedulableDevices({ devices }).devices.length, devices.length, 'DVhub lässt diese Werte zu');
    ohm = await createOhm();
    const t = setup(ohm, {}, { devices });
    const res = await t.sync.sync();
    assert.equal(res.ok, true, JSON.stringify(res.errors));
    assert.deepEqual(ohm.rejected, []);
    const got = ohm.cfg.devices.home_appliances;
    assert.deepEqual(Object.values(got).map((d) => d.consumption_wh), [1200, 900, 1]);
    assert.match(got.appl_spuel_1.deadline_datetime, /\+01:00$/);
    const run = await t.trigger.trigger('test');
    assert.equal(run.ok, true, JSON.stringify(run));
  });

  it('anderer, fehlender oder ungültiger Zeitpunkt: kein Lauf, mit Feldname', async () => {
    ohm = await createOhm();
    const t = setup(ohm, {}, { devices });
    await t.sync.sync();
    assert.equal((await t.trigger.trigger('test')).ok, true);
    for (const key of ['deadline_datetime', 'earliest_start_datetime']) {
      // Abstand zum eingetragenen Wert, nicht zur Uhr: sonst träfe er ihn einmal am Tag.
      const other = new Date(Date.parse(ohm.cfg.devices.home_appliances.appl_spuel_1[key]) + 60_000).toISOString();
      for (const bad of [null, undefined, 'NaN', '', other]) {
        ohm.tamperConfig = (c) => { const d = c.devices.home_appliances.appl_spuel_1; if (bad === undefined) delete d[key]; else d[key] = bad; };
        const res = await t.trigger.trigger('test');
        assert.ok(res.skipped?.includes(`devices.home_appliances.appl_spuel_1.${key}`), `${key} = ${bad}: ${JSON.stringify(res)}`);
      }
    }
  });
});

describe('OHMRAKEL42: Knopf mit gemerkter GENETIC-Fassung hört nach der ersten angenommenen Anfrage auf', () => {
  const site = { schedule: { timezone: 'Europe/Berlin', smallMarketAutomation: { batteryCapacityKwh: 77, location: { latitude: 50, longitude: 10 } } } };
  for (const [name, top, first] of [['mit Standort', site, 'general/latitude'], ['ohne Standort', {}, 'devices/max_batteries']]) {
    for (const unclear of [false, true]) {
      it(`${name}, ${unclear ? 'nicht eindeutiges EOS' : 'OHMRAKEL42'}: nur ${first} in alter Form`, async () => {
        ohm = await createOhm();
        const t = setup(ohm, { eosOptimizeEv: true }, top, { plugged: true, socPct: 40 });
        if (unclear) delete ohm.cfg.optimization.search;
        t.state.optimizer.eos = { flavor: 'upstream-genetic', reachable: true, supported: true };
        const before = structuredClone(ohm.cfg);
        const c = mockCtx({ raw: t.cfg, extra: { eosConfigSync: t.sync } });
        c.state.optimizer = t.state.optimizer;
        t.ctx.state = c.state;
        const res = await call(c, '/api/eos/sync-from-dvhub', { method: 'POST', body: {} });
        const accepted = ohm.puts.map((p) => p.section).filter((x) => !ohm.rejected.includes(x));
        assert.equal(accepted[0], first);
        assert.ok(ohm.rejected.every((x) => x === 'devices/batteries'), JSON.stringify(ohm.rejected));
        assert.ok(ohm.puts.every((p) => p.section !== 'ems/mode' || p.body === 'DISABLED'));
        if (unclear) {
          assert.equal(res.status, 409);
          assert.deepEqual(accepted, [first], 'danach keine Anfrage mehr');
          const after = structuredClone(ohm.cfg);
          if (first === 'general/latitude') after.general.latitude = before.general.latitude; else after.devices.max_batteries = before.devices.max_batteries;
          assert.deepEqual(after, before, 'sonst ist nichts verändert');
        } else {
          // Danach nur noch die Übersetzung, nie wieder die alte Form: nach der Neuerkennung zuerst die Schutzwerte
          // (ems/mode DISABLED, fix/eos-neustart-abgleich), Profile vor den Geräten, die sie nennen.
          assert.equal(accepted[1], 'ems/mode');
          const all = ohm.puts.map((p) => p.section);
          assert.ok(accepted.indexOf('profile/battery/dvhub-battery') > 0
            && all.indexOf('profile/battery/dvhub-battery') < all.lastIndexOf('devices/batteries'), all.join(', '));
          assert.deepEqual(ohm.puts.filter((p) => /genetic|algorithm/.test(p.section)), []);
          assert.equal(ohm.cfg.devices.batteries.battery1.battery_profile, 'dvhub-battery');
        }
      });
    }
  }
});

describe('OHMRAKEL42: Plan über der Netzbezugsgrenze wird gekürzt (V1, 29.11.2026)', () => {
  const EV = { eosOptimizeEv: true, evPlanOnlyWhenPlugged: false, evCapacityWh: 75_000, evMaxChargeW: 11_000, evMinSocPct: 60, evEvccControl: true };
  // Ein Slot in W, wie d3745ea0 ihn meldet: load_energy_wh = Haus + Auto + Geräte + Netzladen.
  const slot = ({ house, ev = 0, batt = 0, pv = 0, appl = 0, dis = 0, h = 0.25, share = 1 }) => {
    const evW = ev * 11_000;
    const wh = (w) => w * h * share;
    return [
      { imp: wh(Math.max(0, house + evW + batt + appl - pv)), exp: 0, dis, ac: batt > 0 ? 0.6 : 0, ev,
        extra: { load_energy_wh: wh(house + evW + batt + appl), ev11_energy_wh: wh(evW), ...(appl ? { appl_x_energy_wh: wh(appl) } : {}) } },
      { pv: pv * h, load: house * h },
    ];
  };
  const CALM = { house: 1000, ev: 1 };
  async function planned(rows, { opt = {}, top = {}, car = { plugged: true, socPct: 40 }, fraction = 1, patch = () => {} } = {}) {
    ohm = await createOhm();
    ohm.fraction = fraction;
    const t = setup(ohm, { ...EV, ...opt }, top, car);
    await t.sync.sync();
    ohm.rows = rows;
    const run = await t.trigger.trigger('test');
    assert.equal(run.ok, true, JSON.stringify(run));
    patch(t);
    return t;
  }
  const at = (p, k) => p.solution.rows[k];
  const rule = (p, k) => p.setpoints.find((x) => x.ts === Date.parse(at(p, k).ts_utc)) ?? null;

  it('Haus 22 kW + Auto 11 kW bei 28 kW: Auto auf 5,5 kW, Bezug 27,5 kW, Halten bleibt', async () => {
    const t = await planned([slot(CALM), slot({ house: 22_000, ev: 1 }), slot(CALM)]);
    const p = await pull(t);
    assert.deepEqual([at(p, 0).evChargeFactor, at(p, 1).evChargeFactor, at(p, 2).evChargeFactor], [1, 0.5, 1]);
    assert.equal(at(p, 1).dvhubSetpointW, 27_500);
    assert.equal(at(p, 1).batteryHold, true);
    assert.equal(rule(p, 1).planAction, 'eos_grid_hold');
    assert.deepEqual([at(p, 0).evSocPct, at(p, 1).evSocPct, at(p, 2).evSocPct], [40, null, null], 'Ladestand ab dem Kürzen unbekannt');
    assert.equal('limited' in at(p, 0), false);
    const cut = t.state.optimizer.eosOhm.importLimit;
    assert.deepEqual([cut.limitW, cut.evSlots, cut.evCutKwh, cut.unresolvedSlots], [28_000, 1, 1.38, 0]);
    const notice = ohmNotice(t.state);
    assert.equal(notice.severity, 'warn');
    assert.match(notice.text, /Netzbezugsgrenze \(28,0 kW\).*E-Auto in 1 Slot \(1,4 kWh weniger\), es erreicht sein Ziel eventuell nicht/);
    assert.equal(t.logs.filter((l) => l.type === 'eos_ohm_import_limit').length, 1, 'ein Eintrag, nicht bei jedem Abruf');
    const [bridge] = buildEvPlan({ slotMinutes: 15, rows: [at(p, 1)] }, { maxChargeW: 11_000, voltageV: 230, phases: 3, minCurrentA: 6, maxCurrentA: 16 });
    assert.deepEqual([bridge.action, bridge.chargePowerW], ['charge', 5500]);
  });

  it('unter der kleinsten ladbaren Stufe lädt das Auto gar nicht', async () => {
    const t = await planned([slot(CALM), slot({ house: 25_000, ev: 1 }), slot(CALM)]);
    const p = await pull(t);
    assert.equal(at(p, 1).evChargeFactor, 0);
    assert.equal(at(p, 1).dvhubSetpointW, 25_000);
    assert.equal(rule(p, 1).evPlanned, false);
  });

  it('zuerst gibt das Netzladen des Akkus nach, das Auto lädt weiter; Haushaltsgeräte zählen nicht als Netzladen', async () => {
    for (const [name, s, want] of [
      ['Akku gibt 4 kW nach', { house: 4000, ev: 1, batt: 17_000 }, { ev: 1, setpoint: 28_000, action: 'eos_grid_charge' }],
      ['mit Haushaltsgerät', { house: 4000, ev: 1, batt: 15_000, appl: 2000 }, { ev: 1, setpoint: 28_000, action: 'eos_grid_charge' }],
      ['Akku reicht nicht, dann das Auto', { house: 22_000, ev: 1, batt: 2000 }, { ev: 0.5, setpoint: 27_500, action: 'eos_grid_hold' }],
      ['nur Haus und Netzladen', { house: 10_000, batt: 24_000 }, { ev: 0, setpoint: 28_000, action: 'eos_grid_charge' }],
      ['Netzladen ganz weg', { house: 28_000, batt: 5000 }, { ev: 0, setpoint: 28_000, action: 'eos_grid_hold' }],
    ]) {
      const t = await planned([slot(CALM), slot(s), slot(CALM)]);
      const p = await pull(t);
      assert.deepEqual({ ev: at(p, 1).evChargeFactor, setpoint: at(p, 1).dvhubSetpointW, action: rule(p, 1)?.planAction }, want, name);
      assert.equal(rule(p, 1).powerW, want.setpoint, name);
      assert.equal(at(p, 1).gridCharge, want.action === 'eos_grid_charge', name);
      await ohm.close();
    }
    ohm = null;
  });

  it('gekürzter Strom geht nicht in den Akku: Der Sollwert sinkt um Auto UND Netzladen', async () => {
    const t = await planned([slot(CALM), slot({ house: 22_000, ev: 1, batt: 2000 }), slot(CALM)]);
    const p = await pull(t);
    assert.equal(at(p, 1).dvhubSetpointW, 22_000 + 5500, 'genau Haus + gekürztes Auto, nichts für den Akku');
    assert.ok(p.setpoints.every((x) => x.planAction !== 'eos_grid_export' && x.planAction !== 'eos_pv_export'));
  });

  it('fehlt eine Lastspalte, zählt Netzladen nicht als sicher: lieber das Auto kürzen', async () => {
    for (const drop of ['load_energy_wh', 'ev11_energy_wh']) {
      const rows = [slot(CALM), slot({ house: 4000, ev: 1, batt: 17_000 }), slot(CALM)];
      rows[1][0].extra[drop] = null;
      const t = await planned(rows);
      const p = await pull(t);
      assert.equal(at(p, 1).evChargeFactor, 0.6, drop);
      assert.ok(at(p, 1).dvhubSetpointW <= 28_000, drop);
      await ohm.close();
    }
    ohm = null;
  });

  it('angebrochener erster Slot und 60-Minuten-Slots', async () => {
    const t = await planned([slot({ house: 22_000, ev: 1, share: 0.4 }), slot(CALM)], { fraction: 0.4 });
    const p = await pull(t);
    assert.deepEqual([at(p, 0).evChargeFactor, at(p, 0).dvhubSetpointW], [0.5, 27_500]);
    assert.equal(Math.round(at(p, 0).limited.evCutWh), 550); // 5,5 kW × 15 min × 0,4
    const same = ohmModule.limitOhmSlot({ importWh: 33_000, gridChargeWh: 0, evFactor: 1, ev: { maxW: 11_000, execW: (r) => r * 11_000, rates: [0, 0.4, 0.5, 1] }, hours: 1, limitW: 28_000 });
    assert.deepEqual([same.evFactor, same.importWh], [0.5, 27_500]);
  });

  it('eine strengere Grenze gilt sofort, eine lockerere erst nach dem nächsten Lauf', async () => {
    const rows = () => [slot(CALM), slot({ house: 22_000, ev: 1 }), slot(CALM)];
    let t = await planned(rows(), { patch: (x) => { x.cfg.gridConnection = { limitKw: 25 }; } }); // Ziel 24 kW
    let p = await pull(t);
    assert.deepEqual([at(p, 1).evChargeFactor, t.state.optimizer.eosOhm.importLimit.limitW], [0, 24_000]);
    await ohm.close();
    t = await planned(rows(), { patch: (x) => { x.cfg.gridConnection = { limitKw: 60 }; } });
    p = await pull(t);
    assert.deepEqual([at(p, 1).evChargeFactor, t.state.optimizer.eosOhm.importLimit.limitW], [0.5, 28_000]);
    await ohm.close();
    // Nur Peak Shaving, ohne Netzanschlussgrenze: dieselbe Grenze, die EOS bekommt.
    t = await planned(rows(), { top: { gridConnection: undefined, updateChannel: 'dev', peakShaving: { enabled: true, gridImportLimitW: 28_300, marginW: 300 } } });
    assert.equal(ohm.last('devices/grid_connection/import_limit_w'), 28_000);
    p = await pull(t);
    assert.deepEqual([at(p, 1).evChargeFactor, at(p, 1).dvhubSetpointW], [0.5, 27_500]);
    await ohm.close();
    // Keine Grenze: nichts wird gekürzt.
    t = await planned(rows(), { top: { gridConnection: undefined } });
    p = await pull(t);
    assert.deepEqual([at(p, 1).evChargeFactor, at(p, 1).dvhubSetpointW, t.state.optimizer.eosOhm.importLimit ?? null], [1, 33_000, null]);
  });

  it('Grenze nicht sicher bekannt: weder Auto noch Netzladen, mit Hinweis', async () => {
    for (const [name, patch] of Object.entries({
      'Freigabe ohne Grenze': (t) => { delete t.state.optimizer.eosOhm.approved.importLimitW; },
      'aktuelle Grenze nicht lesbar': (t) => { t.ctx.peakShaving = { eosTargetW: () => { throw new Error('x'); } }; },
    })) {
      const t = await planned([slot(CALM), slot({ house: 4000, batt: 10_000 })], { patch });
      const p = await pull(t);
      assert.deepEqual(p.solution.rows.map((x) => x.evChargeFactor), [null, null], name);
      assert.notEqual(rule(p, 1)?.planAction, 'eos_grid_charge', name);
      assert.match(ohmNotice(t.state).text, /Netzbezugsgrenze nicht sicher bekannt: Nach Plan lädt weder das E-Auto noch der Akku aus dem Netz/, name);
      await ohm.close();
    }
    ohm = null;
  });

  it('rechnet die Brücke inzwischen mit mehr Leistung, zählt die höhere; unklares Auto lädt nicht', async () => {
    let t = await planned([slot(CALM), slot({ house: 22_000, ev: 1 })], { patch: (x) => { x.cfg.optimizer.evMaxChargeW = 22_000; } });
    assert.equal(at(await pull(t), 1).evChargeFactor, 0, '0,4 × 22 kW wären schon zu viel');
    await ohm.close();
    for (const broken of [null, { id: 'ev11', maxW: null, rates: [0, 1] }, { id: 'ev11', maxW: 11_000, rates: null }, { id: 'ev11', maxW: 11_000, rates: [0, null] }]) {
      t = await planned([slot(CALM), slot({ house: 22_000, ev: 1 })], { patch: (x) => { x.state.optimizer.eosOhm.approved.vehicle = broken; } });
      const p = await pull(t);
      assert.deepEqual([at(p, 0).evChargeFactor, at(p, 1).evChargeFactor], [1, null], JSON.stringify(broken));
      assert.match(ohmNotice(t.state).text, /Menge unbekannt/);
      await ohm.close();
    }
    ohm = null;
  });

  it('Hauslast allein über der Grenze: nichts zu kürzen, aber sichtbar', async () => {
    const t = await planned([slot(CALM), slot({ house: 35_000 })]);
    const p = await pull(t);
    assert.equal(at(p, 1).dvhubSetpointW, 35_000); // Plan; der Wächter deckelt beim Ausführen
    assert.match(ohmNotice(t.state).text, /in 1 Slot bleibt der geplante Bezug trotzdem darüber/);
  });

  it('Hinweis verschwindet, wenn der nächste Plan die Grenze einhält', async () => {
    const t = await planned([slot(CALM), slot({ house: 22_000, ev: 1 })]);
    await pull(t);
    assert.ok(t.state.optimizer.eosOhm.importLimit);
    ohm.rows = [slot(CALM), slot(CALM)];
    assert.equal((await t.trigger.trigger('test')).ok, true);
    await pull(t);
    assert.equal(t.state.optimizer.eosOhm.importLimit, null);
    assert.doesNotMatch(ohmNotice(t.state).text, /EOS plant über/);
    assert.equal(t.logs.filter((l) => l.type === 'eos_ohm_import_limit_clear').length, 1);
  });

  // Abends Akku-Verkauf (8 kW bei 0,5 kW Haus) und ein PV-Verkauf, dazu wahlweise vorher Netzladen.
  const SELL = [{ imp: 0, exp: 2000, dis: 1, ac: 0, ev: 0, extra: { load_energy_wh: 125, ev11_energy_wh: 0 } }, { pv: 0, load: 125 }];
  const PVSELL = [{ imp: 0, exp: 1000, dis: 1, ac: 0, ev: 0, extra: { load_energy_wh: 250, ev11_energy_wh: 0 } }, { pv: 1500, load: 250 }];
  it('nach gekürztem Netzladen wird nichts verkauft, was nie im Akku ankam', async () => {
    const charge = { house: 10_000, batt: 24_000 }; // 34 kW geplant, 28 kW erlaubt
    // Gegenprobe: Netzladen passt unter die Grenze, der Verkauf bleibt.
    let t = await planned([slot(CALM), slot({ house: 4000, batt: 10_000 }), SELL, PVSELL, slot(CALM)]);
    let p = await pull(t);
    assert.equal(rule(p, 2).planAction, 'eos_grid_export');
    assert.equal(rule(p, 3).planAction, 'eos_pv_export');
    assert.ok(p.solution.rows.every((x) => Number.isFinite(x.socPct)));
    await ohm.close();
    // Verkauf VOR dem gekürzten Netzladen bleibt, danach nicht.
    t = await planned([SELL, slot(charge), SELL, PVSELL, slot(CALM)]);
    p = await pull(t);
    assert.equal(rule(p, 0).planAction, 'eos_grid_export');
    assert.equal(rule(p, 1).planAction, 'eos_grid_charge');
    assert.equal(rule(p, 1).powerW, 28_000);
    assert.equal(rule(p, 2), null, JSON.stringify(rule(p, 2)));
    assert.equal(rule(p, 3), null, JSON.stringify(rule(p, 3)));
    assert.equal(at(p, 2).dvhubSetpointW, 0, 'ohne Akku-Verkauf kein Export');
    assert.equal(at(p, 2).zeitplanBatteryExportW, 0);
    assert.equal(at(p, 3).zeitplanLabel, 'Eigenverbrauch (Verkauf ausgesetzt)', 'kein Etikett ohne Regel');
    assert.deepEqual(p.solution.rows.map((x) => Number.isFinite(x.socPct)), [true, true, false, false, false], 'Akkustand danach unbekannt');
    const cut = t.state.optimizer.eosOhm.importLimit;
    assert.deepEqual([cut.gridChargeSlots, cut.gridChargeCutKwh, cut.exportSlots, cut.exportCutKwh], [1, 1.5, 1, 2]);
    assert.match(ohmNotice(t.state).text, /Akku-Verkauf danach ausgesetzt \(2,0 kWh in 1 Slot\)/);
    // Kostenvergleich und Akku-Anzeige rechnen nicht mehr mit dem Verkauf und dem vollen Netzladen.
    const s2 = p.plan.find((x) => x.ts === Date.parse(at(p, 2).ts_utc));
    assert.equal(s2.gridSetpointW, 0);
    assert.ok(!(s2.powerW < 0), String(s2.powerW));
    await ohm.close();
    // Nächster Lauf mit echtem Ladestand: wieder frei.
    t = await planned([slot(CALM), slot(charge), SELL, slot(CALM)]);
    await pull(t);
    ohm.rows = [slot(CALM), SELL, slot(CALM)];
    assert.equal((await t.trigger.trigger('test')).ok, true);
    p = await pull(t);
    assert.equal(rule(p, 1).planAction, 'eos_grid_export');
  });

  it('weicht der Ladestand ab, plant EOS weiter neu, auch nach gekürztem Netzladen', async () => {
    const t = await planned([slot(CALM), slot({ house: 10_000, batt: 24_000 }), slot(CALM), slot(CALM)]);
    const p = await pull(t);
    const nowMs = Date.parse(at(p, 2).ts_utc) + 60_000;
    assert.equal(at(p, 2).socPct, null);
    assert.ok(Number.isFinite(expectedSocPctAt(p.solution.rows, nowMs)), 'EOS-Wert nur für den Abgleich');
    const d = socDriftReplan({ solution: { generatedAt: new Date(nowMs - 3_600_000).toISOString(), rows: p.solution.rows }, liveSocPct: 1, nowMs, intervalSec: 7200 });
    assert.equal(d.replan, true, JSON.stringify(d));
  });

  // Echte Brücke und echter evcc-Adapter mit einem Plan; gibt Modus und Ströme zurück.
  async function drive(solution, { opt = {}, capW = null, lp: over = {} } = {}) {
    const lp = { id: 1, mode: 'now', connected: true, charging: true, phasesActive: 3, phasesConfigured: 3, ...over };
    const amps = [];
    const phases = [];
    const evcc = {
      getStatus: () => ({ url: 'http://evcc.local:7070' }), getLoadpoints: () => [lp],
      setMaxCurrent: async (_id, a) => { amps.push(a); return { ok: true }; },
      setMode: async (_id, m) => { lp.mode = m; return { ok: true }; },
      setPhases: async (_id, n) => { phases.push(n); lp.phasesConfigured = n; return { ok: true }; },
    };
    const cfg = { evcc: { url: 'http://evcc.local:7070' }, optimizer: { ...EV, evEvccLoadpoint: 1, evPhases: 3, ...opt } };
    const bridge = createEosEvccBridge({
      getCfg: () => cfg, getSolution: async () => solution, getGridCapW: () => capW,
      getCharger: (_c, bc) => createEvccAdapter(evcc, () => bc.loadpoint, () => bc.stopMode),
      getEvccLoadpoints: () => evcc.getLoadpoints(), pushLog: () => {},
    });
    const res = await bridge.tick({ force: true });
    assert.equal(res.ok, true, JSON.stringify(res));
    return { mode: lp.mode, amps, phases };
  }

  it('gekürzt auf 0: hart aus, auch wenn der Stopp-Modus minpv ist (Codex, P1)', async () => {
    const t = await planned([slot({ house: 25_000, ev: 1 }), slot(CALM)]);
    const p = await pull(t);
    assert.equal(at(p, 0).evChargeFactor, 0);
    for (const evStopMode of ['minpv', 'pv', 'off']) {
      assert.equal((await drive(p.solution, { opt: { evStopMode } })).mode, 'off', evStopMode);
    }
    // Nur das Netzladen gekürzt, Auto gar nicht geplant: minpv zöge 4,14 kW dazu.
    await ohm.close();
    const t2 = await planned([slot({ house: 4000, batt: 30_000 }), slot(CALM)]);
    assert.equal((await drive((await pull(t2)).solution, { opt: { evStopMode: 'minpv' } })).mode, 'off');
    // Ohne Eingriff gilt der eingestellte Stopp-Modus wie bisher.
    await ohm.close();
    const t3 = await planned([slot({ house: 4000 }), slot(CALM)]);
    assert.equal((await drive((await pull(t3)).solution, { opt: { evStopMode: 'minpv' } })).mode, 'minpv');
  });

  it('nur Stufen, die die Wallbox dreiphasig wirklich einhält (Codex, P1)', async () => {
    const onePhase = [0, 0.13, 0.2, 0.25, 0.3, 0.4, 0.5, 1];
    const t = await planned([slot({ house: 25_000, ev: 1 }), slot(CALM)], { patch: (x) => { x.state.optimizer.eosOhm.approved.vehicle.rates = onePhase; } });
    const p = await pull(t);
    assert.equal(at(p, 0).evChargeFactor, 0, '2,75 kW einphasig liefe unter einer Grenze mit 4,14 kW');
    // Auch ein schon einphasig geplanter Slot bleibt unter der Obergrenze.
    const sol = { slotMinutes: 15, generatedAt: new Date().toISOString(), rows: [{ ts_utc: new Date(Math.floor(Date.now() / 900_000) * 900_000).toISOString(), evChargeFactor: 0.25, evLimitW: 3000 }] };
    for (const capW of [null, 6000]) {
      const got = await drive(sol, { capW, opt: { evPhaseSwitch: true }, lp: { phases1p3p: true } });
      assert.equal(got.mode, 'off', `Deckel ${capW}: ${JSON.stringify(got)}`);
    }
    sol.rows[0].evLimitW = 5000; // passt dreiphasig
    const ok = await drive({ ...sol, rows: [{ ...sol.rows[0], evChargeFactor: 0.5 }] });
    assert.equal(ok.mode, 'now');
    assert.ok(Math.max(...ok.amps) * 690 <= 5000, String(ok.amps));
  });

  it('Autospalte fehlt in allen Zeilen: kein erfundenes Netzladen kürzen (Codex, P2)', async () => {
    const rows = [slot(CALM), slot({ house: 22_000, ev: 1, batt: 2000 }), slot(CALM)];
    for (const [row] of rows) delete row.extra.ev11_energy_wh;
    const t = await planned(rows);
    const p = await pull(t);
    assert.equal(at(p, 1).evChargeFactor, 0);
    assert.equal(at(p, 1).dvhubSetpointW, 24_000);
    assert.equal(t.state.optimizer.eosOhm.importLimit.gridChargeSlots, 0);
  });

  it('Netzladeanteil unbekannt und immer noch darüber: gar kein Netzladen', async () => {
    const rows = [slot(CALM), slot({ house: 27_000, batt: 5000 }), SELL, slot(CALM)];
    rows[1][0].extra.load_energy_wh = null;
    const t = await planned(rows);
    const p = await pull(t);
    assert.equal(at(p, 1).gridCharge, false);
    assert.notEqual(rule(p, 1)?.planAction, 'eos_grid_charge');
    assert.equal(rule(p, 2), null, 'auch danach kein Verkauf');
    assert.match(ohmNotice(t.state).text, /Netzladen des Akkus in 1 Slot \(Menge unbekannt\)/);
  });

  it('Grenze unbekannt: Der Strom des Autos geht nicht in den Akku (Codex, P2)', async () => {
    const t = await planned([slot(CALM), slot({ house: 4000, ev: 1, batt: 10_000 }), SELL], { patch: (x) => { delete x.state.optimizer.eosOhm.approved.importLimitW; } });
    const p = await pull(t);
    assert.deepEqual([at(p, 1).evChargeFactor, at(p, 1).gridCharge], [null, false]);
    assert.notEqual(rule(p, 1)?.planAction, 'eos_grid_charge');
    assert.equal(rule(p, 2), null);
    assert.equal((await drive({ ...p.solution, rows: p.solution.rows }, { opt: { evStopMode: 'minpv' } })).mode, 'off');
  });

  it('§14a kommt später dazu: An der Wallbox gilt immer die strengere Vorgabe', async () => {
    const t = await planned([slot({ house: 22_000, ev: 1 }), slot({ house: 22_000, ev: 1 })]);
    const p = await pull(t);
    assert.equal(at(p, 0).evChargeFactor, 0.5); // 5,5 kW nach V1
    for (const [capW, want] of [
      [null, { mode: 'now', maxA: 8 }], // ohne §14a: gekürzter Plan
      [9000, { mode: 'now', maxA: 8 }], // §14a lockerer: V1 bleibt
      [4200, { mode: 'now', maxA: 6.1 }], // §14a strenger: 4,2 kW
      [3000, { mode: 'off', maxA: null }], // unter dem Mindeststrom: lädt nicht
    ]) {
      const lp = { id: 1, mode: 'now', connected: true, charging: true };
      const amps = [];
      const evcc = {
        getStatus: () => ({ url: 'http://evcc.local:7070' }), getLoadpoints: () => [lp],
        setMaxCurrent: async (_id, a) => { amps.push(a); return { ok: true }; },
        setMode: async (_id, m) => { lp.mode = m; return { ok: true }; },
      };
      const cfg = { evcc: { url: 'http://evcc.local:7070' }, optimizer: { ...EV, evEvccLoadpoint: 1, evPhases: 3 } };
      const bridge = createEosEvccBridge({
        getCfg: () => cfg, getSolution: async () => p.solution, getGridCapW: () => capW,
        getCharger: (_c, bc) => createEvccAdapter(evcc, () => bc.loadpoint, () => bc.stopMode),
        getEvccLoadpoints: () => evcc.getLoadpoints(), pushLog: () => {},
      });
      await bridge.tick({ force: true });
      assert.equal(lp.mode, want.mode, `§14a ${capW}`);
      if (want.maxA !== null) {
        assert.ok(amps.length > 0 && Math.max(...amps) <= want.maxA, `§14a ${capW}: ${amps}`);
        assert.ok(Math.max(...amps) * 690 <= Math.min(5520, capW ?? Infinity) + 1, `§14a ${capW}: ${amps}`);
      }
    }
  });

  it('Halten abgeschaltet: kein Netzladen mehr und kein erfundener Sollwert', async () => {
    const t = await planned([slot(CALM), slot({ house: 28_000, batt: 5000 })], { opt: { eosGridHoldEnabled: false } });
    const p = await pull(t);
    assert.equal(at(p, 1).gridCharge, false);
    assert.ok(!(rule(p, 1)?.powerW > 28_000), JSON.stringify(rule(p, 1)));
    assert.ok(p.setpoints.every((x) => !['eos_grid_charge', 'eos_grid_export'].includes(x.planAction) || x.ts !== Date.parse(at(p, 1).ts_utc)));
  });

  it('kleine Grenze und PV: Frei gewordene PV wird nicht zu Akku-Verkauf', async () => {
    // Grenze 2 kW, Haus 1 kW, PV 2 kW, Auto 4,4 kW = 3,4 kW Bezug. Keine Stufe passt.
    const t = await planned([slot(CALM), slot({ house: 1000, ev: 0.4, pv: 2000 })], { top: { gridConnection: { limitKw: 3 } } });
    const limitW = t.state.optimizer.eosOhm.approved.importLimitW;
    const p = await pull(t);
    assert.ok(limitW < 3400, String(limitW));
    assert.equal(at(p, 1).evChargeFactor, 0);
    assert.ok(at(p, 1).dvhubSetpointW === null || at(p, 1).dvhubSetpointW >= 0, String(at(p, 1).dvhubSetpointW));
    assert.ok(p.setpoints.every((x) => !(x.powerW < 0)), JSON.stringify(p.setpoints));
  });

  it('„Sofort laden“ des Nutzers übergeht V1 nicht, der gekürzte Plan gilt erst danach wieder', async () => {
    const t = await planned([slot({ house: 25_000, ev: 1 }), slot({ house: 25_000, ev: 1 })]);
    const p = await pull(t);
    assert.equal(at(p, 0).evChargeFactor, 0);
    const calls = [];
    const lp = { id: 1, mode: 'off', connected: true, charging: false };
    const evcc = {
      getStatus: () => ({ url: 'http://evcc.local:7070' }), getLoadpoints: () => [lp],
      setMaxCurrent: async (_id, a) => { calls.push(['strom', a]); return { ok: true }; },
      setMode: async (_id, m) => { calls.push(['modus', m]); lp.mode = m; return { ok: true }; },
    };
    const cfg = { evcc: { url: 'http://evcc.local:7070' }, optimizer: { ...EV, evEvccLoadpoint: 1, evPhases: 3 } };
    const bridge = createEosEvccBridge({
      getCfg: () => cfg, getSolution: async () => p.solution,
      getCharger: (_c, bc) => createEvccAdapter(evcc, () => bc.loadpoint, () => bc.stopMode),
      getEvccLoadpoints: () => evcc.getLoadpoints(), pushLog: () => {},
    });
    await bridge.tick({ force: true });
    assert.equal(lp.mode, 'off', 'Plan: lädt nicht');
    const set = await bridge.setOverride({ powerW: 11_000, minutes: 60 });
    assert.equal(set.ok, true, JSON.stringify(set));
    assert.equal(lp.mode, 'now', 'von Hand: lädt');
    await bridge.tick({ force: true });
    assert.equal(lp.mode, 'now');
  });
});

describe('OHMRAKEL42: als Beta erkennbar', () => {
  const st = (flavor, eosOhm) => ({ optimizer: { eos: { flavor, reachable: true, supported: true }, ...(eosOhm ? { eosOhm } : {}) } });
  it('mit OHMRAKEL42 immer: nichts zu melden, gesperrter Lauf, abgelehnter Plan', () => {
    for (const eosOhm of [undefined, {}, { limitations: [] }, { check: { ok: false, mismatches: [], error: 'x' } }, { rejected: { reason: 'battery_export_locked' } }]) {
      assert.match(ohmNotice(st('ohmrakel42', eosOhm))?.text ?? '', /^EOS mit OHMRAKEL42 \(Beta\)\./, JSON.stringify(eosOhm ?? null));
    }
    assert.equal(ohmNotice(st('ohmrakel42')).severity, 'info');
    assert.equal(ohmNotice(st('ohmrakel42', { check: { ok: false, error: 'x' } })).severity, 'error');
  });
  it('mit jeder anderen Fassung nie', () => {
    for (const flavor of ['upstream-dm', 'upstream-genetic', 'upstream-main', 'dv-fork', 'unknown', undefined]) assert.equal(ohmNotice(st(flavor)), null, String(flavor));
  });
});

describe('OHMRAKEL42: schon geladener Plan', () => {
  const run = async ({ ohmVerified }) => {
    const { default: fs } = await import('node:fs');
    const { default: os } = await import('node:os');
    const { default: path } = await import('node:path');
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'ohm-plan-'));
    const now = Date.now();
    const slot = { ts: now - 1000, endTs: now + 3600_000, powerW: 0 };
    fs.writeFileSync(path.join(dir, 'eos-last-plan.json'), JSON.stringify({ schedule: [slot], gridSetpoints: [], at: now - 60_000, ...(ohmVerified ? { ohmVerified } : {}) }));
    const state = { victron: { soc: 50 }, schedule: { rules: [] }, optimizer: {} };
    const logs = [];
    const price = Array.from({ length: 8 }, (_, k) => ({ start: new Date(now + k * SLOT).toISOString(), end: new Date(now + (k + 1) * SLOT).toISOString(), ctKwh: 20 }));
    const service = createOptimizerService({
      state, dataDir: dir, pushLog: (type) => logs.push(type),
      getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' }, optimizer: { enabled: true, primarySource: 'eos', strategy: 'heuristic', eosProxy: { enabled: true, url: 'http://127.0.0.1:9' } } }),
      forecastService: { forecastVersion: 1, buildForecastResponse: async () => ({ pv: { slots: [] }, load: { slots: [] }, price: { slots: price } }) },
      eosAdapter: { getOptimizationSolution: async () => null, pullSchedule: async () => null, pullGridSetpoints: async () => null, getHealth: async () => ({ ok: false }) },
    });
    state.optimizer.eos = { flavor: 'ohmrakel42', supported: true };
    await service.start();
    for (let i = 0; i < 50 && !state.optimizer.lastRunAt; i += 1) await new Promise((r) => setTimeout(r, 20));
    await service.close();
    fs.rmSync(dir, { recursive: true, force: true });
    return { waiting: state.optimizer.eosWaiting, kept: logs.includes('eos_plan_kept'), error: state.optimizer.error };
  };

  it('geprüft übernommen: gilt weiter, auch wenn gerade kein neuer Plan kommt', async () => {
    assert.deepEqual(await run({ ohmVerified: true }), { waiting: false, kept: true, error: null });
  });
  it('ohne Vermerk (vor dem Umstieg gemerkt): gilt bei OHMRAKEL42 nicht, die Rückfallebene übernimmt', async () => {
    assert.deepEqual(await run({ ohmVerified: false }), { waiting: true, kept: false, error: null });
  });
});
