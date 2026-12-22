// test/docker-install-update.test.js — ../docker/install.sh als Update
// (2026-10-15, Christin: „ein Update auf die neue DVhub-Version bringt alles
// auf den neuesten Stand“). Ein zweiter Lauf behält die .env (Passwörter), zog
// aber die darin festgeschriebenen Versionen (EOS_TAG, TIMESCALE_TAG) nie nach.

import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';

const REPO = path.resolve(import.meta.dirname, '..', '..');

// Der Installer fragt vor jeder Änderung `docker compose config --format json`, welches DVhub-Image starten würde.
// Ersatz in der Form der echten Ausgabe: Image aus Umgebung bzw. .env im Arbeitsordner (Umgebung gewinnt).
const COMPOSE_CONFIG = `"compose config --format json")
    img="\${DVHUB_IMAGE:-$(sed -n 's/^DVHUB_IMAGE=//p' .env)}"; tag="\${DVHUB_TAG:-$(sed -n 's/^DVHUB_TAG=//p' .env)}"
    printf '{\\n  "name": "dvhub",\\n  "services": {\\n    "db": {\\n      "image": "timescale/timescaledb:x"\\n    },\\n    "dvhub": {\\n      "image": "%s:%s",\\n      "restart": "unless-stopped"\\n    }\\n  }\\n}\\n' \\
      "\${img:-docker.io/bikinibottomcapital/dvhub}" "\${tag:-latest}" ;;`;

function rig(envText, { raw = REPO } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-dinst-'));
  const bin = path.join(dir, 'bin');
  const inst = path.join(dir, 'inst');
  fs.mkdirSync(bin); fs.mkdirSync(inst);
  if (envText != null) fs.writeFileSync(path.join(inst, '.env'), envText);
  const log = path.join(dir, 'docker.log');
  // docker-Ersatz: compose version / config / pull / up / ps / inspect
  fs.writeFileSync(path.join(bin, 'docker'), `#!/usr/bin/env bash
echo "docker $*" >> ${log}
case "$*" in
  "compose version --short") echo "2.29.1" ;;
  ${COMPOSE_CONFIG}
  "compose ps -q dvhub") echo "cid1" ;;
  inspect*) echo "healthy" ;;
esac
exit 0
`);
  fs.chmodSync(path.join(bin, 'docker'), 0o755);
  const run = (extra = {}) => spawnSync('bash', [path.join(REPO, 'docker', 'install.sh'), '--dir', inst], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, DVHUB_REPO_RAW: `file://${raw}`, ...extra }, encoding: 'utf8',
  });
  const env = () => Object.fromEntries(fs.readFileSync(path.join(inst, '.env'), 'utf8').split('\n')
    .filter((l) => /^[A-Z_]+=/.test(l)).map((l) => [l.slice(0, l.indexOf('=')), l.slice(l.indexOf('=') + 1)]));
  return { dir, run, env, calls: () => fs.readFileSync(log, 'utf8').split('\n') };
}

const example = Object.fromEntries(fs.readFileSync(path.join(REPO, 'docker', '.env.example'), 'utf8').split('\n')
  .filter((l) => /^[A-Z_]+=/.test(l)).map((l) => [l.slice(0, l.indexOf('=')), l.slice(l.indexOf('=') + 1)]));

