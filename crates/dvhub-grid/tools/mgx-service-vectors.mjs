#!/usr/bin/env node
// Vektoren für den Dienst der zweiten GX (services/multi-gx/index.js `createMultiGx` @84694cce): zufällige (fester
// Samen) Folgen von Takten mit nachgebildetem Modbus-Transport der zweiten GX und nachgebildetem Tor. Je Takt: Config,
// Zustand, Uhren, die Aufrufe (Lesen, Freigabe, Schreiben, Verfügbarkeit, Log) mit Antworten in Reihenfolge und
// `state.multiGx` danach. Vergleich: `crates/dvhub-grid/tests/multi_gx_service_vectors.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/mgx-service-vectors.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/multi-gx-service.json \
//     && gzip -9 -f crates/dvhub-grid/tests/data/multi-gx-service.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => (a.includes(k) ? a[a.indexOf(k) + 1] : undefined);
const dvhub = path.resolve(opt('--dvhub'));
const { createMultiGx } = await import(pathToFileURL(path.join(dvhub, 'services/multi-gx/index.js')).href);
const MC = await import(pathToFileURL(path.join(dvhub, 'services/mono-clock.js')).href);

let seed = 7001;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const chance = (p) => rnd() < p;
const clean = (o) => (o === undefined ? null : JSON.parse(JSON.stringify(o)));
const u16 = (v) => (v < 0 ? v + 0x10000 : v) & 0xffff;

