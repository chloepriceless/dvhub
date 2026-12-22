// Vektoren für services/eebus/limit-state.js @84694cce (deterministisch).
// node tools/eebus-limit-vectors.mjs <node-dvhub-dir> <out.jsonl>
// Je Fall eine Folge von Schritten auf getrennter Wand- und monotoner Uhr; nach jedem Schritt Rückgabe, snapshot() und
// toJSON(). „restart“ baut eine neue Maschine (Neustart) und spielt den gespeicherten Stand ein.
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const [dir, outPath] = process.argv.slice(2);
const L = await import(pathToFileURL(path.join(dir, 'services/eebus/limit-state.js')).href);
let seed = 4711;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
const lines = [];
const clean = (v) => JSON.parse(JSON.stringify(v === undefined ? '__undefined__' : v));
for (let c = 0; c < 260; c++) {
  let wall = 1_796_000_000_000 + Math.floor(rnd() * 1e9);
  // monotone Uhr wie performance.now() mit Nachkommastellen
  let mono = 50_000 + Math.floor(rnd() * 1e6) + pick([0, 0.25, 0.731]);
  const kind = pick(['lpc', 'lpp']);
  const init = { kind, failsafeW: pick([4200, 0, 30000, 4200.5]), failsafeDurationS: pick([7200, 86400, 7200.5, 3600]) };
  const mk = () => L.createLimitStateMachine({ ...init, now: () => wall, monoNow: () => mono });
  const start = { wall, mono };
  let m = mk();
  const steps = [];
  const n = 5 + Math.floor(rnd() * 25);
  for (let i = 0; i < n; i++) {
    const r = i === 0 && rnd() < 0.8 ? 0 : rnd();
    let op; let ret;
    if (r < 0.08) { op = { op: 'setEnabled', on: i === 0 ? true : pick([true, true, false]) }; ret = m.setEnabled(op.on); }
    else if (r < 0.22) {
      op = { op: 'onLimit', w: pick([4200, 0, 12000, 8000.5, '5000', null]), durationS: pick([0, 60, 3600, null, undefined, -5, 'x', 7200]), active: pick([true, false, 'true', undefined]) };
      ret = m.onLimit({ w: op.w, durationS: op.durationS, active: op.active });
    } else if (r < 0.27) { op = { op: 'onFailsafeLimit', w: pick([3000, -1, 'x', 0, 5000, null]) }; ret = m.onFailsafeLimit(op.w); }
    else if (r < 0.31) { op = { op: 'onFailsafeDuration', s: pick([7200, 0, -3, 'x', 10800, 86400]) }; ret = m.onFailsafeDuration(op.s); }
    else if (r < 0.35) { op = { op: 'setDefaultFailsafeW', w: pick([4200, 3600, -1, 'x', 0]) }; ret = m.setDefaultFailsafeW(op.w); }
    else if (r < 0.52) { op = { op: 'onHeartbeat', ok: pick([true, false, false, 'true']) }; ret = m.onHeartbeat(op.ok); }
    else if (r < 0.68) { op = { op: 'evaluate' }; ret = m.evaluate(); }
    else if (r < 0.88) {
      const d = pick([1000, 30_000, 119_999, 120_000, 600_000, 3_600_000, 7_200_000, 86_400_000, 1234.5]);
      op = { op: 'advance', ms: d }; wall += d; mono += d;
    } else if (r < 0.93) { const d = pick([-3_600_000, 3_600_000, -60_000, 86_400_000, 400, -700, 1500]); op = { op: 'jumpWall', ms: d }; wall += d; }
    else {
      const saved = clean(m.toJSON());
      const order = pick(['restore_then_enable', 'enable_then_restore', 'restore_only']);
      op = { op: 'restart', saved, order };
      m = mk();
      if (order === 'restore_then_enable') { m.restore(saved); m.setEnabled(true); }
      else if (order === 'enable_then_restore') { m.setEnabled(true); m.restore(saved); }
      else m.restore(saved);
    }
    steps.push({ ...clean(op), wall, mono, ret: clean(ret), snap: clean(m.snapshot()), json: clean(m.toJSON()) });
  }
  lines.push(JSON.stringify({ init, start, steps }));
}
fs.writeFileSync(outPath, lines.join('\n') + '\n');
console.log(lines.length);
