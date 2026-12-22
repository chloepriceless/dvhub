// § 14a: Was die Wallbox-Steuerung als sicher geltende Obergrenze meldet
// (gridCapBoundW), darf nie unter dem liegen, was an der Box tatsächlich
// gelten kann — und soll die übrigen Geräte nicht unnötig warten lassen.
// Gegenprüfung 07.12.2026 (Opus, ohne Codex), Befunde 1–5 und 8.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createEosEvccBridge } from '../services/optimizer/eos-evcc-bridge.js';
import { createParagraph14aService } from '../services/paragraph14a/index.js';
import { createRig, evccServer } from './helpers/wallbox-limit-rig.js';

function direkt({ cap, charger, paused = () => false, cfg = { wallbox: { type: 'goe', goe: { url: 'http://b' } }, optimizer: { evMaxChargeW: 11_000 } } }) {
  const clock = { t: 1_700_000_000_000 };
  const b = createEosEvccBridge({
    now: () => clock.t,
    getCfg: () => cfg,
    getSolution: async () => null, getCharger: () => charger, getGridCapW: () => cap.w,
    isProActive: () => true, isPaused: paused, pushLog: () => {},
    loadOwned: () => null, saveOwned: () => {}, loadOverride: () => null, saveOverride: () => {},
  });
  return { b, clock };
}

test('Nachweis evcc: altes „aus“ zählt nicht mehr, sobald ein Ladebefehl unklar ist (P1)', async () => {
  const evcc = await evccServer([{ mode: 'pv' }]);
  const r = await createRig({ evcc, cap: 1000, enabled: true, plan: 1 });
  try {
    await r.tick(2);
    assert.equal(r.bridge.gridCapBoundW(), 0, 'aus nachgewiesen');
    evcc.fail = (cmd) => (cmd === 'mode/1/now' ? 'lost' : null);
    r.s.cap = 8000;
    await r.tick(1);
    const bound = r.bridge.gridCapBoundW();
    assert.ok(bound == null || bound >= evcc.watts(), `gemeldet ${bound} W, evcc lädt mit ${evcc.watts()} W`);
  } finally { await r.close(); }
});

test('Nachweis evcc: fest einphasiger Ladepunkt wird einphasig gerechnet', async () => {
  const evcc = await evccServer([{ mode: 'pv', phasesConfigured: 1, pvPhases: 1 }]);
  const r = await createRig({ evcc, cap: 3000, enabled: true });
  r.s.pro = false;
  try {
    await r.tick(2);
    const bound = r.bridge.gridCapBoundW();
    assert.ok(bound != null && bound <= 3000, `gemeldet ${bound} W bei Anteil 3000 W (maxcurrent ${evcc.lps[0].maxCurrent})`);
  } finally { await r.close(); }
});

test('Nachweis: während ein größerer Strom unterwegs ist, gilt höchstens der größere (nicht die volle Leistung)', async () => {
  let open; const gate = new Promise((res) => { open = res; });
  let slow = false;
  const charger = {
    type: 'goe', isConfigured: () => true, identity: () => 'x',
    charge: async () => { if (slow) await gate; return { ok: true }; },
    stop: async () => ({ ok: true }), release: async () => ({ ok: true }),
    status: async () => ({ ok: true, connected: true, charging: true }),
  };
  const cap = { w: 5000 };
  const { b, clock } = direkt({ cap, charger });
  await b.tick({ force: true });
  assert.equal(Math.round(b.gridCapBoundW()), 4968, '5 kW → 7,2 A');
  cap.w = 7000; slow = true; clock.t += 61_000;
  const p = b.tick({ force: true });
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(Math.round(b.gridCapBoundW()), 6969, 'unterwegs: höchstens 10,1 A');
  open(); await p;
  assert.equal(Math.round(b.gridCapBoundW()), 6969, 'quittiert');
});

test('Nachweis nach Not-Halt: die Grenze geht wieder hinaus, auch an eine ruhende Box', async () => {
  let paused = false; let charging = true;
  const writes = [];
  const charger = {
    type: 'goe', isConfigured: () => true, identity: () => 'x',
    charge: async (a) => { writes.push(`charge ${a}`); return { ok: true }; },
    stop: async () => { writes.push('stop'); return { ok: true }; },
    release: async () => { writes.push('release'); return { ok: true }; },
    status: async () => ({ ok: true, connected: true, charging }),
  };
  const cap = { w: 5000 };
  const { b, clock } = direkt({ cap, charger, paused: () => paused });
  await b.tick();
  assert.equal(Math.round(b.gridCapBoundW()), 4968, '5 kW → 7,2 A');
  charging = false;
  paused = true; await b.emergencyStop(); clock.t += 30_000; await b.tick();
  paused = false;
  for (let i = 0; i < 3; i++) { clock.t += 30_000; await b.tick(); await b.limitsChanged(); }
  assert.equal(Math.round(b.gridCapBoundW()), 4968, `Befehle: ${writes.join(', ')}`);
});

test('Nachweis: keine eingerichtete Box → nichts zurückhalten (0 W), die Messung zählt', async () => {
  const charger = { type: 'goe', isConfigured: () => false, identity: () => 'x' };
  const { b } = direkt({ cap: { w: 5000 }, charger, cfg: { wallbox: { type: 'goe', goe: { url: '' } }, optimizer: { evMaxChargeW: 11_000 } } });
  assert.equal(b.gridCapBoundW(), 0);
});

