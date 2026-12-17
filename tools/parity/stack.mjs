#!/usr/bin/env node
// tools/parity/stack.mjs — Prüfstand der Vergleichsbank: Datenbank, Geräte-Attrappe und zwei Instanzen (A, B).
//
//   node tools/parity/stack.mjs seed            Seed-DB (Nodes Schema + fixtures/seed.sql) und Vorlage-Datenverzeichnis
//   node tools/parity/stack.mjs up [--b node|rust|none] [--settle-s 20]
//   node tools/parity/stack.mjs down            nur die eigenen Prozesse (PIDs aus stack.json, Befehl wird geprüft)
//   node tools/parity/stack.mjs pg-up | pg-down  Postgres/Timescale-Container im Colima-Profil dvhub-build
//
// A ist immer Node am Pin (NODE_REF_DIR, Wegwerf-Worktree 84694cce). B ist Node (Nachweis Node gegen Node) oder Rust
// (PARITY_RUST_CMD, z. B. ".../dvhub serve"; bekommt dieselben Umgebungsvariablen DV_APP_CONFIG/DV_DATA_DIR wie Node).
// Beide bekommen: dieselbe Fixture-Config (fixtures/config.json, nur Ports getauscht), dieselbe Kopie des
// Vorlage-Datenverzeichnisses, je eine Kopie derselben Seed-DB (CREATE DATABASE … TEMPLATE) und dieselbe
// Modbus-Attrappe (sim.mjs, eingefrorene Zeit).
//
// Sicherheit (BAUPLAN §3.0 Nr. 7): alles nur auf 127.0.0.1; Node mit dem Preload nur-localhost.cjs; jede Instanz in
// sandbox-exec ohne Netz nach außen (nur localhost); nach dem Start prüft lsof, dass jede Instanz NUR auf Loopback
// lauscht, sonst Abbruch. Keine kopierte license_state.json, eigene relayUrl (127.0.0.1:9), keine Geräte.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn, spawnSync, execFileSync } from 'node:child_process';
import { createRequire } from 'node:module';

const HERE = import.meta.dirname;
const HOME = os.homedir();
const env = process.env;
export const CFG = {
  nodeDir: path.resolve(env.NODE_REF_DIR || path.join(HOME, '.worktrees/node-84694cce-p20/dvhub')),
  nodeBin: env.NODE_BIN || '/opt/homebrew/opt/node@22/bin/node',
  dockerHost: env.PARITY_DOCKER_HOST || `unix://${HOME}/.colima/rs-build/docker.sock`,
  pgContainer: env.PARITY_PG_CONTAINER || 'p20-parity-pg',
  pgImage: env.PARITY_PG_IMAGE || 'bikinibottomcapital/timescaledb-slim:2.30.2-pg17',
  pgSockVol: env.PARITY_PG_SOCK_VOL || 'p20-parity-pgsock',
  manufacturer: env.PARITY_MANUFACTURER || '', // zweites Herstellerprofil für den Schreibvergleich (z. B. deye-hp3); leer = Fixture (victron)
  rustMode: env.PARITY_RUST_MODE || 'container', // container = rust-serve.sh (ohne Netz); mac = PARITY_RUST_CMD unter sandbox-exec
  rustBin: env.PARITY_RUST_BIN || '', // z. B. /target/debug/dvhub-schreib (nur Prüfstand-Binärdatei, siehe P20 §Schreiben)
  pgPort: Number(env.PARITY_PG_PORT || 19432),
  pgUser: 'parity',
  runDir: path.resolve(env.PARITY_RUN_DIR || path.join(os.tmpdir(), 'dvhub-parity')),
  rustCmd: env.PARITY_RUST_CMD || '',
  simPort: Number(env.PARITY_SIM_PORT || 19402),
  ports: { A: { http: 19411, modbus: 19412, support: 19413 }, B: { http: 19421, modbus: 19422, support: 19423 } },
  token: JSON.parse(fs.readFileSync(path.join(HERE, 'fixtures/config.json'), 'utf8')).apiToken,
};
// Ports, die nie benutzt werden dürfen (Auftrag P20): 18099, 27xxx, 28xxx, 8503, 8504.
for (const p of [CFG.pgPort, CFG.simPort, ...Object.values(CFG.ports).flatMap((x) => [x.http, x.modbus, x.support])]) {
  if (p === 18099 || p === 8503 || p === 8504 || (p >= 27000 && p < 29000)) throw new Error(`Port ${p} ist gesperrt`);
}

