// polling.js -- Device polling, energy integration, and energy persistence.
// Extracted from server.js (Phase 3).
// Factory receives DI context; timer lifecycle via start()/stop().

import fs from 'node:fs';
import { berlinDateString, gridDirection, u16, s16 } from './server-utils.js';
import { createSerialTaskRunner, normalizePollIntervalMs } from './runtime-performance.js';
import { safeInterval } from './services/safe-async.js';
import { decodeSunspecFloat32, scanSunspecModels, resolveSunspecAddresses, parseM160Modules, m160ModuleDcw, m160PvStrings } from './services/inverter/sunspec.js';
// Lesepunkt-Decoder der Herstellerprofile (Lese-Engine E4/E5/E9/E14, 18.11.2026).
import { decodePointRegs, isLowWordFirst, readPointValue, awaitsSunspec, assertReadableAddress } from './services/inverter/point-read.js';
// Kennungsprobe der Herstellerprofile (Lese-Engine E10, 19.11.2026) — nur Lesen/Anzeigen, kein Schreibtor.
import { normalizeIdentityProbe, runIdentityProbe, IDENTITY_PROBE_RETRY_MS } from './services/inverter/identity-probe.js';
import {
  identifySungrow, decodeSungrowInfoBlock, endpointKeyOf, wire,
  resolveSecondInverter, secondInverterTelemetry, sungrowSecondView, sungrowSystemTelemetry,
  runningStateText, isSungrowEmergencyCharge
} from './services/inverter/sungrow.js';
import { registerIdentifyKey, evaluateIdentify, identifyQuantity } from './services/inverter/register-identify.js';
import { resolveUserImportPriceCtKwhForSlot } from './config-model.js';
import { VEBUS_BLOCK, BATTERY_BLOCK, buildActiveAlarms, buildActiveAlarmsFromDbus } from './victron-alarms.js';
// T-FREEZE (2026-07-24): Einfrier-Wächter. Erkennt eingefrorene Live-Werte trotz
// ERFOLGREICHER Reads (halb-tote GX-Modbus-Session) — die eine Lücke, die weder die
// T-0075-Frische noch die T-VERIFY-Rücklesung schließt.
import { createFreezeWatchdog } from './services/telemetry-freeze-watchdog.js';
import { createSungrowSocGuard } from './services/inverter/sungrow-soc-guard.js';
import { createSetpointFollowWatchdog } from './services/setpoint-follow-watchdog.js';
// Plan 09-06 (D-08): wrapper around console.* for the polling heavy-hitter module.
import { info as logInfo, error as logError } from './services/log.js';
// Plan 09-06 (D-06): meter-poll instruments. Wired in pollMeter success/error
// branches (gauge.set on success duration, counter.inc on catch).
import { meterPollDurationSeconds, meterPollErrorsTotal, telemetryFreezeActive } from './routes-api.js';
import { followerBatteryForFlow } from './services/multi-gx/planning.js';
// Netzspannung L1–L3 + Frequenz des Netzzählers, zentral (05.11.2026).
import { createGridVoltagePoller } from './services/grid-voltage.js';
// A24 (Christin 23.11.2026): jeder Messwert-Stempel (Wanduhr) bekommt beim Erzeugen eine monotone Marke daneben —
// Verbraucher messen Frische und Reihenfolge damit, ein Sprung der Systemzeit verschiebt sie nicht. Unsichtbar
// (WeakMap), nie gespeichert, nie im Status; die Wanduhr-Felder bleiben unverändert.
import { monoNow, stampMono, clearMonoStamp, monoStampOf, monoStampAge } from './services/mono-clock.js';

/**
 * Load persisted energy state from disk into state.energy (if today's data).
 * Standalone export -- called once at startup, before createPoller.
 */
export function loadEnergy(state, energyPath, timezone = 'Europe/Berlin') {
  try {
    if (!fs.existsSync(energyPath)) return;
    const data = JSON.parse(fs.readFileSync(energyPath, 'utf8'));
    const today = berlinDateString(new Date(), timezone);
    if (data.day === today) {
      state.energy.day = data.day;
      state.energy.importWh = Number(data.importWh) || 0;
      state.energy.exportWh = Number(data.exportWh) || 0;
      state.energy.costEur = Number(data.costEur) || 0;
      state.energy.revenueEur = Number(data.revenueEur) || 0;
      state.energy.lastTs = Number(data.lastTs) || 0;
      // Plan 09-06 (D-08): routed through services/log.js wrapper.
      logInfo(`Energy state restored for ${data.day}: import=${(state.energy.importWh / 1000).toFixed(2)}kWh export=${(state.energy.exportWh / 1000).toFixed(2)}kWh`);
    } else {
      logInfo(`Energy state file is from ${data.day}, today is ${today} - starting fresh`);
    }
  } catch (e) {
    logError('Failed to load energy state', { error: e.message });
  }
}

/**
 * Factory: creates the polling subsystem.
 * @param {object} ctx - DI context { state, getCfg, transport, pushLog, energyPath, onPollComplete, epexNowNext }
 * @returns {{ start: Function, stop: Function, requestPoll: Function }}
 */
