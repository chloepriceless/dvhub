// Einstieg: `node --import <dieser Ordner>/register.mjs test/<datei>.test.js` im Node-Worktree (dvhub/).
// Ausgabe: JSON nach $SG_TRACE_OUT (Spur je Test, siehe wrap-sungrow.mjs).
import { register } from 'node:module';
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const here = path.dirname(new URL(import.meta.url).pathname);
const dvhub = process.cwd();
const data = {
  WRAP: pathToFileURL(path.join(here, 'wrap-sungrow.mjs')).href,
  SHIM: pathToFileURL(path.join(here, 'shim-test.mjs')).href,
  SUNGROW: pathToFileURL(path.join(dvhub, 'services/inverter/sungrow.js')).href,
  TESTDIR: pathToFileURL(path.join(dvhub, 'test')).href + '/',
};
globalThis.__sgSungrowUrl = data.SUNGROW;

const tests = [];
let cur = null;
const loose = { name: '000 (ausserhalb eines Tests)', events: [] };
globalThis.__sgTrace = {
  begin(name) { cur = { name, events: [] }; tests.push(cur); },
  end() { cur = null; },
  test() { return cur || loose; },
};

process.on('exit', () => {
  const out = process.env.SG_TRACE_OUT;
  if (!out) return;
  const all = loose.events.length ? [loose, ...tests] : tests;
  fs.writeFileSync(out, JSON.stringify({ cfgBase: globalThis.__sgTrace.cfgBase ?? null, tests: all }));
});

register(pathToFileURL(path.join(here, 'hooks.mjs')).href, { data });
