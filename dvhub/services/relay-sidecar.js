// services/relay-sidecar.js — support/relay.json sicher lesen und schreiben (M31a).
//
// relay.json trägt Host, Port und Benutzer des Support-Relays und die vom Portal
// zugeteilten Ports. Bis 29.11.2026 überschrieben support-provision.sh und
// docker-entrypoint.sh die Datei bei JEDEM Start direkt (erst leeren, dann
// schreiben): war die Platte voll, blieb sie leer, die Ports waren weg und der
// Fern-Support ließ sich nicht mehr öffnen. Ein Lesefehler galt außerdem als {}.
//
// Regeln:
//   - Fünf Zustände: ok, missing, empty, broken, unreadable. Aus einer Datei,
//     die nicht „ok“ ist, kommt kein einziger Wert.
//   - Eine nicht lesbare Datei (Rechte, E/A-Fehler, Verweis, kein normaler
//     Dateityp) wird nie überschrieben.
//   - Geschrieben wird nur bei einer Änderung, immer über eine eigene
//     Zwischendatei mit fsync. Bis zum Umbenennen bleibt die alte Datei, wie sie ist.
//   - Host, Port und Benutzer kommen nur aus RELAY_DEFAULTS (mitgeliefert) oder
//     aus der gültigen Datei, Ports nur vom Aufrufer oder aus der gültigen Datei.
//   - Wer schreibt, hält unter Linux die Sperre auf dem Ordner support/
//     (scripts/relay-sidecar.mjs über flock, siehe dort).
//
// Keine Abhängigkeit zur App: die Einrichtung ruft das ohne laufendes DVhub auf.

import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

// Identisch mit RELAY_HOST/RELAY_PORT/RELAY_USER in support-provision.sh und
// docker/docker-entrypoint.sh (Test: container-support.test.js).
export const RELAY_DEFAULTS = Object.freeze({ host: 'support.dvhub.de', port: 47821, user: 'dvhub-support' });

const MAX_BYTES = 64 * 1024;
const STALE_TMP_MS = 10 * 60_000;
const HOST_RE = /^[A-Za-z0-9][A-Za-z0-9.-]{0,252}$/;
const USER_RE = /^[A-Za-z_][A-Za-z0-9_.-]{0,63}$/;

// Fehlercodes ohne freien Text: gehen so ans Installateurs-Portal.
const STORAGE_CODES = Object.freeze({
  ENOSPC: 'disk_full', EDQUOT: 'quota_full', EROFS: 'read_only', EACCES: 'permission_denied', EPERM: 'permission_denied', EIO: 'io_error',
});
export function storageErrorCode(err) {
  return STORAGE_CODES[err?.code] || 'unknown';
}

const isPort = (v, { zero = false } = {}) => {
  if (typeof v !== 'number' && !(typeof v === 'string' && /^\d{1,5}$/.test(v))) return false;
  const n = Number(v);
  return Number.isInteger(n) && n <= 65535 && (zero ? n >= 0 : n >= 1);
};
const absent = (v) => v === undefined || v === null || v === '';

function fieldsValid(o) {
  return (absent(o.host) || (typeof o.host === 'string' && HOST_RE.test(o.host)))
    && (absent(o.user) || (typeof o.user === 'string' && USER_RE.test(o.user)))
    && (absent(o.port) || isPort(o.port))
    && (absent(o.shellPort) || isPort(o.shellPort, { zero: true }))
    && (absent(o.webPort) || isPort(o.webPort, { zero: true }));
}

/**
 * Datei lesen, ohne Verweisen zu folgen und ohne an einer FIFO zu hängen.
 * @returns {{kind:'missing'|'unreadable'|'content', text?:string, id?:string, error?:Error}}
 *   id = Kennung genau dieser Datei (Gerät, Inode, Größe, Zeiten)
 */
const fileId = (st) => [st.dev, st.ino, st.size, st.mtimeNs, st.ctimeNs].join(':');
function readRegular(file, fsImpl) {
  const C = fs.constants;
  let fd;
  try {
    fd = fsImpl.openSync(file, C.O_RDONLY | (C.O_NOFOLLOW || 0) | (C.O_NONBLOCK || 0));
  } catch (error) {
    return error?.code === 'ENOENT' ? { kind: 'missing' } : { kind: 'unreadable', error };
  }
  try {
    const st = fsImpl.fstatSync(fd, { bigint: true });
    if (!st.isFile() || st.size > BigInt(MAX_BYTES)) return { kind: 'unreadable', error: null };
    return { kind: 'content', text: String(fsImpl.readFileSync(fd, 'utf8')), id: fileId(st) };
  } catch (error) {
    return { kind: 'unreadable', error };
  } finally {
    try { fsImpl.closeSync(fd); } catch { /* schon zu */ }
  }
}

