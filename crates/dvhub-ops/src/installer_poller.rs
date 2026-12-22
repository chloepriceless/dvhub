//! Der 30-s-Abrufer der Anlage beim Installateur-Portal (Node `services/installer-portal-client.js` @84694cce:
//! `startPolling`, `doPoll`, `execLoopback`, `commandLicensed`, `redactPortalResult`).
//!
//! Alle 30 s (erster Takt nach 15 s) fragt die Anlage das Portal (`POST /api/poll`, `x-appliance-token`) und führt die
//! gelieferten Kommandos gegen ihre **eigenen** `/api/*`-Routen aus (Loopback, gleiche Schranken wie im Klickweg des
//! Kunden). Schutzbedingungen wie Node, in dieser Reihenfolge je Kommando:
//!
//! 1. nur die vier bekannten Typen (`open_tunnel`, `close_tunnel`, `updates_check`, `license_activate`), alles andere
//!    bekommt `unknown_command`;
//! 2. ohne Freigabe im Portal (`approved: false`) werden gar keine Kommandos angenommen;
//! 3. Kopplung noch gültig (gleiche Generation, Portal-Zugang an, gleiches Token), sonst Abbruch ohne Ausführung;
//! 4. Lizenz je Kommando neu geprüft: `license_activate` und `close_tunnel` immer erlaubt; `open_tunnel` und
//!    `updates_check` mit `isSupportEligible`; sonst `isProActive` – ohne → `403 license_required`;
//! 5. `open_tunnel` nur mit Kunden-Freigabe `installerPortal.allowTunnel === true` → sonst `403 tunnel_not_permitted`;
//! 6. mitgeschickte Relay-Ports (`shellPort`/`webPort`) werden erst validiert und übernommen; danach gelten
//!    Kopplung, Lizenz und Freigabe noch einmal;
//! 7. Ausführung per Loopback mit `Bearer <apiToken>` und dem Host-Header aus `allowedHosts[0]`; `x-confirm-legal-gate`
//!    setzt die Anlage **nie**. Tunnel-Antworten gehen nur als feste Codes ans Portal, alle anderen ohne `uiToken`.
//!
//! Nicht portiert (siehe `docs/abweichungen/q-p16-installateur-red-test.md`): Kompakt-Status, Tagesbericht und
//! Fehler-Stapel im Poll-Körper, Sidecar-Datei, vorgemerkte Abmeldung.
//!
//! Abweichend von Node (1.1.1, O2-1): Ein 401 des Portals beendet die Kopplung erst, wenn es sich über 24 h und mindestens
//! zehn Abrufe bestätigt. Bis dahin fragt die Box in wachsendem Abstand (bis 30 min) ohne Anlagendaten nach.

use crate::installer_client;
use crate::installer_portal;
use crate::installer_portal_client::PortalClient;
use crate::support_tunnel;
use crate::support_tunnel_codes::{portal_tunnel_result, tunnel_detail_code, tunnel_error_code};
use crate::web::push_log;
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_core::{Ctx, Service};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// Node `COMMAND_TYPES`.
pub const COMMAND_TYPES: [&str; 4] = ["open_tunnel", "close_tunnel", "updates_check", "license_activate"];
/// Node `POLL_INTERVAL_MS_DEFAULT`.
pub const POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Node: erster Poll nach höchstens 15 s.
pub const FIRST_POLL: Duration = Duration::from_secs(15);

/// Antwortet das Portal 401, gilt die Kopplung erst als beendet, wenn das mindestens so lange …
const REJECT_CONFIRM_MS: i64 = 24 * 60 * 60 * 1000;
/// … und bei mindestens so vielen Abrufen hintereinander so war. Ein Lesefehler im Portal trennt sonst alle Anlagen.
const REJECT_CONFIRM_MIN: i64 = 10;
/// Größter Abstand zwischen zwei Versuchen in dieser Zeit (vorher verdoppelt er sich ab einem Takt).
const REJECT_MAX_WAIT_MS: i64 = 30 * 60 * 1000;
/// Liegt mehr zwischen zwei Ablehnungen (Box aus, Portal nicht erreichbar, Uhr gesprungen), hängt die Ablehnung nicht
/// zusammen und die Frist beginnt von vorn.
const REJECT_MAX_GAP_MS: i64 = 2 * 60 * 60 * 1000;

