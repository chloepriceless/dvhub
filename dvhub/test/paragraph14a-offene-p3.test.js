// § 14a: drei kleine, bewusst offen gelassene Punkte aus der Gegenprüfung
// vom 07.12.2026 (Opus, ohne Codex), nachgezogen am 07.12.:
//  N4 — Phasen 1 → 3: solange ein eigener Phasenbefehl auf mehr als eine Phase
//       unterwegs ist, rechnet der Nachweis dreiphasig.
//  G  — Gegenrichtung: Die Wallbox bekommt erst mehr, wenn die übrigen Geräte
//       nachweislich (Messung) auf ihren kleineren Anteil gesunken sind.
//  S  — Eine eingerichtete, aber nicht steuerbare Box hält ihre volle Leistung
//       zurück; das wird als eigener Grund angezeigt und protokolliert.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createParagraph14aService } from '../services/paragraph14a/index.js';
import { createRig, evccServer } from './helpers/wallbox-limit-rig.js';

const T0 = Date.parse('2026-11-29T18:00:00Z');

test('N4: eigener Befehl auf drei Phasen unterwegs → Nachweis dreiphasig, obwohl evcc noch eine Phase meldet', async () => {
  const evcc = await evccServer([{ mode: 'pv', phasesConfigured: 1, pvPhases: 1 }]);
  const owned = [{ charger: 'evcc', loadpoint: 1, identity: `evcc|${evcc.url}`, cmd: 'limit', confirmed: true, gridCap: false,
    phases: 1, phasesTried: 3, phasesAt: new Date(T0).toISOString(), phasesPrev: 0, dvhubModes: ['pv'] }];
  const r = await createRig({ evcc, cap: 3000, enabled: true, stores: { owned } });
  r.s.pro = false;
  try {
    // Ohne Abfragezeit: innerhalb von EV_PHASE_SETTLE_MS nach dem Befehl.
    await r.tick(1);
    const a = evcc.lps[0].maxCurrent;
    const bound = r.bridge.gridCapBoundW();
    assert.ok(bound == null || bound >= a * 230 * 3, `gemeldet ${bound} W, schaltet evcc auf drei Phasen, gelten ${a * 230 * 3} W`);
  } finally { await r.close(); }
});

test('N4: ohne eigenen Phasenbefehl bleibt ein fest einphasiger Ladepunkt einphasig (Schutztest)', async () => {
  const evcc = await evccServer([{ mode: 'pv', phasesConfigured: 1, pvPhases: 1 }]);
  const r = await createRig({ evcc, cap: 3000, enabled: true });
  r.s.pro = false;
  try {
    await r.tick(2);
    const bound = r.bridge.gridCapBoundW();
    assert.ok(bound != null && bound <= 3000, `gemeldet ${bound} W`);
  } finally { await r.close(); }
});

function service({ wp, wbMeasured = 0, car = { on: true }, bound = () => 0, limitW = 10_000, steerable } = {}) {
  const clock = { t: 1_700_000_000_000 };
  const logs = [];
  const cfg = {
    gridPositiveMeans: 'feed_in',
    wallbox: { type: 'goe', goe: { url: 'http://box' } },
    optimizer: { evMaxChargeW: 11_000 },
    // Wallbox vor Wärmepumpe: steckt ein Auto an, sinkt der Anteil der Wärmepumpe.
    paragraph14a: { allocation: 'priority', priorityPreset: 'ev_first', demandFirst: true, usePvSurplus: false },
  };
  const state = { ctrl: { eebusConsumptionLimitW: limitW }, meter: { ok: true, updatedAt: clock.t, grid_total_w: 0 }, victron: {} };
  const bridge = { gridCapBoundW: bound, tick: async () => ({ ok: true }) };
  if (steerable) bridge.chargerSteerable = steerable;
  const ctx = {
    state, getCfg: () => cfg, pushLog: (e, d) => logs.push([e, d]), mqttHub: { subscribe: () => {} },
    chargerStatus: { fresh: () => (wbMeasured == null ? null : { ok: true, connected: car.on, charging: wbMeasured > 0, powerW: wbMeasured }), raw: () => null },
    eebus: {
      consumptionDevices: () => [{ id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: wp.w }],
      lostConsumptionDevices: () => [], controlIssues: () => [], applyConsumptionShares: () => {},
    },
    eosEvccBridge: bridge,
  };
  const p14a = createParagraph14aService(ctx, { now: () => clock.t, setInterval: () => 0, clearInterval: () => {} });
  const step = (ms = 5_000) => { clock.t += ms; state.meter.updatedAt = clock.t; p14a.update(); };
  return { p14a, state, clock, logs, step, cfg };
}

