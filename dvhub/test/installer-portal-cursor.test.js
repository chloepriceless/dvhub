// test/installer-portal-cursor.test.js — Fehler-Cursor zum Portal, auch bei voller Platte (M31a).
// Kein Netz; Portal und Datenbank als Attrappen.
// Das Portal verhält sich wie storeErrors(): es speichert nur ids über seinem Cursor und meldet
// danach diesen Cursor. errorsReset setzt ihn vorher auf 0.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInstallerPortalClient, SIDECAR_NAME } from '../services/installer-portal-client.js';

function rig({ rows = 0 } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-cursor-'));
  fs.writeFileSync(path.join(dir, 'appliance-id'), 'box-a');
  const disk = { full: false };
  const fsx = { ...fs, writeFileSync: (p, ...a) => {
    if (disk.full && String(p).includes(SIDECAR_NAME)) { fs.writeFileSync(p, ''); throw Object.assign(new Error('ENOSPC'), { code: 'ENOSPC' }); }
    return fs.writeFileSync(p, ...a);
  } };
  const db = { max: rows, froms: [], query: async (q, params) => {
    if (/max\(id\)/.test(q)) return { rows: [{ m: db.max }] };
    const from = Number(params[0]); db.froms.push(from);
    const out = [];
    for (let id = from + 1; id <= db.max && out.length < 300; id += 1) out.push({ id, ts_utc: '2026-11-21T10:00:00Z', event_type: 'x_error', severity: 'error', payload: {} });
    return { rows: out };
  } };
  const portal = { ack: 0, token: 'T1', stored: [], polls: [], answerAck: undefined };
  const fetchImpl = async (url, o = {}) => {
    if (url.endsWith('/api/pair/claim')) return { status: 200, json: { ok: true, applianceToken: portal.token, status: 'approved' } };
    if (url.endsWith('/api/poll')) {
      portal.polls.push(o.body);
      if (o.body.errorsReset === true) portal.ack = 0;
      for (const e of o.body.errors || []) if (e.id > portal.ack) { portal.stored.push(e.id); portal.ack = e.id; }
      return { status: 200, json: { ok: true, approved: true, commands: [], ...(portal.answerAck === null ? {} : { errorsAck: portal.answerAck ?? portal.ack }) } };
    }
    return { status: 200, json: { ok: true } };
  };
  const ctx = {
    db, getDataDir: () => dir, getCfg: () => ({ apiToken: 't'.repeat(20), httpPort: 8080, installerPortal: { enabled: true } }), pushLog: () => {},
    getCachedRuntimeStatusPayload: () => ({}), getAppVersion: () => ({ versionLabel: 'v0' }),
    licenseService: { isProActive: () => false, isSupportEligible: () => false, getState: () => ({ status: 'none' }) },
  };
  const make = () => createInstallerPortalClient(ctx, { fetchImpl, fs: fsx });
  const side = () => JSON.parse(fs.readFileSync(path.join(dir, SIDECAR_NAME), 'utf8'));
  return {
    ctx, dir, disk, db, portal, make, client: make(), side,
    pair: (c, url = 'https://portal-a.example.de') => c.claim({ portalUrl: url, pairingCode: '123456' }),
    ids: (i) => (portal.polls.at(i).errors || []).map((e) => e.id),
    done: () => fs.rmSync(dir, { recursive: true, force: true }),
  };
}
async function paired(opts) {
  const r = rig(opts);
  await r.pair(r.client);
  r.disk.full = false;
  await r.client.pollOnce(); // approved speichern (Platte noch frei, keine Fehler)
  return r;
}

// Den ungefangenen Schreibfehler prüft C0. Die übrigen Tests fangen ihn ab, damit sie den Cursor prüfen.
const poll = (c) => c.pollOnce().catch(() => ({ threw: true }));

test('C0 Platte voll: der Poll wirft nicht und fragt weiter beim Portal an', async () => {
  const r = await paired({ rows: 3 });
  try {
    r.disk.full = true;
    const n = r.portal.polls.length;
    await assert.doesNotReject(r.client.pollOnce());
    await assert.doesNotReject(r.client.pollOnce());
    assert.equal(r.portal.polls.length, n + 2);
  } finally { r.done(); }
});

