// test/license-support-eligible.test.js — Fernsupport trotz zu großer Anlage
// (Christin 29.11.2026): isSupportEligible() prüft die Lizenz wie
// isProActive(), nur ohne die Größenregeln.
//
// Der Vergleich läuft über ALLE Kombinationen aus Status, Schlüsselart,
// Bindungssperre und Anlagengröße. Die Erwartung steht als eigene Tabelle im
// Test und nutzt keine Funktion des Lizenzdienstes. Keine Netzzugriffe.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import crypto from 'node:crypto';

import { createLicenseService } from '../services/license/index.js';

const DAY = 24 * 60 * 60 * 1000;
const KP = crypto.generateKeyPairSync('ed25519');
const PUB = KP.publicKey.export({ format: 'der', type: 'spki' }).subarray(-32).toString('hex');
const iso = (ms) => new Date(Date.now() + ms).toISOString();

function mintKey() {
  const sd = `key/${Buffer.from(JSON.stringify({ license: { id: 'lic-1' } })).toString('base64url')}`;
  return `${sd}.${crypto.sign(null, Buffer.from(sd), KP.privateKey).toString('base64')}`;
}
function mintMachineFile(fingerprint, { maxKwp, expiry = null }) {
  const dataset = {
    data: { type: 'machines', id: 'm1', attributes: { fingerprint, expiry } },
    included: [{ type: 'licenses', id: 'lic-1', attributes: { metadata: { maxKwp } } }],
    meta: { expiry },
  };
  const enc = Buffer.from(JSON.stringify(dataset)).toString('base64');
  const sig = crypto.sign(null, Buffer.from(`machine/${enc}`), KP.privateKey).toString('base64');
  return `-----BEGIN MACHINE FILE-----\n${Buffer.from(JSON.stringify({ enc, sig, alg: 'base64+ed25519' })).toString('base64')}\n-----END MACHINE FILE-----\n`;
}

const root = fs.mkdtempSync(path.join(os.tmpdir(), 'lic-support-'));
test.after(() => fs.rmSync(root, { recursive: true, force: true }));
let n = 0;

function load(persisted, kwp = 24.2) {
  const dir = path.join(root, String(n++));
  fs.mkdirSync(dir);
  fs.writeFileSync(path.join(dir, 'appliance-id'), 'box-a\n');
  fs.writeFileSync(path.join(dir, 'license_state.json'), JSON.stringify(persisted));
  const state = {};
  const svc = createLicenseService({
    state, appDir: dir, pushLog: () => {}, accountPublicKey: PUB,
    getCfg: () => ({ userEnergyPricing: { pvPlants: kwp == null ? [] : [{ kwp }] } }),
  });
  svc.loadStateFromDisk();
  return svc;
}

// Antwort des HTTP-Tors — muss in jedem Zustand zu isProActive() passen.
function gate(svc) {
  const out = { code: 200, body: null };
  const ok = svc.requirePro({}, { writeHead(c) { out.code = c; }, end(b) { out.body = JSON.parse(b); } }, 'eos');
  return { ok, ...out };
}

const SIGNED = mintKey();
const STATUS = { active: true, invalid: false, expired: false, suspended: false, none: false };
const KEYS = {
  'signiert': [{ license_key: SIGNED }, true],
  'unsigniert, vor 3 Tagen geprüft': [{ license_key: 'DVHB-TEST', last_check_ok_at: iso(-3 * DAY) }, true],
  'unsigniert, vor 15 Tagen geprüft': [{ license_key: 'DVHB-TEST', last_check_ok_at: iso(-15 * DAY) }, false],
  'unsigniert, nie geprüft': [{ license_key: 'DVHB-TEST' }, false],
  'unsigniert, Prüfung in der Zukunft': [{ license_key: 'DVHB-TEST', last_check_ok_at: iso(30 * DAY) }, false],
};
const BLOCKS = { null: true, machine_slot_taken: false, bound_to_other_box: false, adopted_from_other_box: false };
const exceeds = (days) => ({ plant_exceeds_license: true, plant_exceeds_since: iso(-days * DAY) });
const SIZES = {
  'ohne Deckel': [{}, 250, true],
  'nichts eingetragen': [{ online_max_kwp: 24 }, null, true],
  '24,2 kWp bei 24 (nur volle kWp zählen)': [{ online_max_kwp: 24 }, 24.2, true],
  '25 kWp bei 24': [{ online_max_kwp: 24 }, 25, false],
  'gemessen zu groß, Frist läuft': [{ online_max_kwp: 24, ...exceeds(3) }, 20, true],
  'gemessen zu groß, Frist vorbei': [{ online_max_kwp: 24, ...exceeds(15) }, 20, false],
  'eingetragen und gemessen zu groß': [{ online_max_kwp: 24, ...exceeds(15) }, 30, false],
};

