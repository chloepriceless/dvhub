//! Der Zustand der Anlage beim Installateur-Portal (Node `services/installer-portal-client.js` @84694cce, `createInstallerPortalClient`):
//! Kopplung (`claim`), Trennen (`disconnect`), `status`, Kopplungsdatei und vorgemerkte Abmeldung.
//!
//! **Kopplungsdatei** `${DATA_DIR}/installer-portal-client.json` (Node `SIDECAR_NAME`): `portalUrl`, `applianceToken`,
//! `approved`, `pairedAt`, `lastPollAt`, `lastError`, dazu `revoked`, `errorAckId` und `lastDayReported`; JSON mit zwei
//! Leerzeichen eingerückt, Rechte 0600 (sie enthält den Geräteschlüssel fürs Portal), atomar über `<datei>.tmp`.
//! Die Datei ist die einzige Quelle: die Kopplung übersteht den Neustart und lässt sich mit 1.0.x austauschen
//! (unbekannte Felder bleiben beim Schreiben erhalten).
//!
//! **Vorgemerkte Abmeldung** `installer-portal-release.json` (Node `RELEASE_PENDING_NAME`): ist das Portal beim Trennen
//! nicht erreichbar, wiederholt der Poll-Takt die Abmeldung, bis das Portal sie bestätigt (200) oder den Eintrag nicht
//! mehr kennt (401/404); nach 30 Tagen gibt die Anlage auf.
//!
//! Nur im Speicher (nicht in der Datei, wie Node): die Kopplungs-Generation (`claim` und `disconnect` zählen hoch,
//! damit ein beim Trennen noch laufender Poll nichts mehr ausführt und die Datei nicht wiederherstellt) und `mem`
//! (Quittungs-Cursor, Rücksetzen, Widerruf – gilt nur für genau diese Kopplung, auch wenn sich die Datei nicht
//! schreiben lässt).

use crate::installer_portal_client::{PortalClient, is_pairing_code};
use crate::installer_store::{io_code, write_private};
use crate::jsdate::{date_parse, iso};
use crate::keygen_verify::read_appliance_id;
use crate::web::push_log;
use dvhub_config::js::{stringify_pretty, to_js_string, to_number, truthy, utf16_prefix};
use dvhub_core::Ctx;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Node `SIDECAR_NAME`.
pub const SIDECAR_NAME: &str = "installer-portal-client.json";
/// Node `RELEASE_PENDING_NAME`.
pub const RELEASE_PENDING_NAME: &str = "installer-portal-release.json";
/// Node `RELEASE_GIVE_UP_MS`: danach zeigt das Portal die Anlage ohnehin als verwaist.
const RELEASE_GIVE_UP_MS: i64 = 30 * 86_400_000;
/// Node `SAVE_WARN_GAP_MS`.
const SAVE_WARN_GAP: Duration = Duration::from_secs(15 * 60);

// ── Datei ────────────────────────────────────────────────────────────────────────────────────────────────────────

fn sidecar_path(dir: &Path) -> PathBuf {
    dir.join(SIDECAR_NAME)
}
fn release_path(dir: &Path) -> PathBuf {
    dir.join(RELEASE_PENDING_NAME)
}

/// Node `loadSidecar()`: das gespeicherte Objekt, wenn es eine `portalUrl` trägt, sonst `None` (auch bei kaputtem JSON).
pub fn load_sidecar(dir: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(sidecar_path(dir)).ok()?;
    let v = dvhub_config::load::parse_json_text(&text).ok()?;
    let m = v.as_object()?;
    truthy(m.get("portalUrl")).then(|| m.clone())
}

/// Node `saveSidecar(o)`: 0600, atomar über `.tmp`; Fehler = der Name des Dateifehlers (`ENOSPC` …).
pub fn save_sidecar(dir: &Path, o: &Map<String, Value>) -> Result<(), String> {
    write_atomic_private(&sidecar_path(dir), &stringify_pretty(&Value::Object(o.clone())))
}

