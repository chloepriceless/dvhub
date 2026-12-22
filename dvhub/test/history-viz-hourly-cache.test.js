// Jahr/Alle-Karten aus der Stundenablage (Christin 05.12.2026): vorher las jede Jahreskarte das ganze Jahr
// Viertelstunden selbst (.60: je 3–11 s, zusammen ~1 min SD-Last bei jedem Öffnen). Jetzt je Berliner Monat
// einmal Stundensummen; abgeschlossene Monate aus history_summary_cache (Prüfwert je Monat), frisch nur der
// laufende Monat. Ergebnis wie vorher (history-viz-berlin-day.test.js prüft die Bündelung).
import test from 'node:test';
import assert from 'node:assert/strict';

import { createHistoryVizAggregator } from '../services/history-viz/aggregator.js';

const SERIES = ['pv_total_w', 'load_power_w', 'grid_import_w', 'grid_export_w', 'battery_charge_w', 'battery_discharge_w'];

function makeFixture(fromIso, toIso) {
  const rows = [];
  for (let t = Date.parse(fromIso), i = 0; t < Date.parse(toIso); t += 5 * 3_600_000, i += 1) {
    for (const [j, s] of SERIES.entries()) rows.push({ slot_start_utc: new Date(t).toISOString(), series_key: s, kwh: ((i * 7 + j * 3) % 11) / 4 });
  }
  return rows;
}

function makeEnv(fixture) {
  const env = { fixture, hourlyQueries: [], puts: 0, cache: new Map(), version: new Map(), inFlight: 0, maxInFlight: 0, soc: null, socVersion: new Map() };
  env.db = {
    async query(sql, params) {
      sql = String(sql);
      // Ladestand-Prüfwert: je Abschnitt Anzahl Stunden mit Ladestand (+ Version für Korrekturen).
      if (/timeseries_samples_15m/.test(sql) && /width_bucket/.test(sql) && env.soc) {
        const b = params[0];
        const rows = [];
        for (let i = 0; i + 1 < b.length; i += 1) {
          const n = env.soc.filter((t) => t >= Date.parse(b[i]) && t < Date.parse(b[i + 1])).length;
          if (n) rows.push({ section: i + 1, n, samples: n, total: '0', weighted: String(env.socVersion.get(b[i]) || 0) });
        }
        return { rows };
      }
      if (!/history-viz hourly energy/.test(sql)) return { rows: [] };
      env.hourlyQueries.push(params[0].slice(0, 10));
      env.inFlight += 1;
      env.maxInFlight = Math.max(env.maxInFlight, env.inFlight);
      await new Promise((r) => setTimeout(r, 1));
      env.inFlight -= 1;
      const [s, e] = params.map((p) => Date.parse(p));
      const sums = new Map();
      for (const r of env.fixture) {
        const ms = Date.parse(r.slot_start_utc);
        if (ms < s || ms >= e) continue;
        const hour = Math.floor(ms / 3_600_000) * 3_600_000;
        const k = `${r.series_key}|${hour}`;
        sums.set(k, { key: r.series_key, hour_ms: String(hour), kwh: (sums.get(k)?.kwh || 0) + r.kwh });
      }
      return { rows: [...sums.values()].sort((a, b) => Number(a.hour_ms) - Number(b.hour_ms)) };
    }
  };
  env.telemetryStore = {
    async historySectionFingerprints({ boundaries }) {
      const out = [];
      for (let i = 0; i + 1 < boundaries.length; i += 1) {
        const a = Date.parse(boundaries[i]);
        const b = Date.parse(boundaries[i + 1]);
        const n = env.fixture.filter((r) => Date.parse(r.slot_start_utc) >= a && Date.parse(r.slot_start_utc) < b).length;
        out.push({ slotRows: n, fp: `${n}|${env.version.get(boundaries[i]) || 0}` });
      }
      return out;
    },
    async getHistoryCacheEntries(prefix) { return new Map([...env.cache].filter(([k]) => k.startsWith(prefix))); },
    async putHistoryCacheEntry(key, fingerprint, payload) { env.puts += 1; env.cache.set(key, { fingerprint, payload }); },
    async queryBucketedSeries() { return []; } // Preise (Heatmap-Overlay) — nicht Teil dieser Prüfung
  };
  env.agg = () => createHistoryVizAggregator({ db: env.db, telemetryStore: env.telemetryStore, getCfg: () => ({ optimizer: { batteryCapacityWh: 10000 } }), pushLog: () => {} });
  return env;
}

const CARDS = ['getStack', 'getSankey', 'getCycles', 'getAutarkyCalendar', 'getHeatmap'];
async function allCards(agg, view, date) {
  const out = {};
  for (const card of CARDS) {
    const res = await agg[card]({ view, date });
    assert.equal(res.status, 200, `${card}: ${JSON.stringify(res.body).slice(0, 200)}`);
    const { cached, generatedAt, ...body } = res.body; // eslint-disable-line no-unused-vars
    out[card] = body;
  }
  return out;
}

