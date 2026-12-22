import path from 'node:path';
import { applySystemTimeZone } from './services/system-timezone.js';
import http from 'node:http';
import { isInternalHost } from './services/host-address.js';
import { outboundFetch } from './services/outbound-fetch.js';
import https from 'node:https';
import fs from 'node:fs';
import os from 'node:os';
import crypto from 'node:crypto';
import { execFile, spawn } from 'node:child_process';
import { promisify } from 'node:util';
import { fileURLToPath } from 'node:url';
import {
  collectChangedPaths,
  detectRestartRequired,
  getConfigDefinition,
  loadConfigFile,
  normalizeConfigInput,
  saveConfigFile
} from './config-model.js';
import { resolveCurrentBatteryCapacityWh } from './battery-stages.js';
import { createTelemetryStorePg, ensurePgSchema, runPendingMigrations } from './telemetry-store-pg.js';
import { upgradeTimescaleIfPending } from './services/timescale-ext-auto.js';
import { createPool, connectWithRetry } from './db-client.js';
import {
  buildLiveTelemetrySamples
} from './telemetry-runtime.js';
import { computeManagedLoad, DEFAULT_FRESHNESS_SECONDS, DEFAULT_HOME_GEOFENCE } from './managed-load.js';
import {
  createControlEventBuffer,
  createTelemetryWriteBuffer,
  isRetryableWriteError
} from './runtime-performance.js';
import { createRuntimeCommandRequest, validateRuntimeCommand } from './runtime-commands.js';
import {
  buildRuntimeSnapshot,
  applyRuntimeEosRun,
  applyRuntimeStorage,
  applyRuntimeSungrowWarnings
} from './runtime-state.js';
import { RUNTIME_MESSAGE_TYPES, startRuntimeWorker, createRuntimeCommandClient, attachRuntimeCommandServer } from './runtime-worker-protocol.js';
import { createDirectNotifier, notifyDirectHandler } from './services/notifications/direct-relay.js';
import { createHistoryApiHandlers, createHistoryRuntime } from './history-runtime.js';
// Phase 09.3-01: history-viz aggregator factory (per-card endpoints under
// /api/history/viz/*). Wired into ctx after telemetryStore + db are available.
import { createHistoryVizAggregator } from './services/history-viz/aggregator.js';
import { createInverterEfficiencyDaily } from './services/inverter-efficiency/daily.js';
import { createInverterCurveCalibrator } from './services/inverter-efficiency/calibrator.js';
import { createStorageEfficiencyDaily, loadStorageEfficiency, storageEfficiencyCapability } from './services/inverter-efficiency/storage.js';
import { createCoverageBackfill } from './services/history-backfill/coverage.js';
import { createPvAcBackfill } from './services/history-backfill/pv-ac.js';
import { createLogRetention } from './services/log-retention.js';
import { applyDbTuning, dbBudgetMb, tuneTimescale, dbPoolMax, fileWalOwner } from './services/db-tuning.js';
import { createMemoryWatch, trackRequest } from './services/memory-watch.js';
import { createStorageGuard } from './services/storage-guard.js';
import { readPgDataDirectory } from './services/storage-mounts.js';
import { startupProfile as storageStartupProfile } from './services/storage-profile.js';
import { createTelemetryTiers } from './services/telemetry-tiers.js';
import { createEnergyChartsMarketValueService } from './energy-charts-market-values.js';
import {
  APPLICABLE_VALUE_TICK_MS,
  applicableValuesNeeded,
  createBundesnetzagenturApplicableValueService
} from './bundesnetzagentur-applicable-values.js';
import { createPvgisExpectedProductionService } from './pvgis-expected-production.js';
import { restoreRedacted, redactUrlCreds } from './config-redaction.js';
import { readAppVersionInfo } from './app-version.js';
import { computeUiBuildId } from './ui-build.js';
import {
  createMarketAutomationBuilder
} from './market-automation-builder.js';
import { createScheduleEvaluator } from './schedule-eval.js';
import { createCurtailmentTest } from './services/curtailment-test.js';
import { createEvccIntegration } from './evcc-integration.js';
import { createPvStringsService } from './services/pv-strings/index.js';
import {
  buildSunTimesCacheKey,
  isSunTimesCacheStale,
  readSunTimesCacheStore,
  writeSunTimesCacheStore
} from './sun-times-cache.js';
import { buildSunTimesYearCache, computeSunriseSunset } from './sun-times-compute.js';
import {
  sanitizePersistedScheduleRules,
  mergeLoadedScheduleRules
} from './schedule-runtime.js';
import { createHistoryImportManager, sleepMs } from './history-import.js';
import { createModbusTransport, modbusPacingFromConfig, modbusFramingFromConfig } from './transport-modbus.js';
import { createMqttTransport } from './transport-mqtt.js';
import { discoverSystems as discoverConfiguredSystems } from './system-discovery.js';
import {
  nowIso,
  gridDirection,
  shouldAlarmTelemetryDown,
  inferLogLevel
} from './server-utils.js';
// Item 25-03: atomarer Schreibpfad für die NOT-HALT-Persistenz (tmp+rename).
// Eigenes server-freies Modul, damit der Helper unit-testbar bleibt, ohne den
// HTTP-Server zu booten (server-utils.js ist bewusst importfrei).
import { atomicWriteControlState, readControlState } from './control-state-io.js';
import { createModbusServer } from './modbus-server.js';
import { createDvLimitController, ctrlDeadlinePassed } from './dv-interface-luox.js';
import { stampMono, monoNow } from './services/mono-clock.js';
import { createFeedInLimitArbiter } from './services/feed-in-limit-arbiter.js';
import { keepLastPlantSize } from './services/pv-plants.js';
import { setNotHaltProbe } from './services/emergency-stop/policy.js';
import { createFeedInCap } from './services/feed-in-cap/index.js';
import { pricingPeriodEndWarning } from './services/pricing-period-warning.js';
import { createPeakShaving } from './services/peak-shaving/index.js';
import { createGridConnectionGuard, wallboxGridCapW } from './services/grid-connection/index.js';
import { createEebusService } from './services/eebus/index.js';
import { createParagraph14aService } from './services/paragraph14a/index.js';
import { createClockCheck } from './services/clock-check.js';
import { createEpexFetcher } from './epex-fetch.js';
import { createPoller, loadEnergy } from './polling.js';
// T-CROSSCHECK (2026-07-25): Zweitquellen-Kreuzprobe gegen den MQTT-Dienst der
// Anlage — die einzige Quelle außerhalb von dbus-modbustcp.
import { createMqttCrossCheck } from './services/mqtt-crosscheck.js';
// Phase 09.2 D-01..D-05 — per-system health tracker (factory wired in
// telemetry IIFE below; persistSnapshot hook lives in gracefulShutdown).
import { createIntegrationsHealthTracker } from './services/integrations-health-tracker.js';
import {
  createApiRoutes,
  SECURITY_HEADERS,
  resolveCorsAllowedOrigin,
  // Plan 09-06 (D-06): metric instrument hooks — call sites in server.js
  // (pushLog audit branch) + polling.js use these to record dvhub_* counters.
  auditLogEntriesTotal,
  isAllowedAuditMetricEvent
} from './routes-api.js';
import { createVpnManager } from './vpn-manager.js';
// Plan 09-06 (D-08): services/log.js wrapper around console.* — the in-server.js
// monitoring-heartbeat block (~startMonitoringHeartbeat) is the 6th D-08 heavy
// hitter (the 5 standalone modules are polling.js, services/forecast/index.js,
// vpn-manager.js, transport-modbus.js — see CONTEXT.md D-08).
import { info as logInfo, warn as logWarn, logger as appLogger } from './services/log.js';
// Plan 09-07: Shared safeInterval helper. configureSafeAsync({logger, pushLog})
// is called once below, after pushLog is in scope, BEFORE any service.start()
// fires its first interval tick. No console.error fallback — the helper throws
// loudly if misordered. Hard dep on 09-06 (services/log.js).
import { configureSafeAsync, safeInterval } from './services/safe-async.js';
// T-0113 Tier 3: customer-controlled reverse-SSH support tunnel.
import { createSupportTunnel, supportWebPort } from './services/support-tunnel.js';
import { startSupportWebListener } from './services/support-web-listener.js';
// T-INSTALLER-PORTAL: Installateur-Portal-Anbindung (Zertifikats-Kopplung +
// Challenge/Response-Login für /api/installer/* in routes-api.js).
import { createInstallerPortal } from './services/installer-portal.js';
// T-INSTALLER-PORTAL: ausgehender Kopplungspfad (NAT-Modell) — die Anlage
// pollt das Online-Portal, Kommandos (Tunnel/Updates) kommen über denselben
// Strang zurück.
import { createInstallerPortalClient } from './services/installer-portal-client.js';
import { createMobileLink, LAN_WS_PATH as MOBILE_LINK_WS_PATH } from './services/mobile-link/agent.js';
import { WebSocketServer as MobileLinkWss } from 'ws';
import { WS_SERVER_OPTIONS as MOBILE_LINK_WS_OPTIONS } from './services/mobile-link/relay-core.js';
// Datenspende (COMSYS, RWTH Aachen): Opt-in-Spende von Leistungs-Zeitreihen
// an das Forschungsprojekt — ausgehend, ab Werk aus.
import { createDatenspende } from './services/datenspende/index.js';
import { createOrtsnetz } from './services/ortsnetz/index.js';
import { createVictronGxDevices } from './services/victron-gx/devices.js';
import { createVehicleEvcc } from './services/vehicle-evcc/index.js';
import { createTariffProviderService } from './services/tariff-provider/index.js';
import { createLuoxService } from './services/tariff-provider/luox-service.js';
// Messwert-Eingang HA/Loxone per HTTP-Push (Push-Schlüssel in DATA_DIR).
import { createInputPush } from './services/input-push.js';
// Plan 09-06 (D-06): prom-client is the SINGLE QUAL-03 exception for Phase 9.
// Battle-tested Prometheus client (~30KB minified) — preferred over hand-rolling
// the exposition format. No other Phase 9 plan adds dependencies. Imported here
// only so the dependency is exercised at server boot (the active instrumentation
// lives in routes-api.js, which owns the Registry + instruments).
// eslint-disable-next-line no-unused-vars
import promClient from 'prom-client';
import { createForecastService } from './services/forecast/index.js';
// Phase 07 Plan 07-04: Wave-2 forecast services wired directly in server.js so routes-api.js
// can consume them via ctx.forecastSnapshots / ctx.pvnodeBackfill / ctx.pvnodeQuota.
import { createForecastSnapshots } from './services/forecast/forecast-snapshots.js';
import { createPvnodeBackfill } from './services/forecast/pvnode-backfill.js';
import { createPvnodeQuota } from './services/forecast/pvnode-quota.js';
// Phase 19 Plan 19-01: Forecast Inspector — read-only diagnostic factory.
import { createInspector } from './services/forecast/inspector.js';
import { createCurtailmentService, createRecalibrationRequester } from './services/curtailment/index.js';
// Phase 19 Plan 19-05: dedicated 5s-timeout EOS adapter for the Inspector read
// path (T-19-05 mitigation — Pitfall 7 in 19-RESEARCH). The optimizer pipeline
// keeps its own 30s adapter (instantiated inside services/optimizer/index.js).
import { createEosAdapter as createEosAdapterForInspector } from './services/optimizer/eos-adapter.js';
import { createEosEvccBridge } from './services/optimizer/eos-evcc-bridge.js';
import { createEosDeviceBridge } from './services/optimizer/eos-device-bridge.js';
import { createEvChargingProbe } from './services/wallbox/ev-charging.js';
import { createChargerStatusPoller } from './services/wallbox/charger-status.js';
import { createEosMonitor } from './services/optimizer/eos-monitor.js';
import { createEosRestarter } from './services/optimizer/eos-restarter.js';
import { writeSharedDvhubUrl } from './services/container-shared.js';
import { resolveEosProxy, setEosRemoteFacadeUrl } from './services/optimizer/eos-adapter.js';
import { createDeviceActuator } from './services/devices/actuator.js';
import { loadSchedulableDevices } from './services/devices/schedulable.js';
import { createOpenEvseAdapter, createGoeAdapter, createWattpilotAdapter, createVictronEvcsAdapter, createEvccAdapter } from './services/wallbox/adapters.js';
import { createMypvRegulator } from './services/devices/mypv-regulator.js';
import { victronWallboxBlocked, victronProfileListReadable, VICTRON_WALLBOX_BLOCKED_TEXT } from './services/wallbox/victron-host.js';
import { createMainWallbox } from './services/wallbox/main-wallbox.js';
import { createOpenWbAdapter } from './services/wallbox/openwb.js';
import { createEebusWallboxAdapter } from './services/wallbox/eebus-wallbox.js';
import { createCharxAdapter } from './services/wallbox/charx.js';
import { createWarpAdapter } from './services/wallbox/warp.js';
import { createOcppAdapter } from './services/wallbox/ocpp.js';
import { createKebaAdapter } from './services/wallbox/keba.js';
import { createHeidelbergAdapter } from './services/wallbox/heidelberg.js';
import { createBenderAdapter } from './services/wallbox/bender.js';
import { createSaliaAdapter } from './services/wallbox/salia.js';
import { createPeblarAdapter } from './services/wallbox/peblar.js';
import { createNrgkickAdapter } from './services/wallbox/nrgkick.js';
import { createAblAdapter } from './services/wallbox/abl.js';
import { createSmartwbAdapter } from './services/wallbox/smartwb.js';
import { createNexblueAdapter } from './services/wallbox/nexblue.js';
import { createSmartevseAdapter } from './services/wallbox/smartevse.js';
import { createEm2goAdapter, createDaheimladenAdapter } from './services/wallbox/em2go.js';
import { createSchneiderAdapter } from './services/wallbox/schneider.js';
import { createPhoenixAdapter } from './services/wallbox/phoenix.js';
import { createWallboxAdapterCache } from './services/wallbox/adapter-cache.js';
import { createOcppServer } from './services/wallbox/ocpp-server.js';
import { createEvWatch } from './services/optimizer/ev-watch.js';
import { createVehiclePull } from './services/vehicle-pull/index.js';
import { resolveEvPlugged, createEvSocMemory, createMaxStopSoc } from './services/optimizer/ev-soc.js';
import { evMaxStopSocPct } from './services/optimizer/ev-targets.js';
import { fetchApprovedOhmPlan } from './services/optimizer/eos-ohmrakel.js';
import { createEosConfigSync } from './services/optimizer/eos-config-sync.js';
import { setpointFollowHeartbeat } from './services/setpoint-follow-watchdog.js';
import { createWriteDayMirror } from './services/inverter/sungrow-forced-guard.js';
import { energyBalanceBattery } from './services/energy-balance-battery.js';
import { createGridShareTracker } from './services/optimizer/grid-share.js';
import { createGridSharePollTick } from './services/optimizer/grid-share-poll.js';
import { createMultiGx, createEosResyncOnAvailability } from './services/multi-gx/index.js';
import { createSungrowSecond } from './services/inverter/sungrow-second.js';
import { createModbusHealth } from './services/inverter/modbus-health.js';
import { createLegacyGate } from './services/gate/legacy.js';
import { createEosForecastBridge } from './services/optimizer/eos-forecast-bridge.js';
import { createPriceOutlookService } from './services/optimizer/price-outlook.js';
import { createEosRemoteFacade, eosRemoteActive, readEosPin, readEosBuildInfo, EOS_REMOTE_FACADE_PORT } from './services/optimizer/eos-remote.js';
import { createOptimizerService, eosPlanKeepMs, lastEosPlanPath, readLastEosPlan } from './services/optimizer/index.js';
import { createOptimizerRuleStore, optimizerRulesPath, readOptimizerRules, createScheduleRuleStore, scheduleRulesPath, readScheduleRules } from './services/optimizer/rule-store.js';
import { createFamilyService } from './services/family/index.js';
import { createMqttHub } from './services/mqtt/index.js';
import { createMqttPublisher } from './services/mqtt/publisher.js';
import { createMqttTopicObserver } from './services/mqtt/topic-observer.js';
import { publishHaDiscoveryTopics, clearHaDiscoveryTopics } from './services/mqtt/ha-discovery.js';
import { createTeslamateSubscriber } from './services/mqtt/teslamate.js';
import { createMqttCommandSubscriber } from './services/mqtt/command-subscriber.js';
import { createFamilyMqttTiles } from './services/mqtt/family-tiles.js';
import { createVehicleMqtt } from './services/mqtt/vehicle-mqtt.js';
import { applyManualControlWrite, setEmergencyStop, applyEvConfigPatch } from './services/control-commands.js';
import { createDeviceService } from './services/devices/index.js';
import { createNotificationService } from './services/notifications/index.js';
// Phase 17 Plan 03 — license-service bootstrap. Sync state-load runs in the
// IS_RUNTIME_PROCESS block right after loadEnergy(); async start() (the 24h
// poller) chains after notificationService.start() so on-revoke notifications
// reach configured providers.
import { createLicenseService } from './services/license/index.js';
import { createDbBackupScheduler } from './services/db-backup-scheduler.js';
import { createEosdashProxy, isEosdashRequest } from './services/eosdash-proxy.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const CONFIG_PATH = process.env.DV_APP_CONFIG || path.join(__dirname, 'config.json');
const execFileAsync = promisify(execFile);
import { runMigrations, checkSystemRequirements } from './migration-runner.js';

// Run config migrations before loading config
const migrationResult = await runMigrations(CONFIG_PATH);
if (migrationResult.applied.length > 0) {
  console.log(`Config migrated: v${migrationResult.fromVersion} → v${migrationResult.toVersion}`);
}
const systemWarnings = checkSystemRequirements();
if (systemWarnings.length > 0) {
  for (const w of systemWarnings) console.warn(`System: ${w.message}`);
}

const CONFIG_DEFINITION = getConfigDefinition();
let loadedConfig = loadConfigFile(CONFIG_PATH);
let rawCfg = loadedConfig.rawConfig;
let cfg = loadedConfig.effectiveConfig;
// Eine Zeitzone für alles (services/system-timezone.js) — schon vor dem ersten Date-Gebrauch.
applySystemTimeZone(cfg);

// Sweep package 6: surface config-load warnings (wrong-typed / out-of-range
// fields caught by config-model's warn-and-continue schema validation). These
// are observability only — a config-shape problem warns and a safe default is
// substituted; it never aborts startup.
if (Array.isArray(loadedConfig.warnings) && loadedConfig.warnings.length > 0) {
  for (const w of loadedConfig.warnings) console.warn(`[config] ${w}`);
}
const SERVICE_ACTIONS_ENABLED = process.env.DV_ENABLE_SERVICE_ACTIONS === '1';

// Plan 08-01 Task 1 (CRITICAL #1): refuse to start with service actions enabled
// but no real apiToken configured — that combination is remote root via /api/admin/*.
// Log only the condition, never the token itself.
if (SERVICE_ACTIONS_ENABLED && (!cfg.apiToken || typeof cfg.apiToken !== 'string' || cfg.apiToken.length < 16)) {
  console.error('[FATAL] apiToken missing or too short (<16 chars) while DV_ENABLE_SERVICE_ACTIONS=1 — refusing to start');
  process.exit(1);
}
if (!cfg.apiToken || cfg.apiToken === '') {
  console.warn('[WARN] apiToken is empty — all authenticated endpoints will return 503 until token is configured');
}

const SERVICE_NAME = process.env.DV_SERVICE_NAME || 'dvhub.service';
const SERVICE_USE_SUDO = process.env.DV_SERVICE_USE_SUDO !== '0';
const DATA_DIR = process.env.DV_DATA_DIR || '';

// Plan 08-06 Task 2 Step 2: setup wizard one-shot bootstrap token.
// On first boot with no apiToken, generate a random token and write it to
// ${DATA_DIR}/bootstrap.token (mode 0600). The legitimate operator reads this
// via SSH and supplies it as `x-bootstrap-token` when POSTing to /api/config to
// set the initial apiToken. /api/config (routes-api.js) deletes the file after
// a successful setup save, closing the takeover window. Without this gate, any
// LAN client could race to set apiToken because LAN bypasses checkAuth.
const BOOTSTRAP_TOKEN_PATH = path.join(DATA_DIR || __dirname, 'bootstrap.token');
if (!cfg.apiToken || cfg.apiToken === '') {
  if (!fs.existsSync(BOOTSTRAP_TOKEN_PATH)) {
    try {
      const bootstrap = crypto.randomBytes(24).toString('hex');
      fs.writeFileSync(BOOTSTRAP_TOKEN_PATH, bootstrap + '\n', { mode: 0o600 });
      console.log(`[setup] bootstrap.token written to ${BOOTSTRAP_TOKEN_PATH} (mode 0600).`);
      console.log('[setup] read it via SSH and pass as `x-bootstrap-token` header to POST /api/config when setting apiToken.');
    } catch (e) {
      console.error('[setup] could not write bootstrap.token:', e.message);
    }
  } else {
    console.warn(`[setup] bootstrap.token already present at ${BOOTSTRAP_TOKEN_PATH} — supply that value as x-bootstrap-token`);
  }
}
const APP_VERSION = readAppVersionInfo({ appDir: __dirname });
// T-0423: Build-Kennung der Oberfläche (Version + Inhalt von public/), als
// Kopfzeile X-DVhub-Build an jeder JSON-Antwort — die offene Seite lädt nach
// einem Update neu (public/build-watch.js).
let APP_BUILD = null;
try { APP_BUILD = computeUiBuildId({ appDir: __dirname, versionLabel: APP_VERSION.versionLabel }); } catch (e) { console.warn('[ui-build] Kennung nicht berechnet:', e?.message || e); }
const APPLICABLE_VALUES_CACHE_PATH = path.join(
  DATA_DIR || __dirname,
  'reference-data',
  'bundesnetzagentur-applicable-values.json'
);
const SUN_TIMES_CACHE_PATH = path.join(
  DATA_DIR || __dirname,
  'reference-data',
  'sun-times-cache.json'
);
const LIVE_TELEMETRY_FLUSH_MS = 5000;
// Werte im RAM sammeln und so selten als Paket schreiben (schont SD-Karte und eMMC). Beim Beenden wird alles
// gespeichert, bei einem Stromausfall fehlen höchstens diese Minuten. Unter 15 min bleiben: ab da gilt ein Wert als
// Nachzügler (TIER_DIRTY_MARK_AGE_MS) und würde doppelt verdichtet.
const TELEMETRY_BATCH_DEFAULT_S = 300;
const TELEMETRY_QUEUED = Symbol('telemetry_queued');
const TELEMETRY_BATCH_MAX_S = 600;
function telemetryBatchMs() {
  const s = Number(cfg.telemetry?.writeBatchSec ?? TELEMETRY_BATCH_DEFAULT_S);
  return (Number.isFinite(s) ? Math.min(TELEMETRY_BATCH_MAX_S, Math.max(0, s)) : TELEMETRY_BATCH_DEFAULT_S) * 1000;
}
const MARKET_VALUE_BACKFILL_INTERVAL_MS = 30 * 60 * 1000;
const MARKET_VALUE_BACKFILL_MAX_YEARS_PER_RUN = 2;
// ── Plan 08-05 Task 1: TLS hardening ──────────────────────────────────────
// Minimum TLS version: TLSv1.2 (rejects SSLv3 / TLSv1.0 / TLSv1.1 downgrades).
// The cipher allowlist is the intersection of Mozilla "intermediate" profile
// and Node.js v18+ OpenSSL defaults — all AEAD, all ECDHE, no CBC / 3DES / RC4.
const TLS_MIN_VERSION = 'TLSv1.2';
const TLS_ALLOWED_CIPHERS = [
  'TLS_AES_256_GCM_SHA384',
  'TLS_CHACHA20_POLY1305_SHA256',
  'TLS_AES_128_GCM_SHA256',
  'ECDHE-ECDSA-AES256-GCM-SHA384',
  'ECDHE-RSA-AES256-GCM-SHA384',
  'ECDHE-ECDSA-CHACHA20-POLY1305',
  'ECDHE-RSA-CHACHA20-POLY1305',
  'ECDHE-ECDSA-AES128-GCM-SHA256',
  'ECDHE-RSA-AES128-GCM-SHA256'
].join(':');
const RUNTIME_WORKER_ENABLED = process.env.DVHUB_ENABLE_RUNTIME_WORKER === '1';
const PROCESS_ROLE = process.env.DVHUB_PROCESS_ROLE || (RUNTIME_WORKER_ENABLED ? 'web' : 'monolith');
const IS_WEB_PROCESS = PROCESS_ROLE === 'web' || PROCESS_ROLE === 'monolith';
const IS_RUNTIME_PROCESS = PROCESS_ROLE === 'runtime-worker' || PROCESS_ROLE === 'monolith';

const state = {
  systemWarnings,
  dvRegs: { 0: 0, 1: 0, 3: 0, 4: 0 },
  ctrl: {
    forcedOff: false, offUntil: 0, lastSignal: 'init', updatedAt: Date.now(),
    _dcExportLastWriteAt: 0, _dcExportLogged: false, _dcExportPriceBlockLogged: false,
    // T-0099 NOT-HALT: pauses all DISCRETIONARY hardware writes (whitelist gate
    // in applyControlTarget). Distinct from forcedOff (DV-export lease with
    // auto-expire) — this flag NEVER expires, only an explicit operator resume
    // clears it. Persisted to control_state.json so a service restart cannot
    // silently lift an emergency stop.
    discretionaryWritesPaused: false, pausedAt: 0, pausedBy: null, pausedReason: null, _stopBlockLogged: {}
  },
  keepalive: {
    modbusLastQuery: null,
    appPulse: { periodSec: cfg.keepalivePulseSec }
  },
  meter: { ok: false, updatedAt: 0, raw: [], grid_l1_w: 0, grid_l2_w: 0, grid_l3_w: 0, grid_total_w: 0, error: null },
  victron: {
    updatedAt: 0,
    soc: null,
    batteryPowerW: null,
    pvPowerW: null,
    acPvL1W: null,
    acPvL2W: null,
    acPvL3W: null,
    // Issue #13: zweite AC-PV-Position (nur belegt, wenn victron.acPvSource2 gesetzt)
    acPv2L1W: null,
    acPv2L2W: null,
    acPv2L3W: null,
    pvAcW: null,
    pvTotalW: null,
    gridSetpointW: null,
    minSocPct: null,
    maxDischargeW: null,
    feedExcessDcPv: null,
    dontFeedExcessAcPv: null,
    gridImportW: null,
    gridExportW: null,
    selfConsumptionW: null,
    batteryChargeW: null,
    batteryDischargeW: null,
    solarDirectUseW: null,
    solarToBatteryW: null,
    solarToGridW: null,
    gridDirectUseW: null,
    gridToBatteryW: null,
    batteryDirectUseW: null,
    batteryToGridW: null,
    // Akku der zweiten GX-Anlage (21.10.2026): null bis polling.js sie einbezieht.
    secondBatteryChargeW: null,
    secondBatteryDischargeW: null,
    secondSolarToBatteryW: null,
    secondGridToBatteryW: null,
    secondBatteryToGridW: null,
    secondBatteryDirectUseW: null,
    secondBatterySocPct: null,
    batteryToSecondBatteryW: null,
    secondBatteryToBatteryW: null,
    errors: {},
    // T-0075: per-field timestamp of the last SUCCESSFUL poll (set by polling.js
    // success branch only). Real freshness signal for the discharge floor / D-18.
    fieldUpdatedAt: {}
  },
  scan: { running: false, updatedAt: 0, params: null, rows: [], error: null },
  schedule: {
    rules: Array.isArray(cfg.schedule.rules) ? cfg.schedule.rules : [],
    config: {
      defaultGridSetpointW: cfg.schedule.defaultGridSetpointW,
      defaultChargeCurrentA: cfg.schedule.defaultChargeCurrentA,
      defaultFeedExcessDcPv: cfg.schedule.defaultFeedExcessDcPv ?? 1
    },
    active: { gridSetpointW: null, chargeCurrentA: null, feedExcessDcPv: null },
    lastWrite: { gridSetpointW: null, chargeCurrentA: null, feedExcessDcPv: null },
    manualOverride: {},
    lastEvalAt: 0,
    smallMarketAutomation: {
      lastRunDate: null,
      lastOutcome: 'idle',
      generatedRuleCount: 0
    }
  },
  energy: {
    day: null,
    importWh: 0,
    exportWh: 0,
    costEur: 0,
    revenueEur: 0,
    lastTs: 0
  },
  epex: { ok: false, date: null, nextDate: null, updatedAt: 0, data: [], error: null },
  telemetry: {
    enabled: !!cfg.telemetry?.enabled,
    dbPath: null,
    ok: false,
    lastWriteAt: null,
    lastRollupAt: null,
    lastCleanupAt: null,
    lastError: null
  },
  log: []
};

