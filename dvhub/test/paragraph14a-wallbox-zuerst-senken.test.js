// § 14a: Eine Wallbox, die ihre kleinere Grenze nicht bestätigt hat, darf noch
// mit der alten Grenze laden. Ihr Anteil schrumpft zwar, die übrigen Geräte
// bekommen den frei gewordenen Teil aber erst, wenn die Wallbox die kleinere
// Grenze quittiert hat. Vorher bekamen sie ihn sofort.
import test from 'node:test';
import assert from 'node:assert/strict';

import { createParagraph14aService } from '../services/paragraph14a/index.js';
import { createEosEvccBridge } from '../services/optimizer/eos-evcc-bridge.js';

const VOLT = 230;
const PHASES = 3;
const LIMIT_W = 10_000;

// Direkt angebundene Box (go-e-artig, ohne reine Strom-Obergrenze): DVhub setzt
// die Grenze als Ladebefehl. `dead`: Befehle kommen nicht an, die Box lädt mit
// dem zuletzt angekommenen Strom weiter.
function aufbau({ allocation = 'priority', demandFirst = true } = {}) {
  const clock = { t: 1_700_000_000_000 };
  const cfg = {
    gridPositiveMeans: 'feed_in',
    wallbox: { type: 'goe', goe: { url: 'http://box' } },
    optimizer: { evMaxChargeW: 11_000 },
    paragraph14a: { allocation, demandFirst, usePvSurplus: false },
  };
  const state = { ctrl: { eebusConsumptionLimitW: LIMIT_W }, meter: { ok: true, updatedAt: clock.t, grid_total_w: 0 }, victron: {} };
  const box = { dead: false, appliedA: null, stopped: false, writes: [] };
  const wp = { powerW: 1500 };
  const effectiveBoxW = () => (box.stopped ? 0 : (box.appliedA == null ? 11_000 : box.appliedA * VOLT * PHASES));
  const charger = {
    type: 'goe',
    isConfigured: () => true,
    identity: () => 'goe|url=http://box',
    charge: async (a) => { box.writes.push(`charge ${a}`); if (box.dead) return { ok: false, error: 'timeout' }; box.appliedA = a; box.stopped = false; return { ok: true }; },
    stop: async () => { box.writes.push('stop'); if (box.dead) return { ok: false, error: 'timeout' }; box.stopped = true; return { ok: true }; },
    release: async () => { box.writes.push('release'); if (box.dead) return { ok: false, error: 'timeout' }; box.appliedA = null; box.stopped = false; return { ok: true }; },
    status: async () => (box.dead ? { ok: false } : { ok: true, connected: true, charging: !box.idle, currentA: box.appliedA }),
  };
  const ctx = {
    state,
    getCfg: () => cfg,
    pushLog: () => {},
    mqttHub: { subscribe: () => {} },
    chargerStatus: { fresh: () => (box.dead ? null : { ok: true, connected: true, charging: !box.idle, powerW: box.idle ? 0 : Math.min(7000, effectiveBoxW()) }), raw: () => null },
    eebus: {
      consumptionDevices: () => [{ id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: wp.powerW }],
      lostConsumptionDevices: () => [],
      controlIssues: () => [],
      applyConsumptionShares: () => {},
    },
  };
  const p14a = createParagraph14aService(ctx, { now: () => clock.t, setInterval: () => 0, clearInterval: () => {} });
  const bridge = createEosEvccBridge({
    now: () => clock.t,
    getCfg: () => cfg,
    getSolution: async () => null,
    getCharger: () => charger,
    getGridCapW: () => (Number.isFinite(state.ctrl.p14aWallboxCapW) ? state.ctrl.p14aWallboxCapW : null),
    isProActive: () => true,
    isPaused: () => state.ctrl.discretionaryWritesPaused === true,
    pushLog: () => {},
    loadOwned: () => null, saveOwned: () => {}, loadOverride: () => null, saveOverride: () => {},
  });
  ctx.eosEvccBridge = bridge;
  const takt = async (n = 1) => {
    for (let i = 0; i < n; i++) {
      clock.t += 5_000;
      state.meter.updatedAt = clock.t;
      p14a.update();
      await bridge.tick({ force: true });
    }
  };
  // Was die Geräte höchstens ziehen können: die Box mit dem Strom, der an ihr
  // angekommen ist, die Wärmepumpe mit ihrem Anteil.
  const summe = () => effectiveBoxW() + (state.p14a.shares.wp ?? 0);
  return { clock, state, box, wp, p14a, bridge, takt, summe, effectiveBoxW };
}

