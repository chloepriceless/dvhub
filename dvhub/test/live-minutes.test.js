// test/live-minutes.test.js — 5-s-Live-Werte als Minutenwerte und 15-min-Pakete (services/live-minutes.js) und der
// Schreibpuffer dazu (runtime-performance.js, liveMinutes). Ohne Datenbank; der Vergleich mit dem bisherigen Weg steht
// in test/live-minutes-pg.test.js.
import test from 'node:test';
import assert from 'node:assert/strict';

import { aggregateMinutes, isLivePollRow, isMinuteRow, packRows, unpackRows, minuteStart, quarterStart } from '../services/live-minutes.js';
import { createTelemetryWriteBuffer } from '../runtime-performance.js';

const T0 = Date.UTC(2026, 11, 2, 7, 0, 0);
const at = (ms) => new Date(ms).toISOString();
const live = (key, ms, value, extra = {}) => ({ seriesKey: key, scope: 'live', source: 'local_poll', quality: 'raw', ts: at(ms), resolutionSeconds: 5, value, unit: 'W', ...extra });

test('aggregateMinutes: Kennzahlen wie die SQL-Verdichtung (Gewicht, erster/letzter Wert, Text, ungültig, Nullwerte)', () => {
  const rows = [
    live('a_w', T0 + 10_000, 30),
    live('a_w', T0, 10),
    live('a_w', T0 + 5_000, null),
    live('a_w', T0 + 20_000, 50, { resolutionSeconds: 15 }),
    live('a_w', T0 + 25_000, 999, { quality: 'invalid' }),
    live('a_w', T0 + 30_000, 7, { resolutionSeconds: 900 }),
    live('a_w', T0 + 61_000, 1),
    live('mode', T0 + 3_000, null, { valueText: 'eins', unit: null }),
    live('mode', T0 + 9_000, 2, { valueText: 'zwei', unit: null }),
  ];
  const m = aggregateMinutes(rows);
  const a0 = m.find((x) => x.series_key === 'a_w' && x.bucket_ts === at(T0));
  assert.equal(a0.n, 3, 'die Probe mit null hat weder Zahl noch Text, ungültig und 900 s zählen nicht');
  assert.equal(a0.n_num, 3);
  assert.equal(a0.value_sum, 90);
  assert.equal(a0.covered_s, 25);
  assert.equal(a0.res_min, 5);
  assert.equal(a0.value_avg, (10 * 5 + 30 * 5 + 50 * 15) / 25);
  assert.equal(a0.value_min, 10);
  assert.equal(a0.value_max, 50);
  assert.equal(a0.value_first, 10);
  assert.equal(a0.value_last, 50);
  const a1 = m.find((x) => x.series_key === 'a_w' && x.bucket_ts === at(T0 + 60_000));
  assert.equal(a1.n, 1);
  const mode = m.find((x) => x.series_key === 'mode');
  assert.equal(mode.n, 2);
  assert.equal(mode.n_num, 1);
  assert.equal(mode.value_text, 'zwei');
  assert.equal(mode.value_first, 2);
  assert.equal(mode.unit, null);
});

test('Paket: verlustfrei hin und zurück (Zeiten, Auflösung, Zahlen, Text, meta, Qualität)', () => {
  const rows = [];
  for (let i = 0; i < 180; i++) {
    rows.push(live('grid_total_w', T0 + i * 5000, Math.sin(i) * 1234.5678901234));
    rows.push(live('battery_soc_pct', T0 + i * 5000 + 7, i % 3 ? 55.5 : null, { unit: '%', meta: i % 50 ? null : { stale: true } }));
  }
  rows.push(live('ess_mode', T0 + 1, null, { valueText: 'ä ß "x"', unit: null, quality: 'estimated' }));
  rows.push(live('ess_mode', T0 + 2, 3, { resolutionSeconds: 1, valueText: null, unit: null }));
  const buf = packRows(rows);
  assert.ok(buf.length < JSON.stringify(rows).length / 8, `Paket klein (${buf.length} B)`);
  const back = unpackRows(buf);
  const norm = (r) => ({ seriesKey: r.seriesKey, scope: r.scope, source: r.source, quality: r.quality, ts: r.ts,
    resolutionSeconds: r.resolutionSeconds, value: r.value ?? null, valueText: r.valueText ?? null, unit: r.unit ?? null, meta: r.meta ?? null });
  const order = (a, b) => (a.ts < b.ts ? -1 : a.ts > b.ts ? 1 : a.seriesKey < b.seriesKey ? -1 : a.seriesKey > b.seriesKey ? 1 : 0);
  assert.deepEqual(back.map(norm).sort(order), rows.map(norm).sort(order));
});