// ── Transport erstellen (Modbus oder MQTT) ──────────────────────────
const transport = cfg.victron?.transport === 'mqtt'
  ? createMqttTransport(cfg.victron, {
      // DVhub-Schema (HA/Loxone) ohne eigene Broker-URL: den Broker nehmen,
      // den auch der DVhub-MQTT-Hub nutzt (externe brokerUrl oder eingebauter).
      // Den eingebauten Broker gibt es nur, wenn die MQTT-Integration an ist
      // (mqtt.enabled). Sonst kein Default → Transport läuft im reinen
      // HTTP-Push-Modus (Loxone ohne Broker).
      defaultBroker: cfg.mqtt?.brokerUrl
        || (cfg.mqtt?.enabled && cfg.mqtt?.embeddedBroker?.enabled !== false
          ? `mqtt://127.0.0.1:${cfg.mqtt?.embeddedBroker?.port || 1883}` : undefined),
      // Zugangsdaten eines externen Integrations-Brokers mitgeben (der
      // eingebaute braucht keine).
      defaultBrokerAuth: cfg.mqtt?.brokerUrl
        ? { username: cfg.mqtt?.username, password: cfg.mqtt?.password, rejectUnauthorized: cfg.mqtt?.rejectUnauthorized }
        : undefined,
      // Connect-Fehler/Ergebnisse ins Systemprotokoll (pushLog) — sonst ist ein
      // falscher Broker-Port für den Nutzer nur als „MQTT nicht verbunden"-Folge
      // sichtbar, die Ursache aber nie (Kundenfall 2026-09-29).
      onEvent: (event, details, level) => pushLog(event, details, level)
    })
  // E7: Anfrage-Taktung des Herstellerprofils (victron.requestPacing) nur für die Anlagen-Verbindung
  // victron.host:victron.port; ohne Angabe im Profil (alle Stable-Profile) keine Taktung.
  // E12: ebenso der Rahmen (victron.framing "rtu-over-tcp" = transparentes RS485-Gateway); ohne Angabe Modbus TCP.
  // NUR dieser Transport: eine zweite Verbindung zum selben transparenten Gateway (Scan, Sungrow-Slave, zweite GX)
  // bekäme dessen serielle Bytes ebenfalls — deshalb sprechen die anderen Pools immer Modbus TCP.
  : createModbusTransport({ connectTimeoutMs: cfg.victron?.modbusConnectTimeoutMs, pacingFor: modbusPacingFromConfig(() => cfg), framingFor: modbusFramingFromConfig(() => cfg) });

// Separate Modbus-Instanz für Scan-Tool (funktioniert immer über Modbus)
const scanTransport = createModbusTransport({ connectTimeoutMs: cfg.victron?.modbusConnectTimeoutMs });
// Modbus-Wallboxen (KEBA, Heidelberg, …) brauchen echten Modbus, auch wenn die Anlage per
// MQTT angebunden ist — dann teilen sie sich die immer-Modbus-Instanz des Scan-Tools.
const wallboxModbus = () => (transport.type === 'modbus' ? transport : scanTransport);
let telemetryStore = null;
let telemetryStoreSettled = false; // M30 T13: Start der Datenbank abgeschlossen (mit oder ohne Store)
let historyImportManager = null;
let historyRuntime = null;
let historyApi = null;
let energyChartsMarketValueService = null;
// Anzulegende Werte (BNetzA): Quelle wählbar (Standard dvhub.online mit Rückfall
// direkt), nur mit eingetragener PV-Anlage, wöchentlich ohne Neustart (Takt
// unten beim Start). Holen darf nur der Laufzeit-Prozess; der Web-Prozess liest
// den Cache nach (getrennter Betrieb).
const applicableValueService = createBundesnetzagenturApplicableValueService({
  cachePath: APPLICABLE_VALUES_CACHE_PATH,
  getSource: () => cfg.referenceData?.applicableValueSource,
  getCentralBaseUrl: () => cfg.epex?.priceApiUrl || 'https://dvhub.online',
  isNeeded: () => applicableValuesNeeded(cfg),
  getPvPlants: () => cfg.userEnergyPricing?.pvPlants,
  ownsRefresh: IS_RUNTIME_PROCESS,
  pushLog: (event, details, level) => pushLog(event, details, level)
});
// WS3 (2026-05-30): PVGIS expected-production cache for the curtailment KPI.
const PVGIS_EXPECTED_CACHE_PATH = path.join(
  DATA_DIR || __dirname,
  'reference-data',
  'pvgis-expected-production.json'
);
const pvgisExpectedProductionService = createPvgisExpectedProductionService({
  cachePath: PVGIS_EXPECTED_CACHE_PATH,
  getCfg: () => cfg
});
let liveTelemetryBuffer = null;
let controlEventBuffer = null;
let runtimeWorker = null;
let runtimeWorkerSnapshot = null;
let runtimeWorkerStatusPayload = null;
let runtimeWorkerHeartbeatAt = 0;
// Befehle Web-Prozess → Runtime-Worker (getrennter Betrieb), z. B. den
// Netzstrom-Zähler zurücksetzen — zählen und schreiben darf nur der Worker.
// Nur an einen bereiten Worker (RUNTIME_READY kommt nach dem Anhängen des
// Befehls-Empfängers): sonst wartete ein Befehl beim Start bis zum Zeitlimit
// (Gegenprüfung 302ebd13, P3). Eine Antwort nach dem Zeitlimit (der Worker hat
// doch ausgeführt) lässt den Web-Prozess den Zählerstand neu lesen.
const runtimeCommandClient = createRuntimeCommandClient({
  getWorker: () => runtimeWorker,
  isReady: () => runtimeWorkerState.ready === true,
  onLateResult: (type, outcome) => {
    if (type !== 'grid_share_reset') return;
    ctx.gridShare?.reload?.();
    pushLog('grid_share_reset_late', { ok: outcome.ok, previousKwh: outcome.result?.previousKwh ?? null, error: outcome.error ?? null });
  },
});
let sunTimesCacheState = null;
const runtimeWorkerState = {
  ready: false,
  lastError: null
};
function getSmallMarketAutomationLocation(config = cfg) {
  return config?.schedule?.smallMarketAutomation?.location || null;
}

function getSunTimesCacheForPlanning({ now = new Date(), config = cfg } = {}) {
  const location = getSmallMarketAutomationLocation(config);
  const latitude = Number(location?.latitude);
  const longitude = Number(location?.longitude);
  if (!Number.isFinite(latitude) || !Number.isFinite(longitude)) return null;
  // 0,0 is Null Island (Gulf of Guinea) — treat as unconfigured, use German default
  if (latitude === 0 && longitude === 0) {
    return getSunTimesCacheForPlanning({ now, config: { ...config, schedule: { ...config.schedule, smallMarketAutomation: { ...config.schedule?.smallMarketAutomation, location: { label: 'Deutschland', latitude: 51.1657, longitude: 10.4515 } } } } });
  }

  const year = new Date(now).getUTCFullYear();
  const requestedLocation = { latitude, longitude };
  const cachedEntry = sunTimesCacheState?.entry || null;
  const cacheIsStale = isSunTimesCacheStale({
    cachedLocation: cachedEntry?.location,
    requestedLocation,
    cachedYear: cachedEntry?.year,
    requestedYear: year
  });
  if (cachedEntry && !cacheIsStale) return cachedEntry;

  const store = readSunTimesCacheStore(SUN_TIMES_CACHE_PATH);
  const cacheKey = buildSunTimesCacheKey({ latitude, longitude, year });

  // Lazy-populate: sunrise/sunset are deterministic per (lat,lng,year).
  // First call for a given key computes the full year via NOAA formulas
  // and persists to disk; subsequent calls hit the cache.
  let cache = store?.entries?.[cacheKey]?.cache;
  if (!cache || !Object.keys(cache).length) {
    cache = buildSunTimesYearCache({ year, latitude, longitude });
    const nextStore = {
      ...(store || {}),
      entries: {
        ...(store?.entries || {}),
        [cacheKey]: { location: requestedLocation, year, cache }
      }
    };
    // Pre-populate next year in Q4 to cover overnight slots crossing into January.
    if (new Date(now).getUTCMonth() >= 9) {
      const nextYearKey = buildSunTimesCacheKey({ latitude, longitude, year: year + 1 });
      if (!store?.entries?.[nextYearKey]?.cache) {
        nextStore.entries[nextYearKey] = {
          location: requestedLocation,
          year: year + 1,
          cache: buildSunTimesYearCache({ year: year + 1, latitude, longitude })
        };
      }
    }
    try {
      writeSunTimesCacheStore(SUN_TIMES_CACHE_PATH, nextStore);
    } catch (e) {
      console.error('[sun-times] persist failed:', e.message);
    }
  }

  const nextEntry = {
    key: cacheKey,
    year,
    location: requestedLocation,
    cachePath: SUN_TIMES_CACHE_PATH,
    cache
  };
  sunTimesCacheState = { entry: nextEntry, loadedAt: Date.now() };
  return nextEntry;
}
function applyLoadedConfig(nextLoadedConfig) {
  loadedConfig = nextLoadedConfig;
  rawCfg = nextLoadedConfig.rawConfig;
  cfg = nextLoadedConfig.effectiveConfig;
  // Eine Zeitzone für alles: die Einstellung gilt auch für die Uhr des
  // Prozesses, unabhängig von der Zeitzone des Betriebssystems.
  const zone = applySystemTimeZone(cfg);
  if (zone.changed) console.log(`Zeitzone: ${zone.timeZone} (System: ${zone.previous ?? 'nicht gesetzt'})`);
  state.keepalive.appPulse.periodSec = cfg.keepalivePulseSec;
  // Zeitplan-Regeln stehen nicht in der Config (schedule-rules.json bzw.
  // optimizer-rules.json, 2026-10-14) — ein Neuladen lässt sie, wie sie sind.
  state.schedule.config.defaultGridSetpointW = cfg.schedule.defaultGridSetpointW;
  state.schedule.config.defaultChargeCurrentA = cfg.schedule.defaultChargeCurrentA;
  state.schedule.config.defaultFeedExcessDcPv = cfg.schedule.defaultFeedExcessDcPv ?? 1;
  // Hot-reload the monitoring heartbeat with the fresh cfg. Uses the module-
  // level reference hoisted by the IS_RUNTIME_PROCESS block (see its
  // declaration) — the previous `typeof startMonitoringHeartbeat` guard probed
  // an identifier that never exists in THIS scope (block-scoped function
  // declaration) and made the whole branch a silent no-op since its inception.
  if (typeof monitoringHeartbeatRestart === 'function') monitoringHeartbeatRestart();
  if (typeof pricingPeriodWarningRefresh === 'function') pricingPeriodWarningRefresh();
  if (typeof victronWallboxWarningRefresh === 'function') victronWallboxWarningRefresh();
}

// Akku-Ausbaustufen (Christin 2026-08-07): zieht den abgeleiteten Jetzt-Wert
// nach, wenn der Kalendertag über eine Stufengrenze gelaufen ist. Schreibt NUR
// die effektive Config im Speicher — die persistierte Zeitleiste bleibt die
// Wahrheit und wird nicht angefasst. Loggt jeden Wechsel, damit ein Sprung in
// den KPIs später erklärbar ist.
function refreshDerivedBatteryCapacity() {
  const stages = cfg?.optimizer?.batteryStages;
  if (!Array.isArray(stages) || !stages.length) return;
  const previous = Number(cfg.optimizer.batteryCapacityWh);
  // Fallback ist der persistierte Handwert, nicht der bereits abgeleitete —
  // sonst friert ein einmal abgeleiteter Wert sich selbst ein.
  const derived = resolveCurrentBatteryCapacityWh(stages, rawCfg?.optimizer?.batteryCapacityWh);
  if (!Number.isFinite(derived) || derived <= 0 || derived === previous) return;
  cfg.optimizer.batteryCapacityWh = derived;
  pushLog('battery_stage_capacity_changed', { previousWh: previous, capacityWh: derived });
}

// opts.overwriteBroken: nur nach ausdrücklicher Bestätigung über eine kaputte
// config.json schreiben (config-model.js saveConfigFile, wirft sonst CONFIG_BROKEN).
function saveAndApplyConfig(nextRawConfig, opts = {}) {
  const previousRaw = rawCfg;
  // Zuletzt eingetragene Anlagengröße führt der Server (Lizenzgrenze, M34).
  keepLastPlantSize(nextRawConfig, previousRaw);
  const saved = saveConfigFile(CONFIG_PATH, nextRawConfig, { overwriteBroken: opts?.overwriteBroken === true });
  applyLoadedConfig(saved);
  // Eingetragene kWp & Co. können Pro an- oder abschalten (capacityOk) — DV/EOS
  // sofort folgen lassen, nicht erst beim nächsten Lizenz-Revalidate. Beim
  // allerersten Speichern während des Boots gibt es den Dienst noch nicht.
  try { licenseService.syncProActive(); } catch { /* Dienst noch nicht da */ }
  // Anzulegende Werte: Quelle umgestellt oder erste PV-Anlage eingetragen →
  // gleich prüfen, nicht erst beim nächsten 15-min-Takt (der Dienst holt nur,
  // wenn fällig; im Web-Prozess des getrennten Betriebs ohne Wirkung).
  setTimeout(() => {
    try { void applicableValueService.tick(); } catch { /* Dienst noch nicht da (Speichern beim Boot) */ }
  }, 0).unref?.();
  // PV-Kalibrierung nach geänderter Anlagengröße (M34): nur im gemeinsamen Betrieb. Im getrennten Betrieb
  // bekommt der Laufzeitprozess die neue Größe erst nach einem Neustart.
  if (IS_RUNTIME_PROCESS && !RUNTIME_WORKER_ENABLED) {
    try { ctx.curtailmentService?.noteConfigChanged?.(); } catch { /* Dienst noch nicht da */ }
  }
  const changedPaths = collectChangedPaths(previousRaw, rawCfg);
  const restart = detectRestartRequired(changedPaths);
  return {
    ok: true,
    changedPaths,
    restartRequired: restart.required,
    restartRequiredPaths: restart.paths,
    loadedConfig: saved
  };
}

// Regel-Ablagen, deren letztes Speichern gescheitert ist (Fehler-Ereignis). Nur der erste Fehler einer Störung kommt
// ins Protokoll; retryFailedRuleSave holt das Speichern nach.
const failedRuleSaves = new Set();
let ruleSaveError = null;
function saveRules(store, event, rules, opts) {
  ruleSaveError = null;
  const written = store.save(rules, opts);
  if (!ruleSaveError) failedRuleSaves.delete(event);
  else if (!failedRuleSaves.has(event)) {
    failedRuleSaves.add(event);
    pushLog(event, { error: ruleSaveError.message }, 'warn');
  }
  return written;
}
/** Regeltakt: gescheitertes Speichern mit dem dann aktuellen Stand nachholen — nur die Regeln, nie config.json. */
function retryFailedRuleSave() {
  if (failedRuleSaves.size) persistConfig('rules_save_retry', { rulesOnly: true });
}

// Plan 08-09 Task 1: persistConfig delegates to saveAndApplyConfig →
// saveConfigFile (config-model.js), where backup-on-write writes a
// timestamped `config.backup-YYYY-MM-DDTHH-MM-SS.json` sibling before each
// overwrite (10-file retention). Operators can roll back a bad save without
// git access. See config-model.js saveConfigFile for the implementation.
// Phase 19.1-03: persistConfig now takes an optional source tag so the
// schedule_snapshots audit trail can distinguish manual operator edits
// (via POST /api/schedule/{rules,config}) from automation-side writes
// (Stage-1/Stage-2 planner, schedule-eval cleanups). Default 'config_persist'
// preserves backward compat for the ~7 callers in market-automation-builder
// and schedule-eval that do not pass an explicit tag.
// Plan-Regeln (Optimizer/EOS) liegen nicht in der Config, sondern hier — für
// einen Neustart vollständig, bis der nächste Lauf neu plant (2026-10-14).
const optimizerRuleStore = createOptimizerRuleStore({
  file: optimizerRulesPath(DATA_DIR || __dirname),
  onError: (e) => { ruleSaveError = e; },
});
function persistOptimizerRules() {
  saveRules(optimizerRuleStore, 'optimizer_rules_store_error', state.schedule.rules);
}
// Neustart: die zuletzt gültigen Plan-Regeln gleich wieder einsetzen
// (abgelaufene Slots fallen weg) — der nächste Optimizer-Lauf ersetzt sie.
// EOS-Regeln höchstens so lange wie der Plan selbst (plan-age.js); bei Dateien
// ohne planAt belegt der gemerkte EOS-Plan ihr Alter.
{
  const restored = readOptimizerRules(optimizerRuleStore.file, Date.now(), {
    keepMs: eosPlanKeepMs(cfg),
    lastPlan: readLastEosPlan(lastEosPlanPath(DATA_DIR || __dirname)),
    onDrop: ({ expired, unknown }) => console.log(`Plan-Regeln verworfen: ${expired} zu alt, ${unknown} ohne nachweisbares Alter`),
  });
  if (restored.length) {
    state.schedule.rules = mergeLoadedScheduleRules(restored, state.schedule.rules);
    console.log(`Plan-Regeln wiederhergestellt: ${restored.length}`);
  }
}

// Regeln von Hand und der Börsenautomatik: eigene Ablage (2026-10-14).
let rulesMigratedFromConfig = false;
const scheduleRuleStore = createScheduleRuleStore({
  file: scheduleRulesPath(DATA_DIR || __dirname),
  onError: (e) => { ruleSaveError = e; },
});
/** Regeln wie früher in der Config geprüft (config-model) — ohne Plan-Regeln. */
function normalizeManualScheduleRules(rules) {
  return normalizeConfigInput({ schedule: { rules: sanitizePersistedScheduleRules(rules) } }).persistedConfig.schedule.rules;
}
{
  const stored = readScheduleRules(scheduleRuleStore.file, {
    onError: (e) => console.error(`schedule-rules.json unlesbar: ${e.message}`),
  });
  if (stored) {
    const manual = normalizeManualScheduleRules(stored);
    state.schedule.rules = [...state.schedule.rules.filter((r) => r?.source === 'forecast_optimizer'), ...manual];
    scheduleRuleStore.prime(manual);
  } else {
    // Erster Start mit eigener Ablage: Regeln aus der Config übernehmen.
    // Aus der Config genommen werden sie erst, wenn die Ablage geschrieben ist.
    const fromConfig = normalizeManualScheduleRules(state.schedule.rules);
    if (saveRules(scheduleRuleStore, 'schedule_rules_store_error', fromConfig, { force: true })) {
      console.log(`Zeitplan-Regeln aus der Config übernommen: ${fromConfig.length}`);
      // Herausnehmen erst, wenn der Start weit genug ist (applyLoadedConfig
      // braucht monitoringHeartbeatRestart) — siehe dropMigratedRulesFromConfig.
      rulesMigratedFromConfig = Array.isArray(rawCfg?.schedule?.rules) && rawCfg.schedule.rules.length > 0;
    }
  }
}
function getManualScheduleRules() {
  return sanitizePersistedScheduleRules(state.schedule.rules);
}
/** Import: Regeln von Hand aus einer Datei übernehmen; Plan-Regeln bleiben. */
function replaceManualScheduleRules(rules) {
  state.schedule.rules = [
    ...state.schedule.rules.filter((r) => r?.source === 'forecast_optimizer'),
    ...normalizeManualScheduleRules(Array.isArray(rules) ? rules : []),
  ];
  persistConfig('config_import');
  return getManualScheduleRules().length;
}

function persistConfig(source = 'config_persist', { rulesOnly = false } = {}) {
  try {
    persistOptimizerRules();
    // Wie früher beim Neuladen der Config: Regeln von Hand normalisiert in den
    // Zustand (Zahlen als Zahlen, unbekannte Felder weg); _wasActive unveränderter
    // Regeln bleibt (mergeLoadedScheduleRules).
    const manual = normalizeManualScheduleRules(state.schedule.rules);
    const rulesChanged = saveRules(scheduleRuleStore, 'schedule_rules_store_error', manual);
    if (rulesChanged) state.schedule.rules = mergeLoadedScheduleRules(state.schedule.rules, manual);
    // Standard-Sollwerte sind Einstellungen und bleiben in der Config; nur
    // wenn sie sich geändert haben, wird die Config geschrieben.
    // Verglichen mit dem, was applyLoadedConfig aus der Config in den Zustand
    // übernimmt — sonst zählte „fehlt in der Config“ gegen null/1 als Änderung.
    const loaded = cfg?.schedule || {};
    const defaultsChanged = !rulesOnly && (loaded.defaultGridSetpointW !== state.schedule.config.defaultGridSetpointW
      || loaded.defaultChargeCurrentA !== state.schedule.config.defaultChargeCurrentA
      || (loaded.defaultFeedExcessDcPv ?? 1) !== state.schedule.config.defaultFeedExcessDcPv);
    if (defaultsChanged) {
      const current = JSON.parse(JSON.stringify(rawCfg || {}));
      current.schedule = current.schedule || {};
      current.schedule.defaultGridSetpointW = state.schedule.config.defaultGridSetpointW;
      current.schedule.defaultChargeCurrentA = state.schedule.config.defaultChargeCurrentA;
      current.schedule.defaultFeedExcessDcPv = state.schedule.config.defaultFeedExcessDcPv;
      saveAndApplyConfig(current);
    }
    if (!rulesChanged && !defaultsChanged) return;
    telemetrySafeWrite(() => telemetryStore.writeScheduleSnapshot({
      ts: new Date(),
      rules: getManualScheduleRules(),
      defaultGridSetpointW: state.schedule.config.defaultGridSetpointW,
      defaultChargeCurrentA: state.schedule.config.defaultChargeCurrentA,
      defaultFeedExcessDcPv: state.schedule.config.defaultFeedExcessDcPv,
      source
    }));
  } catch (e) {
    pushLog('config_persist_error', { error: e.message }, 'error');
  }
}

// -- DI Context -----------------------
// ctx is defined after all injected functions exist (after controlValue).
// See ctx definition below for the full shape.
// Init order = dependency order: utils (pure imports), pricing (pure imports),
// then epex -> poller -> scheduler -> modbus-server -> routes.

let dbPool = null; // raw pg pool — shared between telemetry store and forecast services

async function tuneDatabase(dbConfig, storageProfile = null) {
  const adminUser = process.env.DVHUB_DB_ADMIN_USER;
  const adminPassword = process.env.DVHUB_DB_ADMIN_PASSWORD;
  if (!adminUser || !adminPassword || cfg.telemetry?.database?.selfTune === false) {
    state.dbTuning = { applied: false, reason: adminUser ? 'abgeschaltet' : 'kein Admin-Zugang (nativ: pg-write-tuning.sh)' };
    return;
  }
  const admin = createPool({ ...dbConfig, user: adminUser, password: adminPassword, name: 'postgres', pool: { min: 0, max: 1 } });
  try {
    const budgetMb = dbBudgetMb({ totalMemBytes: os.totalmem() });
    // WAL-Grenzen nach Speicherprofil (Speicher-Konzept Schritt 3, S7: im Container per ALTER SYSTEM).
    const r = await applyDbTuning((q, p) => admin.query(q, p), {
      budgetMb, storageProfile, walOwner: fileWalOwner(DATA_DIR || '/var/lib/dvhub'),
    });
    state.dbTuning = { applied: true, budgetMb, storageProfile: storageProfile?.name || null, ...r, at: new Date().toISOString() };
    if (r.changed.length || r.pendingRestart.length) pushLog('db_tuning', state.dbTuning);
  } finally {
    await admin.end().catch(() => {});
  }
}

async function createTelemetryStoreIfEnabled() {
  if (!cfg.telemetry?.enabled) return null;
  try {
    const dbConfig = cfg.telemetry.database || {};
    // Gleichzeitige DB-Verbindungen nach Speicherprofil (db-tuning.js), außer
    // telemetry.database.pool.max ist ausdrücklich gesetzt.
    const poolMax = Number(dbConfig.pool?.max) > 0 ? Number(dbConfig.pool.max) : dbPoolMax(dbBudgetMb({ totalMemBytes: os.totalmem() }));
    // Container: nach einem DB-Image-Update die TimescaleDB-Erweiterung selbst
    // anheben — VOR dem eigenen Pool, damit das ALTER der erste Befehl einer
    // frischen Sitzung ist (services/timescale-ext-auto.js, 2026-10-15).
    if (IS_RUNTIME_PROCESS && process.env.DVHUB_RUNTIME === 'container') {
      state.timescaleAutoUpgrade = await upgradeTimescaleIfPending({
        createPool,
        dbConfig,
        adminUser: process.env.DVHUB_DB_ADMIN_USER,
        adminPassword: process.env.DVHUB_DB_ADMIN_PASSWORD,
        pushLog,
        connect: (p) => connectWithRetry(p, { onRetry: (info) => pushLog('telemetry_store_connect_retry', info, 'warn') }),
      });
    }
    const pool = createPool({ ...dbConfig, pool: { ...(dbConfig.pool || {}), min: Math.min(2, poolMax), max: poolMax } });
    // Connectivity check + schema init. Mehrere Versuche: auf kleinen Geräten
    // läuft der erste beim Hochfahren leicht in die Zeitüberschreitung.
    const attempts = await connectWithRetry(pool, {
      onRetry: (info) => pushLog('telemetry_store_connect_retry', info, 'warn'),
    });
    if (attempts > 1) pushLog('telemetry_store_connected', { attempts });
    await ensurePgSchema(pool);
    // Plan 08-01 Task 3: apply any pending SQL migrations under dvhub/db/migrations/
    // directly after ensurePgSchema so schema is always brought up to date before
    // the rest of startup (market-value backfill, forecast services, etc.) runs.
    // This is the single canonical call site for runPendingMigrations.
    const migrations = await runPendingMigrations(pool, cfg);
    // Sichtbar statt nur im Journal (Codex-Review R1): Status + Log-Eintrag.
    state.telemetry.migrations = migrations ? {
      failed: migrations.failed, missing: migrations.missing, applied: migrations.applied.length,
      ok: !(migrations.failed.length || (migrations.missing || []).length)
    } : null;
    if (state.telemetry.migrations && !state.telemetry.migrations.ok) {
      pushLog('telemetry_migrations_incomplete', {
        failed: migrations.failed.map((x) => x.file), missing: migrations.missing
      }, 'warn');
    }
    const store = createTelemetryStorePg(pool, {
      rawRetentionDays: Number(cfg.telemetry.rawRetentionDays || 45)
    });
    // Minutenwerte (services/live-minutes.js): erst wenn ihre Tabellen da sind, lesen alle sie mit.
    await store.refreshLiveTables({ force: true });
    // Auch Prozesse, die nur lesen (Web-Prozess): fehlen die Tabellen beim Start, alle 10 Minuten neu prüfen.
    const liveTablesTimer = setInterval(() => { store.refreshLiveTables().catch(() => {}); }, 600_000);
    liveTablesTimer.unref?.();
    state.telemetry.enabled = true;
    state.telemetry.dbPath = `postgresql://${dbConfig.host || 'localhost'}:${dbConfig.port || 5432}/${dbConfig.name || 'dvhub'}`;
    state.telemetry.ok = true;
    state.telemetry.lastError = null;
    dbPool = pool; // save reference for ctx.db
    // Datenbank selbst einstellen (schreibarm + kleiner Speicher-Footprint,
    // services/db-tuning.js) — wo ein Admin-Zugang da ist (Container/balena).
    // Nativ setzt pg-write-tuning.sh dieselben Werte. Blockiert den Start nie.
    // Speicherprofil (storage-profile.json, Platz-Wache) gilt schon beim Start.
    const storageProfile = storageStartupProfile(DATA_DIR || '/var/lib/dvhub');
    if (IS_RUNTIME_PROCESS) tuneDatabase(dbConfig, storageProfile).catch((e) => pushLog('db_tuning_error', { error: e.message }, 'warn'));
    // Messwerte: Tagesblöcke, Kompression nach 2 Tagen (als Eigentümer, überall).
    // Ergebnis nicht mehr verschlucken (23.11.2026): „nicht möglich“ oder ein
    // Fehler führen über die Platz-Wache zum roten Hinweis „Datenbank ohne
    // Kompression“ (services/storage-guard.js); /api/storage/status zeigt es.
    if (IS_RUNTIME_PROCESS) {
      tuneTimescale((q, p) => pool.query(q, p), storageProfile)
        .then((r) => { state.timescaleTuning = { ...r, at: new Date().toISOString() }; if (r.changed?.length || r.deferred || r.skipped) pushLog('timescale_tuning', r); })
        .catch((e) => {
          state.timescaleTuning = { error: e.message, at: new Date().toISOString() };
          pushLog('timescale_tuning_error', { error: e.message }, 'warn');
        })
        .finally(() => { ctx.storageGuard?.checkCompression?.().catch(() => {}); });
    }
    return store;
  } catch (error) {
    state.telemetry.enabled = true;
    state.telemetry.ok = false;
    state.telemetry.lastError = error.message;
    pushLog('telemetry_store_init_error', { error: error.message });
    return null;
  }
}

