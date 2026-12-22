import { EOS_FLAVOR, EOS_OHM_UNCLEAR_REASON, EOS_UNSUPPORTED_REASON } from './services/optimizer/eos-capabilities.js';
const METER_FIELDS = [
  'ok',
  'updatedAt',
  'raw',
  'grid_l1_w',
  'grid_l2_w',
  'grid_l3_w',
  'grid_total_w',
  'error',
  'l1Dir',
  'l2Dir',
  'l3Dir',
  'totalDir',
  'semantics'
];

const VICTRON_FIELDS = [
  'updatedAt',
  // Connection flag for the settings banner (Christin 2026-06-21). Whitelisted so
  // pickFields carries it through the web-side re-snapshot pass (where the raw
  // fieldUpdatedAt is no longer present). Computed in buildVictronSnapshot.
  'connected',
  'soc',
  'batteryPowerW',
  'pvPowerW',
  'acPvL1W',
  'acPvL2W',
  'acPvL3W',
  // Issue #13: zweite AC-PV-Position (nur belegt, wenn victron.acPvSource2 gesetzt)
  'acPv2L1W',
  'acPv2L2W',
  'acPv2L3W',
  'pvAcW',
  'pvTotalW',
  'gridSetpointW',
  'minSocPct',
  // Aktive SoC-Grenze des Victron (Reg. 2903), Entlade-Wächter 31.10.2026.
  'activeSocLimitPct',
  'maxDischargeW',
  'feedExcessDcPv',
  'dontFeedExcessAcPv',
  'gridImportW',
  'gridExportW',
  'selfConsumptionW',
  'batteryChargeW',
  'batteryDischargeW',
  'solarDirectUseW',
  'solarToBatteryW',
  'solarToGridW',
  'gridDirectUseW',
  'gridToBatteryW',
  'batteryDirectUseW',
  'batteryToGridW',
  // Akku der zweiten GX-Anlage als eigene Groesse (21.10.2026, polling.js
  // Fluss-Aufteilung). null = keine zweite Anlage einbezogen.
  'secondBatteryChargeW',
  'secondBatteryDischargeW',
  'secondSolarToBatteryW',
  'secondGridToBatteryW',
  'secondBatteryToGridW',
  'secondBatteryDirectUseW',
  'secondBatterySocPct',
  // Akku→Akku-Verschiebung bei gegenlaeufigen Akkus (Codex-Gegenpruefung 21.10.2026).
  'batteryToSecondBatteryW',
  'secondBatteryToBatteryW',
  'errors',
  // Erkanntes Gerät eines Herstellerprofils mit identify (Sungrow, T-0422):
  // Modell, Typcode, Seriennummer, Nennleistungen, Tageswerte/Zustand.
  'device',
  // Victron device-alarm banner: the poller (a separate runtime-worker process)
  // writes state.victron.alarms; it MUST be whitelisted here or the IPC snapshot
  // drops it and the web process serves payload.victron.alarms = undefined
  // (banner permanently empty in split-process mode).
  'alarms',
  // T-FREEZE (2026-07-24): Einfrier-Wächter-Zustand ({active, reason, since,
  // stalledForMs, fields} oder null). Muss wie `alarms` whitelisted sein, sonst
  // verliert der IPC-Snapshot ihn und die Web-Seite sieht im Split-Prozess-Betrieb
  // nie einen erkannten Einfrierer.
  'freeze',
  // T-CROSSCHECK (2026-07-25): Widerspruch zwischen Modbus und der MQTT-Zweitquelle
  // ({active, since, fields, mismatches} oder null) — gleiche Begründung wie oben.
  'sourceMismatch',
  // Netzspannung L1–L3 + Frequenz des Netzzählers (services/grid-voltage.js,
  // 05.11.2026) — Ortsnetz und Datenspende lesen sie hier, der Leitstand zeigt sie.
  'gridVoltage',
  // Zweiter Sungrow-WR im Master/Slave-Parallelbetrieb (services/inverter/sungrow-second, T-0422): sanitierte
  // Slave-Zusammenfassung (ohne host/LAN-IP) und die effektiven System-Summen PV/Akku/Last. Müssen whitelisted
  // sein, sonst verliert der IPC-Snapshot sie und /api/status zeigt im Split-Prozess-Betrieb nichts davon.
  'sungrowSecond',
  'sungrowSystemPvW',
  'sungrowSystemBatteryW',
  'sungrowSystemLoadW',
  // Master-Rohwerte vor der System-Aggregation (Diagnose: Master vs. System) und der niedrigere der beiden
  // SoC als SoC-Boden-Grundlage.
  'sungrowMasterLoadW',
  'sungrowMasterBatteryW',
  'sungrowMasterPvW',
  'sungrowMasterSocPct',
  'socFloorPct',
  // Master-Betriebszustand (Sungrow 13000) für die Wechselrichter-Kachel: Klartext + Notladungs-Flag (runningState
  // 16385 = lädt eigenmächtig unter Min-SoC aus dem Netz). Müssen whitelisted sein, sonst verliert der IPC-Snapshot
  // sie und die Kachel zeigt im Split-Prozess-Betrieb weder Zustand noch den Notladungs-Hinweis.
  'runningState',
  'runningStateText',
  'emergencyCharge',
  // Gerätegrenzen aus dem Herstellerprofil (Lese-Engine E13, 18.11.2026): gelesene BMS-/WR-Grenzen für Laden/
  // Entladen in W bzw. A — nur Anzeige. Whitelisted, sonst verliert der IPC-Snapshot sie im Split-Prozess-Betrieb.
  'deviceMaxChargeW',
  'deviceMaxDischargeW',
  'deviceMaxChargeA',
  'deviceMaxDischargeA',
  // Kennungsprobe des Herstellerprofils (Lese-Engine E10, 19.11.2026): {status, text, hidden, checks, checkedAt}.
  // Whitelisted, sonst sähe /api/status im Split-Prozess-Betrieb weder den Hinweis noch, was ausgeblendet ist.
  'identityProbe',
  // SunSpec-M160 je MPPT/String (Live-Leistung je String, klein): /api/pv-strings/mppt im getrennten Betrieb.
  'mppt'
];

