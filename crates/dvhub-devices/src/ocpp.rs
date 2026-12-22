//! `services/wallbox/ocpp.js` @84694cce — Wallbox über DVhubs OCPP-Zentrale (OCPP 1.6J, [`crate::ocpp_server`]).
//! Laden = Ladeprofil (TxDefaultProfile, Profil 4711) und – steckt das Auto ohne Vorgang – `RemoteStartTransaction`;
//! Stopp = Profil 0 A; Freigeben = `ClearChargingProfile`.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, n, num_of, read_only_res, setting_str};
use crate::wallbox_steps::{StepOpts, may_proceed, step_aborted};

pub const PROFILE_ID: u32 = 4711;
/// Kennung, mit der DVhub Ladevorgänge startet; daran erkennt die Zentrale die eigenen.
pub const ID_TAG: &str = "DVhub";
/// So lange nach einem angenommenen `RemoteStartTransaction` kann der Vorgang noch beginnen (OCPP `ConnectionTimeOut`, üblich 60 s).
const START_PENDING: Duration = Duration::from_secs(60);
pub const PLUGGED: [&str; 5] = ["Preparing", "Charging", "SuspendedEV", "SuspendedEVSE", "Finishing"];

/// Was der Treiber von der Zentrale braucht (Node `server.callAction/chargePoint/list`).
#[async_trait]
pub trait OcppApi: Send + Sync {
    /// `{ ok, payload }` oder `{ ok: false, error }`.
    async fn call_action(&self, cp: &str, action: &str, payload: Value) -> Value;
    /// Ansicht eines Ladepunkts (wie Node `chargePoint(id)`), `None` = unbekannt.
    fn charge_point(&self, id: &str) -> Option<Value>;
    fn list(&self) -> Vec<Value>;
    /// Hat DVhub den Ladevorgang `tx` gestartet ([`ID_TAG`])? `None` = unbekannt (Vorgang begann vor dem Start der Zentrale).
    fn own_transaction(&self, _cp: &str, _connector: u32, _tx: &Value) -> Option<bool> {
        None
    }
}

pub struct OcppAdapter {
    s: Settings,
    io: Io,
    server: Arc<dyn Fn() -> Option<Arc<dyn OcppApi>> + Send + Sync>,
    /// Letzter angenommener Ladestart.
    started: Mutex<Option<Instant>>,
}

pub fn create_ocpp_adapter(s: Settings, io: Io, server: Arc<dyn Fn() -> Option<Arc<dyn OcppApi>> + Send + Sync>) -> ChargerRef {
    Arc::new(OcppAdapter { s, io, server, started: Mutex::new(None) })
}

