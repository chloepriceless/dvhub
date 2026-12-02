// M30, Auflage A2: Ordner in /run für das Lebenszeichen. Root fasst nur echte Ordner an, die root oder dem erwarteten
// Dienstnutzer gehören, folgt nie einem Verweis, ändert nichts rekursiv und macht nichts für alle beschreibbar. Der
// Dienstnutzer kommt aus der echten DVhub-Unit. Passt etwas nicht, gilt der alte Pfad, und der Grund wird einmal gemeldet.
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { ensureServiceRunDir, expectedServiceUser, readRunHeartbeat, shouldReportOnce } from '../services/inverter/sungrow-forced-guard.js';
import { box, EMS_MODE } from './helpers/sungrow-m30-rig.js';

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const SCRIPT = path.join(ROOT, 'sungrow-provision.sh');
const me = process.getuid();
const mode = (p) => fs.lstatSync(p).mode & 0o7777;
function tmp(t) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-m30-a2-')));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const data = path.join(dir, 'data'); fs.mkdirSync(data);
  return { dir, data, run: path.join(dir, 'run'), user: { uid: me, gid: fs.statSync(data).gid } };
}

/** fs mit gestellten Besitzern (root-Fälle ohne root) und Mitschrift aller Änderungen. */
function ownedFs({ dataUid, runUid, runMode = 0o750, runGid = 5 }) {
  const changes = [];
  return {
    changes,
    statSync: () => ({ uid: dataUid }),
    mkdirSync: () => { throw Object.assign(new Error('EEXIST'), { code: 'EEXIST' }); },
    openSync: (p, flags) => { assert.ok(flags & fs.constants.O_NOFOLLOW, 'O_NOFOLLOW'); assert.ok(flags & fs.constants.O_DIRECTORY, 'O_DIRECTORY'); return 42; },
    fstatSync: () => ({ uid: runUid, gid: runGid, mode: 0o040000 | runMode }),
    fchmodSync: (fd, m) => changes.push(['chmod', fd, m]),
    fchownSync: (fd, u, g) => changes.push(['chown', fd, u, g]),
    closeSync: () => {},
  };
}

test('A2: Ordner wird mit 0750 angelegt, auch bei offener umask; zweiter Lauf ändert nichts', (t) => {
  const b = tmp(t);
  const old = process.umask(0);
  try { assert.deepEqual(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: b.user }), { ok: true, uid: me, repaired: false }); } finally { process.umask(old); }
  assert.equal(mode(b.run), 0o750);
  const before = fs.statSync(b.run).ctimeMs;
  assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: b.user }).ok, true);
  assert.equal(fs.statSync(b.run).ctimeMs, before);
});

test('A2: für alle beschreibbar (auch mit Sonderbits) wird zu 0750; Inhalte darin bleiben unberührt (nicht rekursiv)', (t) => {
  const b = tmp(t);
  fs.mkdirSync(b.run);
  const file = path.join(b.run, 'x'); fs.writeFileSync(file, 'x'); fs.chmodSync(file, 0o640);
  for (const m of [0o777, 0o1777, 0o2775]) {
    fs.chmodSync(b.run, m);
    assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: b.user }).ok, true);
    assert.equal(mode(b.run), 0o750);
    assert.equal(mode(file), 0o640);
  }
});

test('A2: Verweis oder Datei statt Ordner wird nie verfolgt oder verändert', (t) => {
  const b = tmp(t);
  const target = path.join(b.dir, 'ziel'); fs.mkdirSync(target); fs.chmodSync(target, 0o701);
  fs.symlinkSync(target, b.run);
  assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: b.user }).reason, 'run_dir_unusable');
  assert.equal(mode(target), 0o701, 'Ziel des Verweises unverändert');
  assert.equal(fs.lstatSync(b.run).isSymbolicLink(), true);
  fs.unlinkSync(b.run); fs.writeFileSync(b.run, 'datei', { mode: 0o600 });
  assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: b.user }).reason, 'run_dir_unusable');
  assert.equal(fs.readFileSync(b.run, 'utf8'), 'datei');
  assert.equal(mode(b.run), 0o600);
});

