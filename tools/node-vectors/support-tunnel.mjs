// Golden-Vektoren für P16 Support-Tunnel aus Node @84694cce (services/support-tunnel.js, support-tunnel-codes.js):
// reine Helfer und Abläufe im Prozess-Modus mit gestelltem spawn/Uhr/Zeitgeber, echtem Dateisystem in einem
// Wegwerf-Ordner. Nichts wird gestartet, kein Netz. Nur Attrappen-Schlüssel.
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/support-tunnel.mjs > crates/dvhub-ops/testdata/support-tunnel-vectors.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { EventEmitter } from 'node:events';
import { pathToFileURL } from 'node:url';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const T = await imp('services/support-tunnel.js');
const C = await imp('services/support-tunnel-codes.js');

// Attrappe: 32 Byte Nullen als ed25519-Schlüssel (öffentlich, ohne Gegenstück).
const PUB_B64 = Buffer.concat([Buffer.from([0, 0, 0, 11]), Buffer.from('ssh-ed25519'), Buffer.from([0, 0, 0, 32]), Buffer.alloc(32, 7)]).toString('base64');
const PUB = `ssh-ed25519 ${PUB_B64} attrappe@box`;

const pure = {
  validateRelayPorts: [
    { shellPort: 49001, webPort: 49002 }, { shellPort: '49001', webPort: '49002' }, { shellPort: 48999, webPort: 49002 },
    { shellPort: 49001, webPort: 50000 }, { shellPort: 49001, webPort: 49001 }, { shellPort: 49001.5, webPort: 49002 }, null, {},
  ].map((i) => ({ in: i, out: T.validateRelayPorts(i) })),
  normalizePublicKey: [PUB, `  ${PUB}\n`, `${PUB}\n${PUB}`, 'ssh-dss AAAA', 'ssh-ed25519', 'ssh-ed25519 AAA$', `ssh-rsa ${'A'.repeat(2001)}`, `ecdsa-sha2-nistp256\t${PUB_B64}`, '', null]
    .map((i) => ({ in: i, out: T.normalizePublicKey(i) })),
  sshKeyFingerprint: [PUB, 'ssh-ed25519', 'ssh-ed25519 !!!!', `x ${PUB_B64}=`, '  a  QUJD  ', ''].map((i) => ({ in: i, out: T.sshKeyFingerprint(i) })),
  clampTtlMin: [[30], [1], [4.4], [4.6], [1000], [0, 30], [-1, 0], ['45'], [null], [undefined, 15], ['x', 'y'], [240.5]]
    .map((a) => ({ in: a, out: T.clampTtlMin(...a) })),
  supportWebPort: [{}, { DVHUB_SUPPORT_WEB_PORT: '48000' }, { DVHUB_SUPPORT_WEB_PORT: '0' }, { DVHUB_SUPPORT_WEB_PORT: '65536' }, { DVHUB_SUPPORT_WEB_PORT: 'x' }, { DVHUB_SUPPORT_WEB_PORT: '1.5' }]
    .map((e) => ({ in: e, out: T.supportWebPort(e) })),
  buildTunnelArgs: [
    [{ host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', shellPort: 49001, webPort: 49002, keyPath: '/d/support/relay_id_ed25519', knownHostsPath: '/d/support/known_hosts', localShellPort: 22, localWebPort: 47822 }, 'autossh'],
    [{ host: 'h', port: '22', user: 'u', shellPort: '49001', webPort: 49002, keyPath: '/k' }, 'ssh'],
    [{ host: '', port: 0, user: 5, shellPort: -1, webPort: 1.5 }, 'ssh'],
  ].map(([o, b]) => { try { return { in: o, binary: b, out: T.buildTunnelArgs(o, { binary: b }) }; } catch (e) { return { in: o, binary: b, error: e.message }; } }),
  classifyTunnelError: [
    '', null, 'disk_full', 'write failed: ENOSPC', 'Host key verification failed.', 'Permission denied (publickey).',
    'Error: remote port forwarding failed for listen port 49001', 'ssh: Could not resolve hostname x: Name', 'ssh: connect to host a port 22: Connection refused',
    'connect_to 127.0.0.1 port 47822: failed.', 'connect_to 127.0.0.1 port 22: failed.', 'connect_to 127.0.0.1 port 8080: failed.',
    'request write failed: runtime_full', 'x: unknown', 'ENOSPC Host key verification failed', 'irgendwas',
  ].map((t) => ({ in: t, out: C.classifyTunnelError(t) })),
  portalTunnelResult: [
    { ok: true, status: { open: true, expiresAt: 123 } }, { ok: true, alreadyOpen: true, refreshed: true, status: { open: true, expiresAt: 0 } },
    { ok: false, error: 'not_provisioned', detail: 'appliance-id fehlt — Box ist nicht beim Relay registriert.' },
    { ok: false, error: 'spawn_failed', detail: 'disk_full' }, { ok: false, error: 'boom' }, { ok: true, portsSaved: false, detail: 'relay_changed' },
    { ok: true, alreadyClosed: true, status: { open: false, expiresAt: 5 } }, null, [1], 'x', { ok: 'true' },
  ].map((v) => ({ in: v, out: C.portalTunnelResult(v) })),
  tunnelLogCode: [{ error: 'not_provisioned: appliance-id missing' }, { error: 'systemctl start failed: x' }, { error: 'request write failed: disk_full' }, {}, null, { error: 'unknown: y' }]
    .map((v) => ({ in: v, out: C.tunnelLogCode(v) })),
};

// ── Abläufe ───────────────────────────────────────────────────────────────────────────────────────────────────────
const BIN_EXISTS = new Set(['/usr/bin/autossh', '/usr/bin/ssh']);
const TCP = 'sl local rem st\n0: 00000000:0016 00000000:0000 0A x\n';

function harness({ provisioned = true, cfg = {}, bins = BIN_EXISTS, tcp = TCP } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'p16-tun-'));
  const sup = path.join(dir, 'support');
  if (provisioned) {
    fs.mkdirSync(sup, { recursive: true });
    fs.writeFileSync(path.join(dir, 'appliance-id'), 'Box-0001\n');
    fs.writeFileSync(path.join(sup, 'relay_id_ed25519'), 'ATTRAPPE\n', { mode: 0o600 });
    fs.writeFileSync(path.join(sup, 'relay_id_ed25519.pub'), PUB + '\n');
    fs.writeFileSync(path.join(sup, 'relay.json'), JSON.stringify({ host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', shellPort: 49001, webPort: 49002 }));
  }
  const log = [];
  const notes = [];
  const spawns = [];
  const timers = [];
  let t = 1796726400000;
  const fakeFs = new Proxy(fs, {
    get(target, prop) {
      if (prop === 'existsSync') return (p) => (String(p).startsWith('/usr/') || String(p).startsWith('/bin/') ? bins.has(p) : target.existsSync(p));
      if (prop === 'readFileSync') return (p, ...a) => (String(p).startsWith('/proc/net/tcp') ? (tcp == null ? (() => { throw new Error('ENOENT'); })() : (p.endsWith('6') ? 'sl\n' : tcp)) : target.readFileSync(p, ...a));
      const v = target[prop];
      return typeof v === 'function' ? v.bind(target) : v;
    },
  });
  const ctx = {
    pushLog: (event, details, actor) => log.push({ event, details, actor: actor ?? null }),
    getCfg: () => cfg,
    getDataDir: () => dir,
    notifyDirect: (m) => { notes.push(m); return Promise.resolve(1); },
  };
  let child = null;
  const tun = T.createSupportTunnel(ctx, {
    fs: fakeFs,
    now: () => t,
    setTimeout: (fn, ms) => { const h = { fn, ms, cleared: false }; timers.push(h); return h; },
    clearTimeout: (h) => { if (h) h.cleared = true; },
    spawn: (bin, args) => { const c = new EventEmitter(); c.pid = 4242; c.stderr = new EventEmitter(); c.kill = (sig) => spawns.push({ kill: sig }); spawns.push({ bin, args }); child = c; return c; },
    inContainer: false,
    unitMode: () => false,
    runDir: null,
    bootId: () => 'boot-1',
    isAlive: () => false,
    isUpdateInProgress: () => false,
  });
  const scrub = (v) => JSON.parse(JSON.stringify(v ?? null, (k, x) => (k === 'uiToken' && typeof x === 'string' ? `<${x.length}>` : x)).replaceAll(dir, '<DATA>'));
  const fire = () => { const h = timers.filter((x) => !x.cleared).pop(); if (h) { h.cleared = true; t += h.ms; h.fn(); } return h ? h.ms : null; };
  const out = { steps: [] };
  const step = (name, v) => out.steps.push({ name, out: scrub(v) });
  return {
    tun, step, dir, fire,
    advance: (ms) => { t += ms; },
    child: () => child,
    done: () => {
      out.log = scrub(log);
      out.notes = scrub(notes);
      out.spawns = scrub(spawns);
      const actions = path.join(sup, 'actions.json');
      out.actionsFile = fs.existsSync(actions) ? scrub(JSON.parse(fs.readFileSync(actions, 'utf8'))) : null;
      out.relayFile = fs.existsSync(path.join(sup, 'relay.json')) ? fs.readFileSync(path.join(sup, 'relay.json'), 'utf8') : null;
      fs.rmSync(dir, { recursive: true, force: true });
      return out;
    },
  };
}

const ACTOR = { actor_ip: '192.168.1.10', actor_ua: 'UA', actor_session: null };
const flows = {};

{ // Nicht eingerichtet
  const h = harness({ provisioned: false, bins: new Set() , tcp: null });
  h.step('status', h.tun.status());
  h.step('open', h.tun.open({ ttlMin: 30 }, ACTOR));
  h.step('close', h.tun.close(ACTOR));
  h.step('lite', h.tun.liteStatus());
  h.step('publicKey', h.tun.publicKey());
  flows.nicht_eingerichtet = h.done();
}
{ // Öffnen, Verlängern, Schließen
  const h = harness({ cfg: { support: { tunnel: { autoCloseMin: 30 } } } });
  h.step('status', h.tun.status());
  h.step('publicKey', h.tun.publicKey());
  h.step('open', h.tun.open({ ttlMin: 1000 }, ACTOR));
  h.advance(60_000);
  h.step('lite', h.tun.liteStatus());
  h.step('open_again', h.tun.open({}, { actor_ip: '10.0.0.2' }));
  h.step('stderr', (h.child().stderr.emit('data', Buffer.from('  Warning: Permanently added  \n')), h.tun.status().lastError));
  h.step('close', h.tun.close(ACTOR));
  h.step('close_again', h.tun.close(ACTOR));
  flows.oeffnen_schliessen = h.done();
}
{ // Ablauf: Auto-Schließen über den Zeitgeber
  const h = harness();
  h.step('open', h.tun.open({ ttlMin: 5 }, ACTOR));
  h.advance(4 * 60_000);
  h.step('lite_kurz', h.tun.liteStatus());
  h.step('fire', h.fire());
  h.step('status', h.tun.status());
  flows.auto_close = h.done();
}
{ // Unerwartetes Ende des Prozesses
  const h = harness({ bins: new Set(['/usr/bin/ssh']) });
  h.step('open', h.tun.open({ ttlMin: '20' }, ACTOR));
  h.child().stderr.emit('data', 'ssh: connect to host support.dvhub.de port 47821: Connection refused');
  h.child().emit('exit', 255, null);
  h.step('status', h.tun.status());
  flows.prozess_ende = h.done();
}
{ // Web-Port-Konflikt
  const h = harness({ cfg: { httpPort: 47822 } });
  h.step('open', h.tun.open({}, ACTOR));
  h.step('status', h.tun.status());
  flows.port_konflikt = h.done();
}
{ // Ports vom Portal, Nonce, Aktionen
  const h = harness({ provisioned: true });
  h.step('assign_bad', await h.tun.assignRelayPorts({ shellPort: 1, webPort: 2 }, ACTOR));
  h.step('assign', await h.tun.assignRelayPorts({ shellPort: 49011, webPort: '49012' }, ACTOR));
  h.step('assign_same', await h.tun.assignRelayPorts({ shellPort: 49011, webPort: 49012 }, ACTOR));
  const tok = h.tun.status().uiToken;
  h.step('tok_falsch', h.tun.consumeUiToken('x'.repeat(32)));
  h.step('tok_zahl', h.tun.consumeUiToken(5));
  h.step('tok_ok', h.tun.consumeUiToken(tok));
  h.step('tok_wieder', h.tun.consumeUiToken(tok));
  const tok2 = h.tun.status().uiToken;
  h.advance(10 * 60 * 1000 + 1);
  h.step('tok_abgelaufen', h.tun.consumeUiToken(tok2));
  h.step('open', h.tun.open({ ttlMin: 60 }, ACTOR));
  h.step('rec1', h.tun.recordAction({ method: 'POST', route: '/api/config', status: 200, keys: ['a', 'b'], changedPaths: ['p1', 'p2', 'p3', 'p4', 'p5', 'p6'], kind: 'config', label: 'Einstellungen' }));
  h.advance(1000);
  h.step('rec2', h.tun.recordAction({ method: 'POST', route: '/api/config', status: 200, keys: [], kind: 'config', label: 'Einstellungen' }));
  h.advance(61_000);
  h.step('rec3', h.tun.recordAction({ method: 'POST', route: '/api/config', status: 200, kind: 'config' }));
  h.step('rec4', h.tun.recordAction({ method: 'GET'.repeat(5), route: 'x'.repeat(200), status: 'abc', keys: ['k'.repeat(70)] }));
  h.step('recent', h.tun.recentActions());
  h.step('lite', h.tun.liteStatus());
  flows.ports_nonce_aktionen = h.done();
}
{ // Viele Aktionen: je Art höchstens 30
  const h = harness();
  for (let i = 0; i < 70; i += 1) h.tun.recordAction({ method: 'POST', route: `/r${i}`, status: 200, ...(i % 2 ? { kind: 'k', label: 'L' } : {}) });
  h.step('recent', h.tun.recentActions().map((a) => a.route));
  flows.aktionen_kappung = h.done();
}
{ // Shell-Zustand: lokaler Benutzer aus, sshd hört nicht, kein /proc
  const a = harness({ cfg: { support: { localUser: { enabled: false } } } });
  a.step('status', a.tun.status());
  flows.shell_aus = a.done();
  const b = harness({ tcp: 'sl\n0: 00000000:0050 00000000:0000 0A\n' });
  b.step('status', b.tun.status());
  flows.sshd_hoert_nicht = b.done();
  const c = harness({ tcp: null, cfg: { support: { relay: { host: 'eigen.example', port: '2200', shellPort: 49500, webPort: 49501 } } } });
  c.step('status', c.tun.status());
  flows.kein_proc_cfg_relay = c.done();
}

process.stdout.write(JSON.stringify({ node: '84694cce', pub: PUB, pure, flows }, null, 2) + '\n');
