// test/family-kpi-demand.test.js — Familien-KPIs (heute/Monat/Jahr) werden nur
// gerechnet, solange das Dashboard abgefragt wird. Die Jahres-Zusammenfassung
// lädt die 15-min-Historie des ganzen Jahres (~100 MB Heap bei echtem Bestand);
// beim Booten und ohne Zuschauer war das reine Speicherlast.
import test from 'node:test';
import assert from 'node:assert/strict';
import { createFamilyService, FAMILY_DEMAND_WINDOW_MS } from '../services/family/index.js';

function ctxWithHistory() {
  const calls = [];
  let inFlight = 0, maxInFlight = 0;
  const ctx = {
    state: { victron: {}, meter: {}, epex: { data: [] }, energy: {} },
    getCfg: () => ({ family: {}, optimizer: {} }),
    pushLog: () => {},
    buildFallbackStatusPayload: () => ({}),
    historyApi: {
      async getSummary({ view }) {
        calls.push(view);
        inFlight++; maxInFlight = Math.max(maxInFlight, inFlight);
        await new Promise((r) => setTimeout(r, 5));
        inFlight--;
        return { body: { kpis: { pvKwh: 1, netEur: 2 } } };
      },
    },
  };
  return { ctx, calls, maxInFlight: () => maxInFlight };
}
const settle = () => new Promise((r) => setTimeout(r, 60));
// Wartet, bis die erwarteten Aufrufe da sind (höchstens 3 s), statt fest 60 ms: Monat und Jahr laufen nacheinander mit
// je 5 ms Verzögerung; unter Last (parallele Testläufe) reichten 60 ms nicht und der Test kippte ohne Codefehler.
async function settleUntil(pred, timeoutMs = 3000) {
  const end = Date.now() + timeoutMs;
  while (!pred() && Date.now() < end) await new Promise((r) => setTimeout(r, 10));
  await settle();
}

test('start(): kein Rechnen beim Booten', async (t) => {
  const { ctx, calls } = ctxWithHistory();
  const svc = createFamilyService(ctx);
  t.after(() => svc.close?.());
  await svc.start();
  await settle();
  assert.deepEqual(calls, []);
});

test('erster Dashboard-Abruf stößt heute + Monat + Jahr an; Monat und Jahr nacheinander', async (t) => {
  const { ctx, calls, maxInFlight } = ctxWithHistory();
  const svc = createFamilyService(ctx);
  t.after(() => svc.close?.());
  await svc.start();
  svc.buildFamilyStatus();
  await settleUntil(() => calls.length >= 3);
  assert.deepEqual(calls, ['day', 'month', 'year']);
  assert.equal(maxInFlight(), 1, 'nie zwei Zusammenfassungen gleichzeitig im Speicher');
  // weitere Abrufe im Fenster lösen nicht erneut aus
  svc.buildFamilyStatus();
  await settle();
  assert.deepEqual(calls, ['day', 'month', 'year']);
});

test('Timer rechnet nur, solange das Dashboard im Fenster abgefragt wurde', async (t) => {
  const { ctx, calls } = ctxWithHistory();
  t.mock.timers.enable({ apis: ['setInterval', 'Date'] });
  const svc = createFamilyService(ctx);
  t.after(() => svc.close?.());
  await svc.start();
  t.mock.timers.tick(60_000);
  await Promise.resolve();
  assert.deepEqual(calls, [], 'ohne Zuschauer: nichts');
  svc.buildFamilyStatus();                 // Dashboard offen → day (+ month/year async)
  const afterDemand = calls.length;
  t.mock.timers.tick(60_000);              // im Fenster → Timer rechnet „heute“
  await Promise.resolve();
  assert.ok(calls.length > afterDemand, 'Timer rechnet, solange jemand zuschaut');
  const before = calls.length;
  t.mock.timers.tick(FAMILY_DEMAND_WINDOW_MS + 60_000); // Dashboard zu
  await Promise.resolve();
  const n = calls.length;
  t.mock.timers.tick(60_000);
  await Promise.resolve();
  assert.equal(calls.length, n, 'nach Ablauf des Fensters rechnet der Timer nicht mehr');
  assert.ok(n >= before);
});

test('M34: Anlage oder Marktwert-Modus geändert → Monat und Jahr beim nächsten Takt neu, nicht bis zu 10 min alt', async (t) => {
  const { ctx, calls } = ctxWithHistory();
  let uep = { marketValueMode: 'annual', pvPlants: [{ kwp: 24.2 }] };
  ctx.getCfg = () => ({ family: {}, optimizer: {}, userEnergyPricing: uep });
  const svc = createFamilyService(ctx);
  t.after(() => svc.close?.());
  await svc.start();
  svc.buildFamilyStatus();
  await settleUntil(() => calls.length >= 3);
  assert.deepEqual(calls.filter((v) => v !== 'day'), ['month', 'year']);
  await svc.refreshTodayKpis(); // wie der 60-s-Takt
  await settle();
  assert.deepEqual(calls.filter((v) => v !== 'day'), ['month', 'year'], 'unverändert: Zwischenspeicher gilt');
  uep = { ...uep, pvPlants: [{ kwp: 24.2, commissionedAt: '2024-05-01' }] };
  await svc.refreshTodayKpis(); // nächster Takt: nach höchstens 1 min statt bis zu 10 min
  await settleUntil(() => calls.filter((v) => v !== 'day').length >= 4);
  assert.deepEqual(calls.filter((v) => v !== 'day'), ['month', 'year', 'month', 'year']);
});

test('Codex d6a0ad59: eine ältere, später fertige Abfrage überschreibt das Ergebnis der neuen Einstellung nicht', async (t) => {
  let uep = { marketValueMode: 'annual' };
  const pending = [];
  let inFlight = 0, maxInFlight = 0;
  const ctx = {
    state: { victron: {}, meter: {}, epex: { data: [] }, energy: {} },
    getCfg: () => ({ family: {}, optimizer: {}, userEnergyPricing: uep }),
    pushLog: () => {},
    buildFallbackStatusPayload: () => ({}),
    historyApi: {
      getSummary({ view }) {
        if (view === 'day') return Promise.resolve({ body: { kpis: {} } });
        const mode = uep.marketValueMode;
        inFlight++; maxInFlight = Math.max(maxInFlight, inFlight);
        return new Promise((resolve) => pending.push(() => { inFlight--; resolve({ body: { kpis: { pvKwh: mode === 'monthly' ? 2 : 1 } } }); }));
      },
    },
  };
  const svc = createFamilyService(ctx);
  t.after(() => svc.close?.());
  await svc.start();
  const first = svc.refreshTodayKpis();
  await first;
  await settleUntil(() => pending.length >= 1);
  uep = { marketValueMode: 'monthly' };        // Einstellung ändert sich, alte Abfrage läuft noch
  await svc.refreshTodayKpis();
  await settle();
  assert.equal(pending.length, 1, 'keine zweite Abfrage parallel');
  while (pending.length) { pending.shift()(); await settle(); }
  await settleUntil(() => pending.length === 0 && inFlight === 0);
  const status = await svc.buildFamilyStatus();
  assert.equal(maxInFlight, 1);
  assert.equal(status.periods.month.pvKwh, 2, 'Monat aus der neuen Einstellung');
  assert.equal(status.periods.year.pvKwh, 2, 'Jahr aus der neuen Einstellung');
});