fn write_atomic_private(p: &Path, text: &str) -> Result<(), String> {
    dvhub_core::disk::blocking(|| {
        use std::os::unix::fs::PermissionsExt;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tmp =
            PathBuf::from(format!("{}.{}.{}.tmp", p.display(), std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let r = write_private(&tmp, text).and_then(|()| {
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            std::fs::rename(&tmp, p)
        });
        r.map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            io_code(&e)
        })
    })
}

/// Node `clearSidecar()`.
pub fn clear_sidecar(dir: &Path) -> bool {
    match dvhub_core::disk::blocking(|| std::fs::remove_file(sidecar_path(dir))) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Node `loadPendingRelease()`: nur mit `portalUrl`, `applianceToken` und `applianceId`.
pub fn load_pending_release(dir: &Path) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(release_path(dir)).ok()?;
    let v = dvhub_config::load::parse_json_text(&text).ok()?;
    let m = v.as_object()?;
    (truthy(m.get("portalUrl")) && truthy(m.get("applianceToken")) && truthy(m.get("applianceId"))).then(|| m.clone())
}

fn clear_pending_release(dir: &Path) {
    let _ = dvhub_core::disk::blocking(|| std::fs::remove_file(release_path(dir)));
}

// ── Zustand im Speicher ──────────────────────────────────────────────────────────────────────────────────────────

/// Node `mem` (M31a): nur im Speicher, nur für genau diese Kopplung. Lässt sich die Kopplungsdatei nicht schreiben,
/// schickte DVhub sonst immer wieder dieselben höchstens 300 Fehler, neuere kämen nie an.
#[derive(Default, Clone)]
pub struct Mem {
    key: String,
    /// Höchste vom Portal bestätigte Fehler-id.
    pub ack: i64,
    /// Nach einem Rücksetzen (neue Datenbank) gilt nur `ack` – der höhere alte Wert in der Datei nicht mehr.
    pub override_: bool,
    /// Die Datenbank ist neu: Portal-Cursor zurücksetzen, ab id 0 senden.
    pub reset_pending: bool,
    /// Kopplung vom Portal abgelehnt.
    pub revoked: bool,
}

#[derive(Default)]
struct State {
    generation: u64,
    mem: Option<Mem>,
    release_running: bool,
    save_warned_at: Option<Instant>,
}

static STATE: Mutex<State> = Mutex::new(State { generation: 0, mem: None, release_running: false, save_warned_at: None });

fn st() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Node `generation`.
pub fn generation() -> u64 {
    st().generation
}

/// Node `++generation` (`claim`, `disconnect`).
pub fn bump_generation() -> u64 {
    let mut s = st();
    s.generation += 1;
    s.generation
}

/// Node `cancelPending()`: eine laufende Kopplungs-Anfrage und einen laufenden Poll verwerfen, ohne die Kopplung zu
/// löschen (z. B. wenn der Kunde den Zugang ausschaltet, während `claim` noch auf das Portal wartet).
pub fn cancel_pending() {
    bump_generation();
}

fn token_fp(sc: &Map<String, Value>) -> String {
    let t = if truthy(sc.get("applianceToken")) { to_js_string(sc.get("applianceToken")) } else { String::new() };
    hex::encode(Sha256::digest(t.as_bytes()))
}

/// Node `memFor(sc, applianceId)` + Änderung in einem Zug.
pub fn with_mem<R>(sc: &Map<String, Value>, appliance_id: &str, f: impl FnOnce(&mut Mem) -> R) -> R {
    let mut s = st();
    let key = json!([s.generation, to_js_string(sc.get("portalUrl")), token_fp(sc), appliance_id]).to_string();
    if s.mem.as_ref().is_none_or(|m| m.key != key) {
        s.mem = Some(Mem { key, ..Mem::default() });
    }
    match s.mem.as_mut() {
        Some(m) => f(m),
        None => f(&mut Mem::default()),
    }
}

/// Node `ackValue(v)`: eine positive ganze Zahl im sicheren Bereich, sonst 0.
pub fn ack_value(v: f64) -> i64 {
    if v.is_finite() && v.fract() == 0.0 && v > 0.0 && v <= 9_007_199_254_740_991.0 { v as i64 } else { 0 }
}

