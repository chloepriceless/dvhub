#!/usr/bin/env node
// Spur des Netzanschluss-Wächters (`createGridConnectionGuard`, services/grid-connection/index.js @84694cce) aus der
// echten Node-Testsuite – Vergleichsgrundlage für `crates/dvhub-grid/tests/gc_service_trace.rs`. Aufbau wie
// ps-trace.mjs: je Dienst eine Sitzung, je Einstieg von außen ein Ereignis (Methoden inkl. `batteryAssist.*`,
// Rückfalltakt, asynchrone Fortsetzungen von applyControlTarget/Wallbox-Brücke). Datei-Zugriffe auf den Merker der
// Akku-Hilfe (`gridConnectionAssistPath`) laufen über `__fs` und stehen in der Spur. Je Ereignis danach `_state`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/gc-trace.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out <datei> [--max-gross 8]
//
// `--dvhub` muss ein Wegwerf-Worktree sein (node_modules per Symlink), nie der Arbeitsbaum.

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SELF = fileURLToPath(import.meta.url);
const TARGET = '/services/grid-connection/index.js';

// ── Rolle 1: Loader ──────────────────────────────────────────────────────────

const EDITS = [
  ["      if (st.assist) atomicWriteControlState(p, { valueW: st.assist.valueW, baseW: st.assist.baseW, since: st.assist.since });\n      else if (!st.assistRestore) fs.rmSync(p, { force: true });",
    "      if (st.assist) __fs(ctx, 'write', { valueW: st.assist.valueW, baseW: st.assist.baseW, since: st.assist.since }, () => atomicWriteControlState(p, { valueW: st.assist.valueW, baseW: st.assist.baseW, since: st.assist.since }));\n      else if (!st.assistRestore) __fs(ctx, 'rm', null, () => fs.rmSync(p, { force: true }));"],
  ["      const saved = JSON.parse(fs.readFileSync(ctx.gridConnectionAssistPath, 'utf8'));",
    "      const saved = JSON.parse(__fs(ctx, 'read', null, () => fs.readFileSync(ctx.gridConnectionAssistPath, 'utf8')));"],
  ["    Promise.resolve(ctx.applyControlTarget('maxDischargeW', value, source))\n      .then((res) => {",
    "    Promise.resolve(ctx.applyControlTarget('maxDischargeW', value, source))\n      .then((res) => __enter(ctx, 'assist_done', [res], () => {"],
  ["        persistAssist();\n      })\n      .catch((e) => log('grid_connection_error', { phase: 'assist', error: e?.message || String(e) }, 'warn'))\n      .finally(() => {\n        assistWriting = false;\n        if (assistDirty) { assistDirty = false; enforceAssist({ force: true }); }\n      });",
    "        persistAssist();\n      }))\n      .catch((e) => __enter(ctx, 'assist_fail', [String(e?.message || e)], () => log('grid_connection_error', { phase: 'assist', error: e?.message || String(e) }, 'warn')))\n      .finally(() => __enter(ctx, 'assist_end', [], () => {\n        assistWriting = false;\n        if (assistDirty) { assistDirty = false; enforceAssist({ force: true }); }\n      }));"],
  ["      .catch((e) => log('grid_connection_error', { phase: 'reassert_setpoint', error: e?.message || String(e) }, 'warn'));",
    "      .catch((e) => __enter(ctx, 'reassert_fail', [String(e?.message || e)], () => log('grid_connection_error', { phase: 'reassert_setpoint', error: e?.message || String(e) }, 'warn')));"],
  ["      Promise.resolve(ctx.eosEvccBridge?.apply?.())\n        .then((r) => {",
    "      Promise.resolve(ctx.eosEvccBridge?.apply?.())\n        .then((r) => __enter(ctx, 'wallbox_done', [r], () => {"],
  ["        })\n        .catch((e) => log('grid_connection_error', { phase: 'wallbox', error: e?.message || String(e) }, 'warn'));",
    "        }))\n        .catch((e) => __enter(ctx, 'wallbox_fail', [String(e?.message || e)], () => log('grid_connection_error', { phase: 'wallbox', error: e?.message || String(e) }, 'warn')));"],
  ['    st.assistRestore.at ??= Date.now();', '    st.assistRestore.at ??= __wall(ctx);'],
  ["      timer = safeInterval('grid-connection.fallback', () => {\n        if (lastTickMono == null || mono() - lastTickMono >= FALLBACK_TICK_MS - 500) tick();\n      }, FALLBACK_TICK_MS);",
    "      timer = safeInterval('grid-connection.fallback', () => __enter(ctx, 'interval', [], () => {\n        if (lastTickMono == null || mono() - lastTickMono >= FALLBACK_TICK_MS - 500) tick();\n      }), FALLBACK_TICK_MS);"],
];

