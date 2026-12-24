// test/dashboard-chart-overlay-single-flight.test.js — Leitstand auf langsamen Geräten: Historie und Prognose der
// Preiskurve werden nicht noch einmal angefragt, solange die vorige Abfrage läuft; Fehler und hängende Anfragen
// halten die Aktualisierung nicht an.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

function load(apiFetch, globals = { AbortController }) {
  const appPath = fileURLToPath(new URL('../public/app.js', import.meta.url));
  const timers = new Map();
  let id = 0;
  const sandbox = {
    console, Date, Math, Number, JSON, Intl, Set, Map, ...globals,
    setTimeout: (fn, ms) => { timers.set(++id, { fn, ms }); return id; },
    clearTimeout: (t) => timers.delete(t),
    setInterval() {}, clearInterval() {},
    window: { DVhubCommon: { apiFetch }, addEventListener() {}, setInterval() {}, clearInterval() {} },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(fs.readFileSync(appPath, 'utf8'), sandbox, { filename: path.basename(appPath) });
  return { api: sandbox.window.DVhubDashboard, timers };
}

const answer = (body) => ({ ok: true, json: async () => body });
const settle = async () => { for (let i = 0; i < 20; i += 1) await Promise.resolve(); };

test('Keine zweite Abfrage, solange die erste läuft; gezeichnet wird mit dem neuesten Stand', async () => {
  const open = [];
  const { api } = load((url) => new Promise((resolve) => open.push({ url, resolve })));
  const drawn = [];
  const loader = api.createChartOverlayLoader();
  const tick = (n) => loader.run(['/a', '/b'], (parts) => drawn.push({ n, parts: [...parts] }));
  tick(1);
  tick(2);
  tick(3);
  await settle();
  assert.deepEqual(open.map((o) => o.url), ['/a', '/b'], 'nur eine Abfrage je Pfad');
  open[0].resolve(answer({ x: 1 }));
  await settle();
  assert.equal(drawn.length, 0, 'erst wenn beide da sind');
  open[1].resolve(answer({ x: 2 }));
  await settle();
  assert.deepEqual(drawn, [{ n: 3, parts: [{ x: 1 }, { x: 2 }] }], 'einmal, mit dem Stand des letzten Takts');
  tick(4);
  await settle();
  assert.equal(open.length, 4, 'der nächste Takt fragt sofort wieder');
});

test('Nach Fehlern geht es weiter, die fehlende Antwort ist null', async () => {
  let n = 0;
  const { api } = load(async (url) => { n += 1; if (url === '/a') throw new Error('Netz weg'); return answer({ url }); });
  const drawn = [];
  const loader = api.createChartOverlayLoader();
  for (let i = 0; i < 2; i += 1) {
    loader.run(['/a', '/b'], (parts) => drawn.push([...parts]));
    await settle();
  }
  assert.equal(n, 4);
  assert.deepEqual(drawn, [[null, { url: '/b' }], [null, { url: '/b' }]]);
  // Auch ein Fehler beim Zeichnen sperrt den nächsten Takt nicht.
  loader.run(['/b'], () => { throw new Error('Zeichnen'); });
  await settle();
  loader.run(['/b'], (parts) => drawn.push([...parts]));
  await settle();
  assert.equal(drawn.length, 3);
});

test('Hängende Anfrage wird nach der Zeitgrenze abgebrochen', async () => {
  const signals = [];
  const { api, timers } = load((url, o) => new Promise((resolve, reject) => {
    signals.push(o.signal);
    o.signal.addEventListener('abort', () => reject(new Error('abgebrochen')));
  }));
  const drawn = [];
  const loader = api.createChartOverlayLoader();
  loader.run(['/a'], (parts) => drawn.push([...parts]));
  await settle();
  assert.equal(timers.size, 1);
  const [t] = timers.values();
  assert.ok(t.ms >= 30_000, 'langsame Geräte brauchen Zeit');
  t.fn();
  await settle();
  assert.ok(signals[0].aborted);
  assert.deepEqual(drawn, [[null]]);
  loader.run(['/a'], () => {});
  await settle();
  assert.equal(signals.length, 2, 'danach geht es weiter');
});

test('Zeitgrenze gilt auch für Status und Protokoll', async () => {
  const seen = [];
  const { api } = load(async (url, o) => { seen.push([url, Boolean(o?.signal)]); return answer({}); });
  await api.fetchJsonWithin('/api/status');
  assert.deepEqual(seen, [['/api/status', true]]);
  const src = fs.readFileSync(fileURLToPath(new URL('../public/app.js', import.meta.url)), 'utf8');
  assert.match(src, /fetchStatus: \(\) => fetchJsonWithin\('\/api\/status'\)/);
  assert.match(src, /fetchLog: \(\) => fetchJsonWithin\(getDashboardLogUrl\(\)\)/);
});

test('Ohne AbortController (ältere Browser) gilt die Zeitgrenze trotzdem', async () => {
  const { api, timers } = load(() => new Promise(() => {}), {});
  const drawn = [];
  const loader = api.createChartOverlayLoader();
  loader.run(['/a'], (parts) => drawn.push([...parts]));
  await settle();
  const [t] = timers.values();
  t.fn();
  await settle();
  assert.deepEqual(drawn, [[null]]);
});
