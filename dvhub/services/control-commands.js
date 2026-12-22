// services/control-commands.js -- gemeinsame Steuer-Primitiven (2026-09-26).
//
// Anlass (Christin): "MQTT-Steuerung auf Bidirektionalität ausbauen, sodass die
// Regler in Home Assistant bedienbar werden." Damit HTTP-Route UND MQTT-Command-
// Handler denselben, geprüften Steuerpfad nutzen (keine Divergenz auf dem
// sicherheitskritischen Pfad), liegt die Kernlogik der drei Steuer-Endpunkte
// hier statt inline in routes-api.js:
//   - POST /api/control/write            -> applyManualControlWrite
//   - POST /api/control/stop | /resume   -> setEmergencyStop
//   - POST /api/ev                       -> applyEvConfigPatch
//
// Jede Funktion nimmt den DI-`ctx` (state, pushLog, applyControlTarget,
// assertValidRuntimeCommand, telemetryStore, persistControlState, getRawCfg,
// saveAndApplyConfig, optimizerService) und liefert ein Ergebnis-Objekt mit
// `status` (HTTP-Code, den die Route 1:1 durchreicht). Bounds/Gates bleiben
// unverändert: controlWriteBoundsError + applyControlTarget-Chokepoint
// (schedule-eval.js) mit Not-Halt-Gate, Min-SoC-Clamp und enabled-Gate.

import { controlWriteBoundsError, MAX_MINSOC_PCT } from '../server-utils.js';
import { parseEvDeparturePatch } from './optimizer/ev-departure.js';
import { requestEosReplanAfterSave } from './optimizer/eos-replan-after-save.js';
import { fenceModbusWrites } from '../transport-modbus.js';

// Identisch zu routes-api.js: die generischen Steuerziele, die manuell
// geschrieben werden dürfen. feedExcessDcPv bleibt Victron-spezifisch.
export const VALID_CONTROL_TARGETS = Object.freeze(new Set([
  'gridSetpointW', 'chargeCurrentA', 'feedExcessDcPv', 'minSocPct', 'maxDischargeW',
]));

/**
 * HTTP-Status für einen abgelehnten oder gescheiterten Schreibvorgang
 * (2026-10-15): eine Ablehnung durch Regel oder Zustand ist kein Serverfehler.
 *   409  passt nicht zum Zustand/zur Konfiguration (Not-Halt, Lese-Modus,
 *        Ziel nicht freigegeben, Adresse 0)
 *   403  durch Einstellung verboten (EEG/§14a-Gate, Steuerung abgeschaltet)
 *   400  Wert außerhalb der Grenzen (Engpass-Prüfung)
 *   503  noch nicht bereit (SunSpec-Adresse vor dem Geräte-Scan)
 *   502  das Gerät hat den Schreibbefehl nicht angenommen
 */
export function controlFailureStatus(result) {
  const e = String(result?.error || '');
  if (result?.blocked === true || e === 'emergency_stop_active') return 409;
  if (e.startsWith('Schreibzugriff im Lese-Modus') || e === 'write target not enabled in config' || e.startsWith('unsafe address 0')) return 409;
  if (e === 'grid_charge_not_allowed' || e === 'grid_discharge_not_allowed' || e === 'dv_control_disabled') return 403;
  if (/^(value_|charge_current_|max_discharge_|feed_excess_|minsoc_)/.test(e)) return 400;
  if (e.startsWith('sunspec address not resolved')) return 503;
  return 502;
}

/**
 * Manuellen Sollwert schreiben (oder Override löschen). Spiegelt POST
 * /api/control/write. `assertValidRuntimeCommand` wirft bei ungültigem Kommando
 * (statusCode 400) — bewusst wie bisher; die Route fängt es im Top-Level-Handler,
 * der MQTT-Subscriber in seinem try/catch.
 *
 * @param {object} ctx
 * @param {{target:string, value?:number, persist?:boolean, clear?:boolean, actor?:object, reason?:string}} opts
 * @returns {Promise<object>} { ok, status, ... }
 */
