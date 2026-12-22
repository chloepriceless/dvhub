// test/helpers/relay-box.js — Testbox für relay.json und beide Einrichtungswege (M31a).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';

// „Platte voll“: Vorab-Skript für node — Öffnen zum Schreiben leert die Datei wie
// das echte O_TRUNC, das Schreiben selbst scheitert mit ENOSPC. Betrifft nur support/.
export const HAS_FLOCK = spawnSync('sh', ['-c', 'command -v flock']).status === 0;
export const ROOT = path.resolve(import.meta.dirname, '..', '..', '..');
export const FULL = `
const fs = require('fs'); const path = require('path');
const hit = (p) => typeof p === 'string' && p.split(path.sep).includes('support');
const err = () => Object.assign(new Error('ENOSPC: no space left on device, write'), { code: 'ENOSPC', errno: -28, syscall: 'write' });
const fds = new Set(); const open = fs.openSync; const close = fs.closeSync; const write = fs.writeSync; const wf = fs.writeFileSync;
fs.openSync = (p, f, m) => { const fd = open(p, f, m); if (hit(p) && /[wa+]/.test(String(f ?? 'r')) ) fds.add(fd); return fd; };
fs.closeSync = (fd) => { fds.delete(fd); return close(fd); };
fs.writeSync = (fd, ...a) => { if (fds.has(fd)) throw err(); return write(fd, ...a); };
fs.writeFileSync = (p, d, o) => {
  if (typeof p === 'number' ? fds.has(p) : hit(p)) { if (typeof p === 'string') close(open(p, (o && o.flag) || 'w', (o && o.mode) || 0o666)); throw err(); }
  return wf(p, d, o);
};
`;
export const RELAY_OK = JSON.stringify({ host: 'support.dvhub.de', port: 47821, user: 'dvhub-support', shellPort: 49101, webPort: 49102 }, null, 2) + '\n';
export const pin = () => /^RELAY_HOSTKEY="([^"]+)"/m.exec(fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8'))[1];

export function box({ relay = RELAY_OK, localUser = true } = {}) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-')));
  const data = path.join(dir, 'data'); const sup = path.join(data, 'support'); const bin = path.join(dir, 'bin'); const conf = path.join(dir, 'conf');
  for (const d of [sup, bin, conf]) fs.mkdirSync(d, { recursive: true });
  fs.writeFileSync(path.join(data, 'appliance-id'), 'test-box-1\n');
  for (const k of ['relay_id_ed25519', 'sshd_host_ed25519']) { fs.writeFileSync(path.join(sup, k), 'TEST'); fs.writeFileSync(path.join(sup, `${k}.pub`), 'TEST'); }
  fs.writeFileSync(path.join(sup, 'known_hosts'), `[support.dvhub.de]:47821 ${pin()}\n`);
  const rj = path.join(sup, 'relay.json');
  if (relay === 'DIR') fs.mkdirSync(rj); else fs.writeFileSync(rj, relay);
  fs.writeFileSync(path.join(conf, 'config.json'), JSON.stringify({ apiToken: 'x'.repeat(40), httpPort: 8080, support: { localUser: { enabled: localUser } } }, null, 2) + '\n');
  // Attrappen: kein chown, kein useradd, kein systemctl. `id -u` meldet einen normalen Benutzer.
  const stub = (n, body) => fs.writeFileSync(path.join(bin, n), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  stub('id', 'if [ "$1" = "-u" ] && [ $# -eq 1 ]; then echo 1000; exit 0; fi; exit 1');
  stub('runuser', 'shift 3; exec "$@"');
  // macOS hat kein flock; unter Linux laufen die Skripte mit der echten Sperre.
  if (!HAS_FLOCK) stub('flock', 'shift 2; exec "$@"');
  // Wie beim Start über ExecStartPre: der Dienst ist noch nicht aktiv.
  stub('systemctl', 'if [ "$1" = show ]; then echo "${TEST_ACTIVE_STATE:-activating}"; fi; exit 0');
  for (const n of ['chown', 'useradd', 'userdel', 'getent', 'su-exec', 'setpriv', 'sudo']) stub(n, 'exit 0');
  fs.writeFileSync(path.join(dir, 'voll.cjs'), FULL);
  const env = (full) => ({
    PATH: `${bin}:${path.dirname(process.execPath)}:/usr/bin:/bin`, HOME: dir, TMPDIR: dir,
    ...(full ? { NODE_OPTIONS: `--require=${path.join(dir, 'voll.cjs')}` } : {}),
  });
  return { dir, data, sup, rj, conf, env, done: () => fs.rmSync(dir, { recursive: true, force: true }) };
}
export function docker(b, { full = false } = {}) {
  return spawnSync('/bin/sh', [path.join(ROOT, 'docker', 'docker-entrypoint.sh'), '/bin/sh', '-c', 'echo "GESTARTET SSHD=${DVHUB_SUPPORT_SSHD_READY:-}"'], {
    encoding: 'utf8', timeout: 30_000,
    env: { ...b.env(full), DV_APP_CONFIG: path.join(b.conf, 'config.json'), DV_DATA_DIR: b.data, DVHUB_APP_DIR: path.join(ROOT, 'dvhub'),
      DVHUB_SCRIPTS_DIR: path.join(b.dir, 'keine-skripte'), DVHUB_WAIT_FOR_DB: '0', DVHUB_AUTO_HEAP: '0' },
  });
}
// Ganzes support-provision.sh als Kopie: root-Prüfung übersprungen, Unit-Pfad in den Testordner.
export function native(b, { full = false, env = {} } = {}) {
  const src = fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8');
  const copy = src.replace('"${EUID}" -ne 0', '0 -ne 0').replaceAll('/etc/systemd/system', path.join(b.dir, 'kein-systemd'));
  assert.notEqual(copy, src); assert.ok(!copy.includes('/etc/systemd'));
  const f = path.join(b.dir, 'support-provision.sh'); fs.writeFileSync(f, copy);
  // Neben der Kopie liegt wie im Paket der Ordner dvhub/ (Hilfsprogramm).
  if (!fs.existsSync(path.join(b.dir, 'dvhub'))) fs.symlinkSync(path.join(ROOT, 'dvhub'), path.join(b.dir, 'dvhub'));
  return spawnSync('bash', [f], { encoding: 'utf8', timeout: 30_000,
    env: { ...b.env(full), SERVICE_USER: 'x', DATA_DIR: b.data, CONFIG_PATH: path.join(b.conf, 'config.json'), SUPPORT_LOCAL_USER: '0', INSTALL_DIR: b.dir, ...env } });
}
export const OLD = new Date('2026-01-01T00:00:00Z');
