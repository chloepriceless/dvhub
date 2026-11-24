import test from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';

import { createEosAdapter, eosTargetKey } from '../services/optimizer/eos-adapter.js';
import { isRecoverableDataGap } from '../services/optimizer/eos-run-trigger.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';

/**
 * Helper: Create a mock EOS HTTP server on a random port.
 * Returns { server, port, close, requests } where requests is an array
 * of captured { method, url, body } objects.
 */
function createMockEos(handler) {
  const requests = [];
  return new Promise((resolve, reject) => {
    const server = http.createServer((req, res) => {
      let body = '';
      req.on('data', chunk => body += chunk);
      req.on('end', () => {
        const parsed = body ? JSON.parse(body) : null;
        requests.push({ method: req.method, url: req.url, body: parsed });
        handler(req, res, parsed);
      });
    });
    server.listen(0, '127.0.0.1', () => {
      const port = server.address().port;
      resolve({
        server,
        port,
        requests,
        close: () => new Promise(r => server.close(r))
      });
    });
    server.on('error', reject);
  });
}

/**
 * Helper: Create a minimal ctx for EOS adapter with the given base URL.
 */
function makeCtx(baseUrl) {
  return {
    getCfg: () => ({ optimizer: { eosProxy: { url: baseUrl } } }),
    pushLog: () => {}
  };
}

// --- Test 1: pushForecast sends per-provider PUT to /v1/prediction/import/{provider} ---
// Phase 19.1-01: EOS v0.3.0 replaced PUT /v1/prediction/list with per-provider
// PUT /v1/prediction/import/{PVForecastImport,LoadImport,ElecPriceImport}.
// Each call carries a PydanticDateTimeData {timestamps, values} body and
// ?force_enable=true query param.
// Phase 21 (2026-05-23 v3): EOS' writable storage keys are per-provider
// record names (pvforecast_ac_power, loadforecast_power_w,
// elecprice_marketprice_wh, feed_in_tariff_wh). The body shape is
// PydanticDateTimeData: {start_datetime, interval, <recordKey>: [values]}.
// Plus ?force_enable=true via url.search.
test('pushForecast schreibt weder PV noch Last — die Forecast-Bridge ist einziger Schreiber (Review 25.10.2026)', async () => {
  // Der Adapter PUTete die rohe Stunden-Lastprognose (60-min-Abstand) nach
  // LoadImport und ueberschrieb bei jedem Optimierer-Lauf die Viertelstunden-
  // reihe der Bridge mit Heizstab-Reservierung bzw. Netzspeicher-Ruhebedarf.
  // PV hat im Nur-Netzspeicher-Betrieb dasselbe Problem (Bridge: PV = 0).
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ status: 'ok' }));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const forecastResponse = {
      pv: { slots: [{ start: '2026-04-03T12:00:00Z', powerW: 3000 }, { start: '2026-04-03T13:00:00Z', powerW: 2500 }] },
      price: { slots: [{ start: '2026-04-03T12:00:00Z', ctKwh: 15.2 }, { start: '2026-04-03T13:00:00Z', ctKwh: 18.5 }] },
      load: { slots: [{ start: '2026-04-03T12:00:00Z', powerW: 800 }, { start: '2026-04-03T13:00:00Z', powerW: 900 }] }
    };
    const result = await adapter.pushForecast(forecastResponse);
    assert.equal(result.ok, true);
    assert.equal(mock.requests.length, 0, 'keine einzige PUT-Anfrage');
    for (const key of ['pv', 'load', 'price', 'feedIn']) {
      assert.ok(result.perProvider[key]?.skipped, `${key} als von der Bridge geschrieben markiert`);
    }
  } finally {
    await mock.close();
  }
});

// --- Test 1b (Phase 30 R2): adapter never writes the price signal, even in
// fixed-import + spot-feed-in mode — the bridge is the single source. Regression
// guard for the prod race (2026-06-22) where the adapter clobbered the bridge's
// flat 26.9 ct elecprice and premium feed-in with raw spot. ---
test('pushForecast never PUTs ElecPriceImport/FeedInTariffImport (bridge owns price — Phase 30 R2)', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ ok: true }));
  });
  try {
    // fixed import + spot feed-in: the exact prod config where the adapter used
    // to push raw spot to both providers and clobber both DVhub fixes.
    const ctx = {
      getCfg: () => ({
        optimizer: { eosProxy: { url: `http://127.0.0.1:${mock.port}` }, tariff: { feedInMode: 'spot', feedInSpotFactor: 1.0 } },
        userEnergyPricing: { mode: 'fixed', fixedGrossImportCtKwh: 26.9 }
      }),
      pushLog: () => {}
    };
    const adapter = createEosAdapter(ctx);
    const forecastResponse = {
      pv: { slots: [ { start: '2026-04-03T12:00:00Z', powerW: 3000 } ] },
      load: { slots: [ { start: '2026-04-03T12:00:00Z', powerW: 800 } ] },
      price: { slots: [ { start: '2026-04-03T12:00:00Z', ctKwh: 6.0 }, { start: '2026-04-03T12:15:00Z', ctKwh: 22.9 } ] }
    };
    const result = await adapter.pushForecast(forecastResponse);
    assert.equal(result.ok, true);
    const stripQs = u => (u || '').split('?')[0];
    const urls = mock.requests.map(r => stripQs(r.url));
    assert.ok(!urls.includes('/v1/prediction/import/ElecPriceImport'), 'adapter must not PUT ElecPriceImport (bridge owns it)');
    assert.ok(!urls.includes('/v1/prediction/import/FeedInTariffImport'), 'adapter must not PUT FeedInTariffImport (bridge owns it)');
    assert.equal(result.perProvider.price?.skipped != null, true, 'price marked skipped (bridge owns)');
    assert.equal(result.perProvider.feedIn?.skipped != null, true, 'feed-in marked skipped (bridge owns)');
  } finally {
    await mock.close();
  }
});

// --- Test 2: pullSchedule GETs /v1/energy-management/plan and returns parsed schedule ---
// Phase 21 (2026-05-23): EOS v0.3.0 plan shape changed — top-level key
// `instructions` (was `result`) and per-entry FRBCInstruction shape with
// operation_mode_id + factor (was start_time + battery_power). The adapter
// translates FORCED_CHARGE/DISCHARGE to ±factor × maxChargeW.
test('pullSchedule GETs /v1/energy-management/plan and returns parsed schedule', async () => {
  const eosPlan = {
    id: 'plan-genetic@2026-04-03T12:00:00Z',
    generated_at: '2026-04-03T12:00:00Z',
    instructions: [
      { type: 'FRBCInstruction', actuator_id: 'battery1', execution_time: '2026-04-03T12:00:00Z',
        operation_mode_id: 'FORCED_CHARGE',    operation_mode_factor: 1.0 },
      { type: 'FRBCInstruction', actuator_id: 'battery1', execution_time: '2026-04-03T13:00:00Z',
        operation_mode_id: 'FORCED_DISCHARGE', operation_mode_factor: 0.5 }
    ]
  };

  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(eosPlan));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullSchedule();

    assert.ok(Array.isArray(slots), 'pullSchedule should return an array');
    assert.equal(slots.length, 8, 'Two hourly FRBC entries -> 8x 15-min slots');
    assert.ok(typeof slots[0].ts === 'number', 'Slot should have numeric ts');
    assert.ok(typeof slots[0].endTs === 'number', 'Slot should have numeric endTs');
    assert.ok(typeof slots[0].powerW === 'number', 'Slot should have numeric powerW');
    assert.equal(slots[0].confidence, 0.7, 'Confidence should be 0.7 for EOS');
    assert.equal(slots[0].planAction, 'FORCED_CHARGE', 'planAction surfaces operation_mode_id');
  } finally {
    await mock.close();
  }
});

