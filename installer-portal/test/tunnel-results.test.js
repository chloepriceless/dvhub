// test/tunnel-results.test.js — Befehl und feste Codes zu jeder Antwort (M31a). Echter Portal-Server, per Vorab-Skript nur
// an 127.0.0.1 gebunden (vor der ersten Anfrage mit lsof geprüft). Kopplung als Testdatei.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import crypto from 'node:crypto';
import { spawn, spawnSync } from 'node:child_process';

const SERVER = path.join(import.meta.dirname, '..', 'server.js');
const TOKEN = 'test-token-m31a';
const SECRET = 'TESTGEHEIM-LIZENZSCHLUESSEL';

async function portal(t, pairing) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-portal-'));
  fs.writeFileSync(path.join(dir, 'bind.cjs'), "const net=require('net');const l=net.Server.prototype.listen;net.Server.prototype.listen=function(p,cb){return l.call(this,{port:p,host:'127.0.0.1'},cb);};");
  fs.writeFileSync(path.join(dir, 'pairings.json'), JSON.stringify({ 'box-1': { applianceId: 'box-1', status: 'approved', acct: 'a', createdAt: new Date().toISOString(),
    applianceTokenHash: crypto.createHash('sha256').update(TOKEN).digest('hex'), ...pairing } }));
  const port = await new Promise((r) => { const s = net.createServer(); s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)); }); });
  let log = '';
  const proc = spawn(process.execPath, ['--require', path.join(dir, 'bind.cjs'), SERVER], { env: { PATH: process.env.PATH, HOME: dir, PORT: String(port), DATA_DIR: dir }, stdio: ['ignore', 'pipe', 'pipe'] });
  proc.stdout.on('data', (d) => { log += d; }); proc.stderr.on('data', (d) => { log += d; });
  t.after(() => { proc.kill('SIGKILL'); fs.rmSync(dir, { recursive: true, force: true }); });
  for (let i = 0; i < 200 && !log.includes('localhost:'); i += 1) await new Promise((r) => setTimeout(r, 50));
  const ls = spawnSync('lsof', ['-nP', '-a', '-p', String(proc.pid), '-iTCP', '-sTCP:LISTEN'], { encoding: 'utf8' });
  if (ls.error?.code !== 'ENOENT') {
    assert.match(ls.stdout, new RegExp(`127\\.0\\.0\\.1:${port} `), `nicht an 127.0.0.1: ${ls.stdout}${log}`);
    assert.ok(!/\*:|\[::\]|0\.0\.0\.0/.test(ls.stdout), ls.stdout);
  }
  const post = async (p, body) => {
    const r = await fetch(`http://127.0.0.1:${port}${p}`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-appliance-token': TOKEN }, body: JSON.stringify({ applianceId: 'box-1', ...body }) });
    return { status: r.status, json: await r.json() };
  };
  return { post, pr: () => JSON.parse(fs.readFileSync(path.join(dir, 'pairings.json'), 'utf8'))['box-1'] };
}

test('Portal merkt sich den Befehlstyp zur Antwort, nie args, und übernimmt nur erlaubte Codes', async (t) => {
  const p = await portal(t, { commands: [
    { id: 'aa01', type: 'open_tunnel', args: { ttlMin: 30, shellPort: 49120, webPort: 49121 } },
    { id: 'aa02', type: 'license_activate', args: { key: SECRET } },
    { id: 'aa03', type: 'open_tunnel', args: { ttlMin: 30 } },
  ] });
  const poll = await p.post('/api/poll', {});
  assert.equal(poll.json.commands.length, 3);
  assert.ok(!JSON.stringify(p.pr()).includes(SECRET), 'nach der Ausgabe kein Lizenzschlüssel mehr in der Datei');
  await p.post('/api/command-result', { results: [
    { id: 'aa01', type: 'close_tunnel', ok: false, status: 400, result: { ok: false, error: 'write_failed', detail: 'disk_full' } },
    { id: 'aa02', ok: true, status: 200, result: { ok: true } },
    { id: 'aa03', ok: false, status: 409, result: { ok: false, error: 'spawn_failed', detail: "ENOSPC: open '/var/lib/geheimer/pfad'" } },
    { id: 'fremd', ok: true, status: 200, result: { ok: true } },
  ] });
  const r = p.pr().results;
  assert.deepEqual(Object.keys(r), ['aa01', 'aa02', 'aa03']);
  assert.deepEqual([r.aa01.type, r.aa02.type, r.aa03.type], ['open_tunnel', 'license_activate', 'open_tunnel'], 'Typ kommt vom Portal, nicht von der Box');
  assert.equal(r.aa01.result.detail, 'disk_full');
  assert.equal(r.aa03.result.detail, 'unknown');
  assert.ok(!JSON.stringify(p.pr()).includes('/var/lib'), 'kein Pfad gespeichert');
});

