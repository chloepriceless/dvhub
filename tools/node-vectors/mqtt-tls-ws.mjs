// TLS und WebSocket für MQTT-Transport (transport-mqtt.js) und MQTT-Hub (services/mqtt/index.js) @84694cce mit echtem
// mqtt.js 5.16.1 gegen aedes hinter `tls.createServer` (Zertifikate aus testdata/fixtures/certs) und hinter einem
// `ws`-Server (HTTP bzw. HTTPS, Pfad /mqtt). Aufgezeichnet:
//   * Transport: init-Ergebnis, Ereignisse (Name + Fehlertext), Leseanforderung kam am Broker an (Keepalive-Topic).
//   * Hub: erste Fehlermeldungen im Ereignisring, verbunden ja/nein, Hin-und-zurück über den Broker.
// Ports im Text als <port>. Nur 127.0.0.1.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/mqtt-tls-ws.mjs 30570 > testdata/vectors/mqtt_tls_ws.json
// Braucht node_modules (mqtt, aedes, ws) im Referenz-Worktree (Symlink, nach dem Lauf wieder entfernen).
import fs from 'node:fs';
import net from 'node:net';
import tls from 'node:tls';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'transport-mqtt.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const BASE = Number(process.argv[2] || 30570);
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
const NM = path.join(REF, 'node_modules');
const { Aedes } = await import(path.join(NM, 'aedes/aedes.js'));
const { WebSocketServer, createWebSocketStream } = (await import(path.join(NM, 'ws/wrapper.mjs')));
const T = await import(path.join(REF, 'transport-mqtt.js'));
const { createMqttHub } = await import(path.join(REF, 'services/mqtt/index.js'));
const CERTS = path.join(path.dirname(fileURLToPath(import.meta.url)), '../../testdata/fixtures/certs');
const pem = (n) => fs.readFileSync(path.join(CERTS, n));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const noPort = (s) => String(s).replaceAll(/:\d{4,5}\b/g, ':<port>');
console.log = () => {};
console.warn = () => {};
console.error = () => {};
delete process.env.DVHUB_READ_ONLY;
const P = 'p05tls';

// Gegenstellen: aedes hinter tcp/tls/ws/wss; „leer“ = nur der Lauscher (Handshake ja, MQTT nein).
async function front(kind, port, { cert = 'ss', wsPath = '/mqtt' } = {}) {
  const b = await Aedes.createBroker();
  const seen = [];
  b.subscribe(`R/${P}/#`, (p, cb) => { seen.push(p.topic); cb(); });
  b.subscribe('hub/#', (p, cb) => { seen.push(`${p.topic}=${p.payload.toString()}`); cb(); });
  const tlsOpts = { key: pem(`${cert}.key`), cert: pem(`${cert}.pem`) };
  let srv;
  if (kind === 'tls') {
    srv = tls.createServer(tlsOpts, (s) => { s.on('error', () => {}); b.handle(s); });
    srv.on('tlsClientError', () => {});
  } else if (kind === 'http404') {
    srv = http.createServer((req, res) => { res.writeHead(404); res.end(); });
    srv.on('upgrade', (req, sock) => { sock.on('error', () => {}); sock.end('HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n'); });
  } else if (kind === 'ws' || kind === 'wss') {
    srv = kind === 'ws' ? http.createServer() : https.createServer(tlsOpts);
    srv.on('tlsClientError', () => {});
    const wss = new WebSocketServer({ server: srv, path: wsPath });
    wss.on('connection', (ws) => { const st = createWebSocketStream(ws); st.on('error', () => {}); b.handle(st); });
  }
  await new Promise((r) => srv.listen(port, '127.0.0.1', r));
  return { b, seen, close: async () => { await new Promise((r) => b.close(r)); await new Promise((r) => { srv.close(() => r()); srv.closeAllConnections?.(); }); } };
}

async function transportCase(name, kind, port, mqttCfg, frontOpts) {
  const f = kind ? await front(kind, port, frontOpts) : null;
  const events = [];
  const t = T.createMqttTransport({ host: '127.0.0.1', mqtt: { portalId: P, keepaliveIntervalMs: 60000, ...mqttCfg } },
    { onEvent: (e, d) => events.push(`${e}${d?.error != null ? `:${noPort(d.error)}` : ''}`) });
  let init;
  try { await t.init(); init = 'ok'; } catch (e) { init = `err:${noPort(e.message)}`; }
  await sleep(250);
  await t.destroy();
  await sleep(50);
  const seen = f ? f.seen.slice() : [];
  await f?.close();
  return { name, kind, front: { cert: frontOpts?.cert ?? 'ss', wsPath: frontOpts?.wsPath ?? '/mqtt' }, broker: noPort(mqttCfg.broker), rejectUnauthorized: mqttCfg.rejectUnauthorized ?? null, init, events, seen };
}

