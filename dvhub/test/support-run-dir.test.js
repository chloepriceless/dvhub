// test/support-run-dir.test.js — Fern-Support geht auch bei voller Platte auf (M31b, Feld 21.11.).
// Anfrage, Zustand und Protokoll liegen im flüchtigen Ordner /run/dvhub-support, Ports, die sich
// nicht speichern lassen, gelten flüchtig. Freigabe, Lizenz, Schlüssel, Laufzeit und Rechte gelten
// unverändert. Volle Platte: hier per ENOSPC im Datenordner nachgestellt; der Lauf mit echtem
// vollem Dateisystem und echter systemd-Unit liegt bei den Belegen.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { EventEmitter } from 'node:events';
import { createSupportTunnel, checkSupportRunDir, supportRunDirPath, SUPPORT_RUN_DIR_DEFAULT } from '../services/support-tunnel.js';
import { createInstallerPortalClient } from '../services/installer-portal-client.js';
import { portalTunnelResult, tunnelLastErrorText } from '../services/support-tunnel-codes.js';
import { RELAY_OK, ROOT, box } from './helpers/relay-box.js';

const PORTS = { shellPort: 49120, webPort: 49121 };
const SCRIPT = path.join(ROOT, 'dvhub-support-tunnel.sh');
const IS_LINUX = process.platform === 'linux';
const SHM_OK = IS_LINUX && (() => { try { return fs.statfsSync('/dev/shm').type === 0x01021994; } catch { return false; } })();

// Datenordner „voll“: jedes Schreiben unter support/ scheitert mit ENOSPC (wie M31a).
function fullFs(b) {
  const inSup = (p) => typeof p === 'string' && p.startsWith(b.sup);
  const err = (p) => Object.assign(new Error(`ENOSPC: no space left on device, open '${p}'`), { code: 'ENOSPC' });
  const fds = new Set();
  return {
    ...fs,
    openSync: (p, f, m) => { if (inSup(p) && /[wax+]/.test(String(f ?? 'r'))) throw err(p); const fd = fs.openSync(p, f, m); return fd; },
    writeFileSync: (p, d, o) => { if (inSup(p)) throw err(p); return fs.writeFileSync(p, d, o); },
    renameSync: (a, c) => { if (inSup(c)) throw err(c); return fs.renameSync(a, c); },
    mkdirSync: (p, o) => { if (inSup(p) && !fs.existsSync(p)) throw err(p); return fs.mkdirSync(p, o); },
    _fds: fds,
  };
}
function runDirFor(b) {
  const d = path.join(b.dir, 'run-dvhub-support');
  fs.mkdirSync(d, { mode: 0o700 });
  return d;
}
function fakeChild() {
  const c = new EventEmitter();
  c.pid = 77777; c.stderr = new EventEmitter(); c.kill = () => { c.killed = true; };
  return c;
}
function tunnelCtx(b, cfg = {}) {
  const logs = [];
  return { logs, ctx: { getDataDir: () => b.data, getCfg: () => ({ httpPort: 8080, ...cfg }), pushLog: (ev, d) => logs.push({ ev, d }) } };
}

