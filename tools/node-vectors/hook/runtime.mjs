// Laufzeit des Golden-Vektor-Hooks (Hauptthread). Der Loader (loader.mjs) ersetzt jedes gewählte Modul durch eine
// Hülle, deren Funktions-Exporte hier landen (`__vecCall`). Je Aufruf entsteht ein Vektor
//   {modul, fn, args, result | throws, argsAfter?, async?, impure?, ext?}
// Fabrikfunktionen (Rückgabe ist eine Funktion oder ein Objekt mit Funktionen) werden an der Rückgabe umhüllt: der
// Vektor ist dann eine Sitzung (`events`), die jeden Methodenaufruf mit Argumenten, Ergebnis und den Rückrufen in den
// Aufrufer (Senken, Uhr-Injektion, getCfg …) in Reihenfolge festhält.
//
// Uhr und Zufall: Date (Proxy), Math.random, performance.now, process.hrtime, crypto.random*, Timer werden
// beobachtet. Liest ein umhüllter Aufruf davon (auch über verschachtelte Aufrufe), bekommt der Vektor
// `impure: [...]` — er wird geschrieben, aber nie als Paritäts-Soll benutzt. Ebenso markiert: ein Rückruf aus einem
// früheren Aufruf (versteckter Zustand), gemockte Uhr/Timer, abgeschnittene oder undurchsichtige Werte.
//
// Ausgabe: beim Prozessende je Prozess eine Rohdatei in $DVHUB_VEC_RAW (merge.mjs fasst zusammen). Je Funktion
// bleiben höchstens N reine Vektoren (die N kleinsten Hashes — unabhängig von der Testreihenfolge) und N/4 unreine.

import { AsyncLocalStorage } from 'node:async_hooks';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { createRequire, syncBuiltinESMExports } from 'node:module';
import path from 'node:path';
import { threadId } from 'node:worker_threads';
import { canonical, encode, LIMITS } from './serialize.mjs';

export const FORMAT = 'dvhub.vector/1';

const env = process.env;
const CFG = {
  raw: env.DVHUB_VEC_RAW || '',
  dvhubDir: env.DVHUB_VEC_DVHUB || '',
  max: Math.max(1, Number(env.DVHUB_VEC_MAX) || 200),
  maxBytes: Math.max(1024, Number(env.DVHUB_VEC_MAX_BYTES) || 256 * 1024),
  maxEvents: Math.max(1, Number(env.DVHUB_VEC_MAX_EVENTS) || 400),
  maxExt: Math.max(1, Number(env.DVHUB_VEC_MAX_EXT) || 200),
};

const als = new AsyncLocalStorage();
let internal = 0; // > 0: eigener Code läuft (keine Markierung)
let seqClock = 0; // gemeinsame Reihenfolge von Beginn/Ende der Sitzungs-Ereignisse

/** @type {Map<string, { emit: boolean, ambient: boolean, exclude: Set<string> }>} */
const moduleCfg = new Map();
const exportByWrapper = new WeakMap(); // Hülle → { modul, name, orig }
const wrapperByOrig = new WeakMap(); // Original-Export → Hülle
const cbWrapperOf = new WeakMap(); // Rückruf des Aufrufers → Hülle
const cbInfo = new WeakMap(); // Hülle → { fn, sessions: Set }
const sessionByTarget = new WeakMap(); // Rückgabe einer Fabrik → Sitzung
const argProxyOf = new WeakMap(); // Behälter mit Rückrufen → Proxy

// --- Markierungen -----------------------------------------------------------------------------------------------------

function addFlag(rec, what) {
  rec.flags.add(what);
  if (rec.owner) rec.owner.flags.add(what);
}

/** Nur zur Information (macht den Vektor nicht unrein; ob er abspielbar ist, entscheidet verify.mjs). */
function addNote(rec, what) {
  (rec.notes ||= new Set()).add(what);
  if (rec.owner) (rec.owner.notes ||= new Set()).add(what);
}

/** Uhr-Lesungen mit Wert: abspielbar, wenn der Abspieler die Werte in derselben Reihenfolge liefert. */
export const CLOCK_LABELS = Object.freeze(['Date.now', 'new Date()', 'Date()', 'performance.now']);
const CLOCK = new Set(CLOCK_LABELS);

/**
 * Uhr/Zufall gelesen: alle umhüllten Aufrufe im aktuellen Kontext betreffen (bis zur Rückruf-Grenze). Uhr-Lesungen
 * landen mit ihrem Wert in `ext` ({clock, result}) und in `clock`; alles andere macht den Vektor unrein.
 */
function flag(what, value) {
  if (internal > 0) return;
  let s = als.getStore();
  while (s && s.kind === 'rec') {
    if (CLOCK.has(what)) noteClock(s.rec, what, value);
    else addFlag(s.rec, what);
    // Ein Zustandsleser (ambient) steht mit seinem Ergebnis als Eingang im äußeren Vektor — was er intern liest,
    // betrifft den äußeren Aufruf nicht mehr.
    if (s.rec.ambient) break;
    s = s.parent;
  }
}

