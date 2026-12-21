// Node-Seite der PVGIS-Vektoren (pvgis-expected-production.js @84694cce): reine Funktionen, Abruf je Dachfläche gegen
// eine Attrappe (Antworten nach Drehbuch, aufgezeichnet werden die URLs), Zwischenspeicher-Datei und der Dienst
// (refresh) in einem Wegwerf-Ordner. Nur erfundene Werte, keine Netzanfrage. Aufruf:
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node pvgis-node.mjs <node-dvhub-dir> ../data/pvgis-node.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [dir, outFile] = process.argv.slice(2);
const m = await import(pathToFileURL(path.join(dir, 'pvgis-expected-production.js')).href);

const body = (base, extra = {}) => JSON.stringify({
  outputs: { monthly: { fixed: Array.from({ length: 12 }, (_, i) => ({ month: i + 1, E_m: Math.round((base + i * 7.123 + (i % 3) * 0.456) * 100) / 100, ...extra })) } },
});
const ok = (base) => ({ status: 200, body: body(base) });

function fetcher(script) {
  const urls = [];
  const impl = async (url, opts) => {
    urls.push(url);
    if (!opts?.signal) throw new Error('kein Abbruchsignal');
    const r = script.shift();
    if (!r) throw new Error('Drehbuch leer');
    if (r.throw) throw new Error('netz');
    return { ok: r.status >= 200 && r.status < 300, status: r.status, json: async () => JSON.parse(r.body) };
  };
  return { impl, urls, left: () => script.length };
}
const strip = (r) => (r ? { ...r, fetchedAt: typeof r.fetchedAt } : r);

const out = { aspect: [], hash: [], geometry: [], resolve: [], compute: [], cached: [], refresh: [] };

for (const a of [0, 90, 180, 270, 359, 360, 450, -90, -180, -200, 45.5, 225, 181, 539]) out.aspect.push({ a, r: m.azimuthDegToPvgisAspect(a) });

const planeSets = [
  [{ kwp: 9, tiltDeg: 25, azimuthDeg: 0 }, { kwp: 18, tiltDeg: 40, azimuthDeg: 180 }],
  [{ kwp: 18, tiltDeg: 40, azimuthDeg: 180 }, { kwp: 9, tiltDeg: 25, azimuthDeg: 0 }],
  [{ kwp: 9.5, tiltDeg: 5, azimuthDeg: 180 }, { kwp: 9, tiltDeg: 5, azimuthDeg: 180 }, { kwp: 10, tiltDeg: 5, azimuthDeg: 180 }],
  [{ kwp: '9.5', tiltDeg: '30', azimuthDeg: '170' }],
  [{ kwp: 0.001, tiltDeg: 0, azimuthDeg: -45 }, { kwp: 1e-7, tiltDeg: 60, azimuthDeg: 90 }],
  [{ kwp: 12.34567, tiltDeg: 33.3333, azimuthDeg: 181.5 }, { kwp: 12.34567, tiltDeg: 33.3333, azimuthDeg: 181 }],
  [],
];
for (const planes of planeSets) for (const [lat, lon, loss] of [[48.12345, 11.5, 14], [52.5, 13.4049999, 14], [-33.9, 151.2, 10], ['48.1', '11.2', 14], [undefined, 1, 14], [48, 11, 0.5]]) {
  out.hash.push({ lat, lon, planes, loss, h: m.pvgisInputsHash({ lat, lon, planes, lossPct: loss }) });
}

const geomIn = [
  [{ kwp: 5, tiltDeg: 30, azimuthDeg: 180 }, null, {}, { kwp: 0, tiltDeg: 1, azimuthDeg: 1 }, { kwp: -1, tiltDeg: 1, azimuthDeg: 1 }, { kwp: 3 },
    { kwp: 3, tiltDeg: null, azimuthDeg: 90 }, { kwp: '4', tiltDeg: '10', azimuthDeg: '' }, { kwp: 2, tiltDeg: 'x', azimuthDeg: 90 }, { kwp: true, tiltDeg: 1, azimuthDeg: 1 },
    { kwp: [7], tiltDeg: [1], azimuthDeg: 1 }, 0, 'text', { kwp: 1e400, tiltDeg: 1, azimuthDeg: 1 }],
  'kein Array', null, undefined, {},
];
for (const g of geomIn) out.geometry.push({ in: g === undefined ? '__undefined__' : g, r: m.planesWithGeometry(g) });