// ── Ordnerprüfung (gleiche Regeln in DVhub und im Skript) ─────────────────
test('checkSupportRunDir: nur eigener Ordner, 0700, kein Verweis, auf tmpfs', () => {
  const st = (o) => ({ isSymbolicLink: () => !!o.link, isDirectory: () => o.dir !== false, uid: o.uid ?? 1000, mode: o.mode ?? 0o40700 });
  const fsx = (o, type = 0x01021994) => ({ lstatSync: () => st(o), statfsSync: () => ({ type }) });
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({}), uid: 1000 }).ok, true);
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({ link: true }), uid: 1000 }).reason, 'not_dir');
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({ dir: false }), uid: 1000 }).reason, 'not_dir');
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({ uid: 0 }), uid: 1000 }).reason, 'owner');
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({ mode: 0o40750 }), uid: 1000 }).reason, 'mode');
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: fsx({}, 0xef53), uid: 1000 }).reason, 'not_tmpfs', 'ext4 zählt nicht');
  assert.equal(checkSupportRunDir('/run/x', { fsImpl: { lstatSync: () => { throw new Error('ENOENT'); } }, uid: 1000 }).reason, 'missing');
  assert.equal(supportRunDirPath({}), SUPPORT_RUN_DIR_DEFAULT);
  assert.equal(supportRunDirPath({ DVHUB_SUPPORT_RUN_DIR: 'relativ' }), null, 'nur absolute Pfade');
});
test('checkSupportRunDir: echtes tmpfs (/dev/shm) und echte Platte', { skip: SHM_OK ? false : 'nur Linux mit tmpfs unter /dev/shm' }, () => {
  const d = fs.mkdtempSync('/dev/shm/m31b-');
  try {
    fs.chmodSync(d, 0o700);
    assert.equal(checkSupportRunDir(d).ok, true);
    fs.chmodSync(d, 0o755);
    assert.equal(checkSupportRunDir(d).reason, 'mode');
    fs.chmodSync(d, 0o700);
    const link = `${d}-verweis`;
    fs.symlinkSync(d, link);
    try { assert.equal(checkSupportRunDir(link).reason, 'not_dir'); } finally { fs.unlinkSync(link); }
    const disk = fs.mkdtempSync(path.join(ROOT, '.m31b-'));
    try {
      fs.chmodSync(disk, 0o700);
      if (fs.statfsSync(disk).type !== 0x01021994) assert.equal(checkSupportRunDir(disk).reason, 'not_tmpfs');
    } finally { fs.rmSync(disk, { recursive: true, force: true }); }
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
});

// ── Prozess-Modus (Docker, ohne Tunnel-Unit): Ports nur im Speicher ───────
for (const [what, relay] of [['in Ordnung (andere Ports)', RELAY_OK], ['leer', ''], ['unlesbar (Ordner statt Datei)', 'DIR']]) {
  test(`Platte voll, relay.json ${what}: Tunnel geht im Prozess-Modus auf, Relay aus der Bereitstellung`, async () => {
    const b = box({ relay });
    try {
      const before = relay === 'DIR' ? null : fs.readFileSync(b.rj, 'utf8');
      const spawned = [];
      const { ctx, logs } = tunnelCtx(b);
      const tun = createSupportTunnel(ctx, {
        fs: fullFs(b), unitMode: () => false, runDir: null, inContainer: false,
        spawn: (bin, args) => { spawned.push(args); return fakeChild(); },
        setTimeout: () => ({ unref() {} }), clearTimeout: () => {},
      });
      const r = await tun.assignRelayPorts(PORTS, { via: 'installer_portal' });
      assert.equal(r.ok, true, JSON.stringify(r));
      assert.equal(r.persisted, false);
      assert.ok(['disk_full', 'relay_unreadable'].includes(r.detail), r.detail);
      const o = await tun.open({ ttlMin: 30 });
      assert.equal(o.ok, true, JSON.stringify(o));
      const a = spawned[0].join(' ');
      assert.match(a, /-R 127\.0\.0\.1:49120:127\.0\.0\.1:22 -R 127\.0\.0\.1:49121:/);
      assert.match(a, /-p 47821 .* dvhub-support@support\.dvhub\.de$/);
      assert.equal(tun.status().portsVolatile, true);
      if (before !== null) assert.equal(fs.readFileSync(b.rj, 'utf8'), before, 'relay.json bleibt, wie sie war');
      assert.ok(logs.some((l) => l.ev === 'support_tunnel_ports_volatile'));
      // Nach dem Neustart von DVhub (ohne flüchtigen Ordner) sind die Ports weg: das Portal schickt sie neu.
      const again = createSupportTunnel(ctx, { fs: fullFs(b), unitMode: () => false, runDir: null });
      if (relay !== RELAY_OK) assert.equal(again.status().relay.shellPort, 0);
    } finally { b.done(); }
  });
}

// ── Dienst-Modus: Anfrage und Zustand im flüchtigen Ordner ────────────────
function unitTunnel(b, run, { fsImpl, onStart } = {}) {
  const calls = [];
  const { ctx, logs } = tunnelCtx(b);
  const tun = createSupportTunnel(ctx, {
    fs: fsImpl || fs, unitMode: () => true, runDir: run, runDirOk: (d) => d === run && fs.existsSync(run),
    bootId: () => 'boot-a', sleep: async () => {}, isAlive: (pid) => pid === process.pid,
    setTimeout: () => ({ unref() {} }), clearTimeout: () => {},
    execFile: (cmd, args, opts, cb) => {
      calls.push([cmd, ...args].join(' '));
      if (args.includes('start')) onStart?.();
      cb(null, '', '');
    },
  });
  return { tun, calls, logs };
}
for (const [what, relay] of [['in Ordnung', RELAY_OK], ['leer', '']]) {
  test(`Platte voll, relay.json ${what}: Anfrage und Zustand im flüchtigen Ordner, Tunnel-Dienst startet`, async () => {
    const b = box({ relay });
    try {
      const run = runDirFor(b);
      const { tun, calls } = unitTunnel(b, run, {
        fsImpl: fullFs(b),
        onStart: () => fs.writeFileSync(path.join(run, 'tunnel-state.json'), JSON.stringify({ pid: process.pid, startedAt: Date.now(), expiresAt: Date.now() + 1800_000 })),
      });
      assert.equal((await tun.assignRelayPorts(PORTS)).ok, true);
      const o = await tun.open({ ttlMin: 30 });
      assert.equal(o.ok, true, JSON.stringify(o));
      assert.deepEqual(calls, ['sudo -n systemctl start dvhub-support-tunnel.service']);
      const req = JSON.parse(fs.readFileSync(path.join(run, 'tunnel.json'), 'utf8'));
      assert.deepEqual([req.host, req.port, req.user, req.shellPort, req.webPort], ['support.dvhub.de', 47821, 'dvhub-support', 49120, 49121]);
      assert.equal((fs.statSync(path.join(run, 'tunnel.json')).mode & 0o777), 0o600);
      assert.ok(!fs.existsSync(path.join(b.sup, 'tunnel.json')), 'nichts nach support/');
      const ports = JSON.parse(fs.readFileSync(path.join(run, 'relay-ports.json'), 'utf8'));
      assert.deepEqual(ports, { ...PORTS, applianceId: 'test-box-1', bootId: 'boot-a' });
      assert.equal(tun.status().open, true);
      // Neustart von DVhub: Ports und Zustand kommen aus dem flüchtigen Ordner.
      const after = unitTunnel(b, run, { fsImpl: fullFs(b) }).tun.status();
      assert.deepEqual([after.open, after.relay.shellPort, after.relay.webPort, after.portsVolatile], [true, 49120, 49121, true]);
    } finally { b.done(); }
  });
}

test('flüchtige Ports gelten nur für diese Anlage, diesen Boot und den Relay-Bereich', () => {
  const b = box({ relay: '' });
  try {
    const run = runDirFor(b);
    const f = path.join(run, 'relay-ports.json');
    const ports = (o) => { fs.writeFileSync(f, JSON.stringify(o)); return unitTunnel(b, run).tun.status().relay; };
    assert.equal(ports({ ...PORTS, applianceId: 'test-box-1', bootId: 'boot-a' }).shellPort, 49120);
    assert.equal(ports({ ...PORTS, applianceId: 'andere-box', bootId: 'boot-a' }).shellPort, 0);
    assert.equal(ports({ ...PORTS, applianceId: 'test-box-1', bootId: 'boot-alt' }).shellPort, 0);
    assert.equal(ports({ shellPort: 22, webPort: 80, applianceId: 'test-box-1', bootId: 'boot-a' }).shellPort, 0);
    assert.equal(ports({ shellPort: 49120, webPort: 49120, applianceId: 'test-box-1', bootId: 'boot-a' }).shellPort, 0);
    // Host, Port und Benutzer kommen nie aus dieser Datei.
    const st = ports({ ...PORTS, applianceId: 'test-box-1', bootId: 'boot-a', host: 'evil.example.net', port: 22, user: 'root' });
    assert.deepEqual([st.host, st.port, st.user], ['support.dvhub.de', 47821, 'dvhub-support']);
  } finally { b.done(); }
});

test('Speichern klappt wieder: flüchtige Ports werden entfernt, relay.json gilt', async () => {
  const b = box({ relay: '' });
  try {
    const run = runDirFor(b);
    assert.equal((await unitTunnel(b, run, { fsImpl: fullFs(b) }).tun.assignRelayPorts(PORTS)).persisted, false);
    assert.ok(fs.existsSync(path.join(run, 'relay-ports.json')));
    const ok = await unitTunnel(b, run).tun.assignRelayPorts(PORTS);
    assert.deepEqual([ok.ok, ok.persisted], [true, undefined]);
    assert.ok(!fs.existsSync(path.join(run, 'relay-ports.json')));
    assert.equal(JSON.parse(fs.readFileSync(b.rj, 'utf8')).shellPort, 49120);
  } finally { b.done(); }
});

test('flüchtiger Ordner voll: klarer Code, kein Wechsel nach support/', async () => {
  const b = box();
  try {
    const run = runDirFor(b);
    const fsx = { ...fs, writeFileSync: (p, d, o) => { if (String(p).startsWith(run)) throw Object.assign(new Error('ENOSPC'), { code: 'ENOSPC' }); return fs.writeFileSync(p, d, o); } };
    const { tun, calls } = unitTunnel(b, run, { fsImpl: fsx });
    const o = await tun.open({ ttlMin: 30 });
    assert.deepEqual([o.ok, o.error, o.detail], [false, 'spawn_failed', 'runtime_full']);
    assert.deepEqual(calls, [], 'Dienst nicht gestartet');
    assert.ok(!fs.existsSync(path.join(b.sup, 'tunnel.json')));
  } finally { b.done(); }
});

test('ohne nutzbaren flüchtigen Ordner: wie bisher support/', async () => {
  const b = box();
  try {
    const run = path.join(b.dir, 'gibt-es-nicht');
    const { tun } = unitTunnel(b, run, { onStart: () => fs.writeFileSync(path.join(b.sup, 'tunnel-state.json'), JSON.stringify({ pid: process.pid, expiresAt: Date.now() + 60_000 })) });
    assert.equal((await tun.open({ ttlMin: 30 })).ok, true);
    assert.ok(fs.existsSync(path.join(b.sup, 'tunnel.json')));
  } finally { b.done(); }
});

test('Prüfungen bleiben: ohne Relay-Schlüssel oder Anlagen-ID öffnet nichts, auch mit flüchtigen Ports', async () => {
  for (const missing of ['support/relay_id_ed25519', 'appliance-id']) {
    const b = box({ relay: '' });
    try {
      const run = runDirFor(b);
      fs.writeFileSync(path.join(run, 'relay-ports.json'), JSON.stringify({ ...PORTS, applianceId: 'test-box-1', bootId: 'boot-a' }));
      fs.rmSync(path.join(b.data, missing));
      const { tun, calls } = unitTunnel(b, run);
      const o = await tun.open({ ttlMin: 30 });
      assert.deepEqual([o.ok, o.error], [false, 'not_provisioned'], missing);
      assert.deepEqual(calls, []);
    } finally { b.done(); }
  }
});

test('alter Fehler trägt den Beginn des Versuchs, nie „jetzt“', () => {
  const b = box();
  try {
    const run = runDirFor(b);
    fs.writeFileSync(path.join(run, 'tunnel.log'), 'Versuch: 2026-11-16T12:03:00.000Z\nTunnel: Relay x\nconnect_to 127.0.0.1 port 47822: failed.\n');
    const st = unitTunnel(b, run).tun.status();
    assert.equal(st.lastErrorAt, Date.parse('2026-11-16T12:03:00.000Z'));
    assert.match(st.lastError, /47822/);
    fs.writeFileSync(path.join(run, 'tunnel.log'), 'connect_to 127.0.0.1 port 47822: failed.\n');
    assert.equal(unitTunnel(b, run).tun.status().lastErrorAt, null, 'ohne Versuchszeile unbekannt');
    assert.equal(tunnelLastErrorText('disk_full', Date.parse('2026-11-21T14:27:00Z')), 'Speicher der Box voll (Versuch vom 2026-11-21 14:27 UTC)');
    assert.equal(tunnelLastErrorText('disk_full', null), 'Speicher der Box voll (Zeitpunkt unbekannt)');
  } finally { b.done(); }
});

// ── Portal-Befehl bei voller Platte: Freigabe, Lizenz und Eingaben ────────
async function portalRun(b, { allowTunnel = true, licensed = true, args = PORTS } = {}) {
  let results = null;
  const run = runDirFor(b);
  const spawned = [];
  const { ctx: tctx } = tunnelCtx(b);
  const tun = createSupportTunnel(tctx, {
    fs: fullFs(b), unitMode: () => false, runDir: run, runDirOk: () => true, bootId: () => 'boot-a', inContainer: false,
    spawn: (bin, a) => { spawned.push(a.join(' ')); return fakeChild(); }, setTimeout: () => ({ unref() {} }), clearTimeout: () => {},
  });
  const fetchImpl = async (url, o = {}) => {
    if (url.endsWith('/api/pair/claim')) return { status: 200, json: { ok: true, applianceToken: 'T', status: 'approved' } };
    if (url.endsWith('/api/poll')) return { status: 200, json: { ok: true, approved: true, commands: [{ id: 'c1', type: 'open_tunnel', args: { ttlMin: 30, ...args } }] } };
    if (url.endsWith('/api/command-result')) { results = o.body.results; return { status: 200, json: { ok: true } }; }
    return { status: 404, json: null };
  };
  const ctx = {
    getDataDir: () => b.data, getCfg: () => ({ apiToken: 't'.repeat(20), httpPort: 8080, installerPortal: { enabled: true, allowTunnel } }), pushLog: () => {},
    getCachedRuntimeStatusPayload: () => ({}), getAppVersion: () => ({ versionLabel: 'v0' }),
    licenseService: { isProActive: () => licensed, isSupportEligible: () => licensed, getState: () => ({ status: licensed ? 'active' : 'none' }) },
    supportTunnel: tun,
  };
  // Wie die lokale Route /api/support/tunnel/open: tun.open().
  const client = createInstallerPortalClient(ctx, { fetchImpl, execCommand: async (cmd) => ({ status: 200, json: await tun.open({ ttlMin: cmd.args.ttlMin }) }) });
  await client.claim({ portalUrl: 'https://portal.example.de', pairingCode: '123456' });
  await client.pollOnce();
  return { results, spawned, run };
}
test('Portal öffnet bei voller Platte: Antwort ok mit portsSaved false und Code', async () => {
  const b = box({ relay: '' });
  try {
    const { results, spawned } = await portalRun(b);
    assert.equal(results[0].ok, true, JSON.stringify(results));
    assert.equal(results[0].result.portsSaved, false);
    assert.equal(results[0].result.detail, 'disk_full');
    assert.equal(results[0].result.open, true);
    assert.equal(spawned.length, 1);
    assert.ok(!JSON.stringify(results).includes(b.dir));
  } finally { b.done(); }
});
test('Portal bei voller Platte: ohne Freigabe oder Lizenz keine Ports und kein Tunnel', async () => {
  for (const opt of [{ allowTunnel: false }, { licensed: false }]) {
    const b = box({ relay: '' });
    try {
      const { results, spawned, run } = await portalRun(b, opt);
      assert.equal(results[0].ok, false, JSON.stringify(opt));
      assert.ok(['tunnel_not_permitted', 'license_required'].includes(results[0].result.error));
      assert.equal(spawned.length, 0);
      assert.ok(!fs.existsSync(path.join(run, 'relay-ports.json')), 'keine flüchtigen Ports');
    } finally { b.done(); }
  }
});
test('Portal-Befehl: Relay-Host, -Port und -Benutzer aus der Anfrage zählen nie, Ports nur im Bereich', async () => {
  const b = box({ relay: '' });
  try {
    const evil = await portalRun(b, { args: { ...PORTS, host: 'evil.example.net', port: 22, user: 'root', relay: { host: 'evil.example.net' } } });
    assert.equal(evil.results[0].ok, true);
    assert.match(evil.spawned[0], /-p 47821 .* dvhub-support@support\.dvhub\.de$/);
    assert.ok(!evil.spawned[0].includes('evil'));
  } finally { b.done(); }
  const c = box({ relay: '' });
  try {
    const bad = await portalRun(c, { args: { shellPort: 22, webPort: 49121 } });
    assert.deepEqual([bad.results[0].ok, bad.results[0].result.error], [false, 'invalid_ports']);
    assert.equal(bad.spawned.length, 0);
  } finally { c.done(); }
});
test('portalTunnelResult: portsSaved und detail nur als Code', () => {
  assert.deepEqual(portalTunnelResult({ ok: true, portsSaved: false, detail: "ENOSPC: open '/var/lib/dvhub/x'", status: { open: true, expiresAt: 5 } }),
    { ok: true, portsSaved: false, detail: 'disk_full', open: true, expiresAt: 5 });
  assert.deepEqual(portalTunnelResult({ ok: true, detail: 'disk_full', status: { open: true } }), { ok: true, open: true });
});

// ── Tunnel-Skript im Dienst-Modus (echte Prüfung auf tmpfs) ──────────────
function scriptBox(relay, mode = 0o700) {
  const b = box({ relay });
  const run = fs.mkdtempSync('/dev/shm/m31b-run-');
  fs.chmodSync(run, mode);
  const bin = path.join(b.dir, 'sbin');
  fs.mkdirSync(bin);
  // autossh-Attrappe: schreibt ihre Argumente und endet gleich (Tunnel „steht“ kurz).
  fs.writeFileSync(path.join(bin, 'autossh'), `#!/usr/bin/env bash\nprintf '%s\\n' "$*" > "${b.dir}/autossh-args"\nsleep 3\n`, { mode: 0o755 });
  const env = { PATH: `${bin}:/usr/bin:/bin`, DV_DATA_DIR: b.data, HOME: b.dir, DVHUB_SUPPORT_RUN_DIR: run };
  const req = (o) => fs.writeFileSync(path.join(run, 'tunnel.json'), JSON.stringify({ expiresAt: Date.now() + 600_000, ttlMin: 10, host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', ...PORTS, localShellPort: 22, localWebPort: 47822, ...o }));
  return { b, run, env, req, done: () => { b.done(); fs.rmSync(run, { recursive: true, force: true }); } };
}
const runScript = (s) => new Promise((resolve) => {
  const p = spawn('bash', [SCRIPT, '--service'], { env: s.env });
  let err = '';
  p.stderr.on('data', (d) => { err += d; });
  p.on('exit', (code) => resolve({ code, err }));
});
for (const [what, relay] of [['in Ordnung', RELAY_OK], ['leer', ''], ['unlesbar (Ordner)', 'DIR']]) {
  test(`Skript --service: relay.json ${what}, Auftrag im flüchtigen Ordner → Tunnel startet`, { skip: SHM_OK ? false : 'nur Linux mit tmpfs' }, async () => {
    const s = scriptBox(relay);
    try {
      s.req({});
      // support/ schreibgeschützt: das Skript darf dort nichts brauchen (als root greift das nicht).
      fs.chmodSync(s.b.sup, 0o500);
      const r = await runScript(s);
      fs.chmodSync(s.b.sup, 0o700);
      const args = fs.readFileSync(path.join(s.b.dir, 'autossh-args'), 'utf8');
      assert.match(args, /-R 127\.0\.0\.1:49120:127\.0\.0\.1:22 -R 127\.0\.0\.1:49121:127\.0\.0\.1:47822 -p 47821 -i \S+ dvhub-support@support\.dvhub\.de/, `${args}${r.err}`);
      assert.match(fs.readFileSync(path.join(s.run, 'tunnel.log'), 'utf8'), /Tunnel: Relay dvhub-support@support\.dvhub\.de:47821, Ports 49120\/49121/);
      assert.ok(!fs.existsSync(path.join(s.b.sup, 'tunnel-state.json')));
    } finally { s.done(); }
  });
}
test('Skript --service: Ordner mit falschen Rechten zählt nicht, ungültige Ports oder alte Anfrage öffnen nichts', { skip: SHM_OK ? false : 'nur Linux mit tmpfs' }, async () => {
  const wide = scriptBox(RELAY_OK, 0o755);
  try {
    wide.req({});
    const r = await runScript(wide);
    assert.notEqual(r.code, 0);
    assert.ok(!fs.existsSync(path.join(wide.b.dir, 'autossh-args')), 'nicht gestartet');
  } finally { wide.done(); }
  for (const bad of [{ shellPort: 22 }, { webPort: 49120 }, { host: 'evil host' }, { expiresAt: Date.now() - 1000 }]) {
    const s = scriptBox('');
    try {
      s.req(bad);
      await runScript(s);
      assert.ok(!fs.existsSync(path.join(s.b.dir, 'autossh-args')), JSON.stringify(bad));
    } finally { s.done(); }
  }
});
test('Skript --service: Protokoll höchstens 64 KB, auch wenn ssh viel schreibt', { skip: SHM_OK ? false : 'nur Linux mit tmpfs' }, async () => {
  const s = scriptBox(RELAY_OK);
  try {
    fs.writeFileSync(path.join(s.b.dir, 'sbin', 'autossh'), '#!/usr/bin/env bash\nfor i in $(seq 1 3000); do echo "Zeile $i xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx" >&2; done\nsleep 1\n', { mode: 0o755 });
    s.req({});
    await runScript(s);
    await new Promise((r) => setTimeout(r, 300));
    const size = fs.statSync(path.join(s.run, 'tunnel.log')).size;
    assert.ok(size > 1000 && size <= 65536, String(size));
  } finally { s.done(); }
});

// ── Einrichtung legt den Ordner an, Unit darf hinein ──────────────────────
test('support-provision.sh: /run/dvhub-support per tmpfiles.d und beim Start, Unit mit ReadWritePaths, kein RuntimeDirectory', () => {
  const src = fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8');
  assert.match(src, /^RUN_SUP_DIR=\/run\/dvhub-support$/m);
  assert.match(src, /TMPF_WANT="d \$RUN_SUP_DIR 0700 \$SERVICE_USER \$SERVICE_USER -"/);
  assert.match(src, /^ReadWritePaths=\$\{SUP_DIR\} -\$\{RUN_SUP_DIR\}$/m);
  assert.ok(!/^RuntimeDirectory/m.test(src), 'keine RuntimeDirectory-Zeile in der Unit');
  assert.equal(/RUN_DIR="\$\{DVHUB_SUPPORT_RUN_DIR:-([^}]+)\}"/.exec(fs.readFileSync(SCRIPT, 'utf8'))[1], SUPPORT_RUN_DIR_DEFAULT);
});
test('support-provision.sh: scheitert das Anlegen, läuft die Einrichtung trotzdem durch', { skip: process.getuid?.() === 0 ? 'als root ließe sich /run anlegen' : (!fs.existsSync('/run') ? 'ohne /run' : false) }, () => {
  const b = box();
  try {
    const src = fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8');
    const copy = src.replace('"${EUID}" -ne 0', '0 -ne 0').replaceAll('/etc/systemd/system', path.join(b.dir, 'kein-systemd'))
      .replaceAll('/etc/tmpfiles.d', path.join(b.dir, 'kein-tmpfiles'));
    const f = path.join(b.dir, 'p.sh'); fs.writeFileSync(f, copy);
    if (!fs.existsSync(path.join(b.dir, 'dvhub'))) fs.symlinkSync(path.join(ROOT, 'dvhub'), path.join(b.dir, 'dvhub'));
    const r = spawnSync('bash', [f], { encoding: 'utf8', timeout: 30_000,
      env: { ...b.env(false), SERVICE_USER: 'x', DATA_DIR: b.data, CONFIG_PATH: path.join(b.conf, 'config.json'), SUPPORT_LOCAL_USER: '0', INSTALL_DIR: b.dir } });
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stderr, /\/run\/dvhub-support nicht angelegt/);
  } finally { b.done(); }
});

// Codex bfbbfda2 (P2): der Code im Fehlertext der Box geht im Status und im Fehlerprotokoll nicht verloren.
test('Fehlertext mit Speicher-Code: Status und Fehlerprotokoll behalten den Code', async () => {
  const { classifyTunnelError, tunnelLogCode } = await import('../services/support-tunnel-codes.js');
  assert.equal(classifyTunnelError('request write failed: disk_full'), 'disk_full');
  assert.equal(classifyTunnelError('request write failed: runtime_full'), 'runtime_full');
  assert.equal(tunnelLogCode({ error: 'request write failed: runtime_full' }), 'runtime_full');
  assert.equal(classifyTunnelError('connect_to 127.0.0.1 port 47822: failed.'), 'local_web_unreachable', 'bisherige Erkennung bleibt');
  assert.equal(classifyTunnelError('irgendwas: unknown_code'), 'unknown');
  const b = box();
  try {
    const run = runDirFor(b);
    const fsx = { ...fs, writeFileSync: (p, d, o) => { if (String(p).startsWith(run)) throw Object.assign(new Error('ENOSPC'), { code: 'ENOSPC' }); return fs.writeFileSync(p, d, o); } };
    const { tun } = unitTunnel(b, run, { fsImpl: fsx });
    await tun.open({ ttlMin: 30 });
    assert.equal(classifyTunnelError(tun.status().lastError), 'runtime_full');
  } finally { b.done(); }
});