/// Node `fileAck(sc)`.
pub fn file_ack(sc: &Map<String, Value>) -> i64 {
    ack_value(to_number(sc.get("errorAckId")))
}

/// Node `effectiveAck(sc, m)`.
pub fn effective_ack(sc: &Map<String, Value>, m: &Mem) -> i64 {
    if m.override_ { m.ack } else { file_ack(sc).max(m.ack) }
}

/// Node `trySaveSidecar(o)`: im Poll darf ein Schreibfehler (z. B. Platte voll) nichts abbrechen – die bisherige Datei
/// bleibt, Wichtiges merkt sich `mem`. Die Warnung steht höchstens alle 15 Minuten im Protokoll; sie endet bewusst nicht
/// auf `_error`/`_failed`, sonst ginge sie selbst wieder als Fehler ans Portal.
pub fn try_save_sidecar(ctx: &Ctx, o: &Map<String, Value>) -> bool {
    match save_sidecar(&ctx.paths.data_dir, o) {
        Ok(()) => {
            st().save_warned_at = None;
            true
        }
        Err(code) => {
            let warn = {
                let mut s = st();
                let due = s.save_warned_at.is_none_or(|t| t.elapsed() >= SAVE_WARN_GAP);
                if due {
                    s.save_warned_at = Some(Instant::now());
                }
                due
            };
            if warn {
                let stable = crate::relay_sidecar::storage_error_code_name(Some(&code));
                ctx.events.push("installer_portal_state_not_saved", json!({ "code": stable }), dvhub_core::Severity::Warn);
            }
            false
        }
    }
}

static SIDECAR_GUARD: Mutex<()> = Mutex::new(());

fn sidecar_guard() -> MutexGuard<'static, ()> {
    dvhub_core::disk::lock(&SIDECAR_GUARD)
}

/// Speichern nur, solange die Kopplung noch die ist, zu der der Aufruf gehört (`current`), und unter derselben
/// Sperre wie [`disconnect`]: Node ist einfädig, dort kann zwischen Prüfung und Schreiben keine Abmeldung dazwischen
/// kommen; Rust läuft mit mehreren Arbeitern, ein Poll schriebe sonst die Datei nach der Abmeldung wieder zurück.
pub fn try_save_sidecar_if(ctx: &Ctx, o: &Map<String, Value>, current: &dyn Fn() -> bool) -> bool {
    let _g = sidecar_guard();
    if !current() {
        return false;
    }
    try_save_sidecar(ctx, o)
}

// ── Lizenz fürs Portal ───────────────────────────────────────────────────────────────────────────────────────────

fn kwp(v: Option<&Value>) -> Value {
    let n = to_number(v);
    if n.is_finite() && n > 0.0 { dvhub_config::js::num((n * 100.0 + 0.5).floor() / 100.0) } else { Value::Null }
}

/// Node `buildLicenseInfo(ctx)`: Pro aktiv? Lizenzierte kWp? Eingetragene Anlagengröße? Kein Schlüssel, keine
/// Maschinendatei (`getState` schwärzt beides). Ohne Lizenzdienst `null`.
pub fn build_license_info() -> Value {
    let Some(ls) = crate::license::global() else { return Value::Null };
    let s = ls.get_state();
    let pick = |a: &str, b: &str| {
        let v = s.get(a).filter(|v| truthy(Some(v))).or_else(|| s.get(b).filter(|v| truthy(Some(v))));
        v.map_or_else(|| "none".to_string(), |v| to_js_string(Some(v)))
    };
    json!({
        "proActive": ls.is_pro_active(),
        "supportEligible": ls.is_support_eligible(),
        "status": pick("effective_status", "status"),
        "kind": s.get("license_kind").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null),
        "maxKwp": kwp(s.get("max_kwp")),
        "systemKwp": kwp(s.get("system_kwp")),
        "capacityOk": s.get("capacity_ok") != Some(&Value::Bool(false)),
    })
}

// ── status / claim / disconnect ──────────────────────────────────────────────────────────────────────────────────

