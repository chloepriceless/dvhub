//! EOS-Geräte-Brücke (Node `services/optimizer/eos-device-bridge.js` @84694cce): fährt planbare Verbraucher.
//!
//! Muster wie die anderen Brücken: eigener 30-s-Takt ([`TICK_MS`], Node `safeInterval`), Dedup über den
//! `command_key` des Ports `device_bridge_io` (dieser Crate hängt nicht von `dvhub-devices` ab), sicheres Fail (0 W für modulierend).
//!
//! * **modulating** (dieser Port): DVhub-seitiger PV-Überschuss-Regler — [`surplus_w`] (Node :38–62,
//!   Fail-safe 0 W) + `compute_heater_power_w` über den Port `device_bridge_io` (Node :237) → Sollwert am Endpunkt; der
//!   Geräte-Plan geht nach `state.optimizer.devicePlan` (Node :243).
//! * **deferrable** (dieser Port): An/Aus aus dem EOS-Lösungs-Dispatch — [`window_now`] (Node :27–31)
//!   nebst [`eos_devices::parse_appliance_rows_dispatch`]/[`eos_devices::appliance_dispatch_to_plan_slots`] (Node
//!   :181–199); die Lösungszeilen kommen über die injizierbare Quelle [`SolutionSource`] (Node
//!   `deps.getSolution(8*24*4)`, :186), die Geräte-Zuordnung `optimizer.eosApplianceIdMap` (Node :187) aus dem
//!   Zustands-Spiegel der Brücke. Im Fenster → AN, außerhalb (oder ohne Lösung) → AUS (Fail-safe, Node :196);
//!   [`EosDeviceBridge::track_cycle`] zählt abgeschlossene Läufe (`optimizer.applianceCyclesToday`, Node :107–127) —
//!   über den geteilten Zähler-Store ([`EosDeviceBridge::with_appliance_cycles_store`], M1/A-P09-26) erreichen sie
//!   `EosService::push`/`eos_push::push_once`, die Node aus demselben geteilten `state`-Objekt liest.
//!   Deferrable-Slots kommen nur aus GENETIC-Läufen und der GENETIC-Lauf ist bewusst noch nicht verdrahtet
//!   (A-P09-12, `docs/abweichungen/P09.md`) — der Zweig ist damit korrekt, aber vorerst leerlaufend.
//!
//! Heizstab mit `plan.pauseWhileEvCharging`: solange die Wallbox lädt, 0 W (`reason:"ev_charging"`, Node
//! :209–224) — Quelle injizierbar ([`EvChargingSource`]); ohne Quelle/Abfrage normal regeln (Node-Fail-safe).
//!
//! Gate: Nur-Lese-Modus und Not-Halt (`state.ctrl.discretionaryWritesPaused`, Zustand wird nur
//! **gelesen**, nie umgeschaltet); jedes Gerät hat zusätzlich sein `enabled`-Flag. my-PV-Heizstäbe
//! regelt der schnelle Regler (`dvhub-devices`) im eigenen Takt; hier nicht doppelt.
//!
//! Abweichungen (A-P09-26): der Plan liegt im Zustands-Spiegel der Brücke (`state.optimizer`,
//! [`EosDeviceBridge::state`]) und läuft über den Port `device_bridge`; zusätzlich
//! wird er in die echte Scheibe `optimizer` gespiegelt, damit der Mobile-Publisher ihn liest — einmal
//! direkt ([`crate::eos_devices::OptimizerMirror`], nur wenn die Brücke die Scheibe hält) und einmal
//! über den geteilten Plan-Store ([`EosDeviceBridge::with_device_plan_store`], Q10/H1): [`crate::services`]
//! teilt ihn mit dem Optimierer-Dienst, dessen `EosService::mirror` schreibt ihn als `devicePlan` in die
//! Scheibe, auch wenn der Optimierer die Scheibe hält. `heaterEnergyToday` (Node :78–107,
//! [`EosDeviceBridge::track_heater_energy`]) zählt je Heizstab die Tagesenergie (`{date, wh}`, Tageswechsel in
//! `cfg.timeZone`; wie Node gemessen wird die vergangene Zeit mit der zuletzt **erfolgreich gestellten**
//! Leistung — Node `lastPower`, eos-device-bridge.js:234 — nicht mit dem neuen Sollwert) und läuft über den
//! geteilten Store ([`EosDeviceBridge::with_heater_energy_store`]) in die
//! Reservierung (`eos_push::push_once` liest `state.optimizer.heaterEnergyToday` als `deliveredToday`, :409);
//! die Laufzählung (`track_cycle`/`applianceCyclesToday`, Node :107–127) ist mit dem deferrable-Schritt portiert.
//!
//! Verdrahtung/Beleg (Q10): der Dienst [`DeviceBridgeService`] dockt über [`crate::services`] an (Port
//! `device_bridge` = [`dvhub_core::ports::DeviceBridgeView`], 30-s-Takt [`TICK_MS`]); die Belege fährt
//! `crates/dvhub-optimizer/tests/eos_device_bridge.rs` über den Brücken-Takt [`EosDeviceBridge::tick`], den
//! echten Dienststart mit Shelly-Schalten (A-P09-26) `crates/dvhub-optimizer/tests/eos_device_bridge_shelly.rs`.
//!
//! Die drei Ansetzpunkte für die Node-deps sind echte Produktiv-Aufrufer verdrahtet (A-P09-26), analog
//! der Node-Verdrahtung `server.js:2239–2252` (`createEosDeviceBridge({…})`):
//! * [`EosDeviceBridge::with_solution_source`] ← der Lösungs-Store des Optimierer-Dienstes
//!   (`OptimizerService::latest_solution`, [`crate::eos_service`] schreibt ihn je Lauf), Alterungstor wie
//!   Node `eos-monitor.js` `latestSolution` (:202–211, `EOS_SOLUTION_MAX_AGE_MS` 30 min, eos-monitor.js:39)
//!   — Node-Vorbild `getSolution: () => ctx.eosMonitor.latestSolution()` (`server.js:2241`; hier
//!   `eos-device-bridge.js:193` `const sol = await getSolution(8 * 24 * 4);`). Store leer (kein Lauf, bzw.
//!   GENETIC nicht verdrahtet, A-P09-12) ⇒ `None` ⇒ deferrable schaltet AUS (Fail-safe, :202).
//! * [`EosDeviceBridge::with_ev_charging_source`] ← Node hängt `isEvCharging: createEvChargingProbe(…)` an
//!   (`server.js:2247–2251`, `services/wallbox/ev-charging.js`): [`ev_charging_source`] fragt den Baustein
//!   `EvChargingProbe` (`dvhub-devices`) über den Port `device_bridge_io` ab (dessen Quellen: `vehicle_view` = evcc-Poll-Zustand
//!   über `EvccIntegration::status()`, `charger_adapters` = direkte Boxen); veralteter/unbekannter Zustand =
//!   `None` → Heizstab regelt normal weiter (`eos-device-bridge.js:212–213`, Comment :14–16).
//! * [`EosDeviceBridge::set_eos_appliance_id_map`] ← der Brücken-Takt zieht die Geräte-Zuordnung je Takt
//!   aus der Scheibe `optimizer` in den Zustands-Spiegel der Brücke (Node `state?.optimizer?.
//!   eosApplianceIdMap`, `eos-device-bridge.js:191`); Schreiber wäre der Geräte-Push des GENETIC-Laufs
//!   (nicht verdrahtet, A-P09-12) — bis dahin bleibt die Zuordnung leer, deferrable schaltet AUS (:202).

use crate::eos_devices::{
    ApplianceDispatch, appliance_dispatch_to_plan_slots, parse_appliance_rows_dispatch, planned_duration_h, rows_slot_ms,
};
use crate::jsv::{num, to_js_string, to_number, truthy};
use crate::optimizer::EOS_SOLUTION_MAX_AGE_MS;
use async_trait::async_trait;
use dvhub_core::ports::DeviceBridgeView;
use dvhub_core::{Ctx, Phase, Service, Severity, Slice};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// So weit darf der Takt hinter dem Fensterbeginn des Plans liegen (zwei Takte), damit der Lauf noch als „aus dem Plan
/// gestartet“ gilt und sein Beginn auf die Slotgrenze gelegt wird. Später gesehene Fenster (Gerät war z. B. aus) beginnen
/// beim echten Einschalten.
const PLAN_START_SNAP_MS: i64 = 60_000;

/// Node `bridge.start(intervalMs = 30_000)`: Takt der Brücke (30 s, Node-Vorgabe).
pub const TICK_MS: f64 = 30_000.0;

/// Name der Zustandsdatei (unter `ctx.paths.state_file`): Beginn des laufenden Geräte-Laufs je Gerät und der Tageszähler.
/// Wird nur bei Beginn und Ende eines Laufs geschrieben (wenig schreiben, `wenig-schreiben-embedded`).
pub const RUNS_STATE_FILE: &str = "eos_device_bridge_runs.json";

/// Ältere Läufe in der Zustandsdatei gelten nach einem Neustart nicht mehr als laufend.
const RUNS_STATE_MAX_AGE_MS: i64 = 24 * 3_600_000;

/// Reservierter Schlüssel im geteilten Zähler-Store ([`EosDeviceBridge::with_appliance_cycles_store`]): eosId → Beginn
/// des laufenden Laufs in UNIX-Sekunden, `0` = beendet. [`crate::eos_service::EosService::push`] trennt ihn ab und legt ihn
/// als `optimizer.applianceRunStartedAt` in den Push-Zustand (Messwert `<eosId>.run_started_at`, EOS `_run_started`).
pub const RUN_STARTED_STORE_KEY: &str = "__runStartedAt";
/// Reservierter Schlüssel im geteilten Zähler-Store: der beim Start aus der Zustandsdatei geladene Stand je **Geräte-ID**
/// (`{cycles: {id: n}, runs: {id: Sekunden}}`); [`merge_restored`] überträgt ihn mit der Zuordnung in den Store je eosId.
pub const RESTORED_STORE_KEY: &str = "__restored";
/// Reservierter Schlüssel im geteilten Zähler-Store: eosIds, deren Gerät ersetzt wurde. Der nächste Push lässt den Planer
/// dessen Meldungen vergessen ([`crate::ohm_engine::OhmEngine::forget_appliance`]) und entfernt den Schlüssel (A-P09-44).
pub const REPLACED_STORE_KEY: &str = "__replaced";

/// Node :186: `getSolution(8 * 24 * 4)` — Stunden des Lösungshorizonts, den die Brücke haben will.
pub const SOLUTION_HOURS: f64 = 8.0 * 24.0 * 4.0;

/// Node `deps.getSolution(hours)`: Quelle der EOS-Lösungszeilen (`{rows, …}`, wie `inspector.getEos`).
/// Injizierbar; Vorgabe: leer — Deferrable-Slots kommen nur aus GENETIC-Läufen und der GENETIC-Lauf ist
/// bewusst noch nicht verdrahtet (A-P09-12), also leerlaufend aber korrekt (außerhalb des Fensters ⇒ AUS).
pub type SolutionSource = Arc<dyn Fn(f64) -> Option<Value> + Send + Sync>;

/// Node `deps.isEvCharging()` (`services/wallbox/ev-charging.js`): `Some(true)` = Wallbox lädt,
/// `Some(false)` = lädt nicht, `None` = unbekannt/nicht verfügbar → normal regeln (Node-Fail-safe,
/// Comment :17–19). Asynchron, weil die echte Quelle ([`ev_charging_source`]) den Baustein
/// `EvChargingProbe` (`dvhub-devices`) über den Port `device_bridge_io` treibt, der die direkte Wallbox abfragen kann.
pub type EvChargingSource = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Option<bool>> + Send>> + Send + Sync>;

