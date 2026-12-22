// test/pv-plant-consumers.test.js — welche Anlagengröße gilt wofür? (M34, C3; LUOX, EEBUS und Lizenz haben eigene Testdateien)
import test from 'node:test';
import assert from 'node:assert/strict';
import { applicableValuesNeeded, selectApplicableValueCtKwh, createBundesnetzagenturApplicableValueService } from '../bundesnetzagentur-applicable-values.js';
import { createHistoryRuntime, summarizeWeightedApplicableValue } from '../history-runtime.js';
import { createCurtailmentService } from '../services/curtailment/index.js';
import { resolveFeedInCap } from '../services/feed-in-cap/index.js';
import { createOrtsnetz } from '../services/ortsnetz/index.js';
import { pvConfig, ZWEITER_WR } from './helpers/pv-plant-config.js';

const fest = { kwp: 24.2, commissionedAt: '2025-06-01' };
const ohneGroesse = { totalKwp: null, confirmedKwp: 12, last: { lastSizeKwp: 30, lastBaseKwp: 30 } };
const zubauOffen = { totalKwp: 30, confirmedKwp: 24.2 };

test('Prozent-Deckel: ein Datum ändert ihn nicht, eine alte feste Anlage zählt nicht doppelt, Löschen lockert nicht', () => {
  const deckel = (o) => resolveFeedInCap({ ...pvConfig(o), feedInCap: { mode: 'pct60' } });
  const zweiWr = { totalKwp: 12.32, extra: ZWEITER_WR };
  assert.equal(deckel(zweiWr).limitW, 7392);
  assert.equal(deckel({ ...zweiWr, confirmedKwp: 24.2 }).limitW, 7392);
  assert.equal(deckel({ ...zweiWr, pvPlants: [fest] }).limitW, 14520);
  assert.equal(deckel({ ...zweiWr, pvPlants: [fest], confirmedKwp: 24.2 }).limitW, 14520);
  assert.equal(deckel(zubauOffen).limitW, 18000);
  assert.equal(deckel(ohneGroesse).limitW, 18000, 'zuletzt eingetragene Größe, der Deckel fällt nicht weg');
  assert.equal(deckel({ totalKwp: null }).error, 'kwp_missing', 'nie verknüpft: wie bisher');
});

const REF = {
  updatedAt: 'x',
  applicableValueTiersByMonth: { '2025-06': [{ upToKwp: 10, ctKwh: 8 }, { upToKwp: 40, ctKwh: 7 }] }, fullFeedApplicableValueTiersByMonth: {}
};
const anfragen = [];
const summary = () => ({ updatedAt: 'x', applicableValueCtKwhByMonth: {}, getApplicableValueCtKwh: (a) => { anfragen.push(a.kwp); return selectApplicableValueCtKwh(REF, a); } });

test('AW: offene Zubau-Frage und gelöschte Größe rechnen mit der bestätigten Größe', () => {
  const aw = (o) => summarizeWeightedApplicableValue({ pvPlants: pvConfig(o).userEnergyPricing.pvPlants, applicableValueSummary: summary() }).weightedApplicableValueCtKwh;
  const bestaetigt = aw({ totalKwp: 24.2, confirmedKwp: 24.2 });
  assert.equal(bestaetigt, 7.41);
  assert.equal(aw(zubauOffen), bestaetigt);
  assert.equal(aw({ totalKwp: 30, confirmedKwp: 30 }), 7.33, 'nach „nur korrigiert“');
  assert.equal(aw(ohneGroesse), aw({ totalKwp: 12, confirmedKwp: 12 }));
  assert.equal(aw({ pvPlants: [fest] }), bestaetigt, 'feste Anlage wie bisher');
});

test('BNetzA-Werte: ohne Datum nicht gebraucht, verknüpft schon (auch wenn die Größe gerade fehlt)', () => {
  assert.equal(applicableValuesNeeded(pvConfig()), false);
  for (const o of [{ confirmedKwp: 24.2 }, zubauOffen, ohneGroesse, { pvPlants: [fest] }]) assert.equal(applicableValuesNeeded(pvConfig(o)), true);
});

