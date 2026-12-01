// test/telemetry-store-pg-writeload.test.js -- Schreib-/Leselast des PG-Stores:
// series_metadata nur fuer neue Reihen (einmal je Batch, gemerkt erst nach
// COMMIT) und getStatus ohne COUNT(*).
import { describe, test } from 'node:test';
import assert from 'node:assert/strict';
import { createTelemetryStorePg } from '../telemetry-store-pg.js';

function fakePool({ failInsert = false, noTimescale = false } = {}) {
  const sql = [];
  const existing = new Set(); // Unique-Keys, die "in der Tabelle" stehen
  const client = {
    query: async (text, params) => {
      sql.push({ text: String(text).replace(/\s+/g, ' ').trim(), params });
      if (failInsert && /INSERT INTO timeseries_samples/.test(text)) throw new Error('boom');
      if (/INSERT INTO timeseries_samples/.test(text)) {
        // Wie Postgres: je Zeile des Pakets ein RETURNING, inserted = neu.
        const [k, sc, so, q, ts, r] = params;
        return { rows: k.map((_, i) => {
          const key = [k[i], sc[i], so[i], q[i], ts[i], r[i]].join('|');
          const inserted = !existing.has(key);
          existing.add(key);
          return { series_key: k[i], scope: sc[i], source: so[i], quality: q[i], ts_utc: new Date(ts[i]), resolution_seconds: r[i], inserted };
        }) };
      }
      return { rows: [] };
    },
    release: () => {}
  };
  return {
    sql,
    connect: async () => client,
    query: async (text, params) => {
      const t = String(text).replace(/\s+/g, ' ').trim();
      sql.push({ text: t, params });
      if (/approximate_row_count/.test(t)) {
        if (noTimescale) throw new Error('function approximate_row_count does not exist');
        return { rows: [{ n: params[0] === 'timeseries_samples' ? 81000000 : 1600000 }] };
      }
      if (/reltuples/.test(t)) return { rows: [{ n: 42 }] };
      if (/MAX\(ts_utc\)/.test(t)) return { rows: [{ value: '2026-09-23T14:00:00Z' }] };
      return { rows: [] };
    }
  };
}

const row = (key, ts = '2026-09-23T14:00:00Z', value = 1) => ({ seriesKey: key, scope: 'live', source: 'local_poll', ts, resolutionSeconds: 5, value, unit: 'W' });
const metaInserts = (pool) => pool.sql.filter((q) => /INSERT INTO series_metadata/.test(q.text));
const sampleInserts = (pool) => pool.sql.filter((q) => /INSERT INTO timeseries_samples/.test(q.text));
const slotInserts = (pool) => pool.sql.filter((q) => /INSERT INTO energy_slots_15m/.test(q.text));

describe('PG-Store: Schreiblast', () => {
  test('series_metadata: eine Abfrage fuer alle neuen Reihen, danach keine mehr', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    await store.writeSamples([row('a'), row('b'), row('a', '2026-09-23T14:00:05Z')]);
    assert.equal(metaInserts(pool).length, 1);
    assert.deepEqual(metaInserts(pool)[0].params, [['a', 'b']]);
    await store.writeSamples([row('a'), row('b')]);
    assert.equal(metaInserts(pool).length, 1, 'bekannte Reihen: kein Upsert mehr');
    await store.writeSamples([row('a'), row('c')]);
    assert.equal(metaInserts(pool).length, 2);
    assert.deepEqual(metaInserts(pool)[1].params, [['c']]);
  });

  test('ROLLBACK: Reihe wird nicht als bekannt gemerkt', async () => {
    const pool = fakePool({ failInsert: true });
    const store = createTelemetryStorePg(pool);
    await assert.rejects(store.writeSamples([row('x')]), /boom/);
    await assert.rejects(store.writeSamples([row('x')]), /boom/);
    assert.equal(metaInserts(pool).length, 2, 'nach Rollback erneut versucht');
  });
});

describe('PG-Store: getStatus ohne COUNT(*)', () => {
  test('Zeilenzahlen geschaetzt, kein COUNT', async () => {
    const pool = fakePool();
    const st = await createTelemetryStorePg(pool).getStatus();
    assert.equal(st.sampleRows, 81000000);
    assert.equal(st.eventRows, 1600000);
    assert.equal(st.lastWriteAt, '2026-09-23T14:00:00.000Z');
    assert.ok(!pool.sql.some((q) => /COUNT\(\*\)/i.test(q.text)));
  });

  test('ohne TimescaleDB: reltuples', async () => {
    const st = await createTelemetryStorePg(fakePool({ noTimescale: true })).getStatus();
    assert.equal(st.sampleRows, 42);
  });
});