/// **Node server.js:2247–2251:** `isEvCharging: createEvChargingProbe({ cfg, evcc,
/// getAdapter: (t) => wallboxAdapterCache.get(t), now })` — die echte Wallbox-Quelle der Brücke: der
/// Baustein `EvChargingProbe` (`services/wallbox/ev-charging.js`) lebt in der Umsetzung des Ports in `dvhub-devices`
/// `device_bridge_io` (`dvhub_devices::bridge_io_port::DevicesBridgeIo::ev_charging` — gleiche Quellen:
/// `wallbox.type` aus der Konfiguration; bei evcc der Poll-Zustand (irgendein Ladepunkt lädt und > 100 W,
/// sonst `false`), bei direkten Boxen der Treiber). Veralteter (> 3 min) oder unbekannter Zustand = `Null`
/// → der Heizstab regelt normal weiter (Node-Fail-safe `eos-device-bridge.js:212–213`). Produktiv-Aufrufer:
/// [`DeviceBridgeService::start`]; Beleg: `tests/eos_device_bridge_heizstab.rs`.
pub fn ev_charging_source(ctx: &Ctx) -> EvChargingSource {
    let pctx = ctx.clone();
    Arc::new(move || {
        let p = pctx.clone();
        Box::pin(async move {
            let now = p.clock.now_ms() as f64;
            // Je Aufruf fresh aus dem Port (dieser Crate hängt nicht von `dvhub-devices` ab): die Umsetzung meldet
            // `{"ok": true, "charging": <bool>}` (Probe bekannt) oder `Value::Null` (unbekannt/veraltet).
            let v = p.ports.device_bridge_io.get().ev_charging(now).await;
            match v.get("charging").and_then(Value::as_bool) {
                Some(charging) if v.get("ok") == Some(&Value::Bool(true)) => Some(charging),
                _ => None,
            }
        })
    })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

use dvhub_types::js::nan_to_zero as or0;

fn device_id(d: &Value) -> String {
    to_js_string(d.get("id"))
}

/// Planfenster des Geräts, in dem `now_ms` liegt (Node `deferrableOnNow(dispatch, eosId, nowMs)`, hier mit Grenzen).
pub fn window_now(dispatch: &ApplianceDispatch, eos_id: &str, now_ms: f64) -> Option<(f64, f64)> {
    dispatch.get(eos_id)?.iter().find(|&&(s, e)| s <= now_ms && now_ms < e).copied()
}

/// Nach so langer Zeit geht ein Befehl erneut hinaus, dem das Gerät mit einer Messung widerspricht und den es nie
/// bestätigt hat (A-P09-47, nur Shelly). Ein gleicher Befehl ist harmlos (Relais, kein Speicher im Gerät).
pub const RESEND_UNCONFIRMED_MS: f64 = 60_000.0;

/// Endpunkt `shelly` (Zustand über den Geräte-Dienst messbar).
fn is_shelly(d: &Value) -> bool {
    d.get("endpoint").and_then(|e| e.get("type")).and_then(Value::as_str) == Some("shelly")
}

/// Ein/Aus, das ein Befehl verlangt (modulierend: Leistung > 0).
fn commanded_on(device: &Value, command: &Value) -> bool {
    if is_modulating(device) {
        let p = to_number(command.get("powerW"));
        p.is_finite() && p > 0.0
    } else {
        command.get("on") == Some(&Value::Bool(true))
    }
}

fn is_modulating(d: &Value) -> bool {
    d.get("kind") == Some(&json!("modulating"))
}

fn endpoint_type(d: &Value) -> Value {
    d.pointer("/endpoint/type").cloned().unwrap_or(Value::Null)
}

/// FehlerText (`r?.error || 'unknown'`).
fn err_text(r: &Value) -> String {
    r.get("error").filter(|e| truthy(Some(e))).map(|e| to_js_string(Some(e))).unwrap_or_else(|| "unknown".into())
}

/// **Node `surplusW(state, alreadyDrawingW, cfg)` (:38–62).** Aktueller PV-Überschuss (W) für einen
/// Heizstab, auf ≥0 geklemmt; der signierte Netzbezug senkt den Wert, damit der Heizstab bei
/// fallender PV drosselt statt Netzstrom zu verheizen. Nichts bekannt → 0 (Fail-safe: kein
/// Überschuss annehmen).
pub fn surplus_w(state: &Value, already_drawing_w: f64, cfg: Option<&Value>) -> f64 {
    let own = or0(already_drawing_w).max(0.0);
    // Nur echter PV-Überschuss (2026-10-04): PV-Leistung, die gerade ins Netz geht, plus die eigene
    // Heizleistung (ohne sie ginge auch die ins Netz) — abzüglich Netzbezug und Akku-Entladung.
    let v = state.get("victron").filter(|v| v.is_object());
    if let Some(v) = v
        && !dvhub_config::js::nullish(v.get("solarToGridW"))
        && !dvhub_config::js::nullish(v.get("gridImportW"))
        && !dvhub_config::js::nullish(v.get("batteryDischargeW"))
    {
        let pv_to_grid = to_number(v.get("solarToGridW"));
        let grid_import = to_number(v.get("gridImportW"));
        let discharge = to_number(v.get("batteryDischargeW"));
        if pv_to_grid.is_finite() && grid_import.is_finite() && discharge.is_finite() {
            return (pv_to_grid + own - grid_import.max(0.0) - discharge.max(0.0)).max(0.0);
        }
    }
    // Ohne aufgeteilte Flüsse: Netzwert, mit dem Vorzeichen der Anlage.
    let grid = to_number(state.get("meter").and_then(|m| m.get("grid_total_w")));
    if !grid.is_finite() {
        return 0.0;
    }
    let export_w = if cfg.and_then(|c| c.get("gridPositiveMeans")).and_then(Value::as_str) == Some("feed_in") { grid } else { -grid };
    (export_w + own).max(0.0)
}

/// Überträgt den beim Start geladenen Stand ([`RESTORED_STORE_KEY`]) mit der Geräte-Zuordnung `id_map` (eosId → Geräte-ID)
/// in den Store je eosId; schon vorhandene Werte der Brücke gelten vor dem gespeicherten Stand. Ohne Zuordnung bleibt der
/// Schlüssel liegen (nächster Push); mit ihr wird er entfernt.
pub fn merge_restored(store: &mut Value, id_map: &Value) {
    let Some(map) = id_map.as_object().filter(|m| !m.is_empty()) else { return };
    let Some(sm) = store.as_object_mut() else { return };
    let Some(restored) = sm.remove(RESTORED_STORE_KEY) else { return };
    for (eos_id, dev) in map {
        let Some(dev) = dev.as_str() else { continue };
        if let Some(n) = restored.get("cycles").and_then(|c| c.get(dev)).filter(|v| v.is_u64()) {
            sm.entry(eos_id.clone()).or_insert_with(|| n.clone());
        }
        if let Some(secs) = restored.get("runs").and_then(|c| c.get(dev)).filter(|v| v.is_i64()) {
            let runs = sm.entry(RUN_STARTED_STORE_KEY).or_insert_with(|| json!({}));
            if let Some(rm) = runs.as_object_mut() {
                rm.entry(eos_id.clone()).or_insert_with(|| secs.clone());
            }
        }
    }
}

/// Gültigkeit der Netzmessung (S13-Planer P1): `meter.ok === false` oder ein `updatedAt`, das mehr als 3 min zurückliegt,
/// machen sie ungültig. Fehlt die Scheibe oder die Angabe, bleibt es wie Node (gültig).
fn meter_valid(state: &Value, now_ms: f64) -> bool {
    let Some(m) = state.get("meter").filter(|m| m.is_object()) else { return true };
    if m.get("ok") == Some(&Value::Bool(false)) {
        return false;
    }
    match m.get("updatedAt").and_then(Value::as_f64) {
        Some(t) if t > 0.0 => now_ms - t <= 180_000.0,
        _ => true,
    }
}

/// Merker der Brücke (Node: Closure-Zustand von `createEosDeviceBridge`).
#[derive(Default)]
struct Mem {
    /// deviceId → (commandKey, monotone Zeit des letzten Sendens). Dedup: derselbe Befehl geht erst wieder hinaus,
    /// wenn das Gerät ihn nach [`RESEND_UNCONFIRMED_MS`] nicht bestätigt hat (A-P09-47).
    last_cmd: HashMap<String, (String, std::time::Instant)>,
    /// deviceId → zuletzt gemessener Schaltzustand (Shelly). Fällt die Rückmeldung aus, gilt er weiter (A-P09-47).
    last_measured: HashMap<String, bool>,
    /// deviceId → Befehl, den das Gerät nach dem Senden frisch bestätigt hat (Shelly-Messung = Befehl, `lastSeen` nach
    /// dem Senden). Unabhängig von `last_cmd`, damit `tick_force` (leert `last_cmd`) einen Eingriff von Hand nicht
    /// übergeht (Codex P2). Jeder Sendeversuch hebt die Bestätigung auf, auch ein gescheiterter (Codex P1).
    confirmed: HashMap<String, String>,
    /// deviceId → `lastSeen` des Geräte-Dienstes beim letzten Sendeversuch (`None`: keine Messung). Erst eine neuere
    /// Rückmeldung (anderes `lastSeen`) bestätigt; Vergleich auf Ungleichheit, damit Korrekturen der Wanduhr nichts
    /// ausmachen (Codex P2).
    /// Mit dem Befehl, der versucht wurde: eine frische passende Rückmeldung bestätigt ihn auch nach einem Sendefehler
    /// oder erst zwischen zwei Takten (Codex P1).
    sent_seen: HashMap<String, (String, Option<f64>)>,
    /// Geräte mit laufendem Lauf (`on_since`), die seit dessen Beginn einmal als AUS gemessen wurden: ein späteres
    /// Einschalten von Hand setzt diesen Lauf nicht fort (Codex P2).
    /// Wert: Wanduhr (ms) der ersten AUS-Messung; endet der Lauf später, zählt er bis dahin (Codex P2).
    stopped_runs: HashMap<String, f64>,
    /// SH-1: deviceId → Befehl, gegen den jemand das Gerät von Hand umgeschaltet hat. Solange DVhub denselben Befehl
    /// will, sendet es nichts; ein anderer Befehl (Fensterende) hebt das auf.
    manual: HashMap<String, String>,
    /// deviceId → Ende (Wanduhr ms) des Planfensters, in dem der Eingriff von Hand erkannt wurde: danach ist er vorbei,
    /// auch wenn DVhub den AUS-Befehl dazwischen nie gesendet hat (Pause über die Lücke, Codex P2).
    manual_until: HashMap<String, f64>,
    /// deviceId → Ende des aktuellen Planfensters (aus dem Takt), für `manual_until`.
    window_end: HashMap<String, f64>,
    /// deviceId → letzte **erfolgreich gestellte** Heizleistung. Zwei Consumer: (a) Überschuss-Ramp
    /// (`surplus_w` zählt die eigene Leistung als Übersschuss mit); (b) Node `lastPower`
    /// (eos-device-bridge.js:234) — die Tagesenergie zählt VOR dem Schalten mit diesem Wert; schlägt das
    /// Schalten fehl, bleibt der Wert die „gehaltene“ Leistung.
    last_power: HashMap<String, f64>,
    /// Heizstäbe, deren letzter Befehl scheiterte: ihre gehaltene Leistung steht anderen Stäben nicht zur Verfügung.
    heater_unconfirmed: std::collections::HashSet<String>,
    /// deviceId → zuletzt gesteuertes (normalisiertes) Gerät.
    last_device: HashMap<String, Value>,
    last_status: Vec<Value>,
    last_tick_at: Option<f64>,
    /// Node `lastHeaterTickMs` (eos-device-bridge.js:85): nur am Ende eines normalen Takts gesetzt, nicht im
    /// Lese-Modus, im Not-Halt oder ohne Geräte (die kehren vorher zurück) — anders als `last_tick_at`.
    last_heater_tick_at: Option<f64>,
    last_error: Option<String>,
    /// deviceId → ms seit an (Node `onSince`, Teil von `trackCycle`).
    on_since: HashMap<String, i64>,
    /// deviceId → Ende des Planfensters, in dem der laufende Lauf zuletzt lag (A-P09-45).
    run_window_end: HashMap<String, f64>,
    /// deviceId → Ende des letzten vollständigen Laufs: der Rest seines Fensters startet das Gerät nicht erneut (A-P09-45).
    run_done_at: HashMap<String, f64>,
    /// deviceId → Endpunkt, zu dem Läufe und Zähler gehören (auch in der Zustandsdatei, A-P09-44).
    run_endpoint: HashMap<String, Value>,
    /// deviceId → Kennung der Lösung, die noch für das ersetzte Gerät gerechnet ist (A-P09-44).
    stale_sol: HashMap<String, Option<u64>>,
    /// Der Stand von `on_since`/`cycles` ist aus der Zustandsdatei geladen (einmal je Prozess, beim ersten Takt).
    runs_loaded: bool,
    /// Der zuletzt gezählte Tag (Node `cycles.day`, `localDay` in der Konfig-Zeitzone).
    cycles_day: Option<String>,
    /// deviceId → heute abgeschlossene Läufe (Node `cycles.byDevice`).
    cycles: HashMap<String, u64>,
    /// deviceId → (Ortsdatum, Wh) der Tagesenergie-Zählung (Node `trackHeaterEnergy`,
    /// `state.optimizer.heaterEnergyToday`; [`EosDeviceBridge::track_heater_energy`]).
    heater_energy: HashMap<String, (String, f64)>,
    /// Kennung der zuletzt gesehenen Lösung und die Geräte-Zuordnung, unter der sie zuerst gesehen wurde.
    sol_map: Option<(u64, Value)>,
    /// deviceId → (alter Endpunkt, gescheiterte Rücknahmen) beim Endpunktwechsel.
    ep_stop_tries: HashMap<String, (Value, u32)>,
}

/// Die Brücke (Node `createEosDeviceBridge(deps)`).
pub struct EosDeviceBridge {
    ctx: Ctx,
    /// Node `isReadOnlyMode()`: das Tor trägt den Nur-Lese-Modus.
    read_only: Arc<dyn Fn() -> bool + Send + Sync>,
    mem: Mutex<Mem>,
    /// Node `state.optimizer` – der von der Brücke geschriebene Teil (`devicePlan`, Node :243).
    opt: Mutex<Value>,
    /// Spiegel in die echte Scheibe `optimizer` (Mobile-Publisher liest `devicePlan` aus dem geteilten
    /// State; Node :243 `state.optimizer.devicePlan = devicePlan`).
    mirror: crate::eos_devices::OptimizerMirror,
    /// Geteilter Geräte-Plan-Store (Q10/H1, A-P09-26): [`crate::services`] teilt ihn
    /// ([`crate::optimizer::OptimizerService::device_plan`]) mit dem Optimierer-Dienst; [`EosService`](crate::eos_service::EosService)
    /// liest ihn beim Spiegeln in die `optimizer`-Scheibe — so erreicht der Plan die Scheibe auch dann,
    /// wenn der Optimierer-Dienst die Scheibe hält (dann ist `mirror` wegen `AlreadyClaimed` träge).
    device_plan: Arc<Mutex<Option<Value>>>,
    /// Geteilter Zähler-Store für die Laufzählung (M1, A-P09-26): [`EosDeviceBridge::track_cycle`] schreibt
    /// `applianceCyclesToday` je eosId hinein; [`crate::eos_service::EosService::push`] legt den Stand in den
    /// Push-Zustand, damit `eos_push::push_once` ihn liest (`appliance_deadlines`, `<eosId>.cycles_completed`).
    /// Wie Node das gemeinsame `state`-Objekt teilt (eos-device-bridge.js :120–125). Vorgabe: keiner →
    /// die Zählung bleibt im Zustands-Spiegel der Brücke.
    appliance_cycles: Arc<Mutex<Option<Value>>>,
    /// Geteilter Store der Tagesenergie je Heizstab (A-P09-26/N1): [`EosDeviceBridge::track_heater_energy`]
    /// schreibt `heaterEnergyToday[id] = {date, wh}` hinein; [`crate::eos_service::EosService::push`] legt den
    /// Stand als `optimizer.heaterEnergyToday` in den Push-Zustand — `eos_push::push_once` liest ihn als
    /// `deliveredToday` für die Heizstab-Reservierung (:409). Vorgabe: keiner → bleibt im Zustands-Spiegel.
    heater_energy: Arc<Mutex<Option<Value>>>,
    /// Node `deps.getSolution` (:186): Lösungszeilen für den deferrable-Dispatch; Vorgabe leer (A-P09-12).
    solution: SolutionSource,
    /// Node `deps.isEvCharging` (:209–213): Wallbox-Abfrage für `pauseWhileEvCharging`; Vorgabe: keine.
    ev_charging: Option<EvChargingSource>,
    /// Ein laufender Takt (Node `inflight`): [`Self::tick`] überspringt wenn busy,
    /// [`Self::emergency_stop`] wartet ihn ab.
    run: tokio::sync::Mutex<()>,
}

/// Gemeinsame Eingaben eines Takts für die Teilschritte von `tick_inner`.
struct TickCtx<'a> {
    enabled: &'a [Value],
    state: &'a Value,
    cfg: &'a Value,
    now: f64,
    dt_ms: f64,
    heater_tz: &'a str,
}

