// services/inverter/battery-actuators.js — Akku-Aktuatoren für Hersteller ohne Victron-ESS (Rahmen, 06.12.2026).
//
// Ein Herstellerprofil schaltet die Akku-Steuerung mit `controlWrite.<ziel>.emulate: '<name>'` ein. schedule-eval.js
// holt den Aktuator dann aus dieser Registry (battery-actuator-host.js), ohne je Hersteller angefasst zu werden.
// Der Sungrow-EMS ('sungrow-ems', services/inverter/sungrow.js) bleibt ein eigener Weg und steht NICHT hier.
//
// VERTRAG (B und C bauen dagegen):
//   • Datei je Hersteller: services/inverter/actuators/<name>.js, exportiert create<Name>Actuator(deps) und meldet
//     sich mit registerBatteryActuator(name, factory) an; actuators/index.js importiert alle.
//   • deps: { getCfg, read(fc, address, count, unitId?) → Promise<number[]>, write(fc, address, words, unitId?),
//            submit({ point, value, source, fn, args }), pushLog(event, data, level?), now() }
//     Zusätze (optional, nur ergänzt, nichts geändert): telemetry() → { gridImportW, batteryW, pvW, loadW, socPct }
//     (frische Poller-Werte, sonst null), store { load(), save(obj) } (übersteht Neustarts), isHalted(),
//     feedInBlocked(), monoNow(). `write` und `submit` gehen BEIDE über das Schreibtor — es gibt keinen Weg daran
//     vorbei (submit setzt fehlende host/port/unitId/timeoutMs aus cfg.victron ein; `keepalive: true` markiert ein
//     Lebenszeichen).
//   • Rückgabe: { applySetpoint(target, value, source, opts) → Promise<{ ok, blocked?, readError?, error? }>,
//                tick() → Promise<void>, release(reason) → Promise<{ ok }>, status() → object }
//     target ∈ gridSetpointW | chargeCurrentA | minSocPct | maxDischargeW; gridSetpointW in W am Netzpunkt, + = Bezug
//     (wie Victron 2700). opts: { noGridCharge, releaseForFloor }. release(): zurück in den Eigenverbrauch des
//     Herstellers, gesicherte Kundenwerte zurück — und NUR, was DVhub selbst gesetzt hat (H-8).
//
// Dazu ein gemeinsamer Regler (createRegulatedBatteryActuator): Netz-Sollwert wie beim Sungrow-EMS nachbilden
// (decideEmsCommand, Regelung auf den Netzpunkt mit dem Zähler des Geräts), Kundenwerte vor dem ersten Write sichern
// (übersteht Neustarts), jeder Write zurückgelesen, Freigabe = gesicherte Werte zurück. Ein Hersteller liefert nur
// das Registerbild (lesen, einordnen, Befehl schreiben, zurückstellen).

import { decideEmsCommand } from './sungrow.js';
import { meterImport } from '../import-limit/core.js';
import { curtailmentTestRunning } from '../curtailment-test.js';

/** Die vier Akku-Ziele, die ein Aktuator bedienen kann. */
export const BATTERY_ACTUATOR_TARGETS = Object.freeze(['gridSetpointW', 'chargeCurrentA', 'minSocPct', 'maxDischargeW']);

/** emulate-Namen, die NICHT über die Registry laufen (eigener Weg in schedule-eval.js). */
export const BUILTIN_EMULATE = Object.freeze(new Set(['sungrow-ems']));

const registry = new Map();
const NAME_RE = /^[a-z0-9][a-z0-9-]{0,40}$/;

/**
 * Aktuator anmelden. Ein Name gilt einmal; dieselbe Fabrik noch einmal ist erlaubt (Modul zweimal geladen).
 * @param {string} name
 * @param {(deps: object) => object} factory
 */
export function registerBatteryActuator(name, factory) {
  if (typeof name !== 'string' || !NAME_RE.test(name)) throw new TypeError(`Akku-Aktuator: ungültiger Name ${JSON.stringify(name)}`);
  if (BUILTIN_EMULATE.has(name)) throw new Error(`Akku-Aktuator: ${name} ist ein eingebauter Weg`);
  if (typeof factory !== 'function') throw new TypeError(`Akku-Aktuator ${name}: factory fehlt`);
  const prev = registry.get(name);
  if (prev && prev !== factory) throw new Error(`Akku-Aktuator ${name} ist schon angemeldet`);
  registry.set(name, factory);
}

