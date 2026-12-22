#!/usr/bin/env node
// Golden-Vektoren aus der Node-Testsuite ziehen (PLAN §2.6 Weg 2).
//
//   node tools/node-vectors/hook/run.mjs [--ref 8c0f34ea] [--zweig feat/vcl-tor] [--repo ~/Projects/DVhub]
//        [--max 200] [--out testdata/vectors] [--timeout 600000] [--parallel N] [--nur test/a.test.js,…] [--ohne-vergleich]
//        [--behalten]
//
// Ablauf: Wegwerf-Worktree des DVhub-Repos auf dem Pin (`git worktree add --detach`, nie checkout im Repo) → npm ci →
// Selbstprüfung des Hooks → Suite OHNE Hook → Suite MIT Hook (NODE_OPTIONS=--import) → Ergebnisse vergleichen
// (müssen gleich sein) → Rohdateien zusammenführen, jeden reinen Vektor gegen das Original abspielen → <out>/*.jsonl
// und <out>/PIN.txt → Worktree entfernen. Node 22 ist Pflicht (Node 26 macht DVhub-Tests falsch rot).
// Ausgabe-Dateien entstehen nur, wenn beide Suite-Läufe dieselben Zahlen haben (sonst Exit 1, nichts geschrieben).

import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HOOK = path.dirname(fileURLToPath(import.meta.url));
const fmt = (s) => `tests=${s.tests} pass=${s.pass} fail=${s.fail} cancelled=${s.cancelled} skipped=${s.skipped} todo=${s.todo}`;
/** Gleicher Ausgang: Exit-Status, jede TAP-Zusammenfassung (auch die des zweiten Anlaufs), dieselben roten Tests. */
const outcome = (s) => `status=${s.status}\n${s.laeufe.join('\n')}\n${s.bad.join('\n')}`;
const RS = path.resolve(HOOK, '../../..');

function args(argv) {
  const o = {
    ref: '8c0f34ea',
    zweig: 'feat/vcl-tor',
    repo: path.join(os.homedir(), 'Projects/DVhub'),
    max: 200,
    out: path.join(RS, 'testdata/vectors'),
    timeout: 600000, // höher als npm test (180 s): unter Parallel-Last reißen sonst 2 Dateien das Limit, in beiden Läufen zufällig
    nur: null,
    parallel: null, // --test-concurrency für beide Läufe (weniger Last → weniger Zeit-Wackler)
    vergleich: true,
    behalten: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const next = () => argv[++i];
    if (a === '--ref') o.ref = next();
    else if (a === '--zweig') o.zweig = next();
    else if (a === '--repo') o.repo = path.resolve(next());
    else if (a === '--max') o.max = Number(next());
    else if (a === '--out') o.out = path.resolve(next());
    else if (a === '--timeout') o.timeout = Number(next());
    else if (a === '--nur') o.nur = next().split(',').filter(Boolean);
    else if (a === '--parallel') o.parallel = Number(next());
    else if (a === '--ohne-vergleich') o.vergleich = false;
    else if (a === '--behalten') o.behalten = true;
    else throw new Error(`unbekannte Option ${a}`);
  }
  if (!Number.isInteger(o.max) || o.max < 1) throw new Error('--max muss eine ganze Zahl ≥ 1 sein');
  if (o.parallel !== null && (!Number.isInteger(o.parallel) || o.parallel < 1)) throw new Error('--parallel muss eine ganze Zahl ≥ 1 sein');
  return o;
}

function sh(cmd, argv, opts = {}) {
  const r = spawnSync(cmd, argv, { encoding: 'utf8', maxBuffer: 1 << 28, ...opts });
  if (r.status !== 0 && !opts.allowFail) {
    throw new Error(`${cmd} ${argv.join(' ')} → ${r.status}\n${(r.stderr || '').slice(-2000)}`);
  }
  return r;
}

/**
 * Ergebnis eines Suite-Laufs aus der TAP-Ausgabe: ALLE Zusammenfassungen (run-node-tests hängt bei einem zweiten
 * Anlauf eine weitere an, Codex 2b278af P2), die roten Tests als `datei:zeile name` (gleich benannte Tests in
 * verschiedenen Dateien sind verschieden, Codex 2b278af P2) und die Dateien, in denen sie stehen.
 */
function tapSummary(file, dvhub = null) {
  const text = fs.readFileSync(file, 'utf8');
  const keys = ['tests', 'pass', 'fail', 'cancelled', 'skipped', 'todo'];
  const blocks = [...text.matchAll(/^# tests \d+\n(?:# \w+ [\d.]+\n?)+/gm)].map((m) => {
    const o = {};
    for (const k of keys) o[k] = Number((new RegExp(`^# ${k} (\\d+)$`, 'm').exec(m[0]) || [])[1] ?? NaN);
    return o;
  });
  const rel = (f) => (dvhub ? path.relative(dvhub, f) : f);
  const bad = [];
  const badFiles = new Set();
  for (const m of text.matchAll(/^\s*not ok \d+ - (.*)\n(?:\s+.*\n){0,6}?\s+location: '([^']+?):(\d+):\d+'/gm)) {
    bad.push(`${rel(m[2])}:${m[3]} ${m[1]}`);
    badFiles.add(rel(m[2]));
  }
  const first = blocks[0] || Object.fromEntries(keys.map((k) => [k, NaN]));
  return { ...first, laeufe: blocks.map(fmt), bad: bad.sort(), badFiles: [...badFiles].sort() };
}

