import test from 'node:test';
import assert from 'node:assert/strict';

import { createHistoryApiHandlers, createHistoryRuntime } from '../history-runtime.js';

const FIXED_CURRENT_DATE = '2027-04-02';

function createStoreFixture() {
  return {
    listAggregatedEnergySlots({ start, end, bucketSeconds }) {
      assert.ok(start);
      assert.ok(end);
      assert.equal(bucketSeconds, 900);
      return [
        {
          ts: '2026-03-09T11:00:00.000Z',
          importKwh: 1,
          exportKwh: 0,
          gridKwh: 1,
          pvKwh: 0.2,
          batteryKwh: 0,
          batteryChargeKwh: 0,
          batteryDischargeKwh: 0,
          loadKwh: 1.2,
          estimated: false,
          incomplete: false
        },
        {
          ts: '2026-03-09T11:15:00.000Z',
          importKwh: 0,
          exportKwh: 0.5,
          gridKwh: 0,
          pvKwh: 0.4,
          batteryKwh: -0.1,
          batteryChargeKwh: 0.1,
          batteryDischargeKwh: 0,
          loadKwh: 0,
          estimated: false,
          incomplete: false
        },
        {
          ts: '2026-03-10T11:00:00.000Z',
          importKwh: 2,
          exportKwh: 0,
          gridKwh: 2,
          pvKwh: 0.1,
          batteryKwh: 0,
          batteryChargeKwh: 0,
          batteryDischargeKwh: 0,
          loadKwh: 2.1,
          estimated: true,
          incomplete: true
        },
        {
          ts: '2026-04-01T10:00:00.000Z',
          importKwh: 0,
          exportKwh: 1,
          gridKwh: 0,
          pvKwh: 1.2,
          batteryKwh: -0.3,
          batteryChargeKwh: 0.3,
          batteryDischargeKwh: 0,
          loadKwh: 0,
          estimated: false,
          incomplete: false
        }
      ];
    },
    listPriceSlots() {
      return [
        {
          ts: '2026-03-09T11:00:00.000Z',
          priceCtKwh: 5,
          priceEurMwh: 50
        },
        {
          ts: '2026-03-09T11:15:00.000Z',
          priceCtKwh: 8,
          priceEurMwh: 80
        },
        {
          ts: '2026-04-01T10:00:00.000Z',
          priceCtKwh: 6,
          priceEurMwh: 60
        }
      ];
    }
  };
}

const pricingConfig = {
  mode: 'fixed',
  fixedGrossImportCtKwh: null,
  costs: {
    pvCtKwh: 6.38,
    batteryBaseCtKwh: 2,
    batteryLossMarkupPct: 20
  },
  periods: [
    {
      id: 'march-fixed',
      startDate: '2026-03-01',
      endDate: '2026-03-09',
      mode: 'fixed',
      fixedGrossImportCtKwh: 30
    }
  ]
};

test('history runtime computes slot-level import cost, export revenue, and unresolved counters', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({
    view: 'week',
    date: '2026-03-09',
    includeSlots: true
  });

  assert.equal(summary.kpis.importKwh, 3);
  assert.equal(summary.kpis.exportKwh, 0.5);
  assert.equal(summary.kpis.loadKwh, 3.3);
  assert.equal(summary.kpis.pvKwh, 0.7);
  assert.equal(summary.kpis.batteryChargeKwh, 0.1);
  assert.equal(summary.kpis.batteryDischargeKwh, 0);
  assert.equal(summary.kpis.selfConsumptionKwh, 3.3);
  assert.equal(summary.kpis.gridShareKwh, 3);
  assert.equal(summary.kpis.pvShareKwh, 0.3);
  assert.equal(summary.kpis.batteryShareKwh, 0);
  assert.equal(summary.kpis.importCostEur, 0.3);
  assert.equal(summary.kpis.exportRevenueEur, 0.04);
  assert.equal(summary.kpis.pvCostEur, 0.02);
  assert.equal(summary.kpis.selfConsumptionCostEur, 0.32);
  assert.equal(summary.kpis.opportunityCostEur, 0.01);
  assert.equal(summary.kpis.netEur, -0.28);
  assert.deepEqual(summary.meta.unresolved, {
    missingImportPriceSlots: 1,
    missingMarketPriceSlots: 0,
    incompleteSlots: 1,
    estimatedSlots: 1,
    slotCount: 3
  });
  assert.equal(summary.series.financial.length, 3);
  assert.equal(summary.series.prices[0].userImportPriceCtKwh, 30);
  assert.equal(summary.rows[0].gridCostEur, 0.3);
  assert.equal(summary.rows[0].pvCostEur, 0.01);
  assert.equal(summary.rows[0].loadKwh, 1.2);
  assert.equal(summary.rows[0].pvKwh, 0.6);
  assert.equal(summary.rows[0].batteryChargeKwh, 0.1);
  assert.equal(summary.rows[0].batteryDischargeKwh, 0);
  assert.equal(summary.rows[0].selfConsumptionKwh, 1.2);
  assert.equal(summary.rows[0].gridShareKwh, 1);
  assert.equal(summary.rows[0].pvShareKwh, 0.2);
  assert.equal(summary.rows[0].batteryShareKwh, 0);
});

test('history runtime splits self-consumption cost across grid pv and battery shares', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            importKwh: 0.4,
            exportKwh: 0,
            gridKwh: 0.4,
            pvKwh: 0.4,
            batteryKwh: 0.2,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0.2,
            loadKwh: 1,
            estimated: true,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            priceCtKwh: 5,
            priceEurMwh: 50
          }
        ];
      }
    },
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({
    view: 'day',
    date: '2026-03-09'
  });

  assert.equal(summary.kpis.gridCostEur, 0.12);
  assert.equal(summary.kpis.pvCostEur, 0.03);
  assert.equal(summary.kpis.batteryCostEur, 0.02);
  assert.equal(summary.kpis.selfConsumptionCostEur, 0.17);
  assert.equal(summary.kpis.selfConsumptionKwh, 1);
  assert.equal(summary.kpis.opportunityCostEur, 0.03);
  assert.equal(summary.kpis.netEur, -0.17);
  assert.equal(summary.meta.unresolved.estimatedSlots, 1);
  assert.deepEqual(summary.series.financial[0], {
    ts: '2026-03-09T11:00:00.000Z',
    gridCostEur: 0.12,
    pvCostEur: 0.03,
    batteryCostEur: 0.02,
    avoidedImportGrossEur: 0.18,
    avoidedImportPvGrossEur: 0.12,
    avoidedImportBatteryGrossEur: 0.06,
    selfConsumptionCostEur: 0.17,
    opportunityCostEur: 0.03,
    opportunityCostPvEur: 0.02,
    opportunityCostBatteryEur: 0.01,
    importCostEur: 0.12,
    exportRevenueEur: 0,
    netEur: -0.17
  });
});

test('history runtime computes avoided import gross values for slots, rows, and kpis', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            importKwh: 0.4,
            exportKwh: 0,
            gridKwh: 0.4,
            pvKwh: 0.4,
            batteryKwh: 0.2,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0.2,
            loadKwh: 1,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            priceCtKwh: 5,
            priceEurMwh: 50
          }
        ];
      }
    },
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({
    view: 'day',
    date: '2026-03-09'
  });

  assert.equal(summary.kpis.avoidedImportGrossEur, 0.18);
  assert.equal(summary.kpis.avoidedImportPvGrossEur, 0.12);
  assert.equal(summary.kpis.avoidedImportBatteryGrossEur, 0.06);
  assert.equal(summary.rows[0].avoidedImportGrossEur, 0.18);
  assert.equal(summary.rows[0].avoidedImportPvGrossEur, 0.12);
  assert.equal(summary.rows[0].avoidedImportBatteryGrossEur, 0.06);
  assert.equal(summary.slots[0].avoidedImportGrossEur, 0.18);
  assert.equal(summary.slots[0].avoidedImportPvGrossEur, 0.12);
  assert.equal(summary.slots[0].avoidedImportBatteryGrossEur, 0.06);
});

test('history runtime matches export revenue per slot even when price timestamps only align by bucket', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T10:00:05.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-03-09T10:15:05.000Z',
            importKwh: 0,
            exportKwh: 1.5,
            gridKwh: 0,
            pvKwh: 1.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          {
            ts: '2026-03-09T10:00:00.000Z',
            priceCtKwh: 10,
            priceEurMwh: 100
          },
          {
            ts: '2026-03-09T10:15:00.000Z',
            priceCtKwh: 12,
            priceEurMwh: 120
          }
        ];
      }
    },
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({
    view: 'week',
    date: '2026-03-09',
    includeSlots: true
  });

  assert.equal(summary.slots[0].exportRevenueEur, 0.05);
  assert.equal(summary.slots[1].exportRevenueEur, 0.18);
  assert.equal(summary.kpis.exportRevenueEur, 0.23);
  assert.equal(summary.rows[0].exportRevenueEur, 0.23);
});

test('history runtime prices all imported energy with the import tariff even when part of the slot is not direct load share', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            importKwh: 1,
            exportKwh: 0.5,
            gridKwh: 1,
            pvKwh: 2,
            batteryKwh: -1.5,
            batteryChargeKwh: 1.5,
            batteryDischargeKwh: 0,
            loadKwh: 1,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            priceCtKwh: 5,
            priceEurMwh: 50
          }
        ];
      }
    },
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({
    view: 'day',
    date: '2026-03-09'
  });

  assert.equal(summary.kpis.importKwh, 1);
  assert.equal(summary.kpis.gridShareKwh, 0.33);
  assert.equal(summary.kpis.importCostEur, 0.3);
  assert.equal(summary.kpis.gridCostEur, 0.3);
});

