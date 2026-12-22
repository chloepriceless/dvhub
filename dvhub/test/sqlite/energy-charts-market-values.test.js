import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import {
  createEnergyChartsMarketValueService,
  fetchEnergyChartsSolarMarketValues
} from '../../energy-charts-market-values.js';
import { createTelemetryStore } from '../../telemetry-store.js';

function createTempDbPath() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-market-values-'));
  return path.join(dir, 'telemetry.sqlite');
}

async function successfulFetchFixture(url) {
  if (String(url).includes('month_cent_kwh_2026.json')) {
    return {
      ok: true,
      async json() {
        return [
          {
            name: [{ en: 'Market value solar', de: 'Marktwert Solar' }],
            xAxisValues: [1, 2, 3],
            data: [11.5, 9.4, 5.0]
          }
        ];
      }
    };
  }
  return {
    ok: true,
    async json() {
      return [
        {
          name: [{ en: 'Annual market value solar (JW Solar)', de: 'Jahresmarktwert Solar (JW Solar)' }],
          xAxisValues: [2024, 2025, 2026],
          data: [4.624, 4.508, null]
        }
      ];
    }
  };
}

test('fetchEnergyChartsSolarMarketValues parses monthly and annual solar market values', async () => {
  const calls = [];
  const fetchImpl = async (url) => {
    calls.push(url);
    if (String(url).includes('month_cent_kwh_2026.json')) {
      return {
        ok: true,
        async json() {
          return [
            {
              name: [{ en: 'Market value solar', de: 'Marktwert Solar' }],
              xAxisValues: [1, 2, 3],
              data: [11.5, 9.4, 5.0]
            }
          ];
        }
      };
    }
    return {
      ok: true,
      async json() {
        return [
          {
            name: [{ en: 'Annual market value solar (JW Solar)', de: 'Jahresmarktwert Solar (JW Solar)' }],
            xAxisValues: [2024, 2025, 2026],
            data: [4.624, 4.508, null]
          }
        ];
      }
    };
  };

  const summary = await fetchEnergyChartsSolarMarketValues({ year: 2026, fetchImpl });

  assert.equal(calls.length, 2);
  assert.equal(summary.monthlyCtKwhByMonth['2026-01'], 11.5);
  assert.equal(summary.monthlyCtKwhByMonth['2026-03'], 5);
  assert.equal(summary.annualCtKwhByYear[2024], 4.624);
  assert.equal(summary.annualCtKwhByYear[2025], 4.508);
});

test('fetchEnergyChartsSolarMarketValues infers axes when Energy Charts omits xAxisValues', async () => {
  const fetchImpl = async (url) => {
    if (String(url).includes('month_cent_kwh_2026.json')) {
      return {
        ok: true,
        async json() {
          return [
            {
              name: [{ en: 'Market value solar', de: 'Marktwert Solar' }],
              data: [11.5, 9.4, 5.0]
            }
          ];
        }
      };
    }
    return {
      ok: true,
      async json() {
        return [
          {
            name: [{ en: 'Annual market value solar (JW Solar)', de: 'Jahresmarktwert Solar (JW Solar)' }],
            data: [4.624, 4.508, null]
          }
        ];
      }
    };
  };

  const summary = await fetchEnergyChartsSolarMarketValues({ year: 2026, fetchImpl });

  assert.equal(summary.monthlyCtKwhByMonth['2026-01'], 11.5);
  assert.equal(summary.monthlyCtKwhByMonth['2026-03'], 5);
  assert.equal(summary.annualCtKwhByYear[2023], 4.624);
  assert.equal(summary.annualCtKwhByYear[2024], 4.508);
});

test('energy charts market value service caches per year', async () => {
  let calls = 0;
  const service = createEnergyChartsMarketValueService({
    fetchImpl: async () => {
      calls += 1;
      return {
        ok: true,
        async json() {
          return [
            {
              name: [{ en: calls === 1 ? 'Market value solar' : 'Annual market value solar (JW Solar)' }],
              xAxisValues: calls === 1 ? [1] : [2025],
              data: [5]
            }
          ];
        }
      };
    }
  });

  const first = await service.getSolarMarketValueSummary({ year: 2026 });
  const second = await service.getSolarMarketValueSummary({ year: 2026 });

  // Seit 21.10.2026 drei Anfragen je Jahr: netztransparenz + Energy-Charts Monat/Jahr.
  assert.equal(calls, 3);
  assert.deepEqual(second, first);
});