impl EosDeviceBridge {
    /// Nur-Lese-Quelle aus dem Tor (Node `isReadOnlyMode()`). Das 2. Argument bleibt für die unveränderlichen
    /// Beleg-Tests da (sie übergeben einen Attrappen-Aktor); der Schalt-Weg der Brücke läuft über den Port
    /// `device_bridge_io` (dieser Crate hängt nicht von `dvhub-devices` ab) und holt die Umsetzung je Aufruf frisch —
    /// das Argument selbst wird nicht mehr benutzt.
    pub fn new<I>(ctx: Ctx, _legacy_io: I) -> Self {
        let gate_ctx = ctx.clone();
        // Scheibe `optimizer` einmal hier claimen (Node :243-Spiegel, siehe `OptimizerMirror`).
        let mirror = crate::eos_devices::OptimizerMirror::new(&ctx);
        Self {
            ctx,
            read_only: Arc::new(move || gate_ctx.gate.is_read_only()),
            mem: Mutex::new(Mem::default()),
            opt: Mutex::new(json!({})),
            mirror,
            device_plan: Arc::new(Mutex::new(None)),
            appliance_cycles: Arc::new(Mutex::new(None)),
            heater_energy: Arc::new(Mutex::new(None)),
            solution: Arc::new(|_| None),
            ev_charging: None,
            run: tokio::sync::Mutex::new(()),
        }
    }

    /// Nur-Lese-Quelle ersetzen (Tests ohne Nur-Lese-Tor).
    pub fn with_read_only(mut self, f: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.read_only = Arc::new(f);
        self
    }

    /// Lösungszeilen-Quelle ersetzen. Produktiv-Aufrufer: [`DeviceBridgeService::start`] — löst auf den
    /// Lösungs-Store des Optimierer-Dienstes auf (Node `server.js:2241`
    /// `getSolution: () => ctx.eosMonitor.latestSolution()`); Tests: aufgezeichnete Zeilen.
    pub fn with_solution_source(mut self, f: impl Fn(f64) -> Option<Value> + Send + Sync + 'static) -> Self {
        self.solution = Arc::new(f);
        self
    }

    /// Wallbox-Quelle ersetzen (Node `deps.isEvCharging`) — synchron; Produktiv-Aufrufer: Test-Belege
    /// (`tests/eos_device_bridge.rs`). Der echte Dienst-Start nimmt [`ev_charging_source`].
    pub fn with_ev_charging(mut self, f: impl Fn() -> Option<bool> + Send + Sync + 'static) -> Self {
        self.ev_charging = Some(Arc::new(move || Box::pin(std::future::ready(f()))));
        self
    }

    /// Asynchrone Wallbox-Quelle setzen. Produktiv-Aufrufer: [`DeviceBridgeService::start`] —
    /// [`ev_charging_source`] (Node `server.js:2247–2251`, [`EvChargingProbe`]).
    pub fn with_ev_charging_source(mut self, src: EvChargingSource) -> Self {
        self.ev_charging = Some(src);
        self
    }

    /// Geteilten Geräte-Plan-Store setzen (Q10/H1, A-P09-26). Produktiv-Aufrufer: [`DeviceBridgeService::start`]
    /// — [`crate::services`] teilt [`crate::optimizer::OptimizerService::device_plan`]; [`EosService`](crate::eos_service::EosService)
    /// liest den Store beim Spiegeln in die `optimizer`-Scheibe.
    pub fn with_device_plan_store(mut self, store: Arc<Mutex<Option<Value>>>) -> Self {
        self.device_plan = store;
        self
    }

    /// Geteilten Zähler-Store setzen (M1, A-P09-26). Produktiv-Aufrufer: [`DeviceBridgeService::start`] —
    /// [`crate::services`] teilt [`crate::optimizer::OptimizerService::appliance_cycles`];
    /// [`crate::eos_service::EosService::push`] legt den Stand je Push als `applianceCyclesToday` in den
    /// Zustand, den `eos_push::push_once` liest.
    pub fn with_appliance_cycles_store(mut self, store: Arc<Mutex<Option<Value>>>) -> Self {
        self.appliance_cycles = store;
        self
    }

    /// Geteilten Store der Tagesenergie je Heizstab setzen (A-P09-26/N1). Produktiv-Aufrufer:
    /// [`DeviceBridgeService::start`] — [`crate::services`] teilt [`crate::optimizer::OptimizerService::heater_energy`];
    /// [`crate::eos_service::EosService::push`] legt den Stand als `optimizer.heaterEnergyToday` in den Push-Zustand,
    /// den `eos_push::push_once` als `deliveredToday` liest (Node: `heater-load-reservation.js` über das
    /// gemeinsame `state`-Objekt).
    pub fn with_heater_energy_store(mut self, store: Arc<Mutex<Option<Value>>>) -> Self {
        self.heater_energy = store;
        self
    }

    /// Node liest `state?.optimizer?.eosApplianceIdMap` (`eos-device-bridge.js:191`) — die Zuordnung
    /// eosId → DVhub-Geräte-ID, die beim Geräte-Push entsteht (GENETIC-Pfad, A-P09-12). Produktiv-Aufrufer:
    /// der Brücken-Takt (`tick_inner`) zieht sie je Takt aus der Scheibe `optimizer` in den Zustands-Spiegel
    /// der Brücke; bis der GENETIC-Pfad liefert, bleibt sie leer (deferrable schaltet dann AUS, :202).
    pub fn set_eos_appliance_id_map(&self, map: &Value) {
        let mut g = lock(&self.opt);
        if !g.is_object() {
            *g = json!({});
        }
        if let Some(m) = g.as_object_mut() {
            m.insert("eosApplianceIdMap".into(), map.clone());
        }
    }

    /// Node `state` – der von der Brücke geschriebene Teil; der Geräte-Plan steht unter
    /// `state.optimizer.devicePlan` (Node :243).
    pub fn state(&self) -> Value {
        json!({"optimizer": lock(&self.opt).clone()})
    }

    /// Node `getStatus()`.
    pub fn get_status(&self) -> Value {
        let m = lock(&self.mem);
        json!({
            "lastTickAt": m.last_tick_at.map_or(Value::Null, |t| json!(crate::jsv::iso(t as i64))),
            "lastError": m.last_error.clone().map_or(Value::Null, Value::String),
            "devices": json!(m.last_status),
        })
    }

    /// Der Zustands-Auszug, den Node aus dem live-Objekt liest: `state.victron`/`state.meter`
    /// (Überschuss) und `state.ctrl` (Not-Halt-Sperre).
    fn live_state(&self) -> Value {
        json!({
            "victron": (*self.ctx.state.get(Slice::Victron)).clone(),
            "meter": (*self.ctx.state.get(Slice::Meter)).clone(),
            "ctrl": (*self.ctx.state.get(Slice::Ctrl)).clone(),
        })
    }

    /// Node `state?.ctrl?.discretionaryWritesPaused === true` (Not-Halt: Zustand lesen, nie anfassen).
    fn paused(state: &Value) -> bool {
        state.get("ctrl").and_then(|c| c.get("discretionaryWritesPaused")) == Some(&Value::Bool(true))
    }

    fn log(&self, kind: &str, data: Value) {
        let sev = if kind.ends_with("_error") { Severity::Warn } else { Severity::Info };
        self.ctx.events.push(kind, data, sev);
    }

    fn set_device_plan(&self, plan: &Value) {
        {
            let mut g = lock(&self.opt);
            if !g.is_object() {
                *g = json!({});
            }
            if let Some(m) = g.as_object_mut() {
                m.insert("devicePlan".into(), plan.clone());
            }
        }
        // Node :243 im geteilten State: `state.optimizer.devicePlan` (Mobile-Publisher `build_optimizer_plan`).
        // Geteilter Store für den Optimierer-Dienst (Q10/H1, A-P09-26): `EosService::mirror` schreibt ihn
        // als `devicePlan` in die Scheibe — auch dann, wenn der Optimierer die Scheibe hält.
        *lock(&self.device_plan) = Some(plan.clone());
        self.mirror.set_device_plan(plan);
    }