export async function applyManualControlWrite(ctx, opts) {
  const { target, value, persist = false, clear = false, actor = null, reason = 'api_manual_write' } = opts || {};
  const state = ctx.state;
  if (!VALID_CONTROL_TARGETS.has(target)) return { ok: false, status: 400, error: 'invalid target' };

  // Override explizit löschen -> Zeitplan fällt beim nächsten Eval auf
  // Default/Regel zurück.
  if (clear === true) {
    delete state.schedule.manualOverride[target];
    // Wettlauf nach clear (Ref 21e73f78, im Forced-Kontext): Der Sungrow-EMS-Aktuator hält den Sollwert in st.target
    // und führt ihn in SEINEM eigenen schnellen Takt (sungrow-tick, 1–5 s) nach — der clear-Pfad löscht aber nur
    // manualOverride[target]. Ohne Rücknahme re-applizierte der Tick nach dem Löschen noch Takte lang den ALTEN
    // Override, bis der nächste volle Eval (~15 s) den Default setzt. Darum den gemerkten Sollwert hier sofort
    // zurücknehmen. Im Dauer-Forced heißt das: Akku 0xCC (Modus 2 bleibt), der nächste Eval setzt den Default-Puffer.
    // Nur für den EMS-Sollwert (gridSetpointW), best effort — das Löschen gilt immer.
    if (target === 'gridSetpointW' && ctx.sungrowEms?.revoke) {
      try { await ctx.sungrowEms.revoke('override_cleared'); } catch { /* Rücknahme best effort — Löschen gilt trotzdem */ }
    }
    // Dasselbe für einen Registry-Aktuator (Rahmen 06.12.2026): er gibt frei, der nächste Eval setzt den Default.
    const emu = ctx.getCfg?.()?.controlWrite?.[target]?.emulate;
    if (emu && emu !== 'sungrow-ems' && ctx.batteryActuators?.revoke) {
      try { await ctx.batteryActuators.revoke(String(emu), 'override_cleared'); } catch { /* best effort */ }
    }
    ctx.pushLog('control_override_cleared', { target }, actor || undefined);
    return { ok: true, status: 200, cleared: true, target };
  }

  const num = Number(value);
  const boundsErr = controlWriteBoundsError(target, num);
  if (boundsErr) return { ok: false, status: 400, ...boundsErr };
  if (target === 'minSocPct' && (num < 0 || num > MAX_MINSOC_PCT)) {
    return { ok: false, status: 400, error: 'minsoc_out_of_range', max: MAX_MINSOC_PCT };
  }
  ctx.assertValidRuntimeCommand('control_write', { target, value: num });
  // Override vor dem Schreiben setzen (ein Eval-Takt während des await soll den
  // neuen Wert sehen) — scheitert der Befehl, wird der vorherige Zustand
  // wiederhergestellt. Sonst wandte der nächste Takt einen abgelehnten Befehl
  // später doch an: im Not-Halt abgelehnt, nach dem Aufheben geschrieben
  // (2026-10-15). Was als fehlgeschlagen gemeldet wird, wirkt nicht später.
  const previous = state.schedule.manualOverride[target];
  state.schedule.manualOverride[target] = persist === true
    ? { value: num, at: Date.now(), persistent: true }
    : { value: num, at: Date.now() };
  const restore = () => {
    if (previous === undefined) delete state.schedule.manualOverride[target];
    else state.schedule.manualOverride[target] = previous;
  };
  let result;
  try {
    result = await ctx.applyControlTarget(target, num, reason);
  } catch (e) {
    restore();
    throw e;
  }
  if (!result.ok) restore();
  ctx.pushLog('control_write', {
    target,
    value: num,
    result: result.ok ? 'applied' : 'rejected',
    error: result.error || null,
  }, actor || undefined);
  if (result.ok && ctx.telemetryStore?.writeManualOverride) {
    // Fire-and-forget — ein Persist-Fehler darf einen angewandten Schreibvorgang
    // nie zu einem 500 machen.
    ctx.telemetryStore.writeManualOverride({
      target,
      value_num: num,
      ts_utc: new Date(),
      ...(actor || {}),
      reason,
    }).catch((err) => ctx.pushLog('manual_override_persist_error', { error: err?.message ?? String(err) }, actor || undefined));
  }
  return { ...result, status: result.ok ? 200 : controlFailureStatus(result) };
}

