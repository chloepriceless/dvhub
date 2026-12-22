// test/sungrow-provision-script.test.js — SG-1 a (Christin 06.12.2026): kein Schreibweg außerhalb des Tors.
// sungrow-provision.sh entfernt beim Update/Install die frühere Absicherung C2 (ExecStopPost-Drop-in) und C4
// (Box-Watchdog-Timer) auf jeder Box und legt nichts mehr an. Die beiden Skripte sind wirkungslose Platzhalter.
// Getestet mit einer systemctl-Attrappe und einem überschreibbaren SYSTEMD_DIR (kein Root/echtes systemd nötig).
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const SCRIPT = path.join(ROOT, 'sungrow-provision.sh');

function setup({ manufacturer = 'sungrow', optOut = false } = {}) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-sg-prov-')));
  const data = path.join(dir, 'data');
  const app = path.join(dir, 'app');
  const bin = path.join(dir, 'bin');
  const sysd = path.join(dir, 'systemd');
  for (const d of [data, app, bin, sysd]) fs.mkdirSync(d, { recursive: true });
  const cfg = path.join(app, 'config.json');
  fs.writeFileSync(cfg, JSON.stringify({ manufacturer, victron: { host: '192.0.2.5' } }));
  if (optOut) fs.writeFileSync(path.join(data, '.no-sungrow-watchdog'), '');
  const calls = path.join(dir, 'calls.log');
  // systemctl-Attrappe: protokolliert; is-enabled meldet aktiv, sobald der Timer existiert.
  fs.writeFileSync(path.join(bin, 'systemctl'), [
    '#!/usr/bin/env bash',
    'echo "systemctl $*" >> "$CALLS"',
    'if [[ "$1" == "is-enabled" ]]; then [[ -f "$SYSTEMD_DIR/dvhub-sungrow-watchdog.timer" ]] && exit 0 || exit 1; fi',
    'exit 0',
  ].join('\n'), { mode: 0o755 });
  // systemd-detect-virt: „none" (kein Container) — nie der Host-Wert.
  fs.writeFileSync(path.join(bin, 'systemd-detect-virt'), '#!/usr/bin/env bash\necho none\nexit 0\n', { mode: 0o755 });
  const env = {
    PATH: `${bin}:/usr/bin:/bin`,
    INSTALL_DIR: dir, APP_DIR: app, SERVICE_NAME: 'dvhub', DATA_DIR: data,
    DV_APP_CONFIG: cfg, SYSTEMD_DIR: sysd, NODE_BIN: '/usr/bin/node', CALLS: calls,
  };
  return { dir, data, app, sysd, calls, env };
}

const run = (env, args = []) => spawnSync('/bin/bash', [SCRIPT, ...args], { env, encoding: 'utf8' });
const dropin = (sysd) => path.join(sysd, 'dvhub.service.d', 'sungrow-forced-release.conf');
const wdTimer = (sysd) => path.join(sysd, 'dvhub-sungrow-watchdog.timer');
const wdSvc = (sysd) => path.join(sysd, 'dvhub-sungrow-watchdog.service');

// Altbestand einer früheren Version anlegen (wie sie die alte sungrow-provision.sh hinterlassen hat).
function legacy(sysd, { otherDropin = false } = {}) {
  fs.mkdirSync(path.join(sysd, 'dvhub.service.d'), { recursive: true });
  fs.writeFileSync(dropin(sysd), '[Service]\nExecStopPost=/usr/bin/node /opt/dvhub/dvhub/scripts/sungrow-forced-release.mjs\n');
  if (otherDropin) fs.writeFileSync(path.join(sysd, 'dvhub.service.d', 'clock.conf'), '[Service]\n');
  fs.writeFileSync(wdSvc(sysd), '[Service]\nExecStart=/usr/bin/node sungrow-forced-watchdog.mjs\n');
  fs.writeFileSync(wdTimer(sysd), '[Timer]\nOnUnitActiveSec=60s\n');
}

