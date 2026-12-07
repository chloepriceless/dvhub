/**
 * EOS → evcc: reicht EOS' E-Auto-Plan an einen evcc-Ladepunkt weiter.
 *
 * EOS plant das Fahrzeug (optimizer.eosOptimizeEv) als zweiten Speicher mit und
 * gibt je Slot `genetic_ev_charge_factor` aus — den Anteil an der maximalen
 * Ladeleistung (optimizer.evMaxChargeW), gerastert auf die `charge_rates` des
 * Fahrzeugs. Diese Bruecke uebersetzt den Faktor des laufenden Slots in einen
 * evcc-Befehl fuer den gewaehlten Ladepunkt:
 *
 *   Faktor > 0  → Laden:  mode=now + maxcurrent = W ÷ (Spannung × Phasen)
 *   Faktor = 0  → Stopp:  mode=optimizer.evStopMode (Standard 'off')
 *
 *   kein E-Auto-Wert → Stopp (evcc hoert nur auf DVhub, laedt nie selbst los)
 *
 * Geschrieben wird bei einem Wechsel des Befehls (Slotgrenze oder neuer Plan)
 * und wenn evcc von aussen auf einen anderen Modus gestellt wurde — dann setzt
 * der naechste Takt unseren Modus erneut (Log `eos_evcc_mode_corrected`).
 *
 * Sofort laden (Override): „jetzt mit X kW laden, egal was EOS plant“. Gilt
 * bis zur gewaehlten Uhrzeit, bis zum Abstecken oder bis zum Beenden — auch
 * wenn EOS nicht laeuft oder die EOS-Weitergabe aus ist (der Plan wird dann
 * gar nicht gelesen). Der Override wird gespeichert und ueberlebt einen
 * DVhub-Neustart.
 */
import { safeInterval } from '../safe-async.js';
import { WALLBOX_TYPES, directWallboxConfigured } from '../wallbox/types.js';
import { STEP_ABORTED } from '../wallbox/steps.js';
import { victronWallboxBlocked, VICTRON_WALLBOX_BLOCKED_TEXT, VICTRON_WALLBOX_UNTOUCHED_TEXT } from '../wallbox/victron-host.js';

const DEFAULT_VOLTAGE_V = 230;
/**
 * Hoechster Strom einphasig: VDE-AR-N 4100 erlaubt einphasig hoechstens
 * 4,6 kVA Schieflast, an 230 V also 20 A. evcc selbst deckelt einphasig nicht
 * (1p skaliert bis zum maxCurrent des Ladepunkts, begrenzt nur ueber Fahrzeug,
 * Box und Lastmanagement-Kreise) — die Grenze zieht DVhub (Fable R5 P2-2).
 * optimizer.evOnePhaseMaxCurrentA darf sie nur verschaerfen.
 */
export const ONE_PHASE_MAX_A = 20;
const STOP_MODES = ['off', 'pv', 'minpv'];
/** Kein Treiber lädt mit weniger (IEC 61851) — unter einer Grenze zählt das. */
const NORM_MIN_A = 6;
export const CHARGER_TYPES = WALLBOX_TYPES;

/**
 * Nennleistungen meinen ganze Ampere: 11 kW an 3 × 230 V sind rechnerisch
 * 15,94 A, gemeint ist die 16-A-Stufe (3,7 kW einphasig: 16,09 A). Liegt der
 * Wert knapp (< 0,1 A) unter einer ganzen Zahl, gilt die ganze Zahl — sonst
 * schnitt die Wallbox auf 15 A ab und lud 10,35 statt 11 kW.
 */
export function snapToWholeAmps(amps) {
  const up = Math.ceil(amps);
  return up - amps < 0.1 ? up : amps;
}

/** Einstellungen der Bruecke aus der Config, mit Standardwerten. */
export function resolveEvccBridgeConfig(cfg) {
  const opt = cfg?.optimizer || {};
  const num = (v, d) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v) : d);
  const phases = Number(opt.evPhases) === 1 ? 1 : 3;
  const minCurrentA = num(opt.evMinCurrentA, 6);
  const onePhaseMaxA = Math.min(ONE_PHASE_MAX_A, num(opt.evOnePhaseMaxCurrentA, ONE_PHASE_MAX_A));
  // Lädt das Auto nur einphasig, ist die Schieflast-Grenze auch die
  // Höchstleistung — für EOS (max_charge_power_w), die Zielrechnung und
  // „Sofort laden“ (Codex 6390684a).
  const maxChargeW = phases === 1
    ? Math.min(num(opt.evMaxChargeW, 5000), onePhaseMaxA * DEFAULT_VOLTAGE_V)
    : num(opt.evMaxChargeW, 5000);
  const ampsFromW = snapToWholeAmps(maxChargeW / (DEFAULT_VOLTAGE_V * phases));
  return {
    enabled: opt.eosOptimizeEv === true && opt.evEvccControl === true,
    loadpoint: Number.isInteger(Number(opt.evEvccLoadpoint)) && Number(opt.evEvccLoadpoint) >= 1
      ? Number(opt.evEvccLoadpoint) : 1,
    phases,
    voltageV: DEFAULT_VOLTAGE_V,
    minCurrentA,
    // Die Obergrenze folgt aus der Ladeleistung, die EOS kennt — sonst koennte
    // evcc mehr ziehen, als EOS eingeplant hat.
    // Laedt das Auto nur einphasig, gilt auch hier die Schieflast-Grenze —
    // auch vor dem Mindeststrom (liegt er darüber, lädt die Box eben nicht).
    maxCurrentA: phases === 1 ? Math.min(onePhaseMaxA, Math.max(minCurrentA, ampsFromW)) : Math.max(minCurrentA, ampsFromW),
    onePhaseMaxA,
    maxChargeW,
    stopMode: STOP_MODES.includes(opt.evStopMode) ? opt.evStopMode : 'off',
    // Einphasig laden, wenn die Wallbox umschalten kann (evcc meldet es je
    // Ladepunkt): kleine Leistungen 1,4–3,7 kW statt erst ab 4,1 kW
    // dreiphasig. Abschaltbar (optimizer.evPhaseSwitch = false).
    phaseSwitch: phases === 3 && opt.evPhaseSwitch !== false,
    // Wohin der Befehl geht: evcc (Standard) oder direkt an die Wallbox.
    charger: CHARGER_TYPES.includes(cfg?.wallbox?.type) ? cfg.wallbox.type : 'evcc'
  };
}

/** Höchste Ladeleistung, die DVhub dem Auto gibt (einphasig höchstens die Schieflast-Grenze). */
export function effectiveEvMaxChargeW(cfg) {
  return resolveEvccBridgeConfig(cfg).maxChargeW;
}

const round2 = (v) => Math.round(v * 100) / 100;
/**
 * Ladestufen fürs Auto in EOS (Anteile der max. Ladeleistung): nur, was die
 * Wallbox wirklich fahren kann. Dreiphasig ab Mindeststrom × 3 × 230 V (6 A:
 * 4,14 kW), mit Phasenumschaltung zusätzlich einphasig vom Mindeststrom bis
 * zum Höchststrom je Phase (6–16 A: 1,38–3,68 kW). Vorher plante EOS auch
 * 1,1 kW, die Wallbox lud dann mit 4,1 kW.
 * Einphasig höchstens onePhaseMaxA (20 A = 4,6 kVA Schieflast): zwischen
 * 4,6 kW und der dreiphasigen Mindestleistung gibt es keine Stufe; liegt der
 * Mindeststrom darüber, gibt es gar keine einphasigen Stufen (Fable R5 P2-2).
 */
export function evChargeRates({ maxChargeW, minCurrentA = 6, maxCurrentA = 16, phases = 3, onePhase = false, onePhaseMaxA = ONE_PHASE_MAX_A, voltageV = DEFAULT_VOLTAGE_V }) {
  const maxW = Number(maxChargeW) > 0 ? Number(maxChargeW) : 5000;
  const minA = Number(minCurrentA) > 0 ? Number(minCurrentA) : 6;
  const ph = Number(phases) === 1 ? 1 : 3;
  const oneMaxA = Math.min(ONE_PHASE_MAX_A, Number(onePhaseMaxA) > 0 ? Number(onePhaseMaxA) : ONE_PHASE_MAX_A);
  const minW = minA * voltageV * ph;
  // Einphasiges Auto: Stufen nur bis zur Schieflast-Grenze (darüber lädt die
  // Box ohnehin nicht, maxCurrentA ist gedeckelt), die Grenze selbst als Stufe.
  const topW = ph === 1 ? oneMaxA * voltageV : Infinity;
  const topRate = topW < maxW ? Math.floor(topW / maxW * 100 + 1e-9) / 100 : 1;
  const out = new Set([0]);
  for (let k = 1; k <= 10; k += 1) if (k / 10 * maxW >= minW - 1e-6 && k / 10 * maxW <= topW + 1e-6) out.add(round2(k / 10));
  if (ph === 1 && topW < maxW && topW >= minW - 1e-6) out.add(topRate);
  if (onePhase && ph === 3 && minA <= oneMaxA) {
    const lo = Math.ceil(minA * voltageV / maxW * 100 - 1e-9) / 100;
    const hi = Math.floor(Math.min(Math.min(Number(maxCurrentA), oneMaxA) * voltageV, minW - 1) / maxW * 100 + 1e-9) / 100;
    if (hi >= lo) {
      out.add(lo);
      for (let r = Math.ceil(lo * 20 + 1e-9) / 20; r < hi - 1e-9; r += 0.05) out.add(round2(r));
      out.add(hi);
    }
  }
  // Liegt der Mindeststrom über der eingestellten Leistung, lädt die Box
  // trotzdem mit ihm (powerToCurrentA) — EOS darf dann wenigstens „voll“ planen.
  // Einphasig nie über die Grenze, auch dann nicht. Liegt der Mindeststrom
  // eines einphasigen Autos über der Grenze, geht gar nichts: nur 0 (EOS nimmt
  // eine Liste mit einem Wert; die Brücke stoppt hart — Codex 701bde37).
  if (out.size === 1 && !(ph === 1 && topW < minW - 1e-6)) out.add(ph === 1 ? topRate : 1);
  return [...out].sort((a, b) => a - b);
}

/** Kann der eingestellte Ladepunkt gerade einphasig laden? (evcc: chargerPhases1p3p) */
export function onePhaseChargingAvailable(cfg, loadpoints = []) {
  const bc = resolveEvccBridgeConfig(cfg);
  // Mindeststrom über der Schieflast-Grenze: einphasig geht nichts (P2-2).
  if (!bc.phaseSwitch || bc.charger !== 'evcc' || bc.minCurrentA > bc.onePhaseMaxA) return false;
  const lp = (Array.isArray(loadpoints) ? loadpoints : []).find((l) => Number(l?.id) === bc.loadpoint);
  return lp?.phases1p3p === true;
}

/**
 * Ladeleistung → Ladestrom je Phase. evcc kann nicht unter den Mindeststrom
 * regeln: plant EOS weniger, laedt der Ladepunkt mit dem Mindeststrom (EOS will
 * laden; ganz auszulassen waere die groessere Abweichung vom Plan).
 */
export function powerToCurrentA(powerW, bc) {
  const raw = snapToWholeAmps(powerW / (bc.voltageV * bc.phases));
  // Einphasig nie über die Schieflast-Grenze (20 A bzw. die strengere aus der
  // Konfiguration). Mit Umschaltung kommt es dazu nicht (onePhaseChargingAvailable
  // schaltet nur bei Mindeststrom ≤ Grenze um).
  const oneMaxA = Number(bc.onePhaseMaxA) > 0 ? Math.min(ONE_PHASE_MAX_A, Number(bc.onePhaseMaxA)) : ONE_PHASE_MAX_A;
  const maxA = bc.phases === 1 ? Math.min(bc.maxCurrentA, oneMaxA) : bc.maxCurrentA;
  // Einphasig gewinnt die Grenze auch gegen den Mindeststrom (Codex 6390684a):
  // lieber nicht laden als die Schieflast überschreiten.
  const clamped = Math.min(maxA, Math.max(bc.minCurrentA, raw));
  return Math.round(clamped * 10) / 10;
}

/**
 * Plan je Slot aus den Zeilen von eosAdapter.getOptimizationSolution.
 * @returns {Array<{ts:number,endTs:number,chargeFactor:number|null,chargePowerW:number|null,currentA:number|null,action:'charge'|'stop'|null,evSocPct:number|null}>}
 */
export function buildEvPlan(solution, bc) {
  const rows = Array.isArray(solution?.rows) ? solution.rows : [];
  const slotMs = (Number(solution?.slotMinutes) > 0 ? Number(solution.slotMinutes) : 15) * 60_000;
  return rows.map((row) => {
    const ts = Date.parse(row.ts_utc);
    const factor = typeof row.evChargeFactor === 'number' && Number.isFinite(row.evChargeFactor)
      ? row.evChargeFactor : null;
    const chargePowerW = factor === null ? null : Math.round(factor * bc.maxChargeW);
    let action = null;
    if (factor !== null) action = factor > 0 ? 'charge' : 'stop';
    return {
      ts,
      endTs: ts + slotMs,
      chargeFactor: factor,
      chargePowerW,
      currentA: action === 'charge' ? powerToCurrentA(chargePowerW, bc) : null,
      action,
      evSocPct: typeof row.evSocPct === 'number' ? row.evSocPct : null,
      // Nur OHMRAKEL42: So viel darf das Auto in diesem Slot höchstens ziehen.
      ...(typeof row.evLimitW === 'number' && Number.isFinite(row.evLimitW) ? { planLimitW: row.evLimitW } : {})
    };
  }).filter((slot) => Number.isFinite(slot.ts));
}

/**
 * §14a EnWG: Leistungsgrenze der Steuerbox (EEBUS LPC) auf den Ladebefehl
 * anwenden. capW = für die Wallbox freigegebene Leistung oder null (keine
 * Grenze). Liegt die Grenze unter dem Mindeststrom, wird nicht geladen — ein
 * Laden mit Mindeststrom würde sie überschreiten.
 */
export function applyGridCap(slot, bc, capW) {
  if (capW == null || !Number.isFinite(Number(capW)) || slot?.action !== 'charge') return slot;
  const capA = Number(capW) / (bc.voltageV * bc.phases);
  if (capA < Math.max(NORM_MIN_A, bc.minCurrentA)) {
    return { ...slot, action: 'stop', currentA: null, gridCapW: Number(capW) };
  }
  const currentA = Math.min(Number(slot.currentA), Math.floor(capA * 10) / 10);
  return currentA === slot.currentA ? slot : { ...slot, currentA, gridCapW: Number(capW) };
}

/**
 * Strom im Vergleich mit dem letzten Befehl: Direkte Boxen nehmen nur ganze
 * Ampere — ein Schritt der Grenze darunter wäre derselbe Befehl noch einmal.
 */
const wholeFor = (charger, amps) => (charger === 'evcc' ? amps : Math.floor(Number(amps)));

/** Kleinste Ladeleistung, die der Ladepunkt kann (Mindeststrom × Phasen). */
export function minChargeW(bc) {
  return Math.ceil(bc.minCurrentA * bc.voltageV * bc.phases);
}

/**
 * Erlaubte Override-Leistung. Liegt der Mindeststrom ueber evMaxChargeW (z.B.
 * 32 A bei 5 kW), laedt die Box trotzdem mit dem Mindeststrom — dann ist das
 * auch die Obergrenze, damit Anzeige und Wirklichkeit uebereinstimmen.
 */
export function overrideLimits(bc) {
  const minPowerW = minChargeW(bc);
  return { minPowerW, maxPowerW: Math.max(minPowerW, bc.maxChargeW) };
}

/**
 * Override-Anfrage pruefen. Zwei Arten:
 *   kind 'charge' (Standard, „Sofort laden“): `powerW` wird auf
 *     [Mindestleistung, evMaxChargeW] begrenzt;
 *   kind 'stop' („Laden stoppen“, 2026-10-15): die Wallbox laedt nicht, egal
 *     was EOS plant — fuer jede angebundene Wallbox.
 * `untilMs` null = bis zum Abstecken bzw. Beenden.
 * @returns {{ok:true, override:object}|{ok:false, error:string}}
 */
export const OVERRIDE_KINDS = Object.freeze(['charge', 'stop']);
export function normalizeOverride({ kind = 'charge', powerW, untilMs = null }, bc, nowMs) {
  if (!OVERRIDE_KINDS.includes(kind)) return { ok: false, error: `kind must be ${OVERRIDE_KINDS.join('|')}` };
  if (untilMs != null && (!Number.isFinite(Number(untilMs)) || Number(untilMs) <= nowMs)) {
    return { ok: false, error: 'until must lie in the future' };
  }
  if (untilMs != null && Number(untilMs) > nowMs + 48 * 3600_000) {
    return { ok: false, error: 'until must be within 48 h' };
  }
  const until = untilMs == null ? null : new Date(Number(untilMs)).toISOString();
  if (kind === 'stop') {
    return { ok: true, override: { kind: 'stop', powerW: 0, requestedW: 0, startedAt: new Date(nowMs).toISOString(), until, seenConnected: false } };
  }
  const p = Number(powerW);
  if (!Number.isFinite(p) || p <= 0) return { ok: false, error: 'powerW must be > 0' };
  const lim = overrideLimits(bc);
  const clampedW = Math.round(Math.min(lim.maxPowerW, Math.max(lim.minPowerW, p)));
  return {
    ok: true,
    override: {
      kind: 'charge',
      powerW: clampedW,
      requestedW: Math.round(p),
      startedAt: new Date(nowMs).toISOString(),
      until,
      seenConnected: false
    }
  };
}

// Ist die EOS-Loesung voruebergehend nicht abrufbar (EOS rechnet gerade und
// antwortet nicht binnen Timeout), gilt der zuletzt abgerufene Plan weiter —
// hoechstens so lange nach dem letzten erfolgreichen Abruf. EOS rechnet alle
// 15 min (ein Lauf 2–5 min); 60 min sind reichlich Puffer, ohne einem
// stundenalten Plan zu folgen, falls EOS wirklich weg ist.
export const PLAN_GRACE_MS = 60 * 60_000;

/** Slot, der `nowMs` enthaelt — oder null (Plan veraltet / noch keiner). */
export function slotAt(plan, nowMs) {
  return plan.find((slot) => slot.ts <= nowMs && nowMs < slot.endTs) || null;
}

/**
 * @param {object} deps
 * @param {() => object} deps.getCfg
 * @param {(limit:number) => Promise<object|null>} deps.getSolution   eosAdapter.getOptimizationSolution
 * @param {(cfg:object, bc:object) => object} deps.getCharger  Adapter (services/wallbox/adapters.js)
 * @param {() => boolean} [deps.isProActive]
 * @param {() => number|null} [deps.getGridCapW]  §14a-Grenze für die Wallbox (EEBUS), null = keine
 * @param {() => boolean} [deps.isPaused]  Not-Halt aktiv (state.ctrl.discretionaryWritesPaused)
 * @param {(event:string, data?:object) => void} [deps.pushLog]
 * @param {() => number} [deps.now]
 * @param {() => object|null} [deps.loadOverride]  gespeicherter Override (Neustart)
 * @param {(ov:object|null) => void} [deps.saveOverride]
 */
// Wallboxen, deren release() nichts am Ladestrom ändert.
const RELEASE_NOOP_TYPES = Object.freeze(['evcc', 'openwb']);
// Not-Halt kam mitten in einer Befehlsfolge (Strom → Phasen → Laden): ab da
// nichts weiter geschrieben (send, Lade-Hülle; emergency-stop/policy.js).
const PAUSED = Object.freeze({ ok: false, skipped: 'paused' });
// Leistungsgrenzen (§14a, Netzanschluss) gelten für jeden Befehl, egal woher:
// Solange eine gilt, gibt die Brücke nichts frei (HELD). Nach dem Start kann
// die Grenze noch unbekannt sein — bis dahin geht nichts hinaus, was Leistung
// freigibt (LIMITS_UNKNOWN). Reicht sie nicht zum Laden, stoppt die Hülle
// statt zu laden (stopped: true).
const HELD = Object.freeze({ ok: false, skipped: 'power_limit', held: true });
const LIMITS_UNKNOWN = Object.freeze({
  ok: false, skipped: 'limits_unknown', error: 'limits_unknown',
  message: 'DVhub ist gerade gestartet und fragt die Leistungsgrenzen noch ab – bitte gleich noch einmal versuchen.'
});
const limitStopped = (r) => (r?.ok ? { ok: false, skipped: 'power_limit', error: 'power_limit_active', stopped: true } : r);
const DEFERRED_TEXT = 'Automatisch gilt nach der Leistungsgrenze.';
// Nach einem Fehler: Grenze nach 5 s, 10 s und danach alle 30 s erneut senden.
const LIMIT_RETRY_MS = [5_000, 10_000, 30_000];
// Eine schwankende Grenze lockert die Wallbox höchstens so oft.
export const LOOSEN_MIN_MS = 60_000;
// Ein Moduswechsel wartet nicht auf EOS: Der laufende Takt bricht den Abruf ab.
const PREEMPTED = Object.freeze({ ok: false, skipped: 'preempted' });
/**
 * Phasen von außen umgestellt (Restbefund Codex P2, 1.0.10): Weicht die in evcc
 * eingestellte Phasenzahl (phasesConfigured; 0 = evcc schaltet selbst) von
 * DVhubs letztem eigenen Phasenbefehl ab, hat sie jemand anderes geändert
 * (evcc-App, Kunde) — DVhub stellt die Phasen dann für diesen Ladevorgang nicht
 * mehr ein (Besitzregel wie beim evcc-Modus, Christin 06.11.2026). Toleranz
 * gegen veraltete Meldungen: Meldungen bis EV_PHASE_SETTLE_MS nach dem eigenen
 * Befehl und Abfragen von vor dem Befehl zählen nicht; die Abweichung muss in
 * zwei Abfragen stehen (ohne Abfragezeit: zwei Takte, EV_PHASE_CONFIRM_MS
 * auseinander). Die aktiven Phasen (phasesActive) sind ein Messwert — sie
 * wechseln mit evccs eigener Umschaltung und dem Auto — und zählen nie.
 */
