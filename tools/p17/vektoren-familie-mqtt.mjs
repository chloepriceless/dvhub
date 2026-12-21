// Prüfwerte P17 für Familie, Familien-Kacheln und MQTT-Ausgabe aus Node @84694cce:
//   cd ~/.worktrees/node-84694cce-17/dvhub && TZ=Europe/Berlin node ~/.worktrees/rs-17/tools/p17/vektoren-familie-mqtt.mjs \
//     > ~/.worktrees/rs-17/testdata/mobile/familie-mqtt.json
// Die Uhr ist fest (Date ohne Argument und Date.now() liefern NOW); Eingaben stehen mit im Ergebnis, damit Rust sie
// genauso einspeist.
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';
const base = process.cwd();

const RealDate = Date;
let NOW = RealDate.UTC(2026, 11, 8, 14, 37, 12);
class FakeDate extends RealDate {
  constructor(...a) { if (a.length === 0) super(NOW); else super(...a); }
  static now() { return NOW; }
}
globalThis.Date = FakeDate;

const { resolveTileIconColor, isPowerUnit } = await import(path.join(base, 'services/family/tile-meta.js'));
const { createFamilyService } = await import(path.join(base, 'services/family/index.js'));
const { createFamilyMqttTiles } = await import(path.join(base, 'services/mqtt/family-tiles.js'));
const ha = await import(path.join(base, 'services/mqtt/ha-discovery.js'));
const { createMqttPublisher } = await import(path.join(base, 'services/mqtt/publisher.js'));
const { createMqttCommandSubscriber } = await import(path.join(base, 'services/mqtt/command-subscriber.js'));
const ro = await import(path.join(base, 'read-only-guard.js'));

// Entitäten-Tabellen (nicht exportiert): Quelltext mit Export-Zeile in eine Kopie im Temp-Ordner.
const haSrc = fs.readFileSync(path.join(base, 'services/mqtt/ha-discovery.js'), 'utf8')
  .replace("'../../server-utils.js'", JSON.stringify('file://' + path.join(base, 'server-utils.js')))
  + '\nexport { ENTITIES, CONTROL_ENTITIES, DEVICE_BLOCK, ORIGIN_BLOCK, NULL_SAFE_TEMPLATE };\n';
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'p17-ha-'));
fs.writeFileSync(path.join(tmp, 'ha.mjs'), haSrc);
const haT = await import('file://' + path.join(tmp, 'ha.mjs'));
fs.rmSync(tmp, { recursive: true, force: true });

const out = {};

// ── Kachel-Heuristik ──────────────────────────────────────────────────────────────────────────────────────────
const tiles = [null, {}, { unit: 'W' }, { unit: ' kWh ' }, { unit: '°C' }, { unit: '%', topic: 'tesla/soc' }, { topic: 'home/Tesla/x' },
  { topic: 'garage/klimaanlage' }, { topic: 'a/b' }, { unit: 'ct/kWh' }, { unit: 'LUX' }, { unit: 'µg/m³' }, { unit: 'Hz' },
  { icon: '🔥', unit: 'W' }, { color: '#ff6b6b', topic: 'car' }, { icon: '  ', color: '', unit: 'ppm' }, { unit: 'EV' }, { topic: 'level' }];
out.tileMeta = tiles.map((t) => ({ tile: t, out: resolveTileIconColor(t) }));
out.powerUnit = ['W', ' kw ', 'MW', 'Wh', '', null, undefined, '%', 'kW '].map((u) => ({ unit: u ?? null, out: isPowerUnit(u) }));