test('history runtime exposes aggregated net-analysis payloads with real export costs separated from avoided import', async () => {
  const pricing = {
    mode: 'fixed',
    fixedGrossImportCtKwh: 30,
    costs: {
      pvCtKwh: 6.38,
      batteryBaseCtKwh: 2,
      batteryLossMarkupPct: 20
    },
    periods: []
  };
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 0.6,
            batteryKwh: 0.4,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0.4,
            batteryToGridKwh: 0.4,
            solarToGridKwh: 0.6,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-03-10T10:00:00.000Z',
            importKwh: 2,
            exportKwh: 0,
            gridKwh: 2,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            solarDirectUseKwh: 0.5,
            loadKwh: 2.5,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          {
            ts: '2026-03-09T10:00:00.000Z',
            priceCtKwh: 12,
            priceEurMwh: 120
          },
          {
            ts: '2026-03-10T10:00:00.000Z',
            priceCtKwh: 5,
            priceEurMwh: 50
          }
        ];
      }
    },
    getPricingConfig: () => pricing,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const week = await runtime.getSummary({
    view: 'week',
    date: '2026-03-09',
    includeSlots: true
  });
  const month = await runtime.getSummary({
    view: 'month',
    date: '2026-03-09',
    includeSlots: true
  });
  const year = await runtime.getSummary({
    view: 'year',
    date: '2026-03-09'
  });
  // Ohne ?slots=1 keine 15-min-Daten in Woche/Monat (Monat waren 7,5 MB) —
  // Kennzahlen, Tageszeilen und Diagramme bleiben gleich.
  const monthLean = await runtime.getSummary({ view: 'month', date: '2026-03-09' });
  assert.deepEqual(monthLean.slots, []);
  assert.deepEqual(monthLean.series, { financial: [], energy: [], prices: [] });
  assert.ok(month.slots.length > 0, 'mit includeSlots kommen die Slots');
  assert.deepEqual(monthLean.kpis, month.kpis);
  assert.deepEqual(monthLean.rows, month.rows);
  assert.deepEqual(monthLean.charts, month.charts);

  assert.deepEqual(week.charts.periodCombinedBars[0], {
    label: '2026-03-09',
    importKwh: 0,
    exportKwh: 1,
    loadKwh: 0,
    pvKwh: 0.6,
    pvAcKwh: 0,
    solarDirectUseKwh: 0,
    solarToBatteryKwh: 0,
    solarToGridKwh: 0.6,
    gridDirectUseKwh: 0,
    gridToBatteryKwh: 0,
    batteryDirectUseKwh: 0,
    batteryToGridKwh: 0.4,
    batteryChargeKwh: 0,
    batteryDischargeKwh: 0.4,
    // Akku der zweiten GX-Anlage (21.10.2026): ohne zweite Anlage 0.
    secondSolarToBatteryKwh: 0,
    secondGridToBatteryKwh: 0,
    secondBatteryDirectUseKwh: 0,
    secondBatteryToGridKwh: 0,
    secondBatteryChargeKwh: 0,
    secondBatteryDischargeKwh: 0,
    batteryToSecondBatteryKwh: 0,
    secondBatteryToBatteryKwh: 0,
    cycles: null,
    selfConsumptionKwh: 0,
    gridShareKwh: 0,
    pvShareKwh: 0,
    batteryShareKwh: 0,
    secondBatteryShareKwh: 0,
    exportRevenueEur: 0.12,
    gridCostEur: 0,
    pvCostEur: 0.04,
    batteryCostEur: 0.04,
    avoidedImportGrossEur: 0,
    avoidedImportPvGrossEur: 0,
    avoidedImportBatteryGrossEur: 0,
    opportunityCostEur: 0,
    opportunityCostPvEur: 0,
    opportunityCostBatteryEur: 0,
    selfConsumptionCostEur: 0.08,
    netEur: 0.04,
    grossReturnEur: 0.04,
    premiumEligibleExportKwh: 1,
    premiumValuedExportKwh: 0,
    marketPremiumEur: null,
    marketPremiumCtKwh: null,
    estimatedSlots: 0,
    incompleteSlots: 0
  });
  assert.equal(week.charts.periodCombinedBars[1].gridCostEur, 0.6);
  assert.equal(week.charts.periodCombinedBars[1].pvCostEur, 0.03);
  assert.equal(week.charts.periodCombinedBars[1].batteryCostEur, 0);
  assert.equal(week.charts.periodCombinedBars[1].avoidedImportGrossEur, 0.15);
  assert.equal(week.charts.periodCombinedBars[1].netEur, -0.63);
  assert.equal(week.charts.periodCombinedBars[1].grossReturnEur, -0.48);
  assert.equal(week.kpis.exportRevenueEur, 0.12);
  assert.equal(week.kpis.gridCostEur, 0.6);
  assert.equal(week.kpis.pvCostEur, 0.07);
  assert.equal(week.kpis.batteryCostEur, 0.04);
  assert.equal(week.kpis.avoidedImportGrossEur, 0.15);
  assert.equal(week.kpis.netEur, -0.59);
  assert.equal(week.kpis.grossReturnEur, -0.44);
  assert.equal(month.charts.periodCombinedBars[0].pvCostEur, 0.04);
  assert.equal(month.charts.periodCombinedBars[0].grossReturnEur, 0.04);
  assert.equal(month.charts.periodCombinedBars[1].netEur, -0.63);
  assert.equal(year.charts.periodCombinedBars[0].exportRevenueEur, 0.12);
  assert.equal(year.charts.periodCombinedBars[0].pvCostEur, 0.07);
  assert.equal(year.charts.periodCombinedBars[0].batteryCostEur, 0.04);
  assert.equal(year.charts.periodCombinedBars[0].avoidedImportGrossEur, 0.15);
  assert.equal(year.charts.periodCombinedBars[0].netEur, -0.59);
  assert.equal(year.charts.periodCombinedBars[0].grossReturnEur, -0.44);
});

test('history runtime groups day, week, month, and year views with correct totals', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const day = await runtime.getSummary({ view: 'day', date: '2026-03-09' });
  const week = await runtime.getSummary({ view: 'week', date: '2026-03-09', includeSlots: true });
  const month = await runtime.getSummary({ view: 'month', date: '2026-03-09', includeSlots: true });
  const year = await runtime.getSummary({ view: 'year', date: '2026-03-09' });

  assert.equal(day.rows.length, 2);
  assert.equal(week.rows.length, 2);
  assert.equal(week.rows[0].label, '2026-03-09');
  assert.equal(month.rows.length, 2);
  assert.equal(year.rows.length, 2);
  assert.equal(year.rows[0].label, '2026-03');
  assert.equal(year.rows[1].label, '2026-04');
});

test('history runtime aggregates export and premium-eligible energy without cumulative rounding loss', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-01-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 0.335,
            gridKwh: 0,
            pvKwh: 0.335,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:15:00.000Z',
            importKwh: 0,
            exportKwh: 0.335,
            gridKwh: 0,
            pvKwh: 0.335,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:30:00.000Z',
            importKwh: 0,
            exportKwh: 0.335,
            gridKwh: 0,
            pvKwh: 0.335,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-01-10T10:15:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-01-10T10:30:00.000Z', priceCtKwh: 6, priceEurMwh: 60 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {},
      annualCtKwhByYear: {
        2026: 5.5
      }
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  assert.equal(year.kpis.exportKwh, 1.01);
  assert.equal(year.rows[0].exportKwh, 1.01);
  assert.equal(year.kpis.premiumEligibleExportKwh, 1.01);
});

test('history runtime computes §51 EEG Förder-Verlängerung from negative-price slots (15min rule)', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
          { ts: '2026-01-10T10:15:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
          { ts: '2026-01-10T10:30:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
          { ts: '2026-01-10T10:45:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false }
        ];
      },
      listPriceSlots() {
        return [
          // two negative quarter-hours → AW=0 → 2 × 15min = 0,5 h Verlängerung
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
          { ts: '2026-01-10T10:15:00.000Z', priceCtKwh: -1, priceEurMwh: -10 },
          { ts: '2026-01-10T10:30:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
          { ts: '2026-01-10T10:45:00.000Z', priceCtKwh: 6, priceEurMwh: 60 }
        ];
      }
    },
    // Commissioned under the Solarspitzengesetz (≥ 2025-02-25, ≥ 2 kWp) → 15min rule.
    getPricingConfig: () => ({ ...pricingConfig, pvPlants: [{ kwp: 10, commissionedAt: '2025-03-01' }] }),
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: { 2026: 5.5 } }),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: { '2025-03': 7.5 } }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const month = await runtime.getSummary({ view: 'month', date: '2026-01-15', includeSlots: true });
  assert.equal(month.kpis.negPriceRule, '15min');
  assert.equal(month.kpis.eegExtensionHours, 0.5); // 2 negative quarter-hours × 0,25 h
  assert.equal(month.kpis.eegExtensionMonths, 0); // 0,5 h / 730,5 → rundet auf 0 Monate
});

