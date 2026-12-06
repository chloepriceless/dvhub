// services/inverter/actuators/battery-core.js — gemeinsamer Kern der Akku-Aktuatoren Deye HP3, SolaX G4, Growatt SPH.
//
// Der Kern bildet DVhubs Netz-Sollwert (gridSetpointW, + = Bezug) nach wie der Sungrow-EMS (sungrow.js): aus Netz-,
// Akku-, PV- und Lastmessung wird je Takt die Akku-Leistung bestimmt (derselbe Regler `decideEmsCommand`), der
// Hersteller-Treiber setzt sie mit den Registern seiner offiziellen Doku um. Ein Treiber, der keine Leistung, sondern
// nur Betriebsarten kennt (Growatt: Zeitfenster), bringt seine eigene Entscheidung mit (`driver.decide`).
//
// Grundsätze (gelten für jeden Treiber):
//   • Jeder Write geht über deps.submit (Schreibtor am Gerät `battery-<name>`, battery-actuator-host.js). Ohne submit
//     schreibt der Kern nichts.
//   • Besitz: DVhub übernimmt nur ein Gerät, an dem keine fremde Fernsteuerung aktiv ist (driver.probe). Der Besitz
//     gilt ab dem ersten Write (wie sungrow.js: geht die Bestätigung verloren, kann der Befehl trotzdem wirken).
//   • Freigabe (release) = zurück in den Eigenverbrauch des Geräts: der Treiber schreibt seine Grundzustands-Literale
//     und stellt gesicherte Kundenwerte zurück (H-8: nur, was DVhub selbst geändert hat).
//   • Nach jedem Write liest der Treiber zurück (driver.verify). Weicht das Gerät ab, gilt der Write nicht.
//   • Not-Halt: kein Befehl, kein Lebenszeichen. release('emergency_stop') schreibt genau einmal die Literale
//     Richtung Grundzustand (action haltNeutralize); gesicherte Kundenwerte folgen nach dem Not-Halt (autoRestore).
//   • Ein Sollwert, der nicht mehr aufgefrischt wird (targetMaxAgeMs), fällt in den Eigenverbrauch zurück.
//
// deps (Vertrag aus services/inverter/battery-actuators.js, Host battery-actuator-host.js):
//   getCfg, read(fc, address, count, unitId?), write(...) (unbenutzt: jeder Write geht über submit),
//   submit({ point, value, source, fn, args, keepalive?, restore? }), pushLog(event, data, level?), now()
//   optional: telemetry(opts) → { gridImportW, batteryW (+ = Laden), pvW, loadW, socPct } aus den Messwerten des
//             Pollers (ohne: der Kern liest die Profil-Punkte selbst), isHalted() → Not-Halt aktiv,
//             store { load(), save(obj) } (Besitz und Sicherung über Neustarts), feedInBlocked(), chargeBlocked(),
//             monoNow().
// submit bekommt den Schreibaufruf in der Form der Legacy-Modbus-Senke (services/gate/legacy.js):
//   fn 'mbWriteSingle' (FC 06) bzw. 'mbWriteMultiple' (FC 16), args [{ host, port, unitId, timeoutMs, address, value|values }].
//   keepalive: true markiert ein Lebenszeichen, restore: true die Rückstellung gesicherter Kundenwerte (Tor-Klasse).

import { s16 } from '../../../server-utils.js';
import { pickMonoNow } from '../../mono-clock.js';
import { readPointValue } from '../point-read.js';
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

/** Endpunkt des Wechselrichters aus der wirksamen Config (wie schedule-eval/sungrow.js). */
export function endpointOf(cfg) {
  const v = cfg?.victron || {};
  return { host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs };
}

const fin = (v) => v != null && v !== '' && Number.isFinite(Number(v));

/** Blockiert-Fehler (Not-Halt, Tor, Lese-Modus): nichts gesendet. */
export function isBlockedError(e) {
  const c = e?.code;
  return c === 'gate_blocked' || c === 'emergency_stop_active' || c === 'DVHUB_READ_ONLY' || e?.name === 'ReadOnlyViolation'
    || /Lese-Modus|blocked_nothalt|blocked_gate/.test(String(e?.message || ''));
}

/**
 * Baut einen Akku-Aktuator aus Kern + Hersteller-Treiber.
 * @param {{ name: string, deps: object, driver: object }} p
 */