/// Laufende Bestätigung einer Ablehnung: `(seit, Anzahl)` aus der Kopplungsdatei. Nach einer anderen Antwort steht dort
/// `count: 0`: keine Ablehnung, aber schon im Protokoll gemeldet.
fn rejection(sc: &Map<String, Value>) -> Option<(i64, i64)> {
    let r = sc.get("authRejected")?;
    let since = r.get("since").and_then(Value::as_str).and_then(crate::jsdate::date_parse)?;
    let count = r.get("count").and_then(Value::as_i64).filter(|n| *n > 0)?;
    Some((since, count))
}

/// `(seit, Anzahl)` einschließlich einer Ablehnung gerade eben (`now`). Eine negative Lücke ist eine zurückgestellte Uhr.
fn rejected_again(sc: &Map<String, Value>, now: i64) -> (i64, i64) {
    let last = sc.get("authRejected").and_then(|r| r.get("last")).and_then(Value::as_str).and_then(crate::jsdate::date_parse);
    match (rejection(sc), last) {
        (Some((since, count)), Some(last)) if (0..=REJECT_MAX_GAP_MS).contains(&(now - last)) => (since, count + 1),
        _ => (now, 1),
    }
}

/// Wann nach der letzten Ablehnung wieder gefragt wird.
fn reject_wait_ms(count: i64) -> i64 {
    let step = POLL_INTERVAL.as_millis() as i64;
    (step << (count - 1).clamp(0, 10)).min(REJECT_MAX_WAIT_MS)
}

/// Für die Anzeige: seit wann das Portal die Box abweist, wie oft und ab wann die Kopplung frühestens als beendet gilt.
pub(crate) fn rejection_view(sc: &Map<String, Value>) -> Option<Value> {
    let (since, count) = rejection(sc)?;
    Some(json!({ "since": crate::jsdate::iso(since), "count": count, "endsAt": crate::jsdate::iso(since + REJECT_CONFIRM_MS) }))
}

/// Antwort eines Aufrufs (Node `{ status, json }`).
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub json: Option<Value>,
}

/// Lizenzsicht des Abrufers (Node `ctx.licenseService?.isProActive?.() === true` / `isSupportEligible`).
pub trait LicenseGate: Send + Sync {
    fn pro_active(&self) -> bool;
    fn support_eligible(&self) -> bool;
}

/// Der echte Lizenzdienst; ohne ihn gilt beides als falsch (Node: `undefined === true`).
pub struct GlobalLicense;
impl LicenseGate for GlobalLicense {
    fn pro_active(&self) -> bool {
        crate::license::global().is_some_and(|l| l.is_pro_active())
    }
    fn support_eligible(&self) -> bool {
        crate::license::global().is_some_and(|l| l.is_support_eligible())
    }
}

/// Node `redactPortalResult(value)`: `uiToken` (Formular-Schutz der Box-Oberfläche) gehört nicht ins Portal.
pub fn redact_portal_result(value: &Value) -> Value {
    match value {
        Value::Array(a) => Value::Array(a.iter().map(redact_portal_result).collect()),
        Value::Object(m) => {
            Value::Object(m.iter().filter(|(k, _)| k.as_str() != "uiToken").map(|(k, v)| (k.clone(), redact_portal_result(v))).collect())
        }
        other => other.clone(),
    }
}

fn license_free(t: &str) -> bool {
    matches!(t, "license_activate" | "close_tunnel")
}
fn support_command(t: &str) -> bool {
    matches!(t, "open_tunnel" | "updates_check")
}
fn tunnel_command(t: &str) -> bool {
    matches!(t, "open_tunnel" | "close_tunnel")
}

/// Der Abrufer.
pub struct InstallerPoller {
    client: PortalClient,
    license: Arc<dyn LicenseGate>,
    busy: tokio::sync::Mutex<()>,
}

impl Default for InstallerPoller {
    fn default() -> Self {
        Self::new(Arc::new(GlobalLicense))
    }
}

impl InstallerPoller {
    pub fn new(license: Arc<dyn LicenseGate>) -> Self {
        Self { client: PortalClient::new(), license, busy: tokio::sync::Mutex::new(()) }
    }

    fn commandlicensed(&self, t: &str) -> bool {
        if license_free(t) {
            return true;
        }
        if support_command(t) { self.license.support_eligible() } else { self.license.pro_active() }
    }