/** Fabrik zu einem emulate-Namen oder null. */
export function getBatteryActuatorFactory(name) {
  return registry.get(name) || null;
}

/** Alle angemeldeten Namen (sortiert). */
export function listBatteryActuators() {
  return [...registry.keys()].sort();
}

/**
 * emulate-Namen, die die wirksame Config über die Registry fährt (eingeschaltete Akku-Ziele, nicht 'sungrow-ems').
 * @returns {string[]}
 */
export function configuredBatteryActuators(cfg) {
  const out = new Set();
  for (const t of BATTERY_ACTUATOR_TARGETS) {
    const c = cfg?.controlWrite?.[t];
    if (c?.enabled === true && typeof c.emulate === 'string' && !BUILTIN_EMULATE.has(c.emulate)) out.add(c.emulate);
  }
  return [...out].sort();
}

// --- Bausteine für die Registerbilder ---------------------------------------------------------------------------

/** int32 → zwei Wörter, High-Wort zuerst. */
export function s32Words(v) {
  const n = Math.trunc(Number(v)) | 0;
  return [(n >>> 16) & 0xffff, n & 0xffff];
}
/** Zwei Wörter (High zuerst) → int32. */
export function wordsS32(hi, lo) {
  return (((Number(hi) & 0xffff) << 16) | (Number(lo) & 0xffff)) | 0;
}
/** Wort → int16. */
export function wordS16(w) {
  const n = Number(w) & 0xffff;
  return n >= 0x8000 ? n - 0x10000 : n;
}

/** Fehler „Gerät hat nicht übernommen“ mit Registerangabe. */
export function readbackMismatch(name, what, want, got) {
  const err = new Error(`${name}: Rücklesung ${what} weicht ab (soll ${JSON.stringify(want)}, ist ${JSON.stringify(got)})`);
  err.code = 'readback_mismatch';
  return err;
}

// --- Gemeinsamer Regler -----------------------------------------------------------------------------------------

const REG_DEFAULTS = Object.freeze({
  bandW: 300,              // |Sollwert| bis hier: Eigenverbrauch des Herstellers (DVhub-Puffer −40/−100 W)
  gain: 0.7,
  minPowerW: 50,
  stepW: 100,              // Leistung erst ab dieser Änderung neu schreiben
  regulateEveryMs: 10000,  // Nachführen höchstens so oft
  telemetryMaxAgeMs: 20000,
  targetMaxAgeMs: 120000,  // ohne Auffrischung des Sollwerts zurück in den Eigenverbrauch
  deviceRecheckMs: 60000,  // Gerätezustand spätestens so oft neu lesen (App-Eingriff, Neustart, geräteeigener Rückfall)
  keepaliveMs: 0,          // > 0: gleichen Befehl spätestens so oft neu senden (Hersteller mit Befehls-Frist)
  maxPowerW: null,         // Obergrenze des Registers (z. B. GoodWe 47512 ≤ 10000 W)
});

/** Regler-Einstellungen aus controlWrite.gridSetpointW.batteryActuator (Profil) über den Herstellerwerten. */
export function resolveRegulatorOptions(conf = {}, vendorDefaults = {}) {
  const o = conf?.batteryActuator && typeof conf.batteryActuator === 'object' ? conf.batteryActuator : {};
  const base = { ...REG_DEFAULTS, ...vendorDefaults };
  const num = (v, d, min) => (Number.isFinite(Number(v)) && Number(v) >= min ? Number(v) : d);
  return {
    bandW: num(o.bandW, base.bandW, 0),
    gain: num(o.gain, base.gain, 0.1),
    minPowerW: num(o.minPowerW, base.minPowerW, 0),
    stepW: num(o.stepW, base.stepW, 0),
    regulateEveryMs: num(o.regulateEveryMs, base.regulateEveryMs, 2000),
    telemetryMaxAgeMs: num(o.telemetryMaxAgeMs, base.telemetryMaxAgeMs, 1000),
    targetMaxAgeMs: num(o.targetMaxAgeMs, base.targetMaxAgeMs, 10000),
    deviceRecheckMs: num(o.deviceRecheckMs, base.deviceRecheckMs, 5000),
    keepaliveMs: num(o.keepaliveMs, base.keepaliveMs, 0),
    maxPowerW: Number(o.maxPowerW) > 0 ? Number(o.maxPowerW) : (Number(base.maxPowerW) > 0 ? Number(base.maxPowerW) : null),
  };
}

