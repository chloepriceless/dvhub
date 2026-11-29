// test/license-reports.test.js — Lizenz und Tagesberichte im Portal:
//  * Anlage ohne Pro-Lizenz: Kopplung erlaubt, aber nur „Lizenz einspielen“.
//  * Lizenzschlüssel wird geprüft und taucht in keiner Portal-Antwort auf.
//  * Angegebene Anlagengröße wird gegen die Lizenz-kWp geprüft.
//  * Tagesberichte (Tagesertrag + DV-Monatserlös) werden gespeichert; ein
//    nachgeholter älterer Tag überschreibt keinen neueren Monatsstand.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import vm from 'node:vm';
import { spawn } from 'node:child_process';

const SERVER = path.join(import.meta.dirname, '..', 'server.js');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () => new Promise((res, rej) => {
  const s = net.createServer();
  s.listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => res(port)); });
  s.on('error', rej);
});

async function startPortal(t) {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'portal-lic-'));
  const port = await freePort();
  const proc = spawn(process.execPath, [SERVER], { env: { ...process.env, PORT: String(port), DATA_DIR: dataDir, ALLOW_SELF_REGISTER: '1' }, stdio: 'ignore' });
  t.after(() => { proc.kill('SIGKILL'); fs.rmSync(dataDir, { recursive: true, force: true }); });
  const url = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 100; i++) { try { if ((await fetch(url + '/api/portal-info')).ok) break; } catch { /* startet */ } await sleep(50); }
  async function call(p, { method = 'GET', body, cookie, headers = {} } = {}) {
    const res = await fetch(url + p, { method, headers: { ...(body ? { 'content-type': 'application/json' } : {}), ...(cookie ? { cookie } : {}), ...headers }, body: body ? JSON.stringify(body) : undefined });
    const text = await res.text();
    let j = null; try { j = JSON.parse(text); } catch { /* */ }
    return { status: res.status, j, text, cookie: (res.headers.get('set-cookie') || '').split(';')[0] || null };
  }
  return { call };
}

const AID = 'lic-appliance-01';
const noPro = { proActive: false, status: 'none', maxKwp: null, systemKwp: null, capacityOk: true };
const pro30 = { proActive: true, status: 'active', maxKwp: 30, systemKwp: 29.7, capacityOk: true };

async function pairedAppliance(t, sizeKwp = 35) {
  const p = await startPortal(t);
  const acct = await p.call('/api/account', { method: 'POST', body: { name: 'Solar Meier', password: 'geheim12345' } });
  const cookie = acct.cookie;
  const pr = await p.call('/api/pairings', { method: 'POST', cookie, body: { applianceId: AID, name: 'Musterhof', sizeKwp } });
  assert.equal(pr.status, 201, pr.text);
  const claim = await p.call('/api/pair/claim', { method: 'POST', body: { applianceId: AID, code: pr.j.pairing.code, license: noPro } });
  assert.equal(claim.status, 200, 'Kopplung ohne Lizenz ist erlaubt: ' + claim.text);
  const token = claim.j.applianceToken;
  assert.equal((await p.call(`/api/pairings/${AID}/accept`, { method: 'POST', cookie })).status, 200);
  const poll = (body) => p.call('/api/poll', { method: 'POST', headers: { 'x-appliance-token': token }, body: { applianceId: AID, ...body } });
  const view = async () => (await p.call(`/api/pairings/${AID}`, { cookie })).j.pairing;
  const cmd = (type, args) => p.call(`/api/pairings/${AID}/command`, { method: 'POST', cookie, body: { type, args } });
  return { p, cookie, poll, view, cmd };
}