const SCHEDULE_FIELDS = [
  'config',
  'rules',
  'active',
  'lastWrite',
  'manualOverride',
  'lastEvalAt',
  'smallMarketAutomation'
];

const TELEMETRY_FIELDS = [
  'enabled',
  'dbPath',
  'ok',
  'lastWriteAt',
  'lastRollupAt',
  'lastCleanupAt',
  'lastError'
];

const HISTORY_IMPORT_FIELDS = [
  'enabled',
  'provider',
  'ready',
  'mode',
  'vrmPortalId',
  'backfillRunning',
  'runningMode',
  'lastStartedAt',
  'lastFinishedAt',
  'lastError'
];

const VPN_FIELDS = [
  'enabled',
  'status',
  'protocol',
  'tunIp',
  'remoteIp',
  'upSince',
  'uptimeSeconds',
  'bytesSent',
  'bytesReceived',
  'lastModbusActivity',
  'reconnectAttempts',
  'lastReconnectAt',
  'lastError',
  'certExpiry',
  'certDaysRemaining',
  'watchdogOk',
  'profileName'
];

const RUNTIME_FIELDS = [
  'ready',
  'busy',
  'queueDepth',
  'snapshotAgeMs',
  'heartbeatAgeMs',
  'mode',
  'lastError'
];

function normalizeIso(value) {
  if (value == null) return null;
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? null : date.toISOString();
}

function sanitizeValue(value) {
  if (value == null) return value ?? null;
  if (typeof value === 'string' || typeof value === 'boolean') return value;
  if (typeof value === 'number') return Number.isFinite(value) ? value : null;
  if (value instanceof Date) return value.toISOString();
  if (Array.isArray(value)) return value.map((entry) => sanitizeValue(entry));
  if (typeof value === 'object') {
    const plain = {};
    for (const [key, entry] of Object.entries(value)) {
      if (typeof entry === 'function' || typeof entry === 'undefined') continue;
      plain[key] = sanitizeValue(entry);
    }
    return plain;
  }
  return null;
}

function pickFields(source, fields) {
  const snapshot = {};
  const input = source && typeof source === 'object' ? source : {};
  for (const field of fields) {
    if (!(field in input)) continue;
    snapshot[field] = sanitizeValue(input[field]);
  }
  return snapshot;
}

