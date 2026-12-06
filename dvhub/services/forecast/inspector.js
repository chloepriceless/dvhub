// services/forecast/inspector.js — Read-only Inspector data shaping for /api/forecast/inspector/*.
//
// Phase 19 Plan 19-01: B6 (Optimizer-Cold) is fully implemented. B1–B5 are
// stubs returning {ok:false, error:'not_implemented'} envelopes — Plans
// 19-02..19-06 replace each method body in turn.
//
// Factory pattern matches services/forecast/index.js + services/family/index.js:
// the constructor accepts ctx + deps and returns an object of async methods +
// 2 pure helpers (consumed by 19-06; declared here so 19-06 doesn't need to
// add new exports).
//
// Phase 18 lesson: never destructure DI fields at factory-creation time —
// ctx.* fields may be wired AFTER the factory runs (e.g. ctx.telemetryStore
// is set inside the telemetryReady IIFE). Always read ctx.* lazily at call
// time. For deps passed directly to createInspector(ctx, deps), capturing
// is fine when the caller has already wired the dep — the inspector is
// composed AFTER its deps are stable.

// T-RESERVE-VISIBILITY (2026-07-20): die Übernacht-Reserve-Gates des EOS-Forks
// (systemd-Env der eos.service) read-only im Inspector-Envelope mitliefern,
// damit die Einstellungen zeigen, WAS aktiv ist (price-aware, Marge, Puffer,
// Wasserfall). Statischer Import ok — reines fs-Lesen, keine DI nötig.
import { readEosReserveStatus } from '../optimizer/eos-reserve-status.js';
import { isOhmState, ohmNotice } from '../optimizer/eos-ohmrakel.js';
import { PV_PROVIDERS, PV_PROVIDER_LABELS, planPvProviders } from './pv-provider-setup.js';

/**
 * Christin 19.11.2026: Stand je PV-Prognosedienst für die Anzeige. Ensemble-Mitglied ist nur, wer im
 * aktuellen Lauf ein Gewicht hat (ensembleWeights) — nicht jedes Modell mit Zeilen im Fenster (alte
 * Zeilen früherer Einrichtungen, 'combined').
 *
 * status:
 *   member           im Ensemble (weight = Anteil)
 *   leaving          noch im Ensemble des letzten Laufs, aber nicht mehr eingerichtet → fällt beim
 *                    nächsten Lauf heraus (spätestens nach 15 min, pv-forecast.js refreshPvnodeOnly)
 *   single           einzige Quelle, kein Ensemble (z. B. „Nur Solcast“ oder nur ein Dienst liefert)
 *   not_configured   eigene Einstellungen fehlen (hint sagt welche)
 *   not_applicable   eingerichtet, für diese Anlage nicht verwendbar (Forecast.Solar bei Mehrflächen)
 *   excluded_by_mode eingerichtet, aber die gewählte PV-Prognose-Quelle nimmt ihn nicht
 *   no_data          eingerichtet und abgerufen, liefert gerade keine Daten
 *   waiting          eingerichtet, hat Daten, war im letzten Lauf aber nicht dabei
 */
export function pvProviderStatus({ plan, ensembleWeights, providers, activeModel }) {
  const weights = ensembleWeights && typeof ensembleWeights === 'object' ? ensembleWeights : null;
  const members = weights
    ? Object.keys(weights).filter((k) => k !== 'combined' && Number.isFinite(Number(weights[k])) && Number(weights[k]) > 0)
    : [];
  const out = {};
  for (const k of PV_PROVIDERS) {
    const p = plan?.providers?.[k] || null;
    const inEnsemble = members.includes(k);
    const hasRows = Array.isArray(providers?.[k]) && providers[k].length > 0;
    const eligible = p ? p.eligible === true : null;
    let status;
    let reason = p ? p.reason : null;
    let hint = p ? p.hint : null;
    if (inEnsemble && eligible !== false) {
      status = 'member'; reason = null; hint = null;
    } else if (inEnsemble) {
      status = 'leaving';
      hint = 'noch im Ensemble des letzten Laufs, fällt beim nächsten Lauf heraus' + (hint ? ' — ' + hint : '');
    } else if (p && !p.configured) {
      status = 'not_configured';
    } else if (p && !p.eligible) {
      status = 'not_applicable';
    } else if (p && !p.selected) {
      status = 'excluded_by_mode';
    } else if (!weights && activeModel === k && hasRows) {
      status = 'single'; reason = null; hint = 'einzige Quelle — kein Ensemble';
    } else if (!hasRows) {
      status = 'no_data'; reason = 'no_data'; hint = 'liefert gerade keine Daten';
    } else {
      status = 'waiting'; reason = 'not_in_last_run'; hint = 'war im letzten Prognose-Lauf nicht dabei';
    }
    out[k] = {
      label: PV_PROVIDER_LABELS[k] || k,
      status,
      inEnsemble,
      weight: inEnsemble ? Number(weights[k]) : null,
      configured: p ? p.configured : null,
      eligible,
      selected: p ? p.selected : null,
      hasRows,
      reason,
      hint,
    };
  }
  return { members, status: out };
}