function noteClock(rec, what, value) {
  const sessRec = rec.owner || (rec.session ? rec : null);
  if (rec.done) {
    if (sessRec) addFlag(rec, 'late-clock'); // nach dem Ende gelesen: Stelle im Ablauf unbekannt
    return;
  }
  (rec.clock ||= new Set()).add(what);
  if (rec.owner) (rec.owner.clock ||= new Set()).add(what);
  internal += 1;
  try {
    pushExt(rec, { clock: what, result: encode(value) });
  } finally {
    internal -= 1;
  }
}

// --- Beobachtung von Uhr, Zufall, Timern --------------------------------------------------------------------------------

const OrigDate = globalThis.Date;
const nowWrappers = new WeakMap();
const nowUnderlying = new WeakMap();
function wrapClockFn(fn, label, cache = nowWrappers, back = nowUnderlying) {
  if (typeof fn !== 'function' || back.has(fn)) return fn;
  let w = cache.get(fn);
  if (!w) {
    w = function () {
      // Was eine Ersatz-Uhr intern liest (mono-follows-date: performance.now aus Date.now), sieht das Modul nicht –
      // nur das äußere Ergebnis ist sein Eingang. Sonst stünden zwei Lesungen in der Spur, beim Abspielen käme nur
      // eine („aufgezeichnet Uhr … kam nicht“, P00 08.12.2026 zu WUNSCH-P03-1).
      internal += 1;
      let r;
      try {
        r = Reflect.apply(fn, this, arguments);
      } finally {
        internal -= 1;
      }
      flag(label, r);
      return r;
    };
    Object.defineProperty(w, 'name', { value: fn.name, configurable: true });
    Object.defineProperty(w, 'length', { value: fn.length, configurable: true });
    cache.set(fn, w);
    back.set(w, fn);
  }
  return w;
}
const unwrapClock = (v, back = nowUnderlying) => (typeof v === 'function' && back.has(v) ? back.get(v) : v);

const dateHandler = {
  construct(t, args, nt) {
    const d = Reflect.construct(t, args, nt);
    if (args.length === 0) {
      let ms;
      try {
        ms = OrigDate.prototype.getTime.call(d);
      } catch {
        ms = null; // Ersatz-Date eines Mocks ohne echten Zeitwert
      }
      if (ms === null) flag('opaque-date');
      else flag('new Date()', ms);
    }
    return d;
  },
  apply(t, thisArg, args) {
    const r = Reflect.apply(t, thisArg, args);
    flag('Date()', r);
    return r;
  },
  get(t, k) {
    const v = Reflect.get(t, k, t);
    return k === 'now' ? wrapClockFn(v, 'Date.now') : v;
  },
  set(t, k, v) {
    return Reflect.set(t, k, k === 'now' ? unwrapClock(v) : v, t);
  },
  defineProperty(t, k, d) {
    if (k === 'now' && d && 'value' in d) d = { ...d, value: unwrapClock(d.value) };
    return Reflect.defineProperty(t, k, d);
  },
};
const DateProxy = new Proxy(OrigDate, dateHandler);
const dateProxies = new WeakSet([DateProxy]);
const dateProxyOf = new WeakMap([[OrigDate, DateProxy]]);
const timerObserved = new WeakSet();

/** Eigenschaft durch einen beobachtenden Zugriff ersetzen; Zuweisungen der Tests landen im Original-Slot. */
function observeProp(obj, key, label) {
  let d = Object.getOwnPropertyDescriptor(obj, key);
  if (!d) {
    // Methode am Prototyp (performance.now): eigene Eigenschaft am Objekt anlegen, Wert vom Prototyp.
    for (let p = Object.getPrototypeOf(obj); p && !d; p = Object.getPrototypeOf(p)) d = Object.getOwnPropertyDescriptor(p, key);
    if (d) d = { ...d, configurable: true, enumerable: false };
  }
  if (!d || !('value' in d) || typeof d.value !== 'function' || !d.configurable) return null;
  let cur = d.value;
  const cache = new WeakMap();
  const back = new WeakMap();
  const getter = function () {
    return wrapClockFn(cur, label, cache, back);
  };
  Object.defineProperty(obj, key, {
    configurable: true,
    enumerable: d.enumerable,
    get: getter,
    set(v) {
      cur = unwrapClock(v, back);
    },
  });
  return getter;
}

/** Methode als Daten-Eigenschaft durch eine beobachtende Hülle ersetzen (mock.method-fest, siehe installProbes). */
function observeMethodValue(obj, key, label) {
  let d = Object.getOwnPropertyDescriptor(obj, key);
  for (let p = Object.getPrototypeOf(obj); p && !d; p = Object.getPrototypeOf(p)) d = Object.getOwnPropertyDescriptor(p, key);
  if (!d || !('value' in d) || typeof d.value !== 'function') return null;
  const orig = d.value;
  const w = wrapClockFn(orig, label);
  Object.defineProperty(obj, key, { configurable: true, enumerable: d.enumerable, writable: true, value: w });
  return w;
}

const observed = {};
let probesInstalled = false;

