// services/optimizer/eos-config-sync.js — Phase 21 (operator request 2026-05-23).
//
// Pushes DVhub's optimizer/battery/inverter settings into EOS via the
// path-based PUT /v1/config/{section} endpoint. Without this, EOS keeps its
// bootstrap defaults (8 kWh battery, 5 kW charge, 0% min-SoC, 10 kW inverter)
// regardless of what DVhub knows about the operator's actual hardware — so
// the genetic optimizer produces plans for a fictional appliance.
//
// Triggered from server.js:saveAndApplyConfig() (fire-and-forget) and once
// at boot when EOS first reports healthy. Same defensive contract as
// eos-adapter.js: never throws, returns { ok, applied, errors }.

import { isGridChargeLicensed } from './grid-storage.js';
import { resolveEvDeparture } from './ev-departure.js';
import { effectiveInverterCurve } from '../inverter-efficiency/calibrator.js';
import { computeEvRegistration } from './ev-registration.js';
import { buildEosHomeAppliances } from './eos-devices.js';
import { getPowerLimits } from '../power-limits.js';
// Netzanschluss: Ladeleistung aus dem Netz, mit der EOS planen darf (Behelf).
import { eosGridChargeCapW, eosGridImportLimitW, victronLimitExtra } from '../grid-connection/index.js';
import { eosPeakShavingTargetW } from '../peak-shaving/index.js';

// Peak Shaving (P2, Christin 24.11.2026): wirksames Regelziel für EOS — vom
// Dienst (ggf. an die erreichte Spitze angepasst, P3), sonst aus der Config.
// null = Peak Shaving nicht aktiv → EOS bekommt nur die Netzanschluss-Grenze.
function peakShavingEosTarget(ctx, cfg) {
  try {
    if (typeof ctx?.peakShaving?.eosTargetW === 'function') return ctx.peakShaving.eosTargetW(cfg);
  } catch { /* Fallback unten */ }
  return eosPeakShavingTargetW(cfg);
}
// Zweite GX am selben Anschluss: Planung sieht beide Akkus als einen.
import { planningCfg, planningMinSocPct } from '../multi-gx/planning.js';
import { loadSchedulableDevices } from '../devices/schedulable.js';
import http from 'node:http';

import { createEosCapabilityProbe, EOS_FLAVOR, blockedEosWrite, isOhmrakel42Answer, ohmEvFieldsInAnswer, EOS_EV_CHARGE_START_FIELD, EOS_EV_SOC_VALUE_FIELD, EOS_GRID_IMPORT_LIMIT_FIELD, validSocValueSteps } from './eos-capabilities.js';
import {
  buildOhmDeviceTasks, buildOhmExpectation, buildOhmOptimizationTasks, isOhmState, ohmHomeAppliances, ohmLimitations, ohmProfileTasks, verifyOhmProfile,
  ohmVehicleBody, OHM_NATIVE_SOLUTION_PATH, verifyOhmConfig, verifyOhmSolution,
} from './eos-ohmrakel.js';
import { configuredMaxSocPct, resolveEvTargets } from './ev-targets.js';
import { evChargeRates, onePhaseChargingAvailable, resolveEvccBridgeConfig, effectiveEvMaxChargeW } from './eos-evcc-bridge.js';
import { dvhubTriggersEosRuns } from './eos-run-trigger.js';
import { requestHostname } from '../host-address.js';
import { resolveEosProxy } from './eos-adapter.js';
import { EOS_DEFAULT_TAIL_HOURS, resolveEosTailHours } from './eos-forecast-bridge.js';

const TIMEOUT_MS = 8_000;
const BATTERY_DEVICE_ID = 'battery1';   // EOS default — mirrors what EOS bootstraps.
const INVERTER_DEVICE_ID = 'inverter1'; // EOS default — same.
// Standard 11-step charge-rate grid used by EOS GENETIC (0 .. 1 in 0.1 steps).
const DEFAULT_CHARGE_RATES = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0];

/**
 * Split a round-trip efficiency into a symmetric charge/discharge pair.
 * DVhub stores one round-trip number; EOS wants two. sqrt(rt) gives a
 * symmetric split that round-trips back to the original.
 *
 * @param {number} rt - round-trip efficiency, expected in (0, 1].
 * @returns {number} per-direction efficiency in (0, 1].
 */
function splitRoundTripEff(rt) {
  if (!Number.isFinite(rt) || rt <= 0 || rt > 1) return 0.94; // safe symmetric default
  return Math.sqrt(rt);
}

/**
 * Whether the operator is currently licensed for grid-arbitrage charging
 * (Netzbezug zum Akku-Laden). Allowed only with MisPel "pauschal" or
 * "abgrenzung" mode and the operator's explicit allowGridCharge consent.
 *
 * Without this gate the genetic algo MUST NOT see AC charge rates — otherwise
 * it would happily pencil in grid→battery transfers that are §14a-illegal
 * for vanilla self-consumption operators.
 *
 * @param {object} cfg
 * @returns {boolean}
 */
function isGridArbitrageLicensed(cfg) {
  // Nur Netzspeicher: der Schalter allein; PV-Anlage: Schalter + MiSpeL-Modus.
  return isGridChargeLicensed(cfg);
}

/**
 * Build the EOS batteries array from a DVhub config object. Returns a single
 * battery entry — DVhub only ever models one home-battery bank. Keeps the
 * EOS measurement_key_* fields untouched (EOS regenerates them itself when
 * device_id is preserved).
 *
 * charge_rates encodes whether AC-from-grid charging is a legal option in
 * the genetic search space:
 *   - Arbitrage-licensed → full 11-step grid [0.0 … 1.0] so the algo can pick
 *     partial charge powers when night-spot < day-spot − charges_kwh.
 *   - Otherwise → [1.0] only; combined with the discharge_hours_bin encoding
 *     this leaves Idle and DC-from-PV-Charge as the only positive states.
 *
 * @param {object} cfg - DVhub raw config (from getCfg()).
 * @returns {Array<object>}
 */

export const EOS_MEASUREMENT_HISTORIC_HOURS = 48;
export const EOS_AUTOSAVE_INTERVAL_SEC = null;
export const EOS_FITNESS_CACHE_MAX_ENTRIES = 0;
export const EOS_SOLUTION_READY_PATH = '/api/eos/solution-ready';

/**
 * Fitness-Cache-Grenze für EOS aus optimizer.eosFitnessCacheMaxEntries:
 * 0/leer = aus (Standard), N > 0 = höchstens N Einträge. Unbegrenzt gibt es
 * bewusst nicht (RAM).
 */
export function eosFitnessCacheMaxEntries(cfg) {
  const n = Math.floor(Number(cfg?.optimizer?.eosFitnessCacheMaxEntries));
  return Number.isFinite(n) && n > 0 ? n : EOS_FITNESS_CACHE_MAX_ENTRIES;
}

/**
 * Adresse, an die EOS jeden fertigen Lauf meldet (ems.notify_url). Nur wenn
 * EOS auf derselben Box läuft (Loopback) — dann erreicht EOS DVhub sicher über
 * 127.0.0.1, auch im Container (beide im Host-Netz). Sonst null: DVhub fragt
 * wie bisher selbst nach.
 */
export function eosNotifyUrl(cfg, eosUrl) {
  let host;
  try { host = new URL(eosUrl).hostname; } catch { return null; }
  if (!['127.0.0.1', 'localhost', '[::1]', '::1'].includes(host)) return null;
  const port = Number(cfg?.httpPort) > 0 ? Number(cfg.httpPort) : 8080;
  return `http://127.0.0.1:${port}${EOS_SOLUTION_READY_PATH}`;
}
export const EOS_SELF_CONSUMPTION_INTERPOLATOR = 'numpy';
export function buildEosBatteries(cfg, opts = {}) {
  const opt = cfg?.optimizer || {};
  const eff = splitRoundTripEff(opt.roundTripEfficiency);
  const costs = cfg?.userEnergyPricing?.costs || {};
  // ct/kWh → €/kWh. Defaults to 0 (EOS bootstrap value) so a missing pricing
  // block doesn't accidentally penalise battery dispatch.
  // Nur der Akku-Basispreis, OHNE den pauschalen Verlustaufschlag
  // (costs.batteryLossMarkupPct, Christin 02.11.2026): EOS rechnet Lade- und
  // Entladeverluste über charging_/discharging_efficiency selbst — mit dem
  // Aufschlag zählten sie doppelt. Der Aufschlag bleibt für DVhubs eigene
  // Kostenrechnung (Preisvergleich, Historie).
  const baseCt = Number(costs.batteryBaseCtKwh) || 0;
  const levelisedEurKwh = baseCt / 100;

  const chargeRates = isGridArbitrageLicensed(cfg) ? DEFAULT_CHARGE_RATES : [1.0];

  return [{
    device_id: BATTERY_DEVICE_ID,
    capacity_wh: Number(opt.batteryCapacityWh) || 8000,
    charging_efficiency: eff,
    discharging_efficiency: eff,
    levelized_cost_of_storage_kwh: Number(levelisedEurKwh.toFixed(6)),
    // EOS uses ONE power cap for both charge and discharge (battery.py applies
    // max_charge_power_w to discharge_energy too). The battery→grid export must
    // never exceed the operator's AC discharge limit (maxDischargeW, e.g. 16 kW),
    // because the inverter would otherwise over-pull the battery to hold a high
    // AC setpoint when PV drops intra-slot. So prefer maxDischargeW as the EOS
    // cap; charging is then modelled at the same (slightly lower) bound, which is
    // immaterial (PV rarely charges >16 kW and grid charge is disabled). Falls
    // back to maxChargeW, then a safe 5 kW default.
    max_charge_power_w: Number(opt.maxDischargeW) || Number(opt.maxChargeW) || 5000,
    // DVhub has no min_charge_power_w setting — leave EOS default (50 W is
    // a sane modulation floor for most hybrid inverters; configurable later).
    min_charge_power_w: 50,
    charge_rates: chargeRates,
    // Single-floor model (2026-06-16): EOS discharges down to DVhub's hard floor
    // (optimizer.hardFloorSocPct, = the live Victron BMS min). The caller passes
    // that floor via opts.minSocPct; fall back to the configured hard floor, then
    // a safe 5%. (The legacy soft optimizer.minSocPct knob was retired.)
    min_soc_percentage: Number.isFinite(Number(opts.minSocPct)) ? Number(opts.minSocPct) : (Number(opt.hardFloorSocPct) || 5),
    max_soc_percentage: Number(opt.maxSocPct) || 100,
  }];
}

