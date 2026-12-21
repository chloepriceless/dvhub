// Spurschreiber um services/inverter/sungrow.js @84694cce. Alle Exporte bleiben; aufgezeichnet werden:
//   • je Aktuator (createSungrowEms) die Bausteine ('new'), jeder Aufruf von außen ('call') mit Eingängen (Uhr, Konfig-
//     und Zustands-Änderung seit dem letzten Aufruf, Merker-Dateien, Slave-Verbindung, _st-Eingriffe des Tests), allen
//     Bus-Operationen beider WR in Reihenfolge (Lesen mit Antwort, Schreiben mit Ergebnis, Warten), Rückgabe, Status,
//     Protokoll, ausgewählte _st-Felder und Merker-Dateien danach;
//   • Aufrufe der reinen Funktionen ('fn') mit Argumenten und Ergebnis (nur von außerhalb eines Aktuator-Aufrufs).
import fs from 'node:fs';
import { AsyncLocalStorage } from 'node:async_hooks';
import * as real from 'sg-real-sungrow';
import { monoNow as sharedMonoNow, monoStampOf } from 'sg-mono-clock';

export * from 'sg-real-sungrow';

const als = new AsyncLocalStorage();
const T = () => globalThis.__sgTrace.test();

// ---- Serialisierung ----------------------------------------------------------------------------------------------
function ser(v, seen = new Set()) {
  if (v === undefined) return undefined;
  if (v === null || typeof v === 'boolean' || typeof v === 'string') return v;
  if (typeof v === 'number') return Number.isFinite(v) ? v : (Number.isNaN(v) ? { $num: 'NaN' } : { $num: v > 0 ? 'Infinity' : '-Infinity' });
  if (typeof v === 'bigint') return Number(v);
  if (typeof v === 'function') return { $fn: true };
  if (v instanceof Error) return { $error: v.message, code: v.code ?? null };
  if (seen.has(v)) return { $cycle: true };
  seen.add(v);
  let out;
  if (Array.isArray(v)) out = v.map((x) => { const s = ser(x, seen); return s === undefined ? null : s; });
  else if (v instanceof Map) { out = {}; for (const [k, x] of v) { const s = ser(x, seen); if (s !== undefined) out[String(k)] = s; } }
  else if (v instanceof Set) out = [...v].map((x) => ser(x, seen));
  else { out = {}; for (const k of Object.keys(v)) { const s = ser(v[k], seen); if (s !== undefined) out[k] = s; } }
  seen.delete(v);
  return out;
}

const isObj = (x) => x && typeof x === 'object' && !Array.isArray(x);
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
/** Änderungen a → b als { set: [[pfad, wert]], del: [pfad] } (Felder rekursiv, Arrays als Ganzes). */
function diff(a, b, p = [], out = { set: [], del: [] }) {
  if (isObj(a) && isObj(b)) {
    for (const k of Object.keys(b)) {
      if (!(k in a)) out.set.push([[...p, k], b[k]]);
      else if (!same(a[k], b[k])) diff(a[k], b[k], [...p, k], out);
    }
    for (const k of Object.keys(a)) if (!(k in b)) out.del.push([...p, k]);
  } else if (!same(a, b)) out.set.push([p, b]);
  return out;
}
const emptyDiff = (d) => d.set.length === 0 && d.del.length === 0;

// Monotone Erzeuger-Marken der Felder, die der Aktuator liest, im Rust-Format container["$mono"][key] (P03-6).
const MONO_FIELDS = [[['victron', 'fieldUpdatedAt'], ['batteryPowerW', 'pvPowerW', 'selfConsumptionW']], [['meter'], ['updatedAt', 'sourceAt']], [['sungrowSecond'], ['updatedAt']]];
function stateSnap(state, statusKeys, mono) {
  const s = ser(state) || {};
  if (isObj(s.ctrl)) for (const k of statusKeys) delete s.ctrl[k];
  for (const [path, keys] of MONO_FIELDS) {
    let live = state; let copy = s;
    for (const k of path) { live = live?.[k]; copy = copy?.[k]; }
    if (!isObj(live) || !isObj(copy)) continue;
    for (const key of keys) {
      const m = monoStampOf(live, key, mono);
      if (m != null) (copy.$mono ||= {})[key] = m;
    }
  }
  return s;
}