// --- Test 2b (T-0126): 0.4 FRBC modes map to battery power; net-grid as gridSetpointW ---
// EOS 0.4 renamed the battery dispatch to FRBC modes (GRID_SUPPORT_EXPORT etc.)
// that keep operation_mode_factor. planActionToPowerW now scales the factor by
// maxDischargeW/maxChargeW exactly like 0.3's FORCED_* — so `powerW` carries the
// real battery dispatch again (the battery_power_w series / Leitstand "Batterie-
// Plan" chart depend on it) instead of falling to 0. pullSchedule ALSO attaches
// the solution net-grid flow (dvhubSetpointW) as a separate `gridSetpointW` field
// (joined by timestamp). planAction stays the op-mode label.
test('pullSchedule maps 0.4 GRID_SUPPORT_EXPORT to battery power and attaches gridSetpointW (T-0126)', async () => {
  const eosPlan = {
    instructions: [
      { type: 'FRBCInstruction', actuator_id: 'battery1',
        execution_time: '2026-04-03T12:00:00Z',
        operation_mode_id: 'GRID_SUPPORT_EXPORT', operation_mode_factor: 0.75 }
    ],
    valid_until: '2026-04-03T12:15:00Z'
  };
  // 15-min solution; the 12:00 slot feeds 500 Wh into the grid (no import) →
  // net grid = (0 − 500) / 0.25 h = −2000 W (export). Two rows so the parser
  // derives the 15-min slot length.
  const solution = {
    generated_at: '2026-04-03T12:00:00Z',
    solution: { data: {
      '2026-04-03T12:00:00Z': { battery1_soc_factor: 0.9, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 500 },
      '2026-04-03T12:15:00Z': { battery1_soc_factor: 0.85, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 0 }
    } }
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(req.url.includes('/optimization/solution') ? solution : eosPlan));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullSchedule();
    assert.ok(Array.isArray(slots) && slots.length >= 1, 'returns slots');
    const s = slots[0];
    assert.equal(s.planAction, 'GRID_SUPPORT_EXPORT', 'op-mode stays the planAction label');
    // maxDischargeW unset in the test ctx → default 5000; factor 0.75 → −3750 W.
    assert.equal(s.powerW, -3750, 'GRID_SUPPORT_EXPORT maps to battery discharge (−factor × maxDischargeW)');
    assert.equal(s.gridSetpointW, -2000, 'net-grid setpoint attached as a separate field (−2000 W export)');
  } finally {
    await mock.close();
  }
});

// --- Test 3: pullSchedule returns null when EOS returns non-200 status ---
test('pullSchedule returns null when EOS returns non-200 status', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(500, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ error: 'Internal Server Error' }));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const result = await adapter.pullSchedule();
    assert.equal(result, null, 'Should return null on non-200');
  } finally {
    await mock.close();
  }
});

// --- Test 4: pullSchedule returns null when EOS returns malformed JSON ---
test('pullSchedule returns null when EOS returns malformed JSON', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end('not valid json {{{');
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const result = await adapter.pullSchedule();
    assert.equal(result, null, 'Should return null on malformed JSON');
  } finally {
    await mock.close();
  }
});

// --- Test 5: convertEosPlanToSlots converts EOS FRBC plan to 15-min slot array ---
// Phase 21: FORCED_CHARGE at factor 0.5 with the makeCtx maxChargeW=5000
// fallback (no optimizer config supplied) → 0.5 × 5000 = 2500 W per slot.
test('convertEosPlanToSlots converts EOS plan format to array of { ts, endTs, powerW, confidence }', async () => {
  const eosPlan = {
    id: 'plan-x',
    instructions: [
      { type: 'FRBCInstruction', actuator_id: 'battery1', execution_time: '2026-04-03T12:00:00Z',
        operation_mode_id: 'FORCED_CHARGE', operation_mode_factor: 0.5 }
    ]
  };

  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(eosPlan));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullSchedule();

    assert.equal(slots.length, 4, 'One hourly entry -> 4x 15-min slots');

    const baseTs = new Date('2026-04-03T12:00:00Z').getTime();
    assert.equal(slots[0].ts, baseTs);
    assert.equal(slots[0].endTs, baseTs + 15 * 60_000);
    assert.equal(slots[0].powerW, 2500, '0.5 × default maxChargeW (5000) = 2500');
    assert.equal(slots[0].planAction, 'FORCED_CHARGE');
    assert.equal(slots[0].confidence, 0.7);

    assert.equal(slots[1].ts, baseTs + 15 * 60_000);
    assert.equal(slots[1].endTs, baseTs + 30 * 60_000);
    assert.equal(slots[2].ts, baseTs + 30 * 60_000);
    assert.equal(slots[3].ts, baseTs + 45 * 60_000);
    assert.equal(slots[3].endTs, baseTs + 60 * 60_000);
  } finally {
    await mock.close();
  }
});

// --- Test 6: EOS response validation rejects missing required fields ---
test('EOS response validation rejects missing required fields (no result key)', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    // Missing 'result' key entirely
    res.end(JSON.stringify({ status: 'ok', data: [] }));
  });

  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const result = await adapter.pullSchedule();
    assert.equal(result, null, 'Should return null when result key is missing');
  } finally {
    await mock.close();
  }
});

// --- Test 7: httpRequest times out after configured timeout ---
test('httpRequest times out and returns { ok: false, error } (consistent error contract)', async () => {
  // Create a server that never responds
  const mock = await createMockEos((req, res) => {
    // Intentionally do not respond -- let it hang
  });

  try {
    // Use a very short timeout override for test speed
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`), { timeoutMs: 200 });
    // pushForecast schreibt seit 25.10.2026 nichts mehr (Bridge ist einziger
    // Schreiber); den Zeitablauf prueft eine Anfrage, die noch an EOS geht.
    const result = await adapter.setEmsIntervalSec(900);

    assert.equal(result.ok, false, 'Should return ok: false on timeout');
    assert.ok(typeof result.error === 'string', 'Should have error string');
    assert.ok(result.error.toLowerCase().includes('timeout') || result.error.toLowerCase().includes('timed out'),
      'Error should mention timeout');
  } finally {
    await mock.close();
  }
});

// --- Test 8: isAvailable returns false when EOS is not reachable ---
test('isAvailable() returns false when EOS is not reachable (connection refused)', async () => {
  // Use a port that is NOT listening
  const adapter = createEosAdapter(makeCtx('http://127.0.0.1:19999'));
  const available = await adapter.isAvailable();
  assert.equal(available, false, 'Should return false when connection is refused');
});

// --- Test 9: getOptimizationSolution parses EOS output into compact rows + KPIs ---
// EOS' /v1/energy-management/optimization/solution returns an OptimizationSolution
// with a datetime-keyed `solution.data` frame + KPI totals. The adapter projects
// it to { rows:[{ts_utc,socPct,gridConsumptionWh,gridFeedinWh,costsAmt,revenueAmt}],
// kpis, slotMinutes, ... }. SoC key is derived dynamically (battery1_soc_factor).
test('getOptimizationSolution parses solution.data into rows + KPIs', async () => {
  const solution = {
    generated_at: '2026-05-29T02:32:58+02:00',
    valid_from: '2026-05-29T02:00:00+02:00',
    valid_until: '2026-05-30T02:00:00+02:00',
    total_costs_amt: 5.62,
    total_revenues_amt: 8.71,
    total_losses_energy_wh: 9551.0,
    solution: {
      data: {
        '2026-05-29T02:00:00+02:00': {
          battery1_soc_factor: 0.13, grid_consumption_energy_wh: 815, grid_feedin_energy_wh: 0,
          costs_amt: 0.124, revenue_amt: 0.0, ev11_soc_factor: 0.7,
        },
        '2026-05-29T02:15:00+02:00': {
          battery1_soc_factor: 0.18, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 120,
          costs_amt: 0.0, revenue_amt: 0.03, ev11_soc_factor: 0.72, genetic_ev_charge_factor: 0.4,
        },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const out = await adapter.getOptimizationSolution();
    assert.ok(out, 'should return parsed solution');
    assert.equal(out.rows.length, 2);
    assert.equal(out.slotMinutes, 15, 'derives 15-min spacing');
    // SoC factor -> percent, from the BATTERY key (not ev11)
    assert.equal(out.rows[0].socPct, 13);
    assert.equal(out.rows[1].socPct, 18);
    assert.equal(out.rows[0].gridConsumptionWh, 815);
    assert.equal(out.rows[1].gridFeedinWh, 120);
    assert.equal(out.rows[0].costsAmt, 0.124);
    assert.equal(out.rows[1].revenueAmt, 0.03);
    // E-Auto (EOS → evcc): Ladefaktor + SoC des Fahrzeugs; fehlender Faktor = null.
    assert.equal(out.rows[1].evChargeFactor, 0.4);
    assert.equal(out.rows[1].evSocPct, 72);
    assert.equal(out.rows[0].evChargeFactor, null);
    assert.equal(out.rows[0].evSocPct, 70);
    assert.equal(out.kpis.totalCostsAmt, 5.62);
    assert.equal(out.kpis.totalRevenuesAmt, 8.71);
    assert.equal(out.kpis.totalLossesWh, 9551.0);
    assert.equal(out.totalCount, 2);
    assert.equal(out.truncated, false);
  } finally {
    await mock.close();
  }
});

// --- Test 9b: Zeitplan-Vorschau AC-Cap folgt der Leistungs-Kette, nie 16000 ---
// Regression (2026-07-19): the preview battery-export clamp used a hardcoded
// 16 kW default when optimizer.akkuAcLimitW was unset. After a power upgrade
// (e.g. 22 kW charge, discharge field left blank) the "Akku einspeisen" row
// showed a stale 16000 and misled the customer. The cap now resolves along the
// SAME chain EOS uses: akkuAcLimitW || maxDischargeW || maxChargeW || inverter
// ceiling — so it always tracks the configured/physical limit.
test('preview AC cap follows maxChargeW when akkuAcLimitW/maxDischargeW unset (not 16000)', async () => {
  const solution = {
    generated_at: '2026-05-29T20:00:00+02:00',
    valid_from: '2026-05-29T20:00:00+02:00',
    valid_until: '2026-05-29T20:15:00+02:00',
    total_costs_amt: 0, total_revenues_amt: 0, total_losses_energy_wh: 0,
    solution: {
      data: {
        // Evening battery-export slot: no PV, feed-in 5000 Wh/15min = 20 kW of
        // pure battery discharge to grid, discharge allowed, no DC charge.
        '2026-05-29T20:00:00+02:00': {
          battery1_soc_factor: 0.9,
          grid_consumption_energy_wh: 0,
          grid_feedin_energy_wh: 5000,
          pvforecast_ac_energy_wh: 0,
          loadforecast_energy_wh: 0,
          genetic_discharge_allowed_factor: 1,
          genetic_dc_charge_factor: 0,
          costs_amt: 0, revenue_amt: 0.5,
        },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    // maxChargeW set (22 kW), maxDischargeW + akkuAcLimitW deliberately unset.
    const ctx = {
      getCfg: () => ({
        // Wechselrichter 29 kW eingetragen — sonst kappt der 10-kW-Standard.
        optimizer: { eosProxy: { url: `http://127.0.0.1:${mock.port}` }, maxChargeW: 22000, inverterMaxPowerW: 29000 },
      }),
      pushLog: () => {},
    };
    const adapter = createEosAdapter(ctx);
    const out = await adapter.getOptimizationSolution();
    assert.ok(out, 'should return parsed solution');
    const row = out.rows[0];
    assert.equal(row.zeitplanAction, 'battery_export', 'evening no-PV discharge → battery_export');
    // batteryShare = 20 kW; capped by akkuAcLimitW which now resolves to
    // maxChargeW (22 kW), so the full 20 kW passes through — NOT clamped to 16 kW.
    assert.equal(row.zeitplanBatteryExportW, 20000, 'cap follows maxChargeW (22000), not hardcoded 16000');
  } finally {
    await mock.close();
  }
});

