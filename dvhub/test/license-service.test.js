// test/license-service.test.js — Unit tests for createLicenseService (Phase 17 Plan 02).
//
// Pattern source: test/smoke-phase05.test.js:784-822 (globalThis.fetch swap with try/finally).
// mockCtx factory mirrors test/family-api.test.js:13-128.
//
// Constraint (PROJECT.md): node:test + node:assert/strict ONLY. NO vitest.

import { withOutboundRequests } from './helpers/outbound-request-stub.js';
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';

import { createLicenseService } from '../services/license/index.js';

// --- Hardening B helpers: mint a Keygen-format ED25519_SIGN key with an ephemeral keypair ---
function rawPubHex(publicKey) {
  return publicKey.export({ format: 'der', type: 'spki' }).subarray(-32).toString('hex');
}
function mintSignedKey(privateKey, payloadObj) {
  const payloadB64url = Buffer.from(JSON.stringify(payloadObj), 'utf8').toString('base64url');
  const signingData = `key/${payloadB64url}`;
  const sig = crypto.sign(null, Buffer.from(signingData, 'utf8'), privateKey);
  return `${signingData}.${sig.toString('base64')}`;
}

// --- Hardening C helper: mint a Keygen-format offline machine file (node-lock) ---
function mintMachineFile(privateKey, fingerprint, expiry = null, licenseId = 'lic-1', metadata = null) {
  const license = { type: 'licenses', id: licenseId };
  if (metadata) license.attributes = { metadata };   // issuer-set tier metadata (maxKwp, kind)
  const dataset = {
    data: { type: 'machines', id: 'm1', attributes: { fingerprint, expiry } },
    included: [license],
    meta: { expiry }
  };
  const enc = Buffer.from(JSON.stringify(dataset), 'utf8').toString('base64');
  const sig = crypto.sign(null, Buffer.from(`machine/${enc}`, 'utf8'), privateKey).toString('base64');
  const inner = Buffer.from(JSON.stringify({ enc, sig, alg: 'base64+ed25519' }), 'utf8').toString('base64');
  const wrapped = inner.replace(/(.{64})/g, '$1\n');       // PEM-style line wrap → exercise whitespace stripping
  return `-----BEGIN MACHINE FILE-----\n${wrapped}\n-----END MACHINE FILE-----\n`;
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/**
 * Build an isolated mock-ctx with a per-test tmpdir so persist/reload tests
 * don't collide and so post-test 0600-mode checks have a clean file.
 */
function mockCtx(over = {}) {
  const appDir = fs.mkdtempSync(path.join(os.tmpdir(), 'license-test-'));
  const state = {};
  const logs = [];
  const cfg = {
    licensing: { keygenAccount: 'test1' },
    ...(over.cfg || {})
  };
  return {
    state,
    appDir,
    getCfg: () => cfg,
    pushLog: (type, data) => logs.push({ type, data }),
    securityHeaders: { 'X-Test': '1' },
    _logs: logs,
    _appDir: appDir
  };
}

/**
 * Build a Keygen validate-key response body for the given status/code combo.
 */
function makeKeygenResponse({ valid, code, attributes = {}, id = 'lic-1' }) {
  return {
    data: {
      id,
      type: 'licenses',
      attributes: {
        status: 'ACTIVE',
        expiry: null,
        scheme: 'ED25519_SIGN',
        metadata: {},
        ...attributes
      }
    },
    meta: {
      valid,
      code,
      detail: valid ? 'is valid' : 'is not valid',
      ts: '2026-05-20T00:00:00Z'
    }
  };
}

/**
 * Install a mock globalThis.fetch for the duration of the callback. Returns
 * a captured-args array (one entry per fetch call) so tests can assert on
 * URL / body / init.
 */
async function withMockFetch(impl, cb) {
  const real = globalThis.fetch;
  const calls = [];
  globalThis.fetch = async (url, init) => {
    calls.push({ url, init });
    return impl(url, init, calls.length);
  };
  try {
    await cb(calls);
  } finally {
    globalThis.fetch = real;
  }
}

// ---------------------------------------------------------------------------
// Tests — R-2/R-3/R-4 service surface (un-skipped from Plan 17-01 scaffold)
// ---------------------------------------------------------------------------

test('activate returns active on VALID response', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-XXXX-XXXX-XXXX-AAAA');
      assert.equal(r.ok, true);
      assert.equal(r.status, 'active');
      assert.equal(svc.getStatus(), 'active');
    }
  );
});

test('activate returns invalid on NOT_FOUND', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => ({
        data: null,
        meta: { valid: false, code: 'NOT_FOUND', detail: 'does not exist' }
      })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('BOGUS-KEY-1234');
      assert.equal(r.ok, false);
      assert.equal(r.status, 'invalid');
      assert.equal(svc.getStatus(), 'invalid');
    }
  );
});

test('activate maps SUSPENDED → suspended', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({
        valid: false, code: 'SUSPENDED',
        attributes: { status: 'SUSPENDED' }
      })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-SUSP-XXXX-XXXX-AAAA');
      assert.equal(r.status, 'suspended');
      assert.equal(svc.getStatus(), 'suspended');
    }
  );
});

test('activate maps EXPIRED → expired', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({
        valid: false, code: 'EXPIRED',
        attributes: { status: 'EXPIRED' }
      })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-EXPI-XXXX-XXXX-AAAA');
      assert.equal(r.status, 'expired');
      assert.equal(svc.getStatus(), 'expired');
    }
  );
});

test('activate maps BANNED → suspended (collapsed)', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({
        valid: false, code: 'BANNED',
        attributes: { status: 'BANNED' }
      })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-BANN-XXXX-XXXX-AAAA');
      // BANNED collapses to 'suspended' (no separate banned-state in the 5-status enum)
      assert.equal(r.status, 'suspended');
    }
  );
});

test('network failure leaves state unchanged (permissive)', async () => {
  await withMockFetch(
    async () => { throw new TypeError('fetch failed: ECONNREFUSED'); },
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      svc.setStatusForTest('active');                // simulate prior-active state
      svc.setLicenseKeyForTest('DVHB-PREVIOUS-XXXX-AAAA');
      const r = await svc.revalidateLicense();
      assert.equal(r.ok, false);
      assert.equal(r.error, 'server_error');
      assert.equal(svc.getStatus(), 'active');       // permissive — state unchanged
    }
  );
});

test('timeout fires AbortSignal then retries once after 2s', async () => {
  // First call throws TimeoutError; second call succeeds. The 2 s real sleep
  // in fetchKeygen is a 2_000 ms wall-clock wait — keep this test's timeout
  // generous (node --test default is 30 s — plenty).
  await withMockFetch(
    async (url, init, callNum) => {
      if (callNum === 1) {
        const err = new Error('The operation was aborted due to timeout');
        err.name = 'TimeoutError';
        throw err;
      }
      return {
        ok: true, status: 200,
        json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
      };
    },
    async (calls) => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-RETRY-XXXX-XXXX-AAAA');
      assert.equal(calls.length, 2, 'expected exactly 1 retry');
      assert.equal(r.status, 'active');
    }
  );
});

test('corrupt license_state.json falls back to fresh none state with log', async () => {
  const ctx = mockCtx();
  // Write garbage to the license_state.json before service init
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(licensePath, '{ this is not valid JSON', 'utf8');

  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none');
  const loadErrLogs = ctx._logs.filter(l => l.type === 'license_state_load_error');
  assert.equal(loadErrLogs.length, 1, 'expected one license_state_load_error log');
});

// --- Hardening A (2026-06-22): key-less `status:active` must never unlock Pro ---

test('Hardening A: loadStateFromDisk rejects status:active without a license_key', async () => {
  const ctx = mockCtx();
  // The trivial bypass attempt: a hand-written active state with no key.
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(licensePath, JSON.stringify({ status: 'active' }), 'utf8');

  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none', 'key-less active must be downgraded to none');
  assert.ok(
    ctx._logs.some(l => l.type === 'license_state_active_without_key_rejected'),
    'rejection must be logged'
  );
});

test('Hardening A: loadStateFromDisk keeps active when a key is present (prod-safety)', async () => {
  const ctx = mockCtx();
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(
    licensePath,
    JSON.stringify({ status: 'active', license_key: 'DVHB-REAL-XXXX-AAAA', license_id: 'lic-1' }),
    'utf8'
  );

  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active', 'active WITH key must survive load (mirrors prod)');
});