test('Ohne Pro-Lizenz: nur „Lizenz einspielen“; Schlüssel geprüft und nie in der Anzeige', async (t) => {
  const { p, cookie, poll, view, cmd } = await pairedAppliance(t);
  await poll({ license: noPro, status: null });
  const v = await view();
  assert.equal(v.license.proActive, false);
  assert.equal(v.lastStatus, null);
  assert.equal(v.sizeCheck, null, 'ohne Lizenz kein Größenvergleich');
  const tun = await cmd('open_tunnel', { ttlMin: 30 });
  assert.equal(tun.status, 409);
  assert.equal(tun.j.error, 'lizenz_erforderlich');
  assert.equal((await cmd('license_activate', { key: 'kurz' })).j.error, 'lizenzschluessel_ungueltig');
  assert.equal((await cmd('license_activate', { key: 'ab\u0001cdefghij' })).status, 400, 'Steuerzeichen abgewiesen');
  // Aus einer Mail kopiert (Leerzeichen/Zeilenumbruch) → wie in DVhub normalisiert
  const pasted = await cmd('license_activate', { key: 'DVHUB-PRO-\n ZZZZ-9999' });
  assert.equal(pasted.status, 200, pasted.text);
  assert.equal((await poll({ license: noPro, status: null })).j.commands[0].args.key, 'DVHUB-PRO-ZZZZ-9999');
  const KEY = 'DVHUB-PRO-ABCD-1234-EFGH';
  const ok = await cmd('license_activate', { key: KEY });
  assert.equal(ok.status, 200, ok.text);
  const listText = (await p.call('/api/pairings', { cookie })).text + (await p.call(`/api/pairings/${AID}`, { cookie })).text;
  assert.ok(!listText.includes(KEY), 'Lizenzschlüssel darf in keiner Portal-Antwort stehen');
  const got = await poll({ license: noPro, status: null });
  assert.equal(got.j.commands[0].type, 'license_activate');
  assert.equal(got.j.commands[0].args.key, KEY, 'die Anlage bekommt den Schlüssel');
  // Lizenz jetzt aktiv → andere Kommandos wieder erlaubt
  await poll({ license: pro30, status: { soc: 50 } });
  assert.equal((await cmd('updates_check')).status, 200);
});

test('Größenprüfung: angegebene kWp über der Lizenz → Hinweis; passend → ok', async (t) => {
  const { poll, view, p, cookie } = await pairedAppliance(t, 35);
  await poll({ license: pro30, status: { soc: 50 } });
  assert.deepEqual((await view()).sizeCheck, { ok: false, reason: 'size_exceeds_license', sizeKwp: 35, maxKwp: 30 });
  await p.call(`/api/pairings/${AID}/rename`, { method: 'POST', cookie, body: { sizeKwp: 29.7 } });
  assert.deepEqual((await view()).sizeCheck, { ok: true, maxKwp: 30 });
  // Wie der echte Lizenz-Service: Anlage größer als Lizenz → Pro ist gesperrt (proActive false).
  await poll({ license: { ...pro30, proActive: false, capacityOk: false, systemKwp: 40 }, status: null });
  assert.equal((await view()).sizeCheck.reason, 'plant_exceeds_license', 'Hinweis auch (gerade) bei gesperrtem Pro');
});

test('Tagesberichte: gespeichert, Monat nur vorwärts, letzter Tag sichtbar', async (t) => {
  const { poll, view } = await pairedAppliance(t);
  const rep = (day, dv) => ({ day, netEur: 4.2, exportRevenueEur: 5.1, importCostEur: null, exportKwh: 60.5, pvKwh: 80,
    month: { month: day.slice(0, 7), asOf: `${day}T23:59:00.000Z`, dvRevenueEur: dv, exportRevenueEur: dv - 20, marketPremiumEur: 20, exportKwh: 1500, dvRevenueCtKwh: null } });
  await poll({ license: pro30, status: { soc: 50 }, dayReport: rep('2026-09-28', 100) });
  await poll({ license: pro30, status: { soc: 50 }, dayReport: rep('2026-09-29', 120) });
  await poll({ license: pro30, status: { soc: 50 }, dayReport: rep('2026-09-27', 90) }); // nachgeholt
  const v = await view();
  assert.equal(v.lastDay.day, '2026-09-29');
  assert.equal(v.lastDay.netEur, 4.2);
  assert.equal(v.months['2026-09'].dvRevenueEur, 120, 'älterer Nachtrag überschreibt den neueren Monatsstand nicht');
  assert.equal(v.months['2026-09'].asOf, '2026-09-29T23:59:00.000Z');
  assert.equal(v.months['2026-09'].dvRevenueCtKwh, null, 'unbekannt bleibt null, nicht 0 ct/kWh');
  assert.equal(v.lastDay.importCostEur, null);
  // Müll wird ignoriert
  await poll({ license: pro30, status: { soc: 50 }, dayReport: { day: 'gestern', netEur: 'viel' } });
  assert.equal((await view()).lastDay.day, '2026-09-29');
});