test('A2 als root: Besitz nur übergeben, wenn der Ordner root oder dem erwarteten Nutzer gehört und der Datenordner passt', () => {
  const user = { uid: 998, gid: 997 };
  const call = (fsImpl, u = user) => ensureServiceRunDir({ runDir: '/run/x', dataDir: '/data', user: u, fsImpl, selfUid: 0 });
  let f = ownedFs({ dataUid: 998, runUid: 0, runGid: 0, runMode: 0o777 });
  assert.deepEqual(call(f), { ok: true, uid: 998, repaired: true });
  assert.deepEqual(f.changes, [['chmod', 42, 0o750], ['chown', 42, 998, 997]], 'erst schließen, dann übergeben');
  f = ownedFs({ dataUid: 998, runUid: 998, runGid: 997 });
  assert.deepEqual(call(f), { ok: true, uid: 998, repaired: false });
  assert.deepEqual(f.changes, [], 'passt schon');
  for (const [name, opts, reason, u] of [
    ['fremder Besitzer, für alle beschreibbar', { dataUid: 998, runUid: 1234, runMode: 0o777 }, 'run_dir_owner_unexpected', user],
    ['Datenordner gehört root, Dienst läuft als 998', { dataUid: 0, runUid: 0 }, 'data_dir_owner_unexpected', user],
    ['Dienst läuft als root, Datenordner gehört 998', { dataUid: 998, runUid: 0 }, 'data_dir_owner_unexpected', { uid: 0, gid: 0 }],
    ['Dienstnutzer unbekannt (alte Unit)', { dataUid: 998, runUid: 0, runMode: 0o777 }, 'service_user_unknown', null],
  ]) {
    f = ownedFs(opts);
    assert.equal(call(f, u).reason, reason, name);
    assert.deepEqual(f.changes, [], `${name}: nichts geändert`);
  }
});

// Die Linux-Suite und die CI laufen ohne root und lassen diesen Test aus. M30_REQUIRE_ROOT=1 (eigener Container mit root)
// macht daraus eine Pflicht: Ohne root scheitert er dann, statt still ausgelassen zu werden.
const rootRequired = process.env.M30_REQUIRE_ROOT === '1';
test('A2 mit echtem root: Besitz geht an den Besitzer des Datenordners, nur am Ordner selbst', { skip: me !== 0 && !rootRequired && 'nur als root' }, (t) => {
  assert.equal(me, 0, `nicht als root gestartet (uid ${me})`);
  t.diagnostic(`lief als uid ${me}`);
  const b = tmp(t);
  fs.chownSync(b.data, 12345, 12346);
  fs.mkdirSync(b.run); const file = path.join(b.run, 'x'); fs.writeFileSync(file, '');
  assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: { uid: 12345, gid: 12346 } }).ok, true);
  const st = fs.statSync(b.run);
  assert.deepEqual([st.uid, st.gid, mode(b.run), fs.statSync(file).uid], [12345, 12346, 0o750, 0]);
  fs.chownSync(b.run, 23456, 23456); fs.chmodSync(b.run, 0o700);
  assert.equal(ensureServiceRunDir({ runDir: b.run, dataDir: b.data, user: { uid: 12345, gid: 12346 } }).reason, 'run_dir_owner_unexpected');
  assert.deepEqual([fs.statSync(b.run).uid, mode(b.run)], [23456, 0o700]);
});

test('A2: Dienstnutzer aus der Umgebung — nur zwei ganze Zahlen gelten (auch 0)', () => {
  assert.deepEqual(expectedServiceUser({ DVHUB_SERVICE_UID: '0', DVHUB_SERVICE_GID: '0' }), { uid: 0, gid: 0 });
  for (const env of [{}, { DVHUB_SERVICE_UID: '5' }, { DVHUB_SERVICE_UID: '', DVHUB_SERVICE_GID: '5' }, { DVHUB_SERVICE_UID: '-1', DVHUB_SERVICE_GID: '5' }, { DVHUB_SERVICE_UID: 'dvhub', DVHUB_SERVICE_GID: 'dvhub' }]) {
    assert.equal(expectedServiceUser(env), null, JSON.stringify(env));
  }
});

test('A2: Lebenszeichen in /run zählt nur als normale Datei des Dienstnutzers', (t) => {
  const b = tmp(t);
  const f = path.join(b.dir, 'hb.json');
  fs.writeFileSync(f, JSON.stringify({ bootMs: 5, bootId: 'a', endpointKey: 'k' }));
  assert.deepEqual(readRunHeartbeat(f, { uid: me }), { bootMs: 5, bootId: 'a', endpointKey: 'k' });
  assert.equal(readRunHeartbeat(f, { uid: me + 1 }), null, 'gehört einem anderen Nutzer');
  const link = path.join(b.dir, 'link'); fs.symlinkSync(f, link);
  assert.equal(readRunHeartbeat(link, { uid: me }), null, 'Verweis');
});