/** Einmal beim Laden (register.mjs) — vor jedem DVhub-Modul. */
export function installProbes() {
  if (probesInstalled) return;
  probesInstalled = true;
  globalThis.Date = DateProxy;
  observed.random = observeProp(Math, 'random', 'Math.random');
  // performance.now als DATEN-Eigenschaft beobachten (nicht als Zugriffs-Eigenschaft wie Math.random): Tests stellen die
  // monotone Uhr mit t.mock.method(performance, 'now', …) — das verlangt eine Methode und scheiterte an Getter/Setter
  // (84694cce: register-identify, plan-regeln-altersgrenze, plan-ruecknahme). Ersetzt ein Test die Uhr (mock.method
  // oder Zuweisung), sind deren Lesungen unbeobachtet; solche Vektoren fallen beim Abspielen gegen das Original durch
  // (verworfen), ein falscher Vektor entsteht nicht.
  if (globalThis.performance) observed.perf = observeMethodValue(globalThis.performance, 'now', 'performance.now');
  const hr = process.hrtime;
  const hrW = function hrtime() {
    flag('process.hrtime');
    return Reflect.apply(hr, this, arguments);
  };
  hrW.bigint = function bigint() {
    flag('process.hrtime');
    return hr.bigint();
  };
  process.hrtime = hrW;
  const req = createRequire(import.meta.url);
  const nodeCrypto = req('node:crypto');
  for (const k of ['randomUUID', 'randomBytes', 'randomInt', 'randomFillSync', 'getRandomValues']) {
    if (typeof nodeCrypto[k] === 'function') observeProp(nodeCrypto, k, `crypto.${k}`);
  }
  if (globalThis.crypto) {
    for (const k of ['randomUUID', 'getRandomValues']) {
      const proto = Object.getPrototypeOf(globalThis.crypto);
      const orig = proto?.[k];
      if (typeof orig === 'function') {
        Object.defineProperty(globalThis.crypto, k, {
          configurable: true,
          writable: true,
          value: function () {
            flag(`crypto.${k}`);
            return Reflect.apply(orig, globalThis.crypto, arguments);
          },
        });
      }
    }
  }
  syncBuiltinESMExports();
  for (const k of TIMERS) globalThis[k] = wrapTimer(globalThis[k]);
}

const TIMERS = ['setTimeout', 'setInterval', 'setImmediate'];

function wrapTimer(orig) {
  if (typeof orig !== 'function' || timerObserved.has(orig)) return orig;
  const w = function () {
    flag('timer');
    return Reflect.apply(orig, this, arguments);
  };
  for (const [pk, pd] of Object.entries(Object.getOwnPropertyDescriptors(orig))) {
    if (pk !== 'prototype') Object.defineProperty(w, pk, pd);
  }
  for (const sym of Object.getOwnPropertySymbols(orig)) Object.defineProperty(w, sym, Object.getOwnPropertyDescriptor(orig, sym));
  timerObserved.add(w);
  return w;
}

/**
 * Hat ein Test Date oder Timer ausgetauscht (t.mock.timers), denselben beobachtenden Mantel um den Ersatz legen —
 * dann zählen nur echte Lesezugriffe. Die Wiederherstellung des Tests setzt später einfach das Gespeicherte zurück.
 */
function reobserve() {
  const D = globalThis.Date;
  if (typeof D === 'function' && !dateProxies.has(D)) {
    let p = dateProxyOf.get(D);
    if (!p) {
      p = new Proxy(D, dateHandler);
      dateProxyOf.set(D, p);
      dateProxies.add(p);
    }
    try {
      globalThis.Date = p;
    } catch {
      /* nicht beschreibbar → bleibt „mocked:Date“ */
    }
  }
  // performance.now ersetzt (t.mock.method, Zuweisung, Hilfen wie mono-follows-date): denselben beobachtenden Mantel um
  // den Ersatz legen, damit die Lesungen mit Wert in `ext` landen (WUNSCH-P03-1, P00 08.12.2026) statt die Sitzung
  // als „mocked:performance.now“ unrein zu machen. Die Wiederherstellung des Tests setzt das Gespeicherte zurück.
  const perf = globalThis.performance;
  if (observed.perf && perf && typeof perf.now === 'function' && !nowUnderlying.has(perf.now)) {
    try {
      perf.now = wrapClockFn(perf.now, 'performance.now');
    } catch {
      /* nicht beschreibbar → bleibt „mocked:performance.now“ */
    }
  }
  for (const k of TIMERS) {
    const f = globalThis[k];
    if (typeof f === 'function' && !timerObserved.has(f)) {
      try {
        globalThis[k] = wrapTimer(f);
      } catch {
        /* bleibt „mocked:timers“ */
      }
    }
  }
}

