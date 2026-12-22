// test/helpers/wallbox-limit-rig.js — Prüfstand für Leistungsgrenzen der Wallbox:
// echte Brücke, echte Hauptwallbox, echte Routen, echter MQTT-Subscriber, echte
// Treiber bzw. evcc-Anbindung. Nur Geräte und evcc-Server sind Attrappen.
import { createEosEvccBridge } from '../../services/optimizer/eos-evcc-bridge.js';
import { createMainWallbox } from '../../services/wallbox/main-wallbox.js';
import { createEvccAdapter } from '../../services/wallbox/adapters.js';
import { createEvccIntegration } from '../../evcc-integration.js';
import { createMqttCommandSubscriber } from '../../services/mqtt/command-subscriber.js';
import { createApiRoutes } from '../../routes-api.js';
import { setNotHaltProbe } from '../../services/emergency-stop/policy.js';
import { EEBUS_SKI, WALLBOX_DEVICES, localServer } from './wallbox-devices.js';

export const MAX_W = 11000; // 16 A dreiphasig
const T0 = Date.parse('2026-11-29T18:00:00Z');

/** evcc-Server: Modus, maxcurrent und Phasen je Ladepunkt. amps(id)/watts(id) = erlaubt. */
export async function evccServer(loadpoints = [{}]) {
  const lps = loadpoints.map((o) => ({
    mode: 'pv', maxCurrent: 16, minCurrent: 6, connected: true, phasesConfigured: 3, chargerPhases1p3p: false, pvPhases: 3, ...o,
  }));
  const d = { steps: [], fail: null, lps };
  // „now“ lädt mit allen möglichen Phasen, pv/minpv mit pvPhases.
  const active = (lp) => lp.phasesConfigured || (lp.mode === 'now' ? 3 : lp.pvPhases);
  d.amps = (id = 1) => (lps[id - 1].mode === 'off' ? 0 : lps[id - 1].maxCurrent);
  d.watts = (id = 1) => d.amps(id) * 230 * active(lps[id - 1]);
  const srv = await localServer((req, res, _raw) => {
    const m = /^\/api\/loadpoints\/(\d+)\/(mode|maxcurrent|phases)\/([\w.]+)$/.exec(req.url);
    if (m && req.method === 'POST') {
      const [, id, what, v] = m;
      const cmd = `${what}/${id}/${v}`;
      const fault = d.fail?.(cmd) ?? null;
      if (fault !== 'reject') {
        const lp = lps[Number(id) - 1];
        if (what === 'mode') lp.mode = v;
        else if (what === 'maxcurrent') lp.maxCurrent = Math.floor(Number(v));
        else lp.phasesConfigured = Number(v);
      }
      d.steps.push({ cmd, watts: lps.map((_, i) => d.watts(i + 1)) });
      if (fault === 'lost') { res.destroy(); return; }
      res.writeHead(fault === 'reject' ? 500 : 200);
      res.end('{}');
      return;
    }
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(JSON.stringify({ loadpoints: lps.map((lp, i) => ({ ...lp, phasesActive: active(lp), charging: d.amps(i + 1) > 0, chargePower: d.watts(i + 1) })) }));
  });
  d.cmds = (from = 0) => d.steps.slice(from).map((s) => s.cmd);
  return Object.assign(d, { url: `http://${srv.host}`, close: srv.close });
}

/**
 * @param {object} o
 * @param {string} [o.device]   Name aus WALLBOX_DEVICES (sonst evcc)
 * @param {object} [o.evcc]     evccServer()
 * @param {number|null} [o.cap] wirksame Grenze (W)
 */