/**
 * Not-Halt setzen/aufheben. Spiegelt POST /api/control/stop bzw. /resume.
 * on=true pausiert alle Hardware-Schreibvorgänge und nimmt DVhubs eigene
 * Vorgaben einmal zurück; den Netz-Sollwert lässt es unverändert (Christin
 * 10.11.2026, siehe unten); on=false nimmt die Pause zurück (nächster Eval-Takt
 * ~15 s re-appliziert Regeln/Default).
 *
 * @param {object} ctx
 * @param {{on:boolean, actor?:object}} opts
 * @returns {Promise<object>} { ok, status, ... }
 */
// Stopp und Aufheben nacheinander (je Anlage, Schlüssel: state). Sonst lief
// ein Aufheben während der noch laufenden Neutralisierung durch, und die
// Stopp-Schleife gab danach Grenzen frei und hielt den Herzschlag an, obwohl
// kein Not-Halt mehr galt (Fable R2 P3-2).
const emergencyQueues = new WeakMap();

export function setEmergencyStop(ctx, opts) {
  const key = ctx?.state && typeof ctx.state === 'object' ? ctx.state : ctx;
  const prev = emergencyQueues.get(key) || Promise.resolve();
  const run = prev.catch(() => {}).then(() => setEmergencyStopNow(ctx, opts));
  emergencyQueues.set(key, run.catch(() => {}));
  return run;
}

const NOT_PERSISTED_WARNING = 'Not-Halt-Zustand nicht gespeichert (control_state.json): nach einem Neustart '
  + 'gälte der vorige Stand. Speicherplatz und Schreibrechte des Datenverzeichnisses prüfen.';

// Ergebnis des Speicherns: false = gescheitert (Warnung), sonst gespeichert.
function persistNotHalt(ctx, actor) {
  const r = ctx.persistControlState?.();
  const persisted = r !== false;
  if (!persisted) {
    ctx.pushLog('emergency_stop_not_persisted', { paused: ctx.state.ctrl.discretionaryWritesPaused === true }, { ...(actor || {}), severity: 'error' });
    ctx.setSystemWarning?.('control_state_not_persisted', NOT_PERSISTED_WARNING);
  } else {
    ctx.setSystemWarning?.('control_state_not_persisted', null);
  }
  return persisted;
}

