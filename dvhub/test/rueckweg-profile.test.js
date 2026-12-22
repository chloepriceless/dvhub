// test/rueckweg-profile.test.js — Rückweg auf die letzte veröffentlichte Version
// (fixtures/letzte-version.json, neu mit scripts/release/letzte-version.mjs):
//  1. Automatisch kommt kein oberster Schlüssel in config.json, den sie nicht
//     kennt — sonst lehnt sie nach einem Rückweg jedes Speichern ab.
//  2. Jedes mitgelieferte Profil ist unter seinem Dateinamen bekannt. Darauf
//     stützt sich die Prüfung vor einem Versionswechsel (dvhub-release.cjs und
//     services/update-profile-check.js): Profildatei da = Version kennt es.
// Nicht abgedeckt: Code, der im Betrieb selbst einen neuen Schlüssel schreibt.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFile, execFileSync } from 'node:child_process';
import { promisify } from 'node:util';
import { createDefaultConfig, getConfigDefinition, loadConfigFile, saveConfigFile } from '../config-model.js';
import { assertTargetKnowsProfile } from '../services/update-profile-check.js';

const HERE = import.meta.dirname;
const LAST = JSON.parse(fs.readFileSync(path.join(HERE, 'fixtures', 'letzte-version.json'), 'utf8'));
const PROFILES = path.join(HERE, '..', 'hersteller');
const SHIPPED = fs.readdirSync(PROFILES).filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5));

function box() {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rueckweg-'));
  fs.cpSync(PROFILES, path.join(dir, 'hersteller'), { recursive: true });
  return { dir, file: path.join(dir, 'config.json'), close: () => fs.rmSync(dir, { recursive: true, force: true }) };
}

