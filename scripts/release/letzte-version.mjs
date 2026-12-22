#!/usr/bin/env node
// letzte-version.mjs <dvhub-Ordner des veröffentlichten Stands> — schreibt
// dvhub/test/fixtures/letzte-version.json neu (Vergleich in
// dvhub/test/rueckweg-profile.test.js). Fällig, sobald Cargo.toml nach einem Release auf die nächste Version geht
// (der Test wird dann rot); mit dem Tag der veröffentlichten Version:
//   D=$(mktemp -d) && git archive vX.Y.Z dvhub Cargo.toml crates/dvhub-api/data | tar -x -C "$D" \
//     && node scripts/release/letzte-version.mjs "$D/dvhub"
// Ab 1.1 nimmt der Dienst (Rust) die obersten Schlüssel aus crates/dvhub-api/data/config-definition.json an,
// Version aus Cargo.toml; die Profile bleiben in dvhub/hersteller. Für ein 1.0.x (Node, ohne diese Datei)
// zusätzlich vorher: ln -s "$PWD/dvhub/node_modules" "$D/dvhub/node_modules"
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const dir = path.resolve(process.argv[2] || '');
const load = (f) => import(pathToFileURL(path.join(dir, f)).href);
const definition = path.join(dir, '..', 'crates', 'dvhub-api', 'data', 'config-definition.json');
let version;
let roots;
if (fs.existsSync(definition)) {
  version = /^version = "(\d+\.\d+\.\d+)"$/m.exec(fs.readFileSync(path.join(dir, '..', 'Cargo.toml'), 'utf8'))?.[1];
  if (!version) throw new Error('Cargo.toml: keine Release-Version X.Y.Z (nur veröffentlichte Stände)');
  roots = JSON.parse(fs.readFileSync(definition, 'utf8')).allowedConfigRoots;
} else {
  ({ version } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8')));
  roots = (await load('routes-api.js')).ALLOWED_CONFIG_ROOTS;
}
const manufacturers = fs.readdirSync(path.join(dir, 'hersteller'))
  .filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5)).sort();
const out = new URL('../../dvhub/test/fixtures/letzte-version.json', import.meta.url);
fs.writeFileSync(out, `${JSON.stringify({ version, roots: [...roots].sort(), manufacturers }, null, 2)}\n`);
console.log(`letzte-version.json: ${version}`);
process.exit(0);