const sessions = [];
for (let s = 0; s < 120; s += 1) {
  let wall = 1_800_000_000_000 + Math.floor(rnd() * 1e6);
  let monoT = 10_000 + Math.floor(rnd() * 1e6);
  const noise = chance(0.4) ? 0.15 : 1;
  const odd = (p) => chance(p * noise);
  const cfg = {
    updateChannel: chance(0.95) ? 'dev' : 'stable',
    gridPositiveMeans: pick(['grid_import', 'feed_in']),
    multiGx: { enabled: chance(0.95), host: pick(['192.0.2.9', '192.0.2.9', ' 192.0.2.10 ', '']), port: pick([undefined, 502, '1502']), unitId: pick([undefined, 100, 0, '']),
      batteryCapacityWh: pick([10000, 5000]), maxChargeW: pick([5000, 3000, -1]), maxDischargeW: pick([5000, 4000]), minSocPct: pick([undefined, 15]),
      rampWPerS: pick([undefined, 300]), deadbandW: pick([undefined, 100]) },
    optimizer: { batteryCapacityWh: pick([undefined, 20000]), maxChargeW: pick([undefined, 8000, 20000]), maxDischargeW: pick([undefined, 8000, 20000]), maxSocPct: pick([undefined, 95]), hardFloorSocPct: pick([undefined, 10]) },
    system: chance(0.5) ? { power: { inverterMaxPowerW: pick([10000, 15000]) } } : undefined,
    writeSafety: chance(0.1) ? { ok: false, reason: pick(['manufacturer_profile_error', undefined, 'setup']), manufacturer: 'victron' } : undefined,
  };
  if (cfg.multiGx.maxChargeW === -1 && chance(0.7)) cfg.multiGx.maxChargeW = 5000;
  const state = { victron: {}, meter: {}, ctrl: {}, multiGxHandoff: null };
  let calls = [];
  let gx2 = { soc: 60, bat: 0, min: 150, ac: [0, 0, 0] };
  let readFail = 0; let writeFail = 0;
  const transport = {
    mbRequest: async (args) => {
      const call = ['read', clean(args)]; calls.push(call);
      if (readFail > 0 && chance(0.7)) { call.push('throw'); throw new Error('Zeitüberschreitung'); }
      let r;
      if (args.address === 843) r = [gx2.soc];
      else if (args.address === 842) r = [u16(gx2.bat)];
      else if (args.address === 2901) r = odd(0.1) ? 'throw' : [gx2.min];
      else if (args.address === 820) r = odd(0.1) ? pick(['throw', [1, 2]]) : gx2.ac.map(u16);
      if (odd(0.03)) r = pick([[], ['x'], null]);
      if (r === 'throw') { call.push('throw'); throw new Error('Ausnahme 2'); }
      call.push(clean(r));
      return r;
    },
  };
  const gate = {
    attachSink: () => {}, setDevicePolicies: () => {},
    setRelease: (dev, st) => { calls.push(['release', dev, st]); },
    submit: async (op) => {
      const res = writeFail > 0 && chance(0.7)
        ? pick([{ error: new Error('Modbus weg') }, { outcome: 'blocked_readonly' }, { outcome: 'blocked_gate', detail: 'x' }])
        : { result: { ok: true } };
      const { device, point, value, source, kind, action, tick, step, legacy } = op;
      let err = null;
      try {
        const { unwrapLegacyWrite } = await import(pathToFileURL(path.join(dvhub, 'services/gate/legacy.js')).href);
        unwrapLegacyWrite(res, op);
      } catch (e) { err = e?.message || String(e); }
      calls.push(['submit', clean({ device, point, value, source, kind, action, tick, step, args: legacy.args[0] }), err]);
      return res;
    },
  };
  const ctx = {
    getCfg: () => cfg, state, pushLog: (e, d, l) => calls.push(['log', e, clean(d ?? null), l ?? null]),
    onMultiGxAvailability: (inc) => calls.push(['avail', inc]),
  };
  const mg = createMultiGx(ctx, { transport, now: () => wall, monoNow: () => monoT, gate });
  const ticks = [];
  for (let k = 0; k < 30; k += 1) {
    const dt = pick([5000, 5000, 5000, 1000, 20000, 60000]);
    monoT += dt; wall += chance(0.04) ? pick([-3_600_000, 3_600_000]) : dt;
    gx2 = { soc: Math.max(0, Math.min(100, gx2.soc + pick([-1, 0, 1]))), bat: pick([-3000, -1200, 0, 800, 2500]), min: pick([100, 150, 200]), ac: [pick([-1000, 0, 400]), pick([0, 300]), pick([0, -200])] };
    readFail = odd(0.15) ? 1 : 0; writeFail = odd(0.15) ? 1 : 0;
    const v = state.victron;
    v.soc = pick([50, 6, 11, 97, null]);
    v.minSocPct = pick([undefined, 10]);
    v.batteryPowerW = odd(0.05) ? pick([null, '']) : pick([-6000, -2000, 0, 1500, 7800]);
    v.gridSetpointW = pick([0, 50, -2000, undefined]);
    v.fieldUpdatedAt = { batteryPowerW: wall - (odd(0.1) ? 40000 : pick([0, 500])) };
    if (chance(0.5)) MC.stampMono(v.fieldUpdatedAt, 'batteryPowerW', { clock: () => monoT, at: monoT - pick([0, 100, 45000]) });
    v.errors = odd(0.03) ? { batteryPowerW: 'x' } : undefined;
    v.freeze = odd(0.03) ? { active: true } : undefined;
    state.meter = odd(0.05) ? { ok: false } : { ok: true, grid_total_w: pick([3000, -2500, 50, 0, 'x']) };
    state.ctrl = { discretionaryWritesPaused: odd(0.08), forcedOff: odd(0.05), negativePriceActive: odd(0.03) };
    state.multiGxHandoff = odd(0.15) ? { phase: pick(['active', 'arming', '']), mainDischargeBlocked: chance(0.5) } : null;
    if (odd(0.04)) cfg.multiGx.enabled = !cfg.multiGx.enabled;
    if (odd(0.03)) cfg.multiGx.deadbandW = pick([undefined, 250]);
    const before = { now: wall, mono: monoT, cfg: clean(cfg), state: clean(state), bpStamp: MC.monoStampOf(v.fieldUpdatedAt, 'batteryPowerW', () => monoT) };
    calls = [];
    let threw = null;
    try { await mg.tick(); } catch (e) { threw = String(e?.message || e); }
    ticks.push({ ...before, calls, threw, after: clean(state.multiGx) });
  }
  sessions.push({ ticks });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(sessions) + '\n');
const reasons = {}; for (const x of sessions) for (const t of x.ticks) reasons[t.after?.reason] = (reasons[t.after?.reason] || 0) + 1;
console.log(`${sessions.length} Folgen, ${sessions.length * 30} Takte`, JSON.stringify(reasons));
