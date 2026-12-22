// Golden-Fälle für die reinen Bausteine von eos-forecast-bridge.js (Node 84694cce), deterministisch.
//   node gen-bridge.mjs <node-ref> <out.jsonl> [anzahl]
// Je Zeile {fn, args, result}; nicht-endliche Zahlen als {"$num": "..."}.
import fs from 'node:fs';

const [ref, out, nArg] = process.argv.slice(2);
const b = await import(`${ref}/dvhub/services/optimizer/eos-forecast-bridge.js`);
const N = Number(nArg || 60);
let seed = 777;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const enc = (_k, v) => (typeof v === 'number' && !Number.isFinite(v) ? { $num: String(v) } : v);
const lines = [];
const rec = (fn, args, result) => lines.push(JSON.stringify({ fn, args, result }, enc));

const H = 3_600_000;
const NOW0 = Date.UTC(2026, 11, 9, 9, 7, 13);
function series({ now, step = pick([900_000, 900_000, H]), field = 'powerW', from = pick([-2, -1, 0, 0, -0.25, 0.5]), hours = pick([3, 12, 30, 40]),
  gap = rnd() < 0.2, odd = rnd() < 0.1, nulls = rnd() < 0.2, est = false }) {
  const out = [];
  const t0 = Math.floor((now + from * H) / step) * step;
  for (let t = t0; t < now + hours * H; t += step) {
    if (gap && t > now + 4 * H && t < now + 6 * H) continue;
    const s = { start: new Date(t).toISOString(), [field]: nulls && rnd() < 0.1 ? pick([null, 'x', undefined]) : Math.round(rnd() * 4000 - (field === 'ctKwh' ? 1000 : 0)) / (field === 'ctKwh' ? 100 : 1) };
    if (est && t > now + 8 * H) s.estimated = true;
    out.push(s);
    if (odd && rnd() < 0.1) out.push({ start: new Date(t + 15_000).toISOString(), [field]: 123 });
  }
  if (rnd() < 0.1) out.push({ start: 'kaputt', [field]: 1 });
  if (rnd() < 0.05) out.push(null);
  return out;
}
const cfgs = () => ({
  optimizer: {
    ...(rnd() < 0.5 ? { eosControlHorizonMaxHours: pick([6, 12, 24, 100, 'auto', 'forecast', ' Auto ', '0', '', 'x', 30.7, -3]) } : {}),
    ...(rnd() < 0.4 ? { eosPredictionHours: pick([24, 48, 96, 200, '72', 0, null]) } : {}),
    ...(rnd() < 0.6 ? { tariff: { ...(rnd() < 0.7 ? { feedInMode: pick(['spot', 'SPOT', 'fixed', '']) } : {}), ...(rnd() < 0.5 ? { feedInIncludeMarketPremium: pick([true, false, 'true']) } : {}), ...(rnd() < 0.5 ? { feedInCtKwh: pick([8.2, 0, '6', null]) } : {}) } } : {}),
  },
});