for (const allocation of ['priority', 'proportional']) {
  for (const demandFirst of [true, false]) {
    // Ohne „Bedarf zuerst“ sinkt der Anteil der Box hier nicht: Schutztest (war auch vorher grün).
    test(`§14a: Box nicht erreichbar, Bedarf der WP steigt (${allocation}, Bedarf zuerst ${demandFirst})${demandFirst ? '' : ' [Schutztest]'} → nie über der Vorgabe`, async () => {
      const a = aufbau({ allocation, demandFirst });
      await a.takt(5);
      assert.ok(a.summe() <= LIMIT_W, `vorher ${a.summe()} W`);
      a.box.dead = true;
      await a.takt(5);
      a.clock.t += 120_000;
      a.wp.powerW = 9000;
      for (let i = 0; i < 6; i++) {
        await a.takt(1);
        assert.ok(a.summe() <= LIMIT_W, `Box ${a.effectiveBoxW()} W + WP ${a.state.p14a.shares.wp} W = ${a.summe()} W über ${LIMIT_W} W`);
      }
    });
  }
}

test('§14a: Box wieder erreichbar → sie wird zuerst gesenkt, dann bekommt die WP den Rest', async () => {
  const a = aufbau();
  await a.takt(5);
  const vorherBox = a.state.p14a.shares.wallbox;
  a.box.dead = true;
  await a.takt(5);
  a.clock.t += 120_000;
  a.wp.powerW = 9000;
  await a.takt(3);
  const wpGehalten = a.state.p14a.shares.wp;
  assert.ok(a.state.p14a.shares.wallbox < vorherBox, 'der kleinere Anteil der Box geht weiter raus');
  assert.ok(wpGehalten <= LIMIT_W - a.effectiveBoxW(), 'WP nur bis zum Rest neben der alten Box-Grenze');
  a.box.dead = false;
  await a.takt(3);
  assert.ok(a.effectiveBoxW() <= a.state.p14a.shares.wallbox, 'Box hat die kleinere Grenze');
  assert.ok(a.state.p14a.shares.wp > wpGehalten, `WP bekommt den frei gewordenen Teil (${wpGehalten} → ${a.state.p14a.shares.wp})`);
  assert.ok(a.summe() <= LIMIT_W);
});

test('§14a: Box seit dem Start nie erreicht → ihre volle Leistung bleibt belegt', async () => {
  const a = aufbau();
  a.box.dead = true;
  await a.takt(3);
  assert.equal(a.effectiveBoxW(), 11_000, 'ohne angekommene Grenze lädt die Box frei');
  assert.ok(a.summe() <= Math.max(LIMIT_W, a.effectiveBoxW()), `Summe ${a.summe()} W`);
  assert.equal(a.state.p14a.shares.wp ?? 0, 0, 'neben 11 kW freier Box bleibt von 10 kW nichts');
  assert.equal(a.state.p14a.wallboxHoldW, 11_000, 'Anzeige: belegt bis zur Bestätigung');
});

