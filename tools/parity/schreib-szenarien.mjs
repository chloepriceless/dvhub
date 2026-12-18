#!/usr/bin/env node
// tools/parity/schreib-szenarien.mjs [--manufacturer victron|deye-hp3] [--settle-s 6]
// Fährt Node 84694cce (A) und Rust (B) mit denselben Anfragen und vergleicht je Schritt die Schreibzugriffe, die die
// Modbus-Attrappen abgelehnt und protokolliert haben (FC, Einheit, Register, Wert, Reihenfolge). Schritte: manuelle
// Vorgabe und Freigabe (Netz-Sollwert, Ladestrom), Min-SoC, Max-Entladeleistung, DV-Einspeisegrenze, Zeitplan-Regel
// (Beginn und Ende), Not-Halt und Aufheben, geordnetes Beenden (SIGTERM). Register 13058/13059 dürfen nie vorkommen.
// Aufeinanderfolgende gleiche Zugriffe zählen als einer (Keepalive-Takt ist je Seite versetzt); rohe Zahlen stehen im Bericht.
// Voraussetzung wie bank.sh (DOCKER_HOST, NODE_REF_DIR, PARITY_RUN_DIR, PARITY_PG_*); startet und beendet den Prüfstand selbst.
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync, spawnSync } from 'node:child_process';
const HERE = import.meta.dirname;
const args = process.argv.slice(2);
const opt = (k, d) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : d; };
const manufacturer = opt('--manufacturer', '');
const settle = Number(opt('--settle-s', '6')) * 1000;
if (manufacturer) process.env.PARITY_MANUFACTURER = manufacturer;
const { CFG, up, down, pgUp } = await import('./stack.mjs');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const hhmm = (d) => d.toLocaleTimeString('de-DE', { hour: '2-digit', minute: '2-digit', timeZone: 'Europe/Berlin' });

const nodeLines = () => fs.readFileSync(path.join(CFG.runDir, 'sim.log'), 'utf8').split('\n').filter((l) => l.startsWith('SCHREIBVERSUCH'));
const rustLines = () => {
  const r = spawnSync('docker', ['logs', 'p20b-b-app'], { env: { ...process.env, DOCKER_HOST: CFG.dockerHost }, encoding: 'utf8' });
  return `${r.stdout}${r.stderr}`.split('\n').filter((l) => l.startsWith('SCHREIBVERSUCH'));
};
const dec = (l) => { const m = /fc=(\d+) unit=(\d+) pdu=([0-9a-f]*)/.exec(l); return m ? `fc${m[1]} u${m[2]} reg ${parseInt(m[3].slice(2, 6), 16)} ${m[3].slice(6)}` : l; };
const collapse = (ls) => ls.filter((l, i) => l !== ls[i - 1]);

async function call(base, method, p, body) {
  try {
    const r = await fetch(base + p, { method, headers: { authorization: `Bearer ${CFG.token}`, 'content-type': 'application/json' }, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(10000) });
    return r.status;
  } catch (e) { return `ERR ${e.message}`; }
}