export function createBatteryActuator({ name, deps = {}, driver }) {
  const getCfg = typeof deps.getCfg === 'function' ? deps.getCfg : () => ({});
  const pushLog = typeof deps.pushLog === 'function' ? deps.pushLog : () => {};
  const now = typeof deps.now === 'function' ? deps.now : Date.now;
  const monoNow = pickMonoNow(deps.monoNow, deps.now);
  const halted = () => { try { return deps.isHalted?.() === true; } catch { return true; } };

  const st = {
    owns: false,
    target: null,          // { setpointW, source, at, monoAt, noGridCharge, releaseForFloor, dischargeLoadOnly, noCharge }
    caps: { maxDischargeW: null, minSocPct: null },
    cmd: null,             // zuletzt bestätigter Befehl des Treibers
    lastKnownCmd: null,    // letzter bestätigter Befehl, bleibt während eines unbestätigten Wechsels (persistCommand)
    cmdMonoAt: null,
    info: null,            // Ergebnis von driver.probe (Kennung, Nennleistung)
    saved: null,           // gesicherte Kundenwerte (Treiber-Format)
    pendingRestore: null,  // nach Not-Halt-Freigabe noch zurückzustellende Kundenwerte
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
    seq: 0,
  };

  // --- Besitz und Sicherung über Neustarts (deps.store des Hosts: <DATA_DIR>/battery_actuator_<name>.json) ----------
  const store = deps.store && typeof deps.store.load === 'function' && typeof deps.store.save === 'function' ? deps.store : null;
  if (store) {
    try {
      const m = store.load();
      if (m && m.actuator === name) {
        st.owns = m.owns === true;
        // Letzter Befehl: nach einem Neustart weiß der Treiber so, welchen Betrieb DVhub gesetzt hat (Growatt: welche
        // Liste, welche Werte) — sonst hielte er DVhubs eigenes Fenster für „zurückgefallen“.
        st.cmd = st.owns && m.cmd && typeof m.cmd === 'object' ? m.cmd : null;
        st.lastKnownCmd = st.owns && m.lastKnownCmd && typeof m.lastKnownCmd === 'object' ? m.lastKnownCmd : st.cmd;
        st.saved = m.saved ?? null;
        st.pendingRestore = m.pendingRestore ?? null;
        st.endpointKey = m.endpointKey ?? null;
        if (st.owns || st.pendingRestore) pushLog('battery_actuator_resume', { actuator: name, owns: st.owns, pendingRestore: !!st.pendingRestore });
      }
    } catch (e) {
      pushLog('battery_actuator_store_unreadable', { actuator: name, error: e?.message || String(e) }, 'warn');
    }
  }
  // Treiber ohne Watchdog: ein Schreibversuch zählt schon vor dem Write als „vielleicht geschrieben“ (übersteht Abbruch/Neustart).
  function noteAttempt(known, decision) {
    if (driver.persistCommand !== true || typeof driver.noteAttempt !== 'function') return known;
    try { return driver.noteAttempt(known, decision) ?? known; } catch { return known; }
  }
  function persist() {
    if (!store) return true;
    try {
      store.save({ actuator: name, owns: st.owns, saved: st.saved, pendingRestore: st.pendingRestore, cmd: st.owns && driver.persistCommand === true ? st.cmd : null, lastKnownCmd: st.owns && driver.persistCommand === true ? st.lastKnownCmd : null, endpointKey: endpointKey(), at: now() });
      return true;
    } catch (e) {
      pushLog('battery_actuator_persist_error', { actuator: name, error: e?.message || String(e) }, 'warn');
      return false;
    }
  }
  const endpointKey = () => { const e = endpointOf(getCfg()); return `${e.host ?? ''}:${e.port ?? ''}:${e.unitId ?? ''}`; };

  // --- Lesen/Schreiben für den Treiber ----------------------------------------------------------------------------
  function countWrite(point) {
    const d = new Date(now());
    const day = `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
    if (st.writes.day !== day) st.writes = { day, counts: {} };
    st.writes.counts[point] = (st.writes.counts[point] || 0) + 1;
  }
  const io = {
    name,
    now,
    monoNow,
    cfg: () => getCfg(),
    async read(fc, address, count = 1) {
      if (typeof deps.read !== 'function') throw new Error('battery_actuator_no_read');
      const regs = await deps.read(fc, address, count, endpointOf(getCfg()).unitId);
      if (!Array.isArray(regs) || regs.length < count) throw new Error(`Register ${address}: unvollständige Antwort`);
      return regs.map((x) => Number(x) & 0xffff);
    },
    /**
     * Ein Write über das Tor. words: Registerwörter (ein Wort → bei fc 6 Write Single).
     * @param {string} point  Torpunkt (Name im Schreibtor, je Register-Gruppe)
     * @param {{ fc?: 6|16, address: number, words: number[], value?: number, kind?: string, action?: string, source?: string }} w
     */
    async write(point, { fc = 16, address, words, value, kind = 'write', action = 'command', source, readback }) {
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

  // --- Ablauf -----------------------------------------------------------------------------------------------------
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

  async function doRelease(reason) {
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

  async function step(reason) {
    const cfg = getCfg();
    const opts = resolveActuatorOptions(cfg, driver.defaults);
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

    const t = st.target;
    const fresh = t && monoNow() - t.monoAt <= opts.targetMaxAgeMs;
    if (!t || !fresh) {
      if (st.owns) return doRelease(t ? 'target_expired' : 'no_target');
      return { ok: true, idle: true };
    }
    if (t.releaseForFloor) {
      if (st.owns) return doRelease('discharge_floor_release');
      return { ok: true, idle: true };
    }
    const tel = await telemetry(cfg);
    // Band: ohne Besitz bleibt das Gerät im Eigenverbrauch; mit Besitz erst nach selfReleaseMs freigeben.
    const inBand = Math.abs(t.setpointW) <= opts.bandW && t.noGridCharge !== true;
    if (inBand && !st.owns) { st.lastDecision = { kind: 'self', reason: 'band' }; return { ok: true, idle: true }; }
    if (inBand) {
      if (st.bandSinceMono == null) st.bandSinceMono = monoNow();
      if (monoNow() - st.bandSinceMono >= opts.selfReleaseMs) return doRelease('band');
    } else st.bandSinceMono = null;

    // Gerätedaten (Kennung, Nennleistung) einmal je Verbindung lesen, bevor geregelt wird — auch bei einem Besitz aus
    // der Zeit vor einem Neustart. Ein fremdes oder nicht unterstütztes Gerät bekommt keinen Write.
    if (!st.info && typeof driver.readInfo === 'function') {
      try { st.info = await driver.readInfo(io, { cfg, opts }); } catch (e) {
        st.error = e?.code || `info: ${e?.message || e}`;
        if (e?.code === 'device_not_supported') {
          if (st.blocked !== e.code) io.log('battery_actuator_device_not_supported', { text: e.message }, 'warn');
          return refusedResult(e.code);
        }
        return { ok: false, readError: true, error: st.error };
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
      if (st.owns) return doRelease(decision.reason || 'self');
      if (decision.reason === 'telemetry_missing') return { ok: false, readError: true, error: 'telemetry_missing' };
      return { ok: true, idle: true, reason: decision.reason };
    }

    try {
      if (!st.owns) {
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
        // Besitz und Sicherung vor dem ersten Write speichern; geht das nicht, keine Übernahme (wie Regler und Loop) —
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
    } catch (e) {
      st.error = e?.message || String(e);
      if (isBlockedError(e)) return blockedResult(st.error);
      io.log('battery_actuator_write_error', { error: st.error, reason }, 'error');
      return { ok: false, error: st.error };
    }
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

  function applySetpoint(target, value, source, opts = {}) {
    return serial(async () => {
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
    return serial(() => doRelease(String(reason)));
  }

  // Verbindung gewechselt (Host, Codex f375e314): die Instanz wird ohne Write verworfen. Die Sicherung bleibt an der
  // alten Verbindung (der Host bindet den Store an sie); an das neue Gerät geht nichts.
  function abandon(reason = 'abandoned') {
    if (st.owns || st.pendingRestore) io.log('battery_actuator_abandoned', { reason, owns: st.owns, pendingRestore: !!st.pendingRestore }, 'warn');
    st.owns = false; st.cmd = null; st.target = null; st.saved = null; st.pendingRestore = null;
  }

  function status() {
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