async function refreshTelemetryStatus() {
  if (!telemetryStore) {
    state.telemetry.enabled = !!cfg.telemetry?.enabled;
    state.telemetry.ok = false;
    return;
  }
  try {
    const status = await telemetryStore.getStatus();
    state.telemetry.enabled = !!cfg.telemetry?.enabled;
    state.telemetry.dbPath = status.dbPath;
    state.telemetry.ok = true;
    state.telemetry.lastWriteAt = status.lastWriteAt;
  } catch (error) {
    state.telemetry.enabled = !!cfg.telemetry?.enabled;
    state.telemetry.ok = false;
    state.telemetry.lastError = error.message;
  }
}

function buildCurrentRuntimeSnapshot() {
  return buildRuntimeSnapshot({
    now: Date.now(),
    meter: {
      ...state.meter,
      l1Dir: gridDirection(state.meter.grid_l1_w, cfg.gridPositiveMeans),
      l2Dir: gridDirection(state.meter.grid_l2_w, cfg.gridPositiveMeans),
      l3Dir: gridDirection(state.meter.grid_l3_w, cfg.gridPositiveMeans),
      totalDir: gridDirection(state.meter.grid_total_w, cfg.gridPositiveMeans),
      semantics: { positiveMeans: cfg.gridPositiveMeans }
    },
    victron: state.victron,
    schedule: state.schedule,
    telemetry: state.telemetry,
    historyImport: historyImportManager ? historyImportManager.getStatus() : null,
    vpn: state.vpn,
    eosRun: state.optimizer?.eosRun || null,
    eosOhm: state.optimizer?.eosOhm || null,
    eosFlavor: state.optimizer?.eos?.flavor || null,
    eosSupported: state.optimizer?.eos?.supported ?? null,
    eosPriceTail: state.optimizer?.eosPriceTail || null,
    // M30: nur der Runtime-Prozess (dort läuft der Sungrow-Regler) meldet seine Hinweise an den Web-Prozess.
    ...(PROCESS_ROLE === 'runtime-worker' ? { sungrowWarnings: state.systemWarnings } : {}),
    // Nur der Prozess mit der Platz-Wache meldet ihren Stand (Codex 949b20f2).
    ...(ctx.storageGuard ? {
      storage: {
        status: ctx.storageGuard.status?.() || null,
        compression: ctx.storageGuard.compressionStatus?.() || null,
        timescaleTuning: state.timescaleTuning || null,
        warnings: state.systemWarnings,
      },
    } : {})
  });
}

function buildCurrentStatusPayload({ now = Date.now(), runtimeSnapshot = buildCurrentRuntimeSnapshot() } = {}) {
  return {
    now: Number(now),
    // Eingestellte Zeitzone (schedule.timezone) für Tagesgrenzen und Uhrzeiten
    // im Browser, z. B. „Laut EOS-Plan“ (eos-plan-summary.js).
    timeZone: cfg.schedule?.timezone || 'Europe/Berlin',
    dvControlValue: controlValue(),
    dcExportMode: { enabled: cfg.dcExportMode?.enabled === true, priceThresholdCtKwh: cfg.dcExportMode?.priceThresholdCtKwh ?? null, pvTotalW: Number(state.victron.pvTotalW || 0), pvDcW: Number(state.victron.pvPowerW || 0) },
    dvRegs: state.dvRegs,
    ctrl: { ...state.ctrl, dvControl: state.ctrl.dvControl || null },
    keepalive: state.keepalive,
    meter: runtimeSnapshot.meter,
    victron: runtimeSnapshot.victron,
    scan: state.scan,
    schedule: runtimeSnapshot.schedule,
    costs: ctx.costSummary(),
    userEnergyPricing: ctx.userEnergyPricingSummary(),
    epex: { ...state.epex, summary: epex.epexNowNext() },
    eebus: ctx.eebus?.summary?.() ?? null,
    p14a: ctx.p14a?.summary?.() ?? null,
    // Peak Shaving (GitHub #28): null, solange ausgeschaltet.
    peakShaving: ctx.peakShaving?.summary?.() ?? null,
    // Netzanschluss (services/grid-connection): null ohne eingetragene Grenze.
    gridConnection: ctx.gridConnection?.summary?.() ?? null,
    // Kachel „Überschuss / Defizit“: Akku wie EOS ihn sieht (Kapazität,
    // Ladestand, Untergrenze) — vorher Ersatzwerte 43 kWh / 5 %.
    energyBalance: { battery: energyBalanceBattery(ctx) },
    // Netzstrom im Akku (grid-share.js): Anteil, Sperre, Tageswerte.
    gridShare: (() => { try { return ctx.gridShare?.summary?.() ?? null; } catch { return null; } })(),
    clock: state.clock ?? null,
    // Lizenz umgezogen bzw. von anderer Box übernommen (1.0.10): Hinweis im
    // Leitstand. Nur gespeicherte Felder — sicher in der 3-s-Abfrage; im
    // Worker-Betrieb aus dem Runtime-Prozess, der den Lizenzzustand hält.
    licenseBinding: ctx.licenseService?.getBindingNotice?.() ?? null,
    // Heizstab: Vorhaltung in der EOS-Lastprognose und heute gelieferte Energie.
    heater: {
      reservation: state.optimizer?.heaterReservation ?? null,
      energyToday: state.optimizer?.heaterEnergyToday ?? null,
    },
    telemetry: {
      ...runtimeSnapshot.telemetry,
      historyImport: runtimeSnapshot.historyImport
    },
    forecast: state.forecast ? {
      totalMB: state.forecast.totalMB,
      pythonAvailable: state.forecast.pythonAvailable === true,
      pvModel: state.forecast.pv?.model || null,
      pvLastFetchAt: state.forecast.pv?.lastFetchAt || null,
      loadLastFetchAt: state.forecast.load?.lastFetchAt || null,
      weatherLastFetchAt: state.forecast.weather?.lastFetchAt || null,
      weatherError: state.forecast.weather?.error || null
    } : null
  };
}

function buildRuntimeRouteMeta(now = Date.now()) {
  const snapshotCapturedAt = runtimeWorkerSnapshot?.capturedAt ? Date.parse(runtimeWorkerSnapshot.capturedAt) : Number.NaN;
  return {
    ready: RUNTIME_WORKER_ENABLED ? runtimeWorkerState.ready : true,
    busy: false,
    queueDepth: 0,
    snapshotAgeMs: Number.isFinite(snapshotCapturedAt) ? Math.max(0, now - snapshotCapturedAt) : null,
    heartbeatAgeMs: runtimeWorkerHeartbeatAt ? Math.max(0, now - runtimeWorkerHeartbeatAt) : null,
    mode: RUNTIME_WORKER_ENABLED ? 'worker' : 'in_process',
    lastError: runtimeWorkerState.lastError
  };
}

function getCachedRuntimeStatusPayload() {
  if (!IS_WEB_PROCESS || !RUNTIME_WORKER_ENABLED) return null;
  return runtimeWorkerStatusPayload;
}

function historicalMarketValueBackfillYears({ bounds, now = new Date() } = {}) {
  const currentYear = new Date(now).getUTCFullYear();
  const earliestYear = Number(String(bounds?.earliest || '').slice(0, 4));
  const latestYear = Number(String(bounds?.latest || '').slice(0, 4));
  if (!Number.isInteger(earliestYear) || !Number.isInteger(latestYear)) return [];
  const endYear = Math.min(latestYear, currentYear - 1);
  if (endYear < earliestYear) return [];
  return Array.from({ length: endYear - earliestYear + 1 }, (_, index) => earliestYear + index);
}

async function startAutomaticMarketValueBackfill() {
  if (!IS_RUNTIME_PROCESS || !telemetryStore || !energyChartsMarketValueService?.backfillMissingSolarMarketValues) {
    return;
  }
  try {
    const bounds = await telemetryStore.getTelemetryBounds();
    const years = historicalMarketValueBackfillYears({ bounds });
    if (!years.length) return;
    await energyChartsMarketValueService.backfillMissingSolarMarketValues({
      years,
      maxYearsPerRun: MARKET_VALUE_BACKFILL_MAX_YEARS_PER_RUN
    });
  } catch (error) {
    pushLog('market_value_backfill_error', { error: error.message });
  }
}

function publishRuntimeSnapshot() {
  if (!IS_RUNTIME_PROCESS || typeof process.send !== 'function') return;
  const now = Date.now();
  const snapshot = buildCurrentRuntimeSnapshot();
  process.send({
    type: RUNTIME_MESSAGE_TYPES.RUNTIME_SNAPSHOT,
    snapshot,
    status: buildCurrentStatusPayload({ now, runtimeSnapshot: snapshot })
  });
}

function assertValidRuntimeCommand(type, payload) {
  const request = createRuntimeCommandRequest(type, payload);
  const validation = validateRuntimeCommand(request);
  if (!validation.ok) {
    const error = new Error(validation.error);
    error.statusCode = 400;
    throw error;
  }
  return request;
}

let runtimeWorkerRestartCount = 0;
let runtimeWorkerStableTimer = null;
let shuttingDown = false;
// Plan 29-07A: module-scoped handles for the IS_RUNTIME_PROCESS interval timers +
// monitoring heartbeat so gracefulShutdown can clear them. They are armed inside the
// runtime blocks below and stay null in other process roles (clear = guarded no-op).
let expireLeaseIntervalId = null;
let liveTelemetryFlushIntervalId = null;
let runtimeSnapshotIntervalId = null;
let marketValueBackfillIntervalId = null;
let batteryStageIntervalId = null;
let monitoringTimerId = null;
// A1 (Improvements 2026-07-02): startMonitoringHeartbeat ist INNERHALB des
// `if (IS_RUNTIME_PROCESS) {…}`-Blocks deklariert (weiter unten) — in ESM/
// strict mode sind function declarations block-scoped, applyLoadedConfig
// liegt außerhalb, sein früherer `typeof startMonitoringHeartbeat`-Guard war
// deshalb IMMER false und der Config-Hot-Reload des Heartbeats (z.B.
// geänderte monitoring.pushUrl ohne Neustart) seit jeher ein No-op.
// Der Block hebt die Funktions-Referenz beim Boot hierher; bleibt null in
// Prozess-Rollen ohne Runtime-Teil (dort gibt es keinen Heartbeat zu re-armen).
let monitoringHeartbeatRestart = null;
// Warnung „Preis-Zeitraum endet bald“ nach jedem Übernehmen der Config neu
// rechnen (Gegenprüfung 7c47107f). Erst gesetzt, wenn setSystemWarning
// existiert — die einmalige Regel-Übernahme unten speichert schon vorher.
let pricingPeriodWarningRefresh = null;
// Ebenso der Hinweis zur Victron-Wallbox.
let victronWallboxWarningRefresh = null;

// Nach der Übernahme in schedule-rules.json die Regeln aus config.json nehmen
// (einmalig; die letzte Config-Sicherung behält sie).
if (rulesMigratedFromConfig) {
  try {
    const next = JSON.parse(JSON.stringify(rawCfg));
    delete next.schedule.rules;
    saveAndApplyConfig(next);
  } catch (e) {
    console.error(`Regeln nicht aus der Config entfernt: ${e.message}`);
  }
}

function startDedicatedRuntimeWorker() {
  const worker = startRuntimeWorker({
    cwd: __dirname,
    env: {
      DVHUB_PROCESS_ROLE: 'runtime-worker'
    }
  });

  // Reset restart count after >5 minutes of stable operation.
  // Prevents a slow leak (one crash every 10min) from staying in long-backoff forever.
  if (runtimeWorkerStableTimer) clearTimeout(runtimeWorkerStableTimer);
  runtimeWorkerStableTimer = setTimeout(() => {
    runtimeWorkerRestartCount = 0;
  }, 5 * 60 * 1000);
  runtimeWorkerStableTimer.unref?.();

  worker.on('message', (message) => {
    if (!message || typeof message !== 'object') return;
    if (runtimeCommandClient.handleMessage(message)) return;
    if (message.type === RUNTIME_MESSAGE_TYPES.RUNTIME_READY) {
      runtimeWorkerState.ready = true;
      runtimeWorkerState.lastError = null;
      return;
    }
    if (message.type === RUNTIME_MESSAGE_TYPES.RUNTIME_SNAPSHOT) {
      runtimeWorkerSnapshot = message.snapshot;
      // Laufdauer und Steuerzeitraum des EOS-Plans für /api/eos/plan.
      const approvedOhmPlan = applyRuntimeEosRun(state, message.snapshot);
      // OHMRAKEL42: neu freigegeben, evtl. nach EOS' Meldung — jetzt holen.
      if (approvedOhmPlan) fetchApprovedOhmPlan(ctx?.eosMonitor, approvedOhmPlan).catch(() => {});
      // Platz-Wache: Status und Hinweise für /api/storage/status und /api/status.
      applyRuntimeStorage(state, message.snapshot);
      // M30: Sungrow-Hinweise (Lebenszeichen, Rücknahme durch den Box-Watchdog) entstehen im Runtime-Prozess.
      applyRuntimeSungrowWarnings(state, message.snapshot);
      runtimeWorkerStatusPayload = message.status || null;
      runtimeWorkerHeartbeatAt = Date.now();
      return;
    }
    if (message.type === RUNTIME_MESSAGE_TYPES.RUNTIME_ERROR) {
      runtimeWorkerState.lastError = message.error || 'runtime worker error';
    }
  });

  worker.on('error', (err) => {
    pushLog('runtime_worker_error', { error: err?.message ?? String(err) });
  });

  worker.on('exit', (code, signal) => {
    runtimeWorkerState.ready = false;
    runtimeWorkerState.lastError = `runtime worker exited (code=${code}, signal=${signal})`;
    runtimeWorkerHeartbeatAt = 0;
    runtimeCommandClient.failAll('runtime_worker_exited');
    pushLog('runtime_worker_exit', { code, signal });

    if (shuttingDown) return;

    // Exponential backoff capped at 60s, reset to 0 after sustained operation (timer above).
    const delayMs = Math.min(60_000, 1000 * Math.pow(2, runtimeWorkerRestartCount++));
    setTimeout(() => {
      if (shuttingDown) return;
      pushLog('runtime_worker_respawn', { attempt: runtimeWorkerRestartCount, delayMs });
      runtimeWorker = startDedicatedRuntimeWorker();
    }, delayMs).unref?.();
  });

  return worker;
}

// T-0080 (P1 sweep): throttled alarm for a CONFIGURED-but-down telemetry store.
// The T-0106 incident was silent — telemetryStore was null (init failed) so every
// write was a no-op with no alarm, and the data gap went unnoticed until reported.
let lastTelemetryDownAlarmAt = 0;
function alarmTelemetryDownIfNeeded(context) {
  const configured = cfg?.telemetry?.enabled === true;
  const healthy = !!telemetryStore && state.telemetry.ok === true;
  if (shouldAlarmTelemetryDown({ configured, healthy, lastAlarmAt: lastTelemetryDownAlarmAt })) {
    lastTelemetryDownAlarmAt = Date.now();
    pushLog('telemetry_store_down', {
      context,
      storePresent: !!telemetryStore,
      lastError: state.telemetry.lastError || null
    }, 'critical');
  }
}

async function telemetrySafeWrite(action, { updateRollup = false, updateCleanup = false } = {}) {
  if (!telemetryStore) {
    // Configured-but-no-store (e.g. init failed, T-0106) → loud throttled alarm
    // instead of a silent drop. Intentionally-disabled telemetry stays silent.
    alarmTelemetryDownIfNeeded('store_absent');
    return null;
  }
  try {
    const result = await action();
    // Nur eingereiht (RAM), noch nichts geschrieben: sagt nichts über die Datenbank und darf eine laufende
    // Störung nicht überdecken. Den Status setzt erst der gebündelte Schreibvorgang.
    if (result === TELEMETRY_QUEUED) return null;
    // Nach einem erfolgreichen Schreiben ist der Status bekannt: Store lebt,
    // letzter Schreibzeitpunkt = jetzt. Frueher lief hier refreshTelemetryStatus()
    // → getStatus() mit COUNT(*) ueber die ganze Messwert-Tabelle (prod 2026-09:
    // 81 Mio. Zeilen, 2,8 s) — bei ~0,6 Schreibvorgaengen/s staute sich das zu
    // Dauerlast auf der Datenbank. getStatus() laeuft nur noch beim Start.
    state.telemetry.enabled = !!cfg.telemetry?.enabled;
    state.telemetry.ok = true;
    state.telemetry.lastWriteAt = new Date().toISOString();
    if (updateRollup) state.telemetry.lastRollupAt = Date.now();
    if (updateCleanup) state.telemetry.lastCleanupAt = Date.now();
    lastTelemetryDownAlarmAt = 0; // recovered → re-arm the alarm for the next outage
    return result;
  } catch (error) {
    state.telemetry.ok = false;
    state.telemetry.lastError = error.message;
    pushLog('telemetry_store_error', { error: error.message }, 'error');
    alarmTelemetryDownIfNeeded('write_failed');
    return null;
  }
}

/** Ein Paket speichern. false = nicht gespeichert, der Puffer versucht es später noch einmal. */
async function writeTelemetryBatch(rows, opts) {
  let done = false;
  await telemetrySafeWrite(async () => {
    try {
      const result = await (opts ? telemetryStore.writeSamples(rows, opts) : telemetryStore.writeSamples(rows));
      done = true;
      return result;
    } catch (error) {
      done = !isRetryableWriteError(error); // ungültige Daten: melden (telemetrySafeWrite), aber nicht wiederholen
      throw error;
    }
  });
  return done;
}

const ENERGY_PATH = path.join(DATA_DIR || __dirname, 'energy_state.json');

// T-0099 NOT-HALT restart persistence. A restart (manual, watchdog, self-update
// post-update hook) must NOT silently lift an active emergency stop — the
// operator pressed it for a reason. Tiny dedicated file (not config.json: the
// stop is runtime STATE, not configuration, and must never ride along a
// config save/restore).
const CONTROL_STATE_PATH = path.join(DATA_DIR || __dirname, 'control_state.json');
// B-1112 save/restore: gesicherte Kunden-Registerwerte (z. B. Fronius M124
// StorCtl_Mod/OutWRte) müssen einen Neustart WÄHREND einer aktiven Sperre
// überleben, sonst schreibt die Freigabe nur die pauschalen restoreDefaults.
const DV_SEQ_SAVED_PATH = path.join(DATA_DIR || __dirname, 'dv_seq_saved.json');
// M14b: Tages-Schreibzähler für den dvControl-Einspeise-Sequenzpfad (13074/13087/
// 13088/31222) — eigener Zähler neben dem 13050-EMS-Budget. Reset zur lokalen
// Mitternacht; persistiert, damit ein Neustart das Tagesbudget nicht zurücksetzt.
const DV_SEQ_WRITEDAY_PATH = path.join(DATA_DIR || __dirname, 'dv_seq_writeday.json');
// Sungrow-EMS (T-0422): Merker, dass DVhub den Zwangs-/External-EMS-Betrieb gesetzt hat (übersteht Neustarts).
const SUNGROW_EMS_STATE_PATH = path.join(DATA_DIR || __dirname, 'sungrow_ems_state.json');
const SUNGROW_SLAVE_EMS_STATE_PATH = path.join(DATA_DIR || __dirname, 'sungrow_ems_slave_state.json');
// Akku-Aktuatoren weiterer Hersteller (services/inverter/battery-actuator-host.js): Besitz und gesicherte Kundenwerte je
// Aktuator, damit DVhub nach einem Neustart genau sie zurückstellt.
const batteryActuatorStatePath = (name) => path.join(DATA_DIR || __dirname, `battery_actuator_${String(name).replace(/[^a-z0-9-]/g, '_')}.json`);
// Peak Shaving (GitHub #28): eine von DVhub aufgehobene Akku-Sperre (Victron
// 2704) steht gespeichert im GX — der Merker sorgt dafür, dass ein neuer
// Prozess sie zurückschreibt statt sie zu vergessen.
const PEAK_SHAVING_LIFT_PATH = path.join(DATA_DIR || __dirname, 'peak_shaving_lift.json');
// Ist-Werte der eingebauten Peak-Shaving-Funktion vor DVhub (P5, services/peak-shaving/builtin.js).
const PEAK_SHAVING_BUILTIN_PATH = path.join(DATA_DIR || __dirname, 'peak_shaving_builtin_saved.json');
// Netzanschluss „Akku zuerst“ (Nicht-Victron): angehobene Entladegrenze, damit
// ein Neustart den Wert davor zurückschreibt (services/grid-connection).
const GRID_CONNECTION_ASSIST_PATH = path.join(DATA_DIR || __dirname, 'grid_connection_assist.json');
// Zweite GX: gesicherte max. Entladeleistung (2704) der Hauptanlage, solange
// DVhub Akku 1 am harten Boden sperrt (services/multi-gx/floor-handoff.js) —
// muss einen Neustart ueberleben, sonst bliebe Akku 1 dauerhaft gesperrt.
const MGX_HANDOFF_SAVED_PATH = path.join(DATA_DIR || __dirname, 'mgx_handoff_saved.json');
const floorHandoffStore = {
  load: () => (fs.existsSync(MGX_HANDOFF_SAVED_PATH) ? JSON.parse(fs.readFileSync(MGX_HANDOFF_SAVED_PATH, 'utf8')) : null),
  save: (value) => atomicWriteControlState(MGX_HANDOFF_SAVED_PATH, value),
  clear: () => { try { fs.unlinkSync(MGX_HANDOFF_SAVED_PATH); } catch (e) { if (e?.code !== 'ENOENT') throw e; } }
};
// E-Auto „Sofort laden“ (eos-evcc-bridge setOverride).
const EV_OVERRIDE_PATH = path.join(DATA_DIR || __dirname, 'ev_override.json');
const EV_OWNED_PATH = path.join(DATA_DIR || __dirname, 'ev_owned.json');

// Liefert true, wenn gespeichert; false bei einem Fehler (setEmergencyStop
// meldet das als Systemwarnung, Fable R2 P3-7).
function persistControlState() {
  try {
    // Item 25-03: atomar via tmp+rename (control-state-io.js) — ein abgebrochener
    // Write kann den aktiven NOT-HALT nicht mehr stillschweigend aufheben.
    atomicWriteControlState(CONTROL_STATE_PATH, {
      discretionaryWritesPaused: !!state.ctrl.discretionaryWritesPaused,
      pausedAt: state.ctrl.pausedAt || 0,
      pausedBy: state.ctrl.pausedBy || null,
      pausedReason: state.ctrl.pausedReason || null
    });
    return true;
  } catch (e) {
    pushLog('control_state_persist_error', { error: e.message }, 'error');
    return false;
  }
}

// Not-Halt beim Start (T-0099): fehlt control_state.json, normal starten; ist
// sie da, aber kaputt, fail-safe im Not-Halt starten — Begründung bei
// readControlState (control-state-io.js). Vorher startete DVhub bei einer
// kaputten Datei normal und hob einen aktiven Not-Halt stillschweigend auf.
const CONTROL_STATE_UNREADABLE_WARNING = 'Not-Halt aktiv: Der gespeicherte Not-Halt-Zustand (control_state.json) war beim Start unlesbar. '
  + 'DVhub steuert deshalb nichts, bis der Not-Halt bewusst aufgehoben wird (Leitstand → Steuerung → „Fortsetzen“).';

function loadControlState() {
  const r = readControlState(CONTROL_STATE_PATH);
  if (r.status === 'missing') return;
  if (r.status === 'unreadable') {
    state.ctrl.discretionaryWritesPaused = true;
    state.ctrl.pausedAt = Date.now();
    state.ctrl.pausedBy = 'system';
    state.ctrl.pausedReason = 'control_state_unreadable';
    // Die kaputte Datei zur Diagnose behalten, dann gültig überschreiben.
    try { fs.copyFileSync(CONTROL_STATE_PATH, `${CONTROL_STATE_PATH}.broken-${new Date(state.ctrl.pausedAt).toISOString().replace(/[:.]/g, '-')}`); } catch { /* nur Diagnose */ }
    persistControlState();
    pushLog('emergency_stop_restored_failsafe', { error: r.error, file: CONTROL_STATE_PATH }, 'error');
    setSystemWarning('control_state_unreadable', CONTROL_STATE_UNREADABLE_WARNING);
    return;
  }
  const saved = r.saved;
  if (saved.discretionaryWritesPaused === true) {
    state.ctrl.discretionaryWritesPaused = true;
    state.ctrl.pausedAt = Number(saved.pausedAt) || Date.now();
    state.ctrl.pausedBy = saved.pausedBy || null;
    state.ctrl.pausedReason = typeof saved.pausedReason === 'string' ? saved.pausedReason : 'operator';
    pushLog('emergency_stop_restored', { pausedAt: state.ctrl.pausedAt, pausedBy: state.ctrl.pausedBy, reason: state.ctrl.pausedReason }, 'warn');
    if (state.ctrl.pausedReason === 'control_state_unreadable') setSystemWarning('control_state_unreadable', CONTROL_STATE_UNREADABLE_WARNING);
  }
}