const SEED_DB = 'parity_seed';
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const log = (...a) => console.error('[stack]', ...a);
const stateFile = () => path.join(CFG.runDir, 'stack.json');
const docker = (...args) => execFileSync('docker', args, { env: { ...env, DOCKER_HOST: CFG.dockerHost }, encoding: 'utf8' });

function pg() {
  const req = createRequire(path.join(CFG.nodeDir, 'package.json'));
  return req('pg');
}
async function withPool(db, fn) {
  const { Pool } = pg();
  const pool = new Pool({ host: '127.0.0.1', port: CFG.pgPort, user: CFG.pgUser, database: db, max: 1 });
  try { return await fn(pool); } finally { await pool.end(); }
}

export async function pgUp() {
  const running = docker('ps', '-a', '--filter', `name=^${CFG.pgContainer}$`, '--format', '{{.Status}}').trim();
  if (!running) {
    log(`starte ${CFG.pgContainer} (${CFG.pgImage}) auf 127.0.0.1:${CFG.pgPort}`);
    docker('run', '-d', '--name', CFG.pgContainer, '-p', `127.0.0.1:${CFG.pgPort}:5432`, '-e', 'POSTGRES_HOST_AUTH_METHOD=trust',
      '-v', `${CFG.pgSockVol}:/var/run/postgresql`, '-e', `POSTGRES_USER=${CFG.pgUser}`, '-e', 'POSTGRES_DB=parity', '--label', 'dvhub.paket=P20', CFG.pgImage);
  } else if (!running.startsWith('Up')) {
    docker('start', CFG.pgContainer);
  }
  for (let i = 0; i < 60; i++) {
    try { await withPool('parity', (p) => p.query('select 1')); return; } catch { await sleep(1000); }
  }
  throw new Error('Postgres antwortet nicht');
}

export function pgDown() {
  docker('rm', '-f', CFG.pgContainer);
  try { docker('volume', 'rm', CFG.pgSockVol); } catch { /* weg */ }
}

async function recreateDb(name, template = null) {
  await withPool('parity', async (p) => {
    await p.query(`SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()`, [name]);
    await p.query(`DROP DATABASE IF EXISTS ${name}`);
    // Der TimescaleDB-Hintergrundarbeiter hängt zeitweise an der Vorlage und blockiert CREATE … TEMPLATE
    // („source database is being accessed by other users"): Verbindungen der Vorlage trennen, bis es klappt.
    for (let i = 0; ; i++) {
      if (template) await p.query(`SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()`, [template]);
      try { await p.query(`CREATE DATABASE ${name}${template ? ` TEMPLATE ${template}` : ''}`); return; } catch (e) {
        if (!template || i >= 10 || !/being accessed by other users/.test(String(e.message))) throw e;
        await sleep(300);
      }
    }
  });
}

function sandboxProfile() {
  const f = path.join(CFG.runDir, 'nur-lokal.sb');
  fs.writeFileSync(f, [
    '(version 1)',
    '(allow default)',
    '(deny network-outbound)',
    '(allow network-outbound (remote ip "localhost:*"))',
    '(allow network-outbound (remote unix-socket))',
    '',
  ].join('\n'));
  return f;
}

/** Rig = etc/config.json + etc/hersteller/*.json (Victron-Port auf die Attrappe) + data/. */
function makeRig(dir, { http, modbus, support }, dbName, dataFrom = null, pgSock = false) {
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(path.join(dir, 'etc/hersteller'), { recursive: true });
  const cfg = JSON.parse(fs.readFileSync(path.join(HERE, 'fixtures/config.json'), 'utf8'));
  if (CFG.manufacturer) cfg.manufacturer = CFG.manufacturer;
  cfg.httpPort = http;
  cfg.modbusListenPort = modbus;
  cfg.telemetry.database.name = dbName;
  cfg.telemetry.database.port = CFG.pgPort;
  if (pgSock) { cfg.telemetry.database.host = '/run/postgresql'; cfg.telemetry.database.port = 5432; } // Container ohne Netz: nur Unix-Socket
  fs.writeFileSync(path.join(dir, 'etc/config.json'), `${JSON.stringify(cfg, null, 2)}\n`, { mode: 0o600 });
  const hs = path.join(CFG.nodeDir, 'hersteller');
  for (const f of fs.readdirSync(hs).filter((x) => x.endsWith('.json'))) {
    const j = JSON.parse(fs.readFileSync(path.join(hs, f), 'utf8'));
    if (j.victron && (f === 'victron.json' || f === `${CFG.manufacturer}.json`)) j.victron.port = CFG.simPort; // Port gehört dem Profil, nicht der Config
    fs.writeFileSync(path.join(dir, 'etc/hersteller', f), `${JSON.stringify(j, null, 2)}\n`);
  }
  fs.writeFileSync(path.join(dir, "support-port"), String(support));
  if (dataFrom) fs.cpSync(dataFrom, path.join(dir, 'data'), { recursive: true });
  else fs.mkdirSync(path.join(dir, 'data'));
  if (fs.existsSync(path.join(dir, 'data/license_state.json'))) throw new Error('license_state.json im Rig – Abbruch (Vorfall 05.11.)');
  return dir;
}

