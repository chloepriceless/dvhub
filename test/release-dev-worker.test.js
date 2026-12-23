// test/release-dev-worker.test.js — lokaler dev-Paket-Worker (scripts/release/dev-worker.sh).
// Christin 24.11.2026: der Mac baut nach jedem grünen main-Push selbst das
// dev-Paket, signiert mit dem eigenen dev-Schlüssel (Datei, kein 1Password).
// Geprüft wird die Steuerlogik auf einem Wegwerf-Repo mit
// Stellvertretern für ci-check.py, packaging/build-release.sh (Rust-Paketbau), publish-release.sh,
// ssh-keygen, docker und osascript; GitHub (API + Kanal-Index) ist ein lokaler HTTP-Server.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import http from 'node:http';
import path from 'node:path';
import { spawn, spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const repoRoot = path.resolve(fileURLToPath(new URL('..', import.meta.url)));
const WORKER = path.join(repoRoot, 'scripts/release/dev-worker.sh');
const skip = process.platform === 'win32' ? 'nur Unix' : false;

function sh(cmd, args, opts = {}) {
  const r = spawnSync(cmd, args, { encoding: 'utf8', ...opts });
  if (r.status !== 0) throw new Error(`${cmd} ${args.join(' ')}: ${r.stderr}`);
  return r.stdout.trim();
}

// Wie packaging/build-release.sh: baut den Checkout, in dem es liegt, in einen leeren Ordner --out.
const BUILD_STUB = `#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"; sha="$(git -C "$root" rev-parse HEAD)"; out=""; key=""; channel=""; archs=""
while [[ $# -gt 0 ]]; do case "$1" in --out) out="$2";; --key) key="$2";; --channel) channel="$2";; --arch) archs="$2";; *) exit 2;; esac; shift 2; done
echo "build $sha channel=$channel key=$(basename "$key") agent=\${SSH_AUTH_SOCK:-nein} docker=\${DOCKER_HOST##*/} ziel=$DVHUB_RS_TARGET_VOL" >> "$FAKE_CALLS"
[[ -z "$(git -C "$root" status --porcelain)" && ! -e "$root/bench-out/p19/ctx-alt" ]] || { echo "Bau-Checkout nicht sauber" >&2; exit 1; }
[[ ! -e "$out/release.json" ]] || { echo "Ordner belegt" >&2; exit 1; }
mkdir -p "$out" "$root/bench-out/p19/ctx-alt" "$root/bench-out/p19/gocache"; echo x > "$root/bench-out/p19/gocache/x"
v="1.1.1-dev.20261124000000.\${sha:0:8}"; arts=""
for a in \${archs//,/ }; do
  b="dvhub-$v-$a"; echo paket > "$out/$b.tar.gz"; echo sig > "$out/$b.tar.gz.sig"
  printf '{"version":"%s","channel":"%s","git_sha":"%s","arch":"%s","runtime":"%s"}\\n' "$v" "$channel" "$sha" "$a" "\${FAKE_RUNTIME:-rust}" > "$out/$b.manifest.json"
  arts="$arts\${arts:+,}\\"$a\\":{\\"file\\":\\"$b.tar.gz\\",\\"sig\\":\\"$b.tar.gz.sig\\",\\"manifest\\":\\"$b.manifest.json\\"}"
done
[[ "\${FAKE_BUILD_FAIL:-}" == 1 ]] && exit 1
printf '{"version":"%s","channel":"%s","tag":null,"git_sha":"%s","artifacts":{%s}}\\n' "$v" "$channel" "$sha" "$arts" > "$out/release.json"
`;
const NODE_BUILD_STUB = `#!/usr/bin/env bash
echo "NODE-BAU $*" >> "$FAKE_CALLS"; exit 1
`;
// docker info/ps/kill; FAKE_DOCKER=aus: Bau-VM nicht erreichbar, FAKE_CONTAINER: läuft noch am target-Volume.
const DOCKER_STUB = `#!/usr/bin/env bash
[[ "\${FAKE_DOCKER:-an}" == an ]] || { echo "Cannot connect" >&2; exit 1; }
case "$1" in ps) echo "\${FAKE_CONTAINER:-}" | sed '/^$/d'; echo "$*" >> "$FAKE_DOCKERLOG" ;; kill) echo "$*" >> "$FAKE_DOCKERLOG" ;; esac
`;
const PUBLISH_STUB = `#!/usr/bin/env bash
set -euo pipefail
echo "publish $* token=\${GH_TOKEN:+ja} agent=\${SSH_AUTH_SOCK:-nein}" >> "$FAKE_CALLS"
[[ "\${FAKE_PUBLISH_FAIL:-}" == 1 ]] && exit 1
build="$1"; dest=""; dry=0
while [[ $# -gt 0 ]]; do case "$1" in --dry-run) dry=1; shift;; --dest) dest="$2"; shift 2;; *) shift;; esac; done
if [[ $dry == 1 ]]; then mkdir -p "$dest"; else sed -n 's/.*"git_sha":"\\([0-9a-f]*\\)".*/\\1/p' "$build/release.json" >> "$FAKE_PUBLISHED"; fi
`;
const CI_STUB = `import os, sys
print("CI stub rc " + os.environ.get("FAKE_CI_RC", "0"))
sys.exit(int(os.environ.get("FAKE_CI_RC", "0")))
`;
const SSHKEYGEN_STUB = `#!/usr/bin/env bash
mode="\${FAKE_SIGN:-ok}"
if [[ "$1" == -Y && "$2" == verify ]]; then [[ "\${FAKE_VERIFY:-ok}" == ok ]]; exit; fi
case "$mode" in
  hang) exec sleep 60 ;;
  hang-child) sleep 60 & echo $! > "$FAKE_CHILDPID"; wait; exit 0 ;;
  fail) echo "agent refused operation" >&2; exit 1 ;;
esac
file="\${@: -1}"; echo sig > "$file.sig"
`;
const OSASCRIPT_STUB = `#!/usr/bin/env bash
echo "\${@: -2:1}" >> "$FAKE_NOTIFY"
`;

async function setup(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'dw-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const origin = path.join(root, 'origin');
  fs.mkdirSync(path.join(origin, 'scripts/release'), { recursive: true });
  fs.writeFileSync(path.join(origin, 'scripts/ci-check.py'), CI_STUB);
  fs.mkdirSync(path.join(origin, 'packaging'));
  fs.writeFileSync(path.join(origin, 'packaging/build-release.sh'), BUILD_STUB);
  fs.writeFileSync(path.join(origin, '.gitignore'), '/bench-out/\n');
  fs.writeFileSync(path.join(origin, 'scripts/release/build-release.sh'), NODE_BUILD_STUB);
  fs.writeFileSync(path.join(origin, 'scripts/release/publish-release.sh'), PUBLISH_STUB);
  // dev-Schlüssel (Stellvertreter-Dateien; signiert wird vom ssh-keygen-Stellvertreter).
  const key = path.join(root, 'devkey');
  fs.writeFileSync(key, 'privat\n', { mode: 0o600 });
  fs.writeFileSync(`${key}.pub`, 'ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDevDevDevDev dvhub-dev-ci\n');
  fs.mkdirSync(path.join(origin, 'release-keys'));
  fs.writeFileSync(path.join(origin, 'release-keys/allowed_signers'),
    '# Kommentar\ndvhub-release namespaces="dvhub-release,dvhub-release-index" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIRelease rel\n'
    + 'dvhub-release namespaces="dvhub-release-dev,dvhub-release-index-dev" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDevDevDevDev dvhub-dev-ci\n');
  const g = (...a) => sh('git', ['-C', origin, '-c', 'user.name=t', '-c', 'user.email=t@t', ...a]);
  g('init', '-q', '-b', 'main');
  g('add', '.'); g('commit', '-qm', 'eins');
  const oldSha = g('rev-parse', 'HEAD');
  fs.writeFileSync(path.join(origin, 'README'), 'zwei\n');
  g('add', '.'); g('commit', '-qm', 'zwei');
  const sha = g('rev-parse', 'HEAD');

  const bin = path.join(root, 'bin');
  fs.mkdirSync(bin);
  fs.writeFileSync(path.join(bin, 'ssh-keygen'), SSHKEYGEN_STUB, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, 'docker'), DOCKER_STUB, { mode: 0o755 });
  fs.writeFileSync(path.join(bin, 'osascript'), OSASCRIPT_STUB, { mode: 0o755 });

  const files = { calls: path.join(root, 'calls'), notify: path.join(root, 'notify'), published: path.join(root, 'published'),
    docker: path.join(root, 'dockerlog') };
  // Schon veröffentlichte SHAs (von Hand), zusätzlich zu dem, was publish-Stub einträgt.
  // bridge: index-dev-v2.json steht (Übergang erledigt); bridgeShas liegen im Release dev-bridge.
  const remote = { extra: new Set(), auth: [], indexSig: true, sigStatus: 200, bridge: true, bridgeShas: new Set(), staleIndex: 0 };
  const publishedShas = () => new Set([...remote.extra,
    ...(fs.existsSync(files.published) ? fs.readFileSync(files.published, 'utf8').split('\n').filter(Boolean) : [])]);
  const verOf = (s) => `1.1.1-dev.20261124000000.${s.slice(0, 8)}`;
  const server = http.createServer((req, res) => {
    remote.auth.push(req.headers.authorization || '');
    let shas = [...publishedShas()];
    // staleIndex: so oft liefert GitHub nach dem Veröffentlichen noch den alten Index.
    if (req.url.endsWith('/index-dev-v2.json') && shas.length && remote.staleIndex > 0) { remote.staleIndex -= 1; shas = []; }
    const assetsOf = (list) => list.flatMap((s) => ['arm64', 'armhf', 'amd64'].flatMap((a) =>
      [`dvhub-${verOf(s)}-${a}.tar.gz`, `dvhub-${verOf(s)}-${a}.tar.gz.sig`, `dvhub-${verOf(s)}-${a}.manifest.json`]))
      .map((name, id) => ({ id, name }));
    if (req.url === '/repos/chloepriceless/dvhub/releases/tags/dev') {
      res.end(JSON.stringify({ assets: assetsOf(shas.filter((x) => !remote.bridgeShas.has(x))) }));
    } else if (req.url === '/repos/chloepriceless/dvhub/releases/tags/dev-bridge' && remote.bridgeShas.size) {
      res.end(JSON.stringify({ assets: assetsOf([...remote.bridgeShas]) }));
    } else if (req.url === '/chloepriceless/dvhub/releases/download/channels/index-dev-v2.json' && remote.bridge) {
      // URLs wie publish-release (index-entry): ../<Release>/<Datei>; indexTag erzwingt ein (falsches) Release.
      const art = (s) => Object.fromEntries(['arm64', 'armhf', 'amd64'].map((a) => {
        const tag = remote.indexTag || (remote.bridgeShas.has(s) ? 'dev-bridge' : 'dev');
        const f = `dvhub-${verOf(s)}-${a}.tar.gz`;
        return [a, { url: `../${tag}/${f}`, sig: `../${tag}/${f}.sig` }];
      }));
      res.end(JSON.stringify({ channel: 'dev', releases: shas.map((s) => ({ version: verOf(s), git_sha: s, artifacts: art(s) })) }));
    } else if (req.url === '/chloepriceless/dvhub/releases/download/channels/index-dev-v2.json.sig' && remote.bridge && remote.indexSig) {
      res.statusCode = remote.sigStatus;
      res.end('sig');
    } else { res.statusCode = 404; res.end('{}'); }
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  t.after(() => server.close());
  const base = `http://127.0.0.1:${server.address().port}`;

  const home = path.join(root, 'home');
  fs.mkdirSync(home);
  const dwHome = path.join(root, 'dw home'); // Leerzeichen wie „Application Support“
  const log = path.join(root, 'logs/dev-worker.log');
  const env = {
    PATH: `${bin}:${process.env.PATH}`,
    HOME: home, TMPDIR: root, GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: '/dev/null', GIT_TERMINAL_PROMPT: '0',
    DVHUB_DW_HOME: dwHome, DVHUB_DW_LOG: log, DVHUB_DW_ORIGIN: origin, DVHUB_DW_API: base, DVHUB_DW_DOWNLOAD: base,
    DVHUB_DW_KEY: key, DVHUB_DW_TEST: '1', DVHUB_DW_FAKE_TOKEN: 'test-token',
    SSH_AUTH_SOCK: path.join(root, 'kein-agent'), // muss der Worker entfernen
    DVHUB_DW_AGENT_TIMEOUT: '2', DVHUB_DW_BUILD: path.join(root, 'bau'), DVHUB_DW_CONFIRM_TRIES: '3', DVHUB_DW_CONFIRM_WAIT: '0',
    FAKE_DOCKERLOG: files.docker,
    FAKE_CALLS: files.calls, FAKE_NOTIFY: files.notify, FAKE_PUBLISHED: files.published,
  };
  const run = (extraEnv = {}, args = []) => new Promise((resolve) => {
    const t0 = Date.now();
    const p = spawn('bash', [WORKER, ...args], { env: { ...env, ...extraEnv }, stdio: ['ignore', 'pipe', 'pipe'] });
    let err = '';
    p.stderr.on('data', (d) => { err += d; });
    p.on('close', (code) => resolve({ code, err, ms: Date.now() - t0 }));
  });
  const read = (f) => (fs.existsSync(f) ? fs.readFileSync(f, 'utf8') : '');
  return {
    root, sha, oldSha, dwHome, remote, run, env, key, origin,
    calls: () => read(files.calls).split('\n').filter(Boolean),
    notes: () => read(files.notify).split('\n').filter(Boolean),
    docker: () => read(files.docker),
    log: () => read(log),
    state: (n) => read(path.join(dwHome, 'state', n)),
  };
}

test('schon veröffentlicht → nichts bauen, Zustand nachtragen, kein Doppel-Paket', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.sha);
  const r = await w.run();
  assert.equal(r.code, 0, r.err + w.log());
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /schon veröffentlicht \(nicht durch den Worker\)/);
  assert.match(w.state('published'), new RegExp(`^${w.sha} 1\\.1\\.1-dev\\.\\d+\\.${w.sha.slice(0, 8)} \\S+ extern$`, 'm'));
  assert.deepEqual(w.notes(), []);
  assert.ok(w.remote.auth.every((a) => a === '' || a === 'Bearer test-token'));
  assert.ok(w.remote.auth.includes('Bearer test-token'), 'API-Abfrage mit Token (über curl -K -)');
});