test('G: Wallbox bekommt erst mehr, wenn die Wärmepumpe ihren kleineren Anteil umgesetzt hat', () => {
  // Kein Auto: die Wärmepumpe hat 9 kW und zieht sie.
  const wp = { w: 9000 };
  const car = { on: false };
  const { p14a, state, step } = service({ wp, car });
  p14a.update();
  assert.equal(state.p14a.shares.wp, 9000);
  // Auto steckt an: die Wallbox geht vor, die Wärmepumpe bekommt weniger —
  // zieht aber noch 9 kW, bis sie ihre kleinere Grenze umgesetzt hat.
  car.on = true;
  step();
  const sh = { ...state.p14a.shares };
  assert.ok((sh.wp ?? 0) < 9000, `Wärmepumpe soll weniger bekommen: ${JSON.stringify(sh)}`);
  assert.ok((sh.wallbox ?? 0) + Math.max(sh.wp ?? 0, wp.w) <= 10_000,
    `Wallbox ${sh.wallbox} W + Wärmepumpe ${wp.w} W (Anteil ${sh.wp}) über 10 kW`);
  assert.ok(p14a.summary().consumerHoldW?.wp >= 9000, `angezeigt ${JSON.stringify(p14a.summary().consumerHoldW)}`);
  // Wärmepumpe ist gesunken: spätestens nach 30 s (Schutz gegen Flattern)
  // bekommt die Wallbox ihren Anteil; bis dahin bleibt die Summe im Budget.
  wp.w = sh.wp;
  for (let i = 0; i < 7; i++) {
    step();
    const x = state.p14a.shares;
    assert.ok((x.wallbox ?? 0) + Math.max(x.wp ?? 0, wp.w) <= 10_000, JSON.stringify(x));
  }
  const sh2 = state.p14a.shares;
  assert.ok((sh2.wallbox ?? 0) >= 4100, `Wallbox danach ${sh2.wallbox} W (vorher ${sh.wallbox} W)`);
  assert.ok((sh2.wallbox ?? 0) + (sh2.wp ?? 0) <= 10_000);
  assert.equal(p14a.summary().consumerHoldW, null);
});

test('G: kleine Abweichungen der Wärmepumpe (Messung, Rundung) bremsen die Wallbox nicht (Schutztest)', () => {
  const a = service({ wp: { w: 5800 } });
  a.p14a.update();
  const b = service({ wp: { w: 6000 } });
  b.p14a.update();
  assert.equal(b.state.p14a.shares.wallbox, a.state.p14a.shares.wallbox,
    `genau: ${JSON.stringify(a.state.p14a.shares)}, +200 W: ${JSON.stringify(b.state.p14a.shares)}`);
});

test('S: eingerichtete, aber nicht steuerbare Box → eigener Grund in Anzeige und Protokoll', () => {
  const wp = { w: 0 };
  const { p14a, step, logs } = service({ wp, wbMeasured: null, bound: () => null, steerable: () => false });
  p14a.update();
  const s = p14a.summary();
  assert.equal(s.wallboxHoldW, 11_000);
  assert.equal(s.wallboxHoldReason, 'not_steerable');
  for (let i = 0; i < 30; i++) step();
  const hold = logs.filter(([e]) => e === 'paragraph14a_wallbox_hold');
  assert.equal(hold.length, 1);
  assert.equal(hold[0][1].reason, 'not_steerable');
});

test('S: steuerbare Box ohne Quittung → Grund „noch nicht bestätigt“ (Schutztest)', () => {
  const wp = { w: 0 };
  const { p14a } = service({ wp, wbMeasured: null, bound: () => null, steerable: () => true });
  p14a.update();
  const s = p14a.summary();
  assert.equal(s.wallboxHoldW, 11_000);
  assert.equal(s.wallboxHoldReason, 'unconfirmed');
});