function buildMeterSnapshot(meter = {}) {
  return pickFields(meter, METER_FIELDS);
}

export function buildVictronSnapshot(victron = {}) {
  const snapshot = pickFields(victron, VICTRON_FIELDS);
  // Live-connection flag for the settings banner (Christin 2026-06-21): the banner
  // read victron.connected, which was NEVER populated → it always showed "Keine
  // Verbindung zum Victron-System" even while fresh live data was flowing in.
  // Derive it from the real per-field SUCCESS freshness (fieldUpdatedAt.soc), NOT
  // updatedAt (which is bumped on every attempt incl. failures). Only compute on
  // the poller-side pass where fieldUpdatedAt exists; on the web-side re-snapshot
  // (filtered input) pickFields has already carried the whitelisted `connected`
  // through, so we must not clobber it back to false. Threshold mirrors the
  // telemetryMaxAgeMs default (90 s ≈ many ~1 Hz poll cycles).
  const socOkAt = Number(victron?.fieldUpdatedAt?.soc);
  if (Number.isFinite(socOkAt)) {
    snapshot.connected = (Date.now() - socOkAt) <= 90000;
  }
  return snapshot;
}

/**
 * Lizenz-kWp-Cap für die ANGEZEIGTE Live-PV (T-LICENSE-KWP-GATING, Christin
 * 2026-07-02). Kappt die PV-Leistungsfelder eines FRISCHEN Victron-Snapshots auf
 * `capW` (= lizenzierte kWp × 1000). Mutiert das übergebene Snapshot-Objekt (der
 * Aufrufer reicht die frische Kopie aus buildVictronSnapshot/IPC — NIE die Quelle
 * `state.victron`, die der Steuerungspfad liest). `capW==null` → No-op
 * (Community/Legacy). Nur Anzeige; die reale Messung bleibt unberührt.
 *
 * @param {object} victron  frischer Snapshot (wird mutiert)
 * @param {number|null} capW  Cap in Watt, oder null = kein Cap
 * @returns {object} derselbe (ggf. gekappte) Snapshot
 */
export function capVictronPvForDisplay(victron, capW) {
  if (!(Number.isFinite(capW) && capW > 0) || !victron || typeof victron !== 'object') return victron;
  const cap = (w) => (Number(w) > capW ? capW : w);
  if (victron.pvPowerW != null) victron.pvPowerW = cap(victron.pvPowerW);
  if (victron.pvAcW != null) victron.pvAcW = cap(victron.pvAcW);
  if (victron.pvTotalW != null) victron.pvTotalW = cap(victron.pvTotalW);
  if (victron.dcExportMode && typeof victron.dcExportMode === 'object') {
    if (victron.dcExportMode.pvTotalW != null) victron.dcExportMode.pvTotalW = cap(victron.dcExportMode.pvTotalW);
    if (victron.dcExportMode.pvDcW != null) victron.dcExportMode.pvDcW = cap(victron.dcExportMode.pvDcW);
  }
  return victron;
}

function buildScheduleSnapshot(schedule = {}) {
  return pickFields(schedule, SCHEDULE_FIELDS);
}

function buildTelemetrySnapshot(telemetry = {}) {
  return pickFields(telemetry, TELEMETRY_FIELDS);
}

function buildHistoryImportSnapshot(historyImport = null) {
  if (!historyImport || typeof historyImport !== 'object') return null;
  return pickFields(historyImport, HISTORY_IMPORT_FIELDS);
}

function buildVpnSnapshot(vpn = null) {
  if (!vpn || typeof vpn !== 'object') return null;
  return pickFields(vpn, VPN_FIELDS);
}

// EOS-Läufe (eos-run-trigger.js, state.optimizer.eosRun): Laufdauer und
// Steuerzeitraum des Plans. Im getrennten Betrieb (DVHUB_ENABLE_RUNTIME_WORKER=1)
// laufen die Läufe im Runtime-Prozess, /api/eos/plan im Web-Prozess
// (Codex-Gegenprüfung 57608a1e).
// secPerControlHour/avgControlHours: Laufzeit je Stunde Steuerzeitraum für den
// Hinweis „Tage im Voraus planen“ (eos-horizon-hint.js, 1.0.11).
const EOS_RUN_FIELDS = ['avgDurationS', 'recentRuns', 'lastDurationS', 'lastDoneAt', 'lastPlanControl', 'secPerControlHour', 'avgControlHours'];

