// Node-Abspieler: spielt Golden-Vektoren gegen das ORIGINAL-Modul ab (ohne Hook, je Vektor eine frische
// Modul-Instanz). Rückrufe ($cb), Uhr und Zustandsleser (ambient) werden durch Stellvertreter ersetzt, die die
// aufgezeichneten Antworten in derselben Reihenfolge liefern und Art und Argumente vergleichen. Ein Vektor, der sich so
// nicht reproduzieren lässt, hat einen versteckten Eingang (Modul-Zustand, Modul-Mock, Umgebung) — als Paritäts-Soll
// wäre er falsch.
//
// Zeitleiste: Haben Ereignisse/Rückrufe Zeitmarken (`start`, `end`, `settled` je Sitzung durchgezählt), werden
// Ereignis-Beginn, Ereignis-Ende und die Erledigung jedes Rückruf-Promise in genau dieser Reihenfolge abgespielt
// (Codex 5d05d75 P2: überlappende Writes, die in umgekehrter Reihenfolge quittiert werden). Derselbe Ablauf ist die
// Vorlage für den Rust-Abspieler (crates/dvhub-vectors).
//
//   node verify.mjs --dvhub <…/dvhub> <datei.jsonl> […]     (Ausgabe: je Datei grün/rot, Exit 1 bei rot)

import fs from 'node:fs';
import { register } from 'node:module';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, nextEntry, replayAls as als } from './replay-context.mjs';
import { canonical, decode, encode } from './serialize.mjs';

class Mismatch extends Error {}

const NOCTX = Symbol('ohne Kontext');
const DRAIN_MAX = 200; // Runden (setImmediate), bis ein erwarteter Schritt eintreten muss

/** Uhr-Lesung im Abspielen: aufgezeichneten Wert liefern (außerhalb eines Aufrufs: echte Uhr). */
function nextClock(label) {
  const cur = als.getStore();
  if (!cur) return NOCTX;
  const e = nextEntry(cur);
  if (!e || e.clock !== label) throw cur.fail(`${cur.name}: Uhr ${label} statt ${describe(e)}`);
  cur.pos += 1;
  return decode(e.result);
}

let clockStubs = false;
function installClockStubs() {
  if (clockStubs) return;
  clockStubs = true;
  const RealDate = globalThis.Date;
  const realNow = RealDate.now;
  const nowStub = function now() {
    const v = nextClock('Date.now');
    return v === NOCTX ? realNow.call(RealDate) : v;
  };
  globalThis.Date = new Proxy(RealDate, {
    construct(t, args, nt) {
      if (args.length === 0) {
        const v = nextClock('new Date()');
        if (v !== NOCTX) return Reflect.construct(t, [v], nt);
      }
      return Reflect.construct(t, args, nt);
    },
    apply(t, thisArg, args) {
      const v = nextClock('Date()');
      return v === NOCTX ? Reflect.apply(t, thisArg, args) : v;
    },
    get(t, k) {
      return k === 'now' ? nowStub : Reflect.get(t, k, t);
    },
  });
  if (globalThis.performance) {
    const perf = globalThis.performance;
    const realPerfNow = perf.now;
    Object.defineProperty(perf, 'now', {
      configurable: true,
      writable: true,
      value: function now() {
        const v = nextClock('performance.now');
        return v === NOCTX ? realPerfNow.call(perf) : v;
      },
    });
  }
}

/** Zustandsleser (ambient) im Abspielen durch die Hülle mit replay-ambient.mjs ersetzen (einmal je Prozess). */
let ambientRegistered = null;
function registerAmbient(dvhubDir, ids, acornFrom) {
  if (!ids.length) return;
  const key = `${dvhubDir}\u0000${ids.join(',')}`;
  if (ambientRegistered === key) return;
  if (ambientRegistered) throw new Error('verify.mjs: Zustandsleser schon für einen anderen Stand registriert');
  ambientRegistered = key;
  register('./loader.mjs', import.meta.url, {
    data: { dvhubDir, acornFrom, modules: ids, runtimeUrl: new URL('./replay-ambient.mjs', import.meta.url).href },
  });
}

function collectFnTags(v, out = new Set()) {
  if (Array.isArray(v)) for (const x of v) collectFnTags(x, out);
  else if (v && typeof v === 'object') {
    if (typeof v.$fn === 'string' && v.$fn.includes('#') && Object.keys(v).length === 1) out.add(v.$fn);
    for (const x of Object.values(v)) collectFnTags(x, out);
  }
  return out;
}

const drain = () => new Promise((r) => setImmediate(r));

/**
 * @param {{ dvhubDir: string, modules?: (string|{id: string, ambient?: boolean, emit?: boolean})[], acornFrom?: string }} o
 *   acornFrom: Ordner mit node_modules/acorn für die Zustandsleser-Hülle (Vorgabe: dvhubDir)
 */