/**
 * Frische Messwerte des Pollers für den Regler (wie Sungrow telemetry()): Netz aus dem Zähler des Geräts
 * (meterImport, + = Bezug), Akku (+ = Laden), PV, Hauslast, SoC — veraltet, eingefroren oder widersprüchlich → null.
 */
export function batteryTelemetry(state, cfg, { now = Date.now(), maxAgeMs = REG_DEFAULTS.telemetryMaxAgeMs } = {}) {
  const m = meterImport(state, cfg, { now, maxAgeMs });
  const v = state?.victron || {};
  const untrusted = v.freeze?.active === true || v.sourceMismatch?.active === true;
  const fresh = (field) => {
    const at = Number(v.fieldUpdatedAt?.[field]) || 0;
    return at > 0 && now - at <= maxAgeMs && v[field] != null && v[field] !== '' && Number.isFinite(Number(v[field]));
  };
  const val = (field) => (fresh(field) && !untrusted ? Number(v[field]) : null);
  return {
    gridImportW: m.fresh && !untrusted ? m.importW : null,
    batteryW: val('batteryPowerW'),
    pvW: val('pvPowerW'),
    loadW: val('selfConsumptionW'),
    socPct: val('soc'),
  };
}

/** Ist die Einspeisung gerade gesperrt (eigene Sperre, Pflicht-Abregelung, Negativpreis)? Wie Sungrow feedInBlocked(). */
export function feedInBlockedNow(state) {
  const c = state?.ctrl || {};
  return c._lastDvFeedIn === false || c._dvPartialBlock === true || c.forcedOff === true || c.negativePriceActive === true;
}

/** Feldtest „Akku nicht laden“ (Abregelung testen): Laden gesperrt, solange der Test läuft. */
export function curtailmentChargeBlocked(state, now = Date.now()) {
  const ct = state?.ctrl?.curtailmentTest;
  return !!(ct && ct.blockCharge === true && curtailmentTestRunning(ct, now));
}

/**
 * Netz-Sollwert-Aktuator mit gemeinsamem Regler. `vendor` liefert das Registerbild:
 *   name                         emulate-Name
 *   defaults                     Regler-Vorgaben des Herstellers (resolveRegulatorOptions)
 *   readDevice(io)               → Gerätezustand (Objekt, für Status und Einordnung)
 *   classify(dev, { owned })     → 'neutral' (Eigenverbrauch, DVhub darf übernehmen) | 'ours' (DVhubs Betrieb) |
 *                                  'foreign' (anderes EMS/App — nie überschreiben)
 *   capture(io, dev)             → zu sichernde Kundenwerte (Objekt, JSON) — vor dem ersten Write
 *   apply(io, cmd, ctx)          → schreibt { command: 'charge'|'discharge'|'stop', powerW, setpointW } samt
 *                                  Rücklesen; ctx = { entering, keepalive, saved, opts }
 *   restore(io, saved)           → schreibt genau die gesicherten Werte zurück (samt Rücklesen)
 * io = { read(fc, address, count), submit(op), write(fc, address, words), log(event, data, level) }.
 * Unterstützt nur das Ziel gridSetpointW; die anderen Ziele lehnt er ab (die Profile schalten sie nicht ein).
 */