// Preisschwanz des letzten Pushs (eos-forecast-bridge eosPriceTail): Zeile
// unter dem EOS-Fahrplan und PV-Grenze für den Hinweis „Tage im Voraus“
// (Codex b1afb66c) — die Pushes laufen im Runtime-Prozess.
const EOS_PRICE_TAIL_FIELDS = ['used', 'status', 'reason', 'why', 'from', 'until', 'slots', 'leadDaysMax', 'realUntil',
  'issuedAt', 'fetchedAt', 'unavailableSince', 'at', 'lookahead'];

function buildEosPriceTailSnapshot(tail = null) {
  if (!tail || typeof tail !== 'object') return null;
  return pickFields(tail, EOS_PRICE_TAIL_FIELDS);
}

// Platz-Wache (services/storage-guard.js) läuft im Runtime-Prozess; Status,
// Kompression, tuneTimescale-Ergebnis und ihre Systemhinweise braucht der
// Web-Prozess für /api/storage/status und /api/status (Codex 949b20f2).
export const STORAGE_WARNING_IDS = Object.freeze(['storage', 'storage_other', 'db_compression']);

function buildStorageSnapshot(storage = null) {
  if (!storage || typeof storage !== 'object') return null;
  const warnings = Array.isArray(storage.warnings)
    ? storage.warnings.filter((w) => w && STORAGE_WARNING_IDS.includes(w.id))
      .map((w) => ({ id: w.id, message: String(w.message || ''), ...(w.severity === 'error' ? { severity: 'error' } : {}) }))
    : [];
  return {
    status: storage.status && typeof storage.status === 'object' ? storage.status : null,
    compression: storage.compression && typeof storage.compression === 'object' ? storage.compression : null,
    timescaleTuning: storage.timescaleTuning && typeof storage.timescaleTuning === 'object' ? storage.timescaleTuning : null,
    warnings,
  };
}

/** Web-Prozess: Stand der Platz-Wache und ihre Hinweise übernehmen. */
export function applyRuntimeStorage(state, snapshot) {
  if (!state || !snapshot || typeof snapshot !== 'object' || !('storage' in snapshot)) return;
  const st = snapshot.storage;
  state.storageRuntime = st || null;
  if (!Array.isArray(state.systemWarnings)) state.systemWarnings = [];
  const keep = state.systemWarnings.filter((w) => !STORAGE_WARNING_IDS.includes(w?.id));
  state.systemWarnings.splice(0, state.systemWarnings.length, ...keep, ...((st && st.warnings) || []));
}

// M30 (T5b, E7): Hinweise des Sungrow-Reglers entstehen im Runtime-Prozess; der Web-Prozess zeigt sie (/api/status).
export const SUNGROW_WARNING_IDS = Object.freeze(['sungrow_heartbeat', 'sungrow_watchdog_release']);

function buildSungrowWarningsSnapshot(warnings) {
  return (Array.isArray(warnings) ? warnings : []).filter((w) => w && SUNGROW_WARNING_IDS.includes(w.id))
    .map((w) => ({ id: w.id, message: String(w.message || ''), ...(w.severity === 'error' ? { severity: 'error' } : {}) }));
}

/** Web-Prozess: Sungrow-Hinweise aus dem Runtime-Prozess übernehmen (ersetzt nur diese). */
export function applyRuntimeSungrowWarnings(state, snapshot) {
  if (!state || !snapshot || typeof snapshot !== 'object' || !Array.isArray(snapshot.sungrowWarnings)) return;
  if (!Array.isArray(state.systemWarnings)) state.systemWarnings = [];
  const keep = state.systemWarnings.filter((w) => !SUNGROW_WARNING_IDS.includes(w?.id));
  state.systemWarnings.splice(0, state.systemWarnings.length, ...keep, ...snapshot.sungrowWarnings);
}

