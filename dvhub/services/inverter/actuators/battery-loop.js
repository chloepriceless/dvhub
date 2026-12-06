// services/inverter/actuators/battery-loop.js — gemeinsamer Netzpunkt-Regler der Akku-Aktuatoren Huawei SUN2000,
// SolarEdge StorEdge und Kostal PLENTICORE (Vertrag: services/inverter/battery-actuators.js).
//
// Bildet den Netz-Sollwert wie der Sungrow-EMS nach (services/inverter/sungrow.js): Der Regler liest am Gerät selbst
// Netz (Gerätezähler), Akku-Leistung, PV und SoC über die Lesepunkte des Herstellerprofils, rechnet mit derselben
// Entscheidung wie Sungrow (decideEmsCommand: P = Akku + k · (Soll − Netz), Grenzen für Netzladen/Einspeisung) einen
// Befehl und gibt ihn an den Hersteller-Treiber (driver), der ihn in die Register seines offiziellen Protokolls
// übersetzt. Jeder Write geht über deps.submit (Schreibtor) und wird zurückgelesen.
//
// Befehle an den Treiber (cmd.kind):
//   self       Gerät regelt selbst (Eigenverbrauch des Herstellers) — nur Treiber, die das ohne Konfig-Write können
//   idle       Akku steht (weder laden noch entladen) — Sollwert gehalten, aber |P| < minPowerW
//   charge     Akku lädt powerW; gridCharge = Netzladen gewollt (Sollwert > 0, kein noGridCharge)
//   discharge  Akku entlädt powerW; toGrid = Einspeisung aus dem Akku gewollt (Sollwert < 0, kein dischargeLoadOnly)
//
// Besitz (owns): DVhub hat das Gerät in seinen Steuerzustand gebracht (Treiber prepare). Solange es besitzt, nimmt
// release() genau das zurück, was DVhub selbst gesetzt hat (H-8), und stellt gesicherte Kundenwerte wieder her. Besitz
// und gesicherte Werte stehen in deps.store ({ load, save }, vom Rahmen) bzw. deps.statePath, damit ein Neustart sie
// nicht vergisst. Writes der Freigabe tragen `restore: true` (Torklasse autoRestore bzw. im Not-Halt haltNeutralize).
//
// Messwerte: deps.telemetry() des Rahmens (frische Poller-Werte, wie Sungrow), sonst liest der Regler die Lesepunkte
// des Profils selbst am Gerät. Einspeise- und Ladesperre kommen aus deps.feedInBlocked()/deps.chargeBlocked().
//
// Not-Halt („als ob die Kiste aus ist“, services/emergency-stop/policy.js): kein Regel-Write mehr. Beim Eintritt nimmt
// der Regler seine eigenen Vorgaben genau EINMAL zurück — über release(), das der Rahmen beim Eintritt aufruft —,
// danach nichts mehr, auch kein Herzschlag (tick und applySetpoint schreiben im Not-Halt nie).

import fs from 'node:fs';
import path from 'node:path';

import { decideEmsCommand } from '../sungrow.js';
import { readPointValue, awaitsSunspec } from '../point-read.js';
import { evaluateIdentify, identifyQuantity } from '../register-identify.js';
import { notHaltActive } from '../../emergency-stop/policy.js';

export const BATTERY_TARGETS = Object.freeze(['gridSetpointW', 'chargeCurrentA', 'minSocPct', 'maxDischargeW']);

// Grundwerte des Reglers; die Treiber überschreiben, was ihr Gerät verlangt, das Profil (controlWrite.gridSetpointW.
// batteryLoop) überschreibt beides.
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

const NUM_KEYS = Object.keys(LOOP_DEFAULTS);

