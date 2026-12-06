// services/inverter/battery-actuator-host.js — bindet die Akku-Aktuatoren der Registry (battery-actuators.js) an
// schedule-eval.js: eine Instanz je emulate-Name (lazy), Schreibtor, Not-Halt, Takt, Freigabe, Status.
//
// Schreibtor (VCL-Vertrag v6 D.1, Legacy-Modus): jeder Aktuator schreibt über DAS Tor des Prozesses am eigenen Gerät
// `battery-<name>` (Ressource batteryControl, Stufe battery_grid, Rücknahme restoreBefore — den Rückkehrwert hält der
// Aktuator selbst, D.2). Vor dem Tor dieselben Bestandsprüfungen wie beim Sungrow-EMS (sungrow.js submitReg):
//   • C2: ungültige Konfiguration sperrt jeden Write — nur die Not-Halt-Rücknahme bei einem Herstellerprofil-Fehler
//     käme durch, und die sperrt das Tor (restoreBefore ist kein Literal).
//   • Not-Halt: kein Write außer der EINEN Rücknahme beim Eintritt (emergencyStop → release, Aktionsklasse
//     haltNeutralize in einem im Not-Halt zugelassenen Lauf). Danach kein Takt, kein Write.
// Lesen geht direkt an den Transport (kein Schreibweg).

import './actuators/index.js';
import {
  BUILTIN_EMULATE,
  batteryTelemetry,
  configuredBatteryActuators,
  listBatteryActuators,
  curtailmentChargeBlocked,
  feedInBlockedNow,
  getBatteryActuatorFactory,
} from './battery-actuators.js';
import { c2AllowsRelease, inverterReleaseState, modbusLegacySink, unwrapLegacyWrite } from '../gate/legacy.js';
import fs from 'node:fs';

import { atomicWriteControlState } from '../../control-state-io.js';
import { endpointKeyOf } from './sungrow.js';

/** Gerätename im Tor je Aktuator. */
export const batteryActuatorGateDevice = (name) => `battery-${name}`;

/** Richtlinie eines Aktuator-Punkts (jeder Punkt am Gerät `battery-<name>`). */
export function batteryActuatorPolicy(device) {
  return {
    class: 'battery_grid', resource: 'batteryControl', sink: device, targetKind: 'modbus',
    neutral: { kind: 'restoreBefore' },
  };
}

const WRITE_FNS = new Set(['mbWriteSingle', 'mbWriteMultiple']);
// Sungrow Min-/Max-SoC (13059/13058, Draht 13058/13057): DVhub schreibt sie nie (H-8) — auch kein Aktuator.
const SUNGROW_FORBIDDEN_WIRE = new Set([13057, 13058]);

/**
 * @param {{
 *   state: object, getCfg: () => object, transport: object, gate: object, pushLog?: Function,
 *   deviceGate?: () => (string|null), statePathFor?: ((name: string) => string|null)|null,
 *   now?: () => number, monoNow?: () => number,
 * }} o
 */
