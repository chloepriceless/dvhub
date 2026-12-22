// M30-Prüfstand: ECHTER Regler (createSungrowEms) und ECHTE Skripte (Box-Watchdog, ExecStopPost) an demselben
// Wechselrichter-Abbild. Der Regler greift direkt darauf zu, die Skripte als eigene Prozesse über Modbus-TCP an
// 127.0.0.1 (freier Port). Beide lesen dieselben, vom Regler geschriebenen Dateien — keine erfundenen Testdateien.
// Nur Attrappen, keine echten Geräte.
import { execFile } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { setBoot, setProcs } from './sungrow-m30-clock.mjs';
import { SHIPPED, sungrowImage, mockSungrow, sungrowDevice } from './sungrow-fixture.js';
import { loadConfigFile } from '../../config-model.js';
import { createSungrowEms, endpointKeyOf, wire, EMS_MODE, EMS_CMD } from '../../services/inverter/sungrow.js';

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const DVHUB = path.join(HERE, '..', '..');
const CLOCK = pathToFileURL(path.join(HERE, 'sungrow-m30-clock.mjs')).href;
export const MODE = wire(13050);
export const CMD = wire(13051);
export const POWER = wire(13052);

// Rotprobe gegen einen Stand ohne das M30-Modul: dann gibt es nur den alten Pfad, und der Test scheitert am
// VERHALTEN statt an einem fehlenden Export.
const guardFile = path.join(DVHUB, 'services', 'inverter', 'sungrow-forced-guard.js');
const guard = fs.existsSync(guardFile) ? await import(pathToFileURL(guardFile).href) : null;
const ownerFile = path.join(DVHUB, 'services', 'inverter', 'sungrow-forced-owner.js');
const ownerMod = fs.existsSync(ownerFile) ? await import(pathToFileURL(ownerFile).href) : null;
const relFile = path.join(DVHUB, 'services', 'inverter', 'sungrow-watchdog-releases.js');
const relMod = fs.existsSync(relFile) ? await import(pathToFileURL(relFile).href) : null;

/** Modbus-TCP-Attrappe (FC 3/6) auf 127.0.0.1; hält jeden Write fest. */
export function modbusMock(holding) {
  const writes = [];
  const hooks = { onWrite: null }; // onWrite({address, value}) === 'fail' → Modbus-Ausnahme, Register bleibt
  const sockets = new Set();
  const server = net.createServer((sock) => {
    sockets.add(sock);
    sock.on('close', () => sockets.delete(sock));
    sock.on('error', () => {});
    let buf = Buffer.alloc(0);
    sock.on('data', (d) => {
      buf = Buffer.concat([buf, d]);
      while (buf.length >= 7 && buf.length >= 6 + buf.readUInt16BE(4)) {
        const frame = buf.subarray(0, 6 + buf.readUInt16BE(4));
        buf = buf.subarray(frame.length);
        const fc = frame[7];
        const address = frame.readUInt16BE(8);
        const arg = frame.readUInt16BE(10);
        let pdu;
        if (fc === 3) {
          pdu = Buffer.alloc(2 + arg * 2);
          pdu[0] = 3; pdu[1] = arg * 2;
          for (let i = 0; i < arg; i += 1) pdu.writeUInt16BE((holding.get(address + i) ?? 0) & 0xffff, 2 + i * 2);
        } else if (fc === 6 && hooks.onWrite?.({ address, value: arg }) === 'fail') {
          pdu = Buffer.from([0x86, 4]);
        } else if (fc === 6) {
          writes.push({ address, value: arg });
          holding.set(address, arg);
          pdu = Buffer.from(frame.subarray(7, 12));
        } else pdu = Buffer.from([fc | 0x80, 1]);
        const head = Buffer.from(frame.subarray(0, 7));
        head.writeUInt16BE(pdu.length + 1, 4);
        sock.write(Buffer.concat([head, pdu]));
      }
    });
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve({
      port: server.address().port, writes, hooks,
      close: () => new Promise((r) => { for (const s of sockets) s.destroy(); server.close(() => r()); }),
    }));
  });
}

/**
 * Schreibfehler je Pfad. Wie bei echtem ENOSPC entsteht die .tmp-Datei noch (leer), erst der Inhalt scheitert; die
 * Zieldatei bleibt stehen. fail: Map<Ordner, Fehlercode>.
 */
const fail = new Map();
const realWrite = fs.writeFileSync;
fs.writeFileSync = function writeFileSync(p, data, ...rest) {
  for (const [dir, code] of fail) {
    if (typeof p === 'string' && p.startsWith(dir + path.sep)) {
      if (code === 'ENOSPC') { try { realWrite.call(this, p, ''); } catch { /* Ordner fehlt */ } }
      throw Object.assign(new Error(`${code}: gestellter Schreibfehler, write`), { code });
    }
  }
  return realWrite.call(this, p, data, ...rest);
};