impl OcppAdapter {
    fn connector_id(&self) -> u32 {
        let c = num_of((self.s)().get("connectorId"));
        js_max(1.0, if c.is_nan() || c == 0.0 { 1.0 } else { c }) as u32
    }
    fn cp_id(&self) -> String {
        let want = setting_str(&(self.s)(), "chargePointId");
        if !want.is_empty() {
            return want;
        }
        (self.server)()
            .and_then(|s| s.list().into_iter().find(|c| c.get("connected") == Some(&Value::Bool(true))))
            .and_then(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    }
    fn profile(&self, limit_a: f64) -> Value {
        json!({
            "connectorId": self.connector_id(),
            "csChargingProfiles": {
                "chargingProfileId": PROFILE_ID,
                "stackLevel": 1,
                "chargingProfilePurpose": "TxDefaultProfile",
                "chargingProfileKind": "Relative",
                "chargingSchedule": {"chargingRateUnit": "A", "chargingSchedulePeriod": [{"startPeriod": 0, "limit": n(limit_a)}]},
            },
        })
    }
    async fn send(&self, action: &str, payload: Value) -> Value {
        self.send_to(self.cp_id(), action, payload).await
    }
    /// Sendet an eine festgehaltene Station (ein Ladebefehl löst `cpId()` nur einmal auf).
    async fn send_to(&self, id: String, action: &str, payload: Value) -> Value {
        let Some(s) = (self.server)().filter(|_| !id.is_empty()) else {
            return json!({"ok": false, "error": "OCPP: Zentrale aus oder kein Ladepunkt verbunden"});
        };
        if let Err(e) = self.io.permit_write("wallbox:ocpp", action).await {
            return json!({"ok": false, "error": e});
        }
        let r = s.call_action(&id, action, payload).await;
        if r.get("ok") != Some(&Value::Bool(true)) {
            return r;
        }
        match r.pointer("/payload/status").filter(|v| dvhub_config::js::truthy(Some(v))) {
            Some(st) if st != "Accepted" => {
                json!({"ok": false, "error": format!("OCPP {action}: {}", dvhub_config::js::to_js_string(Some(st)))})
            }
            _ => json!({"ok": true}),
        }
    }
}

#[async_trait]
impl Charger for OcppAdapter {
    fn kind(&self) -> &'static str {
        "ocpp"
    }
    fn is_configured(&self) -> bool {
        (self.server)().is_some() && !self.cp_id().is_empty()
    }
    fn has(&self, m: &str) -> bool {
        matches!(m, "identity" | "haltRelease")
    }
    fn identity(&self) -> Option<String> {
        let id = self.cp_id();
        (!id.is_empty()).then(|| format!("ocpp|{id}|{}", self.connector_id()))
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let amps = js_max(6.0, a.floor());
        // Station und Connector einmal festhalten: Limit und Start gehen an dieselbe Box (OCPP Box A/B).
        let id = self.cp_id();
        let cid = self.connector_id();
        let r = self.send_to(id.clone(), "SetChargingProfile", self.profile(amps)).await;
        if r.get("ok") != Some(&Value::Bool(true)) {
            return r;
        }
        if !may_proceed(o) {
            return step_aborted();
        }
        let c = (self.server)().and_then(|s| s.charge_point(&id)).and_then(|cp| cp.pointer(&format!("/connectors/{cid}")).cloned());
        if let Some(c) = c {
            let plugged = c.get("status").and_then(Value::as_str).is_some_and(|s| PLUGGED.contains(&s));
            if plugged && c.get("transactionId").is_none_or(Value::is_null) {
                let start = self.send_to(id.clone(), "RemoteStartTransaction", json!({"connectorId": cid, "idTag": ID_TAG})).await;
                if start.get("ok") != Some(&Value::Bool(true)) {
                    return start;
                }
                *self.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
            }
        }
        json!({"ok": true})
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.send("SetChargingProfile", self.profile(0.0)).await
    }
    async fn release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        self.send("ClearChargingProfile", json!({"id": PROFILE_ID})).await
    }
    /// Eigener Vorgang: `RemoteStopTransaction`, danach das Ladeprofil löschen (sonst bliebe die Box für den Kunden gesperrt).
    /// Fremder oder kein Vorgang: nur das Profil löschen. Unbekannter Vorgang: nichts senden – ohne Profil lüde er womöglich stärker.
    async fn halt_release(&self) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let (id, cid) = (self.cp_id(), self.connector_id());
        let srv = (self.server)();
        let cp = srv.as_ref().and_then(|s| s.charge_point(&id)).filter(|c| c.get("connected") == Some(&Value::Bool(true)));
        let (Some(srv), Some(cp)) = (srv, cp) else {
            return json!({"ok": false, "error": "OCPP: Ladepunkt nicht verbunden"});
        };
        let c = cp.pointer(&format!("/connectors/{cid}")).cloned().unwrap_or(Value::Null);
        let st = c.get("status").and_then(Value::as_str).unwrap_or_default();
        let mut stopped = false;
        match c.get("transactionId").filter(|t| !t.is_null()) {
            Some(tx) => match srv.own_transaction(&id, cid, tx) {
                Some(true) => {
                    let r = self.send_to(id.clone(), "RemoteStopTransaction", json!({"transactionId": tx})).await;
                    if r.get("ok") != Some(&Value::Bool(true)) {
                        return r;
                    }
                    stopped = true;
                }
                Some(false) => {}
                None => {
                    return json!({"ok": false, "retry": false, "error": "OCPP: Herkunft des Ladevorgangs unbekannt, nichts gesendet"});
                }
            },
            None if st.is_empty() => return json!({"ok": false, "error": "OCPP: Zustand der Wallbox noch unbekannt"}),
            None if ["Charging", "SuspendedEV", "SuspendedEVSE"].contains(&st) => {
                return json!({"ok": false, "error": "OCPP: Ladevorgang läuft, seine Nummer ist noch unbekannt"});
            }
            None => {
                let started = *self.started.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if PLUGGED.contains(&st) && st != "Finishing" && started.is_some_and(|t| t.elapsed() < START_PENDING) {
                    return json!({"ok": false, "error": "OCPP: Ladestart von DVhub noch unterwegs"});
                }
            }
        }
        let r = self.send_to(id, "ClearChargingProfile", json!({"id": PROFILE_ID})).await;
        // „Unknown“ = die Box kennt das Profil nicht (mehr): genau das Ziel.
        if r.get("ok") != Some(&Value::Bool(true)) && r.get("error") != Some(&json!("OCPP ClearChargingProfile: Unknown")) {
            return r;
        }
        json!({"ok": true, "action": if stopped { "stopped" } else { "released" }})
    }
    async fn status(&self, _fresh: bool) -> Value {
        let id = self.cp_id();
        let cp = if id.is_empty() { None } else { (self.server)().and_then(|s| s.charge_point(&id)) };
        let Some(cp) = cp.filter(|c| c.get("connected") == Some(&Value::Bool(true))) else {
            return json!({"ok": false, "error": format!("OCPP: Ladepunkt {} nicht verbunden", if id.is_empty() { "(keiner)" } else { &id })});
        };
        let c = cp.pointer(&format!("/connectors/{}", self.connector_id())).cloned().unwrap_or(json!({}));
        let st = c.get("status").and_then(Value::as_str);
        let fault = st == Some("Faulted");
        let nn = |k: &str| c.get(k).cloned().filter(|v| !v.is_null()).unwrap_or(Value::Null);
        json!({
            "ok": true,
            "connected": if fault { Value::Null } else { json!(st.is_some_and(|s| PLUGGED.contains(&s))) },
            "charging": st == Some("Charging"),
            "carState": if fault { json!("error") } else if matches!(st, Some("SuspendedEV" | "SuspendedEVSE" | "Preparing")) { json!("waiting") } else if st == Some("Finishing") { json!("complete") } else { Value::Null },
            "powerW": nn("powerW"),
            "currentA": nn("currentA"),
            "vehicleSocPct": null,
            "raw": {"chargePointId": id, "status": nn("status"), "transactionId": nn("transactionId"), "energyWh": nn("energyWh"), "vendor": cp.get("vendor").cloned().unwrap_or(Value::Null), "model": cp.get("model").cloned().unwrap_or(Value::Null)},
        })
    }
}