test('A2: jeder Grund wird einmal gemeldet, nach Erholung wieder; fremd beschreibbarer Merkordner → lieber erneut melden', (t) => {
  const b = tmp(t);
  const dir = path.join(b.dir, 'wd');
  const ask = (r) => shouldReportOnce(r, { dir });
  assert.deepEqual([ask('a'), ask('a'), ask('b'), ask('b')], [true, false, true, false]);
  assert.deepEqual([ask(null), ask('b')], [false, true]);
  fs.chmodSync(dir, 0o777);
  assert.deepEqual([ask('b'), ask('b')], [true, true]);
  assert.equal(ask(null), false);
});

for (const [name, extraEnv, spoil] of [
  ['Dienstnutzer unbekannt (alte Unit)', { DVHUB_SERVICE_UID: undefined }, () => {}],
  ['Datenordner gehört einem anderen Nutzer', { DVHUB_SERVICE_UID: String(me + 1) }, () => {}],
  ['Ordner ist ein Verweis', {}, (b) => { const real = `${b.dir.run}-echt`; fs.renameSync(b.dir.run, real); fs.symlinkSync(real, b.dir.run); }],
]) {
  test(`A2 im echten Watchdog: ${name} → frisches /run zählt nicht, es entscheidet der alte Pfad; eine Meldung`, async () => {
    const b = await box();
    try {
      spoil(b);
      await b.drive(10_000);
      let r = await b.watchdog({ extraEnv });
      assert.match(r.out, /Ordner in \/run nicht nutzbar/, r.out);
      assert.match(r.out, /kein Eingriff.*heartbeat_fresh.*"source":"data"/, r.out);
      r = await b.watchdog({ extraEnv });
      assert.doesNotMatch(r.out, /nicht nutzbar/, 'nur einmal gemeldet');
      b.fail.set(b.dir.data, 'ENOSPC');
      await b.drive(200_000); // /run wird weiter frisch geschrieben, ist aber nicht vertrauenswürdig
      r = await b.watchdog({ extraEnv });
      assert.match(r.out, /orphaned_forced/, 'wie auf der Basis');
      assert.equal(b.mode(), EMS_MODE.SELF);
    } finally { await b.close(); }
  });
}

test('A2: gelöschter Ordner ist nach einem Watchdog-Lauf wieder da, DVhub schreibt ohne Neustart weiter', async () => {
  const b = await box();
  try {
    await b.drive(10_000);
    fs.rmSync(b.dir.run, { recursive: true });
    await b.drive(10_000);
    assert.equal(fs.existsSync(b.dir.run), false, 'DVhub legt ihn nicht selbst an');
    assert.match((await b.watchdog()).out, /heartbeat_fresh/);
    assert.equal(mode(b.dir.run), 0o750);
    await b.drive(5_000);
    assert.equal(JSON.parse(fs.readFileSync(b.paths.runHb, 'utf8')).bootMs, b.c.bootMs);
  } finally { await b.close(); }
});

test('--prepare legt nur den Ordner an: keine Konfiguration, kein Modbus, keine Rücknahme', async () => {
  const b = await box();
  try {
    await b.drive(10_000);
    b.hang(600_000);
    fs.rmSync(b.dir.run, { recursive: true });
    fs.writeFileSync(b.configPath, '{ kaputt');
    const r = spawnSync(process.execPath, [path.join(ROOT, 'dvhub', 'scripts', 'sungrow-forced-watchdog.mjs'), '--prepare'],
      { encoding: 'utf8', env: { PATH: process.env.PATH, DATA_DIR: b.dir.data, DV_APP_CONFIG: b.configPath, ...b.env } });
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout, /Ordner in \/run geprüft/);
    assert.equal(mode(b.dir.run), 0o750);
    assert.deepEqual(b.mb.writes, []);
    assert.equal(b.mode(), EMS_MODE.FORCED);
    assert.deepEqual(fs.readdirSync(b.dir.etc).filter((f) => f.includes('broken')), [], 'Konfiguration nicht angefasst');
  } finally { await b.close(); }
});

