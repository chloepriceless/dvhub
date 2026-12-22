// test/release-helper.test.js — Box-Seite der Release-Pakete: dvhub-release
// (docs/release-pakete.md). Argumentprüfung, Versionen, Signaturen (gut,
// verändert, falscher Schlüssel, Rotation), Index, und die Abläufe install /
// rollback / Rückweg bei schlechter Gesundheit / Abbruch beim Download /
// Umstellung git → Paket im Wegwerf-Wurzelordner mit lokalem HTTP-Server.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import http from 'node:http';
import { spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import { packTree, mergeIndex, sha256, createTar, gzipDeterministic, collectEntries } from '../scripts/release/lib/release-lib.mjs';

const repoRoot = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
const require = createRequire(import.meta.url);
const H = require(path.join(repoRoot, 'dvhub-release.cjs'));
const tmp = (p) => fs.mkdtempSync(path.join(os.tmpdir(), p));

// ── Argumente und Hilfsfunktionen ───────────────────────────────────────────

test('parseArgs: nur feste Aktionen mit geprüften Werten', () => {
  assert.deepEqual(H.parseArgs(['check', 'stable']), { action: 'check', channel: 'stable' });
  assert.deepEqual(H.parseArgs(['install', 'latest', 'dev']), { action: 'install', version: 'latest', channel: 'dev' });
  assert.deepEqual(H.parseArgs(['install', '1.0.8-dev.20261027162124.c7a245a1', 'dev']).version, '1.0.8-dev.20261027162124.c7a245a1');
  assert.deepEqual(H.parseArgs(['rollback']), { action: 'rollback' });
  assert.deepEqual(H.parseArgs(['status']), { action: 'status' });
  assert.deepEqual(H.parseArgs(['migrate', '--force']), { action: 'migrate', force: true });
  assert.deepEqual(H.parseArgs(['_job', 'install', '1.0.9', 'stable']), { action: '_job', job: 'install', version: '1.0.9', channel: 'stable' });
  const bad = [[], ['nix'], ['check'], ['check', 'beta'], ['check', 'stable', 'x'], ['install', '1.0.9'], ['install', 'v1.0.9', 'stable'],
    ['install', '1.0.9;id', 'stable'], ['install', '../../etc', 'stable'], ['install', `1.0.9-${'a'.repeat(80)}`, 'stable'],
    ['install', '1.0.9', 'stable', '--force'], ['rollback', '1.0.8'], ['status', '--json'], ['migrate', '--yes'], ['_job', 'rm'],
    ['install', '--help', 'stable']];
  for (const a of bad) {
    assert.throws(() => H.parseArgs(a), (e) => e instanceof H.Exit && e.exitCode === 2, a.join(' '));
  }
});

test('Versionen, Node-Bereich, Label, Architektur, Konfiguration, offizielles Repo', () => {
  assert.equal(H.compareVersions('1.0.10', '1.0.9'), 1);
  assert.equal(H.compareVersions('1.0.8-dev.2', '1.0.8-dev.10'), -1);
  assert.equal(H.compareVersions('1.0.8-dev.1', '1.0.8'), -1);
  assert.ok(H.satisfiesEngine('>=22.0.0', 'v22.23.3'));
  assert.ok(!H.satisfiesEngine('>=22.0.0', 'v20.18.0'));
  assert.ok(H.satisfiesEngine('^22.1.0', 'v22.4.0') && !H.satisfiesEngine('^22.1.0', 'v23.0.0'));
  assert.ok(H.satisfiesEngine('', 'v1.0.0'));
  assert.equal(H.versionFromLabel('v1.0.9+abc1234'), '1.0.9');
  assert.equal(H.versionFromLabel('v1.0.8-dev.20261027162124.c7a245a1'), '1.0.8-dev.20261027162124.c7a245a1');
  assert.equal(H.debArch('arm'), 'armhf');
  assert.equal(H.debArch('x64'), 'amd64');
  for (const u of ['https://github.com/chloepriceless/dvhub.git', 'https://github.com/chloepriceless/dvhub', 'git@github.com:chloepriceless/dvhub.git']) {
    assert.ok(H.OFFICIAL_REPO_RE.test(u), u);
  }
  for (const u of ['https://github.com/someone/dvhub.git', 'https://git.example/chloepriceless/dvhub.git', 'https://github.com/chloepriceless/dvhub-1.0.git', '/srv/dvhub.git']) {
    assert.ok(!H.OFFICIAL_REPO_RE.test(u), u);
  }
  const d = tmp('dvhub-conf-');
  try {
    fs.writeFileSync(path.join(d, 'c'), 'base_url=http://mirror.local/rel\nhealth_timeout_s=30\nevil=1\n# x\n');
    assert.deepEqual(H.readConf(path.join(d, 'c')), { base_url: 'http://mirror.local/rel', health_timeout_s: '30' });
    fs.writeFileSync(path.join(d, 'c'), 'base_url=file:///etc\n');
    assert.deepEqual(H.readConf(path.join(d, 'c')), {});
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
});

test('rewriteUnit: git-Pfade (auch v0.4-Unit) → current', () => {
  const s = { installDir: '/opt/dvhub' };
  const unit = '[Service]\nWorkingDirectory=/opt/dvhub/dvhub\nExecStartPre=-+/usr/bin/bash /opt/dvhub/post-update.sh\nExecStart=/usr/bin/node /opt/dvhub/dvhub/server.js\nEnvironment=X=1\n';
  assert.equal(H.rewriteUnit(s, unit), '[Service]\nWorkingDirectory=/opt/dvhub/current/dvhub\nExecStartPre=-+/usr/bin/bash /opt/dvhub/current/post-update.sh\nExecStart=/usr/bin/node /opt/dvhub/current/dvhub/server.js\nEnvironment=X=1\n');
  const old = 'WorkingDirectory=/opt/dvhub/dvhub\nExecStart=/usr/bin/node --experimental-sqlite /opt/dvhub/dvhub/server.js\n';
  assert.equal(H.rewriteUnit(s, old), 'WorkingDirectory=/opt/dvhub/current/dvhub\nExecStart=/usr/bin/node /opt/dvhub/current/dvhub/server.js\n');
});

test('verifyTree: zusätzliche, fehlende und veränderte Dateien fallen auf', () => {
  const d = tmp('dvhub-tree-');
  try {
    fs.writeFileSync(path.join(d, 'a.sh'), 'x');
    fs.chmodSync(path.join(d, 'a.sh'), 0o755);
    const manifest = { files: [{ path: 'a.sh', sha256: sha256(Buffer.from('x')), size: 1, mode: '0755' }] };
    H.verifyTree(d, manifest);
    fs.writeFileSync(path.join(d, 'extra'), '');
    assert.throws(() => H.verifyTree(d, manifest), /zusätzliche Datei/);
    fs.rmSync(path.join(d, 'extra'));
    fs.writeFileSync(path.join(d, 'a.sh'), 'y');
    assert.throws(() => H.verifyTree(d, manifest), /Prüfsumme/);
    fs.rmSync(path.join(d, 'a.sh'));
    assert.throws(() => H.verifyTree(d, manifest), /fehlt/);
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
});

// ── Prüfstand: Box im Wegwerf-Ordner, lokaler Server, Schlüssel ──────────────

function keypair(dir, name, namespaces = 'dvhub-release,dvhub-release-index') {
  const k = path.join(dir, name);
  assert.equal(spawnSync('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-C', name, '-f', k]).status, 0);
  return { key: k, line: `dvhub-release namespaces="${namespaces}" ${fs.readFileSync(`${k}.pub`, 'utf8').trim()}` };
}
// dev-Schlüssel (24.11.2026): Zeile nur mit den dev-Namensräumen, wie in release-keys/allowed_signers.
const DEV_NS = 'dvhub-release-dev,dvhub-release-index-dev';

function sign(file, key, ns) {
  fs.rmSync(`${file}.sig`, { force: true });
  const r = spawnSync('ssh-keygen', ['-Y', 'sign', '-q', '-f', key, '-n', ns, file], { encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
}

function makeRig() {
  const root = tmp('dvhub-rel-rig-');
  const pub = path.join(root, 'pub');
  const box = path.join(root, 'opt');
  const state = path.join(root, 'state');
  const etc = path.join(root, 'etc');
  for (const d of [pub, box, state, etc]) fs.mkdirSync(d, { recursive: true });
  const k1 = keypair(root, 'k1');
  const k2 = keypair(root, 'k2');
  const kd = keypair(root, 'kd', DEV_NS);
  const unitFile = path.join(root, 'dvhub.service');
  fs.writeFileSync(unitFile, 'Environment=DV_DATA_DIR=' + path.join(root, 'data') + '\n');
  const fakeBin = path.join(root, 'bin');
  fs.mkdirSync(fakeBin);
  const sysLog = path.join(root, 'systemctl.log');
  fs.writeFileSync(path.join(fakeBin, 'systemctl'), `#!/bin/sh\necho "$*" >> '${sysLog}'\ncase "$*" in *"is-active --quiet dvhub.service"*) exit 0;; is-active*) exit 3;; esac\nexit 0\n`, { mode: 0o755 });
  const runLog = path.join(root, 'systemd-run.log');
  fs.writeFileSync(path.join(fakeBin, 'systemd-run'), `#!/bin/sh\necho "$*" >> '${runLog}'\nexit 0\n`, { mode: 0o755 });

  const bad = new Set();
  const behaviour = { interruptOnce: new Set(), interruptAlways: new Set(), override: new Map() };
  const server = http.createServer((req, res) => {
    const u = new URL(req.url, 'http://x');
    if (u.pathname === '/health') {
      const cfgFile = path.join(root, 'config.json');
      const allowed = fs.existsSync(cfgFile) ? (JSON.parse(fs.readFileSync(cfgFile, 'utf8')).allowedHosts || []) : [];
      if (allowed.length && !allowed.includes(req.headers.host)) { res.writeHead(400); res.end('{"ok":false,"error":"host_not_allowed"}'); return; }
      let v = null;
      try { v = fs.readlinkSync(path.join(box, 'current')).replace(/^releases\//, ''); } catch { v = 'git'; }
      if (bad.has(v)) { res.writeHead(500); res.end('kaputt'); return; }
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: true, version: v === 'git' ? 'v0.9.0+deadbee' : `v${v}` }));
      return;
    }
    const file = path.join(pub, decodeURIComponent(u.pathname));
    if (!file.startsWith(pub) || !fs.existsSync(file)) { res.writeHead(404); res.end(); return; }
    let body = behaviour.override.get(u.pathname) || fs.readFileSync(file);
    const range = /^bytes=(\d+)-$/.exec(req.headers.range || '');
    const status = range ? 206 : 200;
    if (range) body = body.subarray(Number(range[1]));
    res.writeHead(status, { 'content-length': body.length });
    if (behaviour.interruptAlways.has(u.pathname) || (behaviour.interruptOnce.has(u.pathname) && !range)) {
      behaviour.interruptOnce.delete(u.pathname);
      res.write(body.subarray(0, Math.floor(body.length / 2)));
      setTimeout(() => res.destroy(), 20);
      return;
    }
    res.end(body);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => {
    const port = server.address().port;
    fs.writeFileSync(path.join(etc, 'release.conf'), `base_url=http://127.0.0.1:${port}\n`);
    const env = {
      DVHUB_RELEASE_TEST_INSTALL_DIR: box, DVHUB_RELEASE_TEST_STATE_DIR: state, DVHUB_RELEASE_TEST_ETC_DIR: etc,
      DVHUB_RELEASE_TEST_EUID: '0', DVHUB_RELEASE_TEST_ARCH: 'arm64', DVHUB_RELEASE_TEST_UNIT_FILE: unitFile,
      DVHUB_RELEASE_TEST_SYSTEMCTL: path.join(fakeBin, 'systemctl'), DVHUB_RELEASE_TEST_SYSTEMD_RUN: path.join(fakeBin, 'systemd-run'),
      DVHUB_RELEASE_TEST_HEALTH_URL: `http://127.0.0.1:${port}/health`, DVHUB_RELEASE_TEST_FAST: '1', DVHUB_RELEASE_TEST_HEALTH_TIMEOUT_S: '2',
      DVHUB_RELEASE_TEST_CONFIG_DIR: root, DVHUB_RELEASE_TEST_DROPIN_DIR: path.join(root, 'dvhub.service.d'),
    };
    const settings = () => H.settings(env);
    const trust = (...lines) => fs.writeFileSync(path.join(etc, 'allowed_signers'), `${lines.join('\n')}\n`);
    trust(k1.line);
    const indexes = {};

    // Paket bauen und veröffentlichen (wie publish-release.sh). dev seit dem
    // dev-Schlüssel: Paket dvhub-release-dev, index-dev-v2.json mit
    // dvhub-release-index-dev; die alte index-dev.json (Release-Schlüssel) nur
    // über indexName/ns/indexNs, wie bei der Brücke.
    const publish = ({ version, channel = 'stable', key = channel === 'dev' ? kd.key : k1.key, trustLines = null, arch = 'arm64', manifestArch = arch, indexKey = key,
      extraFiles = {}, ns = channel === 'dev' ? 'dvhub-release-dev' : 'dvhub-release', indexNs = channel === 'dev' ? 'dvhub-release-index-dev' : 'dvhub-release-index',
      indexName = channel === 'dev' ? 'index-dev-v2.json' : `index-${channel}.json`, tag: tagIn = null, freshIndex = false, manifestChannel = channel }) => {
      const tree = fs.mkdtempSync(path.join(root, 'tree-'));
      const w = (p, c, mode = 0o644) => { fs.mkdirSync(path.dirname(path.join(tree, p)), { recursive: true }); fs.writeFileSync(path.join(tree, p), c, { mode }); };
      w('dvhub/server.js', `// ${version}\n`);
      w('dvhub/package.json', JSON.stringify({ name: 'dvhub', version: version.split('-')[0] }));
      w('post-update.sh', `#!/usr/bin/env bash\necho "post-update ${version} INSTALL_DIR=$INSTALL_DIR" >> "$INSTALL_DIR/../post-update.log"\n`, 0o755);
      w('eos-provision.sh', '#!/usr/bin/env bash\n', 0o755);
      w(`only-in-${version}.txt`, version);
      if (trustLines) w('release-keys/allowed_signers', `${trustLines.join('\n')}\n`);
      for (const [p, c] of Object.entries(extraFiles)) w(p, c);
      const { gz } = packTree(tree, { mtime: 1700000000, meta: { name: 'dvhub', version, channel: manifestChannel, git_sha: 'a'.repeat(40), arch: manifestArch, node_engine: '>=18.0.0' } });
      fs.rmSync(tree, { recursive: true, force: true });
      const tag = tagIn || (channel === 'stable' ? `v${version}` : 'dev');
      const dir = path.join(pub, tag);
      fs.mkdirSync(dir, { recursive: true });
      const file = path.join(dir, `dvhub-${version}-${arch}.tar.gz`);
      fs.writeFileSync(file, gz);
      sign(file, key, ns);
      indexes[indexName] = mergeIndex(freshIndex ? null : indexes[indexName], { channel, release: { version, git_sha: 'a'.repeat(40), date: '2026-10-27T00:00:00Z', changes: [`Änderung ${version}`],
        artifacts: { [arch]: { url: `../${tag}/${path.basename(file)}`, sha256: sha256(gz), size: gz.length, sig: `../${tag}/${path.basename(file)}.sig` } } } });
      fs.mkdirSync(path.join(pub, 'channels'), { recursive: true });
      const idx = path.join(pub, 'channels', indexName);
      fs.writeFileSync(idx, JSON.stringify(indexes[indexName], null, 2));
      sign(idx, indexKey, indexNs);
      return { file, url: `/${tag}/${path.basename(file)}`, gz };
    };

    // Box mit installiertem Paket <version> (wie nach der Umstellung).
    const seed = (version, channel = 'stable', opts = {}) => {
      const { file } = publish({ version, channel, ...opts });
      const dest = path.join(box, 'releases', version);
      fs.mkdirSync(dest, { recursive: true });
      assert.equal(spawnSync('tar', ['-xzf', file, '-C', dest]).status, 0);
      fs.symlinkSync(`releases/${version}`, path.join(box, 'current'));
      H.reconcileLinks(settings());
      fs.writeFileSync(path.join(state, 'state.json'), JSON.stringify({ format: 1, current: version, previous: null, history: [{ version, result: 'ok' }] }));
    };

    // runWith: dieselbe Box mit einem anderen Helfer (z. B. dem Stand vor dem dev-Schlüssel).
    const runWith = async (Helper, ...argv) => {
      const out = [];
      const s = { ...Helper.settings(env), write: (c) => { out.push(String(c)); return true; } };
      const code = await Helper.main(argv, s).catch((e) => (e instanceof Helper.Exit ? e.exitCode : (out.push(e.message), 1)));
      return { code, out: out.join('') };
    };
    const run = (...argv) => runWith(H, ...argv);
    const status = () => JSON.parse(fs.readFileSync(path.join(state, 'status.json'), 'utf8'));
    const current = () => { try { return fs.readlinkSync(path.join(box, 'current')); } catch { return null; } };
    resolve({ root, pub, box, state, etc, k1, k2, kd, env, bad, behaviour, publish, seed, run, runWith, status, current, trust, settings, unitFile, runLog, sysLog,
      close: () => { server.close(); fs.rmSync(root, { recursive: true, force: true }); } });
  }));
}

// ── Abläufe ─────────────────────────────────────────────────────────────────

test('install, Kompatibilitäts-Links, check, rollback und Re-Install', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    const chk = await r.run('check', 'stable');
    assert.equal(chk.code, 0, chk.out);
    const c = JSON.parse(chk.out);
    assert.equal(c.mode, 'package');
    assert.equal(c.updateAvailable, true);
    assert.equal(c.latest.version, '1.0.1');
    assert.deepEqual(c.changelog, ['1.0.1: Änderung 1.0.1']);

    const inst = await r.run('install', 'latest', 'stable');
    assert.equal(inst.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
    assert.equal(r.status().state, 'ok');
    assert.equal(fs.readlinkSync(path.join(r.box, 'dvhub')), 'current/dvhub');
    assert.equal(fs.readlinkSync(path.join(r.box, 'post-update.sh')), 'current/post-update.sh');
    assert.ok(fs.existsSync(path.join(r.box, 'only-in-1.0.1.txt')));
    assert.ok(!fs.existsSync(path.join(r.box, 'only-in-1.0.0.txt')) && !isLink(path.join(r.box, 'only-in-1.0.0.txt')), 'tote Links weg');
    assert.match(fs.readFileSync(path.join(r.root, 'post-update.log'), 'utf8'), new RegExp(`post-update 1.0.1 INSTALL_DIR=${r.box}`));
    assert.match(fs.readFileSync(r.sysLog, 'utf8'), /restart dvhub\.service/);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.current, '1.0.1');
    assert.equal(st.previous, '1.0.0');
    assert.equal(st.pending, null);
    assert.equal(fs.readdirSync(path.join(r.state, 'staging')).filter((f) => f.endsWith('.tar.gz')).length, 0, 'Staging aufgeräumt');

    assert.equal((await r.run('check', 'stable')).out.includes('"updateAvailable":false'), true);
    assert.equal((await r.run('install', '1.0.0', 'stable')).code, 3, 'kein Downgrade per install');

    const rb = await r.run('rollback');
    assert.equal(rb.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.0');
    assert.equal(JSON.parse((await r.run('status')).out).previous, '1.0.1');
    const again = await r.run('rollback');
    assert.equal(again.code, 0);
    assert.equal(r.current(), 'releases/1.0.1', 'rollback wechselt hin und her');
  } finally { r.close(); }
});

test('Negativ: verändertes Paket, falsche Paket-Signatur, falsche Index-Signatur, falsche Architektur', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const p = r.publish({ version: '1.0.1' });
    const tampered = Buffer.from(p.gz);
    tampered[tampered.length - 100] ^= 0xff;
    r.behaviour.override.set(p.url, tampered);
    let res = await r.run('install', 'latest', 'stable');
    assert.notEqual(res.code, 0);
    assert.match(r.status().message, /Prüfsumme/);
    assert.equal(r.current(), 'releases/1.0.0');
    assert.ok(!fs.existsSync(path.join(r.box, 'releases/1.0.1')));
    r.behaviour.override.clear();

    r.publish({ version: '1.0.2', key: r.k2.key });
    res = await r.run('install', 'latest', 'stable');
    assert.notEqual(res.code, 0);
    assert.match(r.status().message, /Signatur ungültig/);
    assert.equal(r.current(), 'releases/1.0.0');

    r.publish({ version: '1.0.3', indexKey: r.k2.key });
    res = await r.run('check', 'stable');
    assert.notEqual(res.code, 0);

    r.publish({ version: '1.0.4', manifestArch: 'amd64' });
    res = await r.run('install', 'latest', 'stable');
    assert.notEqual(res.code, 0);
    assert.match(r.status().message, /Paket für amd64/);
    assert.equal(r.current(), 'releases/1.0.0');

    r.trust('# kein Schlüssel');
    res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 3);
    assert.match(r.status().message, /kein Release-Schlüssel/);
  } finally { r.close(); }
});