// --- Test 10: getOptimizationSolution returns null on 404 (no solution yet) ---
test('getOptimizationSolution returns null when EOS has no solution (404)', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ detail: 'Can not get the optimization solution.' }));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const out = await adapter.getOptimizationSolution();
    assert.equal(out, null);
  } finally {
    await mock.close();
  }
});

// --- T-0118: pullGridSetpoints maps EOS SOLUTION net-grid → export setpoints ---
// EOS' plan op-modes carry no power, so the export plan must come from the
// solution's per-slot net grid (grid_consumption − grid_feedin). Only deliberate
// EXPORTs are emitted; imports/holds are left to the plant default; exports at a
// negative feed-in price are dropped (never pay to export).
test('pullGridSetpoints emits only genuine exports, skips import/hold/negative-price', async () => {
  const solution = {
    generated_at: '2026-06-06T20:00:00Z',
    valid_from: '2026-06-06T20:00:00Z',
    valid_until: '2026-06-06T21:15:00Z',
    solution: {
      data: {
        // peak export @14ct → -14000 W setpoint  (EMIT)
        '2026-06-06T20:00:00Z': { battery1_soc_factor: 0.95, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 3500 },
        // tiny net import (self-consumption) → +80 W → SKIP
        '2026-06-06T20:15:00Z': { battery1_soc_factor: 0.90, grid_consumption_energy_wh: 20, grid_feedin_energy_wh: 0 },
        // grid covers load (battery at floor) → +3200 W import → SKIP (never force charge)
        '2026-06-06T20:30:00Z': { battery1_soc_factor: 0.90, grid_consumption_energy_wh: 800, grid_feedin_energy_wh: 0 },
        // export but at NEGATIVE price → -8000 W → SKIP (never pay to export)
        '2026-06-06T20:45:00Z': { battery1_soc_factor: 0.85, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 2000 },
        // export within the noise band → -200 W → SKIP
        '2026-06-06T21:00:00Z': { battery1_soc_factor: 0.85, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 50 },
      },
    },
    prediction: {
      data: {
        '2026-06-06T20:00:00Z': { feed_in_tariff_amt_kwh: 0.14 },
        '2026-06-06T20:15:00Z': { feed_in_tariff_amt_kwh: 0.13 },
        '2026-06-06T20:30:00Z': { feed_in_tariff_amt_kwh: 0.10 },
        '2026-06-06T20:45:00Z': { feed_in_tariff_amt_kwh: -0.02 },
        '2026-06-06T21:00:00Z': { feed_in_tariff_amt_kwh: 0.13 },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullGridSetpoints();
    assert.equal(slots.length, 1, 'only the genuine peak export is emitted');
    const base = new Date('2026-06-06T20:00:00Z').getTime();
    assert.equal(slots[0].ts, base);
    assert.equal(slots[0].endTs, base + 15 * 60_000);
    assert.equal(slots[0].powerW, -14000, 'net-grid export setpoint = -(3500Wh / 0.25h)');
    assert.equal(slots[0].planAction, 'eos_grid_export');
    assert.equal(slots[0].confidence, 0.7);
  } finally {
    await mock.close();
  }
});

// --- T-0124b: pure PV-surplus feed-in → dcExportMode lever (live PV drives it);
//     deliberate battery export → gridSetpointW closed-loop. ---
test('pullGridSetpoints: pure PV-surplus (B=0) → dcExportMode lever, battery-export (B>0) → gridSetpointW', async () => {
  const solution = {
    generated_at: '2026-06-06T20:00:00Z',
    valid_from: '2026-06-06T20:00:00Z',
    valid_until: '2026-06-06T20:30:00Z',
    solution: {
      data: {
        // export 1000Wh/0.25h = -4000W, forecast PV surplus fully covers it → B=0 → dcExportMode
        '2026-06-06T20:00:00Z': { battery1_soc_factor: 0.60, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 1000 },
        // export 4000Wh/0.25h = -16000W, PV surplus only 1000W → B=15000 → gridSetpointW
        '2026-06-06T20:15:00Z': { battery1_soc_factor: 0.90, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 4000 },
      },
    },
    prediction: {
      data: {
        // PV surplus (1500-250)/0.25 = 5000W ≥ 4000W export → battery share 0
        '2026-06-06T20:00:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 1500, loadforecast_energy_wh: 250 },
        // PV surplus (250-0)/0.25 = 1000W ≪ 16000W export → battery share 15000
        '2026-06-06T20:15:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 250, loadforecast_energy_wh: 0 },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullGridSetpoints();
    assert.equal(slots.length, 2, 'both genuine exports are emitted, each with its lever');

    const pv = slots.find((s) => s.ts === new Date('2026-06-06T20:00:00Z').getTime());
    assert.ok(pv, 'pure PV-surplus slot is emitted');
    assert.equal(pv.lever, 'dcExportMode', 'PV-surplus feed-in uses the dcExportMode lever');
    assert.equal(pv.planAction, 'eos_pv_export');
    assert.equal(pv.powerW, undefined, 'no static setpoint — live PV drives it');
    assert.ok(!pv.closedLoopExport, 'dcExportMode slot is not a closed-loop gridSetpointW export');

    const batt = slots.find((s) => s.ts === new Date('2026-06-06T20:15:00Z').getTime());
    assert.ok(batt, 'battery-export slot is emitted');
    assert.equal(batt.lever, 'gridSetpointW', 'battery export uses the gridSetpointW lever');
    assert.equal(batt.powerW, -16000);
    assert.equal(batt.closedLoopExport, true);
    assert.equal(batt.batteryShareW, 15000, 'B = |gridW| - forecast PV surplus = 16000 - 1000');
    assert.equal(batt.planAction, 'eos_grid_export');
  } finally {
    await mock.close();
  }
});

// --- T-0124b: buildScheduleRules maps a dcExportMode lever slot to a dcExportMode rule ---
test('buildScheduleRules: dcExportMode lever slot → target=dcExportMode, value=1', () => {
  const slots = [
    { ts: 1717704000000, endTs: 1717704900000, lever: 'dcExportMode', planAction: 'eos_pv_export', confidence: 0.7 },
    { ts: 1717704900000, endTs: 1717705800000, lever: 'gridSetpointW', powerW: -16000, batteryShareW: 15000, closedLoopExport: true, confidence: 0.7 },
  ];
  const rules = buildScheduleRules({ slots, source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }) });
  assert.equal(rules.length, 2);
  assert.equal(rules[0].target, 'dcExportMode');
  assert.equal(rules[0].value, 1);
  assert.ok(!('closedLoopExport' in rules[0]), 'dcExportMode rule carries no closed-loop fields');
  assert.equal(rules[1].target, 'gridSetpointW');
  assert.equal(rules[1].value, -16000);
  assert.equal(rules[1].closedLoopExport, true);
  assert.equal(rules[1].batteryShareW, 15000);
});

// --- T-CURTAIL-CHARGE (Christin 2026-06-25): a surplus slot where EOS ALSO charges
// the battery (planned net export < PV surplus) must carry chargeReserveW = PV surplus
// − planned net export, so schedule-eval reserves it instead of exporting the charge.
// A pure-surplus slot (residual ≤ band) carries no reserve (behaviour unchanged).
test('pullGridSetpoints: surplus+charge slot carries chargeReserveW; pure-surplus slot does not', async () => {
  const solution = {
    generated_at: '2026-06-20T08:00:00Z',
    valid_from: '2026-06-20T08:00:00Z',
    valid_until: '2026-06-20T08:30:00Z',
    solution: {
      data: {
        // export 2000Wh/0.25h = -8000W; PV surplus 18000W ≫ 8000W → B=0 (dcExportMode);
        // plannedCharge = surplus 18000 − net export 8000 = 10000W > band → reserve 10000
        '2026-06-20T08:00:00Z': { battery1_soc_factor: 0.50, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 2000 },
        // export 1000Wh/0.25h = -4000W; PV surplus 4000W == export → plannedCharge 0 → no reserve
        '2026-06-20T08:15:00Z': { battery1_soc_factor: 0.55, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 1000 },
      },
    },
    prediction: {
      data: {
        // PV (5000-500)/0.25 = 18000W surplus
        '2026-06-20T08:00:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 5000, loadforecast_energy_wh: 500 },
        // PV (1250-250)/0.25 = 4000W surplus == 4000W export → no charge
        '2026-06-20T08:15:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 1250, loadforecast_energy_wh: 250 },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullGridSetpoints();

    const charge = slots.find((s) => s.ts === new Date('2026-06-20T08:00:00Z').getTime());
    assert.ok(charge, 'surplus+charge slot is emitted');
    assert.equal(charge.lever, 'dcExportMode', 'still a PV-surplus (dcExportMode) lever');
    assert.equal(charge.planAction, 'eos_pv_export');
    assert.equal(charge.chargeReserveW, 10000, 'chargeReserveW = PV surplus 18000 − net export 8000');

    const pure = slots.find((s) => s.ts === new Date('2026-06-20T08:15:00Z').getTime());
    assert.ok(pure, 'pure-surplus slot is emitted');
    assert.equal(pure.lever, 'dcExportMode');
    assert.equal(pure.chargeReserveW, undefined, 'no charge reserve when export ≈ PV surplus');
  } finally {
    await mock.close();
  }
});

// --- T-CURTAIL-CHARGE: schedule-builder carries chargeReserveW onto the dcExportMode rule ---
test('buildScheduleRules: dcExportMode slot carries chargeReserveW onto the rule (only when >0)', () => {
  const slots = [
    { ts: 1717704000000, endTs: 1717704900000, lever: 'dcExportMode', planAction: 'eos_pv_export', confidence: 0.7, chargeReserveW: 10000 },
    { ts: 1717704900000, endTs: 1717705800000, lever: 'dcExportMode', planAction: 'eos_pv_export', confidence: 0.7 },
  ];
  const rules = buildScheduleRules({ slots, source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }) });
  assert.equal(rules.length, 2);
  assert.equal(rules[0].target, 'dcExportMode');
  assert.equal(rules[0].value, 1);
  assert.equal(rules[0].chargeReserveW, 10000, 'reserve carried onto the rule');
  assert.ok(!('chargeReserveW' in rules[1]), 'pure-surplus rule carries no reserve field');
});

// --- T-LIVESOC-RESERVE (Variante B): dcExportMode-Slots tragen das Plan-SoC-Ziel
// am SLOT-ENDE (= Start-SoC der Folgezeile; akku_soc_pro_stunde ist der Slot-START-
// SoC). Die letzte Zeile fällt auf den eigenen SoC zurück. schedule-eval leitet
// daraus mit Flag AN die Ladereserve live-selbstkorrigierend her.
test('pullGridSetpoints: dcExportMode-Slot trägt targetSocPct (Folgezeilen-SoC; letzte Zeile eigener SoC)', async () => {
  const solution = {
    generated_at: '2026-06-20T08:00:00Z',
    valid_from: '2026-06-20T08:00:00Z',
    valid_until: '2026-06-20T08:30:00Z',
    solution: {
      data: {
        '2026-06-20T08:00:00Z': { battery1_soc_factor: 0.50, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 2000 },
        '2026-06-20T08:15:00Z': { battery1_soc_factor: 0.55, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 1000 },
      },
    },
    prediction: {
      data: {
        '2026-06-20T08:00:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 5000, loadforecast_energy_wh: 500 },
        '2026-06-20T08:15:00Z': { feed_in_tariff_amt_kwh: 0.12, pvforecast_ac_energy_wh: 1250, loadforecast_energy_wh: 250 },
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullGridSetpoints();

    const charge = slots.find((s) => s.ts === new Date('2026-06-20T08:00:00Z').getTime());
    assert.equal(charge.targetSocPct, 55, 'Ziel-SoC = Start-SoC der Folgezeile (0.55 → 55)');

    const last = slots.find((s) => s.ts === new Date('2026-06-20T08:15:00Z').getTime());
    assert.equal(last.targetSocPct, 55, 'letzte Zeile: Fallback auf eigenen Start-SoC');
  } finally {
    await mock.close();
  }
});

test('buildScheduleRules: dcExportMode-Regel trägt targetSocPct (nur wenn endlich)', () => {
  const slots = [
    { ts: 1717704000000, endTs: 1717704900000, lever: 'dcExportMode', planAction: 'eos_pv_export', confidence: 0.7, chargeReserveW: 10000, targetSocPct: 87 },
    { ts: 1717704900000, endTs: 1717705800000, lever: 'dcExportMode', planAction: 'eos_pv_export', confidence: 0.7 },
  ];
  const rules = buildScheduleRules({ slots, source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } }) });
  assert.equal(rules[0].targetSocPct, 87, 'SoC-Ziel auf die Regel durchgereicht');
  assert.ok(!('targetSocPct' in rules[1]), 'ohne Slot-Ziel kein Feld auf der Regel');
});

// --- T-0121: pullGridSetpoints caps actuated rules to the horizon ---
test('pullGridSetpoints caps rules to ruleHorizonHours (no churning far-future rules)', async () => {
  const now = Date.now();
  const k0 = new Date(now + 1 * 3600_000).toISOString();          // +1 h  (in horizon)
  const k1 = new Date(now + 1 * 3600_000 + 900_000).toISOString(); // +1h15 (in horizon, sets slotMinutes=15)
  const k2 = new Date(now + 20 * 3600_000).toISOString();         // +20 h (BEYOND 12 h horizon → skip)
  const solution = {
    solution: { data: {
      [k0]: { battery1_soc_factor: 0.95, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 3500 },
      [k1]: { battery1_soc_factor: 0.94, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 3500 },
      [k2]: { battery1_soc_factor: 0.93, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 3500 },
    } },
    prediction: { data: {
      [k0]: { feed_in_tariff_amt_kwh: 0.14 },
      [k1]: { feed_in_tariff_amt_kwh: 0.14 },
      [k2]: { feed_in_tariff_amt_kwh: 0.14 },
    } },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    // Echte Preise reichen hier weit über den Horizont: Sonst gilt ein Plan ohne
    // generated_at kurz nach Mitternacht (Rückblick in den Vortag) bis zur
    // vergangenen Mitternacht als geschätzt, und der Test hing von der Uhrzeit ab.
    const priceEnd = new Date(now + 48 * 3600_000).toISOString();
    const ctx = { ...makeCtx(`http://127.0.0.1:${mock.port}`),
      state: { optimizer: { eosRealPriceEnd: priceEnd, eosRealPriceEnds: [{ at: now - 24 * 3600_000, end: priceEnd }] } } };
    const adapter = createEosAdapter(ctx);
    const slots = await adapter.pullGridSetpoints();
    assert.equal(slots.length, 2, 'only the two in-horizon exports are actuated; the +20 h one is dropped');
    const cutoff = now + 12 * 3600_000;
    for (const s of slots) assert.ok(s.ts <= cutoff, 'no rule beyond the 12 h horizon');
  } finally {
    await mock.close();
  }
});

test('pullGridSetpoints returns null when EOS has no solution (404)', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(404, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ detail: 'Can not get the optimization solution.' }));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    assert.equal(await adapter.pullGridSetpoints(), null);
  } finally {
    await mock.close();
  }
});

