// README (DVhub 1.1): Die genannten Installationswege, Dateien und Vorgaben gibt es wirklich.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
const read = (p) => fs.readFileSync(path.join(repoRoot, p), 'utf8');
const source = read('README.md');
// Nur der Installationsteil: außerhalb davon nennt die README auch Befehle zum Rückweg auf 1.0.x.
const install = /^## Installation\n([\s\S]*?)^## /m.exec(source)?.[1] ?? '';

test('README installation command references the main branch installer path', () => {
  const urls = [...source.matchAll(/https:\/\/raw\.githubusercontent\.com\/chloepriceless\/dvhub\/([^\s`")]+)/g)].map((m) => m[1]);
  assert.match(install, /curl -fsSL https:\/\/raw\.githubusercontent\.com\/chloepriceless\/dvhub\/main\/docker\/install\.sh \| bash/);
  for (const url of urls) {
    // Erlaubt: main und feste Release-Tags (Rückweg), nie ein Feature-Zweig; die Datei auf main muss es geben.
    const [ref, ...rest] = url.split('/');
    assert.match(ref, /^(main|v\d+\.\d+\.\d+)$/, url);
    if (ref === 'main') assert.ok(fs.existsSync(path.join(repoRoot, ...rest)), `${url}: Datei fehlt`);
  }
});

test('README: Dateien, Befehle und Dienstpfade der 1.1-Installation gibt es wirklich', () => {
  const has = (text, file, where) => {
    assert.ok(install.includes(text), `README, Installation: ${text}`);
    if (where) assert.ok(read(file).includes(where), `${file}: ${where}`);
    else assert.ok(fs.existsSync(path.join(repoRoot, file)), `${file} fehlt`);
  };
  has('docker compose -f docker/compose.yml --env-file docker/.env up -d', 'docker/compose.yml');
  has('docker/.env.example', 'docker/.env.example');
  has('packaging/install.sh <paket.tar.gz> --kanal stable --allowed-signers release-keys/allowed_signers', 'packaging/install.sh', '--allowed-signers');
  has('--kanal stable', 'packaging/install.sh', '--kanal');
  has('release-keys/allowed_signers', 'release-keys/allowed_signers');
  has('sudo apt install dvhub', 'packaging/deb/debian/control.in', 'Package: dvhub');
  has('dvhub-datenplatte', 'packaging/deb/dvhub-datenplatte');
  has('/usr/local/libexec/dvhub-release rollback', 'packaging/post-update.sh', '$LIBEXEC/dvhub-release');
  assert.ok(read('packaging/post-update.sh').includes('LIBEXEC=${DVHUB_LIBEXEC:-/usr/local/libexec}'));
  has('/opt/dvhub', 'packaging/install.sh', '/opt/dvhub');
  has('/etc/dvhub/config.json', 'packaging/install.sh', '/etc/dvhub');
  // Die Vorgaben, die die README nennt, stehen so in compose.yml.
  const compose = read('docker/compose.yml');
  const value = (key) => new RegExp(`\\$\\{${key}:-([^}]+)\\}`).exec(compose)?.[1];
  assert.ok(install.includes(`DVhub ${value('DVHUB_MEM_LIMIT')?.replace('m', ' MB')}, Datenbank ${value('DB_MEM_LIMIT')?.replace('m', ' MB')}`), 'Speichergrenzen');
  assert.ok(install.includes(`127.0.0.1:${value('DB_PORT')}`), 'DB-Port');
  // Kein Node-Startweg aus 1.0.x als Installationsanleitung.
  assert.doesNotMatch(install, /\/usr\/bin\/node|server\.js|dv-control-webapp/);
});

test('Docker-Doku beschreibt 1.1: kein EOS-Container, Umstieg von 1.0.x, nur vorhandene Befehle', () => {
  const docker = read('docker/README.md');
  const localnative = read('docker/eos-localnative/README.md');
  for (const [name, text] of [['docker/README.md', docker], ['docker/eos-localnative/README.md', localnative]]) {
    assert.match(text, /[Ss]eit DVhub 1\.1 gibt es keinen EOS-Container/, name);
    // Befehle, die einen EOS-Dienst der heutigen compose.yml voraussetzen.
    assert.doesNotMatch(text, /--profile eos|up -d eos|-f docker\/compose\.eos-localnative\.yml|exec dvhub node /, name);
    // Relative Verweise zeigen auf vorhandene Dateien.
    const dir = path.join(repoRoot, name, '..');
    for (const m of text.matchAll(/\]\((?!https?:|#)([^)#]+)/g)) assert.ok(fs.existsSync(path.join(dir, m[1])), `${name}: ${m[1]}`);
  }
  for (const word of ['compose.override.yml', 'services.eos', 'compose.eos-localnative.yml', 'COMPOSE_FILE', 'scripts/release/freigabe-1.1.sh']) {
    assert.ok(docker.includes(word), `docker/README.md: ${word}`);
  }
  const compose = read('docker/compose.yml');
  for (const key of ['DVHUB_MEM_LIMIT', 'DB_MEM_LIMIT']) {
    const value = new RegExp(`\\$\\{${key}:-(\\d+)m\\}`).exec(compose)?.[1];
    assert.ok(docker.includes(`${value} MB`), `docker/README.md: ${key} ${value} MB`);
  }
});

test('README: 1.0.x liegt im Tag v1.0.12, nicht in einem Zweig 1.0', () => {
  assert.doesNotMatch(source, /Zweig\s+(?:>\s+)?`1\.0`/);
  assert.match(source, /github\.com\/chloepriceless\/dvhub\/tree\/v1\.0\.12/);
});