describe('docker/install.sh als Update', () => {
  it('alte Versionen werden auf die Vorgabe angehoben, Passwörter bleiben', () => {
    const r = rig('DB_ADMIN_PASSWORD=geheim1\nDVHUB_DB_PASSWORD=geheim2\nEOS_TAG=v0.4.0rc1\nTIMESCALE_TAG=2.25.2-pg17\nDVHUB_TAG=latest\n');
    try {
      const out = r.run();
      assert.equal(out.status, 0, out.stderr + out.stdout);
      const e = r.env();
      assert.equal(e.EOS_TAG, 'v0.4.0rc1', 'seit 1.1 gibt es keine EOS-Vorgabe — die Zeile bleibt für den Rückweg');
      assert.ok(example.TIMESCALE_TAG);
      assert.equal(e.TIMESCALE_TAG, example.TIMESCALE_TAG);
      assert.equal(e.DB_ADMIN_PASSWORD, 'geheim1');
      assert.equal(e.DVHUB_DB_PASSWORD, 'geheim2');
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
  });

  it('TimescaleDB wird nie abgesenkt und nicht über die PG-Hauptversion gewechselt', () => {
    for (const own of ['9.99.0-pg17', '2.25.2-pg16']) {
      const r = rig(`DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\nTIMESCALE_TAG=${own}\n`);
      try {
        assert.equal(r.run().status, 0);
        assert.equal(r.env().TIMESCALE_TAG, own, own);
      } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
    }
  });

  // 1.1 hat keinen EOS-Container: Der Wechsel von 1.0.x entfernt ihn (--remove-orphans), die EOS-Zeilen der .env
  // bleiben stehen, damit der Rückweg auf 1.0.x sie wieder vorfindet.
  it('Update von 1.0.x: EOS-Zeilen bleiben für den Rückweg, alter EOS-Container wird entfernt', () => {
    const eos = 'COMPOSE_PROFILES=eos\nEOS_REPO=https://github.com/Akkudoktor-EOS/EOS.git\nEOS_TAG=v0.4.0rc3\nEOS_MEM_LIMIT=320m\n';
    const r = rig(`DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\n${eos}TIMESCALE_TAG=${example.TIMESCALE_TAG}\n`);
    const envPath = path.join(r.dir, 'inst', '.env');
    fs.chmodSync(envPath, 0o600);
    try {
      const out = r.run();
      assert.equal(out.status, 0, out.stderr + out.stdout);
      assert.equal(fs.statSync(envPath).mode & 0o777, 0o600, '.env behält 600 (Passwörter)');
      assert.ok(fs.readFileSync(envPath, 'utf8').includes(eos), 'EOS-Zeilen unverändert');
      assert.equal(r.env().EOS_IMAGE_TAG, undefined);
      assert.ok(r.calls().includes('docker compose up -d --remove-orphans'));
      // zweiter Lauf: nichts mehr zu tun
      const first = fs.readFileSync(envPath, 'utf8');
      assert.equal(r.run().status, 0);
      assert.equal(fs.readFileSync(envPath, 'utf8'), first);
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
  });

  it('1.0.x-Tag in .env: Abbruch vor jeder Änderung', () => {
    const text = 'DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\nDVHUB_TAG=1.0.12\nTIMESCALE_TAG=2.25.2-pg17\n';
    const r = rig(text);
    try {
      const out = r.run();
      assert.notEqual(out.status, 0);
      assert.match(out.stderr, /1\.0\.12 \(1\.0\.x\) installiert dieser Installer nicht/);
      assert.equal(fs.readFileSync(path.join(r.dir, 'inst', '.env'), 'utf8'), text);
      assert.equal(fs.existsSync(path.join(r.dir, 'inst', 'compose.yml')), false);
      assert.deepEqual(r.calls().filter((l) => /compose (pull|up)/.test(l)), []);
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
  });

  it('Rückweg: Vorgabe ohne EOS_IMAGE_TAG → Zeile fällt weg, compose nimmt wieder EOS_TAG', () => {
    const raw = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-dinst-raw-'));
    fs.mkdirSync(path.join(raw, 'docker'));
    fs.copyFileSync(path.join(REPO, 'docker', 'compose.yml'), path.join(raw, 'docker', 'compose.yml'));
    fs.writeFileSync(path.join(raw, 'docker', '.env.example'), 'EOS_REPO=https://github.com/Akkudoktor-EOS/EOS.git\nEOS_TAG=v0.4.0rc3\n# EOS_IMAGE_TAG=0.4.0\n');
    const r = rig(`DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\nEOS_REPO=${example.EOS_REPO}\nEOS_TAG=${example.EOS_TAG}\nEOS_IMAGE_TAG=${example.EOS_IMAGE_TAG}\n`, { raw });
    try {
      const out = r.run();
      assert.equal(out.status, 0, out.stderr + out.stdout);
      const e = r.env();
      assert.equal(e.EOS_REPO, 'https://github.com/Akkudoktor-EOS/EOS.git');
      assert.equal(e.EOS_TAG, 'v0.4.0rc3');
      assert.equal(e.EOS_IMAGE_TAG, undefined);
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); fs.rmSync(raw, { recursive: true, force: true }); }
  });

  it('DVHUB_PIN_VERSIONS=1 → eigene Versionen bleiben', () => {
    const r = rig('DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\nDVHUB_PIN_VERSIONS=1\nEOS_TAG=v0.4.0rc1\nTIMESCALE_TAG=2.25.2-pg17\n');
    try {
      assert.equal(r.run().status, 0);
      assert.equal(r.env().EOS_TAG, 'v0.4.0rc1');
      assert.equal(r.env().EOS_IMAGE_TAG, undefined, 'kein Docker-Tag dazu — compose nimmt EOS_TAG');
      assert.equal(r.env().TIMESCALE_TAG, '2.25.2-pg17');
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
  });
});

// Speicher-Konzept S9 b (Christin 23.11.2026): alte, unbenannte Images der Suite nach dem Update entfernen.
function imageRig({ keep = false, healthy = true } = {}) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-dimg-'));
  const bin = path.join(dir, 'bin'); const inst = path.join(dir, 'inst');
  fs.mkdirSync(bin); fs.mkdirSync(inst);
  fs.writeFileSync(path.join(inst, '.env'), 'DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\n');
  if (keep) fs.writeFileSync(path.join(inst, '.keep-old-images'), '');
  const log = path.join(dir, 'docker.log'); const pulled = path.join(dir, 'pulled');
  // vor dem Pull laufen alt1 (jetzt ohne Namen), alt2 (behält einen Tag) und db1 (bleibt in Gebrauch).
  fs.writeFileSync(path.join(bin, 'docker'), `#!/usr/bin/env bash
echo "docker $*" >> ${log}
case "$*" in
  "compose version --short") echo "2.29.1" ;;
  ${COMPOSE_CONFIG}
  "compose pull") : > ${pulled} ;;
  "compose images -q") if [[ -f ${pulled} ]]; then printf 'neu1\\ndb1\\n'; else printf 'alt1\\nalt2\\ndb1\\n'; fi ;;
  "compose ps -q dvhub") echo "cid1" ;;
  "image inspect -f {{len .RepoTags}} alt1") echo 0 ;;
  "image inspect -f {{len .RepoTags}} alt2") echo 1 ;;
  "inspect --format {{.State.Health.Status}} cid1") echo ${healthy ? 'healthy' : 'starting'} ;;
esac
exit 0
`);
  fs.chmodSync(path.join(bin, 'docker'), 0o755);
  const run = (env = {}) => spawnSync('bash', [path.join(REPO, 'docker', 'install.sh'), '--dir', inst], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, DVHUB_REPO_RAW: `file://${REPO}`, ...env }, encoding: 'utf8', timeout: 20_000,
  });
  const removed = () => fs.readFileSync(log, 'utf8').split('\n').filter((l) => l.startsWith('docker image rm')).map((l) => l.split(' ').pop());
  return { dir, run, removed };
}

