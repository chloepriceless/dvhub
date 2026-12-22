// Selbstprüfung des Golden-Vektor-Hooks an einer eigenen Fixture (kein DVhub-Code nötig, nur acorn).
//   DVHUB_VEC_ACORN_FROM=<Ordner mit node_modules/acorn> node --test tools/node-vectors/hook/selftest.test.mjs
// run.mjs ruft das mit dem DVhub-Worktree auf. Geprüft wird:
//   * Aufzeichnung: rein, Fehler, Sonderwerte, Mutation, async, Sitzung mit Rückrufen, Uhr mit Wert, Zufall/Timer/
//     versteckter Zustand als unrein;
//   * Abspielen gegen das Original ist grün — und wird ROT, sobald ein Ergebnis, ein Rückruf-Ergebnis oder ein
//     Uhrwert absichtlich verfälscht ist;
//   * der Fixture-Lauf gibt mit und ohne Hook dieselbe Ausgabe.

import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { after, test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { exportedFunctions, loadAcorn, _setAcorn } from './loader.mjs';
import { readRaw } from './merge.mjs';
import { canonical, decode, encode } from './serialize.mjs';
import { createVerifier } from './verify.mjs';

const HOOK = path.dirname(fileURLToPath(import.meta.url));
const ACORN_FROM = process.env.DVHUB_VEC_ACORN_FROM || '';
const acorn = ACORN_FROM ? loadAcorn(ACORN_FROM) : null;
const skip = acorn ? false : 'DVHUB_VEC_ACORN_FROM fehlt (Ordner mit node_modules/acorn, z. B. …/dvhub)';

const MOD = `
import { flagOn } from './amb.js';
export function add(a, b) { return a + b; }
export const twice = (x) => x * 2;
export function clockVal() { return Date.now(); }
export function newDateIso() { return new Date().toISOString(); }
export function rnd() { return Math.random() < 2; }
export function usesTimer() { setTimeout(() => {}, 0); return 1; }
export function mutate(o) { o.x = 1; return true; }
export function boom() { throw new TypeError('kaputt'); }
export function special() {
  return { u: undefined, n: NaN, i: -Infinity, z: -0, d: new Date(0), m: new Map([[1, 'a']]), s: new Set([2]), big: 5n };
}
export function protoKey() { return { ['__proto__']: 1, b: 2 }; }
export async function asyncAdd(a, b) { await null; return a + b; }
let probe = () => false;
export function setProbe(f) { probe = f; }
export function probed() { return probe() === true; }
export function apply(f, x) { return f(x) + 1; }
export function createCounter({ onChange, now }) {
  let n = 0;
  return {
    inc(by = 1) { n += by; onChange(n); return n; },
    get: () => n,
    async later() { await null; return now() + n; },
  };
}
export const NOT_A_FN = Object.freeze({ a: 1 });
export function usesAmbient() { return flagOn() ? 'an' : 'aus'; }
export function createStore(write) {
  let last;
  return { async put(x) { await write(x); last = x; }, get() { return last; } };
}
export async function laterMutate(a) {
  queueMicrotask(() => queueMicrotask(() => { a.x = 1; }));
  return 1;
}
export function createLazy() {
  let last;
  return { async put(x) { await null; last = x; }, get() { return last; } };
}
`;

// Zustandsleser (ambient): eigener Modulzustand, keine eigenen Vektoren.
const AMB = `
let flag = false;
export function setFlag(v) { flag = v; }
export function flagOn() { return flag; }
`;

const DRIVE = `
import * as m from './mod.js';
import { setFlag } from './amb.js';
const out = [];
out.push(m.add(1, 2), m.twice(4), typeof m.clockVal(), m.newDateIso().length, m.rnd(), m.usesTimer());
const o = { y: 2 }; m.mutate(o); out.push(o.x);
try { m.boom(); } catch (e) { out.push(e.name); }
out.push(Object.keys(m.special()).length, Object.keys(m.protoKey()).length, await m.asyncAdd(2, 3));
m.setProbe(() => true); out.push(m.probed());
out.push(m.apply((x) => x * 10, 4));
const seen = [];
const c = m.createCounter({ onChange: (n) => seen.push(n), now: () => 1000 });
out.push(c.inc(), c.inc(2), c.get(), await c.later(), seen.join('+'));
out.push(m.NOT_A_FN.a);
setFlag(true); out.push(m.usesAmbient());
// Überlappende Writes, in umgekehrter Reihenfolge erledigt (Codex 5d05d75 P2).
const resolves = new Map();
const st = m.createStore((x) => new Promise((r) => resolves.set(x, r)));
const pa = st.put('A'); const pb = st.put('B');
resolves.get('B')(); await pb; resolves.get('A')(); await pa;
out.push(st.get());
// Synchroner get() direkt nach async put() (Codex 94e460c P2) …
const lz = m.createLazy(); const pl = lz.put('X'); out.push(String(lz.get())); await pl; out.push(lz.get());
// … und mit Abgabe dazwischen (Codex be9b43b P2): get() sieht 'Y' schon vor dem Ende von put().
const ly = m.createLazy(); const py = ly.put('Y'); await null; out.push(ly.get()); await py;
// Abgabe VOR put(), dann put() und get() synchron (Codex 66c7db4 P2): get() sieht noch nichts.
await null; const lw = m.createLazy(); await null; const pw = lw.put('W'); out.push(String(lw.get())); await pw;
const lm = { y: 0 }; out.push(await m.laterMutate(lm)); await null; await null;
// … und ein offener Rückruf über einen get() hinweg (Fehlschlag darf das Abspielen nicht anhalten).
const r2 = new Map();
const st2 = m.createStore((x) => new Promise((r) => r2.set(x, r)));
const pc = st2.put('C'); out.push(String(st2.get())); r2.get('C')(); await pc;
console.log(JSON.stringify(out));
`;

const MODULES = [{ id: 'mod.js' }, { id: 'amb.js', emit: false, ambient: true }];

function fixture() {
  const dir = fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'dvhub-vec-selftest-'));
  fs.writeFileSync(path.join(dir, 'package.json'), '{"type":"module"}');
  fs.writeFileSync(path.join(dir, 'mod.js'), MOD);
  fs.writeFileSync(path.join(dir, 'amb.js'), AMB);
  fs.writeFileSync(path.join(dir, 'drive.mjs'), DRIVE);
  fs.writeFileSync(path.join(dir, 'modules.json'), JSON.stringify({ modules: MODULES }));
  return dir;
}