test('isLivePollRow: nur eigene Live-Werte', () => {
  assert.equal(isLivePollRow(live('x', T0, 1)), true);
  assert.equal(isLivePollRow({ ...live('x', T0, 1), source: 'teslamate' }), false);
  assert.equal(isLivePollRow({ ...live('x', T0, 1), scope: 'history' }), false);
  assert.equal(minuteStart(T0 + 59_999), T0);
  assert.equal(quarterStart(T0 + 899_999), T0);
});

/** Puffer mit Uhr zum Weiterdrehen; jeder Schreibversuch landet in calls. */
function rig({ fail = () => false } = {}) {
  let clock = T0 + 2_000;
  const calls = [];
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, retryMs: 30_000,
    now: () => clock, monoNow: () => clock,
    buildSamples: (snap) => [live('grid_total_w', snap.at, snap.v), { ...live('tesla_w', snap.at, 1), source: 'teslamate' }],
    writeSamples: async (rows, opts) => {
      calls.push({ rows, opts, at: clock });
      if (fail(calls.length)) throw new Error('db weg');
      return { written: true };
    },
  });
  const tick = async (ms) => {
    const end = clock + ms;
    while (clock < end) {
      clock += 5000;
      buffer.capture({ at: clock, v: clock / 1000, ts: at(clock) });
      buffer.flush();
      await new Promise((r) => setImmediate(r));
    }
  };
  return { buffer, calls, tick, now: () => clock };
}

test('Puffer: laufende Minute bleibt im RAM, Paket der Viertelstunde erst nach ihrem Ende, gleiche Kennung bei Wiederholung', async () => {
  const r = rig({ fail: (n) => n === 2 });
  await r.tick(20 * 60_000);
  assert.ok(r.calls.length >= 3, `geschrieben: ${r.calls.length}`);
  for (const c of r.calls) {
    assert.ok(c.opts?.batchId, 'jeder Schreibvorgang hat eine Kennung');
    const liveTs = c.rows.filter(isLivePollRow).map((x) => Date.parse(x.ts));
    if (liveTs.length) assert.ok(Math.max(...liveTs) < minuteStart(c.at), 'nichts aus der laufenden Minute');
    for (const p of c.opts.pack || []) assert.ok(Date.parse(p.ts) < quarterStart(c.at), 'Paket nur aus abgeschlossenen Viertelstunden');
  }
  // Der zweite Versuch ist gescheitert: seine Wiederholung trägt dieselbe Kennung und dieselben Zeilen.
  const failed = r.calls[1];
  const retry = r.calls.slice(2).find((c) => c.opts.batchId === failed.opts.batchId);
  assert.ok(retry, 'Wiederholung mit derselben Kennung');
  assert.deepEqual(retry.rows, failed.rows);
  // Am Ende (Beenden) geht alles raus, auch die laufende Minute und das angefangene Paket.
  await r.buffer.drain();
  const ids = new Set(r.calls.map((c) => c.opts.batchId));
  const sent = new Map();
  for (const c of r.calls) if (c === failed) continue; else for (const x of c.rows) sent.set(`${x.seriesKey}|${x.source}|${x.ts}`, x);
  const packed = new Set();
  for (const c of r.calls) if (c !== failed) for (const x of c.opts.pack || []) packed.add(`${x.seriesKey}|${x.ts}`);
  const liveSent = [...sent.values()].filter(isLivePollRow);
  assert.equal(liveSent.length, 20 * 12, 'jede 5-s-Probe genau einmal als Minutenwert');
  assert.equal(packed.size, liveSent.length, 'und genau einmal im Paket');
  assert.equal([...sent.values()].filter((x) => !isLivePollRow(x)).length, 20 * 12, 'andere Quellen wie bisher');
  assert.ok(ids.size >= 3);
});

test('Puffer: Werte weit in der Zukunft (Uhr gesprungen) bleiben nicht im RAM liegen', async () => {
  const calls = [];
  let clock = T0 + 2_000;
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, now: () => clock, monoNow: () => clock,
    buildSamples: () => [], writeSamples: async (rows, opts) => { calls.push({ rows, opts }); return { written: true }; },
  });
  buffer.enqueue([live('grid_total_w', T0 + 3 * 86_400_000, 5)]);
  buffer.flush();
  clock += 301_000;
  buffer.enqueue([live('grid_total_w', clock - 30_000, 6)]);
  buffer.flush();
  await new Promise((r) => setImmediate(r));
  const sent = calls.flatMap((c) => c.rows.map((x) => x.ts));
  assert.ok(sent.includes(at(T0 + 3 * 86_400_000)), 'Zukunftswert als Minutenwert geschrieben');
  assert.ok(calls.some((c) => (c.opts.pack || []).some((x) => x.ts === at(T0 + 3 * 86_400_000))), 'und im Paket');
  assert.equal(buffer.hasPending(), true, 'der Wert der laufenden Minute wartet noch');
  await buffer.drain();
  assert.equal(buffer.hasPending(), false);
});

