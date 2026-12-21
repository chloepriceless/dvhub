// system-discovery.js der gepinnten Referenz: discoverSystems (victron, shelly) mit Ersatz-mDNS (kein Netz, Modul
// multicast-dns per Loader umgelenkt). Je Fall: gesendete Anfragen, empfangene Pakete, Ergebnis oder Fehler.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/system-discovery.mjs > testdata/vectors/system_discovery.json
import fs from 'node:fs';
import path from 'node:path';
import { register } from 'node:module';
import { execFileSync } from 'node:child_process';

register('./system-discovery/loader.mjs', import.meta.url);
const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'system-discovery.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const D = await import(path.join(REF, 'system-discovery.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const A = (name, data) => ({ type: 'A', name, data });
const AAAA = (name, data) => ({ type: 'AAAA', name, data });
const PTR = (name, data) => ({ type: 'PTR', name, data });
const SRV = (name, target, port = 80) => ({ type: 'SRV', name, data: { target, port, priority: 0, weight: 0 } });
const TXT = (name) => ({ type: 'TXT', name, data: [] });

const SCEN = [
  { id: 'venus-voll', m: 'victron', packets: [{ answers: [PTR('_http._tcp.local', 'Venus GX._http._tcp.local')], additionals: [SRV('Venus GX._http._tcp.local', 'Einstein.local.'), A('einstein.local', '192.168.1.50'), AAAA('einstein.local', 'fe80::1')] }] },
  { id: 'nur-a-venus', m: 'victron', packets: [{ answers: [A('venus.local', ' 10.0.0.7 '), AAAA('venus.local', 'fd00::7')] }] },
  { id: 'cerbo-srv-ohne-a', m: 'victron', packets: [{ answers: [SRV('Cerbo GX._http._tcp.local.', 'cerbo-123.local')] }, { answers: [A('cerbo-123.local', '192.168.1.60')] }] },
  { id: 'fremde-dienste', m: 'victron', packets: [{ answers: [PTR('_http._tcp.local', 'Drucker._http._tcp.local'), SRV('Drucker._http._tcp.local', 'printer.local'), A('printer.local', '192.168.1.9'), TXT('x')] }] },
  { id: 'nichts', m: 'victron', packets: [] },
  { id: 'kaputte-pakete', m: 'victron', packets: [{}, { answers: 'x' }, { answers: [null, 5, { type: 'SRV', name: 'gx', data: 'kein-objekt' }, A('gx-1.local', '')] }, { answers: [A('gx-2.local.', '192.168.1.70')] }] },
  { id: 'zwei-gx-dedupe', m: 'victron', packets: [{ answers: [A('venus.local', '192.168.1.50'), SRV('Venus._http._tcp.local', 'venus.local')] }, { answers: [A('venus.local', '192.168.1.50')] }] },
  { id: 'nur-ptr-ohne-host', m: 'victron', packets: [{ answers: [PTR('_http._tcp.local', 'Venus GX._http._tcp.local')] }] },
  { id: 'fehler', m: 'victron', error: 'EADDRINUSE' },
  { id: 'shelly-gen2', m: 'shelly', packets: [{ answers: [PTR('_shelly._tcp.local', 'shellypro3em-abc._shelly._tcp.local')], additionals: [SRV('shellypro3em-abc._shelly._tcp.local', 'ShellyPro3EM-ABC.local'), A('shellypro3em-abc.local', '192.168.1.80')] }] },
  { id: 'shelly-gen1-a', m: 'shelly', packets: [{ answers: [A('shellyem3-1234.local', '192.168.1.81'), AAAA('shellyem3-1234.local', 'fe80::81')] }] },
  { id: 'shelly-mit-victron-paket', m: 'shelly', packets: [{ answers: [A('venus.local', '192.168.1.50')] }] },
  { id: 'unbekannter-hersteller', m: 'sma' },
  { id: 'srv-hinweis-nur-am-ziel', m: 'victron', packets: [{ answers: [SRV('Haus._http._tcp.local', 'venus.local')] }] },
  { id: 'ip-wechsel', m: 'victron', packets: [{ answers: [A('venus.local', '192.168.1.50')] }, { answers: [A('venus.local', '192.168.1.51')] }] },
  { id: 'nur-ipv6', m: 'victron', packets: [{ answers: [AAAA('gx-6.local', 'fd00::6')] }] },
  { id: 'gross-und-sonderzeichen', m: 'victron', packets: [{ answers: [SRV('Mein GX (Keller)!._http._tcp.local', 'GX-Keller.LOCAL.'), A('gx-keller.local', '192.168.1.99')] }] },
];
const out = [];
for (const sc of SCEN) {
  globalThis.__mdnsScenario = sc;
  globalThis.__mdnsQueries = [];
  let result = null;
  let error = null;
  try { result = await D.discoverSystems({ manufacturer: sc.m, timeoutMs: 40 }); } catch (e) { error = e.message; }
  out.push({ id: sc.id, manufacturer: sc.m, packets: sc.packets || [], error_in: sc.error || null, queries: globalThis.__mdnsQueries, result, error });
}
process.stdout.write(JSON.stringify({ source: 'system-discovery.js', refCommit, scenarios: out }) + '\n');
