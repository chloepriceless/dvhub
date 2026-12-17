// Golden-Fälle für eos-adapter.js (Node 84694cce): getOptimizationSolution, pullSchedule, pullGridSetpoints und
// releasedEosGridSlots (index.js) über echte OHMRAKEL42-Antworten (Aufnahmen des Python-OHM, testdata/ohm-engine bzw.
// DVHUB_OHM_REC_DIR) mit je mehreren Varianten (Konfig, Zustand, Sperre, Manipulationen).
//   node gen-adapter.mjs <node-ref> <out.jsonl> <port> <aufnahme.json>...
// Je Fall: Name der Aufnahme, Variante (Eingaben, Manipulationen), Ergebnisse. Die Dokumente selbst stehen in der
// Aufnahme; der Rust-Test liest sie dort und wendet dieselben Manipulationen an.
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const [ref, out, portArg, ...files] = process.argv.slice(2);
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
for (const file of files) {
  const rec = JSON.parse(fs.readFileSync(file, 'utf8'));
  const name = path.basename(file, '.json');
  const ex = rec.exchange;
  const reply = (p) => ex.find((e) => e.method === 'GET' && e.path === p)?.reply;
  const sol0 = reply('/v1/energy-management/optimization/solution');
  const plan0 = reply('/v1/energy-management/plan');
  const native = reply('/v1/energy-management/optimization/solution/OHMRAKEL42');
  if (!sol0 || !plan0 || !native || !sol0.id) continue;
  const tasks = ex.filter((e) => e.method === 'PUT' && (e.path.startsWith('/v1/config/') || e.path.startsWith('/v1/profile/')))
    .map((e) => ({ section: e.path.startsWith('/v1/config/') ? e.path.slice('/v1/config/'.length) : e.path.slice('/v1/'.length), body: e.body }));
  const soc = ex.find((e) => e.method === 'POST' && e.path === '/v1/optimize')?.body?.soc || {};
  const gen = Date.parse(native.generated_at);
  const verification = verifyOhmSolution(native, { expectation: buildOhmExpectation(tasks), soc, startedAt: gen - 5000, doneAt: gen + 5000 });
  const evTask = tasks.find((t) => t.section === 'devices/electric_vehicles')?.body;
  const hasEv = Array.isArray(evTask) ? evTask.length > 0 : evTask && Object.keys(evTask).length > 0;
  const keys = Object.keys(sol0.solution?.data || {});
  const variants = Number(process.env.VARIANTS || 6);
  for (let v = 0; v < variants; v++) {
    const approved = verification.approved ? structuredClone(verification.approved) : null;
    const ops = [];
    if (v === 1) ops.push({ op: 'null_solution', index: Math.floor(rnd() * 8), field: pick(['grid_consumption_energy_wh', 'genetic_ac_charge_factor', 'battery1_soc_factor', 'grid_feedin_energy_wh']) });
    if (v === 2) ops.push({ op: 'null_prediction', index: Math.floor(rnd() * keys.length), field: pick(['pvforecast_ac_energy_wh', 'elec_price_amt_kwh']) });
    if (v === 3 && rnd() < 0.5) ops.push({ op: 'threshold', w: pick([8000, 12000.4, 0]) });
    if (v === 4) ops.push(pick([{ op: 'legacy' }, { op: 'plan_drop_factor' }, { op: 'drop_prediction', index: 3 }]));
    if (v === 5 && rnd() < 0.4) ops.push({ op: 'no_generated' });
    const startShift = v === 2 && rnd() < 0.5;
    if (approved && startShift) approved.startMs += 900_000;
    const solution = structuredClone(sol0);
    const plan = structuredClone(plan0);
    tamper(solution, plan, ops);
    docs.solution = solution; docs.plan = plan;
    const legacy = ops.some((o) => o.op === 'legacy');
    NOW = gen + pick([30_000, 400_000, 3 * 3600_000]);
    const limitKw = pick([29, 29, 12, 8, 40]);
    const cfg = {
      timeZone: 'Europe/Berlin', gridConnection: { limitKw },
      ...(rnd() < 0.3 ? { dcExportMode: { bufferW: pick([50, 300]) } } : {}),
      optimizer: {
        eosProxy: { enabled: true, url: `http://127.0.0.1:${portArg}` },
        batteryCapacityWh: 77_000, maxChargeW: pick([27_000, 5000, 12_000]), maxDischargeW: pick([27_000, 8000, undefined]),
        inverterMaxPowerW: pick([24_000, 10_000]), hardFloorSocPct: 5, maxSocPct: 100,
        allowGridCharge: pick([true, true, false]), mispel: { mode: pick(['pauschal', 'abgrenzung', 'aus']) },
        eosGridHoldEnabled: pick([true, false]),
        ...(rnd() < 0.4 ? { ruleHorizonHours: pick([6, 24, 48]) } : {}),
        ...(rnd() < 0.3 ? { akkuAcLimitW: pick([16_000, 9000]) } : {}),
        ...(hasEv ? { eosOptimizeEv: true, evEvccControl: pick([true, false]), evMaxChargeW: pick([11_000, 3700, 7400]), evPhases: pick([3, 1, 3]),
          ...(rnd() < 0.3 ? { evMinCurrentA: pick([6, 8]) } : {}) } : {}),
      },
      ...(rnd() < 0.3 ? { peakShaving: { enabled: true, gridImportLimitW: pick([10_000, 20_000]) }, betaChannel: true } : {}),
    };
    const state = {
      victron: rnd() < 0.4 ? { acInputLimitA: pick([16, 25, 40]), fieldUpdatedAt: { acInputLimitA: NOW - 5000 } } : {},
      optimizer: legacy ? {} : { eos: { flavor: 'ohmrakel42', supported: true }, eosOhm: { approved } },
    };
    if (!legacy && rnd() < 0.2) state.optimizer.eosEv = { register: false };
    if (rnd() < 0.4) state.optimizer.eosRealPriceEnd = new Date(gen + pick([4, 10, 20]) * 3600_000).toISOString();
    if (rnd() < 0.3) state.optimizer.eosRun = { lastPlanControl: { runStartedAt: gen - 60_000, runDoneAt: gen + 1000, estimatedFrom: new Date(gen + pick([6, 30]) * 3600_000).toISOString() } };
    if (rnd() < 0.2) state.optimizer.eosRealPriceEnds = [{ at: gen - 4 * 3600_000, end: new Date(gen + 5 * 3600_000).toISOString() }];
    const locked = v === 5 && rnd() < 0.5;
    const stateIn = JSON.parse(JSON.stringify(state));
    const logs = [];
    const ctx = { state, getCfg: () => cfg, pushLog: (type, data) => logs.push({ type, data }), gridShare: { isLocked: () => locked } };
    const adapter = createEosAdapter(ctx, { timeoutMs: 5000 });
    const solOut = await adapter.getOptimizationSolution(800);
    const schedule = await adapter.pullSchedule({ solution: solOut });
    const setpoints = await adapter.pullGridSetpoints(undefined, { solution: solOut, planSlots: schedule });
    const released = releasedEosGridSlots(setpoints, cfg);
    // Gemerkter Plan nach dem Abschalten von „Netzladen erlaubt“ (index.js: dieselbe Freigabe wie beim Abruf).
    const offCfg = { ...cfg, optimizer: { ...cfg.optimizer, allowGridCharge: false } };
    const releasedOff = releasedEosGridSlots(setpoints, offCfg);
    lines.push(JSON.stringify({
      rec: name, variant: v, ops, now: NOW, cfg, state: stateIn, locked,
      solution: solOut ?? null, schedule: schedule ?? null, setpoints: setpoints ?? null, released, releasedOff,
      logs, after: { eosOhm: state.optimizer.eosOhm ?? null, eosPlan: state.optimizer.eosPlan ?? null, eosUnknownPlanCutoffs: state.optimizer.eosUnknownPlanCutoffs ?? null },
    }));
  }
}
// Direkte Fälle für pullGridSetpoints (ohne Aufnahme): Band-Kanten, negativer Einspeisepreis, noExport, Ladereserve,
// letzte Zeile ohne Nachfolger, ohne/mit Planer-Kennung, Schwellen aus planSlots.
for (let c = 0; c < Number(process.env.DIRECT || 40); c++) {
  NOW = Date.UTC(2026, 11, 9, 10, 0, 0) + c * 60_000;
  const base = NOW - 3600_000 + pick([0, 900_000]);
  const slotMinutes = pick([15, 15, 60, null]);
  const step = (slotMinutes || 15) * 60_000;
  const rows = [];
  for (let i = 0; i < 24; i++) {
    const r = {
      ts_utc: new Date(base + i * step).toISOString(),
      dvhubSetpointW: pick([-301, -300, 301, 300, -5000, -1200, 4000, 0, null, 'x']),
      pvWh: pick([0, 500, 3000, null]), loadWh: pick([200, 900, null]),
      socPct: pick([40, 80, null, 55.5]), feedInCtKwh: pick([8.1, -0.5, 0, null]),
      gridCharge: pick([true, false, undefined]), batteryHold: pick([true, false, null]),
      evChargeFactor: pick([0, 0.5, null]),
    };
    if (rnd() < 0.25) r.noExport = true;
    rows.push(r);
  }
  const solution = { generatedAt: rnd() < 0.8 ? new Date(NOW - 600_000).toISOString() : null, validFrom: rows[0].ts_utc, slotMinutes, kpis: null, rows,
    ...(rnd() < 0.5 ? { planner: 'ohmrakel42' } : {}) };
  const planSlots = rnd() < 0.5 ? rows.map((r, i) => ({ ts: base + i * step, endTs: base + (i + 1) * step, ...(rnd() < 0.5 ? { peakShavingThresholdW: pick([5000, 9000]) } : {}) })) : null;
  const cfg = { optimizer: { allowGridCharge: pick([true, false]), mispel: { mode: 'pauschal' }, eosGridHoldEnabled: pick([true, false]),
    ...(rnd() < 0.5 ? { ruleHorizonHours: pick([3, 30]) } : {}) } };
  const state = { optimizer: rnd() < 0.4 ? { eosRealPriceEnd: new Date(NOW + pick([2, 5]) * 3600_000).toISOString() } : {} };
  const stateIn = JSON.parse(JSON.stringify(state));
  const adapter = createEosAdapter({ state, getCfg: () => cfg, pushLog: () => {} }, { timeoutMs: 1000 });
  const band = pick([undefined, 300, 0]);
  const setpoints = await adapter.pullGridSetpoints(band, { solution, planSlots });
  lines.push(JSON.stringify({ direct: true, case: c, band: band ?? null, now: NOW, cfg, state: stateIn, solution, planSlots, setpoints: setpoints ?? null,
    after: { eosUnknownPlanCutoffs: state.optimizer.eosUnknownPlanCutoffs ?? null } }));
}
Date.now = realNow;
server.close();
fs.writeFileSync(out, lines.join('\n') + '\n');
console.log(`${lines.length} Fälle`);
