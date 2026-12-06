// Gemeinsamer Kern battery-core.js (Deye, SolaX, Growatt) — Sicherheitsfälle aus der unabhängigen Prüfung des
// Sammelzweigs (06.12.2026): gescheiterte Rücknahme im Not-Halt, nicht speicherbare Sicherung, Rücklesen der
// Rücknahme, H-8 nach einem langen Not-Halt. Growatt ist der härteste Fall: kein Watchdog im Gerät.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createGrowattSphActuator } from '../services/inverter/actuators/growatt-sph.js';

const WHOLE_DAY_STOP = (23 << 8) | 59;
const SAVED = { gridParams: [100, 10], gridSlot: [0, 0, 0], batParams: [100, 100, 0], batSlot: [0, 0, 0] };

function growatt({ stored = null, failWrites = () => false, ignoreWrites = false, storeThrows = false } = {}) {
  const regs = new Map();
  for (let a = 1000; a < 1120; a += 1) regs.set(a, 0);
  const w = { regs, writes: [], halted: false, t: 0, stored };
  const act = createGrowattSphActuator({
    getCfg: () => ({ victron: { host: 'h', port: 502, unitId: 1 }, optimizer: { maxChargeW: 5000, maxDischargeW: 5000 } }),
    read: async (fc, a, n) => (fc === 4 ? [5000] : Array.from({ length: n }, (_, i) => regs.get(a + i) ?? 0)),
    submit: async (op) => {
      const a = op.args[0];
      w.writes.push({ halted: w.halted, address: a.address, values: a.values || [a.value] });
      if (failWrites()) throw new Error('ECONNRESET');
      if (!ignoreWrites) (a.values || [a.value]).forEach((v, i) => regs.set(a.address + i, v));
      return {};
    },
    isHalted: () => w.halted, now: () => 1e12 + w.t, monoNow: () => w.t + 1e9,
    store: { load: () => w.stored, save: (o) => { if (storeThrows) throw new Error('ENOSPC'); w.stored = o; } },
    telemetry: () => ({ gridImportW: 0, batteryW: 0, pvW: 0, loadW: 500, socPct: 50 }),
    pushLog: () => {},
  });
  return { act, w };
}
// DVhub führt Battery First mit 50 % (Besitz aus der Zeit vor einem Neustart).
const OWNED = () => ({
  actuator: 'growatt-sph', owns: true, saved: SAVED,
  cmd: { kind: 'mode', mode: 'batFirst', ratePct: 50, stopSocPct: 100, wrote: { batFirst: [[50, 100, 1]] } },
  lastKnownCmd: { kind: 'mode', mode: 'batFirst', ratePct: 50, stopSocPct: 100, wrote: { batFirst: [[50, 100, 1]] } },
  pendingRestore: null,
});
function batFirstOn(regs) {
  regs.set(1100, 0); regs.set(1101, WHOLE_DAY_STOP); regs.set(1102, 1);
  regs.set(1090, 50); regs.set(1091, 100); regs.set(1092, 1);
}

test('Not-Halt, Rücknahme scheitert (Gateway weg) → Besitz bleibt gespeichert, nach dem Aufheben nimmt DVhub zurück', async () => {
  let fail = true;
  const { act, w } = growatt({ stored: OWNED(), failWrites: () => fail });
  batFirstOn(w.regs);
  w.halted = true;
  const r = await act.release('emergency_stop');
  assert.equal(r.ok, false);
  assert.equal(w.stored.owns, true, 'Besitz bleibt gespeichert');
  // Im Not-Halt kein zweiter Versuch.
  const n = w.writes.length;
  await act.release('emergency_stop');
  await act.tick();
  assert.equal(w.writes.length, n, 'im Not-Halt nichts mehr geschrieben');
  // Aufgehoben, Gateway wieder da → DVhubs Fenster aus, Kundenwerte zurück.
  w.halted = false; fail = false; w.t += 200000;
  await act.tick();
  assert.equal(w.regs.get(1102), 0, 'Battery-First-Fenster aus');
  assert.deepEqual([w.regs.get(1090), w.regs.get(1091), w.regs.get(1092)], SAVED.batParams, 'Kundenrate zurück');
  assert.equal(w.stored.owns, false);
});

test('Sicherung nicht speicherbar (ENOSPC) → keine Übernahme, kein einziger Write', async () => {
  const { act, w } = growatt({ storeThrows: true });
  w.regs.set(37, 5000);
  const r = await act.applySetpoint('gridSetpointW', 4000, 'eos');
  assert.equal(r.ok, false, JSON.stringify(r));
  assert.match(String(r.error), /store_failed/);
  assert.deepEqual(w.writes, []);
});

test('Rücknahme: Gerät nimmt den Write an, ändert das Register aber nicht → kein „frei“, Besitz bleibt', async () => {
  const { act, w } = growatt({ stored: OWNED(), ignoreWrites: true });
  batFirstOn(w.regs);
  const r = await act.release('manual');
  assert.equal(r.ok, false, JSON.stringify(r));
  assert.match(String(r.error), /1100|gelesen/);
  assert.equal(w.stored.owns, true);
});

test('H-8 nach langem Not-Halt: Kunde richtet eigenes Grid-First-Fenster ein → DVhub stellt nur seine Liste zurück', async () => {
  const { act, w } = growatt({ stored: OWNED() });
  batFirstOn(w.regs);
  w.halted = true;
  assert.equal((await act.release('emergency_stop')).ok, true);
  assert.equal(w.regs.get(1102), 0, 'im Not-Halt: DVhubs Fenster aus');
  // Während des Not-Halts: Kunde stellt Grid First (Rate 70 %, SoC 20) ein — Liste, die DVhub nie benutzt hat.
  w.regs.set(1070, 70); w.regs.set(1071, 20);
  w.regs.set(1080, 0); w.regs.set(1081, WHOLE_DAY_STOP); w.regs.set(1082, 1);
  w.halted = false; w.t += 200000;
  await act.tick();
  assert.deepEqual([w.regs.get(1070), w.regs.get(1071)], [70, 20], 'Kundenrate Grid First bleibt');
  assert.equal(w.regs.get(1082), 1, 'Kundenfenster bleibt an');
  assert.deepEqual([w.regs.get(1090), w.regs.get(1091), w.regs.get(1092)], SAVED.batParams, 'DVhubs Battery-First-Rate zurück');
});
