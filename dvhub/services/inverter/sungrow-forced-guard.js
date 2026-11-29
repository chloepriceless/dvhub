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

const RUN_DIR = '/run/dvhub-sungrow';
const HEARTBEAT_EVERY_MS = 5000;
const MAX_FILE_BYTES = 64 * 1024;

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
  let real;
  try { real = fs.realpathSync(dataDir); } catch { return null; }
  return path.join(runDir, `heartbeat-${crypto.createHash('sha256').update(real).digest('hex').slice(0, 12)}.json`);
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

/** Lebenszeichen aus /run lesen. null, wenn es fehlt, keine normale Datei (Verweis, Pipe) oder unbrauchbar ist. */
export function readRunHeartbeat(file) {
  try {
    const st = fs.lstatSync(file);
    if (!st.isFile() || st.size > MAX_FILE_BYTES) return null;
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
