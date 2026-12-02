#!/usr/bin/env node
// scripts/sungrow-forced-watchdog.mjs — unabhängiger Box-Watchdog (Absicherung C4, Dauer-Forced-Split).
//
// Läuft als eigener systemd-Timer (~alle 60 s), UNABHÄNGIG vom DVhub-Prozess — greift also auch, wenn DVhub hängt
// (nicht abgestürzt, aber reagiert nicht mehr). Prüft am Gerät: Steht der Master in Modus 2 (Forced), besitzt DVhub
// ihn (Merker) und ist das Lebenszeichen älter als die Frist (Standard 120 s) → DVhub führt den Forced mode nicht
// mehr nach → beide WR sicher zurück (Master Modus 0, beide 0xCC). Das Alter misst er seit A23 b (Christin 23.11.2026)
// mit der Laufzeit seit Systemstart (/proc/uptime + boot_id in der Datei), nicht mit der Wanduhr; nach einem Neustart
// der Maschine gilt ein Lebenszeichen aus dem früheren Start als alt.
// M30: Dazu liest er das Lebenszeichen in /run (services/inverter/sungrow-forced-guard.js) und nimmt das kleinere Alter.
// Den Ordner dafür legt er zu Beginn jedes Laufs an und prüft ihn. `--prepare` (sungrow-provision.sh) macht nur das:
// keine Konfiguration, kein Modbus.
// M30 E3 a: Fehlt der Besitz-Merker auf der Platte, zählt ein Eintrag in /run, solange genau der Prozess lebt, der
// Modus 2 bestätigt hat. ExecStopPost (sungrow-forced-release.mjs) liest ihn nicht.
//
// systemd (Beispiel):
//   # sungrow-forced-watchdog.service  (Type=oneshot)
//   ExecStart=/usr/bin/node /opt/dvhub/dvhub/scripts/sungrow-forced-watchdog.mjs
//   Environment=DV_APP_CONFIG=/opt/dvhub/dvhub/config.json
//   Environment=DATA_DIR=/var/lib/dvhub
//   # sungrow-forced-watchdog.timer   OnUnitActiveSec=60s

import path from 'node:path';

import { loadConfigFile } from '../config-model.js';
import { createModbusTransport } from '../transport-modbus.js';
import { wire, sungrowEmsConf } from '../services/inverter/sungrow.js';
import { sungrowForcedSafeOff, readForcedMarker, readForcedHeartbeat, watchdogShouldRelease, forcedConnections, unsafeConfigWithMarker } from '../services/inverter/sungrow-forced-safeoff.js';
import { ensureServiceRunDir, instanceId, readRunHeartbeat, runHeartbeatAge, runHeartbeatPath, shouldReportOnce } from '../services/inverter/sungrow-forced-guard.js';
import { newReleaseId, recordWatchdogRelease } from '../services/inverter/sungrow-watchdog-releases.js';
import { liveForcedOwner } from '../services/inverter/sungrow-forced-owner.js';
import { readBootClock } from '../services/mono-clock.js';

const MODE_ADDR = wire(13050);
const HARD_TIMEOUT_MS = Number(process.env.SUNGROW_WATCHDOG_TIMEOUT_MS) || 8000;
const STALE_MS = Number(process.env.SUNGROW_WATCHDOG_STALE_MS) || 120000;
const log = (msg, extra) => console.log(`[sungrow-forced-watchdog] ${msg}${extra ? ' ' + JSON.stringify(extra) : ''}`);
const warn = (msg, extra) => console.error(`[sungrow-forced-watchdog] ${msg}${extra ? ' ' + JSON.stringify(extra) : ''}`);

