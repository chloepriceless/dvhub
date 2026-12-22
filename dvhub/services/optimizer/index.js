// services/optimizer/index.js -- Optimizer service factory per D-01.
// Wires all optimizer components: battery model, confidence gating, forecast normalizer,
// heuristic/MILP optimizer, EOS adapter, schedule builder.
// Hot-reload safe: start() does NOT exit if !enabled -- service stays running, gates per run.
// Event-triggered: polls forecastVersion for change detection + 30min fallback timer.

import fs from 'node:fs';
import path from 'node:path';
import { isGridChargeLicensed, isMispelReleased } from './grid-storage.js';
import { applyConfidenceGating } from './confidence-gate.js';
import { normalizeForecast, averageSlotConfidence, aggregateTo1h } from './forecast-normalizer.js';
import { buildHeuristicSchedule } from './heuristic-optimizer.js';
import { buildMilpSchedule } from './milp-battery-optimizer.js';
import { buildScheduleRules, insertOptimizerRules, optimizerSlotsToGridSetpoints } from './schedule-builder.js';
import { createEosAdapter, resolveEosProxy } from './eos-adapter.js';
import { createEosFirstPlanWatch, isFreshEosSolution } from './eos-first-plan.js';
import { createEosRunTrigger, dvhubTriggersEosRuns } from './eos-run-trigger.js';
import { fetchApprovedOhmPlan, isOhmLikeState, isOhmState } from './eos-ohmrakel.js';
import { controlHorizonMode } from './eos-forecast-bridge.js';
import { socDriftReplan, sparseEosCadence } from './eos-replan-triggers.js';
import { buildEosOptimization, pickEmsIntervalSec } from './eos-config-sync.js';
import { enrichPriceSlotsWithCosts } from './cost-model.js';
import { eosPlanKeepMs, storedPlanMark, storedPlanState } from './plan-age.js';
import { createMispelTracker } from './mispel-tracker.js';
import { assessMultiDayHold } from './multi-day.js';
// Zweite GX am selben Anschluss: Planung sieht beide Akkus als einen.
import { planningCfg, planningSocPct, planningMinSocPct } from '../multi-gx/planning.js';

/**
 * Letzten EOS-Plan weiterfahren, wenn EOS gerade nichts liefert (Neustart,
 * Umkonfiguration, kurzer Aussetzer) — statt auf den internen Optimierer
 * zu fallen, der EOS' Entscheidungen (Abendverkauf, Akku halten) nicht kennt.
 * Gilt, solange der gemerkte Plan noch nicht abgelaufen ist: jünger als
 * maxAgeMs UND mindestens ein Slot endet nach jetzt. Liefert die noch
 * offenen Slots, sonst null (→ interner Fallback wie bisher).
 *
 * @param {{schedule:Array, gridSetpoints:Array|null, at:number}|null} last
 * @param {number} nowMs
 * @param {number} maxAgeMs
 */
export function keepLastEosPlan(last, nowMs, maxAgeMs) {
  if (!last || !Number.isFinite(last.at) || nowMs - last.at > maxAgeMs) return null;
  const open = (slot) => Number(slot.endTs ?? slot.ts) > nowMs;
  const schedule = (Array.isArray(last.schedule) ? last.schedule : []).filter(open);
  if (schedule.length === 0) return null;
  const gridSetpoints = Array.isArray(last.gridSetpoints) ? last.gridSetpoints.filter(open) : [];
  return { schedule, gridSetpoints, at: last.at };
}

/**
 * Netz-Sollwerte des EOS-Plans, die JETZT gestellt werden dürfen. Ein gemerkter Plan (keepLastEosPlan, auch aus der
 * Datei nach einem Neustart) kann Netzlade-Slots aus der Zeit tragen, als Netzladen freigegeben war; es gilt dieselbe
 * Freigabe wie beim Abruf (pullGridSetpoints). Der gemerkte Plan selbst bleibt unverändert: kommt die Freigabe
 * zurück, gelten seine Netzlade-Slots wieder. „Akku halten“ und Einspeisung bleiben unberührt.
 */
export function releasedEosGridSlots(slots, cfg) {
  const list = Array.isArray(slots) ? slots : [];
  if (isGridChargeLicensed(cfg)) return list;
  return list.filter((s) => !(s?.lever !== 'dcExportMode' && Number(s?.powerW) > 0 && s?.closedLoopHold !== true));
}

/**
 * Estimate net grid cost over the horizon for a given schedule.
 * Used by 'best' primarySource selector to compare internal vs EOS schedule.
 * Lower cost = better schedule (addresses review issue #9: NOT abs(powerW * price)).
 *
 * @param {Array<{ts: number, endTs: number, powerW: number}>} schedule - Optimizer output slots
 * @param {Array<{ts: number, endTs: number, ctKwh: number}>} priceSlots - Normalized price slots
 * @param {Array<{ts: number, endTs: number, powerW: number}>} pvSlots - Normalized PV slots
 * @param {Array<{ts: number, endTs: number, powerW: number}>} loadSlots - Normalized load slots
 * @returns {number} Estimated total cost in ct over the horizon
 */
export function estimateNetCost(schedule, priceSlots, pvSlots, loadSlots) {
  let totalCostCt = 0;

  for (const slot of schedule) {
    const dtHours = (slot.endTs - slot.ts) / 3_600_000;
    if (dtHours <= 0) continue;

    // Find matching price slot
    const price = priceSlots.find(p => p.ts <= slot.ts && p.endTs > slot.ts);
    if (!price) continue;

    // Find matching PV and load slots
    const pv = pvSlots.find(p => p.ts <= slot.ts && p.endTs > slot.ts);
    const load = loadSlots.find(l => l.ts <= slot.ts && l.endTs > slot.ts);
    const pvW = pv ? pv.powerW : 0;
    const loadW = load ? load.powerW : 0;

    const importPrice = price.importCtKwh ?? price.ctKwh;
    const feedInPrice = price.feedInCtKwh ?? price.ctKwh * 0.8;

    // T-0126: EOS plan slots carry an explicit net-grid setpoint (gridSetpointW,
    // negative = export, positive = import) sourced from EOS' own solution. Price
    // it straight from the net grid instead of reconstructing grid from battery
    // power — the FRBC op-mode plan has no battery-power magnitude, so the old
    // powerW branch would misprice every export as "does nothing".
    if (typeof slot.gridSetpointW === 'number') {
      const g = slot.gridSetpointW;
      if (g > 0) totalCostCt += g * importPrice * dtHours / 1000;
      else if (g < 0) totalCostCt -= Math.abs(g) * feedInPrice * dtHours / 1000;
      continue;
    }

    if (slot.powerW > 0) {
      // Charging: grid imports more
      const gridImportW = Math.max(0, loadW - pvW + slot.powerW);
      totalCostCt += gridImportW * importPrice * dtHours / 1000;
    } else {
      // Discharging: battery offsets load or exports surplus
      const dischW = Math.abs(slot.powerW);
      const netLoad = loadW - pvW - dischW;
      if (netLoad > 0) {
        // Still importing from grid but less
        totalCostCt += netLoad * importPrice * dtHours / 1000;
      } else {
        // Exporting surplus -- use feed-in price
        const exportW = Math.abs(netLoad);
        totalCostCt -= exportW * feedInPrice * dtHours / 1000;
      }
    }
  }

  return totalCostCt;
}

/**
 * DV sell-vs-self-consume logic per D-16/D-17 (OPTI-05).
 * Looks at next 4 hours of PV vs load forecast. If PV surplus expected,
 * produces self-consume rules (grid setpoint 0). If deficit, no extra rules needed.
 *
 * @param {object} normalized - Normalized forecast from normalizeForecast()
 * @param {object} state - Application state
 * @param {function} getCfg - Config getter
 * @returns {Array<{ts: number, endTs: number, powerW: number, confidence: number}>}
 */
