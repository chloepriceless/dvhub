#!/usr/bin/env node
// tools/parity/bank.mjs — Vergleichsbank: alle GET-Routen (und optional eine Schreibfolge) an zwei Instanzen A und B,
// Antworten vergleichen (lib/compare.mjs), Bericht schreiben.
//
//   node tools/parity/bank.mjs --a http://127.0.0.1:19411 --b http://127.0.0.1:19421 [--out DIR] [--nur REGEX]
//        [--schreiben] [--wiederholen 2] [--token T] [--statisch-dir <node>/dvhub/public] [--ohne-statisch]
//
// Exit: 0 = keine Abweichung, 1 = mindestens eine Abweichung, 2 = Bank konnte nicht laufen (Instanz weg, Eingabe falsch).
//
// Routenquelle: schema/routes.json (P00, mit Paket-Zuordnung) + tools/parity/routes-node.json (GET-Ermittlung am Node,
// routes-node.mjs) als Ergänzung; ausnahmen.json gilt für beide.
// Dazu tools/parity/anfragen.json (Anfragen mit Query/Beispiel-IDs) und alle Dateien unter public/ (statisch).
// Nur Loopback-Adressen: Die Bank fragt nie eine Box im Netz an (Schatten gegen die .60 ist ein eigenes Werkzeug).
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { compileRules, compareResponses } from './lib/compare.mjs';

const HERE = import.meta.dirname;
const REPO = path.resolve(HERE, '..', '..');

// BAUPLAN §3.3: Präfix → Paket (längster Präfix gewinnt).
export const PAKETE = [
  ['/api/status', 'P15'], ['/api/config', 'P15'], ['/api/admin', 'P15'], ['/api/setup', 'P15'], ['/api/metrics', 'P15'],
  ['/api/log', 'P15'], ['/api/keepalive', 'P15'], ['/api/integrations', 'P15'], ['/api/integration', 'P15'],
  ['/api/discovery', 'P15'], ['/api/input', 'P15'], ['/integrations', 'P15'], ['/healthz', 'P15'], ['/health', 'P15'], ['/openapi.json', 'P15'], ['/api-docs', 'P15'],
  ['/api/schedule', 'P02'], ['/api/control', 'P02'], ['/api/battery', 'P02'], ['/api/curtailment', 'P02'], ['/dv/', 'P02'],
  ['/api/feed-in-cap', 'P03'],
  ['/api/p14a', 'P04'], ['/api/peak-shaving', 'P04'], ['/api/meter', 'P04'], ['/api/grid-connection', 'P04'],
  ['/api/victron', 'P05'], ['/api/telemetry', 'P05'],
  ['/api/sungrow', 'P07'],
  ['/api/devices', 'P08'], ['/api/vehicle-evcc', 'P08'], ['/api/ocpp', 'P08'], ['/api/loadpoints', 'P08'],
  ['/api/eos', 'P09'], ['/api/optimizer', 'P09'], ['/api/forecast/inspector', 'P09'],
  ['/api/ev', 'P10'],
  ['/api/db', 'P11'], ['/api/storage', 'P11'],
  ['/api/history', 'P12'], ['/api/pv-strings', 'P12'], ['/api/costs', 'P12'], ['/api/eeg', 'P12'], ['/api/inverter-efficiency', 'P12'],
  ['/api/forecast', 'P13'],
  ['/api/epex', 'P14'], ['/api/price', 'P14'], ['/api/tariff-provider', 'P14'], ['/api/luox', 'P14'],
  ['/api/license', 'P16'], ['/api/support', 'P16'], ['/api/installer', 'P16'], ['/api/vpn', 'P16'], ['/api/notifications', 'P16'],
  ['/api/datenspende', 'P16'], ['/api/ortsnetz', 'P16'],
  ['/api/mobile-link', 'P17'], ['/api/family', 'P17'], ['/family', 'P17'],
  ['/api/eebus', 'P18'],
].sort((x, y) => y[0].length - x[0].length);
export function paketFuer(p, statisch) {
  if (statisch || p === "/" || p === "/api-docs-init.js") return "P15";
  const hit = PAKETE.find(([pre]) => p === pre || (p.startsWith(pre) && (pre.endsWith("/") || "/?.".includes(p[pre.length]))));
  return hit ? hit[1] : "?";
}