/// Node `status()`.
pub fn status(ctx: &Ctx) -> Value {
    let dir = &ctx.paths.data_dir;
    let Some(sc) = load_sidecar(dir) else { return json!({ "paired": false }) };
    let aid = read_appliance_id(dir);
    let mem_revoked = {
        let have_mem = st().mem.is_some();
        have_mem && aid.as_deref().is_some_and(|a| with_mem(&sc, a, |m| m.revoked))
    };
    let or_null = |k: &str| sc.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
    let mut out = json!({
        "paired": true,
        "portalUrl": sc.get("portalUrl").cloned().unwrap_or(Value::Null),
        "approved": truthy(sc.get("approved")),
        "pairedAt": or_null("pairedAt"),
        "lastPollAt": or_null("lastPollAt"),
        "lastError": or_null("lastError"),
        "revoked": truthy(sc.get("revoked")) || mem_revoked,
        "applianceId": aid.map_or(Value::Null, Value::from),
    });
    // Nur solange das Portal die Box abweist und DVhub noch nachfragt.
    if let Some(v) = crate::installer_poller::rejection_view(&sc) {
        out["authRejected"] = v;
    }
    out
}

/// Node `claim({ portalUrl, pairingCode, name })`: `Err` trägt die Meldung wie `new Error(...)` (der Code steht vor dem
/// ersten `:`).
pub async fn claim(ctx: &Ctx, client: &PortalClient, portal_url: &Value, pairing_code: &Value, name: &Value) -> Result<Value, String> {
    let dir = &ctx.paths.data_dir;
    let raw = if truthy(Some(portal_url)) { to_js_string(Some(portal_url)) } else { String::new() };
    let url = dvhub_config::js::trim(&raw).trim_end_matches('/').to_string();
    if crate::installer_portal_client::portal_origin(&url).is_none() {
        return Err("portal_url_not_allowed".into());
    }
    let code = if truthy(Some(pairing_code)) { to_js_string(Some(pairing_code)) } else { String::new() };
    if !is_pairing_code(&code) {
        return Err("pairing_code_invalid".into());
    }
    let Some(aid) = read_appliance_id(dir) else { return Err("appliance_id_missing".into()) };
    let gen_ = bump_generation();
    let mut body = Map::new();
    body.insert("applianceId".into(), json!(aid));
    body.insert("code".into(), json!(code));
    let nm = if truthy(Some(name)) { utf16_prefix(&to_js_string(Some(name)), 80) } else { String::new() };
    if !nm.is_empty() {
        body.insert("name".into(), json!(nm));
    }
    body.insert("license".into(), build_license_info());
    let r = client.request(reqwest::Method::POST, &format!("{url}/api/pair/claim"), &[], Some(&Value::Object(body))).await?;
    let j = r.json.as_ref().filter(|j| truthy(j.get("ok")));
    let Some(j) = j.filter(|_| r.status == 200) else {
        let e = r.json.as_ref().and_then(|j| j.get("error")).filter(|e| truthy(Some(e)));
        return Err(e.map_or_else(|| format!("claim_http_{}", r.status), |e| to_js_string(Some(e))));
    };
    if gen_ != generation() {
        // Der Kunde hat während der laufenden Anfrage getrennt (oder neu gekoppelt): Antwort verwerfen, NICHT speichern –
        // und das Portal best-effort informieren, damit dort keine verwaiste Anfrage stehen bleibt.
        if let Some(tok) = j.get("applianceToken").filter(|t| truthy(Some(t))).map(|t| to_js_string(Some(t))) {
            let (c, u, a) = (client.clone(), url.clone(), aid.clone());
            tokio::spawn(async move {
                let _ = c
                    .request(
                        reqwest::Method::POST,
                        &format!("{u}/api/pair/release"),
                        &[("x-appliance-token", tok)],
                        Some(&json!({ "applianceId": a })),
                    )
                    .await;
            });
        }
        return Err("pairing_cancelled".into());
    }
    let mut sc = Map::new();
    sc.insert("portalUrl".into(), json!(url));
    sc.insert("applianceToken".into(), j.get("applianceToken").cloned().unwrap_or(Value::Null));
    sc.insert("approved".into(), json!(j.get("status") == Some(&json!("approved"))));
    sc.insert("pairedAt".into(), json!(iso(ctx.clock.now_ms())));
    sc.insert("lastPollAt".into(), Value::Null);
    sc.insert("lastError".into(), Value::Null);
    {
        // Zwischen Prüfung der Generation und Schreiben darf keine Abmeldung liegen (siehe `try_save_sidecar_if`).
        let _g = sidecar_guard();
        if gen_ != generation() {
            return Err("pairing_cancelled".into());
        }
        save_sidecar(dir, &sc)?;
    }
    push_log(ctx, "installer_portal_client_paired", json!({ "portalUrl": url, "status": j.get("status").cloned().unwrap_or(Value::Null) }));
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if let Some(s) = j.get("status") {
        out.insert("status".into(), s.clone());
    }
    out.insert("portalUrl".into(), json!(url));
    Ok(Value::Object(out))
}