export async function resolve(specifier, context, next) {
  return next(specifier, context);
}

export async function load(url, context, next) {
  const rec = pathToFileURL(SELF).href + '?recorder';
  if (url.endsWith(TARGET)) {
    const orig = `${url}?orig`;
    return {
      format: 'module',
      shortCircuit: true,
      source: `export * from ${JSON.stringify(orig)};\n`
        + `import { createGridConnectionGuard as __orig } from ${JSON.stringify(orig)};\n`
        + `import { wrapService } from ${JSON.stringify(rec)};\n`
        + 'export function createGridConnectionGuard(ctx, deps) { return wrapService(__orig, ctx, deps); }\n',
    };
  }
  if (url.endsWith(`${TARGET}?orig`)) {
    const r = await next(url, context);
    let src = String(r.source);
    for (const [a, b] of EDITS) {
      if (src.split(a).length !== 2) throw new Error(`gc-trace: Stelle nicht eindeutig: ${a.slice(0, 60)}`);
      src = src.replace(a, b);
    }
    src = `import { __enter, __fs, __wall } from ${JSON.stringify(rec)};\n${src}`;
    return { format: 'module', shortCircuit: true, source: src };
  }
  if (url.endsWith('/services/mono-clock.js')) {
    // Marken der Erzeuger (A24/A26) gehören an die Uhr des Verbrauchers; die Aufzeichnung umhüllt die Uhr des
    // Wächters – die Hülle gilt als dieselbe Uhr (`__orig`). monoStampOf/monoStampAge melden ihr Ergebnis an die Spur.
    const r = await next(url, context);
    let src = String(r.source);
    const edits = [
      ['  if (!e || e.clock !== clock) return null;', '  if (!e || (e.clock !== clock && e.clock !== clock?.__orig)) return null;'],
      ['export function monoStampOf(container, key, clock = monoNow) {\n  const e = validMark(container, key, clock);\n  return e ? e.m : null;\n}',
        'export function monoStampOf(container, key, clock = monoNow) {\n  const e = validMark(container, key, clock);\n  const v = e ? e.m : null;\n  globalThis.__gcStamp?.(\'of\', container, key, v);\n  return v;\n}'],
      ['export function monoStampAge(container, key, clock = monoNow) {\n  const m = monoStampOf(container, key, clock);\n  return m == null ? null : clock() - m;\n}',
        'export function monoStampAge(container, key, clock = monoNow) {\n  const e = validMark(container, key, clock);\n  const v = e == null ? null : (clock?.__orig ?? clock)() - e.m;\n  globalThis.__gcStamp?.(\'age\', container, key, v);\n  return v;\n}'],
    ];
    for (const [a, b] of edits) {
      if (src.split(a).length !== 2) throw new Error(`gc-trace: mono-clock-Stelle nicht eindeutig: ${a.slice(0, 60)}`);
      src = src.replace(a, b);
    }
    return { format: 'module', shortCircuit: true, source: src };
  }
  return next(url, context);
}

// ── Rolle 2: Aufzeichnung ────────────────────────────────────────────────────

const REC = Symbol.for('dvhub.gc.rec');
const RAW = Symbol.for('dvhub.gc.raw');
const enc = (v) => {
  if (v === undefined) return { $undefined: true };
  try {
    return JSON.parse(JSON.stringify(v, (k, x) => {
      if (x === undefined) return { $undefined: true };
      if (typeof x === 'number' && !Number.isFinite(x)) return { $num: String(x) };
      if (typeof x === 'function') return { $fn: true };
      if (x && typeof x.then === 'function') return { $promise: true };
      if (x instanceof Map) return { $map: [...x] };
      return x;
    }));
  } catch (e) { return { $unserializable: String(e?.message || e) }; }
};
// Objekt-Eigenschaften mit undefined fallen in JSON.stringify sonst weg: in Arrays kommen sie als $undefined.
const KNOWN = ['evccIntegration.getStatus', 'chargerStatus.fresh', 'eosEvccBridge', 'eosEvccBridge.getOverride',
  'eosEvccBridge.apply', 'licenseService.isProActive', 'mypvRegulator', 'mypvRegulator.getStatus', 'eebus.consumptionDevices',
  'p14a.update', 'eosConfigSync.sync', 'applyControlTarget', 'telemetrySafeWrite', 'telemetryStore.writeControlEvent',
  'gridConnectionAssistPath', 'pushLog'];