/** Uhr/Zufall/Timer ausgetauscht und nicht beobachtbar — dann sieht der Hook Lesezugriffe nicht. */
function mockedApis() {
  const out = [];
  if (!dateProxies.has(globalThis.Date)) out.push('mocked:Date');
  if (observed.random && Object.getOwnPropertyDescriptor(Math, 'random')?.get !== observed.random) out.push('mocked:Math.random');
  if (TIMERS.some((k) => !timerObserved.has(globalThis[k]))) out.push('mocked:timers');
  // performance.now ersetzt (mock.method oder Zuweisung): Lesungen unbeobachtet → Vektor unrein statt falsch.
  if (observed.perf && !nowUnderlying.has(globalThis.performance?.now)) out.push('mocked:performance.now');
  return out;
}

// --- Puffer und Ausgabe -------------------------------------------------------------------------------------------------

const buckets = new Map(); // `${modul}\0${fn}` → { pure: Map, impure: Map, stats }
const sessions = []; // offene Sitzungen (werden beim Prozessende abgeschlossen)
const SRC = (() => {
  const a = process.argv[1] || '';
  if (!a) return 'unbekannt';
  const rel = CFG.dvhubDir ? path.relative(CFG.dvhubDir, a) : path.basename(a);
  return rel.startsWith('..') ? path.basename(a) : rel;
})();

function bucketOf(modul, fn) {
  const k = `${modul}\u0000${fn}`;
  let b = buckets.get(k);
  if (!b) {
    b = { modul, fn, pure: new Map(), impure: new Map(), stats: { calls: 0, oversize: 0, unsettled: 0, truncated: 0 } };
    buckets.set(k, b);
  }
  return b;
}

/** In den Puffer: Duplikate zählen, je Art nur die kleinsten Hashes behalten (Ergebnis unabhängig von der Reihenfolge). */
function store(modul, fn, vec) {
  if (!CFG.raw) return;
  const b = bucketOf(modul, fn);
  b.stats.calls += 1;
  const line = canonical(vec);
  if (line.length > CFG.maxBytes) {
    b.stats.oversize += 1;
    return;
  }
  const h = createHash('sha256').update(line).digest('hex');
  const impure = Array.isArray(vec.impure) && vec.impure.length > 0;
  const m = impure ? b.impure : b.pure;
  const cap = impure ? Math.max(5, Math.ceil(CFG.max / 4)) : CFG.max;
  const have = m.get(h);
  if (have) {
    have.n += 1;
    if (SRC < have.src) have.src = SRC;
    return;
  }
  m.set(h, { line, src: SRC, n: 1 });
  if (m.size > cap) {
    let worst = null;
    for (const k of m.keys()) if (worst === null || k > worst) worst = k;
    m.delete(worst);
  }
}

function flush() {
  if (!CFG.raw) return;
  internal += 1;
  try {
    for (const s of sessions) finalizeSession(s);
    const lines = [];
    for (const b of buckets.values()) {
      for (const [h, e] of [...b.pure, ...b.impure]) lines.push(`{"h":"${h}","n":${e.n},"src":${JSON.stringify(e.src)},"vec":${e.line}}`);
      lines.push(JSON.stringify({ stats: { modul: b.modul, fn: b.fn, ...b.stats } }));
    }
    if (!lines.length) return;
    fs.mkdirSync(CFG.raw, { recursive: true });
    const name = `${process.pid}-${threadId}-${createHash('sha1').update(`${SRC}${process.hrtime.bigint()}`).digest('hex').slice(0, 8)}.jsonl`;
    fs.writeFileSync(path.join(CFG.raw, name), `${lines.join('\n')}\n`);
  } catch (e) {
    try {
      process.stderr.write(`node-vectors: Rohdatei nicht geschrieben: ${e?.message || e}\n`);
    } catch {
      /* nichts */
    }
  } finally {
    internal -= 1;
  }
}
process.on('exit', flush);

// --- Kodierung mit Etiketten --------------------------------------------------------------------------------------------

function exportLabel(f) {
  const e = exportByWrapper.get(f) || exportByWrapper.get(wrapperByOrig.get(f));
  return e ? { $fn: `${e.modul}#${e.name}` } : null;
}

function cbLabel(rec, f) {
  const orig = cbInfo.get(f)?.fn ?? f;
  return rec.cbLabels.get(orig) ?? rec.owner?.cbLabels.get(orig) ?? null;
}

function hooksFor(rec, session) {
  return {
    fn(f) {
      const ex = exportLabel(f);
      if (ex) return ex;
      const lab = cbLabel(rec, f);
      if (lab) return { $cb: lab };
      if (session && session.methodName.has(f)) return { $fn: session.methodName.get(f) };
      return null;
    },
    ref: session ? (o) => (session.returned.has(o) ? session.returned.get(o) : null) : undefined,
    flag(what) {
      if (what === 'truncated' || what === 'cycle') addFlag(rec, what);
    },
  };
}

function enc(rec, v, session) {
  internal += 1;
  try {
    return encode(v, hooksFor(rec, session));
  } finally {
    internal -= 1;
  }
}