test('N4: gescheiterter Befehl auf drei Phasen — nach einer neueren evcc-Abfrage gilt wieder die gemeldete eine Phase', async () => {
  const evcc = await evccServer([{ mode: 'pv', phasesConfigured: 1, pvPhases: 1 }]);
  const owned = [{ charger: 'evcc', loadpoint: 1, identity: `evcc|${evcc.url}`, cmd: 'limit', confirmed: true, gridCap: false,
    phases: 1, phasesTried: 3, phasesAt: new Date(T0).toISOString(), phasesPrev: 0, dvhubModes: ['pv'] }];
  let polledAt = T0 - 1000;
  const r = await createRig({ evcc, cap: 3000, enabled: true, stores: { owned }, deps: { getEvccPolledAt: () => polledAt } });
  r.s.pro = false;
  try {
    await r.tick(1);
    const a = evcc.lps[0].maxCurrent;
    assert.ok((r.bridge.gridCapBoundW() ?? Infinity) >= a * 230 * 3, 'vor der neueren Abfrage dreiphasig');
    polledAt = r.now;
    await r.tick(1);
    const bound = r.bridge.gridCapBoundW();
    assert.ok(bound != null && bound <= 3000, `nach der Abfrage ${bound} W (evcc meldet weiter eine Phase)`);
  } finally { await r.close(); }
});

function multi({ limitW, devs, preset = 'storage_first', batteryWantW = null }) {
  const clock = { t: 1_700_000_000_000 };
  const cfg = {
    gridPositiveMeans: 'feed_in', wallbox: { type: 'goe', goe: { url: '' } },
    optimizer: { evMaxChargeW: 11_000, maxChargeW: 6000 },
    paragraph14a: { allocation: 'priority', priorityPreset: preset, demandFirst: true, usePvSurplus: false },
  };
  const state = { ctrl: { eebusConsumptionLimitW: limitW }, meter: { ok: true, updatedAt: clock.t, grid_total_w: 0 }, victron: { batteryPowerW: 0 } };
  if (batteryWantW != null) state.ctrl.p14aBatteryWantW = { w: batteryWantW, at: clock.t };
  const ctx = {
    state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: () => {} },
    chargerStatus: { fresh: () => null, raw: () => null },
    eebus: {
      consumptionDevices: () => devs.map((d) => ({ ...d })),
      lostConsumptionDevices: () => [], controlIssues: () => [], applyConsumptionShares: () => {},
    },
  };
  const p14a = createParagraph14aService(ctx, { now: () => clock.t, setInterval: () => 0, clearInterval: () => {} });
  const step = () => { clock.t += 5_000; state.meter.updatedAt = clock.t; if (state.ctrl.p14aBatteryWantW) state.ctrl.p14aBatteryWantW.at = clock.t; p14a.update(); };
  return { p14a, state, step };
}

test('G: auch ohne Wallbox — der Speicher bekommt den Teil der Wärmepumpe erst, wenn sie gesunken ist', () => {
  const wp = { id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: 8000 };
  const m = multi({ limitW: 8000, devs: [wp], batteryWantW: 0 });
  m.p14a.update();
  assert.equal(m.state.p14a.shares.wp, 8000, JSON.stringify(m.state.p14a.shares));
  // Speicher will jetzt aus dem Netz laden und geht vor: die Wärmepumpe bekommt weniger.
  m.state.ctrl.p14aBatteryWantW = { w: 6000, at: 0 };
  m.step();
  const sh = m.state.p14a.shares;
  assert.ok((sh.wp ?? 0) < 8000, JSON.stringify(sh));
  assert.ok((sh.speicher ?? 0) + Math.max(sh.wp ?? 0, wp.powerW) <= 8000, `Speicher ${sh.speicher} + Wärmepumpe ${wp.powerW} (Anteil ${sh.wp})`);
  wp.powerW = sh.wp;
  for (let i = 0; i < 7; i++) m.step();
  assert.ok((m.state.p14a.shares.speicher ?? 0) >= 5000, JSON.stringify(m.state.p14a.shares));
});

test('G: schwankende Messung um die Toleranz lässt den Anteil der Wallbox nicht flattern', () => {
  const wp = { w: 9000 };
  const car = { on: false };
  const s = service({ wp, car });
  s.p14a.update();
  car.on = true;
  s.step();
  const seen = [];
  for (let i = 0; i < 20; i++) {
    wp.w = (s.state.p14a.shares.wp ?? 0) + (i % 2 ? 400 : 0);
    s.step();
    seen.push(s.state.p14a.shares.wallbox);
  }
  const changes = seen.filter((w, i) => i > 0 && w !== seen[i - 1]).length;
  assert.ok(changes <= 2, `Wallbox-Anteil ${seen.join(' ')}`);
});