test('CI rot → nichts bauen, genau einmal melden', { skip }, async (t) => {
  const w = await setup(t);
  for (let i = 0; i < 2; i++) {
    const r = await w.run({ FAKE_CI_RC: '1' });
    assert.equal(r.code, 0, r.err + w.log());
  }
  assert.deepEqual(w.calls(), []);
  assert.equal((w.log().match(/CI rot — nichts gebaut/g) || []).length, 2);
  assert.equal(w.notes().length, 1, w.notes().join('|'));
  assert.match(w.notes()[0], /CI rot/);
  // CI läuft noch → still warten
  const r3 = await w.run({ FAKE_CI_RC: '3' });
  assert.equal(r3.code, 0);
  assert.match(w.log(), /CI läuft noch/);
  assert.deepEqual(w.calls(), []);
});

test('grün → bauen, veröffentlichen, Zustand; zweiter Lauf tut nichts', { skip }, async (t) => {
  const w = await setup(t);
  const r = await w.run();
  assert.equal(r.code, 0, r.err + w.log());
  const calls = w.calls();
  assert.equal(calls.length, 2, calls.join('\n'));
  assert.equal(calls[0], `build ${w.sha} channel=dev key=devkey agent=nein docker=docker.sock ziel=rs-target-bau`);
  assert.match(calls[1], /^publish .*1\.1\.1-dev\.20261124000000\.[0-9a-f]{8} --repo .*\/repo --sig-scope dev --key .*devkey token=ja agent=nein$/);
  assert.doesNotMatch(calls[1], /--dry-run/);
  assert.match(w.state('published'), new RegExp(`^${w.sha} .* worker$`, 'm'));
  assert.match(w.notes().join('\n'), /veröffentlicht/);
  const r2 = await w.run();
  assert.equal(r2.code, 0);
  assert.equal(w.calls().length, 2, 'kein zweiter Bau');
  assert.match(w.log(), /schon veröffentlicht — nichts zu tun/);
  // Arbeits-Checkout bleibt unberührt: der Worker arbeitet im eigenen Klon.
  assert.ok(fs.existsSync(path.join(w.dwHome, 'repo/.git')));
});