test('Puffer: Pakete zählen nicht gegen die Grenze für gescheiterte Schreibvorgänge', async () => {
  let clock = T0 + 2_000;
  const calls = [];
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, maxQueuedRows: 100, retryMs: 10 * 60_000,
    now: () => clock, monoNow: () => clock,
    buildSamples: () => [], writeSamples: async (rows, opts) => { calls.push({ rows, opts }); throw new Error('db weg'); },
  });
  for (let i = 0; i < 16 * 12; i++) {
    clock += 5000;
    buffer.enqueue([live('grid_total_w', clock - 1000, i)]);
    await new Promise((r) => setImmediate(r));
  }
  // 192 Werte in 16 Minuten, die Viertelstunde als Paket dazu: ohne Pakete 180 fertige Minutenwerte > 100 → die ältesten
  // fallen weg, aber nur wegen der Minutenwerte, nicht doppelt wegen der Pakete.
  assert.ok(buffer.failedRows() <= 100, `höchstens 100 (${buffer.failedRows()})`);
  assert.ok(buffer.failedRows() >= 40, `Pakete verdrängen keine Minutenwerte (${buffer.failedRows()})`);
});

test('Puffer: steht die Abfrage still, geht das fertige Paket trotzdem raus', async () => {
  let clock = T0 + 2_000;
  const calls = [];
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, now: () => clock, monoNow: () => clock,
    buildSamples: () => [], writeSamples: async (rows, opts) => { calls.push({ rows, opts }); return { written: true }; },
  });
  for (let i = 0; i < 12 * 8; i++) { clock += 5000; buffer.enqueue([live('grid_total_w', clock - 1000, i)]); buffer.flush(); }
  await new Promise((r) => setImmediate(r));
  const packed = () => calls.reduce((n, c) => n + (c.opts.pack?.length || 0), 0);
  assert.equal(packed(), 0, 'Viertelstunde noch nicht vorbei');
  clock = T0 + 16 * 60_000;            // Abfrage steht seit Minute 8, die Viertelstunde ist vorbei
  buffer.flush();
  await new Promise((r) => setImmediate(r));
  assert.equal(packed(), 12 * 8, 'Paket ohne neue Werte geschrieben');
  assert.equal(buffer.hasPending(), false);
});

test('isMinuteRow: lange Auflösung (Stillstand der Abfrage) bleibt Einzelzeile, auch im Puffer', async () => {
  assert.equal(isMinuteRow(live('x', T0, 1)), true);
  assert.equal(isMinuteRow(live('x', T0, 1, { resolutionSeconds: 900 })), false);
  let clock = T0 + 2_000;
  const calls = [];
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, now: () => clock, monoNow: () => clock,
    buildSamples: () => [], writeSamples: async (rows, opts) => { calls.push({ rows, opts }); return { written: true }; },
  });
  buffer.enqueue([live('grid_total_w', clock - 1000, 7, { resolutionSeconds: 1200 })]);
  buffer.flush();
  clock += 301_000;
  buffer.flush();
  await new Promise((r) => setImmediate(r));
  assert.equal(calls.length, 1, 'ohne Warten auf das Minutenende geschrieben');
  assert.equal(calls[0].rows.length, 1);
  assert.equal(calls[0].opts.pack, null, 'nicht im Paket');
});

test('Puffer: Minutenwerte werden streng der Reihe nach gespeichert, auch wenn ein älteres Paket scheitert', async () => {
  let clock = T0 + 2_000;
  const ok = [];
  let down = true;
  const buffer = createTelemetryWriteBuffer({
    // Wiederholung erst nach 10 min: das nächste Paket (nach 5 min) kommt vor der Wiederholung des gescheiterten.
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, retryMs: 600_000, now: () => clock, monoNow: () => clock,
    buildSamples: () => [],
    writeSamples: async (rows, opts) => {
      await new Promise((r) => setImmediate(r));
      if (down) throw new Error('db weg');
      ok.push(opts.batchId);
      return { written: true };
    },
  });
  for (let i = 0; i < 12 * 25; i++) {
    clock += 5000;
    buffer.enqueue([live('grid_total_w', clock - 1000, i)]);
    buffer.flush();
    if (i === 70) down = false;          // die Datenbank kommt zurück, das erste Paket ist da schon gescheitert
    await new Promise((r) => setImmediate(r));
  }
  await buffer.drain();
  const nrs = ok.map((id) => Number(id.split('-').pop()));
  assert.ok(nrs.length >= 2, `gespeichert: ${nrs.join(',')}`);
  assert.deepEqual(nrs, [...nrs].sort((a, b) => a - b), `Reihenfolge ${nrs.join(',')}`);
  assert.equal(nrs[0], 1, 'das gescheiterte erste Paket zuerst');
});