test('pullGridSetpoints returns [] when EOS plans no export (all self-consumption)', async () => {
  const solution = {
    generated_at: '2026-06-06T20:00:00Z',
    solution: {
      data: {
        '2026-06-06T20:00:00Z': { battery1_soc_factor: 0.5, grid_consumption_energy_wh: 100, grid_feedin_energy_wh: 0 },
        '2026-06-06T20:15:00Z': { battery1_soc_factor: 0.5, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 0 },
      },
    },
    prediction: { data: {} },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullGridSetpoints();
    assert.deepEqual(slots, [], 'no export slots → empty list (plant self-regulates)');
  } finally {
    await mock.close();
  }
});

// --- Test 11: convertEosPlanToSlots fills variable gaps (15-min change-points) ---
// After the geneticsolution.py 15-min fix, EOS emits an instruction only when
// the mode CHANGES, on the 15-min grid. Each instruction must hold until the
// NEXT one (not a blind 4x split); the trailing one fills to valid_until.
test('pullSchedule fills 15-min change-point instructions until next / valid_until', async () => {
  const eosPlan = {
    id: 'plan-15min',
    valid_until: '2026-04-03T12:45:00Z',
    instructions: [
      { type: 'FRBCInstruction', actuator_id: 'battery1', execution_time: '2026-04-03T12:00:00Z',
        operation_mode_id: 'FORCED_CHARGE', operation_mode_factor: 1.0 },
      { type: 'FRBCInstruction', actuator_id: 'battery1', execution_time: '2026-04-03T12:15:00Z',
        operation_mode_id: 'FORCED_DISCHARGE', operation_mode_factor: 1.0 },
    ],
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(eosPlan));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const slots = await adapter.pullSchedule();
    // 12:00→12:15 = 1 CHARGE slot; 12:15→12:45 (valid_until) = 2 DISCHARGE slots.
    assert.equal(slots.length, 3, '1 charge + 2 discharge 15-min slots');
    assert.equal(slots[0].planAction, 'FORCED_CHARGE');
    assert.equal(slots[1].planAction, 'FORCED_DISCHARGE');
    assert.equal(slots[2].planAction, 'FORCED_DISCHARGE');
    // No overlap: timestamps strictly increase by 15 min.
    assert.equal(slots[1].ts - slots[0].ts, 15 * 60_000);
    assert.equal(slots[2].ts - slots[1].ts, 15 * 60_000);
  } finally {
    await mock.close();
  }
});