export function parseArgs(argv) {
  const o = { wiederholen: 2, schreiben: false, statisch: true, out: null, nur: null };
  for (let i = 0; i < argv.length; i++) {
    const k = argv[i];
    const v = () => argv[++i];
    if (k === '--a') o.a = v();
    else if (k === '--b') o.b = v();
    else if (k === '--out') o.out = v();
    else if (k === '--nur') o.nur = new RegExp(v());
    else if (k === '--token') o.token = v();
    else if (k === '--wiederholen') o.wiederholen = Number(v());
    else if (k === '--schreiben') o.schreiben = true;
    else if (k === '--ohne-statisch') o.statisch = false;
    else if (k === '--statisch-dir') o.statischDir = v();
    else if (k === '--toleranzen') o.toleranzen = v();
    else if (k === '--routen') o.routen = v();
    else throw new Error(`unbekannte Option ${k}`);
  }
  if (!o.a || !o.b) throw new Error('--a und --b fehlen');
  return o;
}

export function assertLoopback(u) {
  const h = new URL(u).hostname.replace(/^\[|\]$/g, '');
  if (!(h === 'localhost' || h === '::1' || /^127\.\d+\.\d+\.\d+$/.test(h))) throw new Error(`nur Loopback erlaubt, nicht ${u}`);
}

/** GET-Routen: schema/routes.json (P00, mit Paket) + routes-node.json (am laufenden Node ermittelt) als Ergänzung.
 *  Ausnahmen (ausnahmen.json: Seiteneffekt, Außenverkehr, Scan …) fliegen aus BEIDEN Quellen raus. */