// Fehlerprotokoll (2026-10-01): die Anlage meldet Fehler beim Poll, das Portal
// hebt sie je Anlage auf und quittiert (errorsAck) — erst dann kürzt die
// Anlage lokal.
test('Fehler: gespeichert, quittiert, keine Doppelten, Übersicht je Art', async (t) => {
  const { p, cookie, poll, view } = await pairedAppliance(t);
  const e = (id, type, ts = `2026-10-01T10:0${id % 10}:00.000Z`) => ({ id, ts, type, sev: 'error', msg: `{"error":"x${id}"}` });
  const r1 = await poll({ license: pro30, errors: [e(1, 'evcc_poll_error'), e(2, '[MQTT] Client error: ECONNREFUSED'), e(3, 'evcc_poll_error')] });
  assert.equal(r1.j.errorsAck, 3);
  // Wiederholung (Quittung nicht angekommen) + Neues → nur das Neue zählt.
  const r2 = await poll({ license: pro30, errors: [e(2, '[MQTT] Client error: ECONNREFUSED'), e(3, 'evcc_poll_error'), e(4, 'evcc_poll_error')] });
  assert.equal(r2.j.errorsAck, 4);
  const v = await view();
  assert.equal(v.errorCount, 4);
  const list = await p.call(`/api/pairings/${AID}/errors?limit=10`, { cookie });
  assert.equal(list.status, 200, list.text);
  assert.deepEqual(list.j.errors.map((x) => x.id), [4, 3, 2, 1], 'neueste zuerst, ohne Doppelte');
  assert.deepEqual(list.j.summary.map((s) => [s.type, s.count]).sort(), [['[MQTT] Client error: ECONNREFUSED', 1], ['evcc_poll_error', 3]]);
  const only = await p.call(`/api/pairings/${AID}/errors?type=evcc_poll_error`, { cookie });
  assert.equal(only.j.errors.length, 3);
  // Kaputtes wird verworfen, Quittung bleibt.
  assert.equal((await poll({ license: pro30, errors: [{ id: 'x', ts: 'nie', type: '' }] })).j.errorsAck, 4);
  // Neue Datenbank auf der Anlage: Cursor zurück, kleine ids werden wieder angenommen.
  assert.equal((await poll({ license: pro30, errorsReset: true, errors: [e(1, 'eos_sync_failed')] })).j.errorsAck, 1);
  // Fremdes Konto sieht nichts.
  const other = await p.call('/api/account', { method: 'POST', body: { name: 'Andere GmbH', password: 'geheim12345' } });
  assert.equal((await p.call(`/api/pairings/${AID}/errors`, { cookie: other.cookie })).status, 404);
});

// Server-Stand 21.10.2026: signierte Keygen-Schlüssel sind ~530 Zeichen lang.
test('Lizenzschlüssel: echte signierte Länge (~530 Zeichen) geht, über 4096 nicht', async (t) => {
  const { cmd } = await pairedAppliance(t);
  const signed = 'key/' + 'A'.repeat(440) + '.' + 'B'.repeat(86);
  const ok = await cmd('license_activate', { key: signed });
  assert.equal(ok.status, 200, ok.text);
  assert.equal((await cmd('license_activate', { key: 'k'.repeat(4097) })).status, 400);
});