// --- EOS Akku halten (Christin 2026-09-23): Netzbezug-Slots mit Entlade-Verbot ---
function holdSolution() {
  const row = (imp, extra) => ({ battery1_soc_factor: 0.6, grid_consumption_energy_wh: imp, grid_feedin_energy_wh: 0, ...extra });
  return {
    generated_at: '2026-06-06T20:00:00Z',
    solution: {
      data: {
        // Halten, nur Haus: 350 Wh/15 min = 1400 W Bezug, Entladen verboten
        '2026-06-06T20:00:00Z': row(350, { genetic_discharge_allowed_factor: 0, genetic_ac_charge_factor: 0, genetic_ev_charge_factor: 0 }),
        // Halten mit E-Auto
        '2026-06-06T20:15:00Z': row(3000, { genetic_discharge_allowed_factor: 0, genetic_ac_charge_factor: 0, genetic_ev_charge_factor: 1 }),
        // Bezug, aber Entladen erlaubt (Akku leer) → Eigenverbrauch, keine Regel
        '2026-06-06T20:30:00Z': row(350, { genetic_discharge_allowed_factor: 1, genetic_ac_charge_factor: 0 }),
        // EOS will aus dem Netz LADEN → nie als Halten durchreichen
        '2026-06-06T20:45:00Z': row(3000, { genetic_discharge_allowed_factor: 0, genetic_ac_charge_factor: 1 }),
      },
    },
    prediction: { data: {} },
  };
}

async function holdSlots(enabled, optimizer = {}) {
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(holdSolution()));
  });
  try {
    const adapter = createEosAdapter({
      getCfg: () => ({ optimizer: { eosProxy: { url: `http://127.0.0.1:${mock.port}` }, eosGridHoldEnabled: enabled, ...optimizer } }),
      pushLog: () => {},
    });
    return await adapter.pullGridSetpoints();
  } finally {
    await mock.close();
  }
}

test('pullGridSetpoints: Akku halten → gridSetpointW-Regel mit closedLoopHold, nur bei Entlade-Verbot ohne Netzladen', async () => {
  const slots = await holdSlots(true);
  assert.equal(slots.length, 2);
  const [house, ev] = slots;
  assert.equal(house.lever, 'gridSetpointW');
  assert.equal(house.closedLoopHold, true);
  assert.equal(house.planAction, 'eos_grid_hold');
  assert.equal(house.powerW, 1400);
  assert.equal(house.evPlanned, false);
  assert.equal(ev.evPlanned, true, 'E-Auto geplant → groesserer Puffer in schedule-eval');
  assert.equal(ev.powerW, 12000);
});

// 24.11.2026: Plan-Vorschau — echtes Halten heißt „Akku halten“, der
// Eigenverbrauch (Akku versorgt das Haus, Netz ≈ 0) nicht mehr „Halten“.
test('getOptimizationSolution: Etiketten für Akku halten, Netzbezug, Netzladen und Eigenverbrauch', async () => {
  const sol = holdSolution();
  sol.solution.data['2026-06-06T21:00:00Z'] = {
    battery1_soc_factor: 0.55, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 0,
    loadforecast_energy_wh: 250, pvforecast_ac_energy_wh: 0,
    genetic_discharge_allowed_factor: 1, genetic_ac_charge_factor: 0, genetic_dc_charge_factor: 1,
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(sol));
  });
  try {
    const adapter = createEosAdapter({
      getCfg: () => ({ optimizer: { eosProxy: { url: `http://127.0.0.1:${mock.port}` } } }),
      pushLog: () => {},
    });
    const out = await adapter.getOptimizationSolution();
    const pick = (r) => [r.zeitplanAction, r.zeitplanLabel, r.batteryHold];
    assert.deepEqual(out.rows.map(pick), [
      ['battery_hold', 'Akku halten (Netz deckt Last)', true],
      ['battery_hold', 'Akku halten (Netz deckt Last)', true],
      ['grid_draw', 'Netzbezug', false],
      ['grid_charge', 'Akku lädt aus dem Netz', false],
      ['hold', 'Eigenverbrauch', false],
    ]);
  } finally {
    await mock.close();
  }
});