// ── Familien-Status ───────────────────────────────────────────────────────────────────────────────────────────
const H = 3600_000;
function weatherRows(startMs, n) {
  const rows = [];
  for (let i = 0; i < n; i++) {
    rows.push({ ts_utc: new RealDate(startMs + i * H).toISOString(), temperature_c: 3 + (i % 7) - (i % 3) * 0.5, weather_code: [0, 2, 3, 61, 45][i % 5],
      precip_prob_pct: (i * 13) % 100, cloud_cover_pct: (i * 17) % 100, wind_speed_ms: i % 4 === 0 ? null : 2.5 + i / 10, humidity_pct: 60 + (i % 9), visibility_m: 20000 - i * 100 });
  }
  return rows;
}
function energyLines(dayStartMs) {
  const rows = [];
  for (let q = 0; q < 60; q++) {
    rows.push({ ts: new RealDate(dayStartMs + q * 15 * 60_000).toISOString(), pvKwh: q > 30 ? 0.3 + q / 100 : 0, loadKwh: 0.21 + (q % 5) / 50,
      batteryChargeKwh: q % 3 ? 0.05 : 0, batteryDischargeKwh: q % 4 ? 0 : 0.08, importKwh: q < 25 ? 0.2 : 0, exportKwh: q > 40 ? 0.11 : 0 });
  }
  return rows;
}
function priceLines(dayStartMs) {
  const rows = [];
  for (let q = 0; q < 96; q += 1) {
    if (q % 11 === 5) continue;
    rows.push({ ts: new RealDate(dayStartMs + q * 15 * 60_000).toISOString(), marketPriceCtKwh: q % 13 === 0 ? 'x' : 8.123 + q / 7 });
  }
  return rows;
}
const dayStart = RealDate.UTC(2026, 11, 7, 23, 0, 0); // 08.12. 00:00 Berlin
const kpis = { pvKwh: 12.345, loadKwh: 20.05, importKwh: 9.94, exportKwh: 1.25, batteryChargeKwh: 4.44, batteryDischargeKwh: 3.96,
  selfConsumptionKwh: 11.09, exportRevenueEur: 0.987, avoidedImportGrossEur: 3.456, importCostEur: 2.5, netEur: -1.513, cycles: 0.4567 };
