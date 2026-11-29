// services/optimizer/eos-adapter.js -- Bidirectional EOS adapter per D-12/D-14.
// Sends DVhub forecasts to co-hosted EOS and receives optimized schedules.
// Consistent { ok, error } contract -- NEVER throws (addresses Codex review concern).
import { isGridChargeLicensed } from './grid-storage.js';
import http from 'node:http';
import { classifyEosSlotAction } from '../../eos-zeitplan-map.js';
import { getPowerLimits } from '../power-limits.js';
// Zweite GX am selben Anschluss: Plan-Umrechnung mit der Leistung beider Akkus.
import { planningCfg } from '../multi-gx/planning.js';
import { requestHostname } from '../host-address.js';
import { planControlFor, PLAN_MATCH_SLACK_MS, EOS_RUN_TIMEOUT_MS } from './eos-run-trigger.js';
import { createHash } from 'node:crypto';
import { zoneOffsetMs } from '../../tz-fast.js';
import { peakShavingThresholdW, detectPlanCapabilities, blockedEosWrite } from './eos-capabilities.js';
import { deriveTerminalValue } from './terminal-value.js';
import { limitOhmSlot, needsOhmApproval, ohmImportLimitW, ohmPlanRejection, summarizeOhmImportLimit } from './eos-ohmrakel.js';
import { powerToCurrentA, resolveEvccBridgeConfig } from './eos-evcc-bridge.js';

const DEFAULT_TIMEOUT_MS = 30_000;
const EOS_DEFAULT_CONFIDENCE = 0.7;
const QUARTER_HOUR_MS = 15 * 60_000;

/**
 * DV-EOS-Optimierer auflösen — Adresse und Zeitgrenze an EINER Stelle.
 *
 * BEWUSST OHNE Beta-Gate (Christin, 29.07.2026). Kurzzeitig hing hier
 * `betaGateOpen(cfg, 'eosProxy')` — das war falsch, gleich doppelt:
 *
 *  1. Der EOS-Proxy IST die EOS-Anbindung, kein Nebenweg. Wer ihn eingerichtet
 *     hat, fährt mit `primarySource: 'eos'`; ihn im Stable-Kanal abzuschalten
 *     hieße, eine eingerichtete Anlage ohne Planer laufen zu lassen.
 *  2. Das Flag wird an FÜNF Stellen gelesen (hier, optimizer/index.js,
 *     eos-forecast-bridge.js ×2, eos-config-sync.js ×2). Ein Gate an einer
 *     davon hätte einen Mischzustand erzeugt: Prognose-Push und
 *     Konfigurations-Abgleich laufen weiter, nur die Planung nicht — schlimmer
 *     als beide Extreme.
 *
 * Die drei BEDIENFELDER bleiben Beta (gate: 'display' in beta-features.js):
 * versteckt im Stable-Kanal, aber wirksam, wo sie eingerichtet sind.
 *
 * @param {object} cfg effektive DVhub-Config
 * @returns {{ enabled: boolean, url: string, timeoutMs: number }}
 */
export function resolveEosProxy(cfg = {}) {
  const p = cfg?.optimizer?.eosProxy || {};
  const timeoutMs = Number(p.timeoutMs);
  const localUrl = p.url || 'http://127.0.0.1:8503';
  // Betriebsart: 'local' (Python-EOS + Rust-Wheel, Standard) oder 'local-native'
  // (reiner Rust-Dienst dvhub-optimize, 1.0.11, PLAN rust-1.1 §6.2 E2). Beide
  // reden dieselbe EOS-HTTP-Schnittstelle unter optimizer.eosProxy.url; der
  // Betrieb hier (Adapter, Monitor, Run-Trigger, Restarter) ist identisch —
  // 'local-native' wählt nur, welchen Dienst die Box provisioniert.
  // Fernbetrieb ('remote') ist seit 1.0.10 weg (config-model.js migriert ihn
  // beim Laden zu 'local'); ein unbekannter Wert fällt sicher auf 'local'.
  const mode = p.mode === 'local-native' ? 'local-native' : 'local';
  return {
    enabled: p.enabled === true,
    mode,
    url: localUrl,
    localUrl,
    timeoutMs: timeoutMs > 0 ? timeoutMs : DEFAULT_TIMEOUT_MS
  };
}

/**
 * Kennung des EOS-Ziels (Betriebsart, lokale Adresse, Fern-Endpunkt). Merker
 * über den Inhalt eines EOS (eosEstimatesClearedAt) gelten nur für dieses Ziel
 * (Codex d81a0ddc).
 */
export function eosTargetKey(cfg = {}) {
  const p = cfg?.optimizer?.eosProxy || {};
  const proxy = resolveEosProxy(cfg);
  const endpoint = String(p.remote?.endpoint || '').trim().replace(/\/+$/, '');
  return JSON.stringify([proxy.mode, proxy.localUrl, proxy.mode === 'remote' ? endpoint : '']);
}

// Port 9 (discard): verbindet nie — EOS gilt dann als nicht erreichbar.
export const EOS_REMOTE_FACADE_UNAVAILABLE = 'http://127.0.0.1:9';
/**
 * Adresse der EOS-Fassade (Fernbetrieb) setzen oder löschen — seit 1.0.10 ohne
 * Wirkung: die Fassade startet nicht mehr (eosRemoteActive() ist immer false),
 * resolveEosProxy() zeigt immer auf das EOS unter optimizer.eosProxy.url.
 */
export function setEosRemoteFacadeUrl(_url) {}

/**
 * Create a bidirectional EOS adapter for co-hosted Akkudoktor EOS integration.
 *
 * @param {object} ctx - DI context with getCfg() and pushLog()
 * @param {object} [opts]
 * @param {number} [opts.timeoutMs=30000] - HTTP request timeout in ms
 * @returns {{ pushForecast: Function, pullSchedule: Function, isAvailable: Function }}
 */
// ── Grenze der geschätzten Preise je Plan (DVhub 1.0.10) ─────────────────────
// Ein Plan kann im Steuerzeitraum geschätzte Preise enthalten (E-Auto-Frist,
// eos-forecast-bridge extendForEvDeadline). Aus diesen Slots setzt DVhub keine
// Akku-Regeln um. Welche Grenze gilt, hängt am Plan selbst (generated_at):
//   1. Plan aus dem letzten fertigen Lauf (eosRun.lastPlanControl, Zeitfenster
//      des Laufs): dessen estimatedFrom.
//   2. Plan, fertig während ein Lauf rechnet (Lösung vor der Antwort auf den
//      Lauf-Aufruf, Codex 3a14d90c): dessen runControl.estimatedFrom UND die
//      Grenze aus 3. — er kann auch aus einem älteren Lauf stammen.
//   3. Sonst (EOS' eigener Takt, nach einem DVhub-Neustart): Lauf-Angaben
//      unbekannt. Grenze = Ende der echten Preise, das zum Beginn des Laufs
//      galt — spätestens EOS_UNKNOWN_RUN_LOOKBACK_MS vor dem Plan
//      (eosRealPriceEnds, vom Preis-Push gesammelt). Ist dafür nichts bekannt
//      (Neustart), Mitternacht am Ende des Plantags: der Day-Ahead für den Tag
//      lag immer vor.
//      Lagen schon zum frühesten Laufbeginn keine Schätzwerte mehr in EOS
//      (state.optimizer.eosEstimatesClearedAt, EOS nach eigenem Takt), entfällt
//      dieser Rückfall (Fable R3, P3-2). Nach einem Neustart bleibt es ~3 h
//      beim vorsichtigen Rückfall (Zustand nur im Speicher).
//   4. Ohne generated_at: Grenze aus 3. zum Zeitpunkt des ersten Sehens, je
//      Plan-Inhalt festgehalten (state.optimizer.eosUnknownPlanCutoffs).
// Das Ende der JETZT echten Preise (eosRealPriceEnd) begrenzt zusätzlich, schaltet
// aber nie einen Plan frei, der mit geschätzten Preisen gerechnet wurde (Codex
// 8ecb4fa9: alter Plan nach Neustart; Grenze eines alten Laufs hielt später
// jeden Plan auf).
// Längste zulässige Laufzeit (Wartezeit des Lauf-Anstoßes) plus Spielraum: so
// weit vor dem Plan kann sein Lauf begonnen haben (Gesamtprüfung Runde 2).
export const EOS_UNKNOWN_RUN_LOOKBACK_MS = EOS_RUN_TIMEOUT_MS + PLAN_MATCH_SLACK_MS;
const UNKNOWN_PLAN_MEMO_MAX = 8;

function berlinDayEndMs(tsMs) {
  const DAY = 86400000;
  const off = zoneOffsetMs(tsMs);
  const localMidnightNext = Math.floor((tsMs + off) / DAY) * DAY + DAY;
  const guess = localMidnightNext - off;
  return localMidnightNext - zoneOffsetMs(guess);
}

/** Ende der echten Preise, das zum Zeitpunkt atMs galt (null = unbekannt). */
function realPriceEndAt(history, atMs) {
  if (!Array.isArray(history)) return null;
  let best = null;
  for (const h of history) {
    const at = Number(h?.at);
    const end = Date.parse(h?.end || '');
    if (!Number.isFinite(at) || !Number.isFinite(end) || at > atMs) continue;
    if (!best || at > best.at) best = { at, end };
  }
  return best ? best.end : null;
}