test('Hardening A: revalidateLicense resets a key-less active status to none', async () => {
  const ctx = mockCtx();
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  // Simulate a tampered in-memory state: active but no key persisted.
  svc.setStatusForTest('active');
  const r = await svc.revalidateLicense();
  assert.equal(r.ok, false);
  assert.equal(r.error, 'no_license_active');
  assert.equal(svc.getStatus(), 'none', 'key-less active must be forced to none by the poller');
  assert.ok(
    ctx._logs.some(l => l.type === 'license_revalidate_no_key_reset'),
    'reset must be logged'
  );
});

// --- Hardening B (2026-06-22): offline Ed25519 signature verification of signed keys ---

test('Hardening B: loadStateFromDisk keeps active for a validly-signed Keygen key', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  const signedKey = mintSignedKey(privateKey, { license: 'x', policy: 'p' });
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(
    licensePath,
    JSON.stringify({ status: 'active', license_key: signedKey, license_id: 'lic-1' }),
    'utf8'
  );
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active', 'a validly-signed key must stay active');
});

test('Hardening B: loadStateFromDisk rejects a tampered signed key', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  const signedKey = mintSignedKey(privateKey, { license: 'x' });
  const sig = signedKey.slice(signedKey.lastIndexOf('.') + 1);
  const forged = `key/${Buffer.from(JSON.stringify({ license: 'HACKED' }), 'utf8').toString('base64url')}.${sig}`;
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(
    licensePath,
    JSON.stringify({ status: 'active', license_key: forged, license_id: 'lic-1' }),
    'utf8'
  );
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none', 'a tampered signed key must be rejected');
  assert.ok(
    ctx._logs.some(l => l.type === 'license_state_signature_invalid'),
    'signature rejection must be logged'
  );
});

test('Hardening B: non-signed (legacy/test) keys bypass signature check (stay Stufe-A)', () => {
  const ctx = mockCtx();
  ctx.accountPublicKey = '2b8cc3310c0958f58bf9b9d3a52cb868f8f2c2260a679b5ebf4b41ed9038c5c3';
  const licensePath = path.join(ctx._appDir, 'license_state.json');
  fs.writeFileSync(
    licensePath,
    JSON.stringify({ status: 'active', license_key: 'DVHB-LEGACY-XXXX-AAAA', license_id: 'lic-1' }),
    'utf8'
  );
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active', 'non key/-prefixed keys are not signature-checked');
});

// --- Hardening C (2026-06-22): offline node-lock — machine file ⇔ appliance-id ---

const NODELOCK_CFG = { cfg: { licensing: { keygenAccount: 'test1', nodeLock: true } } };

function writeNodeLockState(appDir, { signedKey, machineFile }) {
  fs.writeFileSync(
    path.join(appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: signedKey, license_id: 'lic-1', machine_file: machineFile }),
    'utf8'
  );
}

test('Hardening C: node-lock keeps active when machine-file fingerprint == appliance-id', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(NODELOCK_CFG);
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  writeNodeLockState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: 'x' }),
    machineFile: mintMachineFile(privateKey, applianceId)
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active', 'matching fingerprint must stay active');
  assert.equal(svc.getState().machine_file, null, 'machine_file must never leak via getState()');
});

test('Hardening C: node-lock rejects when machine-file fingerprint != appliance-id', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(NODELOCK_CFG);
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-this\n', 'utf8');
  writeNodeLockState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: 'x' }),
    machineFile: mintMachineFile(privateKey, 'box-other')      // bound to a DIFFERENT box
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none', 'a foreign-bound machine file must be rejected');
  assert.ok(
    ctx._logs.some(l => l.type === 'license_node_lock_fingerprint_mismatch'),
    'fingerprint mismatch must be logged'
  );
});

test('Hardening C: node-lock rejects when appliance-id is missing on this host', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(NODELOCK_CFG);
  ctx.accountPublicKey = rawPubHex(publicKey);
  // No appliance-id file written.
  writeNodeLockState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: 'x' }),
    machineFile: mintMachineFile(privateKey, 'box-anything')
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none', 'cannot bind without a local appliance-id');
  assert.ok(ctx._logs.some(l => l.type === 'license_node_lock_no_appliance_id'));
});

test('Hardening C: node-lock rejects a machine file signed by the wrong key', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const other = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(NODELOCK_CFG);
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-this';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  writeNodeLockState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: 'x' }),       // license key is genuine (B passes)
    machineFile: mintMachineFile(other.privateKey, applianceId)   // machine file is forged
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none', 'a forged machine file must be rejected');
  assert.ok(ctx._logs.some(l => l.type === 'license_machine_file_invalid'));
});

test('Hardening C / Strix L-0005: auch mit node-lock OFF gibt ein fremdes Machine-File kein Pro (Schlüssel bleibt)', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();                                          // nodeLock defaults OFF
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-this\n', 'utf8');
  writeNodeLockState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: 'x' }),
    machineFile: mintMachineFile(privateKey, 'box-other')         // would mismatch IF enforced
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  // Bis 30.10. galt das File ab Werk als „inert“ — ein kopierter Zustand gab auf
  // jeder Box Pro (Strix L-0005). Jetzt: Status + Schlüssel bleiben, Pro aus.
  assert.equal(svc.getStatus(), 'active', 'Schlüssel und Status bleiben erhalten');
  assert.equal(svc.isProActive(), false, 'kein Pro mit dem Machine-File einer anderen Box');
  // 1.0.10: „von anderer Box übernommen“ statt „an andere Box verloren“ (Vorfall 04./05.11.2026).
  assert.equal(svc.getState().binding.block, 'adopted_from_other_box');
});

test('Hardening C: node-lock ON with NO machine file is grandfathered (floating stays active)', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(NODELOCK_CFG);
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-this\n', 'utf8');
  fs.writeFileSync(
    path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: mintSignedKey(privateKey, { license: 'x' }), license_id: 'lic-1' }),
    'utf8'
  );
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active', 'a legacy floating licence (no machine file) is not enforced');
});

test('persist + reload roundtrip preserves status', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async () => {
      const ctx = mockCtx();
      const svc1 = createLicenseService(ctx);
      svc1.loadStateFromDisk();
      await svc1.activateLicense('DVHB-ROUND-TRIP-XXXX-AAAA');
      assert.equal(svc1.getStatus(), 'active');

      // Tear down and re-instantiate against the same disk file
      const ctx2 = {
        ...ctx,
        state: {},
        _logs: [],
        pushLog: (type, data) => ctx2._logs.push({ type, data })
      };
      const svc2 = createLicenseService(ctx2);
      svc2.loadStateFromDisk();
      assert.equal(svc2.getStatus(), 'active', 'status should survive reload');
      assert.equal(svc2.getState().key_fingerprint, 'AAAA');
    }
  );
});

test('whitespace-padded key activates as trimmed key', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async (calls) => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('  DVHB-XXXX-XXXX-XXXX-AAAA  \n');
      assert.equal(r.status, 'active');
      // Assert the request body contains the trimmed key (no surrounding whitespace)
      assert.equal(calls.length, 1);
      const body = JSON.parse(calls[0].init.body);
      assert.equal(body.meta.key, 'DVHB-XXXX-XXXX-XXXX-AAAA',
        'request body must carry trimmed key');
    }
  );
});

test('empty key returns ok:false error:empty_key without fetching', async () => {
  await withMockFetch(
    async () => { throw new Error('fetch must not be called'); },
    async (calls) => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('   \t\n  ');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'empty_key');
      assert.equal(calls.length, 0, 'fetch must not be invoked for empty key');
    }
  );
});

test('missing keygenAccount returns ok:false error:keygen_account_not_configured', async () => {
  const prevEnv = process.env.KEYGEN_ACCOUNT;
  delete process.env.KEYGEN_ACCOUNT;
  await withMockFetch(
    async () => { throw new Error('fetch must not be called'); },
    async (calls) => {
      const ctx = mockCtx({ cfg: { licensing: { keygenAccount: '' } } });
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const r = await svc.activateLicense('DVHB-NOCFG-XXXX-XXXX-AAAA');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'keygen_account_not_configured');
      assert.equal(calls.length, 0, 'fetch must not run when account-slug is missing');
    }
  );
  if (prevEnv !== undefined) process.env.KEYGEN_ACCOUNT = prevEnv;
});