const familyScenarios = [
  { name: 'leer', now: NOW, cfg: {}, status: {} },
  {
    name: 'voll', now: NOW,
    cfg: { optimizer: { batteryCapacityWh: 77000 }, evcc: { dashboardLoadpoint: 2 }, integrations: { tesla: { enabled: true, name: 'Auto' } },
      family: { screensaver: { enabled: true, defaultTimeoutSec: 120 }, presence: { mode: 'x' }, weather: { detail: 'detailed', size: 'lg' } },
      userEnergyPricing: { pvPlants: [{ kwp: 9 }] } },
    status: {
      victron: { pvTotalW: 14321, pvPowerW: 9000, pvAcW: 5321, batteryPowerW: -2345, soc: 63.4, evPowerW: 3700, evSocPct: '55' },
      meter: { grid_total_w: 812, semantics: { positiveMeans: 'feed_in' } },
      costs: { netEur: -1.237, userImportPriceNowCtKwh: 31.4567, revenueEur: 0.5, costEur: -2.25 },
      epex: { data: [{ ts: dayStart, ct_kwh: 9.1 }, { ts: String(dayStart + H), ct_kwh: null }, { ts: 'x' }] },
    },
    capKwp: 12.5,
    forecast: { pv: { slots: [
      { start: '2026-12-08T09:00:00.000Z', powerW: 2000, confidence: 0.8 }, { start: '2026-12-08T09:15:00.000Z', pv_watts: 3500 },
      { ts: RealDate.UTC(2026, 11, 9, 11), powerW: 4100 }, { start: '2026-12-09T11:15:00.000Z', powerW: '5000', confidence: '0.3' },
      { start: 'kaputt', powerW: 7 }] },
      load: { slots: [{ start: '2026-12-08T10:00:00.000Z', powerW: 800 }, { start: '2026-12-08T10:15:00.000Z', powerW: 1200 }] } },
    optimizerStatus: { enabled: true, source: 'internal', lastRunAt: '2026-12-08T14:30:00.000Z', currentAction: 'hold',
      schedule: [{ action: 'grid_charging', ts: 1 }, { action: 'discharge', ts: RealDate.UTC(2026, 11, 8, 15) }] },
    epexNN: { current: { ct_kwh: 12.34 }, next: { ct_kwh: '13.5' }, todayMin: 41.234, todayMax: 211.999 },
    devices: [{ id: 'sh1', name: 'Heizung', powerW: 812.6, online: true, output: true, switchable: true, energyTodayWh: 1234 },
      { id: 2, powerW: 50, online: false, energyTodayWh: 'x' }, { name: 'ohne id' }, null, { id: 'm', name: '', powerW: -5, online: true, output: 'on' }],
    mqttTiles: [{ id: 't1', label: 'Pool', topic: 'pool/temp', unit: '°C', value: 24.5, lastSeen: NOW - 1000, online: true }],
    tesla: { state: { displayName: null, state: 'online', since: '2026-12-08T12:00:00Z', batteryLevel: 71, usableBatteryLevel: 70, estRangeKm: 312.4,
      ratedRangeKm: 330, chargingState: null, pluggedIn: true, chargeLimitSoc: 80, chargerPower: 11, insideTemp: 19.5, geofence: 'Zuhause' },
      lastUpdateAt: '2026-12-08T14:36:00.000Z' },
    evcc: { loadpoints: [{ id: 1, title: 'Garage', mode: 'pv' }, { id: 2, title: 'Hof', mode: 'now' }] },
    rules: [
      { source: 'forecast_optimizer', slotTs: NOW + 3 * H, slotEndTs: NOW + 3.25 * H, target: 'gridSetpointW', value: 5000 },
      { source: 'forecast_optimizer', slotTs: NOW - 0.1 * H, slotEndTs: NOW + 0.15 * H, target: 'gridSetpointW', value: '2500', closedLoopHold: true },
      { source: 'forecast_optimizer', slotTs: NOW - 2 * H, slotEndTs: NOW - H, target: 'gridSetpointW', value: 1 },
      { source: 'manual', slotTs: NOW, slotEndTs: NOW + H, target: 'minSocPct', value: 10 },
      { source: 'forecast_optimizer', slotTs: NOW + H, slotEndTs: NOW + 1.25 * H, target: 'minSocPct', value: 'x', enabled: false },
    ],
    weather: weatherRows(RealDate.UTC(2026, 11, 8, 5), 80),
    history: { day: { body: { kpis, charts: { dayEnergyLines: energyLines(dayStart), dayPriceLines: priceLines(dayStart) } } },
      month: { body: { kpis: { ...kpis, netEur: 41.6 } } }, year: { body: { kpis: { netEur: 'x', pvKwh: 3000.456 } } } },
    presence: { detected: true, source: 'loxone' },
  },
  {
    name: 'morgen-direkt', now: RealDate.UTC(2026, 6, 1, 6, 5, 0),
    cfg: { optimizer: { batteryCapacityWh: 10000 }, integrations: { tesla: { enabled: true } } },
    status: {
      victron: { pvTotalW: 3000, batteryPowerW: 1500, soc: 40, evPowerW: 5000 },
      meter: { grid_total_w: 2500, semantics: { positiveMeans: 'grid_import' } }, costs: { netEur: 2.5 }, epex: {},
    },
    tesla: { state: { state: 'asleep', chargingState: 'Disconnected', chargerPower: 0 }, lastUpdateAt: 0 },
    mainWallbox: { direct: true, type: 'easee', modes: ['off', 'now'], loadpoints: [{ id: 7, mode: 'now' }] },
    rules: [{ source: 'forecast_optimizer', slotTs: RealDate.UTC(2026, 6, 1, 7), slotEndTs: RealDate.UTC(2026, 6, 1, 7, 15), target: 'gridSetpointW', value: -300 }],
    history: { day: { body: { kpis: { pvKwh: 'x' } } } },
  },
  {
    name: 'abend-evcc-fehler', now: RealDate.UTC(2026, 2, 29, 19, 59, 0),
    cfg: { optimizer: {}, evcc: { dashboardLoadpoint: 9 } },
    status: { victron: { pvTotalW: 0, batteryPowerW: -50, soc: 0 }, meter: { grid_total_w: -400 }, costs: {} },
    optimizerStatus: { enabled: false },
    evcc: { throws: 'evcc weg' },
    mainWallbox: { direct: false, type: 'evcc', modes: ['off', 'pv', 'minpv', 'now'], loadpoints: [] },
    tesla: { throws: 'tesla weg' },
    weather: weatherRows(RealDate.UTC(2026, 2, 30, 5), 4),
  },
];