export function createRegulatedBatteryActuator(deps, vendor) {
  const { getCfg, pushLog = () => {} } = deps;
  const now = typeof deps.now === 'function' ? deps.now : Date.now;
  const mono = typeof deps.monoNow === 'function' ? deps.monoNow : () => performance.now();
  const name = vendor.name;
  // Rückstellung (Freigabe, Band, abgelaufener Sollwert): die Writes tragen `restore: true` — das Tor ordnet sie als
  // Rückkehr auf den Kundenwert ein (autoRestore bzw. im Not-Halt haltNeutralize), nicht als neuen Befehl.
  let restoring = false;
  let keepaliveSend = false; // Lebenszeichen (gleicher Befehl erneut): Tor-Klasse keepalive statt command
  const io = {
    read: (fc, address, count, unitId) => deps.read(fc, address, count, unitId),
    submit: (op) => deps.submit({ source: name, ...op, ...(restoring ? { restore: true } : {}), ...(keepaliveSend && !restoring ? { keepalive: true } : {}) }),
    write: (fc, address, words, unitId) => {
      const ws = (Array.isArray(words) ? words : [words]).map((w) => Number(w) & 0xffff);
      const multi = Number(fc) === 16;
      if (!multi && ws.length !== 1) throw new Error(`${name}: FC 6 schreibt genau ein Register`);
      const a = { address: Number(address), ...(unitId != null ? { unitId } : {}) };
      return io.submit({
        point: `reg${address}`, value: ws[0], fn: multi ? 'mbWriteMultiple' : 'mbWriteSingle',
        args: [multi ? { ...a, values: ws } : { ...a, value: ws[0] }],
      });
    },
    log: (event, data, level) => pushLog(event, { actuator: name, ...data }, level),
  };
  const persisted = (() => { try { return deps.store?.load?.() || null; } catch { return null; } })();
  const st = {
    owned: persisted?.owned === true,
    saved: persisted?.owned === true ? (persisted.saved ?? null) : null,
    target: null,
    lastCmd: null,
    lastWriteMono: null,
    lastStepMono: null,
    lastCheckMono: null,
    dev: null,
    decision: null,
    error: null,
    lastErrorLog: null,
    writes: { day: null, count: 0 },
    enteredAt: null,
    releasedAt: null,
    restoredAfterRestart: persisted?.owned === true,
  };
  if (st.owned) pushLog('battery_actuator_owned_after_restart', { actuator: name, text: `${name}: DVhub hatte die Akku-Steuerung vor dem Neustart — die gesicherten Kundenwerte werden zurückgestellt, sobald kein frischer Sollwert vorliegt.` }, 'warn');

  const save = () => {
    try { deps.store?.save?.(st.owned ? { owned: true, saved: st.saved, at: now() } : { owned: false, at: now() }); }
    catch (e) { pushLog('battery_actuator_store_error', { actuator: name, error: e?.message || String(e) }, 'warn'); }
  };
  const optsOf = () => resolveRegulatorOptions(getCfg()?.controlWrite?.gridSetpointW, vendor.defaults || {});
  const halted = () => (typeof deps.isHalted === 'function' ? deps.isHalted() === true : false);
  const countWrite = () => {
    const day = new Date(now()).toDateString();
    if (st.writes.day !== day) st.writes = { day, count: 0 };
    st.writes.count += 1;
  };
  const failText = (e) => e?.message || String(e);
  const logErr = (key, event, data) => {
    // Gleichen Fehler höchstens alle 60 s melden.
    const t = mono();
    if (st.lastErrorLog && st.lastErrorLog.key === key && t - st.lastErrorLog.at < 60000) return;
    st.lastErrorLog = { key, at: t };
    pushLog(event, { actuator: name, ...data }, 'warn');
  };

  function capsOf(cfg, opts) {
    const opt = cfg?.optimizer || {};
    const gridLimitW = Number(cfg?.gridConnection?.limitKw) > 0 ? Number(cfg.gridConnection.limitKw) * 1000 : null;
    const pick = (...c) => { const v = c.filter((x) => Number(x) > 0).map(Number); return v.length ? Math.min(...v) : null; };
    return {
      maxChargeW: pick(opt.maxChargeW, opts.maxPowerW, gridLimitW),
      maxDischargeW: pick(opt.maxDischargeW, opts.maxPowerW),
    };
  }

  function decide(cfg, opts) {
    const t = mono();
    const tg = st.target;
    if (!tg) return { mode: 'self', reason: 'no_setpoint' };
    if (t - tg.monoAt > opts.targetMaxAgeMs) return { mode: 'self', reason: 'target_expired' };
    if (tg.releaseForFloor) return { mode: 'self', reason: 'soc_floor_unknown' };
    const tel = typeof deps.telemetry === 'function' ? deps.telemetry(opts) : {};
    const caps = capsOf(cfg, opts);
    const d = decideEmsCommand({
      setpointW: tg.setpointW, gridImportW: tel.gridImportW, batteryW: tel.batteryW, pvW: tel.pvW, loadW: tel.loadW,
      maxChargeW: caps.maxChargeW, maxDischargeW: caps.maxDischargeW,
      bandW: opts.bandW, gain: opts.gain, minPowerW: opts.minPowerW,
      noGridCharge: tg.noGridCharge === true,
      noCharge: typeof deps.chargeBlocked === 'function' ? deps.chargeBlocked() === true : false,
      dischargeLoadOnly: typeof deps.feedInBlocked === 'function' ? deps.feedInBlocked() === true : false,
    });
    return d.mode === 'self' ? d : { mode: 'forced', command: d.command, powerW: d.powerW, reason: d.reason, setpointW: tg.setpointW };
  }

  function sameCmd(a, b, stepW) {
    if (!a || !b || a.command !== b.command) return false;
    if (a.command === 'stop') return true;
    return Math.abs(Number(a.powerW) - Number(b.powerW)) < Math.max(1, stepW);
  }

  // Zurück in den Eigenverbrauch: gesicherte Kundenwerte zurück. Ohne Besitz nichts (H-8).
  async function doRelease(reason) {
    if (!st.owned) return { ok: true, skipped: true, reason: 'not_owned' };
    try {
      if (st.saved == null) throw new Error(`${name}: keine gesicherten Kundenwerte — nichts zurückgestellt`);
      restoring = true;
      try { await vendor.restore(io, st.saved); } finally { restoring = false; }
      countWrite();
      st.owned = false;
      st.saved = null;
      st.lastCmd = null;
      st.dev = null;
      st.error = null;
      st.releasedAt = now();
      st.restoredAfterRestart = false;
      save();
      pushLog('battery_actuator_release', { actuator: name, reason });
      return { ok: true };
    } catch (e) {
      st.error = failText(e);
      logErr(`release:${st.error}`, 'battery_actuator_release_failed', { reason, error: st.error });
      return { ok: false, error: st.error };
    }
  }

  async function step(reason) {
    const cfg = getCfg();
    const opts = optsOf();
    if (halted()) return { ok: false, blocked: true, error: 'emergency_stop_active' };
    st.lastStepMono = mono();
    const decision = decide(cfg, opts);
    st.decision = { ...decision, at: now(), trigger: reason };
    if (decision.mode === 'self') {
      if (!st.owned) return { ok: true, idle: true };
      const r = await doRelease(decision.reason);
      return r.ok ? { ok: true, released: true } : { ok: false, error: r.error };
    }
    const cmd = { command: decision.command, powerW: decision.powerW, setpointW: decision.setpointW };
    let entering = false;
    // Gerätezustand lesen: beim Eintritt immer, im Betrieb spätestens alle deviceRecheckMs.
    if (!st.owned || st.lastCheckMono == null || mono() - st.lastCheckMono >= opts.deviceRecheckMs) {
      let dev;
      try {
        dev = await vendor.readDevice(io);
      } catch (e) {
        st.error = failText(e);
        logErr(`read:${st.error}`, 'battery_actuator_read_error', { error: st.error });
        return { ok: false, readError: true, error: `${name}_read_error: ${st.error}` };
      }
      st.dev = dev;
      st.lastCheckMono = mono();
      const cls = vendor.classify(dev, { owned: st.owned });
      if (st.owned && cls !== 'ours') {
        // Gerät steht nicht mehr in DVhubs Betrieb (geräteeigener Rückfall, App, anderes EMS): Besitz endet, nichts
        // zurückschreiben — der Kundenwert wäre sonst über einen fremden Eingriff gelegt.
        pushLog('battery_actuator_device_left', { actuator: name, device: dev, text: `${name}: Das Gerät steht nicht mehr in DVhubs Akku-Steuerung — DVhub schreibt nichts zurück und setzt neu an, wenn es wieder darf.` }, 'warn');
        st.owned = false; st.saved = null; st.lastCmd = null;
        save();
        if (cls === 'foreign') {
          st.error = `${name}_foreign_control`;
          return { ok: false, deferred: true, error: st.error };
        }
      }
      if (!st.owned) {
        if (cls !== 'neutral') {
          st.error = `${name}_foreign_control`;
          logErr('foreign', 'battery_actuator_foreign', { device: dev, text: `${name}: Am Gerät steuert gerade etwas anderes den Akku (App, EMS) — DVhub übernimmt nicht.` });
          // deferred: der Aktuator meldet selbst (gedrosselt) — kein control_write_error je Auswertung.
          return { ok: false, deferred: true, error: st.error };
        }
        let saved;
        try { saved = await vendor.capture(io, dev); } catch (e) {
          st.error = failText(e);
          logErr(`capture:${st.error}`, 'battery_actuator_read_error', { error: st.error });
          return { ok: false, readError: true, error: `${name}_read_error: ${st.error}` };
        }
        // Besitz und Sicherung VOR dem ersten Write festhalten: geht die Bestätigung verloren, kann der Befehl
        // trotzdem wirken (wie Sungrow, Codex 28317bd5).
        st.saved = saved;
        st.owned = true;
        st.enteredAt = now();
        save();
        entering = true;
      }
    }
    const keepaliveDue = opts.keepaliveMs > 0 && st.lastWriteMono != null && mono() - st.lastWriteMono >= opts.keepaliveMs;
    if (!entering && sameCmd(cmd, st.lastCmd, opts.stepW) && !keepaliveDue) return { ok: true, unchanged: true };
    const keepalive = !entering && sameCmd(cmd, st.lastCmd, opts.stepW) && keepaliveDue;
    const sendCmd = keepalive ? st.lastCmd : cmd;
    try {
      keepaliveSend = keepalive;
      let back;
      try { back = await vendor.apply(io, sendCmd, { entering, keepalive, saved: st.saved, opts }); } finally { keepaliveSend = false; }
      countWrite();
      st.lastCmd = sendCmd;
      st.lastWriteMono = mono();
      st.error = null;
      if (back !== undefined) st.dev = back;
      if (!keepalive) pushLog('battery_actuator_write', { actuator: name, command: sendCmd.command, powerW: sendCmd.powerW, setpointW: sendCmd.setpointW, entering, reason: decision.reason });
      return { ok: true };
    } catch (e) {
      st.error = failText(e);
      // Nicht übernommen oder Verbindung weg: der nächste Takt setzt alles neu (frisch lesen).
      st.lastCmd = null;
      st.lastCheckMono = null;
      if (e?.code === 'emergency_stop_active') return { ok: false, blocked: true, error: 'emergency_stop_active' };
      logErr(`write:${st.error}`, 'battery_actuator_write_error', { command: cmd.command, powerW: cmd.powerW, error: st.error });
      return { ok: false, error: st.error };
    }
  }

  async function applySetpoint(target, value, source, { noGridCharge = false, releaseForFloor = false } = {}) {
    if (target !== 'gridSetpointW') return { ok: false, error: `${name}_target_not_supported:${target}` };
    const v = Number(value);
    if (!Number.isFinite(v)) return { ok: false, error: 'value_not_finite' };
    const changed = !st.target || st.target.setpointW !== v || st.target.noGridCharge !== (noGridCharge === true)
      || st.target.releaseForFloor !== (releaseForFloor === true);
    st.target = { setpointW: v, source, at: now(), monoAt: mono(), noGridCharge: noGridCharge === true, releaseForFloor: releaseForFloor === true };
    const opts = optsOf();
    if (!changed && st.lastStepMono != null && mono() - st.lastStepMono < opts.regulateEveryMs) return { ok: true, refreshed: true };
    return step(changed ? 'setpoint' : 'refresh');
  }

  async function tick() {
    if (halted()) return;
    const opts = optsOf();
    const fresh = st.target && mono() - st.target.monoAt <= opts.targetMaxAgeMs;
    if (!fresh) {
      if (st.target) st.target = null;
      if (st.owned) await doRelease(st.restoredAfterRestart ? 'restart' : 'target_expired');
      return;
    }
    if (st.lastStepMono != null && mono() - st.lastStepMono < opts.regulateEveryMs - 250) return;
    await step('tick');
  }

  async function release(reason = 'release') {
    st.target = null;
    return doRelease(reason);
  }

  function status() {
    return {
      actuator: name,
      owns: st.owned,
      target: st.target ? { setpointW: st.target.setpointW, source: st.target.source, at: st.target.at, noGridCharge: st.target.noGridCharge } : null,
      decision: st.decision,
      lastCommand: st.lastCmd,
      device: st.dev,
      error: st.error,
      writesToday: st.writes.count,
      enteredAt: st.enteredAt,
      releasedAt: st.releasedAt,
      saved: st.saved,
    };
  }

  return { applySetpoint, tick, release, status };
}
