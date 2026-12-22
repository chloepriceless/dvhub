// routes-api.js -- HTTP route handlers for ALL API endpoints.
// Extracted from server.js (Phase 5, Plans 01+02).
// Factory pattern: createApiRoutes(ctx) returns { handleRequest }.

import { effectiveInverterCurve } from './services/inverter-efficiency/calibrator.js';
import { createHeavyQueue, SKIPPED as HEAVY_SKIPPED } from './services/heavy-queue.js';
import fs from 'node:fs';
import zlib from 'node:zlib';
import { pipeline } from 'node:stream';
import { STREAM_BUCKET_SECONDS } from './telemetry-store-pg.js';
import http from 'node:http';
import os from 'node:os';
import { isIP } from 'node:net';
import { AsyncLocalStorage } from 'node:async_hooks';
import { isInternalHost, isPrivateOrLoopbackHost, isAllowedOutboundUrl, sameOrigin } from './services/host-address.js';
import { outboundFetch } from './services/outbound-fetch.js';
import path from 'node:path';
import * as crypto from 'node:crypto';
import { PUSH_HEADER as INPUT_PUSH_HEADER, PUSH_FIELDS as INPUT_PUSH_FIELDS, parsePushFields as parseInputPushFields } from './services/input-push.js';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { parseBody, fmtTs, resolveLogLimit, s16, roundCtKwh, gridDirection, MAX_GRID_SETPOINT_W, MAX_MINSOC_PCT, MAX_BATTERY_DISCHARGE_W } from './server-utils.js';
import { effectiveBatteryCostCtKwh, mixedCostCtKwh, slotComparison, configuredModule3Windows } from './user-energy-pricing.js';
import { isSmallMarketAutomationRule, VICTRON_MIN_SOC_FALLBACK_PCT, resolvePlantBattery } from './market-automation-builder.js';
import { isForecastOptimizerRule } from './services/optimizer/schedule-builder.js';
import { adoptWasActiveMarkers } from './schedule-runtime.js';
import { resolveEosProxy } from './services/optimizer/eos-adapter.js';
import { resolveEosMinSocPct } from './services/optimizer/eos-config-sync.js';
import { eosPlanFeedInBasis, controlHorizonMode } from './services/optimizer/eos-forecast-bridge.js';
import { eosSlowRunHint } from './services/optimizer/eos-run-hint.js';
import { EOS_FLAVOR, EOS_OHM_UNCLEAR_REASON, isOhmrakel42Answer } from './services/optimizer/eos-capabilities.js';
import { isOhmState, ohmNotice } from './services/optimizer/eos-ohmrakel.js';
import { eosHorizonHint } from './services/optimizer/eos-horizon-hint.js';
import { planControlFor } from './services/optimizer/eos-run-trigger.js';
import { requestEosReplanAfterSave } from './services/optimizer/eos-replan-after-save.js';
import { runtimeInfo } from './runtime-info.js';
import { getEegNegativePriceRule } from './eeg-rules.js';
import { haDiscoveryEntityCount } from './services/mqtt/ha-discovery.js';
import { createPickupSink } from './services/gate/pickup.js';
import { buildDataflow } from './services/dataflow.js';
import { forecastPlants, premiumPlantsKwp } from './services/forecast/effective-pv.js';
import { applyManualControlWrite, setEmergencyStop, applyEvConfigPatch, controlFailureStatus } from './services/control-commands.js';
import { validateSchedulableDevice, loadSchedulableDevices, isSchedulableDevice, allowedEndpointsForKind, DEVICE_KINDS, ENDPOINT_TYPES } from './services/devices/schedulable.js';
import { resolveEvDeparture, parseEvDeparturePatch, summarizeEvPlan, effectiveWeeklyPlan, effectiveLegacyWeeklyPlan, weeklyMigrationNotice, previewEvDeparture, targetSocPct, describeEvOnce } from './services/optimizer/ev-departure.js';
import { effectiveEvMaxChargeW } from './services/optimizer/eos-evcc-bridge.js';

/**
 * E-Auto-Wochenplan in SoC-% (1.0.10): Einmal-Ziel, Max-Ladestand, Standard-
 * Mindestziel in % und was zuletzt als Ziel an EOS ging — für /api/ev und die
 * evcc-Schublade gleich.
 */
function evPlanStatusFields(opt = {}, state = null) {
  return {
    onceMinSocPct: opt.evDepartureOnceMinSocPct ?? null,
    onceTripSocPct: opt.evDepartureOnceTripSocPct ?? null,
    maxSocPct: opt.evMaxSocPct === undefined ? 80 : opt.evMaxSocPct,
    valueMarginCt: opt.evValueMarginCt ?? 1,
    // Allgemeiner Mindest-Ladestand in % (alte Ziele in kWh/km umgerechnet).
    defaultMinSocPct: targetSocPct({
      mode: opt.evTargetMode || 'percent', value: opt.evTargetValue ?? 80,
      capacityWh: Number(opt.evCapacityWh) || 50000, consumptionKwhPer100km: opt.evConsumptionKwhPer100km ?? 18,
    }),
    // EOS kennt die Wertstufen (sonst nur Mindestziel, eos-capabilities.js).
    valueSupported: state?.optimizer?.eos?.evSocValue === true,
    // Zuletzt an EOS: Mindestziel (vorausschauend), Max, Wertstufen, Grund (ev-targets.js).
    targets: state?.optimizer?.evTargets || null,
  };
}
import { resolveEvSocPct, resolveEvPlugged } from './services/optimizer/ev-soc.js';
import { resolveEvArrival } from './services/optimizer/ev-arrival.js';
import { createOpenEvseAdapter, createGoeAdapter, createWattpilotAdapter } from './services/wallbox/adapters.js';
import { WALLBOX_TYPES } from './services/wallbox/types.js';
import { victronWallboxBlocked, VICTRON_WALLBOX_BLOCKED_TEXT } from './services/wallbox/victron-host.js';
import { loadCatalog as loadEvccVehicleCatalog, maskVehicleSettings, mergeVehicleSettings, validateVehicleSettings } from './services/vehicle-evcc/index.js';
import { mobileIntegrationsView } from './services/mobile-link/integrations-view.js';
import { mobileAutomationConfigView, parseMobileAutomationPatch } from './services/mobile-link/automation-view.js';
import { resolvePvStringSources, resolvePvStringGroups, buildPvnodeCsv, normalizeFroniusHost, buildMpptPvnodeCsv, isMpptModule } from './services/pv-strings/index.js';

// Redigierte Sicht auf config.mqtt für die Integrationsseite (2026-09-14):
// alles, was der Verbindung-/Einstellungen-Tab anzeigen darf. Passwort nie —
// nur passwordSet; brokerUrl ohne user:pass (redactUrlCreds).
function mqttConfigView(mqttCfg) {
  const m = mqttCfg && typeof mqttCfg === 'object' ? mqttCfg : {};
  return {
    enabled: m.enabled === true,
    brokerUrl: m.brokerUrl ? redactUrlCreds(m.brokerUrl) : '',
    embedded: !!(m.embeddedBroker && m.embeddedBroker.enabled),
    embeddedPort: Number.isFinite(Number(m.embeddedBroker?.port)) ? Number(m.embeddedBroker.port) : 1883,
    username: m.username || '',
    passwordSet: !!m.password,
    topicPrefix: m.topicPrefix || 'dvhub',
    publishIntervalMs: Number.isFinite(Number(m.publishIntervalMs)) ? Number(m.publishIntervalMs) : 5000,
    clientId: typeof m.clientId === 'string' ? m.clientId : '',
    keepaliveSec: Number.isFinite(Number(m.keepaliveSec)) ? Number(m.keepaliveSec) : null,
    reconnectPeriodMs: Number.isFinite(Number(m.reconnectPeriodMs)) ? Number(m.reconnectPeriodMs) : 5000,
    connectTimeoutMs: Number.isFinite(Number(m.connectTimeoutMs)) ? Number(m.connectTimeoutMs) : 10000,
    rejectUnauthorized: typeof m.rejectUnauthorized === 'boolean' ? m.rejectUnauthorized : true,
    haDiscovery: !!(m.haDiscovery && m.haDiscovery.enabled)
  };
}
import { vollastViertelstunden, extensionFromVollast, countNegativeQuarterSlots } from './eeg-extension.js';
import { buildVictronAlarmsPayload } from './victron-alarms.js';
import { freshGridVoltage } from './services/grid-voltage.js';
import { CLIENT_TYPES as DATENSPENDE_CLIENT_TYPES } from './services/datenspende/client.js';
import { buildWorkerBackedStatusResponse, buildHistoryImportStatusResponse, capVictronPvForDisplay } from './runtime-state.js';
import { buildOptimizerRunPayload } from './telemetry-runtime.js';
import { redactConfig, redactUrlCreds, dropSecretsForChangedTargets, unchangedSecretPaths } from './config-redaction.js';
import { createConfigRoutes } from './routes/config-routes.js';
import { createAdminRoutes } from './routes/admin-routes.js';
import { createNotificationRoutes } from './routes/notification-routes.js';
import { buildSupportBundle, supportBundleFilename } from './services/support-bundle.js';
import { createDefaultConfig, resolveActiveUserEnergyPricingForTimestamp, collectChangedPaths, isManufacturerId } from './config-model.js';
import { PVNODE_PLANS, DEFAULT_PVNODE_PLAN, pvnodePlanFor } from './services/forecast/pvnode-plans.js';
import { normalizeRelayUrl, DEFAULT_RELAY_URL as DEFAULT_MOBILE_RELAY_URL } from './services/mobile-link/agent.js';
import { isSupportTunnelConsentAction, isSupportTunnelWrite, bodyKeyNames, supportTunnelActionKind, SUPPORT_TUNNEL_KIND_LABELS } from './services/support-tunnel-policy.js';
import { SETUP_STEP_LABELS as DATENSPENDE_SETUP_STEP_LABELS, SOURCE_GROUPS as DATENSPENDE_SOURCE_GROUPS, redactSecrets as redactDatenspendeSecrets } from './services/datenspende/index.js';
// Plan 09-06 (D-06): prom-client is the SINGLE QUAL-03 exception for Phase 9.
// Battle-tested Prometheus client (~30KB minified) — preferred over hand-rolling
// the exposition format. No other Phase 9 plan adds dependencies.
import promClient from 'prom-client';
// Plan 09.2-06 (D-12): pg-cursor for the streaming /api/history/raw/export.csv
// endpoint. NOTE: `pg.Cursor` does NOT exist on the default `pg` export — the
// canonical pattern (per node-postgres docs) is to install `pg-cursor` as a
// peer package and import it directly. This is a single-purpose, ~3 KB add
// maintained by the pg team itself; the QUAL-03 "no new npm deps" guideline
// admits an exception here because the alternatives (a) buffer the entire
// result set in memory, defeating T-09.2-DOS-MEM, or (b) re-implement keyset
// pagination with multiple round-trips, hurting throughput.
import Cursor from 'pg-cursor';
// Plan 09.2-08 (D-13/D-24 revised): @dsnp/parquetjs is the pure-JS Parquet
// writer for the streaming /api/history/raw/export.parquet endpoint. The
// originally-planned `apache-arrow` JS package does NOT support Parquet write
// (RESEARCH O-1 — Arrow JS only writes IPC/Feather, not Parquet). @dsnp/parquetjs
// is a maintained fork (LibertyDSNP) of the original parquetjs, has no native
// dependencies, and works on every platform Node runs on (verified on dev x86_64
// + prod x86_64 LXC). The QUAL-03 "no new npm deps" guideline admits an
// exception here for the same reason as pg-cursor (Plan 09.2-06): the
// alternatives are either (a) hand-rolling the Parquet binary format, or
// (b) buffering full result sets and shipping CSV/JSON instead — both worse.
import parquet from '@dsnp/parquetjs';
import { notHaltSuspendedLabels } from './services/emergency-stop/policy.js';
import { peakBillingReport } from './services/peak-shaving/index.js';
import { buildPriceOutlookPayload, publicPriceTail, outlookContiguousEndMs, realPriceCoverage, MIN_REAL_AHEAD_MS } from './services/optimizer/price-outlook.js';
import { fineFrom } from './services/live-minutes.js';

// Plan 09.2-08 (D-13/D-24 revised): single module-scope schema instance for the
// streaming Parquet export. Schema is locked to four columns: ts_utc UTF8,
// series_key UTF8, value DOUBLE optional, unit UTF8 optional. Future column
// additions need a schema bump + version-aware reader; readers must tolerate
// missing optional columns (e.g. `unit`).
//
// Speicher (Autarq 512 MB, 04.12.2026): Der Schreiber behält je Block (row group) Metadaten bis zum Dateiende — mit
// Min/Max-Statistik und Seitenindex wuchs der Speicher um ~25 Byte je Zeile, ein Jahres-Export ließ Node auf der Box
// abschießen. Darum ohne Statistik, ohne Seitenindex und mit großen Blöcken (PARQUET_WRITER_OPTS): gemessen
// 0,5 → 8 Mio. Zeilen nur +3 MB JS-Speicher. Leser (pandas, DuckDB, Polars) brauchen beides nicht.
const PARQUET_SCHEMA = new parquet.ParquetSchema({
  ts_utc:     { type: 'UTF8', statistics: false },
  series_key: { type: 'UTF8', statistics: false },
  value:      { type: 'DOUBLE', optional: true, statistics: false },
  unit:       { type: 'UTF8', optional: true, statistics: false },
});
const PARQUET_WRITER_OPTS = { rowGroupSize: 32768, pageIndex: false };

// Phase 09.2 D-12 — minimal CSV-cell escape. Quotes the cell when it contains
// the separator (`;`), a double-quote, or a newline; embedded quotes are
// doubled per RFC 4180. Numerics are formatted via Number().toFixed() at the
// call-site to bypass locale-dependent toString quirks. Module-scope so future
// streaming exporters (parquet preview, devtools dumps) can reuse it.
export function csvCell(v) {
  if (v == null) return '';
  const s = String(v);
  if (/[;"\r\n]/.test(s)) {
    return '"' + s.replace(/"/g, '""') + '"';
  }
  return s;
}

const execFileAsync = promisify(execFile);

// ── Plan 09-06: Prometheus metrics (D-06 + D-07) ─────────────────────────
// Centralized registry. Default registry collects process metrics (CPU, RSS,
// event loop lag, heap) — required for Pi-tier signal. Prefix dvhub_node_ keeps
// the default series distinct from the application-level dvhub_* series below.
const metricsRegistry = new promClient.Registry();
promClient.collectDefaultMetrics({ register: metricsRegistry, prefix: 'dvhub_node_' });

// Application instruments. Cardinality budget per CONTEXT.md must_haves:
// ≤50 route labels (enforced by ROUTE_LABEL_PATTERNS below), ≤8 methods,
// ≤15 status codes — total ≤ ~6000 distinct series. Pi-acceptable.
export const httpRequestsTotal = new promClient.Counter({
  name: 'dvhub_http_requests_total',
  help: 'Total HTTP requests, partitioned by method, route, status',
  labelNames: ['method', 'route', 'status'],
  registers: [metricsRegistry]
});

export const httpRequestDurationSeconds = new promClient.Histogram({
  name: 'dvhub_http_request_duration_seconds',
  help: 'HTTP request duration in seconds',
  labelNames: ['method', 'route'],
  // Locked buckets per plan must_haves — Pi Tier 1 friendly.
  buckets: [0.005, 0.01, 0.05, 0.1, 0.5, 1, 5],
  registers: [metricsRegistry]
});

export const meterPollDurationSeconds = new promClient.Gauge({
  name: 'dvhub_meter_poll_duration_seconds',
  help: 'Duration of the last successful meter poll',
  registers: [metricsRegistry]
});

export const meterPollErrorsTotal = new promClient.Counter({
  name: 'dvhub_meter_poll_errors_total',
  help: 'Total meter poll errors',
  registers: [metricsRegistry]
});

// T-FREEZE (2026-07-24): 1 solange der Einfrier-Wächter eingefrorene Live-Werte
// sieht (erfolgreiche Reads, aber keine Wertänderung — halb-tote GX-Modbus-Session),
// sonst 0. Der Poll-Fehler-Zähler bleibt bei genau diesem Ausfallbild flach, deshalb
// eine EIGENE Serie für Monitoring/Alerting.
export const telemetryFreezeActive = new promClient.Gauge({
  name: 'dvhub_telemetry_freeze_active',
  help: 'Frozen live telemetry detected by the freeze watchdog (1 = frozen)',
  registers: [metricsRegistry]
});

export const optimizerRunsTotal = new promClient.Counter({
  name: 'dvhub_optimizer_runs_total',
  help: 'Total optimizer runs by result',
  labelNames: ['result'],
  registers: [metricsRegistry]
});

export const forecastAgeSeconds = new promClient.Gauge({
  name: 'dvhub_forecast_age_seconds',
  help: 'Age of the most recent forecast in seconds, by model',
  labelNames: ['model'],
  registers: [metricsRegistry]
});

export const auditLogEntriesTotal = new promClient.Counter({
  name: 'dvhub_audit_log_entries_total',
  help: 'Total audit_log entries written, by event_type (bounded allowlist)',
  labelNames: ['event_type'],
  registers: [metricsRegistry]
});

// Plan 09-06: Allowlist of event_type values that get a dedicated counter
// label. Anything outside the allowlist still hits the ring buffer + audit_log
// — it just doesn't expand the metrics cardinality. Keeps total label count
// bounded (~12 event types × counter = predictable Pi memory footprint).
const AUDIT_LOG_EVENT_ALLOWLIST = new Set([
  'token_rotated', 'token_revoked', 'config_exported',
  'config_persist_error', 'history_import_started', 'history_import_finished',
  'backfill_started', 'backfill_finished', 'vpn_config_uploaded',
  'widget_error', 'uncaught_exception', 'unhandled_rejection'
]);

// Plan 09-06: route label normalization for metrics. Keeps http_requests_total
// cardinality bounded (target ~50 distinct route labels for the whole API
// surface). Maps dynamic-id paths to canonical patterns; falls through to the
// literal pathname for static routes. Add patterns when a new dynamic-id
// route is added.
const ROUTE_LABEL_PATTERNS = [
  [/^\/api\/devices\/[^/]+$/, '/api/devices/:id'],
  [/^\/api\/forecast\/[^/]+$/, '/api/forecast/:id'],
  [/^\/api\/control\/events\/[^/]+$/, '/api/control/events/:id'],
  [/^\/api\/optimizer\/runs\/[^/]+$/, '/api/optimizer/runs/:id'],
];

export function matchRouteLabel(pathname) {
  for (const [re, label] of ROUTE_LABEL_PATTERNS) {
    if (re.test(pathname)) return label;
  }
  return pathname; // static routes — already low cardinality
}

// Helper for instrument call sites that want to gate by allowlist.
export function isAllowedAuditMetricEvent(eventType) {
  return AUDIT_LOG_EVENT_ALLOWLIST.has(eventType);
}

// Re-export the registry for tests that want to render or reset metrics.
export { metricsRegistry };

// Plan 08-05 Task 2: HSTS + tightened CSP.
//   - Strict-Transport-Security: 1 year, includeSubDomains (preload deferred).
//   - script-src: pinned to the swagger-ui-dist@5.11.0 path
//     (no more wildcard unpkg / jsdelivr reach). Leaflet is vendored
//     same-origin under /vendor/leaflet/ (served by 'self', Plan 29-02).
//   - style-src unsafe-inline token removed in Plan 09.1-07 Task 3 (wave 6).
//     All inline style= attrs were stripped from HTML in Plan 08-11; all
//     innerHTML/cssText-injected inline styles in JS were refactored to
//     className-based or .style.property setters in 09.1-07 commits
//     16f321c..0564118 (~42 sites across 7 JS files + api-docs.html).
//   - frame-ancestors 'none', base-uri 'self', form-action 'self',
//     object-src 'none' close CSP-level framing/form/plugin vectors.
//
// Plan 09-09: defence-in-depth header polish.
//
// Cookie policy contract: dvhub does not currently set Set-Cookie. If any future
// endpoint introduces cookies, the cookie MUST include HttpOnly; Secure; SameSite=Strict
// to match the LAN-trust threat model. Search for `Set-Cookie` before adding new
// auth/session paths and ensure these flags are present.
export const SECURITY_HEADERS = {
  'X-Content-Type-Options': 'nosniff',
  'X-Frame-Options': 'DENY',
  'Referrer-Policy': 'no-referrer',
  'Strict-Transport-Security': 'max-age=31536000; includeSubDomains',
  // Plan 09-09: disable sensor APIs the HEMS never uses. accelerometer/gyroscope/
  // magnetometer cover phone-mounted family-tablet defence; camera/microphone/
  // geolocation/payment/usb cover the broader OWASP-Top-10-2025 sensor-API class.
  'Permissions-Policy': 'accelerometer=(), camera=(), geolocation=(), gyroscope=(), magnetometer=(), microphone=(), payment=(), usb=()',
  // Plan 09-09: window.opener isolation. Same-origin only — operator-initiated
  // popouts work, cross-origin tabs cannot reach back into dvhub windows.
  'Cross-Origin-Opener-Policy': 'same-origin',
  // Plan 09-09: block cross-origin embedding of dvhub static assets.
  // (Cross-Origin-Embedder-Policy intentionally NOT added — would break the Leaflet
  // tile fetch and Swagger UI which both pull from CDNs that don't ship CORP headers.)
  'Cross-Origin-Resource-Policy': 'same-origin',
  'Content-Security-Policy': [
    "default-src 'self'",
    // script-src: pinned CDN paths ONLY. swagger-ui-dist@5.11.0 for /api-docs.html.
    // (Leaflet is vendored same-origin under /vendor/leaflet/ — covered by 'self', Plan 29-02.)
    "script-src 'self' https://unpkg.com/swagger-ui-dist@5.11.0/",
    // Plan 09.1-07 Task 3: unsafe-inline token removed after Aurora port stripped
    // all inline style= attrs in HTML (Plan 08-11 phase) AND innerHTML/cssText
    // sites in JS were refactored to className + .style.property setters
    // (Plan 09.1-07 wave 6 commits 16f321c..0564118). Aurora design ships
    // per-page CSS files (dvhub-app.css + family.css + history.css + ...)
    // and one external api-docs.css — all linked, none inline.
    "style-src 'self' https://unpkg.com/swagger-ui-dist@5.11.0/ https://fonts.googleapis.com",
    "font-src 'self' https://fonts.gstatic.com data:",
    "img-src 'self' data: blob: https://dvhub.de https://*.tile.openstreetmap.org",
    "connect-src 'self' https://dvhub.online",
    "frame-ancestors 'none'",
    "base-uri 'self'",
    "form-action 'self'",
    "object-src 'none'"
  ].join('; ')
};

// ── Plan 08-04 / T-0080: control-write sanity bounds ────────────────────
// Moved to server-utils.js (single source of truth) so the applyControlTarget
// chokepoint shares them — EOS/EMHASS/evcc call the chokepoint directly and
// previously bypassed the route's bounds. Imported above for the route's own
// minSoc check; re-exported here for backward-compat with any importer/test.
export { MAX_GRID_SETPOINT_W, MAX_MINSOC_PCT, MAX_BATTERY_DISCHARGE_W };
// /api/telemetry/series cap — (endMs-startMs)/stepMs * seriesCount must stay below this
// to protect the Pi from range-explosion DoS queries. Raised from 50k to 1.5M so
// granular Explorer queries up to 5s × ~17d × 5 keys (or 10s × 30d × 5 keys)
// complete in one round-trip. Larger ranges fall back to chunked day-by-day
// fetches on the client (CSV export path) which never exceed this per request.
// TimescaleDB hypertable + (series_key, ts_utc) index makes 1.5M-row scans
// sub-second on the production Pi.
export const MAX_TELEMETRY_SCAN_SLOTS = 1_500_000;
// Strix H-0003: der nicht gestreamte Weg hält alle Zeilen auf einmal im
// Web-Prozess (192 MiB) — eigene, kleinere Grenze. Er fasst auf
// min(maxResolution, 900) s zusammen, also zählt der Wächter genau diese Fenster.
// Gegenprüfung 8e7bb8ef: 100 000 je Anfrage und höchstens 2 gleichzeitig
// (seriesQueue wie der Strom-Weg) — vorher 200 000 ohne Nebenläufigkeitsgrenze.
export const MAX_TELEMETRY_SERIES_ROWS = 100_000;
// M-3 (Plan 16-03): /api/devices/:id history row cap. 288 = 24h of 5-min
// readings (24 * 60 / 5). Named so the magic number is self-documenting.
export const DEVICE_HISTORY_ROW_LIMIT = 288;
// Pro-Gating (Christin 2026-07-07): die Historie-Zeiträume Woche/Monat/Jahr/Alle
// sind ein Pro-Feature ('history-multiperiod'); nur die Tagesansicht (view=day
// oder fehlend) ist frei. Gilt für /api/history/summary, /api/history/viz/* und
// /api/history/export, sobald ?view= einen dieser Werte trägt.
const HISTORY_PREMIUM_VIEWS = new Set(['week', 'month', 'year', 'all']);
// ── Plan 09-01 (D-03 / D-04): token strength + audit fingerprint ────────
// Locked decisions:
//   D-03: minimum 32 chars AND Shannon entropy ≥ 3.5 bits/char (matches the
//         64-hex-char strength that `rotate` generates via crypto.randomBytes(32)).
//   D-04: audit fingerprint = first 16 hex chars of sha256(token).
//   D-05: apiToken stays OPTIONAL. validateApiTokenStrength MUST only be invoked
//         when a non-empty token is supplied — POST /api/config enforces the
//         optional-empty contract at the call site (see body.apiToken.length > 0
//         guard).
//
// 32 chars at hex = 128 bits — matches what `rotate` generates
// (randomBytes(32).toString('hex') = 64 chars, ~256 bits entropy).
// Shannon entropy floor 3.5 bits/char rejects "aaaaaaaaa..." while accepting
// any random hex/base64 string. Fingerprint = first 16 hex chars of sha256(token)
// (distinct from VPN-config 16-hex pattern from 08-02 — same convention).
export const MIN_API_TOKEN_LENGTH = 32;
export const MIN_API_TOKEN_ENTROPY_BITS_PER_CHAR = 3.5;
export const TOKEN_FINGERPRINT_HEX_CHARS = 16;

export function tokenFingerprint(token) {
  if (!token || typeof token !== 'string') return null;
  return crypto.createHash('sha256').update(token).digest('hex').slice(0, TOKEN_FINGERPRINT_HEX_CHARS);
}

export function shannonEntropyBitsPerChar(s) {
  if (!s || typeof s !== 'string') return 0;
  const counts = new Map();
  for (const ch of s) counts.set(ch, (counts.get(ch) || 0) + 1);
  const len = s.length;
  let h = 0;
  for (const c of counts.values()) {
    const p = c / len;
    h -= p * Math.log2(p);
  }
  return h;
}

// Plan 09-01 (D-03 + D-05): validate ONLY when a non-empty token is supplied.
// Empty string / undefined → caller must NOT invoke this. The optional-token
// contract is enforced at the call site (POST /api/config).
export function validateApiTokenStrength(token) {
  if (typeof token !== 'string') return { ok: false, error: 'token_not_string' };
  if (token.length < MIN_API_TOKEN_LENGTH) return { ok: false, error: 'token_too_short' };
  if (shannonEntropyBitsPerChar(token) < MIN_API_TOKEN_ENTROPY_BITS_PER_CHAR) {
    return { ok: false, error: 'token_low_entropy' };
  }
  return { ok: true };
}

// ── Plan 08-04 Task 2 Step 5: Host / CORS / trustProxy helpers ──────────
// Kept as pure free functions (no closure over ctx) so server.js can reuse
// them from the request-entry middleware before routes.handleRequest runs.

// Derive the authoritative request host. X-Forwarded-Host is ONLY honoured
// when the operator explicitly opted in via cfg.trustProxy=true — otherwise a
// LAN client could spoof the Host downstream of nothing.
export function getRequestHost(req, cfg) {
  const trustProxy = cfg && cfg.trustProxy === true;
  const raw = trustProxy
    ? String(req.headers['x-forwarded-host'] || req.headers.host || '')
    : String(req.headers.host || '');
  return raw.toLowerCase();
}

// Kommt der Aufruf von der eigenen Oberfläche? Die Herkunft (Origin) muss auf
// denselben Namen und Port zeigen wie der Aufruf selbst (Host). Hinter einem
// Proxy zählt auch der weitergereichte Name — eine fremde Webseite kann
// X-Forwarded-Host nicht setzen, ohne dass der Browser vorher nachfragt.
export function isOwnOrigin(originHeader, req) {
  let originHost;
  try { originHost = new URL(String(originHeader)).host.toLowerCase(); } catch { return false; }
  if (!originHost) return false;
  const first = (v) => String(v || '').split(',')[0].trim().toLowerCase();
  // Standard-Ports lässt der Browser in Origin weg, ein Proxy im Host nicht immer.
  const bare = (h) => h.replace(/:(80|443)$/, '');
  return [first(req.headers?.host), first(req.headers?.['x-forwarded-host'])]
    .filter(Boolean)
    .some((h) => h === originHost || bare(h) === bare(originHost));
}

// Datum für Export-Dateinamen im Ortsdatum der Anlage (YYYY-MM-DD), nicht in UTC:
// zwischen 00:00 und 02:00 Berliner Zeit trug die Datei sonst das Vortagsdatum.
export function exportDateStamp(timeZone, nowMs = Date.now()) {
  const fmt = (tz) => new Intl.DateTimeFormat('en-CA', { timeZone: tz, year: 'numeric', month: '2-digit', day: '2-digit' }).format(new Date(nowMs));
  try { return fmt(timeZone || 'Europe/Berlin'); } catch { return fmt('Europe/Berlin'); }
}

// Host allowlist check. Empty array = permissive (LAN-dev default). Operators
// on public / reverse-proxy deployments MUST populate cfg.allowedHosts with
// their real FQDN(s) before exposing the service.
export function isHostAllowed(hostVal, cfg) {
  const list = Array.isArray(cfg?.allowedHosts) ? cfg.allowedHosts : [];
  if (list.length === 0) return true;
  const normalized = String(hostVal || '').toLowerCase();
  return list.map((h) => String(h).toLowerCase()).includes(normalized);
}

// ── DNS-Rebinding (Review 2026-10-25) ────────────────────────────────────
// Eine fremde Webseite kann ihren eigenen Namen (attacker.example) auf die IP
// der Box zeigen lassen. Der Browser schickt dann Host = Origin =
// attacker.example — die Seite gilt als „gleiche Herkunft“ und bekäme den
// Heimnetz-Freibrief. Deshalb zählen Freibrief und gleiche Herkunft nur, wenn
// der Host die Box so nennt, wie es kein Angreifer über das öffentliche DNS
// steuern kann:
//   · IP-Adressen (v4/v6, mit/ohne Port) — dahinter steckt keine Namensauflösung
//   · Namen ohne Punkt (dvhub, venus) — nur der eigene Router löst sie auf
//   · Endungen, die es im öffentlichen DNS nicht gibt (siehe unten)
//   · der eigene Rechnername der Box (os.hostname()) und alles aus allowedHosts
// Alles andere (öffentlich klingende Namen) braucht einen Token — ein Reverse-
// Proxy-Nutzer mit Token merkt davon nichts.
//
// Endungen und warum sie sicher sind:
//   localhost, test       RFC 6761 — werden nie im öffentlichen DNS vergeben
//   local                 RFC 6762 — mDNS (Bonjour/Avahi), nur im lokalen Netz
//   home.arpa             RFC 8375 — offiziell für Heimnetze
//   internal              ICANN 2024 — für private Netze reserviert
//   home, corp            ICANN: wegen Namenskollisionen dauerhaft nicht vergeben
//   lan, localdomain      keine TLDs; Standard bei OpenWrt, pfSense, UniFi, Linux
//   fritz.box             AVM FRITZ!Box (der Router beantwortet die Zone selbst)
//   speedport.ip          Telekom Speedport (.ip ist keine TLD)
const LOCAL_HOST_SUFFIXES = [
  'localhost', 'test', 'local', 'home.arpa', 'internal', 'home', 'corp',
  'lan', 'localdomain', 'fritz.box', 'speedport.ip',
];

// "name:port" / "[v6]:port" → { name, ok }. ok=false bei kaputter Form.
function splitHostHeader(hostport) {
  const h = String(hostport || '').trim().toLowerCase();
  if (h.startsWith('[')) {
    const end = h.indexOf(']');
    if (end < 0) return { name: '', ok: false };
    const rest = h.slice(end + 1);
    if (rest && !/^:\d{1,5}$/.test(rest)) return { name: '', ok: false };
    return { name: h.slice(1, end), ok: true, v6: true };
  }
  const colons = (h.match(/:/g) || []).length;
  if (colons === 1) {
    const [name, port] = h.split(':');
    if (!/^\d{1,5}$/.test(port)) return { name: '', ok: false };
    return { name, ok: true };
  }
  if (colons > 1) return { name: h, ok: true, v6: true }; // nackte IPv6 (ungewöhnlich)
  return { name: h, ok: true };
}

// Nennt dieser Host-Wert die Box auf eine Art, die ein Rebinding-Angreifer
// nicht steuern kann? opts.hostname: Rechnername (Tests), Standard os.hostname().
export function isTrustedBoxHost(hostport, cfg, opts = {}) {
  const raw = String(hostport || '').trim().toLowerCase();
  // Ohne Host kein Name, auf den sich ein Rebinding stützen könnte — jeder
  // Browser schickt einen Host.
  if (!raw) return true;
  const { name: parsed, ok, v6 } = splitHostHeader(raw);
  if (!ok || !parsed) return false;
  const allowed = Array.isArray(cfg?.allowedHosts) ? cfg.allowedHosts.map((x) => String(x).trim().toLowerCase()) : [];
  if (allowed.includes(raw) || allowed.includes(parsed)) return true;
  if (v6) return isIP(parsed.split('%')[0]) === 6;
  const name = parsed.endsWith('.') ? parsed.slice(0, -1) : parsed;
  if (!name || name.includes('..')) return false;
  if (isIP(name)) return true;
  if (!name.includes('.')) return true;
  if (LOCAL_HOST_SUFFIXES.some((s) => name === s || name.endsWith(`.${s}`))) return true;
  let own = '';
  try { own = String((opts.hostname || os.hostname)() || '').trim().toLowerCase().replace(/\.$/, ''); } catch { /* kein Name */ }
  if (own && name === own) return true;
  return false;
}

// Alle Namen, unter denen der Aufruf die Box anspricht: der Host-Header und —
// nur bei trustProxy — jeder Eintrag aus X-Forwarded-Host. Alle müssen
// vertrauenswürdig sein (ein weiterer Name kann nur Vertrauen kosten).
export function requestHostNames(req, cfg) {
  const out = [String(req?.headers?.host || '').trim().toLowerCase()];
  if (cfg && cfg.trustProxy === true && req?.headers?.['x-forwarded-host']) {
    for (const h of String(req.headers['x-forwarded-host']).split(',')) {
      const v = h.trim().toLowerCase();
      if (v) out.push(v);
    }
  }
  return out;
}

// CORS origin resolver. Returns the matching allowlist entry (verbatim, to
// preserve case of the configured value) or null — NEVER echoes the request
// Origin header unconditionally.
export function resolveCorsAllowedOrigin(originHeader, cfg) {
  if (!originHeader) return null;
  const list = Array.isArray(cfg?.corsAllowedOrigins) ? cfg.corsAllowedOrigins : [];
  if (list.length === 0) return null;
  return list.includes(originHeader) ? originHeader : null;
}

// Plan 09-03: derive the client IP from a request. When cfg.trustProxy is
// true AND the immediate socket peer is one of cfg.trustedProxyIps,
// the rightmost X-Forwarded-For hop is the real client. Otherwise we
// strictly use the socket address — never trust XFF without explicit opt-in.
//
// Why "rightmost untrusted": XFF accumulates left-to-right (`client, proxy1, proxy2`).
// If `cfg.trustedProxyIps` lists `proxy2` only, we pop trusted hops from the right
// until we hit an untrusted one — that's the real client. This matches the trusted-proxy
// model used by Express, Spring, and Rails when configured with proxy chain length.
//
// Both isLocalNetworkRequest (LAN auth bypass) and getRateLimitKey consume this
// helper so auth and rate-limit can never disagree on who the client is.
let trustProxyMisconfigWarned = false;
export function deriveClientIp(req, cfg) {
  const raw = (req.socket?.remoteAddress || req.connection?.remoteAddress || '').replace(/^::ffff:/, '');
  if (!cfg || cfg.trustProxy !== true) return raw;
  const trustedSet = new Set(Array.isArray(cfg.trustedProxyIps) ? cfg.trustedProxyIps : []);
  if (trustedSet.size === 0) {
    if (!trustProxyMisconfigWarned) {
      // eslint-disable-next-line no-console
      console.warn('[deriveClientIp] cfg.trustProxy=true but cfg.trustedProxyIps is empty — falling back to socket address. Set trustedProxyIps to a list of reverse-proxy IPs.');
      trustProxyMisconfigWarned = true;
    }
    return raw;
  }
  if (!trustedSet.has(raw)) return raw; // direct connection from untrusted source — XFF ignored
  const xff = String(req.headers?.['x-forwarded-for'] || '').trim();
  if (!xff) return raw;
  // Right-to-left scan: pop trusted hops until we find the real client
  const hops = xff.split(',').map((h) => h.trim().replace(/^::ffff:/, '')).filter(Boolean);
  for (let i = hops.length - 1; i >= 0; i--) {
    if (!trustedSet.has(hops[i])) return hops[i];
  }
  // Every hop is in the trusted set — return the leftmost (closest to "client")
  return hops[0] || raw;
}

// Test-only: reset the one-time warning latch so the misconfigured-trust test
// can assert the warning fires. Not part of the public contract.
export function _resetTrustProxyWarnForTesting() {
  trustProxyMisconfigWarned = false;
}

// IPv6-Adresse (auch gekürzt, mit Zone „%eth0“) als acht 16-Bit-Zahlen; null,
// wenn es keine ist. Eingebettete IPv4-Schreibweise (::ffff:1.2.3.4) wird hier
// nicht gebraucht — deriveClientIp entfernt das Präfix vorher.
export function ipv6ToHextets(ip) {
  const str = String(ip || '').toLowerCase().split('%')[0];
  if (!str.includes(':') || str.includes('.')) return null;
  const halves = str.split('::');
  if (halves.length > 2) return null;
  const head = halves[0] ? halves[0].split(':') : [];
  const tail = halves.length === 2 && halves[1] ? halves[1].split(':') : [];
  const missing = 8 - head.length - tail.length;
  if (halves.length === 1 ? missing !== 0 : missing < 1) return null;
  const all = [...head, ...Array(halves.length === 2 ? missing : 0).fill('0'), ...tail];
  const out = all.map((x) => (/^[0-9a-f]{1,4}$/.test(x) ? parseInt(x, 16) : NaN));
  return out.length === 8 && out.every(Number.isInteger) ? out : null;
}

/** Stimmen die ersten `bits` Bits zweier IPv6-Adressen (als Hextets) überein? */
export function ipv6PrefixEqual(a, b, bits) {
  for (let i = 0, left = bits; left > 0; i += 1, left -= 16) {
    const mask = left >= 16 ? 0xffff : (0xffff << (16 - left)) & 0xffff;
    if ((a[i] & mask) !== (b[i] & mask)) return false;
  }
  return true;
}

// ── Go-Live-Review 2026-06-10: LAN-trust CIDR matching ──────────────────
// Pure + exported so the security.lanCidrs decision is unit-testable without a
// live socket. IPv4 is matched bit-exact against a.b.c.d/n. IPv6 is matched by
// normalised-prefix (best-effort: full-address match, or /n on a 16-bit hextet
// boundary). Anything unparseable → false (fail-closed: a bad CIDR never widens
// trust). An empty/absent CIDR list is handled by the CALLER (means "use the
// built-in RFC1918 default"), not here.
function ipv4ToInt(ip) {
  const parts = String(ip).split('.');
  if (parts.length !== 4) return null;
  let n = 0;
  for (const p of parts) {
    const o = Number(p);
    if (!Number.isInteger(o) || o < 0 || o > 255) return null;
    n = (n * 256) + o;
  }
  return n >>> 0;
}
export function ipMatchesCidr(ip, cidr) {
  const raw = String(ip || '').replace(/^::ffff:/, '');
  const str = String(cidr || '').trim();
  if (!raw || !str) return false;
  const slash = str.indexOf('/');
  const net = slash >= 0 ? str.slice(0, slash) : str;
  const bitsRaw = slash >= 0 ? Number(str.slice(slash + 1)) : null;

  // IPv4 path
  if (raw.indexOf(':') === -1 && net.indexOf(':') === -1) {
    const ipInt = ipv4ToInt(raw);
    const netInt = ipv4ToInt(net);
    if (ipInt === null || netInt === null) return false;
    const bits = bitsRaw === null ? 32 : bitsRaw;
    if (!Number.isInteger(bits) || bits < 0 || bits > 32) return false;
    if (bits === 0) return true;
    const mask = bits === 32 ? 0xffffffff : (~((1 << (32 - bits)) - 1)) >>> 0;
    return (ipInt & mask) === (netInt & mask);
  }

  // IPv6 best-effort: exact match, or hextet-boundary prefix match.
  const norm = (s) => String(s).toLowerCase().replace(/^::ffff:/, '');
  const a = norm(raw);
  const b = norm(net);
  if (bitsRaw === null) return a === b;
  if (!Number.isInteger(bitsRaw) || bitsRaw < 0 || bitsRaw > 128) return false;
  if (bitsRaw % 16 !== 0) return a === b; // sub-hextet IPv6 masks unsupported → exact-only
  const hextets = bitsRaw / 16;
  const aPref = a.split(':').slice(0, hextets).join(':');
  const bPref = b.split(':').slice(0, hextets).join(':');
  return aPref !== '' && aPref === bPref;
}

// Compare two semver-ish tags numerically on major.minor.patch. Strips a leading
// `v`, ignores pre-release/build metadata (after `-` / `+`). Returns -1 / 0 / +1.
// Used by /api/admin/update/apply downgrade guard.
export function compareSemverTag(a, b) {
  const parse = (s) => {
    const m = String(s || '').trim().replace(/^v/, '').split(/[-+]/)[0].split('.');
    return [Number(m[0]) || 0, Number(m[1]) || 0, Number(m[2]) || 0];
  };
  const [a0, a1, a2] = parse(a);
  const [b0, b1, b2] = parse(b);
  if (a0 !== b0) return a0 < b0 ? -1 : 1;
  if (a1 !== b1) return a1 < b1 ? -1 : 1;
  if (a2 !== b2) return a2 < b2 ? -1 : 1;
  return 0;
}

// T-0100: universal downgrade guard for the self-update path. Throws on a
// downgrade OR an undeterminable target version (fail-safe — never check out
// blindly), unless allowDowngrade is set. The pre-existing guard only covered an
// explicit stable `targetVersion`; the dev-channel origin/main checkout and the
// stable auto-latest-tag selection had none, so a stale release anchor (origin/main
// far behind the deployed code, or only ancient tags) would silently downgrade a
// site on update. Pure + exported so the decision is unit-testable without git.
export function assertNoDowngrade(targetVersion, currentVersion, { allowDowngrade = false, label = 'target' } = {}) {
  if (allowDowngrade) return;
  if (!targetVersion || !SEMVER_TAG.test(String(targetVersion))) {
    const e = new Error(`update_aborted: could not determine ${label} version`);
    e.code = 'version_undeterminable';
    throw e;
  }
  if (compareSemverTag(String(targetVersion), String(currentVersion || '0.0.0')) < 0) {
    const e = new Error(`downgrade_blocked: ${label} ${targetVersion} < installed ${currentVersion}`);
    e.code = 'downgrade_blocked';
    throw e;
  }
}

// Derive allowed POST /api/config root keys from the canonical default config
// PLUS the well-known live-config sections that are seeded by migrations
// (vpn, https*, tls*, notifications, mqtt, forecast, family, devices, etc.).
// Deep-path validation is plan 08-06's scope — this plan only covers
// root-level strictness so an attacker cannot sneak in `__proto__`-ish keys
// or bogus sections that get persisted and later consumed by unvalidated code.
// /api/admin/update/apply body.version allowlist — blocks shell-metachar payloads
// and random attacker-controlled git refs. Accepts plain semver `1.2.3`, `v1.2.3`,
// with optional pre-release / build metadata suffix (`-rc.1`, `+build.42`).
export const SEMVER_TAG = /^v?\d+\.\d+\.\d+(?:[-+][A-Za-z0-9._-]+)?$/;

// T-COMMIT-PIN: /api/admin/update/apply body.ref allowlist — a gezielt-pinned
// dev-channel commit for beta testers ("install exactly THIS bleeding-edge
// commit"). Strict hex-SHA only (7–40 chars): blocks shell metachars AND git
// arg-injection (a ref starting with `-` could be read as a flag like
// `--upload-pack`). Reachability (`merge-base --is-ancestor … origin/main`) is
// enforced separately at checkout time — same anchor as install.sh --ref — so a
// foreign/orphaned commit can never be checked out even if it is a valid SHA.
export const GIT_SHA_REF = /^[0-9a-f]{7,40}$/i;

// W5.1 (Phase 28-01): shared, defensive self-update tag selector. Callers keep
// fetching the tag list via `git tag --sort=-v:refname` (so the list is already
// ranked highest-first); this pure helper just picks the FIRST line that is a real
// semver RELEASE tag — reusing the canonical SEMVER_TAG guard above — so a stray
// non-semver tag (a CI build tag, a bare numeric ref, `main`, …) can never be the
// selected checkout target. Returns null for an empty / all-junk list (callers
// already handle the no-tag case: `if (!selectedTag) throw …` / install.sh else).
// Pure + exported so the decision is unit-testable without git (see test/tag-select.test.js).
export function selectLatestSemverTag(tagListString) {
  return String(tagListString || '')
    .split('\n')
    .map((s) => s.trim())
    .filter(Boolean)
    .find((t) => SEMVER_TAG.test(t)) || null;
}

// T-UPDATE-ANCHOR (2026-07-03): release-tag candidates for the self-update path
// must be REACHABLE from the release branch (`git tag --merged origin/main`).
// The public repo carries orphaned tags from the pre-cleanup history
// (v0.3.9…v0.4.2 — NOT ancestors of the cleaned main); live observed 2026-07-03:
// the unfiltered `git tag --sort=-v:refname` ranked v0.4.2 first, so a fresh
// stable install landed on months-old code AND update/check reported
// updateAvailable:false (stranded). Falls back to the unfiltered list only when
// origin/main cannot be resolved (nonstandard clone) — better a stale anchor
// than a hard error; the assertNoDowngrade guard still blocks a downgrade.
// Exported for the git-fixture test (test/tag-select.test.js).
export async function listReachableReleaseTags(repoRoot, execFileAsyncImpl = execFileAsync) {
  try {
    return (await execFileAsyncImpl('git', ['tag', '--merged', 'origin/main', '--sort=-v:refname'], { cwd: repoRoot, timeout: 5000 })).stdout;
  } catch {
    try {
      return (await execFileAsyncImpl('git', ['tag', '--sort=-v:refname'], { cwd: repoRoot, timeout: 5000 })).stdout;
    } catch {
      return '';
    }
  }
}
// Rate-limit Map eviction ceiling. Before this was unbounded, so IPv6-rotation
// attackers could pin Node heap. Key normalisation (v4 verbatim, v6 /64 prefix)
// further collapses per-address fan-out.
export const RATE_LIMIT_MAX_KEYS = 5000;

export const ALLOWED_CONFIG_ROOTS = Object.freeze(new Set([
  ...Object.keys(createDefaultConfig()),
  // Migration-seeded / optional sections
  'vpn',
  'httpsPort',
  'tlsCertPath',
  'tlsKeyPath',
  'notifications',
  'mqtt',
  'forecast',
  'family',
  'devices',
  'shelly',
  'teslamate',
  'teslamateCarId',
  'snapshotIntervalSec',
  'integrations',
  'baseUrl',
  // Plan 08-04 Task 2: Host / CORS / trust-proxy allowlist fields added to config
  'allowedHosts',
  'corsAllowedOrigins',
  'trustProxy',
  // Plan 09-03: reverse-proxy IP allowlist consulted by deriveClientIp when
  // trustProxy=true. Without an entry here, POST /api/config rejects the field.
  'trustedProxyIps',
  // Plan 09-01 (D-01): optional token-session TTL knob. Default null (no
  // automatic expiry — LAN-trust appliance model). Reserved for a later
  // user/account phase; no Phase 9 code consumes the value but the field
  // must round-trip through POST /api/config without being stripped.
  'apiTokenSessionTtlMs',
  // Migration metadata + legacy integration roots that live in existing config.json
  // and are echoed back unchanged when the settings UI saves; without these,
  // the strict-root check rejects a normal save with `unknown_config_paths`.
  'configSchemaVersion',
  'influx',
  // T-0113: Support-Tunnel provisioning persists a `support` block
  // ({ localUser, tunnel }) into config.json. The settings UI GETs the whole
  // config and POSTs it back verbatim, so without `support` here EVERY settings
  // save on a provisioned appliance is rejected with unknown_config_paths.
  'support',
  // LLM stack removed 2026-06-13 — existing config.json files still carry the
  // `llm` block and the settings UI round-trips the whole config, so the root
  // must stay allowlisted (legacy echo) or every save is rejected.
  'llm',
  // Prüfung der Systemuhr gegen einen Zeitserver (services/clock-check.js):
  // { enabled, server, warnOffsetMs } — optional, Standard an.
  'clockCheck'
]));

// Meter/inverter manufacturer profiles (2026-06-13). The available manufacturers
// are simply the *.json files in the hersteller/ folder next to config.json —
// the filename (minus .json) is the manufacturer id (operator request: read the
// folder, don't hardcode the list). New makers are added by dropping a profile
// file. D-27: a profile may carry a top-level "label" (display name, e.g.
// "Universal (MQTT-Bridge)" in bridge-mqtt.json) — applyManufacturerProfile
// copies only the known config blocks, so the label never leaks into the
// effective config. Returns [{ value, label }]; falls back to Victron-only if
// the folder can't be read so the dropdown is never empty.
export function listManufacturerProfiles(ctx) {
  // Beta-Gate (2026-07-11): Ein Profil mit "beta": true ist ein instabiler Treiber,
  // dessen Test an echter Hardware noch aussteht (Fronius/Deye/bridge-mqtt). Solche
  // Profile erscheinen im Hersteller-Dropdown NUR im Bleeding-Edge-Kanal
  // (updateChannel='dev') — im Stable-Kanal bleiben sie unsichtbar, damit ein
  // Produktivkunde sie nicht versehentlich auswählt. So bleiben unfertige
  // Komponenten faktisch aus dem Release-Tag, ohne sie physisch aus dem Code/Tag zu
  // entfernen (kein divergierender dev/stable-Code). Ausnahme: ein Beta-Profil, das
  // bereits AKTIV ausgewählt ist, bleibt immer sichtbar — sonst zeigte das Dropdown
  // den tatsächlich gefahrenen Hersteller nicht mehr an und ein Save würde ihn
  // stillschweigend auf einen anderen Wert kippen.
  const rawCfg = (typeof ctx?.getRawCfg === 'function') ? (ctx.getRawCfg() || {}) : {};
  const channel = rawCfg.updateChannel || 'stable';
  const current = (typeof rawCfg.manufacturer === 'string' && rawCfg.manufacturer.trim())
    ? rawCfg.manufacturer.trim() : 'victron';
  const showBeta = channel === 'dev';

  let list;
  try {
    const dir = path.join(path.dirname(ctx.getConfigPath?.() || ''), 'hersteller');
    list = fs.readdirSync(dir)
      // Dotfiles überspringen (.shipped-hashes.json ist KEIN Herstellerprofil).
      .filter((f) => !f.startsWith('.') && f.toLowerCase().endsWith('.json'))
      .map((f) => {
        const id = f.replace(/\.json$/i, '');
        // E1: nur IDs, die loadConfigFile auch lädt (a-z, 0-9, - und _) — sonst böte das Feld eine Datei an, die
        // nach dem Speichern im Zustand „Profil fehlt" endet.
        if (!isManufacturerId(id)) return null;
        let label = id.charAt(0).toUpperCase() + id.slice(1);
        let beta = false;
        try {
          const parsed = JSON.parse(fs.readFileSync(path.join(dir, f), 'utf8'));
          if (typeof parsed?.label === 'string' && parsed.label.trim()) {
            label = parsed.label.trim().slice(0, 64);
          }
          beta = parsed?.beta === true;
        } catch { /* unlesbares Profil → Dateiname-Fallback als Label */ }
        return { value: id, label, beta };
      })
      .filter(Boolean)
      // Beta-Gate: im Stable-Kanal nur das evtl. bereits aktive Beta-Profil zeigen.
      .filter((opt) => !opt.beta || showBeta || opt.value === current);
  } catch { list = []; }
  if (!list.some((x) => x.value === 'victron')) list.unshift({ value: 'victron', label: 'Victron', beta: false });
  return list;
}

// Plan 08-09 Task 2: actor context extracted from a request — feeds the
// audit_log mirror in pushLog (server.js) and the new exec.manual_overrides
// rows. Strips the IPv4-in-IPv6 prefix that node http exposes by default
// (::ffff:192.168.1.5 → 192.168.1.5). Caps free-form fields so an attacker
// can't pump multi-MB User-Agent strings into the audit table.
export function actorContext(req) {
  // Strix T-0001: Aufrufe über den Support-Tunnel (eigener Listener) im
  // Audit-Log als solche erkennbar — sonst stünde dort nur 127.0.0.1.
  const ua = String(req.headers?.['user-agent'] || '');
  return {
    actor_ip: String(req.socket?.remoteAddress || '').replace(/^::ffff:/, ''),
    actor_ua: (req?.dvhubSupportTunnel === true ? `Support-Tunnel | ${ua}` : ua).slice(0, 256),
    actor_session: String(req.headers?.['x-session-id'] || '').slice(0, 64) || null,
  };
}

// Einstellungen, die in den EOS-Plan eingehen. Reine Anzeige-, Takt- und
// Diagnosewerte lösen keinen Sofort-Lauf aus.
// epex.priceOutlook (1.0.11): Preisprognose an/aus ändert Schwanz und Wertgrundlage des E-Autos.
// peakShaving.: EOS plant mit der kleineren Bezugsgrenze und setzt sie als Schwelle in die Regeln (P2) — nach einer
// Änderung neu planen, sonst gilt die alte Schwelle weiter (Codex 0d080d53 P2). Nur die Preise sind reine Anzeige.
const EOS_REPLAN_PREFIXES = ['optimizer.', 'userEnergyPricing.', 'wallbox.', 'forecast.pv.', 'forecast.location.', 'paragraph14a.', 'epex.priceOutlook', 'peakShaving.'];
const EOS_REPLAN_IGNORE = ['optimizer.eosEmsIntervalSec', 'optimizer.eosGeneticGenerations', 'optimizer.eosFitnessCacheMaxEntries',
  'optimizer.eosStartAfterPreviousRun', 'optimizer.ruleHorizonHours', 'optimizer.eosProxy.timeoutMs', 'optimizer.eosFallbackSma',
  'peakShaving.tariff.lpLowEurPerKwYear', 'peakShaving.tariff.apLowCtPerKwh', 'peakShaving.tariff.lpHighEurPerKwYear',
  'peakShaving.tariff.apHighCtPerKwh', 'peakShaving.tariff.lpMonthEurPerKwMonth', 'peakShaving.tariff.apMonthCtPerKwh',
  'peakShaving.releaseHysteresisW', 'peakShaving.minSocPct'];
export function configChangeNeedsEosReplan(changedPaths) {
  if (!Array.isArray(changedPaths)) return false;
  return changedPaths.some((p) => typeof p === 'string'
    && EOS_REPLAN_PREFIXES.some((prefix) => p.startsWith(prefix))
    && !EOS_REPLAN_IGNORE.some((skip) => p === skip || p.startsWith(skip + '.')));
}

// Neuplan nach dem Speichern erst nach dem EOS-Abgleich (eigenes Modul, damit
// auch services/control-commands.js es ohne Zyklus nutzen kann).
export { requestEosReplanAfterSave };

// Fern-Support-Protokoll: welche Konfigurationspfade das Speichern INNERHALB
// einer Tunnel-Anfrage geändert hat (Gegenprüfung e17226cf, P3 — ein Vergleich
// über die ganze Laufzeit der Anfrage rechnete gleichzeitige Änderungen des
// Kunden oder von Hintergrund-Diensten dem Support zu).
const supportAuditStorage = new AsyncLocalStorage();

/** Laufdauer für den Leitstand (state.optimizer.eosRun, eos-run-trigger.js); null ohne Lauf. */
function eosRunStats(run) {
  const num = (v) => (Number.isFinite(Number(v)) && v !== null && v !== undefined ? Number(v) : null);
  if (!run || num(run.lastDurationS) === null) return null;
  return {
    avgDurationS: num(run.avgDurationS), recentRuns: num(run.recentRuns), lastDurationS: num(run.lastDurationS),
    secPerControlHour: num(run.secPerControlHour), avgControlHours: num(run.avgControlHours),
  };
}

/**
 * Hinweis „mit der Preisprognose bis zu ~5 Tage vorausplanen“ samt
 * Laufzeit-Schätzung für dieses Gerät (eos-horizon-hint.js, 1.0.11). Ende der
 * Preisprognose aus dem Dienst, Ende der PV-Prognose aus dem letzten Push.
 */
function horizonHintFor({ state, cfg, priceOutlook, nowMs = Date.now() }) {
  // Wie der Schwanz: ab dem Ende der festen Preise, lückenlos, und nur, wenn
  // die festen Preise mindestens jetzt + 1 h 15 min decken (Codex b1afb66c).
  let outlookEndMs = null;
  try {
    const rows = Array.isArray(state?.epex?.data) ? state.epex.data : [];
    const realEnd = realPriceCoverage(rows
      .filter((r) => Number.isFinite(Number(r?.ts)) && Number.isFinite(Number(r?.ct_kwh)))
      .map((r) => ({ start: new Date(Number(r.ts)).toISOString(), ctKwh: Number(r.ct_kwh) }))).end;
    const outlook = priceOutlook?.current?.(nowMs)?.outlook;
    if (outlook && Number.isFinite(realEnd) && realEnd >= nowMs + MIN_REAL_AHEAD_MS) outlookEndMs = outlookContiguousEndMs(outlook, realEnd);
  } catch { outlookEndMs = null; }
  const pvUntilMs = Date.parse(state?.optimizer?.eosPriceTail?.lookahead?.pvUntil || '');
  try {
    return eosHorizonHint({
      cfg, run: state?.optimizer?.eosRun || null, outlookEndMs,
      pvUntilMs: Number.isFinite(pvUntilMs) ? pvUntilMs : null,
      controlMode: controlHorizonMode(cfg), controlHours: state?.optimizer?.eosControlHorizonH ?? null, nowMs,
    });
  } catch { return null; }
}

export function createApiRoutes(ctx) {
  // Schwere History-Berechnungen in Reihe (services/heavy-queue.js): höchstens 2
  // gleichzeitig, weggeklickte überspringen, gleiche Anfragen nur einmal.
  const historyQueue = createHeavyQueue({ max: 2 });
  // Gestreamte Explorer-Reihen: je Strom nur ein 6-h-Fenster im Speicher,
  // trotzdem höchstens zwei gleichzeitig (DB-Last).
  const seriesQueue = createHeavyQueue({ max: 2 });
  // Eigene Schlange für den nicht gestreamten Weg (Gegenprüfung 7d1196cc):
  // hängende Ströme dürfen die kurze Abfrage (z. B. SoC-Linie im Explorer)
  // nicht blockieren.
  const seriesFlatQueue = createHeavyQueue({ max: 2 });
  // Ein Strom-Client, der 60 s nichts abnimmt, wird getrennt.
  const STREAM_DRAIN_TIMEOUT_MS = 60_000;

  // true bei 'drain', false bei Trennen/Fehler oder nach STREAM_DRAIN_TIMEOUT_MS.
  function waitForDrain(out, res) {
    return new Promise((resolve) => {
      const onDrain = () => done(true);
      const onGone = () => done(false);
      const timer = setTimeout(onGone, STREAM_DRAIN_TIMEOUT_MS);
      function done(ok) {
        clearTimeout(timer);
        out.removeListener?.('drain', onDrain);
        out.removeListener?.('error', onGone);
        res.removeListener?.('close', onGone);
        resolve(ok);
      }
      out.once('drain', onDrain);
      out.once('error', onGone);
      res.once?.('close', onGone);
    });
  }
  async function streamTelemetrySeries(req, res, { keys, start, end, bucketSec }) {
    const gone = () => req.destroyed || res.destroyed || req.socket?.destroyed;
    const iter = ctx.telemetryStore.iterateSeriesBuckets({ seriesKeys: keys, start, end, bucketSec });
    let out = null;
    let total = 0;
    try {
      for await (const rows of iter) {
        if (!out) {
          const gzip = /\bgzip\b/.test(String(req.headers['accept-encoding'] || ''));
          res.writeHead(200, {
            ...SECURITY_HEADERS,
            'content-type': 'application/json; charset=utf-8',
            ...(gzip ? { 'content-encoding': 'gzip', vary: 'Accept-Encoding' } : {}),
          });
          out = gzip ? zlib.createGzip({ level: 4 }) : res;
          if (gzip) out.pipe(res);
          out.write(`{"ok":true,"keys":${JSON.stringify(keys)},"start":${JSON.stringify(start)},"end":${JSON.stringify(end)},"resolution":${bucketSec},"data":[`);
        }
        if (gone()) { await iter.return(); out.destroy?.(); return; }
        let chunk = '';
        for (const row of rows) {
          chunk += (total ? ',' : '') + JSON.stringify(row);
          total += 1;
        }
        // Gegenprüfung 7d1196cc (P1): nicht nur auf 'drain' warten — trennt der
        // Client, kommt es nie, und der Warteschlangen-Platz blieb für immer belegt.
        if (chunk && !out.write(chunk) && !(await waitForDrain(out, res))) {
          await iter.return();
          out.destroy?.();
          if (out !== res) res.destroy?.();
          return;
        }
      }
      if (!out) return json(res, 200, { ok: true, keys, start, end, resolution: bucketSec, total: 0, data: [] });
      out.end(`],"total":${total}}`);
    } catch (e) {
      if (!out) return json(res, 500, { ok: false, error: e.message });
      // Kopf schon gesendet: sauber abschließen, ok wird überschrieben.
      try { out.end(`],"total":${total},"ok":false,"error":${JSON.stringify(e.message)}}`); } catch { /* Verbindung weg */ }
    }
  }
  const vizQueue = createHeavyQueue({ max: 3 });   // Karten sind leichter, die Jahresansicht hat 13
  // Daten- und Konfigordner für den Geräte-Tausch-Export (config-secrets-crypto).
  const migrationDirs = () => ({
    dataDir: process.env.DV_DATA_DIR || (typeof ctx.getAppDir === 'function' ? ctx.getAppDir() : process.cwd()),
    configDir: path.dirname(ctx.getConfigPath?.() || '/etc/dvhub/config.json'),
  });
  const { state, getCfg, pushLog, telemetrySafeWrite, licenseService } = ctx;
  // Abholpuffer hinter dem Schreibtor (VCL-Vertrag v6 D.1 R-T3, services/gate/pickup.js): die Steuerfelder für
  // Loxone/HA gibt das Tor des Prozesses (ctx.gate) bei jeder Abfrage frei — oder liefert „keine Vorgabe“.
  const pickup = createPickupSink({ state, getCfg, getGate: () => ctx.gate });

  // §51a lifetime extension (T-0004): the since-commissioning price scan is
  // a full-history query — cache it; negative-price slots only accrue every
  // 15 min anyway.
  const EEG_EXTENSION_CACHE_MS = 15 * 60 * 1000;
  const eegExtensionCache = { payload: null, at: 0, key: null };

  // ── Admin health payload builder ────────────────────────────────────
  // Plan 09-06 Task 3: every checks[] entry carries additive
  // latencyMs / lastSuccessAt / lastErrorAt fields alongside the existing
  // id / label / ok / detail (QUAL-02 — purely additive, no rename or removal).
  async function adminHealthPayload() {
    // Plan 09-06: helper to compute ISO timestamp from a millisecond epoch.
    // Returns null when the input is falsy / non-finite — keeps payload shape
    // stable across cold-start (no successful sample yet) and post-error states.
    function toIso(ms) {
      if (!ms || !Number.isFinite(Number(ms))) return null;
      try { return new Date(Number(ms)).toISOString(); } catch { return null; }
    }

    const service = {
      enabled: ctx.getServiceActionsEnabled(),
      name: ctx.getServiceName(),
      useSudo: ctx.getServiceUseSudo(),
      status: 'disabled',
      detail: 'Service-Aktionen sind per ENV deaktiviert.'
    };

    // Plan 09-06 Task 3: time the service_actions branch — this is the
    // only adminHealthPayload() check that performs actual async I/O. The
    // other checks read state synchronously, so their latencyMs is 0.
    let serviceLatencyMs = 0;
    let serviceLastSuccessAt = null;
    let serviceLastErrorAt = null;
    if (ctx.getServiceActionsEnabled()) {
      const startNs = process.hrtime.bigint();
      const activeCheck = await ctx.runServiceCommand(['is-active', ctx.getServiceName()]);
      const showCheck = await ctx.runServiceCommand(['show', ctx.getServiceName(), '--property=ActiveState,SubState,UnitFileState', '--value']);
      serviceLatencyMs = Number(process.hrtime.bigint() - startNs) / 1e6;
      service.status = activeCheck.ok ? (activeCheck.stdout || 'unknown') : 'unavailable';
      service.detail = activeCheck.ok ? 'systemctl erreichbar' : activeCheck.error;
      service.show = showCheck.ok ? showCheck.stdout : showCheck.error;
      const checkedAtIso = new Date().toISOString();
      serviceLastSuccessAt = activeCheck.ok ? checkedAtIso : null;
      serviceLastErrorAt = activeCheck.ok ? null : checkedAtIso;
    }

    return {
      ok: true,
      checkedAt: Date.now(),
      app: ctx.getAppVersion(),
      service,
      runtime: {
        // Container oder native Installation + Betriebssystem (runtime-info.js).
        ...runtimeInfo(),
        node: process.version,
        platform: `${process.platform}/${process.arch}`,
        pid: process.pid,
        transport: ctx.getTransportType(),
        uptimeSec: Math.round(process.uptime())
      },
      checks: [
        {
          id: 'config',
          label: 'Config Datei',
          ok: ctx.getLoadedConfig().exists && ctx.getLoadedConfig().valid,
          detail: ctx.getLoadedConfig().exists
            ? (ctx.getLoadedConfig().valid ? `gueltig unter ${ctx.getConfigPath()}` : `ungueltig: ${ctx.getLoadedConfig().parseError}`)
            : `fehlt: ${ctx.getConfigPath()}`,
          // Plan 09-06 Task 3: synchronous state read — zero latency. Config
          // load happens at boot; treat the loaded-config flag as the
          // success marker. No discrete error timestamp is tracked.
          latencyMs: 0,
          lastSuccessAt: (ctx.getLoadedConfig().exists && ctx.getLoadedConfig().valid) ? toIso(Date.now()) : null,
          lastErrorAt: !ctx.getLoadedConfig().valid && ctx.getLoadedConfig().exists ? toIso(Date.now()) : null
        },
        {
          id: 'setup',
          label: 'Setup Status',
          ok: !ctx.getLoadedConfig().needsSetup,
          detail: ctx.getLoadedConfig().needsSetup ? 'Setup noch nicht abgeschlossen' : 'Setup abgeschlossen',
          latencyMs: 0,
          lastSuccessAt: !ctx.getLoadedConfig().needsSetup ? toIso(Date.now()) : null,
          lastErrorAt: null
        },
        {
          id: 'meter',
          label: 'Live Meter Daten',
          ok: state.meter.ok,
          detail: state.meter.ok
            ? `letztes Update ${fmtTs(state.meter.updatedAt)}`
            : (state.meter.error || 'noch keine erfolgreichen Meter-Daten'),
          // Plan 09-06 Task 3: state.meter.updatedAt is the meter-poll wall-clock
          // — used for both lastSuccessAt (when ok=true) and lastErrorAt
          // (when ok=false). State doesn't separately track "last good ts" so
          // this aliases through the polling.js .ok flag.
          latencyMs: 0,
          lastSuccessAt: state.meter.ok ? toIso(state.meter.updatedAt) : null,
          lastErrorAt: state.meter.ok ? null : toIso(state.meter.updatedAt)
        },
        {
          id: 'epex',
          label: 'EPEX Feed',
          ok: !getCfg().epex.enabled || state.epex.ok,
          detail: !getCfg().epex.enabled
            ? 'deaktiviert'
            : state.epex.ok
              ? `letztes Update ${fmtTs(state.epex.updatedAt)}`
              : (state.epex.error || 'noch keine Preisdaten'),
          latencyMs: 0,
          lastSuccessAt: state.epex.ok ? toIso(state.epex.updatedAt) : null,
          lastErrorAt: state.epex.ok ? null : toIso(state.epex.updatedAt)
        },
        {
          id: 'service_actions',
          label: 'Restart Aktion',
          ok: ctx.getServiceActionsEnabled() && service.status !== 'unavailable',
          detail: ctx.getServiceActionsEnabled()
            ? `Service ${ctx.getServiceName()}: ${service.status}`
            : 'per ENV deaktiviert',
          // Plan 09-06 Task 3: this is the only async check — actual elapsed
          // milliseconds of the systemctl exec calls.
          latencyMs: serviceLatencyMs,
          lastSuccessAt: serviceLastSuccessAt,
          lastErrorAt: serviceLastErrorAt
        },
        {
          id: 'telemetry',
          label: 'Interne Historie',
          ok: !getCfg().telemetry?.enabled || state.telemetry.ok,
          detail: !getCfg().telemetry?.enabled
            ? 'deaktiviert'
            : state.telemetry.dbPath
              ? `DB ${state.telemetry.dbPath}, letztes Schreiben ${fmtTs(state.telemetry.lastWriteAt)}`
              : (state.telemetry.lastError || 'noch keine Telemetrie-Initialisierung'),
          latencyMs: 0,
          lastSuccessAt: state.telemetry.ok ? toIso(state.telemetry.lastWriteAt) : null,
          lastErrorAt: state.telemetry.lastError ? toIso(state.telemetry.lastWriteAt || Date.now()) : null
        },
        // Datenbank-Stand (Codex-Review R1): eine gescheiterte Migration lief bisher
        // nur ins Journal, der Status sagte trotzdem „ok“.
        ...(state.telemetry?.migrations ? [{
          id: 'migrations',
          label: 'Datenbank-Stand',
          ok: state.telemetry.migrations.ok,
          detail: state.telemetry.migrations.ok
            ? 'alle Migrationen angewendet'
            : `unvollständig: ${[
              ...(state.telemetry.migrations.failed || []).map((x) => `${x.file} fehlgeschlagen`),
              ...(state.telemetry.migrations.missing || []).filter((f) => !(state.telemetry.migrations.failed || []).some((x) => x.file === f)).map((f) => `${f} fehlt`)
            ].join(', ')}`,
          latencyMs: 0,
          lastSuccessAt: null,
          lastErrorAt: null
        }] : [])
      ]
    };
  }

  // ── Multipart helpers (VPN config upload) ────────────────────────────
  function readRawBody(req, maxBytes) {
    return new Promise((resolve, reject) => {
      const chunks = [];
      let size = 0;
      req.on('data', chunk => {
        size += chunk.length;
        if (size > maxBytes) {
          req.destroy();
          reject(new Error('body too large'));
          return;
        }
        chunks.push(chunk);
      });
      req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
      req.on('error', reject);
    });
  }

  function parseMultipartBody(body, boundary) {
    const parts = [];
    const delimiter = '--' + boundary;
    const sections = body.split(delimiter).slice(1); // skip preamble

    for (const section of sections) {
      if (section.startsWith('--')) break; // end boundary
      const headerEnd = section.indexOf('\r\n\r\n');
      if (headerEnd < 0) continue;
      const headers = section.substring(0, headerEnd);
      const data = section.substring(headerEnd + 4).replace(/\r\n$/, '');

      const nameMatch = headers.match(/name="([^"]+)"/);
      const filenameMatch = headers.match(/filename="([^"]+)"/);

      parts.push({
        name: nameMatch ? nameMatch[1] : null,
        filename: filenameMatch ? filenameMatch[1] : null,
        data
      });
    }
    return parts;
  }

  // ── Response helpers ─────────────────────────────────────────────────
  function json(res, code, payload) {
    const body = JSON.stringify(payload);
    // T-0423: Build-Kennung der Oberfläche (ui-build.js) an jeder JSON-Antwort —
    // die offene Seite erkennt daran im vorhandenen Status-Poll ein Update und
    // lädt neu (public/build-watch.js). Nur ein Hash, nichts Internes.
    const build = typeof ctx.getAppBuild === 'function' ? ctx.getAppBuild() : null;
    res.writeHead(code, {
      ...SECURITY_HEADERS,
      'content-type': 'application/json; charset=utf-8',
      'content-length': Buffer.byteLength(body, 'utf8'),
      ...(build ? { 'x-dvhub-build': build } : {})
    });
    res.end(body);
  }

  function text(res, code, payload) {
    const body = String(payload);
    res.writeHead(code, {
      ...SECURITY_HEADERS,
      'content-type': 'text/plain; charset=utf-8',
      'content-length': Buffer.byteLength(body, 'utf8')
    });
    res.end(body);
  }

  function downloadJson(res, filename, payload) {
    const body = JSON.stringify(payload, null, 2);
    res.writeHead(200, {
      ...SECURITY_HEADERS,
      'content-type': 'application/json; charset=utf-8',
      'content-disposition': `attachment; filename="${filename}"`,
      'content-length': Buffer.byteLength(body, 'utf8')
    });
    res.end(body);
  }

  // H-1 (Plan 16-02): shared body-parse wrapper. parseBody rejects an
  // invalid-JSON body with statusCode=400 and a body-too-large with
  // statusCode=413 (server-utils.js). Without a try/catch the rejection
  // bubbles to an uncaught 500 + a killed socket. readJsonBody turns both
  // cases into a clean, consistent {ok:false,error} JSON response and returns
  // null so the caller can early-return. NOTE: this is the ONE place that
  // emits the {ok:false,error} envelope on a parse failure — sibling handlers
  // keep their existing local response shapes (M-7 envelope normalization is
  // deferred to a later plan).
  async function readJsonBody(req, res) {
    try { return await parseBody(req); }
    catch (e) {
      const status = e.statusCode || 413;
      json(res, status, { ok: false, error: status === 413 ? 'body_too_large' : 'invalid_json_body' });
      return null;
    }
  }

  // H-4 (Plan 16-02): size-bounded JSON read for the EPEX upstream fetch.
  // A bare `await r.json()` on a config-controlled upstream (epex.priceApiUrl)
  // would buffer an arbitrarily large — potentially multi-GB — response into
  // memory and OOM the LXC. EPEX zone/price payloads are tiny; 1 MB is a
  // generous ceiling. Rejects early on the content-length header when present,
  // and otherwise enforces the cap chunk-by-chunk while streaming. The thrown
  // error carries statusCode=502 so the EPEX handlers' existing catch maps it
  // to a clean upstream-error response rather than an uncaught 500.
  const EPEX_MAX_RESPONSE_BYTES = 1024 * 1024; // 1 MB
  // epex.priceApiUrl aus der Config: Name beim Verbinden auflösen und prüfen
  // (services/outbound-fetch.js, wie ntfy; 1.0.10). ctx.outboundFetch für Tests.
  const priceFetch = (...a) => (ctx.outboundFetch || outboundFetch)(...a);
  async function readJsonCapped(r, maxBytes = EPEX_MAX_RESPONSE_BYTES) {
    const cl = Number(r.headers.get('content-length'));
    if (Number.isFinite(cl) && cl > maxBytes) {
      const e = new Error('upstream_response_too_large'); e.statusCode = 502; throw e;
    }
    const reader = r.body.getReader();
    const chunks = []; let total = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.length;
      if (total > maxBytes) {
        try { await reader.cancel(); } catch { /* ignore */ }
        const e = new Error('upstream_response_too_large'); e.statusCode = 502; throw e;
      }
      chunks.push(value);
    }
    return JSON.parse(Buffer.concat(chunks).toString('utf8'));
  }

  // ── Auth / Rate Limiting ─────────────────────────────────────────────
  // Plan 09-03: route LAN-trust decision through deriveClientIp so that, when
  // an operator opts in via cfg.trustProxy=true + cfg.trustedProxyIps, XFF from
  // a known reverse proxy is honoured. Without opt-in, behaviour is unchanged
  // (req.socket.remoteAddress is the sole source of truth — QUAL-02 backward compat).
  // Loopback = the box itself. Always trusted regardless of lanTrust posture
  // (internal calls, on-box kiosk). Under 'strict' this is the ONLY bypass.
  // Strix T-0001: Anfragen über den Support-Tunnel kommen am eigenen Listener
  // ebenfalls von 127.0.0.1 an, sind aber NICHT die Box selbst — sie gelten
  // wie ein Gerät im Heimnetz (isLocalNetworkRequest) und folgen lanTrust.
  function isSupportTunnelRequest(req) {
    return req?.dvhubSupportTunnel === true;
  }
  // Über den Support-Tunnel darf der Fern-Support alles, was zur Reparatur
  // nötig ist (Christin 04.11.2026) — nur Einwilligungen des Kunden erteilt er
  // nicht (Liste: services/support-tunnel-policy.js). Gibt true zurück, wenn
  // schon geantwortet wurde.
  function denySupportConsent(req, res, action) {
    if (!isSupportTunnelRequest(req) || !isSupportTunnelConsentAction(action)) return false;
    pushLog('support_tunnel_consent_denied', { action }, actorContext(req));
    json(res, 403, { ok: false, error: 'support_tunnel_consent_denied', detail: 'Diese Einwilligung erteilt der Kunde selbst, nicht über den Fern-Support. Ausschalten geht.' });
    return true;
  }
  // Fern-Support-Protokoll (Christin 04.11.2026): jede schreibende Aktion über
  // den Tunnel — Route, Feldnamen, geänderte Konfigurationspfade, Ergebnis;
  // nie Werte. Ins Audit-Log (support_tunnel_action, Kennzeichen
  // „Fern-Support“) und in die Liste, die der Kunde sieht
  // (services/support-tunnel.js recordAction, mit Benachrichtigung bei
  // Token-, Kopplungs- und Sicherheitsänderungen). Hängt sich an das Ende
  // der Antwort, damit auch Wege mit eigenem Body-Lesen erfasst sind.
  function trackSupportTunnelWrite(req, res, url) {
    if (!isSupportTunnelRequest(req) || !isSupportTunnelWrite(req.method, url.pathname)) return;
    if (!res || typeof res.end !== 'function' || res.__dvhubSupportAudit) return;
    res.__dvhubSupportAudit = true;
    // Pfade, die ein Speichern während dieser Anfrage geändert hat — auch bei
    // Wegen mit eigenem Speichern (Familien-MQTT, Victron, EEBUS …;
    // Gegenprüfung dca8ac88, P2). Gefüllt von saveAndApplyConfig unten.
    req.dvhubAuditStore = { changedPaths: [] };
    let status = 0;
    const origWriteHead = res.writeHead;
    if (typeof origWriteHead === 'function') {
      res.writeHead = function writeHeadTracked(code, ...rest) { status = Number(code) || status; return origWriteHead.call(this, code, ...rest); };
    }
    const origEnd = res.end;
    let logged = false;
    res.end = function endTracked(...args) {
      if (!logged) {
        logged = true;
        try { logSupportTunnelWrite(req, url, status || Number(res.statusCode) || 0); } catch { /* Protokoll darf die Antwort nie stören */ }
      }
      return origEnd.apply(this, args);
    };
  }
  function logSupportTunnelWrite(req, url, status) {
    let changedPaths = Array.isArray(req.dvhubAuditChanges) ? req.dvhubAuditChanges.filter((x) => typeof x === 'string').slice(0, 200) : null;
    if (!changedPaths && req.dvhubAuditStore?.changedPaths?.length) {
      changedPaths = [...new Set(req.dvhubAuditStore.changedPaths)].slice(0, 200);
    }
    // Zählt, was sich geändert hat — nicht nur der HTTP-Status: der
    // Token-Widerruf ohne Dienst-Aktionen löscht das Token und antwortet 503
    // (Codex-Prüfung release/1.0.9, P2).
    const ok = (status >= 200 && status < 400) || (Array.isArray(changedPaths) && changedPaths.length > 0);
    const kind = ok ? supportTunnelActionKind(url.pathname, { changedPaths: changedPaths || [], migrate: req.dvhubAuditMigrate === true }) : null;
    const query = [...new Set([...url.searchParams.keys()])].slice(0, 20).map((k) => k.slice(0, 64));
    const entry = {
      via: 'Fern-Support',
      method: String(req.method || '').toUpperCase(),
      route: url.pathname,
      status,
      keys: bodyKeyNames(req.dvhubBodyKeys),
      ...(query.length ? { query } : {}),
      ...(changedPaths ? { changedPaths } : {}),
      ...(kind ? { kind, label: SUPPORT_TUNNEL_KIND_LABELS[kind] || kind } : {}),
    };
    pushLog('support_tunnel_action', entry, { ...actorContext(req), severity: kind ? 'warn' : 'info' });
    if (ok) ctx.supportTunnel?.recordAction?.(entry);
  }
  // Jedes Speichern innerhalb einer Tunnel-Anfrage meldet seine Pfade an die
  // Anfrage (AsyncLocalStorage). Außerhalb unverändert. Den Vergleich macht
  // das Speichern selbst (server.js liefert changedPaths) oder — falls nicht —
  // ein Vergleich unmittelbar um diesen einen synchronen Aufruf.
  if (typeof ctx.saveAndApplyConfig === 'function' && !ctx.saveAndApplyConfig.__supportAudit) {
    const origSave = ctx.saveAndApplyConfig;
    const auditedSave = function saveAndApplyConfigAudited(...args) {
      const store = supportAuditStorage.getStore();
      if (!store) return origSave.apply(this, args);
      let before;
      try { before = JSON.parse(JSON.stringify(ctx.getRawCfg?.() || {})); } catch { before = null; }
      const result = origSave.apply(this, args);
      try {
        const paths = Array.isArray(result?.changedPaths) ? result.changedPaths
          : (before ? collectChangedPaths(before, ctx.getRawCfg?.() || {}) : []);
        for (const x of paths) if (typeof x === 'string' && store.changedPaths.length < 400) store.changedPaths.push(x);
      } catch { /* Protokoll darf das Speichern nie stören */ }
      return result;
    };
    auditedSave.__supportAudit = true;
    ctx.saveAndApplyConfig = auditedSave;
  }
  function isLoopbackRequest(req) {
    if (isSupportTunnelRequest(req)) return false;
    const addr = deriveClientIp(req, getCfg());
    return addr === '127.0.0.1' || addr === '::1';
  }

  // Built-in "is this a private/LAN address" test, used when the operator has
  // NOT narrowed the definition via security.lanCidrs: RFC1918 + loopback, and
  // for IPv6 link-local (fe80::/10), ULA (fc00::/7) and the box's own prefix.
  // IPv6 kam 2026-10-13 dazu: Wer die Box per IPv6 erreichte (z. B. über den
  // Namen hinter einer Fritzbox), galt als „nicht im Heimnetz“ und bekam auf
  // jeder Seite "unauthorized".
  function isDefaultPrivateAddr(addr) {
    if (addr === '127.0.0.1' || addr === '::1') return true;
    const parts = addr.split('.').map(Number);
    if (parts.length === 4 && parts.every((n) => Number.isInteger(n) && n >= 0 && n <= 255)) {
      if (parts[0] === 10) return true;                                    // 10.0.0.0/8
      if (parts[0] === 172 && parts[1] >= 16 && parts[1] <= 31) return true; // 172.16.0.0/12
      if (parts[0] === 192 && parts[1] === 168) return true;               // 192.168.0.0/16
      return false;
    }
    const h = ipv6ToHextets(addr);
    if (!h) return false;
    if ((h[0] & 0xffc0) === 0xfe80) return true;                           // IPv6 link-local
    if ((h[0] & 0xfe00) === 0xfc00) return true;                           // IPv6 ULA
    return isInOwnIpv6Prefix(h);
  }

  // Öffentliche IPv6-Adresse aus demselben Präfix wie eine Schnittstelle der
  // Box: der Router verteilt es im Heimnetz, der Absender hängt also am selben
  // Netz. Nur IPv6 — ein öffentliches IPv4-Netz teilt man mit Fremden.
  function isInOwnIpv6Prefix(h) {
    let ifaces;
    try { ifaces = (ctx.networkInterfaces || os.networkInterfaces)() || {}; } catch { return false; }
    for (const list of Object.values(ifaces)) {
      for (const i of list || []) {
        if (i.internal || (i.family !== 'IPv6' && i.family !== 6)) continue;
        const own = ipv6ToHextets(i.address);
        const bits = Number(String(i.cidr || '').split('/')[1]);
        // Ohne brauchbare Präfixlänge (oder bei einer Hostroute /128) keine Aussage.
        if (!own || !Number.isInteger(bits) || bits < 16 || bits > 64) continue;
        if ((own[0] & 0xffc0) === 0xfe80) continue;                        // link-local: oben erledigt
        if (ipv6PrefixEqual(h, own, bits)) return true;
      }
    }
    return false;
  }

  // Go-Live-Review 2026-06-10: "is this client on the trusted LAN" now honours
  // the operator's security config:
  //   - security.lanCidrs: if non-empty, ONLY these CIDRs count as LAN (loopback
  //     always still counts — the box itself). Empty = built-in RFC1918 default.
  //   - security.trustedClientIps: if non-empty, the client must ALSO be one of
  //     these exact IPs (an explicit per-device allowlist on top of the range).
  // Backward-compatible: with an empty security block this is byte-for-byte the
  // old RFC1918/loopback behaviour.
  function isLocalNetworkRequest(req) {
    const addr = deriveClientIp(req, getCfg());
    // Der Support-Tunnel kommt auch von 127.0.0.1, ist aber nicht die Box:
    // für ihn gelten lanCidrs/trustedClientIps wie für jedes Heimnetz-Gerät
    // (Gegenprüfung 6f9c9cca, P2). Ohne Listen zählt Loopback als privat.
    if ((addr === '127.0.0.1' || addr === '::1') && !isSupportTunnelRequest(req)) return true; // box itself, always
    const sec = getCfg().security || {};
    const cidrs = Array.isArray(sec.lanCidrs) ? sec.lanCidrs.filter(Boolean) : [];
    const inRange = cidrs.length > 0
      ? cidrs.some((c) => ipMatchesCidr(addr, c))
      : isDefaultPrivateAddr(addr);
    if (!inRange) return false;
    const trusted = Array.isArray(sec.trustedClientIps) ? sec.trustedClientIps.filter(Boolean) : [];
    if (trusted.length > 0) {
      const norm = String(addr).replace(/^::ffff:/, '');
      if (!trusted.map((t) => String(t).replace(/^::ffff:/, '')).includes(norm)) return false;
    }
    return true;
  }

  // DNS-Rebinding (Review 2026-10-25): der Heimnetz-Freibrief (und der für die
  // Box selbst) gilt nur, wenn der Aufruf die Box unter einem Namen anspricht,
  // den kein Angreifer steuern kann — siehe isTrustedBoxHost oben.
  function isTrustedHostRequest(req) {
    const cfg = getCfg();
    return requestHostNames(req, cfg).every((h) => isTrustedBoxHost(h, cfg, { hostname: ctx.hostname }));
  }

  // Abgelehnte Freibriefe protokollieren — gedrosselt je Host, damit eine
  // Rebinding-Seite mit Dauerfeuer weder Log noch audit_log flutet.
  const HOST_REFUSAL_LOG_MS = 10 * 60_000;
  const HOST_REFUSAL_LOG_MAX = 256;
  const hostRefusalLoggedAt = new Map();
  function logHostRefusal(req, reason) {
    const cfg = getCfg();
    const names = requestHostNames(req, cfg);
    const host = names.find((h) => !isTrustedBoxHost(h, cfg, { hostname: ctx.hostname })) || names[0] || '';
    const key = `${reason}|${host}`;
    const now = Date.now();
    const last = hostRefusalLoggedAt.get(key);
    if (last && now - last < HOST_REFUSAL_LOG_MS) return;
    if (hostRefusalLoggedAt.size >= HOST_REFUSAL_LOG_MAX) {
      const first = hostRefusalLoggedAt.keys().next().value;
      if (first !== undefined) hostRefusalLoggedAt.delete(first);
    }
    hostRefusalLoggedAt.delete(key);
    hostRefusalLoggedAt.set(key, now);
    let pathname = req.url || '';
    try { pathname = new URL(req.url, 'http://x').pathname; } catch { /* roh */ }
    pushLog(reason, {
      host: host.slice(0, 200),
      path: String(pathname).slice(0, 200),
      method: req.method,
      // Nicht einfach „in allowedHosts eintragen“: ab dem ersten Eintrag ist
      // die Liste eine Sperrliste für alle anderen Namen (IP, .local, Kiosk).
      hint: 'Host ist kein Heimnetz-Name: mit API-Token anmelden. allowedHosts nur nutzen, wenn dort alle genutzten Namen samt Port stehen — sonst sperrt die Liste IP, .local und Kiosk aus.',
    }, actorContext(req));
  }

  // Gültiger Bearer-Token im Aufruf? (zeitkonstant; ohne Token in der
  // Konfiguration nie gültig)
  function hasValidBearer(req) {
    const tokenCfg = getCfg().apiToken;
    if (!tokenCfg || typeof tokenCfg !== 'string') return false;
    const auth = String(req.headers?.authorization || '');
    if (!auth.startsWith('Bearer ')) return false;
    const expected = Buffer.from(tokenCfg);
    const token = Buffer.from(auth.slice(7));
    return token.length === expected.length && crypto.timingSafeEqual(token, expected);
  }

  // Herkunftsprüfung für schreibende Aufrufe (2026-10-13, Rebinding-fest seit
  // 2026-10-25). Gibt false zurück, wenn schon geantwortet wurde.
  //   · Origin fehlt (Skripte, Home Assistant, curl) → keine Prüfung.
  //   · Origin in corsAllowedOrigins → durch.
  //   · Origin = eigener Name/Port UND dieser Name ist ein Heimnetz-Name → durch.
  //   · Origin = eigener, aber öffentlicher Name (Reverse-Proxy oder
  //     Rebinding) → nur mit gültigem Token; sonst 401, damit die Oberfläche
  //     ihren Token-Hinweis zeigt.
  //   · sonst 403 cors_origin_not_allowed.
  function checkWriteOrigin(req, res, pathname) {
    const method = req.method || 'GET';
    if (method === 'GET' || method === 'HEAD' || method === 'OPTIONS') return true;
    const originHeader = String(req.headers?.origin || '');
    if (!originHeader) return true;
    const cfg = getCfg();
    if (resolveCorsAllowedOrigin(originHeader, cfg)) return true;
    if (!isOwnOrigin(originHeader, req)) {
      pushLog('cors_origin_rejected', { origin: originHeader, path: pathname, method });
      json(res, 403, { ok: false, error: 'cors_origin_not_allowed' });
      return false;
    }
    let originHost = '';
    try { originHost = new URL(originHeader).host.toLowerCase(); } catch { /* oben schon geprüft */ }
    if (isTrustedBoxHost(originHost, cfg, { hostname: ctx.hostname }) && isTrustedHostRequest(req)) return true;
    if (hasValidBearer(req)) return true;
    logHostRefusal(req, 'same_origin_refused_host');
    json(res, 401, { ok: false, error: 'unauthorized', reason: 'host_not_trusted' });
    return false;
  }

  // LAN-safe endpoints: read-only, no secrets, no admin surface, no internal paths/errors.
  // Any endpoint leaking credentials, topology, or server errors MUST require Bearer auth.
  // Plan 08-03: removed /api/log (error bodies/paths), /api/vpn/config (topology+key fingerprints),
  // /api/integrations/status (MQTT broker URL with creds).
  const LAN_SAFE_ENDPOINTS = new Set([
    '/api/keepalive/modbus',
    '/api/keepalive/pulse',
    '/api/config',           // GET only (read config — values redacted via redactConfig)
    '/api/config/export',
    '/api/discovery/systems',
    '/api/status',
    '/api/costs',
    '/api/integration/home-assistant',
    '/api/integration/loxone',
    '/api/integration/eos',
    '/api/integration/emhass',
    '/api/integration/evcc',
    '/api/integration/evcc/eos',   // EOS → evcc: Plan + letzter Befehl (keine URL, keine Secrets)
    '/api/optimizer/status',
    '/api/ev',
    '/api/log/dv-signals',
    '/api/telemetry/series',
    '/api/forecast',
    // Preisprognose (Residuallast dvhub.online, 1.0.11): reine Lese-Antwort,
    // öffentliche Daten, keine Geheimnisse — wie /api/forecast.
    '/api/price/outlook',
    '/api/family/status',      // DASH-02 — family dashboard polls every 5s from LAN
    '/api/family/presence',    // DASH-03 — screensaver wake poll (GET only; POST still requires auth)
    '/api/family/tile-history', // Plan 11-03 D-14 — token-less kiosk detail-panel chart fetch; GET-only LAN bypass, Bearer for external. The POST /api/family/mqtt-tiles write path stays OUT.
    '/api/family/tesla-history', // Plan 11-06 round 10 — token-less kiosk EV-panel charge-history chart fetch; sibling of tile-history (GET-only LAN bypass, Bearer for external).
    '/api/epex/zones',
    '/api/epex/gaps',
    '/api/schedule',
    '/api/history/import/status',
    '/api/history/summary',
    // Streudiagramm dynamischer Tarif (23.11.2026) — gleiche Haltung wie summary.
    '/api/history/tariff-scatter',
    // MiSpeL-Übersicht der Historie (2026-10-18) — gleiche Haltung wie summary.
    '/api/history/mispel',
    // Netzstrom im Akku (grid-share.js, 02.11.2026): Zählerstand + Nachweis-Protokoll, nur lesend.
    '/api/battery/grid-share',
    '/api/battery/grid-share/protocol.csv',
    // §51a lifetime Förder-Verlängerung (T-0004) — read-only aggregate for the
    // history page; same appliance-trust pattern as /api/history/summary.
    '/api/eeg/extension',
    '/api/schedule/automation/config',
    '/api/meter/scan',
    '/api/metrics',                // Plan 09-06 (D-07): LAN scrape allowed — appliance model. External callers still need Bearer.
    '/api/vpn/status',
    '/api/vpn/history',
    '/dv/control-value',
    '/api/devices',                // Phase 04 — device list (INTG-05)
    // Phase 09.2 — history exports + integrations health are appliance reads
    // consumed by the LAN browser (Explorer page chart + downloads + Integrations
    // page polling). D-15's Bearer-only gate was wrong for this deployment:
    // there's no user system, no place for the user to store a token in the
    // browser, so requiring Bearer makes the Explorer downloads unusable.
    // Standard appliance pattern (cf. /api/telemetry/series, /api/forecast,
    // /api/history/summary): GET-only LAN bypass; external callers still need Bearer.
    '/api/integrations/health',
    // Phase 09.4 D-05 — MQTT Inspector drawer poll; GET-only LAN bypass, Bearer for external.
    '/api/integrations/mqtt/topics',
    // 2026-09-14 — MQTT-Hub Zustand + Ereignis-Log (Verbindung-Tab), gleiche Haltung.
    '/api/integrations/mqtt/status',
    '/api/history/raw',
    '/api/history/raw/export.csv',
    '/api/history/raw/export.parquet',
    // DB backup download (pg_dump) — GET-only LAN bypass, Bearer for external.
    // Same appliance-trust model as the raw exports above (whole-DB read).
    '/api/db/backup',
    '/api/db/backup/status',
    // TimescaleDB engine status (versions + updatePending) — read-only diagnostic,
    // GET-only LAN bypass like the backup status. The POST /api/db/timescale/upgrade
    // trigger stays OUT (Bearer required, service-actions gated).
    '/api/db/timescale/status',
    // Phase 19 Plan 19-01 — Forecast Inspector (read-only diagnostic surface).
    // GET-only LAN bypass per appliance trust model (matches /api/forecast,
    // /api/integrations/health, /api/family/* pattern). External callers still
    // need Bearer. Pro-gating happens IN-HANDLER via requirePro() — LAN-bypassed
    // kiosks see 403 too when license inactive (Option B per Phase 17 D-15 spirit).
    '/api/forecast/inspector/pv-providers',
    '/api/forecast/inspector/load',
    '/api/forecast/inspector/eos',
    '/api/forecast/inspector/optimizer-cold',
    // Leitstand-Karte DV-EOS-Fahrplan aus dem Plan, den DVhub schon hat (read-only).
    '/api/eos/plan',
    // pvnode-Nowcast-Tracking (Christin 2026-07-08): read-only Diagnose,
    // gleiche Appliance-Trust wie die Inspector-Reads (GET-only LAN-Bypass, extern Bearer).
    '/api/forecast/nowcast-track',
    // T-CURTAIL: observed-GHI coverage diagnostic (read-only). Same forecast
    // appliance-trust model. The POST /api/forecast/ghi-backfill trigger stays
    // OUT (Bearer required).
    '/api/forecast/ghi-coverage',
    // T-CURTAIL Increment 2b: calibrated-curtailment preview (read-only history
    // diagnostic). POST /api/curtailment/recalibrate stays OUT (Bearer required).
    '/api/curtailment/preview',
    // Einstellungs-Kacheln Datenspende + Eingang HA/Loxone: reine Zustands-
    // Reads (Schlüssel nie im Klartext). Der mitgelieferte uiToken schützt nur
    // gegen Cross-Site — die zugehörigen POSTs brauchen unter 'restricted'/
    // 'strict' weiterhin ein Token (POST ist nie LAN-sicher).
    '/api/datenspende/status',
    // Handy-App-Kachel: Zustand ohne Geheimnisse (QR-Inhalt nur in der Antwort
    // von POST pair/start).
    '/api/mobile-link/status',
    '/api/input/status',
    // Datenfluss-Übersicht (rein/raus) — reiner Lesezugriff wie /api/input/status.
    '/api/integrations/dataflow',
    '/api/ortsnetz/status',
    '/api/victron/devices',
    '/api/feed-in-cap/status',
    '/api/eos/status',
    '/api/inverter-efficiency/curve',
    '/api/storage/status',
  ]);

  // Go-Live-Review 2026-06-10: map each LAN-safe GET endpoint to a coarse group
  // so security.lanTrust='restricted' can bypass auth for whole categories
  // (e.g. just the read-only dashboard) while still requiring a Bearer token for
  // everything else. Endpoints absent from this map fall back to the 'status'
  // group (the most conservative read-only category). Returns the group name.
  const ENDPOINT_GROUP = new Map([
    // status — keepalive, live status, costs, metrics, config READ, discovery
    ['/api/keepalive/modbus', 'status'], ['/api/keepalive/pulse', 'status'],
    ['/api/status', 'status'], ['/api/costs', 'status'], ['/api/metrics', 'status'],
    ['/dv/control-value', 'status'], ['/api/config', 'status'],
    ['/api/config/export', 'status'], ['/api/discovery/systems', 'status'],
    ['/api/optimizer/status', 'status'], ['/api/ev', 'status'], ['/api/eos/status', 'status'], ['/api/inverter-efficiency/curve', 'status'], ['/api/storage/status', 'status'],
    // dashboard — family kiosk (token-less tablet)
    ['/api/family/status', 'dashboard'], ['/api/family/presence', 'dashboard'],
    ['/api/family/tile-history', 'dashboard'], ['/api/family/tesla-history', 'dashboard'],
    // history — telemetry/history reads + exports + DB backup
    ['/api/history/import/status', 'history'], ['/api/history/summary', 'history'],
    ['/api/history/tariff-scatter', 'history'],
    ['/api/history/mispel', 'history'],
    ['/api/battery/grid-share', 'history'], ['/api/battery/grid-share/protocol.csv', 'history'],
    ['/api/eeg/extension', 'history'],
    ['/api/telemetry/series', 'history'], ['/api/history/raw', 'history'],
    ['/api/history/raw/export.csv', 'history'], ['/api/history/raw/export.parquet', 'history'],
    ['/api/db/backup', 'history'], ['/api/db/backup/status', 'history'],
    ['/api/db/timescale/status', 'history'],
    ['/api/curtailment/preview', 'history'],
    // forecast — forecast reads + inspector
    ['/api/forecast', 'forecast'], ['/api/price/outlook', 'forecast'],
    ['/api/forecast/inspector/pv-providers', 'forecast'], ['/api/forecast/inspector/load', 'forecast'],
    ['/api/forecast/inspector/eos', 'forecast'],
    ['/api/forecast/inspector/optimizer-cold', 'forecast'],
    ['/api/forecast/nowcast-track', 'forecast'],
    ['/api/forecast/ghi-coverage', 'forecast'],
    // integrations — integration status, schedule read, meter scan, vpn status,
    // devices, messages, signals, epex, mqtt inspector, health
    ['/api/integration/home-assistant', 'integrations'], ['/api/integration/loxone', 'integrations'],
    ['/api/integration/eos', 'integrations'], ['/api/integration/emhass', 'integrations'],
    ['/api/integration/evcc', 'integrations'], ['/api/integration/evcc/eos', 'integrations'],
    ['/api/integrations/health', 'integrations'], ['/api/datenspende/status', 'integrations'], ['/api/mobile-link/status', 'integrations'],
    ['/api/input/status', 'integrations'], ['/api/integrations/dataflow', 'integrations'],
    ['/api/ortsnetz/status', 'integrations'], ['/api/victron/devices', 'integrations'],
    ['/api/victron/devices/scan', 'integrations'], ['/api/feed-in-cap/status', 'integrations'],
    ['/api/ocpp/status', 'integrations'], ['/api/vehicle-evcc', 'integrations'], ['/api/vehicle-evcc/settings', 'integrations'], ['/api/vehicle-evcc/refresh', 'integrations'],
    ['/api/tariff-provider', 'integrations'], ['/api/tariff-provider/test', 'integrations'], ['/api/tariff-provider/refresh', 'integrations'],
    ['/api/tariff-provider/stats', 'integrations'],
    ['/api/luox', 'integrations'], ['/api/luox/contracts', 'integrations'], ['/api/luox/test', 'integrations'],
    ['/api/luox/refresh', 'integrations'], ['/api/luox/settlement', 'integrations'],
    ['/api/integrations/mqtt/topics', 'integrations'], ['/api/integrations/mqtt/status', 'integrations'],
    ['/api/integrations/mqtt/action', 'integrations'], ['/api/schedule', 'integrations'],
    ['/api/schedule/automation/config', 'integrations'], ['/api/meter/scan', 'integrations'],
    ['/api/vpn/status', 'integrations'], ['/api/vpn/history', 'integrations'],
    ['/api/devices', 'integrations'], ['/api/log/dv-signals', 'integrations'],
    ['/api/epex/zones', 'integrations'], ['/api/epex/gaps', 'integrations'],
  ]);
  function endpointGroupFor(pathname) {
    if (ENDPOINT_GROUP.has(pathname)) return ENDPOINT_GROUP.get(pathname);
    if (pathname.startsWith('/api/devices/')) return 'integrations';
    if (pathname.startsWith('/api/history/viz/')) return 'history';
    return 'status'; // most conservative read-only fallback
  }

  // GET-only LAN-safe check. Under lanTrust='restricted' this is consulted to
  // decide whether a given endpoint's GROUP is operator-enabled. Now it is
  // ACTUALLY CALLED (pre-review it was dead code — checkAuth bypassed every
  // endpoint blanket on LAN; see checkAuth below).
  //   - opts.requireGroupEnabled=false (default): legacy behaviour — any
  //     allowlisted GET is LAN-safe (used by lanTrust='open' callers indirectly).
  //   - opts.requireGroupEnabled=true: the endpoint must ALSO be in an enabled
  //     security.lanSafeGroups group (lanTrust='restricted').
  function isLanSafeRequest(req, { requireGroupEnabled = false } = {}) {
    const url = new URL(req.url, `http://${req.headers.host}`);
    if (req.method !== 'GET') return false;
    const isAllowlisted = LAN_SAFE_ENDPOINTS.has(url.pathname)
      || url.pathname.startsWith('/api/devices/')
      || url.pathname.startsWith('/api/history/viz/');
    if (!isAllowlisted) return false;
    if (!requireGroupEnabled) return true;
    const sec = getCfg().security || {};
    const groups = Array.isArray(sec.lanSafeGroups) ? sec.lanSafeGroups : [];
    return groups.includes(endpointGroupFor(url.pathname));
  }

  // --- /api/integrations/health 5-second cache (Phase 09.2 D-18) ---
  // Single-key closure entry — no params → no cache-poisoning surface, bounded
  // memory by TTL. Recomputed at most once per HEALTH_CACHE_TTL_MS via the
  // healthTracker.snapshot() read in the handler below.
  const HEALTH_CACHE_TTL_MS = 5000;
  let healthCacheEntry = null; // { payload, expiresAt }

  // --- /api/history/raw 60-second LRU cache (Phase 09.2 D-14) ---
  // Multi-key Map keyed by JSON.stringify of normalized request params (sorted
  // sources/signals arrays). Cap 100 entries with FIFO eviction (insertion
  // order = oldest, served by Map.keys().next().value). Cache entries are
  // immutable payload objects; identical requests within TTL share the exact
  // same payload (no per-request allocation). Bounded memory by both TTL and
  // cap — cache-poisoning surface is the parameter space, gated by checkAuth
  // (D-15: NOT in LAN_SAFE_ENDPOINTS, Bearer required from any source).
  const RAW_CACHE_TTL_MS = 60_000;
  const RAW_CACHE_CAP = 100;
  const rawHistoryCache = new Map(); // insertion-ordered

  // Parse an ISO-8601 timestamp string. Returns:
  //   - null if input is falsy (param not supplied)
  //   - false (sentinel) if input is non-empty but unparseable — the handler
  //     uses this to return 400 instead of letting bad input reach the DB
  //   - a normalized ISO-8601 string otherwise
  function parseIsoOrNull(s) {
    if (!s) return null;
    const ts = Date.parse(s);
    if (!Number.isFinite(ts)) return false;
    return new Date(ts).toISOString();
  }
  function parseCsv(s) {
    if (!s) return [];
    return s.split(',').map((x) => x.trim()).filter(Boolean);
  }
  // Normalized cache key — sorted arrays so {sources: ['a','b']} and
  // {sources: ['b','a']} hash identically. JSON.stringify with explicit
  // key insertion order (object literal) keeps the key stable across
  // engine implementations.
  function normalizedRawCacheKey({ sources, signals, from, to, limit, cursor }) {
    return JSON.stringify({
      sources: [...sources].sort(),
      signals: [...signals].sort(),
      from: from || null,
      to: to || null,
      limit,
      cursor: cursor || null,
    });
  }

  // --- Rate Limiting (in-memory, per IP) ---
  const rateLimitBuckets = new Map();
  const RATE_LIMIT_WINDOW_MS = 60_000;
  const RATE_LIMIT_MAX_REQUESTS = 120;     // 120 req/min per IP for external (2/s avg)
  const LAN_RATE_LIMIT_MAX_REQUESTS = 600; // 600 req/min for LAN (10/s avg) — compromised IoT protection

  // Phase 20 D-05: per-provider per-token-hash rate-limit (separate from
  // the global per-IP rateLimitBuckets above — different concern: this
  // protects upstream API calls from spam, not auth/config endpoints).
  // 5 calls/min per (providerName, sha256(token).slice(0,16)).
  const providerRateBuckets = new Map();
  const PROVIDER_RATE_WINDOW_MS = 60_000;
  const PROVIDER_RATE_MAX_CALLS = 5;
  const PROVIDER_RATE_MAX_KEYS = 1_000;
  function checkProviderRateLimit(providerName, tokenForHash) {
    const hash = crypto.createHash('sha256').update(String(tokenForHash || '')).digest('hex').slice(0, 16);
    const key = `${providerName}:${hash}`;
    const now = Date.now();
    let b = providerRateBuckets.get(key);
    if (!b) {
      if (providerRateBuckets.size >= PROVIDER_RATE_MAX_KEYS) {
        const firstKey = providerRateBuckets.keys().next().value;
        if (firstKey !== undefined) providerRateBuckets.delete(firstKey);
      }
      b = { windowStart: now, count: 0 };
      providerRateBuckets.set(key, b);
    }
    if (now - b.windowStart > PROVIDER_RATE_WINDOW_MS) {
      b.windowStart = now;
      b.count = 0;
    }
    b.count++;
    if (b.count > PROVIDER_RATE_MAX_CALLS) {
      const retryAfter = Math.ceil((b.windowStart + PROVIDER_RATE_WINDOW_MS - now) / 1000);
      return { ok: false, retry_after_s: retryAfter };
    }
    return { ok: true };
  }

  // Phase 20-04: SSRF guard for Uptime-Kuma push-URL. Verbatim from
  // server.js:1426-1441 (kept in-sync — the production heartbeat at
  // startMonitoringHeartbeat uses the same predicate). Reject http, localhost,
  // RFC1918, and link-local so a typed-pushUrl cannot be used to pivot into
  // internal networks from DVhub. Applied at BOTH save-time (defence in depth)
  // AND test-push time (operator's unsaved URL).
  function isAllowedHeartbeatUrl(raw) {
    try {
      const u = new URL(String(raw || ''));
      if (u.protocol !== 'https:') return false;
      return !isInternalHost(u.hostname);
    } catch { return false; }
  }

  // Phase 20-04: One-shot Kuma push for the test-push path. Replicates the
  // fetch shape from server.js:1475-1496 but uses a CALLER-PROVIDED pushUrl
  // (so an operator's unsaved form value works — Pitfall 5). Does NOT touch
  // the production heartbeat timer; the periodic ping continues independently.
  // Returns {ok, error?} — never throws.
  async function kumaPushOnce({ pushUrl, msg, signingKey, hostname, appVersion, status }) {
    if (!isAllowedHeartbeatUrl(pushUrl)) return { ok: false, error: 'invalid_url' };
    try {
      const ts = Date.now();
      const payload = `${msg}|${ts}|${hostname}|${appVersion}`;
      const sig = signingKey
        ? 'sha256=' + crypto.createHmac('sha256', signingKey).update(payload).digest('hex')
        : 'unsigned';
      const sep = pushUrl.includes('?') ? '&' : '?';
      const kumaStatus = status === 'down' ? 'down' : 'up';
      // Name beim Verbinden prüfen (wie ntfy, 1.0.10).
      const res = await (ctx.outboundFetch || outboundFetch)(pushUrl + sep + 'status=' + kumaStatus + '&msg=' + encodeURIComponent(msg) + '&ping=', {
        signal: AbortSignal.timeout(10000),
        headers: {
          'x-dvhub-signature': sig,
          'x-dvhub-ts': String(ts),
          'x-dvhub-host': hostname,
          'x-dvhub-version': appVersion
        }
      });
      if (!res.ok) return { ok: false, error: `kuma_http_${res.status}` };
      return { ok: true };
    } catch (e) {
      return { ok: false, error: e.message || 'fetch_failed' };
    }
  }

  // Plan 08-04 Task 1 Step 6: collapse the key space so IPv6-rotation attackers
  // cannot make each request land in a new bucket. v4 addresses stay full, v6
  // collapses to /64 prefix (which is the smallest externally-routable block).
  // Plan 09-03: use deriveClientIp so rate-limit bucketing tracks the SAME client
  // IP that isLocalNetworkRequest decides on — auth path + rate-limit path
  // can never disagree on who the client is.
  function getRateLimitKey(req) {
    const raw = deriveClientIp(req, getCfg());
    if (!raw) return 'unknown';
    if (raw.includes(':')) {
      // IPv6 — collapse to /64 (first 4 hextets). Handles `::1` / `fe80::…` too.
      const expanded = raw.split(':');
      const groups = expanded.slice(0, 4).map((g) => g || '0');
      while (groups.length < 4) groups.push('0');
      return `v6:${groups.join(':')}::/64`;
    }
    return `v4:${raw}`;
  }

  function checkRateLimit(req, res) {
    const isLan = isLocalNetworkRequest(req);
    const ip = getRateLimitKey(req);
    const now = Date.now();
    // Plan 09-02: admin endpoints DO get rate-limited. Auth alone is the first
    // layer; rate limit is defence-in-depth against authenticated-but-leaked
    // token brute-forcing additional config keys. Operator volume on /api/admin/*
    // is well below 120 req/min, so this never affects normal use.
    // (Removed the prior early-return exemption.)
    const limit = isLan ? LAN_RATE_LIMIT_MAX_REQUESTS : RATE_LIMIT_MAX_REQUESTS;

    let bucket = rateLimitBuckets.get(ip);
    if (!bucket) {
      // Plan 08-04 Task 1 Step 6: evict the oldest-inserted entry when the Map
      // hits the ceiling. Map iteration order is insertion order, so the first
      // key returned is the oldest. This bounds Node heap under rotation DoS.
      if (rateLimitBuckets.size >= RATE_LIMIT_MAX_KEYS) {
        const firstKey = rateLimitBuckets.keys().next().value;
        if (firstKey !== undefined) rateLimitBuckets.delete(firstKey);
      }
      bucket = { windowStart: now, count: 0, prevCount: 0 };
      rateLimitBuckets.set(ip, bucket);
    }
    if (now - bucket.windowStart > RATE_LIMIT_WINDOW_MS) {
      bucket.prevCount = bucket.count;
      bucket.windowStart = now;
      bucket.count = 0;
    }
    bucket.count++;

    // Sliding window approximation: weight previous window by remaining fraction
    const elapsed = now - bucket.windowStart;
    const prevWeight = 1 - elapsed / RATE_LIMIT_WINDOW_MS;
    const approxCount = bucket.count + Math.floor(bucket.prevCount * prevWeight);

    if (approxCount > limit) {
      res.writeHead(429, { ...SECURITY_HEADERS, 'Retry-After': '60', 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: 'Too many requests' }));
      return false;
    }
    return true;
  }

  // Clean up stale buckets every 5 minutes
  setInterval(() => {
    const cutoff = Date.now() - RATE_LIMIT_WINDOW_MS * 2;
    for (const [ip, bucket] of rateLimitBuckets) {
      if (bucket.windowStart < cutoff) rateLimitBuckets.delete(ip);
    }
  }, 300_000).unref();

  // Phase 09.2 D-15 / T-09.2-AUTHZ: a small allowlist of endpoints that
  // REQUIRE a Bearer token regardless of the LAN-trust stance. Raw-data
  // export surfaces (rows of timeseries_samples + future CSV/Parquet
  // streams) leak operational topology + last-sample timestamps — LAN
  // bypass would defeat the purpose of audit logging on these reads.
  // Every entry here is an exact-match path (handlers add `*` semantics
  // by checking `pathname ===` or `pathname.startsWith` themselves —
  // for the raw endpoints we intentionally keep the family explicit so
  // misuse via path tricks like `/api/history/raw/x` falls through to
  // 404 instead of a hidden bypass).
  // Phase 09.2 D-15 was reverted (2026-05-15): the original "Bearer required
  // even on LAN for /api/history/raw*" gate broke browser-driven Explorer
  // downloads, because the appliance has no user system, no token UI in the
  // browser, and operators store tokens externally only for off-LAN scripted
  // calls. The 4 history + integrations endpoints are now standard
  // LAN_SAFE_ENDPOINTS reads — bypass on LAN, Bearer required externally,
  // matching /api/telemetry/series, /api/forecast, /api/history/summary.
  // Set kept empty as the explicit override mechanism for any future endpoint
  // that genuinely needs Bearer-only-from-anywhere.
  // T-0113: the support bundle was Bearer-only until 2026-10-13. Same failure as
  // D-15 above: a customer on the LAN has no token in the browser, so the
  // download button answered "unauthorized" exactly when support needed the
  // bundle. It now follows the normal LAN-trust stance (redacted content; the
  // Bearer is still required from outside the LAN and under 'restricted'/'strict').
  // /api/db/restore and /api/db/timescale/upgrade were Bearer-only too and are
  // released for the same reason (Christin 2026-10-13): customers never see or
  // store the token (onboarding generates it), so no button in the LAN UI may
  // depend on it. Restore keeps its explicit confirmation in the UI.
  // T-MPPT-TELEMETRY: Der pvnode-Export je MPPT liefert die Erzeugungsreihe
  // eines einzelnen Strings als Trainings-/Kalibrierdaten fuer einen EXTERNEN
  // Dienst (pvnode). Das ist ein programmgesteuerter Datenabzug (kein LAN-
  // Browser-Knopf) — deshalb Bearer-pflichtig aus jeder Quelle, auch im LAN
  // (wie /api/history/raw/export.csv), statt des blossen LAN-Freibriefs.
  const BEARER_REQUIRED_ENDPOINTS = new Set([
    '/api/pv-strings/mppt-export.csv',
  ]);

  // Im Container sinnlos bzw. gefährlich (git/apt/systemd/Host) → 409 mit Hinweis.
  const CONTAINER_REFUSED_ENDPOINTS = new Set([
    '/api/admin/service/restart',
    '/api/admin/system/updates/check', '/api/admin/system/updates/apply',
    '/api/admin/system/reboot',
    '/api/admin/update/check', '/api/admin/update/apply', '/api/admin/update/channel',
    '/api/db/timescale/upgrade',
  ]);

  function checkAuth(req, res) {
    const cfg = getCfg();
    // BEARER_REQUIRED_ENDPOINTS (empty — see set definition above)
    // skip the LAN bypass. Compute pathname BEFORE the LAN check so the gate
    // applies to every caller — LAN or external.
    const reqPathForBearerGate = (() => {
      try { return new URL(req.url, `http://${req.headers.host}`).pathname; }
      catch { return req.url || ''; }
    })();
    const bearerOnly = BEARER_REQUIRED_ENDPOINTS.has(reqPathForBearerGate);
    // ── Go-Live-Review 2026-06-10: operator-selectable LAN-trust posture ──────
    // Previously this was a single blanket rule: any private/loopback client
    // bypassed the token for EVERY non-bearer-only endpoint (the curated
    // LAN_SAFE_ENDPOINTS allowlist was never consulted — dead code). It is now
    // driven by cfg.security.lanTrust:
    //   'open'       — blanket LAN bypass (UNCHANGED default; phones/tablets on
    //                  the WLAN trusted without a token, as before).
    //   'restricted' — LAN bypass ONLY for GET endpoints whose group is in
    //                  security.lanSafeGroups; admin/config/control writes and
    //                  the eosdash proxy require a Bearer token even on LAN.
    //   'strict'     — no LAN bypass at all; only 127.0.0.1/::1 (the box itself).
    // Loopback always bypasses (internal calls, on-box kiosk). Misconfigured /
    // unknown value fails safe to 'open' only when the field is absent (so an
    // un-migrated config keeps working); an explicit unknown string is treated
    // as 'strict' (fail-closed).
    // DNS-Rebinding (Review 2026-10-25): alle Freibriefe (auch Loopback — der
    // Kiosk-Browser auf der Box) nur bei einem Host, den kein Angreifer über
    // das öffentliche DNS steuern kann. Mit Token geht es unten weiter.
    // Erst prüfen, ob ein Freibrief griffe, dann den Host — so wird eine
    // Verweigerung nur protokolliert, wenn sie wirklich etwas kostet.
    let bypassEligible = false;
    if (!bearerOnly) {
      const lanTrustRaw = getCfg().security?.lanTrust;
      const lanTrust = lanTrustRaw == null ? 'open' : String(lanTrustRaw);
      if (isLoopbackRequest(req)) bypassEligible = true;           // the box itself
      else if (lanTrust === 'open') bypassEligible = isLocalNetworkRequest(req);
      else if (lanTrust === 'restricted') {
        bypassEligible = isLocalNetworkRequest(req) && isLanSafeRequest(req, { requireGroupEnabled: true });
        // else: fall through to the Bearer check below.
      }
      // 'strict' (and any unknown explicit value) → no LAN bypass; Bearer required.
    }
    const refusedForHost = bypassEligible && !isTrustedHostRequest(req);
    if (bypassEligible && !refusedForHost) return true;
    // Plan 08-06 Task 2 Step 3: server-side rejection of ?token= query params.
    // syncTokenFromUrl (Plan 08-03) strips ?token= on first page load — this gate
    // refuses any direct API call with a token in the URL so it cannot leak via
    // server logs, HTTP referers, or shoulder-surfing. The single exception is
    // /api/config/export, which uses window.location.href for the file download
    // and therefore cannot send an Authorization header.
    const reqUrl = new URL(req.url, `http://${req.headers.host}`);
    if (reqUrl.searchParams.has('token') && reqUrl.pathname !== '/api/config/export') {
      // Plan 08-09 Task 2: enrich existing token-in-url rejection with actor context.
      pushLog('token_in_url_rejected', {
        path: reqUrl.pathname,
        method: req.method,
      }, actorContext(req));
      res.writeHead(400, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
      res.end(JSON.stringify({
        error: 'token_in_url_forbidden',
        hint: 'Use Authorization: Bearer <token>'
      }));
      return false;
    }
    // Outside LAN, a configured token is mandatory; missing token fails closed.
    if (!cfg.apiToken || typeof cfg.apiToken !== 'string' || cfg.apiToken.length === 0) {
      // Plan 08-09 Task 2: 503 because the device is mis-configured, not because
      // the caller is wrong — but it's still an auth-gate failure that an
      // operator must be able to find in audit_log.
      pushLog('auth_failed', {
        path: reqUrl.pathname,
        method: req.method,
        reason: 'token_not_configured',
        statusCode: 503,
      }, actorContext(req));
      if (refusedForHost) logHostRefusal(req, 'lan_bypass_refused_host');
      res.writeHead(503, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
      res.end(JSON.stringify({ error: 'api_token_not_configured' }));
      return false;
    }
    const expected = Buffer.from(cfg.apiToken);
    const auth = req.headers.authorization || '';
    if (auth.startsWith('Bearer ')) {
      const token = Buffer.from(auth.slice(7));
      if (token.length === expected.length && crypto.timingSafeEqual(token, expected)) return true;
    }
    // ?token= only accepted for the config download endpoint (window.location.href redirect, no headers possible)
    if (reqUrl.pathname === '/api/config/export') {
      const urlToken = reqUrl.searchParams.get('token');
      if (urlToken) {
        const urlBuf = Buffer.from(urlToken);
        if (urlBuf.length === expected.length && crypto.timingSafeEqual(urlBuf, expected)) return true;
      }
    }
    // Plan 08-09 Task 2: every 401 emits a durable audit entry with actor
    // context (ip, ua, session) so brute-force attempts and credential
    // mistakes are visible long after the in-memory ring buffer has rolled.
    pushLog('auth_failed', {
      path: reqUrl.pathname,
      method: req.method,
      reason: auth ? 'bearer_invalid' : 'bearer_missing',
      statusCode: 401,
    }, actorContext(req));
    if (refusedForHost) logHostRefusal(req, 'lan_bypass_refused_host');
    res.writeHead(401, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
    res.end(JSON.stringify(refusedForHost ? { error: 'unauthorized', reason: 'host_not_trusted' } : { error: 'unauthorized' }));
    return false;
  }

  // ──────────────────────────────────────────────────────────────────────
  // Phase 17 Plan 04: License-gate helper (Option B per CONTEXT Amendment).
  //
  // Local wrapper around licenseService.requirePro() so call-sites stay
  // readable — `if (!requirePro(req,res,FEAT)) return;` — instead of the
  // verbose service-prefixed form. FEAT is whitelisted to a known feature
  // slug (e.g. family-dashboard) inside licenseService.requirePro.
  //
  // The gate runs INSIDE each Family-route handler — BEFORE any business
  // logic — so even LAN-bypassed kiosks (LAN_SAFE_ENDPOINTS at lines 770-773
  // stay UNTOUCHED per Option B) see a 403 when the license is not active.
  // With status='active', the gate returns true and the handler runs normally
  // — D-14's token-less kiosk flow is preserved for activated installations.
  //
  // 403 body shape: { error: 'pro_required', feature: <whitelisted feat> }.
  // featureName is whitelisted inside licenseService.requirePro (V5 ASVS —
  // prevents log/response injection).
  // ──────────────────────────────────────────────────────────────────────
  function requirePro(req, res, featureName) {
    return licenseService.requirePro(req, res, featureName);
  }

  // Plan 08-06 Task 2 Step 2: setup wizard one-shot bootstrap.
  // When apiToken is currently empty, the device is in setup phase. LAN clients
  // bypass checkAuth, so any compromised device on the LAN could otherwise win the
  // first-caller race and take over the box. The bootstrap.token file (mode 0600,
  // generated at startup by server.js) requires the legitimate operator to prove
  // file-system access via SSH before they can set apiToken.
  // After successful setup the file is deleted, closing the bootstrap path.
  function getBootstrapTokenPath() {
    const dir = process.env.DV_DATA_DIR || (typeof ctx.getAppDir === 'function' ? ctx.getAppDir() : process.cwd());
    return path.join(dir, 'bootstrap.token');
  }
  function requireBootstrapToken(req, res) {
    const tokenPath = getBootstrapTokenPath();
    if (!fs.existsSync(tokenPath)) {
      // Plan 08-09 Task 2: full actor context so we can attribute attempted
      // takeovers after the bootstrap token has been consumed.
      pushLog('setup_bootstrap_unavailable', { path: tokenPath }, actorContext(req));
      res.writeHead(403, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: 'setup_already_completed' }));
      return false;
    }
    let expected = '';
    try { expected = fs.readFileSync(tokenPath, 'utf8').trim(); } catch (_) { /* fall through */ }
    const given = String(req.headers['x-bootstrap-token'] || '').trim();
    // Plan 24-03: empty/missing token rejected up front — a constant-time
    // compare on a missing token is pointless, and the length-guard below
    // would otherwise need a non-empty buffer to compare against.
    if (!expected || !given) {
      pushLog('setup_bootstrap_rejected', {}, actorContext(req));
      res.writeHead(403, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: 'bootstrap_token_required_or_invalid' }));
      return false;
    }
    // Plan 24-03: constant-time compare (T-24-TIMING). A `given !== expected`
    // short-circuits on the first mismatching byte and leaks the correct token
    // prefix length over timing. The length-guard runs BEFORE timingSafeEqual
    // so unequal-length buffers yield a clean 403 instead of a RangeError → 500
    // (T-24-CRASH-500). Same pattern as the Bearer paths (:1330/:1337/:4320).
    const giv = Buffer.from(given);
    const exp = Buffer.from(expected);
    const ok = giv.length === exp.length && crypto.timingSafeEqual(giv, exp);
    if (!ok) {
      // Plan 08-09 Task 2: bootstrap-token rejection is a high-signal auth
      // failure — durable + actor-attributed.
      pushLog('setup_bootstrap_rejected', {}, actorContext(req));
      res.writeHead(403, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
      res.end(JSON.stringify({ ok: false, error: 'bootstrap_token_required_or_invalid' }));
      return false;
    }
    return true;
  }
  function consumeBootstrapToken() {
    const tokenPath = getBootstrapTokenPath();
    try { fs.unlinkSync(tokenPath); } catch (_) { /* idempotent */ }
  }

  /**
   * Zustand des EOS-Rechendienstes (Fernbetrieb) für die Oberfläche — ohne
   * Token und Lizenz (state.optimizer.eosRemote enthält beides nie). null im
   * lokalen Betrieb.
   */
  function eosRemoteSummary() {
    if (resolveEosProxy(getCfg()).mode !== 'remote') return null;
    return state.optimizer?.eosRemote || { mode: 'remote', phase: 'starting' };
  }

  // Plan 08-04 Task 1 Step 8 & Task 2 Step 3: RFC1918 + loopback check —
  // used by /api/meter/scan to refuse SSRF to internet hosts and by the
  // heartbeat guard (via isAllowedHeartbeatUrl) to refuse internal pivots.
  // Freigabe-Prüfung „Box selbst oder Heimnetz“ (EOS-Proxy, DVEOS, Zähler-
  // Scan). Seit dem Strix-Fund 29.10.2026 über services/host-address.js, das
  // auch IPv6 in Klammern, IPv4-gemappte Adressen und ganz 127/8 kennt.
  function isRfc1918OrLoopback(host) {
    return isPrivateOrLoopbackHost(host);
  }

  // ── Response builders ────────────────────────────────────────────────
  function epexPriceArray() {
    if (!state.epex.ok || !Array.isArray(state.epex.data)) return [];
    // L-7 (Plan 16-03): new Date(row.ts).toISOString() throws a RangeError on
    // a malformed row.ts (Invalid Date) — a single bad row would 500 the whole
    // endpoint. Skip rows whose ts cannot be parsed (T-16-13 DoS).
    return state.epex.data
      .filter((row) => Number.isFinite(Date.parse(row.ts)))
      .map((row) => ({
        ts: row.ts,
        ts_iso: new Date(row.ts).toISOString(),
        eur_mwh: Number(row.eur_mwh ?? 0),
        eur_kwh: Number((row.eur_mwh ?? 0) / 1000),
        ct_kwh: Number(row.ct_kwh ?? 0)
      }));
  }

  function userEnergyPricingSummary() {
    const cfg = getCfg();
    const basePricing = cfg.userEnergyPricing || {};
    const timeZone = cfg.schedule?.timezone;
    // Je Slot (und für „jetzt“) der gültige Preis-Zeitraum, sonst der
    // Grundtarif — wie in der Historie (2026-10-14, vorher nur Grundtarif).
    const byHour = new Map(); // Ortsdatum wechselt zur vollen Stunde (Zonen mit ganzstündigem Versatz wie Europe/Berlin)
    const pricingAt = (ts) => {
      const key = new Date(ts).toISOString().slice(0, 13);
      if (!byHour.has(key)) byHour.set(key, resolveActiveUserEnergyPricingForTimestamp(ts, basePricing, { timeZone }) || basePricing);
      return byHour.get(key);
    };
    const slots = Array.isArray(state.epex.data)
      ? state.epex.data.map((row) => (Number.isFinite(new Date(row?.ts).getTime()) ? slotComparison(row, pricingAt(row.ts), timeZone) : slotComparison(row, basePricing, timeZone)))
      : [];
    const currentTs = ctx.epexNowNext()?.current?.ts;
    const pricing = pricingAt(Number.isFinite(new Date(currentTs).getTime()) ? currentTs : Date.now());
    const costs = pricing.costs || {};
    const current = slots.find((row) => row?.ts === currentTs) || null;
    const configured =
      (pricing.mode === 'fixed' && Number.isFinite(Number(pricing.fixedGrossImportCtKwh)))
      || pricing.mode === 'dynamic' || pricing.mode === 'provider';

    return {
      configured,
      mode: pricing.mode || 'fixed',
      usesParagraph14aModule3: pricing.usesParagraph14aModule3 === true,
      dynamicComponents: {
        energyMarkupCtKwh: roundCtKwh(Number(pricing?.dynamicComponents?.energyMarkupCtKwh || 0)),
        gridChargesCtKwh: roundCtKwh(Number(pricing?.dynamicComponents?.gridChargesCtKwh || 0)),
        leviesAndFeesCtKwh: roundCtKwh(Number(pricing?.dynamicComponents?.leviesAndFeesCtKwh || 0)),
        vatPct: roundCtKwh(Number(pricing?.dynamicComponents?.vatPct || 0))
      },
      fixedGrossImportCtKwh: Number.isFinite(Number(pricing.fixedGrossImportCtKwh))
        ? roundCtKwh(Number(pricing.fixedGrossImportCtKwh))
        : null,
      module3Windows: configuredModule3Windows(pricing).map((window) => ({
        id: window.id,
        label: window.label,
        start: window.start,
        end: window.end,
        priceCtKwh: window.priceCtKwh
      })),
      costs: {
        pvCtKwh: Number.isFinite(Number(costs.pvCtKwh)) ? roundCtKwh(Number(costs.pvCtKwh)) : null,
        batteryBaseCtKwh: Number.isFinite(Number(costs.batteryBaseCtKwh)) ? roundCtKwh(Number(costs.batteryBaseCtKwh)) : null,
        batteryLossMarkupPct: roundCtKwh(Number(costs.batteryLossMarkupPct || 0)),
        batteryEffectiveCtKwh: effectiveBatteryCostCtKwh(costs),
        mixedCtKwh: mixedCostCtKwh(costs)
      },
      current,
      slots
    };
  }

  function costSummary() {
    return {
      day: state.energy.day,
      importWh: Number(state.energy.importWh.toFixed(3)),
      exportWh: Number(state.energy.exportWh.toFixed(3)),
      importKwh: Number((state.energy.importWh / 1000).toFixed(4)),
      exportKwh: Number((state.energy.exportWh / 1000).toFixed(4)),
      costEur: Number(state.energy.costEur.toFixed(4)),
      revenueEur: Number(state.energy.revenueEur.toFixed(4)),
      netEur: Number((state.energy.revenueEur - state.energy.costEur).toFixed(4)),
      priceNowCtKwh: Number(ctx.epexNowNext()?.current?.ct_kwh ?? 0),
      userImportPriceNowCtKwh: Number(userEnergyPricingSummary()?.current?.importPriceCtKwh ?? 0)
    };
  }

  function keepaliveModbusPayload() {
    return {
      ok: !!state.keepalive.modbusLastQuery,
      lastQuery: state.keepalive.modbusLastQuery,
      now: Date.now()
    };
  }

  function keepalivePulsePayload() {
    const now = Date.now();
    const cfg = getCfg();
    // H-2 (Plan 16-02): clamp the pulse period. A misconfigured
    // keepalivePulseSec of 0 — or a missing value — would make the divisor 0,
    // so pulseSlot becomes Infinity and serializes to JSON `null` on a polled
    // LAN-safe endpoint. Clamp to >=1 with a 60 s fallback.
    const period = Math.max(1, Number(cfg.keepalivePulseSec) || 60);
    const slot = Math.floor(now / (period * 1000));
    const slotTs = slot * period * 1000;
    return {
      ok: true,
      periodSec: period,
      pulseSlot: slot,
      pulseTimestamp: slotTs,
      now
    };
  }

  // Loxone (Virtueller HTTP Eingang) liest key=value-Zeilen von oben. Feldfall
  // 2026-10-16: userEnergyPricing allein war 41 KB lang, die Steuerzeilen
  // standen erst ab Byte ~42 400. Deshalb: Zeitstempel und dvhub_control_*
  // zuerst, dann einfache Werte, JSON-Blöcke ans Ende. Alle Schlüssel bleiben.
  function loxoneLines(s) {
    const entries = Object.entries(s);
    const isBlock = ([, v]) => v !== null && typeof v === 'object';
    const isControl = ([k]) => k.startsWith('dvhub_control_');
    const ordered = [
      ...entries.filter(([k]) => k === 'timestamp'),
      ...entries.filter(isControl),
      ...entries.filter((e) => e[0] !== 'timestamp' && !isControl(e) && !isBlock(e)),
      ...entries.filter((e) => !isControl(e) && isBlock(e)),
    ];
    return ordered.map(([k, v]) => `${k}=${isBlock([k, v]) ? JSON.stringify(v) : v}`);
  }

  async function integrationState() {
    // Erst warten, dann zusammenstellen (Codex 36f71297 P1): das Tor urteilt über die Steuerfelder NACH dem letzten
    // await — sonst ginge ein vor einem Not-Halt gelesener Sollwert noch hinaus, wenn der Not-Halt kommt, während die
    // Antwort auf die Prognose wartet. Ab hier läuft alles ohne Warten bis zur Rückgabe.
    // Per-section error isolation (Plan 08-07 Task 2): one section failing must
    // NOT 500 the whole integration endpoint. Failures attach to base.dvhub_errors[].
    const sectionErrors = [];
    let forecastResp = null;
    try {
      forecastResp = await ctx.forecastService?.buildForecastResponse?.();
    } catch (err) {
      sectionErrors.push({ section: 'forecast', error: err?.message ?? String(err) });
      pushLog('integration_state_forecast_error', { error: err?.message ?? String(err) });
    }

    const cfg = getCfg();
    // Steuerfelder (dvhub_control_*, scheduleActive) über das Tor: ein Urteil je Gerät für die ganze Antwort (R-T3).
    const handOut = pickup.handOut();
    // Direktvermarkter-Signal aus demselben Urteil: im Not-Halt und Lese-Modus null (Christin 19.11.2026), bei
    // ungültiger Konfiguration weiter (DVhub kann dann selbst nicht abregeln) — services/gate/pickup.js.
    const dv = pickup.dvSignal(handOut, () => ctx.controlValue());

    // === EXISTING FIELDS — DO NOT MODIFY (backward compat for HA/Loxone consumers) ===
    const base = {
      timestamp: Date.now(),
      dvControlValue: dv.dvControlValue,
      forcedOff: dv.forcedOff,
      gridTotalW: state.meter.grid_total_w,
      gridDirection: gridDirection(state.meter.grid_total_w, cfg.gridPositiveMeans).mode,
      gridSetpointW: state.victron.gridSetpointW,
      minSocPct: state.victron.minSocPct,
      soc: state.victron.soc,
      batteryPowerW: state.victron.batteryPowerW,
      pvTotalW: state.victron.pvTotalW,
      scheduleActive: pickup.scheduleActive(handOut),
      costs: costSummary(),
      userEnergyPricing: userEnergyPricingSummary()
    };
    // 2026-09-14: Steuerbefehle als FLACHE Felder (dvhub_control_*) — Loxone
    // Virtual HTTP Input parst key=value je Zeile, der scheduleActive-JSON-Blob
    // oben ist dort unbrauchbar. Gleiche Quelle wie <prefix>/control/* per MQTT.
    // Bei geschlossenem Tor (Not-Halt, Lese-Modus, ungültige Konfiguration)
    // „keine Vorgabe“ plus dvhub_control_suspended; Messwerte oben unverändert.
    Object.assign(base, pickup.flat(handOut));

    // === NEW FIELDS — namespaced under dvhub_* to avoid collision (D-18) ===
    if (forecastResp) {
      // Duration-aware energy calculation (review concern: "summing powerW/1000 ignores slot duration")
      const pvSlots = forecastResp.pv?.slots || [];
      const pvDurationH = forecastResp.pv?.resolution === '15min' ? 0.25 : 1;
      const pvTodayKwh = pvSlots.reduce((sum, s) => sum + ((s.powerW || 0) * pvDurationH) / 1000, 0);

      const loadSlots = forecastResp.load?.slots || [];
      const loadDurationH = forecastResp.load?.resolution === '1h' ? 1 : 0.25;
      const loadTodayKwh = loadSlots.reduce((sum, s) => sum + ((s.powerW || 0) * loadDurationH) / 1000, 0);

      base.dvhub_forecast = {
        pvTodayKwh: Math.round(pvTodayKwh * 100) / 100,
        loadTodayKwh: Math.round(loadTodayKwh * 100) / 100,
        pvModel: forecastResp.meta?.pvModel || null,
        generatedAt: forecastResp.meta?.generatedAt || null
      };
    }

    const optStatus = ctx.optimizerService?.getStatus?.();
    if (optStatus) {
      // Uses ACTUAL field names: source (NOT primarySource), rulesCount (NOT schedule.rules.length)
      base.dvhub_optimizer = {
        enabled: optStatus.enabled ?? false,
        source: optStatus.source || null,
        lastRunAt: optStatus.lastRunAt || null,
        rulesCount: optStatus.rulesCount ?? 0,
        error: optStatus.error || null
      };
    }

    const teslaState = ctx.teslamateService?.getState?.();
    if (teslaState && Object.values(teslaState).some(v => v != null)) {
      base.dvhub_tesla = teslaState;
    }

    if (sectionErrors.length > 0) {
      base.dvhub_errors = sectionErrors;
    }

    return base;
  }

  // -- EOS (Akkudoktor) Integration --
  function eosState() {
    const cfg = getCfg();
    const now = new Date();
    const soc = Number(state.victron.soc ?? 0);
    const gridTotal = Number(state.meter.grid_total_w ?? 0);
    const posImport = cfg.gridPositiveMeans === 'grid_import';
    const gridImportW = Math.max(0, posImport ? gridTotal : -gridTotal);
    const gridExportW = Math.max(0, posImport ? -gridTotal : gridTotal);

    return {
      // Messwerte im EOS-Format (PUT /v1/measurement/data)
      measurement: {
        start_datetime: now.toISOString(),
        interval: `${cfg.meterPollMs / 1000} seconds`,
        battery_soc: [soc / 100],
        battery_power: [Number(state.victron.batteryPowerW ?? 0)],
        grid_import_w: [gridImportW],
        grid_export_w: [gridExportW],
        pv_power: [Number(state.victron.pvTotalW ?? 0)],
        load_power: [Number(state.victron.selfConsumptionW ?? 0)],
        power_l1_w: [Number(state.meter.grid_l1_w ?? 0)],
        power_l2_w: [Number(state.meter.grid_l2_w ?? 0)],
        power_l3_w: [Number(state.meter.grid_l3_w ?? 0)]
      },
      // Aktuelle Systeminfo
      system: {
        timestamp: now.toISOString(),
        soc_pct: soc,
        battery_power_w: Number(state.victron.batteryPowerW ?? 0),
        pv_total_w: Number(state.victron.pvTotalW ?? 0),
        grid_total_w: gridTotal,
        grid_import_w: gridImportW,
        grid_export_w: gridExportW,
        grid_setpoint_w: Number(state.victron.gridSetpointW ?? 0),
        min_soc_pct: Number(state.victron.minSocPct ?? 0),
        self_consumption_w: Number(state.victron.selfConsumptionW ?? 0)
      },
      // EPEX-Preise (fuer EOS prediction import)
      prices: epexPriceArray()
    };
  }

  // -- EMHASS Integration --
  function emhassState() {
    const soc = Number(state.victron.soc ?? 0);
    const prices = epexPriceArray();

    return {
      // Aktuelle Werte fuer soc_init
      soc_init: soc / 100,
      battery_power_w: Number(state.victron.batteryPowerW ?? 0),
      pv_power_w: Number(state.victron.pvTotalW ?? 0),
      load_power_w: Number(state.victron.selfConsumptionW ?? 0),
      grid_power_w: Number(state.meter.grid_total_w ?? 0),
      // EPEX-Preise als Array (EUR/kWh) fuer load_cost_forecast
      load_cost_forecast: prices.map((p) => p.eur_kwh),
      // Timestamps dazu
      price_timestamps: prices.map((p) => p.ts_iso),
      // Preise als prod_price_forecast (Einspeiseverguetung, hier identisch)
      prod_price_forecast: prices.map((p) => p.eur_kwh),
      // System-Metadaten
      timestamp: new Date().toISOString(),
      grid_setpoint_w: Number(state.victron.gridSetpointW ?? 0),
      min_soc_pct: Number(state.victron.minSocPct ?? 0)
    };
  }

  // ── Meter Scan ───────────────────────────────────────────────────────
  async function runMeterScan(params = {}) {
    const cfg = getCfg();
    if (state.scan.running) throw new Error('scan already running');
    const p = { ...cfg.scan, ...params };
    p.start = Number(p.start);
    p.end = Number(p.end);
    p.step = Math.max(1, Number(p.step));
    p.quantity = Math.max(1, Math.min(125, Number(p.quantity)));

    state.scan.running = true;
    state.scan.updatedAt = Date.now();
    state.scan.params = p;
    state.scan.rows = [];
    state.scan.error = null;
    pushLog('scan_start', p);

    const rows = [];
    try {
      for (let addr = p.start; addr <= p.end; addr += p.step) {
        try {
          const regs = await ctx.scanTransport.mbRequest({
            host: p.host,
            port: p.port,
            unitId: p.unitId,
            fc: p.fc,
            address: addr,
            quantity: p.quantity,
            timeoutMs: p.timeoutMs
          });
          const hasNonZero = regs.some((x) => Number(x) !== 0);
          if (!p.onlyNonZero || hasNonZero) rows.push({ addr, regs, s16: regs.map((v) => s16(v)) });
        } catch (e) {
          rows.push({ addr, error: e.message });
        }
        if (rows.length >= 1000) break;
      }
      state.scan.rows = rows;
      pushLog('scan_done', { rows: rows.length });
    } catch (e) {
      state.scan.error = e.message;
      pushLog('scan_error', { error: e.message });
    } finally {
      state.scan.running = false;
      state.scan.updatedAt = Date.now();
    }
  }

  // ── Config helpers ───────────────────────────────────────────────────
  // SEC-01: REDACTED_PATHS + redactConfig imported from config-redaction.js (shared module)

  function configMetaPayload() {
    const loadedConfig = ctx.getLoadedConfig();
    return {
      path: ctx.getConfigPath(),
      exists: loadedConfig.exists,
      valid: loadedConfig.valid,
      parseError: loadedConfig.parseError,
      needsSetup: loadedConfig.needsSetup,
      // Kaputte config.json: Oberfläche warnt, Speichern braucht die Bestätigung
      // (confirmOverwriteBrokenConfig). Nur der Dateiname der Sicherung.
      broken: loadedConfig.broken === true,
      brokenCopy: loadedConfig.brokenCopyPath ? path.basename(loadedConfig.brokenCopyPath) : null,
      warnings: loadedConfig.warnings || []
    };
  }

  // D-27: the manufacturer <select> options come from the actual hersteller/
  // folder (a newly dropped profile is selectable without a code change). The
  // shared CONFIG_DEFINITION constant stays untouched — shallow-copy the field.
  function definitionWithManufacturerOptions() {
    const definition = ctx.getConfigDefinition();
    const fields = Array.isArray(definition?.fields) ? definition.fields : null;
    if (!fields) return definition;
    return {
      ...definition,
      fields: fields.map((field) => (
        field?.path === 'manufacturer'
          ? { ...field, options: listManufacturerProfiles(ctx) }
          : field
      ))
    };
  }

  // Export: die Zeitplan-Regeln von Hand liegen nicht in der Config, gehören
  // aber in eine Sicherung bzw. zum Geräte-Tausch (Import übernimmt sie).
  function withScheduleRules(exported) {
    const rules = ctx.getManualScheduleRules?.();
    if (!Array.isArray(rules)) return exported;
    return { ...exported, schedule: { ...(exported.schedule || {}), rules } };
  }

  function configApiPayload() {
    const cfg = getCfg();
    return {
      ok: true,
      meta: configMetaPayload(),
      config: redactConfig(ctx.getRawCfg()),
      effectiveConfig: redactConfig(cfg),
      definition: definitionWithManufacturerOptions(),
      // Quelle und Stand der anzulegenden Werte (Einstellungen → Strompreise →
      // Marktprämie). Öffentliche Daten, keine Geheimnisse.
      referenceData: { applicableValues: applicableValueStatusPayload() }
    };
  }

  function applicableValueStatusPayload() {
    try { return ctx.getApplicableValueStatus?.() ?? null; } catch { return null; }
  }

  // ── First-run onboarding (Aurora setup wizard) ───────────────────────
  // Secrets-free prefill for onboarding.html. Returns ONLY what the wizard
  // needs to render — current manufacturer, the Victron host (if pre-seeded by
  // an integrator) and forecast coordinates. NEVER the apiToken or any
  // credential; the token is handed out exactly once by completeSetup().
  // Antwort auf einen verweigerten Speichervorgang über eine kaputte config.json.
  function configBrokenBody(e) {
    const brokenCopy = e?.brokenCopyPath ? path.basename(e.brokenCopyPath) : null;
    return {
      ok: false,
      error: 'config_broken',
      brokenCopy,
      detail: brokenCopy
        ? `Die config.json auf der Box ist kaputt und wurde nicht überschrieben. Ihr Stand ist als ${brokenCopy} gesichert. Speichern ersetzt sie durch die Vorgaben plus deine Eingabe — nur nach ausdrücklicher Bestätigung.`
        : 'Die config.json auf der Box ist kaputt und konnte nicht gesichert werden — sie wird nicht überschrieben.',
    };
  }

  function setupStatePayload() {
    const cfg = getCfg();
    const loc = (cfg.forecast && typeof cfg.forecast.location === 'object') ? cfg.forecast.location : {};
    const host = cfg.victron && typeof cfg.victron.host === 'string' ? cfg.victron.host : '';
    // A placeholder host from config.example.json ("192.168.x.x") must not
    // pre-fill as if it were a real address — treat it as empty for the wizard.
    const realHost = /x\.x$/i.test(host) ? '' : host;
    return {
      ok: true,
      needsSetup: !!ctx.needsSetup(),
      // Kaputte config.json: der Assistent warnt und verlangt eine Bestätigung,
      // bevor er sie überschreibt. Ohne Parser-Text (könnte Inhalt zeigen).
      configBroken: ctx.getLoadedConfig?.()?.broken === true,
      brokenCopy: ctx.getLoadedConfig?.()?.brokenCopyPath ? path.basename(ctx.getLoadedConfig().brokenCopyPath) : null,
      manufacturer: cfg.manufacturer || 'victron',
      victronHost: realHost,
      location: {
        latitude: Number.isFinite(Number(loc.latitude)) ? Number(loc.latitude) : null,
        longitude: Number.isFinite(Number(loc.longitude)) ? Number(loc.longitude) : null
      }
    };
  }

  // Finisher for the onboarding wizard. Merges the minimal plant config onto the
  // FULL current raw config (saveAndApplyConfig REPLACES, never merges — see the
  // config-save-replaces memory rule), marks setupCompleted=true (which closes
  // the needsSetup window), then returns the box's real apiToken so the browser
  // can claim it. The caller has already enforced needsSetup + LAN/loopback.
  function completeSetup(req, res, body) {
    const input = (body && typeof body === 'object') ? body : {};
    // victronHost: required. Bare host/IP only — reject schemes, paths, creds,
    // whitespace. IPv6 (colons) is allowed; the real check is the live connect.
    const rawHost = typeof input.victronHost === 'string' ? input.victronHost.trim() : '';
    if (!rawHost || rawHost.length > 255 || /\s/.test(rawHost) || /[/\\@]/.test(rawHost)) {
      return json(res, 400, { ok: false, error: 'invalid_victron_host' });
    }
    // location: optional, but both coordinates must arrive together when present.
    let latitude = null;
    let longitude = null;
    const locIn = (input.location && typeof input.location === 'object') ? input.location : {};
    const present = (v) => v !== undefined && v !== null && v !== '';
    if (present(locIn.latitude) || present(locIn.longitude)) {
      latitude = Number(locIn.latitude);
      longitude = Number(locIn.longitude);
      if (!Number.isFinite(latitude) || latitude < -90 || latitude > 90
        || !Number.isFinite(longitude) || longitude < -180 || longitude > 180) {
        return json(res, 400, { ok: false, error: 'invalid_location' });
      }
    }
    const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
    // D-27: keep a pre-seeded manufacturer (integrator configured e.g.
    // 'bridge-mqtt' before first boot) instead of force-resetting to victron —
    // the wizard itself has no manufacturer step, so overwriting here would
    // silently undo the pre-provisioning.
    next.manufacturer = (typeof next.manufacturer === 'string' && next.manufacturer.trim())
      ? next.manufacturer
      : 'victron';
    next.victron = (next.victron && typeof next.victron === 'object') ? next.victron : {};
    next.victron.host = rawHost;
    if (latitude !== null) {
      next.forecast = (next.forecast && typeof next.forecast === 'object') ? next.forecast : {};
      next.forecast.location = (next.forecast.location && typeof next.forecast.location === 'object')
        ? next.forecast.location : {};
      next.forecast.location.latitude = latitude;
      next.forecast.location.longitude = longitude;
    }
    next.setupCompleted = true;
    let result;
    try {
      result = ctx.saveAndApplyConfig(next, { overwriteBroken: input.confirmOverwriteBrokenConfig === true });
    } catch (e) {
      if (e?.code === 'CONFIG_BROKEN') {
        pushLog('setup_complete_config_broken', { brokenCopy: e.brokenCopyPath ? path.basename(e.brokenCopyPath) : null }, actorContext(req));
        return json(res, 409, configBrokenBody(e));
      }
      pushLog('setup_complete_failed', { error: e?.message || 'save_failed' }, actorContext(req));
      return json(res, 500, { ok: false, error: 'setup_save_failed' });
    }
    // The fresh-box bootstrap-token takeover window is moot once setup is done.
    consumeBootstrapToken();
    pushLog('setup_completed', {
      victronHost: 'set',
      location: latitude !== null,
      restartRequired: !!result.restartRequired
    }, actorContext(req));
    // Hand the browser the real token ONCE so it authenticates from here on.
    // This is the only path that emits getCfg().apiToken un-redacted, reachable
    // only inside the now-closing needsSetup + LAN window.
    return json(res, 200, {
      ok: true,
      apiToken: getCfg().apiToken || '',
      restartRequired: !!result.restartRequired,
      redirect: '/'
    });
  }

  // ── Status / History builders ────────────────────────────────────────
  function buildApiStatusResponse(now = Date.now()) {
    const payload = buildWorkerBackedStatusResponse({
      cachedStatus: ctx.getCachedRuntimeStatusPayload(),
      fallbackStatus: ctx.buildFallbackStatusPayload(now),
      setup: configMetaPayload(),
      runtime: ctx.buildRuntimeRouteMeta(now)
    });
    // Review 2026-06-10 (B7 Lösung 2): Leitstand-Banner-Quelle. liteStatus()
    // liest nur In-Memory-Felder (kein fs, kein uiToken) — sicher im 3s-Poll.
    payload.supportTunnel = ctx.supportTunnel?.liteStatus?.() ?? null;
    // T-0099 NOT-HALT: in-memory only, safe in the 3 s poll. Drives the
    // Leitstand emergency-stop button + sticky banner.
    payload.emergencyStop = {
      active: !!state.ctrl.discretionaryWritesPaused,
      pausedAt: state.ctrl.pausedAt || null,
      // 'operator' | 'control_state_unreadable' (Start im Not-Halt, fail-safe)
      reason: state.ctrl.discretionaryWritesPaused ? (state.ctrl.pausedReason || 'operator') : null,
      // Was im Not-Halt ausgesetzt ist (Christin 10.11.2026, policy.js).
      suspended: state.ctrl.discretionaryWritesPaused ? notHaltSuspendedLabels() : []
    };
    // Zweite GX-Anlage am selben Anschluss (services/multi-gx), nur In-Memory.
    // Im Runtime-Worker-Betrieb steht der Zustand im Worker → hier null.
    payload.multiGx = state.multiGx ?? null;
    // Zweiter Sungrow-WR (Master/Slave-Parallelbetrieb): die sanitierte Slave-Zusammenfassung (ohne LAN-IP) und
    // die System-Summen reisen im Victron-Snapshot (runtime-state Whitelist) zuverlässig auch im Split-Prozess.
    // Zusätzlich als Top-Level, damit die App sie ohne Umweg findet.
    payload.sungrowSecond = payload.victron?.sungrowSecond ?? null;
    // Sungrow-EMS-Zustand (Master und — bei Split-Steuerung — Slave) für die Wechselrichter-Kachel: EMS-Modus,
    // Befehl/Leistung, Besitz, Herzschlag (Soll/erkannte FC). Nur In-Memory; im Runtime-Worker-Betrieb hier null.
    payload.sungrowEms = state.ctrl?.sungrowEms ?? null;
    payload.sungrowEmsSlave = state.ctrl?.sungrowEmsSlave ?? null;
    // Akku-Aktuatoren weiterer Hersteller (services/inverter/battery-actuator-host.js), je emulate-Name.
    payload.batteryActuators = state.ctrl?.batteryActuators ?? null;
    // M14b: Tagesbudget des dvControl-Einspeise-Sequenzpfads (13074/13087/13088/
    // 31222) — getrennt vom 13050-EMS-Budget. Für die WR-Kachel neben „Writes heute".
    payload.dvSeqBudget = state.ctrl?.dvSeqBudget ?? null;
    // Victron device alarms (read-only display). Source is payload.victron.alarms,
    // which the POLLER (possibly a separate runtime-worker process) writes and
    // which reaches here through the runtime IPC snapshot — NOT web-process-local
    // `state` (unlike emergencyStop, which is web-process state.ctrl). Reading
    // local state here would be permanently empty in split-process mode.
    payload.victronAlarms = buildVictronAlarmsPayload(
      payload.victron?.alarms,
      now,
      getCfg().victron?.alarms?.pollIntervalMs
    );
    // T-FREEZE Einfrier-Wächter (2026-07-24): eingefrorene Live-Werte trotz
    // erfolgreicher Reads. Quelle ist wie bei den Alarmen der POLLER-Snapshot
    // (payload.victron.freeze), nicht das Web-Prozess-`state` — sonst bliebe das
    // Banner im Split-Prozess-Betrieb dauerhaft leer.
    payload.telemetryFreeze = payload.victron?.freeze || null;
    // Netzspannung L1–L3 + Frequenz (services/grid-voltage.js): Rohwert steht in
    // payload.victron.gridVoltage, hier die Frische nach der Server-Uhr (Leitstand).
    payload.gridVoltage = freshGridVoltage(payload.victron?.gridVoltage, now);
    // Systemhinweise (Einspeisegrenze, unbekannter DV-Befehl, Speicherplatz …):
    // Leitstand zeigt sie als Hinweisleiste (app.js renderSystemWarnings).
    payload.systemWarnings = Array.isArray(state.systemWarnings)
      ? state.systemWarnings.map((w) => ({
        id: String(w.id || ''), message: String(w.message || ''),
        ...(w.severity === 'error' ? { severity: 'error' } : {}),
      }))
      : [];
    // Kennungsprobe des Herstellerprofils (E10): Ergebnis aus dem POLLER-Snapshot (wie telemetryFreeze), und jedes
    // Ergebnis außer „bestanden“ als Hinweis in der Leiste — dort steht, was ausgeblendet bzw. ungeprüft ist.
    payload.identityProbe = payload.victron?.identityProbe || null;
    if (payload.identityProbe && payload.identityProbe.status !== 'ok' && payload.identityProbe.text) {
      payload.systemWarnings.push({ id: 'identity_probe', message: String(payload.identityProbe.text) });
    }
    // T-CROSSCHECK (2026-07-25): Widerspruch der beiden Datenwege — gleiche
    // Snapshot-Quelle wie oben (Poller-Prozess), nicht das Web-state.
    payload.telemetrySourceMismatch = payload.victron?.sourceMismatch || null;
    // Lizenz-kWp-Cap (T-LICENSE-KWP-GATING): angezeigte Live-PV auf die lizenzierte
    // kWp kappen. payload.victron ist ein FRISCHER Snapshot (buildVictronSnapshot/
    // IPC), nie die Quelle state.victron — der Steuerungspfad bleibt unberührt.
    // No-op wenn kein Pro-Key mit max_kwp aktiv (getCapKwp()→null).
    const capKwp = licenseService?.getCapKwp?.();
    const pvCapW = Number.isFinite(capKwp) && capKwp > 0 ? capKwp * 1000 : null;
    if (pvCapW != null) capVictronPvForDisplay(payload.victron, pvCapW);
    // Tag/Nacht (Christin 2026-07-08): treibt den Leitstand-Powerflow-Foto-Hintergrund.
    payload.isDay = ctx.getIsDay?.(now) ?? null;
    return payload;
  }

  function buildApiHistoryImportStatusResponse() {
    const cfg = getCfg();
    return buildHistoryImportStatusResponse({
      cachedStatus: ctx.getCachedRuntimeStatusPayload(),
      fallbackTelemetryEnabled: !!cfg.telemetry?.enabled,
      fallbackHistoryImport: ctx.historyImportManager?.getStatus?.() || null
    });
  }

  // ── Static file serving ──────────────────────────────────────────────
  // W1 (Strix-Fund 30.10.2026): existsSync ist auch für Verzeichnisse wahr;
  // das Lesen scheiterte dann verzögert mit EISDIR — ungefangen beendete das
  // den Prozess (ein Aufruf von /assets genügte). Nur reguläre Dateien
  // ausliefern, Lesefehler des Streams abfangen.
  function isServableFile(file) {
    try { return fs.statSync(file).isFile(); } catch { return false; }
  }

  // Gegenprüfung zu W1: Kopfzeilen erst, wenn die Datei offen ist — sonst
  // gab eine unlesbare Datei (EACCES, zwischen stat und open gelöscht) einen
  // Verbindungsabbruch statt 404. pipeline statt pipe: bricht der Client ab,
  // wird der Lese-Stream zerstört (pipe ließ den Dateideskriptor offen —
  // ohne Token wiederholbar bis EMFILE).
  function pipeFile(res, file, headers) {
    // Gegenprüfung f1a2d515 (P2): bei HTTP-Pipelining warten spätere Antworten
    // auf ihre Verbindung; öffneten sie die Datei sofort, blieb sie nach einem
    // Verbindungsabbruch für immer offen (wartende Antworten bekommen kein
    // close). Darum erst öffnen, wenn die Antwort an der Reihe ist.
    if (!res.socket && typeof res.once === 'function' && res.req?.socket) {
      const sock = res.req.socket;
      const onClose = () => res.removeListener?.('socket', start);
      // Beim Start den close-Listener wieder abnehmen — sonst sammelten sich
      // auf Keep-Alive-Verbindungen Listener an (Gegenprüfung eac86325).
      const start = () => { sock.removeListener?.('close', onClose); pipeFileNow(res, file, headers); };
      res.once('socket', start);
      sock.once?.('close', onClose);
      return;
    }
    pipeFileNow(res, file, headers);
  }

  function pipeFileNow(res, file, headers) {
    const stream = fs.createReadStream(file);
    stream.once('error', () => {
      if (!res.headersSent) text(res, 404, 'not found');
      else res.destroy?.();
    });
    stream.once('open', () => {
      res.writeHead(200, headers);
      pipeline(stream, res, () => { /* Abbruch/Fehler: pipeline hat beide Seiten geschlossen */ });
    });
    res.once?.('close', () => { if (!stream.destroyed) stream.destroy(); });
    // Gegenprüfung zu 1bc645ab (P2): ein Client, der nicht liest, aber
    // verbunden bleibt, hielt Deskriptor und Socket sonst unbegrenzt (der
    // Server setzt kein Timeout). Die Grenze misst Schreibfortschritt: ein
    // Client, der so langsam liest, dass 30 s lang kein Block abfließt, wird
    // ebenfalls getrennt (Gegenprüfung f1a2d515, P3 — der Browser lädt neu).
    res.setTimeout?.(Number(ctx.staticIdleTimeoutMs) > 0 ? Number(ctx.staticIdleTimeoutMs) : 30_000, () => {
      if (!stream.destroyed) stream.destroy();
      res.destroy?.();
    });
  }

  function servePage(res, filename) {
    const appDir = ctx.getAppDir();
    const publicDir = path.resolve(appDir, 'public');
    const file = path.resolve(publicDir, filename);
    if (!file.startsWith(publicDir + path.sep) && file !== publicDir) return text(res, 400, 'bad path');
    if (!isServableFile(file)) return text(res, 404, 'not found');
    const cacheControl = (filename === 'setup.html' || filename === 'onboarding.html') ? 'no-store' : 'no-cache';
    pipeFile(res, file, { ...SECURITY_HEADERS, 'content-type': 'text/html; charset=utf-8', 'cache-control': cacheControl });
  }

  function serveStatic(req, res) {
    const appDir = ctx.getAppDir();
    const urlPath = new URL(req.url, 'http://localhost').pathname;
    // M-1 (Plan 16-03): decodeURIComponent throws a URIError on a malformed
    // `%` escape (e.g. `/%E0%A4%A`) — caught here it would otherwise bubble
    // to an uncaught 500. A `%00` decodes into a NUL byte which fs rejects
    // with ERR_INVALID_ARG_VALUE → another 500. Both are bad client input,
    // not server faults, so they map to 400.
    let reqPath;
    if (urlPath === '/') {
      reqPath = '/index.html';
    } else {
      try {
        reqPath = decodeURIComponent(urlPath);
      } catch {
        return text(res, 400, 'bad path');
      }
      if (reqPath.includes('\0')) return text(res, 400, 'bad path');
    }
    const publicDir = path.resolve(appDir, 'public');
    const file = path.resolve(publicDir, reqPath.replace(/^\/+/, ''));
    if (!file.startsWith(publicDir + path.sep) && file !== publicDir) return text(res, 400, 'bad path');
    if (!isServableFile(file)) return text(res, 404, 'not found');
    const ext = path.extname(file).toLowerCase();
    const mime = {
      '.html': 'text/html; charset=utf-8',
      '.js': 'application/javascript; charset=utf-8',
      '.css': 'text/css; charset=utf-8',
      '.json': 'application/json; charset=utf-8',
      '.svg': 'image/svg+xml',
      '.png': 'image/png',
      '.webp': 'image/webp',
      '.ico': 'image/x-icon'
    }[ext] || 'application/octet-stream';
    let cacheControl;
    if (ext === '.html') {
      cacheControl = (reqPath.includes('setup') || reqPath.includes('onboarding')) ? 'no-store' : 'no-cache';
    } else if (reqPath === '/sw.js') {
      cacheControl = 'no-store';
    } else if (ext === '.js' || ext === '.css') {
      cacheControl = 'no-cache';
    }
    pipeFile(res, file, { ...SECURITY_HEADERS, 'content-type': mime, ...(cacheControl && { 'cache-control': cacheControl }) });
  }

  // ── T-INSTALLER-PORTAL: /api/installer/* ──────────────────────────────
  // Installateurs-Portal-Gegenstelle. Trust-Modell (analog Support-Tunnel,
  // nichts geht ohne Kunden-Opt-In):
  //   1. Portal registriert sein X.509-Zertifikat (POST register, WAN-offen,
  //      rate-limited) → Anlage legt "pending" an + erzeugt Kopplungs-Code.
  //   2. Kunde bestätigt den Code in der DVhub-Oberfläche (confirm/revoke/
  //      list laufen durch das normale checkAuth-Gate: LAN oder Bearer).
  //   3. Portal loggt sich per Challenge/Response (Signieren mit dem Private
  //      Key, der niemals das Portal verlässt) → kurzlebiges Session-Token.
  //   4. Daten-Endpunkte (Status/Alarme/Historie/Updates/Support-Tunnel)
  //      verlangen das Session-Token im Header X-Installer-Session.
  // Transportverschlüsselung: TLS (HTTPS-Listener bzw. Support-Tunnel-Relay).
  // Die Sektion liegt ABSICHTLICH vor dem globalen checkAuth-Gate und
  // gate-ved sich pro Endpunkt selbst — Portal-Calls kommen von extern (WAN),
  // Kunden-Calls delegieren an checkAuth.
  const INSTALLER_SESSION_HEADER = 'x-installer-session';
  const INSTALLER_ERR_STATUS = {
    name_required: 400, invalid_certificate: 400, certificate_expired: 400,
    certificate_not_yet_valid: 400, unsupported_key: 400,
    installer_limit_reached: 409, installer_pending_limit: 429,
    pairing_code_expired: 410, installer_not_found: 404,
    installer_not_pending: 409, pairing_code_invalid: 403,
    installer_not_active: 403, challenge_unknown: 401,
    challenge_mismatch: 401, signature_invalid: 401,
  };
  // Lese-/Steuer-Endpunkte werden auf die bestehenden internen Routen
  // delegiert (Loopback, Bearer = apiToken) — eine Quelle der Wahrheit für
  // Status-Historie-Update-Tunnel-Semantik (inkl. service-actions-Gate,
  // Semver-Downgrade-Guard, Tunnel-Regeln).
  const INSTALLER_DELEGATE = {
    'GET /api/installer/status': '/api/status',
    'GET /api/installer/history/summary': '/api/history/summary',
    'GET /api/installer/history/raw': '/api/history/raw',
    'GET /api/installer/updates/check': '/api/admin/update/check',
    'POST /api/installer/updates/apply': '/api/admin/update/apply',
    'GET /api/installer/support-tunnel/status': '/api/support/tunnel/status',
    'POST /api/installer/support-tunnel/open': '/api/support/tunnel/open',
    'POST /api/installer/support-tunnel/close': '/api/support/tunnel/close',
    // Lizenz für den Kunden einspielen — geht auch OHNE aktive Pro-Lizenz.
    'POST /api/installer/license/activate': '/api/license/activate',
  };
  // Mit gültiger Lizenz auch dann erlaubt, wenn Pro nur wegen der Anlagengröße
  // gesperrt ist (Christin 29.11.2026). „Update einspielen“ gehört dazu:
  // Updates sind keine Pro-Funktion (auf der Box gehen sie ohne Lizenz), und
  // ohne sie bliebe die Suche für Kunden folgenlos, die selbst nicht
  // aktualisieren können. Die eigenen Freigaben (allowTunnel, allowUpdates)
  // und die Sperre gegen ältere Versionen gelten unverändert. Status und
  // Historie fehlen hier absichtlich: sie brauchen aktives Pro.
  const INSTALLER_SUPPORT_ROUTES = new Set([
    'GET /api/installer/updates/check',
    'POST /api/installer/updates/apply',
    'GET /api/installer/support-tunnel/status',
    'POST /api/installer/support-tunnel/open',
    'POST /api/installer/support-tunnel/close',
  ]);

  // CSRF-Nonce für die Einstellungs-Kacheln Datenspende + Eingang HA/Loxone
  // (gleiches Prinzip wie der Installateurs-Portal-Nonce): nur per GET lesbar, cross-origin nicht,
  // innerhalb der TTL mehrfach nutzbar, danach rotiert er.
  const uiNonce = (() => {
    let token = null;
    let at = 0;
    const TTL = 10 * 60_000;
    return {
      issue() {
        if (!token || Date.now() - at > TTL) { token = crypto.randomBytes(16).toString('hex'); at = Date.now(); }
        return token;
      },
      check(candidate) {
        if (!token || typeof candidate !== 'string' || Date.now() - at > TTL) return false;
        const a = Buffer.from(candidate), b = Buffer.from(token);
        return a.length === b.length && crypto.timingSafeEqual(a, b);
      },
    };
  })();

  function installerHasValidBearer(req) {
    const expectedTok = getCfg().apiToken;
    if (typeof expectedTok !== 'string' || expectedTok.length === 0) return false;
    const m = /^Bearer\s+(.+)$/i.exec(String(req.headers?.authorization || ''));
    if (!m) return false;
    const got = Buffer.from(m[1]);
    const want = Buffer.from(expectedTok);
    return got.length === want.length && crypto.timingSafeEqual(got, want);
  }

  function installerErr(res, e) {
    const code = String(e && e.message || 'internal_error').split(':')[0];
    const status = INSTALLER_ERR_STATUS[code] || 500;
    return json(res, status, { ok: false, error: code });
  }

  // Loopback-Delegierung an eine bestehende DVhub-Route. Status/Content-Type/
  // Body werden unverändert durchgereicht. Host-Header wird gespiegelt, damit
  // die Host-Allowlist-Prüfung des Servers nicht scheitert.
  function delegateToInternal(req, res, targetPath, { method = 'GET', body = null, search = '' } = {}) {
    const cfg = getCfg();
    const port = Number(cfg.httpPort) || 80;
    return new Promise((resolve) => {
      let settled = false;
      const done = (v) => { if (!settled) { settled = true; resolve(v); } };
      const headers = {
        host: req.headers.host || `127.0.0.1:${port}`,
        authorization: 'Bearer ' + (cfg.apiToken || ''),
        'x-dvhub-installer': '1',
      };
      if (body != null) {
        headers['content-type'] = 'application/json';
        headers['content-length'] = String(Buffer.byteLength(body));
      }
      const upstream = http.request({ host: '127.0.0.1', port, path: targetPath + (search || ''), method, headers }, (up) => {
        const chunks = [];
        up.on('data', (c) => chunks.push(c));
        up.on('end', () => {
          const buf = Buffer.concat(chunks);
          res.writeHead(up.statusCode, {
            ...SECURITY_HEADERS,
            'content-type': up.headers['content-type'] || 'application/json',
          });
          res.end(buf);
          done(true);
        });
      });
      upstream.on('error', (e) => {
        pushLog('installer_delegate_failed', { path: targetPath, error: String(e.message || e).slice(0, 200) });
        json(res, 502, { ok: false, error: 'installer_delegate_failed' });
        done(false);
      });
      // Update-Apply läuft synchron (git, npm install ≤60 s, Migrationen ≤120 s)
      // — 20 s würden ein laufendes Update als Fehler melden.
      const timeoutMs = targetPath === '/api/admin/update/apply' ? 10 * 60_000 : 20_000;
      upstream.setTimeout(timeoutMs, () => { upstream.destroy(new Error('timeout')); });
      if (body != null) upstream.write(body);
      upstream.end();
    });
  }

  // Session-Gate für die Daten-Endpunkte. Liefert die Session oder null
  // (Antwort ist dann schon gesendet). Revocation wirkt sofort, da der Store
  // bei jedem Call gegengeprüft wird.
  function installerSessionGate(req, res) {
    const portal = ctx.installerPortal;
    if (!portal || !portal.enabled()) {
      json(res, 503, { ok: false, error: 'installer_portal_disabled' });
      return null;
    }
    const sess = portal.verifySession(req.headers[INSTALLER_SESSION_HEADER]);
    if (!sess) {
      pushLog('installer_auth_failed', { path: req.url }, actorContext(req));
      json(res, 401, { ok: false, error: 'installer_session_invalid' });
      return null;
    }
    portal.touchSession(sess.installerId);
    return sess;
  }

  async function handleInstallerRequest(req, res, url) {
    const portal = ctx.installerPortal;
    if (!portal) return json(res, 503, { ok: false, error: 'installer_portal_unavailable' });
    if (!checkRateLimit(req, res)) return;
    const p = url.pathname;
    const method = req.method;

    // ── Portal-seitig (WAN erlaubt, durch Pairing/Signaturen abgesichert) ──
    if (p === '/api/installer/register' && method === 'POST') {
      if (!portal.enabled()) return json(res, 503, { ok: false, error: 'installer_portal_disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      try {
        const r = portal.register({ name: body.name, company: body.company, certPem: body.cert });
        return json(res, r.alreadyRegistered ? 200 : 201, {
          ok: true,
          installerId: r.installer.id,
          status: r.installer.status,
          // Kopplungs-Code nur solange pending. Der Installateur nennt ihn dem
          // Kunden; aktiv wird die Kopplung erst durch dessen confirm (checkAuth).
          pairingCode: r.pairingCode || null,
          hint: r.installer.status === 'pending'
            ? 'kopplungscode_bestaetigt_den_kunden_in_seiner_dvhub_oberflaeche'
            : null,
          installer: r.installer,
        });
      } catch (e) { return installerErr(res, e); }
    }
    if (p === '/api/installer/login/challenge' && method === 'POST') {
      if (!portal.enabled()) return json(res, 503, { ok: false, error: 'installer_portal_disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      try {
        return json(res, 200, { ok: true, ...portal.issueChallenge(body.installerId) });
      } catch (e) { return installerErr(res, e); }
    }
    if (p === '/api/installer/login' && method === 'POST') {
      if (!portal.enabled()) return json(res, 503, { ok: false, error: 'installer_portal_disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      try {
        return json(res, 200, { ok: true, ...portal.verifyLogin({
          installerId: body.installerId, challenge: body.challenge, signature: body.signature,
        }) });
      } catch (e) { return installerErr(res, e); }
    }

    // ── Kunden-seitig (LAN oder API-Token über das normale checkAuth) ──────
    if (p === '/api/installer/list' || p === '/api/installer/confirm'
        || p === '/api/installer/revoke' || p === '/api/installer/settings'
        || p === '/api/installer/client/pair' || p === '/api/installer/client/status'
        || p === '/api/installer/client/disconnect') {
      if (!checkAuth(req, res)) return;
      // Pull-Pfad (NAT-Modell): Anlage meldet sich AUSGEHEND beim Online-Portal.
      const ipc = ctx.installerPortalClient;
      // CSRF-Gate für privilegien-erweiternde Aufrufe: gültiger Bearer ODER
      // der UI-Nonce aus GET /api/installer/settings (siehe installer-portal.js).
      const csrfOk = (body) => installerHasValidBearer(req) || portal.checkUiToken(body?.uiToken);
      const csrfFail = () => json(res, 403, {
        ok: false, error: 'ui_token_required',
        detail: 'Sicherheits-Token fehlt oder abgelaufen — Seite neu laden und erneut versuchen.',
      });
      if (p === '/api/installer/client/status' && method === 'GET') {
        const st = ipc ? ipc.status() : { paired: false };
        st.applianceId = portal.applianceId();
        return json(res, 200, { ok: true, ...st });
      }
      if (p === '/api/installer/client/disconnect' && method === 'POST') {
        if (!ipc) return json(res, 503, { ok: false, error: 'installer_portal_unavailable' });
        return json(res, 200, ipc.disconnect());
      }
      if (p === '/api/installer/client/pair' && method === 'POST') {
        if (!ipc) return json(res, 503, { ok: false, error: 'installer_portal_unavailable' });
        const body = await readJsonBody(req, res);
        if (body === null) return;
        if (!csrfOk(body)) return csrfFail();
        // Portal-Kopplung darf der Fern-Support (Christin 04.11.2026) —
        // aber nur, wenn der Kunde den Portal-Zugang schon eingeschaltet hat:
        // Einschalten und „Installateur darf Tunnel öffnen“ sind seine
        // Einwilligung (services/support-tunnel-policy.js).
        if ((!portal.enabled() || (body.allowTunnel === true && portal.permissions?.()?.allowTunnel !== true))
          && denySupportConsent(req, res, 'installer_portal_grant')) return;
        try {
          const r = await ipc.claim({
            portalUrl: body.portalUrl,
            pairingCode: body.pairingCode,
            name: body.name,
          });
          // Der Kunde hat die Kopplung selbst gestartet — das ist die
          // Zustimmung zum Portal-Zugang. Ist der (ab Werk aus) Schalter noch
          // aus, schalten wir ihn jetzt ein, sonst würde der Client nie pollen.
          // Fern-Support-Haken im Kopplungsdialog (2026-10-14): Der Kunde
          // erlaubt dem Portal gleich beim Koppeln, bei Bedarf den Tunnel zu
          // öffnen — dann muss er die Einstellung später nicht suchen.
          // Nur einschalten, nie stillschweigend ausschalten.
          const wantTunnel = body.allowTunnel === true && portal.permissions?.()?.allowTunnel !== true;
          if (!portal.enabled() || wantTunnel) {
            const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
            next.installerPortal = { ...(next.installerPortal || {}), enabled: true, ...(body.allowTunnel === true ? { allowTunnel: true } : {}) };
            ctx.saveAndApplyConfig(next);
            pushLog('installer_portal_setting_changed', { enabled: true, ...(body.allowTunnel === true ? { allowTunnel: true } : {}), via: 'client_pair' }, actorContext(req));
          }
          return json(res, 200, { ok: true, ...r });
        } catch (e) {
          const code = String(e.message || 'internal_error').split(':')[0];
          const hints = {
            portal_url_not_allowed: 400, pairing_code_invalid: 400,
            appliance_id_missing: 503, pairing_not_found: 404, pairing_code_mismatch: 403,
            pairing_already_claimed: 409, pairing_declined: 409,
            pairing_code_expired: 410, pairing_locked: 429, rate_limited: 429,
            pairing_cancelled: 409,
          };
          const status = hints[code] || (/claim_http_/.test(code) ? 502 : (/fetch|timeout|ECONN|ENOTFOUND/i.test(code) ? 502 : 500));
          pushLog('installer_portal_pair_failed', { error: code }, actorContext(req));
          return json(res, status, { ok: false, error: code });
        }
      }
      if (p === '/api/installer/settings' && method === 'GET') {
        const ipCfg = getCfg().installerPortal || {};
        return json(res, 200, {
          ok: true,
          enabled: portal.enabled(),
          ...portal.permissions(),
          sessionTtlMin: ipCfg.sessionTtlMin || 60,
          uiToken: portal.issueUiToken(),
        });
      }
      if (p === '/api/installer/settings' && method === 'POST') {
        // Schalter im UI: installerPortal.{enabled,allowTunnel,allowUpdates}
        // patchen (gleiches Raw-Cfg-Klon-Muster wie /api/admin/update/channel).
        // Wirkt sofort, ohne Neustart — die Gates lesen live getCfg().
        const body = await readJsonBody(req, res);
        if (body === null) return;
        const patch = {};
        for (const k of ['enabled', 'allowTunnel', 'allowUpdates']) {
          if (body[k] === undefined) continue;
          if (typeof body[k] !== 'boolean') return json(res, 400, { ok: false, error: `${k}_must_be_boolean` });
          patch[k] = body[k];
        }
        if (!Object.keys(patch).length) return json(res, 400, { ok: false, error: 'enabled_must_be_boolean' });
        // Nur Ausschalten ist privilegien-REDUZIEREND und geht immer (Kill-Switch).
        const onlyReducing = Object.values(patch).every((v) => v === false);
        // Strix T-0001: Freigaben für den Fernzugang erteilt der Kunde, nicht
        // der Support über den offenen Tunnel (allowTunnel hieße: jederzeit
        // wieder öffnen; services/support-tunnel-policy.js).
        if (!onlyReducing && denySupportConsent(req, res, 'installer_portal_grant')) return;
        if (!onlyReducing && !csrfOk(body)) return csrfFail();
        try {
          const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
          next.installerPortal = { ...(next.installerPortal || {}), ...patch };
          ctx.saveAndApplyConfig(next);
          // Ausschalten verwirft auch eine gerade laufende Kopplungs-Anfrage —
          // deren Erfolg würde den Zugang sonst wieder einschalten.
          if (patch.enabled === false) ctx.installerPortalClient?.cancelPending?.();
          pushLog('installer_portal_setting_changed', patch, actorContext(req));
          return json(res, 200, { ok: true, ...patch });
        } catch (e) {
          return json(res, 500, { ok: false, error: 'config_save_failed', detail: String(e.message || e).slice(0, 160) });
        }
      }
      if (p === '/api/installer/list' && method === 'GET') {
        // applianceId mitgeben: die Settings-UI zeigt sie dem Kunden als
        // Referenz fürs Portal (dort muss die Anlage zugeordnet werden).
        // Auch bei ausgeschaltetem Portal lesbar — die ID braucht der Kunde
        // gerade für die erste Kopplung, und Widerrufen muss immer gehen.
        return json(res, 200, { ok: true, enabled: portal.enabled(), applianceId: portal.applianceId(), installers: portal.list() });
      }
      if (p === '/api/installer/revoke' && method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        try {
          return json(res, 200, { ok: true, ...portal.revoke({ installerId: body.installerId }) });
        } catch (e) { return installerErr(res, e); }
      }
      if (!portal.enabled()) return json(res, 503, { ok: false, error: 'installer_portal_disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (p === '/api/installer/confirm' && method === 'POST' && !csrfOk(body)) return csrfFail();
      try {
        if (p === '/api/installer/confirm' && method === 'POST') {
          return json(res, 200, { ok: true, ...portal.confirm({ installerId: body.installerId, pairingCode: body.pairingCode }) });
        }
        return json(res, 405, { ok: false, error: 'method_not_allowed' });
      } catch (e) { return installerErr(res, e); }
    }

    // ── Installateur-seitig (Session-Token erforderlich) ────────────────────
    const sess = installerSessionGate(req, res);
    if (!sess) return;

    if (p === '/api/installer/info' && method === 'GET') {
      return json(res, 200, {
        ok: true,
        applianceId: portal.applianceId(),
        app: ctx.getAppVersion(),
        updateChannel: getCfg().updateChannel || 'stable',
        uptimeSec: Math.round(process.uptime()),
        installer: sess.installer,
      });
    }

    const delegateKey = `${method} ${p}`;
    const target = INSTALLER_DELEGATE[delegateKey];
    // Ohne gültige Lizenz darf das Portal nur eine Lizenz einspielen. Status
    // und Historie brauchen aktives Pro; Updates und Support-Tunnel gehen auch
    // mit gültiger Lizenz, deren Anlage zu groß ist.
    if (target && target !== '/api/license/activate') {
      const licensed = INSTALLER_SUPPORT_ROUTES.has(delegateKey)
        ? ctx.licenseService?.isSupportEligible?.()
        : ctx.licenseService?.isProActive?.();
      if (!licensed) return json(res, 403, { ok: false, error: 'license_required' });
    }
    // Eingreifende Aktionen brauchen eine eigene Kunden-Freigabe zusätzlich
    // zur Kopplung (Tunnel schließen bleibt immer erlaubt).
    const perms = portal.permissions();
    if (delegateKey === 'POST /api/installer/support-tunnel/open' && !perms.allowTunnel) {
      pushLog('installer_action_denied', { action: 'tunnel_open', installerId: sess.installerId }, actorContext(req));
      return json(res, 403, { ok: false, error: 'tunnel_not_permitted' });
    }
    if (delegateKey === 'POST /api/installer/updates/apply' && !perms.allowUpdates) {
      pushLog('installer_action_denied', { action: 'updates_apply', installerId: sess.installerId }, actorContext(req));
      return json(res, 403, { ok: false, error: 'updates_not_permitted' });
    }
    if (target) {
      const search = (method === 'GET') ? (url.search || '') : '';
      let body = null;
      if (method === 'POST') {
        const parsed = await readJsonBody(req, res);
        if (parsed === null) return; // Body-Leser hat schon geantwortet
        const out = { ...(parsed && typeof parsed === 'object' ? parsed : {}) };
        // Tunnel-open verlangt Bearer ODER Tunnel-UI-Nonce. Ohne apiToken
        // (tokenlose Installation) holen wir uns den Nonce in-process.
        if (target === '/api/support/tunnel/open') {
          delete out.uiToken;
          if (!getCfg().apiToken) out.uiToken = ctx.supportTunnel?.status?.()?.uiToken;
        }
        body = Buffer.from(JSON.stringify(out));
      }
      return delegateToInternal(req, res, target, { method, body, search });
    }
    return json(res, 404, { ok: false, error: 'not_found' });
  }

  // ── Messwert-Eingang HA/Loxone (HTTP-Push) ─────────────────────────────
  async function handleInputPush(req, res, url) {
    if (!checkRateLimit(req, res)) return;
    const push = ctx.inputPush;
    const transport = ctx.transport;
    if (!push || !transport) return json(res, 503, { ok: false, error: 'input_push_unavailable' });
    const keyOk = push.verifyKey(String(req.headers[INPUT_PUSH_HEADER] || ''));
    if (!keyOk && !installerHasValidBearer(req)) {
      pushLog('input_push_auth_failed', { path: url.pathname }, actorContext(req));
      return json(res, 401, { ok: false, error: 'push_key_invalid', hint: `Header ${INPUT_PUSH_HEADER} mit dem Push-Schlüssel aus den Einstellungen setzen` });
    }
    if (transport.type !== 'mqtt' || typeof transport.ingest !== 'function' || transport.schema !== 'dvhub') {
      return json(res, 409, { ok: false, error: 'input_push_inactive', hint: 'Hersteller-Profil „Universal (DVhub-MQTT-Schema: HA/Loxone)“ wählen' });
    }
    // Im getrennten Web-/Runtime-Betrieb liegt der gepollte Transport im
    // anderen Prozess — ein Push hier käme nie beim Poller an.
    if (ctx.processRole === 'web') return json(res, 503, { ok: false, error: 'input_push_split_process' });
    let fields;
    if (req.method === 'GET') {
      fields = Object.fromEntries(url.searchParams.entries());
    } else {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      fields = body && typeof body === 'object' && !Array.isArray(body) ? body : {};
    }
    const { values, errors } = parseInputPushFields(fields);
    if (!values.length) return json(res, 400, { ok: false, error: 'keine_gueltigen_werte', errors });
    const now = Date.now();
    const accepted = [];
    for (const v of values) if (transport.ingest(v.input, v.value, now)) accepted.push(v.field);
    return json(res, 200, { ok: true, accepted, errors });
  }

  // ── Main request handler ─────────────────────────────────────────────
  // Bereichs-Module (Aufteilung von routes-api.js, 2026-10-15).
  const configRoutes = createConfigRoutes({
    ctx, getCfg, pushLog, licenseService,
    json, downloadJson, readJsonBody,
    configApiPayload, configMetaPayload, configBrokenBody, withScheduleRules, migrationDirs,
    requireBootstrapToken, consumeBootstrapToken, isRfc1918OrLoopback,
    actorContext, deriveClientIp, validateApiTokenStrength, configChangeNeedsEosReplan, requestEosReplanAfterSave, ALLOWED_CONFIG_ROOTS,
    hasValidBearer, denySupportConsent,
  });
  const adminRoutes = createAdminRoutes({
    ctx, getCfg, pushLog,
    json, checkAuth, adminHealthPayload, execFileAsync, SECURITY_HEADERS,
    actorContext, deriveClientIp, tokenFingerprint, denySupportConsent,
    GIT_SHA_REF, SEMVER_TAG, compareSemverTag, selectLatestSemverTag, assertNoDowngrade, listReachableReleaseTags,
  });
  const notificationRoutes = createNotificationRoutes({ ctx, pushLog, json, checkAuth, actorContext, checkProviderRateLimit });

  async function handleRequest(req, res, url) {
    trackSupportTunnelWrite(req, res, url);
    if (req?.dvhubAuditStore) return supportAuditStorage.run(req.dvhubAuditStore, () => handleRequestInner(req, res, url));
    return handleRequestInner(req, res, url);
  }

  async function handleRequestInner(req, res, url) {
    // T-0080 P1: unauthenticated liveness probe for uptime monitoring
    // (Uptime-Kuma/LXC health checks). Deliberately auth-free AND data-free:
    // process liveness + the coarse telemetry-store flag only — no config,
    // host or version details that would make this an enumeration surface.
    if (url.pathname === '/healthz' && req.method === 'GET') {
      return json(res, 200, {
        ok: true,
        uptimeSec: Math.floor(process.uptime()),
        store: state.telemetry?.ok ?? null
      });
    }
    // Plan 09-06 (D-06): per-request metrics. Record start time + canonical
    // route label so res.on('finish') can emit httpRequestsTotal +
    // httpRequestDurationSeconds with bounded cardinality (no raw dynamic ids).
    // Guard for non-EventEmitter mock res objects in unit tests (QUAL-02 —
    // existing tests synthesise plain { writeHead, end } stubs; calling
    // res.on() unconditionally would break them).
    const __metricsStart = process.hrtime.bigint();
    const __routeLabel = matchRouteLabel(url.pathname);
    if (!res.__metricsObserved && typeof res.on === 'function') {
      res.__metricsObserved = true;
      res.on('finish', () => {
        try {
          const durationSec = Number(process.hrtime.bigint() - __metricsStart) / 1e9;
          httpRequestsTotal.inc({
            method: req.method || 'GET',
            route: __routeLabel,
            status: String(res.statusCode)
          });
          httpRequestDurationSeconds.observe(
            { method: req.method || 'GET', route: __routeLabel },
            durationSec
          );
        } catch { /* metrics must never break the response cycle */ }
      });
    }

    // Plan 08-04 Task 2 Step 5: Host-header allowlist. Runs before everything
    // else (including /health and /) — spoofed Host must not drive absolute-URL
    // generation or redirect targets anywhere in the handler chain. Empty
    // allowedHosts = LAN-dev permissive (returns true unconditionally).
    const cfgForHost = getCfg();
    const hostVal = getRequestHost(req, cfgForHost);
    // Ausnahme nur für Aufrufe der Box an sich selbst (EOS-Wächter, EOS-Push):
    // Socket UND Host-Header auf Loopback — ein DNS-Rebinding trägt den Namen
    // des Angreifers im Host, nicht 127.0.0.1 (Codex 2026-10-18).
    const boxInternal = (url.pathname === '/api/eos/restart-request' || url.pathname === '/api/eos/solution-ready')
      && isLoopbackRequest(req)
      && /^(127\.0\.0\.1|localhost|\[::1\])(:\d+)?$/i.test(String(req.headers?.host || ''));
    if (!boxInternal && !isHostAllowed(hostVal, cfgForHost)) {
      pushLog('host_header_rejected', {
        host: hostVal,
        forwarded: !!req.headers['x-forwarded-host'],
        trustProxy: cfgForHost.trustProxy === true,
        path: url.pathname
      });
      return json(res, 400, { ok: false, error: 'host_not_allowed' });
    }

    // Herkunftsprüfung für schreibende Aufrufe (2026-10-13). Im Heimnetz braucht
    // niemand einen Token — also darf eine fremde Webseite, die der Kunde zu
    // Hause öffnet, über seinen Browser keine Befehle an die Box schicken.
    // Browser nennen bei jedem schreibenden Aufruf die Herkunft (Origin); sie
    // muss die eigene Oberfläche sein (gleicher Name und Port wie der Aufruf)
    // oder in corsAllowedOrigins stehen. Ohne Origin (Skripte, Home Assistant,
    // curl) wird nichts geprüft; GET/HEAD auch nicht. Für den Kunden unsichtbar.
    // Vorher griff die Prüfung nur bei gefüllter corsAllowedOrigins-Liste —
    // mit leerer Liste (Standard) kam jede fremde Seite durch.
    // Seit 2026-10-25 Rebinding-fest (checkWriteOrigin): „gleiche Herkunft“
    // zählt nur unter einem Heimnetz-Namen der Box, sonst nur mit Token.
    if (
      url.pathname.startsWith('/api/')
      && req.method !== 'GET'
      && req.method !== 'HEAD'
      && req.method !== 'OPTIONS'
    ) {
      if (!checkWriteOrigin(req, res, url.pathname)) return;
    }

    if (url.pathname === '/' && req.method === 'GET') {
      // First-run onboarding: while needsSetup is true the root serves the new
      // Aurora onboarding wizard (onboarding.html) instead of the token-gated
      // dashboard. The legacy /setup.html wizard stays reachable directly as a
      // fallback but is no longer the default first-run surface.
      return servePage(res, ctx.needsSetup() ? 'onboarding.html' : 'index.html');
    }

    if (url.pathname === '/health' && req.method === 'GET') {
      // Liveness stays 200 while the process is up. T-0080: ALSO surface telemetry
      // readiness as fields so an external monitor (Uptime Kuma) can alert on a
      // silent telemetry/DB outage (the T-0106 lesson). Status stays 200 — liveness
      // != readiness; consumers check `.ready` / `.telemetry.ok` for readiness.
      const telemetryConfigured = getCfg().telemetry?.enabled === true;
      const telemetryOk = !!state.telemetry?.ok;
      return json(res, 200, {
        ok: true,
        uptimeSec: Math.round(process.uptime()),
        version: ctx.getAppVersion().versionLabel || null,
        ready: !telemetryConfigured || telemetryOk,
        telemetry: {
          configured: telemetryConfigured,
          ok: telemetryOk,
          lastError: state.telemetry?.lastError || null,
          migrationsOk: state.telemetry?.migrations ? state.telemetry.migrations.ok : null
        }
      });
    }

    // ── First-run onboarding window (token-free, LAN/loopback-only) ──────────
    // The Aurora onboarding wizard (onboarding.html) must be usable on a fresh /
    // pre-installed box where the browser has no API token yet. These two
    // endpoints are deliberately handled BEFORE the global checkAuth gate below,
    // each self-guarded so the exception is as narrow as possible:
    //   - both: only from loopback (the box) or the trusted LAN (never WAN).
    //   - /api/setup/state (GET): a secrets-free prefill read (NO apiToken, NO
    //     credentials) — safe to answer whenever, so the wizard can render.
    //   - /api/setup/complete (POST): only while ctx.needsSetup() is still true
    //     (the open setup window). It persists the plant config, flips
    //     setupCompleted→true (closing the window), and hands the browser the
    //     box's real apiToken ONCE so it can claim it without the operator ever
    //     hunting for a token. This LAN+window trust boundary is the approved
    //     model (operator decision 2026-06-27): the window only exists on a
    //     not-yet-set-up box and closes on first completion — equivalent risk
    //     profile to the existing bootstrap-token first-caller-wins window.
    if (url.pathname === '/api/setup/state' || url.pathname === '/api/setup/complete') {
      if (!checkRateLimit(req, res)) return;
      // Rebinding-fest: das Fenster gibt den Token heraus — nur unter einem
      // Heimnetz-Namen der Box (IP, .local, …), nie unter einem fremden.
      if ((!isLoopbackRequest(req) && !isLocalNetworkRequest(req)) || !isTrustedHostRequest(req)) {
        pushLog('setup_window_denied_non_lan', { path: url.pathname }, actorContext(req));
        return json(res, 403, { ok: false, error: 'setup_window_lan_only' });
      }
      if (url.pathname === '/api/setup/state' && req.method === 'GET') {
        return json(res, 200, setupStatePayload());
      }
      if (url.pathname === '/api/setup/complete' && req.method === 'POST') {
        if (!ctx.needsSetup()) {
          return json(res, 403, { ok: false, error: 'setup_already_completed' });
        }
        const body = await readJsonBody(req, res);
        if (body === null) return; // readJsonBody already sent 400/413
        return completeSetup(req, res, body);
      }
      return json(res, 404, { ok: false, error: 'not_found' });
    }

    // T-INSTALLER-PORTAL: die Installateur-Sektion gate-ved sich pro Endpunkt
    // selbst (Portal-Calls kommen von WAN, Kunden-Calls delegieren intern an
    // checkAuth) und liegt deshalb vor dem globalen Gate unten.
    // Messwert-Eingang für Loxone/HA per HTTP (services/input-push.js). Vor dem
    // globalen Gate: prüft selbst — Push-Schlüssel (Header) oder Bearer, KEIN
    // LAN-Freibrief (gefälschte SoC/Netzwerte würden die Steuerung beeinflussen).
    if (url.pathname === '/api/input/push' && (req.method === 'POST' || req.method === 'GET')) {
      return await handleInputPush(req, res, url);
    }

    if (url.pathname === '/api/installer' || url.pathname.startsWith('/api/installer/')) {
      return await handleInstallerRequest(req, res, url);
    }

    if (url.pathname.startsWith('/api/') || url.pathname.startsWith('/dv/')) {
      if (!checkRateLimit(req, res)) return;
      if (!checkAuth(req, res)) return;
    }

    // Container (DVHUB_RUNTIME=container, Dockerfile): kein git, kein apt, kein
    // systemd, kein Host-Reboot, PostgreSQL läuft in einem eigenen Container.
    // Aktualisiert wird durch Tausch des Images. Statt eines kryptischen
    // „service actions disabled“ sagt die Antwort, was zu tun ist (die UI zeigt
    // `error` im Klartext). Gilt auch für Installateurs-Portal-Delegationen.
    if (process.env.DVHUB_RUNTIME === 'container' && CONTAINER_REFUSED_ENDPOINTS.has(url.pathname)) {
      return json(res, 409, {
        ok: false,
        code: 'container_runtime',
        error: 'Im Container nicht möglich — aktualisiert wird mit dem Installer (holt Images, compose.yml und die passenden EOS-/Datenbank-Versionen): curl -fsSL https://raw.githubusercontent.com/chloepriceless/dvhub/main/docker/install.sh | bash -s -- --dir <installationsordner>',
      });
    }

    // Plan 08-03 Task 1: gate OpenAPI/Swagger UI behind auth.
    // These describe the admin surface and include Try-It-Out buttons that would otherwise
    // let any LAN client enumerate and probe the API without a Bearer token.
    if (
      url.pathname === '/api-docs.html' ||
      url.pathname === '/api-docs' ||
      url.pathname === '/openapi.json' ||
      url.pathname === '/api-docs-init.js'
    ) {
      if (!checkAuth(req, res)) return;
    }

    // Pro-Gating (Task #10): /dv/control-value is the HTTP read-half of the
    // DV-Schnittstelle (the 0/1 forcedOff mirror a Direktvermarkter polls). The
    // write-half (Modbus server) is gated in server.js; this closes the read-half
    // too, so the DV-Schnittstelle is fully shut without an active licence. No
    // internal UI consumes this endpoint. LAN-auth is still bypassed (status
    // group) — the Pro check runs IN-HANDLER, mirroring the family-dashboard gate.
    if (url.pathname === '/dv/control-value' && req.method === 'GET') {
      if (!requirePro(req, res, 'dv-interface')) return;
      return text(res, 200, ctx.controlValue());
    }

    // Plan 09-06 (D-06 + D-07): Prometheus exposition. /api/metrics IS in
    // LAN_SAFE_ENDPOINTS so the standard checkAuth above honours the LAN
    // bypass for /api/metrics — external (non-LAN) callers still go through
    // the Bearer check. Do NOT add an additional auth override here.
    // Content-type comes from prom-client (Registry.contentType returns the
    // canonical 'text/plain; version=0.0.4; charset=utf-8' exposition format).
    if (url.pathname === '/api/metrics' && req.method === 'GET') {
      try {
        // Plan 09-06: stamp uptime gauge on each scrape so /api/metrics carries
        // the same uptime number as /api/admin/health. Default collectDefaultMetrics
        // ships nodejs_process_start_time_seconds but operators often want a
        // ready-to-use seconds-since-start gauge.
        const body = await metricsRegistry.metrics();
        const uptimeLine = `\n# HELP dvhub_uptime_seconds Process uptime in seconds\n# TYPE dvhub_uptime_seconds gauge\ndvhub_uptime_seconds ${process.uptime()}\n`;
        const full = body + uptimeLine;
        res.writeHead(200, {
          ...SECURITY_HEADERS,
          'content-type': metricsRegistry.contentType,
          'content-length': Buffer.byteLength(full, 'utf8')
        });
        res.end(full);
      } catch (e) {
        res.writeHead(500, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
        res.end(JSON.stringify({ error: 'metrics_render_failed', detail: e?.message || null }));
      }
      return;
    }

    if (url.pathname === '/api/keepalive/modbus' && req.method === 'GET') return json(res, 200, keepaliveModbusPayload());
    if (url.pathname === '/api/keepalive/pulse' && req.method === 'GET') return json(res, 200, keepalivePulsePayload());
    // Konfiguration: routes/config-routes.js (GET/POST /api/config, Import, Export).
    {
      const handled = await configRoutes(req, res, url);
      if (handled !== false) return handled;
    }

    if (url.pathname === '/api/discovery/systems' && req.method === 'GET') {
      const payload = await ctx.buildSystemDiscoveryPayload({
        query: Object.fromEntries(url.searchParams)
      });
      return json(res, payload.ok ? 200 : 400, payload);
    }

    if (url.pathname === '/api/status' && req.method === 'GET') {
      ctx.expireLeaseIfNeeded();
      return json(res, 200, buildApiStatusResponse(Date.now()));
    }

    if (url.pathname === '/api/costs' && req.method === 'GET') return json(res, 200, costSummary());

    if (url.pathname === '/api/integration/evcc' && req.method === 'GET') {
      const status = ctx.evccIntegration?.getStatus?.() || { enabled: false, error: 'evcc integration not initialised' };
      return json(res, 200, status);
    }

    // EOS → evcc (optimizer.evEvccControl): welcher Befehl gilt fuer den
    // laufenden Slot, was wurde zuletzt an evcc geschickt, Plan der naechsten 24 h.
    if (url.pathname === '/api/integration/evcc/eos' && req.method === 'GET') {
      const status = ctx.eosEvccBridge?.getStatus?.() || { enabled: false, error: 'eos-evcc bridge not initialised' };
      return json(res, 200, status);
    }

    // Befehl des laufenden Slots sofort (erneut) an evcc senden — z.B. nachdem
    // jemand in evcc von Hand umgeschaltet hat. Pro wie die EOS-Steuerung selbst.
    if (url.pathname === '/api/integration/evcc/eos/apply' && req.method === 'POST') {
      if (!requirePro(req, res, 'eos')) return;
      if (!ctx.eosEvccBridge) return json(res, 503, { ok: false, error: 'eos-evcc bridge not initialised' });
      const result = await ctx.eosEvccBridge.apply();
      pushLog('eos_evcc_apply', { ok: result?.ok === true, error: result?.error || result?.skipped || null }, actorContext(req));
      return json(res, result?.ok ? 200 : 409, result);
    }

    if (url.pathname === '/api/integration/home-assistant' && req.method === 'GET') return json(res, 200, await integrationState());

    if (url.pathname === '/api/integration/loxone' && req.method === 'GET') {
      const s = await integrationState();
      return text(res, 200, loxoneLines(s).join('\n'));
    }

    // Optimizer status endpoint
    if (url.pathname === '/api/optimizer/status' && req.method === 'GET') {
      const status = ctx.optimizerService?.getStatus() || {
        enabled: false,
        error: 'Optimizer service not initialized'
      };
      return json(res, 200, status);
    }

    // Latest optimizer run — curves for leitstand chart (Phase 05 follow-up).
    // Returns the most recent run + its time-series (battery plan, price input,
    // PV/load forecast). Optional ?optimizer=internal|eos|emhass filter.
    if (url.pathname === '/api/optimizer/runs/latest' && req.method === 'GET') {
      if (!ctx.telemetryStore?.getLatestOptimizerRun) {
        return json(res, 503, { ok: false, error: 'telemetry store not available' });
      }
      try {
        const optimizer = url.searchParams.get('optimizer') || null;
        const run = await ctx.telemetryStore.getLatestOptimizerRun({ optimizer });
        if (!run) return json(res, 200, { ok: true, run: null });

        // Group series by key for easy chart consumption
        const byKey = {};
        for (const s of run.series) {
          if (!byKey[s.seriesKey]) byKey[s.seriesKey] = [];
          byKey[s.seriesKey].push({ ts: s.ts, value: s.value, scope: s.scope, unit: s.unit });
        }
        return json(res, 200, {
          ok: true,
          run: {
            id: run.id,
            optimizer: run.optimizer,
            runStartedAt: run.runStartedAt,
            runFinishedAt: run.runFinishedAt,
            status: run.status,
            source: run.source,
            inputJson: run.inputJson,
            seriesByKey: byKey
          }
        });
      } catch (e) {
        pushLog('optimizer_runs_api_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- Family Dashboard API (DASH-02, DASH-03) ---
    // Aggregated status payload polled every 5s by the family dashboard.
    // LAN-allowlisted read path: tablet on the local network can reach it
    // without a Bearer token. See LAN_SAFE_ENDPOINTS above.
    if (url.pathname === '/api/family/status' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.familyService) return json(res, 503, { ok: false, error: 'family service not available' });
      try {
        const payload = ctx.familyService.buildFamilyStatus();
        // Tag oder Nacht (aus Standort + Sonnenzeiten, wie im Leitstand) — die
        // Familienseite wählt danach ihr Hintergrundbild.
        return json(res, 200, { ok: true, ...payload, isDay: ctx.getIsDay?.(Date.now()) ?? null });
      } catch (e) {
        pushLog('family_api_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'family status failed' });
      }
    }

    // Presence state read — screensaver wake polling (D-19). LAN-safe GET.
    if (url.pathname === '/api/family/presence' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.familyService) return json(res, 503, { ok: false, error: 'family service not available' });
      return json(res, 200, { ok: true, ...ctx.familyService.getPresence() });
    }

    // Presence webhook (D-08, D-19). POSTs always require auth token —
    // isLanSafeRequest rejects non-GET requests by design. Loxone/HA/MQTT
    // integrations configure the Bearer token in Phase 04.
    if (url.pathname === '/api/family/presence' && req.method === 'POST') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.familyService) return json(res, 503, { ok: false, error: 'family service not available' });
      let body;
      try {
        body = await parseBody(req);
      } catch {
        return json(res, 400, { ok: false, error: 'invalid json' });
      }
      const detected = body?.detected === true;
      const source = typeof body?.source === 'string' ? body.source : 'unknown';
      ctx.familyService.setPresence({ detected, source });
      return json(res, 200, { ok: true });
    }

    // Family-Dashboard MQTT tiles — operator-managed list of generic MQTT
    // topics surfaced as cards on the family page (config.family.mqttTiles).
    // The Integrations-page editor reads via GET and saves via POST. POST
    // merges ONLY family.mqttTiles into the full config SERVER-SIDE — the
    // client never round-trips the whole config object (which would, with a
    // partial body, replace it: saveAndApplyConfig overwrites, never merges).
    // Family-dashboard OWN settings (2026-06-13, operator request): the kiosk
    // clock opens a settings popup; this endpoint server-side-MERGES the
    // screensaver block into cfg.family (full-config POST /api/config would be
    // wrong from a token-less kiosk — and replaces, never merges). Same
    // LAN-trust + Pro-gate pattern as /api/family/mqtt-tiles below.
    if (url.pathname === '/api/family/settings' && req.method === 'POST') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      let body;
      try {
        body = await parseBody(req);
      } catch {
        return json(res, 400, { ok: false, error: 'invalid json' });
      }
      const saver = body && body.screensaver;
      const wx = body && body.weather;
      const hasSaver = saver && typeof saver === 'object';
      const hasWx = wx && typeof wx === 'object';
      if (!hasSaver && !hasWx) {
        return json(res, 400, { ok: false, error: 'screensaver or weather object required' });
      }
      // Same merge mechanics as /api/family/mqtt-tiles: deep-copy the raw
      // config, change ONLY the family sub-blocks we were given, save the
      // complete config.
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.family = (next.family && typeof next.family === 'object') ? next.family : {};
      if (hasSaver) {
        const timeoutSec = Number(saver.defaultTimeoutSec);
        if (!Number.isFinite(timeoutSec) || timeoutSec < 30 || timeoutSec > 7200) {
          return json(res, 400, { ok: false, error: 'defaultTimeoutSec must be 30..7200' });
        }
        // Merge: keep any extra screensaver fields (e.g. time windows) intact.
        next.family.screensaver = {
          ...(next.family.screensaver || {}),
          enabled: saver.enabled !== false,
          defaultTimeoutSec: Math.round(timeoutSec)
        };
      }
      if (hasWx) {
        const DETAILS = ['compact', 'normal', 'detailed'];
        const SIZES = ['sm', 'md', 'lg'];
        const detail = DETAILS.includes(wx.detail) ? wx.detail : 'normal';
        const size = SIZES.includes(wx.size) ? wx.size : 'md';
        next.family.weather = { ...(next.family.weather || {}), detail, size };
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('family_settings_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('family_settings_saved', {
        ...(hasSaver ? { enabled: next.family.screensaver.enabled, defaultTimeoutSec: next.family.screensaver.defaultTimeoutSec } : {}),
        ...(hasWx ? { weatherDetail: next.family.weather.detail, weatherSize: next.family.weather.size } : {})
      }, actorContext(req));
      return json(res, 200, { ok: true, screensaver: next.family.screensaver || null, weather: next.family.weather || null });
    }

    // Family EV panel → evcc charge-mode switch (operator request #23).
    // Body: { loadpoint:<1-based id>, mode:'off'|'pv'|'minpv'|'now' }. Pro-gated
    // + LAN-trust (token-less kiosk under lanTrust='open'); the actual write goes
    // to evcc's REST API via the integration.
    if (url.pathname === '/api/family/evcc/mode' && req.method === 'POST') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      let body;
      try {
        body = await parseBody(req);
      } catch {
        return json(res, 400, { ok: false, error: 'invalid json' });
      }
      const loadpoint = Number(body && body.loadpoint);
      const mode = String((body && body.mode) || '');
      // „Aus“ = „Laden stoppen“ (Override der EOS→Wallbox-Brücke, 2026-10-15):
      // ein bloßer Moduswechsel hielt nicht gegen den EOS-Plan. Ein anderer
      // Modus beendet einen laufenden Stopp zuerst (im Not-Halt abgelehnt).
      const bridge = ctx.eosEvccBridge;
      if (mode === 'off' && bridge?.setOverride) {
        const out = await bridge.setOverride({ kind: 'stop' });
        if (!out?.ok) return json(res, 400, out || { ok: false, error: 'stop failed' });
        // Gespeichert, aber die Wallbox wurde nicht angesprochen: kein Erfolg.
        if (out.error) return json(res, 400, { ...out, ok: false });
        pushLog('family_evcc_mode', { loadpoint, mode, via: 'ev_stop' }, actorContext(req));
        return json(res, 200, { ok: true, mode: 'off', stop: true, override: out.override || null, result: out.result || null });
      }
      if (bridge?.getOverride?.()?.kind === 'stop') {
        const ended = await bridge.clearOverride();
        if (!ended?.ok) return json(res, 409, ended || { ok: false, error: 'stop not cleared' });
      }
      // Hauptwallbox (main-wallbox.js): evcc oder die direkt angebundene Box.
      let result;
      if (ctx.mainWallbox) result = await ctx.mainWallbox.setMode(mode, loadpoint);
      else if (ctx.evccIntegration && typeof ctx.evccIntegration.setMode === 'function') result = await ctx.evccIntegration.setMode(loadpoint, mode);
      else return json(res, 503, { ok: false, error: 'wallbox not available' });
      if (!result || result.ok !== true) {
        // 409: gerade nicht möglich (Not-Halt, Leistungsgrenze, kurz nach dem Start)
        const conflict = ['emergency_stop_active', 'power_limit_active', 'limits_unknown'].includes(result?.error);
        return json(res, conflict ? 409 : 400, result || { ok: false, error: 'mode set failed' });
      }
      pushLog('family_evcc_mode', { loadpoint, mode }, actorContext(req));
      return json(res, 200, result);
    }

    // Shelly relay on/off from the family dashboard (2026-06-17). Same Pro-gate
    // as the other /api/family/* control writes. Routes to the device service →
    // owning adapter's setOutput (Switch.Set RPC). Host was SSRF-validated at
    // device-config save time and again in the adapter constructor.
    if (url.pathname === '/api/family/device-output' && req.method === 'POST') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!ctx.deviceService || typeof ctx.deviceService.setDeviceOutput !== 'function') {
        return json(res, 503, { ok: false, error: 'device_service_unavailable' });
      }
      const id = String((body && body.id) || '').slice(0, 64);
      const on = body && (body.on === true || body.on === 'true');
      if (!id) return json(res, 400, { ok: false, error: 'device_id_required' });
      const result = await ctx.deviceService.setDeviceOutput(id, on);
      if (!result || result.ok !== true) {
        return json(res, result?.error === 'emergency_stop_active' ? 409 : 400, result || { ok: false, error: 'toggle_failed' });
      }
      pushLog('family_device_output', { id, on: !!on, output: result.output }, actorContext(req));
      return json(res, 200, result);
    }

    if (url.pathname === '/api/family/mqtt-tiles' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      const fam = ctx.getRawCfg?.()?.family;
      const tiles = (fam && Array.isArray(fam.mqttTiles)) ? fam.mqttTiles : [];
      return json(res, 200, { ok: true, tiles });
    }

    if (url.pathname === '/api/family/mqtt-tiles' && req.method === 'POST') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      let body;
      try {
        body = await parseBody(req);
      } catch {
        return json(res, 400, { ok: false, error: 'invalid json' });
      }
      if (!body || !Array.isArray(body.tiles)) {
        return json(res, 400, { ok: false, error: 'tiles array required' });
      }
      if (body.tiles.length > 50) {
        return json(res, 400, { ok: false, error: 'too_many_tiles' });
      }
      // Plan 11-03 (D-01/D-03): the per-tile `icon` and `color` are curated —
      // the operator picks from a fixed emoji grid / 8-hex swatch palette
      // (11-UI-SPEC.md). The normaliser allowlist-clips both: an off-allowlist
      // or absent value leaves the key UNSET so the client auto-derives
      // (D-02/D-04). Colour hexes are stored VERBATIM (mixed case) — match the
      // allowlist case-exactly; never .toUpperCase()/.toLowerCase() the input.
      // Phase 11-04 (checkpoint feedback): the emoji grid was expanded from 28
      // to 48 glyphs (8×6). This Set MUST stay byte-identical to MTE_EMOJIS in
      // public/integrations.js or a newly-picked emoji is clipped off on save.
      const FAMILY_TILE_ICON_ALLOWLIST = new Set([
        '⚡', '🔋', '☀️', '🔌', '💡', '🏠', '🌡️', '🪫',
        '💧', '🔥', '❄️', '💨', '🌬️', '☁️', '🌧️', '🌀',
        '🪭', '🔆', '🕯️', '🌫️', '🌪️', '🫧', '♻️', '🧯',
        '🛋️', '🛏️', '🚪', '🚿', '🍳', '🧺', '🪟', '🛁',
        '🚰', '🚽', '☕', '🍽️', '🧊', '🧴', '🔔', '🪥',
        '🚗', '📡', '🖥️', '📺', '🔊', '🌿', '🐾', '💻',
      ]);
      const FAMILY_TILE_COLOR_ALLOWLIST = new Set([
        '#F7B731', '#26de81', '#4b7bec', '#22d3ee',
        '#a55eea', '#fd9644', '#ff6b6b', '#78909c',
      ]);
      // Normalize + validate. A topic is mandatory; id/label/field/unit are
      // length-clipped strings so a malformed payload cannot bloat config.json.
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const tiles = [];
      const seenIds = new Set();
      for (const raw of body.tiles) {
        if (!raw || typeof raw !== 'object') continue;
        const topic = clip(raw.topic, 256).trim();
        if (!topic) continue; // a tile without a topic is incomplete — drop it
        let id = clip(raw.id, 64).trim().replace(/[^a-zA-Z0-9_-]/g, '');
        if (!id || seenIds.has(id)) id = 't' + Date.now().toString(36) + tiles.length;
        seenIds.add(id);
        const tile = { id, label: clip(raw.label, 80).trim() || topic, topic };
        const field = clip(raw.field, 80).trim();
        const unit = clip(raw.unit, 16).trim();
        if (field) tile.field = field;
        if (unit) tile.unit = unit;
        // D-01/D-03 — additive optional: omit when absent OR off-allowlist so
        // the client falls through to the auto-derivation heuristic (D-02/D-04).
        const icon = clip(raw.icon, 16).trim();  // emoji can be multi-codepoint (VS/ZWJ) — clip generously
        const color = clip(raw.color, 9).trim(); // '#RRGGBB' = 7 chars; small slack
        if (icon && FAMILY_TILE_ICON_ALLOWLIST.has(icon)) tile.icon = icon;   // additive — omit if invalid
        if (color && FAMILY_TILE_COLOR_ALLOWLIST.has(color)) tile.color = color; // case-EXACT to UI-SPEC
        if (raw.enabled === false) tile.enabled = false;
        tiles.push(tile);
      }
      // Merge into the full raw config server-side — getRawCfg() is the
      // unredacted config, so saveAndApplyConfig (via restoreRedacted, a no-op
      // here) persists the COMPLETE config with only family.mqttTiles changed.
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.family = (next.family && typeof next.family === 'object') ? next.family : {};
      next.family.mqttTiles = tiles;
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('family_mqtt_tiles_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('family_mqtt_tiles_saved', { count: tiles.length }, actorContext(req));
      return json(res, 200, { ok: true, tiles });
    }

    // Plan 11-03 (D-14): per-tile value history for the family-dashboard
    // detail-panel "Verlauf heute" chart. Reads the timeseries_samples rows
    // the Plan 02 MQTT historisation hook writes under series_key
    // 'mqtt_tile_<tile.id>'. LAN-safe GET (token-less kiosk); external callers
    // still pass checkAuth. The `id` is clipped + pattern-restricted (V5) and
    // validated against the configured tiles (V4 — no series_key enumeration)
    // before any DB call; querySeries is fully parameterised (no SQL concat).
    if (url.pathname === '/api/family/tile-history' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.telemetryStore?.querySeries) {
        return json(res, 503, { ok: false, error: 'telemetry store not available' });
      }
      // V5: clip + pattern-restrict the id exactly like the tile-id normaliser.
      const id = String(url.searchParams.get('id') || '').slice(0, 64).replace(/[^a-zA-Z0-9_-]/g, '');
      if (!id) return json(res, 400, { ok: false, error: 'missing id' });
      // V4: id must match a configured tile — no arbitrary series_key enumeration.
      const tiles = (ctx.getRawCfg && ctx.getRawCfg()?.family?.mqttTiles) || [];
      const tile = Array.isArray(tiles) ? tiles.find(t => t && t.id === id) : null;
      if (!tile) return json(res, 404, { ok: false, error: 'unknown tile' });
      const now = new Date();
      const start = new Date(now.getFullYear(), now.getMonth(), now.getDate());
      const end = new Date(start.getTime() + 86400000);
      try {
        // Rows are written at resolution_seconds=1 (Plan 02); maxResolution:900
        // returns every raw per-message sample for the today window.
        const rows = await ctx.telemetryStore.querySeries({
          seriesKeys: ['mqtt_tile_' + id],
          start,
          end,
          maxResolution: 900,
        });
        return json(res, 200, {
          ok: true,
          id,
          start: start.toISOString(),
          end: end.toISOString(),
          data: rows,
        });
      } catch (e) {
        pushLog('family_tile_history_error', { id, error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // GET /api/family/tesla-history — the EV detail-panel charge-history chart.
    // Plan 11-06 round 10. Sibling of /api/family/tile-history: a LAN-safe,
    // GET-only read route over the Tesla series Plan 11-06 round 8 historises
    // into timeseries_samples (source 'teslamate', keys tesla_<field>). The
    // series keys are a FIXED server-side allowlist — no request-controlled
    // series key — so there is no enumeration surface. The only request input
    // is `days`, clamped to 1..31; querySeries is fully parameterised and the
    // window is server-computed Date objects (no SQL concat, T-11-07).
    if (url.pathname === '/api/family/tesla-history' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.telemetryStore?.querySeries) {
        return json(res, 503, { ok: false, error: 'telemetry store not available' });
      }
      // Charge events are sparse (a car charges every few days, and Tesla
      // historisation only started recently) — default to a 7-day window.
      const rawDays = parseInt(url.searchParams.get('days'), 10);
      const days = Number.isFinite(rawDays) ? Math.max(1, Math.min(31, rawDays)) : 7;
      // Primary series = charge power; SoC included so the panel can show both.
      const seriesKeys = ['tesla_charger_power', 'tesla_battery_level'];
      const now = new Date();
      const end = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
      const start = new Date(end.getTime() - days * 86400000);
      try {
        const rows = await ctx.telemetryStore.querySeries({
          seriesKeys,
          start,
          end,
          maxResolution: 900,
        });
        return json(res, 200, {
          ok: true,
          days,
          start: start.toISOString(),
          end: end.toISOString(),
          data: rows,
        });
      } catch (e) {
        pushLog('family_tesla_history_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // Phase 21 (2026-05-23): aggregated Tesla charge sessions for the
    // Teslamate drawer on /integrations. Groups raw `tesla_charger_power`
    // samples into contiguous sessions (gap > 10 min → new session) and
    // computes start/end timestamps, duration, peak/avg power, energy added
    // (trapezoidal integration of the power curve) and SoC start/end from
    // `tesla_battery_level` snapshots taken at session boundaries.
    if (url.pathname === '/api/family/tesla-sessions' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      if (!ctx.telemetryStore?.querySeries) {
        return json(res, 503, { ok: false, error: 'telemetry store not available' });
      }
      const rawDays = parseInt(url.searchParams.get('days'), 10);
      const days = Number.isFinite(rawDays) ? Math.max(1, Math.min(31, rawDays)) : 7;
      const now = new Date();
      const end = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
      const start = new Date(end.getTime() - days * 86400000);
      try {
        const rows = await ctx.telemetryStore.querySeries({
          seriesKeys: ['tesla_charger_power', 'tesla_battery_level'],
          start,
          end,
          maxResolution: 900,
        });
        // tesla_charger_power is stored in kW (TeslaMate `charger_power`, DB column
        // charger_power_kw) — convert to W up front so the W-based threshold and the
        // trapezoidal Wh integration below are correct. Bug 2026-06-13: the detector
        // treated the kW value as W, so a real ~11 kW charge (stored as 11) fell below
        // the 100 W threshold and NO sessions were ever built (operator report:
        // "Ladevorgänge leer obwohl ich geladen habe").
        const power = rows
          .filter(r => r.key === 'tesla_charger_power' && Number.isFinite(r.value))
          .map(r => ({ ...r, value: r.value * 1000 }));
        const soc = rows.filter(r => r.key === 'tesla_battery_level' && Number.isFinite(r.value));
        // Session detection: contiguous power ≥ 100 W. TeslaMate publishes
        // charger_power ON CHANGE, so a steady charge produces sparse samples
        // (minutes-to-tens-of-minutes apart) — use a 30 min gap so one charge is not
        // fragmented into many 1-sample sessions (which integrate to 0 Wh).
        const SESSION_GAP_MS = 30 * 60 * 1000;
        const SESSION_POWER_W = 100;
        const sessions = [];
        let cur = null;
        for (const p of power) {
          const ts = new Date(p.ts).getTime();
          if (!Number.isFinite(ts)) continue;
          const charging = p.value >= SESSION_POWER_W;
          if (charging) {
            if (!cur || (ts - cur.lastTs) > SESSION_GAP_MS) {
              if (cur) sessions.push(cur);
              cur = { startTs: ts, lastTs: ts, samples: [{ ts, w: p.value }], peakW: p.value };
            } else {
              cur.samples.push({ ts, w: p.value });
              cur.lastTs = ts;
              if (p.value > cur.peakW) cur.peakW = p.value;
            }
          } else if (cur && (ts - cur.lastTs) > SESSION_GAP_MS) {
            sessions.push(cur);
            cur = null;
          }
        }
        if (cur) sessions.push(cur);
        // Helper: find last SOC sample ≤ t, first sample ≥ t.
        function socAt(t, mode /* 'before' | 'after' */) {
          if (!soc.length) return null;
          if (mode === 'before') {
            let last = null;
            for (const s of soc) {
              const st = new Date(s.ts).getTime();
              if (st <= t) last = s.value;
              else break;
            }
            return last;
          }
          for (const s of soc) {
            const st = new Date(s.ts).getTime();
            if (st >= t) return s.value;
          }
          return null;
        }
        // Trapezoidal integration: ∫ P dt in Wh. Samples are spaced ~minutes
        // in practice, so this is more accurate than peak × duration.
        function integrateWh(samples) {
          if (samples.length < 2) return 0;
          let wh = 0;
          for (let i = 1; i < samples.length; i++) {
            const dtHours = (samples[i].ts - samples[i - 1].ts) / 3_600_000;
            wh += ((samples[i].w + samples[i - 1].w) / 2) * dtHours;
          }
          return wh;
        }
        const out = sessions.map((s) => {
          const durMs = s.lastTs - s.startTs;
          const wh = integrateWh(s.samples);
          const avgW = s.samples.length ? s.samples.reduce((a, x) => a + x.w, 0) / s.samples.length : 0;
          return {
            startTs: new Date(s.startTs).toISOString(),
            endTs: new Date(s.lastTs).toISOString(),
            durationMin: Math.round(durMs / 60000),
            energyKwh: Number((wh / 1000).toFixed(2)),
            peakPowerW: Math.round(s.peakW),
            avgPowerW: Math.round(avgW),
            socStartPct: socAt(s.startTs, 'before'),
            socEndPct: socAt(s.lastTs, 'after'),
            sampleCount: s.samples.length,
          };
        }).reverse(); // newest first
        return json(res, 200, { ok: true, days, sessions: out });
      } catch (e) {
        pushLog('family_tesla_sessions_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // Phase 21 (2026-05-23): dedicated merge endpoint for the Teslamate
    // drawer. Sibling of /api/family/mqtt-tiles — same merge-server-side
    // pattern to avoid the partial-POST-replaces-config trap (memory
    // feedback_config_save_replaces). Accepts {enabled, teslamateCarId,
    // snapshotIntervalSec, name}; everything else is ignored.
    if (url.pathname === '/api/family/tesla-config' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object_required' });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.integrations = (next.integrations && typeof next.integrations === 'object') ? next.integrations : {};
      const cur = (next.integrations.tesla && typeof next.integrations.tesla === 'object') ? next.integrations.tesla : {};
      const patch = { ...cur };
      if (typeof body.enabled === 'boolean') patch.enabled = body.enabled;
      if (Number.isFinite(body.teslamateCarId)) {
        patch.teslamateCarId = Math.max(1, Math.min(99, Math.floor(body.teslamateCarId)));
      }
      if (Number.isFinite(body.snapshotIntervalSec)) {
        patch.snapshotIntervalSec = Math.max(30, Math.min(3600, Math.floor(body.snapshotIntervalSec)));
      }
      if (typeof body.name === 'string') patch.name = String(body.name).slice(0, 64).trim() || 'Tesla';
      // Phase 21 (2026-05-23): optional topic-prefix override for non-default
      // TeslaMate deployments. Strip leading/trailing slashes + reject wildcard
      // chars; empty string clears the override (falls back to default).
      if (typeof body.topicPrefix === 'string') {
        const tp = body.topicPrefix.trim().replace(/^\/+|\/+$/g, '').replace(/[+#]/g, '');
        if (tp.length === 0) delete patch.topicPrefix;
        else patch.topicPrefix = tp.slice(0, 128);
      }
      next.integrations.tesla = patch;
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('family_tesla_config_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('family_tesla_config_saved', {
        enabled: patch.enabled,
        carId: patch.teslamateCarId,
        intervalSec: patch.snapshotIntervalSec,
      }, actorContext(req));
      return json(res, 200, { ok: true, tesla: patch });
    }

    // Phase 21 (2026-05-23): Shelly device-list editor for the integrations
    // drawer. Replaces the shelly-http slice of cfg.devices in one POST while
    // preserving mqtt-generic entries. SSRF guard mirrors the adapter's
    // PRIVATE_IP_RE — same regex on both sides so the operator gets a clear
    // 422 instead of a silent shelly_ssrf_blocked event on next start.
    if (url.pathname === '/api/family/shelly-devices' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const list = Array.isArray(getCfg().devices) ? getCfg().devices : [];
      return json(res, 200, { ok: true, devices: list.filter(d => d && d.adapter === 'shelly-http') });
    }
    if (url.pathname === '/api/family/shelly-devices' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      if (!body || !Array.isArray(body.devices)) {
        return json(res, 400, { ok: false, error: 'devices_array_required' });
      }
      if (body.devices.length > 50) {
        return json(res, 400, { ok: false, error: 'too_many_devices' });
      }
      // Private-IP allowlist mirrors services/devices/adapters/shelly-http.js
      // (PRIVATE_IP_RE). Hostnames OTHER than `localhost` are rejected so a
      // resolver-based SSRF can't smuggle an external target through.
      const PRIVATE_IP_RE = /^(192\.168\.\d{1,3}\.\d{1,3}|10\.\d{1,3}\.\d{1,3}\.\d{1,3}|172\.(1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3}|127\.0\.0\.1|localhost)$/;
      const cleaned = [];
      const seenIds = new Set();
      const validationErrors = [];
      for (let i = 0; i < body.devices.length; i++) {
        const raw = body.devices[i];
        if (!raw || typeof raw !== 'object') continue;
        const name = String(raw.name || '').trim().slice(0, 80);
        const rawHost = String(raw.shelly?.host || raw.host || '').trim().slice(0, 128);
        const hostOnly = rawHost.replace(/:\d+$/, '');
        const poll = Number(raw.shelly?.pollIntervalSec || raw.pollIntervalSec);
        if (!name) { validationErrors.push(`Zeile ${i + 1}: Name fehlt`); continue; }
        if (!rawHost) { validationErrors.push(`Zeile ${i + 1}: Host fehlt`); continue; }
        if (!PRIVATE_IP_RE.test(hostOnly)) {
          validationErrors.push(`Zeile ${i + 1}: ${rawHost} ist keine private IP (SSRF-Schutz)`);
          continue;
        }
        let id = String(raw.id || '').trim().slice(0, 64).replace(/[^a-zA-Z0-9_-]/g, '');
        if (!id || seenIds.has(id)) id = 'shelly_' + Date.now().toString(36) + cleaned.length;
        seenIds.add(id);
        cleaned.push({
          id,
          name,
          adapter: 'shelly-http',
          enabled: raw.enabled !== false,
          shelly: {
            host: rawHost,
            pollIntervalSec: Number.isFinite(poll) ? Math.max(2, Math.min(3600, Math.floor(poll))) : 10
          }
        });
      }
      if (validationErrors.length) {
        return json(res, 422, { ok: false, error: 'validation_failed', details: validationErrors });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      const existing = Array.isArray(next.devices) ? next.devices : [];
      // Keep any non-shelly-http adapters untouched; replace only the shelly slice.
      next.devices = existing.filter(d => d && d.adapter !== 'shelly-http').concat(cleaned);
      let result;
      try { result = ctx.saveAndApplyConfig(next); }
      catch (e) {
        pushLog('family_shelly_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('family_shelly_saved', { count: cleaned.length, restartRequired: !!(result && result.restartRequired) }, actorContext(req));
      return json(res, 200, {
        ok: true,
        devices: cleaned,
        restartRequired: !!(result && result.restartRequired)
      });
    }

    // --- Planbare Verbraucher (2026-09-26) --------------------------------
    // Benutzerdefinierte planbare Geräte (Geschirrspüler = deferrable, Heizstab
    // = modulating) mit Endpunkt-Zuordnung. GET liefert die normalisierten
    // Geräte + Auswahlhilfen (Shelly-Geräte, bekannte MQTT-Topics) + Bridge-Status.
    if (url.pathname === '/api/devices/schedulable' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const cfg = getCfg();
      const { devices, errors } = loadSchedulableDevices(cfg);
      const shellyDevices = (Array.isArray(cfg.devices) ? cfg.devices : [])
        .filter(d => d && d.adapter === 'shelly-http' && !isSchedulableDevice(d))
        .map(d => ({ id: d.id, name: d.name }));
      // Bekannte MQTT-Topics als Endpunkt-Vorschläge (falls Topic-Observer da).
      let mqttTopics = [];
      try { mqttTopics = (ctx.mqttTopicObserver?.getTopics?.() || []).slice(0, 200); } catch { /* optional */ }
      return json(res, 200, {
        ok: true,
        devices,
        errors,
        kinds: DEVICE_KINDS,
        endpointTypes: ENDPOINT_TYPES,
        allowedEndpoints: { deferrable: allowedEndpointsForKind('deferrable'), modulating: allowedEndpointsForKind('modulating') },
        shellyDevices,
        mqttTopics,
        bridge: ctx.eosDeviceBridge?.getStatus?.() || null,
        mypv: ctx.mypvRegulator?.getStatus?.() || null,
      });
    }

    // POST /api/sungrow/release — Sungrow manuell freigeben (Modus 0, beide 0xCC), M2 (Feld 16.11.). Nimmt den
    // Forced/External-EMS-Betrieb am Master UNABHÄNGIG vom Besitz-Merker zurück — der Weg ohne Shell, wenn DVhub den
    // Master nach einem Lesefehler/Neustart im eigenen Modus 2 „hängen" ließ. Erfordert body.confirm === true.
    if (url.pathname === '/api/sungrow/release' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      if (body?.confirm !== true) return json(res, 400, { ok: false, error: 'confirm_required' });
      if (typeof ctx.sungrowEms?.forceRelease !== 'function') return json(res, 409, { ok: false, error: 'sungrow_not_active' });
      let result;
      try { result = await ctx.sungrowEms.forceRelease('manual_release'); }
      catch (e) { pushLog('sungrow_manual_release_error', { error: e?.message || String(e) }, 'warn'); return json(res, 500, { ok: false, error: 'release_failed' }); }
      const notSent = result?.sent === false;
      pushLog('sungrow_manual_release', { ok: result?.ok === true, pending: result?.pending === true, ...(notSent ? { sent: false, error: result?.error || null } : {}), device: result?.device || null }, actorContext(req));
      // Option A (Christin 19.11.2026): pending = Freigabe gescheitert, DVhub wiederholt sie bis zur Bestätigung.
      // requestedAt bindet die Antwort an diese Anfrage (die Kachel lässt einen älteren Status nicht darüber, P2).
      const out = { ok: result?.ok === true, pending: result?.pending === true, retryAt: result?.retryAt ?? null, device: result?.device || null, error: result?.error || null, requestedAt: result?.requestedAt ?? null };
      // Restpunkt 1: kein Schreibweg (Herstellerprofil ungültig, kein Sungrow-EMS) — nichts gesendet. Vorher 200 ok:true.
      if (notSent) return json(res, 409, { ...out, ok: false, sent: false });
      return json(res, 200, out);
    }

    // POST: ein planbares Gerät anlegen/aktualisieren (Upsert nach id).
    if (url.pathname === '/api/devices/schedulable' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      const v = validateSchedulableDevice({ ...body, schedulable: true });
      if (!v.ok) return json(res, 422, { ok: false, error: 'validation_failed', details: v.errors });
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      const existing = Array.isArray(next.devices) ? next.devices : [];
      // Vorhandenes gleichnamiges planbares Gerät ersetzen; alles andere behalten.
      next.devices = existing.filter(d => !(isSchedulableDevice(d) && d.id === v.device.id)).concat([v.device]);
      let result;
      try { result = ctx.saveAndApplyConfig(next); }
      catch (e) { pushLog('schedulable_device_save_error', { error: e.message }); return json(res, 500, { ok: false, error: 'save failed' }); }
      pushLog('schedulable_device_saved', { id: v.device.id, kind: v.device.kind, endpoint: v.device.endpoint.type }, actorContext(req));
      // EOS-Abgleich (deferrable → home_appliance) läuft in saveAndApplyConfig;
      // neu planen erst danach (requestEosReplanAfterSave), Bridge sofort.
      requestEosReplanAfterSave(ctx, 'devices');
      ctx.eosDeviceBridge?.apply?.();
      return json(res, 200, { ok: true, device: v.device, restartRequired: !!(result && result.restartRequired) });
    }

    // DELETE /api/devices/schedulable/:id
    if (url.pathname.startsWith('/api/devices/schedulable/') && req.method === 'DELETE') {
      if (!checkAuth(req, res)) return;
      const id = decodeURIComponent(url.pathname.split('/api/devices/schedulable/')[1] || '').split('/')[0];
      if (!id) return json(res, 400, { ok: false, error: 'id_required' });
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      const existing = Array.isArray(next.devices) ? next.devices : [];
      const before = existing.length;
      next.devices = existing.filter(d => !(isSchedulableDevice(d) && d.id === id));
      if (next.devices.length === before) return json(res, 404, { ok: false, error: 'not_found' });
      try { ctx.saveAndApplyConfig(next); }
      catch (e) { pushLog('schedulable_device_delete_error', { error: e.message }); return json(res, 500, { ok: false, error: 'save failed' }); }
      pushLog('schedulable_device_deleted', { id }, actorContext(req));
      // Abgleich läuft in saveAndApplyConfig; neu planen erst danach.
      requestEosReplanAfterSave(ctx, 'devices');
      return json(res, 200, { ok: true, deleted: id });
    }

    // Phase 21 (2026-05-23): MQTT-hub broker configuration via the integrations
    // drawer. Sibling of /api/family/tesla-config — merge-server-side so a
    // partial body doesn't wipe other mqtt.* fields. Password follows the
    // canonical '***' = keep-existing / '' = clear contract (matching VRM).
    if (url.pathname === '/api/family/mqtt-config' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object_required' });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      const cur = (next.mqtt && typeof next.mqtt === 'object') ? next.mqtt : {};
      const patch = { ...cur };
      // Den Broker darf auch der Fern-Support ändern (Christin 04.11.2026; die
      // Änderung steht im Fern-Support-Protokoll).
      // Backslash, Leer- und Steuerzeichen sowie Überlänge lesen der
      // WHATWG-Parser und url.parse in mqtt.js (Verbindung) verschieden —
      // solche Adressen gar nicht annehmen (Gegenprüfung ebab0f7e, P2).
      if (typeof body.brokerUrl === 'string' && ([...body.brokerUrl.trim()].some((ch) => ch === '\\' || /\s/.test(ch) || ch.charCodeAt(0) < 0x20 || ch.charCodeAt(0) === 0x7f) || body.brokerUrl.trim().length > 256)) {
        return json(res, 400, { ok: false, error: 'invalid_broker_url' });
      }
      // Nicht lesbare Adressen (new URL wirft) gar nicht annehmen —
      // redactUrlCreds schwärzt sie alle gleich zu „***@redacted“
      // (Gegenprüfung 50af8805, P3).
      if (typeof body.brokerUrl === 'string' && body.brokerUrl.trim()) {
        try { new URL(body.brokerUrl.trim()); } catch { return json(res, 400, { ok: false, error: 'invalid_broker_url' }); }
      }
      if (typeof body.brokerUrl === 'string') {
        const url2 = body.brokerUrl.trim();
        if (url2.length === 0) {
          delete patch.brokerUrl; // empty = clear; embedded broker takes over
        } else if (!/^mqtts?:\/\//i.test(url2)) {
          return json(res, 400, { ok: false, error: 'invalid_broker_url_scheme' });
        } else {
          patch.brokerUrl = url2.slice(0, 256);
        }
      }
      if (typeof body.username === 'string') {
        const u = body.username.trim().slice(0, 128);
        if (u) patch.username = u; else delete patch.username;
      }
      // Password contract: '' = clear, '***' = keep existing, anything else = new value.
      if (typeof body.password === 'string') {
        const p = body.password;
        if (p === '') delete patch.password;
        else if (p !== '***') patch.password = p.slice(0, 256);
      }
      if (typeof body.embedded === 'boolean') {
        patch.embeddedBroker = (patch.embeddedBroker && typeof patch.embeddedBroker === 'object') ? patch.embeddedBroker : {};
        patch.embeddedBroker.enabled = body.embedded;
        if (!Number.isFinite(patch.embeddedBroker.port)) patch.embeddedBroker.port = 1883;
      }
      if (typeof body.topicPrefix === 'string') {
        const tp = body.topicPrefix.trim().replace(/[+#\s]/g, '').slice(0, 64);
        if (tp) patch.topicPrefix = tp; else delete patch.topicPrefix;
      }
      // 2026-09-14: Felder, die bisher nur in config.json lebten (Master-
      // Schalter, Embedded-Port, Publish-Intervall, Client-ID, Keepalive,
      // Reconnect-Periode, Connect-Timeout, TLS-Prüfung). Bereiche hart
      // begrenzt — ein 100-ms-Reconnect wäre genau der Sturm, den T-04-04
      // verhindert.
      if (typeof body.enabled === 'boolean') patch.enabled = body.enabled;
      const intField = (key, min, max, error, target = patch) => {
        if (body[key] === undefined || body[key] === null || body[key] === '') return null;
        const n = Number(body[key]);
        if (!Number.isInteger(n) || n < min || n > max) return error;
        target[key] = n;
        return null;
      };
      const rangeErr = intField('publishIntervalMs', 1000, 3_600_000, 'invalid_publish_interval')
        || intField('keepaliveSec', 5, 3600, 'invalid_keepalive')
        || intField('reconnectPeriodMs', 1000, 600_000, 'invalid_reconnect_period')
        || intField('connectTimeoutMs', 1000, 120_000, 'invalid_connect_timeout');
      if (rangeErr) return json(res, 400, { ok: false, error: rangeErr });
      if (body.embeddedPort !== undefined && body.embeddedPort !== null && body.embeddedPort !== '') {
        const p = Number(body.embeddedPort);
        if (!Number.isInteger(p) || p < 1024 || p > 65535) return json(res, 400, { ok: false, error: 'invalid_embedded_port' });
        patch.embeddedBroker = (patch.embeddedBroker && typeof patch.embeddedBroker === 'object') ? patch.embeddedBroker : { enabled: false };
        patch.embeddedBroker.port = p;
      }
      if (typeof body.clientId === 'string') {
        const cid = body.clientId.trim();
        if (cid && !/^[A-Za-z0-9_.:-]{1,64}$/.test(cid)) return json(res, 400, { ok: false, error: 'invalid_client_id' });
        if (cid) patch.clientId = cid; else delete patch.clientId;
      }
      if (typeof body.rejectUnauthorized === 'boolean') patch.rejectUnauthorized = body.rejectUnauthorized;
      next.mqtt = patch;
      // Gegenprüfung bca61061 (P2): mit neuer Broker-Adresse wandern die
      // gespeicherten Zugangsdaten nicht mit (wie restoreRedacted für /api/config).
      // Nur was der Request NICHT neu gesetzt hat (fehlt oder „***“) — eingegebene
      // Werte bleiben auch bei neuer Adresse (Gegenprüfung 4fe254c9, P1).
      const keptMqtt = [];
      if (typeof body.username !== 'string') keptMqtt.push('mqtt.username');
      if (typeof body.password !== 'string' || body.password === '***') keptMqtt.push('mqtt.password');
      const droppedMqtt = dropSecretsForChangedTargets(next, ctx.getRawCfg() || {}, keptMqtt);
      if (droppedMqtt.length) pushLog('config_secret_dropped_target_changed', { paths: droppedMqtt }, actorContext(req));
      let result;
      try {
        result = ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('family_mqtt_config_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      // applyNow: Hub (und Publisher-Timer) im Prozess neu starten, damit die
      // Änderung sofort gilt — der Service-Neustart aus GH #9 entfällt.
      let applied = false;
      let restartRequired = !!(result && result.restartRequired);
      if (body.applyNow === true && ctx.mqttHub && typeof ctx.mqttHub.restart === 'function') {
        try {
          await ctx.mqttHub.restart();
          if (ctx.mqttPublisher && typeof ctx.mqttPublisher.restart === 'function') await ctx.mqttPublisher.restart();
          // Command-Subscriber auf ggf. geändertes topicPrefix neu abonnieren,
          // sonst kämen Befehle nach einem Präfix-Wechsel erst nach Neustart an.
          if (typeof ctx.mqttCommandSubscriber?.resubscribe === 'function') ctx.mqttCommandSubscriber.resubscribe();
          applied = true;
          restartRequired = false;
        } catch (e) {
          pushLog('mqtt_config_apply_error', { error: e.message }, 'warn');
        }
      }
      pushLog('family_mqtt_config_saved', {
        enabled: patch.enabled !== false,
        brokerUrl: patch.brokerUrl ? redactUrlCreds(patch.brokerUrl) : null,
        embedded: !!(patch.embeddedBroker && patch.embeddedBroker.enabled),
        usernameSet: !!patch.username,
        passwordSet: !!patch.password,
        applied,
        restartRequired
      }, actorContext(req));
      return json(res, 200, {
        ok: true,
        restartRequired,
        applied,
        mqtt: mqttConfigView(patch)
      });
    }

    // ──────────────────────────────────────────────────────────────────────
    // Phase 17 Plan 03: License management endpoints.
    // POST /api/license/activate   — operator submits a new key
    // GET  /api/license/state      — settings UI reads current status (redacted)
    // POST /api/license/revalidate — "Jetzt prüfen" — same code path as poller
    // POST /api/license/remove     — clear the local license record
    //
    // All four require checkAuth. The LAN_SAFE_ENDPOINTS allowlist above does
    // NOT include any /api/license/* path, so external callers must use
    // Bearer regardless of source IP (T-17-03-01 mitigation).
    //
    // GET /state NEVER returns the plaintext license_key — getState() in the
    // service redacts the field to null before return (T-17-03-02).
    // ──────────────────────────────────────────────────────────────────────
    if (url.pathname === '/api/license/activate' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      const key = typeof body?.key === 'string' ? body.key.trim() : '';
      if (!key) return json(res, 400, { ok: false, error: 'empty_key' });
      const result = await licenseService.activateLicense(key);
      const code = result.ok
        ? 200
        : (result.error === 'server_error' || result.error === 'keygen_account_not_configured' ? 503 : 422);
      return json(res, code, result);
    }

    if (url.pathname === '/api/license/state' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      return json(res, 200, licenseService.getState());
    }

    if (url.pathname === '/api/license/revalidate' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const result = await licenseService.revalidateLicense();
      const code = result.ok
        ? 200
        : (result.error === 'server_error'
            || result.error === 'keygen_account_not_configured'
            || result.error === 'no_license_active'
            ? 503 : 422);
      return json(res, code, result);
    }

    if (url.pathname === '/api/license/remove' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const result = licenseService.removeLicense();
      return json(res, 200, result);
    }

    // Stufe-C node-lock: bind the ACTIVE license to this appliance. Calls the
    // server activation proxy (fest webhook.dvhub.de, Strix L-0006),
    // which mints a Keygen machine bound to this box's appliance-id and returns a
    // signed offline machine file; the service verifies it OFFLINE + asserts the
    // bound fingerprint == this appliance before persisting (activateNodeLock).
    // No body — binds the persisted key. Transport/proxy failures are 503 (state
    // unchanged, retryable); a crypto/binding failure is a hard 422. Gelingt die
    // Bindung, hebt das eine Pro-Sperre wegen „andere Box“ auf (Strix L-0005).
    // Achtung: der Proxy gibt den Slot einer anderen Box frei, wenn deren
    // Bindung älter als 24 h ist — das ist hier ein bewusster Knopfdruck.
    if (url.pathname === '/api/license/activate-node-lock' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const result = await licenseService.activateNodeLock();
      const code = result.ok
        ? 200
        : (result.error === 'server_error' || result.error === 'activation_proxy_not_configured' ? 503 : 422);
      return json(res, code, result);
    }

    // DASH-01: Family dashboard HTML (D-03 direct URL, D-02 no topbar/Kiosk feel)
    // Served via servePage so the filename 'family.html' stays inside publicDir.
    // Phase 17 Plan 04: license-gated. Without a Pro licence the page route
    // returns 403 {error:'pro_required', feature:'family-dashboard'} — the
    // top-nav lock badge + Pro-modal (Plan 17-05) handle the UX. The static
    // assets /family.js + /family.css are NOT individually gated — without the
    // gated /family page no browser loads them, and a raw curl returns inert JS
    // source (no application logic executes). Matches SPEC R-6 acceptance.
    if (url.pathname === '/family' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      return servePage(res, 'family.html');
    }

    // Phase 24-04 (T-24-PRO-SHELL): a direct GET /family.html previously matched
    // NO route here → fell through to serveStatic → served public/family.html
    // RAW (path/MIME check only, no gate), bypassing the Pro-gate that /family
    // (above) and every /api/family/* route enforce. Gate the static shell with
    // the SAME requirePro guard, BEFORE the serveStatic fallback. The inert
    // assets /family.js + /family.css stay ungated (see the comment above the
    // /family route): without the gated shell no browser loads them, and a raw
    // curl returns inert source (no application logic runs).
    if (url.pathname === '/family.html' && req.method === 'GET') {
      if (!requirePro(req, res, 'family-dashboard')) return;
      return servePage(res, 'family.html');
    }

    // --- Device API (D-15, INTG-05) ---
    // GET /api/devices — device list
    if (url.pathname === '/api/devices' && req.method === 'GET') {
      const devices = ctx.deviceService?.getDevices() || [];
      return json(res, 200, devices);
    }

    // GET /api/devices/:id — single device with history from PostgreSQL
    if (url.pathname.startsWith('/api/devices/') && req.method === 'GET') {
      const deviceId = decodeURIComponent(url.pathname.split('/api/devices/')[1]);
      if (!deviceId) return json(res, 400, { error: 'Missing device ID' });
      // M-2 (Plan 16-03): split('/api/devices/')[1] keeps embedded slashes, so
      // `/api/devices/a/b` would yield deviceId='a/b'. A device id is a single
      // path segment — reject any id carrying a slash.
      if (deviceId.includes('/')) return json(res, 400, { ok: false, error: 'invalid_device_id' });
      const devices = ctx.deviceService?.getDevices() || [];
      const device = devices.find(d => d.id === deviceId);
      if (!device) return json(res, 404, { error: 'Device not found' });
      let history = [];
      if (ctx.db) {
        try {
          // LIMIT uses the DEVICE_HISTORY_ROW_LIMIT module constant (288 =
          // 24h of 5-min readings). It is a trusted compile-time integer, not
          // user input — safe to interpolate; device_id stays parameterised.
          const result = await ctx.db.query(
            `SELECT ts_utc, power_w, energy_today_wh, online FROM device_readings WHERE device_id = $1 ORDER BY ts_utc DESC LIMIT ${DEVICE_HISTORY_ROW_LIMIT}`,
            [deviceId]
          );
          history = result.rows;
        } catch (err) {
          pushLog('device_history_error', { device: deviceId, error: err.message });
        }
      }
      return json(res, 200, { ...device, history });
    }

    // GET /api/integrations/status — integration status overview (D-08)
    // GET /api/mobile-link/integrations — dieselbe Übersicht für die Handy-App,
    // aber neu aufgebaut per Positivliste (services/mobile-link/integrations-view.js):
    // ohne Adressen im Heimnetz, Benutzernamen, Kennungen und Fehlertexte. Nur
    // dieser Weg ist für die App freigegeben (permissions.js), nie /status selbst.
    const mobileIntegrations = url.pathname === '/api/mobile-link/integrations' && req.method === 'GET';
    // (Die Bedingung beginnt bewusst mit dem /status-Vergleich: Daran finden die Quelltext-Tests den Block.)
    if (url.pathname === '/api/integrations/status' && req.method === 'GET' || mobileIntegrations) {
      const mqttCfg = getCfg().mqtt || {};
      const payload = {
        timestamp: Date.now(),
        mqtt: {
          enabled: !!mqttCfg.enabled,
          connected: ctx.mqttHub?.connected ?? false,
          // Plan 08-03 Task 2: strip user:pass from the broker URL before emit.
          // Previously this field leaked the full `mqtt://user:secret@host:1883` to
          // any (now-authenticated) client. We keep the host/port intact so the UI
          // can still display "which broker am I on" without exposing credentials.
          broker: mqttCfg.brokerUrl ? redactUrlCreds(mqttCfg.brokerUrl) : 'embedded',
          embedded: !mqttCfg.brokerUrl,
          topicCount: ctx.mqttPublisher?.topicCount ?? 0,
          // Phase 21 (2026-05-23): operator-settable knobs for the MQTT drawer.
          // brokerUrl is echoed verbatim (without password — redactUrlCreds);
          // username is plain text; passwordSet is a boolean (never the value).
          config: mqttConfigView(mqttCfg)
        },
        tesla: {
          enabled: getCfg().integrations?.tesla?.enabled ?? false,
          state: ctx.teslamateService?.getState() || null,
          lastUpdate: ctx.teslamateService?.lastUpdateAt || null,
          broker: mqttCfg.brokerUrl ? redactUrlCreds(mqttCfg.brokerUrl) : 'embedded',
          subscriptionTopic: ctx.teslamateService?.getSubscriptionTopic?.() || null,
          config: { name: getCfg().integrations?.tesla?.name || 'Tesla', teslamateCarId: getCfg().integrations?.tesla?.teslamateCarId ?? 1, snapshotIntervalSec: getCfg().integrations?.tesla?.snapshotIntervalSec ?? 300, topicPrefix: getCfg().integrations?.tesla?.topicPrefix || 'teslamate/cars' }
        },
        homeAssistant: {
          haDiscovery: mqttCfg.haDiscovery?.enabled ?? false,
          topicsPublished: ctx.mqttPublisher?.topicCount ?? 0
        },
        // Phase 09.4 D-09 — victron/mid/luox identity (Wave-3 hybrid-card header).
        // Every field `|| null` (D-02 graceful-degrade). Only host (LAN IP),
        // modelId, serial, firmware — non-secret identity (threat T-09.4-05).
        victron: {
          host: getCfg().victron?.host || null,
          modelId: getCfg().victron?.modelId || null,
          firmware: ctx.healthTracker?.snapshot?.()?.victron?.firmware || null
        },
        // MID grid meter (#23 follow-up 2026-06-13). The configurable Modbus
        // connection lives at cfg.meter (host/port/unitId/address); cfg.mid keeps
        // optional identity (serial). configured = a Modbus meter host is set.
        mid: (() => {
          const m = getCfg().meter || {};
          return {
            serial: getCfg().mid?.serial || getCfg().mid?.serialNumber || null,
            host: m.host || null,
            port: m.port ?? null,
            unitId: m.unitId ?? null,
            address: m.address ?? null,
            configured: !!m.host,
            firmware: ctx.healthTracker?.snapshot?.()?.mid?.firmware || null
          };
        })(),
        dveos: (() => {
          // DV-EOS fork optimizer status (non-blocking — no live ping here; the
          // dedicated /api/integrations/dveos GET does the reachability check).
          const opt = getCfg().optimizer || {};
          const primarySource = opt.primarySource || 'internal';
          const enabled = resolveEosProxy(getCfg()).enabled;
          // Preisprognose für den EOS-Schwanz (1.0.11, price-outlook.js):
          // live / gespeichert / nicht verfügbar seit … / aus (Zone, Quelle).
          let priceOutlook = null;
          try {
            const cur = ctx.priceOutlook?.current?.();
            if (cur) priceOutlook = { status: cur.status, reason: cur.reason ?? null, issuedAt: cur.issuedAt ?? null, unavailableSince: cur.unavailableSince ?? null };
          } catch { priceOutlook = null; }
          return {
            enabled,
            primarySource,
            active: enabled && (primarySource === 'eos' || primarySource === 'best'),
            url: (opt.eosProxy && opt.eosProxy.url) || '',
            priceOutlook
          };
        })(),
        luox: {
          identifier: getCfg().luox?.identifier || getCfg().luox?.host || null,
          firmware: ctx.healthTracker?.snapshot?.()?.luox?.firmware || null
        },
        loxone: {
          configured: !!getCfg().loxone
        },
        devices: {
          total: ctx.deviceService?.getDevices()?.length ?? 0,
          online: ctx.deviceService?.getDevices()?.filter(d => d.online)?.length ?? 0,
          list: ctx.deviceService?.getDevices() || []
        },
        notifications: {
          enabled: getCfg().notifications?.enabled ?? false,
          // Phase 09.4 D-06: list ALL configured providers (incl. disabled) with an enabled flag.
          // Phase 09.4 gap-closure: 'uptime-kuma' is no longer a notification
          // provider (it duplicated the `monitoring` block) — filter out any
          // stale config entry so it never re-appears as a provider badge.
          providers: Object.entries(getCfg().notifications?.providers || {})
            .filter(([name]) => name !== 'uptime-kuma')
            .map(([name, v]) => ({ name, enabled: !!v.enabled }))
        },
        // Phase 20-05 (D-08, T-20-05-02): VRM credentials payload feeding the
        // /integrations VRM conn-card. NEVER emit the raw vrmToken — the UI
        // only needs the boolean vrmTokenSet for the status-detection switch.
        vrm: {
          enabled: !!(getCfg().telemetry?.historyImport?.enabled),
          vrmPortalId: getCfg().telemetry?.historyImport?.vrmPortalId || null,
          vrmTokenSet: !!(getCfg().telemetry?.historyImport?.vrmToken)
        },
        // Phase 20-06 (D-09, T-20-06-01): per-provider booleans feeding the
        // Forecast-Provider Sammelkarte. NEVER emit raw apiKey OR siteId —
        // the UI only needs the boolean *Set markers + nowcastEnabled flag.
        // Aggregated card consumes these via getSystemStatus('forecast-providers')
        // and buildIdentityLine('forecast-providers'). Payload key MUST match
        // SYSTEMS[*].key in integrations.js (kebab-case to match the conn-card's
        // data-system="forecast-providers" attribute) so renderAll's data[sys.key]
        // lookup resolves the subtree (#20-VERIFICATION gap 1).
        'forecast-providers': {
          solcast: {
            enabled: !!(getCfg().forecast?.solcast?.enabled),
            apiKeySet: !!(getCfg().forecast?.solcast?.apiKey),
            siteIdSet: !!(getCfg().forecast?.solcast?.siteId)
          },
          pvnode: {
            // pvnode has no schema enabled flag — derive from apiKey presence.
            enabled: !!(getCfg().forecast?.pvnode?.apiKey),
            apiKeySet: !!(getCfg().forecast?.pvnode?.apiKey),
            siteIdSet: !!(getCfg().forecast?.pvnode?.siteId),
            // pvnode v2: Nowcast ist keine eigene Option mehr, sondern in den
            // bezahlten Plänen enthalten → aus dem Plan abgeleitet, nicht aus
            // dem (toten) Legacy-Flag forecast.pvnode.nowcastEnabled.
            nowcastEnabled: !!pvnodePlanFor(getCfg().forecast?.pvnode?.plan).nowcast
          }
        },
        // EVCC wallbox (#23, 2026-06-13). Card consumes this via
        // getSystemStatus('evcc') + buildStats('evcc'). reachable/loadpointCount
        // come from the live integration poll (never a secret).
        evcc: (() => {
          const es = ctx.evccIntegration?.getStatus?.() || {};
          const lps = Array.isArray(es.loadpoints) ? es.loadpoints : [];
          return {
            url: getCfg().evcc?.url || null,
            reachable: lps.length > 0,
            loadpointCount: lps.length,
            dashboardLoadpoint: getCfg().evcc?.dashboardLoadpoint ?? null,
            lastError: es.lastError || null,
            // Gewählte Wallbox (Kachel „Wallbox“): bei OpenEVSE / go-e Zustand
            // direkt von der Box (charger-status.js), nicht von evcc.
            wallboxType: getCfg().wallbox?.type || 'evcc',
            charger: (() => {
              const raw = ctx.chargerStatus?.raw?.();
              const fresh = ctx.chargerStatus?.fresh?.();
              if (!raw) return null;
              return {
                reachable: !!fresh,
                connected: fresh ? fresh.connected : null,
                charging: fresh ? fresh.charging : null,
                powerW: fresh ? fresh.powerW : null,
                mode: ctx.mainWallbox?.state?.()?.mode || null,
                lastError: raw.error || null,
              };
            })(),
          };
        })(),
        // § 14a: Mindestleistung, Geräte, aktuelle Begrenzung (services/paragraph14a).
        p14a: (() => {
          const p = ctx.p14a?.summary?.();
          if (!p) return { available: false };
          return {
            available: true,
            active: p.active === true,
            source: p.source || null,
            limitW: p.limitW ?? null,
            pminW: p.pminW ?? 0,
            n: p.n ?? 0,
            devices: (p.devices || []).length,
            relayEnabled: p.relay?.enabled === true,
          };
        })(),
        // EEBUS: nur Zustände und Zähler, keine Schlüssel.
        eebus: (() => {
          const st = ctx.eebus?.status?.() || { enabled: false };
          const grid = (st.trusted || []).find((t) => t.role === 'grid');
          const STATE_LABELS = {
            disabled: '—', init: 'Start', unlimited_controlled: 'frei', limited: 'begrenzt',
            failsafe: 'Failsafe', unlimited_autonomous: 'frei (autonom)',
          };
          const STATUS_LABELS = {
            disabled: 'aus', not_installed: 'nicht installiert', starting: 'startet', running: 'läuft',
            restarting: 'Neustart', error: 'Fehler', stopped: 'gestoppt',
          };
          return {
            enabled: st.enabled === true,
            status: st.status || 'disabled',
            statusLabel: STATUS_LABELS[st.status] || st.status || '—',
            gridPeer: Boolean(grid),
            gridConnected: grid?.connected === true,
            gridStateLabel: STATE_LABELS[st.grid?.lpc?.state] || null,
            devices: (st.trusted || []).filter((t) => t.role === 'device').length,
          };
        })(),
        // Planbare Verbraucher (eigene Integration). Nur Zaehler.
        schedulable: (() => {
          const cfgNow = getCfg();
          let list;
          try { list = loadSchedulableDevices(cfgNow).devices || []; } catch { list = []; }
          const active = list.filter((d) => d.enabled !== false);
          return {
            total: active.length,
            deferrable: active.filter((d) => d.kind === 'deferrable').length,
            modulating: active.filter((d) => d.kind === 'modulating').length,
            eosActive: cfgNow.optimizer?.enabled === true
          };
        })(),
        // PV-Strings / Solar-Logger. Nur Zaehler und Zeitstempel.
        pvstrings: (() => {
          const st = ctx.pvStrings?.getStatus?.() || {};
          const cfg = getCfg();
          return {
            enabled: cfg.pvStrings?.enabled === true,
            sourceCount: Array.isArray(cfg.pvStrings?.sources) ? cfg.pvStrings.sources.length : 0,
            groupCount: Array.isArray(cfg.pvStrings?.groups) ? cfg.pvStrings.groups.length : 0,
            lastSyncAt: st.lastSyncAt || null,
            lastError: st.lastError || null,
            backfillRunning: !!st.backfill?.running
          };
        })()
      };
      if (mobileIntegrations) return json(res, 200, mobileIntegrationsView(payload));
      return json(res, 200, payload);
    }

    // --- PV-Strings / Solar-Logger (services/pv-strings) ---
    if (url.pathname === '/api/pv-strings' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      try {
        return json(res, 200, { ok: true, ...(await ctx.pvStrings.overview({ wait: false })) });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }
    if (url.pathname === '/api/pv-strings/discover' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      try {
        const r = await ctx.pvStrings.discover();
        return json(res, r.ok ? 200 : 502, r);
      } catch (e) {
        return json(res, 502, { ok: false, error: e.message });
      }
    }
    if (url.pathname === '/api/pv-strings/discover-fronius' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      const host = normalizeFroniusHost(url.searchParams.get('host'));
      if (!host) return json(res, 400, { ok: false, error: 'host: IP oder Hostname im Heimnetz (z.B. 192.168.x.x, symo.local), ohne http:// und Pfad' });
      try {
        const r = await ctx.pvStrings.discoverFronius(host);
        return json(res, r.ok ? 200 : 502, r);
      } catch (e) {
        return json(res, 502, { ok: false, error: e.message });
      }
    }
    if (url.pathname === '/api/pv-strings' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') return json(res, 400, { ok: false, error: 'object required' });
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      const ps = (next.pvStrings && typeof next.pvStrings === 'object') ? next.pvStrings : {};
      if ('enabled' in body) ps.enabled = body.enabled === true;
      if ('backfillDays' in body) {
        const v = Number(body.backfillDays);
        if (!Number.isInteger(v) || v < 1 || v > 730) return json(res, 400, { ok: false, error: 'backfillDays must be 1..730' });
        ps.backfillDays = v;
      }
      if ('sources' in body) {
        if (!Array.isArray(body.sources) || body.sources.length > 32) return json(res, 400, { ok: false, error: 'sources must be a list (max 32)' });
        const cleaned = resolvePvStringSources({ pvStrings: { sources: body.sources } })
          .map(({ id, label, kind, instance, tracker, host, mppt, kwp }) => (kind === 'fronius_mppt'
            ? { id, label, kind, host, mppt, ...(kwp ? { kwp } : {}) }
            : { id, label, kind, instance, tracker, ...(kwp ? { kwp } : {}) }));
        if (cleaned.length !== body.sources.length) return json(res, 400, { ok: false, error: 'invalid source (id a-z0-9_-, ids unique; victron_vrm_tracker: instance/tracker >= 0; fronius_mppt: host + mppt 1..4)' });
        ps.sources = cleaned;
      }
      if ('groups' in body) {
        if (!Array.isArray(body.groups) || body.groups.length > 16) return json(res, 400, { ok: false, error: 'groups must be a list (max 16)' });
        const cleaned = resolvePvStringGroups({ pvStrings: { groups: body.groups } }, resolvePvStringSources({ pvStrings: { sources: ps.sources } }))
          .map(({ id, label, members }) => ({ id, label, members }));
        if (cleaned.length !== body.groups.length) return json(res, 400, { ok: false, error: 'invalid group (id a-z0-9_-, not a string id, >= 2 existing members)' });
        ps.groups = cleaned;
      }
      // T-MPPT-TELEMETRY: Anzeige-Metadaten je MPPT-Modulnummer (Beschriftung,
      // kWp). Nur bekannte Modulnummern 1..999; Labels auf 80 Zeichen gekappt.
      if ('mppt' in body) {
        const m = (body.mppt && typeof body.mppt === 'object') ? body.mppt : {};
        const labels = {};
        const kwp = {};
        for (const [k, v] of Object.entries(m.labels && typeof m.labels === 'object' ? m.labels : {})) {
          if (!isMpptModule(Number(k))) continue;
          const label = String(v == null ? '' : v).trim().slice(0, 80);
          if (label) labels[Number(k)] = label;
        }
        for (const [k, v] of Object.entries(m.kwp && typeof m.kwp === 'object' ? m.kwp : {})) {
          if (!isMpptModule(Number(k))) continue;
          const val = Number(v);
          if (Number.isFinite(val) && val > 0) kwp[Number(k)] = val;
        }
        ps.mppt = { labels, kwp };
      }
      next.pvStrings = ps;
      try { ctx.saveAndApplyConfig(next); } catch { return json(res, 500, { ok: false, error: 'save failed' }); }
      pushLog('pv_strings_config_saved', { enabled: ps.enabled === true, sources: (ps.sources || []).length, groups: (ps.groups || []).length }, actorContext(req));
      return json(res, 200, { ok: true, pvStrings: ps });
    }
    if (url.pathname === '/api/pv-strings/backfill' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      let body = {};
      try { body = (await parseBody(req)) || {}; } catch { /* leer = Standard */ }
      if (ctx.pvStrings.getStatus().backfill.running) return json(res, 409, { ok: false, error: 'laeuft bereits' });
      // Im Hintergrund: das Nachladen dauert je nach Zeitraum Minuten.
      ctx.pvStrings.backfill({ days: body.days }).catch(() => {});
      return json(res, 202, { ok: true, started: true });
    }
    if (url.pathname === '/api/pv-strings/export.csv' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      const id = String(url.searchParams.get('id') || '');
      const startRaw = parseIsoOrNull(url.searchParams.get('start'));
      const endRaw = parseIsoOrNull(url.searchParams.get('end'));
      if (startRaw === false || endRaw === false) return json(res, 400, { ok: false, error: 'invalid_timestamp' });
      const end = endRaw || new Date().toISOString();
      const start = startRaw || new Date(Date.parse(end) - 730 * 86400000).toISOString();
      try {
        const r = await ctx.pvStrings.readSeries(id, { start, end });
        if (!r) return json(res, 404, { ok: false, error: 'unknown string id' });
        const csv = buildPvnodeCsv(r.rows, { timeZone: getCfg().schedule?.timezone || 'Europe/Berlin' });
        res.writeHead(200, {
          'content-type': 'text/csv; charset=utf-8',
          'content-disposition': `attachment; filename="pvnode-${r.source.id}.csv"`,
          'cache-control': 'no-store'
        });
        res.end(csv);
        return;
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- T-MPPT-TELEMETRY: SunSpec-M160-Per-MPPT-Strings (Leitstand + pvnode) ---
    // Uebersicht je MPPT-String aus energy_slots_15m (Abdeckung, Tagesertraege),
    // ergaenzt um die aktuell vom Poller gelesenen Module (state.victron.mppt =
    // Live-Leistung je String). Nur Tracking/Anzeige → checkAuth (LAN-ok).
    if (url.pathname === '/api/pv-strings/mppt' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      try {
        // Getrennter Betrieb (Runtime-Worker): der Poller läuft im Runtime-Prozess, die Live-Werte stehen im
        // Status-Schnappschuss (runtime-state.js VICTRON_FIELDS) — sonst wie bisher state.victron.
        const workerMppt = ctx.getCachedRuntimeStatusPayload?.()?.victron?.mppt;
        const liveSrc = Array.isArray(workerMppt) ? workerMppt : state?.victron?.mppt;
        const live = Array.isArray(liveSrc) ? liveSrc : [];
        const activeModules = live.map((m) => Number(m?.n)).filter((n) => isMpptModule(n));
        const liveByN = new Map(live.map((m) => [Number(m?.n), m]));
        const overview = await ctx.pvStrings.mpptOverview(activeModules);
        const sources = overview.map((s) => {
          const lv = liveByN.get(s.n);
          return { ...s, liveW: lv && Number.isFinite(Number(lv.w)) ? Number(lv.w) : null,
            liveV: lv && lv.v != null ? Number(lv.v) : null };
        });
        return json(res, 200, { ok: true, enabled: activeModules.length > 0, sources });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }
    // pvnode-Export EINER MPPT-Reihe (Erzeugung in W je 15-min-Slot). Bearer-
    // pflichtig (BEARER_REQUIRED_ENDPOINTS) — externer Datenabzug.
    if (url.pathname === '/api/pv-strings/mppt-export.csv' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.pvStrings) return json(res, 503, { ok: false, error: 'pv strings not available' });
      const n = Number(url.searchParams.get('n'));
      if (!isMpptModule(n)) return json(res, 400, { ok: false, error: 'n: MPPT-Modulnummer 1..999' });
      const startRaw = parseIsoOrNull(url.searchParams.get('start'));
      const endRaw = parseIsoOrNull(url.searchParams.get('end'));
      if (startRaw === false || endRaw === false) return json(res, 400, { ok: false, error: 'invalid_timestamp' });
      const end = endRaw || new Date().toISOString();
      const start = startRaw || new Date(Date.parse(end) - 730 * 86400000).toISOString();
      try {
        const r = await ctx.pvStrings.readMpptSeries(n, { start, end });
        if (!r) return json(res, 400, { ok: false, error: 'n: MPPT-Modulnummer 1..999' });
        const csv = buildMpptPvnodeCsv(r.rows, { timeZone: getCfg().schedule?.timezone || 'Europe/Berlin' });
        res.writeHead(200, {
          'content-type': 'text/csv; charset=utf-8',
          'content-disposition': `attachment; filename="pvnode-mppt-${n}.csv"`,
          'cache-control': 'no-store'
        });
        res.end(csv);
        return;
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // GET /api/integrations/health — all-in-one per-system health response
    // (Phase 09.2 D-17 revised). Bearer auth required from any source — NOT
    // in LAN_SAFE_ENDPOINTS (T-09.2-AUTHZ): per-system telemetry topology +
    // last-sample timestamps are reconnaissance-relevant. Featured-Row is
    // Victron-only (D-19 revised — see CONTEXT.md; we use an external direct
    // marketer rather than direct EPEX trading). 5-second cache (D-18).
    if (url.pathname === '/api/integrations/health' && req.method === 'GET') {
      // checkAuth has already run (any non-LAN-safe /api/* path goes through
      // the gate at line ~1383). Proceed straight to cache check.
      const now = Date.now();
      if (healthCacheEntry && healthCacheEntry.expiresAt > now) {
        return json(res, 200, healthCacheEntry.payload);
      }
      try {
        const trackerSnap = ctx.healthTracker?.snapshot?.() || {};
        // Victron heartbeat = seconds since last sample. Null when the tracker
        // has no Victron entry yet (boot, before first poll).
        const victronSnap = trackerSnap.victron;
        let heartbeatSec = null;
        if (victronSnap && victronSnap.lastSampleAt) {
          const ageMs = now - new Date(victronSnap.lastSampleAt).getTime();
          if (Number.isFinite(ageMs) && ageMs >= 0) heartbeatSec = Math.round(ageMs / 1000);
        }
        // Featured-Row payload — Victron-only per D-19 revised.
        // No LUOX revenue / bid-count / EEG-uplift / activation-age fields
        // (the source table required for those metrics does not exist —
        // see CONTEXT.md D-19 revised). Wave-0 test 5 enforces the absence.
        const featured = {
          victronHeartbeatSec: heartbeatSec,
          victronEssMode: state.meter?.essMode ?? state.essMode ?? null,
        };
        const payload = { ...trackerSnap, featured };
        // MQTT aus: alte Proben (aus der Sicherung beim Neustart geladen) nicht
        // als Gesundheit ausgeben — die Kachel zeigt dann „Inaktiv“.
        if (!getCfg().mqtt?.enabled) delete payload.mqtt;
        healthCacheEntry = { payload, expiresAt: now + HEALTH_CACHE_TTL_MS };
        return json(res, 200, payload);
      } catch (e) {
        pushLog('integrations_health_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // GET /api/integrations/mqtt/topics — live inbound topic registry (Phase 09.4 D-05).
    // LAN-safe GET like /integrations/health; the topic-observer subscribes to '#'
    // and maintains an in-memory Map. No TTL cache — the Inspector drawer wants
    // live data and the Map read is cheap. `connected` distinguishes "MQTT off"
    // from "no topics yet" (RESEARCH Pitfall 7).
    if (url.pathname === '/api/integrations/mqtt/topics' && req.method === 'GET') {
      const topics = ctx.mqttTopicObserver?.getTopics?.() || [];
      return json(res, 200, {
        connected: ctx.mqttHub?.connected ?? false,
        observedSince: ctx.mqttTopicObserver?.observedSince ?? null,
        total: topics.length,
        topics
      });
    }

    // GET /api/integrations/mqtt/status — Zustandsmaschine + Ereignis-Ring des
    // Hubs für den Verbindung-Tab (2026-09-14). LAN-safe GET wie /topics.
    // config ist die redigierte Sicht (Passwort nur als passwordSet).
    if (url.pathname === '/api/integrations/mqtt/status' && req.method === 'GET') {
      const hub = ctx.mqttHub;
      const limit = Number(url.searchParams.get('limit')) || 100;
      return json(res, 200, {
        ok: true,
        status: hub?.getStatus?.() || { enabled: false, state: 'idle', connected: hub?.connected ?? false },
        log: hub?.getLog?.(limit) || [],
        config: mqttConfigView(getCfg().mqtt || {})
      });
    }

    // POST /api/integrations/mqtt/action { action: connect|disconnect|reconnect }
    // Steuerung ohne Service-Neustart. reconnect = Hub komplett neu (liest die
    // Config neu, startet auch den Embedded-Broker neu).
    if (url.pathname === '/api/integrations/mqtt/action' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid_json' }); }
      const action = body && typeof body.action === 'string' ? body.action : '';
      const hub = ctx.mqttHub;
      const fnByAction = { connect: 'connect', disconnect: 'disconnect', reconnect: 'restart' };
      const fn = fnByAction[action];
      if (!fn) return json(res, 400, { ok: false, error: 'invalid_action' });
      if (!hub || typeof hub[fn] !== 'function') return json(res, 503, { ok: false, error: 'mqtt_hub_unavailable' });
      let result;
      try {
        result = await hub[fn]();
      } catch (e) {
        pushLog('mqtt_action_error', { action, error: e.message }, 'warn');
        return json(res, 500, { ok: false, error: e.message });
      }
      pushLog('mqtt_action', { action, ok: !!result?.ok, reason: result?.reason || null }, actorContext(req));
      return json(res, 200, {
        ok: !!result?.ok,
        reason: result?.reason || null,
        status: hub.getStatus?.() || null
      });
    }

    // Benachrichtigungs-Provider (ntfy, Telegram, Pushover): routes/notification-routes.js.
    {
      const handled = await notificationRoutes(req, res, url);
      if (handled !== false) return handled;
    }

    // === Phase 20-04: Uptime-Kuma dedicated endpoints (D-12 server-side-merge) ===
    // KRITISCH: writes to cfg.monitoring.* — NEVER cfg.notifications.providers.uptime-kuma
    // (Pitfall 1 — Phase 09.4 gap-closure cleaned that up; the heartbeat code in
    // server.js:1442-1496 reads ONLY cfg.monitoring.{pushUrl,pushIntervalSec,signingKey},
    // so writing to notifications.providers.uptime-kuma would create a dead-config
    // branch that the UI shows but the heartbeat ignores). saveAndApplyConfig
    // already triggers startMonitoringHeartbeat() reload (server.js:411).
    if (url.pathname === '/api/integrations/uptime-kuma' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const mon = raw.monitoring || {};
      return json(res, 200, {
        ok: true,
        enabled: !!mon.enabled,
        // pushUrl emitted in clear per Phase 09.4-06 decision (the path-token
        // is operator-set, never historically redacted, and operator needs to
        // see which monitor their heartbeat writes to). config-redaction.js
        // does not list monitoring.pushUrl in REDACTED_PATHS — consistent.
        pushUrl: mon.pushUrl || '',
        pushIntervalSec: typeof mon.pushIntervalSec === 'number' ? mon.pushIntervalSec : 240
      });
    }

    if (url.pathname === '/api/integrations/uptime-kuma' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const pushUrl = clip(body.pushUrl, 512);
      // SSRF guard at save-time (defence in depth — T-20-04-01). Only enforced
      // when the integration is being enabled WITH a URL — allows operator to
      // disable Kuma without erasing the stored URL (Pitfall: validation
      // would otherwise reject a now-disabled-but-still-stored URL).
      if (body.enabled && pushUrl && !isAllowedHeartbeatUrl(pushUrl)) {
        return json(res, 400, { ok: false, error: 'invalid_url' });
      }
      // Server-side clamp [30, 600] per T-20-04-07 — operator-friendly (UI
      // also enforces min=30 max=600 attrs); reject would force a re-type.
      const interval = Math.max(30, Math.min(600, Number(body.pushIntervalSec) || 240));
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.monitoring = (next.monitoring && typeof next.monitoring === 'object') ? next.monitoring : {};
      next.monitoring.enabled = !!body.enabled;
      next.monitoring.pushUrl = pushUrl;
      next.monitoring.pushIntervalSec = interval;
      try {
        // saveAndApplyConfig() in server.js calls startMonitoringHeartbeat()
        // which reads the new monitoring.* values, so no extra reload needed.
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('uptime_kuma_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('uptime_kuma_saved', {
        enabled: !!body.enabled,
        pushUrlSet: !!pushUrl,
        interval
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    if (url.pathname === '/api/integrations/uptime-kuma/test' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }

      const cfg = ctx.getRawCfg?.() || {};
      const stored = cfg.monitoring || {};
      // Pitfall 2 + Pitfall 5 combined: prefer the operator's typed (unsaved)
      // URL, fall back to the stored one. This is why we do NOT use
      // ctx.monitoringAlertPush — that helper closes over the saved URL only.
      const pushUrl = (body?.pushUrl && String(body.pushUrl).trim()) || stored.pushUrl || '';
      if (!pushUrl) return json(res, 400, { ok: false, error: 'kuma_no_push_url' });

      // Rate-limit per-pushUrl (the URL token IS the credential). 5/min via
      // the shared checkProviderRateLimit utility.
      const rl = checkProviderRateLimit('uptime-kuma', pushUrl);
      if (!rl.ok) return json(res, 429, { ok: false, error: 'rate_limited', retry_after_s: rl.retry_after_s });

      // Mirror what server.js startMonitoringHeartbeat reads — same payload shape.
      // signingKey is stored under monitoring.signingKey; missing key → 'unsigned'
      // header (Kuma ignores it, that's fine for the basic push endpoint).
      const signingKey = cfg.monitoring?.signingKey || '';
      const hostname = cfg.hostname || cfg.identity?.hostname || 'dvhub';
      const appVersion = ctx.getAppVersion?.()?.version || process.env.DVHUB_VERSION || 'unknown';

      const result = await kumaPushOnce({
        pushUrl,
        msg: 'DVhub Test — ' + new Date().toISOString(),
        signingKey,
        hostname,
        appVersion,
        status: 'up'
      });
      pushLog('kuma_test_push', { ok: result.ok, error: result.error }, actorContext(req));
      return json(res, result.ok ? 200 : (result.error === 'invalid_url' ? 400 : 502), result);
    }

    // === Phase 20-05: VRM credential endpoints (D-06/D-12) ===
    // Consumes the Phase 18-05 backend single-source cfg.telemetry.historyImport.*.
    // GET emits '***' for vrmToken (D-13 — never the raw value); POST does a
    // dedicated server-side merge into telemetry.historyImport to avoid the
    // POST /api/config foot-gun (which would overwrite the whole config root).
    // '***' = keep-existing; empty string (or missing) = explicit delete-path
    // for the stored vrmToken (T-20-05-05).
    if (url.pathname === '/api/integrations/vrm' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const h = raw.telemetry?.historyImport || {};
      return json(res, 200, {
        ok: true,
        enabled: !!h.enabled,
        vrmPortalId: h.vrmPortalId || '',
        vrmToken: h.vrmToken ? '***' : ''     // D-13 — never raw
      });
    }

    if (url.pathname === '/api/integrations/vrm' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.telemetry = (next.telemetry && typeof next.telemetry === 'object') ? next.telemetry : {};
      next.telemetry.historyImport = (next.telemetry.historyImport && typeof next.telemetry.historyImport === 'object')
        ? next.telemetry.historyImport : {};
      const prev = next.telemetry.historyImport;
      // '***' sentinel: keep existing (T-20-05-05). Empty string (or non-'***'
      // empty): explicit delete via the branch below.
      const token = (body.vrmToken === '***')
        ? (prev.vrmToken || '')
        : clip(body.vrmToken, 512);
      next.telemetry.historyImport.enabled = !!body.enabled;
      // WR-03: only claim the provider slot when actually enabling the import.
      // Setting unconditionally would silently overwrite an operator's choice
      // of a future second history-import provider (e.g. Solcast backfill) on
      // every "Credentials entfernen" click.
      if (body.enabled) {
        next.telemetry.historyImport.provider = 'vrm';
      }
      next.telemetry.historyImport.vrmPortalId = clip(body.vrmPortalId, 64);
      if (token) {
        next.telemetry.historyImport.vrmToken = token;
      } else {
        delete next.telemetry.historyImport.vrmToken;
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('vrm_credentials_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('vrm_credentials_saved', {
        enabled: !!body.enabled,
        portalIdSet: !!body.vrmPortalId,
        tokenSet: !!token
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    // === MID grid-meter config (operator request 2026-06-13) ===
    // Configured on the Integrations page (sibling of /api/integrations/vrm).
    // Writes the Modbus meter connection to cfg.meter (host/port/unitId/address/
    // quantity/fc) + the sign convention cfg.gridPositiveMeans. NOTE: when the
    // transport is Venus-MQTT the meter is read from MQTT and cfg.meter is not
    // polled — this config takes effect for a direct Modbus meter.
    if (url.pathname === '/api/integrations/mid' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      // Meter-source selector (2026-06-13). The grid meter can come from the
      // manufacturer profile (mode='profile', register map from
      // hersteller/<manufacturer>.json — read-only here) OR from an
      // operator-supplied endpoint (mode='modbus'|'mqtt'|'http', persisted in the
      // non-managed cfg.meterSource root). profileMeter mirrors the effective
      // profile meter for the read-only 'profile' view.
      const cfg = getCfg();
      const raw = ctx.getRawCfg?.() || {};
      const m = cfg.meter || {};
      const ms = raw.meterSource || {};
      const msModbus = ms.modbus || {};
      const msMqtt = ms.mqtt || {};
      const msHttp = ms.http || {};
      return json(res, 200, {
        ok: true,
        manufacturer: raw.manufacturer || 'victron',
        manufacturers: listManufacturerProfiles(ctx),
        mode: ['profile', 'modbus', 'mqtt', 'http'].includes(ms.mode) ? ms.mode : 'profile',
        name: ms.label || '',
        gridPositiveMeans: cfg.gridPositiveMeans || 'feed_in',
        // Read-only profile meter (mode='profile').
        profileMeter: {
          host: m.host || '', port: m.port ?? 502, unitId: m.unitId ?? 1,
          address: m.address ?? 0, quantity: m.quantity ?? 3, fc: m.fc ?? 3
        },
        profileManaged: !!m.host,
        meterOk: !!ctx.state?.meter?.ok,
        // Operator-supplied meter endpoints.
        modbus: {
          host: msModbus.host || '', port: msModbus.port ?? 502, unitId: msModbus.unitId ?? 1,
          address: msModbus.address ?? 0, quantity: msModbus.quantity ?? 3, fc: msModbus.fc ?? 3
        },
        mqtt: {
          topicL1: msMqtt.topicL1 || '', topicL2: msMqtt.topicL2 || '',
          topicL3: msMqtt.topicL3 || '', topicTotal: msMqtt.topicTotal || ''
        },
        http: { url: msHttp.url || '', jsonPath: msHttp.jsonPath || '' }
      });
    }

    // DV-EOS fork optimizer status — live reachability ping via the inspector
    // adapter (ctx.eosAdapter.isAvailable hits EOS /v1/health, 5s timeout). Read
    // model only; the EOS engine config lives in EOSdash. (Operator request
    // 2026-06-13: a dedicated card for her DV-EOS fork, not the stock EOS.)
    // ── Eingang HA/Loxone: Status + Push-Schlüssel ─────────────────────────
    // Datenfluss-Übersicht (services/dataflow.js): was DVhub empfängt, wie es die
    // Werte versteht und was über welchen Kanal hinausgeht — zum Prüfen für
    // Loxone-, Home-Assistant- und andere HTTP-/MQTT-Anbindungen.
    if (url.pathname === '/api/integrations/dataflow' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const cfg = getCfg();
      const lox = loxoneLines(await integrationState());
      const firstControl = lox.findIndex((l) => l.startsWith('dvhub_control_'));
      const hub = ctx.mqttHub?.getStatus?.() || null;
      const prefix = cfg.mqtt?.topicPrefix || 'dvhub';
      const channels = [
        {
          kind: 'loxone_http', label: 'Loxone (Virtueller HTTP Eingang)', url: '/api/integration/loxone', method: 'GET',
          lines: lox.length,
          bytes: Buffer.byteLength(lox.join('\n')),
          controlByteOffset: firstControl < 0 ? null : Buffer.byteLength(lox.slice(0, firstControl).join('\n')) + (firstControl > 0 ? 1 : 0),
        },
        { kind: 'home_assistant', label: 'Home Assistant (REST, JSON)', url: '/api/integration/home-assistant', method: 'GET' },
        {
          kind: 'mqtt', label: 'MQTT', enabled: hub?.enabled === true, connected: hub?.connected === true,
          topics: hub?.enabled ? [`${prefix}/control/grid_setpoint_w`, `${prefix}/control/charge_current_a`, `${prefix}/control/min_soc_pct`, `${prefix}/control/max_discharge_w`, `${prefix}/control/source`] : [],
        },
        {
          kind: 'dv_modbus', label: `Direktvermarkter (Modbus, ${cfg.dvInterface?.profile || 'plexlog'})`,
          port: cfg.modbusListenPort ?? null, lastQuery: state.keepalive?.modbusLastQuery || null,
          // Port offen? Bei Fehler steht Ursache + Hinweis hier (modbus-server.js).
          listen: state.modbusListen || null,
          // Ersatzweg: Umleitung am Tunnel (vpn-manager.js setModbusRedirect).
          redirect: ctx.vpnManager?.getStatus?.()?.modbusRedirect || null,
        },
      ];
      // „Raus — Sollwerte“ zeigt, was wirklich hinausgeht: dieselbe Abholsenke wie Loxone/MQTT (R-T3).
      const out = pickup.handOut();
      const dv = pickup.dvSignal(out, () => (typeof ctx.controlValue === 'function' ? ctx.controlValue() : null));
      return json(res, 200, buildDataflow({
        cfg, state, transport: ctx.transport,
        controlSnapshot: out.control,
        gridLimit: out.gridLimit,
        channels,
        dvControlValue: dv.dvControlValue,
        dvSignalSuspended: dv.suspended ?? null,
        now: Date.now(),
      }));
    }
    if (url.pathname === '/api/input/status' && req.method === 'GET') {
      const t = ctx.transport;
      const active = t?.type === 'mqtt' && t?.schema === 'dvhub';
      return json(res, 200, {
        ok: true,
        active,
        prefix: active ? (getCfg().victron?.mqtt?.topicPrefix || 'dvhub') : null,
        broker: active ? ({ own: 'eigene Broker-URL', hub: 'Broker der DVhub-MQTT-Integration', 'push-only': 'kein Broker — nur HTTP-Push (für MQTT: MQTT-Integration einschalten oder Broker-URL eintragen)' }[t.brokerMode] || t.brokerMode) : null,
        staleMaxAgeMs: active ? t.staleMaxAgeMs : null,
        inputs: active ? t.inputStatus() : null,
        pushKeySet: !!ctx.inputPush?.hasKey(),
        pushHeader: INPUT_PUSH_HEADER,
        pushFields: Object.fromEntries(Object.entries(INPUT_PUSH_FIELDS).map(([k, v]) => [k, v.label])),
        uiToken: uiNonce.issue(),
      });
    }
    if (url.pathname === '/api/input/push-key' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!(installerHasValidBearer(req) || uiNonce.check(body?.uiToken))) return json(res, 403, { ok: false, error: 'ui_token_required' });
      if (!ctx.inputPush) return json(res, 503, { ok: false, error: 'input_push_unavailable' });
      const key = ctx.inputPush.regenerate();
      pushLog('input_push_key_regenerated', {}, actorContext(req));
      // Einmalig im Klartext — danach nur noch „gesetzt“ im Status.
      return json(res, 200, { ok: true, key, header: INPUT_PUSH_HEADER });
    }

    // ── Datenspende (COMSYS, RWTH Aachen) ─────────────────────────────────
    // Einrichtung/Einwilligung, Status, Schalter. Rechte-erweiternde Aufrufe
    // (verknüpfen, einschalten, trennen) brauchen den UI-Nonce aus GET /status
    // oder einen Bearer — bei lanTrust 'open' könnte sonst eine fremde Webseite
    // im Browser des Kunden (JSON als text/plain) die Spende einschalten.
    // Ausschalten geht immer ohne Nonce.
    // ── Handy-App (Kopplung per QR-Code, 2026-10-22) ──────────────────────
    // Status lesbar wie die anderen Kacheln. Alles, was einen Zugang schafft
    // oder erweitert (einschalten, Relay ändern, koppeln, freigeben, Rechte
    // erhöhen), braucht den UI-Nonce aus GET /status oder einen Bearer — bei
    // lanTrust 'open' könnte sonst eine fremde Webseite im Browser des Kunden
    // ein Handy koppeln. Ausschalten, abbrechen und entkoppeln gehen immer.
    if (url.pathname.startsWith('/api/mobile-link/')) {
      const ml = ctx.mobileLink;
      if (!ml) return json(res, 503, { ok: false, error: 'mobile_link_unavailable' });
      const nonceOk = (body) => installerHasValidBearer(req) || uiNonce.check(body?.uiToken);
      const fail = (e, fallback = 400) => {
        const code = String(e?.message || 'internal_error').split(':')[0];
        const status = {
          mobile_link_disabled: 409, too_many_devices: 409, no_pairing_to_approve: 409,
          device_not_found: 404, approve_token_invalid: 403, mobile_link_store_unreadable: 409,
        }[code] || fallback;
        return json(res, status, { ok: false, error: code });
      };
      if (url.pathname === '/api/mobile-link/status' && req.method === 'GET') {
        return json(res, 200, { ok: true, ...ml.status(), uiToken: uiNonce.issue() });
      }
      if (req.method !== 'POST') return json(res, 405, { ok: false, error: 'method_not_allowed' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (url.pathname === '/api/mobile-link/settings') {
        const patch = {};
        if (body.enabled !== undefined) {
          if (typeof body.enabled !== 'boolean') return json(res, 400, { ok: false, error: 'enabled_must_be_boolean' });
          patch.enabled = body.enabled;
        }
        if (body.useRelay !== undefined) {
          if (typeof body.useRelay !== 'boolean') return json(res, 400, { ok: false, error: 'useRelay_must_be_boolean' });
          patch.useRelay = body.useRelay;
        }
        if (body.relayUrl !== undefined) {
          const raw = String(body.relayUrl ?? '').trim();
          const norm = raw ? normalizeRelayUrl(raw) : DEFAULT_MOBILE_RELAY_URL;
          if (!norm) return json(res, 400, { ok: false, error: 'relay_url_invalid' });
          patch.relayUrl = norm;
        }
        if (body.name !== undefined) {
          const name = String(body.name ?? '').trim().slice(0, 40);
          patch.name = name || 'DVhub';
        }
        const onlyNarrowing = Object.keys(patch).length > 0
          && Object.keys(patch).every((k) => (k === 'enabled' && patch.enabled === false) || (k === 'useRelay' && patch.useRelay === false));
        if (!onlyNarrowing && !nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
        next.mobileLink = { ...(next.mobileLink || {}), ...patch };
        ctx.saveAndApplyConfig(next);
        pushLog('mobile_link_setting_changed', patch, actorContext(req));
        ml.reconcile();
        return json(res, 200, { ok: true, ...ml.status() });
      }
      if (url.pathname === '/api/mobile-link/pair/start') {
        if (!nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        try { return json(res, 200, { ok: true, pairing: ml.startPairing({ lanHost: body.lanHost }) }); } catch (e) { return fail(e); }
      }
      if (url.pathname === '/api/mobile-link/pair/approve') {
        if (!nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        try {
          const r = ml.approvePairing({ perms: body.perms, name: body.name, approveToken: body.approveToken });
          return json(res, 200, r);
        } catch (e) { return fail(e); }
      }
      if (url.pathname === '/api/mobile-link/pair/cancel') {
        return json(res, 200, ml.cancelPairing());
      }
      if (url.pathname === '/api/mobile-link/devices/remove') {
        try { return json(res, 200, ml.removeDevice(String(body.id || ''))); } catch (e) { return fail(e); }
      }
      if (url.pathname === '/api/mobile-link/devices/update') {
        if (!nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        try { return json(res, 200, ml.updateDevice(String(body.id || ''), { name: body.name, perms: body.perms })); } catch (e) { return fail(e); }
      }
      return json(res, 404, { ok: false, error: 'not_found' });
    }
    // ── Ortsnetz-Auslastung (ortsnetz-auslastung.de) ─────────────────────
    // Status lesbar wie die anderen Kacheln; Einstellungen + „Jetzt senden“
    // brauchen den UI-Nonce oder einen Bearer (Opt-in schickt Standort raus).
    if (url.pathname.startsWith('/api/ortsnetz/')) {
      const on = ctx.ortsnetz;
      if (!on) return json(res, 503, { ok: false, error: 'ortsnetz_unavailable' });
      const nonceOk = (body) => installerHasValidBearer(req) || uiNonce.check(body?.uiToken);
      if (url.pathname === '/api/ortsnetz/status' && req.method === 'GET') {
        return json(res, 200, { ok: true, ...on.status(), uiToken: uiNonce.issue() });
      }
      if (url.pathname === '/api/ortsnetz/settings' && req.method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        if (!nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        const patch = {};
        if (body.enabled !== undefined) {
          if (typeof body.enabled !== 'boolean') return json(res, 400, { ok: false, error: 'enabled_must_be_boolean' });
          patch.enabled = body.enabled;
        }
        if (body.sendPvForecast !== undefined) {
          if (typeof body.sendPvForecast !== 'boolean') return json(res, 400, { ok: false, error: 'sendPvForecast_must_be_boolean' });
          patch.sendPvForecast = body.sendPvForecast;
        }
        for (const [k, lim] of [['latitude', 90], ['longitude', 180]]) {
          if (body[k] === undefined) continue;
          if (body[k] === null || body[k] === '') { patch[k] = null; continue; }
          const n = Number(String(body[k]).replace(',', '.'));
          if (!Number.isFinite(n) || Math.abs(n) > lim) return json(res, 400, { ok: false, error: `${k}_invalid` });
          patch[k] = Math.round(n * 1e6) / 1e6;
        }
        // Einwilligung (Standort und Messwerte gehen hinaus) gibt der Kunde;
        // über den Support-Tunnel nur ausschalten.
        const onlyNarrowing = Object.keys(patch).length > 0
          && Object.entries(patch).every(([k, v]) => (k === 'enabled' || k === 'sendPvForecast') && v === false);
        if (!onlyNarrowing && denySupportConsent(req, res, 'ortsnetz_settings')) return;
        const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
        next.ortsnetz = { ...(next.ortsnetz || {}), ...patch };
        ctx.saveAndApplyConfig(next);
        pushLog('ortsnetz_setting_changed', patch, actorContext(req));
        if (patch.enabled === true) setTimeout(() => { on.tick().catch(() => {}); }, 1500).unref?.();
        return json(res, 200, { ok: true, ...on.status() });
      }
      if (url.pathname === '/api/ortsnetz/send-now' && req.method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        if (!nonceOk(body)) return json(res, 403, { ok: false, error: 'ui_token_required' });
        const r = await on.tick();
        return json(res, 200, { ok: true, result: r, ...on.status() });
      }
      return json(res, 404, { ok: false, error: 'not_found' });
    }

    // ── evcc-Fahrzeugtreiber (services/vehicle-evcc) ───────────────────────
    // Zugangsdaten beim Hersteller: Geheimnisse gehen nie zurück (maskVehicleSettings).
    if (url.pathname === '/api/vehicle-evcc' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const catalog = loadEvccVehicleCatalog();
      return json(res, 200, {
        ok: true,
        settings: maskVehicleSettings(getCfg().vehicleEvcc || {}, catalog),
        state: ctx.vehicleEvcc?.getState?.() ?? null,
        catalog: { evccVersion: catalog.evccVersion, products: catalog.products, templates: catalog.templates, excluded: catalog.excluded },
      });
    }
    if (url.pathname === '/api/vehicle-evcc/settings' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const catalog = loadEvccVehicleCatalog();
      const raw = ctx.getRawCfg() || {};
      const merged = mergeVehicleSettings(raw.vehicleEvcc || {}, body || {}, catalog);
      if (merged.enabled) {
        const v = validateVehicleSettings(merged, catalog);
        if (!v.ok) return json(res, 400, { ok: false, error: 'invalid', errors: v.errors });
      }
      const next = JSON.parse(JSON.stringify(raw));
      next.vehicleEvcc = merged;
      ctx.saveAndApplyConfig(next);
      pushLog('vehicle_evcc_settings', { enabled: merged.enabled, template: merged.template, intervalMin: merged.intervalMin }, actorContext(req));
      // Gleich abfragen (lädt beim ersten Mal das evcc-Programm), Antwort wartet nicht darauf.
      if (merged.enabled) Promise.resolve().then(() => ctx.vehicleEvcc?.refresh?.('settings')).catch(() => {});
      return json(res, 200, { ok: true, settings: maskVehicleSettings(merged, catalog) });
    }
    if (url.pathname === '/api/vehicle-evcc/refresh' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.vehicleEvcc) return json(res, 503, { ok: false, error: 'vehicle_evcc_unavailable' });
      const result = await ctx.vehicleEvcc.refresh('manual');
      return json(res, 200, { ok: true, result, state: ctx.vehicleEvcc.getState() });
    }

    // ── Bezugspreis vom Stromanbieter (services/tariff-provider) ───────────
    // Zugangsdaten stehen in der Konfiguration (REDACTED_PATHS) und gehen nie zurück.
    if (url.pathname === '/api/tariff-provider' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      return json(res, 200, { ok: true, state: ctx.tariffProvider?.getState?.() ?? null });
    }
    // Auswertung Anbieterpreis ↔ Day-Ahead (Christin 01.11.2026): Mittelwerte,
    // Formel netto ≈ a + b × Börse, mittlere Abweichung; ?days=1…365 (Standard 30).
    if (url.pathname === '/api/tariff-provider/stats' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.tariffProvider?.stats) return json(res, 503, { ok: false, error: 'tariff_provider_unavailable' });
      try {
        return json(res, 200, await ctx.tariffProvider.stats({ days: url.searchParams.get('days') }));
      } catch (error) {
        return json(res, 500, { ok: false, code: 'error', error: error.message });
      }
    }
    if (url.pathname === '/api/tariff-provider/test' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.tariffProvider) return json(res, 503, { ok: false, error: 'tariff_provider_unavailable' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const result = await ctx.tariffProvider.test(body || {});
      pushLog('tariff_provider_test', { provider: result.provider || null, ok: result.ok, code: result.code || null }, actorContext(req));
      return json(res, 200, result);
    }
    if (url.pathname === '/api/tariff-provider/refresh' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.tariffProvider) return json(res, 503, { ok: false, error: 'tariff_provider_unavailable' });
      const result = await ctx.tariffProvider.refresh('manual');
      return json(res, 200, { ...result, state: ctx.tariffProvider.getState() });
    }

    // ── LUOX/Lumenaza (services/tariff-provider/luox-service.js, T-0417) ───
    // Zugangsdaten stehen in der Konfiguration (REDACTED_PATHS) und gehen nie
    // zurück; Antworten enthalten keine Kundendaten (nur Vertragsnummer/Status).
    if (url.pathname === '/api/luox' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      return json(res, 200, { ok: true, state: ctx.luox?.getState?.() ?? null });
    }
    if (url.pathname === '/api/luox/contracts' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.luox) return json(res, 503, { ok: false, error: 'luox_unavailable' });
      const kind = url.searchParams.get('kind');
      try {
        return json(res, 200, await ctx.luox.listContracts({
          kind: kind === 'consumer' || kind === 'producer' ? kind : '',
          fresh: url.searchParams.get('fresh') === '1'
        }));
      } catch (error) {
        // Auswahl bleibt bedienbar: nur „automatisch“, dazu der Grund.
        return json(res, 200, { ok: false, code: error.code || 'error', error: error.message, options: [{ value: '', label: 'automatisch (erster liefernder)' }] });
      }
    }
    if (url.pathname === '/api/luox/test' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.luox) return json(res, 503, { ok: false, error: 'luox_unavailable' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const result = await ctx.luox.test(body || {});
      pushLog('luox_test', { ok: result.ok, code: result.code || null }, actorContext(req));
      return json(res, 200, result);
    }
    if (url.pathname === '/api/luox/refresh' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.luox) return json(res, 503, { ok: false, error: 'luox_unavailable' });
      const result = await ctx.luox.refresh();
      return json(res, 200, { ...result, state: ctx.luox.getState() });
    }
    if (url.pathname === '/api/luox/settlement' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.luox) return json(res, 503, { ok: false, error: 'luox_unavailable' });
      try {
        return json(res, 200, await ctx.luox.settlementReport({ days: url.searchParams.get('days') }));
      } catch (error) {
        return json(res, 500, { ok: false, code: 'error', error: error.message });
      }
    }

    // ── OCPP-Zentrale (services/wallbox/ocpp-server.js) — Zustand lesen ───
    if (url.pathname === '/api/ocpp/status' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.ocppServer) return json(res, 503, { ok: false, error: 'ocpp_unavailable' });
      return json(res, 200, { ok: true, ...ctx.ocppServer.status() });
    }

    // ── Feste Einspeisegrenze (services/feed-in-cap) — nur lesen ──────────
    if (url.pathname === '/api/feed-in-cap/status' && req.method === 'GET') {
      if (!ctx.feedInCap) return json(res, 503, { ok: false, error: 'feed_in_cap_unavailable' });
      return json(res, 200, { ok: true, ...ctx.feedInCap.status() });
    }

    // ── Geräte am Victron GX (services/victron-gx/devices.js) ────────────
    // Lesen wie die anderen Kacheln; „Neu suchen“ braucht UI-Nonce oder Bearer.
    if (url.pathname === '/api/victron/devices' && req.method === 'GET') {
      if (!ctx.victronGx) return json(res, 503, { ok: false, error: 'victron_gx_unavailable' });
      return json(res, 200, { ok: true, ...ctx.victronGx.status(), uiToken: uiNonce.issue() });
    }
    if (url.pathname === '/api/victron/devices/scan' && req.method === 'POST') {
      if (!ctx.victronGx) return json(res, 503, { ok: false, error: 'victron_gx_unavailable' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!(installerHasValidBearer(req) || uiNonce.check(body?.uiToken))) return json(res, 403, { ok: false, error: 'ui_token_required' });
      const result = await ctx.victronGx.scan();
      await ctx.victronGx.refresh();
      return json(res, 200, { ok: true, result, ...ctx.victronGx.status() });
    }

    if (url.pathname.startsWith('/api/datenspende/')) {
      const ds = ctx.datenspende;
      if (!ds) return json(res, 503, { ok: false, error: 'datenspende_unavailable' });
      const nonceOk = (body) => installerHasValidBearer(req) || uiNonce.check(body?.uiToken);
      const nonceFail = () => json(res, 403, { ok: false, error: 'ui_token_required' });
      if (url.pathname === '/api/datenspende/status' && req.method === 'GET') {
        return json(res, 200, { ok: true, ...ds.status(), uiToken: uiNonce.issue() });
      }
      if (url.pathname === '/api/datenspende/link' && req.method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        // Einwilligung gibt der Kunde, nicht der Support (Gesamtprüfung 1.0.9).
        if (denySupportConsent(req, res, 'datenspende_link')) return;
        if (!nonceOk(body)) return nonceFail();
        try {
          if (body.mode === 'apikey') {
            await ds.linkApiKey({ apiKey: body.apiKey, consent: body.consent === true });
          } else {
            await ds.link({
              mode: body.mode === 'signin' ? 'signin' : 'signup',
              username: body.username, password: body.password, email: body.email, secret: body.secret,
              consent: body.consent === true, household: body.household || {},
            });
          }
          // Verknüpft + eingewilligt → Spende einschalten.
          const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
          next.datenspende = { ...(next.datenspende || {}), enabled: true };
          ctx.saveAndApplyConfig(next);
          pushLog('datenspende_setting_changed', { enabled: true, via: 'link' }, actorContext(req));
          return json(res, 200, { ok: true, ...ds.status() });
        } catch (e) {
          const code = e?.code || 'datenspende_error';
          const status = e?.name === 'DatenspendeConnError' || e?.name === 'DatenspendeServerError' ? 502
            : e?.name === 'DatenspendeAuthError' ? (code === 'consent_required' ? 400 : 401) : 400;
          // GH #31: Schritt, HTTP-Status, Server-Meldung und Verbindungsgrund in
          // Log und Antwort — Passwort, Anmelde-Schlüssel und API-Key nie.
          const hide = [body.password, body.secret, body.apiKey];
          const step = typeof e?.step === 'string' ? e.step : null;
          const stepLabel = step ? (DATENSPENDE_SETUP_STEP_LABELS[step] || step) : null;
          const detail = redactDatenspendeSecrets(String(e?.message || e), hide).slice(0, 300);
          const logEntry = { error: code, step, kind: e?.name || null, detail };
          if (Number(e?.status) > 0) logEntry.status = Number(e.status);
          if (typeof e?.serverMessage === 'string') logEntry.serverMessage = redactDatenspendeSecrets(e.serverMessage, hide).slice(0, 300);
          if (e?.reason) logEntry.reason = String(e.reason).slice(0, 80);
          if (Array.isArray(e?.responseKeys)) logEntry.responseKeys = e.responseKeys.slice(0, 20);
          pushLog('datenspende_link_failed', logEntry, actorContext(req));
          return json(res, status, { ok: false, error: code, step, stepLabel, detail });
        }
      }
      if (url.pathname === '/api/datenspende/settings' && req.method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        const patch = {};
        if (body.enabled !== undefined) {
          if (typeof body.enabled !== 'boolean') return json(res, 400, { ok: false, error: 'enabled_must_be_boolean' });
          patch.enabled = body.enabled;
        }
        if (body.intervalSec !== undefined) {
          const iv = Number(body.intervalSec);
          if (!Number.isInteger(iv) || iv < 5 || iv > 300) return json(res, 400, { ok: false, error: 'intervalSec_5_bis_300' });
          patch.intervalSec = iv;
        }
        if (body.clientType !== undefined) {
          // GH #31: nur Typen, die das Datenportal kennt („dvhub“ lehnt der Server ab).
          if (typeof body.clientType !== 'string' || !DATENSPENDE_CLIENT_TYPES.includes(body.clientType)) {
            return json(res, 400, { ok: false, error: 'clientType_ungueltig' });
          }
          patch.clientType = body.clientType;
        }
        if (body.sources !== undefined) {
          if (!body.sources || typeof body.sources !== 'object') return json(res, 400, { ok: false, error: 'sources_ungueltig' });
          patch.sources = {};
          for (const [k, v] of Object.entries(body.sources)) {
            if (!DATENSPENDE_SOURCE_GROUPS.includes(k) || typeof v !== 'boolean') {
              return json(res, 400, { ok: false, error: `source_ungueltig:${k}` });
            }
            patch.sources[k] = v;
          }
        }
        if (!Object.keys(patch).length) return json(res, 400, { ok: false, error: 'nichts_zu_aendern' });
        // Nur reines Ausschalten ist privilegien-reduzierend und geht ohne Nonce.
        const onlyDisable = Object.keys(patch).length === 1 && patch.enabled === false;
        if (!onlyDisable && denySupportConsent(req, res, 'datenspende_settings')) return;
        if (!onlyDisable && !nonceOk(body)) return nonceFail();
        // Ausschalten verwirft auch eine gerade laufende Einrichtung.
        if (patch.enabled === false) ds.cancelPendingLink?.();
        if (patch.enabled === true && !ds.status().linked) return json(res, 409, { ok: false, error: 'nicht_verknuepft' });
        try {
          const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
          const cur = next.datenspende || {};
          next.datenspende = { ...cur, ...patch, ...(patch.sources ? { sources: { ...(cur.sources || {}), ...patch.sources } } : {}) };
          ctx.saveAndApplyConfig(next);
          pushLog('datenspende_setting_changed', patch, actorContext(req));
          return json(res, 200, { ok: true, ...ds.status() });
        } catch (e) {
          return json(res, 500, { ok: false, error: 'config_save_failed', detail: String(e.message || e).slice(0, 160) });
        }
      }
      if (url.pathname === '/api/datenspende/backfill' && req.method === 'POST') {
        // Bestandsdaten nachsenden. Starten erweitert, was gespendet wird → Nonce;
        // Stoppen geht immer.
        const body = await readJsonBody(req, res);
        if (body === null) return;
        if (body.action === 'stop') {
          pushLog('datenspende_backfill_stopped', {}, actorContext(req));
          return json(res, 200, { ok: true, ...ds.stopBackfill() });
        }
        if (body.action !== 'start') return json(res, 400, { ok: false, error: 'action_start_oder_stop' });
        if (denySupportConsent(req, res, 'datenspende_backfill')) return;
        if (!nonceOk(body)) return nonceFail();
        try {
          return json(res, 200, { ok: true, ...ds.startBackfill() });
        } catch (e) {
          return json(res, 409, { ok: false, error: e?.code || 'backfill_failed', detail: String(e?.message || e).slice(0, 200) });
        }
      }
      if (url.pathname === '/api/datenspende/unlink' && req.method === 'POST') {
        const body = await readJsonBody(req, res);
        if (body === null) return;
        if (!nonceOk(body)) return nonceFail();
        const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
        next.datenspende = { ...(next.datenspende || {}), enabled: false };
        try { ctx.saveAndApplyConfig(next); } catch { /* Trennen geht trotzdem */ }
        pushLog('datenspende_setting_changed', { enabled: false, via: 'unlink' }, actorContext(req));
        return json(res, 200, { ok: true, ...ds.unlink() });
      }
      return json(res, 404, { ok: false, error: 'not_found' });
    }

    if (url.pathname === '/api/integrations/dveos' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const opt = getCfg().optimizer || {};
      const primarySource = opt.primarySource || 'internal';
      const enabled = resolveEosProxy(getCfg()).enabled;
      let reachable = false;
      if (enabled && ctx.eosMonitor) reachable = ctx.eosMonitor.isUp();
      else if (enabled) {
        try { reachable = !!(await ctx.eosAdapter?.isAvailable?.()); }
        catch { reachable = false; }
      }
      return json(res, 200, {
        ok: true,
        enabled,
        primarySource,
        active: enabled && (primarySource === 'eos' || primarySource === 'best'),
        url: (opt.eosProxy && opt.eosProxy.url) || '',
        mode: resolveEosProxy(getCfg()).mode,
        remote: eosRemoteSummary(),
        reachable,
        monitor: ctx.eosMonitor?.status?.() ?? null,
        eosdashUrl: '/eosdash/'
      });
    }

    // Speicherplatz (storage-guard.js): frei/belegt, Stufe, letzte Maßnahmen.
    if (url.pathname === '/api/storage/status' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      // compression: Prüfung der Wache (auch vor dem ersten Lauf); timescaleTuning: Ergebnis beim Start.
      // Im getrennten Betrieb läuft die Wache im Runtime-Prozess → Stand aus dem Schnappschuss.
      const rs = ctx.storageGuard ? null : (state.storageRuntime || null);
      return json(res, 200, {
        ok: true,
        ...((ctx.storageGuard ? ctx.storageGuard.status?.() : rs?.status) || { level: 'unbekannt' }),
        compression: (ctx.storageGuard ? ctx.storageGuard.compressionStatus?.() : rs?.compression) ?? null,
        timescaleTuning: state.timescaleTuning ?? rs?.timescaleTuning ?? null,
        // Für die Karte „Speicher“: Docker-Hinweis (S9 a) und „Vollständig“-Hinweis (S5 a).
        container: process.env.DVHUB_RUNTIME === 'container',
        logMode: getCfg()?.telemetry?.logRetention?.mode === 'full' ? 'full' : 'standard',
      });
    }

    // Speicherprofil per Klick (Einstellungen → Speicher, S2 a): 'auto' = nach
    // Plattengröße, sonst fest gross/mittel/klein/winzig. Läuft im Runtime-Prozess.
    if (url.pathname === '/api/storage/profile' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const choice = String(body?.choice || '');
      if (!['auto', 'gross', 'mittel', 'klein', 'winzig'].includes(choice)) {
        return json(res, 400, { ok: false, error: 'choice must be auto, gross, mittel, klein or winzig' });
      }
      if (typeof ctx.chooseStorageProfile !== 'function') return json(res, 503, { ok: false, error: 'storage guard not available' });
      const r = await ctx.chooseStorageProfile(choice);
      pushLog('storage_profile_request', { choice, ok: !!r.ok, error: r.error || null }, actorContext(req));
      if (r.error === 'runtime_worker_unavailable' || r.error === 'storage_guard_unavailable') return json(res, 503, r);
      return json(res, r.ok ? 200 : 409, r);
    }

    // Zentraler EOS-Zustand (eos-monitor.js): up/busy/down, PID, Version,
    // letzter Plan — Momentaufnahme ohne eigenen EOS-Aufruf.
    // Autonom kalibrierte Wechselrichter-Kurve (services/inverter-efficiency).
    if (url.pathname === '/api/inverter-efficiency/curve' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const curve = ctx.inverterCurve?.get?.() || null;
      return json(res, 200, {
        ok: true,
        auto: getCfg().optimizer?.inverterEfficiencyAuto !== false,
        applied: !!(curve && curve.status === 'ok' && getCfg().optimizer?.inverterEfficiencyAuto !== false),
        curve,
      });
    }

    // --- § 14a EnWG (services/paragraph14a) ----------------------------------
    if (url.pathname === '/api/p14a/status' && req.method === 'GET') {
      if (!ctx.p14a) return json(res, 503, { ok: false, error: 'p14a not available' });
      ctx.p14a.update();
      return json(res, 200, { ok: true, ...ctx.p14a.summary() });
    }
    if (url.pathname === '/api/p14a/devices' && req.method === 'PUT') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!Array.isArray(body?.devices)) return json(res, 400, { ok: false, error: 'devices_must_be_array' });
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.paragraph14a = (next.paragraph14a && typeof next.paragraph14a === 'object') ? next.paragraph14a : {};
      next.paragraph14a.devices = body.devices;
      try { ctx.saveAndApplyConfig(next); } catch (e) {
        return json(res, 500, { ok: false, error: e?.message || 'save_failed' });
      }
      pushLog('paragraph14a_devices_saved', { count: body.devices.length }, actorContext(req));
      ctx.p14a?.update();
      return json(res, 200, { ok: true, ...(ctx.p14a?.summary() || {}) });
    }

    // --- EEBUS (§14a-Steuerbox, EEBUS-Geräte) — services/eebus ---------------
    if (url.pathname === '/api/eebus/status' && req.method === 'GET') {
      if (!ctx.eebus) return json(res, 503, { ok: false, error: 'eebus not available' });
      return json(res, 200, { ok: true, ...ctx.eebus.status() });
    }
    if (url.pathname === '/api/eebus/pairing' && req.method === 'POST') {
      if (!ctx.eebus) return json(res, 503, { ok: false, error: 'eebus not available' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const r = await ctx.eebus.setPairing(body?.on === true);
      return json(res, r?.ok ? 200 : 409, { ok: r?.ok === true, error: r?.error || null, pairing: ctx.eebus.status().pairing });
    }
    if (url.pathname === '/api/eebus/trust' && (req.method === 'POST' || req.method === 'DELETE')) {
      const body = req.method === 'POST' ? await readJsonBody(req, res) : null;
      if (req.method === 'POST' && body === null) return;
      const ski = String((req.method === 'POST' ? body?.ski : url.searchParams.get('ski')) || '')
        .toLowerCase().replace(/[\s:]/g, '');
      if (!/^[0-9a-f]{40}$/.test(ski)) return json(res, 400, { ok: false, error: 'invalid_ski' });
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.eebus = (next.eebus && typeof next.eebus === 'object') ? next.eebus : {};
      const list = Array.isArray(next.eebus.trusted) ? next.eebus.trusted.filter((t) => String(t?.ski || '').toLowerCase() !== ski) : [];
      if (req.method === 'POST') {
        const role = body?.role === 'grid' ? 'grid' : 'device';
        if (role === 'grid' && list.some((t) => t?.role === 'grid')) {
          return json(res, 409, { ok: false, error: 'grid_peer_exists' });
        }
        list.push({ ski, name: String(body?.name || '').slice(0, 80), role, addedAt: new Date().toISOString() });
      }
      next.eebus.trusted = list;
      try { ctx.saveAndApplyConfig(next); } catch (e) {
        return json(res, 500, { ok: false, error: e?.message || 'save_failed' });
      }
      pushLog(req.method === 'POST' ? 'eebus_trusted' : 'eebus_untrusted', { ski, role: body?.role || null }, actorContext(req));
      await ctx.eebus?.reload?.();
      return json(res, 200, { ok: true, trusted: list });
    }
    if (url.pathname === '/api/eebus/device-limit' && req.method === 'POST') {
      if (!ctx.eebus) return json(res, 503, { ok: false, error: 'eebus not available' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const ski = String(body?.ski || '').toLowerCase();
      const w = body?.w === null || body?.w === undefined ? null : Number(body.w);
      if (w !== null && (!Number.isFinite(w) || w < 0)) return json(res, 400, { ok: false, error: 'invalid_w' });
      const r = await ctx.eebus.setDeviceLimit(ski, w, Number(body?.durationS) || 0);
      pushLog('eebus_device_limit_manual', { ski, w }, actorContext(req));
      return json(res, r?.ok ? 200 : 409, { ok: r?.ok === true, error: r?.error || null });
    }

    if (url.pathname === '/api/eos/status' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const restart = ctx.eosRestarter?.status?.() || null;
      // DVhub-EOS-Bauidentität: der rohe `version`-String von EOS ist nur Upstreams
      // Paketnummer (z. B. 0.3.0.dev…) und hinkt den Tags hinterher. `dvhubEos` zeigt,
      // was tatsächlich läuft (unser Build-Tag + Rust-Kern), für eine klare Anzeige.
      const dvhubEos = ctx.eosBuildInfo || null;
      if (!ctx.eosMonitor) return json(res, 200, { ok: true, status: 'disabled', enabled: false, restart, dvhubEos });
      return json(res, 200, { ok: true, ...ctx.eosMonitor.status(), restart, dvhubEos });
    }

    // EOS neu starten (Knopf in der Oberfläche). Antwortet sofort; der Neustart
    // läuft im Hintergrund, der EOS-Monitor meldet den neuen Prozess.
    if (url.pathname === '/api/eos/restart' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.eosRestarter) return json(res, 503, { ok: false, error: 'eos_restart_unavailable' });
      const st = ctx.eosRestarter.status();
      if (!st.canRestart) return json(res, 409, { ok: false, error: st.reason, restart: st });
      if (st.restarting) return json(res, 202, { ok: true, accepted: true, alreadyRunning: true, restart: st });
      const pending = ctx.eosRestarter.restart({ via: 'ui', actor: actorContext(req) });
      // Sofort abgewiesene oder gescheiterte Aufrufe (zu kurz hintereinander,
      // sudo verweigert) direkt melden statt „angestoßen“.
      const early = await Promise.race([pending, new Promise((r) => setTimeout(() => r(null), 50))]);
      if (early && early.ok === false) {
        const code = early.error === 'too_soon' ? 429 : 502;
        return json(res, code, { ok: false, error: early.error, detail: early.detail || null, restart: ctx.eosRestarter.status() });
      }
      return json(res, 202, { ok: true, accepted: true, restart: ctx.eosRestarter.status() });
    }

    // Editable EOS endpoint (2026-07-17): the drawer may point DVhub at ANY
    // EOS instance (fork or vanilla) instead of the locally provisioned one.
    // Same SSRF rule as the /api/config save-guard (B2): http only to
    // RFC1918/loopback, https to any host — the adapter fetches this URL
    // server-side and relays responses.
    if (url.pathname === '/api/integrations/dveos' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object' || typeof body.url !== 'string') {
        return json(res, 400, { ok: false, error: 'url required' });
      }
      const candidate = body.url.trim().replace(/\/+$/, '').slice(0, 512);
      let eu;
      try { eu = new URL(candidate); } catch { /* eu stays undefined → reject below */ }
      const eosUrlOk = eu && (
        eu.protocol === 'https:'
        || (eu.protocol === 'http:' && (isRfc1918OrLoopback(eu.hostname) || eu.hostname === 'localhost'))
      );
      if (!eosUrlOk) {
        return json(res, 400, { ok: false, error: 'invalid_eos_proxy_url' });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      if (!next.optimizer || typeof next.optimizer !== 'object') next.optimizer = {};
      if (!next.optimizer.eosProxy || typeof next.optimizer.eosProxy !== 'object') next.optimizer.eosProxy = {};
      next.optimizer.eosProxy.url = candidate;
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('dveos_url_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('dveos_url_saved', { url: candidate }, actorContext(req));
      return json(res, 200, { ok: true, url: candidate });
    }

    if (url.pathname === '/api/integrations/mid' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const num = (v, d) => (Number.isFinite(Number(v)) ? Number(v) : d);
      const str = (v, max) => String(v == null ? '' : v).trim().slice(0, max);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));

      // Manufacturer profile selection. Validate against the actual hersteller/
      // folder so an unknown value can never brick the profile load on reload.
      if (typeof body.manufacturer === 'string' && body.manufacturer.trim()) {
        const wanted = body.manufacturer.trim().toLowerCase().replace(/[^a-z0-9_-]/g, '');
        const known = listManufacturerProfiles(ctx).map((x) => x.value);
        if (wanted && (known.includes(wanted) || wanted === 'victron')) next.manufacturer = wanted;
      }

      // Meter-source selector — persisted under the non-managed meterSource root.
      const mode = ['profile', 'modbus', 'mqtt', 'http'].includes(body.mode) ? body.mode : 'profile';
      const ms = (next.meterSource && typeof next.meterSource === 'object') ? next.meterSource : {};
      ms.mode = mode;
      if (typeof body.name === 'string') ms.label = str(body.name, 64);
      const inModbus = (body.modbus && typeof body.modbus === 'object') ? body.modbus : {};
      ms.modbus = {
        host: str(inModbus.host, 128),
        port: Math.min(65535, Math.max(1, num(inModbus.port, 502))),
        unitId: Math.min(255, Math.max(0, num(inModbus.unitId, 1))),
        address: Math.max(0, num(inModbus.address, 0)),
        quantity: Math.min(125, Math.max(1, num(inModbus.quantity, 3))),
        fc: (num(inModbus.fc, 3) === 4) ? 4 : 3,
        timeoutMs: Math.min(10000, Math.max(100, num(inModbus.timeoutMs, 1200)))
      };
      const inMqtt = (body.mqtt && typeof body.mqtt === 'object') ? body.mqtt : {};
      ms.mqtt = {
        topicL1: str(inMqtt.topicL1, 256), topicL2: str(inMqtt.topicL2, 256),
        topicL3: str(inMqtt.topicL3, 256), topicTotal: str(inMqtt.topicTotal, 256)
      };
      const inHttp = (body.http && typeof body.http === 'object') ? body.http : {};
      ms.http = { url: str(inHttp.url, 512), jsonPath: str(inHttp.jsonPath, 128) };
      next.meterSource = ms;

      if (body.gridPositiveMeans === 'grid_import' || body.gridPositiveMeans === 'feed_in') {
        next.gridPositiveMeans = body.gridPositiveMeans;
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('mid_config_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('mid_config_saved', { mode, manufacturer: next.manufacturer, gridPositiveMeans: next.gridPositiveMeans }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    // === Victron Wechselrichter / Anlage config (operator request 2026-06-13) ===
    // Surfaces the Einstellungen→Anlage block on the Victron card. Editable per
    // appliance: manufacturer (validated vs the hersteller/ folder), victron.host
    // (Anlagenadresse), pvCoupling. Transport/port/unitId/mqtt + the register map
    // are MANUFACTURER_MANAGED (come from hersteller/<manufacturer>.json) → shown
    // read-only. The full inverter-register editor stays future work.
    if (url.pathname === '/api/integrations/victron' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const cfg = getCfg();
      const raw = ctx.getRawCfg?.() || {};
      const v = cfg.victron || {};
      const snap = ctx.healthTracker?.snapshot?.()?.victron || {};
      let heartbeatSec = null;
      if (snap.lastSampleAt) {
        const ageMs = Date.now() - new Date(snap.lastSampleAt).getTime();
        if (Number.isFinite(ageMs) && ageMs >= 0) heartbeatSec = Math.round(ageMs / 1000);
      }
      const regSummary = (obj) => Object.keys(obj || {})
        .filter((k) => k !== 'enabled' && k !== 'negativePriceProtection' && obj[k] && typeof obj[k] === 'object')
        .map((k) => ({ name: k, address: obj[k].address != null ? obj[k].address : null }));
      const meter = cfg.meter || {};
      return json(res, 200, {
        ok: true,
        manufacturer: raw.manufacturer || 'victron',
        manufacturers: listManufacturerProfiles(ctx),
        host: v.host || '',
        pvCoupling: cfg.pvCoupling || 'ac_dc',
        transport: v.transport || 'modbus',
        port: v.port ?? 502,
        unitId: v.unitId ?? 100,
        mqttBroker: v.mqtt?.broker || '',
        mqttPortalId: v.mqtt?.portalId || '',
        modelId: v.modelId || null,
        firmware: snap.firmware || null,
        meterOk: !!ctx.state?.meter?.ok,
        heartbeatSec,
        registers: {
          meter: { fc: meter.fc ?? null, address: meter.address ?? null, quantity: meter.quantity ?? null },
          read: regSummary(cfg.points),
          write: regSummary(cfg.controlWrite)
        }
      });
    }

    if (url.pathname === '/api/integrations/victron' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      if (typeof body.manufacturer === 'string' && body.manufacturer.trim()) {
        const wanted = body.manufacturer.trim().toLowerCase().replace(/[^a-z0-9_-]/g, '');
        const known = listManufacturerProfiles(ctx).map((x) => x.value);
        if (wanted && (known.includes(wanted) || wanted === 'victron')) next.manufacturer = wanted;
      }
      if (typeof body.host === 'string') {
        next.victron = (next.victron && typeof next.victron === 'object') ? next.victron : {};
        next.victron.host = body.host.trim().slice(0, 128);
      }
      if (body.pvCoupling === 'ac_dc' || body.pvCoupling === 'ac' || body.pvCoupling === 'dc') {
        next.pvCoupling = body.pvCoupling;
      }
      try {
        // Neuer victron.host = neues MQTT-Ziel: gespeicherte GX-Zugangsdaten
        // wandern nicht mit (Gegenprüfung 4fe254c9, P2). Diese Route setzt keine
        // Zugangsdaten — alle unveränderten gelten als mitgetragen.
        const droppedVic = dropSecretsForChangedTargets(next, ctx.getRawCfg() || {}, unchangedSecretPaths(next, ctx.getRawCfg() || {}));
        if (droppedVic.length) pushLog('config_secret_dropped_target_changed', { paths: droppedVic }, actorContext(req));
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('victron_config_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('victron_config_saved', {
        manufacturer: next.manufacturer,
        hostSet: !!(next.victron && next.victron.host),
        pvCoupling: next.pvCoupling
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    // === Home Assistant MQTT-Discovery config (operator request 2026-06-13) ===
    // Brings the (previously dead) HA card alive: enable/disable discovery, set the
    // discovery prefix, and resync WITHOUT a restart (ctx.republishHaDiscovery /
    // ctx.clearHaDiscovery, wired in server.js). DVhub then appears as one "DVhub"
    // device in HA with all its sensors (services/mqtt/ha-discovery.js).
    if (url.pathname === '/api/integrations/homeassistant' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const ha = raw.mqtt?.haDiscovery || {};
      const haMqttCfg = getCfg().mqtt || {};
      return json(res, 200, {
        ok: true,
        enabled: !!ha.enabled,
        prefix: ha.prefix || 'homeassistant',
        topicPrefix: raw.mqtt?.topicPrefix || 'dvhub',
        entityCount: haDiscoveryEntityCount(),
        deviceName: 'DVhub',
        mqttConnected: !!ctx.mqttHub?.connected,
        // The broker DVhub publishes to — HA must use the SAME broker for
        // auto-discovery. 'embedded' = DVhub's built-in broker (no external one).
        broker: haMqttCfg.brokerUrl ? redactUrlCreds(haMqttCfg.brokerUrl) : 'embedded',
        canResync: typeof ctx.republishHaDiscovery === 'function'
      });
    }

    if (url.pathname === '/api/integrations/homeassistant' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.mqtt = (next.mqtt && typeof next.mqtt === 'object') ? next.mqtt : {};
      next.mqtt.haDiscovery = (next.mqtt.haDiscovery && typeof next.mqtt.haDiscovery === 'object') ? next.mqtt.haDiscovery : {};
      const prevPrefix = next.mqtt.haDiscovery.prefix || 'homeassistant';
      const wasEnabled = !!next.mqtt.haDiscovery.enabled;
      if (typeof body.enabled === 'boolean') next.mqtt.haDiscovery.enabled = body.enabled;
      if (typeof body.prefix === 'string' && body.prefix.trim()) {
        next.mqtt.haDiscovery.prefix = (body.prefix.trim().replace(/[^a-zA-Z0-9_\-/]/g, '').slice(0, 64)) || 'homeassistant';
      }
      if (typeof body.topicPrefix === 'string' && body.topicPrefix.trim()) {
        next.mqtt.topicPrefix = (body.topicPrefix.trim().replace(/[^a-zA-Z0-9_\-/]/g, '').slice(0, 64)) || 'dvhub';
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('ha_discovery_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      // Apply to MQTT live: republish on enable (also acts as "Resync"), clear on
      // disable. If the prefix changed while enabled, clear the OLD prefix first
      // so HA drops the entities under the old prefix instead of keeping ghosts.
      let published = 0;
      try {
        const nowEnabled = !!next.mqtt.haDiscovery.enabled;
        const nowPrefix = next.mqtt.haDiscovery.prefix || 'homeassistant';
        if (wasEnabled && (!nowEnabled || nowPrefix !== prevPrefix) && typeof ctx.clearHaDiscovery === 'function') {
          ctx.clearHaDiscovery(prevPrefix);
        }
        if (nowEnabled && typeof ctx.republishHaDiscovery === 'function') {
          published = ctx.republishHaDiscovery() || 0;
        }
      } catch (e) {
        pushLog('ha_discovery_apply_error', { error: e.message });
      }
      pushLog('ha_discovery_saved', { enabled: !!next.mqtt.haDiscovery.enabled, prefix: next.mqtt.haDiscovery.prefix, published }, actorContext(req));
      return json(res, 200, { ok: true, enabled: !!next.mqtt.haDiscovery.enabled, published });
    }

    // === EVCC integration config (operator request #23, 2026-06-13) ===
    // Configured on the Integrations page (sibling of /api/integrations/vrm).
    // cfg.evcc.{url, dashboardLoadpoint}. GET also
    // returns the live loadpoint list + reachability so the page can populate
    // the loadpoint picker. POST does a dedicated server-side merge (never the
    // POST /api/config foot-gun).
    // === E-Auto kompakt (Leitstand-Kachel) ===
    // GET: plant das Auto bei EOS mit, Abfahrt + Ziel, Fahrzeugzustand und der
    // EOS-Plan fuers Auto bis zur Abfahrt. POST: NUR optimizer.eosOptimizeEv und
    // die Abfahrtsfelder — anders als POST /api/integrations/evcc, das bei jedem
    // Speichern auch evcc.url/dashboardLoadpoint neu setzt.
    if (url.pathname === '/api/ev' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const opt = raw.optimizer || {};
      const nowMs = Date.now();
      const resolved = resolveEvDeparture(getCfg(), nowMs);
      const evccStatus = ctx.evccIntegration?.getStatus?.() || {};
      const lps = Array.isArray(evccStatus.loadpoints) ? evccStatus.loadpoints : [];
      const lpId = Number(opt.evEvccLoadpoint) || Number(raw.evcc?.dashboardLoadpoint) || 1;
      const lp = lps.find((l) => Number(l.id) === lpId) || lps[0] || null;
      const reg = ctx.state?.optimizer?.eosEv || null;
      const evSoc = resolveEvSocPct(ctx);
      const plugged = resolveEvPlugged(ctx);
      // Erwarteter Ladestand bei Ankunft (ev-arrival.js): angesteckt der echte,
      // sonst live vom Auto oder geschaetzt — jeweils minus Fahrt (tripSocPct).
      const arrival = resolveEvArrival(ctx, getCfg(), { plugged, nowMs, departure: resolved });
      let plan = null;
      let planError = null;
      if (opt.eosOptimizeEv === true && ctx.inspector?.getEos) {
        try {
          const depMs = Date.parse(resolved.departureAt || '');
          const toMs = Math.min(nowMs + 48 * 3600_000, Math.max(nowMs + 24 * 3600_000, Number.isFinite(depMs) ? depMs + 3600_000 : 0));
          // Zentraler EOS-Monitor: letzter Plan ohne eigenen EOS-Aufruf.
          const eos = ctx.eosMonitor
            ? { output: await ctx.eosMonitor.latestSolution(), reason: ctx.eosMonitor.isUp() ? 'noch kein EOS-Plan' : 'EOS antwortet nicht' }
            : await ctx.inspector.getEos({ from: new Date(nowMs - 15 * 60_000).toISOString(), to: new Date(toMs).toISOString() });
          const out = eos?.output;
          if (out && Array.isArray(out.rows)) {
            plan = {
              generatedAt: out.generatedAt || null,
              ...summarizeEvPlan(out.rows, {
                // EOS' Anteil × wirksame Höchstleistung (einphasig gedeckelt).
                maxChargeW: effectiveEvMaxChargeW(getCfg()),
                slotMinutes: Number(out.slotMinutes) || 15,
                nowMs,
                departureAt: resolved.departureAt,
                targetSocPct: resolved.targetSocPct,
                horizonMs: toMs - nowMs
              })
            };
          } else planError = eos?.reason || 'kein EOS-Plan';
        } catch (e) {
          planError = e.message;
        }
      }
      const bridge = ctx.eosEvccBridge?.getStatus?.() || null;
      return json(res, 200, {
        ok: true,
        optimizeEv: opt.eosOptimizeEv === true,
        onlyWhenPlugged: opt.evPlanOnlyWhenPlugged !== false,
        evccControl: opt.evEvccControl === true,
        capacityWh: Number(opt.evCapacityWh) || 50000,
        maxChargeW: Number(opt.evMaxChargeW) || 5000,
        departure: {
          enabled: opt.evDepartureEnabled === true,
          time: opt.evDepartureTime || '07:00',
          days: Array.isArray(opt.evDepartureDays) ? opt.evDepartureDays : [1, 2, 3, 4, 5],
          once: opt.evDepartureOnce || '',
          // Wochenplan, Zeile = Abfahrtstag (T-0427): je Tag mindestens eine
          // Zeile; alte Config: aus time + days abgeleitet.
          weeklyDepartures: effectiveWeeklyPlan(opt),
          // Derselbe Plan im alten Format (Zeile = Ankunftstag) fuer noch
          // offene aeltere Seiten; deren Speichern wird wieder umgerechnet.
          weeklyPlan: effectiveLegacyWeeklyPlan(opt),
          // Einmaliger Hinweis „Wochenplan umgestellt — bitte prüfen“ (null = keiner).
          weeklyMigration: weeklyMigrationNotice(opt),
          arrivalOnce: opt.evArrivalOnce || '',
          // Einmal-Ziel, Max-Ladestand, Standard-Mindestziel in %, EOS-Ziele.
          ...evPlanStatusFields(opt, ctx.state),
          // Einmal-Ziel fuer die Kachel: aktiv/vorbei, was es ersetzt, was vorher
          // noch kommt (ev-departure.js describeEvOnce). Vorbei = kein Aktiv-Chip,
          // auch in der Minute, bevor die Minuten-Wache es abraeumt.
          onceInfo: describeEvOnce(getCfg(), nowMs),
          commuteKm: Number(opt.evCommuteKm) || 0,
          consumptionKwhPer100km: opt.evConsumptionKwhPer100km ?? 18,
          targetMode: opt.evTargetMode || 'percent',
          targetValue: opt.evTargetValue ?? 80,
          resolved,
          deadlineSupported: ctx.state?.optimizer?.eos?.supported === true,
          // EOS kennt einen fruehesten Ladestart → Vorplanung vor der Ankunft
          // moeglich (ev-registration.js).
          chargeStartSupported: ctx.state?.optimizer?.eos?.evChargeStart === true
        },
        vehicle: {
          title: (ctx.mainWallbox?.isDirect?.() ? ctx.mainWallbox.label() : null) || lp?.vehicleTitle || lp?.title || null,
          // Hauptwallbox (main-wallbox.js): direkt angebundene Box, sonst evcc.
          ...(() => {
            const w = ctx.mainWallbox?.state?.();
            if (w && w.type !== 'evcc') return { connected: w.connected, charging: w.charging, chargePowerW: w.powerW, source: w.type };
            const d = ctx.chargerStatus?.fresh?.();
            if (d) return { connected: d.connected, charging: d.charging, chargePowerW: d.powerW, source: d.type };
            if (lp) {
              return {
                connected: lp.connected === true,
                charging: lp.charging === true,
                chargePowerW: Number.isFinite(Number(lp?.chargePowerW)) ? Math.round(Number(lp.chargePowerW)) : null,
                source: 'evcc',
              };
            }
            // Ohne Wallbox-Anbindung und ohne evcc: „angesteckt“ aus den
            // Fahrzeug-Quellen (MQTT, HTTP-Abruf, Home Assistant; ev-soc.js).
            const viaVehicle = typeof plugged !== 'boolean' ? null
              : (typeof ctx.vehicleMqtt?.getState?.()?.plugged === 'boolean' ? 'mqtt'
                : ['http', 'homeassistant'].find((k) => typeof ctx.vehiclePull?.getState?.(k)?.plugged === 'boolean') || null);
            return { connected: typeof plugged === 'boolean' ? plugged : null, charging: null, chargePowerW: null, source: viaVehicle };
          })(),
          // Dieselbe Quelle wie fuer EOS (ev-soc.js): TeslaMate, sonst evcc bei
          // angestecktem Auto.
          socPct: evSoc?.pct ?? null,
          socSource: evSoc?.source ?? null,
          rangeKm: !ctx.mainWallbox?.isDirect?.() && Number.isFinite(Number(lp?.vehicleRangeKm)) ? Math.round(Number(lp.vehicleRangeKm)) : null,
          registered: reg ? reg.register === true : null,
          registrationReason: reg?.reason || null,
          // 'preplan' (vor der Ankunft, erwarteter Ladestand) | 'plugged' | 'always'
          registrationMode: reg?.mode ?? null,
          chargeStartAt: reg?.chargeStartAt ?? null,
          preplanBlocked: reg?.preplanBlocked ?? null,
          plugged
        },
        arrival: {
          at: arrival.arrivalAt,
          expectedSocPct: arrival.pct,
          source: arrival.source,
          basePct: arrival.basePct,
          baseSource: arrival.baseSource,
          baseAt: arrival.baseAt,
          legs: arrival.legs,
          // abgezogener Verbrauch in % (ganze bzw. halbe Fahrt) und die Fahrt selbst
          deductPct: arrival.deductPct,
          tripPct: arrival.tripPct
        },
        plan,
        planError,
        // Was zuletzt als Ziel an EOS ging (ev-targets.js): Mindestziel
        // (vorausschauend), Max-Ladestand, Wertstufen [[SoC %, € je kWh], …], Grund.
        targets: ctx.state?.optimizer?.evTargets || null,
        // Max erreicht → DVhub beendet das Laden an der Wallbox.
        maxStop: bridge?.maxStop || null,
        // „Sofort laden“ (eos-evcc-bridge): aktiver Override + erlaubte Leistung.
        override: bridge?.override || null,
        overrideLimits: bridge?.overrideLimits || null,
        chargerConfigured: bridge?.chargerConfigured === true,
        chargerBlocked: bridge?.chargerBlocked === true,
        lastCommand: bridge?.lastSent || null,
        lastCommandError: bridge?.lastError || null
      });
    }
    if (url.pathname === '/api/ev' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      // E-Auto-Planung baut auf EOS auf → Pro (2026-10-15).
      if (!requirePro(req, res, 'eos')) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') return json(res, 400, { ok: false, error: 'object required' });
      // Kernlogik in services/control-commands.js (applyEvConfigPatch) — geteilt
      // mit der MQTT-Steuerung (cmd/ev/*).
      const { status, ...payload } = applyEvConfigPatch(ctx, { body, actor: actorContext(req) });
      return json(res, status, payload);
    }
    // Vorschau des Wochenplans beim Bearbeiten (2026-10-29): was DVhub aus dem
    // Entwurf machte — naechste Abfahrt, aus welcher Zeile, Ziel. Gleiche
    // Pruefung und Aufloesung wie beim Speichern (ev-departure.js
    // previewEvDeparture), speichert nichts und braucht deshalb kein Pro.
    // Body { departure: <wie POST /api/ev>, capacityWh? }.
    if (url.pathname === '/api/ev/preview' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') return json(res, 400, { ok: false, error: 'object required' });
      const out = previewEvDeparture(getCfg(), body.departure, { capacityWh: body.capacityWh });
      return json(res, out.ok ? 200 : 400, out);
    }

    // „Sofort laden“: jetzt mit X kW laden, egal was EOS plant — auch wenn EOS
    // nicht laeuft. Body { powerW, untilMs? | durationMin? }; ohne Ende gilt der
    // Override bis zum Abstecken oder bis DELETE. Pro wie die EOS-Steuerung.
    if (url.pathname === '/api/ev/override' && (req.method === 'POST' || req.method === 'DELETE')) {
      if (!checkAuth(req, res)) return;
      if (!ctx.eosEvccBridge?.setOverride) return json(res, 503, { ok: false, error: 'eos-evcc bridge not initialised' });
      // Beenden geht immer, auch ohne Pro — sonst liesse sich ein Override nach
      // Ablauf der Lizenz nicht mehr stoppen.
      if (req.method === 'DELETE') {
        const out = await ctx.eosEvccBridge.clearOverride();
        pushLog('ev_override_clear', { ok: out.ok === true, error: out.error || null }, actorContext(req));
        return json(res, 200, out);
      }
      if (!requirePro(req, res, 'eos')) return;
      let body;
      try { body = await parseBody(req); } catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') return json(res, 400, { ok: false, error: 'object required' });
      let untilMs = null;
      if (body.untilMs != null) untilMs = Number(body.untilMs);
      else if (body.durationMin != null) {
        const d = Number(body.durationMin);
        if (!Number.isFinite(d) || d <= 0) return json(res, 400, { ok: false, error: 'durationMin must be > 0' });
        untilMs = Date.now() + d * 60_000;
      }
      // kind 'stop' = „Laden stoppen“ (2026-10-15), sonst „Sofort laden“ mit powerW.
      const kind = body.kind === 'stop' ? 'stop' : 'charge';
      const out = await ctx.eosEvccBridge.setOverride({ kind, powerW: body.powerW, untilMs });
      pushLog('ev_override_set', { ok: out.ok === true && !out.error, kind, powerW: out.override?.powerW ?? null, until: out.override?.until ?? null, error: out.error || null }, actorContext(req));
      return json(res, out.ok ? 200 : 400, out);
    }

    if (url.pathname === '/api/integrations/evcc' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const e = raw.evcc || {};
      const status = ctx.evccIntegration?.getStatus?.() || {};
      return json(res, 200, {
        ok: true,
        enabled: !!e.enabled,
        url: e.url || '',
        dashboardLoadpoint: e.dashboardLoadpoint ?? null,
        reachable: Array.isArray(status.loadpoints) && status.loadpoints.length > 0,
        // evcc antwortet, hat aber (noch) keine Ladepunkte — dann steht der
        // Grund meist in `fatal`.
        responding: !status.lastError && Number(status.lastPolledAt) > 0,
        loadpointCount: Array.isArray(status.loadpoints) ? status.loadpoints.length : 0,
        fatal: Array.isArray(status.fatal) ? status.fatal : [],
        lastError: status.lastError || null,
        lastPolledAt: status.lastPolledAt || null,
        loadpoints: Array.isArray(status.loadpoints) ? status.loadpoints : [],
        // EOS → evcc (optimizer.ev*): Einstellungen + Zustand der Bruecke.
        eos: {
          optimizeEv: raw.optimizer?.eosOptimizeEv === true,
          control: raw.optimizer?.evEvccControl === true,
          loadpoint: raw.optimizer?.evEvccLoadpoint ?? 1,
          phases: raw.optimizer?.evPhases ?? 3,
          minCurrentA: raw.optimizer?.evMinCurrentA ?? 6,
          stopMode: raw.optimizer?.evStopMode || 'off',
          maxChargeW: raw.optimizer?.evMaxChargeW ?? 5000,
          capacityWh: raw.optimizer?.evCapacityWh ?? 50000,
          bridge: ctx.eosEvccBridge?.getStatus?.() || null,
          // Ist das Auto bei EOS angemeldet? (eos-config-sync decideEvRegistration)
          registration: ctx.state?.optimizer?.eosEv || null,
          // Abfahrt + Ziel (ev-departure.js). `resolved` ist das, was DVhub
          // gerade an EOS schickt; `deadlineSupported` sagt, ob ein EOS 0.4
          // erkannt ist (nur das bekommt Ziel + Uhrzeit geschrieben).
          departure: {
            enabled: raw.optimizer?.evDepartureEnabled === true,
            time: raw.optimizer?.evDepartureTime || '07:00',
            days: Array.isArray(raw.optimizer?.evDepartureDays) ? raw.optimizer.evDepartureDays : [1, 2, 3, 4, 5],
            once: raw.optimizer?.evDepartureOnce || '',
            weeklyDepartures: effectiveWeeklyPlan(raw.optimizer || {}),
            weeklyPlan: effectiveLegacyWeeklyPlan(raw.optimizer || {}),
            weeklyMigration: weeklyMigrationNotice(raw.optimizer || {}),
            arrivalOnce: raw.optimizer?.evArrivalOnce || '',
            ...evPlanStatusFields(raw.optimizer || {}, ctx.state),
            commuteKm: Number(raw.optimizer?.evCommuteKm) || 0,
            targetMode: raw.optimizer?.evTargetMode || 'percent',
            targetValue: raw.optimizer?.evTargetValue ?? 80,
            consumptionKwhPer100km: raw.optimizer?.evConsumptionKwhPer100km ?? 18,
            resolved: resolveEvDeparture(getCfg()),
            // Erwarteter Ladestand bei Ankunft (ev-arrival.js) und der Zustand
            // der Abruf-Quellen (HTTP/Home Assistant, ohne Token) — damit man
            // beim Einrichten sieht, ob der Ladestand ankommt.
            arrival: (() => {
              const a = resolveEvArrival(ctx, getCfg(), { plugged: resolveEvPlugged(ctx) });
              return { at: a.arrivalAt, expectedSocPct: a.pct, source: a.source, basePct: a.basePct, baseSource: a.baseSource, baseAt: a.baseAt, legs: a.legs, deductPct: a.deductPct };
            })(),
            vehicleSources: Object.fromEntries(['http', 'homeassistant'].map((k) => {
              const st = ctx.vehiclePull?.getState?.(k) || { configured: false };
              return [k, { configured: st.configured === true, socPct: st.socPct ?? null, socAt: st.socAt ?? null, socStale: st.socStale === true, plugged: st.plugged ?? null, error: st.error || null, warning: st.warning || null }];
            })),
            deadlineSupported: ctx.state?.optimizer?.eos?.supported === true,
            chargeStartSupported: ctx.state?.optimizer?.eos?.evChargeStart === true,
            eosFlavor: ctx.state?.optimizer?.eos?.flavor || null
          }
        },
        // Wallbox direkt (services/wallbox/adapters.js). Zugangsdaten nie im
        // Klartext zurueck; der Live-Zustand kommt von der Box selbst.
        wallbox: await (async () => {
          const w = raw.wallbox || {};
          const type = WALLBOX_TYPES.includes(w.type) ? w.type : 'evcc';
          let live = null;
          if (type === 'openevse' && w.openevse?.url) live = await createOpenEvseAdapter(() => ({ ...w.openevse, timeoutMs: 3000 })).status();
          if (type === 'goe' && w.goe?.url) live = await createGoeAdapter(() => ({ ...w.goe, timeoutMs: 3000 })).status();
          if (type === 'wattpilot' && w.wattpilot?.host && w.wattpilot?.password) live = await createWattpilotAdapter(() => w.wattpilot).status();
          if (type === 'victron' || type === 'eebus' || type === 'ocpp' || (['openwb', 'charx', 'warp', 'keba', 'heidelberg', 'bender', 'salia', 'peblar', 'nrgkick', 'abl', 'smartwb', 'nexblue', 'smartevse', 'em2go', 'daheimladen', 'schneider', 'phoenix'].includes(type) && w[type]?.host)) {
            const a = ctx.directWallboxAdapter?.(type);
            live = a ? await a.status() : null;
          }
          return {
            type,
            openevse: { url: w.openevse?.url || '', usernameSet: Boolean(w.openevse?.username), passwordSet: Boolean(w.openevse?.password) },
            goe: { url: w.goe?.url || '' },
            wattpilot: { host: w.wattpilot?.host || '', passwordSet: Boolean(w.wattpilot?.password) },
            victron: { unitId: Number(w.victron?.unitId) || 0, gxHost: raw.victron?.host || '', foundUnitId: ctx.victronGx?.findUnit?.('evcharger') ?? null,
              blocked: victronWallboxBlocked(raw) ? VICTRON_WALLBOX_BLOCKED_TEXT : null },
            openwb: { mode: w.openwb?.mode === 'secondary' ? 'secondary' : 'pro', host: w.openwb?.host || '', chargepoint: Number(w.openwb?.chargepoint) === 1 ? 1 : 0 },
            eebus: { ski: w.eebus?.ski || '', phases: Number(w.eebus?.phases) === 1 ? 1 : 3 },
            charx: { host: w.charx?.host || '', chargePoint: Number(w.charx?.chargePoint) || 1 },
            warp: { host: w.warp?.host || '' },
            keba: { host: w.keba?.host || '', model: w.keba?.model === 'p40' ? 'p40' : 'p30' },
            heidelberg: { host: w.heidelberg?.host || '', unitId: Number(w.heidelberg?.unitId) || 1 },
            bender: { host: w.bender?.host || '', unitId: Number(w.bender?.unitId) || 1, variant: w.bender?.variant === '4you' ? '4you' : 'omcci' },
            salia: { host: w.salia?.host || '' },
            peblar: { host: w.peblar?.host || '' },
            abl: { host: w.abl?.host || '', outlet: Number(w.abl?.outlet) === 2 ? 2 : 1 },
            smartwb: { host: w.smartwb?.host || '' },
            nexblue: { host: w.nexblue?.host || '', unitId: Number(w.nexblue?.unitId) || 200 },
            smartevse: { host: w.smartevse?.host || '' },
            em2go: { host: w.em2go?.host || '', unitId: Number(w.em2go?.unitId) || 1 },
            daheimladen: { host: w.daheimladen?.host || '', unitId: Number(w.daheimladen?.unitId) || 255 },
            schneider: { host: w.schneider?.host || '', unitId: Number(w.schneider?.unitId) || 255 },
            phoenix: { host: w.phoenix?.host || '' },
            nrgkick: { host: w.nrgkick?.host || '', usernameSet: Boolean(w.nrgkick?.username), passwordSet: Boolean(w.nrgkick?.password) },
            ocpp: { chargePointId: w.ocpp?.chargePointId || '', connectorId: Number(w.ocpp?.connectorId) || 1, server: { enabled: raw.ocpp?.enabled === true, port: Number(raw.ocpp?.port) || 8889, passwordSet: Boolean(raw.ocpp?.password), error: ctx.ocppServer?.status?.().error ?? null }, chargePoints: ctx.ocppServer?.list?.() || [] },
            live
          };
        })()
      });
    }

    if (url.pathname === '/api/integrations/evcc' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      if (typeof body.url === 'string' && body.url.trim() && !/^https?:\/\//i.test(body.url.trim())) {
        return json(res, 400, { ok: false, error: 'url must be http(s)://…' });
      }
      let lp = null;
      if (body.dashboardLoadpoint != null && body.dashboardLoadpoint !== '') {
        lp = Number(body.dashboardLoadpoint);
        if (!Number.isInteger(lp) || lp < 1 || lp > 64) {
          return json(res, 400, { ok: false, error: 'dashboardLoadpoint must be 1..64' });
        }
      }
      // Optional: EOS → evcc-Einstellungen (landen unter optimizer.ev*, wo
      // auch die Einstellungsseite sie fuehrt).
      let eosPatch = null;
      if (body.eos != null) {
        const e = body.eos;
        if (typeof e !== 'object') return json(res, 400, { ok: false, error: 'eos must be an object' });
        eosPatch = {};
        if ('optimizeEv' in e) eosPatch.eosOptimizeEv = e.optimizeEv === true;
        if ('control' in e) eosPatch.evEvccControl = e.control === true;
        if ('loadpoint' in e) {
          const v = Number(e.loadpoint);
          if (!Number.isInteger(v) || v < 1 || v > 64) return json(res, 400, { ok: false, error: 'eos.loadpoint must be 1..64' });
          eosPatch.evEvccLoadpoint = v;
        }
        if ('phases' in e) {
          const v = Number(e.phases);
          if (v !== 1 && v !== 3) return json(res, 400, { ok: false, error: 'eos.phases must be 1 or 3' });
          eosPatch.evPhases = v;
        }
        if ('minCurrentA' in e) {
          const v = Number(e.minCurrentA);
          if (!Number.isFinite(v) || v < 6 || v > 32) return json(res, 400, { ok: false, error: 'eos.minCurrentA must be 6..32' });
          eosPatch.evMinCurrentA = v;
        }
        if ('stopMode' in e) {
          if (!['off', 'pv', 'minpv'].includes(e.stopMode)) return json(res, 400, { ok: false, error: 'eos.stopMode must be off|pv|minpv' });
          eosPatch.evStopMode = e.stopMode;
        }
        if (e.departure != null) {
          const dep = parseEvDeparturePatch(e.departure, 'eos.departure', { opt: { ...(ctx.getRawCfg?.()?.optimizer || {}), ...eosPatch }, nowMs: Date.now() });
          if (!dep.ok) return json(res, 400, { ok: false, error: dep.error });
          Object.assign(eosPatch, dep.patch);
        }
        if ('capacityWh' in e) {
          const v = Number(e.capacityWh);
          if (!Number.isFinite(v) || v < 1000 || v > 250000) return json(res, 400, { ok: false, error: 'eos.capacityWh must be 1000..250000' });
          eosPatch.evCapacityWh = Math.round(v);
        }
        if ('maxChargeW' in e) {
          const v = Number(e.maxChargeW);
          if (!Number.isFinite(v) || v < 1000 || v > 50000) return json(res, 400, { ok: false, error: 'eos.maxChargeW must be 1000..50000' });
          eosPatch.evMaxChargeW = Math.round(v);
        }
      }
      // Wallbox direkt: Typ + Adresse + (OpenEVSE) Zugang. Leeres oder '***'
      // Passwort/Nutzer heisst "unveraendert" — das Formular kennt sie nicht.
      let wallboxPatch = null;
      if (body.wallbox != null) {
        const w = body.wallbox;
        if (typeof w !== 'object') return json(res, 400, { ok: false, error: 'wallbox must be an object' });
        if ('type' in w && !WALLBOX_TYPES.includes(w.type)) return json(res, 400, { ok: false, error: `wallbox.type must be ${WALLBOX_TYPES.join('|')}` });
        const owb = w.openwb && typeof w.openwb === 'object' ? w.openwb : null;
        const owbHost = owb && owb.host != null ? String(owb.host).trim().replace(/^https?:\/\//, '').replace(/\/+$/, '') : null;
        if (owbHost && !/^[A-Za-z0-9.-]+(?::\d{1,5})?$/.test(owbHost)) return json(res, 400, { ok: false, error: 'wallbox.openwb.host must be an address or hostname' });
        const ewb = w.eebus && typeof w.eebus === 'object' ? w.eebus : null;
        const ewbSki = ewb && ewb.ski != null ? String(ewb.ski).trim().toLowerCase().replace(/[\s:]/g, '') : null;
        if (ewbSki && !/^[0-9a-f]{40}$/.test(ewbSki)) return json(res, 400, { ok: false, error: 'wallbox.eebus.ski must be 40 hex characters' });
        // OCPP: Ladepunkt-ID/Anschluss der Wallbox; Zentrale an/aus, Port, Passwort.
        const oc = w.ocpp && typeof w.ocpp === 'object' ? w.ocpp : null;
        const ocId = oc && oc.chargePointId != null ? String(oc.chargePointId).trim() : null;
        if (ocId && !/^[A-Za-z0-9._:-]{1,64}$/.test(ocId)) return json(res, 400, { ok: false, error: 'wallbox.ocpp.chargePointId: Buchstaben, Ziffern, . _ : - (max. 64)' });
        const ocSrv = oc?.server && typeof oc.server === 'object' ? oc.server : null;
        const ocPort = ocSrv?.port != null && ocSrv.port !== '' ? Number(ocSrv.port) : null;
        if (ocPort != null && !(Number.isInteger(ocPort) && ocPort >= 1024 && ocPort <= 65535)) return json(res, 400, { ok: false, error: 'ocpp.port must be 1024..65535' });
        // Boxen mit nur einer Adresse (CHARX zusätzlich Ladepunkt-Nummer).
        const hostPatch = {};
        for (const k of ['charx', 'warp', 'keba', 'heidelberg', 'bender', 'salia', 'peblar', 'nrgkick', 'abl', 'smartwb', 'nexblue', 'smartevse', 'em2go', 'daheimladen', 'schneider', 'phoenix']) {
          const o = w[k] && typeof w[k] === 'object' ? w[k] : null;
          if (!o) continue;
          const h = o.host != null ? String(o.host).trim().replace(/^https?:\/\//, '').replace(/\/+$/, '') : '';
          if (h && !/^[A-Za-z0-9.-]+(?::\d{1,5})?$/.test(h)) return json(res, 400, { ok: false, error: `wallbox.${k}.host must be an address or hostname` });
          hostPatch[k] = k === 'charx' ? { host: h, chargePoint: Math.max(1, Math.min(99, Number(o.chargePoint) || 1)) }
            : k === 'keba' ? { host: h, model: o.model === 'p40' ? 'p40' : 'p30' }
            : k === 'bender' ? { host: h, unitId: Math.max(1, Math.min(255, Number(o.unitId) || 1)), variant: o.variant === '4you' ? '4you' : 'omcci' }
            : k === 'heidelberg' ? { host: h, unitId: Math.max(1, Math.min(255, Number(o.unitId) || 1)) }
            : k === 'nrgkick' ? { host: h, username: o.username, password: o.password }
            : k === 'abl' ? { host: h, outlet: Number(o.outlet) === 2 ? 2 : 1 }
            : k === 'nexblue' ? { host: h, unitId: Math.max(1, Math.min(247, Number(o.unitId) || 200)) }
            : k === 'em2go' ? { host: h, unitId: Math.max(1, Math.min(255, Number(o.unitId) || 1)) }
            : k === 'daheimladen' || k === 'schneider' ? { host: h, unitId: Math.max(1, Math.min(255, Number(o.unitId) || 255)) } : { host: h };
        }
        const vUnitRaw = w.victron?.unitId;
        if (vUnitRaw !== undefined && vUnitRaw !== null && vUnitRaw !== '' && !(Number.isInteger(Number(vUnitRaw)) && Number(vUnitRaw) >= 0 && Number(vUnitRaw) <= 247)) return json(res, 400, { ok: false, error: 'wallbox.victron.unitId must be 0..247' });
        const urlOk = (u) => u === '' || /^https?:\/\//i.test(u);
        const oeUrl = w.openevse?.url != null ? String(w.openevse.url).trim().slice(0, 256) : null;
        const goeUrl = w.goe?.url != null ? String(w.goe.url).trim().slice(0, 256) : null;
        if ((oeUrl !== null && !urlOk(oeUrl)) || (goeUrl !== null && !urlOk(goeUrl))) {
          return json(res, 400, { ok: false, error: 'wallbox url must be http(s)://…' });
        }
        // Wattpilot: nur Adresse/Hostname (ws://<host>/ws baut der Adapter).
        const wpHost = w.wattpilot?.host != null ? String(w.wattpilot.host).trim().replace(/^(?:wss?|https?):\/\//i, '').replace(/\/.*$/, '').slice(0, 128) : null;
        if (wpHost !== null && wpHost !== '' && !/^[A-Za-z0-9.-]+(?::\d{1,5})?$/.test(wpHost)) {
          return json(res, 400, { ok: false, error: 'wallbox.wattpilot.host must be an address or hostname' });
        }
        wallboxPatch = { type: w.type, oeUrl, goeUrl, oeUser: w.openevse?.username, oePass: w.openevse?.password, wpHost, wpPass: w.wattpilot?.password,
          vUnit: vUnitRaw === undefined || vUnitRaw === null || vUnitRaw === '' ? null : Number(vUnitRaw),
          owb: owb ? { host: owbHost ?? '', mode: owb.mode === 'secondary' ? 'secondary' : 'pro', chargepoint: Number(owb.chargepoint) === 1 ? 1 : 0 } : null,
          ewb: ewb ? { ski: ewbSki ?? '', phases: Number(ewb.phases) === 1 ? 1 : 3 } : null, hostPatch,
          ocpp: oc ? { chargePointId: ocId ?? '', connectorId: Math.max(1, Math.min(9, Number(oc.connectorId) || 1)) } : null,
          ocppServer: ocSrv ? { enabled: ocSrv.enabled === true, port: ocPort, password: ocSrv.password } : null };
      }
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      if (wallboxPatch) {
        const wb = (next.wallbox && typeof next.wallbox === 'object') ? next.wallbox : {};
        wb.openevse = (wb.openevse && typeof wb.openevse === 'object') ? wb.openevse : {};
        wb.goe = (wb.goe && typeof wb.goe === 'object') ? wb.goe : {};
        wb.wattpilot = (wb.wattpilot && typeof wb.wattpilot === 'object') ? wb.wattpilot : {};
        wb.victron = (wb.victron && typeof wb.victron === 'object') ? wb.victron : {};
        if (wallboxPatch.type) wb.type = wallboxPatch.type;
        if (wallboxPatch.vUnit !== null) wb.victron.unitId = wallboxPatch.vUnit;
        if (wallboxPatch.owb) wb.openwb = wallboxPatch.owb;
        if (wallboxPatch.ewb) wb.eebus = wallboxPatch.ewb;
        // Zugangsdaten: leer oder *** = unverändert (wie OpenEVSE/Wattpilot).
        if (wallboxPatch.hostPatch?.nrgkick) {
          const old = (wb.nrgkick && typeof wb.nrgkick === 'object') ? wb.nrgkick : {};
          const n = wallboxPatch.hostPatch.nrgkick;
          const keepCred = (v) => v == null || v === '' || v === '***';
          const merged = { host: n.host };
          for (const [field, max] of [['username', 128], ['password', 256]]) {
            merged[field] = keepCred(n[field]) ? (old[field] || '') : String(n[field]).slice(0, max);
          }
          wallboxPatch.hostPatch.nrgkick = merged;
        }
        Object.assign(wb, wallboxPatch.hostPatch || {});
        if (wallboxPatch.ocpp) wb.ocpp = wallboxPatch.ocpp;
        if (wallboxPatch.ocppServer) {
          const o = (next.ocpp && typeof next.ocpp === 'object') ? next.ocpp : { enabled: false, port: 8889, password: '' };
          o.enabled = wallboxPatch.ocppServer.enabled;
          if (wallboxPatch.ocppServer.port != null) o.port = wallboxPatch.ocppServer.port;
          const pw = wallboxPatch.ocppServer.password;
          if (pw != null && pw !== '' && pw !== '***') o.password = String(pw).slice(0, 128);
          next.ocpp = o;
        }
        if (wallboxPatch.wpHost !== null) wb.wattpilot.host = wallboxPatch.wpHost;
        if (wallboxPatch.oeUrl !== null) wb.openevse.url = wallboxPatch.oeUrl;
        if (wallboxPatch.goeUrl !== null) wb.goe.url = wallboxPatch.goeUrl;
        const keep = (v) => v == null || v === '' || v === '***';
        if (!keep(wallboxPatch.oeUser)) wb.openevse.username = String(wallboxPatch.oeUser).slice(0, 128);
        if (!keep(wallboxPatch.oePass)) wb.openevse.password = String(wallboxPatch.oePass).slice(0, 256);
        if (!keep(wallboxPatch.wpPass)) wb.wattpilot.password = String(wallboxPatch.wpPass).slice(0, 256);
        next.wallbox = wb;
      }
      if (eosPatch) {
        next.optimizer = (next.optimizer && typeof next.optimizer === 'object') ? next.optimizer : {};
        Object.assign(next.optimizer, eosPatch);
      }
      next.evcc = (next.evcc && typeof next.evcc === 'object') ? next.evcc : {};
      // Akkuschutz entfallen (2026-09-23): Alt-Schalter aus der Config nehmen.
      delete next.evcc.enabled;
      delete next.evcc.holdValueW;
      delete next.evcc.releaseValueW;
      next.evcc.url = String(body.url == null ? (next.evcc.url || '') : body.url).trim().slice(0, 256);
      next.evcc.dashboardLoadpoint = lp;
      // Gegenprüfung bca61061 (P2): neue Wallbox-Adresse → gespeicherte
      // Zugangsdaten bleiben nicht hängen.
      // Nur die Zugangsdaten, die dieser Request nicht neu gesetzt hat
      // (leer/fehlend/„***“ = behalten) — Gegenprüfung 4fe254c9, P1.
      const keptWb = [];
      if (wallboxPatch) {
        const keepV = (v) => v == null || v === '' || v === '***';
        const w = body.wallbox || {};
        if (keepV(w.openevse?.username)) keptWb.push('wallbox.openevse.username');
        if (keepV(w.openevse?.password)) keptWb.push('wallbox.openevse.password');
        if (keepV(w.wattpilot?.password)) keptWb.push('wallbox.wattpilot.password');
        if (keepV(w.nrgkick?.username)) keptWb.push('wallbox.nrgkick.username');
        if (keepV(w.nrgkick?.password)) keptWb.push('wallbox.nrgkick.password');
      }
      const droppedWb = dropSecretsForChangedTargets(next, ctx.getRawCfg() || {}, keptWb);
      if (droppedWb.length) pushLog('config_secret_dropped_target_changed', { paths: droppedWb }, actorContext(req));
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('evcc_config_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('evcc_config_saved', {
        urlSet: !!next.evcc.url,
        dashboardLoadpoint: next.evcc.dashboardLoadpoint,
        eos: eosPatch,
        wallboxType: next.wallbox?.type || null
      }, actorContext(req));
      return json(res, 200, {
        ok: true,
        url: next.evcc.url,
        dashboardLoadpoint: next.evcc.dashboardLoadpoint
      });
    }

    // === Phase 20-06: Solcast credential endpoints (D-09/D-10/D-12) ===
    // Consumes cfg.forecast.solcast.{enabled, apiKey, siteId}. GET emits '***'
    // for apiKey (D-13 — never raw); siteId is emitted in clear (D-10 — not a
    // secret, just a Rooftop-Site UUID). POST does a dedicated server-side
    // merge to avoid the POST /api/config foot-gun. '***' = keep-existing
    // (T-20-06-07); empty string (or missing) = explicit delete-path.
    if (url.pathname === '/api/forecast/providers/solcast' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const s = raw.forecast?.solcast || {};
      return json(res, 200, {
        ok: true,
        enabled: !!s.enabled,
        apiKey: s.apiKey ? '***' : '',      // D-13 — never raw
        siteId: s.siteId || ''              // D-10 — NOT a secret, emitted in clear
      });
    }

    if (url.pathname === '/api/forecast/providers/solcast' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.forecast = (next.forecast && typeof next.forecast === 'object') ? next.forecast : {};
      next.forecast.solcast = (next.forecast.solcast && typeof next.forecast.solcast === 'object')
        ? next.forecast.solcast : {};
      const prev = next.forecast.solcast;
      // '***' sentinel: keep existing (T-20-06-07). Empty: delete via branch below.
      const apiKey = (body.apiKey === '***')
        ? (prev.apiKey || '')
        : clip(body.apiKey, 256);
      // body.enabled === undefined → preserve previous; otherwise coerce to bool.
      // 19.11.2026: ein fehlender Wert heißt „an“ (das Fenster hat keinen Schalter) — vorher schrieb
      // `!!prev.enabled` beim ersten Speichern still false, seit der Schalter wirkt hieße das „Solcast aus“.
      next.forecast.solcast.enabled = (body.enabled === undefined) ? (prev.enabled !== false) : !!body.enabled;
      next.forecast.solcast.siteId = clip(body.siteId, 64);
      if (apiKey) {
        next.forecast.solcast.apiKey = apiKey;
      } else {
        delete next.forecast.solcast.apiKey;
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('solcast_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('solcast_saved', {
        enabled: next.forecast.solcast.enabled,
        apiKeySet: !!apiKey,
        siteIdSet: !!next.forecast.solcast.siteId
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    if (url.pathname === '/api/forecast/providers/solcast/probe' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      const stored = ctx.getRawCfg?.()?.forecast?.solcast || {};
      // Body apiKey wins; '***' or empty → fall back to stored ('***' keep-existing
      // semantics consistent with the save path).
      const apiKey = (body && body.apiKey && body.apiKey !== '***') ? body.apiKey : (stored.apiKey || '');
      const siteId = (body && body.siteId) || stored.siteId || '';
      if (!apiKey || !siteId) return json(res, 400, { ok: false, error: 'missing_credentials' });
      // T-20-06-03: per-provider 5/min rate-limit (separate from per-IP) so a
      // misconfigured form can't burn the 10/day Solcast quota in one minute.
      const rl = checkProviderRateLimit('solcast', apiKey);
      if (!rl.ok) return json(res, 429, { ok: false, error: 'rate_limited', retry_after_s: rl.retry_after_s });
      try {
        const { probeSolcast } = await import('./services/forecast/solcast-client.js');
        const result = await probeSolcast({ apiKey, siteId });
        pushLog('forecast_provider_probe', {
          provider: 'solcast', ok: result.ok, error: result.error
        }, actorContext(req));
        return json(res, result.ok ? 200 : 502, result);
      } catch (e) {
        pushLog('forecast_provider_probe_error', { provider: 'solcast', error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // === Phase 20-06: pvnode credential endpoints (D-09/D-10/D-12) ===
    // Consumes cfg.forecast.pvnode.{apiKey, nowcastEnabled}. pvnode has no
    // explicit `enabled` flag in the schema — the production client treats
    // "apiKey present" as enabled, so we mirror that on GET.
    if (url.pathname === '/api/forecast/providers/pvnode' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      const raw = ctx.getRawCfg?.() || {};
      const p = raw.forecast?.pvnode || {};
      return json(res, 200, {
        ok: true,
        enabled: !!p.apiKey,                // derived (no schema enabled flag)
        apiKey: p.apiKey ? '***' : '',      // D-13 — never raw
        plan: p.plan || 'free',             // V2 subscription tier (drives fetch window/quota/horizon)
        siteId: p.siteId || '',             // V2 saved-site id (empty = inline mode)
        forecastDays: (p.forecastDays != null ? p.forecastDays : ''), // V2 horizon (1..7; '' = default 2)
        // pvnode v2: Nowcast ist im bezahlten Plan enthalten (kein Schalter mehr,
        // Christin 2026-07-18) → plan-abgeleitet; das alte config-Flag ist tot.
        nowcastEnabled: !!pvnodePlanFor(p.plan).nowcast
      });
    }

    if (url.pathname === '/api/forecast/providers/pvnode' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.forecast = (next.forecast && typeof next.forecast === 'object') ? next.forecast : {};
      next.forecast.pvnode = (next.forecast.pvnode && typeof next.forecast.pvnode === 'object')
        ? next.forecast.pvnode : {};
      const prev = next.forecast.pvnode;
      const apiKey = (body.apiKey === '***')
        ? (prev.apiKey || '')
        : clip(body.apiKey, 256);
      const siteId = clip(body.siteId, 128).trim();
      // V2 subscription plan — drives fetch window / monthly quota / horizon
      // (pvnode-plans.js). Unknown/empty → 'free' (safest, lowest limits).
      const PVNODE_PLAN_IDS = ['free', 'light', 'plus', 'enterprise'];
      const plan = PVNODE_PLAN_IDS.includes(String(body.plan || '').toLowerCase())
        ? String(body.plan).toLowerCase() : 'free';
      // V2 forecast horizon (days): '' / invalid → unset (client defaults to 2); else clamp 1..7.
      let forecastDays = null;
      if (body.forecastDays !== '' && body.forecastDays != null) {
        const n = Math.floor(Number(body.forecastDays));
        if (Number.isFinite(n)) forecastDays = Math.max(1, Math.min(7, n));
      }
      // pvnode v2: Nowcast hängt am Plan, kein eigener Schalter mehr — das
      // Legacy-Flag wird beim Speichern aus der Config entfernt (Aufräum-Pfad
      // für Bestandsboxen, z. B. prod mit nowcastEnabled:false aus v1-Zeiten).
      delete next.forecast.pvnode.nowcastEnabled;
      next.forecast.pvnode.plan = plan;
      if (apiKey) {
        next.forecast.pvnode.apiKey = apiKey;
      } else {
        delete next.forecast.pvnode.apiKey;
      }
      if (siteId) {
        next.forecast.pvnode.siteId = siteId;
      } else {
        delete next.forecast.pvnode.siteId;
      }
      if (forecastDays != null) {
        next.forecast.pvnode.forecastDays = forecastDays;
      } else {
        delete next.forecast.pvnode.forecastDays;
      }
      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('pvnode_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('pvnode_saved', {
        apiKeySet: !!apiKey,
        siteIdSet: !!siteId,
        plan,
        forecastDays: forecastDays ?? 'default',
        nowcastIncluded: !!(PVNODE_PLANS[plan] || PVNODE_PLANS[DEFAULT_PVNODE_PLAN]).nowcast
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    if (url.pathname === '/api/forecast/providers/pvnode/probe' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      const cfg = ctx.getRawCfg?.() || {};
      const stored = cfg.forecast?.pvnode || {};
      const apiKey = (body && body.apiKey && body.apiKey !== '***') ? body.apiKey : (stored.apiKey || '');
      if (!apiKey) return json(res, 400, { ok: false, error: 'missing_apikey' });
      // Geometry source: cfg.forecast.location.{latitude,longitude} is the
      // canonical pvnode-client lookup (with sma-automation fallback). For the
      // probe we read the same source; slope/orientation come from the LARGEST
      // configured pvPlant (highest kwp), or fall back to sensible defaults
      // (south-facing 30° tilt). This keeps the probe representative of the
      // production fetch geometry.
      const lat = Number(
        cfg.forecast?.location?.latitude
        ?? cfg.schedule?.smallMarketAutomation?.location?.latitude
        ?? 48.5
      );
      const lon = Number(
        cfg.forecast?.location?.longitude
        ?? cfg.schedule?.smallMarketAutomation?.location?.longitude
        ?? 9.5
      );
      let slope = 30;
      let orientation = 180;
      let kwp = 1;
      // Wirksame Anlagen: Eine verknüpfte hat ihre kWp nur dort.
      const plants = forecastPlants(getCfg());
      // Largest configured plane wins for a representative probe.
      const biggest = plants
        .filter(p => Number(p?.kwp) > 0
          && Number.isFinite(Number(p?.tiltDeg))
          && Number.isFinite(Number(p?.azimuthDeg)))
        .sort((a, b) => Number(b.kwp) - Number(a.kwp))[0];
      if (biggest) {
        slope = Number(biggest.tiltDeg);
        orientation = Number(biggest.azimuthDeg);
        kwp = Number(biggest.kwp);
      }
      // V2: prefer a saved-site probe when a siteId is configured (or typed); else
      // an inline single-string probe from the lat/lon/geometry above.
      const siteId = (body && typeof body.siteId === 'string' && body.siteId.trim())
        ? body.siteId.trim()
        : (stored.siteId || '');
      const rl = checkProviderRateLimit('pvnode', apiKey);
      if (!rl.ok) return json(res, 429, { ok: false, error: 'rate_limited', retry_after_s: rl.retry_after_s });
      try {
        const { probePvnode } = await import('./services/forecast/pvnode-client.js');
        const result = await probePvnode({ apiKey, siteId, lat, lon, slope, orientation, kwp });
        pushLog('forecast_provider_probe', {
          provider: 'pvnode', ok: result.ok, error: result.error
        }, actorContext(req));
        return json(res, result.ok ? 200 : 502, result);
      } catch (e) {
        pushLog('forecast_provider_probe_error', { provider: 'pvnode', error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // Phase 21 (2026-05-23): EOS-Akkudoktor PV-forecast read-back. EOS hosts
    // its own PVForecastAkkudoktor provider locally — this endpoint fetches
    // its current series and returns the first non-zero sample so the
    // operator can sanity-check it against Solcast/pvnode. Read-only — no
    // config writes; the EOS provider is configured INSIDE EOSdash.
    if (url.pathname === '/api/forecast/providers/eos-akkudoktor/probe' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      const eosUrl = resolveEosProxy(getCfg()).url;
      try {
        const reqUrl2 = new URL('/v1/prediction/series?key=pvforecast_ac_power', eosUrl);
        const fetchRes = await fetch(reqUrl2.toString(), { signal: AbortSignal.timeout(8000) });
        if (!fetchRes.ok) {
          return json(res, 502, { ok: false, error: 'eos_http_' + fetchRes.status });
        }
        const data = await fetchRes.json();
        const series = (data && data.data && typeof data.data === 'object') ? data.data : {};
        // Pick the first sample whose timestamp is >= now (skips back-fill
        // history); fall back to the absolute first if nothing future.
        const now = Date.now();
        const entries = Object.entries(series)
          .map(([ts, w]) => ({ ts, ms: Date.parse(ts), watts: Number(w) }))
          .filter(e => Number.isFinite(e.ms) && Number.isFinite(e.watts));
        const future = entries.filter(e => e.ms >= now);
        const sample = future.length ? future[0] : (entries[0] || null);
        const slotCount = entries.length;
        return json(res, 200, {
          ok: true,
          provider: 'eos-akkudoktor',
          slotCount,
          sample: sample ? { ts: sample.ts, watts: Math.round(sample.watts) } : null
        });
      } catch (e) {
        pushLog('forecast_provider_probe_error', { provider: 'eos-akkudoktor', error: e.message });
        return json(res, 502, { ok: false, error: e.message || 'eos_unreachable' });
      }
    }

    // GET /api/integrations/notification-providers — ntfy provider + Uptime Kuma
    // config for the editor page (Phase 09.4 D-07/D-08; gap-closure Gap 3).
    // Gap 3: the Uptime Kuma section now reflects the `monitoring` block
    // (monitoring.pushUrl + monitoring.pushIntervalSec) — the SINGLE Kuma
    // integration — NOT a duplicate notifications.providers.uptime-kuma. The
    // Kuma monitor URL is emitted in clear: the operator must see which monitor
    // their heartbeat writes to, and it is LAN-trust appliance config (consistent
    // with config-redaction.js, which leaves the monitoring.pushUrl path-token
    // intact). The ntfy bearer token IS a true secret and stays redacted as '***'.
    // NOT in LAN_SAFE_ENDPOINTS: the POST is a config
    // WRITE and must require Bearer auth (both verbs share the gate).
    if (url.pathname === '/api/integrations/notification-providers' && req.method === 'GET') {
      const raw = ctx.getRawCfg?.() || {};
      const provs = raw.notifications?.providers || {};
      const ntfy = provs.ntfy || {};
      const monitoring = raw.monitoring || {};
      return json(res, 200, {
        ok: true,
        ntfy: {
          enabled: !!ntfy.enabled,
          topicUrl: ntfy.topicUrl || '',
          token: ntfy.token ? '***' : ''        // redacted — never emit the real token
        },
        'uptime-kuma': {
          // Uptime Kuma is "configured" when monitoring.pushUrl is set —
          // there is no separate enabled flag; an empty pushUrl = disabled.
          enabled: !!monitoring.pushUrl,
          pushUrl: monitoring.pushUrl || '',   // shown in clear — operator must see their monitor URL
          pushIntervalSec: Number(monitoring.pushIntervalSec) || 240
        }
      });
    }

    // POST /api/integrations/notification-providers — server-side merge of the
    // ntfy provider + the `monitoring` (Uptime Kuma) block into a getRawCfg()
    // clone, then saveAndApplyConfig (Phase 09.4 D-07/D-08; gap-closure Gap 3).
    // Gap 3: the Uptime Kuma section writes monitoring.pushUrl +
    // monitoring.pushIntervalSec — the SINGLE Kuma integration — NOT a duplicate
    // notifications.providers.uptime-kuma. This is the SAME shape as
    // /api/family/mqtt-tiles: a partial POST to /api/config would REPLACE
    // config.json verbatim and wipe apiToken/optimizer/mqtt (MEMORY
    // feedback_config_save_replaces — prod crash-loop incident). When an
    // incoming secret equals the redaction placeholder '***', the existing
    // stored value is KEPT (same bug class as the 09-01 settings-save
    // token_too_short regression).
    if (url.pathname === '/api/integrations/notification-providers' && req.method === 'POST') {
      let body;
      try { body = await parseBody(req); }
      catch { return json(res, 400, { ok: false, error: 'invalid json' }); }
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'object required' });
      }
      const clip = (v, n) => String(v == null ? '' : v).slice(0, n);
      const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      next.notifications = (next.notifications && typeof next.notifications === 'object') ? next.notifications : {};
      next.notifications.providers = (next.notifications.providers && typeof next.notifications.providers === 'object')
        ? next.notifications.providers : {};
      const prev = next.notifications.providers;

      // ntfy — a real notifications.providers entry.
      // Gegenprüfung edeb17db (P2): dieselben Regeln wie /api/notifications/
      // providers/ntfy — Adresse geprüft (keine internen Ziele), der
      // gespeicherte Token folgt nur auf denselben Server.
      const inNtfy = body.ntfy || {};
      const ntfyTopicUrl = clip(inNtfy.topicUrl, 512);
      if (ntfyTopicUrl && !isAllowedOutboundUrl(ntfyTopicUrl)) return json(res, 400, { ok: false, error: 'invalid_topicurl' });
      const ntfyToken = (inNtfy.token === '***')
        ? (sameOrigin(ntfyTopicUrl, prev.ntfy?.topicUrl) ? (prev.ntfy?.token || '') : '')   // '***' = unverändert, aber nur für denselben Server
        : clip(inNtfy.token, 256);
      next.notifications.providers.ntfy = {
        enabled: !!inNtfy.enabled,
        topicUrl: ntfyTopicUrl,
        ...(ntfyToken ? { token: ntfyToken } : {})
      };
      // Gap 3 step 2: scrub any stale duplicate provider so it cannot resurrect
      // a second heartbeat after this save.
      if (prev['uptime-kuma']) delete next.notifications.providers['uptime-kuma'];

      // Uptime Kuma → the `monitoring` block (the single Kuma integration).
      next.monitoring = (next.monitoring && typeof next.monitoring === 'object') ? next.monitoring : {};
      const prevMon = next.monitoring;
      const inKuma = body['uptime-kuma'] || {};
      // An EMPTY (falsy) `enabled` clears the pushUrl → disables the heartbeat.
      // When enabled: '***' keeps the stored URL, anything else replaces it.
      let kumaUrl;
      if (!inKuma.enabled) {
        kumaUrl = '';
      } else if (inKuma.pushUrl === '***') {
        kumaUrl = prevMon.pushUrl || '';
      } else {
        kumaUrl = clip(inKuma.pushUrl, 512);
      }
      // monitoring.pushIntervalSec range mirrors config-model.js [30,600].
      const intervalSec = Math.max(30, Math.min(600, Number(inKuma.pushIntervalSec) || 240));
      next.monitoring.pushUrl = kumaUrl;
      next.monitoring.pushIntervalSec = intervalSec;

      try {
        ctx.saveAndApplyConfig(next);
      } catch (e) {
        pushLog('notification_providers_save_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'save failed' });
      }
      pushLog('notification_providers_saved', {
        ntfyEnabled: next.notifications.providers.ntfy.enabled,
        kumaEnabled: !!next.monitoring.pushUrl
      }, actorContext(req));
      return json(res, 200, { ok: true });
    }

    // Integrations page HTML route
    if (url.pathname === '/integrations' && req.method === 'GET') {
      return servePage(res, 'integrations.html');
    }

    // EOS (Akkudoktor) -- Messwerte + Preise abrufen
    if (url.pathname === '/api/integration/eos' && req.method === 'GET') return json(res, 200, eosState());

    // Wächter im EOS-Container (docker/compose.yml, configs dvhub-eos-watch):
    // fragt jede Minute, ob DVhub einen Neustart will; boot = sein Startzeitpunkt
    // (ms). Nur von der Box selbst — EOS läuft im Host-Netz (2026-10-18).
    if (url.pathname === '/api/eos/restart-request' && req.method === 'GET') {
      if (!isLoopbackRequest(req)) return json(res, 403, { ok: false, error: 'loopback_only' });
      if (!ctx.eosRestarter?.helperPoll) return json(res, 200, { ok: true, requestedAt: null });
      return json(res, 200, { ok: true, ...ctx.eosRestarter.helperPoll({ boot: url.searchParams.get('boot') }) });
    }

    // Push von EOS (DV-EOS ab rc1.9, ems.notify_url): ein Lauf ist fertig.
    // Nur von der Box selbst — EOS läuft im Host-Netz bzw. nativ daneben.
    // Löst nur einen Abruf der Lösung aus; doppelte Meldungen teilen ihn.
    if (url.pathname === '/api/eos/solution-ready' && req.method === 'POST') {
      if (!isLoopbackRequest(req)) return json(res, 403, { ok: false, error: 'loopback_only' });
      req.resume();
      if (!ctx.eosMonitor?.notifySolutionReady) return json(res, 503, { ok: false, error: 'eos_monitor_unavailable' });
      ctx.eosMonitor.notifySolutionReady().catch(() => {});
      res.writeHead(204); res.end();
      return;
    }

    // Leitstand-Karte „DV-EOS Fahrplan“: der Plan, den DVhub schon hat (EOS-
    // Monitor) — kein Live-Aufruf an EOS und kein Prognose-Push wie beim
    // Inspector. Bleibt über EOS-Neustarts sichtbar (current:false).
    if (url.pathname === '/api/eos/plan' && req.method === 'GET') {
      if (!requirePro(req, res, 'forecast-inspector-eos')) return;
      if (!ctx.eosMonitor?.displayPlan) return json(res, 200, { ok: true, available: false, reason: 'eos_off', output: null });
      const status = ctx.eosMonitor.status();
      if (!status.enabled) return json(res, 200, { ok: true, available: false, reason: 'eos_off', output: null });
      const plan = await ctx.eosMonitor.displayPlan();
      if (!plan) {
        // Eingeschaltet, aber gerade keine Antwort (rechnet, überlastet, startet
        // neu) ist etwas anderes als „aus“ — die Anzeige sagte bisher „EOS
        // deaktiviert“, obwohl EOS lief (eHive 2026-10-06, gedrosselter Prozessor).
        return json(res, 200, { ok: true, available: status.reachable, reason: status.reachable ? null : 'eos_not_answering', output: null, eos: { status: status.status }, remote: eosRemoteSummary(), ...(isOhmState(state) ? { ohmNotice: ohmNotice(state) } : {}) });
      }
      const maxRows = Math.min(Math.max(Number(url.searchParams.get('rows')) || 300, 1), 8 * 24 * 4);
      const rows = Array.isArray(plan.data.rows) ? plan.data.rows : [];
      // Steuerzeitraum des Plans (Modus, Grund, Frist) und — reicht er bis zur
      // Abfahrt des Autos in geschätzte Preise (eos-forecast-bridge
      // extendForEvDeadline) — die Kennzeichnung je Zeile (priceEstimated).
      const control = planControlFor(state.optimizer?.eosRun?.lastPlanControl, Date.parse(plan.data?.generatedAt));
      const estimatedFromMs = Date.parse(control?.estimatedFrom || '');
      // Quelle des Preises je Zeile (1.0.11): ab estimatedFrom die Residuallast-
      // Prognose von dvhub.online, davor feste Day-Ahead-Preise.
      const shown = rows.slice(0, maxRows).map((r) => (Number.isFinite(estimatedFromMs) && Date.parse(r?.ts_utc) >= estimatedFromMs ? { ...r, priceEstimated: true, priceSource: 'residual_load' } : r));
      const output = { ...plan.data, rows: shown, truncated: rows.length > maxRows, totalCount: rows.length };
      return json(res, 200, {
        ok: true,
        available: true,
        reason: null,
        output,
        plan: { fetchedAt: new Date(plan.at).toISOString(), current: plan.current },
        // Grundlage des Einspeisewerts im Plan („niedrigster Einspeisewert …
        // (Börse + Marktprämie)“, eos-plan-summary.js): womit der Push an EOS
        // ihn für DIESEN Plan gebildet hat — zum Laufbeginn (generatedAt minus
        // Dauer des letzten Laufs, eosPlanFeedInBasis).
        priceBasis: eosPlanFeedInBasis(state.optimizer, getCfg(), Date.parse(plan.data?.generatedAt),
          Number(state.optimizer?.eosRun?.lastDurationS) * 1000),
        // Laufdauer der letzten erfolgreichen Läufe und — dauern sie im Mittel
        // über 10 min — ein Vorschlag (100 Generationen, Steuerzeitraum
        // „automatisch“; eos-run-hint.js). Nur ein Hinweis, nichts wird umgestellt.
        control,
        // Preisschwanz des letzten Pushs (1.0.11, eos-forecast-bridge
        // eosPriceTail): Quelle, Stand der Prognose, Vorausschau und — ohne
        // Prognose — seit wann sie fehlt.
        priceTail: publicPriceTail(state.optimizer?.eosPriceTail),
        run: eosRunStats(state.optimizer?.eosRun),
        runHint: eosSlowRunHint(state.optimizer?.eosRun, getCfg()),
        // Mit der Preisprognose Tage im Voraus planen (1.0.11): nur Hinweis
        // mit Laufzeit-Schätzung, nichts wird umgestellt.
        horizonHint: horizonHintFor({ state, cfg: getCfg(), priceOutlook: ctx.priceOutlook }),
        // OHMRAKEL42 (Beta): gesperrte Läufe mit Feldnamen und nicht abbildbare Werte.
        ...(isOhmState(state) ? { ohmNotice: ohmNotice(state) } : {}),
        eos: { status: status.status, push: status.push },
        remote: eosRemoteSummary(),
      });
    }

    // EOS-Rechendienst (Fernbetrieb): Diagnosepaket des letzten Laufs für den
    // Support herunterladen (nur wenn remote.debugBundle an war; der Dienst
    // löscht es nach 24 h).
    if (url.pathname === '/api/eos/remote/debug' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      if (!ctx.eosRemote?.fetchDebugBundle) return json(res, 404, { ok: false, error: 'eos_remote_off' });
      let b;
      try { b = await ctx.eosRemote.fetchDebugBundle(); } catch { b = null; }
      if (!b) return json(res, 404, { ok: false, error: 'no_debug_bundle' });
      const body = JSON.stringify(b, null, 2);
      const safeId = String(b.jobId).replace(/[^A-Za-z0-9_-]/g, '');
      res.writeHead(200, {
        'Content-Type': 'application/json; charset=utf-8',
        'Content-Disposition': `attachment; filename="eos-diagnose-${safeId}.json"`,
        'Cache-Control': 'no-store',
        'Content-Length': Buffer.byteLength(body),
      });
      res.end(body);
      return;
    }

    // Phase 21 (operator request 2026-05-23): EOS Konfigurations-Sync.
    // Liest die EOS-relevanten DVhub-Settings (Batterie, Standort, EMS-Mode)
    // und PUTet sie via /v1/config/* in die EOS-Instanz. Damit muss der
    // Operator die meisten EOS-Parameter nicht doppelt pflegen.
    if (url.pathname === '/api/eos/sync-from-dvhub' && req.method === 'POST') {
      const cfg = getCfg();
      // Fernbetrieb: es gibt kein EOS zum Beschreiben; der Abgleich
      // (eos-config-sync) geht ohnehin mit jedem Auftrag mit.
      if (resolveEosProxy(cfg).mode === 'remote') return json(res, 409, { ok: false, error: 'eos_remote_mode' });
      // OHMRAKEL42: Die Schreibweise unten verwirft OHM still oder lehnt sie ab,
      // und mode=OPTIMIZATION startete ungeprüfte Läufe. Dort gilt allein der
      // normale Abgleich mit der Übersetzung (eos-ohmrakel.js). Direkt nach dem
      // Start ist die Fassung noch unbekannt: erst feststellen. Ist EOS dann
      // nicht lesbar, nichts schreiben — es könnte OHMRAKEL42 sein.
      const flavor = typeof ctx.eosConfigSync?.detectFlavor === 'function' ? await ctx.eosConfigSync.detectFlavor() : undefined;
      if (flavor === null) return json(res, 503, { ok: false, error: 'eos_not_readable', detail: 'EOS antwortet nicht. Fassung unbekannt, nichts geschrieben.' });
      const syncOhm = async () => {
        if (typeof ctx.eosConfigSync?.sync !== 'function') return json(res, 503, { ok: false, error: 'eos_sync_unavailable' });
        ctx.eosConfigSync.invalidateSentConfig?.();
        const r = await ctx.eosConfigSync.sync();
        const results = {};
        for (const section of r.applied || []) results[section] = { ok: true };
        for (const [section, error] of Object.entries(r.errors || {})) results[section] = { ok: false, error };
        return json(res, r.ok ? 200 : 207, { ok: r.ok, results, ohmrakel42: true });
      };
      // Nur ein Teil der OHM-Merkmale: in keiner Form schreiben.
      const unclear = () => json(res, 409, { ok: false, error: 'eos_ohmrakel42_unclear', detail: EOS_OHM_UNCLEAR_REASON });
      if (flavor === EOS_FLAVOR.OHMRAKEL42_UNCLEAR) return unclear();
      if (isOhmState(state) || flavor === EOS_FLAVOR.OHMRAKEL42) return syncOhm();
      // Steht hinter der Adresse eines erkannten anderen EOS jetzt OHMRAKEL42,
      // verrät es schon die erste Antwort (EOS schickt seine ganze Config
      // zurück): dann nichts weiter in alter Form schreiben.
      let ohmAnswered = false;
      const sma = cfg.schedule?.smallMarketAutomation || {};
      const battCapKwh = resolvePlantBattery(cfg).capacityKwh ?? (Number(sma.batteryCapacityKwh) || null);
      // NB: sma.minSocPct is deliberately NOT used here — EOS min_soc uses the
      // live Victron BMS floor (see min_soc_percentage below).
      const effPct = Number(sma.inverterEfficiencyPct ?? 90);
      const maxChargeW = Number(cfg.optimizer?.maxChargeW ?? 5000);
      const lat = Number(sma.location?.latitude);
      const lon = Number(sma.location?.longitude);
      const curSoc = Number(state.victron?.soc);
      const eosBase = cfg.optimizer?.eosProxy?.url || 'http://localhost:8503';

      async function putEos(path, value) {
        if (ohmAnswered) return { ok: false, error: 'eos_ohmrakel42' };
        try {
          const resp = await fetch(`${eosBase}/v1/config${path}`, {
            method: 'PUT',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify(value)
          });
          if (!resp.ok) {
            const body = await resp.text().catch(() => '');
            return { ok: false, status: resp.status, body: body.slice(0, 200) };
          }
          if (isOhmrakel42Answer(await resp.json().catch(() => null))) ohmAnswered = true;
          return { ok: true };
        } catch (e) {
          return { ok: false, error: e.message };
        }
      }

      const results = {};
      if (Number.isFinite(lat)) results.latitude = await putEos('/general/latitude', lat);
      if (Number.isFinite(lon)) results.longitude = await putEos('/general/longitude', lon);
      if (battCapKwh && battCapKwh > 0) {
        const battery = {
          // MUST be 'battery1' to match the inverter's battery_id (set from
          // EOS.config.json / eos-config-sync.js BATTERY_DEVICE_ID). A divergent
          // id (was 'dvhub_battery') leaves inverter1.battery_id='battery1'
          // dangling → EOS aborts every optimization with
          // "Battery ID mismatch - battery1 is configured; got dvhub_battery".
          device_id: 'battery1',
          capacity_wh: Math.round(battCapKwh * 1000),
          charging_efficiency: Math.max(0.5, Math.min(1, effPct / 100)),
          discharging_efficiency: Math.max(0.5, Math.min(1, effPct / 100)),
          max_charge_power_w: Math.round(Math.abs(maxChargeW)),
          // EOS min_soc = DVhub's hard floor (live Victron BMS minSocPct, def 5),
          // matching eos-config-sync.js. NOT sma.minSocPct (30) — that would make
          // EOS import from grid to hold 30% overnight instead of riding the
          // battery down and refilling via PV (operator request 2026-05-29).
          min_soc_percentage: Math.round(resolveEosMinSocPct(state.victron?.minSocPct, cfg.optimizer?.hardFloorSocPct)),
          max_soc_percentage: 100,
          initial_soc_percentage: Number.isFinite(curSoc) ? Math.round(curSoc) : 50
        };
        results.batteries = await putEos('/devices/batteries', [battery]);
        results.max_batteries = await putEos('/devices/max_batteries', 1);
      }
      // EV optimization is opt-in (cfg.optimizer.eosOptimizeEv, default OFF) —
      // mirrors eos-config-sync.js. OFF → EOS does not schedule EV charging from
      // grid; the EV load is already in the LoadImport forecast.
      const optimizeEv = cfg.optimizer?.eosOptimizeEv === true;
      if (optimizeEv) {
        results.electric_vehicles = await putEos('/devices/electric_vehicles', [{
          device_id: 'ev11',
          capacity_wh: Number(cfg.optimizer?.evCapacityWh) || 50000,
          charging_efficiency: 0.88,
          discharging_efficiency: 0.88,
          max_charge_power_w: effectiveEvMaxChargeW(cfg),
          min_charge_power_w: 50,
          charge_rates: [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0],
          min_soc_percentage: Number.isFinite(Number(cfg.optimizer?.evMinSocPct)) ? Number(cfg.optimizer.evMinSocPct) : 70,
          max_soc_percentage: 100,
        }]);
        results.max_electric_vehicles = await putEos('/devices/max_electric_vehicles', 1);
      } else {
        results.max_electric_vehicles = await putEos('/devices/max_electric_vehicles', 0);
        results.electric_vehicles = await putEos('/devices/electric_vehicles', []);
      }
      // Provider-Konfiguration: EOS soll die Werte verwenden, die unser
      // EOS-Adapter via PUT /v1/prediction/import/* schon regelmäßig pusht.
      // Ohne das stehen die provider auf null und EOS hat keine Daten-Quelle.
      results.pv_provider    = await putEos('/pvforecast/provider', 'PVForecastImport');
      results.load_provider  = await putEos('/load/provider',       'LoadImport');
      results.price_provider = await putEos('/elecprice/provider',  'ElecPriceImport');

      // EMS Mode: schalte automatische Optimierung scharf.
      results.ems_mode = await putEos('/ems/mode', 'OPTIMIZATION');
      if (ohmAnswered) {
        const now = await ctx.eosConfigSync?.detectFlavor?.({ fresh: true });
        return now === EOS_FLAVOR.OHMRAKEL42_UNCLEAR ? unclear() : syncOhm();
      }

      const allOk = Object.values(results).every((r) => r && r.ok);
      pushLog('eos_sync_from_dvhub', { ok: allOk, fields: Object.keys(results) });
      return json(res, allOk ? 200 : 207, { ok: allOk, results });
    }

    // EMHASS -- Messwerte + Preise abrufen
    if (url.pathname === '/api/integration/emhass' && req.method === 'GET') return json(res, 200, emhassState());

    if (url.pathname === '/api/log' && req.method === 'GET') {
      const limit = resolveLogLimit(url.searchParams.get('limit'));
      // Plan 09-06 (D-09): every row includes a level field. Entries created
      // before this plan landed (pre-restart) carry no level — default 'info'
      // so the UI dropdown filter (Plan 09-06 Task 4) renders consistently.
      const rows = state.log.slice(-limit).map((entry) => ({
        ...entry,
        level: entry.level || 'info',
      }));
      return json(res, 200, { rows });
    }

    // T-0113 Tier 1: redacted diagnostic support bundle (normal LAN-trust auth,
    // see BEARER_REQUIRED_ENDPOINTS). Collects ALLOWLISTED live sources only
    // (never a raw FS dump) and hands them to buildSupportBundle() which applies
    // redactConfig() + scrubDeep(). Operator pulls one shareable JSON.
    //   ?sinceHours=<n>  optional time window   ?maxEntries=<n>  optional cap
    if (url.pathname === '/api/support/bundle' && req.method === 'GET') {
      const actor = actorContext(req);
      try {
        const opts = {};
        const sinceHours = Number(url.searchParams.get('sinceHours'));
        if (Number.isFinite(sinceHours) && sinceHours > 0) opts.sinceMs = sinceHours * 3600 * 1000;
        const maxEntries = Number(url.searchParams.get('maxEntries'));
        if (Number.isFinite(maxEntries) && maxEntries > 0) {
          opts.maxLogEntries = maxEntries;
          opts.maxAuditEntries = maxEntries;
        }

        // audit/control events (durable) — optional, only if telemetry store present
        let auditEntries = [];
        try {
          if (ctx.telemetryStore?.listControlEvents) {
            const r = await ctx.telemetryStore.listControlEvents({ limit: opts.maxAuditEntries || 1000 });
            auditEntries = Array.isArray(r) ? r : (r?.rows || []);
          }
        } catch { /* audit is best-effort; the in-memory ring is the primary source */ }

        // systemd active-state (best-effort)
        let serviceActive = null;
        try {
          if (ctx.getServiceActionsEnabled?.()) {
            const r = await ctx.runServiceCommand(['is-active', ctx.getServiceName()]);
            serviceActive = (r?.stdout || r?.output || '').toString().trim() || null;
          }
        } catch { /* ignore */ }

        const rawCfg = ctx.getRawCfg?.() || {};
        const loaded = ctx.getLoadedConfig?.() || {};
        const bundle = buildSupportBundle({
          version: ctx.getAppVersion?.() ?? null,
          system: {
            node: process.version,
            platform: process.platform,
            arch: process.arch,
            uptimeSec: Math.round(process.uptime()),
            serviceActive,
            transport: ctx.getTransportType?.() ?? null,
          },
          migrations: { configSchemaVersion: rawCfg?.configSchemaVersion ?? null },
          logRing: state.log,
          auditEntries,
          config: rawCfg,
          health: {
            configValid: !!(loaded.exists && loaded.valid),
            needsSetup: !!loaded.needsSetup,
            telemetryEnabled: !!getCfg().telemetry?.enabled,
            telemetryOk: !!state.telemetry?.ok,
          },
        }, opts);

        pushLog('support_bundle_generated', {
          logs: bundle.meta.counts.logs,
          audit: bundle.meta.counts.audit,
          window: bundle.meta.window.sinceMs,
        }, actor);

        const fn = supportBundleFilename(bundle.meta.generatedAt, bundle.meta.dvhubVersion);
        res.writeHead(200, {
          'Content-Type': 'application/json; charset=utf-8',
          'Content-Disposition': `attachment; filename="${fn}"`,
          'Cache-Control': 'no-store',
        });
        return res.end(JSON.stringify(bundle, null, 2));
      } catch (e) {
        pushLog('support_bundle_error', { error: e.message }, actor);
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // T-0113 Tier 3: customer-controlled reverse-SSH support tunnel.
    //   GET  /api/support/tunnel/status  — transparency: open?, ttl, relay,
    //        appliance key fingerprint, provisioned?, local-support-user on/off.
    //   POST /api/support/tunnel/open    — { ttlMin? } opens an auto-closing tunnel.
    //   POST /api/support/tunnel/close   — Kill switch.
    // NOT in BEARER_REQUIRED_ENDPOINTS by design: open/close are LAN-trusted
    // actions — the customer clicks the button from their own WLAN, the same trust
    // boundary the rest of DVhub uses. Without an OPEN tunnel the box sits behind
    // NAT and is unreachable; the deposited support key alone grants nothing.
    //
    // Review 2026-06-10 (B7, Christin-Entscheid): POST /open additionally requires
    // the one-time uiToken from GET /status (CSRF-nonce — a cross-origin page in
    // the customer's browser cannot READ the status response, so blind CSRF/
    // DNS-rebinding POSTs cannot supply it; the own UI passes it invisibly).
    // A valid Bearer token bypasses the nonce so scripted/support flows keep
    // working. /close stays nonce-free BY DESIGN: the kill switch is privilege-
    // REDUCING and must never be blockable by a stale nonce.
    if (url.pathname === '/api/support/tunnel/status' && req.method === 'GET') {
      if (!ctx.supportTunnel) return json(res, 503, { ok: false, error: 'support_tunnel_unavailable' });
      return json(res, 200, { ok: true, ...ctx.supportTunnel.status() });
    }
    if (url.pathname === '/api/support/tunnel/open' && req.method === 'POST') {
      if (!ctx.supportTunnel) return json(res, 503, { ok: false, error: 'support_tunnel_unavailable' });
      const actor = actorContext(req);
      // Strix T-0001: öffnen/verlängern entscheidet der Kunde, nicht der
      // Support über den offenen Tunnel. Schließen bleibt erlaubt.
      // Einwilligung „fernzugang“ in services/support-tunnel-policy.js.
      if (isSupportTunnelRequest(req) && isSupportTunnelConsentAction('support_tunnel_open')) {
        req.resume?.();
        pushLog('support_tunnel_self_extend_denied', {}, actor);
        return json(res, 403, { ok: false, error: 'support_tunnel_self_extend', detail: 'Über den Support-Tunnel lässt er sich nicht öffnen oder verlängern — das macht der Kunde.' });
      }
      const body = await readJsonBody(req, res);
      if (body === null) return; // readJsonBody already sent 400/413
      const hasValidBearer = (() => {
        const expectedTok = getCfg().apiToken;
        if (typeof expectedTok !== 'string' || expectedTok.length === 0) return false;
        const m = /^Bearer\s+(.+)$/i.exec(String(req.headers?.authorization || ''));
        if (!m) return false;
        const got = Buffer.from(m[1]);
        const want = Buffer.from(expectedTok);
        return got.length === want.length && crypto.timingSafeEqual(got, want);
      })();
      if (!hasValidBearer && !ctx.supportTunnel.consumeUiToken?.(body?.uiToken)) {
        return json(res, 403, {
          ok: false,
          error: 'ui_token_required',
          detail: 'Sicherheits-Token fehlt oder abgelaufen — Status neu laden und erneut öffnen.'
        });
      }
      // M6 (Feld 16.11.): die im Portal gewählte Dauer wurde im Feld nicht übernommen (Tunnel kam mit 60 min). Die
      // Box akzeptiert die Dauer robust unter mehreren Feldnamen (ttlMin/durationMin/minutes/ttl), damit ein
      // abweichender Portal-Feldname sie nicht verliert; welcher Wert ankam, protokolliert support_tunnel_opened.
      const ttlRaw = Number(body?.ttlMin ?? body?.durationMin ?? body?.minutes ?? body?.ttl);
      const r = await ctx.supportTunnel.open({ ttlMin: Number.isFinite(ttlRaw) ? ttlRaw : undefined }, actor);
      // not_provisioned / misconfigured / spawn_failed -> 409 (caller can't open yet)
      return json(res, r.ok ? 200 : 409, r);
    }
    if (url.pathname === '/api/support/tunnel/close' && req.method === 'POST') {
      if (!ctx.supportTunnel) return json(res, 503, { ok: false, error: 'support_tunnel_unavailable' });
      const actor = actorContext(req);
      return json(res, 200, await ctx.supportTunnel.close(actor));
    }

    // Plan 08-07 Task 3: frontend error reporting endpoint. The browser POSTs
    // window.onerror / unhandledrejection / per-widget catch payloads here so
    // operator-visible logs show frontend crashes too. Auth-required (handled by
    // checkAuth above for any non-LAN-safe /api/ path).
    if (url.pathname === '/api/log' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!body || typeof body !== 'object') {
        return json(res, 400, { ok: false, error: 'json_body_required' });
      }
      const level = String(body.level || 'error').slice(0, 16);
      const source = String(body.source || 'frontend').slice(0, 32);
      // Cap free-form fields to keep the in-memory ring buffer bounded.
      const message = typeof body.message === 'string' ? body.message.slice(0, 500) : null;
      const reason = typeof body.reason === 'string' ? body.reason.slice(0, 500) : null;
      const stack = typeof body.stack === 'string' ? body.stack.slice(0, 4000) : null;
      // Plan 09-06 (D-09): map the frontend-reported level into pushLog's level
      // shorthand so the UI dropdown filter (Task 4) sees the same value the
      // browser sent. Unknown levels (e.g., 'critical' from a future client) are
      // coerced to 'error' so the audit_log severity CHECK passes — Phase 8.1
      // migration 015 only allows debug/info/warn/error/critical.
      const NORMALISED_LEVELS = new Set(['debug', 'info', 'warn', 'error']);
      const pushLevel = NORMALISED_LEVELS.has(level) ? level : 'error';
      // H-5: build the audit event name from the normalized, allowlisted level —
      // never the raw, attacker-controlled body.level (caps event_type cardinality
      // and stops audit-log pollution from arbitrary client-supplied strings).
      pushLog(`frontend_${pushLevel}`, {
        source,
        page: typeof body.page === 'string' ? body.page.slice(0, 200) : null,
        type: typeof body.type === 'string' ? body.type.slice(0, 64) : null,
        widget: typeof body.widget === 'string' ? body.widget.slice(0, 64) : null,
        message,
        reason,
        filename: typeof body.filename === 'string' ? body.filename.slice(0, 200) : null,
        lineno: Number.isFinite(body.lineno) ? body.lineno : null,
        colno: Number.isFinite(body.colno) ? body.colno : null,
        stack
      }, pushLevel);
      return json(res, 200, { ok: true });
    }

    // Persistent DV signal log from database
    if (url.pathname === '/api/log/dv-signals' && req.method === 'GET') {
      if (!ctx.telemetryStore?.listControlEvents) return json(res, 503, { ok: false, error: 'telemetry store not available' });
      // M-3 (Plan 16-03): clamp `limit` to 1..2000 — an unbounded limit lets a
      // caller drag the store into an arbitrarily large scan (T-16-09 DoS).
      const limit = Math.min(2000, Math.max(1, Number(url.searchParams.get('limit')) || 200));
      const eventType = url.searchParams.get('type') || null;
      try {
        const rows = await ctx.telemetryStore.listControlEvents({ limit, eventType });
        return json(res, 200, { ok: true, rows, total: rows.length });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- Telemetry Series Query API ---
    if (url.pathname === '/api/telemetry/series' && req.method === 'GET') {
      if (!ctx.telemetryStore?.querySeries) return json(res, 503, { ok: false, error: 'telemetry store not available' });
      const keys = (url.searchParams.get('keys') || 'battery_soc_pct').split(',').map(k => k.trim()).filter(Boolean);
      // M-5 (Plan 16-03): cap the key count before the DoS slot-guard — each
      // key multiplies the scan, so an unbounded key list defeats the slot cap.
      if (keys.length > 50) return json(res, 400, { ok: false, error: 'too_many_keys' });
      const now = new Date();
      // M-4 (Plan 16-03): validate start/end with parseIsoOrNull — its
      // tri-state contract (null=absent, false=garbage, ISO=valid) matches
      // /api/history/raw. Without this an unparseable timestamp slips past
      // the DoS slot-guard (which treats unparseable as 0).
      const startRaw = parseIsoOrNull(url.searchParams.get('start'));
      const endRaw = parseIsoOrNull(url.searchParams.get('end'));
      if (startRaw === false || endRaw === false) {
        return json(res, 400, { ok: false, error: 'invalid_timestamp' });
      }
      const start = startRaw || new Date(now.getFullYear(), now.getMonth(), now.getDate()).toISOString();
      const end = endRaw || new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).toISOString();
      const maxRes = Number(url.searchParams.get('maxResolution')) || 900;
      // Plan 08-04 Task 1 Step 7: bound total slot scan. Without this an
      // attacker could pass start=0&end=now&step=1 across many keys and drag
      // the Pi into a multi-minute DB scan, starving foreground traffic.
      // maxRes is in SECONDS (maxResolution=900 -> 15 min buckets).
      const startMs = Date.parse(start);
      const endMs = Date.parse(end);
      const streamed = !!ctx.telemetryStore.iterateSeriesBuckets && STREAM_BUCKET_SECONDS.has(maxRes);
      // Fenster, auf das die Antwort zusammengefasst wird (H-0003): gestreamt
      // = maxRes, sonst min(maxRes, 900) — das gibt querySeries als bucketSec.
      const bucketSec = streamed ? maxRes : Math.min(900, Math.max(1, Math.round(Number(maxRes))));
      const stepMs = Math.max(1, bucketSec) * 1000;
      const limit = streamed ? MAX_TELEMETRY_SCAN_SLOTS : MAX_TELEMETRY_SERIES_ROWS;
      const totalSlots = Math.ceil(((Number.isFinite(endMs) ? endMs : 0) - (Number.isFinite(startMs) ? startMs : 0)) / stepMs) * (keys.length || 1);
      if (!Number.isFinite(totalSlots) || totalSlots < 0 || totalSlots > limit) {
        return json(res, 400, {
          ok: false,
          error: 'scan_too_large',
          limit,
          requested: Number.isFinite(totalSlots) ? totalSlots : null
        });
      }
      // Feine Auflösungen (Explorer 5 s … 5 min) werden in der DB gebündelt
      // und in Zeitfenstern gestreamt — der Speicher hängt dann nicht mehr an
      // der Länge des Zeitraums (7 Tage × 5 s lief vorher in „heap out of
      // memory“). Grobe Abfragen behalten das bisherige Verhalten.
      if (streamed) {
        await seriesQueue.run({ req, res }, () => streamTelemetrySeries(req, res, { keys, start, end, bucketSec: maxRes }));
        return;
      }
      try {
        const rows = await seriesFlatQueue.run({ req, res }, () => ctx.telemetryStore.querySeries({ seriesKeys: keys, start, end, maxResolution: maxRes, bucketSec }));
        if (rows === HEAVY_SKIPPED) return; // Client schon weg
        return json(res, 200, { ok: true, keys, start, end, total: rows.length, data: rows });
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- /api/eeg/extension — §51a lifetime Förder-Verlängerung (T-0004) ---
    // Counts negative-price quarter-hours from the LOCAL spot-price history
    // since plant commissioning and converts them per the statutory §51a
    // Abs. 2 mechanics (×0.5 → Volllastviertelstunden → month table). The
    // count is market-wide (price < 0), NOT export-conditioned — §51a Abs. 3
    // has the exchanges report the count centrally for all affected plants.
    if (url.pathname === '/api/eeg/extension' && req.method === 'GET') {
      if (!ctx.telemetryStore?.querySeries) return json(res, 503, { ok: false, error: 'telemetry store not available' });
      const cfg = getCfg();
      const plants = Array.isArray(cfg.userEnergyPricing?.pvPlants) ? cfg.userEnergyPricing.pvPlants : [];
      const commissioned = plants
        .map((p) => (typeof p?.commissionedAt === 'string' ? p.commissionedAt : ''))
        .filter((d) => /^\d{4}-\d{2}-\d{2}/.test(d))
        .sort();
      const earliest = commissioned[0] || null;
      const totalKwp = premiumPlantsKwp(plants);
      // Datum oder (bestätigte) Größe geändert → neu rechnen, nicht bis zu 15 min alt anzeigen.
      const cacheKey = `${earliest}|${totalKwp}`;
      const cached = eegExtensionCache.payload;
      if (cached && eegExtensionCache.key === cacheKey && (Date.now() - eegExtensionCache.at) < EEG_EXTENSION_CACHE_MS) {
        return json(res, 200, { ...cached, cached: true });
      }
      try {
        const rule = getEegNegativePriceRule({ commissionedAt: earliest, kwp: totalKwp });

        if (!earliest || rule.rule === 'none') {
          const payload = {
            ok: true, applicable: false, rule: rule.rule,
            reason: earliest ? (rule.description || 'Anlage nicht §51-betroffen') : 'Kein Inbetriebnahmedatum konfiguriert (Einstellungen → Meine Anlage → PV-Anlage → Inbetriebnahme)',
            commissionedAt: earliest
          };
          eegExtensionCache.payload = payload;
          eegExtensionCache.at = Date.now();
          eegExtensionCache.key = cacheKey;
          return json(res, 200, payload);
        }

        if (rule.rule !== '15min') {
          // Bestandsanlage unter Stunden-Regeln: §51a Abs. 1 path (days, no
          // 0.5 factor / month table). The per-view counter on the history
          // page already applies the correct hour-block rule; a lifetime
          // counter for hour rules follows in a later iteration.
          const payload = {
            ok: true, applicable: false, rule: rule.rule,
            reason: `Bestandsanlage (${rule.description || rule.rule}) — der Lebenszeit-Zähler unterstützt aktuell die 15-min-Regel (Inbetriebnahme ab 25.02.2025).`,
            commissionedAt: earliest
          };
          eegExtensionCache.payload = payload;
          eegExtensionCache.at = Date.now();
          eegExtensionCache.key = cacheKey;
          return json(res, 200, payload);
        }

        const startIso = new Date(`${earliest.slice(0, 10)}T00:00:00Z`).toISOString();
        // The live EPEX ingest writes the series as 'price_ct_kwh';
        // 'spot_price_ct_kwh' is the migration-019 catalogue name kept as a
        // fallback. Query both, prefer the populated live key (verified on
        // prod 2026-06-13: price_ct_kwh has the data, spot_* is empty).
        // maxResolution 3600: prod stores some windows hourly (observed since
        // 2026-03-26) — countNegativeQuarterSlots weighs those ×4. In overlap
        // windows querySeries' 15-min bucket dedup prefers the finer row.
        const allRows = await ctx.telemetryStore.querySeries({
          seriesKeys: ['price_ct_kwh', 'spot_price_ct_kwh'],
          start: startIso,
          end: new Date().toISOString(),
          maxResolution: 3600
        });
        const liveRows = allRows.filter((r) => r.key === 'price_ct_kwh');
        const rows = liveRows.length ? liveRows : allRows.filter((r) => r.key === 'spot_price_ct_kwh');
        const { count, firstTs, lastTs } = countNegativeQuarterSlots(rows);
        const vlvs = vollastViertelstunden(count);
        const ext = extensionFromVollast(vlvs);
        const payload = {
          ok: true,
          applicable: true,
          rule: rule.rule,
          commissionedAt: earliest,
          negQuarterSlots: count,
          vollastViertelstunden: vlvs,
          extension: ext,
          // Honest data-coverage note: the local price history may start
          // after commissioning (DVhub install date / backfill depth).
          coverage: { firstPriceTs: firstTs, lastPriceTs: lastTs, priceRows: rows.length },
          generatedAt: new Date().toISOString()
        };
        eegExtensionCache.payload = payload;
        eegExtensionCache.at = Date.now();
        eegExtensionCache.key = cacheKey;
        return json(res, 200, payload);
      } catch (e) {
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- /api/history/raw — JSON pagination over timeseries_samples ---
    // Phase 09.2 D-11..D-16. Bearer required from any source — D-15: this
    // endpoint is NOT in LAN_SAFE_ENDPOINTS (raw telemetry exposes operational
    // topology + last-sample timestamps; LAN-bypass would defeat the purpose).
    // checkAuth has already run above (handleRequest line ~1390 gates every
    // /api/* path that isn't LAN-safe). Parameterized SQL throughout — no
    // string concat with user input. Server-side cap 10000 on limit (T-09.2-
    // DOS-MEM). 60s LRU cache keyed by normalized params (D-14, cap 100).
    // ORDER BY ts_utc DESC + time-range WHERE so TimescaleDB chunk-pruning
    // bounds disk read (D-16). Cursor pagination is "go further back in time"
    // via `s.ts_utc < $cursor` — chunk-aligned (Pitfall 5 alternative chosen).
    if (url.pathname === '/api/history/raw' && req.method === 'GET') {
      if (!ctx.db) {
        return json(res, 503, { ok: false, error: 'db not available' });
      }

      // Parse + validate query params
      const sources = parseCsv(url.searchParams.get('sources') || '');
      const signals = parseCsv(url.searchParams.get('signals') || '');
      const from = parseIsoOrNull(url.searchParams.get('from'));
      const to = parseIsoOrNull(url.searchParams.get('to'));
      if (from === false || to === false) {
        return json(res, 400, { ok: false, error: 'invalid from/to timestamp (expect ISO 8601)' });
      }
      // Default limit when omitted is 1000. Note: `Number(null)` is 0 (not
      // NaN), so we check the raw string presence first instead of relying on
      // Number.isFinite to distinguish "param missing" from "param is zero".
      const limitParamRaw = url.searchParams.get('limit');
      const limitNum = limitParamRaw == null ? 1000 : Number(limitParamRaw);
      const limit = Math.min(
        10000,
        Math.max(1, Number.isFinite(limitNum) ? Math.floor(limitNum) : 1000)
      );
      const cursor = parseIsoOrNull(url.searchParams.get('cursor'));
      if (cursor === false) {
        return json(res, 400, { ok: false, error: 'invalid cursor timestamp (expect ISO 8601)' });
      }

      // Cache check (D-14). Normalized key collapses parameter aliases
      // (sorted arrays) so two callers with the same logical query share the
      // same payload. LRU position refreshed on hit (delete + reinsert).
      const cacheKey = normalizedRawCacheKey({ sources, signals, from, to, limit, cursor });
      const now = Date.now();
      const cached = rawHistoryCache.get(cacheKey);
      if (cached && cached.expiresAt > now) {
        rawHistoryCache.delete(cacheKey);
        rawHistoryCache.set(cacheKey, cached);
        return json(res, 200, cached.payload);
      }

      // Build parameterized SQL — every user-controllable value bound via $N.
      // ANY($N::text[]) for sources/signals so injection payloads land as
      // single text array elements, never as SQL syntax. No string concat
      // with caller input anywhere in the builder (T-09.2-INJ).
      const params = [];
      let p = 0;
      const parts = [];
      parts.push(`SELECT s.ts_utc, s.series_key, s.value_num, s.unit FROM ${fineFrom('s')}`);
      if (sources.length) {
        parts.push('JOIN series_metadata m ON s.series_key = m.series_key');
        parts.push(`WHERE m.source = ANY($${++p}::text[])`);
        params.push(sources);
      } else {
        parts.push('WHERE 1 = 1');
      }
      if (signals.length) {
        parts.push(`AND s.series_key = ANY($${++p}::text[])`);
        params.push(signals);
      }
      if (from) {
        parts.push(`AND s.ts_utc >= $${++p}::timestamptz`);
        params.push(from);
      }
      if (to) {
        parts.push(`AND s.ts_utc < $${++p}::timestamptz`);
        params.push(to);
      }
      if (cursor) {
        // Pagination cursor: walk further back in time. Strict-< guarantees
        // no duplicate row at the page boundary (Pitfall 5 alternative —
        // boundary timestamp belongs to exactly one page).
        parts.push(`AND s.ts_utc < $${++p}::timestamptz`);
        params.push(cursor);
      }
      // ORDER BY + LIMIT in one trailing clause so TimescaleDB chunk-pruning
      // sees the time-range WHERE + DESC ordering and plans a chunk-bounded
      // index scan (D-16). Without this hint the planner falls back to a
      // full-hypertable scan on wide queries. Fetch limit+1 so we can detect
      // whether more rows exist beyond this page (next_cursor population).
      parts.push('ORDER BY s.ts_utc DESC');
      parts.push(`LIMIT $${p + 1}`);
      params.push(limit + 1);

      const t0 = Date.now();
      try {
        const r = await ctx.db.query(parts.join(' '), params);
        const hasMore = r.rows.length > limit;
        const rawRows = hasMore ? r.rows.slice(0, limit) : r.rows;
        const rows = rawRows.map((row) => [
          row.ts_utc instanceof Date ? row.ts_utc.toISOString() : String(row.ts_utc),
          row.series_key,
          row.value_num != null ? Number(row.value_num) : null,
          row.unit || null,
        ]);
        const nextCursor = hasMore && rows.length ? rows[rows.length - 1][0] : null;
        const payload = {
          ok: true,
          rows,
          next_cursor: nextCursor,
          total: rows.length,
          query_ms: Date.now() - t0,
        };
        // Cache write + FIFO eviction at cap (D-14). Map.keys().next().value
        // returns the oldest insertion since Map preserves insertion order.
        rawHistoryCache.set(cacheKey, { payload, expiresAt: now + RAW_CACHE_TTL_MS });
        while (rawHistoryCache.size > RAW_CACHE_CAP) {
          const firstKey = rawHistoryCache.keys().next().value;
          rawHistoryCache.delete(firstKey);
        }
        return json(res, 200, payload);
      } catch (e) {
        pushLog('history_raw_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    // --- /api/history/raw/export.csv — streaming CSV export (Phase 09.2 D-12) ---
    // LAN-safe (D-15 reverted 2026-05-15: appliance has no token UI in browser);
    // /api/history/raw/export.csv is in BEARER_REQUIRED_ENDPOINTS so checkAuth
    // (already invoked above) enforces the gate even on LAN.
    //
    // Streams a UTF-8-BOM CSV with semicolon separator (German Excel locale)
    // over Transfer-Encoding: chunked. Reuses the same parameterized SQL
    // shape as /api/history/raw above, MINUS the cache (streaming responses
    // aren't cacheable) and MINUS the LIMIT cap (export the full range).
    //
    // Memory bound: pg.Cursor reads pages of 500 rows; we never materialise
    // the full result set. Connection bound: req.on('close') and res.on('close')
    // both abort the cursor and release the pool client (T-09.2-DOS-CONN).
    if (url.pathname === '/api/history/raw/export.csv' && req.method === 'GET') {
      if (!ctx.db) {
        return json(res, 503, { ok: false, error: 'db not available' });
      }

      // Re-use the same parsers as /api/history/raw above.
      const sources = parseCsv(url.searchParams.get('sources') || '');
      const signals = parseCsv(url.searchParams.get('signals') || '');
      const from = parseIsoOrNull(url.searchParams.get('from'));
      const to = parseIsoOrNull(url.searchParams.get('to'));
      if (from === false || to === false) {
        return json(res, 400, { ok: false, error: 'invalid from/to timestamp (expect ISO 8601)' });
      }
      const cursorParam = parseIsoOrNull(url.searchParams.get('cursor'));
      if (cursorParam === false) {
        return json(res, 400, { ok: false, error: 'invalid cursor timestamp (expect ISO 8601)' });
      }

      // Build parameterized SQL — same shape as /api/history/raw above, no LIMIT.
      // Every user-controllable value bound via $N. ANY($N::text[]) for arrays
      // so injection payloads land as text-array elements, never as SQL syntax
      // (T-09.2-INJ).
      const params = [];
      let p = 0;
      const parts = [];
      parts.push(`SELECT s.ts_utc, s.series_key, s.value_num, s.unit FROM ${fineFrom('s')}`);
      if (sources.length) {
        parts.push('JOIN series_metadata m ON s.series_key = m.series_key');
        parts.push(`WHERE m.source = ANY($${++p}::text[])`);
        params.push(sources);
      } else {
        parts.push('WHERE 1 = 1');
      }
      if (signals.length) {
        parts.push(`AND s.series_key = ANY($${++p}::text[])`);
        params.push(signals);
      }
      if (from) {
        parts.push(`AND s.ts_utc >= $${++p}::timestamptz`);
        params.push(from);
      }
      if (to) {
        parts.push(`AND s.ts_utc < $${++p}::timestamptz`);
        params.push(to);
      }
      if (cursorParam) {
        parts.push(`AND s.ts_utc < $${p + 1}::timestamptz`);
        params.push(cursorParam);
      }
      // ORDER BY ts_utc DESC keeps TimescaleDB chunk-pruning efficient even
      // without an explicit LIMIT (D-16). The time-range WHERE bounds disk read.
      parts.push('ORDER BY s.ts_utc DESC');
      const sql = parts.join(' ');

      // Server-derived filename — NEVER echo client input (V12 ASVS / T-09.2-
      // FILENAME-INJ). The `?filename=...` query param is intentionally not
      // read anywhere in this handler.
      const filename = `dvhub-export-${exportDateStamp(ctx.getCfg?.()?.schedule?.timezone)}.csv`;

      let dbClient = null;
      let pgCursor = null;
      let aborted = false;
      let cleaned = false;

      function cleanup() {
        if (cleaned) return;
        cleaned = true;
        if (pgCursor && typeof pgCursor.close === 'function') {
          try { pgCursor.close(() => {}); } catch { /* swallow — already closing */ }
        }
        if (dbClient && typeof dbClient.release === 'function') {
          try { dbClient.release(); } catch { /* swallow — already released */ }
        }
      }

      // H-6 (Plan 16-03): connect BEFORE res.writeHead so a failed connection
      // yields a real 503 JSON error. The `!ctx.db` pre-check above only covers
      // a MISSING pool — a pool whose connect() rejects (DB down, pool drained)
      // would otherwise flush a 200 header and a BOM-only body, mis-signalling
      // a "successful" empty export to the client.
      try {
        dbClient = await ctx.db.connect();
      } catch (e) {
        pushLog('history_raw_csv_error', { error: e.message, stage: 'connect' });
        return json(res, 503, { ok: false, error: 'db_unavailable' });
      }

      res.writeHead(200, {
        ...SECURITY_HEADERS,
        'Content-Type': 'text/csv; charset=utf-8',
        'Content-Disposition': `attachment; filename="${filename}"`,
        'Transfer-Encoding': 'chunked',
        'Cache-Control': 'no-store',
      });
      // UTF-8 BOM (U+FEFF) — Excel autodetects UTF-8 from this byte sequence
      // and renders the German umlauts + the semicolon separator natively.
      res.write('﻿');
      res.write('ts_utc;series_key;value;unit\n');

      // Both req.on('close') and res.on('close') — different runtimes emit
      // close on different sockets; we register both for defence-in-depth.
      // A single cleanup() is idempotent.
      req.on('close', () => { aborted = true; cleanup(); });
      res.on('close', () => { aborted = true; cleanup(); });

      try {
        pgCursor = dbClient.query(new Cursor(sql, params));

        function readNext() {
          if (aborted) {
            cleanup();
            return;
          }
          pgCursor.read(500, (err, rows) => {
            if (err) {
              pushLog('history_raw_csv_error', { error: err.message });
              cleanup();
              try { res.end(); } catch { /* res already ended */ }
              return;
            }
            if (!rows.length) {
              cleanup();
              try { res.end(); } catch { /* res already ended */ }
              return;
            }
            for (const row of rows) {
              if (aborted) break;
              const cells = [
                row.ts_utc instanceof Date ? row.ts_utc.toISOString() : String(row.ts_utc),
                csvCell(row.series_key),
                row.value_num != null ? Number(row.value_num).toFixed(6) : '',
                csvCell(row.unit || ''),
              ];
              res.write(cells.join(';') + '\n');
            }
            if (aborted) {
              cleanup();
              return;
            }
            // Schedule the next read so we don't blow the call stack on
            // very large exports (5000+ rows = 10+ recursive callbacks).
            setImmediate(readNext);
          });
        }

        readNext();
      } catch (e) {
        pushLog('history_raw_csv_error', { error: e.message });
        cleanup();
        try { res.end(); } catch { /* res already ended */ }
      }
      return;
    }

    // --- /api/history/raw/export.parquet — streaming Parquet export (Phase 09.2 D-13/D-24 revised) ---
    // LAN-safe (D-15 reverted 2026-05-15: appliance has no token UI in browser);
    // /api/history/raw/export.parquet is in BEARER_REQUIRED_ENDPOINTS so checkAuth
    // (already invoked above) enforces the gate even on LAN.
    //
    // Streams a Parquet binary file over Transfer-Encoding: chunked. Reuses the
    // same parameterized SQL builder shape as /api/history/raw and the CSV
    // export above, MINUS the cache (binary streaming is not cacheable) and
    // MINUS the LIMIT cap (export the full range). The PARQUET_SCHEMA is locked
    // at module scope (4 columns: ts_utc, series_key, value, unit).
    //
    // Memory bound: pg.Cursor reads pages of 500 rows; ParquetWriter.appendRow
    // writes each row immediately; we never materialise the full result set.
    // Connection bound: req.on('close') and res.on('close') both abort the
    // cursor and release the pool client (T-09.2-DOS-CONN). On the happy path,
    // writer.close() writes the Parquet footer and closes the response stream
    // (osend internally calls res.end).
    if (url.pathname === '/api/history/raw/export.parquet' && req.method === 'GET') {
      if (!ctx.db) {
        return json(res, 503, { ok: false, error: 'db not available' });
      }

      // Re-use the same parsers as /api/history/raw and the CSV export above.
      const sources = parseCsv(url.searchParams.get('sources') || '');
      const signals = parseCsv(url.searchParams.get('signals') || '');
      const from = parseIsoOrNull(url.searchParams.get('from'));
      const to = parseIsoOrNull(url.searchParams.get('to'));
      if (from === false || to === false) {
        return json(res, 400, { ok: false, error: 'invalid from/to timestamp (expect ISO 8601)' });
      }
      const cursorParam = parseIsoOrNull(url.searchParams.get('cursor'));
      if (cursorParam === false) {
        return json(res, 400, { ok: false, error: 'invalid cursor timestamp (expect ISO 8601)' });
      }

      // Build parameterized SQL — same shape as the CSV export, no LIMIT.
      // Every user-controllable value bound via $N. ANY($N::text[]) for arrays
      // so injection payloads land as text-array elements, never as SQL syntax
      // (T-09.2-INJ).
      const params = [];
      let p = 0;
      const parts = [];
      parts.push(`SELECT s.ts_utc, s.series_key, s.value_num, s.unit FROM ${fineFrom('s')}`);
      if (sources.length) {
        parts.push('JOIN series_metadata m ON s.series_key = m.series_key');
        parts.push(`WHERE m.source = ANY($${++p}::text[])`);
        params.push(sources);
      } else {
        parts.push('WHERE 1 = 1');
      }
      if (signals.length) {
        parts.push(`AND s.series_key = ANY($${++p}::text[])`);
        params.push(signals);
      }
      if (from) {
        parts.push(`AND s.ts_utc >= $${++p}::timestamptz`);
        params.push(from);
      }
      if (to) {
        parts.push(`AND s.ts_utc < $${++p}::timestamptz`);
        params.push(to);
      }
      if (cursorParam) {
        parts.push(`AND s.ts_utc < $${p + 1}::timestamptz`);
        params.push(cursorParam);
      }
      // ORDER BY ts_utc DESC keeps TimescaleDB chunk-pruning efficient even
      // without an explicit LIMIT (D-16). The time-range WHERE bounds disk read.
      parts.push('ORDER BY s.ts_utc DESC');
      const sql = parts.join(' ');

      // Server-derived filename — NEVER echo client input (V12 ASVS / T-09.2-
      // FILENAME-INJ). The `?filename=...` query param is intentionally not
      // read anywhere in this handler.
      const filename = `dvhub-export-${exportDateStamp(ctx.getCfg?.()?.schedule?.timezone)}.parquet`;

      let dbClient = null;
      let pgCursor = null;
      let writer;
      let aborted = false;
      let cleaned = false;

      function cleanup() {
        if (cleaned) return;
        cleaned = true;
        if (pgCursor && typeof pgCursor.close === 'function') {
          try { pgCursor.close(() => {}); } catch { /* swallow — already closing */ }
        }
        if (dbClient && typeof dbClient.release === 'function') {
          try { dbClient.release(); } catch { /* swallow — already released */ }
        }
      }

      // H-6 (Plan 16-03): connect BEFORE res.writeHead so a failed connection
      // yields a real 503 JSON error instead of a 200 + truncated Parquet file
      // (a partial file with no footer magic is indistinguishable from a
      // legitimate-but-empty export to a naive client).
      try {
        dbClient = await ctx.db.connect();
      } catch (e) {
        pushLog('history_raw_parquet_error', { error: e.message, stage: 'connect' });
        return json(res, 503, { ok: false, error: 'db_unavailable' });
      }

      // Headers MUST be flushed BEFORE ParquetWriter.openStream begins writing
      // (the writer immediately writes the Parquet magic bytes "PAR1" via the
      // first oswrite call inside openStream).
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        'Content-Type': 'application/octet-stream',
        'Content-Disposition': `attachment; filename="${filename}"`,
        'Transfer-Encoding': 'chunked',
        'Cache-Control': 'no-store',
      });

      // Both req.on('close') and res.on('close') — different runtimes emit
      // close on different sockets; defence-in-depth (idempotent cleanup).
      req.on('close', () => { aborted = true; cleanup(); });
      res.on('close', () => { aborted = true; cleanup(); });

      try {
        pgCursor = dbClient.query(new Cursor(sql, params));
        writer = await parquet.ParquetWriter.openStream(PARQUET_SCHEMA, res, PARQUET_WRITER_OPTS);

        // Drain the cursor in 500-row pages. We use an awaited promise per page
        // (vs the CSV handler's setImmediate-callback style) because each
        // appendRow is awaited — the natural async/await loop already yields to
        // the event loop between pages without growing the call stack.
        // eslint-disable-next-line no-constant-condition
        while (true) {
          if (aborted) break;
          const batch = await new Promise((resolve, reject) => {
            pgCursor.read(500, (err, rows) => (err ? reject(err) : resolve(rows)));
          });
          if (!batch || batch.length === 0) break;
          for (const row of batch) {
            if (aborted) break;
            await writer.appendRow({
              ts_utc: row.ts_utc instanceof Date ? row.ts_utc.toISOString() : String(row.ts_utc),
              series_key: row.series_key,
              value: row.value_num != null ? Number(row.value_num) : null,
              unit: row.unit || null,
            });
          }
          if (aborted) break;
        }

        if (!aborted) {
          // writer.close() writes the Parquet footer + magic-bytes-tail and
          // calls res.end() internally via util.osend. Do NOT call res.end()
          // again afterwards — it would double-end the response.
          await writer.close();
        }
      } catch (e) {
        pushLog('history_raw_parquet_error', { error: e.message });
        // On error, the writer may have partially written bytes. Best we can do
        // is end the response (truncated file is the correct error signal to
        // clients — Parquet readers will fail to find the footer magic).
        try { res.end(); } catch { /* res already ended */ }
      } finally {
        cleanup();
      }
      return;
    }

    // --- Preisprognose hinter den Day-Ahead-Preisen (1.0.11) ---
    // Residuallast-Prognose von dvhub.online (price-outlook.js): Stunden ab dem
    // Ende der echten Preise mit P10/P50/P90 in ct/kWh, Zustand (live,
    // gespeichert, nicht verfügbar seit …) und — falls EOS läuft — der
    // Preisschwanz des letzten Pushs. Für Leitstand-Preiskurve und EOS-Karte.
    if (url.pathname === '/api/price/outlook' && req.method === 'GET') {
      const cfgNow = getCfg();
      const nowMs = Date.now();
      return json(res, 200, {
        ...buildPriceOutlookPayload({ state, cfg: cfgNow, priceOutlook: ctx.priceOutlook, nowMs }),
        // Für die Einstellungen (Steuerzeitraum/Prognosehorizont): Hinweis mit
        // Laufzeit-Schätzung für dieses Gerät (1.0.11).
        horizonHint: horizonHintFor({ state, cfg: cfgNow, priceOutlook: ctx.priceOutlook, nowMs }),
      });
    }

    // --- Combined Forecast API (PV + Load + Price + Confidence per D-01) ---
    if (url.pathname === '/api/forecast' && req.method === 'GET') {
      if (!ctx.forecastService) return json(res, 503, { ok: false, error: 'forecast service not available' });
      try {
        const payload = await ctx.forecastService.buildForecastResponse();
        return json(res, 200, { ok: true, ...payload });
      } catch (e) {
        pushLog('forecast_api_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'forecast generation failed' });
      }
    }

    // ─────────────────────────────────────────────────────────────────────
    // Phase 19 Plan 19-01 — Forecast Inspector (5 read-only diagnostic endpoints).
    //
    // Shape per CONTEXT D-16:
    //   - 4 window-shaped endpoints (B1..B4); optimizer-cold has no window
    //
    // Security posture (threat_model T-19-01, T-19-04, T-19-08, T-19-09):
    //   - LAN_SAFE_ENDPOINTS bypass GET-auth on LAN; external callers need Bearer.
    //   - B3/B4 are Pro-gated via requirePro() BEFORE business logic — the
    //     gate runs even on LAN-bypassed kiosks (Option B). featureName is
    //     whitelisted in services/license/index.js ALLOWED_FEATURES.
    //   - from/to ISO validated + 7-day DoS cap (T-19-09).
    //   - ctx.inspector=null → 503 (Phase 19-01 wires inspector at server bootstrap;
    //     a missing inspector indicates wiring drift and should fail loudly).
    //   - Handler throws → 500 with static `pushLog` event-name (T-19-10 accept).
    //
    // Stub passthrough: B1..B5 currently return {ok:false,error:'not_implemented'}
    // from inspector.js — the handler emits 501 to signal "not yet implemented"
    // (vs 500 server-error). Plans 19-02..19-06 replace each method body and the
    // handler will then return 200.
    // ─────────────────────────────────────────────────────────────────────

    // B6 — Optimizer-Cold (free; fully implemented in Plan 19-01)
    if (url.pathname === '/api/forecast/inspector/optimizer-cold' && req.method === 'GET') {
      if (!ctx.inspector) return json(res, 503, { ok: false, error: 'inspector_unavailable' });
      try {
        const payload = await ctx.inspector.getOptimizerCold();
        return json(res, 200, { ok: true, ...payload });
      } catch (e) {
        pushLog('inspector_optimizer_cold_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'inspector_failed' });
      }
    }

    // B1 — PV Providers (free; stubbed in Plan 19-01, body in Plan 19-02)
    if (url.pathname === '/api/forecast/inspector/pv-providers' && req.method === 'GET') {
      if (!ctx.inspector) return json(res, 503, { ok: false, error: 'inspector_unavailable' });
      const from = url.searchParams.get('from');
      const to   = url.searchParams.get('to');
      if (!from || !to || isNaN(Date.parse(from)) || isNaN(Date.parse(to))) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      const spanMs = Date.parse(to) - Date.parse(from);
      if (spanMs < 0 || spanMs > 7 * 86_400_000) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      try {
        const payload = await ctx.inspector.getPvProviders({ from, to });
        if (payload && payload.ok === false && payload.error === 'not_implemented') {
          return json(res, 501, payload);
        }
        return json(res, 200, { ok: true, ...payload });
      } catch (e) {
        pushLog('inspector_pv_providers_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'inspector_failed' });
      }
    }

    // pvnode-Nowcast vs Day-Ahead vs Ist (Christin 2026-07-08). On-demand: rechnet die
    // letzten N Tage frisch aus pv_forecasts (as-served Nowcast) + forecast_snapshots
    // (Day-Ahead) + energy_slots_15m (Ist), Negativpreis-Slots ausgeschlossen. Liefert
    // zusätzlich die nächtlich persistierte Historie. Reine Read-Analyse.
    if (url.pathname === '/api/forecast/nowcast-track' && req.method === 'GET') {
      const tracker = ctx.forecastService?.accuracyTracker;
      const fstore = ctx.forecastService?.store;
      if (!tracker?.evaluatePvnodeNowcast) return json(res, 503, { ok: false, error: 'forecast service not available' });
      const days = Math.max(1, Math.min(30, parseInt(url.searchParams.get('days'), 10) || 7));
      const avg = (arr) => { const f = arr.filter((x) => Number.isFinite(x)); return f.length ? f.reduce((s, v) => s + v, 0) / f.length : null; };
      try {
        // Frische Berechnung für die letzten `days` Tage (gestern rückwärts); heute wird
        // ausgelassen (unvollständig). UTC-Datumsarithmetik.
        const daily = [];
        const baseDay = new Date();
        baseDay.setUTCHours(0, 0, 0, 0);
        for (let i = 1; i <= days; i++) {
          const d = new Date(baseDay);
          d.setUTCDate(d.getUTCDate() - i);
          daily.push(await tracker.evaluatePvnodeNowcast(d.toISOString().slice(0, 10)));
        }
        const wd = daily.filter((r) => r.sampleCount > 0);
        const aggregate = wd.length ? {
          days: wd.length,
          maeDayahead: avg(wd.map((r) => r.maeDayahead)),
          maeNowcast: avg(wd.map((r) => r.maeNowcast)),
          meanRevision: avg(wd.map((r) => r.meanRevision)),
          absRevision: avg(wd.map((r) => r.absRevision)),
          improvementPct: avg(wd.map((r) => r.improvementPct)),
          meanHorizonMin: avg(wd.map((r) => r.meanHorizonMin))
        } : null;
        const persisted = fstore?.getNowcastAccuracyHistory ? await fstore.getNowcastAccuracyHistory(days) : [];
        return json(res, 200, { ok: true, provider: 'pvnode', days, daily, aggregate, persisted });
      } catch (e) {
        pushLog('nowcast_track_endpoint_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'nowcast_track_failed' });
      }
    }

    // B2 — Load Forecast (free; stubbed in Plan 19-01, body in Plan 19-03)
    if (url.pathname === '/api/forecast/inspector/load' && req.method === 'GET') {
      if (!ctx.inspector) return json(res, 503, { ok: false, error: 'inspector_unavailable' });
      const from = url.searchParams.get('from');
      const to   = url.searchParams.get('to');
      if (!from || !to || isNaN(Date.parse(from)) || isNaN(Date.parse(to))) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      const spanMs = Date.parse(to) - Date.parse(from);
      if (spanMs < 0 || spanMs > 7 * 86_400_000) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      try {
        const payload = await ctx.inspector.getLoad({ from, to });
        if (payload && payload.ok === false && payload.error === 'not_implemented') {
          return json(res, 501, payload);
        }
        return json(res, 200, { ok: true, ...payload });
      } catch (e) {
        pushLog('inspector_load_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'inspector_failed' });
      }
    }

    // B4 — EOS Output (Pro; stubbed in Plan 19-01, body in Plan 19-05)
    if (url.pathname === '/api/forecast/inspector/eos' && req.method === 'GET') {
      if (!requirePro(req, res, 'forecast-inspector-eos')) return;
      if (!ctx.inspector) return json(res, 503, { ok: false, error: 'inspector_unavailable' });
      const from = url.searchParams.get('from');
      const to   = url.searchParams.get('to');
      if (!from || !to || isNaN(Date.parse(from)) || isNaN(Date.parse(to))) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      const spanMs = Date.parse(to) - Date.parse(from);
      if (spanMs < 0 || spanMs > 7 * 86_400_000) {
        return json(res, 400, { ok: false, error: 'invalid_window' });
      }
      try {
        const payload = await ctx.inspector.getEos({ from, to });
        if (payload && payload.ok === false && payload.error === 'not_implemented') {
          return json(res, 501, payload);
        }
        return json(res, 200, { ok: true, ...payload });
      } catch (e) {
        pushLog('inspector_eos_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'inspector_failed' });
      }
    }

    // T-CURTAIL: observed-GHI store coverage (diagnostic). GET-only LAN bypass
    // per appliance trust model (forecast group). Shows what historical
    // irradiance the curtailment estimator has, per source.
    if (url.pathname === '/api/forecast/ghi-coverage' && req.method === 'GET') {
      const store = ctx.forecastService?.store;
      if (!store?.getObservedGhiCoverage) return json(res, 503, { ok: false, error: 'forecast store not available' });
      try {
        const coverage = await store.getObservedGhiCoverage();
        return json(res, 200, { ok: true, coverage });
      } catch (e) {
        pushLog('ghi_coverage_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'ghi_coverage_failed' });
      }
    }

    // T-CURTAIL: manually trigger the opportunistic observed-GHI backfill (admin
    // write — NOT in LAN_SAFE_GET, so a Bearer token is required). Idempotent;
    // fills only the missing head/tail gaps. Also runs automatically ~25s after
    // boot and daily.
    if (url.pathname === '/api/forecast/ghi-backfill' && req.method === 'POST') {
      if (!ctx.forecastService?.runGhiBackfill) return json(res, 503, { ok: false, error: 'forecast service not available' });
      try {
        const result = await ctx.forecastService.runGhiBackfill();
        return json(res, 200, { ok: true, result });
      } catch (e) {
        pushLog('ghi_backfill_trigger_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'ghi_backfill_failed' });
      }
    }

    // T-CURTAIL Increment 2b: recalibrate the PV<->GHI slopes over a window
    // (admin write — Bearer required). Defaults to a RECENCY window (the plant
    // grows over time; fitting from the full history poisons slopes with old
    // small-plant data — see forecast/index.js runGhiAndRecalibrate). Pass
    // ?from= to override. Idempotent (replace-upsert).
    if (url.pathname === '/api/curtailment/recalibrate' && req.method === 'POST') {
      if (!ctx.curtailmentService) return json(res, 503, { ok: false, error: 'curtailment service not available' });
      const lookbackDays = Number(ctx.getCfg?.()?.forecast?.ghiCalibrationLookbackDays) || 270;
      const calFrom = url.searchParams.get('from')
        || new Date(Date.now() - lookbackDays * 86400000).toISOString().slice(0, 10);
      const calTo = url.searchParams.get('to') || new Date(Date.now() + 86400000).toISOString().slice(0, 10);
      if (isNaN(Date.parse(calFrom)) || isNaN(Date.parse(calTo))) return json(res, 400, { ok: false, error: 'invalid_window' });
      try {
        // M34: rechnet nur im Laufzeitprozess und nie zweimal gleichzeitig. Anders als bisher: 202 „läuft
        // noch“ (nach 9 s, im getrennten Betrieb sofort), 409 bei einem anderen vorgemerkten Fenster, 503 wenn
        // der Laufzeitprozess nicht antwortet.
        const strict = url.searchParams.has('from') || url.searchParams.has('to');
        const result = ctx.requestCurtailmentRecalibration
          ? await ctx.requestCurtailmentRecalibration({ calFrom, calTo }, { strict })
          : await ctx.curtailmentService.recalibrate({ calFrom, calTo });
        if (result?.running) return json(res, 202, result);
        if (result?.error === 'recalibration_busy') return json(res, 409, result);
        if (result?.runtimeUnavailable) return json(res, 503, { ok: false, error: result.error });
        return json(res, result.ok ? 200 : 422, result);
      } catch (e) {
        pushLog('curtail_recalibrate_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'recalibrate_failed' });
      }
    }

    // T-CURTAIL Increment 2b: preview the calibrated curtailment for a window
    // using the persisted slopes (read-only; GET-only LAN bypass). Compare this
    // to the current PVGIS-based KPI before Increment 3 swaps it in.
    if (url.pathname === '/api/curtailment/preview' && req.method === 'GET') {
      if (!ctx.curtailmentService) return json(res, 503, { ok: false, error: 'curtailment service not available' });
      const from = url.searchParams.get('from');
      const to = url.searchParams.get('to');
      if (!from || !to || isNaN(Date.parse(from)) || isNaN(Date.parse(to))) return json(res, 400, { ok: false, error: 'invalid_window' });
      try {
        const result = await ctx.curtailmentService.computeForRange({ from, to });
        return json(res, result.ok ? 200 : 422, result);
      } catch (e) {
        pushLog('curtail_preview_error', { error: e.message });
        return json(res, 500, { ok: false, error: 'preview_failed' });
      }
    }

    if (url.pathname === '/api/forecast/refresh' && req.method === 'POST') {
      // L-6 (Plan 16-03): ctx.fetchVrmForecast() throws synchronously if the
      // service is unwired — guard before invoking so an unwired service
      // yields a clean 503 instead of an uncaught 500 (T-16-13 DoS).
      if (typeof ctx.fetchVrmForecast !== 'function') {
        return json(res, 503, { ok: false, error: 'forecast_service_unavailable' });
      }
      ctx.fetchVrmForecast().catch(e => pushLog('vrm_forecast_manual_error', { error: e.message }));
      return json(res, 202, { ok: true, message: 'Forecast refresh started' });
    }

    if (url.pathname === '/api/epex/refresh' && req.method === 'POST') {
      await ctx.fetchEpexDay();
      return json(res, 200, { ok: state.epex.ok, error: state.epex.error });
    }

    if (url.pathname === '/api/epex/zones' && req.method === 'GET') {
      const cfg = getCfg();
      try {
        const baseUrl = cfg.epex.priceApiUrl || 'https://dvhub.online';
        const r = await priceFetch(`${baseUrl}/api/zones`, { signal: AbortSignal.timeout(10000) });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        const data = await readJsonCapped(r);
        return json(res, 200, data);
      } catch (e) {
        // H-4 (Plan 16-02): readJsonCapped throws statusCode=502 +
        // 'upstream_response_too_large' on an oversize upstream body — emit a
        // clean {ok:false,error} 502 rather than letting it bubble to a 500.
        return json(res, e.statusCode || 502, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/epex/gaps' && req.method === 'GET') {
      const cfg = getCfg();
      try {
        const baseUrl = cfg.epex.priceApiUrl || 'https://dvhub.online';
        const zone = url.searchParams.get('zone') || cfg.epex.bzn || 'DE-LU';
        const r = await priceFetch(`${baseUrl}/api/prices/gaps?zone=${encodeURIComponent(zone)}`, { signal: AbortSignal.timeout(10000) });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        const data = await readJsonCapped(r);
        return json(res, 200, data);
      } catch (e) {
        // H-4 (Plan 16-02): readJsonCapped throws statusCode=502 +
        // 'upstream_response_too_large' on an oversize upstream body — emit a
        // clean {ok:false,error} 502 rather than letting it bubble to a 500.
        return json(res, e.statusCode || 502, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/epex/backfill' && req.method === 'POST') {
      const cfg = getCfg();
      try {
        const baseUrl = cfg.epex.priceApiUrl || 'https://dvhub.online';
        const body = await parseBody(req);
        const zone = body?.zone || cfg.epex.bzn || 'DE-LU';
        const start = body?.start || '2020-01-01';
        if (!/^\d{4}-\d{2}-\d{2}$/.test(start) || isNaN(Date.parse(start))) {
          return json(res, 400, { error: 'Invalid start date, expected YYYY-MM-DD' });
        }
        if (!/^[A-Z]{2}(-[A-Z]{2,4})?$/.test(zone)) {
          return json(res, 400, { error: 'Invalid zone format' });
        }
        const r = await priceFetch(`${baseUrl}/api/backfill`, {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ zone, start }),
          signal: AbortSignal.timeout(10000)
        });
        if (!r.ok) throw new Error(`HTTP ${r.status}`);
        const data = await readJsonCapped(r);
        return json(res, 200, data);
      } catch (e) {
        // H-4 (Plan 16-02): readJsonCapped throws statusCode=502 +
        // 'upstream_response_too_large' on an oversize upstream body — emit a
        // clean {ok:false,error} 502 rather than letting it bubble to a 500.
        return json(res, e.statusCode || 502, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/meter/scan' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      // Plan 08-04 Task 2 Step 3: SSRF guard. Meter scan talks raw Modbus TCP —
      // an attacker with a stolen token could otherwise point it at any host on
      // the internet (data-exfil, port-scan via the Pi, liveness oracle).
      // Restrict to RFC1918 + loopback, validate port range.
      const scanHost = body?.host || getCfg().scan?.host;
      if (!isRfc1918OrLoopback(String(scanHost || ''))) {
        return json(res, 400, { ok: false, error: 'host_not_in_rfc1918', host: scanHost });
      }
      const scanPort = Number(body?.port ?? getCfg().scan?.port);
      if (!Number.isFinite(scanPort) || scanPort < 1 || scanPort > 65535) {
        return json(res, 400, { ok: false, error: 'port_out_of_range', port: scanPort });
      }
      runMeterScan(body).catch((e) => {
        state.scan.running = false;
        state.scan.error = e.message;
      });
      return json(res, 200, { ok: true, running: true });
    }

    if (url.pathname === '/api/meter/scan' && req.method === 'GET') return json(res, 200, state.scan);

    if (url.pathname === '/api/schedule' && req.method === 'GET') {
      return json(res, 200, {
        config: state.schedule.config,
        rules: state.schedule.rules,
        active: state.schedule.active,
        lastWrite: state.schedule.lastWrite
      });
    }

    if (url.pathname === '/api/history/import/status' && req.method === 'GET') {
      return json(res, 200, buildApiHistoryImportStatusResponse());
    }

    // MiSpeL-Übersicht: Pauschaloption je (Rumpf-)Jahr, Abgrenzung je Monat,
    // aus den gemessenen Viertelstunden (services/mispel/mispel-calc.js).
    // Netzstrom im Akku (services/optimizer/grid-share.js): Stand des virtuellen
    // Zählers, Sperre und Protokoll (Nachweis für die Direktvermarktung).
    if (url.pathname === '/api/battery/grid-share' && req.method === 'GET') {
      if (!ctx.gridShare) return json(res, 503, { ok: false, error: 'grid share tracker not available' });
      const limit = Math.min(2000, Math.max(1, Number(url.searchParams.get('limit')) || 400));
      // ?from=&to= (YYYY-MM-DD, Ende exklusiv): Summe Netz → Akku → Haus über das ganze Protokoll (Historie).
      const from = url.searchParams.get('from');
      const to = url.searchParams.get('to');
      const range = from && to && typeof ctx.gridShare.homeFromGridInRange === 'function' ? ctx.gridShare.homeFromGridInRange(from, to) : undefined;
      return json(res, 200, { ok: true, ...ctx.gridShare.summary(), protocol: ctx.gridShare.protocol(limit), ...(range !== undefined ? { range } : {}) });
    }
    // Zähler auf 0 — nur ausdrücklich (Header wie bei den rechtlichen Schaltern),
    // protokolliert mit Absender. Gibt die Akku-Einspeisung frei.
    if (url.pathname === '/api/battery/grid-share/reset' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      if (!ctx.gridShare) return json(res, 503, { ok: false, error: 'grid share tracker not available' });
      if (req.headers['x-confirm-legal-gate'] !== 'true') {
        return json(res, 403, { ok: false, error: 'legal_gate_requires_confirmation', hint: 'Add header x-confirm-legal-gate: true' });
      }
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const actor = actorContext(req);
      // Getrennter Betrieb: Der Web-Prozess zählt nicht (nur lesend) — der Reset
      // geht per IPC an den Runtime-Prozess (Gegenprüfung Release 1.0.9, P2).
      const resetOpts = { reason: typeof body?.reason === 'string' ? body.reason : '', actor: actor.actor_ip || null };
      const r = typeof ctx.resetGridShare === 'function'
        ? await ctx.resetGridShare(resetOpts)
        : ctx.gridShare.reset(resetOpts);
      pushLog('grid_share_reset_request', { ok: r.ok, previousKwh: r.previousKwh ?? null, error: r.error ?? null }, actor);
      // Worker startet noch → 503 (gleich wieder versuchen); Zeitlimit oder
      // Worker-Ende mitten im Befehl (Gegenprüfung fa7ef3a9) → 504:
      // der Worker kann den Reset trotzdem noch ausführen — Ergebnis unbekannt,
      // Stand neu laden statt blind wiederholen (Gegenprüfung 302ebd13, P3).
      if (r.error === 'runtime_worker_unavailable') return json(res, 503, { ...r, detail: 'Der Regelprozess startet gerade — bitte gleich noch einmal versuchen.' });
      if (r.error === 'runtime_worker_timeout' || r.error === 'runtime_worker_exited') return json(res, 504, { ...r, detail: 'Keine Antwort vom Regelprozess — ob zurückgesetzt wurde, ist unbekannt. Bitte den Stand neu laden.' });
      return json(res, r.ok ? 200 : 409, r);
    }
    if (url.pathname === '/api/battery/grid-share/protocol.csv' && req.method === 'GET') {
      if (!ctx.gridShare) return json(res, 503, { ok: false, error: 'grid share tracker not available' });
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        'content-type': 'text/csv; charset=utf-8',
        'content-disposition': 'attachment; filename="netzstrom-im-akku-protokoll.csv"',
        'cache-control': 'no-store'
      });
      res.end('\ufeff' + ctx.gridShare.protocolCsv());
      return;
    }

    if (url.pathname === '/api/history/mispel' && req.method === 'GET') {
      if (!ctx.historyApi || typeof ctx.historyApi.getMispel !== 'function') {
        return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      }
      const result = await historyQueue.run({ key: url.pathname + url.search, req, res }, () => ctx.historyApi.getMispel({
        year: url.searchParams.get('year')
      }));
      if (result === HEAVY_SKIPPED) return;
      return json(res, result.status, result.body);
    }

    if (url.pathname === '/api/history/summary' && req.method === 'GET') {
      // Pro-Gating (Christin 2026-07-07): nur die Tagesansicht ist frei. Woche/
      // Monat/Jahr/Alle sind Pro. Gate VOR dem 503/Null-Check, damit ein
      // ungültiger Client ohne Lizenz sauber 403 pro_required bekommt (nicht 503).
      // LAN-Bypass hat die Auth bereits akzeptiert; requirePro prüft NUR die
      // Lizenz (netzwerkunabhängig) — Defense-in-depth zum Frontend-Lock.
      if (HISTORY_PREMIUM_VIEWS.has(String(url.searchParams.get('view')))) {
        if (!requirePro(req, res, 'history-multiperiod')) return;
      }
      if (!ctx.historyApi || typeof ctx.historyApi.getSummary !== 'function') {
        return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      }
      const result = await historyQueue.run({ key: url.pathname + url.search, req, res }, () => ctx.historyApi.getSummary({
        view: url.searchParams.get('view'),
        date: url.searchParams.get('date'),
        slots: url.searchParams.get('slots'),
        estimated: url.searchParams.get('estimated'),
        lean: url.searchParams.get('lean')
      }));
      if (result === HEAVY_SKIPPED) return;   // Browser hat schon weitergeklickt
      return json(res, result.status, result.body);
    }

    // Streudiagramm Endpreis gegen Börse (dynamischer Tarif, 23.11.2026).
    // Gleiche Haltung wie /api/history/summary: Woche/Monat/Jahr/Alle sind Pro,
    // gleiche Warteschlange (rechnet über getSummary und die Ablage).
    if (url.pathname === '/api/history/tariff-scatter' && req.method === 'GET') {
      // Ohne view rechnet der Handler den Monat — auch das ist Pro.
      if (!requirePro(req, res, 'history-multiperiod')) return;
      if (!ctx.historyApi || typeof ctx.historyApi.getTariffScatter !== 'function') {
        return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      }
      const result = await historyQueue.run({ key: url.pathname + url.search, req, res }, () => ctx.historyApi.getTariffScatter({
        view: url.searchParams.get('view'),
        date: url.searchParams.get('date'),
        estimated: url.searchParams.get('estimated')
      }));
      if (result === HEAVY_SKIPPED) return;
      return json(res, result.status, result.body);
    }

    // Peak Shaving P4 (Christin 24.11.2026): Leistungsentgelt in € für Monat
    // bzw. Jahr der Historie (services/peak-shaving peakBillingReport). Monat
    // und Jahr sind Pro wie /api/history/summary.
    if (url.pathname === '/api/history/peak-billing' && req.method === 'GET') {
      if (!requirePro(req, res, 'history-multiperiod')) return;
      const result = await historyQueue.run({ key: url.pathname + url.search, req, res }, async () => {
        try {
          return await peakBillingReport(ctx.telemetryStore, getCfg() || {}, {
            view: url.searchParams.get('view'),
            date: url.searchParams.get('date')
          });
        } catch {
          return { status: 500, body: { ok: false, error: 'peak billing query failed' } };
        }
      });
      if (result === HEAVY_SKIPPED) return;
      return json(res, result.status, result.body);
    }

    // Phase 09.3-01: per-card history viz dispatch. Mirrors the /api/history/summary
    // shape — delegates to ctx.historyVizApi which returns { status, body }.
    // Slug → method-name map: kebab-case → camelCase prepended with 'get'
    // (e.g. 'day-profile' → 'getDayProfile'). Unknown slugs → 404.
    // LAN-bypass active for the whole prefix (isLanSafeRequest above).
    if (url.pathname.startsWith('/api/history/viz/') && req.method === 'GET') {
      // Pro-Gating (siehe /api/history/summary): Woche/Monat/Jahr/Alle nur mit Pro.
      if (HISTORY_PREMIUM_VIEWS.has(String(url.searchParams.get('view')))) {
        if (!requirePro(req, res, 'history-multiperiod')) return;
      }
      if (!ctx.historyVizApi) {
        return json(res, 503, { ok: false, error: 'history-viz aggregator not initialized' });
      }
      const card = url.pathname.slice('/api/history/viz/'.length);
      const handlerName = 'get' + card.split('-').map(s => s.charAt(0).toUpperCase() + s.slice(1)).join('');
      const handler = ctx.historyVizApi[handlerName];
      if (typeof handler !== 'function') {
        return json(res, 404, { ok: false, error: `unknown viz card: ${card}` });
      }
      // `granularity` is only consumed by the heatmap builder ('1h' | '15min');
      // other builders ignore the extra key. Passed through unconditionally so
      // the dispatcher stays slug-agnostic.
      const result = await vizQueue.run({ key: url.pathname + url.search, req, res }, () => handler({
        view: url.searchParams.get('view'),
        date: url.searchParams.get('date'),
        granularity: url.searchParams.get('granularity')
      }));
      if (result === HEAVY_SKIPPED) return;
      return json(res, result.status, result.body);
    }

    if (url.pathname === '/api/history/export' && req.method === 'GET') {
      // Pro-Gating (siehe /api/history/summary): CSV-Export der Woche/Monat/Jahr/
      // Alle-Ansicht folgt derselben Schranke; der Tages-Export bleibt frei.
      if (HISTORY_PREMIUM_VIEWS.has(String(url.searchParams.get('view')))) {
        if (!requirePro(req, res, 'history-multiperiod')) return;
      }
      if (!ctx.historyApi || typeof ctx.historyApi.getExportCsv !== 'function') {
        return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      }
      const result = await ctx.historyApi.getExportCsv({
        view: url.searchParams.get('view'),
        date: url.searchParams.get('date')
      });
      if (result.status !== 200 || !result.rawBody) {
        return json(res, result.status || 400, result.body || { ok: false, error: 'export failed' });
      }
      const body = String(result.rawBody);
      res.writeHead(200, {
        ...SECURITY_HEADERS,
        ...result.headers,
        'content-length': Buffer.byteLength(body, 'utf8')
      });
      res.end(body);
      return;
    }

    // Datenbank, System, Token, Update: routes/admin-routes.js.
    {
      const handled = await adminRoutes(req, res, url);
      if (handled !== false) return handled;
    }

    // --- EOS Apply ---
    if (url.pathname === '/api/integration/eos/apply' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const results = [];
      if (body.gridSetpointW !== undefined && Number.isFinite(Number(body.gridSetpointW))) {
        results.push(await ctx.applyControlTarget('gridSetpointW', Number(body.gridSetpointW), 'eos_optimization'));
      }
      if (body.chargeCurrentA !== undefined && Number.isFinite(Number(body.chargeCurrentA))) {
        results.push(await ctx.applyControlTarget('chargeCurrentA', Number(body.chargeCurrentA), 'eos_optimization'));
      }
      if (body.minSocPct !== undefined && Number.isFinite(Number(body.minSocPct))) {
        results.push(await ctx.applyControlTarget('minSocPct', Number(body.minSocPct), 'eos_optimization'));
      }
      pushLog('eos_apply', { targets: results.length, body });
      telemetrySafeWrite(() => ctx.telemetryStore?.writeOptimizerRun(buildOptimizerRunPayload({
        optimizer: 'eos',
        body,
        source: 'eos_apply'
      })));
      // ok nur, wenn alles geschrieben wurde; sonst der Status des ersten
      // Fehlers (Not-Halt 409, EEG-Gate 403, Gerät 502 …), 2026-10-15.
      const failed = results.find((r) => !r?.ok);
      return json(res, failed ? controlFailureStatus(failed) : 200, { ok: !failed, results });
    }

    // --- EMHASS Apply ---
    if (url.pathname === '/api/integration/emhass/apply' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const results = [];
      if (body.gridSetpointW !== undefined && Number.isFinite(Number(body.gridSetpointW))) {
        results.push(await ctx.applyControlTarget('gridSetpointW', Number(body.gridSetpointW), 'emhass_optimization'));
      }
      if (body.chargeCurrentA !== undefined && Number.isFinite(Number(body.chargeCurrentA))) {
        results.push(await ctx.applyControlTarget('chargeCurrentA', Number(body.chargeCurrentA), 'emhass_optimization'));
      }
      if (body.minSocPct !== undefined && Number.isFinite(Number(body.minSocPct))) {
        results.push(await ctx.applyControlTarget('minSocPct', Number(body.minSocPct), 'emhass_optimization'));
      }
      pushLog('emhass_apply', { targets: results.length, body });
      telemetrySafeWrite(() => ctx.telemetryStore?.writeOptimizerRun(buildOptimizerRunPayload({
        optimizer: 'emhass',
        body,
        source: 'emhass_apply'
      })));
      // ok nur, wenn alles geschrieben wurde; sonst der Status des ersten
      // Fehlers (Not-Halt 409, EEG-Gate 403, Gerät 502 …), 2026-10-15.
      const failed = results.find((r) => !r?.ok);
      return json(res, failed ? controlFailureStatus(failed) : 200, { ok: !failed, results });
    }

    // --- History Import ---
    if (url.pathname === '/api/history/import' && req.method === 'POST') {
      if (!ctx.historyImportManager) return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      // Plan 09-05 Task 2: audit envelope around the import lifecycle. history-import.js
      // is NOT a worker thread (verified via grep — no parentPort / new Worker calls);
      // its manager methods are plain async returning {ok, ...}. So we emit
      // history_import_started BEFORE awaiting the manager and history_import_finished
      // AFTER the result resolves — both from the same route handler, no IPC needed.
      const importStartedAt = Date.now();
      const auditActor = req.headers['x-actor'] || 'admin';
      const auditActorIp = deriveClientIp(req, getCfg());
      const auditSource = String(body.provider || getCfg().telemetry?.historyImport?.provider || 'vrm');
      const historyImportFailed = (e) => {
        const msg = e?.message || String(e);
        pushLog('history_import_finished', {
          actor: auditActor,
          // Abbruch mittendrin: wie viele Zeilen schon stehen, ist hier unbekannt.
          rowsWritten: null,
          durationMs: Date.now() - importStartedAt,
          status: 'error',
          errorMessage: msg
        }, { ...actorContext(req), severity: 'error' });
        return json(res, 502, { ok: false, error: `Historien-Import fehlgeschlagen: ${msg}` });
      };
      if (body.mode === 'backfill') {
        ctx.assertValidRuntimeCommand('history_backfill', { mode: 'gap', requestedBy: 'history_import_endpoint' });
        pushLog('history_import_started', {
          actor: auditActor,
          actorIp: auditActorIp,
          range: { from: body.requestedFrom ?? body.start ?? null, to: body.requestedTo ?? body.end ?? null },
          source: auditSource
        }, { ...actorContext(req), severity: 'info' });
        // GH #32: wie beim VRM-Nachimport (GH #16) — ein Throw (VRM 404, Portal-ID
        // nicht im Konto, Token ungültig) wird mit Grund gemeldet statt als 500.
        let result;
        try {
          result = await ctx.historyImportManager.backfillHistoryFromConfiguredSource({ mode: 'gap' });
        } catch (e) {
          return historyImportFailed(e);
        }
        const status = result?.ok ? 'ok' : 'error';
        const completionLevel = status === 'ok' ? 'info' : 'error';
        pushLog('history_import_finished', {
          actor: auditActor,
          rowsWritten: Number(result?.importedRows ?? result?.rowsWritten ?? 0),
          durationMs: Date.now() - importStartedAt,
          status,
          errorMessage: result?.error || null
        }, { ...actorContext(req), severity: completionLevel });
        return json(res, result.ok ? 200 : 400, result);
      }
      const provider = auditSource;
      ctx.assertValidRuntimeCommand('history_import', {
        provider,
        requestedFrom: body.requestedFrom ?? body.start ?? null,
        requestedTo: body.requestedTo ?? body.end ?? null,
        interval: body.interval || '15mins'
      });
      pushLog('history_import_started', {
        actor: auditActor,
        actorIp: auditActorIp,
        range: { from: body.requestedFrom ?? body.start ?? null, to: body.requestedTo ?? body.end ?? null },
        source: provider
      }, { ...actorContext(req), severity: 'info' });
      let result;
      try {
        // Beide Zweige abwarten — importSamples ist async; ohne await lieferte
        // der Zeilen-Import ein leeres 400 statt seines Ergebnisses.
        result = Array.isArray(body.rows) && body.rows.length
          ? await ctx.historyImportManager.importSamples({
            provider,
            requestedFrom: body.requestedFrom ?? null,
            requestedTo: body.requestedTo ?? null,
            sourceAccount: body.sourceAccount ?? null,
            rows: body.rows
          })
          : await ctx.historyImportManager.importFromConfiguredSource({
            start: body.requestedFrom ?? body.start,
            end: body.requestedTo ?? body.end,
            interval: body.interval || '15mins'
          });
      } catch (e) {
        return historyImportFailed(e);
      }
      const status = result?.ok ? 'ok' : 'error';
      const completionLevel = status === 'ok' ? 'info' : 'error';
      pushLog('history_import_finished', {
        actor: auditActor,
        rowsWritten: Number(result?.importedRows ?? result?.rowsWritten ?? 0),
        durationMs: Date.now() - importStartedAt,
        status,
        errorMessage: result?.error || null
      }, { ...actorContext(req), severity: completionLevel });
      return json(res, result.ok ? 200 : 400, result);
    }

    // --- History Backfill VRM ---
    if (url.pathname === '/api/history/backfill/vrm' && req.method === 'POST') {
      if (!ctx.historyImportManager) return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const requestedMode = body?.mode === 'full' ? 'full' : 'gap';
      ctx.assertValidRuntimeCommand('history_backfill', {
        mode: requestedMode,
        requestedBy: 'history_backfill_endpoint'
      });
      // Plan 09-05 Task 3: audit envelope for the VRM history backfill route.
      const vrmBackfillStartedAt = Date.now();
      pushLog('backfill_started', {
        kind: 'vrm',
        actor: req.headers['x-actor'] || 'admin',
        actorIp: deriveClientIp(req, getCfg()),
        range: { from: body?.requestedFrom ?? body?.start ?? null, to: body?.requestedTo ?? body?.end ?? null }
      }, { ...actorContext(req), severity: 'info' });
      // GH #16 (FrodoVDR): ein Throw aus dem Import (VRM-Token fehlt, VRM-API
      // 401/5xx, Store-Fehler) lief bisher in den generischen 500 "internal
      // server error" — der Grund war weg. Jetzt 502 mit Fehlertext + Log.
      let result;
      try {
        result = await ctx.historyImportManager.backfillHistoryFromConfiguredSource({ mode: requestedMode, requestedBy: 'api' });
      } catch (e) {
        const msg = e?.message || String(e);
        pushLog('backfill_finished', {
          kind: 'vrm', status: 'error', error: msg, durationMs: Date.now() - vrmBackfillStartedAt
        }, { ...actorContext(req), severity: 'warn' });
        return json(res, 502, { ok: false, error: `VRM-Nachimport fehlgeschlagen: ${msg}` });
      }
      const vrmStatus = result?.ok ? 'ok' : 'error';
      pushLog('backfill_finished', {
        kind: 'vrm',
        daysDone: Number(result?.daysDone ?? 0),
        slotsWritten: Number(result?.importedRows ?? result?.slotsWritten ?? 0),
        status: vrmStatus,
        durationMs: Date.now() - vrmBackfillStartedAt
      }, { ...actorContext(req), severity: vrmStatus === 'ok' ? 'info' : 'warn' });
      return json(res, result.ok ? 200 : 400, result);
    }

    // --- History Backfill Prices ---
    if (url.pathname === '/api/history/backfill/prices' && req.method === 'POST') {
      if (!ctx.historyApi || typeof ctx.historyApi.postPriceBackfill !== 'function') {
        return json(res, 503, { ok: false, error: 'internal telemetry store disabled' });
      }
      const body = await readJsonBody(req, res);
      if (body === null) return;
      // Plan 09-05 Task 3: audit envelope for the price backfill route.
      const priceBackfillStartedAt = Date.now();
      pushLog('backfill_started', {
        kind: 'price',
        actor: req.headers['x-actor'] || 'admin',
        actorIp: deriveClientIp(req, getCfg()),
        range: { from: body?.from ?? null, to: body?.to ?? null }
      }, { ...actorContext(req), severity: 'info' });
      const result = await ctx.historyApi.postPriceBackfill(body || {});
      const priceStatus = (result?.status >= 200 && result?.status < 300) ? 'ok' : 'error';
      pushLog('backfill_finished', {
        kind: 'price',
        daysDone: Number(result?.body?.daysDone ?? 0),
        slotsWritten: Number(result?.body?.slotsWritten ?? result?.body?.rowsWritten ?? 0),
        status: priceStatus,
        durationMs: Date.now() - priceBackfillStartedAt
      }, { ...actorContext(req), severity: priceStatus === 'ok' ? 'info' : 'warn' });
      return json(res, result.status, result.body);
    }

    // --- Schedule Rules POST ---
    if (url.pathname === '/api/schedule/rules' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!Array.isArray(body.rules)) return json(res, 400, { ok: false, error: 'rules array required' });
      const validRules = body.rules.filter((rule) => {
        if (typeof rule !== 'object' || rule === null) return false;
        if (typeof rule.target !== 'string') return false;
        if (rule.value !== undefined && !Number.isFinite(Number(rule.value))) return false;
        return true;
      });
      if (validRules.length !== body.rules.length) return json(res, 400, { ok: false, error: 'invalid rule structure' });
      if (body.replaceDcFeedRules !== undefined && typeof body.replaceDcFeedRules !== 'boolean') {
        return json(res, 400, { ok: false, error: 'replaceDcFeedRules must be boolean' });
      }
      // 2026-06-12: optimizer rules are server-managed like SMA rules. Before
      // this, a manual save round-tripped them through the frontend table and
      // re-imported them WITHOUT slotTs/slotEndTs/closedLoopExport — they then
      // matched daily (no date binding) and lost the closed-loop semantics
      // until the next replan. Keep both automation families server-side.
      const isAutomationRule = (r) => isSmallMarketAutomationRule(r) || isForecastOptimizerRule(r);
      // _wasActive bestimmt nur der Server: unverändert → behalten, geändert → neu (Codex c49d6e82 P2).
      const incomingManualRules = adoptWasActiveMarkers(state.schedule.rules, validRules.filter((r) => !isAutomationRule(r)));
      const existingAutomationRules = state.schedule.rules.filter((r) => isAutomationRule(r));
      const existingDcFeedRules = state.schedule.rules.filter((r) => r.target === 'feedExcessDcPv' && !isAutomationRule(r));
      const incomingDcFeedRules = incomingManualRules.filter((r) => r.target === 'feedExcessDcPv');
      const incomingOtherRules = incomingManualRules.filter((r) => r.target !== 'feedExcessDcPv');
      // DC-Einspeise-Regeln (feedExcessDcPv): seit 5a5f458e (März 2026) behält der
      // Server sie, wenn keine mitkommt — der Leitstand verwaltete sie damals nicht
      // und hätte sie sonst bei jedem Speichern gelöscht. Damit ließ sich die letzte
      // aber nie löschen (M20, Feld 19.11.2026: „abregel-sperre“ blieb stehen).
      // replaceDcFeedRules: true heißt „rules ist die vollständige DC-Liste“ (auch
      // leer) — Leitstand und JSON-Editor schicken es. Ohne das Kennzeichen bleibt
      // das alte Verhalten: andere Aufrufer (Skripte, ältere Oberflächen) verlieren
      // DC-Regeln nicht versehentlich.
      const replaceDcFeedRules = body.replaceDcFeedRules === true;
      const dcFeedRules = (replaceDcFeedRules || incomingDcFeedRules.length) ? incomingDcFeedRules : existingDcFeedRules;
      state.schedule.rules = [...incomingOtherRules, ...dcFeedRules, ...existingAutomationRules];
      pushLog('schedule_rules_updated', {
        manual: incomingOtherRules.length,
        dcFeed: dcFeedRules.length,
        dcFeedRemoved: existingDcFeedRules.filter((r) => !dcFeedRules.includes(r) && !dcFeedRules.some((d) => d.id != null && d.id === r.id)).length,
        replaceDcFeedRules,
        automation: existingAutomationRules.length,
      });
      // Phase 19.1-03: tag this snapshot as operator_manual so Stage-2 Backtest
      // can distinguish operator-initiated rule edits from automation writes.
      ctx.persistConfig('operator_manual');
      return json(res, 200, { ok: true, count: state.schedule.rules.length });
    }

    // --- Schedule Rule enable/disable Toggle (2026-06-12) ---
    // Flips `enabled` on existing rules in-place by id. Built for operator
    // disables of optimizer-managed slots (the frontend cannot round-trip
    // those through the rules POST — they are server-managed). A replan
    // inherits the disable per slotTs|target (insertOptimizerRules).
    if (url.pathname === '/api/schedule/rules/toggle' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const ids = Array.isArray(body.ids) ? body.ids.filter((v) => typeof v === 'string' && v) : null;
      if (!ids || !ids.length) return json(res, 400, { ok: false, error: 'ids array required' });
      if (typeof body.enabled !== 'boolean') return json(res, 400, { ok: false, error: 'enabled boolean required' });
      const idSet = new Set(ids);
      let toggled = 0;
      for (const rule of state.schedule.rules) {
        if (rule && idSet.has(rule.id)) {
          rule.enabled = body.enabled;
          toggled++;
        }
      }
      if (!toggled) return json(res, 404, { ok: false, error: 'no matching rules' });
      pushLog('schedule_rule_toggled', { ids, enabled: body.enabled, toggled });
      ctx.persistConfig('operator_manual');
      return json(res, 200, { ok: true, toggled });
    }

    // --- Schedule Config POST ---
    if (url.pathname === '/api/schedule/config' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (body.defaultGridSetpointW !== undefined) {
        const v = Number(body.defaultGridSetpointW);
        if (!Number.isFinite(v)) return json(res, 400, { ok: false, error: 'defaultGridSetpointW invalid' });
        state.schedule.config.defaultGridSetpointW = v;
      }
      if (body.defaultChargeCurrentA !== undefined) {
        const v = Number(body.defaultChargeCurrentA);
        if (!Number.isFinite(v)) return json(res, 400, { ok: false, error: 'defaultChargeCurrentA invalid' });
        state.schedule.config.defaultChargeCurrentA = v;
      }
      if (body.defaultFeedExcessDcPv !== undefined) {
        const v = Number(body.defaultFeedExcessDcPv);
        if (v !== 0 && v !== 1) return json(res, 400, { ok: false, error: 'defaultFeedExcessDcPv must be 0 or 1' });
        state.schedule.config.defaultFeedExcessDcPv = v;
      }
      pushLog('schedule_config_updated', { config: state.schedule.config });
      // Phase 19.1-03: tag config edits as operator_manual too.
      ctx.persistConfig('operator_manual');
      return json(res, 200, { ok: true, config: state.schedule.config });
    }

    // --- Schedule Automation Config GET ---
    if (url.pathname === '/api/schedule/automation/config' && req.method === 'GET') {
      const globalMinSocPct = Number.isFinite(Number(state?.victron?.minSocPct)) && state?.victron?.minSocPct != null
        ? Number(state.victron.minSocPct) : VICTRON_MIN_SOC_FALLBACK_PCT;
      // Handy-App (Kennung setzt der Agent, mobile-link/agent.js): nur benannte
      // Felder — die Config trägt sonst auch den Standort der Anlage
      // (location.latitude/longitude). Die Kennung gibt nur WENIGER heraus,
      // sie zu fälschen bringt also nichts.
      if (req.headers['x-dvhub-client'] === 'mobile-link') {
        return json(res, 200, {
          ok: true,
          config: mobileAutomationConfigView(getCfg().schedule?.smallMarketAutomation, resolvePlantBattery(getCfg())),
          optimizerEnabled: getCfg().optimizer?.enabled === true,
          globalMinSocPct
        });
      }
      // optimizerEnabled / globalMinSocPct: die Karte im Leitstand erklärt damit,
      // ob die Automatik überhaupt gebraucht wird und wohin die Reserve sinkt.
      return json(res, 200, {
        ok: true,
        config: getCfg().schedule?.smallMarketAutomation || {},
        optimizerEnabled: getCfg().optimizer?.enabled === true,
        // Akku-Werte aus „Meine Anlage“ — gesetzt gelten sie auch für die Automatik.
        plantBattery: resolvePlantBattery(getCfg(), (() => { try { return effectiveInverterCurve(getCfg(), ctx.inverterCurve?.get?.()) || null; } catch { return null; } })()),
        globalMinSocPct: Number.isFinite(Number(state?.victron?.minSocPct)) && state?.victron?.minSocPct != null
          ? Number(state.victron.minSocPct) : VICTRON_MIN_SOC_FALLBACK_PCT
      });
    }

    // --- Schedule Automation Config POST ---
    if (url.pathname === '/api/schedule/automation/config' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      if (!body || typeof body !== 'object' || Array.isArray(body)) {
        return json(res, 400, { ok: false, error: 'invalid body' });
      }
      // Handy-App: nur die Felder, die sie auch zeigt, und nur geprüfte Werte —
      // nie location, stages oder engine (automation-view.js). Die Antwort
      // trägt dieselbe schmale Sicht.
      if (req.headers['x-dvhub-client'] === 'mobile-link') {
        const parsed = parseMobileAutomationPatch(body, resolvePlantBattery(getCfg()));
        if (!parsed.ok) return json(res, parsed.status || 400, { ok: false, error: parsed.error });
        const current = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
        current.schedule = current.schedule || {};
        current.schedule.smallMarketAutomation = { ...current.schedule.smallMarketAutomation, ...parsed.patch };
        ctx.saveAndApplyConfig(current);
        pushLog('sma_config_updated', { keys: Object.keys(parsed.patch) }, actorContext(req));
        ctx.regenerateSmallMarketAutomationRules().catch(e => pushLog('sma_regen_error', { error: e.message }));
        return json(res, 200, { ok: true, config: mobileAutomationConfigView(getCfg().schedule?.smallMarketAutomation, resolvePlantBattery(getCfg())) });
      }
      const allowedKeys = new Set([
        'enabled', 'searchWindowStart', 'searchWindowEnd', 'targetSlotCount',
        'maxDischargeW', 'batteryCapacityKwh', 'inverterEfficiencyPct',
        'minSocPct', 'aggressivePremiumPct', 'location', 'stages',
        'engine', 'forecastAware', 'forecastSafetyMarginKwh'
      ]);
      const filteredBody = Object.fromEntries(
        Object.entries(body).filter(([key]) => allowedKeys.has(key))
      );
      const current = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
      current.schedule = current.schedule || {};
      current.schedule.smallMarketAutomation = {
        ...current.schedule.smallMarketAutomation,
        ...filteredBody
      };
      ctx.saveAndApplyConfig(current);
      ctx.regenerateSmallMarketAutomationRules().catch(e => pushLog('sma_regen_error', { error: e.message }));
      return json(res, 200, { ok: true, config: getCfg().schedule.smallMarketAutomation });
    }

    // --- Schedule Automation Replan POST ---
    // Force immediate re-planning. Bypasses the 30-min gap lock but still
    // blocks if a discharge slot is actively executing right now.
    if (url.pathname === '/api/schedule/automation/replan' && req.method === 'POST') {
      try {
        await ctx.regenerateSmallMarketAutomationRules({ force: true });
      } catch (e) {
        pushLog('sma_replan_error', { error: e.message });
        return json(res, 500, { ok: false, error: e.message });
      }
      const sma = state.schedule?.smallMarketAutomation;
      return json(res, 200, {
        ok: true,
        generatedRuleCount: sma?.generatedRuleCount ?? 0,
        availableEnergyKwh: sma?.availableEnergyKwh ?? null,
        lastOutcome: sma?.lastOutcome ?? null,
        plan: sma?.plan ?? null
      });
    }

    // --- Control Write POST ---
    // Kernlogik (Bounds → Override → applyControlTarget → Audit) liegt in
    // services/control-commands.js, damit HTTP UND MQTT-Steuerung (2026-09-26,
    // bidirektionale HA-Integration) denselben geprüften Pfad nutzen.
    if (url.pathname === '/api/control/write' && req.method === 'POST') {
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const { status, ...payload } = await applyManualControlWrite(ctx, {
        target: String(body.target || ''),
        value: Number(body.value),
        persist: body.persist === true,
        clear: body.clear === true,
        actor: actorContext(req),
        reason: 'api_manual_write',
      });
      return json(res, status, payload);
    }

    // --- T-0099 NOT-HALT (emergency stop) -------------------------------
    // POST /api/control/stop: „als ob die Kiste aus ist“ (Christin 10.11.2026,
    // „Ja, Not-Halt heißt auch die Punkte von §51 usw.“) — KEINE Hardware-Writes
    // mehr, auch nicht §51, DV-Abregelung, §14a oder SoC-Boden; jede DVhub-eigene
    // Vorgabe wird einmal zurückgenommen (services/emergency-stop/policy.js). Order matters:
    //   1. set the flag FIRST (no write can race in between),
    //   2. then the one-shot releases of DVhub's own settings. The grid setpoint
    //      is NOT written (Christin 10.11.2026: „Netz-Sollwert – das was in
    //      Victron drinsteht – nichts ändern.“) — until bd18f099 this step wrote
    //      gridSetpointW=0 via source 'emergency_stop'; the gate now blocks it.
    // No auto-resume: the flag never expires; only POST /api/control/resume
    // (or deleting control_state.json) lifts it.
    // Kernlogik in services/control-commands.js (setEmergencyStop) — geteilt mit
    // der MQTT-Steuerung (cmd/emergency_stop).
    if (url.pathname === '/api/control/stop' && req.method === 'POST') {
      const { status, ...payload } = await setEmergencyStop(ctx, { on: true, actor: actorContext(req) });
      return json(res, status, payload);
    }

    if (url.pathname === '/api/control/resume' && req.method === 'POST') {
      const { status, ...payload } = await setEmergencyStop(ctx, { on: false, actor: actorContext(req) });
      return json(res, status, payload);
    }

    // --- M14b Feldtest: Abregelung testen (X min) ------------------------
    // „Negativpreis-" bzw. „Direktvermarkter-Abregelung testen" über GENAU den
    // echten Ernstfallpfad (priceNegative / setForcedOff) mit selbst-ablaufendem
    // Lease. Kernlogik in services/curtailment-test.js. GET liefert Status +
    // 1-s-Protokoll; der STOP-Endpunkt bricht früher ab (das Lease liefe sonst ab).
    if (url.pathname === '/api/control/curtailment-test' && req.method === 'GET') {
      if (!ctx.curtailmentTest) return json(res, 503, { ok: false, error: 'curtailment test not available' });
      const { status, ...payload } = ctx.curtailmentTest.getStatus();
      return json(res, status, payload);
    }
    if (url.pathname === '/api/control/curtailment-test' && req.method === 'POST') {
      if (!ctx.curtailmentTest) return json(res, 503, { ok: false, error: 'curtailment test not available' });
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const { status, ...payload } = ctx.curtailmentTest.start({
        mode: String(body.mode || ''),
        minutes: Number(body.minutes),
        blockCharge: body.blockCharge === true,
        actor: actorContext(req),
      });
      return json(res, status, payload);
    }
    if (url.pathname === '/api/control/curtailment-test/stop' && req.method === 'POST') {
      if (!ctx.curtailmentTest) return json(res, 503, { ok: false, error: 'curtailment test not available' });
      const { status, ...payload } = ctx.curtailmentTest.stop({ actor: actorContext(req) });
      return json(res, status, payload);
    }

    // --- VPN Endpoints ---
    if (url.pathname === '/api/vpn/status' && req.method === 'GET') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });
      return json(res, 200, ctx.vpnManager.getStatus());
    }

    if (url.pathname === '/api/vpn/config' && req.method === 'GET') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });
      const details = await ctx.vpnManager.getConfigDetails();
      return json(res, 200, details);
    }

    if (url.pathname === '/api/vpn/start' && req.method === 'POST') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });
      // Plan 08-09 Task 2: VPN start/stop/restart are operator-initiated
      // network changes that need a durable audit trail with actor context.
      const actor = actorContext(req);
      try {
        await ctx.vpnManager.start();
        const status = ctx.vpnManager.getStatus();
        pushLog('vpn_started', {
          profile: status?.profileName ?? state.vpn?.profileName ?? null,
          status: status?.status ?? null,
        }, actor);
        return json(res, 200, { ok: true, status: status.status });
      } catch (e) {
        pushLog('vpn_start_error', { error: e.message }, actor);
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/vpn/stop' && req.method === 'POST') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });
      const actor = actorContext(req);
      try {
        await ctx.vpnManager.stop();
        pushLog('vpn_stopped', {
          profile: ctx.vpnManager.getStatus()?.profileName ?? state.vpn?.profileName ?? null,
        }, actor);
        return json(res, 200, { ok: true });
      } catch (e) {
        pushLog('vpn_stop_error', { error: e.message }, actor);
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/vpn/restart' && req.method === 'POST') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });
      const actor = actorContext(req);
      try {
        await ctx.vpnManager.restart();
        const status = ctx.vpnManager.getStatus();
        pushLog('vpn_restarted', {
          profile: status?.profileName ?? state.vpn?.profileName ?? null,
          status: status?.status ?? null,
        }, actor);
        return json(res, 200, { ok: true, status: status.status });
      } catch (e) {
        pushLog('vpn_restart_error', { error: e.message }, actor);
        return json(res, 500, { ok: false, error: e.message });
      }
    }

    if (url.pathname === '/api/vpn/history' && req.method === 'GET') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      const vpnEvents = state.log
        .filter(e => e.event && e.event.startsWith('vpn_'))
        .slice(-50);
      return json(res, 200, vpnEvents);
    }

    if (url.pathname === '/api/vpn/config/upload' && req.method === 'POST') {
      if (!requirePro(req, res, 'vpn-manager')) return;
      if (!ctx.vpnManager) return json(res, 503, { ok: false, error: 'vpn module not available' });

      const contentType = req.headers['content-type'] || '';

      // Support both multipart and JSON upload
      if (contentType.includes('multipart/form-data')) {
        const boundaryMatch = contentType.match(/boundary=([^\s;]+)/);
        if (!boundaryMatch) return json(res, 400, { ok: false, error: 'missing boundary' });

        const rawBody = await readRawBody(req, 2 * 1024 * 1024); // 2MB limit
        const parts = parseMultipartBody(rawBody, boundaryMatch[1]);

        const configPart = parts.find(p =>
          p.name === 'ovpn' || p.name === 'config' ||
          (p.filename && (p.filename.endsWith('.ovpn') || p.filename.endsWith('.conf')))
        );
        if (!configPart) return json(res, 400, { ok: false, error: 'missing config file part (.ovpn or .conf)' });

        const certFiles = {};
        for (const p of parts) {
          if (p.name === 'ca' || (p.filename && p.filename === 'ca.crt')) certFiles.ca = p.data;
          if (p.name === 'cert' || (p.filename && p.filename === 'client.crt')) certFiles.cert = p.data;
          if (p.name === 'key' || (p.filename && p.filename === 'client.key')) certFiles.key = p.data;
          if (p.name === 'ta' || (p.filename && p.filename === 'ta.key')) certFiles.ta = p.data;
          if (p.name === 'secrets' || (p.filename && p.filename === 'ipsec.secrets')) certFiles.secrets = p.data;
        }

        // Plan 09-05 Task 4: audit BEFORE persisting. fingerprint =
        // sha256(file).slice(0, 16) per D-04 convention — same length as the
        // Plan 09-01 tokenFingerprint output so audit-log filters work
        // uniformly across token + VPN rows. The fingerprint lets an operator
        // verify "is this the same config we uploaded last week?" without
        // ever logging the key material itself (T-9-05-02).
        // Single-threaded HTTP handler: the buffer fingerprinted IS the buffer
        // persisted (T-9-05-04 no TOCTOU window).
        const mpSizeBytes = Buffer.byteLength(configPart.data, 'utf8');
        const mpFingerprint = crypto.createHash('sha256').update(configPart.data).digest('hex').slice(0, 16);
        pushLog('vpn_config_uploaded', {
          actor: req.headers['x-actor'] || 'admin',
          actorIp: deriveClientIp(req, getCfg()),
          sizeBytes: mpSizeBytes,
          fingerprint: mpFingerprint,
          protocol: getCfg()?.vpn?.protocol || null
        }, { ...actorContext(req), severity: 'info' });

        const result = await ctx.vpnManager.importConfig(configPart.data, certFiles);
        return json(res, result.ok ? 200 : 400, result);
      }

      // JSON body: { ovpn/config: "...", ca: "...", cert: "...", key: "...", secrets: "..." }
      const body = await readJsonBody(req, res);
      if (body === null) return;
      const configContent = body.ovpn || body.config;
      if (!configContent) return json(res, 400, { ok: false, error: 'missing ovpn/config field' });

      // Plan 09-05 Task 4: audit the JSON-upload path the same way as the
      // multipart path. 16-hex fingerprint matches D-04. body.protocol
      // (optional) is recorded when present; otherwise falls back to the
      // current cfg.vpn.protocol.
      const jsonSizeBytes = Buffer.byteLength(String(configContent), 'utf8');
      const jsonFingerprint = crypto.createHash('sha256').update(String(configContent)).digest('hex').slice(0, 16);
      pushLog('vpn_config_uploaded', {
        actor: req.headers['x-actor'] || 'admin',
        actorIp: deriveClientIp(req, getCfg()),
        sizeBytes: jsonSizeBytes,
        fingerprint: jsonFingerprint,
        protocol: body?.protocol || getCfg()?.vpn?.protocol || null
      }, { ...actorContext(req), severity: 'info' });

      const result = await ctx.vpnManager.importConfig(configContent, {
        ca: body.ca || null,
        cert: body.cert || null,
        key: body.key || null,
        ta: body.ta || null,
        secrets: body.secrets || null
      });
      return json(res, result.ok ? 200 : 400, result);
    }

    // Phase 07 FORE-10 / D-A5 (re-scoped): pvnode client-side quota counter exposure.
    // GET /api/forecast/pvnode/quota — read-only, auth-gated.
    if (url.pathname === '/api/forecast/pvnode/quota' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      try {
        const q = await ctx.pvnodeQuota?.getUsed();
        return json(res, 200, q || { used: 0, limit: 1000, remaining: 1000, month_utc: null });
      } catch (e) {
        return json(res, 500, { error: e.message });
      }
    }

    // Phase 07 FORE-10 / D-A3: admin-triggered 6-month pvnode /v1/history backfill.
    // POST /api/admin/backfill — dual gate (isLanSafeRequest + checkAuth) + V5 input
    // validation (ISO YYYY-MM-DD, from <= to inclusive per REVIEWS H8) + 409 on concurrent
    // run. Fire-and-forget; progress polled via /api/admin/backfill/status.
    if (url.pathname === '/api/admin/backfill' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      try {
        if (!ctx.pvnodeBackfill) {
          return json(res, 503, { error: 'pvnode_backfill_service_unavailable' });
        }
        let body = {};
        try {
          const raw = await readRawBody(req, 4096);
          if (raw) body = JSON.parse(raw);
        } catch {
          return json(res, 400, { error: 'invalid_json_body' });
        }
        const { from, to } = body || {};

        // V5 input validation — strict ISO date YYYY-MM-DD
        const isoDatePattern = /^\d{4}-\d{2}-\d{2}$/;
        if (!isoDatePattern.test(from) || !isoDatePattern.test(to)) {
          return json(res, 400, { error: 'from and to must be YYYY-MM-DD' });
        }
        // REVIEWS H8: chunk bounds are inclusive-inclusive, so from == to is a valid
        // 1-day backfill. Only reject when from is strictly greater than to.
        if (from > to) {
          return json(res, 400, { error: 'from must be <= to' });
        }

        const currentStatus = ctx.pvnodeBackfill?.getStatus();
        if (currentStatus?.state === 'running') {
          return json(res, 409, { error: 'backfill_already_running', status: currentStatus });
        }

        // Plan 09-05 Task 3: audit envelope BEFORE the fire-and-forget job
        // starts. The matching backfill_finished is emitted from
        // pvnode-backfill.js run()'s completion path (success/partial/error
        // are all covered there with consistent kind='pvnode').
        pushLog('backfill_started', {
          kind: 'pvnode',
          actor: req.headers['x-actor'] || 'admin',
          actorIp: deriveClientIp(req, getCfg()),
          range: { from, to }
        }, { ...actorContext(req), severity: 'info' });

        // Fire-and-forget; status polled via GET /api/admin/backfill/status
        ctx.pvnodeBackfill.run({ from, to })
          .catch(err => pushLog?.('pvnode_backfill_error_uncaught', { error: err?.message || String(err) }));

        return json(res, 202, { status: 'started', from, to });
      } catch (e) {
        return json(res, 500, { error: e.message });
      }
    }

    // Phase 07 FORE-10 / D-A3: backfill progress status.
    // GET /api/admin/backfill/status — auth-gated (non-mutating).
    if (url.pathname === '/api/admin/backfill/status' && req.method === 'GET') {
      if (!checkAuth(req, res)) return;
      try {
        const status = ctx.pvnodeBackfill?.getStatus() || { state: 'unavailable' };
        return json(res, 200, status);
      } catch (e) {
        return json(res, 500, { error: e.message });
      }
    }

    // Phase 18-01c: forecast_accuracy backfill (seeds the accuracy history after install).
    // POST /api/admin/accuracy-backfill body: { days?: 14 } — runs the existing
    // evaluateAndWrite for each of the last N days (default 14). Idempotent: the
    // INSERT inside evaluateAndWrite is ON CONFLICT DO UPDATE keyed on
    // (forecast_type, model, evaluation_date), so repeat runs just refresh values.
    // Synchronous (not fire-and-forget) — the loop is bounded (max ~30 dates) and
    // each evaluatePerProvider is fast; an operator wants the result immediately.
    if (url.pathname === '/api/admin/accuracy-backfill' && req.method === 'POST') {
      if (!checkAuth(req, res)) return;
      try {
        const tracker = ctx.forecastService?.accuracyTracker;
        if (!tracker?.evaluateAndWrite) {
          return json(res, 503, { error: 'accuracy_tracker_unavailable' });
        }
        let body = {};
        try {
          const raw = await readRawBody(req, 4096);
          if (raw) body = JSON.parse(raw);
        } catch {
          return json(res, 400, { error: 'invalid_json_body' });
        }
        const days = Math.min(Math.max(Number(body.days) || 14, 1), 30);

        const results = [];
        const today = new Date();
        today.setUTCHours(0, 0, 0, 0);
        for (let i = days; i >= 1; i--) {
          const d = new Date(today);
          d.setUTCDate(d.getUTCDate() - i);
          const dateStr = d.toISOString().slice(0, 10);
          try {
            const daily = await tracker.evaluateAndWrite(dateStr);
            results.push({ date: dateStr, ok: true, daily });
          } catch (err) {
            results.push({ date: dateStr, ok: false, error: err?.message ?? String(err) });
          }
        }
        pushLog('accuracy_backfill_done', {
          actor: req.headers['x-actor'] || 'admin',
          actorIp: deriveClientIp(req, getCfg()),
          days,
          okCount: results.filter(r => r.ok).length
        }, { ...actorContext(req), severity: 'info' });
        return json(res, 200, { days, results });
      } catch (e) {
        return json(res, 500, { error: e.message });
      }
    }

    // Unmatched route -- return false so orchestrator can fall through to static files
    return false;
  }

  // Expose response builders to orchestrator for buildCurrentStatusPayload
  // (ctx is mutable -- orchestrator reads these after createApiRoutes returns)
  ctx.costSummary = costSummary;
  ctx.userEnergyPricingSummary = userEnergyPricingSummary;

  // A-1 (Go-Live-Review 2026-06-10): expose the canonical request gate so the
  // orchestrator can protect routes that are dispatched OUTSIDE handleRequest —
  // specifically the /eosdash/* reverse-proxy (server.js dispatches it before
  // handleRequest). Without this, /eosdash/* (which fronts the EOS optimizer =
  // battery-control config) was reachable with NO auth and NO rate-limit from
  // anywhere that could hit the port. Returns true when the request passed both
  // rate-limit and auth (caller proceeds); false means a response was already
  // written (caller MUST return). Honours the SAME security.lanTrust model as
  // every /api/ route, so eosdash inherits restricted/strict automatically.
  //
  // Review 2026-10-25 (P2): dazu dieselbe Host-Allowlist und dieselbe
  // Herkunftsprüfung für schreibende Aufrufe wie bei /api/* — vorher konnte
  // jede Webseite per Formular-POST die EOS-Konfiguration hinter EOSdash
  // ändern. Die eingebettete EOSdash-Oberfläche schickt ihre eigene Herkunft
  // (gleicher Name und Port wie DVhub) und kommt unverändert durch.
  function enforceRequestGate(req, res) {
    const cfg = getCfg();
    const hostVal = getRequestHost(req, cfg);
    let pathname = req.url || '';
    try { pathname = new URL(req.url, 'http://x').pathname; } catch { /* roh */ }
    if (!isHostAllowed(hostVal, cfg)) {
      pushLog('host_header_rejected', {
        host: hostVal,
        forwarded: !!req.headers?.['x-forwarded-host'],
        trustProxy: cfg.trustProxy === true,
        path: pathname,
      });
      json(res, 400, { ok: false, error: 'host_not_allowed' });
      return false;
    }
    if (!checkWriteOrigin(req, res, pathname)) return false;
    if (!checkRateLimit(req, res)) return false;
    if (!checkAuth(req, res)) return false;
    return true;
  }

  return { handleRequest, serveStatic, enforceRequestGate, trackSupportTunnelWrite };
}