test('Negativ: neue Version nicht gesund → automatisch zurück, Release-Ordner weg', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    r.bad.add('1.0.1');
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 1);
    assert.equal(r.status().state, 'rolled_back');
    assert.equal(r.current(), 'releases/1.0.0');
    assert.ok(!fs.existsSync(path.join(r.box, 'releases/1.0.1')));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.current, '1.0.0');
    assert.equal(st.pending, null);
    assert.equal(st.history.at(-1).result, 'rolled_back');
  } finally { r.close(); }
});

test('Negativ: Download bricht ab — einmal (setzt fort) und immer (sauber gescheitert)', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const p = r.publish({ version: '1.0.1' });
    r.behaviour.interruptOnce.add(p.url);
    let res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
    assert.ok(r.status().log.some((l) => /Download-Versuch 1\/3/.test(l)));

    const p2 = r.publish({ version: '1.0.2' });
    r.behaviour.interruptAlways.add(p2.url);
    res = await r.run('install', 'latest', 'stable');
    assert.notEqual(res.code, 0);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /Download/);
    assert.equal(r.current(), 'releases/1.0.1');
    r.behaviour.interruptAlways.clear();
    res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 0, 'nächster Versuch klappt');
  } finally { r.close(); }
});

test('Schlüsselrotation: neuer Schlüssel kommt mit einem Paket des alten, alter geht danach', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1', key: r.k1.key, trustLines: [r.k1.line, r.k2.line] });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    const trusted = fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8');
    assert.ok(trusted.includes(r.k1.line) && trusted.includes(r.k2.line));

    r.publish({ version: '1.0.2', key: r.k2.key, indexKey: r.k2.key, trustLines: [r.k2.line] });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    assert.ok(!fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8').includes(r.k1.line), 'alter Schlüssel entfernt');

    r.publish({ version: '1.0.3', key: r.k1.key, indexKey: r.k2.key });
    const res = await r.run('install', 'latest', 'stable');
    assert.notEqual(res.code, 0);
    assert.match(r.status().message, /Signatur ungültig/);

    // Rückweg auf ein Paket mit älterer Vertrauensdatei ändert das Vertrauen nicht.
    assert.equal((await r.run('rollback')).code, 0);
    assert.ok(!fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8').includes(r.k1.line));
  } finally { r.close(); }
});

test('Aufräumen: Vorgabe zwei Releases (aktuell + vorig), keep_releases in release.conf', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    for (const v of ['1.0.1', '1.0.2', '1.0.3']) {
      r.publish({ version: v });
      assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    }
    assert.deepEqual(fs.readdirSync(path.join(r.box, 'releases')).sort(), ['1.0.2', '1.0.3']);
    fs.appendFileSync(path.join(r.etc, 'release.conf'), 'keep_releases=3\n');
    for (const v of ['1.0.4', '1.0.5']) {
      r.publish({ version: v });
      assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    }
    assert.deepEqual(fs.readdirSync(path.join(r.box, 'releases')).sort(), ['1.0.3', '1.0.4', '1.0.5']);
  } finally { r.close(); }
});

// ── Umstellung git → Paket ──────────────────────────────────────────────────

function gitBox(r, { origin = 'https://github.com/chloepriceless/dvhub.git' } = {}) {
  const w = (p, c, mode = 0o644) => { fs.mkdirSync(path.dirname(path.join(r.box, p)), { recursive: true }); fs.writeFileSync(path.join(r.box, p), c, { mode }); };
  w('dvhub/server.js', '// git\n');
  w('dvhub/package.json', JSON.stringify({ name: 'dvhub', version: '0.9.0' }));
  w('post-update.sh', '#!/usr/bin/env bash\n', 0o755);
  w('install.sh', '#!/usr/bin/env bash\n', 0o755);
  w('docs/x.md', 'doku\n');
  w('.gitignore', '/eos-venv/\n/bin/\n/dvhub/node_modules/\n');
  const g = (...a) => { const x = spawnSync('git', a, { cwd: r.box, encoding: 'utf8', env: { ...process.env, GIT_AUTHOR_DATE: '2026-10-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-10-01T00:00:00Z' } }); assert.equal(x.status, 0, x.stderr); return x.stdout.trim(); };
  g('init', '-q');
  g('add', '-A');
  g('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '-m', 'git-stand');
  g('remote', 'add', 'origin', origin);
  w('eos-venv/bin/python', 'venv\n');
  w('bin/dvhub-eebus', 'bin\n', 0o755);
  w('dvhub/node_modules/x/index.js', 'alt\n');
  w('.npm-install-hash', 'abc\n');
  const unit = `[Service]\nWorkingDirectory=${r.box}/dvhub\nExecStartPre=-+/usr/bin/bash ${r.box}/post-update.sh\nExecStart=/usr/bin/node ${r.box}/dvhub/server.js\nEnvironment=DV_DATA_DIR=${r.root}/data\n`;
  fs.writeFileSync(r.unitFile, unit);
  return { unit, g };
}

test('Umstellung git → Paket: Checkout nach .legacy-git, Links, Unit, Zustand bleibt', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    const { unit } = gitBox(r);
    r.publish({ version: '1.0.1', trustLines: [r.k1.line] });
    const res = await r.run('migrate');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
    for (const n of ['dvhub', 'post-update.sh', 'eos-provision.sh']) assert.equal(fs.readlinkSync(path.join(r.box, n)), `current/${n}`);
    for (const n of ['.git', 'install.sh', 'docs', 'dvhub/node_modules/x/index.js']) assert.ok(fs.existsSync(path.join(r.box, '.legacy-git', n)), n);
    assert.ok(!fs.existsSync(path.join(r.box, 'install.sh')) && !fs.existsSync(path.join(r.box, 'docs')));
    for (const n of ['eos-venv/bin/python', 'bin/dvhub-eebus', '.npm-install-hash']) assert.ok(fs.existsSync(path.join(r.box, n)), `Zustand bleibt: ${n}`);
    const u = fs.readFileSync(r.unitFile, 'utf8');
    assert.match(u, new RegExp(`ExecStart=/usr/bin/node ${r.box}/current/dvhub/server.js`));
    assert.match(u, new RegExp(`WorkingDirectory=${r.box}/current/dvhub`));
    assert.equal(fs.readFileSync(path.join(r.state, 'dvhub.service.git-backup'), 'utf8'), unit);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.current, '1.0.1');
    assert.equal(st.legacy.version, '0.9.0');
    assert.equal(st.migration, null);

    // Nächstes Paket-Update entfernt den alten Checkout.
    r.publish({ version: '1.0.2' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    assert.ok(!fs.existsSync(path.join(r.box, '.legacy-git')));
  } finally { r.close(); }
});

test('Umstellung scheitert an der Gesundheit → git-Checkout, Unit und Dateien wie vorher', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    const { unit, g } = gitBox(r);
    const before = g('ls-files').split('\n').sort();
    r.publish({ version: '1.0.1' });
    r.bad.add('1.0.1');
    const res = await r.run('migrate');
    assert.equal(res.code, 1);
    assert.equal(r.status().state, 'rolled_back');
    assert.equal(r.current(), null);
    assert.equal(fs.readFileSync(r.unitFile, 'utf8'), unit);
    assert.ok(fs.statSync(path.join(r.box, 'dvhub')).isDirectory() && !isLink(path.join(r.box, 'dvhub')));
    assert.deepEqual(g('ls-files').split('\n').sort(), before);
    assert.equal(g('status', '--porcelain', '--untracked-files=no'), '');
    assert.ok(!fs.existsSync(path.join(r.box, 'releases/1.0.1')));
    assert.ok(!fs.existsSync(path.join(r.box, 'eos-provision.sh')), 'keine Links übrig');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migrate.attempts, 1);
    assert.equal(st.migration, null);
  } finally { r.close(); }
});

