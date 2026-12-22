// test/e2e-nur-localhost.test.js — Test-DVhubs lauschen nur auf localhost, auch nicht über IPv6 (29.11.2026).
// Hier wird nie wirklich auf allen Schnittstellen gelauscht: Adressen mit reinen Funktionen und Attrappen,
// echte Sockets nur in einem Kindprozess mit dem Preload.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { EventEmitter } from 'node:events';
import { spawnSync } from 'node:child_process';

import { DVHUB_DIR, PRELOAD, localhostOnlyEnv } from './helpers/dvhub-server.js';

const guard = createRequire(import.meta.url)(PRELOAD);
const OPEN = ['0.0.0.0', '::', '[::]', '0:0:0:0:0:0:0:0', '::ffff:0.0.0.0', '', undefined, null, '192.168.1.5', '10.0.0.1', 'fe80::1%en0', '2001:db8::1', '::ffff:192.168.1.5', '1127.0.0.1', '127.0.0.1.example', 'mein-rechner.local'];
const LOCAL = ['127.0.0.1', '127.1.2.3', '::1', '[::1]', '0:0:0:0:0:0:0:1', '::ffff:127.0.0.1', 'localhost', 'LOCALHOST'];

test('0.0.0.0, :: und jede LAN-Adresse gelten als offen, nur die eigene Maschine als lokal', () => {
  for (const a of OPEN) assert.equal(guard.isLoopback(a), false, String(a));
  for (const a of LOCAL) assert.equal(guard.isLoopback(a), true, a);
  assert.equal(guard.exposedAddress({ address: '::', port: 80 }), ':::80');
  assert.equal(guard.exposedAddress({ address: '0.0.0.0', port: 80 }), '0.0.0.0:80');
  assert.equal(guard.exposedAddress({ address: '::1', port: 80 }), null);
  assert.equal(guard.exposedAddress('/tmp/x.sock'), null);
});

test('listen: jede Aufrufform landet auf localhost, Port, Backlog und Rückruf bleiben', () => {
  const cb = () => {};
  const L = (...a) => guard.localListenArgs(a);
  for (const args of [[8080], ['8080'], [8080, cb], [8080, 511, cb], [8080, undefined, cb], ...OPEN.filter((h) => typeof h === 'string').map((h) => [8080, h, 511, cb])]) {
    const [opt, back] = L(...args);
    assert.deepEqual([opt.port, opt.host], [8080, '127.0.0.1'], JSON.stringify(args));
    assert.equal(opt.backlog, args.includes(511) ? 511 : undefined);
    assert.equal(back, args.includes(cb) ? cb : undefined);
  }
  assert.deepEqual(L(), [{ port: 0, host: '127.0.0.1' }]);
  assert.deepEqual(L(cb), [{ port: 0, host: '127.0.0.1' }, cb]);
  for (const host of OPEN) assert.equal(L({ port: 1, host, ipv6Only: true, exclusive: true })[0].host, '127.0.0.1', String(host));
  assert.deepEqual(L({ port: 1, host: '::', ipv6Only: true, exclusive: true }, cb), [{ port: 1, exclusive: true, host: '127.0.0.1' }, cb]);
  // Lokale Adressen bleiben, wie sie sind; Unix-Sockets auch.
  for (const host of LOCAL) assert.equal(L(8080, host)[0].host, host);
  assert.deepEqual(L('/tmp/x.sock', cb), ['/tmp/x.sock', cb]);
  assert.deepEqual(L({ path: '/tmp/x.sock' }), [{ path: '/tmp/x.sock' }]);
  for (const handle of [{ fd: 3 }, { _handle: {} }, {}]) assert.throws(() => L(handle), /nicht prüfbar/);
});

test('UDP: udp4 → 127.0.0.1, udp6 → ::1, nie 0.0.0.0 oder ::', () => {
  const cb = () => {};
  assert.deepEqual(guard.localBindArgs('udp4', [5353, '0.0.0.0', cb]), [{ port: 5353, address: '127.0.0.1' }, cb]);
  assert.deepEqual(guard.localBindArgs('udp6', [{ port: 5353, address: '::', exclusive: true }]), [{ port: 5353, address: '::1', exclusive: true }]);
  assert.deepEqual(guard.localBindArgs('udp4', []), [{ port: 0, address: '127.0.0.1' }]);
  assert.deepEqual(guard.localBindArgs('udp4', [cb]), [{ port: 0, address: '127.0.0.1' }, cb]);
  assert.throws(() => guard.localBindArgs('udp4', [{ fd: 3 }]), /nicht prüfbar/);
});