let seq = 0;
let monoNowDefault = null;

function pick(o, keys) {
  const out = {};
  for (const k of keys) if (o && Object.prototype.hasOwnProperty.call(o, k)) out[k] = o[k];
  return out;
}

let CUR = null; // Sitzung, deren Ereignis gerade läuft
function label(raw, container) {
  const st = raw?.state || {};
  const v = st.victron || {};
  const cands = [['meter', st.meter], ['victron.fieldUpdatedAt', v.fieldUpdatedAt], ['victron.fieldSourceAt', v.fieldSourceAt],
    ['gridVoltage', st.gridVoltage]];
  for (const sec of ['lastWrite', 'active']) {
    for (const [k, o] of Object.entries(st.schedule?.[sec] || {})) cands.push([`schedule.${sec}.${k}`, o]);
  }
  for (const [n, o] of cands) if (o && o === container) return n;
  return '?';
}
globalThis.__gcStamp = (op, container, key, v) => {
  const s = CUR;
  if (!s || !s.cur() || s.inCb > 0) return; // Marken fremder Module in Rückrufen gehören nicht zum Wächter
  const where = s.evccBox === container ? 'evcc' : label(s.raw, container);
  s.ext({ stamp: op, at: `${where}.${key}`, result: v == null ? null : v });
};

export function __wall(ctx) {
  const v = Date.now();
  ctx?.[REC]?.ext({ clock: 'wall', result: v });
  return v;
}

export function __fs(ctx, op, data, fn) {
  const s = ctx?.[REC];
  if (!s) return fn();
  const e = { cb: `fs.${op}`, args: data == null ? [] : [enc(data)] };
  s.ext(e);
  try { const r = fn(); if (op === 'read') e.result = enc(r); return r; } catch (err) { e.throws = String(err?.message || err); throw err; }
}

export function __enter(ctx, kind, args, fn) {
  const s = ctx?.[REC];
  if (!s) return fn();
  return s.event(kind, args, fn);
}