export function createBatteryActuatorHost({
  state, getCfg, transport, gate, pushLog = () => {}, deviceGate = () => null, statePathFor = null,
  now = Date.now, monoNow = () => performance.now(),
}) {
  const instances = new Map();   // name → { act, device, chain, releasing, points:Set, seq }
  const attachedSinks = new Set();
  let haltDoneFor = null;        // pausedAt, für den die eine Rücknahme schon lief

  const halted = () => state.ctrl?.discretionaryWritesPaused === true;
  const endpoint = (cfg) => {
    const v = cfg?.victron || {};
    return { host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs };
  };

  function makeStore(name, boundKey) {
    const file = typeof statePathFor === 'function' ? statePathFor(name) : null;
    if (!file) {
      let mem = null;
      return { load: () => mem, save: (o) => { mem = o; } };
    }
    return {
      load: () => {
        let v;
        try { v = JSON.parse(fs.readFileSync(file, 'utf8')); } catch (e) {
          if (e?.code !== 'ENOENT') pushLog('battery_actuator_store_unreadable', { actuator: name, error: e?.message || String(e) }, 'error');
          return null;
        }
        if (!v || typeof v !== 'object' || Array.isArray(v)) return null;
        // Nur an der Verbindung, an der DVhub übernommen hat (Adresswechsel → nichts zurückschreiben).
        if (v.endpointKey && v.endpointKey !== boundKey) return null;
        return v;
      },
      // Immer mit der Verbindung der Instanz (nicht der gerade eingestellten).
      save: (o) => atomicWriteControlState(file, { ...o, endpointKey: boundKey }),
    };
  }

  function instance(name) {
    let inst = instances.get(name);
    if (inst) return inst;
    const factory = getBatteryActuatorFactory(name);
    if (!factory) return null;
    const device = batteryActuatorGateDevice(name);
    // Eine Instanz gehört zu genau einer Verbindung (Codex f375e314): wechselt host/port/unitId, wird sie verworfen
    // (reconcile) und schreibt bis dahin nichts an die neue Adresse.
    const endpointKey = endpointKeyOf(getCfg()?.victron);
    inst = { name, device, endpointKey, chain: Promise.resolve(), releasing: null, points: new Set(), seq: 0, act: null, opSeq: 0 };
    // Senke je Gerätename genau einmal am Tor (eine neue Instanz nach Verbindungswechsel nutzt dieselbe).
    if (!attachedSinks.has(device)) { gate.attachSink(device, modbusLegacySink(transport)); attachedSinks.add(device); }

    async function submit({ point, value, source, fn, args, keepalive = false, restore = false } = {}) {
      const cfg = getCfg();
      if (typeof point !== 'string' || !point) throw new TypeError(`${name}: submit ohne point`);
      if (!WRITE_FNS.has(fn)) throw new TypeError(`${name}: unbekannte Schreibfunktion ${fn}`);
      const a0 = { ...endpoint(cfg), ...((Array.isArray(args) && args[0]) || {}) };
      if (cfg?.manufacturer === 'sungrow' && SUNGROW_FORBIDDEN_WIRE.has(Number(a0.address))) {
        throw new Error(`${name}: Sungrow-Register ${a0.address} (Min-/Max-SoC) schreibt DVhub nie (H-8)`);
      }
      if (endpointKeyOf(cfg?.victron) !== inst.endpointKey) {
        const err = new Error(`${name}: Verbindung geändert — kein Write an das neue Gerät mit Werten des alten`);
        err.code = 'endpoint_changed';
        throw err;
      }
      const isHalted = halted();
      const rel = inst.releasing;
      const ws = cfg?.writeSafety;
      if (ws && ws.ok === false && !(rel && isHalted && c2AllowsRelease(cfg))) {
        const err = new Error(`config_unsafe_${ws.reason || 'config_invalid'}`);
        err.code = 'config_unsafe';
        throw err;
      }
      if (isHalted && !(rel && rel.run)) {
        const err = new Error('emergency_stop_active');
        err.code = 'emergency_stop_active';
        throw err;
      }
      if (!inst.points.has(point)) {
        inst.points.add(point);
        gate.setDevicePolicies(device, Object.fromEntries([...inst.points].map((p) => [p, batteryActuatorPolicy(device)])));
      }
      gate.setRelease(device, inverterReleaseState(cfg));
      const v = Number(value);
      // Klasse: im Not-Halt nur die eine Rücknahme (haltNeutralize im zugelassenen Lauf); sonst Rückstellung auf den
      // Kundenwert (Freigabe des Hosts oder restore-Markierung des Aktuators) als autoRestore, Lebenszeichen, Befehl.
      const restoring = rel != null || restore === true;
      const action = restoring ? (isHalted ? 'haltNeutralize' : 'autoRestore') : (keepalive ? 'keepalive' : 'command');
      const kind = restoring ? (isHalted ? 'neutralize' : 'restore') : (keepalive ? 'keepalive' : 'write');
      inst.opSeq += 1;
      const op = {
        device, point, value: Number.isFinite(v) ? v : 0, source: source || name, kind, action,
        lease: null, constraints: { set: {}, caps: {}, enforcedBy: [] }, validUntilMs: null,
        tick: { loop: rel && isHalted ? 'event' : 'eval', seq: inst.opSeq }, step: 0,
        legacy: { sink: device, fn, args: [a0] },
      };
      const res = await gate.submit(op, rel?.run ? { run: rel.run } : undefined);
      return unwrapLegacyWrite(res, op);
    }

    const deps = {
      getCfg,
      now,
      monoNow,
      pushLog,
      read: async (fc, address, count = 1, unitId) => {
        const cfg = getCfg();
        const e = endpoint(cfg);
        if (typeof transport?.mbRequest !== 'function') throw new Error('kein Modbus-Transport');
        return transport.mbRequest({ fc: Number(fc), ...e, ...(unitId != null ? { unitId } : {}), address: Number(address), quantity: Number(count) });
      },
      write: (fc, address, words, unitId) => {
        const ws = Array.isArray(words) ? words.map((w) => Number(w) & 0xffff) : [Number(words) & 0xffff];
        const multi = Number(fc) === 16;
        if (!multi && ws.length !== 1) throw new Error(`${name}: FC 6 schreibt genau ein Register`);
        const a = { address: Number(address), ...(unitId != null ? { unitId } : {}) };
        return submit({
          point: `reg${address}`, value: ws[0], source: name,
          fn: multi ? 'mbWriteMultiple' : 'mbWriteSingle', args: [multi ? { ...a, values: ws } : { ...a, value: ws[0] }],
        });
      },
      submit,
      isHalted: halted,
      telemetry: (opts = {}) => batteryTelemetry(state, getCfg(), { now: now(), maxAgeMs: opts.telemetryMaxAgeMs }),
      feedInBlocked: () => feedInBlockedNow(state),
      chargeBlocked: () => curtailmentChargeBlocked(state, now()),
      store: makeStore(name, endpointKey),
    };
    inst.act = factory(deps);
    instances.set(name, inst);
    return inst;
  }

  // Je Aktuator nacheinander: Takt, Sollwert und Freigabe überlappen nie (die Rücknahme-Marke gilt genau für sie).
  function serial(inst, fn) {
    const run = inst.chain.then(fn, fn);
    inst.chain = run.then(() => undefined, () => undefined);
    return run;
  }

  function releaseWith(inst, reason) {
    return serial(inst, async () => {
      const isHalted = halted();
      inst.releasing = {
        reason,
        run: isHalted ? gate.admitLegacyRun(inst.device, { inHalt: 'battery_actuator_release' }) : null,
      };
      try {
        return (await inst.act.release(reason)) ?? { ok: true };
      } catch (e) {
        return { ok: false, error: e?.message || String(e) };
      } finally {
        inst.releasing = null;
      }
    });
  }

  function publish() {
    if (!state.ctrl) return;
    const out = {};
    for (const [n, inst] of instances) {
      try { out[n] = inst.act.status(); } catch (e) { out[n] = { actuator: n, error: e?.message || String(e) }; }
    }
    state.ctrl.batteryActuators = instances.size ? out : null;
  }

  /**
   * Instanzen mit der Config abgleichen (Codex f375e314): Verbindung gewechselt → ohne Write verwerfen; nicht mehr
   * konfiguriert (Ziel aus, anderer emulate-Name) → `retired`, regelt nicht mehr und gibt im nächsten Takt frei.
   */
  function reconcile() {
    const cfg = getCfg();
    const key = endpointKeyOf(cfg?.victron);
    const wanted = new Set(configuredBatteryActuators(cfg));
    for (const [n, inst] of instances) {
      if (inst.endpointKey !== key) {
        try { inst.act.abandon?.('endpoint_changed'); } catch { /* nur Speicher */ }
        instances.delete(n);
        continue;
      }
      inst.retired = !wanted.has(n);
    }
  }

  /** Hat die Registry diesen Namen (nicht 'sungrow-ems')? */
  function supports(name) {
    return typeof name === 'string' && !BUILTIN_EMULATE.has(name) && getBatteryActuatorFactory(name) != null;
  }

  /** Sollwert aus applyControlTarget (alle Tore davor durchlaufen). */
  function applySetpoint(name, target, value, source, opts = {}) {
    reconcile();
    const inst = instance(name);
    if (!inst) return Promise.resolve({ ok: false, error: `unsupported emulate: ${name}` });
    inst.seq += 1;
    return serial(inst, async () => {
      try {
        if (halted()) return { ok: false, blocked: true, error: 'emergency_stop_active' };
        return (await inst.act.applySetpoint(target, value, source, opts)) ?? { ok: false, error: `${name}: keine Antwort` };
      } catch (e) {
        return { ok: false, error: e?.message || String(e) };
      } finally { publish(); }
    });
  }

  /** Zähler angenommener Sollwerte je Aktuator (für revoke unlessAcceptedAfter). */
  const acceptSeq = (name) => instances.get(name)?.seq ?? 0;

  /**
   * Ein Tor in applyControlTarget hat den Sollwert abgelehnt (z. B. Netzladen nicht erlaubt): der Aktuator gibt frei
   * — außer ein neuerer Sollwert kam inzwischen an. Im Not-Halt nichts (die eine Rücknahme macht emergencyStop).
   */
  async function revoke(name, reason, { unlessAcceptedAfter = null } = {}) {
    reconcile();
    const inst = instances.get(name);
    if (!inst || halted()) return { ok: true, skipped: true };
    if (unlessAcceptedAfter != null && inst.seq > unlessAcceptedAfter) return { ok: true, skipped: true, reason: 'newer_setpoint' };
    const gateErr = deviceGate();
    if (gateErr) return { ok: false, skipped: true, error: gateErr }; // nicht (sicher) erkanntes Gerät: kein Write
    const r = await releaseWith(inst, `rejected:${reason}`);
    publish();
    return { ...r, revoked: true };
  }

  /**
   * Besitz aus einem früheren Lauf, dessen Aktuator jetzt nicht mehr konfiguriert ist (Config bei ausgeschaltetem
   * DVhub geändert; Prüfung akku-sammel P3). Gleicher Hersteller (nur die Akku-Steuerung ist aus) → Instanz anlegen,
   * sie ist `retired` und gibt im Takt frei. Anderer Hersteller → womöglich ein anderes Gerät an derselben Adresse:
   * keine fremden Register schreiben, einmal melden (Regel 6). Die meisten Geräte fallen selbst zurück.
   */
  const orphanLogged = new Set();
  function adoptOrphans(cfg) {
    if (typeof statePathFor !== 'function') return;
    const wanted = new Set(configuredBatteryActuators(cfg));
    const key = endpointKeyOf(cfg?.victron);
    for (const n of listBatteryActuators()) {
      if (wanted.has(n) || instances.has(n)) continue;
      const file = statePathFor(n);
      let v;
      try { v = file ? JSON.parse(fs.readFileSync(file, 'utf8')) : null; } catch { v = null; }
      // owns: battery-core (beide Treiberverträge), owned: Regler (battery-actuators.js)
      if (!v || typeof v !== 'object' || (v.owns !== true && v.owned !== true && !v.pendingRestore)) continue;
      if (cfg?.manufacturer === n && (!v.endpointKey || v.endpointKey === key)) { instance(n); continue; }
      if (orphanLogged.has(n)) continue;
      orphanLogged.add(n);
      pushLog('battery_actuator_orphan', {
        actuator: n, endpointKey: v.endpointKey || null,
        text: `DVhub hatte den Akku über „${n}“ gesteuert, das Profil ist jetzt ein anderes. DVhub schreibt keine Register `
          + 'eines anderen Herstellers. Bitte am Gerät prüfen, ob es wieder selbst regelt (Hersteller-App).',
      }, 'warn');
    }
  }

  /** Takt (schedule-eval, wie der Sungrow-EMS): Regeln, Lebenszeichen, Freigabe abgelaufener Sollwerte. */
  async function tick() {
    if (halted()) { publish(); return; }
    reconcile();
    // Auch Aktuatoren ohne bisherigen Sollwert anlegen: nach einem Neustart mit Besitz stellt erst ihr Takt zurück.
    for (const n of configuredBatteryActuators(getCfg())) instance(n);
    adoptOrphans(getCfg());
    reconcile();
    const gateErr = deviceGate();
    for (const inst of [...instances.values()]) {
      if (gateErr) continue; // nicht (sicher) erkanntes Gerät: kein Write
      if (inst.retired) {
        // Nicht mehr konfiguriert: nicht regeln, nur freigeben; danach (oder ohne Besitz) verwerfen.
        const r = await releaseWith(inst, 'deconfigured');
        if (r?.ok !== false && inst.act.status()?.owns !== true) instances.delete(inst.name);
        continue;
      }
      await serial(inst, async () => {
        if (halted()) return;
        try { await inst.act.tick(); } catch (e) { pushLog('battery_actuator_tick_error', { actuator: inst.name, error: e?.message || String(e) }, 'warn'); }
      });
    }
    publish();
  }

  /**
   * Not-Halt-Eintritt („als ob die Kiste aus ist“): jeder Aktuator gibt EINMAL frei (nur was DVhub gesetzt hat),
   * danach schreibt keiner mehr. Nicht erkanntes Gerät → nichts senden, ehrlich melden.
   */
  async function emergencyStop() {
    const pausedAt = Number(state.ctrl?.pausedAt) || 0;
    if (haltDoneFor === pausedAt) return { ok: true, skipped: true, reason: 'already_done' };
    haltDoneFor = pausedAt;
    reconcile();
    for (const n of configuredBatteryActuators(getCfg())) instance(n);
    if (!instances.size) return { ok: true, skipped: true, reason: 'none' };
    const results = {};
    const gateErr = deviceGate();
    let ok = true;
    for (const inst of instances.values()) {
      if (gateErr) {
        const owns = inst.act.status()?.owns === true;
        results[inst.name] = owns ? { ok: false, sent: false, error: gateErr } : { ok: true, skipped: true, reason: 'not_owned' };
        if (owns) ok = false;
        continue;
      }
      const r = await releaseWith(inst, 'emergency_stop');
      results[inst.name] = r;
      if (r?.ok === false) ok = false;
    }
    publish();
    return ok ? { ok: true, actuators: results } : { ok: false, error: Object.entries(results).filter(([, r]) => r?.ok === false).map(([n, r]) => `${n}: ${r.error}`).join('; '), actuators: results };
  }

  /** Geordnetes Beenden (server.js): jeder Aktuator gibt frei, solange der Transport noch lebt. */
  async function releaseAll(reason = 'shutdown') {
    const out = {};
    reconcile();
    const gateErr = deviceGate();
    for (const inst of instances.values()) {
      if (halted()) { out[inst.name] = { ok: true, skipped: true, reason: 'emergency_stop_active' }; continue; }
      if (gateErr) { out[inst.name] = { ok: false, skipped: true, error: gateErr }; continue; }
      out[inst.name] = await releaseWith(inst, reason);
    }
    publish();
    return out;
  }

  function status() {
    publish();
    return state.ctrl?.batteryActuators ?? null;
  }

  return { supports, applySetpoint, acceptSeq, revoke, tick, emergencyStop, releaseAll, status, instance: (n) => instance(n)?.act ?? null };
}
