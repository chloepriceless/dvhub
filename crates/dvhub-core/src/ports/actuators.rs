//! Port `BatteryActuator` (`dvhub-actuators` Akku-Aktuatoren der 11 Hersteller, `dvhub-sungrow` Sungrow-EMS). Der frühere Port
//! `CurtailmentActuator` ist entfallen (S13-6: ohne Nutzer; Abregeln läuft über `dvhub-actuators` `curtailment_*` am Bus und das Tor).
//!
//! **Abweichung vom Entwurf** (§3.1 sah `plan(intent, live) -> Vec<GateOp>` vor): In Node sind die Aktuatoren
//! zustandsbehaftet (Besitz, gesicherte Kundenwerte, Rücklesen jedes Writes, eigener Takt) und schreiben selbst durchs
//! Tor (`deps.submit` → `battery-<name>`). Eine reine Funktion „Absicht → GateOps“ kann Rücklesen und Besitz nicht
//! abbilden. Der Port bildet deshalb die Node-Host-API ab (`services/inverter/battery-actuator-host.js` und
//! `sungrow.js`): `apply_setpoint`/`revoke`/`tick`/`release`/`status`, je Aktuator per Name. Jeder Write des Anbieters
//! geht über `ctx.gate` (A12).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Ziel eines Akku-Sollwerts (Node `BATTERY_TARGETS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BatteryTarget {
    GridSetpointW,
    ChargeCurrentA,
    MinSocPct,
    MaxDischargeW,
}

/// Zusatzangaben zu einem Sollwert (Node `applySetpoint(..., { noGridCharge, releaseForFloor, eosGridCharge })`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOptions {
    /// Kein Laden aus dem Netz (Netzstrom-Sperre, „Akku halten“ = `eos_grid_hold`).
    pub no_grid_charge: bool,
    /// Entlade-Boden erreicht → Freigabe statt Regelung.
    pub release_for_floor: bool,
    /// Netzladen kommt aus einem EOS-Plan (Freigabe-Prüfung).
    pub eos_grid_charge: bool,
}

/// Antwort auf `apply_setpoint` (Node `{ ok, blocked?, readError?, error? }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActuatorApply {
    pub ok: bool,
    /// Abgewiesen, ohne etwas zu schreiben (fremde Fernsteuerung, Not-Halt, Nur-Lesen).
    pub blocked: bool,
    /// Reiner Kontroll-Lesefehler (nichts geschrieben).
    pub read_error: bool,
    pub error: Option<String>,
    /// Annahme-Zähler (Node `acceptSeq`) dieses Sollwerts.
    pub seq: Option<u64>,
    /// Node `releasePending`: manuelle Freigabe steht aus (nichts geschrieben, der Aktuator meldet selbst); unterdrückt
    /// wie `read_error` das `control_write_error`, aber ohne `readError: true` im Ergebnis.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub release_pending: bool,
    /// Node `deferred`: Eintritt zurückgestellt (nichts geschrieben, der Aktuator meldet selbst); wie `release_pending`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deferred: bool,
}

/// Antwort auf `revoke` (Node `{ revoked }`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Revoke {
    pub revoked: bool,
    /// Node `idle`: nichts zurückzunehmen, der Aktuator steht schon im Eigenverbrauch (`endInvalidPlanSetpoint` endet
    /// bei `revoked || idle`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
}

/// Stand eines Aktuators (Node `status()`), für `/api/status` `batteryActuators`/`sungrowEms`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ActuatorStatus {
    pub actuator: String,
    pub owns: bool,
    /// Übrige Felder wortgleich wie Node (`target`, `decision`, `lastCommand`, `device`, `error`, `writesToday` …).
    #[serde(flatten)]
    pub detail: serde_json::Map<String, Value>,
}

/// Akku-Aktuatoren (Host über alle Hersteller; `name` = Profil-`emulate`, z. B. `deye-hp3`, `sungrow-ems`).
#[async_trait]
pub trait BatteryActuator: Send + Sync {
    /// Gibt es einen Aktuator dieses Namens (Node `supports`)?
    fn supports(&self, name: &str) -> bool;
    /// Aktueller Annahme-Zähler (Node `acceptSeq`), um später nur ältere Sollwerte zurückzunehmen.
    fn accept_seq(&self, name: &str) -> Option<u64>;
    /// Sollwert übernehmen (Node `applySetpoint(name, target, value, source, opts)`).
    async fn apply_setpoint(&self, name: &str, target: BatteryTarget, value: f64, source: &str, opts: ApplyOptions) -> ActuatorApply;
    /// Sollwert zurücknehmen, außer ein neuerer kam nach `unless_accepted_after` (Node `revoke`).
    async fn revoke(&self, name: &str, reason: &str, unless_accepted_after: Option<u64>) -> Revoke;
    /// Regeltakt (Node `tick`, alle `regulateEveryMs`; im Not-Halt nichts).
    async fn tick(&self);
    /// Alle in den Eigenverbrauch zurück (Herunterfahren, Not-Halt-Eintritt). Node `release(reason)`.
    async fn release_all(&self, reason: &str);
    fn status(&self) -> Vec<ActuatorStatus>;
    /// Not-Halt-Eintritt (Node `control-commands.js:236–240`: `devices.batteryEms = await
    /// ctx.sungrowEms?.emergencyStop?.()`, `devices.batteryActuators = await ctx.batteryActuators?.emergencyStop?.()`):
    /// Paare `(Geräte-Schlüssel, Node-Ergebnis)` in Node-Reihenfolge, Schlüssel `batteryEms` bzw. `batteryActuators`.
    /// Leer = kein Aktuator (der Kern meldet dann `null`). Der Kern übernimmt die Paare in `devices` und protokolliert
    /// `ok: false` selbst. Vorgabe = bisheriges Verhalten (`release_all` + `{ok:true}`).
    async fn emergency_stop(&self) -> Vec<(String, Value)> {
        if self.status().is_empty() {
            return Vec::new();
        }
        self.release_all("emergency_stop").await;
        vec![("batteryActuators".into(), serde_json::json!({ "ok": true }))]
    }
}

/// Leer: kein Aktuator (wie Node ohne Profil mit `emulate`).
pub struct NoBatteryActuator;

#[async_trait]
impl BatteryActuator for NoBatteryActuator {
    fn supports(&self, _name: &str) -> bool {
        false
    }
    fn accept_seq(&self, _name: &str) -> Option<u64> {
        None
    }
    async fn apply_setpoint(&self, name: &str, _t: BatteryTarget, _v: f64, _s: &str, _o: ApplyOptions) -> ActuatorApply {
        ActuatorApply { ok: false, blocked: true, error: Some(format!("unsupported emulate: {name}")), ..ActuatorApply::default() }
    }
    async fn revoke(&self, _name: &str, _reason: &str, _u: Option<u64>) -> Revoke {
        Revoke::default()
    }
    async fn tick(&self) {}
    async fn release_all(&self, _reason: &str) {}
    fn status(&self) -> Vec<ActuatorStatus> {
        Vec::new()
    }
}
