// Gemeinsame Bausteine der Kompatibilitätstests: DVhubs echte EOS-Module laden,
// eine realistische DVhub-Konfiguration (Varianten: nur Akku, mit E-Auto, mit
// planbarem Gerät), Schein-Prognosen und den Ablauf wie im Betrieb
// (Abgleich → Prognose-Push → Lauf-Anstoß).
//
// Nichts hier spricht mit echten Geräten. DVhub wird nur gelesen
// (DVHUB_DIR, Standard ~/Projects/DVhub-release-110/dvhub).

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import zlib from 'node:zlib';
import { pathToFileURL } from 'node:url';

export const DVHUB = process.env.DVHUB_DIR || path.join(os.homedir(), 'Projects', 'DVhub-release-110', 'dvhub');
const mod = (p) => import(pathToFileURL(path.join(DVHUB, p)).href);

export function log(...a) { console.log(`[compat ${new Date().toISOString().slice(11, 19)}]`, ...a); }

/** DVhubs EOS-Module (unverändert aus dem DVhub-Baum). */
export async function loadDvhub() {
  const [remote, adapter, sync, bridge, trigger, monitor, caps] = await Promise.all([
    mod('services/optimizer/eos-remote.js'),
    mod('services/optimizer/eos-adapter.js'),
    mod('services/optimizer/eos-config-sync.js'),
    mod('services/optimizer/eos-forecast-bridge.js'),
    mod('services/optimizer/eos-run-trigger.js'),
    mod('services/optimizer/eos-monitor.js'),
    mod('services/optimizer/eos-capabilities.js'),
  ]);
  let version = null;
  try { version = JSON.parse(fs.readFileSync(path.join(DVHUB, 'package.json'), 'utf8')).version; } catch { /* egal */ }
  return {
    version,
    createEosRemoteFacade: remote.createEosRemoteFacade,
    createEosAdapter: adapter.createEosAdapter,
    setEosRemoteFacadeUrl: adapter.setEosRemoteFacadeUrl,
    resolveEosProxy: adapter.resolveEosProxy,
    createEosConfigSync: sync.createEosConfigSync,
    createEosForecastBridge: bridge.createEosForecastBridge,
    createEosRunTrigger: trigger.createEosRunTrigger,
    createEosMonitor: monitor.createEosMonitor,
    detectEosCapabilities: caps.detectEosCapabilities,
  };
}

export const VARIANTS = Object.freeze(['battery', 'ev', 'appliance']);

const SLOT = 900_000;
// Grob Europe/Berlin im Winter (UTC+1) — für die Form der Schein-Prognosen reicht das.
const localHour = (ms) => (new Date(ms).getUTCHours() + 1) % 24;

/**
 * Schein-Prognosedienst (Form von forecastService.buildForecastResponse):
 * PV 15-min, Last stündlich, Day-Ahead-Preise 15-min bis Ende des Folgetags.
 */
export function forecastService({ nowMs = () => Date.now() } = {}) {
  return {
    buildForecastResponse: async () => {
      const t0 = Math.floor(nowMs() / SLOT) * SLOT - 2 * 3600_000;
      // Day-Ahead: bis Mitternacht (lokal) des Folgetags.
      const d = new Date(nowMs() + 3600_000);
      const priceEnd = Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate() + 2) - 3600_000;
      const q = (until, f) => {
        const out = [];
        for (let ms = t0; ms < until; ms += SLOT) out.push({ start: new Date(ms).toISOString(), ...f(ms) });
        return out;
      };
      const pv = (ms) => {
        const h = localHour(ms) + new Date(ms).getUTCMinutes() / 60;
        return { powerW: h >= 8 && h <= 16 ? Math.round(4200 * Math.sin(((h - 8) / 8) * Math.PI)) : 0 };
      };
      const price = (ms) => {
        const h = localHour(ms);
        let ct = 9.5;
        if (h >= 6 && h <= 8) ct = 14.2;
        if (h >= 11 && h <= 14) ct = 5.1;
        if (h >= 17 && h <= 20) ct = 18.7;
        if (h >= 1 && h <= 4) ct = 7.8;
        return { ctKwh: ct + (new Date(ms).getUTCMinutes() / 15) * 0.1 };
      };
      const loadW = (h) => (h >= 18 && h <= 22 ? 900 : (h >= 7 && h <= 9 ? 700 : 380));
      return {
        pv: { slots: q(t0 + 62 * 3600_000, pv) },
        load: { slots: Array.from({ length: 62 }, (_, i) => ({ start: new Date(t0 + i * 3600_000).toISOString(), powerW: loadW(localHour(t0 + i * 3600_000)) })) },
        price: { slots: q(priceEnd, price) },
      };
    },
  };
}