test('Umstellung unterbleibt: eigenes Repo, lokale Änderungen, kein Schlüssel, Opt-out; --force geht', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    const { g } = gitBox(r, { origin: 'https://git.example/fork/dvhub.git' });
    r.publish({ version: '1.0.1' });
    let res = await r.run('migrate');
    assert.equal(res.code, 0);
    assert.equal(r.status().reason, 'custom_repo');
    assert.equal(r.current(), null);
    g('remote', 'set-url', 'origin', 'https://github.com/chloepriceless/dvhub.git');
    fs.appendFileSync(path.join(r.box, 'install.sh'), '# lokal\n');
    res = await r.run('migrate');
    assert.equal(r.status().reason, 'local_changes');
    g('checkout', '--', 'install.sh');
    fs.mkdirSync(path.join(r.root, 'data'), { recursive: true });
    fs.writeFileSync(path.join(r.root, 'data', '.no-release-packages'), '');
    res = await r.run('migrate');
    assert.equal(r.status().reason, 'opt_out');
    fs.rmSync(path.join(r.root, 'data', '.no-release-packages'));
    r.trust('# leer');
    res = await r.run('migrate');
    assert.equal(r.status().reason, 'no_release_key');
    r.trust(r.k1.line);
    g('remote', 'set-url', 'origin', 'https://git.example/fork/dvhub.git');
    res = await r.run('migrate', '--force');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
  } finally { r.close(); }
});

test('boot-hook: plant die Umstellung einmal, wiederholt frühestens nach 24 h; setzt Unterbrochenes fort', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    r.publish({ version: '1.0.1' });
    let res = await r.run('boot-hook');
    assert.equal(res.code, 0);
    assert.match(res.out, /in 120 s geplant/);
    assert.match(fs.readFileSync(r.runLog, 'utf8'), /--unit=dvhub-release-migrate .*--on-active=120s .*_job migrate/);
    const st = { format: 1, migrate: { attempts: 1, last_attempt: Math.floor(Date.now() / 1000) } };
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(st));
    res = await r.run('boot-hook');
    assert.match(res.out, /nach 24 h/);

    // Paket-Box mit liegengebliebenem Auftrag (anderer Start) → Fortsetzung.
    fs.rmSync(path.join(r.box, '.git'), { recursive: true, force: true });
    const seedState = { format: 1, current: '1.0.1', pending: { op: 'install', version: '1.0.2', previous: '1.0.1', boot_id: 'anderer-start' } };
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(seedState));
    res = await r.run('boot-hook');
    assert.match(res.out, /Fortsetzung/);
    assert.match(fs.readFileSync(r.runLog, 'utf8'), /--unit=dvhub-release-resume .*_job resume/);
  } finally { r.close(); }
});

test('resume: unterbrochenes Update — gesund wird bestätigt, sonst zurück', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0);
    // Simulierter Stromausfall nach dem Umschalten auf 1.0.2, vor der Prüfung.
    const p = r.publish({ version: '1.0.2' });
    const dest = path.join(r.box, 'releases', '1.0.2');
    fs.mkdirSync(dest);
    assert.equal(spawnSync('tar', ['-xzf', p.file, '-C', dest]).status, 0);
    H.switchCurrent(r.settings(), '1.0.2');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    st.pending = { op: 'install', version: '1.0.2', previous: '1.0.1', boot_id: 'x' };
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(st));
    r.bad.add('1.0.2');
    assert.equal((await r.run('_job', 'resume')).code, 1);
    assert.equal(r.current(), 'releases/1.0.1');
    assert.equal(JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8')).pending, null);
  } finally { r.close(); }
});

// ── Befunde der Codex-Gegenprüfung 67ade305 ─────────────────────────────────

test('Gesundheitsprüfung schickt einen erlaubten Host (allowedHosts gesetzt)', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    fs.writeFileSync(path.join(r.root, 'config.json'), JSON.stringify({ httpPort: 8080, allowedHosts: ['dvhub.example.org:8080'] }));
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
  } finally { r.close(); }
});

test('gleichzeitige Prüfungen teilen sich keine Index-Dateien', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    const all = await Promise.all(Array.from({ length: 6 }, () => r.run('check', 'stable')));
    for (const x of all) assert.equal(x.code, 0, x.out);
    assert.deepEqual(fs.readdirSync(path.join(r.state, 'staging')), [], 'nichts liegen geblieben');
  } finally { r.close(); }
});

test('resume bestätigt ein unterbrochenes Update vollständig (Vertrauensdatei übernommen)', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const p = r.publish({ version: '1.0.1', trustLines: [r.k1.line, r.k2.line] });
    const dest = path.join(r.box, 'releases', '1.0.1');
    fs.mkdirSync(dest);
    assert.equal(spawnSync('tar', ['-xzf', p.file, '-C', dest]).status, 0);
    H.switchCurrent(r.settings(), '1.0.1');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    st.pending = { op: 'install', version: '1.0.1', previous: '1.0.0', boot_id: 'x' };
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(st));
    assert.equal((await r.run('_job', 'resume')).code, 0, JSON.stringify(r.status()));
    assert.ok(fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8').includes(r.k2.line), 'neuer Schlüssel übernommen');
    assert.equal(JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8')).trust_version, '1.0.1');
  } finally { r.close(); }
});

test('Umstellung: Commit des Pakets älter als der Checkout → nicht ohne --force', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    // publish() datiert das Paket auf 2026-10-27; der Checkout ist neuer.
    const g = (...a) => spawnSync('git', a, { cwd: r.box, encoding: 'utf8', env: { ...process.env, GIT_COMMITTER_DATE: '2026-12-01T00:00:00Z', GIT_AUTHOR_DATE: '2026-12-01T00:00:00Z' } });
    assert.equal(g('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '--allow-empty', '-m', 'neuer').status, 0);
    r.publish({ version: '1.0.1' });
    let res = await r.run('migrate');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.status().state, 'skipped');
    assert.equal(r.status().reason, 'package_older');
    assert.match(r.status().message, /älter/);
    assert.equal(r.current(), null);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migrate.attempts || 0, 0, 'Warten ist kein Fehlversuch');
    assert.match((await r.run('boot-hook')).out, /nächste Prüfung in 6 h/);
    res = await r.run('migrate', '--force');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
  } finally { r.close(); }
});

test('Umstellung: Stromausfall mitten im Verschieben → recover stellt den git-Stand her', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    const { unit, g } = gitBox(r);
    const before = g('ls-files').split('\n').sort();
    r.publish({ version: '1.0.1' });
    // Zustand wie nach einem Abbruch: Release entpackt, current gesetzt,
    // dvhub schon verschoben und verlinkt, post-update.sh verschoben, aber
    // noch ohne Verweis — und vor dem Journal-Eintrag „erledigt“.
    const dest = path.join(r.box, 'releases', '1.0.1');
    fs.mkdirSync(dest, { recursive: true });
    assert.equal(spawnSync('tar', ['-xzf', path.join(r.pub, 'v1.0.1', 'dvhub-1.0.1-arm64.tar.gz'), '-C', dest]).status, 0);
    fs.symlinkSync('releases/1.0.1', path.join(r.box, 'current'));
    const legacy = path.join(r.box, '.legacy-git');
    fs.mkdirSync(legacy);
    fs.renameSync(path.join(r.box, 'dvhub'), path.join(legacy, 'dvhub'));
    fs.symlinkSync('current/dvhub', path.join(r.box, 'dvhub'));
    fs.renameSync(path.join(r.box, 'post-update.sh'), path.join(legacy, 'post-update.sh'));
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify({ format: 1, migration: {
      phase: 'moving', version: '1.0.1', legacy, moved: ['dvhub'], linked: ['dvhub'], moving: 'post-update.sh',
      unit_backup: path.join(r.state, 'dvhub.service.git-backup'), boot_id: 'anderer-start' } }));
    fs.writeFileSync(path.join(r.state, 'dvhub.service.git-backup'), unit);
    fs.mkdirSync(path.join(r.root, 'dvhub.service.d'), { recursive: true });
    fs.writeFileSync(path.join(r.root, 'dvhub.service.d', '05-dvhub-release-recover.conf'), 'x');
    const res = await r.run('recover');
    assert.equal(res.code, 0, res.out);
    assert.equal(r.current(), null);
    assert.ok(fs.statSync(path.join(r.box, 'dvhub')).isDirectory() && !isLink(path.join(r.box, 'dvhub')));
    assert.ok(fs.existsSync(path.join(r.box, 'post-update.sh')) && !isLink(path.join(r.box, 'post-update.sh')));
    assert.deepEqual(g('ls-files').split('\n').sort(), before);
    assert.equal(g('status', '--porcelain', '--untracked-files=no'), '');
    assert.ok(!fs.existsSync(path.join(r.root, 'dvhub.service.d', '05-dvhub-release-recover.conf')), 'Notfall-Drop-in weg');
    const after = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(after.migration, null);
    assert.equal(after.history.at(-1).version, '1.0.1');
    assert.equal(after.history.at(-1).result, 'migration_interrupted');
    // Kein Reload mitten im Start (ExecStartPre) — sonst fiele post-update.sh aus der Liste.
    assert.doesNotMatch(fs.existsSync(r.sysLog) ? fs.readFileSync(r.sysLog, 'utf8') : '', /daemon-reload/);
    assert.match(fs.readFileSync(r.runLog, 'utf8'), /--on-active=30s .*systemctl daemon-reload/);
  } finally { r.close(); }
});

test('Notfall-Drop-in: recover läuft VOR post-update.sh (Liste zurückgesetzt)', () => {
  const unit = '[Service]\nWorkingDirectory=/opt/dvhub/dvhub\nExecStartPre=-+/usr/bin/bash /opt/dvhub/post-update.sh\nExecStart=/usr/bin/node /opt/dvhub/dvhub/server.js\n';
  const c = H.dropinContent({ installDir: '/opt/dvhub', self: '/usr/local/libexec/dvhub-release' }, unit);
  const lines = c.split('\n').filter((l) => l.startsWith('ExecStartPre=') || l.startsWith('WorkingDirectory='));
  assert.deepEqual(lines, [
    'WorkingDirectory=-/opt/dvhub/dvhub',
    'ExecStartPre=',
    'ExecStartPre=-+/usr/local/libexec/dvhub-release recover',
    'ExecStartPre=-+/usr/bin/bash /opt/dvhub/post-update.sh',
  ]);
});

test('Umstellung: während des Verschiebens sichert ein Drop-in den Start ab, danach ist es weg', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    r.publish({ version: '1.0.1' });
    assert.equal((await r.run('migrate')).code, 0, JSON.stringify(r.status()));
    assert.ok(!fs.existsSync(path.join(r.root, 'dvhub.service.d', '05-dvhub-release-recover.conf')));
    assert.match(fs.readFileSync(r.sysLog, 'utf8'), /daemon-reload/);
    assert.ok(r.status().log.some((l) => /Notfall-Drop-in/.test(l)), r.status().log.join('\n'));
    assert.equal(H.parseArgs(['recover']).action, 'recover');
  } finally { r.close(); }
});

test('Absturzschleife der neuen Version: Rückweg ohne die volle Wartezeit', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    r.bad.add('1.0.1');
    // systemd zählt Neustarts der Unit hoch, solange 1.0.1 abstürzt.
    const n = path.join(r.root, 'nrestarts');
    fs.writeFileSync(n, '0');
    fs.writeFileSync(path.join(r.root, 'bin', 'systemctl'), `#!/bin/sh
echo "$*" >> '${r.sysLog}'
case "$*" in
  *"is-active --quiet dvhub.service"*) exit 0;;
  is-active*) exit 3;;
  *"show -p NRestarts --value dvhub.service"*) c=$(cat '${n}'); if readlink '${r.box}/current' | grep -q 1.0.1; then c=$((c+1)); echo $c > '${n}'; fi; echo $c; exit 0;;
esac
exit 0
`, { mode: 0o755 });
    const env = { ...r.settings() };
    const t0 = Date.now();
    const res = await H.main(['install', 'latest', 'stable'], { ...env, healthTimeoutS: 60, write: () => true }).catch((e) => e.exitCode);
    assert.equal(res, 1);
    assert.ok(Date.now() - t0 < 20000, `zu langsam: ${Date.now() - t0} ms`);
    assert.equal(r.current(), 'releases/1.0.0');
    assert.ok(r.status().log.some((l) => /Neustarts/.test(l)), r.status().log.join('\n'));
  } finally { r.close(); }
});

test('git-Box auf Bleeding Edge (dev): keine Umstellung, kein Fehlversuch, kein Zeitgeber — auch nicht mit --force', { timeout: 60000 }, async () => {
  // Christin 04.11.2026: signierte Pakete gibt es ab 1.0.9 nur für stable; dev
  // bleibt git-basiert. Früher plante boot-hook die Umstellung, migrate lud
  // index-dev.json (404) und zählte bis zu fünf Fehlversuche.
  const r = await makeRig();
  try {
    gitBox(r);
    fs.writeFileSync(path.join(r.root, 'config.json'), JSON.stringify({ updateChannel: 'dev' }));
    r.publish({ version: '1.0.1' });
    r.publish({ version: '1.0.1-dev.20261103000000.aaaaaaaa', channel: 'dev' });
    let res = await r.run('boot-hook');
    assert.equal(res.code, 0);
    assert.match(res.out, /nicht geplant \(dev_channel\)/);
    assert.ok(!fs.existsSync(r.runLog) || !/dvhub-release-migrate/.test(fs.readFileSync(r.runLog, 'utf8')), 'kein Zeitgeber für die Umstellung');
    for (const argv of [['migrate'], ['migrate', '--force']]) {
      res = await r.run(...argv);
      assert.equal(res.code, 0, argv.join(' '));
      assert.equal(r.status().state, 'skipped');
      assert.equal(r.status().reason, 'dev_channel');
      assert.equal(r.current(), null, 'bleibt git');
      assert.ok(fs.existsSync(path.join(r.box, '.git')) && !fs.existsSync(path.join(r.box, '.legacy-git')));
    }
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migrate.attempts || 0, 0, 'kein Fehlversuch gezählt');
    assert.ok(!st.migrate.last_attempt, 'keine 24-h-Pause');
    assert.equal(st.migrate.skipped, 'dev_channel');

    // Wechselt die Box auf stable, stellt der nächste Start sie um.
    fs.writeFileSync(path.join(r.root, 'config.json'), JSON.stringify({ updateChannel: 'stable' }));
    res = await r.run('boot-hook');
    assert.match(res.out, /in 120 s geplant/);
    res = await r.run('migrate');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.1');
  } finally { r.close(); }
});

