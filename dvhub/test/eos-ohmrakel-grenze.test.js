// test/eos-ohmrakel-grenze.test.js -- Plan über der Netzgrenze: Was hält sie?
//
// OHMRAKEL42 plant über die Netzbezugsgrenze, wenn das Auto sein Ziel sonst
// verfehlt (Strafe statt Grenze, FUNKTIONEN 29.11.2026). Fall: Haus 22 kW, Auto
// 11 kW, Ziel 28 kW, geplant 33 kW. Echt sind Victron-Profil,
// Schedule-Evaluator, Wächter, Peak Shaving, Brücke, evcc-Adapter und die
// Regeln aus dem Plan. Simuliert sind Zähler, Akku und evcc (Abfrage alle 15 s wie ab Werk):
// Der Akku lädt oder entlädt, um den positiven Netz-Sollwert zu halten,
// höchstens 24 kW, Entladen nur mit Ladestand über der Untergrenze.
// Kein Gerätetest. V1 (29.11.2026) kürzt nur den Plan, an der Steuerung ist
// nichts geändert. Die Zahlen zeigen jeweils vorher und nachher.
import test from 'node:test';
import assert from 'node:assert/strict';
import { loadVictronConfig, makeTelemetryState, makeEvaluator } from './helpers/peak-shaving-harness.js';
import { createGridConnectionGuard, wallboxGridCapW, eosGridImportLimitW, EOS_GRID_IMPORT_OFF_W } from '../services/grid-connection/index.js';
import { eosPeakShavingTargetW } from '../services/peak-shaving/index.js';
import { buildScheduleRules } from '../services/optimizer/schedule-builder.js';
import { limitOhmSlot } from '../services/optimizer/eos-ohmrakel.js';
import { createEosEvccBridge, evChargeRates } from '../services/optimizer/eos-evcc-bridge.js';
import { createEvccAdapter } from '../services/wallbox/adapters.js';

const settle = async () => { for (let i = 0; i < 30; i += 1) await new Promise((r) => setImmediate(r)); };
const AC_W = 24_000;