test('market value service returns locally persisted values without re-fetching the same year', async () => {
  let calls = 0;
  const service = createEnergyChartsMarketValueService({
    fetchImpl: async () => {
      calls += 1;
      throw new Error('should not fetch');
    },
    marketValueStore: {
      listSolarMarketValuesForYear({ year }) {
        assert.equal(year, 2025);
        return {
          hasAny: true,
          hasComplete: true,
          // amtlich geholt (netztransparenz) — sonst wird ein Jahr einmal nachgeholt
          attempt: { status: 'official' },
          summary: {
            monthlyCtKwhByMonth: {
              '2025-01': 5,
              '2025-02': 5,
              '2025-03': 5,
              '2025-04': 5,
              '2025-05': 5,
              '2025-06': 5,
              '2025-07': 5,
              '2025-08': 5,
              '2025-09': 5,
              '2025-10': 5,
              '2025-11': 5,
              '2025-12': 5
            },
            annualCtKwhByYear: { 2025: 4.508 }
          }
        };
      }
    }
  });

  const summary = await service.getSolarMarketValueSummary({ year: 2025 });

  assert.equal(calls, 0);
  assert.equal(summary.monthlyCtKwhByMonth['2025-03'], 5);
  assert.equal(summary.annualCtKwhByYear[2025], 4.508);
});

test('market value service persists fetched monthly and annual values into the local store', async () => {
  const writes = [];
  const service = createEnergyChartsMarketValueService({
    fetchImpl: successfulFetchFixture,
    marketValueStore: {
      listSolarMarketValuesForYear() {
        return null;
      },
      upsertSolarMarketValue(entry) {
        writes.push(entry);
      }
    }
  });

  await service.getSolarMarketValueSummary({ year: 2026 });

  assert.ok(writes.some((entry) => entry.scope === 'monthly' && entry.key === '2026-03'));
  assert.ok(writes.some((entry) => entry.scope === 'annual' && entry.key === '2025'));
});

test('market value service records cooldown metadata when the Energy Charts fetch fails', async () => {
  const attempts = [];
  const service = createEnergyChartsMarketValueService({
    fetchImpl: async () => {
      throw new Error('HTTP 429');
    },
    marketValueStore: {
      listSolarMarketValuesForYear() {
        return null;
      },
      markSolarMarketValueAttempt(entry) {
        attempts.push(entry);
      }
    },
    nowIso: () => '2026-03-11T11:00:00.000Z'
  });

  const summary = await service.getSolarMarketValueSummary({ year: 2026 });

  assert.deepEqual(summary, { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} });
  assert.deepEqual(attempts, [
    {
      year: 2026,
      attemptedAt: '2026-03-11T11:00:00.000Z',
      status: 'error',
      error: 'HTTP 429',
      cooldownUntil: '2026-03-11T17:00:00.000Z'
    }
  ]);
});

test('market value service skips refetching a cooled-down year after an API failure', async () => {
  let calls = 0;
  const service = createEnergyChartsMarketValueService({
    fetchImpl: async () => {
      calls += 1;
      throw new Error('HTTP 429');
    },
    marketValueStore: {
      listSolarMarketValuesForYear({ year }) {
        assert.equal(year, 2026);
        return {
          hasAny: false,
          summary: { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} },
          cooldownUntil: '2026-03-11T12:00:00.000Z'
        };
      }
    },
    nowIso: () => '2026-03-11T11:00:00.000Z'
  });

  const summary = await service.getSolarMarketValueSummary({ year: 2026 });

  assert.equal(calls, 0);
  assert.deepEqual(summary, { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} });
});

test('market value service refreshes an incomplete current year from the local store and persists new months', async () => {
  const dbPath = createTempDbPath();
  const store = createTelemetryStore({
    dbPath,
    rawRetentionDays: 30,
    rollupIntervals: [300, 900, 3600]
  });

  try {
    store.upsertSolarMarketValue({
      scope: 'monthly',
      key: '2026-01',
      ctKwh: 11.5,
      source: 'energy_charts',
      fetchedAt: '2026-01-15T00:00:00.000Z',
      lastAttemptAt: '2026-01-15T00:00:00.000Z'
    });
    store.markSolarMarketValueAttempt({
      year: 2026,
      attemptedAt: '2026-01-15T00:00:00.000Z',
      cooldownUntil: null,
      status: 'ready',
      error: null
    });

    const service = createEnergyChartsMarketValueService({
      fetchImpl: successfulFetchFixture,
      marketValueStore: store,
      nowIso: () => '2026-03-11T10:00:00.000Z'
    });

    const summary = await service.getSolarMarketValueSummary({ year: 2026 });

    assert.equal(summary.monthlyCtKwhByMonth['2026-01'], 11.5);
    assert.equal(summary.monthlyCtKwhByMonth['2026-03'], 5);
    assert.equal(store.getSolarMarketValue({ scope: 'monthly', key: '2026-03' }).ctKwh, 5);
  } finally {
    store.close();
  }
});