let concurrency = null;
function suite(dvhub, files, timeout, env, tapFile) {
  const t0 = Date.now();
  const opts = [`--test-timeout=${timeout}`, ...(concurrency ? [`--test-concurrency=${concurrency}`] : [])];
  const r = spawnSync(process.execPath, ['../tests/run-node-tests.mjs', ...opts, ...files], {
    cwd: dvhub,
    env,
    stdio: ['ignore', fs.openSync(tapFile, 'w'), fs.openSync(`${tapFile}.err`, 'w')],
  });
  return { status: r.status, sekunden: Math.round((Date.now() - t0) / 1000), ...tapSummary(tapFile, dvhub) };
}

/**
 * Weichen die vollen Läufe ab, laufen die betroffenen Dateien EINZELN (ohne Parallel-Last) je ohne und mit Hook nach.
 * Gehen sie dort gleich aus, war es ein Last-Wackler (z. B. Zeitgrenzen-Tests) — sonst ist der Hook schuld.
 * @returns {{ gleich: boolean, zeilen: string[] }}
 */
function rerunAlone(dvhub, files, timeout, envOhne, envMit, work) {
  const zeilen = [];
  let gleich = true;
  for (const f of files) {
    const tag = f.replace(/[^\w.-]+/g, '_');
    const a = suite(dvhub, [f], timeout, envOhne, path.join(work, `einzeln-ohne-${tag}.tap`));
    const b = suite(dvhub, [f], timeout, envMit, path.join(work, `einzeln-mit-${tag}.tap`));
    const same = outcome(a) === outcome(b);
    gleich &&= same;
    zeilen.push(`${same ? '=' : '≠'} ${f}: ohne ${fmt(a)} | mit ${fmt(b)}`);
  }
  return { gleich, zeilen };
}


function hookSha() {
  const h = createHash('sha256');
  // Nur was Aufzeichnung, Auswahl und Prüfung bestimmt (Tests und Doku ändern die Kennung nicht).
  for (const f of fs.readdirSync(HOOK).filter((x) => /\.(mjs|json)$/.test(x) && !x.endsWith('.test.mjs')).sort()) {
    h.update(f).update(fs.readFileSync(path.join(HOOK, f)));
  }
  return h.digest('hex').slice(0, 16);
}