function plant({ gridConnection = null, peakShaving = null, soc = 5, houseW = 22_000, evccOnline = true, evccControl = true, kind = 'hold', evccPollS = 15, v1 = true, chargeW = 0, p14a = null, jumpW = 0, jumpAtS = 120 }) {
  const cfg = loadVictronConfig({
    updateChannel: 'dev', // Peak Shaving ist Beta
    ...(gridConnection ? { gridConnection } : {}), ...(peakShaving ? { peakShaving } : {}),
    evcc: { url: 'http://192.0.2.30:7070' },
    optimizer: {
      enabled: true, allowGridCharge: true, allowGridDischarge: true, eosGridHoldEnabled: true, gridStorageOnly: true,
      eosOptimizeEv: true, evEvccControl: evccControl, evEvccLoadpoint: 1, evMaxChargeW: 11_040, evMinCurrentA: 6, evPhases: 3, maxChargeW: 24_000,
    },
  });
  let t = Date.now();
  const state = makeTelemetryState({ soc, loadW: houseW, importW: houseW });
  // Plan von OHM: Haus + Auto (11,04 kW) ohne Rücksicht auf die Grenze. Mit V1
  // kürzt die echte Funktion ihn auf die Grenze, die auch EOS bekommt.
  const plan = { importW: houseW + 11_040 + chargeW, evFactor: 1 };
  const limitW = eosGridImportLimitW(cfg, { peakShavingTargetW: eosPeakShavingTargetW(cfg) });
  const cut = v1 ? limitOhmSlot({
    importWh: plan.importW * 0.25, gridChargeWh: chargeW * 0.25, evFactor: 1, hours: 0.25, limitW,
    ev: { maxW: 11_040, execW: (r) => Math.max(4140, r * 11_040), rates: evChargeRates({ maxChargeW: 11_040, minCurrentA: 6, maxCurrentA: 16, phases: 3 }) },
  }) : null;
  if (cut) { plan.evFactor = cut.evFactor; plan.importW = Math.round(cut.importWh / 0.25); }
  if (p14a) {
    // Wie services/paragraph14a es ablegt (Grenze aktiv, Anteile für Akku und Wallbox).
    state.p14a = { active: true, limitW: 4200, source: 'eebus' };
    Object.assign(state.ctrl, { p14aBatteryGridW: p14a.batteryW, p14aWallboxCapW: p14a.wallboxW });
  }
  let jump = 0;
  const lp = { id: 1, mode: evccControl ? 'off' : 'now', connected: true, charging: false, maxCurrentA: 16, minCurrentA: 6, phasesActive: 3, phasesConfigured: 3, chargePowerW: 0 };
  let polled = { ...lp };
  let polledAt = t;
  const evcc = {
    getStatus: () => (evccOnline ? { url: cfg.evcc.url, lastPolledAt: polledAt, lastError: null, loadpoints: [polled] } : { url: cfg.evcc.url, lastPolledAt: polledAt - 600_000, lastError: 'offline', loadpoints: [polled] }),
    getLoadpoints: () => [polled],
    fetchLoadpointModes: async () => (evccOnline ? { ok: true, modes: { 1: lp.mode } } : { ok: false, error: 'offline' }),
    setMaxCurrent: async (_id, a) => { if (!evccOnline) return { ok: false, error: 'offline' }; lp.maxCurrentA = a; return { ok: true }; },
    setMode: async (_id, m) => { if (!evccOnline) return { ok: false, error: 'offline' }; lp.mode = m; return { ok: true }; },
  };
  const logs = [];
  const ctx = { getCfg: () => cfg, state, pushLog: (event, payload) => logs.push({ event, payload }), evccIntegration: evcc, licenseService: { isProActive: () => true } };
  const guard = createGridConnectionGuard(ctx, { now: () => t });
  const slot0 = Math.floor(t / 900_000) * 900_000;
  const bridge = createEosEvccBridge({
    getCfg: () => cfg,
    getSolution: async () => ({ generatedAt: new Date(t).toISOString(), slotMinutes: 15, rows: Array.from({ length: 8 }, (_, k) => ({ ts_utc: new Date(slot0 + (k - 1) * 900_000).toISOString(), evChargeFactor: plan.evFactor, ...(cut ? { evLimitW: cut.evLimitW } : {}) })) }),
    getCharger: (_c, bc) => createEvccAdapter(evcc, () => bc.loadpoint, () => bc.stopMode),
    getEvccLoadpoints: () => evcc.getLoadpoints(),
    getGridCapW: () => wallboxGridCapW(p14a?.wallboxW ?? null, guard.capW('wallbox')), getDeviceCapW: (id) => guard.capW(id),
    isPaused: () => state.ctrl?.discretionaryWritesPaused === true,
    pushLog: ctx.pushLog, now: () => t,
  });
  ctx.eosEvccBridge = bridge;
  const h = makeEvaluator({ cfg, state, extraCtx: { gridConnection: guard, batteryAssist: guard.batteryAssist, eosEvccBridge: bridge } });
  ctx.applyControlTarget = h.evaluator.applyControlTarget;

  const real = Date.now();
  state.schedule.rules = buildScheduleRules({
    // Wie der Adapter OHM-Slots liefert: Plan-Bezug 33 kW, ohne Schwelle.
    slots: [{ ts: real - 60_000, endTs: real + 840_000, lever: 'gridSetpointW', confidence: 0.7,
      ...(kind === 'hold' ? { planAction: 'eos_grid_hold', powerW: plan.importW, closedLoopHold: true, evPlanned: plan.evFactor > 0 } : { planAction: 'eos_grid_charge', powerW: plan.importW }) }],
    source: 'forecast_optimizer', optimizer: 'eos', getCfg: () => cfg,
  });

  let last = null;
  function physics() {
    const evW = lp.connected && lp.mode === 'now' ? Math.round(lp.maxCurrentA * 230 * 3) : 0;
    lp.chargePowerW = evW;
    lp.charging = evW > 0;
    if (t - polledAt >= evccPollS * 1000) { polled = { ...lp }; polledAt = t; }
    const loadW = houseW + jump + evW;
    const S = Number(state.schedule.lastWrite?.gridSetpointW?.value ?? 0);
    const wish = S > 0 ? S - loadW : -loadW; // > 0 laden, < 0 entladen
    const batteryW = Math.max(soc > 6 ? -AC_W : 0, Math.min(S > 0 ? AC_W : 0, wish));
    const importW = loadW + batteryW;
    const stamp = Date.now();
    Object.assign(state.meter, { ok: true, updatedAt: t, grid_total_w: -importW, grid_l1_w: -importW / 3, grid_l2_w: -importW / 3, grid_l3_w: -importW / 3 });
    Object.assign(state.victron, { gridImportW: importW, selfConsumptionW: loadW, batteryChargeW: Math.max(0, batteryW), batteryDischargeW: Math.max(0, -batteryW) });
    for (const k of Object.keys(state.victron.fieldUpdatedAt || {})) state.victron.fieldUpdatedAt[k] = stamp;
    if (state.schedule.lastWrite?.gridSetpointW) state.schedule.lastWrite.gridSetpointW.at = stamp;
    last = { importW, evW, batteryW, setpointW: S };
    return last;
  }

  /** Läuft `seconds` im 2-s-Takt; Steuerung alle 14 s, Brücke alle 30 s wie im Betrieb. */
  async function run(seconds) {
    const trace = [];
    for (let i = 0; i < seconds / 2; i += 1) {
      if (jumpW && i * 2 === jumpAtS) jump = jumpW; // mehr Hauslast als geplant
      t += 2000;
      physics();
      guard.pollTick();
      if (i % 7 === 0) await h.evaluator.evaluateSchedule();
      if (i % 15 === 0) await bridge.tick();
      await settle();
      trace.push({ s: (i + 1) * 2, ...physics() });
    }
    return trace;
  }
  return { cfg, state, guard, bridge, lp, logs, run, plan, transport: h.transport };
}
const eosLimit = (p) => eosGridImportLimitW(p.cfg, { peakShavingTargetW: eosPeakShavingTargetW(p.cfg) });
/** Sekunden über `limitW`, höchster Bezug und der Stand am Ende. */
const summary = (trace, limitW) => ({
  overS: trace.filter((x) => x.importW > limitW).length * 2,
  lastOverS: trace.filter((x) => x.importW > limitW).at(-1)?.s ?? 0,
  maxW: Math.max(...trace.map((x) => x.importW)), end: trace.at(-1),
});