test('C1 Platte voll: bestätigte Fehler nicht noch einmal, neuere kommen an', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 700; r.disk.full = true;
    for (let i = 0; i < 3; i += 1) await poll(r.client);
    assert.deepEqual([r.ids(-3)[0], r.ids(-2)[0], r.ids(-1)[0]], [1, 301, 601]);
    assert.equal(r.portal.stored.length, 700, 'alle genau einmal gespeichert');
  } finally { r.done(); }
});

test('C2 rückt nur mit Bestätigung vor und nie zurück (Antwort fehlt, kleiner oder 0)', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 650; r.disk.full = true;
    await poll(r.client);
    for (const bad of [null, 0, 5]) {
      r.portal.answerAck = bad;
      await poll(r.client);
      assert.equal(r.db.froms.at(-1), 300, `ab 300 gefragt (Antwort ${bad})`);
    }
    r.portal.answerAck = undefined;
    await poll(r.client); await poll(r.client);
    assert.equal(r.db.froms.at(-1), 600);
  } finally { r.done(); }
});

test('C3 Aufbewahrung und Neustart nutzen nur den gespeicherten Wert; ist Platz da, wird der höhere gespeichert', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 400; r.disk.full = true;
    await poll(r.client); await poll(r.client);
    assert.deepEqual(r.ids(-1).slice(0, 1), [301], 'im Speicher weitergezählt');
    assert.equal(r.client.errorAckId(), null, 'Aufbewahrung: noch nichts gespeichert');
    const again = r.make();
    await poll(again);
    assert.equal(r.db.froms.at(-1), 0, 'nach dem Neustart ab dem gespeicherten Wert (doppelt erlaubt)');
    r.disk.full = false;
    await poll(r.client);
    assert.equal(r.side().errorAckId, 400);
    assert.equal(r.client.errorAckId(), 400);
  } finally { r.done(); }
});

for (const [name, change] of [
  ['neu gekoppelt, anderes Portal', async (r) => { r.disk.full = false; r.portal.token = 'T2'; r.portal.ack = 0; r.client.disconnect(); await r.pair(r.client, 'https://portal-b.example.de'); }],
  ['neu gekoppelt, gleiches Portal und gleicher Schlüssel', async (r) => { r.disk.full = false; r.portal.ack = 0; r.client.disconnect(); await r.pair(r.client); }],
  ['andere Anlagen-ID', async (r) => { fs.writeFileSync(path.join(r.dir, 'appliance-id'), 'box-b'); r.portal.ack = 0; }],
]) {
  test(`C4 ${name}: der Cursor im Speicher gilt nicht weiter`, async () => {
    const r = await paired({ rows: 0 });
    try {
      r.db.max = 400; r.disk.full = true;
      await poll(r.client); await poll(r.client);
      assert.equal(r.db.froms.at(-1), 300, 'Vorbedingung: im Speicher weitergezählt');
      await change(r);
      // Nach claim ist approved schon gespeichert; der nächste Poll liest Fehler.
      await poll(r.client);
      assert.equal(r.db.froms.at(-1), 0);
    } finally { r.done(); }
  });
}

test('C5 neue Datenbank, alter Portal-Cursor: nicht gespeicherte Fehler gelten nie als bestätigt', async () => {
  const r = await paired({ rows: 0 });
  try {
    // Gespeichert 100, Portal schon bei 5000 (zwischenzeitlich nur im Speicher gezählt),
    // dann Neustart mit neuer Datenbank (höchste id 150).
    fs.writeFileSync(path.join(r.dir, SIDECAR_NAME), JSON.stringify({ ...r.side(), errorAckId: 100 }));
    r.portal.ack = 5000; r.db.max = 150; r.portal.stored = [];
    const c = r.make();
    await poll(c);
    assert.ok((r.side().errorAckId ?? 0) <= 100, `Cursor darf nicht vorrücken: ${r.side().errorAckId}`);
    assert.ok(Number(c.errorAckId() ?? 0) <= 100, 'Aufbewahrung darf nichts Neues freigeben');
    for (let i = 0; i < 3; i += 1) await poll(c);
    assert.ok(r.portal.polls.some((p) => p.errorsReset === true), 'Reset angefordert');
    assert.deepEqual(r.portal.stored.slice(0, 2), [1, 2]);
    assert.equal(new Set(r.portal.stored).size, 150, 'alle 150 im Portal');
  } finally { r.done(); }
});