function spawnLogged(name, cmd, args, { cwd, extraEnv = {}, sig }) {
  const out = fs.openSync(path.join(CFG.runDir, `${name}.log`), 'w');
  const child = spawn(cmd, args, { cwd, env: { ...env, ...extraEnv }, stdio: ['ignore', out, out], detached: true });
  child.unref();
  return { name, pid: child.pid, sig };
}

function nodeInstance(name, rig, sb) {
  const preload = path.join(CFG.nodeDir, 'test/helpers/nur-localhost.cjs');
  return spawnLogged(name, '/usr/bin/nice', ['-n', '15', '/usr/bin/sandbox-exec', '-f', sb, CFG.nodeBin, 'server.js'], {
    cwd: CFG.nodeDir,
    sig: 'server.js',
    extraEnv: {
      DVHUB_TEST_NUR_LOCALHOST: '1',
      NODE_OPTIONS: `--require ${JSON.stringify(preload)}`,
      DV_APP_CONFIG: path.join(rig, 'etc/config.json'),
      DV_DATA_DIR: path.join(rig, 'data'),
      NODE_ENV: 'test',
      TZ: 'Europe/Berlin',
      DVHUB_SUPPORT_WEB_PORT: fs.readFileSync(path.join(rig, 'support-port'), 'utf8'),
    },
  });
}

const RUST_ROOT = path.resolve(HERE, '../..');
const cname = (name) => `p20b-${name.toLowerCase()}`;
function rustContainer(name, rig) {
  const port = CFG.ports[name].http;
  const support = fs.readFileSync(path.join(rig, 'support-port'), 'utf8');
  const penv = {
    ...env,
    DOCKER_HOST: CFG.dockerHost,
    PRUEFSTAND_MOUNTS: path.join(CFG.nodeDir, 'public'),
    PRUEFSTAND_RW: `${path.join(rig, 'etc')}:${path.join(rig, 'data')}`, // etc schreibbar: POST /api/config legt Config + Sicherung an (wie bei Node)
    PRUEFSTAND_SIM: `${CFG.simPort} 1234.5`,
    PRUEFSTAND_PG_SOCK_VOL: CFG.pgSockVol,
    PRUEFSTAND_ENV: `DV_APP_CONFIG=${path.join(rig, 'etc/config.json')} DV_DATA_DIR=${path.join(rig, 'data')} DVHUB_PROFILES_DIR=${path.join(rig, 'etc/hersteller')} DVHUB_LISTEN_HOST=127.0.0.1 DVHUB_SUPPORT_WEB_PORT=${support}`,
    ...(CFG.rustBin ? { PRUEFSTAND_BIN: CFG.rustBin } : {}),
  };
  execFileSync(path.join(RUST_ROOT, 'tools/pruefstand/rust-serve.sh'), ['start', cname(name), String(port),
    '--config', path.join(rig, 'etc/config.json'), '--profiles', path.join(rig, 'etc/hersteller'), '--public', path.join(CFG.nodeDir, 'public')],
  { env: penv, stdio: ['ignore', 'inherit', 'inherit'] });
  return { name, kind: 'container', cname: cname(name) };
}

function rustInstance(name, rig, sb) {
  if (CFG.rustMode === 'container') return rustContainer(name, rig);
  if (!CFG.rustCmd) throw new Error('PARITY_RUST_CMD fehlt (z. B. "/pfad/dvhub serve")');
  // Schnittstelle laut P00 (dvhub serve): --listen, --config, --profiles, --public; Umgebung wie Node zusätzlich.
  const parts = [...CFG.rustCmd.split(' ').filter(Boolean),
    '--listen', `127.0.0.1:${CFG.ports[name].http}`, '--config', path.join(rig, 'etc/config.json'),
    '--profiles', path.join(rig, 'etc/hersteller'), '--public', path.join(CFG.nodeDir, 'public')];
  return spawnLogged(name, '/usr/bin/nice', ['-n', '15', '/usr/bin/sandbox-exec', '-f', sb, ...parts], {
    cwd: rig,
    sig: path.basename(parts[0]),
    extraEnv: {
      DV_APP_CONFIG: path.join(rig, 'etc/config.json'),
      DV_DATA_DIR: path.join(rig, 'data'),
      DVHUB_PROFILES_DIR: path.join(rig, 'etc/hersteller'),
      DVHUB_LISTEN_HOST: '127.0.0.1',
      DVHUB_SUPPORT_WEB_PORT: fs.readFileSync(path.join(rig, 'support-port'), 'utf8'),
      TZ: 'Europe/Berlin',
    },
  });
}