async function main() {
  const configPath = process.env.DV_APP_CONFIG || path.join(process.cwd(), 'config.json');
  const dataDir = process.env.DATA_DIR || path.dirname(configPath);
  const statePath = path.join(dataDir, 'sungrow_ems_state.json');
  const heartbeatPath = path.join(dataDir, 'sungrow_forced_heartbeat.json');

  const runDir = ensureServiceRunDir({ dataDir });
  if (shouldReportOnce(runDir.ok ? null : runDir.reason)) {
    warn('Ordner in /run nicht nutzbar — es zählt nur das Lebenszeichen im Datenordner (bei voller Platte kann es veralten). Meldung nur einmal je Grund.', runDir);
  }
  if (process.argv.includes('--prepare')) { log('Ordner in /run geprüft', runDir); return; }

  let cfg;
  try { cfg = loadConfigFile(configPath).effectiveConfig; }
  catch (e) { log('Config nicht lesbar', { error: e?.message || String(e) }); return; }
  const marker = readForcedMarker(statePath);
  // Restpunkt 1: ungültige Konfiguration + stehender Merker — DVhubs Modus 2 kann weiterlaufen, der Watchdog schreibt
  // nichts (C2). Laut melden statt still „kein Sungrow-EMS-Profil aktiv".
  if (!sungrowEmsConf(cfg)) {
    const unsafe = unsafeConfigWithMarker(cfg, marker);
    if (unsafe) { warn('Konfiguration ungültig — Forced-Merker steht, aber kein Schreibweg: NICHTS zurückgenommen. Wechselrichter von Hand prüfen (Modus 0, Befehl 0xCC).', unsafe); return; }
    log('kein Sungrow-EMS-Profil aktiv');
    return;
  }

  const { master, slave, masterKey } = forcedConnections(cfg);
  if (!master.host) { log('keine Master-Adresse'); return; }
  // M30 E3 a: Fehlt der Merker auf der Platte (oder zeigt er auf eine andere Verbindung), zählt der Eintrag in /run —
  // nur solange genau der Prozess noch lebt, der Modus 2 am Gerät bestätigt hat (sungrow-forced-owner.js).
  const diskOther = !!marker.endpointKey && marker.endpointKey !== masterKey;
  // Musste der Ordner gerade repariert werden, konnte DVhub dort womöglich seinen Eintrag nicht löschen: in diesem Lauf
  // zählen Einträge dann nicht (nächster Lauf in 60 s; DVhub löscht im nächsten Regeltakt).
  const ownedInRun = () => (!marker.owned || diskOther) && runDir.ok && !runDir.repaired
    && liveForcedOwner({ dataDir, uid: runDir.uid, masterKey, boot: readBootClock() });
  if (diskOther && !ownedInRun()) { log('Merker zeigt auf andere Verbindung'); return; }

  const transport = createModbusTransport({ connectTimeoutMs: 1500 });
  try {
    let liveMode = null;
    try {
      const regs = await transport.mbRequest({ host: master.host, port: master.port, unitId: master.unitId, fc: 3, address: MODE_ADDR, quantity: 1, timeoutMs: master.timeoutMs });
      liveMode = Array.isArray(regs) ? (Number(regs[0]) & 0xffff) : null;
    } catch (e) { log('Modus lesen fehlgeschlagen — nichts tun', { error: e?.message || String(e) }); return; }

    // A23 b: Alter über die Laufzeit seit Systemstart (bootMs/bootId der Datei gegen /proc), sonst Wanduhr wie bisher.
    const heartbeat = readForcedHeartbeat(heartbeatPath);
    // M30: zusätzlich /run; es gilt das kleinere Alter. Erst beide Dateien lesen, dann die Uhr (nie negative Alter).
    // /run zählt nur in einem geprüften Ordner und nur mit einer Datei des Dienstnutzers.
    const runFile = runDir.ok ? runHeartbeatPath({ dataDir }) : null;
    const runHeartbeat = runFile ? readRunHeartbeat(runFile, { uid: runDir.uid }) : null;
    const boot = readBootClock();
    const runAgeMs = runHeartbeatAge(runHeartbeat, { boot, masterKey });
    const runOwner = ownedInRun();
    const d = watchdogShouldRelease({ liveMode, markerOwned: (marker.owned && !diskOther) || runOwner, heartbeat, heartbeatAt: heartbeat?.at ?? null, runAgeMs, nowMs: Date.now(), boot, staleMs: STALE_MS });
    if (!d.release) { log('kein Eingriff', { ...d, liveMode }); return; }

    // M30 T12: VOR dem ersten Write ablegen (das Gesamtlimit kann den Lauf dazwischen beenden), danach mit Ergebnis.
    // Scheitert das Ablegen, wird trotzdem zurückgenommen. DVhub liest die Liste und meldet die Rücknahme.
    const entry = {
      id: newReleaseId(), instance: instanceId(dataDir), at: Date.now(), bootId: boot?.bootId ?? null, bootMs: boot?.bootMs ?? null,
      ageMs: Number.isFinite(d.ageMs) ? d.ageMs : null, noAgeReason: Number.isFinite(d.ageMs) ? null : 'kein_gueltiges_lebenszeichen',
      clock: d.clock ?? null, source: d.source ?? null, owner: runOwner ? 'run' : 'disk', endpointKey: masterKey, state: 'started',
    };
    const logged = recordWatchdogRelease(entry);
    log('verwaister Forced mode — Rücknahme', { ...d, ...(runOwner ? { owner: 'run' } : {}), id: entry.id, logged });
    const out = await sungrowForcedSafeOff({ transport, master, slave });
    const loggedDone = recordWatchdogRelease({ ...entry, state: 'done', result: out });
    log('zurückgenommen', { ...out, id: entry.id, logged: loggedDone });
  } finally {
    try { await transport.destroy(); } catch { /* best effort */ }
  }
}

const timer = setTimeout(() => { console.error('[sungrow-forced-watchdog] Gesamt-Timeout — Abbruch'); process.exit(0); }, HARD_TIMEOUT_MS);
timer.unref?.();
main().then(() => process.exit(0)).catch((e) => { console.error('[sungrow-forced-watchdog] Fehler:', e?.message || e); process.exit(0); });
