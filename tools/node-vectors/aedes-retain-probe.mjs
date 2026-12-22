// Nachweis A-P05-25: aedes (Version aus dem Node-Pin) verwirft eine gehaltene QoS-0-Nachricht live, wenn eine direkt
// folgende sie überholt. storeRetained läuft asynchron, die nicht gehaltene Nachricht wird zuerst verteilt und hebt
// `duplicates[brokerId]` über den brokerCounter der gehaltenen – die gilt dann als Duplikat (lib/client.js `dedupe`).
// Erwartung: mq sieht r/0, r/3, r/1, r/5 …; beim Abonnenten fehlen r/1 und r/5.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/aedes-retain-probe.mjs 30544
// Braucht node_modules (aedes, mqtt) im Node-Worktree. Nur 127.0.0.1.
import net from 'node:net';
import path from 'node:path';

const REF = process.env.DVHUB_NODE_REF;
if (!REF) throw new Error('DVHUB_NODE_REF fehlt');
const PORT = Number(process.argv[2] || 30544);
const NM = path.join(REF, 'node_modules');
const { Aedes } = await import(path.join(NM, 'aedes/aedes.js'));
const mqtt = (await import(path.join(NM, 'mqtt/build/index.js'))).default;
const b = await Aedes.createBroker();
const srv = net.createServer(b.handle);
await new Promise((r) => srv.listen(PORT, '127.0.0.1', r));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sub = mqtt.connect(`mqtt://127.0.0.1:${PORT}`, { reconnectPeriod: 0 });
const pub = mqtt.connect(`mqtt://127.0.0.1:${PORT}`, { reconnectPeriod: 0 });
await Promise.all([new Promise((r) => sub.on('connect', r)), new Promise((r) => pub.on('connect', r))]);
const mq = [];
const got = [];
b.subscribe('r/#', (p, cb) => { mq.push(p.topic); cb(); });
sub.on('message', (t) => got.push(t));
sub.subscribe('r/#', { qos: 1 });
await sleep(150);
pub.publish('r/0', 'erst');
pub.publish('r/1', 'v0', { retain: true });
pub.publish('r/5', 'v5', { retain: true });
pub.publish('r/3', 'w');
await sleep(400);
const lost = ['r/0', 'r/1', 'r/5', 'r/3'].filter((t) => !got.includes(t));
process.stdout.write(`${JSON.stringify({ mq, got, lost })}\n`);
sub.end(true); pub.end(true); b.close(); srv.close();
process.exit(0);