async function setEmergencyStopNow(ctx, opts) {
  const { on, actor = null } = opts || {};
  const state = ctx.state;

  if (on) {
    if (state.ctrl.discretionaryWritesPaused) {
      return { ok: true, status: 200, alreadyStopped: true, pausedAt: state.ctrl.pausedAt };
    }
    // Reihenfolge: erst Flag setzen (kein Write kann dazwischen), dann die
    // einmaligen Rücknahmen der eigenen Vorgaben.
    state.ctrl.discretionaryWritesPaused = true;
    // A7 (Paritätsfund dvhub-rs): schon eingereihte Modbus-Writes verwerfen,
    // bevor die eine Rücknahme unten eingereiht wird.
    fenceModbusWrites();
    // Dasselbe im Schreibtor (VCL-Vertrag v6 A.6 Schritt 1, D.1): vor dem Eintritt zugelassene Operationen gehen
    // danach nie mehr raus. Legacy-Operationen (Sungrow, Phase 2) werden synchron zugestellt — für sie bleibt die
    // Modbus-Sperrmarke oben maßgeblich.
    ctx.gate?.fence?.();
    state.ctrl.pausedAt = Date.now();
    state.ctrl.pausedBy = actor?.actor_ip || 'unknown';
    state.ctrl.pausedReason = 'operator';
    state.ctrl._stopBlockLogged = {};
    const persisted = persistNotHalt(ctx, actor);
    ctx.pushLog('emergency_stop_activated', { by: state.ctrl.pausedBy }, { ...(actor || {}), severity: 'warn' });
    // Netz-Sollwert: Entscheidung Christin 10.11.2026 — „Netz-Sollwert – das
    // was in Victron drinsteht – nichts ändern.“ Beim Eintritt schreibt DVhub
    // den Netz-Sollwert NICHT (Victron 2716/2717 bzw. 2700, MQTT-Brücke und
    // jedes andere Profil mit gridSetpointW; die zweite GX ebenso, siehe
    // services/multi-gx/index.js) — es bleibt, was im Gerät steht, wie bei
    // ausgeschalteter Kiste. Bis zum 1.0.10-Kandidaten bd18f099 kam hier einmal
    // gridSetpointW = 0 (Quelle 'emergency_stop'); das Not-Halt-Tor lässt diese
    // Quelle seither auch nicht mehr durch (services/emergency-stop/policy.js).
    // Folge am Victron-GX: der flüchtige 2716 wird nicht mehr nachgeführt und
    // läuft nach der Venus-Frist ab (T-0107, config-model.js controlKeepaliveMs);
    // ein persistenter 2700 behält den letzten Wert.
    // `neutralize` bleibt im Ergebnis (API/MQTT/Handy-App lesen es).
    const neutralize = { ok: true, skipped: true, reason: 'setpoint_unchanged' };
    // Christin 06.11.2026: Not-Halt heißt „hör mit allen Steuerungen auf“.
    // Wallbox und Heizstab bekommen EINMAL 0 W bzw. „aus“ — aber nur, wo DVhub
    // den aktuellen Zustand selbst gesetzt hat; eine von Hand gestartete Ladung
    // oder ein von selbst laufender Heizstab bleibt unberührt. Danach schreibt
    // DVhub dort nichts mehr (die Dienste prüfen discretionaryWritesPaused).
    // Ein Fehlschlag wird geloggt, nicht wiederholt; der Not-Halt bleibt aktiv.
    // Christin 10.11.2026: „als ob die Kiste aus ist“ — auch § 14a: die von
    // DVhub gesetzten EEBUS-Grenzen einmal frei, dann kein Herzschlag mehr
    // (services/eebus emergencyStop). Die Wallbox zuerst: ihr Stopp kann über
    // EEBUS gehen (EEBUS-Wallbox) und bleibt beim Freigeben stehen.
    // Nur während dieser Schleife dürfen die Dienste ihre eine Rücknahme
    // schreiben (_notHaltNeutralizing, z. B. EEBUS-Tor).
    const devices = {};
    state.ctrl._notHaltNeutralizing = true;
    try {
      for (const [target, run] of [
        ['wallbox', () => ctx.eosEvccBridge?.emergencyStop?.()],
        ['heater', () => ctx.mypvRegulator?.emergencyStop?.()],
        ['devices', () => ctx.eosDeviceBridge?.emergencyStop?.()],
        ['eebus', () => ctx.eebus?.emergencyStop?.()],
        // Einspeisegrenze 2706: DV-Teilvorgabe/Steuerbox-Grenze einmal zurück.
        ['feedInLimit', () => ctx.feedInLimit?.emergencyStop?.()],
        // Sungrow-EMS: von DVhub gesetzter Zwangsbetrieb einmal zurück in Self-consumption.
        ['batteryEms', () => ctx.sungrowEms?.emergencyStop?.()],
        // Akku-Aktuatoren weiterer Hersteller (Registry): von DVhub gesetzte Steuerung einmal zurück, Kundenwerte zurück.
        ['batteryActuators', () => ctx.batteryActuators?.emergencyStop?.()],
      ]) {
        let r;
        try { r = await run(); } catch (e) { r = { ok: false, error: e?.message || String(e) }; }
        devices[target] = r ?? null;
        if (r && r.ok === false) {
          ctx.pushLog('emergency_stop_neutralize_failed', { target, error: r.error || 'unknown' }, { ...(actor || {}), severity: 'error' });
        }
      }
    } finally {
      state.ctrl._notHaltNeutralizing = false;
    }
    // § 14a gleich als ausgesetzt anzeigen (sonst erst mit dem nächsten 5-s-Takt).
    try { ctx.p14a?.update?.(); } catch { /* Anzeige */ }
    return { ok: true, status: 200, paused: true, pausedAt: state.ctrl.pausedAt, neutralize, devices, persisted };
  }

  // Resume
  if (!state.ctrl.discretionaryWritesPaused) {
    return { ok: true, status: 200, alreadyRunning: true };
  }
  const wasFailsafe = state.ctrl.pausedReason === 'control_state_unreadable';
  state.ctrl.discretionaryWritesPaused = false;
  state.ctrl.pausedAt = 0;
  state.ctrl.pausedBy = null;
  state.ctrl.pausedReason = null;
  state.ctrl._stopBlockLogged = {};
  // Den gemerkten Netz-Sollwert vergessen (Codex 9bb263e9, P2): seit der
  // Not-Halt ihn nicht mehr schreibt (Christin 10.11.2026), kann im Gerät
  // inzwischen etwas anderes stehen. Ohne das übersprang der erste Takt nach
  // dem Fortsetzen die Vorgabe als „unverändert“ — beim persistenten 2700 ohne
  // Keepalive für immer. Geschrieben wird erst wieder im nächsten Takt.
  if (state.schedule?.lastWrite) delete state.schedule.lastWrite.gridSetpointW;
  const persisted = persistNotHalt(ctx, actor);
  if (wasFailsafe) ctx.setSystemWarning?.('control_state_unreadable', null);
  ctx.pushLog('emergency_stop_resumed', wasFailsafe ? { after: 'control_state_unreadable' } : {}, { ...(actor || {}), severity: 'warn' });
  // EEBUS sauber wieder anlaufen lassen (Aufteilung, „frei“, Herzschlag).
  let eebus = null;
  try { eebus = ctx.eebus?.resumeAfterEmergencyStop?.() ?? null; } catch (e) {
    ctx.pushLog('emergency_stop_resume_failed', { target: 'eebus', error: e?.message || String(e) }, { ...(actor || {}), severity: 'error' });
  }
  return { ok: true, status: 200, resumed: true, persisted, ...(eebus ? { eebus } : {}) };
}