test('Signieren hängt → Zeitlimit, kein Bau, einmal melden, kein Hängen', { skip }, async (t) => {
  const w = await setup(t);
  for (let i = 0; i < 2; i++) {
    const r = await w.run({ FAKE_SIGN: 'hang', DVHUB_DW_AGENT_TIMEOUT: '1' });
    assert.equal(r.code, 1);
    assert.ok(r.ms < 20000, `Lauf dauerte ${r.ms} ms`);
  }
  assert.deepEqual(w.calls(), []);
  assert.equal((w.log().match(/Signieren hängt/g) || []).length, 2);
  assert.equal(w.notes().length, 1);
  assert.match(w.notes()[0], /hängt/);
  // Danach signiert der Agent wieder → Bau läuft, Sperr-Meldung zurückgesetzt.
  const r = await w.run();
  assert.equal(r.code, 0, w.log());
  assert.equal(w.calls().length, 2);
  assert.match(w.log(), /dev-Schlüssel signiert wieder/);
});

test('Signieren scheitert → Fehler gemeldet, kein Bau', { skip }, async (t) => {
  const w = await setup(t);
  const r = await w.run({ FAKE_SIGN: 'fail' });
  assert.equal(r.code, 1);
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /Signieren mit dem dev-Schlüssel fehlgeschlagen/);
});

