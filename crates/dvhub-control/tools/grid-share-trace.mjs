#!/usr/bin/env node
// Spur des Netzstrom-Zählers (`createGridShareTracker`) aus der echten Node-Testsuite – Vergleichsgrundlage für
// `crates/dvhub-control/tests/grid_share_tracker_trace.rs`.
//
// Der Golden-Vektor-Hook (tools/node-vectors/hook) nimmt die Fabrik aus, weil sie Dateien schreibt. Dieser Recorder
// umhüllt sie stattdessen als Sitzung: je Tracker die Anfangsdateien (Zustand, Protokoll), dann jeder Methodenaufruf mit
// Argumenten, Ergebnis, gelesener Uhr, Konfig, Log-Meldungen, onLockChange-Aufrufen, geschriebenem Zustand (erkannt am
// Inode-Wechsel des atomaren rename), angehängten Protokollzeilen und der Reihenfolge dieser Wirkungen (`order`).
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-control/tools/grid-share-trace.mjs \
//     --dvhub <…/dvhub mit node_modules> --out crates/dvhub-control/tests/data/grid-share-tracker.jsonl \
//     [--max-calls 2000] [--max-bytes 400000]
//
// `--dvhub` muss ein Wegwerf-Worktree des DVhub-Repos auf dem Pin sein (84694cce, `npm ci`), nie der
// Arbeitsbaum. Sitzungen mit mehr als --max-calls Aufrufen oder --max-bytes werden nur gezählt (Datei klein halten; die
// langen Filterfälle und das 6000-Zeilen-CSV sind in grid_share_tracker.rs von Hand portiert).

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const SELF = fileURLToPath(import.meta.url);
const TARGET = '/services/optimizer/grid-share.js';
const FILES = [
  'test/grid-share.test.js',
  'test/grid-share-cap-m21.test.js',
  'test/grid-share-netzstrom-zuerst.test.js',
  'test/grid-share-poll.test.js',
  'test/grid-share-reset-worker.test.js',
  'test/schedule-eval.test.js',
  'test/monotone-rest-a26.test.js',
  'test/sungrow-m37-m36.test.js',
];

// ── Rolle 1: Loader (über --import dieses Moduls mit ?register) ───────────────

export async function resolve(specifier, context, next) {
  return next(specifier, context);
}

export async function load(url, context, next) {
  if (url.endsWith(TARGET)) {
    const orig = `${url}?orig`;
    const rec = pathToFileURL(SELF).href + '?recorder';
    return {
      format: 'module',
      shortCircuit: true,
      source: `export * from ${JSON.stringify(orig)};\n`
        + `import { createGridShareTracker as __orig } from ${JSON.stringify(orig)};\n`
        + `import { wrapTracker } from ${JSON.stringify(rec)};\n`
        + 'export function createGridShareTracker(opts) { return wrapTracker(__orig, opts); }\n',
    };
  }
  return next(url, context);
}

// ── Rolle 2: Aufzeichnung (im Testprozess) ───────────────────────────────────

const clone = (v) => (v === undefined ? { $undefined: true } : JSON.parse(JSON.stringify(v, (k, x) => (x === Infinity ? { $num: 'Infinity' } : x))));
let seq = 0;

function readText(p) {
  try { return fs.readFileSync(p, 'utf8'); } catch { return null; }
}
function inode(p) {
  try { return fs.statSync(p).ino; } catch { return null; }
}

/**
 * Während eines Aufrufs mitschreiben: Uhr (Date.now() und new Date() ohne Argument) und – für die Reihenfolge der
 * Wirkungen – jedes rename der Zustandsdatei (persist) und jedes Anhängen ans Protokoll (protocol) im Datenverzeichnis.
 */
