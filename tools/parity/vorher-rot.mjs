#!/usr/bin/env node
// tools/parity/vorher-rot.mjs — Nachweis „vorher rot“ für die Bank (BAUPLAN §3.0 Nr. 5, P20).
//
// Ein Verfälscher-Proxy (127.0.0.1:19439) steht vor B und ändert JEDE Antwort nach einer Art:
//   keine (Kontrolle: Proxy reicht durch, Bank muss GRÜN sein) · zahl (erste Zahl +1000) · schluessel-weg (erster Schlüssel fehlt) · typ (erste Zahl wird String) · null (erstes
//   Blatt wird null) · laenge (erstes nicht leere Array verliert ein Element) · bool (erstes Bool kippt) ·
//   status (200 → 500) · kopf (content-type → text/plain, bei text/plain → application/octet-stream) · text (Nicht-JSON-Körper: ein Byte anders)
// Danach läuft die Bank A gegen Proxy(B). Erwartung: Exit 1 (rot) für jede Art. Zusätzlich je Art: wie viele der
// verfälschten Antworten die Bank als „abweichend“ meldet (Erkennungsrate) und welche durchrutschen (blinde Flecken,
// meist Pfade mit Toleranzregel).
//
//   node tools/parity/vorher-rot.mjs --a http://127.0.0.1:19411 --b http://127.0.0.1:19421 [--arten zahl,typ] [--out DIR]
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { runBank, summarize } from './bank.mjs';

const ARTEN = ['keine', 'zahl', 'schluessel-weg', 'typ', 'null', 'laenge', 'bool', 'status', 'kopf', 'text'];
const PROXY_PORT = Number(process.env.PARITY_PROXY_PORT || 19439);

/** Erstes Blatt in Tiefensuche, das pred erfüllt; Rückgabe [eltern, schlüssel, pfad] oder null. */
function findFirst(v, pred, segs = []) {
  if (v && typeof v === 'object') {
    for (const k of Object.keys(v)) {
      if (pred(v[k], k, v)) return [v, k, [...segs, k].join('.')];
      const r = findFirst(v[k], pred, [...segs, k]);
      if (r) return r;
    }
  }
  return null;
}

/** JSON-Wert verfälschen. Rückgabe Pfad der Änderung oder null (nichts Passendes gefunden). */
export function mutateJson(doc, art) {
  const leaf = (x) => x === null || typeof x !== 'object';
  let hit = null;
  switch (art) {
    case 'zahl': hit = findFirst(doc, (x) => typeof x === 'number'); if (hit) hit[0][hit[1]] += 1000; break;
    case 'typ': hit = findFirst(doc, (x) => typeof x === 'number'); if (hit) hit[0][hit[1]] = String(hit[0][hit[1]]); break;
    case 'null': hit = findFirst(doc, (x) => leaf(x) && x !== null); if (hit) hit[0][hit[1]] = null; break;
    case 'bool': hit = findFirst(doc, (x) => typeof x === 'boolean'); if (hit) hit[0][hit[1]] = !hit[0][hit[1]]; break;
    case 'laenge': hit = findFirst(doc, (x) => Array.isArray(x) && x.length > 0); if (hit) hit[0][hit[1]].pop(); break;
    case 'schluessel-weg': {
      hit = findFirst({ r: doc }, (x, _k, parent) => parent !== undefined && x && typeof x === 'object' && !Array.isArray(x) && Object.keys(x).length > 0);
      if (hit) { const obj = hit[0][hit[1]]; const k = Object.keys(obj)[0]; delete obj[k]; return `${hit[2].replace(/^r\.?/, '')}.${k}`.replace(/^\./, ''); }
      return null;
    }
    default: return null;
  }
  return hit ? hit[2] : null;
}