test('Sperre: zweiter Lauf bricht ab; verwaiste Sperre wird übernommen', { skip }, async (t) => {
  const w = await setup(t);
  const first = w.run({ FAKE_SIGN: 'hang', DVHUB_DW_AGENT_TIMEOUT: '6' });
  const pidFile = path.join(w.dwHome, 'lock/pid');
  const deadline = Date.now() + 10000;
  while (!fs.existsSync(pidFile) || fs.readFileSync(pidFile, 'utf8').split('\n').length < 3) {
    assert.ok(Date.now() < deadline, 'erster Lauf nimmt die Sperre nicht');
    await new Promise((r) => setTimeout(r, 50));
  }
  const second = await w.run();
  assert.equal(second.code, 0);
  assert.ok(second.ms < 5000, `zweiter Lauf wartete ${second.ms} ms`);
  assert.match(w.log(), /läuft schon \(PID \d+/);
  const r1 = await first;
  assert.equal(r1.code, 1);
  assert.deepEqual(w.calls(), []);
  assert.ok(!fs.existsSync(path.join(w.dwHome, 'lock')), 'Sperre nach Lauf entfernt');

  // Verwaiste Sperre eines beendeten Prozesses.
  const dead = spawnSync('bash', ['-c', 'echo $$']).stdout.toString().trim();
  fs.mkdirSync(path.join(w.dwHome, 'lock'));
  fs.writeFileSync(pidFile, `${dead}\nMon Jan  1 00:00:00 2026\n${Math.floor(Date.now() / 1000)}\n`);
  const r3 = await w.run();
  assert.equal(r3.code, 0, w.log());
  assert.match(w.log(), /verwaiste Sperre \(PID \d+\) übernommen/);
  assert.equal(w.calls().length, 2);
});

test('Bau scheitert → höchstens DW_MAX_FAILS Versuche je Commit', { skip }, async (t) => {
  const w = await setup(t);
  for (let i = 0; i < 4; i++) await w.run({ FAKE_BUILD_FAIL: '1', DVHUB_DW_MAX_FAILS: '3' });
  assert.equal(w.calls().filter((c) => c.startsWith('build')).length, 3);
  assert.ok(!w.calls().some((c) => c.startsWith('publish')));
  assert.match(w.log(), /gebe für [0-9a-f]{8} auf/);
  assert.match(w.log(), /aufgegeben — wartet auf neuen main-Commit/);
  assert.equal(w.notes().length, 2, w.notes().join('|')); // erster und letzter Versuch
});

test('--dry-run --sha: baut älteren main-Commit, publish nur --dry-run, kein Zustand', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.oldSha); // auch schon veröffentlichte Stände lassen sich trocken bauen
  const r = await w.run({}, ['--dry-run', '--sha', w.oldSha]);
  assert.equal(r.code, 0, r.err + w.log());
  const calls = w.calls();
  assert.equal(calls[0], `build ${w.oldSha} channel=dev key=devkey agent=nein docker=docker.sock ziel=rs-target-bau`);
  assert.match(calls[1], /--sig-scope dev --key \S+ --dry-run --dest .*dry\/1\.1\.1-dev/);
  assert.match(calls[1], /token= agent=nein$/, 'Trockenlauf bekommt kein Token');
  assert.equal(w.state('published'), '');
  assert.match(w.log(), /Trockenlauf ok/);
  // Fremder Commit (nicht auf origin/main) wird abgelehnt.
  const r2 = await w.run({}, ['--dry-run', '--sha', 'deadbeef']);
  assert.equal(r2.code, 1);
});