// Plan 09-06 (D-08, D-09): pushLog gains a `level` field on every ring-buffer
// entry. The new level threads through to audit_log.severity (column already
// exists from migration 015; BLOCKER 3 fix — no new migration).
//
// Signature is backward-compat: the 3rd argument may be either
//   (a) a string ('info'|'warn'|'error'|'debug') — convenience shorthand, OR
//   (b) an options object { actor_ip, actor_ua, actor_session, severity, level }
//       — the existing Phase 08-09 shape stays untouched.
// When omitted, level defaults to 'info'. Callers that pass options.severity
// keep working (severity wins over level when both are present).
const VALID_LOG_LEVELS = new Set(['debug', 'info', 'warn', 'error', 'critical']);
const AUDIT_SKIP_EVENTS = new Set(['control_write']);
function pushLog(event, details = {}, levelOrOptions = {}) {
  // Plan 09-06: accept 3rd arg as a level shorthand OR the existing options object.
  let options;
  let level;
  if (typeof levelOrOptions === 'string') {
    level = levelOrOptions;
    options = {};
  } else {
    options = levelOrOptions || {};
    // severity wins over level if both provided (Phase 09-01 callers pass severity).
    // Ohne explizites Level: aus dem Event-Namen ableiten (…_error → error,
    // …_rejected/_stale → warn) — sonst trägt jeder Schreibfehler ein
    // INFO-Badge und der Leitstand-Level-Filter ist wertlos (2026-07-12).
    level = options.severity || options.level || inferLogLevel(event);
  }
  if (!VALID_LOG_LEVELS.has(level)) level = 'info';

  const row = { ts: nowIso(), event, level: level, ...details };
  state.log.push(row);
  if (state.log.length > 1000) state.log.shift();
  // Plan 08-09 Task 1: durable mirror to audit_log (ring buffer is now a
  // cache, no longer the source of truth). Fire-and-forget — never block the
  // caller and never throw out. options.actor_ip / actor_ua / actor_session
  // come from routes-api.js actorContext(req) at every mutation boundary;
  // older callers that still pass two args get NULL actor columns and the
  // event is still durably persisted.
  // control_write steht vollständig in control_events (mit Ziel und Wert) —
  // der Spiegel ins Audit-Log war ein reines Duplikat (prod: 37.600/Woche).
  // Fehler und alles andere gehen unverändert in voller Auflösung hinein.
  // M30 T13: Rückgabe = Promise auf das Ergebnis des Inserts (true/false, null = keine Datenbank). Bisherige Aufrufer
  // ignorieren sie; die Meldung einer Watchdog-Rücknahme gilt erst mit true als abgeliefert.
  // null nur, wenn die Datenbank ausgeschaltet ist. Eingeschaltet, aber noch im Start oder gescheitert → false, damit eine
  // Watchdog-Rücknahme später erneut gemeldet wird (Codex 6b615a57 P2).
  let delivered = Promise.resolve(!telemetryStore && (!telemetryStoreSettled || cfg?.telemetry?.enabled === true) ? false : null);
  if (telemetryStore?.writeAuditEntry && !AUDIT_SKIP_EVENTS.has(event)) {
    delivered = telemetryStore.writeAuditEntry({
      eventType: event,
      payload: details,
      actor_ip: options.actor_ip,
      actor_ua: options.actor_ua,
      actor_session: options.actor_session,
      // Plan 09-06: severity routes the level into audit_log.severity (column
      // from migration 015). Falls back to the resolved `level` so 3rd-arg
      // shorthand callers also get a non-null severity.
      severity: options.severity || level,
    }).then((ok) => (ok === undefined ? null : ok), () => false); // writeAuditEntry already logs internally
    // Plan 09-06 (D-06): bump the audit metric for the allowlisted event
    // types. Anything outside the allowlist still hits audit_log — it just
    // doesn't expand the metrics cardinality.
    try {
      if (isAllowedAuditMetricEvent(event)) {
        auditLogEntriesTotal.inc({ event_type: event });
      }
    } catch { /* metric must never break pushLog */ }
  }
  return delivered;
}

// Plan 09-07: Wire the shared safe-async helper with the logger (09-06) and
// pushLog (above). MUST be called before any service.start() fires its first
// safeInterval tick. Throws TypeError if logger or pushLog is missing — fail
// fast at boot rather than silently swallowing interval errors.
configureSafeAsync({ logger: appLogger, pushLog });

// DV-Lease (A24, Christin 23.11.2026): offUntil bleibt der Wanduhr-Zeitpunkt (Status, Protokoll, Installateur-Portal).
// Beim Setzen merkt sich DVhub die Restzeit monoton (stampMono mit wallNow); ob das Lease abgelaufen ist, misst die
// monotone Uhr. Nach einem Rücksprung der Systemzeit blieb die Abregelung sonst um die Sprungweite länger stehen, nach
// einem Sprung vorwärts endete sie vor der Frist des Direktvermarkters. Ohne Marke (z. B. ein Pfad, der offUntil ohne
// Stempel setzt) wie bisher die Wanduhr.
function stampLease() {
  stampMono(state.ctrl, 'offUntil', { wallNow: Date.now() });
}

function expireLeaseIfNeeded() {
  if (state.ctrl.forcedOff && ctrlDeadlinePassed(state.ctrl, 'offUntil')) {
    state.ctrl.forcedOff = false;
    state.ctrl.offUntil = 0;
    state.ctrl.lastSignal = 'lease_expired';
    state.ctrl.updatedAt = Date.now();
    pushLog('ctrl_lease_expired');
    telemetrySafeWrite(() => telemetryStore.writeControlEvent({
      eventType: 'ctrl_lease_expired',
      target: 'dv_control',
      reason: 'lease_expired',
      source: 'direktvermarkter'
    }));
    // feedExcessDcPv: nächster evaluateSchedule()-Lauf setzt den Schedule-Zustand
    if (state.dvLuox) state.dvLuox.setpointPct = 100;
  }
  // LUOX-Teilvorgabe: Watchdog 15 min nicht beschrieben → wieder 100 %.
  dvLimit.expireIfNeeded();
}

function setForcedOff(reason, { until } = {}) {
  state.ctrl.forcedOff = true;
  state.ctrl.offUntil = Number.isFinite(until) ? until : Date.now() + cfg.offLeaseMs;
  stampLease();
  state.ctrl.lastSignal = reason;
  state.ctrl.updatedAt = Date.now();
  pushLog('ctrl_off', { reason, offUntil: new Date(state.ctrl.offUntil).toISOString() });
  telemetrySafeWrite(() => telemetryStore.writeControlEvent({
    eventType: 'ctrl_off',
    target: 'dv_control',
    reason,
    source: 'direktvermarkter',
    meta: { offUntil: new Date(state.ctrl.offUntil).toISOString(), leaseMs: cfg.offLeaseMs }
  }));
  ctx.applyDvVictronControl(false, { reason: 'dv_forced_off' });
}

function clearForcedOff(reason) {
  state.ctrl.forcedOff = false;
  state.ctrl.offUntil = 0;
  state.ctrl.lastSignal = reason;
  state.ctrl.updatedAt = Date.now();
  pushLog('ctrl_on', { reason });
  telemetrySafeWrite(() => telemetryStore.writeControlEvent({
    eventType: 'ctrl_on',
    target: 'dv_control',
    reason,
    source: 'direktvermarkter'
  }));
  // feedExcessDcPv: nächster evaluateSchedule()-Lauf setzt den Schedule-Zustand
}

// LUOX/Lumenaza: Vorgabe 0–100 % mit 15-min-Watchdog (dv-interface-luox.js).
const dvLimit = createDvLimitController({
  state,
  getCfg: () => cfg,
  setForcedOff,
  clearForcedOff,
  // Über den Arbiter: DV-Teilvorgabe und EEBUS-LPP teilen sich den Begrenzer.
  applyDvFeedInLimit: (limitW) => ctx.feedInLimit.set('dv', limitW),
  pushLog,
  writeControlEvent: (event) => telemetrySafeWrite(() => telemetryStore.writeControlEvent(event)),
});
const setDvLimitPct = dvLimit.setDvLimitPct;
const luoxWatchdogRefresh = dvLimit.watchdogRefresh;

function controlValue() {
  expireLeaseIfNeeded();
  return state.ctrl.forcedOff ? 0 : 1;
}

// -- DI Context (activated in Phase 2) ---------------------------------------
// Every create* factory receives this ctx object. Modules use what they need.
// getCfg() is a GETTER -- never pass cfg directly (prevents stale closure on hot-reload).
// After each createXxx(ctx), extend ctx with the new module's public methods.
// Not-Halt für Module ohne eigenen Zustand (Wallbox-Lebenszeichen u. a.).
setNotHaltProbe(() => state.ctrl.discretionaryWritesPaused === true);

const ctx = {
  dvSeqSavedPath: DV_SEQ_SAVED_PATH,
  dvSeqWritedayPath: DV_SEQ_WRITEDAY_PATH,
  sungrowEmsStatePath: SUNGROW_EMS_STATE_PATH,
  sungrowSlaveEmsStatePath: SUNGROW_SLAVE_EMS_STATE_PATH,
  batteryActuatorStatePath,
  // SG-1 a (Christin 06.12.2026): kein Box-Watchdog mehr außerhalb des Tors. Kein Lebenszeichen, kein Merker-Ersatz in
  // /run, keine Rücknahme-Liste: Freigabe, Not-Halt und Neustart stellen zurück wie bei allen Herstellern
  // (sungrow_ems_state.json bleibt). Der Spiegel des Tages-Schreibzählers in /run gehört nicht zum Watchdog.
  sungrowWriteDayMirror: IS_RUNTIME_PROCESS ? createWriteDayMirror({ dataDir: DATA_DIR || __dirname }) : null,
  peakShavingLiftPath: PEAK_SHAVING_LIFT_PATH,
  // Nur der Laufzeit-Prozess schreibt — nur er sichert die Ist-Werte.
  peakShavingBuiltinPath: IS_RUNTIME_PROCESS ? PEAK_SHAVING_BUILTIN_PATH : null,
  // Nur der Laufzeit-Prozess regelt — nur er liest und schreibt den Merker.
  gridConnectionAssistPath: IS_RUNTIME_PROCESS ? GRID_CONNECTION_ASSIST_PATH : null,
  floorHandoffStore,
  state,
  getCfg: () => cfg,
  transport,
  pushLog,
  telemetrySafeWrite,
  persistConfig,
  persistOptimizerRules,
  retryFailedRuleSave,
  getManualScheduleRules,
  replaceManualScheduleRules,
  setForcedOff,
  clearForcedOff,
  expireLeaseIfNeeded,
  setDvLimitPct,
  luoxWatchdogRefresh,
  persistControlState,
  setSystemWarning: (id, message, severity) => setSystemWarning(id, message, severity),
  get db() { return dbPool; }, // lazy getter — dbPool set during createTelemetryStoreIfEnabled()
};

const modbus = createModbusServer(ctx);
const vpnManager = createVpnManager(ctx);
ctx.vpnManager = vpnManager;
// Ersatzweg Modbus-Port (2026-10-18): lauscht der Modbus-Server auf dem
// Ersatzport, leitet der VPN-Manager den Port am Tunnel dorthin um; lauscht er
// auf dem eigentlichen Port, nimmt er die Umleitung (auch eine alte) heraus.
ctx.onModbusListen = ({ requestedPort, port, fallback }) => {
  Promise.resolve(vpnManager.setModbusRedirect(fallback ? { fromPort: requestedPort, toPort: port } : null))
    .catch((e) => pushLog('vpn_modbus_redirect_failed', { error: e?.message || String(e) }));
};
const epex = createEpexFetcher(ctx);
ctx.epexNowNext = epex.epexNowNext;
ctx.energyPath = ENERGY_PATH;
// Review 2026-06-10 (P2-13): boot-race stub. The real onPollComplete is
// assigned inside the un-awaited telemetryReady IIFE (~line 1341), but
// poller.start() fires earlier — the FIRST poll tick used to hit an undefined
// handler (optional chaining hid it) and silently skipped telemetry capture +
// notification evaluation for that cycle. A no-op stub keeps the contract
// explicit until the real handler lands.
ctx.onPollComplete = () => {};
// Netzstrom im Akku (services/optimizer/grid-share.js, Christin 01./02.11.2026):
// virtueller Zähler, wie viel Netzstrom im Akku steckt; sperrt die
// Akku-Einspeisung, solange es mehr als eine kleine Schwelle ist. Gezählt wird
// nur im Runtime-Prozess; ein getrennter Web-Prozess liest die Datei.
// Sperrwechsel vor der Datenbank (siehe onLockChange) und ob sie schon bereit ist.
const pendingGridShareEvents = [];
let telemetryInitDone = false;
ctx.gridShare = createGridShareTracker({
  getCfg: () => ctx.getCfg(),
  pushLog,
  dataDir: DATA_DIR || __dirname,
  readOnly: !IS_RUNTIME_PROCESS,
  // Sperre an/aus → EOS sofort umstellen (Akku-Netzeinspeisung) und neu planen.
  onLockChange: (locked) => {
    const event = {
      eventType: locked ? 'grid_share_lock_on' : 'grid_share_lock_off',
      target: 'battery', valueNum: ctx.gridShare?.summary?.().gridKwh ?? null,
      reason: 'grid_share', source: 'runtime', ts: new Date().toISOString(),
      meta: { sharePct: ctx.gridShare?.summary?.().sharePct ?? null }
    };
    // Der Zähler läuft ab der ersten Abfrage (Befund 7), die Datenbank kommt
    // evtl. erst später: dann vormerken und nach telemetryReady nachtragen
    // (Gegenprüfung 0bd0577a, P3).
    if (!telemetryStore && !telemetryInitDone) {
      if (pendingGridShareEvents.length < 20) pendingGridShareEvents.push(event);
    } else {
      telemetrySafeWrite(() => telemetryStore?.writeControlEvent(event));
    }
    (async () => {
      try { await ctx.eosConfigSync?.sync?.(); }
      catch (e) { pushLog('eos_config_sync_error', { phase: 'grid_share_lock', error: e?.message || String(e) }); }
      try { ctx.optimizerService?.requestEosReplan?.('grid_share_lock'); }
      catch { /* Neuplan ist best effort */ }
    })();
  },
});
// Zähler zurücksetzen (POST /api/battery/grid-share/reset): im getrennten
// Betrieb ist der Zähler des Web-Prozesses nur lesend — der Reset läuft im
// Runtime-Worker, danach liest der Web-Prozess den Stand sofort neu
// (Gegenprüfung Release 1.0.9, P2).
// Ein Zählschritt je Abfrage, aufgerufen von polling.js vor onPollComplete —
// der echte onPollComplete kommt erst nach der Datenbank (Befund 7).
ctx.gridSharePollTick = createGridSharePollTick(ctx);
// Speicherprofil per Klick (S2 a): die Platz-Wache läuft im Runtime-Prozess.
ctx.chooseStorageProfile = async (choice) => {
  if (!IS_RUNTIME_PROCESS) {
    const r = await runtimeCommandClient.send('storage_profile_choose', { choice });
    if (!r.ok) return { ok: false, error: r.error || 'runtime_command_failed' };
    return r.result && typeof r.result === 'object' ? r.result : { ok: false, error: 'runtime_command_failed' };
  }
  if (!ctx.storageGuard) return { ok: false, error: 'storage_guard_unavailable' };
  try {
    // Speichern + sofort im Status; Umsetzung läuft im Hintergrund (Codex 246e360a:
    // nicht den Befehlskanal des Workers blockieren).
    const st = ctx.storageGuard.chooseProfile(choice);
    return { ok: true, mode: st.mode, base: st.base, profile: ctx.storageGuard.profile(), applying: true };
  } catch (e) {
    return { ok: false, error: e.message };
  }
};
ctx.resetGridShare = async ({ reason = '', actor = null } = {}) => {
  if (IS_RUNTIME_PROCESS) return ctx.gridShare.reset({ reason, actor });
  const r = await runtimeCommandClient.send('grid_share_reset', { reason, actor });
  // Zeitlimit oder Worker-Ende: Ergebnis unbekannt — den Stand trotzdem sofort
  // neu lesen (Gegenprüfung fa7ef3a9, P3).
  if (!r.ok) {
    ctx.gridShare.reload?.();
    return { ok: false, error: r.error || 'runtime_command_failed' };
  }
  ctx.gridShare.reload?.();
  return r.result && typeof r.result === 'object' ? r.result : { ok: false, error: 'runtime_command_failed' };
};
if (PROCESS_ROLE === 'runtime-worker' && typeof process.send === 'function') {
  attachRuntimeCommandServer({
    handlers: {
      grid_share_reset: (p) => ctx.gridShare.reset({ reason: p.reason || '', actor: p.actor ?? null }),
      // Direktmeldungen aus dem Web-Prozess (Support-Tunnel, Fern-Support).
      notify_direct: notifyDirectHandler(() => ctx.notificationService),
      // Speicherprofil per Klick (Einstellungen → Speicher).
      storage_profile_choose: (p) => ctx.chooseStorageProfile(p.choice),
      // PV-Kalibrierung von Hand (POST /api/curtailment/recalibrate im Web-Prozess).
      curtailment_recalibrate: (p) => curtailmentRequester.commandHandler(p),
    },
  });
}
// Direktmeldung, egal in welchem Prozess sie entsteht: im Worker-Betrieb hat
// nur der Runtime-Prozess gestartete Kanäle (Codex-Prüfung release/1.0.9, P2).
ctx.notifyDirect = createDirectNotifier({
  isRuntimeProcess: IS_RUNTIME_PROCESS,
  getService: () => ctx.notificationService,
  sendCommand: (type, payload) => runtimeCommandClient.send(type, payload),
});
// Netzanschluss (services/grid-connection): Wächter über die Bezugsgrenze des
// Hausanschlusses. polling.js ruft ihn bei jeder Zählerabfrage auf; die Hebel
// (Sollwert-Decke, Wallbox, Heizstab, EEBUS) fragen ihn ab. Vor dem Poller,
// damit schon die erste Abfrage zählt.
ctx.gridConnection = createGridConnectionGuard(ctx);
// Akku zuerst für mehrere Quellen (§14a, EOS-Schwelle): request/release/
// status — das strengste Ziel gewinnt (services/grid-connection).
ctx.batteryAssist = ctx.gridConnection.batteryAssist;
// M7b: gemeinsamer Modbus-Gesundheitszähler des Master-WR — Poll UND EMS zählen hinein (wie beim Slave der Poller).
// Nur für Sungrow über Modbus; der Poller (createPoller) und der Master-EMS (schedule-eval) legen sich damit über
// dieselbe Verbindung, sodass die Kachel den vollen Master-Modbus-Verkehr zeigt, nicht nur die wenigen EMS-Writes.
// M22: Modbus-Fehler des Masters (Poll + EMS) als sungrow_modbus_error ins Protokoll, Häufungen zusammengefasst.
if (cfg.manufacturer === 'sungrow' && transport.type === 'modbus') ctx.sungrowMasterHealth = createModbusHealth(Date.now, { pushLog, wr: 'master' });
const poller = createPoller(ctx);
ctx.requestPoll = poller.requestPoll;
ctx.getSunTimesCacheForPlanning = getSunTimesCacheForPlanning;
// Tag/Nacht fuer den Leitstand-Powerflow-Hintergrund (Christin 2026-07-08): nutzt die
// Location der kleinen Boersenautomatik (Stage 2) + NOAA-Sonnenzeiten. true=Tag, false=Nacht,
// null=unbekannt. Polar-Tag/-Nacht (hohe Breiten) sauber behandelt; Default DE bei fehlender Loc.
ctx.getIsDay = (now = Date.now()) => {
  try {
    const loc = getSmallMarketAutomationLocation(cfg) || {};
    let lat = Number(loc.latitude), lon = Number(loc.longitude);
    if (!Number.isFinite(lat) || !Number.isFinite(lon) || (lat === 0 && lon === 0)) { lat = 51.1657; lon = 10.4515; }
    const d = new Date(now);
    const sun = computeSunriseSunset({ year: d.getUTCFullYear(), month: d.getUTCMonth() + 1, day: d.getUTCDate(), latitude: lat, longitude: lon });
    if (sun.polar === 'day') return true;
    if (sun.polar === 'night') return false;
    if (!sun.sunriseTs || !sun.sunsetTs) return null;
    const t = Number(now), sr = Date.parse(sun.sunriseTs), ss = Date.parse(sun.sunsetTs);
    return t >= sr && t < ss;
  } catch { return null; }
};
const mab = createMarketAutomationBuilder(ctx);
ctx.regenerateSmallMarketAutomationRules = mab.regenerateSmallMarketAutomationRules;
// Gemeinsamer Modbus-Pool für den ZWEITEN Sungrow-WR (Lesen durch den Companion, Schreiben durch den
// Slave-EMS der Split-Steuerung): EINE Verbindung zum Slave, damit ein WiNet-S (nur ein Modbus-Client) nicht
// durch zwei Verbindungen blockiert. Eigener Pool, damit ein hängender Slave den Master-Pfad nie ausbremst.
ctx.sungrowSlaveTransport = (transport.type === 'modbus')
  ? createModbusTransport({ connectTimeoutMs: cfg.victron?.modbusConnectTimeoutMs })
  : null;
// Schreibtor (VCL-Vertrag v6 D.1, H-1): EIN Tor je Prozess, angelegt neben Transport und Scheduler. Phase 2: der
// Sungrow-EMS (Master UND Slave, schedule-eval.js) schreibt im Legacy-Modus darüber; setEmergencyStop meldet den
// Not-Halt-Eintritt (fence) neben der Modbus-Sperrmarke. Not-Halt-Marke wie die Bestandsprüfungen.
ctx.gate = createLegacyGate({ isHalted: () => state.ctrl?.discretionaryWritesPaused === true });
const scheduler = createScheduleEvaluator(ctx);
ctx.applyDvVictronControl = scheduler.applyDvVictronControl;
// Feldtest-Auslöser „Abregelung testen (X min)" (M14b): über denselben
// Ernstfallpfad (setForcedOff / priceNegative) mit selbst-ablaufendem Lease.
// Das 1-s-Protokoll tastet im expireLeaseInterval unten ab (sample()).
const curtailmentTest = createCurtailmentTest({
  state,
  pushLog,
  getCfg: () => cfg,
  setForcedOff,
  clearForcedOff,
});
ctx.curtailmentTest = curtailmentTest;
// Sungrow-EMS (T-0422): Not-Halt nimmt einen von DVhub gesetzten Zwangsbetrieb
// einmal zurück (services/control-commands.js setEmergencyStop).
ctx.sungrowEms = scheduler.sungrowEms;
// Akku-Aktuatoren der Registry: Not-Halt gibt jeden einmal frei (services/control-commands.js), Beenden ebenso.
ctx.batteryActuators = scheduler.batteryActuators;
ctx.applyDvFeedInLimit = scheduler.applyDvFeedInLimit;
// Eine Einspeisegrenze für alle Quellen (DV-Teilvorgabe, EEBUS-LPP): die
// kleinste gilt, beim Aufheben wird der Wert davor zurückgeschrieben.
ctx.feedInLimit = createFeedInLimitArbiter({
  applyLimit: (limitW) => scheduler.applyDvFeedInLimit(limitW),
  pushLog,
  isPaused: () => state.ctrl.discretionaryWritesPaused === true,
});
// Feste Einspeisegrenze (60/70 %/eigener Wert/keine — ab Werk nicht angegeben):
// Quelle 'fixed' im Begrenzer, Regelschleife für SunSpec-Geräte, Überwachung.
// severity 'error' → roter Hinweis im Leitstand (sonst gelb).
const setSystemWarning = (id, message, severity) => {
  const i = state.systemWarnings.findIndex((w) => w.id === id);
  if (message == null) { if (i >= 0) state.systemWarnings.splice(i, 1); return; }
  const w = severity === 'error' ? { id, message, severity } : { id, message };
  if (i >= 0) state.systemWarnings[i] = w; else state.systemWarnings.push(w);
};
// T-0099 / Fable R2 P2-7: einen aktiven Not-Halt laden, BEVOR der erste Dienst
// startet — hier, sobald setSystemWarning steht. Vorher lag das Laden hinter
// feedInCap.start() (dessen erster Takt läuft sofort und schrieb 2706 einmal),
// peakShaving, gridConnection, multiGx & Co.: sie sahen beim Start im Not-Halt
// noch „nicht pausiert“.
if (IS_RUNTIME_PROCESS) loadControlState();
ctx.feedInCap = createFeedInCap(ctx, { getTransport: () => transport, setWarning: setSystemWarning });
// Strompreis-Zeitraum endet bald ohne Nachfolger (Chrissi 28.10.2026): gelber
// Hinweis 14 Tage vorher — sonst gilt danach still der Grundtarif.
const refreshPricingPeriodWarning = () => {
  try {
    const current = ctx.getCfg();
    setSystemWarning('pricing_period_ending', pricingPeriodEndWarning(current?.userEnergyPricing, Date.now(), { timeZone: current?.schedule?.timezone }));
  } catch (e) {
    pushLog('pricing_period_warning_error', { error: e?.message || String(e) }, 'warn');
  }
};
refreshPricingPeriodWarning();
// Victron-Wallbox eingestellt, aber mit diesem Profil nicht steuerbar.
const refreshVictronWallboxWarning = () => {
  const current = ctx.getCfg();
  setSystemWarning('wallbox_victron_blocked',
    current?.wallbox?.type === 'victron' && victronWallboxBlocked(current) ? VICTRON_WALLBOX_BLOCKED_TEXT : null);
};
refreshVictronWallboxWarning();
victronWallboxWarningRefresh = refreshVictronWallboxWarning;
if (IS_RUNTIME_PROCESS && !victronProfileListReadable) {
  pushLog('wallbox_victron_profile_list_unreadable', { text: 'Liste der mitgelieferten Profile nicht lesbar – die Victron-Wallbox ist nur mit dem Hersteller Victron steuerbar.' }, 'warn');
}
pricingPeriodWarningRefresh = refreshPricingPeriodWarning;
const pricingPeriodWarningTimer = setInterval(refreshPricingPeriodWarning, 10 * 60_000);
pricingPeriodWarningTimer.unref?.();
if (IS_RUNTIME_PROCESS) ctx.feedInCap.start();
// Peak Shaving (GitHub #28): Status + Viertelstunden-Spitzen für den Leitstand.
// Die Regelung selbst sitzt im Steuerpfad (schedule-eval.js); ausgeschaltet
// fragt der Dienst nichts ab und liefert keinen Status.
ctx.peakShaving = createPeakShaving(ctx);
if (IS_RUNTIME_PROCESS) ctx.peakShaving.start();
// Netzanschluss: Rückfalltakt (5 s), falls die Zählerabfrage selbst hängt.
if (IS_RUNTIME_PROCESS) ctx.gridConnection.start();
// Zweite Victron-GX am selben Netzanschluss (services/multi-gx): eigener
// Modbus-Pool, damit eine haengende zweite GX die Hauptanlage nie ausbremst.
// Ohne multiGx.enabled keine einzige Anfrage.
// Wird die zweite Anlage steuerbar oder faellt sie aus, aendert sich der Akku,
// mit dem EOS plant (multi-gx/planning) → Akku-Modell neu an EOS, dann Neuplan,
// damit kein Lauf mit gemischtem Modell (Kapazitaet alt, Ladestand neu) startet.
ctx.onMultiGxAvailability = createEosResyncOnAvailability({
  sync: async () => (ctx.eosConfigSync ? ctx.eosConfigSync.sync() : { ok: true }),
  replan: (reason) => ctx.optimizerService?.requestEosReplan?.(reason),
  pushLog,
});
ctx.multiGx = createMultiGx(ctx, { transport: createModbusTransport({ connectTimeoutMs: cfg.victron?.modbusConnectTimeoutMs }) });
if (IS_RUNTIME_PROCESS) ctx.multiGx.start();
// Zweiter Sungrow-WR im Master/Slave-Parallelbetrieb (services/inverter/sungrow-second): NUR LESEND, eigener
// Modbus-Pool. Steuerung geht laut Sungrow-Doku nur an den Master (createSungrowEms). Ohne
// sungrow.secondInverter.host keine einzige Anfrage.
ctx.sungrowSecond = createSungrowSecond(ctx, { transport: ctx.sungrowSlaveTransport || createModbusTransport({ connectTimeoutMs: cfg.victron?.modbusConnectTimeoutMs }) });
if (IS_RUNTIME_PROCESS) ctx.sungrowSecond.start();
ctx.applyControlTarget = scheduler.applyControlTarget;
// Geteilte Steuer-Primitiven (services/control-commands.js): HTTP-Routen UND der
// MQTT-Command-Subscriber gehen durch denselben geprüften Pfad.
ctx.applyManualControlWrite = (opts) => applyManualControlWrite(ctx, opts);
ctx.setEmergencyStop = (opts) => setEmergencyStop(ctx, opts);
ctx.applyEvConfigPatch = (opts) => applyEvConfigPatch(ctx, opts);
const evccIntegration = createEvccIntegration(ctx);
ctx.evccIntegration = evccIntegration;
// PV-Strings / Solar-Logger: Tracker-Erzeugung aus VRM, CSV fuer pvnode.
const pvStrings = createPvStringsService(ctx);
ctx.pvStrings = pvStrings;
const forecast = createForecastService(ctx);
ctx.forecastService = forecast;
// T-CURTAIL Increment 2b: irradiance-calibrated curtailment estimator. Reads the
// forecast store (weather_observed GHI + pv_calibration) + telemetry. Computation
// only — does not yet drive the displayed KPI (that is Increment 3).
ctx.curtailmentService = createCurtailmentService(ctx, { store: forecast.store });
ctx.curtailmentService.noteConfigChanged(); // Ausgangsgröße merken
// Kalibrierung anfordern (Route): rechnet nur der Laufzeitprozess, siehe createRecalibrationRequester.
const curtailmentRequester = createRecalibrationRequester({
  service: ctx.curtailmentService,
  send: (type, payload) => runtimeCommandClient.send(type, payload),
  pushLog,
});
ctx.requestCurtailmentRecalibration = (win, opts = {}) => (IS_RUNTIME_PROCESS
  ? curtailmentRequester.inProcess(win, opts)
  : curtailmentRequester.viaRuntime(win, opts));