    /// Protokoll-Daten `{ id, kind, endpoint, …command }` (Node-Spread).
    fn cmd_event_data(device: &Value, command: &Value) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("id".into(), device.get("id").cloned().unwrap_or(Value::Null));
        m.insert("kind".into(), device.get("kind").cloned().unwrap_or(Value::Null));
        m.insert("endpoint".into(), endpoint_type(device));
        if let Some(c) = command.as_object() {
            for (k, v) in c {
                m.insert(k.clone(), v.clone());
            }
        }
        m
    }

    /// Gemessener Schaltzustand, wo das Gerät einen liefert: Shelly-Endpunkt über den Geräte-Dienst (`output` der
    /// letzten Abfrage, nur online), mit `lastSeen` (Wanduhr ms; fehlt die Angabe, gilt die Messung als frisch).
    /// MQTT-Endpunkte melden nichts zurück → `None`.
    fn measured(&self, device: &Value) -> Option<(bool, f64)> {
        if !is_shelly(device) {
            return None;
        }
        let ep = device.get("endpoint")?;
        let sid = ep.get("shellyDeviceId").and_then(Value::as_str)?;
        let devices = self.ctx.ports.device_service.get().devices()?;
        let d = devices.iter().find(|d| d.get("id").and_then(Value::as_str) == Some(sid))?;
        if d.get("online") != Some(&Value::Bool(true)) {
            return None;
        }
        let on = d.get("output").and_then(Value::as_bool)?;
        Some((on, d.get("lastSeen").and_then(Value::as_f64).unwrap_or(f64::INFINITY)))
    }

    /// Bestätigt das Gerät `want_on` mit einer Messung nach dem letzten Sendeversuch? Dann gilt `key` als bestätigt.
    /// `sample` ist die Messung, auf der auch die übrige Entscheidung des Takts beruht (Codex P2: nicht neu abfragen).
    /// Solange ein Eingriff von Hand gilt, wird nichts bestätigt (Codex P2).
    fn confirm_if_fresh(&self, sample: Option<(bool, f64)>, id: &str, key: &str, want_on: bool) {
        let mut m = lock(&self.mem);
        if m.manual.contains_key(id) {
            return;
        }
        let Some(before) = m.sent_seen.get(id).filter(|(k, _)| k == key).map(|(_, b)| *b) else { return };
        let fresh = |seen: f64| seen.is_infinite() || before.is_none_or(|b| seen != b);
        if sample.is_some_and(|(on, seen)| on == want_on && fresh(seen)) {
            m.confirmed.insert(id.to_string(), key.to_string());
        }
    }

    /// Node `actuate(device, command)`: Not-Halt mitten im Takt → nichts mehr schalten; Dedup
    /// über `commandKey`; bei Erfolg Merker setzen und `device_command` protokollieren.
    async fn actuate(&self, device: &Value, command: &Value) -> Value {
        if Self::paused(&self.live_state()) {
            return json!({"ok": false, "skipped": "paused"});
        }
        let id = device_id(device);
        // S13-Planer P1 „Endpunktwechsel“: ändert sich der Endpunkt bei gleicher ID, nimmt die Brücke zuerst den
        // bisherigen Endpunkt zurück (AUS/0 W) und baut erst danach den Befehlsmerker für den neuen auf. Scheitert die
        // Rücknahme, bleibt der alte Stand stehen und der nächste Takt versucht es erneut.
        let old = lock(&self.mem).last_device.get(&id).cloned();
        if let Some(old) = old.filter(|o| o.get("endpoint") != device.get("endpoint")) {
            let off = if is_modulating(&old) { json!({"powerW": 0}) } else { json!({"on": false}) };
            {
                let mut m = lock(&self.mem);
                m.confirmed.remove(&id);
                m.sent_seen.remove(&id);
                m.manual.remove(&id);
                m.manual_until.remove(&id);
                m.last_cmd.remove(&id);
            }
            let r = self.ctx.ports.device_bridge_io.get().actuate(&old, &off).await;
            let mut data = Self::cmd_event_data(&old, &off);
            let old_ep = old.get("endpoint").cloned().unwrap_or(Value::Null);
            if r.get("ok") != Some(&Value::Bool(true)) {
                // Höchstens 3 Versuche über 3 Takte (Zähler je Gerät und altem Endpunkt): ein alter Endpunkt, der nie mehr
                // antwortet (neue IP), darf das Gerät nicht dauerhaft sperren. Danach Warnung und weiter mit dem neuen.
                let tries = {
                    let mut m = lock(&self.mem);
                    let e = m.ep_stop_tries.entry(id.clone()).or_insert((old_ep.clone(), 0));
                    if e.0 != old_ep {
                        *e = (old_ep.clone(), 0);
                    }
                    e.1 += 1;
                    e.1
                };
                data.insert("error".into(), json!(err_text(&r)));
                if tries < 3 {
                    self.log("device_stop_error", Value::Object(data));
                    return r;
                }
                data.insert("attempts".into(), json!(tries));
                self.ctx.events.push("device_endpoint_switch_unstopped", Value::Object(data), Severity::Warn);
            } else {
                self.log("device_stopped_on_removal", Value::Object(data));
            }
            let mut m = lock(&self.mem);
            m.ep_stop_tries.remove(&id);
            m.last_cmd.remove(&id);
            m.last_power.remove(&id);
            // Neuer Endpunkt: Messung, Bestätigung und Eingriff von Hand gehörten zum alten Gerät (Codex dev/1.1 P2).
            m.last_measured.remove(&id);
            m.confirmed.remove(&id);
            m.sent_seen.remove(&id);
            m.manual.remove(&id);
            m.manual_until.remove(&id);
        }
        lock(&self.mem).last_device.insert(id.clone(), device.clone());
        let key = self.ctx.ports.device_bridge_io.get().command_key(device, command);
        // Abstände monoton (Clock-Vertrag): ein Sprung der Wanduhr verzögert oder verdoppelt keine Wiederholung.
        let now = self.ctx.clock.mono();
        let want_on = commanded_on(device, command);
        // SH-1: hat jemand das Gerät nach einem bestätigten Befehl von Hand umgeschaltet, gilt das bis zum nächsten
        // anderen Befehl (Ende des Planfensters bzw. Laufs); erst dann schaltet DVhub wieder.
        {
            let mut m = lock(&self.mem);
            match m.manual.get(&id) {
                Some(k) if *k == key => return json!({"unchanged": true, "manual": true, "command": command}),
                Some(_) => {
                    m.manual.remove(&id);
                    m.manual_until.remove(&id);
                }
                None => {}
            }
        }
        let sample = self.measured(device);
        let measured = sample.map(|(on, _)| on);
        // Versuchter Befehl, Gerät meldet ihn frisch: bestätigt, auch ohne erfolgreiche Antwort (Codex P1).
        self.confirm_if_fresh(sample, &id, &key, want_on);
        let confirmed = lock(&self.mem).confirmed.get(&id) == Some(&key);
        if confirmed && measured.is_none_or(|x| x == want_on) {
            // Bestätigt und unverändert (oder gerade ohne Rückmeldung): nichts senden, auch nach `tick_force` oder einem
            // Sendefehler (Codex P1).
            return json!({"unchanged": true, "command": command});
        }
        // SH-1: Das Gerät hatte diesen Befehl bestätigt und meldet jetzt das Gegenteil, ohne dass DVhub umgeschaltet hat
        // → Eingriff von Hand. Gilt auch nach `tick_force`, das `last_cmd` leert (Codex P2).
        if confirmed && let Some(x) = measured.filter(|x| *x != want_on) {
            if !want_on {
                // Jemand hat ein Gerät eingeschaltet, das DVhub aus haben will: wie Node nicht erneut ausschalten. Kein
                // Merker: der AUS-Befehl bleibt außerhalb der Fenster lange derselbe, ein Merker würde jedes spätere
                // Ausschalten verhindern (Codex P1). Der nächste andere Befehl gilt normal.
                return json!({"unchanged": true, "command": command});
            }
            {
                let mut m = lock(&self.mem);
                m.confirmed.remove(&id);
                // Die Bestätigung des alten Befehls darf nicht aus einer Zwischenmessung zurückkommen (Codex P2).
                m.sent_seen.remove(&id);
                m.manual.insert(id.clone(), key);
                match m.window_end.get(&id).copied() {
                    Some(end) => m.manual_until.insert(id.clone(), end),
                    None => m.manual_until.remove(&id),
                };
            }
            let mut data = Self::cmd_event_data(device, command);
            data.insert("measuredOn".into(), json!(x));
            data.insert("at".into(), json!(self.ctx.clock.now_ms()));
            self.log("device_manual_override", Value::Object(data));
            return json!({"unchanged": true, "manual": true, "command": command});
        }
        let sent_at = lock(&self.mem).last_cmd.get(&id).filter(|(k, _)| *k == key).map(|(_, at)| *at);
        let mut resend_measured = None;
        if let Some(at) = sent_at {
            // A-P09-47: Gleicher Befehl. Nur wo das Gerät seinen Zustand meldet (Shelly), lässt sich ein verlorener
            // Befehl von einem Eingriff von Hand (oben) unterscheiden:
            // * Messung = Befehl → nichts senden; mit frischer Messung gilt er als bestätigt.
            // * Messung ≠ Befehl, nie bestätigt → verlorener Befehl: nach RESEND_UNCONFIRMED_MS erneut.
            // Ohne Messung (MQTT, Shelly offline) nichts erneut senden, wie Node.
            let waited_ms = now.saturating_duration_since(at).as_secs_f64() * 1000.0;
            match measured {
                Some(x) if x == want_on => {
                    return json!({"unchanged": true, "command": command});
                }
                Some(_) if waited_ms >= RESEND_UNCONFIRMED_MS => resend_measured = measured,
                _ => return json!({"unchanged": true, "command": command}),
            }
        }
        let seen_before = self.measured(device).map(|(_, seen)| seen);
        {
            let mut m = lock(&self.mem);
            m.confirmed.remove(&id);
            m.sent_seen.insert(id.clone(), (key.clone(), seen_before));
        }
        let r = self.ctx.ports.device_bridge_io.get().actuate(device, command).await;
        if r.get("ok") == Some(&Value::Bool(true)) {
            lock(&self.mem).last_cmd.insert(id.clone(), (key.clone(), now));
            // Shelly liest nach dem Schalten den Zustand neu: bestätigt er gleich, zählt ein späteres Umschalten als
            // Eingriff von Hand (SH-1).
            self.confirm_if_fresh(self.measured(device), &id, &key, want_on);
            let mut m = lock(&self.mem);
            // Wiederholung eines verlorenen Befehls (nur Shelly, Gerät meldet den anderen Zustand).
            if let Some(measured_on) = resend_measured {
                drop(m);
                let mut data = Self::cmd_event_data(device, command);
                data.insert("measuredOn".into(), json!(measured_on));
                self.log("device_command_resent", Value::Object(data));
                return r;
            }
            if is_modulating(device) {
                let p = to_number(command.get("powerW"));
                m.last_power.insert(id, if p.is_nan() { 0.0 } else { p });
            }
            drop(m);
            let data = Self::cmd_event_data(device, command);
            self.log("device_command", Value::Object(data));
        } else {
            // Ein anderer Befehl scheiterte womöglich nur an der Antwort: der alte Merker beschreibt das Gerät nicht mehr
            // sicher, der nächste Takt sendet neu (Codex P1). Meldet das Gerät frisch den gewollten Zustand, kam er an
            // und gilt als bestätigt (Codex P2).
            self.confirm_if_fresh(self.measured(device), &id, &key, want_on);
            {
                let mut m = lock(&self.mem);
                if m.last_cmd.get(&id).is_some_and(|(k, _)| *k != key) {
                    m.last_cmd.remove(&id);
                }
            }
            let mut data = Self::cmd_event_data(device, command);
            data.insert("error".into(), json!(err_text(&r)));
            self.log("device_command_error", Value::Object(data));
        }
        r
    }

    /// Node `stopDropped(activeIds)`: ein Gerät, das deaktiviert/gelöscht wurde, darf nicht in
    /// seinem letzten Zustand hängen bleiben — vor dem Vergessen einmal AUS/0 W senden.
    async fn stop_dropped(&self, active: &HashSet<String>) {
        let pairs: Vec<(String, Value)> = {
            let m = lock(&self.mem);
            m.last_device.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        for (id, dev) in pairs {
            if active.contains(&id) {
                continue;
            }
            let off = if is_modulating(&dev) { json!({"powerW": 0}) } else { json!({"on": false}) };
            // Vor dem Versuch: auch ein AUS mit verlorener Antwort hebt die alte Bestätigung und den Sendemerker auf (Codex P2).
            {
                let mut m = lock(&self.mem);
                m.confirmed.remove(&id);
                m.sent_seen.remove(&id);
                m.manual.remove(&id);
                m.manual_until.remove(&id);
                // Ein teilweise umgesetztes AUS (MQTT: Leistung 0 gesendet, Schalter nicht) darf den alten Befehl nicht
                // als gesendet stehen lassen (Codex P2).
                m.last_cmd.remove(&id);
            }
            let r = self.ctx.ports.device_bridge_io.get().actuate(&dev, &off).await;
            let ok = r.get("ok") == Some(&Value::Bool(true));
            let mut data = Self::cmd_event_data(&dev, &off);
            if ok {
                self.log("device_stopped_on_removal", Value::Object(data));
            } else {
                data.insert("error".into(), json!(err_text(&r)));
                self.log("device_stop_error", Value::Object(data));
            }
            // Nur vergessen, wenn der Stopp durchkam — sonst nächsten Takt erneut versuchen.
            if ok {
                let had_run = {
                    let mut m = lock(&self.mem);
                    m.last_device.remove(&id);
                    m.last_cmd.remove(&id);
                    m.last_measured.remove(&id);
                    m.confirmed.remove(&id);
                    m.sent_seen.remove(&id);
                    m.manual.remove(&id);
                    m.manual_until.remove(&id);
                    m.last_power.remove(&id);
                    m.stopped_runs.remove(&id);
                    m.on_since.remove(&id).is_some()
                };
                // Ein abgeschaltetes Gerät behält keinen Laufbeginn: bei erneutem Einschalten sonst „läuft noch“
                // (Befund 17fcd00cf P2-4). Der Lauf zählt nicht als abgeschlossen.
                if had_run {
                    self.save_runs();
                    let eos_ids: Vec<String> = lock(&self.opt)
                        .get("eosApplianceIdMap")
                        .and_then(Value::as_object)
                        .map(|m| m.iter().filter(|(_, v)| v.as_str() == Some(id.as_str())).map(|(k, _)| k.clone()).collect())
                        .unwrap_or_default();
                    for eos_id in eos_ids {
                        self.report_run_started(&eos_id, 0);
                    }
                }
            }
        }
    }

    /// Lädt den Stand der laufenden Läufe und des Tageszählers einmal aus der Zustandsdatei: ein DVhub-Neustart mitten im
    /// Lauf behält so den echten Beginn (sonst würde der Lauf mit dem Neustart als neu begonnen gemeldet).
    fn load_runs_once(&self, now_ms: i64, time_zone: &str) {
        {
            let mut m = lock(&self.mem);
            if m.runs_loaded {
                return;
            }
            m.runs_loaded = true;
        }
        let Ok(text) = dvhub_core::durable::read(&self.ctx.paths.state_file(RUNS_STATE_FILE)) else { return };
        let Ok(v) = serde_json::from_slice::<Value>(&text) else { return };
        let mut m = lock(&self.mem);
        if let Some(eps) = v.get("endpoints").and_then(Value::as_object) {
            for (id, ep) in eps {
                m.run_endpoint.entry(id.clone()).or_insert_with(|| ep.clone());
            }
        }
        if let Some(runs) = v.get("runs").and_then(Value::as_object) {
            for (id, ms) in runs {
                let Some(ms) = ms.as_i64() else { continue };
                if ms > 0 && ms <= now_ms && now_ms - ms <= RUNS_STATE_MAX_AGE_MS {
                    m.on_since.entry(id.clone()).or_insert(ms);
                }
            }
        }
        let today = crate::tz::local_date(now_ms, time_zone);
        if v.get("day").and_then(Value::as_str) == Some(today.as_str()) {
            if let Some(c) = v.get("cycles").and_then(Value::as_object) {
                for (id, n) in c {
                    if let Some(n) = n.as_u64() {
                        m.cycles.entry(id.clone()).or_insert(n);
                    }
                }
            }
            m.cycles_day = Some(today);
        }
    }

    /// S13-Planer P1 „Neustart“: den gespeicherten Stand (Laufbeginne, Tageszähler) vor dem ersten EOS-Push laden und im
    /// geteilten Store bereitlegen. Die Zuordnung Geräte-ID → eosId kennt erst der Dienst, der pusht ([`merge_restored`]).
    pub fn publish_restored(&self) {
        let cfg = self.ctx.config.current().effective_config.clone();
        let tz = cfg.get("timeZone").and_then(Value::as_str).unwrap_or(crate::tz::BERLIN).to_string();
        self.load_runs_once(self.ctx.clock.now_ms(), &tz);
        // Während DVhub aus war ersetzte Geräte: ihr Stand geht nicht erst an den Planer (A-P09-44).
        for d in self.ctx.ports.device_bridge_io.get().schedulable_devices(&cfg).0 {
            self.forget_if_replaced(&d, None, None);
        }
        let (cycles, runs) = {
            let m = lock(&self.mem);
            let runs: Map<String, Value> = m.on_since.iter().map(|(k, v)| (k.clone(), json!(v.div_euclid(1000)))).collect();
            (json!(m.cycles), runs)
        };
        if runs.is_empty() && cycles.as_object().is_none_or(Map::is_empty) {
            return;
        }
        let mut shared = lock(&self.appliance_cycles);
        let st = shared.get_or_insert_with(|| json!({}));
        if let Some(sm) = st.as_object_mut() {
            sm.insert(RESTORED_STORE_KEY.into(), json!({"cycles": cycles, "runs": runs}));
        }
    }

    /// Ein Gerät mit anderem Endpunkt unter gleicher Kennung ist ein anderes Gerät (A-P09-44): laufender Lauf und Zähler des
    /// alten gelten nicht. `sol` = Kennung der gerade geltenden Lösung; sie ist noch für das alte Gerät gerechnet.
    fn forget_if_replaced(&self, d: &Value, eos_id: Option<&str>, sol: Option<u64>) {
        let id = device_id(d);
        let endpoint = d.get("endpoint").cloned().unwrap_or(Value::Null);
        {
            let mut m = lock(&self.mem);
            match m.run_endpoint.insert(id.clone(), endpoint.clone()) {
                Some(old) if old != endpoint => {}
                _ => return,
            }
            m.on_since.remove(&id);
            m.stopped_runs.remove(&id);
            m.cycles.remove(&id);
            m.run_window_end.remove(&id);
            m.run_done_at.remove(&id);
            m.stale_sol.insert(id.clone(), sol);
            m.last_measured.remove(&id);
            m.confirmed.remove(&id);
            m.sent_seen.remove(&id);
            m.manual.remove(&id);
            m.manual_until.remove(&id);
        }
        self.save_runs();
        self.log("device_replaced", json!({"id": id}));
        let Some(eos_id) = eos_id else { return };
        if let Some(runs) = lock(&self.opt).pointer_mut("/applianceRunStartedAt").and_then(Value::as_object_mut) {
            runs.remove(eos_id);
        }
        let mut shared = lock(&self.appliance_cycles);
        let st = shared.get_or_insert_with(|| json!({}));
        if let Some(runs) = st.get_mut(RUN_STARTED_STORE_KEY).and_then(Value::as_object_mut) {
            runs.remove(eos_id);
        }
        for kind in ["cycles", "runs"] {
            if let Some(r) = st.get_mut(RESTORED_STORE_KEY).and_then(|r| r.get_mut(kind)).and_then(Value::as_object_mut) {
                r.remove(&id);
            }
        }
        if let Some(sm) = st.as_object_mut() {
            sm.insert(eos_id.to_string(), json!(0));
            if let Some(l) = sm.entry(REPLACED_STORE_KEY).or_insert_with(|| json!([])).as_array_mut() {
                l.push(json!(eos_id));
            }
        }
    }

    /// Soll das Gerät jetzt laufen? Das Planfenster gilt im Slotraster; ein begonnener Lauf endet aber erst nach seiner
    /// Laufzeit (A-P09-45): beginnt er mitten im Slot, läuft er um den Rest eines Slots über das Fenster hinaus, und der
    /// Rest eines zu langen Fensters startet ihn nicht erneut. Verschwindet das Fenster vorher, ist das ein Abbruch.
    fn run_on(&self, d: &Value, window: Option<(f64, f64)>, slot_ms: f64, now: f64) -> bool {
        let id = device_id(d);
        let mut m = lock(&self.mem);
        let Some(since) = m.on_since.get(&id).map(|s| *s as f64) else {
            let done = m.run_done_at.get(&id).copied();
            return window.is_some_and(|(start, _)| done.is_none_or(|at| start >= at));
        };
        let end = since + planned_duration_h(d.get("plan")) * 3_600_000.0;
        if now >= end {
            return false;
        }
        if let Some((_, window_end)) = window {
            m.run_window_end.insert(id, window_end);
            return true;
        }
        m.run_window_end.get(&id).is_some_and(|&w| now >= w && end - w < slot_ms)
    }

    /// Schreibt Beginn der laufenden Läufe und Tageszähler atomar (nur bei Beginn/Ende eines Laufs).
    fn save_runs(&self) {
        let doc = {
            let m = lock(&self.mem);
            json!({"day": m.cycles_day, "cycles": m.cycles, "runs": m.on_since, "endpoints": m.run_endpoint})
        };
        // Nur vormerken: der Takt hält dabei die Sperre, auf die [`Self::emergency_stop`] wartet.
        let ctx = self.ctx.clone();
        dvhub_core::durable::later(
            &self.ctx.paths.state_file(RUNS_STATE_FILE),
            Some(doc.to_string().into_bytes()),
            false,
            dvhub_core::durable::Flush::Skip,
            move |e| {
                ctx.events.push("device_runs_save_error", json!({"error": e}), Severity::Warn);
            },
        );
    }

    /// Beginn des laufenden Laufs (Sekunden, `0` = kein Lauf) je eosId in Push-Zustand und geteilten Store legen.
    fn report_run_started(&self, eos_id: &str, secs: i64) {
        let mut g = lock(&self.opt);
        if !g.is_object() {
            *g = json!({});
        }
        if let Some(gm) = g.as_object_mut() {
            let entry = gm.entry("applianceRunStartedAt").or_insert_with(|| json!({}));
            if let Some(em) = entry.as_object_mut() {
                em.insert(eos_id.to_string(), json!(secs));
            }
        }
        drop(g);
        let mut shared = lock(&self.appliance_cycles);
        let st = shared.get_or_insert_with(|| json!({}));
        if !st.is_object() {
            *st = json!({});
        }
        if let Some(sm) = st.as_object_mut() {
            let runs = sm.entry(RUN_STARTED_STORE_KEY).or_insert_with(|| json!({}));
            if let Some(rm) = runs.as_object_mut() {
                rm.insert(eos_id.to_string(), json!(secs));
            }
        }
    }

    /// **Node `trackCycle(d, on, eosId)` (:107–127):** zählt abgeschlossene Läufe — ein Lauf zählt, wenn
    /// das Gerät nach mindestens der halben geplanten Dauer (`plan.durationH`) wieder ausgeht; der Stand
    /// je eosId landet in `state.optimizer.applianceCyclesToday` (EOS will ihn als Messwert, Pi 2026-10-01).
    fn track_cycle(&self, d: &Value, on: bool, eos_id: Option<&str>, now_ms: f64, time_zone: &str, plan_start_ms: Option<f64>) {
        let id = device_id(d);
        let now_i = now_ms as i64;
        self.load_runs_once(now_i, time_zone);
        // Kante dieses Taktes: `Some(Beginn ms)` = Lauf hat begonnen, `Some(0)` = Lauf beendet (auch zu kurz).
        let mut edge: Option<i64> = None;
        let count = {
            let mut m = lock(&self.mem);
            let day = crate::tz::local_date(now_i, time_zone);
            if m.cycles_day.as_deref() != Some(day.as_str()) {
                m.cycles_day = Some(day);
                m.cycles.clear();
            }
            let since = m.on_since.get(&id).copied();
            if on && since.is_none() {
                // Der Takt der Brücke fällt bis zu 30 s hinter die Slotgrenze. Kommt der Start aus dem Plan (Fenster hat
                // gerade erst begonnen), gilt die Slotgrenze als Beginn – sonst rechnet der Planer das Ende
                // (Beginn + Dauer) in einen Slot zu viel hinein (Befund 17fcd00cf P1).
                let at = plan_start_ms.map(|s| s as i64).filter(|s| *s <= now_i && now_i - *s <= PLAN_START_SNAP_MS).unwrap_or(now_i);
                m.on_since.insert(id.clone(), at);
                m.stopped_runs.remove(&id);
                edge = Some(at);
            }
            if !on && let Some(began) = since {
                m.on_since.remove(&id);
                // Ein unterbrochener Lauf endet zur Zeit der ersten AUS-Messung, nicht erst jetzt (Codex P2); Tag und
                // Veröffentlichung bleiben beim jetzigen Takt.
                let stop_ms = m.stopped_runs.remove(&id).map_or(now_ms, |t| t.min(now_ms));
                let stop_i = stop_ms as i64;
                m.run_window_end.remove(&id);
                let end = began as f64 + planned_duration_h(d.get("plan")) * 3_600_000.0;
                if stop_ms >= end {
                    m.run_done_at.insert(id.clone(), end);
                }
                edge = Some(0);
                // Node: `const minMs = 0.5 * (Number(d.plan?.durationH) || 1) * 3_600_000;` — `|| 1`: NaN und
                // ±0 (auch `Number(null)`) werden zu 1.
                let mut dur = to_number(d.pointer("/plan/durationH"));
                // Als Anweisung statt `let dur = if … else { dur };` — `Number(x) || 1`:
                // NaN und ±0 (`-0.0 == 0.0`) werden zu 1.
                if dur.is_nan() || dur == 0.0 {
                    dur = 1.0;
                }
                if (stop_i - began) as f64 >= 0.5 * dur * 3_600_000.0 {
                    *m.cycles.entry(id.clone()).or_insert(0u64) += 1;
                }
            }
            m.cycles.get(&id).copied().unwrap_or(0)
        };
        if edge.is_some() {
            self.save_runs();
        }
        // Beginn des laufenden Laufs je eosId (EOS-Messwert `<eosId>.run_started_at`; Node meldet ihn nicht).
        // Ohne Kante bleibt der zuletzt gemeldete Wert stehen; er wird bei jedem Push erneut gesendet.
        let started_s = match (edge, lock(&self.mem).on_since.get(&id).copied()) {
            (Some(0), _) => Some(0),
            (Some(ms), _) => Some(ms.div_euclid(1000)),
            (None, Some(ms)) => Some(ms.div_euclid(1000)),
            (None, None) => None,
        };
        if let (Some(eos_id), Some(secs)) = (eos_id, started_s) {
            self.report_run_started(eos_id, secs);
        }
        // Node :120–125: `state.optimizer.applianceCyclesToday[eosId] = count`.
        if let Some(eos_id) = eos_id {
            {
                let mut g = lock(&self.opt);
                if !g.is_object() {
                    *g = json!({});
                }
                if let Some(gm) = g.as_object_mut() {
                    let entry = gm.entry("applianceCyclesToday").or_insert_with(|| json!({}));
                    if let Some(em) = entry.as_object_mut() {
                        em.insert(eos_id.to_string(), json!(count));
                    }
                }
            }
            // M1 (A-P09-26): zusätzlich in den geteilten Zähler-Store (Node teilt ein einziges `state`-Objekt:
            // eos-device-bridge.js :120–125 schreibt, `eos-push` liest `applianceCyclesToday` daraus). Ohne
            // geteilten Store (Vorgabe) bleibt es beim Zustands-Spiegel der Brücke.
            // Der Store startet leer (`None`): erst anlegen, sonst käme der Zähler nie an (wie beim Heizstab-Zähler).
            let mut shared = lock(&self.appliance_cycles);
            let st = shared.get_or_insert_with(|| json!({}));
            if !st.is_object() {
                *st = json!({});
            }
            if let Some(sm) = st.as_object_mut() {
                sm.insert(eos_id.to_string(), json!(count));
            }
        }
    }

    /// **Node `trackHeaterEnergy` (eos-device-bridge.js:78–107, Verbrauch `heater-load-reservation.js`):** zählt je
    /// Heizstab die heute gelieferte Energie in `state.optimizer.heaterEnergyToday[id] = {date, wh}`. Wie Node
    /// zählt das der Aufrufer ([`EosDeviceBridge::tick_inner`], modulating-Zweig) VOR dem Schalten mit der
    /// zuletzt erfolgreich gestellten Leistung (`mem.last_power`, Node `lastPower`, eos-device-bridge.js:234);
    /// `power_w` ist damit die gehaltene, nicht die neue Leistung — schlägt das Schalten fehl, bleibt sie die
    /// „gehaltene". Der Tageswechsel rechnet in der Konfig-Zeitzone — gelesen wird `cfg.timeZone` (wie
    /// `track_cycle`); Node nutzt `cfg.optimizer.timezone`, das `system-timezone.rs` aus `schedule.timezone`
    /// schreibt — nicht aus `cfg.timeZone` — über den vorhandenen Helfer
    /// [`crate::tz::local_date`] (wie `track_cycle`/`cycles.day`); ein neuer Tag setzt `wh` auf 0 (das soeben
    /// vergangene Intervall gehörte zum alten Tag und zählt dem neuen Eintrag nicht an). Zugleich in den
    /// geteilten Store ([`EosDeviceBridge::with_heater_energy_store`]), damit die Reservierung den Stand liest
    /// (`eos_push.rs:409` `deliveredToday`). Die Zeitdifferenz ist wie der Port desselben Zählers für mypv
    /// (`dvhub_devices::device_mypv_regulator::MypvRegulator::track_energy`) auf [0, 120 s] geklemmt — ein
    /// ausgefallener Takt zählt die vergangene Zeit nicht doppelt.
    fn track_heater_energy(&self, id: &str, power_w: f64, dt_ms: f64, now_ms: f64, time_zone: &str) {
        let day = crate::tz::local_date(now_ms as i64, time_zone);
        let wh = {
            let mut m = lock(&self.mem);
            let e = m.heater_energy.entry(id.to_string()).or_insert((day.clone(), 0.0));
            if e.0 != day {
                // Node `if (!book[id] || book[id].date !== today) book[id] = { date: today, wh: 0 };` — danach
                // wird in DERSELBEN Runde noch das Intervall auf den neuen Eintrag gezählt (`book[id].wh += …`).
                *e = (day.clone(), 0.0);
            }
            e.1 += power_w.max(0.0) * dt_ms.clamp(0.0, 120_000.0) / 3_600_000.0;
            e.1
        };
        let entry = json!({"date": day, "wh": num(wh)});
        // Node-Muster wie `applianceCyclesToday` (:107–127): Zustands-Spiegel der Brücke + geteilter Store.
        {
            let mut g = lock(&self.opt);
            if !g.is_object() {
                *g = json!({});
            }
            if let Some(gm) = g.as_object_mut() {
                let e = gm.entry("heaterEnergyToday").or_insert_with(|| json!({}));
                if let Some(em) = e.as_object_mut() {
                    em.insert(id.to_string(), entry.clone());
                }
            }
        }
        // Der geteilte Store startet leer (`None` = „noch nichts geschrieben“) — `as_mut` allein träfe dann
        // nie ein; deshalb erst anlegen und dann schreiben (wie `set_device_plan` mit `device_plan`).
        let mut shared = lock(&self.heater_energy);
        let st = shared.get_or_insert_with(|| json!({}));
        if !st.is_object() {
            *st = json!({});
        }
        if let Some(sm) = st.as_object_mut() {
            sm.insert(id.to_string(), entry);
        }
    }

    /// Ein Brücken-Takt (Node `tick()`).
    pub async fn tick(&self) -> Value {
        self.tick_inner(false).await
    }

    /// Node `apply()` = `tick({force: true})` (Dedup-Merker leeren).
    pub async fn tick_force(&self) -> Value {
        self.tick_inner(true).await
    }

    async fn tick_inner(&self, force: bool) -> Value {
        // Node `tick`: läuft einer, kommt „busy“ (Dedup-Sperre `ticking`).
        let Ok(_run) = self.run.try_lock() else {
            return json!({"ok": false, "error": "busy"});
        };
        let cfg = self.ctx.config.effective();
        let now = self.ctx.clock.now_ms() as f64;
        // Zeit seit dem letzten normalen Takt (Node `lastHeaterTickMs`) — `track_heater_energy` zählt die
        // gelieferte Leistung je Intervall.
        let prev_tick = {
            let mut m = lock(&self.mem);
            let prev = m.last_heater_tick_at;
            m.last_tick_at = Some(now);
            if force {
                m.last_cmd.clear();
            }
            prev
        };
        let dt_ms = prev_tick.map_or(0.0, |p| (now - p).max(0.0));
        // Zone des Tageswechsels (`cfg.timeZone`, Fallback Berlin) wie der vorhandene Helfer in `track_cycle`;
        // Node nutzt dafür `cfg.optimizer.timezone` — `system-timezone.rs` schreibt diese aus `schedule.timezone`,
        // nicht aus `cfg.timeZone`.
        let time_zone = cfg.get("timeZone").and_then(Value::as_str).unwrap_or(crate::tz::BERLIN).to_string();
        // Node :234 `trackHeaterEnergy(…, getCfg()?.optimizer?.timezone || 'Europe/Berlin')` — anders als
        // `track_cycle` (`getCfg()?.timeZone`, das es in der Konfiguration nicht gibt → praktisch Berlin).
        let heater_tz = cfg
            .pointer("/optimizer/timezone")
            .filter(|v| truthy(Some(v)))
            .map_or_else(|| crate::tz::BERLIN.to_string(), |v| to_js_string(Some(v)));
        if (self.read_only)() {
            return json!({"ok": false, "skipped": "read_only"});
        }
        // Not-Halt friert ein: Geräte bleiben im letzten Zustand, kein Schalten (Zustand nur lesen).
        let state = self.live_state();
        if Self::paused(&state) {
            return json!({"ok": false, "skipped": "paused"});
        }
        let port = self.ctx.ports.device_bridge_io.get();
        let (devices, _errors) = port.schedulable_devices(&cfg);
        // Port nicht verdrahtet (Slot leer ⇒ Leer-Umsetzung `NoDeviceBridgeIo`, `available() == false`): trägt die
        // Konfiguration planbare Geräte (`schedulable === true`), meldet der Takt „nicht verfügbar“ und schaltet
        // nichts. Ein verdrahteter Port mit leerer Liste (z. B. alle planbaren Geräte ungültig konfiguriert) läuft
        // dagegen immer weiter bis `stop_dropped` — wie Node, das zuvor eingeschaltete Geräte dann ausschaltet.
        if !port.available() {
            let cfg_schedulable = cfg
                .get("devices")
                .and_then(Value::as_array)
                .is_some_and(|a| a.iter().any(|d| d.get("schedulable") == Some(&Value::Bool(true))));
            if cfg_schedulable {
                return json!({"ok": false, "error": "device_bridge_io_unavailable"});
            }
        }
        // my-PV-Heizstäbe regelt der schnelle Regler (`dvhub-devices`) im eigenen 5-s-Takt; hier nicht doppelt.
        let enabled: Vec<Value> = devices
            .into_iter()
            .filter(|d| d.get("enabled") != Some(&Value::Bool(false)))
            .filter(|d| endpoint_type(d) != json!("mypv"))
            .collect();
        // Zuvor gesteuerte, jetzt entfernte/deaktivierte Geräte einmal ausschalten.
        let active: HashSet<String> = enabled.iter().map(device_id).collect();
        self.stop_dropped(&active).await;
        if enabled.is_empty() {
            // Node :174-177: `state.optimizer.devicePlan = []` (der Spiegel existiert immer).
            self.set_device_plan(&json!([]));
            return json!({"ok": true, "skipped": "no_devices"});
        }
        // --- deferrable: aus dem EOS-Dispatch (Node :181–207) ---
        let mut status = Vec::new();
        let mut plan = Vec::new();
        let deferrable: Vec<&Value> = enabled.iter().filter(|d| d.get("kind") == Some(&json!("deferrable"))).collect();
        if !deferrable.is_empty() {
            self.tick_deferrable(&deferrable, now, &time_zone, &mut status, &mut plan).await;
        }

        // --- modulating: PV-Überschuss-Regler ---
        let t = TickCtx { enabled: &enabled, state: &state, cfg: &cfg, now, dt_ms, heater_tz: &heater_tz };
        self.tick_modulating(&t, &mut status, &mut plan).await;
        // Node :239 `lastHeaterTickMs = now()` — erst hier, nach der Heizstab-Schleife.
        lock(&self.mem).last_heater_tick_at = Some(self.ctx.clock.now_ms() as f64);
        lock(&self.mem).last_status = status.clone();
        // Geräte-Plan für optimizer-plan.js (plan.devices) / MQTT ablegen (Node :242-243).
        self.set_device_plan(&json!(plan));
        json!({"ok": true, "status": status})
    }

    /// Verschiebbare Geräte (deferrable): je Gerät AN/AUS aus dem EOS-Dispatch (Node `eos-device-bridge.js:181–207`).
    async fn tick_deferrable(&self, deferrable: &[&Value], now: f64, time_zone: &str, status: &mut Vec<Value>, plan: &mut Vec<Value>) {
        // Node :191 `state?.optimizer?.eosApplianceIdMap`: die Geräte-Zuordnung entsteht beim
        // Geräte-Push (GENETIC-Pfad, A-P09-12) und läge im geteilten State — EosService spiegelt sein
        // `state.optimizer` in die Scheibe `optimizer`. Die Brücke hält einen eigenen Zustands-Spiegel;
        // sie zieht die Zuordnung daher je Takt aus der Scheibe in ihren Spiegel
        // (`set_eos_appliance_id_map`). Kein Schreiber (GENETIC nicht verdrahtet) → Zuordnung bleibt
        // leer → Fail-safe AUS (`eos-device-bridge.js:202`).
        let shared = self.ctx.state.get(Slice::Optimizer);
        if let Some(m) = shared.get("eosApplianceIdMap").filter(|v| v.is_object()).cloned() {
            self.set_eos_appliance_id_map(&m);
        }
        let id_map = {
            let g = lock(&self.opt);
            g.get("eosApplianceIdMap").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}))
        };
        // Node :185–188: `sol = await getSolution(8 * 24 * 4); dispatch = parseApplianceRowsDispatch(sol?.rows || [], idMap)`
        // (Wurf → `lastError`, Dispatch bleibt leer). Quelle ist injizierbar; die Vorgabe ist leer
        // (GENETIC nicht verdrahtet, A-P09-12) → der Zweig läuft leer, schaltet aber korrekt AUS.
        let (rows, generated) = (self.solution)(SOLUTION_HOURS)
            .map_or((None, None), |sol| (sol.get("rows").cloned(), sol.get("generatedAt").map(Value::to_string)));
        // S13-Planer P1 „neue Gerätezuordnung“: die Zeilen sprechen Geräte über EOS-Kennungen an. Ändert sich die
        // Zuordnung, während dieselbe Lösung noch gilt (Konfigurationsabgleich vor der nächsten Optimierung),
        // würde ein anderes Gerät in das Fenster des ersten fallen. Dann gilt die Lösung für die Geräte nicht, bis
        // eine neue kommt (kein Fenster ⇒ AUS). Abweichung von Node: docs/abweichungen/S13-planer.md (S13-P1f).
        let sol_key = rows.as_ref().map(|r| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            // Mit Zeitstempel: ein neuer Lauf kann für ein gleichwertiges Ersatzgerät dieselben Zeilen liefern.
            (r.to_string(), &generated).hash(&mut h);
            h.finish()
        });
        let rows = rows.filter(|_| {
            let key = sol_key.unwrap_or_default();
            let mut m = lock(&self.mem);
            match &m.sol_map {
                Some((k, old)) if *k == key => *old == id_map,
                _ => {
                    m.sol_map = Some((key, id_map.clone()));
                    true
                }
            }
        });
        let dispatch = parse_appliance_rows_dispatch(rows.as_ref().unwrap_or(&Value::Null), &id_map);
        // Node :190: Rückwärts-Zuordnung devId → eosId.
        let by_dev_id: HashMap<String, String> = id_map
            .as_object()
            .map(|m| m.iter().filter_map(|(eos_id, dev_id)| dev_id.as_str().map(|dev| (dev.to_string(), eos_id.clone()))).collect())
            .unwrap_or_default();
        // Zukünftige Fenster in den Geräte-Plan (für MQTT/Anzeige).
        for mut slot in appliance_dispatch_to_plan_slots(&dispatch, &id_map) {
            if let Some(m) = slot.as_object_mut() {
                m.insert("kind".into(), json!("deferrable"));
            }
            plan.push(slot);
        }
        self.load_runs_once(now as i64, time_zone);
        let slot_ms = rows_slot_ms(rows.as_ref().unwrap_or(&Value::Null));
        for d in deferrable {
            let id = device_id(d);
            let eos_id = by_dev_id.get(&id).cloned();
            self.forget_if_replaced(d, eos_id.as_deref(), sol_key);
            // Die Lösung von vor dem Gerätetausch gilt für das neue Gerät nicht.
            let stale = {
                let mut m = lock(&self.mem);
                let stale = m.stale_sol.get(&id).is_some_and(|k| *k == sol_key);
                if !stale {
                    m.stale_sol.remove(&id);
                }
                stale
            };
            let window = eos_id.as_deref().filter(|_| !stale).and_then(|e| window_now(&dispatch, e, now));
            // Node :196: ohne Geräte-Kennung oder ohne Fenster → AUS (Fail-safe wie Node: kein Befehl ⇒ AUS).
            {
                // SH-1: Fenster merken; ein Eingriff von Hand endet mit seinem Fenster (Codex P2).
                let mut m = lock(&self.mem);
                // Bestätigung und Sendemerker gehören zum Planfenster, in dem sie entstanden. Beginnt nach einer Lücke ein
                // neues Fenster, während das gemerkte vorbei ist (etwa nach einer Pause über die Lücke), sendet es seinen
                // eigenen Befehl; ein AUS danach ist kein Eingriff von Hand gegen das alte AN (Codex dev/1.1, P2). Ohne Lücke
                // bleibt es derselbe Lauf: über das Fensterende hinaus (A-P09-45, Runde 2) oder in einem neu geplanten
                // Anschlussfenster (Runde 3) geht kein zweites AN hinaus.
                if let Some((start, _)) = window
                    && m.window_end.get(&id).is_some_and(|old| now >= *old && start > *old)
                {
                    m.confirmed.remove(&id);
                    m.sent_seen.remove(&id);
                    m.last_cmd.remove(&id);
                }
                match window {
                    Some((_, end)) => m.window_end.insert(id.clone(), end),
                    None => m.window_end.remove(&id),
                };
                if m.manual_until.get(&id).is_some_and(|until| now >= *until) {
                    m.manual.remove(&id);
                    m.manual_until.remove(&id);
                    m.confirmed.remove(&id);
                }
            }
            let on = rows.is_some() && self.run_on(d, window, slot_ms, now);
            let r = self.actuate(d, &json!({"on": on})).await;
            let ok = r.get("ok") != Some(&Value::Bool(false));
            // Ohne jede Lösung (Neustart, EOS noch nicht gelaufen) ist „aus“ keine Entscheidung des Planers: der
            // gespeicherte Laufbeginn bleibt, der Lauf zählt nicht als beendet (Befunde e3d1b5278 P1, 17fcd00cf P2-2).
            // A-P09-47: wo das Gerät seinen Zustand meldet, zählt der gemessene, nicht der befohlene (ein verlorenes
            // „an“ beginnt keinen Lauf, ein noch laufendes Gerät beendet ihn nicht). Eine gültige Messung gilt auch,
            // wenn der Befehl scheiterte (Codex dev/1.1 P2), und wird auch ohne Lösung gemerkt (Codex P2: ein
            // bestätigtes AUS dazwischen trennt einen späteren Einschalt-Vorgang von Hand vom alten Lauf).
            let sample = self.measured(d);
            let measured = sample.map(|(x, _)| x);
            // Dieselbe Messung bestätigt auch den versuchten Befehl (Codex P2: sonst zählt sie einen Laufbeginn, ohne
            // dass ein Ausschalten von Hand danach als solches gilt).
            if measured == Some(on) {
                let key = self.ctx.ports.device_bridge_io.get().command_key(d, &json!({"on": on}));
                self.confirm_if_fresh(sample, &id, &key, on);
            }
            let prev_measured = {
                let mut m = lock(&self.mem);
                let prev = m.last_measured.get(&id).copied();
                if let Some(x) = measured {
                    m.last_measured.insert(id.clone(), x);
                }
                if measured == Some(false) && m.on_since.contains_key(&id) {
                    m.stopped_runs.entry(id.clone()).or_insert(now);
                }
                // DVhub setzt den Lauf fort und das Gerät läuft wieder: die Unterbrechung ist vorbei (Codex P2).
                if on && measured == Some(true) {
                    m.stopped_runs.remove(&id);
                }
                prev
            };
            if on || rows.is_some() {
                // Ohne Messung zählt beim Shelly der zuletzt gemessene Zustand, sonst der Befehl, und der nur nach
                // einem erfolgreichen Befehl.
                let running = match measured {
                    Some(x) => Some(x),
                    None if !ok => None,
                    None if is_shelly(d) => Some(prev_measured.unwrap_or(on)),
                    None => Some(on),
                };
                // Ein Gerät, das jemand einschaltet, während DVhub es aus haben will, beginnt keinen geplanten Lauf; es
                // setzt nur einen von DVhub begonnenen fort, der seitdem nicht als aus gemessen wurde. Sonst sperrt ein
                // langer Lauf von Hand spätere Fenster (Codex P1/P2).
                let continues = |m: &Mem| m.on_since.contains_key(&id) && !m.stopped_runs.contains_key(&id);
                let running = running.map(|r| r && (on || continues(&lock(&self.mem))));
                if let Some(running) = running {
                    self.track_cycle(d, running, eos_id.as_deref(), now, time_zone, window.map(|(s, _)| s));
                }
            }
            status.push(json!({"id": id, "kind": "deferrable", "on": on, "ok": ok}));
        }
    }

    /// Modulierende Geräte (Heizstäbe): PV-Überschuss der Reihe nach verteilen (Node `eos-device-bridge.js:209–239`).
    async fn tick_modulating(&self, t: &TickCtx<'_>, status: &mut Vec<Value>, plan: &mut Vec<Value>) {
        let TickCtx { enabled, state, cfg, now, dt_ms, heater_tz } = *t;
        // Wallbox nur fragen, wenn ein Heizstab ihr Vorrang lassen soll (Node :209–213,
        // `plan.pauseWhileEvCharging`); Quelle injizierbar, ohne Quelle normal regeln (Node-Fail-safe,
        // Comment :17–19: eine ausgefallene Wallbox-Abfrage soll das Warmwasser nicht dauerhaft sperren).
        let mut ev_charging: Option<bool> = None;
        if let Some(f) = &self.ev_charging
            && enabled.iter().any(|d| is_modulating(d) && d.pointer("/plan/pauseWhileEvCharging") == Some(&Value::Bool(true)))
        {
            ev_charging = (f)().await;
        }
        // S13-Planer P1 (05 „mehrere Heizstäbe“, „Zählerausfall“): der Überschuss wird einmal je Takt aus dem Netzwert
        // gerechnet — samt der Leistung aller laufenden Heizstäbe (die steckt im Netzwert) — und dann der Reihe nach
        // verteilt; jeder Stab nimmt sich seinen Teil vom Rest. Ist die Netzmessung ungültig (`meter.ok=false` oder
        // älter als 3 min), gilt der Überschuss als 0 (Node: der alte Messwert blieb stehen und die Leistung stieg).
        // Abweichung von Node: docs/abweichungen/S13-planer.md (S13-P1).
        let ev_paused = |d: &Value| d.pointer("/plan/pauseWhileEvCharging") == Some(&Value::Bool(true)) && ev_charging == Some(true);
        let own_total: f64 = {
            let m = lock(&self.mem);
            enabled
                .iter()
                .filter(|d| is_modulating(d) && !ev_paused(d))
                .map(|d| m.last_power.get(&device_id(d)).copied().unwrap_or(0.0))
                .sum()
        };
        let mut remaining = if meter_valid(state, now) { surplus_w(state, own_total, Some(cfg)) } else { 0.0 };
        for d in enabled.iter().filter(|d| is_modulating(d)) {
            let id = device_id(d);
            let p = d.get("plan").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
            // Node :215–221: solange die Wallbox lädt, 0 W — der PV-Überschuss gehört dann dem Auto.
            if p.get("pauseWhileEvCharging") == Some(&Value::Bool(true)) && ev_charging == Some(true) {
                let r = self.actuate(d, &json!({"powerW": 0})).await;
                let ok = r.get("ok") != Some(&Value::Bool(false));
                status.push(json!({"id": id, "kind": "modulating", "powerW": 0, "reason": "ev_charging", "ok": ok}));
                plan.push(json!({
                    "device": id, "kind": "modulating", "powerW": 0, "reason": "ev_charging",
                    "at": crate::jsv::iso(now as i64),
                }));
                // Node eos-device-bridge.js:209–224 (EV-Vorrang-Zweig; der Tagesenergie-Zähler selbst
                // steht in :78–107): im EV-Vorrang macht der Zweig ein `continue` — gezählt wird NICHT
                // (auch nicht der 0-W-Sollwert).
                continue;
            }
            // Was ein noch nicht bedienter, zuletzt nicht erreichbarer Stab hält, ist vergeben.
            let held_by_others: f64 = {
                let m = lock(&self.mem);
                // Für das Auto pausierte Stäbe zählen wie in `own_total` nicht: ihre Leistung fehlt schon im Überschuss.
                let later = enabled.iter().filter(|o| is_modulating(o) && !ev_paused(o)).skip_while(|o| device_id(o) != id).skip(1);
                later.map(device_id).filter(|o| m.heater_unconfirmed.contains(o)).filter_map(|o| m.last_power.get(&o)).sum()
            };
            let avail = (remaining - held_by_others).max(0.0);
            let args = json!({
                "maxPowerW": p.get("maxPowerW"),
                "minPowerW": p.get("minPowerW"),
                "surplusW": num(avail),
                "socPct": Value::Null, // v1: kein thermischer Sensor → reine Überschuss-Folge
                "targetPct": p.get("targetPct").unwrap_or(&Value::Null),
                "capacityWh": p.get("capacityWh").unwrap_or(&Value::Null),
                "deadlineMs": Value::Null, // Deadline-Boost aktiv, sobald socPct verfügbar (Folgearbeit)
                "nowMs": num(now),
            });
            let out = self.ctx.ports.device_bridge_io.get().heater_power_w(&args, now);
            let power = to_number(out.get("powerW"));
            let power = if power.is_nan() { 0.0 } else { power };
            let reason = out.get("reason").and_then(Value::as_str).unwrap_or_default();
            // Node eos-device-bridge.js:234: die vergangene Zeit wird VOR dem Schalten mit der zuletzt
            // erfolgreich gestellten Leistung (`lastPower`) gezählt — nicht mit dem neuen Sollwert. Schlägt das
            // Schalten fehl (Endpunkt-Fehler), bleibt der Wert die „gehaltene“ Leistung und zählt weiter.
            let held_power = {
                let m = lock(&self.mem);
                m.last_power.get(&id).copied().unwrap_or(0.0)
            };
            let r = self.actuate(d, &json!({"powerW": num(power)})).await;
            let ok = r.get("ok") != Some(&Value::Bool(false));
            // Scheitert die Rücknahme, läuft der Stab mit der gehaltenen Leistung weiter.
            remaining = (remaining - if ok { power } else { power.max(held_power) }).max(0.0);
            {
                let failed = &mut lock(&self.mem).heater_unconfirmed;
                if ok {
                    failed.remove(&id)
                } else {
                    failed.insert(id.clone())
                };
            }
            status.push(json!({"id": id, "kind": "modulating", "powerW": num(power), "reason": reason, "ok": ok}));
            plan.push(json!({
                "device": id, "kind": "modulating", "powerW": num(power), "reason": reason,
                "at": crate::jsv::iso(now as i64),
            }));
            // Node `trackHeaterEnergy` (eos-device-bridge.js:78–107): Tagesenergie je Heizstab mitzählen —
            // mit der gehaltenen Leistung; der erste Takt ohne vorheriges Schalten zählt 0 Wh (legt den
            // Eintrag {date, wh:0} an, wie Node).
            self.track_heater_energy(&id, held_power, dt_ms, now, heater_tz);
        }
    }

    /// Node `emergencyStop()`: EINMAL 0 W an modulierende Geräte, denen DVhub gerade Leistung > 0
    /// vorgibt. Verschiebbare Geräte bleiben unberührt. Danach schaltet die Brücke im Not-Halt
    /// nichts; nach dem Aufheben schickt sie ihre Befehle neu (`last_cmd` geleert).
    pub async fn emergency_stop(&self) -> Value {
        self.release_devices(false).await.0
    }

    /// Wiederholung für Geräte, bei denen die 0 W nicht ankamen (`last_power` steht noch).
    pub async fn emergency_stop_retry(&self) -> Value {
        match self.release_devices(true).await {
            (r, 0) if r.get("ok") == Some(&Value::Bool(true)) => json!({"ok": true, "skipped": "not_controlled"}),
            (mut r, n) => {
                r["released"] = json!(n);
                r
            }
        }
    }

    async fn release_devices(&self, again: bool) -> (Value, usize) {
        // Einen laufenden Takt abwarten — sein Befehl kann noch unterwegs sein.
        let _run = self.run.lock().await;
        let pairs: Vec<(String, Value)> = {
            let m = lock(&self.mem);
            m.last_device
                .iter()
                .filter(|(id, dev)| is_modulating(dev) && m.last_power.get(id.as_str()).is_some_and(|p| *p > 0.0))
                .map(|(id, dev)| (id.clone(), dev.clone()))
                .collect()
        };
        let mut released = 0;
        let release = async {
            let mut errors = Vec::new();
            for (id, dev) in pairs {
                let r = self.ctx.ports.device_bridge_io.get().actuate(&dev, &json!({"powerW": 0})).await;
                if r.get("ok") == Some(&Value::Bool(true)) {
                    released += 1;
                    lock(&self.mem).last_power.insert(id.clone(), 0.0);
                    self.log("device_emergency_stop", json!({"id": id, "endpoint": endpoint_type(&dev)}));
                } else {
                    errors.push(format!("{id}: {}", err_text(&r)));
                }
            }
            errors
        };
        // S13-Planer P0: das Tor sperrt im Not-Halt jede normale Absicht; die eine Rücknahme je Not-Halt geht
        // wie bei Wallbox/Heizstab durch `halt_release::run_once` (Gerät `actuator`, gleiche Task). Ohne Not-Halt
        // (Aufruf von außen) läuft sie unverändert direkt.
        let errors = if self.ctx.gate.is_halted() {
            let mut errs = Vec::new();
            let run = async {
                errs = release.await;
                Value::Null
            };
            let out = if again {
                dvhub_core::halt_release::run_again(&self.ctx, "actuator", "device_bridge_emergency_stop_retry", run).await
            } else {
                dvhub_core::halt_release::run_once(&self.ctx, "actuator", "device_bridge_emergency_stop", run).await
            };
            if out.get("skipped").is_some() {
                // Im selben Not-Halt schon zurückgenommen: nichts erneut senden.
                return (json!({"ok": true}), 0);
            }
            errs
        } else {
            release.await
        };
        lock(&self.mem).last_cmd.clear();
        (if errors.is_empty() { json!({"ok": true}) } else { json!({"ok": false, "error": errors.join("; ")}) }, released)
    }
}