test('Umstellung: Index nicht ladbar zählt als Fehlversuch (24-h-Pause, Obergrenze)', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    // kein Index veröffentlicht → 404
    const res = await r.run('migrate');
    assert.equal(res.code, 1);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migrate.attempts, 1);
    assert.ok(st.migrate.last_attempt > 0);
    assert.match((await r.run('boot-hook')).out, /nach 24 h/);
  } finally { r.close(); }
});

test('Neue Version krank UND Rückweg krank → Ergebnis failed, nicht „läuft wieder“', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    r.bad.add('1.0.1');
    r.bad.add('1.0.0');
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 1);
    assert.equal(r.status().state, 'failed');
    assert.doesNotMatch(r.status().message, /läuft wieder/);
    assert.match(r.status().message, /nicht gesund/);
    assert.equal(r.current(), 'releases/1.0.0', 'zurückgeschaltet ist trotzdem');
  } finally { r.close(); }
});

// ── Gesamtprüfung release/1.0.9 (03.11.2026) ───────────────────────────────

// Umstellung bis „provision“ durchlaufen lassen und den Zustand von genau dann
// festhalten (post-update.sh des Pakets kopiert state.json): so sieht die Box
// nach einem Stromausfall in dieser Phase aus.
async function migrationInterruptedAtProvision(r) {
  gitBox(r);
  const snap = path.join(r.root, 'state-provision.json');
  r.publish({ version: '1.0.1', extraFiles: { 'post-update.sh': `#!/usr/bin/env bash\ncp '${path.join(r.state, 'state.json')}' '${snap}'\n` } });
  assert.equal((await r.run('migrate')).code, 0, JSON.stringify(r.status()));
  const st = JSON.parse(fs.readFileSync(snap, 'utf8'));
  assert.equal(st.migration?.phase, 'provision', 'Momentaufnahme mitten in der Umstellung');
  fs.copyFileSync(snap, path.join(r.state, 'state.json'));
  return st;
}

// Hauptbefund 1: Ein neuer Auftrag vor der Fortsetzung (Zeitgeber 60 s) ließ
// st.migration stehen; der nächste resume nahm die Umstellung dann zurück —
// current und das inzwischen vorige Release weg, git-Unit zurück.
test('unterbrochene Umstellung: install davor schließt sie ab, späteres resume nimmt nichts zurück', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    await migrationInterruptedAtProvision(r);
    r.publish({ version: '1.0.2' });
    const inst = await r.run('install', 'latest', 'stable');
    assert.equal(inst.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.2');
    let st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migration, null, 'Umstellungs-Journal abgeschlossen');
    assert.equal(st.previous, '1.0.1');
    const installStatus = r.status();

    // Die geplante Fortsetzung feuert danach (oder beim nächsten Start).
    assert.doesNotMatch((await r.run('boot-hook')).out, /Fortsetzung/);
    assert.equal((await r.run('_job', 'resume')).code, 0);
    assert.equal(r.current(), 'releases/1.0.2', 'resume schaltet nicht auf git zurück');
    assert.ok(fs.existsSync(path.join(r.box, 'releases', '1.0.1')), 'voriges Release bleibt');
    assert.match(fs.readFileSync(r.unitFile, 'utf8'), /current\/dvhub\/server\.js/, 'Unit bleibt auf current');
    assert.deepEqual(r.status(), installStatus, 'leeres resume überschreibt das Ergebnis des Auftrags nicht');
    st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.current, '1.0.2');
  } finally { r.close(); }
});

test('unterbrochene Umstellung: rollback davor schließt sie erst ab', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    await migrationInterruptedAtProvision(r);
    // Ohne vorige Version gibt es keinen Rückweg — aber das Journal ist danach erledigt.
    assert.equal((await r.run('rollback')).code, 3);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migration, null);
    assert.equal(st.current, '1.0.1');
    assert.equal(r.current(), 'releases/1.0.1');
  } finally { r.close(); }
});

// Unterbrochenes Paket-Update (st.pending) wie nach einem Stromausfall nach dem
// Umschalten auf <version>.
function interruptedUpdate(r, version, previous) {
  const p = r.publish({ version });
  const dest = path.join(r.box, 'releases', version);
  fs.mkdirSync(dest);
  assert.equal(spawnSync('tar', ['-xzf', p.file, '-C', dest]).status, 0);
  H.switchCurrent(r.settings(), version);
  const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
  st.pending = { op: 'install', version, previous, boot_id: 'x' };
  fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(st));
}
const releasesOnDisk = (r) => fs.readdirSync(path.join(r.box, 'releases')).filter((n) => !n.startsWith('.')).sort();

test('unterbrochenes Update (gesund): install davor bestätigt es erst, dann von dort weiter', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    interruptedUpdate(r, '1.0.1', '1.0.0');
    r.publish({ version: '1.0.2' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.pending, null);
    assert.equal(st.current, '1.0.2');
    assert.equal(st.previous, '1.0.1');
    assert.deepEqual(releasesOnDisk(r), ['1.0.1', '1.0.2']);
  } finally { r.close(); }
});

test('unterbrochenes Update (krank): install davor schaltet erst zurück, dann vom alten Stand weiter', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    interruptedUpdate(r, '1.0.1', '1.0.0');
    r.bad.add('1.0.1');
    r.publish({ version: '1.0.2' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.pending, null);
    assert.equal(st.current, '1.0.2');
    assert.equal(st.previous, '1.0.0');
    assert.deepEqual(releasesOnDisk(r), ['1.0.0', '1.0.2']);
  } finally { r.close(); }
});

test('unterbrochenes Update (gesund): rollback davor bestätigt es erst, dann zurück', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    interruptedUpdate(r, '1.0.1', '1.0.0');
    assert.equal((await r.run('rollback')).code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.0');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.pending, null);
    assert.equal(st.current, '1.0.0');
    assert.equal(st.previous, '1.0.1');
  } finally { r.close(); }
});

test('unterbrochene Umstellung wird beim install zurückgenommen → Status sagt das, nicht „keine Paket-Installation“', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    await migrationInterruptedAtProvision(r);
    r.bad.add('1.0.1');
    r.publish({ version: '1.0.2' });
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 1);
    assert.equal(r.current(), null, 'git-Stand wieder da');
    assert.equal(r.status().state, 'rolled_back');
    assert.match(r.status().message, /unterbrochene Umstellung zurückgenommen/);
    assert.doesNotMatch(r.status().message, /keine Paket-Installation/);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migration, null);
    assert.equal(st.history.at(-1).result, 'migration_interrupted');
  } finally { r.close(); }
});

// Gegenprüfung 4d83dd65 (P3): kommt nach der Rücknahme auch der alte Stand
// nicht gesund hoch, darf der Status nicht nach „läuft wieder“ klingen.
test('unterbrochene Umstellung zurückgenommen, git-Stand krank → failed mit Hinweis', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    await migrationInterruptedAtProvision(r);
    r.bad.add('1.0.1');
    r.bad.add('git');
    r.publish({ version: '1.0.2' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 1);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /NICHT gesund/);
    assert.equal(r.current(), null);
  } finally { r.close(); }
});

test('resume: unterbrochenes Update krank, Rückweg auch krank → failed', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    interruptedUpdate(r, '1.0.1', '1.0.0');
    r.bad.add('1.0.1');
    r.bad.add('1.0.0');
    assert.equal((await r.run('_job', 'resume')).code, 1);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /NICHT gesund/);
    assert.equal(r.current(), 'releases/1.0.0');
  } finally { r.close(); }
});

// Hauptbefund 12: Scheitert nach einem gesunden Umschalten eine Nacharbeit
// (Vertrauensdatei, alter Checkout, Aufräumen), galt der Auftrag als
// gescheitert; im resume-Pfad blieb st.pending in state.json, und ein späterer
// vorübergehender Gesundheitsfehler hätte zurückgeschaltet. Die Zwischendatei
// der Vertrauensdatei als Ordner lässt das Schreiben scheitern (auch als root).
function blockTrustWrite(r) {
  fs.mkdirSync(path.join(r.etc, `allowed_signers.tmp-${process.pid}`));
}

test('Nacharbeit scheitert nach gesundem install → Auftrag ok, Warnung im Protokoll', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1', trustLines: [r.k1.line, r.k2.line] });
    blockTrustWrite(r);
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.status().state, 'ok');
    assert.ok(r.status().log.some((l) => /Warnung: Vertrauensdatei/.test(l)), 'Warnung protokolliert');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.current, '1.0.1');
    assert.equal(st.pending, null);
    assert.equal(st.trust_version ?? null, null, 'nicht übernommen → nächstes Update versucht es wieder');
  } finally { r.close(); }
});

// Gegenprüfung 4b6bb09d (P2): die gescheiterte Übernahme holte niemand nach —
// nach einem Schlüsselwechsel lehnte die Box dann jedes weitere Paket ab.
test('Vertrauensdatei: gescheiterte Übernahme wird nachgeholt, Paket nur mit neuem Schlüssel geht danach', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1', trustLines: [r.k1.line, r.k2.line] });
    blockTrustWrite(r);
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    fs.rmdirSync(path.join(r.etc, `allowed_signers.tmp-${process.pid}`));
    assert.ok(!fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8').includes(r.k2.line), 'noch alt');
    // Schlüsselwechsel: Paket und Index nur noch mit k2 signiert.
    r.publish({ version: '1.0.2', key: r.k2.key, indexKey: r.k2.key, trustLines: [r.k2.line] });
    const chk = await r.run('check', 'stable');
    assert.equal(chk.code, 0, chk.out);
    assert.equal(JSON.parse(chk.out).latest.version, '1.0.2');
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.2');
    assert.equal(JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8')).trust_version, '1.0.2');
  } finally { r.close(); }
});

// Gegenprüfung 4b6bb09d (P3): scheitert das Speichern NACH der gesunden
// Umstellung, meldete der Auftrag „zurückgenommen“ und startete den gesunden
// Dienst neu. Das Paket-post-update.sh legt dafür an die Stelle der
// Zwischendatei von state.json einen Ordner (danach scheitert jedes Speichern).
test('Umstellung gesund, Speichern danach scheitert → nicht „zurückgenommen“, resume bestätigt später', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    const blocker = path.join(r.state, `state.json.tmp-${process.pid}`);
    r.publish({ version: '1.0.1', extraFiles: { 'post-update.sh': `#!/usr/bin/env bash\nmkdir '${blocker}'\n` } });
    const res = await r.run('migrate');
    assert.equal(r.status().state, 'ok', JSON.stringify(r.status()));
    assert.equal(res.code, 0);
    assert.ok(r.status().log.some((l) => /Warnung: Zustand speichern/.test(l)));
    assert.equal(r.current(), 'releases/1.0.1');
    assert.equal(fs.readFileSync(r.sysLog, 'utf8').match(/restart dvhub\.service/g).length, 1, 'kein zweiter Neustart');
    fs.rmdirSync(blocker);
    assert.equal(JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8')).migration.phase, 'provision');
    assert.equal((await r.run('_job', 'resume')).code, 0, JSON.stringify(r.status()));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migration, null);
    assert.equal(st.current, '1.0.1');
  } finally { r.close(); }
});

// Gegenprüfung 0d6f4214 (P3): dasselbe beim install — das Speichern direkt
// nach der gesunden Prüfung (switchAndVerify) machte den Auftrag „failed“.
test('install gesund, Speichern danach scheitert → ok mit Warnung, resume bestätigt später', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const blocker = path.join(r.state, `state.json.tmp-${process.pid}`);
    r.publish({ version: '1.0.1', extraFiles: { 'post-update.sh': `#!/usr/bin/env bash\nmkdir '${blocker}'\n` } });
    const res = await r.run('install', 'latest', 'stable');
    assert.equal(r.status().state, 'ok', JSON.stringify(r.status()));
    assert.equal(res.code, 0);
    assert.ok(r.status().log.some((l) => /Warnung: Zustand speichern/.test(l)));
    assert.equal(r.current(), 'releases/1.0.1');
    fs.rmdirSync(blocker);
    assert.equal(JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8')).pending?.version, '1.0.1', 'Journal bleibt für resume');
    assert.equal((await r.run('_job', 'resume')).code, 0, JSON.stringify(r.status()));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.pending, null);
    assert.equal(st.current, '1.0.1');
    assert.equal(st.previous, '1.0.0');
  } finally { r.close(); }
});

test('unterbrochene Umstellung, Abschluss nicht speicherbar → neuer Auftrag läuft nicht weiter', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    await migrationInterruptedAtProvision(r);
    r.publish({ version: '1.0.2' });
    fs.mkdirSync(path.join(r.state, `state.json.tmp-${process.pid}`));
    assert.equal((await r.run('install', 'latest', 'stable')).code, 1);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /nicht speichern/);
    assert.equal(r.current(), 'releases/1.0.1', 'nichts installiert');
    assert.ok(!fs.existsSync(path.join(r.box, 'releases', '1.0.2')));
  } finally { r.close(); }
});

test('Nacharbeit scheitert im resume → pending trotzdem aus state.json', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const p = r.publish({ version: '1.0.1', trustLines: [r.k1.line, r.k2.line] });
    const dest = path.join(r.box, 'releases', '1.0.1');
    fs.mkdirSync(dest);
    assert.equal(spawnSync('tar', ['-xzf', p.file, '-C', dest]).status, 0);
    H.switchCurrent(r.settings(), '1.0.1');
    const st0 = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    st0.pending = { op: 'install', version: '1.0.1', previous: '1.0.0', boot_id: 'x' };
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify(st0));
    blockTrustWrite(r);
    assert.equal((await r.run('_job', 'resume')).code, 0, JSON.stringify(r.status()));
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.pending, null);
    assert.equal(st.current, '1.0.1');
    assert.equal(st.previous, '1.0.0');
  } finally { r.close(); }
});

