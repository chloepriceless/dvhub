// services/inverter/sungrow-watchdog-releases.js — Rücknahmen des Box-Watchdogs sichtbar machen (M30, T12–T14, E7).
//
// Der Watchdog (root, eigener Prozess je Lauf) legt jede Rücknahme in /run/dvhub-sungrow-watchdog/releases.json ab:
// VOR dem ersten Modbus-Write als state "started", danach mit dem Ergebnis als "done". Das 8-s-Limit kann ihn dazwischen
// beenden; dann bleibt "started" stehen. Scheitert das Ablegen, nimmt er trotzdem zurück (T12). Die letzten 20 bleiben.
// /run, weil es auch bei voller Platte geht; nach einem Neustart der Box ist die Liste leer (Journal bleibt).
//
// DVhub liest die Liste beim Start, alle 15 s und sofort, wenn es den Rückfall auf Modus 0 bemerkt:
//   • meldet jede Rücknahme seiner Instanz als sungrow_watchdog_release (error) ins Protokoll. Abgeliefert ist sie erst,
//     wenn der Eintrag in der Datenbank steht; sonst alle 60 s erneut (T13). Die Quittung liegt in DVhubs Ordner in /run.
//     Doppelte Meldungen sind möglich und an der `id` erkennbar.
//   • ordnet den Rückfall einer Rücknahme zu (T14): gleiche Verbindung, gleicher Systemstart, nach DVhubs letzter
//     Bestätigung von Modus 2, noch nicht zugeordnet. Modus-Write geklappt → „vom Box-Watchdog zurückgenommen“,
//     nur begonnen oder gescheitert → „vermutlich vom Box-Watchdog“, sonst „Ursache unbekannt“.
//   • zeigt einen roten Hinweis mit Uhrzeit und Alter, bis DVhub Modus 2 wieder bestätigt fährt, danach 24 h gelb (E7).
// Nur Dateien und Meldungen, kein Modbus. Wirft nie.

import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

import { forcedRunDir, instanceId } from './sungrow-forced-guard.js';

const LIST = 'releases.json';
const MAX_ENTRIES = 20;
const MAX_BYTES = 64 * 1024;
const STARTED_FINAL_MS = 60000;   // länger als das Gesamtlimit des Watchdogs (8 s): dann bleibt es bei "started"
const POLL_MS = 15000;
const RETRY_MS = 60000;
const YELLOW_MS = 24 * 3600000;
const ID_RE = /^[0-9a-f]{16}$/;

/** Ordner des Watchdogs (root). Die Umgebungsvariable ist nur für Tests da. */
export function watchdogRunDir(env = process.env) {
  return env.DVHUB_SUNGROW_WATCHDOG_RUN_DIR || '/run/dvhub-sungrow-watchdog';
}

export const newReleaseId = () => crypto.randomBytes(8).toString('hex');

/**
 * Watchdog-Seite: Eintrag anlegen oder (gleiche id) ersetzen. Nur in einem eigenen, nicht fremd beschreibbaren Ordner.
 * Datei 0644: DVhub (Dienstnutzer) liest sie. @returns {boolean} abgelegt
 */
export function recordWatchdogRelease(entry, { dir = watchdogRunDir() } = {}) {
  try {
    try { fs.mkdirSync(dir, { mode: 0o755 }); } catch (e) { if (e?.code !== 'EEXIST') throw e; }
    const st = fs.lstatSync(dir);
    if (!st.isDirectory() || st.uid !== process.getuid() || (st.mode & 0o022) !== 0) return false;
    const file = path.join(dir, LIST);
    let list = [];
    try {
      const f = fs.lstatSync(file);
      if (f.isFile() && f.size <= MAX_BYTES) list = JSON.parse(fs.readFileSync(file, 'utf8'));
    } catch { /* neu */ }
    if (!Array.isArray(list)) list = [];
    list = [...list.filter((e) => e?.id !== entry.id), entry].slice(-MAX_ENTRIES);
    const tmp = `${file}.tmp`;
    fs.writeFileSync(tmp, `${JSON.stringify(list)}\n`, { mode: 0o644 });
    fs.chmodSync(tmp, 0o644);
    fs.renameSync(tmp, file);
    return true;
  } catch { return false; }
}

const num = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : null);