/// Port `device_bridge`: dieser Crate setzt ihn ein, `dvhub-devices` und `dvhub-kern` lesen/rufen (`ctx.eosDeviceBridge`).
pub struct BridgePort {
    pub bridge: Arc<EosDeviceBridge>,
}

#[async_trait]
impl DeviceBridgeView for BridgePort {
    fn status(&self) -> Value {
        self.bridge.get_status()
    }
    async fn apply(&self) -> Value {
        self.bridge.tick_force().await
    }
    async fn emergency_stop(&self) -> Value {
        self.bridge.emergency_stop().await
    }
    async fn emergency_stop_retry(&self) -> Value {
        self.bridge.emergency_stop_retry().await
    }
}

/// Der Dienst der Brücke (Node server.js: `createEosDeviceBridge({…})` + `bridge.start()`, eigener
/// 30-s-Poller; Endpunkte über den Port `device_bridge_io` (`CtxActuatorIo` in `dvhub-devices`) durchs Tor). Verdrahtet wie Node server.js:2239–2252:
/// Lösungs-Quelle aus dem Optimierer-Store, Wallbox-Quelle [`ev_charging_source`]; der Aktor bekommt
/// den laufenden `DeviceService` wie Node server.js:2232–2237 (`createDeviceActuator({hub: mqttHub,
/// deviceService, …})`, A-P09-26) über den Port `ctx.ports.device_service` — je Schaltvorgang fresh per
/// `.get()` (Nacheinanderstellung A-P09-26: kein eingefrorener Handle, kein globales Static).
pub struct DeviceBridgeService {
    /// Node server.js:2241 `getSolution: () => ctx.eosMonitor.latestSolution()`: der Lösungs-Store des
    /// Optimierer-Dienstes (`OptimizerService::latest_solution`, Node `eosMonitor` `solution = {data, at}`);
    /// [`crate::eos_service`] schreibt die Lösung jedes Laufs hinein, die Brücke liest sie hier.
    solution_store: Arc<Mutex<Option<(Value, i64)>>>,
    /// Geteilter Geräte-Plan-Store (Q10/H1, A-P09-26): [`crate::services`] teilt
    /// [`crate::optimizer::OptimizerService::device_plan`]; die Brücke schreibt je Takt hinein, der
    /// Optimierer-Dienst spiegelt sie als `devicePlan` in die `optimizer`-Scheibe.
    device_plan: Arc<Mutex<Option<Value>>>,
    /// Geteilter Zähler-Store (M1, A-P09-26): wie [`Self::device_plan`], aber für die Laufzählung —
    /// [`crate::eos_service::EosService::push`] legt sie als `applianceCyclesToday` in den Push-Zustand.
    appliance_cycles: Arc<Mutex<Option<Value>>>,
    /// Geteilter Store der Tagesenergie je Heizstab (A-P09-26/N1): wie [`Self::appliance_cycles`], aber für
    /// `heaterEnergyToday` — [`crate::eos_service::EosService::push`] legt ihn als `heaterEnergyToday` in den
    /// Push-Zustand, `eos_push::push_once` liest ihn als `deliveredToday` (:409).
    heater_energy: Arc<Mutex<Option<Value>>>,
}