test('abgeschlossenes Jahr: kalt je Monat EIN Abruf für alle Karten, warm (neuer Prozess) keiner, gleiches Ergebnis', async () => {
  const env = makeEnv(makeFixture('2024-12-31T23:00:00Z', '2025-12-31T23:00:00Z'));
  const cold = await allCards(env.agg(), 'year', '2025-06-01');
  assert.equal(env.hourlyQueries.length, 12, `je Monat ein Abruf, nicht je Karte: ${env.hourlyQueries}`);
  // Codex 8ea9424a P1: nie mehrere Monatsabfragen gleichzeitig (Pool hat 3–5 Verbindungen).
  assert.equal(env.maxInFlight, 1);
  assert.equal(env.puts, 12);
  env.hourlyQueries.length = 0;
  const warm = await allCards(env.agg(), 'year', '2025-06-01');
  assert.deepEqual(env.hourlyQueries, [], 'warm nichts aus energy_slots_15m');
  assert.deepEqual(JSON.parse(JSON.stringify(warm)), JSON.parse(JSON.stringify(cold)));
  assert.ok(cold.getStack.loadKwh.every((v) => v > 0), 'Testdaten tragen');
});

test('geänderter Monat (z. B. VRM-Nachimport) wird neu gelesen, die anderen nicht; kaputter Eintrag ebenso', async () => {
  const env = makeEnv(makeFixture('2024-12-31T23:00:00Z', '2025-12-31T23:00:00Z'));
  await allCards(env.agg(), 'year', '2025-06-01');
  env.fixture.push({ slot_start_utc: '2025-03-10T10:00:00.000Z', series_key: 'load_power_w', kwh: 100 });
  env.version.set('2025-02-28T23:00:00.000Z', 1);
  const key = [...env.cache.keys()].find((k) => k.includes('2025-07-31T22:00:00.000Z'));
  env.cache.get(key).payload = Buffer.from('kaputt');
  env.hourlyQueries.length = 0;
  const res = await env.agg().getStack({ view: 'year', date: '2025-06-01' });
  assert.deepEqual(env.hourlyQueries.sort(), ['2025-02-28', '2025-07-31']);
  const fresh = await makeEnv(env.fixture).agg().getStack({ view: 'year', date: '2025-06-01' });
  assert.deepEqual(JSON.parse(JSON.stringify(res.body.loadKwh)), JSON.parse(JSON.stringify(fresh.body.loadKwh)));
});

test('laufendes Jahr: der laufende Monat wird frisch gelesen, aber nur einmal für alle Karten', async () => {
  const now = new Date();
  const env = makeEnv(makeFixture(`${now.getUTCFullYear() - 1}-12-31T23:00:00Z`, now.toISOString()));
  const date = now.toISOString().slice(0, 10);
  await allCards(env.agg(), 'year', date);
  const months = now.getUTCMonth() + 1;
  assert.ok(env.hourlyQueries.length <= months + 1, `höchstens ein Abruf je Monat: ${env.hourlyQueries}`);
  // Codex 8ea9424a P2: keine Monate nach dem laufenden.
  const nextMonth = new Date(Date.UTC(now.getUTCFullYear(), now.getUTCMonth() + 1, 1)).toISOString().slice(0, 10);
  assert.ok(env.hourlyQueries.every((d) => d < nextMonth), `zukünftige Monate abgefragt: ${env.hourlyQueries}`);
  env.hourlyQueries.length = 0;
  await allCards(env.agg(), 'year', date);
  assert.ok(env.hourlyQueries.length <= 2, `warm nur der laufende Monat (am Monatswechsel evtl. 2): ${env.hourlyQueries}`);
});

test('Alle: Monate ohne Daten (ab 2015) werden nicht abgefragt', async () => {
  const env = makeEnv(makeFixture('2025-03-31T22:00:00Z', '2025-05-31T22:00:00Z'));
  let fpCalls = 0;
  const fp = env.telemetryStore.historySectionFingerprints;
  env.telemetryStore.historySectionFingerprints = async (args) => { fpCalls += 1; return fp(args); };
  const agg = env.agg();
  // Parallele Karten teilen die laufende Ladung auch bei langen Zeiträumen (Codex abc514b7 P1).
  const [res] = await Promise.all([agg.getStack({ view: 'all', date: '2025-06-01' }), agg.getSankey({ view: 'all', date: '2025-06-01' })]);
  assert.equal(res.status, 200);
  assert.equal(fpCalls, 1, 'eine Prüfwert-Abfrage für beide Karten');
  assert.deepEqual(env.hourlyQueries.filter((d) => d < '2025-01-01'), [], 'leere Jahre ohne Abruf');
  assert.ok(env.hourlyQueries.includes('2025-03-31') && env.hourlyQueries.includes('2025-04-30'));
});