function validEntry(e, instance) {
  return e && ID_RE.test(String(e.id)) && e.instance === instance && typeof e.bootId === 'string' && e.bootId
    && num(e.bootMs) != null && num(e.at) != null && typeof e.endpointKey === 'string' && (e.state === 'started' || e.state === 'done');
}

/**
 * DVhub-Seite: gültige Einträge dieser Instanz. Ordner und Datei müssen root (dem Watchdog) oder dem eigenen Nutzer
 * gehören und dürfen nicht fremd beschreibbar sein.
 */
export function readWatchdogReleases({ dir = watchdogRunDir(), instance, trustUids = [0, process.getuid()] }) {
  if (!instance) return [];
  try {
    const d = fs.lstatSync(dir);
    if (!d.isDirectory() || !trustUids.includes(d.uid) || (d.mode & 0o022) !== 0) return [];
    const file = path.join(dir, LIST);
    const f = fs.lstatSync(file);
    if (!f.isFile() || !trustUids.includes(f.uid) || (f.mode & 0o022) !== 0 || f.size > MAX_BYTES) return [];
    const list = JSON.parse(fs.readFileSync(file, 'utf8'));
    return Array.isArray(list) ? list.filter((e) => validEntry(e, instance)) : [];
  } catch { return []; }
}

/** Ergebnis einer Rücknahme: done mit geklapptem Modus-Write = sicher, sonst nur begonnen oder gescheitert. */
const modeWritten = (e) => e.state === 'done' && e.result?.master?.mode === true;

/** Text für den Hinweis und das Protokoll. */
export function releaseText(e, clock) {
  const age = num(e.ageMs) != null ? ` (DVhub-Lebenszeichen ${Math.round(e.ageMs / 1000)} s alt)` : '';
  return modeWritten(e)
    ? `Der Box-Watchdog hat um ${clock(e.at)} Uhr den Sungrow-Akku in den Eigenverbrauch zurückgegeben${age}. DVhub hatte sich nicht mehr gemeldet (hängt oder Speicher voll).`
    : `Der Box-Watchdog hat um ${clock(e.at)} Uhr begonnen, den Sungrow-Akku in den Eigenverbrauch zurückzugeben${age}; ob es geklappt hat, ist nicht bekannt.`;
}

/**
 * DVhub-Seite (nur der Master). report(event, payload, level) liefert ein Promise: true = in der Datenbank,
 * null = keine Datenbank (gilt als abgeliefert), false = gescheitert (in 60 s erneut).
 */