function buildEosRunSnapshot(eosRun = null) {
  if (!eosRun || typeof eosRun !== 'object') return null;
  return pickFields(eosRun, EOS_RUN_FIELDS);
}

// OHMRAKEL42 (eos-ohmrakel.js): Prüfung und Freigabe laufen im Runtime-Prozess.
// Der Web-Prozess braucht die Freigabe, sonst lehnte er jeden Plan ab, und die
// Fassung, damit er überhaupt prüft. Kein OHM → null.
function buildEosOhmSnapshot(eosOhm = null, eosFlavor = null) {
  if (!eosOhm || typeof eosOhm !== 'object') return null;
  return { flavor: eosFlavor, ...pickFields(eosOhm, ['check', 'limitations', 'approved', 'rejected', 'importLimit']) };
}

/**
 * Übernommene EOS-Fassung samt `supported` und Grund. Ohne beides bliebe
 * `supported: true` von vorher stehen, und der Web-Prozess ließe Läufe und
 * GENETIC-Werte an ein nicht eindeutiges EOS zu (Codex a7705378). Ist
 * `supported` unbekannt, gilt null: keine Läufe, bis es feststeht.
 */
function eosWithFlavor(state, flavor, supported) {
  const unclear = flavor === EOS_FLAVOR.OHMRAKEL42_UNCLEAR;
  const value = unclear ? false : typeof supported === 'boolean' ? supported : null;
  return {
    ...(state.optimizer.eos || {}), flavor, supported: value, fromRuntime: true,
    reason: unclear ? EOS_OHM_UNCLEAR_REASON : value === false ? EOS_UNSUPPORTED_REASON : null,
  };
}

/**
 * Web-Prozess: eosRun aus dem Runtime-Schnappschuss übernehmen (eigene Felder bleiben).
 * @returns {string|null} Kennung eines neu freigegebenen OHMRAKEL42-Plans: Der
 *   Monitor im Web-Prozess muss ihn dann neu holen. Sonst null.
 */
export function applyRuntimeEosRun(state, snapshot) {
  if (!state || !snapshot || typeof snapshot !== 'object') return null;
  let newlyApproved = null;
  // Preisschwanz: wie im Runtime-Prozess, auch null (kein Schwanz-Zustand) —
  // unabhängig davon, ob es schon Läufe gab.
  if ('eosPriceTail' in snapshot) {
    state.optimizer = state.optimizer || {};
    state.optimizer.eosPriceTail = snapshot.eosPriceTail;
  }
  // Nicht erreichbar (unknown, unterstützt unbekannt): die gemerkte Fassung bleibt.
  const unreachable = snapshot.eosFlavor === EOS_FLAVOR.UNKNOWN && snapshot.eosSupported !== false;
  if (snapshot.eosOhm && typeof snapshot.eosOhm === 'object') {
    const { flavor, ...ohm } = snapshot.eosOhm;
    state.optimizer = state.optimizer || {};
    const id = ohm.approved?.solutionId ?? null;
    if (id && id !== state.optimizer.eosOhm?.approved?.solutionId) newlyApproved = id;
    state.optimizer.eosOhm = ohm;
    if (flavor && !unreachable) state.optimizer.eos = eosWithFlavor(state, flavor, snapshot.eosSupported);
  } else if ('eosOhm' in snapshot && state.optimizer?.eosOhm) {
    delete state.optimizer.eosOhm;
  }
  // Anderes EOS hinter derselben Adresse: auch die geerbte Kennung ersetzen,
  // sonst verlangte der Web-Prozess weiter eine Freigabe, die es nie gibt. Ist
  // die Fassung im Runtime-Prozess noch unbekannt, bleibt sie vorsichtig stehen.
  // „Nicht eindeutig“ gilt auch hier sofort: ohne Freigabe kein Plan.
  const known = state.optimizer?.eos?.flavor;
  // Wer einmal den Stand des
  // Runtime-Prozesses übernommen hat, folgt ihm weiter: Sonst bliebe der
  // Web-Prozess nach „unbekannt“ ohne Läufe stehen (Codex 0a7545f2).
  const follows = String(known).startsWith('ohmrakel42') || state.optimizer?.eos?.fromRuntime === true;
  const changed = snapshot.eosFlavor !== known
    || (typeof snapshot.eosSupported === 'boolean' && snapshot.eosSupported !== state.optimizer?.eos?.supported);
  if (snapshot.eosFlavor && !unreachable && changed
    && (follows || snapshot.eosFlavor === 'ohmrakel42-unclear')) {
    state.optimizer = state.optimizer || {};
    state.optimizer.eos = eosWithFlavor(state, snapshot.eosFlavor, snapshot.eosSupported);
  }
  const run = snapshot.eosRun;
  if (!run || typeof run !== 'object') return newlyApproved;
  state.optimizer = state.optimizer || {};
  state.optimizer.eosRun = { ...(state.optimizer.eosRun || {}), ...run };
  return newlyApproved;
}

