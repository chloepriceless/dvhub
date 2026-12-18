// Nachzug d461b80d: spielt Fälle von testdata/vectors/eos-adapter.jsonl mit ihren alten Eingaben (ops, now, cfg, state, locked)
// gegen Nodes echten Adapter (84694cce) auf den neuen Aufnahmen neu; die Freigabe (state.optimizer.eosOhm.approved) wird aus der
// neuen Aufnahme berechnet. Aufruf: node replay-adapter.mjs <node-ref> <out.jsonl> <port> <alt.jsonl> <ohm-engine-Ordner> <rec>...
// (abgeleitet von crates/dvhub-optimizer/testdata/gen-adapter.mjs)
// Golden-Fälle für eos-adapter.js (Node 84694cce): getOptimizationSolution, pullSchedule, pullGridSetpoints und
// releasedEosGridSlots (index.js) über echte OHMRAKEL42-Antworten (Aufnahmen des Python-OHM, testdata/ohm-engine bzw.
// DVHUB_OHM_REC_DIR) mit je mehreren Varianten (Konfig, Zustand, Sperre, Manipulationen).
//   node gen-adapter.mjs <node-ref> <out.jsonl> <port> <aufnahme.json>...
// Je Fall: Name der Aufnahme, Variante (Eingaben, Manipulationen), Ergebnisse. Die Dokumente selbst stehen in der
// Aufnahme; der Rust-Test liest sie dort und wendet dieselben Manipulationen an.
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const [ref, out, portArg, oldFile, recDir, ...names] = process.argv.slice(2);
const svc = `${ref}/dvhub/services/optimizer`;
const { createEosAdapter } = await import(`${svc}/eos-adapter.js`);
const { buildOhmExpectation, verifyOhmSolution } = await import(`${svc}/eos-ohmrakel.js`);
const { releasedEosGridSlots } = await import(`${svc}/index.js`);

let seed = 4242;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];

const realNow = Date.now;
let NOW = 0;
Date.now = () => NOW;

const docs = { solution: null, plan: null };
const server = http.createServer((req, res) => {
  const send = (status, body) => { res.writeHead(status, { 'Content-Type': 'application/json' }); res.end(body == null ? '' : JSON.stringify(body)); };
  if (req.url === '/v1/energy-management/optimization/solution') return docs.solution ? send(200, docs.solution) : send(404, { detail: 'none' });
  if (req.url === '/v1/energy-management/plan') return docs.plan ? send(200, docs.plan) : send(404, { detail: 'none' });
  return send(404, {});
});
await new Promise((r) => server.listen(Number(portArg), '127.0.0.1', r));

// Manipulationen, die der Rust-Test genauso anwendet (tamper in tests/eos_adapter.rs).
function tamper(solution, plan, ops) {
  for (const op of ops) {
    const keys = Object.keys(solution?.solution?.data || {});
    if (op.op === 'null_solution') { const k = keys[op.index % keys.length]; if (k) solution.solution.data[k][op.field] = null; }
    if (op.op === 'null_prediction') { const k = keys[op.index % keys.length]; if (k && solution.prediction?.data?.[k]) solution.prediction.data[k][op.field] = null; }
    if (op.op === 'drop_prediction') { const k = keys[op.index % keys.length]; if (k && solution.prediction?.data) delete solution.prediction.data[k]; }
    if (op.op === 'legacy') { solution.id = 'legacy-solution'; delete solution.comment; plan.id = 'legacy-plan'; delete plan.comment; }
    if (op.op === 'plan_drop_factor') {
      const i = plan.instructions.findIndex((x) => x.type === 'FRBCInstruction' && String(x.actuator_id || '').startsWith('battery'));
      if (i >= 0) delete plan.instructions[i].operation_mode_factor;
    }
    if (op.op === 'threshold') { for (const x of plan.instructions) if (x.type === 'FRBCInstruction') x.peak_shaving_threshold_w = op.w; }
    if (op.op === 'no_generated') { delete solution.generated_at; }
  }
}


const lines = [];
const oldLines = fs.readFileSync(oldFile, 'utf8').split('\n').filter((l) => l.trim());
let replayed = 0;
for (const line of oldLines) {
  const old = JSON.parse(line);
  if (old.direct || !names.includes(old.rec)) { lines.push(line); continue; }
  const rec = JSON.parse(fs.readFileSync(path.join(recDir, old.rec + '.json'), 'utf8'));
  const ex = rec.exchange;
  const reply = (p) => ex.find((e) => e.method === 'GET' && e.path === p)?.reply;
  const sol0 = reply('/v1/energy-management/optimization/solution');
  const plan0 = reply('/v1/energy-management/plan');
  const native = reply('/v1/energy-management/optimization/solution/OHMRAKEL42');
  const tasks = ex.filter((e) => e.method === 'PUT' && (e.path.startsWith('/v1/config/') || e.path.startsWith('/v1/profile/')))
    .map((e) => ({ section: e.path.startsWith('/v1/config/') ? e.path.slice('/v1/config/'.length) : e.path.slice('/v1/'.length), body: e.body }));
  const soc = ex.find((e) => e.method === 'POST' && e.path === '/v1/optimize')?.body?.soc || {};
  const gen = Date.parse(native.generated_at);
  const verification = verifyOhmSolution(native, { expectation: buildOhmExpectation(tasks), soc, startedAt: gen - 5000, doneAt: gen + 5000 });
  const state = structuredClone(old.state);
  const oldApproved = old.state?.optimizer?.eosOhm?.approved;
  if (oldApproved !== undefined) {
    const approved = verification.approved ? structuredClone(verification.approved) : null;
    if (approved && oldApproved && oldApproved.startMs === approved.startMs + 900_000) approved.startMs += 900_000;
    state.optimizer.eosOhm.approved = approved;
  }
  const solution = structuredClone(sol0);
  const plan = structuredClone(plan0);
  tamper(solution, plan, old.ops);
  docs.solution = solution; docs.plan = plan;
  NOW = old.now;
  const cfg = structuredClone(old.cfg);
  cfg.optimizer.eosProxy.url = `http://127.0.0.1:${portArg}`;
  const stateIn = JSON.parse(JSON.stringify(state));
  const logs = [];
  const ctx = { state, getCfg: () => cfg, pushLog: (type, data) => logs.push({ type, data }), gridShare: { isLocked: () => old.locked } };
  const adapter = createEosAdapter(ctx, { timeoutMs: 5000 });
  const solOut = await adapter.getOptimizationSolution(800);
  const schedule = await adapter.pullSchedule({ solution: solOut });
  const setpoints = await adapter.pullGridSetpoints(undefined, { solution: solOut, planSlots: schedule });
  const released = releasedEosGridSlots(setpoints, cfg);
  const offCfg = { ...cfg, optimizer: { ...cfg.optimizer, allowGridCharge: false } };
  const releasedOff = releasedEosGridSlots(setpoints, offCfg);
  lines.push(JSON.stringify({
    rec: old.rec, variant: old.variant, ops: old.ops, now: NOW, cfg: old.cfg, state: stateIn, locked: old.locked,
    solution: solOut ?? null, schedule: schedule ?? null, setpoints: setpoints ?? null, released, releasedOff,
    logs, after: { eosOhm: state.optimizer.eosOhm ?? null, eosPlan: state.optimizer.eosPlan ?? null, eosUnknownPlanCutoffs: state.optimizer.eosUnknownPlanCutoffs ?? null },
  }));
  replayed++;
}
Date.now = realNow;
server.close();
fs.writeFileSync(out, lines.join('\n') + '\n');
console.log(`${lines.length} Fälle, ${replayed} neu gespielt`);
