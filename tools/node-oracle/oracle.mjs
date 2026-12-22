#!/usr/bin/env node
// Node-Orakel für dvhub-config: lädt config.json-Fälle mit der echten Node-Referenz
// (loadConfigFile / saveConfigFile) und schreibt Golden-JSON.
//
//   node tools/node-oracle/oracle.mjs                     alle Fälle aus testdata/config/cases.json
//                                                         → testdata/config/golden/<name>.json
//   node tools/node-oracle/oracle.mjs --only <name>       nur einen Fall
//   node tools/node-oracle/oracle.mjs --single <config.json> --out <golden.json> [--manufacturer victron]
//                                                         eine einzelne Datei (z. B. Prod nach local/),
//                                                         gibt KEINE Werte aus
//
// Umgebung: DVHUB_NODE_REF (Pflicht: Ordner dvhub/ der gepinnten Referenz), DVHUB_ORACLE_NOW (feste Uhr, ISO;
// Vorgabe lib.mjs). Arbeitsdateien liegen unter $TMPDIR.
//
// Golden-Aufbau (siehe crates/dvhub-config/tests/golden.rs):
//   { case, now, nowMs, node, refCommit, throws,
//     load: { exists, valid, parseError, parseErrorKind, needsSetup, broken, brokenCopyPath, brokenFiles,
//             rawConfig, persistedConfig, effectiveConfig, warnings, manufacturerProfilePath,
//             manufacturerProfileError, hasManufacturerProfile },
//     save: { throws, code, brokenCopyPath, text, mode, backups, brokenFiles,
//             reload: {…wie load…, gleiche Teile als "=load"} },
//     saveOverwrite: nur wenn save mit CONFIG_BROKEN abbricht – derselbe Aufbau wie save, mit overwriteBroken }
// Pfade (auch manufacturerProfilePath, brokenCopyPath) sind relativ zum Verzeichnis der config.json; Pfade in
// Meldungen sind auf "<DIR>" gekürzt. brokenFiles: alle config.json.broken-* nach dem Schritt, mit Modus und
// ob der Inhalt der ursprünglichen config.json entspricht.

import fs from 'node:fs';
import path from 'node:path';
import { installFixedClock, REF, TESTDATA, PROFILE_DIR, refCommit, importRef, writeJson, mkTemp } from './lib.mjs';

const nowMs = installFixedClock();
const model = await importRef('config-model.js');

const args = process.argv.slice(2);
const opt = (name) => {
  const i = args.indexOf(name);
  return i >= 0 ? args[i + 1] : undefined;
};

function copyProfiles(destDir, profiles) {
  const herst = path.join(destDir, 'hersteller');
  fs.mkdirSync(herst, { recursive: true });
  if (profiles === undefined || profiles === 'all') {
    for (const f of fs.readdirSync(PROFILE_DIR)) {
      if (f.endsWith('.json')) fs.copyFileSync(path.join(PROFILE_DIR, f), path.join(herst, f));
    }
    return;
  }
  if (Array.isArray(profiles)) {
    for (const name of profiles) fs.copyFileSync(path.join(PROFILE_DIR, `${name}.json`), path.join(herst, `${name}.json`));
    return;
  }
  // { name: "relativer Pfad unter testdata/config" | "@<profilname>" }
  for (const [name, src] of Object.entries(profiles)) {
    const from = src.startsWith('@') ? path.join(PROFILE_DIR, `${src.slice(1)}.json`) : path.join(TESTDATA, src);
    fs.copyFileSync(from, path.join(herst, `${name}.json`));
  }
}