test('Plist: alle 10 min, nicht beim Laden, Node 22 im PATH', { skip }, () => {
  const out = sh('bash', [WORKER, '--print-plist'], { env: { ...process.env, HOME: '/Users/x' } });
  assert.match(out, /<string>zone\.bikini\.dvhub-dev-worker<\/string>/);
  assert.match(out, /<key>StartInterval<\/key>\s*<integer>600<\/integer>/);
  assert.match(out, /<key>RunAtLoad<\/key>\s*<false\/>/);
  assert.match(out, /\/opt\/homebrew\/opt\/node@22\/bin:\/opt\/homebrew\/bin:/);
  assert.match(out, /Library\/Application Support\/dvhub-dev-worker\/bin\/dev-worker\.sh/);
  if (process.platform === 'darwin') {
    const r = spawnSync('plutil', ['-lint', '-'], { input: out, encoding: 'utf8' });
    assert.equal(r.status, 0, r.stdout + r.stderr);
  }
});

test('Worker angehalten (sign-paused) → kein Signierversuch, kein Bau', { skip }, async (t) => {
  const w = await setup(t);
  fs.mkdirSync(path.join(w.dwHome, 'state'), { recursive: true });
  fs.writeFileSync(path.join(w.dwHome, 'state/sign-paused'), 'Test\n');
  for (let i = 0; i < 2; i++) {
    const r = await w.run({ FAKE_SIGN: 'hang', DVHUB_DW_AGENT_TIMEOUT: '1' });
    assert.equal(r.code, 0, w.log());
  }
  assert.deepEqual(w.calls(), []);
  assert.doesNotMatch(w.log(), /Signieren hängt|Signier-Probe|Signieren mit dem/);
  assert.equal((w.log().match(/Signieren pausiert/g) || []).length, 2);
  assert.equal(w.notes().length, 1);
  // Trockenlauf läuft trotz Pause (dev-Schlüssel, nichts veröffentlicht).
  const d = await w.run({}, ['--dry-run']);
  assert.equal(d.code, 0, w.log());
  assert.match(w.log(), /Trockenlauf läuft trotzdem/);
  assert.equal(w.calls().length, 2);
  assert.match(w.calls()[1], /--dry-run/);
  fs.rmSync(path.join(w.dwHome, 'state/sign-paused'));
  const r = await w.run();
  assert.equal(r.code, 0, w.log());
  assert.equal(w.calls().length, 3, 'nach dem Entfernen wird veröffentlicht, mit dem fertigen Bau des Trockenlaufs');
  assert.doesNotMatch(w.calls()[2], /--dry-run/);
});