// Phase 07 Plan 07-04: Wave-2 forecast services wired for routes-api.js consumption.
// - pvnodeQuota: single quota authority (REVIEWS L2). Backs /api/forecast/pvnode/quota.
// - pvnodeBackfill: admin-triggered 6-month history backfill (Plan 07-03). Backs
//   POST /api/admin/backfill + GET /api/admin/backfill/status.
// - forecastSnapshots: event-driven authoritative + 00:05 recovery-fallback scheduler
//   (REVIEWS L3). writeSnapshot fired by pv-forecast.js after each successful forecastVersion
//   bump with source='forecast_version_bump'.
const pvnodeQuota = createPvnodeQuota(ctx, { store: forecast.store });
const pvnodeBackfill = createPvnodeBackfill(ctx, {
  pvnodeClient: forecast.pvnodeClient,
  quota: pvnodeQuota,
  store: forecast.store,
  forecastService: forecast
});
const forecastSnapshots = createForecastSnapshots(ctx, {
  store: forecast.store,
  forecastService: forecast
});
ctx.pvnodeQuota = pvnodeQuota;
ctx.pvnodeBackfill = pvnodeBackfill;
ctx.forecastSnapshots = forecastSnapshots;
const optimizer = createOptimizerService(ctx);
ctx.optimizerService = optimizer;
// buildFallbackStatusPayload is assigned later (line ~622) -- family service uses
// it lazily via ctx at call time, so wiring order here is safe.
const familyService = createFamilyService(ctx);
ctx.familyService = familyService;

// Phase 04: Integrations (v0.8)
// Created unconditionally so routes-api.js can access them via ctx.
// Started conditionally in IS_RUNTIME_PROCESS block below.
const mqttHub = createMqttHub(ctx);
ctx.mqttHub = mqttHub;
const mqttPublisher = createMqttPublisher(mqttHub, ctx);
ctx.mqttPublisher = mqttPublisher;
const mqttTopicObserver = createMqttTopicObserver(mqttHub, ctx);
ctx.mqttTopicObserver = mqttTopicObserver;
const teslamateService = createTeslamateSubscriber(mqttHub, ctx);
ctx.teslamateService = teslamateService;
const mqttCommandSubscriber = createMqttCommandSubscriber(mqttHub, ctx);
ctx.mqttCommandSubscriber = mqttCommandSubscriber;
const familyMqttTiles = createFamilyMqttTiles(mqttHub, ctx);
ctx.familyMqttTiles = familyMqttTiles;
// Fahrzeugdaten (Ladestand, angesteckt) über frei wählbare MQTT-Topics — für
// Marken ohne eigene Anbindung, z. B. über Home Assistant (ev-soc.js).
ctx.vehicleMqtt = createVehicleMqtt(mqttHub, ctx);
// Ladestand über evccs Fahrzeug-Treiber (aus, bis eingerichtet; lädt evcc erst dann).
ctx.vehicleEvcc = createVehicleEvcc(ctx, { dataDir: DATA_DIR || '/var/lib/dvhub', getPlugged: () => resolveEvPlugged(ctx) });
if (IS_RUNTIME_PROCESS) ctx.vehicleEvcc.start();
// Ladestand/„angesteckt“ per HTTP-Endpunkt oder Home Assistant REST — fuer jede
// Marke ohne evcc und ohne Broker (services/vehicle-pull, ev-soc.js).
ctx.vehiclePull = createVehiclePull(ctx);
if (IS_RUNTIME_PROCESS) ctx.vehiclePull.start();
// LUOX/Lumenaza (T-0417): eigene Daten aus dem LUOX-Kundenportal — Day-Ahead
// (epex.priceSource 'luox'), Anbieterpreis „LUOX“, täglicher Abgleich der
// Direktvermarktung (luox.dvSync). Ohne Zugangsdaten passiert nichts.
ctx.luox = createLuoxService(ctx, { dataDir: DATA_DIR || '/var/lib/dvhub' });
if (IS_RUNTIME_PROCESS) ctx.luox.start();
else if (IS_WEB_PROCESS) ctx.luox.startReadOnly();
// Bezugspreis vom Stromanbieter (Tibber, LichtBlick, LUOX) mit den Zugangsdaten des
// Kunden — nur aktiv, wenn die Preislogik „Vom Stromanbieter“ gewählt ist.
ctx.tariffProvider = createTariffProviderService(ctx, { dataDir: DATA_DIR || '/var/lib/dvhub' });
if (IS_RUNTIME_PROCESS) ctx.tariffProvider.start();
else if (IS_WEB_PROCESS) ctx.tariffProvider.startReadOnly();
// OCPP-1.6J-Zentrale für OCPP-Wallboxen (ab Werk aus; Port 8887).
ctx.ocppServer = createOcppServer(ctx);
if (IS_RUNTIME_PROCESS) {
  const ocppReconcile = () => ctx.ocppServer.reconcile().catch((e) => pushLog('ocpp_start_error', { error: e?.message || String(e) }));
  ocppReconcile();
  // An/aus und Port wirken ohne Neustart (Einstellungen in der Wallbox-Schublade).
  setInterval(ocppReconcile, 15_000).unref();
}
const deviceService = createDeviceService(ctx, mqttHub);
ctx.deviceService = deviceService;
const notificationService = createNotificationService(ctx);
ctx.notificationService = notificationService;

// T-0113 Tier 3: reverse-SSH support tunnel (customer-controlled, time-bounded,
// killable). Constructed unconditionally so routes-api.js can serve the three
// /api/support/tunnel/* endpoints + the transparency UI status. The tunnel
// process itself only spawns when the customer hits "open" — OFF by default.
const supportTunnel = createSupportTunnel(ctx);
// T-INSTALLER-PORTAL: Kopplungs-/Session-Store für das Installateurs-Portal.
// Unbedingt konstruiert (routes-api.js bedient /api/installer/* darüber);
// Kopplungen müssen vom Kunden per Kopplungs-Code bestätigt werden.
ctx.installerPortal = createInstallerPortal(ctx);
// T-INSTALLER-PORTAL Pull-Pfad: wählt das Online-Portal ausgehend an
// (Sidecar installer-portal-client.json). Gepollt wird nur, wenn der Kunde
// das Portal eingeschaltet hat und eine Kopplung existiert; alle Timer sind
// unref (Test-/Shutdown-sicher). Nur im Web-Prozess starten — im Split-Betrieb
// liefe sonst im Runtime-Worker ein zweiter Poller gegen dasselbe Sidecar.
// DV_INSTALLER_POLL_MS: Poll-Takt überschreiben (E2E-Tests/Diagnose; Default 30 s).
ctx.installerPortalClient = createInstallerPortalClient(ctx, {
  pollIntervalMs: Number(process.env.DV_INSTALLER_POLL_MS) || undefined,
});
if (IS_WEB_PROCESS) ctx.installerPortalClient.startPolling();
// Handy-App (2026-10-22): Kopplung per QR-Code, Ende zu Ende verschlüsselt —
// im Heimnetz über den eigenen Webserver (Upgrade auf MOBILE_LINK_WS_PATH),
// unterwegs ausgehend über das eingestellte Relay. Ab Werk aus
// (mobileLink.enabled); nur im Web-Prozess (Loopback-API, Status-Cache).
// Gestartet wird erst unten, wenn ctx.getDataDir steht (Schlüssel-Sidecar).
ctx.mobileLink = createMobileLink(ctx);
// Datenspende: immer konstruiert (Routen für Einrichtung/Status), gesammelt und
// gesendet wird im Runtime-Prozess — nur dort sind Geräte-/evcc-Werte live.
// Ohne Verknüpfung und Einwilligung (datenspende.enabled) passiert nichts.
// DV_DATENSPENDE_URL / DV_DATENSPENDE_FLUSH_SEC: Server + Versand-Takt nur für
// E2E-Tests/Diagnose überschreiben.
ctx.inputPush = createInputPush(ctx);
ctx.processRole = PROCESS_ROLE;
ctx.datenspende = createDatenspende(ctx, {
  flushIntervalSec: Number(process.env.DV_DATENSPENDE_FLUSH_SEC) || undefined,
});
if (IS_RUNTIME_PROCESS) ctx.datenspende.start();
// Ortsnetz-Auslastung (ortsnetz-auslastung.de): opt-in, Netzspannung L1–L3 +
// Frequenz des Netzzählers alle 5 min — aus den zentralen Netzwerten des
// Pollers (state.victron.gridVoltage), keine eigene Leseverbindung.
ctx.ortsnetz = createOrtsnetz(ctx);
if (IS_RUNTIME_PROCESS) ctx.ortsnetz.start();
// Geräte am Victron GX (Venus OS 3.80: EEBUS-Wärmepumpen/-Wallboxen, Victron-
// Wallbox, AC-Lasten) — per Modbus des GX gesucht und nur gelesen.
ctx.victronGx = createVictronGxDevices(ctx, { getTransport: () => transport });
if (IS_RUNTIME_PROCESS) ctx.victronGx.start();
// T-CROSSCHECK: unbedingt konstruiert (routes-api liest getStatus), gestartet nur
// im Runtime-Prozess und nur wenn konfiguriert (siehe IS_RUNTIME_PROCESS-Block).
const mqttCrossCheck = createMqttCrossCheck(ctx);
ctx.mqttCrossCheck = mqttCrossCheck;
ctx.supportTunnel = supportTunnel;

// Phase 17 Plan 03 — license-service. Constructed unconditionally so
// routes-api.js can destructure ctx.licenseService for the four /api/license/*
// endpoints (Plan 17-03 Task 3) and for the Family-route gate (Plan 17-04).
// SECURITY_HEADERS comes from routes-api.js (imported at top of server.js) so
// the 403 pro_required response shares the canonical header set.
const licenseService = createLicenseService({
  state,
  getCfg: ctx.getCfg,
  pushLog: ctx.pushLog,
  appDir: __dirname,
  securityHeaders: SECURITY_HEADERS,
  // Lizenz auf eine andere Box umgezogen (1.0.10): Meldung über den
  // Benachrichtigungsdienst — im Worker-Betrieb als notify_direct.
  notifyDirect: (msg) => ctx.notifyDirect(msg)
});
ctx.licenseService = licenseService;

// Phase 09.4 gap-closure (Gap 3 step 3): Uptime Kuma alert-push hook. The
// notification service calls ctx.monitoringAlertPush(status, msg) whenever it
// dispatches a notification; that routes through the SAME signed/SSRF-guarded
// send path as the monitoring heartbeat. `monitoringHeartbeatSend` is (re)set
// by startMonitoringHeartbeat() — null when no/blocked pushUrl, in which case
// the hook is a safe no-op. A stable wrapper on ctx survives heartbeat reloads.
let monitoringHeartbeatSend = null;
// „up“ nur, wenn kein anderer Alarm mehr läuft (Entlade-Wächter, Einfrier-
// Wächter, Kreuzprobe): sonst schickte jede Entwarnung bzw. jede gewöhnliche
// Benachrichtigung den Monitor auf „up“, bis der nächste Puls ihn zurücksetzt.
// opts.clears = der Wächter, der gerade aufhebt (Gegenprüfung 5c6520cb, P3).
ctx.monitoringAlertPush = (status, msg, opts = {}) => {
  if (typeof monitoringHeartbeatSend !== 'function') return Promise.resolve();
  try {
    if (status === 'up') {
      const hb = setpointFollowHeartbeat(state, msg, { except: opts?.clears });
      return Promise.resolve(monitoringHeartbeatSend(hb.msg, hb.status));
    }
    return Promise.resolve(monitoringHeartbeatSend(msg, status));
  } catch { return Promise.resolve(); }
};

// Phase 19 Plan 19-01: Forecast Inspector — read-only diagnostic factory.
// The inspector composes existing forecast/store/telemetry services and
// shapes their state for the /api/forecast/inspector/* read endpoints.
// Pro-gating happens at the route layer (routes-api.js) via licenseService.requirePro.
// Note: telemetryStore is read LAZILY from ctx (Phase 18 lesson) — ctx.telemetryStore
// is set later inside the telemetryReady IIFE, AFTER this wiring runs.
// Phase 19 Plan 19-05: dedicated Inspector EOS adapter with 5s timeout.
// The optimizer pipeline (services/optimizer/index.js) keeps its own 30s
// adapter for production MILP solves. This second instance is exclusively
// for Inspector reads — its tight timeout caps the operator-poll blast radius
// when EOS is hung (T-19-05 mitigation, Pitfall 7 in 19-RESEARCH).
const eosAdapterInspector = createEosAdapterForInspector(ctx, { timeoutMs: 5000 });
// Expose the tight-timeout inspector adapter on ctx so routes-api.js can run a
// live EOS reachability check (e.g. /api/integrations/dveos). Without this,
// ctx.eosAdapter was undefined and the DV-EOS card always showed "nicht erreichbar".
ctx.eosAdapter = eosAdapterInspector;
// Zentraler EOS-Monitor: EIN Punkt für „läuft EOS?“ (up/busy/down) und den
// letzten Plan. Kachel, DV-EOS-Karte, Inspector, Neustart-Wache und die
// Bridges lesen hier, statt EOS jeweils selbst zu fragen (eos-monitor.js).
const eosAdapterMonitor = createEosAdapterForInspector(ctx, { timeoutMs: 15_000 });
ctx.eosMonitor = createEosMonitor({
  isEnabled: () => resolveEosProxy(ctx.getCfg()).enabled,
  getHealth: () => eosAdapterMonitor.getHealth(),
  fetchSolution: (rows) => eosAdapterMonitor.getOptimizationSolution(rows),
});
ctx.eosMonitor.start();
// EOS neu starten — Knopf in der Oberfläche (POST /api/eos/restart) und Wache
// für hängende Läufe (eos-restarter.js). systemctl restart wartet, bis EOS
// beendet ist; ein hängender Rechenprozess braucht dafür bis zu TimeoutStopSec.
ctx.eosRestarter = createEosRestarter({
  getCfg: () => ctx.getCfg(),
  state,
  exec: async (args) => {
    const parts = serviceCommandParts(args);
    try {
      await execFileAsync(parts.command, parts.args, { timeout: 150_000 });
      return { ok: true };
    } catch (error) {
      return { ok: false, error: String(error.stderr || error.stdout || error.message || 'command failed').trim() };
    }
  },
  serviceName: process.env.DV_EOS_SERVICE_NAME || 'eos.service',
  inContainer: process.env.DVHUB_RUNTIME === 'container',
  pushLog,
});
// Die Wache liest state.optimizer.eosRun — der liegt dort, wo die Läufe angestoßen werden.
if (IS_RUNTIME_PROCESS) ctx.eosRestarter.start();
// EOS → evcc: reicht EOS' E-Auto-Plan (Laden/Stopp + Ladestrom) an den
// gewaehlten evcc-Ladepunkt weiter. Liest die Loesung ueber den Inspector-
// Adapter (kurzes Timeout — ein haengendes EOS blockiert den Takt nicht lange).
// Direkt angebundene Wallbox (ohne evcc) — eine Stelle für alle Aufrufer.
function buildWallboxAdapter(type) {
  if (type === 'openevse') return createOpenEvseAdapter(() => ctx.getCfg()?.wallbox?.openevse);
  if (type === 'goe') return createGoeAdapter(() => ctx.getCfg()?.wallbox?.goe);
  if (type === 'wattpilot') return createWattpilotAdapter(() => ctx.getCfg()?.wallbox?.wattpilot);
  if (type === 'victron') return createVictronEvcsAdapter(() => ctx.getCfg()?.wallbox?.victron, {
    getVictron: () => ctx.getCfg()?.victron, getTransport: () => transport,
    isBlocked: () => victronWallboxBlocked(ctx.getCfg()),
    findUnit: (kind) => ctx.victronGx?.findUnit?.(kind) ?? null
  });
  if (type === 'openwb') return createOpenWbAdapter(() => ctx.getCfg()?.wallbox?.openwb);
  if (type === 'eebus') return createEebusWallboxAdapter(() => ctx.getCfg()?.wallbox?.eebus, { getEebus: () => ctx.eebus });
  if (type === 'charx') return createCharxAdapter(() => ctx.getCfg()?.wallbox?.charx, { getTransport: wallboxModbus });
  if (type === 'warp') return createWarpAdapter(() => ctx.getCfg()?.wallbox?.warp);
  if (type === 'phoenix') return createPhoenixAdapter(() => ctx.getCfg()?.wallbox?.phoenix, { getTransport: wallboxModbus });
  if (type === 'em2go') return createEm2goAdapter(() => ctx.getCfg()?.wallbox?.em2go, { getTransport: wallboxModbus });
  if (type === 'daheimladen') return createDaheimladenAdapter(() => ctx.getCfg()?.wallbox?.daheimladen, { getTransport: wallboxModbus });
  if (type === 'schneider') return createSchneiderAdapter(() => ctx.getCfg()?.wallbox?.schneider, { getTransport: wallboxModbus });
  if (type === 'smartevse') return createSmartevseAdapter(() => ctx.getCfg()?.wallbox?.smartevse);
  if (type === 'nexblue') return createNexblueAdapter(() => ctx.getCfg()?.wallbox?.nexblue, { getTransport: wallboxModbus });
  if (type === 'smartwb') return createSmartwbAdapter(() => ctx.getCfg()?.wallbox?.smartwb);
  if (type === 'abl') return createAblAdapter(() => ctx.getCfg()?.wallbox?.abl, { getTransport: wallboxModbus });
  if (type === 'nrgkick') return createNrgkickAdapter(() => ctx.getCfg()?.wallbox?.nrgkick);
  if (type === 'peblar') return createPeblarAdapter(() => ctx.getCfg()?.wallbox?.peblar, { getTransport: wallboxModbus });
  if (type === 'salia') return createSaliaAdapter(() => ctx.getCfg()?.wallbox?.salia, { getTransport: wallboxModbus });
  if (type === 'bender') return createBenderAdapter(() => ctx.getCfg()?.wallbox?.bender, { getTransport: wallboxModbus });
  if (type === 'heidelberg') return createHeidelbergAdapter(() => ctx.getCfg()?.wallbox?.heidelberg, { getTransport: wallboxModbus });
  if (type === 'keba') return createKebaAdapter(() => ctx.getCfg()?.wallbox?.keba, { getTransport: wallboxModbus });
  if (type === 'ocpp') return createOcppAdapter(() => ctx.getCfg()?.wallbox?.ocpp, { getServer: () => ctx.ocppServer });
  return null;
}
// Ein Adapter je Typ und Einstellung: Statusabfrage, Steuerung und EOS-Brücke teilen
// sich den Zustand (Lebenszeichen, gemerkter Modus, Entprellung).
const wallboxAdapterCache = createWallboxAdapterCache(buildWallboxAdapter, (type) => {
  const c = ctx.getCfg() || {};
  return type === 'ocpp' ? { wb: c.wallbox?.ocpp, ocpp: c.ocpp } : c.wallbox?.[type];
});
function directWallboxAdapter(type) {
  return wallboxAdapterCache.get(type);
}
// Auch für die Einstellungsseite (Live-Zustand der Victron-Wallbox, routes-api.js).
ctx.directWallboxAdapter = directWallboxAdapter;

// Ladestand für den Max-Stopp nur aus dem laufenden Ansteckvorgang (Fable R5 P3-2).
const evMaxStopSoc = createMaxStopSoc();
const eosEvccBridge = createEosEvccBridge({
  getCfg: () => ctx.getCfg(),
  getSolution: () => ctx.eosMonitor.latestSolution(),
  // Wohin der Befehl geht: evcc (Standard) oder direkt an OpenEVSE / go-e / Wattpilot.
  getCharger: (cfg, bc) => directWallboxAdapter(bc.charger)
    || createEvccAdapter(evccIntegration, () => bc.loadpoint, () => bc.stopMode),
  isProActive: () => ctx.licenseService?.isProActive?.() !== false,
  isPaused: () => state.ctrl?.discretionaryWritesPaused === true,
  // §14a-Anteil (services/paragraph14a) und Netzanschluss (services/grid-connection):
  // die kleinste Grenze gilt.
  getGridCapW: () => wallboxGridCapW(
    Number.isFinite(state.ctrl?.p14aWallboxCapW) ? state.ctrl.p14aWallboxCapW : null,
    ctx.gridConnection?.capW?.('wallbox') ?? null
  ),
  // Nach dem Start: bis §14a (Steuerbox, Relais) bekannt ist, nichts freigeben.
  getLimitsKnown: () => !IS_RUNTIME_PROCESS || ctx.p14a?.limitsKnown?.() !== false,
  // Netzanschluss-Wächter: Deckel je Wallbox-Gerät (auch weitere evcc-Ladepunkte).
  getDeviceCapW: (id) => ctx.gridConnection?.capW?.(id) ?? null,
  getEvccLoadpoints: () => evccIntegration.getLoadpoints(),
  // Phasen von außen umgestellt? Nur Meldungen nach dem eigenen Befehl zählen.
  getEvccPolledAt: () => evccIntegration.getStatus?.()?.lastPolledAt ?? null,
  // Max-Ladestand „wenn günstig“: nur wenn er gilt (EOS kennt die Wertstufen,
  // Max an); Ladestand aus derselben Quelle wie für EOS (ev-soc.js).
  getEvMaxStop: () => {
    // Ladestand nur aus dem laufenden Ansteckvorgang (Fable R5 P3-2); die
    // Steck-Beobachtung läuft immer mit, auch ohne Max-Ladestand.
    const reading = evMaxStopSoc.resolve(ctx);
    const maxSocPct = evMaxStopSocPct(state);
    if (maxSocPct === null) return null;
    return { maxSocPct, socPct: reading?.pct ?? null };
  },
  pushLog: (event, data) => ctx.pushLog?.(event, data),
  // „Sofort laden“ ueberlebt einen Neustart (Update mitten im Laden) — eigene
  // kleine Datei, Laufzeitzustand gehoert nicht in config.json.
  loadOverride: () => (fs.existsSync(EV_OVERRIDE_PATH) ? JSON.parse(fs.readFileSync(EV_OVERRIDE_PATH, 'utf8')) : null),
  saveOverride: (ov) => {
    if (ov) atomicWriteControlState(EV_OVERRIDE_PATH, ov);
    else if (fs.existsSync(EV_OVERRIDE_PATH)) fs.unlinkSync(EV_OVERRIDE_PATH);
  },
  // Welche Befehle DVhub an welcher Wallbox stehen hat (Not-Halt, Freigabe
  // einer Grenz-Vorgabe nach einem Neustart).
  loadOwned: () => (fs.existsSync(EV_OWNED_PATH) ? JSON.parse(fs.readFileSync(EV_OWNED_PATH, 'utf8')) : null),
  saveOwned: (list) => {
    if (list) atomicWriteControlState(EV_OWNED_PATH, list);
    else if (fs.existsSync(EV_OWNED_PATH)) fs.unlinkSync(EV_OWNED_PATH);
  }
});
ctx.eosEvccBridge = eosEvccBridge;

// EEBUS (§14a-Steuerbox, EEBUS-Geräte) über den Hilfsprozess dvhub-eebus.
const eebusService = createEebusService(ctx, { dataDir: DATA_DIR || undefined });
ctx.eebus = eebusService;
// § 14a EnWG: Vorgabe des Netzbetreibers (EEBUS oder Steuerbox-Relais) auf
// Wärmepumpe, Wallbox und Speicher aufteilen, Mindestleistung Pmin,14a.
// dataDir: letzter Relais-Zustand übersteht einen Neustart (p14a_relay.json).
const paragraph14aService = createParagraph14aService(ctx, { dataDir: DATA_DIR || __dirname });
ctx.p14a = paragraph14aService;
// Systemuhr gegen einen Zeitserver prüfen (nur prüfen und warnen — stellen
// muss das Betriebssystem der Box, siehe services/clock-check.js).
const clockCheck = createClockCheck({ getCfg: () => ctx.getCfg(), state, pushLog });

// Steck-/Ladezustand direkt von OpenEVSE / go-e (alle 15 s) — Quelle für die
// Steck-Wache und die E-Auto-Kachel, wenn die Wallbox nicht evcc ist.
ctx.chargerStatus = createChargerStatusPoller({
  getCfg: () => ctx.getCfg(),
  getAdapter: (type) => directWallboxAdapter(type),
});
if (IS_RUNTIME_PROCESS) ctx.chargerStatus.start();

// Die eine Hauptwallbox (Integrationen → Wallbox): evcc oder eine direkt
// angebundene Box — gilt für Anzeige, Abfrage und Steuerung überall.
ctx.mainWallbox = createMainWallbox({
  getCfg: () => ctx.getCfg(),
  evccIntegration,
  chargerStatus: ctx.chargerStatus,
  getAdapter: (type) => directWallboxAdapter(type),
  // Jeder Moduswechsel von Hand läuft durch die Brücke (Leistungsgrenzen).
  getBridge: () => ctx.eosEvccBridge,
});

// Planbare Verbraucher (2026-09-26): Aktor (Endpunkt-Routing) + Aktuierungs-Bridge.
// Deferrable Geräte folgen dem EOS-home_appliance-Dispatch, modulierende Heizstäbe
// dem PV-Überschuss. Wird alle 30 s getickt (server start()-Block).
const deviceActuator = createDeviceActuator({
  hub: mqttHub,
  deviceService,
  getCfg: () => ctx.getCfg(),
  pushLog: (event, data) => ctx.pushLog?.(event, data),
});
ctx.deviceActuator = deviceActuator;
const eosDeviceBridge = createEosDeviceBridge({
  getCfg: () => ctx.getCfg(),
  getSolution: () => ctx.eosMonitor.latestSolution(),
  actuator: deviceActuator,
  state,
  pushLog: (event, data) => ctx.pushLog?.(event, data),
  // Heizstab-Option „Pausieren, solange das E-Auto lädt“: dieselbe Wallbox wie
  // die EOS-Brücke (evcc aus dem Poll-Cache, OpenEVSE/go-e direkt).
  isEvCharging: createEvChargingProbe({
    getCfg: () => ctx.getCfg(),
    evccIntegration,
    getAdapter: (type) => directWallboxAdapter(type),
  }),
});
ctx.eosDeviceBridge = eosDeviceBridge;

// my-PV-Heizstäbe (AC THOR / ELWA 2) direkt per Modbus, eigener schneller Takt.
// Auto-Vorrang aus der Hauptwallbox.
const mypvRegulator = createMypvRegulator({
  getCfg: () => ctx.getCfg(),
  state,
  pushLog,
  getCharger: () => {
    const w = ctx.mainWallbox?.state?.();
    return w?.available ? { connected: w.connected === true, charging: w.charging === true, carState: w.carState } : null;
  },
  // Netzanschluss: Grenze des Wächters je Heizstab (services/grid-connection).
  getCapW: (id) => ctx.gridConnection?.capW?.(`heater:${id}`) ?? null,
});
ctx.mypvRegulator = mypvRegulator;

const inspector = createInspector(ctx, {
  store: forecast.store,
  eosAdapter: eosAdapterInspector,
  eosMonitor: ctx.eosMonitor,
  forecastService: forecast,
});
ctx.inspector = inspector;

