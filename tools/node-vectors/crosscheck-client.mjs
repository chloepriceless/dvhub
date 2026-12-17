// Vektoren für den MQTT-Client der Kreuzprobe (crates/dvhub-read/src/crosscheck_client.rs): mqtt.js aus dem Node-Pin
// mit den Optionen aus services/mqtt-crosscheck.js @84694cce (clean, rejectUnauthorized; connectTimeout/
// reconnectPeriod für den Test verkürzt), gegen aedes (TCP und TLS mit den Zertifikaten aus testdata/fixtures/certs) und rohe
// Gegenstellen (CONNACK-Ablehnung, stumm, sofort zu). Aufgezeichnet: connect, error(Text), message(Topic|Nutzlast|
// retain); Ports im Text als <port>. Nur 127.0.0.1.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/crosscheck-client.mjs 30560 > testdata/vectors/crosscheck_client.json
import fs from 'node:fs';
import net from 'node:net';
import tls from 'node:tls';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const REF = process.env.DVHUB_NODE_REF;
if (!REF) throw new Error('DVHUB_NODE_REF fehlt');
const BASE = Number(process.argv[2] || 30560);
const NM = path.join(REF, 'node_modules');
const { Aedes } = await import(path.join(NM, 'aedes/aedes.js'));
const mqtt = (await import(path.join(NM, 'mqtt/build/index.js'))).default;
const CERTS = path.join(path.dirname(fileURLToPath(import.meta.url)), '../../testdata/fixtures/certs');
const pem = (n) => fs.readFileSync(path.join(CERTS, n));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const PORTAL = 'p05test';
const TOPICS = [`N/${PORTAL}/system/0/Dc/Battery/Soc`, `N/${PORTAL}/system/0/Dc/Battery/Power`];

function record(client, out) {
  client.on('connect', () => out.push('connect'));
  client.on('error', (e) => out.push(`error:${String(e?.message ?? e).replaceAll(/:\d{4,5}\b/g, ':<port>')}`));
  client.on('message', (t, p, pk) => out.push(`message:${t}|${p.toString()}|${pk.retain ? 1 : 0}`));
}

const opts = (extra) => ({ clean: true, connectTimeout: 400, reconnectPeriod: 250, ...extra });

async function brokerCase(name, port, makeServer, clientOpts) {
  const b = await Aedes.createBroker();
  const srv = makeServer(b.handle);
  await new Promise((r) => srv.listen(port, '127.0.0.1', r));
  const seen = [];
  b.subscribe(`R/${PORTAL}/#`, (p, cb) => { seen.push(p.topic); cb(); });
  // Gehaltener Wert vor dem Verbinden (kommt als retain=1), Live-Wert nach dem Abo (retain=0).
  await new Promise((r) => b.publish({ cmd: 'publish', topic: TOPICS[0], payload: Buffer.from('{"value":55}'), qos: 0, retain: true }, r));
  const out = [];
  const url = `${clientOpts.tls ? 'mqtts' : 'mqtt'}://127.0.0.1:${port}`;
  const c = mqtt.connect(url, opts({ rejectUnauthorized: false }));
  record(c, out);
  c.on('connect', () => {
    c.subscribe(TOPICS, { qos: 0 });
    c.publish(`R/${PORTAL}/keepalive`, '');
  });
  await sleep(400);
  await new Promise((r) => b.publish({ cmd: 'publish', topic: TOPICS[1], payload: Buffer.from('{"value":-1200}'), qos: 0, retain: false }, r));
  await sleep(300);
  c.end(true);
  b.close(); srv.close();
  return { name, events: out, keepalive: seen };
}

async function errorCase(name, port, makeServer, url, extra, waitMs) {
  let accepts = 0;
  let srv = null;
  if (makeServer) {
    srv = makeServer(() => { accepts += 1; });
    await new Promise((r) => srv.listen(port, '127.0.0.1', r));
  }
  const out = [];
  const c = mqtt.connect(url, opts(extra));
  record(c, out);
  await sleep(waitMs);
  c.end(true);
  srv?.close();
  return { name, events: out, accepts };
}

const cases = [];
cases.push(await brokerCase('tcp', BASE, (h) => net.createServer(h), { tls: false }));
cases.push(await brokerCase('tls-beliebig', BASE + 1, (h) => tls.createServer({ key: pem('ss.key'), cert: pem('ss.pem') }, h), { tls: true }));
const tlsAny = (key, cert) => (onAccept) => tls.createServer({ key: pem(key), cert: pem(cert) }, (s) => { onAccept(); s.on('error', () => {}); });
// Prüfung an: erste Fehlermeldung zählt (danach Neuaufbau mit derselben Meldung).
cases.push(await errorCase('tls-selbstsigniert', BASE + 2, tlsAny('ss.key', 'ss.pem'), `mqtts://127.0.0.1:${BASE + 2}`, { rejectUnauthorized: true }, 350));
cases.push(await errorCase('tls-fremde-ca', BASE + 3, tlsAny('leaf.key', 'leaf.pem'), `mqtts://127.0.0.1:${BASE + 3}`, { rejectUnauthorized: true }, 350));
cases.push(await errorCase('verweigert', BASE + 4, null, `mqtt://127.0.0.1:${BASE + 4}`, {}, 350));
// CONNACK rc=5: Fehler, kein Neuaufbau.
const raw = (onData) => (onAccept) => net.createServer((s) => { onAccept(); s.on('error', () => {}); onData(s); });
cases.push(await errorCase('connack-abgelehnt', BASE + 5, raw((s) => s.once('data', () => s.write(Buffer.from([0x20, 0x02, 0x00, 0x05])))), `mqtt://127.0.0.1:${BASE + 5}`, {}, 1200));
cases.push(await errorCase('connack-falsches-passwort', BASE + 6, raw((s) => s.once('data', () => s.write(Buffer.from([0x20, 0x02, 0x00, 0x04])))), `mqtt://127.0.0.1:${BASE + 6}`, { username: 'u', password: 'falsch' }, 1200));
// Stumm: connack timeout, dann Neuaufbau.
cases.push(await errorCase('connack-zeit', BASE + 7, raw(() => {}), `mqtt://127.0.0.1:${BASE + 7}`, {}, 1450));
// Sofort zu: nur close, kein Fehler, Neuaufbau.
cases.push(await errorCase('sofort-zu', BASE + 8, raw((s) => s.end()), `mqtt://127.0.0.1:${BASE + 8}`, {}, 900));

process.stdout.write(`${JSON.stringify({ portal: PORTAL, topics: TOPICS, connectTimeoutMs: 400, reconnectPeriodMs: 250, cases }, null, 1)}\n`);
process.exit(0);