export function createVerifier({ dvhubDir, modules = [], acornFrom = dvhubDir }) {
  installClockStubs();
  const mods = modules.map((m) => (typeof m === 'string' ? { id: m } : m));
  registerAmbient(dvhubDir, mods.filter((m) => m.ambient).map((m) => m.id), acornFrom);
  const canonNs = new Map();
  let freshSeq = 0;
  const urlOf = (modul) => pathToFileURL(path.join(dvhubDir, modul)).href;

  async function nsOf(modul) {
    if (!canonNs.has(modul)) canonNs.set(modul, await import(urlOf(modul)));
    return canonNs.get(modul);
  }

  /** Funktion → "modul#name" für alle bekannten Module (kanonische Instanzen) plus die frische Instanz. */
  async function exportLabels(freshModul, freshNs) {
    const m = new Map();
    for (const { id } of mods) {
      let ns;
      try {
        ns = await nsOf(id);
      } catch {
        continue;
      }
      for (const [k, v] of Object.entries(ns)) if (typeof v === 'function' && !m.has(v)) m.set(v, `${id}#${k}`);
    }
    for (const [k, v] of Object.entries(freshNs)) if (typeof v === 'function') m.set(v, `${freshModul}#${k}`);
    return m;
  }

  /**
   * Einen Vektor abspielen.
   * @returns {Promise<{ ok: true } | { ok: false, why: string } | { skip: string }>}
   */
  async function verify(vec) {
    if (Array.isArray(vec.impure) && vec.impure.length) return { skip: 'impure' };
    let fresh;
    try {
      fresh = await import(`${urlOf(vec.modul)}?vec-verify=${++freshSeq}`);
    } catch (e) {
      return { ok: false, why: `Modul nicht ladbar: ${e?.message || e}` };
    }
    const fn = fresh[vec.fn];
    if (typeof fn !== 'function') return { ok: false, why: `Export ${vec.fn} fehlt` };
    const labels = await exportLabels(vec.modul, fresh);
    const fnByTag = new Map();
    for (const tag of collectFnTags(vec)) {
      const i = tag.lastIndexOf('#');
      const id = tag.slice(0, i);
      const name = tag.slice(i + 1);
      const ns = id === vec.modul ? fresh : await nsOf(id).catch(() => null);
      if (typeof ns?.[name] === 'function') fnByTag.set(tag, ns[name]);
    }

    const state = { failure: null };
    const fail = (msg) => {
      if (!state.failure) state.failure = msg;
      return new Mismatch(msg);
    };
    const stubs = new Map();
    const stubLabel = new Map();
    const returned = new Map(); // Index → Objekt
    const returnedRev = new Map(); // Objekt → Index
    const methodName = new Map();
    const deferred = new Map(); // aufgezeichneter Rückruf-Eintrag → { resolve, reject } (Erledigung nach Zeitleiste)
    let api = null;

    const decHooks = {
      fn(tag) {
        if (typeof tag.$cb === 'string') return stubFor(tag.$cb);
        if (fnByTag.has(tag.$fn)) return fnByTag.get(tag.$fn);
        if (api && typeof api === 'object' && typeof api[tag.$fn] === 'function') return api[tag.$fn];
        throw fail(`unbekannte Funktion ${JSON.stringify(tag)}`);
      },
      ref(n) {
        if (!returned.has(n)) throw fail(`unbekannter Verweis $ref ${n}`);
        return returned.get(n);
      },
    };
    const encHooks = (withRefs) => ({
      fn(f) {
        if (stubLabel.has(f)) return { $cb: stubLabel.get(f) };
        if (labels.has(f)) return { $fn: labels.get(f) };
        if (withRefs && methodName.has(f)) return { $fn: methodName.get(f) };
        return null;
      },
      ref: withRefs ? (o) => (returnedRev.has(o) ? returnedRev.get(o) : null) : undefined,
    });
    const same = (actual, recorded, withRefs) => canonical(encode(actual, encHooks(withRefs))) === canonical(recorded);
    const show = (v, withRefs) => canonical(encode(v, encHooks(withRefs))).slice(0, 400);

    function stubFor(label) {
      if (stubs.has(label)) return stubs.get(label);
      const stub = function (...a) {
        const cur = als.getStore();
        if (!cur) throw fail(`Rückruf ${label} außerhalb eines Aufrufs`);
        const e = nextEntry(cur);
        if (!e || e.cb !== label) throw fail(`${cur.name}: Rückruf ${label} statt ${describe(e)}`);
        cur.pos += 1;
        if (!same(a, e.args, cur.withRefs)) throw fail(`${cur.name}: Rückruf ${label} mit anderen Argumenten ${show(a, cur.withRefs)}`);
        if ('throws' in e) throw decode(e.throws, decHooks);
        const r = e.result;
        if (r && typeof r === 'object' && '$promise' in r && Object.keys(r).length === 1) {
          const p = r.$promise;
          const settle = (res, rej) => ('resolved' in p ? res(decode(p.resolved, decHooks)) : rej(decode(p.rejected, decHooks)));
          if (p && typeof p === 'object' && e.settled != null) {
            // Erledigung kommt aus der Zeitleiste (Reihenfolge wie aufgezeichnet).
            return new Promise((res, rej) => deferred.set(e, { fire: () => settle(res, rej) }));
          }
          if (p && typeof p === 'object') return new Promise(settle);
          return new Promise(() => {}); // beim Prozessende noch offen
        }
        return decode(r, decHooks);
      };
      stubs.set(label, stub);
      stubLabel.set(stub, label);
      return stub;
    }

    function check(rec, ctx, threw, value, callArgs, withRefs) {
      if (state.failure) return;
      const what = ctx.name;
      if ('throws' in rec) {
        if (!threw) return void fail(`${what}: erwartet Fehler, bekam Ergebnis ${show(value, withRefs)}`);
        if (!same(value, rec.throws, withRefs)) return void fail(`${what}: anderer Fehler ${show(value, withRefs)}`);
      } else {
        if (threw) return void fail(`${what}: unerwarteter Fehler ${value?.message || value}`);
        if (!same(value, rec.result, withRefs)) return void fail(`${what}: anderes Ergebnis ${show(value, withRefs)}`);
      }
      if (!same(callArgs, rec.argsAfter ?? rec.args, withRefs)) return void fail(`${what}: Argumente danach anders`);
      const rest = nextEntry(ctx);
      if (rest) return void fail(`${what}: aufgezeichnet ${describe(rest)} kam nicht`);
    }

    /** Zeitleisten-Schritt „Rückruf-Promise erledigt“: warten, bis der Stellvertreter gerufen wurde, dann erledigen. */
    async function fireSettle(entry, where) {
      for (let k = 0; k < DRAIN_MAX && !deferred.has(entry) && !state.failure; k++) await drain();
      if (state.failure) return;
      const d = deferred.get(entry);
      if (!d) throw fail(`${where}: Rückruf ${entry.cb} kam vor seiner Erledigung nicht`);
      d.fire();
    }

    async function waitDone(st, where) {
      for (let k = 0; k < DRAIN_MAX && !st.done && !state.failure; k++) await drain();
      if (!st.done && !state.failure) throw fail(`${where}: endet nicht wie aufgezeichnet`);
    }

    try {
      const top = { ext: vec.ext || [], pos: 0, name: `${vec.fn}()`, withRefs: false, fail };
      const topSettles = (vec.ext || []).filter((e) => e.settled != null).sort((a, b) => a.settled - b.settled);
      const args = decode(vec.args, decHooks);
      let out;
      let threw = false;
      try {
        out = als.run(top, () => fn(...args));
      } catch (e) {
        if (e instanceof Mismatch) throw e;
        threw = true;
        out = e;
      }
      if (vec.async && !threw && out && typeof out.then === 'function') {
        // Ergebnis und Argumente bei der Erledigung prüfen — wie die Aufzeichnung (Codex be9b43b P2), nicht erst nach
        // dem begrenzten Warten (spätere Microtasks könnten die Argumente schon verändert haben).
        const st = { done: false };
        out.then(
          (v) => {
            check(vec, top, false, v, args, false);
            st.done = true;
          },
          (e) => {
            check(vec, top, true, e, args, false);
            st.done = true;
          },
        );
        if (!vec.events) for (const e of topSettles) await fireSettle(e, top.name);
        await waitDone(st, top.name);
      } else {
        check(vec, top, threw, out, args, false);
      }
      if (vec.events) {
        // Sitzung: Fabrik-Ergebnis ist geprüft, jetzt die Ereignisse.
        if (threw) throw fail('Fabrik warf');
        api = out;
        returned.set(0, api);
        returnedRev.set(api, 0);
        if (typeof api === 'object') for (const [k, v] of Object.entries(api)) if (typeof v === 'function') methodName.set(v, k);
        const states = new Map();

        const startEvent = (ev) => {
          const ctx = { ext: ev.ext || [], pos: 0, name: `Ereignis ${ev.i} ${ev.m}`, withRefs: true, fail };
          const st = { done: false };
          states.set(ev.i, st);
          const callArgs = decode(ev.args, decHooks);
          const method = ev.m === '()' ? api : api?.[ev.m];
          if (typeof method !== 'function') throw fail(`Methode ${ev.m} fehlt`);
          let r;
          let evThrew = false;
          try {
            r = als.run(ctx, () => (ev.m === '()' ? method(...callArgs) : method.apply(api, callArgs)));
          } catch (e) {
            if (e instanceof Mismatch) throw e;
            evThrew = true;
            r = e;
          }
          const settle = (isErr, v) => {
            // Erst vergleichen (wie die Aufzeichnung: Ergebnis kodieren, dann merken), dann für spätere $ref merken.
            check(ev, ctx, isErr, v, callArgs, true);
            if (!isErr && v !== null && (typeof v === 'object' || typeof v === 'function') && !returnedRev.has(v)) {
              returned.set(ev.i, v);
              returnedRev.set(v, ev.i);
            }
            st.done = true;
          };
          if (ev.async && !evThrew) {
            st.promise = Promise.resolve(r).then(
              (v) => settle(false, v),
              (e) => settle(true, e),
            );
          } else {
            settle(evThrew, r);
          }
        };

        const timed = vec.events.some((ev) => ev.start != null);
        if (!timed) {
          for (const ev of vec.events) {
            if (state.failure) break;
            startEvent(ev);
          }
        } else {
          const steps = [];
          for (const ev of vec.events) {
            // `yield`: in der Aufzeichnung lag vor diesem Beginn ein Microtask-Punkt → erst Warteschlange leeren, dann
            // synchron beginnen (kein zusätzlicher Punkt vor dem nächsten Beginn, Codex 66c7db4 P2).
            steps.push({ t: ev.start, pre: ev.yield ? drain : null, run: () => startEvent(ev) });
            if (ev.async && ev.end != null) steps.push({ t: ev.end, run: () => waitDone(states.get(ev.i), `Ereignis ${ev.i} ${ev.m}`) });
            for (const e of ev.ext || []) if (e.settled != null) steps.push({ t: e.settled, run: () => fireSettle(e, `Ereignis ${ev.i} ${ev.m}`) });
          }
          for (const e of topSettles) steps.push({ t: e.settled, run: () => fireSettle(e, top.name) });
          steps.sort((a, b) => a.t - b.t);
          for (const s of steps) {
            if (state.failure) break;
            if (s.pre) await s.pre();
            if (state.failure) break;
            // Beginn-Schritte synchron hintereinander (kein Microtask-Punkt, den es in der Aufzeichnung nicht gab,
            // Codex 94e460c P2); gewartet wird nur vor `yield`, auf Erledigung und Ende.
            const r = s.run();
            if (r) await r;
          }
        }
        // Am Schluss: offene Ereignisse begrenzt abwarten; nach einem Fehlschlag gar nicht mehr (Codex 94e460c P2).
        for (const [i, st] of states) {
          if (state.failure) break;
          if (!st.done) await waitDone(st, `Ereignis ${i}`);
        }
      }
    } catch (e) {
      if (!(e instanceof Mismatch)) fail(`Abspieler: ${e?.stack || e}`);
    }
    return state.failure ? { ok: false, why: state.failure } : { ok: true };
  }

  return { verify };
}

