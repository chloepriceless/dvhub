#!/usr/bin/env node
// Vektoren für die EOS-Schwelle (`createEosThresholdAssist`, services/optimizer/eos-threshold-assist.js @84694cce):
// Folgen von Steuertakten mit zufälligen (festem Samen) Regeln und Umgebungen. Je Takt: Regel, Umgebung (Not-Halt,
// Hersteller, Peak-Shaving-Ziel, Status-Antwort, Antwort auf request), jeder Aufruf an die Akku-Hilfe, jedes Log,
// Ergebnis und `state.ctrl.eosThreshold` danach. Vergleich: `crates/dvhub-grid/tests/eos_threshold_vectors.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/et-vectors.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/eos-threshold.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => a[a.indexOf(k) + 1];
const dvhub = path.resolve(opt('--dvhub'));
const { createEosThresholdAssist } = await import(pathToFileURL(path.join(dvhub, 'services/optimizer/eos-threshold-assist.js')).href);

let seed = 20261208;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const T0 = 1_800_000_000_000;

function rule() {
  if (rnd() < 0.05) return pick([null, 'x', 5]);
  const r = { source: 'forecast_optimizer', optimizer: 'eos', closedLoopHold: true, value: 3000, peakShavingThresholdW: 9000 };
  if (rnd() < 0.5) r.id = pick(['r1', 'r2']);
  if (rnd() < 0.1) r.source = 'manual';
  if (rnd() < 0.1) r.optimizer = 'internal';
  if (rnd() < 0.5) r.target = pick([null, 'gridSetpointW', 'gridSetpointW', 'chargeCurrentA']);
  if (rnd() < 0.1) r.closedLoopExport = true;
  if (rnd() < 0.4) r.closedLoopHold = pick([undefined, false]);
  if (rnd() < 0.4) r.value = pick([0, -2000, '1500', undefined]);
  if (rnd() < 0.5) r.peakShavingThresholdW = pick([undefined, null, '', true, 9049.6, '12000', -5, 'abc', 0, 1250, 29150, 1050]);
  if (rnd() < 0.6) r.slotEndTs = pick([T0 - 1000, T0 + 900_000, 'x']);
  return r;
}

function env() {
  return {
    paused: rnd() < 0.15,
    manufacturer: pick(['victron', 'victron', 'victron', 'sungrow', 'deye', undefined]),
    assist: pick(['full', 'full', 'full', 'full', 'none', 'norequest', 'nostatus']),
    ps: pick([null, null, null, null, 9000, 'abc', 'throw', undefined]),
    status: pick([{ gridTargetW: null }, { gridTargetW: 5000 }, { gridTargetW: 9000 }, { gridTargetW: 20000 }, { gridTargetW: '5000' }, null, 'throw']),
    reply: pick([{ ok: true }, { ok: true }, { ok: false, reason: 'battery_not_steerable' }, {}, null, { ok: false }]),
  };
}

const sessions = [];
// Feste Folgen: gehaltene Anforderung, dann Not-Halt / fremder Hersteller / Peak Shaving / Wächter deckt.
const OK = { paused: false, manufacturer: 'victron', assist: 'full', ps: null, status: { gridTargetW: null }, reply: { ok: true } };
const SCRIPTED = [
  [OK, { ...OK, paused: true }, OK],
  [OK, { ...OK, manufacturer: 'deye' }, OK],
  [OK, { ...OK, ps: 9000 }, OK],
  [OK, { ...OK, status: { gridTargetW: 9000 } }, OK],
  [OK, { ...OK, assist: 'norequest' }, OK],
];
for (let s = 0; s < 100 + SCRIPTED.length; s += 1) {
  const script = s >= 100 ? SCRIPTED[s - 100] : null;
  const state = !script && rnd() < 0.1 ? {} : { ctrl: {} };
  let cur = null; let now = T0;
  const calls = [];
  const assistObj = {
    request: (q) => { calls.push(['request', q]); return cur.reply; },
    release: (src) => { calls.push(['release', src]); },
    status: (src) => { calls.push(['status', src]); if (cur.status === 'throw') throw new Error('status kaputt'); return cur.status; },
  };
  const svc = createEosThresholdAssist({
    state,
    getCfg: () => (cur.manufacturer ? { manufacturer: cur.manufacturer } : {}),
    getAssist: () => {
      if (cur.assist === 'none') return null;
      if (cur.assist === 'norequest') return { release: assistObj.release, status: assistObj.status };
      if (cur.assist === 'nostatus') return { request: assistObj.request, release: assistObj.release };
      return assistObj;
    },
    pushLog: (e, d, l) => calls.push(['log', e, d ?? null, l ?? null]),
    now: () => now,
    getPeakShavingTargetW: () => { if (cur.ps === 'throw') throw new Error('ps'); return cur.ps; },
  });
  const ticks = [];
  for (let k = 0; k < (script ? script.length : 6); k += 1) {
    // Meist ändert sich nur ein Teil der Umgebung (damit gehaltene Anforderungen wieder freigegeben werden).
    if (script) cur = { ...script[k] };
    else if (cur && rnd() < 0.6) { const f = env(); const k2 = pick(Object.keys(f)); cur = { ...cur, [k2]: f[k2] }; } else cur = env();
    now += 5000;
    if (state.ctrl) state.ctrl.discretionaryWritesPaused = cur.paused;
    cur.pausedEff = state.ctrl?.discretionaryWritesPaused === true;
    const r = script ? { id: 'fest', source: 'forecast_optimizer', optimizer: 'eos', closedLoopHold: true, peakShavingThresholdW: 9000, slotEndTs: T0 + 900_000 } : rule();
    calls.length = 0;
    let result; let threw = null;
    try { result = svc.tick(r); } catch (e) { threw = String(e?.message || e); }
    ticks.push({ rule: r ?? null, now, env: cur, calls: JSON.parse(JSON.stringify(calls)), result: result ?? null, threw,
      after: JSON.parse(JSON.stringify(state.ctrl?.eosThreshold ?? null)), hasCtrl: Boolean(state.ctrl) });
  }
  sessions.push({ ticks });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(sessions) + '\n');
console.log(`${sessions.length} Folgen, ${sessions.reduce((n, x) => n + x.ticks.length, 0)} Takte`);
