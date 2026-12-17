#!/usr/bin/env node
// Spur des Peak-Shaving-Dienstes (`createPeakShaving`, services/peak-shaving/index.js @84694cce) aus der echten
// Node-Testsuite – Vergleichsgrundlage für `crates/dvhub-grid/tests/ps_service_trace.rs`. Aufbau wie ps-trace.mjs;
// zusätzlich: Ergebnisse von Promises (`resolved`/`rejected`) je Aufruf, async Methoden bleiben bis zur Erledigung offen,
// monotone Uhr (`mono`), voller `state` beim Eintritt.
//
// Je Dienst eine Sitzung; jedes Ereignis ist ein Einstieg in den Dienst von außen: die Methoden (start, stop, update,
// pminW, summary, limitsKnown), eine Relais-Nachricht (MQTT-Rückruf), der Intervall-Takt und die asynchronen
// Fortsetzungen (Akku-Hilfe erledigt, Wallbox-Brücke `tick` und danach, Fehler aus `limitsChanged`). Die asynchronen
// Stellen werden in einer instrumentierten Kopie des Moduls markiert (Quelltext-Ersetzung, Bedeutung unverändert).
// Je Ereignis: Konfig und Zustandsausschnitt beim Eintritt, jede Uhr-Lesung, jeder Aufruf an ctx/deps (Pfad, Argumente,
// Ergebnis) in Reihenfolge, Ergebnis, danach `state.p14a`, `state.ctrl.p14a*` und der Relais-Zustand (`_relay`).
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/ps-trace.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/ps-service.jsonl [--max-gross 8]
//
// `--dvhub` muss ein Wegwerf-Worktree sein (node_modules per Symlink), nie der Arbeitsbaum.

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SELF = fileURLToPath(import.meta.url);
const TARGET = '/services/peak-shaving/index.js';

// ── Rolle 1: Loader ──────────────────────────────────────────────────────────

const EDITS = [
  ['    Promise.resolve(ctx.eosConfigSync.sync())\n      .then((res) => {',
    "    Promise.resolve(ctx.eosConfigSync.sync())\n      .then((res) => __enter(ctx, 'eos_sync_done', [res], () => {"],
  ['        eosSyncedKey = delivered ? sent : null;\n      })\n      .catch(() => { eosSyncedKey = null; })\n      .finally(() => { eosSyncBusy = false; });',
    "        eosSyncedKey = delivered ? sent : null;\n      }))\n      .catch(() => __enter(ctx, 'eos_sync_fail', [], () => { eosSyncedKey = null; }))\n      .finally(() => __enter(ctx, 'eos_sync_end', [], () => { eosSyncBusy = false; }));"],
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
        + `import { createPeakShaving as __orig } from ${JSON.stringify(orig)};\n`
        + `import { wrapService } from ${JSON.stringify(rec)};\n`
        + 'export function createPeakShaving(ctx, deps) { return wrapService(__orig, ctx, deps); }\n',
    };
  }
  if (url.endsWith(`${TARGET}?orig`)) {
    const r = await next(url, context);
    let src = String(r.source);
    for (const [a, b] of EDITS) {
      if (src.split(a).length !== 2) throw new Error(`ps-trace: Stelle nicht eindeutig: ${a.slice(0, 60)}`);
      src = src.replace(a, b);
    }
    src = `import { __enter } from ${JSON.stringify(rec)};\n${src}`;
    return { format: 'module', shortCircuit: true, source: src };
  }
  return next(url, context);
}

// ── Rolle 2: Aufzeichnung ────────────────────────────────────────────────────

const REC = Symbol.for('dvhub.ps.rec');
const RAW = Symbol.for('dvhub.ps.raw');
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
const KNOWN = ['telemetryStore.getGridImportPeak', 'telemetryStore.getPeakBillingMonths', 'batteryAssist.request',
  'batteryAssist.release', 'batteryAssist.status', 'gridConnection.batteryAssist', 'eosConfigSync.sync', 'pushLog', 'getCfg'];
let seq = 0;
let monoStampAge = null;
let monoNowDefault = null;

function pick(o, keys) {
  const out = {};
  for (const k of keys) if (o && Object.prototype.hasOwnProperty.call(o, k)) out[k] = o[k];
  return out;
}