/** Argumente kodieren; `opaque` nur hier melden (Klasse im Argument = mögliche versteckte Wechselwirkung). */
function encArgs(rec, args, session) {
  internal += 1;
  try {
    const h = hooksFor(rec, session);
    const inner = h.flag;
    h.flag = (what) => {
      if (what === 'opaque') addFlag(rec, 'opaque-arg');
      else inner(what);
    };
    const innerFn = h.fn;
    h.fn = (f, p) => {
      const lab = innerFn(f, p);
      if (!lab) addFlag(rec, 'opaque-fn'); // Funktion ohne Etikett (Liste, eingefroren, zu tief): Aufrufe unbeobachtet
      return lab;
    };
    return encode(args, h);
  } finally {
    internal -= 1;
  }
}

// --- Rückrufe des Aufrufers ---------------------------------------------------------------------------------------------

function isPlainObject(v) {
  if (v === null || typeof v !== 'object') return false;
  const p = Object.getPrototypeOf(v);
  return p === Object.prototype || p === null;
}

function pushExt(rec, entry) {
  if (rec.ext.length >= CFG.maxExt) {
    addFlag(rec, 'ext-truncated');
    return false;
  }
  rec.ext.push(entry);
  return true;
}

function settleInto(entry, r, rec) {
  if (r && typeof r === 'object' && typeof r.then === 'function' && r instanceof Promise) {
    entry.result = { $promise: 'pending' };
    // `settled`: Zeitpunkt der Erledigung auf derselben Uhr wie Beginn/Ende der Ereignisse — der Abspieler erledigt
    // die Promises in genau dieser Reihenfolge (überlappende Writes, in umgekehrter Reihenfolge quittiert).
    r.then(
      (v) => {
        entry.result = { $promise: { resolved: enc(rec, v) } };
        entry.settled = ++seqClock;
      },
      (e) => {
        entry.result = { $promise: { rejected: enc(rec, e) } };
        entry.settled = ++seqClock;
      },
    );
  } else {
    entry.result = enc(rec, r);
  }
}

function wrapCallback(fn) {
  if (cbInfo.has(fn)) return fn;
  let w = cbWrapperOf.get(fn);
  if (w) return w;
  const info = { fn, sessions: new Set() };
  w = function (...a) {
    const s = als.getStore();
    const rec = s && s.kind === 'rec' ? s.rec : null;
    let entry = null;
    if (rec) {
      // Sitzung, zu der der aktuelle Aufruf gehört: Ereignis (owner) oder die Fabrik selbst.
      const sessRec = rec.owner || (rec.session ? rec : null);
      const late = rec.done === true;
      if (late && !sessRec) {
        /* reiner Aufruf schon fertig — betrifft ihn nicht */
      } else {
        let lab = cbLabel(rec, fn);
        if (!lab) {
          addFlag(rec, 'state:callback'); // Rückruf aus einem früheren Aufruf: versteckter Zustand
          lab = '?';
        }
        if (late) addFlag(rec, 'late-callback');
        entry = { cb: lab, args: enc(rec, a, sessRec?.session) };
        if (late) entry.late = true;
        if (!pushExt(rec, entry)) entry = null;
      }
    } else {
      // Aus einem Rückruf heraus (Senke ruft ctx.isCurrent → isHalted): Teil des äußeren Rückrufs, dessen Ergebnis
      // aufgezeichnet ist — beim Abspielen fällt der innere Aufruf auf beiden Seiten weg (nur Notiz; ob der innere
      // Aufruf Zustand ändert, zeigt verify.mjs). Ganz außerhalb (Timer/Ereignis ohne Methodenaufruf): unrein.
      for (const sr of info.sessions) {
        const lab = sr.cbLabels.get(fn) ?? '?';
        if (s && s.kind === 'cb') addNote(sr, `callback-reentrant:${lab}`);
        else addFlag(sr, `callback-outside:${lab}`);
      }
    }
    let r;
    try {
      r = als.run({ kind: 'cb', parent: s }, () => Reflect.apply(fn, this, a));
    } catch (e) {
      if (entry) entry.throws = enc(rec, e);
      throw e;
    }
    if (entry) settleInto(entry, r, rec);
    return r;
  };
  Object.defineProperty(w, 'name', { value: fn.name, configurable: true });
  Object.defineProperty(w, 'length', { value: fn.length, configurable: true });
  cbWrapperOf.set(fn, w);
  cbInfo.set(w, info);
  return w;
}

/** Funktion im Argument: Export einer umhüllten Datei → Original durchreichen; sonst als Rückruf umhüllen. */
function prepFn(f, rec, label) {
  const ex = exportByWrapper.get(f);
  if (ex) return ex.orig;
  if (wrapperByOrig.has(f)) return f;
  const info = cbInfo.get(f);
  const orig = info ? info.fn : f;
  // Rückrufe aus Ereignis-Argumenten gehören der Sitzung: das Objekt kann sie behalten (attachSink) und später rufen.
  const labels = (rec.owner || rec).cbLabels;
  if (!labels.has(orig)) labels.set(orig, label);
  const w = wrapCallback(orig);
  if (rec.session) cbInfo.get(w).sessions.add(rec);
  else if (rec.owner) cbInfo.get(w).sessions.add(rec.owner);
  return w;
}

