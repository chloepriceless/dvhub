// services/inverter/actuators/battery-core.js — der eine Kern aller Akku-Aktuatoren mit eigenem Regler: Deye HP3/LV,
// SolaX G4, Growatt SPH (Treibervertrag A) und Huawei SUN2000, SolarEdge StorEdge, KOSTAL PLENTICORE (Treibervertrag P,
// „prepare/apply“, bis 06.12.2026 ein eigener Kern in battery-loop.js).
//
// Der Kern bildet DVhubs Netz-Sollwert (gridSetpointW, + = Bezug) nach wie der Sungrow-EMS (sungrow.js): aus Netz-,
// Akku-, PV- und Lastmessung wird je Takt die Akku-Leistung bestimmt (derselbe Regler `decideEmsCommand`), der
// Hersteller-Treiber setzt sie mit den Registern seiner offiziellen Doku um. Ein Treiber, der keine Leistung, sondern
// nur Betriebsarten kennt (Growatt: Zeitfenster), bringt seine eigene Entscheidung mit (`driver.decide`).
//
// Grundsätze (gelten für jeden Treiber):
//   • Jeder Write geht über deps.submit (Schreibtor am Gerät `battery-<name>`, battery-actuator-host.js). Ohne submit
//     schreibt der Kern nichts. Es gibt genau einen Weg dorthin (sendWrite), für beide Treiberverträge.
//   • Besitz: DVhub übernimmt nur ein Gerät, an dem keine fremde Fernsteuerung aktiv ist (driver.probe bzw. prepare).
//     Der Besitz gilt ab dem ersten Write (wie sungrow.js: geht die Bestätigung verloren, kann der Befehl trotzdem
//     wirken) und steht vor diesem Write in deps.store — ist er nicht speicherbar, übernimmt DVhub nicht.
//   • Freigabe (release) = zurück in den Eigenverbrauch des Geräts: der Treiber schreibt seine Grundzustands-Literale
//     und stellt gesicherte Kundenwerte zurück (H-8: nur, was DVhub selbst geändert hat).
//   • Nach jedem Write liest der Treiber zurück (driver.verify bzw. Rücklesen jedes Writes). Weicht das Gerät ab, gilt
//     der Write nicht.
//   • Not-Halt: kein Befehl, kein Lebenszeichen. Die Freigabe im Not-Halt schreibt genau einmal Richtung Grundzustand
//     (action haltNeutralize); danach nichts mehr.
//   • Ein Sollwert, der nicht mehr aufgefrischt wird (targetMaxAgeMs), fällt in den Eigenverbrauch zurück.
//
// Ein Regelschritt (step) läuft für beide Verträge gleich: Sollwert prüfen (fehlt/abgelaufen/Entlade-Boden → Freigabe),
// planen (Messwerte, Grenzen, Entscheidung; „selbst regeln“ → Freigabe bzw. nichts), eintreten (ohne Besitz), im Besitz
// nachsehen und den Befehl schreiben, Fehler einordnen. Was die Verträge dabei unterscheidet, steht in den Funktionen
// planA/enterA/commandA/failA bzw. planP/enterP/recheckP/commandP/failP und releaseA/releaseP.
//
// Treibervertrag A (Deye, SolaX, Growatt):
//   readInfo/probe/enter/update/keepalive/exit/exitOwn/verify/restore/cleanup, optional decide/changeDue/noteAttempt/
//   persistCommand/verifyNeedsCommand/updateRefreshesWatchdog/keepaliveEveryMs/defaults (Optionen im Profil unter
//   controlWrite.gridSetpointW.batteryActuator). io.read(fc, address, count), io.write(point, { fc, address, words,
//   kind, action, readback }).
//
// Treibervertrag P (Huawei, SolarEdge, Kostal; Optionen im Profil unter controlWrite.gridSetpointW.batteryLoop):
//   name, defaults, selfNative (true: Befehl „selbst regeln“ ohne Konfig-Write möglich, Band nutzbar),
//   async prepare(ctx) → { ok } | { ok:false, blocked:true, error }   Vorbedingungen lesen, Steuerzustand herstellen
//   async apply(cmd, ctx, { prev, renew })  Befehl schreiben (nur Geändertes; renew = Herzschlag/Zeitfenster fällig)
//   async release(ctx, { reason, halt })    zurück in den Eigenverbrauch, eigene Konfig-Writes zurück (halt = Not-Halt)
//   async inspect(ctx, { cmd }) → 'ours' | 'neutral' | 'foreign'   optional: steht das Gerät noch in DVhubs Betrieb?
//                                           vor jeder Freigabe und im Besitz alle deviceRecheckMs gelesen
//   async cleanup(ctx, { state })           optional: nicht (mehr) DVhubs Betrieb — nur von DVhub gesetzte Hilfsregister
//                                           zurück, nie den Akku-Betrieb
//   async limits(ctx) → { maxChargeW, maxDischargeW }   optional; sonst Profilpunkte deviceMax*
//   Befehle (cmd.kind): self (Gerät regelt selbst) · idle (Akku steht) · charge (powerW, gridCharge) · discharge
//   (powerW, toGrid). ctx = { cfg, opts, name, now, read(address, count, fc), write({ point, address, words, value,
//   verify?, keepalive?, fc? }), saved, persist, claim, intend(key), configWritesLeft(budget), countConfigWrite, log }.
//   Jeder Write wird zurückgelesen; während der Freigabe tragen Writes `restore: true` (Torklasse autoRestore bzw. im
//   Not-Halt haltNeutralize). ctx.intend setzt einen Merker VOR dem Write und speichert ihn (sonst kein Write),
//   ctx.countConfigWrite zählt Konfig-Writes (Flash) je Tag — beides übersteht einen Neustart.
//
// deps (Vertrag aus services/inverter/battery-actuators.js, Host battery-actuator-host.js):
//   getCfg, read(fc, address, count, unitId?), write(...) (unbenutzt: jeder Write geht über submit),
//   submit({ point, value, source, fn, args, keepalive?, restore? }), pushLog(event, data, level?), now()
//   optional: telemetry(opts) → { gridImportW, batteryW (+ = Laden), pvW, loadW, socPct } aus den Messwerten des
//             Pollers (ohne: der Kern liest die Profil-Punkte selbst), isHalted() → Not-Halt aktiv,
//             store { load(), save(obj) } (Besitz und Sicherung über Neustarts; ohne store: statePath, eine Datei),
//             feedInBlocked(), chargeBlocked(), monoNow().
// submit bekommt den Schreibaufruf in der Form der Legacy-Modbus-Senke (services/gate/legacy.js):
//   fn 'mbWriteSingle' (FC 06) bzw. 'mbWriteMultiple' (FC 16), args [{ host, port, unitId, timeoutMs, address, value|values }].
//   keepalive: true markiert ein Lebenszeichen, restore: true die Rückstellung gesicherter Kundenwerte (Tor-Klasse).
//
// Gespeicherter Stand (deps.store, beim Host <DATA_DIR>/battery_actuator_<name>.json): Vertrag A { actuator, owns,
// saved, pendingRestore, cmd, lastKnownCmd, endpointKey, at }, Vertrag P { actuator, owns, saved, budget, at } — beide
// Formate unverändert seit den getrennten Kernen, damit DVhub nach einem Update seinen Besitz nicht vergisst.

import fs from 'node:fs';
import path from 'node:path';

import { s16 } from '../../../server-utils.js';
import { pickMonoNow } from '../../mono-clock.js';
import { notHaltActive } from '../../emergency-stop/policy.js';
import { readPointValue, awaitsSunspec } from '../point-read.js';
import { evaluateIdentify, identifyQuantity } from '../register-identify.js';
import { decideEmsCommand } from '../sungrow.js';

export const BATTERY_TARGETS = Object.freeze(['gridSetpointW', 'chargeCurrentA', 'minSocPct', 'maxDischargeW']);

// Quellen, deren positiver Sollwert nur die Last aus dem Netz holt, nie den Akku lädt (wie sungrow.js).
const NO_GRID_CHARGE_SOURCES = new Set(['eos_grid_hold']);

export const CORE_DEFAULTS = Object.freeze({
  bandW: 300,               // |Sollwert| bis hier: Eigenverbrauch des Geräts (DVhub-Puffer −40/−100 W)
  gain: 0.7,                // Dämpfung je Schritt (wie sungrow.js)
  minPowerW: 50,            // darunter Akku 0 W
  stepW: 100,               // Leistung erst ab dieser Änderung neu schreiben
  regulateEveryMs: 10000,   // Nachführen höchstens so oft
  powerMinIntervalMs: 10000, // dasselbe Leistungsregister höchstens so oft (Stopp/Richtungswechsel sofort)
  telemetryMaxAgeMs: 20000,
  targetMaxAgeMs: 120000,   // ohne Auffrischung des Sollwerts zurück in den Eigenverbrauch
  deviceRecheckMs: 60000,   // Gerätezustand spätestens so oft zurücklesen, auch ohne Write
  selfReleaseMs: 15 * 60 * 1000, // so lange Sollwert im Band, dann erst Freigabe (kein Eintritts-Flattern)
  reentryMaxPerHour: 6,     // fällt das Gerät öfter von selbst zurück: nicht mehr eintreten (Warnung)
  maxPowerW: null,
});

/** Regler-Einstellungen: Treiber-Standard < Profil controlWrite.gridSetpointW.batteryActuator. */
// Optionen, die negativ sein dürfen (Vorzeichen); alle übrigen Zahlen sind Zeiten, Leistungen oder Faktoren ≥ 0.
const SIGNED_OPTIONS = new Set(['batteryPowerSign']);

export function resolveActuatorOptions(cfg, driverDefaults = {}) {
  const o = cfg?.controlWrite?.gridSetpointW?.batteryActuator;
  const src = o && typeof o === 'object' ? o : {};
  const base = { ...CORE_DEFAULTS, ...driverDefaults };
  const out = {};
  for (const [k, d] of Object.entries(base)) {
    const v = src[k];
    const okNum = v !== null && v !== '' && v !== undefined && Number.isFinite(Number(v)) && (SIGNED_OPTIONS.has(k) || Number(v) >= 0);
    if (typeof d === 'number') out[k] = okNum ? Number(v) : d;
    else if (d === null) out[k] = Number(v) > 0 ? Number(v) : null;
    else out[k] = v !== undefined ? v : d;
  }
  out.gain = Math.min(1, Math.max(0.1, out.gain));
  return out;
}

