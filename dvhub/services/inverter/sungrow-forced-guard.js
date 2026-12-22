// services/inverter/sungrow-forced-guard.js — Lebenszeichen des Sungrow Forced mode (M30, Feld 20./21.11.2026).
//
// Forced mode hat keinen geräteeigenen Rückfall. DVhub schreibt deshalb ein Lebenszeichen, und der Box-Watchdog
// (scripts/sungrow-forced-watchdog.mjs) nimmt den Modus zurück, wenn es 120 s alt ist. Bis M30 lag es nur im
// Datenordner: Bei vollem Datenträger (ENOSPC) veraltete es, und der Watchdog nahm ein LAUFENDES DVhub zurück.
//
// Seit M30 schreibt DVhub es zusätzlich nach /run (tmpfs). Regel (main, 29.11.2026): nie schlechter als vorher.
//   • Der alte Pfad bleibt unverändert (alle 5 s, gleiche Altersregeln). Auch der Rückweg braucht ihn: Nach dem
//     Umschalten läuft bis zum Neustart der alte Watchdog neben dem neuen DVhub und kennt nur ihn.
//   • Der Watchdog nimmt das kleinere der beiden Alter. /run kann eine Rücknahme also nur verhindern, nie auslösen.
//   • Nach /run schreibt nur eine Instanz, die regulär schreiben darf (sungrow.js): Im Lese-Modus darf sie dort keinen
//     Hänger verdecken. Nach einer Sperre altert ihre Datei, und es bleibt der alte Pfad.
//   • Den Ordner legt der Watchdog (root) an und prüft ihn in jedem Lauf (ensureServiceRunDir). Nur ein geprüfter Ordner
//     zählt, und nur eine Datei des Dienstnutzers: Sonst könnte ein anderer Nutzer ein Lebenszeichen fälschen. Ohne
//     gültige Prüfung gilt wie vor M30 nur der alte Pfad; DVhub startet und läuft in jedem Fall.
//   • Bei vollem Datenträger greift nach einem echten Hänger die volle Frist ab dem letzten Lebenszeichen. Vorher war
//     die alte Datei oft schon veraltet, und der Watchdog nahm früher zurück — aber auch ein laufendes DVhub.
// Grenzen: Ist KEIN Pfad beschreibbar, nimmt der Watchdog weiter zurück (er kann „läuft“ und „hängt“ dann nicht
// unterscheiden). Nutzt er einen anderen Datenordner als DVhub, findet er weder Merker noch dessen Datei in /run.
//
// Nur Dateien und Zeiten, kein Modbus.

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import { atomicWriteControlState } from '../../control-state-io.js';
import { readBootClock } from '../mono-clock.js';

const RUN_DIR = '/run/dvhub-sungrow';                   // gehört dem Dienstnutzer von DVhub
const WATCHDOG_RUN_DIR = '/run/dvhub-sungrow-watchdog'; // gehört dem Watchdog (root)
const HEARTBEAT_EVERY_MS = 5000;
const MAX_FILE_BYTES = 64 * 1024;

/** Ist der Box-Watchdog eingerichtet (sungrow-provision.sh)? Ohne ihn liest niemand das Lebenszeichen (Docker, LXC, Opt-out). */
export function sungrowWatchdogInstalled(file = '/etc/systemd/system/dvhub-sungrow-watchdog.timer') {
  try { return fs.statSync(file).isFile(); } catch { return false; }
}

/** Ordner in /run. Die Umgebungsvariable ist nur für Tests da, keine Unit setzt sie. */
export function forcedRunDir(env = process.env) {
  return env.DVHUB_SUNGROW_RUN_DIR || RUN_DIR;
}

/**
 * Datei des Lebenszeichens in /run. DVhub und Watchdog berechnen den Namen nur hier, aus dem aufgelösten Datenordner
 * (Verweise, Schrägstrich am Ende und relative Angaben ergeben denselben Namen). Die Kennung trennt mehrere Instanzen
 * auf einer Box, wie bisher der Datenordner. null, solange der Ordner nicht existiert.
 */