test('history runtime reports no §51 Förder-Verlängerung for plants not subject to §51 (rule none)', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false }
        ];
      },
      listPriceSlots() {
        return [{ ts: '2026-01-10T10:00:00.000Z', priceCtKwh: -3, priceEurMwh: -30 }];
      }
    },
    // Commissioned 2014 → pre-2016 → no §51 curtailment regardless of negative prices.
    getPricingConfig: () => ({ ...pricingConfig, pvPlants: [{ kwp: 10, commissionedAt: '2014-06-01' }] }),
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: { 2026: 5.5 } }),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: {} }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const month = await runtime.getSummary({ view: 'month', date: '2026-01-15', includeSlots: true });
  assert.equal(month.kpis.negPriceRule, 'none');
  assert.equal(month.kpis.eegExtensionHours, 0);
  assert.equal(month.kpis.eegExtensionMonths, 0);
});

// --- Fix #6 (26-06): §51 hour-streak must count ACROSS the lower view-range boundary. ---
//
// A negative-price streak that begins the calendar day BEFORE range.startDate and runs
// over midnight into the first in-range hours must keep its running consecutive-hour count.
// The pre-pass loaded slots only for the View-Range window, so the streak counter reset to 0
// at the lower boundary → the first in-range hours were §51-UNDER-counted, and the affected
// result of one and the same hour depended on which View-Range was chosen.
//
// Berlin is UTC+1 in early March 2026 (DST starts 2026-03-29), so:
//   2026-03-09T20:00Z → Berlin 2026-03-09 21:00   (pre-range for a 2026-03-10 day view)
//   2026-03-09T21:00Z → Berlin 2026-03-09 22:00   (pre-range)
//   2026-03-09T22:00Z → Berlin 2026-03-09 23:00   (pre-range)
//   2026-03-09T23:00Z → Berlin 2026-03-10 00:00   (FIRST in-range hour)
//   2026-03-10T00:00Z → Berlin 2026-03-10 01:00   (in-range)
//
// 4h rule (EEG 2021, ≥400 kWp): affected once consecutiveNegativeHours >= 4. Three pre-range
// negative hours + the first in-range negative hour = 4 → the first in-range hour is affected.
//
// The store mocks are RANGE-AWARE: they filter a master dataset by the requested {start,end}.
// So the current (range-only) load never sees the pre-range hours (RED), while a lookback-
// extended pre-pass that requests an earlier start WILL pull them in (GREEN), without changing
// the existing range-bounded behaviour of the other KPIs.

function createCrossBoundaryStreakStore(masterEnergy, masterPrices) {
  // Hour-bucketed master slots; each carries a single mid-hour quarter-slot for simplicity.
  const inWindow = (ts, start, end) => ts >= start && ts < end;
  return {
    listAggregatedEnergySlots({ start, end, bucketSeconds }) {
      assert.equal(bucketSeconds, 900);
      return masterEnergy.filter((s) => inWindow(s.ts, start, end));
    },
    listPriceSlots({ start, end }) {
      return masterPrices.filter((p) => inWindow(p.ts, start, end));
    }
  };
}

const CROSS_BOUNDARY_PRICING = {
  // Commissioned 2021 → 2021–2022 window, ≥400 kWp → 4h rule.
  pvPlants: [{ kwp: 500, commissionedAt: '2021-04-15' }],
  costs: { pvCtKwh: 6.38, batteryBaseCtKwh: 2, batteryLossMarkupPct: 20 }
};

