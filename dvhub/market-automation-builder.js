// market-automation-builder.js -- SMA rule generation factory + shared constants.
// Extracted from server.js (Phase 4, Plan 01).
// Imports: small-market-automation.js, milp-optimizer.js, sun-times-cache.js, server-utils.js

import { effectiveInverterCurve } from './services/inverter-efficiency/calibrator.js';
import { berlinDateString } from './server-utils.js';
import { toFiniteNumber } from './util.js';
import {
  buildAutomationRuleChain,
  buildChainVariants,
  computeAvailableEnergyKwh,
  computeDynamicAutomationMinSocPct,
  computeEnergyBasedSlotAllocation,
  computeForecastReserveSocPct,
  computeNextPeriodBounds,
  expandChainSlots,
  filterSlotsByTimeWindow,
  filterFreeAutomationSlots,
  pickBestAutomationPlan,
  pickMultiBlockPlan,
  SLOT_DURATION_HOURS
} from './small-market-automation.js';
import { loadedMilpSolver, loadMilpSolver, MILP_NEEDS_SOLVER, pickMilpPlanSync } from './milp-optimizer.js';
import { readSunTimesForDate } from './sun-times-cache.js';
import { modbusWriteFenceGeneration } from './transport-modbus.js';

// --- Named exports (shared constants + helper) ---

export const SMALL_MARKET_AUTOMATION_SOURCE = 'small_market_automation';
export const SMALL_MARKET_AUTOMATION_DISPLAY_TONE = 'yellow';
export const SMA_ID_PREFIX = 'sma-';
export const SLOT_DURATION_MS = 15 * 60 * 1000;

// Cold-start / read-failure fallback for the live Victron min-SoC
// (state.victron.minSocPct is null at boot — server.js:272). Fires ONLY in the
// transient window before the first device read lands; once the live value is
// present, the real device floor is used. Value 5 = the Victron 5% blackout
// hard floor ("Böden 5/5/5" prod policy). The Victron itself enforces its own
// configured floors regardless of this fallback (operator-confirmed 2026-06-20).
export const VICTRON_MIN_SOC_FALLBACK_PCT = 5;

// Sicherheitspuffer der Prognose-Anpassung: bleibt zusätzlich zur errechneten
// Reserve im Akku. Einstellbar (schedule.smallMarketAutomation.forecastSafetyMarginKwh),
// weil 1,5 kWh für einen 10-kWh-Akku etwas anderes sind als für einen mit 60 kWh.
// Akku-Werte der Anlage gelten für alles (Christin 2026-10-06): Kapazität und
// Entladeleistung stehen unter „Meine Anlage“ (optimizer.batteryCapacityWh,
// optimizer.maxDischargeW, optimizer.inverterMaxPowerW). Die Kleine
// Börsenautomatik hatte eigene Werte, die davon abweichen konnten. Jetzt
// rechnet sie mit den Anlagenwerten; ihre eigenen gelten nur noch, solange die
// Anlagenwerte fehlen (Anlagen, die nie etwas anderes eingerichtet haben).
export function resolvePlantBattery(cfg, curve = null) {
  const opt = cfg?.optimizer || {};
  const capacityWh = Number(opt.batteryCapacityWh);
  const powers = [Math.abs(Number(opt.maxDischargeW)), Math.abs(Number(opt.inverterMaxPowerW))].filter((w) => Number.isFinite(w) && w > 0);
  return {
    capacityKwh: Number.isFinite(capacityWh) && capacityWh > 0 ? Math.round(capacityWh / 10) / 100 : null,
    // Verkauft wird über den Wechselrichter: die kleinere der beiden Grenzen zählt.
    maxDischargeW: powers.length ? Math.min(...powers) : null,
    // Gemessener Wirkungsgrad Akku → Netz: derselbe, mit dem EOS rechnet
    // (Entlade-Wirkungsgrad des Akkus × gemessene Wechselrichter-Kennlinie).
    // null, solange keine freigegebene Kennlinie vorliegt.
    efficiencyPct: measuredDischargeEfficiencyPct(cfg, curve)
  };
}

export function measuredDischargeEfficiencyPct(cfg, curve) {
  const eta = Number(curve?.referenceEta);
  if (!Number.isFinite(eta) || eta <= 0 || eta > 1) return null;
  const roundTrip = Number(cfg?.optimizer?.roundTripEfficiency);
  const battery = Number.isFinite(roundTrip) && roundTrip > 0 && roundTrip <= 1 ? Math.sqrt(roundTrip) : 0.94;
  return Math.round(battery * eta * 1000) / 10;
}

export function withPlantBattery(automationConfig, cfg, curve = null) {
  if (!automationConfig) return automationConfig;
  const plant = resolvePlantBattery(cfg, curve);
  return {
    ...automationConfig,
    ...(plant.capacityKwh != null ? { batteryCapacityKwh: plant.capacityKwh } : {}),
    ...(plant.maxDischargeW != null ? { maxDischargeW: -plant.maxDischargeW } : {}),
    ...(plant.efficiencyPct != null ? { inverterEfficiencyPct: plant.efficiencyPct } : {})
  };
}

/** Springt die Kleine Börsenautomatik gerade für EOS ein? */
export function isEosFallbackActive(cfg, state) {
  return cfg?.optimizer?.enabled === true
    && cfg?.optimizer?.eosFallbackSma !== false
    && state?.optimizer?.eosWaiting === true;
}

export const FORECAST_SAFETY_MARGIN_DEFAULT_KWH = 1.5;
export function resolveForecastSafetyMarginKwh(automationConfig) {
  const raw = automationConfig?.forecastSafetyMarginKwh;
  const value = Number(raw);
  if (raw === null || raw === undefined || raw === '' || !Number.isFinite(value) || value < 0) return FORECAST_SAFETY_MARGIN_DEFAULT_KWH;
  return Math.min(value, 100);
}

