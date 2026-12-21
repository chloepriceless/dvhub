#!/usr/bin/env node
// Volle Aufzeichnung des Netzanschluss-Kerns (`services/grid-connection/index.js`) für
// `crates/dvhub-control/tests/grid_connection_vectors.rs::volle_aufzeichnung_wie_node`.
//
// Wie die Golden-Vektoren (tools/node-vectors/hook), aber ohne Obergrenze je Funktion: JEDER eindeutige Aufruf aus allen
// Testdateien, die den Netzanschluss berühren, gegen das Original abgespielt (verify.mjs; was sich nicht
// reproduzieren lässt, fällt weg und wird gezählt). Ergebnis: eine JSONL-Datei im Vektorformat.
//
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH TMPDIR=<scratch> node --max-old-space-size=32000 \
//     crates/dvhub-control/tools/gc-voll.mjs --dvhub <Wegwerf-Worktree 84694cce>/dvhub \
//     --out crates/dvhub-control/tests/data/grid-connection-voll.jsonl [--work <Ordner eines Laufs: nur zusammenführen>]
//
// Das Zusammenführen braucht viel Speicher (alle Rohvektoren gegen das Original abgespielt; mit 4 GB lief es über).
//
// `--dvhub` muss ein Wegwerf-Worktree des DVhub-Repos auf dem Pin sein (node_modules per Symlink), nie der
// Arbeitsbaum. Test-Server lauschen nur auf 127.0.0.1 (test/helpers/nur-localhost.cjs).

import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const RS = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../..');
const HOOK = path.join(RS, 'tools/node-vectors/hook');
const MODUL = 'services/grid-connection/index.js';
const MAX = 1_000_000;

const a = process.argv.slice(2);
const opt = (k) => { const i = a.indexOf(k); return i >= 0 ? a[i + 1] : null; };
const dvhub = path.resolve(opt('--dvhub') || '');
const out = path.resolve(opt('--out') || path.join(RS, 'crates/dvhub-control/tests/data/grid-connection-voll.jsonl'));
const concurrency = Number(opt('--parallel') || 4);
if (!fs.existsSync(path.join(dvhub, MODUL))) throw new Error(`--dvhub: ${MODUL} fehlt`);

const nurMerge = opt('--work');
const work = nurMerge ? path.resolve(nurMerge) : fs.mkdtempSync(path.join(process.env.TMPDIR || os.tmpdir(), 'gc-voll-'));
const raw = path.join(work, 'raw');
const all = JSON.parse(fs.readFileSync(path.join(HOOK, 'modules.json'), 'utf8')).modules;
const modules = all.filter((m) => m.id === MODUL);
fs.writeFileSync(path.join(work, 'modules.json'), JSON.stringify({ format: 'dvhub.vector-hook/1', modules }));

const muster = /grid-connection|gridConnection|schedule-eval|peak-shaving|paragraph14a|batteryAssist/;
const files = ['test', 'test/api'].flatMap((d) => fs.readdirSync(path.join(dvhub, d))
  .filter((f) => f.endsWith('.test.js') && muster.test(fs.readFileSync(path.join(dvhub, d, f), 'utf8')))
  .sort().map((f) => `${d}/${f}`));
console.log(`• ${files.length} Testdateien mit Hook (nur ${MODUL}, ohne Obergrenze)`);
const env = {
  ...process.env,
  DVHUB_TEST_NUR_LOCALHOST: '1',
  NODE_OPTIONS: `--require ${path.join(dvhub, 'test/helpers/nur-localhost.cjs')} --import=${pathToFileURL(path.join(HOOK, 'register.mjs')).href}`,
  DVHUB_VEC_DVHUB: dvhub,
  DVHUB_VEC_RAW: raw,
  DVHUB_VEC_MODULES: path.join(work, 'modules.json'),
  DVHUB_VEC_MAX: String(MAX),
};
if (!nurMerge) {
  const r = spawnSync(process.execPath, ['--test', `--test-concurrency=${concurrency}`, ...files],
    { cwd: dvhub, env, encoding: 'utf8', maxBuffer: 1 << 30, timeout: 1_800_000 });
  const sum = (k) => [...(r.stdout || '').matchAll(new RegExp(`^# ${k} (\\d+)$`, 'gm'))].map((m) => m[1]).join('+');
  console.log(`  Suite: status=${r.status} tests=${sum('tests')} pass=${sum('pass')} fail=${sum('fail')}`);
}

const { mergeAndWrite } = await import(pathToFileURL(path.join(HOOK, 'merge.mjs')).href);
process.chdir(dvhub);
const outDir = path.join(work, 'out');
const res = await mergeAndWrite({
  rawDir: raw, outDir, dvhubDir: dvhub, modules, max: MAX,
  pin: { format: 'dvhub.vector/1', ref: '84694cce', zweig: 'main', node: process.version, n: MAX, erzeugt: new Date().toISOString().slice(0, 10) },
  reportPath: path.join(work, 'verworfen.jsonl'),
  log: () => {},
});
const file = path.join(outDir, 'services.grid-connection.index.jsonl');
fs.mkdirSync(path.dirname(out), { recursive: true });
fs.copyFileSync(file, out);
console.log(`  ${res.total} Vektoren → ${out} (${fs.statSync(out).size} Bytes), ${res.report.length} verworfen`);
console.log(fs.readFileSync(path.join(outDir, 'PIN.txt'), 'utf8').split('\n').filter((l) => l.includes('#')).join('\n'));
// Nur den selbst angelegten Arbeitsordner entfernen: ein mit --work angegebener Ordner gehört dem Aufrufer.
if (!nurMerge) fs.rmSync(work, { recursive: true, force: true });