test('BNetzA-Abruf startet erst mit dem Datum der verknüpften Anlage', async () => {
  let cfg = pvConfig();
  const abrufe = [];
  const service = createBundesnetzagenturApplicableValueService({
    cachePath: null, getSource: () => 'dvhub', getCentralBaseUrl: () => 'http://127.0.0.1:9',
    isNeeded: () => applicableValuesNeeded(cfg), getPvPlants: () => cfg.userEnergyPricing.pvPlants, log: () => {},
    fetchImpl: async (url) => { abrufe.push(String(url)); throw new Error('kein Netz im Test'); },
    centralFetchImpl: async (url) => { abrufe.push(String(url)); throw new Error('kein Netz im Test'); }
  });
  await service.tick();
  assert.equal(abrufe.length, 0);
  cfg = pvConfig({ confirmedKwp: 24.2 });
  await service.tick();
  assert.ok(abrufe.length > 0);
});

function historie(o, { mispel = null, totalKwpForecast = null } = {}) {
  const cfg = pvConfig(o);
  const ts = '2026-10-10T10:00:00.000Z';
  return createHistoryRuntime({
    store: {
      listAggregatedEnergySlots: () => [{ ts, importKwh: 0, exportKwh: 60, pvKwh: 80, gridKwh: 0, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20 }],
      listPriceSlots: () => [{ ts, priceCtKwh: -5, priceEurMwh: -50 }]
    },
    getPricingConfig: () => cfg.userEnergyPricing,
    getForecastConfig: () => (totalKwpForecast === null ? cfg.forecast : { pv: { totalKwp: totalKwpForecast } }),
    getOptimizerConfig: () => ({ mispel: mispel || {} }),
    getApplicableValueSummary: () => { anfragen.length = 0; return summary(); },
    getCurrentDate: () => '2026-11-29'
  });
}

test('Historie: Volllaststunden mit der aktuellen Größe, ohne Größe keine; AW und §51 mit der bestätigten', async () => {
  const monat = async (o) => (await historie(o).getSummary({ view: 'month', date: '2026-10-10' })).kpis;
  const offen = await monat(zubauOffen);
  assert.equal(offen.configuredPvCapacityKwp, 30);
  assert.equal(offen.weightedApplicableValueCtKwh, 7.41);
  assert.ok(anfragen.length > 0 && anfragen.every((kwp) => kwp === 24.2), `Teil- und Volleinspeisung nur mit 24,2: ${anfragen}`);
  const fehlt = await monat(ohneGroesse);
  assert.equal(fehlt.configuredPvCapacityKwp, null);
  assert.equal(fehlt.pvFullLoadHours, null);
  assert.ok(fehlt.weightedApplicableValueCtKwh > 0);
  assert.equal((await monat({ pvPlants: [fest] })).configuredPvCapacityKwp, 24.2);
});

test('§51-Schwelle: eine noch nicht bestätigte Vergrößerung löst keine andere Regel aus', async () => {
  const regel = async (o) => (await historie({ ...o, commissionedAt: '2024-05-01' }).getSummary({ view: 'month', date: '2026-10-10' })).kpis.negPriceRule;
  assert.equal(await regel({ totalKwp: 450, confirmedKwp: 399 }), 'none');
  assert.equal(await regel({ totalKwp: 450, confirmedKwp: 450 }), 'tiered');
  assert.equal(await regel({ totalKwp: 399, confirmedKwp: 450 }), 'tiered');
});