const S = (kwp, t, a) => ({ kwp, tiltDeg: t, azimuthDeg: a });
const cfgs = [
  { forecast: { pv: { strings: [S(9, 25, 0), S(18, 40, 180)] } }, userEnergyPricing: { pvPlants: [S(99, 1, 1)] } },
  { forecast: { pv: { strings: [{ kwp: 5 }] } }, userEnergyPricing: { pvPlants: [S(7, 20, 170), { ...S(8, 20, 170), sizeMissing: true }, { ...S(6, 20, 170), sizeMissing: false }] } },
  { forecast: { pv: { strings: [] } }, userEnergyPricing: { pvPlants: [{ ...S(8, 20, 170), sizeMissing: true }] } },
  { forecast: { pv: {} } },
  { userEnergyPricing: { pvPlants: 'x' } },
  {}, null, undefined,
  { forecast: { pv: { strings: 'x' } }, userEnergyPricing: { pvPlants: [null, S(2, 3, 4), 5] } },
];
for (const c of cfgs) {
  let r;
  try { r = m.resolvePlanesFromConfig(c); } catch (e) { r = { throws: e.message }; }
  out.resolve.push({ cfg: c === undefined ? '__undefined__' : c, r });
}

// compute: Drehbuch je Szenario
const computeCases = [
  { name: 'zwei Flächen', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0), S(18, 40, 180)], script: [ok(500), ok(800)] },
  { name: 'Verlust 10', lat: 48.1, lon: 11.5, planes: [S(9.5, 25, 270)], lossPct: 10, script: [ok(100)] },
  { name: 'HTTP 500 bei der zweiten', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0), S(18, 40, 180), S(1, 1, 1)], script: [ok(500), { status: 500, body: '{}' }, ok(1)] },
  { name: 'kaputtes JSON', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ status: 200, body: '<html>' }] },
  { name: 'Netzfehler', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ throw: true }] },
  { name: 'elf Monate', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ status: 200, body: JSON.stringify({ outputs: { monthly: { fixed: Array.from({ length: 11 }, (_, i) => ({ month: i + 1, E_m: 1 })) } } }) }] },
  { name: 'ohne outputs', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ status: 200, body: '{}' }] },
  { name: 'Monate als Text, Lücken, Bruch', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ status: 200, body: JSON.stringify({ outputs: { monthly: { fixed: [
    { month: '1', E_m: '10.5' }, { month: 2, E_m: 'x' }, { month: 3, E_m: null }, { month: 4 }, { month: 5.5, E_m: 9 }, { month: 13, E_m: 9 }, { month: 0, E_m: 9 },
    { month: 12, E_m: 1000.005 }, { month: 12, E_m: 3 }, null, { month: 7, E_m: 1e21 }, { month: 8, E_m: -4.5 }] } } }) }] },
  { name: 'Status 204 leer', lat: 48.1, lon: 11.5, planes: [S(9, 25, 0)], script: [{ status: 204, body: '{}' }] },
  { name: 'lat NaN', lat: 'x', lon: 11.5, planes: [S(9, 25, 0)], script: [] },
  { name: 'lat Text', lat: '48.25', lon: '11.75', planes: [S(9, 25, 0)], script: [ok(300)] },
  { name: 'keine Geometrie', lat: 48, lon: 11, planes: [{ kwp: 1 }], script: [] },
  { name: 'negative Lage', lat: -33.865, lon: -70.5, planes: [S(4, 15, 0)], script: [ok(50)] },
  { name: 'Nord 315 Grad', lat: 50, lon: 8, planes: [S(4, 15, 315), S(3, 15, 45), S(2, 15, 540)], script: [ok(10), ok(20), ok(30)] },
];
for (const c of computeCases) {
  const f = fetcher([...c.script]);
  const args = { lat: c.lat, lon: c.lon, planes: c.planes, fetchImpl: f.impl };
  if (c.lossPct !== undefined) args.lossPct = c.lossPct;
  const r = await m.computePvgisMonthlyProduction(args);
  out.compute.push({ ...c, r: strip(r), urls: f.urls });
}

// Zwischenspeicher lesen
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'pvgis-'));
const cp = path.join(tmp, 'c.json');
const planesA = [S(9, 25, 0), S(18, 40, 180)];
const hashA = m.pvgisInputsHash({ lat: 48.1, lon: 11.5, planes: planesA, lossPct: 14 });
const mon = Array.from({ length: 12 }, (_, i) => i + 0.5);
const fileCases = [
  { name: 'fehlt', file: null },
  { name: 'kaputt', file: '{' },
  { name: 'ohne monthly', file: '{}' },
  { name: '11 Werte', file: JSON.stringify({ monthly: mon.slice(1) }) },
  { name: 'ok ohne Flächen', file: JSON.stringify({ monthly: mon }) },
  { name: 'ok, Hash passt', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 14, inputsHash: hashA }), planes: planesA },
  { name: 'ok, Hash passt, Reihenfolge anders', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 14, inputsHash: hashA }), planes: [planesA[1], planesA[0]] },
  { name: 'Hash passt nicht', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 14, inputsHash: hashA }), planes: [S(9, 25, 1)] },
  { name: 'ohne lossPct (14)', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, inputsHash: hashA }), planes: planesA },
  { name: 'lossPct null (14)', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: null, inputsHash: hashA }), planes: planesA },
  { name: 'lossPct 10', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 10, inputsHash: hashA }), planes: planesA },
  { name: 'Flächen ohne Geometrie', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 14, inputsHash: hashA }), planes: [{ kwp: 1 }] },
  { name: 'Flächen leer', file: JSON.stringify({ monthly: mon, lat: 48.1, lon: 11.5, lossPct: 14, inputsHash: hashA }), planes: [] },
  { name: 'monthly mit Text', file: JSON.stringify({ monthly: ['1', 'x', null, ...mon.slice(3)] }) },
  { name: 'monthly ist Objekt', file: JSON.stringify({ monthly: { length: 12 } }) },
];
for (const c of fileCases) {
  fs.rmSync(cp, { force: true });
  if (c.file !== null) fs.writeFileSync(cp, c.file);
  const args = { cachePath: cp };
  if ('planes' in c) args.planes = c.planes;
  out.cached.push({ ...c, r: m.readCachedPvgisMonthly(args) });
}

