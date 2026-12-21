// H-Aufnahme der evcc-Brücke (P10): treibt Node `createEosEvccBridge` @84694cce durch Szenarien (JSON) mit
// Attrappen (evcc-API hinter dem echten `createEvccAdapter`, direkte Boxen als Objekt) und zeichnet jede
// Adapter-Grenze auf: Aufruf, Argumente, Rückrufe (proceed, beforeSetMode), Ergebnis, Ladepunkte danach; dazu
// pushLog, saveOwned/saveOverride, Ergebnis je Schritt und getStatus(). Nur im Prozess, kein Netz.
//
//   node driver.mjs <dvhub-Ordner> <szenarien.json> <ausgabe-Ordner>
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [, , DVHUB, SZEN, OUT] = process.argv;
const imp = (p) => import(pathToFileURL(path.join(DVHUB, p)).href);
const { createEosEvccBridge } = await imp('services/optimizer/eos-evcc-bridge.js');
const { createEvccAdapter } = await imp('services/wallbox/adapters.js');

const clone = (v) => (v === undefined ? null : JSON.parse(JSON.stringify(v)));
const fnSafe = (v) => JSON.parse(JSON.stringify(v, (k, x) => (typeof x === 'function' ? '$fn' : x)));

async function runScenario(sc) {
  const w = {
    clock: 0, cfg: {}, solution: null, gridCapW: null, deviceCaps: {}, loadpoints: [], polledAt: null,
    paused: false, limitsKnown: true, pro: true, maxStop: null, fail: {}, boxes: {}, commandResult: { ok: true },
    ...clone(sc.init || {})
  };
  const trace = [];
  const fail = (t, m) => {
    const q = w.fail?.[`${t}.${m}`] || w.fail?.[m];
    return Array.isArray(q) && q.length ? q.shift() : null;
  };
  const lpOf = (id) => w.loadpoints.find((l) => Number(l.id) === Number(id));
  const evccApi = {
    getStatus: () => ({ url: w.cfg?.evcc?.url || null }),
    getLoadpoints: () => w.loadpoints,
    async refresh() { return w.refreshOk !== false; },
    async setMaxCurrent(lp, a) { const f = fail('evcc', 'setMaxCurrent'); if (f) return f; const l = lpOf(lp); if (l) l.maxCurrentA = a; return { ok: true }; },
    async setMode(lp, m) {
      const f = fail('evcc', 'setMode'); if (f) return f;
      const l = lpOf(lp); if (l) { l.mode = m; l.charging = m === 'now' && l.connected === true; }
      return { ok: true };
    },
    async setPhases(lp, n) { const f = fail('evcc', 'setPhases'); if (f) return f; const l = lpOf(lp); if (l) l.phasesConfigured = n; return { ok: true }; },
  };
  function directBox(type) {
    const spec = w.boxes[type] || {};
    const st = spec.state || (spec.state = { connected: true, charging: false, currentA: null, powerW: 0, limitA: null });
    const ans = (m, dflt) => fail(type, m) || dflt;
    const b = {
      type,
      isConfigured: () => Boolean(w.cfg?.wallbox?.[type]?.host),
      async charge(a, o) {
        if (typeof o?.proceed === 'function' && o.proceed() !== true) return { ok: false, aborted: true, error: 'abgebrochen (Not-Halt oder strengere Grenze)' };
        const r = ans('charge', { ok: true }); if (r.ok) { st.charging = st.connected; st.currentA = a; st.powerW = st.connected ? Math.round(a * 230 * 3) : 0; } return r;
      },
      async stop() { const r = ans('stop', { ok: true }); if (r.ok) { st.charging = false; st.powerW = 0; } return r; },
      async release() { return ans('release', { ok: true }); },
      async status() { return ans('status', { ok: true, connected: st.connected, charging: st.charging, currentA: st.currentA, powerW: st.powerW }); },
    };
    const caps = spec.caps || [];
    if (caps.includes('limit')) b.limit = async (a, o) => { if (typeof o?.proceed === 'function' && o.proceed() !== true) return { ok: false, aborted: true, error: 'abgebrochen (Not-Halt oder strengere Grenze)' }; const r = ans('limit', { ok: true }); if (r.ok) st.limitA = a; return r; };
    if (caps.includes('unlimit')) b.unlimit = async () => { const r = ans('unlimit', { ok: true }); if (r.ok) st.limitA = null; return r; };
    if (caps.includes('limitState')) b.limitState = async ({ limitA }) => ans('limitState', { known: true, active: st.limitA === limitA });
    if (caps.includes('dvhubState')) b.dvhubState = async () => ans('dvhubState', { known: true, active: st.charging === true });
    if (caps.includes('setPhases')) b.setPhases = async () => ans('setPhases', { ok: true });
    if (caps.includes('restoreCurrent')) b.restoreCurrent = async () => ans('restoreCurrent', { ok: true });
    return b;
  }
  // Aufzeichnende Hülle um einen Roh-Adapter.
  function recorder(inner, label) {
    const rec = Object.create(null);
    rec.type = inner.type;
    rec.isConfigured = () => inner.isConfigured();
    if (inner.modeHook) rec.modeHook = true;
    let hook = null;
    Object.defineProperty(rec, 'beforeSetMode', { get: () => hook, set: (f) => { hook = f; }, enumerable: true });
    for (const m of ['charge', 'stop', 'release', 'status', 'limit', 'unlimit', 'limitState', 'dvhubState', 'setPhases', 'restoreCurrent']) {
      if (typeof inner[m] !== 'function') continue;
      rec[m] = async (...args) => {
        const entry = { t: label, m, args: fnSafe(args), hooks: [] };
        const a2 = args.map((x) => (x && typeof x === 'object' && typeof x.proceed === 'function'
          ? { ...x, proceed: () => { const v = x.proceed(); entry.hooks.push(['proceed', v]); return v; } } : x));
        if (inner.modeHook) inner.beforeSetMode = (mode) => { entry.hooks.push(['beforeSetMode', mode]); hook?.(mode); };
        trace.push(entry);
        let r;
        try { r = await inner[m](...a2); } catch (e) { entry.throws = e.message; entry.lps = clone(w.loadpoints); throw e; }
        entry.result = clone(r);
        entry.lps = clone(w.loadpoints);
        return r;
      };
    }
    return rec;
  }
  const bridge = createEosEvccBridge({
    getCfg: () => w.cfg,
    getSolution: async () => clone(w.solution),
    getCharger: (cfg, bc) => {
      const label = `${bc.charger}:${bc.loadpoint}:${bc.stopMode}`;
      const inner = bc.charger === 'evcc' ? createEvccAdapter(evccApi, () => bc.loadpoint, () => bc.stopMode) : directBox(bc.charger);
      return recorder(inner, label);
    },
    getGridCapW: () => w.gridCapW,
    getDeviceCapW: (id) => w.deviceCaps?.[id] ?? null,
    getEvccLoadpoints: () => w.loadpoints,
    getEvccPolledAt: () => w.polledAt,
    isProActive: () => w.pro,
    isPaused: () => w.paused,
    getLimitsKnown: () => w.limitsKnown,
    getEvMaxStop: () => clone(w.maxStop),
    pushLog: (event, data, level) => trace.push({ log: event, data: clone(data ?? null), ...(level ? { level } : {}) }),
    now: () => w.clock,
    loadOverride: () => clone(w.override ?? null),
    saveOverride: (ov) => trace.push({ save: 'override', value: clone(ov) }),
    loadOwned: () => clone(w.owned ?? null),
    saveOwned: (list) => trace.push({ save: 'owned', value: clone(list) }),
  });
  const out = [];
  for (const [i, st] of (sc.steps || []).entries()) {
    trace.length = 0;
    let result = null;
    if (st.set) Object.assign(w, clone(st.set));
    if (st.advance) w.clock += st.advance;
    if (st.lp) for (const [id, patch] of Object.entries(st.lp)) Object.assign(lpOf(id) || {}, patch);
    if (st.box) for (const [t, patch] of Object.entries(st.box)) { w.boxes[t] = w.boxes[t] || {}; w.boxes[t].state = { ...(w.boxes[t].state || {}), ...patch }; }
    if (st.call) {
      const c = st.call;
      try {
        if (c === 'tick') result = await bridge.tick({ force: st.force === true });
        else if (c === 'apply') result = await bridge.apply();
        else if (c === 'limitsChanged') result = await bridge.limitsChanged();
        else if (c === 'setOverride') result = await bridge.setOverride(st.args || {});
        else if (c === 'clearOverride') result = await bridge.clearOverride();
        else if (c === 'emergencyStop') result = await bridge.emergencyStop();
        else if (c === 'gridCapBoundW') result = bridge.gridCapBoundW();
        else if (c === 'chargerSteerable') result = bridge.chargerSteerable();
        else if (c === 'hasPendingRestore') result = bridge.hasPendingRestore();
        else if (c === 'getOverride') result = bridge.getOverride();
        else if (c === 'manualMode') {
          result = await bridge.manualMode({
            mode: st.mode, loadpoint: st.loadpoint ?? null,
            command: async (opts) => {
              const entry = { t: 'command', m: st.mode, args: [], hooks: [] };
              trace.push(entry);
              if (typeof opts?.proceed === 'function') entry.hooks.push(['proceed', opts.proceed()]);
              const lp = lpOf(st.loadpoint ?? w.cfg?.optimizer?.evEvccLoadpoint ?? 1);
              if (lp && (w.cfg?.wallbox?.type || 'evcc') === 'evcc') { lp.mode = st.mode; lp.charging = st.mode === 'now' && lp.connected === true; }
              const r = clone(w.commandResult);
              entry.result = r;
              entry.lps = clone(w.loadpoints);
              return r;
            }
          });
        } else throw new Error(`unbekannter Aufruf ${c}`);
      } catch (e) { result = { $throws: e.message }; }
    }
    out.push({ step: i, result: clone(result), trace: clone(trace), status: clone(bridge.getStatus()) });
  }
  return out;
}

const scenarios = JSON.parse(fs.readFileSync(SZEN, 'utf8'));
fs.mkdirSync(OUT, { recursive: true });
let n = 0;
for (const sc of scenarios) {
  const steps = await runScenario(sc);
  fs.writeFileSync(path.join(OUT, `${sc.name}.json`), JSON.stringify({ format: 'dvhub.p10-bridge-h/1', node: '84694cce', scenario: sc, steps }, null, 1) + '\n');
  n += 1;
}
console.log(`${n} Szenarien aufgezeichnet`);