// Grundwerte des Reglers für Treibervertrag P; die Treiber überschreiben, was ihr Gerät verlangt, das Profil
// (controlWrite.gridSetpointW.batteryLoop) überschreibt beides.
export const LOOP_DEFAULTS = Object.freeze({
  bandW: 300, // |Sollwert| bis hier: Gerät regelt selbst (nur Treiber mit selfNative)
  gain: 0.7, // Dämpfung je Schritt wie Sungrow
  minPowerW: 50,
  stepW: 100, // Leistung erst ab dieser Änderung neu schreiben
  regulateEveryMs: 10000,
  renewEveryMs: 30000, // Herzschlag/Zeitfenster des Herstellers erneuern
  targetMaxAgeMs: 120000, // ohne Auffrischung des Sollwerts zurück an das Gerät
  limitsEveryMs: 300000, // Lade-/Entladegrenzen des Geräts neu lesen
  identifyEveryMs: 600000, // Gerätekennung vor dem Eintritt und danach so oft
  deviceRecheckMs: 60000, // im Besitz so oft prüfen, ob das Gerät noch in DVhubs Betrieb steht
  maxPowerW: null, // zusätzliche Obergrenze (W)
});

const LOOP_NUM_KEYS = Object.keys(LOOP_DEFAULTS);

/** Wirksame Regler-Einstellungen (Vertrag P): Grundwerte ← Treiber ← Profil (nur endliche Zahlen ≥ 0). */
export function resolveLoopOptions(conf, driverDefaults = {}) {
  const out = { ...LOOP_DEFAULTS, ...driverDefaults };
  const o = conf?.batteryLoop && typeof conf.batteryLoop === 'object' ? conf.batteryLoop : {};
  for (const k of Object.keys(o)) {
    if (k.startsWith('_')) continue;
    const v = Number(o[k]);
    if (LOOP_NUM_KEYS.includes(k) || Object.hasOwn(driverDefaults, k)) {
      if (o[k] === null) out[k] = null;
      else if (Number.isFinite(v) && v >= 0) out[k] = v;
    }
  }
  out.gain = Math.min(1, Math.max(0.1, Number(out.gain) || LOOP_DEFAULTS.gain));
  out.regulateEveryMs = Math.max(1000, Number(out.regulateEveryMs) || LOOP_DEFAULTS.regulateEveryMs);
  return out;
}

/** Endpunkt des Wechselrichters aus der wirksamen Config (wie schedule-eval/sungrow.js). */
export function endpointOf(cfg) {
  const v = cfg?.victron || {};
  return { host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs };
}

const fin = (v) => v != null && v !== '' && Number.isFinite(Number(v));

function codedError(code, message, extra = {}) {
  const e = new Error(message || code);
  e.code = code;
  Object.assign(e, extra);
  return e;
}

/** Blockiert-Fehler (Not-Halt, Tor, Lese-Modus): nichts gesendet. */
export function isBlockedError(e) {
  const c = e?.code;
  return c === 'gate_blocked' || c === 'emergency_stop_active' || c === 'DVHUB_READ_ONLY' || e?.name === 'ReadOnlyViolation'
    || /Lese-Modus|blocked_nothalt|blocked_gate/.test(String(e?.message || ''));
}

/** Treibervertrag P (prepare/apply/release)? Sonst Vertrag A (probe/enter/update/exit/verify). */
export function isPrepareApplyDriver(driver) {
  return typeof driver?.prepare === 'function' && typeof driver?.apply === 'function' && typeof driver?.release === 'function';
}

