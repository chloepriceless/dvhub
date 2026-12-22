// installer-portal/test/e2e-real-dvhub.test.js — echtes End-to-End:
// ECHTER DVhub-Prozess (dvhub/server.js, Boot-Rezept aus .claude/skills/verify)
// ↔ ECHTER Portal-Prozess (installer-portal/server.js), alles über HTTP.
//
// Deckt beide Kopplungswege ab:
//   Pull (NAT):  Code im Portal → Kunde koppelt in DVhub → Freigabe → Poll →
//                Kommandos (inkl. Freigabe-Gate Tunnel) → Schalter aus →
//                Trennen gibt die Anlage im Portal frei.
//   Push:        Portal registriert Zertifikat bei DVhub → Kunde bestätigt
//                Code → Portal-Login per Signatur → Status → Tunnel-Gate →
//                Widerruf sperrt sofort.
//
// DVhub bootet ohne Postgres/EOS/Hardware (Telemetrie „store DISABLED“).
// Poll-Takt per DV_INSTALLER_POLL_MS auf 400 ms verkürzt.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import { spawn } from 'node:child_process';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const APPLIANCE_ID = 'e2e-real-appliance-01';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => resolve(port)); });
    s.on('error', reject);
  });
}

async function call(url, { method = 'GET', body, cookie } = {}) {
  const res = await fetch(url, {
    method,
    headers: { ...(body ? { 'content-type': 'application/json' } : {}), ...(cookie ? { cookie } : {}) },
    body: body ? JSON.stringify(body) : undefined,
  });
  const text = await res.text();
  let j = null;
  try { j = JSON.parse(text); } catch { /* non-JSON */ }
  return { status: res.status, j, text, cookie: (res.headers.get('set-cookie') || '').split(';')[0] };
}

async function waitFor(fn, { timeoutMs = 15000, stepMs = 150, what = 'Bedingung' } = {}) {
  const t0 = Date.now();
  let last;
  while (Date.now() - t0 < timeoutMs) {
    last = await fn();
    if (last) return last;
    await sleep(stepMs);
  }
  throw new Error(`Timeout: ${what}`);
}

function startProc(args, env, logFile) {
  const out = fs.openSync(logFile, 'w');
  return spawn(process.execPath, args, { env: { ...process.env, ...env }, stdio: ['ignore', out, out] });
}