const readFile = (p) => { try { return fs.readFileSync(p, 'utf8'); } catch { return null; } };
const ST_FIELDS = ['owns', 'ownMode', 'target', 'responseMs', 'lastMasterWrite', 'stopConfirmed', 'stopConfirmedAt', 'dev', 'limit', 'writeDay', 'startupResetPending', 'decision', 'endpointKey'];
const stSnap = (st) => { const o = {}; for (const k of ST_FIELDS) o[k] = ser(st[k]) ?? null; return o; };

// ---- Aktuator ----------------------------------------------------------------------------------------------------
const METHODS = ['applySetpoint', 'revoke', 'acceptSeq', 'tick', 'emergencyStop', 'applyDirectCommand', 'setDrivenRegulateMs', 'neutralize', 'stopUnowned', 'ownsControl', 'stopConfirmed', 'stopConfirmedAt', 'releaseControl', 'forceRelease', 'releasePending', 'releaseDue', 'retryRelease', 'status'];
const reg = new WeakMap(); // Aktuator-Objekt → Instanz
// Je Zustandsobjekt eine „Welt“ (ein Rig im Test): Konfig-/Zustands-Änderungen und Status gelten je Welt.
const worlds = new WeakMap();
function worldOf(test, state) {
  if (!state || typeof state !== 'object') return -1;
  if (!worlds.has(state) || worlds.get(state).test !== test) {
    test.worldN = (test.worldN || 0) + 1;
    worlds.set(state, { test, id: test.worldN - 1 });
  }
  return worlds.get(state).id;
}