export function runHeartbeatPath({ dataDir, runDir = forcedRunDir() }) {
  const id = instanceId(dataDir);
  return id ? path.join(runDir, `heartbeat-${id}.json`) : null;
}

/** Kennung einer Instanz aus dem aufgelösten Datenordner; null, solange er nicht existiert. */
export function instanceId(dataDir) {
  try { return crypto.createHash('sha256').update(fs.realpathSync(dataDir)).digest('hex').slice(0, 12); } catch { return null; }
}

/**
 * DVhub-Seite. touch() nur aus dem Regeltakt aufrufen, nie aus einem eigenen Zeitgeber: Der verdeckte einen hängenden
 * Regler. Drossel monoton (A21). Wirft nie.
 *
 * Reihenfolge: erst der alte Pfad, dann /run. Bleibt der Regler beim Schreiben auf den Datenträger hängen, ist /run so
 * nie frischer als der alte Pfad. Bei beschreibbarem Datenordner kommt eine Rücknahme damit nie später als vor M30.
 *
 * Gelöscht wird in /run nie: Prüfen und Löschen gehen nicht in einem Schritt, und dazwischen könnte eine andere Instanz
 * ihre frische Datei ablegen. Nach einer Sperre altert die Datei ab dem letzten echten Lebenszeichen.
 * @param {{ dataPath: string, runPath?: (() => string|null)|null, write?: typeof atomicWriteControlState }} o
 *   runPath wird gefragt, bis es einen Pfad liefert (Datenordner existiert); danach bleibt er fest.
 */
export function createForcedHeartbeat({ dataPath, runPath = null, write = atomicWriteControlState }) {
  let lastMono = null;
  let runFile = null;
  const attempt = (file, rec) => {
    try { write(file, rec); return { ok: true }; } catch (e) { return { ok: false, error: e?.message || String(e) }; }
  };
  /**
   * @returns {null | { data: object, run: object|null }} null = noch nicht fällig; run = null, wenn /run in diesem
   *   Takt nicht infrage kam (gesperrt, kein Pfad)
   */
  function touch({ at, mono, endpointKey, stamp = () => ({}), runAllowed = false }) {
    if (lastMono != null && mono - lastMono >= 0 && mono - lastMono < HEARTBEAT_EVERY_MS) return null;
    lastMono = mono;
    const rec = { at, endpointKey, ...stamp() }; // /proc erst nach der Drossel lesen
    const data = attempt(dataPath, rec);
    if (runAllowed && runFile == null && runPath) runFile = runPath();
    return { data, run: runAllowed && runFile != null ? attempt(runFile, rec) : null };
  }
  return { touch };
}

/**
 * Lebenszeichen aus /run lesen. null, wenn es fehlt, keine normale Datei (Verweis, Pipe) oder unbrauchbar ist — oder
 * nicht `uid` (dem Dienstnutzer) gehört.
 */
export function readRunHeartbeat(file, { uid }) {
  try {
    const st = fs.lstatSync(file);
    if (!st.isFile() || st.size > MAX_FILE_BYTES || st.uid !== uid) return null;
    const h = JSON.parse(fs.readFileSync(file, 'utf8'));
    const ok = typeof h?.bootMs === 'number' && Number.isFinite(h.bootMs) && h.bootMs >= 0 && typeof h.bootId === 'string' && h.bootId;
    return ok ? { bootMs: h.bootMs, bootId: h.bootId, endpointKey: typeof h.endpointKey === 'string' ? h.endpointKey : null } : null;
  } catch { return null; }
}

/**
 * Alter des Lebenszeichens in /run: nur mit Laufzeit-Stempel aus DIESEM Systemstart und nur für die heutige Verbindung.
 * Die Wanduhr zählt hier nie. Infinity = zählt nicht, dann entscheidet der alte Pfad.
 */