test('Nacharbeit scheitert nach gesunder Umstellung → umgestellt, nicht „zurückgenommen“', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    gitBox(r);
    r.publish({ version: '1.0.1', trustLines: [r.k1.line, r.k2.line] });
    blockTrustWrite(r);
    const res = await r.run('migrate');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.status().state, 'ok');
    assert.equal(r.current(), 'releases/1.0.1');
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    assert.equal(st.migration, null);
    assert.equal(st.current, '1.0.1');
  } finally { r.close(); }
});

// ── Weitere Befunde der Gesamtprüfung: Update-Helfer ────────────────────────

test('verifyTree: Symlink genau auf .. (auch verschachtelt) zeigt aus dem Paket', () => {
  for (const [p, target] of [['x', '..'], ['a/b', '../..'], ['a/c', '../../']]) {
    const d = tmp('dvhub-tree-');
    try {
      fs.mkdirSync(path.join(d, path.dirname(p)), { recursive: true });
      fs.symlinkSync(target, path.join(d, p));
      assert.throws(() => H.verifyTree(d, { files: [{ path: p, type: 'symlink', target }] }), /zeigt aus dem Paket/, `${p} → ${target}`);
    } finally { fs.rmSync(d, { recursive: true, force: true }); }
  }
  const d = tmp('dvhub-tree-');
  try {
    fs.mkdirSync(path.join(d, 'a'));
    fs.symlinkSync('..', path.join(d, 'a', 'up'));
    H.verifyTree(d, { files: [{ path: 'a/up', type: 'symlink', target: '..' }] });
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
});

// Gegenprüfung a095db3a (P3): lexikalisch bleibt q → p/p/p/p/p/../../../../etc
// innen (p/etc), der Kern löst p → . aber vorher auf und landet in /etc.
test('verifyTree: Symlink-Ziel über einen anderen Symlink des Pakets wird abgelehnt', () => {
  const d = tmp('dvhub-tree-');
  try {
    fs.symlinkSync('.', path.join(d, 'p'));
    fs.symlinkSync('p/p/p/p/p/../../../../etc', path.join(d, 'q'));
    const files = [{ path: 'p', type: 'symlink', target: '.' }, { path: 'q', type: 'symlink', target: 'p/p/p/p/p/../../../../etc' }];
    assert.throws(() => H.verifyTree(d, { files }), /über einen anderen Symlink|zeigt aus dem Paket/);
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
  // node_modules/.bin-Muster bleibt erlaubt; ein Verweis AUF einen Verweis auch.
  const e = tmp('dvhub-tree-');
  try {
    fs.mkdirSync(path.join(e, 'nm', '.bin'), { recursive: true });
    fs.mkdirSync(path.join(e, 'nm', 'pkg', 'bin'), { recursive: true });
    fs.writeFileSync(path.join(e, 'nm', 'pkg', 'bin', 'cli.js'), 'x');
    fs.symlinkSync('../pkg/bin/cli.js', path.join(e, 'nm', '.bin', 'cli'));
    fs.symlinkSync('nm/.bin/cli', path.join(e, 'top'));
    H.verifyTree(e, { files: [
      { path: 'nm/pkg/bin/cli.js', sha256: sha256(Buffer.from('x')), size: 1, mode: '0644' },
      { path: 'nm/.bin/cli', type: 'symlink', target: '../pkg/bin/cli.js' },
      { path: 'top', type: 'symlink', target: 'nm/.bin/cli' },
    ] });
  } finally { fs.rmSync(e, { recursive: true, force: true }); }
});

test('gescheitertes install löscht nicht das vorige Release (st.previous)', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    r.publish({ version: '1.0.1' });
    assert.equal((await r.run('install', 'latest', 'stable')).code, 0);
    assert.equal((await r.run('rollback')).code, 0);
    assert.equal(JSON.parse((await r.run('status')).out).previous, '1.0.1');
    r.bad.add('1.0.1');
    assert.equal((await r.run('install', 'latest', 'stable')).code, 1);
    assert.equal(r.status().state, 'rolled_back');
    assert.equal(r.current(), 'releases/1.0.0');
    assert.ok(fs.existsSync(path.join(r.box, 'releases', '1.0.1', '.dvhub-release.json')), 'voriges Release bleibt');
    assert.equal(JSON.parse((await r.run('status')).out).previous, '1.0.1');
  } finally { r.close(); }
});

// install/rollback aus der Oberfläche (nicht im Testbetrieb: Auftrag als Unit).
async function runSpawned(r, argv, over = {}) {
  const out = [];
  const s = { ...r.settings(), test: false, write: (c) => { out.push(String(c)); return true; }, ...over };
  const code = await H.main(argv, s).catch((e) => (e instanceof H.Exit ? e.exitCode : (out.push(e.message), 1)));
  return { code, out: out.join('') };
}

test('install während ein Auftrag läuft: Exit 4, Status des laufenden Auftrags bleibt', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const running = { job: 'resume', state: 'running', phase: 'health', message: 'läuft', started: new Date().toISOString(), log: [] };
    fs.writeFileSync(path.join(r.state, 'status.json'), JSON.stringify(running));
    fs.mkdirSync(path.join(r.state, 'lock'));
    fs.writeFileSync(path.join(r.state, 'lock', 'owner'), JSON.stringify({ pid: process.pid }));
    const res = await runSpawned(r, ['install', 'latest', 'stable']);
    assert.equal(res.code, 4);
    assert.deepEqual(r.status(), running);
    assert.ok(!fs.existsSync(r.runLog), 'keine Unit gestartet');
  } finally { r.close(); }
});

test('systemd-run scheitert: Status nicht dauerhaft „queued“', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    const failing = path.join(r.root, 'bin', 'systemd-run-kaputt');
    fs.writeFileSync(failing, '#!/bin/sh\necho "Failed to start transient service unit" >&2\nexit 1\n', { mode: 0o755 });
    const res = await runSpawned(r, ['install', 'latest', 'stable'], { systemdRun: failing });
    assert.equal(res.code, 1);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /systemd-run/);
    assert.equal(JSON.parse((await r.run('status')).out).running, false);
  } finally { r.close(); }
});

test('Auftrags-Unit findet die Sperre belegt: „queued“ wird zu failed', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.0');
    // Wie nach main: queued geschrieben, Unit gestartet — inzwischen hält ein anderer Auftrag die Sperre.
    fs.writeFileSync(path.join(r.state, 'status.json'), JSON.stringify({ job: 'install', state: 'queued', phase: 'queued', message: 'Auftrag gestartet', started: new Date().toISOString(), log: [] }));
    fs.mkdirSync(path.join(r.state, 'lock'));
    fs.writeFileSync(path.join(r.state, 'lock', 'owner'), JSON.stringify({ pid: process.pid }));
    assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 4);
    assert.equal(r.status().state, 'failed');
    assert.match(r.status().message, /läuft bereits/);
  } finally { r.close(); }
});

// ── Ausgelieferter Vertrauensanker ──────────────────────────────────────────

// Ohne gültigen Schlüssel in release-keys/allowed_signers lehnt jede Box jedes
// Paket ab — ein versehentlich geleerter, verstümmelter oder durch einen
// Testschlüssel ersetzter Anker darf nicht unbemerkt ausgeliefert werden.
// Bei einer Rotation den neuen Fingerabdruck hier ergänzen; valid-before/
// valid-after an einer Zeile sind erlaubt (docs/release-pakete.md, Rotation).
const RELEASE_KEY_FINGERPRINTS = new Set([
  'SHA256:ElDpOZLh+Zbish5io+jSOmJmx+TQfWWzG10BMGCbJXY' // dvhub-release-2026, angelegt 28.10.2026
]);
// dev-Schlüssel: dürfen NUR die dev-Namensräume haben (nie stable, nie die
// eingefrorene index-dev.json).
const DEV_KEY_FINGERPRINTS = new Set([
  'SHA256:PwXJDsdaE/++QQn2RGIfAxGeQdYyKj/4X5CmlChXbs0' // dvhub-dev-ci, angelegt 24.11.2026 (Mac-Worker)
]);

// Jede Zeile wird so geprüft, wie die Box sie liest: Schlüssel gegen einen
// Wegwerfschlüssel getauscht (Prinzipal und Optionen bleiben), damit signiert
// und mit `ssh-keygen -Y verify` gegen genau diese Zeile geprüft — so fallen
// auch Tippfehler in valid-before/-after oder Namensräumen auf.
function sshVerify(dir, allowed, ns, extra = []) {
  const msg = path.join(dir, 'msg');
  const r = spawnSync('ssh-keygen', ['-Y', 'verify', '-f', allowed, '-I', 'dvhub-release', '-n', ns, '-s', `${msg}.${ns}.sig`, ...extra],
    { input: fs.readFileSync(msg), encoding: 'utf8' });
  return r.status === 0;
}