/**
 * E-Auto-Konfiguration patchen. Spiegelt POST /api/ev: nur optimizer.*-Felder
 * (eosOptimizeEv, evPlanOnlyWhenPlugged, Abfahrt/Ziel-SoC), niemals evcc/Wallbox
 * direkt. Bei geänderter Mitplanung sofort neu planen statt bis zum nächsten Takt.
 *
 * @param {object} ctx
 * @param {{body:object, actor?:object}} opts  body: { optimizeEv?, onlyWhenPlugged?, departure? }
 * @returns {object} { ok, status, ... }
 */
export function applyEvConfigPatch(ctx, opts) {
  const { body = {}, actor = null } = opts || {};
  const patch = {};
  if ('optimizeEv' in body) patch.eosOptimizeEv = body.optimizeEv === true;
  if ('onlyWhenPlugged' in body) patch.evPlanOnlyWhenPlugged = body.onlyWhenPlugged === true;
  if (body.departure != null) {
    // Alte Zeilen (Ziel/Heimweg) mit den gespeicherten Werten in SoC-% umrechnen.
    // nowMs: eine neue einmalige Abfahrt/Ankunft in der Vergangenheit lehnt die Pruefung ab.
    const dep = parseEvDeparturePatch(body.departure, 'departure', { opt: ctx.getRawCfg?.()?.optimizer || {}, nowMs: Date.now() });
    if (!dep.ok) return { ok: false, status: 400, error: dep.error, ...(dep.code ? { code: dep.code } : {}) };
    Object.assign(patch, dep.patch);
  }
  if (!Object.keys(patch).length) return { ok: false, status: 400, error: 'nothing to change' };
  const next = JSON.parse(JSON.stringify(ctx.getRawCfg() || {}));
  next.optimizer = (next.optimizer && typeof next.optimizer === 'object') ? next.optimizer : {};
  Object.assign(next.optimizer, patch);
  try {
    ctx.saveAndApplyConfig(next);
  } catch (e) {
    ctx.pushLog('ev_config_save_error', { error: e.message });
    return { ok: false, status: 500, error: 'save failed' };
  }
  ctx.pushLog('ev_config_saved', patch, actor || undefined);
  // Neu planen erst nach dem EOS-Abgleich aus saveAndApplyConfig (sonst
  // rechnet der Lauf noch mit dem alten Auto-Stand, Gegenprüfung a25589cc).
  if ('eosOptimizeEv' in patch || 'evPlanOnlyWhenPlugged' in patch) {
    requestEosReplanAfterSave(ctx, 'ev_config');
  }
  return { ok: true, status: 200, patch };
}