test('a fresh market value service instance reuses persisted values from the telemetry store', async () => {
  const dbPath = createTempDbPath();
  const firstStore = createTelemetryStore({
    dbPath,
    rawRetentionDays: 30,
    rollupIntervals: [300, 900, 3600]
  });

  try {
    const firstService = createEnergyChartsMarketValueService({
      fetchImpl: successfulFetchFixture,
      marketValueStore: firstStore
    });
    await firstService.getSolarMarketValueSummary({ year: 2026 });
  } finally {
    firstStore.close();
  }

  const secondStore = createTelemetryStore({
    dbPath,
    rawRetentionDays: 30,
    rollupIntervals: [300, 900, 3600]
  });

  try {
    let calls = 0;
    const secondService = createEnergyChartsMarketValueService({
      fetchImpl: async () => {
        calls += 1;
        throw new Error('should not fetch after restart');
      },
      marketValueStore: secondStore
    });

    const summary = await secondService.getSolarMarketValueSummary({ year: 2026 });

    assert.equal(calls, 0);
    assert.equal(summary.monthlyCtKwhByMonth['2026-03'], 5);
    assert.equal(summary.annualCtKwhByYear[2025], 4.508);
  } finally {
    secondStore.close();
  }
});

test('automatic market value backfill only fetches missing historical years in small batches', async () => {
  const requestedYears = [];
  const service = createEnergyChartsMarketValueService({
    fetchImpl: async (url) => {
      const match = String(url).match(/month_cent_kwh_(\d{4})\.json/);
      if (match) requestedYears.push(Number(match[1]));
      return successfulFetchFixture(url);
    },
    marketValueStore: {
      hasCompleteSolarMarketValueYear({ year }) {
        return year === 2025;
      },
      listSolarMarketValuesForYear() {
        return null;
      },
      upsertSolarMarketValue() {}
    },
    nowIso: () => '2026-03-11T10:00:00.000Z'
  });

  await service.backfillMissingSolarMarketValues({
    years: [2023, 2024, 2025],
    maxYearsPerRun: 2,
    waitImpl: async () => {}
  });

  assert.deepEqual(requestedYears.sort(), [2023, 2024]);
});

test('market value service does not retry again on the same day after a failed fetch when the store records the attempt', async () => {
  const dbPath = createTempDbPath();
  const store = createTelemetryStore({
    dbPath,
    rawRetentionDays: 30,
    rollupIntervals: [300, 900, 3600]
  });

  try {
    let calls = 0;
    const service = createEnergyChartsMarketValueService({
      fetchImpl: async () => {
        calls += 1;
        throw new Error('offline');
      },
      marketValueStore: store,
      nowIso: () => '2026-03-11T11:00:00.000Z'
    });

    const first = await service.getSolarMarketValueSummary({ year: 2026 });
    const second = await service.getSolarMarketValueSummary({ year: 2026 });

    assert.deepEqual(first, { monthlyCtKwhByMonth: {}, annualCtKwhByYear: {} });
    assert.deepEqual(second, first);
    // ein Versuch = netztransparenz + Energy-Charts Monat/Jahr; der zweite Aufruf am selben Tag fragt nicht
    assert.equal(calls, 3);
  } finally {
    store.close();
  }
});

// M34 C4: Bis dahin speicherte DVhub fehlende Werte als 0. Eine echte amtliche 0 darf trotzdem nicht
// dauerhaft fehlen und nicht bei jedem Start neu abgefragt werden.
function jahrMitNull({ juni }) {
  const abrufe = [];
  return {
    abrufe,
    fetchImpl: async () => { throw new Error('direkte Quelle im Test nicht erlaubt'); },
    getCentralBaseUrl: () => 'http://127.0.0.1:9',
    centralFetchImpl: async (url) => {
      abrufe.push(String(url));
      const monthlyCtKwhByMonth = {};
      for (let m = 1; m <= 12; m++) monthlyCtKwhByMonth[`2024-${String(m).padStart(2, '0')}`] = m === 6 ? juni : 4 + m / 10;
      return { ok: true, json: async () => ({ monthlyCtKwhByMonth, annualCtKwhByYear: { 2024: 4.624 }, runningAnnualCtKwh: null }) };
    }
  };
}