/**
 * DVhub-Konfiguration (15-min-Raster, Akku 10 kWh, WR-Kurve über ctx,
 * Einspeisung zum Spotpreis). mode: 'local' (Fassade wie lokales EOS) oder 'remote'.
 */
export function makeCfg(variant, { mode = 'local', url = 'http://127.0.0.1:8503' } = {}) {
  const cfg = {
    timeZone: 'Europe/Berlin',
    optimizer: {
      batteryCapacityWh: 10000, maxChargeW: 5000, maxDischargeW: 5000, roundTripEfficiency: 0.9,
      hardFloorSocPct: 5,
      eosOptimizationIntervalSec: 900,
      // Klein halten, damit ein Referenzlauf gegen echtes EOS nicht ewig dauert.
      eosGeneticGenerations: 50,
      eosControlHorizonMaxHours: 12,
      tariff: { feedInMode: 'spot' },
      eosProxy: mode === 'remote'
        ? { enabled: true, mode: 'remote', url, remote: { endpoint: 'https://compute.dvhub.de', token: '', jobTimeoutMs: 600_000 } }
        : { enabled: true, mode: 'local', url, timeoutMs: 30_000 },
    },
  };
  if (variant === 'ev') {
    Object.assign(cfg.optimizer, { eosOptimizeEv: true, evCapacityWh: 60000, evMaxChargeW: 11000, evMinSocPct: 60 });
  }
  if (variant === 'appliance') {
    cfg.devices = [{
      id: 'dishwasher', name: 'Spülmaschine', schedulable: true, kind: 'deferrable', enabled: true,
      plan: { energyWh: 1500, durationH: 2, earliestStart: '09:00', deadline: '18:00' },
      endpoint: { type: 'mqtt_expose' },
    }];
  }
  return cfg;
}

/** DVhub-Kontext mit Live-Werten (Akku-SoC, ggf. Auto an evcc, WR-Kurve). */
export function makeCtx(variant, cfg, { pushLog = () => {} } = {}) {
  const state = { optimizer: { applianceCyclesToday: {} }, victron: { soc: 48, minSocPct: 5 }, meter: {} };
  const ctx = {
    getCfg: () => cfg, pushLog, state, forecastService: forecastService(),
    inverterCurve: {
      get: () => ({
        status: 'ok', pnomW: 5000, referenceEta: 0.95, referenceFrac: 0.3,
        points: [[0.05, 0.86], [0.1, 0.91], [0.2, 0.94], [0.3, 0.95], [0.5, 0.96], [0.8, 0.958], [1.0, 0.955]],
      }),
    },
  };
  if (variant === 'ev') {
    ctx.evccIntegration = {
      getLoadpoints: () => [{ id: 1, connected: true, vehicleSocPct: 35 }],
      getStatus: () => ({ lastPolledAt: Date.now() }),
    };
  }
  return ctx;
}

/**
 * Ablauf wie im Betrieb: Abgleich + Prognosen, dann ein Lauf über den
 * Lauf-Anstoß. Liefert die Bausteine für weitere Prüfungen.
 */
