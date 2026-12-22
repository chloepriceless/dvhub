// test/helpers/nur-localhost.cjs — Preload NUR für Test-DVhubs: jeder Server lauscht ausschließlich auf localhost.
//
// Ohne Adresse (web.listen(port)) lauscht Node auf allen Schnittstellen, meist als „::“ (IPv6 und IPv4). Ein in einem
// Test gestartetes DVhub war so im ganzen LAN erreichbar (Befund 29.11.2026, lsof: „*:Port“ in vier E2E-Dateien).
// Geladen über NODE_OPTIONS (helpers/dvhub-server.js), damit auch Kindprozesse (Runtime-Worker) es erben.
//
// Zwei Stufen:
//   1 vor dem Öffnen: jede nicht lokale Adresse (fehlend, 0.0.0.0, ::, LAN-Adresse) wird zu 127.0.0.1 bzw. ::1 (udp6).
//   2 nach dem Öffnen: die wirkliche Adresse wird geprüft; ist sie nicht lokal, endet der Prozess sofort (Exit 97).
'use strict';

const LOCAL = '127.0.0.1';
const NOT_LOCAL_EXIT = 97;

/** Nur Adressen der eigenen Maschine. Alles andere — auch leer, 0.0.0.0, ::, ::ffff:0.0.0.0 — ist nicht lokal. */
function isLoopback(address) {
  const a = String(address ?? '').trim().toLowerCase().replace(/^\[|\]$/g, '').replace(/%.*$/, '');
  if (a === 'localhost' || a === '::1' || a === '0:0:0:0:0:0:0:1') return true;
  return /^(?:::ffff:)?127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(a);
}

/** Argumente von net.Server.listen so ändern, dass nur localhost übrig bleibt (reine Funktion). */
function localListenArgs(args) {
  const [first, ...rest] = args;
  if (first !== null && typeof first === 'object') {
    if (first.path !== undefined && first.port === undefined) return args; // Unix-Socket
    if (first.fd !== undefined || first._handle !== undefined || first.port === undefined) {
      throw new Error('nur-localhost: listen(handle/fd) ist nicht prüfbar');
    }
    // ipv6Only gehört zu „::“ und ist auf 127.0.0.1 sinnlos.
    const { ipv6Only: _ipv6Only, ...options } = first;
    return [{ ...options, host: isLoopback(first.host) ? first.host : LOCAL }, ...rest];
  }
  if (typeof first === 'string' && !/^\d+$/.test(first.trim())) return args; // Unix-Socket
  const port = typeof first === 'function' || first === undefined || first === null ? 0 : first;
  const tail = typeof first === 'function' ? args : rest;
  const host = tail.find((x) => typeof x === 'string');
  const backlog = tail.find((x) => typeof x === 'number');
  const callback = tail.find((x) => typeof x === 'function');
  return [
    { port: Number(port), host: isLoopback(host) ? host : LOCAL, ...(backlog !== undefined ? { backlog } : {}) },
    ...(callback ? [callback] : []),
  ];
}

/** Argumente von dgram.Socket.bind; udp6 bleibt IPv6 (::1). */
function localBindArgs(type, args) {
  const [first, second] = args;
  const callback = args.find((x) => typeof x === 'function');
  const given = first !== null && typeof first === 'object' ? first : { port: typeof first === 'number' ? first : 0, address: typeof second === 'string' ? second : undefined };
  if (given.fd !== undefined) throw new Error('nur-localhost: bind(fd) ist nicht prüfbar');
  const address = isLoopback(given.address) ? given.address : (type === 'udp6' ? '::1' : LOCAL);
  return [{ ...given, port: given.port || 0, address }, ...(callback ? [callback] : [])];
}

/** Wirkliche Adresse prüfen. Rückgabe: Fehlertext oder null (Unix-Sockets haben keine Adresse). */
function exposedAddress(bound) {
  if (bound === null || bound === undefined || typeof bound === 'string') return null;
  return isLoopback(bound.address) ? null : `${bound.address}:${bound.port}`;
}

function install(net, dgram, fail = (text) => {
  process.stderr.write(`nur-localhost: lauscht auf ${text} — im LAN erreichbar, Abbruch\n`);
  process.exit(NOT_LOCAL_EXIT);
}) {
  const listen = net.Server.prototype.listen;
  net.Server.prototype.listen = function listenLocal(...args) {
    this.prependOnceListener('listening', () => {
      const bad = exposedAddress(this.address());
      if (bad) fail(bad);
    });
    return listen.apply(this, localListenArgs(args));
  };
  const bind = dgram.Socket.prototype.bind;
  dgram.Socket.prototype.bind = function bindLocal(...args) {
    this.prependOnceListener('listening', () => {
      const bad = exposedAddress(this.address());
      if (bad) fail(bad);
    });
    return bind.apply(this, localBindArgs(this.type, args));
  };
}

module.exports = { exposedAddress, install, isLoopback, localBindArgs, localListenArgs, NOT_LOCAL_EXIT };

// Nur als Preload installieren, nicht beim require() im Unit-Test (dort gibt es kein Elternmodul-Flag).
if (process.env.DVHUB_TEST_NUR_LOCALHOST === '1') install(require('node:net'), require('node:dgram'));