test('floating mode — no scope.machine sent in request body', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async (calls) => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      await svc.activateLicense('DVHB-FLOAT-XXXX-XXXX-AAAA');
      assert.equal(calls.length, 1);
      const body = JSON.parse(calls[0].init.body);
      // Floating: no scope, no machine fingerprint sent
      assert.equal(body.meta?.scope, undefined, 'meta.scope must be absent');
      assert.equal(body.meta?.machine, undefined, 'meta.machine must be absent');
    }
  );
});

test('active → SUSPENDED transition triggers operator notification', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({
        valid: false, code: 'SUSPENDED',
        attributes: { status: 'SUSPENDED' }
      })
    }),
    async () => {
      // Use a fake config that pretends ntfy is enabled — the ntfy factory's
      // notify() will be invoked. We stub fetch which both the license-service
      // AND the ntfy provider call — both go through globalThis.fetch.
      //
      // Track ntfy POSTs separately so we can assert the provider was reached.
      const ntfyCalls = [];
      const realFetch = globalThis.fetch;
      globalThis.fetch = async (url, init) => {
        if (typeof url === 'string' && url.includes('license.dvhub.de')) {
          return {
            ok: true, status: 200,
            json: async () => makeKeygenResponse({
              valid: false, code: 'SUSPENDED',
              attributes: { status: 'SUSPENDED' }
            })
          };
        }
        // Treat anything else as the ntfy provider call
        ntfyCalls.push({ url, init });
        return { ok: true, status: 200, json: async () => ({}) };
      };

      // Der ntfy-Versand selbst läuft seit der Gesamtprüfung 1.0.9 über
      // http(s).request mit geprüfter Namensauflösung — dort abfangen.
      try { await withOutboundRequests(async (reqs) => {
        const ctx = mockCtx({
          cfg: {
            licensing: { keygenAccount: 'test1' },
            notifications: {
              providers: {
                ntfy: { enabled: true, topicUrl: 'https://ntfy.example.com/dvhub-test' }
              }
            }
          }
        });
        const svc = createLicenseService(ctx);
        svc.loadStateFromDisk();
        // Simulate prior-active state with a persisted plaintext key
        svc.setStatusForTest('active');
        svc.setLicenseKeyForTest('DVHB-WASACT-XXXX-XXXX-AAAA');

        const r = await svc.revalidateLicense();
        assert.equal(r.status, 'suspended');

        // Allow the fire-and-forget notify path to flush
        await new Promise(resolve => setImmediate(resolve));
        ntfyCalls.push(...reqs);

        assert.ok(ntfyCalls.length >= 1, 'ntfy provider must be called on active->suspended');
        assert.match(ntfyCalls[0].url, /ntfy\.example\.com/);
      }); } finally {
        globalThis.fetch = realFetch;
      }
    }
  );
});

// ---------------------------------------------------------------------------
// Tests — additional Plan-17-02 guarantees (security + persistence shape)
// ---------------------------------------------------------------------------

test('getState() never returns plaintext license_key', async () => {
  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      const FULL_KEY = 'DVHB-FULL-PLAINTEXT-XXXX-AAAA';
      await svc.activateLicense(FULL_KEY);
      const exported = svc.getState();
      assert.equal(exported.license_key, null,
        'getState() must redact license_key to null');
      assert.equal(exported.key_fingerprint, 'AAAA',
        'fingerprint (last-4) is the only UI surface for the key');
      // Internal state still holds the full key for re-validate
      assert.equal(ctx.state.license.license_key, FULL_KEY);
    }
  );
});

test('persisted file has mode 0600', async () => {
  if (process.platform === 'win32') return; // POSIX-only mode-bit semantics

  await withMockFetch(
    async () => ({
      ok: true, status: 200,
      json: async () => makeKeygenResponse({ valid: true, code: 'VALID' })
    }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      svc.loadStateFromDisk();
      await svc.activateLicense('DVHB-MODE-XXXX-XXXX-AAAA');
      const licensePath = path.join(ctx._appDir, 'license_state.json');
      const stat = fs.statSync(licensePath);
      const perms = stat.mode & 0o777;
      assert.equal(perms, 0o600,
        `expected mode 0600, got 0${perms.toString(8)}`);
    }
  );
});

// --- Stufe C (2026-06-23): activateNodeLock — Server-Proxy activation flow ---
// The proxy mints the signed machine file; the appliance verifies it OFFLINE
// and only persists a file whose bound fingerprint == its own appliance-id.
// Strix L-0006: die Proxy-Adresse kommt nicht mehr aus der Config (fest
// webhook.dvhub.de); Tests setzen sie über ctx.activationProxyUrl.
const PROXY_CFG = {};

test('activateNodeLock: proxy machine file (fp==appliance-id) verifies offline + persists', async () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(PROXY_CFG);
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-alpha';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  const svc = createLicenseService(ctx);

  const machineFile = mintMachineFile(privateKey, applianceId);
  await withMockFetch(
    () => ({ ok: true, status: 200, json: async () => ({ ok: true, machineFile, machineId: 'mach-xyz' }) }),
    async (calls) => {
      const r = await svc.activateNodeLock('key/customer-key');
      assert.equal(r.ok, true);
      assert.equal(r.fingerprint, applianceId);
      assert.equal(r.machineId, 'mach-xyz');
      // Request hit the proxy with {licenseKey, applianceId}.
      assert.equal(calls[0].url, 'https://proxy.test/activate');
      const sent = JSON.parse(calls[0].init.body);
      assert.equal(sent.licenseKey, 'key/customer-key');
      assert.equal(sent.applianceId, applianceId);
      // Persisted, but NEVER leaked via getState().
      assert.equal(ctx.state.license.machine_file, machineFile);
      assert.equal(ctx.state.license.machine_id, 'mach-xyz');
      assert.equal(svc.getState().machine_file, null);
      assert.ok(ctx._logs.some(l => l.type === 'license_nodelock_bound'));
    }
  );
});

test('activateNodeLock: rejects a machine file bound to a DIFFERENT box (no persist)', async () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(PROXY_CFG);
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-this\n', 'utf8');
  const svc = createLicenseService(ctx);

  const machineFile = mintMachineFile(privateKey, 'box-other');  // bound elsewhere
  await withMockFetch(
    () => ({ ok: true, status: 200, json: async () => ({ ok: true, machineFile }) }),
    async () => {
      const r = await svc.activateNodeLock('key/customer-key');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'fingerprint_mismatch');
      assert.equal(ctx.state.license.machine_file, null, 'must not persist a foreign-bound file');
      assert.ok(ctx._logs.some(l => l.type === 'license_nodelock_fingerprint_mismatch'));
    }
  );
});

test('activateNodeLock: rejects a machine file forged with the wrong key (no persist)', async () => {
  const { publicKey } = crypto.generateKeyPairSync('ed25519');
  const forger = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(PROXY_CFG);
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-alpha';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  const svc = createLicenseService(ctx);

  const machineFile = mintMachineFile(forger.privateKey, applianceId);  // signed by wrong key
  await withMockFetch(
    () => ({ ok: true, status: 200, json: async () => ({ ok: true, machineFile }) }),
    async () => {
      const r = await svc.activateNodeLock('key/customer-key');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'machine_file_invalid');
      assert.equal(ctx.state.license.machine_file, null);
      assert.ok(ctx._logs.some(l => l.type === 'license_nodelock_verify_failed'));
    }
  );
});

test('activateNodeLock: surfaces 409 machine_slot_taken with boundFingerprint (no persist)', async () => {
  const { publicKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(PROXY_CFG);
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-this\n', 'utf8');
  const svc = createLicenseService(ctx);

  await withMockFetch(
    () => ({ ok: false, status: 409, json: async () => ({ ok: false, code: 'machine_slot_taken', boundFingerprint: 'box-other' }) }),
    async () => {
      const r = await svc.activateNodeLock('key/customer-key');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'machine_slot_taken');
      assert.equal(r.status, 409);
      assert.equal(r.boundFingerprint, 'box-other');
      assert.equal(ctx.state.license.machine_file, null);
    }
  );
});