// A26 (84694cce): die monotone Uhr des Zählers (`performance.now` über mono-clock.js bzw. opts.monoNow) wird je Aufruf
// mitgeschrieben (`monos`), damit Rust dieselben Abstände bekommt.
let monoReads = null;
function withClock(fn, dir = null, order = null) {
  const Orig = globalThis.Date;
  const reads = [];
  const monos = [];
  const prevMono = monoReads;
  monoReads = monos;
  const perf = globalThis.performance;
  const origPerfNow = Object.prototype.hasOwnProperty.call(perf, 'now') ? perf.now : null;
  const protoNow = Object.getPrototypeOf(perf).now;
  perf.now = function () { const v = protoNow.call(perf); monos.push(v); return v; };
  const { renameSync, appendFileSync } = fs;
  const inDir = (p) => dir != null && path.dirname(String(p)) === dir;
  if (order) {
    fs.renameSync = function (from, to, ...rest) {
      const r = renameSync.call(this, from, to, ...rest);
      if (inDir(to) && path.basename(String(to)) === 'battery_grid_share.json') order.push('persist');
      return r;
    };
    fs.appendFileSync = function (file, ...rest) {
      const r = appendFileSync.call(this, file, ...rest);
      if (inDir(file) && path.basename(String(file)) === 'battery_grid_share_log.jsonl') order.push('protocol');
      return r;
    };
  }
  class RecDate extends Orig {
    constructor(...a) {
      if (a.length === 0) { const v = Orig.now(); reads.push(v); super(v); } else super(...a);
    }
    static now() { const v = Orig.now(); reads.push(v); return v; }
  }
  globalThis.Date = RecDate;
  try {
    return { value: fn(), reads, monos };
  } catch (e) {
    return { error: e, reads, monos };
  } finally {
    monoReads = prevMono;
    if (origPerfNow) perf.now = origPerfNow; else delete perf.now;
    globalThis.Date = Orig;
    fs.renameSync = renameSync;
    fs.appendFileSync = appendFileSync;
  }
}

export function wrapTracker(orig, opts = {}) {
  const out = process.env.GST_OUT;
  const dir = opts.dataDir || null;
  const statePath = dir ? path.join(dir, 'battery_grid_share.json') : null;
  const protoPath = dir ? path.join(dir, 'battery_grid_share_log.jsonl') : null;
  const session = {
    id: `${process.pid}-${++seq}`,
    src: path.relative(process.cwd(), process.argv[1] || ''),
    readOnly: opts.readOnly === true,
    thresholdWh: opts.thresholdWh ?? null,
    dataDir: dir != null,
    init: { state: statePath ? readText(statePath) : null, protocol: protoPath ? readText(protoPath) : null },
    calls: [],
  };
  let cur = null;
  const userMono = typeof opts.monoNow === 'function' ? opts.monoNow : null;
  const wrapped = {
    ...opts,
    ...(userMono ? { monoNow: () => { const v = userMono(); if (monoReads) monoReads.push(v); return v; } } : {}),
    getCfg: () => {
      const c = opts.getCfg ? opts.getCfg() : undefined;
      if (cur && !('cfg' in cur)) cur.cfg = clone(c || {});
      return c;
    },
    pushLog: (e, d, l) => {
      if (cur) { cur.logs.push({ event: e, data: clone(d), level: l ?? null }); cur.order.push('log'); }
      return opts.pushLog?.(e, d, l);
    },
    onLockChange: (locked, summary) => {
      if (cur) { cur.lock.push({ locked, summary: clone(summary) }); cur.order.push('lock'); }
      return opts.onLockChange?.(locked, summary);
    },
  };
  const call = (m, args, fn) => {
    cur = { m, args: args.map(clone), logs: [], lock: [], order: [] };
    const st0 = statePath ? { ino: inode(statePath), text: readText(statePath) } : null;
    const pr0 = protoPath ? readText(protoPath) ?? '' : null;
    if (session.readOnly && st0) cur.fileBefore = st0.text;
    if ((m === 'protocol' || m === 'protocolCsv') && pr0 != null) cur.protocolBefore = pr0;
    const r = withClock(fn, dir, cur.order);
    cur.clocks = r.reads;
    if (r.monos.length) cur.monos = r.monos;
    if (r.error) cur.throws = String(r.error?.message || r.error);
    else cur.result = clone(r.value);
    if (statePath) {
      const ino = inode(statePath);
      if (ino !== st0.ino) cur.persisted = readText(statePath);
    }
    if (protoPath) {
      const pr1 = readText(protoPath) ?? '';
      if (pr1 !== pr0) cur.appended = pr1.startsWith(pr0) ? pr1.slice(pr0.length) : { $replaced: pr1 };
    }
    for (const k of ['logs', 'lock', 'order']) if (!cur[k].length) delete cur[k];
    session.calls.push(cur);
    const c = cur;
    cur = null;
    if (c.throws) throw r.error;
    return r.value;
  };
  const created = { m: 'create', args: [], logs: [], lock: [], order: [] };
  cur = created;
  const r = withClock(() => orig(wrapped), dir, created.order);
  created.clocks = r.reads;
  if (r.monos.length) created.monos = r.monos;
  cur = null;
  if (r.error) throw r.error;
  for (const k of ['logs', 'lock', 'order']) if (!created[k].length) delete created[k];
  session.calls.push(created);
  const t = r.value;
  const api = {};
  for (const [name, fn] of Object.entries(t)) {
    api[name] = (...args) => call(name, args, () => fn(...args));
  }
  if (out) {
    process.on('exit', () => {
      fs.appendFileSync(path.join(out, `${process.pid}.jsonl`), JSON.stringify(session) + '\n');
    });
  }
  return api;
}