async function main() {
  const o = args(process.argv.slice(2));
  concurrency = o.parallel;
  const major = Number(process.versions.node.split('.')[0]);
  if (major !== 22) throw new Error(`Node ${process.versions.node}: bitte Node 22 (PATH=/opt/homebrew/opt/node@22/bin:$PATH)`);
  const tmp = process.env.TMPDIR || os.tmpdir();
  const work = fs.mkdtempSync(path.join(tmp, 'dvhub-vec-'));
  const wt = path.join(work, 'dvhub-wt');
  const full = sh('git', ['-C', o.repo, 'rev-parse', '--verify', `${o.ref}^{commit}`]).stdout.trim();
  console.log(`• Worktree ${wt} @ ${full.slice(0, 12)} (${o.zweig})`);
  sh('git', ['-C', o.repo, 'worktree', 'add', '--detach', wt, full]);
  let code = 0;
  try {
    const dvhub = path.join(wt, 'dvhub');
    console.log('• npm ci');
    sh('npm', ['ci', '--no-audit', '--no-fund'], { cwd: dvhub });

    console.log('• Selbstprüfung des Hooks');
    const self = sh(process.execPath, ['--test', path.join(HOOK, 'selftest.test.mjs')], {
      env: { ...process.env, DVHUB_VEC_ACORN_FROM: dvhub, NODE_OPTIONS: '' },
      allowFail: true,
    });
    const selfSum = /^# pass (\d+)$/m.exec(self.stdout)?.[1];
    if (self.status !== 0) throw new Error(`Selbstprüfung rot:\n${self.stdout.slice(-3000)}`);
    console.log(`  grün (${selfSum} Fälle)`);

    const files = o.nur || ['test', 'test/api', 'test/migrations'].flatMap((d) =>
      fs.readdirSync(path.join(dvhub, d)).filter((f) => f.endsWith('.test.js')).sort().map((f) => `${d}/${f}`));
    const baseEnv = { ...process.env, TMPDIR: tmp };
    delete baseEnv.NODE_OPTIONS;

    let ohne = null;
    if (o.vergleich) {
      console.log(`• Suite ohne Hook (${files.length} Dateien)`);
      ohne = suite(dvhub, files, o.timeout, baseEnv, path.join(work, 'ohne.tap'));
      console.log(`  ${fmt(ohne)} (${ohne.sekunden} s)`);
    }
    const raw = path.join(work, 'raw');
    console.log('• Suite mit Hook');
    const mitEnv = {
      ...baseEnv,
      // als file://-URL: Leerzeichen im Pfad zerlegten sonst NODE_OPTIONS (Codex 2b278af P2)
      NODE_OPTIONS: `--import=${pathToFileURL(path.join(HOOK, 'register.mjs')).href}`,
      DVHUB_VEC_DVHUB: dvhub,
      DVHUB_VEC_RAW: raw,
      DVHUB_VEC_MAX: String(o.max),
    };
    const mit = suite(dvhub, files, o.timeout, mitEnv, path.join(work, 'mit.tap'));
    console.log(`  ${fmt(mit)} (${mit.sekunden} s)`);
    let vergleich = 'nicht verglichen';
    if (ohne) {
      if (outcome(ohne) !== outcome(mit)) {
        console.log(`  ! volle Läufe weichen ab (Status ${ohne.status}/${mit.status}; ${ohne.laeufe.join(' + ')} | ${mit.laeufe.join(' + ')})`);
        console.log(`    ohne rot: ${ohne.bad.join(', ') || '–'}\n    mit rot:  ${mit.bad.join(', ') || '–'}`);
        const betroffen = [...new Set([...ohne.badFiles, ...mit.badFiles])].sort();
        // Nachlauf ohne Rohdateien (die Vektoren kommen nur aus dem vollen Lauf).
        const { DVHUB_VEC_RAW: _raw, ...mitOhneRaw } = mitEnv;
        const nach = betroffen.length ? rerunAlone(dvhub, betroffen, o.timeout, baseEnv, mitOhneRaw, work) : { gleich: false, zeilen: [] };
        for (const z of nach.zeilen) console.log(`    ${z}`);
        if (!nach.gleich) {
          console.log(`✗ Suite mit Hook weicht ab (auch einzeln). TAP: ${work}/ohne.tap, ${work}/mit.tap (Worktree bleibt)`);
          o.behalten = true;
          return 1;
        }
        vergleich = `gleich nach Einzel-Nachlauf (Last-Wackler: ${betroffen.join(', ')})`;
        console.log('  ✓ einzeln gleich: Abweichung war Parallel-Last, nicht der Hook');
      } else {
        vergleich = 'gleich';
        console.log('  ✓ gleiche Zahlen und gleiche roten Tests wie ohne Hook');
      }
    }

    console.log('• Zusammenführen und gegen das Original abspielen');
    const { mergeAndWrite } = await import('./merge.mjs');
    const modules = JSON.parse(fs.readFileSync(path.join(HOOK, 'modules.json'), 'utf8')).modules;
    for (const m of modules) if (!fs.existsSync(path.join(dvhub, m.id))) console.log(`  ! Modul fehlt am Stand: ${m.id}`);
    process.chdir(dvhub);
    const pin = {
      format: 'dvhub.vector/1',
      ref: full,
      zweig: o.zweig,
      node: process.version,
      n: o.max,
      hook: hookSha(),
      erzeugt: new Date().toISOString().slice(0, 10),
      suite_dateien: files.length,
      suite_mit_hook: fmt(mit),
      suite_ohne_hook: ohne ? fmt(ohne) : 'nicht verglichen',
      suite_vergleich: vergleich,
      suite_parallel: o.parallel ?? 'vorgabe',
    };
    const r = await mergeAndWrite({ rawDir: raw, outDir: o.out, dvhubDir: dvhub, modules, max: o.max, pin, reportPath: path.join(work, 'verworfen.jsonl') });
    console.log(`  ${r.total} Vektoren, ${r.report.length} beim Abspielen verworfen`);
    const why = new Map();
    for (const x of r.report) {
      const k = `${x.modul}#${x.fn}: ${String(x.why).replace(/\d+/g, 'N').slice(0, 90)}`;
      why.set(k, (why.get(k) || 0) + 1);
    }
    for (const [k, n] of [...why].sort((a, b) => b[1] - a[1]).slice(0, 15)) console.log(`    ${n}× ${k}`);
  } catch (e) {
    console.error(`✗ ${e?.message || e}`);
    code = 1;
  } finally {
    process.chdir(RS);
    if (o.behalten) {
      console.log(`• Worktree bleibt: ${wt} (entfernen: git -C ${o.repo} worktree remove --force ${wt})`);
    } else {
      sh('git', ['-C', o.repo, 'worktree', 'remove', '--force', wt], { allowFail: true });
      sh('git', ['-C', o.repo, 'worktree', 'prune'], { allowFail: true });
      fs.rmSync(work, { recursive: true, force: true });
      console.log('• Worktree entfernt');
    }
  }
  return code;
}

process.exitCode = await main();