    /// Node `request(url, { method, headers, body })` (kein Proxy, keine Weiterleitungen, 15 s).
    async fn request(&self, method: reqwest::Method, url: &str, headers: &[(&str, String)], body: Option<&Value>) -> Result<Reply, String> {
        self.client.request(method, url, headers, body).await
    }

    /// Node `execLoopback(cmd)`: gegen die eigene HTTP-Schnittstelle, damit die Schranken der echten Routen gelten.
    pub async fn exec_loopback(&self, ctx: &Ctx, cmd: &Value) -> Result<Reply, String> {
        let cfg = ctx.config.effective();
        let port_n = to_number(cfg.get("httpPort"));
        // Der gebundene Port zuerst; Node nimmt `httpPort`, ohne den 80.
        let port = match ctx.ports.serve_info.http_port().filter(|p| *p != 0) {
            Some(p) => p.to_string(),
            None if port_n.is_finite() && port_n != 0.0 => to_js_string(Some(&num(port_n))),
            None => "80".to_string(),
        };
        let base = format!("http://127.0.0.1:{port}");
        // Host-Header, den die Host-Allowlist akzeptiert (sie hat keinen Loopback-Bypass).
        let allowed_first = cfg
            .get("allowedHosts")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|h| truthy(Some(h))))
            .map(|h| to_js_string(Some(h)));
        let mut headers: Vec<(&str, String)> = Vec::new();
        if let Some(h) = allowed_first {
            headers.push(("host", h));
        }
        let token = cfg.get("apiToken");
        let auth = format!("Bearer {}", if truthy(token) { to_js_string(token) } else { String::new() });
        headers.push(("authorization", auth));
        let empty = json!({});
        let args = cmd.get("args").filter(|a| truthy(Some(a))).unwrap_or(&empty);
        let ty = cmd.get("type").and_then(Value::as_str).unwrap_or("");
        match ty {
            "open_tunnel" => {
                let ttl = to_number(args.get("ttlMin"));
                let mut body = Map::new();
                body.insert("ttlMin".into(), if ttl.is_finite() && ttl != 0.0 { num(ttl) } else { json!(60) });
                // Ohne apiToken zählt der Bearer nicht → Tunnel-UI-Nonce in-process holen.
                if !truthy(token)
                    && let Some(t) = support_tunnel::global().map(|t| t.status()).and_then(|s| s.get("uiToken").cloned())
                {
                    body.insert("uiToken".into(), t);
                }
                self.request(reqwest::Method::POST, &format!("{base}/api/support/tunnel/open"), &headers, Some(&Value::Object(body))).await
            }
            "close_tunnel" => {
                self.request(reqwest::Method::POST, &format!("{base}/api/support/tunnel/close"), &headers, Some(&json!({}))).await
            }
            "license_activate" => {
                // Lizenz für den Kunden einspielen — gleicher Weg wie in den Einstellungen.
                let k = args.get("key");
                let key = if truthy(k) { to_js_string(k) } else { String::new() };
                self.request(reqwest::Method::POST, &format!("{base}/api/license/activate"), &headers, Some(&json!({ "key": key }))).await
            }
            "updates_check" => self.request(reqwest::Method::GET, &format!("{base}/api/admin/update/check"), &headers, None).await,
            _ => Ok(Reply { status: 400, json: Some(json!({ "ok": false, "error": "unknown_command" })) }),
        }
    }

    /// Node `pollOnce()`: höchstens ein Poll gleichzeitig (ein langsames Kommando darf sich nicht mit dem nächsten
    /// Takt überholen). Ergebnis wie Node `doPoll` (`skipped`/`ok`/`aborted`/`revoked`/`error`).
    pub async fn poll_once(&self, ctx: &Ctx) -> Value {
        let Ok(_g) = self.busy.try_lock() else { return json!({ "skipped": true, "reason": "inflight" }) };
        self.do_poll(ctx).await
    }

    async fn do_poll(&self, ctx: &Ctx) -> Value {
        if !installer_portal::enabled(ctx) {
            return json!({ "skipped": true, "reason": "disabled" });
        }
        let dir = &ctx.paths.data_dir;
        let Some(mut sc) = installer_client::load_sidecar(dir).filter(|s| truthy(s.get("applianceToken"))) else {
            return json!({ "skipped": true });
        };
        if truthy(sc.get("revoked")) {
            return json!({ "skipped": true, "reason": "revoked" });
        }
        let Some(appliance_id) = crate::support_tunnel::read_appliance_id(dir) else {
            return json!({ "skipped": true, "reason": "no_appliance_id" });
        };
        let gen_ = installer_client::generation();
        if installer_client::with_mem(&sc, &appliance_id, |m| m.revoked) {
            return json!({ "skipped": true, "reason": "revoked" });
        }
        let rejected = rejection(&sc);
        if let Some((_, count)) = rejected
            && let Some(last) = sc.get("lastPollAt").and_then(Value::as_str).and_then(crate::jsdate::date_parse)
        {
            // Zurückgestellte Uhr (negativ): nicht warten.
            let waited = ctx.clock.now_ms() - last;
            if (0..reject_wait_ms(count)).contains(&waited) {
                return json!({ "skipped": true, "reason": "token_rejected_wait" });
            }
        }
        let token = to_js_string(sc.get("applianceToken"));
        let portal_url = to_js_string(sc.get("portalUrl"));
        let token_h = [("x-appliance-token", token.clone())];
        let aborted = || json!({ "ok": false, "aborted": true });
        let current = || installer_portal::still_current(ctx, gen_, &token);
        let now_iso = || crate::jsdate::iso(ctx.clock.now_ms());
        let pro = self.license.pro_active();
        // Tagesbericht: fertig gerechneten beilegen, sonst im Hintergrund anstoßen.
        let day_report = if pro && rejected.is_none() { crate::installer_report::take_day_report(ctx, &sc) } else { None };
        let db = ctx.db.clone().map(dvhub_core::ports::db::PortSql);
        let db_ref = db.as_ref().map(|d| d as &dyn dvhub_sql::Sql);
        let err_batch = if truthy(sc.get("approved")) && rejected.is_none() {
            installer_client::take_errors(db_ref, &sc, &appliance_id).await
        } else {
            installer_client::ErrBatch::default()
        };
        // Solange das Portal die Box abweist, nur nachfragen und keine Daten der Anlage mitschicken.
        let body = if rejected.is_some() {
            json!({ "applianceId": appliance_id })
        } else {
            Self::build_poll_body(ctx, pro, &appliance_id, day_report.as_ref(), &err_batch)
        };
        // Ein Fehler im Poll (Netz, Zeitgrenze, Antwort ohne `ok`) landet in `lastError` (Node `catch` in `doPoll`).
        let fail = |mut sc: Map<String, Value>, msg: String| {
            if !current() {
                return aborted();
            }
            let e = clip(&msg, 200);
            sc.insert("lastError".into(), json!(e));
            sc.insert("lastPollAt".into(), json!(now_iso()));
            installer_client::try_save_sidecar_if(ctx, &sc, &current);
            json!({ "ok": false, "error": e })
        };
        let r = match self.request(reqwest::Method::POST, &format!("{portal_url}/api/poll"), &token_h, Some(&body)).await {
            Ok(r) => r,
            Err(e) => return fail(sc, e),
        };
        if !current() {
            return aborted();
        }
        // Abgelehnt im Portal: eindeutig, sofort beendet. Ein 401 (oder ein fremdes 410) erst nach Bestätigung.
        let declined = r.status == 410 && r.json.as_ref().and_then(|j| j.get("error")).and_then(Value::as_str) == Some("pairing_declined");
        if r.status == 401 || r.status == 410 {
            let now = ctx.clock.now_ms();
            let (since, count) = rejected_again(&sc, now);
            let reported = sc.contains_key("authRejected");
            sc.insert("lastPollAt".into(), json!(now_iso()));
            if !declined && (count < REJECT_CONFIRM_MIN || now - since < REJECT_CONFIRM_MS) {
                sc.insert(
                    "authRejected".into(),
                    json!({ "since": crate::jsdate::iso(since), "count": count, "last": crate::jsdate::iso(now) }),
                );
                sc.insert("lastError".into(), json!("Das Portal erkennt diese Box gerade nicht an. DVhub versucht es weiter."));
                installer_client::try_save_sidecar_if(ctx, &sc, &current);
                if !reported {
                    push_log(ctx, "installer_portal_token_rejected", json!({ "portalUrl": portal_url, "status": r.status }));
                }
                return json!({ "ok": false, "error": "token_rejected", "count": count });
            }
            // Die Kopplung gilt als tot, weitere Polls unterbleiben bis zum Trennen/Neukoppeln.
            sc.remove("authRejected");
            sc.insert("lastError".into(), json!(if declined { "pairing_declined" } else { "token_invalid" }));
            sc.insert("revoked".into(), json!(true));
            // Gilt auch, wenn sich die Datei nicht schreiben lässt.
            installer_client::with_mem(&sc, &appliance_id, |m| m.revoked = true);
            installer_client::try_save_sidecar_if(ctx, &sc, &current);
            push_log(ctx, "installer_portal_poll_revoked", json!({ "portalUrl": portal_url }));
            return json!({ "ok": false, "revoked": true });
        }
        let pj = r.json.as_ref().filter(|j| truthy(j.get("ok")));
        let Some(pj) = pj else {
            // Eine andere Antwort: Das Portal lehnt diese Box nicht durchgehend ab.
            if sc.contains_key("authRejected") {
                sc.insert("authRejected".into(), json!({ "count": 0 }));
            }
            let err = r.json.as_ref().and_then(|j| j.get("error")).filter(|e| truthy(Some(e))).map(|e| to_js_string(Some(e)));
            return fail(sc, err.unwrap_or_else(|| format!("poll_http_{}", r.status)));
        };
        if sc.remove("authRejected").is_some() {
            push_log(ctx, "installer_portal_token_accepted_again", json!({ "portalUrl": portal_url }));
        }
        let approved = pj.get("approved") != Some(&Value::Bool(false));
        // Ohne Freigabe im Portal werden keine Kommandos angenommen.
        let commands: Vec<Value> =
            if approved { pj.get("commands").and_then(Value::as_array).cloned().unwrap_or_default() } else { Vec::new() };
        let mut results: Vec<Value> = Vec::new();
        for cmd in &commands {
            let Some(entry) = self.run_command(ctx, cmd, &current).await else { return aborted() };
            results.push(entry);
        }
        if !results.is_empty() && current() {
            // Ergebnis-Report ist best-effort.
            let _ = self
                .request(
                    reqwest::Method::POST,
                    &format!("{portal_url}/api/command-result"),
                    &token_h,
                    Some(&json!({ "applianceId": appliance_id, "results": results })),
                )
                .await;
        }
        if !current() {
            return aborted();
        }
        sc.insert("lastPollAt".into(), json!(now_iso()));
        sc.insert("lastError".into(), Value::Null);
        sc.insert("approved".into(), json!(approved));
        // Nur nach Freigabe speichert das Portal den Bericht – dann gilt er als gemeldet.
        if approved && let Some(day) = day_report.as_ref().and_then(|r| r.get("day")).cloned() {
            sc.insert("lastDayReported".into(), day);
            crate::installer_report::clear_pending_report();
        }
        if approved {
            installer_client::apply_errors_ack(db_ref, &sc, &appliance_id, &err_batch, pj.get("errorsAck")).await;
            if !current() {
                return aborted();
            }
        }
        let (ack, ovr) = installer_client::with_mem(&sc, &appliance_id, |m| (installer_client::effective_ack(&sc, m), m.override_));
        if ack > 0 || ovr || sc.contains_key("errorAckId") {
            sc.insert("errorAckId".into(), json!(ack));
        }
        // Erst wenn die Datei den neuen Stand trägt, zählt sie nach einem Reset wieder.
        let saved = installer_client::try_save_sidecar_if(ctx, &sc, &current);
        installer_client::with_mem(&sc, &appliance_id, |m| {
            m.ack = ack;
            if saved {
                m.override_ = false;
            }
        });
        json!({ "ok": true, "approved": approved, "executed": results.len() })
    }

    /// Poll-Anfrage: Lizenz, Laufzeit, Support, Kurzstatus (nur mit Pro), Tagesbericht und Fehlerstapel.
    fn build_poll_body(
        ctx: &Ctx,
        pro: bool,
        appliance_id: &str,
        day_report: Option<&Value>,
        err_batch: &installer_client::ErrBatch,
    ) -> Value {
        // Ohne aktives Pro nur die Lizenz-Info, keine Live-Werte (auch nicht, wenn supportEligible den Fernsupport erlaubt).
        let mut body = Map::new();
        body.insert("applianceId".into(), json!(appliance_id));
        body.insert("license".into(), installer_client::build_license_info());
        body.insert("runtime".into(), crate::installer_report::build_runtime_info(ctx));
        body.insert("support".into(), crate::installer_report::build_support_info(ctx));
        body.insert(
            "status".into(),
            if pro { ctx.ports.portal_compact_status.get().compact_status().unwrap_or(Value::Null) } else { Value::Null },
        );
        if let Some(r) = day_report {
            body.insert("dayReport".into(), r.clone());
        }
        if !err_batch.errors.is_empty() {
            body.insert("errors".into(), Value::Array(err_batch.errors.clone()));
        }
        if err_batch.reset {
            body.insert("errorsReset".into(), json!(true));
        }
        Value::Object(body)
    }

    /// Führt ein Portal-Kommando aus (Lizenz, Tunnel-Freigabe, Relay-Ports, lokaler Aufruf) und liefert den Ergebnis-Eintrag.
    /// `None`: Kopplung nicht mehr aktuell, der ganze Poll wird abgebrochen.
    async fn run_command(&self, ctx: &Ctx, cmd: &Value, current: &(dyn Fn() -> bool + Sync)) -> Option<Value> {
        let ty = cmd.get("type").and_then(Value::as_str).filter(|t| COMMAND_TYPES.contains(t));
        let Some(ty) = ty else {
            let mut o = Map::new();
            if let Some(id) = cmd.get("id") {
                o.insert("id".into(), id.clone());
            }
            o.insert("ok".into(), json!(false));
            o.insert("error".into(), json!("unknown_command"));
            return Some(Value::Object(o));
        };
        if !current() {
            return None;
        }
        // JSON.stringify lässt ein fehlendes `id` weg.
        let id = cmd.get("id").cloned();
        let entry = |ok: bool, status: u16, result: Value| {
            let mut o = Map::new();
            if let Some(i) = &id {
                o.insert("id".into(), i.clone());
            }
            o.insert("ok".into(), json!(ok));
            o.insert("status".into(), json!(status));
            o.insert("result".into(), result);
            Value::Object(o)
        };
        let denied = |status: u16, error: &str| entry(false, status, json!({ "ok": false, "error": error }));
        // Ohne gültige Lizenz ist das Portal auf „Lizenz einspielen“ beschränkt (je Kommando neu geprüft); Tunnel
        // schließen geht immer (der Kill-Switch hängt nie an der Lizenz).
        if !self.commandlicensed(ty) {
            push_log(ctx, "installer_portal_command_denied", json!({ "type": ty, "reason": "license_required" }));
            return Some(denied(403, "license_required"));
        }
        if ty == "open_tunnel" && !installer_portal::tunnel_allowed(ctx) {
            push_log(ctx, "installer_portal_command_denied", json!({ "type": ty }));
            return Some(denied(403, "tunnel_not_permitted"));
        }
        // Das Portal hat die Box beim Relay eingetragen und schickt die Ports mit: erst übernehmen (nur gültige
        // Relay-Ports), dann öffnen.
        let mut ports_note: Option<Value> = None;
        let args = cmd.get("args").filter(|a| a.is_object());
        if ty == "open_tunnel" && args.is_some_and(|a| a.get("shellPort").is_some() || a.get("webPort").is_some()) {
            let a = args.cloned().unwrap_or(Value::Null);
            let ports = support_tunnel::validate_relay_ports(&a);
            let saved = match (&ports, support_tunnel::global()) {
                (Some(_), Some(t)) => Some(t.assign_relay_ports(&a, Some(&json!({ "via": "installer_portal" }))).await),
                _ => None,
            };
            let ok = saved.as_ref().is_some_and(|s| s.get("ok") == Some(&Value::Bool(true)));
            if ports.is_none() || !ok {
                let error = if ports.is_none() {
                    "invalid_ports"
                } else {
                    let e = saved
                        .as_ref()
                        .and_then(|s| s.get("error"))
                        .filter(|e| truthy(Some(e)))
                        .cloned()
                        .unwrap_or(json!("ports_not_saved"));
                    tunnel_error_code(Some(&e))
                };
                let detail = saved.as_ref().and_then(|s| s.get("detail")).filter(|d| !d.is_null()).map(|d| tunnel_detail_code(Some(d)));
                let mut res = Map::new();
                res.insert("ok".into(), json!(false));
                res.insert("error".into(), json!(error));
                let mut logd = Map::new();
                logd.insert("type".into(), json!(ty));
                logd.insert("reason".into(), json!(error));
                if let Some(d) = detail {
                    res.insert("detail".into(), json!(d));
                    logd.insert("detail".into(), json!(d));
                }
                push_log(ctx, "installer_portal_command_denied", Value::Object(logd));
                return Some(entry(false, 400, Value::Object(res)));
            }
            // Das Übernehmen kann auf die Sperre warten: Kopplung, Freigabe und Lizenz müssen danach noch gelten.
            if !current() {
                return None;
            }
            let denied_now = if !self.commandlicensed(ty) {
                Some("license_required")
            } else if !installer_portal::tunnel_allowed(ctx) {
                Some("tunnel_not_permitted")
            } else {
                None
            };
            if let Some(d) = denied_now {
                push_log(ctx, "installer_portal_command_denied", json!({ "type": ty, "reason": d }));
                return Some(denied(403, d));
            }
            // Nur flüchtig übernommen (z. B. Platte voll) — das Portal soll den Grund sehen.
            if let Some(s) = saved.as_ref().filter(|s| s.get("persisted") == Some(&Value::Bool(false))) {
                ports_note = Some(json!({ "portsSaved": false, "detail": tunnel_detail_code(s.get("detail")) }));
            }
        }
        let out = match self.exec_loopback(ctx, cmd).await {
            Ok(o) => o,
            Err(e) => Reply { status: 0, json: Some(json!({ "ok": false, "error": clip(&e, 160) })) },
        };
        let ok = out.json.as_ref().is_some_and(|j| truthy(j.get("ok")));
        let mut result = if tunnel_command(ty) {
            portal_tunnel_result(out.json.as_ref().unwrap_or(&Value::Null))
        } else {
            redact_portal_result(out.json.as_ref().unwrap_or(&Value::Null))
        };
        if let (Some(Value::Object(n)), true, Value::Object(m)) = (&ports_note, ok, &mut result) {
            for (k, v) in n {
                m.insert(k.clone(), v.clone());
            }
        }
        push_log(ctx, "installer_portal_command_executed", json!({ "type": ty, "ok": ok }));
        Some(entry(ok, out.status, result))
    }
}

