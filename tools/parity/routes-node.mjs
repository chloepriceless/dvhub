#!/usr/bin/env node
// tools/parity/routes-node.mjs — GET-Routen von Node ermitteln, solange es schema/routes.json (P00) noch nicht gibt.
//
// Node registriert Routen nicht in einer Tabelle, sondern als `if (url.pathname === …)`, `p === …`, Präfix-Prüfungen
// und in Dienst-Modulen. Darum zweistufig:
//   1. Kandidaten aus dem Quelltext am Pin: jedes Pfad-Literal '/api/…', '/dv/…' im Server-Code (ohne public/, test/,
//      node_modules/), die Routen-Inventur test/fixtures/route-inventory.json und die Frontend-Aufrufe in public/*.js.
//   2. Jeder Kandidat wird am LAUFENDEN Node mit GET angefragt. Das generische 404 („not found“, text/plain) und 405
//      heißen „keine GET-Route“; alles andere ist eine GET-Route (auch 400/401/402/403/404 mit eigener Antwort).
//
//   node tools/parity/routes-node.mjs --node-dir <node-worktree>/dvhub --url http://127.0.0.1:19411 \
//        --token <apiToken> [--out tools/parity/routes-node.json]
//
// Platzhalter-Pfade (':id', '${…}', Präfixe 'x/*') lassen sich nicht blind anfragen; sie stehen unter
// `platzhalter` im Ergebnis und bekommen Beispiele in anfragen.json.
import fs from 'node:fs';
import path from 'node:path';

const args = process.argv.slice(2);
const opt = (k, d) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : d; };
const nodeDir = path.resolve(opt('--node-dir', ''));
const base = opt('--url', 'http://127.0.0.1:19411');
const token = opt('--token', '');
const out = opt('--out', path.join(import.meta.dirname, 'routes-node.json'));
if (!fs.existsSync(path.join(nodeDir, 'server.js'))) { console.error('--node-dir zeigt nicht auf dvhub/'); process.exit(2); }

function walk(dir, acc = []) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (['node_modules', 'public', 'test', 'tests', '.git', 'python', 'docs'].includes(e.name)) continue;
    const p = path.join(dir, e.name);
    if (e.isDirectory()) walk(p, acc);
    else if (/\.(c|m)?js$/.test(e.name)) acc.push(p);
  }
  return acc;
}

const LIT = /['"`](\/(?:api|dv)\/[^'"`\s]*|\/(?:healthz|health|openapi\.json|api-docs(?:\.html|-init\.js)?))['"`]/g;
const cands = new Map(); // pfad → Set(quelle)
const placeholders = new Map();
const add = (p, src) => {
  const clean = p.split('?')[0];
  const isPh = /[:$*]|\{|\.\.\./.test(clean) || clean.endsWith('/');
  const m = isPh ? placeholders : cands;
  if (!m.has(clean)) m.set(clean, new Set());
  m.get(clean).add(src);
};
for (const f of walk(nodeDir)) {
  const src = fs.readFileSync(f, 'utf8');
  for (const m of src.matchAll(LIT)) add(m[1], `code:${path.relative(nodeDir, f)}`);
}
const inv = JSON.parse(fs.readFileSync(path.join(nodeDir, 'test/fixtures/route-inventory.json'), 'utf8')).routes;
for (const key of inv) {
  const [methods, paths] = key.split(' ');
  for (const p of paths.split('|')) add(p, `inventur:${methods}`);
}
for (const f of fs.readdirSync(path.join(nodeDir, 'public')).filter((x) => x.endsWith('.js'))) {
  const src = fs.readFileSync(path.join(nodeDir, 'public', f), 'utf8');
  for (const m of src.matchAll(/['"`](\/(?:api|dv)\/[^'"`\s]*)['"`]/g)) add(m[1], `public:${f}`);
}
add('/', 'inventur:GET');

const headers = token ? { authorization: `Bearer ${token}` } : {};
async function probe(p) {
  const ctl = AbortSignal.timeout(20_000);
  try {
    const r = await fetch(base + p, { headers, signal: ctl, redirect: 'manual' });
    const body = await r.text();
    return { status: r.status, contentType: r.headers.get('content-type') || '', generic404: r.status === 404 && body.trim() === 'not found', bytes: body.length };
  } catch (e) {
    return { status: 0, error: String(e.message || e) };
  }
}

// Pfade, die schon ein GET ohne Parameter nicht verträgt (Seiteneffekt, Außenverkehr, Websocket, sehr teuer).
// Sie werden NICHT angefragt; Begründung je Pfad steht in ausnahmen.json.
const ausnahmen = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, 'ausnahmen.json'), 'utf8')).get;
const skip = new Map(ausnahmen.map((a) => [a.pfad, a.grund]));

const routes = [];
const notGet = [];
for (const [p, srcs] of [...cands].sort(([a], [b]) => a.localeCompare(b))) {
  if (skip.has(p)) { routes.push({ method: 'GET', path: p, ausnahme: skip.get(p), quellen: [...srcs].sort() }); continue; }
  const r = await probe(p);
  if (r.status === 0) { routes.push({ method: 'GET', path: p, fehler: r.error, quellen: [...srcs].sort() }); continue; }
  if (r.generic404 || r.status === 405) { notGet.push({ path: p, status: r.status, quellen: [...srcs].sort() }); continue; }
  routes.push({ method: 'GET', path: p, status: r.status, contentType: r.contentType, quellen: [...srcs].sort() });
}
const doc = {
  schema: 'dvhub.parity.routes/1',
  erzeugt: new Date().toISOString(),
  node: 'GET-Ermittlung am laufenden Node (siehe Kopf von routes-node.mjs)',
  get: routes,
  keinGet: notGet,
  platzhalter: [...placeholders].map(([p, s]) => ({ path: p, quellen: [...s].sort() })).sort((a, b) => a.path.localeCompare(b.path)),
};
fs.writeFileSync(out, `${JSON.stringify(doc, null, 2)}\n`);
console.log(`GET-Routen: ${routes.length} (davon Ausnahmen ${routes.filter((r) => r.ausnahme).length}), kein GET: ${notGet.length}, Platzhalter: ${doc.platzhalter.length} → ${out}`);