// Christin 2026-11-29: Für die Lizenzstufe zählt nur die Zahl vor dem Komma (wie in DVhub).
test('Größenprüfung: nur volle kWp zählen, die Eingabe behält zwei Nachkommastellen', async (t) => {
  const { poll, view, p, cookie } = await pairedAppliance(t, 24.99);
  const xs = { ...pro30, maxKwp: 24, systemKwp: 24.99 };
  await poll({ license: xs, status: { soc: 50 } });
  assert.equal((await view()).sizeKwp, 24.99);
  assert.equal((await view()).license.systemKwp, 24.99);
  assert.deepEqual((await view()).sizeCheck, { ok: true, maxKwp: 24 });
  for (const [sizeKwp, expected] of [
    [24.2, { ok: true, maxKwp: 24 }],
    [25, { ok: false, reason: 'size_exceeds_license', sizeKwp: 25, maxKwp: 24 }],
    [24.96, { ok: true, maxKwp: 24 }]
  ]) {
    await p.call(`/api/pairings/${AID}/rename`, { method: 'POST', cookie, body: { sizeKwp } });
    assert.deepEqual((await view()).sizeCheck, expected, `${sizeKwp} kWp`);
  }
});

// Christin 2026-11-29: Ist die Lizenz gültig und nur die Anlage zu groß, gehen
// Fern-Support und Update-Suche. Maßgeblich ist supportEligible von der Anlage.
const tooBig = { proActive: false, status: 'active', maxKwp: 24, systemKwp: 25.2, capacityOk: false };
const measured = { ...tooBig, systemKwp: 20, capacityOk: true };
const LIZENZ = 'lizenz_erforderlich';
const UPDATE = 'dvhub_update_erforderlich';
const REMOTE_CASES = [
  // [Fall, Meldung der Anlage, erwarteter Grund (null = erlaubt)]
  ['neue Box: eingetragene Anlage zu groß', { ...tooBig, supportEligible: true }, null],
  ['neue Box: gemessene Leistung zu hoch, Frist vorbei', { ...measured, supportEligible: true }, null],
  ['neue Box: Pro aktiv', { ...pro30, supportEligible: true }, null],
  ['neue Box: zu groß und Lizenz an anderer Box', { ...tooBig, supportEligible: false }, LIZENZ],
  ['neue Box: Lizenz abgelaufen', { ...tooBig, status: 'expired', supportEligible: false }, LIZENZ],
  ['neue Box: keine Lizenz', { ...noPro, supportEligible: false }, LIZENZ],
  ['alte Box: Pro aktiv', pro30, null],
  ['alte Box: Anlage zu groß', tooBig, UPDATE],
  ['alte Box: Anlage zu groß, Kulanz', { ...tooBig, status: 'grace' }, UPDATE],
  ['alte Box: Anlage zu groß, Ablauf nur offline', { ...tooBig, status: 'expired_offline' }, UPDATE],
  ['alte Box: gemessene Leistung zu hoch', measured, UPDATE],
  ['alte Box: Lizenz offline nicht prüfbar', { ...tooBig, status: 'unverified_offline' }, LIZENZ],
  ['alte Box: Lizenz abgelaufen und zu groß', { ...tooBig, status: 'expired' }, LIZENZ],
  ['alte Box: gesperrt', { ...tooBig, status: 'suspended' }, LIZENZ],
  ['alte Box: keine Lizenz', noPro, LIZENZ],
  ['Feld ist kein Boolean', { ...tooBig, supportEligible: 'true' }, UPDATE],
];

