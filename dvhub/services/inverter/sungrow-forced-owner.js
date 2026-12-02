// services/inverter/sungrow-forced-owner.js — Ersatz für den Besitz-Merker in /run, nur für den Box-Watchdog (M30, E3 a).
//
// Ohne Besitz-Merker (sungrow_ems_state.json) nimmt der Box-Watchdog nichts zurück. Passt der Merker beim Eintritt in
// den Forced mode nicht auf die Platte (ENOSPC), hinge ein hängendes DVhub unbemerkt im Zwangsmodus. Regeln (main,
// 29.11.2026, E3 a und E3-N a):
//   • DVhub schreibt den Eintrag nur, wenn der Merker auf der Platte fehlt UND dieser Prozess Modus 2 nach einem eigenen
//     Write am Gerät bestätigt hat (Rücklesung passt). Ein Anspruch vor dem Write genügt nicht.
//   • Er gilt nur für genau diesen Prozess: PID und Startzeit (/proc/<pid>/stat), Dienstnutzer, derselbe Systemstart,
//     dieselbe Verbindung. Der Watchdog erkennt ihn nur an, solange genau dieser Prozess noch lebt — ein hängender
//     lebt ja. Nach einem Absturz gilt er nie, auch nicht für ein neu gestartetes DVhub.
//   • Nur der Watchdog liest ihn. ExecStopPost bleibt wie vor M30 (E3-N a): Nach einem Absturz ohne Merker auf der
//     Platte nimmt es nichts zurück.
//   • Jede Datei gehört genau einem Prozess (PID und Startzeit im Namen), nur er schreibt sie. Er entfernt nur seine
//     eigene Datei, wenn sein Besitz endet; Dateien anderer Prozesse fasst niemand an. Reste beendeter Prozesse gelten
//     nie, weil der Prozess nicht mehr lebt.
// Ohne /proc (macOS, Container ohne /proc) entsteht kein Eintrag: dann gilt wie vor M30 nur der Merker auf der Platte.
//
// Nur Dateien, kein Modbus. Wirft nie.

import fs from 'node:fs';
import path from 'node:path';

import { forcedRunDir, instanceId } from './sungrow-forced-guard.js';
import { readBootClock } from '../mono-clock.js';

const FORCED = 2;
const MAX_FILES = 1000; // je Instanz; mehr Reste zählen nicht (dann wie vor M30: keine Rücknahme ohne Merker)
const MAX_FILE_BYTES = 4096;

/** Startzeit und Nutzer eines LEBENDEN Prozesses; null, wenn es ihn nicht gibt, er ein Zombie ist oder /proc fehlt. */
export function processIdentity(pid, fsImpl = fs) {
  try {
    const stat = String(fsImpl.readFileSync(`/proc/${pid}/stat`, 'utf8'));
    // Der Name steht in Klammern und darf Leerzeichen enthalten; dahinter: Feld 3 (Zustand) … Feld 22 (Startzeit).
    const f = stat.slice(stat.lastIndexOf(')') + 2).trim().split(' ');
    // Nutzer aus status (reale UID), nicht vom Besitzer von /proc/<pid>.
    const uid = /^Uid:\s+(\d+)/m.exec(String(fsImpl.readFileSync(`/proc/${pid}/status`, 'utf8')))?.[1];
    if (!f[0] || 'ZXx'.includes(f[0]) || !/^\d+$/.test(f[19] ?? '') || uid == null) return null;
    return { start: f[19], uid: Number(uid) };
  } catch { return null; }
}

const prefixOf = (dataDir) => { const id = instanceId(dataDir); return id ? `owner-${id}-` : null; };

/** Gültige Einträge dieser Instanz: normale Datei des Dienstnutzers, nicht von anderen beschreibbar, Name = Inhalt. */
function readOwners({ dataDir, runDir, uid }) {
  const prefix = prefixOf(dataDir);
  if (!prefix || !Number.isInteger(uid)) return [];
  let names;
  try { names = fs.readdirSync(runDir).filter((n) => n.startsWith(prefix) && n.endsWith('.json')).slice(0, MAX_FILES); } catch { return []; }
  const out = [];
  for (const name of names) {
    try {
      const file = path.join(runDir, name);
      const st = fs.lstatSync(file);
      if (!st.isFile() || st.size > MAX_FILE_BYTES || st.uid !== uid || (st.mode & 0o022) !== 0) continue;
      const o = JSON.parse(fs.readFileSync(file, 'utf8'));
      const ok = o?.ownMode === FORCED && Number.isInteger(o.pid) && o.pid > 1 && typeof o.start === 'string' && /^\d+$/.test(o.start)
        && typeof o.bootId === 'string' && o.bootId && typeof o.endpointKey === 'string' && o.endpointKey
        && name === `${prefix}${o.pid}-${o.start}.json`; // Name und Inhalt müssen denselben Prozess nennen
      if (ok) out.push(o);
    } catch { /* unbrauchbar → gilt nicht */ }
  }
  return out;
}

/**
 * DVhub-Seite (nur der Master). record() nur nach bestätigtem Modus 2 aufrufen, clear() wenn der Besitz endet oder der
 * Merker wieder auf der Platte steht.
 */
export function createForcedOwner({ dataDir, runDir = forcedRunDir(), pid = process.pid, identify = processIdentity, boot = readBootClock }) {
  let file = null; // eigener Eintrag, solange er stehen könnte (Name record statt publish: kein Steuerbefehl, R-T1)
  /** @returns {boolean} geschrieben */
  function record({ endpointKey }) {
    try {
      const me = identify(pid);
      const prefix = prefixOf(dataDir);
      const b = boot();
      if (!me || !b || !prefix || !endpointKey) return false; // ohne sichere Kennung nie etwas behaupten
      const target = path.join(runDir, `${prefix}${pid}-${me.start}.json`);
      const tmp = `${target}.tmp`;
      file = target; // ab jetzt kann er stehen (auch wenn rename unten scheitert, räumt clear() auf)
      fs.writeFileSync(tmp, `${JSON.stringify({ ownMode: FORCED, endpointKey, bootId: b.bootId, pid, start: me.start })}\n`, { mode: 0o600 });
      fs.chmodSync(tmp, 0o600);
      fs.renameSync(tmp, target);
      return true;
    } catch { return false; }
  }
  /** Eigenen Eintrag entfernen (geht auch bei vollem /run). @returns {boolean} true = es gibt keinen eigenen mehr */
  function clear() {
    if (file == null) return true;
    try {
      fs.rmSync(file, { force: true });
      fs.rmSync(`${file}.tmp`, { force: true });
      file = null;
      return true;
    } catch { return false; }
  }
  return { record, clear, hasEntry: () => file != null };
}

/** Watchdog (root): hält ein noch LEBENDER Prozess des Dienstnutzers den bestätigten Forced-Besitz dieser Verbindung? */
export function liveForcedOwner({ dataDir, runDir = forcedRunDir(), uid, masterKey, boot, identify = processIdentity }) {
  if (!boot?.bootId || !masterKey) return false;
  return readOwners({ dataDir, runDir, uid }).some((o) => {
    if (o.bootId !== boot.bootId || o.endpointKey !== masterKey) return false;
    const p = identify(o.pid);
    return p != null && p.start === o.start && p.uid === uid;
  });
}