export function isSmallMarketAutomationRule(rule) {
  if (!rule || typeof rule !== 'object') return false;
  return rule.source === SMALL_MARKET_AUTOMATION_SOURCE
    || (typeof rule.id === 'string' && rule.id.startsWith(SMA_ID_PREFIX));
}

/**
 * Scale available battery energy upward to reflect reduced per-slot battery drain when PV
 * is simultaneously feeding in. The inverter's total export target (maxDischargeW) remains
 * unchanged; PV covers part of it, so the battery only needs to provide (maxAbs - pvW) per
 * slot. Scaling availableKwh by (maxAbs / batteryDrain) makes the chain truncation logic
 * (which uses powerW = maxDischargeW) yield the correct higher slot count.
 */
function pvAdjustedKwh(kwh, maxDischargeW, pvFeedInW) {
  if (!pvFeedInW || pvFeedInW <= 0 || kwh == null || kwh <= 0 || !maxDischargeW) return kwh;
  const maxAbs = Math.abs(maxDischargeW);
  const batteryDrain = Math.max(1, maxAbs - pvFeedInW);
  if (batteryDrain >= maxAbs) return kwh;
  return Math.round(kwh * (maxAbs / batteryDrain) * 100) / 100;
}

export function buildNeedsRegeneration({ runDate, lastState, priceSlotCount, currentSocPct, previousAutomationRules, batteryCapacityKwh, planIsLocked = false }) {
  const priceDataChanged = priceSlotCount !== (lastState?.lastPriceSlotCount || 0);
  const socChanged = !planIsLocked
    && batteryCapacityKwh > 0
    && currentSocPct != null
    && lastState?.lastSocPct != null
    && Math.abs(currentSocPct - lastState.lastSocPct) >= 5;
  const neverPlannedToday = !lastState?.lastRunDate || lastState.lastRunDate !== runDate;
  const missingRules = !previousAutomationRules.length && lastState?.lastOutcome !== 'no_slots';
  return neverPlannedToday || missingRules || priceDataChanged || socChanged;
}

// --- Factory ---