await pgUp();
const inst = await up({ b: 'rust', settleS: 25 });
const A = inst.A.url, B = inst.B.url;
const results = [];
let na = nodeLines().length, nb = rustLines().length;
const startA = nodeLines(), startB = rustLines();
async function step(name, fn, wait = settle) {
  const t = await fn();
  await sleep(wait);
  const la = nodeLines(), lb = rustLines();
  const da = la.slice(na), db = lb.slice(nb); na = la.length; nb = lb.length;
  const ca = collapse(da), cb = collapse(db);
  const ok = JSON.stringify(ca) === JSON.stringify(cb);
  const sperre = [...da, ...db].filter((l) => /pdu=[0-9a-f]{2}330[23]/i.test(l));
  results.push({ name, ok: ok && sperre.length === 0, status: t, node: ca.map(dec), rust: cb.map(dec), rawNode: da.length, rawRust: db.length, sperre: sperre.length });
}
const both = (m, p, b) => async () => { const [x, y] = await Promise.all([call(A, m, p, b), call(B, m, p, b)]); return `${x}/${y}`; };
const w = (target, value, extra = {}) => both('POST', '/api/control/write', { target, value, ...extra });
try {
  await step('Start (ohne Eingriff)', async () => '–', 1);
  await step('manuell Netz-Sollwert −200 W', w('gridSetpointW', -200));
  await step('manuell Netz-Sollwert freigeben', w('gridSetpointW', 0, { clear: true }));
  await step('manuell Ladestrom 12 A', w('chargeCurrentA', 12));
  await step('manuell Ladestrom freigeben', w('chargeCurrentA', 0, { clear: true }));
  await step('Min-SoC 25 %', w('minSocPct', 25));
  await step('Max-Entladeleistung 3000 W', w('maxDischargeW', 3000));
  await step('DV-Einspeisegrenze 5000 W', w('dvFeedInLimitW', 5000));
  await step('Min-SoC freigeben', w('minSocPct', 0, { clear: true }));
  await step('Max-Entladeleistung freigeben', w('maxDischargeW', 0, { clear: true }));
  const t0 = new Date(Date.now() + 90_000), t1 = new Date(Date.now() + 150_000);
  await step('Regel anlegen (Beginn in ~1,5 min, Ende ~2,5 min)', both('POST', '/api/schedule/rules', { rules: [{ id: 'sz-1', enabled: true, target: 'gridSetpointW', start: hhmm(t0), end: hhmm(t1), value: -600 }] }), 3000);
  await step('Regel Beginn', async () => '–', Math.max(0, new Date(t0).setSeconds(0, 0) + 25_000 - Date.now()));
  await step('Regel Ende', async () => '–', Math.max(0, new Date(t1).setSeconds(0, 0) + 25_000 - Date.now()));
  await step('Not-Halt', both('POST', '/api/control/stop', {}), 8000);
  await step('Not-Halt: manuelle Vorgabe (muss ruhen)', w('gridSetpointW', -300));
  await step('Aufheben', both('POST', '/api/control/resume', {}), 8000);
  await step('Vorgabe freigeben', w('gridSetpointW', 0, { clear: true }));
  await step('Vorgabe vor dem Beenden (Netz-Sollwert, Min-SoC)', async () => `${await w('gridSetpointW', -250)()}|${await w('minSocPct', 30)()}`);
  // geordnetes Beenden: SIGTERM an Node, docker stop an Rust; danach, was jede Seite freigegeben hat
  try { process.kill(inst.A.pid, 'SIGTERM'); } catch { /* weg */ }
  execFileSync('docker', ['stop', '-t', '15', 'p20b-b-app'], { env: { ...process.env, DOCKER_HOST: CFG.dockerHost }, stdio: 'ignore' });
  await sleep(3000);
  await step('SIGTERM (geordnetes Beenden)', async () => '–', 1);
} finally {
  await down();
}
const total = results.reduce((n, r) => n + r.rawNode, 0);
if (total === 0) { results.push({ name: 'Aussagekraft: Node schrieb in keinem Schritt', ok: false, status: '–', node: [], rust: [], rawNode: 0, rawRust: 0, sperre: 0 }); }
const md = [`# Schreib-Szenarien Node ↔ Rust (${manufacturer || 'victron'})`, '', '| Schritt | Antwort A/B | Node (Zugriffe) | Rust (Zugriffe) | Urteil |', '|---|---|---|---|---|',
  ...results.map((r) => `| ${r.name} | ${r.status} | ${r.rawNode} | ${r.rawRust} | ${r.ok ? 'OK' : 'ROT'} |`), ''];
for (const r of results.filter((x) => !x.ok)) md.push(`## ROT: ${r.name}`, `Node: ${r.node.join(' ; ') || '–'}`, `Rust: ${r.rust.join(' ; ') || '–'}`, r.sperre ? `**Register 13058/13059 geschrieben: ${r.sperre}**` : '', '');
const out = path.join(CFG.runDir, `schreib-szenarien-${manufacturer || 'victron'}.md`);
fs.writeFileSync(out, md.join('\n'));
console.log(md.join('\n'));
process.exit(results.every((r) => r.ok) ? 0 : 1);