export function createSungrowEms(opts = {}) {
  const test = T();
  test.inst ||= [];
  test.ctxs ||= {};
  const id = test.inst.length;
  const world = worldOf(test, opts.state);
  test.ctxs[world] ||= { cfg: null, state: null };
  const ctx = test.ctxs[world];
  const now = opts.now || (() => Date.now());
  const mono = opts.monoNow || opts.now || sharedMonoNow;
  const statusKey = opts.statusKey || 'sungrowEms';
  const statePath = opts.statePath || null;
  const writeDayPath = statePath && !opts.isSlave ? statePath.replace(/[^/]*$/, 'sungrow_ems_writeday.json') : null;
  const inst = { id, world, now, mono, statusKey, statePath, writeDayPath, st: null, lastSt: null, opts };
  test.inst.push(inst);
  const clk = () => ({ wall: now(), mono: mono() });
  // Uhren aller Instanzen nach einer Bus-Operation (ein Test kann die Uhr im Transport vorstellen)
  const clkAll = () => ({ c: test.inst.map((x) => [x.now(), x.mono()]) });
  const cur = () => als.getStore() || null;
  // Ändert der Test Zustand oder Konfig während eines Aufrufs (z. B. Not-Halt im Lese-Haken), steht die Änderung an
  // der Operation (je Welt).
  const midChange = (o) => {
    for (const x of test.inst) {
      const c = test.ctxs[x.world];
      if (!c || c.state == null || c.mark === o) continue;
      c.mark = o;
      const sk = test.inst.filter((y) => y.world === x.world).map((y) => y.statusKey);
      const st = stateSnap(x.opts.state, sk, x.mono);
      const ds = diff(c.state, st);
      if (!emptyDiff(ds)) { (o.st ||= {})[x.world] = ds; c.state = st; }
      const cf = ser(x.opts.getCfg ? x.opts.getCfg() : null);
      const dc = diff(c.cfg, cf);
      if (c.cfg != null && !emptyDiff(dc)) { (o.cfg ||= {})[x.world] = dc; c.cfg = cf; }
    }
  };
  const op = (o) => { const c = cur(); midChange(o); if (c) c.ops.push(o); else (test.stray ||= []).push({ ...o, i: id }); };

  const base = opts.transport;
  const transport = base && new Proxy(base, {
    get(t, k, r) {
      const v = Reflect.get(t, k, r);
      if (k === 'mbRequest') return async (conf) => {
        const o = { k: 'r', i: id, host: conf.host ?? null, port: conf.port ?? null, unit: conf.unitId ?? null, fc: Number(conf.fc), a: Number(conf.address), q: Number(conf.quantity ?? 1) };
        try { const regs = await v.call(t, conf); o.ok = Array.from(regs ?? []).map(Number); Object.assign(o, clkAll()); op(o); return regs; } catch (e) { o.err = String(e?.message ?? e); o.code = e?.code ?? null; Object.assign(o, clkAll()); op(o); throw e; }
      };
      if (k === 'mbWriteSingle' || k === 'mbWriteMultiple') return async (args) => {
        const o = { k: 'w', i: id, host: args.host ?? null, port: args.port ?? null, unit: args.unitId ?? null, fc: k === 'mbWriteSingle' ? 6 : 16, a: Number(args.address), v: k === 'mbWriteSingle' ? Number(args.value) : Array.from(args.values ?? []).map(Number) };
        try { const res = await v.call(t, args); Object.assign(o, clkAll()); op(o); return res; } catch (e) { o.err = String(e?.message ?? e); o.code = e?.code ?? null; o.errName = e?.name ?? null; Object.assign(o, clkAll()); op(o); throw e; }
      };
      return typeof v === 'function' ? v.bind(t) : v;
    },
  });
  const userLog = opts.pushLog || (() => {});
  const pushLog = (event, data, level) => {
    const c = cur();
    const e = { i: id, e: event, d: ser(data) ?? null, l: level ?? null };
    if (c) c.logs.push(e); else (test.strayLogs ||= []).push(e);
    return userLog(event, data, level);
  };
  const userSleep = opts.sleep || ((ms) => new Promise((r) => setTimeout(r, ms)));
  const sleep = async (ms) => { const r = await userSleep(ms); op({ k: 's', i: id, ms: Number(ms), ...clkAll() }); return r; };

  const slaveRef = opts.slaveActuator ? (reg.has(opts.slaveActuator) ? reg.get(opts.slaveActuator).id : 'fake') : null;
  const ext = {};
  for (const k of ['forcedHeartbeatPath', 'resolveForcedRunHeartbeatPath', 'writeDayMirror', 'forcedOwner', 'watchdogReleases', 'setWarning', 'watchdogInstalled', 'modbusHealth', 'gate']) {
    if (opts[k] != null) ext[k] = typeof opts[k] === 'string' ? opts[k] : (typeof opts[k] === 'function' ? 'fn' : 'obj');
  }
  const conn = () => { try { return opts.connOverride ? (ser(opts.connOverride()) ?? null) : undefined; } catch { return null; } };
  test.events.push({
    k: 'new', id, world, isSlave: opts.isSlave === true, realClock: !opts.now, statusKey, slave: slaveRef, ext, conn: conn(),
    transportType: base?.type ?? null, hasTransport: !!base, ...clk(),
    statePath: !!statePath, statePathId: statePath ? ((test.paths ||= []).includes(statePath) ? test.paths.indexOf(statePath) : test.paths.push(statePath) - 1) : null, stateFile: statePath ? readFile(statePath) : null, writeDayFile: writeDayPath ? readFile(writeDayPath) : null,
    readOnly: process.env.DVHUB_READ_ONLY === '1',
  });

  const ems = real.createSungrowEms({ ...opts, transport, pushLog, sleep });
  inst.st = ems._st;
  inst.lastSt = stSnap(ems._st);
  const statusKeys = () => test.inst.filter((x) => x.world === world).map((x) => x.statusKey);

  const pre = (m, args) => {
    const cfg = ser(opts.getCfg ? opts.getCfg() : null);
    const state = stateSnap(opts.state, statusKeys(), mono);
    const ev = { k: 'call', i: id, m, args: ser(args), ...clk(), readOnly: process.env.DVHUB_READ_ONLY === '1', ops: [], logs: [] };
    const file = globalThis.__sgTrace;
    if (file.cfgBase === undefined) file.cfgBase = cfg;
    ev.cfg = diff(ctx.cfg == null ? file.cfgBase : ctx.cfg, cfg);
    ev.state = ctx.state == null ? { set: [[[], state]], del: [] } : diff(ctx.state, state);
    if (emptyDiff(ev.cfg)) delete ev.cfg;
    if (emptyDiff(ev.state)) delete ev.state;
    ctx.cfg = cfg; ctx.state = state;
    // Uhren und Verbindungen aller Instanzen (der Master ruft den Slave)
    ev.clocks = test.inst.map((x) => ({ wall: x.now(), mono: x.mono() }));
    ev.conns = test.inst.map((x) => (x.opts.connOverride ? (() => { try { return ser(x.opts.connOverride()) ?? null; } catch { return null; } })() : undefined));
    ev.files = test.inst.map((x) => ({ state: x.statePath ? readFile(x.statePath) : null, writeDay: x.writeDayPath ? readFile(x.writeDayPath) : null }));
    // Eingriffe des Tests in _st seit dem letzten Aufruf
    const patches = {};
    for (const x of test.inst) {
      if (!x.st) continue;
      const nowSt = stSnap(x.st);
      const d = diff(x.lastSt, nowSt);
      if (!emptyDiff(d)) { patches[x.id] = nowSt; x.lastStAfter = nowSt; }
    }
    if (Object.keys(patches).length) ev.stPatch = patches;
    return ev;
  };
  const post = (ev, ret, err) => {
    if (err) ev.err = String(err?.message ?? err); else ev.ret = ser(ret) ?? null;
    // Status und _st nur der Instanzen, bei denen sich etwas geändert hat ({ id: Änderung zum letzten Stand })
    ev.status = {};
    for (const x of test.inst) {
      const v = ser(x.opts.state?.ctrl?.[x.statusKey]) ?? null;
      if (!same(v, x.lastStatus)) { ev.status[x.id] = diff(x.lastStatus ?? null, v); x.lastStatus = v; }
    }
    ev.stAfter = {};
    for (const x of test.inst) {
      if (!x.st) continue;
      const v = stSnap(x.st);
      if (!same(v, x.lastStAfter)) { ev.stAfter[x.id] = diff(x.lastStAfter ?? null, v); x.lastStAfter = v; }
      x.lastSt = v;
    }
    ev.filesAfter = test.inst.map((x) => ({ state: x.statePath ? readFile(x.statePath) : null, writeDay: x.writeDayPath ? readFile(x.writeDayPath) : null }));
    const ca = test.inst.map((x) => ({ wall: x.now(), mono: x.mono() }));
    if (!same(ca, ev.clocks)) ev.clocksAfter = ca;
    if (ev.filesAfter.every((f) => f.state == null && f.writeDay == null) && ev.files.every((f) => f.state == null && f.writeDay == null)) { delete ev.files; delete ev.filesAfter; }
    // Status steht im Zustand; damit der nächste Aufruf keine Änderung meldet, die nur der Status ist
    ctx.state = stateSnap(opts.state, statusKeys(), mono);
  };

  const out = { ...ems };
  for (const m of METHODS) {
    const orig = ems[m];
    if (typeof orig !== 'function') continue;
    out[m] = function (...args) {
      if (als.getStore()) return orig.apply(ems, args);
      const ev = pre(m, args);
      test.events.push(ev);
      if (test.inflight > 0) ev.concurrent = true;
      test.inflight = (test.inflight || 0) + 1;
      const done = () => { test.inflight -= 1; };
      return als.run(ev, () => {
        let r;
        try { r = orig.apply(ems, args); } catch (e) { done(); post(ev, undefined, e); throw e; }
        if (r && typeof r.then === 'function') return r.then((v) => { done(); post(ev, v); return v; }, (e) => { done(); post(ev, undefined, e); throw e; });
        done();
        post(ev, r);
        return r;
      });
    };
  }
  reg.set(out, inst);
  reg.set(ems, inst);
  return out;
}