const FREE = "ENOSPC: open '/var/lib/geheimer/pfad' 10.11.12.13";
test('alte Einträge: freier Text verschwindet aus der Datei, Befehl bleibt „unbekannt“, andere Befehle bleiben ganz', async (t) => {
  const p = await portal(t, {
    commands: [], issued: ['alt1', 'neu1'], issuedMeta: { neu1: { type: 'updates_check', at: '2026-11-29T10:00:00Z' } },
    results: { alt0: { ok: false, status: 409, at: '2026-11-21T10:00:00Z', result: { ok: false, error: 'spawn_failed', detail: FREE, status: { lastError: FREE } } } },
    support: { allowTunnel: true, open: false, lastError: 'connect_to 127.0.0.1 port 47822: failed.' },
  });
  await p.post('/api/poll', {});
  assert.deepEqual(p.pr().results.alt0.result, { ok: false, error: 'spawn_failed', detail: 'unknown' });
  assert.deepEqual([p.pr().support.lastErrorCode, p.pr().support.lastError], ['local_web_unreachable', undefined]);
  // Alte Box: kein detail. Vor dem Update ausgegebener Befehl (alt1): Typ unbekannt.
  await p.post('/api/command-result', { results: [
    { id: 'alt1', ok: false, status: 400, result: { ok: false, error: 'write_failed' } },
    { id: 'neu1', ok: true, status: 200, result: { ok: true, latest: 'v1.2.3', note: 'freier Text' } },
    { id: '__proto__', ok: true, result: { ok: true } },
  ] });
  const r = p.pr().results;
  assert.deepEqual([r.alt1.type, r.alt1.result], [undefined, { ok: false, error: 'write_failed' }]);
  assert.deepEqual([r.neu1.type, r.neu1.result], ['updates_check', { ok: true, latest: 'v1.2.3', note: 'freier Text' }]);
  // Meldungen alter und neuer Boxen: nur der Code wird gespeichert.
  await p.post('/api/poll', { support: { allowTunnel: true, lastError: FREE } });
  assert.equal(p.pr().support.lastErrorCode, 'disk_full');
  await p.post('/api/poll', { support: { allowTunnel: true, lastError: 'egal', lastErrorCode: 'key_rejected' } });
  assert.equal(p.pr().support.lastErrorCode, 'key_rejected');
  assert.ok(!JSON.stringify(p.pr()).includes('/var/lib') && !JSON.stringify(p.pr()).includes('10.11.12.13'));
});

test('der Merker für Befehle bleibt begrenzt und enthält nur Typ und Zeit', async (t) => {
  const many = Array.from({ length: 60 }, (_, i) => `id${i}`);
  const p = await portal(t, {
    issued: many.slice(0, 50), issuedMeta: Object.fromEntries(many.slice(0, 50).map((id) => [id, { type: 'updates_check', at: 'x' }])),
    commands: many.slice(50, 55).map((id) => ({ id, type: 'license_activate', args: { key: SECRET } })),
  });
  await p.post('/api/poll', {});
  const meta = p.pr().issuedMeta;
  assert.deepEqual(Object.keys(meta), p.pr().issued);
  assert.equal(Object.keys(meta).length, 50);
  assert.deepEqual(Object.keys(meta.id54), ['type', 'at']);
  assert.ok(!JSON.stringify(p.pr()).includes(SECRET));
});