for (const manufacturer of ['sungrow', 'victron']) {
  test(`${manufacturer}: Update entfernt ExecStopPost-Drop-in, Watchdog-Service und -Timer, deaktiviert den Timer, lädt systemd neu`, () => {
    const { sysd, calls, env } = setup({ manufacturer });
    legacy(sysd);
    const r = run(env);
    assert.equal(r.status, 0, r.stderr);
    assert.equal(fs.existsSync(dropin(sysd)), false, 'Drop-in weg');
    assert.equal(fs.existsSync(wdSvc(sysd)), false, 'Watchdog-Service weg');
    assert.equal(fs.existsSync(wdTimer(sysd)), false, 'Watchdog-Timer weg');
    assert.equal(fs.existsSync(path.join(sysd, 'dvhub.service.d')), false, 'leerer Drop-in-Ordner weg');
    const log = fs.readFileSync(calls, 'utf8');
    assert.match(log, /disable --now dvhub-sungrow-watchdog\.timer/);
    assert.match(log, /daemon-reload/);
    assert.match(r.stdout, /entfernt \(SG-1\)/);
  });
}

test('neue Installation: legt nichts an, ruft systemctl nicht auf', () => {
  const { sysd, calls, env } = setup({ manufacturer: 'sungrow' });
  const r = run(env);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(fs.existsSync(dropin(sysd)), false);
  assert.equal(fs.existsSync(wdTimer(sysd)), false);
  assert.equal(fs.existsSync(calls), false, 'kein systemctl-Aufruf');
});

test('andere Drop-ins der DVhub-Unit bleiben stehen', () => {
  const { sysd, env } = setup({ manufacturer: 'sungrow' });
  legacy(sysd, { otherDropin: true });
  assert.equal(run(env).status, 0);
  assert.ok(fs.existsSync(path.join(sysd, 'dvhub.service.d', 'clock.conf')));
  assert.equal(fs.existsSync(dropin(sysd)), false);
});

test('--check ändert nichts und meldet den Altbestand', () => {
  const { sysd, calls, env } = setup({ manufacturer: 'sungrow' });
  legacy(sysd);
  const r = run(env, ['--check']);
  assert.equal(r.status, 0);
  assert.match(r.stdout, /noch vorhanden: ExecStopPost-Drop-in Watchdog-Timer/);
  assert.ok(fs.existsSync(dropin(sysd)) && fs.existsSync(wdTimer(sysd)));
  assert.equal(fs.existsSync(calls), false);
});

test('ohne systemctl: entfernt die Dateien trotzdem, Exit 0', () => {
  const { sysd, env, dir } = setup({ manufacturer: 'sungrow' });
  legacy(sysd);
  fs.rmSync(path.join(dir, 'bin', 'systemctl'));
  const r = run(env);
  assert.equal(r.status, 0, r.stderr);
  assert.equal(fs.existsSync(dropin(sysd)), false);
  assert.equal(fs.existsSync(wdTimer(sysd)), false);
});

test('die früheren Skripte sind wirkungslose Platzhalter: Exit 0, kein Modbus, auch mit --prepare', () => {
  for (const [name, args] of [['sungrow-forced-release.mjs', []], ['sungrow-forced-watchdog.mjs', []], ['sungrow-forced-watchdog.mjs', ['--prepare']]]) {
    const r = spawnSync(process.execPath, [path.join(ROOT, 'dvhub', 'scripts', name), ...args], { encoding: 'utf8', env: { PATH: process.env.PATH } });
    assert.equal(r.status, 0, `${name} ${args}: ${r.stderr}`);
    assert.match(r.stdout, /entfällt seit SG-1/);
    const src = fs.readFileSync(path.join(ROOT, 'dvhub', 'scripts', name), 'utf8');
    assert.doesNotMatch(src, /^\s*import /m, `${name}: kein Import (kein Modbus, kein Ladeweg)`);
  }
});