test('pullGridSetpoints: Akku halten ist aus, solange eosGridHoldEnabled nicht gesetzt ist', async () => {
  assert.deepEqual(await holdSlots(undefined), []);
});

// --- Netzladen (2026-10-06): EOS-Ladeslots werden gestellt, wenn es erlaubt ist ---
test('pullGridSetpoints: Netzladen bleibt ohne Erlaubnis aus (Schalter aus, oder PV-Anlage ohne MiSpeL)', async () => {
  const charge = (slots) => slots.filter((x) => x.planAction === 'eos_grid_charge');
  assert.deepEqual(charge(await holdSlots(true)), []);
  assert.deepEqual(charge(await holdSlots(true, { allowGridCharge: true })), [], 'PV-Anlage braucht zusaetzlich den MiSpeL-Modus');
  assert.deepEqual(charge(await holdSlots(true, { gridStorageOnly: true })), [], 'Netzspeicher braucht den Schalter');
});

test('pullGridSetpoints: Nur Netzspeicher + „Netzladen erlaubt“ → Ladeslot als positiver Sollwert', async () => {
  const slots = await holdSlots(true, { allowGridCharge: true, gridStorageOnly: true });
  const charge = slots.filter((x) => x.planAction === 'eos_grid_charge');
  assert.equal(charge.length, 1);
  assert.equal(charge[0].lever, 'gridSetpointW');
  assert.equal(charge[0].powerW, 12000, '3000 Wh in 15 min');
  assert.equal(charge[0].closedLoopHold, undefined, 'kein Halten — der Akku soll laden');
  assert.equal(charge[0].closedLoopExport, undefined);
  assert.equal(slots.filter((x) => x.planAction === 'eos_grid_hold').length, 2, 'Halte-Slots bleiben Halte-Slots');
});

test('pullGridSetpoints: PV-Anlage mit MiSpeL-Abgrenzung → Ladeslot wird gestellt', async () => {
  const slots = await holdSlots(false, { allowGridCharge: true, mispel: { mode: 'abgrenzung' } });
  assert.deepEqual(slots.map((x) => x.planAction), ['eos_grid_charge']);
});

test('Halte-Regel landet mit closedLoopHold + evPlanned im Zeitplan', () => {
  const rules = buildScheduleRules({
    slots: [{ ts: 1717704000000, endTs: 1717704900000, lever: 'gridSetpointW', powerW: 1400, closedLoopHold: true, evPlanned: true, confidence: 0.7 }],
    optimizer: 'eos',
    getCfg: () => ({ schedule: { timezone: 'Europe/Berlin' } })
  });
  assert.equal(rules[0].closedLoopHold, true);
  assert.equal(rules[0].evPlanned, true);
  assert.equal(rules[0].value, 1400);
});

// PV-Raster (forecast.solar-Zwischenstempel) haelt seit 25.10.2026 nur noch
// die Forecast-Bridge ein (keepOnGridSlots, test/eos-forecast-bridge.test.js);
// der Adapter schreibt keine Prognose mehr.

// DVhub stößt jeden EOS-Lauf selbst an (eos-run-trigger.js).
test('triggerOptimization: POST /v1/optimize mit Ladestand, wartet länger als die übliche Frist', async () => {
  const mock = await createMockEos((req, res) => {
    // Länger als die Frist des Adapters (50 ms): ein Lauf dauert Minuten.
    setTimeout(() => {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ start_solution: [1, 0, 1], start_solution_datetime: '2026-10-11T12:00:00+02:00' }));
    }, 150);
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`), { timeoutMs: 50 });
    const res = await adapter.triggerOptimization({ soc: { battery1: 55 } }, 5_000);
    assert.equal(res.ok, true);
    assert.deepEqual(res.data.start_solution, [1, 0, 1]);
    assert.equal(mock.requests[0].method, 'POST');
    assert.equal(mock.requests[0].url, '/v1/optimize');
    assert.deepEqual(mock.requests[0].body, { soc: { battery1: 55 } });
  } finally {
    await mock.close();
  }
});

test('triggerOptimization: kein Plan (HTTP 503) → { ok: false }, wirft nicht', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(503, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ title: 'GENETIC optimization failed' }));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    // Non-2xx hängt den Antwort-Body an (ohne `detail` den rohen Body) und gibt
    // status/detail strukturiert zurück. Ein echter Genetic-Fehler ist KEIN
    // heilbarer Datenmangel.
    const res = await adapter.triggerOptimization({ soc: { battery1: 55 } }, 5_000);
    assert.equal(res.ok, false);
    assert.equal(res.status, 503);
    assert.equal(res.detail, null);
    assert.equal(res.error, 'EOS returned HTTP 503: {"title":"GENETIC optimization failed"}');
  } finally {
    await mock.close();
  }
});

// Gürtel A (Selbstheilung): Der native EOS-serve liefert bei verlorenem
// RAM-Zustand (Prognose/Config nach Neustart weg) 503 MIT JSON-Body
// {"detail":"no_solution: Missing or invalid PV within the control horizon…"}.
// Ohne diesen Body im Fehlerstring matcht isRecoverableDataGap nie und die
// Selbstheilung springt nicht an. Gegen einen ECHTEN lokalen HTTP-Server.
test('triggerOptimization: 503 + detail-Body liefert die Missing-PV-Signatur, die die Selbstheilung erkennt', async () => {
  const mock = await createMockEos((req, res) => {
    res.writeHead(503, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({
      detail: 'no_solution: Missing or invalid PV within the control horizon. Push a forecast first.',
    }));
  });
  try {
    const adapter = createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`));
    const res = await adapter.triggerOptimization({ soc: { battery1: 55 } }, 5_000);
    assert.equal(res.ok, false);
    assert.equal(res.status, 503);
    assert.match(res.detail, /Missing or invalid PV within the control horizon/);
    assert.match(res.error, /EOS returned HTTP 503: /);
    assert.match(res.error, /Missing or invalid PV within the control horizon/);
    // Der Kern: genau dieser Fehlerstring triggert die Selbstheilung.
    assert.equal(isRecoverableDataGap(res.error), true);
  } finally {
    await mock.close();
  }
});

// Review 25.10.2026 (P3): Zeitstempel mit Offset lexikografisch sortiert stellt
// die doppelte Stunde der Zeitumstellung (25.10.2026, 02:xx+02 vor 02:xx+01)
// falsch. Sortiert wird nach Epoche.
test('getOptimizationSolution sortiert die Zeitumstellungs-Stunde nach Epoche', async () => {
  const row = (soc) => ({ battery1_soc_factor: soc, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: 0, costs_amt: 0, revenue_amt: 0 });
  const solution = {
    generated_at: '2026-10-25T01:00:00+02:00',
    solution: {
      data: {
        '2026-10-25T02:00:00+01:00': row(0.3),
        '2026-10-25T02:30:00+02:00': row(0.1),
        '2026-10-25T02:15:00+01:00': row(0.4),
        '2026-10-25T02:45:00+02:00': row(0.2),
      },
    },
  };
  const mock = await createMockEos((req, res) => {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(solution));
  });
  try {
    const out = await createEosAdapter(makeCtx(`http://127.0.0.1:${mock.port}`)).getOptimizationSolution();
    assert.deepEqual(out.rows.map((r) => r.ts_utc), [
      '2026-10-25T00:30:00.000Z', '2026-10-25T00:45:00.000Z', '2026-10-25T01:00:00.000Z', '2026-10-25T01:15:00.000Z'
    ]);
    assert.deepEqual(out.rows.map((r) => r.socPct), [10, 20, 30, 40]);
    assert.equal(out.slotMinutes, 15);
  } finally {
    await mock.close();
  }
});

