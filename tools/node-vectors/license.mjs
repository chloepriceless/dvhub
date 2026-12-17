// Vektoren für den Lizenzdienst (services/license/{index,keygen-verify,kwp-tier}.js @ 84694cce), P16.
// Testschlüssel: fester Ed25519-Testschlüssel aus einem Seed (wie test/keygen-verify.test.js, nur reproduzierbar) –
// NIE der Prod-Kontoschlüssel, nie eine echte license_state.json. Kein Netz: fetch ist gestellt.
// Aufruf: DVHUB_NODE_REF=<node-worktree>/dvhub node tools/node-vectors/license.mjs > crates/dvhub-ops/testdata/license-vectors.json
import path from 'node:path';
import os from 'node:os';
import fs from 'node:fs';
import crypto from 'node:crypto';
import { pathToFileURL } from 'node:url';
import { execFileSync } from 'node:child_process';

const ref = process.env.DVHUB_NODE_REF;
const imp = (p) => import(pathToFileURL(path.join(ref, p)).href);
const kv = await imp('services/license/keygen-verify.js');
const kt = await imp('services/license/kwp-tier.js');
const lic = await imp('services/license/index.js');
const refCommit = execFileSync('git', ['-C', ref, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

// ---- feste Testschlüssel ----
const pkcs8 = (seedHex) => crypto.createPrivateKey({ key: Buffer.concat([Buffer.from('302e020100300506032b657004220420', 'hex'), Buffer.from(seedHex, 'hex')]), format: 'der', type: 'pkcs8' });
const priv = pkcs8('11'.repeat(32));
const other = pkcs8('22'.repeat(32));
const pubHex = (k) => crypto.createPublicKey(k).export({ format: 'der', type: 'spki' }).subarray(-32).toString('hex');
const PUB = pubHex(priv);
const OTHER_PUB = pubHex(other);
const b64url = (o) => Buffer.from(typeof o === 'string' ? o : JSON.stringify(o), 'utf8').toString('base64url');
const signKey = (k, payload) => { const d = `key/${b64url(payload)}`; return `${d}.${crypto.sign(null, Buffer.from(d), k).toString('base64')}`; };
const machineFile = (k, dataset, { prefix = 'machine', alg = 'base64+ed25519', tamper = false } = {}) => {
  const enc = Buffer.from(JSON.stringify(dataset), 'utf8').toString('base64');
  const sig = crypto.sign(null, Buffer.from(`${prefix}/${enc}`), k).toString('base64');
  const cert = { enc: tamper ? Buffer.from(JSON.stringify({ ...dataset, x: 1 })).toString('base64') : enc, sig, alg };
  const body = Buffer.from(JSON.stringify(cert)).toString('base64').replace(/(.{64})/g, '$1\n');
  return `-----BEGIN MACHINE FILE-----\n${body}\n-----END MACHINE FILE-----\n`;
};
const dsFor = (fp, { licId = 'lic-1', maxKwp, kind, expiry = null, issued = '2026-12-01T00:00:00.000Z' } = {}) => ({
  meta: { issued, expiry },
  data: { type: 'machines', id: 'm-1', attributes: { fingerprint: fp }, relationships: { license: { data: { type: 'licenses', id: licId } } } },
  included: [{ type: 'licenses', id: licId, attributes: { metadata: { ...(maxKwp !== undefined ? { maxKwp } : {}), ...(kind ? { kind } : {}) } } }],
});

// ---- A: keygen-verify ----
const KEY = signKey(priv, { license: { id: 'lic-1' }, policy: { id: 'pol-1' } });
const verifyCases = [];
const vk = (name, key, pub = PUB) => verifyCases.push({ name, kind: 'signedKey', key, pub, out: kv.verifyKeygenSignedKey(key, pub), payload: kv.decodeKeygenPayload(key) });
vk('gültig hex', KEY);
vk('gültig base64', KEY, Buffer.from(PUB, 'hex').toString('base64'));
vk('gültig base64url', KEY, Buffer.from(PUB, 'hex').toString('base64url'));
vk('falscher Schlüssel', KEY, OTHER_PUB);
vk('Schlüssel 31 Byte', KEY, PUB.slice(0, 62));
vk('Inhalt verfälscht', `key/${b64url({ license: { id: 'HACK' } })}.${KEY.split('.').pop()}`);
vk('ohne Präfix', KEY.slice(4));
vk('ohne Punkt', 'key/abc');
vk('Punkt zu früh', 'key/.abc');
vk('Signatur zu kurz', `${KEY.slice(0, KEY.lastIndexOf('.'))}.AAAA`);
vk('Signatur base64url', KEY.slice(0, KEY.lastIndexOf('.') + 1) + KEY.slice(KEY.lastIndexOf('.') + 1).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, ''));
vk('Inhalt kein JSON', signKey(priv, 'kein json'));
const vm = (name, file, opts = {}, pub = PUB) => {
  const out = kv.verifyKeygenMachineFile(file, pub, opts);
  verifyCases.push({ name, kind: 'machineFile', file, pub, prefix: opts.prefix || 'machine', out });
};
vm('gültig', machineFile(priv, dsFor('box-a', { maxKwp: 24, kind: 'nfr', expiry: '2027-01-01T00:00:00.000Z' })));
vm('maxKwp als Text', machineFile(priv, dsFor('box-a', { maxKwp: '40' })));
vm('maxKwp leer', machineFile(priv, dsFor('box-a', { maxKwp: '' })));
vm('maxKwp kaputt', machineFile(priv, dsFor('box-a', { maxKwp: 'viel' })));
vm('Policy-Metadaten', machineFile(priv, { data: { attributes: { fingerprint: 'BOX-A' } }, included: [{ type: 'policies', attributes: { metadata: { maxKwp: 70 } } }] }));
vm('Lizenz-Datei', machineFile(priv, { data: { type: 'licenses', id: 'lic-9', attributes: { expiry: '2027-02-01T00:00:00Z', metadata: { maxKwp: 100, kind: 'demo' } } } }, { prefix: 'license' }), { prefix: 'license' });
vm('falscher Schlüssel', machineFile(other, dsFor('box-a')));
vm('Inhalt verfälscht', machineFile(priv, dsFor('box-a'), { tamper: true }));
vm('alg falsch', machineFile(priv, dsFor('box-a'), { alg: 'aes-256-gcm+ed25519' }));
vm('leer', '-----BEGIN MACHINE FILE-----\n-----END MACHINE FILE-----');
vm('kein JSON', '-----BEGIN MACHINE FILE-----\nbm9wZQ==\n-----END MACHINE FILE-----');
vm('Zahl', Buffer.from('5').toString('base64'));
vm('null', Buffer.from('null').toString('base64'));
vm('Felder fehlen', Buffer.from(JSON.stringify({ alg: 'base64+ed25519', enc: 1 })).toString('base64'));
for (const c of verifyCases) if (c.out?.dataset !== undefined) c.out.dataset = c.out.dataset ?? null;

const kwpCases = [[24.2, 24], [24.99, 24], [25, 24], [0.2 + 20.9 + 3.9, 24], [0, 0], [100.0000004, 100]]
  .map(([s, m]) => ({ systemKwp: s, maxKwp: m, clean: kt.cleanKwp(s), fits: kt.fitsLicensedKwp(s, m) }));

const applianceCases = ['box-a', ' BOX-A \n', 'box_a', '', 'x'.repeat(37), 'ä'].map((raw) => {
  const d = fs.mkdtempSync(path.join(os.tmpdir(), 'lic-aid-'));
  fs.writeFileSync(path.join(d, 'appliance-id'), raw);
  const out = kv.readApplianceId(d);
  fs.rmSync(d, { recursive: true });
  return { raw, out };
});

// ---- B: Dienst-Szenarien (gestellte Uhr, gestelltes fetch) ----
const RealDate = Date;
let NOW = RealDate.parse('2026-12-08T10:00:00.000Z');
class FakeDate extends RealDate {
  constructor(...a) { if (a.length) super(...a); else super(NOW); }
  static now() { return NOW; }
}
globalThis.Date = FakeDate;
let queue = [];
let requests = [];
globalThis.fetch = async (url, init) => {
  requests.push({ url: String(url), body: JSON.parse(init.body), contentType: init.headers['Content-Type'], redirect: init.redirect ?? null });
  const r = queue.shift();
  if (!r) throw Object.assign(new TypeError('fetch failed'), { name: 'TypeError' });
  if (r.throw) throw Object.assign(new TypeError('fetch failed'), { name: r.throw });
  const text = typeof r.body === 'string' ? r.body : JSON.stringify(r.body);
  return { ok: r.status >= 200 && r.status < 300, status: r.status, json: async () => JSON.parse(text) };
};

const PROXY = 'https://proxy.test/v1/license/activate-machine';
const valid = (extra = {}) => ({ status: 200, body: { meta: { valid: true, code: 'VALID', ts: '2026-12-08T10:00:05.000Z' }, data: { id: 'lic-1', attributes: { expiry: null, scheme: 'ED25519_SIGN', metadata: { polarOrderId: 'po-1', ...extra } } } } });
const proxyOk = (fp, o = {}) => ({ status: 200, body: { machineFile: machineFile(priv, dsFor(fp, o)), machineId: 'm-1' } });
const CFG = { licensing: { keygenAccount: 'acct' }, userEnergyPricing: { pvPlants: [{ kwp: 20 }] } };
const scenarios = [
  { name: 'Aktivieren mit Bindung', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: ` ${KEY.slice(0, 20)}\n${KEY.slice(20)} `, responses: [valid({ maxKwp: 24 }), proxyOk('box-a', { maxKwp: 24 })] },
    { op: 'require_pro', feature: 'eos' }, { op: 'advance', ms: 60_000 }, { op: 'revalidate', responses: [valid({ maxKwp: 24 }), { status: 200, body: { meta: { valid: true } } }] },
    { op: 'remove' } ] },
  { name: 'Ungültiger Schlüssel', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [{ status: 200, body: { meta: { valid: false, code: 'NOT_FOUND' } } }] },
    { op: 'activate', key: '   ', responses: [] }, { op: 'activate', key: KEY, responses: [{ status: 500, body: 'x' }] },
    { op: 'activate', key: KEY, responses: [{ status: 200, body: '{kaputt' }] } ] },
  { name: 'Ohne Konto', aid: 'box-a', cfg: {}, steps: [{ op: 'load' }, { op: 'activate', key: KEY, responses: [] }, { op: 'revalidate', responses: [] }] },
  { name: 'Slot belegt', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [valid(), { status: 409, body: { code: 'machine_slot_taken', boundFingerprint: 'BOX-B', boundSince: '2026-12-07T00:00:00Z' } }] },
    { op: 'require_pro', feature: 'nix' }, { op: 'notice' },
    { op: 'node_lock', responses: [proxyOk('box-a')] }, { op: 'require_pro', feature: 'eos' } ] },
  { name: 'Umzug auf andere Box', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [valid(), proxyOk('box-a')] },
    { op: 'revalidate', responses: [valid(), { status: 200, body: { meta: { valid: false, code: 'FINGERPRINT_SCOPE_MISMATCH' } } }] },
    { op: 'notice' }, { op: 'require_pro', feature: 'dv-interface' }, { op: 'revalidate', responses: [valid()] } ] },
  { name: 'Zu große Anlage', aid: 'box-a', cfg: { ...CFG, userEnergyPricing: { pvPlants: [{ kwp: 20.9 }, { kwp: 3.9 }, { kwp: 0.2 }] } }, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [valid({ maxKwp: '24' }), proxyOk('box-a', { maxKwp: 30 })] },
    { op: 'require_pro', feature: 'eos' }, { op: 'cap' } ] },
  { name: 'Gemessene Spitze', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [valid({ maxKwp: 24 }), proxyOk('box-a', { maxKwp: 24 })] },
    { op: 'plant', w: 29_000.4 }, { op: 'advance', ms: 15 * 86_400_000 }, { op: 'require_pro', feature: 'eos' },
    { op: 'plant', w: 26_000 }, { op: 'require_pro', feature: 'eos' } ] },
  { name: 'Netzfehler mit Wiederholung', aid: 'box-a', cfg: CFG, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [{ throw: 'TimeoutError' }, { throw: 'TypeError' }] } ] },
  { name: 'Datei: aktiv ohne Schlüssel', aid: 'box-a', cfg: CFG, file: { status: 'active' }, steps: [{ op: 'load' }, { op: 'revalidate', responses: [] }] },
  { name: 'Datei: gefälschter Schlüssel', aid: 'box-a', cfg: CFG, file: { status: 'active', license_key: `key/${b64url({ license: { id: 'x' } })}.${'A'.repeat(86)}==` }, steps: [{ op: 'load' }] },
  { name: 'Datei: kaputt', aid: 'box-a', cfg: CFG, fileRaw: '{nope', steps: [{ op: 'load' }] },
  { name: 'Datei: falscher Status', aid: 'box-a', cfg: CFG, file: { status: 'gold' }, steps: [{ op: 'load' }] },
  { name: 'Datei: Kopie einer anderen Box (File)', aid: 'box-a', cfg: CFG, file: { status: 'active', license_key: KEY, license_id: 'lic-1', machine_file: machineFile(priv, dsFor('box-b', { maxKwp: 40 })), appliance_id: 'box-b', extra_field: 'bleibt' }, steps: [
    { op: 'load' }, { op: 'require_pro', feature: 'eos' }, { op: 'revalidate', responses: [valid()] } ] },
  { name: 'Datei: Kopie einer anderen Box (Herkunft)', aid: 'box-a', cfg: CFG, file: { status: 'active', license_key: KEY, license_id: 'lic-1', appliance_id: 'box-b' }, steps: [{ op: 'load' }, { op: 'notice' }] },
  { name: 'Datei: eigene Bindung mit Ablauf', aid: 'box-a', cfg: CFG, file: { status: 'active', license_key: KEY, license_id: 'lic-1', last_check_ok_at: '2026-12-01T00:00:00.000Z', machine_file: machineFile(priv, dsFor('box-a', { maxKwp: 40, kind: 'nfr', expiry: '2026-12-10T00:00:00.000Z' })) }, steps: [
    { op: 'load' }, { op: 'advance', ms: 3 * 86_400_000 }, { op: 'state' }, { op: 'advance', ms: 14 * 86_400_000 }, { op: 'state' } ] },
  { name: 'Datei: unsignierter Schlüssel veraltet', aid: 'box-a', cfg: CFG, file: { status: 'active', license_key: 'DVHB-1234-5678-ABCD', last_check_ok_at: '2026-11-01T00:00:00.000Z' }, steps: [
    { op: 'load' }, { op: 'require_pro', feature: 'eos' } ] },
  { name: 'Datei: Uhr zurückgestellt', aid: 'box-a', cfg: CFG, file: { status: 'none', last_server_ts: '2026-12-20T00:00:00.000Z' }, steps: [{ op: 'load' }] },
  { name: 'Datei: node-locked Policy ohne File', aid: 'box-a', cfg: { ...CFG, licensing: { ...CFG.licensing, nodeLockedPolicyIds: ['pol-1'] } }, file: { status: 'active', license_key: KEY, license_id: 'lic-1' }, steps: [{ op: 'load' }] },
  { name: 'Ohne appliance-id', aid: null, cfg: CFG, steps: [{ op: 'load' }, { op: 'activate', key: KEY, responses: [valid()] }] },
  { name: 'Netzspeicher', aid: 'box-a', cfg: { licensing: { keygenAccount: 'acct' }, optimizer: { gridStorageOnly: true, inverterMaxPowerW: 30000, maxDischargeW: -25000 } }, steps: [
    { op: 'load' }, { op: 'activate', key: KEY, responses: [valid({ maxKwp: 24 }), proxyOk('box-a', { maxKwp: 24 })] }, { op: 'require_pro', feature: 'eos' } ] },
];