export function createPoller(ctx) {
  const { state, getCfg, pushLog } = ctx;
  // M7b: bei Sungrow den Poll-Modbus in die gemeinsame Master-Gesundheit zählen (Poll + EMS zusammen). Der Wrapper
  // reicht Ergebnis/Fehler unverändert durch; ohne ctx.sungrowMasterHealth (Tests, andere Hersteller) der rohe Transport.
  const transport = ctx.sungrowMasterHealth ? ctx.sungrowMasterHealth.wrap(ctx.transport) : ctx.transport;
  // spine-http-Meterzweig (EnergyLink): HTTP-Client injizierbar für Tests,
  // Default ist das globale fetch (Node >= 18).
  const fetchImpl = ctx.fetchImpl || globalThis.fetch;

  const MIN_POLL_INTERVAL_MS = 1000;

  // Plan 09-08 Task 3 — backoff invariants (locked in plan frontmatter must_haves):
  //   power = max(0, consecutiveErrors - BACKOFF_THRESHOLD)
  //   nextDelay = min(MAX_BACKOFF_MS, BASE_POLL_MS * 1.5^power)
  // With BASE_POLL_MS=500, threshold=3 → cE∈{0,1,2,3} all yield 500 ms;
  // cE=4 → 750; cE=5 → 1125; cE=15 → 30000 (cap). First success resets cE to 0.
  // BASE_POLL_MS resolves cfg.pollMs (plan invariant — test-injectable) first,
  // then falls back to the project's existing meterPollMs cadence so production
  // behaviour with the default 1000 ms interval is preserved.
  const MAX_BACKOFF_MS = 30_000;
  const BACKOFF_THRESHOLD = 3;

  let stopping = false;
  let pollTimeout = null;
  let persistInterval = null;

  // T-FREEZE: läuft am Ende jedes Poll-Zyklus (nach den abgeleiteten Größen, vor
  // onPollComplete) und datiert bei erkanntem Einfrierer die Frische-Stempel zurück
  // → der bestehende T-0075-Entlade-Boden-Schutz greift. Auf MQTT ein No-op.
  const freezeWatchdog = createFreezeWatchdog(ctx);
  // M37 (Feld 02.12.): Plausibilität des Master-Ladestands im Zwei-WR-Betrieb (der Slave prüft im Begleitdienst).
  const sungrowSocGuard = ctx.sungrowSocGuard || createSungrowSocGuard();
  let sungrowMasterSocImplausibleLogged = false;
  // Codex 54257b03 P2: nur eine NEUE Lesung prüfen. Ohne neue Lesung (pollEveryMs) steht in victron.soc noch das
  // System-Mittel des letzten Takts — dann gilt der zuletzt geprüfte Master-Wert.
  let sungrowMasterSocLast = null; // { socPct, unc, raw }
  // Codex 56679598: Master ohne Wert bleibt „unsicher“, bis wieder ein Wert gelesen ist — auch über ausgelassene Takte.
  // So nimmt der Split ihn heraus und der Netzstrom-Zähler kappt nicht mit dem halben System.
  let sungrowMasterSocUnknown = false;
  // Meldet, wenn der Speicher trotz Sollwert nicht entlädt (nur Meldung, kein Eingriff).
  const setpointFollowWatchdog = createSetpointFollowWatchdog(ctx);
  // Netzspannung/-frequenz (services/grid-voltage.js): Ortsnetz und Datenspende
  // lesen nur noch state.victron.gridVoltage. ctx.gridVoltagePoller nur für Tests.
  const gridVoltage = ctx.gridVoltagePoller || createGridVoltagePoller({
    state,
    pushLog,
    getTransport: () => transport,
    ...(ctx.gridVoltageFirstDelayMs != null ? { firstDelayMs: ctx.gridVoltageFirstDelayMs } : {}),
  });
  // Letzte EM.GetStatus-Antwort des SPiNE-Zählers (enthält die Spannungen).
  let spineEm = null;

  // E7 (18.11.2026): Mindestabstand der Poll-Takte aus dem Herstellerprofil (`victron.requestPacing.minPollIntervalMs`,
  // z. B. SMA ≥ 10 s). Hebt einen kürzeren Takt aus meterPollMs/pollMs an, senkt nie. Ohne Angabe 0 = wie bisher.
  const profileMinPollIntervalMs = (cfg) => {
    const n = Number(cfg?.victron?.requestPacing?.minPollIntervalMs);
    return Number.isFinite(n) && n > 0 ? Math.min(Math.round(n), MAX_BACKOFF_MS) : 0;
  };

  // --- effectivePollIntervalMs ---
  const effectivePollIntervalMs = () => {
    const cfg = getCfg();
    return Math.max(normalizePollIntervalMs(cfg.meterPollMs, MIN_POLL_INTERVAL_MS), profileMinPollIntervalMs(cfg));
  };

  // Plan 09-08 Task 3 — resolve BASE_POLL_MS at every tick so config changes
  // (and test injection of cfg.pollMs) take effect without reboot.
  const getBasePollMs = () => {
    const cfg = getCfg() || {};
    const fromPollMs = Number(cfg.pollMs);
    if (Number.isFinite(fromPollMs) && fromPollMs > 0) return Math.max(fromPollMs, profileMinPollIntervalMs(cfg));
    return effectivePollIntervalMs();
  };

  // Plan 09-08 Task 3 — ensure backoff state fields exist on state.meter even
  // before the first pollMeter() invocation. The /api/status payload reads
  // state.meter directly so these are visible immediately on boot.
  if (state.meter) {
    if (state.meter.consecutiveErrors === undefined) state.meter.consecutiveErrors = 0;
    if (state.meter.nextRetryAt === undefined) state.meter.nextRetryAt = null;
  }

  // --- persistEnergy: atomic write (tmp + rename) for crash-safe persistence ---
  function persistEnergy() {
    try {
      const data = {
        day: state.energy.day,
        importWh: state.energy.importWh,
        exportWh: state.energy.exportWh,
        costEur: state.energy.costEur,
        revenueEur: state.energy.revenueEur,
        lastTs: state.energy.lastTs,
        savedAt: Date.now()
      };
      // Atomic write: temp file + rename prevents corruption on crash/power loss
      const tmpPath = ctx.energyPath + '.tmp';
      fs.writeFileSync(tmpPath, JSON.stringify(data) + '\n', 'utf8');
      fs.renameSync(tmpPath, ctx.energyPath);
    } catch {
      // silent - avoid recursive log if pushLog triggers persist
    }
  }

  // --- pointFromRegs: Rohregister → Engineering-Wert ---
  // Seit der Lese-Engine (18.11.2026) in services/inverter/point-read.js (decodePointRegs), bitgleich zum früheren
  // Code hier (float32/int32/uint32, notAvailableRaw, sumRegisters, rawSentinels); neu nur die wordOrder-Aliase
  // swap/swapped (E14) und `sign` (E4), die kein ausgeliefertes Profil setzt.
  const pointFromRegs = decodePointRegs;

  // --- pollPoint: read a single Victron data point ---
  // Abgeschaltete PV-Punkte (Gesamtprüfung Release 1.0.9): ihr letzter Wert
  // floss sonst weiter in pvAcW/pvTotalW, und ihr alter Stempel machte die PV im
  // Einspeise-Deckel des Netzstrom-Zählers bis zum Neustart „alt“. Nur gelesene
  // PV-Felder ohne Ableitung (derive) — andere Felder schreiben teils weitere
  // Pfade (M160, Hauslast-Ableitung).
  const PV_POINT_FIELDS = new Set(['pvPowerW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'acPv2L1W', 'acPv2L2W', 'acPv2L3W']);
  function dropDisabledPvPoint(name, conf) {
    if (!PV_POINT_FIELDS.has(name) || conf?.derive) return;
    const v = state.victron;
    if (v[name] == null && !(Number(v.fieldUpdatedAt?.[name]) > 0)) return;
    v[name] = null;
    if (v.fieldUpdatedAt) delete v.fieldUpdatedAt[name];
    if (v.fieldSourceAt) delete v.fieldSourceAt[name];
    if (v.errors) delete v.errors[name];
  }
  // Punkte mit pollEveryMs (z. B. Netzanschluss-Grenze 2714) nur so oft lesen.
  const lastPointPollAt = {};
  // E5: SunSpec-Skalenfaktoren je Poll-Takt höchstens einmal je Register lesen (pollMeter legt ihn je Takt neu an).
  let cycleSfCache = new Map();
  // Bereiche, in denen das Gerät keinen gemeinsamen Wert+SF-Block liefert (lückenhafte Karte) — je Poller gemerkt.
  const sfBlockUnsupported = new Set();
  // Konfigurierte Punkte, deren Wert gerade unbekannt ist, weil DVhub ihn bewusst geleert hat: unbekannte Richtung (E8)
  // oder ausgeblendet (E10). Leer sähen sie aus wie ein nie belegter optionaler Kanal (z. B. ein AC-PV-Kanal ohne
  // MQTT-Topic) — die Hauslast-Bilanz und der Live-Schnappschuss müssen sie aber als Ausfall sehen (Codex e7a80f44).
  // Bleibt über Takte (pollEveryMs), bis der Punkt wieder einen Wert liefert oder abgeschaltet ist; gespiegelt in
  // state.victron.unknownFields (nur solange nicht leer).
  const unknownPoints = new Set();
  // Ergebnis (E6, für die Hauslast-Ableitung): true = in diesem Takt ein Wert gelesen, false = kein Wert in diesem
  // Takt (aus, unaufgelöst, Lesefehler, „nicht verfügbar“), undefined = wegen pollEveryMs nicht abgefragt.
  async function pollPoint(name, conf) {
    // E10: Kennungsprobe passt nicht und das Profil nennt diesen Wert → leer statt womöglich falsch, und am fremden
    // Gerät nicht lesen. Gilt für gelesene und abgeleitete Punkte (z. B. Hauslast aus der Energiebilanz, deren
    // Ableitung unten dann ebenfalls aussetzt). Der Grund steht im Lesefehler, die volle Meldung in
    // state.victron.identityProbe.
    const hiddenBy = conf?.enabled || conf?.derive ? identityHiddenReason(name) : null;
    if (hiddenBy) {
      const v = state.victron;
      v[name] = null;
      (v.errors ??= {})[name] = hiddenBy;
      if (v.fieldUpdatedAt) delete v.fieldUpdatedAt[name];
      if (v.fieldSourceAt) delete v.fieldSourceAt[name];
      unknownPoints.add(name);
      // Der verworfene Wert zählt nicht als Lesung: nach bestandener Probe sofort neu lesen, nicht erst nach Ablauf
      // von pollEveryMs (Codex e20a456e).
      delete lastPointPollAt[name];
      return false;
    }
    if (!conf?.enabled) {
      unknownPoints.delete(name);
      // Abgeschaltet ohne gehaltenen Wert: ein alter Lesefehler gilt nicht mehr —
      // er machte sonst jede Live-Probe veraltet (telemetry-runtime
      // liveSnapshotStale, Codex 4e636a56). Mit gehaltenem Wert bleibt er, bis ein
      // frischer Wert kommt (z. B. Akku über M160, Codex 22b1fb66); PV-Werte
      // räumt dropDisabledPvPoint samt Fehler ab.
      if (state.victron.errors && state.victron[name] == null) delete state.victron.errors[name];
      dropDisabledPvPoint(name, conf);
      return false;
    }
    const every = Number(conf.pollEveryMs);
    if (every > 0) {
      // Takt monoton (A24): nach einem Rücksprung der Systemzeit blieb der Punkt (z. B. Netzanschluss-Grenze 2714) sonst
      // um die Sprungweite ungelesen.
      const t = monoNow();
      if (lastPointPollAt[name] != null && t - lastPointPollAt[name] < every) return undefined;
      lastPointPollAt[name] = t;
    }
    // SunSpec-deklarierte Punkte warten auf den Geräte-Scan (ensureSunspecResolved)
    // — vor der Auflösung wäre die Adresse null (Lesen von Register-Müll).
    if (conf.sunspec && conf.address == null) return false;
    try {
      let sourceAt = null;
      let sourceMono = null;
      if (transport.type === 'mqtt') {
        const result = await transport.readPoint(name);
        state.victron[name] = result.mqttValue;
        sourceAt = Number(result?.ts);
        sourceMono = Number.isFinite(result?.monoTs) ? result.monoTs : null;
      } else {
        // Lese-Engine (18.11.2026): ein Lesepunkt kann mehrere Register lesen (combine E4, split E9, Skalenfaktor
        // E5). Ohne diese Schlüssel genau ein mbRequest(conf) wie bisher.
        state.victron[name] = await readPointValue(conf, (c, o) => transport.mbRequest(c, o), { sfCache: cycleSfCache, sfBlockUnsupported });
      }
      delete state.victron.errors[name];
      unknownPoints.delete(name);
      const _now = Date.now();
      state.victron.updatedAt = _now;
      // T-0075: per-Feld Timestamp des letzten ERFOLGS (NUR Erfolgs-Zweig).
      // updatedAt allein ist "letzter Versuch" (auch im catch gesetzt) und taugt
      // NICHT als Frische-Mass — ein eingefrorener SoC nach Comms-Ausfall behielte
      // seinen Wert. fieldUpdatedAt reflektiert echte Aktualitaet je Feld.
      (state.victron.fieldUpdatedAt ??= {})[name] = _now;
      stampMono(state.victron.fieldUpdatedAt, name);
      // MQTT liefert aus dem Cache: der Abfrage-Stempel oben ist „jetzt“, der
      // Wert kann bis staleMaxAgeMs alt sein (0 = ohne Grenze). Die Empfangszeit
      // des Werts steht daneben — der Netzstrom-Zähler bucht mit altem Wert nicht
      // ab (grid-share.js, Gegenprüfung Release 1.0.9). Modbus: Wert = Abfrage.
      // Auch die Bestätigung „nach dem Schreiben“ der Einspeisung aus Akku 2
      // (multi-gx/floor-handoff.js) nimmt die Empfangszeit, sonst den Poll.
      // A24: die Empfangszeit monoton vom MQTT-Eingang (monoTs), nie die Abfrage — sonst wirkte ein Wert aus dem Cache
      // nach dem Schreiben „neu“. Ohne monoTs (fremder Transport) keine Marke: Verbraucher bleiben bei der Wanduhr.
      if (sourceAt > 0) {
        (state.victron.fieldSourceAt ??= {})[name] = sourceAt;
        if (sourceMono != null) stampMono(state.victron.fieldSourceAt, name, { at: sourceMono });
        else clearMonoStamp(state.victron.fieldSourceAt, name);
      } else if (state.victron.fieldSourceAt) delete state.victron.fieldSourceAt[name];
      return state.victron[name] != null;
    } catch (e) {
      state.victron.errors[name] = e.message;
      state.victron.updatedAt = Date.now();
      // E8: das Gerät hat geantwortet, der Wert ist aber nicht deutbar (unbekannte Richtung) — leer statt des
      // gehaltenen Altwerts, dessen Vorzeichen inzwischen falsch sein kann. Andere Lesefehler halten wie bisher.
      if (e?.valueUnknown === true) {
        state.victron[name] = null;
        unknownPoints.add(name);
      }
      return false;
    }
  }

  // --- buildDvControlReadbackPollConfig ---
  function buildDvControlReadbackPollConfig(conf, victronConf) {
    const address = Number(conf?.address);
    if (!conf?.enabled || !Number.isFinite(address) || address <= 0) return null;
    return {
      enabled: true,
      fc: 3,
      address,
      quantity: 1,
      signed: false,
      scale: 1,
      offset: 0,
      host: conf.host || victronConf?.host,
      port: conf.port || victronConf?.port,
      unitId: conf.unitId ?? victronConf?.unitId,
      timeoutMs: conf.timeoutMs || victronConf?.timeoutMs
    };
  }

  // --- buildDvControlReadbackPolls ---
  function buildDvControlReadbackPolls(cfg) {
    return [
      ['feedExcessDcPv', buildDvControlReadbackPollConfig(cfg?.dvControl?.feedExcessDcPv, cfg?.victron)],
      ['dontFeedExcessAcPv', buildDvControlReadbackPollConfig(cfg?.dvControl?.dontFeedExcessAcPv, cfg?.victron)]
    ].filter(([, conf]) => !!conf);
  }

  // --- pollDvControlReadback ---
  async function pollDvControlReadback(name, conf) {
    if (!conf?.enabled) return;
    if (transport.type !== 'modbus' && transport.type !== 'mqtt') return;
    try {
      if (transport.type === 'mqtt') {
        // T-MQTT-READBACK (2026-07-25): die Read-Topics für feedExcessDcPv /
        // dontFeedExcessAcPv existieren im Venus-Mapping längst (T-VERIFY) — nur
        // dieser Pfad war noch hart auf Modbus verriegelt, sodass auf MQTT die
        // Rücklesung der DV-Steuerpunkte fehlte (Voraussetzung für einen
        // vollständigen Umzug auf MQTT).
        const result = await transport.readPoint(name);
        state.victron[name] = result.mqttValue;
      } else {
        const regs = await transport.mbRequest(conf);
        state.victron[name] = pointFromRegs(regs, conf);
      }
      delete state.victron.errors[name];
      const _now = Date.now();
      state.victron.updatedAt = _now;
      // T-0075: per-field success timestamp (success branch only), mirroring
      // pollPoint — real freshness for the dv-control readback fields too.
      (state.victron.fieldUpdatedAt ??= {})[name] = _now;
      stampMono(state.victron.fieldUpdatedAt, name);
    } catch (e) {
      state.victron.errors[name] = e.message;
      state.victron.updatedAt = Date.now();
    }
  }

  // --- Victron device-alarm polling (read-only DISPLAY feature) ---------------
  // Reads the VE.Bus + Battery/BMS alarm registers and surfaces active alarms as
  // state.victron.alarms → /api/status.victronAlarms → sticky GUI banner.
  //
  // DECOUPLED from the ~1 Hz control poll: throttled to victron.alarms.pollIntervalMs
  // (~30 s) so device alarms (minute-scale) don't add 1 Hz Modbus load on two
  // extra unit-ids. ISOLATED: a fully self-contained try/catch — an alarm-read
  // failure must NEVER touch state.meter / the control-telemetry path. Runs INSIDE
  // the serial pollMeter runner (after the energy Promise.all) so there is no real
  // socket concurrency: the transport's send-queue pulls control + alarm reads
  // one at a time, tid-matched (see transport-modbus.js send()/_next).
  let lastAlarmPollMs = 0;
  // T-ALARM-POLL-V2 (2026-07-22): adaptive cadence. The VE.Bus/BMS unit reads
  // go through the GX's single-threaded dbus-modbustcp — on a busy Venus they
  // can stall it and starve the CONTROL path (root cause of the 12.07.+ Modbus
  // burst regression on the operator install). Alarm banners are minute-scale
  // information, so they must always yield:
  //   • latency guard  — a slow cycle doubles the effective interval (cap 15 min)
  //   • failure backoff — a failed cycle backs off exponentially (cap 60 min)
  //   • health gate    — no alarm reads at all while the control poll is erroring
  //   • recovery decay — healthy fast cycles shrink the interval back to base
  let alarmDynMs = 0; // dynamic add-on over the configured base interval

  // null/''/undefined/out-of-range → null (Number(null)===0 is finite, so an
  // explicit null/empty guard is required before the finite check).
  function alarmUnitIdOrNull(v) {
    if (v === null || v === undefined || v === '') return null;
    const n = Number(v);
    return Number.isInteger(n) && n >= 1 && n <= 255 ? n : null;
  }

  async function readAlarmBlock(victronConf, unitId, block) {
    if (unitId == null || !Number.isFinite(Number(unitId))) return null;
    try {
      const regs = await transport.mbRequest({
        host: victronConf.host,
        port: victronConf.port,
        unitId: Number(unitId),
        fc: 4,
        address: block.start,
        quantity: block.count,
        timeoutMs: Number(victronConf?.alarms?.timeoutMs) || 1500
      });
      return Array.isArray(regs) ? regs : null;
    } catch {
      return null; // read failure → treated as a failed cycle by the caller
    }
  }

  async function pollVictronAlarms(cfg) {
    try {
      const aCfg = cfg?.victron?.alarms;
      if (!aCfg || aCfg.enabled === false) return;
      if (transport.type === 'mqtt') {
        // T-MQTT-ALARMS (2026-07-25): über MQTT gibt es keine Blockreads, aber die
        // Alarm-dbus-Pfade kommen ohnehin gepusht (Transport abonniert sie). Kein
        // Throttle nötig — es entsteht keine zusätzliche Geräte-Last. Kein
        // Rückfall auf „alles in Ordnung": ohne frische Werte bleibt das Banner
        // ohne Zeitstempel und die Leseseite degradiert es zu „veraltet".
        const values = transport.getAlarmValues?.();
        const prevActive = state.victron.alarms?.active || [];
        if (!values) {
          state.victron.alarms = { ...(state.victron.alarms || { active: [] }), configured: true };
          return;
        }
        const nowMs = Date.now();
        const active = buildActiveAlarmsFromDbus(values, prevActive, nowMs);
        state.victron.alarms = { configured: true, active, updatedAt: new Date(nowMs).toISOString() };
        return;
      }
      if (transport.type !== 'modbus') return;
      const vebusUnitId = alarmUnitIdOrNull(aCfg.vebusUnitId);
      const batteryUnitId = alarmUnitIdOrNull(aCfg.batteryUnitId);
      if (vebusUnitId == null && batteryUnitId == null) {
        // no unit-ids configured → mark not-configured so the read-side shows no
        // banner (absence of banner ≠ a trusted "all OK").
        const prev = state.victron.alarms;
        state.victron.alarms = { configured: false, active: [], updatedAt: prev?.updatedAt || null };
        return;
      }
      // T-ALARM-POLL-V2: base interval min 60 s (alarms are banners, not control),
      // effective interval = base + adaptive add-on from past slowness/failures.
      const baseMs = Math.max(60000, Number(aCfg.pollIntervalMs) || 120000);
      const intervalMs = baseMs + alarmDynMs;
      const now = Date.now();
      if (now - lastAlarmPollMs < intervalMs) return; // throttle (decouple from 1 Hz)
      // Health gate: while the control-telemetry poll is failing, the GX Modbus
      // service is already struggling — adding unit-block reads makes it worse.
      // Count the window as served so the next attempt is a full interval away.
      if (Number(state.meter?.consecutiveErrors) > 0) { lastAlarmPollMs = now; return; }
      lastAlarmPollMs = now;

      // Sequential (not Promise.all): one unit-block in flight at a time keeps
      // the burst on the GX as small as possible.
      const cycleT0 = Date.now();
      const vebus = vebusUnitId == null ? null : await readAlarmBlock(cfg.victron, vebusUnitId, VEBUS_BLOCK);
      const battery = batteryUnitId == null ? null : await readAlarmBlock(cfg.victron, batteryUnitId, BATTERY_BLOCK);
      const cycleMs = Date.now() - cycleT0;
      // a CONFIGURED unit returning null = read failure this cycle. Keep the
      // last-known active list but do NOT bump updatedAt → the read-side flags it
      // stale and degrades the banner (no stale "all clear" masquerade).
      const failed = (vebusUnitId != null && vebus == null) || (batteryUnitId != null && battery == null);
      if (failed) {
        // T-ALARM-POLL-V2 failure backoff: exponential, floor 5 min over base,
        // cap 60 min. One log line per escalation step (no 30-s spam).
        const nextDyn = Math.min(3600000, Math.max(300000, alarmDynMs * 2 || 300000));
        if (nextDyn !== alarmDynMs) {
          try { pushLog('victron_alarm_poll_backoff', { cycleMs, nextIntervalMs: baseMs + nextDyn }); } catch { /* never throw */ }
        }
        alarmDynMs = nextDyn;
        state.victron.alarms = { ...(state.victron.alarms || { active: [] }), configured: true };
        return;
      }
      // T-ALARM-POLL-V2 latency guard + recovery decay: a slow-but-successful
      // cycle (>1.5 s for both blocks) doubles the add-on (cap 15 min); a fast
      // healthy cycle decays it by 25 % back toward the base interval.
      if (cycleMs > 1500) {
        alarmDynMs = Math.min(900000, Math.max(60000, alarmDynMs * 2 || 60000));
      } else {
        alarmDynMs = alarmDynMs > 1000 ? Math.round(alarmDynMs * 0.75) : 0;
      }
      const prevActive = state.victron.alarms?.active || [];
      const active = buildActiveAlarms({ vebus, battery }, prevActive, now);
      state.victron.alarms = { configured: true, active, updatedAt: new Date(now).toISOString() };
    } catch (e) {
      // alarm polling must NEVER disturb the control/telemetry path
      try { pushLog('victron_alarm_poll_error', { error: e?.message }); } catch { /* never throw */ }
    }
  }

  // --- updateEnergyIntegrals: accumulate import/export Wh and cost/revenue ---
  function updateEnergyIntegrals(nowMs, totalW) {
    const cfg = getCfg();
    const day = berlinDateString(new Date(nowMs), cfg.epex.timezone);
    if (state.energy.day !== day) {
      if (state.energy.day) {
        pushLog('energy_day_end', {
          day: state.energy.day,
          importKwh: Number((state.energy.importWh / 1000).toFixed(4)),
          exportKwh: Number((state.energy.exportWh / 1000).toFixed(4)),
          costEur: Number(state.energy.costEur.toFixed(4)),
          revenueEur: Number(state.energy.revenueEur.toFixed(4))
        });
      }
      state.energy.day = day;
      state.energy.importWh = 0;
      state.energy.exportWh = 0;
      state.energy.costEur = 0;
      state.energy.revenueEur = 0;
      state.energy.lastTs = nowMs;
      persistEnergy();
      return;
    }
    if (!state.energy.lastTs) {
      state.energy.lastTs = nowMs;
      return;
    }
    const dtH = Math.max(0, (nowMs - state.energy.lastTs) / 3600000);
    state.energy.lastTs = nowMs;
    if (dtH <= 0) return;

    const dir = gridDirection(totalW, cfg.gridPositiveMeans);
    const pAbs = Math.abs(Number(totalW) || 0);
    const importW = dir.mode === 'grid_import' ? pAbs : 0;
    const exportW = dir.mode === 'feed_in' ? pAbs : 0;
    state.energy.importWh += importW * dtH;
    state.energy.exportWh += exportW * dtH;

    const currentEpex = ctx.epexNowNext()?.current;
    const epexCtKwh = Number(currentEpex?.ct_kwh ?? 0);

    // Import cost: use the user's configured electricity price (Bezugspreis),
    // not the raw EPEX price. resolveUserImportPriceCtKwhForSlot handles fixed,
    // dynamic and Paragraph 14a Module 3 — and the pricing period valid at this
    // moment (userEnergyPricing.periods, same as the history; 2026-10-14).
    const importSlot = { ts: nowMs, ct_kwh: epexCtKwh };
    const importCtKwh = resolveUserImportPriceCtKwhForSlot(importSlot, cfg.userEnergyPricing || {}, { timeZone: cfg.schedule?.timezone }) ?? epexCtKwh;
    state.energy.costEur += (importW / 1000) * dtH * (importCtKwh / 100);

    // Export revenue: EPEX price is the actual feed-in compensation
    state.energy.revenueEur += (exportW / 1000) * dtH * (epexCtKwh / 100);
  }

  // --- SunSpec-Scan (B-1112): löst sunspec-deklarierte Punkte lazy auf ---
  // Vendor-Profile (z. B. hersteller/fronius.json) deklarieren Punkte als
  // sunspec:{model, offset} statt fester Adressen (float- vs. int+SF-Layout
  // verschiebt die Modell-Basen). Läuft im Poll-Loop statt als Boot-Hook:
  // nach jedem Config-Apply ersetzt server.js das cfg-Objekt (die aufgelösten
  // Adressen sind dann weg) — der needs-Check hier erkennt das und scannt neu.
  // Erfolg mutiert die EFFEKTIVE Config in-place; Schreibpfad (schedule-eval)
  // sieht dieselbe Referenz. Fehler → Backoff, Punkte bleiben schlafend
  // (pollPoint/applyControlTarget überspringen unaufgelöste sunspec-Punkte).
  // E11 (18.11.2026): gescannt wird je Verbindung (host/port/unitId). Ein SunSpec-LESEpunkt wird auf genau der
  // Verbindung gescannt, von der er gelesen wird — seine effektive host/port/unitId, Standard victron.*
  // (applyVictronDefaults). SMA: SunSpec auf Unit 126 neben den eigenen Registern auf Unit 3; LG: Port 6502.
  // Schreibziele (controlWrite) scannen wie bisher auf victron.* — der Schreibpfad bleibt unverändert. Neuversuch
  // je Verbindung frühestens nach 60 s; eine Verbindung ohne SunSpec hält die anderen nicht auf.
  const sunspecRetryAt = new Map();
  // Drossel für m160_battery-Derive-Diagnose (1×/5 min statt jeden Zyklus).
  let m160DeriveLogAt = 0;
  // E5: SunSpec-relativer Skalenfaktor `sunspec.sfOffset` → absolute `sfAddress` im selben Modell (Modellbasis +
  // sfOffset). Nur Lesepunkte; Schreibziele bleiben unverändert. Ein sfOffset außerhalb des gescannten Modells
  // (0 ≤ sfOffset < Modelllänge, Codex 2d7097cd: sonst las er z. B. die Endmarke 0xFFFF als SF −1) oder ein
  // ungültiger wird zum Lesefehler des Punkts, nie zu einem Wert mit falschem Skalenfaktor.
  function withSunspecScaleFactor(conf, scan) {
    const sfOffset = conf?.sunspec?.sfOffset;
    if (conf?.address == null || sfOffset == null) return conf;
    const { model, instance } = conf.sunspec;
    const entry = scan?.byId?.get(Number(model))?.[Number(instance) || 0];
    const inModel = typeof sfOffset === 'number' && Number.isInteger(sfOffset) && entry
      && sfOffset >= 0 && sfOffset < Number(entry.length);
    const sfAddress = inModel ? entry.address + sfOffset
      : `sunspec.sfOffset ${sfOffset} (außerhalb von Modell ${model}, Länge ${entry?.length ?? '?'})`;
    return { ...conf, sfAddress };
  }
  const sunspecEndpointOf = (conf, v) => ({
    host: conf?.host ?? v.host,
    port: conf?.port ?? v.port,
    unitId: conf?.unitId ?? v.unitId,
    timeoutMs: conf?.timeoutMs ?? v.timeoutMs,
  });
  const sunspecEndpointKey = (e) => `${e.host ?? ''}|${e.port ?? ''}|${e.unitId ?? ''}`;
  // Einträge, die noch auf die Auflösung warten: { holder, key, label, ep, read }.
  function collectSunspecSlots(cfg) {
    const v = cfg.victron || {};
    const slots = [];
    for (const [name, conf] of Object.entries(cfg.points || {})) {
      if (awaitsSunspec(conf)) slots.push({ holder: cfg.points, key: name, label: name, ep: sunspecEndpointOf(conf, v), read: true });
    }
    for (const [name, conf] of Object.entries(cfg.controlWrite || {})) {
      if (awaitsSunspec(conf)) slots.push({ holder: cfg.controlWrite, key: name, label: name, ep: sunspecEndpointOf(null, v), read: false });
    }
    // E3c: SunSpec-Zähler (meter.sunspec) und seine Phasen — gescannt auf der Verbindung des Zählers bzw. der Phase.
    const m = cfg.meter;
    if (m && typeof m === 'object' && !Array.isArray(m)) {
      if (awaitsSunspec(m)) slots.push({ holder: cfg, key: 'meter', label: 'meter', ep: sunspecEndpointOf(m, v), read: true });
      if (Array.isArray(m.phases)) {
        m.phases.forEach((ph, i) => {
          if (awaitsSunspec(ph)) {
            slots.push({ holder: m.phases, key: i, label: `meter.phases.${i}`, ep: sunspecEndpointOf(meterPhaseConf(m, ph), v), read: true });
          }
        });
      }
    }
    return slots;
  }
  async function ensureSunspecResolved(cfg) {
    const slots = collectSunspecSlots(cfg);
    if (!slots.length) return;
    const v = cfg.victron || {};
    const victronKey = sunspecEndpointKey(sunspecEndpointOf(null, v));
    const groups = new Map();
    for (const slot of slots) {
      const key = sunspecEndpointKey(slot.ep);
      if (!groups.has(key)) groups.set(key, { ep: { ...slot.ep }, slots: [] });
      const group = groups.get(key);
      group.slots.push(slot);
      // Timeout der Gruppe = der längste ihrer Einträge (Codex d5b3655d): ein Lesepunkt mit kurzem Timeout darf den
      // Scan für ein Schreibziel mit dem victron-Timeout an derselben Verbindung nicht scheitern lassen.
      const t = Number(slot.ep.timeoutMs);
      if (Number.isFinite(t) && t > 0 && !(Number(group.ep.timeoutMs) >= t)) group.ep.timeoutMs = t;
    }
    // m160_battery liest die M160-Modellbasis aus dem Scan auf victron.* (Codex d5b3655d). Läuft eine Scan-Runde,
    // gehört victron.* dazu, auch wenn dort gerade nichts aufzulösen ist — wie vor E11, als jeder Scan dort lief.
    if (cfg.points?.batteryPowerW?.derive === 'm160_battery' && !groups.has(victronKey)) {
      groups.set(victronKey, { ep: sunspecEndpointOf(null, v), slots: [] });
    }
    const now = monoNow(); // A26: Wiederholtakt der SunSpec-Suche monoton
    for (const [key, group] of groups) {
      if (sunspecRetryAt.has(key) && now < sunspecRetryAt.get(key)) continue;
      sunspecRetryAt.set(key, now + 60000);
      const { ep } = group;
      // Der Standardfall (victron.*) loggt wie bisher; eine abweichende Verbindung nennt Unit und Port.
      const where = key === victronKey ? {} : { unitId: ep.unitId, port: ep.port };
      try {
        const scan = await scanSunspecModels((address, quantity) => transport.mbRequest({
          fc: 3, host: ep.host, port: ep.port, unitId: ep.unitId, timeoutMs: ep.timeoutMs, address, quantity
        }));
        const allMissing = [];
        for (const slot of group.slots) {
          const { resolved, missing } = resolveSunspecAddresses({ [slot.label]: slot.holder[slot.key] }, scan);
          const conf = resolved[slot.label];
          slot.holder[slot.key] = slot.read ? withSunspecScaleFactor(conf, scan) : conf;
          allMissing.push(...missing);
        }
        // M160-Modellbasis für den m160_battery-Derive merken: der liest den
        // Block zur LAUFZEIT inkl. DCW_SF auf victron.* — eine statisch aufgelöste
        // Punkt-Adresse allein reicht dafür nicht.
        if (key === victronKey) (state.ctrl ??= {})._sunspecM160 = scan.byId.get(160)?.[0] || null;
        pushLog('sunspec_scan_ok', {
          ...where,
          base: scan.base,
          models: scan.models.map((m) => m.id),
          missing: allMissing
        });
      } catch (e) {
        pushLog('sunspec_scan_error', { ...where, error: e.message }, 'warn');
      }
    }
  }

  // --- Kennungsprobe (E10, 19.11.2026) ---------------------------------------
  // Profil `victron.identityProbe` (services/inverter/identity-probe.js): antwortet an der Anlagen-Verbindung das
  // Gerät, für das die Registerkarte gilt? Läuft vor den Werten eines Takts, sonst nur je everyMs (Standard 10 min)
  // bzw. nach „passt nicht“/„nicht lesbar“ alle 60 s; nach einem Wechsel von Adresse oder Probe-Block sofort.
  // Ergebnis in state.victron.identityProbe (Status/Hinweisleiste, IPC-Schnappschuss), ein Log je Statuswechsel.
  // „passt nicht“ blendet die Werte aus hideOnMismatch aus (identityHiddenReason). Ein nicht lesbarer Nachtest ändert
  // ein festgestelltes Ergebnis nicht (eine Zeitüberschreitung macht ein fremdes Gerät nicht zum richtigen und
  // umgekehrt). Nur Lesen: das Schreibtor (schedule-eval deviceWriteGate) sieht diesen Zustand nicht.
  let identityKey = null;
  let identityNextAt = 0;
  async function ensureIdentityProbed(cfg) {
    try {
      const raw = cfg?.victron?.identityProbe;
      if (raw == null || transport.type !== 'modbus') {
        if (state.victron.identityProbe) delete state.victron.identityProbe;
        identityKey = null;
        return;
      }
      const v = cfg.victron;
      const key = JSON.stringify([v.host ?? null, v.port ?? null, v.unitId ?? null, raw]);
      if (key !== identityKey) {
        identityKey = key;
        identityNextAt = 0;
        delete state.victron.identityProbe;
      }
      const now = Date.now();
      if (now < identityNextAt) return;
      const prev = state.victron.identityProbe;
      let result;
      try {
        const probe = normalizeIdentityProbe(raw);
        result = await runIdentityProbe(probe, (req) => transport.mbRequest({
          host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs, ...req,
        }));
        identityNextAt = now + (result.status === 'ok' ? probe.everyMs : IDENTITY_PROBE_RETRY_MS);
      } catch (e) {
        result = {
          status: 'invalid', hidden: [], checks: [],
          text: `Kennungsprobe im Herstellerprofil ungültig: ${e?.message || e} — Werte werden ungeprüft angezeigt.`,
        };
        identityNextAt = now + IDENTITY_PROBE_RETRY_MS;
      }
      if (result.status === 'unreadable' && (prev?.status === 'ok' || prev?.status === 'mismatch')) {
        state.victron.identityProbe = { ...prev, recheckError: result.text, recheckFailedAt: now };
        return;
      }
      state.victron.identityProbe = { ...result, checkedAt: now };
      if (prev?.status !== result.status) {
        pushLog(`identity_probe_${result.status}`, {
          text: result.text,
          hidden: result.hidden,
          checks: result.checks.map((c) => ({ label: c.label, address: c.address, value: c.value, ok: c.ok, ...(c.error ? { error: c.error } : {}) })),
        }, result.status === 'ok' ? undefined : 'warn');
      }
    } catch (e) {
      // Die Probe darf den Poll-Takt nie abbrechen.
      try { pushLog('identity_probe_error', { error: e?.message || String(e) }, 'warn'); } catch { /* nie werfen */ }
    }
  }
  function identityHiddenReason(name) {
    const p = state.victron?.identityProbe;
    if (p?.status !== 'mismatch' || !Array.isArray(p.hidden) || !p.hidden.includes(name)) return null;
    return 'Kennungsprobe passt nicht — Wert ausgeblendet statt womöglich falsch (Hinweis im Status)';
  }

  // --- Geräteerkennung (Sungrow, T-0422) -----------------------------------
  // Profil mit identify.kind 'sungrow': Typcode, Seriennummer, BDC-Nennleistung
  // einmal lesen (state.victron.device), bei Fehlschlag alle 60 s neu; die
  // Tageswerte/Zustand (ein FC-4-Block) alle identify.infoEveryMs (Standard 5 min).
  // Schreiben (Sequenzen, EMS) geht erst, wenn das Gerät als Sungrow-Hybrid
  // erkannt ist — ein String-WR (SG) oder ein fremdes Gerät bekommt keinen Write.
  // --- Geräteerkennung über ein Kennungsregister (04.12.2026, Beta-Hersteller mit Abregelung) ---------------------
  // identify: { kind: 'register', requiredForWrites, fc, address, quantity?, accept?: [Zahlen], asciiPrefix?: Text }.
  // Ein Wert aus `accept` (erstes Register) bzw. ein ASCII-Text, der mit `asciiPrefix` beginnt (High-Byte zuerst),
  // heißt „richtiges Gerät“. Sonst schreibt DVhub nichts (deviceWriteGate, schedule-eval.js) — z. B. ein Deye LP1
  // hinter dem HP3-Profil, wo dieselbe Adresse etwas anderes bedeutet. Fehlschlag: alle 60 s neu.
  let regIdentifyRetryAt = 0;
  async function ensureRegisterIdentified(cfg) {
    const v = cfg.victron || {};
    const idc = cfg.identify || {};
    const endpointKey = endpointKeyOf(v);
    const identifyKey = registerIdentifyKey(cfg);
    const dev = state.victron.device;
    const same = dev && dev.endpointKey === endpointKey && dev.kind === 'register' && dev.identifyKey === identifyKey;
    // Gleiche Kennung: fertig — außer die Plausibilitätsprüfung war noch nicht erfüllt (retry), dann neu lesen.
    if (same && !(dev.supported === false && dev.retry === true)) return;
    if (dev && !same) { delete state.victron.device; regIdentifyRetryAt = 0; }
    const nowMono = monoNow();
    if (nowMono < regIdentifyRetryAt) return;
    regIdentifyRetryAt = nowMono + 60000;
    const quantity = identifyQuantity(idc);
    try {
      const regs = await transport.mbRequest({
        fc: Number(idc.fc) === 4 ? 4 : 3, host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs,
        address: Number(idc.address), quantity,
      });
      const r = evaluateIdentify(idc, regs);
      const shown = r.idText != null ? JSON.stringify(r.idText) : `0x${r.idRaw != null ? r.idRaw.toString(16) : '?'}`;
      // „Noch nicht plausibel“ nur einmal melden, nicht bei jedem Neulesen.
      const warnedBefore = same && dev.retry === true;
      state.victron.device = {
        vendor: cfg.manufacturer || 'unknown', kind: 'register', supported: r.supported, retry: r.supported ? false : r.retry,
        endpointKey, identifyKey, identifiedAt: Date.now(), idRaw: r.idRaw, idText: r.idText,
      };
      if (!r.supported && warnedBefore) return;
      pushLog(r.supported ? 'inverter_identified' : 'inverter_not_supported', {
        vendor: cfg.manufacturer || null, address: idc.address, raw: r.idRaw, retry: r.supported ? undefined : r.retry,
        text: r.supported
          ? `${cfg.manufacturer}: Gerät erkannt (Kennung ${shown}) — Abregelung freigegeben`
          : r.retry
            ? `${cfg.manufacturer}: Prüfwert noch nicht plausibel (${shown}) — DVhub liest, schreibt aber nichts und prüft jede Minute neu`
            : `${cfg.manufacturer}: Kennung passt nicht zum Profil (${shown}) — DVhub liest, schreibt aber nichts`,
      }, r.supported ? undefined : 'warn');
    } catch (e) {
      pushLog('inverter_identify_error', { vendor: cfg.manufacturer || null, error: e.message }, 'warn');
    }
  }

  let identifyRetryAt = 0;
  let identifyInfoAt = null;
  let bdcRetryAt = 0;
  // Block-Fähigkeit der FC-3-Gerätegrenzen je Verbindung (N3, Feld 15.11.): wirft der WR auf einen Block eine
  // Modbus-Ausnahme (illegale Adresse), dauerhaft auf Einzellesen zurückfallen und das je Verbindung merken.
  const blockCaps = { limits: true, soc: true };
  async function ensureDeviceIdentified(cfg) {
    const kind = cfg?.identify?.kind;
    if (kind === 'register' && transport.type === 'modbus') return ensureRegisterIdentified(cfg);
    if (kind !== 'sungrow' || transport.type !== 'modbus') {
      if (state.victron.device) delete state.victron.device;
      return;
    }
    const v = cfg.victron || {};
    const endpointKey = endpointKeyOf(v);
    const read = ({ fc, address, quantity }) => transport.mbRequest({
      fc, host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs, address, quantity
    });
    const now = Date.now();
    const nowMono = monoNow(); // A26: Wiederholtakte (Kennung, BDC, Info) monoton; identifiedAt/infoAt bleiben Systemzeit
    let dev = state.victron.device;
    // Erkennung eines Kennungsregister-Profils gilt nicht für Sungrow (Profilwechsel bei gleicher Adresse).
    if (dev && dev.kind === 'register') { delete state.victron.device; dev = null; }
    if (dev && dev.endpointKey !== endpointKey) {
      delete state.victron.device;
      dev = null;
      identifyRetryAt = 0;
      identifyInfoAt = null;
      bdcRetryAt = 0;
      blockCaps.limits = true;
      blockCaps.soc = true;
    }
    if (!dev) {
      if (nowMono < identifyRetryAt) return;
      identifyRetryAt = nowMono + 60000;
      try {
        const id = await identifySungrow(read);
        dev = { ...id, endpointKey, identifiedAt: now };
        state.victron.device = dev;
        pushLog(id.supported ? 'inverter_identified' : 'inverter_not_supported', {
          vendor: 'sungrow', typeCode: id.typeCodeHex, model: id.model, serial: id.serial,
          nominalW: id.nominalW, bdcRatedW: id.bdcRatedW,
          text: id.supported
            ? `Sungrow ${id.model} erkannt (Beta)`
            : `Sungrow-Typcode ${id.typeCodeHex ?? '?'} ist kein unterstützter Hybrid-Wechselrichter — DVhub liest, steuert aber nicht`
        }, id.supported ? undefined : 'warn');
      } catch (e) {
        pushLog('inverter_identify_error', { vendor: 'sungrow', error: e.message }, 'warn');
        return;
      }
    }
    // BDC-Nennleistung ist die Obergrenze der Akku-Vorgabe: fehlt sie (Lesefehler bei der
    // Erkennung), alle 60 s nachlesen — bis dahin gibt es keinen Zwangsbetrieb (Codex b8aa8e70).
    if (dev.supported && dev.bdcRatedW == null && nowMono >= bdcRetryAt) {
      bdcRetryAt = nowMono + 60000;
      try {
        const w = Number((await read({ fc: 4, address: wire(5628), quantity: 1 }))?.[0]);
        if (Number.isFinite(w) && w > 0 && w !== 0xffff) {
          state.victron.device = { ...state.victron.device, bdcRatedW: w * 100 };
          pushLog('inverter_bdc_rating_read', { vendor: 'sungrow', bdcRatedW: w * 100 });
        }
      } catch { /* nächster Versuch in 60 s */ }
    }
    const infoEveryMs = Math.max(30000, Number(cfg.identify.infoEveryMs) || 300000);
    if (identifyInfoAt != null && nowMono - identifyInfoAt < infoEveryMs) return;
    identifyInfoAt = nowMono;
    try {
      const info = decodeSungrowInfoBlock(await read({ fc: 4, address: wire(13000), quantity: 46 }));
      if (info) state.victron.device = { ...state.victron.device, info, infoAt: now };
    } catch { /* Zusatzanzeige — nächster Versuch nach infoEveryMs */ }
    // Gerätegrenzen des MASTERS (F1a, Christin 14./15.11.): gelesene Lade-/Entladegrenze (33047/33048, ×10 W) und
    // konfigurierte Kapazität (33049, ×10 Wh). Holding-Register, daher NUR im langsamen Info-Takt (nicht im
    // Sekundentakt, Note 6). Genau wie der Slave (sungrow-second.js), damit Anzeige UND Regelgrenzen je WR auf dem
    // echten Gerätewert stehen (begrenzt durch BDC) und nicht auf der BDC-Nennleistung hängen bleiben (Grenzen-
    // Vertauschung im Feld). 0 oder 0xFFFF (kein Wert) → null.
    // Als BLÖCKE lesen (N3, Feld 15.11.): statt fünf Einzel-Lesungen zwei FC-3-Blöcke — 33047+3 (Laden 33047 /
    // Entladen 33048 / Kapazität 33049) und 13057+4 (Max-SoC 13058 Offset 1, Min-SoC 13059 Offset 2). Block je
    // Verbindung einmal proben; bei Modbus-Ausnahme dauerhaft auf Einzellesen zurückfallen (per Verbindung gemerkt).
    // Transienter Fehler (Timeout/Reset) → KEIN Rückfall, nächster Info-Takt probt erneut. Nur im langsamen Info-Takt.
    const readFc3BlockOrSingle = async (startDoc, quantity, capName, docByOffset) => {
      const res = new Array(quantity).fill(null);
      if (blockCaps[capName]) {
        try {
          const b = await read({ fc: 3, address: wire(startDoc), quantity });
          if (!Array.isArray(b) || b.length < quantity) throw new Error('short block');
          for (let i = 0; i < quantity; i += 1) res[i] = Number(b[i]) & 0xffff;
          return res;
        } catch (e) {
          if (/modbus exception \d/i.test(String(e?.message))) blockCaps[capName] = false;
          else return res; // transient: dieser Takt null, nächster Info-Takt probt den Block erneut
        }
      }
      for (let i = 0; i < quantity; i += 1) {
        const doc = docByOffset[i];
        if (doc == null) continue;
        try { res[i] = Number((await read({ fc: 3, address: wire(doc), quantity: 1 }))?.[0]) & 0xffff; }
        catch { /* null */ }
      }
      return res;
    };
    const ten10 = (v) => (v == null || v === 0 || v === 0xffff ? null : v * 10);
    // 13058 Max-SoC (Lade-Grenze), 13059 Min-SoC (Entlade-Grenze). 0xFFFF → null; 0 ist ein gültiger Min-SoC.
    const socPct = (v) => (v == null || v === 0xffff ? null : Math.min(100, Math.max(0, v / 10)));
    const limits = await readFc3BlockOrSingle(33047, 3, 'limits', [33047, 33048, 33049]);
    const maxChargeWDevice = ten10(limits[0]);
    const maxDischargeWDevice = ten10(limits[1]);
    const batteryCapacityLimitWh = ten10(limits[2]);
    const socBlock = await readFc3BlockOrSingle(13057, 4, 'soc', [null, 13058, 13059, null]);
    const maxSocPctDevice = socPct(socBlock[1]);
    const minSocPctDevice = socPct(socBlock[2]);
    state.victron.device = { ...state.victron.device, maxChargeWDevice, maxDischargeWDevice, batteryCapacityLimitWh, maxSocPctDevice, minSocPctDevice, limitsAt: now };
  }

  // --- Zähler: Skala/Vorzeichen (E3a) und Zähler als Lesepunkt (E3b) ------
  // Faktor eines Zähler-Registersatzes: scale × sign (sign < 0: das Gerät meldet Einspeisung positiv). Ohne beide
  // genau 1 — die Layouts rechnen dann mit ihrem bisherigen Ausdruck (bitgleich für die ausgelieferten Profile).
  function meterFactor(m, label) {
    const k = Number(m?.scale ?? 1) * (m?.sign != null && Number(m.sign) < 0 ? -1 : 1);
    if (!Number.isFinite(k)) throw new Error(`${label}.scale ungültig (${m?.scale})`);
    return k;
  }
  // Rohwert × k → ganze Watt in der Ausgabe-Konvention (gridPositiveMeans). Mit Skala/Vorzeichen erst runden, dann
  // die Konvention: Bezug und Einspeisung sind in beiden Konventionen gleich groß.
  const scaledGridW = (x, k, sign) => (Math.round(x * k) * sign) || 0;
  // Phasen (`meter.phases`, je ein Lesepunkt) erben Verbindung, Typ, Skala, Vorzeichen und Skalenfaktor vom Zähler;
  // Adresse, sunspec, combine und split setzt jede Phase selbst — ebenso ein Richtungsregister (E8, `direction`): die
  // Richtung der Summe sagt nichts über die einzelne Phase.
  const METER_PHASE_INHERIT = ['fc', 'host', 'port', 'unitId', 'timeoutMs', 'readType', 'wordOrder', 'signed', 'notAvailableRaw', 'scale', 'sign', 'sfAddress'];
  function meterPhaseConf(m, phase) {
    if (!phase || typeof phase !== 'object' || Array.isArray(phase)) return null;
    const out = {};
    for (const k of METER_PHASE_INHERIT) if (m[k] !== undefined) out[k] = m[k];
    return Object.assign(out, phase);
  }
  // layout "point": Summe über denselben Decoder wie points.* (u16/s16/int32/uint32/float32, combine, split,
  // sfAddress). Phasen fehlen (null) oder stehen einzeln in `phases`. Eine Summe ohne Wert ist ein Lesefehler
  // (wie float32/int32); eine nicht lesbare Phase bleibt null, die Summe gilt.
  let meterPhaseErrorLogged = false;
  async function readMeterPoint(m) {
    assertReadableAddress(m, 'Zähler');
    const read = (c, o) => transport.mbRequest(c, o);
    const ctxRead = { sfCache: cycleSfCache, sfBlockUnsupported };
    const total = await readPointValue(m, read, ctxRead);
    if (total == null) throw new Error('Zähler meldet keinen Gesamtwert (Register nicht verfügbar)');
    // Codex 56274de8: NaN/±∞ (z. B. ungültige meter.scale) ist ein Zählerfehler, nie 0 W „ok“.
    if (!Number.isFinite(total)) throw new Error('Zählerwert ungültig (meter.scale/sign/offset prüfen)');
    const phases = [null, null, null];
    let phaseError = null;
    const list = Array.isArray(m.phases) ? m.phases.slice(0, 3) : [];
    for (let i = 0; i < list.length; i += 1) {
      const pc = meterPhaseConf(m, list[i]);
      if (!pc || awaitsSunspec(pc)) continue;
      try {
        assertReadableAddress(pc, `Zähler-Phase L${i + 1}`);
        const v = await readPointValue(pc, read, ctxRead);
        if (v != null && !Number.isFinite(v)) throw new Error('Phasenwert ungültig (scale/sign/offset prüfen)');
        phases[i] = v;
      } catch (e) {
        phaseError ??= `L${i + 1}: ${e?.message || e}`;
      }
    }
    if (phaseError && !meterPhaseErrorLogged) {
      pushLog('meter_phase_read_error', { error: phaseError, text: 'Zähler-Phase nicht lesbar — Phasenwert bleibt leer, die Summe gilt' }, 'warn');
    }
    meterPhaseErrorLogged = !!phaseError;
    return { total, l1: phases[0], l2: phases[1], l3: phases[2] };
  }

  // --- 32-bit-Zähler (meter.readType 'int32') ------------------------------
  const METER_PRIMARY_RETRY_MS = 3600_000;
  let meterFallbackSince = 0;
  function decodeInt32Words(words, le, notAvailable, signed = true) {
    const hi = le ? words[1] : words[0];
    const lo = le ? words[0] : words[1];
    let raw = ((Number(hi) & 0xffff) * 0x10000) + (Number(lo) & 0xffff);
    if (notAvailable.includes(raw)) return null;
    if (signed && raw > 0x7fffffff) raw -= 0x100000000;
    return raw;
  }
  async function readInt32Meter(m) {
    const le = isLowWordFirst(m.wordOrder);
    const factor = meterFactor(m, 'meter');
    const notAvailable = Array.isArray(m.notAvailableRaw) ? m.notAvailableRaw.map(Number) : [];
    const fb = m.fallback && typeof m.fallback === 'object' ? m.fallback : null;
    // Wiederholung des Hauptblocks monoton (A24): nach einem Rücksprung blieb der Zähler sonst um die Sprungweite auf dem
    // Ersatzregister (ohne Phasenwerte).
    const usePrimary = !fb || !meterFallbackSince || monoNow() - meterFallbackSince >= METER_PRIMARY_RETRY_MS;
    if (usePrimary) {
      let regs = null;
      try {
        regs = await transport.mbRequest({ ...m, quantity: 8 });
      } catch (e) {
        if (!(fb && /^modbus exception (1|2)\b/.test(String(e?.message)))) throw e;
      }
      if (regs) {
        if (!Array.isArray(regs) || regs.length < 8) {
          throw new Error(`modbus short response (${Array.isArray(regs) ? regs.length : 0} von 8 Registern)`);
        }
        const vals = [0, 2, 4, 6].map((i) => decodeInt32Words([regs[i], regs[i + 1]], le, notAvailable));
        const [t, a, b, c] = vals;
        const phasesOk = a != null && b != null && c != null;
        const total = t != null ? t : (phasesOk ? a + b + c : null);
        if (total != null) {
          if (meterFallbackSince) pushLog('meter_fallback_cleared', { address: m.address });
          meterFallbackSince = 0;
          return { total, l1: a, l2: b, l3: c, raw: regs, fallback: false, factor };
        }
        if (!fb) throw new Error('Zähler meldet keinen Gesamtwert (Register nicht verfügbar)');
      }
      if (!meterFallbackSince) {
        pushLog('meter_fallback_active', {
          address: m.address, fallbackAddress: fb.address,
          text: 'Zähler-Block ohne Werte (Firmware?) — Gesamtleistung kommt aus dem Ersatzregister, ohne Phasenwerte'
        }, 'warn');
      }
      meterFallbackSince = monoNow() || 1;
    }
    const fregs = await transport.mbRequest({ ...m, ...fb, quantity: 2 });
    if (!Array.isArray(fregs) || fregs.length < 2) {
      throw new Error(`modbus short response (${Array.isArray(fregs) ? fregs.length : 0} von 2 Registern)`);
    }
    const fle = isLowWordFirst(fb.wordOrder || m.wordOrder);
    const raw = decodeInt32Words(fregs, fle, notAvailable);
    if (raw == null) throw new Error('Zähler-Ersatzregister meldet keinen Wert');
    // Das Ersatzregister ist eine andere Größe mit eigener Umrechnung: fallback.scale/fallback.sign, nicht die des
    // Blocks (Sungrow 13009 Einspeiseleistung: scale −1).
    return { total: raw, l1: null, l2: null, l3: null, raw: fregs, fallback: true, factor: meterFactor(fb, 'meter.fallback') };
  }

  // Live-Betriebszustand des Masters (Aufgabe 2): der Info-Block (13000) wird nur alle 5 min gelesen — zu langsam,
  // um eine Notladung (runningState 0x4001) rechtzeitig zu erkennen. runningState (Doku 13000) ist ein Input-
  // Register (FC 4, RO) und darf häufig gelesen werden (anders als die RW-Holding-Register). Nur für einen
  // erkannten Sungrow-Hybrid über Modbus; best effort (ein Fehler lässt den letzten Wert stehen und meldet nichts).
  async function readMasterRunningState(cfg) {
    const d = state.victron?.device;
    if (cfg?.identify?.kind !== 'sungrow' || transport.type !== 'modbus' || !d || d.vendor !== 'sungrow') return;
    const v = cfg.victron || {};
    try {
      const rs = Number((await transport.mbRequest({ fc: 4, host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs, address: wire(13000), quantity: 1 }))?.[0]) & 0xffff;
      state.victron.runningState = rs;
      state.victron.runningStateText = runningStateText(rs);
      state.victron.emergencyCharge = isSungrowEmergencyCharge(rs);
    } catch { /* letzten Wert stehen lassen — nächster Takt */ }
  }

  // Bezug/Einspeisung (immer ≥ 0) aus dem Zählerstand in der Ausgabe-Konvention.
  function deriveGridFlows(cfg) {
    const gridW = state.meter.grid_total_w || 0;
    const posImport = cfg.gridPositiveMeans === 'grid_import';
    state.victron.gridImportW = Math.max(0, posImport ? gridW : -gridW);
    state.victron.gridExportW = Math.max(0, posImport ? -gridW : gridW);
  }

  // --- pollMeter: main polling function (meter + all Victron points) ---
  async function pollMeter() {
    const cfg = getCfg();
    cycleSfCache = new Map();
    // E10: Kennungsprobe vor dem ersten Wert des Takts (ohne Profilblock ein No-op, keine Anfrage).
    await ensureIdentityProbed(cfg);
    await ensureSunspecResolved(cfg);
    await ensureDeviceIdentified(cfg);
    await readMasterRunningState(cfg);
    // Plan 09-06 (D-06): wall-clock duration of the meter read — recorded into
    // dvhub_meter_poll_duration_seconds gauge on success, dvhub_meter_poll_errors_total
    // counter on catch. Tracked in seconds (Prometheus convention).
    const __pollStart = process.hrtime.bigint();
    spineEm = null;
    const meterHiddenBy = identityHiddenReason('meter');
    try {
      // E10: Zähler ausgeblendet (Kennungsprobe passt nicht) — nicht lesen, Fehlerzweig unten ohne Backoff.
      if (meterHiddenBy) throw Object.assign(new Error(meterHiddenBy), { identityHidden: true });
      let l1, l2, l3, total;
      let meterSourceMono = null; // A24: monotone Empfangszeit des MQTT-Netzwerts (readGrid().monoTs)
      if (String(cfg.meter?.readType || '').toLowerCase() === 'spine-http') {
        // SPiNE EnergyLink One als Netzzähler-Quelle: der eingebaute
        // 3-Phasen-Zähler (Shelly Pro3EM) wird über die lokale HTTP-API des
        // Geräts gelesen (GET /rpc/EM.GetStatus; Semantik: positiv = Bezug).
        // Unabhängig vom Anlagen-Transport — Victron/Fronius-Punkte laufen
        // weiter über Modbus/MQTT; cfg.meter wählt NUR die Netzzähler-Quelle.
        // Läuft dvHub als Container AUF dem EnergyLink, ist die baseUrl
        // http://local-api:80 (interner Hostname), sonst die Geräte-IP.
        const baseUrl = String(cfg.meter.baseUrl || `http://${cfg.meter.host}`).replace(/\/+$/, '');
        const timeoutMs = Number(cfg.meter.timeoutMs || 4000);
        const ctrl = new AbortController();
        const timer = setTimeout(() => ctrl.abort(), timeoutMs);
        let em;
        try {
          const res = await fetchImpl(`${baseUrl}/rpc/EM.GetStatus`, { signal: ctrl.signal });
          if (!res.ok) throw new Error(`spine meter: HTTP ${res.status}`);
          em = await res.json();
        } finally {
          clearTimeout(timer);
        }
        const fTotal = Number(em?.total_act_power);
        // Fehlendes/NaN-Total ist ein Lesefehler — werfen, damit der normale
        // Fehler-/Backoff-Pfad greift statt einer stillen 0 im Steuerpfad
        // (gleiche Regel wie im float32-Zweig).
        if (!Number.isFinite(fTotal)) throw new Error('spine meter: total power missing/NaN');
        const fL1 = Number(em?.a_act_power) || 0;
        const fL2 = Number(em?.b_act_power) || 0;
        const fL3 = Number(em?.c_act_power) || 0;
        const posImport = cfg.gridPositiveMeans === 'grid_import';
        // EM.GetStatus: positiv = Bezug → bei feed_in-Konvention invertieren
        const sign = posImport ? 1 : -1;
        // Auf ganze Watt runden: state.dvRegs[0] = u16(total) unten erwartet
        // Integer-Registersemantik (wie float32-Zweig). `|| 0` normalisiert
        // das -0, das bei 0 * sign(-1) entsteht.
        l1 = Math.round(fL1 * sign) || 0;
        l2 = Math.round(fL2 * sign) || 0;
        l3 = Math.round(fL3 * sign) || 0;
        total = Math.round(fTotal * sign) || 0;
        spineEm = em;
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: [fTotal, fL1, fL2, fL3],
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      } else if (transport.type === 'mqtt') {
        // MQTT: Werte aus Cache lesen (Venus/DVhub-Schema: positiv = Import).
        // readGrid() liefert null, wenn nichts Frisches da ist — dann ist der
        // Zähler UNGÜLTIG (Fehlerzweig unten, Backoff, meter.ok=false). Früher
        // wurde ein toter Zufluss (HA/Loxone/Bridge weg) als 0 W „ok“ gemeldet
        // und die Nulleinspeisungs-Regelung merkte nichts.
        const grid = typeof transport.readGrid === 'function'
          ? transport.readGrid()
          : (() => {
            const v = ['meter_l1', 'meter_l2', 'meter_l3'].map((k) => transport.getCached(k));
            return v.some((x) => x != null) ? { total: v.reduce((a, b) => a + (b ?? 0), 0), l1: v[0] ?? 0, l2: v[1] ?? 0, l3: v[2] ?? 0 } : null;
          })();
        if (!grid) throw new Error('MQTT: Netzwerte fehlen oder sind veraltet (Zufluss prüfen)');
        meterSourceMono = Number.isFinite(grid.monoTs) ? grid.monoTs : null;
        const posImport = cfg.gridPositiveMeans === 'grid_import';
        // positiv = Import -> bei feed_in-Konvention invertieren
        const sign = posImport ? 1 : -1;
        const ph = (v) => (v == null ? null : v * sign);
        l1 = ph(grid.l1);
        l2 = ph(grid.l2);
        l3 = ph(grid.l3);
        total = grid.total * sign;
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: [grid.l1, grid.l2, grid.l3],
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          // Empfangszeit des (ältesten) Netzwerts — die abgeleitete Hauslast
          // übernimmt sie (Gegenprüfung ecc27ea3, P3).
          sourceAt: Number(grid.ts) > 0 ? Number(grid.ts) : null,
          // Plan 09-08 Task 3: success path resets backoff (consecutiveErrors=0,
          // nextRetryAt=null). Mirrors the Modbus branch below.
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      } else if (awaitsSunspec(cfg.meter)) {
        // E3c: SunSpec-Zähler vor der Auflösung (Scan ausstehend/fehlgeschlagen, Modell fehlt) — nie mit Adresse null
        // lesen. Lesefehler-Pfad wie jeder Zählerausfall (meter.ok=false, Backoff); der Scan läuft je 60 s neu.
        throw new Error('SunSpec-Zähler nicht aufgelöst (Scan ausstehend oder Modell am Gerät nicht gefunden)');
      } else if (String(cfg.meter?.layout || '').toLowerCase() === 'point') {
        // E3b: Zähler als Lesepunkt (Huawei 37113, E3/DC 40074, Kostal 0xFC, SolaX 0x46, SMA Bezug − Einspeisung …).
        const r = await readMeterPoint(cfg.meter);
        const sign = cfg.gridPositiveMeans === 'grid_import' ? 1 : -1;
        const ph = (x) => (x == null ? null : scaledGridW(x, 1, sign));
        l1 = ph(r.l1);
        l2 = ph(r.l2);
        l3 = ph(r.l3);
        total = scaledGridW(r.total, 1, sign);
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: [r.total, r.l1, r.l2, r.l3],
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      } else if (cfg.meter?.sfAddress != null) {
        // Codex 56274de8: einen Skalenfaktor (sfAddress/sunspec.sfOffset) liest nur layout "point"; die festen Layouts
        // kennen nur scale/sign. Ohne diese Sperre galt ein SunSpec-Zähler mit SF −1 als gesund mit zehnfachem Wert.
        throw new Error('meter.sfAddress (SunSpec-Skalenfaktor) braucht meter.layout "point"');
      } else if (cfg.meter?.direction != null) {
        // E8: das Richtungsregister wertet nur der Lesepunkt-Weg aus — ein fester Layout-Weg läse es nie und gäbe
        // einen Wert mit ungeprüftem Vorzeichen als gesund aus.
        throw new Error('meter.direction (Richtungsregister) braucht meter.layout "point"');
      } else if (String(cfg.meter?.readType || '').toLowerCase() === 'float32') {
        // SunSpec-Float-Meter (B-1112, z. B. Fronius Smart Meter Model 203 @
        // Unit-ID 200): 8 Register = 4×Float32 in der Reihenfolge
        // [W_total, WphA, WphB, WphC]. Ein NaN-Total (Meter meldet "not
        // implemented"/Ausfall) ist ein Lesefehler — werfen, damit der normale
        // Fehler-/Backoff-Pfad greift statt einer stillen 0 im Steuerpfad.
        const regs = await transport.mbRequest({ ...cfg.meter, quantity: 8 });
        if (!Array.isArray(regs) || regs.length < 8) {
          throw new Error(`modbus short response (${Array.isArray(regs) ? regs.length : 0} von 8 Registern)`);
        }
        const wo = isLowWordFirst(cfg.meter.wordOrder) ? 'le' : 'be';
        const fTotal = decodeSunspecFloat32([regs[0], regs[1]], wo);
        if (fTotal === null) throw new Error('sunspec float meter: total power not implemented/NaN');
        const fL1 = decodeSunspecFloat32([regs[2], regs[3]], wo) ?? 0;
        const fL2 = decodeSunspecFloat32([regs[4], regs[5]], wo) ?? 0;
        const fL3 = decodeSunspecFloat32([regs[6], regs[7]], wo) ?? 0;

        const posImport = cfg.gridPositiveMeans === 'grid_import';
        const sign = posImport ? 1 : -1;
        // E3a: meter.scale/meter.sign; ohne beide (k = 1) der bisherige Ausdruck.
        const k = meterFactor(cfg.meter, 'meter');
        // Auf ganze Watt runden: state.dvRegs[0] = u16(total) unten erwartet
        // Integer-Registersemantik; Sub-Watt-Auflösung trägt keine Information.
        const f = (x) => (k === 1 ? Math.round(x * sign) : scaledGridW(x, k, sign));
        l1 = f(fL1);
        l2 = f(fL2);
        l3 = f(fL3);
        total = f(fTotal);
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: [fTotal, fL1, fL2, fL3],
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      } else if (String(cfg.meter?.readType || '').toLowerCase() === 'int32') {
        // 32-bit-Zähler (Sungrow 5601–5608, T-0422): 8 Register = 4×int32 in der
        // Reihenfolge [Gesamt, L1, L2, L3], Bezug positiv, Wortreihenfolge laut
        // meter.wordOrder. „Kein Wert“ (notAvailableRaw, Sungrow 0x7FFFFFFF):
        // Phase → null; Gesamt → Summe der drei Phasen, sonst Lesefehler.
        // Kennt das Gerät den Block nicht (ältere Firmware: Exception 1/2 oder
        // kein Gesamtwert), liest DVhub meter.fallback (Gesamtwert allein, z. B.
        // Sungrow-Einspeiseleistung 13010 mit scale −1) und prüft den Block
        // stündlich erneut.
        const r = await readInt32Meter(cfg.meter);
        const posImport = cfg.gridPositiveMeans === 'grid_import';
        const sign = posImport ? 1 : -1;
        // E3a: r.factor = scale × sign des Blocks bzw. des Ersatzregisters; k = 1 → bisheriger Ausdruck.
        const k = r.factor;
        const conv = (x) => (k === 1 ? (Math.round(x * sign) || 0) : scaledGridW(x, k, sign));
        const ph = (x) => (x == null ? null : conv(x));
        l1 = ph(r.l1);
        l2 = ph(r.l2);
        l3 = ph(r.l3);
        total = conv(r.total);
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: r.raw,
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          ...(r.fallback ? { source: 'fallback' } : {}),
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      } else {
        // Modbus: Register lesen und signed interpretieren
        const regs = await transport.mbRequest(cfg.meter);
        // Paritätsfund A5: fehlende Wörter sind ein Lesefehler (Fehlerzweig
        // unten, meter.ok=false) — nie 0 W bei „Zähler ok“ erfinden.
        const need = Number(cfg.meter?.quantity) > 0 ? Math.floor(Number(cfg.meter.quantity)) : 1;
        if (!Array.isArray(regs) || regs.length < need) {
          throw new Error(`modbus short response (${Array.isArray(regs) ? regs.length : 0} von ${need} Registern)`);
        }
        const rawL1 = regs.length > 0 ? s16(regs[0]) : 0;
        const rawL2 = regs.length > 1 ? s16(regs[1]) : 0;
        const rawL3 = regs.length > 2 ? s16(regs[2]) : 0;
        const rawTotal = rawL1 + rawL2 + rawL3;

        const posImport = cfg.gridPositiveMeans === 'grid_import';
        const sign = posImport ? 1 : -1;
        // E3a: meter.scale/meter.sign (SOFAR 0x0488: 0,01 kW, + = Einspeisung → scale 10, sign −1). Ohne beide
        // (k = 1) die ganzen Rohwerte wie bisher.
        const k = meterFactor(cfg.meter, 'meter');
        const conv = (x) => (k === 1 ? x * sign : scaledGridW(x, k, sign));
        l1 = conv(rawL1);
        l2 = conv(rawL2);
        l3 = conv(rawL3);
        total = conv(rawTotal);
        state.meter = {
          ok: true, updatedAt: Date.now(), raw: regs,
          grid_l1_w: l1, grid_l2_w: l2, grid_l3_w: l3, grid_total_w: total,
          error: null,
          // Plan 09-08 Task 3: success path resets backoff (consecutiveErrors=0,
          // nextRetryAt=null). Mirrors the MQTT branch above.
          consecutiveErrors: 0,
          nextRetryAt: null
        };
      }

      // A24: Zählerstempel monoton (Nulleinspeisung meterFresh, Einspeisegrenze); MQTT-Empfang des Netzwerts dazu.
      stampMono(state.meter, 'updatedAt');
      if (state.meter.sourceAt != null && Number.isFinite(meterSourceMono)) stampMono(state.meter, 'sourceAt', { at: meterSourceMono });
      state.dvRegs[0] = u16(total);
      state.dvRegs[1] = total < 0 ? 0xffff : 0x0000;
      state.dvRegs[3] = 0;
      state.dvRegs[4] = 0;

      updateEnergyIntegrals(state.meter.updatedAt, total);
      // Codex 6ab2b78e: Bezug/Einspeisung zusammen mit dem Zählerstand ableiten. Mit Anfrage-Taktung (E7, SMA ≥ 10 s)
      // liegen bis zu ~40 s zwischen dieser Lesung und den Punkten; so lange trugen die abgeleiteten Werte den alten
      // Stand unter dem neuen meter.updatedAt (my-PV prüft die Frische am Zählerstempel). Unten nach den Punkten
      // derselbe Ausdruck mit demselben Zählerstand — das Ergebnis am Takt-Ende ist unverändert.
      deriveGridFlows(cfg);
      // Plan 09-06 (D-06): success — record poll duration into the gauge.
      try {
        const durationSec = Number(process.hrtime.bigint() - __pollStart) / 1e9;
        meterPollDurationSeconds.set(durationSec);
        // Phase 09.2 D-04: record a successful Victron poll sample for the
        // health tracker. Optional chaining defends against the boot-race
        // window where pollMeter fires before ctx.healthTracker is assigned
        // (telemetryReady IIFE in server.js); also tolerates the case where
        // db init failed and the tracker was never wired.
        ctx.healthTracker?.recordSample('victron', {
          latencyMs: Math.round(durationSec * 1000),
          success: true
        });
      } catch { /* metrics must never break the poll cycle */ }
    } catch (e) {
      state.meter.ok = false;
      state.meter.error = e.message;
      state.meter.updatedAt = Date.now();
      stampMono(state.meter, 'updatedAt');
      if (e?.identityHidden === true || e?.valueUnknown === true) {
        // E10: kein Verbindungsfehler (die Probe hat eine Antwort bekommen) — kein Backoff, keine Fehlermetrik. Die
        // Netzwerte leer statt der alten oder womöglich falschen (Leitstand zeigt „-“, Telemetrie schreibt nichts).
        // E8 (Codex ae3d2ead): ebenso, wenn das Richtungsregister des Zählers (layout "point") einen unbekannten Wert
        // meldet — das Gerät hat geantwortet, aber das Vorzeichen ist nicht deutbar; der gehaltene Altwert hätte
        // womöglich das falsche (wie pollPoint für die übrigen Punkte).
        Object.assign(state.meter, { raw: [], grid_l1_w: null, grid_l2_w: null, grid_l3_w: null, grid_total_w: null, consecutiveErrors: 0 });
        delete state.meter.source;
        delete state.meter.sourceAt;
      } else {
        // Plan 09-08 Task 3: increment consecutiveErrors here, BEFORE
        // pollMeterWithBackoff schedules the next tick. The delay formula
        // (power = max(0, cE - BACKOFF_THRESHOLD); delay = BASE * 1.5^power)
        // then uses the post-increment value — matches the locked delay table
        // in the plan's must_haves.truths block.
        state.meter.consecutiveErrors = (state.meter.consecutiveErrors || 0) + 1;
        // Plan 09-06 (D-06): error — increment the counter.
        try {
          meterPollErrorsTotal.inc();
          // Phase 09.2 D-04: record a failed Victron poll sample. Latency is
          // captured from the same __pollStart so error-path timing is honest
          // (a slow timeout shows up as elevated latency, not zero).
          ctx.healthTracker?.recordSample('victron', {
            latencyMs: Number(process.hrtime.bigint() - __pollStart) / 1e6,
            success: false
          });
        } catch { /* metrics must never break the poll cycle */ }
      }
    }

    let loadPolled;
    let socPolled; // M37: true = Wert gelesen, false = kein Wert in diesem Takt, undefined = pollEveryMs ausgelassen
    await Promise.all([
      pollPoint('soc', cfg.points.soc).then((r) => { socPolled = r; }),
      pollPoint('batteryPowerW', cfg.points.batteryPowerW),
      pollPoint('pvPowerW', cfg.points.pvPowerW),
      pollPoint('acPvL1W', cfg.points.acPvL1W),
      // Issue #13: zweite AC-PV-Position. Die Punkte sind AUS, solange
      // victron.acPvSource2 nicht gesetzt ist — pollPoint ueberspringt sie dann.
      pollPoint('acPv2L1W', cfg.points.acPv2L1W),
      pollPoint('acPv2L2W', cfg.points.acPv2L2W),
      pollPoint('acPv2L3W', cfg.points.acPv2L3W),
      pollPoint('acPvL2W', cfg.points.acPvL2W),
      pollPoint('acPvL3W', cfg.points.acPvL3W),
      pollPoint('gridSetpointW', cfg.points.gridSetpointW),
      pollPoint('minSocPct', cfg.points.minSocPct),
      pollPoint('activeSocLimitPct', cfg.points.activeSocLimitPct),
      pollPoint('maxDischargeW', cfg.points.maxDischargeW),
      pollPoint('acInputLimitA', cfg.points.acInputLimitA),
      pollPoint('selfConsumptionW', cfg.points.selfConsumptionW).then((r) => { loadPolled = r; }),
      // E13 (Lese-Engine, 18.11.2026): Gerätegrenzen (BMS/WR, Laden/Entladen in W oder A) — nur lesen und anzeigen,
      // keine Begrenzung im Steuerpfad. Kein ausgeliefertes Profil setzt sie; ohne Punkt wird nichts gelesen.
      pollPoint('deviceMaxChargeW', cfg.points.deviceMaxChargeW),
      pollPoint('deviceMaxDischargeW', cfg.points.deviceMaxDischargeW),
      pollPoint('deviceMaxChargeA', cfg.points.deviceMaxChargeA),
      pollPoint('deviceMaxDischargeA', cfg.points.deviceMaxDischargeA),
      ...buildDvControlReadbackPolls(cfg).map(([name, conf]) => pollDvControlReadback(name, conf))
    ]);

    const pvDc = Number(state.victron.pvPowerW || 0);
    // Issue #13: PV kann an zwei Positionen haengen (z. B. String-WR am
    // Netz-Eingang + WR am Verbraucher-Ausgang). Beide Bloecke fliessen in pvAc —
    // dieselbe Addition wie schon zwischen DC- und AC-PV. Ohne zweite Position
    // sind acPv2* null und der Term ist 0.
    const pvAc = Number(state.victron.acPvL1W || 0) + Number(state.victron.acPvL2W || 0) + Number(state.victron.acPvL3W || 0)
      + Number(state.victron.acPv2L1W || 0) + Number(state.victron.acPv2L2W || 0) + Number(state.victron.acPv2L3W || 0);
    state.victron.pvAcW = Number(pvAc.toFixed(3));
    state.victron.pvTotalW = Number((pvDc + pvAc).toFixed(3));

    deriveGridFlows(cfg);

    // Echte DC-Akku-Leistung via SunSpec Model 160 (Profil-opt-in:
    // points.batteryPowerW.derive = 'm160_battery'; GEN24: MPPT-Eingang 3 =
    // Akku-Laden, 4 = Entladen — evcc-bestätigt, Zuordnung per Profil
    // konfigurierbar). Vorzeichen wie Victron: POSITIV = Laden (die
    // batteryCharge/DischargeW-Ableitung direkt darunter erwartet das).
    // Ein Block-Read pro Zyklus; SunSpec not-implemented (int16 0x8000) →
    // Punkt bleibt unangetastet statt einen falschen Wert zu stempeln.
    const bpConf = cfg.points?.batteryPowerW;
    // T-MPPT-TELEMETRY: Per-MPPT/String-Logging aus demselben M160-Block. Fronius
    // GEN24-Hybrid legt PV-Strings UND Akku-Kanäle als M160-Module ab (1/2 = PV,
    // 3/4 = Akku laden/entladen). Deshalb EIN Block-Read pro Zyklus für beides.
    const mpptConf = cfg.points?.mppt;
    // Ausfall nach einem gültigen Wert = Lesefehler wie in pollPoint: der alte
    // Wert bleibt stehen, errors sagt es (Netzstrom-Zähler, Entlade-Boden;
    // Gegenprüfung 4cf16a5a, P3). Ohne je gelesenen Wert (Anlage ohne Akku)
    // bleibt errors leer.
    const m160Failed = (msg) => {
      if (Number(state.victron.fieldUpdatedAt?.batteryPowerW) > 0) (state.victron.errors ??= {}).batteryPowerW = `M160: ${msg}`;
    };
    // E10: ein ausgeblendeter Akku (Kennungsprobe passt nicht) wird auch nicht über M160 nachgefüllt;
    // dasselbe gilt für die MPPT-Reihen, wenn das Profil „mppt“ in hideOnMismatch nennt.
    const wantBattery = bpConf?.derive === 'm160_battery' && !identityHiddenReason('batteryPowerW');
    // Gate rein auf derive (wie batteryPowerW) — der Point bleibt enabled:false,
    // damit der generische Poller ihn nicht als Register liest.
    const mpptHidden = mpptConf?.derive === 'm160_mppt' && !!identityHiddenReason('mppt');
    if (mpptHidden && state.victron.mppt) { state.victron.mppt = null; if (state.victron.fieldUpdatedAt) delete state.victron.fieldUpdatedAt.mppt; }
    const wantMppt = mpptConf?.derive === 'm160_mppt' && !mpptHidden;
    if ((wantBattery || wantMppt) && state.ctrl?._sunspecM160 && transport.type !== 'mqtt') {
      const chargeModule = Number(bpConf?.chargeModule ?? 3);
      const dischargeModule = Number(bpConf?.dischargeModule ?? 4);
      try {
        const m160 = state.ctrl._sunspecM160;
        const v = cfg.victron || {};
        // Der ganze Modellblock in einem Request (Modbus: höchstens 125 Register
        // je Lesung). parseM160Modules verträgt einen gekürzten Block — fehlende
        // Module fallen weg statt Müll zu liefern (Offset-korrekt: DCW @ Modul+11,
        // der alte Inline-Parser las fälschlich +3 mitten im IDStr).
        const quantity = Math.min(Number(m160.length) || 0, 125);
        const regs = await transport.mbRequest({
          fc: 3, host: v.host, port: v.port, unitId: v.unitId, timeoutMs: v.timeoutMs,
          address: m160.address, quantity
        });
        const parsed = parseM160Modules(regs);

        // --- Echte DC-Akku-Leistung (positiv = Laden): charge-DCW − discharge-DCW ---
        if (wantBattery) {
          const charge = m160ModuleDcw(parsed, chargeModule);
          const discharge = m160ModuleDcw(parsed, dischargeModule);
          if (charge !== null && discharge !== null) {
            state.victron.batteryPowerW = Number((charge - discharge).toFixed(3));
            // T-0075-Frische: der Discharge-Floor keyt auf batteryPowerW —
            // ohne Stempel gälte der abgeleitete Wert sofort als stale.
            (state.victron.fieldUpdatedAt ??= {}).batteryPowerW = Date.now();
            stampMono(state.victron.fieldUpdatedAt, 'batteryPowerW');
            if (state.victron.errors) delete state.victron.errors.batteryPowerW;
            unknownPoints.delete('batteryPowerW');
          } else {
            m160Failed('Akku-Module fehlen oder melden keinen Wert (SunSpec not implemented)');
            if (Date.now() - m160DeriveLogAt > 300000) {
              m160DeriveLogAt = Date.now();
              pushLog('m160_battery_unavailable', { n: parsed.n, dcwSf: parsed.dcwSf, chargeModule, dischargeModule });
            }
          }
        }

        // --- Per-MPPT/String-Logging: DCW je PV-String (Akku-Module ausgenommen) ---
        // Reihen pv_mppt_<n>_w (telemetry-runtime.js) → energy_slots_15m. Die
        // Akku-Module werden nie als PV-String geloggt (sie sind batteryPowerW).
        if (wantMppt) {
          const exclude = [...new Set([
            ...(Array.isArray(mpptConf.excludeModules) ? mpptConf.excludeModules.map(Number) : []),
            ...(wantBattery ? [chargeModule, dischargeModule] : [])
          ])];
          const strings = m160PvStrings(parsed, exclude);
          // PV-Erzeugung ist nicht negativ (Nacht-Rauschen auf 0 kappen, wie der
          // Fronius-Solar-API-Pfad). DCW (_w) ist Pflicht; die Zusatzreihen
          // DCV/DCA/DCWH bleiben standardmaessig aus (DB-Wachstum: je Reihe eigene
          // Rohdaten) — nur mit profil-opt-in logExtras=true, dann je String +3 Reihen.
          const extras = mpptConf.logExtras === true;
          state.victron.mppt = strings.map((s) => ({
            n: s.module,
            w: Math.max(0, Number(s.w.toFixed(3))),
            v: extras && s.v != null ? Number(s.v.toFixed(2)) : null,
            a: extras && s.a != null ? Number(s.a.toFixed(3)) : null,
            wh: extras && s.wh != null ? Math.round(s.wh) : null
          }));
          (state.victron.fieldUpdatedAt ??= {}).mppt = Date.now();
          stampMono(state.victron.fieldUpdatedAt, 'mppt'); // A24: Erzeuger stempelt monoton
          if (state.victron.errors) delete state.victron.errors.mppt;
        }
      } catch (e) {
        // Lesefehler: Akku-Wert bleibt stehen (wie pollPoint), MPPT-Reihen
        // behalten ihren letzten Stand bis zum nächsten erfolgreichen Zyklus.
        if (wantBattery) m160Failed(e?.message || String(e));
        // MPPT: Anzeige behält den letzten Stand, die Telemetrie loggt ihn nicht als neue Messung (errors.mppt).
        if (wantMppt) (state.victron.errors ??= {}).mppt = `M160: ${e?.message || String(e)}`;
        if (Date.now() - m160DeriveLogAt > 300000) {
          m160DeriveLogAt = Date.now();
          pushLog('m160_read_error', { error: e?.message || String(e) });
        }
      }
    }

    // --- Zwei Sungrow-WR im Master/Slave-Parallelbetrieb: kanonische System-Telemetrie BEVOR daraus Lade-/
    // Entladeleistung, Flüsse und Hauslast abgeleitet werden. Akku/PV/SoC = Master + Slave (nur frische
    // Master-Werte), die Master-Rohwerte nach sungrowMaster*; der SoC-Boden nutzt den niedrigeren der beiden SoC
    // (socFloorPct). Steuerung bleibt am Master (dieser Dienst schreibt nie). `sungrowSecond`/`sungrowSecondCfg`
    // werden unten für Hauslast-Korrektur und Anzeige wiederverwendet.
    const sungrowSecondCfg = resolveSecondInverter(cfg);
    let sungrowSecond = null;
    if (!sungrowSecondCfg.enabled) delete state.victron.sungrowSocUncertain;
    if (sungrowSecondCfg.enabled) {
      sungrowSecond = secondInverterTelemetry(state, cfg, {});
      // M37: Master-Ladestand prüfen, bevor er ins System-Mittel geht — nur einen frisch gelesenen Wert (bei einem
      // Lesefehler steht in victron.soc noch der Wert des letzten Takts, ggf. schon das System-Mittel).
      let masterSocUnc = null;
      // Codex e182c44f: Ob neu gelesen wurde, sagt das Ergebnis von pollPoint, nicht ein Zeitstempel (zwei Takte in
      // derselben Millisekunde). Kein Wert in diesem Takt (Lesefehler, 0xffff) → Master unbekannt: Zwischenspeicher
      // UND veröffentlichter Master-Wert fallen weg, nichts wird wiederhergestellt.
      const freshMasterSoc = socPolled === true && !state.victron.errors?.soc
        && state.victron.soc != null && Number.isFinite(Number(state.victron.soc));
      if (socPolled === false || (socPolled === true && !freshMasterSoc)) {
        sungrowMasterSocLast = null;
        sungrowMasterSocUnknown = true;
        state.victron.soc = null;
        delete state.victron.sungrowMasterSocPct;
      }
      if (freshMasterSoc) {
        sungrowMasterSocUnknown = false;
        const chk = sungrowSocGuard.check('master', Number(state.victron.soc), { monoMs: monoNow() });
        sungrowMasterSocLast = { socPct: chk.socPct, unc: chk.uncertain ? chk.reason : null, raw: chk.raw };
        if (chk.uncertain && !sungrowMasterSocImplausibleLogged) {
          sungrowMasterSocImplausibleLogged = true;
          pushLog('sungrow_soc_implausible', { wr: 'master', rawPct: chk.raw, usedPct: chk.socPct, reason: chk.reason }, 'warn');
        } else if (!chk.uncertain && sungrowMasterSocImplausibleLogged) {
          sungrowMasterSocImplausibleLogged = false;
          pushLog('sungrow_soc_plausible', { wr: 'master', socPct: chk.socPct });
        }
      }
      if (sungrowMasterSocLast) {
        state.victron.soc = sungrowMasterSocLast.socPct;
        masterSocUnc = sungrowMasterSocLast.unc;
      }
      if (masterSocUnc && sungrowMasterSocLast) state.victron.sungrowMasterSocRawPct = sungrowMasterSocLast.raw;
      else delete state.victron.sungrowMasterSocRawPct;
      if (sungrowMasterSocUnknown) masterSocUnc = 'soc_unknown';
      const slaveSocUnc = sungrowSecond?.socUncertain === true ? (state.sungrowSecond?.socUncertainReason || 'soc_implausible') : null;
      if (masterSocUnc || slaveSocUnc) state.victron.sungrowSocUncertain = { master: masterSocUnc, slave: slaveSocUnc };
      else delete state.victron.sungrowSocUncertain;
      const sysT = sungrowSystemTelemetry(state.victron, sungrowSecond, {
        masterCapacityWh: Number(cfg.optimizer?.batteryCapacityWh) || 0,
        secondCapacityWh: Number(cfg.sungrow?.secondInverter?.batteryCapacityWh) || 0,
      });
      if (sysT) {
        if (sysT.batteryPowerW != null && !state.victron.errors?.batteryPowerW) {
          state.victron.sungrowMasterBatteryW = sysT.sungrowMasterBatteryW;
          state.victron.batteryPowerW = sysT.batteryPowerW;
        }
        if (sysT.pvPowerW != null && !state.victron.errors?.pvPowerW) {
          state.victron.sungrowMasterPvW = sysT.sungrowMasterPvW;
          state.victron.pvPowerW = sysT.pvPowerW;
          state.victron.pvTotalW = sysT.pvTotalW;
        }
        if (sysT.soc != null && !state.victron.errors?.soc) {
          state.victron.sungrowMasterSocPct = sysT.sungrowMasterSocPct;
          state.victron.soc = sysT.soc;
        }
        if (sysT.socFloorPct != null) state.victron.socFloorPct = sysT.socFloorPct;
      } else {
        delete state.victron.sungrowMasterBatteryW;
        delete state.victron.sungrowMasterPvW;
        delete state.victron.sungrowMasterSocPct;
        delete state.victron.socFloorPct;
      }
    }

    const batP = Number(state.victron.batteryPowerW || 0);
    state.victron.batteryChargeW = Math.max(0, batP);
    state.victron.batteryDischargeW = Math.max(0, -batP);

    // Hauslast-Ableitung (Profil-opt-in via points.selfConsumptionW.derive =
    // 'pv_plus_grid'): Last = WR-AC-Ausgang + Netzbezug − Einspeisung. Gilt,
    // wenn pvPowerW den AC-Ausgang HINTER dem Meter misst (Fronius GEN24:
    // M113 W enthält den Akku-Anteil und ist netto nach Akku-Ladung — die
    // Bilanz stimmt dadurch auch bei Laden/Entladen/Netz-Ladung). Kein eigener
    // Register-Punkt nötig; verifiziert am GEN24 Symo 2026-07-18 gegen die
    // Solar API (P_Load 1332,9 W vs. abgeleitet 1332 W).
    // E10: eine ausgeblendete Hauslast (Kennungsprobe passt nicht) wird auch nicht abgeleitet.
    const loadHidden = !!identityHiddenReason('selfConsumptionW');
    if (cfg.points?.selfConsumptionW?.derive === 'pv_plus_grid' && !loadHidden
      && state.meter.ok && state.victron.pvPowerW != null) {
      const inverterAcW = Number(state.victron.pvTotalW || 0);
      const derived = inverterAcW
        + Number(state.victron.gridImportW || 0)
        - Number(state.victron.gridExportW || 0);
      state.victron.selfConsumptionW = Number(Math.max(0, derived).toFixed(3));
      unknownPoints.delete('selfConsumptionW');
    }

    // Hauslast aus der Energiebilanz (Profil-opt-in derive = 'energy_balance'):
    // Last = PV + Bezug − Einspeisung − Batterie (Laden +). Gilt, wenn PV, Netz
    // und Batterie am selben AC-Knoten gemessen werden. Läuft in jedem Takt, in dem
    // der Lastpunkt KEINEN Messwert geliefert hat — als Rückfall (DVhub-MQTT-Schema:
    // HA/Loxone liefert keinen Verbrauch; Lastregister mit Lesefehler) und als
    // Primärableitung bei Profilen ohne Lastregister (`enabled: false`).
    // E6 (18.11.2026): früher hieß die Bedingung „selfConsumptionW == null“. Auf
    // Modbus setzt bei abgeschaltetem Lastpunkt niemand den Wert zurück — nach dem
    // ersten Takt blieb die Last stehen (2500 W statt 800 W). Auf MQTT liefert
    // readPoint je Takt neu (null ohne Verbrauch), dort lief es schon.
    // Ohne Akku-Punkt im Profil (PV-Anlage ohne Speicher) zählt der Akku als 0 W;
    // ein konfigurierter Akku muss dagegen in diesem Takt gültig gelesen sein.
    const bpForBalance = cfg.points?.batteryPowerW;
    const batteryInBalance = !!(bpForBalance && (bpForBalance.enabled || bpForBalance.derive));
    const loadMeasured = loadPolled === undefined
      // pollEveryMs-Pause: der gehaltene Wert zählt, wenn er gemessen (nicht abgeleitet) und fehlerfrei ist.
      ? (state.victron.selfConsumptionW != null && !state.victron.errors?.selfConsumptionW && !state.victron.selfConsumptionDerived)
      : loadPolled === true;
    // Eingänge der Bilanz (Codex 09829a9f, P2): seit die Ableitung jeden Takt läuft, darf kein veralteter Eingang
    // als frische Last durchgehen. pvTotalW summiert JEDEN PV-Punkt mit Wert (DC und AC), auch gehaltene Werte nach
    // einem Lesefehler — jeder davon und der Akku müssen fehlerfrei sein. Die Last bekommt den Stempel des ÄLTESTEN
    // Eingangs (Akku per pollEveryMs gedrosselt, Zähler), nicht „jetzt“; so altert sie wie ihre Eingänge.
    // Ein bewusst geleerter PV-Punkt (unknownPoints: unbekannte Richtung E8, ausgeblendet E10) zählt als Eingang mit
    // Lesefehler, nicht als fehlender Kanal (Codex e7a80f44) — sonst liefe die Last mit zu wenig PV frisch weiter.
    const balanceInputs = [...PV_POINT_FIELDS].filter((f) => state.victron[f] != null || unknownPoints.has(f))
      .concat(batteryInBalance ? ['batteryPowerW'] : []);
    if (cfg.points?.selfConsumptionW?.derive === 'energy_balance' && !loadHidden
      && !loadMeasured
      // PV muss in DIESEM Durchlauf gültig gelesen sein: pvTotalW ist immer eine
      // Zahl (0 bei fehlender PV) und pollPoint behält bei Fehlern den alten
      // Wert — ohne diese Prüfung würde eine ausgefallene PV als frischer
      // Verbrauch weiterlaufen (Codex-Review 2026-09-29).
      && state.meter.ok && state.victron.pvPowerW != null
      && (!batteryInBalance || state.victron.batteryPowerW != null)
      && balanceInputs.every((f) => !state.victron.errors?.[f])) {
      const derived = Number(state.victron.pvTotalW || 0)
        + Number(state.victron.gridImportW || 0)
        - Number(state.victron.gridExportW || 0)
        - (batteryInBalance ? Number(state.victron.batteryPowerW || 0) : 0);
      state.victron.selfConsumptionW = Number(Math.max(0, derived).toFixed(3));
      state.victron.selfConsumptionDerived = true;
      if (state.victron.errors) delete state.victron.errors.selfConsumptionW;
      unknownPoints.delete('selfConsumptionW');
      if (state.victron.fieldUpdatedAt) {
        const nowStamp = Date.now();
        const inputStamps = balanceInputs.map((f) => Number(state.victron.fieldUpdatedAt[f])).filter((t) => t > 0);
        const meterAt = Number(state.meter.updatedAt) > 0 ? Number(state.meter.updatedAt) : nowStamp;
        state.victron.fieldUpdatedAt.selfConsumptionW = Math.min(nowStamp, meterAt, ...inputStamps);
        // A24: monoton dasselbe — ältester Eingang. Nur wenn jeder Eingang eine Marke hat, sonst keine (Wanduhr).
        const fu = state.victron.fieldUpdatedAt;
        const inputMonos = balanceInputs.filter((f) => Number(fu[f]) > 0).map((f) => monoStampOf(fu, f));
        const meterMono = Number(state.meter.updatedAt) > 0 ? monoStampOf(state.meter, 'updatedAt') : monoNow();
        if (meterMono != null && inputMonos.every((m) => m != null)) stampMono(fu, 'selfConsumptionW', { at: Math.min(monoNow(), meterMono, ...inputMonos) });
        else clearMonoStamp(fu, 'selfConsumptionW');
      }
      // Empfangsalter = das des ältesten Eingangs (MQTT-Cache), sonst keins. Ein
      // alter Eintrag aus der Zeit mit Verbrauchs-Topic darf nicht stehen
      // bleiben, und ein alter Akkuwert macht die Last alt (Gegenprüfung
      // ecc27ea3, P3 — der Einspeise-Deckel in schedule-eval prüft das).
      const inputAt = ['pvPowerW', 'pvAcW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'batteryPowerW']
        .map((f) => Number(state.victron.fieldSourceAt?.[f]))
        .concat(Number(state.meter?.sourceAt))
        .filter((t) => t > 0);
      if (inputAt.length) {
        const fs = (state.victron.fieldSourceAt ??= {});
        fs.selfConsumptionW = Math.min(...inputAt);
        // A24: Empfangszeit monoton, wenn jeder Eingang mit Empfangszeit auch eine Marke hat.
        const srcMonos = ['pvPowerW', 'pvAcW', 'acPvL1W', 'acPvL2W', 'acPvL3W', 'batteryPowerW']
          .filter((f) => Number(fs[f]) > 0).map((f) => monoStampOf(fs, f))
          .concat(Number(state.meter?.sourceAt) > 0 ? [monoStampOf(state.meter, 'sourceAt')] : []);
        if (srcMonos.length && srcMonos.every((m) => m != null)) stampMono(fs, 'selfConsumptionW', { at: Math.min(...srcMonos) });
        else clearMonoStamp(fs, 'selfConsumptionW');
      } else if (state.victron.fieldSourceAt) delete state.victron.fieldSourceAt.selfConsumptionW;
    } else if (state.victron.selfConsumptionDerived && loadPolled === true) {
      // Herkunft (Codex 1bce7fc9): nur ein in diesem Takt GEMESSENER Wert ersetzt die abgeleitete Last. Fällt die
      // Ableitung aus (Eingang fehlerhaft), bleibt der gehaltene Wert als abgeleitet markiert — sonst hielte eine
      // pollEveryMs-Pause des Lastpunkts ihn für gemessen und rechnete nach der Erholung nicht neu.
      state.victron.selfConsumptionDerived = false;
    }

    // Bewusst geleerte Werte (E8/E10) für liveSnapshotStale veröffentlichen — NACH den Ableitungen: eine Ableitung, die
    // den Wert wieder liefert (M160, Hauslast-Rückfall), hebt den Vermerk auf (Codex c52af01f).
    if (unknownPoints.size) state.victron.unknownFields = [...unknownPoints].sort();
    else if (state.victron.unknownFields) delete state.victron.unknownFields;

    // Zweite GX am selben Anschluss (multi-gx): ihr Akku haengt hinter dem
    // Zaehler der Hauptanlage — sein Laden/Entladen ist kein Hausverbrauch.
    // Korrigiert wird nur ein in diesem Durchlauf frisch gelesener Wert (bei
    // Lesefehler steht noch der korrigierte alte), damit nie doppelt abgezogen wird.
    // Einmal je Durchlauf gelesen: Hauslast-Korrektur und Fluss-Aufteilung
    // (unten) muessen mit demselben Wert der zweiten Anlage rechnen.
    const followerFlow = followerBatteryForFlow({ getCfg, state });
    if (!state.victron.errors?.selfConsumptionW && state.victron.selfConsumptionW != null) {
      const followerW = followerFlow?.batteryPowerW ?? 0;
      if (followerW !== 0) {
        state.victron.selfConsumptionMeasuredW = Number(state.victron.selfConsumptionW);
        state.victron.selfConsumptionW = Number(Math.max(0, state.victron.selfConsumptionMeasuredW - followerW).toFixed(3));
      } else {
        delete state.victron.selfConsumptionMeasuredW;
      }
    }

    // Zwei Sungrow-WR: System-Hauslast VOR der Fluss-Aufteilung, damit die Flüsse (solarToBattery … batteryToGrid)
    // aus Systemwerten gerechnet werden. Der Master meldet nur seine eigene Last (einziger Zähler) → korrigieren:
    // Last_System = Last_Master + Slave-PV − Slave-Akku. Nur einen frisch gelesenen Master-Wert korrigieren; der
    // Rohwert bleibt in sungrowMasterLoadW. PV/Akku stehen hier schon als Systemsumme (Block oben).
    if (sungrowSecondCfg.enabled && sungrowSecond
      && !state.victron.errors?.selfConsumptionW && state.victron.selfConsumptionW != null) {
      const sPv = sungrowSecond.pvPowerW ?? 0;
      const sBat = sungrowSecond.batteryPowerW ?? 0;
      state.victron.sungrowMasterLoadW = Number(state.victron.selfConsumptionW);
      state.victron.selfConsumptionW = Number(Math.max(0, Number(state.victron.selfConsumptionW) + sPv - sBat).toFixed(3));
      if (state.victron.fieldUpdatedAt) {
        state.victron.fieldUpdatedAt.selfConsumptionW = Date.now();
        stampMono(state.victron.fieldUpdatedAt, 'selfConsumptionW');
      }
    } else if (sungrowSecondCfg.enabled && !sungrowSecond) {
      delete state.victron.sungrowMasterLoadW;
    }
    // Punkt 4: eine Systemlast von 0 bei Netzbezug ist unplausibel (Master-Akku schaltet um, Slave-Wert fehlt
    // kurz). Nicht die 0 übernehmen — den letzten gültigen Wert bis telemetryMaxAgeMs halten, sonst deckelt das
    // Netzlade-Tor den Sollwert fälschlich auf 0. Nur bei zweitem WR (Aggregation).
    if (sungrowSecondCfg.enabled) {
      const giW = Math.max(0, Number(state.victron.gridImportW || 0));
      const loadNow = Number(state.victron.selfConsumptionW);
      const maxAge = Number(cfg.victron?.telemetryMaxAgeMs ?? 90000);
      if (Number.isFinite(loadNow) && loadNow > 0) {
        state.victron._sungrowLoadHold = { w: loadNow, at: Date.now() };
        stampMono(state.victron._sungrowLoadHold, 'at');
      } else if (giW > 100 && !loadHidden && state.victron._sungrowLoadHold
        && (monoStampAge(state.victron._sungrowLoadHold, 'at') ?? (Date.now() - state.victron._sungrowLoadHold.at)) <= maxAge) {
        // E10: eine ausgeblendete Hauslast setzt die Sicherung nicht wieder ein (Codex e20a456e).
        state.victron.selfConsumptionW = state.victron._sungrowLoadHold.w;
      }
    }

    const loadW = Math.max(0, Number(state.victron.selfConsumptionW || 0));
    const pvTotalW = Math.max(0, Number(state.victron.pvTotalW || 0));
    const gridImportW = Math.max(0, Number(state.victron.gridImportW || 0));
    const gridExportW = Math.max(0, Number(state.victron.gridExportW || 0));
    const batteryChargeW = Math.max(0, Number(state.victron.batteryChargeW || 0));
    const batteryDischargeW = Math.max(0, Number(state.victron.batteryDischargeW || 0));

    // Akku der zweiten GX-Anlage als eigene Groesse (21.10.2026, Chrissi:
    // „kannst die Akkus dort getrennt aufzeigen“). Er haengt hinter demselben
    // Zaehler, PV und Netz verteilen sich also auf BEIDE Akkus: die Fluesse
    // werden fuer die Summe C = c1 + c2 (Laden) bzw. D = d1 + d2 (Entladen)
    // gebildet und dann nach Leistungsanteil ci/C bzw. di/D auf die Akkus
    // verteilt. Sonst ginge PV = direkt + Akku + Netz nicht auf, und Akku 2
    // waere unsichtbar. Die bisherigen Felder sind nur der Hauptakku-Anteil.
    // Ohne zweite Anlage ist c2 = d2 = 0, jede Summe gleich dem Hauptakku-Wert
    // und mainShare gibt den Wert unveraendert zurueck — bitgenau wie vorher.
    // Gegenlaeufige Akkus (Codex-Gegenpruefung 21.10.2026, P2): laedt einer,
    // waehrend der andere entlaedt — etwa im Regelübergang —, fliesst die
    // Leistung im Hausnetz von Akku zu Akku: T = min(Entladen des einen, Laden
    // des anderen), je Richtung. Sie wird VOR der Aufteilung von beiden Seiten
    // abgezogen und als eigenes Feld gefuehrt; sonst erschiene sie als Netzbezug
    // (Laden) bzw. Hausversorgung/Einspeisung (Entladen), die es nicht gab.
    // Je Akku gilt dann: Laden = PV + Netz + Zufluss vom anderen Akku,
    // Entladen = Haus + Netz + Abfluss zum anderen Akku. Ohne zweite Anlage ist T = 0.
    const secondBatteryChargeW = followerFlow ? Math.max(0, followerFlow.batteryPowerW) : 0;
    const secondBatteryDischargeW = followerFlow ? Math.max(0, -followerFlow.batteryPowerW) : 0;
    const batteryToSecondBatteryW = Math.min(batteryDischargeW, secondBatteryChargeW);
    const secondBatteryToBatteryW = Math.min(secondBatteryDischargeW, batteryChargeW);
    const mainChargeW = batteryChargeW - secondBatteryToBatteryW;
    const mainDischargeW = batteryDischargeW - batteryToSecondBatteryW;
    const chargeTotalW = mainChargeW + (secondBatteryChargeW - batteryToSecondBatteryW);
    const dischargeTotalW = mainDischargeW + (secondBatteryDischargeW - secondBatteryToBatteryW);
    const mainShare = (totalW, mineW, allW) => (mineW >= allW ? totalW : (allW > 0 ? totalW * (mineW / allW) : 0));

    const solarToBatteryTotalW = Math.max(0, Math.min(pvTotalW, chargeTotalW));
    const gridToBatteryTotalW = Math.max(0, chargeTotalW - solarToBatteryTotalW);
    const batteryToGridTotalW = Math.max(0, Math.min(dischargeTotalW, gridExportW));
    const batteryDirectUseTotalW = Math.max(0, dischargeTotalW - batteryToGridTotalW);
    const solarToBatteryW = mainShare(solarToBatteryTotalW, mainChargeW, chargeTotalW);
    const gridToBatteryW = mainShare(gridToBatteryTotalW, mainChargeW, chargeTotalW);
    const batteryToGridW = mainShare(batteryToGridTotalW, mainDischargeW, dischargeTotalW);
    const batteryDirectUseW = mainShare(batteryDirectUseTotalW, mainDischargeW, dischargeTotalW);
    const gridDirectUseW = Math.max(0, gridImportW - gridToBatteryTotalW);
    const solarToGridW = Math.max(0, gridExportW - batteryToGridTotalW);
    const solarDirectUseW = Math.max(0, Math.min(pvTotalW, Math.max(0, loadW - gridDirectUseW - batteryDirectUseTotalW)));

    state.victron.solarDirectUseW = solarDirectUseW;
    state.victron.solarToBatteryW = solarToBatteryW;
    state.victron.solarToGridW = solarToGridW;
    state.victron.gridDirectUseW = gridDirectUseW;
    state.victron.gridToBatteryW = gridToBatteryW;
    state.victron.batteryDirectUseW = batteryDirectUseW;
    state.victron.batteryToGridW = batteryToGridW;
    // Akku 2: null = keine zweite Anlage einbezogen (Telemetrie schreibt dann
    // keine Zeile), 0 = einbezogen, aber ruhig. Rest = Summe − Hauptakku-Anteil.
    const secondPart = (totalW, mainW) => (followerFlow ? Math.max(0, totalW - mainW) : null);
    state.victron.secondBatteryChargeW = followerFlow ? secondBatteryChargeW : null;
    state.victron.secondBatteryDischargeW = followerFlow ? secondBatteryDischargeW : null;
    state.victron.secondSolarToBatteryW = secondPart(solarToBatteryTotalW, solarToBatteryW);
    state.victron.secondGridToBatteryW = secondPart(gridToBatteryTotalW, gridToBatteryW);
    state.victron.secondBatteryToGridW = secondPart(batteryToGridTotalW, batteryToGridW);
    state.victron.secondBatteryDirectUseW = secondPart(batteryDirectUseTotalW, batteryDirectUseW);
    state.victron.secondBatterySocPct = followerFlow ? followerFlow.socPct : null;
    state.victron.batteryToSecondBatteryW = followerFlow ? batteryToSecondBatteryW : null;
    state.victron.secondBatteryToBatteryW = followerFlow ? secondBatteryToBatteryW : null;

    // Zweiter Sungrow-WR: Anzeige-/Status-Felder. Akku/PV/Last/SoC stehen oben bereits als Systemsumme in den
    // kanonischen Feldern; hier nur die ausdrücklich benannten System-Summen (zur Kontrolle, dass die Aggregation
    // greift) und die sanitierte Slave-Zusammenfassung (ohne LAN-IP). Null, wenn gerade nicht aggregiert wird.
    if (sungrowSecondCfg.enabled) {
      state.victron.sungrowSystemPvW = sungrowSecond ? Number(state.victron.pvTotalW ?? 0) : null;
      state.victron.sungrowSystemBatteryW = sungrowSecond && state.victron.batteryPowerW != null ? Number(state.victron.batteryPowerW) : null;
      state.victron.sungrowSystemLoadW = sungrowSecond && state.victron.selfConsumptionW != null ? Number(state.victron.selfConsumptionW) : null;
      state.victron.sungrowSecond = sungrowSecondView(state, cfg);
    }

    // T-FREEZE Einfrier-Wächter: NACH allen Reads/Ableitungen, VOR dem Snapshot —
    // so trägt der Powerflow-Snapshot bereits den erkannten Einfrierer und die
    // zurückdatierten Frische-Stempel. Der Wächter wirft nie (eigenes try/catch
    // hier als letzte Bastion: er darf den Poll-Zyklus unter keinen Umständen
    // abbrechen, sonst nähme der Schutz die Steuerung mit).
    try {
      freezeWatchdog.tick();
      telemetryFreezeActive.set(state.victron?.freeze?.active ? 1 : 0);
    } catch (e) { pushLog('telemetry_freeze_watchdog_error', { error: e?.message || String(e) }, 'warn'); }
    try {
      setpointFollowWatchdog.tick();
    } catch (e) { pushLog('setpoint_follow_watchdog_error', { error: e?.message || String(e) }, 'warn'); }

    // Netzstrom-Zähler (services/optimizer/grid-share-poll.js): bei JEDER
    // Abfrage, unabhängig vom echten onPollComplete — den hängt server.js erst
    // nach Datenbank, Migrationen und Snapshots ein, bei langsamem PostgreSQL
    // bis ~140 s nach dem Start (Gesamtprüfung Release 1.0.9, Befund 7). Die
    // Live-Werte landen in state.victron und damit im Snapshot unten.
    try {
      ctx.gridSharePollTick?.(state.victron);
    } catch (e) { pushLog('grid_share_error', { error: e?.message || String(e) }, 'warn'); }

    // Netzspannung/-frequenz: MQTT und SPiNE sofort aus dem schon Gelesenen,
    // Victron Modbus alle 30 s im Hintergrund — NICHT abgewartet, damit eine
    // Unit-Suche den Steuer-Takt nie aufhält. onPoll wirft und verwirft nie.
    try {
      gridVoltage.onPoll(cfg, spineEm ? { spine: spineEm, spineAt: state.meter.updatedAt } : {});
    } catch (e) { pushLog('grid_voltage_error', { error: e?.message || String(e) }, 'warn'); }
    // Peak Shaving (services/peak-shaving, P1): je Zählerabfrage den Netzbezug ins
    // Viertelstunden-Budget (15-min-Mittelwert). Vor dem Netzanschluss-Takt, damit
    // eine Akku-Hilfe-Anforderung schon im selben Takt gilt. Ausgeschaltet: nichts.
    try {
      ctx.peakShaving?.pollTick?.();
    } catch (e) { pushLog('peak_shaving_error', { phase: 'poll', error: e?.message || String(e) }, 'warn'); }
    // Netzanschluss (services/grid-connection): je Zählerabfrage ein Regeltakt —
    // die Grenze des Hausanschlusses wird im Poll-Takt gesichert, nicht erst im
    // 5–15-s-Auswertungstakt. Läuft auch bei gestörtem Zähler (Fail-safe).
    try {
      ctx.gridConnection?.pollTick?.();
    } catch (e) { pushLog('grid_connection_error', { error: e?.message || String(e) }, 'warn'); }

    // A26: die Kopie des Zählers behält die monotonen Marken (unsichtbar, nicht im IPC) — liveSnapshotStale misst den
    // Abstand Zähler ↔ Feldstempel damit.
    const meterSnap = { ...state.meter };
    for (const k of ['updatedAt', 'sourceAt']) {
      const m = monoStampOf(state.meter, k);
      if (m != null) stampMono(meterSnap, k, { at: m });
    }
    ctx.onPollComplete?.({
      ts: new Date(state.meter.updatedAt || Date.now()).toISOString(),
      resolutionSeconds: Math.max(1, Math.round(effectivePollIntervalMs() / 1000)),
      meter: meterSnap,
      victron: { ...state.victron }
    });

    // Read-only device-alarm poll — throttled (~30 s) + fully isolated. Placed
    // AFTER onPollComplete so it never delays the powerflow snapshot; its result
    // (state.victron.alarms) rides the next snapshot and is read by the route via
    // the runtime IPC snapshot (payload.victron.alarms), NOT web-process state.
    await pollVictronAlarms(cfg);
  }

  // --- Poll loop infrastructure ---
  const pollMeterRunner = createSerialTaskRunner({
    queueWhileRunning: false,
    task: () => pollMeter()
  });

  function requestPoll() {
    return pollMeterRunner.run();
  }

  // Plan 09-08 Task 3 — pollMeterWithBackoff: replaces the fixed-cadence
  // schedulePollLoop. Each tick awaits pollMeter (which updates
  // state.meter.consecutiveErrors in its catch block), then computes the next
  // delay using the locked formula:
  //   power = max(0, consecutiveErrors - BACKOFF_THRESHOLD)
  //   nextDelay = min(MAX_BACKOFF_MS, BASE_POLL_MS * 1.5^power)
  // BASE_POLL_MS resolves cfg.pollMs ?? effectivePollIntervalMs() so
  // production behaviour (1 s default) is preserved while tests can inject
  // cfg.pollMs=500 for the locked delay table (cE=4 → 750 ms, cE=5 → 1125 ms,
  // cE=15 → 30 000 ms cap).
  async function pollMeterWithBackoff() {
    try {
      await requestPoll();
    } catch (e) {
      pushLog('poll_meter_error', { error: e.message });
    }
    if (stopping) return;
    const cE = (state.meter && state.meter.consecutiveErrors) || 0;
    const basePollMs = getBasePollMs();
    let nextDelay = basePollMs;
    if (cE >= BACKOFF_THRESHOLD) {
      const power = Math.max(0, cE - BACKOFF_THRESHOLD);
      nextDelay = Math.min(MAX_BACKOFF_MS, basePollMs * Math.pow(1.5, power));
    }
    if (state.meter) state.meter.nextRetryAt = Date.now() + nextDelay;
    pollTimeout = setTimeout(pollMeterWithBackoff, nextDelay);
    if (typeof pollTimeout?.unref === 'function') pollTimeout.unref();
  }

  function start() {
    stopping = false;
    // Plan 09-08 Task 3: single pollMeterWithBackoff kickoff replaces the
    // original `requestPoll() + schedulePollLoop()` pair. The function
    // self-reschedules with exponential backoff after BACKOFF_THRESHOLD
    // consecutive failures.
    // Plan 09-06 (D-08): routed through services/log.js wrapper.
    pollMeterWithBackoff().catch(e => logError('Initial pollMeter error', { error: e?.message ?? String(e) }));
    // Quality-Review 2026-07-01: was a naked setInterval — a throw inside
    // persistEnergy would have silently killed the minutely energy-state
    // persist for the rest of the process lifetime.
    persistInterval = safeInterval('polling.persist-energy', persistEnergy, 60000);
  }

  function stop() {
    stopping = true;
    if (pollTimeout) { clearTimeout(pollTimeout); pollTimeout = null; }
    if (persistInterval) { clearInterval(persistInterval); persistInterval = null; }
    persistEnergy();  // Final save before shutdown
  }

  // updateEnergyIntegrals: für Tests der laufenden Kosten erreichbar.
  return { start, stop, requestPoll, updateEnergyIntegrals };
}
