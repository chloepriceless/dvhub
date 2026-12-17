#!/usr/bin/env node
// Gegencheck: von Rust geschriebene config.json mit Node laden und rawConfig mit dem Golden vergleichen.
//
//   node tools/node-oracle/check-rust-saved.mjs <dir>
//       <dir>/<fall>/config.json (+ hersteller/) – so legt crates/dvhub-config/tests/golden.rs sie
//       unter <CARGO_TARGET_TMPDIR>/rust-saved/ ab (Host: target-config/tmp/rust-saved)
//       Vergleich gegen testdata/config/golden/<fall>.json (save.reload.rawConfig)
//   node tools/node-oracle/check-rust-saved.mjs --prod
//       local/rust-saved/prod-config/config.json gegen local/golden/prod-config.golden.json,
//       gibt nur JSON-Pfade aus, nie Werte
//
// Exit 1 bei Abweichung.

import fs from 'node:fs';
import path from 'node:path';
import { installFixedClock, importRef, TESTDATA, REPO } from './lib.mjs';

const args = process.argv.slice(2);
const prod = args.includes('--prod');
const goldenFor = (name) => (prod
  ? path.join(REPO, 'local/golden/prod-config.golden.json')
  : path.join(TESTDATA, 'golden', `${name}.json`));
const dir = prod ? path.join(REPO, 'local/rust-saved') : path.resolve(args[0] || path.join(REPO, 'target-config/tmp/rust-saved'));

function diffPaths(a, b, p = '', out = []) {
  const ta = Array.isArray(a) ? 'array' : a === null ? 'null' : typeof a;
  const tb = Array.isArray(b) ? 'array' : b === null ? 'null' : typeof b;
  if (ta !== tb) { out.push(`${p}: Typ ${ta} / ${tb}`); return out; }
  if (ta === 'object') {
    for (const k of new Set([...Object.keys(a), ...Object.keys(b)])) {
      const q = p ? `${p}.${k}` : k;
      if (!(k in a)) out.push(`${q}: nur in Rust-Datei`);
      else if (!(k in b)) out.push(`${q}: fehlt in Rust-Datei`);
      else diffPaths(a[k], b[k], q, out);
    }
  } else if (ta === 'array') {
    if (a.length !== b.length) out.push(`${p}: Länge ${a.length} / ${b.length}`);
    for (let i = 0; i < Math.min(a.length, b.length); i += 1) diffPaths(a[i], b[i], `${p}[${i}]`, out);
  } else if (a !== b) {
    out.push(`${p}: Wert weicht ab`);
  }
  return out;
}

const fixtures = fs.readdirSync(dir).filter((n) => fs.existsSync(path.join(dir, n, 'config.json'))).sort();
let bad = 0;
let nowSet = false;
let model;
for (const name of fixtures) {
  const golden = JSON.parse(fs.readFileSync(goldenFor(name), 'utf8'));
  // Wo Node das Speichern verweigert (kaputte config.json, CONFIG_BROKEN), gibt es nichts gegenzuprüfen.
  if (golden.save?.throws != null) {
    bad += 1;
    console.log(`${name}: ABWEICHUNG (Node speichert hier nicht, Rust hat eine Datei abgelegt)`);
    continue;
  }
  if (!nowSet) {
    installFixedClock(new Date(golden.nowMs).toISOString());
    model = await importRef('config-model.js');
    nowSet = true;
  }
  const r = golden.save?.reload?.rawConfig;
  const want = r === '=load' ? golden.load.rawConfig : r;
  const res = model.loadConfigFile(path.join(dir, name, 'config.json'));
  const d = diffPaths(want, res.rawConfig);
  const textSame = fs.readFileSync(path.join(dir, name, 'config.json'), 'utf8') === golden.save?.text;
  if (d.length || !textSame) {
    bad += 1;
    console.log(`${name}: ABWEICHUNG${textSame ? '' : ' (Text ungleich)'}${d.length ? `\n  ${d.slice(0, 20).join('\n  ')}` : ''}`);
  }
}
console.log(`${fixtures.length - bad}/${fixtures.length} Rust-Dateien liefern in Node dasselbe rawConfig`);
process.exit(bad ? 1 : 0);