const scenarioOut = [];
for (const sc of scenarios) {
  NOW = RealDate.parse('2026-12-08T10:00:00.000Z');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'lic-sc-'));
  if (sc.aid) fs.writeFileSync(path.join(dir, 'appliance-id'), sc.aid);
  if (sc.file) fs.writeFileSync(path.join(dir, 'license_state.json'), JSON.stringify(sc.file));
  if (sc.fileRaw) fs.writeFileSync(path.join(dir, 'license_state.json'), sc.fileRaw);
  const logs = [];
  const fires = [];
  const direct = [];
  const svc = lic.createLicenseService({
    state: {}, getCfg: () => sc.cfg, pushLog: (event, details) => logs.push({ event, details: details ?? {} }), appDir: dir,
    accountPublicKey: PUB, activationProxyUrl: PROXY, notifyDirect: async (m) => { direct.push(m); return { sent: 1 }; },
    timers: { setTimeout: () => 0, setInterval: () => 0, clearTimeout: () => {}, clearInterval: () => {} },
  });
  svc.onProActiveChange((v) => fires.push(v));
  const steps = [];
  for (const st of sc.steps) {
    queue = [...(st.responses || [])];
    requests = [];
    logs.length = 0; fires.length = 0;
    let result = null;
    if (st.op === 'load') svc.loadStateFromDisk();
    else if (st.op === 'activate') result = await svc.activateLicense(st.key);
    else if (st.op === 'revalidate') result = await svc.revalidateLicense();
    else if (st.op === 'node_lock') result = await svc.activateNodeLock();
    else if (st.op === 'remove') result = svc.removeLicense();
    else if (st.op === 'plant') result = svc.updatePlantExceedsLicense(st.w);
    else if (st.op === 'advance') NOW += st.ms;
    else if (st.op === 'notice') result = svc.getBindingNotice();
    else if (st.op === 'cap') result = svc.getCapKwp();
    else if (st.op === 'require_pro') {
      let status = 200; let body = null;
      const res = { writeHead: (s) => { status = s; }, end: (b) => { body = JSON.parse(b); } };
      result = { allowed: svc.requirePro({}, res, st.feature), status, body };
    }
    await new Promise((r) => setImmediate(r));
    const file = fs.existsSync(path.join(dir, 'license_state.json')) ? fs.readFileSync(path.join(dir, 'license_state.json'), 'utf8') : null;
    steps.push({ ...st, nowMs: NOW, result, state: svc.getState(), pro: svc.isProActive(), support: svc.isSupportEligible(),
      file, requests, logs: logs.map((l) => ({ ...l })), fires: [...fires], leftover: queue.length });
  }
  scenarioOut.push({ name: sc.name, aid: sc.aid, cfg: sc.cfg, file: sc.file ?? null, fileRaw: sc.fileRaw ?? null, proxy: PROXY, steps, direct });
  fs.rmSync(dir, { recursive: true });
}
globalThis.Date = RealDate;
process.stdout.write(`${JSON.stringify({ refCommit, pub: PUB, verifyCases, kwpCases, applianceCases, scenarios: scenarioOut }, null, 1)}\n`);