test('release-keys/allowed_signers: nur bekannte Release-Schlüssel, Zeilen so gültig wie auf der Box', () => {
  const lines = fs.readFileSync(path.join(repoRoot, 'release-keys/allowed_signers'), 'utf8')
    .split('\n').map((l) => l.trim()).filter((l) => l && !l.startsWith('#'));
  assert.ok(lines.length >= 1, 'mindestens ein Schlüssel');
  const dir = tmp('dvhub-anchor-');
  try {
    const tk = path.join(dir, 'tk');
    assert.equal(spawnSync('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-C', 'wegwerf', '-f', tk]).status, 0);
    const throwaway = fs.readFileSync(`${tk}.pub`, 'utf8').trim();
    fs.writeFileSync(path.join(dir, 'msg'), 'dvhub-anchor-check\n');
    for (const ns of ['dvhub-release', 'dvhub-release-index', 'dvhub-release-dev', 'dvhub-release-index-dev', 'file']) {
      assert.equal(spawnSync('ssh-keygen', ['-q', '-Y', 'sign', '-f', tk, '-n', ns, path.join(dir, 'msg')]).status, 0);
      fs.renameSync(path.join(dir, 'msg.sig'), path.join(dir, `msg.${ns}.sig`));
    }
    let validNow = 0;
    for (const [i, line] of lines.entries()) {
      const m = line.match(/^(dvhub-release(?:\s+\S+)?)\s+(ssh-ed25519\s+[A-Za-z0-9+/=]+)(?:\s+\S+)?$/);
      assert.ok(m, `Zeilenformat: ${line.slice(0, 60)}`);
      fs.writeFileSync(path.join(dir, 'k.pub'), `${m[2]}\n`);
      const r = spawnSync('ssh-keygen', ['-l', '-f', path.join(dir, 'k.pub')], { encoding: 'utf8' });
      assert.equal(r.status, 0, `ssh-keygen liest den Schlüssel: ${r.stderr}`);
      const fp = r.stdout.split(/\s+/)[1];
      const isDev = DEV_KEY_FINGERPRINTS.has(fp);
      assert.ok(RELEASE_KEY_FINGERPRINTS.has(fp) || isDev, `unbekannter Schlüssel ${fp}`);

      const allowed = path.join(dir, `allowed.${i}`);
      fs.writeFileSync(allowed, `${m[1]} ${throwaway}\n`);
      // Innerhalb des Gültigkeitsfensters (Beginn bzw. weit vor einem Ende):
      const after = line.match(/valid-after="(\d{8}(?:\d{4}(?:\d{2})?)?(?:Z|UTC)?)"/i);
      const at = ['-Overify-time=' + (after ? after[1] : '20000101')];
      if (isDev) {
        for (const ns of ['dvhub-release-dev', 'dvhub-release-index-dev']) {
          assert.ok(sshVerify(dir, allowed, ns, at), `Zeile ${i + 1} (dev): ssh-keygen nimmt sie für ${ns} nicht an`);
        }
        for (const ns of ['dvhub-release', 'dvhub-release-index', 'file']) {
          assert.ok(!sshVerify(dir, allowed, ns, at), `Zeile ${i + 1}: dev-Schlüssel darf ${ns} nicht signieren`);
        }
        continue;
      }
      for (const ns of ['dvhub-release', 'dvhub-release-index']) {
        assert.ok(sshVerify(dir, allowed, ns, at), `Zeile ${i + 1}: ssh-keygen nimmt sie für ${ns} nicht an`);
      }
      assert.ok(!sshVerify(dir, allowed, 'file', at), `Zeile ${i + 1}: Namensräume nicht auf dvhub-release eingeschränkt`);
      if (sshVerify(dir, allowed, 'dvhub-release') && sshVerify(dir, allowed, 'dvhub-release-index')) validNow += 1;
    }
    assert.ok(validNow >= 1, 'mindestens ein Schlüssel muss heute gültig sein');
  } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

function isLink(p) { try { return fs.lstatSync(p).isSymbolicLink(); } catch { return false; } }

// Damit eslint die importierten Bauteile nicht als unbenutzt meldet.
void createTar; void gzipDeterministic; void collectEntries;

// ── Bleeding Edge für Paket-Boxen (Christin 05.11.2026) ─────────────────────
// Echter Bau mit build-release.sh (Wegwerf-Repo, package.json 1.0.10), echte
// Veröffentlichung per publish-release.sh --dry-run in den Prüfstand-Server,
// dann auf einer Box mit stable 1.0.9: check dev, install latest dev, Rückweg.
test('dev-Paket aus build-release.sh/publish-release.sh: Brücke (Release-Schlüssel), dann dev-Schlüssel — alte und neue Box', { timeout: 300000 }, async () => {
  const r = await makeRig();
  const repo = tmp('dvhub-dev-e2e-repo-');
  try {
    const w = (p, c, mode) => { fs.mkdirSync(path.dirname(path.join(repo, p)), { recursive: true }); fs.writeFileSync(path.join(repo, p), c); if (mode) fs.chmodSync(path.join(repo, p), mode); };
    w('dvhub/package.json', JSON.stringify({ name: 'dvhub', version: '1.0.10', type: 'module', engines: { node: '>=22.0.0' } }));
    w('dvhub/package-lock.json', JSON.stringify({ name: 'dvhub', version: '1.0.10', lockfileVersion: 3, requires: true, packages: { '': { name: 'dvhub', version: '1.0.10' } } }));
    w('dvhub/server.js', 'console.log("dev")\n');
    w('post-update.sh', '#!/usr/bin/env bash\necho "post-update dev INSTALL_DIR=$INSTALL_DIR" >> "$INSTALL_DIR/../post-update.log"\n', 0o755);
    w('eos-provision.sh', '#!/usr/bin/env bash\n', 0o755);
    w('eos-version.env', 'EOS_PIN=v0.4.0rc3\n');
    // Brücken-Stand: neuer Prüfcode + Vertrauensdatei mit dem dev-Schlüssel.
    w('dvhub-release.cjs', fs.readFileSync(path.join(repoRoot, 'dvhub-release.cjs'), 'utf8'));
    w('release-keys/allowed_signers', `${r.k1.line}\n${r.kd.line}\n`);
    let n = 0;
    const git = (...a) => {
      const x = spawnSync('git', a, { cwd: repo, encoding: 'utf8', env: { ...process.env, GIT_AUTHOR_DATE: `2026-11-05T12:00:0${n}Z`, GIT_COMMITTER_DATE: `2026-11-05T12:00:0${n}Z` } });
      assert.equal(x.status, 0, x.stderr);
      return x.stdout.trim();
    };
    git('init', '-q'); git('add', '-A'); git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '-m', 'fix: Brücke');
    const out = path.join(r.root, 'build-out');
    const buildTo = (dest, ...extra) => {
      const b = spawnSync('bash', [path.join(repoRoot, 'scripts/release/build-release.sh'), 'HEAD', '--repo', repo, '--out', dest, '--arch', 'arm64', '--no-eebus', ...extra],
        { encoding: 'utf8', env: { ...process.env, DVHUB_RELEASE_NPM_CACHE: path.join(r.root, 'npm-cache') } });
      assert.equal(b.status, 0, b.stdout + b.stderr);
      return /Fertig: (.*)$/m.exec(b.stdout)[1];
    };
    const build = (...extra) => buildTo(out, ...extra);
    const publish = (dir, ...extra) => spawnSync('bash', [path.join(repoRoot, 'scripts/release/publish-release.sh'), dir, '--repo', repo, '--dry-run', '--dest', r.pub, ...extra], { encoding: 'utf8' });

    // Box mit dem Helfer VOR dem dev-Schlüssel, auf einem alten dev-Stand (Release-Schlüssel, alte Namensräume).
    const OH = require(path.join(repoRoot, 'test/fixtures/dvhub-release-vor-dev-schluessel.cjs'));
    const oldDev = '1.0.10-dev.20261101000000.bbbbbbbb';
    r.seed(oldDev, 'dev', { key: r.k1.key, ns: 'dvhub-release', indexName: 'index-dev.json', indexNs: 'dvhub-release-index' });

    // Ohne Brücke: dev-Schlüssel-Veröffentlichung verweigert, alte Wege auch.
    const bridgeDir = build('--key', r.k1.key);
    const bridge = path.basename(bridgeDir);
    assert.match(bridge, /^1\.0\.10-dev\.20261105120000\.[0-9a-f]{8}$/);
    let p = publish(bridgeDir, '--key', r.k1.key);
    assert.notEqual(p.status, 0); assert.match(p.stderr, /index-dev\.json ist eingefroren/);
    const early = buildTo(`${out}-early`, '--sig-scope', 'dev', '--key', r.kd.key);
    p = publish(early, '--sig-scope', 'dev', '--key', r.kd.key);
    assert.notEqual(p.status, 0); assert.match(p.stderr, /erst das Brücken-Paket/);

    // Brücke: Paket + alte index-dev.json mit dem Release-Schlüssel, index-dev-v2.json mit dem dev-Schlüssel.
    p = publish(bridgeDir, '--bridge', '--key', r.k1.key, '--dev-key', r.kd.key);
    assert.equal(p.status, 0, p.stdout + p.stderr);
    assert.ok(fs.existsSync(path.join(r.pub, 'dev-bridge', `dvhub-${bridge}-arm64.tar.gz`)));
    const frozen = JSON.parse(fs.readFileSync(path.join(r.pub, 'channels/index-dev.json'), 'utf8'));
    assert.deepEqual(frozen.releases.map((x) => x.version), [bridge], 'eingefrorene index-dev.json zeigt nur auf die Brücke');
    p = publish(bridgeDir, '--bridge', '--key', r.k1.key, '--dev-key', r.kd.key);
    assert.notEqual(p.status, 0, 'zweite Brücke verweigert'); assert.match(p.stderr, /Brücke ist erledigt/);
    const frozenBytes = fs.readFileSync(path.join(r.pub, 'channels/index-dev.json'));

    // Nächster main-Stand mit dem dev-Schlüssel (so baut der Worker).
    n = 1;
    w('dvhub/server.js', 'console.log("dev2")\n');
    git('add', '-A'); git('-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-q', '-m', 'feat: nach der Brücke');
    const devDir = build('--sig-scope', 'dev', '--key', r.kd.key);
    const next = path.basename(devDir);
    assert.notEqual(next, bridge);
    // dev-Schlüssel im Release-Namensraum signiert (falscher Bereich): baut, aber
    const wrong = buildTo(path.join(r.root, 'x'), '--key', r.kd.key);
    p = publish(wrong, '--sig-scope', 'dev', '--key', r.kd.key);
    assert.notEqual(p.status, 0, 'Paket im Namensraum dvhub-release taugt nicht für den dev-Index');
    p = publish(devDir, '--sig-scope', 'dev', '--key', r.kd.key);
    assert.equal(p.status, 0, p.stdout + p.stderr);
    assert.ok(fs.readFileSync(path.join(r.pub, 'channels/index-dev.json')).equals(frozenBytes), 'index-dev.json bleibt eingefroren');
    const v2 = JSON.parse(fs.readFileSync(path.join(r.pub, 'channels/index-dev-v2.json'), 'utf8'));
    assert.deepEqual(v2.releases.map((x) => x.version), [next, bridge]);

    // Alte Box (alter Helfer) sieht nur die Brücke und installiert sie.
    let chk = await r.runWith(OH, 'check', 'dev');
    assert.equal(chk.code, 0, chk.out);
    assert.equal(JSON.parse(chk.out).latest.version, bridge);
    let inst = await r.runWith(OH, 'install', 'latest', 'dev');
    assert.equal(inst.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), `releases/${bridge}`);
    assert.ok(fs.readFileSync(path.join(r.etc, 'allowed_signers'), 'utf8').includes(r.kd.line), 'dev-Schlüssel aus der Brücke übernommen');
    // Mit der Brücke läuft der neue Helfer (auf der Box: post-update.sh installiert ihn) und folgt index-dev-v2.json.
    chk = await r.run('check', 'dev');
    assert.equal(chk.code, 0, chk.out);
    assert.equal(JSON.parse(chk.out).latest.version, next);
    assert.equal(JSON.parse(chk.out).updateAvailable, true);
    inst = await r.run('install', 'latest', 'dev');
    assert.equal(inst.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), `releases/${next}`);
    const manifest = JSON.parse(fs.readFileSync(path.join(r.box, 'releases', next, '.dvhub-release.json'), 'utf8'));
    assert.equal(manifest.channel, 'dev');
    assert.equal(JSON.parse((await r.run('check', 'dev')).out).updateAvailable, false, 'auf dem neuesten dev-Stand');

    // Kein Zurückstufen: ein alter Helfer auf einem Stand neuer als die Brücke bietet sie nicht an und installiert sie nicht.
    chk = await r.runWith(OH, 'check', 'dev');
    assert.equal(JSON.parse(chk.out).updateAvailable, false);
    inst = await r.runWith(OH, 'install', 'latest', 'dev');
    assert.equal(r.current(), `releases/${next}`, 'bleibt auf dem neueren Stand');

    const rb = await r.run('rollback');
    assert.equal(rb.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), `releases/${bridge}`);
  } finally {
    fs.rmSync(repo, { recursive: true, force: true });
    r.close();
  }
});

// Der dev-Schlüssel kann nie stable (Paket oder Index) und nie die
// eingefrorene index-dev.json gültig signieren — auch nicht, wenn ein Angreifer
// mit ihm die stable-Namensräume wählt (allowed_signers schränkt ihn ein).
test('dev-Schlüssel: kein gültiges stable-Paket, kein stable-Index, keine alte index-dev.json', { timeout: 120000 }, async () => {
  const OH = require(path.join(repoRoot, 'test/fixtures/dvhub-release-vor-dev-schluessel.cjs'));
  const r = await makeRig();
  try {
    r.trust(r.k1.line, r.kd.line);
    r.seed('1.0.0');
    // stable-Index mit dem dev-Schlüssel, gewählter Namensraum dvhub-release-index
    r.publish({ version: '1.0.1', key: r.k1.key, indexKey: r.kd.key });
    let res = await r.run('check', 'stable');
    assert.notEqual(res.code, 0); assert.match(res.out, /Signatur ungültig/);
    // … oder im dev-Namensraum
    r.publish({ version: '1.0.2', key: r.k1.key, indexKey: r.kd.key, indexNs: 'dvhub-release-index-dev' });
    res = await r.run('check', 'stable');
    assert.notEqual(res.code, 0); assert.match(res.out, /Signatur ungültig/);
    // stable-Paket mit dem dev-Schlüssel (beide Namensräume), Index korrekt vom Release-Schlüssel
    for (const ns of ['dvhub-release', 'dvhub-release-dev']) {
      r.publish({ version: '1.0.3', key: r.kd.key, ns, indexKey: r.k1.key });
      res = await r.run('install', 'latest', 'stable');
      assert.notEqual(res.code, 0, ns);
      assert.equal(r.current(), 'releases/1.0.0', `kein stable-Paket mit dem dev-Schlüssel (${ns})`);
      assert.match(r.status().message, /Signatur ungültig/);
    }
    // Gegenprobe: mit dem Release-Schlüssel geht stable weiter.
    r.publish({ version: '1.0.4' });
    res = await r.run('install', 'latest', 'stable');
    assert.equal(res.code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.4');

    // Alte index-dev.json mit dem dev-Schlüssel: weder alter noch neuer Helfer nimmt sie (alter liest nur sie).
    r.publish({ version: '1.0.5-dev.20261124000000.cccccccc', channel: 'dev', key: r.kd.key, ns: 'dvhub-release', indexName: 'index-dev.json', indexNs: 'dvhub-release-index' });
    res = await r.runWith(OH, 'check', 'dev');
    assert.notEqual(res.code, 0); assert.match(res.out, /Signatur ungültig/);
    // Neuer Helfer: v2-Index vom dev-Schlüssel, Paket gibt sich aber als stable aus → abgelehnt.
    r.publish({ version: '1.0.6-dev.20261124000000.dddddddd', channel: 'dev', manifestChannel: 'stable' });
    res = await r.run('install', 'latest', 'dev');
    assert.notEqual(res.code, 0);
    assert.match(r.status().message, /Kanal stable statt dev/);
    assert.equal(r.current(), 'releases/1.0.4');
  } finally { r.close(); }
});

test('Namensräume je Kanal: stable nur die alten, dev zuerst die dev-eigenen', () => {
  assert.deepEqual(H.packageNamespaces('stable'), ['dvhub-release']);
  assert.deepEqual(H.indexNamespaces('stable'), ['dvhub-release-index']);
  assert.deepEqual(H.packageNamespaces('dev'), ['dvhub-release-dev', 'dvhub-release']);
  assert.deepEqual(H.indexNamespaces('dev'), ['dvhub-release-index-dev', 'dvhub-release-index']);
  assert.deepEqual(H.packageNamespaces(undefined), ['dvhub-release']);
  assert.equal(H.INDEX_FILE.dev, 'index-dev-v2.json');
  assert.equal(H.INDEX_FILE.stable, 'index-stable.json');
});

// 1.0.9-Rest Kanal-Rückfall: der Server darf einen Kanalwechsel nach dem
// Umschalten nicht als verwaist zurücksetzen — status meldet dafür, ob ein
// Auftrags-Journal (pending) offen ist.
test('status meldet ein offenes Journal (pending) für den Kanal-Rückfall', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.9');
    assert.equal(JSON.parse((await r.run('status')).out).pending, false);
    const st = JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
    fs.writeFileSync(path.join(r.state, 'state.json'), JSON.stringify({ ...st, pending: { op: 'install', version: '1.0.10', previous: '1.0.9', boot_id: 'x', at: new Date().toISOString() } }));
    assert.equal(JSON.parse((await r.run('status')).out).pending, true);
  } finally { r.close(); }
});

// ── Zielstand ohne das eingestellte Herstellerprofil ────────────────────────
const HERSTELLER = path.join(import.meta.dirname, '..', 'dvhub', 'hersteller');
const LAST = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, '..', 'dvhub', 'test', 'fixtures', 'letzte-version.json'), 'utf8'));
const SHIPPED = fs.readdirSync(HERSTELLER).filter((f) => f.endsWith('.json') && !f.startsWith('.')).map((f) => f.slice(0, -5));
const RO = { readOnly: true, victron: { transport: 'modbus' } };
const profiles = (map) => Object.fromEntries(Object.entries({ victron: {}, ...map }).map(([id, p]) => [`dvhub/hersteller/${id}.json`, JSON.stringify(p)]));
const setCfg = (r, cfg) => fs.writeFileSync(path.join(r.root, 'config.json'), typeof cfg === 'string' ? cfg : JSON.stringify(cfg));
const setActive = (r, id, p) => {
  fs.mkdirSync(path.join(r.root, 'hersteller'), { recursive: true });
  fs.writeFileSync(path.join(r.root, 'hersteller', `${id}.json`), typeof p === 'string' ? p : JSON.stringify(p));
};
const readState = (r) => JSON.parse(fs.readFileSync(path.join(r.state, 'state.json'), 'utf8'));
const putRelease = (r, v, files) => {
  for (const [f, c] of Object.entries(files)) {
    const p = path.join(r.box, 'releases', v, f);
    fs.mkdirSync(path.dirname(p), { recursive: true });
    fs.writeFileSync(p, c);
  }
};