test('C6 neue Datenbank, Platte noch voll: auch der Cursor im Speicher beginnt neu', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 400; r.disk.full = true;
    await poll(r.client); await poll(r.client);
    assert.equal(r.db.froms.at(-1), 300, 'Vorbedingung: im Speicher weitergezählt');
    r.db.max = 5; r.portal.stored = [];
    for (let i = 0; i < 3; i += 1) await poll(r.client);
    assert.deepEqual([...new Set(r.portal.stored)], [1, 2, 3, 4, 5]);
  } finally { r.done(); }
});

test('C7 neue Datenbank mit mehr als 300 Einträgen, erste Antwort auf den Reset geht verloren: alles kommt an', async () => {
  const r = await paired({ rows: 0 });
  try {
    fs.writeFileSync(path.join(r.dir, SIDECAR_NAME), JSON.stringify({ ...r.side(), errorAckId: 100 }));
    r.portal.ack = 5000; r.db.max = 750; r.portal.stored = [];
    const c = r.make();
    await poll(c);                                  // erkennt die neue Datenbank
    assert.equal(c.errorAckId(), null, 'Reset steht aus: Aufbewahrung löscht nichts');
    r.portal.answerAck = null;                      // Portal hat gespeichert, die Antwort fehlt
    await poll(c);
    assert.equal(r.portal.polls.at(-1).errorsReset, true);
    assert.equal(r.side().errorAckId, 100, 'ohne Antwort kein neuer Stand');
    assert.equal(c.errorAckId(), null);
    r.portal.answerAck = undefined;
    for (let i = 0; i < 4; i += 1) await poll(c);
    assert.equal(new Set(r.portal.stored).size, 750);
    assert.equal(r.side().errorAckId, 750);
    assert.equal(c.errorAckId(), 750);
  } finally { r.done(); }
});

test('C7b Reset bestätigt, aber nicht gespeichert: der alte Stand aus der Datei überspringt nichts', async () => {
  const r = await paired({ rows: 0 });
  try {
    fs.writeFileSync(path.join(r.dir, SIDECAR_NAME), JSON.stringify({ ...r.side(), errorAckId: 100 }));
    r.portal.ack = 5000; r.db.max = 50; r.portal.stored = [];
    const c = r.make();
    r.disk.full = true;
    await poll(c);                                  // höchste id 50 unter dem Stand 100: Reset, Portal hat 1–50
    assert.equal(r.portal.polls.at(-1).errorsReset, true);
    assert.equal(r.side().errorAckId, 100, 'Vorbedingung: der neue Stand ist nicht gespeichert');
    const keep = c.errorAckId();
    r.db.max = 150;                                 // die neue Datenbank überholt den alten Stand
    await poll(c); await poll(c);
    assert.deepEqual(r.portal.stored, Array.from({ length: 150 }, (_, i) => i + 1), 'alle 150 im Portal, keine Lücke');
    assert.equal(keep, null, 'Aufbewahrung löscht bis dahin nichts');
  } finally { r.done(); }
});

test('C7c Antwort auf den Reset passt nicht zum Gesendeten: der Reset bleibt offen, nichts gilt als bestätigt', async () => {
  const r = await paired({ rows: 0 });
  try {
    fs.writeFileSync(path.join(r.dir, SIDECAR_NAME), JSON.stringify({ ...r.side(), errorAckId: 100 }));
    r.db.max = 50; r.portal.stored = [];
    const c = r.make();
    r.portal.answerAck = 5000;                      // z. B. ein Portal, das den Reset nicht kennt
    await poll(c);
    assert.equal(r.portal.polls.at(-1).errorsReset, true);
    assert.equal(r.side().errorAckId, 100);
    assert.equal(c.errorAckId(), null);
    r.portal.answerAck = undefined; r.portal.ack = 5000; r.portal.stored = [];
    for (let i = 0; i < 3; i += 1) await poll(c);
    assert.deepEqual(r.portal.stored, Array.from({ length: 50 }, (_, i) => i + 1), 'der nächste Reset bringt alles ins Portal');
    assert.equal(r.side().errorAckId, 50);
  } finally { r.done(); }
});

test('C8 höchste id gerade nicht feststellbar: nichts gilt als bestätigt, danach geht es normal weiter', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 150; r.portal.ack = 5000;
    const query = r.db.query;
    r.db.query = async (q, p) => { if (/max\(id\)/.test(q)) throw new Error('Datenbank weg'); return query(q, p); };
    await poll(r.client);
    assert.ok(!r.side().errorAckId, String(r.side().errorAckId));
    assert.equal(r.client.errorAckId(), null);
    r.db.query = query;
    for (let i = 0; i < 3; i += 1) await poll(r.client);
    assert.equal(new Set(r.portal.stored).size, 150);
  } finally { r.done(); }
});