export function createMarketAutomationBuilder(ctx) {
  const { state, getCfg, pushLog } = ctx;
  // Freigegebene Wechselrichter-Kennlinie (services/inverter-efficiency), wie für EOS.
  const measuredCurve = (cfg) => {
    try { return effectiveInverterCurve(cfg, ctx.inverterCurve?.get?.()) || null; } catch { return null; }
  };

  // --- Private helpers (closure-scoped) ---

  /**
   * Compute discharge slot count from available energy when no custom stages are configured.
   * Falls back to targetSlotCount (manual cap) or a sensible default.
   */
  function computeDefaultDischargeSlots(automationConfig, availableEnergyKwh) {
    const maxDischargeW = automationConfig?.maxDischargeW;
    // Energy-based: compute how many slots the battery can serve at the configured power
    if (availableEnergyKwh != null && availableEnergyKwh > 0 && maxDischargeW) {
      const { totalSlots } = computeEnergyBasedSlotAllocation({
        availableKwh: availableEnergyKwh,
        maxDischargeW
      });
      // If a manual targetSlotCount is set, use it as an upper cap
      const cap = automationConfig?.targetSlotCount;
      return (cap != null && cap > 0) ? Math.min(totalSlots, cap) : totalSlots;
    }
    // Fallback: use manual targetSlotCount (legacy behaviour)
    return automationConfig?.targetSlotCount || 4;
  }

  function buildDefaultAutomationChain(automationConfig = {}, availableEnergyKwh = null) {
    const stages = Array.isArray(automationConfig?.stages) && automationConfig.stages.length
      ? automationConfig.stages
      : [{
        dischargeW: automationConfig?.maxDischargeW,
        dischargeSlots: computeDefaultDischargeSlots(automationConfig, availableEnergyKwh),
        cooldownSlots: 0
      }];
    return buildAutomationRuleChain({
      maxDischargeW: automationConfig?.maxDischargeW,
      engine: automationConfig?.engine || 'greedy',
      stages
    });
  }

  function formatLocalHHMM(date, timeZone) {
    const parts = new Intl.DateTimeFormat('en-GB', {
      timeZone,
      hour: '2-digit',
      minute: '2-digit',
      hourCycle: 'h23'
    }).formatToParts(date);
    const hours = parts.find((part) => part.type === 'hour')?.value || '00';
    const minutes = parts.find((part) => part.type === 'minute')?.value || '00';
    return `${hours}:${minutes}`;
  }

  // Normalize state.forecast.{pv,load}.data rows (shape varies per source —
  // ts vs ts_utc, powerW vs power_w) to a uniform {start, end, powerW, confidence}
  // so sumForecastSlotsKwh / computeForecastReserveSocPct can consume them.
  // Factory-scoped: shared by buildSmallMarketAutomationRules (Stage 1) and the
  // Stage-2 pre-pass (D-01 — both read the SAME normalized forecast rows).
  function normalizeForecastRows(rows, baselineConfidence, slotMin) {
    if (!Array.isArray(rows)) return [];
    const slotMs = slotMin * 60000;
    return rows.map((row) => {
      const startMs = row.ts ? new Date(row.ts).getTime()
                     : row.ts_utc ? new Date(row.ts_utc).getTime()
                     : null;
      if (!Number.isFinite(startMs)) return null;
      return {
        start: new Date(startMs).toISOString(),
        end: new Date(startMs + slotMs).toISOString(),
        powerW: Number(row.powerW ?? row.power_w ?? row.expected_w ?? 0),
        confidence: Number(row.confidence ?? baselineConfidence ?? 0.3)
      };
    }).filter(Boolean);
  }

  // --- Public methods ---

  async function buildSmallMarketAutomationRules(input) {
    const rules = buildRulesSync(input, loadedMilpSolver() ?? undefined);
    return rules === MILP_NEEDS_SOLVER ? buildRulesSync(input, await loadMilpSolver()) : rules;
  }

  // Ohne Warten. milpSolver wie bei pickMilpPlanSync; fehlt ein gebrauchter Löser → MILP_NEEDS_SOLVER.
  function buildRulesSync({
    now = Date.now(),
    automationConfig,
    priceSlots,
    occupiedRules,
    sunTimesCache
  } = {}, milpSolver) {
    const cfg = getCfg();
    automationConfig = withPlantBattery(automationConfig, cfg, measuredCurve(cfg));
    if (!automationConfig?.enabled || !sunTimesCache) return [];

    const timeZoneForFilter = cfg.schedule?.timezone || 'Europe/Berlin';
    const periodBounds = computeNextPeriodBounds({
      now,
      searchWindowStart: automationConfig?.searchWindowStart,
      searchWindowEnd: automationConfig?.searchWindowEnd,
      timeZone: timeZoneForFilter
    });
    const filteredPriceSlots = filterSlotsByTimeWindow({
      slots: priceSlots,
      searchWindowStart: automationConfig?.searchWindowStart,
      searchWindowEnd: automationConfig?.searchWindowEnd,
      timeZone: timeZoneForFilter
    }).filter((slot) => {
      const ts = Number(slot?.ts);
      if (ts < now) return false;
      // Constrain to the next period only (not subsequent periods)
      if (periodBounds) {
        return ts >= periodBounds.startTs && ts < periodBounds.endTs;
      }
      return true;
    });
    const timeZone = cfg.schedule?.timezone || 'Europe/Berlin';
    const dateStr = berlinDateString(new Date(now), cfg.epex.timezone);
    const refDate = new Date(`${dateStr}T12:00:00Z`);
    const utcMs = refDate.getTime();
    const localStr = new Intl.DateTimeFormat('en-GB', {
      timeZone,
      year: 'numeric', month: '2-digit', day: '2-digit',
      hour: '2-digit', minute: '2-digit', second: '2-digit',
      hourCycle: 'h23'
    }).format(refDate);
    const [dPart, tPart] = localStr.split(', ');
    const [dd, mm, yyyy] = dPart.split('/');
    const localRef = new Date(`${yyyy}-${mm}-${dd}T${tPart}Z`);
    const offsetMs = localRef.getTime() - utcMs;
    const offsetSign = offsetMs >= 0 ? '+' : '-';
    const absOffset = Math.abs(offsetMs);
    const offsetH = String(Math.floor(absOffset / 3600000)).padStart(2, '0');
    const offsetM = String(Math.floor((absOffset % 3600000) / 60000)).padStart(2, '0');
    const tzSuffix = `${offsetSign}${offsetH}:${offsetM}`;
    const occupiedWindows = (Array.isArray(occupiedRules) ? occupiedRules : [])
      .filter((rule) => !isSmallMarketAutomationRule(rule) && rule.enabled !== false)
      .map((rule) => ({
        startTs: Date.parse(`${dateStr}T${rule.start || '00:00'}:00${tzSuffix}`),
        endTs: Date.parse(`${dateStr}T${rule.end || '00:00'}:00${tzSuffix}`),
        source: rule?.source || 'manual'
      }))
      .filter((window) => Number.isFinite(window.startTs) && Number.isFinite(window.endTs));

    const freeSlots = filterFreeAutomationSlots({
      slots: filteredPriceSlots,
      occupiedWindows
    });
    // Energy-based slot allocation (if battery capacity is configured)
    const batteryCapacityKwh = automationConfig?.batteryCapacityKwh;
    const currentSocPct = state.victron?.soc;
    let availableEnergyKwh = null;

    // Raw PV reading — adjusted below after sunset time is known
    const rawPvW = Math.max(0, Number(state.victron?.pvTotalW ?? state.victron?.pvPowerW ?? 0));

    // Forecast-aware reserve (toggle: schedule.smallMarketAutomation.forecastAware).
    // When enabled, replaces the static automationMinSocPct with a dynamic value derived
    // from PV + load forecast for the next 24h. Forecast can only RELAX the configured
    // floor (it acts as a CEILING on conservatism). Also surfaces a hoarding-gate that
    // suppresses discharge entirely when the 24h energy balance is negative.
    // state.forecast.{pv,load}.data are the raw forecast subsystems' rows. Shape varies
    // per source (ts vs ts_utc, powerW vs power_w). normalizeForecastRows (factory-scoped)
    // maps them to {start, end, powerW, confidence} so sumForecastSlotsKwh can consume
    // either uniformly.
    const forecastReserve = automationConfig?.forecastAware
      ? computeForecastReserveSocPct({
          pvSlots: normalizeForecastRows(state.forecast?.pv?.data, state.forecast?.pv?.confidence, 15),
          loadSlots: normalizeForecastRows(state.forecast?.load?.data, state.forecast?.load?.confidence, 60),
          nowTs: now,
          horizonHours: 24,
          currentSocPct,
          batteryCapacityKwh,
          configuredMinSocPct: automationConfig?.minSocPct,
          globalMinSocPct: state.victron?.minSocPct ?? VICTRON_MIN_SOC_FALLBACK_PCT,
          safetyMarginKwh: resolveForecastSafetyMarginKwh(automationConfig),
          // Ensemble forecast confidences on prod sit at 0.25-0.30 (PV baseline, load baseline).
          // 0.25 is the lowest meaningful threshold that lets the forecast actually drive the
          // reserve; tighter values silently fall back to the configured static floor.
          confidenceThreshold: 0.25
        })
      : null;
    const baseMinSocPct = forecastReserve?.effectiveMinSocPct ?? automationConfig?.minSocPct ?? 30;

    // Hoarding-Gate: forecast says 24h energy budget is negative — preserve all stored
    // energy for self-consumption rather than selling it cheap and re-importing at retail.
    if (forecastReserve?.hoardingActive) {
      const skip = [];
      skip._planMeta = {
        availableEnergyKwh: 0,
        effectiveMinSocPct: baseMinSocPct,
        pvFeedInW: 0,
        sunriseTs: null,
        sunsetTs: null,
        forecastReserve
      };
      return skip;
    }

    // Dynamic SOC floor: sunrise/sunset-aware energy budgeting.
    // Each slot gets a time-dependent energy budget — morning slots near sunrise
    // can access more battery energy because the SOC floor is lower then.
    // perSlotBudgets: array of { ts, budgetKwh } sorted chronologically.
    let perSlotBudgets = null;
    let sunsetMsForPlanning = null;
    let sunriseMsForPlanning = null;

    if (sunTimesCache?.cache && freeSlots.length) {
      // Determine the active overnight window based on now (not latestSlotTs).
      // Using latestSlotTs caused the wrong window for same-day search windows: today's
      // sunrise (already past) was used, making every slot return globalMin.
      // Correct logic: before today's sunrise → last-night window; otherwise → tonight window.
      const nowDateStr = berlinDateString(new Date(now), cfg.epex.timezone);
      const prevDateStr = berlinDateString(new Date(now - 86400000), cfg.epex.timezone);
      const nextDateStr = berlinDateString(new Date(now + 86400000), cfg.epex.timezone);

      const todaySunTimes = readSunTimesForDate({ cache: sunTimesCache.cache, dateKey: nowDateStr });
      const prevDaySunTimes = readSunTimesForDate({ cache: sunTimesCache.cache, dateKey: prevDateStr });
      const nextDaySunTimes = readSunTimesForDate({ cache: sunTimesCache.cache, dateKey: nextDateStr });

      const todaySunriseMs = todaySunTimes?.sunriseTs ? new Date(todaySunTimes.sunriseTs).getTime() : null;
      const todaySunsetMs = todaySunTimes?.sunsetTs ? new Date(todaySunTimes.sunsetTs).getTime() : null;
      const prevSunsetMs = prevDaySunTimes?.sunsetTs ? new Date(prevDaySunTimes.sunsetTs).getTime() : null;
      const tomorrowSunriseMs = nextDaySunTimes?.sunriseTs ? new Date(nextDaySunTimes.sunriseTs).getTime() : null;

      // Also treat as pre-sunrise if we're still in the morning tail of last night's
      // discharge window (periodBounds ends within 3h after today's sunrise).
      // Without this, slots at e.g. 07:15–08:45 would switch to tonight's window and
      // receive automationMinSocPct instead of the lower globalMinSocPct, shrinking
      // the energy budget right when the battery should still be available.
      const inMorningTail = periodBounds?.endTs != null
        && todaySunriseMs != null
        && periodBounds.endTs <= todaySunriseMs + 3 * 3600000;

      if (todaySunriseMs != null && (now < todaySunriseMs || inMorningTail)) {
        // Pre-sunrise or still in the morning tail of last night's discharge window
        sunriseMsForPlanning = todaySunriseMs;
        sunsetMsForPlanning = prevSunsetMs ?? (todaySunriseMs - 12 * 3600000);
      } else if (todaySunsetMs != null && tomorrowSunriseMs != null) {
        // Daytime or after tonight's sunset: use tonight→tomorrow window
        sunsetMsForPlanning = todaySunsetMs;
        sunriseMsForPlanning = tomorrowSunriseMs;
      }

      if (batteryCapacityKwh > 0 && currentSocPct != null
          && sunsetMsForPlanning != null && sunriseMsForPlanning != null) {
        perSlotBudgets = freeSlots
          .map(s => Number(s?.ts) || 0)
          .sort((a, b) => a - b)
          .map(ts => {
            const dynamicMin = computeDynamicAutomationMinSocPct({
              automationMinSocPct: baseMinSocPct,
              globalMinSocPct: state.victron?.minSocPct ?? VICTRON_MIN_SOC_FALLBACK_PCT,
              sunsetTs: sunsetMsForPlanning,
              sunriseTs: sunriseMsForPlanning,
              nowTs: ts
            });
            return {
              ts,
              budgetKwh: computeAvailableEnergyKwh({
                batteryCapacityKwh,
                currentSocPct,
                minSocPct: dynamicMin,
                inverterEfficiencyPct: automationConfig?.inverterEfficiencyPct
              })
            };
          });
      }
    }

    // Overall energy budget: use the most generous (latest/sunrise) budget
    let effectiveMinSocPct = baseMinSocPct;
    if (batteryCapacityKwh > 0 && currentSocPct != null) {
      if (perSlotBudgets?.length) {
        availableEnergyKwh = perSlotBudgets[perSlotBudgets.length - 1].budgetKwh;
        // Compute the effective dynamic min SOC for the last (most generous) slot
        const lastSlotTs = Math.max(...perSlotBudgets.map(b => b.ts));
        effectiveMinSocPct = Math.round(computeDynamicAutomationMinSocPct({
          automationMinSocPct: baseMinSocPct,
          globalMinSocPct: state.victron?.minSocPct ?? VICTRON_MIN_SOC_FALLBACK_PCT,
          sunsetTs: sunsetMsForPlanning,
          sunriseTs: sunriseMsForPlanning,
          nowTs: lastSlotTs
        }) * 10) / 10;
      } else {
        availableEnergyKwh = computeAvailableEnergyKwh({
          batteryCapacityKwh,
          currentSocPct,
          minSocPct: baseMinSocPct,
          inverterEfficiencyPct: automationConfig?.inverterEfficiencyPct
        });
      }
    }

    // Hard energy gate: if battery capacity is known and no energy available, skip planning
    if (availableEnergyKwh != null && availableEnergyKwh <= 0) return [];

    // PV feed-in for planning: only count PV if we're well before sunset.
    // After sunset (or within 1h), PV=0 — prevents inflating evening slot budgets
    // with daytime PV that won't exist when the slots actually execute.
    const pvFeedInW = (sunsetMsForPlanning && now < sunsetMsForPlanning - 3600000) ? rawPvW : 0;

    // PV-adjusted energy for chain planning: if PV is feeding in, the battery drain per slot
    // is (maxDischargeW - pvFeedInW), so the same battery energy supports more discharge slots.
    // We scale up availableKwh proportionally so the truncation logic (which uses powerW =
    // maxDischargeW) yields the correct higher slot count. The rule values themselves remain
    // at maxDischargeW (the inverter handles the PV/battery split at runtime).
    const availableForPlanning = pvAdjustedKwh(availableEnergyKwh, automationConfig?.maxDischargeW, pvFeedInW);

    // Generate multiple chain variants (1-stage, 2-stage, ... N-stage prefixes),
    // each energy-truncated to the available battery budget.
    const chainVariants = buildChainVariants({
      maxDischargeW: automationConfig?.maxDischargeW,
      stages: Array.isArray(automationConfig?.stages) && automationConfig.stages.length
        ? automationConfig.stages
        : [{ dischargeW: automationConfig?.maxDischargeW, dischargeSlots: computeDefaultDischargeSlots(automationConfig, availableForPlanning), cooldownSlots: 0 }],
      availableKwh: availableForPlanning,
      slotDurationH: SLOT_DURATION_HOURS
    });

    // Fall back to legacy single-chain if no stages are configured.
    // IMPORTANT: Do NOT use the fallback when energy budget is known — the budget
    // already truncated all variants to empty, meaning the battery does not have
    // enough energy for even a single slot at the configured power.  Bypassing the
    // budget here would create many rules the battery cannot actually serve.
    if (!chainVariants.length && !(availableEnergyKwh != null && availableEnergyKwh > 0)) {
      const fallback = buildDefaultAutomationChain(automationConfig, availableEnergyKwh);
      if (fallback.length) chainVariants.push(fallback);
    }

    // --- Engine selection: greedy (legacy) vs MILP (optimal) ---
    const engine = automationConfig?.engine || 'greedy';
    let plan;

    if (engine === 'milp') {
      // MILP: mathematisch optimale Block-Platzierung via HiGHS
      // When no custom stages are configured, use single-slot stages so the MILP
      // can place each slot independently at the most profitable time (non-contiguous).
      const hasCustomStages = Array.isArray(automationConfig?.stages) && automationConfig.stages.length > 0;
      const milpStages = hasCustomStages
        ? automationConfig.stages
        : [{ dischargeW: automationConfig?.maxDischargeW, dischargeSlots: 1, cooldownSlots: 0 }];
      try {
        plan = pickMilpPlanSync({
          slots: freeSlots,
          stages: milpStages,
          maxDischargeW: automationConfig?.maxDischargeW,
          availableKwh: availableEnergyKwh, // actual battery energy, not PV-adjusted (PV scaling only applies to greedy chain truncation)
          perSlotBudgets: perSlotBudgets || null,
          slotDurationMs: SLOT_DURATION_MS,
          slotDurationH: SLOT_DURATION_HOURS
        }, milpSolver);
        if (plan === MILP_NEEDS_SOLVER) return plan;
        if (plan.totalRevenueCt <= 0 || !plan.selectedSlotTimestamps.length) {
          plan = null; // Fallback to greedy
        }
      } catch (e) {
        pushLog('milp_error', { error: e.message });
        plan = null;
      }
    }

    if (!plan) {
      // Greedy: Legacy-Algorithmus (auch als Fallback wenn MILP fehlschlaegt)
      const singleBlockPlan = pickBestAutomationPlan({
        slots: freeSlots,
        chainOptions: chainVariants,
        slotDurationMs: SLOT_DURATION_MS
      });

      const multiBlockPlan = pickMultiBlockPlan({
        slots: freeSlots,
        stages: Array.isArray(automationConfig?.stages) ? automationConfig.stages : [],
        maxDischargeW: automationConfig?.maxDischargeW,
        availableKwh: availableForPlanning,
        slotDurationMs: SLOT_DURATION_MS,
        slotDurationH: SLOT_DURATION_HOURS
      });

      plan = (multiBlockPlan.totalRevenueCt > singleBlockPlan.totalRevenueCt)
        ? multiBlockPlan
        : singleBlockPlan;
      plan.engine = 'greedy';
    }

    // --- Partial remainder slot ---
    // After the main plan uses N full slots, place any leftover energy at the most
    // profitable free slot that comes AFTER the last planned slot ends.
    // E.g. plan uses 18 kWh of 22 kWh available → 4 kWh left → best slot at -16000 W.
    {
      const maxAbsW = Math.abs(automationConfig?.maxDischargeW ?? 0);
      if (maxAbsW > 0 && availableEnergyKwh != null && availableEnergyKwh > 0
          && plan.selectedSlotTimestamps.length > 0) {
        const planExpanded = expandChainSlots(plan.chain);
        const planEnergyKwh = plan.selectedSlotTimestamps.reduce((sum, _ts, idx) => {
          const pw = Math.abs(toFiniteNumber(planExpanded[idx]?.powerW, maxAbsW));
          return sum + (pw / 1000) * SLOT_DURATION_HOURS;
        }, 0);
        const remainingKwh = Math.max(0, availableEnergyKwh - planEnergyKwh);
        const partialW = remainingKwh > 0 ? Math.round((remainingKwh / SLOT_DURATION_HOURS) * 1000) : 0;

        if (partialW >= 500) {
          const lastSlotTs = Math.max(...plan.selectedSlotTimestamps.map(Number));
          const selectedSet = new Set(plan.selectedSlotTimestamps.map(Number));
          let bestSlot = null;
          let bestCtKwh = -Infinity;
          for (const s of freeSlots) {
            const ts = Number(s?.ts);
            if (selectedSet.has(ts) || ts <= lastSlotTs) continue;
            const ctKwh = Number(s?.ct_kwh ?? -Infinity);
            if (ctKwh > bestCtKwh) { bestCtKwh = ctKwh; bestSlot = s; }
          }
          // Only add if profitable (positive revenue at partial power)
          if (bestSlot != null && (partialW / 1000) * SLOT_DURATION_HOURS * bestCtKwh > 0) {
            plan = {
              ...plan,
              selectedSlotTimestamps: [...plan.selectedSlotTimestamps, Number(bestSlot.ts)],
              chain: [...plan.chain, { powerW: -partialW, slots: 1 }]
            };
          }
        }
      }
    }

    const expandedBestChain = expandChainSlots(plan.chain);

    const rules = (plan.selectedSlotTimestamps || []).map((slotTs, index) => {
      const slot = freeSlots.find((entry) => Number(entry?.ts) === Number(slotTs));
      if (!slot) return null;
      const start = new Date(slot.ts);
      const end = new Date(slot.ts + SLOT_DURATION_MS);
      // Per-slot SOC safety floor: schedule-runtime.js:57-59 stops execution when SOC < stopSocPct.
      // Anchored on the static automationConfig.minSocPct (NOT the forecast-relaxed baseMinSocPct) so
      // an optimistic forecast cannot lower the per-slot stop floor and drain the battery overnight.
      const slotFloorSocPct = (sunsetMsForPlanning != null && sunriseMsForPlanning != null)
        ? Math.round(computeDynamicAutomationMinSocPct({
            automationMinSocPct: automationConfig?.minSocPct ?? 30,
            globalMinSocPct: state.victron?.minSocPct ?? VICTRON_MIN_SOC_FALLBACK_PCT,
            sunsetTs: sunsetMsForPlanning,
            sunriseTs: sunriseMsForPlanning,
            nowTs: slot.ts
          }) * 10) / 10
        : null;
      return {
        id: `sma-${slotTs}-${index + 1}`,
        enabled: true,
        target: 'gridSetpointW',
        start: formatLocalHHMM(start, timeZone),
        end: formatLocalHHMM(end, timeZone),
        value: Number(expandedBestChain[index]?.powerW ?? automationConfig?.maxDischargeW ?? -40),
        activeDate: berlinDateString(new Date(now), cfg.epex.timezone),
        slotTs: slot.ts,
        slotEndTs: slot.ts + SLOT_DURATION_MS,
        source: SMALL_MARKET_AUTOMATION_SOURCE,
        autoManaged: true,
        displayTone: SMALL_MARKET_AUTOMATION_DISPLAY_TONE,
        stopSocPct: slotFloorSocPct ?? undefined
      };
    }).filter(Boolean);

    // ── Post-plan recomputation of the displayed/enforced SOC floor ──
    // The pre-plan `effectiveMinSocPct` was based on the LATEST slot in the
    // entire search window (which often sits past sunrise → falls all the way
    // to globalMin = 5%). When the actual plan only uses evening slots, that
    // display value lies and — if the greedy fallback path was taken — the
    // global `availableEnergyKwh` cap was also wrong-sized for those slots.
    // Recompute both based on the last *selected* slot, and trim trailing
    // low-revenue slots if the plan exceeds the actual budget at that ts.
    if (rules.length && batteryCapacityKwh > 0 && currentSocPct != null
        && sunsetMsForPlanning != null && sunriseMsForPlanning != null) {
      const lastSelectedTs = Math.max(...rules.map((r) => Number(r.slotTs) || 0));
      const dynMin = computeDynamicAutomationMinSocPct({
        automationMinSocPct: baseMinSocPct,
        globalMinSocPct: state.victron?.minSocPct ?? VICTRON_MIN_SOC_FALLBACK_PCT,
        sunsetTs: sunsetMsForPlanning,
        sunriseTs: sunriseMsForPlanning,
        nowTs: lastSelectedTs
      });
      effectiveMinSocPct = Math.round(dynMin * 10) / 10;
      const budgetAtLastSlot = computeAvailableEnergyKwh({
        batteryCapacityKwh,
        currentSocPct,
        minSocPct: dynMin,
        inverterEfficiencyPct: automationConfig?.inverterEfficiencyPct
      });
      availableEnergyKwh = budgetAtLastSlot;

      // Safety: if the planner over-allocated (e.g. greedy fallback ran
      // against a too-large `availableEnergyKwh`), trim trailing low-revenue
      // slots so cumulative energy at lastSelectedTs ≤ budgetAtLastSlot.
      const slotEnergyKwh = (Math.abs(automationConfig?.maxDischargeW ?? 0) / 1000) * SLOT_DURATION_HOURS;
      let totalEnergyKwh = rules.reduce((sum, r) => {
        const w = Math.abs(Number(r.value) || 0);
        return sum + (w / 1000) * SLOT_DURATION_HOURS;
      }, 0);
      if (totalEnergyKwh > budgetAtLastSlot + 0.001 && slotEnergyKwh > 0) {
        // Drop slots with the lowest price (least lost revenue) first.
        const priceFor = (r) => {
          const slot = (state.epex?.data || []).find((s) => Number(s?.ts) === Number(r.slotTs));
          return Number(slot?.ct_kwh ?? 0);
        };
        const sortedByPriceAsc = [...rules].sort((a, b) => priceFor(a) - priceFor(b));
        const drop = new Set();
        for (const r of sortedByPriceAsc) {
          if (totalEnergyKwh <= budgetAtLastSlot + 0.001) break;
          drop.add(r.id);
          const w = Math.abs(Number(r.value) || 0);
          totalEnergyKwh -= (w / 1000) * SLOT_DURATION_HOURS;
        }
        const before = rules.length;
        for (let i = rules.length - 1; i >= 0; i--) if (drop.has(rules[i].id)) rules.splice(i, 1);
        pushLog?.('sma_plan_trimmed_to_budget', {
          droppedCount: before - rules.length,
          budgetKwh: Math.round(budgetAtLastSlot * 100) / 100,
          finalEnergyKwh: Math.round(totalEnergyKwh * 100) / 100,
          effectiveMinSocPct
        });
      }
    }

    // Attach planning metadata for the plan summary
    rules._planMeta = {
      availableEnergyKwh,
      effectiveMinSocPct,
      pvFeedInW,
      sunriseTs: sunriseMsForPlanning,
      sunsetTs: sunsetMsForPlanning,
      forecastReserve
    };
    return rules;
  }

  // Ein Not-Halt hat einen Aufruf mit force verworfen: nachholen, sobald er vorbei ist.
  let pendingForce = false;

  /**
   * Regelverlust (29.11.2026): Zwischen dem Lesen der Regelliste und dem Speichern darf nichts warten, sonst schreibt
   * ein altes Ergebnis neuere Pläne und Regeln von Hand zurück. Gewartet wird nur auf das Laden des MILP-Lösers,
   * bevor sich etwas ändert. Danach beginnt replanNow von vorn, mit aktuellem Stand und aktueller Uhrzeit.
   */
  async function regenerateSmallMarketAutomationRules({ now = Date.now(), force = false } = {}) {
    if (pendingForce && state.ctrl?.discretionaryWritesPaused !== true) {
      pendingForce = false;
      force = true;
    }
    if (replanNow({ now, force }, loadedMilpSolver() ?? undefined) !== MILP_NEEDS_SOLVER) return;

    const fenceBefore = modbusWriteFenceGeneration(); // steigt bei jedem Beginn eines Not-Halts
    // Unterschied der Wanduhr, nicht monoton: Stellt sich die Uhr in der Wartezeit, zählt die neue Zeit.
    const clockBefore = Date.now();
    const solver = await loadMilpSolver();
    // Not-Halt hat in der Wartezeit begonnen (auch wenn er schon vorbei ist): Dieser Aufruf setzt keine Regeln mehr.
    if (modbusWriteFenceGeneration() !== fenceBefore) {
      pendingForce ||= force;
      return;
    }
    replanNow({ now: now + (Date.now() - clockBefore), force }, solver);
  }

  // Sperre prüfen, rechnen, eigene Regeln tauschen und speichern, alles ohne Warten (kein await, kein Promise).
  // Fehlt der Löser noch (milpSolver undefined), endet es vor jeder Änderung mit MILP_NEEDS_SOLVER.
  function replanNow({ now, force }, milpSolver) {
    const cfg = getCfg();
    let automationConfig = withPlantBattery(cfg.schedule?.smallMarketAutomation, cfg, measuredCurve(cfg));
    // Rückfallebene (Christin 2026-10-06): Betriebsart EOS, aber kein gültiger
    // EOS-Plan (weder frisch noch gemerkt) → die Kleine Börsenautomatik plant
    // ersatzweise mit ihren Einstellungen (Suchfenster, Reserve), bis EOS wieder
    // liefert. Besser als gar kein Plan, und anders als die alte Schwellenregel
    // lässt sie die Nachtreserve stehen.
    const eosFallback = isEosFallbackActive(cfg, state);
    if (eosFallback && automationConfig && !automationConfig.enabled) automationConfig = { ...automationConfig, enabled: true };
    const runDate = berlinDateString(new Date(now), cfg.epex.timezone);
    const manualRules = state.schedule.rules.filter((rule) => !isSmallMarketAutomationRule(rule));
    const previousAutomationRules = state.schedule.rules.filter((rule) => isSmallMarketAutomationRule(rule));
    const batteryCapacityKwh = automationConfig?.batteryCapacityKwh;
    const currentSocPct = state.victron?.soc;
    const availableEnergyKwh = (batteryCapacityKwh > 0 && currentSocPct != null)
      ? computeAvailableEnergyKwh({
        batteryCapacityKwh,
        currentSocPct,
        minSocPct: automationConfig?.minSocPct,
        inverterEfficiencyPct: automationConfig?.inverterEfficiencyPct
      })
      : null;

    if (!automationConfig?.enabled) {
      state.schedule.smallMarketAutomation = {
        lastRunDate: runDate,
        lastOutcome: 'disabled',
        generatedRuleCount: 0,
        availableEnergyKwh,
        lastSocPct: currentSocPct
      };
      if (previousAutomationRules.length) {
        state.schedule.rules = manualRules;
        ctx.persistConfig();
      }
      return;
    }

    const lastState = state.schedule.smallMarketAutomation;
    const priceSlotCount = Array.isArray(state.epex?.data) ? state.epex.data.length : 0;
    const priceDataChanged = priceSlotCount !== (lastState?.lastPriceSlotCount || 0);

    // --- Plan lock: never re-plan while a slot is actively executing ---
    // Once a plan is committed, it must run to completion. Re-planning during
    // discharge causes the optimizer to see reduced SoC, compute fewer slots,
    // and abort the running feed-in mid-slot.
    const planIsExecuting = previousAutomationRules.some((rule) => {
      const slotTs = Number(rule?.slotTs);
      const slotEndTs = Number(rule?.slotEndTs);
      if (!Number.isFinite(slotTs) || !Number.isFinite(slotEndTs)) return false;
      return now >= slotTs && now < slotEndTs;
    });

    // Also lock the plan if we're between scheduled slots (gap < 30 min)
    // to prevent re-planning during cooldown phases between discharge bursts.
    // force=true skips the gap lock (manual replan) but still respects active execution.
    const planHasFutureSlots = previousAutomationRules.some((rule) => {
      const slotTs = Number(rule?.slotTs);
      return Number.isFinite(slotTs) && slotTs > now;
    });
    const planIsLocked = planIsExecuting || (!force && planHasFutureSlots && previousAutomationRules.some((rule) => {
      const slotEndTs = Number(rule?.slotEndTs);
      return Number.isFinite(slotEndTs) && now >= slotEndTs && (now - slotEndTs) < 30 * 60 * 1000;
    }));

    const needsRegeneration = force || buildNeedsRegeneration({
      runDate,
      lastState,
      priceSlotCount,
      currentSocPct,
      previousAutomationRules,
      batteryCapacityKwh: automationConfig?.batteryCapacityKwh,
      planIsLocked
    });

    // Even if regeneration is needed, skip it while a plan is actively running
    if (planIsLocked && needsRegeneration && !priceDataChanged) {
      // Plan is locked — defer the discharge-slot regeneration until the current
      // execution completes.
      return;
    }

    if (!needsRegeneration) {
      return;
    }

    const sunTimesCache = ctx.getSunTimesCacheForPlanning({ now });

    // --- Planning phase: compute plan first, then apply ---
    const planInput = {
      now,
      automationConfig,
      priceSlots: state.epex?.data,
      occupiedRules: manualRules,
      sunTimesCache
    };

    if (!sunTimesCache) {
      state.schedule.smallMarketAutomation = {
        lastRunDate: runDate,
        lastOutcome: 'missing_sun_times_cache',
        generatedRuleCount: 0,
        lastPriceSlotCount: priceSlotCount,
        availableEnergyKwh,
        lastSocPct: currentSocPct,
        plan: null
      };
      // Remove stale automation rules when planning fails
      if (previousAutomationRules.length) {
        state.schedule.rules = manualRules;
        ctx.persistConfig();
      }
      return;
    }

    const generatedRules = buildRulesSync(planInput, milpSolver);
    if (generatedRules === MILP_NEEDS_SOLVER) return MILP_NEEDS_SOLVER;
    const planMeta = generatedRules._planMeta || {};
    delete generatedRules._planMeta;
    const effectiveAvailableEnergyKwh = planMeta.availableEnergyKwh ?? availableEnergyKwh;

    // Build transparent plan summary for the UI
    const selectedSlotTimestamps = generatedRules
      .map((r) => {
        const match = r?.id?.match(/^sma-(\d+)-/);
        return match ? Number(match[1]) : null;
      })
      .filter((ts) => ts != null);

    const planSummary = {
      computedAt: new Date(now).toISOString(),
      slotsConsidered: Array.isArray(state.epex?.data) ? state.epex.data.length : 0,
      futureSlots: generatedRules.length > 0 ? selectedSlotTimestamps.length : 0,
      selectedSlots: selectedSlotTimestamps.map((ts, index) => ({
        ts,
        // GH #20: Zeitzone explizit wie im Schedule-Pfad (formatLocalHHMM, Zeile
        // 576/577). Ohne timeZone nahm toLocaleTimeString die Prozess-Zeitzone
        // (im Container meist UTC) → die Plan-Zusammenfassung oben zeigte UTC,
        // die Schedule-Tabelle unten korrekt Europe/Berlin. Jetzt beide lokal.
        time: formatLocalHHMM(new Date(ts), cfg.schedule?.timezone || 'Europe/Berlin'),
        priceCtKwh: state.epex?.data?.find((s) => Number(s.ts) === ts)?.ct_kwh ?? null,
        powerW: generatedRules[index]?.value ?? null
      })),
      availableEnergyKwh: effectiveAvailableEnergyKwh,
      currentSocPct,
      minSocPct: automationConfig?.minSocPct,
      effectiveMinSocPct: planMeta.effectiveMinSocPct ?? automationConfig?.minSocPct ?? 30,
      dynamicSocFloor: (planMeta.effectiveMinSocPct ?? automationConfig?.minSocPct ?? 30) !== (automationConfig?.minSocPct ?? 30),
      pvFeedInW: planMeta.pvFeedInW ?? 0,
      sunriseTs: planMeta.sunriseTs ? new Date(planMeta.sunriseTs).toISOString() : null,
      sunsetTs: planMeta.sunsetTs ? new Date(planMeta.sunsetTs).toISOString() : null,
      maxDischargeW: automationConfig?.maxDischargeW,
      forecastAware: !!automationConfig?.forecastAware,
      forecastReserve: planMeta.forecastReserve ?? null,
      estimatedRevenueCt: generatedRules.reduce((sum, r) => {
        const slot = state.epex?.data?.find((s) => {
          const match = r?.id?.match(/^sma-(\d+)-/);
          return match && Number(s.ts) === Number(match[1]);
        });
        if (!slot) return sum;
        return sum + (Math.abs(Number(r.value)) / 1000) * SLOT_DURATION_HOURS * Number(slot.ct_kwh || 0) / 100;
      }, 0)
    };

    // Apply rules — the manual rules ahead of the SMA discharge rules.
    state.schedule.rules = [...manualRules, ...generatedRules];
    state.schedule.smallMarketAutomation = {
      lastRunDate: runDate,
      lastOutcome: generatedRules.length ? 'generated' : 'no_slots',
      fallbackForEos: eosFallback,
      generatedRuleCount: generatedRules.length,
      lastPriceSlotCount: priceSlotCount,
      availableEnergyKwh: effectiveAvailableEnergyKwh,
      lastSocPct: currentSocPct,
      selectedSlotTimestamps,
      plan: planSummary
    };
    ctx.persistConfig();

    // Only log when the plan actually changed (different slots or slot count)
    const prevSlots = lastState?.selectedSlotTimestamps || [];
    const planChanged = selectedSlotTimestamps.length !== prevSlots.length
      || selectedSlotTimestamps.some((ts, i) => ts !== prevSlots[i]);
    if (planChanged) {
      pushLog('sma_plan_applied', {
        slots: planSummary.futureSlots,
        energyKwh: availableEnergyKwh,
        // Review 2026-06-10 (P2-8): despite its name, estimatedRevenueCt holds
        // EUR (kW × h × ct/kWh ÷ 100 — see the reduce above). The old ÷100 here
        // logged the value 100× too small. Round to cents, keep EUR.
        estimatedRevenueEur: Math.round(planSummary.estimatedRevenueCt * 100) / 100
      });
    }
  }

  return { buildSmallMarketAutomationRules, regenerateSmallMarketAutomationRules };
}