const PS = { enabled: true, gridImportLimitW: 28_300, marginW: 300 };
// overS = Sekunden über 28 kW (Ziel) bzw. 29 kW (Anschluss), in 4 Minuten.
const FOREVER = 240;
const CASES = {
  'Netzanschluss 29 kW, Halten': { opts: { gridConnection: { limitKw: 29 } }, empty: { before: 14, after: 0 }, full: { before: 0, after: 0 } },
  'Netzanschluss 29 kW, Netzladen': { opts: { gridConnection: { limitKw: 29 }, kind: 'charge' }, empty: { before: 14, after: 0 }, full: { before: 0, after: 0 } },
  // Was EOS nicht steuert, kann ein gekürzter Plan nicht ändern: Der Wächter regelt wie bisher.
  'Netzanschluss 29 kW, EOS steuert das Auto nicht': { opts: { gridConnection: { limitKw: 29 }, evccControl: false }, empty: { before: 14, after: 14 }, full: { before: 0, after: 0 } },
  'Netzanschluss 29 kW, evcc nicht erreichbar, Auto lädt schon': { opts: { gridConnection: { limitKw: 29 }, evccControl: false, evccOnline: false }, empty: { before: FOREVER, after: FOREVER }, full: { before: 0, after: 0 } },
  'nur Peak Shaving, Augenblickswert': { opts: { peakShaving: { ...PS, billing15min: false } }, empty: { before: FOREVER, after: 0 }, full: { before: 0, after: 0 } },
  'nur Peak Shaving, 15-min-Budget': { opts: { peakShaving: PS }, empty: { before: FOREVER, after: 0 }, full: null },
  'keine Grenze eingetragen': { opts: {}, empty: { before: FOREVER, after: FOREVER }, full: { before: FOREVER, after: FOREVER }, settleS: 20 },
};

for (const [name, { opts, settleS = 0, ...want }] of Object.entries(CASES)) {
  for (const [battery, soc] of [['empty', 5], ['full', 60]]) {
    test(`${name}, Akku ${battery === 'empty' ? 'leer' : 'geladen'}: vorher und mit V1`, async () => {
      const got = {};
      for (const [when, v1] of [['before', false], ['after', true]]) {
        const p = plant({ ...opts, soc, v1 });
        const tr = await p.run(FOREVER);
        const r = summary(tr, 28_000);
        got[when] = r.overS;
        // Nichts Gekürztes landet im Akku oder im Verkauf (nur, wo der Plan das Auto steuert).
        assert.ok(tr.every((x) => x.importW >= 0));
        if (v1 && opts.evccControl !== false) assert.ok(tr.every((x) => x.batteryW <= 100), `Akku ${Math.max(...tr.map((x) => x.batteryW))} W`);
        if (process.env.GRENZE_ZEIGEN) {
          console.log(`ZEIGE ${name} | Akku ${battery === 'empty' ? 'leer' : 'voll'} | ${v1 ? 'mit V1' : 'vorher'} | EOS-Grenze ${eosLimit(p) === EOS_GRID_IMPORT_OFF_W ? 'keine' : eosLimit(p)} | Plan ${p.plan.importW} W, Auto ${p.plan.evFactor} | über 28 kW ${r.overS} s, über 29 kW ${summary(tr, 29_000).overS} s, höchstens ${r.maxW} | Ende: Bezug ${r.end.importW}, Auto ${r.end.evW}, Akku ${r.end.batteryW}`);
        }
      }
      if (want[battery] && settleS) {
        assert.equal(got.before, got.after, 'ohne Grenze ändert V1 nichts');
        assert.ok(got.before >= want[battery].before - settleS, `${got.before} s`); // die ersten Sekunden regeln sich ein
      } else if (want[battery]) assert.deepEqual(got, want[battery]);
    });
  }
}