// --- Provisionierung: Dienstnutzer aus der echten Unit (systemctl-Attrappe) --------------------------------------------
function provision(t, props, { container = false } = {}) {
  const b = tmp(t);
  const [app, bin, sysd] = ['app', 'bin', 'systemd'].map((n) => { const p = path.join(b.dir, n); fs.mkdirSync(p); return p; });
  fs.mkdirSync(path.join(app, 'scripts'));
  fs.writeFileSync(path.join(app, 'scripts', 'sungrow-forced-watchdog.mjs'), "// '--prepare'\n");
  fs.writeFileSync(path.join(app, 'config.json'), JSON.stringify({ manufacturer: 'sungrow' }));
  const exe = (name, text) => fs.writeFileSync(path.join(bin, name), `#!/usr/bin/env bash\n${text}\n`, { mode: 0o755 });
  exe('systemctl', `if [[ "$1" == show ]]; then\n  case "$3" in\n${Object.entries(props).map(([k, v]) => `    ${k}) echo "${v}";;`).join('\n')}\n  esac\nfi\nexit 0`);
  exe('systemd-detect-virt', container ? 'echo lxc; exit 0' : 'echo none; exit 1');
  exe('id', 'case "$1 $3" in "-u dvhub") echo 998;; "-g dvhub") echo 997;; "-u 1234") exit 1;; "-g 1234") exit 1;; *) exit 1;; esac');
  exe('getent', 'case "$1 $2" in "group dvhub") echo "dvhub:x:997:";; "group energie") echo "energie:x:555:";; *) exit 2;; esac');
  exe('node', 'echo "$DVHUB_SERVICE_UID:$DVHUB_SERVICE_GID $DATA_DIR $2" >> "$PREPARED"');
  const prepared = path.join(b.dir, 'prepared');
  const env = { PATH: `${bin}:/usr/bin:/bin`, INSTALL_DIR: b.dir, APP_DIR: app, DATA_DIR: b.data, DV_APP_CONFIG: path.join(app, 'config.json'), SYSTEMD_DIR: sysd, NODE_BIN: path.join(bin, 'node'), PREPARED: prepared, SERVICE_USER: 'falsche-annahme' };
  const r = spawnSync('/bin/bash', [SCRIPT], { env, encoding: 'utf8' });
  assert.equal(r.status, 0, r.stderr);
  const read = (p) => (fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : '');
  const unit = read(path.join(sysd, 'dvhub-sungrow-watchdog.service'));
  return { out: r.stdout, unit, dropin: read(path.join(sysd, 'dvhub.service.d', 'sungrow-forced-release.conf')), prepared: read(prepared).trim(), data: b.data,
    ids: [/^Environment=DVHUB_SERVICE_UID=(.*)$/m.exec(unit)?.[1] ?? null, /^Environment=DVHUB_SERVICE_GID=(.*)$/m.exec(unit)?.[1] ?? null] };
}
const loaded = { LoadState: 'loaded', DynamicUser: 'no', User: '', Group: '' };
for (const [name, props, ids] of [
  ['Normalfall (User=dvhub, Group=dvhub wie in install.sh)', { ...loaded, User: 'dvhub', Group: 'dvhub' }, ['998', '997']],
  ['unbekannte Gruppe', { ...loaded, User: 'dvhub', Group: 'gibtsnicht' }, null],
  ['benannter Nutzer ohne Group=', { ...loaded, User: 'dvhub' }, ['998', '997']],
  ['benannter Nutzer mit anderer Gruppe', { ...loaded, User: 'dvhub', Group: 'energie' }, ['998', '555']],
  ['numerischer Nutzer ohne Konto mit numerischer Gruppe', { ...loaded, User: '1234', Group: '4321' }, ['1234', '4321']],
  ['numerischer Nutzer ohne Konto und ohne Gruppe', { ...loaded, User: '1234' }, null],
  ['fehlendes User= (root)', loaded, ['0', '0']],
  ['unbekannter Nutzer', { ...loaded, User: 'gibtsnicht', Group: '5' }, null],
  ['DynamicUser', { ...loaded, DynamicUser: 'yes', User: 'dvhub' }, null],
  ['Unit nicht geladen', { ...loaded, LoadState: 'not-found' }, null],
  ['systemctl antwortet nicht', {}, null],
]) {
  test(`Provisionierung: ${name} → ${ids ? ids.join(':') : 'keine Angabe, alter Pfad'}`, (t) => {
    const p = provision(t, props);
    assert.deepEqual(p.ids, ids ?? [null, null]);
    assert.match(p.unit, /^ExecStart=.*sungrow-forced-watchdog\.mjs$/m, 'der Watchdog läuft in jedem Fall');
    assert.equal(p.prepared, ids ? `${ids.join(':')} ${p.data} --prepare` : '');
    if (!ids) assert.match(p.out, /nicht eindeutig/);
    assert.doesNotMatch(p.dropin + p.unit, /RuntimeDirectory|StateDirectory/, 'nichts, was den Start verhindern kann');
  });
}
test('Provisionierung im Container/LXC: unverändert — nichts eingehängt, kein Ordner', (t) => {
  const p = provision(t, { ...loaded, User: 'dvhub' }, { container: true });
  assert.deepEqual([p.unit, p.dropin, p.prepared], ['', '', '']);
});