test('C9 dieselbe Datenbank, alter gespeicherter Stand: Wiederholungen holen ohne Reset auf', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 900; r.portal.ack = 900;             // das Portal hat schon alles
    for (let i = 0; i < 4; i += 1) await poll(r.client);
    assert.equal(r.portal.polls.some((p) => p.errorsReset), false);
    assert.equal(r.side().errorAckId, 900);
    assert.deepEqual(r.portal.stored, [], 'nichts doppelt gespeichert');
    // Dasselbe ohne Speichern (hier scheiterte der alte Stand: er fing immer vorne an).
    r.disk.full = true; r.db.max = 1500; r.portal.ack = 1500;
    for (let i = 0; i < 2; i += 1) await poll(r.client);
    assert.equal(r.ids(-1)[0], 1201);
  } finally { r.done(); }
});

test('C10 unsinnige Bestätigungen zählen nicht', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 400;
    for (const bad of ['300', 12.5, -1, true, {}, 1e300]) {
      r.portal.answerAck = bad;
      await poll(r.client);
      assert.ok(!r.side().errorAckId, JSON.stringify(bad));
    }
  } finally { r.done(); }
});

test('C11 Antwort kommt erst nach dem Trennen an: kein Cursor, keine Datei', async () => {
  const r = await paired({ rows: 0 });
  try {
    r.db.max = 400; r.disk.full = true;
    await poll(r.client); await poll(r.client);
    assert.equal(r.db.froms.at(-1), 300, 'Vorbedingung: im Speicher weitergezählt');
    const query = r.db.query;
    r.db.max = 700;
    r.db.query = async (q, p) => { const out = await query(q, p); r.client.disconnect(); return out; };
    assert.equal((await poll(r.client)).aborted, true);
    r.db.query = query;
    assert.equal(fs.existsSync(path.join(r.dir, SIDECAR_NAME)), false);
    assert.equal(r.client.errorAckId(), null);
  } finally { r.done(); }
});

test('C12 Widerruf zählt auch ohne Speichern: keine weitere Abfrage, keine Freigabe fürs Löschen', async () => {
  const r = rig({ rows: 5 });
  try {
    let status = 200; let polls = 0;
    const fetchImpl = async (url) => {
      if (url.endsWith('/api/pair/claim')) return { status: 200, json: { ok: true, applianceToken: 'T', status: 'approved' } };
      polls += 1;
      return status === 200 ? { status, json: { ok: true, approved: true, commands: [], errorsAck: 5 } } : { status, json: { ok: false } };
    };
    const fsx = { ...fs, writeFileSync: (p, ...a) => { if (r.disk.full) throw Object.assign(new Error('ENOSPC'), { code: 'ENOSPC' }); return fs.writeFileSync(p, ...a); } };
    const logs = [];
    const c = createInstallerPortalClient({ ...r.ctx, pushLog: (type, d) => logs.push({ type, ...d }) }, { fetchImpl, fs: fsx });
    await c.claim({ portalUrl: 'https://portal-a.example.de', pairingCode: '123456' });
    await poll(c);
    assert.equal(c.errorAckId(), 5);
    r.disk.full = true; status = 410;
    assert.equal((await poll(c)).revoked, true);
    const n = polls;
    assert.equal((await poll(c)).reason, 'revoked');
    assert.equal(polls, n, 'nicht noch einmal gefragt');
    assert.equal(c.errorAckId(), null);
    assert.equal(c.status().revoked, true);
    const saves = logs.filter((l) => l.type === 'installer_portal_state_not_saved');
    assert.deepEqual(saves, [{ type: 'installer_portal_state_not_saved', code: 'disk_full' }]);
    assert.ok(!/(_error|_failed)$/.test(saves[0].type), 'geht nicht selbst als Fehler ans Portal');
  } finally { r.done(); }
});

test('Koppeln bei voller Platte bleibt ein Fehler, und es bleibt keine Zwischendatei', async () => {
  const r = rig();
  try {
    r.disk.full = true;
    await assert.rejects(r.pair(r.client), { code: 'ENOSPC' });
    assert.deepEqual(fs.readdirSync(r.dir), ['appliance-id']);
  } finally { r.done(); }
});