/**
 * Build the EOS electric-vehicle device list (only used when the operator
 * enables EV optimization via cfg.optimizer.eosOptimizeEv). Mirrors the EOS
 * 'ev11' defaults; overridable via cfg.optimizer.ev{CapacityWh,MaxChargeW,
 * MinSocPct}. Charge_rates are the 11-step grid so the genetic algo can pick a
 * partial charge power per slot.
 *
 * @param {object} cfg
 * @returns {Array<object>}
 */
export function buildEosElectricVehicles(cfg, { supportsDeadline = false, supportsChargeStart = false, supportsSocValue = false, chargeStartAt = null, targets = null, onePhaseCharging = false, nowMs = Date.now() } = {}) {
  const opt = cfg?.optimizer || {};
  // Abfahrt + Ziel (ev-departure.js). Ist sie an, ersetzt ihr Ziel den
  // allgemeinen Ziel-SoC. Die Uhrzeit (min_soc_deadline_datetime, EOS 0.4)
  // geht nur mit supportsDeadline mit — der Abgleich setzt es immer.
  // targets (ev-targets.js, seit 1.0.10): vorausschauendes Mindestziel,
  // Max-Ladestand und Wertstufen; ohne targets wie bis 1.0.9.
  const departure = resolveEvDeparture(cfg, nowMs);
  const fallbackMinSoc = Number.isFinite(Number(opt.evMinSocPct)) ? Number(opt.evMinSocPct) : 70;
  const ev = {
    device_id: 'ev11',
    capacity_wh: Number(opt.evCapacityWh) || 50000,
    charging_efficiency: 0.88,
    discharging_efficiency: 0.88,
    // Wirksame Höchstleistung (einphasiges Auto: Schieflast-Grenze) — dieselbe,
    // mit der die Brücke EOS' Anteil in Leistung umrechnet.
    max_charge_power_w: effectiveEvMaxChargeW(cfg),
    min_charge_power_w: 50,
    // Nur Stufen, die die Wallbox fahren kann (dreiphasig ab Mindeststrom,
    // mit Phasenumschaltung auch einphasig) — eos-evcc-bridge.js evChargeRates.
    charge_rates: (() => {
      const bc = resolveEvccBridgeConfig(cfg);
      return evChargeRates({ maxChargeW: bc.maxChargeW, minCurrentA: bc.minCurrentA, maxCurrentA: bc.maxCurrentA, phases: bc.phases, onePhase: onePhaseCharging === true, onePhaseMaxA: bc.onePhaseMaxA });
    })(),
    min_soc_percentage: targets ? targets.minSocPct
      : (departure.enabled && departure.targetSocPct !== null ? departure.targetSocPct : fallbackMinSoc),
    max_soc_percentage: targets && Number.isFinite(Number(targets.maxSocPct)) ? Number(targets.maxSocPct) : 100,
  };
  // Immer mitsenden, wo EOS das Feld kennt — auch null: sonst bliebe eine
  // abgeschaltete oder vergangene Abfahrt in EOS stehen.
  if (supportsDeadline) ev.min_soc_deadline_datetime = departure.enabled ? departure.departureAt : null;
  // Fruehester Ladestart (Vorplanung, ev-registration.js): nur wo EOS das Feld
  // kennt — dort immer, auch null, damit kein alter Ladestart stehen bleibt.
  if (supportsChargeStart) ev[EOS_EV_CHARGE_START_FIELD] = chargeStartAt || null;
  // Wert der Energie über dem Mindestziel: nur wo EOS das Feld kennt — dort
  // immer, ohne Stufen als null (keine alte Wertung bleibt stehen).
  // Dieselben Regeln wie EOS (validSocValueSteps) — Ungültiges geht als null.
  if (supportsSocValue) ev[EOS_EV_SOC_VALUE_FIELD] = validSocValueSteps(targets?.steps, { capacityWh: ev.capacity_wh });
  return [ev];
}

/**
 * Build the EOS optimization section. interval=900 (15-min slots) gives DV
 * operators the EPEX day-ahead-2024 resolution; EOS 0.4 accepts it natively
 * (optimization.genetic.interval_sec ∈ {900, 3600}). Default stays 3600 for
 * safety; operators opt-in via optimizer.eosOptimizationIntervalSec.
 *
 * @param {object} cfg
 * @returns {object}
 */
export function buildEosOptimization(cfg) {
  const opt = cfg?.optimizer || {};
  const intervalSec = Number(opt.eosOptimizationIntervalSec);
  const interval = [900, 1800, 3600].includes(intervalSec) ? intervalSec : 3600;
  return { interval };
}

/**
 * Pick a sane genetic-sizing tuple for the chosen slot resolution.
 *
 * The genetic algo's wallclock scales (roughly) linearly with
 *   generations × individuals × slot_count.
 *
 * At interval=3600, slot_count=48 with the upstream default (gens=400,
 * pop=300) runs in ~10-30s — fine. At interval=900, slot_count jumps to 192
 * AND the genome doubles in length per step (charge+EV vectors), so the
 * upstream defaults push wallclock to 10-15min per cycle (verified
 * empirically on prod 2026-05-24). EOS' ems.interval is 300s by default, so
 * a >5min genetic run completely starves the loop and the operator never
 * sees a fresh plan.
 *
 * The diminishing-returns knee for this problem class is around
 * generations=100 / individuals=200 at 15-min — fitness gain past that is
 * <1%. We shrink both at high slot counts so 15-min Direktvermarktung stays
 * under ems.interval. Operator can still override via genetic.generations /
 * genetic.individuals if they want longer runs.
 *
 * @param {number} intervalSec
 * @returns {{generations: number, individuals: number}}
 */
/**
 * Generationen je Lauf, wenn optimizer.eosGeneticGenerations leer oder 0 ist
 * (Christin 05.11.2026: „bei unseren normalen Installationen bei 200
 * bleiben“). Gemessen: 400 statt 200 bringt praktisch nichts (Prod
 * 29.10.2026); 100 nur auf Auswahl für schwache Hardware — mit Steuerzeitraum
 * „automatisch“ auf 305 Tagen gleichauf bei etwa einem Viertel der Rechenzeit
 * (eos-bench JAHRESRECHNUNG-2026.md). Bis 1.0.9 war der Standard 400.
 */
export const EOS_DEFAULT_GENERATIONS = 200;

export function pickGeneticSizing(intervalSec, generationsOverride) {
  // Operator preference 2026-05-24: at 15-min resolution we'd rather have a
  // high-quality plan once an hour than a degraded plan every 5min. PV/load/
  // spot inputs don't shift fast enough to warrant a sub-hourly refresh at
  // this granularity. Hourly EMS-runs (see pickEmsIntervalSec) give the
  // genetic algo enough wallclock for the full upstream sizing even at
  // 192-slot horizons.
  // Kleine Boards (2026-10-03, eHive: Cortex-A55, gedrosselt ~600 MHz): 400
  // Generationen dauerten ~45 min. Im Pi-Test lieferten 300×200 denselben Plan
  // in der halben Zeit — optimizer.eosGeneticGenerations (50–1000) erlaubt das.
  const g = Number(generationsOverride);
  const generations = Number.isFinite(g) && g > 0 ? Math.min(1000, Math.max(50, Math.round(g))) : EOS_DEFAULT_GENERATIONS;
  return { generations, individuals: 300 };
}

/**
 * EMS tick interval — how often the energy-management loop fires a fresh
 * genetic optimization. By default it is derived from (and slowed to suit) the
 * slot resolution: at 15-min slots a run is heavy, so the auto value is 3600s
 * (1 run/hour) to keep the loop from stomping on itself.
 *
 * Operator override (optimizer.eosEmsIntervalSec, 2026-06-08): DECOUPLE the EMS
 * tick from the slot resolution so 15-min slots can be re-planned more often
 * than hourly. A run measures ~6 min on prod, so 30-min ticks (1800s) are safe
 * and give slower hardware (e.g. a Raspberry-Pi EOS host) comfortable headroom.
 * Clamped to [300, 7200]; 0 / non-finite → fall back to the auto value.
 *
 * @param {number} intervalSec  the slot resolution from buildEosOptimization
 * @param {number} [overrideSec] explicit operator ems.interval (optimizer.eosEmsIntervalSec)
 * @returns {number}             ems.interval in seconds
 */
export function pickEmsIntervalSec(intervalSec, overrideSec) {
  const o = Number(overrideSec);
  if (Number.isFinite(o) && o > 0) return Math.min(7200, Math.max(300, Math.round(o)));
  if (intervalSec === 900) return 3600;
  if (intervalSec === 1800) return 1800;
  return 300; // hourly — upstream default
}

/**
 * Kurvenfelder für EOS. DVhub kalibriert relativ zu seiner Nennleistung
 * (curve.pnomW); EOS bezieht den Lastanteil auf max_power_w des Wechselrichters.
 * Deshalb umrechnen: x_eos = x · pnomW / maxPowerW. Punkte über 1 fallen weg
 * (EOS lässt nur [0, 1] zu). Bleiben < 2 Punkte, wird keine Kurve gesendet.
 */
export function eosEfficiencyCurveFields(curve, maxPowerW) {
  const none = { dc_to_ac_efficiency_curve: null };
  if (!curve || !Array.isArray(curve.points) || !(maxPowerW > 0) || !(curve.pnomW > 0)) return none;
  const k = curve.pnomW / maxPowerW;
  const round4 = (v) => Math.round(v * 1e4) / 1e4;
  const points = [];
  for (const [x, eta] of curve.points) {
    const fx = round4(x * k);
    if (fx < 0 || fx > 1) continue;
    if (points.length && fx <= points[points.length - 1][0]) continue;
    points.push([fx, eta]);
  }
  if (points.length < 2) return none;
  const out = { dc_to_ac_efficiency_curve: points };
  if (Number.isFinite(curve.referenceFrac)) {
    out.dc_to_ac_efficiency_reference_load_fraction = Math.min(1, Math.max(0, round4(curve.referenceFrac * k)));
  }
  return out;
}