test('Index ohne gültige Signatur zählt nicht als veröffentlicht → neu veröffentlichen', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.sha);
  w.remote.indexSig = false;
  const r = await w.run();
  assert.equal(r.code, 1, w.log()); // Gegenprobe nach publish scheitert ebenfalls (Signatur fehlt weiter)
  assert.match(w.log(), /nur teilweise am Release dev/);
  assert.equal(w.calls().filter((c) => c.startsWith('publish')).length, 1);
});

test('Wiederherstellungs-Paar von publish-release → nichts bauen, nie wegräumen', { skip }, async (t) => {
  const w = await setup(t);
  const keep = path.join(w.dwHome, 'out/1.1.1-dev.20261124000000.aaaaaaaa/channels-restore');
  fs.mkdirSync(keep, { recursive: true });
  fs.writeFileSync(path.join(keep, 'index-dev.json'), '{}');
  for (let i = 0; i < 2; i++) assert.equal((await w.run()).code, 1);
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /Wiederherstellungs-Paar liegt in/);
  assert.equal(w.notes().length, 1);
  assert.ok(fs.existsSync(keep));
  // Von publish-release bestätigt wiederhergestellt → es geht weiter.
  fs.writeFileSync(path.join(keep, 'bestaetigt'), 'x');
  assert.equal((await w.run()).code, 0, w.log());
  assert.equal(w.calls().length, 2);
});

test('Zeitlimit beendet die ganze Prozessgruppe (auch Enkel)', { skip }, async (t) => {
  const w = await setup(t);
  const childPid = path.join(w.root, 'childpid');
  const r = await w.run({ FAKE_SIGN: 'hang-child', DVHUB_DW_AGENT_TIMEOUT: '1', FAKE_CHILDPID: childPid });
  assert.equal(r.code, 1);
  assert.match(w.log(), /Signieren hängt/);
  const pid = Number(fs.readFileSync(childPid, 'utf8'));
  await new Promise((res) => setTimeout(res, 300));
  assert.throws(() => process.kill(pid, 0), /ESRCH/, 'Enkel-Prozess läuft noch');
});

test('Sperre mit kaputtem Eintrag wird übernommen statt alles zu blockieren', { skip }, async (t) => {
  const w = await setup(t);
  fs.mkdirSync(path.join(w.dwHome, 'lock'), { recursive: true });
  fs.writeFileSync(path.join(w.dwHome, 'lock/pid'), '');
  const r = await w.run();
  assert.equal(r.code, 0, w.log());
  assert.match(w.log(), /verwaiste Sperre \(PID \?\) übernommen/);
  assert.equal(w.calls().length, 2);
});

