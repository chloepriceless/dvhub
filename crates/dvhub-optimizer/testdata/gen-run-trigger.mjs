// Golden-Fälle für den Lauf-Auslöser (eos-run-trigger.js, Node 84694cce), deterministisch.
//   node gen-run-trigger.mjs <node-ref> <out.jsonl> [anzahl]
// Zeilen: {fn, args, result} für die reinen Bausteine, {case: {...}} für Abläufe. Ein Ablauf spielt Schritte
// (start/stop/trigger/kick/fire/advance/setActive) gegen createEosRunTrigger mit eingespielter Uhr und Zeitgebern;
// jede Abhängigkeit liefert die nächste vorbereitete Antwort aus ihrer Liste. Aufgezeichnet wird die Spur aller
// Aufrufe und Protokolle, je Schritt die Zeitgeber (gesetzt/gelöscht, eigene Liste: Node setzt den nächsten Takt
// zwischen synchronem und asynchronem Teil des Laufs) und der eosRun-Stand; Rust spielt dieselben Schritte.
import fs from 'node:fs';

const [ref, out, nArg] = process.argv.slice(2);
const m = await import(`${ref}/dvhub/services/optimizer/eos-run-trigger.js`);
const N = Number(nArg || 150);
let seed = 4242;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));
const enc = (_k, v) => (typeof v === 'number' && !Number.isFinite(v) ? { $num: String(v) } : v);
const lines = [];
const rec = (fn, args, result) => lines.push(JSON.stringify({ fn, args, result }, enc));

const NOW0 = Date.UTC(2026, 11, 9, 9, 7, 13, 250);

// --- reine Bausteine
const errs = ['Missing or invalid PV within the control horizon', 'configure an INVERTER first', 'no_solution: missing price',
  'no_solution', 'no_solution within the control horizon', 'ECONNREFUSED Configure an inverter', 'request timed out',
  'timeout', 'HTTP 500', '', 'no_solution: no pv', 'no_solution provider gone', 'Missing PV', 'econnreset no_solution missing',
  'time out', 'timedout', 'Configure an inverter (request timed out)', 'no_solution missing pv: time  out', 'Configure an inverter: timeouts', 'Missing or invalid PV within the control horizon (timeout)', 'no solution', null, 42];
for (const e of errs) rec('isRecoverableDataGap', [e], m.isRecoverableDataGap(e));
for (const c of [undefined, null, {}, { optimizer: {} }, { optimizer: { eosStartAfterPreviousRun: true } }, { optimizer: { eosStartAfterPreviousRun: 'true' } }]) {
  rec('dvhubTriggersEosRuns', [c ?? null], m.dvhubTriggersEosRuns(c));
}
for (let i = 0; i < 80; i += 1) {
  const s = NOW0 + int(-3, 3) * 60_000;
  const c = rnd() < 0.1 ? pick([null, undefined]) : {
    mode: pick(['auto', 'fixed']), reason: pick(['x', null]), runStartedAt: s, runDoneAt: s + int(0, 600) * 1000, at: s,
    ...(rnd() < 0.5 ? { estimatedFrom: s + 3_600_000 } : {}),
  };
  const g = rnd() < 0.1 ? pick([NaN, Infinity, null]) : s + int(-200, 900) * 1000;
  rec('planControlFor', [c ?? null, g], m.planControlFor(c, g));
}
for (let i = 0; i < 40; i += 1) {
  const now = NOW0 + int(-5_000_000, 5_000_000);
  const iv = pick([60_000, 900_000, 3_600_000, 1_800_000, 7_000]);
  rec('nextBoundaryMs', [now, iv], m.nextBoundaryMs(now, iv));
}
for (let i = 0; i < 160; i += 1) {
  const P = pick([4, 8, 12, 0, -1, 'x', 6.7]);
  const Pn = Number(P) > 0 ? Math.trunc(Number(P)) : 4;
  const L = pick([Pn, Pn + 1, 2 * Pn, 2 * Pn + 3, 3 * Pn, Pn - 1, 0, 3 * Pn - 1]);
  const genes = Array.from({ length: Math.max(0, L) }, () => (rnd() < 0.02 ? NaN : Math.round(rnd() * 100) / 10));
  const slotMs = pick([900_000, 3_600_000, 0]);
  const geneStartMs = rnd() < 0.05 ? NaN : NOW0 - int(-1, 10) * (slotMs || 900_000);
  const args = {
    genes: rnd() < 0.05 ? 'nope' : genes, geneStartMs, previousSlots: P, currentSlots: pick([Pn, Pn + 2, Pn - 1, 1, 0, 'y']),
    slotMs, runStartMs: rnd() < 0.05 ? NaN : NOW0,
  };
  rec('alignStartSolution', [args], m.alignStartSolution(args));
}