/// Node `disconnect()`: lokal sofort wirksam; das Portal bekommt die Abmeldung vorgemerkt und gleich versucht, klappt es
/// nicht, wiederholt sie der Poll-Takt ([`retry_pending_release`]).
pub fn disconnect(ctx: &Ctx) -> Value {
    disconnect_with(ctx, clear_sidecar)
}

/// [`disconnect`] mit austauschbarem Löschen der Kopplungsdatei (Test: Datenträger, auf dem Löschen scheitert).
#[doc(hidden)]
pub fn disconnect_with(ctx: &Ctx, clear: impl FnOnce(&Path) -> bool) -> Value {
    let dir = &ctx.paths.data_dir;
    let guard = sidecar_guard();
    bump_generation();
    let sc = load_sidecar(dir);
    let cleared = clear(dir);
    drop(guard);
    let aid = read_appliance_id(dir);
    // Bleibt die Datei liegen (voller/schreibgeschützter Datenträger), sperrt die Kopplung im Speicher: der nächste
    // Poll sieht sie als widerrufen, bis ein Neustart sie neu liest.
    if !cleared && let (Some(sc), Some(aid)) = (&sc, &aid) {
        with_mem(sc, aid, |m| m.revoked = true);
    }
    if let (Some(sc), Some(aid)) = (sc, aid)
        && truthy(sc.get("applianceToken"))
    {
        let rec = json!({
            "portalUrl": sc.get("portalUrl").cloned().unwrap_or(Value::Null),
            "applianceToken": sc.get("applianceToken").cloned().unwrap_or(Value::Null),
            "applianceId": aid,
            "since": iso(ctx.clock.now_ms()),
        });
        // Ohne Vormerkung bleibt nur der Sofort-Versuch.
        let _ = write_atomic_private(&release_path(dir), &dvhub_core::http::json_text(&rec));
        let c = ctx.clone();
        tokio::spawn(async move {
            let _ = retry_pending_release(&c, &PortalClient::new()).await;
        });
    }
    if !cleared {
        push_log(ctx, "installer_portal_client_disconnect_failed", json!({}));
        return json!({ "ok": false, "error": "disconnect_not_persisted" });
    }
    push_log(ctx, "installer_portal_client_disconnected", json!({}));
    json!({ "ok": true })
}

/// Node `retryPendingRelease()`: `200` = erledigt; `401`/`404` = Eintrag im Portal schon weg (Installateur hat entfernt
/// oder neu gekoppelt) – beides beendet die Vormerkung; Netzfehler/5xx: beim nächsten Takt erneut.
pub async fn retry_pending_release(ctx: &Ctx, client: &PortalClient) -> Value {
    let dir = &ctx.paths.data_dir;
    let Some(pr) = load_pending_release(dir) else { return json!({ "pending": false }) };
    {
        let mut s = st();
        if s.release_running {
            return json!({ "pending": true });
        }
        s.release_running = true;
    }
    let out = async {
        let since = pr.get("since").and_then(Value::as_str).and_then(date_parse).unwrap_or(0);
        if ctx.clock.now_ms() - since > RELEASE_GIVE_UP_MS {
            clear_pending_release(dir);
            push_log(ctx, "installer_portal_release_given_up", json!({}));
            return json!({ "pending": false, "givenUp": true });
        }
        let url = to_js_string(pr.get("portalUrl"));
        let r = client
            .request(
                reqwest::Method::POST,
                &format!("{}/api/pair/release", url.trim_end_matches('/')),
                &[("x-appliance-token", to_js_string(pr.get("applianceToken")))],
                Some(&json!({ "applianceId": pr.get("applianceId").cloned().unwrap_or(Value::Null) })),
            )
            .await;
        match r {
            Ok(r) if matches!(r.status, 200 | 401 | 404) => {
                clear_pending_release(dir);
                push_log(ctx, "installer_portal_release_done", json!({ "status": r.status }));
                json!({ "pending": false, "released": r.status == 200 })
            }
            Ok(r) => json!({ "pending": true, "status": r.status }),
            Err(_) => json!({ "pending": true }),
        }
    }
    .await;
    st().release_running = false;
    out
}