async function runFamily(sc) {
  NOW = sc.now;
  const logs = [];
  const ctx = {
    getCfg: () => sc.cfg,
    pushLog: (ev, d) => logs.push({ ev, d }),
    buildFallbackStatusPayload: () => JSON.parse(JSON.stringify(sc.status)),
    licenseService: sc.capKwp !== undefined ? { getCapKwp: () => sc.capKwp } : undefined,
    forecastService: sc.forecast !== undefined ? { buildForecastResponse: () => sc.forecast } : undefined,
    optimizerService: sc.optimizerStatus !== undefined ? { getStatus: () => sc.optimizerStatus } : undefined,
    epexNowNext: sc.epexNN !== undefined ? () => sc.epexNN : undefined,
    deviceService: sc.devices !== undefined ? { getDevices: () => sc.devices } : undefined,
    familyMqttTiles: sc.mqttTiles !== undefined ? { getTiles: () => sc.mqttTiles } : undefined,
    teslamateService: sc.tesla !== undefined ? {
      getState: () => { if (sc.tesla.throws) throw new Error(sc.tesla.throws); return sc.tesla.state; },
      lastUpdateAt: sc.tesla.lastUpdateAt,
    } : undefined,
    mainWallbox: sc.mainWallbox ? { isDirect: () => sc.mainWallbox.direct, loadpoints: () => sc.mainWallbox.loadpoints,
      type: () => sc.mainWallbox.type, state: () => ({ modes: sc.mainWallbox.modes }) } : undefined,
    evccIntegration: sc.evcc !== undefined ? { getLoadpoints: () => { if (sc.evcc.throws) throw new Error(sc.evcc.throws); return sc.evcc.loadpoints; } } : undefined,
    state: { schedule: { rules: sc.rules || [] }, forecast: { weather: { data: sc.weather || null } } },
    historyApi: sc.history ? { getSummary: async ({ view }) => sc.history[view] || null } : undefined,
  };
  const svc = createFamilyService(ctx);
  if (sc.presence) svc.setPresence(sc.presence);
  if (sc.history) {
    await svc.refreshTodayKpis();
    await new Promise((r) => setTimeout(r, 5));
  }
  const payload = svc.buildFamilyStatus();
  await new Promise((r) => setTimeout(r, 5));
  return { ...sc, expected: JSON.parse(JSON.stringify(payload)), presenceAfter: svc.getPresence(), logs };
}
out.family = [];
for (const sc of familyScenarios) out.family.push(await runFamily(sc));
NOW = RealDate.UTC(2026, 11, 8, 14, 37, 12);