for (const apiToken of ['e2e-api-token-0123456789abcdef', '']) {
test(`E2E echter DVhub ↔ echtes Portal (${apiToken ? 'mit' : 'OHNE'} apiToken): Pull + Push inkl. Schutzmechanismen`, { timeout: 120_000 }, async (t) => {
  const rig = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-e2e-real-'));
  fs.mkdirSync(path.join(rig, 'etc', 'hersteller'), { recursive: true });
  fs.mkdirSync(path.join(rig, 'data'));
  fs.mkdirSync(path.join(rig, 'portal'));
  fs.writeFileSync(path.join(rig, 'data', 'appliance-id'), APPLIANCE_ID);
  // Aktive Pro-Lizenz wie im e2e-Lauf von ci.yml (Dev-Bypass, Wegwerf-Verzeichnis):
  // ohne Lizenz darf das Portal nur eine Lizenz einspielen, Status/Tunnel erst mit.
  // last_check_ok_at: unsignierte Schlüssel gelten nur 14 Tage nach der letzten
  // erfolgreichen Online-Prüfung (Strix L-0001) — ohne Zeitstempel wäre der
  // Bypass sofort „unverified_offline“ und die Anlage schickte keinen Status.
  fs.writeFileSync(path.join(rig, 'data', 'license_state.json'), JSON.stringify({ status: 'active', license_key: 'e2e-dev-bypass', last_check_ok_at: new Date().toISOString() }));
  fs.copyFileSync(path.join(ROOT, 'dvhub', 'hersteller', 'victron.json'), path.join(rig, 'etc', 'hersteller', 'victron.json'));
  const dvPort = await freePort();
  const portalPort = await freePort();
  fs.writeFileSync(path.join(rig, 'etc', 'config.json'), JSON.stringify({
    manufacturer: 'victron', httpPort: dvPort, httpsPort: 0,
    apiToken,
    victron: { host: '127.0.0.1' },
    licensing: { keygenAccount: '' }, // kein Online-Nachprüfen des Dev-Bypass
  }));

  const dvProc = startProc([path.join(ROOT, 'dvhub', 'server.js')], {
    DV_APP_CONFIG: path.join(rig, 'etc', 'config.json'),
    DV_DATA_DIR: path.join(rig, 'data'),
    DV_INSTALLER_POLL_MS: '400',
    NODE_ENV: 'test',
  }, path.join(rig, 'dvhub.log'));
  const portalProc = startProc([path.join(ROOT, 'installer-portal', 'server.js')], {
    PORT: String(portalPort), DATA_DIR: path.join(rig, 'portal'), ALLOW_SELF_REGISTER: '1',
  }, path.join(rig, 'portal.log'));
  t.after(() => {
    dvProc.kill('SIGKILL');
    portalProc.kill('SIGKILL');
    if (!process.env.KEEP_RIG) fs.rmSync(rig, { recursive: true, force: true });
    else console.log('Rig:', rig);
  });

  const dv = (p) => `http://127.0.0.1:${dvPort}${p}`;
  const pv = (p) => `http://127.0.0.1:${portalPort}${p}`;
  await waitFor(async () => { try { return (await fetch(dv('/healthz'))).ok; } catch { return false; } },
    { timeoutMs: 30000, what: 'DVhub bootet' });
  await waitFor(async () => { try { return (await fetch(pv('/'))).ok; } catch { return false; } },
    { what: 'Portal bootet' });
  // Kunden-Aktionen wie aus der eigenen UI: CSRF-Nonce aus GET /settings mitschicken.
  const custPost = async (p, body) => {
    const n = await call(dv('/api/installer/settings'));
    return call(dv(p), { method: 'POST', body: { ...body, uiToken: n.j.uiToken } });
  };

  // ── 0) Ab Werk: Portal aus, WAN-Register gesperrt ──────────────────────────
  const s0 = await call(dv('/api/installer/settings'));
  assert.equal(s0.status, 200, s0.text);
  assert.deepEqual([s0.j.enabled, s0.j.allowTunnel, s0.j.allowUpdates], [false, false, false]);
  const list0 = await call(dv('/api/installer/list'));
  assert.equal(list0.j.applianceId, APPLIANCE_ID, 'Appliance-ID auch bei ausgeschaltetem Portal sichtbar');

  // ── 1) Portal-Konto ────────────────────────────────────────────────────────
  const acct = await call(pv('/api/account'), { method: 'POST', body: { name: 'Solar Meier', company: 'SM GmbH', password: 'test1234ab' } });
  assert.equal(acct.status, 201, acct.text);
  const cookie = acct.cookie;
  // Path-Traversal-Name landet NICHT außerhalb eines eigenen Key-Verzeichnisses
  const evil = await call(pv('/api/account'), { method: 'POST', body: { name: '../keys/x', password: 'test1234ab' } });
  assert.equal(evil.status, 201);
  const keyDirs = fs.readdirSync(path.join(rig, 'portal', 'keys'));
  assert.ok(keyDirs.every((d) => /^acct-[a-f0-9]{16}$/.test(d)), `nur opake Key-Ordner: ${keyDirs}`);

  // Kaputter Host-Header darf das Portal nicht abschießen
  const rawResp = await new Promise((resolve) => {
    const sock = net.connect(portalPort, '127.0.0.1', () => sock.write('GET /api/me HTTP/1.1\r\nHost: [\r\nConnection: close\r\n\r\n'));
    let buf = '';
    sock.on('data', (d) => { buf += d; });
    sock.on('end', () => resolve(buf));
    sock.on('error', () => resolve(buf));
  });
  assert.match(rawResp, /^HTTP\/1\.1 (400|401) /, rawResp.slice(0, 80));
  assert.ok((await fetch(pv('/'))).ok, 'Portal lebt nach kaputtem Host-Header');

  // SSRF: Anlagen-URL mit Pfad/Query wird abgewiesen
  for (const u of [`${dv('')}/api/admin/service/restart?`, `${dv('')}/x`, `http://user:pw@127.0.0.1:${dvPort}`, 'file:///etc/passwd']) {
    const r = await call(pv('/api/appliances'), { method: 'POST', cookie, body: { url: u } });
    assert.equal(r.status, 400, `${u} → ${r.text}`);
  }

  // ════════════════ PULL-MODELL ════════════════
  const pr = await call(pv('/api/pairings'), { method: 'POST', cookie, body: { applianceId: APPLIANCE_ID } });
  assert.equal(pr.status, 201, pr.text);
  const code = pr.j.pairing.code;

  // Fremder Installateur darf die laufende Kopplung nicht überschreiben
  const other = await call(pv('/api/account'), { method: 'POST', body: { name: 'Konkurrenz', password: 'test1234ab' } });
  const steal = await call(pv('/api/pairings'), { method: 'POST', cookie: other.cookie, body: { applianceId: APPLIANCE_ID } });
  assert.equal(steal.status, 409, steal.text);

  // Falscher Code → Fehlversuch; Kunde koppelt dann mit richtigem Code
  const wrongCode = code === '000000' ? '000001' : '000000';
  // CSRF: ohne Nonce (fremde Webseite) keine Kopplung
  const csrf = await call(dv('/api/installer/client/pair'), { method: 'POST', body: { portalUrl: pv(''), pairingCode: code } });
  assert.equal(csrf.status, 403, csrf.text);
  assert.equal(csrf.j.error, 'ui_token_required');
  const bad = await custPost('/api/installer/client/pair', { portalUrl: pv(''), pairingCode: wrongCode });
  assert.equal(bad.status, 403, bad.text);
  assert.equal(bad.j.error, 'pairing_code_mismatch');
  const claim = await custPost('/api/installer/client/pair', { portalUrl: pv(''), pairingCode: code, name: 'Testhof' });
  assert.equal(claim.status, 200, claim.text);
  assert.equal(claim.j.status, 'requested');
  const s1 = await call(dv('/api/installer/settings'));
  assert.equal(s1.j.enabled, true, 'Kopplung starten schaltet den Portal-Zugang ein');

  // Freigabe → Poll kommt mit Live-Status an
  const acc = await call(pv(`/api/pairings/${APPLIANCE_ID}/accept`), { method: 'POST', cookie });
  assert.equal(acc.status, 200, acc.text);
  const seen = await waitFor(async () => {
    const r = await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie });
    return r.j?.pairing?.seenAt ? r.j.pairing : null;
  }, { what: 'erster Poll nach Freigabe' });
  assert.ok(seen.lastStatus && 'soc' in seen.lastStatus, JSON.stringify(seen.lastStatus));
  const cst = await call(dv('/api/installer/client/status'));
  assert.equal(cst.j.paired, true);
  assert.equal(cst.j.approved, true);

  // Kommando ohne Kunden-Freigabe: Tunnel öffnen wird abgewiesen
  const q1 = await call(pv(`/api/pairings/${APPLIANCE_ID}/command`), { method: 'POST', cookie, body: { type: 'open_tunnel', args: { ttlMin: 15 } } });
  const r1 = await waitFor(async () => {
    const r = await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie });
    return r.j.pairing.results[q1.j.commandId] || null;
  }, { what: 'Ergebnis open_tunnel' });
  assert.equal(r1.ok, false);
  assert.equal(r1.result.error, 'tunnel_not_permitted');

  // Tunnel schließen läuft immer — echt gegen die Loopback-Route der Anlage
  const q2 = await call(pv(`/api/pairings/${APPLIANCE_ID}/command`), { method: 'POST', cookie, body: { type: 'close_tunnel' } });
  const r2 = await waitFor(async () => {
    const r = await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie });
    return r.j.pairing.results[q2.j.commandId] || null;
  }, { what: 'Ergebnis close_tunnel' });
  assert.notEqual(r2.status, 401, `Loopback-Auth muss greifen: ${JSON.stringify(r2)}`);
  assert.notEqual(r2.status, 0, `Loopback erreichbar: ${JSON.stringify(r2)}`);

  // Mit Kunden-Freigabe: open_tunnel erreicht die echte Tunnel-Route. Im Rig
  // ist kein Relay provisioniert → 409 — aber eben NICHT 403 (Auth/Nonce).
  const allow = await custPost('/api/installer/settings', { allowTunnel: true });
  assert.equal(allow.status, 200, allow.text);
  const q3 = await call(pv(`/api/pairings/${APPLIANCE_ID}/command`), { method: 'POST', cookie, body: { type: 'open_tunnel', args: { ttlMin: 5 } } });
  const r3 = await waitFor(async () => {
    const r = await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie });
    return r.j.pairing.results[q3.j.commandId] || null;
  }, { what: 'Ergebnis open_tunnel mit Freigabe' });
  assert.notEqual(r3.status, 403, `Tunnel-Route muss Auth akzeptieren: ${JSON.stringify(r3)}`);
  assert.notEqual(r3.result?.error, 'tunnel_not_permitted');
  const deny = await call(dv('/api/installer/settings'), { method: 'POST', body: { allowTunnel: false } });
  assert.equal(deny.status, 200, 'Ausschalten geht ohne Nonce');

  // Schalter aus → Anlage meldet sich nicht mehr
  const off = await call(dv('/api/installer/settings'), { method: 'POST', body: { enabled: false } });
  assert.equal(off.status, 200, off.text);
  await sleep(600); // evtl. laufenden Poll auslaufen lassen
  const before = (await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie })).j.pairing.seenAt;
  await sleep(1500);
  const after = (await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie })).j.pairing.seenAt;
  assert.equal(after, before, 'kein Poll bei ausgeschaltetem Portal');

  // Wieder an → Polls laufen weiter; dann Trennen → Portal gibt Anlage frei
  await custPost('/api/installer/settings', { enabled: true });
  await waitFor(async () => (await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie })).j.pairing.seenAt !== after,
    { what: 'Poll nach Wieder-Einschalten' });
  const disc = await call(dv('/api/installer/client/disconnect'), { method: 'POST' });
  assert.equal(disc.status, 200);
  await waitFor(async () => (await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie })).status === 404,
    { what: 'Portal löscht Kopplung nach Trennen' });
  assert.equal((await call(dv('/api/installer/client/status'))).j.paired, false);

  // ════════════════ PUSH-MODELL ════════════════
  const ap = await call(pv('/api/appliances'), { method: 'POST', cookie, body: { url: dv(''), name: 'Testhof direkt' } });
  assert.equal(ap.status, 201, ap.text);
  const apId = ap.j.appliance.id;
  const { installerId, pairingCode } = ap.j.appliance;
  assert.match(pairingCode, /^\d{6}$/);

  // Vor der Bestätigung durch den Kunden: kein Login möglich
  const early = await call(pv(`/api/appliances/${apId}/try-pair`), { method: 'POST', cookie });
  assert.equal(early.j.paired, false);

  const conf = await custPost('/api/installer/confirm', { installerId, pairingCode });
  assert.equal(conf.status, 200, conf.text);
  const tp = await call(pv(`/api/appliances/${apId}/try-pair`), { method: 'POST', cookie });
  assert.equal(tp.j.paired, true, tp.text);

  const st = await call(pv(`/api/appliances/${apId}/status`), { cookie });
  assert.equal(st.status, 200, st.text);
  assert.ok(st.j.compact, 'kompakter Status über Signatur-Session');

  // Historie: der Aufruf erreicht die Historie-Route von DVhub. Die Anlage hat
  // eine Pro-Lizenz → view=month passiert das Pro-Gate; im Rig gibt es keinen
  // Telemetrie-Store, also 503 von genau dieser Route (nicht 403/404).
  const hist = await call(pv(`/api/appliances/${apId}/history?view=month&date=2026-08-01`), { cookie });
  assert.equal(hist.status, 503, `Historie-Route erreicht: ${hist.text}`);
  assert.equal(hist.j.error, 'internal telemetry store disabled');

  const tOpen = await call(pv(`/api/appliances/${apId}/tunnel/open`), { method: 'POST', cookie, body: { ttlMin: 15 } });
  assert.equal(tOpen.status, 403, tOpen.text);
  assert.equal(tOpen.j.error, 'tunnel_not_permitted');
  const uApply = await call(pv(`/api/appliances/${apId}/updates/apply`), { method: 'POST', cookie, body: {} });
  assert.equal(uApply.status, 403, uApply.text);
  assert.equal(uApply.j.error, 'updates_not_permitted');

  // Widerruf durch den Kunden → Portal kommt sofort nicht mehr rein
  const rev = await call(dv('/api/installer/revoke'), { method: 'POST', body: { installerId } });
  assert.equal(rev.status, 200, rev.text);
  const st2 = await call(pv(`/api/appliances/${apId}/status`), { cookie });
  assert.equal(st2.status, 403, `nach Widerruf gesperrt: ${st2.text}`);
  assert.equal(st2.j.error, 'zugang_vom_kunden_widerrufen');

  // Schalter aus → WAN-Register liefert 503
  await call(dv('/api/installer/settings'), { method: 'POST', body: { enabled: false } });
  const ap2 = await call(pv('/api/appliances'), { method: 'POST', cookie, body: { url: dv('') } });
  assert.equal(ap2.status, 502);
  assert.equal(ap2.j.error, 'installer_portal_disabled');

  // Allgemeines Settings-Speichern (veralteter Entwurf mit Portal AN) darf den
  // ausgeschalteten Fernzugang NICHT wieder einschalten.
  const cfgNow = await call(dv('/api/config'));
  assert.equal(cfgNow.status, 200, cfgNow.text);
  const stale = { ...cfgNow.j.config, installerPortal: { enabled: true, allowTunnel: true, allowUpdates: true } };
  const save = await call(dv('/api/config'), { method: 'POST', body: { config: stale } });
  assert.equal(save.status, 200, save.text);
  const sEnd = await call(dv('/api/installer/settings'));
  assert.deepEqual([sEnd.j.enabled, sEnd.j.allowTunnel, sEnd.j.allowUpdates], [false, false, false]);
});
}