// Ladestand-Kurven (Jahr): vorher Tageswerte nach Stunde einsortiert → nur 0 Uhr belegt, 23 Stunden 0 %
// (.60 05.12.2026: alle 37 Wochen so), Stunden in UTC statt Berliner Zeit, 22 s je Öffnen.
test('Ladestand-Kurven Jahr: alle 24 Berliner Stunden, Monate aus der Ablage', async () => {
  // Nur Ladestand, KEINE Energiedaten: Monate dürfen trotzdem nicht als leer gelten (Codex 7ece5526 P2).
  const env = makeEnv([]);
  env.soc = [];
  for (let t = Date.parse('2024-12-31T23:00:00Z'); t < Date.parse('2025-12-31T23:00:00Z'); t += 3_600_000) env.soc.push(t);
  const socCalls = [];
  env.telemetryStore.queryBucketedSeries = async ({ seriesKeys, start, end, bucketInterval }) => {
    socCalls.push(start.slice(0, 10));
    assert.equal(bucketInterval, '1 hour');
    const out = [];
    for (let t = Date.parse(start); t < Date.parse(end); t += 3_600_000) {
      const berlinHour = Number(new Intl.DateTimeFormat('en-GB', { timeZone: 'Europe/Berlin', hour: '2-digit', hourCycle: 'h23' }).format(new Date(t)));
      out.push({ key: seriesKeys[0], ts: new Date(t).toISOString(), value: 0, value_avg: 10 + berlinHour });
    }
    return out;
  };
  const res = await env.agg().getSpaghetti({ view: 'year', date: '2025-06-01' });
  assert.equal(res.status, 200, JSON.stringify(res.body).slice(0, 200));
  const kw = res.body.series.find((s) => s.label === 'KW 3'); // Januar, MEZ
  assert.deepEqual(kw.points.map((p) => p.soc), Array.from({ length: 24 }, (_, h) => 10 + h), 'Stunde h zeigt den Wert der Berliner Stunde h');
  const summer = res.body.series.find((s) => s.label === 'KW 27'); // Juli, MESZ
  assert.deepEqual(summer.points.map((p) => p.soc), Array.from({ length: 24 }, (_, h) => 10 + h));
  assert.equal(socCalls.length, 12);
  socCalls.length = 0;
  const warm = await env.agg().getSpaghetti({ view: 'year', date: '2025-06-01' });
  assert.deepEqual(socCalls, [], 'warm aus der Ablage');
  assert.deepEqual(JSON.parse(JSON.stringify(warm.body.series)), JSON.parse(JSON.stringify(res.body.series)));
  // Ladestand im Juli korrigiert (ohne Energieänderung) → nur Juli neu (Codex 7ece5526 P2).
  env.socVersion.set('2025-06-30T22:00:00.000Z', 1);
  await env.agg().getSpaghetti({ view: 'year', date: '2025-06-01' });
  assert.deepEqual(socCalls, ['2025-06-30']);
});

// Codex bcddca6a P3: der Ladestand-Prüfwert ist zeitgewichtet und exakt (numeric), beide Quellen.
test('Ladestand-Prüfwert: Σ Wert·Zeit als numeric in Stufe und Import', async () => {
  const sqls = [];
  const agg = createHistoryVizAggregator({
    db: { async query(sql) { sqls.push(String(sql)); return { rows: [] }; } },
    telemetryStore: { async queryBucketedSeries() { return []; }, async getHistoryCacheEntries() { return new Map(); }, async putHistoryCacheEntry() {} },
    getCfg: () => ({ optimizer: {} }), pushLog: () => {}
  });
  await agg.getSpaghetti({ view: 'year', date: '2025-06-01' });
  const tier = sqls.find((q) => /FROM timeseries_samples_15m/.test(q));
  const raw = sqls.find((q) => /FROM timeseries_samples\b(?!_)/.test(q));
  assert.match(tier, /SUM\(\(value_sum \* EXTRACT\(EPOCH FROM bucket_ts\)\)::numeric\)/);
  assert.match(raw, /SUM\(\(value_num \* EXTRACT\(EPOCH FROM ts_utc\)\)::numeric\)/);
});

// Codex f6f9fe7f P3: kurze Zeiträume verdrängen eine noch laufende lange Ladung nicht.
test('Alle: laufende lange Ladung bleibt geteilt, auch wenn kurze Zeiträume dazukommen', async () => {
  const env = makeEnv(makeFixture('2021-01-01T00:00:00Z', '2025-07-01T00:00:00Z'));
  let longCalls = 0; let release; const gate = new Promise((r) => { release = r; });
  const fp = env.telemetryStore.historySectionFingerprints;
  env.telemetryStore.historySectionFingerprints = async (args) => {
    if (args.boundaries.length > 15) { longCalls += 1; await gate; }
    return fp(args);
  };
  const agg = env.agg();
  const first = agg.getStack({ view: 'all', date: '2025-06-01' });
  await new Promise((r) => setImmediate(r));
  for (const y of ['2021', '2022', '2023', '2024']) {
    const res = await agg.getStack({ view: 'year', date: `${y}-06-01` });
    assert.equal(res.status, 200);
  }
  const second = agg.getSankey({ view: 'all', date: '2025-06-01' });
  release();
  const [a, b] = await Promise.all([first, second]);
  assert.equal(a.status, 200); assert.equal(b.status, 200);
  assert.equal(longCalls, 1, 'eine lange Ladung für beide Karten');
});
