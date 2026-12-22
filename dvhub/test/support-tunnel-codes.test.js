// test/support-tunnel-codes.test.js — ans Portal gehen nur feste Codes (M31a).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { TUNNEL_DETAIL_CODES, TUNNEL_ERROR_CODES, classifyTunnelError, portalTunnelResult, tunnelLogCode } from '../services/support-tunnel-codes.js';
import { buildSupportInfo, createInstallerPortalClient } from '../services/installer-portal-client.js';

const PORTAL = fs.readFileSync(path.resolve(import.meta.dirname, '..', '..', 'installer-portal', 'server.js'), 'utf8');
const list = (name) => [...new RegExp(`const ${name} = \\[([\\s\\S]*?)\\];`).exec(PORTAL)[1].matchAll(/'([a-z_]+)'/g)].map((m) => m[1]);
const SECRETS = ['/var/lib/dvhub/support/relay_id_ed25519', '10.11.12.13', 'GEHEIMER-SCHLUESSEL', 'support.dvhub.de'];
const NOISE = `ENOENT: open '${SECRETS[0]}' ${SECRETS.slice(1).join(' ')}`;
const clean = (v) => { for (const s of SECRETS) assert.ok(!JSON.stringify(v).includes(s), `${s} in ${JSON.stringify(v)}`); };

test('Box und Portal kennen dieselben Codes', () => {
  assert.deepEqual(list('TUNNEL_DETAIL_CODES'), [...TUNNEL_DETAIL_CODES]);
  assert.deepEqual(list('TUNNEL_ERROR_CODES'), [...TUNNEL_ERROR_CODES]);
});

test('freier Text wird nur bei genau einem sicheren Treffer zu einem Code', () => {
  for (const [text, code] of [
    ['connect_to 127.0.0.1 port 47822: failed.', 'local_web_unreachable'],
    ['connect_to 127.0.0.1 port 22: failed.', 'local_shell_unreachable'],
    ['connect_to 127.0.0.1 port 9999: failed.', 'unknown'],
    ['connect_to 127.0.0.1 port 47822: failed. | connect_to 127.0.0.1 port 47822: failed.', 'local_web_unreachable'],
    ['connect_to 127.0.0.1 port 47822: failed. | connect_to 127.0.0.1 port 22: failed.', 'unknown'],
    ['Host key verification failed.', 'host_key_failed'],
    ['x@y: Permission denied (publickey).', 'key_rejected'],
    ['Error: remote port forwarding failed for listen port 49004', 'port_rejected'],
    ['ssh: connect to host support.dvhub.de port 47821: Connection refused', 'relay_unreachable'],
    ['write: No space left on device', 'disk_full'],
    [NOISE, 'unknown'], ['', null], [null, null],
  ]) assert.equal(classifyTunnelError(text), code, String(text));
});

test('Antwort, Status und Fehlerprotokoll enthalten nie Pfade, Adressen oder Schlüssel', async () => {
  const result = portalTunnelResult({ ok: false, error: `spawn_failed ${NOISE}`, detail: NOISE, status: { open: false, relay: { host: SECRETS[3] }, lastError: NOISE, uiToken: SECRETS[2] } });
  assert.deepEqual(result, { ok: false, error: 'unknown', detail: 'unknown', open: false });
  assert.deepEqual(portalTunnelResult({ ok: true, alreadyOpen: true, status: { open: true, expiresAt: 5, relay: { host: SECRETS[3] } } }), { ok: true, alreadyOpen: true, open: true, expiresAt: 5 });
  const info = buildSupportInfo({ getCfg: () => ({}), supportTunnel: { status: () => ({ open: false, relay: {}, lastError: NOISE }) } });
  clean(info);
  assert.deepEqual([info.lastErrorCode, info.lastError], ['unknown', 'Grund unbekannt (Zeitpunkt unbekannt)']);
  assert.equal(tunnelLogCode({ error: 'not_provisioned: relay ports unassigned' }), 'not_provisioned');
  assert.equal(tunnelLogCode({ error: NOISE }), 'unknown');
});

