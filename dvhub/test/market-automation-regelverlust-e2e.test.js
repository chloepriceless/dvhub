// test/market-automation-regelverlust-e2e.test.js — echter server.js, echtes Speichern, Neustart (29.11.2026).
//
// 1. Während die Börsenautomatik auf das Laden ihres MILP-Lösers wartet, legt die API eine Regel von Hand an und
//    löscht eine andere. Danach stehen genau dieser Stand und die Automatikregeln im Speicher, auf der Platte und
//    nach einem Neustart.
// 2. Scheitert das Speichern, holt der Regeltakt es nach, sobald die Platte wieder geht — mit dem dann aktuellen
//    Stand, einem Protokolleintrag je Störung und ohne config.json zu schreiben. Ein Neustart bringt nichts Altes zurück.
// Server nur an 127.0.0.1, kein Netz (helpers/regelverlust-server.mjs).

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import net from 'node:net';
import { spawnDvhub } from './helpers/dvhub-server.js';

const DVHUB_DIR = path.resolve(import.meta.dirname, '..');
const VORSPANN = path.join(import.meta.dirname, 'helpers', 'regelverlust-server.mjs');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () => new Promise((res, rej) => {
  const s = net.createServer();
  s.listen(0, '127.0.0.1', () => { const { port } = s.address(); s.close(() => res(port)); });
  s.on('error', rej);
});
async function waitFor(fn, ms, what) {
  const t0 = Date.now();
  while (Date.now() - t0 < ms) { const v = await fn(); if (v) return v; await sleep(200); }
  throw new Error(`Timeout: ${what}`);
}
const hand = (id, start, end) => ({ id, enabled: true, target: 'gridSetpointW', start, end, value: -500, source: 'manual' });
const EVAL_MS = 5000;
// Von der laufenden Stunde an 12 Stunden (auch über Mitternacht): Zu jeder Uhrzeit liegen künftige Slots darin.
function suchfenster(jetzt = Date.now()) {
  const stunde = (ms) => new Intl.DateTimeFormat('en-GB', { timeZone: 'Europe/Berlin', hour: '2-digit', hourCycle: 'h23' }).format(new Date(ms));
  return { searchWindowStart: `${stunde(jetzt)}:00`, searchWindowEnd: `${stunde(jetzt + 12 * 3_600_000)}:00` };
}