// Master data: a 4-hour negative streak spanning the 2026-03-10 lower range boundary.
// Each hour gets one quarter-slot at :00 of the UTC hour; the hourly average is that price.
const CROSS_BOUNDARY_ENERGY = [
  // pre-range (Berlin 2026-03-09 21:00 / 22:00 / 23:00)
  { ts: '2026-03-09T20:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
  { ts: '2026-03-09T21:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
  { ts: '2026-03-09T22:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
  // first in-range hour (Berlin 2026-03-10 00:00) — 4th consecutive negative hour → affected
  { ts: '2026-03-09T23:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
  // second in-range hour (Berlin 2026-03-10 01:00) — 5th consecutive negative hour → affected
  { ts: '2026-03-10T00:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false }
];
const CROSS_BOUNDARY_PRICES = [
  { ts: '2026-03-09T20:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
  { ts: '2026-03-09T21:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
  { ts: '2026-03-09T22:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
  { ts: '2026-03-09T23:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
  { ts: '2026-03-10T00:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 }
];

function findSlot(summary, ts) {
  return summary.slots.find((s) => s.ts === ts);
}

test('§51 cross-boundary streak: first in-range hour is affected (4h rule, day view)', async () => {
  const runtime = createHistoryRuntime({
    store: createCrossBoundaryStreakStore(CROSS_BOUNDARY_ENERGY, CROSS_BOUNDARY_PRICES),
    getPricingConfig: () => CROSS_BOUNDARY_PRICING,
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: { 2026: 5.5 } }),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: { '2021-04': 7.5 } }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const day = await runtime.getSummary({ view: 'day', date: '2026-03-10' });
  assert.equal(day.kpis.negPriceRule, '4h');

  // The first in-range hour (Berlin 2026-03-10 00:00 == 2026-03-09T23:00Z) is the 4th
  // consecutive negative hour of a streak that started the previous evening → MUST be affected.
  const firstInRange = findSlot(day, '2026-03-09T23:00:00.000Z');
  assert.ok(firstInRange, 'first in-range hour slot present in day view');
  assert.equal(
    firstInRange.isNegPriceAffected, true,
    'first in-range hour must be §51-affected (streak crosses the lower range boundary)'
  );
});

test('§51 cross-boundary streak: same hour is window-INDEPENDENT (day vs week)', async () => {
  const make = () => createHistoryRuntime({
    store: createCrossBoundaryStreakStore(CROSS_BOUNDARY_ENERGY, CROSS_BOUNDARY_PRICES),
    getPricingConfig: () => CROSS_BOUNDARY_PRICING,
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: { 2026: 5.5 } }),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: { '2021-04': 7.5 } }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  // The week containing 2026-03-10 starts Monday 2026-03-09, so the pre-range negative hours
  // fall INSIDE the week window — the week view naturally counts the full streak. The day view
  // starts exactly on the boundary. The affected result of the SAME hour must be identical.
  const day = await make().getSummary({ view: 'day', date: '2026-03-10' });
  const week = await make().getSummary({ view: 'week', date: '2026-03-10', includeSlots: true });

  const hourTs = '2026-03-09T23:00:00.000Z'; // Berlin 2026-03-10 00:00, in BOTH ranges
  const dayHour = findSlot(day, hourTs);
  const weekHour = findSlot(week, hourTs);
  assert.ok(dayHour && weekHour, 'the boundary hour is present in both day and week views');
  assert.equal(
    dayHour.isNegPriceAffected, weekHour.isNegPriceAffected,
    'same hour must yield the same §51-affected result regardless of the chosen View-Range'
  );
  assert.equal(weekHour.isNegPriceAffected, true, 'week view counts the full cross-midnight streak');
});

test('§51 streak at the absolute data start legitimately begins at 0 (no artificial lookahead)', async () => {
  // No slot exists before the in-range data. Only 3 consecutive in-range negative hours, which
  // is BELOW the 4h threshold → NOTHING may be marked affected. This must hold before AND after
  // the lookback fix: an empty lookback must NOT fabricate a streak.
  const energy = [
    { ts: '2026-03-10T08:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
    { ts: '2026-03-10T09:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false },
    { ts: '2026-03-10T10:00:00.000Z', importKwh: 0, exportKwh: 0.5, gridKwh: 0, pvKwh: 0.5, batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 0, estimated: false, incomplete: false }
  ];
  const prices = [
    { ts: '2026-03-10T08:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
    { ts: '2026-03-10T09:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 },
    { ts: '2026-03-10T10:00:00.000Z', priceCtKwh: -2, priceEurMwh: -20 }
  ];
  const runtime = createHistoryRuntime({
    store: createCrossBoundaryStreakStore(energy, prices),
    getPricingConfig: () => CROSS_BOUNDARY_PRICING,
    getSolarMarketValueSummary: () => ({ monthlyCtKwhByMonth: {}, annualCtKwhByYear: { 2026: 5.5 } }),
    getApplicableValueSummary: () => ({ applicableValueCtKwhByMonth: { '2021-04': 7.5 } }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const day = await runtime.getSummary({ view: 'day', date: '2026-03-10' });
  assert.equal(day.kpis.negPriceRule, '4h');
  for (const slot of day.slots) {
    assert.equal(
      slot.isNegPriceAffected, false,
      `no slot may be §51-affected — only 3 in-range negative hours (< 4h threshold), no pre-range data (${slot.ts})`
    );
  }
  assert.equal(day.kpis.negPriceAffectedSlots, 0, 'zero §51-affected slots at the data start');
});

test('history runtime omits slot-level series payloads for annual responses', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-03-09' });

  assert.deepEqual(year.series, {
    financial: [],
    energy: [],
    prices: []
  });
  assert.deepEqual(year.slots, []);
  assert.equal(year.charts.periodCombinedBars.length, 2);
});

test('history runtime reads annual energy slots in monthly chunks to limit peak memory', async () => {
  const calls = [];
  const runtime = createHistoryRuntime({
    store: {
      listMaterializedEnergySlots(args) {
        calls.push(args);
        return [];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  await runtime.getSummary({
    view: 'year',
    date: '2026-03-09',
    solarMarketValues: {
      annualCtKwhByYear: {},
      monthlyCtKwhByMonth: {},
      availableMonthsByYear: {}
    }
  });

  assert.equal(calls.length, 12);
  assert.deepEqual(calls[0], {
    start: '2025-12-31T23:00:00.000Z',
    end: '2026-01-31T23:00:00.000Z',
    sourceKinds: ['vrm_import', 'local_live']
  });
  assert.deepEqual(calls[11], {
    start: '2026-11-30T23:00:00.000Z',
    end: '2026-12-31T23:00:00.000Z',
    sourceKinds: ['vrm_import', 'local_live']
  });
});

test('history runtime exposes chart-ready series with split costs and estimation metadata', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const day = await runtime.getSummary({ view: 'day', date: '2026-03-09' });
  const week = await runtime.getSummary({ view: 'week', date: '2026-03-09', includeSlots: true });

  assert.equal(Array.isArray(day.charts?.dayEnergyLines), true);
  assert.equal(day.charts.dayEnergyLines[0].label, '12:00');
  assert.equal(day.charts.dayEnergyLines[0].loadKwh, 1.2);
  assert.equal(day.charts.dayEnergyLines[1].estimated, false);
  assert.equal(Array.isArray(day.charts?.dayPriceLines), true);
  assert.equal(day.charts.dayPriceLines[0].marketPriceCtKwh, 5);
  assert.equal(Array.isArray(day.charts?.dayFinancialLines), true);
  assert.equal(day.charts.dayFinancialLines[0].gridCostEur, 0.3);
  assert.equal(day.charts.dayFinancialLines[0].opportunityCostEur, 0.01);
  assert.equal(Array.isArray(week.charts?.periodFinancialBars), true);
  assert.equal(week.charts.periodFinancialBars[0].label, '2026-03-09');
  assert.equal(week.charts.periodFinancialBars[0].gridCostEur, 0.3);
  assert.equal(week.charts.periodFinancialBars[0].pvCostEur, 0.01);
  assert.equal(week.charts.periodFinancialBars[0].batteryCostEur, 0);
  assert.equal(Array.isArray(week.charts?.periodCombinedBars), true);
  assert.equal(week.charts.periodCombinedBars[0].loadKwh, 1.2);
  assert.equal(week.charts.periodCombinedBars[0].importKwh, 1);
  assert.equal(week.charts.periodCombinedBars[0].selfConsumptionKwh, 1.2);
  assert.equal(week.charts.periodFinancialBars[1].estimatedSlots, 1);
  assert.deepEqual(week.meta.unresolved, {
    missingImportPriceSlots: 1,
    missingMarketPriceSlots: 0,
    incompleteSlots: 1,
    estimatedSlots: 1,
    slotCount: 3
  });
});

test('history runtime carries extended vrm flow values into rows and kpis', async () => {
  const slots = [
    {
      ts: '2026-03-08T11:00:00.000Z',
      importKwh: 0.3,
      exportKwh: 0.45,
      gridKwh: 0,
      pvKwh: 1.4,
      pvAcKwh: 0.5,
      batteryKwh: 0.2,
      batteryChargeKwh: 0.4,
      batteryDischargeKwh: 0.2,
      loadKwh: 1.05,
      solarDirectUseKwh: 0.7,
      solarToBatteryKwh: 0.3,
      solarToGridKwh: 0.4,
      gridDirectUseKwh: 0.2,
      gridToBatteryKwh: 0.1,
      batteryDirectUseKwh: 0.15,
      batteryToGridKwh: 0.05,
      estimated: false,
      incomplete: false
    }
  ];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots: () => slots,
      listPriceSlots: () => []
    },
    getPricingConfig: () => ({}),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const summary = await runtime.getSummary({ view: 'day', date: '2026-03-08' });

  assert.equal(summary.kpis.solarDirectUseKwh, 0.7);
  assert.equal(summary.kpis.pvAcKwh, 0.5);
  assert.equal(summary.kpis.gridToBatteryKwh, 0.1);
  assert.equal(summary.kpis.batteryToGridKwh, 0.05);
  assert.equal(summary.rows[0].pvAcKwh, 0.5);
  assert.equal(summary.rows[0].solarToGridKwh, 0.4);
  assert.equal(summary.rows[0].batteryDirectUseKwh, 0.15);
  assert.equal(summary.charts.dayEnergyLines[0].pvAcKwh, 0.5);
  assert.equal(summary.charts.dayEnergyLines[0].solarDirectUseKwh, 0.7);
});

// Seit 05.11.2026 (Entscheidung B: eigene Messwerte zuerst, VRM fuellt auf)
// liest der Rohdaten-Ausweichpfad beide Quellen in EINER Abfrage; der Speicher
// waehlt je Reihe und Viertelstunde (energy-source-rule.js). Vorher galt fuer
// vergangene Tage nur der VRM-Import, fuer heute nur die eigenen Werte.
test('history runtime reads past days and the current day from both scopes, the store picks per series', async () => {
  const calls = [];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots(input) {
        calls.push(input);
        return [];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => ({}),
    getCurrentDate: () => '2026-03-10'
  });

  await runtime.getSummary({ view: 'day', date: '2026-03-09' });
  await runtime.getSummary({ view: 'day', date: '2026-03-10' });

  assert.deepEqual(calls[0].scopes, ['history', 'live']);
  assert.deepEqual(calls[1].scopes, ['history', 'live']);
});

test('history runtime reads ranges that span today in one query over both scopes', async () => {
  const calls = [];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots(input) {
        calls.push(input);
        return [];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => ({}),
    getCurrentDate: () => '2026-03-10'
  });

  await runtime.getSummary({ view: 'week', date: '2026-03-10', includeSlots: true });

  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0].scopes, ['history', 'live']);
  assert.equal(calls[0].start, '2026-03-08T23:00:00.000Z');
  assert.equal(calls[0].end, '2026-03-15T23:00:00.000Z');
});

test('history runtime reads materialized slots first and falls back to aggregated raw slots only when needed', async () => {
  let materializedCalls = 0;
  let rawCalls = 0;
  const runtime = createHistoryRuntime({
    store: {
      listMaterializedEnergySlots() {
        materializedCalls += 1;
        return [];
      },
      listAggregatedEnergySlots() {
        rawCalls += 1;
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            importKwh: 1,
            exportKwh: 0,
            gridKwh: 1,
            pvKwh: 0,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 1,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => ({}),
    getCurrentDate: () => '2026-03-10'
  });

  const summary = await runtime.getSummary({ view: 'day', date: '2026-03-09' });

  assert.equal(materializedCalls, 1);
  assert.equal(rawCalls, 1);
  assert.equal(summary.rows.length, 1);
});

test('history runtime derives current-year solar market value from monthly values weighted by exported energy', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2026-03': 5,
        '2026-04': 7
      },
      annualCtKwhByYear: {}
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-03-09' });

  assert.equal(year.rows[0].solarMarketValueCtKwh, 5);
  assert.equal(year.rows[0].solarCompensationEur, 0.03);
  assert.equal(year.rows[1].solarMarketValueCtKwh, 7);
  assert.equal(year.rows[1].solarCompensationEur, 0.07);
  assert.deepEqual(year.meta.solarMarketValue, {
    year: 2026,
    annualCtKwh: 6.33,
    source: 'derived_monthly_weighted',
    availableMonths: 2
  });
  assert.equal(year.kpis.solarCompensationEur, 0.1);
});

// Chrissi 21.10.2026: laufender Jahresmarktwert kommt zentral von dvhub.online
// (amtliche Monate × bundesweite Solarerzeugung) — es zählt der deutschlandweite
// Wert, nicht die eigene Einspeisung der Anlage.
test('history runtime nimmt den deutschlandweiten laufenden Jahresmarktwert von dvhub.online', async () => {
  const runtime = createHistoryRuntime({
    store: createStoreFixture(),
    getPricingConfig: () => pricingConfig,
    getCurrentDate: () => '2026-10-21', // laufendes Jahr
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: { '2026-03': 5, '2026-04': 7 },
      annualCtKwhByYear: {},
      runningAnnualCtKwh: 5.301
    })
  });
  const year = await runtime.getSummary({ view: 'year', date: '2026-03-09' });
  assert.deepEqual(year.meta.solarMarketValue, {
    year: 2026, annualCtKwh: 5.3, source: 'running_national', availableMonths: 2
  });
  assert.equal(year.kpis.annualMarketValueCtKwh, 5.3);
});

test('history runtime uses official annual solar market value for completed years', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2025-02-01T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 2,
            gridKwh: 0,
            pvKwh: 2,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => pricingConfig,
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {},
      annualCtKwhByYear: {
        2025: 4.5
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2025-06-01' });

  assert.deepEqual(year.meta.solarMarketValue, {
    year: 2025,
    annualCtKwh: 4.5,
    source: 'official_annual',
    availableMonths: 0
  });
  assert.equal(year.kpis.solarCompensationEur, 0.09);
});

test('history runtime computes weighted applicable value and premium-eligible export for annual premium input', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-01-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:15:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:30:00.000Z',
            importKwh: 0,
            exportKwh: 0.25,
            gridKwh: 0,
            pvKwh: 0.25,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-01-10T10:15:00.000Z', priceCtKwh: -1, priceEurMwh: -10 },
          { ts: '2026-01-10T10:30:00.000Z', priceCtKwh: 0, priceEurMwh: 0 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' },
        { kwp: 5, commissionedAt: '2023-09-01' }
      ]
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2,
        '2023-09': 7.5
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  assert.equal(year.kpis.weightedApplicableValueCtKwh, 7.97);
  assert.equal(year.kpis.premiumEligibleExportKwh, 1.25);
});

test('history runtime resolves plant-specific applicable values via lookup function for equal commissioning months', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-01-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 5, commissionedAt: '2023-09-01' },
        { kwp: 50, commissionedAt: '2023-09-20' }
      ]
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      getApplicableValueCtKwh({ commissionedAt, kwp }) {
        assert.match(commissionedAt, /^2023-09-/);
        return kwp <= 10 ? 8.2 : 6.8;
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  assert.equal(year.kpis.weightedApplicableValueCtKwh, 6.93);
  assert.equal(year.meta.marketPremium.configuredPlantCount, 2);
  assert.equal(year.meta.marketPremium.resolvedPlantCount, 2);
});

test('history runtime computes annual market premium from official annual market value and weighted applicable value', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-01-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:15:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-01-10T10:30:00.000Z',
            importKwh: 0,
            exportKwh: 0.25,
            gridKwh: 0,
            pvKwh: 0.25,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-01-10T10:15:00.000Z', priceCtKwh: -1, priceEurMwh: -10 },
          { ts: '2026-01-10T10:30:00.000Z', priceCtKwh: 0, priceEurMwh: 0 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' },
        { kwp: 5, commissionedAt: '2023-09-01' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {},
      annualCtKwhByYear: {
        2026: 5.5
      }
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2,
        '2023-09': 7.5
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  assert.equal(year.kpis.annualMarketValueCtKwh, 5.5);
  assert.equal(year.kpis.weightedApplicableValueCtKwh, 7.97);
  assert.equal(year.kpis.premiumEligibleExportKwh, 1.25);
  assert.equal(year.kpis.marketPremiumEur, 0.03);
});

test('history runtime derives current-year market premium from available monthly market values until the official annual value exists', async () => {
  const energySlots = [
    {
      ts: '2027-01-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 1,
      gridKwh: 0,
      pvKwh: 1,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    },
    {
      ts: '2027-02-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 0.5,
      gridKwh: 0,
      pvKwh: 0.5,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    },
    {
      ts: '2027-03-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 0.25,
      gridKwh: 0,
      pvKwh: 0.25,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    }
  ];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        return energySlots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2027-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2027-02-10T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 },
          { ts: '2027-03-10T10:00:00.000Z', priceCtKwh: -1, priceEurMwh: -10 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2027-01': 5.5,
        '2027-02': 4.5
      },
      annualCtKwhByYear: {}
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2027-06-01' });

  // M34: Ersatz-Jahreswert mit der § 51a-Monatstabelle gewichtet (87 × 5,5 + 189 × 4,5) / 276 = 4,815,
  // vorher mit der eigenen Einspeisung (5,17). In jeder Ansicht gleich.
  assert.equal(year.kpis.annualMarketValueCtKwh, 4.82);
  assert.equal(year.kpis.weightedApplicableValueCtKwh, 8.2);
  assert.equal(year.kpis.premiumEligibleExportKwh, 1.5);
  assert.equal(year.kpis.marketPremiumEur, 0.05);
  // M34: Ersatz-Jahreswert heißt jetzt derived_annual und ist als vorläufig gekennzeichnet.
  assert.equal(year.meta.marketPremium.source, 'derived_annual');
  assert.equal(year.meta.marketPremium.provisional, true);
  assert.equal(year.meta.marketPremium.availableMarketValueMonths, 2);
});

test('history runtime exposes monthly and cross-month weekly market premium rates for aggregate rows', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        const slots = [
          {
            ts: '2026-01-31T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-02-01T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-02-15T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 2,
            gridKwh: 0,
            pvKwh: 2,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
        return slots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-31T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-02-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
          { ts: '2026-02-15T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2026-01': 5.5,
        '2026-02': 4.5
      },
      annualCtKwhByYear: {
        2026: 5.17
      }
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const week = await runtime.getSummary({ view: 'week', date: '2026-02-01', includeSlots: true });
  const month = await runtime.getSummary({ view: 'month', date: '2026-02-15', includeSlots: true });
  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  const januaryWeekRow = week.rows.find((row) => row.label === '2026-01-31');
  const februaryWeekRow = week.rows.find((row) => row.label === '2026-02-01');
  // M34 (Übergabe 02.12.): Im Jahresmodus rechnen Zeilen und Karten mit demselben Jahreswert (8,2 − 5,17 = 3,03),
  // nicht mehr jede Zeile mit ihrem Monatswert.
  assert.equal(januaryWeekRow?.premiumEligibleExportKwh, 1);
  assert.equal(januaryWeekRow?.marketPremiumEur, 0.03);
  assert.equal(januaryWeekRow?.marketPremiumCtKwh, 3.03);
  assert.equal(februaryWeekRow?.premiumEligibleExportKwh, 0.5);
  assert.equal(februaryWeekRow?.marketPremiumEur, 0.02);
  assert.equal(februaryWeekRow?.marketPremiumCtKwh, 3.03);
  assert.equal(week.kpis.premiumEligibleExportKwh, 1.5);
  assert.equal(week.kpis.periodMarketValueCtKwh, 5.17);
  assert.equal(week.kpis.marketPremiumEur, 0.05);
  assert.equal(week.kpis.marketPremiumCtKwh, 3.03);
  assert.equal(week.meta.marketPremium.displaySource, 'official_annual');

  assert.equal(month.rows[0].label, '2026-02-01');
  assert.equal(month.rows[0].marketPremiumEur, 0.02);
  assert.equal(month.rows[0].marketPremiumCtKwh, 3.03);
  assert.equal(month.rows[1].label, '2026-02-15');
  assert.equal(month.rows[1].marketPremiumEur, 0.06);
  assert.equal(month.rows[1].marketPremiumCtKwh, 3.03);
  assert.equal(month.kpis.periodMarketValueCtKwh, 5.17);
  assert.equal(month.kpis.marketPremiumEur, 0.08);
  assert.equal(month.kpis.marketPremiumCtKwh, 3.03);
  assert.equal(month.meta.marketPremium.displaySource, 'official_annual');

  assert.equal(year.rows[0].label, '2026-01');
  assert.equal(year.rows[0].marketPremiumEur, 0.03);
  assert.equal(year.rows[0].marketPremiumCtKwh, 3.03);
  assert.equal(year.rows[1].label, '2026-02');
  assert.equal(year.rows[1].marketPremiumEur, 0.08);
  assert.equal(year.rows[1].marketPremiumCtKwh, 3.03);
  assert.equal(year.kpis.periodMarketValueCtKwh, 5.17);
  assert.equal(year.kpis.marketPremiumEur, 0.11);
  assert.equal(year.kpis.marketPremiumCtKwh, 3.03);
});

test('history runtime uses monthly market value for month view when no annual value exists yet', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        const slots = [
          {
            ts: '2027-02-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
        return slots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2027-02-10T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2027-02': 4.5
      },
      annualCtKwhByYear: {}
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const month = await runtime.getSummary({ view: 'month', date: '2027-02-10', includeSlots: true });

  assert.equal(month.kpis.periodMarketValueCtKwh, 4.5);
  assert.equal(month.kpis.marketPremiumCtKwh, 3.7);
  assert.equal(month.kpis.marketPremiumEur, 0.02);
  // M34: Jahresmodus ohne amtlichen/laufenden Jahreswert → Ersatz-Jahreswert (hier nur Februar), vorläufig.
  assert.equal(month.meta.marketPremium.displaySource, 'derived_annual');
  assert.equal(month.meta.marketPremium.provisional, true);
});

test('history runtime keeps month premium on monthly market values when configured globally', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        const slots = [
          {
            ts: '2026-02-01T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-02-15T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 2,
            gridKwh: 0,
            pvKwh: 2,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
        return slots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2026-02-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
          { ts: '2026-02-15T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      marketValueMode: 'monthly',
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2026-02': 4.5
      },
      annualCtKwhByYear: {
        2026: 5.17
      }
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const month = await runtime.getSummary({ view: 'month', date: '2026-02-15', includeSlots: true });

  assert.equal(month.kpis.periodMarketValueCtKwh, 4.5);
  assert.equal(month.kpis.marketPremiumCtKwh, 3.7);
  assert.equal(month.kpis.marketPremiumEur, 0.09);
  // M34: eine gemeinsame Bezeichnung je Marktwert-Art.
  assert.equal(month.meta.marketPremium.displaySource, 'official_monthly');
});

test('history runtime sums yearly premium from monthly market values when configured globally', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        const slots = [
          {
            ts: '2026-01-31T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-02-01T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 0.5,
            gridKwh: 0,
            pvKwh: 0.5,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          },
          {
            ts: '2026-02-15T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 2,
            gridKwh: 0,
            pvKwh: 2,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
        return slots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-31T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2026-02-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
          { ts: '2026-02-15T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      marketValueMode: 'monthly',
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2026-01': 5.5,
        '2026-02': 4.5
      },
      annualCtKwhByYear: {
        2026: 5.17
      }
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  assert.equal(year.rows[0].marketPremiumEur, 0.03);
  assert.equal(year.rows[1].marketPremiumEur, 0.09);
  assert.equal(year.kpis.periodMarketValueCtKwh, 4.79);
  assert.equal(year.kpis.marketPremiumEur, 0.12);
  assert.equal(year.kpis.marketPremiumCtKwh, 3.41);
  // M34: mehrere Monatswerte im Zeitraum → 'mixed' (Beträge unverändert).
  assert.equal(year.meta.marketPremium.source, 'mixed');
  assert.equal(year.meta.marketPremium.displaySource, 'mixed');
  assert.equal(year.meta.marketPremium.marketValueMode, 'monthly');
});

test('history runtime counts current-year premium-eligible export for all non-negative price slots even when later months lack market values', async () => {
  const energySlots = [
    {
      ts: '2027-01-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 1,
      gridKwh: 0,
      pvKwh: 1,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    },
    {
      ts: '2027-02-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 0.5,
      gridKwh: 0,
      pvKwh: 0.5,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    },
    {
      ts: '2027-03-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 0.25,
      gridKwh: 0,
      pvKwh: 0.25,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    }
  ];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        return energySlots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2027-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2027-02-10T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 },
          { ts: '2027-03-10T10:00:00.000Z', priceCtKwh: 0, priceEurMwh: 0 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2027-01': 5.5,
        '2027-02': 4.5
      },
      annualCtKwhByYear: {}
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2027-06-01' });

  assert.equal(year.kpis.premiumEligibleExportKwh, 1.75);
  // M34: Ersatz-Jahreswert 4,815 (§ 51a-Tabelle) → 1,75 × (8,2 − 4,815) = 5,92 ct (vorher mit 5,17: 0,05 €).
  assert.equal(year.kpis.marketPremiumEur, 0.06);
});

test('history runtime derives annual premium eur from the displayed annual premium rate for all eligible export in running annual mode', async () => {
  const energySlots = [
    {
      ts: '2027-01-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 1,
      gridKwh: 0,
      pvKwh: 1,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    },
    {
      ts: '2027-02-10T10:00:00.000Z',
      importKwh: 0,
      exportKwh: 9,
      gridKwh: 0,
      pvKwh: 9,
      batteryKwh: 0,
      batteryChargeKwh: 0,
      batteryDischargeKwh: 0,
      loadKwh: 0,
      estimated: false,
      incomplete: false
    }
  ];
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots({ start, end }) {
        return energySlots.filter((slot) => slot.ts >= start && slot.ts < end);
      },
      listPriceSlots() {
        return [
          { ts: '2027-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 },
          { ts: '2027-02-10T10:00:00.000Z', priceCtKwh: 4, priceEurMwh: 40 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2027-01': 11.02
      },
      annualCtKwhByYear: {}
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 7.2
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2027-06-01' });

  // M34: Null-Grenze (EEG Anlage 1 Nr. 3.1.2 Satz 2): AW 7,2 unter dem Marktwert 11,02 → 0 statt −0,38 €.
  assert.equal(year.meta.marketPremium.source, 'derived_annual');
  assert.equal(year.kpis.premiumEligibleExportKwh, 10);
  assert.equal(year.kpis.marketPremiumCtKwh, 0);
  assert.equal(year.kpis.marketPremiumEur, 0);
});

test('history runtime uses a provisional annual value for past years until the official annual market value exists (M34)', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-01-10T10:00:00.000Z',
            importKwh: 0,
            exportKwh: 1,
            gridKwh: 0,
            pvKwh: 1,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 0,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [
          { ts: '2026-01-10T10:00:00.000Z', priceCtKwh: 6, priceEurMwh: 60 }
        ];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' }
      ]
    }),
    getSolarMarketValueSummary: () => ({
      monthlyCtKwhByMonth: {
        '2026-01': 5.5
      },
      annualCtKwhByYear: {}
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {
        '2021-04': 8.2
      }
    })
  });

  const year = await runtime.getSummary({ view: 'year', date: '2026-06-01' });

  // M34: Bis der amtliche Jahreswert da ist, gilt ein vorläufiger (hier aus dem einzigen Monatswert),
  // statt gar keiner Prämie. Ein Wert eines anderen Jahres wird nie verwendet.
  assert.equal(year.kpis.annualMarketValueCtKwh, 5.5);
  assert.equal(year.kpis.weightedApplicableValueCtKwh, 8.2);
  assert.equal(year.kpis.premiumEligibleExportKwh, 1);
  assert.equal(year.kpis.marketPremiumEur, 0.03);
  assert.equal(year.meta.marketPremium.provisional, true);
});

test('history runtime exposes pv full-load hours from configured plant capacity', async () => {
  const runtime = createHistoryRuntime({
    store: {
      listAggregatedEnergySlots() {
        return [
          {
            ts: '2026-03-09T11:00:00.000Z',
            importKwh: 0,
            exportKwh: 0,
            gridKwh: 0,
            pvKwh: 29.7,
            batteryKwh: 0,
            batteryChargeKwh: 0,
            batteryDischargeKwh: 0,
            loadKwh: 29.7,
            estimated: false,
            incomplete: false
          }
        ];
      },
      listPriceSlots() {
        return [];
      }
    },
    getPricingConfig: () => ({
      ...pricingConfig,
      pvPlants: [
        { kwp: 10, commissionedAt: '2021-04-15' },
        { kwp: 19.7, commissionedAt: '2023-09-01' }
      ]
    }),
    getCurrentDate: () => FIXED_CURRENT_DATE
  });

  const day = await runtime.getSummary({ view: 'day', date: '2026-03-09' });

  assert.equal(day.kpis.configuredPvCapacityKwp, 29.7);
  assert.equal(day.kpis.pvFullLoadHours, 1);
});

test('history summary API validates views and delegates to the runtime', async () => {
  let called = 0;
  let backfillInput = null;
  const solarCalls = [];
  const handlers = createHistoryApiHandlers({
    historyRuntime: {
      getSummary(input) {
        called += 1;
        return { ok: true, echo: input };
      }
    },
    historyImportManager: {
      async backfillMissingPriceHistory(input) {
        backfillInput = input;
        return { ok: true, requestedDays: 1 };
      }
    },
    telemetryEnabled: true,
    defaultBzn: 'DE-LU',
    appVersion: {
      name: 'dvhub',
      version: '0.3.0',
      revision: 'ea104c9',
      versionLabel: 'v0.3.0+ea104c9'
    },
    getSolarMarketValueSummary: async ({ year }) => {
      solarCalls.push(year);
      return {
        monthlyCtKwhByMonth: { [`${year}-03`]: 4.5 },
        annualCtKwhByYear: {}
      };
    }
  });

  const invalid = await handlers.getSummary({ view: 'quarter', date: '2026-03-09' });
  const valid = await handlers.getSummary({ view: 'month', date: '2026-03-09' });
  const week = await handlers.getSummary({ view: 'week', date: '2026-03-09' });
  const backfill = await handlers.postPriceBackfill({ view: 'week', date: '2026-03-09' });

  assert.equal(invalid.status, 400);
  assert.match(invalid.body.error, /view/i);
  assert.equal(valid.status, 200);
  // M34: der Lader für Marktwerte weiterer Jahre wird mitgegeben (Woche über Neujahr, „Alle“).
  const { loadSolarMarketValues: validLoader, ...validEcho } = valid.body.echo;
  const { loadSolarMarketValues: weekLoader, ...weekEcho } = week.body.echo;
  assert.equal(typeof validLoader, 'function');
  assert.equal(typeof weekLoader, 'function');
  assert.deepEqual(validEcho, {
    view: 'month',
    date: '2026-03-09',
    includeSlots: false,
    // T3 (23.11.2026): geschätzte Anbieterpreise zählen standardmäßig mit.
    estimated: 'include',
    solarMarketValues: {
      monthlyCtKwhByMonth: { '2026-03': 4.5 },
      annualCtKwhByYear: {}
    }
  });
  assert.deepEqual(weekEcho, {
    view: 'week',
    date: '2026-03-09',
    includeSlots: false,
    estimated: 'include',
    solarMarketValues: {
      monthlyCtKwhByMonth: { '2026-03': 4.5 },
      annualCtKwhByYear: {}
    }
  });
  assert.equal(valid.body.app.versionLabel, 'v0.3.0+ea104c9');
  assert.equal(backfill.status, 200);
  assert.equal(backfill.body.requestedDays, 1);
  assert.deepEqual(solarCalls, [2026, 2026]);
  assert.deepEqual(await validLoader(2025), { monthlyCtKwhByMonth: { '2025-03': 4.5 }, annualCtKwhByYear: {} });
  assert.deepEqual(solarCalls, [2026, 2026, 2025]);
  assert.deepEqual(backfillInput, {
    bzn: 'DE-LU',
    start: '2026-03-08T23:00:00.000Z',
    end: '2026-03-15T23:00:00.000Z'
  });
  assert.equal(called, 2);
});

test('history price backfill API without a range delegates bounds selection to the import manager', async () => {
  let backfillInput = null;
  const handlers = createHistoryApiHandlers({
    historyRuntime: {
      getSummary() {
        return { ok: true };
      }
    },
    historyImportManager: {
      async backfillMissingPriceHistory(input) {
        backfillInput = input;
        return { ok: true, requestedDays: 3 };
      }
    },
    telemetryEnabled: true,
    defaultBzn: 'DE-LU'
  });

  const backfill = await handlers.postPriceBackfill({});

  assert.equal(backfill.status, 200);
  assert.equal(backfill.body.requestedDays, 3);
  assert.deepEqual(backfillInput, {
    bzn: 'DE-LU',
    start: null,
    end: null
  });
});

// ============================================================
// DV Comparison KPI tests (Plan 01-02)
// ============================================================

function createDvStore({ energySlots, priceSlots = [] } = {}) {
  return {
    listAggregatedEnergySlots() {
      return energySlots;
    },
    listPriceSlots() {
      return priceSlots;
    }
  };
}

test('getSummary month view: hypFullFeedInEur uses Volleinspeisung AW minus 0.4 ct/kWh on total pvKwh', async () => {
  // pvKwh=100, AW_VOLL=12.35 -> hypFullFeedInEur = 100 * (12.35-0.4) / 100 = 11.95
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 50, pvKwh: 100,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 50
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: ({ year, pvPlants } = {}) => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ commissionedAt, kwp, feedType } = {}) {
        // Volleinspeisung: 12.35, Teileinspeisung: 7.79
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.hypFullFeedInEur, 11.95,
    'hypFullFeedInEur = pvKwh * (AW_VOLL - 0.4) / 100 = 100 * 11.95/100');
});

test('getSummary month view: hypSurplusFeedInEur uses Teileinspeisung AW minus 0.4 ct/kWh on exportKwh', async () => {
  // exportKwh=60, AW_TEIL=7.79 -> hypSurplusFeedInEur = 60 * (7.79-0.4) / 100 = 4.43
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.hypSurplusFeedInEur, 4.43,
    'hypSurplusFeedInEur = exportKwh * (AW_TEIL - 0.4) / 100 = 60 * 7.39/100');
});

test('getSummary month view: dvExcessEur = dvRevenueEur - hypSurplusFeedInEur', async () => {
  // exportKwh=60, price=10ct -> exportRevenue=6.00
  // marketPremium=0 (no AW market value)
  // hypSurplusFeedInEur=4.43 -> dvExcessEur = 6.00 - 4.43 = 1.57
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 10, priceEurMwh: 100 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  // exportRevenueEur = 60 * 10 / 100 = 6.00 (no market premium)
  assert.equal(summary.kpis.dvExcessEur, 1.57,
    'dvExcessEur = dvRevenueEur(6.00) - hypSurplusFeedInEur(4.43)');
});

test('getSummary month view: dvCostEur equals dvCostMonthlyEur for month view', async () => {
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 10, pvKwh: 20,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 10
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.dvCostEur, 8.50, 'dvCostEur = dvCostMonthlyEur for month view');
});

test('getSummary year view: dvCostEur scales by number of active months', async () => {
  // 3 slots in 3 different months with exportKwh > 0
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-01-15T10:00:00.000Z',
          importKwh: 0, exportKwh: 10, pvKwh: 20,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 10
        },
        {
          ts: '2025-02-15T10:00:00.000Z',
          importKwh: 0, exportKwh: 10, pvKwh: 20,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 10
        },
        {
          ts: '2025-03-15T10:00:00.000Z',
          importKwh: 0, exportKwh: 10, pvKwh: 20,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 10
        }
      ],
      priceSlots: [
        { ts: '2025-01-15T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
        { ts: '2025-02-15T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 },
        { ts: '2025-03-15T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2026-02-01'
  });

  const summary = await runtime.getSummary({ view: 'year', date: '2025-01-01' });
  assert.equal(summary.kpis.dvCostEur, 25.50, 'dvCostEur = 3 active months * 8.50 = 25.50');
});

test('getSummary month view: dvNetAdvantageEur = dvExcessEur - dvCostEur', async () => {
  // exportKwh=60, price=10ct -> exportRevenue=6.00
  // hypSurplusFeedInEur=4.43 -> dvExcessEur=1.57
  // dvCostMonthlyEur=8.50 -> dvNetAdvantageEur = 1.57 - 8.50 = -6.93
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 10, priceEurMwh: 100 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.dvNetAdvantageEur, -6.93,
    'dvNetAdvantageEur = dvExcessEur(1.57) - dvCostEur(8.50) = -6.93');
});

test('getSummary: DV comparison fields are null when AW is null (no BNetzA data)', async () => {
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    // No getApplicableValueCtKwh function -> uses applicableValueCtKwhByMonth lookup
    // Empty byMonth map -> null AW for all plants
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {}
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.hypFullFeedInEur, null, 'hypFullFeedInEur null when AW is null');
  assert.equal(summary.kpis.hypSurplusFeedInEur, null, 'hypSurplusFeedInEur null when AW is null');
  assert.equal(summary.kpis.dvExcessEur, null, 'dvExcessEur null when AW is null');
  assert.equal(summary.kpis.dvNetAdvantageEur, null, 'dvNetAdvantageEur null when AW is null');
});