function drive(dir, withHook) {
  const env = { ...process.env, NODE_OPTIONS: '' };
  const argv = ['drive.mjs'];
  if (withHook) {
    Object.assign(env, {
      DVHUB_VEC_DVHUB: dir,
      DVHUB_VEC_MODULES: path.join(dir, 'modules.json'),
      DVHUB_VEC_RAW: path.join(dir, 'raw'),
      DVHUB_VEC_ACORN_FROM: ACORN_FROM,
      DVHUB_VEC_SCOPE: 'alle', // Fixture liegt nicht unter dvhub/test/
    });
    argv.unshift(`--import=${path.join(HOOK, 'register.mjs')}`);
  }
  const r = spawnSync(process.execPath, argv, { cwd: dir, env, encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
  return r.stdout.trim();
}

let cache = null;
after(() => {
  if (cache) fs.rmSync(cache.dir, { recursive: true, force: true }); // Fixture-Ordner wegräumen
});
function recorded() {
  if (cache) return cache;
  const dir = fixture();
  const plain = drive(dir, false);
  const hooked = drive(dir, true);
  const fns = readRaw(path.join(dir, 'raw'));
  const byFn = new Map();
  for (const b of fns.values()) byFn.set(b.fn, [...b.pure.values(), ...b.impure.values()].map((e) => e.vec));
  cache = { dir, plain, hooked, byFn };
  return cache;
}
const one = (fn) => {
  const list = recorded().byFn.get(fn) || [];
  assert.equal(list.length, 1, `${fn}: genau ein Vektor erwartet, ${list.length} da`);
  return list[0];
};
let verifierCache = null;
const verifier = () => (verifierCache ||= createVerifier({ dvhubDir: recorded().dir, modules: MODULES, acornFrom: ACORN_FROM }));

test('Kodierung: Sonderwerte hin und zurück', () => {
  const v = { u: undefined, n: NaN, i: Infinity, z: -0, d: new Date(5), m: new Map([['k', 1]]), s: new Set([1]), b: 7n, e: new RangeError('x'), $d: 1 };
  const e = encode(v);
  assert.deepEqual(e.$object.find(([k]) => k === 'n')[1], { $num: 'NaN' });
  assert.equal(canonical(encode(decode(e))), canonical(e));
});

test('acorn: Funktions-Exporte, keine Re-Exporte, keine Klassen', { skip }, () => {
  _setAcorn(acorn);
  const src = `export function a() {} export const b = () => 1; export const c = 3; export class D {}
    function e() {} export { e, e as f }; export { g } from './x.js'; export * from './y.js'; export default function () {}`;
  assert.deepEqual(exportedFunctions(src), { names: ['a', 'b', 'e', 'f'], defaultKind: 'fn' });
});

test('mit und ohne Hook dieselbe Ausgabe', { skip }, () => {
  const { plain, hooked } = recorded();
  assert.equal(hooked, plain);
});

test('Aufzeichnung: rein, Fehler, Sonderwerte, Mutation, async', { skip }, () => {
  assert.deepEqual(one('add').args, [1, 2]);
  assert.equal(one('add').result, 3);
  assert.equal(one('twice').result, 8);
  assert.deepEqual(one('boom').throws, { $error: { name: 'TypeError', message: 'kaputt' } });
  const s = one('special').result;
  assert.deepEqual([s.u, s.n, s.i, s.z, s.d, s.big], [{ $undefined: true }, { $num: 'NaN' }, { $num: '-Infinity' }, { $num: '-0' }, { $date: '1970-01-01T00:00:00.000Z' }, { $bigint: '5' }]);
  assert.deepEqual(one('protoKey').result, JSON.parse('{"__proto__":1,"b":2}'));
  assert.deepEqual(one('mutate').argsAfter, [{ x: 1, y: 2 }]);
  assert.equal(one('asyncAdd').result, 5);
  assert.equal(one('asyncAdd').async, true);
  assert.equal(recorded().byFn.has('NOT_A_FN'), false);
});

test('Uhr mit Wert, Zufall/Timer/versteckter Zustand unrein', { skip }, () => {
  const c = one('clockVal');
  assert.deepEqual(c.clock, ['Date.now']);
  assert.equal(c.ext[0].clock, 'Date.now');
  assert.equal(c.ext[0].result, c.result);
  assert.equal(c.impure, undefined);
  assert.deepEqual(one('newDateIso').clock, ['new Date()']);
  assert.deepEqual(one('rnd').impure, ['Math.random']);
  assert.deepEqual(one('usesTimer').impure, ['timer']);
  assert.deepEqual(one('probed').impure, ['state:callback']);
});

test('Rückruf und Sitzung', { skip }, () => {
  const a = one('apply');
  assert.deepEqual(a.args, [{ $cb: '0' }, 4]);
  assert.deepEqual(a.ext, [{ cb: '0', args: [4], result: 40 }]);
  const s = one('createCounter');
  assert.deepEqual(s.args, [{ onChange: { $cb: '0.onChange' }, now: { $cb: '0.now' } }]);
  assert.deepEqual(s.events.map((e) => [e.m, e.result]), [['inc', 1], ['inc', 3], ['get', 3], ['later', 1003]]);
  assert.deepEqual(s.events[0].ext, [{ cb: '0.onChange', args: [1], result: 1 }]);
  assert.deepEqual(s.events[3].ext, [{ cb: '0.now', args: [], result: 1000 }]);
  assert.equal(s.events[3].async, true);
});

test('Abspielen gegen das Original: alles Reine grün', { skip }, async () => {
  const v = verifier();
  for (const [fn, list] of recorded().byFn) {
    for (const vec of list) {
      const r = await v.verify(vec);
      if (vec.impure) assert.ok(r.skip, `${fn}: unrein muss übersprungen werden`);
      else assert.deepEqual(r, { ok: true }, `${fn}: ${r.why}`);
    }
  }
});

test('verfälschtes Ergebnis wird rot (Ergebnis, Fehler, Rückruf-Antwort, Ereignis, Uhrwert)', { skip }, async () => {
  const v = verifier();
  const bad = async (vec, mutate) => {
    const copy = JSON.parse(JSON.stringify(vec));
    mutate(copy);
    const r = await v.verify(copy);
    assert.equal(r.ok, false, `verfälschter Vektor ${vec.fn} blieb grün`);
    return r.why;
  };
  assert.deepEqual(await v.verify(one('add')), { ok: true });
  await bad(one('add'), (x) => { x.result = 4; });
  await bad(one('boom'), (x) => { x.throws.$error.message = 'anders'; });
  await bad(one('mutate'), (x) => { x.argsAfter[0].x = 2; });
  await bad(one('apply'), (x) => { x.ext[0].result = 41; });
  await bad(one('apply'), (x) => { x.ext[0].args = [5]; });
  await bad(one('createCounter'), (x) => { x.events[1].result = 4; });
  await bad(one('createCounter'), (x) => { x.events[3].ext[0].result = 999; });
  await bad(one('createCounter'), (x) => { x.events[0].ext = []; });
  await bad(one('clockVal'), (x) => { x.ext[0].result += 1; });
  await bad(one('asyncAdd'), (x) => { x.result = 6; });
});

test('Zustandsleser: Antwort aus der Aufzeichnung, verfälscht → rot', { skip }, async () => {
  const a = one('usesAmbient');
  assert.equal(a.result, 'an');
  assert.deepEqual(a.ext, [{ call: 'amb.js#flagOn', args: [], result: true }]);
  assert.equal(recorded().byFn.has('flagOn'), false, 'ambient: keine eigenen Vektoren');
  const v = verifier();
  assert.deepEqual(await v.verify(a), { ok: true });
  const bad = JSON.parse(JSON.stringify(a));
  bad.ext[0].result = false;
  assert.equal((await v.verify(bad)).ok, false, 'widersprüchliche Zustandsleser-Antwort blieb grün');
  const noCall = JSON.parse(JSON.stringify(a));
  noCall.ext = [];
  assert.equal((await v.verify(noCall)).ok, false, 'fehlender Zustandsleser-Eintrag blieb grün');
});

test('Zeitleiste: Beginn-Schritte synchron, Fehlschlag mit offenem Rückruf hält nicht an', { skip }, async () => {
  const v = verifier();
  const lazies = recorded().byFn.get('createLazy');
  const lazy = lazies.find((x) => x.events.length === 3);
  assert.deepEqual(lazy.events.map((e) => [e.m, e.result]), [['put', { $undefined: true }], ['get', { $undefined: true }], ['get', 'X']]);
  assert.deepEqual(await v.verify(lazy), { ok: true });
  const afterYield = lazies.find((x) => x.events.length === 2 && x.events[0].yield === true);
  assert.deepEqual(afterYield.events.map((e) => [e.m, e.result, e.yield ?? false]), [['put', { $undefined: true }, true], ['get', { $undefined: true }, false]]);
  assert.deepEqual(await v.verify(afterYield), { ok: true }, 'nach yield-Beginn folgt get() synchron');
  const yielded = lazies.find((x) => x.events.length === 2 && x.events[1].yield === true);
  assert.deepEqual(yielded.events.map((e) => [e.m, e.result, e.yield ?? false]), [['put', { $undefined: true }, false], ['get', 'Y', true]]);
  assert.deepEqual(await v.verify(yielded), { ok: true }, 'Abgabe vor get() wird nachgespielt');
  const noYield = JSON.parse(JSON.stringify(yielded));
  delete noYield.events[1].yield;
  assert.equal((await v.verify(noYield)).ok, false, 'ohne yield-Marke muss get() undefined sehen');
  const lm = one('laterMutate');
  assert.equal(lm.argsAfter, undefined, 'Argumente bei der Erledigung unverändert');
  assert.deepEqual(await v.verify(lm), { ok: true }, 'Prüfung bei der Erledigung, nicht danach');
  const store2 = recorded().byFn.get('createStore').find((x) => x.events.length === 2);
  assert.deepEqual(await v.verify(store2), { ok: true });
  const bad = JSON.parse(JSON.stringify(store2));
  bad.events[1].result = 'Z';
  const r = await Promise.race([v.verify(bad), new Promise((res) => setTimeout(() => res('hängt'), 5000))]);
  assert.notEqual(r, 'hängt', 'verify() hängt nach einem Fehlschlag');
  assert.equal(r.ok, false);
});

test('Überlappende async-Rückrufe: Erledigung in aufgezeichneter Reihenfolge, vertauscht → rot', { skip }, async () => {
  const s = recorded().byFn.get('createStore').find((x) => x.events.length === 3);
  assert.deepEqual(s.events.map((e) => [e.m, e.result]), [['put', { $undefined: true }], ['put', { $undefined: true }], ['get', 'A']]);
  const [a, b] = [s.events[0].ext[0], s.events[1].ext[0]];
  assert.ok(b.settled < a.settled, 'B wurde vor A erledigt');
  const v = verifier();
  assert.deepEqual(await v.verify(s), { ok: true });
  const swapped = JSON.parse(JSON.stringify(s));
  [swapped.events[0].ext[0].settled, swapped.events[1].ext[0].settled] = [b.settled, a.settled];
  assert.equal((await v.verify(swapped)).ok, false, 'vertauschte Erledigung blieb grün');
});
