// Gesammelte Steuerbefehle dürfen den Datenbank-Status nicht schönen (Codex 01.12.2026): Nur Eingereihtes sagt nichts
// über die Datenbank. Geprüft wird der echte Code aus server.js (telemetrySafeWrite), ohne den Server zu starten.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { isRetryableWriteError } from '../runtime-performance.js';

const src = fs.readFileSync(new URL('../server.js', import.meta.url), 'utf8');
const von = src.indexOf('async function telemetrySafeWrite(');
const bis = src.indexOf('\nconst ENERGY_PATH', von);

function rig() {
  assert.ok(von > 0 && bis > von, 'telemetrySafeWrite in server.js gefunden');
  const state = { telemetry: {} };
  const alarme = [];
  const TELEMETRY_QUEUED = Symbol('telemetry_queued');
  const bau = new Function('telemetryStore', 'state', 'cfg', 'pushLog', 'alarmTelemetryDownIfNeeded', 'TELEMETRY_QUEUED',
    `let lastTelemetryDownAlarmAt = 77; ${src.slice(von, bis)}\nreturn { telemetrySafeWrite, alarm: () => lastTelemetryDownAlarmAt };`);
  return { state, alarme, TELEMETRY_QUEUED, ...bau({}, state, { telemetry: { enabled: true } }, () => {}, (g) => alarme.push(g), TELEMETRY_QUEUED) };
}

test('Nur eingereiht: Der Status einer gestörten Datenbank bleibt, auch der Alarm', async () => {
  const r = rig();
  await r.telemetrySafeWrite(async () => { throw new Error('DB weg'); });
  assert.equal(r.state.telemetry.ok, false);
  const vorher = structuredClone(r.state.telemetry);
  assert.equal(await r.telemetrySafeWrite(() => r.TELEMETRY_QUEUED), null);
  assert.deepEqual(r.state.telemetry, vorher);
  assert.equal(r.alarm(), 77, 'Alarm nicht zurückgesetzt');
  assert.deepEqual(r.alarme, ['write_failed']);
});

test('Wirklich geschrieben: Status wieder gut', async () => {
  const r = rig();
  await r.telemetrySafeWrite(async () => { throw new Error('DB weg'); });
  await r.telemetrySafeWrite(async () => undefined);
  assert.equal(r.state.telemetry.ok, true);
  assert.ok(r.state.telemetry.lastWriteAt);
  assert.equal(r.alarm(), 0);
});

test('server.js reiht Steuerbefehle als TELEMETRY_QUEUED ein und wartet beim Beenden auf beide Puffer', () => {
  assert.match(src, /writeControlEvent = \(event\) => \(controlEventBuffer\.add\(event\) \? TELEMETRY_QUEUED : writeOne\(event\)\)/);
  const drain = src.indexOf("safeAsync('telemetryBuffers.drain'");
  assert.ok(drain > src.indexOf("safeAsync('mqttHub.close'"), 'erst nach MQTT, sonst kämen noch Werte dazu');
  assert.ok(drain > 0 && drain < src.indexOf("safeSync('telemetryStore.close'"), 'vor dem Schließen der Datenbank');
});

test('server.js meldet dem Puffer, ob ein Paket gespeichert ist (Störung: false, ungültige Daten: erledigt)', async () => {
  const body = src.match(/async function writeTelemetryBatch\(rows, opts\) \{[\s\S]*?\n\}/)?.[0];
  assert.ok(body);
  assert.match(src, /writeSamples: \(rows, opts\) => writeTelemetryBatch\(rows, opts\)/);
  const mach = (store, safe) => new Function('telemetrySafeWrite', 'telemetryStore', 'isRetryableWriteError', `${body}; return writeTelemetryBatch;`)(
    safe || (async (action) => { try { return await action(); } catch { return null; } }), store, isRetryableWriteError);
  assert.equal(await mach({ writeSamples: async () => undefined })([]), true);
  assert.equal(await mach({ writeSamples: async () => { throw Object.assign(new Error('weg'), { code: '57P01' }); } })([]), false);
  assert.equal(await mach({ writeSamples: async () => { throw Object.assign(new Error('ungültig'), { code: '22P02' }); } })([]), true);
  assert.equal(await mach(null, async () => null)([]), false, 'kein Store (Start, Neuaufbau): später noch einmal');
  // Minutenwerte-Weg: Kennung und Paket kommen beim Store an.
  let got = null;
  assert.equal(await mach({ writeSamples: async (rows, opts) => { got = opts; return { written: false }; } })([], { batchId: 'x-1', pack: null }), true);
  assert.deepEqual(got, { batchId: 'x-1', pack: null });
});