export const EV_PHASE_SETTLE_MS = 60_000;
export const EV_PHASE_CONFIRM_MS = 30_000;
/**
 * Phasen zurück nach DVhubs eigenem Laden (Christin 10.11.2026, „2c“): Vor dem
 * ERSTEN eigenen Phasenbefehl merkt DVhub die eingestellte Phasenzahl
 * (phasesConfigured: 0 = automatisch, 1, 3) im Datensatz (phasesPrev,
 * ev_owned.json — übersteht einen Neustart). Ist DVhubs Ladung vorbei (Plan
 * ohne Ladung, Max-Ladestand, Grenz-Stopp, Abstecken), stellt DVhub NACH dem
 * Stopp genau diesen Wert wieder her (restorePhases) — nur, wenn evcc noch auf
 * DVhubs Phasen steht. Von außen umgestellt (phasesForeign): nichts
 * zurückstellen. Not-Halt: einmal beim Aktivieren (emergencyStop), sonst kein
 * Befehl. Lese-Modus: evcc steht nie auf DVhubs Phasen — nichts zu schreiben
 * (die Sperre im Adapter hält ohnehin jeden Befehl auf).
 */
const PHASE_VALUES = Object.freeze([0, 1, 3]);
/** Eingestellte Phasen einer evcc-Meldung (0/1/3) oder null (unbekannt). */
function configuredPhasesOf(v) {
  if (v === null || v === undefined || v === '') return null;
  const n = Number(v);
  return PHASE_VALUES.includes(n) ? n : null;
}
/** Nach dem Stopp am Max-Ladestand erst wieder laden, wenn er so weit darunter liegt (Prozentpunkte). */
export const MAX_STOP_HOLD_PCT = 1;

/**
 * Max-Ladestand erreicht? Mit Haltebereich: einmal gestoppt, bleibt es aus,
 * bis der Ladestand MAX_STOP_HOLD_PCT darunter liegt (oder das Max steigt).
 * @returns {{ stop: boolean, hold: object|null }}
 */
export function evaluateMaxStop(limit, hold, nowMs) {
  const max = Number(limit?.maxSocPct);
  const soc = limit?.socPct === null || limit?.socPct === undefined ? NaN : Number(limit.socPct);
  if (!Number.isFinite(max) || !Number.isFinite(soc)) return { stop: false, hold: null };
  if (soc >= max) return { stop: true, hold: hold && hold.maxSocPct === max ? hold : { maxSocPct: max, since: new Date(nowMs).toISOString() } };
  if (hold && hold.maxSocPct === max && soc > max - MAX_STOP_HOLD_PCT) return { stop: true, hold };
  return { stop: false, hold: null };
}

// Geräte-Identität: welches physische Gerät DVhub angesprochen hat. Ändert
// sich die Einstellung (Adresse, Connector, evcc-Adresse), gehört das neue
// Gerät nicht DVhub, und das alte lässt sich nicht mehr adressieren.
const IDENTITY_KEYS = ['url', 'host', 'baseUrl', 'ip', 'port', 'unitId', 'ski', 'chargePointId', 'connectorId', 'chargepoint', 'serial'];
export function wallboxIdentity(cfg, charger) {
  if (charger === 'evcc') return `evcc|${String(cfg?.evcc?.url || '').trim()}`;
  if (charger === 'victron') return `victron|${String(cfg?.victron?.host || '').trim()}|${cfg?.wallbox?.victron?.unitId ?? ''}`;
  const s = cfg?.wallbox?.[charger] || {};
  return [charger, ...IDENTITY_KEYS.filter((k) => s[k] != null && s[k] !== '').map((k) => `${k}=${String(s[k]).trim()}`)].join('|');
}