export function runHeartbeatAge(hb, { boot = null, masterKey = null }) {
  if (!hb || !boot || hb.bootId !== boot.bootId || hb.endpointKey !== masterKey) return Infinity;
  const age = boot.bootMs - hb.bootMs;
  return age >= 0 ? age : Infinity;
}

/**
 * Das kleinere der beiden Alter. `data` ist das Ergebnis der unveränderten Regel für den alten Pfad
 * (forcedHeartbeatAge) — /run kann das Alter nur verkleinern.
 */
export function selectForcedHeartbeat({ runAgeMs = Infinity, data }) {
  const ages = { runAgeMs: Number.isFinite(runAgeMs) ? runAgeMs : null, dataAgeMs: Number.isFinite(data.ageMs) ? data.ageMs : null };
  return runAgeMs < data.ageMs ? { ageMs: runAgeMs, clock: 'boot', source: 'run', ...ages } : { ...data, source: 'data', ...ages };
}

const idOf = (v) => (/^\d{1,10}$/.test(String(v ?? '')) ? Number(v) : null);

/** Erwarteter Dienstnutzer: sungrow-provision.sh trägt ihn aus der echten DVhub-Unit ein. null, wenn er fehlt. */
export function expectedServiceUser(env = process.env) {
  const uid = idOf(env.DVHUB_SERVICE_UID);
  const gid = idOf(env.DVHUB_SERVICE_GID);
  return uid != null && gid != null ? { uid, gid } : null;
}

/**
 * Ordner in /run für DVhub anlegen und prüfen (Watchdog, root, jeder Lauf). Angefasst wird nur ein echter Ordner, der
 * root bzw. dem Watchdog oder dem erwarteten Nutzer gehört, und nur dieser eine: kein Verweis (O_NOFOLLOW), nichts
 * rekursiv, alles über den geöffneten Ordner. Ergebnis immer 0750. Passt etwas nicht, ändert sich nichts, und es gilt
 * der alte Pfad. Wirft nie.
 * @returns {{ ok: true, uid: number, repaired: boolean } | { ok: false, reason: string, error?: string }}
 */
export function ensureServiceRunDir({ runDir = forcedRunDir(), dataDir, user = expectedServiceUser(), fsImpl = fs, selfUid = process.getuid() }) {
  let fd = null;
  try {
    if (!user) return { ok: false, reason: 'service_user_unknown' };
    // Gehört der Datenordner jemand anderem, stimmt die Annahme über den Dienstnutzer nicht.
    if (fsImpl.statSync(dataDir).uid !== user.uid) return { ok: false, reason: 'data_dir_owner_unexpected' };
    try { fsImpl.mkdirSync(runDir, { mode: 0o750 }); } catch (e) { if (e?.code !== 'EEXIST') throw e; }
    fd = fsImpl.openSync(runDir, fs.constants.O_RDONLY | fs.constants.O_DIRECTORY | fs.constants.O_NOFOLLOW);
    const st = fsImpl.fstatSync(fd);
    if (st.uid !== selfUid && st.uid !== 0 && st.uid !== user.uid) return { ok: false, reason: 'run_dir_owner_unexpected' };
    // repaired: Rechte oder Besitz waren falsch. Dann konnte DVhub dort womöglich nichts löschen; seine Besitz-Einträge
    // (E3 a) zählen in diesem Lauf nicht (sungrow-forced-watchdog.mjs), das Lebenszeichen schon.
    let repaired = false;
    if ((st.mode & 0o7777) !== 0o750) { fsImpl.fchmodSync(fd, 0o750); repaired = true; } // zuerst schließen, dann übergeben
    if (st.uid !== user.uid || st.gid !== user.gid) { fsImpl.fchownSync(fd, user.uid, user.gid); repaired = true; }
    return { ok: true, uid: user.uid, repaired };
  } catch (e) {
    return { ok: false, reason: 'run_dir_unusable', error: e?.code || e?.message || String(e) };
  } finally {
    if (fd != null) { try { fsImpl.closeSync(fd); } catch { /* egal */ } }
  }
}

