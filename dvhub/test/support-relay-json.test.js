// test/support-relay-json.test.js — relay.json lesen und schreiben, Tunnel-Dienst und
// Portal-Client (M31a). Beide Einrichtungswege: support-provision-relay.test.js.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync, spawn } from 'node:child_process';
import { createSupportTunnel } from '../services/support-tunnel.js';
import { assignRelayFilePorts, ensureRelayFile, readRelayState } from '../services/relay-sidecar.js';
import { createInstallerPortalClient } from '../services/installer-portal-client.js';
import { HAS_FLOCK, OLD, RELAY_OK, ROOT, box } from './helpers/relay-box.js';


// ── Tunnel-Dienst ──────────────────────────────────────────────────────────
const PORTS = { shellPort: 49120, webPort: 49121 };
function tunnel(b, deps = {}) {
  const logs = [];
  const ctx = { getDataDir: () => b.data, getCfg: () => ({ httpPort: 8080 }), pushLog: (ev, d) => logs.push({ ev, d }) };
  return { tun: createSupportTunnel(ctx, { unitMode: () => false, runDir: null, ...deps }), logs };
}
for (const [what, relay] of [['leer', ''], ['kaputt', '{"host":'], ['Liste', '[1,2]'], ['nur Ports', JSON.stringify({ shellPort: 49001, webPort: 49002 })]]) {
  test(`assignRelayPorts: relay.json ${what} → vollständig mit mitgelieferten Werten, nie nur Ports`, async () => {
    const b = box({ relay });
    try {
      assert.equal((await tunnel(b, { fs }).tun.assignRelayPorts(PORTS)).ok, true);
      assert.deepEqual(JSON.parse(fs.readFileSync(b.rj, 'utf8')), { host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', ...PORTS });
    } finally { b.done(); }
  });
}
// M31b: Was sich nicht schreiben lässt, gilt flüchtig bis zum Neustart — die Datei bleibt unverändert.
test('assignRelayPorts: nicht lesbar → nie schreiben, Ports nur flüchtig, eigener Code', async () => {
  const b = box();
  try {
    const deny = (fn) => (p, ...a) => { if (p === b.rj) throw Object.assign(new Error('EACCES'), { code: 'EACCES' }); return fn(p, ...a); };
    const fsx = { ...fs, readFileSync: deny(fs.readFileSync), openSync: deny(fs.openSync) };
    const r = await tunnel(b, { fs: fsx }).tun.assignRelayPorts(PORTS);
    assert.equal(fs.readFileSync(b.rj, 'utf8'), RELAY_OK);
    assert.deepEqual([r.ok, r.persisted, r.detail], [true, false, 'relay_unreadable']);
  } finally { b.done(); }
});
test('assignRelayPorts: Platte voll → alter Inhalt bleibt, keine Zwischendatei, Ports flüchtig, detail nur als Code', async () => {
  const b = box();
  try {
    const full = (...a) => { const e = new Error(`ENOSPC: no space left on device, open '${b.rj}'`); e.code = 'ENOSPC'; if (typeof a[0] === 'string') fs.writeFileSync(a[0], ''); throw e; };
    const r = await tunnel(b, { fs: { ...fs, writeFileSync: full, writeSync: full } }).tun.assignRelayPorts(PORTS);
    assert.equal(fs.readFileSync(b.rj, 'utf8'), RELAY_OK);
    assert.deepEqual(r, { ok: true, changed: true, persisted: false, detail: 'disk_full' });
    assert.deepEqual(fs.readdirSync(b.sup).filter((f) => f.startsWith('relay.json') && f !== 'relay.json'), []);
  } finally { b.done(); }
});
test('assignRelayPorts: fsync vor dem Umbenennen', async () => {
  const b = box();
  try {
    const order = [];
    const fsx = { ...fs, fsyncSync: (fd) => { order.push('fsync'); return fs.fsyncSync(fd); }, renameSync: (a, c) => { order.push('rename'); return fs.renameSync(a, c); } };
    assert.equal((await tunnel(b, { fs: fsx }).tun.assignRelayPorts(PORTS)).ok, true);
    assert.deepEqual(order.slice(0, 2), ['fsync', 'rename']);
  } finally { b.done(); }
});
test('Container: ohne ausdrückliche Freigabe vom Start kein SSH-Dienst, auch wenn alte Dateien noch da sind', () => {
  const b = box();
  try {
    fs.writeFileSync(path.join(b.sup, 'sshd_config'), 'x'); fs.writeFileSync(path.join(b.sup, 'support_authorized_keys'), 'x');
    const spawned = [];
    const fsx = { ...fs, existsSync: (p) => (p === '/usr/sbin/sshd' || p === '/usr/bin/autossh' ? true : fs.existsSync(p)) };
    const { tun } = tunnel(b, { inContainer: true, fs: fsx, spawn: (bin) => { spawned.push(bin); return { pid: 4242, on() {}, kill() {}, stderr: { on() {} } }; }, setTimeout: () => ({ unref() {} }), clearTimeout: () => {} });
    assert.equal(tun.status().shellAvailable, false);
    assert.equal(tun.open({ ttlMin: 30 }).ok, true);
    assert.deepEqual(spawned, ['/usr/bin/autossh']);
  } finally { b.done(); }
});

// ── Portal-Client ──────────────────────────────────────────────────────────
test('Portal-Client: write_failed nennt den Code, nie Pfad oder freien Text', async () => {
  const b = box();
  try {
    let results = null;
    const fetchImpl = async (url, o = {}) => {
      if (url.endsWith('/api/pair/claim')) return { status: 200, json: { ok: true, applianceToken: 'T', status: 'approved' } };
      if (url.endsWith('/api/poll')) return { status: 200, json: { ok: true, approved: true, commands: [{ id: 'c1', type: 'open_tunnel', args: { ttlMin: 30, ...PORTS } }, { id: 'c2', type: 'open_tunnel', args: { ttlMin: 30, ...PORTS } }] } };
      if (url.endsWith('/api/command-result')) { results = o.body.results; return { status: 200, json: { ok: true } }; }
      return { status: 404, json: null };
    };
    const answers = [{ ok: false, error: 'write_failed', detail: 'disk_full' }, { ok: false, error: 'write_failed', detail: `ENOSPC: open '${b.rj}'` }];
    const ctx = {
      getDataDir: () => b.data, getCfg: () => ({ apiToken: 't'.repeat(20), httpPort: 8080, installerPortal: { enabled: true, allowTunnel: true } }), pushLog: () => {},
      getCachedRuntimeStatusPayload: () => ({}), getAppVersion: () => ({ versionLabel: 'v0' }),
      licenseService: { isProActive: () => true, isSupportEligible: () => true, getState: () => ({ status: 'active' }) },
      supportTunnel: { status: () => ({ provisioned: false, open: false, relay: {} }), publicKey: () => null, assignRelayPorts: () => answers.shift() },
    };
    const client = createInstallerPortalClient(ctx, { fetchImpl });
    await client.claim({ portalUrl: 'https://portal.example.de', pairingCode: '123456' });
    await client.pollOnce();
    assert.equal(results[0].result.error, 'write_failed');
    assert.equal(results[0].result.detail, 'disk_full');
    assert.ok(!JSON.stringify(results).includes(b.dir), JSON.stringify(results));
    assert.equal(results[1].result.detail, 'unknown');
  } finally { b.done(); }
});

// ── Weitere Fälle (Plan M31a) ──────────────────────────────────────────────
test('relay.json: Zustände und gültige Altbestände', () => {
  const b = box();
  try {
    const st = (text) => { fs.writeFileSync(b.rj, text); return readRelayState(b.rj).state; };
    assert.equal(st(RELAY_OK), 'ok');
    assert.equal(st('{"shellPort":"49101","webPort":49102}'), 'ok', 'Zahlentext und fehlende Felder wie bisher');
    assert.equal(st('{"host":"eigenes-relay.example","port":22,"user":"x","shellPort":12001,"webPort":12002,"extra":1}'), 'ok');
    assert.equal(st(' \n'), 'empty');
    for (const bad of ['{', 'null', '[]', '"x"', '{"host":5}', '{"host":"-oProxyCommand=x"}', '{"user":"a b"}', '{"port":0}', '{"shellPort":-1}', '{"webPort":70000}', '{"shellPort":true}']) {
      assert.equal(st(bad), 'broken', bad);
      assert.deepEqual(readRelayState(b.rj).data, {});
    }
    fs.rmSync(b.rj); assert.equal(readRelayState(b.rj).state, 'missing');
    fs.symlinkSync(path.join(b.dir, 'fehlt'), b.rj); assert.equal(readRelayState(b.rj).state, 'unreadable', 'Verweis');
    fs.rmSync(b.rj); execFileSync('mkfifo', [b.rj]); assert.equal(readRelayState(b.rj).state, 'unreadable', 'FIFO hängt nicht');
    fs.rmSync(b.rj); fs.writeFileSync(b.rj, '{'.padEnd(70 * 1024)); assert.equal(readRelayState(b.rj).state, 'unreadable', 'zu groß');
  } finally { b.done(); }
});
test('Einrichtung behält zugeteilte Ports und unbekannte Felder', () => {
  const b = box({ relay: JSON.stringify({ host: 'alt', port: 1, user: 'alt', shellPort: 49101, webPort: 49102, extra: 'x' }) });
  try {
    assert.equal(ensureRelayFile(b.rj).changed, true);
    assert.deepEqual(JSON.parse(fs.readFileSync(b.rj, 'utf8')), { host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', shellPort: 49101, webPort: 49102, extra: 'x' });
    assert.equal(ensureRelayFile(b.rj).changed, false);
  } finally { b.done(); }
});
// Ein älteres DVhub kennt die Sperre nicht und kann genau vor dem Umbenennen schreiben.
for (const [what, relay] of [['vorhanden', RELAY_OK.replace('support.dvhub.de', 'alt.invalid').replace('49101', '0').replace('49102', '0')], ['leer', ''], ['fehlt', null]]) {
  test(`Vergleich direkt vor dem Umbenennen: fremde Ports (${what}) gehen nicht verloren`, () => {
    const b = box({ relay: relay ?? '' });
    try {
      if (relay === null) fs.rmSync(b.rj);
      let done = false;
      const fsx = { ...fs, fsyncSync: (fd) => {
        fs.fsyncSync(fd);
        if (!done) { done = true; fs.writeFileSync(b.rj, JSON.stringify({ shellPort: 49120, webPort: 49121 })); }
      } };
      assert.equal(ensureRelayFile(b.rj, undefined, { fsImpl: fsx }).ok, true);
      assert.deepEqual(JSON.parse(fs.readFileSync(b.rj, 'utf8')), { shellPort: 49120, webPort: 49121, host: 'support.dvhub.de', port: 47821, user: 'dvhub-support' });
      assert.deepEqual(fs.readdirSync(b.sup).filter((f) => f.includes('.tmp-')), []);
    } finally { b.done(); }
  });
}
test('Absturz an jeder Schreibstelle: danach steht die alte oder die ganze neue Datei da', () => {
  for (const relay of [RELAY_OK, '', null]) {
    for (const op of ['openSync', 'writeSync', 'fchmodSync', 'fsyncSync', 'closeSync', 'renameSync', 'linkSync', 'unlinkSync']) {
      const b = box({ relay: relay ?? '' });
      try {
        if (relay === null) fs.rmSync(b.rj);
        // Ab hier scheitert jeder Aufruf dieser Funktion fürs Schreiben (auch das Aufräumen).
        const fsx = { ...fs, [op]: (...a) => {
          if (op === 'openSync' && a[1] !== 'wx') return fs.openSync(...a);
          if (op === 'closeSync') fs.closeSync(a[0]);
          throw Object.assign(new Error('Absturz'), { code: 'EIO' });
        } };
        try { assignRelayFilePorts(b.rj, PORTS, { fsImpl: fsx }); } catch { /* Absturz */ }
        const now = fs.existsSync(b.rj) ? fs.readFileSync(b.rj, 'utf8') : null;
        const full = { host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', ...PORTS };
        if (now !== relay) assert.deepEqual(JSON.parse(now), full, `${op}, vorher ${JSON.stringify(relay)}`);
      } finally { b.done(); }
    }
  }
});
test('alte Zwischendateien aus einem Absturz verschwinden, frische bleiben', () => {
  const b = box();
  try {
    const old = `${b.rj}.tmp-1-alt`; const fresh = `${b.rj}.tmp-1-neu`;
    fs.writeFileSync(old, 'x'); fs.utimesSync(old, OLD, OLD); fs.writeFileSync(fresh, 'x');
    assert.equal(assignRelayFilePorts(b.rj, PORTS).ok, true);
    assert.deepEqual([fs.existsSync(old), fs.existsSync(fresh)], [false, true]);
  } finally { b.done(); }
});

// Echte Sperre (nur Linux): Einrichtung und DVhub schreiben gleichzeitig.
test('Sperre: solange sie belegt ist, schreibt niemand; danach klappt es, und nichts geht verloren', { skip: HAS_FLOCK ? false : 'kein flock (macOS)' }, async () => {
  const b = box({ relay: RELAY_OK.replace('support.dvhub.de', 'alt.invalid') });
  try {
    const before = fs.readFileSync(b.rj, 'utf8');
    const holder = spawn('flock', ['-n', b.sup, 'sleep', '60'], { stdio: 'ignore', detached: true });
    await new Promise((r) => setTimeout(r, 500));
    const busy = await tunnel(b, { sleep: async () => {} }).tun.assignRelayPorts(PORTS);
    // M31b: die Datei bleibt, die Ports gelten bis dahin flüchtig.
    assert.deepEqual(busy, { ok: true, changed: true, persisted: false, detail: 'lock_busy' });
    assert.equal(fs.readFileSync(b.rj, 'utf8'), before);
    process.kill(-holder.pid, 'SIGKILL');
    await new Promise((r) => setTimeout(r, 300));
    // Nach dem harten Ende des Besitzers ist sie frei; Einrichtung und DVhub zugleich.
    const helper = path.join(ROOT, 'dvhub', 'scripts', 'relay-sidecar.mjs');
    const ensure = () => new Promise((resolve) => {
      const p = spawn('sh', ['-c', 'n=0; while [ $n -lt 40 ]; do flock -n "$1" "$2" "$3" ensure "$4" support.dvhub.de 47821 dvhub-support >/dev/null; rc=$?; [ $rc -ne 1 ] && exit $rc; n=$((n+1)); sleep 0.1; done; exit 9', 'sh', b.sup, process.execPath, helper, b.rj], { stdio: 'ignore' });
      p.on('exit', resolve);
    });
    const [a, c, d] = await Promise.all([ensure(), tunnel(b).tun.assignRelayPorts(PORTS), ensure()]);
    assert.deepEqual([a, c.ok, d], [0, true, 0]);
    assert.deepEqual(JSON.parse(fs.readFileSync(b.rj, 'utf8')), { host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', ...PORTS });
  } finally { b.done(); }
});
test('ohne flock wird unter Linux nicht geschrieben', { skip: process.platform === 'linux' ? false : 'nur Linux' }, async () => {
  const b = box();
  try {
    const r = await tunnel(b, { execFile: (_f, _a, _o, cb) => cb(Object.assign(new Error('ENOENT'), { code: 'ENOENT' }), '', '') }).tun.assignRelayPorts(PORTS);
    assert.deepEqual(r, { ok: true, changed: true, persisted: false, detail: 'lock_unavailable' });
    assert.equal(fs.readFileSync(b.rj, 'utf8'), RELAY_OK);
  } finally { b.done(); }
});

// ── Ohne flock (M31a): nichts scheitert, aber es wird auch nicht ohne Sperre geschrieben ──
test('Ports schon richtig gespeichert: geht auch ohne flock (nichts zu schreiben)', async () => {
  const b = box({ relay: '{"host":"kaputt' });
  try {
    const never = async () => { throw new Error('darf nicht schreiben'); };
    fs.writeFileSync(b.rj, JSON.stringify({ shellPort: PORTS.shellPort, webPort: PORTS.webPort }));
    assert.deepEqual(await tunnel(b, { writePorts: never }).tun.assignRelayPorts(PORTS), { ok: true, changed: false });
    // Andere Ports: der Schreibweg wird wirklich benutzt, sein Fehler kommt als Code zurück (Ports flüchtig, M31b).
    assert.deepEqual(await tunnel(b, { writePorts: never }).tun.assignRelayPorts({ shellPort: 49200, webPort: 49201 }), { ok: true, changed: true, persisted: false, detail: 'unknown' });
  } finally { b.done(); }
});