test('§14a und V1 zusammen, Netzladen mit Auto: Akku-Sollwert und Wallbox folgen der strengeren Vorgabe', async () => {
  // Haus 4 kW + Auto 11 kW + Netzladen 17 kW = 32 kW. V1 kürzt das Netzladen auf 28 kW gesamt.
  const base = { gridConnection: { limitKw: 29 }, houseW: 4000, chargeW: 17_000, kind: 'charge' };
  for (const [name, p14a, want] of [
    ['ohne §14a', null, { setpoint: 28_000, evW: 11_040 }],
    ['§14a lockerer', { batteryW: 30_000, wallboxW: 22_000 }, { setpoint: 28_000, evW: 11_040 }],
    ['§14a strenger', { batteryW: 9000, wallboxW: 5000 }, { setpoint: 9000, evW: 4968 }],
    ['§14a: Akku gar nicht, Auto unter Mindeststrom', { batteryW: 0, wallboxW: 3000 }, { setpoint: 0, evW: 0 }],
  ]) {
    const p = plant({ ...base, p14a });
    assert.deepEqual([p.plan.importW, p.plan.evFactor], [28_000, 1], name);
    const tr = await p.run(120);
    const end = tr.at(-1);
    if (process.env.GRENZE_ZEIGEN) console.log(`ZEIGE §14a+V1 ${name} | Sollwert ${end.setpointW}, Bezug ${end.importW}, Auto ${end.evW}, Akku ${end.batteryW}, höchstens ${Math.max(...tr.map((x) => x.importW))} | Log ${p.logs.filter((l) => l.event === 'paragraph14a_grid_charge_capped').length}`);
    assert.ok(Math.abs(end.evW - want.evW) <= 70, `${name}: Auto ${end.evW}`);
    assert.equal(end.setpointW, want.setpoint, name);
    assert.ok(tr.every((x) => x.importW <= 28_000), name);
  }
});

test('Was V1 nicht kann: mehr Hauslast als geplant hält weiter nur der Wächter', async () => {
  const show = (name, tr) => {
    if (process.env.GRENZE_ZEIGEN) console.log(`ZEIGE ${name} | über 28 kW ${summary(tr, 28_000).overS} s, über 29 kW ${summary(tr, 29_000).overS} s, höchstens ${summary(tr, 29_000).maxW} | Ende: Bezug ${tr.at(-1).importW}, Auto ${tr.at(-1).evW}`);
  };
  // Beim Ladestart kennt DVhub die Ladeleistung bis zur nächsten evcc-Abfrage nicht.
  for (const [evccPollS, maxOverS] of [[5, 6], [15, 14], [30, 28]]) {
    const p = plant({ gridConnection: { limitKw: 29 }, jumpW: 4000, jumpAtS: 0, evccPollS });
    const tr = await p.run(FOREVER);
    show(`+4 kW schon beim Ladestart, Netzanschluss, Akku leer, evcc alle ${evccPollS} s`, tr);
    const r = summary(tr, 29_000);
    assert.ok(r.overS > 0 && r.overS <= maxOverS, `${evccPollS} s: ${r.overS} s über dem Anschluss`);
    assert.ok(r.end.importW <= 28_000);
  }
  // Kennt DVhub die Leistung schon, greift der Wächter im selben 2-s-Schritt. Die
  // echte Wallbox braucht zum Herunterregeln länger, das ist hier nicht simuliert.
  const known = await plant({ gridConnection: { limitKw: 29 }, jumpW: 4000 }).run(FOREVER);
  show('+4 kW während der Ladung, Netzanschluss, Akku leer', known);
  assert.ok(known.at(-1).importW <= 28_000);
  // Reines Peak Shaving drosselt die Wallbox nicht (auch nicht mit GENETIC).
  const ps = await plant({ peakShaving: { ...PS, billing15min: false }, jumpW: 4000 }).run(FOREVER);
  show('+4 kW während der Ladung, nur Peak Shaving, Akku leer', ps);
  assert.ok(ps.at(-1).importW > 28_000);
});