// Dienst: Folgen von refresh()
const refreshCases = [
  { name: 'Erstlauf, dann Treffer, dann andere Geometrie', cfgs: [
    { forecast: { location: { latitude: 48.1, longitude: 11.5 }, pv: { strings: [S(9, 25, 0), S(18, 40, 180)] } } },
    { forecast: { location: { latitude: 48.1, longitude: 11.5 }, pv: { strings: [S(18, 40, 180), S(9, 25, 0)] } } },
    { forecast: { location: { latitude: 48.1, longitude: 11.5 }, pv: { strings: [S(9, 25, 0), S(18, 40, 175)] } } },
    { forecast: { location: { latitude: 48.2, longitude: 11.5 }, pv: { strings: [S(9, 25, 0), S(18, 40, 175)] } } },
  ], script: [ok(500), ok(800), ok(500), ok(790), ok(520), ok(810)] },
  { name: 'ohne Lage', cfgs: [{ forecast: { pv: { strings: [S(9, 25, 0)] } } }, { forecast: { location: {}, pv: { strings: [S(9, 25, 0)] } } }, { forecast: { location: { latitude: 'x', longitude: 1 }, pv: { strings: [S(9, 25, 0)] } } }], script: [] },
  { name: 'ohne Flächen', cfgs: [{ forecast: { location: { latitude: 48, longitude: 11 } } }, {}], script: [] },
  { name: 'Abruf scheitert, danach klappt es', cfgs: [
    { userEnergyPricing: { pvPlants: [S(7, 20, 170)] }, forecast: { location: { latitude: 48, longitude: 11 } } },
    { userEnergyPricing: { pvPlants: [S(7, 20, 170)] }, forecast: { location: { latitude: 48, longitude: 11 } } },
  ], script: [{ status: 503, body: '' }, ok(100)] },
  { name: 'Koordinaten als Text', cfgs: [{ forecast: { location: { latitude: '48.5', longitude: '9' }, pv: { strings: [S(3, 30, 200)] } } }], script: [ok(70)] },
];
for (const c of refreshCases) {
  const d = fs.mkdtempSync(path.join(tmp, 'r-'));
  const cachePath = path.join(d, 'reference-data', 'pvgis-expected-production.json');
  const f = fetcher([...c.script]);
  let cur = null;
  const svc = m.createPvgisExpectedProductionService({ cachePath, getCfg: () => cur, fetchImpl: f.impl });
  const steps = [];
  for (const cfg of c.cfgs) {
    cur = cfg;
    const before = f.urls.length;
    const r = await svc.refresh();
    let file = null;
    try { file = strip(JSON.parse(fs.readFileSync(cachePath, 'utf8'))); } catch { /* keine Datei */ }
    let raw = null;
    try { raw = fs.readFileSync(cachePath, 'utf8').replace(/"fetchedAt": "[^"]*"/, '"fetchedAt": "T"'); } catch { /* keine Datei */ }
    steps.push({ r, calls: f.urls.length - before, file, raw });
  }
  out.refresh.push({ name: c.name, cfgs: c.cfgs, script: c.script, steps, urls: f.urls });
}
// refresh: Schreibfehler (Elternpfad ist eine Datei)
{
  const blocker = path.join(tmp, 'blocker');
  fs.writeFileSync(blocker, 'x');
  const f = fetcher([ok(10)]);
  const svc = m.createPvgisExpectedProductionService({ cachePath: path.join(blocker, 'sub', 'c.json'), getCfg: () => ({ forecast: { location: { latitude: 1, longitude: 2 }, pv: { strings: [S(1, 2, 3)] } } }), fetchImpl: f.impl });
  const r = await svc.refresh();
  out.writeError = { r: { ...r, error: String(r.error).replace(/:.*$/, ':') } };
}
fs.writeFileSync(outFile, JSON.stringify(out, (k, v) => (v === undefined ? '__undefined__' : typeof v === 'number' && !Number.isFinite(v) ? `__num:${v}` : v), 1));
console.log('geschrieben', outFile, JSON.stringify(Object.fromEntries(Object.entries(out).map(([k, v]) => [k, v.length ?? 1]))));
fs.rmSync(tmp, { recursive: true, force: true });