test('Aufruf: --sha ohne Wert bricht ab; Installation übernimmt Einstellungen in die Plist', { skip }, (t) => {
  const r = spawnSync('bash', [WORKER, '--dry-run', '--sha'], { encoding: 'utf8', timeout: 5000 });
  assert.equal(r.status, 2, r.stderr);
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'dw-i-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const env = { ...process.env, HOME: root, DVHUB_DW_HOME: path.join(root, 'w & h'), DVHUB_DW_NO_LAUNCHCTL: '1',
    DVHUB_DW_LAUNCHAGENTS: path.join(root, 'la'), DVHUB_DW_LOG: path.join(root, 'l.log'), DVHUB_DW_TOOLS: path.join(root, 'tools') };
  sh('bash', [WORKER, '--install'], { env });
  const plist = fs.readFileSync(path.join(root, 'la/zone.bikini.dvhub-dev-worker.plist'), 'utf8');
  assert.match(plist, /<key>DVHUB_DW_HOME<\/key>\s*<string>[^<]*w &amp; h<\/string>/);
  assert.match(plist, /<string>[^<]*w &amp; h\/bin\/dev-worker\.sh<\/string>/);
  assert.match(plist, /<key>DVHUB_DW_TOOLS<\/key>\s*<string>[^<]*\/tools<\/string>/);
  assert.ok(fs.statSync(path.join(root, 'w & h/bin/dev-worker.sh')).mode & 0o100);
});

test('Übergang fehlt (kein index-dev-v2.json) → kein Bau, einmal melden; Trockenlauf baut trotzdem', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.bridge = false;
  for (let i = 0; i < 2; i++) assert.equal((await w.run()).code, 0, w.log());
  assert.deepEqual(w.calls(), []);
  assert.equal((w.log().match(/Übergang zum dev-Schlüssel fehlt: index-dev-v2\.json fehlt/g) || []).length, 2);
  assert.equal(w.notes().length, 1);
  const r = await w.run({}, ['--dry-run']);
  assert.equal(r.code, 0, w.log());
  assert.match(w.log(), /Trockenlauf baut trotzdem/);
  assert.equal(w.calls().length, 2);
  assert.match(w.calls()[1], /--dry-run/);
  assert.match(w.log(), /leerer Platzhalter/);
});

test('dev-Schlüssel nicht in allowed_signers von main → kein Bau', { skip }, async (t) => {
  const w = await setup(t);
  // main ohne dev-Zeile (bzw. mit falschen Namensräumen)
  fs.writeFileSync(path.join(w.origin, 'release-keys/allowed_signers'),
    'dvhub-release namespaces="dvhub-release,dvhub-release-index" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDevDevDevDev dvhub-dev-ci\n');
  sh('git', ['-C', w.origin, '-c', 'user.name=t', '-c', 'user.email=t@t', 'commit', '-qam', 'ohne dev']);
  assert.equal((await w.run()).code, 0, w.log());
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /enthält den dev-Schlüssel .* nicht/);
});

test('dev-Schlüssel mit falschen Rechten → kein Bau, gemeldet', { skip }, async (t) => {
  const w = await setup(t);
  fs.chmodSync(w.key, 0o644);
  assert.equal((await w.run()).code, 1);
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /muss 0600 sein \(ist 644\)/);
  assert.equal(w.notes().length, 1);
});

test('Brücken-Paket des aktuellen main liegt im Release dev-bridge → schon veröffentlicht', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.sha);
  w.remote.bridgeShas.add(w.sha);
  assert.equal((await w.run()).code, 0, w.log());
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /schon veröffentlicht/);
});

test('Signatur des Index gerade nicht abrufbar (5xx) → später, kein Neubau', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.sha);
  w.remote.sigStatus = 503;
  assert.equal((await w.run()).code, 1);
  assert.deepEqual(w.calls(), []);
  assert.match(w.log(), /Signatur des Kanal-Index nicht abrufbar/);
});

test('Index zeigt auf ein Release ohne die Dateien → nicht „veröffentlicht“ (Box lädt über die Index-URLs)', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.extra.add(w.sha);
  w.remote.bridgeShas.add(w.sha);   // Dateien nur in dev-bridge …
  w.remote.indexTag = 'dev';        // … der Index zeigt aber auf dev
  await w.run();
  assert.match(w.log(), /nur teilweise am Release dev/);
  assert.equal(w.calls().filter((c) => c.startsWith('build')).length, 1);
});