describe('docker/install.sh: alte Images aufräumen (S9 b)', () => {
  it('nach gesundem Update: nur das alte, unbenannte Image der Suite', () => {
    const r = imageRig();
    try {
      const out = r.run();
      assert.equal(out.status, 0, out.stderr + out.stdout);
      assert.deepEqual(r.removed(), ['alt1'], 'alt2 hat noch einen Namen, db1 läuft noch');
      assert.match(out.stdout, /Altes Image entfernt: alt1/);
    } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
  });
  it('abschaltbar (Datei oder Umgebungsvariable)', () => {
    for (const [opts, env] of [[{ keep: true }, {}], [{}, { DVHUB_KEEP_OLD_IMAGES: '1' }]]) {
      const r = imageRig(opts);
      try {
        assert.equal(r.run(env).status, 0);
        assert.deepEqual(r.removed(), []);
      } finally { fs.rmSync(r.dir, { recursive: true, force: true }); }
    }
  });
});

// Ein 1.0.x-Rest, der den alten EOS-Dienst anpasst oder wieder einschaltet: Abbruch vor jeder Änderung mit Datei,
// Eintrag und Abhilfe. Gelöscht oder umgeschrieben wird nichts.
describe('docker/install.sh: Reste des EOS-Containers aus 1.0.x', () => {
  const ENV = 'DB_ADMIN_PASSWORD=a\nDVHUB_DB_PASSWORD=b\n';
  const localnative = fs.readFileSync(path.join(REPO, 'docker', 'compose.eos-localnative.yml'), 'utf8');

  function attempt({ files = {}, envFile = ENV, env = {} }) {
    const r = rig(envFile);
    const inst = path.join(r.dir, 'inst');
    for (const [name, text] of Object.entries(files)) fs.writeFileSync(path.join(inst, name), text);
    const snapshot = () => Object.fromEntries(fs.readdirSync(inst).sort().map((f) => [f, fs.readFileSync(path.join(inst, f), 'utf8')]));
    const before = snapshot();
    const out = r.run(env);
    return { ...r, out, before, after: snapshot() };
  }

  function assertRefused(a, ...expected) {
    try {
      assert.notEqual(a.out.status, 0, a.out.stdout);
      for (const re of [/EOS rechnet seit 1\.1 in DVhub mit/, /[Nn]ichts geändert/, ...expected]) assert.match(a.out.stderr, re);
      assert.deepEqual(a.after, a.before, 'im Ordner ist nichts verändert');
      assert.deepEqual(a.calls().filter((l) => /compose (pull|up)/.test(l)), []);
    } finally { fs.rmSync(a.dir, { recursive: true, force: true }); }
  }

  function assertAccepted(a) {
    try {
      assert.equal(a.out.status, 0, a.out.stderr + a.out.stdout);
    } finally { fs.rmSync(a.dir, { recursive: true, force: true }); }
  }

  const onlyEos = 'services:\n  eos:\n    mem_limit: 400m\n';

  for (const name of ['compose.override.yml', 'compose.override.yaml', 'docker-compose.override.yml', 'docker-compose.override.yaml']) {
    it(`${name} passt nur den alten Dienst eos an`, () => {
      assertRefused(attempt({ files: { [name]: onlyEos } }), new RegExp(`/inst/${name.replaceAll('.', '\\.')}`), /services\.eos/);
    });
  }

  it('eos neben eigenen Anpassungen an dvhub (mit Kommentaren, 4er-Einzug)', () => {
    const text = '# meins\nservices: # Dienste\n    dvhub:\n        mem_limit: 256m\n    # alt\n    "eos":\n        environment:\n            X: "1"\n';
    assertRefused(attempt({ files: { 'compose.override.yml': text } }), /compose\.override\.yml/, /services\.eos/);
  });

  it('COMPOSE_FILE in .env bindet die compose.eos-localnative.yml ein', () => {
    const envFile = `${ENV}COMPOSE_FILE=compose.yml:compose.eos-localnative.yml\n`;
    assertRefused(attempt({ envFile, files: { 'compose.eos-localnative.yml': localnative } }),
      /\/inst\/\.env/, /COMPOSE_FILE/, /compose\.eos-localnative\.yml/);
  });

  it('COMPOSE_FILE aus der Umgebung bindet die compose.eos-localnative.yml ein', () => {
    assertRefused(attempt({ files: { 'compose.eos-localnative.yml': localnative }, env: { COMPOSE_FILE: 'compose.yml:compose.eos-localnative.yml' } }),
      /Umgebungsvariable COMPOSE_FILE/, /compose\.eos-localnative\.yml/);
  });

  it('die Überlagerung steckt unter anderem Namen in compose.override.yml', () => {
    assertRefused(attempt({ files: { 'compose.override.yml': localnative } }), /compose\.override\.yml/, /services\.eos/);
  });

  it('COMPOSE_FILE mit eigener Datei, die nur eos anpasst', () => {
    const envFile = `${ENV}COMPOSE_FILE="compose.yml:meins.yml"\n`;
    assertRefused(attempt({ envFile, files: { 'meins.yml': onlyEos } }), /\/inst\/meins\.yml/, /services\.eos/);
  });

  it('läuft weiter: Anpassungen ohne eos, eigener eos-Dienst mit Image, alte compose.yml, nicht eingebundene Datei', () => {
    assertAccepted(attempt({ files: { 'compose.override.yml': 'services:\n  dvhub:\n    mem_limit: 256m\n    environment:\n      eos: "x"\n' } }));
    assertAccepted(attempt({ files: { 'compose.override.yml': 'services:\n  eos:\n    image: beispiel.invalid/eigenes-eos:1\n' } }));
    // Die alte compose.yml von 1.0.x (mit eos) ersetzt der Installer selbst.
    assertAccepted(attempt({ envFile: `${ENV}COMPOSE_FILE=compose.yml\n`, files: { 'compose.yml': 'services:\n  eos:\n    mem_limit: 1m\n' } }));
    assertAccepted(attempt({ files: { 'compose.eos-localnative.yml': localnative } }));
    // Mit COMPOSE_FILE lädt compose keine compose.override.yml von selbst.
    assertAccepted(attempt({ envFile: `${ENV}COMPOSE_FILE=compose.yml\n`, files: { 'compose.override.yml': onlyEos } }));
  });
});
