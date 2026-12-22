import test from 'node:test';
import assert from 'node:assert/strict';
import * as perf from '../runtime-performance.js';
import { createControlEventBuffer, createTelemetryWriteBuffer } from '../runtime-performance.js';

function rig(batchMs, extra = {}) {
  let t = 1_000_000;
  const writes = [];
  const buf = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs, now: () => t,
    buildSamples: (s) => [{ seriesKey: 'soc', ts: s.ts, value: s.v }],
    writeSamples: (rows) => writes.push(rows),
    ...extra,
  });
  const tick = (v) => { buf.capture({ v, ts: new Date(t).toISOString() }); buf.flush(); t += 5000; };
  return { buf, writes, tick, advance: (ms) => { t += ms; } };
}

test('SD-Karte: 5-s-Werte gesammelt, ein Schreibvorgang pro Minute, nichts verworfen', () => {
  const r = rig(60_000);
  for (let i = 0; i < 27; i++) r.tick(i);   // gut 2 min
  assert.equal(r.writes.length, 2, 'zwei Blöcke statt 25 Einzel-Writes');
  const all = r.writes.flat().map((x) => x.value);
  assert.deepEqual(all, all.slice().sort((a, b) => a - b));
  assert.ok(r.buf.queuedRows() > 0, 'Rest wartet auf den nächsten Block');
  r.buf.flush({ force: true });
  assert.deepEqual(r.writes.flat().map((x) => x.value), [...Array(27).keys()], 'beim Beenden alles geschrieben, volle Auflösung');
});

test('writeBatchSec = 0: wie früher sofort', () => {
  const r = rig(0);
  for (let i = 0; i < 3; i++) r.tick(i);
  assert.equal(r.writes.length, 3);
});

test('RAM begrenzt, wenn lange nicht geschrieben wird', async () => {
  const r = rig(10 * 60_000, { maxQueuedRows: 5 });
  for (let i = 0; i < 20; i++) { r.tick(i); await new Promise((ok) => setImmediate(ok)); } // Schreiben wird fertig
  assert.ok(r.buf.queuedRows() <= 5);
  r.buf.flush({ force: true });
  assert.deepEqual(r.writes.flat().map((x) => x.value), [...Array(20).keys()], 'voll: sofort schreiben, nichts verwerfen (Codex 01.12.2026)');
});

test('Datenbank hängt: RAM bleibt begrenzt, dann fallen die ältesten wartenden Werte weg', async () => {
  const frei = [];
  const pakete = [];
  const r = rig(10 * 60_000, { maxQueuedRows: 5, writeSamples: (rows) => { pakete.push(rows); return new Promise((ok) => frei.push(ok)); } });
  for (let i = 0; i < 40; i++) { r.tick(i); r.buf.enqueue([{ seriesKey: 'kachel', value: 1000 + i }]); }
  assert.equal(pakete.length, 2, 'höchstens zwei hängende Pakete');
  assert.ok(r.buf.queuedRows() <= 5, String(r.buf.queuedRows()));
  // Datenbank wieder da: es geht normal weiter.
  for (const ok of frei.splice(0)) ok();
  await new Promise((ok) => setImmediate(ok));
  for (let i = 40; i < 50; i++) r.tick(i);
  assert.ok(pakete.length > 2);
});

test('Viertelstunde vorbei: sofort schreiben, damit ihre Werte vollständig in der Datenbank stehen', () => {
  let t = Date.parse('2026-12-01T10:12:30Z');
  const writes = [];
  const buf = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, now: () => t,
    buildSamples: (s) => [{ ts: s.ts }],
    writeSamples: (rows) => writes.push({ t, rows }),
  });
  for (let i = 0; i < 12 * 31; i++) { buf.capture({ ts: new Date(t).toISOString() }); buf.flush(); t += 5000; }
  const zeiten = writes.map((w) => new Date(w.t).toISOString().slice(11, 19));
  assert.ok(zeiten.includes('10:15:00') && zeiten.includes('10:30:00'), zeiten.join(' '));
  assert.ok(zeiten.length <= 8, `kein Dauerfeuer: ${zeiten.join(' ')}`);
  const bis1015 = writes.filter((w) => w.t <= Date.parse('2026-12-01T10:15:00Z')).flatMap((w) => w.rows).filter((x) => x.ts < '2026-12-01T10:15');
  assert.equal(bis1015.length, 30, 'alle 5-s-Werte von 10:12:30 bis 10:14:55');
});

test('Einzelwerte anderer Quellen kommen ins nächste Paket', () => {
  const r = rig(60_000);
  for (let i = 0; i < 14; i++) { r.tick(i); r.buf.enqueue([{ seriesKey: 'kachel', ts: 't', value: 100 + i }]); }
  assert.equal(r.writes.length, 1, 'ein Paket statt 14 Einzel-Schreibvorgänge');
  r.buf.flush({ force: true });
  assert.deepEqual(r.writes.flat().filter((x) => x.seriesKey === 'kachel').map((x) => x.value), [...Array(14).keys()].map((i) => 100 + i));
});