test('Fern-Support und Update-Suche: neue und alte Boxen, gültige und ungültige Lizenzen', async (t) => {
  const { p, cookie, poll, view, cmd } = await pairedAppliance(t);
  const support = { allowTunnel: false, pubkey: null, fingerprint: null, capable: true };
  for (const [label, license, expected] of REMOTE_CASES) {
    await poll({ license, support, status: null });
    const v = await view();
    assert.equal(v.remoteBlocked, expected, label);
    for (const type of ['open_tunnel', 'updates_check']) {
      const r = await cmd(type);
      assert.deepEqual([r.status, r.j.error ?? null], expected ? [409, expected] : [200, null], `${label}: ${type}`);
    }
    // support-open: kommt an der Lizenz vorbei, aber nie an der Freigabe des Kunden.
    const open = await p.call(`/api/pairings/${AID}/support-open`, { method: 'POST', cookie, body: {} });
    assert.deepEqual([open.status, open.j.error], [409, expected || 'kunde_hat_fernsupport_nicht_erlaubt'], `${label}: support-open`);
    for (const [type, args] of [['close_tunnel'], ['license_activate', { key: 'DVHUB-PRO-ABCD' }]]) {
      assert.equal((await cmd(type, args)).status, 200, `${label}: ${type} geht immer`);
    }
  }
});

test('Box auf eine alte Version zurückgesetzt: die frühere Support-Meldung zählt nicht mehr', async (t) => {
  const { poll, view, cmd } = await pairedAppliance(t);
  await poll({ license: { ...tooBig, supportEligible: true }, status: null });
  assert.equal((await cmd('updates_check')).status, 200);
  await poll({ license: tooBig, status: null });
  assert.equal((await view()).license.supportEligible, null);
  assert.equal((await cmd('open_tunnel')).j.error, UPDATE);
});

// Die Texte aus app.js ohne Browser: nur die beiden reinen Bausteine laden.
function loadLicenseText() {
  const src = fs.readFileSync(path.join(import.meta.dirname, '..', 'public', 'app.js'), 'utf8');
  const part = (re) => { const m = re.exec(src); assert.ok(m, `app.js: ${re} nicht gefunden`); return m[0]; };
  return vm.runInNewContext([
    part(/const fmtNum = .*;/),
    part(/const REMOTE_LICENSE_HINT = \{[\s\S]*?\n\};/),
    part(/function licenseText\([\s\S]*?\n\}/),
    '({ licenseText, REMOTE_LICENSE_HINT })',
  ].join('\n'));
}

test('Anzeige: je Fall ein klarer Text (Support möglich, erst aktualisieren, keine Lizenz)', () => {
  const { licenseText, REMOTE_LICENSE_HINT } = loadLicenseText();
  const declared = licenseText({ ...tooBig, supportEligible: true }, null);
  assert.match(declared, /Lizenz gültig · bis 24 kWp, aber die Anlage ist größer als die Lizenz/);
  assert.match(declared, /Fern-Support und Update-Suche sind möglich, Pro-Funktionen und Live-Werte sind gesperrt/);
  assert.match(licenseText({ ...measured, supportEligible: true }, null), /gemessene PV-Leistung ist höher.*Fern-Support und Update-Suche sind möglich/);
  for (const lic of [tooBig, measured]) {
    const text = licenseText(lic, UPDATE);
    assert.match(text, /DVhub zuerst direkt auf der Box.*aktualisieren.*Einstellungen → System → Updates/);
    assert.doesNotMatch(text, /sind möglich/);
  }
  assert.match(licenseText({ ...tooBig, supportEligible: false }, LIZENZ), /^Keine gültige Pro-Lizenz/);
  assert.match(licenseText(pro30, null), /^Lizenz: Pro · bis 30 kWp/);
  for (const code of [LIZENZ, UPDATE]) assert.ok(REMOTE_LICENSE_HINT[code], `Hinweis zu ${code}`);
});

test('Karte: Fern-Support und Update-Suche hängen an ap-remote, Live-Werte an ap-pro', () => {
  const html = fs.readFileSync(path.join(import.meta.dirname, '..', 'public', 'index.html'), 'utf8');
  for (const cls of ['ap-support', 'tunnelOpen', 'tunnelClose', 'loadUpdates']) {
    const m = new RegExp(`class="([^"]*\\b${cls}\\b[^"]*)"`).exec(html);
    assert.match(m[1], /\bap-remote\b/, cls);
    assert.doesNotMatch(m[1], /\bap-pro\b/, cls);
  }
  assert.match(html, /class="chips ap-pro"/);
});