export async function driveDvhub(dv, ctx, { reason = 'compat' } = {}) {
  const { state } = ctx;
  const sync = await dv.createEosConfigSync(ctx).sync();
  const bridge = dv.createEosForecastBridge(ctx);
  ctx.eosForecastBridge = bridge;
  const push = await bridge.push();
  const adapter = dv.createEosAdapter(ctx);
  const monitor = dv.createEosMonitor({ isEnabled: () => true, getHealth: () => adapter.getHealth(), fetchSolution: (n) => adapter.getOptimizationSolution(n) });
  ctx.eosMonitor = monitor;
  const trigger = dv.createEosRunTrigger({
    isActive: () => true,
    getIntervalSec: () => 900,
    getSlotSec: () => 900,
    getHorizonHours: () => state.optimizer.eosControlHorizonH ?? null,
    collectSoc: () => bridge.socForRun(),
    // Antwort von POST /v1/optimize mitschneiden (Referenz für die Fassade).
    postOptimize: async (body, t) => {
      const r = await adapter.triggerOptimization(body, t);
      ctx.lastOptimizeBody = body;
      ctx.lastOptimize = r?.ok ? r.data : null;
      return r;
    },
    onSolution: () => monitor.notifySolutionReady(),
    state, pushLog: ctx.pushLog,
  });
  const run = await trigger.trigger(reason);
  return { sync, push, run, bridge, adapter, monitor, trigger };
}

/** Plan/Lösung so, wie DVhub sie weiterverarbeitet (für den Vergleich). */
export async function derivedSchedule(adapter, monitor) {
  const sol = await monitor.latestSolution();
  const sched = sol ? await adapter.pullSchedule({ solution: sol }) : null;
  const setpoints = sol ? await adapter.pullGridSetpoints(undefined, { solution: sol }) : null;
  return { sol, sched, setpoints };
}

export function writeJson(file, obj) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, `${JSON.stringify(obj, null, 2)}\n`);
}

/** Schein-Rechendienst für DVhubs Node-Fassade: fängt POST /v1/jobs (gzip) ab. */
function fakeService(captured) {
  const json = (status, obj) => new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });
  return async (url, init = {}) => {
    const p = new URL(url).pathname;
    if (init.method === 'POST' && p === '/v1/enroll') return json(200, { token: 'dves_compat', boxId: 'box-compat' });
    if (init.method === 'POST' && p === '/v1/jobs') {
      const raw = init.headers?.['Content-Encoding'] === 'gzip' ? zlib.gunzipSync(init.body) : init.body;
      captured.push(JSON.parse(Buffer.from(raw).toString('utf8')));
      return json(202, { id: `job_${captured.length}`, superseded: [] });
    }
    if (init.method === 'GET' && p.startsWith('/v1/jobs/')) {
      return json(200, {
        status: 'done',
        result: { optimize: {}, plan: { instructions: [] }, solution: { solution: { data: {} } }, runMs: 1, diagnostics: null },
      });
    }
    return json(404, { error: { code: 'not_found' } });
  };
}

/**
 * Derselbe DVhub-Ablauf gegen DVhubs Node-Fassade im Fernbetrieb (createEosRemoteFacade);
 * liefert den abgefangenen Auftrag an den Rechendienst (ohne Lizenz) und das Ergebnis des
 * Ablaufs. Lizenznachweis ist ein Platzhalter.
 */
export async function captureRemoteJob(dv, variant) {
  const captured = [];
  const cfg = makeCfg(variant, { mode: 'remote' });
  const ctx = makeCtx(variant, cfg);
  const facade = dv.createEosRemoteFacade({
    getCfg: () => cfg,
    getLicenceProof: () => ({ licenseKey: 'key/compat-placeholder', machineFile: 'compat-placeholder' }),
    saveToken: async (t, ep) => { cfg.optimizer.eosProxy.remote.token = t; cfg.optimizer.eosProxy.remote.tokenEndpoint = ep; },
    state: ctx.state, eosVersion: 'v0.4.0rc3', fetchImpl: fakeService(captured),
    proofEndpointTrusted: () => true,
  });
  try {
    dv.setEosRemoteFacadeUrl(await facade.start());
    if (dv.resolveEosProxy(cfg).mode !== 'remote') throw new Error('Fernbetrieb nicht aktiv');
    const drive = await driveDvhub(dv, ctx, { reason: `capture-${variant}` });
    const job = captured.length === 1 ? captured[0] : null;
    if (job) delete job.licence;
    return { job, jobs: captured.length, drive };
  } finally {
    await facade.stop();
    dv.setEosRemoteFacadeUrl(null);
  }
}