// --- Kommandozeile ------------------------------------------------------------------------------------------------------

async function main(argv) {
  const i = argv.indexOf('--dvhub');
  if (i < 0) {
    console.error('Aufruf: node verify.mjs --dvhub <…/dvhub> <datei.jsonl> […]');
    return 2;
  }
  const dvhubDir = path.resolve(argv[i + 1]);
  const files = argv.filter((a, k) => k !== i && k !== i + 1 && !a.startsWith('--'));
  const listPath = new URL('./modules.json', import.meta.url);
  const modules = JSON.parse(fs.readFileSync(listPath, 'utf8')).modules;
  const v = createVerifier({ dvhubDir, modules });
  let bad = 0;
  for (const f of files) {
    let ok = 0;
    let skip = 0;
    const fails = [];
    for (const line of fs.readFileSync(f, 'utf8').split('\n')) {
      if (!line.trim()) continue;
      const vec = JSON.parse(line);
      const r = await v.verify(vec);
      if (r.skip) skip += 1;
      else if (r.ok) ok += 1;
      else fails.push(`${vec.fn}: ${r.why}`);
    }
    bad += fails.length;
    console.log(`${fails.length ? '✗' : '✓'} ${path.basename(f)}: ${ok} grün, ${fails.length} rot, ${skip} unrein übersprungen`);
    for (const x of fails.slice(0, 10)) console.log(`    ${x}`);
  }
  return bad ? 1 : 0;
}

if (import.meta.url === pathToFileURL(process.argv[1] || '').href) {
  process.exitCode = await main(process.argv.slice(2));
}