impl Default for DeviceBridgeService {
    fn default() -> Self {
        Self::with_solution_store(Arc::new(Mutex::new(None)))
    }
}

impl DeviceBridgeService {
    /// Dienst mit dem Lösungs-Store des Optimierer-Dienstes verdrahtet (`lib.rs` `services()` teilt ihn —
    /// wie Node server.js den gemeinsamen Kontext zwischen `optimizer` und der Geräte-Brücke).
    pub fn with_solution_store(solution_store: Arc<Mutex<Option<(Value, i64)>>>) -> Self {
        Self {
            solution_store,
            device_plan: Arc::new(Mutex::new(None)),
            appliance_cycles: Arc::new(Mutex::new(None)),
            heater_energy: Arc::new(Mutex::new(None)),
        }
    }

    /// Wie [`Self::with_solution_store`], zusätzlich die geteilten Stores für Geräte-Plan (Q10/H1,
    /// A-P09-26: [`crate::services`] teilt `OptimizerService::device_plan` zwischen Brücke und Optimierer)
    /// und Laufzählung (M1, A-P09-26: [`crate::services`] teilt `OptimizerService::appliance_cycles`).
    pub fn with_all_stores(
        solution_store: Arc<Mutex<Option<(Value, i64)>>>,
        device_plan: Arc<Mutex<Option<Value>>>,
        appliance_cycles: Arc<Mutex<Option<Value>>>,
    ) -> Self {
        Self { solution_store, device_plan, appliance_cycles, heater_energy: Arc::new(Mutex::new(None)) }
    }