test('getSummary day view: DV comparison fields are null (only month/year views)', async () => {
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-03-01'
  });

  const summary = await runtime.getSummary({ view: 'day', date: '2025-03-01' });
  assert.equal(summary.kpis.hypFullFeedInEur, null, 'hypFullFeedInEur null for day view');
  assert.equal(summary.kpis.hypSurplusFeedInEur, null, 'hypSurplusFeedInEur null for day view');
  assert.equal(summary.kpis.dvExcessEur, null, 'dvExcessEur null for day view');
  assert.equal(summary.kpis.dvNetAdvantageEur, null, 'dvNetAdvantageEur null for day view');
});

test('getSummary month view: negative price slot reduces eligible pvKwh for full-feed EV calc', async () => {
  // Plant: commissionedAt=2025-03-01, kwp=10 -> 15min rule (Solarspitzengesetz)
  // Slot 1: priceCtKwh=-5 (negative) -> pvKwh excluded from hypFullFeedInEur
  // Slot 2: priceCtKwh=5 (positive) -> pvKwh included
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 30, pvKwh: 50,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        },
        {
          ts: '2025-03-01T10:15:00.000Z',
          importKwh: 0, exportKwh: 30, pvKwh: 50,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: -5, priceEurMwh: -50 },
        { ts: '2025-03-01T10:15:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      // 10 kWp plant commissioned 2025-03-01 -> 15min rule applies (Solarspitzengesetz, >= 2 kWp)
      pvPlants: [{ commissionedAt: '2025-03-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  // Only slot 2 pvKwh=50 is eligible (slot 1 has negative price -> 15min rule)
  // hypFullFeedInEur = 50 * (12.35 - 0.4) / 100 = 50 * 11.95 / 100 = 5.975 -> 5.98
  assert.equal(summary.kpis.hypFullFeedInEur, 5.98,
    'Only non-negative-price slot pvKwh counted for hypFullFeedInEur');
});

test('getSummary month view: rule=none plant keeps all pvKwh even when price is negative', async () => {
  // Plant commissioned 2010 -> no curtailment rule
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 50, pvKwh: 100,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 50
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: -5, priceEurMwh: -50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2010-06-01', kwp: 5 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        // Pre-EEG 2023: only one AW, no full-feed distinction
        return 12.35;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  // rule=none: all 100 pvKwh eligible even with negative price
  // hypFullFeedInEur = 100 * (12.35 - 0.4) / 100 = 11.95
  assert.equal(summary.kpis.hypFullFeedInEur, 11.95,
    'Pre-2016 plant (rule=none): pvKwh not reduced by negative price curtailment');
});

test('getSummary month view: pre-EEG-2023 plant falls back to single AW for both full and surplus EV', async () => {
  // For pre-EEG 2023 plants, getApplicableValueCtKwh returns null for feedType='full'
  // -> fallback to partial AW
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 50, pvKwh: 100,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 50
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 5, priceEurMwh: 50 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2020-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        // Pre-EEG 2023: only partial feed AW exists, full returns null
        return feedType === 'full' ? null : 9.50;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  // Both scenarios use same AW=9.50 (fallback from null full to partial)
  // hypFullFeedInEur = 100 * (9.50 - 0.4) / 100 = 9.10
  // hypSurplusFeedInEur = 50 * (9.50 - 0.4) / 100 = 4.55
  assert.equal(summary.kpis.hypFullFeedInEur, 9.10,
    'Pre-EEG 2023 plant: falls back to partial AW for full-feed scenario');
  assert.equal(summary.kpis.hypSurplusFeedInEur, 4.55,
    'Pre-EEG 2023 plant: uses partial AW for surplus scenario');
});

test('getSummary month view: dvRevenueEur = exportRevenueEur + marketPremiumCtTotal/100', async () => {
  // exportKwh=60, priceCtKwh=10 -> exportRevenueEur = 60 * 10 / 100 = 6.00
  // No monthly market value -> marketPremiumCtTotal=0 -> dvRevenueEur = 6.00
  // dvRevenueCtKwh = 6.00 / 60 * 100 = 10 ct/kWh
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 60, pvKwh: 80,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 20
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 10, priceEurMwh: 100 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh({ feedType } = {}) {
        return feedType === 'full' ? 12.35 : 7.79;
      }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'month', date: '2025-03-01', includeSlots: true });
  assert.equal(summary.kpis.dvRevenueEur, 6.00,
    'dvRevenueEur = exportRevenueEur(6.00) + marketPremium(0)');
  assert.equal(summary.kpis.dvRevenueCtKwh, 10,
    'dvRevenueCtKwh = dvRevenueEur / exportKwh * 100 = 6.00 / 60 * 100 = 10');
});