// ── Familien-Kacheln (MQTT) ───────────────────────────────────────────────────────────────────────────────────
{
  const subs = new Map();
  const written = [];
  const cfg = { family: { mqttTiles: [
    { id: 'a', label: 'Pool', topic: 'pool/temp', unit: '°C', icon: '🔥' },
    { id: 'b', topic: 'wb/json', field: 'power', unit: 'W', color: '#F7B731' },
    { topic: 'plain/text' }, { id: 'd', topic: '  ', label: 'leer' }, { id: 'e', topic: 'aus/x', enabled: false },
    { id: 'f', topic: 'obj/nofield', unit: 5 },
  ] } };
  const hub = { subscribe: (p, h) => subs.set(p, h) };
  const ctx = { getCfg: () => cfg, pushLog: () => {}, telemetryStore: { writeSamples: async (rows) => written.push(rows) } };
  const t = createFamilyMqttTiles(hub, ctx);
  await t.start();
  const msgs = [['pool/temp', '24.5', 0], ['wb/json', '{"power": 3700, "x": 1}', 1000], ['plain/text', 'hallo', 2000], ['obj/nofield', '{"a":1}', 3000],
    ['pool/temp', ' 25 ', 400_000]];
  for (const [topic, payload, dt] of msgs) { NOW = RealDate.UTC(2026, 11, 8, 14) + dt; subs.get(topic)?.(topic, Buffer.from(payload)); }
  await new Promise((r) => setTimeout(r, 5));
  NOW = RealDate.UTC(2026, 11, 8, 14) + 400_500;
  out.familyTiles = { cfg, subscribed: [...subs.keys()], messages: msgs, now: NOW, tiles: t.getTiles(),
    written: written.map((rows) => rows.map((r) => ({ ...r, ts: r.ts.getTime() }))) };
  out.extractValue = [['1', null], ['"x"', null], ['true', null], ['{"v":2}', 'v'], ['{"v":null}', 'v'], ['{"v":2}', null], ['[1,2]', '0'],
    ['', null], ['  ', null], ['abc', null], ['0x10', null], ['1e3', null], ['null', null], ['{"v":{"w":1}}', 'v']]
    .map(([raw, field]) => ({ raw, field, out: t._extractValue(raw, field) ?? null }));
}

// ── HA-Discovery ──────────────────────────────────────────────────────────────────────────────────────────────
{
  out.haTables = { entities: haT.ENTITIES, controlEntities: haT.CONTROL_ENTITIES, device: haT.DEVICE_BLOCK, origin: haT.ORIGIN_BLOCK };
  const devices = [{ id: 'Shelly-1 Küche', name: 'Küche', output: true }, { id: 'x2', output: 'on' }, { id: '__', output: false }];
  const scheduled = [{ id: 'Spüler', name: 'Geschirr', kind: 'deferrable', endpoint: { type: 'mqtt_expose' } },
    { id: 'hz', kind: 'modulating', endpoint: { type: 'mqtt_expose' } }, { id: 'n', endpoint: { type: 'shelly' } }];
  const cases = [
    { cfg: { mqtt: { haDiscovery: { enabled: true } } }, sw: '1.0.12', devices: [], scheduled: [] },
    { cfg: { mqtt: { topicPrefix: 'haus', haDiscovery: { enabled: true, prefix: 'ha' } } }, sw: null, devices, scheduled },
    { cfg: { mqtt: { haDiscovery: { enabled: false } } }, sw: 'x', devices, scheduled },
  ];
  out.haDiscovery = cases.map((c) => {
    const pubs = [];
    const hub = { publish: (topic, payload, opts) => pubs.push({ topic, payload, opts }) };
    const n = ha.publishHaDiscoveryTopics(hub, () => c.cfg, c.sw, c.devices, c.scheduled);
    const clr = [];
    const n2 = ha.clearHaDiscoveryTopics({ publish: (topic, payload, opts) => clr.push({ topic, payload, opts }) }, () => c.cfg, c === cases[2] ? 'alt' : undefined, c.devices, c.scheduled);
    return { ...c, n, pubs, clearN: n2, clear: clr.map((p) => p.topic), count: ha.haDiscoveryEntityCount(c.devices, c.scheduled) };
  });
}

