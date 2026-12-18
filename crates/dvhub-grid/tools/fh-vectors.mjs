#!/usr/bin/env node
// Vektoren für die Boden-Übergabe der zweiten GX (services/multi-gx/floor-handoff.js @84694cce): zufällige (fester
// Samen) Folgen aus Takten mit einer nachgebildeten Haupt-GX (Entladegrenze 2704/2720, Ladestand, Zeitstempel mit und
// ohne monotone Erzeuger-Marke), zweiter GX, Not-Halt, Speicher, Transport. Je Takt: Zustand und gültige Marken
// vorher, Aufrufe (Speicher, 2720-Lesen, Schreiben, Log) mit Antworten in Reihenfolge, Ergebnis, `status()`,
// `state.multiGxHandoff` und `schedule.lastWrite` danach. Vergleich: `crates/dvhub-grid/tests/multi_gx_floor_handoff_vectors.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/fh-vectors.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/multi-gx-floor-handoff.json \
//     && gzip -9 -f crates/dvhub-grid/tests/data/multi-gx-floor-handoff.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => (a.includes(k) ? a[a.indexOf(k) + 1] : undefined);
const dvhub = path.resolve(opt('--dvhub'));
const { createFloorHandoff } = await import(pathToFileURL(path.join(dvhub, 'services/multi-gx/floor-handoff.js')).href);
const MC = await import(pathToFileURL(path.join(dvhub, 'services/mono-clock.js')).href);

let seed = Number(opt('--seed') || 31337);
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const chance = (p) => rnd() < p;
const clean = (o) => (o === undefined ? null : JSON.parse(JSON.stringify(o)));
const SESSIONS = Number(opt('--sessions') || 160);
const STEPS = Number(opt('--steps') || 40);

const CONTAINERS = [['victron.fieldUpdatedAt', ['soc', 'maxDischargeW']], ['victron.fieldSourceAt', ['maxDischargeW']], ['schedule.lastWrite.maxDischargeW', ['at']]];
const get = (obj, p) => p.split('.').reduce((o, k) => (o == null ? undefined : o[k]), obj);