/** extraEnv { DATA_DIR: undefined } = Variable nicht gesetzt. */
const dropUndefined = (o) => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined));

export async function box({ bootId = 'boot-a', realProc = false } = {}) {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-m30-')));
  const dir = { etc: path.join(root, 'etc'), data: path.join(root, 'data'), run: path.join(root, 'run'), wd: path.join(root, 'run-wd') };
  for (const d of [path.join(dir.etc, 'hersteller'), dir.data, dir.run]) fs.mkdirSync(d, { recursive: true });
  fs.chmodSync(dir.run, 0o750); // wie vom Watchdog angelegt (sonst repariert ihn der erste Lauf)
  const image = sungrowImage();
  const mb = await modbusMock(image.holding);
  // Den Port legt das Herstellerprofil fest (nicht config.json) — in der Testkopie auf die Attrappe stellen.
  const profile = JSON.parse(fs.readFileSync(SHIPPED, 'utf8'));
  profile.victron = { ...profile.victron, port: mb.port };
  fs.writeFileSync(path.join(dir.etc, 'hersteller', 'sungrow.json'), JSON.stringify(profile));
  const configPath = path.join(dir.etc, 'config.json');
  fs.writeFileSync(configPath, JSON.stringify({
    manufacturer: 'sungrow', updateChannel: 'dev', gridPositiveMeans: 'grid_import',
    victron: { host: '127.0.0.1', port: mb.port, unitId: 1 }, sungrow: { controlMode: 'forced' },
  }));
  const cfg = loadConfigFile(configPath).effectiveConfig;
  // Sperre: kein Skript und kein Regler startet, wenn die wirksame Adresse nicht genau die Attrappe ist.
  if (cfg.victron.host !== '127.0.0.1' || cfg.victron.port !== mb.port) {
    const got = `${cfg.victron.host}:${cfg.victron.port}`;
    await mb.close();
    throw new Error(`Prüfstand zeigt nicht auf die Attrappe (${got}, erwartet 127.0.0.1:${mb.port})`);
  }
  // Gestellte Uhren: wall springt nach Bedarf, mono/boot laufen nur vorwärts.
  const c = { wall: Date.UTC(2026, 10, 29, 12, 0, 0), mono: 1000, bootMs: 5_000_000, bootId };
  const sync = () => setBoot({ bootMs: c.bootMs, bootId: c.bootId });
  sync();
  // Der Dienstnutzer ist im Test der eigene Benutzer (Skripte und Regler laufen unter ihm).
  const env = {
    DVHUB_SUNGROW_RUN_DIR: dir.run, DVHUB_SUNGROW_WATCHDOG_RUN_DIR: dir.wd,
    DVHUB_SERVICE_UID: String(process.getuid()), DVHUB_SERVICE_GID: String(fs.statSync(dir.run).gid),
  };
  const paths = {
    marker: path.join(dir.data, 'sungrow_ems_state.json'),
    dataHb: path.join(dir.data, 'sungrow_forced_heartbeat.json'),
    runHb: guard ? guard.runHeartbeatPath({ dataDir: dir.data, runDir: dir.run }) : null,
  };
  const logs = [];
  // T5b/E7: Systemhinweise wie server.js setSystemWarning (id → { message, severity }).
  const warnings = new Map();
  const setWarning = (id, message, severity) => { if (message == null) warnings.delete(id); else warnings.set(id, { message, severity }); };
  // E3 a: gestellte Prozesse für /proc (Regler im Testprozess, Watchdog als Kindprozess über M30_PROC).
  // realProc: true = echtes /proc (nur Linux); der Regler läuft dann mit der echten PID des Testprozesses.
  const procs = {};
  let nextPid = 4242;
  const syncProcs = () => setProcs(realProc ? null : procs);
  syncProcs();
  // Eine DVhub-Instanz an diesem Wechselrichter. dataDir darf jede Schreibweise haben (Verweis, relativ, Schrägstrich).
  // runPath: false = Regler ohne Pfad in /run, schreibt also wie vor M30 nur in den Datenordner.
  function dvhub({ dataDir = dir.data, runPath = true, controlMode = null, pid = null, transportOpts = {} } = {}) {
    const state = { victron: { errors: {}, fieldUpdatedAt: {}, device: sungrowDevice({ endpointKey: endpointKeyOf(cfg.victron) }) }, ctrl: {} };
    const telemetry = () => {
      state.meter = { ok: true, updatedAt: c.wall, grid_total_w: -5000 };
      Object.assign(state.victron, { batteryPowerW: -4000, pvPowerW: 0, selfConsumptionW: 500 });
      for (const f of ['batteryPowerW', 'pvPowerW', 'selfConsumptionW']) state.victron.fieldUpdatedAt[f] = c.wall;
    };
    telemetry();
    const inst = { cfg: controlMode ? { ...cfg, sungrow: { ...cfg.sungrow, controlMode } } : cfg, transport: mockSungrow(image, transportOpts), state, telemetry };
    inst.pid = pid ?? (realProc ? process.pid : nextPid++);
    if (!realProc) { procs[inst.pid] = { start: String(1000 + inst.pid), uid: process.getuid() }; syncProcs(); }
    /** Prozess beendet (Absturz): /proc kennt ihn nicht mehr. */
    inst.kill = () => { delete procs[inst.pid]; syncProcs(); };
    inst.ems = createSungrowEms({
      state, getCfg: () => inst.cfg, transport: inst.transport, pushLog: (event, data, level) => logs.push({ event, data, level }),
      now: () => c.wall, monoNow: () => c.mono,
      statePath: path.join(dataDir, 'sungrow_ems_state.json'), forcedHeartbeatPath: path.join(dataDir, 'sungrow_forced_heartbeat.json'),
      writeDayMirror: runPath && guard?.createWriteDayMirror ? guard.createWriteDayMirror({ dataDir, runDir: dir.run, boot: () => ({ bootMs: c.bootMs, bootId: c.bootId }) }) : null,
      resolveForcedRunHeartbeatPath: guard && runPath ? () => guard.runHeartbeatPath({ dataDir, runDir: dir.run }) : null,
      setWarning, watchdogInstalled: () => b.watchdogInstalled,
      // T12–T14: Rücknahmen lesen; report wie pushLog → Ergebnis des Datenbank-Inserts (b.dbResult).
      watchdogReleases: runPath && relMod ? relMod.createWatchdogReleaseFeed({
        dataDir, runDir: dir.run, dir: dir.wd, setWarning, monoNow: () => c.mono, boot: () => ({ bootMs: c.bootMs, bootId: c.bootId }),
        report: (event, data, level) => { logs.push({ event, data, level, report: true }); b.reports.push({ event, data, ok: b.dbResult }); return Promise.resolve(b.dbResult); },
      }) : null,
      forcedOwner: runPath && ownerMod ? ownerMod.createForcedOwner({ dataDir, runDir: dir.run, pid: inst.pid, boot: () => ({ bootMs: c.bootMs, bootId: c.bootId }) }) : null,
    });
    inst.step = async () => { telemetry(); await inst.ems.applySetpoint(-5000, 'rule:abend'); await inst.ems.tick(); };
    /** Läuft: echter Regeltakt alle 5 s. */
    inst.drive = async (ms) => {
      for (let done = 0; done < ms; done += 5000) { elapse(Math.min(5000, ms - done)); await inst.step(); }
    };
    return inst;
  }
  const elapse = (ms) => { c.wall += ms; c.mono += ms; c.bootMs += ms; sync(); };
  const main = dvhub();
  const b = {
    root, dir, cfg, configPath, image, mb, c, sync, env, paths, logs, fail, elapse, dvhub, main, procs, warnings, watchdogInstalled: true, dbResult: true, reports: [],
    drive: (...a) => main.drive(...a),
    /** DVhub hängt: nur die Zeit läuft. */
    hang: elapse,
    mode: () => image.holding.get(MODE),
    async script(name, { scriptRoot = DVHUB, extraEnv = {}, cwd = scriptRoot } = {}) {
      const before = mb.writes.length;
      const r = await new Promise((resolve) => {
        execFile(process.execPath, ['--import', CLOCK, path.join(scriptRoot, 'scripts', name)], {
          cwd, timeout: 30_000,
          env: dropUndefined({
            PATH: process.env.PATH, HOME: process.env.HOME, TMPDIR: process.env.TMPDIR ?? '', DV_APP_CONFIG: configPath, DATA_DIR: dir.data,
            M30_WALL_MS: String(c.wall), M30_BOOT_MS: c.bootMs === null ? 'none' : String(c.bootMs), M30_BOOT_ID: String(c.bootId),
            SUNGROW_WATCHDOG_TIMEOUT_MS: '15000', SUNGROW_RELEASE_TIMEOUT_MS: '15000', M30_PROC: realProc ? undefined : JSON.stringify(procs), ...env, ...extraEnv,
          }),
        }, (err, stdout, stderr) => resolve({ code: err?.code ?? 0, out: `${stdout}${stderr}` }));
      });
      return { ...r, writes: mb.writes.slice(before) };
    },
    watchdog: (opts) => b.script('sungrow-forced-watchdog.mjs', opts),
    async close() { fail.clear(); setBoot(null); setProcs(null); await mb.close(); fs.rmSync(root, { recursive: true, force: true }); },
  };
  return b;
}

export { EMS_MODE, EMS_CMD, guard };