    /// Wie [`Self::with_all_stores`], zusätzlich den geteilten Store der Tagesenergie je Heizstab
    /// (A-P09-26/N1): [`crate::services`] teilt `OptimizerService::heater_energy` zwischen Brücke
    /// ([`EosDeviceBridge::track_heater_energy`] schreibt je Takt) und Optimierer-Dienst
    /// ([`crate::eos_service::EosService::push`] legt ihn als `heaterEnergyToday` in den Push-Zustand).
    pub fn with_all_stores_and_heater_energy(
        solution_store: Arc<Mutex<Option<(Value, i64)>>>,
        device_plan: Arc<Mutex<Option<Value>>>,
        appliance_cycles: Arc<Mutex<Option<Value>>>,
        heater_energy: Arc<Mutex<Option<Value>>>,
    ) -> Self {
        Self { solution_store, device_plan, appliance_cycles, heater_energy }
    }
}

#[async_trait]
impl Service for DeviceBridgeService {
    fn name(&self) -> &'static str {
        "eos_device_bridge"
    }

    fn phase(&self) -> Phase {
        Phase::Planning
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        // Schalt-Weg (dieser Crate hängt nicht von `dvhub-devices` ab): die Brücke holt ihren I/O-Anteil je Aufruf
        // fresh aus dem Port `ctx.ports.device_bridge_io` — `dvhub-devices` setzt die Umsetzung in `dvhub_devices::services(ctx)`
        // ein (`bridge_io_port::DevicesBridgeIo`: Aktor `CtxActuatorIo` mit Tor-Identität `Loop::DeviceBridge`,
        // Geräte-Dienst je Schaltvorgang fresh aus `ctx.ports.device_service`, A-P09-26 Nacheinanderstellung:
        // die Brücke schaltet auch dann, wenn der Geräte-Dienst NACH ihr startet; ohne laufenden Geräte-Dienst
        // meldet der Endpunkt `shelly` `device_service_unavailable` — wie Node `createDeviceActuator`).
        // Verdrahtung wie Node server.js:2239–2252 (`createEosDeviceBridge({…})`):
        // * Lösungs-Quelle (server.js:2241 `getSolution: () => ctx.eosMonitor.latestSolution()`):
        //   der Lösungs-Store des Optimierer-Dienstes, das Alterungstor wie Node `eos-monitor.js`
        //   `latestSolution` (:202–211, `EOS_SOLUTION_MAX_AGE_MS` 30 min, eos-monitor.js:39). Kein Lauf
        //   oder zu alt ⇒ `None` ⇒ der deferrable-Zweig schaltet AUS (Fail-safe, eos-device-bridge.js:202).
        // * Wallbox (server.js:2247–2251 `isEvCharging: createEvChargingProbe(…)`,
        //   `services/wallbox/ev-charging.js`): [`ev_charging_source`] — der Baustein `EvChargingProbe`
        //   mit den Ports `vehicle_view` (evcc-Poll-Zustand, > 100 W = lädt) und `charger_adapters`
        //   (direkte Boxen); veraltet (> 3 min)/unbekannt = `None` → Heizstab regelt normal weiter
        //   (eos-device-bridge.js:212–213, Node-Fail-safe).
        let store = self.solution_store.clone();
        let sol_ctx = ctx.clone();
        let device_plan = self.device_plan.clone();
        let appliance_cycles = self.appliance_cycles.clone();
        let heater_energy = self.heater_energy.clone();
        let bridge = Arc::new(
            EosDeviceBridge::new(ctx.clone(), ())
                .with_solution_source(move |_hours: f64| {
                    // S13-Planer P1: ist EOS ausdrücklich abgeschaltet (`optimizer.eosProxy.enabled=false`), gilt die gemerkte
                    // Lösung (bis 30 min) nicht mehr — wie beim regulären Lösungsport. Abweichung S13-P1j.
                    if sol_ctx.config.effective().pointer("/optimizer/eosProxy/enabled") == Some(&Value::Bool(false)) {
                        return None;
                    }
                    let now = sol_ctx.clock.now_ms();
                    let g = lock(&store);
                    g.as_ref().filter(|(_, at)| now.saturating_sub(*at) <= EOS_SOLUTION_MAX_AGE_MS).map(|(sol, _)| sol.clone())
                })
                .with_ev_charging_source(ev_charging_source(&ctx))
                // Q10/H1 (A-P09-26): geteilter Geräte-Plan-Store — `EosService::mirror` spiegelt ihn als
                // `devicePlan` in die `optimizer`-Scheibe, auch wenn der Optimierer die Scheibe hält.
                .with_device_plan_store(device_plan)
                // M1 (A-P09-26): geteilter Zähler-Store — `EosService::push` legt die Laufzählung als
                // `applianceCyclesToday` in den Push-Zustand, den `eos_push::push_once` liest.
                .with_appliance_cycles_store(appliance_cycles)
                // A-P09-26/N1: geteilter Store der Tagesenergie — `EosService::push` legt sie als
                // `heaterEnergyToday` in den Push-Zustand; `eos_push.rs:409` liest sie als `deliveredToday`
                // in der Heizstab-Reservierung (Node `heater-load-reservation.js` über das gemeinsame `state`).
                .with_heater_energy_store(heater_energy),
        );
        bridge.publish_restored();
        ctx.ports.device_bridge.install(Arc::new(BridgePort { bridge: bridge.clone() }) as Arc<dyn DeviceBridgeView>);
        // Node `safeInterval('eos-device-bridge.tick', () => tick(), 30_000)`.
        let stop = ctx.shutdown.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(TICK_MS as u64));
            ticker.tick().await; // Die erste Fälligkeit des Tokio-Takers ist sofort; safeInterval wartet.
            loop {
                tokio::select! {
                    _ = ticker.tick() => {
                        bridge.tick().await;
                    }
                    () = stop.wait() => return,
                }
            }
        });
        Ok(())
    }

    async fn stop(&self) {}
}