/**
 * EOS-Mindest-SoC (%): der höhere aus dem Live-Mindest-SoC des Geräts und der
 * eingestellten Untergrenze (optimizer.hardFloorSocPct). Unter keinen der beiden
 * entlädt DVhub; null, undefined und '' sind „nicht vorhanden“, nicht 0. Ohne
 * beide 5 %.
 */
export function resolveEosMinSocPct(liveMinSocPct, hardFloorSocPct) {
  const present = [liveMinSocPct, hardFloorSocPct]
    .filter((v) => v !== null && v !== undefined && v !== '')
    .map(Number)
    .filter(Number.isFinite);
  return present.length ? Math.max(...present) : 5;
}

/**
 * Build the EOS inverters array. max_power_w is the inverter nameplate from the
 * GUI field „Wechselrichter-Nennleistung“ (optimizer.inverterMaxPowerW, via
 * getPowerLimits), else the shared 10 kW default. AC→DC stays 1.0, DC→AC comes
 * from the calibrated curve when there is one.
 *
 * @param {object} cfg
 * @returns {Array<object>}
 */
export function buildEosInverters(cfg, { curve = null, curveSupported = false, gridImportLimitSupported = false, gridConnectionExtra = {} } = {}) {
  // max_power_w is the inverter's TOTAL AC throughput cap (PV + battery feed-in
  // together); it keeps the battery→grid CO-EXPORT (inverter.py Case 1) from
  // planning an unrealistically high combined feed-in. Support-Fall 2026-10-15:
  // there was no GUI field, so every plant got 10 kW, and optimizer.mispel.pvKwp
  // (MiSpeL green-power limit, unrelated — and PV kWp ≠ inverter AC power)
  // silently shifted the plan. Now only the nameplate counts, else the default.
  const maxPowerW = getPowerLimits(cfg).limits.inverterMaxPowerW;
  // Grid→battery (AC) charging is §14a-illegal for vanilla self-consumption
  // operators, so HARD-DISABLE it unless grid-arbitrage is licensed
  // (allowGridCharge + MisPel pauschal/abgrenzung). max_ac_charge_power_w=0
  // makes EOS' simulate() set ac_charging_possible=False → ac_charge_hours are
  // zeroed, so the genetic can never pencil in a grid→battery transfer.
  // IMPORTANT: this only blocks the AC (grid) charge path. PV→battery charging
  // goes through the inverter's DC-surplus path (process_energy + dc_charge),
  // which is untouched — the battery still charges from PV, just never from the
  // grid. The charge_rates gate in buildEosBatteries alone was insufficient
  // ([1.0] still left a factor-1.0 AC-charge state in the genetic search).
  const gridChargeAllowed = isGridArbitrageLicensed(cfg);
  return [{
    device_id: INVERTER_DEVICE_ID,
    max_power_w: maxPowerW,
    battery_id: BATTERY_DEVICE_ID,
    // AC→DC (Laden) wird nicht gemessen — bleibt 1.0, die Ladeverluste stecken
    // in charging_efficiency des Akkus.
    ac_to_dc_efficiency: 1.0,
    // DC→AC: autonom kalibriert (services/inverter-efficiency). Ohne freigegebene
    // Kurve 1.0 wie bisher. Mit Kurve der energiegewichtete Mittelwert über alle
    // gemessenen Entladungen (Σ AC / Σ DC) — offizielles EOS kennt nur eine
    // Konstante; die Kurve selbst geht mit, sobald EOS sie annimmt.
    dc_to_ac_efficiency: curve ? curve.referenceEta : 1.0,
    // Kennt EOS die Kurve (PR #1375 / DV-EOS rc1.4), geht sie selbst mit — sie
    // ersetzt dort dc_to_ac_efficiency. Ohne Kurve explizit null, damit eine
    // früher gesendete Kurve nicht stehen bleibt.
    ...(curveSupported ? eosEfficiencyCurveFields(curve, maxPowerW) : {}),
    // Kennt EOS die eigene Netzbezugs-Grenze, kürzt es selbst: dann volle
    // Ladeleistung und die Grenze; sonst der Behelf (eosAcChargeCapW).
    max_ac_charge_power_w: gridChargeAllowed
      ? (gridImportLimitSupported ? maxAcChargeW(cfg) : eosAcChargeCapW(cfg, gridConnectionExtra)) : 0,
    ...(gridImportLimitSupported ? { [EOS_GRID_IMPORT_LIMIT_FIELD]: eosGridImportLimitW(cfg, gridConnectionExtra) } : {}),
  }];
}

function maxAcChargeW(cfg) {
  const w = Number(cfg?.optimizer?.maxChargeW);
  if (w > 0) return w;
  // Ohne maxChargeW nicht null schicken — EOS übernimmt null nicht (merkt die
  // Laufzeit-Einstellung mit exclude_none), ein früherer Behelf-Wert bliebe
  // sonst stehen. Die Akku-Ladeleistung, mit der EOS ohnehin rechnet, begrenzt
  // nichts (Gesamtprüfung 7, P2).
  const opt = cfg?.optimizer || {};
  return Number(opt.maxDischargeW) || 5000;
}

/**
 * AC-Ladeleistung aus dem Netz für EOS: maxChargeW, mit eingetragenem
 * Netzanschluss höchstens Grenze − Abstand − Grundlast − E-Auto (falls EOS es
 * plant; services/grid-connection eosGridChargeCapW).
 *
 * BEHELF, konservativ, nur für ein EOS OHNE eigene Netzbezugs-Grenze
 * (Akkudoktor-EOS v0.4.0rc3 und upstream/main kennen keine). Kennt EOS
 * max_grid_import_power_w (unser EOS), bekommt es stattdessen die Grenze und
 * volle Ladeleistung (buildEosInverters). Sonst kann EOS Akku und E-Auto
 * gleichzeitig mit voller Leistung aus dem Netz laden lassen (06.11.2026:
 * 34,4 kW an einem 29-kW-Anschluss). Wird ersetzt, sobald EOS selbst eine
 * Bezugsgrenze kennt. Bewusst über den Wechselrichter und nicht über
 * battery max_charge_power_w: den nimmt EOS auch als Entladegrenze
 * (battery.py discharge_energy), und PV-Laden zieht nichts aus dem Netz.
 * DVhubs Wächter hält die Grenze an der Ausführung ohnehin ein.
 */
export function eosAcChargeCapW(cfg, extra = {}) {
  const raw = Number(cfg?.optimizer?.maxChargeW);
  const maxChargeW = raw > 0 ? raw : null;
  const gridCapW = eosGridChargeCapW(cfg, extra);
  if (gridCapW == null) return maxAcChargeW(cfg);
  return maxChargeW == null ? gridCapW : Math.min(maxChargeW, gridCapW);
}

/**
 * Geräteliste -> Abbildung nach device_id, wie EOS ab #1330 sie erwartet
 * (`devices.batteries.battery1` statt `devices.batteries[0]`). Benennt dabei
 * das Verschleiß-Feld mit um: `levelized_cost_of_storage_kwh` heißt dort
 * `levelized_cost_of_storage_amt_kwh` — beides kam mit demselben Umbau, an
 * v0.4.0rc1 gemessen. Ohne die Umbenennung kommen die Speicherkosten nicht an
 * und EOS rechnet Zyklen als kostenlos.
 *
 * Geräte ohne `device_id` fallen weg: EOS braucht den Schlüssel, und ein
 * Gerät ohne ihn wäre in der Abbildung nicht adressierbar.
 *
 * @param {Array<object>} list
 * @returns {Object<string, object>}
 */
function devicesAsMap(list) {
  const out = {};
  for (const dev of Array.isArray(list) ? list : []) {
    if (!dev || !dev.device_id) continue;
    const entry = { ...dev };
    if (Object.prototype.hasOwnProperty.call(entry, 'levelized_cost_of_storage_kwh')) {
      entry.levelized_cost_of_storage_amt_kwh = entry.levelized_cost_of_storage_kwh;
      delete entry.levelized_cost_of_storage_kwh;
    }
    out[dev.device_id] = entry;
  }
  return out;
}

/**
 * Internal HTTP helper. Mirrors eos-adapter.js — never throws, returns
 * { ok, data?, error? } so the caller can fan out per-section errors.
 */
function sendEosRequest(baseUrl, method, path, body) {
  return new Promise((resolve) => {
    try {
      const url = new URL(path, baseUrl);
      const headers = {};
      if (body !== undefined) headers['Content-Type'] = 'application/json';
      const req = http.request({
        hostname: requestHostname(url.hostname),
        port: url.port || 8503,
        path: url.pathname,
        method,
        headers,
        timeout: TIMEOUT_MS,
      }, (res) => {
        let chunks = '';
        res.on('data', (c) => { chunks += c; });
        res.on('end', () => {
          if (res.statusCode < 200 || res.statusCode >= 300) {
            resolve({ ok: false, error: `EOS HTTP ${res.statusCode}: ${chunks.slice(0, 200)}` });
            return;
          }
          try {
            resolve({ ok: true, data: chunks ? JSON.parse(chunks) : null });
          } catch {
            resolve({ ok: true, data: null });
          }
        });
      });
      req.on('error', (err) => resolve({ ok: false, error: err.message || 'EOS connect error' }));
      req.on('timeout', () => { req.destroy(); resolve({ ok: false, error: 'EOS timeout' }); });
      if (body !== undefined) req.write(JSON.stringify(body));
      req.end();
    } catch (err) {
      resolve({ ok: false, error: err.message || 'EOS request failed' });
    }
  });
}

const PROTECTIVE_LAST = 9;
/**
 * Reihenfolge nach einem EOS-Neustart: zuerst, was EOS bremst. EOS' eigene Läufe
 * aus, Netzstrom-Sperre (kein Akku-Verkauf), Wechselrichter mit Netzlade-Sperre
 * und Bezugsgrenze. Gelockertes und OPTIMIZATION bleiben an ihrer Stelle, damit
 * EOS nicht vor den Geräten rechnet.
 */