// ── Rolle 3: Läufer ──────────────────────────────────────────────────────────

/**
 * Wiederholungen weglassen (das Abspielen rechnet sie nach): `cfg` nur, wenn anders als zuletzt in der Sitzung;
 * `protocolBefore` nur, wenn anders als Anfangsprotokoll + bisher angehängte Zeilen dieser Sitzung.
 */
function compact(s) {
  let lastCfg = JSON.stringify({});
  let known = s.init.protocol ?? '';
  for (const c of s.calls) {
    if ('cfg' in c) {
      const j = JSON.stringify(c.cfg);
      if (j === lastCfg) delete c.cfg; else lastCfg = j;
    }
    if ('protocolBefore' in c && c.protocolBefore === known) delete c.protocolBefore;
    if (typeof c.appended === 'string') known += c.appended;
    else if (c.appended?.$replaced != null) known = c.appended.$replaced;
  }
}

function main() {
  const a = process.argv.slice(2);
  const opt = (k, d) => { const i = a.indexOf(k); return i >= 0 ? a[i + 1] : d; };
  const dvhub = path.resolve(opt('--dvhub'));
  const outFile = path.resolve(opt('--out'));
  const maxCalls = Number(opt('--max-calls', '2000'));
  const maxBytes = Number(opt('--max-bytes', '400000'));
  const raw = fs.mkdtempSync(path.join(os.tmpdir(), 'gst-raw-'));
  const reg = path.join(raw, 'register.mjs');
  fs.writeFileSync(reg, `import { register } from 'node:module';\nregister(${JSON.stringify(pathToFileURL(SELF).href)});\n`);
  const r = spawnSync(process.execPath, ['--test', '--test-concurrency=1', '--import', reg, ...FILES], {
    cwd: dvhub, env: { ...process.env, GST_OUT: raw }, encoding: 'utf8', maxBuffer: 1 << 28,
  });
  const summary = (r.stdout.match(/^# (tests|pass|fail) \d+$/gm) || []).join(' ');
  console.log(`Suite mit Recorder: ${summary} (Exit ${r.status})`);
  if (r.status !== 0) { console.log(r.stdout.slice(-4000)); process.exit(1); }
  const sessions = [];
  for (const f of fs.readdirSync(raw).filter((x) => x.endsWith('.jsonl'))) {
    for (const line of fs.readFileSync(path.join(raw, f), 'utf8').split('\n').filter(Boolean)) sessions.push(JSON.parse(line));
  }
  sessions.sort((x, y) => (x.src + x.id).localeCompare(y.src + y.id, 'en'));
  let kept = 0, skipped = 0, calls = 0;
  const lines = [];
  for (const s of sessions) {
    delete s.id;
    compact(s);
    const line = JSON.stringify(s);
    if (s.calls.length > maxCalls || line.length > maxBytes) {
      skipped += 1;
      lines.push(JSON.stringify({ src: s.src, skipped: s.calls.length, bytes: line.length }));
      continue;
    }
    kept += 1; calls += s.calls.length;
    lines.push(line);
  }
  fs.writeFileSync(outFile, lines.join('\n') + '\n');
  fs.rmSync(raw, { recursive: true, force: true });
  console.log(`${sessions.length} Sitzungen: ${kept} aufgezeichnet (${calls} Aufrufe), ${skipped} zu lang (> ${maxCalls})`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === SELF) main();