test('Puffer: eine Wiederholung bekommt dasselbe opts-Objekt (der Store merkt sich darin den Weg)', async () => {
  let clock = T0 + 2_000;
  const seen = [];
  let fail = true;
  const buffer = createTelemetryWriteBuffer({
    flushIntervalMs: 5000, batchMs: 300_000, liveMinutes: true, retryMs: 30_000, now: () => clock, monoNow: () => clock,
    buildSamples: () => [],
    writeSamples: async (rows, opts) => {
      seen.push(opts);
      if (!opts.path) opts.path = 'raw';     // wie telemetry-store-pg.js beim ersten Versuch ohne die neuen Tabellen
      if (fail) { fail = false; throw new Error('Antwort verloren'); }
      return { written: true };
    },
  });
  for (let i = 0; i < 12 * 6; i++) { clock += 5000; buffer.enqueue([live('grid_total_w', clock - 1000, i)]); buffer.flush(); await new Promise((r) => setImmediate(r)); }
  await buffer.drain();
  const first = seen[0];
  const retries = seen.filter((o) => o.batchId === first.batchId);
  assert.ok(retries.length >= 2, `wiederholt: ${retries.length}`);
  assert.ok(retries.every((o) => o === first && o.path === 'raw'), 'gleiches Objekt, Weg bleibt');
});

// .60, 02.12.2026: Je Minute einzeln in timeseries_samples zu suchen, entpackt in komprimierten Blöcken. Die Lizenzspitze
// lief so stundenlang, blockierte die Kompression und dahinter alle Verbindungen (5 h nichts gespeichert). An der Kopie
// der .60-Datenbank: ein Tag einer Reihe über fineFrom > 3 min alt, 0,05 s neu; Lizenzspitze > 3 min alt, 0,15 s neu.
test('Abfragen: Minuten werden als Gleichheit abgeglichen, nie je Minute einzeln gesucht (fineFrom, Lizenzspitze)', async () => {
  const { fineFrom, setLiveTablesReady } = await import('../services/live-minutes.js');
  const { recentPvPeakSql, BACKGROUND_QUERY_TIMEOUT_MS } = await import('../telemetry-store-pg.js');
  setLiveTablesReady(true);
  try {
    for (const [name, sql] of [['fineFrom', fineFrom('s')], ['Lizenzspitze', recentPvPeakSql({ withPacks: true })]]) {
      assert.doesNotMatch(sql, /r\.ts_utc\s*>=\s*m\.bucket_ts/, `${name}: Bereichssuche je Minute`);
      assert.match(sql, /date_bin\(interval '60 seconds', r\.ts_utc, TIMESTAMPTZ 'epoch'\) = m\.bucket_ts/, `${name}: Gleichheit`);
      // Einzelzeilen erst ab dem Start der Minutenwerte (sonst über alle 14 Tage)
      assert.match(sql, /r\.ts_utc >= COALESCE\(\(SELECT started_at FROM telemetry_live_since/, `${name}: Grenze Einzelzeilen`);
    }
    const peak = recentPvPeakSql({ withPacks: true });
    assert.match(peak, /m\.bucket_ts >= COALESCE\(\(SELECT started_at FROM telemetry_live_since/, 'Minuten erst ab dem Start');
    assert.doesNotMatch(peak, /= ANY\(\$5/, 'Paket-Minuten als Anti-Join, nicht als Liste je Zeile');
    assert.match(peak, /FROM timeseries_samples WHERE series_key = 'pv_total_w'\s+AND ts_utc >= now\(\)/, 'Einzelwerte mit Zeitgrenze');
    assert.ok(BACKGROUND_QUERY_TIMEOUT_MS > 0 && BACKGROUND_QUERY_TIMEOUT_MS <= 120_000, 'Zeitlimit für Hintergrund-Abfragen');
  } finally {
    setLiveTablesReady(false);
  }
});
