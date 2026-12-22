// Ablauf-Spur des MQTT-Hubs (services/mqtt/index.js @84694cce) mit echtem eingebettetem aedes-Broker auf
// 127.0.0.1:<PORT> und dem Topic-Beobachter (services/mqtt/topic-observer.js). Gleiche Schritte spielt
// crates/dvhub-read/tests/mqtt_hub_spur.rs gegen MqttHub + MiniBroker nach; verglichen wird die normierte Spur
// (Zeitstempel → gesetzt/leer, Port → <PORT>, Dauer in „close() done in …ms“ → <MS>).
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/mqtt-hub.mjs 30540 > testdata/vectors/mqtt_hub.json
// Braucht node_modules (aedes, mqtt) im Node-Worktree. Nur 127.0.0.1.
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/mqtt/index.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const PORT = Number(process.argv[2] || 30540);
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
const { createMqttHub } = await import(path.join(REF, 'services/mqtt/index.js'));
const { createMqttTopicObserver } = await import(path.join(REF, 'services/mqtt/topic-observer.js'));

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 5000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (fn()) return true; await sleep(20); }
  return false;
}
const TS = ['startedAt', 'connectedAt', 'disconnectedAt', 'lastErrorAt'];
// Port (als Zahl oder im Text) → "<PORT>".
const portless = (v, port) => JSON.parse(JSON.stringify(v), (k, x) => (x === port ? '<PORT>' : typeof x === 'string' ? x.split(String(port)).join('<PORT>') : x));
function normStatus(s, port) {
  const o = { ...s };
  for (const k of TS) o[k] = o[k] == null ? null : 'gesetzt';
  return portless(o, port);
}
const normMsg = (m, port) => m.split(String(port)).join('<PORT>').replace(/close\(\) done in \d+ms/, 'close() done in <MS>ms');

async function scenario(id, cfg, port, steps) {
  const pushed = [];
  const hub = createMqttHub({ getCfg: () => cfg, pushLog: (e, d, l) => pushed.push({ event: normMsg(e, port), level: l }) });
  let fake = 1_000;
  const obsLog = [];
  const obs = createMqttTopicObserver(hub, { pushLog: (e) => obsLog.push(e), now: () => (fake += 1) });
  const trace = [];
  const rec = (step, v) => trace.push({ step, ...v });
  const got = [];
  const handler = (name) => (t, p, pkt) => got.push({ h: name, topic: t, payload: p.toString(), retain: !!pkt?.retain });
  await steps({ hub, obs, rec, got, handler, port, status: () => normStatus(hub.getStatus(), port) });
  await hub.close();
  obs.close();
  rec('ende', { status: normStatus(hub.getStatus(), port) });
  const log = hub.getLog(200).reverse().map((e) => ({ level: e.level, msg: normMsg(e.msg, port) }));
  return { id, cfg: portless(cfg, port), trace, log, pushed, obsLog };
}

const out = [];
out.push(await scenario('eingebettet', { mqtt: { enabled: true, embeddedBroker: { port: PORT }, reconnectPeriodMs: 400 } }, PORT,
  async ({ hub, obs, rec, got, handler, status }) => {
    rec('vor-start', { status: status(), connected: hub.connected });
    await hub.start();
    await until(() => hub.connected);
    rec('verbunden', { status: status() });
    obs.start();
    rec('beobachter-leer', { topics: obs.getTopics(), observing: obs.observing });
    await sleep(150);
    const hA = handler('a');
    hub.subscribe('a/+/c', hA);
    hub.subscribe('r/#', handler('r'));
    await sleep(150);
    // Gehaltene QoS-0-Nachricht zeitlich getrennt: aedes 1.2.0 verwirft sie live, wenn eine spätere Nachricht sie
    // überholt (storeRetained asynchron, dedupe nach brokerCounter) – Node-Fehler, siehe A-P05-25.
    hub.publish('r/1', 'gehalten', { retain: true });
    await sleep(150);
    hub.publish('a/b/c', { x: 1 });
    hub.publish('a/b/d', 'nein');
    hub.publish('q/1', 'eins', { qos: 1 });
    await until(() => got.length >= 3, 2000);
    await sleep(200);
    rec('zustellung', { got: got.splice(0), status: status() });
    hub.subscribe('r/+', handler('r+'));
    await until(() => got.length >= 2, 2000);
    await sleep(200);
    rec('gehalten-nachgeliefert', { got: got.splice(0) });
    hub.unsubscribe('a/+/c', hA);
    await sleep(150);
    hub.publish('a/b/c', 'weg');
    hub.publish('r/2', 'zwei');
    await sleep(300);
    rec('nach-abmelden', { got: got.splice(0), status: status() });
    rec('beobachter', { topics: obs.getTopics().map(({ lastAt, ...t }) => t), observing: obs.observing });
    rec('trennen', { result: await hub.disconnect(), status: status(), connected: hub.connected });
    // Gleiche Meldung zweimal: pushLog entprellt, die nächste andere trägt den Zähler.
    rec('trennen-doppelt', { result: await hub.disconnect() });
    hub.publish('r/3', 'verworfen');
    rec('verbinden', { result: await hub.connect() });
    await until(() => hub.connected);
    rec('wieder-verbunden', { status: status() });
    rec('verbinden-doppelt', { result: await hub.connect() });
    await sleep(200);
    rec('neustart', { result: await hub.restart() });
    await until(() => hub.connected);
    await sleep(200);
    rec('nach-neustart', { status: status(), got: got.splice(0) });
    rec('log-grenzen', { l0: hub.getLog(0).length, l1: hub.getLog(1).length, lx: hub.getLog('x').length, l999: hub.getLog(999).length });
  }));

out.push(await scenario('aus', { mqtt: { enabled: false, embeddedBroker: { port: PORT } } }, PORT,
  async ({ hub, rec, status }) => {
    await hub.start();
    rec('gestartet', { status: status() });
    rec('verbinden', { result: await hub.connect(), status: status() });
    rec('trennen', { result: await hub.disconnect(), status: status() });
  }));

out.push(await scenario('ohne-abschnitt', {}, PORT,
  async ({ hub, rec, status }) => {
    await hub.start();
    rec('gestartet', { status: status() });
  }));

// Port belegt: eingebetteter Broker übersprungen (warn), Client verbindet sich mit dem fremden Lauscher.
{
  const busy = net.createServer((s) => s.destroy());
  await new Promise((r) => busy.listen(PORT + 1, '127.0.0.1', r));
  out.push(await scenario('port-belegt', { mqtt: { enabled: true, embeddedBroker: { port: PORT + 1 }, reconnectPeriodMs: 60000, clientId: '  dvhub-test  ' } }, PORT + 1,
    async ({ hub, rec, status }) => {
      await hub.start();
      await sleep(600);
      const s = status();
      rec('gestartet', { status: { embedded: s.embedded, embeddedListening: s.embeddedListening, embeddedPort: s.embeddedPort, clientId: s.clientId, brokerUrl: s.brokerUrl, connected: s.connected, reconnectPeriodMs: s.reconnectPeriodMs } });
    }));
  await new Promise((r) => busy.close(r));
}

process.stdout.write(`${JSON.stringify({ refCommit, source: 'services/mqtt/index.js createMqttHub + topic-observer.js, aedes auf 127.0.0.1', scenarios: out })}\n`);
process.exit(0);