test('getSummary day view: dvRevenueEur and dvRevenueCtKwh are null', async () => {
  const runtime = createHistoryRuntime({
    store: createDvStore({
      energySlots: [
        {
          ts: '2025-03-01T10:00:00.000Z',
          importKwh: 0, exportKwh: 10, pvKwh: 15,
          gridKwh: 0, batteryKwh: 0,
          batteryChargeKwh: 0, batteryDischargeKwh: 0, loadKwh: 5
        }
      ],
      priceSlots: [
        { ts: '2025-03-01T10:00:00.000Z', priceCtKwh: 8, priceEurMwh: 80 }
      ]
    }),
    getPricingConfig: () => ({
      pvPlants: [{ commissionedAt: '2023-06-01', kwp: 10 }],
      dvCostMonthlyEur: 8.50
    }),
    getApplicableValueSummary: () => ({
      applicableValueCtKwhByMonth: {},
      getApplicableValueCtKwh() { return 7.79; }
    }),
    getCurrentDate: () => '2025-04-15'
  });

  const summary = await runtime.getSummary({ view: 'day', date: '2025-03-01' });
  assert.equal(summary.kpis.dvRevenueEur, null, 'dvRevenueEur null for day view');
  assert.equal(summary.kpis.dvRevenueCtKwh, null, 'dvRevenueCtKwh null for day view');
});