/**
 * Zustand von relay.json.
 * @returns {{state:'ok'|'missing'|'empty'|'broken'|'unreadable', data:object, text:string|null}}
 *   data ist nur bei „ok“ gefüllt; text ist der gelesene Inhalt (für den
 *   Vergleich direkt vor dem Umbenennen), sonst null.
 */
export function readRelayState(file, fsImpl = fs) {
  const r = readRegular(file, fsImpl);
  if (r.kind !== 'content') return { state: r.kind, data: {}, text: null };
  if (!r.text.trim()) return { state: 'empty', data: {}, text: r.text };
  let o;
  try { o = JSON.parse(r.text); } catch { o = null; }
  if (!o || typeof o !== 'object' || Array.isArray(o) || !fieldsValid(o)) return { state: 'broken', data: {}, text: r.text };
  return { state: 'ok', data: o, text: r.text };
}

const changed = () => Object.assign(new Error('Datei wurde inzwischen geändert'), { code: 'ECHANGED' });

/**
 * Inhalt atomar schreiben. `expected` ist der vorher gelesene Inhalt (null =
 * Datei fehlte). Passt er direkt vor dem Umbenennen nicht mehr, wird nichts
 * geändert (Fehlercode ECHANGED).
 * @returns {{durable:boolean}} durable:false = steht an ihrem Platz, aber der
 *   Ordner ließ sich nicht sichern.
 */
export function replaceFileAtomic(file, text, { mode, expected, fsImpl = fs }) {
  const dir = path.dirname(file);
  const tmp = path.join(dir, `${path.basename(file)}.tmp-${process.pid}-${crypto.randomBytes(6).toString('hex')}`);
  let fd = null;
  let made = false;
  try {
    fd = fsImpl.openSync(tmp, 'wx', mode);
    made = true;
    const buf = Buffer.from(text, 'utf8');
    for (let off = 0; off < buf.length;) off += fsImpl.writeSync(fd, buf, off, buf.length - off);
    fsImpl.fchmodSync(fd, mode);          // unabhängig von umask
    fsImpl.fsyncSync(fd);
    fsImpl.closeSync(fd);
    fd = null;

    const now = readRegular(file, fsImpl);
    if (expected === null) {
      if (now.kind !== 'missing') throw changed();
      // link() scheitert, wenn inzwischen jemand die Datei angelegt hat —
      // rename() würde sie überschreiben.
      let linked = false;
      try { fsImpl.linkSync(tmp, file); linked = true; } catch (e) {
        if (e?.code === 'EEXIST') throw changed();
        if (!['EPERM', 'ENOTSUP', 'EOPNOTSUPP', 'ENOSYS', 'EMLINK'].includes(e?.code)) throw e;
      }
      if (linked) fsImpl.unlinkSync(tmp);
      else fsImpl.renameSync(tmp, file);   // Dateisystem ohne harte Verweise: Schutz ist die Sperre
    } else {
      if (now.kind !== 'content' || now.text !== expected) throw changed();
      // Zuletzt nur noch eine einzige Abfrage: Ist es noch genau die verglichene
      // Datei? Eine Version vor M31a ersetzt sie ohne Sperre — das Fenster dafür
      // ist nur noch der Moment zwischen diesen beiden Aufrufen.
      let last;
      try { last = fsImpl.lstatSync(file, { bigint: true }); } catch { throw changed(); }
      if (fileId(last) !== now.id) throw changed();
      fsImpl.renameSync(tmp, file);
    }
    made = false;
  } finally {
    if (fd !== null) { try { fsImpl.closeSync(fd); } catch { /* egal */ } }
    if (made) { try { fsImpl.unlinkSync(tmp); } catch { /* war nicht da */ } }
  }
  let dfd = null;
  try {
    dfd = fsImpl.openSync(dir, fs.constants.O_RDONLY);
    fsImpl.fsyncSync(dfd);
    return { durable: true };
  } catch {
    return { durable: false };
  } finally {
    if (dfd !== null) { try { fsImpl.closeSync(dfd); } catch { /* egal */ } }
  }
}

/** Zwischendateien aus einem Absturz entfernen (nur unter der Sperre aufrufen). */
function removeStaleTmp(file, fsImpl) {
  try {
    const dir = path.dirname(file);
    const prefix = `${path.basename(file)}.tmp-`;
    for (const name of fsImpl.readdirSync(dir)) {
      if (!name.startsWith(prefix)) continue;
      const p = path.join(dir, name);
      try {
        const st = fsImpl.lstatSync(p);
        if (st.isFile() && Date.now() - st.mtimeMs > STALE_TMP_MS) fsImpl.unlinkSync(p);
      } catch { /* weg oder nicht unsere */ }
    }
  } catch { /* nur Aufräumen */ }
}