/// JS `String(x).slice(0, n)` (in UTF-16-Einheiten).
fn clip(s: &str, n: usize) -> String {
    dvhub_config::js::utf16_prefix(s, n)
}

/// Dienst: der 30-s-Takt (Node `startPolling`; Node startet ihn beim Koppeln und beim Serverstart).
#[derive(Default)]
pub struct InstallerPollerDienst;

#[async_trait::async_trait]
impl Service for InstallerPollerDienst {
    fn name(&self) -> &'static str {
        "installer_portal_client"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        crate::installer_portal::mark_started();
        let poller = Arc::new(InstallerPoller::default());
        tokio::spawn(run_loop(ctx, poller, POLL_INTERVAL));
        Ok(())
    }
    async fn stop(&self) {
        // Die Schleife endet über `ctx.shutdown`.
    }
}

/// Erster Poll nach `min(15 s, Takt)`, dann im Takt (Node: `setTimeout` + `setInterval` nebeneinander; ein laufender
/// Poll lässt den nächsten Takt ausfallen).
pub async fn run_loop(ctx: Ctx, poller: Arc<InstallerPoller>, interval: Duration) {
    let first = tokio::time::sleep(FIRST_POLL.min(interval));
    tokio::pin!(first);
    let mut first_done = false;
    let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            () = &mut first, if !first_done => { first_done = true; }
            _ = iv.tick() => {}
            () = ctx.shutdown.wait() => break,
        }
        // Jeder Takt holt auch eine vorgemerkte Abmeldung nach – unabhängig davon, ob der Portal-Zugang noch eingeschaltet ist.
        let (c, cl) = (ctx.clone(), poller.client.clone());
        tokio::spawn(async move {
            let _ = installer_client::retry_pending_release(&c, &cl).await;
        });
        let _ = poller.poll_once(&ctx).await;
    }
}