test('Bau-Checkout: eigener Arbeitsbaum, vor jedem Bau sauber, Werkzeug-Klon bleibt unberührt', { skip }, async (t) => {
  const w = await setup(t);
  assert.equal((await w.run({}, ['--dry-run', '--sha', w.oldSha])).code, 0, w.log());
  const bau = path.join(w.root, 'bau');
  assert.equal(sh('git', ['-C', bau, 'rev-parse', 'HEAD']), w.oldSha);
  // Reste eines früheren Laufs (geänderte Datei, fremde Datei, index.lock) stören den nächsten Bau nicht.
  fs.writeFileSync(path.join(bau, 'scripts/ci-check.py'), 'kaputt');
  fs.writeFileSync(path.join(bau, 'rest'), 'x');
  fs.writeFileSync(path.join(sh('git', ['-C', bau, 'rev-parse', '--absolute-git-dir']), 'index.lock'), '');
  assert.equal((await w.run()).code, 0, w.log());
  assert.equal(sh('git', ['-C', bau, 'rev-parse', 'HEAD']), w.sha);
  assert.ok(fs.existsSync(path.join(bau, 'bench-out/p19/gocache/x')), 'Go-Zwischenspeicher bleibt');
  assert.equal(sh('git', ['-C', path.join(w.dwHome, 'repo'), 'status', '--porcelain', '--ignored']), '');
  assert.ok(!w.calls().some((c) => c.startsWith('NODE-BAU')));
  // Zweiter Worker (anderes DVHUB_DW_HOME) mit demselben Bau-Checkout: abgelehnt statt gleichzeitig zu bauen.
  const r = await w.run({ DVHUB_DW_HOME: path.join(w.root, 'dw2') }, ['--dry-run']);
  assert.equal(r.code, 1);
  assert.match(w.log(), /gehört nicht zu diesem Worker/);
});

test('Bau-VM nicht erreichbar → später, kein Fehlversuch, einmal melden', { skip }, async (t) => {
  const w = await setup(t);
  for (let i = 0; i < 4; i++) assert.equal((await w.run({ FAKE_DOCKER: 'aus' })).code, 1);
  assert.deepEqual(w.calls(), []);
  assert.equal(w.state(`fails-${w.sha}`), '');
  assert.equal(w.notes().length, 1);
  assert.equal((await w.run()).code, 0, w.log());
});

test('Übrig gebliebener Bau-Container am eigenen Volume wird vor dem Bau beendet', { skip }, async (t) => {
  const w = await setup(t);
  assert.equal((await w.run({ FAKE_CONTAINER: 'abc123' })).code, 0, w.log());
  assert.match(w.docker(), /^ps -q --filter volume=rs-target-bau\nkill abc123$/m);
});

test('Veröffentlichen scheitert → nächster Lauf nimmt den fertigen Bau', { skip }, async (t) => {
  const w = await setup(t);
  assert.equal((await w.run({ FAKE_PUBLISH_FAIL: '1' })).code, 1);
  assert.equal((await w.run()).code, 0, w.log());
  assert.equal(w.calls().filter((c) => c.startsWith('build')).length, 1);
  assert.equal(w.calls().filter((c) => c.startsWith('publish')).length, 2);
  assert.match(w.log(), /ist schon gebaut/);
});

test('Node-Paket oder unvollständiger Bau → nie veröffentlicht', { skip }, async (t) => {
  const w = await setup(t);
  assert.equal((await w.run({ FAKE_RUNTIME: 'node' })).code, 1);
  assert.ok(!w.calls().some((c) => c.startsWith('publish')));
  assert.match(w.log(), /Bau von [0-9a-f]{8} fehlgeschlagen/);
  assert.deepEqual(fs.readdirSync(path.join(w.dwHome, 'out')), [], 'kein halber Ordner bleibt liegen');
});

test('GitHub liefert kurz noch den alten Index → nachsehen, kein Fehlversuch', { skip }, async (t) => {
  const w = await setup(t);
  w.remote.staleIndex = 2;
  assert.equal((await w.run()).code, 0, w.log());
  assert.equal(w.state(`fails-${w.sha}`), '');
  assert.match(w.state('published'), / worker$/m);
});

test('Klon neu angelegt, Bau-Checkout des alten liegt noch da → wird ersetzt, kein Fehlversuch', { skip }, async (t) => {
  const w = await setup(t);
  assert.equal((await w.run({}, ['--dry-run', '--sha', w.oldSha])).code, 0, w.log());
  fs.rmSync(w.dwHome, { recursive: true, force: true });
  const r = await w.run();
  assert.equal(r.code, 0, r.err + w.log());
  assert.equal(w.state(`fails-${w.sha}`), '');
  assert.equal(sh('git', ['-C', path.join(w.root, 'bau'), 'rev-parse', 'HEAD']), w.sha);
  assert.match(w.state('published'), / worker$/m);
});