export function createInspector(ctx, deps = {}) {
  const pushLog = ctx && typeof ctx.pushLog === 'function' ? ctx.pushLog : () => {};
  const state = ctx && ctx.state ? ctx.state : null;
  const getCfg = ctx && typeof ctx.getCfg === 'function' ? ctx.getCfg : () => ({});
  const { store, eosAdapter, eosMonitor, forecastService } = deps;

  // telemetryStore is read lazily — supports both deps.telemetryStore (passed
  // at factory time) AND ctx.telemetryStore (set later in server bootstrap).
  function getTelemetryStore() {
    if (deps.telemetryStore) return deps.telemetryStore;
    if (ctx && ctx.telemetryStore) return ctx.telemetryStore;
    return null;
  }

  pushLog('inspector_init', { hasStore: !!store, hasTelemetry: !!getTelemetryStore() });

  // ───────────── B1 — PV Providers (Plan 19-02) ─────────────
  //
  // Pivots store.getLatestPvForecast({start,end}) rows by `model` column.
  // CRITICAL Pitfall-1 guard: this method MUST NOT call vrmForecast.readPvForecast()
  // — that path triggers a write-amplification re-fetch (Phase 18-01i). We read
  // exclusively from the store, which queries pv_forecasts read-only.
  //
  // Returns envelope:
  //   {
  //     window: { from, to },
  //     providers: { solcast: [{ts_utc, power_w, confidence}], ..., combined: [...] },
  //     ensembleWeights: state.forecast?.pv?.ensembleWeights ?? null,
  //     ensembleActive: !!state.forecast?.pv?.ensembleWeights,
  //     oldestFetchedAt: { solcast: ISO|null, ... } (latest fetched_at per model),
  //     meta: { rowCount, modelCount }
  //   }
  //
  // ensembleActive reflects the PIPELINE state (weights present in state), NOT
  // whether any `combined` rows landed in the response window. Operators need
  // to see "ensemble configured but no data" distinct from "ensemble off".
  async function getPvProviders({ from, to } = {}) {
    if (!store || typeof store.getLatestPvForecast !== 'function') {
      return { ok: false, error: 'store_unavailable', window: { from, to } };
    }
    let rows;
    try {
      rows = (await store.getLatestPvForecast({ start: from, end: to })) || [];
    } catch (e) {
      pushLog('inspector_pv_providers_query_error', { error: e && e.message ? e.message : String(e) });
      return { ok: false, error: 'query_failed', window: { from, to } };
    }

    // Pivot rows by model. Each row → {ts_utc:string, power_w:number, confidence:number|null}
    const providers = {};
    const fetchedByModel = {};
    for (const r of rows) {
      if (!r || typeof r !== 'object') continue;
      const model = r.model || 'unknown';
      const ts = r.ts_utc instanceof Date ? r.ts_utc.toISOString() : String(r.ts_utc);
      const powerNum = Number(r.power_w);
      const confRaw = r.confidence == null ? null : Number(r.confidence);
      const conf = confRaw == null || !Number.isFinite(confRaw) ? null : confRaw;
      if (!providers[model]) providers[model] = [];
      providers[model].push({
        ts_utc: ts,
        power_w: Number.isFinite(powerNum) ? powerNum : 0,
        confidence: conf,
      });
      const fetched = r.fetched_at instanceof Date
        ? r.fetched_at
        : (r.fetched_at ? new Date(r.fetched_at) : null);
      if (fetched && Number.isFinite(fetched.getTime())) {
        if (!fetchedByModel[model] || fetched > fetchedByModel[model]) {
          fetchedByModel[model] = fetched;
        }
      }
    }
    // Sort each provider's slots ascending by ts_utc string (ISO strings sort
    // lexicographically the same as chronologically).
    for (const m of Object.keys(providers)) {
      providers[m].sort((a, b) => a.ts_utc.localeCompare(b.ts_utc));
    }

    // Phase 19.1-08: forward-fill hourly providers across 15-min sub-slots.
    // forecast_solar / open_meteo / vrm return hourly resolution → the 96-row
    // Inspector table previously showed value only at :00 with :15/:30/:45 blank.
    // Operators interpreted that as "spiky" PV at the hour mark when really it
    // means the AVERAGE power across that whole hour. Now every hour's value
    // is copied to its 4 child 15-min slots so the UI shows a flat run of
    // identical values per hour — matches the data's actual semantics.
    //
    // M13b (Feld 16.11.): the native resolution MUST come from the typical
    // (MEDIAN) gap, not the gap between the first two slots. forecast_solar's
    // stored rows are daylight-only, so the first gap can be a huge night span
    // (e.g. a leading 00:00 zero-slot → sunrise ≈ 7 h). The old code then derived
    // subSlots = round(7h/15min) = 28 and replicated EVERY daytime hour 28× →
    // the per-provider energy sum the Leitstand integrates (power_w × Δt) blew up
    // to ~7–18× reality (227,8 kWh at a correct 2,6 kW peak). Median gap is robust
    // against those leading/trailing outliers, and the subSlots cap (≤ 4 = 1 h)
    // plus the per-slot bound (never fill past the real next slot) keep a daytime
    // value from ever smearing across a gap. Skip fill for ≤15-min providers.
    const QUARTER_MS = 15 * 60 * 1000;
    const resolutionByProvider = {};
    for (const m of Object.keys(providers)) {
      const slots = providers[m];
      if (slots.length < 2) continue;
      // Consecutive gaps → median as the native resolution (outlier-robust).
      const gaps = [];
      for (let i = 1; i < slots.length; i++) {
        const a = Date.parse(slots[i - 1].ts_utc);
        const b = Date.parse(slots[i].ts_utc);
        if (Number.isFinite(a) && Number.isFinite(b) && b > a) gaps.push(b - a);
      }
      if (gaps.length === 0) continue;
      gaps.sort((x, y) => x - y);
      const medianGap = gaps[Math.floor(gaps.length / 2)];
      resolutionByProvider[m] = medianGap;
      if (medianGap <= QUARTER_MS) continue; // already ≤15-min, no fill needed
      // 2 for 30-min, 4 for 1h; capped at 4 so a coarse/outlier gap can never
      // explode the fill (the root of the M13b over-count).
      const subSlots = Math.min(4, Math.max(1, Math.round(medianGap / QUARTER_MS)));
      const filled = [];
      for (let i = 0; i < slots.length; i++) {
        const s = slots[i];
        const baseTs = Date.parse(s.ts_utc);
        if (!Number.isFinite(baseTs)) { filled.push(s); continue; }
        // Never fill past the real next slot: bound the per-slot sub-slot count
        // by the actual gap so a value is never smeared across a large (night) gap.
        let thisSub = subSlots;
        if (i < slots.length - 1) {
          const nextTs = Date.parse(slots[i + 1].ts_utc);
          if (Number.isFinite(nextTs) && nextTs > baseTs) {
            thisSub = Math.min(subSlots, Math.max(1, Math.round((nextTs - baseTs) / QUARTER_MS)));
          }
        }
        for (let q = 0; q < thisSub; q++) {
          filled.push({
            ts_utc: new Date(baseTs + q * QUARTER_MS).toISOString(),
            power_w: s.power_w,
            confidence: s.confidence,
          });
        }
      }
      providers[m] = filled;
    }

    const oldestFetchedAt = {};
    for (const m of Object.keys(fetchedByModel)) {
      oldestFetchedAt[m] = fetchedByModel[m].toISOString();
    }

    const ensembleWeights = state && state.forecast && state.forecast.pv
      ? (state.forecast.pv.ensembleWeights || null)
      : null;

    // 19.1-08: surface per-provider source-resolution (ms gap between consecutive
    // upstream rows) so the frontend can show "Auflösung: 1h / 30min / 15min"
    // badges. Forward-filled values now look identical at each 15-min slot but
    // the operator should know they came from one hourly value, not 4 independent
    // 15-min samples.
    const resolutionMinByProvider = {};
    for (const m of Object.keys(resolutionByProvider)) {
      const gap = resolutionByProvider[m];
      if (Number.isFinite(gap) && gap > 0) {
        resolutionMinByProvider[m] = Math.round(gap / 60000);
      }
    }

    // Christin 19.11.2026: Einrichtung + Ensemble-Mitgliedschaft je Dienst. Dieselbe Regel wie der
    // Prognose-Lauf (forecastService.pvProviderPlan); ohne Forecast-Dienst (Tests) aus der Config.
    let plan = null;
    try {
      plan = (forecastService && typeof forecastService.pvProviderPlan === 'function')
        ? forecastService.pvProviderPlan()
        : planPvProviders(getCfg() || {}, { pvlibAvailable: !!(state && state.forecast && state.forecast.pythonAvailable) });
    } catch (e) {
      pushLog('inspector_pv_provider_plan_error', { error: e && e.message ? e.message : String(e) });
    }
    const activeModel = state && state.forecast && state.forecast.pv ? (state.forecast.pv.model || null) : null;
    const { members, status: providerStatus } = pvProviderStatus({ plan, ensembleWeights, providers, activeModel });

    return {
      window: { from, to },
      providers,
      ensembleWeights,
      ensembleActive: !!ensembleWeights,
      // Neu (19.11.2026), nur ergänzt: wer im aktuellen Ensemble ist, Stand je Dienst, gewählter Modus.
      ensembleMembers: members,
      providerStatus,
      activeModel,
      pvModel: plan ? plan.requestedModel : null,
      modelFallback: plan ? plan.fallback : null,
      oldestFetchedAt,
      resolutionMinByProvider,
      // modelCount zählt weiter alle Modelle mit Zeilen (auch 'combined', alte Zeilen) — für die
      // Anzeige „N Modelle“ gilt ensembleMemberCount.
      meta: { rowCount: rows.length, modelCount: Object.keys(providers).length, ensembleMemberCount: members.length },
    };
  }

  // ───────────── B2 — Load Forecast (Plan 19-03) ─────────────
  //
  // Pivots store.getLatestLoadForecast({start,end}) rows by `model` column +
  // joins measured load via telemetryStore.listLoadActualSlots. The B2 surface
  // ties the Phase-18-01k SQL-weekday distinction to a live UI signal:
  //   - 'sql_weekday'          — real weekday rollup (≥4 weeks of data)
  //   - 'sql_weekday_fallback' — cold-start constant 800 W (Phase 18-01k)
  //   - 'statsforecast'        — Python statsforecast output
  // sqlWeekdayFallbackActive is true iff the fallback model has at least one
  // row in the response window — operators see the fallback banner whenever
  // the SQL forecaster is in cold-start mode.
  //
  // Returns envelope:
  //   {
  //     window: { from, to },
  //     models: {
  //       sql_weekday: [{ts_utc, power_w}, ...],
  //       sql_weekday_fallback: [...],
  //       statsforecast: [...],
  //     },
  //     actual: [{ts_utc, power_w}, ...],  // measured (load_power_w * 4000)
  //     meta: { sqlWeekdayFallbackActive, rowCount, actualCount },
  //   }
  async function getLoad({ from, to } = {}) {
    if (!store || typeof store.getLatestLoadForecast !== 'function') {
      return { ok: false, error: 'store_unavailable', window: { from, to } };
    }
    let forecastRows;
    let actualRows;
    try {
      const telemetryStore = getTelemetryStore();
      const tasks = [
        store.getLatestLoadForecast({ start: from, end: to }),
        (telemetryStore && typeof telemetryStore.listLoadActualSlots === 'function')
          ? telemetryStore.listLoadActualSlots({ start: from, end: to })
          : Promise.resolve([]),
      ];
      const results = await Promise.all(tasks);
      forecastRows = results[0] || [];
      actualRows = results[1] || [];
    } catch (e) {
      pushLog('inspector_load_query_error', { error: e && e.message ? e.message : String(e) });
      return { ok: false, error: 'query_failed', window: { from, to } };
    }

    const models = {};
    for (const r of forecastRows) {
      if (!r || typeof r !== 'object') continue;
      const m = r.model || 'unknown';
      const ts = r.ts_utc instanceof Date ? r.ts_utc.toISOString() : String(r.ts_utc);
      const powerNum = Number(r.power_w);
      if (!models[m]) models[m] = [];
      models[m].push({
        ts_utc: ts,
        power_w: Number.isFinite(powerNum) ? powerNum : 0,
      });
    }
    for (const m of Object.keys(models)) {
      models[m].sort((a, b) => a.ts_utc.localeCompare(b.ts_utc));
    }

    const actual = actualRows.map(r => ({
      ts_utc: typeof r.start === 'string' ? r.start : new Date(r.start).toISOString(),
      power_w: Number(r.powerW) || 0,
    })).sort((a, b) => a.ts_utc.localeCompare(b.ts_utc));

    const fallbackRows = models.sql_weekday_fallback || [];
    const sqlWeekdayFallbackActive = fallbackRows.length > 0;

    return {
      window: { from, to },
      models,
      actual,
      meta: {
        sqlWeekdayFallbackActive,
        rowCount: forecastRows.length,
        actualCount: actualRows.length,
      },
    };
  }

  // ───────────── B4 — EOS Output (Plan 19-05 — IMPLEMENTED) ─────────────
  //
  // Zeigt, was DVhub an EOS schickt und welchen Plan es übernommen hat — aus
  // der zentralen Ablage, ohne eigenen Aufruf an EOS (siehe unten).
  //
  // Returns envelope:
  //   {
  //     available: boolean,
  //     window: { from, to },
  //     push: { ok, payloadSummary:{pvSlotCount,loadSlotCount,priceSlotCount}, error|null, at },
  //     pull: { ok, slots:[{ts_utc, planAction, planPowerW}], error|null, at },
  //     eos:  { status, solutionAt },
  //     meta: { source: 'store' },
  //   }
  // Or: { available:false, reason:'eos_off'|'eos_not_answering'|'adapter_unavailable', window }.
  // String values pass through escHtmlForecastInspector in settings.js (T-19-22).
  const isoOrNull = (ms) => (Number.isFinite(ms) ? new Date(ms).toISOString() : null);

  function eosRunSummary(run) {
    const r = run || {};
    return {
      inFlight: r.inFlight === true,
      startedAt: isoOrNull(r.startedAt),
      lastDoneAt: isoOrNull(r.lastDoneAt),
      lastError: r.lastError || null,
      lastErrorAt: isoOrNull(r.lastErrorAt),
      nextAt: isoOrNull(r.nextAt),
    };
  }
  function eosRestartSummary() {
    try { return ctx?.eosRestarter?.status?.() || null; } catch { return null; }
  }

  async function getEos({ from, to } = {}) {
    if (!eosAdapter || typeof eosAdapter.isAvailable !== 'function') {
      return { available: false, reason: 'adapter_unavailable', window: { from, to } };
    }

    let available;
    try {
      // Zentraler Monitor (server.js): kein eigener Health-Aufruf, und „rechnet
      // gerade“ (busy) gilt als erreichbar.
      available = eosMonitor ? eosMonitor.isUp() : await eosAdapter.isAvailable();
    } catch (e) {
      pushLog('inspector_eos_isavailable_error', { error: e && e.message ? e.message : String(e) });
      return { available: false, reason: 'eos_off', window: { from, to } };
    }
    // Zentrale Ablage (2026-10-11): der Inspector fragt EOS nicht mehr selbst.
    // Vorher schickte jeder Aufruf (alle 30 s bei offener Seite) sämtliche
    // Prognosen an EOS und holte Plan und Lösung live mit 5 s Frist. Rechnete
    // EOS gerade oder war es ausgelastet, blieb die Seite leer („kein
    // Fahrplan“), obwohl der Plan längst übernommen war — und die Abrufe
    // bremsten EOS zusätzlich (eHive 2026-10-11).
    //   Plan     ← der zuletzt übernommene EOS-Plan (optimizer: ctx.eosPlanStore)
    //   Lösung   ← eosMonitor.peekPlan() (letzte abgeholte Lösung, ohne Abruf)
    //   Push     ← Ergebnis der letzten echten Übertragung (state.optimizer.lastEosPush)
    const optState = (state && state.optimizer) || {};
    let storedPlan = null;
    try { storedPlan = ctx?.eosPlanStore?.get?.() || null; } catch { /* keine Ablage */ }
    if (storedPlan && !Array.isArray(storedPlan.schedule)) storedPlan = null;
    let shownSolution = null;
    try {
      // peekPlan(): nur lesen. displayPlan() würde ohne Plan in der Ablage bei
      // jedem Aufruf selbst bei EOS nachfragen (bis 15 s, eHive 2026-10-11).
      if (eosMonitor && typeof eosMonitor.peekPlan === 'function') shownSolution = eosMonitor.peekPlan();
    } catch { /* keine Lösung in der Ablage */ }
    let monitorStatus = null;
    try { monitorStatus = eosMonitor?.status?.() || null; } catch { /* unbekannt */ }

    if (!available) {
      // Eingeschaltet, aber gerade keine Antwort (rechnet, überlastet, startet
      // neu) ist nicht „aus“ — sonst rät die Anzeige, EOS einzuschalten, obwohl
      // es läuft (eHive 2026-10-06). Liegt ein Plan in der Ablage, wird er
      // trotzdem gezeigt.
      const enabled = monitorStatus?.enabled === true;
      if (!enabled) return { available: false, reason: 'eos_off', window: { from, to } };
      if (!storedPlan && !shownSolution) {
        return { available: false, reason: 'eos_not_answering', window: { from, to }, restart: eosRestartSummary(), ...(isOhmState(state) ? { ohmNotice: ohmNotice(state) } : {}) };
      }
    }

    // Build the same payload the optimizer pushes to EOS — mirrors RESEARCH §B4.
    // forecastService.buildForecastResponse() returns { meta, pv:{slots}, rawPv,
    // load:{slots}, price:{slots}, … }. We pass it verbatim to pushForecast which
    // extracts pv.slots / price.slots / load.slots (eos-adapter.js:97-126).
    let forecastPayload = null;
    try {
      if (forecastService && typeof forecastService.buildForecastResponse === 'function') {
        forecastPayload = await forecastService.buildForecastResponse();
      }
    } catch (e) {
      pushLog('inspector_eos_payload_build_error', { error: e && e.message ? e.message : String(e) });
      // Continue with null — pushForecast will degrade gracefully (empty payload).
    }

    const lastPush = optState.lastEosPush || null;
    const pushResult = lastPush
      ? { ok: lastPush.ok === true, error: lastPush.error || null }
      : { ok: false, error: 'seit dem Start noch keine Übertragung' };
    const pullResult = storedPlan ? storedPlan.schedule : null;
    const solutionResult = shownSolution ? shownSolution.data : null;

    // pushResult shape: { ok:boolean, error?:string }
    const pushOk = !!(pushResult && pushResult.ok);
    const pushError = (pushResult && !pushResult.ok && pushResult.error) || null;

    // pullResult shape: REAL adapter returns Array|null (eos-adapter.js:169-187).
    // We also accept { ok, data } in case a test/mock uses the older envelope.
    let pullOk = false;
    let pullRows = [];
    let pullError = null;
    if (Array.isArray(pullResult)) {
      pullOk = true;
      pullRows = pullResult;
    } else if (pullResult && typeof pullResult === 'object' && pullResult.ok) {
      // Defensive: mock-style envelope { ok, data }
      pullOk = true;
      pullRows = Array.isArray(pullResult.data) ? pullResult.data : [];
    } else if (pullResult && typeof pullResult === 'object' && pullResult.ok === false) {
      pullError = pullResult.error || 'pull_failed';
    } else if (pullResult == null) {
      // Noch kein EOS-Plan in der Ablage (z. B. kurz nach dem ersten Start).
      pullOk = false;
      pullError = 'noch kein EOS-Plan übernommen';
    }

    // Shape pull slots for the frontend. Real adapter rows look like
    //   { ts, endTs, powerW, confidence }
    // with `ts` as a millisecond epoch. We project to { ts_utc, planAction,
    // planPowerW } so the frontend can render uniformly with the other tabs.
    // planAction is derived from sign of powerW (charge / discharge / idle) —
    // matches the rule-of-thumb interpretation in optimizer/index.js.
    const pullSlots = pullRows.map((s) => {
      let tsUtc = null;
      if (s && typeof s.ts_utc === 'string') tsUtc = s.ts_utc;
      else if (s && typeof s.start === 'string') tsUtc = s.start;
      else if (s && (typeof s.ts === 'number' || typeof s.start === 'number')) {
        const ms = typeof s.ts === 'number' ? s.ts : s.start;
        if (Number.isFinite(ms)) tsUtc = new Date(ms).toISOString();
      } else if (s && (s.start instanceof Date || s.ts instanceof Date)) {
        const d = s.start instanceof Date ? s.start : s.ts;
        tsUtc = d.toISOString();
      }
      const powerW = Number(s && (s.powerW != null ? s.powerW : (s.planPowerW != null ? s.planPowerW : 0)));
      let action = (s && (s.action || s.planAction)) || null;
      if (!action) {
        if (powerW > 50) action = 'charge';
        else if (powerW < -50) action = 'discharge';
        else action = 'idle';
      }
      return {
        ts_utc: tsUtc,
        planAction: action,
        planPowerW: Number.isFinite(powerW) ? powerW : 0,
      };
    });

    // Summarize push payload — operator wants slot counts, not full arrays.
    // Real buildForecastResponse() returns objects with .slots arrays. Tests
    // may pass plain arrays — handle both shapes.
    function slotCountOf(section) {
      if (Array.isArray(section)) return section.length;
      if (section && Array.isArray(section.slots)) return section.slots.length;
      return 0;
    }
    function slotsOf(section) {
      if (Array.isArray(section)) return section;
      if (section && Array.isArray(section.slots)) return section.slots;
      return [];
    }
    const payloadSummary = forecastPayload ? {
      pvSlotCount: slotCountOf(forecastPayload.pv),
      loadSlotCount: slotCountOf(forecastPayload.load),
      priceSlotCount: slotCountOf(forecastPayload.price),
    } : { pvSlotCount: 0, loadSlotCount: 0, priceSlotCount: 0 };

    // Phase 21 — Operator request 2026-05-22: expose ACTUAL push data per
    // EOS provider endpoint, not just counts. The UI needs to show what
    // we're sending so the operator can verify the EOS integration end-
    // to-end. Mirror the (PV|Load|Price) → DateTimeData transformation
    // the adapter performs in pushForecast (eos-adapter.js:100-156),
    // capped to PAYLOAD_PREVIEW_LIMIT rows per provider to keep the
    // /api/forecast/inspector/eos response bounded.
    const PAYLOAD_PREVIEW_LIMIT = 200;
    function previewProvider(section, valueFn, unit) {
      const slots = slotsOf(section).slice(0, PAYLOAD_PREVIEW_LIMIT);
      const rows = [];
      for (const s of slots) {
        if (!s) continue;
        const ts = s.ts != null ? s.ts : s.start;
        const d = ts instanceof Date ? ts : new Date(ts);
        if (!Number.isFinite(d.getTime())) continue;
        rows.push({ ts_utc: d.toISOString(), value: valueFn(s) });
      }
      return { rows, unit, truncated: slotCountOf(section) > PAYLOAD_PREVIEW_LIMIT, totalCount: slotCountOf(section) };
    }
    const providers = forecastPayload ? {
      pv: previewProvider(forecastPayload.pv, function (s) { return Number(s.watts != null ? s.watts : (s.powerW != null ? s.powerW : 0)) || 0; }, 'W'),
      load: previewProvider(forecastPayload.load, function (s) { return Number(s.watts != null ? s.watts : (s.powerW != null ? s.powerW : 0)) || 0; }, 'W'),
      price: previewProvider(forecastPayload.price, function (s) {
        // EOS expects €/Wh; we surface ct/kWh for human readability.
        if (s.importCtKwh != null) return Number(s.importCtKwh) || 0;
        if (s.ctKwh != null) return Number(s.ctKwh) || 0;
        return 0;
      }, 'ct/kWh'),
    } : { pv: { rows: [], unit: 'W', truncated: false, totalCount: 0 },
          load: { rows: [], unit: 'W', truncated: false, totalCount: 0 },
          price: { rows: [], unit: 'ct/kWh', truncated: false, totalCount: 0 } };

    // Phase 19.1-01: detect "EOS up but not configured for auto-optimization".
    // EOS returns HTTP 404 with body
    //   {"detail":"Can not get the energy management plan.\nDid you configure automatic optimization?"}
    // when /v1/energy-management/plan is hit on an unconfigured instance.
    // The adapter today maps this to {ok:false, error:'EOS returned HTTP 404'}
    // because httpRequest treats non-2xx as ok:false. When BOTH push and pull
    // fail with HTTP 404 right after isAvailable returned true, surface this
    // as the more actionable reason 'eos_not_configured' so the UI can render
    // a helpful banner instead of a raw HTTP code.
    // Seit der Adapter den Antwort-Body an den Fehler hängt (`EOS returned
    // HTTP <status>: <body>`), darf hier nicht mehr auf ein nacktes '404' im
    // String geprüft werden: ein fremder Body mit „404" (z. B. 503 + Text)
    // würde sonst fälschlich als „nicht konfiguriert" gewertet. Nur der echte
    // HTTP-404-Statuscode zählt.
    const HTTP_404 = /HTTP 404\b/;
    const looksNotConfigured =
      !pushOk && !pullOk &&
      typeof pushError === 'string' && HTTP_404.test(pushError) &&
      (pullError === null || (typeof pullError === 'string' && HTTP_404.test(pullError)));

    // Phase 21 (2026-05-24): expose the operator-side grid-charge consent so
    // the inspector UI can gate "EOS empfiehlt Netzbezug" recommendations.
    // EOS will recommend FORCED_CHARGE at low-spot hours; whether the operator
    // actually executes that depends on cfg.optimizer.allowGridCharge — when
    // false, the cell renders muted with a "Setting nicht aktiv" hint.
    const allowGridCharge = getCfg()?.optimizer?.allowGridCharge === true;

    return {
      available: true,
      reason: looksNotConfigured ? 'eos_not_configured' : null,
      window: { from, to },
      // at = Zeitpunkt der letzten echten Übertragung bzw. Übernahme (ISO), nicht
      // der Zeitpunkt dieser Abfrage.
      push: { ok: pushOk, payloadSummary, providers, error: pushError, at: isoOrNull(lastPush && lastPush.at) },
      pull: { ok: pullOk, slots: pullSlots, error: pullError, at: isoOrNull(storedPlan && storedPlan.at) },
      // Zustand laut zentralem Monitor (up / busy = rechnet / down / unknown).
      eos: { status: monitorStatus ? monitorStatus.status : null, solutionAt: isoOrNull(shownSolution && shownSolution.at) },
      // Laufzustand und Neustart (eos-restarter.js): „online“ heißt nur, dass
      // EOS antwortet — ob es noch rechnet, zeigt erst der letzte fertige Lauf.
      run: eosRunSummary(optState.eosRun),
      restart: eosRestartSummary(),
      // OHMRAKEL42 (Beta): gesperrte Läufe mit Feldnamen und nicht abbildbare Werte.
      ...(isOhmState(state) ? { ohmNotice: ohmNotice(state) } : {}),
      // EOS OUTPUT — the optimizer's predicted trajectory (SoC/grid/costs per
      // 15-min slot) + KPI totals. null when EOS hasn't produced a solution yet.
      output: solutionResult || null,
      operator: { allowGridCharge },
      // T-RESERVE-VISIBILITY: wirksame Übernacht-Reserve-Gates der lokalen
      // eos.service (read-only aus systemd-Drop-ins). available:false = nicht
      // ermittelbar (EOS remote / Verzeichnis fehlt) — die UI zeigt dann "?"
      // statt falscher Sicherheit.
      reserve: (() => {
        try { return readEosReserveStatus(); }
        catch (e) { return { available: false, reason: e?.message || 'read_failed' }; }
      })(),
      meta: { source: 'store', previewLimit: PAYLOAD_PREVIEW_LIMIT },
    };
  }

  // ───────────── B6 — Optimizer Cold (IMPLEMENTED — Plan 19-01) ─────────────
  // Reads the latest optimizer run timestamp from telemetryStore and derives
  // {lastRunAt, daysSinceLastRun, isStale, reason?, optimizer?}. The 2-day
  // stale threshold is locked in UI-SPEC (Optimizer-Cold yellow @ ≥2d). The
  // frontend renders red @ ≥5d via its own threshold constant; this method
  // only flags isStale=true at ≥2d to avoid drifting two thresholds across
  // the stack.
  async function getOptimizerCold() {
    // Phase 21 (2026-05-23): when the operator has intentionally disabled the
    // optimizer (cfg.optimizer.enabled=false — current prod state per memory
    // [[optimizer-reenabled]]), the "optimizer cold for N days" banner is
    // noise, not signal. Short-circuit with daysSinceLastRun=null so both
    // banner renderers (family.js + settings.js) hit their early-return and
    // hide the badge. When the operator re-enables the optimizer the warning
    // automatically returns.
    if (getCfg()?.optimizer?.enabled === false) {
      return { lastRunAt: null, daysSinceLastRun: null, isStale: false, reason: 'optimizer_disabled' };
    }
    const telemetryStore = getTelemetryStore();
    if (!telemetryStore || typeof telemetryStore.getLatestOptimizerRun !== 'function') {
      return { lastRunAt: null, daysSinceLastRun: null, isStale: true, reason: 'telemetry_unavailable' };
    }
    try {
      const run = await telemetryStore.getLatestOptimizerRun({ optimizer: null });
      if (!run) {
        return { lastRunAt: null, daysSinceLastRun: null, isStale: true, reason: 'never_run' };
      }
      const startedRaw = run.runStartedAt || run.run_started_at;
      const lastMs = startedRaw ? new Date(startedRaw).getTime() : NaN;
      if (!Number.isFinite(lastMs)) {
        return { lastRunAt: null, daysSinceLastRun: null, isStale: true, reason: 'invalid_timestamp' };
      }
      const daysSince = (Date.now() - lastMs) / 86_400_000;
      return {
        lastRunAt: typeof startedRaw === 'string' ? startedRaw : new Date(startedRaw).toISOString(),
        daysSinceLastRun: Math.floor(daysSince * 10) / 10,
        isStale: daysSince >= 2,
        optimizer: run.optimizer || null,
      };
    } catch (e) {
      pushLog('inspector_optimizer_cold_error', { error: e && e.message ? e.message : String(e) });
      return { lastRunAt: null, daysSinceLastRun: null, isStale: true, reason: 'query_failed' };
    }
  }

  return {
    getPvProviders,
    getLoad,
    getEos,
    getOptimizerCold,
  };
}
