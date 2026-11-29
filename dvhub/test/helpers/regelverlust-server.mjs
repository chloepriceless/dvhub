// Vorspann (node --import) für den echten server.js in market-automation-regelverlust-e2e.test.js:
//   • TCP und UDP lauschen nur an 127.0.0.1, ausgehende Verbindungen gehen nur dorthin,
//   • feste Börsenpreise statt Netzabruf,
//   • das Laden des ECHTEN HiGHS hält an (Datei „laden“), bis der Test „weiter“ anlegt.
import fs from 'node:fs';
import net from 'node:net';
import dgram from 'node:dgram';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import './highs-gate-register.mjs';

const LOKAL = '127.0.0.1';
const rig = process.env.REGELVERLUST_RIG;

const listen = net.Server.prototype.listen;
net.Server.prototype.listen = function (...args) {
  const [first] = args;
  if (first && typeof first === 'object' && 'port' in first) args[0] = { ...first, host: LOKAL };
  else if (typeof first === 'number' || /^\d+$/.test(String(first))) args = [{ port: Number(first), host: LOKAL }, ...args.filter((x) => typeof x === 'function')];
  return listen.apply(this, args);
};
const bind = dgram.Socket.prototype.bind;
dgram.Socket.prototype.bind = function (...args) {
  const port = typeof args[0] === 'object' ? args[0]?.port : args[0];
  return bind.call(this, { port: Number(port) || 0, address: LOKAL }, ...args.filter((x) => typeof x === 'function'));
};
dgram.Socket.prototype.send = function (...args) {
  const cb = args.find((x) => typeof x === 'function');
  if (cb) process.nextTick(cb, new Error('im Test gesperrt'));
};
const connect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function (...args) {
  const o = Array.isArray(args[0]) ? args[0][0] : args[0];
  const host = o && typeof o === 'object' ? (o.path ? LOKAL : o.host) : (typeof args[1] === 'string' ? args[1] : LOKAL);
  if (host && host !== LOKAL && host !== 'localhost') {
    process.nextTick(() => this.destroy(new Error(`im Test gesperrt: ${host}`)));
    return this;
  }
  return connect.apply(this, args);
};

globalThis.fetch = async (url) => {
  if (!String(url).startsWith('https://api.energy-charts.info/price')) throw new Error(`im Test gesperrt: ${url}`);
  const start = Math.floor(Date.now() / 900_000) * 900 - 86_400;
  const unix = Array.from({ length: 4 * 24 * 4 }, (_, i) => start + i * 900);
  return new Response(JSON.stringify({ unix_seconds: unix, price: unix.map((_, i) => 100 + (i % 7) * 10) }));
};

globalThis.__highsGate = {
  onLoad: async () => {
    fs.appendFileSync(path.join(rig, 'laden'), 'x');
    while (!fs.existsSync(path.join(rig, 'weiter'))) await sleep(50);
  },
};
