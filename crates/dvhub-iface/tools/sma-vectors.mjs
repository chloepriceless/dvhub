// Vektoren für small-market-automation.js @84694cce (deterministisch, alle 14 Exporte).
// node tools/sma-vectors.mjs <node-dvhub-dir> <out.jsonl>
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const [dir, outPath] = process.argv.slice(2);
const m = await import(pathToFileURL(path.join(dir, 'small-market-automation.js')).href);
let seed = 18;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const int = (a, b) => a + Math.floor(rnd() * (b - a + 1));
const lines = [];
// undefined → Schlüssel fehlt (JSON); im Rust-Test ebenso.
const out = (fn, args, result) => lines.push(JSON.stringify({ fn, args, result: result === undefined ? '__undefined__' : result }));
const num = () => pick([null, 0, -1, 3.5, 10, 25.7, 100, 120, '40', 'x', true, -2500, 5000]);
const watt = () => pick([-8000, -5000, -2500, -1234, 0, 300, 4000, null, '-3000', 'x', -800.5]);
const T0s = [Date.UTC(2026, 2, 28, 22, 0), Date.UTC(2026, 9, 24, 21, 0), Date.UTC(2026, 11, 8, 13, 7), Date.UTC(2026, 5, 21, 3, 30), Date.UTC(2026, 0, 1, 0, 0)];
const hhmm = () => pick(['00:00', '09:00', '14:00', '17:30', '23:45', '07:15', '24:00', '9:5', 'x', null, '13:60', '22:00', '06:00']);
const slotsAt = (t0, n, gaps = true) => {
  const s = []; let t = Math.floor(t0 / 900000) * 900000;
  for (let i = 0; i < n; i++) {
    if (gaps && rnd() < 0.12) t += 900000 * int(1, 3);
    s.push(rnd() < 0.04 ? pick([null, { ts: 'x' }, {}]) : { ts: t, ct_kwh: pick([-5, 0, 3.2, 8.7, 12, 15.5, 22, 30.1, 45, null, '9']) });
    t += 900000;
  }
  return s;
};
const stage = () => {
  const st = {};
  if (rnd() < 0.9) st.dischargeSlots = pick([0, 1, 2, 3, 4, 6, '2', null, -1]);
  if (rnd() < 0.8) st.dischargeW = watt();
  if (rnd() < 0.6) st.cooldownSlots = pick([0, 1, 2, null]);
  if (rnd() < 0.5) st.cooldownW = watt();
  return st;
};
const stages = () => (rnd() < 0.1 ? pick([null, 'x', {}]) : Array.from({ length: int(0, 4) }, stage));
const chain = () => Array.from({ length: int(0, 4) }, () => ({ powerW: watt(), slots: pick([0, 1, 2, 3, '2', null, -1, 1.5]) }));