// ---------------------------------------------------------------------------
// T-LICENSE-KWP-GATING Increment 3: PV-KPI-Summen-Cap (Pro-Tier-Enforcement).
// Kappt NUR die Erzeugungs-/Einspeise-Summen auf capKwp × Slot-Stunden; die
// Ökonomie + gemessene Netz-/Akku-Summen + Roh-Slots bleiben echt. No-op ohne
// Pro-max_kwp (getCapKwp()==null) und für ehrliche Anlagen (real ≤ Lizenz).
// ---------------------------------------------------------------------------

function capTestStore() {
  const slots = [
    {
      // 3,0 kWh in einem 15-min-Slot = 12 kW Mittel — überschreitet einen
      // 4-kWp-Deckel (capKwhSlot = 4 × 0,25 = 1,0 kWh) klar.
      ts: '2026-05-01T10:00:00.000Z',
      importKwh: 0, exportKwh: 2.0, gridKwh: 0,
      pvKwh: 3.0, pvAcKwh: 3.0,
      solarDirectUseKwh: 0.5, solarToBatteryKwh: 0.5, solarToGridKwh: 2.0,
      batteryKwh: 0.5, batteryChargeKwh: 0.5, batteryDischargeKwh: 0,
      loadKwh: 0.5, estimated: false, incomplete: false
    },
    {
      ts: '2026-05-01T10:15:00.000Z',
      importKwh: 0.1, exportKwh: 0, gridKwh: 0.1,
      pvKwh: 0.2, pvAcKwh: 0.2,
      solarDirectUseKwh: 0.2, solarToBatteryKwh: 0, solarToGridKwh: 0,
      batteryKwh: 0, batteryChargeKwh: 0, batteryDischargeKwh: 0,
      loadKwh: 0.3, estimated: false, incomplete: false
    }
  ];
  return {
    listAggregatedEnergySlots() { return slots; },
    listPriceSlots() {
      return [
        { ts: '2026-05-01T10:00:00.000Z', priceCtKwh: 10, priceEurMwh: 100 },
        { ts: '2026-05-01T10:15:00.000Z', priceCtKwh: 10, priceEurMwh: 100 }
      ];
    }
  };
}