test('jedes Profil, das die letzte Version nicht kennt, wird vor dem Rückweg abgelehnt; bekannte gehen durch', async () => {
  const r = await makeRig();
  try {
    putRelease(r, '9.9.9', profiles(Object.fromEntries(SHIPPED.map((id) => [id, RO]))));
    putRelease(r, LAST.version, profiles(Object.fromEntries(LAST.manufacturers.map((id) => [id, {}]))));
    for (const id of SHIPPED) {
      setCfg(r, { manufacturer: id });
      const refused = H.switchRefusal(r.settings(), LAST.version, '9.9.9');
      if (LAST.manufacturers.includes(id)) assert.equal(refused, null, id);
      else assert.match(refused, new RegExp(`kennt das eingestellte Herstellerprofil „${id}“ nicht`), id);
    }
  } finally { r.close(); }
});

test('Wechsel: unklare Angaben erlauben nur ein sicher neueres Ziel', async () => {
  const r = await makeRig();
  try {
    putRelease(r, '1.0.12', profiles({ 'huawei-sun2000': RO }));
    putRelease(r, '1.0.11', profiles({}));
    putRelease(r, '1.0.13', profiles({}));
    const refused = (to) => H.switchRefusal(r.settings(), to, '1.0.12') !== null;
    for (const cfg of ['{ kaputt', '[]', { manufacturer: 5 }, { manufacturer: '../x' }, { manufacturer: 'eigenes-profil' }]) {
      setCfg(r, cfg);
      assert.deepEqual([refused('1.0.11'), refused('1.0.13')], [true, false], JSON.stringify(cfg));
    }
    for (const cfg of ['', {}, { manufacturer: '' }, { manufacturer: ' Victron ' }]) {
      setCfg(r, cfg);
      assert.deepEqual([refused('1.0.11'), refused('1.0.13')], [false, false], JSON.stringify(cfg));
    }
    fs.rmSync(path.join(r.root, 'config.json'));
    assert.equal(refused('1.0.11'), false, 'ohne Config gilt Victron');
    // Profilordner des Ziels unvollständig: unklar, nicht „fehlt“.
    setCfg(r, { manufacturer: 'huawei-sun2000' });
    fs.rmSync(path.join(r.box, 'releases', '1.0.13', 'dvhub'), { recursive: true });
    fs.rmSync(path.join(r.box, 'releases', '1.0.11', 'dvhub'), { recursive: true });
    assert.deepEqual([refused('1.0.11'), refused('1.0.13')], [true, false]);
    // Sicher fehlend und hier mitgeliefert: auch ein neueres Ziel nicht.
    putRelease(r, '1.0.13', profiles({}));
    assert.equal(refused('1.0.13'), true);
    for (const [to, from, newer] of [['1.0.13', '1.0.12', true], ['1.0.12', '1.0.12', false], ['1.0.12', '1.0.12-dev.5', false],
      ['1.0.12-dev.6', '1.0.12-dev.5', true], ['1.0.12-dev.5', '1.0.12-dev.6', false], ['1.0.13-dev.1', '1.0.12', true], ['1.0.12-dev.9', '1.0.12', false], ['x', '1.0.12', false]]) {
      assert.equal(H.surelyNewer(to, from), newer, `${from} → ${to}`);
    }
  } finally { r.close(); }
});

test('Rückweg-Auftrag und Kanalwechsel auf eine Version ohne das Profil: abgelehnt, alles bleibt, Meldung', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.11', 'stable', { extraFiles: profiles({}) });
    r.publish({ version: '1.0.12', extraFiles: profiles({ 'huawei-sun2000': RO }) });
    assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    setCfg(r, { manufacturer: 'huawei-sun2000' });
    const before = readState(r);
    fs.writeFileSync(r.sysLog, '');
    await r.run('_job', 'rollback');
    assert.equal(r.current(), 'releases/1.0.12');
    assert.equal(r.status().state, 'failed');
    assert.equal(r.status().result, 'profile_unknown');
    assert.match(r.status().message, /1\.0\.11 kennt das eingestellte Herstellerprofil „huawei-sun2000“ nicht/);
    assert.doesNotMatch(fs.readFileSync(r.sysLog, 'utf8'), /restart/);
    assert.deepEqual(readState(r), before);
    // Anderer Kanal mit älterer Version: entpackt, abgelehnt, wieder entfernt.
    r.trust(r.k1.line, r.kd.line);
    r.publish({ version: '1.0.10-dev.1', channel: 'dev', extraFiles: profiles({}) });
    await r.run('_job', 'install', 'latest', 'dev');
    assert.equal(r.status().result, 'profile_unknown', JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.12');
    assert.deepEqual(releasesOnDisk(r), ['1.0.11', '1.0.12']);
    // Gegenkontrolle: mit Victron geht derselbe Rückweg.
    setCfg(r, { manufacturer: 'victron' });
    assert.equal((await r.run('_job', 'rollback')).code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.11');
  } finally { r.close(); }
});

test('automatischer Rückweg beim Update bleibt, auch mit einem Profil, das die alte Version nicht kennt', { timeout: 60000 }, async () => {
  const r = await makeRig();
  try {
    r.seed('1.0.11', 'stable', { extraFiles: profiles({}) });
    r.publish({ version: '1.0.12', extraFiles: profiles({ 'huawei-sun2000': RO }) });
    setCfg(r, { manufacturer: 'huawei-sun2000' });
    setActive(r, 'huawei-sun2000', RO);
    r.bad.add('1.0.12');
    await r.run('_job', 'install', 'latest', 'stable');
    assert.equal(r.status().state, 'rolled_back');
    assert.equal(r.current(), 'releases/1.0.11');
  } finally { r.close(); }
});

// Offener Auftrag wie nach einem gesunden Update, dessen Zustand sich nicht
// speichern ließ; inzwischen ist ein neues Nur-Lese-Profil gewählt.
async function lateResume({ cfg = { manufacturer: 'huawei-sun2000' }, active = RO, newRelease = { 'huawei-sun2000': RO }, oldRelease = profiles({}) } = {}) {
  const r = await makeRig();
  r.seed('1.0.11', 'stable', { extraFiles: oldRelease });
  interruptedUpdate(r, '1.0.12', '1.0.11');
  putRelease(r, '1.0.12', profiles(newRelease));
  if (cfg != null) setCfg(r, cfg);
  if (active) setActive(r, 'huawei-sun2000', active);
  r.bad.add('1.0.12');
  return r;
}

test('verspätete Fortsetzung, neue Version krank, alte kennt das Nur-Lese-Profil nicht: neue bleibt; Auftrag endet, Reparatur-Update geht', { timeout: 60000 }, async () => {
  const r = await lateResume();
  try {
    assert.match((await r.run('boot-hook')).out, /Fortsetzung in 60 s/);
    fs.writeFileSync(r.sysLog, '');
    assert.equal((await r.run('_job', 'resume')).code, 1);
    assert.equal(r.current(), 'releases/1.0.12');
    assert.deepEqual([r.status().state, r.status().result], ['failed', 'kept']);
    assert.match(r.status().message, /Kein Rückweg auf 1\.0\.11.*huawei-sun2000.*neueres Update/);
    const sys = fs.readFileSync(r.sysLog, 'utf8');
    assert.equal((sys.match(/^restart /gm) || []).length, 1, sys);
    assert.doesNotMatch(sys, /^stop /m);
    const st = readState(r);
    assert.deepEqual([st.pending, st.current, st.previous, st.history.at(-1).result], [null, '1.0.12', '1.0.11', 'kept']);
    // Wiederholt sich nicht: weder beim nächsten Dienststart noch als Auftrag.
    assert.doesNotMatch((await r.run('boot-hook')).out, /Fortsetzung/);
    fs.writeFileSync(r.sysLog, '');
    assert.equal((await r.run('_job', 'resume')).code, 0);
    assert.doesNotMatch(fs.readFileSync(r.sysLog, 'utf8'), /^restart /m);
    // Ein späteres Update läuft normal, auch sein eigener automatischer Rückweg.
    r.publish({ version: '1.0.13', extraFiles: profiles({ 'huawei-sun2000': RO }) });
    assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.13');
    assert.equal(r.status().state, 'ok');
  } finally { r.close(); }
});

test('Reparatur-Update direkt auf den offenen Auftrag: erst abgeschlossen, dann installiert', { timeout: 60000 }, async () => {
  const r = await lateResume();
  try {
    r.publish({ version: '1.0.13', extraFiles: profiles({ 'huawei-sun2000': RO }) });
    assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
    assert.equal(r.current(), 'releases/1.0.13');
    assert.deepEqual([readState(r).pending, readState(r).previous], [null, '1.0.12']);
  } finally { r.close(); }
});

test('verspätete Fortsetzung: nach dem Neustart gesund → normal bestätigt', { timeout: 60000 }, async () => {
  const r = await lateResume();
  try {
    const sc = r.env.DVHUB_RELEASE_TEST_SYSTEMCTL;
    const marker = path.join(r.root, 'neu-gestartet');
    fs.writeFileSync(sc, fs.readFileSync(sc, 'utf8').replace('#!/bin/sh\n', `#!/bin/sh\n[ "$1" = restart ] && : > '${marker}'\n`));
    const t = setInterval(() => { if (fs.existsSync(marker)) r.bad.delete('1.0.12'); }, 20);
    try { assert.equal((await r.run('_job', 'resume')).code, 0, JSON.stringify(r.status())); } finally { clearInterval(t); }
    assert.deepEqual([r.current(), r.status().state, readState(r).pending], ['releases/1.0.12', 'ok', null]);
  } finally { r.close(); }
});

test('verspätete Fortsetzung, Zustand nicht speicherbar: kein Neustart, kein Rückweg', { timeout: 60000 }, async () => {
  const r = await lateResume();
  const ren = fs.renameSync;
  try {
    fs.writeFileSync(r.sysLog, '');
    fs.renameSync = (a, b) => { if (String(b).endsWith('/state.json')) throw new Error('ENOSPC'); return ren(a, b); };
    assert.equal((await r.run('_job', 'resume')).code, 1);
    fs.renameSync = ren;
    assert.equal(r.current(), 'releases/1.0.12');
    assert.equal(r.status().result, 'kept');
    assert.doesNotMatch(fs.readFileSync(r.sysLog, 'utf8'), /^restart /m);
  } finally { fs.renameSync = ren; r.close(); }
});

test('verspätete Fortsetzung: kaputte Config ist unklar, also keine Ausnahme', async () => {
  const r = await lateResume();
  try {
    const old = path.join(r.box, 'releases', '1.0.11');
    assert.equal(H.unsafeReturnProfile(r.settings(), '1.0.12', old), 'huawei-sun2000');
    setCfg(r, '{ kaputt');
    assert.equal(H.unsafeReturnProfile(r.settings(), '1.0.12', old), null);
  } finally { r.close(); }
});

// Gegenkontrollen: In jedem anderen und jedem unklaren Fall geht es zurück wie immer.
for (const [name, o] of [
  ['Victron', { cfg: { manufacturer: 'victron' } }],
  ['kein Hersteller', { cfg: {} }],
  ['keine Config', { cfg: null }],
  ['Config ungültig', { cfg: '[]' }],
  ['Hersteller unlesbar', { cfg: { manufacturer: 5 } }],
  ['Profil schreibt (z. B. Sungrow)', { cfg: { manufacturer: 'sungrow' }, newRelease: { sungrow: { controlWrite: {} } } }],
  ['mitgeliefertes Profil nur lesend, wirksames geändert und schreibend', { active: { controlWrite: {} } }],
  ['mitgeliefertes Profil schreibt, wirksames nur lesend', { newRelease: { 'huawei-sun2000': { controlWrite: {} } } }],
  ['wirksames Profil kaputt', { active: '{ kaputt' }],
  ['wirksames Profil fehlt', { active: null }],
  ['eigenes Profil', { cfg: { manufacturer: 'eigenes-profil' } }],
  ['alte Version kennt das Profil', { oldRelease: profiles({ 'huawei-sun2000': RO }) }],
  ['Profilordner der alten Version fehlt', { oldRelease: {} }],
]) {
  test(`verspätete Fortsetzung geht zurück wie immer: ${name}`, { timeout: 60000 }, async () => {
    const r = await lateResume(o);
    try {
      assert.equal((await r.run('_job', 'resume')).code, 1);
      assert.equal(r.current(), 'releases/1.0.11');
      assert.equal(r.status().state, 'rolled_back');
      assert.equal(readState(r).pending, null);
    } finally { r.close(); }
  });
}

for (const known of [false, true]) {
  test(`unterbrochene Umstellung git → Paket, Paket krank, git-Stand ${known ? 'kennt das Profil → zurück' : 'kennt das Nur-Lese-Profil nicht → Paket bleibt'}`, { timeout: 60000 }, async () => {
    const r = await makeRig();
    try {
      const st = await migrationInterruptedAtProvision(r);
      const v = st.migration.version;
      putRelease(r, v, profiles({ 'huawei-sun2000': RO }));
      for (const [f, c] of Object.entries(profiles(known ? { 'huawei-sun2000': RO } : {}))) {
        const p = path.join(st.migration.legacy, f);
        fs.mkdirSync(path.dirname(p), { recursive: true });
        fs.writeFileSync(p, c);
      }
      setCfg(r, { manufacturer: 'huawei-sun2000' });
      setActive(r, 'huawei-sun2000', RO);
      r.bad.add(v);
      assert.equal((await r.run('_job', 'resume')).code, 1);
      assert.equal(readState(r).migration, null);
      if (known) {
        assert.equal(r.status().state, 'rolled_back');
        return;
      }
      assert.deepEqual([r.current(), r.status().result, readState(r).current], [`releases/${v}`, 'kept', v]);
      r.publish({ version: '1.0.2', extraFiles: profiles({ 'huawei-sun2000': RO }) });
      assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
      assert.equal(r.current(), 'releases/1.0.2');
    } finally { r.close(); }
  });
}