// Gegenprüfung 5c41938e (P2): http://[::1]:8503 ist als EOS-Adresse erlaubt,
// URL.hostname liefert aber „[::1]“ mit Klammern — http.request() hielt das
// für einen DNS-Namen (ENOTFOUND). Echter Server auf IPv6-Loopback.
test('EOS adapter reaches EOS at an IPv6 literal (http://[::1]:port)', async (t) => {
  const requests = [];
  const server = http.createServer((req, res) => {
    requests.push(req.url);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end('{}');
  });
  const listening = await new Promise((resolve) => {
    server.once('error', () => resolve(false));
    server.listen(0, '::1', () => resolve(true));
  });
  if (!listening) { t.skip('kein IPv6-Loopback auf diesem Rechner'); return; }
  try {
    const adapter = createEosAdapter(makeCtx(`http://[::1]:${server.address().port}`));
    await adapter.getOptimizationSolution();
    assert.ok(requests.length >= 1, 'request must reach the IPv6 loopback server');
  } finally {
    await new Promise((r) => server.close(r));
  }
});

// DVhub 1.0.10 (E-Auto-Frist, eos-forecast-bridge extendForEvDeadline): Reicht
// der Steuerzeitraum bis zur Abfahrt in geschätzte Preise, setzt DVhub aus
// diesen Slots keine Akku-Regeln um — bis sie dran sind, hat EOS mit echten
// Preisen neu gerechnet. Ohne Kennzeichnung bleibt alles wie bisher.
// Die Grenze gehört zum Plan (generated_at): Lauf-Angaben zählen nur für den
// Plan aus genau diesem Lauf (Codex 8ecb4fa9 / Gesamtprüfung 1.0.10).
const EST_ROWS = ['2026-06-06T21:45:00Z', '2026-06-06T22:00:00Z', '2026-06-06T22:15:00Z'];
function estimateSolution(generatedAt, feedinWh = 3000) {
  const data = {};
  const pred = {};
  for (const ts of EST_ROWS) {
    data[ts] = { battery1_soc_factor: 0.8, grid_consumption_energy_wh: 0, grid_feedin_energy_wh: feedinWh };
    pred[ts] = { feed_in_tariff_amt_kwh: 0.2 };
  }
  return { generated_at: generatedAt, solution: { data }, prediction: { data: pred } };
}
async function slotsWith(state, generatedAt, feedinWh = 3000) {
  const mock = await createMockEos((req, res) => { res.writeHead(200, { 'Content-Type': 'application/json' }); res.end(JSON.stringify(estimateSolution(generatedAt, feedinWh))); });
  try {
    const base = makeCtx(`http://127.0.0.1:${mock.port}`);
    // state als Funktion: bekommt die Kennung des EOS-Ziels (eosTargetKey).
    const ctx = { ...base, state: typeof state === 'function' ? state(eosTargetKey(base.getCfg())) : state };
    const slots = await createEosAdapter(ctx).pullGridSetpoints();
    return slots.map((x) => new Date(x.ts).toISOString());
  } finally {
    await mock.close();
  }
}
const ALL3 = ['2026-06-06T21:45:00.000Z', '2026-06-06T22:00:00.000Z', '2026-06-06T22:15:00.000Z'];
const FIRST1 = ['2026-06-06T21:45:00.000Z'];
const ms = (iso) => Date.parse(iso);

test('pullGridSetpoints: keine Regeln aus Slots mit geschätzten Preisen (Plan aus dem letzten Lauf)', async () => {
  const run = (estimatedFrom) => ({ eosRun: { lastPlanControl: { hours: 17, estimatedFrom, runStartedAt: ms('2026-06-06T20:00:00Z'), runDoneAt: ms('2026-06-06T20:10:00Z') } } });
  assert.deepEqual(await slotsWith({ optimizer: run('2026-06-06T22:00:00.000Z') }, '2026-06-06T20:09:30Z'), FIRST1);
  assert.deepEqual(await slotsWith({ optimizer: run(null) }, '2026-06-06T20:09:30Z'), ALL3, 'ohne geschätzte Preise im Plan alles wie bisher');
});

// Codex-Gegenprüfung 3a14d90c (P2): Lösung schon da, bevor der Lauf-Aufruf
// antwortet — dann gilt die Angabe des laufenden Laufs.
test('pullGridSetpoints: Grenze aus dem laufenden Lauf, wenn der Plan aus ihm stammt', async () => {
  const state = { optimizer: { eosRun: { inFlight: true, startedAt: ms('2026-06-06T21:00:00Z'), runControl: { estimatedFrom: '2026-06-06T22:00:00.000Z' }, lastPlanControl: { estimatedFrom: null, runStartedAt: ms('2026-06-06T19:00:00Z'), runDoneAt: ms('2026-06-06T19:10:00Z') } } } };
  assert.deepEqual(await slotsWith(state, '2026-06-06T21:20:00Z'), FIRST1);
});