// Phase 21 (2026-05-23): push DVhub battery + inverter settings into EOS so
// the genetic optimizer plans for the real 43-kWh / 18-kW hardware instead of
// its 8-kWh / 5-kW bootstrap defaults. Wired into ctx.saveAndApplyConfig below
// (auto-sync on every config save) and the boot start() block (one-shot
// reconcile after EOS first becomes reachable).
// Autonom kalibrierte Wechselrichter-Kurve (services/inverter-efficiency/curve.js).
// Vor dem Config-Sync angelegt, damit schon der erste Sync nach dem Boot den
// zuletzt kalibrierten Wert aus der Datei mitschickt.
ctx.inverterCurve = createInverterCurveCalibrator({
  getDb: () => ctx.db,
  getCfg: () => ctx.getCfg(),
  filePath: path.join(DATA_DIR || __dirname, 'inverter-curve.json'),
  pushLog: (event, data) => ctx.pushLog?.(event, data),
  // Kurve geändert → EOS sofort neu konfigurieren (sonst erst beim nächsten Sync).
  onChange: () => ctx.eosConfigSync?.sync?.(),
});
const eosConfigSync = createEosConfigSync(ctx);
ctx.eosConfigSync = eosConfigSync;
// Schon beim Erkennen im Monitor (alle 30 s): Bis die Wache der Brücke reagiert
// (alle 60 s), ließe ein anderer Abgleich sonst alles Unveränderte aus.
ctx.eosMonitor?.onRestart?.(() => eosConfigSync.noteEosRestart(`restart#${ctx.eosMonitor.status().restarts}`));

// E-Auto (ev-watch.js): minuetlich Ladestand merken, Steck-Wache,
// Vorplanung vor einer Ankunft und Abfahrt/Ziel/Ladestart an EOS. Der volle
// Abgleich alle 15 min waere zu spaet: ein vergangener Termin heisst fuer EOS
// "sofort mit voller Leistung laden".
// Letzter bekannter Ladestand (ev-arrival.js): Schaetzbasis fuer den
// erwarteten Ladestand bei Ankunft, auch nach dem Abstecken und Neustart.
ctx.evSocMemory = createEvSocMemory({ filePath: path.join(DATA_DIR || __dirname, 'ev-soc-last.json') });
const evWatch = createEvWatch({
  ctx,
  eosConfigSync,
  requestReplan: (why) => optimizer.requestEosReplan(why),
  pushLog,
});
const evDepartureTimer = safeInterval('ev-departure.watch', () => evWatch.tick(), 60_000);
// Phase 22.1 (2026-05-24): bridges DVhub's 15-min ensemble PV forecast,
// EnergyCharts spot cache and hour-of-day load model into EOS via the
// *Import providers. ctx.eosConfigSync switches EOS to those providers; this
// bridge feeds them. push()/start() are wired into the boot path and the
// saveAndApplyConfig hook below so the data lands BEFORE the provider flip.
// Marktprämien-Modulation (2026-06-21): give the bridge lazy read access to the
// fixed prior-year Solar market value (MW) and the BNetzA applicable value (AW)
// so it can value EOS feed-in at spot + Marktprämie instead of raw spot. Both
// underlying services are module-level (applicableValueService is a const above;
// energyChartsMarketValueService is assigned during init) — these closures
// resolve them lazily at push() time, long after init has wired them.
ctx.getSolarMarketValueSummary = ({ year }) =>
  energyChartsMarketValueService?.getSolarMarketValueSummary?.({ year });
ctx.getApplicableValueSummary = ({ year, pvPlants }) =>
  applicableValueService?.getApplicableValueSummary?.({ year, pvPlants });
// Quelle und Stand der anzulegenden Werte für die Einstellungen (GET /api/config).
ctx.getApplicableValueStatus = () => applicableValueService?.getStatus?.() ?? null;
// Preisschwanz für EOS (1.0.11): Residuallast-Prognose von dvhub.online,
// letzte gültige auf der Platte (übersteht Neustarts, höchstens 48 h alt).
// Kennung ohne persönliche Daten: nur Programm und Version.
ctx.priceOutlook = createPriceOutlookService({
  getCfg: () => cfg,
  cacheFile: path.join(DATA_DIR || __dirname, 'price_outlook_cache.json'),
  pushLog,
  userAgent: `DVhub/${String(APP_VERSION?.version || 'unknown').replace(/[^0-9A-Za-z.+-]/g, '')} (price-outlook)`,
});
ctx.priceOutlook.start();
const eosForecastBridge = createEosForecastBridge(ctx);
// Nur noch fuer optimizer.eosStartAfterPreviousRun (EOS rechnet nach eigenem
// Takt): dann liest EOS den SoC aus Messwerten und verlangt ihn hoechstens
// 300 s alt — minuetlich nachschicken. Im Standard stoesst DVhub die Laeufe an
// und gibt den SoC im Aufruf mit (eos-run-trigger.js); pushFreshSoc() tut dann
// nichts. Ebenso, solange der Abgleich kein EOS 0.4 erkannt hat.
// Minütlich (EOS nimmt den SoC bis 5 min alt). Kostet keine Schreibzugriffe
// mehr, seit EOS nicht mehr automatisch auf die Platte speichert.
const eosFreshSocTimer = safeInterval('eos-fresh-soc', () => eosForecastBridge.pushFreshSoc(), 60_000);
ctx.eosForecastBridge = eosForecastBridge;

// EOS im Fernbetrieb (optimizer.eosProxy.mode = 'remote', eos-remote.js): eine
// EOS-Fassade auf 127.0.0.1 nimmt alles an, was die EOS-Module sonst an ein
// lokales EOS schicken, und rechnet jeden Lauf beim DVhub-Rechendienst.
// Läuft im Prozess, der auch die Läufe anstößt (runtime/monolith); ein reiner
// Web-Prozess zeigt auf denselben festen Port. Grenze im getrennten Betrieb
// (DVHUB_ENABLE_RUNTIME_WORKER=1, von keinem Installer genutzt): Zustand und
// Diagnosepaket der Fassade liegen nur im Runtime-Prozess, die Oberfläche des
// Web-Prozesses zeigt dann nur „startet“.
const EOS_REMOTE_PORT = Number(process.env.DVHUB_EOS_REMOTE_PORT) || EOS_REMOTE_FACADE_PORT;
let eosRemoteFacade = null;
let eosRemoteReconciling = null;
function reconcileEosRemote() {
  if (eosRemoteReconciling) return eosRemoteReconciling;
  eosRemoteReconciling = (async () => {
    const want = eosRemoteActive(ctx.getCfg());
    if (!IS_RUNTIME_PROCESS) {
      setEosRemoteFacadeUrl(want ? `http://127.0.0.1:${EOS_REMOTE_PORT}` : null);
      return;
    }
    if (want && !eosRemoteFacade) {
      const facade = createEosRemoteFacade({
        getCfg: () => ctx.getCfg(),
        getLicenceProof: () => licenseService.getRemoteProof(),
        // Token aus dem Einschreiben in die Config (geschwärzt wie andere Tokens).
        // Direkt gespeichert, ohne den EOS-Abgleich des ctx-Wrappers.
        saveToken: async (token, endpoint) => {
          const next = JSON.parse(JSON.stringify(rawCfg || {}));
          next.optimizer = next.optimizer || {};
          next.optimizer.eosProxy = next.optimizer.eosProxy || {};
          next.optimizer.eosProxy.remote = next.optimizer.eosProxy.remote || {};
          next.optimizer.eosProxy.remote.token = token;
          next.optimizer.eosProxy.remote.tokenEndpoint = endpoint;
          saveAndApplyConfig(next);
        },
        state,
        pushLog,
        eosVersion: readEosPin(__dirname),
      });
      let url;
      try {
        url = await facade.start({ port: EOS_REMOTE_PORT });
      } catch (err) {
        if (PROCESS_ROLE !== 'monolith') throw err;
        url = await facade.start({ port: 0 });
        pushLog('eos_remote_port_fallback', { port: EOS_REMOTE_PORT, error: err.message });
      }
      eosRemoteFacade = facade;
      ctx.eosRemote = facade;
      setEosRemoteFacadeUrl(url);
      pushLog('eos_remote_started', { url });
    } else if (!want && eosRemoteFacade) {
      const facade = eosRemoteFacade;
      eosRemoteFacade = null;
      ctx.eosRemote = null;
      setEosRemoteFacadeUrl(null);
      await facade.stop();
      if (state.optimizer) state.optimizer.eosRemote = null;
      pushLog('eos_remote_stopped', {});
    }
  })()
    .catch((err) => pushLog('eos_remote_error', { error: err?.message || String(err) }))
    .finally(() => { eosRemoteReconciling = null; });
  return eosRemoteReconciling;
}
reconcileEosRemote();

// -- ctx extensions for routes-api.js ---
ctx.controlValue = controlValue;
ctx.needsSetup = () => loadedConfig.needsSetup;
ctx.getConfigPath = () => CONFIG_PATH;
ctx.getRawCfg = () => rawCfg;
ctx.getLoadedConfig = () => loadedConfig;
ctx.getConfigDefinition = () => CONFIG_DEFINITION;
ctx.getAppVersion = () => APP_VERSION;
// DVhub-EOS-Bauidentität (Rust-Kern + Build-Tag) für die Anzeige in /api/eos/status —
// der rohe /v1/health-version-String ist nur Upstreams Paketnummer (0.3.0.dev…).
ctx.eosBuildInfo = readEosBuildInfo(__dirname);
ctx.getAppBuild = () => APP_BUILD;
ctx.getTransportType = () => transport.type;
ctx.getAppDir = () => __dirname;
ctx.getDataDir = () => DATA_DIR || __dirname;
if (IS_WEB_PROCESS) {
  try { ctx.mobileLink.start(); } catch (e) { pushLog('mobile_link_start_error', { error: e?.message || String(e) }); }
}
ctx.getRepoRoot = () => path.resolve(__dirname, '..');
ctx.scanTransport = scanTransport;
ctx.fetchEpexDay = () => epex.fetchEpexDay();
ctx.fetchVrmForecast = () => epex.fetchVrmForecast();
ctx.getCachedRuntimeStatusPayload = getCachedRuntimeStatusPayload;
ctx.buildRuntimeRouteMeta = buildRuntimeRouteMeta;
ctx.buildFallbackStatusPayload = (now) => buildCurrentStatusPayload({ now });
ctx.buildSystemDiscoveryPayload = buildSystemDiscoveryPayload;

// -- ctx extensions for admin/mutation routes (Plan 2) ---
ctx.saveAndApplyConfig = (incomingConfig, opts = {}) => {
  const result = saveAndApplyConfig(restoreRedacted(incomingConfig, rawCfg), opts);
  // Fernbetrieb an/aus: Fassade starten oder beenden, bevor der EOS-Abgleich unten läuft.
  const eosRemoteReady = reconcileEosRemote();
  // WS3: recompute the PVGIS expected-production cache when the user changes
  // their string geometry (forecast.pv.strings) or location — so a changed
  // orientation immediately yields a new curtailment baseline. refresh() is a
  // cache hit (no network) when the geometry hash is unchanged.
  if (pvgisExpectedProductionService) {
    pvgisExpectedProductionService.refresh()
      .catch((e) => { try { pushLog('pvgis_expected_refresh_error', { phase: 'after_save', error: e?.message || String(e) }); } catch { /* swallow */ } });
  }
  // Phase 21: fire-and-forget EOS reconcile so the genetic optimizer always
  // sees the operator's current battery + inverter limits. Triggers on every
  // /api/config-style write (optimizer settings, pricing, mispel.pvKwp …);
  // schedule-only writes from persistConfig() bypass this wrapper which is
  // fine — they never touch the synced fields.
  ctx.eosAfterSave = null;
  if (eosConfigSync) {
    // Push DVhub forecasts BEFORE the provider-flip so EOS' *Import series
    // are already populated when config-sync points elecprice/load/pvforecast
    // at them. Without this ordering EOS would briefly see empty series
    // and bail out of the next genetic run.
    // ctx.eosAfterSave: der Neuplan nach dem Speichern wartet darauf
    // (routes-api.js requestEosReplanAfterSave).
    ctx.eosAfterSave = (async () => {
      await eosRemoteReady;
      try { if (eosForecastBridge) await eosForecastBridge.push(); }
      catch (e) {
        try { pushLog('eos_forecast_bridge_error', { phase: 'after_save', error: e?.message || String(e) }); }
        catch { /* swallow */ }
      }
      try { await eosConfigSync.sync(); }
      catch (e) {
        try { pushLog('eos_config_sync_error', { phase: 'after_save', error: e?.message || String(e) }); }
        catch { /* never block save on telemetry */ }
      }
    })();
  }
  return result;
};
ctx.scheduleServiceRestart = () => scheduleServiceRestart();
ctx.runServiceCommand = (args) => runServiceCommand(args);
ctx.getServiceActionsEnabled = () => SERVICE_ACTIONS_ENABLED;
ctx.getServiceName = () => SERVICE_NAME;
ctx.getServiceUseSudo = () => SERVICE_USE_SUDO;
ctx.assertValidRuntimeCommand = (type, payload) => assertValidRuntimeCommand(type, payload);

const routes = createApiRoutes(ctx);
// After createApiRoutes returns, ctx.costSummary and ctx.userEnergyPricingSummary
// are set by the factory (ctx mutation pattern).

// SEC-01: REDACTED_PATHS + restoreRedacted imported from config-redaction.js (shared module)

export async function buildSystemDiscoveryPayload({
  query = {},
  discoverSystems = discoverConfiguredSystems,
  now = () => Date.now()
} = {}) {
  const manufacturer = String(query?.manufacturer || '').trim().toLowerCase();
  const startedAt = now();

  if (!manufacturer) {
    return {
      ok: false,
      manufacturer: '',
      systems: [],
      error: 'manufacturer query required',
      meta: {
        durationMs: Math.max(0, now() - startedAt),
        cached: false
      }
    };
  }

  try {
    const systems = await discoverSystems({ manufacturer });
    return {
      ok: true,
      manufacturer,
      systems,
      meta: {
        durationMs: Math.max(0, now() - startedAt),
        cached: false
      }
    };
  } catch (error) {
    return {
      ok: false,
      manufacturer,
      systems: [],
      error: error?.message || 'system discovery failed',
      meta: {
        durationMs: Math.max(0, now() - startedAt),
        cached: false
      }
    };
  }
}

function serviceCommandParts(args) {
  if (SERVICE_USE_SUDO) return { command: 'sudo', args: ['-n', 'systemctl', ...args] };
  return { command: 'systemctl', args };
}

async function runServiceCommand(args) {
  const parts = serviceCommandParts(args);
  try {
    const result = await execFileAsync(parts.command, parts.args, { timeout: 8000 });
    return {
      ok: true,
      command: `${parts.command} ${parts.args.join(' ')}`,
      stdout: String(result.stdout || '').trim(),
      stderr: String(result.stderr || '').trim()
    };
  } catch (error) {
    return {
      ok: false,
      command: `${parts.command} ${parts.args.join(' ')}`,
      error: String(error.stderr || error.stdout || error.message || 'command failed').trim()
    };
  }
}

function scheduleServiceRestart() {
  const parts = serviceCommandParts(['restart', SERVICE_NAME]);
  const helperScript = `
    const { spawn } = require('node:child_process');
    setTimeout(() => {
      const child = spawn(${JSON.stringify(parts.command)}, ${JSON.stringify(parts.args)}, {
        detached: true,
        stdio: 'ignore'
      });
      child.unref();
    }, 1200);
  `;
  const helper = spawn(process.execPath, ['-e', helperScript], {
    detached: true,
    stdio: 'ignore'
  });
  helper.unref();
}

// Phase 21 (operator request 2026-05-23) — EOSdash reverse-proxy.
// Forwards /eosdash/* → 127.0.0.1:8504/*, injects <base href="/eosdash/">
// into HTML responses so htmx and other relative URLs route back through
// the proxy. Lets us iframe EOSdash from a DVhub Settings tab.
const eosdashProxy = createEosdashProxy(ctx);

// Speicher-Wächter: protokolliert Speichersprünge mit dem, was gerade lief.
ctx.memoryWatch = createMemoryWatch({ pushLog });
ctx.memoryWatch.start();

const web = http.createServer(async (req, res) => {
  try {
    const url = new URL(req.url, `http://${req.headers.host}`);

    const reqStart = Date.now();
    const reqDone = trackRequest(req.method, url.pathname);
    res.on('close', reqDone);
    res.on('finish', () => {
      reqDone();
      const ms = Date.now() - reqStart;
      // Ins Journal nur, was zählt (SD-Karte: vorher jede UI-Abfrage, ~27
      // Zeilen/min): Änderungen, Fehler, langsame Anfragen. Alles mit
      // DVHUB_LOG_REQUESTS=1.
      if (req.method !== 'GET' || res.statusCode >= 400 || ms >= 2000 || process.env.DVHUB_LOG_REQUESTS === '1') {
        console.log(`${req.method} ${url.pathname} ${res.statusCode} ${ms}ms`);
      }
    });

    // Plan 08-04 Task 2 Step 5: CORS allowlist + Host-header guard.
    // Previous implementation echoed any same-Host origin back — which made
    // a cross-origin request from http://<lan-ip>:port (attacker-controlled
    // DNS rebind / same-Host redirect) appear trusted. Now we only emit
    // ACAO when the origin is in cfg.corsAllowedOrigins (explicit operator
    // opt-in). Host header is already re-checked inside routes.handleRequest
    // but we short-circuit OPTIONS here to avoid routing preflights into auth.
    const cfgForCors = ctx.getCfg();
    const originHeader = String(req.headers.origin || '');
    const allowedOrigin = originHeader
      ? resolveCorsAllowedOrigin(originHeader, cfgForCors)
      : null;

    if (req.method === 'OPTIONS' && url.pathname.startsWith('/api/')) {
      // If an Origin was sent, it MUST be on the allowlist — otherwise 403.
      // If no Origin was sent, it's a same-origin preflight quirk; 204 with no
      // ACAO is safe.
      if (originHeader && !allowedOrigin) {
        res.writeHead(403, { ...SECURITY_HEADERS, 'content-type': 'application/json' });
        res.end(JSON.stringify({ error: 'cors_origin_not_allowed' }));
        return;
      }
      const preflightHeaders = { ...SECURITY_HEADERS };
      if (allowedOrigin) {
        preflightHeaders['Access-Control-Allow-Origin'] = allowedOrigin;
        preflightHeaders['Vary'] = 'Origin';
        preflightHeaders['Access-Control-Allow-Methods'] = 'GET, POST, PUT, DELETE, OPTIONS';
        preflightHeaders['Access-Control-Allow-Headers'] = 'Content-Type, Authorization, X-Session-Id';
        preflightHeaders['Access-Control-Max-Age'] = '600';
      }
      res.writeHead(204, preflightHeaders);
      res.end();
      return;
    }

    // For non-OPTIONS requests, set ACAO only when the origin is explicitly
    // allowed. Never echo unlisted origins — that would re-open the flaw.
    if (allowedOrigin && url.pathname.startsWith('/api/')) {
      res.setHeader('Access-Control-Allow-Origin', allowedOrigin);
      res.setHeader('Vary', 'Origin');
    }

    // EOSdash reverse-proxy (Phase 21 — 2026-05-23): expose the EOS
    // configuration UI (bound to 127.0.0.1:8504) through DVhub so the
    // operator can configure EOS auto-optimization without an SSH tunnel.
    //
    // A-1 (Go-Live-Review 2026-06-10): this proxy is dispatched BEFORE
    // routes.handleRequest, so it previously bypassed checkAuth/checkRateLimit
    // entirely — `/eosdash/*` (which fronts the EOS optimizer = battery-control
    // config) was reachable with NO auth from anywhere that could reach the port.
    // The earlier "checkAuth semantics are inherited" comment was simply false:
    // /eosdash does not match the /api/ prefix that handleRequest gates on. Run
    // the canonical gate explicitly here — it honours the SAME security.lanTrust
    // model as every /api/ route (LAN-bypass under 'open', Bearer under
    // 'restricted'/'strict' because eosdash is in the 'control' endpoint group).
    // Seit 2026-10-25 prüft das Tor auch Host-Allowlist und Herkunft
    // schreibender Aufrufe (fremde Webseiten, DNS-Rebinding) wie bei /api/*.
    if (isEosdashRequest(url.pathname)) {
      if (!routes.enforceRequestGate(req, res)) return;
      // Fern-Support-Protokoll auch für EOS-Einstellungen über den Tunnel.
      routes.trackSupportTunnelWrite(req, res, url);
      eosdashProxy(req, res);
      return;
    }

    // All routes handled by routes-api.js
    const handled = await routes.handleRequest(req, res, url);
    if (handled !== false) return;

    // Static file fallback
    return routes.serveStatic(req, res);
  } catch (e) {
    console.error('HTTP handler error:', e);
    pushLog('route_dispatch_error', {
      path: req.url,
      method: req.method,
      error: e?.message ?? String(e),
      statusCode: Number.isInteger(e?.statusCode) ? e.statusCode : 500
    });
    if (!res.headersSent) {
      res.writeHead(Number.isInteger(e?.statusCode) ? e.statusCode : 500,
        { ...SECURITY_HEADERS, 'content-type': 'application/json; charset=utf-8' });
      res.end(JSON.stringify({ error: e?.statusCode ? e.message : 'internal server error' }));
    }
  }
});