// Christin 29.11.2026: gültige Lizenz bis 24 kWp, eingetragen sind 25,2 kWp.
// Pro ist gesperrt, Fern-Support und Update-Suche gehen trotzdem; ohne gültige
// Lizenz geht beides nicht. Das Rig hat kein Relay und keine Dienst-Aktionen:
// Der Tunnel scheitert mit 409, die Update-Suche mit „service actions
// disabled“. Beides kommt von den echten Routen hinter der Lizenzprüfung.
for (const licensed of [true, false]) {
test(`E2E Anlage größer als die Lizenz (${licensed ? 'Lizenz gültig' : 'Lizenz gesperrt'})`, { timeout: 120_000 }, async (t) => {
  const rig = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-e2e-size-'));
  for (const d of ['etc/hersteller', 'data', 'portal']) fs.mkdirSync(path.join(rig, d), { recursive: true });
  fs.writeFileSync(path.join(rig, 'data', 'appliance-id'), APPLIANCE_ID);
  fs.writeFileSync(path.join(rig, 'data', 'license_state.json'), JSON.stringify({
    status: licensed ? 'active' : 'suspended', license_key: 'e2e-dev-bypass', last_check_ok_at: new Date().toISOString(), online_max_kwp: 24,
  }));
  fs.copyFileSync(path.join(ROOT, 'dvhub', 'hersteller', 'victron.json'), path.join(rig, 'etc', 'hersteller', 'victron.json'));
  const dvPort = await freePort();
  const portalPort = await freePort();
  fs.writeFileSync(path.join(rig, 'etc', 'config.json'), JSON.stringify({
    manufacturer: 'victron', httpPort: dvPort, httpsPort: 0, apiToken: 'e2e-api-token-0123456789abcdef',
    victron: { host: '127.0.0.1' }, licensing: { keygenAccount: '' },
    userEnergyPricing: { pvPlants: [{ kwp: 25.2, commissionedAt: '2025-01-01' }] },
  }));
  const dvProc = startProc([path.join(ROOT, 'dvhub', 'server.js')], {
    DV_APP_CONFIG: path.join(rig, 'etc', 'config.json'), DV_DATA_DIR: path.join(rig, 'data'),
    DV_INSTALLER_POLL_MS: '400', NODE_ENV: 'test', DV_ENABLE_SERVICE_ACTIONS: '0',
  }, path.join(rig, 'dvhub.log'));
  const portalProc = startProc([path.join(ROOT, 'installer-portal', 'server.js')], {
    PORT: String(portalPort), DATA_DIR: path.join(rig, 'portal'), ALLOW_SELF_REGISTER: '1', APPLIANCE_RATE_PER_MIN: '1000',
  }, path.join(rig, 'portal.log'));
  t.after(() => {
    dvProc.kill('SIGKILL');
    portalProc.kill('SIGKILL');
    fs.rmSync(rig, { recursive: true, force: true });
  });
  const dv = (p) => `http://127.0.0.1:${dvPort}${p}`;
  const pv = (p) => `http://127.0.0.1:${portalPort}${p}`;
  await waitFor(async () => { try { return (await fetch(dv('/healthz'))).ok; } catch { return false; } }, { timeoutMs: 30000, what: 'DVhub bootet' });
  await waitFor(async () => { try { return (await fetch(pv('/'))).ok; } catch { return false; } }, { what: 'Portal bootet' });
  const custPost = async (p, body) => {
    const n = await call(dv('/api/installer/settings'));
    return call(dv(p), { method: 'POST', body: { ...body, uiToken: n.j.uiToken } });
  };

  // ── Pull: koppeln, freigeben, Kommandos ───────────────────────────────────
  const { cookie } = await call(pv('/api/account'), { method: 'POST', body: { name: 'Solar Meier', password: 'test1234ab' } });
  const pr = await call(pv('/api/pairings'), { method: 'POST', cookie, body: { applianceId: APPLIANCE_ID } });
  const claim = await custPost('/api/installer/client/pair', { portalUrl: pv(''), pairingCode: pr.j.pairing.code });
  assert.equal(claim.status, 200, claim.text);
  await call(pv(`/api/pairings/${APPLIANCE_ID}/accept`), { method: 'POST', cookie });
  const view = async () => (await call(pv(`/api/pairings/${APPLIANCE_ID}`), { cookie })).j.pairing;
  const seen = await waitFor(async () => { const v = await view(); return v.seenAt && v.support ? v : null; }, { what: 'erster Poll' });
  assert.deepEqual([seen.license.proActive, seen.license.supportEligible, seen.license.capacityOk, seen.license.systemKwp, seen.license.maxKwp],
    [false, licensed, false, 25.2, 24]);
  assert.equal(seen.lastStatus, null, 'keine Live-Werte ohne Pro');
  assert.equal(seen.remoteBlocked, licensed ? null : 'lizenz_erforderlich');
  const command = async (type) => {
    const q = await call(pv(`/api/pairings/${APPLIANCE_ID}/command`), { method: 'POST', cookie, body: { type } });
    if (q.status !== 200) return { status: q.status, error: q.j.error };
    const r = await waitFor(async () => (await view()).results[q.j.commandId], { what: `Ergebnis ${type}` });
    return { status: r.status, error: r.result?.error };
  };
  if (licensed) {
    assert.deepEqual(await command('open_tunnel'), { status: 403, error: 'tunnel_not_permitted' });
    await custPost('/api/installer/settings', { allowTunnel: true });
    const open = await command('open_tunnel');
    assert.equal(open.status, 409, JSON.stringify(open));
    assert.notEqual(open.error, 'license_required');
    assert.deepEqual(await command('updates_check'), { status: 403, error: 'service actions disabled' });
  } else {
    await custPost('/api/installer/settings', { allowTunnel: true });
    for (const type of ['open_tunnel', 'updates_check']) {
      assert.deepEqual(await command(type), { status: 409, error: 'lizenz_erforderlich' });
    }
  }
  assert.notEqual((await command('close_tunnel')).error, 'license_required');
  await call(dv('/api/installer/settings'), { method: 'POST', body: { allowTunnel: false } });

  // ── Push (WAN-Schnittstelle) ──────────────────────────────────────────────
  const ap = (await call(pv('/api/appliances'), { method: 'POST', cookie, body: { url: dv('') } })).j.appliance;
  await custPost('/api/installer/confirm', { installerId: ap.installerId, pairingCode: ap.pairingCode });
  assert.equal((await call(pv(`/api/appliances/${ap.id}/try-pair`), { method: 'POST', cookie })).j.paired, true);
  const push = async (method, p) => {
    const r = await call(pv(`/api/appliances/${ap.id}${p}`), { method, cookie, ...(method === 'POST' ? { body: {} } : {}) });
    return [r.status, r.j?.error ?? null];
  };
  const denied = [403, 'license_required'];
  assert.deepEqual(await push('GET', '/status'), denied);
  assert.deepEqual(await push('GET', '/history?view=day'), denied);
  assert.deepEqual(await push('POST', '/tunnel/open'), licensed ? [403, 'tunnel_not_permitted'] : denied);
  assert.deepEqual(await push('POST', '/updates/apply'), licensed ? [403, 'updates_not_permitted'] : denied);
  assert.deepEqual(await push('GET', '/updates'), licensed ? [403, 'service actions disabled'] : denied);
  assert.equal((await push('GET', '/tunnel/status'))[0], licensed ? 200 : 403);

  // Pro-Funktionen bleiben auf der Box in beiden Fällen gesperrt.
  const month = await call(dv('/api/history/summary?view=month&date=2026-08-01'));
  assert.deepEqual([month.status, month.j.error], [403, 'pro_required']);
  assert.equal(month.j.reason, licensed ? 'capacity_exceeded' : undefined);
});
}
