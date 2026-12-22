// „X Viertelstunden geschätzt“ nur für echte Lücken (Christin 05.12.2026): Akku-Leistung = Entladen − Laden
// ist exakt. Auf .60 waren 2026 alle 7 600 „geschätzten“ Viertelstunden nur diese berechnete Akku-Leistung
// aus dem VRM-Import. Gilt für neu importierte UND schon gespeicherte Zeilen, in beiden Speichern.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import { dropExactBatteryPower } from '../energy-source-rule.js';
import { createTelemetryStore } from '../telemetry-store.js';
import { createTelemetryStorePg } from '../telemetry-store-pg.js';

const TS = '2026-03-09T12:00:00.000Z';
const RANGE = { start: TS, end: '2026-03-09T12:15:00.000Z' };
const sample = (seriesKey, value, meta) => ({
  seriesKey, ts: TS, value, scope: 'history', source: 'vrm_import', quality: 'backfilled',
  resolutionSeconds: 900, unit: 'W', ...(meta ? { meta } : {})
});
const OLD_POWER_META = { provenance: 'estimated', derivedFrom: ['battery_discharge_w', 'battery_charge_w'] };

function sqliteStore() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-est-'));
  return createTelemetryStore({ dbPath: path.join(dir, 't.sqlite'), rawRetentionDays: 30, rollupIntervals: [900] });
}

test('Regel: Akku-Leistung fällt nur weg, wenn Laden und Entladen aus derselben Quelle da und nicht geschätzt sind', () => {
  const both = { powerKind: 'vrm_import', chargeKind: 'vrm_import', dischargeKind: 'vrm_import' };
  assert.deepEqual(dropExactBatteryPower(['battery_power_w'], both), []);
  assert.deepEqual(dropExactBatteryPower(['battery_power_w', 'load_power_w'], both), ['load_power_w']);
  assert.deepEqual(dropExactBatteryPower(['battery_power_w'], { ...both, dischargeKind: null }), ['battery_power_w']);
  // Codex 1a99e33d P2: VRM-Leistung, aber Entladen lokal → nicht aus den gewählten Flüssen berechnet.
  assert.deepEqual(dropExactBatteryPower(['battery_power_w'], { ...both, dischargeKind: 'local_live' }), ['battery_power_w']);
  assert.deepEqual(dropExactBatteryPower(['battery_power_w', 'battery_charge_w'], both), ['battery_power_w', 'battery_charge_w']);
  assert.deepEqual(dropExactBatteryPower(['load_power_w'], both), ['load_power_w']);
});

test('SQLite: alte „geschätzte“ Akku-Leistung zählt nicht, echte Lücke (Hauslast) schon', () => {
  const store = sqliteStore();
  try {
    store.writeSamples([
      sample('battery_charge_w', 400), sample('battery_discharge_w', 0),
      sample('battery_power_w', -400, OLD_POWER_META),
      sample('grid_import_w', 1000)
    ]);
    for (const slot of [store.listAggregatedEnergySlots({ ...RANGE, bucketSeconds: 900 })[0], store.listMaterializedEnergySlots(RANGE)[0]]) {
      assert.equal(slot.estimated, false);
      assert.deepEqual(slot.estimatedSeriesKeys, []);
    }
    store.writeSamples([sample('load_power_w', 600, { provenance: 'estimated', derivedFrom: ['grid_import_w'] })]);
    for (const slot of [store.listAggregatedEnergySlots({ ...RANGE, bucketSeconds: 900 })[0], store.listMaterializedEnergySlots(RANGE)[0]]) {
      assert.equal(slot.estimated, true);
      assert.deepEqual(slot.estimatedSeriesKeys, ['load_power_w']);
    }
  } finally {
    store.close();
  }
});

test('SQLite: ohne gemessenes Entladen bleibt die Akku-Leistung geschätzt', () => {
  const store = sqliteStore();
  try {
    store.writeSamples([sample('battery_charge_w', 400), sample('battery_power_w', -400, OLD_POWER_META)]);
    const [slot] = store.listMaterializedEnergySlots(RANGE);
    assert.equal(slot.estimated, true);
    assert.deepEqual(slot.estimatedSeriesKeys, ['battery_power_w']);
  } finally {
    store.close();
  }
});

test('PG (Viertelstunden aus energy_slots_15m): alte Zeilen mit estimated=true an der Akku-Leistung zählen nicht', async () => {
  const row = (extra) => ({
    slot_start_utc: new Date(TS), available_kinds: ['vrm_import'], selected_kinds: ['vrm_import'],
    vrm_selected: true, battery_vrm: false, incomplete_keys: null, ...extra
  });
  const VRM3 = ['battery_power_w=vrm_import', 'battery_charge_w=vrm_import', 'battery_discharge_w=vrm_import'];
  const rows = [
    row({ estimated_keys: ['battery_power_w'], battery_kinds: VRM3, battery_charge_w: 0.1, battery_discharge_w: 0, battery_power_w: -0.1 }),
    row({ slot_start_utc: new Date('2026-03-09T12:15:00.000Z'), estimated_keys: ['battery_power_w'], battery_kinds: VRM3.slice(0, 2), battery_charge_w: 0.1, battery_discharge_w: null }),
    row({ slot_start_utc: new Date('2026-03-09T12:30:00.000Z'), estimated_keys: ['battery_power_w', 'load_power_w'], battery_kinds: VRM3, battery_charge_w: 0.1, battery_discharge_w: 0 }),
    row({ slot_start_utc: new Date('2026-03-09T12:45:00.000Z'), estimated_keys: ['battery_power_w'], battery_kinds: [...VRM3.slice(0, 2), 'battery_discharge_w=local_live'], battery_charge_w: 0.1, battery_discharge_w: 0.05 })
  ];
  const pool = { query: async () => ({ rows }), connect: async () => ({ query: async () => ({ rows: [] }), release() {} }) };
  const store = createTelemetryStorePg(pool);
  const slots = await store.listMaterializedEnergySlots({ start: TS, end: '2026-03-09T13:00:00.000Z' });
  assert.deepEqual(slots.map((s) => s.estimatedSeriesKeys), [[], ['battery_power_w'], ['load_power_w'], ['battery_power_w']]);
  assert.deepEqual(slots.map((s) => s.estimated), [false, true, true, true]);
});

test('SQLite: VRM-Akku-Leistung mit lokalem Entladen bleibt geschätzt (Codex 1a99e33d P2)', () => {
  const store = sqliteStore();
  try {
    store.writeSamples([
      sample('battery_charge_w', 400), sample('battery_power_w', -400, OLD_POWER_META),
      { ...sample('battery_discharge_w', 200), scope: 'live', source: 'local_poll', quality: 'raw' }
    ]);
    const [slot] = store.listMaterializedEnergySlots(RANGE);
    assert.deepEqual(slot.estimatedSeriesKeys, ['battery_power_w']);
  } finally {
    store.close();
  }
});
