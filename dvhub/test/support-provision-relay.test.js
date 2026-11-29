// test/support-provision-relay.test.js — beide Einrichtungswege und relay.json (M31a):
// volle Platte, kaputte Zustände, fehlendes flock, Update neben laufendem DVhub.
// Kein Netz, keine echten Systembefehle: die Skripte laufen im Testordner.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { OLD, RELAY_OK, ROOT, box, docker, native } from './helpers/relay-box.js';

for (const [name, run] of [['Docker', docker], ['nativ', native]]) {
  test(`${name}: nichts geändert → relay.json wird nicht neu geschrieben`, () => {
    const b = box();
    try {
      fs.utimesSync(b.rj, OLD, OLD);
      const r = run(b);
      assert.equal(r.status, 0, r.stderr + r.stdout);
      assert.equal(fs.readFileSync(b.rj, 'utf8'), RELAY_OK);
      assert.equal(fs.statSync(b.rj).mtimeMs, OLD.getTime());
    } finally { b.done(); }
  });
  // Andere Werte für Host usw.: hier MUSS geschrieben werden, also zeigt sich, ob es atomar ist.
  for (const [what, relay] of [['Änderung nötig', RELAY_OK.replace('support.dvhub.de', 'alt.invalid')], ['kaputt', '{"host":"support.dv']]) {
    test(`${name}: Platte voll, relay.json ${what} → Datei bleibt bytegleich`, () => {
      const b = box({ relay });
      try {
        run(b, { full: true });
        assert.equal(fs.readFileSync(b.rj, 'utf8'), relay);
        assert.deepEqual(fs.readdirSync(b.sup).filter((f) => /relay\.json.+/.test(f)), [], 'keine Zwischendatei bleibt liegen');
      } finally { b.done(); }
    });
  }
}

for (const [what, relay] of [['Änderung nötig', RELAY_OK.replace('support.dvhub.de', 'alt.invalid')], ['leer', '']]) {
  test(`Docker: Platte voll, relay.json ${what} → DVhub startet, ohne SSH-Dienst`, () => {
    const b = box({ relay });
    try {
      const r = docker(b, { full: true });
      assert.match(r.stdout, /GESTARTET SSHD=(?!1)/, `Status ${r.status}: ${r.stderr}`);
    } finally { b.done(); }
  });
}
test('Docker: relay.json ist keine normale Datei → DVhub startet ohne SSH-Dienst, der Eintrag bleibt', () => {
  const b = box({ relay: 'DIR' });
  try {
    const r = docker(b);
    assert.match(r.stdout, /GESTARTET SSHD=(?!1)/, `Status ${r.status}: ${r.stderr}`);
    assert.equal(fs.statSync(b.rj).isDirectory(), true);
  } finally { b.done(); }
});
test('Docker: abgeschalteter Login lässt sich nicht entfernen → DVhub startet, SSH-Dienst gesperrt', () => {
  const b = box({ localUser: false });
  try {
    fs.mkdirSync(path.join(b.sup, 'support_authorized_keys', 'x'), { recursive: true }); // rm -f scheitert
    const r = docker(b);
    assert.match(r.stdout, /GESTARTET SSHD=(?!1)/, `Status ${r.status}: ${r.stderr}`);
  } finally { b.done(); }
});
test('Docker: alles in Ordnung → der SSH-Dienst wird ausdrücklich freigegeben', () => {
  const b = box();
  try {
    const r = docker(b);
    assert.match(r.stdout, /GESTARTET SSHD=1\b/, `Status ${r.status}, Ausgabe: ${r.stdout.trim().split('\n').at(-1)}`);
  } finally { b.done(); }
});