const CAP_PRICING = { mode: 'fixed', costs: { pvCtKwh: 6 } };

test('Increment 3: getCapKwp()==null → PV-KPI-Summen ungekappt (Community/Pro L/Legacy)', async () => {
  const runtime = createHistoryRuntime({
    store: capTestStore(),
    getPricingConfig: () => CAP_PRICING,
    getCurrentDate: () => FIXED_CURRENT_DATE
    // getCapKwp default () => null
  });
  const s = await runtime.getSummary({ view: 'day', date: '2026-05-01' });
  assert.equal(s.kpis.pvKwh, 3.2);
  assert.equal(s.kpis.solarToGridKwh, 2.0);
  assert.equal(s.kpis.pvCapKwp, undefined);
});

test('Increment 3: getCapKwp()=4 → Erzeugung/Einspeisung gekappt, Ökonomie + Netz/Akku echt', async () => {
  const uncapped = await createHistoryRuntime({
    store: capTestStore(),
    getPricingConfig: () => CAP_PRICING,
    getCurrentDate: () => FIXED_CURRENT_DATE
  }).getSummary({ view: 'day', date: '2026-05-01' });

  const capped = await createHistoryRuntime({
    store: capTestStore(),
    getPricingConfig: () => CAP_PRICING,
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getCapKwp: () => 4 // capKwhSlot = 4 × 0,25 = 1,0 kWh
  }).getSummary({ view: 'day', date: '2026-05-01' });

  // Erzeugung + PV-Flüsse gekappt (Slot 1: ratio = 1,0/3,0; Slot 2 unverändert)
  assert.equal(capped.kpis.pvKwh, 1.2);            // min(3,1) + 0,2
  assert.equal(capped.kpis.pvAcKwh, 1.2);
  assert.equal(capped.kpis.solarToGridKwh, 0.67);   // 2,0×(1/3) + 0
  assert.equal(capped.kpis.solarToBatteryKwh, 0.17); // 0,5×(1/3)
  assert.equal(capped.kpis.solarDirectUseKwh, 0.37); // 0,5×(1/3) + 0,2
  assert.equal(capped.kpis.pvCapKwp, 4);

  // Ökonomie + gemessene Summen bleiben ECHT (Betreiberdaten, Christin #6)
  assert.equal(capped.kpis.exportKwh, uncapped.kpis.exportKwh);
  assert.equal(capped.kpis.importKwh, uncapped.kpis.importKwh);
  assert.equal(capped.kpis.exportRevenueEur, uncapped.kpis.exportRevenueEur);
  assert.equal(capped.kpis.batteryChargeKwh, uncapped.kpis.batteryChargeKwh);
});

test('Increment 3: ehrliche Anlage (alle Slots ≤ capKwp×Stunden) → Cap wirkungslos', async () => {
  const capped = await createHistoryRuntime({
    store: capTestStore(),
    getPricingConfig: () => CAP_PRICING,
    getCurrentDate: () => FIXED_CURRENT_DATE,
    getCapKwp: () => 100 // capKwhSlot = 25 kWh — kein Slot überschreitet
  }).getSummary({ view: 'day', date: '2026-05-01' });

  assert.equal(capped.kpis.pvKwh, 3.2);
  assert.equal(capped.kpis.solarToGridKwh, 2.0);
  assert.equal(capped.kpis.pvCapKwp, 100);
});

// Die Quellenwahl je Viertelstunde (05.11.2026, eigene Messwerte zuerst) ist
// eine Aenderung der Slot-Bewertung: abgelegte Jahr/Alle-Staende muessen einmal
// neu gerechnet werden.
test('Ablage der Jahr/Alle-Staende: Version 5 seit der Quellenwahl je Viertelstunde', async () => {
  const { SUMMARY_CACHE_VERSION } = await import('../history-runtime.js');
  assert.ok(SUMMARY_CACHE_VERSION >= 5);
});

test('history summary API: lean=1 drops the duplicated quarter-hour copies but keeps KPIs, charts and period rows', async () => {
  const full = {
    view: 'day',
    kpis: { pvKwh: 3 },
    charts: { dayEnergyLines: [{ ts: 't', pvKwh: 1 }] },
    rows: [{ key: 'slot' }],
    slots: [{ ts: 't' }],
    series: { financial: [{ ts: 't' }], energy: [{ ts: 't' }], prices: [{ ts: 't' }] },
    meta: {}
  };
  const handlers = createHistoryApiHandlers({
    historyRuntime: {
      // Dasselbe Objekt wie aus einem Zwischenspeicher: darf nicht verändert werden.
      getSummary({ view }) { return view === 'day' ? full : { ...full, view, rows: [{ key: '2026-03-09' }], slots: [] }; }
    },
    telemetryEnabled: true,
    appVersion: { version: 'test' }
  });

  const lean = await handlers.getSummary({ view: 'day', date: '2026-03-09', lean: '1' });
  assert.equal(lean.status, 200);
  assert.deepEqual(lean.body.kpis, { pvKwh: 3 });
  assert.equal(lean.body.charts.dayEnergyLines.length, 1);
  assert.deepEqual(lean.body.rows, []);
  assert.deepEqual(lean.body.slots, []);
  assert.deepEqual(lean.body.series, { financial: [], energy: [], prices: [] });
  assert.equal(full.slots.length, 1, 'Quelle bleibt unverändert');
  assert.equal(full.rows.length, 1);

  // Woche/Monat/Jahr: die Perioden-Zeilen bleiben.
  const month = await handlers.getSummary({ view: 'month', date: '2026-03-09', lean: 'true' });
  assert.deepEqual(month.body.rows, [{ key: '2026-03-09' }]);

  // Ohne lean bleibt alles wie bisher.
  const normal = await handlers.getSummary({ view: 'day', date: '2026-03-09' });
  assert.equal(normal.body.slots.length, 1);
  assert.equal(normal.body.rows.length, 1);
  assert.equal(normal.body.series.energy.length, 1);
});