const serialize = (o) => `${JSON.stringify(o, null, 2)}\n`;

function store(file, cur, next, fsImpl) {
  if (cur.state === 'ok' && JSON.stringify(cur.data) === JSON.stringify(next)) return { ok: true, changed: false, state: cur.state };
  try {
    removeStaleTmp(file, fsImpl);
    const { durable } = replaceFileAtomic(file, serialize(next), { mode: 0o644, expected: cur.text, fsImpl });
    return { ok: true, changed: true, state: cur.state, ...(durable ? {} : { durable: false }) };
  } catch (e) {
    if (e?.code === 'ECHANGED') return { ok: false, error: 'relay_changed', detail: 'relay_changed', state: cur.state };
    return { ok: false, error: 'write_failed', detail: storageErrorCode(e), state: cur.state };
  }
}

const unreadable = () => ({ ok: false, error: 'relay_unreadable', detail: 'relay_unreadable', state: 'unreadable' });

// Ändert sich die Datei zwischen Lesen und Umbenennen (eine Version vor M31a
// kennt die Sperre noch nicht), auf dem neuen Stand neu versuchen. Mehrfach:
// die alte Einrichtung leert die Datei erst und schreibt dann.
const CHANGED_TRIES = 5;
function withRetry(step) {
  let r = step();
  for (let i = 1; i < CHANGED_TRIES && r.error === 'relay_changed'; i += 1) r = step();
  return r;
}

/**
 * Einrichtung: Host, Port und Benutzer sicherstellen. Zugeteilte Ports und
 * unbekannte Felder einer gültigen Datei bleiben unverändert.
 */
export function ensureRelayFile(file, relay = RELAY_DEFAULTS, { fsImpl = fs } = {}) {
  const want = { host: relay.host, port: Number(relay.port), user: relay.user };
  if (absent(want.host) || absent(want.user) || !want.port || !fieldsValid(want)) return { ok: false, error: 'invalid_relay', detail: 'invalid_relay' };
  return withRetry(() => {
    const cur = readRelayState(file, fsImpl);
    if (cur.state === 'unreadable') return unreadable();
    const next = { ...cur.data, ...want };
    if (next.shellPort == null) next.shellPort = 0;
    if (next.webPort == null) next.webPort = 0;
    return store(file, cur, next, fsImpl);
  });
}

/**
 * Vom Portal zugeteilte (vom Aufrufer geprüfte) Ports übernehmen. Fehlende
 * Angaben zum Relay kommen aus RELAY_DEFAULTS, nie aus einer kaputten Datei.
 */
export function assignRelayFilePorts(file, { shellPort, webPort }, { fsImpl = fs } = {}) {
  if (!isPort(shellPort) || !isPort(webPort) || Number(shellPort) === Number(webPort)) return { ok: false, error: 'invalid_ports' };
  const ports = { shellPort: Number(shellPort), webPort: Number(webPort) };
  return withRetry(() => {
    const cur = readRelayState(file, fsImpl);
    if (cur.state === 'unreadable') return unreadable();
    if (cur.state === 'ok' && Number(cur.data.shellPort) === ports.shellPort && Number(cur.data.webPort) === ports.webPort) {
      return { ok: true, changed: false, state: cur.state };
    }
    const next = { ...cur.data };
    for (const [k, v] of Object.entries(RELAY_DEFAULTS)) if (absent(next[k])) next[k] = v;
    return store(file, cur, { ...next, ...ports }, fsImpl);
  });
}

/**
 * Andere Datei in support/ (sshd_config, support_authorized_keys) nur bei
 * Änderung atomar schreiben. Verweise und andere Dateitypen werden abgelehnt.
 */
export function putFileIfChanged(file, text, mode, { fsImpl = fs } = {}) {
  const r = readRegular(file, fsImpl);
  if (r.kind === 'unreadable') return { ok: false, error: 'file_unreadable', detail: 'unknown' };
  try {
    if (r.kind === 'content' && r.text === text) {
      if ((fsImpl.lstatSync(file).mode & 0o777) === mode) return { ok: true, changed: false };
    }
    removeStaleTmp(file, fsImpl);
    replaceFileAtomic(file, text, { mode, expected: r.kind === 'missing' ? null : r.text, fsImpl });
    return { ok: true, changed: true };
  } catch (e) {
    return { ok: false, error: 'write_failed', detail: storageErrorCode(e) };
  }
}
