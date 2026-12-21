#!/usr/bin/env node
// Soll für `crates/dvhub-grid/tests/p14a_routes.rs`: Node `createParagraph14aService` @84694cce wie in routes-api.js
// (`update()` + `summary()`), ohne EEBUS/Wallbox-Brücke/MQTT/Akku-Hilfe (so läuft die Rust-Schale, bis die Ports da
// sind), Zähler frisch. Aufruf: node crates/dvhub-grid/tools/p14a-route-probe.mjs <…/dvhub> > tests/data/p14a/want.json
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const dvhub = path.resolve(process.argv[2]);
const { createParagraph14aService } = await import(pathToFileURL(path.join(dvhub, 'services/paragraph14a/index.js')).href);
const T = 1_800_000_000_000;
const base = { gridPositiveMeans: 'grid_import', manufacturer: 'victron',
  optimizer: { eosOptimizeEv: true, evEvccControl: true, evMaxChargeW: 11000, maxChargeW: 10000 }, wallbox: { type: 'evcc' } };
const out = {};
function run(cfg) {
  const state = { ctrl: {}, victron: { batteryPowerW: -1500 }, meter: { ok: true, updatedAt: T - 1000, grid_total_w: 2500 } };
  const logs = [];
  const svc = createParagraph14aService({ state, getCfg: () => cfg, pushLog: (e, d, l) => logs.push([e, d, l ?? null]) },
    { now: () => T, setInterval: () => 0, clearInterval: () => {} });
  svc.update();
  return { summary: JSON.parse(JSON.stringify(svc.summary())), logs, ctrl: state.ctrl };
}
const cfgA = { ...base, paragraph14a: { devices: [{ name: 'WP', kind: 'waermepumpe', powerW: 6000 }, { kind: 'toaster', powerW: 1 }] } };
out.cfgA = cfgA;
out.a = run(cfgA);
const devB = [{ id: 'k1', name: 'Klima', kind: 'klima', powerW: 3000, control: 'ems' }, { name: 'WP2', kind: 'waermepumpe', powerW: 12000, control: 'direct' }];
out.devicesB = devB;
out.b = run({ ...cfgA, paragraph14a: { ...cfgA.paragraph14a, devices: devB } });
const cfgC = { ...base, paragraph14a: { allocation: 'proportional', demandFirst: false, autoDevices: false, relay: { enabled: true, topic: 'box/relay' } } };
out.cfgC = cfgC;
out.c = run(cfgC);
console.log(JSON.stringify(out, null, 1));