describe('PG-Store: Messwerte als Paket', () => {
  test('ein INSERT fuer alle Zeilen statt einem je Zeile', async () => {
    const pool = fakePool();
    await createTelemetryStorePg(pool).writeSamples([row('a'), row('b'), row('c'), row('a', '2026-09-23T14:00:05Z')]);
    assert.equal(sampleInserts(pool).length, 1);
    assert.equal(sampleInserts(pool)[0].params[0].length, 4);
  });

  test('doppelter Schluessel im Paket: letzter Wert gespeichert, einmal gezaehlt', async () => {
    const pool = fakePool();
    // grid_import_w -> Energie-Slot im Akkumulier-Modus (zaehlt nur neue Zeilen)
    await createTelemetryStorePg(pool).writeSamples([
      row('grid_import_w', '2026-09-23T14:00:00Z', 3600),
      row('grid_import_w', '2026-09-23T14:00:00Z', 7200)
    ]);
    const ins = sampleInserts(pool)[0].params;
    assert.deepEqual(ins[0], ['grid_import_w'], 'Postgres darf dieselbe Zeile nicht zweimal treffen');
    assert.deepEqual(ins[6], [7200], 'letzter Wert gewinnt (wie frueher: INSERT, dann UPDATE)');
    const slot = slotInserts(pool);
    assert.equal(slot.length, 1);
    // Erstes Vorkommen zaehlt: 3600 W x 5 s = 0,005 kWh
    assert.ok(Math.abs(slot[0].params[4][0] - 0.005) < 1e-9, String(slot[0].params[4][0]));
  });

  test('Wiederholung derselben Zeilen addiert keine Energie (T-0079 bleibt)', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    const batch = [row('grid_import_w', '2026-09-23T14:00:00Z', 3600), row('pv_total_w', '2026-09-23T14:00:00Z', 1000)];
    await store.writeSamples(batch);
    assert.equal(slotInserts(pool).length, 1, 'neu: ein Slot-INSERT fuer beide Reihen');
    assert.equal(slotInserts(pool)[0].params[1].length, 2);
    await store.writeSamples(batch);
    assert.equal(slotInserts(pool).length, 1, 'Replay: kein weiterer Akkumulier-Schreibvorgang');
  });

  test('VRM-Import ersetzt Slots (replace) — auch bei Wiederholung', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    const vrm = { seriesKey: 'pv_total_w', scope: 'history', source: 'vrm_import', quality: 'backfilled', ts: '2026-09-23T14:00:00Z', resolutionSeconds: 900, value: 4000, unit: 'W' };
    await store.writeSamples([vrm]);
    await store.writeSamples([vrm]);
    const slots = slotInserts(pool);
    assert.equal(slots.length, 2);
    assert.match(slots[1].text, /value_num = EXCLUDED\.value_num/);
  });
});

describe('PG-Store: Unverändertes wird nicht noch einmal geschrieben', () => {
  const alt = (key, value = 1) => ({ ...row(key, '2026-09-23T14:00:00Z', value), scope: 'history', source: 'vrm_import', quality: 'backfilled', resolutionSeconds: 300 });
  const checks = (pool) => pool.sql.filter((q) => /WITH ORDINALITY/.test(q.text));
  const mitGleichen = (gleich, { fehler = false } = {}) => {
    const pool = fakePool();
    const { connect } = pool;
    pool.connect = async () => {
      const c = await connect();
      return { ...c, query: async (text, params) => {
        const res = await c.query(text, params);
        if (!/WITH ORDINALITY/.test(text)) return res;
        if (fehler) throw new Error('kaputt');
        return { rows: gleich(params).map((i) => ({ i: String(i) })) };
      } };
    };
    return pool;
  };

  test('gleiche alte Werte fallen weg, geänderte bleiben, Nachzügler nur für die geänderten', async () => {
    const pool = mitGleichen(([keys]) => keys.map((k, i) => (k === 'a' ? i + 1 : 0)).filter(Boolean));
    await createTelemetryStorePg(pool).writeSamples([alt('a'), alt('b', 5), alt('a', 1)]);
    assert.equal(checks(pool).length, 1);
    assert.deepEqual(sampleInserts(pool)[0].params[0], ['b']);
    const dirty = pool.sql.filter((q) => /INSERT INTO telemetry_tier_dirty/.test(q.text));
    assert.equal(dirty.length, 1);
    assert.equal(dirty[0].params[0].length, 1, 'nur der geänderte Wert zählt als Nachzügler');
  });

  test('alles gleich: kein Schreiben, kein Nachzügler', async () => {
    const pool = mitGleichen(([keys]) => keys.map((_, i) => i + 1));
    await createTelemetryStorePg(pool).writeSamples([alt('a'), alt('b')]);
    assert.equal(sampleInserts(pool).length, 0);
    assert.ok(!pool.sql.some((q) => /telemetry_tier_dirty/.test(q.text)));
    assert.equal(pool.sql.at(-1).text, 'COMMIT');
  });

  test('Live-Werte lösen keine Prüfabfrage aus', async () => {
    const pool = mitGleichen(() => [1]);
    const jetzt = Date.now();
    await createTelemetryStorePg(pool).writeSamples([row('a', new Date(jetzt - 10 * 60_000).toISOString()), row('a', new Date(jetzt).toISOString())]);
    assert.equal(checks(pool).length, 0);
    assert.equal(sampleInserts(pool)[0].params[0].length, 2);
  });

  test('scheitert die Prüfung, wird alles geschrieben wie früher', async () => {
    const pool = mitGleichen(() => [], { fehler: true });
    await createTelemetryStorePg(pool).writeSamples([alt('a'), alt('b')]);
    assert.deepEqual(sampleInserts(pool)[0].params[0], ['a', 'b']);
    const texte = pool.sql.map((q) => q.text);
    assert.ok(texte.indexOf('ROLLBACK TO SAVEPOINT dvhub_unchanged') < texte.findIndex((x) => /INSERT INTO timeseries_samples/.test(x)));
    assert.equal(texte.at(-1), 'COMMIT');
  });
});