test('§14a: Wallbox-Steuerung meldet die bestätigte Obergrenze (angefragter Strom)', async () => {
  const st = { cap: 7300, ok: true, paused: false };
  let clock = 1_700_000_000_000;
  const charger = {
    type: 'goe', isConfigured: () => true, identity: () => 'goe|url=http://box',
    charge: async () => (st.ok ? { ok: true } : { ok: false, error: 'timeout' }),
    stop: async () => (st.ok ? { ok: true } : { ok: false, error: 'timeout' }),
    release: async () => (st.ok ? { ok: true } : { ok: false, error: 'timeout' }),
    status: async () => ({ ok: st.ok }),
  };
  const b = createEosEvccBridge({
    now: () => clock, getCfg: () => ({ wallbox: { type: 'goe', goe: { url: 'http://box' } }, optimizer: { evMaxChargeW: 11_000 } }),
    getSolution: async () => null, getCharger: () => charger, getGridCapW: () => st.cap,
    isProActive: () => true, isPaused: () => st.paused, pushLog: () => {},
    loadOwned: () => null, saveOwned: () => {}, loadOverride: () => null, saveOverride: () => {},
  });
  assert.equal(b.gridCapBoundW(), null, 'vor dem ersten Befehl: nicht nachgewiesen');
  await b.tick({ force: true });
  assert.equal(Math.round(b.gridCapBoundW()), 7245, '7,3 kW → 10,5 A quittiert');
  st.cap = 5000; st.ok = false; clock += 61_000;
  await b.tick({ force: true });
  assert.equal(Math.round(b.gridCapBoundW()), 7245, 'kleinere Grenze nicht quittiert: höchstens die alte');
  st.ok = true; clock += 61_000;
  await b.tick({ force: true });
  assert.equal(Math.round(b.gridCapBoundW()), 4968, 'quittiert: 7,2 A');
  st.cap = 1000; clock += 61_000;
  await b.tick({ force: true });
  assert.equal(b.gridCapBoundW(), 0, 'unter dem Mindeststrom gestoppt: 0 W');
  st.paused = true;
  await b.emergencyStop();
  assert.equal(b.gridCapBoundW(), null, 'Not-Halt nimmt DVhubs Grenze zurück: frei');
});

// ── Gegenprüfung: Wechsel der Box, „Laden stoppen“, Freigabe, Hysterese ──

function bruecke({ cfg, charger, cap }) {
  let clock = 1_700_000_000_000;
  const st = { cap, paused: false };
  const b = createEosEvccBridge({
    now: () => clock, getCfg: () => cfg,
    getSolution: async () => null, getCharger: (c, bc) => charger(bc), getGridCapW: () => st.cap,
    isProActive: () => true, isPaused: () => st.paused, pushLog: () => {},
    loadOwned: () => null, saveOwned: () => {}, loadOverride: () => null, saveOverride: () => {},
  });
  return { b, st, step: () => { clock += 5000; } };
}
const box = (ok = { v: true }, writes = []) => ({
  type: 'goe', isConfigured: () => true, identity: () => 'x',
  charge: async (a) => { writes.push(`charge ${a}`); return ok.v ? { ok: true } : { ok: false, error: 'timeout' }; },
  stop: async () => { writes.push('stop'); return ok.v ? { ok: true } : { ok: false, error: 'timeout' }; },
  release: async () => { writes.push('release'); return ok.v ? { ok: true } : { ok: false, error: 'timeout' }; },
  status: async () => ({ ok: ok.v, connected: true }),
});

test('§14a: Wechsel auf eine andere Wallbox → deren Grenze ist unbekannt (frei)', async () => {
  const cfg = { wallbox: { type: 'goe', goe: { url: 'http://alt' }, openevse: { url: 'http://neu' } }, optimizer: { evMaxChargeW: 11_000 } };
  const neuOk = { v: false };
  const { b, st, step } = bruecke({ cfg, cap: 1000, charger: (bc) => (bc.charger === 'goe' ? box() : { ...box(neuOk), type: 'openevse' }) });
  await b.tick({ force: true });
  assert.equal(b.gridCapBoundW(), 0, 'alte Box: unter dem Mindeststrom gestoppt');
  cfg.wallbox.type = 'openevse';
  assert.equal(b.gridCapBoundW(), null, 'sofort nach dem Wechsel: keine bestätigte Grenze');
  step();
  await b.tick({ force: true });
  assert.equal(b.gridCapBoundW(), null, 'neue Box nicht erreichbar: bleibt frei');
  neuOk.v = true; step(); st.cap = 5000;
  await b.tick({ force: true });
  assert.equal(Math.round(b.gridCapBoundW()), 4968, 'neue Box quittiert 7,2 A');
});

