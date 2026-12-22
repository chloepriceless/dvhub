// schedule-eval.js -- Schedule evaluation brain with timer lifecycle.
// Extracted from server.js (Phase 4, Plan 02).
// Controls hardware via injected transport: applyDvVictronControl, applyControlTarget.
// Evaluates schedule rules every ~15 seconds, writes control signals to Victron inverter.

import fs from 'node:fs';

import { atomicWriteControlState } from './control-state-io.js';
import { localMinutesOfDay, victronFieldAgeMs, victronFieldStale, controlWriteBoundsError, clampMinSoc, MAX_BATTERY_DISCHARGE_W } from './server-utils.js';
import {
  autoDisableStopSocScheduleRules,
  autoDisableExpiredScheduleRules,
  scheduleMatch
} from './schedule-runtime.js';
import { isSmallMarketAutomationRule, SLOT_DURATION_MS } from './market-automation-builder.js';
// Plan 09-07: safeInterval — der Eval selbst läuft als setTimeout-Kette
// (evalTimeout); safeInterval trägt den 5-s-Zero-Feed-in-Regelkreis (B-1112
// Stufe 2), damit ein Throw im Tick den Takt nicht stillschweigend beendet.
import { safeInterval } from './services/safe-async.js';
// A24 (Christin 23.11.2026): Schreib- und Lesezeitpunkte zusätzlich monoton stempeln (unsichtbar, nie gespeichert) —
// Reihenfolge „Messwert nach dem Schreiben“ und Frische des Zählers überstehen so einen Sprung der Systemzeit.
import { monoNow, stampAfter, stampMono, monoStampAge, monoStampOf } from './services/mono-clock.js';
import { encodeSunspecFloat32, decodeSunspecFloat32 } from './services/inverter/sunspec.js';
import { getPowerLimits } from './services/power-limits.js';
// Zweite GX am selben Anschluss: EOS-Ziele gelten fuer beide Akkus zusammen.
import { planningCfg, planningSocPct, floorSocPct } from './services/multi-gx/planning.js';
import { createFloorHandoff } from './services/multi-gx/floor-handoff.js';
import { capLoopStep } from './services/feed-in-cap/index.js';
import { notHaltAllowsControlSource, notHaltAllowsDvReason, notHaltContinues } from './services/emergency-stop/policy.js';
import {
  resolvePeakShaving, peakShavingTelemetry, clampGridSetpoint, knownMaxDischargeW, dischargeStep,
  decodeMaxDischargeRaw, DISCHARGE_RELEASE_TICKS, MAX_DISCHARGE_INT32_ADDR, MAX_DISCHARGE_INT16_ADDR
} from './services/peak-shaving/index.js';
// EOS-Regeln aus der Ablage gelten nie länger als ihr Plan.
import { eosPlanKeepMs, planRuleAgeState } from './services/optimizer/plan-age.js';
// Netzlade-Freigabe: an der Ausführung dieselbe wie beim Planen.
import { isEosGridChargeRule, isGridChargeLicensed, mayExecuteGridCharge } from './services/optimizer/grid-storage.js';
// Netzstrom im Akku (Christin 01./02.11.2026): solange der Zähler sperrt, darf
// der Akku nicht ins Netz entladen — nur der PV-Überschuss geht hinaus.
import { gridShareExportCapW, GRID_SHARE_FIELD_MAX_AGE_MS } from './services/optimizer/grid-share.js';
// Netzanschluss und Peak Shaving: gemeinsamer Kern der Bezugsgrenzen.
import { capPositiveSetpoint } from './services/import-limit/core.js';
import { createEosThresholdAssist } from './services/optimizer/eos-threshold-assist.js';
import { createBuiltinPeakShaving } from './services/peak-shaving/builtin.js';
import { createSungrowEms, endpointKeyOf, sungrowEmsConf, resolveSecondInverter } from './services/inverter/sungrow.js';
import { createBatteryActuatorHost } from './services/inverter/battery-actuator-host.js';
import { deviceMatchesIdentify } from './services/inverter/register-identify.js';
import { RELEASE_BACKOFF_AFTER, RELEASE_BACKOFF_MS } from './services/release-backoff.js';
import { c2AllowsRelease, createLegacyGate, INVERTER_GATE_DEVICE, inverterLegacyPolicy, inverterLegacySink, inverterReleaseState, unwrapLegacyWrite } from './services/gate/legacy.js';

// T-0118 sell-price floor: a gridSetpointW more negative than this counts as a
// FORCED grid export (arbitrage), eligible for sell-price-floor suppression.
// Self-consumption setpoints (e.g. -100) and the neg-price limit (-40) are well
// above it and are never gated.
const FORCED_EXPORT_THRESHOLD_W = -1000;

// Operator request (Christin 2026-06-21): the /api/log ring was flooded by one
// identical `control_write` line every control cycle for the reg-2716 keepalive
// re-writes (~5 s), drowning out everything else within ~1–2 min. Keepalive
// writes are now aggregated in the log: at most ONE `control_keepalive` summary
// per target per this window, carrying the suppressed count. The hardware write
// and DB telemetry still happen every cycle — only the operator log is thinned.
const KEEPALIVE_LOG_THROTTLE_MS = 60000;

// T-0075: per-target classifier for the universal discharge floor. The "enables
// battery discharge" direction is NOT uniform across write targets, so a naive
// `value < 0` would be wrong for maxDischargeW. Returns the safe "no discharge"
// hold value when `value` would enable/force battery discharge for `target`,
// else null (= not a discharge-enabling write → the floor leaves it untouched).
//   gridSetpointW (2700, int16): negative = grid export / discharge   → hold 0
//   chargeCurrentA (2705, int16): charge current positive; negative = discharge
//     direction (a positive charge command is never an over-drain risk)  → hold 0
//   maxDischargeW (2704, int16): 0 = no discharge, positive = cap in W, -1 =
//     unlimited; ANY non-zero value ENABLES discharge                    → hold 0
// Verified against config-model.js controlWrite defaults (see T-0075-DESIGN E1).
// Einspeise-Puffer (GitHub #12 + Christin 29.07.) — EIN Wert, kein eigener
// Regler: der bereits vorhandene `schedule.defaultGridSetpointW`.
//
// Beide Melder beschreiben denselben Wert. Johann (#12): „…als mindest Export,
// wenn der Börsenpreis nicht <0 ist. Sozusagen auf den ‚Default Grid' Wert."
// Christin: sein eingestelltes -100 wurde während der Abregelung vom
// eingebauten -40 überschrieben. Deshalb wirkt der Default-Sollwert jetzt
// überall als Untergrenze, statt nur zu greifen, wenn gar keine Regel läuft.
//
// null = kein Puffer (Wert ist 0, leer oder positiv) → unverändertes Verhalten.
export function exportBufferFloorW(cfg) {
  const v = Number(cfg?.schedule?.defaultGridSetpointW);
  if (!Number.isFinite(v) || v >= 0) return null;
  return Math.round(v);
}

// Obergrenze für den Puffer WÄHREND der Abregelung. Darüber hinaus wäre es kein
// Ausregeln von Lastsprüngen mehr, sondern ein echter Verkauf bei negativem
// Preis — dieselbe Schwelle, mit der das EEG/§14a-Gate eine erzwungene
// Netzentladung erkennt. Im Normalbetrieb gilt sie nicht.
const CURTAILMENT_BUFFER_LIMIT_W = FORCED_EXPORT_THRESHOLD_W;

// M14b: Tagesbudget für den dvControl-Einspeise-Sequenzpfad (feedExcessDcPv:
// 13074/13087/13088/31222) — eigener Zähler neben dem 13050-EMS-Budget. Analog
// MODE_WRITES_PER_DAY=20: eine schreibende Sequenz (ein Abregel-Wechsel) = 1. Bei
// Erschöpfung wird der Zustand GEHALTEN (nicht weiter geschrieben) und gemeldet.
// Normalbetrieb hat wenige Wechsel/Tag; die Grenze greift nur bei Flattern (Fehler).
const DV_SEQ_WRITES_PER_DAY = 20;

const VERIFY_DEFAULT_DELAY_MS = 4000;
const VERIFY_DEFAULT_MIN_INTERVAL_MS = 30000;

// Schreib-Verifikation (T-VERIFY). Bis 1.0.9 Beta (nur im Bleeding-Edge-Kanal
// wirksam), seit 1.0.10 in jedem Kanal; Standard in config-model.js.
export function resolveControlWriteVerify(cfg = {}) {
  const vc = cfg?.schedule?.controlWriteVerify || {};
  const delayMs = Number(vc.delayMs);
  const minIntervalMs = Number(vc.minIntervalMs);
  return {
    // Seit 1.0.10 kein Beta mehr: in jedem Kanal wirksam. Der Standard steht
    // allein in config-model.js (CONTROL_WRITE_VERIFY_DEFAULT_ENABLED).
    enabled: vc.enabled === true,
    delayMs: delayMs > 0 ? delayMs : VERIFY_DEFAULT_DELAY_MS,
    minIntervalMs: minIntervalMs > 0 ? minIntervalMs : VERIFY_DEFAULT_MIN_INTERVAL_MS,
    toleranceAbs: Number(vc.toleranceAbs) || 0
  };
}

// Register-Adresse eines Modbus-Ziels: endliche ganze Zahl ≥ 0, als Zahl oder Zahlentext (Config-Werte kommen auch
// als Text). Alles andere (fehlt, null, '', Text, negativ, gebrochen) kodierte der Transport still als Register 0
// bzw. auf ein anderes Register.
function isRegisterAddress(a) {
  if (typeof a === 'number') return Number.isInteger(a) && a >= 0;
  if (typeof a === 'string' && a.trim() !== '') { const n = Number(a); return Number.isInteger(n) && n >= 0; }
  return false;
}

function dischargeFloorHold(target, value) {
  const v = Number(value);
  if (!Number.isFinite(v)) return null;
  if (target === 'gridSetpointW' || target === 'chargeCurrentA') return v < 0 ? 0 : null;
  if (target === 'maxDischargeW') return v !== 0 ? 0 : null;
  return null;
}

// T-0099 Pflicht-Quellen (Klassifizierung). Diese Menge sagt nur noch, welche
// Quellen Schutz-/Rechtswerte sind (Einspeise-Puffer, EEG-Tor, Netzstrom-
// Deckel u. a. lassen sie unangetastet):
//   negative_price_protection  — §51 EEG-Abregelung bei negativem Preis
//   manual_override_soc_floor  — T-0002 Sicherheits-Nullung am SoC-Boden
//   emergency_stop             — bis bd18f099 die gridSetpointW=0-Neutralisierung des
//                                Not-Halts; seit Christins Entscheidung 10.11.2026
//                                („Netz-Sollwert … nichts ändern“) ohne Aufrufer und
//                                im Not-Halt geblockt (policy.js)
// Diskretionär: dc_export_mode (Christin 12.06.2026), sell_price_floor,
// rule:*, eos_optimization, emhass_optimization, api_manual_write, manual_override*, default.
//
// NOT-HALT (Tor in applyControlTarget): bis 1.0.9 schrieben die Pflicht-Quellen
// im Not-Halt weiter. Seit 1.0.10 gilt Christins Entscheidung vom 10.11.2026
// „Ja, Not-Halt heißt auch die Punkte von §51 usw.“ — „als ob die Kiste aus
// ist“: im Not-Halt schreibt nur noch je eine Rücknahme DVhub-eigener Vorgaben
// (NOT_HALT_ONE_SHOT_SOURCES), den Netz-Sollwert gar nicht (10.11.2026); welche
// Pflicht-Klasse doch weiterläuft, steht in services/emergency-stop/policy.js
// (Whitelist, fail-safe: Unbekanntes ist im Not-Halt blockiert). Der PV-Sperr-
// Pfad applyDvVictronControl (2707/2708, Sequenzen) folgt derselben Tabelle:
// eine von DVhub gesetzte Sperre wird einmal freigegeben (notHaltDvDecision).
// Lesen (polling.js) bleibt unberührt.
const MANDATORY_CONTROL_SOURCES = new Set([
  'negative_price_protection',
  'manual_override_soc_floor',
  'emergency_stop'
]);

// Je Not-Halt (erkannt an pausedAt) höchstens eine Rücknahme je Quelle.
function notHaltOneShotState(ctrl) {
  const at = Number(ctrl.pausedAt) || 0;
  if (!ctrl._notHaltOneShot || ctrl._notHaltOneShot.at !== at) ctrl._notHaltOneShot = { at, used: {} };
  return ctrl._notHaltOneShot;
}

export function isMandatoryControlSource(source) {
  return MANDATORY_CONTROL_SOURCES.has(String(source));
}

// Schreibtor (VCL-Vertrag v6 A.5): Gründe einer PV-Sperre aus einer Pflichtquelle — dieselben drei wie
// feedInMandatoryBlockReason() und policy.js DV_REASON_CLASS (§ 51 negativer Preis, Direktvermarkter-Abregelung,
// §-14a-Produktionssperre). Eine solche Sperre ist `protectiveLimit`, jede andere (Regel, Handvorgabe) `command`.
const DV_PROTECTIVE_REASONS = new Set(['negative_price_protection', 'dv_forced_off', 'paragraph14a_production_block']);

// Schreibtor, Pfad 1 (applyControlTargetCore, A.5): Quellen einer Schutz-Begrenzung — die Pflicht-Quellen
// (MANDATORY_CONTROL_SOURCES: § 51, Sicherheits-Nullung am SoC-Boden, Not-Halt), die § 14a-Bezugsgrenze der Steuerbox
// und die Akku-Hilfe des Netzanschlusses (A.5 nennt „Netzanschluss“ ausdrücklich). Auch ihr Lebenszeichen ist
// protectiveLimit (Art keepalive): es führt dieselbe Schutz-Begrenzung nach, wie der 5-s-Takt des Deckels (Pfad 5).
const CONTROL_PROTECTIVE_SOURCES = new Set([...MANDATORY_CONTROL_SOURCES, 'paragraph14a_limit', 'grid_connection_assist']);
// Rücknahmen einer eigenen Vorgabe auf den Wert davor (Entladegrenze 2704): außerhalb des Not-Halts autoRestore, im
// Not-Halt der eine Durchgang (haltNeutralize, NOT_HALT_ONE_SHOT_SOURCES — die Wertprüfung macht der Pfad).
const CONTROL_RESTORE_SOURCES = new Set(['peak_shaving_restore', 'grid_connection_restore', 'multi_gx_handoff_stop', 'multi_gx_handoff_restore']);

/**
 * Aktionsklasse und Art eines Chokepoint-Writes (A.5) — nur Beschriftung im Legacy-Modus; entscheidend im Not-Halt:
 * dort lässt die Bestandsprüfung (T-0099) nur die eine Rücknahme (→ haltNeutralize) und eine weiterlaufende
 * Pflicht-Klasse (→ protectiveLimit, auch als Lebenszeichen) durch, und genau diese beiden lässt das Tor im Lauf zu.
 */
export function controlTargetAction(source, { paused = false, oneShot = false, keepalive = false } = {}) {
  const s = String(source);
  if (paused && oneShot) return { action: 'haltNeutralize', kind: 'neutralize' };
  if (CONTROL_PROTECTIVE_SOURCES.has(s)) return { action: 'protectiveLimit', kind: keepalive ? 'keepalive' : 'write' };
  if (CONTROL_RESTORE_SOURCES.has(s)) return { action: 'autoRestore', kind: keepalive ? 'keepalive' : 'restore' };
  return keepalive ? { action: 'keepalive', kind: 'keepalive' } : { action: 'command', kind: 'write' };
}

/**
 * EOS "Akku halten" (closedLoopHold): positiver Sollwert, aber KEIN Netzladen.
 * Der Bezug deckt nur die Last und wird jeden Takt aus Live-Werten begrenzt
 * (Live-Last − Live-PV − Puffer), der Akku laedt dabei nie aus dem Netz. Darum
 * nimmt das Netzlade-Verbot (allowGridCharge, EEG/MiSpeL) diese Regel aus.
 */
export function isEosGridHoldRule(rule) {
  return rule?.source === 'forecast_optimizer' && rule?.optimizer === 'eos' && rule?.closedLoopHold === true;
}

/**
 * Netzlade-Freigabe für eine Plan-Regel (beim Aufräumen je Takt und bei der Auswahl der aktiven Regel). true = die Regel
 * darf bleiben: kein Netzladen, „Akku halten“, freigegeben — oder Sungrow, wo das Netzlade-Tor (applyControlTarget)
 * den Sollwert auf die Hauslast deckelt und das Laden aus dem Netz sperrt (Punkt 1).
 */
function planRuleGridChargeOk(rule, cfg) {
  if (rule.target !== 'gridSetpointW' || !(Number(rule.value) > 0) || isEosGridHoldRule(rule)) return true;
  return mayExecuteGridCharge(cfg, { eos: isEosGridChargeRule(rule) }) || Boolean(sungrowEmsConf(cfg));
}