function hasFn(o, depth) {
  if (depth > 3) return false;
  for (const k of Object.keys(o)) {
    let v;
    try {
      v = o[k];
    } catch {
      continue;
    }
    if (typeof v === 'function') return true;
    if (isPlainObject(v) && hasFn(v, depth + 1)) return true;
  }
  return false;
}

/** Behälter mit Rückrufen: Proxy (Änderungen gehen ans Original, `this` bleibt das Original). */
function prepContainer(o, rec, label, depth) {
  for (const k of Object.keys(o)) {
    let v;
    try {
      v = o[k];
    } catch {
      continue;
    }
    if (typeof v === 'function') prepFn(v, rec, `${label}.${k}`);
    else if (isPlainObject(v) && depth < 3 && hasFn(v, depth + 1)) prepContainer(v, rec, `${label}.${k}`, depth + 1);
  }
  if (Object.isFrozen(o) || Object.isSealed(o) || !Object.isExtensible(o)) {
    addFlag(rec, 'opaque-arg'); // eingefrorener Behälter: Rückrufe darin bleiben unbeobachtet
    return o;
  }
  let p = argProxyOf.get(o);
  if (!p) {
    p = new Proxy(o, {
      get(t, k) {
        const v = Reflect.get(t, k, t);
        const d = Object.getOwnPropertyDescriptor(t, k);
        if (d && !d.configurable && !d.writable && 'value' in d) return v;
        if (typeof v === 'function') {
          if (exportByWrapper.has(v)) return exportByWrapper.get(v).orig;
          if (wrapperByOrig.has(v)) return v;
          return wrapCallback(cbInfo.get(v)?.fn ?? v);
        }
        if (isPlainObject(v) && hasFn(v, 1)) return argProxyOf.get(v) ?? v;
        return v;
      },
    });
    argProxyOf.set(o, p);
  }
  return p;
}

function prepareArgs(args, rec, prefix = '') {
  const out = args.slice();
  for (let i = 0; i < out.length; i++) {
    const v = out[i];
    if (typeof v === 'function') out[i] = prepFn(v, rec, `${prefix}${i}`);
    else if (isPlainObject(v) && hasFn(v, 0)) out[i] = prepContainer(v, rec, `${prefix}${i}`, 0);
  }
  return out;
}

// --- Ergebnisse, Fabriken, Sitzungen ------------------------------------------------------------------------------------

function isFactoryResult(v) {
  if (typeof v === 'function') return !exportByWrapper.has(v) && !wrapperByOrig.has(v) && !cbInfo.has(v);
  if (!isPlainObject(v)) return false;
  return Object.keys(v).some((k) => {
    const d = Object.getOwnPropertyDescriptor(v, k);
    return d && 'value' in d && typeof d.value === 'function';
  });
}

/** Rückgabewert für den Aufrufer: Original-Export → Hülle (Identität wie über den Namensraum), Fabrik → Sitzung. */
function substitute(v, rec) {
  if (typeof v === 'function' && wrapperByOrig.has(v)) return wrapperByOrig.get(v);
  if (v !== null && (typeof v === 'object' || typeof v === 'function')) {
    const s = sessionByTarget.get(v);
    if (s) return s.proxy;
    if (rec && !rec.owner && isFactoryResult(v)) return openSession(rec, v).proxy;
  }
  return v;
}

function openSession(rec, target) {
  const session = {
    rec,
    target,
    proxy: null,
    seq: 0,
    returned: new WeakMap(),
    methodName: new Map(),
    pending: 0,
  };
  rec.session = session;
  rec.events = [];
  session.returned.set(target, 0);
  // Rückrufe aus den Fabrik-Argumenten gehören ab jetzt zur Sitzung (Aufruf außerhalb → markieren).
  for (const fn of rec.cbLabels.keys()) cbInfo.get(cbWrapperOf.get(fn))?.sessions.add(rec);
  if (typeof target === 'function') {
    session.proxy = sessionMethod(session, '()', target);
  } else {
    const frozen = Object.isFrozen(target) || Object.isSealed(target) || !Object.isExtensible(target);
    const wrapped = new Map();
    for (const k of Object.keys(target)) {
      const d = Object.getOwnPropertyDescriptor(target, k);
      if (d && 'value' in d && typeof d.value === 'function') {
        const w = sessionMethod(session, k, d.value);
        wrapped.set(k, w);
        session.methodName.set(d.value, k);
        session.methodName.set(w, k);
      }
    }
    if (frozen) {
      const copy = Object.create(Object.getPrototypeOf(target));
      for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(target))) {
        Object.defineProperty(copy, k, wrapped.has(k) ? { ...d, value: wrapped.get(k) } : d);
      }
      if (Object.isFrozen(target)) Object.freeze(copy);
      else if (Object.isSealed(target)) Object.seal(copy);
      else Object.preventExtensions(copy);
      session.proxy = copy;
    } else {
      session.proxy = new Proxy(target, {
        get(t, k) {
          const v = Reflect.get(t, k, t);
          if (typeof v === 'function' && wrapped.has(k) && session.methodName.get(v) === k) return wrapped.get(k);
          if (typeof v === 'function' && !wrapped.has(k) && typeof k === 'string' && Object.hasOwn(t, k)) {
            const w = sessionMethod(session, k, v); // später ergänzte Methode
            wrapped.set(k, w);
            session.methodName.set(v, k);
            session.methodName.set(w, k);
            return w;
          }
          return v;
        },
      });
    }
  }
  session.returned.set(session.proxy, 0);
  markTurn(session);
  sessionByTarget.set(target, session);
  sessionByTarget.set(session.proxy, session); // die Hülle selbst nie noch einmal umhüllen
  sessions.push(session);
  return session;
}