describe('PG-Store: gesammelte Steuerbefehle', () => {
  test('eine Abfrage für alle, Werte und Zeitpunkte wie einzeln', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    await store.writeControlEvents([
      { eventType: 'control_write', target: 'gridSetpointW', valueNum: -40, reason: 'r', ts: '2026-12-01T00:00:00Z', meta: { a: 1 } },
      { eventType: 'control_write', source: 'eos', valueText: 'x', ts: '2026-12-01T00:00:05Z', actor_ip: 'ip' }
    ]);
    await store.writeControlEvents([]);
    const q = pool.sql.filter((x) => /INSERT INTO control_events/.test(x.text));
    assert.equal(q.length, 1);
    assert.deepEqual(q[0].params, [
      ['control_write', 'control_write'], ['gridSetpointW', null], [-40, null], [null, 'x'], ['r', null],
      ['runtime', 'eos'], ['2026-12-01T00:00:00.000Z', '2026-12-01T00:00:05.000Z'], ['{"a":1}', null],
      [null, 'ip'], [null, null], [null, null]
    ]);
  });
});

describe('PG-Store: Prüfwerte der vorberechneten Historie', () => {
  const fpQueries = (pool) => pool.sql.filter((q) => /width_bucket/.test(q.text));
  const boundaries = ['2026-06-30T22:00:00.000Z', '2026-07-31T22:00:00.000Z', '2026-08-31T22:00:00.000Z'];

  test('gemerkt bis ein Schreibvorgang in den gemerkten Zeitraum fällt', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    const first = await store.historySectionFingerprints({ boundaries });
    assert.equal(first.length, 2, 'ein Prüfwert je Abschnitt');
    assert.deepEqual(first.map((x) => x.slotRows), [0, 0]);
    assert.equal(fpQueries(pool).length, 2, 'eine Abfrage für Energie, eine für Preise');

    await store.historySectionFingerprints({ boundaries });
    assert.equal(fpQueries(pool).length, 2, 'zweiter Aufruf aus dem Merker');

    // Laufender Betrieb schreibt hinter das Ende der gemerkten Abschnitte.
    await store.writeSamples([row('a', '2026-09-23T14:00:00Z')]);
    await store.historySectionFingerprints({ boundaries });
    assert.equal(fpQueries(pool).length, 2, 'Schreiben im laufenden Monat verwirft nichts');

    // Nachgeladene alte Daten (z. B. VRM-Import in den Juli).
    await store.writeSamples([row('a', '2026-07-14T10:00:00Z')]);
    await store.historySectionFingerprints({ boundaries });
    assert.equal(fpQueries(pool).length, 4, 'Schreiben in einen gemerkten Monat → neu abfragen');
  });

  test('Ablage: Einträge lesen und schreiben', async () => {
    const pool = fakePool();
    const store = createTelemetryStorePg(pool);
    await store.putHistoryCacheEntry('v1|year|2026-01-01|2026-03', 'abc', Buffer.from('x'));
    const put = pool.sql.find((q) => /INSERT INTO history_summary_cache/.test(q.text));
    assert.deepEqual(put.params.slice(0, 2), ['v1|year|2026-01-01|2026-03', 'abc']);
    assert.match(put.text, /ON CONFLICT \(cache_key\) DO UPDATE/);
    const entries = await store.getHistoryCacheEntries('v1|year|2026-01-01|');
    assert.equal(entries.size, 0);
    assert.match(pool.sql.at(-1).text, /starts_with\(cache_key, \$1\)/);
  });
});