export function createScheduleEvaluator(ctx) {
  const { state, getCfg, transport, pushLog, telemetrySafeWrite, persistConfig } = ctx;
  // Einspeisung aus Akku 2, wenn Akku 1 am harten Boden steht (Schalter
  // multiGx.exportHandoffAtFloor, ab Werk aus) — siehe services/multi-gx/floor-handoff.js.
  // Braucht der Netzanschluss den Akku (Waechter kuerzt Lasten, eine Quelle wie
  // §14a fordert Akku-Hilfe an), sperrt die Uebergabe Akku 1 nicht bzw. nimmt
  // die Sperre zurueck (services/grid-connection, Merge 1.0.10).
  const gridNeedsBattery = () => {
    const sum = ctx.gridConnection?.summary?.();
    if (!sum || sum.paused === true) return false;
    // EOS-Schwelle (gehaltener Slot): wirksam, auch wenn der Wächter dieselbe
    // Grenze schon deckt und keine eigene Anforderung steht.
    const eos = sum.eosThreshold;
    return (Array.isArray(sum.caps) && sum.caps.length > 0) || sum.exhausted === true
      || (Array.isArray(sum.assistSources) && sum.assistSources.length > 0)
      || (eos != null && (eos.requested === true || eos.coveredBy != null));
  };
  // Eindeutige Ruecklesung der Entladegrenze fuer die Uebergabe (Modbus):
  // Victron 2720 (int32, W) — 2704 zeigt „unbegrenzt“ (−1) als 0, wie bei Peak
  // Shaving und dem Entlade-Waechter. Exception 1/2 (Venus < 3.50) = kennt 2720 nicht.
  async function readExactMaxDischargeW() {
    const conf = getCfg()?.controlWrite?.maxDischargeW;
    if (typeof transport?.mbRequest !== 'function' || Number(conf?.address) !== MAX_DISCHARGE_INT16_ADDR) return { unsupported: true };
    let regs;
    try {
      regs = await transport.mbRequest({ fc: 3, host: conf.host, port: conf.port, unitId: conf.unitId, timeoutMs: conf.timeoutMs, address: MAX_DISCHARGE_INT32_ADDR, quantity: 2 });
    } catch (e) {
      if (/^modbus exception (1|2)\b/.test(String(e?.message))) return { unsupported: true };
      throw e;
    }
    if (!Array.isArray(regs) || regs.length < 2 || !regs.slice(0, 2).every((w) => Number.isFinite(Number(w)))) {
      throw new Error('2720: unvollständige Antwort');
    }
    const raw = (((Number(regs[0]) & 0xffff) << 16) | (Number(regs[1]) & 0xffff)) | 0;
    return { value: raw < 0 ? -1 : raw };
  }
  const floorHandoff = ctx.floorHandoff
    || createFloorHandoff({
      getCfg, state, pushLog, store: ctx.floorHandoffStore || null, transportType: () => transport?.type,
      batteryNeeded: gridNeedsBattery, readExactMaxDischargeW
    });
  const notHaltOneShotUsed = (source) => notHaltOneShotState(state.ctrl).used[source] === true;
  const markNotHaltOneShot = (source) => { notHaltOneShotState(state.ctrl).used[source] = true; };

  // Schwellen-Peak-Shaving aus dem EOS-Plan (EOS-PR D): in gehaltenen Slots
  // deckt der Akku den Bezug über der Schwelle (ctx.batteryAssist, Quelle
  // 'eos-threshold'). Spät gebunden: ctx.batteryAssist entsteht mit dem Wächter.
  const eosThreshold = createEosThresholdAssist({
    state, getCfg, pushLog,
    getAssist: () => ctx.batteryAssist || ctx.gridConnection?.batteryAssist || null,
    // Peak Shaving deckt die Plan-Schwelle selbst ab (P2) — nur mit dem Dienst.
    getPeakShavingTargetW: () => (typeof ctx.peakShaving?.eosTargetW === 'function' ? ctx.peakShaving.eosTargetW(getCfg()) : null)
  });

  // Sungrow-Hybrid (T-0422, Beta): Netz-Sollwert über den EMS-Modus nachbilden
  // (controlWrite.gridSetpointW.emulate 'sungrow-ems'). Ohne dieses Profil ruht er.
  // Zweiter Sungrow-WR mit eigenem Schreibpfad (Punkt 3, Split-Steuerung): separate EMS-Instanz auf die
  // Slave-Verbindung (eigener Besitz-Merker, eigener Status-Key), vom Master bei Vorgaben angesteuert. Nur aktiv,
  // wenn sungrow.secondInverter.control = 'split'; sonst bleibt der Slave ungenutzt (Standard self-only).
  // Schreibtor (VCL-Vertrag v6 D.1, H-1 Phase 2): beide Instanzen schreiben über DAS Tor des Prozesses (server.js
  // ctx.gate) im Legacy-Modus, je mit eigenem Gerätenamen und eigenem Transport. Ohne ctx.gate (Tests, die den
  // Evaluator allein bauen) ein eigenes Tor mit denselben Richtlinien und derselben Not-Halt-Marke.
  const writeGate = ctx.gate || createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true });
  const sungrowSlaveEms = ctx.sungrowSlaveEms || createSungrowEms({
    state, getCfg, transport: ctx.sungrowSlaveTransport || transport, pushLog, gate: writeGate,
    statePath: ctx.sungrowSlaveEmsStatePath || null,
    statusKey: 'sungrowEmsSlave',
    // Slave: der zweite WR folgt dem Master-Modus (Feld #5) — der Aktuator schreibt NIE 13050 und prüft seinen
    // Modus nicht zurück, nur Befehl/Leistung (13051/13052).
    isSlave: true,
    connOverride: () => {
      const c = resolveSecondInverter(getCfg());
      return c.enabled ? { host: c.host, port: c.port, unitId: c.unitId, timeoutMs: c.timeoutMs } : null;
    },
  });
  const sungrowEms = ctx.sungrowEms || createSungrowEms({ state, getCfg, transport, pushLog, gate: writeGate, statePath: ctx.sungrowEmsStatePath || null, slaveActuator: sungrowSlaveEms, forcedHeartbeatPath: ctx.sungrowForcedHeartbeatPath || null, resolveForcedRunHeartbeatPath: ctx.resolveSungrowForcedRunHeartbeatPath || null, writeDayMirror: ctx.sungrowWriteDayMirror || null, forcedOwner: ctx.sungrowForcedOwner || null, watchdogReleases: ctx.sungrowWatchdogReleases || null, setWarning: ctx.setSystemWarning || null, modbusHealth: ctx.sungrowMasterHealth || null });

  // Akku-Aktuatoren weiterer Hersteller (Rahmen 06.12.2026, services/inverter/battery-actuators.js): ein Profil mit
  // controlWrite.<ziel>.emulate '<name>' (nicht 'sungrow-ems') fährt den Aktuator aus der Registry — eine Instanz je
  // Name, Schreibtor am Gerät `battery-<name>`, Takt wie der Sungrow-EMS, Freigabe bei Not-Halt/Abweisung/Beenden.
  // Ohne solches Profil ruht der Host (kein Aktuator, kein Write).
  const batteryActuators = ctx.batteryActuatorHost || createBatteryActuatorHost({
    state, getCfg, transport, gate: writeGate, pushLog,
    deviceGate: () => deviceWriteGate(getCfg()),
    statePathFor: typeof ctx.batteryActuatorStatePath === 'function' ? ctx.batteryActuatorStatePath : null,
  });
  // Läuft der Sollwert über einen Registry-Aktuator? (emulate gesetzt, aber nicht der eingebaute Sungrow-EMS)
  const registryEmulate = (conf) => (conf?.emulate != null && conf.emulate !== 'sungrow-ems' ? String(conf.emulate) : null);

  // === Schreibtor für die Abregel-Pfade (VCL-Vertrag v6 D.1 #2–#5, H-1 Phase 3, Legacy-Modus) ====================
  // Die Abregel-Sequenzen (runDvControlSequence), die Einspeisegrenze 2706 (applyDvFeedInLimit), die Nulleinspeisung/
  // der feste Deckel (zfiWrite) und die Victron-Direktregister/MQTT (applyDvVictronControl) schreiben über DAS Tor am
  // Gerät `inverter` — dem Transport dieser Bewertung. Die Bestandsprüfungen (C2, Not-Halt, Geräte-Tor) bleiben VOR dem
  // Tor und entscheiden wie heute. Je Lauf holt der Pfad direkt nach seiner Not-Halt-Prüfung eine Zulassung
  // (admitLegacyRun): das Tor urteilt dann mit dem Not-Halt-Stand am Laufeingang — heute schreibt eine vor dem
  // Eintritt begonnene Folge zu Ende. `inHalt` nennt die Regel, nach der die Prüfung des Pfads einen Lauf IM Not-Halt
  // zulässt (die eine Freigabe einer eigenen Sperre, eine weiterlaufende Pflicht-Klasse, der Begrenzer davor).
  // Schreibfreigabe des Tors aus derselben Config wie die C2-Prüfung des Laufs. Die Punkte des Geräts kommen aus dem
  // Herstellerprofil: jeder wird vor seinem ersten Write angemeldet (D.0 — das Profil bestimmt im Legacy-Modus).
  const invSinkKind = transport?.type === 'mqtt' ? 'mqtt' : 'modbus';
  writeGate.attachSink(INVERTER_GATE_DEVICE, inverterLegacySink(transport));
  const invPoints = new Set();
  let invRunSeq = 0;
  function admitInverterRun(loop, inHalt = null) {
    invRunSeq += 1;
    return { loop, seq: invRunSeq, step: 0, token: writeGate.admitLegacyRun(INVERTER_GATE_DEVICE, { inHalt }) };
  }
  async function submitInverter(run, cfg, { point, value, source, kind, action, fn, args }) {
    if (!invPoints.has(point)) {
      invPoints.add(point);
      writeGate.setDevicePolicies(INVERTER_GATE_DEVICE,
        Object.fromEntries([...invPoints].map((p) => [p, inverterLegacyPolicy(p, invSinkKind)])));
    }
    writeGate.setRelease(INVERTER_GATE_DEVICE, inverterReleaseState(cfg));
    const v = Number(value);
    const op = {
      device: INVERTER_GATE_DEVICE, point, value: Number.isFinite(v) ? v : 0, source: source || 'dv_control', kind, action,
      lease: null, constraints: { set: {}, caps: {}, enforcedBy: [] }, validUntilMs: null,
      tick: { loop: run.loop, seq: run.seq }, step: run.step++,
      legacy: { sink: INVERTER_GATE_DEVICE, fn, args },
    };
    return unwrapLegacyWrite(await writeGate.submit(op, { run: run.token }), op);
  }

  // Geräte-Tor (Profil identify.requiredForWrites): geschrieben wird erst, wenn
  // polling.js das Gerät erkannt hat und es unterstützt ist — ein falsches oder
  // unbekanntes Gerät hinter derselben Adresse bekommt keinen einzigen Write.
  // === C2 (Christin 16.11.2026): hartes Schreib-Tor bei ungültiger Konfiguration =============================
  // Kaputte/fehlende Herstellerprofil-Datei (oder kaputte config.json) → die wirksame Config trägt Default-Register
  // (z. B. Victron 2716); ein Write ginge an ein möglicherweise FREMDES Gerät. loadConfigFile markiert das mit
  // cfg.writeSafety.ok === false. Dann schreibt KEIN Pfad mehr (Chokepoint, Keepalive/2716, DV-Abregelung,
  // Nulleinspeisung, Sungrow-Aktuator) — die Anlage bleibt ungeregelt, bis jemand eingreift (gewollt, sicherer).
  // Dazu ein LAUTER Alarm, einmal je Grund (nicht jede ~15-s-Runde fluten); beim Erholen wird der Alarm neu scharf.
  // Ausnahme (Christin 19.11.2026, „denke schon“): die EINE Rücknahme beim Not-Halt (`haltRelease`, Aktionsklasse
  // haltNeutralize) darf durch, wenn nur das Herstellerprofil ungültig ist (Torzustand profileInvalid) UND sie ein
  // festes Literal Richtung Grundzustand schreibt: die Freigabe einer eigenen Sperre über die Direktregister/MQTT-Flaggen
  // (feedExcessDcPv = 1, dontFeedExcessAcPv = 0; applyDvVictronControl) und das Abräumen des Deckels (wMaxLimEna = 0;
  // zeroFeedInTick). Die Verbindung ist dann die des Betreibers; Adressen gibt es nur bei victron (Code-Vorgaben, für
  // 2707/2708 gleich dem Profil — test/c2-nothalt-release.test.js), sonst keine (R-T2.1). NICHT ausgenommen: Rücknahmen
  // auf einen gesicherten Wert (2704, 2706, Sequenzschritte) — deren Kodierung käme aus dem ungültigen Profil, bei
  // victron aus den Code-Vorgaben (wichen bei 2704 ab, Codex a5803519 P1; angeglichen 679625e4 — gesperrt bleibt es trotzdem). Das Tor prüft dasselbe
  // (services/gate/index.js checkRelease). Eine kaputte config.json sperrt weiter alles (Vorgaben mit leerem Host →
  // localhost; services/gate/legacy.js inverterReleaseState). Not-Halt-Regel und Adresse des Pfads gelten weiter.
  function writeConfigUnsafeReason(cfg, source = null, { haltRelease = false } = {}) {
    const ws = cfg?.writeSafety;
    if (!ws || ws.ok !== false) {
      if (state.ctrl?._writeUnsafeAlarm) state.ctrl._writeUnsafeAlarm = null;
      return null;
    }
    if (haltRelease === true && state.ctrl?.discretionaryWritesPaused === true && c2AllowsRelease(cfg)) return null;
    const reason = ws.reason || 'config_invalid';
    if (state.ctrl && state.ctrl._writeUnsafeAlarm !== reason) {
      state.ctrl._writeUnsafeAlarm = reason;
      pushLog('control_write_blocked_config_unsafe',
        { reason, manufacturer: ws.manufacturer ?? null, source }, 'error');
    }
    return `config_unsafe_${reason}`;
  }

  function deviceWriteGate(cfg) {
    // C2 zuerst: ungültige Konfiguration sperrt ALLE Gerätewrites, vor jeder herstellerspezifischen Prüfung. Auch die
    // Rücknahmen auf einen gesicherten Wert (Entladegrenze 2704, Sequenzen, 2706) — ihre Kodierung käme aus dem jetzt
    // ungültigen Profil (Codex a5803519 P1); die Literal-Ausnahme steht nur in den beiden Wegen darunter.
    const unsafe = writeConfigUnsafeReason(cfg);
    if (unsafe) return unsafe;
    if (cfg?.identify?.requiredForWrites !== true) return null;
    const d = state.victron?.device;
    // Erkannt gilt nur für die Verbindung, an der erkannt wurde — nach einem
    // Adresswechsel erst wieder schreiben, wenn polling.js neu erkannt hat.
    if (!d || d.endpointKey !== endpointKeyOf(cfg.victron) || !deviceMatchesIdentify(cfg, d)) return 'device_not_identified';
    if (d.supported !== true) return 'device_not_supported';
    return null;
  }

  let stopping = false;
  let evalTimeout = null;

  // ---------------------------------------------------------------------------
  // Private helpers
  // ---------------------------------------------------------------------------

  // Aktueller Spotpreis in ct/kWh, oder null wenn nicht ermittelbar. null heißt
  // ausdrücklich „unbekannt", NICHT „nicht negativ" — Aufrufer, die eine
  // Preisentscheidung treffen, müssen den unbekannten Fall fail-safe behandeln.
  // (Der Preis hängt unter epexNowNext().current, nicht top-level.)
  function currentPriceCtKwh() {
    try {
      const p = typeof ctx.epexNowNext === 'function' ? ctx.epexNowNext()?.current : null;
      const ct = p ? Number(p.ct_kwh) : NaN;
      return Number.isFinite(ct) ? ct : null;
    } catch {
      return null;
    }
  }

  function normWriteType(conf) {
    const writeTypeRaw = String(conf.writeType || (conf.signed ? 'int16' : 'uint16')).toLowerCase();
    return writeTypeRaw === 'signed' || writeTypeRaw === 's16'
      ? 'int16'
      : writeTypeRaw === 'unsigned' || writeTypeRaw === 'u16'
        ? 'uint16'
        : writeTypeRaw;
  }

  function normWordOrder(conf) {
    const wordOrderRaw = String(conf.wordOrder || 'be').toLowerCase();
    return (wordOrderRaw === 'le' || wordOrderRaw === 'little' || wordOrderRaw === 'swapped' || wordOrderRaw === 'swap') ? 'le' : 'be';
  }

  // Gegenstück zu toRawForWrite für saveBefore (Review Regelung 25.10.): den
  // gelesenen Registerwert mit DEMSELBEN Typ (Vorzeichen, 32 bit, Float) und
  // denselben Sentinel-Regeln wie der Lesepfad (polling.js pointFromRegs) in den
  // Engineering-Wert zurückrechnen, den toRawForWrite wieder exakt kodiert.
  // Vorher: `regs[0] * scale + offset` vorzeichenlos — Victron 2706 ab Werk -1
  // (0xFFFF) wurde 6 553 500 W, der restore warf „int16 range exceeded“.
  function fromRawForSave(regs, conf) {
    const writeType = normWriteType(conf);
    const scale = Number(conf.scale ?? 1);
    const offset = Number(conf.offset ?? 0);
    const words = (Array.isArray(regs) ? regs : []).map((w) => Number(w) & 0xffff);
    const le = normWordOrder(conf) === 'le';
    let raw;
    if (writeType === 'float32') {
      const v = decodeSunspecFloat32(words, le ? 'le' : 'be');
      if (v === null) throw new Error('saveBefore: register not implemented (float NaN)');
      return Number((v * scale + offset).toFixed(6));
    }
    if (writeType === 'int32' || writeType === 'uint32') {
      if (words.length < 2) throw new Error('saveBefore: 32-bit point needs two registers');
      const hi = le ? words[1] : words[0];
      const lo = le ? words[0] : words[1];
      raw = hi * 0x10000 + lo;
      if (writeType === 'int32' && raw > 0x7fffffff) raw -= 0x100000000;
    } else {
      if (!words.length) throw new Error('saveBefore: no register value');
      raw = words[0];
      if (writeType === 'int16' && raw >= 0x8000) raw -= 0x10000;
    }
    const rawSentinels = Array.isArray(conf.rawSentinels) ? conf.rawSentinels.map(Number) : [];
    if (rawSentinels.includes(raw)) return raw;
    if (conf.rawSentinelMap && typeof conf.rawSentinelMap === 'object') {
      const hit = Object.entries(conf.rawSentinelMap).find(([, r]) => Number(r) === raw);
      if (hit) return Number(hit[0]);
    }
    return Number((raw * scale + offset).toFixed(6));
  }

  // Steuerpunkte, die eine OBERE Grenze setzen: abwärts runden (toRawForWrite
  // roundMode 'floor'). Ein Profil kann roundMode ausdrücklich setzen.
  const UPPER_LIMIT_POINTS = new Set(['dvFeedInLimitW']);
  function writeConfFor(name, conf) {
    if (!conf || conf.roundMode != null || !UPPER_LIMIT_POINTS.has(name)) return conf;
    return { ...conf, roundMode: 'floor' };
  }

  // Wo ein Sequenzpunkt gelesen wird (Sichern, Rücklesen): Standard FC 3 auf der Schreibadresse. Manche Geräte lesen
  // einen Schreibwert an anderer Stelle zurück (SolaX: Export-Limit schreibt Holding 0x42, liest Input 0xB6) — dann
  // trägt der Punkt `read: { fc, address }` (04.12.2026).
  function seqReadReq(pconf, quantity) {
    const r = pconf.read && typeof pconf.read === 'object' ? pconf.read : {};
    const fc = Number(r.fc) === 4 ? 4 : 3;
    const address = Number.isInteger(Number(r.address)) && r.address != null ? Number(r.address) : pconf.address;
    return { fc, host: pconf.host, port: pconf.port, unitId: pconf.unitId, address, quantity, timeoutMs: pconf.timeoutMs };
  }

  function toRawForWrite(value, conf) {
    const scale = Number(conf.scale ?? 1);
    const offset = Number(conf.offset ?? 0);
    if (!Number.isFinite(scale) || scale === 0) throw new Error('invalid write scale');
    const engineeringValue = Number(value);
    if (!Number.isFinite(engineeringValue)) throw new Error('invalid write value');

    // rawSentinels (2026-07-12, reg-2704-Scale-Fix): Sentinel-Werte sind MODES,
    // keine Messwerte — sie gehen UNskaliert aufs Register. Victron MaxDischarge-
    // Power (2704): 0 = Entladung sperren, -1 = unbegrenzt; das Register selbst
    // zählt in 10-W-Schritten (scale 10). Ohne Passthrough würde -1 mit
    // scale 10 zu round(-0.1) = 0 — aus „unbegrenzt" würde „gesperrt".
    // rawSentinelMap (2026-09-23): Mode-Werte, die das Gerät NICHT als eigenen
    // Rohwert kennt, auf einen gleichwertigen Rohwert abbilden. Victron 2704
    // verwirft raw -1 (= -10 W nach Victron-Skala) STILL und behält den alten
    // Wert — nach einer Sperre (0) blieb der Akku gesperrt. „Unbegrenzt" geht
    // deshalb als raw 32767 (≈ 327 kW) raus; der Poller liest es als -1 zurück.
    const sentinelMap = conf.rawSentinelMap && typeof conf.rawSentinelMap === 'object' ? conf.rawSentinelMap : null;
    if (sentinelMap && Object.hasOwn(sentinelMap, String(engineeringValue))) {
      return toRawForWrite(Number(sentinelMap[String(engineeringValue)]),
        { ...conf, scale: 1, offset: 0, rawSentinels: [], rawSentinelMap: null });
    }
    const rawSentinels = Array.isArray(conf.rawSentinels) ? conf.rawSentinels.map(Number) : [];
    if (rawSentinels.includes(engineeringValue)) {
      // Sentinel 1:1 kodieren: scale/offset überspringen, Typ-Encoding unten
      // (int16-Zweierkomplement für -1 → 0xFFFF) läuft normal weiter.
      return toRawForWrite(engineeringValue, { ...conf, scale: 1, offset: 0, rawSentinels: [] });
    }

    const writeType = normWriteType(conf);
    const wordOrder = normWordOrder(conf);
    // Obere Grenzen (roundMode 'floor', z. B. Einspeisegrenze 2706 in 100-W-
    // Schritten) zur sicheren Seite runden: aus 4250 W wurde sonst raw 43 =
    // 4300 W (Review Regelung 25.10.). Epsilon gegen Float-Rauschen (12.34/0.01).
    const exact = (engineeringValue - offset) / scale;
    const scaled = conf.roundMode === 'floor' ? Math.floor(exact + 1e-9) : Math.round(exact);

    if (writeType === 'int16') {
      if (scaled < -32768 || scaled > 32767) throw new Error(`int16 range exceeded: ${scaled}`);
      const b = Buffer.allocUnsafe(2);
      b.writeInt16BE(scaled, 0);
      const raw = b.readUInt16BE(0);
      return { raw, words: [raw], scaled, writeType, wordOrder: 'be' };
    }

    if (writeType === 'uint16') {
      if (scaled < 0 || scaled > 65535) throw new Error(`uint16 range exceeded: ${scaled}`);
      const raw = scaled & 0xffff;
      return { raw, words: [raw], scaled, writeType, wordOrder: 'be' };
    }

    if (writeType === 'int32') {
      if (scaled < -2147483648 || scaled > 2147483647) throw new Error(`int32 range exceeded: ${scaled}`);
      const b = Buffer.allocUnsafe(4);
      b.writeInt32BE(scaled, 0);
      const words = [b.readUInt16BE(0), b.readUInt16BE(2)];
      if (wordOrder === 'le') words.reverse();
      return { raw: words[0], words, scaled, writeType, wordOrder };
    }

    if (writeType === 'uint32') {
      if (scaled < 0 || scaled > 4294967295) throw new Error(`uint32 range exceeded: ${scaled}`);
      const b = Buffer.allocUnsafe(4);
      b.writeUInt32BE(scaled, 0);
      const words = [b.readUInt16BE(0), b.readUInt16BE(2)];
      if (wordOrder === 'le') words.reverse();
      return { raw: words[0], words, scaled, writeType, wordOrder };
    }

    // SunSpec Float-Modus (B-1112): Engineering-Wert als IEEE-754-Float32 in
    // zwei Registern. Kein Math.round — Float trägt die Nachkommastellen
    // (z. B. WMaxLimPct in 0,01-%-Schritten); scale/offset gelten wie üblich.
    if (writeType === 'float32') {
      const scaledFloat = (engineeringValue - offset) / scale;
      const words = encodeSunspecFloat32(scaledFloat, wordOrder);
      return { raw: words[0], words, scaled: scaledFloat, writeType, wordOrder };
    }

    throw new Error(`unsupported writeType: ${conf.writeType}`);
  }

  // Pro-Gating (Task #11): fehlt isProActive, wird nie gesperrt.
  function isProGateClosed() {
    return typeof ctx.licenseService?.isProActive === 'function'
      && ctx.licenseService.isProActive() === false;
  }

  // SMA rules carry absolute slot timestamps -- enforce them so a rule
  // generated for "tomorrow 03:00" does not accidentally fire today at 03:00.
  function ruleSlotOpen(r, now) {
    if ((isSmallMarketAutomationRule(r) || r.source === 'forecast_optimizer') && r.slotTs != null) {
      const slotTs = Number(r.slotTs);
      const slotEndTs = Number(r.slotEndTs) || (slotTs + SLOT_DURATION_MS);
      if (Number.isFinite(slotTs) && (now < slotTs || now >= slotEndTs)) return false;
    }
    return true;
  }

  // dcExportMode-Regeln (EOS eos_pv_export) mit derselben Prüfung wie
  // Optimierer-Regeln in effectiveTargetValue: Optimierer an, Pro-Lizenz,
  // Slot-Zeitstempel (Review Regelung 25.10. — vorher nur HH:MM, eine alte
  // EOS-Regel feuerte täglich wieder, auch nach Ablauf der Lizenz).
  function dcExportRuleActive(r, mod, now, cfg) {
    if (r.target !== 'dcExportMode' || r.enabled === false || !scheduleMatch(r, mod)) return false;
    if (r.source === 'forecast_optimizer') {
      if (!(cfg.optimizer?.enabled ?? false) || isProGateClosed()) return false;
      if (planRuleAgeState(r, eosPlanKeepMs(cfg), now) !== 'ok') return false;
    }
    return ruleSlotOpen(r, now);
  }

  // Höchste Einspeisung bei gesperrtem Akku (Netzstrom-Zähler): Live-PV-
  // Überschuss, mindestens der Standard-Puffer. Alte Werte zählen als unbekannt.
  // polling.js stempelt pvTotalW nie (abgeleitet) — geprüft werden die
  // gelesenen Felder: DC-PV und jede AC-PV-Phase (Gegenprüfung 8465a540, P3).
  // MQTT liefert aus dem Cache: fieldUpdatedAt ist dann „jetzt“, das Alter des
  // Werts steht in fieldSourceAt — dieselbe Frist wie beim Netzstrom-Zähler
  // (90 s, grid-share.js, Fix 4cf16a5a). Sonst öffneten zehn Minuten alte 6 kW
  // PV den Deckel, und bei ausgefallener PV speiste der Akku ein
  // (Gegenprüfung Release 1.0.9, P2).
  const GRID_SHARE_PV_FIELDS = ['pvTotalW', 'pvPowerW', 'pvAcW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W'];
  function gridShareLiveCapW(cfg) {
    const maxAgeMs = Number(cfg.victron?.telemetryMaxAgeMs ?? 90000);
    const v = state.victron || {};
    const fin = (x) => x != null && Number.isFinite(Number(x));
    const nowMs = Date.now();
    // A26: Empfangsalter aus der monotonen Marke des MQTT-Eingangs (A24); ohne Marke Wanduhr wie bisher.
    const sourceStale = (f) => {
      const at = Number(v.fieldSourceAt?.[f]);
      if (!(at > 0)) return false;
      return (monoStampAge(v.fieldSourceAt, f) ?? (nowMs - at)) > GRID_SHARE_FIELD_MAX_AGE_MS;
    };
    const stale = (f) => victronFieldStale(state, f, maxAgeMs, nowMs) || sourceStale(f);
    // Einfrier-Wächter, Einfrier-Verdacht (Wächter aus) oder Kreuzprobe: die
    // Stempel sind frisch, die Werte aber eingefroren bzw. widersprüchlich —
    // dieselben Signale, mit denen grid-share.js nicht abbucht. Dann sind PV
    // und Last unbekannt, nur der Puffer (Gesamtprüfung Release 1.0.9, Befund 2:
    // mittags eingefrorene 6 kW PV öffneten abends den Deckel für Akkustrom).
    const untrusted = v.freeze?.active === true || v.freezeSuspect?.active === true || v.sourceMismatch?.active === true;
    const totalRaw = v.pvTotalW ?? v.pvPowerW;
    const pvFresh = GRID_SHARE_PV_FIELDS.every((f) => !stale(f));
    const pvKnown = !untrusted && fin(totalRaw) && pvFresh;
    const dcW = fin(v.pvPowerW) ? Math.max(0, Number(v.pvPowerW)) : 0;
    const totalW = pvKnown ? Math.max(0, Number(totalRaw)) : null;
    const loadKnown = !untrusted && fin(v.selfConsumptionW) && !stale('selfConsumptionW');
    return gridShareExportCapW({
      pvAcW: totalW == null ? null : Math.max(0, totalW - dcW),
      pvDcW: totalW == null ? null : Math.min(dcW, totalW),
      loadW: loadKnown ? Number(v.selfConsumptionW) : null,
      bufferW: exportBufferFloorW(cfg) ?? 0
    });
  }

  // Live-Netto-Last (Last − PV) minus Sicherheitspuffer, höchstens so viel Netzbezug deckt nur die Hauslast,
  // nie den Akku (Grundlage für „EOS Akku halten" eos_grid_hold UND das Netzlade-Tor Punkt 1). known=false,
  // wenn Last oder PV fehlt/veraltet ist → der Aufrufer lehnt dann ab bzw. hält.
  function liveNetLoadHoldW(cfg, marginW) {
    const maxAgeMs = Number(cfg.victron?.telemetryMaxAgeMs ?? 90000);
    const loadRaw = state.victron.selfConsumptionW;
    const pvRaw = state.victron.pvTotalW ?? state.victron.pvPowerW;
    // Punkt 4: Last 0 bei nennenswertem Netzbezug ist unplausibel (bezieht das Netz, gibt es Last) — das passiert
    // kurz, während der Master-Akku umschaltet oder ein Slave-Wert fehlt. Dann die Last als UNBEKANNT behandeln
    // (nicht auf 0 deckeln), damit das Netzlade-Tor den Sollwert nicht fälschlich auf 0 zieht.
    const gridImportW = Math.max(0, Number(state.victron.gridImportW || 0));
    const loadImplausibleZero = Number(loadRaw) <= 0 && gridImportW > 100;
    const known = loadRaw != null && Number.isFinite(Number(loadRaw)) && !loadImplausibleZero
      && !victronFieldStale(state, 'selfConsumptionW', maxAgeMs)
      && !victronFieldStale(state, 'pvTotalW', maxAgeMs);
    const netLoadW = known ? Math.max(0, Number(loadRaw)) - Math.max(0, Number(pvRaw) || 0) : 0;
    const m = Math.max(0, Number(marginW) || 0);
    return {
      known,
      loadW: known ? Math.round(Number(loadRaw)) : null,
      pvW: known ? Math.round(Number(pvRaw) || 0) : null,
      netLoadW,
      holdW: known ? Math.max(0, Math.round(netLoadW - m)) : 0,
    };
  }

  function effectiveTargetValue(target) {
    const cfg = getCfg();
    const optimizerEnabled = cfg.optimizer?.enabled ?? false;
    const allowGridDischarge = cfg.optimizer?.allowGridDischarge ?? false;
    // Pro-Gating (Task #11): forecast_optimizer rules (EOS/optimizer dispatch) are
    // a Pro feature. Without an active licence they NEVER actuate — even stale rules
    // lingering in state.schedule.rules — so the box falls back to Stage 1/2 (SMA
    // rules, which are unaffected). Mirrors the runOptimization() production gate.
    // Defensive: a missing isProActive never gates (prod licensed → unaffected).
    const proGateClosed = isProGateClosed();
    const now = Date.now();
    const mod = localMinutesOfDay(new Date(now), cfg.schedule.timezone);

    const ruleMatches = (r) => {
      if (r.target !== target || !scheduleMatch(r, mod)) return false;

      // ── Optimizer rule enforcement (EEG-relevant) ───────────────────
      // Skip ALL optimizer rules when optimizer is disabled.
      // When optimizer IS enabled, enforce grid-permission flags:
      //   - Positive gridSetpointW (>0) = grid import (Netzladen) → EOS: dieselbe Freigabe wie beim Planen
      //     (isGridChargeLicensed), eingebauter Planer: allowGridCharge (planRuleGridChargeOk)
      //   - Negative gridSetpointW (<0) = grid export (Netzentladung) → needs allowGridDischarge
      // User rules and SMA (Börsenautomatik) are never blocked by these flags.
      // Defence-in-depth: the canonical EEG/§14a gate now lives in applyControlTarget
      // (Plan 08-06 Task 1) and catches ALL caller sources at write time. This filter
      // short-circuits optimizer rules earlier so they never reach the hardware-write path.
      if (r.source === 'forecast_optimizer') {
        if (!optimizerEnabled || proGateClosed) return false;
        // Nach einem Neustart wiederhergestellt: nur, solange der Plan dahinter nachweisbar noch gilt (plan-age.js).
        if (planRuleAgeState(r, eosPlanKeepMs(cfg), now) !== 'ok') return false;
        if (r.target === 'gridSetpointW') {
          const val = Number(r.value);
          // Punkt 1: positive Optimizer-Regeln bei Sungrow NICHT pauschal verwerfen — sie laufen durchs
          // Netzlade-Tor (applyControlTarget), das sie auf die Hauslast deckelt. Nur Victron verwirft weiter.
          if (!planRuleGridChargeOk(r, cfg)) return false;   // Netzladen blocked
          if (val < 0 && !allowGridDischarge) return false; // Netzentladung blocked
        }
      }

      return ruleSlotOpen(r, now);
    };
    // M15 (Feld 16.11.): Manuelle Regeln haben IMMER Vorrang vor der Automatik (EOS/forecast_optimizer und
    // Börsenautomatik), unabhängig von der Reihenfolge in state.schedule.rules. Nach einem EOS-Lauf stehen die
    // Plan-Regeln (opt-…) VOR den manuellen (server.js setzt forecast_optimizer zuerst: Zeilen 697/717) — das
    // alte .find() (erste passende Regel) ließ dann eine EOS-Regel (z. B. eos_grid_hold −40) eine laufende
    // manuelle Regel (Netz −2000 W) überstimmen. Fix: unter den passenden Regeln ZUERST eine manuelle wählen,
    // erst wenn keine passt eine automatische. Innerhalb einer Klasse bleibt die Array-Reihenfolge erhalten
    // (robuster als die Einfüge-Reihenfolge zu reparieren — gilt für JEDEN Einfügepfad).
    const isAutomaticRule = (r) => r.source === 'forecast_optimizer' || isSmallMarketAutomationRule(r);
    const matching = state.schedule.rules.filter(ruleMatches);
    const hit = matching.find((r) => !isAutomaticRule(r)) || matching.find(isAutomaticRule) || null;
    if (hit) {
      hit._wasActive = true;
      // A scheduled rule ENDS any manual override on this target — including a
      // persistent one. Operator semantics (Christin 2026-06-12): a persistent
      // override holds "longer than the 5-min TTL, until a time slot writes the
      // target again" — it must NOT resume after the rule's window (the old
      // T-0002 resume-after-rule behaviour is retired).
      const mo0 = state.schedule.manualOverride[target];
      if (mo0) {
        delete state.schedule.manualOverride[target];
        if (mo0.persistent === true) {
          pushLog('manual_override_ended_by_rule', {
            target,
            overrideValue: mo0.value,
            ruleId: hit.id || 'unnamed',
            ruleSource: hit.source || 'manual'
          });
        }
      }
      return { value: Number(hit.value), source: `rule:${hit.id || 'unnamed'}`, rule: hit };
    }

    const mo = state.schedule.manualOverride[target];
    if (mo) {
      // T-0002 persistent override: a `persistent` override never expires — it
      // holds X kW (e.g. a continuous feed-in setpoint) until explicitly cleared
      // via POST /api/control/write {clear:true}. A normal override still expires
      // after manualOverrideTtlMs.
      const ttlMs = cfg.schedule.manualOverrideTtlMs || 300000;
      if (mo.persistent === true || (now - mo.at) < ttlMs) {
        return {
          value: Number(mo.value),
          source: mo.persistent === true ? 'manual_override_persistent' : 'manual_override',
          rule: null
        };
      }
      delete state.schedule.manualOverride[target];
    }

    if (target === 'gridSetpointW' && state.schedule.config.defaultGridSetpointW != null) return { value: Number(state.schedule.config.defaultGridSetpointW), source: 'default', rule: null };
    if (target === 'chargeCurrentA' && state.schedule.config.defaultChargeCurrentA != null) return { value: Number(state.schedule.config.defaultChargeCurrentA), source: 'default', rule: null };
    if (target === 'feedExcessDcPv') return { value: Number(state.schedule.config.defaultFeedExcessDcPv ?? 1), source: 'default', rule: null };
    return { value: null, source: 'none', rule: null };
  }

  // ---------------------------------------------------------------------------
  // Public functions
  // ---------------------------------------------------------------------------

  // B-1112 (Fronius u. a. mode-Dialekt-Geräte): ein dvControl-Flag kann statt
  // eines einzelnen Registers eine SEQUENZ von controlWrite-Punkten schreiben
  // (z. B. Einspeisesperre = WMaxLimPct:=0 DANN WMaxLim_Ena:=1; Freigabe =
  // WMaxLim_Ena:=0). Die Schritte referenzieren Einträge in cfg.controlWrite —
  // Adresse/Encoding kommen dort ggf. aus dem SunSpec-Scan (polling.js).
  // Wirft bei nicht aufgelöstem/deaktiviertem Punkt → der Aufrufer behandelt
  // das wie einen fehlgeschlagenen Register-Write (T-0076-Retry-Semantik).
  // Step-Formen:
  //   { point, value }                      — festen Wert schreiben
  //   { point, value, saveBefore: true }    — vorher aktuellen Registerwert
  //     lesen und (nur beim ERSTEN Block, nie doppelt) für restore sichern.
  //     Deye-Fall: der Kunde fährt ggf. regulär Zero-Export — ein fixer
  //     Release-Wert würde seine Betriebsart zerstören.
  //   { point, restore: true, restoreDefault? } — den gesicherten Wert
  //     zurückschreiben (Sicherung liegt in dv_seq_saved.json und übersteht einen
  //     Neustart). Ohne Sicherung: Die automatische Freigabe nach dem Start
  //     schreibt NICHTS (keine eigene Sperre → Kundenwerte bleiben, Chrissi
  //     25.10.); restoreDefault gilt nur bei einer ausdrücklichen Freigabe per
  //     API/MQTT oder wenn sich eine Sicherung nicht kodieren lässt.
  // B-1112 restore-Speicher restart-fest (Christin 2026-07-19): Der saveBefore/
  // restore-Store lebte nur in-memory — ein Neustart WÄHREND einer aktiven
  // Sperre verlor die gesicherten Kundenwerte (Fronius-Feldtest: StorCtl_Mod=1
  // + InWRte aus Solar.web), die Freigabe schrieb dann nur die pauschalen
  // restoreDefaults. Jetzt: Laden beim Init, atomares Persistieren bei jeder
  // Mutation (tmp+rename wie control_state.json). Ohne ctx.dvSeqSavedPath
  // (alte Aufrufer/Tests) bleibt das Verhalten rein in-memory.
  if (ctx.dvSeqSavedPath && state.ctrl._dvSeqSaved === undefined) {
    try {
      const raw = JSON.parse(fs.readFileSync(ctx.dvSeqSavedPath, 'utf8'));
      if (raw && typeof raw === 'object' && !Array.isArray(raw)) state.ctrl._dvSeqSaved = raw;
    } catch { /* keine/korrupte Datei → leerer Store (Erstlauf) */ }
  }

  // true = gespeichert (oder ohne Pfad rein in-memory), false = Schreiben scheiterte.
  function persistDvSeqSaved() {
    if (!ctx.dvSeqSavedPath) return true;
    try {
      atomicWriteControlState(ctx.dvSeqSavedPath, state.ctrl._dvSeqSaved ?? {});
      state.ctrl._dvSeqSavedPending = false;
      return true;
    } catch (e) {
      // Merken und bei jedem weiteren Sequenz-Aufruf nachholen (Gegenprüfung
      // c942db52): sonst bliebe eine Sicherung ohne Sperr-Pflicht nur im Speicher.
      // Nur beim Wechsel auf „offen“ und danach höchstens stündlich protokollieren —
      // sonst flutet der Nachholversuch jedes Takts das Log (Gegenprüfung 3659bf4a).
      const nowMs = Date.now();
      if (!state.ctrl._dvSeqSavedPending || nowMs - (state.ctrl._dvSeqSavedErrLogAt || 0) >= 3600_000) {
        pushLog('dv_seq_saved_persist_error', { error: e?.message || String(e) });
        state.ctrl._dvSeqSavedErrLogAt = nowMs;
      }
      state.ctrl._dvSeqSavedPending = true;
      return false;
    }
  }

  // --- M14b Schreibbudget für den dvControl-Einspeise-Sequenzpfad ------------
  // Eigener persistierter Tages-Zähler (dv_seq_writeday.json), getrennt vom
  // 13050-EMS-Budget (das über den Sungrow-EMS-Pfad läuft). Reset zur lokalen
  // Mitternacht (Datums-String wie writeDayBucket in services/inverter/sungrow.js).
  // Gezählt wird eine SCHREIBENDE Sequenz (ein Abregel-Wechsel). Bei Erschöpfung:
  // Zustand halten, nicht weiter schreiben, melden (Log + WR-Kachel).
  if (ctx.dvSeqWritedayPath && state.ctrl._dvSeqWriteDay === undefined) {
    try {
      const raw = JSON.parse(fs.readFileSync(ctx.dvSeqWritedayPath, 'utf8'));
      if (raw && typeof raw === 'object' && !Array.isArray(raw)) state.ctrl._dvSeqWriteDay = raw;
    } catch { /* keine/korrupte Datei → leerer Zähler (Erstlauf) */ }
  }
  function dvSeqWriteDayBucket() {
    const key = new Date().toDateString(); // lokaler Tag → Reset um Mitternacht
    const cur = state.ctrl._dvSeqWriteDay;
    if (!cur || cur.key !== key) state.ctrl._dvSeqWriteDay = { key, count: 0 };
    return state.ctrl._dvSeqWriteDay;
  }
  function dvSeqBudgetLeft() {
    return DV_SEQ_WRITES_PER_DAY - (dvSeqWriteDayBucket().count || 0);
  }
  function dvSeqBudgetExhausted() {
    return dvSeqBudgetLeft() <= 0;
  }
  // Status für die WR-Kachel/Statusendpunkt (neben „Writes heute").
  function publishDvSeqBudget() {
    const b = dvSeqWriteDayBucket();
    state.ctrl.dvSeqBudget = { day: b.key, count: b.count || 0, left: dvSeqBudgetLeft(), max: DV_SEQ_WRITES_PER_DAY };
  }
  function dvSeqBudgetCount() {
    const b = dvSeqWriteDayBucket();
    b.count = (b.count || 0) + 1;
    publishDvSeqBudget();
    if (ctx.dvSeqWritedayPath) {
      try { atomicWriteControlState(ctx.dvSeqWritedayPath, state.ctrl._dvSeqWriteDay); }
      catch (e) { pushLog('dv_seq_writeday_persist_error', { error: e?.message || String(e) }, 'warn'); }
    }
  }
  // Einmal beim Init den Status spiegeln (auch wenn heute noch nichts geschrieben wurde).
  publishDvSeqBudget();

  // Gesicherten Wert für den restore kodieren. Rückgabe { value, encoded };
  // encoded null = nichts Schreibbares (Sicherung kaputt, kein restoreDefault).
  function resolveRestoreValue(step, pconf, savedValue) {
    try {
      return { value: savedValue, encoded: toRawForWrite(savedValue, pconf) };
    } catch (e) {
      // Altbestand: bis 25.10. sicherte saveBefore `regs[0] * scale + offset`
      // vorzeichenlos und ohne Sentinels. Ergibt die Umkehrung einen 16-bit-
      // Rohwert, ihn so dekodieren wie der Lesepfad.
      const scale = Number(pconf.scale ?? 1);
      const offset = Number(pconf.offset ?? 0);
      const legacyRaw = (Number(savedValue) - offset) / scale;
      const rounded = Math.round(legacyRaw);
      if (normWriteType(pconf) === 'int16' && Number.isFinite(legacyRaw)
          && Math.abs(legacyRaw - rounded) < 1e-6 && rounded >= 0x8000 && rounded <= 0xffff) {
        try {
          const value = fromRawForSave([rounded], pconf);
          const encoded = toRawForWrite(value, pconf);
          pushLog('dv_seq_restore_legacy_decoded', { point: step.point, saved: savedValue, value, raw: encoded.raw });
          return { value, encoded };
        } catch { /* weiter zum restoreDefault */ }
      }
      const fallback = step.restoreDefault;
      let encoded = null;
      if (fallback != null) {
        try { encoded = toRawForWrite(fallback, pconf); } catch { encoded = null; }
      }
      pushLog('dv_seq_restore_invalid', {
        point: step.point, saved: savedValue, error: e?.message || String(e),
        fallback: encoded ? fallback : null
      }, 'warn');
      return { value: fallback, encoded };
    }
  }

  // Schritt mit optional: true (Sungrow 13088, erst ab Protokoll V1.1.7): kennt
  // das Gerät das Register nicht (Exception 1/2 bzw. ein notAvailableRaw-Wert
  // beim Sichern), wird der Schritt in diesem Lauf übersprungen statt die ganze
  // Sequenz zu kippen.
  const isMissingRegisterError = (e) => /^modbus exception (1|2)\b/.test(String(e?.message));
  // Eine Modbus-Ausnahme heißt: das Gerät hat geantwortet, nur mit einem
  // Fehlercode (Funktionscode | 0x80). Davon abgegrenzt sind Timeout und
  // Verbindungsfehler (anderer Meldungstext) — dort ist der Gerätezustand
  // unbekannt. M14 (Feldtest 6a4e10d3, SH10RT-20): ein restore-Write wird vom
  // Gerät angenommen bzw. vom Gerät selbst wiederhergestellt, trotzdem meldet es
  // „modbus exception 4“ — deshalb danach zurücklesen statt ewig wiederholen.
  const isModbusException = (e) => /^modbus exception \d+/.test(String(e?.message));
  const notAvailableWords = (regs, pconf) => {
    const na = Array.isArray(pconf?.notAvailableRaw) ? pconf.notAvailableRaw.map(Number) : [];
    return na.length > 0 && Array.isArray(regs) && regs.length > 0 && na.includes(Number(regs[0]) & 0xffff);
  };

  // verify: true am Steuerpunkt — nach dem Write dasselbe Register zurücklesen
  // (FC 3) und Wort für Wort vergleichen. Abweichung = Fehler der Sequenz
  // (T-0076: Cache bleibt, nächster Takt schreibt erneut).
  async function verifySequenceWrite(point, pconf, words) {
    const read = () => transport.mbRequest(seqReadReq(pconf, words.length));
    let regs;
    try {
      regs = await read();
    } catch (e) {
      // #820 (Codex-Review, am SH10RT belegt 16.11.): Die RÜCKLESUNG mancher Register
      // (z. B. 13088 Einspeisequote, während 0 gesetzt ist) wirft zeitweise eine
      // Modbus-Ausnahme (exception 4), OBWOHL der Write angenommen wurde. Bricht die
      // Verifikation hier ab, bleiben die restlichen Sperr-Schritte (13074/13087)
      // ungeschrieben und die Anlage unbegrenzt. Deshalb: bei einer Modbus-Ausnahme EINMAL
      // wiederholen; bleibt es dabei, die Verifikation als UNBESTÄTIGT werten (leise melden,
      // NICHT abbrechen) — die Wirkung bestätigen die übrigen Register der Sequenz. Nur eine
      // echte Ausnahme (Gerät hat geantwortet) wird toleriert; ein Timeout/Verbindungsfehler
      // bricht wie bisher ab (Gerätezustand unbekannt).
      if (!isModbusException(e)) throw e;
      try {
        regs = await read();
      } catch (e2) {
        if (!isModbusException(e2)) throw e2;
        pushLog('dv_seq_verify_inconclusive', { point, address: pconf.address, expected: words, error: e2.message }, 'warn');
        return;
      }
    }
    const ok = Array.isArray(regs) && words.every((w, i) => (Number(regs[i]) & 0xffff) === (Number(w) & 0xffff));
    if (!ok) {
      pushLog('dv_seq_readback_mismatch', { point, address: pconf.address, expected: words, actual: regs }, 'warn');
      const err = new Error(`Rücklesung ${point} weicht ab (Soll ${words.join(',')}, Ist ${Array.isArray(regs) ? regs.join(',') : regs})`);
      err.dvReadbackMismatch = true; // Gerät hat geantwortet und den Wert abgelehnt (dvLockRefusedHold)
      throw err;
    }
  }

  // Schreibtor (D.1 #2): jeder Sequenz-Write geht über submitInverter. `gate` bringt der Aufrufer mit — die
  // Lauf-Zulassung von SEINEM Eingang (hier gibt es keine eigene Not-Halt-Prüfung, die sitzt beim Aufrufer:
  // applyDvVictronControl bzw. der Begrenzer vor applyDvFeedInLimit), die Aktionsklasse der ganzen Folge und die Quelle.
  async function runDvControlSequence(steps, { ownOnly = false, requirePersist = false, budgeted = false, budgetHoldExempt = false, gate: seqGate } = {}) {
    const cfg = getCfg();
    if (!seqGate?.run) throw new Error('runDvControlSequence ohne Schreibtor-Lauf (Verdrahtungsfehler)');
    // C2 ohne Ausnahme, auch für die Rücknahme im Not-Halt: Sequenzschritte und die Einspeisegrenze 2706 schreiben einen
    // GESICHERTEN Wert (restoreBefore) mit der Kodierung des Profils — das ist gerade ungültig (R-T2.3; bei victron gälten
    // die Code-Vorgaben, Codex a5803519 P1). Nur feste Literale dürfen trotz C2 zurück (writeConfigUnsafeReason).
    const gate = deviceWriteGate(cfg);
    if (gate) throw new Error(gate);
    // M14b Schreibbudget (nur Einspeise-Sequenzpfad, budgeted=true): ist das
    // Tagesbudget erschöpft, den Zustand HALTEN — nicht weiter schreiben. Ein
    // eigener Fehler (dvBudgetHold) signalisiert dem Aufrufer die Haltung; er
    // meldet sie leise (Log/Kachel) statt als Schreibfehler. Der Zähler zählt nur
    // schreibende Sequenzen, Normalbetrieb erreicht die Grenze nie (nur Flattern).
    // M14b-Fix (16.11., Fable+Opus verifiziert): Der Hold gilt NUR für die
    // automatische Wieder-Freigabe. Eine Sperre (feedIn=false: §51/Negativpreis/
    // DV) und ein ausdrücklicher Befehl (explicit, manuelle API) werden NIE
    // gehalten (budgetHoldExempt) — genau wie der Backoff (:1098). Sonst speiste
    // die Anlage nach 20 Sequenzen trotz Negativpreis/DV weiter ein (Compliance-
    // Loch). Die gehaltene Richtung ist die sichere: bleibt abgeregelt. Schreiben
    // zählt weiter (auch Sperre/Befehl), nur der Hold selbst entfällt.
    if (budgeted && !budgetHoldExempt && dvSeqBudgetExhausted()) {
      const err = new Error('dv_seq_budget_exhausted');
      err.dvBudgetHold = true;
      throw err;
    }
    const saved = (state.ctrl._dvSeqSaved ??= {});
    if (state.ctrl._dvSeqSavedPending) persistDvSeqSaved();
    const skippedOptional = new Set();
    // Review e9b64f0d (P2): Erst alle zu sichernden Werte lesen und gemeinsam
    // persistieren, dann schreiben. Für Sperr-Sequenzen (requirePersist) gibt es
    // eine Sperre nur, wenn ihre Sicherung auf der Platte liegt — nur so erkennt
    // der Start nach einem Neustart die eigene Sperre und hebt sie wieder auf;
    // scheitert das Speichern, wird nichts geschrieben (nächster Takt, T-0076).
    // Andere Sequenzen (Einspeisegrenze 2706) schreiben trotzdem: dort würde aus
    // einer Teilgrenze sonst ein Totalstopp (Gegenprüfung 396b3d46).
    // Ein Lesefehler mittendrin hinterlässt keine halbe Sicherung im Speicher.
    const freshlySaved = [];
    try {
    for (const step of steps) {
      if (step.saveBefore !== true || saved[step.point] !== undefined) continue;
      const pconf = writeConfFor(step.point, cfg.controlWrite?.[step.point]);
      if (!pconf?.enabled) throw new Error(`sequence point not enabled: ${step.point}`);
      if (pconf.address == null) throw new Error(`sequence point unresolved (sunspec scan pending): ${step.point}`);
      const words = ['int32', 'uint32', 'float32'].includes(normWriteType(pconf)) ? 2 : 1;
      let regs;
      try {
        regs = await transport.mbRequest(seqReadReq(pconf, words));
      } catch (e) {
        // Register wirklich nicht vorhanden (Exception 1/2 = illegal function/
        // address, alte Firmware): sichern UND schreiben überspringen.
        if (step.optional === true && isMissingRegisterError(e)) { skippedOptional.add(step.point); continue; }
        throw e;
      }
      // M14/NEU1 (Sungrow 13088, Note 2): Ein optionaler Punkt, der zwar antwortet,
      // aber keinen gültigen Ist-Wert liefert (z. B. 0xFFFF, weil die Funktion
      // gerade AUS ist), wird NICHT gesichert (nichts Sinnvolles zum Zurückstellen)
      // — aber er wird NICHT vom Schreiben ausgenommen. Die Einspeisequote 13088
      // hat Vorrang vor dem Watt-Wert 13074; zum Sperren MUSS sie auf 0, auch wenn
      // sie vor dem Aktivieren der Begrenzung „nicht verfügbar" las. Nur ein echt
      // fehlendes Register (Exception 1/2 oben) wird vom Schreiben ausgenommen.
      if (step.optional === true && notAvailableWords(regs, pconf)) continue;
      // Rohwert mit Vorzeichen/Sentinels in den Engineering-Wert, damit der
      // restore-Write denselben toRawForWrite-Weg exakt zurück nimmt.
      saved[step.point] = fromRawForSave(regs, pconf);
      freshlySaved.push(step.point);
    }
    } catch (e) {
      for (const point of freshlySaved) delete saved[point];
      throw e;
    }
    if (freshlySaved.length && !persistDvSeqSaved() && requirePersist) {
      for (const point of freshlySaved) delete saved[point];
      throw new Error('dv_seq_saved konnte nicht gespeichert werden — Sperre nicht geschrieben');
    }
    // Codex 56e41b93 (P1): wie viele Schritte schon am Gerät stehen. Bricht die
    // Sequenz danach ab (Zeitüberschreitung, im Not-Halt verworfener Write),
    // trägt der Fehler diese Zahl — applyDvVictronControl wertet eine so
    // angefangene Sperre als eigene Teil-Sperre (sonst nie zurückgestellt).
    let stepsWritten = 0;
    try {
    for (const step of steps) {
      if (skippedOptional.has(step.point)) continue;
      const pconf = writeConfFor(step.point, cfg.controlWrite?.[step.point]);
      if (!pconf?.enabled) throw new Error(`sequence point not enabled: ${step.point}`);
      if (pconf.address == null) throw new Error(`sequence point unresolved (sunspec scan pending): ${step.point}`);
      let value = step.value;
      let encoded;
      if (step.restore === true) {
        // ownOnly (Freigabe nach dem Start): nur gesicherte Punkte, kein Default.
        value = ownOnly ? saved[step.point] : (saved[step.point] ?? step.restoreDefault);
        if (value == null) continue; // nie geblockt und kein Default → no-op
        if (saved[step.point] != null) {
          // Review Regelung 25.10.: eine Sicherung, die sich nicht kodieren lässt,
          // darf die Freigabe nicht für immer blockieren (vorher warf jeder Takt,
          // die Sperre blieb stehen). Erst als Altbestand umdeuten (bis zum Fix
          // vorzeichenlos gesichert: raw·scale+offset), sonst restoreDefault.
          const restored = resolveRestoreValue(step, pconf, saved[step.point]);
          if (restored.encoded == null) {
            delete saved[step.point];
            persistDvSeqSaved();
            continue;
          }
          value = restored.value;
          encoded = restored.encoded;
        }
      }
      encoded ??= toRawForWrite(value, pconf);
      const words = Array.isArray(encoded.words) && encoded.words.length ? encoded.words : [encoded.raw];
      const fc = Number(pconf.fc || (words.length > 1 ? 16 : 6));
      try {
        const multiple = fc === 16 || words.length > 1;
        await submitInverter(seqGate.run, cfg, {
          point: step.point, value, source: seqGate.source,
          kind: step.restore === true ? 'restore' : 'sequenceStep', action: seqGate.action,
          fn: multiple ? 'mbWriteMultiple' : 'mbWriteSingle',
          args: [multiple
            ? { host: pconf.host, port: pconf.port, unitId: pconf.unitId, address: pconf.address, values: words, timeoutMs: pconf.timeoutMs }
            : { host: pconf.host, port: pconf.port, unitId: pconf.unitId, address: pconf.address, value: words[0], timeoutMs: pconf.timeoutMs }],
        });
      } catch (e) {
        // NEU1: Ein optionaler Schritt, dessen Register wirklich fehlt (alte
        // Firmware → Exception 1/2 erst beim Schreiben), darf die Sequenz nicht
        // kippen — überspringen (Sichern hat ihn evtl. nicht erfasst, weil die
        // Funktion vorher aus war und 0xFFFF las).
        if (step.optional === true && isMissingRegisterError(e)) {
          pushLog('dv_seq_optional_write_skipped', { point: step.point, address: pconf.address, error: e.message });
          continue;
        }
        // M14 (Feldtest 6a4e10d3, SH10RT-20): Ein restore-Write (Freigabe) kann
        // mit einer Modbus-Ausnahme scheitern, OBWOHL der Zielwert schon am Gerät
        // steht — das Gerät nimmt den Wert an bzw. stellt ihn selbst wieder her,
        // meldet aber trotzdem Exception 4. Ohne Behandlung bliebe die Sicherung
        // stehen und die Freigabe wiederholte sich endlos alle 15 s. Deshalb den
        // Punkt zurücklesen (FC 3, derselbe RAW-Wort-Vergleich wie
        // verifySequenceWrite) und, wenn der Zielwert schon steht, den Schritt als
        // ERLEDIGT werten: Sicherung löschen, keine Ausnahme weiterwerfen.
        // Eng begrenzt: NUR restore-Schritte und NUR eine echte Modbus-Ausnahme
        // (das Gerät hat geantwortet). Bei Timeout/Verbindungsfehler ist der
        // Gerätezustand unbekannt → unverändert weiterwerfen (nächster Takt).
        if (step.restore === true && isModbusException(e)) {
          let regs = null;
          try {
            regs = await transport.mbRequest(seqReadReq(pconf, words.length));
          } catch { regs = null; }
          const alreadySet = Array.isArray(regs)
            && words.every((w, i) => (Number(regs[i]) & 0xffff) === (Number(w) & 0xffff));
          if (alreadySet) {
            pushLog('dv_seq_restore_already_set', {
              point: step.point, address: pconf.address, value: words, error: e.message
            }, 'warn');
            if (saved[step.point] !== undefined) {
              delete saved[step.point];
              persistDvSeqSaved();
            }
            continue; // Schritt erledigt: kein verify, kein stepsWritten, kein Throw
          }
        }
        // Echter Fehler (Zielwert steht NICHT am Gerät, oder keine Modbus-Ausnahme):
        // Punkt/Register/Wert an den Fehler hängen, damit das Log sie nennen kann.
        if (e && typeof e === 'object') {
          e.dvPoint = step.point;
          e.dvAddress = pconf.address;
          e.dvValue = words.length > 1 ? words : words[0];
        }
        throw e;
      }
      stepsWritten += 1;
      if (pconf.verify === true) await verifySequenceWrite(step.point, pconf, words);
      if (step.restore === true && saved[step.point] !== undefined) {
        delete saved[step.point];
        persistDvSeqSaved();
      }
    }
    } catch (e) {
      if (stepsWritten > 0 && e && typeof e === 'object') e.dvStepsWritten = stepsWritten;
      // M14b: auch eine mittendrin abgebrochene Sequenz hat Register verbraucht →
      // als eine Sequenz zählen, sonst zählte ein teilweises Flattern nicht.
      if (budgeted && stepsWritten > 0) dvSeqBudgetCount();
      throw e;
    }
    // M14b: eine erfolgreich schreibende Einspeise-Sequenz zählt eine Sequenz
    // gegen das Tagesbudget (ein No-op ohne Schreibschritt zählt nicht).
    if (budgeted && stepsWritten > 0) dvSeqBudgetCount();
  }

  // LUOX-Teilvorgabe des Direktvermarkters: Einspeisegrenze in W über den
  // Steuerpunkt dvFeedInLimitW (Victron 2706 MaxFeedInPower). Der Wert vor der
  // ersten Begrenzung wird gesichert (persistiert) und bei limitW = null
  // zurückgeschrieben — eine vom Installateur gesetzte Grenze bleibt erhalten.
  // Schreibtor (D.1 #4): der Pfad hat keine eigene Not-Halt-Prüfung — die sitzt im Begrenzer davor
  // (feed-in-limit-arbiter.js: set/reapply nur für eine weiterlaufende Klasse, emergencyStop() die eine Rücknahme;
  // dessen Write läuft auf der Kette des Begrenzers, also womöglich erst nach dem Eintritt). So bleibt es: die
  // Lauf-Zulassung nennt den Begrenzer als Regel (inHalt), auch ein Lauf im Not-Halt schreibt.
  // Aktionsklasse (A.5): jede Grenze ist eine Schutz-Begrenzung (DV-Teilvorgabe, EEBUS LPP, feste Grenze — auch die,
  // die beim Not-Halt-Eintritt stehen bleibt); die Rückstellung auf den Wert vor DVhub ist im Durchgang des
  // Not-Halts (setEmergencyStop → Begrenzer.emergencyStop, _notHaltNeutralizing) die Rücknahme, sonst autoRestore.
  async function applyDvFeedInLimit(limitW) {
    const steps = limitW == null
      ? [{ point: 'dvFeedInLimitW', restore: true }]
      : [{ point: 'dvFeedInLimitW', value: Math.max(0, Math.round(Number(limitW))), saveBefore: true }];
    const haltPass = state.ctrl.discretionaryWritesPaused === true && state.ctrl._notHaltNeutralizing === true;
    const run = admitInverterRun('event', 'feed_in_limit_arbiter');
    await runDvControlSequence(steps, {
      gate: {
        run,
        action: limitW != null ? 'protectiveLimit' : (haltPass ? 'haltNeutralize' : 'autoRestore'),
        source: 'feed_in_limit',
      },
    });
    pushLog('dv_feedin_limit_write', { limitW: limitW == null ? 'restore' : limitW });
  }

  // Sequenz eines dvControl-Flags ausführen. Rückgabe true = bewusst nichts
  // geschrieben. Beim ersten Freigabe-Aufruf nach dem Start (bootRelease) gilt
  // (Entscheidung Chrissi 25.10.): DVhub hebt nur eine Sperre auf, die es SELBST
  // gesetzt hat. Beweis nach einem Neustart ist allein die persistierte
  // Sicherung dv_seq_saved.json — saveBefore legt sie beim Sperren an, die
  // Freigabe verbraucht sie (_lastDvFeedIn wird nicht persistiert,
  // control_state.json trägt nur den Not-Halt). Ohne Sicherung für einen
  // restore-Schritt: nichts schreiben (vorher: restoreDefault — Deye
  // Work-Mode 0 über Kunden-Modus 1, Fronius StorCtl_Mod 0 / OutWRte +100 über
  // die Solar.web-Werte). Mit Sicherung: genau die gesicherten Punkte
  // zurückschreiben; restore-Schritte ohne Sicherung (Absturz mitten in der
  // Sperre) bekommen keinen Default.
  async function runFlagSequence(flag, steps, bootRelease, budgetHoldExempt = false, gate = undefined) {
    // M14b: nur der Einspeise-Sperrpfad (feedExcessDcPv → 13074/13087/13088/31222)
    // zählt gegen das dvControl-Tagesbudget; die AC-Variante (dontFeedExcessAcPv)
    // und die LUOX-Teilgrenze (2706, applyDvFeedInLimit) bleiben außen vor.
    // budgetHoldExempt (vom Aufrufer): eine Sperre oder ein ausdrücklicher Befehl
    // wird vom Hold ausgenommen (siehe runDvControlSequence), schreibt aber mit.
    // gate: Schreibtor-Lauf von applyDvVictronControl (Zulassung, Aktionsklasse, Quelle).
    const budgeted = flag === 'feedExcessDcPv';
    if (!bootRelease) {
      await runDvControlSequence(steps, { requirePersist: true, budgeted, budgetHoldExempt, gate });
      return false;
    }
    const saved = state.ctrl._dvSeqSaved || {};
    const own = steps.some((st) => st?.restore === true && saved[st.point] != null);
    if (!own) {
      pushLog('dv_release_skipped_no_own_block', { flag, points: steps.map((st) => st?.point) });
      return true;
    }
    await runDvControlSequence(steps, { ownOnly: true, budgeted, budgetHoldExempt, gate });
    return false;
  }

  // --- Not-Halt am PV-Sperr-Pfad („als ob aus“, policy.js) -------------------
  // Je Not-Halt (pausedAt): releaseTried = die eine Freigabe einer eigenen
  // Sperre ist verbraucht; mandatoryBlock = im Not-Halt hat eine weiterlaufende
  // Pflicht-Abregelung gesperrt — deren Ende gibt die PV wieder frei (wie bisher).
  function notHaltDvState() {
    const at = Number(state.ctrl.pausedAt) || 0;
    if (!state.ctrl._notHaltDv || state.ctrl._notHaltDv.at !== at) {
      state.ctrl._notHaltDv = { at, releaseTried: false, mandatoryBlock: false, blockedLogged: false };
    }
    return state.ctrl._notHaltDv;
  }

  // Steht gerade eine Sperre, die DVhub selbst geschrieben hat? Nach einem
  // Neustart (Cache leer) beweist das nur die Sicherung einer Sperr-Sequenz;
  // Direkt-Register (Victron 2707/2708) ohne Beweis: im Zweifel nichts senden.
  function dvOwnBlockStanding() {
    if (state.ctrl._lastDvFeedIn === false || state.ctrl._dvPartialBlock === true) return true;
    if (state.ctrl._lastDvFeedIn !== undefined) return false;
    return Object.keys(state.ctrl._dvSeqSaved || {}).some((k) => k !== 'dvFeedInLimitW' && !k.startsWith('zfi:'));
  }

  /**
   * Not-Halt: was der PV-Sperr-Pfad in diesem Takt schreibt.
   * Eine Pflicht-Abregelung, deren Klasse im Not-Halt weiterläuft (policy.js;
   * seit 10.11.2026 keine), sperrt wie bisher; sonst wird eine eigene Sperre
   * genau EINMAL freigegeben — scheitert das, kein zweiter Versuch.
   * @returns {{write: boolean, feedIn?: boolean, source: string}}
   */
  function notHaltDvDecision(priceNegative) {
    const nh = notHaltDvState();
    const reasons = [
      state.ctrl.forcedOff && 'dv_forced_off',
      state.ctrl.eebusProductionBlock === true && 'paragraph14a_production_block',
      priceNegative && 'negative_price_protection',
    ].filter(Boolean);
    const continuing = reasons.find((r) => notHaltAllowsDvReason(r));
    if (continuing) return { write: true, feedIn: false, source: continuing };
    // Christin 10.11.2026 („Not-Halt heißt auch die Punkte von §51 usw.“): eine
    // von DVhub gesetzte Abregelung — auch § 51/DV/Steuerbox — einmal aufheben.
    if (!dvOwnBlockStanding()) return { write: false, source: 'emergency_stop_idle' };
    if (nh.mandatoryBlock) return { write: true, feedIn: true, source: 'emergency_stop_release' };
    if (nh.releaseTried) return { write: false, source: 'emergency_stop_release_used' };
    nh.releaseTried = true;
    return { write: true, feedIn: true, source: 'emergency_stop_release' };
  }

  // M14 (Teil 2): Scheitert eine FREIGABE echt (Zielwert steht NICHT am Gerät),
  // nicht endlos alle 15 s hämmern. Nach DV_RELEASE_BACKOFF_AFTER Fehlschlägen in
  // Folge nur noch alle DV_RELEASE_BACKOFF_MS versuchen. Gilt NUR für die Freigabe
  // (feedIn=true): eine Sperre (Negativpreis-Schutz, §51) muss bei echtem Fehler
  // scharf weiter versuchen und wird NIE gedrosselt. Ein ausdrücklicher Befehl
  // (explicit, z. B. manuelle API-Freigabe) umgeht den Backoff ebenfalls.
  // Werte gemeinsam mit der manuellen Sungrow-Freigabe (services/release-backoff.js, Option A 19.11.2026).
  const DV_RELEASE_BACKOFF_AFTER = RELEASE_BACKOFF_AFTER;
  const DV_RELEASE_BACKOFF_MS = RELEASE_BACKOFF_MS;
  // Gegenprüfung cb4ae2fc P2 (04.12.2026): lehnt das Gerät einen SPERRWERT ab (Rücklesung weicht ab — das Gerät hat
  // geantwortet, der Wert steht trotzdem nicht), hilft das Wiederholen alle 15 s nicht, kostet aber jedes Mal einen
  // Flash-/EEPROM-Write. Nach DV_LOCK_REFUSED_AFTER solchen Absagen in Folge nur noch alle DV_LOCK_REFUSED_MS neu
  // versuchen. Ein Verbindungsfehler/Timeout bleibt scharf (Regel oben: eine Sperre wird bei echtem Fehler nie
  // gedrosselt) — nur die Absage des Geräts wird gedrosselt. Gilt nur für Sequenz-Sperren (Herstellerprofile).
  const DV_LOCK_REFUSED_AFTER = 3;
  const DV_LOCK_REFUSED_MS = 10 * 60_000;
  function dvLockRefusedState(flag) {
    const m = (state.ctrl._dvLockRefused ??= {});
    return (m[flag] ??= { fails: 0, nextAt: 0, lastError: null });
  }
  function dvLockRefusedHold(flag) {
    const r = dvLockRefusedState(flag);
    if (r.fails < DV_LOCK_REFUSED_AFTER) return null;
    const since = monoStampAge(r, 'nextAt');
    const inHold = since != null ? since < DV_LOCK_REFUSED_MS : Date.now() < r.nextAt;
    return inHold ? { ok: false, error: r.lastError, refusedHold: true, retryAt: r.nextAt, fails: r.fails } : null;
  }
  function dvLockRefusedNote(flag, feedIn, e) {
    const r = dvLockRefusedState(flag);
    if (feedIn !== false) return;
    if (e?.dvReadbackMismatch !== true) { r.fails = 0; r.nextAt = 0; r.lastError = null; return; }
    r.fails += 1;
    r.lastError = e.message;
    if (r.fails >= DV_LOCK_REFUSED_AFTER) {
      r.nextAt = Date.now() + DV_LOCK_REFUSED_MS;
      stampMono(r, 'nextAt');
      if (r.fails === DV_LOCK_REFUSED_AFTER) {
        pushLog('dv_lock_refused_hold', {
          register: flag, fails: r.fails, error: e.message,
          text: `DVhub: Das Gerät lehnt die Abregelung ${r.fails}× ab (${e.message}) — neuer Versuch alle ${DV_LOCK_REFUSED_MS / 60000} min statt alle paar Sekunden, um den Gerätespeicher zu schonen. Bitte Profil und Gerät prüfen.`,
        }, 'error');
      }
    }
  }
  function dvLockRefusedClear(flag) {
    const m = state.ctrl._dvLockRefused;
    if (m?.[flag]) { m[flag].fails = 0; m[flag].nextAt = 0; m[flag].lastError = null; }
  }

  function dvReleaseBackoffState(flag) {
    const m = (state.ctrl._dvReleaseBackoff ??= {});
    return (m[flag] ??= { fails: 0, nextAt: 0, lastError: null });
  }

  // A10 (Christin 16.11.2026): aktive PFLICHT-Sperre der Einspeisung — dieselben Klassen, die der Eval-Pfad als
  // mandatory feedIn=false fährt (§51 negative Preise, DV-forcedOff, §14a-Produktionssperre). Steht eine, darf eine
  // Handvorgabe sie nicht aufheben. null = keine Pflicht-Sperre aktiv.
  function feedInMandatoryBlockReason() {
    if (state.ctrl.forcedOff) return 'dv_forced_off';
    if (state.ctrl.eebusProductionBlock === true) return 'paragraph14a_production_block';
    if (state.ctrl.negativePriceActive === true) return 'negative_price_protection';
    return null;
  }

  // FIX 1 (A11, Christin 17.11.2026): EIN gemeinsames „unverändert"-Prädikat für
  // BEIDE feedExcessDcPv-Skip-Stellen — den Chokepoint-Frühskip (applyControlTarget)
  // UND applyDvVictronControl. Der feedIn-Zustand gilt als unverändert (Write-Skip),
  // AUSSER es steht eine Teil-Sperre (_dvPartialBlock) und wir wollen freigeben
  // (feedIn=true) — dann MUSS der Write durch, sonst bleibt 2707 sperrend. Vorher
  // kannte nur applyDvVictronControl die Teil-Block-Ausnahme; der Chokepoint-Skip
  // nicht → eine Handfreigabe nach einer teilweise gescheiterten Sperre gab
  // fälschlich „unchanged" zurück und ließ die PV abgeregelt. Eine Definition,
  // damit die beiden Stellen nie wieder auseinanderdriften.
  function dvFeedInUnchanged(feedIn) {
    return state.ctrl._lastDvFeedIn === feedIn
      && !(feedIn === true && state.ctrl._dvPartialBlock === true);
  }

  async function applyDvVictronControl(feedIn, { explicit = false, reason = null } = {}) {
    const cfg = getCfg();
    const dc = cfg.dvControl;
    if (!dc) return;
    // C2: ungültige Konfiguration → kein Abregel-/Freigabe-Write (eigener Schreibweg, umgeht deviceWriteGate) — außer
    // der einen Freigabe einer eigenen Sperre im Not-Halt (haltNeutralize) bei ungültigem Herstellerprofil.
    const c2HaltRelease = feedIn === true && reason === 'emergency_stop_release';
    if (writeConfigUnsafeReason(cfg, reason, { haltRelease: c2HaltRelease })) return;
    // Not-Halt: nur die eine Freigabe (notHaltDvDecision) und Sperren einer
    // weiterlaufenden Pflicht-Klasse; alles andere schreibt nichts.
    if (state.ctrl.discretionaryWritesPaused) {
      const allowed = (feedIn === true && reason === 'emergency_stop_release')
        || (feedIn === false && notHaltAllowsDvReason(reason));
      if (!allowed) {
        const nh = notHaltDvState();
        if (!nh.blockedLogged) {
          nh.blockedLogged = true;
          pushLog('dv_write_blocked_nothalt', { feedIn, reason: reason || null }, 'warn');
        }
        return;
      }
    }
    // #10 (FrodoVDR): Ist die aktive Steuerung deaktiviert, darf DVhub NIE sperren —
    // muss aber eine früher gesetzte EIGENE Sperre aufheben können. Steuer-Register
    // sind persistent (Victron CGwacs reg 2707/2708 überleben DVhub-Aus), sonst
    // bleibt die PV abgeregelt, obwohl DVhub „aus" ist. Deshalb bei enabled=false
    // NUR die Freigabe (feedIn=true) zulassen, alles andere abweisen.
    if (!dc.enabled && feedIn !== true) return;

    // Only write when feedIn state actually changes (first call: _lastDvFeedIn is undefined → always writes once)
    // Eine Teil-Sperre (state.ctrl._dvPartialBlock) wird trotz gleichem Cache freigegeben.
    if (dvFeedInUnchanged(feedIn)) return;

    // Schreibtor (D.1 #3 und die Sequenzen #2): Lauf-Zulassung direkt nach der Not-Halt-Prüfung oben — beide Flaggen
    // samt ihren Sequenzen sind EIN Lauf (heute: keine Prüfung je Write). Im Not-Halt hat die Prüfung oben nur die eine
    // Freigabe (emergency_stop_release) oder eine weiterlaufende Pflicht-Klasse zugelassen; der Grund ist die Regel.
    // Aktionsklasse (A.5): Freigabe im Not-Halt = der Durchgang (haltNeutralize), ausdrücklicher Befehl = command,
    // sonst die bequeme Wiederfreigabe (autoRestore); Sperre aus einer Pflichtquelle = protectiveLimit, sonst command.
    const dvPaused = state.ctrl.discretionaryWritesPaused === true;
    const dvGate = {
      run: admitInverterRun('eval', dvPaused ? reason : null),
      action: feedIn === true
        ? (dvPaused && reason === 'emergency_stop_release' ? 'haltNeutralize' : (explicit ? 'command' : 'autoRestore'))
        : (DV_PROTECTIVE_REASONS.has(String(reason)) ? 'protectiveLimit' : 'command'),
      source: reason || 'dv_control',
    };
    // Victron-Direktregister 2707/2708 bzw. MQTT-Brücke (D.1 #3): derselbe Aufruf wie bisher, über das Tor.
    const submitDvFlag = (point, val, fn, args) => submitInverter(dvGate.run, cfg, {
      point, value: val, source: dvGate.source, kind: dvGate.action === 'haltNeutralize' ? 'neutralize' : 'write',
      action: dvGate.action, fn, args,
    });

    const results = {};
    // Erster Aufruf nach dem Start (Change-Cache leer) mit Freigabe: eine
    // Sequenz-Freigabe darf nur eine EIGENE Sperre aufheben (Entscheidung
    // Chrissi 25.10.) — siehe runFlagSequence. Ein ausdrücklicher Befehl
    // (applyControlTarget, z. B. „Einspeisung freigeben“ über die API) ist
    // keine Start-Automatik und schreibt die Freigabe wie bisher.
    const bootRelease = !explicit && feedIn === true && state.ctrl._lastDvFeedIn === undefined;
    // T-0076 (P0-2): advance the change-detection cache ONLY after the hardware
    // write actually succeeds. The old code set _lastDvFeedIn BEFORE the await,
    // so a failed write was cached as if applied and the next cycle short-circuited
    // → the write was never retried. Worst case: a failed "block feed-in" (feedIn
    // = false) on a negative price kept the DC/AC PV exporting against the price.
    // Now any write failure leaves the cache at its previous value so the next
    // call re-attempts. Partial success also re-attempts (idempotent re-write).
    let allOk = true;
    // FIX 2: welche der beiden Flaggen ein DIREKTER Register-Write war (kein
    // Sequenz-Dialekt, kein MQTT) — nur für die gehören Rücklese-Verify geplant.
    let feedDcDirectVal = null;
    let dontFeedAcDirectVal = null;

    // Feed excess DC-coupled PV into grid: 1 = feed, 0 = block
    if (dc.feedExcessDcPv?.enabled) {
      const val = feedIn ? 1 : 0;
      const bk = dvReleaseBackoffState('feedExcessDcPv');
      const nowMs = Date.now();
      // Backoff-Fenster: nur für eine echt gescheiterte Freigabe, nur im
      // Automatik-Pfad (nicht explicit). Still halten, später erneut versuchen.
      // A26: Wartezeit monoton — die Marke an nextAt trägt die Laufzeit des Fehlschlags (unsichtbar), gewartet wird
      // DV_RELEASE_BACKOFF_MS ab dort (Grenze wie bisher: ab genau der Frist wieder offen). nextAt bleibt Systemzeit
      // (retryAt in der Anzeige); ohne Marke (nach Neustart) Wanduhr wie bisher.
      const sinceFailMs = monoStampAge(bk, 'nextAt');
      const inBackoff = sinceFailMs != null ? sinceFailMs < DV_RELEASE_BACKOFF_MS : nowMs < bk.nextAt;
      const refusedHold = feedIn === false && Array.isArray(dc.feedExcessDcPv.sequence?.[String(val)])
        ? dvLockRefusedHold('feedExcessDcPv') : null;
      if (feedIn === true && !explicit && bk.fails >= DV_RELEASE_BACKOFF_AFTER && inBackoff) {
        results.feedExcessDcPv = { ok: false, error: bk.lastError, backoff: true, retryAt: bk.nextAt, fails: bk.fails };
        allOk = false;
      } else if (refusedHold) {
        results.feedExcessDcPv = refusedHold;
        allOk = false;
      } else {
      try {
        let skipped = false;
        if (Array.isArray(dc.feedExcessDcPv.sequence?.[String(val)])) {
          // M14b-Fix: Sperre (feedIn=false) oder ausdrücklicher Befehl (explicit)
          // nie vom Tagesbudget halten lassen — nur die automatische Freigabe.
          skipped = await runFlagSequence('feedExcessDcPv', dc.feedExcessDcPv.sequence[String(val)], bootRelease, feedIn !== true || explicit === true, dvGate);
        } else if (transport.type === 'mqtt') {
          await submitDvFlag('feedExcessDcPv', val, 'mqttWrite', ['feedExcessDcPv', val]);
        } else {
          await submitDvFlag('feedExcessDcPv', val, 'mbWriteSingle', [{
            host: dc.feedExcessDcPv.host, port: dc.feedExcessDcPv.port,
            unitId: dc.feedExcessDcPv.unitId, address: dc.feedExcessDcPv.address,
            value: val, timeoutMs: dc.feedExcessDcPv.timeoutMs
          }]);
          feedDcDirectVal = val;
        }
        if (skipped) {
          results.feedExcessDcPv = { ok: true, value: val, skipped: 'no_own_block' };
        } else {
          results.feedExcessDcPv = { ok: true, value: val };
          pushLog('dv_victron_write', { register: 'feedExcessDcPv', address: dc.feedExcessDcPv.address, value: val, feedIn });
        }
        // Erfolg (auch no_own_block): Backoff zurücksetzen.
        bk.fails = 0; bk.nextAt = 0; bk.lastError = null;
        dvLockRefusedClear('feedExcessDcPv');
      } catch (e) {
        allOk = false;
        if (e?.dvBudgetHold === true) {
          // M14b: Tagesbudget erschöpft → Zustand GEHALTEN, nicht geschrieben. Das
          // ist KEIN Schreibfehler (kein Backoff): leise melden (einmal je Tag),
          // die WR-Kachel trägt den Hold über state.ctrl.dvSeqBudget.
          results.feedExcessDcPv = { ok: false, budgetHold: true };
          const b = state.ctrl.dvSeqBudget || {};
          if (state.ctrl._dvSeqBudgetHoldDay !== b.day) {
            state.ctrl._dvSeqBudgetHoldDay = b.day;
            pushLog('dv_control_seq_budget', {
              register: 'feedExcessDcPv', feedIn, count: b.count, max: b.max,
              text: `DVhub: Tagesbudget für die Einspeise-Abregelung (${b.max ?? DV_SEQ_WRITES_PER_DAY} Sequenzen/Tag) erreicht — Zustand wird gehalten, bis Mitternacht wird nicht weiter am Einspeise-Register geschrieben.`,
            }, 'warn');
          }
        } else {
          results.feedExcessDcPv = { ok: false, error: e.message, ...(e?.dvStepsWritten > 0 ? { stepsWritten: e.dvStepsWritten } : {}) };
          if (Array.isArray(dc.feedExcessDcPv.sequence?.[String(val)])) dvLockRefusedNote('feedExcessDcPv', feedIn, e);
          if (feedIn === true) {
            bk.fails += 1;
            bk.lastError = e.message;
            bk.nextAt = bk.fails >= DV_RELEASE_BACKOFF_AFTER ? nowMs + DV_RELEASE_BACKOFF_MS : 0;
            if (bk.nextAt) stampMono(bk, 'nextAt');
          }
          // Log nennt den konkret scheiternden Punkt, sein Register und den Wert
          // (M14: vorher stand hier nur `feedExcessDcPv`). Aus runDvControlSequence
          // getragen (e.dvPoint/dvAddress/dvValue); Direktregister-Pfad: Flag-Adresse.
          pushLog('dv_victron_write_error', {
            register: 'feedExcessDcPv', feedIn,
            point: e?.dvPoint ?? 'feedExcessDcPv',
            address: e?.dvAddress ?? dc.feedExcessDcPv.address ?? null,
            value: e?.dvValue ?? val,
            ...(feedIn === true ? { fails: bk.fails, retryAt: bk.nextAt || undefined } : {}),
            error: e.message
          });
        }
      }
      }
    }

    // Don't feed excess AC-coupled PV into grid: 1 = block, 0 = allow
    if (dc.dontFeedExcessAcPv?.enabled) {
      const val = feedIn ? 0 : 1;
      const acSeq = Array.isArray(dc.dontFeedExcessAcPv.sequence?.[String(val)]);
      const refusedHold = feedIn === false && acSeq ? dvLockRefusedHold('dontFeedExcessAcPv') : null;
      if (refusedHold) {
        results.dontFeedExcessAcPv = refusedHold;
        allOk = false;
      } else try {
        let skipped = false;
        if (Array.isArray(dc.dontFeedExcessAcPv.sequence?.[String(val)])) {
          skipped = await runFlagSequence('dontFeedExcessAcPv', dc.dontFeedExcessAcPv.sequence[String(val)], bootRelease, false, dvGate);
        } else if (transport.type === 'mqtt') {
          await submitDvFlag('dontFeedExcessAcPv', val, 'mqttWrite', ['dontFeedExcessAcPv', val]);
        } else {
          await submitDvFlag('dontFeedExcessAcPv', val, 'mbWriteSingle', [{
            host: dc.dontFeedExcessAcPv.host, port: dc.dontFeedExcessAcPv.port,
            unitId: dc.dontFeedExcessAcPv.unitId, address: dc.dontFeedExcessAcPv.address,
            value: val, timeoutMs: dc.dontFeedExcessAcPv.timeoutMs
          }]);
          dontFeedAcDirectVal = val;
        }
        if (skipped) {
          results.dontFeedExcessAcPv = { ok: true, value: val, skipped: 'no_own_block' };
        } else {
          results.dontFeedExcessAcPv = { ok: true, value: val };
          pushLog('dv_victron_write', { register: 'dontFeedExcessAcPv', address: dc.dontFeedExcessAcPv.address, value: val, feedIn });
        }
        dvLockRefusedClear('dontFeedExcessAcPv');
      } catch (e) {
        results.dontFeedExcessAcPv = { ok: false, error: e.message, ...(e?.dvStepsWritten > 0 ? { stepsWritten: e.dvStepsWritten } : {}) };
        if (acSeq) dvLockRefusedNote('dontFeedExcessAcPv', feedIn, e);
        allOk = false;
        pushLog('dv_victron_write_error', { register: 'dontFeedExcessAcPv', error: e.message });
      }
    }

    state.ctrl.dvControl = { feedIn, ...results, at: Date.now() };
    // Cache the applied state only on a fully successful write (see above).
    if (allOk) {
      state.ctrl._lastDvFeedIn = feedIn;
      state.ctrl._dvPartialBlock = false;
      // Wer sperrt (Klasse für den Not-Halt und den Nulleinspeise-Deckel).
      state.ctrl._dvBlockReason = feedIn ? null : (reason || null);
      // Nur eine Sperre einer im Not-Halt weiterlaufenden Klasse darf ihre
      // Freigabe wiederholen — eine vor dem Eintritt begonnene, erst danach
      // fertige Sperre bekommt die eine Freigabe wie jede andere (Codex 2f215968, P1).
      if (state.ctrl.discretionaryWritesPaused) {
        notHaltDvState().mandatoryBlock = feedIn === false && notHaltAllowsDvReason(reason);
      }
    } else if (feedIn === false && Object.values(results).some((r) => (r?.ok === true && !r.skipped) || r?.stepsWritten > 0)) {
      // Teilweise gesperrt (ein Register ja, das andere nicht, oder eine
      // Sequenz nur bis zur Hälfte): die Sperre ist DVhubs eigene und bekommt
      // im Not-Halt ihre Freigabe (Codex 2f215968, P2; Codex 56e41b93, P1).
      state.ctrl._dvPartialBlock = true;
    }

    // FIX 2 (A11, Christin 17.11.2026): Rücklese-Verify für die DIREKTEN
    // Victron-Register (2707 feedExcessDcPv, 2708 dontFeedExcessAcPv) wieder
    // anstoßen. C1 hat den feedExcessDcPv-Direktwrite vom generischen
    // Einzelregister-Pfad (der maybeScheduleWriteVerify rief) auf diesen
    // dv_control-Pfad umgelenkt, der kein Verify mehr plante → bei aktivem
    // controlWriteVerify fehlte die Rücklese-Prüfung. Jetzt pro erfolgreichem
    // Direkt-Write einen lastWrite-Eintrag mit raw/words setzen und das Verify
    // planen (runWriteVerify liest auf RAW-Wort-Ebene zurück, verwirft bei
    // Mismatch den lastWrite → der nächste Assert schreibt neu). Sequenz- und
    // MQTT-Writes bleiben außen vor (eigener Aktuator, B-1112).
    // HART hinter dem Flag: ist controlWriteVerify AUS (Standard), passiert hier
    // NICHTS — kein lastWrite, kein zusätzlicher Read, kein geändertes Verhalten.
    if (resolveControlWriteVerify(cfg).enabled) {
      const planDirectVerify = (target, conf, val, ok) => {
        if (val == null || !ok) return;
        state.schedule.lastWrite[target] = {
          value: val, raw: val, words: [val], scaled: val,
          source: reason || 'dv_control', writeType: 'dv_control',
          fc: Number(conf.fc) || 6, address: conf.address, at: Date.now()
        };
        stampMono(state.schedule.lastWrite[target], 'at');
        maybeScheduleWriteVerify(target, conf, cfg, { isKeepalive: false });
      };
      planDirectVerify('feedExcessDcPv', dc.feedExcessDcPv || {}, feedDcDirectVal, results.feedExcessDcPv?.ok === true && !results.feedExcessDcPv.skipped);
      planDirectVerify('dontFeedExcessAcPv', dc.dontFeedExcessAcPv || {}, dontFeedAcDirectVal, results.dontFeedExcessAcPv?.ok === true && !results.dontFeedExcessAcPv.skipped);
    }
  }

  // === T-VERIFY write-verification (Read-after-Write-Regelkreis) ============
  // Christin 2026-07-20: "Gibt es einen Regelungsloop, der prüft, ob wir eine
  // Rückmeldung bekommen, wenn wir einen Befehl abschicken?" — bislang nein:
  // MQTT war fire-and-forget (QoS 0), Modbus nur Frame-Ack. Dieser Loop liest
  // nach jedem ECHTEN Write (kein Keepalive) den Ist-Zustand zurück und
  // vergleicht mit dem Soll:
  //   Match     → still (nur state-Statistik; Recovery nach Mismatch wird geloggt)
  //   Mismatch  → warn `control_write_unconfirmed` + lastWrite[target] VERWERFEN,
  //               damit das T-0002-Unchanged-Short-Circuit den Wert nicht ewig
  //               skippt — der nächste Eval-Tick/Recompute schreibt neu durch
  //               die VOLLE Gate-Pipeline (kein Transport-Direktpfad, keine
  //               Gate-Umgehung). Nach VERIFY_FAIL_ESCALATE Mismatches in Folge
  //               → error `control_write_verify_failed` (Telemetrie-Event).
  //   Kein Wert → warn `control_write_verify_error` (Lese-Problem ≠ Schreib-Problem,
  //               KEIN Verwerfen — das Gerät nicht für unsere Lese-Schwäche strafen).
  // MQTT: transport.readPointSince (nur Nach-Write-Werte zählen als Beweis).
  // Modbus: Register-Rücklesen (fc verifyFc||3), Vergleich auf RAW-Wort-Ebene
  // (identisch zu den geschriebenen Words — kein Dekodier-Drift möglich).
  // Flag default OFF (schedule.controlWriteVerify.enabled) — Opt-in pro Anlage.
  // Sequenz-Dialekte (B-1112) sind v1 außen vor (eigener Aktuator, eigenes Log).
  const VERIFY_FAIL_ESCALATE = 3;
  // Die Timer liegen NICHT im gemeinsamen Zustand: ein Timeout-Objekt in
  // state.schedule._verify ließ jedes JSON.stringify(state) scheitern — u. a.
  // die Benachrichtigungsprüfung (eHive 17./18.10.: ~1 600 Fehler/h).
  const verifyTimers = new Map();   // target → Timeout
  // A24: Absendezeit (monoton) je lastWrite-Eintrag — nur im Prozess, nie gespeichert.
  const lastWriteSentMono = new WeakMap();

  function maybeScheduleWriteVerify(target, conf, cfg, { isKeepalive }) {
    const vc = resolveControlWriteVerify(cfg);
    if (!vc.enabled || isKeepalive) return;
    if (typeof transport?.readPointSince !== 'function' && transport?.type === 'mqtt') return;
    const all = (state.schedule._verify || (state.schedule._verify = {}));
    const v = (all[target] || (all[target] = { pending: false, lastRunAt: 0, mismatches: 0, lastOkAt: null }));
    // Ein Verify pro Target in flight: es prüft beim Feuern den NEUESTEN
    // lastWrite — schnell aufeinanderfolgende Writes (5-s-Recompute) erzeugen
    // so höchstens einen Read pro minIntervalMs statt einen pro Write.
    if (verifyTimers.has(target)) return;
    // A26: Mindestabstand monoton (Marke an lastRunAt, unsichtbar) — nach einem Rücksprung der Systemzeit lag der
    // nächste Verify sonst um die Sprungweite später. lastRunAt bleibt Systemzeit (Anzeige).
    const sinceRunMs = Number(v.lastRunAt) > 0 ? (monoStampAge(v, 'lastRunAt') ?? (Date.now() - v.lastRunAt)) : Infinity;
    const wait = Math.max(vc.delayMs, vc.minIntervalMs - sinceRunMs);
    const timer = setTimeout(() => {
      verifyTimers.delete(target);
      v.pending = false;
      v.lastRunAt = Date.now();
      stampMono(v, 'lastRunAt');
      runWriteVerify(target, conf).catch((e) => {
        pushLog('control_write_verify_error', { target, error: e?.message || String(e) }, 'warn');
      });
    }, wait);
    if (typeof timer.unref === 'function') timer.unref();
    verifyTimers.set(target, timer);
    v.pending = true;
  }

  async function runWriteVerify(target, confAtWrite) {
    const cfg = getCfg();
    const vc = resolveControlWriteVerify(cfg);
    const lw = state.schedule.lastWrite[target];
    const v = state.schedule._verify?.[target];
    if (!lw || !v) return;
    const expected = Number(lw.value);
    const toleranceAbs = vc.toleranceAbs;

    let match;
    let actual;
    try {
      if (transport.type === 'mqtt') {
        // A24: Reihenfolge monoton ab dem Absenden des Writes (eine Rückmeldung kann schon während des Absendens
        // eintreffen); ohne gemerkte Sendezeit Wanduhr wie bisher.
        const res = await transport.readPointSince(target, lw.at, lastWriteSentMono.get(lw) ?? null);
        actual = Number(res.mqttValue);
        match = Number.isFinite(actual) && Math.abs(actual - expected) <= toleranceAbs;
      } else {
        const conf = cfg.controlWrite?.[target] || cfg.dvControl?.[target] || confAtWrite;
        const words = Array.isArray(lw.words) && lw.words.length ? lw.words : [lw.raw];
        const regs = await transport.mbRequest({
          host: conf.host, port: conf.port, unitId: conf.unitId,
          fc: Number(conf.verifyFc) || 3, address: conf.address,
          quantity: words.length, timeoutMs: conf.timeoutMs
        });
        actual = Array.isArray(regs) ? regs.slice(0, words.length) : regs;
        match = Array.isArray(regs)
          && words.every((w, i) => (Number(regs[i]) & 0xFFFF) === (Number(w) & 0xFFFF));
      }
    } catch (e) {
      // Kein Nach-Write-Wert / Lese-Fehler: NICHT als Schreib-Fehlschlag werten.
      pushLog('control_write_verify_error', { target, expected, error: e?.message || String(e) }, 'warn');
      return;
    }

    // Superseded-Guard: landete WÄHREND unseres Reads ein neuer Write, kann der
    // Rücklesewert bereits den NEUEN Soll spiegeln — Vergleich gegen den alten
    // Soll wäre ein falscher Mismatch. Der Write hat sein eigenes Verify geplant.
    const lwNow = state.schedule.lastWrite[target];
    if (!lwNow || lwNow.at !== lw.at) return;

    if (match) {
      const recovered = v.mismatches > 0;
      v.mismatches = 0;
      v.lastOkAt = Date.now();
      if (recovered) {
        pushLog('control_write_verify_recovered', { target, value: expected });
      } else if (!v.okLogged) {
        // Feldtest-Beweis: der ERSTE bestätigte Write pro Target wird einmalig
        // geloggt (danach still — Erfolg ist der Normalfall, kein Log-Futter).
        v.okLogged = true;
        pushLog('control_write_verified', { target, value: expected, transport: transport.type });
      }
      return;
    }

    v.mismatches += 1;
    pushLog('control_write_unconfirmed', {
      target, expected, actual, source: lw.source,
      mismatches: v.mismatches, retryVia: 'next_assert'
    }, 'warn');
    telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
      eventType: 'control_write_unconfirmed',
      target,
      valueNum: Number.isFinite(expected) ? expected : null,
      reason: lw.source,
      source: 'runtime',
      meta: { actual, mismatches: v.mismatches }
    }));
    // Korrektur über den NATÜRLICHEN Pfad: lastWrite verwerfen → das
    // Unchanged-Short-Circuit greift nicht mehr, der nächste Assert schreibt
    // den Soll erneut (voll durch Not-Halt-/EEG-/Floor-Gates) und wird
    // wieder verifiziert.
    delete state.schedule.lastWrite[target];
    // Rücknahme eines Plan-Sollwerts nicht angekommen: ohne Standard-Sollwert kommt kein „nächster Assert“. Steht am
    // Gerät noch genau der alte Wert, gilt er wieder als stehend — der nächste Takt versucht es mit derselben Bremse.
    const returned = planReturnOf.get(lw);
    const old = returned?.lastWrite;
    const stillOld = old != null && (transport.type === 'mqtt'
      ? Math.abs(actual - Number(old.value)) <= toleranceAbs
      : Array.isArray(actual) && Array.isArray(old.words) && old.words.every((w, i) => (Number(actual[i]) & 0xFFFF) === (Number(w) & 0xFFFF)));
    if (stillOld && state.schedule.active?.[target]?.source === lw.source) {
      notePlanReturnFailed(returned.held);
      state.schedule.active[target] = returned.held;
      state.schedule.lastWrite[target] = old;
    }
    if (v.mismatches >= VERIFY_FAIL_ESCALATE) {
      pushLog('control_write_verify_failed', {
        target, expected, actual, mismatches: v.mismatches
      }, 'error');
      telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
        eventType: 'control_write_verify_failed',
        target,
        valueNum: Number.isFinite(expected) ? expected : null,
        reason: lw.source,
        source: 'runtime',
        meta: { actual, mismatches: v.mismatches }
      }));
    }
  }
  // === end T-VERIFY =========================================================

  // Nach einem Neustart ohne eigenen Write: steht die Entladegrenze nachweislich
  // über value? Frische Rücklesung (≥ 0, über value); nur ohne sie der Merker
  // der Akku-Hilfe (services/grid-connection persistedRestoreW) mit genau diesem Wert.
  function dischargeKnownAbove(value) {
    const rb = freshDischargeReadback();
    // Eine frische Rücklesung entscheidet — auch gegen den Merker: steht die
    // Grenze schon tiefer, wäre der Rückkehrwert ein Anheben (Codex 9cbcf92f, P1).
    if (rb != null) return rb >= 0 && rb > value;
    let merker;
    try { merker = ctx.gridConnection?.persistedRestoreW?.() ?? null; } catch { merker = null; }
    return merker != null && Number(merker) === value;
  }

  // Frische Rücklesung der Entladegrenze (W) oder null.
  function freshDischargeReadback() {
    const v = state.victron || {};
    const at = Number(v.fieldUpdatedAt?.maxDischargeW) || 0;
    const maxAge = Number(getCfg()?.victron?.telemetryMaxAgeMs ?? 90000);
    // Nicht verfügbar (Poller legt null ab, z. B. NaN-Wert) ist keine 0 (Codex a83e8bc9, P2).
    if (v.maxDischargeW == null || v.maxDischargeW === '') return null;
    const rb = Number(v.maxDischargeW);
    return at > 0 && Date.now() - at <= maxAge && !v.errors?.maxDischargeW && Number.isFinite(rb) ? rb : null;
  }

  // Sungrow-EMS (Codex b8aa8e70, P1): lehnt ein Tor den Netz-Sollwert ab
  // (Netzladen nicht mehr erlaubt, Not-Halt, Gerät nicht erkannt …), gilt auch der
  // im Aktuator gemerkte Sollwert nicht mehr — er regelt sonst bis zum Ablauf
  // weiter. Ein Fehler des Aktuators selbst (emsFailure) behält den Sollwert für
  // den nächsten Versuch.
  // Codex 28317bd5: nur widerrufen, wenn seit Beginn dieses Aufrufs kein neuerer
  // Sollwert angenommen wurde; nach dem Widerruf den Schreib-Cache verwerfen, sonst
  // hielte das „unchanged“-Kürzel denselben Wert später fest, ohne den Aktuator zu fragen.
  // origin (planOrigin): woher der Netz-Sollwert stammt, wenn er aus dem Plan kommt — auch wenn eine andere Quelle ihn
  // weitergibt (§14a-Deckel, erneutes Senden durch den Netzanschluss-Wächter).
  //   eosGridCharge  EOS-Netzladen: am Tor dieselbe Freigabe wie beim Planen
  //   storedPlan     Regel aus der Ablage: am Tor nur, solange ihr Plan noch gilt (plan-age.js)
  // Fällt die Freigabe weg oder läuft der Plan ab, während der Sollwert steht, nimmt DVhub ihn zurück
  // (endInvalidPlanSetpoint).
  async function applyControlTarget(target, value, source, origin = {}) {
    const seqAtStart = target === 'gridSetpointW' ? sungrowEms.acceptSeq() : null;
    // Registry-Aktuator (Rahmen 06.12.2026): dieselbe Regel wie beim Sungrow-EMS — lehnt ein Tor den Sollwert ab,
    // gilt auch der im Aktuator gemerkte nicht mehr; er gibt frei (zurück in den Eigenverbrauch des Herstellers),
    // außer ein neuerer Sollwert kam inzwischen an.
    const actName = registryEmulate(getCfg()?.controlWrite?.[target]);
    const actSeqAtStart = actName ? batteryActuators.acceptSeq(actName) : null;
    const res = await applyControlTargetCore(target, value, source, origin);
    if (target === 'gridSetpointW' && res?.ok === false && res.emsFailure !== true && sungrowEmsConf(getCfg())) {
      const r = await sungrowEms.revoke(res.error || 'rejected', { unlessAcceptedAfter: seqAtStart });
      if (r?.revoked) delete state.schedule.lastWrite.gridSetpointW;
    } else if (target === 'gridSetpointW' && (res?.error === 'grid_charge_not_allowed' || res?.error === 'eos_plan_expired')) {
      await endInvalidPlanSetpoint();
    }
    if (actName && res?.ok === false && res.emsFailure !== true && registryEmulate(getCfg()?.controlWrite?.[target]) === actName) {
      const r = await batteryActuators.revoke(actName, res.error || 'rejected', { unlessAcceptedAfter: actSeqAtStart });
      if (r?.revoked) delete state.schedule.lastWrite[target];
    }
    return res;
  }

  function planOrigin(rule) {
    return {
      ...(isEosGridChargeRule(rule) ? { eosGridCharge: true } : {}),
      ...(rule?._stored ? { storedPlan: { planAt: rule.planAt, _stored: rule._stored } } : {}),
    };
  }

  // Der stehende Netz-Sollwert kommt aus dem Plan und darf nicht mehr gelten (Netzladen nicht mehr freigegeben, oder
  // der Plan einer wiederhergestellten Regel ist abgelaufen — Codex d6bc28a6 P1), und niemand schreibt einen neuen
  // (Standard-Sollwert leer, oder das Tor hat gerade abgelehnt): DVhub nimmt den EIGENEN Sollwert zurück, sonst
  // bliebe er auf einem dauerhaften Ziel (2700, MQTT, Abholung per HTTP) stehen. Nur dieser eine Wert, sonst wird nichts
  // zurückgesetzt (H-8: nie Min-SoC oder Ladestrom); läuft durch dieselben Tore.
  //   Wie         Netz-Sollwert 0 W („Null am Zähler“, MQTT-SCHEMA.md). Sungrow kennt keinen Netz-Sollwert und nimmt
  //               seinen eigenen Rückweg: der Aktuator vergisst den gemerkten (revoke, wie nach einer Ablehnung).
  //   Nur Eigenes planSetpointOwned(): von diesem Plan selbst geschrieben und am Gerät nicht inzwischen geändert.
  //   Vorrang     Not-Halt: kein Write. Ist gerade ein anderer Netz-Sollwert unterwegs (z. B. eine Vorgabe von Hand),
  //               beschreibt `active` noch den alten Wert — die 0 W käme NACH dem neuen an, also nichts schreiben
  //               (Codex cda7061f P2). Kommt eine Vorgabe während der Rücknahme, wird sie danach immer geschrieben,
  //               auch wenn sie dem alten Wert gleicht (planReturnInFlight, kein „unverändert“).
  //   Fehler      Höchstens ein Versuch je Takt, nach PLAN_RETURN_FAST_TRIES Fehlern nur noch jede Minute. Aufgegeben
  //               wird nie. Gelungen → kein zweites Mal, außer die Schreibprüfung findet noch den alten Wert.
  const PLAN_RETURN_FAST_TRIES = 3;
  const PLAN_RETURN_RETRY_MS = 60_000;
  let gridSetpointInFlight = 0;
  let planReturnInFlight = false;
  const planReturnFails = new WeakMap(); // stehender Plan-Sollwert (active) → { fails, mono }
  const planReturnOf = new WeakMap();    // lastWrite der Rücknahme → { held, lastWrite } davor (Schreibprüfung)

  function notePlanReturnFailed(held) {
    planReturnFails.set(held, { fails: (planReturnFails.get(held)?.fails || 0) + 1, mono: monoNow() });
  }

  /**
   * Gehört der stehende Netz-Sollwert noch diesem Plan? Ja, wenn DVhub ihn selbst mit dieser Herkunft geschrieben hat
   * (lastWrite) und keine neuere Rücklesung desselben Registers etwas anderes zeigt. Ohne lastWrite (nach dem
   * Fortsetzen aus dem Not-Halt) nur, wenn eine frische Rücklesung genau diesen Wert zeigt. Rücklesung nur bei Modbus
   * und wenn Lese- und Schreibregister gleich sind — bei MQTT kommt sie von außen und kann alt sein.
   * @returns {'own'|'foreign'|'unknown'}
   */
  function planSetpointOwned(held, cfg) {
    const v = state.victron || {};
    const lw = state.schedule.lastWrite?.gridSetpointW;
    const wrote = lw != null && Number(lw.value) === Number(held.value)
      && (lw.eosGridCharge === true) === (held.eosGridCharge === true)
      && (lw.storedPlan?.planAt ?? null) === (held.storedPlan?.planAt ?? null);
    const readable = transport?.type !== 'mqtt' && !sungrowEmsConf(cfg) && v.gridSetpointW != null
      && Number.isFinite(Number(v.gridSetpointW)) && !v.errors?.gridSetpointW
      && Number(cfg.points?.gridSetpointW?.address) === Number(cfg.controlWrite?.gridSetpointW?.address)
      && !victronFieldStale(state, 'gridSetpointW', Number(cfg.victron?.telemetryMaxAgeMs ?? 90000));
    const same = readable && Math.abs(Number(v.gridSetpointW) - Number(held.value)) <= 1;
    if (lw != null && !wrote) return 'foreign';
    if (!wrote) return same ? 'own' : 'unknown';
    const newer = readable && stampAfter(
      { wall: v.fieldUpdatedAt?.gridSetpointW, mono: monoStampOf(v.fieldUpdatedAt, 'gridSetpointW') },
      { wall: lw.at, mono: monoStampOf(lw, 'at') });
    return newer && !same ? 'foreign' : 'own';
  }

  async function endInvalidPlanSetpoint() {
    const cfg = getCfg();
    const held = state.schedule.active?.gridSetpointW;
    if (!held || gridSetpointInFlight > 0 || planReturnInFlight || state.ctrl.discretionaryWritesPaused) return;
    const reason = held.eosGridCharge === true && !isGridChargeLicensed(cfg) ? 'eos_grid_charge_revoked'
      : held.storedPlan && planRuleAgeState(held.storedPlan, eosPlanKeepMs(cfg)) !== 'ok' ? 'eos_plan_expired' : null;
    if (!reason) return;
    const failed = planReturnFails.get(held);
    if (failed && failed.fails >= PLAN_RETURN_FAST_TRIES && monoNow() - failed.mono < PLAN_RETURN_RETRY_MS) return;
    const owned = planSetpointOwned(held, cfg);
    if (owned === 'unknown') return;
    if (owned === 'foreign') {
      // Steht nachweislich ein anderer Wert im Gerät, gilt auch der Schreib-Merker nicht mehr: sonst bliebe derselbe,
      // später wieder erlaubte Wert als „unverändert“ ungeschrieben (Codex 87106ed3 P2). Ein neuerer eigener Write bleibt.
      const lw = state.schedule.lastWrite?.gridSetpointW;
      if (lw && Number(lw.value) === Number(held.value)) delete state.schedule.lastWrite.gridSetpointW;
      delete held.eosGridCharge;
      delete held.storedPlan;
      pushLog('eos_setpoint_superseded', { reason, value: held.value, readback: state.victron?.gridSetpointW ?? null });
      return;
    }
    planReturnInFlight = true;
    try {
      if (sungrowEmsConf(cfg)) {
        const r = await sungrowEms.revoke(reason, { unlessAcceptedAfter: sungrowEms.acceptSeq() });
        // Ab hier führt der Aktuator die Rückgabe selbst zu Ende (sein Takt wiederholt einen gescheiterten Write).
        if (!r?.revoked && !r?.idle) return;
        if (state.schedule.active?.gridSetpointW === held) delete state.schedule.lastWrite.gridSetpointW;
        delete held.eosGridCharge;
        delete held.storedPlan;
      } else {
        const lastWrite = state.schedule.lastWrite?.gridSetpointW;
        const res = await applyControlTargetCore('gridSetpointW', 0, reason);
        if (!res?.ok) { if (!res?.blocked) notePlanReturnFailed(held); return; }
        const now0 = state.schedule.lastWrite?.gridSetpointW;
        if (now0 && now0.source === reason) planReturnOf.set(now0, { held, lastWrite });
      }
    } finally {
      planReturnInFlight = false;
    }
    pushLog('eos_setpoint_ended', {
      reason,
      text: reason === 'eos_grid_charge_revoked'
        ? 'Netzladen ist nicht mehr freigegeben — laufendes EOS-Netzladen beendet.'
        : 'Der Plan hinter der wiederhergestellten Regel ist abgelaufen — ihr Netz-Sollwert ist beendet.'
    });
  }

  // Codex cda7061f P2: Merkmale des zuletzt an den Sungrow-Aktuator gegebenen Sollwerts (EOS-Netzladen, nur Hauslast).
  // Wechseln sie bei gleichem Wert (EOS 5 kW → von Hand 5 kW), darf der Write nicht als „unverändert“ entfallen: Der
  // Aktuator prüft sonst bis zum nächsten Keepalive die Freigabe der falschen Quelle.
  let lastEmsFlags = null;

  async function applyControlTargetCore(target, value, source, { eosGridCharge = false, storedPlan = null } = {}) {
    const cfg = getCfg();
    // EOS-Netzladen: aus einer Plan-Regel oder direkt über POST /api/integration/eos/apply.
    const eosCharge = target === 'gridSetpointW' && (eosGridCharge === true || source === 'eos_optimization');
    // Punkt 1 (Netzlade-Tor): ein positiver Sollwert, der nur die Hauslast aus dem Netz deckt (nicht den Akku
    // lädt), ist bei allowGridCharge=false erlaubt — der Aktuator muss aber „nicht aus dem Netz laden" (noGridCharge)
    // sicher umsetzen. Das Tor setzt die Flagge, der Sungrow-EMS-Write unten gibt sie weiter.
    let noGridChargeForActuator = false;
    // Entlade-Boden wegen UNBEKANNTEM/veraltetem SoC: der Sungrow-EMS gibt dann an den WR zurück (Modus 0,
    // Absicherung C) statt mit unsicherem SoC weiterzuregeln. Bei bekanntem SoC am Boden regelt der Aktuator
    // selbst weiter (Entladen gesperrt, Laden aus PV erlaubt).
    let releaseForFloorForActuator = false;
    const conf = cfg.controlWrite[target] || cfg.dvControl?.[target];
    if (!conf?.enabled) return { ok: false, error: 'write target not enabled in config' };
    const deviceGate = deviceWriteGate(cfg);
    if (deviceGate) return { ok: false, error: deviceGate };
    // SunSpec-deklarierte Punkte haben erst nach dem Geräte-Scan (polling.js)
    // eine Adresse — vorher NIE schreiben (der address-0-Guard darunter würde
    // Number(null)===0 zwar auch blocken, aber mit irreführender Meldung).
    if (conf.sunspec && conf.address == null) return { ok: false, error: 'sunspec address not resolved yet (device scan pending)' };
    if (Number(conf.address) === 0 && conf.allowAddressZero !== true) return { ok: false, error: 'unsafe address 0 blocked (set allowAddressZero=true to override)' };
    // Kein Register-Write ohne gültige Adresse (Befund 18.11.2026): ein Ziel ohne eigene Adresse — z. B. Deyes
    // dontFeedExcessAcPv, ein Sequenz-Punkt — fiel sonst in den Einzelregister-Write unten mit address undefined, den
    // der Transport als Register 0 kodiert (Buffer.writeUInt16BE; ebenso null, Text, gebrochene Zahl). Gilt nur für
    // diesen generischen Modbus-Write: MQTT, der Sungrow-EMS (emulate) und die feedExcessDcPv-Delegation tragen keine
    // eigene Adresse. Eine echte 0 erlaubt weiter allowAddressZero (Prüfung darüber).
    if (target !== 'feedExcessDcPv' && conf.emulate == null && transport.type !== 'mqtt' && !isRegisterAddress(conf.address)) {
      return { ok: false, error: `no valid register address for ${target} (address=${conf.address === undefined ? 'undefined' : JSON.stringify(conf.address)}), write blocked` };
    }

    // === T-0099 NOT-HALT selective gate =======================================
    // While the operator's emergency stop is active, ONLY whitelisted mandatory
    // sources (§51 curtailment, SoC-floor safety, the stop's own neutralization)
    // may write hardware. Runs FIRST — before bounds, EEG gate, keepalive and
    // the prev-value short-circuit — so a blocked write leaves lastWrite/active
    // state completely untouched. Log once per (target,source) while paused
    // (eval ticks every ~15 s — unthrottled this would flood the ring buffer);
    // the throttle map is cleared on resume.
    // Einzige Ausnahme (Peak Shaving, GitHub #28): DVhub darf eine von IHM
    // aufgehobene Akku-Sperre wieder setzen — genau 2704 := 0, der sichere
    // „keine Entladung"-Wert, den der Betreiber vorher selbst gesetzt hatte.
    // Sonst bliebe der Akku während des Not-Halts auf DVhubs Freigabe stehen.
    const peakShavingRestore = source === 'peak_shaving_restore'
      && target === 'maxDischargeW' && Number(value) === 0;
    // Ebenso der Netzanschluss (Akku zuerst, Nicht-Victron): seine angehobene
    // Entladegrenze darf er auf den Wert davor SENKEN — nur abwärts, nie auf
    // „unbegrenzt“, nur unter dem, was gerade steht.
    // Beleg für „steht höher“: DVhubs letzter eigener Write; nach einem Neustart
    // (kein Write bekannt) auch eine frische Rücklesung oder der Merker der
    // Akku-Hilfe mit genau diesem Rückkehrwert (Fable R1 P2-7).
    const lwDischarge = state.schedule?.lastWrite?.maxDischargeW;
    const gridConnectionRestore = source === 'grid_connection_restore' && target === 'maxDischargeW'
      && Number(value) >= 0 && (lwDischarge != null
        ? Number(lwDischarge.value) > 0 && Number(value) < Number(lwDischarge.value)
        : dischargeKnownAbove(Number(value)));
    // Ebenso die Einspeisung aus Akku 2 (multi-gx/floor-handoff.js): sie schreibt
    // im Not-Halt EINMAL die vor ihrer Sperre gesicherte Entladegrenze zurück —
    // nur genau diesen, gerade angemeldeten Wert, nie eine neue Sperre.
    // Steht der Rückkehrwert nach einem Neustart im Not-Halt schon im Gerät
    // (frische Rücklesung gleich), ist die Rücknahme erledigt — ohne Write, und
    // der Merker darf gehen (Codex d15440d1, P2).
    if (state.ctrl.discretionaryWritesPaused && source === 'grid_connection_restore' && target === 'maxDischargeW'
      && lwDischarge == null && Number(value) >= 0 && freshDischargeReadback() === Number(value)) {
      return { ok: true, skipped: true, reason: 'already_set' };
    }
    const handoffStopRestore = source === 'multi_gx_handoff_stop' && target === 'maxDischargeW'
      && floorHandoff.isStopRestore(value);
    // „Als ob aus“ (Christin 10.11.2026, services/emergency-stop/policy.js):
    // Pflicht-Quellen schreiben nur, solange ihre Klasse im Not-Halt weiterläuft;
    // die Rücknahmen oben gehen je Not-Halt höchstens EINMAL durch — scheitert
    // eine, wird sie nicht wiederholt (kein Retry-Loop am Tor vorbei).
    const oneShot = peakShavingRestore || gridConnectionRestore || handoffStopRestore;
    const oneShotUsed = oneShot && state.ctrl.discretionaryWritesPaused && notHaltOneShotUsed(source);
    if (state.ctrl.discretionaryWritesPaused && (oneShotUsed || (!notHaltAllowsControlSource(source) && !oneShot))) {
      const blockKey = `${target}|${source}`;
      if (!state.ctrl._stopBlockLogged) state.ctrl._stopBlockLogged = {};
      if (!state.ctrl._stopBlockLogged[blockKey]) {
        state.ctrl._stopBlockLogged[blockKey] = true;
        pushLog('control_write_blocked_nothalt', { target, value, source }, 'warn');
      }
      return { ok: false, blocked: true, error: 'emergency_stop_active' };
    }
    if (oneShot && state.ctrl.discretionaryWritesPaused) markNotHaltOneShot(source);
    // Schreibtor (D.1 #1): Lauf-Zulassung direkt nach der Not-Halt-Prüfung oben — sie entscheidet den Not-Halt für
    // diesen Aufruf wie heute (bis zum Write keine zweite Prüfung). Im Not-Halt hat sie nur die eine Rücknahme
    // (oneShot) oder eine weiterlaufende Pflicht-Klasse zugelassen; die Quelle ist die Regel (inHalt).
    const ctlPaused = state.ctrl.discretionaryWritesPaused === true;
    const ctlRun = admitInverterRun('eval', ctlPaused ? String(source || 'control_target') : null);
    // === end T-0099 NOT-HALT gate =============================================
    // Sollwert einer Regel aus der Ablage: nur, solange ihr Plan gilt — auch beim erneuten Senden eines gemerkten.
    if (storedPlan && planRuleAgeState(storedPlan, eosPlanKeepMs(cfg)) !== 'ok') {
      pushLog('control_write_rejected', { target, value, source, reason: 'eos_plan_expired' });
      return { ok: false, error: 'eos_plan_expired' };
    }

    // === T-0080 write-layer bounds (defense-in-depth at the chokepoint) =======
    // The /api/control/write route bounds values, but EOS/EMHASS (routes-api.js
    // eos/emhass apply) and evcc-integration call applyControlTarget DIRECTLY
    // with only an isFinite check — they bypassed the route's sanity ceilings.
    // Enforce the SAME bounds here (single source: server-utils) so a faulty
    // optimizer output, or a stolen-token EOS-apply, cannot push an absurd value
    // into the ESS write pipeline. These are GROSS sanity bounds, not inverter
    // spec. minSocPct is CLAMPED (not rejected) to the hard floor so an optimizer
    // minSoc=0 cannot remove the Victron SoC floor (reg 2901).
    const boundsErr = controlWriteBoundsError(target, value);
    if (boundsErr) {
      pushLog('control_write_rejected', { target, value, source, reason: boundsErr.error });
      return { ok: false, error: boundsErr.error };
    }
    if (target === 'minSocPct') {
      const floorPct = Number(cfg.optimizer?.hardFloorSocPct ?? 5);
      const clamped = clampMinSoc(value, floorPct);
      if (clamped.clamped) {
        pushLog('control_minsoc_clamped', { requested: Number(value), clampedTo: clamped.value, floorPct, source });
        value = clamped.value;
      }
    }
    // === end T-0080 write-layer bounds =======================================

    // === B-1112 Sequenz-Dialekt: feedExcessDcPv ohne Direkt-Register ==========
    // Mode-Dialekt-Profile (Fronius M124-Force-Charge, Deye Work-Mode) aktuieren
    // das Feed-in-Flag über eine SEQUENZ von controlWrite-Punkten —
    // dvControl.feedExcessDcPv hat dort KEINE eigene Register-Adresse. Der
    // generische Einzelregister-Pfad unten schrieb dann auf address=undefined →
    // das Gerät antwortete "modbus exception 2" (illegal data address), obwohl
    // der Eval-Pfad (applyDvVictronControl) die Sequenz ~15 s später korrekt
    // schrieb — die API-Antwort log (Feldtest 554bbdfd, 2026-07-18). Deshalb hier
    // an den kanonischen Aktuator delegieren, damit Antwort == Geräteaktion.
    // Victron (Direkt-Register 2707, keine sequence) läuft unverändert durch den
    // generischen Pfad. Sitzt NACH dem NOT-HALT-Gate: manuelle Flag-Writes
    // bleiben im Not-Halt geblockt.
    // C1/A10 (Christin 16.11.2026): feedExcessDcPv geht IMMER über den EINEN Schreibweg (applyDvVictronControl) —
    // Sequenz-Dialekt (Fronius M124, Deye Work-Mode) UND Victron-Direktregister (2707). Vorher nahm der Direkt-
    // Register-Fall den generischen Einzelregister-Pfad unten: ZWEI Schreiber auf dasselbe Flag. Jetzt delegiert
    // der Chokepoint beide Fälle an den kanonischen Aktuator, damit API-Antwort == Geräteaktion und es nur einen
    // Schreibweg gibt. Sitzt NACH dem NOT-HALT-Gate: manuelle Flag-Writes bleiben im Not-Halt geblockt.
    if (target === 'feedExcessDcPv') {
      const feedIn = Number(value) === 1;
      if (cfg.dvControl?.enabled !== true && !feedIn) {
        // #10 (FrodoVDR): deaktivierte Steuerung darf NIE sperren, nur freigeben.
        pushLog('control_write_rejected', { target, value, source, reason: 'dv_control_disabled' });
        return { ok: false, error: 'dv_control_disabled' };
      }
      // A10: eine Freigabe (feedIn=1) hebt KEINE Pflicht-Sperre auf (§51 negative Preise, DV-forcedOff,
      // §14a-Produktionssperre). Eine Handvorgabe darf die Pflicht-Abregelung nicht übersteuern.
      const mandatoryBlock = feedInMandatoryBlockReason();
      if (feedIn && mandatoryBlock && !isMandatoryControlSource(source)) {
        pushLog('control_write_rejected', { target, value, source, reason: `feed_in_blocked_${mandatoryBlock}` });
        return { ok: false, error: `feed_in_blocked_${mandatoryBlock}` };
      }
      if (dvFeedInUnchanged(feedIn)) {
        state.schedule.active[target] = { value, source, at: Date.now(), skipped: true, reason: 'unchanged' };
        stampMono(state.schedule.active[target], 'at'); // A26: „gilt noch“ (Netzanschluss-Wächter) monoton
        return { ok: true, skipped: true, reason: 'unchanged' };
      }
      const writeType = Array.isArray(cfg.dvControl?.feedExcessDcPv?.sequence?.[feedIn ? '1' : '0']) ? 'sequence' : 'dv_control';
      await applyDvVictronControl(feedIn, { explicit: true, reason: source });
      const dvResult = state.ctrl.dvControl?.feedExcessDcPv;
      if (!dvResult?.ok) {
        pushLog('control_write_error', { target, value, source, error: dvResult?.error || 'dv_control_failed' });
        return { ok: false, error: dvResult?.error || 'dv_control_failed' };
      }
      // FIX 2: Bei aktivem controlWriteVerify hat applyDvVictronControl für den
      // Direktregister-Write (dv_control) bereits einen vollständigen lastWrite-
      // Eintrag mit raw/words gesetzt und das Rücklese-Verify geplant — den NICHT
      // mit der schlanken Variante überschreiben (sonst verlöre das Verify die
      // Vergleichswörter). Sequenz-Writes und der Normalfall (Verify AUS) setzen
      // den Eintrag unverändert wie bisher.
      const verifyOwnsLastWrite = writeType === 'dv_control' && resolveControlWriteVerify(cfg).enabled;
      if (!verifyOwnsLastWrite) {
        state.schedule.lastWrite[target] = { value, source, writeType, at: Date.now() };
        stampMono(state.schedule.lastWrite[target], 'at');
      }
      state.schedule.active[target] = { value, source, at: Date.now() };
      stampMono(state.schedule.active[target], 'at');
      pushLog('control_write', { target, value, source, writeType });
      telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
        eventType: 'control_write',
        target,
        valueNum: Number(value),
        reason: source,
        source: 'runtime',
        meta: { writeType }
      }));
      return { ok: true, writeType };
    }
    // === end feedExcessDcPv: ein Schreibweg =================================

    // === Einspeise-Puffer als Untergrenze (GitHub #12) ========================
    // Steht der gridSetpointW auf 0, regelt die Anlage auf "null am Zähler" —
    // ein Lastsprung (Herd, Wärmepumpe, Wallbox) erzeugt dann bis zu 1 kW
    // Netzbezug, weil die ESS-Regelung dem Sprung hinterherläuft. Der
    // Default-Sollwert wirkt deshalb als Untergrenze für JEDEN Sollwert, nicht
    // mehr nur als Fallback, wenn gar keine Regel läuft.
    //
    // Der Boden VERSTÄRKT nur (Math.min auf der negativen Achse) — er schwächt
    // keinen stärkeren Export ab und schreibt nie in Richtung Netzbezug.
    //
    // Fail-safe-Gates, ALLE müssen halten, sonst greift der Boden nicht:
    //   - Preis muss bekannt UND >= 0 sein. Unbekannt => KEIN erzwungener Export:
    //     bei negativem Preis kostet Einspeisen Geld, und ein ausgefallener
    //     EPEX-Feed darf das nicht verdecken (fail-safe statt fail-open).
    //   - negativePriceActive => aus; dort setzt der Abregelungspfad den Wert
    //     selbst (mit derselben Zahl, nur zusätzlich gedeckelt).
    //   - Pflicht-Quellen (§51, SoC-Floor, Not-Halt) bleiben unangetastet —
    //     deren Werte sind Schutzmaßnahmen, kein Regelpunkt.
    //   - sell_price_floor => aus (hält bereits auf genau diesem Wert).
    //   - Ein POSITIVER Sollwert ist ein gewolltes Netzladen (Optimierer lädt den
    //     Akku aus dem Netz). Den dreht der Boden nicht in einen Export um — sonst
    //     sabotierte der Puffer einen bezahlten Ladeslot.
    // Der T-0075-Entlade-Boden weiter unten bleibt wirksam: bei unbekanntem,
    // veraltetem oder eingefrorenem SoC bzw. SoC <= hardFloor wird der negative
    // Wert auf 0 gehalten — der Boden kann den Akku also nicht leerfahren.
    // Angefragter Wert VOR dem Einspeise-Puffer: Ob Akku 2 am harten Boden
    // uebernehmen darf, entscheidet die geplante Einspeisung, nicht der Puffer
    // (Codex 22.10., Runde 5).
    const requestedBeforeBuffer = Number(value);
    if (target === 'gridSetpointW') {
      const floorW = exportBufferFloorW(cfg);
      const eligible = floorW !== null
        && !isMandatoryControlSource(source)
        && source !== 'sell_price_floor'
        && state.ctrl.negativePriceActive !== true;
      if (eligible) {
        const priceCt = currentPriceCtKwh();
        const requested = Number(value);
        if (priceCt !== null && priceCt >= 0 && Number.isFinite(requested)
            && requested <= 0 && requested > floorW) {
          const key = `${source}|${floorW}`;
          if (state.ctrl._exportBufferKey !== key) {
            state.ctrl._exportBufferKey = key;
            pushLog('export_buffer_floor', { requested, floorW, source, priceCt });
          }
          value = floorW;
        } else if (state.ctrl._exportBufferKey != null && !(priceCt !== null && priceCt >= 0)) {
          state.ctrl._exportBufferKey = null;
        }
      } else if (state.ctrl._exportBufferKey != null) {
        state.ctrl._exportBufferKey = null;
      }
    }
    // === end Issue #12 Mindesteinspeisung ====================================

    // === EEG/§14a legal gate — applies to ALL callers (schedule rules, manual control,
    // dc-export, eos/emhass optimizer, negative-price triggers). Source of truth:
    // cfg.optimizer.allowGridCharge / allowGridDischarge; EOS-Netzladen zusätzlich die MiSpeL-Freigabe wie beim
    // Planen (mayExecuteGridCharge → isGridChargeLicensed).
    // User memory: these flags are legally relevant — never auto-flip, never flip for demos.
    // Runs BEFORE the prev-value short-circuit so a flag flip between identical writes
    // cannot produce a silently-skipped illegal write.
    //
    // 25-01/25-02 Verfeinerung des Entlade-Zweigs (Befund 1+2): Ein negativer
    // gridSetpointW ist NICHT pauschal eine verbotene Akku→Netz-Entladung. Der
    // Reject (grid_discharge_not_allowed) feuert nur noch, wenn ALLE DREI gelten:
    //   (i)  numericValue <= FORCED_EXPORT_THRESHOLD_W (= -1000, :23) — eine ECHTE
    //        erzwungene Netzentladung. Kleinere Negativwerte (-40 Idle-Default,
    //        -100 Self-Consumption) sind kein Verkauf und passieren.
    //   (ii) !isMandatoryControlSource(source) — Pflicht-Quellen
    //        (negative_price_protection §51, manual_override_soc_floor, emergency_stop)
    //        passieren immer.
    //   (iii) source !== 'dc_export_mode' — PV-Überschuss-Einspeisung ist eine
    //        eigene legale Klasse (exportW <= 0, keine Akku→Netz-Entladung).
    // Sonst: keine Aktion — der Write läuft durch zum nachgelagerten T-0075-Floor.
    // ⚠ Die echte Akku→Netz-Sperre bleibt rechtlich wirksam: ein diskretionärer
    // <=-1000-Setpoint (EOS/Optimizer/manuell) wird bei allowGridDischarge=false
    // weiterhin abgelehnt. Der §51-Pflicht-Abregelungspfad (applyDvVictronControl,
    // reg 2707/2709) umgeht dieses Gate und ist hiervon unberührt. Die NOT-HALT-Achse
    // (:306) ist getrennt und unverändert. Schwelle -1000 = checkpoint:human-verify.
    if (target === 'gridSetpointW') {
      const numericValue = Number(value);
      const gridChargeOk = mayExecuteGridCharge(cfg, { eos: eosCharge });
      const allowGridDischarge = cfg.optimizer?.allowGridDischarge ?? false;
      // Ausnahme 'eos_grid_hold': Netzbezug fuer die LAST, nicht fuer den Akku.
      // Der Wert wird jeden Takt als Live-Last − Live-PV − Puffer gerechnet und
      // liegt damit immer unter der Netto-Last — der Akku laedt dabei nie aus
      // dem Netz, das Netzlade-Verbot (EEG/MiSpeL) bleibt gewahrt.
      if (numericValue > 0 && !gridChargeOk && source !== 'eos_grid_hold') {
        // Punkt 1: Netzbezug bis zur Hauslast ist KEIN Netzladen. Statt pauschal abzulehnen, den positiven
        // Sollwert auf die Live-Netto-Last (Last − PV − Puffer) deckeln und dem Aktuator noGridCharge=true
        // mitgeben — so deckt der Bezug nur die Last, der Akku lädt nie aus dem Netz. NUR für Aktuatoren, die das
        // sicher umsetzen (Sungrow-EMS: der Regler begrenzt das Laden auf den PV-Überschuss). Victron-ESS kann
        // Bezug ≤ Last nicht garantieren (Sollwert geht direkt ans ESS) → dort weiter ablehnen. Last/PV
        // unbekannt oder veraltet → ablehnen wie bisher.
        const marginW = Math.max(0, Number(cfg.optimizer?.eosGridHoldMarginW ?? 300));
        const nl = liveNetLoadHoldW(cfg, marginW);
        if (!sungrowEmsConf(cfg) || !nl.known) {
          pushLog('control_write_rejected', { target, value: numericValue, source, reason: 'grid_charge_not_allowed' });
          return { ok: false, error: 'grid_charge_not_allowed' };
        }
        const cappedTo = Math.min(numericValue, nl.holdW);
        noGridChargeForActuator = true;
        if (cappedTo !== numericValue) {
          if (state.ctrl._gridChargeCapKey !== source) {
            state.ctrl._gridChargeCapKey = source;
            pushLog('grid_charge_capped_to_load', { requested: numericValue, cappedTo, loadW: nl.loadW, pvW: nl.pvW, source });
          }
        } else if (state.ctrl._gridChargeCapKey === source) {
          state.ctrl._gridChargeCapKey = null;
        }
        value = cappedTo;
      }
      const isForcedGridDischarge = numericValue <= FORCED_EXPORT_THRESHOLD_W
        && !isMandatoryControlSource(source)
        && source !== 'dc_export_mode';
      if (isForcedGridDischarge && !allowGridDischarge) {
        pushLog('control_write_rejected', { target, value: numericValue, source, reason: 'grid_discharge_not_allowed' });
        return { ok: false, error: 'grid_discharge_not_allowed' };
      }
    }
    // === end EEG/§14a gate ===

    // === Netzstrom im Akku (services/optimizer/grid-share.js) =================
    // Solange der virtuelle Netzstrom-Zähler über der Schwelle steht, darf der
    // Akku rechnerisch nichts ins Netz abgeben (kein Netzstrom mit Marktprämie).
    // Jeder diskretionäre negative Sollwert — EOS, eingebauter Planer,
    // Börsenautomatik, Regeln, Handeingaben, „100 % Einspeisung“ — wird auf den
    // Live-PV-Überschuss gedeckelt (PV − Hauslast − Sicherheitsabstand). Der
    // Standard-Puffer (schedule.defaultGridSetpointW, z. B. −100 W) bleibt
    // erlaubt, höchstens 100 W (Christin: −100 W vernachlässigbar). Netzladen (positiver Sollwert) und
    // die Pflicht-Quellen (§51-Abregelung, SoC-Boden, Not-Halt) bleiben
    // unberührt. Unbekannte oder veraltete PV-/Lastwerte → nur der Puffer.
    if (target === 'gridSetpointW' && !isMandatoryControlSource(source) && ctx.gridShare?.isLocked?.() === true) {
      const requested = Number(value);
      if (Number.isFinite(requested) && requested < 0) {
        const capW = gridShareLiveCapW(cfg);
        if (requested < -capW) {
          value = capW > 0 ? -capW : 0;
          // Einmal je Quelle melden — der Deckel ändert sich mit der PV jeden Takt.
          if (state.ctrl._gridShareCapKey !== source) {
            state.ctrl._gridShareCapKey = source;
            pushLog('grid_share_export_capped', { requested, cappedTo: value, source });
          }
        } else if (state.ctrl._gridShareCapKey === source) {
          state.ctrl._gridShareCapKey = null;
        }
      }
    }
    // === end Netzstrom im Akku ================================================

    // === Peak Shaving (GitHub #28, services/peak-shaving) =====================
    // Ein POSITIVER gridSetpointW ist bei Victron der gewünschte Netzbezug am
    // Zähler. Liegt er über dem Regelziel (Grenze − Abstand), wird er gedeckelt:
    // DVhub lädt dann nie mehr aus dem Netz, als die Grenze zulässt, und bei
    // „Akku halten" deckt der Akku den Rest der Last. Sitzt bewusst HIER:
    //   - nach Not-Halt, Grenzwerten und dem EEG/§14a-Gate — ein dort geblockter
    //     oder abgelehnter Write bleibt geblockt/abgelehnt, er wird nicht als
    //     gedeckelter Wert doch noch geschrieben;
    //   - vor T-0075, Reg-2716-Schutz und Keepalive — die sehen und
    //     wiederholen den gedeckelten Wert.
    // Der Deckel senkt nur, nie unter das Ziel (>= Grenze/2 > 0) und nie in
    // Richtung Einspeisung; Pflicht-Quellen bleiben unangetastet. Braucht er den
    // Akku, muss der Ladestand frisch und über dem Boden sein (clampGridSetpoint).
    // Angefragter Wert VOR allen Bezugsgrenzen — der Netzanschluss-Wächter
    // schickt ihn neu durch, wenn seine Decke sinkt (services/grid-connection).
    const requestedBeforeImportLimits = value;
    if (target === 'gridSetpointW' && isMandatoryControlSource(source) && state.ctrl._peakShaving?.clamp) {
      // Eine Pflicht-Quelle schreibt den Sollwert — ein älterer Deckel-Eintrag
      // gilt nicht mehr (sonst zeigte der Leitstand bis zu 30 s „greift“).
      state.ctrl._peakShaving.clamp = null;
      state.ctrl._peakShaving._clampKey = null;
    }
    if (target === 'gridSetpointW' && !isMandatoryControlSource(source)) {
      const ps = peakShavingControl(cfg);
      if (ps.active) {
        const res = clampGridSetpoint(value, ps, peakShavingTelemetry(state, cfg, ps));
        const psState = (state.ctrl._peakShaving ??= {});
        if (res.mode === null) {
          psState.clamp = null;
          psState._clampKey = null;
        } else {
          psState.clamp = {
            requestedW: Math.round(Number(value)), valueW: Math.round(Number(res.value)),
            mode: res.mode, reason: res.reason, source, at: Date.now()
          };
          stampMono(psState.clamp, 'at'); // A26: Frische des Deckel-Signals monoton (Entlade-Wächter, Anzeige)
          const key = `${res.mode}|${source}|${res.reason}`;
          if (psState._clampKey !== key) {
            psState._clampKey = key;
            pushLog('peak_shaving_clamp', {
              requestedW: Math.round(Number(value)), valueW: Math.round(Number(res.value)),
              mode: res.mode, reason: res.reason, source, limitW: ps.limitW, targetW: ps.targetW,
              ...(ps.budget ? { budgetMode: ps.budget.mode } : {})
            });
          }
          value = res.clamped ? Math.round(Number(res.value)) : value;
        }
      }
    }
    // === end Peak Shaving ====================================================

    // === Netzanschluss (services/grid-connection, Christin 06.11.2026) ========
    // Die physikalische Grenze des Hausanschlusses: jeder positive Sollwert —
    // EOS, Kleine Börsenautomatik, Zeitplan, Handeingabe, Netzladen, §14a,
    // „Akku halten“ — höchstens auf die Decke des Wächters (Grenze − Abstand,
    // mit Phasengrenze bzw. Fail-safe tiefer). Gleicher Ort und gleicher Kern
    // (capPositiveSetpoint) wie Peak Shaving; beide senken nur, also gilt der
    // kleinere Wert. Stabil, nicht hinter Beta. Pflicht-Quellen schreiben nie
    // positive Werte (0 bzw. Einspeisung) und bleiben unberührt.
    if (target === 'gridSetpointW' && !isMandatoryControlSource(source)) {
      const ceilingW = typeof ctx.gridConnection?.batteryCeilingW === 'function'
        ? ctx.gridConnection.batteryCeilingW() : null;
      const gcState = (state.ctrl._gridConnection ??= {});
      if (ceilingW == null) {
        gcState.clamp = null;
        gcState._clampKey = null;
      } else {
        const requested = Number(requestedBeforeImportLimits);
        if (Number.isFinite(requested) && requested > 0) {
          gcState.request = {
            requestedW: Math.round(requested), source, at: Date.now(),
            ...(eosCharge ? { eosGridCharge: true } : {}), ...(storedPlan ? { storedPlan } : {})
          };
        }
        const res = capPositiveSetpoint(value, ceilingW);
        if (res.clamped) {
          gcState.clamp = { requestedW: Math.round(requested), valueW: res.value, ceilingW, source, at: Date.now() };
          stampMono(gcState.clamp, 'at');
          const key = `${source}|${res.value}`;
          if (gcState._clampKey !== key) {
            gcState._clampKey = key;
            pushLog('grid_connection_clamp', {
              requestedW: Math.round(requested), valueW: res.value, ceilingW, source,
              text: `Netzanschluss: begrenzt Akku-Ladung (Netz-Sollwert) auf ${(res.value / 1000).toFixed(1).replace('.', ',')} kW`
            });
            telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
              eventType: 'grid_connection_clamp', target, valueNum: res.value, reason: source, source: 'runtime',
              meta: { requestedW: Math.round(requested), ceilingW }
            }));
          }
          value = res.value;
        } else {
          gcState.clamp = null;
          gcState._clampKey = null;
        }
      }
    }
    // === end Netzanschluss ===================================================

    // === Netzanschluss: Akku zuerst (Nicht-Victron) ===========================
    // Hat der Wächter die Entladegrenze angehoben, damit der Akku den Bezug über
    // der Grenze deckt, hebt er Vorgaben anderer Quellen darunter (Handeingabe,
    // MQTT, Zeitplan) auf diesen Wert — nur so weit wie für die Grenze nötig.
    // Der Wunsch wird gemerkt und nach der Spitze zurückgeschrieben; eine
    // Vorgabe darüber (oder -1 = unbegrenzt) gilt sofort und beendet die Hilfe.
    if (target === 'maxDischargeW' && !isMandatoryControlSource(source) && !String(source).startsWith('grid_connection')) {
      const floorW = typeof ctx.gridConnection?.dischargeFloorW === 'function' ? ctx.gridConnection.dischargeFloorW() : null;
      if (floorW != null) {
        const gcState = (state.ctrl._gridConnection ??= {});
        const requested = Number(value);
        const clamped = requested !== -1 && requested < floorW;
        gcState.dischargeSeq = (Number(gcState.dischargeSeq) || 0) + 1;
        gcState.dischargeRequest = { requestedW: requested, source, seq: gcState.dischargeSeq, clamped, at: Date.now() };
        if (clamped) {
          pushLog('grid_connection_discharge_floor', {
            requestedW: requested, valueW: floorW, source,
            text: `Netzanschluss: Akku zuerst — Entladegrenze bleibt bei ${(floorW / 1000).toFixed(1).replace('.', ',')} kW, bis die Spitze vorbei ist`
          });
          value = floorW;
        }
      }
    }
    // === end Akku zuerst =====================================================

    // === T-0075 universal discharge floor (telemetry-freshness + hard SoC floor) ===
    // Chokepoint floor: EVERY discharge-enabling hardware write (optimizer,
    // schedule rule, manual, persistent override, EOS/EMHASS, negative-price, and
    // API-driven maxDischargeW/chargeCurrentA) passes here. A discharge is
    // suppressed when SoC is UNKNOWN, STALE, or at/below the hard floor. Closes
    // T-0001 P0-1: the per-rule stopSoc floors check only null/non-finite,
    // NOT age — but polling.js keeps the last SoC on a failed read, so a frozen
    // finite SoC would pass them (over-drain on a comms fault). soc's per-field
    // success timestamp (fieldUpdatedAt.soc, set ONLY on a successful poll, part 1
    // 732ad07) gives real freshness. The "discharge direction" is per-target and
    // NOT uniform (see dischargeFloorHold / T-0075-DESIGN E1). Fail-safe:
    // unknown/stale telemetry => no forced/enabled discharge.
    const safeHold = dischargeFloorHold(target, value);
    if (safeHold !== null) {
      // Befund 1.4-2 (Christin 16.11.): der Boden vergleicht gegen den REALEN harten Boden — also den ECHTEN SoC
      // nutzen. floorSocPct rechnet bei Sungrow den gemeldeten FENSTERRELATIVEN SoC je WR in echt um (konsistent zum
      // schon gemergten Zeitplan-Fix planningSocPct) und nimmt den NIEDRIGEREN der beiden (schützt den schwächeren
      // Akku); ohne zweiten WR ist das der reale System-SoC, non-Sungrow der unveränderte Wert.
      const socRaw = floorSocPct(ctx);
      const soc = Number(socRaw);
      const floorPct = Number(cfg.optimizer?.hardFloorSocPct ?? 5);
      const maxAgeMs = Number(cfg.victron?.telemetryMaxAgeMs ?? 90000);
      const unknown = socRaw == null || !Number.isFinite(soc);
      const stale = victronFieldStale(state, 'soc', maxAgeMs);
      // T-FREEZE (2026-07-24): erkannter Einfrierer hält SOFORT, ohne erst
      // telemetryMaxAgeMs abzuwarten. Der Wächter datiert die Stempel zwar
      // zurück (dann griffe `stale` ohnehin), aber bei kurzem maxAgeMs-Fenster
      // vs. langem Poll-Backoff ist die explizite Flagge das ehrlichere Signal —
      // und der Log-Grund benennt die Ursache statt nur „veraltet".
      const frozen = state.victron?.freeze?.active === true;
      // T-CROSSCHECK (2026-07-25): die zweite Quelle (MQTT) widerspricht dem
      // Modbus-Bild dauerhaft → die Zahlen, auf denen eine Entladeentscheidung
      // beruhen würde, sind nachweislich falsch. Ehrliche Einordnung: hilft der
      // Steuerung nicht, wenn die Befehle ohnehin nicht ankommen (Christin,
      // 25.07.) — es verhindert nur, dass DVhub auf Basis falscher Werte NEUE
      // Entladebefehle absetzt bzw. dass ein solcher später wirksam wird.
      // Das eigentliche Signal ist der Alarm.
      const mismatched = state.victron?.sourceMismatch?.active === true;
      if (unknown || frozen || mismatched || stale || soc <= floorPct) {
        const reason = unknown ? 'soc_unknown'
          : frozen ? 'telemetry_frozen'
            : mismatched ? 'source_mismatch'
              : stale ? 'soc_stale' : 'below_hard_floor';
        // Nur bei frischem, glaubwuerdigem Ladestand am Boden darf die zweite
        // Anlage die Einspeisung uebernehmen — Akku 1 ist dann per 2704 = 0
        // gesperrt (floor-handoff.js); sonst haelt der Boden wie immer.
        const handoffW = reason === 'below_hard_floor'
          ? floorHandoff.onFloorHold({ target, requested: Number(value), original: requestedBeforeBuffer, source })
          : null;
        if (handoffW != null) {
          value = handoffW;
        } else {
          pushLog('control_discharge_floor', {
            target, requested: Number(value), soc: unknown ? null : soc,
            ageMs: victronFieldAgeMs(state, 'soc'), floorPct, reason
          });
          value = safeHold;
          // Unbekannter/veralteter SoC (oder Einfrierer/Quellenstreit): Messwert unzuverlässig → den Sungrow-EMS
          // an den WR zurückgeben lassen (Modus 0). Bei bekanntem SoC am Boden (below_hard_floor) nicht — der
          // Aktuator sperrt dort nur das Entladen und lädt PV-Überschuss weiter (Forced bleibt).
          if (reason !== 'below_hard_floor') releaseForFloorForActuator = true;
        }
      }
    }
    // === end T-0075 discharge floor ===

    // === T-0002 Reg-2700 keepalive ==========================================
    // Victron's ESS AcPowerSetpoint (reg 2700) reverts if it is not re-asserted
    // periodically (GX/Venus reboot, dbus/MQTT reconnect, internal watchdog).
    // Without a keepalive an identical-value write is short-circuited forever,
    // so a silently-lost setpoint would never be re-written. keepaliveMs > 0
    // forces a re-write once that long has elapsed since the last REAL write.
    // Config-driven and default-OFF (0) so existing setups behave identically:
    //   per-target  controlWrite.<target>.keepaliveMs   (applies to any target)
    //   global      schedule.controlKeepaliveMs         (gridSetpointW only — the
    //               only register with a Venus-side watchdog; chargeCurrentA /
    //               minSocPct are persistent settings that do not time out).
    const keepaliveMs = Number(
      conf.keepaliveMs
      ?? (target === 'gridSetpointW' ? cfg.schedule?.controlKeepaliveMs : 0)
      ?? 0
    );

    // === T-0107 safety: volatile-setpoint Passthru guard ====================
    // Reg 2716 (com.victronenergy.hub4 /Overrides/Setpoint) is the VOLATILE,
    // flash-friendly 32-bit ESS setpoint (Venus >= 3.50). Victron reverts the
    // Multi to Passthru if it is not re-asserted within 60 s. Writing it without
    // a valid keepalive (0 < keepaliveMs <= 60000) therefore guarantees an
    // uncontrolled battery shortly after. Refuse such a write LOUDLY rather than
    // silently arming Passthru. The persistent reg 2700 has no such requirement,
    // so this guard is scoped to the volatile override address only. This makes
    // a half-migration (2716 write but keepalive still 0, e.g. prod's pinned 0)
    // structurally impossible to actuate.
    const VOLATILE_SETPOINT_ADDR = 2716;
    if (transport.type !== 'mqtt'
        && target === 'gridSetpointW'
        && Number(conf.address) === VOLATILE_SETPOINT_ADDR
        && !(keepaliveMs > 0 && keepaliveMs <= 60000)) {
      pushLog('control_write_blocked', {
        target, value, source, address: conf.address,
        reason: 'volatile_setpoint_requires_keepalive', keepaliveMs
      });
      return {
        ok: false,
        error: `reg ${VOLATILE_SETPOINT_ADDR} (volatile ESS setpoint) requires schedule.controlKeepaliveMs in (0,60000]; refusing write to avoid Multi Passthru (keepaliveMs=${keepaliveMs})`
      };
    }
    // === end T-0107 volatile-setpoint guard =================================

    const originMark = { ...(eosCharge && Number(value) > 0 ? { eosGridCharge: true } : {}), ...(storedPlan ? { storedPlan } : {}) };
    const prev = state.schedule.lastWrite[target];
    const emsFlags = conf.emulate != null ? `${eosCharge && Number(value) > 0}|${noGridChargeForActuator}` : null;
    let isKeepalive = false;
    // Gleicher Wert, andere Herkunft aus dem Plan (z. B. von Hand 12 kW → EOS 12 kW): einmal schreiben. Nur ein Wert,
    // den der Plan selbst geschrieben hat, darf mit ihm enden (planSetpointOwned). Ebenso, solange eine Rücknahme
    // unterwegs ist: „unverändert“ meinte dann noch den Wert davor, und die 0 W käme danach an.
    const originChanged = target === 'gridSetpointW' && prev != null && (planReturnInFlight && source !== 'eos_grid_charge_revoked' && source !== 'eos_plan_expired'
      || (prev.eosGridCharge === true) !== (originMark.eosGridCharge === true)
      || (prev.storedPlan?.planAt ?? null) !== (originMark.storedPlan?.planAt ?? null));
    if (prev != null && Number(prev.value) === Number(value)
        && (originChanged || (emsFlags !== null && lastEmsFlags !== null && lastEmsFlags !== emsFlags))) {
      isKeepalive = true; // gleicher Wert, andere Merkmale: auffrischen
    } else if (prev != null && Number(prev.value) === Number(value)) {
      // A26: Keepalive-Abstand monoton (Marke des Schreibpfads, A24); ohne Marke (Neustart) Wanduhr wie bisher.
      const sinceLastWriteMs = Math.round(monoStampAge(prev, 'at') ?? (Date.now() - (Number(prev.at) || 0)));
      // Registry-Aktuator ohne Keepalive (Codex f375e314 P2): nie festhalten — der Aktuator braucht die Auffrischung
      // (sonst läuft sein Sollwert nach 2 min ab, während lastWrite „gilt“ meldet); doppelte Writes filtert er selbst.
      const actNoKeepalive = registryEmulate(conf) != null && !(keepaliveMs > 0);
      if (!actNoKeepalive && !(keepaliveMs > 0 && sinceLastWriteMs >= keepaliveMs)) {
        // Unchanged and no keepalive due → HOLD (skip the hardware write).
        state.schedule.active[target] = {
          value, source, at: Date.now(), skipped: true,
          reason: 'unchanged', heldSinceMs: sinceLastWriteMs, ...originMark
        };
        stampMono(state.schedule.active[target], 'at');
        // Transparency (T-0002): surface a held write once per (target,value)
        // transition so the operator can see "held at X" without log spam.
        if (state.schedule._lastSkipKey?.[target] !== String(value)) {
          pushLog('control_write_skipped', { target, value, source, reason: 'unchanged', heldSinceMs: sinceLastWriteMs });
          state.schedule._lastSkipKey = { ...(state.schedule._lastSkipKey || {}), [target]: String(value) };
        }
        return { ok: true, skipped: true, reason: 'unchanged', heldSinceMs: sinceLastWriteMs };
      }
      // keepalive due → fall through and re-assert the identical value.
      isKeepalive = true;
    }
    // A real write (changed value or keepalive) resets this target's skip throttle.
    if (state.schedule._lastSkipKey) delete state.schedule._lastSkipKey[target];
    // === end T-0002 keepalive ===============================================

    // Schreibtor (D.1 #1): der Modbus-, MQTT- bzw. HTTP-Abhol-Write geht über submitInverter am Gerät `inverter` —
    // derselbe Transport-Aufruf (Argumente, Rückgabe, Fehler) wie bisher, alle Prüfungen oben laufen vorher und
    // entscheiden wie heute. Der Sungrow-EMS (emulate) schreibt über seinen eigenen Torweg (Pfad 6).
    const ctlClass = controlTargetAction(source, { paused: ctlPaused, oneShot, keepalive: isKeepalive });
    const submitControlWrite = (fn, args) => submitInverter(ctlRun, cfg, {
      point: target, value, source, kind: ctlClass.kind, action: ctlClass.action, fn, args,
    });
    let emsFailure = false;
    let emsReadError = false;
    let emsReleasePending = false;
    let emsDeferred = false;
    const writeSentMono = monoNow(); // A24: Absendezeit monoton (Rücklese-Prüfung MQTT, readPointSince)
    if (target === 'gridSetpointW') gridSetpointInFlight += 1;
    try {
      let encoded, words, fc;
      if (conf.emulate != null) {
        // Nachgebildeter Sollwert (Sungrow-EMS, T-0422): alle Tore oben sind
        // durchlaufen; der Aktuator setzt Modus/Befehl/Leistung mit Rücklesen
        // und führt im 5-s-Takt nach (tick).
        const actName = registryEmulate(conf);
        if (actName && !batteryActuators.supports(actName)) throw new Error(`unsupported emulate: ${conf.emulate}`);
        if (!actName && target !== 'gridSetpointW') throw new Error(`unsupported emulate: ${conf.emulate}`);
        // Registry-Aktuator: „Akku halten“ (eos_grid_hold) holt nur die Last aus dem Netz, nie Akku-Ladung — wie beim
        // Sungrow-EMS (NO_GRID_CHARGE_SOURCES) geht das als noGridCharge an den Regler.
        const r = actName
          ? await batteryActuators.applySetpoint(actName, target, value, source, {
            noGridCharge: noGridChargeForActuator || source === 'eos_grid_hold', releaseForFloor: releaseForFloorForActuator,
          })
          : await sungrowEms.applySetpoint(value, source, { noGridCharge: noGridChargeForActuator, releaseForFloor: releaseForFloorForActuator, eosGridCharge: eosCharge });
        if (!r?.ok) {
          emsFailure = r?.blocked !== true;
          // Reiner Kontroll-Lesefehler (nichts geschrieben): der Aktuator hat schon sungrow_ems_read_error
          // gemeldet — kein (irreführendes) control_write_error.
          emsReadError = r?.readError === true;
          // Option A (19.11.2026): manuelle Sungrow-Freigabe steht aus — nichts geschrieben, der Aktuator meldet
          // selbst (sungrow_ems_release_retry); ebenso kein control_write_error. Der Sollwert bleibt (emsFailure).
          emsReleasePending = r?.releasePending === true;
          // Eintritt zurückgestellt (Christin 21.11.2026): der Slave ist vor dem Eintritt des Masters nicht auf Stopp
          // bestätigt — nichts geschrieben, der Aktuator meldet selbst (sungrow_ems_entry_deferred beim ersten Mal, bei neuem Grund und dann alle 15 min).
          // Das Warten kann lange dauern (Notladung, Slave nicht erreichbar); ebenso kein control_write_error je
          // Auswertung. Der Sollwert bleibt (emsFailure).
          emsDeferred = r?.deferred === true;
          throw new Error(r?.error || (actName ? `${actName}_failed` : 'sungrow_ems_failed'));
        }
        lastEmsFlags = emsFlags;
        encoded = { raw: value, scaled: value, writeType: actName || 'sungrow-ems', wordOrder: 'n/a' };
        words = [value];
        fc = 0;
      } else if (transport.type === 'mqtt') {
        // MQTT: Engineering-Wert direkt schreiben (kein Register-Encoding)
        const mqttRes = await submitControlWrite('mqttWrite', [target, value]);
        // Ohne Broker (HTTP-Push-Eingang, z. B. Loxone) geht nichts über MQTT:
        // der Sollwert liegt im Zustand und wird per GET /api/integration/loxone
        // abgeholt. Das Steuer-Log nannte trotzdem „mqtt“ (Feldfall BIGGE 2026-10-16).
        encoded = { raw: value, scaled: value, writeType: mqttRes?.pushOnly ? 'http_pickup' : 'mqtt', wordOrder: 'n/a' };
        words = [value];
        fc = 0;
      } else {
        // Modbus: Wert in Register-Format kodieren
        encoded = toRawForWrite(value, writeConfFor(target, conf));
        words = Array.isArray(encoded.words) && encoded.words.length ? encoded.words : [encoded.raw];
        fc = Number(conf.fc || (words.length > 1 ? 16 : 6));

        if (fc === 6) {
          if (words.length !== 1) throw new Error(`fc6 only supports one register, got ${words.length}`);
          await submitControlWrite('mbWriteSingle', [{ host: conf.host, port: conf.port, unitId: conf.unitId, address: conf.address, value: words[0], timeoutMs: conf.timeoutMs }]);
        } else if (fc === 16) {
          await submitControlWrite('mbWriteMultiple', [{ host: conf.host, port: conf.port, unitId: conf.unitId, address: conf.address, values: words, timeoutMs: conf.timeoutMs }]);
        } else {
          throw new Error(`unsupported write fc: ${fc}`);
        }
      }

      state.schedule.lastWrite[target] = {
        value,
        source,
        raw: encoded.raw,
        words,
        scaled: encoded.scaled,
        writeType: encoded.writeType,
        fc,
        address: conf.address,
        at: Date.now(),
        keepalive: isKeepalive,
        ...originMark
      };
      // A24: `at` (Wanduhr) bekommt die monotone Zeit nach dem Write — Reihenfolge „Messwert nach dem Schreiben“
      // (Übergabe am Entlade-Boden, Entlade-Wächter); die Absendezeit nur für die eigene Rücklese-Prüfung.
      stampMono(state.schedule.lastWrite[target], 'at');
      lastWriteSentMono.set(state.schedule.lastWrite[target], writeSentMono);
      state.schedule.active[target] = { value, source, at: Date.now(), keepalive: isKeepalive, ...originMark };
      stampMono(state.schedule.active[target], 'at');
      // T-VERIFY: Read-after-Write-Verifikation planen (non-blocking, Flag-gated,
      // keine Keepalives — die re-asserten ohnehin denselben Wert zyklisch).
      // Der Sungrow-Aktuator liest selbst zurück (Register 13050–13052).
      if (conf.emulate == null) maybeScheduleWriteVerify(target, conf, cfg, { isKeepalive });
      // Real writes (value changed) are always surfaced. Keepalive re-writes
      // (identical value re-asserted every controlKeepaliveMs — ~5 s for the
      // volatile reg-2716 setpoint) used to flood the /api/log ring with one
      // identical line per cycle. Aggregate them: at most ONE `control_keepalive`
      // summary per target per KEEPALIVE_LOG_THROTTLE_MS, carrying the suppressed
      // count. The hardware write above + DB telemetry below still run every
      // cycle — only the in-memory operator log is thinned.
      const writeFields = {
        target, value,
        raw: encoded.raw, words, scaled: encoded.scaled,
        writeType: encoded.writeType, wordOrder: encoded.wordOrder,
        fc, address: conf.address, source
      };
      if (!isKeepalive) {
        pushLog('control_write', { ...writeFields, keepalive: false });
        if (state.schedule._kaAgg) delete state.schedule._kaAgg[target];
      } else {
        const agg = (state.schedule._kaAgg || (state.schedule._kaAgg = {}));
        const a = agg[target] || (agg[target] = { count: 0, lastLogAt: Date.now(), value });
        if (Number(a.value) !== Number(value)) { a.count = 0; a.lastLogAt = Date.now(); a.value = value; }
        a.count += 1;
        if (Date.now() - (a.lastLogAt || 0) >= KEEPALIVE_LOG_THROTTLE_MS) {
          pushLog('control_keepalive', { ...writeFields, keepalive: true, count: a.count, throttleMs: KEEPALIVE_LOG_THROTTLE_MS });
          a.count = 0;
          a.lastLogAt = Date.now();
        }
      }
      telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
        eventType: 'control_write',
        target,
        valueNum: Number(value),
        reason: source,
        source: source.includes('optimization') ? 'optimizer' : 'runtime',
        meta: {
          raw: encoded.raw,
          words,
          scaled: encoded.scaled,
          writeType: encoded.writeType,
          fc,
          address: conf.address
        }
      }));
      return { ok: true, raw: encoded.raw, words, scaled: encoded.scaled, writeType: encoded.writeType, wordOrder: encoded.wordOrder, fc, address: conf.address, keepalive: isKeepalive };
    } catch (e) {
      // Reiner Sungrow-Kontroll-Lesefehler: schon als sungrow_ems_read_error gemeldet, nichts geschrieben →
      // kein control_write_error (wäre irreführend).
      if (!emsReadError && !emsReleasePending && !emsDeferred) {
        pushLog('control_write_error', { target, value, source, error: e.message });
        telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
          eventType: 'control_write_error',
          target,
          valueNum: Number.isFinite(Number(value)) ? Number(value) : null,
          reason: source,
          source: 'runtime',
          meta: { error: e.message }
        }));
      }
      return { ok: false, error: e.message, ...(emsFailure ? { emsFailure: true } : {}), ...(emsReadError ? { readError: true } : {}) };
    } finally {
      if (target === 'gridSetpointW') gridSetpointInFlight -= 1;
    }
  }

  // === Peak Shaving, Hebel 2: Akku-Sperre bei Bezugsspitze aufheben ==========
  // (GitHub #28, services/peak-shaving dischargeStep). Steht die Entladung auf 0
  // (Victron 2704) und liegt der gemessene Bezug über der Grenze, gibt DVhub den
  // Überschuss frei; fällt der Bedarf mit Hysterese, wird die Sperre (0)
  // zurückgeschrieben. Alle Writes gehen durch applyControlTarget — Not-Halt,
  // Grenzwerte und der T-0075-Boden gelten also auch hier.
  // Die Freigabe überlebt einen Neustart im GX (2704 ist ein gespeicherter Wert)
  // — deshalb ein Merker auf der Platte (ctx.peakShavingLiftPath), damit der
  // nächste Prozess die Sperre zurückschreibt statt sie zu vergessen.
  function persistPeakShavingLift(d) {
    if (!ctx.peakShavingLiftPath) return;
    try {
      if (d?.phase === 'lifted') {
        atomicWriteControlState(ctx.peakShavingLiftPath, { liftedW: d.liftedW, since: d.since, lastWriteAt: d.lastWriteAt });
      } else {
        fs.rmSync(ctx.peakShavingLiftPath, { force: true });
      }
    } catch (e) {
      pushLog('peak_shaving_persist_error', { error: e?.message || String(e) }, 'warn');
    }
  }

  // Merker eines früheren Prozesses einmal beim Start laden (wie _dvSeqSaved).
  if (ctx.peakShavingLiftPath && state.ctrl && !state.ctrl._peakShaving?.discharge) {
    try {
      const saved = JSON.parse(fs.readFileSync(ctx.peakShavingLiftPath, 'utf8'));
      if (saved && Number(saved.liftedW) > 0) {
        (state.ctrl._peakShaving ??= {}).discharge = {
          // Ohne prevW/Taktnummer: nach dem Neustart zählt nur der freigegebene Wert als eigener.
          phase: 'lifted', liftedW: Number(saved.liftedW), prevW: null, since: Number(saved.since) || Date.now(),
          lastWriteAt: Number(saved.lastWriteAt) || 0, over: 0, under: 0
        };
        pushLog('peak_shaving_lift_restored', { liftedW: Number(saved.liftedW), since: Number(saved.since) || null }, 'warn');
      }
    } catch { /* kein Merker → nichts aufgehoben */ }
  }

  // 2704 selbst zurücklesen: der Poll-Punkt (seit 1.0.10 im Victron-Profil)
  // fehlt in eigenen Profilen und liest „unbegrenzt“ über Modbus als 0; ohne
  // eindeutige Rücklesung bliebe eine Sperre nach einem Neustart unbemerkt
  // und eine Änderung am GX würde überschrieben (Gegenprüfung eb2f1a26).
  // Nur, solange Peak Shaving aktiv ist oder eine Freigabe steht.
  function maxDischargeReadable(conf) {
    if (transport.type === 'mqtt') return typeof transport.readPoint === 'function';
    return typeof transport.mbRequest === 'function' && conf?.address != null;
  }

  // Wirksame Peak-Shaving-Werte für die beiden Victron-Hebel: mit dem Dienst
  // (server.js ctx.peakShaving) samt Viertelstunden-Budget (P1) — dann ist das
  // Regelziel im Budget-Modus die erlaubte Restleistung der Viertelstunde —,
  // ohne ihn (Tests, die den Evaluator allein bauen) wie bisher die Einstellung.
  // Nur der Victron-Hebel regelt hier; Profile mit eigenem Netz-Sollwert bzw.
  // Entladegrenze (Sungrow, MQTT) gehen über die Akku-Hilfe des
  // Netzanschluss-Wächters, eingebaute Funktionen über services/peak-shaving/
  // builtin.js (P5) — für diese Hebel sind beide Victron-Wege aus.
  function peakShavingControl(cfg) {
    let r;
    try {
      if (typeof ctx.peakShaving?.control === 'function') r = ctx.peakShaving.control(cfg);
    } catch (e) {
      pushLog('peak_shaving_error', { phase: 'control', error: e?.message || String(e) }, 'warn');
    }
    r ??= resolvePeakShaving(cfg);
    return r.active && r.lever !== 'victron' ? { ...r, active: false, reason: 'lever_not_victron' } : r;
  }

  // Eingebaute Peak-Shaving-Funktion des Wechselrichters (P5, ungetestet, nur mit
  // Schalter): schreibt nur über das Tor, nur die Profilpunkte peakShavingBuiltin.
  const peakShavingBuiltin = ctx.peakShavingBuiltinActuator || createBuiltinPeakShaving({
    state, getCfg, transport, gate: writeGate, pushLog,
    deviceWriteGate: (c) => deviceWriteGate(c),
    targetW: (c) => (typeof ctx.peakShaving?.eosTargetW === 'function' ? ctx.peakShaving.eosTargetW(c) : resolvePeakShaving(c).targetW),
    statePath: ctx.peakShavingBuiltinPath || null
  });

  let peakShavingTickNo = 0;
  // Victron: zuerst 2720 (int32, W) — dort ist −1 (unbegrenzt) eindeutig, 2704
  // rundet es auf 0 (wie der Entlade-Wächter). Nur „Register/Funktion
  // unbekannt“ (Exception 1/2, Venus < 3.50) schaltet dauerhaft auf 2704 um;
  // eine 0 von dort ist mehrdeutig (ambiguousZero).
  let peakShavingNo2720 = false;
  async function readMaxDischargeForPeakShaving(conf) {
    const psState = (state.ctrl._peakShaving ??= {});
    try {
      let value;
      let ambiguousZero = false;
      if (transport.type === 'mqtt') {
        value = Number((await transport.readPoint('maxDischargeW'))?.mqttValue);
      } else {
        const target = { fc: 3, host: conf.host, port: conf.port, unitId: conf.unitId, timeoutMs: conf.timeoutMs };
        let done = false;
        if (Number(conf.address) === MAX_DISCHARGE_INT16_ADDR && !peakShavingNo2720) {
          try {
            const regs = await transport.mbRequest({ ...target, address: MAX_DISCHARGE_INT32_ADDR, quantity: 2 });
            if (!Array.isArray(regs) || regs.length < 2 || !regs.slice(0, 2).every((w) => Number.isFinite(Number(w)))) {
              throw new Error('2720: unvollständige Antwort');
            }
            const raw = (((Number(regs[0]) & 0xffff) << 16) | (Number(regs[1]) & 0xffff)) | 0;
            value = raw < 0 ? -1 : raw;
            done = true;
          } catch (e) {
            if (/^modbus exception (1|2)\b/.test(String(e?.message))) peakShavingNo2720 = true;
            else throw e;
          }
        }
        if (!done) {
          const regs = await transport.mbRequest({ ...target, address: conf.address, quantity: 1 });
          value = decodeMaxDischargeRaw(regs?.[0], conf);
          ambiguousZero = Number(conf.address) === MAX_DISCHARGE_INT16_ADDR && (Number(regs?.[0]) & 0xffff) === 0;
        }
      }
      if (value == null || !Number.isFinite(value)) throw new Error('Entladegrenze: kein gültiger Wert');
      psState.readback = { value, at: Date.now(), tick: peakShavingTickNo, error: null, ambiguousZero };
      stampMono(psState.readback, 'at');
    } catch (e) {
      psState.readback = { ...(psState.readback || { value: null, at: 0 }), error: e?.message || String(e) };
    }
  }

  async function peakShavingDischargeTick() {
    const cfg = getCfg();
    // Schreibziel 2704 aus ist ein zweiter Aus-Schalter: auch hier gilt eine
    // gemeldete gescheiterte Freigabe als erledigt (Gegenprüfung 8364e407, P3).
    if (!cfg.controlWrite?.maxDischargeW?.enabled) {
      const idle = state.ctrl._peakShaving?.discharge;
      if (idle) Object.assign(idle, { over: 0, quiet: 0, writeIssue: null });
      return;
    }
    const ps = peakShavingControl(cfg);
    // Aus und nichts aufgehoben → kein Zustand, kein Lesen, kein Write (bitgenau
    // wie vorher; auch nachdem eine Freigabe zurückgenommen ist — 563da829).
    if (!ps.active && state.ctrl._peakShaving?.discharge?.phase !== 'lifted') {
      const idle = state.ctrl._peakShaving?.discharge;
      if (idle) Object.assign(idle, { over: 0, quiet: 0, writeIssue: null });
      return;
    }
    const d = ((state.ctrl._peakShaving ??= {}).discharge ??= {
      phase: 'idle', liftedW: null, since: null, lastWriteAt: null, over: 0, under: 0
    });
    peakShavingTickNo += 1;
    const conf = cfg.controlWrite.maxDischargeW;
    const readbackSupported = maxDischargeReadable(conf);
    if (readbackSupported) await readMaxDischargeForPeakShaving(conf);
    const tel = peakShavingTelemetry(state, cfg, ps);
    const capW = Math.min(MAX_BATTERY_DISCHARGE_W, Math.max(1000, getPowerLimits(cfg).limits.inverterMaxPowerW));
    const act = dischargeStep(d, {
      ps, tel, known: knownMaxDischargeW(state, cfg), paused: state.ctrl.discretionaryWritesPaused === true, capW,
      lastWrite: state.schedule.lastWrite.maxDischargeW || null, readbackSupported
    });
    // Spitze vorbei (ohne stehende Freigabe ~30 s ruhig): ein gescheiterter
    // Write der nächsten Spitze wird wieder gemeldet. Ein einzelner ruhiger Takt
    // mitten in der Spitze zählt nicht (Gegenprüfung 8e991b49 / f8aa9c8b).
    d.quiet = (act.type === 'none' && d.phase === 'idle' && !d.over) ? (d.quiet || 0) + 1 : 0;
    if (d.quiet >= DISCHARGE_RELEASE_TICKS) d.writeIssue = null;
    if (act.type === 'none') return;
    if (act.type === 'superseded') {
      // A24: die monotone Zeit (known.mono) gilt nur in diesem Prozess — nicht ins Protokoll.
      const { mono: _knownMono, ...knownLog } = knownMaxDischargeW(state, cfg) || {};
      pushLog('peak_shaving_lift_superseded', { liftedW: d.liftedW, known: Object.keys(knownLog).length ? knownLog : null });
      // Steht im Gerät nicht mehr DVhubs Wert, ist der eigene lastWrite kein
      // Abbild des Geräts mehr — sonst übersprünge eine Neu-Freigabe mit
      // demselben Wert als „unverändert“ (Gegenprüfung af3319df, P2).
      if (String(state.schedule.lastWrite.maxDischargeW?.source || '').startsWith('peak_shaving')) {
        delete state.schedule.lastWrite.maxDischargeW;
      }
      Object.assign(d, { phase: 'idle', liftedW: null, prevW: null, since: null, lastWriteAt: null, over: 0, under: 0, waiting: null });
      persistPeakShavingLift(d);
      return;
    }
    if (act.type === 'restore') {
      const r = await applyControlTarget('maxDischargeW', 0, 'peak_shaving_restore');
      if (r.ok) {
        pushLog('peak_shaving_discharge_restore', { reason: act.reason, liftedW: d.liftedW, importW: tel.importW });
        Object.assign(d, { phase: 'idle', liftedW: null, prevW: null, since: null, lastWriteAt: null, over: 0, under: 0, restoreError: null, waiting: null });
        persistPeakShavingLift(d);
      } else if (d.restoreError !== r.error) {
        d.restoreError = r.error;
        pushLog('peak_shaving_restore_failed', { reason: act.reason, error: r.error }, 'warn');
      }
      return;
    }
    // lift / raise. Zeigt die Rücklesung etwas anderes als DVhubs letzter Write
    // (gleich welcher Quelle), bildet lastWrite das Gerät nicht mehr ab — sonst
    // liefe ein gleicher Wert in den „unverändert“-Kurzschluss (9cb277fc, P3).
    const knownNow = knownMaxDischargeW(state, cfg);
    const lwBefore = state.schedule.lastWrite.maxDischargeW;
    if (lwBefore && (knownNow?.from === 'own_readback' || knownNow?.from === 'readback')
        && Number(lwBefore.value) !== knownNow.value) {
      delete state.schedule.lastWrite.maxDischargeW;
    }
    const r = await applyControlTarget('maxDischargeW', act.valueW, 'peak_shaving');
    const lw = state.schedule.lastWrite.maxDischargeW;
    if (!r.ok || r.skipped || !lw || Number(lw.value) !== act.valueW || lw.source !== 'peak_shaving') {
      const key = `${act.type}|${r.error || (r.skipped ? 'skipped' : 'not_written')}`;
      if (d.writeIssue !== key) {
        d.writeIssue = key;
        pushLog('peak_shaving_lift_not_written', { type: act.type, valueW: act.valueW, error: r.error || null, skipped: !!r.skipped, blocked: !!r.blocked }, 'warn');
      }
      return;
    }
    d.writeIssue = null;
    const now = Date.now();
    if (act.type === 'lift') {
      Object.assign(d, { phase: 'lifted', liftedW: act.valueW, prevW: 0, since: now, lastWriteAt: now, lastWriteTick: peakShavingTickNo, over: 0, under: 0, waiting: null });
      stampMono(d, 'lastWriteAt'); // A24: Reihenfolge Poll-Lesung ↔ eigener Write monoton (superseded)
      pushLog('peak_shaving_discharge_release', {
        liftedW: act.valueW, importW: tel.importW, limitW: ps.limitW, targetW: ps.targetW, soc: tel.soc
      });
    } else {
      Object.assign(d, { prevW: d.liftedW, liftedW: act.valueW, lastWriteAt: now, lastWriteTick: peakShavingTickNo });
      stampMono(d, 'lastWriteAt');
      pushLog('peak_shaving_discharge_raise', { liftedW: act.valueW, importW: tel.importW, limitW: ps.limitW });
    }
    persistPeakShavingLift(d);
  }
  // === end Peak Shaving Hebel 2 ===============================================

  async function evaluateSchedule() {
    const cfg = getCfg();
    const now = Date.now();
    // Gescheitertes Speichern der saveBefore-Sicherung im regulären Takt nachholen:
    // bei gleichbleibender Grenze/Sperre kommt sonst kein weiterer Sequenz-Aufruf
    // (Gegenprüfung 50e9df84).
    if (state.ctrl._dvSeqSavedPending) persistDvSeqSaved();
    ctx.retryFailedRuleSave?.(); // ebenso gescheitertes Speichern der Regeln
    const nowMin = localMinutesOfDay(new Date(now), cfg.schedule.timezone);

    // Purge optimizer rules that violate current config.
    // - optimizer disabled: remove ALL optimizer rules
    // - optimizer enabled, Netzladen nicht freigegeben: remove positive gridSetpointW rules. EOS braucht dieselbe
    //   Freigabe wie beim Planen (isGridChargeLicensed: Schalter UND MiSpeL-Option, Netzspeicher oder bewusst ohne),
    //   der eingebaute Planer wie bisher allowGridCharge. Damit endet auch ein laufendes Netzladen im nächsten Takt.
    // - optimizer enabled but allowGridDischarge=false: remove negative gridSetpointW rules (Netzentladung)
    const optimizerEnabled = cfg.optimizer?.enabled ?? false;
    const allowGridCharge = cfg.optimizer?.allowGridCharge ?? false;
    const allowGridDischarge = cfg.optimizer?.allowGridDischarge ?? false;
    {
      const before = state.schedule.rules.length;
      let chargeRemoved = false;
      let expiredRemoved = 0;
      state.schedule.rules = state.schedule.rules.filter(r => {
        if (r.source !== 'forecast_optimizer') return true; // keep non-optimizer rules
        if (!optimizerEnabled) return false; // optimizer off → purge all
        // Wiederhergestellte EOS-Regel, deren Plan abgelaufen ist. Eine ruhende (Uhr steht noch vor planAt) bleibt.
        const age = planRuleAgeState(r, eosPlanKeepMs(cfg), now);
        if (age === 'expired' || age === 'unknown') { expiredRemoved += 1; return false; }
        if (r.target === 'gridSetpointW') {
          const val = Number(r.value);
          // Punkt 1: positive Optimizer-Regeln bei Sungrow nicht pauschal entfernen — sie laufen durchs
          // Netzlade-Tor und werden auf die Hauslast gedeckelt. Nur Victron entfernt weiter.
          if (!planRuleGridChargeOk(r, cfg)) { chargeRemoved = true; return false; }   // Netzladen nicht freigegeben
          if (val < 0 && !allowGridDischarge) return false; // Netzentladung verboten
        }
        return true;
      });
      const removed = before - state.schedule.rules.length - expiredRemoved;
      if (expiredRemoved > 0) {
        pushLog('optimizer_rules_expired', { removed: expiredRemoved, keepHours: eosPlanKeepMs(cfg) / 3_600_000 });
        persistConfig();
      }
      if (removed > 0) {
        const reason = !optimizerEnabled ? 'optimizer_disabled'
          : !allowGridCharge && !allowGridDischarge ? 'grid_charge_and_discharge_blocked'
          : !allowGridCharge ? 'grid_charge_blocked'
          // Schalter an, aber die MiSpeL-Freigabe für EOS-Netzladen fehlt (isGridChargeLicensed).
          : chargeRemoved ? 'grid_charge_not_released' : 'grid_discharge_blocked';
        pushLog('optimizer_rules_purged', { removed, reason });
        persistConfig();
      }
    }

    await ctx.regenerateSmallMarketAutomationRules({ now });
    state.schedule.lastEvalAt = now;

    // T-0075: stale SoC telemetry latches active stop-SoC rules off (fail-safe),
    // keyed on soc's per-field success timestamp — not the frozen value.
    const stopSocStale = victronFieldStale(state, 'soc', Number(cfg.victron?.telemetryMaxAgeMs ?? 90000));
    // M1-Geist (Christin 16.11.): die Zeitplan-SoC-Bedingung gegen den ECHTEN SoC prüfen.
    // planningSocPct rechnet bei Sungrow den fensterrelativen gemeldeten Wert in echt um (konsistent
    // mit Anzeige/Boden/EOS); für Victron und andere ist es der normale SoC → kein Verhaltenswechsel.
    // Ohne gelesenes Gerätefenster Rückfall auf den gemeldeten Wert (rückwärtskompatibel).
    const stopSocValueRaw = planningSocPct(ctx);
    const stopSocValue = Number.isFinite(Number(stopSocValueRaw)) ? stopSocValueRaw : state.victron.soc;
    const stopSocDisable = autoDisableStopSocScheduleRules({
      rules: state.schedule.rules,
      nowMin,
      batterySocPct: stopSocValue,
      socStale: stopSocStale
    });
    if (stopSocDisable.changed) {
      state.schedule.rules = stopSocDisable.rules;
      for (const ruleId of stopSocDisable.disabledRuleIds) {
        pushLog('schedule_stop_soc_reached', {
          id: ruleId, target: 'gridSetpointW', soc: stopSocValue,
          reason: stopSocStale ? 'soc_stale' : 'below_stop_soc'
        });
      }
      persistConfig();
    }

    const npp = cfg.dvControl?.negativePriceProtection;
    const priceNow = ctx.epexNowNext()?.current;
    // Feldtest „Negativpreis-Abregelung testen (X min)" (services/curtailment-
    // test.js): ein selbst-ablaufendes Lease macht priceNegative im Regeltakt
    // wahr — GENAU derselbe Ernstfallpfad wie § 51 bei echt negativem Preis
    // (Sollwert-Puffer + feedExcessDcPv-Sperre unten). Läuft das Lease ab
    // (Date.now() >= until), fällt der Test von selbst weg und gibt frei. Ablauf monoton über den Dienst (A23 b,
    // isActive); ohne Dienst wie bisher gegen die Wanduhr.
    const curtailTest = state.ctrl.curtailmentTest;
    const negativePriceTest = curtailTest?.active === true
      && curtailTest.mode === 'negativePrice'
      && (typeof ctx.curtailmentTest?.isActive === 'function' ? ctx.curtailmentTest.isActive() : Date.now() < curtailTest.until);
    const priceNegative = negativePriceTest || (npp?.enabled && priceNow && Number(priceNow.ct_kwh) < 0);

    // --- DC Export Mode: dynamischer Grid Setpoint = -(DC-PV - Puffer) ---
    // Nur fuer DC-gekoppelte PV (MPPT auf DC-Seite). Setzt den Grid Setpoint
    // so, dass der Multi die gesamte DC-PV-Produktion einspeist.
    // Netto-Batteriestrom bleibt bei ca. 0A.
    //
    // dcExportMode: NUR aktiv wenn eine Schedule-Regel target='dcExportMode', value=1 matcht.
    // Config-Flags (enabled, priceThresholdCtKwh) werden nur als Parameter genutzt,
    // nicht zur Aktivierung. Ohne aktive Schedule-Regel bleibt dcExportMode AUS.
    const dcScheduleRule = state.schedule.rules.find(r => dcExportRuleActive(r, nowMin, now, cfg));
    let dcExportActive = dcScheduleRule != null && Number(dcScheduleRule.value) === 1;
    // „100 % Einspeisung“ führt den Netz-Sollwert nur mit PV und ohne Preis-Pause (Codex-Vorabprüfung 29.11., P1).
    let dcExportDrives = false;
    // SOC-Sicherung: Wenn Akku unter Ziel-SOC UND weniger als X Stunden bis Abend-Peak,
    // DC-Export deaktivieren damit der Akku noch laden kann.
    const dcTargetSoc = Number(cfg.dcExportMode?.targetSocPct ?? 90);
    const dcDeadlineHour = Number(cfg.dcExportMode?.chargeDeadlineHour ?? 17);
    const dcChargeGuardHours = Number(cfg.dcExportMode?.chargeGuardHours ?? 2);
    const currentSoc = Number(state.victron.soc ?? 0);
    // Review 2026-06-10 (B1): use the configured timezone, not process-local
    // time — on a UTC host getHours() shifted the charge-guard window by 2h.
    const currentHour = Math.floor(localMinutesOfDay(new Date(now), cfg.schedule.timezone) / 60);
    // Review 2026-06-10 (A1): the SoC guard exists so a MANUALLY scheduled
    // "100 % Einspeisung" still lets the battery charge before the evening
    // peak. EOS-planned dcExportMode slots (T-0124b, autoManaged) already
    // account for SoC/battery in the plan — guarding them only blocked
    // planned PV feed-in revenue on afternoons with SoC < targetSocPct.
    const dcGuardApplies = dcScheduleRule?.autoManaged !== true;
    if (dcExportActive && dcGuardApplies && currentSoc < dcTargetSoc && currentHour >= (dcDeadlineHour - dcChargeGuardHours)) {
      // Weniger als chargeGuardHours Stunden bis Deadline und SOC noch nicht erreicht -> laden lassen
      dcExportActive = false;
      if (!state.ctrl._dcSocGuardLogged) {
        pushLog('dc_export_soc_guard', { currentSoc, dcTargetSoc, dcDeadlineHour, currentHour });
        state.ctrl._dcSocGuardLogged = true;
      }
    } else {
      state.ctrl._dcSocGuardLogged = false;
    }
    if (dcExportActive) {
      // Negativpreis-Schutz: bei Preis < 0 ct/kWh Export pausieren (0 ct/kWh = weiter exportieren)
      const currentPrice = priceNow ? Number(priceNow.ct_kwh) : null;
      const priceBlocked = currentPrice !== null && currentPrice < 0;

      if (priceBlocked) {
        // Export pausiert wegen negativem Preis -- kein Setpoint schreiben
        if (!state.ctrl._dcExportPriceBlockLogged) {
          pushLog('pv_export_price_blocked', { currentPrice });
          state.ctrl._dcExportPriceBlockLogged = true;
        }
      } else {
        state.ctrl._dcExportPriceBlockLogged = false;
        const pvW = Math.max(0, Number(state.victron.pvTotalW || state.victron.pvPowerW || 0));
        const bufferW = Number(cfg.dcExportMode?.bufferW ?? 100);
        // T-0124c (operator 2026-06-09): subtract the LIVE house consumption so we
        // export only the REAL surplus (PV − Haus − Puffer). selfConsumptionW = live
        // total AC house load (Victron Ac/Consumption L1..L3). This keeps the
        // battery net ~0 A — exactly what the "100 % Einspeisung" tooltip promises
        // AND what EOS plans for a pure PV-surplus slot (so a live PV dip lowers the
        // export instead of draining the battery). Toggle: dcExportMode.subtractHouseLoad
        // (default ON). With it OFF the legacy "export all PV minus buffer" applies.
        const subtractLoad = cfg.dcExportMode?.subtractHouseLoad !== false;
        const liveLoadW = subtractLoad ? Math.max(0, Number(state.victron.selfConsumptionW || 0)) : 0;
        // T-CURTAIL-CHARGE (Christin 2026-06-25): the EOS plan may want the battery
        // to CHARGE in this surplus slot (carried on the dcExportMode rule). Reserve
        // that charge BEFORE exporting, so "100 % Einspeisung" feeds in only the real
        // surplus above the charge instead of exporting the power EOS wanted to store.
        const planChargeReserveW = Math.max(0, Number(dcScheduleRule?.chargeReserveW) || 0);
        // T-LIVESOC-RESERVE (Variante B, Christin 2026-07-22): the plan-derived
        // reserve trusts the EOS SoC trajectory — which drifts (30.06. + 21.07.:
        // export started while the real battery lagged the model, full charge
        // 25-45 min late). With the flag ON and a plan SoC target on the rule,
        // re-derive the reserve from the LIVE SoC every cycle:
        //   reserveW = (targetSoc − liveSoc) × capacityWh / slotHours
        // Self-correcting both ways: battery behind plan ⇒ reserve rises, export
        // is curtailed until it catches up; battery ahead ⇒ reserve drops to 0
        // and the export starts earlier. Clamped to [0, maxChargeW]. Any missing
        // input (flag off, no target on rule, no live SoC, no capacity) falls
        // back to the plan value — worst case is exactly today's behaviour.
        let chargeReserveW = planChargeReserveW;
        {
          const lsCfg = cfg.optimizer?.liveSocChargeReserve;
          const targetSocPct = Number(dcScheduleRule?.targetSocPct);
          // Zweite GX: EOS plant targetSocPct fuer beide Akkus → gemeinsamer
          // Ladestand, gemeinsame Kapazitaet und Ladeleistung (multi-gx/planning).
          const planCfg = planningCfg(ctx, cfg);
          const liveSocPct = Number(planningSocPct(ctx));
          const capWh = Number(planCfg.optimizer?.batteryCapacityWh) || 0;
          if (lsCfg?.enabled === true && Number.isFinite(targetSocPct)
              && Number.isFinite(liveSocPct) && liveSocPct >= 0 && capWh > 0) {
            const slotMs = (Number(dcScheduleRule.slotEndTs) || 0) - (Number(dcScheduleRule.slotTs) || 0);
            const slotH = slotMs > 0 ? Math.max(0.25 / 3, slotMs / 3600000) : 0.25;
            let liveReserveW = Math.round(((targetSocPct - liveSocPct) / 100) * capWh / slotH);
            if (liveReserveW < 0) liveReserveW = 0;
            const maxChargeW = Number(planCfg.optimizer?.maxChargeW) || 0;
            if (maxChargeW > 0 && liveReserveW > maxChargeW) liveReserveW = maxChargeW;
            chargeReserveW = liveReserveW;
            // Log once per slot when the live correction deviates notably from
            // the plan — the field-test evidence trail.
            const logDeltaW = Number(lsCfg.logDeltaW) > 0 ? Number(lsCfg.logDeltaW) : 1000;
            const slotKey = String(dcScheduleRule.slotTs || dcScheduleRule.id || '');
            if (Math.abs(liveReserveW - planChargeReserveW) >= logDeltaW
                && state.ctrl._liveSocReserveSlotLogged !== slotKey) {
              pushLog('live_soc_charge_reserve', {
                targetSocPct, liveSocPct, planChargeReserveW, liveReserveW,
                slotH: Math.round(slotH * 100) / 100, capWh,
              });
              state.ctrl._liveSocReserveSlotLogged = slotKey;
            }
          }
        }
        // Batterie-Effizienz-Aufschlag (Christin 2026-06-26): bei VOLLeinspeisung
        // deckt der Eigenverbrauch-Abzug (liveLoadW) zwar die AC-Last, aber der
        // Akku-Beitrag zum Eigenverbrauch geht über die DC-AC-Wandlung — diese
        // Verluste ziehen real weiter Leistung aus dem Akku, sodass er trotzdem
        // langsam entlädt. Der Verlust skaliert mit dem Verbrauch (Christin: „je
        // nach Verbrauch höher/niedriger"), daher DYNAMISCH = Hausverbrauch ×
        // (1 − Wirkungsgrad), nicht fest. Diesen Aufschlag zusätzlich vom Export
        // zurückhalten, damit PV den Akku-Beitrag mitdeckt und der Netto-Akkustrom
        // wirklich ~0 bleibt. NUR bei Volleinspeisung (kein chargeReserve) — bei
        // Teileinspeisung lädt der Akku ohnehin. Greift nur mit aktivem Hausver-
        // brauch-Abzug (sonst liveLoadW=0 ⇒ Aufschlag 0). Knopf: batteryEfficiencyPct.
        const battEffPct = Number(cfg.dcExportMode?.batteryEfficiencyPct ?? 92);
        const battEffLossFrac = Math.min(1, Math.max(0, (100 - battEffPct) / 100));
        const battEffSurchargeW = (subtractLoad && chargeReserveW === 0)
          ? Math.round(liveLoadW * battEffLossFrac)
          : 0;
        const reserveW = liveLoadW + bufferW + chargeReserveW + battEffSurchargeW;
        if (pvW > 50) {
          dcExportDrives = true;
          // Negativer Setpoint = Einspeisung. Export = PV − Hausverbrauch − Puffer,
          // nie negativ (kein erzwungener Import / Akku-Entladen wenn PV < Last).
          const exportW = Math.round(-Math.max(0, pvW - reserveW));
          const prev = state.schedule.active.gridSetpointW;
          const prevVal = prev?.value;
          // Nur schreiben wenn sich der Wert merklich aendert (>50W Differenz) oder alle 60s
          // — oder wenn kein geschriebener Sollwert gemerkt ist: Fortsetzen nach
          // dem Not-Halt vergisst ihn (der Not-Halt schreibt den Netz-Sollwert seit
          // 10.11.2026 nicht), dann fehlte dem Keepalive unten der Wert und 2716
          // liefe bis zur 60-s-Drossel ab (Codex d9927d73, P2).
          const timeSinceLastWrite = now - (state.ctrl._dcExportLastWriteAt || 0);
          const noHeldWrite = state.schedule.lastWrite?.gridSetpointW?.value == null;
          if (prevVal == null || noHeldWrite || Math.abs(exportW - prevVal) > 50 || timeSinceLastWrite > 60000) {
            await applyControlTarget('gridSetpointW', exportW, 'dc_export_mode', planOrigin(dcScheduleRule));
            state.ctrl._dcExportLastWriteAt = now;
            if (!state.ctrl._dcExportLogged) {
              pushLog('dc_export_mode_active', { pvW, exportW, bufferW, liveLoadW, chargeReserveW, battEffSurchargeW, subtractLoad, currentPrice });
              state.ctrl._dcExportLogged = true;
            }
          } else {
            // Review Regelung 25.10.: Die 50-W/60-s-Drossel übersprang den
            // Keepalive der normalen Schleife (die bei dcExport `continue`t).
            // Reg 2716 ist flüchtig (Passthru nach 60 s) — den zuletzt
            // geschriebenen Wert deshalb im Keepalive-Takt neu bestätigen;
            // applyControlTarget hält ihn sonst (unchanged → kein Write). Ohne
            // Keepalive (0) bleibt alles wie bisher: kein Aufruf.
            const kaMs = Number(cfg.controlWrite?.gridSetpointW?.keepaliveMs
              ?? cfg.schedule?.controlKeepaliveMs ?? 0);
            const held = state.schedule.lastWrite?.gridSetpointW?.value;
            if (kaMs > 0 && held != null && Number.isFinite(Number(held))) {
              await applyControlTarget('gridSetpointW', Number(held), 'dc_export_mode', planOrigin(dcScheduleRule));
            }
          }
        } else {
          // Kein PV: Zurueck zum Default Setpoint
          if (state.ctrl._dcExportLogged) {
            pushLog('dc_export_mode_idle', { pvW });
            state.ctrl._dcExportLogged = false;
          }
        }
      }
    } else if (state.ctrl._dcExportLogged) {
      pushLog('dc_export_mode_off', {});
      state.ctrl._dcExportLogged = false;
    }

    // Akku-1-Sperre fuer die Einspeisung aus Akku 2 schreiben, beenden oder
    // zuruecknehmen — vor den Sollwerten, damit ein Ende sofort wieder den
    // normalen Boden bekommt. Ein Fehler hier darf den Takt nie abbrechen.
    try { await floorHandoff.maintain(applyControlTarget); } catch (e) {
      pushLog('multi_gx_handoff_error', { error: e?.message || String(e) }, 'error');
    }

    // Halte-Signal für den Entlade-Wächter (services/setpoint-follow-watchdog.js):
    // der Halte-Zweig unten merkt sich den Halte-Wert; bestätigt wird er nur, wenn
    // er auch geschrieben wurde — mit Quelle eos_grid_hold oder als Pin bei
    // negativem Preis (Akku soll dabei ebenfalls stehen). Ersetzt ein anderer
    // Pfad den Wert (§14a, Exportmodus, Not-Halt, gescheiterter Write), bleibt
    // es null (Gegenprüfung 01f4558b). Nach der Schleife ersetzt es das Signal
    // des letzten Takts.
    let eosGridHoldThisTick = null;
    let eosGridHoldConfirmed = null;
    for (const target of ['gridSetpointW', 'chargeCurrentA']) {
      const eff = effectiveTargetValue(target);
      // EOS-Schwelle VOR dem Schreiben anmelden bzw. freigeben, damit die Decke
      // des positiven Sollwerts schon für diesen Takt gilt. Fehler hier dürfen
      // den Takt nie abbrechen.
      if (target === 'gridSetpointW') {
        try { eosThreshold.tick(eff.value == null ? null : eff.rule); } catch (e) {
          pushLog('eos_threshold_error', { error: e?.message || String(e) }, 'warn');
        }
      }
      // §14a nach Bedarf: ohne Ziel schreibt DVhub nichts — der GX kann einen
      // älteren Sollwert halten, der Bedarf ist also unbekannt (nicht 0).
      if (target === 'gridSetpointW' && eff.value == null) {
        state.ctrl.p14aBatteryWantW = null;
        // „100 % Einspeisung“ hält die Rücknahme nur auf, wenn ihr eigener Sollwert wirklich steht — nicht, wenn sie
        // nichts schreibt oder ihr Write gescheitert ist.
        const dcHolds = dcExportDrives && state.schedule.active?.gridSetpointW?.source === 'dc_export_mode';
        if (!dcHolds) await endInvalidPlanSetpoint();
      }
      if (eff.value == null) continue;
      // Vor jeder Umrechnung: Herkunft aus dem Plan. Damit prüft das Tor Freigabe und Planalter auch dann, wenn der
      // §14a-Deckel unten den Wert unter eigener Quelle schreibt.
      const origin = target === 'gridSetpointW' ? planOrigin(eff.rule) : {};

      // === T-0121/T-0122 EOS closed-loop export: live-PV recompute ============
      // For an EOS rule, re-derive the setpoint from MEASURED PV every cycle. Two
      // regimes, split on B (the deliberate Akku→Netz share held from the plan):
      //
      //   B > 0  — deliberate battery-export slot (evening arbitrage): dump B and
      //            ride the live PV surplus on top → gridSetpointW = -(B + livePV).
      //            (Christin's evening "PV oben drauf".)
      //
      //   B == 0 — charge / self-consumption slot: EOS wants to feed in ONLY the
      //            planned amount and charge the REST of the PV surplus into the
      //            battery. So export AT MOST the planned amount, PV-limited
      //            (min(plannedExport, livePV)): a PV dip lowers the export (no
      //            drain) and surplus PV EOS earmarked for the battery is NOT
      //            dumped to the grid. T-0122 fix for "voller PV ins Netz statt
      //            Akku laden".
      //
      // maxDischargeW (reg 2704) is DELIBERATELY left untouched: the operator owns
      // it manually (prod: 20000 = full battery for house+EV). The closed-loop must
      // not cap it — a low cap starves EV charging (the shortfall comes expensively
      // from the grid). Over-discharge protection comes from THIS 5 s recompute and,
      // on a stall, from reg 2716's ~10 s Passthru revert → safe self-consumption.
      // Runs BEFORE the guards so neg-price / SoC-floor act on the live
      // value. Internal-optimizer rules (no closedLoopExport) untouched.
      if (target === 'gridSetpointW'
          && eff.rule?.optimizer === 'eos'
          && eff.rule?.closedLoopExport
          && Number(eff.value) < 0) {
        const plannedExportW = Math.abs(Number(eff.value)); // EOS' planned net export for this slot
        // Netzstrom im Akku (grid-share.js): gesperrt → kein Akku-Anteil, nur
        // der Live-PV-Überschuss (applyControlTarget deckelt zusätzlich).
        const B = ctx.gridShare?.isLocked?.() === true ? 0 : Math.max(0, Number(eff.rule.batteryShareW) || 0);
        const pvW = Math.max(0, Number(state.victron.pvTotalW || state.victron.pvPowerW || 0));
        const loadW = Math.max(0, Number(state.victron.selfConsumptionW || 0));
        const livePvSurplusW = Math.max(0, pvW - loadW);
        // Review 2026-06-10 (A4): clamp B + live PV to the inverter's AC limit.
        // A setpoint above what the Multis can deliver forces them to max power
        // (not the setpoint) and leaves a grid-import residual that confuses
        // the closed-loop cascade. Gross bound (100 kW) is far too loose here.
        // Wechselrichter-Nennleistung aus der GUI, sonst der gemeinsame Standard
        // (10 kW) — derselbe Wert, mit dem EOS plant (vorher hier 29 kW).
        // Zweite GX: beide Wechselrichter zusammen (multi-gx/planning) — die
        // Hauptanlage faehrt das Netzziel, die zweite traegt ihren Anteil.
        const inverterCapW = Math.max(1000, getPowerLimits(planningCfg(ctx, cfg)).limits.inverterMaxPowerW);
        eff.value = B > 0
          ? -Math.round(Math.min(B + livePvSurplusW, inverterCapW)) // export slot: B + live PV, AC-capped
          : -Math.round(Math.min(plannedExportW, livePvSurplusW));  // charge slot: plan-capped, PV-limited
      }
      // === end T-0121/T-0122 EOS closed-loop ==================================

      // === EOS Akku halten (Christin 2026-09-23) ==============================
      // EOS plant Netzbezug und verbietet das Entladen: die Last soll aus dem
      // Netz kommen, der Akku stehen bleiben (Energie z. B. fuer den teuren
      // Abendverkauf aufsparen, E-Auto aus dem Netz laden). Netzbezug jeden Takt
      // = Live-Hauslast (inkl. Wallbox, sie haengt hinter dem Victron-Zaehler)
      // − Live-PV − Puffer. Weil der Bezug immer UNTER der Netto-Last bleibt,
      // laedt der Akku nie aus dem Netz; er deckt hoechstens den Puffer. Puffer
      // beim E-Auto groesser (1 kW): dessen Last springt, und 5 s Regeltakt
      // duerfen dann nicht in den Akku laden. Fehlen Live-Werte oder sind sie
      // alt → 0 (Eigenverbrauch wie ohne Regel).
      // Netzstrom-Sperre (grid-share.js): „Halten" läuft auch bei gesperrtem Netzstrom-Anteil nach Plan (Christin
      // 20.11.2026: „Netzstrom zuerst ins Haus, halten darf auch dann aktiv sein und muss nicht ausgesetzt werden,
      // halten macht ja genau das, deckt den Eigenverbrauch aus dem Netz“). Beim Halten kommt die Last aus dem Netz,
      // aus dem Akku fließt nichts ins Netz — die Sperre verbietet nur Akku→Netz und hat hier nichts zu verhindern.
      // Bis dahin setzte M8 (Feld 16.11.) „Halten" während der Sperre aus (Eigenverbrauch, damit der Netzstrom im
      // Haus verbraucht wird und die Sperre fällt); bei anteiliger Abbuchung stand sie trotzdem tagelang, und Halten
      // war so lange wirkungslos. Jetzt fällt die Sperre über die Zählregel „Netzstrom zuerst ins Haus“: sobald so viel
      // ins Haus entladen ist, wie Netzstrom im Akku steckt. EOS-Netzladen lief schon immer nach Plan (Feld Nebeling
      // 18./19.11.).
      if (target === 'gridSetpointW' && eff.rule?.optimizer === 'eos' && eff.rule?.closedLoopHold === true) {
        const marginW = eff.rule.evPlanned
          ? Math.max(0, Number(cfg.optimizer?.eosGridHoldEvMarginW ?? 1000))
          : Math.max(0, Number(cfg.optimizer?.eosGridHoldMarginW ?? 300));
        const nl = liveNetLoadHoldW(cfg, marginW);
        const known = nl.known;
        const holdW = nl.holdW;
        eff.value = holdW;
        eff.source = 'eos_grid_hold';
        eosGridHoldThisTick = { at: Date.now(), known, valueW: holdW, evPlanned: !!eff.rule.evPlanned, ruleId: eff.rule.id ?? null };
        stampMono(eosGridHoldThisTick, 'at'); // A26: Halte-Signal-Frische (Entlade-Wächter) monoton, at bleibt Systemzeit
        const key = `${eff.rule.id}:${known}`;
        if (state.ctrl._eosHoldKey !== key) {
          pushLog('eos_grid_hold', { known, loadW: nl.loadW, pvW: nl.pvW, marginW, gridSetpointW: holdW, evPlanned: !!eff.rule.evPlanned });
          state.ctrl._eosHoldKey = key;
        }
      }
      // === end EOS Akku halten =================================================

      // §14a nach Bedarf (services/paragraph14a): wie viel der Plan gerade aus
      // dem Netz will — nach der Live-Neuberechnung, vor dem §14a-Deckel unten;
      // derselbe Sollwert, den der Speicher-Anteil deckelt (Codex 01dec596).
      if (target === 'gridSetpointW') {
        state.ctrl.p14aBatteryWantW = { w: Math.max(0, Number(eff.value) || 0), at: Date.now() };
      }

      // === T-0002 safety: SoC floor for a PERSISTENT discharge override ========
      // A persistent override has no TTL and is invisible to the per-rule
      // stopSocPct floor (autoDisableStopSocScheduleRules — rules only; an
      // override has rule:null). Left unguarded it would force-discharge down to the bare
      // Victron hardware min-SoC — exactly the 2026-05-22 overnight-drain class.
      // Floor it on measured SoC; fail-safe (suppress) when SoC is unknown.
      // Scoped to persistent overrides only — normal overrides are TTL-bounded.
      if (target === 'gridSetpointW'
          && eff.source === 'manual_override_persistent'
          && Number(eff.value) < 0) {
        const floorPct = Number(cfg.schedule?.manualOverrideMinSocPct ?? 10);
        // Befund 1.4-2: echter SoC (floorSocPct rechnet Sungrow fensterrelativ → real, niedrigerer der beiden WR);
        // sonst der unveränderte System-SoC.
        const socRaw = floorSocPct(ctx);
        const soc = Number(socRaw);
        const socKnown = socRaw != null && Number.isFinite(soc);
        if (!socKnown || soc <= floorPct) {
          // Hold (0 = no forced grid setpoint → self-consumption), do not discharge.
          await applyControlTarget('gridSetpointW', 0, 'manual_override_soc_floor');
          if (!state.ctrl._persistOverrideSocFloorLogged) {
            pushLog('manual_override_soc_floor', { soc: socKnown ? soc : null, floorPct, suppressed: Number(eff.value) });
            state.ctrl._persistOverrideSocFloorLogged = true;
          }
          continue;
        }
        state.ctrl._persistOverrideSocFloorLogged = false;
      }
      // === end T-0002 persistent-override SoC floor ===========================

      // === §14a EnWG (services/paragraph14a) ===================================
      // Solange der Netzbetreiber den Bezug begrenzt (EEBUS-Steuerbox oder
      // Relais), darf der Akku nur bis zu seinem Anteil am §14a-Budget aus dem
      // Netz laden (p14aBatteryGridW; 0 = gar nicht). Der Sollwert ist der
      // Netzbezug am Anschlusspunkt, der Haushalt zählt also mit — das hält die
      // Grenze sicher ein. Entladen und Eigenverbrauch bleiben erlaubt.
      if (target === 'gridSetpointW' && state.p14a?.active === true && Number(eff.value) > 0) {
        const hold = Math.min(0, Number(cfg.schedule?.defaultGridSetpointW ?? 0));
        const capW = Math.max(hold, Number(state.ctrl.p14aBatteryGridW) || 0);
        if (Number(eff.value) > capW) {
          await applyControlTarget('gridSetpointW', capW, 'paragraph14a_limit', origin);
          if (!state.ctrl._p14aHoldLogged) {
            pushLog('paragraph14a_grid_charge_capped', {
              limitW: state.p14a.limitW, source: state.p14a.source, suppressed: Number(eff.value), capW,
            });
            state.ctrl._p14aHoldLogged = true;
          }
          continue;
        }
      }
      state.ctrl._p14aHoldLogged = false;

      // Bei negativen Preisen: DC/AC Einspeisung blockieren + Grid Setpoint begrenzen
      if (target === 'gridSetpointW' && priceNegative) {
        // 2026-07-29 (Christin): der Puffer während der Abregelung ist DERSELBE
        // Wert wie im Normalbetrieb — der Default-Sollwert. Vorher stand hier ein
        // fest eingebautes -40, das einen eingestellten -100 für die Dauer der
        // Abregelung überschrieb. `npp.gridSetpointW` bleibt als ausdrücklicher
        // Sonderfall erhalten (wer ihn je gesetzt hat, behält sein Verhalten),
        // steht aber nicht mehr in den Einstellungen und ist kein Vorgabewert.
        // Gedeckelt, weil ein großer Default-Sollwert bei negativem Preis sonst
        // aus dem Ausregeln einen echten Verkauf machen würde.
        // npp?.: der Negativpreis-Test (negativePriceTest) kann priceNegative auch
        // dann wahr machen, wenn negativePriceProtection in der Config fehlt/aus ist.
        const bufferW = Number(npp?.gridSetpointW ?? cfg.schedule?.defaultGridSetpointW ?? -40);
        const limit = Number.isFinite(bufferW)
          ? Math.min(0, Math.max(bufferW, CURTAILMENT_BUFFER_LIMIT_W))
          : -40;
        const prev = state.ctrl.negativePriceActive;
        if (!prev) {
          pushLog('negative_price_protection_on', { price: priceNow.ct_kwh, limit });
          telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
            eventType: 'negative_price_protection_on',
            target: 'dv_control',
            valueNum: priceNow.ct_kwh,
            reason: 'negative_price',
            source: 'runtime',
            meta: { price: priceNow.ct_kwh, limit }
          }));
        }
        state.ctrl.negativePriceActive = true;
        // Victron DC/AC Abregelung immer bei negativen Preisen
        if (cfg.dvControl?.enabled && !state.ctrl.forcedOff) {
          // Review 2026-06-10 (A2): await was missing — a failed "block feed-in"
          // write went undetected in this path (T-0076 retry semantics rely on
          // the awaited result; line ~870 already awaits the same call).
          await applyDvVictronControl(false, { reason: 'negative_price_protection' });
        }
        // 2026-07-29 (Christin): der Sollwert wird während der Abregelung auf
        // genau `limit` GEPINNT, nicht nur nach unten gedeckelt. Vorher galt
        // `eff.value < limit` — wollte eine Regel 0 (Eigenverbrauch), fiel das
        // durch und es wurde 0 geschrieben. „Null am Zähler" heißt aber, dass
        // jeder Lastsprung sofort Netzbezug erzeugt, weil die Regelung
        // hinterherläuft — und Bezug ist genau in der Abregelung teuer. `limit`
        // ist der kleine Regel-Puffer (Standard 40 W, jetzt einstellbar): es
        // wird dabei nichts nennenswert eingespeist, er fängt nur das Schwanken
        // der Ausregelung ab.
        //
        // POSITIVE Sollwerte laufen bewusst durch: bei negativen Preisen ist
        // Netzladen wirtschaftlich richtig und keine Einspeisung — das eigene
        // Gate (allowGridCharge) entscheidet darüber, nicht der Abregelungspfad.
        if (eff.value <= 0) {
          const nppRes = await applyControlTarget(target, limit, 'negative_price_protection');
          if (eosGridHoldThisTick && nppRes?.ok !== false) eosGridHoldConfirmed = eosGridHoldThisTick;
          continue;
        }
      }

      // === T-0118 sell-price floor =========================================
      // Arbitrage export rules (forecast_optimizer / small-market) rank
      // discharge slots RELATIVE to a daily average. On solar-glut
      // days with negative midday prices the average collapses, so absolutely-
      // cheap night slots (e.g. 6 ct at 04:00) clear the relative bar and the
      // 43 kWh battery gets sold off cheap. When the current spot price is below
      // the configured floor, suppress a FORCED grid export — hold at the default
      // self-consumption setpoint so the energy stays for own load instead of a
      // cheap sale. Same shape as negativePriceProtection above. OFF when
      // minSellPriceCtKwh is unset (prior behavior).
      //
      // T-0118 (2026-06-06): the floor is NOT applied to EOS-sourced rules. EOS
      // owns the full economic decision and deliberately empties at low/cheap
      // prices before a curtailment window to free room for otherwise-curtailed
      // PV — a flat 12 ct floor would block that valid prep. The negative-price
      // guard above still applies to EVERY source (never pay to export). The
      // floor stays in force for the internal optimizer and the small-market
      // automation (eff.rule.optimizer is 'internal'/absent).
      const isEosRule = eff.rule?.optimizer === 'eos';
      if (target === 'gridSetpointW' && !isEosRule) {
        const sellFloor = Number(cfg.optimizer?.minSellPriceCtKwh);
        const curCt = priceNow ? Number(priceNow.ct_kwh) : null;
        const forcedExport = Number(eff.value) <= FORCED_EXPORT_THRESHOLD_W;
        if (Number.isFinite(sellFloor) && forcedExport && curCt !== null && Number.isFinite(curCt) && curCt < sellFloor) {
          const hold = Number(cfg.schedule?.defaultGridSetpointW ?? -100);
          await applyControlTarget('gridSetpointW', hold, 'sell_price_floor');
          const key = String(eff.rule?.id ?? eff.source ?? '');
          if (state.ctrl._sellFloorKey !== key) {
            pushLog('sell_price_floor_hold', { price: curCt, floor: sellFloor, suppressed: Number(eff.value), held: hold, source: eff.source });
            state.ctrl._sellFloorKey = key;
          }
          continue;
        }
        if (state.ctrl._sellFloorKey != null) state.ctrl._sellFloorKey = null;
      }
      // === end T-0118 sell-price floor =====================================

      // Skip gridSetpointW if export mode is actively controlling it
      if (target === 'gridSetpointW' && dcExportActive && Math.max(0, Number(state.victron.pvTotalW || state.victron.pvPowerW || 0)) > 50) {
        continue;
      }

      const writeRes = await applyControlTarget(target, eff.value, eff.source, origin);
      if (target === 'gridSetpointW' && eosGridHoldThisTick && eff.source === 'eos_grid_hold' && writeRes?.ok !== false) {
        eosGridHoldConfirmed = eosGridHoldThisTick;
      }
    }
    state.ctrl.eosGridHold = eosGridHoldConfirmed;

    // Peak Shaving Hebel 2 (Akku-Sperre bei Bezugsspitze). Läuft auch bei
    // ausgeschaltetem Feature: eine noch stehende Freigabe wird dann
    // zurückgenommen; ohne Freigabe schreibt der Takt nichts.
    try {
      await peakShavingDischargeTick();
    } catch (e) {
      pushLog('peak_shaving_error', { error: e?.message || String(e) }, 'warn');
    }
    // Peak Shaving P5: eingebaute Funktion des Wechselrichters (ohne Schalter bzw.
    // ohne Profilblock: kein Lesen, kein Write, kein Zustand).
    await peakShavingBuiltin.tick();

    // feedExcessDcPv: schedule-gesteuerte DC-Einspeisung (+ dontFeedExcessAcPv invers)
    if (cfg.dvControl?.enabled) {
      let dcFeedIn = false;
      let dcSource;
      // Not-Halt „als ob aus“ (services/emergency-stop/policy.js): eine eigene
      // Sperre EINMAL freigeben, Pflicht-Abregelungen nach ihrer Klasse.
      const nh = state.ctrl.discretionaryWritesPaused ? notHaltDvDecision(priceNegative) : null;
      if (nh) {
        if (nh.write) await applyDvVictronControl(nh.feedIn, { reason: nh.source });
        state.schedule.active.feedExcessDcPv = { value: (nh.write ? nh.feedIn : state.ctrl._lastDvFeedIn !== false) ? 1 : 0, source: nh.source, at: Date.now() };
      // DV forcedOff und negative Preise blockieren DC-Einspeisung immer
      } else if (state.ctrl.forcedOff) {
        dcSource = 'dv_forced_off';
      } else if (state.ctrl.eebusProductionBlock === true) {
        // EEBUS LPP ohne Einspeisebegrenzer (controlWrite.dvFeedInLimitW):
        // die Grenze lässt sich nur durch Sperren der Einspeisung einhalten.
        dcSource = 'paragraph14a_production_block';
      } else if (priceNegative) {
        dcSource = 'negative_price_protection';
      } else {
        const eff = effectiveTargetValue('feedExcessDcPv');
        dcFeedIn = eff.value != null && Number(eff.value) === 1;
        dcSource = eff.source;
      }
      if (!nh) {
        await applyDvVictronControl(dcFeedIn, { reason: dcSource });
        state.schedule.active.feedExcessDcPv = { value: dcFeedIn ? 1 : 0, source: dcSource, at: Date.now() };
      }
    } else if (cfg.dvControl) {
      // #10 (FrodoVDR): Steuerung deaktiviert (Volleinspeiser / „nur beobachten") →
      // DVhub darf keine eigene Abregelung am Gerät stehen lassen. Einmalig
      // (change-detected) die Einspeisung freigeben — reg 2707/2708 bzw. die
      // CGwacs-Settings auf „frei" — dann Ruhe (kein weiterer Write). Auch beim
      // ersten Eval nach Neustart, damit eine persistente Sperre weggeräumt wird.
      // Prinzip [[feedback_neutralize_on_disable]]: was DVhub setzt, setzt es beim
      // Deaktivieren wieder zurück.
      // Im Not-Halt zählt das als die eine Freigabe einer eigenen Sperre.
      const nh = state.ctrl.discretionaryWritesPaused ? notHaltDvDecision(false) : null;
      if (!nh) await applyDvVictronControl(true, { reason: 'control_disabled_release' });
      else if (nh.write && nh.feedIn === true) await applyDvVictronControl(true, { reason: nh.source });
      state.schedule.active.feedExcessDcPv = { value: 1, source: nh ? nh.source : 'control_disabled_release', at: Date.now() };
    }

    // Auto-Deaktivierung: Regeln die aktiv waren aber deren Zeitfenster abgelaufen ist
    const autoDisable = autoDisableExpiredScheduleRules(state.schedule.rules, nowMin);
    if (autoDisable.changed) {
      for (const rule of state.schedule.rules) {
        if (!rule?._wasActive || rule.enabled === false || scheduleMatch(rule, nowMin)) continue;
        pushLog('schedule_auto_disabled', { id: rule.id, target: rule.target });
      }
      state.schedule.rules = autoDisable.rules;
      persistConfig();
    }

    // Negative-Preis-Schutz aufheben wenn Preis wieder positiv
    if (state.ctrl.negativePriceActive && !priceNegative) {
      state.ctrl.negativePriceActive = false;
      pushLog('negative_price_protection_off', { price: priceNow?.ct_kwh });
      telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
        eventType: 'negative_price_protection_off',
        target: 'dv_control',
        valueNum: priceNow?.ct_kwh,
        reason: 'price_positive',
        source: 'runtime',
        meta: { price: priceNow?.ct_kwh }
      }));
      // feedExcessDcPv: wird oben im feedExcessDcPv-Block schedule-basiert gesetzt
    }

    ctx.onEvalComplete?.();
  }

  // ===========================================================================
  // B-1112 Stufe 2 — Nulleinspeisungs-Deckel (Zero-Feed-in-Loop, Christin
  // 2026-07-19). Die M124-Force-Charge-Sperre (feedExcessDcPv sequence '0')
  // deckt die Abregelung nur, solange der Akku den PV-Überschuss aufnimmt —
  // bei vollem Akku speist der GEN24 wieder ein (am Gerät verifiziert, siehe
  // fronius.json _doc). Die native Fronius-Exportbegrenzung ist NICHT
  // fernschaltbar (WebUI-Konfiguration, kein Modbus-/API-Schalter) — deshalb
  // regelt DVhub hier selbst: SunSpec Model 123 WMaxLimPct wird lastfolgend
  // auf die Hauslast geführt (5-s-Takt, integrierender Regler auf die
  // Smart-Meter-Messung), der WR drosselt dann die MPPTs. NIE auf 0 drosseln:
  // WMaxLimPct=0 legt den ganzen WR lahm und das Haus zieht Netzstrom.
  //
  // Zustandsmaschine (nur während aktiver Sperre, state.ctrl._lastDvFeedIn===false):
  //   Force-Charge (Default)  — Akku schluckt Überschuss, kein Deckel.
  //   Deckel (capActive)      — Enter bei SoC >= zeroFeedIn.socThresholdPct
  //     ODER wenn trotz Sperre Export gemessen wird (BMS-Derating o. ä.).
  //     Beim Enter wird OutWRte auf +100 % freigegeben, damit der Akku bei
  //     PV-Defizit das Haus stützen kann („der Akku muss mithelfen") — Export
  //     aus dem Akku verhindert der WMaxLimPct-Deckel physikalisch (AC-Ausgang
  //     <= Hauslast). Exit bei SoC <= Schwelle − Hysterese: OutWRte zurück auf
  //     −100 % (Force-Charge), Deckel aus.
  // Failsafe: WMaxLimPct_RvrtTms (Geräte-Timeout) — stirbt DVhub, verfällt das
  // Limit von selbst; deshalb wird WMaxLimPct jeden Tick neu geschrieben
  // (refresht das Fenster). Beim DVhub-Stop wird bewusst NICHT geschrieben —
  // der RvrtTms räumt auf (kein Modbus-I/O im Shutdown-Pfad).
  // Direkt-Writes am applyControlTarget-Gate vorbei: der Loop gehört zur
  // mandatory-Abregelungsklasse (§51/DV-forcedOff) wie applyDvVictronControl
  // selbst — er folgt via _lastDvFeedIn exakt dessen Not-Halt-Semantik
  // (emergency_stop_release setzt feedIn=true → der Loop räumt den Deckel ab).
  // Kein saveBefore/restore für OutWRte: die Kundenwerte hat die Sperr-Sequenz
  // bereits gesichert; die Freigabe-Sequenz restauriert sie unabhängig vom Loop.

  const ZFI_TICK_MS = 5000;
  // Eigener, schnellerer Aufruftakt für den Sungrow-EMS-Regler (Punkt 2 / E): Basis 1 s, unabhängig vom 5-s-ZFI/Eval.
  // Der Aktuator steuert sich intern über due(stepEveryMs) selbst heraus (adaptiv 1–5 s beim Regeln, sonst ruhig),
  // und tick() kehrt ohne Profil/Sollwert sofort zurück — die 1-s-Basis ist auf Nicht-Sungrow-Anlagen ein No-op.
  // 0,25-s-Option (Christin 15.11.): hat der Betreiber einen Sub-Sekunden-Takt gewählt (sungrow.regulateEveryMs),
  // tickt der Aufrufer entsprechend schneller (bis 250 ms) — serial() + due() + Auto-Strecken fangen einen Rückstau
  // ab (es wird nie schneller geregelt, als die gemessene Antwortzeit hergibt). Erst ab Neustart wirksam.
  const sungrowFixedMs = Number(getCfg()?.sungrow?.regulateEveryMs);
  const SUNGROW_TICK_MS = Number.isFinite(sungrowFixedMs) && sungrowFixedMs > 0 && sungrowFixedMs < 1000
    ? Math.max(250, Math.round(sungrowFixedMs)) : 1000;
  const ZFI_GAIN = 0.7;               // Dämpfung des integrierenden Reglers
  const ZFI_EXPORT_ENTER_STREAK = 3;  // Export-Ticks in Folge bis Deckel-Enter
  const ZFI_READBACK_MS = 60000;      // Steuerprioritäten-Drift-Check (throttled)
  const ZFI_ERRLOG_MS = 60000;
  const ZFI_EXPORT_CLEAR_TICKS = 6;    // Export-Deckel: Takte bei 100 % ohne Export bis Exit
  const ZFI_MIN_PCT = 1;              // 0 % legt den WR still — nie schreiben
  // Sichern/Zurückstellen für Profile ohne Rückfallzeit (dvControl.zeroFeedIn.saveRestore, 04.12.2026): siehe
  // zfiSaveCustomer. Schlüssel in dv_seq_saved.json, getrennt von den Sequenzpunkten.
  const ZFI_SAVED_PCT = 'zfi:wMaxLimPct';
  const ZFI_SAVED_ENA = 'zfi:wMaxLimEna';
  // Zu welchem Gerät die Sicherung gehört (Hersteller, Verbindung, Register) — Codex 53531634 P1.
  const ZFI_SAVED_OWNER = 'zfi:owner';
  // Kundengrenze unter dem Regler-Minimum (z. B. 0 %): so oft neu lesen, nicht jeden Takt.
  const ZFI_BELOW_MIN_RECHECK_MS = 15 * 60_000;
  const ZFI_REASSERT_MS = 300000;     // saveRestore: gleicher Wert höchstens alle 5 min erneut (Flash schonen)
  let zfiInterval = null;
  let sungrowTickInterval = null;
  let batteryActuatorTickInterval = null;
  let zfiBusy = false;

  function zfiState() {
    return (state.ctrl._zfi ??= {
      capActive: false, limitPct: null, exportStreak: 0, blockedStreak: 0,
      lastReadbackAt: 0, lastErrLogAt: 0
    });
  }

  // Schreibtor (D.1 #5): jeder Write des Nulleinspeise-Deckels und der festen Einspeisegrenze geht über submitInverter
  // — derselbe FC-6-Aufruf wie bisher. Eine Geräte-Erkennung hat dieser Pfad heute nicht; so bleibt es (die
  // Schreibfreigabe des Tors folgt nur der C2-Prüfung des Takts). `w` bringt der Takt mit: Lauf-Zulassung (direkt
  // nach seiner Not-Halt-Prüfung), Config, Quelle.
  // Aktionsklassen (A.5): der Deckel unter einer Sperre bzw. die feste Grenze regelt eine Schutz-Begrenzung
  // (protectiveLimit, auch sein Abschalten bei SoC-Erholung, das die Force-Charge-Sperre wieder scharf macht); das
  // Abräumen, wenn die Sperre/Grenze entfällt, ist autoRestore; das eine Abräumen im Not-Halt haltNeutralize (Ena = 0).
  async function zfiWrite(w, point, pconf, value, action = 'protectiveLimit') {
    const encoded = toRawForWrite(value, pconf);
    await zfiWriteRaw(w, point, pconf, encoded.raw, action, value);
  }

  // Rohwert schreiben (auch die gesicherten Kundenwerte, exakt wie gelesen). FC 16 nur, wenn der Punkt ihn verlangt
  // (SOFAR-artige Geräte); sonst FC 6 wie bisher.
  async function zfiWriteRaw(w, point, pconf, raw, action = 'protectiveLimit', value = raw) {
    const multiple = Number(pconf.fc) === 16;
    const base = { host: pconf.host, port: pconf.port, unitId: pconf.unitId, address: pconf.address, timeoutMs: pconf.timeoutMs };
    await submitInverter(w.run, w.cfg, {
      point, value, source: w.source, kind: action === 'haltNeutralize' ? 'neutralize' : 'write', action,
      fn: multiple ? 'mbWriteMultiple' : 'mbWriteSingle',
      args: [multiple ? { ...base, values: [raw] } : { ...base, value: raw }],
    });
  }

  // --- saveRestore (04.12.2026) --------------------------------------------------------------------------------------
  // Fronius setzt den Deckel mit WMaxLimPct_RvrtTms: fällt DVhub aus, hebt das Gerät ihn selbst auf, Abräumen ist
  // Ena = 0. Die neuen Hersteller (Kostal 533, Growatt 3, SolarEdge F001, Huawei 40125, Solis 43052/43070) haben keine
  // Rückfallzeit und teils kein Enable. Für sie gilt dieselbe Regel wie für die Abregel-Sequenzen: vor dem ersten
  // Deckel-Write die Kundenwerte lesen und in dv_seq_saved.json sichern (ohne gespeicherte Sicherung kein Deckel), beim
  // Ende genau sie zurückschreiben — auch nach einem Neustart und im Not-Halt (einmal). Eine Kundengrenze (z. B. 70 %)
  // bleibt die Obergrenze des Reglers. Ein flüchtiges Register ohne sinnvollen Ist-Wert (Kostal 533) trägt
  // zeroFeedIn.releaseValue: dann wird nichts gelesen und beim Ende dieser Wert geschrieben.
  function zfiSaved() {
    const saved = state.ctrl._dvSeqSaved || {};
    return saved[ZFI_SAVED_PCT] !== undefined || saved[ZFI_SAVED_ENA] !== undefined;
  }

  function zfiOwnerKey(cfg, pctConf, enaConf) {
    return JSON.stringify([cfg?.manufacturer ?? null, endpointKeyOf(cfg?.victron || {}), pctConf?.address ?? null,
      enaConf?.address ?? null]);
  }

  // Sicherung eines anderen Geräts/Profils (Adresse, Hersteller oder Register gewechselt): NIE an das jetzige Gerät
  // schreiben — sonst landete z. B. Growatts 70 (= 70 %) als 7,0 % in Huaweis 40125. Verwerfen und laut melden; das
  // alte Gerät ist nicht mehr erreichbar, sein Wert muss dort von Hand zurück.
  function zfiDiscardForeignSave(owner) {
    const saved = state.ctrl._dvSeqSaved;
    if (!saved || !zfiSaved() || saved[ZFI_SAVED_OWNER] === owner) return false;
    pushLog('zero_feedin_saved_discarded', {
      savedFor: saved[ZFI_SAVED_OWNER] ?? null, now: owner, pctRaw: saved[ZFI_SAVED_PCT] ?? null,
      text: 'DVhub: Die gesicherte Leistungsgrenze gehört zu einem anderen Gerät oder Profil und wird nicht zurückgeschrieben. Bitte die Grenze am früheren Gerät prüfen.',
    }, 'warn');
    delete saved[ZFI_SAVED_PCT];
    delete saved[ZFI_SAVED_ENA];
    delete saved[ZFI_SAVED_OWNER];
    persistDvSeqSaved();
    const zfi = zfiState();
    zfi.capActive = false;
    zfi.limitPct = null;
    zfi.trigger = null;
    return true;
  }

  async function zfiReadRaw(pconf) {
    const regs = await transport.mbRequest({
      fc: 3, host: pconf.host, port: pconf.port, unitId: pconf.unitId,
      address: pconf.address, quantity: 1, timeoutMs: pconf.timeoutMs
    });
    const raw = Number(regs?.[0]);
    if (!Number.isInteger(raw) || raw < 0 || raw > 0xffff) throw new Error(`Kundenwert an ${pconf.address} nicht lesbar`);
    return raw;
  }

  // true = Sicherung steht (neu gelesen oder schon vorhanden) und liegt auf der Platte.
  async function zfiSaveCustomer(pctConf, enaConf, zc, owner) {
    if (zfiSaved()) return true;
    const pctRaw = zc.releaseValue != null ? null : await zfiReadRaw(pctConf);
    const enaRaw = enaConf ? await zfiReadRaw(enaConf) : undefined;
    const saved = (state.ctrl._dvSeqSaved ??= {});
    saved[ZFI_SAVED_PCT] = pctRaw;
    if (enaConf) saved[ZFI_SAVED_ENA] = enaRaw;
    saved[ZFI_SAVED_OWNER] = owner;
    if (!persistDvSeqSaved()) {
      delete saved[ZFI_SAVED_PCT];
      delete saved[ZFI_SAVED_ENA];
      delete saved[ZFI_SAVED_OWNER];
      pushLog('zero_feedin_save_failed', { reason: 'persist' }, 'warn');
      return false;
    }
    pushLog('zero_feedin_saved', { pctRaw, enaRaw: enaRaw ?? null });
    return true;
  }

  // Obergrenze des Reglers: die gesicherte Kundengrenze, wenn sie wirkt (Enable an bzw. kein Enable), sonst 100 %.
  // Werte außerhalb 1…100 % (Growatt 255 = unbegrenzt) heißen 100 %.
  function zfiUpperPct(pctConf, enaConf, zc) {
    const saved = state.ctrl._dvSeqSaved || {};
    const raw = saved[ZFI_SAVED_PCT];
    if (raw == null) return 100;
    if (enaConf && saved[ZFI_SAVED_ENA] != null && Number(saved[ZFI_SAVED_ENA]) !== Number(zc.enaOnValue ?? 1)) return 100;
    const pct = Number(fromRawForSave([raw], pctConf));
    return Number.isFinite(pct) && pct >= ZFI_MIN_PCT && pct <= 100 ? pct : 100;
  }

  // Codex 53531634 P2: eine wirkende Kundengrenze unter dem Regler-Minimum (0 % = PV aus, oder Bruchteile unter 1 %).
  // Der Regler käme nicht darunter und würde sie anheben — dann lieber gar nicht regeln, die Grenze des Kunden hält
  // die Einspeisung ohnehin. (Werte über 100, z. B. Growatt 255 = unbegrenzt, sind keine Grenze.)
  function zfiCustomerBelowMin(pctConf, enaConf, zc) {
    const saved = state.ctrl._dvSeqSaved || {};
    const raw = saved[ZFI_SAVED_PCT];
    if (raw == null) return false;
    if (enaConf && saved[ZFI_SAVED_ENA] != null && Number(saved[ZFI_SAVED_ENA]) !== Number(zc.enaOnValue ?? 1)) return false;
    const pct = Number(fromRawForSave([raw], pctConf));
    return Number.isFinite(pct) && pct >= 0 && pct < ZFI_MIN_PCT;
  }

  // Kundenwerte zurückschreiben und die Sicherung verbrauchen. false = es gab nichts zurückzustellen.
  async function zfiRestoreCustomer(w, pctConf, enaConf, zc, action) {
    if (!zfiSaved()) return false;
    const saved = state.ctrl._dvSeqSaved;
    const pctRaw = saved[ZFI_SAVED_PCT] ?? toRawForWrite(Number(zc.releaseValue ?? 100), pctConf).raw;
    await zfiWriteRaw(w, 'wMaxLimPct', pctConf, pctRaw, action);
    if (enaConf && saved[ZFI_SAVED_ENA] != null) await zfiWriteRaw(w, 'wMaxLimEna', enaConf, saved[ZFI_SAVED_ENA], action);
    delete saved[ZFI_SAVED_PCT];
    delete saved[ZFI_SAVED_ENA];
    delete saved[ZFI_SAVED_OWNER];
    persistDvSeqSaved();
    pushLog('zero_feedin_restored', { pctRaw, action });
    return true;
  }

  async function zeroFeedInTick() {
    if (zfiBusy || stopping) return;
    zfiBusy = true;
    try {
      const cfg = getCfg();
      const zc = cfg.dvControl?.zeroFeedIn;
      const pctConf = cfg.controlWrite?.wMaxLimPct;
      const enaConf = cfg.controlWrite?.wMaxLimEna;
      const rvrtConf = cfg.controlWrite?.wMaxLimPctRvrtTms;
      const outConf = cfg.controlWrite?.outWRte;
      const zfi = zfiState();
      // C2: ungültige Konfiguration → kein Nulleinspeisungs-Write (eigener Schreibweg, umgeht deviceWriteGate) — außer
      // dem einen Abräumen des Deckels im Not-Halt (haltNeutralize, Zweig unten) bei ungültigem Herstellerprofil.
      const zfiHaltRelease = zfi.capActive === true
        && !(state.ctrl._lastDvFeedIn === false && notHaltAllowsDvReason(state.ctrl._dvBlockReason));
      if (writeConfigUnsafeReason(cfg, 'zero_feed_in', { haltRelease: zfiHaltRelease })) return;
      // Profil ohne Feature / Punkte (noch) nicht per SunSpec-Scan aufgelöst →
      // still bleiben. Ein am Gerät stehender Deckel verfällt über RvrtTms.
      if (!zc?.enabled || transport.type !== 'modbus') return;
      if (!pctConf?.enabled || pctConf.address == null) return;
      const sr = zc.saveRestore === true;
      const hasEna = !!enaConf?.enabled && enaConf.address != null;
      if (!sr && !hasEna) return;
      // Geräte-Tor wie die Sequenzen (deviceWriteGate): mit identify.requiredForWrites nur am erkannten Gerät.
      if (cfg?.identify?.requiredForWrites === true) {
        const d = state.victron?.device;
        if (!d || d.endpointKey !== endpointKeyOf(cfg.victron) || !deviceMatchesIdentify(cfg, d) || d.supported !== true) return;
      }
      const srEna = sr && hasEna ? enaConf : null;
      const enaOn = sr ? Number(zc.enaOnValue ?? 1) : 1;
      const owner = sr ? zfiOwnerKey(cfg, pctConf, srEna) : null;
      if (sr) zfiDiscardForeignSave(owner);

      const blocked = state.ctrl._lastDvFeedIn === false;
      // Not-Halt „als ob aus“: der Deckel läuft nur für eine weiterlaufende
      // Pflicht-Sperre (§ 51, DV, Steuerbox) weiter. Sonst EINMAL abräumen
      // (Ena = 0), danach nichts mehr — auch nicht nach einem Fehlschlag; das
      // Gerät fällt dann über WMaxLimPct_RvrtTms selbst zurück.
      if (state.ctrl.discretionaryWritesPaused
          && !(blocked && notHaltAllowsDvReason(state.ctrl._dvBlockReason))) {
        // saveRestore: auch eine Sicherung ohne laufenden Deckel (Neustart mitten im Deckel) einmal je Not-Halt
        // zurückstellen; scheitert es, kein zweiter Versuch in diesem Not-Halt.
        const srOrphan = sr && !zfi.capActive && zfiSaved() && zfi.haltRestoreAt !== state.ctrl.pausedAt;
        if (zfi.capActive || srOrphan) {
          zfi.capActive = false;
          zfi.limitPct = null;
          zfi.exportStreak = 0;
          zfi.blockedStreak = 0;
          zfi.haltRestoreAt = state.ctrl.pausedAt;
          const halt = { run: admitInverterRun('zfi', 'emergency_stop_release'), cfg, source: 'zero_feed_in' };
          try {
            if (sr) await zfiRestoreCustomer(halt, pctConf, srEna, zc, 'haltNeutralize');
            else await zfiWrite(halt, 'wMaxLimEna', enaConf, 0, 'haltNeutralize');
          } catch (e) {
            pushLog('zero_feedin_error', { error: e?.message || String(e), phase: 'nothalt_release' }, 'warn');
          }
          pushLog('zero_feedin_cap_exit', { reason: 'emergency_stop' });
        }
        return;
      }
      // Lauf-Zulassung direkt nach der Not-Halt-Prüfung: im Not-Halt läuft der Takt nur für eine weiterlaufende
      // Pflicht-Sperre — ihr Grund ist die Regel.
      const w = {
        run: admitInverterRun('zfi', state.ctrl.discretionaryWritesPaused ? (state.ctrl._dvBlockReason || 'zero_feed_in') : null),
        cfg, source: 'zero_feed_in',
      };
      if (!blocked) {
        zfi.exportStreak = 0;
        zfi.blockedStreak = 0;
        if (sr && !zfi.capActive && zfiSaved()) {
          // Eigener Deckel von vor einem Neustart (Sicherung liegt noch): Kundenwerte zurück.
          await zfiRestoreCustomer(w, pctConf, srEna, zc, 'autoRestore');
          pushLog('zero_feedin_cap_off', { reason: 'restored_after_restart' });
          return;
        }
        if (zfi.capActive) {
          // Freigabe (Preis positiv / Not-Halt-Release / DV-Ende): nur den
          // Deckel abräumen — OutWRte hat die restore-Sequenz schon gesetzt.
          // saveRestore: die gesicherten Kundenwerte zurückschreiben.
          if (sr) await zfiRestoreCustomer(w, pctConf, srEna, zc, 'autoRestore');
          else await zfiWrite(w, 'wMaxLimEna', enaConf, 0, 'autoRestore');
          zfi.capActive = false;
          zfi.limitPct = null;
          zfi.trigger = null;
          zfi.clearStreak = 0;
          zfi.entrySoc = null;
          pushLog('zero_feedin_cap_off', { reason: 'feedin_restored' });
          telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
            eventType: 'zero_feedin_cap_off', target: 'wMaxLimPct',
            valueNum: null, reason: 'feedin_restored', source: 'runtime', meta: {}
          }));
        }
        return;
      }
      zfi.blockedStreak += 1;

      const uc = cfg.zeroFeedIn || {};
      const thresholdPct = Number(uc.socThresholdPct ?? 95);
      const hysteresisPct = Number(uc.socHysteresisPct ?? 5);
      const targetImportW = Number(uc.targetGridImportW ?? 50);
      const deadbandW = Number(uc.deadbandW ?? 50);
      const revertTimeoutS = Number(uc.revertTimeoutS ?? 300);
      // %-Referenz: nur Regler-Gain/Startwert — der integrierende Regler
      // konvergiert auch bei ungenauer Nennleistung gegen Export ≈ 0.
      // Kanonische Quelle = Leistungs-Kette (T-0126, systemPower → legacy).
      const refW = getPowerLimits(cfg).limits.inverterMaxPowerW;

      const maxAgeMs = Number(cfg.victron?.telemetryMaxAgeMs) || 90000;
      // victronFieldAgeMs, nicht victronFieldStale: ein NIE gepollter SoC
      // (fieldUpdatedAt fehlt) ist "unbekannt", nicht "frisch" (T-0075-Gotcha).
      const socAge = victronFieldAgeMs(state, 'soc');
      const socFresh = socAge !== null && socAge <= maxAgeMs;
      const soc = Number(state.victron?.soc);
      // A24: Alter des Zählerwerts monoton (Stempel des Pollers), ohne Marke wie bisher die Wanduhr. Nach einem
      // Rücksprung der Systemzeit galt ein stehender Zählerwert sonst um die Sprungweite als frisch und die
      // Nulleinspeisung regelte mit ihm weiter; nach einem Sprung vorwärts setzte sie bis zum nächsten Wert aus.
      const meterAgeMs = monoStampAge(state.meter, 'updatedAt') ?? (Date.now() - Number(state.meter?.updatedAt || 0));
      const meterFresh = state.meter?.ok === true && meterAgeMs < 15000;
      const importW = Math.max(0, Number(state.victron?.gridImportW || 0));
      const exportW = Math.max(0, Number(state.victron?.gridExportW || 0));
      const loadRaw = state.victron?.selfConsumptionW;
      const loadW = Math.max(0, Number(loadRaw || 0));
      // Review Regelung 25.10.: Hauslast bekannt = Zahl, ohne Lesefehler, frisch.
      // Auf Fronius ist sie abgeleitet (pv_plus_grid, ohne eigenen Stempel) —
      // dann zählt die PV-Messung, aus der sie gerechnet wird: bei PV-Lesefehler
      // rechnet der Poller mit der alten PV weiter (Gegenprüfung ec006d66).
      const vErr = state.victron?.errors || {};
      const loadStamped = victronFieldAgeMs(state, 'selfConsumptionW') !== null;
      const loadKnown = loadRaw != null && Number.isFinite(Number(loadRaw)) && !vErr.selfConsumptionW
        && (loadStamped
          ? !victronFieldStale(state, 'selfConsumptionW', maxAgeMs)
          : !vErr.pvPowerW && !victronFieldStale(state, 'pvPowerW', maxAgeMs));
      // Nie unter 1 % (wie capLoopStep, feed-in-cap/index.js).
      const upperPct = sr ? zfiUpperPct(pctConf, srEna, zc) : 100;
      const clampPct = (p) => Math.min(upperPct, Math.max(ZFI_MIN_PCT, p));

      if (!zfi.capActive) {
        const socEnter = socFresh && Number.isFinite(soc) && soc >= thresholdPct;
        // Export trotz Force-Charge = Akku nimmt nichts mehr (voll/Derating) —
        // auch unterhalb der SoC-Schwelle greift dann der Deckel.
        zfi.exportStreak = (meterFresh && exportW > deadbandW) ? zfi.exportStreak + 1 : 0;
        const exportEnter = zfi.exportStreak >= ZFI_EXPORT_ENTER_STREAK;
        // blockedStreak >= 2: nie im selben Tick einschalten, in dem die Sperre
        // gerade erst geschrieben wurde/wird (Race gegen die Freigabe-Sequenz).
        // SoC-Auslöser nur mit bekannter Hauslast (sonst hält die Force-Charge-
        // Sperre weiter, und Export würde den Export-Auslöser ziehen). Export
        // trotz Sperre = der Akku nimmt nichts mehr: dann Pflicht-Abregelung
        // auch ohne Hauslast, Start bei 1 % — der Regler fährt hoch.
        const trigger = socEnter && loadKnown ? 'soc' : 'export';
        // Review 38981710 P2: Neustart mitten in einer Sperre mit eigenem Deckel. Die Sicherung liegt noch, das Gerät
        // steht womöglich auf DVhubs altem, niedrigem Wert — ohne Export käme der Regler nie wieder rein und die PV
        // bliebe bis zum Sperrende gedrosselt. Darum sofort wieder übernehmen (ohne neu zu sichern: die Sicherung
        // hält die Kundenwerte, das Gerät gerade DVhubs Wert); der Regler fährt von dort hoch oder runter.
        const resume = sr && zfiSaved();
        if (((socEnter && loadKnown) || exportEnter || resume) && zfi.blockedStreak >= 2 && meterFresh) {
          if (sr && !resume && Date.now() < (zfi.belowMinUntil || 0)) return;
          // saveRestore: ohne gespeicherte Kundenwerte kein Deckel (nächster Takt versucht es erneut).
          if (sr && !resume && !(await zfiSaveCustomer(pctConf, srEna, zc, owner))) return;
          if (sr && !resume && zfiCustomerBelowMin(pctConf, srEna, zc)) {
            // Noch nichts geschrieben: Sicherung wieder weg, Kundengrenze unangetastet.
            const saved = state.ctrl._dvSeqSaved;
            delete saved[ZFI_SAVED_PCT];
            delete saved[ZFI_SAVED_ENA];
            delete saved[ZFI_SAVED_OWNER];
            persistDvSeqSaved();
            zfi.belowMinUntil = Date.now() + ZFI_BELOW_MIN_RECHECK_MS;
            pushLog('zero_feedin_customer_limit_below_min', {
              text: 'DVhub: Am Wechselrichter steht eine Leistungsgrenze unter 1 % — DVhub regelt nicht und lässt sie stehen.',
            });
            return;
          }
          const enterUpper = sr ? zfiUpperPct(pctConf, srEna, zc) : 100;
          zfi.limitPct = loadKnown
            ? Math.min(enterUpper, clampPct((100 * Math.max(0, loadW - targetImportW)) / refW))
            : ZFI_MIN_PCT;
          if (outConf?.enabled && outConf.address != null) await zfiWrite(w, 'outWRte', outConf, 100);
          if (rvrtConf?.enabled && rvrtConf.address != null) await zfiWrite(w, 'wMaxLimPctRvrtTms', rvrtConf, revertTimeoutS);
          await zfiWrite(w, 'wMaxLimPct', pctConf, zfi.limitPct);
          if (hasEna) await zfiWrite(w, 'wMaxLimEna', enaConf, enaOn);
          zfi.lastPctWritten = zfi.limitPct;
          zfi.lastWriteAt = Date.now();
          zfi.capActive = true;
          zfi.exportStreak = 0;
          zfi.trigger = trigger;
          zfi.clearStreak = 0;
          zfi.entrySoc = socFresh && Number.isFinite(soc) ? soc : null;
          pushLog('zero_feedin_cap_on', {
            trigger, soc: Number.isFinite(soc) ? soc : null, ...(resume ? { resumed: true } : {}),
            limitPct: Number(zfi.limitPct.toFixed(2)), loadW: loadKnown ? loadW : null, exportW
          });
          telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
            eventType: 'zero_feedin_cap_on', target: 'wMaxLimPct',
            valueNum: Number(zfi.limitPct.toFixed(2)),
            reason: trigger, source: 'runtime',
            meta: { soc: Number.isFinite(soc) ? soc : null, loadW: loadKnown ? loadW : null, exportW }
          }));
        }
        return;
      }

      // --- Deckel aktiv: Exit prüfen, sonst regeln + Failsafe-Fenster refreshen.
      // Reihenfolge beim Exit: erst Force-Charge wieder scharf, dann Deckel
      // aus — so gibt es kein Fenster, in dem weder Akku-Zwang noch Deckel steht.
      const capOff = async (reason, meta) => {
        if (outConf?.enabled && outConf.address != null) await zfiWrite(w, 'outWRte', outConf, -100);
        if (sr) await zfiRestoreCustomer(w, pctConf, srEna, zc, 'protectiveLimit');
        else await zfiWrite(w, 'wMaxLimEna', enaConf, 0);
        zfi.capActive = false;
        zfi.limitPct = null;
        zfi.trigger = null;
        zfi.clearStreak = 0;
        zfi.entrySoc = null;
        pushLog('zero_feedin_cap_off', { reason, ...meta });
        telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
          eventType: 'zero_feedin_cap_off', target: 'wMaxLimPct',
          valueNum: null, reason, source: 'runtime', meta
        }));
      };
      // Gegenprüfung b0f20458 (P2): Ein über den EXPORT eingeschalteter Deckel
      // (Akku nimmt unterhalb der Schwelle nichts mehr, BMS-Derating) fiel
      // sonst im nächsten Takt über den SoC-Exit ab und taktete mit OutWRte
      // ±100 — während der Pflicht-Abregelung. Er verlässt den Deckel erst,
      // wenn er nichts mehr begrenzt (100 % und kein Export über mehrere
      // Takte); erreicht der SoC die Schwelle, gilt er als SoC-Deckel.
      // Ohne gemerkten Auslöser (alter Zustand) bleibt es beim SoC-Exit.
      // Grenze nach unten (Gegenprüfung e3e498a3): während des Deckels darf der
      // Akku das Haus stützen; ohne Grenze liefe er bei Netz ≈ 0 über die
      // ganze Sperre leer. Ein Export-Deckel endet deshalb spätestens bei
      // höchstem SoC seit dem Einschalten − Hysterese (unbekannt beim
      // Einschalten → erster frischer SoC). Danach greift wieder Force-Charge;
      // Export schaltet neu ein.
      const socOk = socFresh && Number.isFinite(soc);
      if (zfi.trigger === 'export' && socOk && soc >= thresholdPct) zfi.trigger = 'soc';
      if (zfi.trigger === 'export' && socOk) {
        // Laufendes Maximum (Gegenprüfung dfe8d437): lädt der Akku während
        // des Deckels, gilt der höchste SoC als Bezug.
        zfi.entrySoc = Number.isFinite(zfi.entrySoc) ? Math.max(zfi.entrySoc, soc) : soc;
        if (soc <= zfi.entrySoc - hysteresisPct) {
          await capOff('soc_dropped', { soc, entrySoc: zfi.entrySoc });
          return;
        }
      }
      if (zfi.trigger !== 'export' && socOk && soc <= thresholdPct - hysteresisPct) {
        await capOff('soc_recovered', { soc });
        return;
      }

      if (meterFresh) {
        // Integrierender Regler: Ziel = leichter Netzbezug (targetImportW),
        // damit die Quantisierungs-/Latenzfehler in Richtung Bezug statt
        // Einspeisung fallen. err > 0 → zu wenig Bezug/Export → Limit senken.
        const signedGridW = importW - exportW;
        const err = targetImportW - signedGridW;
        if (Math.abs(err) > deadbandW) {
          zfi.limitPct = clampPct(zfi.limitPct - (100 * ZFI_GAIN * err) / refW);
        }
      }
      if (zfi.trigger === 'export') {
        // Review 38981710 P3: unter einer Kundengrenze (< 100 %) heißt „begrenzt nichts mehr“: an der Obergrenze.
        zfi.clearStreak = (meterFresh && zfi.limitPct >= upperPct && exportW <= deadbandW) ? (zfi.clearStreak || 0) + 1 : 0;
        if (zfi.clearStreak >= ZFI_EXPORT_CLEAR_TICKS) {
          await capOff('export_cleared', { soc: Number.isFinite(soc) ? soc : null });
          return;
        }
      }
      // Meter stale → Limit einfrieren, aber weiter schreiben: der Write
      // refresht das RvrtTms-Fenster (sonst verfiele der Deckel mitten in der
      // Abregelung); Ena wird re-asserted (Gerät könnte nach eigenem Revert
      // oder Neustart auf Normalbetrieb zurückgefallen sein).
      // saveRestore (keine Rückfallzeit zu erneuern): nur bei Änderung ab 1 % oder alle 5 min schreiben.
      const nowW = Date.now();
      if (!sr || !Number.isFinite(zfi.lastPctWritten) || Math.abs(zfi.limitPct - zfi.lastPctWritten) >= 1
          || nowW - (zfi.lastWriteAt || 0) >= ZFI_REASSERT_MS) {
        await zfiWrite(w, 'wMaxLimPct', pctConf, zfi.limitPct);
        if (hasEna) await zfiWrite(w, 'wMaxLimEna', enaConf, enaOn);
        zfi.lastPctWritten = zfi.limitPct;
        zfi.lastWriteAt = nowW;
      }

      // Readback-Drift-Check (throttled): Steuerprioritäten am WR (IO-Steuerung >
      // dyn. Leistungsreduzierung > Modbus) können Writes still ignorieren.
      const now = Date.now();
      if (now - zfi.lastReadbackAt >= ZFI_READBACK_MS) {
        zfi.lastReadbackAt = now;
        try {
          const regs = await transport.mbRequest({
            fc: 3, host: pctConf.host, port: pctConf.port, unitId: pctConf.unitId,
            address: pctConf.address, quantity: 1, timeoutMs: pctConf.timeoutMs
          });
          const readPct = Number(regs?.[0]) * Number(pctConf.scale ?? 1);
          // Review 38981710 P3: saveRestore schreibt nur ab 1 % Änderung — verglichen wird mit dem zuletzt
          // GESCHRIEBENEN Wert, nicht mit dem laufenden Reglerwert.
          const wrotePct = sr && Number.isFinite(zfi.lastPctWritten) ? zfi.lastPctWritten : zfi.limitPct;
          if (Number.isFinite(readPct) && Math.abs(readPct - wrotePct) > 1) {
            pushLog('zero_feedin_readback_mismatch', {
              wrotePct: Number(wrotePct.toFixed(2)), readPct: Number(readPct.toFixed(2))
            }, 'warn');
          }
        } catch { /* Readback ist Diagnose — nie den Regel-Tick brechen */ }
      }
    } catch (e) {
      const zfi = zfiState();
      const now = Date.now();
      if (now - zfi.lastErrLogAt >= ZFI_ERRLOG_MS) {
        zfi.lastErrLogAt = now;
        pushLog('zero_feedin_write_error', { error: e?.message || String(e) }, 'warn');
      }
    } finally {
      zfiBusy = false;
    }
  }

  // ---------------------------------------------------------------------------
  // Feste Einspeisegrenze auf Geräten ohne Einspeisebegrenzer (2026-10-20,
  // services/feed-in-cap): nur Erzeugungsgrenze SunSpec WMaxLimPct (Fronius).
  // Regelt die Erzeugung so, dass die gemessene Einspeisung knapp unter der
  // Grenze bleibt (capLoopStep). Während einer Sperre (DV/Negativpreis) regelt
  // zeroFeedInTick allein; danach übernimmt diese Schleife wieder. Rückfall:
  // WMaxLimPct_RvrtTms — die gesetzliche Grenze muss zusätzlich im Gerät stehen.
  // ---------------------------------------------------------------------------
  let ficBusy = false;
  async function feedInCapTick() {
    if (ficBusy || stopping) return;
    ficBusy = true;
    const fic = (state.ctrl._fic ??= { capActive: false, limitPct: null, below: 0, lastErrLogAt: 0 });
    try {
      const cfg = getCfg();
      const limitW = ctx.feedInCap?.limitForLoop?.() ?? null;
      const pctConf = cfg.controlWrite?.wMaxLimPct;
      const enaConf = cfg.controlWrite?.wMaxLimEna;
      const rvrtConf = cfg.controlWrite?.wMaxLimPctRvrtTms;
      const blocked = state.ctrl._lastDvFeedIn === false || state.ctrl._zfi?.capActive === true;
      // Not-Halt: die Regelschleife der festen Grenze nur, wenn ihre Klasse
      // weiterläuft (policy.js feedInCapLoop) — sonst EINMAL abräumen, dann still.
      if (state.ctrl.discretionaryWritesPaused && !notHaltContinues('feedInCapLoop')) {
        if (fic.capActive) {
          fic.capActive = false; fic.limitPct = null; fic.below = 0;
          if (!blocked && enaConf?.address != null) {
            const halt = { run: admitInverterRun('zfi', 'emergency_stop_release'), cfg, source: 'feed_in_cap' };
            try { await zfiWrite(halt, 'wMaxLimEna', enaConf, 0, 'haltNeutralize'); } catch (e) {
              pushLog('feed_in_cap_loop_error', { error: e?.message || String(e), phase: 'nothalt_release' }, 'warn');
            }
          }
          pushLog('feed_in_cap_loop_off', { reason: 'emergency_stop' });
        }
        return;
      }
      // Lauf-Zulassung direkt nach der Not-Halt-Prüfung (im Not-Halt nur, wenn die Klasse feedInCapLoop weiterläuft).
      const w = {
        run: admitInverterRun('zfi', state.ctrl.discretionaryWritesPaused ? 'feedInCapLoop' : null),
        cfg, source: 'feed_in_cap',
      };
      if (limitW == null || blocked || transport.type !== 'modbus') {
        // Keine Grenze mehr: eigene Drosselung abräumen. Bei Sperre übernimmt
        // zeroFeedInTick die Register — hier nur den eigenen Zustand vergessen.
        if (fic.capActive && limitW == null && !blocked && enaConf?.address != null) await zfiWrite(w, 'wMaxLimEna', enaConf, 0, 'autoRestore');
        if (fic.capActive) pushLog('feed_in_cap_loop_off', { reason: blocked ? 'blocked' : 'no_limit' });
        fic.capActive = false; fic.limitPct = null; fic.below = 0;
        return;
      }
      // A23 b: Frische des Zählers monoton (Empfangszeit im Einspeisegrenzen-Dienst); ohne Dienst wie bisher.
      const meterFresh = typeof ctx.feedInCap?.meterFresh === 'function'
        ? ctx.feedInCap.meterFresh()
        : state.meter?.ok === true && (Date.now() - Number(state.meter.updatedAt || 0)) < 15000;
      const act = capLoopStep(fic, {
        exportW: state.victron?.gridExportW, importW: state.victron?.gridImportW, limitW,
        refW: getPowerLimits(cfg).limits.inverterMaxPowerW, pvW: state.victron?.pvTotalW, meterFresh
      });
      if (!act.write) return;
      if (act.ena === 0) {
        await zfiWrite(w, 'wMaxLimEna', enaConf, 0, 'autoRestore');
        pushLog('feed_in_cap_loop_off', { reason: 'below_limit', limitW });
        return;
      }
      try {
        // Rückfallzeit zuerst: ohne sie bliebe die Drosselung nach einem
        // DVhub-Ausfall unbegrenzt stehen.
        if (act.enter && rvrtConf?.enabled && rvrtConf.address != null) {
          await zfiWrite(w, 'wMaxLimPctRvrtTms', rvrtConf, Number(cfg.zeroFeedIn?.revertTimeoutS ?? 300));
        }
        await zfiWrite(w, 'wMaxLimPct', pctConf, act.limitPct);
        await zfiWrite(w, 'wMaxLimEna', enaConf, 1);
      } catch (e) {
        // Einstieg nicht vollständig geschrieben → beim nächsten Takt neu einsteigen
        // (mit Rückfallzeit), statt ohne sie weiterzuregeln.
        if (act.enter) { fic.capActive = false; fic.limitPct = null; fic.below = 0; }
        throw e;
      }
      if (act.enter) {
        pushLog('feed_in_cap_loop_on', { limitW, limitPct: Number(act.limitPct.toFixed(2)), exportW: state.victron?.gridExportW });
        telemetrySafeWrite(() => ctx.telemetryStore?.writeControlEvent({
          eventType: 'feed_in_cap_loop_on', target: 'wMaxLimPct', valueNum: Number(act.limitPct.toFixed(2)),
          reason: 'feed_in_cap', source: 'runtime', meta: { limitW }
        }));
      }
    } catch (e) {
      if (Date.now() - fic.lastErrLogAt >= ZFI_ERRLOG_MS) {
        fic.lastErrLogAt = Date.now();
        pushLog('feed_in_cap_loop_error', { error: e?.message || String(e) }, 'warn');
      }
    } finally {
      ficBusy = false;
    }
  }

  // ---------------------------------------------------------------------------
  // Timer lifecycle (modeled on polling.js)
  // ---------------------------------------------------------------------------

  function scheduleEvaluateLoop() {
    const cfg = getCfg();
    evalTimeout = setTimeout(async () => {
      try { await evaluateSchedule(); }
      catch (e) { pushLog('schedule_eval_error', { error: e.message }); }
      if (!stopping) scheduleEvaluateLoop();
    }, Math.max(5000, Number(cfg.schedule.evaluateMs || 15000)));
  }

  function start() {
    stopping = false;
    evaluateSchedule().catch(e => pushLog('schedule_eval_error', { error: e.message }));
    scheduleEvaluateLoop();
    // Zero-Feed-in-Deckel: fester 5-s-Takt (Regelkreis-Kadenz wie der Victron-
    // Setpoint-Pfad). Der Tick guarded sich selbst heraus, wenn das Profil das
    // Feature nicht deklariert — auf Victron-Anlagen bleibt er ein No-op.
    zfiInterval = safeInterval('schedule-eval.zero-feedin',
      () => {
        // Erst die Sperre (zfi), dann die feste Einspeisegrenze — nie gleichzeitig.
        zeroFeedInTick().catch(() => { /* zfi loggt selbst (throttled) */ })
          .then(() => feedInCapTick()).catch(() => {});
      },
      ZFI_TICK_MS);
    // Sungrow-EMS-Regler im eigenen, schnelleren Takt nachführen (Punkt 2): ruht ohne Profil; intern adaptiv 1–5 s.
    sungrowTickInterval = safeInterval('schedule-eval.sungrow-tick',
      () => { sungrowEms.tick().catch(() => {}); },
      SUNGROW_TICK_MS);
    // Registry-Aktuatoren im selben Takt (Rahmen 06.12.2026): ohne Profil ein No-op, intern regelt jeder höchstens
    // alle regulateEveryMs; im Not-Halt kein Takt.
    batteryActuatorTickInterval = safeInterval('schedule-eval.battery-actuator-tick',
      () => { batteryActuators.tick().catch(() => {}); },
      SUNGROW_TICK_MS);
  }

  function stop() {
    stopping = true;
    if (evalTimeout) { clearTimeout(evalTimeout); evalTimeout = null; }
    if (zfiInterval) { clearInterval(zfiInterval); zfiInterval = null; }
    if (sungrowTickInterval) { clearInterval(sungrowTickInterval); sungrowTickInterval = null; }
    if (batteryActuatorTickInterval) { clearInterval(batteryActuatorTickInterval); batteryActuatorTickInterval = null; }
    // Bewusst KEIN Modbus-Write im Stop-Pfad (Shutdown-Hänger-Historie) — ein
    // aktiver Deckel am Gerät verfällt über WMaxLimPct_RvrtTms von selbst.
  }

  return { evaluateSchedule, applyControlTarget, applyDvVictronControl, applyDvFeedInLimit, zeroFeedInTick, feedInCapTick, start, stop, floorHandoff, sungrowEms, batteryActuators };
}