async function anlage(t) {
  const rig = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-regelverlust-e2e-'));
  fs.mkdirSync(path.join(rig, 'etc', 'hersteller'), { recursive: true });
  fs.mkdirSync(path.join(rig, 'data'));
  fs.copyFileSync(path.join(DVHUB_DIR, 'hersteller', 'dvhub-mqtt.json'), path.join(rig, 'etc', 'hersteller', 'dvhub-mqtt.json'));
  const port = await freePort();
  const brokerPort = await freePort();
  const proxyPort = await freePort();
  const configPath = path.join(rig, 'etc', 'config.json');
  const handDatei = path.join(rig, 'data', 'schedule-rules.json');
  const planDatei = path.join(rig, 'data', 'optimizer-rules.json');
  fs.writeFileSync(configPath, JSON.stringify({
    manufacturer: 'dvhub-mqtt', updateChannel: 'dev', httpPort: port, httpsPort: 0, modbusListenPort: proxyPort,
    victron: { host: '127.0.0.1', mqtt: { schema: 'dvhub', topicPrefix: 'dvhub', staleMaxAgeMs: 4000 } },
    mqtt: { enabled: true, embeddedBroker: { enabled: true, port: brokerPort } },
    mobileLink: { enabled: false, useRelay: false, relayUrl: 'ws://127.0.0.1:1/v1/ws' },
    epex: { enabled: true, timezone: 'Europe/Berlin', priceApiUrl: 'http://127.0.0.1:1' },
    optimizer: { enabled: true, allowGridCharge: true, allowGridDischarge: true },
    schedule: {
      timezone: 'Europe/Berlin', evaluateMs: EVAL_MS, rules: [hand('alt', '03:00', '03:15'), hand('bleibt', '04:00', '04:15')],
      smallMarketAutomation: {
        enabled: true, engine: 'milp', ...suchfenster(), targetSlotCount: 2,
        maxDischargeW: -4000, minSocPct: 30, location: { latitude: 51.1657, longitude: 10.4515 },
      },
    },
  }));
  // Planregel aus dem letzten Lauf, deren Slot erst in der Zukunft beginnt.
  const slotTs = Math.ceil(Date.now() / 900_000) * 900_000 + 6 * 3_600_000;
  fs.writeFileSync(planDatei, JSON.stringify({ rules: [{
    id: 'plan', enabled: true, autoManaged: true, source: 'forecast_optimizer', optimizer: 'eos', target: 'gridSetpointW',
    value: -3000, start: '05:00', end: '05:15', slotTs, slotEndTs: slotTs + 900_000,
    planAt: Date.now() - 60_000, // abgelegte EOS-Regeln gelten nur mit Planzeitpunkt (plan-age.js)
  }] }));

  let proc = null;
  const logPath = path.join(rig, 'dvhub.log');
  const dv = (p) => `http://127.0.0.1:${port}${p}`;
  const start = async () => {
    const out = fs.openSync(logPath, 'a');
    // Nur auf localhost (test/e2e-nur-localhost.test.js); der Vorspann kommt über NODE_OPTIONS dazu.
    proc = spawnDvhub({
      env: {
        ...process.env, NODE_OPTIONS: [`--import ${JSON.stringify(VORSPANN)}`, process.env.NODE_OPTIONS].filter(Boolean).join(' '),
        DV_APP_CONFIG: configPath, DV_DATA_DIR: path.join(rig, 'data'), NODE_ENV: 'test', REGELVERLUST_RIG: rig,
      },
      stdio: ['ignore', out, out],
    });
    fs.closeSync(out);
    await waitFor(async () => { try { return (await fetch(dv('/healthz'))).ok; } catch { return false; } }, 60_000, 'DVhub bootet');
  };
  const stop = async () => {
    if (!proc) return;
    const p = proc;
    proc = null;
    const exited = new Promise((r) => p.once('exit', r));
    p.kill('SIGKILL'); // harter Abbruch: nur was auf der Platte steht, zählt
    await exited;
  };
  t.after(async () => {
    await stop();
    if (process.env.KEEP_RIG) console.log('Rig:', rig); else fs.rmSync(rig, { recursive: true, force: true });
  });
  const regeln = async () => (await (await fetch(dv('/api/schedule'))).json()).rules;
  const post = async (p, body) => {
    const r = await fetch(dv(p), { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) });
    assert.equal(r.status, 200, `${p}: ${await r.clone().text()}`);
    return r.json();
  };
  const istAuto = (r) => r.source === 'small_market_automation';
  const istPlan = (r) => r.source === 'forecast_optimizer';
  const datei = (f) => JSON.parse(fs.readFileSync(f, 'utf8')).rules;
  const ids = (l, filter) => l.filter(filter).map((r) => r.id);
  const handIds = (l) => ids(l, (r) => !istAuto(r) && !istPlan(r));
  const pruefePlatte = (l) => {
    assert.deepEqual(datei(handDatei).map((r) => r.id), ids(l, (r) => !istPlan(r)), 'schedule-rules.json = Speicher');
    assert.deepEqual(datei(planDatei).map((r) => r.id), ids(l, istPlan), 'optimizer-rules.json = Speicher');
  };
  const logEintraege = async (event) => {
    const j = await (await fetch(dv('/api/log?limit=1000'))).json();
    return (j.rows || j.log || j.entries || []).filter((r) => r.event === event).length;
  };

  return { rig, configPath, handDatei, planDatei, start, stop, regeln, post, istAuto, istPlan, datei, ids, handIds, pruefePlatte, logEintraege };
}