// ---- reine Funktionen --------------------------------------------------------------------------------------------
const PURE = Object.keys(real).filter((k) => typeof real[k] === 'function' && k !== 'createSungrowEms' && k !== 'wire');
const wrapped = {};
for (const name of PURE) {
  wrapped[name] = function (...args) {
    const r = real[name].apply(this, args);
    if (!als.getStore()) {
      const t = T();
      t.fnSeen ||= new Set();
      const a = ser(args);
      const key = name + JSON.stringify(a);
      if (!t.fnSeen.has(key) && t.fnSeen.size < 2000) {
        t.fnSeen.add(key);
        const hasFn = JSON.stringify(a).includes('"$fn"');
        if (r && typeof r.then === 'function') r.then((v) => t.events.push({ k: 'fn', name, args: a, ret: ser(v) ?? null, async: true, hasFn }), () => {});
        else t.events.push({ k: 'fn', name, args: a, ret: ser(r) ?? null, hasFn });
      }
    }
    return r;
  };
}
export const {
  resolveSungrowControl, sungrowSocFloorBufferPct, sungrowMasterAloneAfterMs, decodeSungrowString, decodeSungrowInfoBlock,
  runningStateText, isSungrowEmergencyCharge, sungrowRealSocPct, sungrowDischargeFloorPct, sungrowChargeCeilPct,
  sungrowEffectivePowerW, decideEmsCommand, emsMatches, sungrowConfiguredRegulateMs, resolveSungrowEmsOptions, sungrowEmsConf,
  endpointKeyOf, resolveSecondInverter, sungrowWrAtLimit, socBalanceWeights, splitStrategyShares, secondInverterTelemetry,
  sungrowSystemSoc, sungrowReserveWh, sungrowHeadroomWh, splitSungrowPower, sungrowSocFloor, sungrowSystemTelemetry,
  sungrowSecondView, identifySungrow,
} = wrapped;