async function hubCase(name, kind, port, mqttCfg, frontOpts) {
  const f = kind ? await front(kind, port, frontOpts) : null;
  const cfg = { mqtt: { enabled: true, reconnectPeriodMs: 60000, connectTimeoutMs: 3000, ...mqttCfg } };
  const hub = createMqttHub({ getCfg: () => cfg, pushLog: () => {} });
  const got = [];
  hub.subscribe('hub/echo', (t, p) => got.push(`${t}=${p.toString()}`));
  await hub.start();
  for (let i = 0; i < 60 && !hub.connected && !hub.getStatus().lastError; i++) await sleep(25);
  await sleep(300);
  const connected = hub.connected;
  if (connected) {
    hub.publish('hub/echo', 'hallo');
    await sleep(300);
  }
  const s = hub.getStatus();
  const log = hub.getLog(200).reverse().map((e) => `${e.level}:${noPort(e.msg)}`);
  await hub.close();
  const seen = f ? f.seen.slice() : [];
  await f?.close();
  // Bis zum ersten Neuaufbau (60 s) bleibt die Spur stabil.
  return { name, kind, front: { cert: frontOpts?.cert ?? 'ss', wsPath: frontOpts?.wsPath ?? '/mqtt' }, brokerUrl: noPort(mqttCfg.brokerUrl), rejectUnauthorized: mqttCfg.rejectUnauthorized ?? null, connected,
    state: s.state, lastError: s.lastError == null ? null : noPort(s.lastError), log, got, seen };
}

const u = (scheme, port, p = '') => `${scheme}://127.0.0.1:${port}${p}`;
const transport = [];
let port = BASE;
// ws-404: der ws-Fehler „Unexpected server response“ hat keinen `code` → mqtt.js meldet ihn nicht, init läuft in die
// 8-s-Frist („timeout“).
// mqtts: rejectUnauthorized nur bei mqtts:// gesetzt (eigene Angabe, sonst false).
transport.push(await transportCase('mqtts-ohne-angabe', 'tls', port, { broker: u('mqtts', port) }));
port += 1; transport.push(await transportCase('mqtts-pruefung-aus', 'tls', port, { broker: u('mqtts', port), rejectUnauthorized: false }));
port += 1; transport.push(await transportCase('mqtts-selbstsigniert', 'tls', port, { broker: u('mqtts', port), rejectUnauthorized: true }));
port += 1; transport.push(await transportCase('mqtts-fremde-ca', 'tls', port, { broker: u('mqtts', port), rejectUnauthorized: true }, { cert: 'leaf' }));
port += 1; transport.push(await transportCase('mqtts-verweigert', null, port, { broker: u('mqtts', port), rejectUnauthorized: true }));
// ssl:// ist nicht „mqtts://“ → mqtt.js-Vorgabe (Prüfung an).
port += 1; transport.push(await transportCase('ssl-vorgabe', 'tls', port, { broker: u('ssl', port), rejectUnauthorized: false }));
port += 1; transport.push(await transportCase('ws', 'ws', port, { broker: u('ws', port, '/mqtt') }));
// Ohne Pfad in der URL fragt mqtt.js „/“ an (nicht „/mqtt“).
port += 1; transport.push(await transportCase('ws-pfad-vorgabe', 'ws', port, { broker: u('ws', port) }, { wsPath: '/' }));
port += 1; transport.push(await transportCase('ws-404', 'http404', port, { broker: u('ws', port, '/mqtt') }));
port += 1; transport.push(await transportCase('ws-verweigert', null, port, { broker: u('ws', port, '/mqtt') }));
// wss: Angabe zählt nicht (nur mqtts://), Vorgabe Prüfung an.
port += 1; transport.push(await transportCase('wss-selbstsigniert', 'wss', port, { broker: u('wss', port, '/mqtt'), rejectUnauthorized: false }));

const hub = [];
port += 1; hub.push(await hubCase('mqtts-vorgabe', 'tls', port, { brokerUrl: u('mqtts', port) }));
port += 1; hub.push(await hubCase('mqtts-pruefung-aus', 'tls', port, { brokerUrl: u('mqtts', port), rejectUnauthorized: false }));
port += 1; hub.push(await hubCase('mqtts-fremde-ca-aus', 'tls', port, { brokerUrl: u('mqtts', port), rejectUnauthorized: false }, { cert: 'leaf' }));
port += 1; hub.push(await hubCase('ws', 'ws', port, { brokerUrl: u('ws', port, '/mqtt') }));
port += 1; hub.push(await hubCase('wss-pruefung-aus', 'wss', port, { brokerUrl: u('wss', port, '/mqtt'), rejectUnauthorized: false }));
port += 1; hub.push(await hubCase('wss-vorgabe', 'wss', port, { brokerUrl: u('wss', port, '/mqtt') }));
port += 1; hub.push(await hubCase('mqtts-verweigert', null, port, { brokerUrl: u('mqtts', port) }));
port += 1; hub.push(await hubCase('ws-verweigert', null, port, { brokerUrl: u('ws', port, '/mqtt') }));
// Antwort ohne 101: der ws-Fehler hat keinen `code` → mqtt.js schluckt ihn (nur close, kein error).
port += 1; hub.push(await hubCase('ws-404', 'http404', port, { brokerUrl: u('ws', port, '/mqtt') }));

process.stdout.write(`${JSON.stringify({ refCommit, portalId: P, source: 'transport-mqtt.js + services/mqtt/index.js, mqtt.js 5.16.1, aedes 1.2.0, ws 8.22.0', transport, hub }, null, 1)}\n`);
process.exit(0);