// --- Abläufe
async function scenario(id) {
  let now = NOW0 + int(0, 900) * 1000;
  const start0 = now;
  const cfg = {
    intervalSec: pick([900, 900, 3600, 60, 30, 0, 'x', 1800]),
    slotSec: pick([900, 900, 3600, 0]),
    horizon: pick([24, 24, 12.5, null, 0, 'x', 48, 6]),
    control: pick([null, { mode: 'auto', reason: 'deadline', estimatedFrom: start0 + 7_200_000 }, { mode: 'fixed' }, 'throw']),
    hasPrepare: rnd() < 0.8, hasVerifyBefore: rnd() < 0.7, hasVerifyAfter: rnd() < 0.8, hasRecover: rnd() < 0.8,
    recoverTriggers: rnd() < 0.5,
    active: rnd() < 0.9,
  };
  const genes = (n) => Array.from({ length: n }, () => Math.round(rnd() * 40) / 10);
  const slotsOf = () => {
    const s = Number(cfg.slotSec); const h = Number(cfg.horizon);
    return s > 0 && h > 0 ? Math.round((h * 3600) / s) : 4;
  };
  const q = { prepare: [], verifyBefore: [], soc: [], post: [], verifyAfter: [], onSolution: [], eosStatus: [] };
  for (let i = 0; i < 12; i += 1) {
    q.prepare.push(rnd() < 0.5 ? { ret: { ok: true, pushed: true } } : pick([{ ret: { ok: true, pushed: true } }, { ret: { ok: true, pushed: false } }, { ret: { ok: false, error: 'Lauf ohne sichere Preisgrundlage: x' } },
      { ret: { ok: false } }, { throw: 'push kaputt' }, { ret: null }, { ret: { ok: true, pushed: true } }]));
    q.verifyBefore.push(rnd() < 0.5 ? { ret: { ok: true, applies: true, token: { rev: i } } } : pick([{ ret: { ok: true, applies: true, token: { rev: i } } }, { ret: { ok: true, applies: false } }, { ret: { ok: false, applies: true, error: 'OHMRAKEL42: kein Lauf' } },
      { ret: { ok: false } }, { ret: null }, { throw: 'readBack kaputt' }, { ret: { ok: true, applies: true, token: { rev: i } } }]));
    q.soc.push(rnd() < 0.5 ? { ret: { soc: { battery1: 41 } } } : pick([{ ret: { soc: { battery1: 55 } } }, { ret: { soc: { battery1: 55, ev1: 30 } } }, { ret: { soc: {} } }, { ret: { skipped: 'no live battery soc in state' } },
      { ret: { error: 'could not read measurement keys: x' } }, { ret: null }, { throw: 'soc kaputt' }, { ret: { soc: { battery1: 12 } } }]));
    const sol = () => {
      const r = rnd();
      const n = slotsOf();
      if (r < 0.4) return { start_solution: genes(pick([n, 2 * n, 2 * n + 4, 3 * n, n + 2, 5])), start_solution_datetime: new Date(now + int(-2, 2) * 900_000).toISOString() };
      if (r < 0.5) return { start_solution: genes(n), start_solution_datetime: 'kaputt' };
      if (r < 0.6) return { other: 1 };
      return { start_solution: null, start_solution_datetime: null };
    };
    const kind = rnd();
    let post;
    if (kind < 0.6) post = { ret: { ok: true, data: sol() } };
    else if (kind < 0.85) post = { ret: { ok: false, error: pick(['Missing or invalid PV within the control horizon', 'HTTP 500', 'no_solution: missing price', 'Configure an inverter', 'timeout']) } };
    else if (kind < 0.9) post = { ret: { ok: true, data: null } };
    else if (kind < 0.95) post = { ret: null };
    else post = { throw: 'post kaputt' };
    post.advanceMs = pick([0, 1234, 45_678, 200_000, 3_000]);
    if (rnd() < 0.25) post.nested = [pick([{ op: 'kick', reason: 'replan:ev' }, { op: 'kick', reason: 'no_plan' }, { op: 'trigger', reason: 'x' }])];
    q.post.push(post);
    q.verifyAfter.push(pick([{ ret: { ok: true } }, { ret: { ok: false, error: 'OHMRAKEL42: Plan nicht übernommen: x' } }, { ret: { ok: false } }, { ret: null }, { throw: 'nativ kaputt' }, { ret: { ok: true } }]));
    q.onSolution.push(pick([{ ret: null }, { ret: null }, { throw: 'monitor kaputt' }]));
    q.eosStatus.push(rnd() < 0.15 ? { ret: { status: 'busy' } } : pick([{ ret: { status: 'idle' } }, { ret: null }]));
  }
  if (id.endsWith('7')) {
    for (const k of ['prepare', 'verifyBefore', 'soc', 'verifyAfter', 'onSolution', 'eosStatus']) q[k] = [];
    q.post = q.post.map((p, i) => ({ ret: { ok: true, data: { start_solution: genes(4), start_solution_datetime: new Date(now).toISOString() } }, advanceMs: 1000 * (i + 1) }));
    cfg.active = true;
  }
  const queues = JSON.parse(JSON.stringify(q));
  const ops = [];
  if (rnd() < 0.85) ops.push({ op: 'start' });
  const nOps = int(4, 14);
  if (id.endsWith('7')) for (let i = 0; i < 11; i += 1) { ops.push({ op: 'trigger', reason: 'manual' }); ops.push({ op: 'advance', ms: 600_000 }); }
  for (let i = 0; i < nOps; i += 1) {
    const r = rnd();
    if (r < 0.3) ops.push({ op: 'fire' });
    else if (r < 0.45) ops.push({ op: 'trigger', reason: pick(['boundary', 'no_plan', 'manual']) });
    else if (r < 0.65) ops.push({ op: 'kick', reason: pick(['replan:soc_drift', 'replan:ev', 'no_plan', 'replan:']) });
    else if (r < 0.85) ops.push({ op: 'advance', ms: pick([10_000, 60_000, 119_999, 120_000, 300_000, 3_600_001]) });
    else if (r < 0.92) ops.push({ op: 'setActive', v: rnd() < 0.6 });
    else if (r < 0.95) ops.push({ op: 'stop' });
    else ops.push({ op: 'start' });
  }

  // Abspielen
  const trace = [];
  const T = (x) => trace.push(JSON.parse(JSON.stringify(x, enc)));
  const timers = new Map();
  let tm = [];
  let timerSeq = 0;
  let active = cfg.active;
  const state = { optimizer: {} };
  const take = (name) => q[name].shift() ?? null;
  const deliver = async (name, out, def) => {
    const o = out ?? def;
    if (o && o.throw) throw new Error(o.throw);
    return o ? o.ret : undefined;
  };
  let trig;
  const followUps = [];
  const deps = {
    isActive: () => active,
    getIntervalSec: () => cfg.intervalSec,
    getSlotSec: () => cfg.slotSec,
    getHorizonHours: () => cfg.horizon,
    getControlInfo: () => { if (cfg.control === 'throw') throw new Error('x'); return cfg.control; },
    collectSoc: async () => { T({ call: 'soc' }); return deliver('soc', take('soc'), { ret: { soc: { battery1: 50 } } }); },
    postOptimize: async (body, timeoutMs) => {
      T({ call: 'post', body, timeoutMs });
      const o = take('post') ?? { ret: { ok: true, data: {} } };
      now += o.advanceMs || 0;
      for (const n of o.nested || []) T({ nested: n, res: await trig[n.op](n.reason) });
      return deliver('post', o, null);
    },
    onSolution: async () => { T({ call: 'onSolution' }); return deliver('onSolution', take('onSolution'), { ret: null }); },
    eosStatus: () => { const o = take('eosStatus'); T({ call: 'eosStatus' }); return o ? o.ret : null; },
    state,
    pushLog: (type, data) => T({ log: type, data }),
    now: () => now,
    setTimer: (fn, ms) => { timerSeq += 1; timers.set(timerSeq, { fn, at: now + ms }); tm.push({ set: timerSeq, ms }); return timerSeq; },
    clearTimer: (t) => { tm.push({ clear: t }); timers.delete(t); },
  };
  if (cfg.hasPrepare) deps.prepareRun = async () => { T({ call: 'prepare' }); return deliver('prepare', take('prepare'), { ret: { ok: true } }); };
  if (cfg.hasVerifyBefore) deps.verifyBeforeRun = async () => { T({ call: 'verifyBefore' }); return deliver('verifyBefore', take('verifyBefore'), { ret: { ok: true, applies: false } }); };
  if (cfg.hasVerifyAfter) deps.verifyAfterRun = async (run) => { T({ call: 'verifyAfter', run }); return deliver('verifyAfter', take('verifyAfter'), { ret: { ok: true } }); };
  if (cfg.hasRecover) {
    deps.recoverEosState = async (reason) => {
      T({ call: 'recover', reason });
      if (cfg.recoverTriggers) followUps.push({ op: 'trigger', reason: 'recover:data_gap' });
    };
  }
  trig = m.createEosRunTrigger(deps);
  const settle = async () => { for (let i = 0; i < 30; i += 1) await new Promise((r) => setImmediate(r)); };
  const snap = () => { T({ timers: tm }); tm = []; return T({ eosRun: state.optimizer.eosRun ?? null, running: trig.isRunning(), last: trig.lastStartSolution() }); };
  const runOp = async (o) => {
    if (o.op === 'start') trig.start();
    else if (o.op === 'stop') trig.stop();
    else if (o.op === 'setActive') active = o.v;
    else if (o.op === 'advance') now += o.ms;
    else if (o.op === 'trigger' || o.op === 'kick') T({ res: await trig[o.op](o.reason) });
    else if (o.op === 'fire') {
      if (!timers.size) { T({ fire: null }); return; }
      const [tid, t] = [...timers.entries()].sort((a, b) => a[1].at - b[1].at || a[0] - b[0])[0];
      timers.delete(tid);
      if (t.at > now) now = t.at;
      T({ fire: tid, now });
      const r = t.fn();
      if (r && typeof r.then === 'function') T({ res: await r });
    }
    await settle();
  };
  for (const o of ops) {
    T({ op: o });
    await runOp(o);
    while (followUps.length) {
      const f = followUps.shift();
      T({ op: f, follow: true });
      await runOp(f);
    }
    snap();
  }
  return { id, start: start0, cfg, queues, ops, trace };
}

for (let i = 0; i < N; i += 1) {
  lines.push(JSON.stringify({ case: await scenario(`t${String(i).padStart(3, '0')}`) }, enc));
}

fs.writeFileSync(out, `${lines.join('\n')}\n`);
console.error(`${lines.length} Zeilen`);