test('Docker: DVHUB_SUPPORT_SSHD_READY=1 von außen zählt nicht', () => {
  const b = box({ localUser: false });
  try {
    const r = spawnSync('/bin/sh', [path.join(ROOT, 'docker', 'docker-entrypoint.sh'), '/bin/sh', '-c', 'echo "GESTARTET SSHD=${DVHUB_SUPPORT_SSHD_READY:-}"'], {
      encoding: 'utf8', timeout: 30_000,
      env: { ...b.env(false), DVHUB_SUPPORT_SSHD_READY: '1', DV_APP_CONFIG: path.join(b.conf, 'config.json'), DV_DATA_DIR: b.data, DVHUB_APP_DIR: path.join(ROOT, 'dvhub'),
        DVHUB_SCRIPTS_DIR: path.join(b.dir, 'keine-skripte'), DVHUB_WAIT_FOR_DB: '0', DVHUB_AUTO_HEAP: '0' },
    });
    assert.match(r.stdout, /GESTARTET SSHD=\s*$/m, r.stderr);
    assert.equal(fs.existsSync(path.join(b.sup, 'support_authorized_keys')), false);
  } finally { b.done(); }
});
for (const [what, prep] of [
  ['sshd_config', (b) => b],
  ['support_authorized_keys', (b) => b],
  ['known_hosts', (b) => b],
  ['relay.json', (b) => b],
  ['sshd_host_ed25519', (b) => b],
]) {
  test(`Docker: ${what} ist ein Verweis → kein SSH-Dienst, das Ziel bleibt unverändert`, () => {
    const b = prep(box());
    try {
      const f = path.join(b.sup, what);
      const target = path.join(b.dir, 'ziel');
      const content = fs.existsSync(f) ? fs.readFileSync(f) : Buffer.from('fremd');
      fs.writeFileSync(target, content, { mode: 0o640 });
      fs.rmSync(f, { force: true });
      fs.symlinkSync(target, f);
      const r = docker(b);
      assert.match(r.stdout, /GESTARTET SSHD=\s*$/m, `Status ${r.status}: ${r.stderr}`);
      assert.deepEqual(fs.readFileSync(target), content);
      assert.equal(fs.statSync(target).mode & 0o777, 0o640, 'Rechte des Ziels unverändert');
    } finally { b.done(); }
  });
}
for (const what of ['known_hosts', 'relay_id_ed25519', 'sshd_host_ed25519']) {
  test(`Docker: ${what} ist ein Verweis ins Leere oder auf eine fremde Datei → root schreibt nicht hindurch`, () => {
    for (const before of [null, 'fremder Inhalt']) {
      const b = box({ localUser: false });
      try {
        // Ersatz für ssh-keygen: schreibt wie das echte durch einen Verweis.
        fs.writeFileSync(path.join(b.dir, 'bin', 'ssh-keygen'), '#!/bin/sh\nwhile [ "$1" != "-f" ]; do shift; done\necho NEU > "$2"; echo NEU > "$2.pub"\n', { mode: 0o755 });
        const target = path.join(b.dir, 'ziel');
        if (before !== null) fs.writeFileSync(target, before);
        const f = path.join(b.sup, what);
        fs.rmSync(f); fs.symlinkSync(target, f);
        fs.writeFileSync(path.join(b.sup, 'support_authorized_keys'), 'alt');
        assert.match(docker(b).stdout, /GESTARTET SSHD=\s*$/m);
        assert.equal(fs.existsSync(target) ? fs.readFileSync(target, 'utf8') : null, before);
        assert.equal(fs.existsSync(path.join(b.sup, 'support_authorized_keys')), false, 'abgeschalteter Login wird trotzdem entfernt');
      } finally { b.done(); }
    }
  });
}
for (const key of ['relay_id_ed25519', 'sshd_host_ed25519', 'relay_id_ed25519.pub']) {
  test(`Docker: ${key} ist leer → DVhub startet ohne SSH-Dienst`, () => {
    const b = box();
    try {
      assert.match(docker(b).stdout, /GESTARTET SSHD=1\b/, 'Vorbedingung: gesund wird SSH freigegeben');
      fs.writeFileSync(path.join(b.sup, key), '');
      assert.match(docker(b).stdout, /GESTARTET SSHD=\s*$/m);
    } finally { b.done(); }
  });
}
test('nativ: Config unlesbar → kein neuer Login und ein vorhandener bleibt; fehlt sie ganz, gilt „an“', () => {
  for (const [config, exists, want] of [['{kaputt', false, 'keep'], ['{kaputt', true, 'keep'], ['[]', false, 'keep'], [null, false, 'add'], ['{}', false, 'add']]) {
    const b = box();
    try {
      const cfg = path.join(b.conf, 'config.json');
      if (config === null) fs.rmSync(cfg); else fs.writeFileSync(cfg, config);
      const bin = path.join(b.dir, 'bin');
      const log = path.join(b.dir, 'aufrufe');
      fs.writeFileSync(log, '');
      const stub = (n, body) => fs.writeFileSync(path.join(bin, n), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
      stub('id', `if [ "$1" = "-u" ]; then echo 1000; exit 0; fi; exit ${exists ? 0 : 1}`);
      for (const n of ['useradd', 'userdel']) stub(n, `echo ${n} >> "${log}"; exit 0`);
      stub('getent', `echo "dvhub-support:x:1:1::${b.dir}/heim:/bin/bash"`);
      const src = fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8')
        .replace('"${EUID}" -ne 0', '0 -ne 0').replaceAll('/etc/systemd/system', path.join(b.dir, 'kein-systemd'));
      const f = path.join(b.dir, 'p.sh'); fs.writeFileSync(f, src);
      fs.symlinkSync(path.join(ROOT, 'dvhub'), path.join(b.dir, 'dvhub'));
      spawnSync('bash', [f], { encoding: 'utf8', timeout: 30_000, env: { ...b.env(false), SERVICE_USER: 'x', DATA_DIR: b.data, CONFIG_PATH: cfg, SUPPORT_LOCAL_USER: '', INSTALL_DIR: b.dir } });
      assert.equal(fs.readFileSync(log, 'utf8').trim(), want === 'add' ? 'useradd' : '', `Config ${config}, Login da: ${exists}`);
      if (want === 'keep') assert.equal(fs.existsSync(path.join(b.dir, 'heim')), false, 'kein authorized_keys angelegt');
    } finally { b.done(); }
  }
});
test('nativ: klappt nur relay.json nicht, läuft der Rest weiter und der Exit-Code ist 4', () => {
  const b = box({ relay: 'DIR' });
  try {
    const r = native(b);
    assert.equal(r.status, 4, r.stderr);
    assert.match(r.stdout, /appliance-id=test-box-1/);
    assert.equal(fs.statSync(b.rj).isDirectory(), true);
  } finally { b.done(); }
});

for (const [what, stubFlock] of [['fehlt (127)', 'exit 127'], ['kann nicht sperren (71)', 'exit 71']]) {
  test(`flock ${what}: nativ läuft der Rest weiter (Exit 4, Warnung), relay.json bleibt unverändert`, () => {
    const b = box({ relay: RELAY_OK.replace('support.dvhub.de', 'alt.invalid') });
    try {
      fs.writeFileSync(path.join(b.dir, 'bin', 'flock'), `#!/bin/sh\n${stubFlock}\n`, { mode: 0o755 });
      const before = fs.readFileSync(b.rj, 'utf8');
      const r = native(b);
      assert.equal(r.status, 4, r.stderr);
      assert.match(r.stderr, /WARN: relay\.json nicht aktualisiert/);
      assert.match(r.stdout, /appliance-id=test-box-1/, 'die übrige Einrichtung ist gelaufen');
      assert.equal(fs.readFileSync(b.rj, 'utf8'), before);
    } finally { b.done(); }
  });
  test(`flock ${what}: Docker startet DVhub ohne SSH-Dienst, relay.json bleibt unverändert`, () => {
    const b = box();
    try {
      assert.match(docker(b).stdout, /GESTARTET SSHD=1\b/, 'Vorbedingung: mit Sperre wird SSH freigegeben');
      fs.writeFileSync(path.join(b.dir, 'bin', 'flock'), `#!/bin/sh\n${stubFlock}\n`, { mode: 0o755 });
      const before = fs.readFileSync(b.rj, 'utf8');
      const r = docker(b);
      assert.match(r.stdout, /GESTARTET SSHD=\s*$/m, `Status ${r.status}: ${r.stderr}`);
      assert.equal(fs.readFileSync(b.rj, 'utf8'), before);
    } finally { b.done(); }
  });
}
test('post-update.sh: eine gescheiterte Support-Einrichtung bricht weder Update noch Start ab', () => {
  const text = fs.readFileSync(path.join(ROOT, 'post-update.sh'), 'utf8');
  const start = text.indexOf('if [[ -f "$INSTALL_DIR/support-provision.sh" ]]; then');
  const block = text.slice(start, text.indexOf('\nfi\n', start) + 4);
  for (const code of [4, 1]) {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'm31a-pu-'));
    try {
      fs.writeFileSync(path.join(dir, 'support-provision.sh'), `exit ${code}\n`);
      const r = spawnSync('bash', ['-c', `set -euo pipefail\npu_bounded() { shift; "$@"; }\nINSTALL_DIR="$1"; SERVICE_USER=x; SERVICE_NAME=dvhub; DATA_DIR=x; CONFIG_PATH=x\n${block}\necho WEITER`, 'bash', dir], { encoding: 'utf8' });
      assert.equal(r.status, 0, r.stderr);
      assert.match(r.stdout, /WEITER/);
      assert.match(r.stderr, /Support-Provisioning fehlgeschlagen \(non-fatal\)/);
      assert.ok(fs.readFileSync(path.join(ROOT, 'support-provision.sh'), 'utf8').trimEnd().endsWith('exit "$PROV_RC"'), 'Exit 4 kommt auch wirklich oben an');
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
  }
});

