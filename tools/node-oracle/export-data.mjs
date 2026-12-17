#!/usr/bin/env node
// Erzeugt die „gemeinsame Quelle“ für crates/dvhub-config/data/ aus der Node-Referenz:
//   defaults.json   – createDefaultConfig()
//   fields.json     – getConfigDefinition().fields, nur was sanitizeRawConfig nutzt
//                     (path, type, min, max, empty, options[].value), Reihenfolge wie Node
//   constants.json  – REDACTED_PATHS, REDACTED, PROVIDER_NAMES, PRICE_BASES
//   timezones.json  – Zeitzonen-Namen, die Intl.DateTimeFormat in dieser Node-Fassung annimmt
//   SOURCE.txt      – Quell-Commit, Node-Version, SHA-256 je Datei
//
//   node tools/node-oracle/export-data.mjs          (Referenz per DVHUB_NODE_REF)

import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';
import { DATA_DIR, REF, refCommit, refBranch, refDirty, importRef, writeJson } from './lib.mjs';

const model = await importRef('config-model.js');
const redaction = await importRef('config-redaction.js');
const pricing = await importRef('services/tariff-provider/provider-pricing.js');

const defaults = model.createDefaultConfig();
const fields = model.getConfigDefinition().fields.map((f) => {
  const out = { path: f.path, type: f.type };
  if (f.min !== undefined) out.min = f.min;
  if (f.max !== undefined) out.max = f.max;
  if (f.empty !== undefined) out.empty = f.empty;
  if (Array.isArray(f.options)) out.options = f.options.map((o) => o.value);
  return out;
});

// Zeitzonen: Kandidaten aus Intl, /usr/share/zoneinfo und bekannten ICU-Altnamen; behalten wird,
// was Intl.DateTimeFormat annimmt (Vergleich in Rust ohne Groß-/Kleinschreibung, wie V8).
const accepts = (tz) => {
  try {
    // eslint-disable-next-line no-new
    new Intl.DateTimeFormat('en-CA', { timeZone: tz });
    return true;
  } catch {
    return false;
  }
};
const candidates = new Set(Intl.supportedValuesOf('timeZone'));
const zoneRoot = '/usr/share/zoneinfo';
const walk = (dir, prefix) => {
  let entries = [];
  try {
    entries = fs.readdirSync(dir, { withFileTypes: true });
  } catch {
    return;
  }
  for (const e of entries) {
    const name = prefix ? `${prefix}/${e.name}` : e.name;
    const full = path.join(dir, e.name);
    let isDir = e.isDirectory();
    if (e.isSymbolicLink()) {
      try { isDir = fs.statSync(full).isDirectory(); } catch { continue; }
    }
    if (isDir) walk(full, name);
    else candidates.add(name);
  }
};
walk(zoneRoot, '');
for (const s of ['AST4', 'AST4ADT', 'CST6', 'CST6CDT', 'EST5', 'EST5EDT', 'HST10', 'MST7', 'MST7MDT', 'PST8', 'PST8PDT', 'YST9', 'YST9YDT']) {
  candidates.add(`SystemV/${s}`);
}
for (let i = -14; i <= 14; i += 1) {
  candidates.add(`Etc/GMT${i < 0 ? '' : '+'}${i}`);
  candidates.add(`GMT${i < 0 ? '' : '+'}${i}`);
}
for (const s of ['UTC', 'GMT', 'UCT', 'Zulu', 'Universal', 'Greenwich', 'GMT0', 'GMT+0', 'GMT-0', 'Etc/GMT0', 'Etc/GMT+0', 'Etc/GMT-0']) candidates.add(s);
const timezones = [...candidates].filter((tz) => tz && !tz.includes('.') && accepts(tz)).sort();
// Stichproben für die Offset-Regel in Rust (tz.rs): ±HH, ±HHMM, ±HH:MM, HH ≤ 23, MM ≤ 59, auch U+2212.
const offsetProbe = {};
for (const s of ['+01', '+0100', '+01:00', '-05:30', '−01:00', '+23:59', '+24:00', '+23:60', '+1', '+010', '+01:5']) offsetProbe[s] = accepts(s);

const constants = {
  REDACTED: redaction.REDACTED,
  REDACTED_PATHS: [...redaction.REDACTED_PATHS],
  PROVIDER_NAMES: [...pricing.PROVIDER_NAMES],
  PRICE_BASES: [...pricing.PRICE_BASES],
  offsetProbe
};

fs.mkdirSync(DATA_DIR, { recursive: true });
const files = {
  'defaults.json': defaults,
  'fields.json': fields,
  'constants.json': constants,
  'timezones.json': timezones
};
const sums = [];
for (const [name, value] of Object.entries(files)) {
  const file = path.join(DATA_DIR, name);
  writeJson(file, value);
  sums.push(`${crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex')}  ${name}`);
}
const dirty = refDirty();
// Die Ref zählt, nicht der Ordner (Abgleich 20.11.: der Ordner aus SOURCE.txt stand später auf einem anderen Stand).
const source = [
  'Erzeugt von tools/node-oracle/export-data.mjs – NICHT von Hand ändern.',
  'Quelle: chloepriceless/dvhub, Ordner dvhub/ (Ordner selbst unerheblich, maßgeblich ist der Commit)',
  `Commit: ${refCommit()} (${refBranch()})${dirty ? ' – ACHTUNG: Arbeitskopie geändert' : ''}`,
  `Node: ${process.version}`,
  `Felder: ${fields.length}, Wurzelschlüssel Vorgaben: ${Object.keys(defaults).length}, Zeitzonen: ${timezones.length}`,
  '',
  'SHA-256:',
  ...sums,
  ''
].join('\n');
fs.writeFileSync(path.join(DATA_DIR, 'SOURCE.txt'), source);
process.stdout.write(source);