test('§14a: „Laden stoppen“ an der Box gilt als eingehaltene Grenze', async () => {
  const cfg = { wallbox: { type: 'goe', goe: { url: 'http://box' } }, optimizer: { evMaxChargeW: 11_000 } };
  const { b, step } = bruecke({ cfg, cap: 1000, charger: () => box() });
  await b.setOverride({ kind: 'stop' });
  step();
  await b.tick({ force: true });
  assert.equal(b.gridCapBoundW(), 0, 'gestoppt: 0 W');
  step();
  await b.tick();
  assert.equal(b.gridCapBoundW(), 0, 'auch ohne neuen Befehl (unverändert)');
});

// Schutztest: Unter einer Grenze gibt DVhub die Box nicht frei, sondern setzt
// gleich die Grenze; ohne Grenze gibt es frei, und der Nachweis gilt nicht mehr.
test('§14a: Ende „Sofort laden“ unter einer Grenze → keine Freigabe, Nachweis bleibt; ohne Grenze → frei [Schutztest]', async () => {
  const cfg = { wallbox: { type: 'goe', goe: { url: 'http://box' } }, optimizer: { evMaxChargeW: 11_000 } };
  const writes = [];
  const { b, st, step } = bruecke({ cfg, cap: 5000, charger: () => box({ v: true }, writes) });
  await b.tick({ force: true });
  await b.setOverride({ kind: 'stop' });
  step();
  await b.clearOverride();
  assert.ok(!writes.includes('release'), `Befehle: ${writes.join(', ')}`);
  assert.ok(b.gridCapBoundW() != null && b.gridCapBoundW() <= 5000, `Nachweis ${b.gridCapBoundW()} W`);
  st.cap = null; step();
  await b.tick({ force: true });
  assert.ok(writes.includes('release'), `ohne Grenze freigegeben: ${writes.join(', ')}`);
  assert.equal(b.gridCapBoundW(), null, 'freigegeben: kein Nachweis mehr');
});

