import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

// dvhub/test/ -> repo root is two levels up.
const repoRoot = path.resolve(fileURLToPath(new URL('.', import.meta.url)), '../..');
const pkg = JSON.parse(fs.readFileSync(path.join(repoRoot, 'dvhub', 'package.json'), 'utf8'));
// Seit DVhub 1.1 ist die Cargo-Version maßgeblich (Pakete, Images, Tag; freigabe-1.1.sh setzt nur sie).
// dvhub/package.json ist die stehengebliebene Nummer des Node-Stands und kommt in keinem 1.1-Artefakt vor.
const cargo = fs.readFileSync(path.join(repoRoot, 'Cargo.toml'), 'utf8');
const version = /^version = "(\d+\.\d+\.\d+)(?:-[0-9A-Za-z.]+)?"$/m.exec(cargo)?.[1] ?? '';
const changelog = fs.readFileSync(path.join(repoRoot, 'CHANGELOG.md'), 'utf8');
const readme = fs.readFileSync(path.join(repoRoot, 'README.md'), 'utf8');

// Die Cargo-Version, der neueste CHANGELOG-Heading und das README müssen synchron sein. So bricht der Test
// bei jedem Bump, bei dem eins vergessen wurde.
//
// Zwei Zwischenstände sind erlaubt, jeweils nur genau eine Stelle über dem letzten Release:
//  - nächste Version in Arbeit (Einträge unter [Unreleased]): CHANGELOG und README nennen weiter das letzte;
//  - Release vorbereitet (Abschnitt „## [X.Y.Z] - UNVERÖFFENTLICHT“, Vorprüfung von freigabe-1.1.sh):
//    README nennt schon die neue Version.
const esc = (v) => v.replace(/\./g, '\\.');
const escapedVersion = () => esc(version);
const releases = [...changelog.matchAll(/^## \[(\d+)\.(\d+)\.(\d+)\] - \d{4}-\d{2}-\d{2}/gm)].map((m) => m.slice(1, 4).map(Number));
const cmp = (a, b) => a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
const newestRelease = releases.sort((a, b) => cmp(b, a))[0];
const unreleasedBody = (/^## \[Unreleased\][^\n]*\n([\s\S]*?)^## \[/m.exec(changelog) || [])[1] || '';
const parts = version.split('.').map(Number);
const isNextAfter = (v, r) => (v[0] === r[0] && v[1] === r[1] && v[2] === r[2] + 1)
  || (v[0] === r[0] && v[1] === r[1] + 1 && v[2] === 0)
  || (v[0] === r[0] + 1 && v[1] === 0 && v[2] === 0);
const pending = () => new RegExp(`^## \\[${escapedVersion()}\\] - UNVERÖFFENTLICHT$`, 'm').test(changelog) && isNextAfter(parts, newestRelease);
const inDevelopment = () => !!newestRelease && !pending() && /^\s*- /m.test(unreleasedBody) && isNextAfter(parts, newestRelease);

test('Cargo version has a matching CHANGELOG heading', () => {
  assert.match(version, /^\d+\.\d+\.\d+$/, 'Cargo.toml needs a semver version');
  if (inDevelopment()) return;   // nächste Version in Arbeit (siehe oben)
  assert.match(
    changelog,
    new RegExp(`^#+\\s*\\[?${escapedVersion()}`, 'm'),
    `CHANGELOG.md must contain a ${version} heading (oder: [Unreleased] mit Einträgen und Cargo genau eine Version über dem letzten Release)`
  );
});

test('Cargo läuft nach einem Release nicht über die nächste Version hinaus', () => {
  assert.ok(newestRelease, 'CHANGELOG nennt Releases');
  const exact = cmp(parts, newestRelease) === 0;
  assert.ok(exact || inDevelopment() || pending(), `Cargo ${version}: erwartet ${newestRelease.join('.')} oder die nächste Version mit Einträgen unter [Unreleased]`);
});

test('package.json keeps the chloepriceless/dvhub release-repo URL (DO NOT TOUCH)', () => {
  // Guards threat T-28-04: the version bump must not disturb repository.url.
  assert.match(
    pkg.repository?.url ?? '',
    /chloepriceless\/dvhub/,
    'repository.url must still point at the chloepriceless/dvhub release repo'
  );
});

test('README status badge advertises the Cargo version and drops the obsolete 0.8 note', () => {
  // In Arbeit (Cargo schon auf der nächsten Nummer): README nennt das letzte Release.
  const shown = inDevelopment() ? newestRelease.join('.') : version;
  assert.match(readme, new RegExp(`Version ${esc(shown)}`), `README must advertise Version ${shown}`);
  assert.doesNotMatch(readme, /bewusst als 0\.8 geführt/, 'README must no longer claim the build is deliberately 0.8');
});

test('README hat einen Abschnitt „Neu in <Version>“ für das gezeigte Release (Christin 09.12.2026: bei jedem Release mitdenken)', () => {
  // Gleiche Regel wie beim Badge: während die nächste Version in Arbeit ist, gilt das letzte Release.
  const shown = inDevelopment() ? newestRelease.join('.') : version;
  assert.match(readme, new RegExp(`^### Neu in ${esc(shown)}\\b`, 'm'),
    `README.md braucht unter „Funktionen“ einen Abschnitt „### Neu in ${shown}“ (Release-Checkliste: README mit nachziehen)`);
});