for (let i = 0; i < N; i++) {
  const now = NOW0 + Math.floor(rnd() * 48) * 900_000 + pick([0, 13_000, 450_000]);
  const pv = series({ now });
  const load = series({ now, step: pick([H, 900_000]) });
  const price = series({ now, field: 'ctKwh', est: rnd() < 0.5 });
  const cfg = cfgs();
  // Node-Eingaben ohne undefined-Felder kopieren (JSON-Rundreise wie die Rust-Seite).
  const J = (x) => JSON.parse(JSON.stringify(x));
  const [pvJ, loadJ, priceJ] = [J(pv.filter((x) => x !== null)), J(load.filter((x) => x !== null)), J(price.filter((x) => x !== null))];
  rec('contiguousPriceEndMs', [priceJ, now], b.contiguousPriceEndMs(priceJ, now));
  rec('padSeriesBackToNow', [pvJ, now], b.padSeriesBackToNow(pvJ, now));
  const ph = pick([2, 0, 1]);
  rec('padSlotsBackToNow', [loadJ, now, ph], b.padSlotsBackToNow(loadJ, now, { padHours: ph }));
  rec('fixedFeedInSlots', [priceJ, cfg.optimizer.tariff ?? null], b.fixedFeedInSlots(priceJ, cfg.optimizer.tariff ?? {}));
  rec('eosFeedInBasis', [cfg], b.eosFeedInBasis(cfg));
  const gen = rnd() < 0.2 ? NaN : now - pick([0, 30, 90]) * 60_000;
  const runMs = pick([NaN, 600_000, 0]);
  const opt = rnd() < 0.3 ? {} : {
    eosFeedInBasis: { feedIn: pick(['spot', 'fixed']), ...(rnd() < 0.5 ? { fixedCtKwh: 7.78 } : {}), ...(rnd() < 0.7 ? { since: now - pick([10, 50, 120]) * 60_000 } : {}) },
    ...(rnd() < 0.5 ? { eosFeedInBasisPrev: { feedIn: 'fixed', fixedCtKwh: 8, ...(rnd() < 0.5 ? { since: now - 300 * 60_000 } : {}) } } : {}),
  };
  rec('eosPlanFeedInBasis', [opt, cfg, gen, runMs], b.eosPlanFeedInBasis(opt, cfg, gen, runMs));
  rec('keepOnGridSlots', [pvJ], b.keepOnGridSlots(pvJ));
  rec('controlHorizonMode', [cfg], b.controlHorizonMode(cfg));
  rec('resolveEosPredictionHours', [cfg], b.resolveEosPredictionHours(cfg));
  rec('resolveControlHorizonMaxHours', [cfg], b.resolveControlHorizonMaxHours(cfg));
  const priceW = priceJ.filter((s) => s && s.ctKwh !== undefined).map((s) => ({ start: s.start, powerW: s.ctKwh }));
  const maxH = pick([48, 120, 6]);
  const lists = [pvJ, loadJ, priceW, pick([[], priceW])];
  const real = b.computeControlHorizonHours(lists, now, { maxHours: maxH });
  rec('computeControlHorizonHours', [lists, now, maxH], real);
  const mode = b.controlHorizonMode(cfg);
  const deadlines = rnd() < 0.6 ? [{ kind: 'ev', atMs: now + pick([3, 9, 20, 40, -1]) * H }, ...(rnd() < 0.5 ? [{ kind: 'appliance', id: pick(['wm', '']), atMs: now + pick([2, 15]) * H }] : [])] : [];
  const windowStart = Math.floor(now / 900_000) * 900_000;
  const dec = b.decideControlHorizon({ realHours: real, mode: pick([mode, 'auto']), deadlines, windowStartMs: windowStart });
  rec('decideControlHorizon', [real, dec.mode, deadlines, windowStart], dec);
  const full = pick([null, 30, 60, real == null ? 10 : real + 5]);
  const estFrom = pick([null, new Date(now + 8 * H).toISOString()]);
  const decF = { ...dec, mode: rnd() < 0.6 ? 'forecast' : dec.mode };
  rec('extendIntoForecast', [decF, full, estFrom], b.extendIntoForecast(decF, { fullHours: full, estimatedFrom: estFrom }));
  const evAt = pick([null, now + 20 * H, now + 3 * H]);
  const realEnd = b.contiguousPriceEndMs(priceJ, windowStart);
  rec('extendForEvDeadline', [dec, evAt, full, windowStart, realEnd, estFrom], b.extendForEvDeadline(dec, { evAtMs: evAt, fullHours: full, windowStartMs: windowStart, realCoveredEndMs: realEnd, estimatedFrom: estFrom }));
  rec('resolveEosTailHours', [cfg], b.resolveEosTailHours(cfg));
  const maxMs = pick([undefined, 24 * H, 400 * H]);
  rec('priceFillUntilMs', [pvJ, loadJ, now, maxMs ?? null], b.priceFillUntilMs(pvJ, loadJ, now, maxMs));
}
// Entscheidungen direkt, mit breit gestreuten Stunden und Fristen.
for (let i = 0; i < 60; i++) {
  const now = NOW0 + i * 900_000;
  const ws = Math.floor(now / 900_000) * 900_000;
  const real = pick([null, 1, 5, 6, 7, 12, 24, 35, 48]);
  const mode = pick(['auto', 'auto', 'full', 'cap', 'forecast']);
  const deadlines = [];
  for (let k = 0; k < pick([0, 1, 2, 3]); k++) deadlines.push({ kind: pick(['ev', 'appliance']), ...(rnd() < 0.5 ? { id: pick(['wm', 'sp', '']) } : {}), atMs: ws + Math.round((rnd() * 60 - 5) * H) });
  const dec = b.decideControlHorizon({ realHours: real, mode, deadlines, windowStartMs: ws });
  rec('decideControlHorizon', [real, mode, deadlines, ws], dec);
  const full = pick([null, 10, 30, 60, 100]);
  const est = pick([null, new Date(ws + 20 * H).toISOString()]);
  const decF = { ...dec, mode: pick(['forecast', mode]) };
  rec('extendIntoForecast', [decF, full, est], b.extendIntoForecast(decF, { fullHours: full, estimatedFrom: est }));
  const evAt = pick([null, ws + pick([10, 30, 50, 70]) * H]);
  const realEnd = pick([NaN, ws + pick([6, 15, 40]) * H]);
  rec('extendForEvDeadline', [dec, evAt, full, ws, realEnd, est], b.extendForEvDeadline(dec, { evAtMs: evAt, fullHours: full, windowStartMs: ws, realCoveredEndMs: realEnd, estimatedFrom: est }));
}
fs.writeFileSync(out, lines.join('\n') + '\n');
console.log(`${lines.length} Fälle`);