// Zufallsläufe nach der Gegenprüfung (zwei Wärmepumpen, Speicher, PV-Überschuss,
// Box quittiert mal, mal nicht; Läufe 1200–1300 enthalten den Hysterese-Fall 1258).
test('§14a: Zufallsläufe — übrige Geräte nie über dem, was neben der Box frei ist', () => {
  const rng = (seed) => { let x = seed >>> 0; return () => { x = (x * 1664525 + 1013904223) >>> 0; return x / 2 ** 32; }; };
  for (let seed = 1200; seed <= 1300; seed++) {
    const r = rng(seed);
    const allocation = r() < 0.5 ? 'priority' : 'proportional';
    const demandFirst = r() < 0.7;
    const usePv = r() < 0.5;
    const withBat = r() < 0.5;
    const t = { now: 1_700_000_000_000 };
    const cfg = {
      gridPositiveMeans: 'feed_in',
      wallbox: { type: 'goe', goe: { url: 'http://box' } },
      optimizer: { evMaxChargeW: 11_000, ...(withBat ? { maxChargeW: 5000 } : {}) },
      paragraph14a: { allocation, demandFirst, usePvSurplus: usePv, batteryAssist: false, priorityPreset: r() < 0.5 ? 'heat_first' : undefined },
    };
    const state = { ctrl: { eebusConsumptionLimitW: 6000 }, meter: { ok: true, updatedAt: t.now, grid_total_w: 0 }, victron: { batteryPowerW: 0 } };
    const dev = { wp: 1500, wp2: 500, box: 7000 };
    let L = null; // Grenze, die an der Box wirklich gilt (null = frei)
    const ctx = {
      state, getCfg: () => cfg, pushLog: () => {}, mqttHub: { subscribe: () => {} },
      chargerStatus: { fresh: () => ({ ok: true, connected: true, charging: true, powerW: dev.box }), raw: () => null },
      eebus: {
        consumptionDevices: () => [
          { id: 'wp', name: 'WP', kind: 'waermepumpe', maxW: 9000, powerW: dev.wp },
          { id: 'wp2', name: 'Klima', kind: 'waermepumpe', maxW: 3000, powerW: dev.wp2 },
        ],
        lostConsumptionDevices: () => [], controlIssues: () => [], applyConsumptionShares: () => {},
      },
      eosEvccBridge: { gridCapBoundW: () => L, tick: () => Promise.resolve() },
    };
    const p = createParagraph14aService(ctx, { now: () => t.now, setInterval: () => 0, clearInterval: () => {} });
    for (let i = 0; i < 200; i++) {
      t.now += 5000; state.meter.updatedAt = t.now;
      if (r() < 0.2) state.ctrl.eebusConsumptionLimitW = [4200, 5000, 6000, 8000, 10000, 15000][Math.floor(r() * 6)];
      if (r() < 0.4) dev.wp = Math.floor(r() * 9000);
      if (r() < 0.3) dev.wp2 = Math.floor(r() * 3000);
      if (r() < 0.4) dev.box = Math.floor(r() * 11000);
      if (withBat && r() < 0.3) state.victron.batteryPowerW = Math.floor(r() * 5000);
      state.meter.grid_total_w = usePv ? Math.floor((r() - 0.6) * 8000) : 0;
      p.update();
      const sum = p.summary();
      if (sum.budgetW == null) continue;
      const others = Object.entries(sum.shares).filter(([k]) => k !== 'wallbox').reduce((a, [, w]) => a + (w || 0), 0);
      const boxNow = Math.min(11_000, L == null ? 11_000 : L);
      assert.ok(others <= Math.max(0, sum.budgetW - boxNow),
        `Lauf ${seed}/${i}: übrige ${others} W, Budget ${sum.budgetW} W, Box noch bis ${boxNow} W`);
      // Box quittiert mit Wahrscheinlichkeit 0,5; eine größere Grenze gilt sofort.
      const cap = state.ctrl.p14aWallboxCapW;
      if (cap == null) L = null;
      else if (L == null) { if (r() < 0.5) L = cap; }
      else if (cap >= L) L = cap;
      else if (r() < 0.5) L = cap;
    }
  }
});

// Schutztest: Eine Box ohne Ladung bekommt die Grenze trotzdem gesetzt und
// quittiert sie — ihr Anteil ist nachgewiesen, die übrigen Geräte bekommen
// ihren Teil (kein Dauer-Rückhalt der vollen Leistung, solange kein Auto lädt).
test('§14a: Box lädt nicht → kein Rückhalt der vollen Leistung, die Wärmepumpe bekommt ihren Anteil [Schutztest]', async () => {
  const r = aufbau({ allocation: 'priority', demandFirst: true });
  r.box.idle = true;
  r.wp.powerW = 4_000;
  await r.takt(3);
  const s = r.p14a.summary();
  assert.ok(s.wallboxHoldW == null || s.wallboxHoldW <= (r.state.p14a.shares.wallbox ?? 0), `Rückhalt ${s.wallboxHoldW} W bei Anteil ${r.state.p14a.shares.wallbox}`);
  assert.ok((r.state.p14a.shares.wp ?? 0) > 0, `WP-Anteil ${r.state.p14a.shares.wp}`);
});