test('activateNodeLock: no appliance-id on this host → no_appliance_id without fetching', async () => {
  const { publicKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx(PROXY_CFG);
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  // No appliance-id file written.
  const svc = createLicenseService(ctx);
  let fetched = false;
  await withMockFetch(
    () => { fetched = true; return { ok: true, status: 200, json: async () => ({}) }; },
    async () => {
      const r = await svc.activateNodeLock('key/customer-key');
      assert.equal(r.ok, false);
      assert.equal(r.error, 'no_appliance_id');
      assert.equal(fetched, false, 'must not contact the proxy without a local appliance-id');
    }
  );
});

// --- Hardening (2026-06-23): trusted-time high-water mark (Codex #4) ---
// Offline grace must not be rewindable by clock-rollback. The monotone
// high-water is taken from Keygen's meta.ts on every validate response.
function makeKeygenResponseTs(ts, over = {}) {
  return { ...makeKeygenResponse({ valid: true, code: 'VALID', ...over }), meta: { valid: true, code: 'VALID', ts } };
}

test('trusted-time: validate response records server meta.ts as the high-water', async () => {
  await withMockFetch(
    () => ({ ok: true, status: 200, json: async () => makeKeygenResponse({ valid: true, code: 'VALID' }) }),
    async () => {
      const ctx = mockCtx();
      const svc = createLicenseService(ctx);
      await svc.activateLicense('DVHB-TT-XXXX-XXXX-AAAA');
      // makeKeygenResponse sets meta.ts = '2026-05-20T00:00:00Z'.
      assert.equal(svc.getState().last_server_ts, '2026-05-20T00:00:00.000Z');
    }
  );
});

test('trusted-time: high-water is monotone — an older server ts is ignored', async () => {
  const ctx = mockCtx();
  const svc = createLicenseService(ctx);
  let n = 0;
  await withMockFetch(
    () => { n += 1; return { ok: true, status: 200, json: async () => makeKeygenResponseTs(n === 1 ? '2026-05-20T00:00:00Z' : '2026-01-01T00:00:00Z') }; },
    async () => {
      await svc.activateLicense('K1');         // high ts
      await svc.activateLicense('K2');         // earlier ts — must NOT lower the high-water
      assert.equal(svc.getState().last_server_ts, '2026-05-20T00:00:00.000Z');
    }
  );
});

test('trusted-time: trustedNowMs() floors at the high-water (rollback-resistant)', async () => {
  const ctx = mockCtx();
  const svc = createLicenseService(ctx);
  const future = '2999-01-01T00:00:00Z';
  await withMockFetch(
    () => ({ ok: true, status: 200, json: async () => makeKeygenResponseTs(future) }),
    async () => {
      await svc.activateLicense('K1');
      assert.ok(svc.trustedNowMs() >= Date.parse(future),
        'trusted now must never predate the server high-water');
    }
  );
});

test('trusted-time: loadStateFromDisk logs rollback when local clock is far behind high-water', () => {
  const ctx = mockCtx();
  fs.writeFileSync(
    path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: 'LEGACY-KEY', last_server_ts: '2999-01-01T00:00:00Z' }),
    'utf8'
  );
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.ok(ctx._logs.some(l => l.type === 'license_clock_rollback_detected'),
    'a far-future high-water vs local now must be flagged');
});

// --- Hardening (2026-06-23): offline grace states from SIGNED expiry (Codex #5) ---
const DAY = 24 * 60 * 60 * 1000;
function loadNodeLocked({ expiry, lastServerTs = null }) {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();                                   // nodeLock OFF — grace is independent
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-grace';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  const machineFile = mintMachineFile(privateKey, applianceId, expiry);
  // Signierter Schlüssel (wie im Feld): ein unsignierter gälte seit Strix L-0001
  // ohne frische Online-Prüfung nicht mehr — das ist hier nicht das Thema.
  const signedKey = mintSignedKey(privateKey, { license: { id: 'lic-1' } });
  const rec = { status: 'active', license_key: signedKey, license_id: 'lic-1', machine_file: machineFile };
  if (lastServerTs) rec.last_server_ts = lastServerTs;
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'), JSON.stringify(rec), 'utf8');
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  return { svc, ctx };
}
const denyRes = () => ({ _code: 0, writeHead(c) { this._code = c; }, end() {} });

test('grace: node-locked with a FUTURE signed expiry → active', () => {
  const { svc } = loadNodeLocked({ expiry: new Date(Date.now() + 365 * DAY).toISOString() });
  assert.equal(svc.effectiveStatus(), 'active');
  assert.equal(svc.requirePro({}, denyRes(), 'family-dashboard'), true);
});

test('grace: signed expiry just passed (within 14d) → grace, Pro still allowed', () => {
  const { svc } = loadNodeLocked({ expiry: new Date(Date.now() - 1 * DAY).toISOString() });
  assert.equal(svc.effectiveStatus(), 'grace');
  assert.equal(svc.requirePro({}, denyRes(), 'family-dashboard'), true);
  assert.ok(svc.getState().grace_until, 'grace_until set for the UI countdown');
});

test('grace: signed expiry + 14d passed → effectiveStatus expired_offline (diagnostic; enforcement deferred)', () => {
  const { svc } = loadNodeLocked({ expiry: new Date(Date.now() - 20 * DAY).toISOString() });
  assert.equal(svc.effectiveStatus(), 'expired_offline');
  // Codex-Refute-v2: requirePro does NOT yet enforce expired_offline (would cut off
  // renewing monthly customers until the server re-checkout exists). Base status
  // active → still allowed; effective_status surfaces the state for the UI.
  assert.equal(svc.requirePro({}, denyRes(), 'family-dashboard'), true);
});

test('grace: perpetual/floating (no machine file) stays active offline (Christin A+D)', () => {
  // Signierter Schlüssel ohne Machine-File (Bestandslizenz, floating): gilt offline
  // unbegrenzt. Unsignierte Schlüssel brauchen seit Strix L-0001 eine Online-
  // Prüfung in den letzten 14 Tagen (test/license-sicherheit.test.js).
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: mintSignedKey(privateKey, { license: { id: 'lic-1' } }) }), 'utf8');
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.effectiveStatus(), 'active');
  assert.equal(svc.getState().grace_until, null);
});

test('grace+replay defense: a trusted high-water past expiry+grace forces expired_offline', () => {
  // File would be in GRACE by wall-clock (expiry 1h ago), but the server-time
  // high-water has advanced 20 days → trustedNow > expiry+grace → expired.
  const { svc } = loadNodeLocked({
    expiry: new Date(Date.now() - 1 * 60 * 60 * 1000).toISOString(),
    lastServerTs: new Date(Date.now() + 20 * DAY).toISOString()
  });
  assert.equal(svc.effectiveStatus(), 'expired_offline');
  // diagnostic-only (see above) — base status active still allows Pro for now.
  assert.equal(svc.requirePro({}, denyRes(), 'family-dashboard'), true);
});

// --- Codex-Refute-v2 fixes (2026-06-24) ---
function mintSignedKeyTest(priv, payload) {
  const p = Buffer.from(JSON.stringify(payload), 'utf8').toString('base64url');
  const sd = `key/${p}`;
  return `${sd}.${crypto.sign(null, Buffer.from(sd, 'utf8'), priv).toString('base64')}`;
}

test('fix H-3 (#6): a machine_file bound to a FOREIGN licenseId is ignored (not used for expiry)', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box\n', 'utf8');
  // PAST expiry foreign file: if it were accepted it'd force expired_offline.
  const foreign = mintMachineFile(privateKey, 'box', new Date(Date.now() - 20 * DAY).toISOString(), 'OTHER-LIC');
  const signedKey = mintSignedKeyTest(privateKey, { license: { id: 'lic-1' } });
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: signedKey, license_id: 'lic-1', machine_file: foreign }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  assert.equal(svc.effectiveStatus(), 'active');   // foreign file ignored → not expired_offline
  assert.ok(ctx._logs.some(l => l.type === 'license_machine_file_license_mismatch'));
});

test('fix M-6: a VALID machine_file with a malformed expiry fails CLOSED (not perpetual)', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box\n', 'utf8');
  const bad = mintMachineFile(privateKey, 'box', 'NOT-A-DATE', 'lic-1');
  const signedKey = mintSignedKeyTest(privateKey, { license: { id: 'lic-1' } });
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: signedKey, license_id: 'lic-1', machine_file: bad }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  assert.equal(svc.effectiveStatus(), 'expired_offline');   // fail-closed, NOT 'active'
  assert.ok(ctx._logs.some(l => l.type === 'license_machine_file_bad_expiry'));
});