function parseErrorKind(parseError, configPath) {
  if (parseError == null) return null;
  if (parseError === 'config root must be an object') return 'root';
  if (parseError.startsWith('manufacturer profile error: ')) {
    const rest = parseError.slice('manufacturer profile error: '.length);
    if (rest === 'manufacturer profile root must be an object') return 'profile-root';
    // E1/C12 (feat/vcl-tor): ungültige Hersteller-ID, leere Profildatei.
    if (rest === 'manufacturer is not a valid profile id') return 'profile-id';
    if (rest === 'manufacturer profile is empty') return 'profile-empty';
    if (/^E[A-Z]+: /.test(rest)) return 'profile-io';
    return 'profile-syntax';
  }
  try {
    const text = fs.readFileSync(configPath, 'utf8');
    JSON.parse(text);
  } catch (e) {
    if (e instanceof SyntaxError) return 'syntax';
    return 'io';
  }
  return 'other';
}

function scrubDir(value, dir) {
  if (typeof value !== 'string') return value;
  return value.split(dir).join('<DIR>');
}

// Relativer Pfad oder null. Node liefert für eine ungültige Hersteller-ID manufacturerProfilePath = null
// (feat/vcl-tor, E1); path.relative(dir, null) warf hier früher (Abgleich 20.11. §1.2, oracle.mjs:90).
function relOrNull(dir, p) {
  return p == null ? null : path.relative(dir, p);
}

// Gesicherte kaputte Stände (config.json.broken-*, C3) mit Modus und Inhaltsvergleich zur Ausgangsdatei.
function brokenFiles(dir, original) {
  return fs.readdirSync(dir).filter((f) => f.startsWith('config.json.broken-')).sort().map((f) => {
    const full = path.join(dir, f);
    return {
      name: f,
      mode: (fs.statSync(full).mode & 0o777).toString(8),
      sameAsOriginal: original != null && fs.readFileSync(full).equals(original)
    };
  });
}

function snapshotLoad(res, dir, configPath, original) {
  return {
    exists: res.exists,
    valid: res.valid,
    parseError: scrubDir(res.parseError, dir),
    parseErrorKind: parseErrorKind(res.parseError, configPath),
    needsSetup: res.needsSetup,
    broken: res.broken,
    brokenCopyPath: relOrNull(dir, res.brokenCopyPath),
    brokenFiles: brokenFiles(dir, original),
    rawConfig: res.rawConfig,
    persistedConfig: res.persistedConfig,
    effectiveConfig: res.effectiveConfig,
    warnings: res.warnings,
    manufacturerProfilePath: relOrNull(dir, res.manufacturerProfilePath),
    manufacturerProfileError: scrubDir(res.manufacturerProfileError, dir),
    hasManufacturerProfile: res.manufacturerProfile != null
  };
}

// Speichern über die vorhandene Datei, Ergebnis wie oben; `options` geht an saveConfigFile.
function snapshotSave(work, configPath, raw, loadSnap, original, options) {
  const save = { throws: null, code: null, brokenCopyPath: null, text: null, mode: null, backups: [], reload: null };
  try {
    const reloaded = options ? model.saveConfigFile(configPath, raw, options) : model.saveConfigFile(configPath, raw);
    save.text = fs.readFileSync(configPath, 'utf8');
    save.mode = (fs.statSync(configPath).mode & 0o777).toString(8);
    save.reload = snapshotLoad(reloaded, work, configPath, original);
    // Platz sparen: Teile, die beim Neuladen gleich bleiben, als "=load" vermerken.
    for (const key of ['rawConfig', 'persistedConfig', 'effectiveConfig', 'warnings']) {
      if (JSON.stringify(save.reload[key]) === JSON.stringify(loadSnap[key])) save.reload[key] = '=load';
    }
  } catch (e) {
    save.throws = scrubDir(String(e?.message ?? e), work);
    save.code = e?.code ?? null;
    save.brokenCopyPath = relOrNull(work, e?.brokenCopyPath);
  }
  save.backups = fs.readdirSync(work).filter((f) => /^config\.backup-/.test(f)).sort();
  save.brokenFiles = brokenFiles(work, original);
  return save;
}