// Jeder Aufruf ist ein Neustart: Datenbank neu öffnen, neuer Dienst.
async function nachNeustart(dbPath, quelle, tag, aktion) {
  const store = createTelemetryStore({ dbPath, rawRetentionDays: 45 });
  try {
    const service = createEnergyChartsMarketValueService({ ...quelle, marketValueStore: store, nowIso: () => `${tag}T10:00:00.000Z` });
    return await aktion(service, store);
  } finally { store.close(); }
}
const lesen = (service) => service.getSolarMarketValueSummary({ year: 2024 });

function alteNullSpeichern(store) {
  for (let m = 1; m <= 12; m++) {
    store.upsertSolarMarketValue({ scope: 'monthly', key: `2024-${String(m).padStart(2, '0')}`, ctKwh: m === 6 ? 0 : 4 + m / 10, source: 'netztransparenz' });
  }
  store.upsertSolarMarketValue({ scope: 'annual', key: '2024', ctKwh: 4.624, source: 'energy_charts' });
  store.markSolarMarketValueAttempt({ year: 2024, attemptedAt: '2026-11-01T10:00:00.000Z', status: 'official', error: null, cooldownUntil: null });
}

test('alte 0 in einem vollständigen Jahr: einmal nachfragen; ist sie amtlich, gilt sie und wird nie wieder abgefragt', async () => {
  const dbPath = createTempDbPath();
  const quelle = jahrMitNull({ juni: 0 });
  await nachNeustart(dbPath, quelle, '2026-11-28', (_service, store) => {
    alteNullSpeichern(store);
    const alt = store.listSolarMarketValuesForYear({ year: 2024 });
    assert.equal('2024-06' in alt.summary.monthlyCtKwhByMonth, false);
    assert.equal(alt.hasComplete, false);
  });
  const erster = await nachNeustart(dbPath, quelle, '2026-11-29', lesen);
  assert.equal(quelle.abrufe.length, 1);
  assert.equal(erster.monthlyCtKwhByMonth['2024-06'], 0);
  for (const tag of ['2026-11-29', '2026-11-30', '2027-01-15']) {
    const s = await nachNeustart(dbPath, quelle, tag, lesen);
    assert.equal(s.monthlyCtKwhByMonth['2024-06'], 0, tag);
    await nachNeustart(dbPath, quelle, tag, (service) => service.backfillMissingSolarMarketValues({ years: [2024], waitImpl: async () => {} }));
  }
  assert.equal(quelle.abrufe.length, 1, 'nach der Bestätigung kein weiterer Abruf, auch nach Neustarts und beim Nachholen');
  await nachNeustart(dbPath, quelle, '2027-01-16', (_service, store) => {
    assert.equal(store.getSolarMarketValue({ scope: 'monthly', key: '2024-06' }).source, 'netztransparenz:confirmed-zero');
    assert.equal(store.listSolarMarketValuesForYear({ year: 2024 }).hasComplete, true);
  });
});

test('alte 0, und die Quelle hat den Wert noch nicht: er fehlt, höchstens ein Abruf am Tag trotz Neustarts', async () => {
  const dbPath = createTempDbPath();
  const quelle = jahrMitNull({ juni: null });
  await nachNeustart(dbPath, quelle, '2026-11-28', (_service, store) => alteNullSpeichern(store));
  for (let start = 0; start < 4; start++) {
    const s = await nachNeustart(dbPath, quelle, '2026-11-29', lesen);
    assert.equal('2024-06' in s.monthlyCtKwhByMonth, false);
    await nachNeustart(dbPath, quelle, '2026-11-29', (service) => service.backfillMissingSolarMarketValues({ years: [2024], waitImpl: async () => {} }));
  }
  assert.equal(quelle.abrufe.length, 1);
  await nachNeustart(dbPath, quelle, '2026-11-30', lesen);
  assert.equal(quelle.abrufe.length, 2);
});

test('alte 0 wird durch den echten Wert ersetzt, die Herkunft bleibt ohne Zusatz', async () => {
  const dbPath = createTempDbPath();
  const quelle = jahrMitNull({ juni: 4.6 });
  await nachNeustart(dbPath, quelle, '2026-11-28', (_service, store) => alteNullSpeichern(store));
  assert.equal((await nachNeustart(dbPath, quelle, '2026-11-29', lesen)).monthlyCtKwhByMonth['2024-06'], 4.6);
  await nachNeustart(dbPath, quelle, '2026-11-30', (_service, store) => {
    const row = store.getSolarMarketValue({ scope: 'monthly', key: '2024-06' });
    assert.equal(row.ctKwh, 4.6);
    assert.equal(row.source, 'netztransparenz');
  });
});