export function applyDvForecastLogic(normalized, state, getCfg) {
  if (!normalized?.pv?.slots?.length || !normalized?.load?.slots?.length) {
    return [];
  }

  const now = Date.now();
  const horizon = 4 * 3_600_000; // 4 hours ahead

  // Filter PV and load slots for the next 4 hours
  const pvNext4h = normalized.pv.slots.filter(s => s.ts >= now && s.ts < now + horizon);
  const loadNext4h = normalized.load.slots.filter(s => s.ts >= now && s.ts < now + horizon);

  if (pvNext4h.length === 0) return [];

  // Sum PV and load energy over next 4h
  let pvSumWh = 0;
  for (const s of pvNext4h) {
    const dtH = (s.endTs - s.ts) / 3_600_000;
    pvSumWh += s.powerW * dtH;
  }

  let loadSumWh = 0;
  for (const s of loadNext4h) {
    const dtH = (s.endTs - s.ts) / 3_600_000;
    loadSumWh += s.powerW * dtH;
  }

  // If PV surplus expected: self-consume (set grid setpoint to 0 -- charge from PV, no export)
  if (pvSumWh > loadSumWh) {
    const rules = [];
    for (const slot of pvNext4h) {
      // Only create rules for slots where PV exceeds load
      const loadSlot = loadNext4h.find(l => l.ts <= slot.ts && l.endTs > slot.ts);
      const loadW = loadSlot ? loadSlot.powerW : 0;
      if (slot.powerW > loadW) {
        rules.push({
          ts: slot.ts,
          endTs: slot.endTs,
          powerW: 0, // Grid setpoint 0 = self-consume
          confidence: slot.confidence
        });
      }
    }
    return rules;
  }

  // PV deficit: no additional rules needed, current surplus can be sold
  return [];
}

/**
 * Compute the optimizer polling interval based on time of day.
 * During morning hours (05:00-10:00 local time), PV production ramps up
 * and the optimizer benefits from more frequent re-runs to exploit
 * morning price peaks and react to faster-than-expected battery charging.
 *
 * @param {object} cfg - Config object with optimizer section
 * @param {number} [hourOverride] - Optional hour override for testing (0-23)
 * @returns {number} Polling interval in milliseconds
 */
/** Datei fuer den gemerkten EOS-Plan; null ohne Datenverzeichnis (Tests). */
export function lastEosPlanPath(dataDir) {
  return dataDir ? path.join(dataDir, 'eos-last-plan.json') : null;
}

/** Gemerkten EOS-Plan lesen; null, wenn es keinen (lesbaren) gibt. */
export function readLastEosPlan(file) {
  if (!file) return null;
  try {
    const plan = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (!plan || !Number.isFinite(plan.at) || !Array.isArray(plan.schedule)) return null;
    return {
      schedule: plan.schedule,
      gridSetpoints: Array.isArray(plan.gridSetpoints) ? plan.gridSetpoints : [],
      at: plan.at,
      ...(plan.ohmVerified === true ? { ohmVerified: true } : {}),
    };
  } catch {
    return null;
  }
}