// ── Wirksamer Pfad der Config (nur Attrappen, kein echtes systemd) ───────────
// systemctl-Attrappe: `show` für den Config-Pfad antwortet mit `out`/`code`,
// `how` hängt oder fehlt; alles andere wie bisher.
function fakeShow(r, { out = '', code = 0, how = 'antwortet' } = {}) {
  const sc = r.env.DVHUB_RELEASE_TEST_SYSTEMCTL;
  if (how === 'fehlt') { r.env.DVHUB_RELEASE_TEST_SYSTEMCTL = path.join(r.root, 'gibt-es-nicht'); return; }
  const answer = path.join(r.root, 'show.txt');
  fs.writeFileSync(answer, out);
  const body = how === 'hängt' ? 'exec sleep 60' : `cat '${answer}'; exit ${code}`;
  fs.writeFileSync(sc, fs.readFileSync(sc, 'utf8').replace('#!/bin/sh\n', `#!/bin/sh\ncase "$*" in "show -p LoadState,"*) ${body};; esac\n`));
}
const loaded = (environment, more = '') => `LoadState=loaded\nEnvironment=${environment}\n${more}`;
const UNIT_ROOTS = ['etc', 'run', 'usr-local-lib', 'usr-lib', 'lib'];
// Config an einem anderen Ort als dem Standard, Profil daneben.
function configAt(r, dir, manufacturer) {
  const file = path.join(r.root, dir, 'config.json');
  fs.mkdirSync(path.join(path.dirname(file), 'hersteller'), { recursive: true });
  fs.writeFileSync(file, JSON.stringify({ manufacturer }));
  if (manufacturer !== 'victron') fs.writeFileSync(path.join(path.dirname(file), 'hersteller', `${manufacturer}.json`), JSON.stringify({ readOnly: true }));
  return file;
}
async function pathRig() {
  const r = await makeRig();
  r.env.DVHUB_RELEASE_TEST_UNIT_ROOTS = UNIT_ROOTS.map((d) => path.join(r.root, 'roots', d)).join(':');
  r.dropin = (text, { root = 'etc', dir = 'dvhub.service.d', name = '50-probe.conf' } = {}) => {
    const d = path.join(r.root, 'roots', root, 'systemd/system', dir);
    fs.mkdirSync(d, { recursive: true });
    fs.writeFileSync(path.join(d, name), text);
  };
  r.path = () => H.effectiveConfigPath(r.settings());
  return r;
}

test('wirksamer Config-Pfad aus systemctl show: Wörter, Anführungszeichen, letzter Wert; alles andere ist unklar', async () => {
  const r = await pathRig();
  try {
    fs.writeFileSync(r.unitFile, 'Environment=DV_APP_CONFIG=/unit/config.json\n');
    // Die Reihenfolge der Drop-ins kennt systemd: Antwortet es, zählt nur das.
    r.dropin('[Service]\nEnvironment=DV_APP_CONFIG=/dropin/config.json\n');
    const orig = fs.readFileSync(r.env.DVHUB_RELEASE_TEST_SYSTEMCTL, 'utf8');
    for (const [environment, want, more] of [
      ['NODE_ENV=production DV_APP_CONFIG=/a/config.json DV_DATA_DIR=/d', '/a/config.json'],
      ['A=1 "DV_APP_CONFIG=/a b/config.json" B=2', '/a b/config.json'],
      ['"DV_APP_CONFIG=/a\\"b\\\\c\\$d\\`e/config.json"', '/a"b\\c$d`e/config.json'],
      ['"NOTE=x DV_APP_CONFIG=/falsch" DV_APP_CONFIG=/a/config.json', '/a/config.json'],
      ['DV_APP_CONFIG=/a/config.json "NOTE=x DV_APP_CONFIG=/falsch"', '/a/config.json'],
      ['DV_APP_CONFIG=/alt/config.json DV_APP_CONFIG=/a/config.json', '/a/config.json'],
      ['DV_APP_CONFIG=/a/config.json XDV_APP_CONFIG=/falsch', '/a/config.json'],
      ['DV_APP_CONFIG=/a/config.json', '/a/config.json', 'UnsetEnvironment=\nPassEnvironment=\n'],
      ["DV_APP_CONFIG=/a/config.json X=$'a\\tb'", null],
      ["$'DV_APP_CONFIG=/a\\tb'", null],
      ["'DV_APP_CONFIG=/a b'", null],
      ['"DV_APP_CONFIG=/a/config.json', null],
      ['DV_APP_CONFIG="/a b/config.json"', null],
      ['DV_APP_CONFIG=/a\\x20b/config.json', null],
      ['"DV_APP_CONFIG=/a\\x20b/config.json"', null],
      ['"A=1"DV_APP_CONFIG=/a/config.json', null],
      ['DV_APP_CONFIG=config.json', null],
      ['DV_APP_CONFIG=', null],
      ['DV_APP_CONFIG=/a/config.json DV_APP_CONFIG=', null],
      ['NODE_ENV=production', null], // steht in der Unit, systemd kennt es nicht
      ['DV_APP_CONFIG=/a/config.json', null, 'EnvironmentFiles=/etc/default/dvhub (ignore_errors=yes)\n'],
      ['DV_APP_CONFIG=/a/config.json', null, 'UnsetEnvironment=DV_APP_CONFIG\n'],
      ['DV_APP_CONFIG=/a/config.json', null, 'PassEnvironment=DV_APP_CONFIG\n'],
    ]) {
      fs.writeFileSync(r.env.DVHUB_RELEASE_TEST_SYSTEMCTL, orig);
      fakeShow(r, { out: loaded(environment, more) });
      assert.equal(r.path(), want, environment + (more || ''));
    }
    // Nirgends gesetzt: wie bisher der Standardordner.
    fs.writeFileSync(r.unitFile, '[Service]\n');
    fakeShow(r, { out: loaded('NODE_ENV=production') });
    fs.writeFileSync(path.join(r.root, 'show.txt'), loaded('NODE_ENV=production'));
    assert.equal(r.path(), path.join(r.root, 'config.json'));
  } finally { r.close(); }
});

for (const [name, answer] of [
  ['systemctl fehlt', { how: 'fehlt' }],
  ['systemctl hängt', { how: 'hängt' }],
  ['systemctl meldet einen Fehler', { out: loaded('DV_APP_CONFIG=/falsch/config.json'), code: 1 }],
  ['leere Antwort', { out: '' }],
  ['Dienst nicht geladen', { out: 'LoadState=not-found\nEnvironment=\n' }],
]) {
  test(`ohne Antwort von systemd (${name}): Pfad der Unit nur, wenn nachweislich nichts anderes ihn ändert`, { timeout: 60000 }, async () => {
    const r = await pathRig();
    try {
      fakeShow(r, answer);
      fs.writeFileSync(r.unitFile, '[Service]\nEnvironment=DV_APP_CONFIG=/unit/config.json\n');
      const t0 = Date.now();
      assert.equal(r.path(), '/unit/config.json');
      assert.ok(Date.now() - t0 < 15000, 'kurzes Zeitlimit');
      r.dropin('[Service]\nEnvironment=DV_APP_CONFIG=/dropin/config.json\n', { root: 'run' });
      assert.equal(r.path(), null);
    } finally { r.close(); }
  });
}

test('ohne Antwort von systemd: alle Orte für Drop-ins, alle Arten, den Pfad zu ändern', async () => {
  const set = 'Environment=DV_APP_CONFIG=/dropin/config.json';
  const UNIT = '[Service]\nEnvironment=NODE_ENV=production\nEnvironment=DV_APP_CONFIG=/unit/config.json\n';
  const check = async (want, name, prepare) => {
    const r = await pathRig();
    try {
      fakeShow(r, { how: 'fehlt' });
      fs.writeFileSync(r.unitFile, UNIT);
      prepare(r);
      assert.equal(r.path(), want, name);
    } finally { r.close(); }
  };
  for (const root of UNIT_ROOTS) for (const dir of ['dvhub.service.d', 'service.d']) {
    await check(null, `${root}/${dir}`, (r) => r.dropin(`[Service]\n${set}\n`, { root, dir }));
  }
  for (const line of ['EnvironmentFile=-/etc/default/dvhub', ' EnvironmentFile = /x', 'UnsetEnvironment=DV_APP_CONFIG', 'PassEnvironment=DV_APP_CONFIG', 'Environment=', 'Environment="DV_APP_CONFIG=/a b"', 'Environment=A=1 \\\n B=2']) {
    await check(null, `Drop-in: ${line}`, (r) => r.dropin(`[Service]\n${line}\n`));
    await check(null, `Unit: ${line}`, (r) => fs.writeFileSync(r.unitFile, `${UNIT}${line}\n`));
  }
  await check(null, 'Unit: doppelt', (r) => fs.writeFileSync(r.unitFile, `${UNIT}${set}\n`));
  await check(null, 'Unit: Platzhalter', (r) => fs.writeFileSync(r.unitFile, '[Service]\nEnvironment=DV_APP_CONFIG=/etc/%p/config.json\n'));
  await check(null, 'Unit: Anführungszeichen', (r) => fs.writeFileSync(r.unitFile, '[Service]\nEnvironment="DV_APP_CONFIG=/unit/config.json"\n'));
  await check(null, 'Unit: fehlt', (r) => fs.rmSync(r.unitFile));
  await check(null, 'Ordner nicht lesbar', (r) => { const d = path.join(r.root, 'roots/lib/systemd/system'); fs.mkdirSync(d, { recursive: true }); fs.writeFileSync(path.join(d, 'dvhub.service.d'), ''); });
  await check(null, 'Drop-in nicht lesbar', (r) => { r.dropin(''); const f = path.join(r.root, 'roots/etc/systemd/system/dvhub.service.d/60.conf'); fs.symlinkSync('/gibt/es/nicht', f); });
  await check(null, 'Dienstname mit Bindestrich', (r) => { r.env.DVHUB_RELEASE_TEST_SERVICE_NAME = 'dvhub-2'; });
  // Was DVhub selbst anlegt, und andere Dateien ändern nichts.
  await check('/unit/config.json', 'eigene Drop-ins', (r) => {
    r.dropin(H.dropinContent(r.settings(), UNIT + 'ExecStartPre=-+/usr/bin/bash /opt/dvhub/post-update.sh\n'), { name: '05-dvhub-release-recover.conf' });
    r.dropin('[Service]\nEnvironment=LD_PRELOAD=/usr/lib/libjemalloc.so.2\nEnvironment=MALLOC_CONF=background_thread:true\n', { name: '10-node-runtime.conf' });
    r.dropin('[Service]\nEnvironment=DATA_DIR=/var/lib/dvhub\nExecStopPost=/usr/bin/node /x.mjs\n', { name: '20-sungrow.conf' });
    r.dropin(set, { name: 'notiz.txt' });
  });
  await check(null, 'Standard nur ohne eigenen Pfad', (r) => fs.writeFileSync(r.unitFile, '[Service]\nEnvironment=DV_APP_CONFIG=relativ.json\n'));
});

test('die ausgelieferte Unit ist eindeutig; abgefragt werden alle Ordner von systemd', async () => {
  const install = fs.readFileSync(new URL('../install.sh', import.meta.url), 'utf8');
  const unit = /\n(\[Unit\]\n[\s\S]*?\nEnvironment=DV_APP_CONFIG=[\s\S]*?\n\[Install\]\n[^\n]*)/.exec(install)?.[1];
  assert.ok(unit, 'Unit in install.sh gefunden');
  const r = await pathRig();
  try {
    fakeShow(r, { how: 'fehlt' });
    fs.writeFileSync(r.unitFile, unit.replaceAll('${CONFIG_PATH}', '/etc/dvhub/config.json').replace(/\$\{\w+\}/g, '/x'));
    assert.equal(r.path(), '/etc/dvhub/config.json');
  } finally { r.close(); }
  const src = fs.readFileSync(new URL('../dvhub-release.cjs', import.meta.url), 'utf8');
  assert.ok(src.includes(": ['/etc', '/run', '/usr/local/lib', '/usr/lib', '/lib'],"));
});

// In beide Richtungen: Standardort und wirksamer Ort nennen verschiedene Hersteller.
for (const [real, stale] of [['huawei-sun2000', 'victron'], ['victron', 'huawei-sun2000']]) {
  for (const how of ['systemd nennt den Pfad', 'Pfad unklar', 'falsche Datei fehlt']) {
    const clear = how !== 'Pfad unklar';
    const keep = clear && real !== 'victron';
    test(`wirklich ${real}, am alten Ort ${stale} (${how}): Wechsel und verspätete Fortsetzung`, { timeout: 60000 }, async () => {
      const r = await lateResume({ cfg: how === 'falsche Datei fehlt' ? null : { manufacturer: stale } });
      try {
        const file = configAt(r, 'anderswo', real);
        r.env.DVHUB_RELEASE_TEST_UNIT_ROOTS = path.join(r.root, 'roots');
        fakeShow(r, { out: loaded(`DV_APP_CONFIG=${file}`, clear ? '' : 'EnvironmentFiles=/etc/default/dvhub (ignore_errors=no)\n') });
        const s = r.settings();
        const old = path.join(r.box, 'releases', '1.0.11');
        assert.match(String(H.switchRefusal(s, '1.0.11', '1.0.12')), clear ? (keep ? /1\.0\.11 kennt das eingestellte Herstellerprofil „huawei-sun2000“ nicht/ : /^null$/) : /nicht sicher, ob 1\.0\.11 .*Pfad der Config nicht sicher/);
        if (!clear) assert.equal(H.switchRefusal(s, '1.0.13', '1.0.12'), null, 'sicher neuere Version geht');
        assert.equal(H.unsafeReturnProfile(s, '1.0.12', old), keep ? 'huawei-sun2000' : null);
        assert.equal((await r.run('_job', 'resume')).code, 1);
        assert.deepEqual([r.current(), r.status().result], keep ? ['releases/1.0.12', 'kept'] : ['releases/1.0.11', 'rolled_back']);
        assert.equal(readState(r).pending, null);
      } finally { r.close(); }
    });
  }
}

for (const [name, answer] of [['hängt', { how: 'hängt' }], ['meldet einen Fehler', { code: 1 }], ['antwortet unklar', { out: loaded("X=$'a'") }]]) {
  test(`systemctl show ${name}: ein normales Update läuft durch`, { timeout: 90000 }, async () => {
    const r = await makeRig();
    try {
      r.seed('1.0.11', 'stable', { extraFiles: profiles({}) });
      r.env.DVHUB_RELEASE_TEST_UNIT_ROOTS = path.join(r.root, 'roots');
      setCfg(r, { manufacturer: 'victron' });
      fakeShow(r, answer);
      r.publish({ version: '1.0.12', extraFiles: profiles({}) });
      assert.equal((await r.run('_job', 'install', 'latest', 'stable')).code, 0, JSON.stringify(r.status()));
      assert.deepEqual([r.current(), r.status().state], ['releases/1.0.12', 'ok']);
    } finally { r.close(); }
  });
}