function startProxy(target, art, logFile) {
  const t = new URL(target);
  const srv = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      const up = http.request({ host: t.hostname, port: t.port, path: req.url, method: req.method, headers: { ...req.headers, host: t.host, 'accept-encoding': 'identity' } }, (ur) => {
        const body = [];
        ur.on('data', (c) => body.push(c));
        ur.on('end', () => {
          let buf = Buffer.concat(body);
          let status = ur.statusCode;
          const headers = { ...ur.headers };
          delete headers['content-length'];
          delete headers['transfer-encoding'];
          let wo = null;
          const isHealth = req.url === '/healthz';
          const ct = headers['content-type'] || '';
          if (!isHealth) {
            if (art === 'status') { if (status === 200) { status = 500; wo = '$status'; } }
            else if (art === 'kopf') { if (ct) { headers['content-type'] = ct.startsWith('text/plain') ? 'application/octet-stream' : 'text/plain; charset=utf-8'; wo = '$kopf.content-type'; } }
            else if (art === 'text') {
              if (!/json/i.test(ct) && buf.length) { buf = Buffer.from(buf); buf[buf.length >> 1] ^= 0x01; wo = '$text'; }
            } else if (/json/i.test(ct)) {
              try {
                const doc = JSON.parse(buf.toString('utf8'));
                const p = mutateJson(doc, art);
                if (p !== null) { buf = Buffer.from(JSON.stringify(doc)); wo = p; }
              } catch { /* kein JSON */ }
            }
          }
          if (wo !== null) fs.appendFileSync(logFile, `${JSON.stringify({ methode: req.method, pfad: req.url, wo })}\n`);
          res.writeHead(status, headers);
          res.end(buf);
        });
      });
      up.on('error', (e) => { res.writeHead(599); res.end(String(e)); });
      up.end(Buffer.concat(chunks));
    });
  });
  return new Promise((r) => srv.listen(PROXY_PORT, '127.0.0.1', () => r(srv)));
}

async function main() {
  const args = process.argv.slice(2);
  const opt = (k, d) => { const i = args.indexOf(k); return i >= 0 ? args[i + 1] : d; };
  const a = opt('--a', 'http://127.0.0.1:19411');
  const b = opt('--b', 'http://127.0.0.1:19421');
  const arten = opt('--arten', ARTEN.join(',')).split(',');
  const out = opt('--out', path.join(process.env.PARITY_RUN_DIR || '/tmp', `vorher-rot-${Date.now()}`));
  fs.mkdirSync(out, { recursive: true });
  const proxyUrl = `http://127.0.0.1:${PROXY_PORT}`;
  const tabelle = [];
  let allesRot = true;
  for (const art of arten) {
    const logFile = path.join(out, `verfaelscht-${art}.ndjson`);
    fs.writeFileSync(logFile, '');
    const srv = await startProxy(b, art, logFile);
    let res;
    try {
      // Ohne Wiederholung (Verfälschung ist deterministisch), ohne Schreibfolge (Proxy ändert auch Schreibantworten).
      res = await runBank({ a, b: proxyUrl, bEcht: b, wiederholen: art === 'keine' ? 2 : 0, schreiben: false, statisch: true, nur: null });
    } finally {
      await new Promise((r) => srv.close(r));
    }
    const sum = summarize(res);
    const verf = fs.readFileSync(logFile, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
    const abw = new Set(res.ergebnisse.filter((e) => e.urteil === 'abweichend').map((e) => e.anfrage));
    const verfKeys = [...new Set(verf.map((v) => `${v.methode} ${v.pfad}`))];
    const erkannt = verfKeys.filter((k) => abw.has(k));
    const durch = verf.filter((v) => !abw.has(`${v.methode} ${v.pfad}`));
    const rot = sum.abweichend > 0;
    // Kontrolle: ohne Verfälschung muss die Bank durch den Proxy grün sein.
    allesRot &&= art === 'keine' ? !rot : rot;
    tabelle.push({ art, rot, verfaelscht: verfKeys.length, erkannt: erkannt.length, durchgerutscht: durch.map((d) => `${d.pfad} @ ${d.wo}`) });
    console.log(`${art}: Bank ${rot ? 'ROT' : 'grün'}${(art === 'keine') === rot ? ' (FEHLER)' : ''} – ${erkannt.length}/${verfKeys.length} verfälschte Antworten erkannt`);
  }
  fs.writeFileSync(path.join(out, 'vorher-rot.json'), JSON.stringify(tabelle, null, 2));
  const md = ['# Vorher-rot-Nachweis der Bank', '', '| Art | Bank | erkannt/verfälscht | durchgerutscht (Pfad @ Stelle) |', '|---|---|---|---|',
    ...tabelle.map((t) => `| ${t.art} | ${t.rot ? 'ROT' : 'grün'} | ${t.erkannt}/${t.verfaelscht} | ${[...new Set(t.durchgerutscht)].slice(0, 12).join('<br>')} |`)];
  fs.writeFileSync(path.join(out, 'vorher-rot.md'), `${md.join('\n')}\n`);
  console.log(`Bericht: ${out}/vorher-rot.md`);
  process.exit(allesRot ? 0 : 1);
}

if (import.meta.url === `file://${process.argv[1]}`) main().catch((e) => { console.error(e.stack || String(e)); process.exit(2); });