// ── Publisher ─────────────────────────────────────────────────────────────────────────────────────────────────
{
  const T0 = RealDate.UTC(2026, 11, 8, 14, 30);
  const pubCases = [
    { name: 'leer', cfg: {}, state: { schedule: {} } },
    { name: 'voll', cfg: { mqtt: { topicPrefix: 'dv', enabled: true }, optimizer: { primarySource: 'best', eosOptimizeEv: true, evPlanOnlyWhenPlugged: false, evTargetValue: '80', evEvccLoadpoint: 2 } },
      state: {
        meter: { grid_total_w: -1200, grid_l1_w: -400, grid_l2_w: null, ok: true },
        victron: { soc: 55.5, batteryPowerW: 3000, minSocPct: 10, pvTotalW: 8000, pvPowerW: 5000, updatedAt: T0 - 2000 },
        epex: { data: [{ startTs: T0 - 60_000, endTs: T0 + 840_000, price: 9.87 }] },
        optimizer: { source: 'eos', enabled: true, lastRunAt: '2026-12-08T14:00:00.000Z', rulesCount: '12', devicePlan: [{ id: 'd' }] },
        schedule: { rules: [
          { id: 'r1', source: 'forecast_optimizer', slotTs: T0 - 300_000, slotEndTs: T0 + 600_000, target: 'gridSetpointW', value: -2000, chargeReserveW: 1234.6, confidence: '0.7' },
          { id: 'r2', source: 'forecast_optimizer', slotTs: T0 + 600_000, slotEndTs: T0 + 1_500_000, target: 'gridSetpointW', value: -2000, chargeReserveW: 1234.6 },
          { id: 'r3', autoManaged: true, slotTs: T0 + 1_500_000, slotEndTs: T0 + 2_400_000, target: 'dcExportMode', value: 1, targetSocPct: 80 },
          { id: 'r4', source: 'small_market_automation', slotTs: T0 + 2_400_000, slotEndTs: T0 + 3_300_000, target: 'minSocPct', value: 20 },
          { id: 'r5', source: 'manual', slotTs: T0, slotEndTs: T0 + 900_000, target: 'gridSetpointW', value: 100 },
          { id: 'r6', source: 'forecast_optimizer', slotTs: T0 - 3_600_000, slotEndTs: T0 - 2_700_000, target: 'gridSetpointW', value: 0 },
        ], smallMarketAutomation: { lastOutcome: 'idle' } },
        energy: { importWh: 1000, exportWh: 2000, costEur: 0.3, revenueEur: 0.2 },
      },
      evMode: { kind: 'main', mode: 'pv' }, evStop: true,
      devices: [{ id: 'sh1', output: true }, { id: 'sh2', output: false }, { id: 'sh3' }] },
    { name: 'sma', cfg: { optimizer: { primarySource: 'eos' } },
      state: { optimizer: { enabled: false }, schedule: { smallMarketAutomation: { lastOutcome: 'charged', lastRunDate: '2026-12-08' } } },
      evMode: { kind: 'evcc', status: { loadpoints: [{ id: 1, mode: 'off' }, { id: 3, mode: 'now' }] } } },
    { name: 'gated', cfg: {}, state: { optimizer: { source: 'gated_no_license', error: 'x' }, schedule: {} } },
    { name: 'startend', cfg: { optimizer: { primarySource: 'x', evTargetMode: 'km', evTargetValue: 3 } }, state: { optimizer: { enabled: true, error: 'kaputt' }, schedule: {} } },
  ];
  out.publisher = pubCases.map((c) => {
    NOW = T0;
    const pubs = [];
    const hub = { connected: true, publish: (topic, payload, opts) => pubs.push({ topic, payload, opts }) };
    const ctx = {
      state: JSON.parse(JSON.stringify(c.state)), getCfg: () => c.cfg, pushLog: () => {}, now: () => T0,
      gate: undefined,
      mainWallbox: c.evMode?.kind === 'main' ? { state: () => ({ mode: c.evMode.mode }) } : undefined,
      evccIntegration: c.evMode?.kind === 'evcc' ? { getStatus: () => c.evMode.status } : undefined,
      eosEvccBridge: c.evStop ? { getOverride: () => ({ kind: 'stop' }) } : undefined,
      deviceService: c.devices ? { getDevices: () => c.devices } : undefined,
    };
    const p = createMqttPublisher(hub, ctx);
    p._publishOnce();
    return { ...c, now: T0, pubs: pubs.filter((x) => x.topic !== `${c.cfg.mqtt?.topicPrefix || 'dvhub'}/system/uptime_sec`) };
  });
}