/**
 * Einen Grund nur einmal melden, obwohl jeder Watchdog-Lauf ein neuer Prozess ist. Gemerkt wird er im eigenen Ordner des
 * Watchdogs, nie in dem des Dienstnutzers. Lässt er sich nicht merken, wird lieber erneut gemeldet. Wirft nie.
 * @returns {boolean} true = jetzt melden
 */
export function shouldReportOnce(reason, { dir = process.env.DVHUB_SUNGROW_WATCHDOG_RUN_DIR || WATCHDOG_RUN_DIR, name = 'run-dir-notice.json' } = {}) {
  const file = path.join(dir, name);
  try {
    if (reason == null) { fs.rmSync(file, { force: true }); return false; }
    try { fs.mkdirSync(dir, { mode: 0o755 }); } catch (e) { if (e?.code !== 'EEXIST') throw e; }
    const st = fs.lstatSync(dir);
    if (!st.isDirectory() || st.uid !== process.getuid() || (st.mode & 0o022) !== 0) return true;
    let last = null;
    try { last = JSON.parse(fs.readFileSync(file, 'utf8')).reason; } catch { /* noch nichts gemeldet */ }
    if (last === reason) return false;
    atomicWriteControlState(file, { reason });
    return true;
  } catch { return reason != null; }
}

/**
 * Zweite Ablage des Tages-Schreibzählers in /run (E4 b). Passt er nicht auf die Platte, begann ein neu gestartetes DVhub
 * mit einem alten Stand und durfte bei External EMS an einem Tag zu oft den Modus wechseln. /run übersteht einen
 * Dienst-Neustart, aber keinen Neustart der Box (bekannte Grenze). Gilt nur für denselben Systemstart, dieselbe
 * Verbindung und denselben Tag. Gelöscht wird nichts; was nicht passt, zählt nicht. Wirft nie.
 */
export function createWriteDayMirror({ dataDir, runDir = forcedRunDir(), boot = readBootClock }) {
  const fileOf = () => { const id = instanceId(dataDir); return id ? path.join(runDir, `writeday-${id}.json`) : null; };
  function save({ endpointKey, key, regs }) {
    try {
      const file = fileOf();
      const b = boot();
      if (!file || !b || !endpointKey) return false;
      // Nicht auf die umask verlassen: load() lehnt eine für andere beschreibbare Datei ab (Codex d1cda43f).
      const tmp = `${file}.tmp`;
      fs.writeFileSync(tmp, `${JSON.stringify({ bootId: b.bootId, endpointKey, key, regs })}\n`, { mode: 0o600 });
      fs.chmodSync(tmp, 0o600); // auch, wenn von einem Abbruch noch eine .tmp-Datei liegt
      fs.renameSync(tmp, file);
      return true;
    } catch { return false; }
  }
  /** Zählerstand für Tag und Verbindung, sonst {}. Nur aus einem Ordner und einer Datei, die allein DVhub beschreiben darf. */
  function load({ endpointKey, key }) {
    try {
      const file = fileOf();
      const b = boot();
      if (!file || !b) return {};
      const self = process.getuid();
      const dir = fs.lstatSync(runDir);
      const st = fs.lstatSync(file);
      if (!dir.isDirectory() || dir.uid !== self || (dir.mode & 0o022) !== 0) return {};
      if (!st.isFile() || st.uid !== self || (st.mode & 0o022) !== 0 || st.size > MAX_FILE_BYTES) return {};
      const w = JSON.parse(fs.readFileSync(file, 'utf8'));
      if (w?.bootId !== b.bootId || w.endpointKey !== endpointKey || w.key !== key || !w.regs || typeof w.regs !== 'object') return {};
      return Object.fromEntries(Object.entries(w.regs).filter(([a, n]) => /^\d{1,5}$/.test(a) && Number.isSafeInteger(n) && n >= 0));
    } catch { return {}; }
  }
  return { save, load };
}