// Gesamtprüfung 1.0.10 / Codex 8ecb4fa9 (P2): Nach einem DVhub-Neustart fehlen
// die Lauf-Angaben, EOS liefert aber noch den alten Plan (mit geschätzten Preisen
// gerechnet). Kommen inzwischen die echten Preise für morgen, darf das Ende der
// JETZT echten Preise den alten Plan nicht freischalten.
test('pullGridSetpoints: nach Neustart schalten neue echte Preise einen alten Plan nicht frei', async () => {
  const state = { optimizer: { eosRealPriceEnd: '2026-06-07T22:00:00.000Z', eosRealPriceEnds: [{ at: ms('2026-06-07T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' }] } };
  // Plan von 23:00 Berlin, vor dem Neustart: echte Preise reichten sicher nur bis Mitternacht.
  assert.deepEqual(await slotsWith(state, '2026-06-06T21:00:00Z'), FIRST1);
});

// Codex 8ecb4fa9 (P2): Die Grenze eines alten Laufs gilt nicht für spätere Pläne
// (z. B. nach dem Umstellen auf „EOS rechnet nach eigenem Takt“) — sonst fiele
// jede Regel hinter die alte Grenze weg, sobald die Zeit sie erreicht.
test('pullGridSetpoints: Grenze eines alten Laufs gilt nicht für einen späteren Plan', async () => {
  const state = { optimizer: {
    eosRun: { inFlight: false, lastPlanControl: { estimatedFrom: '2026-06-06T22:00:00.000Z', runStartedAt: ms('2026-06-06T09:50:00Z'), runDoneAt: ms('2026-06-06T10:00:00Z') }, runControl: { estimatedFrom: '2026-06-06T22:00:00.000Z' }, startedAt: ms('2026-06-06T09:50:00Z') },
    eosRealPriceEnd: '2026-06-07T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T09:00:00Z'), end: '2026-06-06T22:00:00.000Z' }, { at: ms('2026-06-06T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, '2026-06-06T21:30:00Z'), ALL3);
  // Plan aus EOS' eigenem Takt kurz nach dem neuen Preis-Push: Preise des Laufs unbekannt → alte Grenze.
  assert.deepEqual(await slotsWith(state, '2026-06-06T12:00:00Z'), FIRST1);
});

// Codex 66ae1b46 (P2): Ohne generated_at rückte die Grenze mit der Uhr vor —
// derselbe, nie neu gerechnete Plan bekam mit neuen echten Preisen zusätzliche
// Regeln. Jetzt bleibt die Grenze für diesen Plan fest (beim ersten Sehen).
test('pullGridSetpoints: Plan ohne generated_at behält seine Grenze, auch wenn neue Preise kommen', async () => {
  const state = { optimizer: {
    eosRun: { lastPlanControl: { estimatedFrom: '2026-06-06T22:00:00.000Z', runStartedAt: ms('2026-06-06T20:00:00Z'), runDoneAt: ms('2026-06-06T20:10:00Z') } },
    eosRealPriceEnd: '2026-06-06T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T09:00:00Z'), end: '2026-06-06T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, undefined), FIRST1);
  state.optimizer.eosRealPriceEnd = '2026-06-07T22:00:00.000Z';
  state.optimizer.eosRealPriceEnds.push({ at: ms('2026-06-07T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' });
  state.optimizer.eosRun.lastPlanControl = { estimatedFrom: null, runStartedAt: ms('2026-06-07T12:00:00Z'), runDoneAt: ms('2026-06-07T12:10:00Z') };
  assert.deepEqual(await slotsWith(state, undefined), FIRST1, 'derselbe Plan, nicht neu gerechnet');
});

// Codex 66ae1b46 (P2): Nach einem Neustart fiel ein Plan von 00:00–02:00
// (Berlin) auf die schon vergangene Mitternacht zurück — alle Nacht-Regeln weg.
test('pullGridSetpoints: Plan kurz nach Mitternacht (Neustart) wird nicht auf den Vortag gekappt', async () => {
  // 00:30 Berlin am 07.06.: echte Preise reichen mindestens bis Mitternacht 07./08.06.
  assert.deepEqual(await slotsWith({ optimizer: {} }, '2026-06-06T22:30:00Z'), ALL3);
});

// Gesamtprüfung 1.0.10 Runde 2 (P2): Ein Plan, der fertig wird, während ein
// neuer Lauf rechnet, stammt nicht sicher aus diesem Lauf (z. B. Lauf aus der
// Zeit vor einem DVhub-Neustart). Dessen „keine Schätzung“ darf den alten Plan
// nicht freischalten — es gilt zusätzlich die Grenze für unbekannte Läufe.
test('pullGridSetpoints: Plan während eines laufenden Laufs bekommt nicht ungeprüft dessen Angaben', async () => {
  const state = { optimizer: {
    eosRun: { inFlight: true, startedAt: ms('2026-06-06T11:45:00Z'), runControl: { estimatedFrom: null } },
    eosRealPriceEnd: '2026-06-07T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T06:00:00Z'), end: '2026-06-06T22:00:00.000Z' }, { at: ms('2026-06-06T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, '2026-06-06T12:00:00Z'), FIRST1);
});

// Gesamtprüfung 1.0.10 Runde 2 (P2): Der Rückblick für Pläne ohne Lauf-Angaben
// muss die längste zulässige Laufzeit abdecken (EOS_RUN_TIMEOUT_MS 3 h): ein Lauf
// 12:30–15:15 rechnete mit den Preisen von 12:30, nicht mit denen von 13:15.
test('pullGridSetpoints: Rückblick deckt die längste Laufzeit ab', async () => {
  const state = { optimizer: {
    eosRealPriceEnd: '2026-06-07T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T09:00:00Z'), end: '2026-06-06T22:00:00.000Z' }, { at: ms('2026-06-06T13:15:00Z'), end: '2026-06-07T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, '2026-06-06T15:15:00Z'), FIRST1);
});

// Fable-Prüfung R3, P3-2 (10.11.2026): „EOS nach eigenem Takt“ — Pläne passen
// nie zu einem Lauf, galt immer der Stand von vor 3 h 02 min: zwischen ~13 und
// ~16 Uhr schnitt DVhub an der heutigen Mitternacht, obwohl die Preise für
// morgen da sind. In diesem Modus schickt DVhub aber gar keine Schätzwerte und
// löscht alte (eos-forecast-bridge clearStaleEstimates). Lagen schon zum
// frühesten möglichen Laufbeginn keine Schätzwerte mehr in EOS
// (eosEstimatesClearedAt), kann der Plan keine enthalten — dann gilt nur die
// aktuelle Preisgrenze.
test('P3-2: eigener Takt ohne Schätzwerte in EOS — kein Schnitt an der alten Mitternacht', async () => {
  const base = () => ({
    eosRealPriceEnd: '2026-06-07T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T09:00:00Z'), end: '2026-06-06T22:00:00.000Z' }, { at: ms('2026-06-06T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' }],
  });
  const clean = (at, extra = {}) => (target) => ({ optimizer: { ...base(), eosEstimatesClearedAt: at, eosEstimatesClearedTarget: target, ...extra } });
  // Plan 14:00 Berlin, Schätzwerte seit 05:00 UTC aus EOS gelöscht → alle Regeln.
  assert.deepEqual(await slotsWith(clean(ms('2026-06-06T05:00:00Z')), '2026-06-06T12:00:00Z'), ALL3);
  // Gelöscht erst 10:00 UTC: der Lauf kann vorher begonnen haben → vorsichtig wie bisher.
  assert.deepEqual(await slotsWith(clean(ms('2026-06-06T10:00:00Z')), '2026-06-06T12:00:00Z'), FIRST1);
  // Unbekannt (z. B. gleich nach dem Neustart, noch kein Push) → wie bisher.
  assert.deepEqual(await slotsWith({ optimizer: base() }, '2026-06-06T12:00:00Z'), FIRST1);
  // Die aktuelle Preisgrenze schneidet weiter.
  assert.deepEqual(await slotsWith(clean(ms('2026-06-06T05:00:00Z'), { eosRealPriceEnd: '2026-06-06T22:00:00.000Z' }), '2026-06-06T12:00:00Z'), FIRST1);
  // Codex d81a0ddc: Merker eines anderen EOS (Adresse geändert) gilt nicht.
  assert.deepEqual(await slotsWith({ optimizer: { ...base(), eosEstimatesClearedAt: ms('2026-06-06T05:00:00Z'), eosEstimatesClearedTarget: 'anderes-eos' } }, '2026-06-06T12:00:00Z'), FIRST1);
});

// Codex ea233cd1 (3× P2): Plan ohne generated_at —
// (a) festgehaltene Grenze wird mit der aktuellen Preisgrenze geschnitten,
// (b) die Grenze eines fremden, alten Laufs gilt nicht,
// (c) ein inhaltlich anderer Plan bekommt seine eigene Grenze.
test('pullGridSetpoints: Plan ohne generated_at — aktuelle Preisgrenze gilt weiter', async () => {
  const state = { optimizer: {} };
  assert.deepEqual(await slotsWith(state, undefined), ALL3);
  state.optimizer.eosRealPriceEnd = '2026-06-06T22:00:00.000Z';
  assert.deepEqual(await slotsWith(state, undefined), FIRST1);
});

test('pullGridSetpoints: Plan ohne generated_at — Grenze eines alten Laufs gilt nicht', async () => {
  const state = { optimizer: {
    eosRun: { lastPlanControl: { estimatedFrom: '2026-06-06T21:50:00.000Z', runStartedAt: ms('2026-06-06T08:00:00Z'), runDoneAt: ms('2026-06-06T08:10:00Z') } },
    eosRealPriceEnd: '2026-06-07T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T12:00:00Z'), end: '2026-06-07T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, undefined), ALL3);
});

test('pullGridSetpoints: Plan ohne generated_at — anderer Inhalt, eigene Grenze', async () => {
  const state = { optimizer: {
    eosRealPriceEnd: '2026-06-06T22:00:00.000Z',
    eosRealPriceEnds: [{ at: ms('2026-06-06T09:00:00Z'), end: '2026-06-06T22:00:00.000Z' }],
  } };
  assert.deepEqual(await slotsWith(state, undefined, 3000), FIRST1);
  state.optimizer.eosRealPriceEnd = '2026-06-07T22:00:00.000Z';
  state.optimizer.eosRealPriceEnds.push({ at: ms('2026-06-07T11:30:00Z'), end: '2026-06-07T22:00:00.000Z' });
  assert.deepEqual(await slotsWith(state, undefined, 2500), ALL3, 'neu gerechneter Plan');
  assert.deepEqual(await slotsWith(state, undefined, 3000), FIRST1, 'der alte Plan behält seine Grenze');
});

// Codex 298128c1 (P2): Beim ersten Sehen eines Plans ohne generated_at zählt die
// dann gültige Preisgrenze mit — spätere, weitere echte Preise schalten den
// unveränderten Plan nicht frei.
test('pullGridSetpoints: Plan ohne generated_at — Preisgrenze beim ersten Sehen bleibt', async () => {
  const state = { optimizer: { eosRealPriceEnd: '2026-06-06T22:00:00.000Z' } };
  assert.deepEqual(await slotsWith(state, undefined), FIRST1);
  state.optimizer.eosRealPriceEnd = '2026-06-07T22:00:00.000Z';
  assert.deepEqual(await slotsWith(state, undefined), FIRST1);
});