// Ein Fall: Arbeitsverzeichnis anlegen, laden, sparsam speichern (über die vorhandene Datei,
// mit Backup) und neu laden. Bricht das Speichern mit CONFIG_BROKEN ab, zusätzlich mit overwriteBroken.
function runCase({ name, configSource, isDir, profiles, manufacturerDirFiles }) {
  const work = mkTemp(`dvhub-oracle-${name.replace(/[^a-z0-9-]/gi, '_')}-`);
  try {
    const configPath = path.join(work, 'config.json');
    if (isDir) fs.mkdirSync(configPath);
    else if (configSource != null) fs.copyFileSync(configSource, configPath);
    copyProfiles(work, profiles);
    if (manufacturerDirFiles) for (const [n, from] of manufacturerDirFiles) fs.copyFileSync(from, path.join(work, 'hersteller', n));
    const original = configSource != null && !isDir ? fs.readFileSync(configPath) : null;

    const out = { case: name, now: new Date(nowMs).toISOString(), nowMs, node: process.version, refCommit: refCommit(), throws: null, load: null, save: null };
    let loaded;
    try {
      loaded = model.loadConfigFile(configPath);
    } catch (e) {
      out.throws = scrubDir(String(e?.message ?? e), work);
      return out;
    }
    out.load = snapshotLoad(loaded, work, configPath, original);
    out.save = snapshotSave(work, configPath, loaded.rawConfig, out.load, original);
    if (out.save.code === 'CONFIG_BROKEN') {
      out.saveOverwrite = snapshotSave(work, configPath, loaded.rawConfig, out.load, original, { overwriteBroken: true });
    }
    return out;
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
}

if (opt('--single')) {
  const src = path.resolve(opt('--single'));
  const dest = opt('--out');
  if (!dest) throw new Error('--out fehlt');
  const manufacturer = opt('--manufacturer');
  const res = runCase({
    name: path.basename(src, '.json'),
    configSource: src,
    profiles: manufacturer ? [manufacturer] : 'all'
  });
  writeJson(path.resolve(dest), res);
  // Bewusst keine Werte ausgeben (Prod-Config enthält Geheimnisse).
  const w = res.load ? res.load.warnings.length : '-';
  console.log(`${path.basename(dest)}: geschrieben (throws=${res.throws != null}, valid=${res.load?.valid}, warnings=${w})`);
  process.exit(0);
}

const casesFile = path.join(TESTDATA, 'cases.json');
const { cases } = JSON.parse(fs.readFileSync(casesFile, 'utf8'));
const goldenDir = path.resolve(opt('--out') || path.join(TESTDATA, 'golden'));
const only = opt('--only');
fs.mkdirSync(goldenDir, { recursive: true });

// Jede Datei unter fixtures/ ist ein Fall mit allen Profilen, außer cases.json sagt mehr.
const fixtureDir = path.join(TESTDATA, 'fixtures');
const byName = new Map();
for (const f of fs.readdirSync(fixtureDir).sort()) {
  if (!f.endsWith('.json')) continue;
  const name = f.slice(0, -'.json'.length);
  byName.set(name, { name, config: `fixtures/${f}` });
}
for (const c of cases) byName.set(c.name, { ...(byName.get(c.name) || {}), ...c });

let n = 0;
for (const c of byName.values()) {
  if (only && c.name !== only) continue;
  const res = runCase({
    name: c.name,
    configSource: c.config == null || c.dir ? null : path.join(TESTDATA, c.config),
    isDir: !!c.dir,
    profiles: c.profiles
  });
  res.spec = { config: c.config ?? null, dir: !!c.dir, profiles: c.profiles ?? 'all' };
  writeJson(path.join(goldenDir, `${c.name}.json`), res);
  n += 1;
  const status = res.throws != null ? `throws` : `valid=${res.load.valid} warnings=${res.load.warnings.length}`;
  console.log(`${c.name}: ${status}`);
}
console.log(`${n} Golden-Dateien nach ${path.relative(process.cwd(), goldenDir) || goldenDir} (Referenz ${REF})`);