/** Merker für Microtask-Punkte: läuft erst, wenn der aufrufende (Test-)Code abgibt. */
function markTurn(session) {
  session.markRan = false;
  queueMicrotask(() => {
    session.markRan = true;
  });
}

function sessionMethod(session, name, origFn) {
  const w = function (...a) {
    if (new.target) return Reflect.construct(origFn, a, new.target);
    const self = this === session.proxy ? session.target : this;
    const srec = session.rec;
    if (srec.events.length >= CFG.maxEvents) {
      addFlag(srec, 'events-truncated');
      return Reflect.apply(origFn, self, a);
    }
    // Lag seit dem vorigen Beginn (bzw. der Fabrik) ein Microtask-Punkt (`await` im Test)? Dann muss das Abspielen
    // vor diesem Beginn ebenfalls die Warteschlange leeren (Codex be9b43b P2).
    const yielded = session.markRan === true;
    markTurn(session);
    const ev = { i: ++session.seq, m: name, flags: new Set(), ext: [], cbLabels: new Map(), owner: srec, done: false, start: ++seqClock, yielded };
    srec.events.push(ev);
    const callArgs = prepareArgs(a, ev, `@${ev.i}.`);
    ev.args = encArgs(ev, a, session);
    ev.argsCanon = canonical(ev.args);
    ev.rawArgs = a;
    return invoke(ev, origFn, self, callArgs, session);
  };
  Object.defineProperty(w, 'name', { value: origFn.name || name, configurable: true });
  Object.defineProperty(w, 'length', { value: origFn.length, configurable: true });
  return w;
}

function finishRec(rec, outcome, session) {
  internal += 1;
  try {
    if ('throws' in outcome) rec.throws = enc(rec, outcome.throws, session);
    else rec.result = enc(rec, outcome.value, session);
    const after = encode(rec.rawArgs, hooksFor(rec, session));
    if (canonical(after) !== rec.argsCanon) rec.argsAfter = after;
    rec.rawArgs = null;
    for (const m of mockedApis()) addFlag(rec, m);
    rec.done = true;
    if (session && !('throws' in outcome)) {
      const v = outcome.value;
      if (v !== null && (typeof v === 'object' || typeof v === 'function') && !session.returned.has(v)) session.returned.set(v, rec.i);
    }
    if (rec.owner) rec.end = ++seqClock;
    else if (!rec.session) emitPure(rec);
  } finally {
    internal -= 1;
  }
}

/** Gemeinsamer Ablauf für Export-Aufrufe und Sitzungs-Methoden. */
function invoke(rec, fn, self, callArgs, session) {
  const parent = als.getStore();
  const st = { kind: 'rec', rec, parent };
  reobserve();
  for (const m of mockedApis()) addFlag(rec, m);
  let r;
  try {
    r = als.run(st, () => Reflect.apply(fn, self, callArgs));
  } catch (e) {
    finishRec(rec, { throws: e }, session);
    noteNested(parent, rec);
    throw e;
  }
  if (r && typeof r === 'object' && typeof r.then === 'function' && r instanceof Promise) {
    rec.async = true;
    if (session) session.pending += 1;
    r.then(
      (v) => {
        if (session) session.pending -= 1;
        finishRec(rec, { value: v }, session);
        noteNested(parent, rec);
      },
      (e) => {
        if (session) session.pending -= 1;
        finishRec(rec, { throws: e }, session);
        noteNested(parent, rec);
      },
    );
    return r; // dasselbe Promise (Identität), Ergebnis wird beim Abschluss festgehalten
  }
  const out = substitute(r, rec);
  finishRec(rec, { value: r }, session);
  noteNested(parent, rec);
  return out;
}

/** Verschachtelter Aufruf eines „ambient“-Moduls (Zustandsleser) als Eingabe des äußeren Aufrufs vermerken. */
function noteNested(parent, rec) {
  if (!parent || parent.kind !== 'rec' || !rec.ambient) return;
  const entry = { call: `${rec.modul}#${rec.fn}`, args: rec.args };
  if ('throws' in rec) entry.throws = rec.throws;
  else entry.result = rec.result;
  pushExt(parent.rec, entry);
}

function flagsOf(rec) {
  return [...rec.flags].sort();
}