/** Lauscht der Prozess (und seine Kinder) nur auf Loopback? Rückgabe: Liste nicht lokaler Adressen. */
function exposedListeners(pid) {
  const pids = [String(pid)];
  try { pids.push(...execFileSync('/usr/bin/pgrep', ['-P', String(pid)], { encoding: 'utf8' }).split('\n').filter(Boolean)); } catch { /* keine Kinder */ }
  let txt = '';
  try { txt = execFileSync('/usr/sbin/lsof', ['-nP', '-a', '-p', pids.join(','), '-i'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] }); } catch { return []; }
  return txt.split('\n').filter((l) => /\(LISTEN\)|UDP/.test(l))
    .map((l) => l.trim().split(/\s+/).at(-1 - (/\(LISTEN\)/.test(l) ? 1 : 0)))
    .filter((addr) => addr && !/^(127\.\d+\.\d+\.\d+|\[::1\]|localhost):/.test(addr));
}

async function waitReady(url, { needStore = true, timeoutMs = 90_000 } = {}) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeoutMs) {
    try {
      const h = await (await fetch(`${url}/healthz`, { signal: AbortSignal.timeout(3000) })).json();
      if (h.ok && (!needStore || h.store)) {
        const s = await (await fetch(`${url}/api/status`, { headers: { authorization: `Bearer ${CFG.token}` }, signal: AbortSignal.timeout(5000) })).json();
        if (s?.meter?.ok) return true;
      }
    } catch { /* noch nicht da */ }
    await sleep(500);
  }
  throw new Error(`${url} wird nicht bereit`);
}

function startSim() {
  return spawnLogged('sim', CFG.nodeBin, [path.join(HERE, 'sim.mjs'), '--port', String(CFG.simPort), '--stats', path.join(CFG.runDir, 'sim-stats.json')], { cwd: HERE, sig: 'sim.mjs' });
}

function isOurs(p) {
  if (p.kind === 'container') {
    try { return docker('ps', '-q', '--filter', `name=^${p.cname}-app$`).trim() ? p.cname : null; } catch { return null; }
  }
  try {
    const cmd = execFileSync('/bin/ps', ['-o', 'command=', '-p', String(p.pid)], { encoding: 'utf8' }).trim();
    return cmd.includes(p.sig) ? cmd : null;
  } catch { return null; }
}

export async function stopProcs(procs) {
  for (const p of procs.filter((x) => x.kind === 'container')) {
    try {
      const r = spawnSync('docker', ['logs', `${p.cname}-app`], { env: { ...env, DOCKER_HOST: CFG.dockerHost }, encoding: 'utf8' });
      fs.writeFileSync(path.join(CFG.runDir, `${p.name}-container.log`), `${r.stdout}${r.stderr}`); // stderr des Containers (dvhub, dvhub-sim) kommt auf stderr
    } catch { /* weg */ }
    try {
      execFileSync(path.join(RUST_ROOT, 'tools/pruefstand/rust-serve.sh'), ['stop', p.cname], { env: { ...env, DOCKER_HOST: CFG.dockerHost } });
    } catch { /* weg */ }
  }
  procs = procs.filter((x) => x.kind !== 'container');
  for (const p of procs) {
    if (!isOurs(p)) continue;
    try { process.kill(p.pid, 'SIGTERM'); } catch { /* weg */ }
  }
  for (let i = 0; i < 40 && procs.some(isOurs); i++) await sleep(250);
  for (const p of procs) if (isOurs(p)) { log(`SIGKILL ${p.name} ${p.pid}`); try { process.kill(p.pid, 'SIGKILL'); } catch { /* weg */ } }
}