for (let i = 0; i < 60; i++) { const a = rnd() < 0.1 ? pick([[], undefined]) : chain(); out('expandChainSlots', [a], m.expandChainSlots(a)); }
for (let i = 0; i < 150; i++) {
  const a = { batteryCapacityKwh: num(), currentSocPct: num(), minSocPct: num() };
  if (rnd() < 0.7) a.inverterEfficiencyPct = pick([85, 92.3, 0, 150, null, 'x', 50]);
  if (rnd() < 0.4) a.safetyMarginPct = pick([5, 0, 60, null, 10]);
  if (rnd() < 0.6) a.batteryCapacityKwh = pick([10, 24.5, 77, 5]);
  if (rnd() < 0.6) a.currentSocPct = int(0, 100);
  out('computeAvailableEnergyKwh', [a], m.computeAvailableEnergyKwh(a));
}
for (let i = 0; i < 100; i++) {
  const a = { availableKwh: pick([0, 1.3, 5, 12.77, 20, -1, null, 'x', 0.1]), maxDischargeW: watt() };
  if (rnd() < 0.3) a.slotDurationH = pick([0.25, 0.5, 1]);
  out('computeEnergyBasedSlotAllocation', [a], m.computeEnergyBasedSlotAllocation(a));
}
for (let i = 0; i < 120; i++) { const a = { maxDischargeW: watt(), stages: stages() }; out('buildAutomationRuleChain', [a], m.buildAutomationRuleChain(a)); }
for (let i = 0; i < 120; i++) {
  const a = { maxDischargeW: watt(), stages: stages() };
  if (rnd() < 0.7) a.availableKwh = pick([null, 0, 0.5, 2, 5.3, 11, 40]);
  if (rnd() < 0.2) a.slotDurationH = pick([0.25, 0.5]);
  out('buildChainVariants', [a], m.buildChainVariants(a));
}
const fcRows = (t0, n, step) => Array.from({ length: n }, (_, k) => {
  const r = { start: new Date(t0 + k * step).toISOString(), powerW: pick([0, 150, 800, 2500, 6000, null, '300']), confidence: pick([0.1, 0.25, 0.3, 0.5, 0.9, null]) };
  if (rnd() < 0.3) r.end = new Date(t0 + k * step + pick([step, step / 2, -1])).toISOString();
  if (rnd() < 0.03) r.start = 'x';
  return r;
});
for (let i = 0; i < 80; i++) {
  const t0 = pick(T0s); const a = { slots: rnd() < 0.1 ? null : fcRows(t0 - 3600000, int(0, 30), pick([900000, 3600000])), fromTs: t0, toTs: t0 + pick([3600000, 86400000, 0, -5]) };
  if (rnd() < 0.5) a.defaultDurationMin = pick([15, 60]);
  out('sumForecastSlotsKwh', [a], m.sumForecastSlotsKwh(a));
}
for (let i = 0; i < 150; i++) {
  const t0 = pick(T0s);
  const a = { pvSlots: fcRows(t0, int(0, 96), 900000), loadSlots: fcRows(t0, int(0, 24), 3600000), nowTs: rnd() < 0.05 ? null : t0,
    currentSocPct: pick([null, 10, 35, 60, 95, '50']), batteryCapacityKwh: pick([null, 0, 10, 24, 77]), configuredMinSocPct: pick([undefined, null, 20, 30, 50]) };
  if (rnd() < 0.6) a.globalMinSocPct = pick([5, 10, null]);
  if (rnd() < 0.6) a.safetyMarginKwh = pick([0, 1.5, 4]);
  if (rnd() < 0.7) a.confidenceThreshold = pick([0.25, 0.4, 0]);
  if (rnd() < 0.3) a.horizonHours = pick([12, 24]);
  out('computeForecastReserveSocPct', [a], m.computeForecastReserveSocPct(a));
}
// Hamstern: hohe Last, sichere Prognose
for (let i = 0; i < 40; i++) {
  const t0 = pick(T0s);
  const load = Array.from({ length: 24 }, (_, k) => ({ start: new Date(t0 + k * 3600000).toISOString(), powerW: pick([800, 2500, 4000]), confidence: 0.9 }));
  const pv = Array.from({ length: 96 }, (_, k) => ({ start: new Date(t0 + k * 900000).toISOString(), powerW: pick([0, 0, 200, 1500]), confidence: pick([0.5, 0.9]) }));
  const a = { pvSlots: pv, loadSlots: load, nowTs: t0, currentSocPct: pick([10, 30, 60, 90]), batteryCapacityKwh: pick([10, 24, 77]), configuredMinSocPct: pick([20, 30, 50]),
    globalMinSocPct: 5, safetyMarginKwh: pick([0, 1.5, 4]), confidenceThreshold: 0.25 };
  out('computeForecastReserveSocPct', [a], m.computeForecastReserveSocPct(a));
}
for (let i = 0; i < 150; i++) {
  const ss = pick(T0s); const sr = ss + pick([8, 12, 14, -1]) * 3600000;
  const a = { automationMinSocPct: pick([30, 50, null, 'x', 20]), globalMinSocPct: pick([5, 10, null, undefined]), sunsetTs: pick([ss, null, 'x']), sunriseTs: pick([sr, null]), nowTs: ss + int(-5, 20) * 1800000 };
  out('computeDynamicAutomationMinSocPct', [a], m.computeDynamicAutomationMinSocPct(a));
}
for (let i = 0; i < 60; i++) {
  const t0 = pick(T0s); const s = slotsAt(t0, int(0, 20));
  const w = Array.from({ length: int(0, 3) }, () => ({ startTs: pick([t0 + int(0, 10) * 900000, null]), endTs: t0 + int(2, 20) * 900000 }));
  const a = { slots: rnd() < 0.05 ? null : s, occupiedWindows: w };
  out('filterFreeAutomationSlots', [a], m.filterFreeAutomationSlots(a));
}
for (let i = 0; i < 120; i++) {
  const a = { slots: slotsAt(pick(T0s) - 43200000, int(0, 120), false), searchWindowStart: hhmm(), searchWindowEnd: hhmm() };
  if (rnd() < 0.2) a.timeZone = 'Europe/Berlin';
  out('filterSlotsByTimeWindow', [a], m.filterSlotsByTimeWindow(a));
}
for (let i = 0; i < 250; i++) {
  const a = { now: pick(T0s) + int(-48, 48) * 1800000 + pick([0, 60000, 7]), searchWindowStart: hhmm(), searchWindowEnd: hhmm() };
  if (rnd() < 0.02) a.now = 'x';
  out('computeNextPeriodBounds', [a], m.computeNextPeriodBounds(a));
}
for (let i = 0; i < 40; i++) {
  const s = slotsAt(pick(T0s), int(0, 20)).filter(Boolean).filter((x) => typeof x.ts === 'number');
  out('splitIntoContiguousSegments', [s, 900000], m.splitIntoContiguousSegments(s, 900000));
}
for (let i = 0; i < 200; i++) {
  const s = slotsAt(pick(T0s), int(0, 48));
  const opts = Array.from({ length: int(0, 4) }, chain);
  const a = { slots: s, chainOptions: opts };
  out('pickBestAutomationPlan', [a], m.pickBestAutomationPlan(a));
}
for (let i = 0; i < 250; i++) {
  const s = slotsAt(pick(T0s), int(0, 60));
  const a = { slots: s, stages: stages(), maxDischargeW: watt() };
  if (rnd() < 0.7) a.availableKwh = pick([null, 0, 1, 2.5, 6, 12, 30]);
  out('pickMultiBlockPlan', [a], m.pickMultiBlockPlan(a));
}
// Nachbarschafts-Bonus genau 15 %: Nachbar 50 ct → 57,5; entfernter Slot 57,7 (gewinnt) bzw. 57,4 (verliert)
for (const far of [57.7, 57.4, 57.5]) {
  const t0 = Date.UTC(2026, 11, 8, 16, 0);
  const s = Array.from({ length: 24 }, (_, k) => ({ ts: t0 + k * 900000, ct_kwh: k === 10 ? 100 : k === 11 ? 50 : k === 20 ? far : 1 }));
  const a = { slots: s, stages: [{ dischargeSlots: 1, dischargeW: -4000 }], maxDischargeW: -4000, availableKwh: 2 };
  out('pickMultiBlockPlan', [a], m.pickMultiBlockPlan(a));
}
fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