/** Gemerkten EOS-Plan schreiben (erst daneben, dann umbenennen). */
export function writeLastEosPlan(file, plan, onError = () => {}) {
  if (!file) return;
  try {
    const tmp = `${file}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(plan));
    fs.renameSync(tmp, file);
  } catch (e) {
    onError(e);
  }
}

// Haltedauer des gemerkten Plans (eosPlanKeepHours): plan-age.js, gilt auch für die abgelegten Regeln.
export { eosPlanKeepMs };

// MiSpeL-Zaehler: hoechstens so lange gilt eine Momentaufnahme der Netzleistung.
export const MISPEL_MAX_GAP_MS = 30 * 60 * 1000;

/**
 * Energie seit der letzten MiSpeL-Erfassung aus der momentanen Netzleistung
 * (+ = Bezug, − = Einspeisung): echte Zeit seit `lastMs`, hoechstens
 * `maxGapMs`. Ohne vorige Erfassung (oder rueckwaerts laufende Uhr) 0.
 * Frueher rechnete jeder Lauf pauschal 30 min, obwohl alle <= 15 min (und bei
 * neuen Prognosen/Plaenen oefter) gerechnet wird (Review 25.10.2026).
 */
export function mispelIntervalWh(gridPowerW, nowMs, lastMs, maxGapMs = MISPEL_MAX_GAP_MS) {
  const power = Number(gridPowerW) || 0;
  if (!Number.isFinite(lastMs) || !Number.isFinite(nowMs) || nowMs <= lastMs) {
    return { feedInWh: 0, gridWithdrawalWh: 0 };
  }
  const dtH = Math.min(nowMs - lastMs, maxGapMs) / 3_600_000;
  return {
    feedInWh: power < 0 ? Math.abs(power) * dtH : 0,
    gridWithdrawalWh: power > 0 ? power * dtH : 0
  };
}

export function getOptInterval(cfg, hourOverride) {
  const normalInterval = cfg.optimizer?.intervalMs ?? 900_000;       // 15 min default
  const morningInterval = cfg.optimizer?.morningReoptIntervalMs ?? 300_000; // 5 min default
  // Review 2026-06-10 (B1): hour in the CONFIGURED timezone, not process-local —
  // on a UTC host getHours() shifted the morning-reopt window by 2h.
  let hour;
  if (hourOverride !== undefined) {
    hour = hourOverride;
  } else {
    try {
      hour = Number(new Intl.DateTimeFormat('en-GB', {
        timeZone: cfg.schedule?.timezone || 'Europe/Berlin', hour: '2-digit', hourCycle: 'h23'
      }).format(new Date()));
    } catch {
      hour = new Date().getHours(); // invalid TZ string — fall back to process-local
    }
  }

  // Morning reopt window: 05:00-09:59 local time
  if (hour >= 5 && hour < 10) {
    return morningInterval;
  }
  return normalInterval;
}

/**
 * Create the optimizer service. Factory pattern per D-01.
 * Hot-reload safe: start() always starts timers, runOptimization() gates on enabled.
 *
 * @param {object} ctx - DI context { state, getCfg, pushLog, forecastService }
 * @returns {{ start: Function, close: Function, getSchedule: Function, getStatus: Function }}
 */
export function createOptimizerService(ctx) {
  const { state, getCfg, pushLog } = ctx;

  // Initialize optimizer state
  state.optimizer = {
    enabled: false,
    lastRunAt: null,
    lastSchedule: null,
    lastEosSchedule: null,
    source: null,
    rulesCount: 0,
    error: null,
    runCount: 0,
    lastForecastVersion: -1
  };

  // MiSpeL tracker (created once, accumulates yearly feed-in/withdrawal)
  const mispelTracker = createMispelTracker(state, getCfg, pushLog);
  // Zeitpunkt der letzten MiSpeL-Erfassung (mispelIntervalWh).
  let lastMispelAccumulateMs = null;

  // EOS adapter (created once, used when enabled)
  // ctx.eosAdapter: Test-Naht (Minuten-Wache, Plan-Behalten).
  const eosAdapter = ctx.eosAdapter || createEosAdapter(ctx);

  // Erstplan-Wache: holt den ersten EOS-Plan nach einem Neustart in Minuten
  // statt in 15–30 min ab (Diagnose 2026-09-21, Begruendung in
  // eos-first-plan.js). Sie wird im EOS-Block scharf gemacht, solange EOS noch
  // keine Loesung hat, und entschaerft, sobald eine da ist.
  const eosFirstPlanWatch = createEosFirstPlanWatch({
    hasFreshSolution: async (sinceMs) => isFreshEosSolution(await eosAdapter.getOptimizationSolution(1), sinceMs),
    setEmsIntervalSec: (sec) => eosAdapter.setEmsIntervalSec(sec),
    triggerOptimization: () => kickOptimization(),
    pushLog,
    // Als Getter, nicht als Wert: der Dienst wird gebaut, bevor zwingend eine
    // Config vorliegt — und ein GUI-Save wirkt so ohne Neustart.
    pollMs: () => Number(getCfg()?.optimizer?.eosFirstPlanPollMs) || 30_000,
    boostIntervalSec: () => {
      const v = Number(getCfg()?.optimizer?.eosFirstPlanBoostSec);
      return Number.isFinite(v) ? v : 60;
    }
  });

  // DVhub stößt jeden EOS-Lauf selbst an: zur vollen Viertelstunde, mit dem
  // Ladestand im Aufruf (eos-run-trigger.js). Die Erstplan-Wache oben wird nur
  // noch gebraucht, wenn EOS nach eigenem Takt rechnet
  // (optimizer.eosStartAfterPreviousRun).
  // Wirksamer Takt der EOS-Läufe („Automatisch“ = 0 → je nach Slot z. B. 1 h).
  const eosIntervalSec = () => {
    const cfg = getCfg();
    return pickEmsIntervalSec(buildEosOptimization(cfg).interval, cfg.optimizer?.eosEmsIntervalSec);
  };
  const eosRunTrigger = createEosRunTrigger({
    isActive: () => {
      const cfg = getCfg();
      return resolveEosProxy(cfg).enabled && dvhubTriggersEosRuns(cfg) && state.optimizer?.eos?.supported === true;
    },
    getIntervalSec: eosIntervalSec,
    getSlotSec: () => buildEosOptimization(getCfg()).interval,
    getHorizonHours: () => state.optimizer?.eosControlHorizonH ?? null,
    // Wie der Steuerzeitraum zustande kam (Modus, Grund, geschätzte Preise ab) —
    // geht mit dem Plan als eosRun.lastPlanControl (eos-run-trigger.js).
    getControlInfo: () => state.optimizer?.eosControl ?? null,
    collectSoc: async () => (ctx.eosForecastBridge?.socForRun
      ? ctx.eosForecastBridge.socForRun()
      : { skipped: 'forecast bridge not ready' }),
    // Geschätzte Preise nie im Steuerzeitraum: vor jedem Lauf pusht die Bridge
    // im Prozess, der den Lauf anstößt, frisch (Gegenprüfung a6dbbd1d).
    // Ein angekommener Lauf-Push zählt als Push dieser Prognoseversion —
    // sonst kämen pushForecastIfNew-Pushes obendrauf (Geräte-Messwerte, die
    // EOS nie kürzt; Gegenprüfung 7e99580c).
    prepareRun: async () => {
      const bridge = ctx.eosForecastBridge;
      if (!bridge?.prepareRun) return { ok: true, pushed: false };
      const version = ctx.forecastService?.forecastVersion;
      const res = await bridge.prepareRun();
      if (res?.pushed && state.optimizer?.lastEosPush?.ok === true) {
        bridgePushedForecastVersion = version;
        lastRunPushAt = Date.now();
        runPushFailures = 0;
      }
      return res;
    },
    postOptimize: (body, runTimeoutMs) => eosAdapter.triggerOptimization(body, runTimeoutMs),
    // Auch ohne Meldung von EOS (ems.notify_url gibt es nur auf derselben Box).
    // OHMRAKEL42: Meldet EOS den Plan vor der Freigabe, kann ein noch laufender
    // Abruf ihn verwerfen, und der Abruf hier teilt sich dessen Ergebnis. Dann
    // einmal frisch holen, sonst käme der Plan erst mit der Rückfall-Abfrage.
    onSolution: async () => {
      await ctx.eosMonitor?.notifySolutionReady?.();
      if (isOhmState(state)) await fetchApprovedOhmPlan(ctx.eosMonitor, state.optimizer.eosOhm?.approved?.solutionId);
    },
    eosStatus: () => ctx.eosMonitor?.status?.() || null,
    // Gürtel A: Scheitert ein Lauf mit einem heilbaren Datenmangel-Fehler
    // (serve hat seinen RAM-Zustand verloren), fährt der Trigger einmal diesen
    // vollen Reconcile (config-sync + Prognose + SoC per Bridge-Tick) und danach
    // GENAU einen Re-Trigger — statt bis zum nächsten Boundary-Tick zu warten.
    recoverEosState: (reason) => recoverEosState(reason),
    // OHMRAKEL42: ohne geprüfte Werte kein Lauf und kein Plan. Fehlt der
    // Abgleich, gilt das bei OHM als Fehler; andere Fassungen betrifft es nicht.
    verifyBeforeRun: async () => {
      if (!isOhmState(state)) return { ok: true, applies: false };
      if (typeof ctx.eosConfigSync?.verifyBeforeRun !== 'function') return { ok: false, applies: true, error: 'OHMRAKEL42: Abgleich nicht bereit' };
      return ctx.eosConfigSync.verifyBeforeRun();
    },
    verifyAfterRun: (run) => ctx.eosConfigSync.verifyAfterRun(run),
    state,
    pushLog,
  });

  // Gürtel A: Voller Reconcile außer der Reihe + genau ein Re-Trigger. Der
  // Reconcile reist über denselben Bridge-Tick wie der Neustart-Watchdog
  // (beforePush=config-sync, push, afterPush). Danach ein Re-Trigger per
  // trigger() (nicht kick()): kick() wäre durch EOS_RUN_KICK_MIN_GAP_MS gegen
  // den gerade gescheiterten Lauf gesperrt und täte nichts; die Schleifen-
  // sicherung übernimmt der Cooldown im Trigger. Wirft nie.
  async function recoverEosState(reason) {
    // Vor dem Reconcile den config-sync-Cache leeren: reconcile() fährt den
    // normalen config-sync, der unveränderte Abschnitte via sentConfig-Merker
    // ÜBERSPRINGT. Nach einem serve-Neustart (Geräte-Config weg, „Configure an
    // inverter") würde die Config sonst innerhalb der Cache-TTL nicht neu
    // gesendet und der Re-Trigger scheiterte erneut. Der Neustart-Watchdog ruft
    // invalidateSentConfig ebenfalls (server.js onEosRestart) — der Recovery-
    // Pfad tut dasselbe.
    ctx.eosConfigSync?.invalidateSentConfig?.();
    const bridge = ctx.eosForecastBridge;
    if (bridge && typeof bridge.reconcile === 'function') {
      try { await bridge.reconcile(); }
      catch (err) { pushLog('eos_run_self_heal', { reason, phase: 'reconcile', error: err?.message || String(err) }); }
    }
    try { await eosRunTrigger.trigger('recover:data_gap'); }
    catch (err) { pushLog('eos_run_self_heal', { reason, phase: 'retrigger', error: err?.message || String(err) }); }
  }

  // Zeitpunkt des ersten erfolgreichen Prognose-Pushs dieses Prozesses. Eine
  // EOS-Loesung, die davor gerechnet wurde, stammt aus EOS' eigener Datenbank
  // (nach einem Neustart wiederhergestellt) und zaehlt fuer die Erstplan-Wache
  // nicht als Plan.
  let eosFirstPushAt = null;
  // Neue Prognose (forecastVersion) ueber die Bridge an EOS (Review 25.10.2026,
  // Gegenpruefungen zu 2b66d3ee, 5a3108d9, f32de0d7). Die Bridge schreibt auf
  // ihrem Takt (Standard 1 h) und bei neuen Preisen; ohne Anstoss kam eine
  // neue PV-Prognose bis zu einer Stunde spaeter bei EOS an, ein Push je Lauf
  // vervielfachte dagegen die Schreibvorgaenge in EOS (Geraete-Messwerte, die
  // EOS nie kuerzt; MQTT-Wetter hebt die Version jede Minute). Deshalb:
  // - je neuer Version ein Push, hoechstens alle RUN_PUSH_MIN_SPACING_MS;
  //   eine im Fenster zurueckgehaltene Version geht zum Fensterende raus;
  // - als uebertragen zaehlt nur ein Push mit ok; nach dem ersten Fehlschlag
  //   ein Wiederholversuch nach RUN_PUSH_RETRY_MS, danach im 15-min-Takt.
  // - Seit 02.11.2026 pusht die Bridge zusätzlich vor jedem EOS-Lauf
  //   (prepareRun, Preis-Schätzung); ein solcher Push zählt hier mit
  //   (siehe prepareRun oben), damit es nicht mehr Pushes werden.
  let bridgePushedForecastVersion = Symbol('noch kein Push');
  let lastRunPushAt = -Infinity;          // letzter Versuch (Erfolg oder nicht)
  let runPushFailures = 0;                // Fehlschlaege in Folge
  let pendingPushTimer = null;
  let pushTimersStopped = false; // nach close() keinen Nachschub-Timer mehr
  let runPushInFlight = null;
  const RUN_PUSH_MIN_SPACING_MS = 15 * 60_000;
  const RUN_PUSH_RETRY_MS = 2 * 60_000;

  const runPushDueAt = () => lastRunPushAt + (runPushFailures === 1 ? RUN_PUSH_RETRY_MS : RUN_PUSH_MIN_SPACING_MS);

  // Naechsten Versuch zum frühesten erlaubten Zeitpunkt vormerken — fuer eine
  // im Fenster zurueckgehaltene Version und nach einem Fehlschlag, auch wenn
  // bis dahin kein Lauf kommt.
  function schedulePendingPush() {
    if (pendingPushTimer || pushTimersStopped) return;
    pendingPushTimer = setTimeout(() => {
      pendingPushTimer = null;
      const cfg = getCfg();
      if (!cfg.optimizer?.enabled || !resolveEosProxy(cfg).enabled) return;
      pushForecastIfNew().catch(() => {});
    }, Math.max(0, runPushDueAt() - Date.now()));
    pendingPushTimer.unref?.();
  }

  function pushForecastIfNew() {
    const bridge = ctx.eosForecastBridge;
    if (!bridge || typeof bridge.push !== 'function') return Promise.resolve();
    if (runPushInFlight) return runPushInFlight;
    const forecastVersion = ctx.forecastService?.forecastVersion;
    if (forecastVersion === bridgePushedForecastVersion) return Promise.resolve();
    if (Date.now() < runPushDueAt()) {
      schedulePendingPush();
      return Promise.resolve();
    }
    lastRunPushAt = Date.now();
    runPushInFlight = (async () => {
      let pushRes = null;
      // Fehler meldet die Bridge selbst (lastEosPush).
      try { pushRes = await bridge.push(); } catch (err) { pushLog('eos_forecast_bridge_error', { phase: 'optimizer_run', error: err.message }); }
      if (pushRes?.ok === true) {
        bridgePushedForecastVersion = forecastVersion;
        runPushFailures = 0;
      } else {
        runPushFailures += 1;
        schedulePendingPush();
      }
    })().finally(() => { runPushInFlight = null; });
    return runPushInFlight;
  }
  // Zuletzt erfolgreich geholter EOS-Plan (keepLastEosPlan). Liegt auch als
  // Datei im Datenverzeichnis: nach einem Neustart von DVhub war der Plan
  // sonst vergessen, und solange EOS nicht antwortete (laufende Rechnung),
  // uebernahm der interne Optimierer (eHive 2026-10-06: 20 Minuten).
  const lastEosPlanFile = lastEosPlanPath(ctx.dataDir ?? process.env.DV_DATA_DIR);
  let lastEosPlan = readLastEosPlan(lastEosPlanFile);
  // Nur solange der Plan aus der Datei stammt (seit dem Start kein frischer): Regeln daraus bekommen dieselbe Marke
  // wie die wiederhergestellten (plan-age.js) — sonst gälten sie ohne weiteren Lauf länger als der Plan.
  let lastEosPlanMark = lastEosPlan ? storedPlanMark(lastEosPlan.at) : null;
  // Zentrale Ablage für die Anzeige (Inspector u. a.): der zuletzt übernommene
  // Plan samt Zeitpunkt. Wer den Plan sehen will, liest hier — kein Aufruf an
  // EOS. Am ctx und nicht in state.optimizer, damit /api/optimizer/status den
  // Plan nicht doppelt ausliefert.
  ctx.eosPlanStore = { get: () => (lastEosPlan ? { schedule: lastEosPlan.schedule, at: lastEosPlan.at } : null) };
  // generated_at der EOS-Loesung, die der letzte Lauf abgeholt hat. Die
  // Minuten-Wache vergleicht damit — sonst folgt die Wallbox-Bruecke (30-s-
  // Takt) schon dem neuen Plan, die Akku-Regeln bis zu 15 min dem alten
  // (23.09.: Auto laedt 11 kW nach neuem Plan, Akku haelt nach altem → Netz).
  let lastAppliedEosStamp = null;
  // Die Minuten-Wache liest den Stempel aus dem EOS-Monitor (kein eigener
  // Abruf der grossen Loesung). Ohne Monitor (Tests) wie frueher selbst fragen.
  async function eosSolutionStamp() {
    if (ctx.eosMonitor?.status) return ctx.eosMonitor.status().solutionGeneratedAt || null;
    try {
      const sol = await eosAdapter.getOptimizationSolution(1);
      return sol?.generatedAt || null;
    } catch {
      return null;
    }
  }
  // Neuer EOS-Plan (Push von EOS oder Rueckfall-Abfrage des Monitors) → sofort
  // uebernehmen, nicht erst zur naechsten vollen Minute.
  function onNewEosPlan(stamp) {
    const cfg = getCfg();
    if (isRunning || !cfg.optimizer?.enabled || (cfg.optimizer?.primarySource ?? 'internal') === 'internal') return;
    // Auch ohne bisher übernommenen EOS-Plan (z. B. DVhub neu gestartet, als EOS
    // noch keinen hatte, und die Erstplan-Wache hat aufgegeben): ein neuer Plan
    // wird sofort übernommen. Je Plan nur ein Anstoß (Stempel wird vorher gesetzt).
    if (!resolveEosProxy(cfg).enabled) return;
    if (!stamp || stamp === lastAppliedEosStamp) return;
    pushLog('eos_new_plan_detected', { generatedAt: stamp, previous: lastAppliedEosStamp });
    lastAppliedEosStamp = stamp;
    runOptimization().catch(err => pushLog('optimizer_error', { error: err.message }));
  }

  // Fuer eos-config-sync: solange die Wache geboostet hat, schreibt der Sync
  // ihren Takt statt des Soll-Takts und speichert den Boost nicht auf Platte.
  ctx.getEosEmsIntervalBoost = () => {
    if (!eosFirstPlanWatch.isBoosted()) return null;
    const st = eosFirstPlanWatch.getState();
    return { boostSec: st.boostIntervalSec, restoreSec: st.restoreSec };
  };

  // Run mutex and generation guard
  let runGeneration = 0;
  let isRunning = false;

  // Laeuft gerade ein Optimierungslauf, verpufft ein Aufruf am isRunning-Mutex
  // in runOptimization — und ein frischer EOS-Plan bliebe bis zum naechsten
  // regulaeren Lauf liegen. Darum kurz spaeter erneut anstossen.
  function kickOptimization(versuch = 0) {
    if (isRunning && versuch < 3) {
      const t = setTimeout(() => kickOptimization(versuch + 1), 5_000);
      if (typeof t.unref === 'function') t.unref();
      return;
    }
    runOptimization().catch(err => pushLog('optimizer_error', { error: err.message }));
  }

  /**
   * EOS wurde neu gestartet (Wache in eos-forecast-bridge.js, neue pid in
   * /v1/health). Die Bruecke hat Prognosen und Config schon neu geschickt; EOS
   * rechnet damit aber erst zum naechsten ems.interval-Tick (bis 15 min), und
   * die aus EOS' Datenbank wiederhergestellte Loesung gilt faelschlich als
   * frisch, weil eosFirstPushAt noch vom DVhub-Start stammt. Deshalb: Zeitpunkt
   * zuruecksetzen und einen Lauf anstossen — der findet keine frische
   * Loesung und macht die Erstplan-Wache scharf (Boost auf 60 s).
   */
  function notifyEosRestart() {
    eosFirstPushAt = null;
    pushLog('eos_restart_first_plan', {});
    kickOptimization();
  }

  /**
   * Neuplan sofort, obwohl EOS nicht neu gestartet wurde — z. B. weil das
   * E-Auto angesteckt/abgezogen und dadurch bei EOS an-/abgemeldet wurde. Gleicher
   * Weg wie nach einem Neustart: die alte Loesung gilt nicht mehr als frisch,
   * die Erstplan-Wache holt die neue (Boost auf 60 s) statt zum naechsten
   * 15-Minuten-Takt.
   */
  function requestEosReplan(reason) {
    eosFirstPushAt = null;
    pushLog('eos_replan_requested', { reason: reason || null });
    eosRunTrigger.kick(`replan:${reason || 'unknown'}`);
    // EOS nach eigenem Takt + Steuerzeitraum „automatisch“: Der Steuerzeitraum
    // hängt an Abfahrt und Gerätefristen; ohne Lauf-Anstoß (prepareRun) käme
    // er erst mit dem nächsten Prognose-Push an — so lange plante EOS gegen den
    // alten (Codex-Gegenprüfung 6510846b). Neuplan-Anlässe sind selten.
    const cfg = getCfg();
    if (!dvhubTriggersEosRuns(cfg) && controlHorizonMode(cfg) === 'auto' && typeof ctx.eosForecastBridge?.push === 'function') {
      ctx.eosForecastBridge.push().catch((err) => pushLog('eos_forecast_bridge_error', { phase: 'replan', error: err?.message || String(err) }));
    }
    kickOptimization();
  }

  /**
   * Neuplan nur bei seltenem Takt (über 15 min, eos-replan-triggers.js) — z. B.
   * neue Day-Ahead-Preise: mit 15 min rechnet EOS ohnehin gleich neu.
   */
  function requestEosReplanIfSparse(reason) {
    if (!sparseEosCadence(eosIntervalSec())) return false;
    requestEosReplan(reason);
    return true;
  }

  /**
   * Core optimization run. Gates on optimizer.enabled per run (NOT in start()).
   * Uses forecastVersion for change detection and generation guard for supersession.
   */
  async function runOptimization() {
    if (isRunning) return; // Skip if already running

    const cfg = getCfg();
    // Sync status with current config (hot-reload aware)
    state.optimizer.enabled = cfg.optimizer?.enabled ?? false;
    if (!cfg.optimizer?.enabled) return; // Gate per run, NOT in start()

    // Pro-Gating (Task #11): the optimizer dispatch layer (the EOS-actuation path,
    // primarySource=eos on prod) is a Pro feature. Without an active licence it does
    // NOT run — the box falls back to the free Stage 1/2 small-market-automation
    // (those rules are produced independently in schedule-eval) and the forecast
    // values stay visible. The code is installed either way; a licence activation
    // re-enables it live via the transition hook (no restart). Defensive: a missing
    // isProActive never gates, so prod (licensed) + older ctx shapes are unaffected.
    if (typeof ctx.licenseService?.isProActive === 'function' && ctx.licenseService.isProActive() === false) {
      if (state.optimizer.source !== 'gated_no_license') {
        ctx.pushLog?.('optimizer_gated_no_license', { fallback: 'stage1_2' });
        state.optimizer.source = 'gated_no_license';
      }
      return;
    }

    isRunning = true;
    const thisGeneration = ++runGeneration;

    try {
      // 1. Get forecast via forecastService (async)
      const forecastResponse = await ctx.forecastService.buildForecastResponse();

      // 2. Normalize forecast (ISO -> epoch-ms)
      const normalized = normalizeForecast(forecastResponse);
      const pvSlots = normalized.pv.slots;
      const loadSlots = normalized.load.slots;

      if (normalized.price.slots.length === 0) {
        state.optimizer.error = 'No price data available';
        return;
      }

      // 2b. Enrich price slots with fully-loaded costs (OPTI-06)
      // Wire applicableValueOverrideCtKwh from user config to cost model (#18)
      const applicableValueCtKwh = cfg.userEnergyPricing?.applicableValueOverrideCtKwh ?? undefined;
      const enrichedPriceSlots = enrichPriceSlotsWithCosts(
        normalized.price.slots, cfg,
        applicableValueCtKwh != null ? { applicableValueCtKwh } : {}
      );

      // 3. Per-slot confidence average (NOT state.forecast.pv.confidence -- issue #7)
      const confidence = averageSlotConfidence([...pvSlots, ...enrichedPriceSlots]);

      // 4. Battery params from config + confidence gating
      //    Single-floor model (2026-06-16): the internal optimizer's discharge
      //    floor IS the hard floor (optimizer.hardFloorSocPct). The legacy soft
      //    optimizer.minSocPct knob was retired from the UI (it never governed
      //    the EOS path); honour it only if a legacy config still carries it,
      //    else fall back to the single hard floor.
      // Zweite GX am selben Anschluss: Akku beider Anlagen (multi-gx/planning).
      const planCfg = planningCfg(ctx, cfg);
      const batteryParams = {
        minSocPct: planningMinSocPct(ctx, cfg.optimizer.minSocPct ?? cfg.optimizer.hardFloorSocPct ?? 5),
        maxSocPct: cfg.optimizer.maxSocPct ?? 100,
        maxChargeW: planCfg.optimizer.maxChargeW ?? 3000,
        maxDischargeW: planCfg.optimizer.maxDischargeW ?? 3000
      };
      const gate = applyConfidenceGating(batteryParams, confidence);

      // 5. Battery model params
      const batteryModel = {
        capacityWh: planCfg.optimizer.batteryCapacityWh ?? 10000,
        maxSocPct: batteryParams.maxSocPct,
        maxChargeW: batteryParams.maxChargeW,
        maxDischargeW: batteryParams.maxDischargeW,
        currentSocPct: planningSocPct(ctx) ?? 50 // D-06: anchor to reality
      };

      // 6. Grid permission flags from config
      //    RULE: Both flags simultaneously = only with Pauschaloption or Abgrenzungsoption.
      //    Without MiSpeL: either charge OR discharge, never both (no grid arbitrage).
      const rawGridCharge = cfg.optimizer.allowGridCharge ?? false;
      const rawGridDischarge = cfg.optimizer.allowGridDischarge ?? false;
      // Nur Netzspeicher (grid-storage.js): ohne PV gibt es nichts zu vermischen.
      // „Netzladen auch ohne Pauschal-/Abgrenzungsoption“: bewusst freigegeben.
      const mispelActive = isMispelReleased(cfg);

      let allowGridCharge = rawGridCharge;
      const allowGridDischarge = rawGridDischarge;

      if (rawGridCharge && rawGridDischarge && !mispelActive) {
        // Both set without Pauschaloption/Abgrenzung — enforce: only one allowed
        // Prefer discharge (DV/Einspeisung is the more common use case)
        allowGridCharge = false;
        pushLog('optimizer_grid_guard', {
          reason: 'allowGridCharge + allowGridDischarge ohne Pauschaloption/Abgrenzung nicht erlaubt. Netzladen deaktiviert. Bewusst freigeben: „Netzladen auch ohne Pauschal-/Abgrenzungsoption“.',
          mispelMode: cfg.optimizer?.mispel?.mode ?? 'none'
        });
      }

      // 6b. Multi-day awareness pre-filter (OPTI-09)
      const avgFeedIn = enrichedPriceSlots.length > 0
        ? enrichedPriceSlots.reduce((s, p) => s + (p.feedInCtKwh ?? 0), 0) / enrichedPriceSlots.length
        : 0;
      const avgImport = enrichedPriceSlots.length > 0
        ? enrichedPriceSlots.reduce((s, p) => s + (p.importCtKwh ?? 0), 0) / enrichedPriceSlots.length
        : 0;
      const rtEff = cfg.optimizer?.roundTripEfficiency ?? 0.92;

      const multiDayResult = assessMultiDayHold(
        pvSlots, loadSlots,
        planCfg.optimizer?.batteryCapacityWh ?? 10000,
        avgFeedIn, avgImport, rtEff,
        { timeZone: cfg.schedule?.timezone || 'Europe/Berlin' }
      );

      let effectiveAllowGridDischarge = allowGridDischarge;
      if (multiDayResult.holdBattery) {
        effectiveAllowGridDischarge = false; // Suppress feed-in today
        pushLog('optimizer_multi_day_hold', {
          reason: multiDayResult.reason,
          tomorrowPvKwh: multiDayResult.tomorrowPvKwh,
          tomorrowDeficitKwh: multiDayResult.tomorrowDeficitKwh
        });
      }

      // Netzstrom im Akku (grid-share.js): solange er über der Schwelle liegt,
      // plant auch der eingebaute Planer keinen Akku-Verkauf.
      if (effectiveAllowGridDischarge && ctx.gridShare?.isLocked?.() === true) {
        effectiveAllowGridDischarge = false;
        pushLog('optimizer_grid_share_lock', { reason: 'Netzstrom im Akku — keine Akku-Einspeisung geplant' });
      }

      // 6c. MiSpeL profitability check (OPTI-08)
      const mispelMode = cfg.optimizer?.mispel?.mode ?? 'none';
      let effectivePriceSlots = enrichedPriceSlots;
      if (mispelMode !== 'none') {
        effectivePriceSlots = enrichedPriceSlots.map(slot => {
          const result = mispelTracker.isGridChargeProfitable(slot.importCtKwh);
          return {
            ...slot,
            importCtKwh: result.adjustedImportCtKwh
          };
        });
      }

      // 7. Choose the internal optimizer: 'heuristic' explicitly, otherwise
      //    MILP with heuristic fallback (RAM tiers removed 2026-10-03).
      const strategy = cfg.optimizer.strategy ?? 'auto';
      let internalSchedule;

      if (strategy === 'heuristic') {
        internalSchedule = buildHeuristicSchedule({
          priceSlots: effectivePriceSlots, pvSlots, loadSlots,
          batteryModel, confidenceGate: gate,
          allowGridCharge, allowGridDischarge: effectiveAllowGridDischarge
        });
      } else {
        // Try MILP, fall back to heuristic
        internalSchedule = await buildMilpSchedule({
          priceSlots: effectivePriceSlots, pvSlots, loadSlots,
          batteryModel, confidenceGate: gate,
          allowGridCharge, allowGridDischarge: effectiveAllowGridDischarge
        });
        if (internalSchedule === null) {
          // MILP unavailable (HiGHS missing), fall back
          internalSchedule = buildHeuristicSchedule({
            priceSlots: effectivePriceSlots, pvSlots, loadSlots,
            batteryModel, confidenceGate: gate,
            allowGridCharge, allowGridDischarge: effectiveAllowGridDischarge
          });
        }
      }

      // 7b. EOS adapter (whenever an EOS is configured). Until 2026-10-03 this
      // was gated on the RAM tier (>= 2 GB): a 1-GB box (eHive) ran EOS every
      // 15 min and never used a single plan. The tiers are gone.
      let eosSchedule = null;
      let eosGridSetpoints = null;
      let eosOhmVerified = false; // Plan aus einem geprüften OHMRAKEL42-Lauf
      if (resolveEosProxy(cfg).enabled) {
        try {
          // Prognose an EOS: schreibt allein die Forecast-Bridge (Adapter
          // ueberschrieb mit der rohen Stundenlast ihre Reihe). Sie traegt ihr
          // Ergebnis selbst in state.optimizer.lastEosPush ein. Der Lauf stoesst
          // sie nur bei neuer Prognose an (pushForecastIfNew) — im ersten Lauf
          // des Prozesses immer, damit eosFirstPushAt hinter einem echten Push
          // liegt. Ein Fehler beim Push haelt den Plan-Abruf nicht auf.
          await pushForecastIfNew();
          if (eosFirstPushAt === null) eosFirstPushAt = Date.now();
          // eosSchedule = FRBC dispatch (battery power) for display/comparison.
          // eosGridSetpoints = net-grid control slots from EOS' SOLUTION (T-0118)
          // — the actuatable export plan the old plan→power path threw away.
          // Die Loesung EINMAL holen und fuer Stempel, Plan-Anzeige, Stellwerte
          // und Erstplan-Pruefung nutzen (vorher 3–4 Abrufe je Lauf; EOS
          // serialisiert dafuer jedes Mal den ganzen Plan). Der Stempel gehoert
          // damit genau zu den Stellwerten; rechnet EOS waehrenddessen neu,
          // meldet der Monitor den neueren Plan und es wird nachgezogen.
          const eosSolution = await eosAdapter.getOptimizationSolution(8 * 24 * 4).catch(() => null);
          if (eosSolution) ctx.eosMonitor?.ingest?.(eosSolution);
          // Seltener Takt: läuft der Ladestand dem Plan davon (Wolken, Last),
          // außer der Reihe neu rechnen (eos-replan-triggers.js). kick() hält
          // ohnehin 2 min Abstand; ein frischer Plan beginnt beim echten SoC.
          if (dvhubTriggersEosRuns(cfg) && !eosRunTrigger.isRunning()) {
            const drift = socDriftReplan({
              solution: eosSolution, liveSocPct: Number(planningSocPct(ctx)), nowMs: Date.now(), intervalSec: eosIntervalSec(),
            });
            if (drift.replan) {
              pushLog('eos_soc_drift', { expectedPct: drift.expectedPct, livePct: drift.livePct, deltaPct: drift.deltaPct });
              requestEosReplan('soc_drift');
            }
          }
          const solStamp = eosSolution?.generatedAt || null;
          eosOhmVerified = eosSolution?.planner === 'ohmrakel42';
          eosSchedule = await eosAdapter.pullSchedule({ solution: eosSolution });
          // planSlots: Schwelle fürs Peak-Shaving steht am Plan (EOS-PR D).
          eosGridSetpoints = await eosAdapter.pullGridSetpoints(undefined, { solution: eosSolution, planSlots: eosSchedule });
          if (solStamp) lastAppliedEosStamp = solStamp;

          // Direkt nach einem Neustart hat EOS noch keine Loesung: der eigene
          // Start-Run lief ohne Prognosen ins Leere, gerechnet wird erst zum
          // naechsten ems.interval-Tick. Ohne Wache wuerde DVhub bis zum
          // naechsten eigenen Lauf (15 min) nicht mehr nachfragen.
          // Leere Setpoints allein sind kein Grund zu warten: eine Loesung kann
          // da sein und trotzdem keinen stellbaren Slot im Horizont haben.
          // Gewartet wird nur, wenn EOS ueberhaupt noch nichts gerechnet hat.
          // Eine aus EOS' Datenbank wiederhergestellte Loesung (vor unserem
          // ersten Push gerechnet) zaehlt dabei als "nichts".
          const eosHatNochNichts = (!eosGridSetpoints || eosGridSetpoints.length === 0)
            && !isFreshEosSolution(eosSolution, eosFirstPushAt);
          if (dvhubTriggersEosRuns(cfg)) {
            // DVhub stößt die Läufe an: fehlt der Plan, sofort rechnen lassen
            // statt bis zur nächsten Viertelstunde zu warten. Die Erstplan-Wache
            // (senkt EOS' eigenen Takt) bleibt dabei immer aus — auch solange der
            // Abgleich EOS noch nicht erkannt hat (eHive 2026-10-11: sonst blieb
            // ems.interval nach dem Start auf 60 s stehen).
            if (eosHatNochNichts) eosRunTrigger.kick('no_plan');
            eosFirstPlanWatch.disarm()
              .catch(err => pushLog('eos_first_plan_disarm_failed', { error: err.message }));
          } else if (eosHatNochNichts) {
            const emsSollSec = pickEmsIntervalSec(
              buildEosOptimization(cfg).interval,
              cfg.optimizer?.eosEmsIntervalSec
            );
            eosFirstPlanWatch.arm({ restoreIntervalSec: emsSollSec, freshSince: eosFirstPushAt })
              .catch(err => pushLog('eos_first_plan_arm_failed', { error: err.message }));
          } else {
            eosFirstPlanWatch.disarm()
              .catch(err => pushLog('eos_first_plan_disarm_failed', { error: err.message }));
          }
        } catch (err) {
          pushLog('optimizer_eos_error', { error: err.message });
        }
      }

      // 8. Check generation guard before applying results
      if (thisGeneration !== runGeneration) return;

      // 9. Resolve primarySource (per D-15)
      const primarySource = cfg.optimizer.primarySource ?? 'internal';
      let winningSchedule;
      let source;
      let eosWaiting = false;
      // Wann der EOS-Plan hinter den Regeln zuletzt gültig war: jetzt geholt oder der Zeitpunkt des behaltenen Plans.
      let eosPlanAt = Date.now();
      let eosPlanStored = null;

      if (primarySource === 'internal') {
        winningSchedule = internalSchedule;
        source = 'internal';
      } else if (primarySource === 'eos') {
        const freshPlan = Array.isArray(eosSchedule) && eosSchedule.length > 0;
        const storedGone = lastEosPlanMark != null
          && storedPlanState(lastEosPlan?.at, lastEosPlanMark, eosPlanKeepMs(cfg)) === 'expired';
        const kept = (freshPlan && eosGridSetpoints) || storedGone
          ? null
          // Mit OHMRAKEL42 nur einen gemerkten Plan weiterfahren, der bei der
          // Übernahme geprüft war. Er gilt auch dann weiter, wenn jetzt ein
          // Rücklesen scheitert: Seine Werte stimmten. Pläne ohne diesen
          // Vermerk (vor dem Umstieg gemerkt) können ungeprüft sein.
          : (isOhmLikeState(state) && lastEosPlan?.ohmVerified !== true
            ? null
            : keepLastEosPlan(lastEosPlan, Date.now(), eosPlanKeepMs(cfg)));
        if (freshPlan && eosGridSetpoints) {
          winningSchedule = eosSchedule;
          source = 'eos';
          lastEosPlan = {
            schedule: eosSchedule, gridSetpoints: eosGridSetpoints, at: eosPlanAt,
            ...(eosOhmVerified ? { ohmVerified: true } : {}),
          };
          lastEosPlanMark = null;
          writeLastEosPlan(lastEosPlanFile, lastEosPlan, (e) => pushLog('eos_plan_store_error', { error: e.message }));
        } else if (kept) {
          // EOS liefert gerade nichts Verwertbares (Neustart, Umkonfiguration,
          // Aussetzer) → letzten gueltigen Plan weiterfahren statt intern.
          winningSchedule = kept.schedule;
          eosGridSetpoints = kept.gridSetpoints;
          source = 'eos';
          eosPlanAt = kept.at;
          eosPlanStored = lastEosPlanMark;
          pushLog('eos_plan_kept', {
            planAt: new Date(kept.at).toISOString(),
            openSlots: kept.schedule.length,
            reason: freshPlan ? 'no_solution' : 'no_plan'
          });
        } else if (freshPlan) {
          winningSchedule = eosSchedule;
          source = 'eos';
        } else {
          // Kein gueltiger EOS-Plan (mehr) — weder frisch noch gemerkt. Dann
          // wird GEWARTET, nicht ersatzweise geplant (Christin 2026-10-06): die
          // eingebaute Schwellenregel verkauft in teuren Viertelstunden mit
          // voller Leistung und kennt keine Nachtreserve; als stiller Ersatz
          // hat sie am 06.10. nach einem Neustart 21 Verkaufsregeln gesetzt.
          // Stattdessen plant die Kleine Boersenautomatik als Rueckfallebene
          // (market-automation-builder: isEosFallbackActive) — mit Suchfenster
          // und Reserve. Ist das abgeschaltet, gelten nur die Regeln von Hand.
          winningSchedule = [];
          eosGridSetpoints = [];
          source = 'eos';
          eosWaiting = true;
        }
      } else if (primarySource === 'best') {
        // Estimate net-cost delta over horizon for each schedule
        if (eosSchedule && eosSchedule.length > 0) {
          const internalCost = estimateNetCost(internalSchedule, effectivePriceSlots, pvSlots, loadSlots);
          const eosCost = estimateNetCost(eosSchedule, effectivePriceSlots, pvSlots, loadSlots);
          if (eosCost < internalCost) {
            winningSchedule = eosSchedule;
            source = 'eos';
          } else {
            winningSchedule = internalSchedule;
            source = 'internal';
          }
        } else {
          winningSchedule = internalSchedule;
          source = 'internal';
        }
      } else {
        winningSchedule = internalSchedule;
        source = 'internal';
      }

      // 10. Resolve the GRID-setpoint control slots from the winning source.
      //  • EOS: its solution is ALREADY net-grid setpoints (AC-side, loss-correct
      //    — eosGridSetpoints). Do NOT re-balance via optimizerSlotsToGridSetpoints
      //    (that reconstructs grid from DVhub's own PV/load forecast, which would
      //    diverge from EOS' internal forecast). EOS owns the full plan incl. self-
      //    consumption + curtailment-prep emptying, so we also skip the DV forecast
      //    self-consume rules. Only EOS' deliberate exports are emitted (the
      //    adapter already drops imports/holds and negative-price slots).
      //  • internal: convert the MILP/heuristic BATTERY dispatch into GRID setpoints
      //    via the power balance (grid = load − PV + powerW) and DROP self-
      //    consumption slots (the −1250/−5000 night-export bug fix).
      let gridSlots;
      let dvRules = [];
      if (source === 'eos') {
        gridSlots = releasedEosGridSlots(eosGridSetpoints, getCfg());
      } else {
        gridSlots = optimizerSlotsToGridSetpoints(winningSchedule, pvSlots, loadSlots);
        // dvRules ALREADY carry grid setpoints in powerW (e.g. 0 = self-consume) —
        // append AFTER the balance transform so they are not re-balanced.
        dvRules = applyDvForecastLogic(normalized, state, getCfg);
      }
      const finalSlots = dvRules.length > 0 ? [...gridSlots, ...dvRules] : gridSlots;

      // 11. Convert to schedule rules
      const newRules = buildScheduleRules({
        slots: finalSlots,
        source: 'forecast_optimizer',
        optimizer: source,
        getCfg,
        planAt: eosPlanAt
      }).map((r) => (eosPlanStored ? { ...r, _stored: eosPlanStored } : r));

      // 12. Check generation guard again before applying
      if (thisGeneration !== runGeneration) return;

      // 13. Atomic replacement
      state.schedule.rules = insertOptimizerRules(
        state.schedule.rules, newRules, 'forecast_optimizer'
      );
      // Für einen Neustart ablegen (nicht in die Config — rule-store.js).
      ctx.persistOptimizerRules?.();

      // 14. Update optimizer state
      const currentVersion = ctx.forecastService.forecastVersion;
      state.optimizer.lastRunAt = new Date().toISOString();
      state.optimizer.lastSchedule = winningSchedule;
      state.optimizer.lastEosSchedule = eosSchedule;
      state.optimizer.source = source;
      const waitingChanged = (state.optimizer.eosWaiting === true) !== eosWaiting;
      if (eosWaiting && waitingChanged) {
        pushLog('eos_plan_waiting', {
          reason: 'kein gueltiger EOS-Plan',
          fallback: cfg.optimizer?.eosFallbackSma !== false ? 'Kleine Börsenautomatik' : 'keiner (nur Regeln von Hand)'
        });
      }
      if (!eosWaiting && waitingChanged) pushLog('eos_plan_back', {});
      state.optimizer.eosWaiting = eosWaiting;
      // Rückfallebene ein- bzw. ausschalten: die Kleine Börsenautomatik plant
      // sofort neu (und räumt ihre Regeln weg, sobald EOS wieder liefert).
      if (waitingChanged && typeof ctx.regenerateSmallMarketAutomationRules === 'function') {
        ctx.regenerateSmallMarketAutomationRules({ force: true })
          .catch((e) => pushLog('sma_regen_error', { error: e.message }));
      }
      state.optimizer.rulesCount = newRules.length;
      state.optimizer.error = null;
      state.optimizer.runCount++;
      state.optimizer.lastForecastVersion = currentVersion;

      // 14b. Update MiSpeL yearly tracker (OPTI-08)
      if (mispelMode !== 'none' && state.victron) {
        const gridPowerW = state.victron.gridPower ?? 0; // positive = import, negative = export
        const nowMs = Date.now();
        const { feedInWh, gridWithdrawalWh } = mispelIntervalWh(gridPowerW, nowMs, lastMispelAccumulateMs);
        lastMispelAccumulateMs = nowMs;
        mispelTracker.update(feedInWh, gridWithdrawalWh);
      }

      // 14c. Persist optimizer run to DB (Phase 05 follow-up — exposes curves
      //      for leitstand chart via /api/optimizer/runs/latest).
      //      Don't block main run on persistence errors.
      const store = ctx.telemetryStore;
      if (store && typeof store.writeOptimizerRun === 'function') {
        try {
          // Build a dense hourly "battery_power_w" series from the sparse schedule
          // slots. This gives the chart a continuous line from now → now+48h.
          const HORIZON_H = 48;
          const nowMs = Date.now();
          const hourStart = Math.floor(nowMs / 3_600_000) * 3_600_000;
          const series = [];

          // D-B3: aggregate 15-min slots to 1h BEFORE the loop (fixes .find() dropping slots)
          const pvSlots1h = aggregateTo1h(pvSlots, 'powerW');
          const loadSlots1h = aggregateTo1h(loadSlots, 'powerW');
          const priceSlots1h = aggregateTo1h(effectivePriceSlots, 'importCtKwh');

          for (let h = 0; h < HORIZON_H; h++) {
            const slotStart = hourStart + h * 3_600_000;
            const slotEnd = slotStart + 3_600_000;

            // Find schedule slot overlapping this hour
            const active = winningSchedule.find(s =>
              s.ts < slotEnd && (s.endTs || (s.ts + 3_600_000)) > slotStart
            );
            const batteryW = active ? Number(active.powerW) || 0 : 0;
            series.push({
              seriesKey: 'battery_power_w',
              scope: 'plan',
              ts: new Date(slotStart).toISOString(),
              resolutionSeconds: 3600,
              value: batteryW,
              unit: 'W'
            });

            // Price input (match 1h-aggregated slot)
            const priceSlot = priceSlots1h.find(p => p.ts === slotStart);
            if (priceSlot && priceSlot.importCtKwh != null) {
              series.push({
                seriesKey: 'price_import_ct_kwh',
                scope: 'input',
                ts: new Date(slotStart).toISOString(),
                resolutionSeconds: 3600,
                value: Number(priceSlot.importCtKwh),
                unit: 'ct/kWh'
              });
            }

            // PV forecast input (1h-aggregated)
            const pvSlot = pvSlots1h.find(p => p.ts === slotStart);
            if (pvSlot && pvSlot.powerW != null) {
              series.push({
                seriesKey: 'pv_power_w',
                scope: 'input',
                ts: new Date(slotStart).toISOString(),
                resolutionSeconds: 3600,
                value: Number(pvSlot.powerW),
                unit: 'W'
              });
            }

            // Load forecast input (1h-aggregated)
            const loadSlot = loadSlots1h.find(l => l.ts === slotStart);
            if (loadSlot && loadSlot.powerW != null) {
              series.push({
                seriesKey: 'load_power_w',
                scope: 'input',
                ts: new Date(slotStart).toISOString(),
                resolutionSeconds: 3600,
                value: Number(loadSlot.powerW),
                unit: 'W'
              });
            }
          }

          await store.writeOptimizerRun({
            optimizer: source,
            runStartedAt: new Date(nowMs),
            runFinishedAt: new Date(),
            status: 'applied',
            source: 'dvhub_optimizer',
            inputJson: { confidence, rulesCount: newRules.length },
            resultJson: { slots: winningSchedule.slice(0, 50) },
            series
          });
        } catch (persistErr) {
          pushLog('optimizer_persist_error', { error: persistErr.message });
        }
      }

      // 15. Log
      pushLog('optimizer_run', {
        source,
        rulesCount: newRules.length,
        confidence,
        runCount: state.optimizer.runCount,
        forecastVersion: currentVersion
      });

    } catch (err) {
      state.optimizer.error = err.message;
      pushLog('optimizer_error', { error: err.message });
    } finally {
      isRunning = false;
    }
  }

  // --- Timers ---
  let pollTimer = null;
  let fallbackTimer = null;

  let unsubscribeEosPlan = null;
  function startTimers() {
    if (!unsubscribeEosPlan && ctx.eosMonitor?.onSolution) {
      unsubscribeEosPlan = ctx.eosMonitor.onSolution((stamp) => onNewEosPlan(stamp));
    }
    // Poll for forecast changes every 60s (D-02)
    pollTimer = setInterval(async () => {
      const currentVersion = ctx.forecastService.forecastVersion;
      if (currentVersion !== state.optimizer.lastForecastVersion) {
        runOptimization().catch(err => pushLog('optimizer_error', { error: err.message }));
        return;
      }
      // Neuer EOS-Plan seit dem letzten Lauf? Dann sofort uebernehmen.
      try {
        const cfg = getCfg();
        if (isRunning || !cfg.optimizer?.enabled || (cfg.optimizer?.primarySource ?? 'internal') === 'internal') return;
        if (!resolveEosProxy(cfg).enabled) return;
        // Je neuem Plan nur EIN Anstoss, auch wenn der Lauf den EOS-Teil
        // ueberspringt (z. B. EOS-Proxy aus) — sonst jede Minute ein Lauf.
        onNewEosPlan(await eosSolutionStamp());
      } catch (err) {
        pushLog('optimizer_error', { error: err.message });
      }
    }, 60_000);

    // Fallback: sunrise-aware reopt -- uses shorter interval during 05:00-10:00 (#16b)
    // Uses recursive setTimeout instead of setInterval so interval adapts each tick.
    function scheduleFallback() {
      const interval = getOptInterval(getCfg());
      fallbackTimer = setTimeout(async () => {
        try {
          await runOptimization();
        } catch (err) {
          pushLog('optimizer_error', { error: err.message });
        }
        scheduleFallback(); // Reschedule with potentially different interval
      }, interval);
    }
    scheduleFallback();
  }

  // --- Lifecycle ---

  /**
   * Start optimizer service. Does NOT exit if !enabled -- timers start unconditionally.
   * getCfg().optimizer.enabled is checked per-run in runOptimization().
   */
  async function start() {
    state.optimizer.enabled = getCfg().optimizer?.enabled ?? false;
    pushTimersStopped = false;
    startTimers(); // Always start timers -- runOptimization gates on enabled
    eosRunTrigger.start(); // tut nichts, solange keine EOS-Anbindung erkannt ist

    // Initial run (if enabled)
    if (getCfg().optimizer?.enabled) {
      runOptimization().catch(err => pushLog('optimizer_error', { error: err.message }));
    }
  }

  /**
   * Graceful shutdown. Clear all timers.
   */
  async function close() {
    if (pollTimer) clearInterval(pollTimer);
    if (unsubscribeEosPlan) { unsubscribeEosPlan(); unsubscribeEosPlan = null; }
    if (fallbackTimer) clearTimeout(fallbackTimer); // setTimeout-based since #16b
    if (pendingPushTimer) clearTimeout(pendingPushTimer);
    pushTimersStopped = true;
    pollTimer = null;
    fallbackTimer = null;
    pendingPushTimer = null;
    eosFirstPlanWatch.stop();
    eosRunTrigger.stop();
  }

  return {
    start,
    close,
    notifyEosRestart,
    requestEosReplan,
    requestEosReplanIfSparse,
    getSchedule: () => state.optimizer.lastSchedule,
    getStatus: () => ({ ...state.optimizer, mispel: state.optimizer.mispel })
  };
}