/** Wirksame Regler-Einstellungen: Grundwerte ← Treiber ← Profil (nur endliche Zahlen ≥ 0). */
export function resolveLoopOptions(conf, driverDefaults = {}) {
  const out = { ...LOOP_DEFAULTS, ...driverDefaults };
  const o = conf?.batteryLoop && typeof conf.batteryLoop === 'object' ? conf.batteryLoop : {};
  for (const k of Object.keys(o)) {
    if (k.startsWith('_')) continue;
    const v = Number(o[k]);
    if (NUM_KEYS.includes(k) || Object.hasOwn(driverDefaults, k)) {
      if (o[k] === null) out[k] = null;
      else if (Number.isFinite(v) && v >= 0) out[k] = v;
    }
  }
  out.gain = Math.min(1, Math.max(0.1, Number(out.gain) || LOOP_DEFAULTS.gain));
  out.regulateEveryMs = Math.max(1000, Number(out.regulateEveryMs) || LOOP_DEFAULTS.regulateEveryMs);
  return out;
}

/**
 * 32-bit-Wortreihenfolge am Gerät aus einem bekannten Wert ermitteln, wenn das offizielle Dokument sie nicht nennt:
 * genau eine der beiden Lesarten muss plausibel sein, sonst null (dann schreibt DVhub nichts).
 * @param {number[]} regs zwei Register
 * @param {(regs: number[], order: 'be'|'le') => number|null} decode
 * @param {(v: number) => boolean} plausible
 */
export function detectWordOrder(regs, decode, plausible) {
  if (!Array.isArray(regs) || regs.length < 2) return null;
  const ok = (order) => { const v = decode(regs, order); return v != null && Number.isFinite(v) && plausible(v); };
  const be = ok('be');
  const le = ok('le');
  if (be === le) return null;
  return be ? 'be' : 'le';
}

/** U32/I32 aus zwei Registern in der gegebenen Wortreihenfolge. */
export function decode32(regs, order = 'be', signed = false) {
  if (!Array.isArray(regs) || regs.length < 2) return null;
  const hi = order === 'le' ? regs[1] : regs[0];
  const lo = order === 'le' ? regs[0] : regs[1];
  let v = ((Number(hi) & 0xffff) * 0x10000) + (Number(lo) & 0xffff);
  if (signed && v > 0x7fffffff) v -= 0x100000000;
  return v;
}

/** U32/I32 in zwei Register in der gegebenen Wortreihenfolge. */
export function encode32(value, order = 'be') {
  const n = Math.round(Number(value));
  if (!Number.isFinite(n)) throw new Error('invalid 32-bit write value');
  const u = n < 0 ? n + 0x100000000 : n;
  if (u < 0 || u > 0xffffffff) throw new Error(`32-bit write value out of range: ${value}`);
  const words = [Math.floor(u / 0x10000) & 0xffff, u & 0xffff];
  return order === 'le' ? words.reverse() : words;
}

function codedError(code, message, extra = {}) {
  const e = new Error(message || code);
  e.code = code;
  Object.assign(e, extra);
  return e;
}

const fin = (v) => v != null && v !== '' && Number.isFinite(Number(v));

/**
 * Regler + Besitz + Not-Halt für einen Hersteller-Treiber.
 *
 * driver: {
 *   name,                                   Profilname (controlWrite.gridSetpointW.emulate)
 *   defaults,                               Regler-Grundwerte des Geräts (resolveLoopOptions)
 *   selfNative,                             true: kind 'self' ohne Konfig-Write möglich (Band nutzbar)
 *   async prepare(ctx) → { ok } | { ok:false, blocked:true, error }   Vorbedingungen lesen, Steuerzustand herstellen
 *   async apply(cmd, ctx, { prev, renew })  Befehl schreiben (nur Geändertes; renew = Herzschlag/Zeitfenster fällig)
 *   async release(ctx, { reason, halt })    zurück in den Eigenverbrauch, eigene Konfig-Writes zurück (halt = Not-Halt)
 *   async inspect(ctx, { cmd }) → 'ours' | 'neutral' | 'foreign'   optional: steht das Gerät noch in DVhubs Betrieb?
 *                                           vor jeder Freigabe und im Besitz alle deviceRecheckMs gelesen
 *   async cleanup(ctx, { state })           optional: nicht (mehr) DVhubs Betrieb — nur von DVhub gesetzte Hilfsregister
 *                                           zurück, nie den Akku-Betrieb
 *   async limits(ctx) → { maxChargeW, maxDischargeW }   optional; sonst Profilpunkte deviceMax*
 * }
 */