/// Node `errorAckId()`: die höchste vom Portal quittierte Fehler-id (für die Log-Aufbewahrung), sonst `None`. Immer nur
/// der GESPEICHERTE Wert – der höhere Stand im Speicher löst nie ein Löschen aus; steht nach einer neuen Datenbank ein
/// Rücksetzen aus oder ist er noch nicht gespeichert, gilt auch der gespeicherte Wert nicht.
pub fn error_ack_id(ctx: &Ctx, portal_enabled: bool) -> Option<String> {
    if !portal_enabled {
        return None;
    }
    let sc = load_sidecar(&ctx.paths.data_dir)?;
    if !truthy(sc.get("approved")) || truthy(sc.get("revoked")) {
        return None;
    }
    let aid = read_appliance_id(&ctx.paths.data_dir)?;
    if with_mem(&sc, &aid, |m| m.revoked || m.reset_pending || m.override_) {
        return None;
    }
    let a = file_ack(&sc);
    (a != 0).then(|| a.to_string())
}

// ── Fehler ans Portal (Node `takeErrors`/`applyErrorsAck`) ───────────────────────────────────────────────────────

/// Node `ERRORS_PER_POLL`.
const ERRORS_PER_POLL: usize = 300;

/// Node `AUDIT_ERROR_SQL` (`dvhub-store` darf hier nicht eingebunden werden: Fach-Crates hängen nicht voneinander ab).
const AUDIT_ERROR_SQL: &str = r"(
  event_type LIKE '%\_error' OR event_type LIKE '%\_failed'
  OR (event_type LIKE '[MQTT]%' AND severity IN ('warn', 'error', 'critical'))
  OR (event_type IN ('sungrow_watchdog_release', 'sungrow_ems_reentry', 'sungrow_ems_reentry_rate')
      AND COALESCE(payload->>'portal' = '1', false))
)";

/// Was ein Poll an Fehlern mitschickt (Node `{ errors, reset }`).
#[derive(Default)]
pub struct ErrBatch {
    pub errors: Vec<Value>,
    pub reset: bool,
}

impl ErrBatch {
    fn sent_max(&self) -> Option<i64> {
        self.errors.last().and_then(|e| e.get("id")).and_then(Value::as_i64)
    }
}

/// Node `maxAuditId()`: `None` = gerade nicht feststellbar.
async fn max_audit_id(db: &dyn dvhub_sql::Sql) -> Option<i64> {
    let r = db.query("SELECT coalesce(max(id), 0) AS m FROM audit_log", &[]).await.ok()?;
    let n = dvhub_sql::num(r.scalar("m"))?;
    (n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&n)).then_some(n as i64)
}

