// Vektoren für capLoopStep (services/feed-in-cap/index.js @84694cce), deterministisch, Zustand läuft je Folge mit.
// node tools/cap-loop-step-vectors.mjs <node-dvhub-dir> > tests/data/cap-loop-step.jsonl
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const dir = process.argv[2];
const m = await import(pathToFileURL(path.join(dir, 'services/feed-in-cap/index.js')).href);
let seed = 7;
const rnd = () => ((seed = (seed * 1103515245 + 12345) % 2147483648) / 2147483648);
const pick = (a) => a[Math.floor(rnd() * a.length)];
for (let f = 0; f < 120; f++) {
  const st = { capActive: false, limitPct: null, below: 0 };
  const limitW = pick([0, 500, 4200, 7000, 12600, 20000]);
  const refW = pick([0, null, 8000, 10000, 15000, 30000, -5]);
  for (let i = 0; i < 12; i++) {
    const inp = {
      exportW: pick([0, 50, 300, limitW * 0.9, limitW, limitW + 400, limitW * 2, 25000, null, '1200', -100]),
      importW: pick([0, 0, 0, 150, 800, null, 'x']),
      limitW,
      refW,
      pvW: pick([null, 0, 3000, 9000, 18000, '5000', NaN]),
      meterFresh: rnd() < 0.85,
    };
    const before = { ...st };
    const out = m.capLoopStep(st, inp);
    process.stdout.write(JSON.stringify({ before, input: inp, out, after: { ...st } }) + '\n');
  }
}