test('§14a: die gemessene Leistung der Box ist die Untergrenze des Rückhalts', () => {
  const clock = { t: 1_700_000_000_000 };
  const cfg = {
    gridPositiveMeans: 'feed_in',
    wallbox: { type: 'goe', goe: { url: 'http://box' } },
    optimizer: { evMaxChargeW: 5_000 },
    paragraph14a: { allocation: 'priority', demandFirst: true, usePvSurplus: false },
  };
  const state = { ctrl: { eebusConsumptionLimitW: 10_000 }, meter: { ok: true, updatedAt: clock.t, grid_total_w: 0 }, victron: {} };
  const ctx = {
    state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: () => {} },
    chargerStatus: { fresh: () => ({ ok: true, connected: true, charging: true, powerW: 11_000 }), raw: () => null },
    eebus: {
      consumptionDevices: () => [{ id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: 4000 }],
      lostConsumptionDevices: () => [], controlIssues: () => [], applyConsumptionShares: () => {},
    },
    // Box hat nachweislich 7 A, lädt aber (von Hand umgestellt) mit 11 kW.
    eosEvccBridge: { gridCapBoundW: () => 7 * 230 * 3, tick: async () => ({ ok: true }) },
  };
  const p14a = createParagraph14aService(ctx, { now: () => clock.t, setInterval: () => 0, clearInterval: () => {} });
  p14a.update();
  const s = p14a.summary();
  assert.equal(s.wallboxHoldW, 11_000, `Rückhalt ${s.wallboxHoldW}`);
  assert.equal(state.p14a.shares.wp ?? 0, 0, 'neben 11 kW bleibt bei 10 kW Vorgabe nichts für die Wärmepumpe');
});

test('Nachweis: eingerichtete, aber gerade nicht auffindbare Box (Victron vor dem GX-Scan) → nicht nachgewiesen, nicht 0', async () => {
  const charger = { type: 'goe', isConfigured: () => false, identity: () => 'x' };
  const { b } = direkt({ cap: { w: 5000 }, charger });
  // direkt() richtet go-e mit URL ein: laut Einstellung ist eine Box da.
  assert.equal(b.gridCapBoundW(), null);
});

test('Nachweis: nach dem Wechsel auf eine andere Box gleichen Typs geht die Grenze an die neue (auch wenn sie ruht)', async () => {
  const writes = [];
  let ident = 'goe|url=http://alt';
  const charger = {
    type: 'goe', isConfigured: () => true, identity: () => ident,
    charge: async (a) => { writes.push(`${ident} charge ${a}`); return { ok: true }; },
    stop: async () => ({ ok: true }), release: async () => ({ ok: true }),
    status: async () => ({ ok: true, connected: true, charging: false }),
  };
  const cap = { w: 5000 };
  const { b, clock } = direkt({ cap, charger });
  await b.tick();
  assert.equal(Math.round(b.gridCapBoundW()), 4968);
  ident = 'goe|url=http://neu';
  for (let i = 0; i < 2; i++) { clock.t += 30_000; await b.tick(); await b.limitsChanged(); }
  assert.equal(Math.round(b.gridCapBoundW() ?? -1), 4968, `Befehle: ${writes.join(', ')}`);
});

test('§14a: Messung über dem Nachweis zählt ganz und flattert nicht um die Toleranz (Hysterese)', () => {
  const clock = { t: 1_700_000_000_000 };
  const measured = { w: 4540 };
  const cfg = {
    gridPositiveMeans: 'feed_in',
    wallbox: { type: 'goe', goe: { url: 'http://box' } },
    optimizer: { evMaxChargeW: 11_000 },
    paragraph14a: { allocation: 'priority', demandFirst: true, usePvSurplus: false },
  };
  const state = { ctrl: { eebusConsumptionLimitW: 10_000 }, meter: { ok: true, updatedAt: clock.t, grid_total_w: 0 }, victron: {} };
  const ctx = {
    state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: () => {} },
    chargerStatus: { fresh: () => ({ ok: true, connected: true, charging: true, powerW: measured.w }), raw: () => null },
    eebus: {
      consumptionDevices: () => [{ id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: 9000 }],
      lostConsumptionDevices: () => [], controlIssues: () => [], applyConsumptionShares: () => {},
    },
    eosEvccBridge: { gridCapBoundW: () => 4140, tick: async () => ({ ok: true }) },
  };
  const p14a = createParagraph14aService(ctx, { now: () => clock.t, setInterval: () => 0, clearInterval: () => {} });
  // Anteil der Box liegt hier unter dem Rückhalt — so wird er sichtbar.
  state.ctrl.eebusConsumptionLimitW = 6_000;
  p14a.update();
  const h1 = p14a.summary().wallboxHoldW;
  measured.w = 4420; clock.t += 5_000; state.meter.updatedAt = clock.t;
  p14a.update();
  const h2 = p14a.summary().wallboxHoldW;
  assert.ok(h1 != null && h2 != null, `Rückhalt ${h1} / ${h2}`);
  assert.equal(h1, 4540, 'über der Toleranz: die ganze Messung');
  assert.ok(Math.abs(h1 - h2) <= 150, `Sprung ${h1} → ${h2} bei 120 W weniger Messung`);
  measured.w = 4200; clock.t += 5_000; state.meter.updatedAt = clock.t;
  p14a.update();
  assert.equal(p14a.summary().wallboxHoldW ?? 4140, 4140, 'unter der halben Toleranz: wieder der Nachweis');
});