/// Node `readErrorsAfter(from)`: aufsteigend, höchstens 300. Tunnel-Meldungen tragen nur den Code (sie enthalten
/// Ausgaben von ssh und dem Dateisystem).
async fn read_errors_after(db: &dyn dvhub_sql::Sql, from: i64) -> Result<Vec<Value>, String> {
    let sql = format!(
        "SELECT id, ts_utc, event_type, severity, payload FROM audit_log\n        WHERE {AUDIT_ERROR_SQL} AND id > $1 ORDER BY id LIMIT {ERRORS_PER_POLL}"
    );
    let res = db.query(&sql, &[json!(from)]).await.map_err(|e| e.to_string())?;
    Ok(res
        .rows
        .iter()
        .map(|row| {
            let ty =
                utf16_prefix(&row.get("event_type").filter(|v| truthy(Some(v))).map(|v| to_js_string(Some(v))).unwrap_or_default(), 200);
            let payload = row.get("payload").cloned().unwrap_or(Value::Null);
            let payload = if ty.starts_with("support_tunnel_") {
                json!({ "error": crate::support_tunnel_codes::tunnel_log_code(&payload) })
            } else {
                payload
            };
            let msg = if payload.is_null() { String::new() } else { utf16_prefix(&dvhub_core::http::json_text(&payload), 1000) };
            let ts = dvhub_sql::ts_ms(row.get("ts_utc")).map_or_else(String::new, iso);
            json!({
                "id": dvhub_sql::num(row.get("id")).unwrap_or(0.0) as i64,
                "ts": ts,
                "type": ty,
                "sev": row.get("severity").filter(|v| truthy(Some(v))).map_or_else(|| "error".to_string(), |v| to_js_string(Some(v))),
                "msg": msg,
            })
        })
        .collect())
}

/// Node `takeErrors(sc, m)`. Ohne Datenbank oder bei Fehlern: nichts schicken.
pub async fn take_errors(db: Option<&dyn dvhub_sql::Sql>, sc: &Map<String, Value>, appliance_id: &str) -> ErrBatch {
    let Some(db) = db else { return ErrBatch::default() };
    let (reset_pending, from) = with_mem(sc, appliance_id, |m| (m.reset_pending, effective_ack(sc, m)));
    let run = async {
        if !reset_pending {
            let errors = read_errors_after(db, from).await?;
            if !errors.is_empty() || from == 0 {
                return Ok(ErrBatch { errors, reset: false });
            }
            // Datenbank neu (Geräte-Tausch ohne DB-Übernahme): lokale ids liegen unter dem Portal-Cursor – zurücksetzen,
            // sonst verwirft das Portal alles.
            match max_audit_id(db).await {
                Some(max) if max < from => with_mem(sc, appliance_id, |m| m.reset_pending = true),
                _ => return Ok(ErrBatch { errors, reset: false }),
            }
        }
        Ok::<_, String>(ErrBatch { errors: read_errors_after(db, 0).await?, reset: true })
    };
    run.await.unwrap_or_default()
}

/// Node `applyErrorsAck(sc, m, batch, answer)`: der Cursor rückt nur vor, wenn das Portal bestätigt, und nie über die
/// höchste gesendete id hinaus. Liegt die Bestätigung DARÜBER und kennt die Datenbank so hohe ids gar nicht, ist sie neu:
/// nichts gilt als bestätigt, der nächste Poll setzt das Portal zurück und sendet ab 0.
pub async fn apply_errors_ack(
    db: Option<&dyn dvhub_sql::Sql>,
    sc: &Map<String, Value>,
    appliance_id: &str,
    batch: &ErrBatch,
    answer: Option<&Value>,
) {
    let Some(Value::Number(n)) = answer else { return };
    let Some(answer) = n.as_f64().filter(|a| a.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(a)).map(|a| a as i64) else {
        return;
    };
    let sent_max = batch.sent_max();
    if batch.reset {
        // Zurückgesetzt ist das Portal nur, wenn sein Stand zum Gesendeten passt.
        if answer > sent_max.unwrap_or(0) {
            return;
        }
        with_mem(sc, appliance_id, |m| {
            m.reset_pending = false;
            m.override_ = true;
            m.ack = answer;
        });
        return;
    }
    let Some(sent_max) = sent_max else { return };
    if answer > sent_max {
        let Some(db) = db else { return };
        let Some(max) = max_audit_id(db).await else { return };
        if answer > max {
            with_mem(sc, appliance_id, |m| m.reset_pending = true);
            return;
        }
    }
    with_mem(sc, appliance_id, |m| m.ack = effective_ack(sc, m).max(answer.min(sent_max)));
}