test('fix C-1: node-locked-policy key WITHOUT a valid machine_file → reset to none', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx({ cfg: { licensing: { keygenAccount: 't', nodeLockedPolicyIds: ['POL-NODELOCK'] } } });
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box\n', 'utf8');
  const key = mintSignedKeyTest(privateKey, { policy: { id: 'POL-NODELOCK' }, license: { id: 'lic-1' } });
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: key, license_id: 'lic-1', machine_file: null }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'none');   // tamper (deleted machine_file on node-locked policy) → rejected
  assert.ok(ctx._logs.some(l => l.type === 'license_nodelock_policy_unsatisfied'));
});

test('fix C-1 prod-safety: empty nodeLockedPolicyIds leaves the same key ACTIVE (grandfathered)', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();   // nodeLockedPolicyIds undefined / empty
  ctx.accountPublicKey = rawPubHex(publicKey);
  const key = mintSignedKeyTest(privateKey, { policy: { id: 'POL-NODELOCK' }, license: { id: 'lic-1' } });
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: key, license_id: 'lic-1', machine_file: null }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  assert.equal(svc.getStatus(), 'active');   // no policy configured → grandfathered floating, prod-safe
});

test('fix HIGH (post-codex): binding uses the SIGNED key license id — editing plaintext license_id does not help', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  const key = mintSignedKeyTest(privateKey, { policy: { id: 'P' }, license: { id: 'SIGNED-LIC' } });
  // foreign file (different license, PAST expiry); attacker sets plaintext license_id to MATCH the file
  const foreign = mintMachineFile(privateKey, 'box', new Date(Date.now() - 20 * DAY).toISOString(), 'FILE-LIC');
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: key, license_id: 'FILE-LIC', machine_file: foreign }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  // authoritative id = signed key's 'SIGNED-LIC' ≠ file's 'FILE-LIC' → file ignored despite plaintext match
  assert.equal(svc.effectiveStatus(), 'active');
  assert.ok(ctx._logs.some(l => l.type === 'license_machine_file_license_mismatch'));
});

test('fix HIGH fail-closed: a SIGNED key with NO license.id never falls back to plaintext', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  const key = mintSignedKeyTest(privateKey, { policy: { id: 'P' } });   // signed, but NO license.id
  const file = mintMachineFile(privateKey, 'box', new Date(Date.now() - 20 * DAY).toISOString(), 'lic-1');
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: key, license_id: 'lic-1', machine_file: file }), 'utf8');
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  // signed key → sentinel id ≠ file 'lic-1' → file rejected despite matching plaintext license_id
  assert.equal(svc.effectiveStatus(), 'active');
  assert.ok(ctx._logs.some(l => l.type === 'license_machine_file_license_mismatch'));
});

test('fix C-2: the signed machine-file issue time floors trustedNowMs even with no last_server_ts', () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.accountPublicKey = rawPubHex(publicKey);
  // mint a file carrying a signed meta.issued far in the future
  const issued = new Date(Date.now() + 200 * DAY).toISOString();
  const ds = { data: { type: 'machines', id: 'm1', attributes: { fingerprint: 'box', expiry: null } }, included: [{ type: 'licenses', id: 'lic-1' }], meta: { expiry: null, issued } };
  const enc = Buffer.from(JSON.stringify(ds), 'utf8').toString('base64');
  const sig = crypto.sign(null, Buffer.from(`machine/${enc}`, 'utf8'), privateKey).toString('base64');
  const inner = Buffer.from(JSON.stringify({ enc, sig, alg: 'base64+ed25519' }), 'utf8').toString('base64');
  const mf = `-----BEGIN MACHINE FILE-----\n${inner}\n-----END MACHINE FILE-----\n`;
  fs.writeFileSync(path.join(ctx._appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: 'LEGACY', license_id: 'lic-1', machine_file: mf }), 'utf8');  // NO last_server_ts
  const svc = createLicenseService(ctx); svc.loadStateFromDisk();
  assert.ok(svc.trustedNowMs() >= Date.parse(issued), 'signed issue time must floor trusted now even without last_server_ts');
});

// Strix L-0001: unsignierte Testschlüssel gelten nur mit frischer Online-Prüfung.
function ctxLastCheckNow(svc) {
  svc.setLastCheckOkForTest(new Date().toISOString());
}

// ---------------------------------------------------------------------------
// Pro-Gating (Task #9) — isProActive() + onProActiveChange() transition fan-out
// ---------------------------------------------------------------------------

test('isProActive() mirrors the requirePro() gate (active only)', () => {
  const svc = createLicenseService(mockCtx());
  svc.loadStateFromDisk();
  assert.equal(svc.isProActive(), false);              // fresh none
  svc.setStatusForTest('active');
  assert.equal(svc.isProActive(), true);
  for (const s of ['invalid', 'expired', 'suspended', 'none']) {
    svc.setStatusForTest(s);
    assert.equal(svc.isProActive(), false, `status ${s} must NOT be pro-active`);
  }
});

test('onProActiveChange fires true on activation (none -> active)', async () => {
  await withMockFetch(
    async () => ({ ok: true, status: 200, json: async () => makeKeygenResponse({ valid: true, code: 'VALID' }) }),
    async () => {
      const svc = createLicenseService(mockCtx());
      svc.loadStateFromDisk();
      const flips = [];
      svc.onProActiveChange((active) => flips.push(active));
      await svc.activateLicense('DVHB-PROG-XXXX-XXXX-AAAA');
      assert.deepEqual(flips, [true]);
    }
  );
});

test('onProActiveChange fires false on revoke (active -> suspended)', async () => {
  await withMockFetch(
    async () => ({ ok: true, status: 200, json: async () => makeKeygenResponse({ valid: false, code: 'SUSPENDED' }) }),
    async () => {
      const svc = createLicenseService(mockCtx());
      svc.loadStateFromDisk();
      svc.setStatusForTest('active');
      svc.setLicenseKeyForTest('DVHB-WAS-ACTIVE-XXXX-AAAA');   // revalidate reuses the persisted key
      ctxLastCheckNow(svc);   // Strix L-0001: unsignierter Schlüssel nur mit frischer Online-Prüfung
      const flips = [];
      svc.onProActiveChange((active) => flips.push(active));
      await svc.revalidateLicense();
      assert.deepEqual(flips, [false]);
    }
  );
});

test('onProActiveChange does NOT fire when active-ness is unchanged (active -> active)', async () => {
  await withMockFetch(
    async () => ({ ok: true, status: 200, json: async () => makeKeygenResponse({ valid: true, code: 'VALID' }) }),
    async () => {
      const svc = createLicenseService(mockCtx());
      svc.loadStateFromDisk();
      svc.setStatusForTest('active');
      svc.setLicenseKeyForTest('DVHB-STAYS-ACTIVE-XXXX-AAAA');
      ctxLastCheckNow(svc);   // Strix L-0001
      const flips = [];
      svc.onProActiveChange((active) => flips.push(active));
      await svc.revalidateLicense();
      assert.deepEqual(flips, [], 'no flip => no listener call');
    }
  );
});

test('removeLicense fires false when it was active; a bad listener never blocks others', () => {
  const svc = createLicenseService(mockCtx());
  svc.loadStateFromDisk();
  svc.setStatusForTest('active');
  svc.setLicenseKeyForTest('DVHB-REMOVE-XXXX-XXXX-AAAA');
  ctxLastCheckNow(svc);   // Strix L-0001
  const flips = [];
  svc.onProActiveChange(() => { throw new Error('boom'); });   // must be absorbed
  svc.onProActiveChange((active) => flips.push(active));
  const r = svc.removeLicense();
  assert.equal(r.status, 'none');
  assert.deepEqual(flips, [false]);
});

// --- Tier capacity gate (2026-06-29): signed licence maxKwp vs declared plant ---

function writeCapacityState(appDir, { signedKey, machineFile }) {
  fs.writeFileSync(
    path.join(appDir, 'license_state.json'),
    JSON.stringify({ status: 'active', license_key: signedKey, license_id: 'lic-1', machine_file: machineFile }),
    'utf8'
  );
}
function capRes() {
  const out = { status: 0, body: null };
  return { res: { writeHead(c) { out.status = c; }, end(b) { out.body = b; } }, out };
}
// Signed key whose payload license.id == 'lic-1' so refreshSignedExpiry's
// authoritative-id check matches the machine file (else max_kwp would not adopt).
function capSetup(over) {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx({ cfg: { licensing: { keygenAccount: 'test1' }, ...(over || {}) } });
  ctx.accountPublicKey = rawPubHex(publicKey);
  return { ctx, privateKey };
}