// ── Befehle ───────────────────────────────────────────────────────────────────────────────────────────────────
{
  const cmdCases = [
    ['cmd/grid_setpoint_w', '-1500'], ['cmd/charge_current_a', '{"value": 12}'], ['cmd/min_soc_pct', 'abc'], ['cmd/max_discharge_w', ' '],
    ['cmd/emergency_stop', 'ON'], ['cmd/emergency_stop', 'vielleicht'], ['cmd/ev/optimize', 'true'], ['cmd/ev/only_when_plugged', '0'],
    ['cmd/ev/target_soc_pct', '85'], ['cmd/ev/mode', 'PV'], ['cmd/ev/mode', 'turbo'], ['cmd/ev/stop', 'ON'], ['cmd/ev/stop', 'off'],
    ['cmd/device/sh1', 'yes'], ['cmd/device/', 'ON'], ['cmd/device/sh2', 'x'], ['cmd/foo', '1'], ['cmd/', '1'], ['other/cmd/x', '1'],
    ['cmd/grid_setpoint_w', '100', { retain: true }],
  ];
  const runs = [];
  const variants = [
    { name: 'an', cfg: { mqtt: { topicPrefix: 'dv', haDiscovery: { enabled: true } }, optimizer: { evEvccLoadpoint: 0 }, evcc: { dashboardLoadpoint: 2 } }, pro: true, override: 'stop' },
    { name: 'ohne-pro', cfg: { mqtt: { topicPrefix: 'dv', haDiscovery: { enabled: true } } }, pro: false, override: null, noWallbox: true },
    { name: 'aus', cfg: { mqtt: { topicPrefix: 'dv', haDiscovery: { enabled: false } } }, pro: true },
    { name: 'lesemodus', cfg: { mqtt: { topicPrefix: 'dv', haDiscovery: { enabled: true } } }, pro: true, readOnly: true },
  ];
  for (const v of variants) {
    const prevRo = process.env.DVHUB_READ_ONLY;
    if (v.readOnly) process.env.DVHUB_READ_ONLY = '1'; else delete process.env.DVHUB_READ_ONLY;
    const calls = [];
    const logs = [];
    const ok = (x) => ({ ok: true, ...x });
    const ctx = {
      getCfg: () => v.cfg,
      pushLog: (ev, d, a) => logs.push({ ev, d, a: a ?? null }),
      licenseService: { isProActive: () => v.pro },
      applyManualControlWrite: async (a) => { calls.push(['manual', a]); return ok({ target: a.target }); },
      setEmergencyStop: async (a) => { calls.push(['estop', a]); return ok(); },
      applyEvConfigPatch: async (a) => { calls.push(['evpatch', a]); return ok(); },
      mainWallbox: v.noWallbox ? undefined : { setMode: async (m, lp) => { calls.push(['mode', m, lp]); return ok({ mode: m }); } },
      eosEvccBridge: v.noWallbox ? undefined : {
        setOverride: async (o) => { calls.push(['setOverride', o]); return ok(); },
        getOverride: () => (v.override ? { kind: v.override } : null),
        clearOverride: async () => { calls.push(['clearOverride']); return ok(); },
      },
      deviceService: v.noWallbox ? undefined : { setDeviceOutput: async (id, on) => { calls.push(['device', id, on]); return id === 'sh1' ? ok() : { ok: false, error: 'unknown_device' }; } },
    };
    const sub = createMqttCommandSubscriber({ subscribe: () => {} }, ctx);
    const results = [];
    for (const [suffix, payload, packet] of cmdCases) {
      calls.length = 0; logs.length = 0;
      const topic = suffix.startsWith('other') ? suffix : `dv/${suffix}`;
      await sub._handleMessage(topic, Buffer.from(payload), packet || { retain: false });
      results.push({ topic, payload, retain: packet?.retain === true, calls: JSON.parse(JSON.stringify(calls)), logs: JSON.parse(JSON.stringify(logs)) });
    }
    runs.push({ ...v, readOnlyMode: ro.isReadOnlyMode(), results });
    if (prevRo === undefined) delete process.env.DVHUB_READ_ONLY; else process.env.DVHUB_READ_ONLY = prevRo;
  }
  out.commands = runs;
}

process.stdout.write(JSON.stringify(out, null, 1) + '\n');