/** Zeitmarken (`settled` der Rückruf-Promises, Beginn/Ende der Ereignisse) auf 1, 2, … abbilden. */
function tickMap(raw) {
  const sorted = [...new Set(raw.filter((t) => t != null))].sort((a, b) => a - b);
  return new Map(sorted.map((t, k) => [t, k + 1]));
}
const settledTicks = (list) => list.filter((x) => x.settled != null).map((x) => x.settled);
const normExt = (list, tick) => list.map((x) => (x.settled != null ? { ...x, settled: tick.get(x.settled) } : x));

function emitPure(rec) {
  if (!rec.emit) return;
  const vec = { v: 1, modul: rec.modul, fn: rec.fn, args: rec.args };
  if ('throws' in rec) vec.throws = rec.throws;
  else vec.result = rec.result;
  if (rec.argsAfter) vec.argsAfter = rec.argsAfter;
  if (rec.async) vec.async = true;
  if (rec.ext.length) vec.ext = normExt(rec.ext, tickMap(settledTicks(rec.ext)));
  if (rec.clock) vec.clock = [...rec.clock].sort();
  if (rec.notes) vec.notes = [...rec.notes].sort();
  const f = flagsOf(rec);
  if (f.length) vec.impure = f;
  store(rec.modul, rec.fn, vec);
}

function finalizeSession(session) {
  const rec = session.rec;
  if (session.finalized || !rec.emit) return;
  session.finalized = true;
  if (!rec.done) addFlag(rec, 'unsettled');
  // Reihenfolge von Beginn/Ende der Ereignisse und Erledigung der Rückruf-Promises je Sitzung neu durchzählen
  // (1, 2, …): unabhängig von anderen Sitzungen im Prozess.
  const raw = [...settledTicks(rec.ext)];
  for (const ev of rec.events) {
    raw.push(ev.start, ...settledTicks(ev.ext));
    if (ev.async && ev.end != null) raw.push(ev.end);
  }
  const tick = tickMap(raw);
  const anyAsync = rec.events.some((ev) => ev.async) || raw.length > rec.events.length;
  const events = [];
  for (const ev of rec.events) {
    if (!ev.done) addFlag(rec, 'unsettled');
    const e = { i: ev.i, m: ev.m, args: ev.args };
    if ('throws' in ev) e.throws = ev.throws;
    else if ('result' in ev) e.result = ev.result;
    if (ev.argsAfter) e.argsAfter = ev.argsAfter;
    if (anyAsync) {
      e.start = tick.get(ev.start);
      if (ev.yielded) e.yield = true;
    }
    if (ev.async) {
      e.async = true;
      e.end = ev.end != null ? tick.get(ev.end) : null;
    }
    if (ev.ext.length) e.ext = normExt(ev.ext, tick);
    if (ev.clock) e.clock = [...ev.clock].sort();
    const f = flagsOf(ev);
    if (f.length) e.impure = f;
    events.push(e);
  }
  const vec = { v: 1, modul: rec.modul, fn: rec.fn, args: rec.args, result: rec.result, events };
  if (rec.ext.length) vec.ext = normExt(rec.ext, tick);
  if (rec.clock) vec.clock = [...rec.clock].sort();
  if (rec.notes) vec.notes = [...rec.notes].sort();
  const f = flagsOf(rec);
  if (f.length) vec.impure = f;
  store(rec.modul, rec.fn, vec);
}

// --- Schnittstelle für die Hüllen-Module (loader.mjs) ------------------------------------------------------------------

/** Modul-Einstellungen (vom Loader über register.mjs). */
export function configureModules(list) {
  for (const m of list) {
    moduleCfg.set(m.id, { emit: m.emit !== false, ambient: m.ambient === true, exclude: new Set(m.exclude || []) });
  }
}

/** Hülle registrieren (einmal je Modul-Instanz). */
export function __vecRegister(modul, ns, wrappers) {
  for (const [name, w] of Object.entries(wrappers)) {
    const orig = ns[name];
    if (typeof orig !== 'function') continue;
    exportByWrapper.set(w, { modul, name, orig });
    if (!wrapperByOrig.has(orig)) wrapperByOrig.set(orig, w);
    try {
      Object.defineProperty(w, 'length', { value: orig.length, configurable: true });
    } catch {
      /* egal */
    }
  }
}

/** Aufruf eines umhüllten Exports. */
export function __vecCall(modul, name, orig, self, args, newTarget) {
  if (typeof orig !== 'function') return orig; // kein Funktions-Export (Loader-Schätzung daneben)
  if (newTarget) return Reflect.construct(orig, args, newTarget);
  const mc = moduleCfg.get(modul) || { emit: true, ambient: false, exclude: new Set() };
  if (mc.exclude.has(name)) return Reflect.apply(orig, self, args);
  const rec = {
    modul,
    fn: name,
    emit: mc.emit,
    ambient: mc.ambient,
    flags: new Set(),
    ext: [],
    cbLabels: new Map(),
    owner: null,
    session: null,
    done: false,
  };
  const callArgs = prepareArgs(args, rec);
  rec.args = encArgs(rec, args, null);
  rec.argsCanon = canonical(rec.args);
  rec.rawArgs = args;
  return invoke(rec, orig, self, callArgs, null);
}

export const _internal = { CFG, buckets, flush, mockedApis, DateProxy, LIMITS };