function box(t, { assign, exec, cfg }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-codes-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  fs.writeFileSync(path.join(dir, 'appliance-id'), 'box-a');
  const seen = { results: null, errors: null, executed: 0 };
  const fetchImpl = async (url, o = {}) => {
    if (url.endsWith('/api/pair/claim')) return { status: 200, json: { ok: true, applianceToken: 'T', status: 'approved' } };
    if (url.endsWith('/api/poll')) {
      seen.errors = o.body.errors || seen.errors;
      return { status: 200, json: { ok: true, approved: true, commands: [{ id: 'c1', type: 'open_tunnel', args: { ttlMin: 30, shellPort: 49120, webPort: 49121 } }] } };
    }
    if (url.endsWith('/api/command-result')) seen.results = o.body.results;
    return { status: 200, json: { ok: true } };
  };
  const ctx = {
    getDataDir: () => dir, getCfg: () => cfg, pushLog: () => {},
    getCachedRuntimeStatusPayload: () => ({}), getAppVersion: () => ({ versionLabel: 'v0' }),
    licenseService: { pro: true, isProActive() { return this.pro; }, isSupportEligible() { return this.pro; }, getState: () => ({ status: 'active' }) },
    db: { query: async (q, p) => ({ rows: /max\(id\)/.test(q) ? [{ m: 2 }] : [1, 2].filter((id) => id > p[0]).map((id) => ({ id, ts_utc: '2026-11-21T10:00:00Z', severity: 'error', event_type: id === 1 ? 'support_tunnel_error' : 'other_error', payload: { error: id === 1 ? NOISE : 'bleibt' } })) }) },
    supportTunnel: { status: () => ({ open: false, relay: {} }), publicKey: () => null, assignRelayPorts: (p) => assign(p, ctx) },
  };
  const client = createInstallerPortalClient(ctx, { fetchImpl, execCommand: async () => { seen.executed += 1; return exec(); } });
  return { client, seen };
}
const config = () => ({ apiToken: 't'.repeat(20), httpPort: 8080, installerPortal: { enabled: true, allowTunnel: true } });

test('Poll: Tunnel-Antworten und Tunnel-Fehler nur als Code, andere Fehler unverändert', async (t) => {
  const { client, seen } = box(t, { cfg: config(), assign: async () => ({ ok: true }), exec: () => ({ status: 409, json: { ok: false, error: 'spawn_failed', detail: NOISE } }) });
  await client.claim({ portalUrl: 'https://portal.example.de', pairingCode: '123456' });
  await client.pollOnce(); await client.pollOnce();
  assert.equal(seen.executed >= 1, true);
  assert.deepEqual(seen.results[0].result, { ok: false, error: 'spawn_failed', detail: 'unknown' });
  clean([seen.results, seen.errors]);
  assert.deepEqual(seen.errors.map((e) => [e.type, e.msg]), [['support_tunnel_error', '{"error":"unknown"}'], ['other_error', '{"error":"bleibt"}']]);
});

for (const [what, error, revoke] of [
  ['Freigabe zurückgenommen', 'tunnel_not_permitted', (cfg) => { cfg.installerPortal.allowTunnel = false; }],
  ['Lizenz weg', 'license_required', (_cfg, ctx) => { ctx.licenseService.pro = false; }],
]) {
  test(`${what}, während die Ports auf die Sperre warten: der Tunnel wird nicht geöffnet`, async (t) => {
    const cfg = config();
    const { client, seen } = box(t, { cfg, exec: () => ({ status: 200, json: { ok: true } }),
      assign: async (_p, ctx) => { await new Promise((r) => setTimeout(r, 5)); revoke(cfg, ctx); return { ok: true }; } });
    await client.claim({ portalUrl: 'https://portal.example.de', pairingCode: '123456' });
    await client.pollOnce();
    assert.equal(seen.executed, 0);
    assert.deepEqual(seen.results[0].result, { ok: false, error });
  });
}