test('capacity: signed maxKwp is extracted and covers the plant -> Pro active', () => {
  const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: [{ kwp: 29.7 }] } });
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp: 50 })
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  const st = svc.getState();
  assert.equal(st.max_kwp, 50, 'signed maxKwp adopted from the machine file');
  assert.equal(st.system_kwp, 29.7);
  assert.equal(st.capacity_ok, true);
  assert.equal(svc.isProActive(), true, '29.7 <= 50 -> active');
});

test('capacity: plant EXCEEDS the licence tier -> Pro gated hard (isProActive + requirePro 403)', () => {
  const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: [{ kwp: 80 }, { kwp: 45 }] } });
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp: 100 })
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getState().system_kwp, 125);
  assert.equal(svc.getState().capacity_ok, false, '125 > 100');
  assert.equal(svc.isProActive(), false, 'over-tier -> not pro-active');
  const { res, out } = capRes();
  assert.equal(svc.requirePro({}, res, 'eos'), false);
  assert.equal(out.status, 403);
  const body = JSON.parse(out.body);
  assert.equal(body.reason, 'capacity_exceeded');
  assert.equal(body.maxKwp, 100);
  assert.equal(body.systemKwp, 125);
});

test('capacity: legacy licence WITHOUT maxKwp is unlimited -> fail-open at any size', () => {
  const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: [{ kwp: 250 }] } });
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1')      // NO tier metadata
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  assert.equal(svc.getState().max_kwp, null, 'no metadata -> null (unlimited)');
  assert.equal(svc.isProActive(), true, 'legacy/prod key stays active at 250 kWp');
});

test('capacity: demo kind is surfaced; fresh box with no pvPlants is never gated', () => {
  const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: [] } });
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp: 50, kind: 'demo' })
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  const st = svc.getState();
  assert.equal(st.license_kind, 'demo', 'demo kind surfaced for the UI');
  assert.equal(st.system_kwp, 0, 'no plant configured yet');
  assert.equal(st.capacity_ok, true, '0 kWp -> never gate a fresh box');
  assert.equal(svc.isProActive(), true);
});

test('capacity: Nur Netzspeicher — Wechselrichterleistung zählt wie kWp', () => {
  const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: [] }, optimizer: { gridStorageOnly: true, inverterMaxPowerW: 24000, maxDischargeW: 27000 } });
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp: 50, kind: 'demo' })
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  const st = svc.getState();
  assert.equal(st.license_kind, 'demo', 'demo kind surfaced for the UI');
  assert.equal(st.system_kwp, 24, 'kleinere der beiden Leistungen in kW');
  assert.equal(st.capacity_ok, true, '0 kWp -> never gate a fresh box');
  assert.equal(svc.isProActive(), true);
});

// ---------------------------------------------------------------------------
// getCapKwp() — Pro-Tier kWp-Cap (Christin 2026-07-02, T-LICENSE-KWP-GATING)
// ---------------------------------------------------------------------------

function svcWithPlants(kwpList) {
  const pvPlants = kwpList.map((kwp) => ({ kwp, commissionedAt: '2026-01-01' }));
  return createLicenseService(mockCtx({ cfg: { userEnergyPricing: { pvPlants } } }));
}

test('getCapKwp: no license tier (max_kwp null) -> null (Community/Pro L/Legacy = uncapped)', () => {
  const svc = svcWithPlants([200]);          // huge plant, but no tier metadata
  assert.equal(svc.getCapKwp(), null);
});

test('getCapKwp: Pro S (50) with declared 40 -> caps at the DECLARED kWp (40)', () => {
  const svc = svcWithPlants([25, 15]);        // declared sum = 40
  svc.setMaxKwpForTest(50);
  assert.equal(svc.getCapKwp(), 40);
});

test('getCapKwp: declared above tier (defensive) -> bounded by the tier', () => {
  const svc = svcWithPlants([200]);           // declared 200 > tier
  svc.setMaxKwpForTest(50);
  assert.equal(svc.getCapKwp(), 50);
});

test('getCapKwp: Pro tier but nothing declared yet -> the tier ceiling', () => {
  const svc = createLicenseService(mockCtx());   // no pvPlants
  svc.setMaxKwpForTest(50);
  assert.equal(svc.getCapKwp(), 50);
});

test('getCapKwp: Pro M (100) with declared 60 -> 60', () => {
  const svc = svcWithPlants([60]);
  svc.setMaxKwpForTest(100);
  assert.equal(svc.getCapKwp(), 60);
});

// Christin 2026-11-29: Für die Lizenzstufe zählt nur die Zahl vor dem Komma —
// sonst passten Anlagen zwischen 24 und 25 kWp in keine Stufe (XS 24, XL ab 25).
for (const [kwpList, cap, fits] of [
  [[24.2], 24, true],
  [[24.99], 24, true],
  [[12.1, 12.8], 24, true],
  [[25], 24, false],
  // Binäre Reste beim Addieren dürfen die Grenze nicht verschieben:
  [[0.2, 20.9, 3.9], 24, false], // binär 24.999999999999996
  [[100.9], 100, true],
  [[101], 100, false]
]) {
  test(`licence tier counts whole kWp only: ${kwpList.join(' + ')} on ${cap} -> ${fits ? 'fits' : 'too large'}`, () => {
    const { ctx, privateKey } = capSetup({ userEnergyPricing: { pvPlants: kwpList.map((kwp) => ({ kwp })) } });
    writeCapacityState(ctx._appDir, {
      signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
      machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp: cap })
    });
    const svc = createLicenseService(ctx);
    svc.loadStateFromDisk();
    assert.equal(svc.getState().capacity_ok, fits);
    assert.equal(svc.isProActive(), fits);
    // Passt die Anlage, wird nichts gekappt; sonst gilt der Tarif-Deckel.
    const declared = svc.getState().system_kwp;
    assert.equal(svc.getCapKwp(), fits ? declared : cap);
  });
}

test('getCapKwp: totalKwp fallback when no pvPlants', () => {
  const svc = createLicenseService(mockCtx({ cfg: { forecast: { pv: { totalKwp: 45 } } } }));
  svc.setMaxKwpForTest(50);
  assert.equal(svc.getCapKwp(), 45);
});

// ---------------------------------------------------------------------------
// Under-Report-Erkennung + Grace-then-Gate (Christin 2026-07-02, Increment 5)
// gemessener PV-Peak > lizenzierter Tarif × (1+Toleranz) → Flag → Kulanzfrist →
// nach Ablauf Pro-Gate zu. No-op ohne Pro-max_kwp. Ceiling(50 kWp)=59000 W.
// ---------------------------------------------------------------------------

function activeProSvc(kwpList, maxKwp) {
  const svc = svcWithPlants(kwpList);
  svc.setStatusForTest('active');
  svc.setMaxKwpForTest(maxKwp);
  return svc;
}

test('under-report: no license tier (max_kwp null) -> never flags (Community/Pro L/Legacy)', () => {
  const svc = svcWithPlants([40]);
  svc.setStatusForTest('active');            // no max_kwp set → null
  const r = svc.updatePlantExceedsLicense(200000); // absurd 200 kW peak
  assert.equal(r.plantExceedsLicense, false);
  assert.equal(svc.isProActive(), true);
  assert.equal(svc.getState().plant_exceeds_license, false);
});

test('under-report: honest plant (peak within tier+tolerance) -> no flag, Pro stays active', () => {
  const svc = activeProSvc([40], 50);        // ceiling 59000 W
  const r = svc.updatePlantExceedsLicense(55000); // 55 kW clipping, < 59 kW
  assert.equal(r.plantExceedsLicense, false);
  assert.equal(svc.isProActive(), true);
});

test('under-report: peak exceeds tier+tolerance -> flag set, grace running, Pro STILL active', () => {
  const svc = activeProSvc([40], 50);        // declared 40 (capacityOk true), ceiling 59000
  const r = svc.updatePlantExceedsLicense(90000); // real 90 kW → over-tier
  assert.equal(r.plantExceedsLicense, true);
  assert.equal(r.gateActive, false, 'grace not yet expired → gate open');
  assert.equal(svc.isProActive(), true, 'Pro stays on during grace (upgrade nudge only)');
  const st = svc.getState();
  assert.equal(st.plant_exceeds_license, true);
  assert.equal(st.observed_peak_w, 90000);
  assert.ok(st.plant_exceeds_grace_until, 'grace deadline exposed for the UI countdown');
  assert.equal(st.plant_gate_active, false);
});