export function createEosEvccBridge(deps) {
  const {
    getCfg, getSolution, getCharger: rawGetCharger,
    getGridCapW: rawGridCapW = () => null,
    // Netzanschluss-Wächter: Deckel je Gerät ('wallbox' = eingestellter
    // Ladepunkt bzw. Box, 'wallbox:evcc:<n>' = weitere evcc-Ladepunkte).
    getDeviceCapW = () => null,
    // evcc-Ladepunkte (evcc-integration getLoadpoints): Modus, Strom, Phasen.
    getEvccLoadpoints = () => [],
    // Zeitpunkt der letzten erfolgreichen evcc-Abfrage (evcc-integration
    // getStatus().lastPolledAt): ältere Meldungen als ein eigener
    // Phasenbefehl zählen nicht als Änderung von außen. null = unbekannt.
    getEvccPolledAt = () => null,
    isProActive = () => true,
    isPaused = () => false,
    // Sind die Leistungsgrenzen nach dem Start schon bekannt? (paragraph14a.limitsKnown)
    getLimitsKnown = () => true,
    // Max-Ladestand „wenn günstig“ (ev-targets.js evMaxStopSocPct): { maxSocPct,
    // socPct } oder null (keine Grenze — Vanilla-EOS, Max aus).
    getEvMaxStop = () => null,
    pushLog = () => {},
    now = () => Date.now(),
    loadOverride = () => null,
    saveOverride = () => {},
    // Eigentums-Datensätze je Ziel (eigene Datei, übersteht einen Neustart).
    loadOwned = () => null,
    saveOwned = () => {}
  } = deps;

  // Schwankt die Grenze, wird sie höchstens einmal je LOOSEN_MIN_MS lockerer
  // (schont die Wallbox). Strenger und „keine Grenze“ gelten sofort.
  let heldCap = null; // { w, raisedAt }
  function getGridCapW() {
    const w = rawGridCapW();
    if (w == null || !Number.isFinite(Number(w))) { heldCap = null; return w; }
    if (heldCap == null || Number(w) <= heldCap.w) heldCap = { w: Number(w), raisedAt: heldCap?.raisedAt ?? null };
    else if (heldCap.raisedAt == null || now() - heldCap.raisedAt >= LOOSEN_MIN_MS) heldCap = { w: Number(w), raisedAt: now() };
    return heldCap.w;
  }

  let timer = null;
  let lastSent = null;       // { key, action, currentA, loadpoint, mode, at }
  let override = null;       // { kind, powerW, requestedW, startedAt, until, seenConnected, prevMode? }

  // ── Eigentum je Ziel (vereinfacht nach der Gesamtprüfung, 06.11.2026) ──────
  // EIN Datensatz je Ziel (direkte Box bzw. evcc-Ladepunkt): welchen Befehl
  // DVhub dort zuletzt geschickt hat (charge/stop), ob er quittiert wurde und
  // ob er von einer Grenze kam. Jeder Weg zur Wallbox läuft durch den Wrapper
  // um getCharger, alle Übergänge also an EINER Stelle; gespeichert wird er
  // in ev_owned.json (übersteht einen Neustart).
  //   charge (auch ohne Quittung — kann gewirkt haben) → cmd 'charge'
  //   stop ok                                          → cmd 'stop'
  //   release ok an einer Box, deren release() wirkt   → Datensatz weg
  // Dazu die Geräte-Identität (Adresse, Connector …) und für evcc das Feld
  // restore (ausstehende Rückkehr des Modus nach „Sofort laden“).
  // Der Not-Halt prüft jedes Ziel mit cmd 'charge' frisch und stoppt es nur,
  // wenn es nachweislich noch in DVhubs Zustand steht.
  const owned = new Map(); // targetKey → { charger, loadpoint, identity, cmd, currentA, confirmed, gridCap, restore, at }
  // Direkte Boxen sind EIN Ziel, egal welcher evcc-Ladepunkt eingestellt ist;
  // nur evcc unterscheidet Ladepunkte.
  const targetKey = (bc) => (bc.charger === 'evcc' ? `evcc:${bc.loadpoint}` : String(bc.charger));
  // Rückkehr des evcc-Modus (Punkt 4): Feld restore im Datensatz des
  // Ladepunkts — { mode, reason, at }: „zurückstellen auf mode, sobald keine
  // Grenze mehr steht und kein Not-Halt“. Ausgeführt in GENAU einem Übergang
  // (applyPendingRestore, im Lock), nur wenn evcc frisch abgefragt noch auf
  // DVhubs „aus“ steht — sonst hat der Kunde selbst umgestellt.
  const pendingRestores = () => [...owned.values()].filter((e) => e.charger === 'evcc' && e.restore);
  // Läuft gerade ein reiner Grenz-Befehl (gridCapOnlyTick)? Dann hat DVhub die
  // Ladung nicht gestartet, nur begrenzt — wichtig für den Not-Halt (Codex
  // 91a6ef65, P1: ein gedeckeltes „Sofort laden“ ist trotzdem DVhubs Ladung).
  let capOnlyCommand = false;
  // restoring: Strom-Rückgabe — der gemerkte Höchststrom des Ziels bleibt
  // (Codex aecd3f38, P2: sonst überschriebe eine neue Einstellung ihn).
  let restoringCommand = false;
  // Moduswechsel von Hand (manualMode): DVhub hat die Ladung nur begrenzt, nicht
  // gestartet — der Not-Halt stoppt sie nicht.
  let handCommand = false;
  // Not-Halt: die eine Rücknahme darf freigeben.
  let neutralizing = false;

  // ── Nachweis der Grenze ───────────────────────────────────────────────────
  // Höchster Strom, den ein Ziel nach der letzten eindeutigen Quittung noch
  // darf (amps: null = Befehl unklar, kein Eintrag = unbekannt; stopping: der
  // unklare Befehl war ein Stopp — kein Ladebefehl danach). Nur im
  // Speicher und getrennt vom Plan-Merker lastSent: Der Plan kann
  // „unverändert“ sein, obwohl die Box inzwischen anders steht. Gilt eine
  // Grenze, entscheidet dieser Nachweis (ensureLimit). Bei evcc steht amps für
  // maxcurrent; „aus“ hat einen eigenen Eintrag (`<ziel>:off`).
  const boxMax = new Map();
  // Je Ziel: ein Gerät, das nichts annimmt, hält die anderen nicht auf.
  const limitRetry = new Map(); // Ziel → { fails, nextAt, amps }
  const retryKey = (key) => key.replace(/:off$/, '');
  // Ziel → Strom, für den eine Box ohne Ladung gerade keinen Befehl braucht.
  const idleAt = new Map();
  // Schlüssel des letzten Ladebefehls für einen anderen Strom (ensureLimit).
  let chargeKeyFor = null;
  const limitsKnown = () => getLimitsKnown() !== false;
  function noteResult(key, identity, res, amps) {
    if (res?.ok) {
      // reqA: der angefragte Strom (§ 14a, gridCapBoundW) — manche Boxen stellen
      // auch Bruchteile ein (Keba in mA), keine rundet auf.
      boxMax.set(key, { identity, amps: amps == null ? null : wholeFor(key.startsWith('evcc:') ? 'evcc' : key, amps), ...(amps != null && Number.isFinite(Number(amps)) ? { reqA: Number(amps) } : {}) });
      limitRetry.delete(retryKey(key));
    } else if (!res?.aborted) {
      const fails = limitRetry.get(retryKey(key))?.fails ?? 0;
      limitRetry.set(retryKey(key), { fails: fails + 1, nextAt: now() + LIMIT_RETRY_MS[Math.min(fails, LIMIT_RETRY_MS.length - 1)], amps: Number(amps) || 0 });
    }
  }
  // Nach einem Fehler warten — außer die Grenze ist seitdem strenger.
  const mayRetry = (key, amps) => {
    const last = limitRetry.get(key);
    return !last || now() >= last.nextAt || amps < last.amps;
  };
  const proven = (key, identity, amps) => {
    const p = boxMax.get(key);
    return p != null && p.identity === identity && p.amps != null && p.amps <= amps;
  };
  const gridCapNow = () => {
    const w = getGridCapW();
    return w != null && Number.isFinite(Number(w)) ? Number(w) : null;
  };
  // Wirksame Grenze für einen Ladebefehl an dieses Ziel: { capW, amps } (amps 0
  // = reicht nicht zum Laden) oder null. Gleiche Rechnung wie applyGridCap.
  function chargeLimit(tgt, bc) {
    const capW = tgt.charger === 'evcc' ? loadpointCapW(tgt.loadpoint, resolveEvccBridgeConfig(getCfg() || {})) : gridCapNow();
    if (capW == null) return null;
    const slot = applyGridCap({ action: 'charge', currentA: Infinity }, bc, capW);
    return { capW, amps: slot.action === 'charge' ? slot.currentA : 0 };
  }
  // Lädt die Box laut frischer Abfrage klar über der Grenze?
  async function chargingAbove(c, lim) {
    let st;
    try { st = await c.status(); } catch { st = null; }
    if (!st?.ok || st.charging !== true) return false;
    const w = st.powerW == null ? NaN : Number(st.powerW);
    const a = st.currentA == null ? NaN : Number(st.currentA);
    return w > lim.capW + Math.max(300, lim.capW * 0.05) || a > lim.amps + 1;
  }

  async function capOnly(fn, { restoring = false } = {}) {
    capOnlyCommand = true;
    restoringCommand = restoring;
    try { return await fn(); } finally { capOnlyCommand = false; restoringCommand = false; }
  }

  function setOwned(key, entry) {
    if (entry) owned.set(key, entry); else owned.delete(key);
    if (loading) return;
    try { saveOwned(owned.size ? [...owned.values()] : null); } catch (e) { pushLog('ev_owned_persist_error', { error: e?.message || String(e) }); }
  }

  // Felder des Netzanschluss-Deckels an evcc (evccCapTick) überleben jeden
  // Befehl am selben Gerät: Ursprungsstrom, gesetzter Deckel, Pause.
  const capFields = (prev, ident) => (prev && prev.identity === ident
    ? { limitA: prev.limitA ?? null, limitTried: prev.limitTried === true, limitOff: prev.limitOff === true, capOffTried: prev.capOffTried === true, origMaxCurrentA: prev.origMaxCurrentA ?? null, dvhubModes: Array.isArray(prev.dvhubModes) ? prev.dvhubModes : [], ...(prev.limitOnly === true ? { limitOnly: true } : {}), ...(prev.deferred === true ? { deferred: true } : {}), ...(prev.capSelected === true ? { capSelected: true } : {}) }
    : {});
  // Phasen-Felder überleben ebenso jeden Befehl am selben Gerät: zuletzt
  // bestätigte (phases) und versuchte (phasesTried, phasesAt) DVhub-Phasen und
  // die Übergabe an den Kunden (phasesForeign, EV_PHASE_SETTLE_MS).
  // Dazu der Wert von vorher (phasesPrev) und die laufende bzw. letzte
  // Rückkehr dorthin (phasesRestoring; phasesRestored nur zur Auskunft).
  const phaseFields = (prev, ident) => (prev && prev.identity === ident
    ? {
      phases: prev.phases ?? null, phasesTried: prev.phasesTried ?? null, phasesAt: prev.phasesAt ?? null, phasesForeign: prev.phasesForeign ?? null,
      phasesPrev: prev.phasesPrev ?? null, phasesRestoring: prev.phasesRestoring === true, phasesRestored: prev.phasesRestored ?? null
    }
    : { phases: null });
  // Phasen-Buchführung nach dem Ende (Rückkehr erledigt oder nichts mehr
  // zurückzustellen): DVhub besitzt keine Phasen mehr.
  const phasesCleared = { phases: null, phasesTried: null, phasesPrev: null, phasesRestoring: false };
  // Wert von vorher für einen neuen eigenen Phasenbefehl: die eingestellte
  // Phasenzahl, wie evcc sie meldet. Nach DVhubs eigenem Befehl steht der neue
  // Wert sofort im Abfrage-Puffer (evcc-integration setPhases); eine frische
  // Änderung des Kunden gilt damit als „vorher“ (Codex 3d2078cb, P2).
  function phasesBeforeCommand(lpId) {
    return configuredPhasesOf(findLoadpoint(lpId)?.phasesConfigured);
  }

  // Abweichende Phasen-Meldung, noch nicht bestätigt (je Ziel, nur im
  // Speicher): { found, polledAt, at }. Solange sie steht, schaltet DVhub die
  // Phasen nicht — weder zurück noch weiter.
  const pendingPhase = new Map();
  // Phasen gehören gerade nicht DVhub (von außen umgestellt oder es sieht so aus).
  const phasesHandsOff = (key) => Boolean(owned.get(key)?.phasesForeign) || pendingPhase.has(key);

  function getCharger(cfg, bc) {
    const c = rawGetCharger(cfg, bc);
    if (!c || typeof c !== 'object') return c;
    const tgt = { charger: bc?.charger ?? c.type, loadpoint: bc?.loadpoint ?? null };
    // Identität des wirklich angesprochenen Geräts (Adapter löst sie auf, z. B.
    // Victron-Unit, OCPP-Station); sonst aus der Einstellung.
    let ident;
    try { ident = typeof c.identity === 'function' ? c.identity() : wallboxIdentity(cfg, tgt.charger); } catch { ident = null; }
    tgt.identity = ident;
    tgt.maxCurrentA = Number.isFinite(Number(bc?.maxCurrentA)) ? Number(bc.maxCurrentA) : null;
    const key = targetKey(tgt);
    const wrapped = Object.create(c);
    // evcc: jeden Modus, den DVhub in der laufenden Eigentums-Phase setzt
    // oder zu setzen versucht, in die Menge dvhubModes (ev_owned.json) —
    // unmittelbar vor dem echten setMode (Adapter-Haken beforeSetMode), nicht
    // vor maxcurrent. „Vom Kunden geändert“ heißt nur: frisch gelesener Modus
    // ∉ Menge (Codex 0e351b52, P2 1–3).
    const addMode = (mode) => {
      if (!mode) return;
      const prev = owned.get(key);
      const same = prev && prev.identity === tgt.identity;
      const base = same ? prev : { ...tgt, cmd: 'limit', confirmed: true, gridCap: false };
      const modes = Array.isArray(base.dvhubModes) ? base.dvhubModes : [];
      if (!modes.includes(mode)) setOwned(key, { ...base, dvhubModes: [...modes, mode] });
      else if (!same) setOwned(key, base);
    };
    const hooked = c.type === 'evcc' && c.modeHook === true;
    if (hooked) c.beforeSetMode = addMode;
    // Adapter ohne Haken (Test-Attrappen): vor dem Befehl merken.
    const noteAttempt = (mode) => { if (c.type === 'evcc' && !hooked) addMode(mode); };
    // Phasen, die DVhub an DIESEM Gerät gesetzt hat (je Ziel und Identität).
    // Hat DVhub auf eine Phase geschaltet, stellt jeder andere Ladebefehl
    // (Override, Umschaltung aus, Grenze) zuerst drei Phasen her — sonst lüde
    // „Sofort laden“ mit 11 kW nur 3,7 kW (Codex 52c5ee20).
    const dvhubPhases = () => { const e = owned.get(key); return e && e.identity === tgt.identity ? e.phases ?? null : null; };
    const notePhases = (n, fields = { phases: n }) => {
      const prev = owned.get(key);
      const same = prev && prev.identity === tgt.identity;
      setOwned(key, { ...(same ? prev : { ...tgt, cmd: 'limit', confirmed: true, gridCap: false }), ...fields });
    };
    // Jeder Phasenbefehl von DVhub: VOR dem Senden als versucht merken (eine
    // verlorene Quittung darf nicht als Änderung von außen gelten), danach
    // bestätigt. Eine noch unbestätigte Abweichung ist damit erledigt.
    // Der erste eigene Befehl merkt außerdem den Wert von vorher (phasesPrev).
    const setPhasesOwned = async (n) => {
      const prev = owned.get(key);
      const same = prev && prev.identity === tgt.identity;
      const fields = { phasesTried: n, phasesAt: new Date(now()).toISOString(), phasesRestoring: false };
      if (c.type === 'evcc' && !(same && prev.phasesPrev != null)) {
        const before = phasesBeforeCommand(tgt.loadpoint);
        if (before !== null) fields.phasesPrev = before;
      }
      notePhases(n, fields);
      pendingPhase.delete(key);
      const r = await c.setPhases(n);
      if (r?.ok) notePhases(n);
      return r;
    };
    if (typeof c.setPhases === 'function') {
      wrapped.setPhases = setPhasesOwned;
      wrapped.dvhubPhases = dvhubPhases;
    }
    wrapped.limitIdentity = tgt.identity;
    // Befehl unterwegs: Was an der Box gilt, ist unklar. upTo (§ 14a,
    // gridCapBoundW): höchstens der bisher nachgewiesene oder der neue Strom —
    // nur wenn vorher etwas nachgewiesen war und der Befehl einen Strom hat
    // (Freigabe/unlimit: ohne Obergrenze).
    const unsure = (newAmps) => {
      const prev = boxMax.get(key);
      const prevA = prev && prev.identity === tgt.identity ? (prev.amps == null ? prev.upTo : prev.reqA ?? prev.amps) : null;
      const upTo = newAmps != null && Number.isFinite(Number(newAmps)) && prevA != null && Number.isFinite(Number(prevA))
        ? Math.max(Number(prevA), Number(newAmps)) : null;
      boxMax.set(key, { identity: tgt.identity, amps: null, ...(upTo != null ? { upTo } : {}) });
    };
    if (typeof c.charge === 'function') {
      // Der eine Ladebefehl an das Gerät: liest die Grenze unmittelbar vorher,
      // führt den Nachweis und bricht zwischen den Schritten des Treibers ab,
      // wenn der Not-Halt oder eine strengere Grenze kommt. Ohne Besitz-Merker.
      wrapped.chargeRaw = async (wanted, { resend = false } = {}) => {
        const lim = neutralizing ? null : chargeLimit(tgt, bc);
        if (lim?.amps === 0) return limitStopped(await hardStopper(cfg, tgt.charger === 'evcc' ? { ...bc, loadpoint: tgt.loadpoint } : bc, wrapped).stop());
        if (!neutralizing && !limitsKnown()) return LIMITS_UNKNOWN;
        const amps = lim ? Math.min(Number(wanted), lim.amps) : wanted;
        // Derselbe Strom noch einmal: Lädt die Box nachweislich darüber, gilt
        // auch der Schreib-Merker des Treibers nicht.
        const p = boxMax.get(key);
        const again = resend || (p != null && p.amps == null)
          || (lim != null && proven(key, tgt.identity, lim.amps) && p.amps === wholeFor(tgt.charger, amps) && c.type !== 'evcc' && await chargingAbove(c, lim));
        const proceed = () => neutralizing || (!isPaused() && !((chargeLimit(tgt, bc)?.amps ?? Infinity) < amps));
        if (!proceed()) return isPaused() ? PAUSED : STEP_ABORTED;
        unsure(amps);
        // evcc: Ein Ladebefehl kann ein nachgewiesenes „aus“ aufheben, auch wenn
        // die Antwort verloren geht — das „aus“ gilt nicht mehr als Nachweis.
        if (c.type === 'evcc') { const off = boxMax.get(`${key}:off`); if (off) boxMax.set(`${key}:off`, { ...off, amps: null }); }
        const res = await c.charge(amps, { limited: lim != null, resend: again, proceed });
        if (res?.error === 'below_min') return limitStopped(await hardStopper(cfg, bc, wrapped).stop());
        noteResult(key, tgt.identity, res, amps);
        if (res?.ok) boxMax.delete(`${key}:off`);
        return res;
      };
      wrapped.charge = async (...a) => {
        // a[1]?.phases: Phasen dieses Befehls (Plan einphasig). Sonst die
        // eingestellte Phasenzahl der Wallbox (evPhases) — Codex 42a5d784.
        const cfgPhases = Number(bc?.phases) === 1 ? 1 : 3;
        const want = Number(a[1]?.phases) === 1 ? 1 : (Number(a[1]?.phases) === 3 ? 3 : cfgPhases);
        // Phasen vom Kunden umgestellt (phasesHandsOff): nicht zurückholen.
        // Abgesteckt: kein Ladevorgang — die Brücke stellt die eigenen Phasen
        // gleich auf den Wert von vorher zurück (restorePhases).
        const unpluggedNow = c.type === 'evcc' && findLoadpoint(tgt.loadpoint)?.connected === false;
        if (typeof c.setPhases === 'function' && dvhubPhases() === 1 && want === 3 && !phasesHandsOff(key) && !unpluggedNow) {
          // Erst den (kleineren) Strom bestätigen, dann mehr Phasen: scheitert
          // der Strom, bleibt es einphasig — nie 12 A dreiphasig unter einer
          // Grenze (Codex 42a5d784, P1).
          if (typeof c.limit === 'function') {
            const lim = await wrapped.limit(a[0]);
            if (!lim?.ok) return lim || { ok: false, error: 'maxcurrent failed' };
            // Der Strom an der Box hat sich geändert: der gemerkte Befehl
            // stimmt nicht mehr — der nächste Takt sendet neu (Codex 1c280569).
            if (lastSent) lastSent = { ...lastSent, key: null };
          }
          if (isPaused()) return PAUSED;
          const ph = await setPhasesOwned(3);
          if (!ph?.ok) return ph || { ok: false, error: 'phases failed' };
          if (isPaused()) return PAUSED;
        }
        noteAttempt('now');
        const r = await wrapped.chargeRaw(a[0], { resend: a[1]?.resend === true });
        // Nichts geladen (Grenze, noch unbekannt, Not-Halt): kein Lade-Eigentum.
        if (r?.stopped || r === LIMITS_UNKNOWN || r === PAUSED || (r?.error === 'power_limit_active')) return r;
        // Eine Grenz-Herkunft bleibt, bis ein quittierter normaler Befehl sie
        // ablöst (auch eine unquittierte Grenz-Aktualisierung kann wirken).
        const prev = owned.get(key);
        const prevCap = prev?.gridCap === true;
        const amps = Number.isFinite(Number(a[0])) ? Number(a[0]) : null;
        // Zuletzt BESTÄTIGTER Strom bleibt neben dem versuchten erhalten — beide
        // können an der Box stehen (Codex 7b3273db, P1).
        const confirmedCurrentA = r?.ok === true ? amps
          : (prev?.cmd === 'charge' && prev.identity === tgt.identity ? prev.confirmedCurrentA ?? null : null);
        // Von DVhub gestartet (Plan, „Sofort laden“) bleibt gestartet, auch wenn
        // danach nur noch die Grenze nachgeführt wird.
        const dvhubStarted = !handCommand && (!capOnlyCommand || (prev?.cmd === 'charge' && prev.identity === tgt.identity && prev.dvhubStarted === true));
        const hand = handCommand || (capOnlyCommand && prev?.identity === tgt.identity && prev?.hand === true);
        const keepMax = restoringCommand && prev?.identity === tgt.identity && Number(prev?.maxCurrentA) > 0;
        setOwned(key, { ...tgt, ...(keepMax ? { maxCurrentA: Number(prev.maxCurrentA) } : {}), ...capFields(prev, tgt.identity), cmd: 'charge', currentA: amps, confirmedCurrentA, confirmed: r?.ok === true, gridCap: prevCap, dvhubStarted, ...(hand ? { hand: true } : {}), ...phaseFields(prev, tgt.identity), at: new Date(now()).toISOString() });
        return r;
      };
    }
    if (typeof c.stop === 'function') {
      wrapped.stop = async ({ resend: forceResend = false } = {}) => {
        // evcc: „Stopp“ in einen eigenen Modus (pv/minpv, Rückkehr) gibt frei.
        const frees = c.type === 'evcc' && bc?.stopMode !== 'off';
        if (frees && !neutralizing) {
          if (!limitsKnown()) return LIMITS_UNKNOWN;
          if (evccBlocked(tgt.loadpoint, bc?.stopMode)) return HELD;
        }
        noteAttempt(bc?.stopMode || null);
        const proofKey = c.type === 'evcc' ? `${key}:off` : key;
        const lim = neutralizing || c.type === 'evcc' ? null : chargeLimit(tgt, bc);
        const before = boxMax.get(proofKey);
        const resend = forceResend || (before != null && before.amps == null) || (lim != null && before?.amps === 0 && await chargingAbove(c, { capW: 0, amps: 0 }));
        if (frees) boxMax.delete(proofKey);
        else {
          // Ein Stopp senkt nur: höchstens das bisher Nachgewiesene (§ 14a).
          const upTo = before && before.identity === tgt.identity ? (before.amps == null ? before.upTo ?? null : before.reqA ?? before.amps) : null;
          boxMax.set(proofKey, { identity: tgt.identity, amps: null, stopping: true, ...(upTo != null ? { upTo } : {}) });
        }
        const r = await c.stop({ limited: lim != null, resend });
        if (!frees) noteResult(proofKey, tgt.identity, r, 0);
        if (r?.ok) {
          const prev = owned.get(key);
          // Eine ausstehende evcc-Rückkehr überlebt einen Stopp (z. B. Not-Halt).
          setOwned(key, { ...tgt, ...capFields(prev, tgt.identity), cmd: 'stop', confirmed: true, gridCap: prev?.gridCap === true, restore: prev?.restore ?? null, ...phaseFields(prev, tgt.identity), at: new Date(now()).toISOString() });
        }
        return r;
      };
    }
    // release() gibt die Box an ihre eigene Regelung zurück. Bei evcc und
    // openWB ändert es nichts am Strom — dort bleibt der Datensatz.
    if (typeof c.release === 'function') {
      wrapped.release = async () => {
        const noop = RELEASE_NOOP_TYPES.includes(c.type);
        if (!noop && !neutralizing) {
          if (gridCapNow() != null) return HELD;
          if (!limitsKnown()) return LIMITS_UNKNOWN;
        }
        if (!noop) unsure();
        const r = await c.release();
        if (r?.ok && !noop) { setOwned(key, null); boxMax.delete(key); }
        return r;
      };
    }
    // Strom-Obergrenze (evcc: maxcurrent). Nie über die Grenze, nie freigeben,
    // solange eine gilt oder noch unbekannt ist.
    if (typeof c.limit === 'function') {
      wrapped.limit = async (wanted, { resume = false } = {}) => {
        let amps = wanted;
        if (!neutralizing && c.type !== 'evcc') {
          const lim = chargeLimit(tgt, bc);
          if (lim?.amps === 0) return limitStopped(await wrapped.stop());
          if (lim) amps = Math.min(Number(wanted), lim.amps);
        }
        unsure(amps);
        const proceed = () => neutralizing || (!isPaused() && !((c.type === 'evcc' ? null : chargeLimit(tgt, bc))?.amps < amps));
        const r = await c.limit(amps, ...(c.type === 'evcc' ? [] : [{ resume, stepwise: true, proceed }]));
        noteResult(key, tgt.identity, r, amps);
        return r;
      };
    }
    if (typeof c.unlimit === 'function') {
      wrapped.unlimit = async (...a) => {
        if (!neutralizing) {
          if (gridCapNow() != null) return HELD;
          if (!limitsKnown()) return LIMITS_UNKNOWN;
        }
        unsure();
        const r = await c.unlimit(...a);
        if (r?.ok) boxMax.delete(key);
        return r;
      };
    }
    return wrapped;
  }
  function markGridCap(bc, value) {
    const key = targetKey(bc);
    const e = owned.get(key);
    if (e && e.gridCap !== value) setOwned(key, { ...e, gridCap: value });
  }
  // Max erreicht (Laden beendet): { maxSocPct, since } oder null. Haltebereich
  // MAX_STOP_HOLD_PCT, damit eine kleine Schwankung des gemeldeten Ladestands
  // die Wallbox nicht wieder anlaufen lässt.
  let maxHold = null;
  let lastError = null;
  let lastPlan = [];
  let lastGeneratedAt = null;
  let lastPlanFetchedAt = 0;  // letzter ERFOLGREICHER Abruf der EOS-Loesung
  let usingStalePlan = false; // gerade Rueckfall auf den letzten Plan (fuer Log/Status)
  let lastTickAt = 0;
  // Ein Takt bzw. eine Override-Aenderung zur Zeit. Der 30-s-Takt ueberspringt,
  // wenn schon etwas laeuft; Knopfdruck und erzwungene Takte warten.
  let inflight = null;
  let loading = true;
  try {
    const saved = loadOverride();
    if (saved && (saved.kind === 'stop' || Number(saved.powerW) > 0)) override = saved;
  } catch { /* kaputte Datei: ohne Override weiter */ }
  try {
    const list = loadOwned();
    for (const e of Array.isArray(list) ? list : []) {
      if (e && typeof e.charger === 'string' && ['charge', 'stop', 'limit'].includes(e.cmd)) {
        const rec = { ...e };
        // Altbestand ohne Menge: aus restore.expect / attemptedMode befüllen,
        // sonst wie früher „aus“ (Codex 0e351b52, P2 3).
        if (rec.charger === 'evcc' && !Array.isArray(rec.dvhubModes)) {
          const seed = [rec.restore?.expect, rec.attemptedMode].filter((m) => typeof m === 'string' && m);
          // Ohne Hinweis wie früher „off“ (Codex 1abbd9d7, P2).
          rec.dvhubModes = seed.length ? [...new Set(seed)] : ['off'];
        }
        owned.set(targetKey(rec), rec);
      }
    }
    // Eine Grenz-Vorgabe an einer direkten Box bleibt dort stehen (z. B.
    // OpenEVSE ohne auto_release): als letzten Befehl übernehmen, damit sie
    // nach dem Neustart wieder freigegeben werden kann.
    if (!override) {
      const cap = [...owned.values()].find((e) => e.gridCap && e.charger !== 'evcc');
      if (cap) lastSent = { key: null, charger: cap.charger, loadpoint: cap.loadpoint, identity: cap.identity ?? null, action: cap.cmd, currentA: null, gridCap: true, at: null };
    }
  } catch { /* kaputte Datei: ohne Override weiter */ }
  loading = false;
  const isStopOverride = () => override?.kind === 'stop';

  function persistOverride() {
    try { saveOverride(override); } catch (e) { pushLog('ev_override_persist_error', { error: e?.message || String(e) }); }
  }

  const commandKey = (bc, slot) => (slot.action === 'charge'
    ? `${bc.charger}:${bc.loadpoint}:charge:${slot.gridCapW != null ? wholeFor(bc.charger, slot.currentA) : slot.currentA}${slot.phases ? `:${slot.phases}p` : ''}`
    : `${bc.charger}:${bc.loadpoint}:stop:${bc.stopMode}`);

  // Direkt angesteuerte Wallboxen kennen keine evcc-Modi: "Stopp = Aus" heisst
  // nicht laden, "Stopp = PV/Min+PV" heisst Vorgabe zuruecknehmen — dann
  // regelt die Box selbst (z.B. OpenEVSE-PV-Divert).
  async function send(charger, bc, slot) {
    if (slot.action === 'charge') {
      // Phasen nur umschalten, wenn sie sich ändern (jede Umschaltung unterbricht die Ladung kurz).
      // Gemerkt wird je Ladepunkt und Gerät (nicht der letzte Befehl
      // überhaupt — nach einem Ladepunkt-Wechsel gälte sonst der alte).
      if (slot.phases && !phasesHandsOff(targetKey(bc))) {
        const lp = (getEvccLoadpoints() || []).find((l) => Number(l?.id) === bc.loadpoint);
        // Nur auslassen, wenn evcc UND DVhubs letzter bestätigter Befehl
        // dieselbe Phasenzahl nennen: evcc kann von Hand umgestellt sein
        // (Codex 42a5d784), seine Meldung aber auch noch veraltet (Codex
        // 1c280569). Im Zweifel erneut setzen — evcc tut dann nichts.
        // Maßgeblich ist die EINGESTELLTE Phasenzahl, wenn evcc sie meldet: die
        // aktiven Phasen hängen nach einer Umschaltung (auch DVhubs Rückkehr
        // auf „automatisch“) bis zur nächsten Abfrage nach — sonst liefe ein
        // einphasiger Slot mit 12 A auf „automatisch“ dreiphasig (Codex
        // 3d2078cb, P1). „Automatisch“ lädt bei „Sofort laden“ mit allen Phasen
        // und genügt für drei.
        const configured = configuredPhasesOf(lp?.phasesConfigured);
        const reported = Number(lp?.phasesActive) || null;
        const settled = configured !== null ? (configured === slot.phases || (configured === 0 && slot.phases === 3)) : reported === slot.phases;
        const ours = charger.dvhubPhases?.() ?? null;
        if (!settled || (ours !== null && ours !== slot.phases)) {
          // Mehr Phasen: erst den Strom bestätigen (wie im Wrapper), sonst
          // liefe der alte einphasige Strom dreiphasig weiter (Codex d31e5119).
          if (slot.phases === 3 && typeof charger.limit === 'function') {
            const lim = await charger.limit(slot.currentA);
            if (!lim?.ok) return lim || { ok: false, error: 'maxcurrent failed' };
            if (lastSent) lastSent = { ...lastSent, key: null };
          }
          // Not-Halt mitten in der Folge (Strom → Phasen → Laden): ab hier
          // nichts mehr schreiben („als ob aus“, emergency-stop/policy.js).
          if (isPaused()) return PAUSED;
          const ph = await charger.setPhases(slot.phases);
          if (!ph?.ok) return ph || { ok: false, error: 'phases failed' };
          if (isPaused()) return PAUSED;
        }
      }
      return charger.charge(slot.currentA, { phases: slot.phases || bc.phases });
    }
    if (charger.type !== 'evcc' && bc.stopMode !== 'off') return charger.release();
    return charger.stop();
  }

  // Sicherheits-Pause (§14a oder Netzanschluss: Grenze unter dem Mindeststrom):
  // wirklich nicht laden — evcc im Modus „aus“, eine direkte Box mit stop(),
  // egal welcher Stopp-Modus eingestellt ist. „pv“/„minpv“ lüde sonst weiter
  // bzw. gäbe die Box an ihre eigene Regelung zurück (Codex b2f1ccd, P1).
  function hardStopper(cfg, bc, charger) {
    return charger.type === 'evcc' ? getCharger(cfg, { ...bc, stopMode: 'off' }) : charger;
  }

  // Beim Abschalten die eigene Vorgabe zuruecknehmen — sonst bliebe z.B. ein
  // "disabled"-Claim in der OpenEVSE stehen und das Auto laedt nie wieder.
  async function releaseIfNeeded(cfg, bc) {
    if (!lastSent) return null;
    const target = { ...bc, charger: lastSent.charger || bc.charger, loadpoint: lastSent.loadpoint ?? bc.loadpoint };
    const charger = getCharger(cfg, target);
    // Gespeicherter Befehl an ein Gerät, das nicht mehr eingetragen ist: das neue
    // nicht anfassen (Gesamtrunde 1, P1).
    if (lastSent.identity) {
      let curIdent;
      try { curIdent = typeof charger.identity === 'function' ? charger.identity() : wallboxIdentity(cfg, target.charger); } catch { curIdent = null; }
      if (curIdent == null) return { ok: false, skipped: 'identity_unknown' };
      if (curIdent !== lastSent.identity) {
        pushLog('ev_owned_identity_changed', { charger: target.charger }, 'warn');
        setOwned(targetKey(target), null);
        lastSent = null;
        return { ok: true, skipped: 'identity_changed' };
      }
    }
    // Mit Grenze (oder solange sie nach dem Start unbekannt ist) gibt DVhub
    // nichts frei: Eine andere Box bleibt, wie sie ist, bis die Grenze endet
    // (releaseOrphans). Die eingestellte übernimmt die Grenze direkt
    // (gridCapOnlyTick) — nie erst frei und dann begrenzt.
    if (charger.type !== 'evcc' && (gridCapNow() != null || !limitsKnown())) {
      const here = targetKey(target) === targetKey(bc) && limitsKnown();
      const rec = owned.get(targetKey(target));
      if (here && rec && rec.limitOnly !== true && hasLimitApi(charger)) {
        setOwned(targetKey(target), { ...rec, limitOnly: true, origMaxCurrentA: rec.origMaxCurrentA ?? rec.maxCurrentA ?? bc.maxCurrentA });
      } else if (!here || rec?.limitOnly !== true) {
        lastSent = { ...lastSent, key: null, override: false };
        return { ok: true, held: true };
      }
    }
    // Reine Obergrenze (Fable R1 P2-5): Strom von vorher zurück.
    const limitRec = owned.get(targetKey(target));
    if (limitRec?.limitOnly === true && charger.type !== 'evcc' && typeof charger.unlimit === 'function') {
      // Steht an DIESER Box noch eine Grenze (z. B. Ende von „Sofort laden“
      // unter einem Deckel): nicht erst den Strom von vorher, sondern direkt
      // an die Grenze übergeben (Codex 3a1d403f, P1).
      if (getGridCapW() != null && targetKey(target) === targetKey(bc)) {
        const handed = await gridCapOnlyTick(cfg, bc, true);
        if (handed) return handed;
      }
      const res = await undoLimit(charger, targetKey(target), limitRec);
      if (res?.ok) {
        pushLog('eos_wallbox_unlimited', { charger: charger.type, currentA: limitRec.origMaxCurrentA ?? null });
        lastSent = null;
      }
      return res;
    }
    // openWB ohne übergeordneten Regler: release() tut nichts, die letzte
    // Vorgabe bliebe stehen. Nach einer Grenz-Vorgabe bekommt die Box ihren
    // vollen Strom zurück (Gesamtprüfung 5, P2).
    const wasGridCap = lastSent.gridCap === true || owned.get(targetKey(target))?.gridCap === true;
    // openWB unter einer noch aktiven Grenze: nicht auf vollen Strom — die
    // Grenze setzt danach gridCapOnlyTick (Codex 9d293571, P1).
    if (charger.type === 'openwb' && getGridCapW() != null) {
      // Alten Befehl ungültig machen, damit die Grenz-Vorgabe wirklich neu
      // rausgeht (Codex f42f6217, P2).
      lastSent = { ...lastSent, key: null };
      return { ok: true, held: true };
    }
    // Strom zurückgeben ist keine neue Ladung: die Herkunft bleibt (Codex
    // 526a2f95, P2 — sonst gälte eine begrenzte Handladung nach verlorener
    // Quittung als von DVhub gestartet).
    const res = charger.type === 'openwb' && wasGridCap
      ? await capOnly(() => charger.charge(bc.maxCurrentA), { restoring: true })
      : await charger.release();
    if (res?.ok) {
      pushLog('eos_wallbox_released', { charger: charger.type });
      lastSent = null;
      // openWB: Strom zurückgegeben — DVhub gibt dort nichts mehr vor.
      if (charger.type === 'openwb' && wasGridCap) setOwned(targetKey(target), null);
    }
    return res;
  }

  // Wallbox gewechselt (Punkt 3): direkte Boxen, die nicht mehr eingestellt
  // sind, an denen DVhub aber noch etwas vorgibt. Solange eine Grenze steht,
  // bleibt die alte Box, wie sie ist (also auch gedeckelt); die Grenze gilt an
  // der neuen. Ohne Grenze gibt DVhub sie frei (openWB: voller Strom zurück).
  // Ist dort inzwischen ein anderes Gerät eingetragen: nicht anfassen.
  async function releaseOrphans(cfg, bc) {
    const curKey = targetKey(bc);
    for (const e of [...owned.values()]) {
      const key = targetKey(e);
      if (e.charger === 'evcc' || key === curKey) continue;
      if (getGridCapW() != null || !limitsKnown()) continue;
      const ch = getCharger(cfg, { ...bc, charger: e.charger, loadpoint: e.loadpoint });
      // Vorübergehend nicht erreichbar: Datensatz behalten (Codex a2686af7, P1).
      if (!ch?.isConfigured?.()) continue;
      let curIdent;
      try { curIdent = typeof ch.identity === 'function' ? ch.identity() : wallboxIdentity(cfg, e.charger); } catch { curIdent = null; }
      if (e.identity && curIdent == null) continue; // gerade nicht auflösbar
      if (e.identity && e.identity !== curIdent) {
        pushLog('ev_owned_identity_changed', { charger: e.charger }, 'warn');
        setOwned(key, null);
        continue;
      }
      // openWB: voller Strom der damaligen Einstellung (Codex a2686af7, P2).
      // Reine Obergrenze: Strom von vorher (Fable R1 P2-5).
      const res = e.limitOnly === true && typeof ch.unlimit === 'function' ? await undoLimit(ch, key, e)
        : (e.charger === 'openwb' ? await ch.charge(e.maxCurrentA ?? bc.maxCurrentA) : await ch.release());
      if (res?.ok) {
        setOwned(key, null);
        if (lastSent && targetKey({ charger: lastSent.charger, loadpoint: lastSent.loadpoint }) === key) lastSent = null;
        pushLog('ev_previous_wallbox_released', { charger: e.charger });
      }
    }
  }

  // Wirksamer Deckel eines evcc-Ladepunkts: am eingestellten der gemeinsame
  // (§14a und Netzanschluss, kleinster gilt), an weiteren der des Wächters.
  function loadpointCapW(lpId, bc) {
    const sel = bc.charger === 'evcc' && Number(lpId) === bc.loadpoint;
    // Bis eben eingestellt und begrenzt (capSelected): Die gemeinsame Grenze
    // gilt dort weiter, bis sie endet.
    const caps = [
      sel || owned.get(`evcc:${Number(lpId)}`)?.capSelected === true ? getGridCapW() : null,
      sel ? null : getDeviceCapW(`wallbox:evcc:${lpId}`)
    ].filter((w) => w != null && Number.isFinite(Number(w))).map(Number);
    return caps.length ? Math.min(...caps) : null;
  }

  // Phasen und Mindeststrom eines evcc-Ladepunkts (seine eigenen Werte).
  // „now“ schaltet einen umschaltbaren Ladepunkt auf alle Phasen — auch wenn er
  // gerade noch einphasig lädt (außer fest auf eine Phase eingestellt).
  function loadpointParams(lp, bc, mode = lp?.mode) {
    const allPhases = mode === 'now' && lp?.phases1p3p === true && Number(lp?.phasesConfigured) !== 1;
    const ph = allPhases ? 3 : [1, 2, 3].includes(Number(lp?.phasesActive)) ? Number(lp.phasesActive)
      : ([1, 2, 3].includes(Number(lp?.phasesConfigured)) ? Number(lp.phasesConfigured) : bc.phases);
    const minA = Math.max(NORM_MIN_A, Number(lp?.minCurrentA) >= 6 ? Number(lp.minCurrentA) : bc.minCurrentA);
    return { ph, minA };
  }
  // Grenze an diesem Ladepunkt noch nicht nachgewiesen eingehalten? Ein „aus“
  // ist streng genug, auch wenn inzwischen wieder mehr erlaubt wäre.
  function evccUnproven(lp, bc) {
    const cap = loadpointCapW(lp.id, bc);
    if (cap == null) return false;
    const key = `evcc:${Number(lp.id)}`;
    const ident = wallboxIdentity(getCfg() || {}, 'evcc');
    if (proven(`${key}:off`, ident, 0)) return false;
    const { ph, minA } = loadpointParams(lp, bc);
    const capA = Math.floor(cap / (bc.voltageV * ph));
    return capA < minA ? mayRetry(key, 0) : !proven(key, ident, capA) && mayRetry(key, capA);
  }
  // Darf evcc gerade nicht in einen Lademodus? Grenze unter dem Mindeststrom
  // oder maxcurrent darunter noch nicht nachgewiesen.
  function evccBlocked(lpId, mode) {
    const bc = resolveEvccBridgeConfig(getCfg() || {});
    const cap = loadpointCapW(lpId, bc);
    if (cap == null) return false;
    const { ph, minA } = loadpointParams(findLoadpoint(lpId), bc, mode);
    const capA = Math.floor(cap / (bc.voltageV * ph));
    return capA < minA || !proven(`evcc:${Number(lpId)}`, wallboxIdentity(getCfg() || {}, 'evcc'), capA);
  }
  // § 14a (gridCapBoundW): Ein eigener Phasenbefehl auf mehr als eine Phase
  // (oder die Rückkehr dahin) ist unterwegs oder noch nicht in einer neueren
  // evcc-Abfrage angekommen — evcc kann schon dreiphasig laden, während die
  // letzte Meldung noch eine Phase zeigt. Dann dreiphasig rechnen.
  function phasesUpPending(key, ident) {
    const e = owned.get(key);
    if (!e || (e.identity != null && ident != null && e.identity !== ident)) return false;
    // Befehl bzw. Rückkehr auf mehr als eine Phase, sonst eine abgeschlossene
    // Rückkehr dahin. Gilt nur, bis eine evcc-Abfrage nach dem Befehl vorliegt
    // (ohne Abfragezeit: EV_PHASE_SETTLE_MS) — danach zählt, was evcc meldet,
    // auch wenn der Befehl gescheitert ist (sonst bliebe es dauerhaft dreiphasig).
    let at;
    if ((e.phasesTried != null && Number(e.phasesTried) !== 1)
      || (e.phasesRestoring === true && e.phasesPrev != null && Number(e.phasesPrev) !== 1)) {
      at = Date.parse(e.phasesAt || '');
    } else if (e.phasesRestored && Number(e.phasesRestored.to) !== 1) {
      at = Date.parse(e.phasesRestored.at || '');
    } else return false;
    if (!Number.isFinite(at)) return false;
    let polledAt;
    try { const v = Number(getEvccPolledAt()); polledAt = Number.isFinite(v) && v > 0 ? v : null; } catch { polledAt = null; }
    return polledAt !== null ? polledAt <= at : now() - at < EV_PHASE_SETTLE_MS;
  }

  function findLoadpoint(lpId) {
    try { return (getEvccLoadpoints() || []).find((l) => Number(l?.id) === Number(lpId)) || null; } catch { return null; }
  }

  // Rückkehr des Modus erst, wenn ein stehender Deckel als maxcurrent quittiert
  // ist (evccCapTick) — nie mit dem alten Strom (Codex a7aacda4, P1). Unter dem
  // Mindeststrom bleibt der Ladepunkt aus.
  function restoreBlocked(key, lpId, bc) {
    const e = owned.get(key);
    if (e?.limitOff === true || !limitsKnown()) return true;
    const cap = loadpointCapW(lpId, bc);
    if (cap == null) return false;
    if (!(e?.gridCap === true && e.limitA != null)) return true;
    // Gegen den Deckel von JETZT prüfen — er kann sich während der Abfrage
    // verschärft haben (Codex b18d6c54, P1).
    const { ph, minA } = loadpointParams(findLoadpoint(lpId), bc, e.restore?.mode);
    const capA = Math.floor(cap / (bc.voltageV * ph));
    return capA < minA || e.limitA > capA;
  }

  // Der eine Übergang der evcc-Rückkehr (Punkt 4). Läuft in runTick, also im
  // Lock und nie im Not-Halt.
  async function applyPendingRestore(cfg, bc) {
    for (const e of pendingRestores()) {
      const key = targetKey(e);
      // Rückkehr verworfen: DVhubs Eigentums-Phase an den Modi ist vorbei.
      const drop = (why) => { setOwned(key, { ...(owned.get(key) || e), restore: null, dvhubModes: [], capOffTried: false }); pushLog('ev_override_restore_dropped', { loadpoint: e.loadpoint, mode: e.restore.mode, reason: why }); };
      // Rückkehr erfolgreich (frisch gelesen bestätigt): Menge leeren.
      const done = () => {
        const cur = owned.get(key);
        // Auch das Lade-Eigentum endet: DVhub hat die Kontrolle zurückgegeben
        // (Codex 1abbd9d7, P2) — Deckel-Felder bleiben.
        if (cur) setOwned(key, { ...cur, restore: null, dvhubModes: [], capOffTried: false, ...(cur.cmd === 'charge' ? { cmd: 'stop', confirmed: true } : {}) });
        pushLog('ev_override_restored', { loadpoint: e.loadpoint, mode: e.restore.mode });
        if (lastSent && targetKey({ charger: lastSent.charger, loadpoint: lastSent.loadpoint }) === key) lastSent = null;
      };
      if (e.identity && e.identity !== wallboxIdentity(cfg, 'evcc')) { drop('identity_changed'); continue; }
      // Steuert der Plan diesen Ladepunkt (Weitergabe mit Pro), gehört er dem Plan.
      if (bc.enabled && isProActive() !== false && bc.charger === 'evcc' && bc.loadpoint === e.loadpoint) { drop('plan'); continue; }
      // Der Wächter hält den Ladepunkt unter dem Mindeststrom: aus lassen. Sonst
      // sofort zurück — den Strom begrenzt danach evccCapTick über maxcurrent
      // (Christin 07.11.2026: kein Warten auf Luft für die volle Leistung).
      if (restoreBlocked(key, e.loadpoint, bc)) continue;
      const tgt = { ...bc, charger: 'evcc', loadpoint: e.loadpoint };
      const charger = getCharger(cfg, tgt);
      let st;
      try { st = await charger.status({ fresh: true }); } catch { st = null; }
      if (!st?.ok) continue; // unbekannt: nächster Takt
      const found = st.raw?.mode ?? null;
      // Ein früherer Rückkehr-Befehl hat gewirkt (Quittung fehlte): fertig.
      if (found === e.restore.mode && (owned.get(key)?.dvhubModes || []).includes(found)) { done(); continue; }
      // Vom Kunden geändert = frisch gelesener Modus ∉ DVhubs Menge.
      const modes = owned.get(key)?.dvhubModes || [];
      if (!modes.includes(found)) { drop('changed_by_user'); continue; }
      // Während der Abfrage kann der Not-Halt oder eine Pause gekommen sein.
      if (isPaused() || restoreBlocked(key, e.loadpoint, bc)) continue;
      const res = await getCharger(cfg, { ...tgt, stopMode: e.restore.mode }).stop();
      if (!res?.ok) continue; // Menge enthält jetzt auch den Rückkehr-Modus: nächster Takt prüft
      // Frisch gelesen bestätigen; sonst bleibt die Rückkehr offen.
      let ok2;
      try { ok2 = await charger.status({ fresh: true }); } catch { ok2 = null; }
      if (ok2?.ok && (ok2.raw?.mode ?? null) === e.restore.mode) done();
    }
  }

  // Aktueller evcc-Modus weicht von unserem letzten Befehl ab? Unbekannte
  // Modi (evcc „smart“ u.a.) kommen als null an und zaehlen als Abweichung.
  async function modeDrift(charger, expectedMode) {
    try {
      const st = await charger.status();
      if (!st?.ok) return null;
      const found = st.raw?.mode ?? null;
      return found === expectedMode ? null : { found };
    } catch {
      return null;
    }
  }

  // Override zu Ende (Uhrzeit, Abstecken, Beenden). Laeuft die EOS-Weitergabe,
  // setzt der naechste Befehl den Plan wieder durch; ist sie aus, bekommt die
  // Wallbox ihre eigene Regelung zurueck (evcc: der Modus von vor dem Override).
  // Rueckgabe: Ergebnis des Rueckstell-Befehls (null = keiner noetig).
  async function endOverride(reason, cfg, bc) {
    const ended = override;
    override = null;
    persistOverride();
    pushLog('ev_override_end', { reason, powerW: ended?.powerW ?? null, startedAt: ended?.startedAt ?? null });
    // Ziel des Overrides: dorthin gingen seine Befehle. Zurückgestellt wird
    // nur, wo DVhub wirklich etwas geschickt hat (auch ohne Quittung).
    const tgt = ended?.target
      || (lastSent?.override ? { charger: lastSent.charger || bc.charger, loadpoint: lastSent.loadpoint ?? bc.loadpoint } : null);
    if (!tgt || !(owned.has(targetKey(tgt)) || lastSent?.override)) return null;
    const mode = ended?.prevMode || bc.stopMode;
    // Rückkehr vormerken. Ob evcc dann noch in DVhubs Zustand steht, prüft
    // applyPendingRestore gegen die Menge der DVhub-Modi (dvhubModes).
    const hint = (why) => {
      const key = targetKey({ charger: 'evcc', loadpoint: tgt.loadpoint ?? bc.loadpoint });
      const e = owned.get(key) || { charger: 'evcc', loadpoint: tgt.loadpoint ?? bc.loadpoint, identity: wallboxIdentity(cfg, 'evcc'), cmd: 'stop', confirmed: false, gridCap: false };
      setOwned(key, { ...e, restore: { mode, reason: why, at: new Date(now()).toISOString() } });
      pushLog('ev_override_restore_deferred', { mode, loadpoint: tgt.loadpoint ?? null, reason: why });
    };
    // Im Not-Halt nichts schreiben. evcc: Modus von vorher NICHT nachholen
    // (Hinweis statt Automatik); eine direkte Box gibt runTick nach dem
    // Aufheben über releaseIfNeeded frei.
    // Läuft die EOS-Weitergabe (mit Pro), übernimmt der Plan — nach einem
    // Not-Halt eben erst nach dem Aufheben; kein Hinweis nötig.
    if (bc.enabled && isProActive() !== false) { if (lastSent) lastSent = { ...lastSent, key: null, override: false }; return null; }
    if (isPaused()) {
      if (tgt.charger === 'evcc') hint('paused');
      if (lastSent) lastSent = { ...lastSent, override: false };
      return { ok: true, paused: true };
    }
    if (tgt.charger === 'evcc') {
      const evccTgt = { ...bc, charger: 'evcc', loadpoint: tgt.loadpoint ?? bc.loadpoint };
      // Steht eine Leistungsgrenze, bleibt evcc aus: ein eigener evcc-Modus
      // (pv/minpv) hielte sie nicht ein. Den Modus von vorher stellt DVhub dann
      // nicht automatisch her — Hinweis statt aufgeschobener Rückkehr.
      // Nur ein Deckel UNTER dem Mindeststrom hält evcc aus (Rückkehr, sobald
      // der Wächter wieder Luft gibt); darüber kehrt der Modus sofort zurück und
      // evccCapTick begrenzt den Strom über maxcurrent.
      const capNow = getGridCapW();
      if (capNow != null && Number.isFinite(Number(capNow))
        && applyGridCap({ action: 'charge', currentA: evccTgt.maxCurrentA }, evccTgt, capNow).action === 'stop') {
        // Herkunft „Deckel“ VOR dem Befehl merken — kommt der Not-Halt
        // dazwischen, nimmt er dieses „aus“ zurück (Codex aecd3f38, P2).
        const capKey = targetKey(evccTgt);
        const ce = owned.get(capKey);
        if (ce && ce.capOffTried !== true) setOwned(capKey, { ...ce, capOffTried: true });
        const res = await hardStopper(cfg, evccTgt, { type: 'evcc' }).stop();
        if (!res?.ok) {
          // Sicherheits-Stopp nicht angekommen: aus dem „Sofort laden“ wird ein
          // „Laden stoppen“ — das wiederholt den harten Stopp in jedem Takt und
          // lässt das Laden nicht wieder aufleben (Codex bcbfaff1/fa219ab7, P1).
          // Es endet wie jedes „Laden stoppen“ (Knopf, Abstecken).
          override = {
            kind: 'stop', powerW: null, requestedW: null, startedAt: ended?.startedAt ?? new Date(now()).toISOString(), until: null,
            seenConnected: ended?.seenConnected === true, prevMode: ended?.prevMode, target: ended?.target, auto: 'grid_cap_stop_failed'
          };
          persistOverride();
          pushLog('ev_override_error', { charger: 'evcc', error: res?.error || 'stop failed', reason, keptAs: 'stop' }, 'warn');
          return res;
        }
        if (lastSent) lastSent = { ...lastSent, override: false, key: null };
        hint('grid_cap');
        return res;
      }
      if (capNow != null && Number.isFinite(Number(capNow))) {
        // Deckel über dem Mindeststrom: Rückkehr im folgenden Takt, sobald
        // evccCapTick den Strom als maxcurrent gesetzt hat (Codex a7aacda4, P1).
        if (lastSent) lastSent = { ...lastSent, override: false, key: null };
        hint('grid_cap');
        return { ok: true, deferred: true };
      }
      // evcc kennt kein „Vorgabe zuruecknehmen“ (release() tut nichts): ohne
      // bekannten Vorher-Modus bliebe es in „now“ und luede weiter. Dann gilt
      // der Stopp-Modus der Bruecke.
      const res = await getCharger(cfg, { ...evccTgt, stopMode: mode }).stop();
      if (res?.ok) {
        lastSent = null;
        // Direkt zurückgegeben: die Modus-Phase von DVhub ist vorbei (Codex 1abbd9d7, P2).
        const k = targetKey(evccTgt);
        const cur = owned.get(k);
        if (cur) setOwned(k, { ...cur, dvhubModes: [] });
      }
      else pushLog('ev_override_error', { charger: 'evcc', error: res?.error || 'stop failed', reason });
      return res;
    }
    // Direkte Box: deren Vorgabe zurücknehmen (auch wenn der Befehl ohne
    // Quittung blieb und es deshalb keinen letzten Befehl gibt).
    if (!lastSent) {
      const e = owned.get(targetKey(tgt));
      if (e) lastSent = { key: null, charger: e.charger, loadpoint: e.loadpoint, action: e.cmd, currentA: null, at: null };
    }
    return releaseIfNeeded(cfg, bc);
  }

  // Ein Takt im Override: laden mit der gewaehlten Leistung bzw. nicht laden,
  // EOS-Plan egal. Rueckgabe null = Override ist gerade zu Ende gegangen,
  // normaler Takt folgt. `paused`: Not-Halt — ein Stopp wird gehalten, aber
  // nicht beendet (Ende hiesse: Laden wieder erlauben).
  async function overrideTick(cfg, bc, force, { paused = false } = {}) {
    if (!paused && override.until && Date.parse(override.until) <= now()) {
      await endOverride('expired', cfg, bc);
      return null;
    }
    const charger = getCharger(cfg, bc);
    if (!charger.isConfigured()) return { ok: false, skipped: `${bc.charger} not configured` };
    // Lizenz weg: Override beenden statt ihn endlos stehen zu lassen.
    if (isProActive() === false) {
      await endOverride('pro required', cfg, bc);
      return { ok: false, skipped: 'pro required' };
    }

    // Ziel dieses Overrides merken: der Not-Halt erkennt daran, welcher
    // Merker zum laufenden „Sofort laden“ gehört (Codex bad876b1).
    override.target = { charger: bc.charger, loadpoint: bc.loadpoint };

    let st;
    try { st = await charger.status(); } catch { st = null; }
    if (st?.ok && st.connected === true && !override.seenConnected) {
      override.seenConnected = true;
      persistOverride();
    }
    // Erst nach dem Anstecken zaehlt Abziehen als Ende — so kann man den
    // Knopf druecken und danach einstecken.
    if (!paused && st?.ok && st.connected === false && override.seenConnected) {
      await endOverride('unplugged', cfg, bc);
      return null;
    }

    if (override.kind === 'stop') {
      // „Laden stoppen“: wirklich nicht laden — evcc im Modus off (nicht der
      // eingestellte Stopp-Modus, der bei pv/minpv weiter mit PV laedt), eine
      // direkte Box mit stop() (nicht release()).
      const key = `${bc.charger}:${bc.loadpoint}:override:stop`;
      if (!force && lastSent?.key === key) {
        const drift = charger.type === 'evcc' && st?.ok && (st.raw?.mode ?? null) !== 'off';
        if (!drift) {
          lastError = null;
          // „Laden stoppen“ beendet DVhubs Ladung: eigene Phasen zurück.
          await restorePhases(cfg, bc, 'override_stop');
          return { ok: true, unchanged: true, override: true };
        }
        pushLog('eos_evcc_mode_corrected', { loadpoint: bc.loadpoint, found: st.raw?.mode ?? null, expected: 'off', override: true });
      }
      const stopper = charger.type === 'evcc' ? getCharger(cfg, { ...bc, stopMode: 'off' }) : charger;
      const res = await stopper.stop();
      if (!res?.ok) {
        lastError = res?.error || 'wallbox write failed';
        pushLog('ev_override_error', { charger: charger.type, error: lastError, kind: 'stop' });
        return { ok: false, error: lastError, override: true };
      }
      lastError = null;
      lastSent = {
        key, charger: bc.charger, action: 'stop', currentA: null, chargePowerW: 0, loadpoint: bc.loadpoint,
        mode: 'off', released: false, override: true, slotTs: null, at: new Date(now()).toISOString()
      };
      pushLog('ev_override_command', lastSent);
      await restorePhases(cfg, bc, 'override_stop');
      return { ok: true, sent: lastSent, override: true };
    }

    // Einphasig (Auto lädt nur einphasig oder der Kunde hat in evcc 1 Phase
    // gewählt): Strom für eine Phase, höchstens die Schieflast-Grenze; liegt
    // der Mindeststrom darüber, nicht laden — hart aus (Codex 701bde37). Die
    // Netzanschluss-Grenze bleibt dreiphasig gerechnet (die strengere Lesart).
    const onePhase = bc.phases === 1 || (charger.type === 'evcc' && phasesHandsOff(targetKey(bc)) && customerPhases(bc) === 1);
    let capped = applyGridCap({ action: 'charge', currentA: powerToCurrentA(override.powerW, onePhase ? { ...bc, phases: 1 } : bc) }, bc, getGridCapW());
    if (onePhase && bc.minCurrentA > bc.onePhaseMaxA) capped = { action: 'stop', currentA: null, gridCapW: null, onePhaseBlocked: true };
    if (capped.action === 'stop') {
      // §14a-Grenze unter dem Mindeststrom: „Sofort laden“ pausiert, bis die
      // Steuerbox die Grenze aufhebt.
      const key = `${bc.charger}:${bc.loadpoint}:override:grid-cap`;
      // evcc inzwischen von außen umgestellt (z. B. „now“): erneut „aus“
      // (Codex d4e3104f, P1 — wie in den anderen Override-Zweigen).
      const drift = charger.type === 'evcc' && st?.ok && (st.raw?.mode ?? null) !== 'off';
      if (force || lastSent?.key !== key || drift) {
        if (drift && lastSent?.key === key) pushLog('eos_evcc_mode_corrected', { loadpoint: bc.loadpoint, found: st.raw?.mode ?? null, expected: 'off', override: true });
        const res = await hardStopper(cfg, bc, charger).stop();
        if (!res?.ok) return { ok: false, error: res?.error || 'wallbox write failed', override: true };
        // override: true — sonst stellte endOverride() den evcc-Modus von
        // vorher nicht wieder her (Codex 74f9a362, P2).
        lastSent = {
          key, charger: bc.charger, action: 'stop', currentA: null, loadpoint: bc.loadpoint,
          mode: charger.type === 'evcc' ? 'off' : null, released: false, override: true,
          gridCapW: capped.gridCapW, at: new Date(now()).toISOString()
        };
          pushLog('ev_override_grid_cap', { capW: capped.gridCapW });
      }
      return { ok: true, override: true, gridCapW: capped.gridCapW };
    }
    const currentA = capped.currentA;
    const key = `${bc.charger}:${bc.loadpoint}:override:${capped.gridCapW != null ? wholeFor(bc.charger, currentA) : currentA}`;
    if (!force && lastSent?.key === key) {
      const drift = charger.type === 'evcc' && st?.ok && (st.raw?.mode ?? null) !== 'now';
      if (!drift) { lastError = null; return { ok: true, unchanged: true, override: true }; }
      pushLog('eos_evcc_mode_corrected', { loadpoint: bc.loadpoint, found: st.raw?.mode ?? null, expected: 'now', override: true });
    }
    const result = await charger.charge(currentA);
    // Not-Halt mitten in „erst drei Phasen, dann laden“: kein Fehler, nur still.
    if (result === PAUSED) return { ok: false, skipped: 'paused', override: true };
    if (result === LIMITS_UNKNOWN) return { ok: false, skipped: 'limits_unknown', override: true };
    if (!result?.ok && !result?.stopped) {
      lastError = result?.error || 'wallbox write failed';
      pushLog('ev_override_error', { charger: charger.type, error: lastError });
      return { ok: false, error: lastError, override: true };
    }
    lastError = null;
    // Ein fremder Auftrag an der Box, der weniger erlaubt als wir wollen?
    const foreign = st?.foreignClaim;
    if (foreign && (foreign.state === 'disabled' || (foreign.chargeCurrentA != null && foreign.chargeCurrentA < currentA))) {
      lastError = `Ein anderer Regler hält an der Wallbox einen eigenen Auftrag (${foreign.state === 'disabled' ? 'gesperrt' : foreign.chargeCurrentA + ' A'}) — der Ladestrom lässt sich nicht erhöhen.`;
      pushLog('wallbox_foreign_claim', { charger: charger.type, wantedA: currentA, foreign });
    }
    // Herkunft: gedeckelt (Grenze) oder normal — ein quittierter normaler
    // Befehl löst eine alte Grenz-Herkunft ab (Codex fa219ab7, P2).
    markGridCap(bc, capped.gridCapW != null);
    chargeKeyFor = (a) => `${bc.charger}:${bc.loadpoint}:override:${wholeFor(bc.charger, a)}`;
    lastSent = {
      key,
      charger: bc.charger,
      action: result.stopped ? 'stop' : 'charge',
      currentA: result.stopped ? null : currentA,
      chargePowerW: override.powerW,
      loadpoint: bc.loadpoint,
      mode: result.stopped ? 'off' : 'now',
      released: false,
      override: true,
      slotTs: null,
      at: new Date(now()).toISOString()
    };
    pushLog('ev_override_command', lastSent);
    return { ok: true, sent: lastSent, override: true };
  }

  async function locked(fn) {
    while (inflight) { try { await inflight; } catch { /* egal */ } }
    const run = (async () => fn())();
    inflight = run;
    try { return await run; } finally { if (inflight === run) inflight = null; }
  }

  // Nur die §14a-Grenze durchsetzen (keine EOS-Steuerung, kein „Sofort laden“).
  async function gridCapOnlyTick(cfg, bc, force = false) {
    const capW = getGridCapW();
    if (capW == null || !Number.isFinite(Number(capW)) || bc.charger === 'evcc') return null;
    const charger = getCharger(cfg, bc);
    if (!charger.isConfigured()) return null;
    // Ohne Grenze lädt die Box mit ihrem Höchststrom; mit Grenze höchstens der Anteil.
    const slot = applyGridCap({ action: 'charge', currentA: bc.maxCurrentA }, bc, capW);
    // Fable R1 P2-5: nur begrenzen, nicht übernehmen — wo die Box eine reine
    // Strom-Obergrenze kennt. Unter dem Mindeststrom bleibt es beim Stopp.
    if (slot.action === 'charge' && limitOnlyCapable(cfg, charger, bc)) return limitOnlyTick(cfg, bc, charger, slot, capW, force);
    const key = `${bc.charger}:${bc.loadpoint}:p14a:${slot.action}:${slot.currentA == null ? '' : wholeFor(bc.charger, slot.currentA)}`;
    // Erzwungen (Wächter: Deckel geändert oder nicht befolgt): ohne Dubletten-Filter.
    // Unverändert nur, solange an der Box etwas nachgewiesen ist — nach dem
    // Not-Halt (Nachweis gelöscht) geht der Grenz-Befehl neu hinaus (§ 14a).
    const proof = boxMax.get(targetKey(bc));
    const unproven = !proof || proof.identity !== charger.limitIdentity;
    if (!force && lastSent?.key === key && !unproven) return { ok: true, unchanged: true, gridCapW: Number(capW) };
    if (slot.action === 'charge' && !limitsKnown()) return { ok: false, skipped: 'limits_unknown' };
    // Ohne Nachweis wirklich schreiben (nicht am Schreib-Merker des Treibers hängen bleiben).
    const res = await capOnly(() => (slot.action === 'stop' ? charger.stop(unproven ? { resend: true } : undefined) : charger.charge(slot.currentA, unproven ? { resend: true } : undefined)));
    if (!res?.ok && !res?.stopped) {
      lastError = res?.error || 'wallbox write failed';
      pushLog('paragraph14a_wallbox_error', { charger: charger.type, error: lastError });
      return { ok: false, error: lastError };
    }
    chargeKeyFor = (a) => `${bc.charger}:${bc.loadpoint}:p14a:charge:${wholeFor(bc.charger, a)}`;
    lastSent = { key, charger: bc.charger, action: res.stopped ? 'stop' : slot.action, currentA: res.stopped ? null : slot.currentA ?? null, loadpoint: bc.loadpoint, at: new Date(now()).toISOString(), gridCap: true };
    markGridCap(bc, true);
    // mode 'charge': Box ohne reine Strom-Obergrenze — die Grenze geht als Ladebefehl raus.
    pushLog('paragraph14a_wallbox_capped', { charger: charger.type, capW: Number(capW), action: slot.action, currentA: slot.currentA ?? null, ...(slot.action === 'charge' ? { mode: 'charge' } : {}) });
    return { ok: true, sent: lastSent, gridCapW: Number(capW) };
  }

  const hasLimitApi = (charger) => ['limit', 'unlimit', 'limitState'].every((k) => typeof charger?.[k] === 'function');

  // Fable R1 P2-5: Kann die direkte Box eine reine Strom-Obergrenze (limit,
  // unlimit, limitState — go-e, Wattpilot, OpenEVSE), und steuert DVhub sie
  // gerade nicht selbst (kein Datensatz oder nur die eigene Obergrenze)?
  function limitOnlyCapable(cfg, charger, bc) {
    if (bc.charger === 'evcc' || charger?.type === 'evcc' || !hasLimitApi(charger)) return false;
    const e = owned.get(targetKey(bc));
    return !e || e.limitOnly === true;
  }

  // Eigene Obergrenze zurücknehmen: hat DVhub die Box darunter gestoppt
  // (Deckel unter dem Mindeststrom) oder selbst laden lassen, erst freigeben,
  // dann den Strom von vorher. Scheitert der zweite Schritt, bleibt der
  // Datensatz als Obergrenze stehen (nächster Versuch nur noch unlimit).
  async function undoLimit(charger, key, rec) {
    if (rec.cmd !== 'limit') {
      const rel = await charger.release();
      if (!rel?.ok) return rel || { ok: false, error: 'release failed' };
    }
    const res = await charger.unlimit({ origCurrentA: rec.origMaxCurrentA ?? null });
    if (res?.ok) setOwned(key, null);
    else setOwned(key, { ...rec, cmd: 'limit' });
    return res;
  }

  async function limitOnlyTick(cfg, bc, charger, slot, capW, force) {
    const key = targetKey(bc);
    let ident;
    try { ident = typeof charger.identity === 'function' ? charger.identity() : wallboxIdentity(cfg, bc.charger); } catch { ident = null; }
    let e = owned.get(key) || null;
    if (e && e.identity && ident && e.identity !== ident) {
      // Anderes Gerät eingetragen: der alte Datensatz gilt nicht für dieses.
      pushLog('ev_owned_identity_changed', { charger: bc.charger }, 'warn');
      setOwned(key, null);
      e = null;
    }
    const cmdKey = `${bc.charger}:${bc.loadpoint}:cap-limit:${wholeFor(bc.charger, slot.currentA)}`;
    if (!force && e?.cmd === 'limit' && e.confirmed === true && lastSent?.key === cmdKey && proven(key, ident, slot.currentA)) return { ok: true, unchanged: true, gridCapW: Number(capW) };
    // Noch unbekannte Grenze: nie lockerer als bisher begrenzt.
    if (!limitsKnown() && !(e?.limitA != null && slot.currentA < e.limitA)) return { ok: false, skipped: 'limits_unknown' };
    const at = new Date(now()).toISOString();
    if (!e) {
      // Strom von vorher VOR dem ersten Befehl merken — eine verlorene Quittung
      // darf ihn nicht verlieren. Unlesbar: der Höchststrom der Einstellung.
      let st;
      try { st = await charger.status(); } catch { st = null; }
      const cur = Number(st?.currentA);
      const orig = st?.ok && Number.isFinite(cur) && cur >= 6 ? cur : bc.maxCurrentA;
      e = { charger: bc.charger, loadpoint: bc.loadpoint, identity: ident, maxCurrentA: bc.maxCurrentA, cmd: 'limit', limitOnly: true, origMaxCurrentA: orig, limitA: null, gridCap: true, confirmed: false, dvhubStarted: false, at };
      setOwned(key, e);
    }
    if (isPaused()) return { ok: false, skipped: 'paused' };
    // Hatte DVhub die Box gestoppt (Deckel unter dem Mindeststrom) oder selbst
    // laden lassen: Grenze und Freigabe in einem Schritt, Strom zuerst — nie
    // frei mit dem alten Strom (Codex 3a1d403f, P1).
    const resume = e.cmd !== 'limit';
    // Versuchte Grenze vor dem Befehl merken (limitTriedA), die zuletzt
    // quittierte bleibt (limitA): der Not-Halt erkennt beide (Codex 3a1d403f, P2).
    setOwned(key, { ...e, limitTriedA: slot.currentA, gridCap: true, confirmed: false, at });
    const res = await charger.limit(slot.currentA, { resume });
    if (!res?.ok) {
      lastError = res?.error || 'wallbox write failed';
      pushLog('paragraph14a_wallbox_error', { charger: charger.type, error: lastError });
      return { ok: false, error: lastError };
    }
    // Wieder reine Grenz-Vorgabe (auch nach einer Übergabe aus „Sofort laden“,
    // das gridCap gelöscht haben kann) — sonst fände der Neustart sie nicht
    // (Codex 38faa2d6, P2).
    setOwned(key, { ...(owned.get(key) || e), cmd: 'limit', limitA: slot.currentA, limitTriedA: null, gridCap: true, dvhubStarted: false, confirmed: true, at });
    lastSent = { key: cmdKey, charger: bc.charger, action: 'limit', currentA: slot.currentA, loadpoint: bc.loadpoint, identity: ident, at, gridCap: true };
    pushLog('paragraph14a_wallbox_capped', { charger: charger.type, capW: Number(capW), action: 'limit', currentA: slot.currentA });
    return { ok: true, sent: lastSent, gridCapW: Number(capW) };
  }

  // Not-Halt: eigene Obergrenzen an direkten Boxen einmal zurück — nur, wenn
  // sie frisch gelesen noch stehen (sonst hat jemand umgestellt: nichts senden).
  async function neutralizeDirectLimits(cfg, bc0, { released, skipped, errors }) {
    for (const e of [...owned.values()]) {
      if (e.charger === 'evcc' || e.limitOnly !== true || e.cmd !== 'limit') continue;
      const key = targetKey(e);
      const bc = { ...bc0, charger: e.charger, loadpoint: e.loadpoint ?? bc0.loadpoint };
      const charger = getCharger(cfg, bc);
      if (!charger?.isConfigured?.() || typeof charger.limitState !== 'function' || typeof charger.unlimit !== 'function') { skipped.push('not_configured'); continue; }
      let curIdent;
      try { curIdent = typeof charger.identity === 'function' ? charger.identity() : wallboxIdentity(cfg, e.charger); } catch { curIdent = null; }
      if (e.identity && curIdent == null) { skipped.push('state_unknown'); continue; }
      if (e.identity && e.identity !== curIdent) { setOwned(key, null); skipped.push('identity_changed'); continue; }
      // Zuletzt quittierte und zuletzt versuchte Grenze: steht eine davon, ist es DVhubs.
      const cands = [...new Set([e.limitA, e.limitTriedA].filter((a) => a != null && Number.isFinite(Number(a))).map(Number))];
      let known = cands.length > 0;
      let active = false;
      for (const a of cands) {
        let ds;
        try { ds = await charger.limitState({ limitA: a }); } catch { ds = null; }
        if (!ds?.known) { known = false; break; }
        if (ds.active) { active = true; break; }
      }
      const sameTarget = () => lastSent && targetKey({ charger: lastSent.charger || e.charger, loadpoint: lastSent.loadpoint ?? e.loadpoint }) === key;
      if (!known) { pushLog('ev_emergency_stop_state_unknown', { charger: e.charger }, 'warn'); skipped.push('state_unknown'); continue; }
      if (!active) { setOwned(key, null); if (sameTarget()) lastSent = null; skipped.push('not_dvhub_state'); continue; }
      const r = await charger.unlimit({ origCurrentA: e.origMaxCurrentA ?? null });
      if (!r?.ok) { errors.push(r?.error || 'wallbox unlimit failed'); continue; }
      setOwned(key, null);
      if (sameTarget()) lastSent = null;
      released.push(`${e.charger}:${e.loadpoint ?? bc0.loadpoint}`);
    }
  }

  // Netzanschluss-Deckel an evcc-Ladepunkten, die DVhub gerade NICHT selbst
  // steuert (kein Plan, kein „Sofort laden“ dort): evcc im eigenen Modus, von
  // Hand gestartet oder ein weiterer Ladepunkt. Deckel ≥ Mindeststrom →
  // maxcurrent (Modus bleibt); darunter Modus „aus“ mit Rückkehr. Ohne Deckel
  // → Ursprungsstrom zurück, den Modus stellt applyPendingRestore zurück.
  // force (Wächter: geändert oder nicht befolgt) sendet ohne Dubletten-Filter.
  // tightenOnly (limitsChanged, zwischen den Takten): nur, was noch nicht
  // nachgewiesen streng genug ist — nichts lockern oder zurückgeben.
  async function evccCapTick(cfg, bc, force, { tightenOnly = false } = {}) {
    let lps;
    try { lps = getEvccLoadpoints() || []; } catch { lps = []; }
    const commanded = bc.charger === 'evcc' && (override != null || (bc.enabled && isProActive() !== false)) ? bc.loadpoint : null;
    const ident = wallboxIdentity(cfg, 'evcc');
    for (const lp of lps) {
      const id = Number(lp?.id);
      if (!(id >= 1) || id === commanded) continue;
      if (isPaused()) return;
      const capW = loadpointCapW(id, bc);
      const key = `evcc:${id}`;
      const e = owned.get(key);
      const tgt = { ...bc, charger: 'evcc', loadpoint: id };
      if (e && e.identity && e.identity !== ident) { setOwned(key, null); continue; }
      if (tightenOnly && !evccUnproven(lp, bc)) continue;
      const base = e || { charger: 'evcc', loadpoint: id, identity: ident, cmd: 'limit', confirmed: true, gridCap: false };
      if (capW == null) {
        // Auch ein unquittierter Versuch (Ursprungsstrom gemerkt) wird
        // abgeglichen: Strom zurück, Merker weg (Codex b18d6c54, P2).
        if (!e?.gridCap && e?.origMaxCurrentA == null) continue;
        if (!limitsKnown()) continue;
        // Strom nur zurück, wenn DVhub ihn (vielleicht) gesenkt hat.
        if (e.origMaxCurrentA != null && (e.limitA != null || e.limitTried === true)) {
          const r = await getCharger(cfg, tgt).limit(e.origMaxCurrentA);
          if (!r?.ok) { pushLog('grid_connection_evcc_error', { loadpoint: id, error: r?.error || 'maxcurrent failed' }); continue; }
        }
        const next = { ...owned.get(key), gridCap: false, limitA: null, limitTried: false, limitOff: false, origMaxCurrentA: null, capSelected: false };
        // Offene Phasen-Rückkehr (phasesPrev) hält den Datensatz.
        setOwned(key, next.cmd === 'limit' && !next.restore && next.phasesPrev == null ? null : next);
        pushLog('grid_connection_evcc_released', { loadpoint: id, currentA: e.origMaxCurrentA ?? null });
        continue;
      }
      // Noch unbekannte Grenze: nur strenger als bisher, nie lockerer.
      if (!limitsKnown() && (e?.limitOff === true || (e?.limitA != null && Math.floor(capW / (bc.voltageV * loadpointParams(lp, bc).ph)) >= e.limitA))) continue;
      if (bc.charger === 'evcc' && id === bc.loadpoint && e?.capSelected !== true) setOwned(key, { ...(owned.get(key) || base), capSelected: true });
      const { ph, minA } = loadpointParams(lp, bc);
      const orig = e?.origMaxCurrentA ?? (Number(lp.maxCurrentA) >= 6 ? Number(lp.maxCurrentA) : bc.maxCurrentA);
      const capA = Math.min(orig, Math.floor(capW / (bc.voltageV * ph)));
      // Ursprungsstrom VOR dem ersten Befehl merken — eine verlorene Quittung
      // darf ihn nicht durch den schon gesenkten ersetzen (Codex Gesamtrunde, P2).
      if (e?.origMaxCurrentA == null) setOwned(key, { ...(owned.get(key) || base), origMaxCurrentA: orig });
      if (capA < minA) {
        if (!force && e?.limitOff === true && proven(`${key}:off`, ident, 0)) continue;
        const mode = e?.restore?.mode ?? (lp.mode && lp.mode !== 'off' ? lp.mode : null);
        // Rückkehr-Modus VOR dem Befehl merken — eine verlorene Quittung darf
        // ihn nicht verlieren (Gesamtrunde 2, P2).
        if (mode && !e?.restore) {
          setOwned(key, { ...(owned.get(key) || base), restore: { mode, reason: 'grid_cap', at: new Date(now()).toISOString() } });
        }
        // Das „aus“ kommt vom Deckel (nicht vom Not-Halt) — auch ohne Quittung
        // darf der Not-Halt es zurücknehmen (Codex 91a6ef65 / 526a2f95, P2).
        if (owned.get(key)?.capOffTried !== true) setOwned(key, { ...(owned.get(key) || base), capOffTried: true });
        const r = await hardStopper(cfg, tgt, { type: 'evcc' }).stop();
        if (!r?.ok) { pushLog('grid_connection_evcc_error', { loadpoint: id, error: r?.error || 'mode off failed' }); continue; }
        const cur = owned.get(key) || base;
        setOwned(key, { ...cur, gridCap: true, limitOff: true, origMaxCurrentA: orig });
        pushLog('grid_connection_evcc_paused', { loadpoint: id, capW, restoreMode: mode });
        continue;
      }
      if (!force && e?.limitA === capA && e?.limitOff !== true && proven(key, ident, capA)) continue;
      if (owned.get(key)?.limitTried !== true) setOwned(key, { ...(owned.get(key) || base), limitTried: true });
      const r = await getCharger(cfg, tgt).limit(capA);
      if (!r?.ok) { pushLog('grid_connection_evcc_error', { loadpoint: id, error: r?.error || 'maxcurrent failed' }); continue; }
      setOwned(key, { ...(owned.get(key) || base), gridCap: true, limitA: capA, limitOff: false, origMaxCurrentA: orig });
      pushLog('grid_connection_evcc_limited', { loadpoint: id, capW, currentA: capA });
    }
  }

  // Not-Halt (Fable R1 P2-2): DVhubs Netzanschluss-Deckel an evcc-Ladepunkten
  // einmal zurücknehmen — gesenkten maxcurrent auf den Ursprungsstrom, ein von
  // DVhub gesetztes „aus“ auf den Modus davor, aber nur, wenn evcc frisch
  // gelesen noch auf DVhubs Modus steht (sonst hat der Kunde umgestellt). Kein
  // zweiter Versuch: Scheitert ein Befehl, bleibt der Datensatz, und der Abgleich
  // nach dem Aufheben (evccCapTick, applyPendingRestore) holt ihn nach.
  // Ladepunkte, an denen DVhub selbst laden lässt (cmd „charge“), stoppt der
  // Not-Halt wie bisher.
  async function neutralizeEvccCaps(cfg, bc0, { released, skipped, errors }) {
    const ident = wallboxIdentity(cfg, 'evcc');
    for (const e of [...owned.values()]) {
      if (e.charger !== 'evcc' || e.cmd === 'charge') continue;
      const lowered = e.origMaxCurrentA != null && (e.limitA != null || e.limitTried === true);
      // Auch ein unquittiertes „aus“ (limitOff fehlt, Rückkehr und DVhub-Modi
      // stehen) — ob evcc noch darauf steht, entscheidet die frische Lesung
      // (Codex 91a6ef65, P2).
      const off = e.restore?.reason === 'grid_cap' && typeof e.restore.mode === 'string' && (e.limitOff === true || e.capOffTried === true);
      if (!lowered && !off) continue;
      const key = targetKey(e);
      if (e.identity && e.identity !== ident) { skipped.push('identity_changed'); continue; }
      const tgt = { ...bc0, charger: 'evcc', loadpoint: Number(e.loadpoint) >= 1 ? Number(e.loadpoint) : bc0.loadpoint };
      const charger = getCharger(cfg, tgt);
      if (!charger?.isConfigured?.()) { skipped.push('not_configured'); continue; }
      let ok = true;
      if (lowered) {
        // Ohne limit() kein Zurückstellen — dann den Merker nicht verwerfen.
        const r = typeof charger.limit === 'function' ? await charger.limit(e.origMaxCurrentA) : { ok: false, error: 'limit unsupported' };
        if (!r?.ok) { ok = false; errors.push(r?.error || 'maxcurrent failed'); }
      }
      let modeDone = !off;
      if (off) {
        let st;
        try { st = await charger.status({ fresh: true }); } catch { st = null; }
        const found = st?.ok ? (st.raw?.mode ?? null) : undefined;
        const modes = owned.get(key)?.dvhubModes || [];
        if (found === undefined) {
          skipped.push('state_unknown'); // im Zweifel nicht senden
        } else if (found === e.restore.mode) {
          modeDone = true; // steht schon dort
        } else if (!modes.includes(found)) {
          modeDone = true; // vom Kunden umgestellt: Rückkehr entfällt
        } else {
          const r = await getCharger(cfg, { ...tgt, stopMode: e.restore.mode }).stop();
          if (r?.ok) modeDone = true; else { ok = false; errors.push(r?.error || 'mode restore failed'); }
        }
      }
      if (!ok || !modeDone) continue;
      const cur = owned.get(key) || e;
      const next = { ...cur, gridCap: false, limitA: null, limitTried: false, limitOff: false, origMaxCurrentA: null, ...(off ? { restore: null, dvhubModes: [], capOffTried: false } : {}) };
      setOwned(key, next.cmd === 'limit' && !next.restore && next.phasesPrev == null ? null : next);
      released.push(`evcc:${tgt.loadpoint}`);
      pushLog('grid_connection_evcc_released', { loadpoint: tgt.loadpoint, currentA: lowered ? e.origMaxCurrentA : null, mode: off ? e.restore.mode : null, reason: 'emergency_stop' });
    }
  }

  // Phasen von außen umgestellt? (EV_PHASE_SETTLE_MS) Nur Buchführung im
  // eigenen Datensatz, kein Befehl an evcc — läuft deshalb auch im Not-Halt.
  function observePhases(cfg, bc) {
    if (bc.charger !== 'evcc') return;
    const key = targetKey(bc);
    const e = owned.get(key);
    const lp = findLoadpoint(bc.loadpoint);
    if (!e || !lp) { pendingPhase.delete(key); return; }
    if (e.identity && e.identity !== wallboxIdentity(cfg, 'evcc')) { pendingPhase.delete(key); return; }
    // Abgesteckt: der Ladevorgang ist vorbei — beim nächsten stellt DVhub die
    // Phasen wieder nach Plan ein.
    if (lp.connected === false) {
      pendingPhase.delete(key);
      if (e.phasesForeign) {
        setOwned(key, { ...e, phasesForeign: null });
        pushLog('ev_phases_returned', { loadpoint: bc.loadpoint, reason: 'unplugged' });
      }
      return;
    }
    if (e.phasesForeign) return;
    const ours = e.phases ?? null;
    const found = Number(lp.phasesConfigured);
    // Ohne eigenen Phasenbefehl oder ohne Einstellung in der Meldung: nichts
    // zu vergleichen. Die aktiven Phasen sind ein Messwert (evcc-Automatik,
    // einphasiges Auto) und zählen nicht.
    if (ours === null || lp.phasesConfigured === null || lp.phasesConfigured === undefined || ![0, 1, 3].includes(found)) { pendingPhase.delete(key); return; }
    // Eigene Rückkehr unterwegs (Quittung evtl. verloren): kein Fremdwert.
    if (found === ours || found === e.phasesTried || (e.phasesRestoring === true && found === e.phasesPrev)) { pendingPhase.delete(key); return; }
    const sentAt = Date.parse(e.phasesAt || '');
    const t = now();
    if (Number.isFinite(sentAt) && t - sentAt < EV_PHASE_SETTLE_MS) return;
    let polledAt;
    try { const v = Number(getEvccPolledAt()); polledAt = Number.isFinite(v) && v > 0 ? v : null; } catch { polledAt = null; }
    // Abfrage von vor dem eigenen Befehl (evcc gerade nicht erreichbar): veraltet.
    if (polledAt !== null && Number.isFinite(sentAt) && polledAt <= sentAt) return;
    const p = pendingPhase.get(key);
    if (!p || p.found !== found) { pendingPhase.set(key, { found, polledAt, at: t }); return; }
    const second = polledAt !== null && p.polledAt !== null ? polledAt > p.polledAt : t - p.at >= EV_PHASE_CONFIRM_MS;
    if (!second) return;
    pendingPhase.delete(key);
    // Von außen umgestellt: auch nichts mehr zurückstellen (phasesPrev weg).
    setOwned(key, { ...e, ...phasesCleared, phasesForeign: { found, expected: ours, since: new Date(t).toISOString() } });
    pushLog('ev_phases_changed_externally', { loadpoint: bc.loadpoint, found, expected: ours });
  }

  // Phasenzahl, mit der evcc gerade lädt, wenn der Kunde sie eingestellt hat:
  // 1 bzw. 3; „automatisch“ (0) heißt bei „Sofort laden“ die volle Phasenzahl.
  function customerPhases(bc) {
    const ph = Number(findLoadpoint(bc.loadpoint)?.phasesConfigured);
    return ph === 1 ? 1 : (ph === 3 ? 3 : bc.phases);
  }

  // Steht evcc noch auf DVhubs Phasen? Antwort für die Rückkehr:
  // 'done' (schon auf dem Wert von vorher), 'restore' (zurückstellen),
  // 'foreign' (weder noch — nicht anfassen), 'wait' (unklar, später).
  function phaseRestoreState(e, found) {
    if (found === null) return 'wait';
    if (found === e.phasesPrev) return 'done';
    if (found === e.phases || found === e.phasesTried) return 'restore';
    return 'foreign';
  }

  // Der eine Schreibweg der Rückkehr: Phasen auf den Wert von vorher. Vor dem
  // Senden als laufende Rückkehr vermerkt (eine verlorene Quittung gilt nicht
  // als Änderung von außen), danach ist die Buchführung leer.
  async function writePhasesBack(cfg, bc, key, e, reason) {
    const raw = rawGetCharger(cfg, bc);
    if (!raw || typeof raw.setPhases !== 'function') return null;
    setOwned(key, { ...e, phasesRestoring: true, phasesAt: new Date(now()).toISOString() });
    let r;
    try { r = await raw.setPhases(e.phasesPrev); } catch (err) { r = { ok: false, error: err?.message || String(err) }; }
    const cur = owned.get(key);
    if (r?.ok) {
      const at = new Date(now()).toISOString();
      if (cur) setOwned(key, { ...cur, ...phasesCleared, phasesAt: at, phasesRestored: { to: e.phasesPrev, at } });
      pushLog('ev_phases_restored', { loadpoint: bc.loadpoint, phases: e.phasesPrev, reason });
    } else {
      pushLog('ev_phases_restore_error', { loadpoint: bc.loadpoint, phases: e.phasesPrev, reason, error: r?.error || 'phases failed' }, 'warn');
    }
    return r;
  }

  // DVhubs Ladung ist vorbei (runTick, nach dem Stopp): Phasen zurück auf den
  // Wert von vorher. Nie im Not-Halt (die eine Rücknahme macht emergencyStop),
  // nicht nach einer Änderung von außen und nicht, solange eine abweichende
  // Meldung oder der eigene Befehl noch unbestätigt ist.
  async function restorePhases(cfg, bc, reason) {
    if (bc.charger !== 'evcc') return null;
    const key = targetKey(bc);
    const e = owned.get(key);
    if (!e || e.phasesPrev == null || e.phasesForeign || pendingPhase.has(key)) return null;
    if (e.identity && e.identity !== wallboxIdentity(cfg, 'evcc')) return null;
    const sentAt = Date.parse(e.phasesAt || '');
    if (Number.isFinite(sentAt) && now() - sentAt < EV_PHASE_SETTLE_MS) return null;
    let polledAt;
    try { const v = Number(getEvccPolledAt()); polledAt = Number.isFinite(v) && v > 0 ? v : null; } catch { polledAt = null; }
    // Meldung von vor dem eigenen Befehl (evcc gerade nicht erreichbar): unklar.
    if (polledAt !== null && Number.isFinite(sentAt) && polledAt <= sentAt) return null;
    const state = phaseRestoreState(e, configuredPhasesOf(findLoadpoint(bc.loadpoint)?.phasesConfigured));
    if (state === 'done') {
      setOwned(key, { ...e, ...phasesCleared });
      return { ok: true, already: true };
    }
    if (state !== 'restore' || isPaused()) return null;
    return writePhasesBack(cfg, bc, key, e, reason);
  }

  // Nur die Phasen-Buchführung eines Datensatzes (cmd 'limit' wie bei
  // notePhases): nichts zurückzunehmen außer den eigenen Phasen. Ohne offene
  // Rückkehr: kein Datensatz.
  function phaseOnlyRecord(e) {
    if (!e || e.charger !== 'evcc' || e.phasesPrev == null || e.phasesForeign) return null;
    return { charger: e.charger, loadpoint: e.loadpoint, identity: e.identity ?? null, cmd: 'limit', confirmed: true, gridCap: false, ...phaseFields(e, e.identity) };
  }

  // Not-Halt (einmal beim Aktivieren): die eigene Phasen-Vorgabe zurücknehmen
  // — frisch gelesen, nur wo DVhubs eigener Stopp steht (gerade gestoppt oder
  // schon vorher) und evcc noch auf DVhubs Phasen. Lädt dort jemand von Hand
  // („now“ nach DVhubs Stopp, Modus übernommen), nichts senden („im Zweifel
  // nicht“, Not-Halt-Regel 06.11.2026).
  async function neutralizePhases(cfg, bc0, snapshot, { restoredPhases, skipped, errors }) {
    for (const e of snapshot) {
      const key = targetKey(e);
      const cur = owned.get(key);
      if (!cur || cur.phasesForeign || cur.phasesPrev == null) continue;
      // DVhubs Ladung steht noch (Stopp gescheitert oder Zustand unbekannt),
      // oder nur Phasen-Buchführung ohne eigenen Stopp: nicht anfassen —
      // mehr Phasen hießen mehr Leistung.
      if (cur.cmd !== 'stop') { skipped.push(cur.cmd === 'charge' ? 'phases_still_charging' : 'phases_not_dvhub_stop'); continue; }
      const bc = { ...bc0, charger: 'evcc', loadpoint: Number(e.loadpoint) >= 1 ? Number(e.loadpoint) : bc0.loadpoint };
      const raw = rawGetCharger(cfg, bc);
      if (!raw?.isConfigured?.() || typeof raw.status !== 'function') { skipped.push('phases_not_configured'); continue; }
      if (e.identity && e.identity !== wallboxIdentity(cfg, 'evcc')) continue;
      let st;
      try { st = await raw.status({ fresh: true }); } catch { st = null; }
      if (!st?.ok) { skipped.push('phases_state_unknown'); continue; }
      // Steht evcc noch in DVhubs Stopp-Modus? „Sofort laden“ oder ein Modus,
      // den DVhub nie gesetzt hat (z. B. minpv aus der App): das ist die
      // Ladung des Kunden — nicht anfassen (Codex 3d2078cb, P2).
      const mode = st.raw?.mode ?? null;
      const dvhubModes = Array.isArray(cur.dvhubModes) ? cur.dvhubModes : [];
      if (mode === 'now' || !dvhubModes.includes(mode)) { skipped.push('phases_manual_charge'); continue; }
      const found = configuredPhasesOf(st.raw?.phasesConfigured);
      const state = phaseRestoreState(cur, found);
      if (state === 'wait') { skipped.push('phases_state_unknown'); continue; }
      if (state === 'done') { setOwned(key, { ...cur, ...phasesCleared }); continue; }
      if (state === 'foreign') {
        // Frisch gelesen von außen umgestellt (noch vor der Erkennung im
        // Takt): wie observePhases — Übergabe an den Kunden bis zum Abstecken,
        // sonst holte DVhub nach dem Aufheben seine Phasen zurück (Codex 3d2078cb).
        const t = now();
        setOwned(key, { ...cur, ...phasesCleared, phasesForeign: { found, expected: cur.phases ?? cur.phasesTried ?? null, since: new Date(t).toISOString() } });
        pendingPhase.delete(key);
        pushLog('ev_phases_changed_externally', { loadpoint: bc.loadpoint, found, expected: cur.phases ?? cur.phasesTried ?? null, reason: 'emergency_stop' });
        continue;
      }
      const r = await writePhasesBack(cfg, bc, key, cur, 'emergency_stop');
      if (r?.ok) restoredPhases.push(`evcc:${bc.loadpoint}`);
      else errors.push(r?.error || 'phases restore failed');
    }
  }

  // Vorrang vor einem wartenden EOS-Abruf (Moduswechsel von Hand).
  let urgentCount = 0;
  let urgentDone = Promise.resolve();
  let wakeFetch = null;
  function lockedUrgent(fn) {
    urgentCount += 1;
    wakeFetch?.(PREEMPTED);
    const run = locked(fn).finally(() => { urgentCount -= 1; });
    // Ohne Ergebnis: Sonst hielte jeder Auftrag alle früheren im Speicher.
    urgentDone = Promise.allSettled([urgentDone, run]).then(() => {});
    return run;
  }
  async function fetchPlan() {
    if (urgentCount > 0) return PREEMPTED;
    const wake = new Promise((resolve) => { wakeFetch = resolve; });
    const plan = (async () => { try { return await getSolution(8 * 24 * 4); } catch { return null; } })();
    try { return await Promise.race([plan, wake]); } finally { wakeFetch = null; }
  }

  async function tick({ force = false } = {}) {
    if (inflight && !force) return { ok: false, error: 'busy' };
    for (;;) {
      const res = await locked(() => runTick(force));
      if (res !== PREEMPTED) return res;
      await urgentDone; // erst der Moduswechsel, dann dieser Takt neu
    }
  }

  // Gilt eine Grenze, zählt am Ende jedes Takts der Nachweis, nicht der Merker
  // des Plans: Ist er zu hoch oder unklar, wird die Grenze neu gesendet.
  async function runTick(force) {
    const res = await runTickInner(force);
    if (res === PREEMPTED) return res;
    try {
      const limited = await ensureLimit(getCfg() || {}, resolveEvccBridgeConfig(getCfg() || {}));
      return limited?.ok === false ? limited : res;
    } catch (err) {
      lastError = err?.message || String(err);
      pushLog('eos_evcc_error', { error: lastError });
      return { ok: false, error: lastError };
    }
  }

  // Steuert DVhub diesen evcc-Ladepunkt selbst? Sonst begrenzt ihn evccCapTick.
  const commandsEvcc = (bc) => bc.charger === 'evcc' && (override != null || (bc.enabled && isProActive() !== false));

  /** Grenze am eingestellten Ziel durchsetzen, wenn sie nicht nachgewiesen ist. */
  async function ensureLimit(cfg, bc, { immediate = false } = {}) {
    if (isPaused() || !limitsKnown()) return null;
    const evcc = bc.charger === 'evcc';
    if (evcc && !commandsEvcc(bc)) return null;
    const lim = chargeLimit(bc, bc);
    if (!lim) return null;
    const charger = getCharger(cfg, bc);
    if (!charger?.isConfigured?.()) return null;
    const key = targetKey(bc);
    const ident = charger.limitIdentity;
    const done = lim.amps === 0 ? proven(evcc ? `${key}:off` : key, ident, 0) : proven(key, ident, lim.amps);
    if (done || !mayRetry(key, lim.amps)) return null;
    const p = boxMax.get(key);
    const e = owned.get(key);
    // Nie mehr als DVhubs eigener Ladebefehl, sonst nie mehr als die
    // eingestellte Höchstleistung (wie im normalen Takt). Liegt die unter dem
    // Mindeststrom (nur einphasig), gilt hier allein die Grenze — ein kleinerer
    // Strom würde abgelehnt; ob die Box stoppt, entscheidet der normale Takt.
    const configuredA = bc.maxCurrentA >= Math.max(NORM_MIN_A, bc.minCurrentA) ? bc.maxCurrentA : Infinity;
    const ownA = e?.cmd === 'charge' && Number(e.currentA) >= NORM_MIN_A ? Number(e.currentA) : configuredA;
    const amps = Math.min(lim.amps, ownA);
    let res;
    let stopped = lim.amps === 0;
    if (lim.amps === 0) {
      res = await capOnly(() => hardStopper(cfg, bc, charger).stop());
    } else if (evcc) {
      res = await charger.limit(amps);
    } else if (hasLimitApi(charger)) {
      if (!e || e.limitOnly === true) return limitOnlyTick(cfg, bc, charger, { action: 'charge', currentA: amps }, lim.capW, true);
      res = await charger.limit(amps);
      if (res?.ok) setOwned(key, { ...(owned.get(key) || e), limitA: amps });
    } else {
      // Diese Boxen begrenzt nur ein Ladebefehl. Lädt die Box nicht (oder ist
      // das nicht lesbar), bleibt sie unberührt — er könnte sie starten.
      // Ausnahme: ein eigener Befehl ist unklar oder erlaubt zu viel.
      const ours = p != null && p.identity === ident;
      let st;
      try { st = await charger.status(); } catch { st = null; }
      const unclear = ours && p.amps === null;
      if (!unclear && (st?.ok ? st.charging === false : !ours && !immediate)) { idleAt.set(key, lim.amps); return null; }
      stopped = unclear && p.stopping === true;
      res = await capOnly(() => (stopped ? charger.stop() : charger.charge(amps, { resend: true })));
    }
    if (!res?.ok && !res?.stopped) {
      if (res?.skipped === 'paused' || res?.aborted) return null;
      lastError = res?.error || 'wallbox write failed';
      pushLog('paragraph14a_wallbox_error', { charger: charger.type, error: lastError });
      return { ok: false, error: lastError };
    }
    // Der Ladebefehl des Plans bzw. von „Sofort laden“ steht so nicht mehr an
    // der Box: Nach der Grenze muss er neu hinaus. Sein Schlüssel folgt dem
    // neuen Strom (kein doppelter Befehl); sonst gilt er nicht mehr.
    // Ein wiederholtes „Aus“ (Grenze ließe das Laden zu) ändert ihn nicht —
    // sonst startete der nächste Takt die Box wieder.
    if (lastSent?.action === 'charge' && !(stopped && lim.amps > 0)) {
      lastSent = !stopped && !res.stopped && chargeKeyFor ? { ...lastSent, key: chargeKeyFor(amps), currentA: amps } : { ...lastSent, key: null };
    }
    pushLog('wallbox_limit_enforced', { charger: charger.type, capW: lim.capW, currentA: stopped || res.stopped ? 0 : amps });
    return { ok: true, gridCapW: lim.capW };
  }

  // ── Neue oder strengere Grenze sofort ─────────────────────────────────────
  // Ist die Grenze am eingestellten Ziel noch nicht nachgewiesen?
  function directUnproven(cfg, bc) {
    const lim = chargeLimit(bc, bc);
    const key = targetKey(bc);
    if (!lim) { idleAt.delete(key); return false; }
    if (bc.charger === 'evcc') return false;
    const charger = getCharger(cfg, bc);
    if (!charger?.isConfigured?.() || proven(key, charger.limitIdentity, lim.amps)) return false;
    if (idleAt.has(key) && idleAt.get(key) <= lim.amps) return false;
    return mayRetry(key, lim.amps);
  }
  let limitRun = null;
  /**
   * Eine Grenze kann sich geändert haben (§14a-Dienst, alle 5 s und bei jeder
   * Vorgabe). Ist sie nicht schon nachgewiesen eingehalten, setzt die Brücke
   * sie sofort durch — ohne Takt, ohne EOS-Plan (also auch ohne Planstopp).
   * Lockerer wird es nur im normalen Takt.
   */
  function limitsChanged() {
    if (limitRun) return limitRun;
    if (isPaused() || !limitsKnown()) return Promise.resolve(null);
    const cfg = getCfg() || {};
    const bc = resolveEvccBridgeConfig(cfg);
    let lps;
    try { lps = getEvccLoadpoints() || []; } catch { lps = []; }
    if (!directUnproven(cfg, bc) && !lps.some((lp) => evccUnproven(lp, bc))) return Promise.resolve({ ok: true, unchanged: true });
    // Nur ein WARTENDER Lauf wird geteilt: Ein schon begonnener kann die neue
    // Grenze verpasst haben (bei freiem Schloss beginnt er sofort).
    let started = false;
    const run = lockedUrgent(() => { started = true; limitRun = null; return limitTick(); });
    if (!started) limitRun = run;
    return run;
  }

  async function limitTick() {
    try {
      if (isPaused() || !limitsKnown()) return null;
      const cfg = getCfg() || {};
      const bc = resolveEvccBridgeConfig(cfg);
      await evccCapTick(cfg, bc, false, { tightenOnly: true });
      const steered = override != null || (bc.enabled && isProActive() !== false);
      if (!steered && directUnproven(cfg, bc)) {
        const charger = getCharger(cfg, bc);
        const lim = chargeLimit(bc, bc);
        // Ein Ladebefehl könnte eine Box starten, die gerade nicht lädt: dann
        // bleibt es beim normalen Takt.
        let idle = false;
        if (lim.amps > 0 && !hasLimitApi(charger)) {
          let st;
          try { st = await charger.status(); } catch { st = null; }
          idle = st?.ok === true && st.charging === false;
        }
        if (idle) { idleAt.set(targetKey(bc), lim.amps); return { ok: true, idle: true }; }
        const res = await gridCapOnlyTick(cfg, bc);
        if (res?.ok === false) return res;
      }
      return (await ensureLimit(cfg, bc, { immediate: true })) || { ok: true };
    } catch (err) {
      lastError = err?.message || String(err);
      pushLog('eos_evcc_error', { error: lastError });
      return { ok: false, error: lastError };
    }
  }

  // ── Moduswechsel von Hand (Familienansicht, MQTT) ─────────────────────────
  // Läuft im Lock der Brücke. Ohne Grenze geht genau der bisherige Befehl
  // hinaus (command), ohne Plan-Merker und Datensätze anzufassen. Mit Grenze ist
  // schon der erste Befehl begrenzt; reicht sie nicht, lädt die Box nicht.
  const powerLimitActive = (capW, needW) => ({
    ok: false, error: 'power_limit_active', limitW: capW, minW: needW,
    message: `Leistungsgrenze aktiv (${Math.round(capW)} W) – Laden ist gerade nicht möglich (mindestens ${Math.round(needW)} W).`
  });
  function manualMode({ mode, loadpoint = null, command }) {
    return lockedUrgent(async () => {
      if (isPaused()) return { ok: false, error: 'emergency_stop_active' };
      const cfg = getCfg() || {};
      const bc = resolveEvccBridgeConfig(cfg);
      if (mode !== 'off' && !limitsKnown()) return LIMITS_UNKNOWN;
      return bc.charger === 'evcc' ? manualEvcc(cfg, bc, Number(loadpoint) || bc.loadpoint, mode, command) : manualDirect(cfg, bc, mode, command);
    });
  }

  const setDeferred = (key, on) => {
    const e = owned.get(key);
    if (e && (e.deferred === true) !== on) { const next = { ...e }; delete next.deferred; setOwned(key, on ? { ...next, deferred: true } : next); }
  };

  async function manualDirect(cfg, bc, mode, command) {
    const charger = getCharger(cfg, bc);
    const key = targetKey(bc);
    const ident = charger.limitIdentity;
    const lim = chargeLimit(bc, bc);
    if (mode === 'off' || !lim) {
      setDeferred(key, false);
      const proceed = () => !isPaused() && (mode === 'off' || chargeLimit(bc, bc) == null);
      boxMax.set(key, { identity: ident, amps: null, stopping: mode === 'off' });
      const res = await command({ proceed });
      noteResult(key, ident, res, mode === 'now' ? bc.maxCurrentA : mode === 'off' ? 0 : null);
      if (res?.ok && mode !== 'now' && mode !== 'off') boxMax.delete(key);
      return res;
    }
    const needW = Math.max(NORM_MIN_A, bc.minCurrentA) * bc.voltageV * bc.phases;
    if (lim.amps === 0) {
      if (!proven(key, ident, 0)) {
        const res = await capOnly(() => charger.stop());
        if (!res?.ok) return res;
        markGridCap(bc, true);
      }
      if (mode === 'now') { setDeferred(key, false); return powerLimitActive(lim.capW, needW); }
      return deferAutomatic(bc, key, ident, mode);
    }
    const amps = Math.min(bc.maxCurrentA, lim.amps);
    const limited = { ok: true, mode, limited: true, currentA: amps, limitW: lim.capW };
    const at = new Date(now()).toISOString();
    const prev = owned.get(key);
    const steered = override != null || (bc.enabled && isProActive() !== false);
    const remember = (kind, action) => {
      if (!steered) lastSent = { key: `${bc.charger}:${bc.loadpoint}:${kind}:${wholeFor(bc.charger, amps)}`, charger: bc.charger, action, currentA: amps, loadpoint: bc.loadpoint, identity: ident, at, gridCap: true };
    };
    if (hasLimitApi(charger)) {
      // Nur begrenzt: Strom von vorher bzw. für „Schnell“ der Höchststrom. Der
      // Datensatz steht vor dem Befehl (Neustart mitten in der Folge).
      const orig = mode !== 'now' && prev?.limitOnly === true && prev.origMaxCurrentA != null ? prev.origMaxCurrentA : bc.maxCurrentA;
      const rec = {
        charger: bc.charger, loadpoint: bc.loadpoint, identity: ident, maxCurrentA: bc.maxCurrentA, cmd: 'limit', limitOnly: true,
        origMaxCurrentA: orig, limitA: prev?.limitA ?? null, limitTriedA: amps, gridCap: true, confirmed: false, dvhubStarted: false, at
      };
      setOwned(key, rec);
      const res = mode === 'now' ? await charger.chargeRaw(amps, { resend: true }) : await charger.limit(amps, { resume: true });
      if (res?.stopped) { setOwned(key, { ...rec, cmd: 'stop', limitTriedA: null, confirmed: true }); return powerLimitActive(lim.capW, needW); }
      if (!res?.ok) return res;
      setOwned(key, { ...rec, limitA: amps, limitTriedA: null, confirmed: true });
      remember('cap-limit', 'limit');
      return limited;
    }
    if (mode !== 'now') return deferAutomatic(bc, key, ident, mode);
    setOwned(key, {
      charger: bc.charger, loadpoint: bc.loadpoint, identity: ident, maxCurrentA: bc.maxCurrentA, ...capFields(prev, ident), deferred: false,
      cmd: 'charge', currentA: amps, confirmedCurrentA: null, confirmed: false, gridCap: true, dvhubStarted: false, hand: true, at
    });
    let res;
    handCommand = true;
    try { res = await charger.charge(amps, { resend: true }); } finally { handCommand = false; }
    if (res?.stopped) return powerLimitActive(lim.capW, needW);
    if (!res?.ok) return res;
    markGridCap(bc, true);
    remember('p14a:charge', 'charge');
    chargeKeyFor = steered ? chargeKeyFor : (a) => `${bc.charger}:${bc.loadpoint}:p14a:charge:${wholeFor(bc.charger, a)}`;
    return limited;
  }

  // „Automatisch“ hieße freigeben (oder einen Ladebefehl): erst nach der Grenze.
  function deferAutomatic(bc, key, ident, mode) {
    if (bc.charger === 'victron' && victronWallboxBlocked(getCfg() || {})) return { ok: false, error: VICTRON_WALLBOX_BLOCKED_TEXT };
    if (!owned.get(key)) {
      setOwned(key, { charger: bc.charger, loadpoint: bc.loadpoint, identity: ident, maxCurrentA: bc.maxCurrentA, cmd: 'stop', confirmed: false, gridCap: true, dvhubStarted: false, at: new Date(now()).toISOString() });
    }
    setDeferred(key, true);
    return { ok: true, mode, deferred: true, message: DEFERRED_TEXT };
  }

  async function manualEvcc(cfg, bc, lpId, mode, command) {
    const key = `evcc:${lpId}`;
    const ident = wallboxIdentity(cfg, 'evcc');
    const capW = loadpointCapW(lpId, bc);
    const apply = async () => {
      if (mode !== 'off') boxMax.delete(`${key}:off`);
      const res = await command({});
      if (mode === 'off') noteResult(`${key}:off`, ident, res, 0);
      return res;
    };
    if (capW == null) return apply();
    if (mode === 'off') {
      const res = await apply();
      // Ausdrücklich „Aus“: Nach der Grenze stellt DVhub nichts mehr zurück.
      const e = owned.get(key);
      if (res?.ok && e?.restore) setOwned(key, { ...e, restore: null, dvhubModes: [], capOffTried: false });
      return res;
    }
    const lp = findLoadpoint(lpId);
    const { ph, minA } = loadpointParams(lp, bc, mode);
    const capA = Math.floor(capW / (bc.voltageV * ph));
    if (capA < minA) return powerLimitActive(capW, minA * bc.voltageV * ph);
    // Erst maxcurrent quittiert, dann der Modus.
    const e = owned.get(key);
    const tgt = { ...bc, charger: 'evcc', loadpoint: lpId };
    const steered = commandsEvcc(bc) && lpId === bc.loadpoint;
    if (!proven(key, ident, capA)) {
      const orig = e?.origMaxCurrentA ?? (Number(lp?.maxCurrentA) >= 6 ? Number(lp.maxCurrentA) : bc.maxCurrentA);
      const base = e || { charger: 'evcc', loadpoint: lpId, identity: ident, cmd: 'limit', confirmed: true, gridCap: false };
      if (!steered) setOwned(key, { ...base, origMaxCurrentA: orig, limitTried: true, ...(lpId === bc.loadpoint ? { capSelected: true } : {}) });
      const amps = Math.min(orig, capA);
      const r = await getCharger(cfg, tgt).limit(amps);
      if (!r?.ok) return { ok: false, error: r?.error || 'maxcurrent failed' };
      if (!steered) setOwned(key, { ...(owned.get(key) || base), gridCap: true, limitA: amps, limitOff: false, origMaxCurrentA: orig });
    }
    if (isPaused()) return { ok: false, error: 'emergency_stop_active' };
    if (evccBlocked(lpId, mode)) return powerLimitActive(loadpointCapW(lpId, bc) ?? capW, minA * bc.voltageV * ph);
    const res = await apply();
    // Der Kunde hat gewählt: keine frühere Rückkehr mehr.
    const cur = owned.get(key);
    if (res?.ok && cur && !steered && (cur.restore || cur.limitOff)) setOwned(key, { ...cur, restore: null, dvhubModes: [], limitOff: false, capOffTried: false });
    return res?.ok ? { ...res, limited: true, limitW: capW } : res;
  }

  async function runTickInner(force) {
    try {
      lastTickAt = now();
      const cfg = getCfg() || {};
      const bc = resolveEvccBridgeConfig(cfg);
      // Not-Halt friert ein wie ueberall: kein Befehl an die Wallbox, auch kein
      // Override. Ein gesetzter Override bleibt stehen und greift nach dem
      // Aufheben. Seit 06.11.2026 (Christin) gilt das auch für „Laden stoppen“
      // — DVhub hält nicht gegen eine von Hand gestartete Ladung. Die einmalige
      // Neutralisierung beim Aktivieren macht emergencyStop().
      // Phasen-Buchführung auch im Not-Halt (kein Befehl an evcc): ein dort
      // abgestecktes Auto beendet den Ladevorgang — sonst gälte die Übergabe
      // an den Kunden auch für den nächsten (Codex 9e0a7d5c, P2).
      observePhases(cfg, bc);
      // Im Not-Halt kann jeder umstellen: Danach gilt kein Nachweis mehr.
      idleAt.clear();
      if (isPaused()) { boxMax.clear(); limitRetry.clear(); return { ok: false, skipped: 'paused' }; }
      let overrideRes = null;
      if (override) {
        overrideRes = await overrideTick(cfg, bc, force);
        if (!overrideRes) force = true;
      }
      if (isPaused()) return overrideRes || { ok: false, skipped: 'paused' };
      // Netzanschluss-Deckel an allen evcc-Ladepunkten, die DVhub gerade nicht
      // selbst steuert; danach ausstehende Rückkehr (auch während eines
      // laufenden Overrides an einem anderen Ladepunkt).
      await evccCapTick(cfg, bc, force);
      await applyPendingRestore(cfg, bc);
      if (overrideRes) return overrideRes;
      if (isPaused()) return { ok: false, skipped: 'paused' };
      await releaseOrphans(cfg, bc);
      if (!bc.enabled) {
        // §14a EnWG gilt für die Wallbox auch dann, wenn EOS sie nicht steuert:
        // begrenzt der Netzbetreiber, deckelt DVhub eine direkt angebundene
        // Wallbox (OpenEVSE, go-e) auf ihren Anteil und gibt sie danach wieder frei.
        const capped = await gridCapOnlyTick(cfg, bc, force);
        if (capped) return capped;
        // „Automatisch“ während der Grenze gewählt: jetzt freigeben.
        const waiting = owned.get(targetKey(bc));
        if (!lastSent && waiting?.deferred === true) lastSent = { key: null, charger: bc.charger, loadpoint: bc.loadpoint, identity: waiting.identity ?? null, action: waiting.cmd, currentA: null, at: null };
        await releaseIfNeeded(cfg, bc);
        return { ok: false, skipped: 'disabled' };
      }
      // Wallbox gewechselt: die alte gibt ihre Vorgabe zurueck.
      if (lastSent && lastSent.charger && lastSent.charger !== bc.charger) await releaseIfNeeded(cfg, bc);
      const charger = getCharger(cfg, bc);
      if (!charger.isConfigured()) return { ok: false, skipped: `${bc.charger} not configured` };
      if (isProActive() === false) {
        // Ohne Pro kein Plan — eine Grenze (§14a/Netzanschluss) setzt DVhub an
        // einer direkt angebundenen Box trotzdem durch (Gesamtprüfung 2, P1).
        const capped = await gridCapOnlyTick(cfg, bc, force);
        if (capped) return capped;
        // Grenze weg: die eigene Grenz-Vorgabe zurücknehmen (Gesamtprüfung 3, P2).
        if (lastSent?.gridCap === true) await releaseIfNeeded(cfg, bc);
        return { ok: false, skipped: 'pro required' };
      }

      const solution = await fetchPlan();
      if (solution === PREEMPTED) return PREEMPTED;
      let planNote = null;
      // Leere Loesung (z. B. direkt nach EOS-Neustart vor dem ersten Lauf) gilt
      // ebenfalls als „nicht abrufbar“, nicht als „EOS will stoppen“.
      const fetched = !!(solution && Array.isArray(solution.rows) && solution.rows.length);
      if (fetched) {
        lastGeneratedAt = solution.generatedAt || null;
        lastPlan = buildEvPlan(solution, bc);
        lastPlanFetchedAt = now();
        usingStalePlan = false;
      } else if (lastPlan.length && now() - lastPlanFetchedAt <= PLAN_GRACE_MS) {
        // Abruf gescheitert (Timeout waehrend EOS rechnet) — das ist KEIN
        // „EOS will stoppen“. Gueltige Slots des letzten Plans nicht verwerfen,
        // sonst schaltet die Wallbox im Minutentakt an/aus (schadet dem Auto).
        planNote = 'EOS-Plan gerade nicht abrufbar — letzter Plan gilt weiter';
        if (!usingStalePlan) pushLog('eos_evcc_plan_fallback', { planGeneratedAt: lastGeneratedAt, fetchedAt: new Date(lastPlanFetchedAt).toISOString() });
        usingStalePlan = true;
      } else {
        lastPlan = [];
        usingStalePlan = false;
      }
      let slot = slotAt(lastPlan, now());
      if (!slot || !slot.action) {
        planNote = slot ? 'EOS-Plan ohne E-Auto-Werte (E-Auto in EOS angemeldet?)' : 'kein EOS-Slot fuer jetzt';
        // evcc hoert nur auf uns: ohne E-Auto-Plan gilt Stopp — sonst laedt
        // evcc im eigenen Modus (z.B. „smart“) los, sobald das Auto steckt.
        if (lastSent?.action === 'charge') pushLog('eos_evcc_plan_lost', { reason: planNote });
        slot = { ts: now(), endTs: now(), action: 'stop', currentA: null, chargePowerW: null,
          ...(slot?.planLimitW != null ? { planLimitW: slot.planLimitW } : {}) };
      }
      // OHMRAKEL42: DVhub hat diesen Slot auf die Netzbezugsgrenze gekürzt
      // (eos-adapter.js). Die Obergrenze gilt dreiphasig gerechnet und ohne
      // Phasenumschaltung, wie bei jedem Deckel. Passt der Mindeststrom nicht,
      // oder soll das Auto gar nicht laden, ist der Stopp hart: „minpv“ lüde
      // sonst weiter. Kein Vermerk als §14a-/Anschluss-Deckel, es ist ein
      // Planwert. „Sofort laden“ von Hand ist oben schon durch.
      const planLimitW = slot.planLimitW ?? null;
      const underPlanLimit = (x) => {
        if (planLimitW === null || x.action !== 'charge') return x;
        const c = applyGridCap({ action: 'charge', currentA: x.currentA }, bc, planLimitW);
        return c.action === 'charge' ? { ...x, currentA: c.currentA } : { ...x, action: 'stop', currentA: null, chargePowerW: null };
      };

      slot = applyGridCap(underPlanLimit(slot), bc, getGridCapW());
      // Abgesteckt (evcc meldet es): kein Ladevorgang — DVhub stellt dann
      // keine Phasen ein und gibt eigene zurück (Christin 10.11.2026).
      const unplugged = charger.type === 'evcc' && findLoadpoint(bc.loadpoint)?.connected === false;
      // Max-Ladestand erreicht: Laden endet — hart (wie „aus“), auch wenn der
      // Plan noch laden will oder der Stopp-Modus PV-Laden erlaubte. Nur DVhubs
      // eigener Plan; „Sofort laden“ von Hand ist oben schon durch.
      let maxLimit;
      try { maxLimit = getEvMaxStop(); } catch { maxLimit = null; }
      const maxEval = evaluateMaxStop(maxLimit, maxHold, now());
      if (maxEval.stop && !maxHold) pushLog('ev_max_soc_reached', { maxSocPct: maxEval.hold.maxSocPct, socPct: maxLimit.socPct, planned: slot.action });
      if (!maxEval.stop && maxHold) pushLog('ev_max_soc_released', { maxSocPct: maxHold.maxSocPct, socPct: maxLimit?.socPct ?? null });
      maxHold = maxEval.hold;
      const maxStop = maxEval.stop;
      if (maxStop) slot = { ...slot, action: 'stop', currentA: null, chargePowerW: null, maxStop: true };
      // Sicherheits-Stopp aus dem wirksamen Deckel, egal ob der Plan laden
      // wollte: auch ein geplanter Stopp-Slot geht bei Deckel unter dem
      // Mindeststrom hart auf „aus“ (Codex 4bf1eb18, P1).
      // Steht irgendein Deckel, heißt ein Stopp-Slot „aus“: ein eigener Modus
      // (pv/minpv, release()) hielte auch eine Teil-Grenze nicht ein
      // (Gesamtprüfung 2, P1).
      // Einphasig, wenn die geplante Leistung unter dreiphasigem Mindeststrom
      // liegt und der Ladepunkt umschalten kann — nicht unter einer
      // Leistungsgrenze (der Netzanschluss-Wächter rechnet die Wallbox dreiphasig).
      if (slot.action === 'charge' && charger.type === 'evcc' && phasesHandsOff(targetKey(bc))) {
        // Phasen vom Kunden umgestellt: keine Umschaltung; der Strom passt zur
        // Planleistung mit SEINER Phasenzahl (einphasig mehr Ampere). Steht
        // eine Grenze — auch eine, die den Planstrom nicht kürzt —, gilt sie
        // dreiphasig gerechnet: meldet evcc beim Umschalten noch drei aktive
        // Phasen, bliebe es sonst nicht darunter (Codex 9e0a7d5c, P1).
        if (customerPhases(bc) === 1) {
          const one = powerToCurrentA(slot.chargePowerW, { ...bc, phases: 1 });
          const capped = applyGridCap({ ...slot, currentA: one }, bc, getGridCapW());
          slot = capped.action === 'charge' ? underPlanLimit({ ...slot, currentA: capped.currentA, ...(capped.gridCapW != null ? { gridCapW: capped.gridCapW } : {}) }) : slot;
        }
      } else if (slot.action === 'charge' && typeof charger.setPhases === 'function' && getGridCapW() == null && planLimitW === null
        && !unplugged && onePhaseChargingAvailable(cfg, getEvccLoadpoints())) {
        // Einphasig nur, was mit höchstens onePhaseMaxA geht; darüber (bis zur
        // dreiphasigen Mindestleistung) dreiphasig mit Mindeststrom — sonst
        // zöge eine Phase z. B. 30 A (Fable R5 P2-2).
        if (Number(slot.chargePowerW) < minChargeW(bc) && Number(slot.chargePowerW) <= bc.onePhaseMaxA * bc.voltageV + 1e-6) {
          const one = { ...bc, phases: 1 };
          slot = { ...slot, phases: 1, currentA: powerToCurrentA(slot.chargePowerW, one) };
        } else slot = { ...slot, phases: 3 };
      }
      // Einphasig unmöglich (Mindeststrom über der Schieflast-Grenze, Auto nur
      // einphasig oder vom Kunden auf 1 Phase gestellt): nicht laden, hart aus —
      // ein Strom unter dem Mindeststrom lehnt evcc ab, und eine laufende
      // Ladung liefe mit dem alten Strom weiter (Codex 701bde37, P1).
      // Lädt das Auto nur einphasig, gilt das auch für Stopp-Slots: ein eigener
      // Modus (pv/minpv) ließe evcc einphasig mit dem Mindeststrom laden
      // (Codex d4e3104f, P1) — hart aus, unabhängig vom Plan.
      const onePhaseBlocked = bc.minCurrentA > bc.onePhaseMaxA && !maxStop && (
        bc.phases === 1
        || (slot.action === 'charge' && (slot.phases === 1 || (charger.type === 'evcc' && phasesHandsOff(targetKey(bc)) && customerPhases(bc) === 1))));
      if (onePhaseBlocked) {
        if (lastSent?.key !== `${bc.charger}:${bc.loadpoint}:one-phase-blocked`) pushLog('ev_one_phase_blocked', { minCurrentA: bc.minCurrentA, onePhaseMaxA: bc.onePhaseMaxA }, 'warn');
        slot = { ...slot, action: 'stop', currentA: null, chargePowerW: null, onePhaseBlocked: true };
      }
      const capStop = slot.action === 'stop' && (slot.gridCapW != null || getGridCapW() != null);
      const limitStop = slot.action === 'stop' && planLimitW !== null && !capStop && !maxStop && !onePhaseBlocked;
      const hardStop = capStop || maxStop || onePhaseBlocked || limitStop;
      // DVhubs Ladung vorbei (oder kein Auto da): Phasen danach zurück.
      const phasesDone = slot.action !== 'charge' || unplugged;
      const phaseReason = unplugged ? 'unplugged' : (maxStop ? 'max_soc' : (capStop ? 'grid_cap' : (limitStop ? 'plan_limit' : 'plan_stop')));
      const key = onePhaseBlocked ? `${bc.charger}:${bc.loadpoint}:one-phase-blocked`
        : capStop ? `${bc.charger}:${bc.loadpoint}:grid-cap-stop`
        : (maxStop ? `${bc.charger}:${bc.loadpoint}:max-soc-stop` : (limitStop ? `${bc.charger}:${bc.loadpoint}:plan-limit-stop` : commandKey(bc, slot)));
      if (!force && lastSent?.key === key) {
        // Unveraendert — aber wurde evcc inzwischen von aussen umgestellt
        // (evcc-App, Anstecken im Standardmodus)? Dann unseren Modus erneut setzen.
        const drift = charger.type === 'evcc' ? await modeDrift(charger, lastSent.mode) : null;
        if (!drift) {
          lastError = planNote;
          if (phasesDone) await restorePhases(cfg, bc, phaseReason);
          return { ok: true, unchanged: true };
        }
        pushLog('eos_evcc_mode_corrected', { loadpoint: bc.loadpoint, found: drift.found, expected: lastSent.mode });
      }

      // Not-Halt kam, während die Brücke den Plan holte (getSolution) oder evcc
      // frisch las: nichts mehr schreiben — auch keine Phasenumschaltung und
      // kein Stopp am Max-Ladestand. Die eine Neutralisierung macht emergencyStop().
      if (isPaused()) return { ok: false, skipped: 'paused' };
      // Grenze nach dem Start noch unbekannt: nur stoppen, nichts freigeben.
      if (!limitsKnown() && !hardStop && (slot.action === 'charge' || bc.stopMode !== 'off')) return { ok: false, skipped: 'limits_unknown' };
      const result = hardStop ? await hardStopper(cfg, bc, charger).stop() : await send(charger, bc, slot);
      if (result === PAUSED) return { ok: false, skipped: 'paused' };
      if (result === LIMITS_UNKNOWN || result?.held) return { ok: false, skipped: result.skipped };
      if (result?.stopped) slot = { ...slot, action: 'stop', currentA: null };
      if (!result?.ok && !result?.stopped) {
        lastError = result?.error || 'evcc write failed';
        pushLog('eos_evcc_error', { loadpoint: bc.loadpoint, action: slot.action, error: lastError });
        return { ok: false, error: lastError };
      }
      lastError = planNote;
      chargeKeyFor = slot.phases ? null : (a) => commandKey(bc, { action: 'charge', currentA: a, gridCapW: 0 });
      const hadGridCap = owned.get(targetKey(bc))?.gridCap === true;
      lastSent = {
        key,
        charger: bc.charger,
        action: slot.action,
        currentA: slot.currentA,
        chargePowerW: slot.chargePowerW,
        ...(slot.phases ? { phases: slot.phases } : {}),
        loadpoint: bc.loadpoint,
        mode: slot.action === 'charge' ? 'now' : (hardStop || result.stopped ? 'off' : bc.stopMode),
        released: slot.action !== 'charge' && !hardStop && bc.charger !== 'evcc' && bc.stopMode !== 'off',
        ...(capStop ? { gridCapW: slot.gridCapW ?? getGridCapW() } : {}),
        ...(maxStop ? { maxSocPct: maxHold?.maxSocPct ?? null } : {}),
        ...(planLimitW !== null ? { planLimitW } : {}),
        slotTs: new Date(slot.ts).toISOString(),
        at: new Date(now()).toISOString()
      };
      // Der Plan ersetzt eine gespeicherte Grenz-Vorgabe — Vermerk löschen
      // (Codex c45418be, P2).
      if (hadGridCap) markGridCap(bc, false);

      if (capStop) markGridCap(bc, true);
      pushLog('eos_evcc_command', lastSent);
      // Erst nach dem quittierten Stopp: sonst lüde evcc „Sofort laden“ kurz
      // mit allen Phasen (z. B. 12 A dreiphasig statt einphasig).
      if (phasesDone) await restorePhases(cfg, bc, phaseReason);
      return { ok: true, sent: lastSent };
    } catch (err) {
      lastError = err?.message || String(err);
      pushLog('eos_evcc_error', { error: lastError });
      return { ok: false, error: lastError };
    }
  }

  return {
    start(intervalMs = 30_000) {
      if (timer) return;
      timer = safeInterval('eos-evcc-bridge.tick', () => tick(), intervalMs);
    },
    stop() {
      if (timer) { clearInterval(timer); timer = null; }
    },
    tick,
    /**
     * Not-Halt: EINMAL „aus“ — nur, wenn DVhub die Wallbox gerade laden lässt
     * (letzter eigener Befehl „laden“) und bei evcc der Modus noch DVhubs „now“
     * ist. Von Hand umgestellt, unbekannt oder schon gestoppt: nichts senden.
     * „Als ob DVhub aus ist“ (Fable R1 P2-1, P2-2): Hat DVhub eine Ladung nur
     * BEGRENZT (Netzanschluss/§14a, nicht selbst gestartet), wird die eigene
     * Begrenzung einmal aufgehoben statt gestoppt — direkte Box: release()
     * (openWB: voller Strom), evcc: ursprünglicher maxcurrent und, falls DVhub
     * „aus“ gesetzt hat und evcc noch darauf steht, der Modus davor.
     */
    emergencyStop() {
      return locked(async () => {
        neutralizing = true;
        try { return haltResult(await neutralizeAll()); } finally { neutralizing = false; boxMax.clear(); }
      });
      // Eine Victron-Wallbox, die mit diesem Profil nicht steuerbar ist, wurde
      // nicht angesprochen: kein Erfolg, sondern der Hinweis, sie zu prüfen.
      function haltResult(res) {
        const cfg = getCfg() || {};
        if (!victronWallboxBlocked(cfg) || (resolveEvccBridgeConfig(cfg).charger !== 'victron' && !owned.has('victron'))) return res;
        return { ...res, ok: false, error: [res?.error, VICTRON_WALLBOX_UNTOUCHED_TEXT].filter(Boolean).join('; ') };
      }
      async function neutralizeAll() {
        const cfg = getCfg() || {};
        const bc0 = resolveEvccBridgeConfig(cfg);
        const stopped = [];
        const released = [];
        const skipped = [];
        const errors = [];
        const restoredPhases = [];
        // Eigene Phasen-Vorgaben vor dem Stopp merken (der Stopp kann den
        // Datensatz löschen, wenn der Kunde den Modus übernommen hat).
        const phaseSnapshot = [...owned.values()].filter((e) => e.charger === 'evcc' && e.phasesPrev != null && !e.phasesForeign).map((e) => ({ ...e }));
        // evcc-Deckel (evccCapTick) einmal zurücknehmen.
        await neutralizeEvccCaps(cfg, bc0, { released, skipped, errors });
        // Reine Obergrenzen an direkten Boxen ebenso (Fable R1 P2-5).
        await neutralizeDirectLimits(cfg, bc0, { released, skipped, errors });
        // Jedes Ziel, an dem DVhubs letzter Befehl „laden“ war (quittiert oder
        // nicht), für sich: frisch prüfen, dann einmal hart aus.
        const targets = [...owned.values()].filter((e) => e.cmd === 'charge');
        if (!targets.length && !released.length && !errors.length && !phaseSnapshot.length) {
          return { ok: true, skipped: skipped[0] || (lastSent || owned.size ? 'not_charging' : 'not_controlled') };
        }
        for (const ref of targets) {
          const bc = { ...bc0, charger: ref.charger || bc0.charger, loadpoint: Number(ref.loadpoint) >= 1 ? Number(ref.loadpoint) : bc0.loadpoint };
          const charger = getCharger(cfg, bc);
          if (!charger?.isConfigured?.()) { skipped.push('not_configured'); continue; }
          // Eingestelltes Gerät ist nicht mehr das, dem DVhub den Befehl gab:
          // das neue nicht anfassen, das alte ist nicht mehr adressierbar (Punkt 1).
          // Identität gerade nicht auflösbar: unbekannt — nichts senden, behalten.
          let curIdent;
          try { curIdent = typeof charger.identity === 'function' ? charger.identity() : wallboxIdentity(cfg, bc.charger); } catch { curIdent = null; }
          if (ref.identity && curIdent == null) { skipped.push('state_unknown'); continue; }
          if (ref.identity && ref.identity !== curIdent) {
            pushLog('ev_emergency_stop_identity_changed', { charger: bc.charger, loadpoint: bc.loadpoint }, 'warn');
            setOwned(targetKey(bc), null);
            skipped.push('identity_changed');
            continue;
          }
          // Dazu eine versuchte Übergabe an die Grenze (limitTriedA/limitA):
          // kam nur der Strom an, lädt die Box noch auf DVhubs Befehl mit dem
          // neuen Strom (Codex 38faa2d6, P1).
          const refState = { ...ref, currentAs: [ref.currentA, ref.confirmedCurrentA, ref.limitTriedA, ref.limitA].filter((c) => c != null && Number.isFinite(Number(c))) };
          if (charger.type !== 'evcc') {
            // Direkte Box: frisch lesen, ob DVhubs Befehl noch steht (Punkt 2).
            // Kann der Adapter das nicht: nicht senden („im Zweifel nicht“).
            let ds = null;
            if (typeof charger.dvhubState === 'function') {
              try { ds = await charger.dvhubState(refState); } catch { ds = null; }
            }
            if (!ds?.known) {
              pushLog('ev_emergency_stop_state_unknown', { charger: bc.charger }, 'warn');
              skipped.push('state_unknown');
              continue;
            }
            if (!ds.active) {
              setOwned(targetKey(bc), null);
              skipped.push('not_dvhub_state');
              continue;
            }
          }
          if (charger.type === 'evcc') {
            let st;
            // Frisch gelesen, nicht aus dem Abfrage-Puffer. Im Zweifel nichts senden.
            try { st = await charger.status({ fresh: true }); } catch { st = null; }
            if (!st?.ok) { skipped.push('state_unknown'); continue; } // Datensatz bleibt für den nächsten Not-Halt
            if ((st.raw?.mode ?? null) !== 'now') {
              // Nachweislich von Hand umgestellt: DVhubs Anspruch erlischt —
              // im Not-Halt auch keine Phasen (Ladung des Kunden nicht
              // anfassen). Den Wert von vorher behält ein reiner
              // Phasen-Datensatz: ist DVhub wieder aktiv, stellt es nach
              // seiner Ladung bzw. beim Abstecken zurück.
              setOwned(targetKey(bc), phaseOnlyRecord(ref));
              skipped.push('not_dvhub_state');
              continue;
            }
          }
          // Nur begrenzt (Grenz-Vorgabe an einer direkten Box, kein Plan, kein
          // „Sofort laden“ dort): die eigene Begrenzung aufheben, nicht stoppen —
          // eine von Hand gestartete Ladung läuft weiter (Fable R1 P2-1).
          const overrideHere = override != null && (!override.target || targetKey(override.target) === targetKey(ref));
          if (charger.type !== 'evcc' && ref.gridCap === true && ref.dvhubStarted !== true && (!overrideHere || ref.hand === true)) {
            // openWB: der volle Strom DIESES Ziels, nicht der eines inzwischen
            // gewählten anderen Geräts (Codex 91a6ef65, P2).
            const fullA = Number.isFinite(Number(ref.maxCurrentA)) && Number(ref.maxCurrentA) > 0 ? Number(ref.maxCurrentA) : bc.maxCurrentA;
            // „Schnell“ mit Grenze: nur den Strom zurück, nicht freigeben — sonst
            // ginge z. B. Victron in „Automatik“, und die Handladung endete.
            const res = charger.type === 'openwb' ? await capOnly(() => charger.charge(fullA), { restoring: true })
              : ref.hand === true && typeof charger.restoreCurrent === 'function' ? await charger.restoreCurrent(fullA) : await charger.release();
            if (!res?.ok) { errors.push(res?.error || 'wallbox release failed'); continue; }
            setOwned(targetKey(bc), null);
            if (lastSent && targetKey({ charger: lastSent.charger || bc.charger, loadpoint: lastSent.loadpoint ?? bc.loadpoint }) === targetKey(bc)) lastSent = null;
            released.push(`${bc.charger}:${bc.loadpoint}`);
            continue;
          }
          const res = await hardStopper(cfg, bc, charger).stop();
          if (!res?.ok) { errors.push(res?.error || 'wallbox write failed'); continue; } // Datensatz bleibt „charge“
          stopped.push(`${bc.charger}:${bc.loadpoint}`);
        }
        // Erst nach dem Stopp: die eigene Phasen-Vorgabe einmal zurück (Christin
        // 10.11.2026) — sonst lüde „Sofort laden“ kurz mit allen Phasen.
        if (phaseSnapshot.length) await neutralizePhases(cfg, bc0, phaseSnapshot, { restoredPhases, skipped, errors });
        if (released.length) pushLog('ev_emergency_stop_released', { targets: released });
        if (restoredPhases.length) pushLog('ev_emergency_stop_phases_restored', { targets: restoredPhases });
        if (stopped.length) {
          // Nach dem Aufheben gilt kein früherer Befehl als „unverändert“. Gab
          // es noch keinen quittierten Befehl, merkt der neue Merker das Ziel —
          // sonst gäbe die Brücke eine direkte Box nie wieder frei (bcbfaff1, P2).
          if (lastSent) lastSent = { ...lastSent, key: null };
          else {
            const [charger, lp] = stopped[0].split(':');
            lastSent = { key: null, charger, loadpoint: Number(lp) || null, action: 'stop', currentA: null, override: override != null, at: new Date(now()).toISOString() };
          }
          pushLog('ev_emergency_stop', { targets: stopped });
        }
        const phasesOut = restoredPhases.length ? { phasesRestored: restoredPhases } : {};
        if (errors.length) {
          lastError = errors.join('; ');
          return { ok: false, error: lastError, stopped: stopped.length, released: released.length, ...phasesOut };
        }
        if (stopped.length) return { ok: true, stopped: true, ...(released.length ? { released } : {}), ...phasesOut };
        if (released.length) return { ok: true, released, ...phasesOut };
        return restoredPhases.length ? { ok: true, ...phasesOut } : { ok: true, skipped: skipped[0] || 'not_dvhub_state' };
      }
    },
    /** Befehl sofort erneut senden, auch wenn er sich nicht geaendert hat. */
    apply: () => tick({ force: true }),
    /**
     * Sofort laden mit `powerW`, bis `untilMs` (null = bis Abstecken/Beenden).
     * Wartet einen laufenden Takt ab und sendet den Befehl dann sofort.
     */
    async setOverride({ kind = 'charge', powerW, untilMs = null } = {}) {
      const cfg = getCfg() || {};
      const bc = resolveEvccBridgeConfig(cfg);
      const norm = normalizeOverride({ kind, powerW, untilMs }, bc, now());
      if (!norm.ok) return norm;
      const next = norm.override;
      // Victron-Wallbox mit diesem Profil nicht steuerbar: kein „Sofort laden“.
      // „Laden stoppen“ gilt als Wunsch weiter, gesendet wird nichts.
      const blocked = () => bc.charger === 'victron' && victronWallboxBlocked(getCfg() || {});
      if (next.kind !== 'stop' && blocked()) return { ok: false, error: VICTRON_WALLBOX_BLOCKED_TEXT };
      // evcc-Modus von vorher merken (fuer das Ende bei ausgeschalteter
      // Weitergabe), im Lock bestimmt. Laeuft schon ein Override, bleibt dessen
      // Herkunft.
      return locked(async () => {
        // Offener Hinweis zu diesem Ladepunkt: DAS war der Modus von vorher —
        // nicht das von DVhub gesetzte „aus“.
        const pending = bc.charger === 'evcc' ? owned.get(targetKey(bc)) : null;
        if (!override && pending?.restore) {
          // Ausstehende Rückkehr an diesem Ladepunkt: DAS ist der Modus von
          // vorher; das Ende dieses Overrides stellt ihn her.
          next.prevMode = pending.restore.mode;
          setOwned(targetKey(bc), { ...pending, restore: null });
        } else if (!override && bc.charger === 'evcc') {
          try {
            const st = await getCharger(cfg, bc).status();
            const own = next.kind === 'stop' ? 'off' : 'now';
            if (st?.ok && typeof st.raw?.mode === 'string' && st.raw.mode !== own) next.prevMode = st.raw.mode;
          } catch { /* ohne Vorher-Modus: Ende = Stopp-Modus */ }
        }
        // Beim Wechsel der Leistung bleibt die Herkunft (Startzeit, Modus) erhalten.
        if (override) {
          next.startedAt = override.startedAt;
          next.seenConnected = override.seenConnected;
          if (override.prevMode) next.prevMode = override.prevMode;
        }
        override = next;
        setDeferred(targetKey(bc), false);
        persistOverride();
        pushLog('ev_override_start', { kind: next.kind, powerW: next.powerW, requestedW: next.requestedW, until: next.until });
        const result = await runTick(true);
        if (result === PREEMPTED) tick({ force: true }).catch(() => {});
        if (blocked() && result?.ok !== true) {
          const error = VICTRON_WALLBOX_UNTOUCHED_TEXT;
          return { ok: true, error, override: override ? { ...override } : null, result: { ok: false, error, override: true } };
        }
        return { ok: true, override: override ? { ...override } : null, result };
      });
    },
    /** Override beenden; danach gilt wieder der EOS-Plan (bzw. die Wallbox selbst). */
    // `error`: die Wallbox hat das Zuruecksetzen nicht angenommen — der
    // Override ist trotzdem weg, die Anzeige soll den Fehler aber zeigen.
    async clearOverride() {
      return locked(async () => {
        if (!override) return { ok: true, override: null, result: null, error: null };
        // Im Not-Halt bleibt „Laden stoppen“ stehen: Beenden hiesse Laden wieder
        // erlauben — eine Steuerhandlung, die der Not-Halt gerade unterbindet.
        if (isPaused() && isStopOverride()) {
          return { ok: false, error: 'emergency_stop_active', override: { ...override } };
        }
        const cfg = getCfg() || {};
        const bc = resolveEvccBridgeConfig(cfg);
        const ended = await endOverride('cleared', cfg, bc);
        const result = await runTick(true);
        // Ein Moduswechsel hatte Vorrang vor dem EOS-Abruf: gleich noch einmal.
        if (result === PREEMPTED) tick({ force: true }).catch(() => {});
        let error = null;
        if (ended && ended.ok === false) error = ended.error || 'Wallbox hat nicht geantwortet';
        else if (result?.ok === false && !result.skipped) error = result.error || null;
        return { ok: true, override: null, result, error };
      });
    },
    getOverride: () => (override ? { ...override } : null),
    /**
     * § 14a: Obergrenze in W, die an der eingestellten Wallbox sicher gilt —
     * aus dem Nachweis (boxMax: höchster Strom nach der letzten eindeutigen
     * Quittung). null = nicht nachgewiesen (unklarer Befehl, unbekannt, frei
     * gegeben, Not-Halt, andere Box): sie darf bis zu ihrer vollen Leistung
     * ziehen. Die §14a-Aufteilung gibt anderen Geräten frei gewordenes Budget
     * erst, wenn eine kleinere Grenze hier angekommen ist.
     */
    gridCapBoundW() {
      try {
        const cfg = getCfg() || {};
        const bc = resolveEvccBridgeConfig(cfg);
        const charger = getCharger(cfg, bc);
        if (!charger?.isConfigured?.()) {
          // Laut Einstellung keine Box (evcc ohne URL, direkte Box ohne
          // Adresse): nichts zurückhalten, was sie zieht, zählt über die
          // Messung (paragraph14a). Eingerichtet, aber gerade nicht auffindbar
          // (Victron vor dem GX-Scan, EEBUS ohne LPC): nicht nachgewiesen.
          return bc.charger !== 'evcc' && directWallboxConfigured(cfg) ? null : 0;
        }
        const key = targetKey(bc);
        const ident = charger.limitIdentity;
        // Strom je Phase in W. Dreiphasig gerechnet (schaltet die Box hoch, gilt
        // es trotzdem) — außer fest einphasig (evcc: phasesConfigured 1).
        let ph = bc.phases === 1 ? 1 : 3;
        if (bc.charger === 'evcc') {
          const lp = findLoadpoint(bc.loadpoint);
          ph = !phasesUpPending(key, ident) && (Number(lp?.phasesConfigured) === 1 || (lp == null && bc.phases === 1)) ? 1 : 3;
          const off = boxMax.get(`${key}:off`);
          if (off && off.identity === ident && off.amps === 0) return 0;
        }
        const p = boxMax.get(key);
        if (!p || p.identity !== ident) return null;
        const a = p.amps == null ? p.upTo : p.reqA ?? p.amps;
        if (a == null || !Number.isFinite(Number(a))) return null;
        return Number(a) * bc.voltageV * ph;
      } catch { return null; }
    },
    /**
     * § 14a: Kann DVhub die eingestellte Box gerade steuern? false = eingerichtet,
     * aber kein Weg dorthin (Victron vor dem GX-Scan, Victron über MQTT) — die
     * §14a-Aufteilung zeigt dann einen eigenen Grund für den Rückhalt.
     */
    chargerSteerable() {
      try {
        const cfg = getCfg() || {};
        return getCharger(cfg, resolveEvccBridgeConfig(cfg))?.isConfigured?.() === true;
      } catch { return false; }
    },
    /** Moduswechsel von Hand (main-wallbox.js): { mode, loadpoint, command(opts) }. */
    manualMode,
    /** Eine Leistungsgrenze kann sich geändert haben: strenger gilt sofort. */
    limitsChanged,
    /** Steht eine evcc-Rückkehr aus? (Netzanschluss-Wächter: Wallbox bleibt eingeschrieben.) */
    hasPendingRestore: () => pendingRestores().length > 0,
    getStatus() {
      const cfg = getCfg() || {};
      const bc = resolveEvccBridgeConfig(cfg);
      const t = now();
      const current = slotAt(lastPlan, t);
      return {
        enabled: bc.enabled,
        charger: bc.charger,
        // Victron-Wallbox mit diesem Profil nicht steuerbar (victron-host.js).
        chargerBlocked: bc.charger === 'victron' && victronWallboxBlocked(cfg),
        chargerConfigured: (() => { try { return getCharger(cfg, bc).isConfigured(); } catch { return false; } })(),
        evccUrlSet: Boolean(cfg.evcc?.url),
        loadpoint: bc.loadpoint,
        phases: bc.phases,
        minCurrentA: bc.minCurrentA,
        maxCurrentA: Math.round(bc.maxCurrentA * 10) / 10,
        stopMode: bc.stopMode,
        onePhaseCharging: (() => { try { return onePhaseChargingAvailable(cfg, getEvccLoadpoints()); } catch { return false; } })(),
        // Phasen vom Kunden umgestellt: { found, expected, since } oder null.
        phasesByCustomer: owned.get(targetKey(bc))?.phasesForeign ?? null,
        // Phasen vor DVhubs eigenem Befehl (0 = automatisch): darauf stellt
        // DVhub nach seiner Ladung zurück. null = nichts zurückzustellen.
        phasesRestoreTo: owned.get(targetKey(bc))?.phasesPrev ?? null,
        // Max-Ladestand: Grenze, Ladestand und ob DVhub gerade deshalb nicht lädt.
        maxStop: (() => {
          let l;
          try { l = getEvMaxStop(); } catch { l = null; }
          return l ? { maxSocPct: l.maxSocPct, socPct: l.socPct ?? null, active: !!maxHold, since: maxHold?.since ?? null } : null;
        })(),
        solutionGeneratedAt: lastGeneratedAt,
        override: override ? { ...override, ...overrideLimits(bc) } : null,
        overrideLimits: overrideLimits(bc),
        current: current ? { ...current, ts: new Date(current.ts).toISOString(), endTs: new Date(current.endTs).toISOString() } : null,
        lastSent,
        lastError: (bc.charger === 'victron' && victronWallboxBlocked(cfg) ? VICTRON_WALLBOX_UNTOUCHED_TEXT : lastError) || (pendingRestores()[0]
          ? `evcc stand vor „Sofort laden“ auf „${pendingRestores()[0].restore.mode}“ — DVhub stellt es zurück, sobald ${pendingRestores()[0].restore.reason === 'paused' ? 'der Not-Halt aufgehoben ist' : 'keine Leistungsgrenze mehr gilt'}.`
          : null),
        restoreHint: pendingRestores()[0] ? { ...pendingRestores()[0].restore, loadpoint: pendingRestores()[0].loadpoint } : null,
        lastTickAt: lastTickAt ? new Date(lastTickAt).toISOString() : null,
        // Die naechsten 24 h fuer die Anzeige.
        plan: lastPlan
          .filter((slot) => slot.endTs > t && slot.ts < t + 24 * 3600_000)
          .map((slot) => ({ ...slot, ts: new Date(slot.ts).toISOString(), endTs: new Date(slot.endTs).toISOString() }))
      };
    }
  };
}