export function createBatteryLoopActuator({ driver, deps }) {
  const {
    getCfg, read, submit, pushLog = () => {}, now = () => Date.now(), statePath = null,
  } = deps || {};
  if (typeof getCfg !== 'function' || typeof read !== 'function' || typeof submit !== 'function') {
    throw new Error(`${driver?.name}: deps getCfg/read/submit fehlen`);
  }
  const isHalted = () => (typeof deps.isHalted === 'function' ? deps.isHalted() === true : notHaltActive() === true);
  // Abstände monoton (Systemzeit-Sprung verkürzt/verlängert nichts); Wanduhr nur für Tageszähler und Status.
  const mono = typeof deps.monoNow === 'function' ? deps.monoNow : now;
  const store = deps.store && typeof deps.store.load === 'function' && typeof deps.store.save === 'function' ? deps.store : null;
  const name = driver.name;
  let restoring = false; // Freigabe läuft: Writes sind Rückstellungen (restore), im Not-Halt die eine Rücknahme

  const st = {
    target: null, // { value, source, at, opts }
    owns: false,
    saved: {}, // vom Treiber gesicherte Kundenwerte (Neustart-fest)
    budget: { day: null, n: 0 }, // Konfig-Writes je Tag (Treiber zählt über ctx.countConfigWrite)
    cmd: null, // zuletzt geschriebener Befehl
    lastRegulateAt: -Infinity, // monoton
    lastRenewAt: -Infinity,
    limits: null,
    limitsAt: -Infinity,
    identifiedAt: -Infinity,
    checkedAt: -Infinity, // letzte Prüfung „noch DVhubs Betrieb?“ im Besitz (monoton)
    identified: null,
    haltDone: false,
    error: null,
    blockedReason: null,
    lastDecision: null,
    telemetry: null,
    writes: 0,
    readbacks: 0,
    updatedAt: null,
  };

  // --- Persistenz (Besitz + gesicherte Werte) ----------------------------------------------------------------
  function loadPersisted() {
    if (!store && !statePath) return;
    try {
      const j = store ? store.load() : JSON.parse(fs.readFileSync(statePath, 'utf8'));
      if (j && j.actuator === name) {
        st.owns = j.owns === true;
        st.saved = j.saved && typeof j.saved === 'object' ? j.saved : {};
        if (j.budget && typeof j.budget === 'object') st.budget = { day: j.budget.day ?? null, n: Number(j.budget.n) || 0 };
      }
    } catch { /* keine Datei = nichts im Besitz */ }
  }
  // false = nicht gespeichert (dann übernimmt DVhub nicht: ohne Sicherung kein Rückweg nach einem Neustart).
  function persist() {
    if (!store && !statePath) return true;
    try {
      const data = { actuator: name, owns: st.owns, saved: st.saved, budget: st.budget, at: now() };
      if (store) { store.save(data); return true; }
      fs.mkdirSync(path.dirname(statePath), { recursive: true });
      const tmp = `${statePath}.tmp`;
      fs.writeFileSync(tmp, JSON.stringify(data));
      fs.renameSync(tmp, statePath);
      return true;
    } catch (e) {
      pushLog(`${logPrefix()}_state_write_error`, { error: e.message }, 'error');
      return false;
    }
  }
  const logPrefix = () => `battery_${name.replace(/-/g, '_')}`;
  loadPersisted();
  if (st.owns) pushLog(`${logPrefix()}_owned_after_restart`, { saved: Object.keys(st.saved) }, 'warn');

  function conf() {
    const c = getCfg()?.controlWrite?.gridSetpointW;
    return c?.enabled === true && c.emulate === name ? c : null;
  }
  function endpoint(cfg) {
    const v = cfg?.victron || {};
    return { host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs };
  }

  // Serielle Ausführung: tick, applySetpoint und release greifen nie gleichzeitig aufs Gerät.
  let chain = Promise.resolve();
  function serial(fn) {
    const p = chain.then(() => fn());
    chain = p.catch(() => {});
    return p;
  }

  // --- Lesen / Schreiben ------------------------------------------------------------------------------------
  async function readRegs(address, count, fc = 3) {
    const cfg = getCfg();
    const regs = await read(fc, address, count, cfg?.victron?.unitId);
    if (!Array.isArray(regs) || regs.length < count) throw codedError('read_error', `Lesen @${address}: unvollständige Antwort`);
    return regs.map((r) => Number(r) & 0xffff);
  }

  /**
   * Ein Register (oder ein 32-bit-Paar) über das Tor schreiben und zurücklesen.
   * spec: { point, address, words, value, verify?(regs) → bool, keepalive? }
   * Im Not-Halt nur während der Freigabe (die eine Rücknahme). Ungültige Config (writeSafety) sperrt jeden Regel-Write.
   */
  async function writeReg(spec) {
    const { point, address, words, keepalive = false } = spec;
    if (isHalted() && !restoring) throw codedError('emergency_stop_active', 'emergency_stop_active');
    const cfg = getCfg();
    if (cfg?.writeSafety?.ok === false && !restoring) {
      throw codedError('config_unsafe', `config_unsafe_${cfg.writeSafety.reason || 'config_invalid'}`);
    }
    if (!Array.isArray(words) || words.length < 1 || words.length > 2) throw new Error(`${point}: ungültige Wortzahl`);
    const fc = words.length === 1 && spec.fc !== 16 ? 6 : 16;
    const ep = endpoint(cfg);
    const args = fc === 16 ? { ...ep, address, values: words.map((w) => w & 0xffff) } : { ...ep, address, value: words[0] & 0xffff };
    const value = fin(spec.value) ? Number(spec.value) : words[0];
    try {
      await submit({
        point, value, source: name, fn: fc === 16 ? 'mbWriteMultiple' : 'mbWriteSingle', args: [args],
        ...(restoring ? { restore: true } : (keepalive ? { keepalive: true } : {})),
      });
    } catch (e) {
      if (e && typeof e === 'object') { e.batteryPoint ??= point; e.batteryAddress ??= address; e.batteryValue ??= value; }
      throw e;
    }
    st.writes += 1;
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

  function dayKey() {
    const d = new Date(now());
    return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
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
      log: (event, data, level) => pushLog(`${logPrefix()}_${event}`, data, level),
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

  // --- Gerätekennung (identify, wie das Profil) --------------------------------------------------------------
  async function ensureIdentified(cfg, opts) {
    const idc = cfg?.identify;
    if (!idc || idc.requiredForWrites !== true || idc.kind !== 'register') return { ok: true };
    if (st.identified === true && mono() - st.identifiedAt < opts.identifyEveryMs) return { ok: true };
    const regs = await readRegs(Number(idc.address), identifyQuantity(idc), Number(idc.fc ?? 3));
    const r = evaluateIdentify(idc, regs);
    st.identified = r.supported === true;
    st.identifiedAt = mono();
    if (!st.identified) return { ok: false, blocked: true, error: `device_not_identified (${r.idText ?? r.idRaw ?? '?'})` };
    return { ok: true };
  }

  // --- Telemetrie am Gerät (Profil-Lesepunkte, DVhub-Vorzeichen: Netz + = Bezug, Akku + = Laden) -------------
  async function readPoint(pconf) {
    if (!pconf || pconf.enabled === false || awaitsSunspec(pconf)) return null;
    if (pconf.derive) return null;
    return readPointValue(pconf, (c) => read(Number(c.fc ?? 3), c.address, c.quantity, c.unitId));
  }
  async function telemetry(cfg, opts) {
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
    const gridW = await readPoint(cfg.meter);
    const batteryW = await readPoint(cfg.points?.batteryPowerW);
    const pvW = await readPoint(cfg.points?.pvPowerW);
    let socPct;
    try { socPct = await readPoint(cfg.points?.soc); } catch { socPct = null; }
    const loadW = fin(gridW) && fin(batteryW) && fin(pvW) ? Number(pvW) + Number(gridW) - Number(batteryW) : null;
    st.telemetry = { gridW, batteryW, pvW, loadW, socPct, at: now(), source: 'device' };
    return st.telemetry;
  }
  async function ensureLimits(cfg, opts, ctx) {
    if (st.limits && mono() - st.limitsAt < opts.limitsEveryMs) return st.limits;
    let l;
    if (typeof driver.limits === 'function') l = await driver.limits(ctx);
    else {
      l = {
        maxChargeW: await readPoint(cfg.points?.deviceMaxChargeW),
        maxDischargeW: await readPoint(cfg.points?.deviceMaxDischargeW),
      };
    }
    // Gerätegrenze, gedeckelt durch die Profil-Obergrenze und die Akku-Grenzen der Anlage (optimizer.maxCharge/
    // DischargeW). Ohne Gerätegrenze gilt die kleinste bekannte Grenze.
    const cap = (v, cfgW) => {
      const c = [v, opts.maxPowerW, cfgW].filter((x) => fin(x) && Number(x) > 0).map(Number);
      return c.length ? Math.min(...c) : null;
    };
    st.limits = {
      maxChargeW: cap(l?.maxChargeW, cfg?.optimizer?.maxChargeW),
      maxDischargeW: cap(l?.maxDischargeW, cfg?.optimizer?.maxDischargeW),
    };
    st.limitsAt = mono();
    return st.limits;
  }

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

  // --- Zurück an das Gerät ------------------------------------------------------------------------------------
  // Steht das Gerät noch in DVhubs Betrieb? driver.inspect → 'ours' | 'neutral' (selbst zurückgefallen) | 'foreign'
  // (App/anderes EMS hat übernommen). Ohne inspect gilt 'ours'.
  async function inspect(ctx) {
    return typeof driver.inspect === 'function' ? driver.inspect(ctx, { cmd: st.cmd }) : 'ours';
  }
  // Besitz endet ohne Rückstell-Write des Akku-Betriebs. Bei 'neutral' und 'foreign' räumt der Treiber nur Register auf, die DVhub selbst gesetzt hat (H-8), nie den
  // Akku-Betrieb. Scheitert das Aufräumen, bleibt der Besitz samt Sicherung (nächster Versuch).
  async function dropOwnership(ctx, cls, reason) {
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

  async function releaseInternal(reason, { halt = false, keepTarget = false, skipInspect = false } = {}) {
    const cfg = getCfg();
    const opts = resolveLoopOptions(conf() || cfg?.controlWrite?.gridSetpointW, driver.defaults);
    if (!keepTarget) st.target = null;
    if (!st.owns) { st.cmd = null; return { ok: true, skipped: true, reason: 'not_owned' }; }
    const ctx = ctxOf(cfg, opts);
    try {
      // Vorher neu lesen: nur DVhubs eigener Betrieb wird zurückgestellt (nicht beim Abbruch des eigenen Eintritts).
      const cls = skipInspect ? 'ours' : await inspect(ctx);
      if (cls !== 'ours') {
        await dropOwnership(ctx, cls, reason);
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

  // Not-Halt: einmal zurücknehmen (nur, was DVhub besitzt), danach nichts. Ergebnis der Rücknahme selbst.
  async function haltPass() {
    st.haltDone = true;
    st.target = null;
    const r = await releaseInternal('emergency_stop', { halt: true });
    return { ...r, halt: true };
  }

  async function rollbackEntry(err) {
    const r = await releaseInternal('entry_failed', { keepTarget: true, skipInspect: true });
    if (!r.ok) st.checkedAt = -Infinity;
    pushLog(`${logPrefix()}_entry_rolled_back`, { error: err?.message ?? null, released: r.ok === true }, 'warn');
  }

  // --- Ein Regelschritt ---------------------------------------------------------------------------------------
  async function step(reason) {
    const cfg = getCfg();
    const c = conf();
    if (!c) return { ok: true, idle: true };
    const opts = resolveLoopOptions(c, driver.defaults);
    if (!st.target) return st.owns ? releaseInternal('no_target') : { ok: true, idle: true };
    if (mono() - st.target.monoAt > opts.targetMaxAgeMs) {
      pushLog(`${logPrefix()}_target_expired`, { ageMs: mono() - st.target.monoAt });
      return releaseInternal('target_expired');
    }
    // Entlade-Boden mit unbekanntem SoC (releaseForFloor, wie Sungrow Absicherung C): an das Gerät zurück.
    if (st.target.opts?.releaseForFloor === true) {
      st.target = null;
      return st.owns ? releaseInternal('soc_floor_unknown') : { ok: true, idle: true, reason: 'soc_floor_unknown' };
    }
    const ctx = ctxOf(cfg, opts);
    st.lastRegulateAt = mono();
    // Messwerte: ohne sie keine Zwangsvorgabe — das Gerät regelt selbst (bzw. bekommt es zurück), bis sie wieder da sind.
    let t = null;
    let readErr = null;
    try {
      t = await telemetry(cfg, opts);
    } catch (e) {
      readErr = e;
      ctx.log('read_error', { error: e.message }, 'warn');
    }
    const s = Number(st.target.value);
    const topts = { ...(st.target.opts || {}) };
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
      let limits;
      try {
        limits = await ensureLimits(cfg, opts, ctx);
      } catch (e) {
        // Grenzen nicht bestimmbar: ohne Besitz gar nicht erst eintreten (Grund melden), im Besitz regelt das Gerät selbst.
        if (!st.owns && e?.code === 'blocked') {
          st.blockedReason = e.message;
          setError(e);
          ctx.log('blocked', { error: e.message }, 'warn');
          return { ok: false, blocked: true, error: e.message };
        }
        limits = { maxChargeW: null, maxDischargeW: null };
      }
      decision = decideEmsCommand({
        setpointW: s, gridImportW: t.gridW, batteryW: t.batteryW, pvW: t.pvW, loadW: t.loadW,
        maxChargeW: limits.maxChargeW, maxDischargeW: limits.maxDischargeW,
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
        const r = await releaseInternal(`self_${decision.reason}`, { keepTarget: true });
        if (readErr) setError(readErr);
        return readErr ? readFail() : r;
      }
      st.cmd = null; setError(readErr);
      return readErr ? readFail() : { ok: true, idle: true, reason: decision.reason };
    }
    // Noch nicht im Besitz und das Gerät soll selbst regeln: nichts zu tun.
    if (!st.owns && cmd.kind === 'self') {
      st.cmd = null; setError(readErr);
      return readErr ? readFail() : { ok: true, idle: true, reason: cmd.reason };
    }
    try {
      if (!st.owns) {
        const idr = await ensureIdentified(cfg, opts);
        if (!idr.ok) { st.blockedReason = idr.error; setError(codedError('blocked', idr.error)); return idr; }
        let pr;
        try {
          pr = await driver.prepare(ctx);
        } catch (e) {
          // Eintritt abgebrochen (Write gescheitert, Rücklesen falsch): sofort zurück, was DVhub schon gesetzt hat oder
          // gesetzt haben kann. Gelingt das nicht, bleibt der Besitz und der nächste Schritt prüft das Gerät sofort.
          if (st.owns) await rollbackEntry(e);
          throw e;
        }
        if (!pr?.ok) {
          if (st.owns) await rollbackEntry(null);
          st.blockedReason = pr?.error || 'prepare_failed';
          setError(codedError('blocked', st.blockedReason));
          ctx.log('blocked', { error: st.blockedReason }, 'warn');
          return { ok: false, blocked: pr?.blocked === true, error: st.blockedReason };
        }
        ctx.claim();
        st.checkedAt = mono();
        st.blockedReason = null;
        ctx.log('takeover', { reason });
      }
      else if (mono() - st.checkedAt >= opts.deviceRecheckMs) {
        // Im Besitz regelmäßig nachsehen, ob das Gerät noch in DVhubs Betrieb steht (App, anderes EMS, Rückfall).
        st.checkedAt = mono();
        const cls = await inspect(ctx);
        if (cls !== 'ours') {
          await dropOwnership(ctx, cls, 'device_left');
          if (cls === 'foreign') { st.blockedReason = `${name}_foreign_control`; setError(codedError('blocked', st.blockedReason)); return { ok: false, blocked: true, error: st.blockedReason }; }
          return { ok: true, idle: true, reason: 'device_fell_back' };
        }
      }
      const renew = mono() - st.lastRenewAt >= opts.renewEveryMs;
      if (sameCmd(cmd, st.cmd, opts.stepW) && !renew) { setError(readErr); return readErr ? readFail() : { ok: true, unchanged: true }; }
      await driver.apply(cmd, ctx, { prev: st.cmd, renew });
      if (!sameCmd(cmd, st.cmd, 1)) ctx.log('command', { kind: cmd.kind, powerW: cmd.powerW ?? null, reason: cmd.reason, setpointW: s, gridW: t?.gridW ?? null, batteryW: t?.batteryW ?? null });
      st.cmd = cmd;
      if (renew) st.lastRenewAt = mono();
      setError(readErr);
      return readErr ? readFail() : { ok: true };
    } catch (e) {
      setError(e);
      if (e?.code === 'emergency_stop_active') return { ok: false, blocked: true, error: 'emergency_stop_active' };
      // Unbekannter Zustand am Gerät: Befehl beim nächsten Schritt vollständig neu schreiben.
      st.cmd = null;
      ctx.log('write_error', { error: e.message, point: e.batteryPoint ?? null, address: e.batteryAddress ?? null, value: e.batteryValue ?? null }, 'error');
      return { ok: false, error: e.message };
    }
  }

  // --- Vertrag ------------------------------------------------------------------------------------------------
  function applySetpoint(target, value, source, opts = {}) {
    return serial(async () => {
      if (target !== 'gridSetpointW') {
        // Ladestrom, Min-SoC und Entladegrenze schreibt dieser Aktuator nicht (siehe Treiber-Kopf, H-8).
        return { ok: false, blocked: true, error: `${target}_not_supported_by_${name}` };
      }
      if (isHalted()) {
        st.target = null;
        return { ok: false, blocked: true, error: 'emergency_stop_active' };
      }
      st.haltDone = false;
      if (!conf()) return { ok: false, blocked: true, error: `${name}_not_configured` };
      if (!fin(value)) return { ok: false, blocked: true, error: 'invalid_setpoint' };
      st.target = { value: Number(value), source: String(source ?? ''), at: now(), monoAt: mono(), opts: { ...(opts || {}) } };
      return step('setpoint');
    });
  }

  function tick() {
    return serial(async () => {
      // Not-Halt: kein Takt, kein Write. Die eine Rücknahme läuft über release() (der Rahmen ruft sie beim Eintritt
      // in einem im Not-Halt zugelassenen Lauf auf; ein Write außerhalb davon sperrt das Tor ohnehin).
      if (isHalted()) {
        st.target = null;
        return { ok: true, idle: true, halted: true };
      }
      st.haltDone = false;
      if (!conf()) {
        // Profil gewechselt/abgeschaltet, aber noch im Besitz: zurückgeben.
        return st.owns ? releaseInternal('not_configured') : { ok: true, idle: true };
      }
      const opts = resolveLoopOptions(conf(), driver.defaults);
      if (!st.target && !st.owns) return { ok: true, idle: true };
      const dueRegulate = mono() - st.lastRegulateAt >= opts.regulateEveryMs;
      const dueRenew = st.owns && mono() - st.lastRenewAt >= opts.renewEveryMs;
      if (!dueRegulate && !dueRenew) return { ok: true, idle: true };
      return step('tick');
    });
  }

  function release(reason = 'release') {
    return serial(async () => {
      if (isHalted()) {
        if (st.haltDone) { st.target = null; return { ok: true, skipped: true, reason: 'emergency_stop_done' }; }
        return haltPass();
      }
      return releaseInternal(reason);
    });
  }

  function status() {
    return {
      actuator: name,
      configured: conf() != null,
      owns: st.owns,
      target: st.target ? { value: st.target.value, source: st.target.source, at: st.target.at } : null,
      command: st.cmd,
      decision: st.lastDecision,
      telemetry: st.telemetry,
      limits: st.limits,
      blockedReason: st.blockedReason,
      error: st.error,
      halted: isHalted(),
      writes: st.writes,
      readbacks: st.readbacks,
      configWritesToday: st.budget.n,
      updatedAt: st.updatedAt,
    };
  }

  /** Ohne Write aufgeben (Rahmen: Verbindung gewechselt). Die Sicherung bleibt beim alten Gerät abgelegt. */
  function abandon(reason = 'abandon') {
    if (st.owns) pushLog(`${logPrefix()}_abandoned`, { reason }, 'error');
    st.target = null;
    st.owns = false;
    st.cmd = null;
    st.saved = {};
  }

  return { applySetpoint, tick, release, status, abandon };
}