const telemetryReady = (async () => {
  telemetryStore = await createTelemetryStoreIfEnabled();
  telemetryStoreSettled = true;
  // Steuerbefehle fürs Protokoll gebündelt schreiben (alle paar Sekunden einer, sonst je ein Commit).
  if (IS_RUNTIME_PROCESS && typeof telemetryStore?.writeControlEvents === 'function') {
    const writeOne = telemetryStore.writeControlEvent;
    controlEventBuffer = createControlEventBuffer({
      batchMs: telemetryBatchMs(),
      writeEvents: (events) => telemetrySafeWrite(() => telemetryStore.writeControlEvents(events))
    });
    telemetryStore.writeControlEvent = (event) => (controlEventBuffer.add(event) ? TELEMETRY_QUEUED : writeOne(event));
  }
  ctx.telemetryStore = telemetryStore;
  telemetryInitDone = true;
  // Sperrwechsel des Netzstrom-Zählers aus der Zeit vor der Datenbank nachtragen.
  for (const event of pendingGridShareEvents.splice(0)) {
    telemetrySafeWrite(() => telemetryStore?.writeControlEvent(event));
  }
  // Peak Shaving: die Spitzen nicht erst nach dem nächsten 5-min-Takt zeigen.
  if (IS_RUNTIME_PROCESS) ctx.peakShaving?.refreshPeaks?.().catch(() => {});
  // dbPool already set inside createTelemetryStoreIfEnabled() — ctx.db getter reads it

  // Sweep package 6: service-start health summary. A concise, grouped report of
  // the critical subsystems the server depends on, following the
  // checkSystemRequirements {message}-array idiom. Observability only — it does
  // NOT change startup control flow and does NOT exit on a degraded subsystem
  // (the FATAL apiToken guard above is the only intentional exit).
  try {
    const healthLines = [];
    healthLines.push(loadedConfig.needsSetup
      ? `config: NEEDS SETUP (${loadedConfig.parseError || 'no config / invalid'})`
      : `config: loaded from ${loadedConfig.path}`);
    if (Array.isArray(loadedConfig.warnings) && loadedConfig.warnings.length > 0) {
      healthLines.push(`config: ${loadedConfig.warnings.length} warning(s) — see [config] lines above`);
    }
    healthLines.push(telemetryStore
      ? 'store: PostgreSQL telemetry store ready'
      : 'store: telemetry store DISABLED (no DB) — history features unavailable');
    healthLines.push((cfg.apiToken && cfg.apiToken !== '')
      ? 'apiToken: configured'
      : 'apiToken: NOT configured — authenticated endpoints return 503 until set');
    console.log('Health: service-start subsystem summary —');
    for (const line of healthLines) {
      const degraded = /NEEDS SETUP|DISABLED|NOT configured|warning/.test(line);
      (degraded ? console.warn : console.log)(`  ${line}`);
    }
  } catch (e) {
    // A health-summary failure must never affect startup.
    console.warn(`[health] could not build startup health summary: ${e.message}`);
  }
  // Phase 09.2 D-01: per-system health tracker. Pool comes from dbPool (shared
  // pg.Pool used by telemetryStore); recordSample hooks fire from polling.js,
  // epex-fetch.js, and services/mqtt/publisher.js. Tracker is created here so
  // that ctx.healthTracker is available before forecast.start() / scheduler
  // ticks reference ctx via getCfg-aware closures. Hook callers use optional
  // chaining (`ctx.healthTracker?.recordSample(...)`) to defend against the
  // window between poller.start() (line ~1244) and this assignment.
  const healthTracker = createIntegrationsHealthTracker({
    pool: dbPool,
    getCfg: ctx.getCfg,
    pushLog: ctx.pushLog
  });
  ctx.healthTracker = healthTracker;
  // D-02: rehydrate from integration_health_snapshots. Failures are logged
  // internally (no throw) — empty state is a safe fallback.
  await healthTracker.loadSnapshot();
  ctx.publishRuntimeSnapshot = publishRuntimeSnapshot;
  ctx.onEvalComplete = () => publishRuntimeSnapshot();
  ctx.onPollComplete = ({ ts, resolutionSeconds, meter, victron }) => {
    // Inc 2 (Last-Separation): derive the cleaned load value here, where pushLog
    // exists, so the "subtract or not" decision and its evidence stay together.
    // Never let this throw into the poll path -- on any failure we simply write no
    // ex_managed sample for this cycle, which degrades to "series = raw series".
    let managed;
    try {
      const sepCfg = cfg.loadSeparation || {};
      managed = computeManagedLoad({
        loadW: victron?.selfConsumptionW,
        tesla: teslamateService.getState(),
        teslaUpdatedAt: teslamateService.getFieldUpdatedAt(),
        devices: deviceService.getDevices(),
        nowMs: Date.now(),
        monoNow, // A26: Frische der TeslaMate-Felder monoton (Empfangsmarke)
        freshnessSeconds: sepCfg.freshnessSeconds ?? DEFAULT_FRESHNESS_SECONDS,
        homeGeofence: sepCfg.homeGeofence ?? DEFAULT_HOME_GEOFENCE
      });
      // Only the implausible case is logged. Logging every "not charging" cycle
      // would drown the log at poll frequency and teach everyone to ignore it.
      if (managed.reason === 'implausible_negative') {
        pushLog('load_separation_implausible', {
          loadW: victron?.selfConsumptionW,
          managedW: managed.managedW,
          evW: managed.evW,
          deviceW: managed.deviceW,
          deviceIds: managed.deviceIds
        });
      }
    } catch (err) {
      managed = null;
      pushLog('load_separation_error', { error: err.message });
    }
    // Netzstrom im Akku: gezählt wird schon im Poll-Pfad (ctx.gridSharePollTick,
    // services/optimizer/grid-share-poll.js) — ab der ersten Abfrage, nicht erst
    // ab hier (Gesamtprüfung Release 1.0.9, Befund 7). `victron` trägt die
    // Live-Werte (batteryGridShare*) schon.
    liveTelemetryBuffer?.capture({ ts, resolutionSeconds, meter, victron, managed });
    liveTelemetryBuffer?.flush();
    publishRuntimeSnapshot();
    // Phase 04: Fire-and-forget notification evaluation on each poll cycle
    notificationService.evaluate(state, Date.now()).catch(err =>
      pushLog('notification_eval_error', { error: err.message })
    );
  };
  energyChartsMarketValueService = createEnergyChartsMarketValueService({
    marketValueStore: telemetryStore,
    // Marktwerte zentral von dvhub.online, wenn die Box dort auch ihre
    // Börsenpreise holt (Standard); bei öffentlicher Quelle nur direkt.
    getCentralBaseUrl: () => ((cfg.epex?.priceSource || 'dvhub') === 'dvhub'
      ? (cfg.epex?.priceApiUrl || 'https://dvhub.online') : null)
  });
  liveTelemetryBuffer = IS_RUNTIME_PROCESS && telemetryStore ? createTelemetryWriteBuffer({
    flushIntervalMs: LIVE_TELEMETRY_FLUSH_MS,
    // 5-s-Werte im RAM sammeln, alle 5 Minuten schreiben (SD-Karte, eMMC);
    // telemetry.writeBatchSec = 0 schreibt wie früher sofort.
    batchMs: telemetryBatchMs(),
    buildSamples: (snapshot) => buildLiveTelemetrySamples(snapshot),
    // Eigene 5-s-Werte als Minutenwerte und 15-min-Pakete (services/live-minutes.js); telemetry.liveMinutes = false
    // schreibt sie wie früher einzeln. Nur mit dem PostgreSQL-Store (der SQLite-Store kennt den Weg nicht).
    liveMinutes: cfg.telemetry?.liveMinutes !== false && typeof telemetryStore.writeLiveBatch === 'function',
    writeSamples: (rows, opts) => writeTelemetryBatch(rows, opts)
  }) : null;
  // MQTT-Kacheln und TeslaMate in dasselbe Paket (family-tiles.js, teslamate.js).
  if (liveTelemetryBuffer) ctx.enqueueTelemetry = (rows) => liveTelemetryBuffer.enqueue(rows);
  historyImportManager = telemetryStore ? createHistoryImportManager({
    store: telemetryStore,
    // Getter statt Schnappschuss: gespeicherte Zugangsdaten/Portal-ID wirken
    // ohne Neustart, entfernte werden nicht weiter benutzt.
    getTelemetryConfig: () => cfg.telemetry || {},
    getEpexConfig: () => cfg.epex || {},
    // Echte Pausen (vorher No-op, Gegenprüfung 6f05ca48): bis zu 3 Versuche mit
    // 1 s/2 s Abstand bei 429/5xx/Netzfehler (VRM-Auflösung und /stats) und
    // Schonpause zwischen Nachimport-Fenstern. Längere WAN-Ausfälle beim Start
    // überbrückt das nicht — dafür plant der Auto-Nachimport bei solchen
    // Fehlern selbst neu (5/15/60 min) und loggt history_auto_backfill_error.
    waitImpl: sleepMs,
    log: pushLog
  }) : null;
  ctx.historyImportManager = historyImportManager;
  if (IS_RUNTIME_PROCESS && historyImportManager) historyImportManager.startAutomaticBackfill();
  historyRuntime = telemetryStore ? createHistoryRuntime({
    store: telemetryStore,
    getPricingConfig: () => cfg.userEnergyPricing || {},
    getOptimizerConfig: () => cfg.optimizer || {},
    getApplicableValueSummary: ({ year, pvPlants }) => applicableValueService.getApplicableValueSummary({ year, pvPlants }),
    // T-CURTAIL Increment 3: feed the calibrated curtailment estimator into the
    // "Abgeregelte Energie" KPI (read lazily so it's wired by request time).
    getCurtailmentService: () => ctx.curtailmentService,
    // T-LICENSE-KWP-GATING Increment 3: Lizenz-kWp-Cap für die PV-KPI-Summen
    // (Pro-Tier-Enforcement). Lazy gelesen; null (Community/Legacy) = kein Cap.
    getCapKwp: () => ctx.licenseService?.getCapKwp?.() ?? null,
    // Akku der zweiten GX-Anlage: Kapazität für die Ladestand-Korrektur des
    // Gesamtverlusts (auch für Zeiträume, in denen sie lief).
    getSecondBatteryCapacityKwh: () => (Number(cfg.multiGx?.batteryCapacityWh) > 0 ? Number(cfg.multiGx.batteryCapacityWh) / 1000 : null),
    getForecastConfig: () => cfg.forecast || {},
    // T12: Speicherweg mit Wandlung (Systemwirkungsgrad) aus dem Tagesjob unten.
    // Ohne PostgreSQL (ctx.db) bleibt der Wert weg.
    getStorageEfficiency: async ({ from, toExclusive, capacityKwhForDay }) => {
      const capability = storageEfficiencyCapability(cfg);
      if (!capability.measurable) return { capability, totals: null };
      const totals = ctx.db ? await loadStorageEfficiency(ctx.db, { from, toExclusive, capacityKwhForDay }) : null;
      return { capability, totals };
    }
  }) : null;
  historyApi = createHistoryApiHandlers({
    historyRuntime,
    historyImportManager,
    telemetryEnabled: !!telemetryStore,
    defaultBzn: cfg.epex?.bzn || 'DE-LU',
    appVersion: APP_VERSION,
    getSolarMarketValueSummary: ({ year }) => energyChartsMarketValueService.getSolarMarketValueSummary({ year })
  });
  ctx.historyApi = historyApi;
  // Phase 09.3-01: history-viz aggregator (per-card endpoints under
  // /api/history/viz/*). Read-only PG aggregation with 5min in-process cache.
  // Factory is synchronous (no schema bootstrap per D-10) — reads ctx.db /
  // ctx.telemetryStore lazily on first request, by which time both are wired.
  ctx.historyVizApi = createHistoryVizAggregator(ctx);
  // Scheduled DB backup to a network target (Settings → Geplantes DB-Backup).
  // Created in every process so the routes can reach it, but the timer runs
  // ONLY in the web/monolith process (where the run-now/status routes live) so
  // a future web+runtime-worker split can't double-run the backup.
  ctx.dbBackupScheduler = createDbBackupScheduler({
    getCfg: ctx.getCfg, pushLog: ctx.pushLog,
    // Platzprüfung und Profilgrenze (Speicher-Konzept Schritt 6): Stand der Platz-Wache,
    // im getrennten Betrieb aus dem Runtime-Schnappschuss.
    // Noch nicht gemessen (erste 5 min nach dem Start): jetzt messen (Codex 2739f099).
    getStorage: async () => (ctx.storageGuard
      ? (ctx.storageGuard.status?.() || await ctx.storageGuard.check())
      : (state.storageRuntime?.status || null)),
  });
  if (IS_WEB_PROCESS) ctx.dbBackupScheduler.start();
  await refreshTelemetryStatus();
  if (IS_RUNTIME_PROCESS) {
    // Anzulegende Werte: beim Start nur, wenn fällig (kein Stand, älter als eine
    // Woche, Quelle umgestellt …), dann alle 15 min prüfen. Fehler loggt der
    // Dienst selbst (warn mit gültigem Stand, error ohne Stand bei PV-Anlage).
    void applicableValueService.tick();
    safeInterval('applicable-values.refresh', () => applicableValueService.tick(), APPLICABLE_VALUE_TICK_MS);
    pvgisExpectedProductionService.refresh()
      .then((r) => { if (r && r.ok === false && r.error) pushLog('pvgis_expected_refresh_skip', r); })
      .catch((error) => { pushLog('pvgis_expected_refresh_error', { error: error.message }); });
    startAutomaticMarketValueBackfill();
    // T-LICENSE-KWP-GATING Increment 5: Under-Report-Erkennung. Täglich den
    // robusten GEMESSENEN PV-Peak (echte, ungekappte pv_total_w aus der DB)
    // auswerten und an die Lizenz koppeln: Flag → Kulanzfrist → nach Ablauf
    // Pro-Gate zu. VOLLSTÄNDIGER No-op ohne aktives Pro-max_kwp (Community/
    // Legacy → updatePlantExceedsLicense verdiktet immer false) → auf jeder
    // Bestandsbox wirkungslos. Erst ~10 min nach Boot (DB warm), dann alle 24h.
    const runUnderReportDetection = async () => {
      try {
        if (!telemetryStore || typeof telemetryStore.getRecentPvPeakW !== 'function') return;
        if (!licenseService || typeof licenseService.updatePlantExceedsLicense !== 'function') return;
        const { peakW, dayCount } = await telemetryStore.getRecentPvPeakW({ days: 14 });
        if (peakW == null) return; // zu wenig Signal → nie flaggen (fail-open)
        const r = licenseService.updatePlantExceedsLicense(peakW);
        pushLog('license_under_report_check', {
          peak_w: Math.round(peakW), day_count: dayCount,
          exceeds: r.plantExceedsLicense, gate: r.gateActive
        });
      } catch (error) {
        pushLog('license_under_report_error', { error: error.message });
      }
    };
    setTimeout(runUnderReportDetection, 10 * 60 * 1000).unref();
    setInterval(runUnderReportDetection, 24 * 60 * 60 * 1000).unref();
    // Wechselrichter-Wirkungsgrad als Tagesaggregat (Christin 2026-09-27):
    // stündlich den laufenden Tag, einmal täglich den abgeschlossenen Vortag,
    // dazu je Lauf bis zu 31 fehlende ältere Tage nachholen. Die History-Karte
    // liest nur diese Tageszeilen. Erst ~3 min nach Boot (DB warm).
    const inverterEfficiencyDaily = createInverterEfficiencyDaily({
      getDb: () => ctx.db, getCfg: ctx.getCfg, pushLog,
    });
    // T12: Speicherweg mit Wandlung (Systemwirkungsgrad) im selben Takt, nur
    // lesend auf den Rohwerten; läuft nur, wo er messbar ist (storage.js).
    const storageEfficiencyDaily = createStorageEfficiencyDaily({
      getDb: () => ctx.db, getCfg: ctx.getCfg, pushLog,
    });
    const runInverterEfficiencyDaily = () => {
      inverterEfficiencyDaily.runOnce()
        .then(() => storageEfficiencyDaily.runOnce())
        // Danach die Kurve (180 Tage bis zum letzten 30-Tage-Periodenende) — ändert sich nur
        // alle 30 Tage (curveHash), dann EOS neu. Kosten: 1 Abfrage ~2 ms.
        .then(() => ctx.inverterCurve.refresh())
        .catch((error) => {
          pushLog('inverter_efficiency_daily_error', { error: error.message });
        });
    };
    setTimeout(runInverterEfficiencyDaily, 3 * 60 * 1000).unref();
    // T14 (Christin 24.11.2026): Abdeckung der eigenen 15-min-Werte für den
    // Altbestand aus den Rohwerten nachrechnen (services/history-backfill/coverage.js).
    // Je Lauf höchstens ein Tag (ein UPDATE, auf der A7S ~12 s), alle 5 min, ab 6 min
    // nach dem Start; wiederaufnehmbar über die Datenbank, danach nur noch ein
    // Kontroll-Scan je Tag.
    const coverageBackfill = createCoverageBackfill({
      getDb: () => ctx.db, pushLog,
      onDayUpdated: (fromIso) => telemetryStore?.noteHistoryRangeChanged?.(fromIso),
    });
    const runCoverageBackfill = () => {
      coverageBackfill.runOnce().catch((error) => pushLog('history_coverage_backfill_error', { error: error.message }));
    };
    setTimeout(() => {
      runCoverageBackfill();
      setInterval(runCoverageBackfill, 5 * 60 * 1000).unref();
    }, 6 * 60 * 1000).unref();
    // AC-PV (pv_ac_w) der eigenen Viertelstunden vor dem 24.11.2026 aus den Rohwerten
    // nachtragen (services/history-backfill/pv-ac.js), gleicher Takt, versetzt.
    const pvAcBackfill = createPvAcBackfill({
      getDb: () => ctx.db, pushLog,
      upstreamDone: () => coverageBackfill.isDone(),
      onDayUpdated: (fromIso) => telemetryStore?.noteHistoryRangeChanged?.(fromIso),
    });
    const runPvAcBackfill = () => {
      pvAcBackfill.runOnce().catch((error) => pushLog('history_pv_ac_backfill_error', { error: error.message }));
    };
    setTimeout(() => {
      runPvAcBackfill();
      setInterval(runPvAcBackfill, 5 * 60 * 1000).unref();
    }, 8 * 60 * 1000).unref();
    // Gestufte Log-Aufbewahrung (services/log-retention.js): 60 Tage voll,
    // dann verdichtet bis 2 Jahre. Nachts um ~03:40 und einmal 15 min nach dem
    // Start; je Lauf höchstens 5 min Arbeit.
    const logRetention = createLogRetention({
      getDb: () => ctx.db, getCfg: ctx.getCfg, pushLog,
      // S5 c: bei „wenig“/„kritisch“ gilt „Vollständig“ vorübergehend als Standard.
      getStorageLevel: () => ctx.storageGuard?.status?.()?.level || null,
      // Fehler, die das Installateur-Portal quittiert hat, dürfen lokal früher weg.
      getErrorAckId: () => ctx.installerPortalClient?.errorAckId?.() ?? null,
    });
    const runLogRetention = () => { logRetention.runOnce().catch((e) => pushLog('log_retention_error', { error: e.message })); };
    setTimeout(runLogRetention, 15 * 60 * 1000).unref();
    const scheduleNightly = () => {
      const tz = ctx.getCfg()?.timeZone || 'Europe/Berlin';
      const hm = new Intl.DateTimeFormat('en-GB', { timeZone: tz, hour: '2-digit', minute: '2-digit', hour12: false }).format(new Date());
      if (hm === '03:40') runLogRetention();
    };
    setInterval(scheduleNightly, 60 * 1000).unref();
    // Datenstufen 1 min / 15 min für ALLE Reihen (Christin 23.11.2026, S3 a+c;
    // services/telemetry-tiers.js): alle 5 min verdichten bis „jetzt − 30 min“,
    // je Lauf höchstens 60 s — die Rückfüllung alter Rohwerte verteilt sich so
    // über viele Läufe. ctx.telemetryTiers.aggregatedUntil() sagt der
    // Aufbewahrung, bis wohin Rohwerte gelöscht werden dürfen.
    ctx.telemetryTiers = createTelemetryTiers({
      getDb: () => ctx.db, pushLog,
      // Bei „kritisch“ ruht die Rückfüllung (sie schriebe den letzten Platz voll);
      // den nächsten zu löschenden Zeitraum verdichtet die Platz-Wache selbst.
      isPaused: () => ctx.storageGuard?.status?.()?.level === 'kritisch' || !!ctx.storageGuard?.isCritical?.(),
    });
    ctx.telemetryTiers.start();
    // Platz-Wache (kleine eMMC/SD): früher komprimieren, im Notfall älteste
    // Rohwerte entfernen — 15-min-Werte und die letzten 30 Tage bleiben.
    // Dazu der rote Hinweis „Datenbank ohne Kompression“ (23.11.2026).
    ctx.storageGuard = createStorageGuard({
      getDb: () => ctx.db,
      getDataDir: () => DATA_DIR || '/var/lib/dvhub',
      pushLog,
      setWarning: setSystemWarning,
      getTuning: () => state.timescaleTuning || null,
      isContainer: () => process.env.DVHUB_RUNTIME === 'container',
      // Speicherprofil (Schritt 3): beim Wechsel Blöcke/Kompression und WAL umstellen.
      initialProfile: storageStartupProfile(DATA_DIR || '/var/lib/dvhub').name,
      onProfileChange: async (profile) => {
        const pool = ctx.db;
        if (pool && typeof pool.query === 'function') {
          try {
            const r = await tuneTimescale((q, p) => pool.query(q, p), profile);
            state.timescaleTuning = { ...r, at: new Date().toISOString() };
            pushLog('timescale_tuning', r);
          } catch (e) {
            state.timescaleTuning = { error: e.message, at: new Date().toISOString() };
            pushLog('timescale_tuning_error', { error: e.message }, 'warn');
          }
        }
        await tuneDatabase(cfg.telemetry?.database || {}, profile).catch((e) => pushLog('db_tuning_error', { error: e.message }, 'warn'));
      },
      // Notfall-Pfad: ältesten Zeitraum erst verdichten, dann löschen (E2E kleine Platte S4).
      aggregateRange: (fromMs, toMs) => ctx.telemetryTiers.aggregateRange(fromMs, toMs),
      // Profil-Aufbewahrung erst, wenn die Nachrechnungen aus Rohwerten durch sind (T14-Abdeckung, AC-PV,
      // Speicherweg) — sonst wären ihre Eingaben weg, bevor sie liefen (Codex Integration 24.11.).
      rawConsumersReady: () => coverageBackfill.isDone() && pvAcBackfill.isDone() && storageEfficiencyDaily.isBackfillDone(),
      // S11 a: Push ab „wenig“ (Portal über storage_space_error im Audit-Log).
      notify: (msg) => ctx.notifyDirect(msg),
      // „wenig“/„kritisch“: Log-Aufbewahrung sofort laufen lassen (S5 c, „Vollständig“ ruht dann).
      onStageChange: (level) => { if (level === 'wenig' || level === 'kritisch') runLogRetention(); },
      // Nativ: Platte der PostgreSQL-Daten (sudo -u postgres psql, install.sh-Regel), stündlich neu gefragt.
      getPgDataDir: (() => {
        let cached = { at: 0, dir: null };
        return async () => {
          if (Date.now() - cached.at < 3600_000) return cached.dir;
          const db = cfg.telemetry?.database || {};
          // Nur eine lokale Datenbank liegt auf einer Platte dieser Box.
          const local = !db.host || ['localhost', '127.0.0.1', '::1'].includes(String(db.host)) || String(db.host).startsWith('/');
          const dir = local ? await readPgDataDirectory({ database: db }) : null;
          cached = { at: Date.now(), dir };
          return dir;
        };
      })(),
    });
    ctx.storageGuard.start();
    setInterval(runInverterEfficiencyDaily, 60 * 60 * 1000).unref();
  }
})().catch(e => pushLog('telemetry_init_error', { error: e.message }));

if (IS_WEB_PROCESS && RUNTIME_WORKER_ENABLED) {
  runtimeWorker = startDedicatedRuntimeWorker();
}

// WebSocket der Handy-App im Heimnetz. Kein Token nötig: Wer hier etwas
// bekommt, entscheidet allein die Kryptografie (Ticket + Signatur bzw.
// Kopplungs-Token aus dem QR-Code, siehe services/mobile-link/relay-core.js).
// Pings beantwortet der Wächter des Heimnetz-Relays selbst (autoPong aus).
const mobileLinkWss = new MobileLinkWss({ noServer: true, maxPayload: 512 * 1024, ...MOBILE_LINK_WS_OPTIONS });
function onMobileLinkUpgrade(req, socket, head) {
  let pathname = '';
  try { pathname = new URL(req.url, 'http://upgrade.invalid').pathname; } catch { /* kaputte URL */ }
  if (pathname !== MOBILE_LINK_WS_PATH || !ctx.mobileLink?.isEnabled?.()) {
    socket.destroy();
    return;
  }
  mobileLinkWss.handleUpgrade(req, socket, head, (ws) => {
    ctx.mobileLink.attachLan(ws, { remote: req.socket.remoteAddress || null });
  });
}
web.on('upgrade', onMobileLinkUpgrade);

if (IS_WEB_PROCESS) {
  web.listen(cfg.httpPort, () => {
    console.log(`Web server listening on :${cfg.httpPort}`);
    // Docker: tatsächliche Adresse für den EOS-Wächter (services/container-shared.js).
    if (process.env.DVHUB_SHARED_DIR) writeSharedDvhubUrl(process.env.DVHUB_SHARED_DIR, cfg.httpPort);
  });

  // Strix T-0001: eigener Listener für das Web-Ziel des Support-Tunnels, nur
  // auf 127.0.0.1. Anfragen von dort sind „über den Support-Tunnel“: sie gelten
  // wie ein Gerät im Heimnetz statt als die Box selbst, dürfen den Tunnel nicht
  // verlängern und stehen so im Audit-Log (routes-api.js isSupportTunnelRequest).
  const supportPort = supportWebPort();
  if (supportPort !== Number(cfg.httpPort)) {
    startSupportWebListener({
      handler: web.listeners('request')[0],
      port: supportPort,
      onError: (err) => {
        console.error(`Support-Listener 127.0.0.1:${supportPort}: ${err.message}`);
        pushLog('support_web_listener_error', { port: supportPort, error: err.message });
      },
      onListening: () => console.log(`Support-Tunnel web listener on 127.0.0.1:${supportPort}`),
    });
  } else {
    pushLog('support_web_listener_error', { port: supportPort, error: 'gleicher Port wie httpPort — Support-Listener aus' });
  }

  // HTTPS with self-signed cert (optional)
  const httpsPort = cfg.httpsPort || null;
  const configDir = path.dirname(CONFIG_PATH);
  const tlsCert = cfg.tlsCertPath || path.join(configDir, 'tls', 'cert.pem');
  const tlsKey = cfg.tlsKeyPath || path.join(configDir, 'tls', 'key.pem');
  if (httpsPort) {
    try {
      const certData = fs.readFileSync(tlsCert);
      const keyData = fs.readFileSync(tlsKey);
      // Plan 08-05 Task 1: TLS floor at 1.2 + AEAD-only cipher allowlist +
      // server-honoured cipher order. Blocks SSLv3/TLSv1.0/TLSv1.1 downgrades
      // and weak-cipher negotiation (3DES/RC4/CBC-SHA1).
      const webTls = https.createServer({
        cert: certData,
        key: keyData,
        minVersion: TLS_MIN_VERSION,
        ciphers: TLS_ALLOWED_CIPHERS,
        honorCipherOrder: true
      }, web.listeners('request')[0]);
      webTls.on('upgrade', onMobileLinkUpgrade);
      webTls.listen(httpsPort, () => {
        console.log(`HTTPS server listening on :${httpsPort}`);
      });
      webTls.on('error', (err) => {
        console.error(`HTTPS server error: ${err.message}`);
      });
    } catch (e) {
      console.warn(`HTTPS disabled: ${e.message}`);
    }
  }
}

if (IS_RUNTIME_PROCESS) {
  loadEnergy(state, ENERGY_PATH, cfg.epex.timezone);
  // T-0099: der Not-Halt ist schon geladen (vor dem ersten Dienststart, siehe
  // loadControlState() bei createFeedInCap) — vor dem ersten Takt des Zeitplans.
  // Phase 17 Plan 03 — sync boot-load of license_state.json. Runs BEFORE any
  // service.start() / HTTP listener so the very first request sees the
  // persisted license status (no race window where requirePro returns 403 on
  // a paid customer just because the file hadn't been read yet).
  licenseService.loadStateFromDisk();
  // Pro-Gating (Task #10): the DV-Schnittstelle (Modbus SERVER, modbusListenPort) is a
  // Pro feature. Without an active licence it stays fully closed — the listener
  // never binds, so a Direktvermarkter cannot connect or toggle forcedOff. The
  // Victron Modbus CLIENT (transport-modbus.js) and every other integration are
  // UNAFFECTED. The server code is always installed, so a later licence
  // activation opens it live via the transition hook below (no restart).
  if (licenseService.isProActive()) {
    modbus.start();
  } else {
    pushLog('dv_interface_gated', { reason: 'license_inactive' });
  }
  // Open/close the DV-Schnittstelle live on a licence change (revoke closes it,
  // activation re-opens it) without requiring a process restart.
  licenseService.onProActiveChange((active) => {
    if (active) {
      modbus.start();
      pushLog('dv_interface_opened', { reason: 'license_active' });
    } else {
      modbus.close();
      pushLog('dv_interface_closed', { reason: 'license_inactive' });
    }
  });
  // Phase 04: Start integration services (runtime-only — MQTT connections, device polling, notifications)
  mqttHub.start().then(() => {
    mqttPublisher.start().catch(err => console.error('MQTT Publisher start error:', err.message));
    mqttTopicObserver.start();   // sync — registers the '#' subscription (Phase 09.4 D-05)
    // Bidirektionale Steuerung (2026-09-26): abonniert <prefix>/cmd/# und routet
    // eingehende Befehle durch dieselben Gates wie die API. Aktiv nur bei
    // aktiver HA-Discovery und außerhalb des Lese-Modus (Prüfung im Subscriber).
    mqttCommandSubscriber.start();
    // teslamateService.start() seeds its in-memory cache from timeseries_samples
    // (teslamate.js seedCacheFromStore) so a restart restores the last-known
    // Tesla state while the car is offline/asleep and publishes nothing. That
    // seed needs ctx.telemetryStore — assigned by the telemetryReady IIFE — so
    // wait for it here. Without this the MQTT broker (LAN) connects faster than
    // Postgres init, the seed silently no-ops, and the EV tile stays blank
    // until the car next publishes a changed value.
    telemetryReady.then(() => {
      teslamateService.start().catch(err => console.error('TeslaMate start error:', err.message));
    });
    familyMqttTiles.start().catch(err => console.error('Family MQTT tiles start error:', err.message));
    try { ctx.vehicleMqtt.start(); } catch (err) { console.error('Vehicle MQTT start error:', err.message); }
    // Republish/clear hooks so the Integrations HA card can (re)sync discovery
    // WITHOUT a restart. Defined here where mqttHub is in scope; consumed by
    // /api/integrations/homeassistant.
    // Schaltbare Geräte (Shelly) werden dynamisch als HA-Switches ergänzt —
    // Liste lazy zur Publish-Zeit lesen, damit neu gelernte Geräte mitkommen.
    const listSwitchableDevices = () => {
      try { return ctx.deviceService?.getDevices?.() || []; }
      catch { return []; }
    };
    // Planbare mqtt_expose-Geräte als read-only HA-Entitäten (Soll-Zustand).
    const listScheduledDevices = () => {
      try { return loadSchedulableDevices(ctx.getCfg()).devices; }
      catch { return []; }
    };
    ctx.republishHaDiscovery = () => publishHaDiscoveryTopics(mqttHub, ctx.getCfg, APP_VERSION.versionLabel, listSwitchableDevices(), listScheduledDevices());
    ctx.clearHaDiscovery = (prefixOverride) => clearHaDiscoveryTopics(mqttHub, ctx.getCfg, prefixOverride, listSwitchableDevices(), listScheduledDevices());
    // Boot publish — DELAYED. Publishing the retained discovery configs in the
    // raw connect .then() raced an un-settled client (and the LAN broker's
    // frequent reconnects), so the retained configs never landed and the HA card
    // looked "dead" despite enabled=true (2026-06-13). A short delay lets the
    // session stabilise; the configs are retained so they then persist across
    // restarts. The card's "Resync" is the manual fallback.
    setTimeout(() => {
      try {
        const n = publishHaDiscoveryTopics(mqttHub, ctx.getCfg, APP_VERSION.versionLabel, listSwitchableDevices(), listScheduledDevices());
        if (n) console.log(`HA Discovery: published ${n} entity configs`);
      } catch (err) {
        console.error('HA Discovery error:', err.message);
      }
    }, 6000);
  }).catch(err => console.error('MQTT Hub start error:', err.message));
  deviceService.start().catch(err => console.error('Device service start error:', err.message));
  notificationService.start().catch(err => console.error('Notification service start error:', err.message));
  // NACH notificationService.start(): ein Widerspruchs-Alarm soll die konfigurierten
  // Kanäle sofort erreichen können.
  mqttCrossCheck.start().catch(err => pushLog('mqtt_crosscheck_start_error', { error: err?.message ?? String(err) }, 'warn'));
  // Phase 17 Plan 03 — license-poller. Schedules a 30s-after-boot first
  // validate + a recurring 24h setInterval (services/license/index.js#start).
  // Chained AFTER notificationService.start() so an on-revoke notification
  // (active -> !active transition) can reach configured providers without a
  // bootstrap-order race.
  licenseService.start().catch(err => console.error('License service start error:', err.message));
  if (cfg.vpn?.enabled && cfg.vpn?.autoConnect) {
    vpnManager.start().catch(err => {
      pushLog('vpn_start_error', { error: err.message }, 'error');
    });
  }
  eebusService.start().catch((err) => pushLog('eebus_start_error', { error: err?.message || String(err) }, 'error'));
  paragraph14aService.start();
  clockCheck.start();
  expireLeaseIntervalId = setInterval(() => {
    try { expireLeaseIfNeeded(); }
    catch (err) { pushLog('expire_lease_interval_error', { error: err?.message ?? String(err) }); }
    // M14b-Feldtest: 1-s-Protokoll aus dem Regeltakt mitschreiben und den Test
    // bei Lease-Ablauf beenden (selbst-ablaufend, auch ohne weitere Aktion).
    try { curtailmentTest.sample(); }
    catch (err) { pushLog('curtailment_test_sample_error', { error: err?.message ?? String(err) }); }
  }, 1000);
  liveTelemetryFlushIntervalId = setInterval(() => {
    try { liveTelemetryBuffer?.flush(); controlEventBuffer?.flush(); }
    catch (err) { pushLog('live_telemetry_flush_error', { error: err?.message ?? String(err) }); }
  }, 1000);
  runtimeSnapshotIntervalId = setInterval(() => {
    try { publishRuntimeSnapshot(); }
    catch (err) { pushLog('runtime_snapshot_publish_error', { error: err?.message ?? String(err) }); }
  }, 1000);
  // Akku-Ausbaustufen: der abgeleitete Jetzt-Wert entsteht in
  // applyVictronDefaults(), also beim Laden/Speichern der Config. Ohne diesen
  // Ticker würde eine ab heute gültige Stufe erst beim nächsten Neustart
  // greifen — ausgerechnet am Umbautag, an dem sie gebraucht wird. Stündlich
  // reicht: der Wechsel liegt auf einer Tagesgrenze.
  batteryStageIntervalId = setInterval(() => {
    try { refreshDerivedBatteryCapacity(); }
    catch (err) { pushLog('battery_stage_refresh_error', { error: err?.message ?? String(err) }); }
  }, 60 * 60 * 1000);
}