test('under-report: after the grace period, the gate closes -> Pro deactivated', () => {
  const svc = activeProSvc([40], 50);
  svc.updatePlantExceedsLicense(90000);
  assert.equal(svc.plantGateActive(), false);
  // Backdate the first-detection stamp 15 days → grace (14d) is over.
  const fifteenDaysAgo = new Date(Date.now() - 15 * 24 * 60 * 60 * 1000).toISOString();
  svc.setPlantExceedsSinceForTest(fifteenDaysAgo);
  assert.equal(svc.plantGateActive(), true, 'grace expired → gate closed');
  assert.equal(svc.isProActive(), false, 'Pro gated after grace');
});

test('under-report: recovery — peak drops back below ceiling clears flag + grace, Pro restored', () => {
  const svc = activeProSvc([40], 50);
  svc.updatePlantExceedsLicense(90000);
  const backdated = new Date(Date.now() - 20 * 24 * 60 * 60 * 1000).toISOString();
  svc.setPlantExceedsSinceForTest(backdated);
  assert.equal(svc.isProActive(), false);       // gated
  // A later measurement back within the tier clears everything.
  const r = svc.updatePlantExceedsLicense(30000); // 30 kW < 59 kW
  assert.equal(r.plantExceedsLicense, false);
  assert.equal(r.gateActive, false);
  assert.equal(svc.isProActive(), true, 'Pro restored once the plant is back within the tier');
  assert.equal(svc.getState().plant_exceeds_grace_until, null);
});

test('under-report: tolerance boundary — exactly at ceiling is NOT over; 1 W above is', () => {
  const atCeiling = activeProSvc([40], 50);
  assert.equal(atCeiling.updatePlantExceedsLicense(59000).plantExceedsLicense, false); // 50*1000*1.18
  const overCeiling = activeProSvc([40], 50);
  assert.equal(overCeiling.updatePlantExceedsLicense(59001).plantExceedsLicense, true);
});

test('under-report: capacityOk gate (declared > tier) is independent of the measured gate', () => {
  // Declared 80 > tier 50 → capacityOk false → already gated, regardless of measurement.
  const svc = activeProSvc([80], 50);
  assert.equal(svc.isProActive(), false, 'declared-exceeds gates immediately (pre-existing capacityOk)');
});

// --- T-LICENSE-KEYPASTE + T-LICENSE-AUTOBIND (Kundenfall 2026-07-20) --------
// (1) Keys aus Mail-Copy-Paste tragen Umbrüche/Spaces MITTEN im Key — die
//     Normalisierung entfernt alle Whitespaces (Keys enthalten selbst nie welche).
// (2) Eine erfolgreiche Aktivierung kaskadiert automatisch in die node-lock-
//     Bindung (vorher: separater Button → Kunden blieben unbebunden).

function validKeygenResponse() {
  return {
    ok: true, status: 200,
    json: async () => ({
      meta: { valid: true, code: 'VALID', ts: new Date().toISOString() },
      data: { id: 'lic-autobind', type: 'licenses', attributes: { metadata: {} } }
    })
  };
}

test('KEYPASTE: activateLicense entfernt Umbrüche/Spaces mitten im Key', async () => {
  const ctx = mockCtx();
  const svc = createLicenseService(ctx);
  await withMockFetch(
    () => validKeygenResponse(),
    async (calls) => {
      await svc.activateLicense('  key/abc\nDEF gh\tij  \r\n');
      const sent = JSON.parse(calls[0].init.body);
      assert.equal(sent.meta.key, 'key/abcDEFghij', 'alle Whitespaces raus, auch mittendrin');
    }
  );
});

test('AUTOBIND: erfolgreiche Aktivierung kaskadiert in die Bindung (Proxy-Call)', async () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';   // Strix L-0006: nicht mehr aus der Config
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-autobind';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  const svc = createLicenseService(ctx);
  const machineFile = mintMachineFile(privateKey, applianceId, null, 'lic-autobind');

  await withMockFetch(
    (url) => url.includes('proxy.test')
      ? { ok: true, status: 200, json: async () => ({ ok: true, machineFile, machineId: 'mach-auto' }) }
      : validKeygenResponse(),
    async (calls) => {
      const r = await svc.activateLicense('key/customer-key');
      assert.equal(r.ok, true);
      assert.equal(r.status, 'active');
      assert.equal(calls.length, 2, 'validate + Proxy-Bindung in EINEM Zug');
      assert.equal(calls[1].url, 'https://proxy.test/activate');
      assert.deepEqual(r.nodeLock, { ok: true, machineId: 'mach-auto' });
      assert.equal(ctx.state.license.machine_id, 'mach-auto', 'Maschine persistiert');
    }
  );
});

test('AUTOBIND: Bindungs-Fehler bricht die Aktivierung NICHT (permissiv)', async () => {
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  // KEIN appliance-id-File → activateNodeLock bricht kontrolliert ab.
  const svc = createLicenseService(ctx);
  await withMockFetch(
    () => validKeygenResponse(),
    async (calls) => {
      const r = await svc.activateLicense('key/customer-key');
      assert.equal(r.ok, true, 'Aktivierung bleibt erfolgreich');
      assert.equal(r.status, 'active');
      assert.equal(r.nodeLock.ok, false);
      assert.equal(r.nodeLock.error, 'no_appliance_id');
      assert.equal(calls.length, 1, 'kein Proxy-Call ohne appliance-id');
      assert.ok(ctx._logs.some((l) => l.type === 'license_autobind_failed'), 'Fehlschlag geloggt');
    }
  );
});

test('AUTOBIND: übersprungen, wenn bereits eine Maschine gebunden ist', async () => {
  // Strix L-0002: „gebunden“ heißt ein gültiges, an DIESE Box gebundenes
  // Machine-File — eine stehen gebliebene machine_id allein reicht nicht mehr
  // (gelöschtes File + machine_id hieß bisher: nie neu binden, Deckel weg).
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), 'box-bound\n', 'utf8');
  const svc = createLicenseService(ctx);
  await withMockFetch(
    () => validKeygenResponse(),
    async (calls) => {
      ctx.state.license.machine_id = 'mach-existing';
      ctx.state.license.machine_file = mintMachineFile(privateKey, 'box-bound', null, 'lic-autobind');
      ctx.state.license.license_id = 'lic-autobind';  // gleiche Lizenz → Maschine überlebt
      const r = await svc.activateLicense('DVHB-UNSIGNED-BOUND');
      assert.equal(r.ok, true);
      assert.equal(r.nodeLock, undefined, 'keine Kaskade — Maschine existiert');
      assert.equal(calls.length, 1, 'nur validate, kein Proxy-Call');
    }
  );
});

test('AUTOBIND: nur machine_id ohne Machine-File gilt als ungebunden → Kaskade (Strix L-0002)', async () => {
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  const svc = createLicenseService(ctx);
  await withMockFetch(
    () => validKeygenResponse(),
    async () => {
      ctx.state.license.machine_id = 'mach-existing';
      ctx.state.license.license_id = 'lic-autobind';
      const r = await svc.activateLicense('key/customer-key');
      assert.ok(r.nodeLock, 'Bindung wird versucht');
    }
  );
});

test('AUTOBIND-Backfill: Revalidate bindet aktive, ungebundene Bestands-Lizenz nach', async () => {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  ctx.accountPublicKey = rawPubHex(publicKey);
  const applianceId = 'box-backfill';
  fs.writeFileSync(path.join(ctx._appDir, 'appliance-id'), applianceId + '\n', 'utf8');
  const svc = createLicenseService(ctx);
  const machineFile = mintMachineFile(privateKey, applianceId, null, 'lic-autobind');

  await withMockFetch(
    (url) => url.includes('proxy.test')
      ? { ok: true, status: 200, json: async () => ({ ok: true, machineFile, machineId: 'mach-backfill' }) }
      : validKeygenResponse(),
    async (calls) => {
      // Bestandszustand: aktiv mit persistiertem Key, aber NIE gebunden.
      ctx.state.license.status = 'active';
      ctx.state.license.license_key = mintSignedKey(privateKey, { license: { id: 'lic-autobind' } });
      ctx.state.license.license_id = 'lic-autobind';
      const r = await svc.revalidateLicense();
      assert.equal(r.ok, true);
      assert.equal(calls.length, 2, 'revalidate + Backfill-Bindung');
      assert.equal(calls[1].url, 'https://proxy.test/activate');
      assert.equal(ctx.state.license.machine_id, 'mach-backfill');
      assert.ok(ctx._logs.some((l) => l.type === 'license_autobind_backfilled'), 'Backfill geloggt');

      // Zweiter Revalidate: Maschine existiert → KEIN weiterer Proxy-Call, nur
      // validate + die Bindungs-Nachfrage mit scope.fingerprint (Strix L-0005).
      await svc.revalidateLicense();
      assert.equal(calls.length, 4, 'validate + Scope-Nachfrage kamen dazu');
      assert.ok(calls.slice(2).every((c) => !String(c.url).includes('proxy.test')), 'kein Proxy-Call');
      assert.equal(JSON.parse(calls[3].init.body).meta.scope.fingerprint, applianceId);
    }
  );
});