test('zweite Sicherung: meldet der Server nach dem Öffnen 0.0.0.0 oder ::, bricht er ab', () => {
  for (const [address, bad] of [['::', true], ['0.0.0.0', true], ['192.168.1.5', true], ['127.0.0.1', false], ['::1', false]]) {
    // Attrappe, die die Vorgabe ignoriert und trotzdem auf `address` lauscht.
    class Fake extends EventEmitter {
      listen() { this.emit('listening'); return this; }
      bind() { this.emit('listening'); return this; }
      address() { return { address, port: 8080 }; }
    }
    for (const kind of ['listen', 'bind']) {
      const Server = class extends Fake {}; const Socket = class extends Fake {};
      const failed = [];
      guard.install({ Server }, { Socket }, (text) => failed.push(text));
      new (kind === 'listen' ? Server : Socket)()[kind](8080);
      assert.deepEqual(failed, bad ? [`${address}:8080`] : [], `${kind} ${address}`);
    }
  }
});

test('echter Kindprozess samt Enkelprozess: TCP, HTTP und UDP nur lokal, vorhandene NODE_OPTIONS bleiben', (t) => {
  // Ordner mit Leerzeichen: der Preload-Pfad in NODE_OPTIONS muss trotzdem ankommen.
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub nur localhost '));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const script = path.join(dir, 'probe.cjs');
  fs.writeFileSync(script, `
    const net = require('node:net'), http = require('node:http'), dgram = require('node:dgram'), { spawnSync } = require('node:child_process');
    const tcp = (make, ...a) => new Promise((ok, no) => { const s = make(); s.on('error', no); s.listen(...a, () => { const r = s.address().address; s.close(() => ok(r)); }); });
    const udp = (type, ...a) => new Promise((ok, no) => { const s = dgram.createSocket(type); s.on('error', no); s.bind(...a, () => { const r = s.address().address; s.close(() => ok(r)); }); });
    (async () => {
      const out = { tcp: [await tcp(() => net.createServer(), 0), await tcp(() => net.createServer(), 0, '0.0.0.0'), await tcp(() => net.createServer(), 0, '::'),
        await tcp(() => net.createServer(), { port: 0, host: '::', ipv6Only: true }), await tcp(() => http.createServer(), 0), await tcp(() => http.createServer(), { port: 0 })],
        udp4: [await udp('udp4', 0), await udp('udp4', { port: 0, address: '0.0.0.0' })], warn: process.execArgv.length, opts: process.env.NODE_OPTIONS };
      if (!process.env.ENKEL) out.enkel = JSON.parse(spawnSync(process.execPath, [__filename], { env: { ...process.env, ENKEL: '1' }, encoding: 'utf8' }).stdout);
      console.log(JSON.stringify(out));
    })().catch((e) => { console.error(e); process.exit(1); });`);
  const copied = path.join(dir, 'nur-localhost.cjs');
  fs.copyFileSync(PRELOAD, copied);
  const env = localhostOnlyEnv({ ...process.env, NODE_OPTIONS: '--no-deprecation' });
  assert.ok(env.NODE_OPTIONS.includes('--no-deprecation'));
  for (const options of [env.NODE_OPTIONS, env.NODE_OPTIONS.replace(JSON.stringify(PRELOAD), JSON.stringify(copied))]) {
    const r = spawnSync(process.execPath, [script], { env: { ...env, NODE_OPTIONS: options }, encoding: 'utf8', timeout: 60_000 });
    assert.equal(r.status, 0, r.stderr);
    const out = JSON.parse(r.stdout);
    for (const p of [out, out.enkel]) {
      assert.deepEqual([...new Set([...p.tcp, ...p.udp4])], ['127.0.0.1']);
      assert.equal(p.tcp.length, 6);
    }
  }
  assert.equal(localhostOnlyEnv(env).NODE_OPTIONS, env.NODE_OPTIONS, 'kein doppelter Preload');
});

test('jeder Test, der server.js startet, nimmt den Helfer', () => {
  const dirs = [path.join(DVHUB_DIR, 'test'), path.join(DVHUB_DIR, 'test', 'api'), path.join(DVHUB_DIR, 'test', 'migrations'), path.join(DVHUB_DIR, '..', 'test')];
  const direct = /(?:spawn|spawnSync|fork|execFile|execFileSync)\s*\([^;]{0,200}?['"`](?:[^'"`]*\/)?server\.js['"`]/s;
  // Der Suchausdruck selbst erkennt die früheren Formen (sonst wäre der Wächter wirkungslos).
  for (const code of ["spawn(process.execPath, ['server.js'], {", "fork('server.js')", "spawn(process.execPath,\n  [`${dir}/server.js`])"]) assert.match(code, direct);
  const users = [];
  const offenders = [];
  for (const dir of dirs.filter((d) => fs.existsSync(d))) {
    for (const name of fs.readdirSync(dir).filter((n) => n.endsWith('.test.js') && n !== 'e2e-nur-localhost.test.js')) {
      const src = fs.readFileSync(path.join(dir, name), 'utf8');
      if (src.includes('spawnDvhub(')) users.push(name);
      if (direct.test(src)) offenders.push(name);
    }
  }
  assert.deepEqual(offenders, []);
  assert.deepEqual(users.sort(), ['datenspende-e2e.test.js', 'grid-share-reset-worker-e2e.test.js', 'input-ha-loxone-e2e.test.js', 'market-automation-regelverlust-e2e.test.js',
    'schedule-rules-store-e2e.test.js']);
});
