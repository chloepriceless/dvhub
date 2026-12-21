if (!process.env.NODE_REF_DIR) throw new Error('NODE_REF_DIR fehlt');
const { applyEvConfigPatch } = await import(`${process.env.NODE_REF_DIR}/services/control-commands.js`);
const raw = { optimizer: { evDepartureEnabled: true, evCapacityWh: 60000, evWeeklyDepartures: [{ day: 1, departure: '07:00', minSocPct: 70, tripSocPct: 15, homeFrom: '', homeFromPrevDay: false }] }, other: 1 };
const cases = [
  ['leer', {}],
  ['optimizeEv', { optimizeEv: 'yes', onlyWhenPlugged: true }],
  ['zeit_falsch', { departure: { time: '25:00' } }],
  ['abfahrt', { departure: { enabled: true, time: '06:45', days: [1, 3] } }],
  ['woche', { departure: { weeklyDepartures: [{ day: 2, departure: '06:00', minSocPct: 50, tripSocPct: 20 }] } }],
  ['nurStecker', { onlyWhenPlugged: false }],
  ['fehler', { optimizeEv: true }, true],
];
const out = {};
for (const [name, body, fail] of cases) {
  const log = []; const saved = []; const replans = [];
  const reqRe = (w) => replans.push(w);
  const ctx = { getRawCfg: () => raw, saveAndApplyConfig: (n) => { if (fail) throw new Error('kaputt'); saved.push(n); }, pushLog: (e, d) => log.push([e, d]),
    eosOptimizer: { requestReplan: (w) => replans.push(w) }, requestEosReplan: (w) => replans.push(w) };
  const r = applyEvConfigPatch(ctx, { body, actor: null });
  out[name] = { r, saved, log, replan: ('eosOptimizeEv' in (r.patch || {}) || 'evPlanOnlyWhenPlugged' in (r.patch || {})) ? ['ev_config'] : [] };
}
console.log(JSON.stringify(out));