export function buildRuntimeSnapshot({
  now = Date.now(),
  meter = {},
  victron = {},
  schedule = {},
  telemetry = {},
  historyImport = null,
  vpn = null,
  eosRun = null,
  eosOhm = null,
  eosFlavor = null,
  eosSupported = null,
  eosPriceTail = undefined,
  storage = undefined,
  sungrowWarnings = undefined
} = {}) {
  return {
    capturedAt: normalizeIso(now),
    meter: buildMeterSnapshot(meter),
    victron: buildVictronSnapshot(victron),
    schedule: buildScheduleSnapshot(schedule),
    telemetry: buildTelemetrySnapshot(telemetry),
    historyImport: buildHistoryImportSnapshot(historyImport),
    vpn: buildVpnSnapshot(vpn),
    eosRun: buildEosRunSnapshot(eosRun),
    ...(eosOhm ? { eosOhm: buildEosOhmSnapshot(eosOhm, eosFlavor) } : { eosOhm: null }),
    eosFlavor: eosFlavor || null,
    eosSupported: typeof eosSupported === 'boolean' ? eosSupported : null,
    ...(eosPriceTail === undefined ? {} : { eosPriceTail: buildEosPriceTailSnapshot(eosPriceTail) }),
    ...(storage === undefined ? {} : { storage: buildStorageSnapshot(storage) }),
    ...(sungrowWarnings === undefined ? {} : { sungrowWarnings: buildSungrowWarningsSnapshot(sungrowWarnings) })
  };
}

export function buildWebStatusResponse({
  now = Date.now(),
  snapshot = {},
  runtime = {}
} = {}) {
  return {
    now: Number(now),
    meter: buildMeterSnapshot(snapshot.meter),
    victron: buildVictronSnapshot(snapshot.victron),
    schedule: buildScheduleSnapshot(snapshot.schedule),
    telemetry: {
      ...buildTelemetrySnapshot(snapshot.telemetry),
      historyImport: buildHistoryImportSnapshot(snapshot.historyImport)
    },
    vpn: buildVpnSnapshot(snapshot.vpn),
    runtime: pickFields(runtime, RUNTIME_FIELDS)
  };
}

export function buildWorkerBackedStatusResponse({
  cachedStatus = null,
  fallbackStatus = {},
  setup = null,
  runtime = {}
} = {}) {
  const base = sanitizeValue(
    cachedStatus && typeof cachedStatus === 'object'
      ? cachedStatus
      : fallbackStatus
  ) || {};

  const response = {
    ...base,
    runtime: pickFields(runtime, RUNTIME_FIELDS)
  };

  if (setup != null) {
    response.setup = sanitizeValue(setup);
  }

  return response;
}

export function buildHistoryImportStatusResponse({
  cachedStatus = null,
  fallbackTelemetryEnabled = false,
  fallbackHistoryImport = null
} = {}) {
  const cachedTelemetry = cachedStatus && typeof cachedStatus === 'object'
    ? sanitizeValue(cachedStatus.telemetry)
    : null;

  if (cachedTelemetry && typeof cachedTelemetry === 'object') {
    return {
      ok: true,
      telemetryEnabled: Boolean(cachedTelemetry.enabled),
      historyImport: cachedTelemetry.historyImport ?? null
    };
  }

  return {
    ok: true,
    telemetryEnabled: Boolean(fallbackTelemetryEnabled),
    historyImport: sanitizeValue(fallbackHistoryImport)
  };
}