test('Update neben laufendem DVhub: relay.json bleibt unberührt, der Neustart holt es nach', () => {
  const old = RELAY_OK.replace('support.dvhub.de', 'alt.invalid');
  // Jeder Dienstzustand und jeder Dateizustand, aber nicht jede Kombination (Laufzeit).
  for (const [state, relays] of [['active', [old, '', '{kaputt', null]], ['reloading', [old]], ['deactivating', [old]], ['refreshing', [old]]]) {
    for (const relay of relays) {
      const b = box({ relay: relay ?? '' });
      try {
        if (relay === null) fs.rmSync(b.rj);
        // Erster Lauf: post-update.sh neben dem noch laufenden (alten) DVhub.
        const r = native(b, { env: { TEST_ACTIVE_STATE: state } });
        assert.equal(r.status, 0, r.stderr);
        assert.match(r.stdout, /DVhub läuft — relay\.json wird beim nächsten Start geprüft/);
        assert.equal(fs.existsSync(b.rj) ? fs.readFileSync(b.rj, 'utf8') : null, relay, state);
        // Dazwischen speichert das alte DVhub Ports. Zweiter Lauf: ExecStartPre.
        fs.writeFileSync(b.rj, JSON.stringify({ shellPort: 49120, webPort: 49121 }));
        assert.equal(native(b).status, 0);
        assert.deepEqual(JSON.parse(fs.readFileSync(b.rj, 'utf8')), { shellPort: 49120, webPort: 49121, host: 'support.dvhub.de', port: 47821, user: 'dvhub-support' });
      } finally { b.done(); }
    }
  }
});
test('Dienstname: eigener Name gilt, mit und ohne .service; ohne Angabe dvhub', () => {
  for (const [env, want] of [[{ SERVICE_NAME: 'dvhub2' }, 'dvhub2.service'], [{ SERVICE_NAME: '', DV_SERVICE_NAME: 'dvhub3.service' }, 'dvhub3.service'], [{}, 'dvhub.service']]) {
    const b = box();
    try {
      const seen = path.join(b.dir, 'gefragt');
      fs.writeFileSync(path.join(b.dir, 'bin', 'systemctl'), `#!/bin/sh\n[ "$1" = show ] && echo "$*" >> "${seen}" && echo inactive\nexit 0\n`, { mode: 0o755 });
      assert.equal(native(b, { env }).status, 0);
      assert.equal(fs.readFileSync(seen, 'utf8').trim().split('\n')[0], `show -p ActiveState --value ${want}`);
    } finally { b.done(); }
  }
  for (const f of ['post-update.sh', 'install.sh']) {
    assert.match(fs.readFileSync(path.join(ROOT, f), 'utf8'), /SERVICE_NAME="\$SERVICE_NAME" DATA_DIR="\$DATA_DIR" CONFIG_PATH="\$CONFIG_PATH"[^\n]*\\\n\s*bash "\$INSTALL_DIR\/support-provision\.sh"/, f);
  }
});