/** Grenze für einen Plan ohne passende Lauf-Angaben, fertig um refMs. */
function unknownRunCutoffMs(opt, refMs, fallbackMs) {
  const known = realPriceEndAt(opt?.eosRealPriceEnds, refMs - EOS_UNKNOWN_RUN_LOOKBACK_MS);
  return known != null ? known : fallbackMs;
}

/** Inhalt des Plans (Zeilen, Kosten) als Kennung — für Pläne ohne generated_at. */
function planIdentity(sol) {
  const rows = Array.isArray(sol?.rows) ? sol.rows : [];
  const body = JSON.stringify([sol?.validFrom ?? null, sol?.kpis ?? null,
    rows.map((r) => [r?.ts_utc ?? null, r?.dvhubSetpointW ?? null, r?.batteryHold ?? null, r?.gridCharge ?? null])]);
  return createHash('sha1').update(body).digest('hex');
}

/**
 * Erster Zeitpunkt, ab dem die Slots dieses Plans mit geschätzten Preisen
 * gerechnet sind (ms) oder NaN (keine Grenze bekannt / keine Schätzung).
 * @param {{generatedAt?: string|null}} sol  Lösung (getOptimizationSolution)
 * @param {object} opt  state.optimizer
 * @param {number} nowMs
 */
export function estimatedPriceCutoffMs(sol, opt = {}, nowMs = Date.now(), { target = null } = {}) {
  const priceEndMs = Date.parse(opt?.eosRealPriceEnd || '');
  const cutoffs = [priceEndMs];
  const run = opt?.eosRun || {};
  const generatedMs = Date.parse(sol?.generatedAt || '');
  const matched = planControlFor(run.lastPlanControl, generatedMs);
  const startedAt = Number(run.startedAt);
  if (matched) {
    cutoffs.push(Date.parse(matched.estimatedFrom || ''));
  } else if (Number.isFinite(generatedMs)) {
    // Rückfall am Tag des Plans, nicht des Rückblicks: ein Plan von 00:30 hat
    // echte Preise bis zur nächsten Mitternacht (Codex 66ae1b46).
    // Entfällt, wenn schon zum frühesten möglichen Laufbeginn keine
    // Schätzwerte mehr in EOS lagen (eosEstimatesClearedAt, Bridge; EOS nach
    // eigenem Takt bekommt keine) — dann gilt nur die aktuelle Preisgrenze
    // (Fable R3, P3-2: sonst Schnitt an der alten Mitternacht bis ~16 Uhr).
    const clearedAt = Number(opt?.eosEstimatesClearedAt);
    // Nur für dasselbe EOS-Ziel (Codex d81a0ddc: Adresse geändert → Merker
    // des alten EOS sagt nichts über das neue).
    const noEstimatesInRun = target != null && opt?.eosEstimatesClearedTarget === target
      && opt?.eosEstimatesClearedAt != null && Number.isFinite(clearedAt)
      && clearedAt <= generatedMs - EOS_UNKNOWN_RUN_LOOKBACK_MS;
    if (!noEstimatesInRun) cutoffs.push(unknownRunCutoffMs(opt, generatedMs, berlinDayEndMs(generatedMs)));
    // Fertig während eines laufenden Laufs: kann aus ihm stammen (Lösung vor der
    // Antwort, Codex 3a14d90c) — oder aus einem älteren Lauf (z. B. vor einem
    // Neustart). Dann gilt zusätzlich seine Grenze, nie nur sie (Runde 2).
    if (run.inFlight === true && Number.isFinite(startedAt) && generatedMs >= startedAt - PLAN_MATCH_SLACK_MS) {
      cutoffs.push(Date.parse(run.runControl?.estimatedFrom || ''));
    }
  } else {
    // Ohne generated_at (Codex 66ae1b46/ea233cd1): Grenze beim ersten Sehen des
    // Plans festhalten (Kennung aus dem Inhalt) — sie rückt nicht mit Uhr oder
    // neuen Preisen vor; die aktuelle Preisgrenze schneidet weiter mit. Lauf-
    // Angaben gelten nicht: der Plan ist keinem Lauf zuzuordnen.
    const key = planIdentity(sol);
    const memo = Array.isArray(opt?.eosUnknownPlanCutoffs) ? opt.eosUnknownPlanCutoffs : [];
    let hit = memo.find((m) => m.key === key);
    if (!hit) {
      // Die beim ersten Sehen gültige Preisgrenze zählt mit (Codex 298128c1).
      const firstMs = [unknownRunCutoffMs(opt, nowMs, berlinDayEndMs(nowMs - EOS_UNKNOWN_RUN_LOOKBACK_MS)), priceEndMs].filter(Number.isFinite);
      hit = { key, cutoffMs: firstMs.length ? Math.min(...firstMs) : NaN };
      if (opt && typeof opt === 'object') opt.eosUnknownPlanCutoffs = [...memo, hit].slice(-UNKNOWN_PLAN_MEMO_MAX);
    }
    cutoffs.push(hit.cutoffMs);
  }
  const finite = cutoffs.filter(Number.isFinite);
  return finite.length ? Math.min(...finite) : NaN;
}

/**
 * Schwelle (W) je Zeitpunkt aus den Plan-Slots (pullSchedule): der Slot, der
 * den Zeitpunkt enthält (ts ≤ t < endTs). Ohne Plan oder Schwelle → null.
 */
export function planThresholdLookup(planSlots) {
  const list = Array.isArray(planSlots)
    ? planSlots.filter((s) => s && Number.isFinite(s.peakShavingThresholdW) && Number.isFinite(s.ts))
    : [];
  if (!list.length) return () => null;
  const exact = new Map(list.map((s) => [s.ts, s.peakShavingThresholdW]));
  return (t) => {
    if (exact.has(t)) return exact.get(t);
    const hit = list.find((s) => s.ts <= t && t < (Number.isFinite(s.endTs) ? s.endTs : s.ts + QUARTER_HOUR_MS));
    return hit ? hit.peakShavingThresholdW : null;
  };
}