test('§51-Schwelle: die verknüpfte Größe wird nicht gerundet, feste Anlagen rechnen wie bisher (Codex e0e61b3e)', async () => {
  const regel = async (o) => (await historie(o).getSummary({ view: 'month', date: '2026-10-10' })).kpis.negPriceRule;
  assert.equal(await regel({ totalKwp: 1.5, confirmedKwp: 1.996 }), 'none');
  assert.equal(await regel({ totalKwp: 1.5, confirmedKwp: 2 }), '15min');
  assert.equal(await regel({ pvPlants: [{ kwp: 1.996, commissionedAt: '2025-06-01' }] }), '15min', 'feste Anlage: Rundung wie bisher');
});

test('§51-Schwelle in MiSpeL: die verknüpfte Größe wird nicht gerundet (Codex e0e61b3e)', async () => {
  // MiSpeL nutzt dieselbe Regel: f26 ist die Menge mit anzulegendem Wert, bei −5 ct nach der Viertelstundenregel 0.
  const f26 = async (o) => {
    const r = await historie({ ...o }, { mispel: { mode: 'abgrenzung', startDate: '2026-10-01', pvKwp: 1.5, storageKwh: 10 } }).getMispelOverview({ year: 2026 });
    return r.abgrenzung.monate.find((m) => m.monat === '2026-10').f26;
  };
  assert.ok(await f26({ totalKwp: 1.5, confirmedKwp: 1.996 }) > 0);
  assert.equal(await f26({ totalKwp: 1.5, confirmedKwp: 2 }), 0);
});

test('MiSpeL: eigener Wert und Gesamt-kWp wie bisher, eine Verknüpfung allein liefert keine Größe', async () => {
  const kwp = async (o, opt) => (await historie(o, { mispel: { mode: 'none' }, ...opt }).getMispelOverview({ year: 2026 })).kwp;
  assert.equal(await kwp({ totalKwp: 12.32, confirmedKwp: 24.2, extra: ZWEITER_WR }), 12.32);
  assert.equal(await kwp({ totalKwp: 12.32, confirmedKwp: 24.2, extra: ZWEITER_WR }, { mispel: { mode: 'none', pvKwp: 20 } }), 20);
  assert.equal(await kwp(ohneGroesse), null);
  assert.equal(await kwp({ totalKwp: null, pvPlants: [fest] }), 24.2, 'feste Anlagen wie bisher');
});

test('Abregelung: aktuelle Größe, ohne Größe keine Rechnung mit einem gemerkten Wert', () => {
  const kWp = (o) => createCurtailmentService({ getCfg: () => pvConfig(o), pushLog: () => {} }, { store: {} }).resolveInputs().kWp;
  assert.equal(kWp(zubauOffen), 30);
  assert.equal(kWp({ totalKwp: 12.32, confirmedKwp: 24.2, extra: ZWEITER_WR }), 24.2);
  assert.equal(kWp(ohneGroesse), 0);
  assert.equal(kWp({ pvPlants: [fest] }), 24.2);
});

test('Ortsnetz: dieselbe Größe wie die Lizenz, auch ohne Lizenzdienst', async () => {
  const gesendet = async (o) => {
    const sent = [];
    const NOW = Date.parse('2026-11-29T12:00:00Z');
    const cfg = { ...pvConfig(o), ortsnetz: { enabled: true, latitude: 48.1, longitude: 9.4, sendPvForecast: false } };
    const svc = createOrtsnetz({ getCfg: () => cfg, pushLog: () => {}, state: {}, getAppVersion: () => ({ version: 'test' }) }, {
      fetchImpl: async (_url, opts) => { sent.push(JSON.parse(opts.body)); return { status: 202, json: async () => ({ accepted: true }) }; },
      now: () => NOW, getGridVoltage: () => ({ l1: 231, l2: 232, l3: 233, updatedAt: NOW })
    });
    await svc.tick();
    return sent[0]?.plant_capacity_kwp ?? null;
  };
  const r = await gesendet({ totalKwp: 12.32, confirmedKwp: 24.2, extra: ZWEITER_WR });
  assert.equal(r, 12.32);
  assert.equal(await gesendet({ pvPlants: [fest] }), 24.2);
});