test('Regeln bleiben: Änderung, während die Automatik auf den Löser wartet, dann Neustart', { timeout: 120_000 }, async (t) => {
  const { rig, start, stop, regeln, post, istAuto, istPlan, ids, handIds, pruefePlatte } = await anlage(t);
  await start();
  await waitFor(() => fs.existsSync(path.join(rig, 'laden')), 60_000, 'Automatik lädt den Löser');
  assert.deepEqual(handIds(await regeln()), ['alt', 'bleibt']);
  await post('/api/schedule/rules', { rules: [hand('bleibt', '04:00', '04:15'), hand('neu', '06:00', '06:15')] });
  assert.equal(ids(await regeln(), istAuto).length, 0, 'die Automatik wartet noch, die Änderung fällt in die Wartezeit');
  fs.writeFileSync(path.join(rig, 'weiter'), '');
  const nachher = await waitFor(async () => { const l = await regeln(); return ids(l, istAuto).length ? l : null; }, 30_000, 'Automatikregeln');
  t.diagnostic(`nach dem Laden: ${nachher.map((r) => r.id).join(', ')}`);
  assert.deepEqual(handIds(nachher), ['bleibt', 'neu']);
  assert.deepEqual(ids(nachher, istPlan), ['plan']);
  pruefePlatte(nachher);

  await stop();
  await start();
  const nachNeustart = await regeln();
  assert.deepEqual(handIds(nachNeustart), ['bleibt', 'neu'], 'der Neustart bringt nichts Altes zurück');
  assert.deepEqual(ids(nachNeustart, istPlan), ['plan']);
});

test('Schreibfehler: der Regeltakt holt das Speichern nach, ein Neustart bringt nichts Altes zurück', { timeout: 150_000 }, async (t) => {
  const { rig, configPath, handDatei, start, stop, regeln, post, istAuto, datei, ids, handIds, pruefePlatte, logEintraege } = await anlage(t);
  fs.writeFileSync(path.join(rig, 'weiter'), '');
  await start();
  await waitFor(async () => ids(await regeln(), istAuto).length, 60_000, 'Automatikregeln');
  // Das Speichern scheitert: An der Stelle der Zwischendatei steht ein Ordner.
  await sleep(2 * EVAL_MS); // nichts mehr offen
  const cfgVorher = fs.readFileSync(configPath, 'utf8');
  const sicherungen = () => fs.readdirSync(path.join(rig, 'etc')).filter((f) => f.startsWith('config.backup-')).length;
  const sicherungenVorher = sicherungen();
  fs.mkdirSync(`${handDatei}.tmp`);
  await post('/api/schedule/rules', { rules: [hand('neu', '06:00', '06:15'), hand('zwischen', '07:00', '07:15')] });
  await post('/api/schedule/rules', { rules: [hand('neu', '06:00', '06:15'), hand('letzte', '08:00', '08:15')] });
  assert.deepEqual(handIds(await regeln()), ['neu', 'letzte']);
  assert.ok(datei(handDatei).some((r) => r.id === 'bleibt'), 'auf der Platte steht noch der alte Stand');
  await sleep(3 * EVAL_MS);
  assert.deepEqual(handIds(await regeln()), ['neu', 'letzte'], 'der alte Stand ersetzt den Speicher nie');
  fs.rmdirSync(`${handDatei}.tmp`);
  await waitFor(() => handIds(datei(handDatei)).join() === 'neu,letzte', 3 * EVAL_MS, 'Regeltakt holt das Speichern nach');
  pruefePlatte(await regeln());
  assert.equal(await logEintraege('schedule_rules_store_error'), 1, 'eine Störung, ein Eintrag');
  assert.equal(fs.readFileSync(configPath, 'utf8'), cfgVorher, 'config.json bleibt unberührt');
  assert.equal(sicherungen(), sicherungenVorher, 'keine Config-Sicherung');

  await stop();
  await start();
  assert.deepEqual(handIds(await regeln()), ['neu', 'letzte']);
});