// Die zuletzt veröffentlichte Version, die nicht die eigene ist. Eigene Version = Cargo.toml ohne -dev (seit 1.1
// maßgeblich; package.json ist der stehengebliebene Node-Stand). So stimmt der Vergleich vor und auf dem
// Release-Commit, wo CHANGELOG den eigenen Abschnitt schon führt, die Version aber noch nicht veröffentlicht ist.
function vergleichsVersion(cargoToml, changelog) {
  const own = /^version = "(\d+\.\d+\.\d+)(?:-dev)?"$/m.exec(cargoToml)?.[1];
  assert.ok(own, 'Cargo.toml nennt eine Version X.Y.Z oder X.Y.Z-dev');
  const released = [...changelog.matchAll(/^## \[(\d+\.\d+\.\d+)\]/gm)].map((m) => m[1]);
  return released.find((v) => v !== own);
}

test('Vergleichsversion: vor dem Release-Commit und auf ihm die vorige veröffentlichte', () => {
  const log = (stand) => `## [Unreleased]\n\n## [1.1.1] - ${stand}\n\n## [1.1.0] - 2026-12-21\n\n## [1.0.12] - 2026-12-01\n`;
  const cargo = (v) => `[workspace.package]\nversion = "${v}"\nrust-version = "1.99"\n`;
  assert.equal(vergleichsVersion(cargo('1.1.1-dev'), log('UNVERÖFFENTLICHT')), '1.1.0', 'vor dem Release-Commit');
  assert.equal(vergleichsVersion(cargo('1.1.1'), log('2027-01-05')), '1.1.0', 'Release-Commit');
  // Nächste Version ohne eigenen CHANGELOG-Abschnitt: die neueste genannte.
  assert.equal(vergleichsVersion(cargo('1.1.2-dev'), log('2027-01-05')), '1.1.1');
});

test('Vergleichsdatei: gültig und von der letzten veröffentlichten Version vor der eigenen', () => {
  assert.ok(Array.isArray(LAST.roots) && LAST.roots.length > 50 && LAST.roots.includes('epex'));
  assert.ok(Array.isArray(LAST.manufacturers) && LAST.manufacturers.includes('victron'));
  const root = path.join(HERE, '..', '..');
  const want = vergleichsVersion(fs.readFileSync(path.join(root, 'Cargo.toml'), 'utf8'), fs.readFileSync(path.join(root, 'CHANGELOG.md'), 'utf8'));
  assert.equal(LAST.version, want,
    `letzte-version.json ist von ${LAST.version}, verlangt ist ${want} — neu erzeugen: scripts/release/letzte-version.mjs (mit dem Tag v${want})`);
});

test('automatisch kommt kein oberster Schlüssel dazu, den die letzte Version nicht kennt', () => {
  const set = (p, v) => p.split('.').reduceRight((inner, key) => ({ [key]: inner }), v);
  const example = JSON.parse(fs.readFileSync(path.join(HERE, '..', 'config.example.json'), 'utf8'));
  const defaults = Object.fromEntries(Object.entries(createDefaultConfig()).filter(([k]) => LAST.roots.includes(k)));
  const inputs = [['leer', {}], ['Beispiel', example], ['Vorgaben', defaults]];
  for (const f of getConfigDefinition().fields) {
    if (!LAST.roots.includes(f.path.split('.')[0])) continue; // eigene Wahl eines neuen Schlüssels
    const values = f.options?.length ? f.options.map((o) => o.value) : f.type === 'boolean' ? [true, false] : [];
    for (const v of values) inputs.push([`${f.path}=${v}`, set(f.path, v)], [`Beispiel + ${f.path}=${v}`, { ...example, ...set(f.path, v) }]);
  }
  assert.ok(inputs.length > 400, `${inputs.length} Eingaben`);
  const b = box();
  try {
    for (const [name, input] of inputs) {
      fs.rmSync(b.file, { force: true });
      for (const f of fs.readdirSync(b.dir)) if (f.startsWith('config.backup-')) fs.rmSync(path.join(b.dir, f));
      // Erst laden wie beim Start, dann speichern — beides kann ergänzen.
      fs.writeFileSync(b.file, JSON.stringify(input));
      saveConfigFile(b.file, loadConfigFile(b.file).rawConfig);
      const unknown = Object.keys(JSON.parse(fs.readFileSync(b.file, 'utf8'))).filter((k) => !LAST.roots.includes(k));
      assert.deepEqual(unknown, [], `${name}: v${LAST.version} kennt ${unknown.join(', ')} nicht`);
    }
  } finally { b.close(); }
});

test('jedes mitgelieferte Profil lädt unter seinem Dateinamen', () => {
  const b = box();
  try {
    for (const id of SHIPPED) {
      fs.writeFileSync(b.file, JSON.stringify({ manufacturer: id, victron: { host: '192.0.2.1' } }));
      const l = loadConfigFile(b.file);
      assert.deepEqual([l.effectiveConfig.manufacturer, l.valid], [id, true], id);
    }
    assert.deepEqual(LAST.manufacturers.filter((id) => !SHIPPED.includes(id)), [], 'kein bekanntes Profil entfernt');
  } finally { b.close(); }
});

test('git: Ziel ohne das Profil wird abgelehnt, auch als neuerer Stand; unklar nur ein Stand, der den laufenden enthält', async () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-rueckweg-git-'));
  const g = (...a) => execFileSync('git', ['-c', 'user.name=t', '-c', 'user.email=t@example.invalid', '-c', 'commit.gpgsign=false', '-c', 'core.hooksPath=/dev/null', ...a], { cwd: root, encoding: 'utf8' }).trim();
  const git = (args) => promisify(execFile)('git', args, { cwd: root });
  const dir = path.join(root, 'dvhub', 'hersteller');
  const commit = (name, files, remove = []) => {
    fs.mkdirSync(dir, { recursive: true });
    for (const f of files) fs.writeFileSync(path.join(dir, `${f}.json`), '{}');
    for (const f of remove) fs.rmSync(path.join(dir, `${f}.json`));
    g('add', '-A'); g('commit', '-q', '--allow-empty', '-m', name);
    return g('rev-parse', 'HEAD');
  };
  try {
    g('init', '-q');
    const alt = commit('alt', ['victron', 'sungrow']);
    const jetzt = commit('jetzt', ['huawei-sun2000']);
    const neu = commit('neu', [], []);
    const ohne = commit('ohne', [], ['huawei-sun2000']);
    const unvollstaendig = commit('unvollständig', [], ['victron']);
    g('checkout', '-q', jetzt);
    const check = (ref, manufacturer, extra = {}) => assertTargetKnowsProfile({
      ref, git, repoRoot: root, appDir: path.join(root, 'dvhub'), loadedConfig: { broken: false, rawConfig: { manufacturer }, ...extra },
    }).then(() => 'ok', (e) => e.code);
    for (const m of [undefined, '', 'victron', 'sungrow']) assert.equal(await check(alt, m), 'ok', String(m));
    assert.equal(await check(alt, 'huawei-sun2000'), 'profile_unknown');
    assert.equal(await check(neu, 'huawei-sun2000'), 'ok');
    assert.equal(await check(ohne, 'huawei-sun2000'), 'profile_unknown', 'neuer, aber sicher ohne das Profil');
    assert.equal(await check(unvollstaendig, 'huawei-sun2000'), 'ok', 'unklar, enthält aber den laufenden Stand');
    for (const [ref, want] of [[alt, 'profile_unknown'], [neu, 'ok'], ['gibt-es-nicht', 'profile_unknown']]) {
      assert.equal(await check(ref, 'eigenes-profil'), want, `eigenes Profil, ${ref}`);
      assert.equal(await check(ref, 'victron', { broken: true }), want, `Config kaputt, ${ref}`);
    }
  } finally { fs.rmSync(root, { recursive: true, force: true }); }
});

test('git: vor jedem gewollten Checkout geprüft, nie beim automatischen Rückweg', () => {
  const lines = fs.readFileSync(path.join(HERE, '..', 'routes', 'admin-routes.js'), 'utf8').split('\n').map((l) => l.trim());
  const at = (re) => lines.flatMap((l, i) => (re.test(l) ? [i] : []));
  const checks = at(/await assertKnowsProfile\(/);
  const wanted = at(/updateHelper\(\['checkout-(main|tag|commit)'/).filter((i) => !/rollbackRev/.test(lines[i]));
  assert.equal(wanted.length, 6);
  assert.equal(checks.length, 4);
  // Update: direkt davor; Kanalwechsel: eine Prüfung vor allen dreien.
  for (const i of wanted.slice(0, 3)) assert.ok(checks.includes(i - 1), lines[i]);
  assert.ok(checks[3] > wanted[2] && checks[3] < wanted[3]);
  for (const i of at(/checkout-commit', rollbackRev/)) assert.ok(!checks.includes(i - 1));
});