export function createEosAdapter(ctx, { timeoutMs = DEFAULT_TIMEOUT_MS } = {}) {
  const { getCfg } = ctx;

  /**
   * Internal HTTP request helper. NEVER throws -- returns consistent { ok, data } or { ok, error }.
   *
   * @param {string} method - HTTP method (GET, PUT, POST)
   * @param {string} path - URL path (e.g. /v1/prediction/list)
   * @param {object|null} [body=null] - JSON body to send
   * @returns {Promise<{ ok: boolean, data?: any, error?: string }>}
   */
  function httpRequest(method, path, body = null, requestTimeoutMs = timeoutMs) {
    const blocked = blockedEosWrite(ctx.state, method);
    if (blocked) return Promise.resolve(blocked);
    const cfg = getCfg();
    const baseUrl = resolveEosProxy(cfg).url;

    return new Promise((resolve) => {
      try {
        const url = new URL(path, baseUrl);

        const headers = {};
        if (body !== null) {
          headers['Content-Type'] = 'application/json';
        }

        const req = http.request({
          hostname: requestHostname(url.hostname),
          port: url.port || 8503,
          // Phase 21 hotfix (2026-05-23): include url.search so
          // `?force_enable=true` reaches EOS. Without this the import
          // endpoints returned 404 because the per-provider flag stayed
          // off — silently broke every push since Phase 19.1-01.
          path: url.pathname + url.search,
          method,
          headers,
          timeout: requestTimeoutMs
        }, (res) => {
          let chunks = '';
          res.on('data', chunk => chunks += chunk);
          res.on('end', () => {
            const status = res.statusCode;
            if (status < 200 || status >= 300) {
              // Non-2xx: der native EOS-serve liefert bei Datenmangel 503 MIT
              // JSON-Body {"detail":"no_solution: Missing or invalid PV within
              // the control horizon…"}. Genau dieser Text ist das Signal für die
              // Selbstheilung (isRecoverableDataGap, eos-run-trigger.js) — ohne
              // ihn springt sie nie an. Deshalb den Body an den Fehler hängen
              // (Format wie eos-forecast-bridge.js / eos-config-sync.js:
              // `EOS HTTP <status>: <body>`), detail bevorzugt, sonst roher Body,
              // auf 300 Zeichen gekürzt. status/detail zusätzlich strukturiert.
              let detail = null;
              try {
                const parsed = JSON.parse(chunks);
                if (typeof parsed?.detail === 'string') detail = parsed.detail;
              } catch { /* kein JSON — roher Body als Rückfall */ }
              const body = (detail ?? chunks).slice(0, 300);
              const error = body
                ? `EOS returned HTTP ${status}: ${body}`
                : `EOS returned HTTP ${status}`;
              resolve({ ok: false, error, status, detail });
              return;
            }
            // Phase 21 hotfix (2026-05-23): EOS' import endpoints reply
            // 200 OK with content-length:0 (no body) — JSON.parse('')
            // then surfaces as a false "invalid JSON" error. Empty body
            // on a 2xx = success; only complain when content is present
            // but unparseable.
            if (chunks.length === 0) {
              resolve({ ok: true, data: null });
              return;
            }
            try {
              const data = JSON.parse(chunks);
              resolve({ ok: true, data });
            } catch {
              resolve({ ok: false, error: 'EOS returned invalid JSON' });
            }
          });
        });

        req.on('error', (err) => {
          resolve({ ok: false, error: err.message || 'EOS connection error' });
        });

        req.on('timeout', () => {
          req.destroy();
          resolve({ ok: false, error: 'EOS request timed out' });
        });

        if (body !== null) {
          req.write(JSON.stringify(body));
        }
        req.end();
      } catch (err) {
        resolve({ ok: false, error: err.message || 'EOS request failed' });
      }
    });
  }

  /**
   * Frueher: Prognose per PUT /v1/prediction/import/{provider} an EOS. Seit
   * 25.10.2026 schreibt nur noch die Forecast-Bridge (siehe unten).
   *
   * @returns {Promise<{ ok: boolean, error?: string, perProvider?: object }>}
   */
  async function pushForecast() {
    // Review 25.10.2026: der Adapter schreibt KEINE Prognosereihe mehr. Die
    // EOS-Forecast-Bridge (eos-forecast-bridge.js) ist einziger Schreiber fuer
    // PV, Last, Bezugspreis und Einspeisung:
    //  - Last: die Bridge schiebt die Viertelstundenreihe mit Heizstab-
    //    Reservierung bzw. dem Netzspeicher-Ruhebedarf. Der Adapter PUTete die
    //    rohe Stundenlast im 60-min-Abstand und ueberschrieb damit bei jedem
    //    Optimierer-Lauf die :00-Werte der Bridge.
    //  - PV: im Nur-Netzspeicher-Betrieb schiebt die Bridge PV = 0, der Adapter
    //    die echte PV-Prognose — dasselbe Wettrennen.
    //  - Preis/Einspeisung: seit Phase 30 R2 (2026-06-22) nur die Bridge.
    // Der Optimierer-Lauf ruft deshalb die Bridge (services/optimizer/index.js);
    // diese Funktion bleibt als Rueckfall ohne Bridge und meldet nur „uebersprungen“.
    const skipped = 'bridge owns the EOS forecast series (Review 25.10.2026)';
    return {
      ok: true,
      perProvider: {
        pv: { ok: true, skipped },
        load: { ok: true, skipped },
        price: { ok: true, skipped: 'bridge owns elecprice (Phase 30 R2)' },
        feedIn: { ok: true, skipped: 'bridge owns feed_in (Phase 30 R2)' }
      }
    };
  }

  /**
   * Phase 21 hotfix (2026-05-23): EOS v0.3.0 plan shape changed —
   *   {id, generated_at, instructions:[{execution_time, actuator_id,
   *    operation_mode_id, operation_mode_factor, type:'FRBCInstruction'}]}
   * was {result:[{start_time, battery_power}]}. Convert FRBC battery
   * instructions back to a (ts, powerW) slot stream so the inspector can
   * keep rendering the same table.
   *
   * power mapping (sign = battery perspective: + = charging, - = discharging):
   *   FORCED_CHARGE / GRID_SUPPORT_IMPORT       → +factor × maxChargeW
   *   FORCED_DISCHARGE / GRID_SUPPORT_EXPORT /  → -factor × maxDischargeW
   *   PEAK_SHAVING
   *   IDLE / SELF_CONSUMPTION / NON_EXPORT      → 0 (no forced dispatch)
   * (0.4 renamed the dispatch to FRBC modes but kept operation_mode_factor.)
   */
  function planActionToPowerW(opMode, factor, maxChargeW, maxDischargeW) {
    const f = Number(factor);
    if (!Number.isFinite(f)) return 0;
    const chargeW = Number(maxChargeW) || 0;
    const dischargeW = Number(maxDischargeW) || 0;
    switch (opMode) {
      // 0.3: explicit forced dispatch.
      case 'FORCED_CHARGE':        return +f * chargeW;
      case 'FORCED_DISCHARGE':     return -f * dischargeW;
      // T-0126 (2026-09-26): EOS 0.4 renamed the battery dispatch to FRBC modes.
      // They carry the SAME operation_mode_factor, so scale it by the configured
      // battery caps exactly like 0.3's FORCED_* — no new config (capacity etc.)
      // is needed, only these mode names. Without them planActionToPowerW fell to
      // 0 and the "Batterie-Plan" chart went flat despite real evening exports.
      case 'GRID_SUPPORT_IMPORT':  return +f * chargeW;    // charge from grid
      case 'GRID_SUPPORT_EXPORT':                          // discharge to grid
      case 'PEAK_SHAVING':         return -f * dischargeW; // discharge to shave the peak
      // IDLE / SELF_CONSUMPTION / NON_EXPORT / others: no FORCED battery dispatch
      // to chart (matches 0.3, which only ever plotted forced charge/discharge).
      default:                     return 0;
    }
  }
  // maxGridChargeW: OHMRAKEL42 meldet die gewünschte Ladestufe, führt sie aber
  // nur bis zu seiner Netzlade-Grenze aus (sonst zeigte die Kurve 27 statt 24 kW).
  function convertEosPlanToSlots(planEntries, ctxCfg, planEndTs, { maxGridChargeW = null } = {}) {
    const maxChargeW    = ctxCfg?.optimizer?.maxChargeW    || 5000;
    const maxDischargeW = ctxCfg?.optimizer?.maxDischargeW || 5000;

    // Collect battery FRBC instructions only (EV / appliance are a separate
    // concern), as {baseTs, powerW, action}, then sort by time.
    const entries = [];
    for (const entry of planEntries) {
      if (!entry) continue;
      if (entry.type !== 'FRBCInstruction') continue;
      if (entry.actuator_id && !String(entry.actuator_id).startsWith('battery')) continue;
      // execution_time arrives with explicit offset (e.g. "+02:00") — let Date
      // parse it; do NOT append 'Z' (which broke 19.1-01 timezone math).
      const baseTs = new Date(entry.execution_time).getTime();
      if (!Number.isFinite(baseTs)) continue;
      entries.push({
        baseTs,
        powerW: (() => {
          const w = planActionToPowerW(entry.operation_mode_id, entry.operation_mode_factor, maxChargeW, maxDischargeW);
          return maxGridChargeW != null && w > maxGridChargeW ? maxGridChargeW : w;
        })(),
        action: entry.operation_mode_id || 'IDLE',
        // Schwellen-Peak-Shaving (EOS-PR D): null ohne Feld (Vanilla) oder aus.
        thresholdW: peakShavingThresholdW(entry),
      });
    }
    entries.sort((a, b) => a.baseTs - b.baseTs);
    if (!entries.length) return [];

    // EOS emits an instruction only when the battery operation mode CHANGES, on
    // the 15-min optimization grid (after the geneticsolution.py slot-resolution
    // fix). Each instruction therefore holds until the NEXT one — fill that span
    // at 15-min cadence. The old code blindly emitted 4 child slots per entry,
    // which was correct only while EOS instructions were hourly; once EOS went
    // 15-min, fixed-4 splitting overlapped consecutive instructions and mis-timed
    // the schedule. The trailing instruction fills to the plan's valid_until
    // (planEndTs) when known, else by the last observed inter-instruction gap.
    const slots = [];
    const MAX_SLOTS = 8 * 24 * 4; // safety cap: 8 days of 15-min slots
    for (let i = 0; i < entries.length; i++) {
      const cur = entries[i];
      let end;
      if (i + 1 < entries.length) {
        end = entries[i + 1].baseTs;
      } else if (Number.isFinite(planEndTs) && planEndTs > cur.baseTs) {
        end = planEndTs;
      } else {
        const lastGap = entries.length >= 2 ? (cur.baseTs - entries[entries.length - 2].baseTs) : QUARTER_HOUR_MS * 4;
        end = cur.baseTs + (lastGap > 0 ? lastGap : QUARTER_HOUR_MS * 4);
      }
      for (let t = cur.baseTs; t < end && slots.length < MAX_SLOTS; t += QUARTER_HOUR_MS) {
        slots.push({
          ts: t,
          endTs: t + QUARTER_HOUR_MS,
          powerW: cur.powerW,
          planAction: cur.action,
          confidence: EOS_DEFAULT_CONFIDENCE,
          ...(cur.thresholdW != null ? { peakShavingThresholdW: cur.thresholdW } : {}),
        });
      }
    }
    return slots;
  }

  // Kürzungen auf die Netzbezugsgrenze sichtbar machen (ohmNotice) und beim
  // Wechsel ins Log. null = nichts gekürzt.
  function publishOhmImportLimit(summary) {
    const st = ctx.state;
    if (!st?.optimizer) return;
    const before = st.optimizer.eosOhm?.importLimit ?? null;
    if (summary || before) st.optimizer.eosOhm = { ...(st.optimizer.eosOhm || {}), importLimit: summary };
    const key = (x) => (x ? JSON.stringify([x.solutionId, x.limitW, x.evSlots, x.gridChargeSlots, x.unresolvedSlots, x.exportSlots, x.unknown]) : null);
    if (key(summary) !== key(before)) ctx.pushLog?.(summary ? 'eos_ohm_import_limit' : 'eos_ohm_import_limit_clear', summary || {});
  }

  // OHMRAKEL42: Nur ein geprüfter Plan darf weiter (eos-ohmrakel.js). Hier,
  // weil alle Wege — Regeln, E-Auto, Geräte, Anzeige — durch diesen Adapter
  // gehen. Andere EOS-Fassungen: immer null, also keine Wirkung.
  let lastOhmRejection = null;
  function ohmRejection(doc, kind) {
    if (!needsOhmApproval(doc, ctx.state)) return null;
    let locked;
    try { locked = ctx.gridShare?.isLocked?.() === true; } catch { locked = true; }
    const rejection = ohmPlanRejection(doc, kind, ctx.state, { locked });
    const st = ctx.state;
    if (!rejection) {
      if (st?.optimizer?.eosOhm?.rejected) st.optimizer.eosOhm = { ...st.optimizer.eosOhm, rejected: null };
      lastOhmRejection = null;
      return null;
    }
    const key = `${kind}|${doc?.id}|${rejection.reason}`;
    if (key !== lastOhmRejection) {
      lastOhmRejection = key;
      if (st) {
        st.optimizer = st.optimizer || {};
        st.optimizer.eosOhm = { ...(st.optimizer.eosOhm || {}), rejected: { ...rejection, kind, id: doc?.id ?? null, at: Date.now() } };
      }
      ctx.pushLog?.('eos_ohm_plan_rejected', { ...rejection, kind, id: doc?.id ?? null });
    }
    return rejection;
  }

  let lastPlanThresholdCap = null;
  function publishPlanCaps(caps) {
    const st = ctx.state;
    if (st) {
      st.optimizer = st.optimizer || {};
      st.optimizer.eosPlan = { peakShavingThreshold: caps.peakShavingThreshold === true, detectedAt: Date.now() };
    }
    if (lastPlanThresholdCap !== caps.peakShavingThreshold) {
      if (lastPlanThresholdCap !== null || caps.peakShavingThreshold) {
        ctx.pushLog?.('eos_peak_shaving_threshold_capability', { supported: caps.peakShavingThreshold === true });
      }
      lastPlanThresholdCap = caps.peakShavingThreshold;
    }
  }

  async function pullSchedule({ solution } = {}) {
    const result = await httpRequest('GET', '/v1/energy-management/plan');

    if (!result.ok) {
      return null;
    }

    const plan = result.data;
    if (ohmRejection(plan, 'plan')) return null;
    const ohmPlan = needsOhmApproval(plan, ctx.state) ? ctx.state.optimizer.eosOhm.approved : null;
    // OHMRAKEL42: Eine Akku-Anweisung ohne Modus, Faktor oder Zeitpunkt hieße
    // sonst 0 W oder fiele still weg. Dann lieber keinen Plan.
    if (ohmPlan && (Array.isArray(plan?.instructions) ? plan.instructions : []).some((e) => e?.type === 'FRBCInstruction'
      && (!e.actuator_id || String(e.actuator_id).startsWith('battery'))
      && !(typeof e.operation_mode_id === 'string' && e.operation_mode_id && Number.isFinite(e.operation_mode_factor)
        && typeof e.execution_time === 'string' && Number.isFinite(Date.parse(e.execution_time))))) {
      ctx.pushLog?.('eos_ohm_plan_incomplete', { id: plan?.id ?? null });
      return null;
    }
    // Phase 21 hotfix: EOS v0.3.0 actually returns `instructions`, not the
    // documented `result` array. Accept either for forward/backward compat.
    const entries = Array.isArray(plan?.instructions) ? plan.instructions
                  : Array.isArray(plan?.result)       ? plan.result
                  : null;
    if (!entries) return null;

    // Kennt EOS das Schwellen-Peak-Shaving? Steht nur am Plan, nicht in
    // /v1/config — für Status und Log (eos-capabilities.js).
    publishPlanCaps(detectPlanCapabilities(entries));

    // Pass the plan's validity end so the trailing instruction fills to the
    // real horizon end (15-min cadence) rather than a heuristic gap.
    const planEndTs = (plan && plan.valid_until) ? new Date(plan.valid_until).getTime() : undefined;

    let slots;
    try {
      slots = convertEosPlanToSlots(entries, planningCfg(ctx, getCfg()), planEndTs, { maxGridChargeW: ohmPlan?.maxGridChargeDcW ?? null });
    } catch {
      return null;
    }

    // T-0126 (2026-09-26): a FRBC operation_mode_id carries NO power magnitude,
    // so planActionToPowerW maps EOS 0.4's real battery→grid modes (GRID_SUPPORT_
    // EXPORT, PEAK_SHAVING) to 0 — the plan display read "Halten/0" while the box
    // actually exports (the control path pullGridSetpoints already actuates the
    // export from the SOLUTION, not from the op-mode plan). Attach the net-grid
    // flow from that same solution (dvhubSetpointW = grid_consumption − grid_
    // feedin, AC-side and loss-correct; negative = export, positive = import) as
    // an ADDITIONAL field per slot, joined by timestamp, so a plan display can
    // show the same setpoint the box actuates. `powerW` is deliberately LEFT as
    // the op-mode battery dispatch: it feeds the persisted `battery_power_w`
    // series and the Leitstand "Batterie-Plan" chart, which need battery power,
    // not grid flow (Codex review 2026-09-26). Never throws — a missing solution
    // just leaves gridSetpointW unset and the plan degrades to the op-mode view.
    try {
      // Bereits geholte Lösung (optimizer/index.js) statt eines zweiten Abrufs.
      const sol = solution !== undefined ? solution : await getOptimizationSolution(8 * 24 * 4);
      if (sol && Array.isArray(sol.rows) && sol.rows.length) {
        const netGridByTs = new Map();
        const limitedByTs = new Map(); // nur OHMRAKEL42
        for (const r of sol.rows) {
          const t = new Date(r.ts_utc).getTime();
          if (Number.isFinite(t) && typeof r.dvhubSetpointW === 'number') {
            netGridByTs.set(t, r.dvhubSetpointW);
          }
          if (Number.isFinite(t) && r.limited) limitedByTs.set(t, r);
        }
        for (const s of slots) {
          const sp = netGridByTs.get(s.ts);
          // Net-grid setpoint for the plan display + estimateNetCost. NOT written
          // to powerW (see above) — battery-power consumers must stay untouched.
          if (typeof sp === 'number') s.gridSetpointW = sp;
          // Akku-Anzeige passend zur Kürzung: weniger Netzladen, kein Verkauf.
          const cut = limitedByTs.get(s.ts);
          const cutH = (Number(sol.slotMinutes) / 60) * (cut?.slotFraction ?? 1);
          if (cut && cut.limited.gridChargeCutWh !== 0 && s.powerW > 0 && cutH > 0) {
            s.powerW = cut.gridCharge ? Math.max(0, Math.round(s.powerW - cut.limited.gridChargeCutWh / cutH)) : 0;
          }
          if (cut?.limited.exportCutWh > 0 && s.powerW < 0) s.powerW = 0;
        }
      }
    } catch { /* no solution → op-mode plan only, no gridSetpointW */ }

    return slots;
  }

  /**
   * Fetch EOS' optimization SOLUTION — the optimizer's OUTPUT (predicted SoC
   * trajectory, grid flows, per-slot costs), distinct from pullSchedule() which
   * returns only the dispatch instructions. GET /v1/energy-management/optimization/
   * solution returns an OptimizationSolution with a `solution` DateTimeDataFrame
   * (datetime-keyed rows) + KPI totals.
   *
   * Returns a compact, frontend-ready shape or null when no solution exists
   * (e.g. EOS hasn't optimised yet → HTTP 404). NEVER throws.
   *
   * @param {number} [previewLimit=300]
   * @returns {Promise<null | {
   *   generatedAt: string|null, validFrom: string|null, validUntil: string|null,
   *   slotMinutes: number|null,
   *   kpis: { totalCostsAmt: number|null, totalRevenuesAmt: number|null, totalLossesWh: number|null },
   *   rows: Array<{ ts_utc: string, socPct: number|null, gridConsumptionWh: number|null,
   *                 gridFeedinWh: number|null, costsAmt: number|null, revenueAmt: number|null }>,
   *   truncated: boolean, totalCount: number,
   * }>}
   */
  async function getOptimizationSolution(previewLimit = 300) {
    const res = await httpRequest('GET', '/v1/energy-management/optimization/solution');
    if (!res.ok || !res.data) return null;
    const sol = res.data;
    if (ohmRejection(sol, 'solution')) return null;
    // Freigabe des geprüften Laufs, nur bei OHMRAKEL42 (sonst null): Anteil des
    // ersten Slots, Fahrzeuge, Restwert — stehen nicht in dieser Antwort.
    const ohm = needsOhmApproval(sol, ctx.state) ? ctx.state.optimizer.eosOhm.approved : null;
    const data = sol.solution && sol.solution.data ? sol.solution.data : null;
    if (!data || typeof data !== 'object') return null;
    // EOS' prediction frame (same 15-min time index as the solution) carries the
    // PV/load forecast EOS actually optimised against — surface PV so the card
    // can show "what EOS predicts for PV", not just the resulting dispatch.
    const pred = (sol.prediction && sol.prediction.data && typeof sol.prediction.data === 'object')
      ? sol.prediction.data : {};

    // Datetime-keyed rows. Sort by timestamp (object key order is not guaranteed
    // across JSON parses). Derive the battery SoC key dynamically — the device id
    // is 'battery1' but a config-sync variant may register a different prefix; we
    // want the battery's *_soc_factor, never the EV's.
    // Nach Epoche, nicht lexikografisch: mit Offset-Stempeln laege sonst die
    // doppelte Stunde der Zeitumstellung (02:xx+01:00 vor 02:xx+02:00) falsch.
    const epochOf = (key) => { const ms = Date.parse(key); return Number.isFinite(ms) ? ms : Infinity; };
    const tsKeys = Object.keys(data).sort((a, b) => (epochOf(a) - epochOf(b)) || (a < b ? -1 : a > b ? 1 : 0));
    let socKey = null;
    let evSocKey = null;   // nur gesetzt, wenn das E-Auto in EOS angemeldet ist
    let sample = {};
    if (tsKeys.length) {
      // OHMRAKEL42: fehlt die Spalte nur im ersten Slot, gibt es sie trotzdem.
      sample = ohm ? Object.assign({}, ...tsKeys.map((k) => data[k] || {})) : (data[tsKeys[0]] || {});
      socKey = Object.keys(sample).find(k => /_soc_factor$/.test(k) && !/(^|_)ev\d*_/.test(k)) || null;
      evSocKey = Object.keys(sample).find(k => /(^|_)ev\d*_soc_factor$/.test(k)) || null;
    }
    const numOrNull = (v) => (typeof v === 'number' && isFinite(v)) ? v : null;
    // OHMRAKEL42, gleich beim Einlesen (gilt damit für jede spätere Auswertung):
    //  - Ohne Fahrzeug liefert OHM 0 statt keiner Spalte: „kein Auto“ ist null.
    //    Ist das Auto inzwischen abgemeldet, gilt das auch für einen Plan von
    //    davor. Der Anteil ist eine Leistung (nicht Energie) und bleibt auch im
    //    angebrochenen ersten Slot unverändert.
    const ohmNoVehicle = ohm && (!ohm.vehicleIds.length || ctx.state?.optimizer?.eosEv?.register === false);
    //  - Fehlt in einem Slot ein Wert (OHM schickt NaN als null), ist der ganze
    //    Slot unbekannt: keine Regel, kein Autoladen, Etikett „Unbekannt“. Auch
    //    ein Text wie "NaN" ist unbekannt, nie 0. `known` wird unten gelöscht.
    const knownSlot = (r, pr) => !ohm || [
      r.grid_consumption_energy_wh, r.grid_feedin_energy_wh, socKey === null ? null : r[socKey],
      r.genetic_discharge_allowed_factor, r.genetic_ac_charge_factor, r.genetic_dc_charge_factor,
      pr.pvforecast_ac_energy_wh, pr.loadforecast_energy_wh, pr.elec_price_amt_kwh, pr.feed_in_tariff_amt_kwh,
    ].every((v) => numOrNull(v) !== null);
    // OHMs `load_energy_wh` ist die ganze Last: Haus, Auto, Haushaltsgeräte und
    // Netzladen des Akkus (kernel/simulate.py). Daraus folgt das Netzladen.
    // Fehlt ein Teil, ist es unbekannt (null) und zählt beim Kürzen nicht.
    const ohmLoadParts = (r) => {
      const total = numOrNull(r.load_energy_wh);
      // Jedes angemeldete Auto und Gerät muss dabei sein, auch wenn seine Spalte
      // überall fehlt. Sonst sähe sein Verbrauch wie Netzladen aus.
      const keys = new Set([...ohm.vehicleIds, ...(ohm.applianceIds || [])].map((id) => `${id}_energy_wh`));
      for (const k of Object.keys(sample)) if (/^appl_.*_energy_wh$/.test(k)) keys.add(k);
      const others = [...keys].map((k) => numOrNull(r[k]));
      return total === null || others.includes(null) ? null : { total, others: others.reduce((a, b) => a + b, 0) };
    };
    // Planbare Verbraucher (2026-09-26): EOS legt An/Aus-Dispatch je home_appliance
    // als Spalten ins Lösungs-DataFrame (aligned zum 15-min-Zeitindex). Die exakten
    // Spaltennamen sind versionsabhängig; wir sammeln generisch alles Appliance-
    // Bezogene je Slot ein (Prefix appl_ / *appliance*). Fehlt es, bleibt es leer →
    // die Bridge no-opt (sicher). Live gegen echtes EOS zu bestätigen.
    const applianceColKeys = tsKeys.length
      ? Object.keys(data[tsKeys[0]] || {}).filter(k => /^appl_|appliance/i.test(k))
      : [];
    const allRows = tsKeys.map((ts) => {
      const r = data[ts] || {};
      const pr = pred[ts] || {};
      const socFactor = socKey != null ? r[socKey] : undefined;
      const known = knownSlot(r, pr);
      const evKnown = !ohm || (known && evSocKey != null && numOrNull(r[evSocKey]) != null);
      const appliances = {};
      for (const k of applianceColKeys) { const v = numOrNull(r[k]); if (v != null) appliances[k] = v; }
      return {
        ts_utc: new Date(ts).toISOString(),
        appliances: Object.keys(appliances).length ? appliances : null,
        socPct: numOrNull(socFactor) != null ? Math.round(socFactor * 100) : null,
        pvWh: numOrNull(pr.pvforecast_ac_energy_wh),
        loadWh: numOrNull(pr.loadforecast_energy_wh),
        // EOS' electricity price for this slot, €/kWh → ct/kWh. With fixed-tariff
        // operators this is the flat Endkunden-Bezugspreis the optimizer prices
        // grid IMPORT against (e.g. 26.9 ct).
        priceCtKwh: numOrNull(pr.elec_price_amt_kwh) != null ? pr.elec_price_amt_kwh * 100 : null,
        // The spot / feed-in tariff for this slot, €/kWh → ct/kWh — what EOS
        // values grid EXPORT (Einspeisung/Vermarktung) at. Shown next to the
        // import price so the operator sees both sides (buy vs sell) per slot.
        feedInCtKwh: numOrNull(pr.feed_in_tariff_amt_kwh) != null ? pr.feed_in_tariff_amt_kwh * 100 : null,
        gridConsumptionWh: numOrNull(r.grid_consumption_energy_wh),
        gridFeedinWh: numOrNull(r.grid_feedin_energy_wh),
        costsAmt: numOrNull(r.costs_amt),
        revenueAmt: numOrNull(r.revenue_amt),
        // Raw genetic intent factors — used below to classify the slot's
        // Zeitplan lever; not surfaced directly.
        // E-Auto (optimizer.eosOptimizeEv): Anteil an der max. Ladeleistung und
        // SoC des Fahrzeugs. null, wenn EOS kein Fahrzeug plant.
        evChargeFactor: ohmNoVehicle || !evKnown ? null : numOrNull(r.genetic_ev_charge_factor),
        evSocPct: !ohmNoVehicle && evSocKey != null && numOrNull(r[evSocKey]) != null ? Math.round(r[evSocKey] * 100) : null,
        ...(ohm ? { known, _parts: ohmLoadParts(r) } : {}),
        _dischargeAllowedFactor: known ? numOrNull(r.genetic_discharge_allowed_factor) : null,
        _dcChargeFactor: numOrNull(r.genetic_dc_charge_factor),
        _acChargeFactor: known ? numOrNull(r.genetic_ac_charge_factor) : null,
      };
    });

    // WS1 (2026-05-30): translate each EOS slot into the DVhub Victron grid
    // setpoint it *would* command — display only, no write path. Convention
    // (schedule-eval gridSetpointW / Victron ESS register 2700): positive =
    // draw FROM grid (import/charge), negative = feed INTO grid (export/
    // discharge), 0 = hold/self-consumption. Net grid power for the slot =
    // (import − feed-in) energy / slot-hours. slotMinutes computed below, so
    // derive hours per row from the global slot length once known.
    const slotMinutesForSetpoint = (() => {
      if (allRows.length >= 2) {
        const d = new Date(tsKeys[1]).getTime() - new Date(tsKeys[0]).getTime();
        if (Number.isFinite(d) && d > 0) return Math.round(d / 60000);
      }
      // Review 2026-06-10 (B8): a single-row solution has no derivable slot
      // length — guessing 15 min turned a 1h slot's Wh into a 4×-too-large
      // setpoint. Return null → slotHours 0 → dvhubSetpointW stays null and
      // the slot is not actuated (safe skip instead of a wrong write).
      return null;
    })();
    const slotHoursForSetpoint = slotMinutesForSetpoint / 60;
    // Nach gekürztem Netzladen fehlt dem Akku Energie, mit der EOS weiterrechnet.
    // Bis zum nächsten geprüften Lauf (er startet mit dem echten Ladestand) ist
    // der geplante Ladestand deshalb unbekannt, und DVhub verkauft nichts: sonst
    // ginge Strom ins Netz, den EOS fürs Haus vorgesehen hat. EOS' eigener Wert
    // bleibt nur für „Ladestand weicht ab, neu planen“ (eos-replan-triggers.js).
    const dropBatterySale = (row, share) => {
      row.eosSocPct = row.socPct;
      row.socPct = null;
      row.noExport = true;
      if (!row.known || share === null || !(slotHoursForSetpoint > 0)) return;
      const pvSurplusWh = Math.max(0, row.pvWh - row.loadWh) * share;
      const cutWh = row.gridFeedinWh - pvSurplusWh;
      if (!(cutWh > slotHoursForSetpoint * share)) return; // unter 1 W
      row.gridFeedinWh = pvSurplusWh;
      row.limited = { evCutWh: 0, gridChargeCutWh: 0, unresolvedWh: 0, exportCutWh: cutWh };
    };
    const applyOhmLimit = (row, share) => {
      // Slotlänge oder Anteil des ersten Slots unbekannt: Der Slot bekommt
      // ohnehin keine Regel, und das Auto lädt nicht.
      if (share === null || !(slotHoursForSetpoint > 0)) { row.evChargeFactor = null; row.evLimitW = 0; return; }
      if (ohmLimitW === null) {
        // Grenze unbekannt: Ob das Auto passt, lässt sich nicht prüfen, es lädt
        // nicht. Auch kein Netzladen: Sein fester Sollwert enthielte das Auto,
        // der Strom ginge in den Akku.
        const charging = row._acChargeFactor > 0;
        if (charging) row._acChargeFactor = 0;
        row.evChargeFactor = null;
        row.evLimitW = 0;
        row.limited = { exportCutWh: 0, ...row.limited, limitW: ohmLimitW, evCutWh: null, gridChargeCutWh: charging ? null : 0, unresolvedWh: 0 };
        return;
      }
      if (!row.known) return; // ohnehin ohne Regel und ohne Autoladen
      const hours = slotHoursForSetpoint * share;
      const gridChargeWh = row._acChargeFactor > 0 && row._parts
        ? Math.max(0, row._parts.total - row._parts.others - row.loadWh * share) : 0;
      const cut = limitOhmSlot({
        importWh: row.gridConsumptionWh, gridChargeWh, evFactor: row.evChargeFactor, ev: ohmEv, hours, limitW: ohmLimitW,
      });
      if (!cut) return;
      // Anteil des Netzladens unbekannt und immer noch darüber: gar kein Netzladen.
      const chargeUnknown = row._acChargeFactor > 0 && !row._parts && cut.unresolvedWh > 0;
      row.evLimitW = cut.evLimitW;
      row.limited = {
        ...row.limited, limitW: ohmLimitW, plannedImportWh: row.gridConsumptionWh, plannedEvFactor: row.evChargeFactor,
        evCutWh: cut.evCutWh, gridChargeCutWh: chargeUnknown ? null : cut.gridChargeCutWh, unresolvedWh: cut.unresolvedWh,
      };
      row.gridConsumptionWh = cut.importWh;
      row.evChargeFactor = cut.evFactor;
      // Kein Netzladen übrig: Der Slot hält den Akku (oder gibt ihn frei), statt
      // mit festem Sollwert weiterzuladen.
      if (chargeUnknown || (gridChargeWh > 0 && !(cut.gridChargeLeftWh > 0))) row._acChargeFactor = 0;
    };
    // OHMRAKEL42 rechnet im angebrochenen ersten Slot nur mit der Restzeit:
    // Seine Netzflüsse gelten für first_slot_fraction des Slots, PV und Last in
    // `prediction` dagegen für den ganzen. Passt der erste Slot nicht zum
    // geprüften Lauf, ist der Anteil unbekannt (null → kein Sollwert).
    const flowShare = (index) => {
      if (!ohm || index > 0) return 1;
      return new Date(tsKeys[0]).getTime() === ohm.startMs ? ohm.firstSlotFraction : null;
    };
    // WS-EOS (2026-06-01): translate each EOS slot into the DVhub Zeitplan lever
    // it would command — display only, no write path. The operator validates
    // "macht EOS in der Vorhersage die richtigen Sachen?" by reading the per-slot
    // action in the EOS-Übersicht. Levers mirror the kleine Börsenautomatik:
    // dcExportMode (PV- / PV+Akku-Einspeisung) and gridSetpointW (Halten).
    const cfg = planningCfg(ctx, (typeof getCfg === 'function' ? getCfg() : null) || {});
    const bufferW = Number(cfg?.dcExportMode?.bufferW) || 100;
    const connectionLimitW = getPowerLimits(cfg).limits.inverterMaxPowerW;
    // Resolve the preview AC cap along the SAME chain EOS uses for its battery
    // power (maxDischargeW || maxChargeW), then fall back to the physical
    // inverter ceiling (connectionLimitW) instead of a hardcoded 16 kW. A
    // hardcoded default would show a stale "Akku 16000" after a power upgrade
    // (2026-07-19) and mislead customers whose limit differs — the number must
    // always track the operator's configured/physical limit, never a magic W.
    const akkuAcLimitW = Number(cfg?.optimizer?.akkuAcLimitW)
      || Number(cfg?.optimizer?.maxDischargeW)
      || Number(cfg?.optimizer?.maxChargeW)
      || connectionLimitW;
    // OHMRAKEL42: wirksame Netzbezugsgrenze und das Auto, mit dem EOS gerechnet hat.
    const ohmLimitW = ohm ? ohmImportLimitW(ctx, cfg, ohm) : null;
    const evBc = ohm?.vehicle ? resolveEvccBridgeConfig(cfg) : null;
    const ohmEv = evBc ? {
      maxW: ohm.vehicle.maxW, rates: ohm.vehicle.rates,
      execW: (rate) => powerToCurrentA(rate * evBc.maxChargeW, evBc) * evBc.voltageV * evBc.phases,
    } : null;
    let batteryShort = false; // ab hier fehlt dem Akku gekürzte Netzladung
    for (const [rowIndex, row] of allRows.entries()) {
      const share = flowShare(rowIndex);
      if (share !== 1) row.slotFraction = share; // nur OHMRAKEL42
      // Vor allem anderen auf die Grenze kürzen: Sollwert, Halten, Etikett, Regeln
      // und die evcc-Brücke nutzen danach dieselben Werte (eos-ohmrakel.js).
      if (ohm) {
        if (batteryShort) dropBatterySale(row, share);
        applyOhmLimit(row, share);
        // null = Netzladen entfällt, Menge unbekannt
        if (row.limited && row.limited.gridChargeCutWh !== 0) batteryShort = true;
      }
      const imp = row.gridConsumptionWh;
      const exp = row.gridFeedinWh;
      // Keep the raw net-grid setpoint for the existing display column.
      // OHMRAKEL42: Alle Werte des Slots müssen da sein, ein fehlender ist nicht 0.
      const flowsKnown = ohm ? (row.known && share != null) : (imp != null || exp != null);
      row.dvhubSetpointW =
        flowsKnown && slotHoursForSetpoint > 0
          ? Math.round(((Number(imp) || 0) - (Number(exp) || 0)) / (slotHoursForSetpoint * (share ?? 1)))
          : null;
      // Akku halten: EOS verbietet das Entladen und laedt nicht aus dem Netz.
      // Dann soll die Last (Haus + E-Auto) aus dem Netz kommen, der Akku bleibt
      // stehen. null = die Loesung sagt dazu nichts (keine Faktoren).
      row.batteryHold = row._dischargeAllowedFactor == null
        ? null
        : row._dischargeAllowedFactor === 0 && !(Number(row._acChargeFactor) > 0);
      // Wh → W for the slot, then classify into a Zeitplan lever.
      const h = slotHoursForSetpoint > 0 ? slotHoursForSetpoint : 0.25;
      const action = classifyEosSlotAction({
        pvW: (Number(row.pvWh) || 0) / h,
        feedinW: (Number(exp) || 0) / (h * (share ?? 1)),
        loadW: (Number(row.loadWh) || 0) / h, // enables the "Akku lädt + Überschuss" label
        importW: (Number(imp) || 0) / (h * (share ?? 1)),
        dischargeAllowed: (row._dischargeAllowedFactor || 0) > 0,
        dcChargeFactor: row._dcChargeFactor || 0,
        socPct: row.socPct,
        stopSocPct: null, // forecast preview — runtime applies the live floor
        bufferW, akkuAcLimitW, connectionLimitW,
        // Echtes Halten bekommt ein eigenes Etikett („Akku halten (Netz deckt
        // Last)“) statt „Netzbezug“ — unterscheidbar vom Eigenverbrauch.
        batteryHold: row.batteryHold === true
      });
      row.zeitplanAction = action.action;
      row.zeitplanLabel = action.label;
      row.zeitplanTarget = action.target;
      row.zeitplanBatteryExportW = action.batteryExportW;
      row.zeitplanGridSetpointW = action.gridSetpointW;
      // EOS laedt in diesem Slot aus dem Netz (nur moeglich, wenn DVhub es EOS
      // erlaubt hat: max_ac_charge_power_w > 0, siehe eos-config-sync).
      row.gridCharge = Number(row._acChargeFactor) > 0;
      if (row.gridCharge && Number(row.dvhubSetpointW) > 300) {
        row.zeitplanAction = 'grid_charge';
        row.zeitplanLabel = 'Akku lädt aus dem Netz';
        row.zeitplanTarget = 'gridSetpointW';
        row.zeitplanBatteryExportW = 0;
        row.zeitplanGridSetpointW = Math.round(Number(row.dvhubSetpointW));
      }
      if (row.noExport && !(row.batteryHold === true) && Number(exp) > 0) {
        Object.assign(row, { zeitplanAction: 'hold', zeitplanLabel: 'Eigenverbrauch (Verkauf ausgesetzt)', zeitplanBatteryExportW: 0 });
      }
      if (ohm && !(row.known && share != null)) {
        Object.assign(row, {
          zeitplanAction: 'unknown', zeitplanLabel: 'Unbekannt (Wert fehlt in EOS)', zeitplanTarget: null,
          zeitplanBatteryExportW: null, zeitplanGridSetpointW: null,
        });
      }
      delete row.known;
      delete row._parts;
      delete row._dischargeAllowedFactor;
      delete row._dcChargeFactor;
      delete row._acChargeFactor;
    }

    if (ohm) {
      // Ab dem ersten Slot mit gekürztem Auto stimmt EOS' Ladestand nicht mehr.
      const firstCut = allRows.findIndex((row) => row.limited && row.limited.evCutWh !== 0);
      if (firstCut >= 0) for (const row of allRows.slice(firstCut)) row.evSocPct = null;
      publishOhmImportLimit(summarizeOhmImportLimit(allRows, {
        limitW: ohmLimitW, slotMs: slotMinutesForSetpoint * 60_000, vehicle: ohm.vehicleIds.length > 0, solutionId: ohm.solutionId,
      }));
    }

    let slotMinutes = null;
    if (tsKeys.length >= 2) {
      const delta = new Date(tsKeys[1]).getTime() - new Date(tsKeys[0]).getTime();
      if (Number.isFinite(delta) && delta > 0) slotMinutes = Math.round(delta / 60000);
    }

    return {
      generatedAt: sol.generated_at || null,
      validFrom: sol.valid_from || null,
      validUntil: sol.valid_until || null,
      slotMinutes,
      kpis: {
        totalCostsAmt: numOrNull(sol.total_costs_amt),
        totalRevenuesAmt: numOrNull(sol.total_revenues_amt),
        totalLossesWh: numOrNull(sol.total_losses_energy_wh),
      },
      // M17: Wert, mit dem EOS die am Planende noch gespeicherte Akku-Energie
      // bewertet (ct/kWh) — aus EOS' eigenem terminal_value (Terminal-Wert-Kurve
      // bzw. Gutschrift), nicht aus einer DVhub-Preisannahme. Beantwortet „warum
      // hält EOS den Akku?". null/available:false, wenn EOS keinen Terminalwert
      // liefert (z. B. Lösung ohne Akku).
      terminalValue: ohm ? ohm.terminalValue : deriveTerminalValue(sol.terminal_value),
      ...(ohm ? { planner: 'ohmrakel42', solutionId: ohm.solutionId } : {}),
      rows: allRows.slice(0, previewLimit),
      truncated: allRows.length > previewLimit,
      totalCount: allRows.length,
    };
  }

  /**
   * T-0118 (2026-06-06): build GRID-SETPOINT control slots directly from EOS'
   * optimization SOLUTION (its own predicted per-slot grid flows), NOT from the
   * FRBC plan instructions. The plan's op-mode strings (PEAK_SHAVING /
   * grid_support_export / NON_EXPORT) carry no power magnitude, so the
   * plan→power converter (convertEosPlanToSlots) maps EOS' real battery→grid
   * export to 0 — DVhub silently dropped the entire arbitrage plan. The solution
   * row's (grid_consumption − grid_feedin) energy IS the net grid EOS decided
   * for that slot, already AC-side and loss-correct (= row.dvhubSetpointW, the
   * same value the EOS inspector shows): positive = import, negative = export.
   *
   * Operator policy (2026-06-06): EOS owns the full economic decision (peak
   * export, self-consumption holds, AND deliberate cheap emptying before a
   * curtailment window to free room for otherwise-curtailed PV). We therefore
   * ACTUATE only its deliberate EXPORTs and leave everything else to the plant's
   * safe self-consumption default:
   *   • Emit a rule for every genuine EXPORT slot, split by lever (T-0124b):
   *       – pure PV-surplus feed-in (B=0) → lever 'dcExportMode' (live PV drives
   *         gridSetpointW = -(PV−buffer) every cycle, like the manual "100 %
   *         Einspeisung" checkbox — the real PV sets the setpoint, no static value).
   *       – deliberate battery export (B>0, e.g. the evening dump) → lever
   *         'gridSetpointW' with the closed-loop (B + live PV on top, reg-2704 cap).
   *     Import / self-consumption / PV-charge slots are still skipped → plant
   *     default.
   *   • Netzladen (2026-10-06): plant EOS das Laden aus dem Netz UND ist es
   *     erlaubt (isGridChargeLicensed), wird der geplante Netzbezug als
   *     positiver Sollwert gestellt ('eos_grid_charge'). Ohne Erlaubnis bleibt
   *     es dabei: nie ein positiver Sollwert.
   *   • Hard guard — never export at a negative feed-in price (curtail instead +
   *     keep the §51 Förder hours). EOS already curtails internally; this is
   *     defense in depth at the actuation edge.
   *
   * @param {number} [bandW=300] |net grid| ≤ this ⇒ self-consumption ⇒ no rule
   * @param {{solution?: object|null, planSlots?: Array|null}} [opts] bereits geholte
   *   Lösung (spart einen Abruf); planSlots = pullSchedule() desselben Laufs —
   *   daraus kommt die Schwelle (peakShavingThresholdW) für Halte-/Ladeslots.
   * @returns {Promise<Array<{ts:number,endTs:number,powerW:number,planAction:string,confidence:number}>|null>}
   */
  async function pullGridSetpoints(bandW = 300, { solution, planSlots = null } = {}) {
    // Cover the full EOS horizon (≤8 days of 15-min slots) — no tail truncation.
    // Bereits geholte Lösung (optimizer/index.js) statt eines zweiten Abrufs.
    const sol = solution !== undefined ? solution : await getOptimizationSolution(8 * 24 * 4);
    if (!sol || !Array.isArray(sol.rows) || sol.rows.length === 0) return null;
    const slotMin = Number(sol.slotMinutes) > 0 ? Number(sol.slotMinutes) : 15;
    const slotMs = slotMin * 60 * 1000;
    const slotH = slotMin / 60;
    // T-0121: only ACTUATE rules within a horizon. The plan covers days, but rules
    // for slots >horizon out get recomputed at the next (hourly) run as conditions
    // change — emitting them now just churns hundreds of rules. Default 12 h.
    const acfg = (typeof getCfg === 'function' ? getCfg() : null) || {};
    const horizonH = Number(acfg.optimizer?.ruleHorizonHours) > 0 ? Number(acfg.optimizer.ruleHorizonHours) : 12;
    const horizonCutoff = Date.now() + horizonH * 3600 * 1000;
    // E-Auto-Frist (DVhub 1.0.10, eos-forecast-bridge extendForEvDeadline):
    // Reicht der Steuerzeitraum des Plans bis zur Abfahrt in geschätzte
    // Preise, kommen aus diesen Slots keine Akku-Regeln — bis sie dran sind,
    // hat EOS mit echten Preisen neu gerechnet. Das Laden des Autos selbst
    // (eos-evcc-bridge) folgt weiter dem Plan.
    // Grenze gehört zum Plan (generated_at), nicht zum Prozess (Codex 8ecb4fa9,
    // Gesamtprüfung 1.0.10): estimatedPriceCutoffMs.
    const estimatedFromMs = estimatedPriceCutoffMs(sol, ctx.state?.optimizer || {}, Date.now(), { target: eosTargetKey(acfg) });
    // Schwellen-Peak-Shaving (EOS-PR D): die Schwelle steht an den Akku-
    // Instruktionen des Plans, nicht in der Lösung. Gilt für Slots, in denen
    // der Plan den Akku hält (Halten, Netzladen) — dort deckt der Akku den
    // Bezug über der Schwelle (schedule-eval → ctx.batteryAssist). Ohne Feld
    // (Vanilla v0.4.0rc3) bleibt alles wie bisher.
    const thresholdAt = planThresholdLookup(planSlots);
    const withThreshold = (slot) => {
      const w = thresholdAt(slot.ts);
      return w == null ? slot : { ...slot, peakShavingThresholdW: w };
    };
    const out = [];
    for (let ri = 0; ri < sol.rows.length; ri++) {
      const r = sol.rows[ri];
      const ts = new Date(r.ts_utc).getTime();
      if (!Number.isFinite(ts)) continue;
      if (ts > horizonCutoff) continue; // beyond the actuation horizon — recomputed next run
      if (Number.isFinite(estimatedFromMs) && ts >= estimatedFromMs) continue; // geschätzte Preise
      const gridW = (typeof r.dvhubSetpointW === 'number') ? r.dvhubSetpointW : null;
      if (gridW === null) continue;
      // Akku halten bei geplantem Netzbezug (Christin 2026-09-23): EOS will den
      // Akku fuer spaeter (z. B. teuren Abendverkauf) aufsparen und die Last —
      // auch das E-Auto — aus dem Netz decken. Ohne Regel macht der Victron
      // Eigenverbrauch und entlaedt den Akku genau dafuer. Kein fester Wert:
      // schedule-eval rechnet jeden Takt Netzbezug = Live-Last − Live-PV − Puffer,
      // der Akku kann so nie aus dem Netz geladen werden.
      if (gridW > bandW) {
        // Netzladen (2026-10-06): EOS laedt den Akku bewusst aus dem Netz. Das
        // plant EOS nur, wenn DVhub es erlaubt hat (isGridChargeLicensed —
        // „Netzladen erlaubt“, bei PV-Anlagen zusaetzlich der MiSpeL-Modus);
        // dieselbe Bedingung gilt hier, damit ein alter Plan nach dem
        // Ausschalten nicht weiterlaedt. Der Sollwert ist der geplante
        // Netzbezug des Slots. §14a begrenzt den Bezug an der Ausfuehrung
        // (schedule-eval), schedule-eval prueft „Netzladen erlaubt“ noch einmal.
        if (r.gridCharge === true && isGridChargeLicensed(acfg)) {
          out.push(withThreshold({
            ts,
            endTs: ts + slotMs,
            lever: 'gridSetpointW',
            powerW: Math.round(gridW),
            planAction: 'eos_grid_charge',
            confidence: EOS_DEFAULT_CONFIDENCE,
          }));
          continue;
        }
        if (acfg.optimizer?.eosGridHoldEnabled === true && r.batteryHold === true) {
          out.push(withThreshold({
            ts,
            endTs: ts + slotMs,
            lever: 'gridSetpointW',
            powerW: gridW,
            closedLoopHold: true,
            evPlanned: Number(r.evChargeFactor) > 0,
            planAction: 'eos_grid_hold',
            confidence: EOS_DEFAULT_CONFIDENCE,
          }));
        }
        continue;
      }
      if (r.noExport === true) continue; // OHMRAKEL42: dem Akku fehlt gekürzte Netzladung
      // Only deliberate EXPORT becomes a forced setpoint. Skip import / hold /
      // self-consumption (gridW ≥ −band) — plant default, and never force charge.
      if (gridW >= -bandW) continue;
      // Hard guard: never export at a negative feed-in price.
      const feedInCt = (typeof r.feedInCtKwh === 'number') ? r.feedInCtKwh : null;
      if (feedInCt !== null && feedInCt < 0) continue;
      // T-0121 closed-loop: split the planned net export into a PV-surplus part
      // (re-derived from LIVE PV every control cycle in schedule-eval) and the
      // battery part B — the deliberate Akku→Netz dump, held from the plan. At
      // the evening peak PV≈0 so B ≈ net export; for a pure-surplus slot B≈0.
      // The precise plan-split is noisy, but the reg-2704 cap (= B) bounds it.
      const pvW = slotH > 0 ? (Number(r.pvWh) || 0) / slotH : 0;
      const loadW = slotH > 0 ? (Number(r.loadWh) || 0) / slotH : 0;
      const pvSurplusW = Math.max(0, pvW - loadW);
      const batteryShareW = Math.max(0, -gridW - pvSurplusW); // -gridW = net export (W)
      if (batteryShareW <= 0) {
        // T-0124b (operator 2026-06-09, supersedes T-0124): a PURE PV-surplus
        // feed-in slot — EOS' forecast PV covers the planned export, no deliberate
        // battery share. Actuate it via the dcExportMode lever instead of a static
        // setpoint: schedule-eval drives gridSetpointW = -(live PV − buffer) every
        // cycle, so the REAL measured PV sets the setpoint (Christin 2026-06-09:
        // "der echte PV setzt den grid setpoint") — the exact same "100 %
        // Einspeisung" lever the manual Zeitplan checkbox uses. Neg-price pause and
        // the dcExportMode SoC-guard still apply (handled in schedule-eval). No
        // static gridSetpointW → no forecast-vs-live mismatch forcing a drain.
        // T-CURTAIL-CHARGE (Christin 2026-06-25): when EOS ALSO charges the
        // battery in this surplus slot (planned net export < PV surplus), the
        // "100 % Einspeisung" lever must NOT export all live PV — it would export
        // the power EOS wanted to charge with (midday: PV 20 kW, charge 10 kW,
        // export 8 kW → batteryShareW=0 above, yet 10 kW belong to the battery).
        // chargeReserveW = the EOS-planned charge (PV surplus − planned net
        // export); schedule-eval subtracts it from LIVE PV before exporting, so
        // the battery charges and only the real surplus above it is fed in.
        // Below the band it is plan-split noise → 0 (behaviour unchanged).
        const plannedChargeW = pvSurplusW + gridW; // gridW<0 ⇒ = pvSurplus − netExport
        const chargeReserveW = plannedChargeW > bandW ? Math.round(plannedChargeW) : 0;
        // T-LIVESOC-RESERVE (Variante B): carry the plan's SoC target for the END
        // of this slot (= next row's start SoC; akku_soc_pro_stunde is the slot-
        // START SoC). schedule-eval can then re-derive the charge reserve from the
        // LIVE SoC each cycle instead of trusting the plan trajectory — the plan
        // model drifts (2026-06-30, 2026-07-21: export started while the real
        // battery lagged the modelled SoC, full charge 25-45 min late).
        const nextSoc = sol.rows[ri + 1]?.socPct;
        // OHMRAKEL42: unbekannter Ladestand am Slot-Ende → kein Ersatzwert, keine Regel.
        if (sol.planner === 'ohmrakel42' && sol.rows[ri + 1] && !Number.isFinite(nextSoc)) continue;
        const targetSocPct = Number.isFinite(nextSoc) ? nextSoc
          : (Number.isFinite(r.socPct) ? r.socPct : null);
        out.push({
          ts,
          endTs: ts + slotMs,
          lever: 'dcExportMode',
          planAction: 'eos_pv_export',
          confidence: EOS_DEFAULT_CONFIDENCE,
          ...(chargeReserveW > 0 ? { chargeReserveW } : {}),
          ...(targetSocPct != null ? { targetSocPct } : {}),
        });
        continue;
      }
      out.push({
        ts,
        endTs: ts + slotMs,
        lever: 'gridSetpointW',
        powerW: gridW,
        batteryShareW,
        closedLoopExport: true,
        planAction: 'eos_grid_export',
        confidence: EOS_DEFAULT_CONFIDENCE,
      });
    }
    return out;
  }

  /**
   * Check if EOS is reachable and responding.
   *
   * @returns {Promise<boolean>}
   */
  /** Rohantwort von /v1/health ({ ok, data:{status,pid,version} } | { ok:false, error }). */
  function getHealth() {
    return httpRequest('GET', '/v1/health');
  }

  async function isAvailable() {
    // EOS Akkudoktor FastAPI exposes /v1/health (returns {status:"alive",...}).
    const result = await httpRequest('GET', '/v1/health');
    return result.ok;
  }

  /**
   * ems.interval setzen (Lauf-Takt der Energy-Management-Schleife, Sekunden).
   *
   * Gebraucht von der Erstplan-Wache (eos-first-plan.js): nach einem Neustart
   * senkt sie den Takt voruebergehend, damit EOS direkt nach dem Prognose-Push
   * rechnet statt zum naechsten Viertelstunden-Tick, und setzt ihn danach auf
   * den Soll-Wert zurueck.
   *
   * ACHTUNG — nicht mit optimization.interval verwechseln: das ist die
   * SLOT-BREITE (15-min-Raster der Direktvermarktung) und darf hier nie
   * angefasst werden. Hier geht es nur um den Takt, in dem gerechnet wird.
   *
   * @param {number} sec
   * @returns {Promise<{ ok: boolean, error?: string }>}
   */
  async function setEmsIntervalSec(sec) {
    const v = Number(sec);
    if (!Number.isFinite(v) || v <= 0) return { ok: false, error: 'invalid ems interval' };
    // EOS nimmt den Skalarwert als nackten JSON-Body (wie eos-config-sync es
    // fuer die uebrigen Feld-PUTs tut).
    return httpRequest('PUT', '/v1/config/ems/interval', v);
  }

  /**
   * Einen EOS-Lauf anstoßen (POST /v1/optimize) und auf sein Ende warten.
   * `body`: { soc: {<device_id>: 0..100}, start_solution?, start_solution_datetime? }
   * — Geräte, Tarife und Prognosen nimmt EOS aus seiner Konfiguration. Die
   * Antwort ist EOS' eigene GENETIC-Lösung; DVhub liest daraus nur die
   * Startlösung für den nächsten Lauf (eos-run-trigger.js). Plan und Lösung
   * holt wie bisher der Monitor. HTTP 503 heißt: kein Plan (z. B. fehlende
   * Prognosen direkt nach einem EOS-Neustart).
   *
   * @param {object} body
   * @param {number} runTimeoutMs  ein Lauf dauert Minuten bis über eine halbe Stunde
   */
  function triggerOptimization(body, runTimeoutMs) {
    return httpRequest('POST', '/v1/optimize', body, runTimeoutMs);
  }

  return { pushForecast, pullSchedule, pullGridSetpoints, getOptimizationSolution, setEmsIntervalSec, triggerOptimization, isAvailable, getHealth };
}
