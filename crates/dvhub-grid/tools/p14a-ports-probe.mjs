#!/usr/bin/env node
// Soll für `crates/dvhub-grid/tests/p14a_ports.rs`: Node `createParagraph14aService` @84694cce mit allen Nachbarn
// (ctx.eebus, ctx.eosEvccBridge, ctx.evccIntegration, ctx.mqttHub, state.ctrl), wie sie die Rust-Schale über die Ports
// aus WUNSCH-P04-3 bekommt (EebusPort, WallboxPort, MqttHubPort, CtrlView). Ablauf: update(), Relais meldet „1“,
// Mikrotasks abwarten (Brücken-Takt, limitsChanged wirft), summary().
//   node crates/dvhub-grid/tools/p14a-ports-probe.mjs <…/dvhub> > crates/dvhub-grid/tests/data/p14a/ports.json
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const dvhub = path.resolve(process.argv[2]);
const { createParagraph14aService } = await import(pathToFileURL(path.join(dvhub, 'services/paragraph14a/index.js')).href);
const T = 1_800_000_000_000;
const cfg = { gridPositiveMeans: 'grid_import', manufacturer: 'victron',
  optimizer: { eosOptimizeEv: true, evEvccControl: true, evMaxChargeW: 11000, maxChargeW: 10000 }, wallbox: { type: 'evcc' },
  paragraph14a: { allocation: 'proportional', demandFirst: false, autoDevices: true, relay: { enabled: true, topic: 'box/relay' } } };
const devices = [{ id: 'eebus-1', ski: 'abc', name: 'WP EEBUS', kind: 'waermepumpe', maxW: 9000, powerW: 4000, startW: null, available: true, failsafeW: 4200 }];
const lost = [{ id: 'eebus-2', ski: 'def', name: 'Klima', kind: 'klima', maxW: 3000, powerW: null, failsafeW: 1000 }];
const issues = [{ id: 'eebus-2', text: 'nicht erreichbar' }];
const evcc = { lastPolledAt: T - 1000, lastError: null, loadpoints: [{ connected: true, chargePowerW: 3000 }] };
const ctrl = { eebusConsumptionLimitW: 8000, eebusConsumptionLimitUntil: T + 600000, p14aBatteryWantW: { w: 2000, at: T - 500 } };
const calls = [];
let handler = null;
const state = { ctrl: { ...ctrl }, victron: { batteryPowerW: -1500 }, meter: { ok: true, updatedAt: T - 1000, grid_total_w: 2500 } };
const logs = [];
const ctx = {
  state, getCfg: () => cfg, pushLog: (e, d, l) => logs.push([e, d ?? null, l ?? null]),
  eebus: { consumptionDevices: () => devices, lostConsumptionDevices: () => lost,
    applyConsumptionShares: (s, u, ub) => calls.push(['apply', s, u, ub]), controlIssues: () => issues, gridLimitKnown: () => true },
  eosEvccBridge: { gridCapBoundW: () => 4200, chargerSteerable: () => true,
    tick: async () => { calls.push(['tick']); }, limitsChanged: async () => { calls.push(['limits']); throw new Error('Box weg'); } },
  evccIntegration: { getStatus: () => evcc },
  // Wie in der Rust-Schale: der Netzanschluss-Wächter (P04) ist immer da; Victron nimmt die Deckung an.
  batteryAssist: { request: (q) => { calls.push(['assist', q.coverW]); return { ok: true, kind: 'victron', acceptedW: q.coverW }; } },
  gridConnection: { eebusCaps: () => null },
  mqttHub: { subscribe: (topic, h) => { calls.push(['subscribe', topic]); handler = h; } },
};
const svc = createParagraph14aService(ctx, { now: () => T, setInterval: () => 0, clearInterval: () => {} });
svc.update();
await new Promise((r) => setImmediate(r));
handler?.('box/relay', Buffer.from('1'));
await new Promise((r) => setImmediate(r));
await new Promise((r) => setImmediate(r));
const out = { T, cfg, devices, lost, issues, evcc, ctrl, summary: JSON.parse(JSON.stringify(svc.summary())), logs, calls: JSON.parse(JSON.stringify(calls)),
  out: { p14aBatteryGridW: state.ctrl.p14aBatteryGridW ?? null, p14aWallboxCapW: state.ctrl.p14aWallboxCapW ?? null } };
console.log(JSON.stringify(out, null, 1));
