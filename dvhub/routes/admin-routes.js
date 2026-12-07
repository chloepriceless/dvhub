// routes/admin-routes.js — Datenbank-Sicherung und -Wiederherstellung
// (/api/db/*), TimescaleDB-Wartung, System und Dienst (/api/admin/health,
// service, system), API-Token (rotate/revoke) und DVhub-Update
// (/api/admin/update/check|apply|channel).
//
// Aus routes-api.js herausgelöst (2026-10-15, Wartung: Aufteilung der großen
// Routen-Datei). Der Code ist unverändert; was er aus createApiRoutes braucht
// (Antwort-Helfer, Auth, Update-Helfer), kommt über `deps`. Gibt `false`
// zurück, wenn die Anfrage keine dieser Routen ist.

import * as crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parseBody } from '../server-utils.js';
import { runtimeInfo } from '../runtime-info.js';
import { streamPgDump, runDbRestore } from '../services/db-backup.js';
import { readTimescaleStatus, runTimescaleExtUpgrade } from '../services/timescale-maintenance.js';
import { readReleaseInfo } from '../release-info.js';
import { assertTargetKnowsProfile } from '../services/update-profile-check.js';

// GUI DB-Restore (POST /api/db/restore): stream a raw request body straight to
// a file on disk with a hard byte ceiling and proper backpressure, so a
// multi-hundred-MB .dump upload is never buffered in the LXC's memory. Rejects
// early on the content-length header when present, and otherwise enforces the
// cap chunk-by-chunk. Resolves { bytes }; rejects with err.code='TOO_LARGE' on
// overflow (413) or the underlying stream error otherwise. The caller unlinks
// the temp file on every path.
function saveUploadToFile(req, filePath, maxBytes) {
  return new Promise((resolve, reject) => {
    const cl = Number(req.headers['content-length']);
    if (Number.isFinite(cl) && cl > maxBytes) {
      const e = new Error('body_too_large'); e.code = 'TOO_LARGE'; reject(e); return;
    }
    const ws = fs.createWriteStream(filePath);
    let total = 0;
    let failed = false;
    const fail = (err) => { if (failed) return; failed = true; try { ws.destroy(); } catch { /* ignore */ } try { req.destroy(); } catch { /* ignore */ } reject(err); };
    req.on('data', (chunk) => {
      if (failed) return;
      total += chunk.length;
      if (total > maxBytes) { const e = new Error('body_too_large'); e.code = 'TOO_LARGE'; fail(e); return; }
      if (!ws.write(chunk)) { req.pause(); ws.once('drain', () => { if (!failed) req.resume(); }); }
    });
    req.on('end', () => { if (!failed) ws.end(); });
    req.on('error', fail);
    ws.on('error', fail);
    ws.on('finish', () => { if (!failed) resolve({ bytes: total }); });
  });
}

// Software-Update aus der Oberfläche (Review 25.10.2026, P1): /opt/dvhub gehört
// root, der Dienst kann dort nichts schreiben. git fetch/stash/checkout,
// npm install und post-update.sh laufen darum über den root-eigenen Einstieg
// dvhub-update (Kopie von dvhub-update.sh, prüft seine Argumente selbst).
// Lesende git-Aufrufe (rev-parse, log, describe, tag …) bleiben beim Dienst.
//  - stash: nur geänderte versionierte Dateien — `git stash --include-untracked`
//    räumte früher eos-venv/, forecast-venv/ und bin/ mit weg.
//  - npm-install: Lockfile-Marker vorher ungültig, nach Erfolg neu.
//  - checkout-*: nur Stände ab dieser Härtung (Untergrenze im Skript).
export const UPDATE_HELPER = '/usr/local/libexec/dvhub-update';
// Paketpflege und Port-Recht (Gegenprüfung 25.10.2026, P2): nur feste Aktionen
// über root-eigene Hilfsskripte (dvhub-apt.sh, dvhub-setcap.sh). Früher sudo
// apt-get/apt/fuser/setcap mit beliebigen Argumenten.
export const APT_HELPER = '/usr/local/libexec/dvhub-apt';
// Release-Pakete (docs/release-pakete.md): auf einer Paket-Box ersetzt der
// root-eigene Einstieg dvhub-release das git-Update. Er lädt nur signierte
// Pakete, startet Installation und Rückweg als eigene Unit (überlebt den
// Neustart von DVhub) und meldet den Fortschritt über `status`.
export const RELEASE_HELPER = '/usr/local/libexec/dvhub-release';
const RELEASE_VERSION = /^v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)$/;
// Bleeding Edge für Paket-Boxen (Christin, 05.11.2026; 1.0.9 ließ nur stable
// zu): erlaubt, sobald ein signierter dev-Index erreichbar ist
// (seit dem dev-Schlüssel channels/index-dev-v2.json + .sig, Namensraum
// dvhub-release-index-dev — der Helfer lädt und prüft beides bei `check dev`). Gibt es keinen, lehnt der
// Kanalwechsel mit dieser Meldung ab, und eine Box mit dev in der Config
// (Altbestand, Import) prüft und installiert wie in 1.0.9 stable.
export const PACKAGE_DEV_NOTICE = 'Für Paket-Installationen ist derzeit kein Bleeding-Edge-Paket veröffentlicht. Die Box bleibt auf Stabil.';
// Kanal-Rückfall (Paket-Box): Vermerk des laufenden Kanalwechsels im
// Datenordner — der Auftrag startet DVhub neu, ein Vermerk im Speicher ginge
// dabei verloren.
export const CHANNEL_SWITCH_FILE = 'update-channel-switch.json';
const CHANNEL_SWITCH_MAX_AGE_MS = 6 * 3600 * 1000;
// Ein Auftrag schreibt bei jedem Schritt seinen Status (updated). Bleibt er so
// lange still auf running/queued, lebt er nicht mehr: Strom weg beim Download
// oder Entpacken, bevor der Helfer pending vermerkt — dann plant boot-hook kein
// resume, und der Status bliebe für immer „running“ (Codex 6a497589, P2). Länger
// als die längste stille Phase (post-update.sh bis 60 min, release.conf).
const CHANNEL_SWITCH_ABANDONED_MS = 90 * 60 * 1000;
// Verwaist heißt „der alte Stand läuft noch“ — das gilt nur für die Phasen vor
// dem Umschalten (dvhub-release fetchAndUnpack/unpack). Ab switch ist pending gesetzt:
// Strom weg dann → boot-hook plant resume, und erst resume entscheidet (alter
// oder neuer Stand). Ein Rückfall vorher setzte den Kanal zurück, obwohl der
// neue Stand womöglich schon läuft (1.0.9-Rest, Strom > 90 min weg).
const CHANNEL_SWITCH_PRE_SWITCH_PHASES = new Set(['queued', 'start', 'index', 'download', 'verify', 'unpack', 'verify-files']);
const UPDATE_CHANNELS = ['stable', 'dev'];
export const SETCAP_HELPER = '/usr/local/libexec/dvhub-setcap';
// npm install auf einem langsamen Board braucht oft mehr als eine Minute; ein
// Abbruch per Timeout ließ früher node_modules halb zurück.
const NPM_INSTALL_TIMEOUT_MS = 10 * 60 * 1000;
const POST_UPDATE_TIMEOUT_MS = 5 * 60 * 1000;