export function wrapService(orig, ctx, deps = {}) {
  const out = process.env.GC_OUT;
  const raw = ctx;
  const session = { src: path.relative(process.cwd(), process.argv[1] || ''), events: [], stray: [] };
  let cur = null;
  let svc = null;
  const ext = (e) => { if (cur) cur.ext.push(e); else session.stray.push(e); };
  session.ext = ext;
  session.cur = () => cur;
  session.raw = raw;
  const wrapFn = (label, f, thisArg) => function (...a) {
    const e = { cb: label, args: a.map(enc) };
    ext(e);
    session.inCb = (session.inCb || 0) + 1;
    try {
      const r = f.apply(thisArg, a);
      session.inCb -= 1;
      e.result = enc(r);
      if (r && typeof r.then === 'function') {
        return r.then((v) => { e.resolved = enc(v); return v; }, (err) => { e.rejected = String(err?.message || err); throw err; });
      }
      if (label === 'evccIntegration.getStatus') session.evccBox = r;
      return r;
    } catch (err) { session.inCb -= 1; e.throws = String(err?.message || err); throw err; }
  };
  const objProxy = (label, o) => (o && typeof o === 'object' ? new Proxy(o, {
    get(t, k, rcv) {
      const v = Reflect.get(t, k, rcv);
      if (typeof k !== 'string') return v;
      if (v && typeof v === 'object' && label === 'gridConnection' && k === 'batteryAssist') return objProxy('batteryAssist', v);
      if (typeof v !== 'function') return v;
      return wrapFn(`${label}.${k}`, v, t);
    },
  }) : o);
  const pctx = new Proxy(raw, {
    get(t, k, rcv) {
      if (k === REC) return session;
      if (k === RAW) return t;
      const v = Reflect.get(t, k, rcv);
      if (k === 'state' || typeof k !== 'string') return v;
      if (k === 'getCfg' || k === 'getRawCfg') return v;
      if (k === 'pushLog' && typeof v === 'function') return wrapFn('pushLog', v, t);
      if (typeof v === 'function') return wrapFn(k, v, t);
      return objProxy(k, v);
    },
  });
  const d = { ...deps };
  const nowOrig = deps.now || (() => Date.now());
  d.now = () => { const v = nowOrig(); ext({ clock: 'now', result: enc(v) }); return v; };
  const monoOrig = typeof deps.monoNow === 'function' ? deps.monoNow
    : (typeof deps.now === 'function' && deps.now !== Date.now ? deps.now : monoNowDefault);
  d.monoNow = () => { const v = monoOrig(); ext({ clock: 'mono', result: enc(v) }); return v; };
  d.monoNow.__orig = monoOrig;
  const st = () => {
    const s = raw.state;
    if (!s || typeof s !== 'object') return enc(s);
    return enc(s);
  };
  const has = () => KNOWN.filter((p) => {
    if (p === 'gridConnection.batteryAssist') return typeof raw.gridConnection?.batteryAssist?.request === 'function';
    if (p === 'eosEvccBridge' || p === 'mypvRegulator') return Boolean(raw[p]);
    if (p === 'gridConnectionAssistPath') return Boolean(raw[p]);
    if (!p.includes('.')) return typeof raw[p] === 'function';
    const [a, b] = p.split('.'); return typeof raw[a]?.[b] === 'function';
  });
    session.event = (kind, args, fn) => {
    if (cur) {
      // verschachtelt (ein Test-Stub ruft den Dienst aus einem Rückruf): eigene Aufrufliste im äußeren Ereignis
      const outer = cur;
      const n = { nested: kind, args: args.map(enc), ext: [] };
      outer.ext.push(n);
      cur = n;
      try { const r = fn(); n.result = enc(r); return r; } finally { cur = outer; }
    }
    const cfg = typeof raw.getCfg === 'function' ? raw.getCfg() : undefined;
    const e = { m: kind, args: args.map(enc), cfg: enc(cfg), state: st(), has: has(), ext: [] };
    // Ein Test hat `_state` von außen verändert (kein Einstieg in den Dienst): markieren, der Abspieltest hört dort auf.
    if (svc && session.lastSt != null && JSON.stringify(enc(svc._state)) !== session.lastSt) e.stOutside = true;
    cur = e;
    const prevCur = CUR;
    CUR = session;
    let r, err = null;
    try { r = fn(); } catch (x) { err = x; }
    const finish = () => {
      if (cur === e) cur = null;
      CUR = prevCur;
      const s = raw.state || {};
      e.st = enc(svc?._state ?? null);
      // Reine Abfragen ohne Uhr als Zusatzprüfung je Ereignis (direkt am Dienst, kein eigenes Ereignis).
      if (svc) { e.pr = enc(svc.persistedRestoreW()); e.floor = enc(svc.dischargeFloorW()); }
      session.lastSt = JSON.stringify(e.st);
      session.events.push(e);
    };
    if (err) { e.throws = String(err?.message || err); finish(); throw err; }
    if (r && typeof r.then === 'function') {
      e.async = true;
      return r.then((v) => { e.result = enc(v); finish(); return v; }, (x) => { e.rejected = String(x?.message || x); finish(); throw x; });
    }
    e.result = enc(r);
    finish();
    return r;
  };
  svc = session.event('create', [], () => orig(pctx, d));
  session.lastSt = JSON.stringify(enc(svc._state));
  const api = {};
  for (const [name, v] of Object.entries(svc)) {
    if (name === 'batteryAssist' && v && typeof v === 'object') {
      api.batteryAssist = {};
      for (const [k, f] of Object.entries(v)) api.batteryAssist[k] = (...a) => session.event(`batteryAssist.${k}`, a, () => f(...a));
      continue;
    }
    api[name] = typeof v === 'function' ? (...a) => session.event(name, a, () => v(...a)) : v;
  }
  if (out) process.on('exit', () => {
    for (const k of ['event', 'ext', 'cur', 'raw', 'lastSt', 'inCb', 'evccBox']) delete session[k];
    fs.appendFileSync(path.join(out, `${process.pid}.jsonl`), JSON.stringify(session) + '\n');
  });
  return api;
}

export async function initHelpers(dvhub) {
  ({ monoNow: monoNowDefault } = await import(pathToFileURL(path.join(dvhub, 'services/mono-clock.js')).href));
}