if (PROCESS_ROLE === 'runtime-worker' && typeof process.send === 'function') {
  process.send({
    type: RUNTIME_MESSAGE_TYPES.RUNTIME_READY,
    pid: process.pid
  });
  publishRuntimeSnapshot();
}

if (IS_RUNTIME_PROCESS) {
  // Transport initialisieren (bei MQTT: Verbindung aufbauen, bei Modbus: no-op)
  let transportRetryDelayMs = 5000;
  function scheduleTransportRetry() {
    const retryDelayMs = transportRetryDelayMs;
    setTimeout(() => {
      initTransport();
    }, retryDelayMs);
    transportRetryDelayMs = Math.min(60000, transportRetryDelayMs * 2);
  }
  function initTransport() {
    transport.init().then(() => {
      transportRetryDelayMs = 5000;
      console.log(`Transport initialisiert: ${transport.type}`);
    }).catch((e) => {
      console.error('Transport init fehlgeschlagen:', e.message);
      scheduleTransportRetry();
    });
  }
  initTransport();
  poller.start();
  scheduler.start();
  evccIntegration.start();
  pvStrings.start();
  eosEvccBridge.start();
  eosDeviceBridge.start();
  mypvRegulator.start();
  epex.start();
  // forecast.start() needs dbPool — wait for telemetry IIFE to finish first
  telemetryReady.then(() => {
    forecast.start().catch(err => console.error('Forecast service start error:', err.message));
    // Phase 07 Plan 07-04: REVIEWS L3 recovery-fallback scheduler (00:05 local daily).
    // The authoritative event-driven path fires from pv-forecast.js after each bumpForecastVersion.
    forecastSnapshots.start();
  });
  optimizer.start().catch(err => console.error('Optimizer service start error:', err.message));
  familyService.start().catch(err => console.error('Family service start error:', err.message));
  // Phase 21 (2026-05-23) + Phase 22.1 (2026-05-24): one-shot EOS reconcile
  // after boot. Waits 15 s so EOSdash/EOS has time to come up (systemd unit
  // dependency is loose); after that the on-save hook keeps it in sync.
  // Ordering: push forecasts FIRST so the *Import series exist when
  // config-sync points the providers at them; then start the hourly bridge
  // timer so subsequent EMS ticks always see <=1h-old DVhub data.
  setTimeout(async () => {
    // EOS boot reconcile (2026-06-28, install-robustness). Replaces the old
    // one-shot push->sync, which left fresh installs (and post-restart EOS)
    // planning on EMPTY data:
    //   * the very first import 404'd while the *Import providers were still
    //     disabled (server/eos.py:980 — now defused by force_enable on the
    //     push), AND
    //   * the load model isn't computed in the first seconds after boot, so a
    //     single push streamed "no slots" and EOS held no overnight reserve
    //     until a much later tick — the battery could drain overnight.
    // New flow:
    //   1. Start the periodic self-heal timer first (beforePush = config-sync)
    //      so it runs regardless of how the convergence loop below goes. An EOS
    //      restart resets all API-set config (providers/interval/efficiency) to
    //      EOS.config.json defaults; re-asserting it BEFORE each push heals a
    //      reverted provider (e.g. elecprice -> spot) within one interval.
    //   2. Retry config-sync -> push until the load/PV/price series actually
    //      carry rows (cold forecast can need a minute or two on weak HW).
    //      sync runs FIRST so providers are enabled before the push; the push
    //      also carries force_enable=true as belt-and-suspenders.
    //   3. Once converged, persist EOS config to disk so the providers + 15-min
    //      interval survive EOS' OWN restarts (no multi-minute dead window).
    // Push cadence follows the EOS re-plan cadence so EOS sees fresh forecasts
    // + live SoC before every run (operator request: 15-min pushes for 15-min
    // EOS runs). Dedicated override eosForecastPushIntervalSec wins; else it
    // tracks optimizer.eosEmsIntervalSec; else hourly. Clamped to [300, 7200] s.
    const _eosCfg = ctx.getCfg()?.optimizer || {};
    const _pushSec = Number(_eosCfg.eosForecastPushIntervalSec)
      || Number(_eosCfg.eosEmsIntervalSec)
      || 3600;
    const _pushIntervalMs = Math.min(7200, Math.max(300, _pushSec)) * 1000;
    try {
      eosForecastBridge.start({
        intervalMs: _pushIntervalMs,
        fireImmediately: false,
        // Neues EOS kennt unsere Werte nicht: vor dem Abgleich vergessen, was an
        // das alte ging, sonst bleiben Geräte, Sperren und Grenzen aus.
        onEosRestartDetected: ({ key }) => eosConfigSync.noteEosRestart(key),
        onEosRestart: () => optimizer.notifyEosRestart(),
        beforePush: async () => {
          try { await eosConfigSync.sync(); }
          catch (e) {
            try { pushLog('eos_config_sync_error', { phase: 'reconcile', error: e?.message || String(e) }); }
            catch { /* swallow */ }
          }
        },
      });
    }
    catch (err) {
      try { pushLog('eos_forecast_bridge_error', { phase: 'start', error: err?.message || String(err) }); }
      catch { /* swallow */ }
    }

    // Boot convergence loop. Bounded (~3 min on weak HW); the periodic timer
    // above is the long-term guarantee if the forecast is still cold after that.
    const EOS_BOOT_CORE_PROVIDERS = ['PVForecastImport', 'LoadImport', 'ElecPriceImport'];
    const EOS_BOOT_MAX_ATTEMPTS = 10;
    const EOS_BOOT_RETRY_MS = 20_000;
    let eosBootConverged = false;
    for (let attempt = 1; attempt <= EOS_BOOT_MAX_ATTEMPTS; attempt += 1) {
      try { await eosConfigSync.sync(); }
      catch (err) {
        try { pushLog('eos_config_sync_error', { phase: 'boot', attempt, error: err?.message || String(err) }); }
        catch { /* swallow */ }
      }
      let pushRes = null;
      try { pushRes = await eosForecastBridge.push(); }
      catch (err) {
        try { pushLog('eos_forecast_bridge_error', { phase: 'boot', attempt, error: err?.message || String(err) }); }
        catch { /* swallow */ }
      }
      // pushed entries look like "LoadImport(188)" / "battery1-soc-factor=0.5";
      // split on "(" to recover the provider id for the readiness check.
      const delivered = new Set((pushRes?.pushed || []).map((p) => String(p).split('(')[0]));
      eosBootConverged = EOS_BOOT_CORE_PROVIDERS.every((k) => delivered.has(k));
      try { pushLog('eos_boot_reconcile', { ok: eosBootConverged, attempt, delivered: [...delivered], errors: pushRes?.errors || {} }); }
      catch { /* swallow */ }
      if (eosBootConverged) break;
      if (attempt < EOS_BOOT_MAX_ATTEMPTS) await new Promise((r) => setTimeout(r, EOS_BOOT_RETRY_MS));
    }
    if (eosBootConverged) {
      // Snapshot the good config to disk so an EOS restart keeps the providers
      // + 15-min interval instead of reverting to defaults and planning blind.
      try { await eosConfigSync.persist(); }
      catch (err) {
        try { pushLog('eos_config_sync_error', { phase: 'persist', error: err?.message || String(err) }); }
        catch { /* swallow */ }
      }
    }
  }, 15000);
  // Rollups and retention are handled by TimescaleDB continuous aggregates and retention policies
  marketValueBackfillIntervalId = setInterval(() => {
    startAutomaticMarketValueBackfill().catch(err => {
      pushLog('market_value_backfill_error', { error: err?.message ?? String(err) });
    });
  }, MARKET_VALUE_BACKFILL_INTERVAL_MS);

  // Remote monitoring heartbeat (hot-reloadable). monitoringTimerId is module-scoped
  // (Plan 29-07A) so gracefulShutdown can clear it; startMonitoringHeartbeat self-clears on re-arm.
  // Plan 08-04 Task 2 Step 4: SSRF guard for monitoring.pushUrl. The heartbeat
  // is a legitimate outbound call (Uptime Kuma / hosted monitor), but the URL
  // comes from config and could be weaponised to pivot into internal networks
  // from the Pi. Require https:, reject loopback / RFC1918 / link-local so the
  // heartbeat can ONLY leave the LAN.
  function isAllowedHeartbeatUrl(raw) {
    try {
      const u = new URL(String(raw || ''));
      if (u.protocol !== 'https:') return false;
      return !isInternalHost(u.hostname);
    } catch { return false; }
  }
  function startMonitoringHeartbeat() {
    if (monitoringTimerId) { clearInterval(monitoringTimerId); monitoringTimerId = null; }
    // Phase 09.4 gap-closure: clear the alert-push hook up front. It is only
    // re-armed below once an allowed pushUrl is confirmed — so a removed or
    // blocked URL leaves ctx.monitoringAlertPush as a safe no-op.
    monitoringHeartbeatSend = null;
    const pushUrl = cfg.monitoring?.pushUrl || '';
    const intervalMs = (Number(cfg.monitoring?.pushIntervalSec) || 240) * 1000;
    if (!pushUrl) return;
    // Plan 08-04 Task 2 Step 4: refuse to start the heartbeat at all when the
    // configured URL is not an allowed external HTTPS target. A misconfigured
    // URL just means "no heartbeat" — never "silently pivot to internal host".
    if (!isAllowedHeartbeatUrl(pushUrl)) {
      const safe = redactUrlCreds(pushUrl);
      // Plan 09-06 (D-08): heartbeat block is the 6th D-08 heavy-hitter — routed through services/log.js wrapper.
      logWarn('Monitoring heartbeat disabled — pushUrl blocked (https+external only)', { url: safe.substring(0, 80) });
      pushLog('monitoring_heartbeat_blocked', { reason: 'host_not_allowed', url: safe }, 'warn');
      return;
    }
    // Plan 08-05 Task 1: HMAC-SHA256 sign the outbound heartbeat so the
    // monitoring endpoint can verify origin (prevents LAN attackers from
    // forging "DVhub OK" pings to silence a compromised appliance). The
    // Uptime-Kuma push API is GET-based, so we sign the canonical payload
    // `${event}|${ts}|${host}|${version}` and ship the signature in a
    // request header. Endpoints that ignore the header still work (backward
    // compat); endpoints that know the shared signingKey can verify.
    const signingKey = cfg.monitoring?.signingKey || '';
    const hostname = os.hostname();
    const appVersion = APP_VERSION?.version || '';
    // Phase 09.4 gap-closure (Gap 3 step 3): `status` is now a parameter so the
    // same signed/SSRF-guarded send path serves BOTH the periodic heartbeat
    // (status='up') and notification alert-pushes (status='up'|'down'). Default
    // 'up' keeps every existing caller byte-identical.
    const sendHeartbeat = async (msg, status = 'up') => {
      try {
        const ts = Date.now();
        const payload = `${msg}|${ts}|${hostname}|${appVersion}`;
        const sig = signingKey
          ? 'sha256=' + crypto.createHmac('sha256', signingKey).update(payload).digest('hex')
          : 'unsigned';
        const sep = pushUrl.includes('?') ? '&' : '?';
        const kumaStatus = status === 'down' ? 'down' : 'up';
        // Name beim Verbinden auflösen und prüfen (wie ntfy, 1.0.10): ein Name,
        // der auf die Box zeigt, kam an isAllowedHeartbeatUrl vorbei.
        await outboundFetch(pushUrl + sep + 'status=' + kumaStatus + '&msg=' + encodeURIComponent(msg) + '&ping=', {
          signal: AbortSignal.timeout(10000),
          headers: {
            'x-dvhub-signature': sig,
            'x-dvhub-ts': String(ts),
            'x-dvhub-host': hostname,
            'x-dvhub-version': appVersion
          }
        });
      } catch (e) {
        pushLog('heartbeat_send_error', { error: e?.message ?? String(e) });
      }
    };
    // Arm the alert-push hook — ctx.monitoringAlertPush() now routes here.
    monitoringHeartbeatSend = sendHeartbeat;
    // Solange der Entlade-Wächter, der Einfrier-Wächter oder die Kreuzprobe
    // Alarm hat, bleibt der Monitor auf „down“ —
    // sonst überschrieb der nächste Puls die Störung nach höchstens einem
    // Intervall (Gegenprüfung d3420a0c, P2).
    const heartbeat = (okMsg) => {
      const hb = setpointFollowHeartbeat(state, okMsg);
      return sendHeartbeat(hb.msg, hb.status);
    };
    monitoringTimerId = setInterval(() => heartbeat('DVhub OK | SOC ' + (state.victron?.soc ?? '?') + '%'), intervalMs);
    setTimeout(() => heartbeat('DVhub started'), 5000);
    // Plan 08-03 Task 2: run through redactUrlCreds before any logging/exposure so that
    // `https://user:token@push.example/uk` never appears in journalctl or systemd logs.
    const safePushUrl = redactUrlCreds(pushUrl);
    // Plan 09-06 (D-08): heartbeat block is the 6th D-08 heavy-hitter — routed through services/log.js wrapper.
    logInfo('Monitoring heartbeat configured', { url: safePushUrl.substring(0, 60) });
  }
  // A1: hoist the reference out of this IS_RUNTIME_PROCESS block so
  // applyLoadedConfig (module scope) can re-arm the heartbeat on config
  // hot-reload — see the monitoringHeartbeatRestart declaration.
  monitoringHeartbeatRestart = startMonitoringHeartbeat;
  startMonitoringHeartbeat();
}

async function gracefulShutdown(signal) {
  console.log(`\n${signal} received, shutting down...`);
  // Tell the runtime-worker exit handler not to respawn while we tear down.
  shuttingDown = true;

  const safeSync = (step, fn) => {
    try { fn(); }
    catch (err) { pushLog('shutdown_step_error', { step, error: err?.message ?? String(err) }); }
  };
  // Shutdown-Hang-Fix (2026-07-02, Diagnose siehe Journal 01.07.: 3 von 6 Stops
  // hingen exakt TimeoutStopSec=90s in Schritt 2 und endeten im systemd-SIGKILL;
  // vpn_stopped stand nach 0,4s in der audit_log → ein ANDERER close() resolved
  // nie, Verdacht mqttHub.close/client.end(false)). safeAsync raced deshalb jeden
  // Schritt gegen ein 5s-Timeout: der Shutdown ist damit deterministisch (~5s
  // worst case statt 90s+SIGKILL) und der hängende Schritt steht NAMENTLICH im
  // Journal (console.error überlebt den Exit — der pushLog-Ring nicht; der
  // DB-Mirror ist best-effort, solange der Pool lebt, Schritt 3 schließt ihn erst).
  // Ein Timeout bricht fn() nicht ab — es wird nur nicht mehr gewartet; das ist
  // strikt besser als der Status quo (SIGKILL nach 90s reißt denselben Schritt
  // brutaler ab, ohne Log).
  const SHUTDOWN_STEP_TIMEOUT_MS = 5000;
  const safeAsync = (step, fn) => {
    let timer = null;
    const run = Promise.resolve()
      .then(() => fn())
      .catch(err => pushLog('shutdown_step_error', { step, error: err?.message ?? String(err) }))
      .finally(() => { if (timer) clearTimeout(timer); });
    const timeout = new Promise((resolve) => {
      // BEWUSST kein .unref(): der Watchdog muss garantiert feuern (Log!), auch
      // wenn der hängende Schritt das letzte offene Handle wäre. Er hält das
      // Loop max. 5s offen und wird auf dem schnellen Pfad via finally geräumt.
      timer = setTimeout(() => {
        console.error(`[shutdown] step '${step}' still pending after ${SHUTDOWN_STEP_TIMEOUT_MS}ms — continuing shutdown without it`);
        try { pushLog('shutdown_step_timeout', { step, timeoutMs: SHUTDOWN_STEP_TIMEOUT_MS }, 'critical'); } catch { /* never block the shutdown */ }
        resolve();
      }, SHUTDOWN_STEP_TIMEOUT_MS);
    });
    return Promise.race([run, timeout]);
  };

  // 1. Sync best-effort stops — pollers/timers must stop before async closes
  //    so they don't re-enter into a tearing-down store.
  safeSync('poller.stop', () => poller.stop());
  safeSync('gridShare.persist', () => ctx.gridShare?.persist?.());
  safeSync('scheduler.stop', () => scheduler.stop());
  safeSync('liveTelemetryBuffer.flush', () => liveTelemetryBuffer?.flush({ force: true }));
  safeSync('epex.stop', () => epex.stop());
  // Phase 07 Plan 07-04: stop Wave-2 recovery scheduler before forecast.close() tears down the store.
  safeSync('forecastSnapshots.close', () => forecastSnapshots.close());

  // Plan 29-07A: clear the IS_RUNTIME_PROCESS interval timers + monitoring heartbeat
  // + evcc integration so nothing keeps firing into a tearing-down store (handles are
  // null in non-runtime roles -> guarded no-op).
  safeSync('expireLeaseInterval.clear', () => { if (expireLeaseIntervalId) clearInterval(expireLeaseIntervalId); });
  safeSync('liveTelemetryFlushInterval.clear', () => { if (liveTelemetryFlushIntervalId) clearInterval(liveTelemetryFlushIntervalId); });
  safeSync('runtimeSnapshotInterval.clear', () => { if (runtimeSnapshotIntervalId) clearInterval(runtimeSnapshotIntervalId); });
  safeSync('marketValueBackfillInterval.clear', () => { if (marketValueBackfillIntervalId) clearInterval(marketValueBackfillIntervalId); });
  safeSync('batteryStageInterval.clear', () => { if (batteryStageIntervalId) clearInterval(batteryStageIntervalId); });
  safeSync('monitoringHeartbeat.stop', () => {
    if (monitoringTimerId) { clearInterval(monitoringTimerId); monitoringTimerId = null; }
    monitoringHeartbeatSend = null;
  });
  safeSync('evccIntegration.stop', () => evccIntegration.stop?.());
  safeSync('pvStrings.stop', () => pvStrings.stop?.());
  safeSync('eosEvccBridge.stop', () => eosEvccBridge.stop?.());
  safeSync('eebus.stop', () => { eebusService.stop().catch(() => {}); });
  safeSync('paragraph14a.stop', () => paragraph14aService.stop());
  safeSync('clockCheck.stop', () => clockCheck.stop());
  safeSync('datenspende.stop', () => ctx.datenspende?.stop?.());
  safeSync('ortsnetz.stop', () => ctx.ortsnetz?.stop?.());
  safeSync('victronGx.stop', () => ctx.victronGx?.stop?.());
  safeSync('feedInCap.stop', () => ctx.feedInCap?.stop?.());
  safeSync('curtailmentService.stop', () => ctx.curtailmentService?.stop?.());
  safeSync('peakShaving.stop', () => ctx.peakShaving?.stop?.());
  safeSync('gridConnection.stop', () => ctx.gridConnection?.stop?.());
  safeSync('multiGx.stop', () => ctx.multiGx?.stop?.());
  safeSync('sungrowSecond.stop', () => ctx.sungrowSecond?.stop?.());
  safeSync('vehicleEvcc.stop', () => ctx.vehicleEvcc?.stop?.());
  safeSync('vehiclePull.stop', () => ctx.vehiclePull?.stop?.());
  safeSync('tariffProvider.stop', () => ctx.tariffProvider?.stop?.());
  safeSync('luox.stop', () => ctx.luox?.stop?.());
  safeSync('ocppServer.stop', () => { ctx.ocppServer?.stop?.(); });
  safeSync('mobileLink.stop', () => { ctx.mobileLink?.stop?.(); mobileLinkWss.close(); });
  safeSync('chargerStatus.stop', () => ctx.chargerStatus?.stop?.());
  safeSync('eosDeviceBridge.stop', () => eosDeviceBridge.stop?.());
  safeSync('mypvRegulator.stop', () => { mypvRegulator.stop?.().catch?.(() => {}); });
  safeSync('evDepartureTimer.stop', () => clearInterval(evDepartureTimer));
  safeSync('eosFreshSocTimer.stop', () => clearInterval(eosFreshSocTimer));
  safeSync('priceOutlook.stop', () => ctx.priceOutlook?.stop());
  // C2 (2026-07-02, Realitätscheck der alten Worklist 7.7): evcc/license/
  // monitoring-Heartbeat räumen ihre Timer bereits sauber auf (siehe oben +
  // licenseService.close() unten) — das war stale. Echter Rest-Gap: der
  // dbBackupScheduler wurde beim Boot gestartet (Zeile ~1494), aber nie
  // gestoppt. Sein 60s-Tick-Timer ist nicht .unref()'t — bei einem Shutdown
  // während eines laufenden pg_dump würde der Kindprozess abrupt sterben
  // (verwaiste Temp-Datei, potenziell korrupter SMB-Upload). stop() nur
  // beendet das TICKING (keine neue Sicherung startet mehr) — bricht einen
  // bereits laufenden Dump nicht ab, das wäre ein separater, größerer Fix.
  safeSync('dbBackupScheduler.stop', () => ctx.dbBackupScheduler?.stop?.());

  // Absicherung Forced mode (C, Sungrow Dauer-Forced): Forced mode (13050=2) hat KEINEN geräteeigenen Rückfall —
  // ohne Freigabe bliebe der Akku beim geordneten Stop (systemctl restart, Update-Neustart = SIGTERM) im letzten
  // Lade-/Entladebefehl stehen. Darum beide WR hier sicher in Self-consumption (Master Modus 0, beide 0xCC),
  // SOLANGE der Modbus-Transport noch lebt (vor transport.destroy unten). Sequenziell awaited, best effort; ein
  // 5-s-Timeout (safeAsync) bricht den Shutdown nie ab. Das externe ExecStopPost-Skript ist der Gürtel-und-
  // Hosenträger für einen Prozess, der diesen Pfad nicht mehr durchläuft (Crash/SIGKILL).
  await safeAsync('sungrowEms.release', () => ctx.sungrowEms?.releaseControl?.('shutdown'));
  // Akku-Aktuatoren weiterer Hersteller: ebenso zurück in den Eigenverbrauch (gesicherte Kundenwerte), solange der
  // Transport lebt. Nicht alle Hersteller haben einen geräteeigenen Rückfall (GoodWe, AlphaESS).
  await safeAsync('batteryActuators.release', () => ctx.batteryActuators?.releaseAll?.('shutdown'));

  // 2. Parallel async closes — one rejection must NOT block the others.
  //    Order-of-init is preserved only where needed (forecastSnapshots before forecast above).
  await Promise.all([
    safeAsync('forecast.close', () => forecast.close()),
    safeAsync('optimizer.close', () => optimizer.close()),
    safeAsync('familyService.close', () => familyService.close()),
    safeAsync('notificationService.close', () => notificationService.close()),
    safeAsync('mqttCrossCheck.stop', () => mqttCrossCheck.stop()),
    safeAsync('deviceService.close', () => deviceService.close()),
    safeAsync('teslamateService.close', () => teslamateService.close()),
    safeAsync('mqttCommandSubscriber.close', () => mqttCommandSubscriber.close()),
    safeAsync('familyMqttTiles.close', () => familyMqttTiles.close()),
    safeAsync('mqttTopicObserver.close', () => mqttTopicObserver.close()),
    safeAsync('mqttPublisher.close', () => mqttPublisher.close()),
    safeAsync('mqttHub.close', () => mqttHub.close()),
    // Close Modbus TCP connections gracefully (FIN, not RST)
    safeAsync('transport.destroy', () => transport.destroy()),
    safeAsync('sungrowSlaveTransport.destroy', () => ctx.sungrowSlaveTransport?.destroy?.()),
    safeAsync('scanTransport.destroy', () => scanTransport.destroy()),
    safeAsync('vpnManager.close', () => vpnManager.close()),
    // Plan 29-07A: license poller has a 24h setInterval + boot timeout (close() at services/license/index.js).
    safeAsync('licenseService.close', () => licenseService.close?.()),
    // Phase 09.2 D-02: persist health-tracker snapshots BEFORE pool teardown.
    // Lives inside Promise.all (section 2) so the pg.Pool used by UPSERT is
    // still alive — telemetryStore.close() runs in section 3 below.
    safeAsync('healthTracker.persistSnapshot', () => ctx.healthTracker?.persistSnapshot())
  ]);

  // Gesammelte Messwerte und Steuerbefehle speichern und darauf warten, bevor der Pool zugeht. Erst hier: Bis eben
  // können noch Werte dazugekommen sein (MQTT, letzte Freigabe).
  await safeAsync('telemetryBuffers.drain', () => Promise.all([liveTelemetryBuffer?.drain(), controlEventBuffer?.drain()]));

  // 3. Sync teardown of remaining handles
  if (runtimeWorker) safeSync('runtimeWorker.kill', () => runtimeWorker.kill());
  if (telemetryStore) safeSync('telemetryStore.close', () => telemetryStore.close());
  safeSync('modbus.close', () => modbus.close());
  if (IS_WEB_PROCESS) safeSync('web.close', () => web.close());

  // Journal-Marker: Teardown kam bis hierher (fehlt diese Zeile vor einem
  // SIGKILL, hing es trotz Step-Timeouts — dann Schritt 1/3 prüfen).
  console.log('[shutdown] teardown complete — exiting');
  // Short delay to let TCP FIN packets flush before exiting
  setTimeout(() => process.exit(0), 500).unref();
}
process.on('SIGTERM', () => gracefulShutdown('SIGTERM'));
process.on('SIGINT', () => gracefulShutdown('SIGINT'));
process.on('unhandledRejection', (reason) => {
  // P1 (T-0080): a single unhandled promise rejection must NOT kill a 24/7
  // battery-control appliance — that would stop polling + control over a
  // transient async error (e.g. a flaky HTTP fetch). Log LOUDLY (critical) and
  // keep running; control/polling/telemetry continue. Only a genuinely corrupt
  // process state (uncaughtException, below) warrants an exit + systemd restart.
  console.error('[unhandledRejection] (non-fatal, logged):', reason);
  try {
    pushLog('unhandled_rejection', { error: String(reason?.message || reason), fatal: false }, 'critical');
  } catch { /* never let the handler itself throw */ }
});
process.on('uncaughtException', (err) => {
  console.error('[FATAL] Uncaught exception:', err);
  pushLog('uncaught_exception', { error: String(err?.message || err) }, 'error');
  try { poller.stop(); } catch { /* best-effort shutdown */ }
  try { liveTelemetryBuffer?.flush({ force: true }); controlEventBuffer?.flush({ force: true }); } catch { /* best-effort shutdown */ }
  process.exit(1);
});

console.log('Config loaded:', {
  processRole: PROCESS_ROLE,
  httpPort: cfg.httpPort,
  modbusListenPort: cfg.modbusListenPort,
  meterPollMs: cfg.meterPollMs,
  meterAddress: `${cfg.meter.host}:${cfg.meter.port} uid=${cfg.meter.unitId} reg=${cfg.meter.address}`,
  apiTokenSet: !!cfg.apiToken,
  epexEnabled: cfg.epex.enabled,
  scheduleRules: state.schedule.rules.length,
  telemetryEnabled: cfg.telemetry?.enabled,
  telemetryDbPath: state.telemetry.dbPath,
  configPath: CONFIG_PATH,
  configExists: loadedConfig.exists,
  configValid: loadedConfig.valid,
  needsSetup: loadedConfig.needsSetup
});

if (loadedConfig.parseError) {
  console.error(`Config parse error in ${CONFIG_PATH}: ${loadedConfig.parseError}`);
  if (loadedConfig.broken) {
    console.error(loadedConfig.brokenCopyPath
      ? `[config] config.json ist kaputt — es gelten Vorgaben. Gesichert als ${loadedConfig.brokenCopyPath}; Speichern überschreibt sie nur nach Bestätigung.`
      : '[config] config.json ist kaputt und konnte nicht gesichert werden — es gelten Vorgaben, Speichern ist gesperrt.');
  }
}
if (loadedConfig.needsSetup) {
  console.log(`No valid config available at ${CONFIG_PATH}. Root URL will open the setup wizard.`);
}