export async function seed() {
  fs.mkdirSync(CFG.runDir, { recursive: true });
  await pgUp();
  await recreateDb(SEED_DB);
  const mod = await import(path.join(CFG.nodeDir, 'telemetry-store-pg.js'));
  const migr = await withPool(SEED_DB, async (pool) => {
    await mod.ensurePgSchema(pool);
    const r = await mod.runPendingMigrations(pool, { telemetry: { database: { timescaledb: true } } });
    await pool.query(fs.readFileSync(path.join(HERE, 'fixtures/seed.sql'), 'utf8'));
    return r;
  });
  if (migr.failed.length || migr.missing.length) throw new Error(`Migrationen unvollständig: ${JSON.stringify(migr)}`);
  log(`Seed-DB ${SEED_DB}: ${migr.applied.length} Migrationen + seed.sql`);
  // Vorlauf: Node einmal starten, damit das Datenverzeichnis (eebus-Schlüssel, Zustandsdateien) entsteht.
  const sb = sandboxProfile();
  await recreateDb('parity_vorlauf', SEED_DB);
  const rig = makeRig(path.join(CFG.runDir, 'vorlauf'), CFG.ports.A, 'parity_vorlauf');
  const sim = startSim();
  const n = nodeInstance('vorlauf', rig, sb);
  try {
    await waitReady(`http://127.0.0.1:${CFG.ports.A.http}`);
    await sleep(5000);
  } finally {
    await stopProcs([n, sim]);
  }
  const vorlage = path.join(CFG.runDir, 'vorlage-data');
  fs.rmSync(vorlage, { recursive: true, force: true });
  fs.cpSync(path.join(rig, 'data'), vorlage, { recursive: true });
  for (const f of ['license_state.json']) fs.rmSync(path.join(vorlage, f), { force: true });
  await withPool('parity', (p) => p.query('DROP DATABASE IF EXISTS parity_vorlauf'));
  log(`Vorlage-Datenverzeichnis: ${vorlage} (${fs.readdirSync(vorlage).join(', ')})`);
}

export async function up({ b = 'node', settleS = 20 } = {}) {
  const vorlage = path.join(CFG.runDir, 'vorlage-data');
  if (!fs.existsSync(vorlage)) throw new Error('erst "stack.mjs seed" laufen lassen');
  if (fs.existsSync(stateFile())) await down();
  await pgUp();
  const sb = sandboxProfile();
  const procs = [startSim()];
  const inst = { A: { kind: 'node' }, B: { kind: b } };
  try {
    for (const name of b === 'none' ? ['A'] : ['A', 'B']) {
      const db = `parity_${name.toLowerCase()}`;
      await recreateDb(db, SEED_DB);
      const rig = makeRig(path.join(CFG.runDir, name), CFG.ports[name], db, vorlage, inst[name].kind === 'rust' && CFG.rustMode === 'container');
      const p = inst[name].kind === 'rust' ? rustInstance(name, rig, sb) : nodeInstance(name, rig, sb);
      if (p.kind === 'container') p.pid = 0;
      procs.push(p);
      Object.assign(inst[name], { url: `http://127.0.0.1:${CFG.ports[name].http}`, rig, db, pid: p.pid });
    }
    fs.writeFileSync(stateFile(), JSON.stringify({ procs, inst, token: CFG.token }, null, 2));
    for (const name of Object.keys(inst).filter((k) => inst[k].url)) {
      await waitReady(inst[name].url, { needStore: true });
      const bad = inst[name].pid ? exposedListeners(inst[name].pid) : [];
      if (bad.length) throw new Error(`${name} lauscht nicht nur auf Loopback: ${bad.join(', ')}`);
    }
    log(`bereit; warte ${settleS} s, bis beide mehrere Takte gerechnet haben`);
    await sleep(settleS * 1000);
    for (const name of Object.keys(inst).filter((k) => inst[k].url)) {
      const bad = inst[name].pid ? exposedListeners(inst[name].pid) : [];
      if (bad.length) throw new Error(`${name} lauscht nicht nur auf Loopback: ${bad.join(', ')}`);
    }
  } catch (e) {
    await stopProcs(procs);
    fs.rmSync(stateFile(), { force: true });
    throw e;
  }
  return inst;
}

export async function down() {
  if (!fs.existsSync(stateFile())) return;
  const st = JSON.parse(fs.readFileSync(stateFile(), 'utf8'));
  await stopProcs(st.procs);
  fs.rmSync(stateFile(), { force: true });
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const [cmd, ...rest] = process.argv.slice(2);
  const opt = (k, d) => { const i = rest.indexOf(k); return i >= 0 ? rest[i + 1] : d; };
  const run = { seed, up: () => up({ b: opt('--b', 'node'), settleS: Number(opt('--settle-s', '20')) }), down, 'pg-up': pgUp, 'pg-down': pgDown }[cmd];
  if (!run) { console.error('stack.mjs seed | up [--b node|rust|none] [--settle-s N] | down | pg-up | pg-down'); process.exit(2); }
  Promise.resolve().then(run).then((r) => { if (r) console.log(JSON.stringify(r, null, 2)); }).catch((e) => { console.error(e.stack || String(e)); process.exit(1); });
}