const sessions = [];
for (let s = 0; s < SESSIONS; s += 1) {
  let wall = 1_800_000_000_000 + Math.floor(rnd() * 1e6);
  let monoT = 50_000 + Math.floor(rnd() * 1e6);
  const mono = () => monoT;
  const now = () => wall;
  // ruhige Folgen (40 %): selten Störungen, damit die Übergabe auch `active` erreicht
  const noise = chance(0.4) ? 0.1 : 1;
  const odd = (p) => chance(p * noise);
  const mqtt = chance(0.3);
  let transport = mqtt ? 'mqtt' : 'modbus';
  const hasExact = chance(0.9);
  const hasStore = chance(0.9);
  const cfg = {
    updateChannel: chance(0.95) ? 'dev' : 'stable',
    manufacturer: chance(0.95) ? 'victron' : pick(['deye', undefined]),
    multiGx: { enabled: chance(0.97), exportHandoffAtFloor: chance(0.95), minSocPct: chance(0.3) ? 20 : undefined },
    controlWrite: { maxDischargeW: { enabled: chance(0.95) } },
    schedule: { evaluateMs: pick([undefined, 15000, 30000, 2000]), manualOverrideMinSocPct: pick([undefined, 20, null]) },
    optimizer: { hardFloorSocPct: pick([undefined, 5, 10, 99, 97, 98]) },
    victron: chance(0.2) ? { telemetryMaxAgeMs: pick([20000, null]) } : undefined,
  };
  // Haupt-GX: eingestellte Entladegrenze (−1 = unbegrenzt), Ladestand
  let gx = pick([-1, -1, 6000, 8000, 0, 40000]);
  let soc = pick([4, 5, 6, 8, 12, 30, 60, 96, 99]);
  const state = { victron: { soc, maxDischargeW: gx < 0 ? (mqtt ? -1 : 0) : gx, fieldUpdatedAt: { soc: wall, maxDischargeW: wall } }, multiGx: null, ctrl: {}, schedule: {} };
  let calls = [];
  let pendingLoad = pick([null, null, null, { savedMaxDischargeW: 5000 }, { savedMaxDischargeW: -1 }, 'throw', { savedMaxDischargeW: '' }]);
  let exactAnswer = null;
  let nextApply = null;
  let paused = false; let needs = false;
  const store = hasStore ? {
    load: () => { calls.push(['store_load']); if (pendingLoad === 'throw') throw new Error('Datei kaputt'); calls.at(-1).push(clean(pendingLoad)); return pendingLoad; },
    save: (v) => { calls.push(['store_save', clean(v)]); if (chance(0.04)) { calls.at(-1).push('throw'); throw new Error('voll'); } },
    clear: () => { calls.push(['store_clear']); if (chance(0.04)) { calls.at(-1).push('throw'); throw new Error('weg'); } },
  } : null;
  let fh;
  const apply = async (target, value, source) => {
    const gate = fh.isStopRestore(value);
    const call = ['apply', target, value, source, gate];
    calls.push(call);
    let res;
    if (paused && !gate) res = { ok: false, error: 'emergency_stop' };
    else res = nextApply || pick([{ ok: true }, { ok: true }, { ok: true }, { ok: true }, { ok: true, skipped: true }, { ok: false, error: 'modbus_timeout' }, null]);
    if (res?.ok && !res.skipped) {
      state.schedule.lastWrite = state.schedule.lastWrite || {};
      const lw = { value, at: wall };
      if (chance(0.5)) MC.stampMono(lw, 'at', { clock: mono });
      state.schedule.lastWrite.maxDischargeW = lw;
      if (chance(0.9)) gx = value;
    }
    const lw = state.schedule.lastWrite?.maxDischargeW;
    call.push(clean(res), clean(lw ?? null), lw ? MC.monoStampOf(lw, 'at', mono) : null);
    return res;
  };
  const deps = {
    getCfg: () => cfg, state, pushLog: (e, d, l) => calls.push(['log', e, clean(d ?? null), l ?? null]),
    now, monoNow: mono, store, transportType: () => transport,
    batteryNeeded: () => { if (needs === 'throw') throw new Error('x'); return needs; },
    readExactMaxDischargeW: hasExact ? async () => {
      calls.push(['read_exact']);
      const r = exactAnswer ?? pick([{ value: gx }, { value: gx }, { value: gx }, { unsupported: true }, 'throw', null, { value: 'x' }]);
      if (r === 'throw') { calls.at(-1).push('throw'); throw new Error('2720 Zeitüberschreitung'); }
      calls.at(-1).push(clean(r));
      return r;
    } : null,
  };
  const marks = () => {
    const out = [];
    for (const [p, keys] of CONTAINERS) for (const k of keys) { const m = MC.monoStampOf(get(state, p), k, mono); if (m != null) out.push([p, k, m]); }
    return out;
  };
  const steps = [];
  const snap = (kind, extra = {}) => ({ kind, now: wall, mono: monoT, cfg: clean(cfg), transport, hasExact, hasStore, needs, state: clean(state), marks: marks(), mgAge: MC.monoAgeOf(state.multiGx), ...extra });
  {
    const st = snap('create');
    calls = [];
    fh = createFloorHandoff(deps);
    steps.push({ ...st, calls, result: null, status: fh.status(), handoff: clean(state.multiGxHandoff), lastWrite: clean(state.schedule.lastWrite ?? null) });
  }
  let reqStreak = chance(0.7);
  for (let k = 0; k < STEPS; k += 1) {
    const dt = pick([5000, 5000, 5000, 15000, 30000, 1000, 120000, 700000]);
    monoT += dt;
    wall += chance(0.05) ? pick([-3_600_000, 3_600_000]) : dt;
    // Haupt-GX meldet (meist frisch)
    if (!odd(0.15)) {
      const v = state.victron;
      v.maxDischargeW = gx < 0 ? (transport === 'mqtt' ? -1 : 0) : gx;
      v.fieldUpdatedAt = { ...v.fieldUpdatedAt, maxDischargeW: wall - pick([0, 0, 500, 100000]) };
      if (chance(0.5)) MC.stampMono(v.fieldUpdatedAt, 'maxDischargeW', { clock: mono, at: monoT - pick([0, 200, 3000]) });
      if (chance(0.15)) { v.fieldSourceAt = { maxDischargeW: wall - 100 }; if (chance(0.5)) MC.stampMono(v.fieldSourceAt, 'maxDischargeW', { clock: mono, at: monoT - 100 }); } else if (chance(0.3)) delete v.fieldSourceAt;
    }
    if (chance(0.8)) {
      soc = Math.max(0, Math.min(100, soc + pick([-2, -1, 0, 1, 2, 3, 6])));
      state.victron.soc = chance(0.03) ? null : soc;
      state.victron.fieldUpdatedAt = { ...state.victron.fieldUpdatedAt, soc: wall };
      if (chance(0.4)) MC.stampMono(state.victron.fieldUpdatedAt, 'soc', { clock: mono, at: monoT });
    }
    if (chance(0.05)) state.victron.freeze = { active: chance(0.5) }; else if (chance(0.1)) delete state.victron.freeze;
    // zweite GX
    if (chance(0.9)) {
      const mg = { online: !odd(0.08), socPct: odd(0.3) ? pick([40, 11, null]) : 60, minSocPct: pick([undefined, 10, '']), updatedAt: wall - (odd(0.3) ? 20000 : pick([0, 1000])) };
      state.multiGx = chance(0.5) ? MC.markMono(mg, mono) : mg;
      if (odd(0.1)) state.multiGx = null;
    }
    // Lage
    if (paused ? chance(0.3) : odd(0.08)) paused = !paused;
    state.ctrl = { discretionaryWritesPaused: paused, forcedOff: odd(0.04), negativePriceActive: odd(0.03) };
    if (chance(0.04)) state.ctrl._peakShaving = { discharge: { phase: 'lifted' } };
    if (chance(0.05)) state.schedule.manualOverride = { gridSetpointW: { persistent: true } }; else if (chance(0.2)) delete state.schedule.manualOverride;
    if (chance(0.03)) delete state.schedule.lastWrite;
    needs = odd(0.07) ? pick([true, 'throw', 1]) : false;
    if (chance(0.03)) transport = transport === 'mqtt' ? 'modbus' : 'mqtt';
    if (chance(0.03)) cfg.multiGx.exportHandoffAtFloor = !cfg.multiGx.exportHandoffAtFloor;
    exactAnswer = !odd(0.2) ? { value: gx } : null;
    nextApply = !odd(0.2) ? { ok: true } : null;
    if (odd(0.1)) reqStreak = !reqStreak;

    if (reqStreak || chance(0.1)) {
      const req = chance(0.85)
        ? { target: 'gridSetpointW', requested: pick([-3000, -3000, -1500.4, -500]), source: pick(['rule:eos-1', 'rule:x', 'manual_override_persistent', 'api_manual_write', 'manual_override']) }
        : { target: pick(['gridSetpointW', 'chargeCurrentA']), requested: pick([2000, '', null, -3000]), source: pick(['dc_export_mode', 'rule:a', null]), original: pick([undefined, -200, -4000]) };
      if (chance(0.1)) req.original = pick([-200, -4000, undefined]);
      const st = snap('hold', { req: clean(req) });
      calls = [];
      const r = fh.onFloorHold(req);
      steps.push({ ...st, calls, result: r ?? null, status: fh.status(), handoff: clean(state.multiGxHandoff), lastWrite: clean(state.schedule.lastWrite ?? null) });
    }
    const st = snap('maintain');
    calls = [];
    await fh.maintain(apply);
    steps.push({ ...st, calls, result: null, status: fh.status(), handoff: clean(state.multiGxHandoff), lastWrite: clean(state.schedule.lastWrite ?? null) });
  }
  sessions.push({ steps });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(sessions) + '\n');
const phases = {}; const logs = {};
for (const x of sessions) for (const t of x.steps) { phases[t.status.phase] = (phases[t.status.phase] || 0) + 1; for (const c of t.calls) if (c[0] === 'log') logs[c[1]] = (logs[c[1]] || 0) + 1; }
console.log(`${sessions.length} Folgen, ${sessions.reduce((n, x) => n + x.steps.length, 0)} Schritte`, JSON.stringify(phases));
console.log(JSON.stringify(logs));