export async function createRig({ device = null, evcc = null, cap = null, enabled = false, plan = 1, opt = {}, stores = {}, deps = {} } = {}) {
  let t = T0;
  const s = {
    cap, deviceCaps: {}, paused: false, maxStop: null, known: true, pro: true, enabled, plan, opt, logs: [],
    owned: stores.owned ?? null, override: stores.override ?? null, solution: null, type: null,
  };
  const devices = new Map();
  const addDevice = async (name) => {
    const d = (await WALLBOX_DEVICES[name]())(() => t);
    devices.set(d.type, d);
    d.adapter = d.makeAdapter();
    return d;
  };
  const dev = device ? await addDevice(device) : null;
  s.type = dev ? dev.type : 'evcc';
  const cfg = () => ({
    apiToken: null, corsAllowedOrigins: [], allowedHosts: [], security: { lanTrust: 'open' }, gridPositiveMeans: 'grid_import',
    mqtt: { haDiscovery: { enabled: true } }, evcc: { url: evcc?.url || '' },
    wallbox: { type: s.type, eebus: { ski: EEBUS_SKI }, ...(s.wallboxCfg || {}) },
    optimizer: {
      eosOptimizeEv: s.enabled, evEvccControl: s.enabled, evEvccLoadpoint: 1, evMaxChargeW: MAX_W, evPhases: 3, evMinCurrentA: 6,
      evStopMode: 'off', evPhaseSwitch: false, ...s.opt,
    },
  });
  const evccIntegration = createEvccIntegration({ getCfg: cfg, pushLog() {} });
  if (evcc) await evccIntegration.refresh();
  const getAdapter = (type) => devices.get(type)?.adapter ?? null;
  const solution = () => ({
    slotMinutes: 15, generatedAt: 'x',
    rows: Array.from({ length: 200 }, (_, i) => ({
      ts_utc: new Date(T0 + i * 900_000).toISOString(),
      evChargeFactor: typeof s.plan === 'function' ? s.plan(i) : s.plan,
    })),
  });
  const makeBridge = () => createEosEvccBridge({
    getCfg: cfg, now: () => t, isPaused: () => s.paused, isProActive: () => s.pro,
    getGridCapW: () => s.cap, getDeviceCapW: (id) => s.deviceCaps[id] ?? null, getEvMaxStop: () => s.maxStop,
    getLimitsKnown: () => s.known,
    getSolution: () => (s.solution ? s.solution() : Promise.resolve(solution())),
    getCharger: (_c, bc) => getAdapter(bc.charger) || createEvccAdapter(evccIntegration, () => bc.loadpoint, () => bc.stopMode),
    getEvccLoadpoints: () => evccIntegration.getLoadpoints(),
    getEvccPolledAt: () => null,
    pushLog: (e, data) => s.logs.push([e, data]),
    loadOverride: () => s.override, saveOverride: (o) => { s.override = o && structuredClone(o); },
    loadOwned: () => s.owned, saveOwned: (l) => { s.owned = l && structuredClone(l); s.onSave?.(l); },
    ...deps,
  });
  setNotHaltProbe(() => s.paused);
  const ctx = {
    state: {
      meter: {}, victron: {}, epex: { data: [] }, energy: {}, telemetry: {}, keepalive: { appPulse: {} }, log: [], ctrl: {},
      schedule: { rules: [], config: {}, active: {}, lastWrite: {}, manualOverride: {} },
    },
    getCfg: cfg, getRawCfg: cfg, getLoadedConfig: () => ({ exists: true, valid: true, needsSetup: false }), getAppVersion: () => ({ version: '0' }),
    controlValue: () => 'off', pushLog: (e, data) => s.logs.push([e, data]), telemetrySafeWrite() {}, needsSetup: () => false,
    expireLeaseIfNeeded() {}, epexNowNext: () => null, licenseService: { requirePro: () => true, isProActive: () => s.pro }, evccIntegration,
  };
  const r = {
    s, dev, evcc, cfg, ctx, evccIntegration, addDevice, getAdapter,
    get now() { return t; },
    advance(ms) { t += ms; },
    bridge: null,
    // Neustart von DVhub: neue Brücke und neue Treiber, gespeicherte Dateien bleiben.
    restart() {
      for (const d of devices.values()) d.adapter = d.makeAdapter();
      r.bridge = makeBridge();
      ctx.eosEvccBridge = r.bridge;
    },
    async tick(n = 1) {
      for (let i = 0; i < n; i += 1) { t += 30_000; if (evcc) await evccIntegration.refresh(); await r.bridge.tick(); }
    },
    async post(url, body, method = 'POST') {
      const req = {
        method, url, headers: { host: 'dvhub.test', 'content-type': 'application/json' }, socket: { remoteAddress: '192.168.1.20' },
        on(ev, cb) {
          if (ev === 'data' && body !== undefined) setTimeout(() => cb(Buffer.from(JSON.stringify(body))), 0);
          if (ev === 'end') setTimeout(() => cb(), 1);
          return req;
        },
        destroy() {}, resume() {},
      };
      const o = {};
      await createApiRoutes(ctx).handleRequest(req, { writeHead(c) { o.status = c; }, setHeader() {}, end(b) { o.body = String(b ?? ''); } }, new URL(url, 'http://dvhub.test'));
      try { o.json = JSON.parse(o.body); } catch { /* kein JSON */ }
      return o;
    },
    family: (mode, loadpoint = 1) => r.post('/api/family/evcc/mode', { loadpoint, mode }),
    async mqtt(mode) {
      const sub = createMqttCommandSubscriber({ subscribe() {}, publish() {}, connected: true }, ctx);
      await sub._handleMessage('dvhub/cmd/ev/mode', Buffer.from(mode));
    },
    async close() {
      setNotHaltProbe(null);
      for (const d of devices.values()) await d.close();
      if (evcc) await evcc.close();
    },
  };
  ctx.mainWallbox = createMainWallbox({
    getCfg: cfg, evccIntegration, chargerStatus: { fresh: () => null, raw: () => null }, getAdapter,
    getBridge: () => r.bridge,
  });
  r.restart();
  return r;
}

/** Erlaubte Leistung nach jedem Schritt; Schritte über der Grenze. */
export function stepsOver(dev, from, capW) {
  return dev.steps.slice(from).filter((x) => x.amps * 690 > capW).map((x) => `${x.cmd} → ${x.amps} A`);
}