export function createWatchdogReleaseFeed({ dataDir, runDir = forcedRunDir(), dir = watchdogRunDir(), report, setWarning = null, monoNow, boot, clock = (at) => new Date(at).toISOString().slice(11, 16), trustUids }) {
  const instance = () => instanceId(dataDir);
  const ackFile = () => { const id = instance(); return id ? path.join(runDir, `release-acks-${id}.json`) : null; };
  const acked = new Set();
  const assigned = new Set();
  const pending = new Map(); // id → nächster Versuch (monoton); in Arbeit = Infinity
  let lastPollMono = null;
  let hint = null; // { id, at, red: boolean, yellowUntilBootMs }
  let lastRelease = null;

  try {
    const f = ackFile();
    if (f) {
      const st = fs.lstatSync(f);
      if (st.isFile() && st.uid === process.getuid() && st.size <= MAX_BYTES) for (const id of JSON.parse(fs.readFileSync(f, 'utf8'))) if (ID_RE.test(String(id))) acked.add(id);
    }
  } catch { /* keine Quittungen */ }
  // Am Start gelten schon quittierte Rücknahmen als zugeordnet: ein neuer Prozess erklärt damit keinen neuen Rückfall.
  for (const id of acked) assigned.add(id);

  function saveAcks(ids) {
    const f = ackFile();
    if (!f) return;
    try {
      const tmp = `${f}.tmp`;
      fs.writeFileSync(tmp, `${JSON.stringify(ids)}\n`, { mode: 0o600 });
      fs.chmodSync(tmp, 0o600);
      fs.renameSync(tmp, f);
    } catch { /* dann im Speicher; nach einem Neustart ggf. doppelt (id) */ }
  }

  function showHint() {
    if (!setWarning) return;
    if (!hint) { setWarning('sungrow_watchdog_release', null); return; }
    setWarning('sungrow_watchdog_release', hint.text, hint.red ? 'error' : undefined);
  }

  function deliver(e, m) {
    pending.set(e.id, Infinity);
    const payload = {
      id: e.id, at: new Date(e.at).toISOString(), ageMs: num(e.ageMs), noAgeReason: e.noAgeReason ?? null, clock: e.clock ?? null,
      source: e.source ?? null, owner: e.owner ?? null, state: e.state, modeWritten: modeWritten(e), result: e.result ?? null,
      text: releaseText(e, clock),
    };
    let p;
    try { p = Promise.resolve(report('sungrow_watchdog_release', payload, 'error')); } catch { p = Promise.resolve(false); }
    return p.then((ok) => ok, () => false).then((ok) => {
      if (ok === false) { pending.set(e.id, m + RETRY_MS); return false; }
      pending.delete(e.id);
      acked.add(e.id);
      return true;
    });
  }

  /** Liste lesen, neue Rücknahmen melden und anzeigen. force: sofort (Rückfall bemerkt). @returns {Promise<void>} */
  function poll({ force = false } = {}) {
    const m = monoNow();
    if (!force && lastPollMono != null && m - lastPollMono < POLL_MS) return Promise.resolve();
    lastPollMono = m;
    const b = boot();
    const entries = readWatchdogReleases({ dir, instance: instance(), ...(trustUids ? { trustUids } : {}) });
    const jobs = [];
    for (const e of entries) {
      if (acked.has(e.id)) continue;
      const final = e.state === 'done' || !b || e.bootId !== b.bootId || b.bootMs - e.bootMs >= STARTED_FINAL_MS;
      // E7: die jüngste noch nicht quittierte Rücknahme wird rot angezeigt; ihr Text folgt dem Stand (begonnen → fertig).
      if (hint?.id === e.id) { lastRelease = e; if (hint.red) hint.text = releaseText(e, clock); }
      else if (!hint || e.at > hint.at) { hint = { id: e.id, at: e.at, bootMs: e.bootMs, red: true, text: releaseText(e, clock) }; lastRelease = e; }
      if (!final) continue;
      const next = pending.get(e.id);
      if (next === Infinity || (next != null && m < next)) continue;
      jobs.push(deliver(e, m));
    }
    if (hint && !hint.red && b && hint.yellowUntilBootMs != null && b.bootMs >= hint.yellowUntilBootMs) hint = null;
    showHint();
    return Promise.all(jobs).then((r) => {
      if (r.some(Boolean)) saveAcks([...acked].filter((id) => entries.some((e) => e.id === id)));
    });
  }

  /**
   * Rückfall auf Modus 0 zuordnen (T14). sinceBootMs: Laufzeit bei DVhubs letzter Bestätigung von Modus 2 (null =
   * unbekannt, dann zählt jede noch nicht zugeordnete Rücknahme dieses Starts).
   * @returns {{ cause: 'watchdog'|'probable'|'unknown', ageMs?: number|null, id?: string }}
   */
  function classify({ endpointKey, sinceBootMs = null }) {
    const b = boot();
    if (!b) return { cause: 'unknown' };
    const cands = readWatchdogReleases({ dir, instance: instance(), ...(trustUids ? { trustUids } : {}) })
      .filter((e) => e.endpointKey === endpointKey && e.bootId === b.bootId && (sinceBootMs == null || e.bootMs >= sinceBootMs) && !assigned.has(e.id))
      .sort((x, y) => y.bootMs - x.bootMs);
    const e = cands[0];
    if (!e) return { cause: 'unknown' };
    assigned.add(e.id);
    return { cause: modeWritten(e) ? 'watchdog' : 'probable', ageMs: num(e.ageMs), id: e.id };
  }

  /** DVhub fährt Modus 2 wieder bestätigt: roter Hinweis wird 24 h gelb (E7). */
  function forcedConfirmed() {
    if (!hint || !hint.red) return;
    const b = boot();
    hint = { ...hint, red: false, yellowUntilBootMs: (b ? b.bootMs : hint.bootMs) + YELLOW_MS };
    showHint();
  }

  /** Für den Status (E8): letzte bekannte Rücknahme dieser Instanz, ohne Adressen. */
  function status() {
    if (!lastRelease) return null;
    return { at: new Date(lastRelease.at).toISOString(), ageS: num(lastRelease.ageMs) != null ? Math.round(lastRelease.ageMs / 1000) : null, modeWritten: modeWritten(lastRelease), delivered: acked.has(lastRelease.id) };
  }

  return { poll, classify, forcedConfirmed, status };
}