test('Einzelwerte werden auch ohne Live-Werte geschrieben (Wechselrichter aus)', () => {
  const r = rig(60_000);
  r.buf.enqueue([{ seriesKey: 'kachel', value: 1 }]);
  for (let i = 0; i < 70; i++) { r.buf.flush(); r.advance(1000); }
  assert.equal(r.writes.length, 1);
  assert.equal(r.buf.queuedRows(), 0);
});

test('Ohne Sammeln gehen Einzelwerte sofort durch, leere Listen nie', () => {
  const r = rig(0);
  r.buf.enqueue([{ seriesKey: 'kachel', value: 1 }]);
  r.buf.enqueue([]);
  assert.equal(r.writes.length, 1);
});

test('drain() schreibt alles und wartet, bis es gespeichert ist', async () => {
  let fertig = null;
  const geschrieben = [];
  const r = rig(300_000, { writeSamples: (rows) => new Promise((ok) => { fertig = () => { geschrieben.push(...rows); ok(); }; }) });
  for (let i = 0; i < 5; i++) r.tick(i);
  let zu = false;
  const warten = r.buf.drain().then(() => { zu = true; });
  await new Promise((ok) => setImmediate(ok));
  assert.equal(zu, false, 'noch nicht gespeichert');
  fertig();
  await warten;
  assert.deepEqual(geschrieben.map((x) => x.value), [0, 1, 2, 3, 4]);
});

test('drain() wartet auch auf einen schon laufenden Schreibvorgang und scheitert nicht an Fehlern', async () => {
  const laufend = [];
  const r = rig(0, { writeSamples: (rows) => new Promise((ok, fehler) => laufend.push({ rows, ok, fehler })) });
  r.tick(1);
  r.tick(2);
  let zu = false;
  const warten = r.buf.drain().then(() => { zu = true; });
  laufend[0].fehler(new Error('DB weg'));
  await new Promise((ok) => setImmediate(ok));
  assert.equal(zu, false);
  laufend[1].ok();
  for (let i = 0; i < 5; i++) await new Promise((ok) => setImmediate(ok));
  assert.equal(laufend.length, 3, 'Gescheitertes kommt beim Beenden noch einmal');
  assert.equal(laufend[2].rows, laufend[0].rows);
  assert.equal(zu, false, 'auch darauf wird gewartet');
  laufend[2].ok();
  await warten;
});

const gleich = () => new Promise((ok) => setImmediate(ok));

for (const [art, fehler] of [['Fehler', () => Promise.reject(new Error('DB weg'))], ['false', () => false]]) {
  test(`Speichern gescheitert (${art}): dasselbe Paket kommt nach der Störung noch einmal, in der richtigen Reihenfolge`, async () => {
    let weg = true;
    const versuche = []; const gespeichert = [];
    const r = rig(0, { retryMs: 30_000, writeSamples: (rows) => { versuche.push(rows); if (weg) return fehler(); gespeichert.push(rows); return true; } });
    r.tick(1); await gleich();
    r.tick(2); await gleich();
    assert.equal(r.buf.failedRows(), 2);
    assert.equal(versuche.length, 2, 'vor Ablauf der Wartezeit kein neuer Versuch');
    weg = false;
    r.advance(30_000);
    r.buf.flush(); await gleich(); await gleich();
    assert.deepEqual(gespeichert.flat().map((x) => x.value), [1, 2]);
    assert.equal(gespeichert[0], versuche[0], 'unverändert dasselbe Paket');
    assert.equal(r.buf.failedRows(), 0);
    r.advance(60_000); r.buf.flush(); await gleich();
    assert.equal(gespeichert.length, 2, 'Gespeichertes kommt nicht noch einmal');
  });
}

test('Datenbank lange weg: nur ein Versuch je Wartezeit, der RAM bleibt begrenzt, neue Werte bleiben', async () => {
  let weg = true; let n = 0; const gespeichert = [];
  const r = rig(0, { maxQueuedRows: 5, retryMs: 30_000, writeSamples: (rows) => { n += 1; if (weg) throw new Error('DB weg'); gespeichert.push(...rows); } });
  for (let i = 0; i < 20; i++) { r.tick(i); await gleich(); }
  assert.ok(r.buf.failedRows() <= 5, String(r.buf.failedRows()));
  assert.ok(n >= 20 && n <= 24, `${n} Versuche für 20 Pakete in 100 s`);
  weg = false;
  await r.buf.drain();
  assert.deepEqual(gespeichert.map((x) => x.value), [15, 16, 17, 18, 19]);
});