test('Alle Kombinationen: Pro unverändert, Support = Pro ohne die Größenregeln', () => {
  let count = 0; let onlySupport = 0;
  for (const [status, statusOk] of Object.entries(STATUS)) {
    for (const [keyName, [key, keyOk]] of Object.entries(KEYS)) {
      for (const [block, blockOk] of Object.entries(BLOCKS)) {
        for (const [sizeName, [size, kwp, sizeOk]] of Object.entries(SIZES)) {
          const label = [status, keyName, block, sizeName].join(' | ');
          const svc = load({ status, ...key, ...size, bind_block: block === 'null' ? null : block }, kwp);
          assert.equal(svc.getState().status, status, `${label}: Zustand geladen`);
          const valid = statusOk && keyOk && blockOk;
          const pro = valid && sizeOk;
          assert.equal(svc.isProActive(), pro, `${label}: Pro`);
          assert.equal(gate(svc).ok, pro, `${label}: requirePro wie isProActive`);
          assert.equal(svc.isSupportEligible(), valid, `${label}: Support`);
          assert.equal(svc.getState().support_eligible, valid, `${label}: getState`);
          if (valid && !pro) onlySupport += 1;
          count += 1;
        }
      }
    }
  }
  assert.equal(count, 5 * 5 * 4 * 7);
  assert.equal(onlySupport, 2 * 3, 'zwei gültige Schlüsselarten × drei zu große Anlagen');
});

test('Gültige Lizenz, Anlage zu groß: requirePro sperrt weiter und nennt den Größengrund', () => {
  const declared = load({ status: 'active', license_key: SIGNED, online_max_kwp: 24 }, 25);
  assert.equal(declared.isSupportEligible(), true);
  assert.deepEqual([gate(declared).code, gate(declared).body.reason], [403, 'capacity_exceeded']);
  const measured = load({ status: 'active', license_key: SIGNED, online_max_kwp: 24, ...exceeds(15) }, 20);
  assert.equal(measured.isSupportEligible(), true);
  assert.deepEqual([gate(measured).code, gate(measured).body.reason], [403, 'plant_exceeds_license']);
});

test('Zustände, die schon beim Laden verworfen werden, erlauben auch keinen Support', () => {
  const forged = load({ status: 'active', license_key: `${SIGNED.slice(0, -8)}AAAAAA==`, online_max_kwp: 24 }, 25);
  assert.deepEqual([forged.isProActive(), forged.isSupportEligible()], [false, false], 'Signatur passt nicht');
  const noKey = load({ status: 'active', online_max_kwp: 24 }, 25);
  assert.deepEqual([noKey.isProActive(), noKey.isSupportEligible()], [false, false], 'aktiv ohne Schlüssel');
});

test('Machine-File: eigene Box mit zu großer Anlage → Support; kopiert von einer anderen Box → nichts', () => {
  const own = load({ status: 'active', license_key: SIGNED, machine_file: mintMachineFile('box-a', { maxKwp: 24 }) }, 25.2);
  assert.equal(own.getState().max_kwp, 24);
  assert.deepEqual([own.isProActive(), own.isSupportEligible()], [false, true]);
  const copied = load({ status: 'active', license_key: SIGNED, machine_file: mintMachineFile('box-b', { maxKwp: 24 }) }, 25.2);
  assert.equal(copied.getState().binding.block, 'adopted_from_other_box');
  assert.deepEqual([copied.isProActive(), copied.isSupportEligible()], [false, false]);
});

test('Widerruf, Ablauf und Entfernen nehmen den Support mit', async () => {
  const svc = load({ status: 'active', license_key: SIGNED, online_max_kwp: 24 }, 25);
  assert.equal(svc.isSupportEligible(), true);
  for (const s of ['suspended', 'expired', 'invalid', 'none']) {
    svc.setStatusForTest(s);
    assert.equal(svc.isSupportEligible(), false, s);
  }
  svc.setStatusForTest('active');
  assert.equal(svc.isSupportEligible(), true);
  await svc.removeLicense();
  assert.equal(svc.isSupportEligible(), false, 'entfernt');
});