// ── M31b: Fern-Support bei voller Platte ─────────────────────────────────
test('M31b: offen mit nur flüchtigen Ports — Code wird gespeichert, freier Text nie', async (t) => {
  const p = await portal(t, { commands: [
    { id: 'bb01', type: 'open_tunnel', args: { ttlMin: 30, shellPort: 49120, webPort: 49121 } },
    { id: 'bb02', type: 'open_tunnel', args: { ttlMin: 30, shellPort: 49120, webPort: 49121 } },
  ] });
  await p.post('/api/poll', {});
  await p.post('/api/command-result', { results: [
    { id: 'bb01', ok: true, status: 200, result: { ok: true, open: true, expiresAt: 1_900_000_000_000, portsSaved: false, detail: 'disk_full' } },
    { id: 'bb02', ok: true, status: 200, result: { ok: true, open: true, portsSaved: false, detail: "ENOSPC: open '/var/lib/geheimer/pfad'" } },
  ] });
  const r = p.pr().results;
  assert.deepEqual([r.bb01.type, r.bb01.result], ['open_tunnel', { ok: true, portsSaved: false, detail: 'disk_full', open: true, expiresAt: 1_900_000_000_000 }]);
  assert.deepEqual(r.bb02.result, { ok: true, portsSaved: false, detail: 'unknown', open: true });
  assert.ok(!JSON.stringify(p.pr()).includes('/var/lib'));
});
test('M31b: alter Tunnel-Fehler trägt den Zeitpunkt des Versuchs, unplausible Zeiten nicht', async (t) => {
  const p = await portal(t, {});
  const at = Date.parse('2026-11-16T12:03:00Z');
  await p.post('/api/poll', { support: { allowTunnel: true, lastErrorCode: 'local_web_unreachable', lastErrorAt: at, portsSaved: false } });
  assert.deepEqual([p.pr().support.lastErrorCode, p.pr().support.lastErrorAt, p.pr().support.portsSaved], ['local_web_unreachable', at, false]);
  for (const bad of ['2026-11-16', Date.now() + 10 * 86_400_000, 5, null]) {
    await p.post('/api/poll', { support: { allowTunnel: true, lastErrorCode: 'disk_full', lastErrorAt: bad } });
    assert.equal(p.pr().support.lastErrorAt, null, String(bad));
  }
  // Ohne Fehler kein Zeitpunkt; ältere Box ohne Angabe: Ports gelten als gespeichert.
  await p.post('/api/poll', { support: { allowTunnel: true, lastErrorAt: at } });
  assert.deepEqual([p.pr().support.lastErrorAt, p.pr().support.portsSaved], [null, true]);
});
test('M31b: Anzeige — „Speicher der Box voll“, flüchtige Ports und Zeitpunkt alter Fehler', () => {
  const src = fs.readFileSync(path.join(import.meta.dirname, '..', 'public', 'app.js'), 'utf8');
  const from = src.indexOf('const TUNNEL_CODE_TEXT');
  const to = src.indexOf('function renderEmptyAndAdd');
  assert.ok(from > 0 && to > from);
  // eslint-disable-next-line no-new-func
  const commandResultText = new Function(`${src.slice(from, to)}; return commandResultText;`)();
  assert.equal(commandResultText({ type: 'open_tunnel', at: 'T', ok: false, result: { ok: false, error: 'write_failed', detail: 'disk_full' } }),
    'T · Fern-Support öffnen · FEHLER · Box konnte nicht schreiben: Speicher der Box voll');
  assert.match(commandResultText({ type: 'open_tunnel', at: 'T', ok: true, result: { ok: true, open: true, portsSaved: false, detail: 'disk_full' } }),
    /^T · Fern-Support öffnen · OK · Speicher der Box voll, Ports nur bis zum Neustart der Box gespeichert$/);
  assert.match(commandResultText({ type: 'open_tunnel', at: 'T', ok: false, result: { ok: false, error: 'spawn_failed', detail: 'runtime_full' } }), /Arbeitsspeicher-Bereich der Box voll$/);
  assert.match(src, /älterer Fehler \(\$\{sp\.lastErrorAt \? `Versuch vom \$\{fmtStand\(new Date\(sp\.lastErrorAt\)\.toISOString\(\)\)\}` : 'Zeitpunkt unbekannt'\}\)/);
});
test('M31b (Codex bfbbfda2): Text mit festem Code am Ende wird zu diesem Code', async (t) => {
  const p = await portal(t, {});
  await p.post('/api/poll', { support: { allowTunnel: true, lastError: 'request write failed: runtime_full' } });
  assert.equal(p.pr().support.lastErrorCode, 'runtime_full');
  await p.post('/api/poll', { support: { allowTunnel: true, lastError: "ENOSPC: open '/var/lib/x'" } });
  assert.equal(p.pr().support.lastErrorCode, 'disk_full', 'bisherige Erkennung bleibt');
});