export function createAdminRoutes(deps) {
  const {
    ctx, getCfg, pushLog,
    json, checkAuth, adminHealthPayload, execFileAsync, SECURITY_HEADERS,
    actorContext, deriveClientIp, tokenFingerprint,
    GIT_SHA_REF, SEMVER_TAG, compareSemverTag, selectLatestSemverTag, assertNoDowngrade, listReachableReleaseTags,
  } = deps;

  const updateHelper = (args, timeout = 30000) => execFileAsync('sudo', ['-n', UPDATE_HELPER, ...args], { timeout });
  // Vor jedem gewollten Checkout, nie beim automatischen Rückweg (checkout-commit rollbackRev).
  const assertKnowsProfile = (ref, repoRoot, appDir) => assertTargetKnowsProfile({
    ref, repoRoot, appDir, loadedConfig: ctx.getLoadedConfig?.() ?? null,
    git: (args) => execFileAsync('git', args, { cwd: repoRoot, timeout: 5000 }),
  });
  const npmInstallOmitDev = () => updateHelper(['npm-install'], NPM_INSTALL_TIMEOUT_MS);
  // stash: nur „nichts zu sichern“ darf weiterlaufen. Exit 4 (Sperre belegt,
  // npm im Hintergrund) bricht das Update ab, bevor etwas ausgecheckt wird
  // (Gegenprüfung 6e7f6bfb) — sonst liefe der Checkout über ungesicherte Änderungen.
  const stashForUpdate = () => updateHelper(['stash']).catch((e) => {
    if (e?.code === 4) throw new Error(String(e.stderr || e.message || 'Update läuft bereits').trim().split('\n').at(-1));
    return { stdout: 'No local changes' };
  });
  const aptHelper = (action, timeout) => execFileAsync('sudo', ['-n', APT_HELPER, action], { timeout });

  // ── Paket-Box ──
  const releaseInfo = () => readReleaseInfo(ctx.getAppDir());
  const releaseHelper = async (args, timeout = 60000) => {
    const r = await execFileAsync('sudo', ['-n', RELEASE_HELPER, ...args], { timeout });
    try { return JSON.parse(String(r.stdout || '').trim().split('\n').at(-1) || '{}'); } catch { return { ok: true }; }
  };
  const helperMessage = (e) => String(e?.stderr || e?.message || 'Fehler').trim().split('\n').at(-1).replace(/^dvhub-release:\s*/, '');
  // Exit 4 = läuft bereits, 3 = abgelehnt (Vorbedingung) → 409; sonst 500.
  const releaseError = (res, e, event) => {
    const msg = helperMessage(e);
    pushLog(event, { error: msg });
    return json(res, e?.code === 4 || e?.code === 3 ? 409 : 500, { ok: false, mode: 'package', error: msg });
  };
  // onStarted läuft nur, wenn der Helfer den Auftrag angenommen hat (z. B.
  // Kanal erst dann speichern — wie beim git-Weg, Gegenprüfung 9b949e21). Sein
  // Rückgabewert landet in der Antwort; ein Fehler darin macht den laufenden
  // Auftrag nicht zum Fehlschlag (Gegenprüfung be05dd73, P3).
  const startReleaseJob = async (res, args, event, extra = {}, onStarted = null) => {
    let out;
    try {
      out = await releaseHelper(args, 30000);
    } catch (e) {
      return releaseError(res, e, `${event}_error`);
    }
    let more = {};
    if (onStarted) {
      try { more = onStarted(out) || {}; } catch (e) { more = { warning: String(e?.message || e) }; pushLog(`${event}_after_start_error`, { error: more.warning }); }
    }
    // Task G4 (Support-Tunnel): Zeitstempel des Update-Starts, damit der Support-Tunnel während eines laufenden
    // Updates nicht automatisch schließt (der Support arbeitet womöglich gerade daran).
    try { ctx.lastUpdateStartedAt = Date.now(); } catch { /* best effort */ }
    pushLog(event, { args: args.join(' '), ...extra });
    return json(res, 200, { ok: true, mode: 'package', job: args[0], started: out.started !== false, ...extra, ...more,
      message: 'Auftrag gestartet — Fortschritt unter /api/admin/update/status' });
  };
  // Grundversion X.Y.Z vergleichen (dev-Stände sortieren vor dem gleichnamigen
  // Release — das ist kein Rückschritt, ein kleineres X.Y.Z schon).
  const baseVersionCmp = (a, b) => {
    const p = (v) => (String(v || '').match(/^(\d+)\.(\d+)\.(\d+)/) || []).slice(1).map(Number);
    const x = p(a), y = p(b);
    if (x.length !== 3 || y.length !== 3) return null;
    for (let i = 0; i < 3; i += 1) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
    return 0;
  };
  // Commit-Zeit (ms) aus einer dev-Version <X.Y.Z>-dev.<JJJJMMTThhmmss>.<sha>.
  const devCommitMs = (v) => {
    const m = /-dev\.(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})\./.exec(String(v || ''));
    return m ? Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]) : null;
  };
  /**
   * Wäre die Installation von target (Kanal channel) ein Rückschritt gegenüber
   * dem laufenden Paket? Kleinere Grundversion — oder gleiche Grundversion, aber
   * der laufende dev-Stand ist jünger als das Ziel (dev-Box mit Fixes nach dem
   * Tag → stable-Paket derselben Nummer; Gegenprüfung 1d4ca47d, P2). Liefert
   * die 400-Antwort oder null. target 'latest' fragt den Helfer (check), außer
   * die check-Antwort des Kanals liegt schon vor (known).
   */
  const packageDowngrade = async (channel, target, allowDowngrade, known = null) => {
    if (allowDowngrade) return null;
    const chk = known || await releaseHelper(['check', channel], 60000);
    const cur = chk?.current?.version || null;
    const latest = chk?.latest || {};
    const to = target === 'latest' ? (latest.version || null) : target;
    // Ohne verwertbare Antwort (kein JSON, keine Version) nicht durchlassen —
    // vorher galt das als „kein Rückschritt“ (Gesamtprüfung 1.0.9). Mit
    // allowDowngrade geht es weiter ausdrücklich.
    if (!cur || !to) throw new Error(`downgrade_check_failed: Versionsprüfung ohne ${!cur ? 'installierte' : 'Ziel-'}Version`);
    if (to === cur) return null;
    const c = baseVersionCmp(to, cur);
    let older = c === -1;
    if (c === 0) {
      const curMs = devCommitMs(cur);
      if (curMs != null) {
        const toMs = devCommitMs(to) ?? (to === latest.version ? Date.parse(latest.date || '') : NaN);
        older = !Number.isFinite(toMs) || toMs < curMs;
      } else if (devCommitMs(to) != null) {
        // Release X.Y.Z → dev-Stand X.Y.Z-dev.…: main steht nach einem Release
        // schon auf der nächsten Nummer (test/release-build.test.js), ein
        // dev-Paket derselben Grundversion stammt also von vor dem Release —
        // ein Rückschritt, außer es ist genau der Release-Commit (Codex
        // c84c098d, P2).
        const curSha = String(chk?.current?.git_sha || '');
        const toSha = to === latest.version ? String(latest.git_sha || '') : '';
        older = !(curSha && toSha && curSha === toSha);
      }
    }
    if (!older) return null;
    return { ok: false, mode: 'package', error: 'downgrade_blocked', detail: `downgrade_blocked: ${to} ist älter als ${cur}`, current: cur, target: to };
  };

  // ── Kanal einer Paket-Box ──
  // Ist ein signierter dev-Index erreichbar? Der Helfer lädt index-dev-v2.json
  // samt .sig und prüft Signatur und Inhalt; ohne verwertbare Version gilt er
  // als nicht veröffentlicht. target: 'latest' oder eine gezielte Version —
  // für die muss es ein Paket dieser Architektur geben (Codex 19fd8ea5, P2).
  // → { ok, chk } bzw. { ok: false, detail }.
  const probeDevIndex = async (target = 'latest') => {
    try {
      const chk = await releaseHelper(['check', 'dev'], 60000);
      if (chk?.ok === false || !chk?.latest?.version) return { ok: false, detail: 'dev-Index ohne verwertbare Version' };
      // Paket für die Architektur dieser Box? Sonst scheiterte der Auftrag
      // sicher an „kein Paket für …“ (Codex c84c098d, P2).
      const forArch = target === 'latest'
        ? chk.latest.available === true
        : (target === chk.latest.version ? chk.latest.available === true : (chk.availableVersions || []).includes(target));
      if (!forArch) return { ok: false, detail: `kein Bleeding-Edge-Paket ${target === 'latest' ? '' : `${target} `}für die Architektur dieser Box (${chk.arch || 'unbekannt'})` };
      return { ok: true, chk };
    } catch (e) {
      return { ok: false, detail: helperMessage(e) };
    }
  };
  // Wirksamer Kanal für check/apply: dev nur mit erreichbarem dev-Index, sonst
  // stable wie in 1.0.9 (mit Hinweis). chk = check-Antwort für dev, sonst null.
  const resolvePackageChannel = async (target = 'latest') => {
    if (ctx.getRawCfg()?.updateChannel !== 'dev') return { channel: 'stable', chk: null, notice: null };
    const d = await probeDevIndex(target);
    if (d.ok) return { channel: 'dev', chk: d.chk, notice: null };
    pushLog('update_dev_package_unavailable', { detail: String(d.detail).slice(0, 300), mode: 'package' });
    return { channel: 'stable', chk: null, notice: PACKAGE_DEV_NOTICE };
  };

  // ── Kanal-Rückfall (Paket-Box, Gesamtprüfung 03.11.2026) ──
  // Der Kanal wird gespeichert, sobald der Helfer den Auftrag annimmt. Scheitert
  // der Auftrag danach (Index, Download, Signatur, Gesundheit, Rücknahme) oder
  // startet er gar nicht (Sperre belegt), setzt der Server updateChannel auf den
  // alten Wert zurück — nicht nur die Oberfläche ihr Auswahlfeld. Erkannt am
  // Helfer-Status: erster install-Auftrag, der nach dem Vermerk begann — oder
  // dessen Fortsetzung nach einem Stromausfall (resume). Solange der Vermerk
  // offen ist, nimmt der Server keinen neuen Auftrag an; sonst hielte er dessen
  // Ergebnis für das des Wechsels (Codex ddd3f1bb, P2).
  let channelSwitchMem = null;
  let channelWatch = null;
  const channelSwitchPath = () => {
    const dir = typeof ctx.getDataDir === 'function' ? ctx.getDataDir() : null;
    return dir ? path.join(dir, CHANNEL_SWITCH_FILE) : null;
  };
  const readChannelSwitch = () => {
    const p = channelSwitchPath();
    let m = channelSwitchMem;
    if (p) {
      try { m = JSON.parse(fs.readFileSync(p, 'utf8')); } catch { m = null; }
    }
    if (!m || !UPDATE_CHANNELS.includes(m.from) || !UPDATE_CHANNELS.includes(m.to) || !Number.isFinite(Date.parse(m.at))) return null;
    return m;
  };
  const writeChannelSwitch = (m) => {
    const p = channelSwitchPath();
    if (!p) { channelSwitchMem = m; return; }
    const tmp = `${p}.tmp-${process.pid}`;
    fs.writeFileSync(tmp, `${JSON.stringify(m)}\n`, { mode: 0o600 });
    fs.renameSync(tmp, p);
  };
  const clearChannelSwitch = () => {
    channelSwitchMem = null;
    const p = channelSwitchPath();
    if (p) { try { fs.rmSync(p, { force: true }); } catch { /* nächster Versuch beim nächsten Status */ } }
  };
  const settleChannelSwitch = (st, helperOut = null) => {
    const m = readChannelSwitch();
    if (!m) return null;
    const mine = st && (st.job === 'install' || st.job === 'resume') && Date.parse(st.started || '') >= Date.parse(m.at);
    if (!mine) {
      // Kein Status zu diesem Auftrag mehr zu erwarten (Statusdatei weg o. Ä.):
      // nach 6 h aufgeben, die Config bleibt, wie sie ist.
      if (Date.now() - Date.parse(m.at) > CHANNEL_SWITCH_MAX_AGE_MS) {
        clearChannelSwitch();
        pushLog('update_channel_switch_expired', { from: m.from, to: m.to, at: m.at });
      }
      return null;
    }
    let abandoned = false;
    if (st.state === 'queued' || st.state === 'running') {
      const last = Date.parse(st.updated || st.started || '');
      if (!Number.isFinite(last) || Date.now() - last <= CHANNEL_SWITCH_ABANDONED_MS) return null;
      // Nach dem Umschalten (Phase ab switch, oder der Helfer meldet ein
      // offenes Journal): resume abwarten. Kommt nie eins, nach 6 h ohne
      // Lebenszeichen aufgeben — Config bleibt, Sperre frei.
      if (!CHANNEL_SWITCH_PRE_SWITCH_PHASES.has(st.phase || 'start') || helperOut?.pending === true) {
        if (Date.now() - last > CHANNEL_SWITCH_MAX_AGE_MS) {
          clearChannelSwitch();
          pushLog('update_channel_switch_expired', { from: m.from, to: m.to, at: m.at, phase: st.phase || null });
        }
        return null;
      }
      // Verwaist: der alte Stand läuft (umgeschaltet wird erst nach pending) —
      // wie ein gescheiterter Wechsel behandeln.
      abandoned = true;
    }
    // Bleibt eine Fortsetzung auf der neuen Version, bleibt auch ihr Kanal. Der Auftrag gilt weiter als gescheitert.
    const kept = st.job === 'resume' && st.state === 'failed' && st.result === 'kept' && helperOut?.pending !== true && releaseInfo();
    if (st.state === 'ok' || (kept && kept.version === st.version && kept.channel === m.to)) { clearChannelSwitch(); return { state: 'kept', channel: m.to }; }
    const now = ctx.getRawCfg() || {};
    const result = abandoned ? 'abandoned' : (st.result || st.state || 'failed');
    if ((now.updateChannel || 'stable') !== m.to) {
      // Inzwischen von Hand umgestellt: nicht überschreiben.
      clearChannelSwitch();
      pushLog('update_channel_revert_skipped', { from: m.to, to: m.from, current: now.updateChannel || 'stable', result });
      return { state: 'unchanged', channel: now.updateChannel || 'stable' };
    }
    const fresh = JSON.parse(JSON.stringify(now));
    fresh.updateChannel = m.from;
    try {
      ctx.saveAndApplyConfig(fresh);
    } catch (e) {
      // Vermerk bleibt: der nächste Status-Abruf bzw. der Wächter versucht es
      // erneut (Codex ddd3f1bb, P2).
      pushLog('update_channel_revert_error', { from: m.to, to: m.from, result, error: String(e?.message || e) });
      return { state: 'revert_failed', channel: m.to, error: String(e?.message || e) };
    }
    clearChannelSwitch();
    pushLog('update_channel_reverted', { from: m.to, to: m.from, result, message: String(st.message || '').slice(0, 300), mode: 'package' });
    return { state: 'reverted', channel: m.from, from: m.to };
  };
  // Helfer-Status holen und einen offenen Kanalwechsel abschließen.
  const pollChannelSwitch = async () => {
    if (!readChannelSwitch()) return null;
    try {
      const r = await releaseHelper(['status'], 15000);
      return settleChannelSwitch(r?.status, r);
    } catch {
      return null;
    }
  };
  // Vor jedem neuen Auftrag: offenen Kanalwechsel abschließen; ist er noch
  // offen (läuft, Status nicht lesbar), 409 statt eines zweiten Auftrags.
  const channelSwitchBusy = async (res, event) => {
    await pollChannelSwitch();
    const m = readChannelSwitch();
    if (!m) return false;
    pushLog(event, { reason: 'channel_switch_pending', from: m.from, to: m.to, mode: 'package' });
    json(res, 409, { ok: false, mode: 'package', error: 'channel_switch_pending', message: `Der Kanalwechsel auf ${m.to === 'dev' ? 'Bleeding Edge' : 'Stabil'} läuft noch — bitte warten, bis er abgeschlossen ist.` });
    return true;
  };
  // Ohne Oberfläche (niemand fragt den Status ab): nach dem Neustart durch den
  // Auftrag schaut der Server selbst nach, bis der Vermerk erledigt ist.
  const startChannelWatch = () => {
    if (channelWatch || !readChannelSwitch()) return;
    channelWatch = setInterval(async () => {
      if (!readChannelSwitch()) { clearInterval(channelWatch); channelWatch = null; return; }
      await pollChannelSwitch();
      if (!readChannelSwitch() && channelWatch) { clearInterval(channelWatch); channelWatch = null; }
    }, Number.isFinite(deps.channelWatchMs) ? deps.channelWatchMs : 15000);
    channelWatch.unref?.();
  };
  // Beim Start: liegt ein Vermerk, und ist das eine Paket-Box? (Ohne Vermerk
  // keine weitere Prüfung — Testumgebungen haben nicht jeden ctx-Helfer.)
  try {
    if (readChannelSwitch() && typeof ctx.getAppDir === 'function' && releaseInfo()) startChannelWatch();
  } catch { /* der Status-Abruf schließt den Wechsel später ab */ }

  return async function handleAdminRoute(req, res, url) {
    // --- Datenbank-Backup herunterladen (pg_dump custom, streamed) ---
    // GET-only LAN bypass (appliance model, like /api/history/raw/export.*);
    // external callers still need Bearer. scope=full | energy15m.
    if (url.pathname === '/api/db/backup' && req.method === 'GET') {
      const cfg = getCfg();
      if (!cfg.telemetry?.enabled || !cfg.telemetry?.database) {
        return json(res, 503, { ok: false, error: 'telemetry database disabled' });
      }
      const scope = url.searchParams.get('scope') || 'full';
      // YYYY-MM-DD-HHMM stamp for the download filename.
      const d = new Date();
      const p2 = (n) => String(n).padStart(2, '0');
      const stamp = `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}-${p2(d.getHours())}${p2(d.getMinutes())}`;
      streamPgDump({
        scope,
        database: cfg.telemetry.database,
        res,
        securityHeaders: SECURITY_HEADERS,
        stamp,
        pushLog
      });
      return;
    }

    // Scheduled-backup status (last run, target, retention). GET-only LAN bypass.
    if (url.pathname === '/api/db/backup/status' && req.method === 'GET') {
      if (!ctx.dbBackupScheduler) return json(res, 503, { ok: false, error: 'backup scheduler unavailable' });
      return json(res, 200, { ok: true, status: ctx.dbBackupScheduler.getStatus() });
    }

    // Trigger the scheduled backup NOW (writes to the configured destinationDir).
    // POST → not LAN-bypassed → external callers need Bearer; runs the same path
    // as the daily job. Distinct from GET /api/db/backup (which streams to the
    // browser); this one writes a file to the network target.
    if (url.pathname === '/api/db/backup/run' && req.method === 'POST') {
      if (!ctx.dbBackupScheduler) return json(res, 503, { ok: false, error: 'backup scheduler unavailable' });
      const result = await ctx.dbBackupScheduler.runNow('manual');
      return json(res, result.ok ? 200 : 500, result);
    }

    // DESTRUCTIVE restore from an uploaded pg_dump (.dump, custom -Fc format).
    // Normal LAN-trust auth AND service-actions-gated, matching the posture of a
    // restart/update: it drops+recreates the telemetry DB. The upload streams
    // straight to a temp file (never buffered in memory), is validated as a
    // PGDMP archive, then pg_restore'd with the TimescaleDB pre/post_restore
    // dance when the extension is present. A restart is recommended afterwards so
    // the app's pool reconnects against the fresh schema.
    if (url.pathname === '/api/db/restore' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      // Im Container gibt es keine Service-Actions (kein systemd) — der Restore
      // ist dort aber DER Weg, Bestandsdaten zu übernehmen. Er läuft dann direkt
      // als DB-Admin (services/db-backup.js pgRuntime); Bearer bleibt Pflicht.
      const inContainer = process.env.DVHUB_RUNTIME === 'container';
      if (!inContainer && (!ctx.getServiceActionsEnabled || !ctx.getServiceActionsEnabled())) {
        return json(res, 403, { ok: false, error: 'service actions disabled' });
      }
      const cfg = getCfg();
      if (!cfg.telemetry?.enabled || !cfg.telemetry?.database) {
        return json(res, 503, { ok: false, error: 'telemetry database disabled' });
      }
      const MAX_RESTORE_BYTES = 8 * 1024 * 1024 * 1024; // 8 GB ceiling
      const tmpFile = path.join(os.tmpdir(), `dvhub-restore-${crypto.randomUUID()}.dump`);
      let bytes;
      try {
        ({ bytes } = await saveUploadToFile(req, tmpFile, MAX_RESTORE_BYTES));
      } catch (e) {
        try { fs.unlinkSync(tmpFile); } catch { /* ignore */ }
        if (e.code === 'TOO_LARGE') return json(res, 413, { ok: false, error: 'body_too_large' });
        return json(res, 400, { ok: false, error: 'upload_failed', detail: e.message });
      }
      // Validate the custom-format magic ("PGDMP") so a mis-uploaded file fails
      // fast — before we terminate backends or drop a single object.
      let magicOk = false;
      try {
        const fd = fs.openSync(tmpFile, 'r');
        const head = Buffer.alloc(5);
        const n = fs.readSync(fd, head, 0, 5, 0);
        fs.closeSync(fd);
        magicOk = n === 5 && head.toString('latin1') === 'PGDMP';
      } catch { /* not readable → treated as invalid dump below */ }
      if (!magicOk) {
        try { fs.unlinkSync(tmpFile); } catch { /* ignore */ }
        return json(res, 400, { ok: false, error: 'invalid_dump', hint: 'Erwartet wird eine .dump-Datei im pg_dump-Custom-Format (-Fc).' });
      }
      pushLog('db_restore_start', { bytes }, { ...actorContext(req), severity: 'warn' });
      let result;
      try {
        result = await runDbRestore({ database: cfg.telemetry.database, inFile: tmpFile });
      } catch (e) {
        result = { ok: false, code: null, stderr: e?.message || 'restore_exception', hadTimescale: false, ignoredErrors: 0 };
      } finally {
        try { fs.unlinkSync(tmpFile); } catch { /* ignore */ }
      }
      if (result.ok) {
        pushLog('db_restore_ok', { bytes, hadTimescale: result.hadTimescale, ignoredErrors: result.ignoredErrors || 0 }, { ...actorContext(req), severity: 'warn' });
        return json(res, 200, { ok: true, hadTimescale: result.hadTimescale, ignoredErrors: result.ignoredErrors || 0, restartRecommended: true });
      }
      pushLog('db_restore_failed', { bytes, code: result.code, stderr: (result.stderr || '').slice(0, 300) }, { ...actorContext(req), severity: 'error' });
      return json(res, 500, { ok: false, error: 'restore_failed', code: result.code, detail: (result.stderr || '').slice(0, 800), hadTimescale: result.hadTimescale, restartRecommended: true });
    }

    // --- TimescaleDB engine status (versions + updatePending) ---
    // Read-only GUI "Datenbank-Engine" card. GET-only LAN bypass (in the read
    // allowlist); external callers need Bearer. Merges a live version probe with
    // the nightly pkg-maintain.sh timer's bookkeeping (lastChecked/lastPkgUpgrade).
    if (url.pathname === '/api/db/timescale/status' && req.method === 'GET') {
      const cfg = getCfg();
      if (!cfg.telemetry?.enabled || !cfg.telemetry?.database) {
        return json(res, 503, { ok: false, error: 'telemetry database disabled' });
      }
      const statusFile = path.join(process.env.DV_DATA_DIR || '/var/lib/dvhub', 'timescale-status.json');
      const status = await readTimescaleStatus({ statusFile, database: cfg.telemetry.database });
      return json(res, 200, status);
    }

    // --- TimescaleDB extension upgrade ("Jetzt aktualisieren") ---
    // The deliberate, operator-triggered `ALTER EXTENSION timescaledb UPDATE`.
    // Normal LAN-trust auth AND service-actions-gated, like the
    // restore/restart endpoints, because it bounces PostgreSQL twice. Runs the
    // SAFE sequence (restart → ALTER → reconcile → restart), then — only when the
    // version actually moved — schedules a dvhub restart so the pg pool reconnects
    // clean. Responds BEFORE that app restart (like /api/admin/token/revoke).
    if (url.pathname === '/api/db/timescale/upgrade' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.getServiceActionsEnabled || !ctx.getServiceActionsEnabled()) {
        return json(res, 403, { ok: false, error: 'service actions disabled' });
      }
      const cfg = getCfg();
      if (!cfg.telemetry?.enabled || !cfg.telemetry?.database) {
        return json(res, 503, { ok: false, error: 'telemetry database disabled' });
      }
      pushLog('timescale_upgrade_start', {}, { ...actorContext(req), severity: 'warn' });
      let result;
      try {
        result = await runTimescaleExtUpgrade({ database: cfg.telemetry.database });
      } catch (e) {
        result = { ok: false, error: 'upgrade_exception', detail: e?.message || 'exception', from: null, to: null, restarted: false };
      }
      if (result.ok && result.restarted && !result.alreadyCurrent) {
        // Version moved forward + Postgres bounced twice → flush the app pool with
        // a scheduled dvhub restart. Respond FIRST — the restart kills this process.
        pushLog('timescale_upgrade_ok', { from: result.from, to: result.to }, { ...actorContext(req), severity: 'warn' });
        json(res, 200, { ...result, appRestartScheduled: true });
        if (ctx.scheduleServiceRestart) ctx.scheduleServiceRestart();
        return;
      }
      if (result.ok) {
        // alreadyCurrent no-op → nothing restarted, nothing to flush.
        pushLog('timescale_upgrade_noop', { from: result.from }, actorContext(req));
        return json(res, 200, { ...result, appRestartScheduled: false });
      }
      pushLog('timescale_upgrade_failed', { error: result.error, detail: (result.detail || '').slice(0, 200) }, { ...actorContext(req), severity: 'error' });
      return json(res, 500, { ...result, appRestartScheduled: false });
    }

    // --- Admin Health ---
    if (url.pathname === '/api/admin/health' && req.method === 'GET') {
      return json(res, 200, await adminHealthPayload());
    }

    // --- Admin Service Restart ---
    if (url.pathname === '/api/admin/service/restart' && req.method === 'POST') {
      if (!ctx.getServiceActionsEnabled()) {
        return json(res, 403, { ok: false, error: 'service actions disabled' });
      }
      const check = await ctx.runServiceCommand(['show', ctx.getServiceName(), '--property=Id', '--value']);
      if (!check.ok) {
        return json(res, 500, { ok: false, error: check.error, command: check.command });
      }
      ctx.scheduleServiceRestart();
      pushLog('service_restart_scheduled', { service: ctx.getServiceName() });
      return json(res, 202, {
        ok: true, accepted: true, service: ctx.getServiceName(),
        message: 'Service restart scheduled'
      });
    }

    // --- System Updates (OS packages) ---
    if (url.pathname === '/api/admin/system/updates/check' && req.method === 'GET') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      try {
        await aptHelper('refresh', 30000);
        const { stdout } = await aptHelper('list-upgradable', 15000);
        const lines = stdout.split('\n').filter(l => l.includes('/'));
        const packages = lines.map(l => {
          const match = l.match(/^([^\s/]+)\/\S+\s+(\S+)\s+\S+\s+\[upgradable from: ([^\]]+)\]/);
          return match ? { name: match[1], newVersion: match[2], currentVersion: match[3] } : null;
        }).filter(Boolean);
        const securityCount = lines.filter(l => l.includes('-security')).length;
        return json(res, 200, {
          ok: true,
          totalCount: packages.length,
          securityCount,
          packages: packages.slice(0, 50),
          checkedAt: new Date().toISOString()
        });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/admin/system/updates/apply' && req.method === 'POST') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      // Plan 08-01 Task 2 (CRITICAL #3): parse body BEFORE the try so `securityOnly`
      // is in scope for both the success (pushLog / response) and error branches.
      const body = await parseBody(req).catch(() => ({}));
      const securityOnly = body?.securityOnly === true;
      try {
        // Wait for any running apt/dpkg lock (max 60s)
        for (let i = 0; i < 12; i++) {
          try {
            await aptHelper('lock-held', 3000);
            await new Promise(r => setTimeout(r, 5000)); // lock held, wait 5s
          } catch { break; } // fuser exits non-zero = no lock
        }
        // Plan 08-01 Task 2: honour securityOnly by switching to the security-only
        // apt invocation (reads only /etc/apt/security.sources.list.d/*). Die
        // genauen apt-get-Aufrufe stehen jetzt fest in dvhub-apt.sh.
        const result = await aptHelper(securityOnly ? 'upgrade-security' : 'upgrade-all', 300000);
        // Ein node-Update loescht die Datei-Capability. Nur Boxen, deren Dienst
        // das Port-Recht noch NICHT ueber systemd bekommt (vor
        // node-runtime-provision.sh), brauchen setcap zurueck — sonst bliebe
        // node im secure mode und jemalloc waere still wieder aus.
        const unitAmbient = (await execFileAsync('systemctl', ['show', process.env.DV_SERVICE_NAME || 'dvhub.service', '-p', 'AmbientCapabilities', '--value'], { timeout: 5000 })
          .catch(() => ({ stdout: '' }))).stdout;
        if (!/cap_net_bind_service/.test(unitAmbient)) {
          // dvhub-setcap löst die node-Datei selbst auf (/usr/bin/node wie ExecStart).
          await execFileAsync('sudo', ['-n', SETCAP_HELPER, 'node'], { timeout: 5000 }).catch(() => {});
        }

        const outputLines = (result.stdout || '').split('\n');
        const upgraded = outputLines.filter(l => /^Setting up/.test(l)).map(l => l.replace('Setting up ', '').replace(/ \(.*/, ''));
        pushLog('system_updates_applied', { count: upgraded.length, securityOnly, packages: upgraded.slice(0, 20) });
        return json(res, 200, {
          ok: true,
          upgraded: upgraded.length,
          packages: upgraded.slice(0, 50),
          securityOnly,
          message: `${upgraded.length} Pakete aktualisiert`
        });
      } catch (e) {
        pushLog('system_updates_error', { error: e.message, securityOnly });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/admin/system/info' && req.method === 'GET') {
      if (!ctx.getServiceActionsEnabled()) {
        return json(res, 403, { ok: false, error: 'service actions disabled' });
      }
      try {
        const uptimeOut = (await execFileAsync('uptime', ['-p'], { timeout: 5000 }).catch(() => ({ stdout: '-' }))).stdout.trim();
        const hostnameOut = (await execFileAsync('hostname', [], { timeout: 5000 }).catch(() => ({ stdout: '-' }))).stdout.trim();
        const memOut = (await execFileAsync('free', ['-m'], { timeout: 5000 }).catch(() => ({ stdout: '' }))).stdout;
        const memMatch = memOut.match(/Mem:\s+(\d+)\s+(\d+)/);
        const diskOut = (await execFileAsync('df', ['-h', '/'], { timeout: 5000 }).catch(() => ({ stdout: '' }))).stdout;
        const diskMatch = diskOut.match(/\s+(\S+)\s+(\S+)\s+(\S+)\s+(\d+%)/);
        const kernelOut = (await execFileAsync('uname', ['-r'], { timeout: 5000 }).catch(() => ({ stdout: '-' }))).stdout.trim();
        const nodeVersion = process.version;
        return json(res, 200, {
          ok: true,
          runtime: runtimeInfo(),
          hostname: hostnameOut,
          uptime: uptimeOut,
          kernel: kernelOut,
          nodeVersion,
          memory: memMatch ? { totalMb: +memMatch[1], usedMb: +memMatch[2] } : null,
          disk: diskMatch ? { size: diskMatch[1], used: diskMatch[2], available: diskMatch[3], usePct: diskMatch[4] } : null
        });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/admin/system/reboot' && req.method === 'POST') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      pushLog('system_reboot', {});
      json(res, 200, { ok: true, message: 'System wird neu gestartet...' });
      setTimeout(() => {
        execFileAsync('sudo', ['reboot'], { timeout: 5000 }).catch(() => {});
      }, 1000);
      return;
    }

    /* Plan 09-01 threat model:
     * T-9-01-01 (Spoofing): admin endpoint requires checkAuth (Bearer + LAN-bypass guards). Mitigated.
     * T-9-01-02 (Information disclosure): raw token never logged — only 16-hex sha256 fingerprint. Mitigated.
     * T-9-01-03 (Denial of service): rotate is a 1-write op; rate-limited by plan 09-02 (admin endpoints no longer exempt from 120 req/min). Mitigated.
     * T-9-01-04 (Tampering): persist via ctx.saveAndApplyConfig — same writer as POST /api/config, atomic write. Mitigated.
     * T-9-01-05 (Elevation of privilege): revoke restart gated by DV_ENABLE_SERVICE_ACTIONS — operator opt-in, no implicit privilege grant. Mitigated.
     * T-9-01-06 (Repudiation): rotation/revocation actions land in audit_log via pushLog → writeAuditEntry with actor context + 16-hex fingerprint chain. Mitigated.
     */

    // Plan 09-01 (D-04): rotate API token. Generates a fresh 32-byte (64-hex-char)
    // token, persists via the existing config-save path, emits a distinctive
    // pushLog so rotations are filterable in the audit log panel. The new token
    // is returned ONCE in the response — operators must capture it immediately
    // since the old token is invalid the moment saveAndApplyConfig returns.
    if (url.pathname === '/api/admin/token/rotate' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const oldToken = getCfg().apiToken || '';
      const newToken = crypto.randomBytes(32).toString('hex'); // 64 hex chars, ~256 bits entropy
      const oldFp = tokenFingerprint(oldToken);  // null if oldToken was empty (D-05 allows that)
      const newFp = tokenFingerprint(newToken);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.apiToken = newToken;
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        return json(res, 500, { ok: false, error: 'persist_failed', detail: e?.message || null });
      }
      pushLog('token_rotated', {
        actor: req.headers['x-actor'] || 'admin',
        actorIp: deriveClientIp(req, getCfg()),
        oldFingerprint: oldFp,    // 16-hex chars OR null
        newFingerprint: newFp     // 16-hex chars
      }, { ...actorContext(req), severity: 'info' });
      return json(res, 200, { ok: true, token: newToken, fingerprint: newFp });
    }

    // Plan 09-01 (D-02 + D-04): revoke API token. Clears apiToken to ''. If
    // ctx.getServiceActionsEnabled() === true → also schedules a systemd restart so
    // any in-flight bearer session is invalidated. If service actions are
    // disabled → returns 503 (NOT 200) so the operator knows the restart didn't
    // happen, but the token IS still cleared in config (D-02). No process.exit, no crash.
    if (url.pathname === '/api/admin/token/revoke' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const oldFp = tokenFingerprint(getCfg().apiToken || '');
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.apiToken = '';
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        return json(res, 500, { ok: false, error: 'persist_failed', detail: e?.message || null });
      }
      pushLog('token_revoked', {
        actor: req.headers['x-actor'] || 'admin',
        actorIp: deriveClientIp(req, getCfg()),
        revokedFingerprint: oldFp  // 16-hex chars; null if previously empty
      }, { ...actorContext(req), severity: 'warn' });
      if (ctx.getServiceActionsEnabled && ctx.getServiceActionsEnabled()) {
        // Respond first so the client gets confirmation before the restart kicks
        json(res, 200, { ok: true, restart: 'scheduled', revokedFingerprint: oldFp });
        setTimeout(() => {
          const svc = (typeof ctx.getServiceName === 'function' && ctx.getServiceName()) || 'dvhub.service';
          execFileAsync('sudo', ['systemctl', 'restart', svc], { timeout: 5000 }).catch(() => {});
        }, 1000);
        return;
      }
      // D-02: 503 — service actions disabled, restart not performed, no crash
      return json(res, 503, { ok: false, restart: 'not_available', error: 'service_actions_disabled', revokedFingerprint: oldFp });
    }

    // --- Software Update Check ---
    if (url.pathname === '/api/admin/update/check' && req.method === 'GET') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      if (releaseInfo()) {
        try {
          const { channel, chk, notice } = await resolvePackageChannel();
          const c = chk || await releaseHelper(['check', channel]);
          // Ein Rückschritt ist kein Update (apply sperrt ihn ohnehin): etwa
          // eine dev-Box, deren dev-Index zurückgezogen wurde und die jetzt
          // stable prüft, oder nach einem Kanalwechsel mit Rückweg.
          let updateAvailable = c.updateAvailable === true;
          if (updateAvailable) {
            try { if (await packageDowngrade(channel, 'latest', false, c)) updateAvailable = false; } catch { /* Antwort ohne Versionen: wie vom Helfer */ }
          }
          const tag = (v) => (v ? `v${v}` : null);
          return json(res, 200, {
            ok: true, mode: 'package', channel,
            ...(notice ? { notice } : {}),
            current: { version: ctx.getAppVersion().versionLabel, tag: tag(c.current?.version), revision: (c.current?.git_sha || '').slice(0, 7) || null, release: c.current?.version || null },
            latest: { tag: tag(c.latest?.version), revision: (c.latest?.git_sha || '').slice(0, 7) || null, release: c.latest?.version || null, date: c.latest?.date || null },
            previous: c.previous || null,
            updateAvailable,
            availableVersions: (c.availableVersions || []).map(tag),
            changelog: Array.isArray(c.changelog) ? c.changelog : [],
          });
        } catch (e) {
          return releaseError(res, e, 'update_check_error');
        }
      }
      try {
        const repoRoot = ctx.getRepoRoot();
        const channel = ctx.getRawCfg().updateChannel || 'stable';
        await updateHelper(['fetch']);
        const localRev = (await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();

        // Shared branch-drift report (dev channel + stable pre-release fallback):
        // compare HEAD vs origin/main. Keeps check consistent with what apply would
        // actually do in the same situation (T-UPDATE-ANCHOR).
        const branchDriftResponse = async ({ currentTag = null, prerelease = false } = {}) => {
          const remoteRev = (await execFileAsync('git', ['rev-parse', 'origin/main'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
          const behind = Number((await execFileAsync('git', ['rev-list', '--count', 'HEAD..origin/main'], { cwd: repoRoot, timeout: 5000 })).stdout.trim());
          const ahead = Number((await execFileAsync('git', ['rev-list', '--count', 'origin/main..HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim());
          let changelog = '';
          if (behind > 0) {
            changelog = (await execFileAsync('git', ['log', '--oneline', 'HEAD..origin/main'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
          }
          return json(res, 200, {
            ok: true, channel,
            current: { version: ctx.getAppVersion().versionLabel, tag: currentTag, revision: localRev.slice(0, 7) },
            latest: { tag: null, revision: remoteRev.slice(0, 7) },
            behind, ahead,
            updateAvailable: behind > 0,
            ...(prerelease ? { prerelease: true } : {}),
            changelog: changelog ? changelog.split('\n').filter(Boolean) : []
          });
        };

        if (channel === 'stable') {
          let currentTag = null;
          try {
            currentTag = (await execFileAsync('git', ['describe', '--tags', '--exact-match', 'HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
          } catch { /* not on a tag */ }
          // T-UPDATE-ANCHOR: only tags reachable from origin/main are release anchors
          // (orphaned pre-cleanup tags like v0.4.2 must never count as "latest").
          const reachableTags = await listReachableReleaseTags(repoRoot);
          const latestTag = selectLatestSemverTag(reachableTags);
          if (!latestTag) {
            // Pre-release phase: no release tag reachable from origin/main yet.
            // Report branch drift so check+apply agree — apply follows origin/main
            // in this phase instead of erroring 'No release tags found'.
            return await branchDriftResponse({ currentTag, prerelease: true });
          }
          let changelog = '';
          if (currentTag && currentTag !== latestTag) {
            try { changelog = (await execFileAsync('git', ['log', '--oneline', `${currentTag}..${latestTag}`], { cwd: repoRoot, timeout: 5000 })).stdout.trim(); } catch { /* */ }
          } else if (!currentTag) {
            try { changelog = (await execFileAsync('git', ['log', '--oneline', `HEAD..${latestTag}`], { cwd: repoRoot, timeout: 5000 })).stdout.trim(); } catch { /* */ }
          }
          const updateAvailable = latestTag !== currentTag;
          const availableVersions = reachableTags
            ? reachableTags.split('\n').map((t) => t.trim()).filter((t) => SEMVER_TAG.test(t)).slice(0, 10)
            : [];
          return json(res, 200, {
            ok: true, channel,
            current: { version: ctx.getAppVersion().versionLabel, tag: currentTag, revision: localRev.slice(0, 7) },
            latest: { tag: latestTag, revision: null },
            updateAvailable,
            availableVersions,
            changelog: changelog ? changelog.split('\n').filter(Boolean) : []
          });
        } else {
          return await branchDriftResponse();
        }
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- Software Update Apply ---
    if (url.pathname === '/api/admin/update/apply' && req.method === 'POST') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      if (releaseInfo()) {
        // Paket-Box: Version (optional) prüfen, Auftrag an dvhub-release; der
        // Helfer startet neu, prüft /health und geht bei Fehlern selbst zurück.
        const body = await parseBody(req).catch(() => ({}));
        if (body?.ref) return json(res, 400, { ok: false, mode: 'package', error: 'ref_not_supported', detail: 'Gezielte Commits gibt es nur bei git-Installationen' });
        // Ein noch offener Kanalwechsel zuerst abschließen — sonst hielte der
        // Rückfall diesen neuen Auftrag für den des Wechsels.
        if (await channelSwitchBusy(res, 'update_apply_rejected')) return;
        let target = 'latest';
        if (body?.version !== undefined && body?.version !== null && body?.version !== '') {
          const m = RELEASE_VERSION.exec(String(body.version).trim());
          if (!m || String(body.version).length > 64) {
            pushLog('update_apply_rejected', { reason: 'invalid_version', got: String(body.version).slice(0, 64) });
            return json(res, 400, { ok: false, mode: 'package', error: 'invalid_version' });
          }
          target = m[1];
        }
        const { channel, chk, notice } = await resolvePackageChannel(target);
        // Dieselbe Rückschritt-Sperre wie beim Kanalwechsel (Gegenprüfung 1d4ca47d,
        // P2): nach Kanalwechsel + Rückweg meldet check sonst ein „Update“, das
        // zurückstuft.
        // Versions-Check einmal holen (dev liefert ihn via resolvePackageChannel,
        // stable nicht → dort nachfragen). Dient Rückschritt- UND noop-Prüfung.
        let apChk = chk;
        if (!apChk) {
          try { apChk = await releaseHelper(['check', channel], 60000); } catch (e) { return releaseError(res, e, 'update_apply_check_error'); }
        }
        let blocked;
        try { blocked = await packageDowngrade(channel, target, body?.allowDowngrade === true, apChk); } catch (e) { return releaseError(res, e, 'update_apply_check_error'); }
        if (blocked) {
          pushLog('update_apply_rejected', { reason: 'downgrade_blocked', current: blocked.current, requested: blocked.target, mode: 'package' });
          return json(res, 400, blocked);
        }
        // Schon auf der Zielversion? Dann KEINEN Job starten — der Helfer täte
        // nichts, der Job endete nach ~1 s und die GUI zeigte nichts Klares
        // (Tester-Fund 1.0.10). Stattdessen eine eigene, klare noop-Antwort.
        // packageDowngrade lässt gleiche Versionen durch (dort kein Rückschritt),
        // darum hier gesondert prüfen.
        const curVer = apChk?.current?.version || null;
        const toVer = target === 'latest' ? (apChk?.latest?.version || null) : target;
        if (curVer && toVer && curVer === toVer) {
          pushLog('update_apply_noop', { current: curVer, target: toVer, channel });
          return json(res, 200, { ok: true, mode: 'package', noop: true, current: curVer, target: toVer, message: 'Bereits auf der neuesten Version' });
        }
        return startReleaseJob(res, ['install', target, channel], 'update_package_started', { channel, target, ...(notice ? { notice } : {}) });
      }
      try {
        const body = await parseBody(req).catch(() => ({}));
        // Plan 08-04 Task 1 Step 4: semver validation + downgrade guard.
        // targetVersion is passed directly to `git checkout` — an attacker with
        // a stolen token otherwise gets arbitrary-ref checkout (incl. shell
        // metacharacters if git ever interprets them) and version-downgrade attacks.
        const rawVersion = body?.version;
        let targetVersion = null;
        if (rawVersion !== undefined && rawVersion !== null && rawVersion !== '') {
          const versionStr = String(rawVersion).trim();
          if (!SEMVER_TAG.test(versionStr)) {
            pushLog('update_apply_rejected', { reason: 'invalid_semver', got: versionStr });
            return json(res, 400, { ok: false, error: 'invalid_semver', got: versionStr });
          }
          // Downgrade guard: compare against currently-installed package version.
          // compareSemver returns -1/0/+1 (a<b, a==b, a>b).
          const currentVersion = ctx.getAppVersion?.()?.version || ctx.getAppVersion?.()?.versionLabel || '0.0.0';
          if (!body?.allowDowngrade && compareSemverTag(versionStr, currentVersion) < 0) {
            pushLog('update_apply_rejected', { reason: 'downgrade_blocked', current: currentVersion, requested: versionStr });
            return json(res, 400, { ok: false, error: 'downgrade_blocked', current: currentVersion, requested: versionStr });
          }
          targetVersion = versionStr;
        }
        // T-COMMIT-PIN: optionaler `ref` (Commit-SHA) — installiert gezielt diesen
        // Bleeding-Edge-Stand statt des Channel-HEAD. Strikte Hex-SHA-Validierung
        // hier, Erreichbarkeits-Anker beim Checkout unten.
        const rawRef = body?.ref;
        let pinRef = null;
        if (rawRef !== undefined && rawRef !== null && rawRef !== '') {
          const refStr = String(rawRef).trim();
          if (!GIT_SHA_REF.test(refStr)) {
            pushLog('update_apply_rejected', { reason: 'invalid_ref', got: refStr.slice(0, 64) });
            return json(res, 400, { ok: false, error: 'invalid_ref', got: refStr.slice(0, 64) });
          }
          pinRef = refStr;
        }
        const repoRoot = ctx.getRepoRoot();
        const appDir = ctx.getAppDir();
        const channel = ctx.getRawCfg().updateChannel || 'stable';
        let gitOutput = '';
        const rollbackRev = (await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
        const stashResult = await stashForUpdate();
        const hasStash = !stashResult.stdout.includes('No local changes');

        try {
          // --- git fetch + downgrade guard + checkout (inside inner try for rollback coverage) ---
          // T-0100: resolve the TARGET version for whichever channel/ref we are about to
          // check out and refuse a downgrade BEFORE touching the working tree (the explicit
          // stable targetVersion was already guarded above; auto-selected refs were not).
          const currentVersionNow = ctx.getAppVersion?.()?.version || ctx.getAppVersion?.()?.versionLabel || '0.0.0';
          const allowDowngrade = body?.allowDowngrade === true;
          // Shared branch-follow step (dev channel + stable pre-release fallback):
          // checks out origin/main — read ITS package.json version first and refuse a
          // downgrade (origin/main can be far behind the running code). package.json
          // path is derived relative to the repo root so flat + nested layouts work.
          const followOriginMain = async () => {
            const relAppDir = path.relative(repoRoot, appDir).split(path.sep).join('/');
            const pkgGitPath = (relAppDir ? relAppDir + '/' : '') + 'package.json';
            const mainPkg = await execFileAsync('git', ['show', `origin/main:${pkgGitPath}`], { cwd: repoRoot, timeout: 5000 }).catch(() => ({ stdout: '' }));
            let mainVersion;
            try { mainVersion = JSON.parse(mainPkg.stdout || '{}').version || null; } catch { mainVersion = null; }
            assertNoDowngrade(mainVersion, currentVersionNow, { allowDowngrade, label: 'origin/main' });
            await assertKnowsProfile('origin/main', repoRoot, appDir);
            await updateHelper(['checkout-main']);
            // Operator-facing gitOutput: the checkout -B above already moved HEAD to
            // origin/main, so the pull is a no-op and prints "Already up to date." even
            // when the update jumped revisions (observed live: rollbackRev 477f3fd →
            // c9f7ce3 reported "Already up to date."). Report the real movement.
            const newRev = (await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
            return newRev.slice(0, 7) === rollbackRev.slice(0, 7)
              ? 'Already up to date.'
              : `Updated ${rollbackRev.slice(0, 7)} → ${newRev.slice(0, 7)}`;
          };
          if (pinRef) {
            // T-COMMIT-PIN: gezielter Commit statt Channel-HEAD. Fetch, dann exakt
            // die install.sh-Anker-Semantik: Ref muss existieren UND von origin/main
            // erreichbar sein (kein verwaister/fremder Commit). Detached HEAD ist
            // beabsichtigt — das nächste normale Channel-Update löst den Pin wieder
            // auf. KEIN Downgrade-Guard (der Operator pinnt bewusst, wie --ref).
            await updateHelper(['fetch']);
            let refSha = '';
            try {
              refSha = (await execFileAsync('git', ['rev-parse', '--verify', '--quiet', `${pinRef}^{commit}`], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
            } catch { refSha = ''; }
            if (!refSha) { const e = new Error(`ref_not_found: ${pinRef}`); e.code = 'ref_not_found'; throw e; }
            try {
              await execFileAsync('git', ['merge-base', '--is-ancestor', refSha, 'origin/main'], { cwd: repoRoot, timeout: 5000 });
            } catch { const e = new Error(`ref_not_reachable: ${pinRef} ist nicht von origin/main erreichbar`); e.code = 'ref_not_reachable'; throw e; }
            await assertKnowsProfile(refSha, repoRoot, appDir);
            await updateHelper(['checkout-commit', refSha]);
            pushLog('update_pinned_ref', { ref: pinRef, sha: refSha.slice(0, 7), from: rollbackRev.slice(0, 7) });
            gitOutput = `Pinned ${rollbackRev.slice(0, 7)} → ${refSha.slice(0, 7)} (ref ${pinRef})`;
          } else if (channel === 'stable') {
            await updateHelper(['fetch']);
            // T-UPDATE-ANCHOR: only tags reachable from origin/main are release
            // anchors — an orphaned pre-cleanup tag (v0.4.2) must never be selected.
            const selectedTag = targetVersion || selectLatestSemverTag(await listReachableReleaseTags(repoRoot));
            if (selectedTag) {
              // Explicit targetVersion was already downgrade-checked; guard an auto-selected tag.
              if (!targetVersion) assertNoDowngrade(selectedTag, currentVersionNow, { allowDowngrade, label: 'latest release tag' });
              await assertKnowsProfile(selectedTag, repoRoot, appDir);
              const checkout = await updateHelper(['checkout-tag', selectedTag]);
              gitOutput = `Checked out ${selectedTag}: ${checkout.stderr.trim()}`;
            } else {
              // Pre-release phase: no release tag reachable from origin/main yet.
              // Mirror install.sh ("Keine Release-Tags gefunden, verwende <branch>"):
              // follow origin/main instead of hard-failing — a pre-release stable box
              // must stay updatable. The first real release tag re-anchors the next update.
              pushLog('update_stable_prerelease_branch', { note: 'no release tag reachable from origin/main — following the branch' });
              gitOutput = `[pre-release] ${await followOriginMain()}`;
            }
          } else {
            await updateHelper(['fetch']);
            gitOutput = await followOriginMain();
          }

          // --- npm install + syntax check ---
          const npmInstall = await npmInstallOmitDev();
          await execFileAsync('node', ['--check', 'server.js'], { cwd: appDir, timeout: 5000 });

          // --- post-update.sh (system-level migrations: sudoers, Rechte, Pakete, tls) ---
          try {
            const postResult = await updateHelper(['post-update'], POST_UPDATE_TIMEOUT_MS);
            pushLog('post_update_applied', { output: (postResult.stdout || '').trim().split('\n').slice(-5).join('\n') });
          } catch (postErr) {
            pushLog('post_update_warning', { error: postErr.message });
            // Don't fail the update if post-update fails — it runs again on restart (ExecStartPre)
          }
          pushLog('update_applied', {
            channel,
            gitOutput: gitOutput.split('\n').slice(0, 5).join('\n'),
            npmOutput: npmInstall.stdout.trim().split('\n').slice(-3).join('\n')
          });
        } catch (updateErr) {
          pushLog('update_rollback', { reason: updateErr.message, rollbackTo: rollbackRev.slice(0, 7) });
          await updateHelper(['checkout-commit', rollbackRev]);
          await npmInstallOmitDev().catch(() => {});
          if (hasStash) await updateHelper(['stash-pop']).catch(() => {});
          throw new Error(`Update rolled back: ${updateErr.message}`, { cause: updateErr });
        }

        if (hasStash) {
          pushLog('update_stash_discarded', { note: 'local changes were stashed before update and not restored' });
        }

        ctx.scheduleServiceRestart();
        pushLog('service_restart_scheduled', { service: ctx.getServiceName(), reason: 'update' });
        return json(res, 200, {
          ok: true, channel,
          gitOutput,
          rolledBackFrom: rollbackRev.slice(0, 7),
          message: 'Update applied, service restart scheduled'
        });
      } catch (e) {
        pushLog('update_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- Update-Fortschritt (Paket-Box) ---
    if (url.pathname === '/api/admin/update/status' && req.method === 'GET') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      if (!releaseInfo()) return json(res, 200, { ok: true, mode: 'git' });
      try {
        const out = await releaseHelper(['status'], 15000);
        const channelSwitch = settleChannelSwitch(out?.status, out);
        return json(res, 200, { ...out, mode: 'package', ...(channelSwitch ? { channelSwitch } : {}) });
      } catch (e) {
        return releaseError(res, e, 'update_status_error');
      }
    }

    // --- Rückweg auf die vorige Version (Paket-Box, ohne Download) ---
    if (url.pathname === '/api/admin/update/rollback' && req.method === 'POST') {
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      if (!checkAuth(req, res)) return;
      if (!releaseInfo()) return json(res, 409, { ok: false, mode: 'git', error: 'Rückweg gibt es nur bei Paket-Installationen' });
      if (await channelSwitchBusy(res, 'update_rollback_rejected')) return;
      return startReleaseJob(res, ['rollback'], 'update_rollback_started');
    }

    // --- Update Channel ---
    if (url.pathname === '/api/admin/update/channel' && req.method === 'POST') {
      // M-6 (Plan 16-03): gate parity — the sibling /api/admin/update/check
      // and /api/admin/update/apply handlers both start with this exact
      // service-actions gate. Without it the channel change is persisted
      // even when service actions are disabled (T-16-11 EoP).
      if (!ctx.getServiceActionsEnabled()) return json(res, 403, { ok: false, error: 'service actions disabled' });
      try {
        const body = await parseBody(req);
        const channel = body?.channel;
        if (channel !== 'stable' && channel !== 'dev') {
          return json(res, 400, { ok: false, error: 'channel must be "stable" or "dev"' });
        }
        // Strix R-0003 (30.10.2026): ein Kanalwechsel checkte den neuesten
        // Release-Tag bzw. origin/main ohne Versionsprüfung aus und konnte
        // still zurückstufen. Jetzt dieselbe Sperre wie /update/apply — VOR
        // dem Speichern und vor jedem Checkout; zurückstufen nur ausdrücklich
        // mit allowDowngrade (wie bei /update/apply).
        const allowDowngrade = body?.allowDowngrade === true;
        const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
        next.updateChannel = channel;

        if (releaseInfo()) {
          // Paket-Box: das Neueste des Zielkanals installieren. dev-Versionen
          // sortieren vor dem gleichnamigen Release — das gilt nicht als
          // Rückschritt; eine kleinere Grundversion schon: dann wie beim git-Weg
          // nur mit allowDowngrade (Strix R-0003, Gegenprüfung bf393d9f, P2).
          if (await channelSwitchBusy(res, 'update_channel_rejected')) return;
          // Bleeding Edge nur mit erreichbarem, signiertem dev-Index (Christin,
          // 05.11.2026). Sonst kein halber Wechsel — Config bleibt, kein Auftrag.
          let known = null;
          if (channel === 'dev') {
            const d = await probeDevIndex();
            if (!d.ok) {
              pushLog('update_channel_rejected', { channel, reason: 'dev_package_unavailable', detail: String(d.detail).slice(0, 300), mode: 'package' });
              return json(res, 409, { ok: false, mode: 'package', error: 'dev_package_unavailable', message: PACKAGE_DEV_NOTICE, detail: d.detail, channel: 'stable' });
            }
            known = d.chk;
          }
          let blocked;
          try { blocked = await packageDowngrade(channel, 'latest', allowDowngrade, known); } catch (e) { return releaseError(res, e, 'update_channel_check_error'); }
          if (blocked) {
            pushLog('update_channel_rejected', { channel, reason: 'downgrade_blocked', current: blocked.current, target: blocked.target, mode: 'package' });
            return json(res, 400, blocked);
          }
          // Kanal erst speichern, wenn der Helfer den Auftrag angenommen hat —
          // lehnt er ab (409/500), bleibt der bisherige Kanal eingestellt. Auf
          // dem JETZIGEN Stand, nicht dem Klon vor dem Helfer-Aufruf (sonst gingen
          // Änderungen aus dieser Zeit verloren; Gegenprüfung be05dd73, P2).
          // Danach der Vermerk für den Rückfall; sein Zeitpunkt liegt VOR dem
          // Helfer-Aufruf, damit der Status dieses Auftrags (started) danach liegt.
          const switchAt = new Date().toISOString();
          return startReleaseJob(res, ['install', 'latest', channel], 'update_package_started', { channel, target: 'latest' }, () => {
            const fresh = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
            const from = UPDATE_CHANNELS.includes(fresh.updateChannel) ? fresh.updateChannel : 'stable';
            fresh.updateChannel = channel;
            ctx.saveAndApplyConfig(fresh);
            pushLog('update_channel_changed', { channel, mode: 'package' });
            try {
              writeChannelSwitch({ from, to: channel, at: switchAt });
              startChannelWatch();
            } catch (e) {
              pushLog('update_channel_switch_note_error', { error: String(e?.message || e) });
            }
            return { channelSaved: true };
          });
        }

        if (ctx.getServiceActionsEnabled()) {
          const repoRoot = ctx.getRepoRoot();
          const appDir = ctx.getAppDir();
          let gitOutput = '';
          const rollbackRev = (await execFileAsync('git', ['rev-parse', 'HEAD'], { cwd: repoRoot, timeout: 5000 })).stdout.trim();
          const currentVersionNow = ctx.getAppVersion?.()?.version || ctx.getAppVersion?.()?.versionLabel || '0.0.0';
          const originMainVersion = async () => {
            const relAppDir = path.relative(repoRoot, appDir).split(path.sep).join('/');
            const pkgGitPath = (relAppDir ? relAppDir + '/' : '') + 'package.json';
            const mainPkg = await execFileAsync('git', ['show', `origin/main:${pkgGitPath}`], { cwd: repoRoot, timeout: 5000 }).catch(() => ({ stdout: '' }));
            try { return JSON.parse(mainPkg.stdout || '{}').version || null; } catch { return null; }
          };
          // Gegenprüfung 9b949e21 (P2): auch bei gleicher Versionsnummer ist es
          // ein Rückschritt, wenn der laufende Stand Commits hat, die das Ziel
          // nicht enthält (dev-Box mit Fixes → stable-Tag derselben Version).
          const assertTargetContainsHead = async (ref) => {
            if (allowDowngrade) return;
            try {
              await execFileAsync('git', ['merge-base', '--is-ancestor', 'HEAD', ref], { cwd: repoRoot, timeout: 5000 });
            } catch {
              const n = await execFileAsync('git', ['rev-list', '--count', `${ref}..HEAD`], { cwd: repoRoot, timeout: 5000 })
                .then((r) => Number(String(r.stdout).trim()) || null).catch(() => null);
              const e = new Error(`downgrade_blocked: ${ref} enthält ${n ?? 'einige'} Commits des laufenden Stands nicht`);
              e.code = 'downgrade_blocked';
              throw e;
            }
          };
          // --- git fetch + Ziel bestimmen + Sperre (Gegenprüfung 9b949e21, P3:
          // vor dem Stash — ein gesperrter Wechsel lässt den Arbeitsbaum unberührt) ---
          let latestTag = null;
          try {
            await updateHelper(['fetch']);
            if (channel === 'stable') {
              // T-UPDATE-ANCHOR: only tags reachable from origin/main are release anchors.
              latestTag = selectLatestSemverTag(await listReachableReleaseTags(repoRoot));
            }
            if (latestTag) assertNoDowngrade(latestTag, currentVersionNow, { allowDowngrade, label: 'latest release tag' });
            else assertNoDowngrade(await originMainVersion(), currentVersionNow, { allowDowngrade, label: 'origin/main' });
            await assertTargetContainsHead(latestTag || 'origin/main');
            await assertKnowsProfile(latestTag || 'origin/main', repoRoot, appDir);
          } catch (guardErr) {
            if (!['downgrade_blocked', 'version_undeterminable', 'profile_unknown'].includes(guardErr.code)) throw guardErr;
            pushLog('update_channel_rejected', { channel, reason: guardErr.code, current: currentVersionNow, target: latestTag || 'origin/main' });
            return json(res, 400, { ok: false, error: guardErr.code, detail: guardErr.message, current: currentVersionNow, target: latestTag || 'origin/main' });
          }
          const stashResult = await stashForUpdate();
          const hasStash = !stashResult.stdout.includes('No local changes');
          try {
            if (latestTag) {
              await updateHelper(['checkout-tag', latestTag]);
              gitOutput = `Switched to stable: ${latestTag}`;
            } else if (channel === 'stable') {
              // Pre-release phase: no release tag reachable yet — save the channel
              // preference and keep following origin/main; the first real release
              // tag re-anchors on the next update. Hard-failing here (old behaviour:
              // throw 'No release tags found' → 500 + rollback) made the stable
              // channel unselectable before the first release.
              await updateHelper(['checkout-main']);
              gitOutput = 'Switched to stable: no release tag yet — following origin/main (pre-release)';
            } else {
              await updateHelper(['checkout-main']);
              gitOutput = 'Switched to dev: origin/main';
            }

            // --- npm install + syntax check ---
            await npmInstallOmitDev();
            await execFileAsync('node', ['--check', 'server.js'], { cwd: appDir, timeout: 5000 });
            // Erst jetzt speichern (Gegenprüfung 9b949e21, P2): scheitert der
            // Wechsel, bleibt der bisherige Kanal eingestellt. Auf dem JETZIGEN
            // Stand — sonst überschriebe der Klon vom Anfang Änderungen, die
            // während Checkout/npm gespeichert wurden (Gegenprüfung 368c7010).
            const fresh = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
            fresh.updateChannel = channel;
            ctx.saveAndApplyConfig(fresh);
          } catch (switchErr) {
            pushLog('channel_switch_rollback', { reason: switchErr.message, rollbackTo: rollbackRev.slice(0, 7) });
            await updateHelper(['checkout-commit', rollbackRev]);
            await npmInstallOmitDev().catch(() => {});
            if (hasStash) await updateHelper(['stash-pop']).catch(() => {});
            throw new Error(`Channel switch rolled back: ${switchErr.message}`, { cause: switchErr });
          }
          if (hasStash) {
            pushLog('channel_switch_stash_discarded', { note: 'local changes were stashed before switch and not restored' });
          }
          pushLog('update_channel_changed', { channel, gitOutput });
          ctx.scheduleServiceRestart();
          pushLog('service_restart_scheduled', { service: ctx.getServiceName(), reason: 'channel_switch' });
          return json(res, 200, {
            ok: true, channel, gitOutput,
            message: `Channel switched to ${channel}, service restart scheduled`
          });
        }

        ctx.saveAndApplyConfig(next);
        pushLog('update_channel_changed', { channel, note: 'config-only, service actions disabled' });
        return json(res, 200, {
          ok: true, channel,
          message: `Channel preference saved to ${channel}. Git switch will happen on next update.`
        });
      } catch (e) {
        pushLog('update_channel_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    return false;
  };
}