export function __enter(ctx, kind, args, fn) {
  const s = ctx?.[REC];
  if (!s) return fn();
  return s.event(kind, args, fn);
}

export function wrapService(orig, ctx, deps = {}) {
  const out = process.env.PS_OUT;
  const raw = ctx;
  const session = { src: path.relative(process.cwd(), process.argv[1] || ''), events: [], stray: [] };
  let cur = null;
  let svc = null;
  const ext = (e) => { if (cur) cur.ext.push(e); else session.stray.push(e); };
  const wrapFn = (label, f, thisArg) => function (...a) {
    const e = { cb: label, args: a.map(enc) };
    ext(e);
    try {
      const r = f.apply(thisArg, a);
      e.result = enc(r);
      if (r && typeof r.then === 'function') {
        return r.then((v) => { e.resolved = enc(v); return v; }, (err) => { e.rejected = String(err?.message || err); throw err; });
      }
      if (label === 'evccIntegration.getStatus' && r && monoStampAge) {
        const m = monoStampAge(r, 'lastPolledAt');
        if (m != null) e.mono = m;
      }
      return r;
    } catch (err) { e.throws = String(err?.message || err); throw err; }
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
  const monoOrig = deps.monoNow || deps.now || monoNowDefault;
  d.monoNow = () => { const v = monoOrig(); ext({ clock: 'mono', result: enc(v) }); return v; };
  const st = () => {
    const s = raw.state;
    if (!s || typeof s !== 'object') return enc(s);
    const o = { ...s };
    delete o.p14a;
    return enc(o);
  };
  const has = () => KNOWN.filter((p) => {
    if (p === 'gridConnection.batteryAssist') return typeof raw.gridConnection?.batteryAssist?.request === 'function';
    if (!p.includes('.')) return typeof raw[p] === 'function';
    const [a, b] = p.split('.'); return typeof raw[a]?.[b] === 'function';
  });
    session.event = (kind, args, fn) => {
    if (cur) { (cur.nested ??= []).push(kind); return fn(); } // verschachtelt: gehört zum äußeren Ereignis
    const cfg = typeof raw.getCfg === 'function' ? raw.getCfg() : undefined;
    const e = { m: kind, args: args.map(enc), cfg: enc(cfg), state: st(), has: has(), ext: [] };
    cur = e;
    let r, err = null;
    try { r = fn(); } catch (x) { err = x; }
    const finish = () => {
      if (cur === e) cur = null;
      const s = raw.state || {};
      e.ctrlAfter = enc(s.ctrl?._peakShaving ?? null);
      e.budget = enc(svc?._budget ?? null);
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
  const api = {};
  for (const [name, v] of Object.entries(svc)) {
    api[name] = typeof v === 'function' ? (...a) => session.event(name, a, () => v(...a)) : v;
  }
  if (out) process.on('exit', () => {
    delete session.event;
    fs.appendFileSync(path.join(out, `${process.pid}.jsonl`), JSON.stringify(session) + '\n');
  });
  return api;
}

export async function initHelpers(dvhub) {
  ({ monoStampAge } = await import(pathToFileURL(path.join(dvhub, 'services/mono-clock.js')).href));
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
    .filter((f) => f.endsWith('.test.js') && /peak-shaving|peakShaving|createPeakShaving/.test(fs.readFileSync(path.join(dvhub, dir, f), 'utf8')))
    .sort().map((f) => `${dir}/${f}`));
  const raw = fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'ps-raw-'));
  const reg = path.join(raw, 'register.mjs');
  fs.writeFileSync(reg, `import { register } from 'node:module';\nimport { initHelpers } from ${JSON.stringify(pathToFileURL(SELF).href + '?recorder')};\nregister(${JSON.stringify(pathToFileURL(SELF).href)});\nawait initHelpers(${JSON.stringify(dvhub)});\n`);
  const r = spawnSync(process.execPath, ['--test', '--test-concurrency=4', '--import', reg, ...files], {
    cwd: dvhub, env: { ...process.env, PS_OUT: raw, DVHUB_TEST_NUR_LOCALHOST: '1', NODE_OPTIONS: `--require ${path.join(dvhub, 'test/helpers/nur-localhost.cjs')}` },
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