/** Gespeicherter Stand in einer Datei (deps.statePath, ohne Host-Store): atomar über eine .tmp-Datei. */
function fileStore(statePath) {
  return {
    load: () => JSON.parse(fs.readFileSync(statePath, 'utf8')),
    save: (data) => {
      fs.mkdirSync(path.dirname(statePath), { recursive: true });
      const tmp = `${statePath}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(data));
      fs.renameSync(tmp, statePath);
    },
  };
}

/**
 * Baut einen Akku-Aktuator aus Kern + Hersteller-Treiber (Vertrag A oder P, siehe Kopf).
 * @param {{ name?: string, deps: object, driver: object }} p  name: emulate-Name (Vertrag P: driver.name)
 */
export function createBatteryActuator({ name: givenName, deps = {}, driver }) {
  const pa = isPrepareApplyDriver(driver);
  const name = givenName ?? driver?.name;
  if (pa && (typeof deps?.getCfg !== 'function' || typeof deps.read !== 'function' || typeof deps.submit !== 'function')) {
    throw new Error(`${driver?.name}: deps getCfg/read/submit fehlen`);
  }
  const getCfg = typeof deps.getCfg === 'function' ? deps.getCfg : () => ({});
  const pushLog = typeof deps.pushLog === 'function' ? deps.pushLog : () => {};
  const now = typeof deps.now === 'function' ? deps.now : Date.now;
  // Abstände monoton (Systemzeit-Sprung verkürzt/verlängert nichts); Wanduhr nur für Tageszähler und Status.
  const monoNow = pa ? (typeof deps.monoNow === 'function' ? deps.monoNow : now) : pickMonoNow(deps.monoNow, deps.now);
  const halted = pa
    ? () => (typeof deps.isHalted === 'function' ? deps.isHalted() === true : notHaltActive() === true)
    : () => { try { return deps.isHalted?.() === true; } catch { return true; } };

  const st = {
    owns: false,
    target: null,          // { setpointW, source, at, monoAt, noGridCharge, releaseForFloor, dischargeLoadOnly, noCharge, opts? }
    caps: { maxDischargeW: null, minSocPct: null },
    cmd: null,             // zuletzt bestätigter Befehl des Treibers
    lastKnownCmd: null,    // letzter bestätigter Befehl, bleibt während eines unbestätigten Wechsels (persistCommand)
    cmdMonoAt: null,
    info: null,            // Ergebnis von driver.probe (Kennung, Nennleistung)
    saved: pa ? {} : null, // gesicherte Kundenwerte (Treiber-Format; Vertrag P: Objekt, vom Treiber über ctx.saved gefüllt)
    pendingRestore: null,  // nach Not-Halt-Freigabe noch zurückzustellende Kundenwerte (Vertrag A)
    lastStepMono: null,
    lastVerifyMono: null,
    lastKeepaliveMono: null,
    releasedMonoAt: null,
    bandSinceMono: null,
    reentries: [],
    blocked: null,
    error: null,
    lastDecision: null,
    writes: { day: null, counts: {} },
    writeCount: 0,         // Writes und Rücklesungen insgesamt (Status Vertrag P)
    readbacks: 0,
    seq: 0,
    // Vertrag P:
    budget: { day: null, n: 0 }, // Konfig-Writes je Tag (Treiber zählt über ctx.countConfigWrite)
    lastRegulateAt: -Infinity,   // monoton
    lastRenewAt: -Infinity,
    limits: null,
    limitsAt: -Infinity,
    identified: null,
    identifiedAt: -Infinity,
    checkedAt: -Infinity,        // letzte Prüfung „noch DVhubs Betrieb?“ im Besitz (monoton)
    haltDone: false,
    blockedReason: null,
    telemetry: null,
    updatedAt: null,
  };

  // --- Protokoll ---------------------------------------------------------------------------------------------------
  // Vertrag A meldet `battery_actuator_<Ereignis>` mit { actuator }, Vertrag P `battery_<name>_<Ereignis>` (Bestandsnamen).
  const logPrefix = `battery_${String(name).replace(/-/g, '_')}`;
  const noteP = (event, data, level) => pushLog(`${logPrefix}_${event}`, data, level);

  // --- Besitz und Sicherung über Neustarts (deps.store des Hosts: <DATA_DIR>/battery_actuator_<name>.json) ----------
  const statePath = deps.statePath || null;
  const store = deps.store && typeof deps.store.load === 'function' && typeof deps.store.save === 'function'
    ? deps.store : (statePath ? fileStore(statePath) : null);
  if (store) {
    try {
      const m = store.load();
      if (m && m.actuator === name) {
        st.owns = m.owns === true;
        if (pa) {
          st.saved = m.saved && typeof m.saved === 'object' ? m.saved : {};
          if (m.budget && typeof m.budget === 'object') st.budget = { day: m.budget.day ?? null, n: Number(m.budget.n) || 0 };
        } else {
          // Letzter Befehl: nach einem Neustart weiß der Treiber so, welchen Betrieb DVhub gesetzt hat (Growatt: welche
          // Liste, welche Werte) — sonst hielte er DVhubs eigenes Fenster für „zurückgefallen“.
          st.cmd = st.owns && m.cmd && typeof m.cmd === 'object' ? m.cmd : null;
          st.lastKnownCmd = st.owns && m.lastKnownCmd && typeof m.lastKnownCmd === 'object' ? m.lastKnownCmd : st.cmd;
          st.saved = m.saved ?? null;
          st.pendingRestore = m.pendingRestore ?? null;
          st.endpointKey = m.endpointKey ?? null;
          if (st.owns || st.pendingRestore) pushLog('battery_actuator_resume', { actuator: name, owns: st.owns, pendingRestore: !!st.pendingRestore });
        }
      }
    } catch (e) {
      // Vertrag P: keine (lesbare) Datei = nichts im Besitz, ohne Meldung (wie bisher).
      if (!pa) pushLog('battery_actuator_store_unreadable', { actuator: name, error: e?.message || String(e) }, 'warn');
    }
  }
  if (pa && st.owns) noteP('owned_after_restart', { saved: Object.keys(st.saved) }, 'warn');

  // Treiber ohne Watchdog: ein Schreibversuch zählt schon vor dem Write als „vielleicht geschrieben“ (übersteht Abbruch/Neustart).
  function noteAttempt(known, decision) {
    if (driver.persistCommand !== true || typeof driver.noteAttempt !== 'function') return known;
    try { return driver.noteAttempt(known, decision) ?? known; } catch { return known; }
  }
  // false = nicht gespeichert (dann übernimmt DVhub nicht: ohne Sicherung kein Rückweg nach einem Neustart).
  function persist() {
    if (!store) return true;
    try {
      store.save(pa
        ? { actuator: name, owns: st.owns, saved: st.saved, budget: st.budget, at: now() }
        : { actuator: name, owns: st.owns, saved: st.saved, pendingRestore: st.pendingRestore, cmd: st.owns && driver.persistCommand === true ? st.cmd : null, lastKnownCmd: st.owns && driver.persistCommand === true ? st.lastKnownCmd : null, endpointKey: endpointKey(), at: now() });
      return true;
    } catch (e) {
      if (pa) noteP('state_write_error', { error: e.message }, 'error');
      else pushLog('battery_actuator_persist_error', { actuator: name, error: e?.message || String(e) }, 'warn');
      return false;
    }
  }
  const endpointKey = () => { const e = endpointOf(getCfg()); return `${e.host ?? ''}:${e.port ?? ''}:${e.unitId ?? ''}`; };

  // --- Lesen/Schreiben für den Treiber ----------------------------------------------------------------------------
  const dayKey = () => {
    const d = new Date(now());
    return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
  };
  function countWrite(point) {
    const day = dayKey();
    if (st.writes.day !== day) st.writes = { day, counts: {} };
    st.writes.counts[point] = (st.writes.counts[point] || 0) + 1;
    st.writeCount += 1;
  }
  async function readWords(fc, address, count, incomplete) {
    if (typeof deps.read !== 'function') throw new Error('battery_actuator_no_read');
    const regs = await deps.read(fc, address, count, endpointOf(getCfg()).unitId);
    if (!Array.isArray(regs) || regs.length < count) throw incomplete();
    return regs.map((x) => Number(x) & 0xffff);
  }
  /**
   * Der eine Schreibweg beider Verträge: ein Write über das Tor (deps.submit). words: Registerwörter (fc 6: genau eins).
   * Rücklesen und Einordnen machen die Aufrufer (io.write, ctx.write).
   */
  async function sendWrite(point, { fc, address, words, value, kind, action, source }) {
    if (typeof deps.submit !== 'function') {
      const e = new Error('battery_actuator_no_gate');
      e.code = 'gate_blocked';
      throw e;
    }
    const ws = words.map((x) => Number(x) & 0xffff);
    const ep = endpointOf(getCfg());
    const fn = fc === 6 ? 'mbWriteSingle' : 'mbWriteMultiple';
    if (fc === 6 && ws.length !== 1) throw new Error('fc6 schreibt genau ein Register');
    const args = fc === 6 ? { ...ep, address, value: ws[0] } : { ...ep, address, values: ws };
    st.seq += 1;
    const res = await deps.submit({
      point, value: value ?? ws[0], source: source || name, fn, args: [args], kind, action, seq: st.seq,
      keepalive: action === 'keepalive', restore: action === 'autoRestore',
    });
    if (res && typeof res === 'object' && typeof res.outcome === 'string' && res.outcome.startsWith('blocked')) {
      const e = new Error(`gate ${res.outcome}`);
      e.code = 'gate_blocked';
      throw e;
    }
    countWrite(point);
    return res;
  }
  const io = {
    name,
    now,
    monoNow,
    cfg: () => getCfg(),
    async read(fc, address, count = 1) {
      return readWords(fc, address, count, () => new Error(`Register ${address}: unvollständige Antwort`));
    },
    /**
     * Ein Write über das Tor. words: Registerwörter (ein Wort → bei fc 6 Write Single).
     * @param {string} point  Torpunkt (Name im Schreibtor, je Register-Gruppe)
     * @param {{ fc?: 6|16, address: number, words: number[], value?: number, kind?: string, action?: string, source?: string }} w
     */
    async write(point, { fc = 16, address, words, value, kind = 'write', action = 'command', source, readback }) {
      const res = await sendWrite(point, { fc, address, words, value, kind, action, source });
      const ws = words.map((x) => Number(x) & 0xffff);
      // Rücknahme-Writes (neutralize/restore) zurücklesen (Regel 5): enter/update prüft driver.verify, die Rücknahme
      // sonst niemand — ein Gerät, das den Write annimmt, aber nicht übernimmt, würde als „frei“ gemeldet. Ein Treiber
      // schaltet es je Write ab (readback: false), wenn das Register nicht lesbar ist, und prüft dann selbst.
      const check = readback ?? (kind === 'neutralize' || kind === 'restore');
      if (check) {
        const back = await io.read(3, address, ws.length);
        if (!ws.every((w, i) => (Number(back[i]) & 0xffff) === w)) {
          const e = new Error(`${name}: ${point} @${address} geschrieben ${JSON.stringify(ws)}, gelesen ${JSON.stringify(back.slice(0, ws.length))}`);
          e.code = 'readback_mismatch';
          throw e;
        }
      }
      return res;
    },
    log: (event, data, level) => pushLog(event, { actuator: name, ...data }, level),
    lastCommand: () => st.cmd,
    lastKnownCommand: () => (st.owns ? st.lastKnownCmd : null),
    // Übersteht die Sicherung einen Neustart? (Host mit Datei; ein reiner Speicher-Store meldet persistent: false.)
    persistent: store != null && store.persistent !== false,
  };

  // --- Vertrag P: Lesen/Schreiben, Konfig-Budget, Merker ------------------------------------------------------------
  let restoring = false; // Freigabe läuft: Writes sind Rückstellungen (restore), im Not-Halt die eine Rücknahme
  const readRegs = (address, count, fc = 3) => readWords(fc, address, count,
    () => codedError('read_error', `Lesen @${address}: unvollständige Antwort`));

  /**
   * Ein Register (oder ein 32-bit-Paar) über das Tor schreiben und zurücklesen.
   * spec: { point, address, words, value, verify?(regs) → bool, keepalive? }
   * Im Not-Halt nur während der Freigabe (die eine Rücknahme). Ungültige Config (writeSafety) sperrt jeden Regel-Write.
   */
  async function writeReg(spec) {
    const { point, address, words, keepalive = false } = spec;
    if (halted() && !restoring) throw codedError('emergency_stop_active', 'emergency_stop_active');
    const cfg = getCfg();
    if (cfg?.writeSafety?.ok === false && !restoring) {
      throw codedError('config_unsafe', `config_unsafe_${cfg.writeSafety.reason || 'config_invalid'}`);
    }
    if (!Array.isArray(words) || words.length < 1 || words.length > 2) throw new Error(`${point}: ungültige Wortzahl`);
    const fc = words.length === 1 && spec.fc !== 16 ? 6 : 16;
    const value = fin(spec.value) ? Number(spec.value) : words[0];
    try {
      await sendWrite(point, {
        fc, address, words, value, kind: restoring ? 'restore' : (keepalive ? 'keepalive' : 'write'),
        action: restoring ? 'autoRestore' : (keepalive ? 'keepalive' : 'command'),
      });
    } catch (e) {
      if (e && typeof e === 'object') { e.batteryPoint ??= point; e.batteryAddress ??= address; e.batteryValue ??= value; }
      throw e;
    }
    // Rücklesen (jeder Write): dieselbe Adresse, dieselbe Wortzahl.
    const back = await readRegs(address, words.length);
    st.readbacks += 1;
    const ok = typeof spec.verify === 'function' ? spec.verify(back) : back.every((w, i) => w === (words[i] & 0xffff));
    if (!ok) {
      throw codedError('readback_mismatch', `${point} @${address}: geschrieben ${JSON.stringify(words)}, gelesen ${JSON.stringify(back)}`,
        { batteryPoint: point, batteryAddress: address, written: words, readback: back });
    }
    return back;
  }

  // Konfig-Writes (Flash) je Tag zählen; über dem Budget lehnt der Treiber den Eintritt ab.
  function configWritesLeft(budget) {
    const day = dayKey();
    if (st.budget.day !== day) st.budget = { day, n: 0 };
    return Math.max(0, Number(budget) - st.budget.n);
  }
  function countConfigWrite() {
    const day = dayKey();
    if (st.budget.day !== day) st.budget = { day, n: 0 };
    st.budget.n += 1;
    persist();
  }

  function ctxOf(cfg, opts) {
    return {
      cfg, opts, name, now, read: readRegs, write: writeReg, saved: st.saved, persist, configWritesLeft, countConfigWrite,
      // Absicht vor dem Write festhalten (der Write kann wirken, auch wenn Antwort oder Rücklesen verloren gehen):
      // Merker setzen und speichern, sonst kein Write.
      intend: (key) => {
        st.saved[key] = true;
        if (!persist()) throw codedError('store_failed', `${name}_store_failed: Sicherung nicht speicherbar — kein Write`);
      },
      log: noteP,
      // Besitz vor dem ersten Write festhalten; nicht speicherbar → keine Übernahme.
      claim: () => {
        if (st.owns) return;
        st.owns = true;
        if (!persist()) {
          st.owns = false;
          throw codedError('store_failed', `${name}_store_failed: Sicherung nicht speicherbar — keine Übernahme`);
        }
      },
    };
  }

  // Vertrag P ist nur aktiv, solange das Profil ihn als Netz-Sollwert-Aktuator führt.
  function loopConf() {
    const c = getCfg()?.controlWrite?.gridSetpointW;
    return c?.enabled === true && c.emulate === name ? c : null;
  }
  const optionsOf = (cfg) => (pa
    ? resolveLoopOptions(loopConf() || cfg?.controlWrite?.gridSetpointW, driver.defaults)
    : resolveActuatorOptions(cfg, driver.defaults));

  // --- Messwerte ------------------------------------------------------------------------------------------------
  async function readProfileTelemetry(cfg) {
    const read = (c) => io.read(c.fc ?? 3, c.address, c.quantity ?? 1);
    const pts = cfg?.points || {};
    const val = async (key) => {
      const c = pts[key];
      if (!c || c.enabled !== true || c.address == null && !Array.isArray(c.combine)) return null;
      try { const v = await readPointValue(c, read); return fin(v) ? Number(v) : null; } catch { return null; }
    };
    let gridImportW = null;
    const m = cfg?.meter;
    try {
      if (m && String(m.layout || '').toLowerCase() === 'point') {
        const v = await readPointValue(m, read);
        gridImportW = fin(v) ? Number(v) : null;
      } else if (m && m.address != null) {
        const q = Number(m.quantity) > 0 ? Math.floor(Number(m.quantity)) : 1;
        const regs = await io.read(m.fc ?? 3, m.address, q);
        const k = Number(m.scale ?? 1) * (m.sign != null && Number(m.sign) < 0 ? -1 : 1);
        gridImportW = Math.round(regs.slice(0, Math.min(3, q)).reduce((a, r) => a + s16(r), 0) * k);
      }
    } catch { gridImportW = null; }
    const socPct = await val('soc');
    const batteryW = await val('batteryPowerW');
    const pvW = await val('pvPowerW');
    let loadW = await val('selfConsumptionW');
    if (loadW == null && fin(pvW) && fin(gridImportW) && fin(batteryW)) loadW = Math.max(0, pvW + gridImportW - batteryW);
    return { gridImportW, batteryW, pvW, loadW, socPct };
  }
  async function telemetry(cfg) {
    if (typeof deps.telemetry === 'function') {
      try {
        const t = await deps.telemetry({ telemetryMaxAgeMs: resolveActuatorOptions(cfg, driver.defaults).telemetryMaxAgeMs });
        if (t && typeof t === 'object') {
          const n = (x) => (fin(x) ? Number(x) : null);
          const out = { gridImportW: n(t.gridImportW), batteryW: n(t.batteryW), pvW: n(t.pvW), loadW: n(t.loadW), socPct: n(t.socPct) };
          if (out.loadW == null && out.pvW != null && out.gridImportW != null && out.batteryW != null) out.loadW = Math.max(0, out.pvW + out.gridImportW - out.batteryW);
          return out;
        }
      } catch { /* fällt auf das Profil zurück */ }
      return { gridImportW: null, batteryW: null, pvW: null, loadW: null, socPct: null };
    }
    return readProfileTelemetry(cfg);
  }

  // Vertrag P: Messwerte am Gerät (Profil-Lesepunkte, DVhub-Vorzeichen: Netz + = Bezug, Akku + = Laden). Ein Lesefehler
  // fällt nicht auf leere Werte zurück, sondern geht an den Regelschritt (Gerät regelt dann selbst).
  async function readPointP(pconf) {
    if (!pconf || pconf.enabled === false || awaitsSunspec(pconf)) return null;
    if (pconf.derive) return null;
    return readPointValue(pconf, (c) => deps.read(Number(c.fc ?? 3), c.address, c.quantity, c.unitId));
  }
  async function telemetryP(cfg, opts) {
    if (typeof deps.telemetry === 'function') {
      const t = deps.telemetry(opts) || {};
      const v = (x) => (fin(x) ? Number(x) : null);
      const gridW = v(t.gridImportW);
      const batteryW = v(t.batteryW);
      const pvW = v(t.pvW);
      const loadW = v(t.loadW) ?? (gridW != null && batteryW != null && pvW != null ? pvW + gridW - batteryW : null);
      st.telemetry = { gridW, batteryW, pvW, loadW, socPct: v(t.socPct), at: now(), source: 'poller' };
      return st.telemetry;
    }
    const gridW = await readPointP(cfg.meter);
    const batteryW = await readPointP(cfg.points?.batteryPowerW);
    const pvW = await readPointP(cfg.points?.pvPowerW);
    let socPct;
    try { socPct = await readPointP(cfg.points?.soc); } catch { socPct = null; }
    const loadW = fin(gridW) && fin(batteryW) && fin(pvW) ? Number(pvW) + Number(gridW) - Number(batteryW) : null;
    st.telemetry = { gridW, batteryW, pvW, loadW, socPct, at: now(), source: 'device' };
    return st.telemetry;
  }

  // --- Grenzen ----------------------------------------------------------------------------------------------------
  function limits(cfg, opts) {
    const opt = cfg?.optimizer || {};
    const rated = Number(st.info?.ratedW) > 0 ? Number(st.info.ratedW) : null;
    const gridLimitW = Number(cfg?.gridConnection?.limitKw) > 0 ? Number(cfg.gridConnection.limitKw) * 1000 : null;
    const pick = (...xs) => { const c = xs.filter((x) => Number(x) > 0).map(Number); return c.length ? Math.min(...c) : null; };
    const capDis = st.caps.maxDischargeW;
    return {
      maxChargeW: pick(opt.maxChargeW, opts.maxPowerW, rated, gridLimitW),
      // Eine ausdrückliche Entladegrenze 0 (maxDischargeW-Sollwert) sperrt das Entladen ganz.
      maxDischargeW: capDis === 0 ? 0 : pick(opt.maxDischargeW, opts.maxPowerW, rated, capDis),
      floorSocPct: Math.max(fin(opt.hardFloorSocPct) ? Number(opt.hardFloorSocPct) : 5, fin(st.caps.minSocPct) ? Number(st.caps.minSocPct) : 0),
      gridLimitW,
    };
  }

  // Vertrag P: Gerätegrenze (driver.limits oder Profilpunkte deviceMax*), gedeckelt durch die Profil-Obergrenze und
  // die Akku-Grenzen der Anlage (optimizer.maxCharge/DischargeW); alle limitsEveryMs neu gelesen.
  async function ensureLimitsP(cfg, opts, ctx) {
    if (st.limits && monoNow() - st.limitsAt < opts.limitsEveryMs) return st.limits;
    let l;
    if (typeof driver.limits === 'function') l = await driver.limits(ctx);
    else {
      l = {
        maxChargeW: await readPointP(cfg.points?.deviceMaxChargeW),
        maxDischargeW: await readPointP(cfg.points?.deviceMaxDischargeW),
      };
    }
    // Ohne Gerätegrenze gilt die kleinste bekannte Grenze.
    const cap = (v, cfgW) => {
      const c = [v, opts.maxPowerW, cfgW].filter((x) => fin(x) && Number(x) > 0).map(Number);
      return c.length ? Math.min(...c) : null;
    };
    st.limits = {
      maxChargeW: cap(l?.maxChargeW, cfg?.optimizer?.maxChargeW),
      maxDischargeW: cap(l?.maxDischargeW, cfg?.optimizer?.maxDischargeW),
    };
    st.limitsAt = monoNow();
    return st.limits;
  }

  // Vertrag P: Gerätekennung (identify im Profil, requiredForWrites) vor dem Eintritt und danach alle identifyEveryMs.
  async function ensureIdentifiedP(cfg, opts) {
    const idc = cfg?.identify;
    if (!idc || idc.requiredForWrites !== true || idc.kind !== 'register') return { ok: true };
    if (st.identified === true && monoNow() - st.identifiedAt < opts.identifyEveryMs) return { ok: true };
    const regs = await readRegs(Number(idc.address), identifyQuantity(idc), Number(idc.fc ?? 3));
    const r = evaluateIdentify(idc, regs);
    st.identified = r.supported === true;
    st.identifiedAt = monoNow();
    if (!st.identified) return { ok: false, blocked: true, error: `device_not_identified (${r.idText ?? r.idRaw ?? '?'})` };
    return { ok: true };
  }

  /** Standard-Entscheidung (Regler wie Sungrow-EMS): Akku-Leistung, + = Laden. */
  function regulate({ setpointW, tel, lim, opts, target }) {
    if (lim.maxDischargeW === 0 && lim.maxChargeW == null) return { kind: 'self', reason: 'power_limit_unknown' };
    const s = lim.gridLimitW != null && setpointW > lim.gridLimitW ? lim.gridLimitW : setpointW;
    const d = decideEmsCommand({
      setpointW: s, ...tel,
      maxChargeW: lim.maxChargeW, maxDischargeW: lim.maxDischargeW === 0 ? 1 : lim.maxDischargeW,
      bandW: 0, gain: opts.gain, minPowerW: opts.minPowerW, forced: true,
      noGridCharge: target.noGridCharge, socPct: tel.socPct, floorSocPct: lim.floorSocPct,
      dischargeLoadOnly: target.dischargeLoadOnly, noCharge: target.noCharge,
    });
    if (d.mode === 'self') return { kind: 'self', reason: d.reason };
    let batteryW = d.command === 'charge' ? d.powerW : (d.command === 'discharge' ? -d.powerW : 0);
    if (lim.maxDischargeW === 0 && batteryW < 0) batteryW = 0;
    return { kind: 'power', batteryW, reason: d.reason };
  }

  function emptyTel(tel) { return !fin(tel.gridImportW) || !fin(tel.batteryW); }

  // Vertrag P: Entscheidung des Reglers → Befehl an den Treiber.
  function cmdFromDecision(d, s, topts) {
    if (d.mode === 'self') return { kind: 'self', reason: d.reason };
    if (d.command === 'stop') return { kind: 'idle', powerW: 0, reason: d.reason };
    if (d.command === 'charge') return { kind: 'charge', powerW: d.powerW, gridCharge: s > 0 && topts.noGridCharge !== true, reason: d.reason };
    return { kind: 'discharge', powerW: d.powerW, toGrid: s < 0 && topts.dischargeLoadOnly !== true, reason: d.reason };
  }
  function sameCmd(a, b, stepW) {
    if (!a || !b || a.kind !== b.kind) return false;
    if (a.kind === 'charge' && a.gridCharge !== b.gridCharge) return false;
    if (a.kind === 'discharge' && a.toGrid !== b.toGrid) return false;
    return Math.abs((Number(a.powerW) || 0) - (Number(b.powerW) || 0)) < Math.max(1, Number(stepW) || 0);
  }
  function setError(e) {
    st.error = e ? (e.message || String(e)) : null;
    st.updatedAt = now();
  }

  // --- Ablauf -----------------------------------------------------------------------------------------------------
  // Serielle Ausführung: tick, applySetpoint und release greifen nie gleichzeitig aufs Gerät.
  let chain = Promise.resolve();
  const serial = (fn) => {
    const p = chain.then(fn, fn);
    chain = p.catch(() => {});
    return p;
  };

  // Gesperrt (Not-Halt, Schreibtor): nichts gesendet; schedule-eval gibt den Sollwert frei (revoke).
  function blockedResult(error) { st.blocked = error; return { ok: false, blocked: true, error }; }
  // Das Gerät lässt DVhub (noch) nicht übernehmen (fremde Steuerung, Kundenfenster, falsches Gerät …): nichts gesendet,
  // der Aktuator hat es selbst gemeldet (einmal je Grund). deferred: der Sollwert bleibt, kein control_write_error je
  // Auswertung (wie der Rahmen, battery-actuators.js).
  function refusedResult(error) { st.blocked = error; return { ok: false, deferred: true, refused: true, error }; }

  // --- Freigabe ---------------------------------------------------------------------------------------------------
  /** Zurück in den Eigenverbrauch des Geräts (nur DVhubs Eigenes, H-8). o (Vertrag P): { halt, keepTarget, skipInspect }. */
  function doRelease(reason, o) {
    return pa ? releaseP(reason, o) : releaseA(reason);
  }

  async function releaseA(reason) {
    const haltNow = halted() || reason === 'emergency_stop';
    if (!haltNow) st.haltReleaseTried = false;
    else if (st.haltReleaseTried) return { ok: false, error: st.error || 'halt_release_failed' }; // je Not-Halt einmal
    if (!st.owns) {
      st.target = null;
      if (!haltNow && st.pendingRestore) return finishRestore();
      return { ok: true, idle: true };
    }
    // Vor jeder Rücknahme das Gerät neu lesen (wie der Rahmen, Codex f375e314): nur DVhubs eigener Betrieb wird
    // zurückgenommen. Hat eine andere Steuerung übernommen, endet der Besitz ohne Write (auch im Not-Halt); ist das
    // Gerät selbst zurückgefallen (Watchdog, Neustart, App), räumt driver.cleanup höchstens Werte auf, die noch genau
    // so stehen, wie DVhub sie geschrieben hat (im Not-Halt erst danach). Ist das Gerät nicht lesbar, nimmt DVhub seine
    // Vorgabe trotzdem zurück (Literale Richtung Grundzustand).
    // Braucht der Treiber den letzten Befehl zum Einordnen (Growatt: welche Liste) und ist er unbekannt (Bestätigung
    // verloren), nimmt exit alles zurück, was DVhub gesetzt haben kann.
    if (typeof driver.verify === 'function' && !(st.cmd == null && driver.verifyNeedsCommand === true)) {
      let v;
      try { v = await driver.verify(io, st.cmd, { info: st.info, opts: resolveActuatorOptions(getCfg(), driver.defaults) }); } catch { v = null; }
      if (v?.state === 'foreign' && v.releaseOwn === true && typeof driver.exitOwn === 'function') {
        // Eine andere Steuerung ist dazugekommen, DVhubs eigener Betrieb läuft noch (Treiber ohne Watchdog): nur
        // DVhubs Eigenes abschalten, dann zurückstellen, was noch genau DVhubs Werte trägt — die Einstellungen der
        // anderen Steuerung bleiben (H-8).
        io.log('battery_actuator_release_conflict', { reason, text: `${v.text || ''} DVhub nimmt nur seinen eigenen Betrieb zurück.`.trim() }, 'warn');
        try { await driver.exitOwn(io, { halt: haltNow, cmd: st.cmd }); } catch (e) {
          st.error = e?.message || String(e);
          if (!haltNow) return { ok: false, error: st.error, ...(isBlockedError(e) ? { blocked: true } : {}) };
        }
        const cleanup = st.saved && typeof driver.cleanup === 'function' ? { cleanup: true, saved: st.saved, cmd: st.cmd } : null;
        st.owns = false; st.cmd = null; st.target = null; st.bandSinceMono = null; st.releasedMonoAt = monoNow();
        st.saved = null;
        st.pendingRestore = cleanup;
        persist();
        if (cleanup && !haltNow) return finishRestore();
        return { ok: true, released: true };
      }
      if ((v?.state === 'foreign' && v.releaseOwn !== true) || v?.state === 'idle') {
        io.log(v.state === 'foreign' ? 'battery_actuator_release_foreign' : 'battery_actuator_release_idle', {
          reason, text: `${v.text || ''} ${v.state === 'foreign' ? 'DVhub schreibt nichts zurück.' : 'Keine Rücknahme des Betriebs nötig.'}`.trim(),
        }, 'warn');
        const cleanup = v.state === 'idle' && st.saved && typeof driver.cleanup === 'function'
          ? { cleanup: true, saved: st.saved, cmd: st.cmd } : null;
        st.owns = false; st.cmd = null; st.target = null; st.bandSinceMono = null; st.releasedMonoAt = monoNow();
        st.saved = null;
        if (cleanup && haltNow) st.pendingRestore = cleanup;
        persist();
        if (cleanup && !haltNow) {
          st.pendingRestore = cleanup;
          return finishRestore();
        }
        return { ok: true, released: true, wrote: false };
      }
    }
    try {
      const r = await driver.exit(io, { halt: haltNow, saved: st.saved, info: st.info, reason });
      st.owns = false;
      st.cmd = null;
      st.target = null;
      st.bandSinceMono = null;
      st.releasedMonoAt = monoNow();
      // Im Not-Halt nur die Literale; gesicherte Kundenwerte (autoRestore) erst danach.
      if (haltNow && r?.pendingRestore) st.pendingRestore = r.pendingRestore;
      st.saved = null;
      persist();
      io.log('battery_actuator_released', { reason, halt: haltNow, pendingRestore: !!st.pendingRestore });
      return { ok: true, released: true };
    } catch (e) {
      st.error = e?.message || String(e);
      io.log('battery_actuator_release_error', { reason, error: st.error }, 'error');
      // Freigabe gescheitert: Besitz bleibt, der nächste Takt versucht es neu. Im Not-Halt kein zweiter Versuch („als
      // ob die Kiste aus ist“: der Host taktet nicht, step() ist gesperrt) — aber der Besitz bleibt gespeichert, damit
      // DVhub nach dem Aufheben (oder einem Neustart) seinen Betrieb zurücknimmt. Ohne Watchdog (Growatt) bliebe das
      // Gerät sonst dauerhaft in DVhubs Betrieb (Prüfung akku-sammel P1).
      if (haltNow) { st.target = null; st.releasedMonoAt = monoNow(); st.haltReleaseTried = true; persist(); }
      return { ok: false, error: st.error, ...(isBlockedError(e) ? { blocked: true } : {}) };
    }
  }

  async function finishRestore() {
    if (!st.pendingRestore || halted()) return { ok: true, idle: true };
    try {
      const pr = st.pendingRestore;
      if (pr && pr.cleanup === true) await driver.cleanup?.(io, pr.saved, pr.cmd);
      else await driver.restore?.(io, pr);
      io.log('battery_actuator_restored', {});
      st.pendingRestore = null;
      st.saved = null;
      persist();
      return { ok: true, restored: true };
    } catch (e) {
      st.error = e?.message || String(e);
      return { ok: false, error: st.error };
    }
  }

  // Vertrag P: steht das Gerät noch in DVhubs Betrieb? driver.inspect → 'ours' | 'neutral' (selbst zurückgefallen) |
  // 'foreign' (App/anderes EMS hat übernommen). Ohne inspect gilt 'ours'.
  async function inspectP(ctx) {
    return typeof driver.inspect === 'function' ? driver.inspect(ctx, { cmd: st.cmd }) : 'ours';
  }
  // Vertrag P: Besitz endet ohne Rückstell-Write des Akku-Betriebs. Bei 'neutral' und 'foreign' räumt der Treiber nur
  // Register auf, die DVhub selbst gesetzt hat (H-8), nie den Akku-Betrieb. Scheitert das Aufräumen, bleibt der Besitz
  // samt Sicherung (nächster Versuch).
  async function dropOwnershipP(ctx, cls, reason) {
    ctx.log('device_left', { reason, state: cls }, 'warn');
    if (typeof driver.cleanup === 'function') {
      restoring = true;
      try {
        await driver.cleanup(ctx, { state: cls });
      } catch (e) {
        // Nächster Schritt prüft sofort wieder (kein Regel-Write an einem Gerät, das nicht in DVhubs Betrieb steht).
        st.checkedAt = -Infinity;
        throw e;
      } finally { restoring = false; }
    }
    st.owns = false;
    st.cmd = null;
    st.checkedAt = -Infinity;
    for (const k of Object.keys(st.saved)) delete st.saved[k];
    persist();
  }

  async function releaseP(reason, { halt = false, keepTarget = false, skipInspect = false } = {}) {
    const cfg = getCfg();
    const opts = optionsOf(cfg);
    if (!keepTarget) st.target = null;
    if (!st.owns) { st.cmd = null; return { ok: true, skipped: true, reason: 'not_owned' }; }
    const ctx = ctxOf(cfg, opts);
    try {
      // Vorher neu lesen: nur DVhubs eigener Betrieb wird zurückgestellt (nicht beim Abbruch des eigenen Eintritts).
      const cls = skipInspect ? 'ours' : await inspectP(ctx);
      if (cls !== 'ours') {
        await dropOwnershipP(ctx, cls, reason);
        setError(null);
        return { ok: true, skipped: true, reason: `device_${cls}` };
      }
    } catch (e) {
      setError(e);
      ctx.log('release_error', { reason, error: e.message }, 'error');
      return { ok: false, error: e.message };
    }
    restoring = true;
    try {
      await driver.release(ctx, { reason, halt });
      st.cmd = null;
      st.owns = false;
      st.checkedAt = -Infinity;
      for (const k of Object.keys(st.saved)) delete st.saved[k];
      persist();
      setError(null);
      ctx.log('released', { reason, halt });
      return { ok: true };
    } catch (e) {
      st.cmd = null;
      setError(e);
      ctx.log('release_error', { reason, error: e.message, point: e.batteryPoint ?? null, address: e.batteryAddress ?? null }, 'error');
      return { ok: false, error: e.message };
    } finally {
      restoring = false;
    }
  }

  // Vertrag P: Eintritt abgebrochen (Write gescheitert, Rücklesen falsch, Vorbedingung nach dem ersten Write): sofort
  // zurück, was DVhub schon gesetzt hat oder gesetzt haben kann. Gelingt das nicht, bleibt der Besitz und der nächste
  // Schritt prüft das Gerät sofort.
  async function rollbackEntryP(err) {
    const r = await releaseP('entry_failed', { keepTarget: true, skipInspect: true });
    if (!r.ok) st.checkedAt = -Infinity;
    pushLog(`${logPrefix}_entry_rolled_back`, { error: err?.message ?? null, released: r.ok === true }, 'warn');
  }

  // --- Ein Regelschritt -------------------------------------------------------------------------------------------
  async function step(reason) {
    const cfg = getCfg();
    if (pa && !loopConf()) return { ok: true, idle: true };
    const opts = optionsOf(cfg);
    if (!pa) {
      st.lastStepMono = monoNow();
      if (halted()) return blockedResult('emergency_stop_active');
      if (st.pendingRestore && !st.owns) {
        const r = await finishRestore();
        if (!r.ok) return r;
      }
      // Verbindung gewechselt: Besitz gehört dem alten Gerät — nichts annehmen, nichts schreiben.
      const ek = endpointKey();
      if (st.endpointKey && st.endpointKey !== ek && st.owns) {
        io.log('battery_actuator_endpoint_changed', { from: st.endpointKey, to: ek }, 'warn');
        st.owns = false; st.cmd = null; st.saved = null; persist();
      }
      if (st.endpointKey !== ek) st.info = null;
      st.endpointKey = ek;
    }

    // Sollwert: fehlt oder veraltet → zurück an das Gerät; Entlade-Boden mit unbekanntem SoC (releaseForFloor, wie
    // Sungrow Absicherung C) ebenso.
    const t = st.target;
    const fresh = t && monoNow() - t.monoAt <= opts.targetMaxAgeMs;
    if (!t || !fresh) {
      if (pa && t) {
        noteP('target_expired', { ageMs: monoNow() - t.monoAt });
        return doRelease('target_expired');
      }
      if (st.owns) return doRelease(t ? 'target_expired' : 'no_target');
      return { ok: true, idle: true };
    }
    if (t.releaseForFloor) {
      if (pa) {
        st.target = null;
        return st.owns ? doRelease('soc_floor_unknown') : { ok: true, idle: true, reason: 'soc_floor_unknown' };
      }
      if (st.owns) return doRelease('discharge_floor_release');
      return { ok: true, idle: true };
    }

    // Planen: Messwerte, Grenzen, Entscheidung; „selbst regeln“ endet hier (Freigabe bzw. nichts zu tun).
    const plan = pa ? await planP(cfg, opts, t) : await planA(cfg, opts, t);
    if (plan.result) return plan.result;

    try {
      if (!st.owns) {
        const r = pa ? await enterP(plan, cfg, opts, reason) : await enterA(plan, cfg, opts);
        if (r) return r;
      } else if (pa) {
        const r = await recheckP(plan, opts);
        if (r) return r;
      }
      return pa ? await commandP(plan, opts) : await commandA(plan, opts);
    } catch (e) {
      return pa ? failP(e, plan) : failA(e, reason);
    }
  }

  // --- Vertrag A: planen, eintreten, Befehl, Fehler ---------------------------------------------------------------
  async function planA(cfg, opts, t) {
    const tel = await telemetry(cfg);
    // Band: ohne Besitz bleibt das Gerät im Eigenverbrauch; mit Besitz erst nach selfReleaseMs freigeben.
    const inBand = Math.abs(t.setpointW) <= opts.bandW && t.noGridCharge !== true;
    if (inBand && !st.owns) { st.lastDecision = { kind: 'self', reason: 'band' }; return { result: { ok: true, idle: true } }; }
    if (inBand) {
      if (st.bandSinceMono == null) st.bandSinceMono = monoNow();
      if (monoNow() - st.bandSinceMono >= opts.selfReleaseMs) return { result: await doRelease('band') };
    } else st.bandSinceMono = null;

    // Gerätedaten (Kennung, Nennleistung) einmal je Verbindung lesen, bevor geregelt wird — auch bei einem Besitz aus
    // der Zeit vor einem Neustart. Ein fremdes oder nicht unterstütztes Gerät bekommt keinen Write.
    if (!st.info && typeof driver.readInfo === 'function') {
      try { st.info = await driver.readInfo(io, { cfg, opts }); } catch (e) {
        st.error = e?.code || `info: ${e?.message || e}`;
        if (e?.code === 'device_not_supported') {
          if (st.blocked !== e.code) io.log('battery_actuator_device_not_supported', { text: e.message }, 'warn');
          return { result: refusedResult(e.code) };
        }
        return { result: { ok: false, readError: true, error: st.error } };
      }
    }
    const since = (x) => (x == null ? Infinity : monoNow() - x);
    const limNow = limits(cfg, opts);
    // Sperren aus dem Zustand (wie Sungrow feedInBlocked/chargeBlocked): Einspeisesperre → Entladen nur bis zur Last,
    // Ladesperre eines laufenden Abregeltests → kein Laden. Je Takt neu, nicht nur beim Sollwert.
    const flag = (fn) => { try { return typeof fn === 'function' && fn() === true; } catch { return false; } };
    const tgt = {
      ...t,
      dischargeLoadOnly: t.dischargeLoadOnly === true || flag(deps.feedInBlocked),
      noCharge: t.noCharge === true || flag(deps.chargeBlocked),
    };
    let decision;
    if (typeof driver.decide === 'function') {
      decision = driver.decide({
        setpointW: t.setpointW, tel, lim: limNow, opts, target: tgt, prev: st.owns ? st.cmd : null, info: st.info, cfg,
        sinceCmdMs: since(st.cmdMonoAt), sinceReleaseMs: since(st.releasedMonoAt), log: io.log,
      });
    }
    else if (emptyTel(tel)) decision = { kind: 'self', reason: 'telemetry_missing' };
    else if (!(Number(limNow.maxChargeW) > 0) && !(Number(limNow.maxDischargeW) > 0)) decision = { kind: 'self', reason: 'power_limit_unknown' };
    else decision = regulate({ setpointW: t.setpointW, tel, lim: limNow, opts, target: tgt });
    st.lastDecision = { ...decision, setpointW: t.setpointW, at: now() };

    if (decision.kind === 'self') {
      if (st.owns) return { result: await doRelease(decision.reason || 'self') };
      if (decision.reason === 'telemetry_missing') return { result: { ok: false, readError: true, error: 'telemetry_missing' } };
      return { result: { ok: true, idle: true, reason: decision.reason } };
    }
    return { t, tel, tgt, decision };
  }

  async function enterA(plan, cfg, opts) {
    const { t, tel, tgt } = plan;
    let { decision } = plan;
    // Eintritt: Gerät prüfen (Kennung, fremde Fernsteuerung, Nennleistung), Kundenwerte sichern, dann schreiben.
    const p = await driver.probe(io, { cfg, opts });
    if (!p?.ok) {
      const err = p?.error || 'probe_failed';
      if (st.blocked !== err) io.log('battery_actuator_entry_blocked', { error: err, text: p?.text || null }, 'warn');
      st.error = err;
      return p?.readError ? { ok: false, readError: true, error: err } : refusedResult(err);
    }
    st.info = p.info || null;
    // Nennleistung jetzt bekannt → Grenzen und Entscheidung neu (Leistung nie über die Gerätegrenze).
    const lim2 = limits(cfg, opts);
    if (typeof driver.decide !== 'function') {
      decision = regulate({ setpointW: t.setpointW, tel, lim: lim2, opts, target: tgt });
      if (decision.kind === 'self') return { ok: true, idle: true, reason: decision.reason };
    }
    if (reentryBudgetExhausted(opts)) return refusedResult('reentry_budget_exhausted');
    st.saved = p.saved ?? null;
    st.owns = true; st.lastKnownCmd = noteAttempt(null, decision);
    // Besitz und Sicherung vor dem ersten Write speichern; geht das nicht, keine Übernahme (wie Regler und Vertrag P) —
    // nach einem Neustart wüsste DVhub sonst nichts von seinem Betrieb.
    if (!persist()) {
      st.owns = false; st.saved = null; st.lastKnownCmd = null;
      st.error = 'store_failed';
      return refusedResult('store_failed');
    }
    await driver.enter(io, decision, { info: st.info, opts, saved: st.saved, lastKnown: st.lastKnownCmd });
    st.cmd = decision; st.lastKnownCmd = decision;
    if (driver.persistCommand === true) persist();
    st.cmdMonoAt = monoNow();
    st.lastKeepaliveMono = monoNow();
    const v = await verifyNow(decision);
    if (!v.ok) return v;
    st.blocked = null; st.error = null;
    io.log('battery_actuator_entered', { decision, setpointW: t.setpointW, source: t.source });
    return { ok: true, entered: true };
  }

  async function commandA(plan, opts) {
    const { decision } = plan;
    // Im Besitz: Leistung/Betriebsart nur bei echter Änderung, mit Mindestabstand (Schreiblast schonen).
    let wrote = false;
    if (changeDue(decision, st.cmd, opts)) {
      const prevCmd = st.cmd;
      // Treiber ohne Watchdog (persistCommand): während des Wechsels gilt der Befehl als unbekannt — geht eine
      // Bestätigung verloren oder stürzt DVhub mittendrin ab, nimmt die Freigabe alles zurück (beide Listen), statt
      // nach dem alten Befehl einzuordnen (Gegenprüfung 9beef5e7).
      if (driver.persistCommand === true) { st.cmd = null; st.lastKnownCmd = noteAttempt(st.lastKnownCmd, decision); persist(); }
      const r = await driver.update(io, decision, prevCmd, { info: st.info, opts, lastKnown: st.lastKnownCmd });
      if (r?.written === false) st.cmd = prevCmd;
      else {
        st.cmd = decision; st.lastKnownCmd = decision; st.cmdMonoAt = monoNow(); wrote = true;
        if (driver.persistCommand === true) persist(); // nur Treiber mit seltenen Befehlen (Growatt), schont die Karte
        if (driver.updateRefreshesWatchdog === true) st.lastKeepaliveMono = monoNow();
      }
    }
    if (typeof driver.keepalive === 'function' && (st.lastKeepaliveMono == null || monoNow() - st.lastKeepaliveMono >= (driver.keepaliveEveryMs?.(opts) ?? Infinity))) {
      await driver.keepalive(io, { info: st.info, opts });
      st.lastKeepaliveMono = monoNow();
      wrote = true;
    }
    if (wrote || st.lastVerifyMono == null || monoNow() - st.lastVerifyMono >= opts.deviceRecheckMs) {
      const v = await verifyNow(st.cmd);
      if (!v.ok) return v;
    }
    st.blocked = null; st.error = null;
    return { ok: true, ...(wrote ? { written: true } : { unchanged: true }) };
  }

  function failA(e, reason) {
    st.error = e?.message || String(e);
    if (isBlockedError(e)) return blockedResult(st.error);
    io.log('battery_actuator_write_error', { error: st.error, reason }, 'error');
    return { ok: false, error: st.error };
  }

  function reentryBudgetExhausted(opts) {
    const h = monoNow() - 3600000;
    st.reentries = st.reentries.filter((x) => x > h);
    if (st.reentries.length >= opts.reentryMaxPerHour) {
      if (st.blocked !== 'reentry_budget_exhausted') io.log('battery_actuator_reentry_budget', { perHour: opts.reentryMaxPerHour, text: 'Gerät fällt immer wieder aus der Fernsteuerung — DVhub tritt diese Stunde nicht mehr ein.' }, 'warn');
      return true;
    }
    return false;
  }

  async function verifyNow(expected) {
    st.lastVerifyMono = monoNow();
    let v;
    try { v = await driver.verify(io, expected, { info: st.info, opts: resolveActuatorOptions(getCfg(), driver.defaults) }); } catch (e) {
      st.error = `verify: ${e?.message || e}`;
      return { ok: false, readError: true, error: st.error };
    }
    if (v?.state === 'ours') return { ok: true };
    if (v?.state === 'idle') {
      // Gerät hat die Fernsteuerung verlassen (Watchdog, Neustart): Besitz endet, der nächste Takt tritt neu ein.
      // Gesicherte Kundenwerte nicht verlieren: driver.cleanup stellt sie zurück, wo noch DVhubs Werte stehen —
      // sonst sicherte der neue Eintritt DVhubs eigene Werte als „Kundenwerte“.
      if (st.saved && typeof driver.cleanup === 'function') st.pendingRestore = { cleanup: true, saved: st.saved, cmd: st.cmd };
      st.saved = null;
      st.owns = false; st.cmd = null;
      st.reentries.push(monoNow());
      persist();
      io.log('battery_actuator_device_fell_back', { text: v.text || 'Gerät steht wieder im Eigenverbrauch' }, 'warn');
      return { ok: false, deferred: true, error: 'device_fell_back' };
    }
    if (v?.state === 'foreign') {
      io.log('battery_actuator_foreign_control', { text: v.text || 'fremde Fernsteuerung erkannt' }, 'warn');
      if (v.releaseOwn === true) {
        // DVhubs eigener Betrieb steht noch (Treiber ohne Watchdog): zurücknehmen, statt ihn stehen zu lassen.
        await doRelease('foreign_conflict');
        return refusedResult('foreign_control');
      }
      st.owns = false; st.cmd = null; st.saved = null;
      persist();
      return refusedResult('foreign_control');
    }
    st.error = v?.text || 'verify_mismatch';
    io.log('battery_actuator_verify_mismatch', { expected, got: v?.got ?? null }, 'error');
    return { ok: false, error: 'verify_mismatch' };
  }

  function changeDue(next, prev, opts) {
    if (typeof driver.changeDue === 'function') return driver.changeDue(next, prev, { opts, sinceMs: st.cmdMonoAt == null ? Infinity : monoNow() - st.cmdMonoAt });
    if (!prev || prev.kind !== next.kind) return true;
    const a = Number(prev.batteryW) || 0;
    const b = Number(next.batteryW) || 0;
    if (a === b) return false;
    // Stopp und Richtungswechsel sofort (Sicherheit: kein Weiterentladen am Boden, kein Netzladen gegen das Tor).
    if (b === 0 || Math.sign(a) !== Math.sign(b)) return true;
    if (Math.abs(a - b) < opts.stepW) return false;
    return st.cmdMonoAt == null || monoNow() - st.cmdMonoAt >= opts.powerMinIntervalMs;
  }

  // --- Vertrag P: planen, eintreten, nachsehen, Befehl, Fehler ----------------------------------------------------
  async function planP(cfg, opts, target) {
    const ctx = ctxOf(cfg, opts);
    st.lastRegulateAt = monoNow();
    // Messwerte: ohne sie keine Zwangsvorgabe — das Gerät regelt selbst (bzw. bekommt es zurück), bis sie wieder da sind.
    let t = null;
    let readErr = null;
    try {
      t = await telemetryP(cfg, opts);
    } catch (e) {
      readErr = e;
      ctx.log('read_error', { error: e.message }, 'warn');
    }
    const s = Number(target.setpointW);
    const topts = { ...(target.opts || {}) };
    // Sperren des Rahmens (wie Sungrow): Einspeisung gesperrt → Akku nur für die Last; Feldtest „nicht laden“.
    if (typeof deps.feedInBlocked === 'function' && deps.feedInBlocked() === true) topts.dischargeLoadOnly = true;
    // „Akku nicht laden“ begrenzt wie bei Sungrow (M25) auch das Entladen auf die Hauslast.
    if (typeof deps.chargeBlocked === 'function' && deps.chargeBlocked() === true) { topts.noCharge = true; topts.dischargeLoadOnly = true; }
    // Entlade-Boden: Vorgabe des Aufrufers, sonst optimizer.hardFloorSocPct (Vorgabe 5 %).
    const floorSocPct = fin(topts.floorSocPct) ? Number(topts.floorSocPct)
      : (fin(cfg?.optimizer?.hardFloorSocPct) ? Number(cfg.optimizer.hardFloorSocPct) : 5);
    let decision;
    if (readErr) decision = { mode: 'self', reason: 'telemetry_read_error' };
    else {
      let lim;
      try {
        lim = await ensureLimitsP(cfg, opts, ctx);
      } catch (e) {
        // Grenzen nicht bestimmbar: ohne Besitz gar nicht erst eintreten (Grund melden), im Besitz regelt das Gerät selbst.
        if (!st.owns && e?.code === 'blocked') {
          st.blockedReason = e.message;
          setError(e);
          ctx.log('blocked', { error: e.message }, 'warn');
          return { result: { ok: false, blocked: true, error: e.message } };
        }
        lim = { maxChargeW: null, maxDischargeW: null };
      }
      decision = decideEmsCommand({
        setpointW: s, gridImportW: t.gridW, batteryW: t.batteryW, pvW: t.pvW, loadW: t.loadW,
        maxChargeW: lim.maxChargeW, maxDischargeW: lim.maxDischargeW,
        bandW: driver.selfNative ? opts.bandW : 0, gain: opts.gain, minPowerW: opts.minPowerW,
        noGridCharge: topts.noGridCharge === true, forced: driver.selfNative !== true || opts.bandW <= 0,
        socPct: t.socPct, floorSocPct,
        noCharge: topts.noCharge === true, dischargeLoadOnly: topts.dischargeLoadOnly === true,
      });
      // Jeder Entlade-Befehl prüft den SoC selbst (auch im Band-Pfad ohne forced): unbekannt → Gerät regelt selbst,
      // unter dem Boden → Halten.
      if (decision.mode === 'forced' && decision.command === 'discharge') {
        if (!fin(t.socPct)) decision = { mode: 'self', reason: 'soc_unknown' };
        else if (Number(t.socPct) < floorSocPct) decision = { mode: 'forced', command: 'stop', powerW: 0, reason: 'discharge_floor' };
      }
    }
    st.lastDecision = { ...decision, setpointW: s, at: now() };
    const cmd = cmdFromDecision(decision, s, topts);
    // Treiber ohne Eigenverbrauch auf Abruf (Kostal): „selbst regeln“ (Messwert fehlt, Grenze unbekannt) heißt
    // zurückgeben — einmal neutral schreiben, dann nichts; das Gerät kehrt nach seiner Rückfallzeit zur eigenen
    // Steuerung zurück. Der Sollwert bleibt, mit gültigen Werten übernimmt DVhub wieder.
    const readFail = () => ({ ok: false, readError: true, error: readErr.message });
    if (cmd.kind === 'self' && !driver.selfNative) {
      if (st.owns) {
        const r = await doRelease(`self_${decision.reason}`, { keepTarget: true });
        if (readErr) setError(readErr);
        return { result: readErr ? readFail() : r };
      }
      st.cmd = null; setError(readErr);
      return { result: readErr ? readFail() : { ok: true, idle: true, reason: decision.reason } };
    }
    // Noch nicht im Besitz und das Gerät soll selbst regeln: nichts zu tun.
    if (!st.owns && cmd.kind === 'self') {
      st.cmd = null; setError(readErr);
      return { result: readErr ? readFail() : { ok: true, idle: true, reason: cmd.reason } };
    }
    return { ctx, cmd, s, t, readErr, readFail };
  }

  async function enterP(plan, cfg, opts, reason) {
    const { ctx } = plan;
    const idr = await ensureIdentifiedP(cfg, opts);
    if (!idr.ok) { st.blockedReason = idr.error; setError(codedError('blocked', idr.error)); return idr; }
    let pr;
    try {
      pr = await driver.prepare(ctx);
    } catch (e) {
      // Eintritt abgebrochen (Write gescheitert, Rücklesen falsch): sofort zurück, was DVhub schon gesetzt hat oder
      // gesetzt haben kann. Gelingt das nicht, bleibt der Besitz und der nächste Schritt prüft das Gerät sofort.
      if (st.owns) await rollbackEntryP(e);
      throw e;
    }
    if (!pr?.ok) {
      if (st.owns) await rollbackEntryP(null);
      st.blockedReason = pr?.error || 'prepare_failed';
      setError(codedError('blocked', st.blockedReason));
      ctx.log('blocked', { error: st.blockedReason }, 'warn');
      return { ok: false, blocked: pr?.blocked === true, error: st.blockedReason };
    }
    ctx.claim();
    st.checkedAt = monoNow();
    st.blockedReason = null;
    ctx.log('takeover', { reason });
    return null; // weiter mit dem ersten Befehl
  }

  // Im Besitz regelmäßig nachsehen, ob das Gerät noch in DVhubs Betrieb steht (App, anderes EMS, Rückfall) — vor dem
  // Befehl, damit ein fremd gesteuertes Gerät keinen Write bekommt.
  async function recheckP(plan, opts) {
    if (monoNow() - st.checkedAt < opts.deviceRecheckMs) return null;
    const { ctx } = plan;
    st.checkedAt = monoNow();
    const cls = await inspectP(ctx);
    if (cls !== 'ours') {
      await dropOwnershipP(ctx, cls, 'device_left');
      if (cls === 'foreign') { st.blockedReason = `${name}_foreign_control`; setError(codedError('blocked', st.blockedReason)); return { ok: false, blocked: true, error: st.blockedReason }; }
      return { ok: true, idle: true, reason: 'device_fell_back' };
    }
    return null;
  }

  async function commandP(plan, opts) {
    const { ctx, cmd, s, t, readErr, readFail } = plan;
    const renew = monoNow() - st.lastRenewAt >= opts.renewEveryMs;
    if (sameCmd(cmd, st.cmd, opts.stepW) && !renew) { setError(readErr); return readErr ? readFail() : { ok: true, unchanged: true }; }
    await driver.apply(cmd, ctx, { prev: st.cmd, renew });
    if (!sameCmd(cmd, st.cmd, 1)) ctx.log('command', { kind: cmd.kind, powerW: cmd.powerW ?? null, reason: cmd.reason, setpointW: s, gridW: t?.gridW ?? null, batteryW: t?.batteryW ?? null });
    st.cmd = cmd;
    if (renew) st.lastRenewAt = monoNow();
    setError(readErr);
    return readErr ? readFail() : { ok: true };
  }

  function failP(e, plan) {
    setError(e);
    if (e?.code === 'emergency_stop_active') return { ok: false, blocked: true, error: 'emergency_stop_active' };
    // Unbekannter Zustand am Gerät: Befehl beim nächsten Schritt vollständig neu schreiben.
    st.cmd = null;
    plan.ctx.log('write_error', { error: e.message, point: e.batteryPoint ?? null, address: e.batteryAddress ?? null, value: e.batteryValue ?? null }, 'error');
    return { ok: false, error: e.message };
  }

  // --- Vertrag nach außen (battery-actuators.js) ------------------------------------------------------------------
  function applySetpoint(target, value, source, opts = {}) {
    return serial(async () => {
      if (pa) {
        if (target !== 'gridSetpointW') {
          // Ladestrom, Min-SoC und Entladegrenze schreibt ein Vertrag-P-Aktuator nicht (siehe Treiber-Kopf, H-8).
          return { ok: false, blocked: true, error: `${target}_not_supported_by_${name}` };
        }
        if (halted()) {
          st.target = null;
          return { ok: false, blocked: true, error: 'emergency_stop_active' };
        }
        st.haltDone = false;
        if (!loopConf()) return { ok: false, blocked: true, error: `${name}_not_configured` };
        if (!fin(value)) return { ok: false, blocked: true, error: 'invalid_setpoint' };
        const o = { ...(opts || {}) };
        st.target = {
          setpointW: Number(value), source: String(source ?? ''), at: now(), monoAt: monoNow(),
          releaseForFloor: o.releaseForFloor === true, opts: o,
        };
        return step('setpoint');
      }
      if (!BATTERY_TARGETS.includes(target)) return { ok: false, error: `unknown_target_${target}` };
      if (target === 'gridSetpointW') {
        if (!fin(value)) return { ok: false, error: 'invalid_value' };
        const prev = st.target;
        st.target = {
          setpointW: Number(value), source, at: now(), monoAt: monoNow(),
          noGridCharge: opts.noGridCharge === true || NO_GRID_CHARGE_SOURCES.has(String(source)),
          releaseForFloor: opts.releaseForFloor === true,
          dischargeLoadOnly: opts.dischargeLoadOnly === true,
          noCharge: opts.noCharge === true,
        };
        const changed = !prev || prev.setpointW !== st.target.setpointW || prev.noGridCharge !== st.target.noGridCharge || prev.releaseForFloor !== st.target.releaseForFloor;
        if (!changed && st.owns && st.lastStepMono != null && monoNow() - st.lastStepMono < resolveActuatorOptions(getCfg(), driver.defaults).regulateEveryMs) {
          return { ok: true, refreshed: true };
        }
        return step(changed ? 'setpoint' : 'refresh');
      }
      if (target === 'maxDischargeW' || target === 'minSocPct') {
        // Keine Geräte-Register: die Grenze wirkt im Regler dieses Aktuators (H-8 — DVhub schreibt keinen Min-SoC und
        // keine Entladegrenze ins Gerät). Ohne eigenen Netz-Sollwert hat sie keine Wirkung (das Gerät regelt selbst).
        if (value == null) st.caps[target] = null;
        else if (!fin(value) || Number(value) < 0) return { ok: false, error: 'invalid_value' };
        else st.caps[target] = Number(value);
        if (st.owns && st.target) await step('cap');
        return { ok: true, internal: true, ...(st.owns ? {} : { note: 'wirkt nur, solange DVhub den Akku führt' }) };
      }
      return { ok: false, error: 'unsupported_target', text: `${name}: ${target} wird nicht ins Gerät geschrieben` };
    });
  }

  function tick() {
    return serial(async () => {
      if (pa) {
        // Not-Halt: kein Takt, kein Write. Die eine Rücknahme läuft über release() (der Rahmen ruft sie beim Eintritt
        // in einem im Not-Halt zugelassenen Lauf auf; ein Write außerhalb davon sperrt das Tor ohnehin).
        if (halted()) {
          st.target = null;
          return { ok: true, idle: true, halted: true };
        }
        st.haltDone = false;
        // Profil gewechselt/abgeschaltet, aber noch im Besitz: zurückgeben.
        if (!loopConf()) return st.owns ? doRelease('not_configured') : { ok: true, idle: true };
        const opts = optionsOf(getCfg());
        if (!st.target && !st.owns) return { ok: true, idle: true };
        const dueRegulate = monoNow() - st.lastRegulateAt >= opts.regulateEveryMs;
        const dueRenew = st.owns && monoNow() - st.lastRenewAt >= opts.renewEveryMs;
        if (!dueRegulate && !dueRenew) return { ok: true, idle: true };
        return step('tick');
      }
      const opts = resolveActuatorOptions(getCfg(), driver.defaults);
      // Not-Halt: hat niemand die Freigabe angestoßen, nimmt der Aktuator seine Vorgabe selbst genau einmal zurück
      // (Literale Richtung Grundzustand); danach schreibt er nichts mehr, bis der Not-Halt endet.
      if (halted()) {
        if (st.owns) return doRelease('emergency_stop');
        return { ok: false, blocked: true, error: 'emergency_stop_active' };
      }
      if (!st.owns && !st.target && !st.pendingRestore) return { ok: true, idle: true };
      if (st.lastStepMono != null && monoNow() - st.lastStepMono < opts.regulateEveryMs - 250) {
        // Ablauf des Sollwerts nie verpassen (Sicherheit vor Taktung).
        const fresh = st.target && monoNow() - st.target.monoAt <= opts.targetMaxAgeMs;
        if (!st.owns || fresh) return { ok: true, skipped: true };
      }
      return step('tick');
    });
  }

  function release(reason = 'release') {
    return serial(async () => {
      if (pa && halted()) {
        // Not-Halt (Vertrag P): einmal zurücknehmen (nur, was DVhub besitzt), danach nichts. Ergebnis der Rücknahme selbst.
        if (st.haltDone) { st.target = null; return { ok: true, skipped: true, reason: 'emergency_stop_done' }; }
        st.haltDone = true;
        st.target = null;
        return { ...(await doRelease('emergency_stop', { halt: true })), halt: true };
      }
      return doRelease(pa ? reason : String(reason));
    });
  }

  // Verbindung gewechselt (Host, Codex f375e314): die Instanz wird ohne Write verworfen. Die Sicherung bleibt an der
  // alten Verbindung (der Host bindet den Store an sie); an das neue Gerät geht nichts.
  function abandon(reason) {
    if (pa) {
      if (st.owns) noteP('abandoned', { reason: reason ?? 'abandon' }, 'error');
      st.target = null; st.owns = false; st.cmd = null; st.saved = {};
      return;
    }
    if (st.owns || st.pendingRestore) io.log('battery_actuator_abandoned', { reason: reason ?? 'abandoned', owns: st.owns, pendingRestore: !!st.pendingRestore }, 'warn');
    st.owns = false; st.cmd = null; st.target = null; st.saved = null; st.pendingRestore = null;
  }

  function status() {
    if (pa) {
      return {
        actuator: name,
        configured: loopConf() != null,
        owns: st.owns,
        target: st.target ? { value: st.target.setpointW, source: st.target.source, at: st.target.at } : null,
        command: st.cmd,
        decision: st.lastDecision,
        telemetry: st.telemetry,
        limits: st.limits,
        blockedReason: st.blockedReason,
        error: st.error,
        halted: halted(),
        writes: st.writeCount,
        readbacks: st.readbacks,
        configWritesToday: st.budget.n,
        updatedAt: st.updatedAt,
      };
    }
    return {
      actuator: name,
      owns: st.owns,
      target: st.target ? { setpointW: st.target.setpointW, source: st.target.source, at: st.target.at } : null,
      caps: { ...st.caps },
      command: st.cmd,
      lastDecision: st.lastDecision,
      device: st.info,
      blocked: st.blocked,
      error: st.error,
      pendingRestore: !!st.pendingRestore,
      writesToday: { ...st.writes.counts },
    };
  }

  return { applySetpoint, tick, release, abandon, status };
}