export function loadRoutes(file) {
  const aus = new Set(JSON.parse(fs.readFileSync(path.join(HERE, 'ausnahmen.json'), 'utf8')).get.map((a) => a.pfad));
  const schemaFile = path.join(REPO, 'schema/routes.json');
  const dateien = file ? [file] : [schemaFile, path.join(HERE, 'routes-node.json')].filter((f) => fs.existsSync(f));
  const out = new Set();
  const pakete = {};
  const prefixe = [];
  const jeQuelle = {};
  for (const f of dateien) {
    const doc = JSON.parse(fs.readFileSync(f, 'utf8'));
    const list = Array.isArray(doc) ? doc : doc.routes || doc.get || [];
    let n = 0;
    for (const r of list) {
      const method = String(r.method || 'GET').toUpperCase();
      const p = r.path || r.pfad;
      if (method !== 'GET' || !p || r.ausnahme || r.fehler || aus.has(p)) continue;
      if (r.package && r.match === 'prefix') prefixe.push([p, r.package]);
      if (/[:*{$]/.test(p) || r.match === 'prefix' || (p.endsWith('/') && p !== '/')) continue; // Platzhalter → anfragen.json
      if (r.package) pakete[p] ??= r.package;
      if (!out.has(p)) n++;
      out.add(p);
    }
    jeQuelle[path.relative(REPO, f)] = n;
  }
  prefixe.sort((x, y) => y[0].length - x[0].length);
  return { quelle: Object.entries(jeQuelle).map(([f, n]) => `${f} (${n})`).join(' + '), pfade: [...out].sort(), pakete, prefixe };
}

/** Paket einer Anfrage: Zuordnung aus schema/routes.json, sonst Präfixliste (BAUPLAN §3.3). */
export function paketAus(routen, p, statisch) {
  if (!statisch && routen?.pakete?.[p]) return routen.pakete[p];
  const pre = !statisch && routen?.prefixe?.find(([x]) => p.startsWith(x));
  return pre ? pre[1] : paketFuer(p, statisch);
}

function listStatic(dir) {
  const out = [];
  const walk = (d) => {
    for (const e of fs.readdirSync(d, { withFileTypes: true })) {
      const p = path.join(d, e.name);
      if (e.isDirectory()) walk(p);
      else out.push(`/${path.relative(dir, p).split(path.sep).join('/')}`);
    }
  };
  if (dir && fs.existsSync(dir)) walk(dir);
  return out.sort();
}

async function fetchOne(base, req, token) {
  const headers = { ...(token && !req.ohneToken ? { authorization: `Bearer ${token}` } : {}), ...(req.kopf || {}) };
  const init = { method: req.methode || 'GET', headers, redirect: 'manual', signal: AbortSignal.timeout(req.timeoutMs || 60_000) };
  if (req.body !== undefined) { init.body = JSON.stringify(req.body); headers['content-type'] = 'application/json'; }
  const t0 = performance.now();
  try {
    const r = await fetch(base + req.pfad, init);
    const body = Buffer.from(await r.arrayBuffer());
    const h = {};
    r.headers.forEach((v, k) => { h[k] = v; });
    return { status: r.status, headers: h, body, ms: Math.round(performance.now() - t0) };
  } catch (e) {
    return { status: 0, headers: {}, body: Buffer.from(String(e.cause?.code || e.message || e)), ms: Math.round(performance.now() - t0), fehler: String(e.cause?.code || e.message || e) };
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const routeKeyOf = (req) => `${req.methode || 'GET'} ${req.pfad.split('?')[0]}`;
const fullKeyOf = (req) => `${req.methode || 'GET'} ${req.pfad}`;

/** Ein Paar anfragen und vergleichen, bei Abweichung bis zu n-mal wiederholen (flüchtige Unterschiede). */
async function vergleiche(o, req, compiled, { wiederholbar = true } = {}) {
  let best = null;
  const versuche = wiederholbar ? 1 + o.wiederholen : 1;
  for (let v = 0; v < versuche; v++) {
    const [ra, rb] = await Promise.all([fetchOne(o.a, req, o.token), fetchOne(o.b, req, o.token)]);
    const c = compareResponses(ra, rb, compiled, routeKeyOf(req), fullKeyOf(req), o.norm);
    const rang = { gleich: 0, toleriert: 1, abweichend: 2 }[c.urteil];
    if (!best || rang < best.rang) best = { ...c, rang, statusA: ra.status, statusB: rb.status, msA: ra.ms, msB: rb.ms, ctA: ra.headers['content-type'] || '', sha: crypto.createHash('sha256').update(ra.body).digest('hex').slice(0, 12), versuche: v + 1 };
    if (c.urteil !== 'abweichend') break;
    await sleep(1500);
  }
  return best;
}

/** Schreibfolge: nur auf Wegwerf-Instanzen (Loopback) und nur mit --schreiben. */
async function schreibfolge(o, compiled) {
  const doc = JSON.parse(fs.readFileSync(path.join(HERE, 'schreibfolge.json'), 'utf8'));
  const out = [];
  for (const schritt of doc.schritte) {
    const req = { methode: schritt.methode, pfad: schritt.pfad, body: schritt.body };
    let reqA = req;
    let reqB = req;
    if (schritt.configPatch) {
      // Body je Instanz aus ihrer eigenen Config bauen (POST /api/config mit base = aktueller Stand).
      const [ca, cb] = await Promise.all([o.a, o.b].map(async (u) => (await (await fetch(`${u}/api/config`, { headers: { authorization: `Bearer ${o.token}` } })).json()).config));
      const merge = (base, patch) => (patch && typeof patch === 'object' && !Array.isArray(patch)
        ? Object.fromEntries([...new Set([...Object.keys(base || {}), ...Object.keys(patch)])].map((k) => [k, k in patch ? merge(base?.[k], patch[k]) : base[k]]))
        : patch);
      reqA = { ...req, body: { config: merge(ca, schritt.configPatch), base: ca } };
      reqB = { ...req, body: { config: merge(cb, schritt.configPatch), base: cb } };
    }
    const [ra, rb] = await Promise.all([fetchOne(o.a, reqA, o.token), fetchOne(o.b, reqB, o.token)]);
    const c = compareResponses(ra, rb, compiled, routeKeyOf(req), fullKeyOf(req), o.norm);
    out.push({ schritt: schritt.name, anfrage: fullKeyOf(req), statusA: ra.status, statusB: rb.status, ...c });
    if (schritt.warteMs) await sleep(schritt.warteMs);
    for (const p of schritt.danach || []) {
      const g = { pfad: p };
      const cg = await vergleiche(o, g, compiled);
      out.push({ schritt: `${schritt.name} → GET ${p}`, anfrage: fullKeyOf(g), statusA: cg.statusA, statusB: cg.statusB, urteil: cg.urteil, unterschiede: cg.unterschiede, versuche: cg.versuche });
    }
  }
  return out;
}

/** Instanzeigene Zeichenketten aus stack.json (Rig-Pfad, DB-Name), wenn die URLs zum laufenden Prüfstand gehören. */
export function normFromStack(o) {
  const f = path.join(process.env.PARITY_RUN_DIR || "", "stack.json");
  if (!process.env.PARITY_RUN_DIR || !fs.existsSync(f)) return null;
  const { inst } = JSON.parse(fs.readFileSync(f, "utf8"));
  if (inst?.A?.url !== o.a || inst?.B?.url !== (o.bEcht || o.b)) return null;
  const pairs = (i) => [[inst[i].rig, "<RIG>"], [inst[i].db, "parity_x"]];
  return { a: pairs("A"), b: pairs("B") };
}

export async function runBank(o) {
  assertLoopback(o.a);
  assertLoopback(o.b);
  const fixture = JSON.parse(fs.readFileSync(path.join(HERE, 'fixtures/config.json'), 'utf8'));
  o.token ??= process.env.PARITY_TOKEN || fixture.apiToken;
  const compiled = compileRules(JSON.parse(fs.readFileSync(o.toleranzen || path.join(HERE, 'toleranzen.json'), 'utf8')));
  o.norm = normFromStack(o);
  for (const u of [o.a, o.b]) {
    const h = await fetchOne(u, { pfad: '/healthz' }, null);
    if (h.status !== 200) throw Object.assign(new Error(`${u}/healthz antwortet nicht (${h.status} ${h.fehler || ''})`), { exit: 2 });
  }
  const routen = loadRoutes(o.routen);
  const extra = JSON.parse(fs.readFileSync(path.join(HERE, 'anfragen.json'), 'utf8')).anfragen;
  const reqs = [
    ...routen.pfade.map((p) => ({ pfad: p, klasse: 'route' })),
    ...extra.map((e) => ({ ...e, klasse: 'beispiel' })),
  ];
  if (o.statisch) {
    const dir = o.statischDir || path.join(process.env.NODE_REF_DIR || path.join(process.env.HOME, '.worktrees/node-84694cce-p20/dvhub'), 'public');
    for (const p of listStatic(dir)) reqs.push({ pfad: p, klasse: 'statisch', ohneToken: true });
  }
  const sel = o.nur ? reqs.filter((r) => o.nur.test(r.pfad)) : reqs;
  const ergebnisse = [];
  for (const req of sel) {
    const r = await vergleiche(o, req, compiled);
    ergebnisse.push({ anfrage: fullKeyOf(req), klasse: req.klasse, paket: paketAus(routen, req.pfad.split('?')[0], req.klasse === 'statisch'), ...r });
  }
  const schreiben = o.schreiben ? await schreibfolge(o, compiled) : [];
  return { routen, ergebnisse, schreiben };
}

export function summarize({ ergebnisse, schreiben }) {
  const all = [...ergebnisse, ...schreiben];
  const z = (u) => all.filter((e) => e.urteil === u).length;
  const jePaket = {};
  for (const e of ergebnisse) {
    const p = (jePaket[e.paket] ??= { gesamt: 0, gleich: 0, toleriert: 0, abweichend: 0 });
    p.gesamt++;
    p[e.urteil]++;
  }
  const jeKlasse = {};
  for (const e of ergebnisse) {
    const p = (jeKlasse[e.klasse] ??= { gesamt: 0, gleich: 0, toleriert: 0, abweichend: 0 });
    p.gesamt++;
    p[e.urteil]++;
  }
  const regelnGenutzt = {};
  for (const e of all) for (const d of e.unterschiede || []) if (d.toleriert) regelnGenutzt[d.regel] = (regelnGenutzt[d.regel] || 0) + 1;
  return { anfragen: all.length, gleich: z('gleich'), toleriert: z('toleriert'), abweichend: z('abweichend'), jePaket, jeKlasse, regelnGenutzt };
}

function markdown(o, res, sum) {
  const L = [];
  L.push(`# Vergleichsbank – ${new Date().toISOString()}`, '');
  L.push(`A: ${o.a} · B: ${o.b} · Routenquelle: ${res.routen.quelle} · Schreibfolge: ${o.schreiben ? 'ja' : 'nein'}`, '');
  L.push(`**${sum.anfragen} Anfragen: ${sum.gleich} gleich, ${sum.toleriert} toleriert, ${sum.abweichend} abweichend → ${sum.abweichend ? 'ROT' : 'GRÜN'}**`, '');
  L.push('| Paket | gesamt | gleich | toleriert | abweichend |', '|---|---|---|---|---|');
  for (const [p, v] of Object.entries(sum.jePaket).sort()) L.push(`| ${p} | ${v.gesamt} | ${v.gleich} | ${v.toleriert} | ${v.abweichend} |`);
  L.push('', '## Abweichungen', '');
  const bad = [...res.ergebnisse, ...res.schreiben].filter((e) => e.urteil === 'abweichend');
  if (!bad.length) L.push('keine');
  for (const e of bad) {
    L.push(`- \`${e.anfrage}\`${e.schritt ? ` (${e.schritt})` : ''} – Status ${e.statusA}/${e.statusB}`);
    for (const d of e.unterschiede.filter((x) => !x.toleriert).slice(0, 8)) L.push(`  - \`${d.pfad}\` ${d.art}: A=${d.a} B=${d.b}`);
  }
  L.push('', '## Genutzte Toleranzen', '');
  for (const [r, n] of Object.entries(sum.regelnGenutzt).sort((x, y) => y[1] - x[1])) L.push(`- ${n}× ${r}`);
  return `${L.join('\n')}\n`;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  let o;
  try { o = parseArgs(process.argv.slice(2)); } catch (e) { console.error(String(e.message)); process.exit(2); }
  runBank(o).then((res) => {
    const sum = summarize(res);
    const out = o.out || path.join(process.env.PARITY_RUN_DIR || '/tmp', `bank-${Date.now()}`);
    fs.mkdirSync(out, { recursive: true });
    fs.writeFileSync(path.join(out, 'bericht.json'), JSON.stringify({ a: o.a, b: o.b, zusammenfassung: sum, ...res }, null, 2));
    fs.writeFileSync(path.join(out, 'bericht.md'), markdown(o, res, sum));
    console.log(`Bank: ${sum.anfragen} Anfragen, ${sum.gleich} gleich, ${sum.toleriert} toleriert, ${sum.abweichend} abweichend → ${sum.abweichend ? 'ROT' : 'GRÜN'} (${out}/bericht.md)`);
    process.exit(sum.abweichend ? 1 : 0);
  }).catch((e) => { console.error(e.stack || String(e)); process.exit(e.exit || 2); });
}