// ── Rolle 3: Läufer ──────────────────────────────────────────────────────────

function compact(s) {
  let lastCfg = null, lastState = null, lastHas = null;
  for (const e of s.events) {
    const c = JSON.stringify(e.cfg); if (c === lastCfg) delete e.cfg; else lastCfg = c;
    const t = JSON.stringify(e.state); if (t === lastState) delete e.state; else lastState = t;
    const h = JSON.stringify(e.has); if (h === lastHas) delete e.has; else lastHas = h;
    if (!e.ext.length) delete e.ext;
  }
  if (!s.stray.length) delete s.stray;
}

function main() {
  const a = process.argv.slice(2);
  const opt = (k, d) => { const i = a.indexOf(k); return i >= 0 ? a[i + 1] : d; };
  const dvhub = path.resolve(opt('--dvhub'));
  const outFile = path.resolve(opt('--out'));
  const maxBytes = Number(opt('--max-bytes', '600000'));
  // Zufallsläufe (paragraph14a-wallbox-zuerst-senken, 101 Seeds à ~1 MB): nur die ersten --max-gross (Sortierfolge)
  const maxBig = Number(opt('--max-gross', '8'));
  let big = 0;
  const files = ['test', 'test/api'].flatMap((dir) => fs.readdirSync(path.join(dvhub, dir))
    .filter((f) => f.endsWith('.test.js') && /createGridConnectionGuard|gridConnection\b|grid-connection/.test(fs.readFileSync(path.join(dvhub, dir, f), 'utf8')))
    .sort().map((f) => `${dir}/${f}`));
  const raw = fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'gc-raw-'));
  const reg = path.join(raw, 'register.mjs');
  fs.writeFileSync(reg, `import { register } from 'node:module';\nimport { initHelpers } from ${JSON.stringify(pathToFileURL(SELF).href + '?recorder')};\nregister(${JSON.stringify(pathToFileURL(SELF).href)});\nawait initHelpers(${JSON.stringify(dvhub)});\n`);
  const r = spawnSync(process.execPath, ['--test', '--test-concurrency=4', '--import', reg, ...files], {
    cwd: dvhub, env: { ...process.env, GC_OUT: raw, DVHUB_TEST_NUR_LOCALHOST: '1', NODE_OPTIONS: `--require ${path.join(dvhub, 'test/helpers/nur-localhost.cjs')}` },
    encoding: 'utf8', maxBuffer: 1 << 28, timeout: 1_800_000,
  });
  const summary = (r.stdout.match(/^# (tests|pass|fail) \d+$/gm) || []).join(' ');
  console.log(`${files.length} Testdateien mit Recorder: ${summary} (Exit ${r.status})`);
  if (r.status !== 0) { console.log(r.stdout.slice(-4000)); process.exit(1); }
  const sessions = [];
  for (const f of fs.readdirSync(raw).filter((x) => x.endsWith('.jsonl'))) {
    for (const line of fs.readFileSync(path.join(raw, f), 'utf8').split('\n').filter(Boolean)) sessions.push(JSON.parse(line));
  }
  const lines = [];
  let kept = 0, skipped = 0, events = 0, stray = 0;
  for (const s of sessions) compact(s);
  sessions.sort((x, y) => (x.src + JSON.stringify(x.events)).localeCompare(y.src + JSON.stringify(y.events), 'en'));
  const seen = new Set();
  for (const s of sessions) {
    const line = JSON.stringify(s);
    if (seen.has(line)) continue;
    seen.add(line);
    if (s.stray) stray += 1;
    if (line.length > maxBytes && big < maxBig) big += 1;
    else if (line.length > maxBytes) { skipped += 1; lines.push(JSON.stringify({ src: s.src, skipped: s.events.length, bytes: line.length })); continue; }
    kept += 1; events += s.events.length;
    lines.push(line);
  }
  fs.mkdirSync(path.dirname(outFile), { recursive: true });
  fs.writeFileSync(outFile, lines.join('\n') + '\n');
  fs.rmSync(raw, { recursive: true, force: true });
  console.log(`${sessions.length} Sitzungen (${seen.size} eindeutig): ${kept} aufgezeichnet (${events} Ereignisse), ${skipped} zu groß, ${stray} mit Aufrufen außerhalb eines Ereignisses`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === SELF) main();
