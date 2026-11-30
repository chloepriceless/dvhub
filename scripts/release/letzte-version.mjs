#!/usr/bin/env node
// letzte-version.mjs <dvhub-Ordner des veröffentlichten Stands> — schreibt
// dvhub/test/fixtures/letzte-version.json neu (Vergleich in
// dvhub/test/rueckweg-profile.test.js). Nach jedem Release mit dem neuen Tag:
//   D=$(mktemp -d) && git archive vX.Y.Z dvhub | tar -x -C "$D" \
//     && ln -s "$PWD/dvhub/node_modules" "$D/dvhub/node_modules" \
//     && node scripts/release/letzte-version.mjs "$D/dvhub"
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const dir = path.resolve(process.argv[2] || '');
const load = (f) => import(pathToFileURL(path.join(dir, f)).href);
const { version } = JSON.parse(fs.readFileSync(path.join(dir, 'package.json'), 'utf8'));
const { ALLOWED_CONFIG_ROOTS } = await load('routes-api.js');
const manufacturers = fs.readdirSync(path.join(dir, 'hersteller'))
  .filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5)).sort();
const out = new URL('../../dvhub/test/fixtures/letzte-version.json', import.meta.url);
fs.writeFileSync(out, `${JSON.stringify({ version, roots: [...ALLOWED_CONFIG_ROOTS].sort(), manufacturers }, null, 2)}\n`);
console.log(`letzte-version.json: ${version}`);
process.exit(0);