test('AUTOBIND-Backfill: bei Fehlschlag Versuch bei jedem Revalidate (Strix L-0002)', async () => {
  // Bis 30.10. nur EIN Versuch pro Prozesslauf — scheiterte die Bindung, blieb
  // die Box bis zum nächsten Neustart ungebunden und ohne Deckel. Revalidate
  // läuft alle 24 h, ein Versuch je Lauf ist kein Poll-Spam.
  const ctx = mockCtx();
  ctx.activationProxyUrl = 'https://proxy.test/activate';
  // Kein appliance-id-File → Bindung schlägt kontrolliert fehl (kein Netz-Call).
  const svc = createLicenseService(ctx);
  await withMockFetch(
    () => validKeygenResponse(),
    async (calls) => {
      ctx.state.license.status = 'active';
      ctx.state.license.license_key = 'key/legacy-customer';
      ctx.state.license.license_id = 'lic-autobind';
      await svc.revalidateLicense();
      await svc.revalidateLicense();
      await svc.revalidateLicense();
      const fails = ctx._logs.filter((l) => l.type === 'license_autobind_failed');
      assert.equal(fails.length, 3, 'ein Versuch je Revalidate');
      assert.equal(calls.length, 3, 'drei validates, keine Proxy-Calls');
      assert.equal(svc.isProActive(), true, 'Bestandslizenz bleibt aktiv (T-0125 A)');
      assert.equal(svc.getState().binding.error, 'no_appliance_id');
    }
  );
});

// 2026-10-15 (Support-Fall Loxone, 52,4 kW gemessen bei 36 kWp): getState()
// meldet, wenn der gemessene Peak nicht zur eingetragenen kWp passt. Nur ein
// Hinweis — die Kulanzfrist läuft wie bisher (Christin: „Nur Meldung“), sonst
// würde jede zu niedrig eingetragene Anlage nie gesperrt.
test('under-report: Peak > 1,3 × eingetragene kWp → pv_peak_implausible, Frist läuft trotzdem', () => {
  const svc = activeProSvc([36], 40);         // Ceiling 47200 W, Grenze unplausibel 46800 W
  svc.updatePlantExceedsLicense(52400);
  const st = svc.getState();
  assert.equal(st.pv_peak_implausible, true);
  assert.equal(st.plant_exceeds_license, true, 'Flag bleibt');
  assert.ok(st.plant_exceeds_grace_until, 'Kulanzfrist läuft');
});

test('under-report: Peak bis 1,3 × kWp gilt als plausibel', () => {
  const svc = activeProSvc([36], 40);
  svc.updatePlantExceedsLicense(46800);       // genau 1,3 × 36 kWp
  assert.equal(svc.getState().pv_peak_implausible, false);
});

test('under-report: ohne Messung oder ohne eingetragene kWp kein Plausibilitäts-Urteil', () => {
  assert.equal(activeProSvc([36], 40).getState().pv_peak_implausible, false);
  const svc = activeProSvc([], 40);
  svc.updatePlantExceedsLicense(52400);
  assert.equal(svc.getState().pv_peak_implausible, false);
});

// ── Verknüpfte PV-Anlage (M34, C3): Grundlage der Lizenz ─────────────────────
const { pvConfig, ZWEITER_WR } = await import('./helpers/pv-plant-config.js');
function lizenzMit(maxKwp, start) {
  const { ctx, privateKey } = capSetup();
  let cfg = { licensing: { keygenAccount: 'test1' }, ...start };
  ctx.getCfg = () => cfg;
  writeCapacityState(ctx._appDir, {
    signedKey: mintSignedKey(privateKey, { license: { id: 'lic-1' } }),
    machineFile: mintMachineFile(privateKey, 'fp', null, 'lic-1', { maxKwp })
  });
  const svc = createLicenseService(ctx);
  svc.loadStateFromDisk();
  return { svc, speichern: (next) => { cfg = { licensing: cfg.licensing, ...next }; } };
}
const stand = (svc) => [svc.getState().system_kwp, svc.isProActive(), svc.isSupportEligible()];

test('capacity (M34): ein Datum allein ändert die Lizenzgröße nicht (zweiter WR ohne Dachflächen: 12,32)', () => {
  const ohne = { totalKwp: 12.32, extra: ZWEITER_WR };
  const { svc, speichern } = lizenzMit(20, pvConfig(ohne));
  assert.deepEqual(stand(svc), [12.32, true, true]);
  speichern(pvConfig({ ...ohne, confirmedKwp: 24.2 }));
  assert.deepEqual(stand(svc), [12.32, true, true]);
});

test('capacity (M34): nach einer festen Anlage zählt die ganze Anlage, die alte kommt nicht dazu', () => {
  const fest = { kwp: 24.2, commissionedAt: '2023-03-01' };
  const { svc, speichern } = lizenzMit(24, pvConfig({ totalKwp: 12.32, pvPlants: [fest], extra: ZWEITER_WR }));
  assert.deepEqual(stand(svc), [24.2, true, true]);
  speichern(pvConfig({ totalKwp: 12.32, pvPlants: [fest], confirmedKwp: 24.2, extra: ZWEITER_WR }));
  assert.deepEqual(stand(svc), [24.2, true, true], 'nicht 12,32 (Lizenz umgangen) und nicht 48,4 (doppelt)');
});

test('capacity (M34): Dachflächen 12,32 + 11,88 und zweiter WR ergeben mit und ohne Datum 24,2, nie 36,08', () => {
  const dach = { ...ZWEITER_WR, forecast: { pv: { strings: [{ kwp: 12.32 }, { kwp: 11.88 }] } } };
  const { svc, speichern } = lizenzMit(24, pvConfig({ extra: dach }));
  assert.deepEqual(stand(svc), [24.2, true, true]);
  speichern(pvConfig({ confirmedKwp: 24.2, extra: dach }));
  assert.deepEqual(stand(svc), [24.2, true, true]);
});

test('capacity (M34): nur volle kWp, 24,996 passt verknüpft und unverknüpft in 24 kWp, 25 nicht', () => {
  const { svc, speichern } = lizenzMit(24, pvConfig({ totalKwp: 24.996 }));
  assert.deepEqual(stand(svc), [24.996, true, true]);
  speichern(pvConfig({ totalKwp: 24.996, confirmedKwp: 24.996 }));
  assert.deepEqual(stand(svc), [24.996, true, true]);
  speichern(pvConfig({ totalKwp: 25, confirmedKwp: 24.996 }));
  assert.deepEqual(stand(svc), [25, false, true]);
});

test('capacity (M34): offene Zubau-Frage zählt sofort, Löschen umgeht die Grenze nicht, der Support bleibt', () => {
  const { svc, speichern } = lizenzMit(24, pvConfig({ totalKwp: 12, confirmedKwp: 12 }));
  assert.deepEqual(stand(svc), [12, true, true]);
  speichern(pvConfig({ totalKwp: 30, confirmedKwp: 12 }));
  assert.deepEqual(stand(svc), [30, false, true]);
  speichern(pvConfig({ totalKwp: null, confirmedKwp: 12, last: { lastSizeKwp: 30, lastBaseKwp: 30 } }));
  assert.deepEqual(stand(svc), [30, false, true]);
});

test('capacity (M34): nie verknüpft und keine Größe bleibt wie bisher (0, Pro aktiv)', () => {
  const { svc } = lizenzMit(24, pvConfig({ totalKwp: null }));
  assert.deepEqual(stand(svc), [0, true, true]);
});
