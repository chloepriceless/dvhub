#!/usr/bin/env node
// Vektoren für den Regler der zweiten GX (services/multi-gx/follower-controller.js @84694cce): zufällige (fester
// Samen) Konfigurationen und Folgen von 12 Takten mit wechselnden Eingaben. Je Takt Eingabe und Ergebnis; je Folge
// die wirksame Config oder der Fehler beim Anlegen. Vergleich: `crates/dvhub-grid/tests/multi_gx_follower_vectors.rs`.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH node crates/dvhub-grid/tools/mgx-follower-vectors.mjs \
//     --dvhub <Wegwerf-Worktree 84694cce>/dvhub --out crates/dvhub-grid/tests/data/multi-gx-follower.json && gzip -9 -f crates/dvhub-grid/tests/data/multi-gx-follower.json
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const a = process.argv.slice(2);
const opt = (k) => a[a.indexOf(k) + 1];
const dvhub = path.resolve(opt('--dvhub'));
const { createFollowerController } = await import(pathToFileURL(path.join(dvhub, 'services/multi-gx/follower-controller.js')).href);

let seed = 99173;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const maybe = (p, v) => (rnd() < p ? v : undefined);
const clean = (o) => (o === undefined ? null : JSON.parse(JSON.stringify(o)));
const range = (lo, hi) => Math.round(lo + rnd() * (hi - lo));

const sessions = [];
for (let s = 0; s < 250; s += 1) {
  const config = clean({
    maxChargeW: rnd() < 0.05 ? pick([undefined, -1, '', ' ', 'abc', null, true]) : pick([5000, 3000, '4000', 10000]),
    maxDischargeW: rnd() < 0.05 ? pick([undefined, -5, '']) : pick([5000, 4000, '6000']),
    rampWPerS: maybe(0.5, pick([0, 100, 500, -3, '300', null])),
    deadbandW: maybe(0.5, pick([0, 100, 600, -1, '200'])),
    gain: maybe(0.5, pick([0, 0.3, 1, 1.5, '0.8'])),
    filterS: maybe(0.5, pick([0, 10, 60, '5'])),
  });
  let ctl; let err = null;
  try { ctl = createFollowerController(config); } catch (e) { err = String(e.message); }
  if (!ctl) { sessions.push({ config, err, ticks: [] }); continue; }
  let now = 1000 + range(0, 100000);
  const ticks = [];
  let base = {
    online: true,
    primaryBatteryW: range(-8000, 8000),
    followerBatteryW: range(-4000, 4000),
    primary: { socPct: range(5, 100), capacityWh: pick([10000, 20000]), minSocPct: maybe(0.6, pick([10, 20])), maxSocPct: maybe(0.5, pick([90, 100])), maxDischargeW: maybe(0.5, pick([5000, 8000])), maxChargeW: maybe(0.5, pick([5000, 8000])) },
    follower: { socPct: range(0, 100), capacityWh: pick([5000, 10000]), minSocPct: maybe(0.6, pick([10, 15])), maxSocPct: maybe(0.3, 95) },
  };
  for (let k = 0; k < 12; k += 1) {
    now += pick([5000, 5000, 5000, 0, 15000, -3000, 1000]);
    const inp = { ...base, nowMs: maybe(0.95, now) };
    inp.primaryBatteryW = base.primaryBatteryW + range(-1500, 1500);
    inp.followerBatteryW = base.followerBatteryW + range(-800, 800);
    if (rnd() < 0.3) inp.followerAcInW = inp.followerBatteryW + pick([0, 500, 1500, -200]);
    if (rnd() < 0.15) inp.unmetW = pick([2000, -1500, '800', null]);
    if (rnd() < 0.08) inp.online = false;
    if (rnd() < 0.06) inp.stop = true;
    if (rnd() < 0.08) inp.primaryBatteryW = pick([null, undefined, 'x', '']);
    if (rnd() < 0.05) inp.followerBatteryW = pick([null, 'y']);
    if (rnd() < 0.12) inp.exportBlocked = true;
    if (rnd() < 0.08) inp.follower = pick([null, { socPct: null, capacityWh: 5000 }, { socPct: '30', capacityWh: '5000' }]);
    if (rnd() < 0.1) inp.primary = { ...inp.primary, socPct: pick([0, 100, 10]) };
    if (rnd() < 0.2) base = { ...base, primaryBatteryW: range(-8000, 8000) };
    const input = clean(inp);
    const out = ctl.tick(input);
    ticks.push({ input, out, status: ctl.status() });
    if (rnd() < 0.03) { ctl.reset(); ticks.push({ reset: true, status: ctl.status() }); }
  }
  sessions.push({ config, err, eff: ctl.config, ticks });
}
fs.writeFileSync(path.resolve(opt('--out')), JSON.stringify(sessions) + '\n');
const all = sessions.flatMap((x) => x.ticks.filter((t) => t.out));
const by = {}; for (const t of all) by[t.out.reason] = (by[t.out.reason] || 0) + 1;
console.log(`${sessions.length} Folgen (${sessions.filter((x) => x.err).length} mit Fehler), ${all.length} Takte`, JSON.stringify(by));