test('Überlappende Pakete scheitern in anderer Reihenfolge: Voll fällt das ältere weg, nicht das neuere (Codex 0cdd7183)', async () => {
  const laufend = []; const gespeichert = [];
  let weg = true;
  const r = rig(0, { maxQueuedRows: 5, writeSamples: (rows) => (weg ? new Promise((ok) => laufend.push(() => ok(false))) : gespeichert.push(...rows)) });
  r.buf.enqueue([1, 2, 3].map((value) => ({ value })));
  r.buf.enqueue([4, 5, 6].map((value) => ({ value })));
  laufend[1](); await gleich(); // das neuere scheitert zuerst
  laufend[0](); await gleich();
  weg = false;
  await r.buf.drain();
  assert.deepEqual(gespeichert.map((x) => x.value), [4, 5, 6]);
});

test('Passen beide gescheiterten Pakete ins RAM, kommt das ältere zuerst dran', async () => {
  const laufend = []; const gespeichert = [];
  let weg = true;
  const r = rig(0, { writeSamples: (rows) => (weg ? new Promise((ok) => laufend.push(() => ok(false))) : gespeichert.push(...rows)) });
  r.buf.enqueue([{ value: 1 }]);
  r.buf.enqueue([{ value: 2 }]);
  laufend[1](); await gleich();
  laufend[0](); await gleich();
  weg = false;
  await r.buf.drain();
  assert.deepEqual(gespeichert.map((x) => x.value), [1, 2]);
});

test('drain() versucht Gescheitertes noch einmal und endet auch, wenn die Datenbank weg bleibt', async () => {
  let weg = true; const gespeichert = [];
  const mach = () => rig(0, { writeSamples: (rows) => { if (weg) throw new Error('DB weg'); gespeichert.push(...rows); } });
  const a = mach(); a.tick(1); await gleich();
  weg = false; await a.buf.drain();
  assert.deepEqual(gespeichert.map((x) => x.value), [1]);
  weg = true;
  const b = mach(); b.tick(2); await b.buf.drain();
  assert.equal(b.buf.failedRows(), 1);
  assert.equal(b.buf.hasPending(), true);
});

test('Ungültige Daten werden nicht endlos wiederholt, Störungen schon', () => {
  for (const code of ['22P02', '22003', '23502']) assert.equal(perf.isRetryableWriteError({ code }), false, code);
  for (const code of ['08006', '57P01', '53100', '53200', '42P01', 'ECONNREFUSED', undefined]) assert.equal(perf.isRetryableWriteError({ code }), true, String(code));
  assert.equal(perf.isRetryableWriteError(null), true);
});

function regelRig(batchMs, extra = {}) {
  let t = Date.parse('2026-12-01T00:00:00Z');
  const writes = [];
  const buf = createControlEventBuffer({ batchMs, now: () => t, writeEvents: (e) => { writes.push(e); }, ...extra });
  return { buf, writes, advance: (ms) => { t += ms; } };
}

test('Steuerbefehle: gebündelt, mit dem Zeitpunkt des Befehls und in der richtigen Reihenfolge', () => {
  const r = regelRig(300_000);
  for (let i = 0; i < 61; i++) {
    assert.equal(r.buf.add({ eventType: 'control_write', target: 'gridSetpointW', valueNum: i }), true);
    r.buf.flush();
    r.advance(5000);
  }
  assert.equal(r.writes.length, 1, 'ein Schreibvorgang nach 5 Minuten');
  assert.deepEqual(r.writes[0].map((e) => e.valueNum), [...Array(61).keys()]);
  assert.equal(r.writes[0][0].ts, '2026-12-01T00:00:00.000Z');
  assert.equal(r.writes[0][60].ts, '2026-12-01T00:05:00.000Z');
});

test('Steuerbefehle: alle anderen Ereignisse und der Betrieb ohne Sammeln gehen sofort durch', () => {
  const r = regelRig(300_000);
  for (const eventType of ['control_write_error', 'ctrl_off', 'grid_share_lock_on', undefined]) assert.equal(r.buf.add({ eventType }), false);
  assert.equal(r.buf.add(undefined), false);
  assert.equal(regelRig(0).buf.add({ eventType: 'control_write' }), false);
  assert.equal(r.buf.queued(), 0);
});

test('Steuerbefehle: RAM begrenzt, beim Beenden wird gewartet', async () => {
  const r = regelRig(300_000, { maxQueued: 10 });
  for (let i = 0; i < 25; i++) r.buf.add({ eventType: 'control_write', valueNum: i, ts: '2026-12-01T01:02:03Z' });
  assert.deepEqual(r.writes.map((w) => w.length), [10, 10], 'voll: sofort schreiben, nichts verwerfen');
  await r.buf.drain();
  assert.deepEqual(r.writes.flat().map((e) => e.valueNum), [...Array(25).keys()]);
  assert.equal(r.writes[0][0].ts, '2026-12-01T01:02:03.000Z');
});