function protectiveRank({ section, body }) {
  if (section === 'ems/mode' && body === 'DISABLED') return 0;
  if (section === 'feedintariff/direct_marketing_enabled' && body === false) return 1;
  if (section === 'devices/max_inverters') return 2;
  if (section === 'devices/inverters') return 3;
  return PROTECTIVE_LAST;
}

/**
 * Create an EOS config-sync agent. Returns a single `sync()` function that
 * pushes battery + inverter config sections to EOS. Caller can pushLog the
 * structured result.
 *
 * @param {object} ctx - DI context with getCfg() and pushLog()
 * @returns {{ sync: () => Promise<{ok: boolean, applied: string[], errors: object}> }}
 */
export function createEosConfigSync(ctx) {
  const { getCfg, pushLog, state } = ctx;
  // Ein nicht eindeutiges EOS bekommt nichts geschrieben (auch persist, syncEv).
  const eosHttpRequest = async (baseUrl, method, path, body) => blockedEosWrite(state, method) ?? sendEosRequest(baseUrl, method, path, body);

  // Erkennung, ob ein EOS 0.4 antwortet (eos-capabilities.js). Ergebnis wird
  // gemerkt (5 min) und in state.optimizer.eos veröffentlicht, sodass
  // /api/optimizer/status zeigt, welche Fassung antwortet. Ältere Fassungen
  // bekommen nichts mehr geschrieben.
  const capabilityProbe = ctx.eosCapabilityProbe
    || createEosCapabilityProbe({ request: (baseUrl, method, path, body) => eosHttpRequest(baseUrl, method, path, body) });

  // Zuletzt gesehenes `supported` (nur von erreichbaren Erkennungen), damit
  // `eos_unsupported_version` nur beim Wechsel ins Log geht, nicht bei jedem Lauf.
  let lastSupported = null;

  // Was zuletzt erfolgreich an EOS ging (section → JSON), siehe sync().
  const SENT_CONFIG_TTL_MS = 30 * 60_000;
  const sentConfig = { baseUrl: null, at: 0, values: new Map() };
  // Zählt bei jedem Leeren hoch. Ein Abgleich, der davor begonnen hat, bricht
  // ab: Seine Werte gingen teils noch an das alte EOS, und er dürfte den Merker
  // nicht wieder füllen.
  let sentGeneration = 0;
  // Nach dem Leeren gehen die Schutzwerte zuerst raus (protectiveRank), bis alle
  // bestätigt sind.
  let protectFirst = false;
  function invalidateSentConfig() {
    sentConfig.values.clear();
    sentConfig.at = 0;
    sentGeneration += 1;
    protectFirst = true;
  }

  // EOS neu gestartet: Es kennt nur noch seine gespeicherte Config. Monitor und
  // Wache melden denselben Neustart nacheinander (gleicher Schlüssel), der
  // Merker wird dafür nur einmal geleert, sonst ginge alles doppelt raus.
  let lastRestartKey = null;
  function noteEosRestart(key = null) {
    if (key !== null && key === lastRestartKey) return;
    lastRestartKey = key;
    invalidateSentConfig();
  }
  // Fassung des letzten Abgleichs. Wechselt sie von oder zu OHMRAKEL42, gilt
  // nichts mehr als gesendet: ems/mode=DISABLED etwa ging ans alte EOS und
  // bliebe beim neuen sonst bis zu SENT_CONFIG_TTL_MS aus.
  let lastSyncFlavor = null;
  // Hat EOS nachweislich KEIN E-Auto (max_electric_vehicles = 0 quittiert)?
  // Erst dann darf der Behelf die Auto-Ladeleistung wieder freigeben — sonst
  // könnte EOS mit gelockerter Akku-Ladegrenze UND angemeldetem Auto planen
  // (Codex 0190570d, P2). Beim Start unbekannt: vorsichtig wie mit Auto.
  let evConfirmedOff = false;
  // Hat EOS das Auto nachweislich angemeldet (max_electric_vehicles = 1
  // quittiert)? Nur dann darf syncEv das Fahrzeug allein nachschreiben — sonst
  // stünde in EOS ein Fahrzeug bei „höchstens 0“ (Codex a06a107e, P2).
  // null = in diesem Lauf noch kein voller Abgleich (wie bisher erlaubt).
  let evRegistered = null;

  // OHMRAKEL42 (eos-ohmrakel.js): Soll des letzten Abgleichs. `rev` zählt jede
  // Änderung, damit ein Lauf erkennt, dass sich das Soll während des Rechnens
  // geändert hat — auch wenn es am Ende wieder gleich ist.
  const ohm = { tasks: null, expectation: null, profiles: [], key: null, rev: 0 };
  function setOhmTasks(tasks) {
    const expectation = tasks ? buildOhmExpectation(tasks) : null;
    const profiles = tasks ? ohmProfileTasks(tasks) : [];
    const key = expectation ? JSON.stringify([expectation, profiles]) : null;
    if (key !== ohm.key) ohm.rev += 1;
    Object.assign(ohm, { tasks, expectation, profiles, key });
  }
  function publishOhm(patch) {
    if (!state) return;
    state.optimizer = state.optimizer || {};
    state.optimizer.eosOhm = { ...(state.optimizer.eosOhm || {}), ...patch };
  }

  function publishCaps(caps) {
    if (state) {
      state.optimizer = state.optimizer || {};
      state.optimizer.eos = {
        flavor: caps.flavor, version: caps.version, reachable: caps.reachable,
        supported: caps.supported, reason: caps.reason, detectedAt: caps.detectedAt,
        inverterEfficiencyCurve: caps.inverterEfficiencyCurve === true,
        gridImportLimit: caps.gridImportLimit === true,
        fitnessCacheLimit: caps.fitnessCacheLimit === true,
        timezoneOverride: caps.timezoneOverride === true,
        selfConsumptionInterpolator: caps.selfConsumptionInterpolator === true,
        solutionNotify: caps.solutionNotify === true,
        startOnBoundary: caps.startOnBoundary === true,
        evChargeStart: caps.evChargeStart === true,
        evSocValue: caps.evSocValue === true,
      };
    }
    if (!caps.reachable) return;
    if (caps.supported === false && lastSupported !== false && pushLog) {
      pushLog('eos_unsupported_version', { version: caps.version, flavor: caps.flavor });
    }
    lastSupported = caps.supported;
  }
  const unsupportedResult = (caps) => ({
    ok: false, applied: [], errors: {}, skipped: 'eos_unsupported', reason: caps.reason,
    eos: { flavor: caps.flavor, version: caps.version, supported: false },
  });

  // Aktiver Boost der Erstplan-Wache ({ boostSec, restoreSec }) oder null.
  // Die Wache lebt im Optimizer-Dienst und meldet sich ueber ctx an.
  const activeEmsBoost = () => {
    try { return ctx.getEosEmsIntervalBoost?.() || null; } catch { return null; }
  };

  // Fahrzeug bei EOS anmelden? Nur, wenn es mitoptimiert werden soll UND
  // DVhub einen Ladestand hat. Sonst bricht 0.4 den ganzen Lauf ab ("Fresh
  // SoC missing for ev11", prod 2026-09-23) und auch der Hausakku bleibt ohne Plan.
  // Nur angesteckt (Standard) — ausser zur Vorplanung vor einer Ankunft, wenn
  // EOS einen Ladestart kennt (ev-registration.js).
  // Ergebnis steht in state.optimizer.eosEv (Panel + /api/optimizer/status).
  function decideEvRegistration(cfg, caps) {
    const decision = computeEvRegistration(ctx, cfg, { chargeStartSupported: caps?.evChargeStart === true });
    if (state) {
      state.optimizer = state.optimizer || {};
      const prev = state.optimizer.eosEv;
      state.optimizer.eosEv = decision;
      const { wanted, register, plugged, onlyWhenPlugged, reason } = decision;
      if (pushLog && wanted && !register && (!prev || prev.register !== false)) pushLog(plugged === true || !onlyWhenPlugged ? 'eos_ev_no_soc' : 'eos_ev_not_plugged', { reason, preplanBlocked: decision.preplanBlocked });
      if (pushLog && decision.mode === 'preplan' && prev?.mode !== 'preplan') {
        pushLog('eos_ev_preplan', { arrivalAt: decision.arrivalAt, chargeStartAt: decision.chargeStartAt, socPct: decision.socPct, socSource: decision.socSource });
      }
    }
    return decision;
  }
  // Ziele fürs Auto (ev-targets.js) — auch im Status (/api/ev, /api/optimizer/status).
  function evTargets(cfg, caps, decision) {
    let targets;
    try {
      targets = resolveEvTargets(ctx, cfg, { decision, valueSupported: caps?.evSocValue === true });
    } catch (e) {
      // Rechenfehler: lieber das bisherige Verhalten als gar kein Auto.
      if (pushLog) pushLog('eos_ev_targets_error', { error: e?.message || String(e) });
      targets = null;
    }
    if (state) {
      state.optimizer = state.optimizer || {};
      state.optimizer.evTargets = targets ? { ...targets, at: new Date().toISOString() } : null;
    }
    return targets;
  }
  const evDevices = (cfg, caps, decision) => buildEosElectricVehicles(cfg, {
    supportsDeadline: true,
    supportsChargeStart: caps?.evChargeStart === true,
    supportsSocValue: caps?.evSocValue === true,
    chargeStartAt: decision.chargeStartAt,
    targets: evTargets(cfg, caps, decision),
    onePhaseCharging: (() => { try { return onePhaseChargingAvailable(cfg, ctx.evccIntegration?.getLoadpoints?.() || []); } catch { return false; } })(),
  });

  async function sync({ redetected = false, evFieldsChecked = false } = {}) {
    const cfg = getCfg();
    const baseUrl = resolveEosProxy(cfg).url;

    // No-op when the operator has explicitly disabled the EOS bridge — avoids
    // log spam when EOS isn't running and the operator doesn't intend it to.
    // Review 2026-06-10 (B6): treat ABSENT eosProxy config as disabled too.
    // The old `=== false` check let installs without any eosProxy block
    // (undefined) run 10+ doomed HTTP calls against 127.0.0.1:8503 on every
    // config save — log flood at fleet scale. Explicit enabled:true required.
    if (!cfg?.optimizer?.eosProxy?.enabled) {
      return { ok: true, applied: [], errors: {}, skipped: 'eosProxy.enabled=false' };
    }

    // Fassung bestimmen, BEVOR irgendeine Aufgabe gebaut wird (siehe
    // eos-capabilities.js). Ein GET je Sync, nicht pro Aufgabe; das Ergebnis
    // wird 5 min gemerkt.
    const caps = await capabilityProbe.get(baseUrl);
    publishCaps(caps);
    // EOS antwortete beim Erkennen nicht (rechnet, Timeout) und es gibt keine
    // gemerkte Fassung: lieber diesen Lauf auslassen als blind schreiben.
    // Nächster Lauf holt es nach.
    if (!caps.reachable) {
      return { ok: false, applied: [], errors: { probe: 'eos_unreachable' }, skipped: 'eos_unreachable' };
    }
    // Kein EOS 0.4: gar nichts schreiben. Das alte Schema (Listen,
    // optimization.interval, charges_kwh …) pflegt DVhub nicht mehr.
    if (caps.supported === false) return unsupportedResult(caps);
    // EOS 0.4 führt Geräte als Abbildung nach device_id. Ein Listen-PUT
    // scheitert dort mit 400 ("Input should be a valid dictionary") — gemessen
    // am 20.09.2026 gegen v0.4.0rc1 — und EOS behält sein Bootstrap-Gerät.
    const asDevices = devicesAsMap;
    const isOhm = caps.flavor === EOS_FLAVOR.OHMRAKEL42;
    if (lastSyncFlavor !== null && lastSyncFlavor !== caps.flavor && [lastSyncFlavor, caps.flavor].includes(EOS_FLAVOR.OHMRAKEL42)) {
      invalidateSentConfig();
    }
    lastSyncFlavor = caps.flavor;

    // Single-floor model (2026-06-16): EOS min_soc = DVhub's ONE discharge floor.
    // Source of truth = the live Victron BMS min (the absolute level DVhub itself
    // discharges to); fall back to the configured optimizer.hardFloorSocPct, then
    // 5%. The legacy soft optimizer.minSocPct (10%) was retired from the UI — it
    // never governed the EOS path. (Rationale, operator request 2026-05-29: with
    // a 10% floor EOS would hit 10% overnight and *import from grid* to hold it
    // instead of riding down to 5% and refilling via PV.) NOTE: this flat floor
    // does NOT reserve overnight load — see the planned overnight-reserve work
    // (battery→grid arbitrage can still drain the pack and force a dawn import).
    // 2026-10-15: der HÖHERE aus Live-Wert und Untergrenze; fehlende Werte
    // zählen nicht (Profile ohne Live-Mindest-SoC liefern null — Number(null)
    // = 0 schickte EOS 0 % statt der eingestellten 5 %).
    const eosMinSocPct = planningMinSocPct(ctx, resolveEosMinSocPct(state?.victron?.minSocPct, cfg?.optimizer?.hardFloorSocPct));

    // Zweite GX-Anlage erreichbar → Akku und Wechselrichter beider Anlagen.
    const planCfg = planningCfg(ctx, cfg);
    // Anmeldung des E-Autos zuerst: der Behelf der Netzbezugs-Grenze zieht die
    // Auto-Ladeleistung nur ab, wenn EOS das Auto gerade plant (Fable R3 P3-3).
    const evDecision = decideEvRegistration(cfg, caps);
    // Für den Behelf zählt das Auto, solange EOS es haben könnte: angemeldet
    // werden soll, oder die Abmeldung ist noch nicht quittiert.
    const evForCap = evDecision.register === true || !evConfirmedOff;
    const batteries = buildEosBatteries(planCfg, { minSocPct: eosMinSocPct });
    const inverters = buildEosInverters(planCfg, {
      curve: effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.()),
      curveSupported: caps.inverterEfficiencyCurve === true,
      gridImportLimitSupported: caps.gridImportLimit === true,
      // Victron-Grenze (Reg. 2714) — EOS bekommt den wirksamen Wert.
      gridConnectionExtra: { ...victronLimitExtra(state, Date.now(), cfg), evPlanned: evForCap, peakShavingTargetW: peakShavingEosTarget(ctx, cfg) },
    });
    const optimization = buildEosOptimization(cfg);
    const geneticSizing = pickGeneticSizing(optimization.interval, cfg?.optimizer?.eosGeneticGenerations);

    // Phase 21 hotfix (2026-05-23): provider auto-flip REVERTED. The
    // earlier idea (auto-set elecprice/load/pvforecast/feedintariff providers
    // to their *Import variants + ems.mode='OPTIMIZATION') hit an upstream
    // EOS bug: /v1/prediction/import/{provider_id} returns 200 OK but the
    // PUT body is silently dropped before reaching storage (Pydantic Union
    // validation captures the body as a model, then json.dumps fails inside
    // the handler — verified by reading /v1/prediction/series?key=... and
    // finding 0 entries after every successful PUT). Flipping providers
    // without working imports left EOS running OPTIMIZATION with empty data
    // → bullshit plans. Until the EOS handler is patched OR we switch to
    // file-based import (writing JSON files + setting
    // *.provider_settings.*Import.import_file_path), we only sync the
    // device hardware spec (battery + inverter capacities). Provider choice
    // + ems.mode stay operator-owned via EOSdash.
    //
    // Phase 22 (2026-05-24): added the optimization interval (15-min slots).
    // Scalar settings hit field-level PUT endpoints (PUT /v1/config/{path}) one value
    // at a time — the section-level shape only works for {device,inverter}.
    const emsIntervalSec = pickEmsIntervalSec(optimization.interval, cfg?.optimizer?.eosEmsIntervalSec);
    // EV optimization is opt-in via cfg.optimizer.eosOptimizeEv (default OFF,
    // operator request 2026-05-29). When OFF, EOS gets max_electric_vehicles=0
    // (geneticparams → electric_vehicle_params=None) so it does NOT schedule EV
    // charging from the grid overnight — the operator charges the EV from PV
    // during the day, and that load is already captured by the LoadImport
    // forecast. When ON, EOS models the EV as a separately-optimised device.
    const optimizeEv = evDecision.register;
    const evList = optimizeEv ? evDevices(cfg, caps, evDecision) : null;
    const evTasks = optimizeEv
      ? [
          { section: 'devices/max_electric_vehicles', body: 1, evRegister: true },
          { section: 'devices/electric_vehicles', body: asDevices(evList), evRegister: true },
        ]
      : [
          { section: 'devices/max_electric_vehicles', body: 0 },
          { section: 'devices/electric_vehicles', body: {} },
        ];

    // Home appliances: DVhub does not model schedulable white goods, so EOS
    // must be told there are NONE. This is not cosmetic — EOS *fabricates* a
    // demo appliance when the setting is absent and then persists it:
    //   devices.py:331          max_home_appliances defaults to None
    //   geneticparams.py:576-578  None  -> logs "defaulting to 1"
    //   geneticparams.py:583-605  then invents "dishwasher1" (2000 Wh / 3 h,
    //                             windows 08:00 + 15:00) and writes it back
    // The result is a phantom ~2 kWh/day load that EOS strictly ADDS on top of
    // the LoadImport forecast (genetic.py:378-383) — it distorts the battery
    // and grid plan on every box where the key was never set.
    //
    // max_home_appliances=0 ist der tragende Wert (gegen ein echtes EOS am
    // 07.08.2026 verifiziert: prepare() ohne den Wert erfindet die
    // Demo-Spülmaschine, mit 0 bleibt es leer). Dazu wird die Abbildung mit
    // `{}` geleert, sonst bleibt ein früher gesendetes Gerät stehen (unten).
    // Planbare An/Aus-Verbraucher (Geschirrspüler & Co., 2026-09-26): als EOS
    // home_appliances mitplanen. Nur deferrable Geräte; modulierende Heizstäbe
    // regelt DVhub selbst (EOS' genetic kann nur EIN EV-artiges Gerät). Ohne
    // solche Geräte bleibt es beim tragenden max=0 (siehe Kommentar oben).
    // Reihenfolge im tasks-Array: max ZUERST, dann Liste (analog EV).
    let homeApplianceTasks;
    {
      const sched = loadSchedulableDevices(cfg).devices.filter((d) => d.kind === 'deferrable' && d.enabled !== false);
      if (sched.length) {
        const built = buildEosHomeAppliances(sched, { timeZone: cfg?.timeZone || 'Europe/Berlin' });
        const applianceIdMap = built.idMap;
        homeApplianceTasks = [
          { section: 'devices/max_home_appliances', body: built.appliances.length },
          { section: 'devices/home_appliances', body: isOhm ? ohmHomeAppliances(asDevices(built.appliances)) : asDevices(built.appliances) },
        ];
        if (state) { state.optimizer = state.optimizer || {}; state.optimizer.eosApplianceIdMap = applianceIdMap; }
      } else {
        // Die Abbildung MUSS mitgeleert werden: sonst bleibt ein früher
        // gesendetes Gerät stehen und 0.4 bricht mit "home_appliances exceeds
        // configured maximum 0" JEDEN Lauf ab (HANDOFF 2026-09-26, live auf
        // prod aufgetreten nach Löschen eines Testgeräts). Reihenfolge: max
        // zuerst, dann die leere Abbildung.
        homeApplianceTasks = [
          { section: 'devices/max_home_appliances', body: 0 },
          { section: 'devices/home_appliances', body: {} },
        ];
        if (state?.optimizer) state.optimizer.eosApplianceIdMap = {};
      }
    }

    // EOS 0.4 führt die Slot-Länge unter optimization.genetic.interval_sec und
    // lässt 15 Minuten nativ zu ({900, 3600}, 900 s an v0.4.0rc1 gemessen).
    // Zwei Engines stehen nebeneinander: GENETIC (neu) und GENETIC0 (die
    // alte). Wir wählen ausdrücklich die neue, statt den Vorgabewert
    // stillschweigend zu erben.

    // max_batteries / max_inverters MUESSEN gesetzt sein, und zwar VOR den
    // Geraeten selbst. Ohne sie gilt die Geraeteliste fuer EOS als nicht
    // konfiguriert: der Optimierer meldet "Number of battery devices not
    // configured - defaulting to 1", rechnet mit einem Standardakku, und --
    // schwerwiegender -- die daraus abgeleiteten Messschluessel entstehen
    // nicht. /v1/measurement/keys liefert dann nur "date_time", jeder
    // SoC-PUT scheitert mit 404 "Key 'battery1-soc-factor' not found in
    // measurements", der Optimierer rechnet mit SoC=0 und liefert gar keine
    // Loesung. DVhub faellt in dem Fall still auf den internen Plan zurueck.
    //
    // Auf prod am 2026-09-21 genau so aufgetreten: EOS lief seit dem 19.07.
    // durch, die Werte waren nur zur Laufzeit gesetzt (nie in EOS.config.json)
    // und gingen beim ersten Neustart verloren. Nach dem Nachziehen der beiden
    // Zeilen erschienen die Messschluessel sofort, der SoC-PUT kam durch, und
    // der naechste Lauf lieferte wieder eine vollstaendige Loesung.
    // Schalter Direktvermarktung (Begründung unten bei seinem PUT); OHMRAKEL42
    // braucht ihn schon für die Geräte.
    const directMarketing = String(cfg?.optimizer?.tariff?.feedInMode || 'fixed').toLowerCase() === 'spot';
    const gridShareLocked = ctx.gridShare?.isLocked?.() === true;

    const deviceCountTasks = [
      { section: 'devices/max_batteries', body: batteries.length },
      { section: 'devices/max_inverters', body: inverters.length },
    ];

    // OHMRAKEL42: dieselben Werte auf anderen Pfaden (eos-ohmrakel.js), ohne
    // Algorithmus, Generationen und Individuen.
    const tasks = [
      ...(isOhm
        ? buildOhmDeviceTasks({
          batteries, inverters, vehicles: evList, directMarketing: directMarketing && !gridShareLocked,
          exportLimitW: getPowerLimits(cfg).limits.gridConnectionExportLimitW,
        }).tasks
        : [
          ...deviceCountTasks,
          { section: 'devices/batteries', body: asDevices(batteries) },
          { section: 'devices/inverters', body: asDevices(inverters) },
          ...evTasks,
        ]),
      ...homeApplianceTasks,
      ...(isOhm
        ? buildOhmOptimizationTasks({ intervalSec: optimization.interval, tailHours: resolveEosTailHours(cfg) ?? EOS_DEFAULT_TAIL_HOURS })
        : [
          { section: 'optimization/algorithm', body: 'GENETIC' },
          { section: 'optimization/genetic/interval_sec', body: optimization.interval },
          { section: 'optimization/genetic/generations', body: geneticSizing.generations },
          { section: 'optimization/genetic/individuals', body: geneticSizing.individuals },
        ]),
      // Hat die Erstplan-Wache den Takt gerade hochgesetzt, bleibt ihr Wert
      // stehen — sonst setzt der Boot-Abgleich (alle 20 s) ihn sofort auf den
      // Soll-Takt zurueck, und der Boost wirkt nie (prod 2026-09-22).
      { section: 'ems/interval', body: activeEmsBoost()?.boostSec ?? emsIntervalSec },
      // Phase 22.1 (2026-05-24): point EOS at the *Import providers so
      // eos-forecast-bridge can stream DVhub's native 15-min PV ensemble,
      // load model and EnergyCharts spot cache. VRM/EnergyCharts pulls on
      // EOS' side stop firing once these are set — single source of truth.
      { section: 'pvforecast/provider', body: 'PVForecastImport' },
      { section: 'load/provider', body: 'LoadImport' },
      { section: 'elecprice/provider', body: 'ElecPriceImport' },
      // SD-Karten-Schonung (2026-10-01): EOS hält Messwerte in EINER JSON-Datei
      // (measurement.json) und schreibt sie bei jedem Messwert komplett neu.
      // Mit der Vorgabe 17520 h (2 Jahre) waren das auf prod 2,9 MB je Write,
      // 14 MB/min ≈ 20 GB/Tag. DVhub braucht dort nur den frischen SoC (≤ 5 min)
      // und den Tageszähler der Geräte → 48 h reichen, die Datei bleibt klein.
      { section: 'measurement/historic_hours', body: EOS_MEASUREMENT_HISTORIC_HOURS },
      // EOS speichert Messwerte + Prognosen alle autosave_interval_sec komplett
      // auf die Platte (Vorgabe 10 s → auf prod 12 MB/min). Die Daten liegen
      // ohnehin im RAM; die Plattenkopie braucht es nicht: DVhub schickt nach
      // einem EOS-Neustart sofort alles neu (Neustart-Wache, PID-Wechsel), danach
      // laufend (SoC jede Minute, Prognosen alle 15 min). null = automatisches
      // Speichern aus; beim normalen Beenden speichert EOS weiterhin.
      { section: 'database/autosave_interval_sec', body: EOS_AUTOSAVE_INTERVAL_SEC },
      // EOS rechnet nur im Modus OPTIMIZATION. Ein frisch aufgesetztes EOS steht
      // auf DISABLED — nimmt dann alle Daten an, plant aber nie (Container-Test
      // 2026-10-02: Docker-Suite und jede Neuinstallation ohne Plan; prod nur,
      // weil der Modus dort einmal von Hand gesetzt worden war).
      // Seit 2026-10-11 stößt DVhub jeden Lauf selbst an (eos-run-trigger.js):
      // EOS' eigene Läufe sind dann aus (DISABLED); ein angestoßener Lauf
      // rechnet trotzdem. Nur mit optimizer.eosStartAfterPreviousRun rechnet
      // EOS wie früher nach eigenem Takt. OHMRAKEL42 nie: Einen Lauf nach
      // eigenem Takt kann DVhub nicht prüfen (wird als Grenze gemeldet).
      { section: 'ems/mode', body: isOhm || dvhubTriggersEosRuns(cfg) ? 'DISABLED' : 'OPTIMIZATION' },
      // Fitness-Cache standardmäßig aus (EOS PR #1376 / DV-EOS rc1.5): kostete
      // unbegrenzt 120–170 MB je Lauf, brachte auf dem Pi bei 6–15 % Treffern
      // kaum Zeit. Begrenzt einschaltbar (optimizer.eosFitnessCacheMaxEntries).
      ...(caps.fitnessCacheLimit ? [{ section: 'optimization/genetic/fitness_cache_max_entries', body: eosFitnessCacheMaxEntries(cfg) }] : []),
      // Fertigen Lauf an DVhub melden (Push statt minütlicher Abfrage).
      ...(caps.solutionNotify ? [{ section: 'ems/notify_url', body: eosNotifyUrl(cfg, baseUrl) }] : []),
      // Nur der alte DV-EOS-Fork kennt den Schalter. Die Viertelstunde hält jetzt
      // DVhub ein; im Fork bleibt er aus, damit nie beide den Takt vorgeben.
      ...(caps.startOnBoundary ? [{ section: 'ems/start_on_interval_boundary', body: false }] : []),
      // Feste Zeitzone statt Nachschlagen aus Breiten-/Längengrad (PR #1377):
      // spart ~25 MB beim nächsten EOS-Start.
      ...(caps.timezoneOverride ? [{ section: 'general/timezone_override', body: cfg?.timeZone || 'Europe/Berlin' }] : []),
      // Eigenverbrauchstabelle ohne SciPy (PR #1378 / DV-EOS rc1.6, dort
      // Standard „scipy“): gleiche Werte, ~35 MB weniger nach dem ersten Lauf.
      ...(caps.selfConsumptionInterpolator ? [{ section: 'optimization/self_consumption_interpolator', body: EOS_SELF_CONSUMPTION_INTERPOLATOR }] : []),
    ];
    // In spot feed-in mode, point feedintariff at FeedInTariffImport so EOS
    // values grid export at the spot price the bridge pushes (operator request
    // 2026-05-29) — enables evening battery Vermarktung at peak prices instead
    // of the flat EEG tariff. EOS-side planning only; the real plant is
    // unaffected (primarySource=internal).
    // Seit EOS 0.4 auch bei fester Vergütung: ohne Einspeisevergütung im
    // Steuerzeitraum bricht 0.4 jeden Lauf ab. Der Bridge pusht dann die feste
    // Vergütung als Reihe (fixedFeedInSlots).
    tasks.push({ section: 'feedintariff/provider', body: 'FeedInTariffImport' });

    // Direktvermarktungs-Generalschalter (Christin 2026-08-07).
    //
    // EOS legt drei Verhaltensweisen hinter EINEN Konfigschalter — `genetic.py:2670-2677`:
    //     direct_marketing_enabled = self._direct_marketing_enabled()
    //     self.optimize_dc_charge           = direct_marketing_enabled
    //     self.optimize_battery_grid_export = direct_marketing_enabled
    // und derselbe Schalter gated die harte PV-Abregelung bei Negativpreis
    // (`genetic.py:504`). Default ist FALSE (`prediction/feedintariff.py:75`).
    //
    // Ohne diese Zeile blieben still DREI Dinge
    // abgeschaltet — darunter die Negativpreis-Abregelung, und die ist §51-Pflicht,
    // keine Optimierung. Genau der Fail-open-Fehlertyp aus T-0325.
    //
    // Pflicht-Task: ein Fehlschlag ist ein echter Fehler und kippt okAll.
    //
    // Keine elecprice.charges_kwh / vat_rate: die Schlüssel sind ab #1330
    // gelöscht (der PUT quittiert mit 400), und das elecfee-Framework braucht
    // DVhub nicht — die Bridge schickt über ElecPriceImport bereits den
    // aufgelösten Endkundenpreis (`elecpriceimport.py` ruft
    // `_store_gross_series` nicht), sonst würde doppelt gerechnet.
    //
    // Netzstrom im Akku (grid-share.js, Christin 01./02.11.2026): In EOS hängt
    // die Akku-Netzeinspeisung NUR an diesem Schalter (genetic.py
    // optimize_battery_grid_export = direct_marketing_enabled; DVhubs
    // allowGridDischarge erreicht EOS nicht). Solange Netzstrom im Akku steckt,
    // geht er deshalb auf false: EOS plant dann keinen Akku-Verkauf (und keine
    // DC-Lade-Optimierung). Die echte §51-Abregelung macht DVhub selbst
    // (schedule-eval negative_price_protection), sie hängt nicht daran.
    tasks.push({ section: 'feedintariff/direct_marketing_enabled', body: directMarketing && !gridShareLocked });

    // Soll fürs Rücklesen, BEVOR geschrieben wird: scheitert ein PUT, gilt
    // trotzdem das neue Soll, und das Rücklesen zeigt die Abweichung.
    setOhmTasks(isOhm ? tasks : null);
    if (isOhm) {
      publishOhm({
        limitations: ohmLimitations(cfg, {
          inverter: inverters[0], peakShavingTargetW: peakShavingEosTarget(ctx, cfg), triggersRuns: dvhubTriggersEosRuns(cfg),
          chargeStart: caps.evChargeStart === true, socValue: caps.evSocValue === true,
          // Für die Meldung zählt der EINGESTELLTE Max-Ladestand (ohne Wochenplan bekommt EOS 100 %).
          ev: evList && configuredMaxSocPct(cfg?.optimizer) !== null ? {
            minSocPct: evList[0].min_soc_percentage, socPct: evDecision.socPct,
            maxSocPct: Math.max(configuredMaxSocPct(cfg.optimizer), evList[0].min_soc_percentage),
          } : null,
        }),
      });
    } else if (state?.optimizer?.eosOhm) {
      delete state.optimizer.eosOhm; // anderes EOS: Freigaben und Meldungen gelten nicht mehr
    }

    const applied = [];
    const errors = {};
    // Nur Geändertes senden (2026-10-03): jeder PUT lässt EOS seine Config-
    // Datei schreiben (SD-Karte), und ein Wert, der sich mitten in einem Lauf
    // ändert, traf EOS-Versionen ohne Momentaufnahme pro Lauf (IndexError am
    // Laufende). Spätestens nach SENT_CONFIG_TTL_MS geht alles einmal komplett
    // raus; ein Fehler oder EOS-Neustart (invalidateSentConfig) leert den Merker.
    const now = Date.now();
    if (sentConfig.baseUrl !== baseUrl || now - sentConfig.at > SENT_CONFIG_TTL_MS) {
      sentConfig.values.clear();
      sentConfig.baseUrl = baseUrl;
      sentConfig.at = now;
    }
    let unchanged = 0;
    const generation = sentGeneration;
    const aborted = () => {
      if (pushLog) pushLog('eos_config_sync_aborted', { reason: 'eos_restarted', applied });
      return { ok: false, applied, unchanged, errors: { ...errors, restart: 'eos_restarted' }, skipped: 'eos_restarted' };
    };
    // Stabil sortiert: Alles andere behält seine Reihenfolge.
    const ordered = protectFirst ? [...tasks].sort((a, b) => protectiveRank(a) - protectiveRank(b)) : tasks;
    for (const t of ordered) {
      if (sentGeneration !== generation) return aborted();
      const body = JSON.stringify(t.body);
      // Auto erst anmelden, wenn die engere Akku-Ladegrenze des Behelfs in EOS
      // steht (Codex 0190570d, P2): scheitert der Wechselrichter-PUT, bleibt
      // das Auto in diesem Abgleich draußen.
      const evMax = t.section === 'devices/max_electric_vehicles';
      if (t.evRegister && errors['devices/inverters']) {
        errors[t.section] = 'inverter_cap_not_applied';
        if (evMax) evRegistered = false;
        continue;
      }
      if (t.evRegister) evConfirmedOff = false;
      if (evMax) evRegistered = false; // erst die Quittung meldet an
      const evOff = evMax && t.body === 0;
      if (sentConfig.values.get(t.section) === body) {
        applied.push(t.section);
        unchanged += 1;
        if (evOff) evConfirmedOff = true;
        if (evMax && t.body === 1) evRegistered = true;
        continue;
      }
      const res = await eosHttpRequest(baseUrl, 'PUT', t.path || `/v1/config/${t.section}`, t.body);
      // Neustart während der Anfrage: Ob das alte oder das neue EOS sie bekam,
      // ist offen. Nicht als gesendet merken, der neue Abgleich schickt alles.
      if (sentGeneration !== generation) return aborted();
      // Hinter der Adresse steht inzwischen OHMRAKEL42 (die gemerkte Fassung
      // gilt bis zu 5 min): sofort aufhören, neu erkennen und übersetzt
      // abgleichen. Erst dann eine zusätzliche Anfrage, und nur an OHM.
      if (res.ok && !isOhm && !redetected && isOhmrakel42Answer(res.data)) {
        if (pushLog) pushLog('eos_flavor_changed', { from: caps.flavor, to: EOS_FLAVOR.OHMRAKEL42 });
        capabilityProbe.reset?.();
        invalidateSentConfig();
        return sync({ redetected: true, evFieldsChecked });
      }
      // OHMRAKEL42: Ladestart und Wertstufen zeigt EOS erst, wenn es einen Akku
      // oder ein Auto kennt. Weicht die Antwort von der gemerkten Erkennung ab
      // (erster Abgleich, EOS getauscht): einmal neu erkennen und abgleichen.
      const evFields = res.ok && isOhm && !evFieldsChecked ? ohmEvFieldsInAnswer(res.data) : null;
      if (evFields && (evFields.evChargeStart !== (caps.evChargeStart === true) || evFields.evSocValue !== (caps.evSocValue === true))) {
        capabilityProbe.reset?.();
        return sync({ redetected, evFieldsChecked: true });
      }
      if (res.ok) {
        applied.push(t.section);
        sentConfig.values.set(t.section, body);
        if (evOff) evConfirmedOff = true;
        if (evMax && t.body === 1) evRegistered = true;
      } else {
        errors[t.section] = res.error;
        sentConfig.values.delete(t.section);
      }
    }

    if (!tasks.some((t) => protectiveRank(t) < PROTECTIVE_LAST && errors[t.section])) protectFirst = false;

    // Frisches EOS: vor diesem Sync gab es noch keinen Wechselrichter, an dem das
    // Kurvenfeld erkennbar war. Jetzt gibt es ihn — einmal neu erkennen und die
    // Kurve gleich nachschicken, statt bis zum nächsten Sync (15 min) zu warten.
    // Dasselbe für die Netzbezugs-Grenze (unser EOS): erst am Wechselrichter
    // erkennbar — ohne Nachschicken liefe der Behelf statt der Grenze bis zum
    // nächsten Sync.
    const curveNow = effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.());
    const curveMissing = curveNow && !caps.inverterEfficiencyCurve;
    // Grenze nur neu erkennen, wenn EOS beim Erkennen noch gar keinen
    // Wechselrichter hatte — sonst stünde der Schlüssel schon da (Vanilla rc3:
    // kein zusätzlicher GET je Sync).
    const limitUnknown = !caps.gridImportLimit && caps.inverterConfigured !== true;
    if ((curveMissing || limitUnknown) && applied.includes('devices/inverters')) {
      capabilityProbe.reset?.();
      const again = await capabilityProbe.get(baseUrl);
      const gainedCurve = curveMissing && again.inverterEfficiencyCurve === true;
      const gainedLimit = limitUnknown && again.gridImportLimit === true;
      if (again.reachable && (gainedCurve || gainedLimit)) {
        publishCaps(again);
        const body = asDevices(buildEosInverters(planCfg, {
          curve: curveNow,
          curveSupported: again.inverterEfficiencyCurve === true,
          gridImportLimitSupported: again.gridImportLimit === true,
          gridConnectionExtra: { ...victronLimitExtra(state, Date.now(), cfg), evPlanned: evForCap, peakShavingTargetW: peakShavingEosTarget(ctx, cfg) },
        }));
        const res = await eosHttpRequest(baseUrl, 'PUT', '/v1/config/devices/inverters', body);
        if (sentGeneration !== generation) return aborted();
        if (!res.ok) errors['devices/inverters'] = res.error;
        else sentConfig.values.set('devices/inverters', JSON.stringify(body));
      }
    }

    const okAll = applied.length === tasks.length;

    if (pushLog) {
      pushLog('eos_config_sync', {
        ok: okAll,
        eos_flavor: caps.flavor,
        eos_version: caps.version,
        applied,
        errors,
        battery_capacity_wh: batteries[0]?.capacity_wh,
        battery_max_charge_w: batteries[0]?.max_charge_power_w,
        battery_min_soc_pct: batteries[0]?.min_soc_percentage,
        inverter_max_power_w: inverters[0]?.max_power_w,
        battery_grid_export_blocked: gridShareLocked,
      });
    }
    return { ok: okAll, applied, unchanged, errors, eos: { flavor: caps.flavor, version: caps.version, supported: true } };
  }

  /**
   * Persist EOS' current (DVhub-synced) configuration to its config file so the
   * *Import providers + 15-min interval SURVIVE an EOS restart.
   *
   * EOS only holds API-set config in memory; an EOS restart drops everything
   * sync() pushed back to the EOS.config.json defaults (providers disabled,
   * ems.interval 300) and EOS then plans on its own VRM/spot pulls until
   * DVhub's next reconcile tick re-asserts it — a multi-minute dead window that
   * hits fresh installs hardest (operator just set it up, restarts EOS, watches
   * it produce garbage). PUT /v1/config/file (server/eos.py:468) snapshots the
   * live config to disk; the next EOS boot then loads the right providers
   * immediately. Idempotent, never throws. Call AFTER a successful sync().
   *
   * @returns {Promise<{ok: boolean, error?: string, skipped?: string}>}
   */
  async function persist() {
    const cfg = getCfg();
    const baseUrl = resolveEosProxy(cfg).url;
    if (!cfg?.optimizer?.eosProxy?.enabled) {
      return { ok: true, skipped: 'eosProxy.enabled=false' };
    }
    // PUT /v1/config/file schreibt den LAUFENDEN Stand auf die Platte. Ein
    // gerade aktiver Boost der Erstplan-Wache darf dort nicht landen, sonst
    // rechnet EOS nach dem naechsten Neustart dauerhaft im Minutentakt.
    const boost = activeEmsBoost();
    if (boost && Number.isFinite(boost.restoreSec)) {
      await eosHttpRequest(baseUrl, 'PUT', '/v1/config/ems/interval', boost.restoreSec);
    }
    const res = await eosHttpRequest(baseUrl, 'PUT', '/v1/config/file');
    if (boost && Number.isFinite(boost.restoreSec)) {
      await eosHttpRequest(baseUrl, 'PUT', '/v1/config/ems/interval', boost.boostSec);
    }
    if (pushLog) pushLog('eos_config_persist', { ok: res.ok, error: res.error });
    return { ok: res.ok, error: res.error };
  }

  /**
   * Nur das Fahrzeug an EOS schicken (Ziel + Abfahrt). Fuer die Minuten-Wache
   * in server.js: eine Abfahrt muss VOR ihrem Zeitpunkt weitergeschoben sein —
   * der volle Abgleich laeuft nur alle 15 min, und ein vergangener Termin
   * heisst fuer EOS "sofort laden".
   */
  async function syncEv() {
    const cfg = getCfg();
    const baseUrl = resolveEosProxy(cfg).url;
    if (!cfg?.optimizer?.eosProxy?.enabled) return { ok: true, skipped: 'eosProxy.enabled=false' };
    if (cfg?.optimizer?.eosOptimizeEv !== true) return { ok: true, skipped: 'eosOptimizeEv=false' };
    const caps = await capabilityProbe.get(baseUrl);
    // Fassung unbekannt (EOS antwortet nicht): nichts schreiben. Der nächste
    // Lauf holt es nach.
    if (!caps.reachable) return { ok: false, skipped: 'eos_unreachable' };
    // Kein EOS 0.4: nichts schreiben (siehe sync()).
    if (caps.supported === false) {
      publishCaps(caps);
      return { ok: false, skipped: 'eos_unsupported', reason: caps.reason };
    }
    // Nicht angemeldet (kein SoC, nicht angesteckt): Fahrzeug nicht anfassen —
    // der volle Abgleich hat es bereits abgemeldet, und ein Anmelden hier
    // legte EOS lahm.
    publishCaps(caps);
    const decision = decideEvRegistration(cfg, caps);
    if (!decision.register) return { ok: true, skipped: 'no ev soc' };
    // Anmeldung im vollen Abgleich noch nicht durch (z. B. Wechselrichter-PUT
    // gescheitert): nichts allein nachschreiben (Codex a06a107e, P2).
    if (evRegistered === false) return { ok: false, skipped: 'ev_not_registered' };
    const list = evDevices(cfg, caps, decision);
    const isOhm = caps.flavor === EOS_FLAVOR.OHMRAKEL42;
    const body = isOhm ? ohmVehicleBody(list[0]) : devicesAsMap(list);
    if (isOhm && ohm.tasks) {
      setOhmTasks(ohm.tasks.map((t) => (t.section === 'devices/electric_vehicles' ? { ...t, body } : t)));
    }
    const res = await eosHttpRequest(baseUrl, 'PUT', '/v1/config/devices/electric_vehicles', body);
    if (pushLog) {
      pushLog('eos_ev_sync', {
        ok: res.ok, error: res.error,
        minSocPct: list[0].min_soc_percentage,
        maxSocPct: list[0].max_soc_percentage,
        valueSteps: list[0][EOS_EV_SOC_VALUE_FIELD] ?? null,
        deadline: list[0].min_soc_deadline_datetime ?? null,
        deadlineSupported: true,
        chargeStart: list[0][EOS_EV_CHARGE_START_FIELD] ?? null,
        mode: decision.mode,
      });
    }
    return { ok: res.ok, error: res.error, ev: list[0] };
  }

  /**
   * Fassung feststellen, bevor jemand an sync() vorbei schreibt
   * (POST /api/eos/sync-from-dvhub). Ist sie erkannt, ohne Anfrage.
   * `fresh`: gemerkte Fassung verwerfen (eine Antwort hat eine andere verraten).
   * @returns {Promise<string|null>} Fassung, null = EOS nicht lesbar
   */
  async function detectFlavor({ fresh = false } = {}) {
    if (fresh) capabilityProbe.reset?.();
    else if (state?.optimizer?.eos?.reachable === true) return state.optimizer.eos.flavor;
    const caps = await capabilityProbe.get(resolveEosProxy(getCfg()).url);
    if (!caps.reachable) return null;
    publishCaps(caps);
    return caps.flavor;
  }

  // ── OHMRAKEL42: vor und nach jedem Lauf zurücklesen (eos-ohmrakel.js) ──────

  // Steuerzeitraum: die Forecast-Brücke stellt ihn vor jedem Lauf ein.
  const controlHorizonH = () => state?.optimizer?.eosControlHorizonH ?? null;
  async function readBack(horizonHours = controlHorizonH()) {
    const baseUrl = resolveEosProxy(getCfg()).url;
    const { expectation, profiles } = ohm;
    const res = await eosHttpRequest(baseUrl, 'GET', '/v1/config');
    if (!res.ok || !res.data) return [{ field: 'GET /v1/config', want: 'lesbar', got: res.error || 'leer' }];
    const out = verifyOhmConfig(res.data, expectation, { horizonHours });
    for (const profile of profiles) {
      const got = await eosHttpRequest(baseUrl, 'GET', profile.path);
      out.push(...(got.ok && got.data ? verifyOhmProfile(profile, got.data) : [{ field: profile.section, want: 'lesbar', got: got.error || 'leer' }]));
    }
    return out;
  }

  function reportCheck(phase, mismatches, error = null) {
    const ok = mismatches.length === 0;
    publishOhm({ check: { ok, phase, at: Date.now(), mismatches, error } });
    if (!ok && pushLog) pushLog('eos_ohm_check_failed', { phase, fields: mismatches.map((m) => m.field), mismatches });
    return ok;
  }
  const mismatchText = (list) => list.map((m) => `${m.field} (Soll ${JSON.stringify(m.want)}, Ist ${JSON.stringify(m.got)})`).join('; ');

  /**
   * Vor einem Lauf (eos-run-trigger.js), direkt vor POST /v1/optimize: erst
   * abgleichen (sendet nur Geändertes), dann zurücklesen. Bei einer Abweichung
   * einmal alles neu senden und noch einmal lesen. Weicht es dann noch ab,
   * kein Lauf. Andere EOS-Fassungen: keine Anfrage, `applies: false`.
   * @returns {Promise<{ok:boolean, applies:boolean, token?:object, error?:string}>}
   */
  async function verifyBeforeRun() {
    if (!isOhmState(state)) return { ok: true, applies: false };
    const first = await sync();
    // Beim Abgleich als anderes EOS erkannt: dessen Läufe prüft DVhub nicht.
    if (!isOhmState(state) && !first.skipped) return { ok: true, applies: false };
    if (first.skipped) {
      const mismatches = [{ field: 'abgleich', want: 'abgeschlossen', got: first.skipped }];
      reportCheck('vor_lauf', mismatches);
      return { ok: false, applies: true, error: `OHMRAKEL42: kein Lauf, Abgleich nicht möglich (${first.skipped})` };
    }
    let mismatches = await readBack();
    if (mismatches.length) {
      invalidateSentConfig();
      capabilityProbe.reset?.(); // evtl. läuft inzwischen eine andere EOS-Fassung
      const again = await sync();
      if (!again.skipped && !isOhmState(state)) {
        return { ok: false, applies: true, error: 'EOS-Fassung hat gewechselt, der nächste Lauf rechnet damit' };
      }
      if (!again.skipped) mismatches = await readBack();
    }
    if (!reportCheck('vor_lauf', mismatches)) {
      return { ok: false, applies: true, error: `OHMRAKEL42: kein Lauf, Werte in EOS stimmen nicht: ${mismatchText(mismatches)}` };
    }
    return { ok: true, applies: true, token: { rev: ohm.rev, expectation: ohm.expectation, horizonHours: controlHorizonH() } };
  }

  /**
   * Nach einem Lauf: gilt das Soll noch, hat sich währenddessen nichts geändert
   * und hat der Lauf wirklich mit diesen Werten gerechnet? Nur dann wird genau
   * dieser Plan freigegeben. Eine frühere Freigabe endet hier immer, weil EOS
   * ihren Plan nicht mehr ausliefert.
   */
  async function verifyAfterRun({ token, soc, startedAt, doneAt }) {
    publishOhm({ approved: null });
    const baseUrl = resolveEosProxy(getCfg()).url;
    const nativeRes = await eosHttpRequest(baseUrl, 'GET', OHM_NATIVE_SOLUTION_PATH);
    // Mit dem Steuerzeitraum von vor dem Lauf: Ein neuer gilt erst für den nächsten.
    const after = await readBack(token.horizonHours);
    const mismatches = [...after];
    if (ohm.rev !== token.rev) mismatches.push({ field: 'abgleich', want: 'während des Laufs unverändert', got: 'geändert' });
    const run = verifyOhmSolution(nativeRes.ok ? nativeRes.data : null, { expectation: token.expectation, soc, startedAt, doneAt });
    mismatches.push(...run.mismatches);
    if (!reportCheck('nach_lauf', mismatches)) {
      return { ok: false, error: `OHMRAKEL42: Plan nicht übernommen: ${mismatchText(mismatches)}` };
    }
    publishOhm({ approved: run.approved, rejected: null });
    if (pushLog) pushLog('eos_ohm_plan_verified', { solutionId: run.approved.solutionId, firstSlotFraction: run.approved.firstSlotFraction, directMarketing: run.approved.directMarketing, warnings: run.approved.warnings });
    return { ok: true };
  }

  return { sync: () => sync(), persist, syncEv, invalidateSentConfig, noteEosRestart, detectFlavor, verifyBeforeRun, verifyAfterRun };
}
