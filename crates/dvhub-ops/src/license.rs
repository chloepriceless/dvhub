//! `services/license/index.js` @84694cce: Lizenzdienst – Zustand in `license_state.json` (byte-kompatibel mit 1.0.x),
//! Aktivierung/Prüfung über Keygen (`license.dvhub.de`), Bindung (node-lock) über den Aktivierungs-Proxy
//! (`webhook.dvhub.de`), Offline-Härtung (signierter Schlüssel, Machine-File, vertraute Zeit, Kulanz), Pro-Gate.
//!
//! Der Zustand ist wie in Node ein JSON-Objekt (Schlüssel-Reihenfolge `freshNoneState()` + unbekannte Felder aus der
//! Datei dahinter), damit 1.0.13 nach einem Rückweg dieselbe Datei liest (BAUPLAN §4.6). Der Schlüssel im Klartext
//! verlässt den Dienst nie (`getState` setzt `license_key`/`machine_file` auf `null`); Protokolle tragen nur die
//! letzten 4 Zeichen.
//!
//! Ausgehende Aufrufe gehen über [`LicenseHttp`]; im Test eine Attrappe, in `serve` [`HttpLicense`] über
//! `ctx.http.internet` (nie im Prüfstand: ohne `licensing.keygenAccount` ruft der Dienst nichts auf).

use crate::jsdate::{date_parse, iso};
use crate::keygen_verify::{self, MachineFile};
use crate::kwp_tier::{clean_kwp, fits_licensed_kwp};
use crate::notifications::{Msg, NotificationService, Poster, Provider, has_provider};
use async_trait::async_trait;
use dvhub_config::js::{num, strict_eq, to_number, truthy};
use dvhub_core::Ctx;
use dvhub_core::ports::{LicenseStatus, LicenseView};
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const KEYGEN_BASE: &str = "https://license.dvhub.de";
/// Strix L-0006: fest, ein Config-Wert wird ignoriert.
pub const ACTIVATION_PROXY_URL: &str = "https://webhook.dvhub.de/v1/license/activate-machine";
pub const TIMEOUT: Duration = Duration::from_secs(10);
pub const RETRY_DELAY: Duration = Duration::from_secs(2);
const VALID_STATUSES: &[&str] = &["active", "invalid", "expired", "suspended", "none"];
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const CLOCK_ROLLBACK_TOLERANCE_MS: i64 = DAY_MS;
const OFFLINE_GRACE_MS: i64 = 14 * DAY_MS;
const UNVERIFIED_KEY_GRACE_MS: i64 = OFFLINE_GRACE_MS;
/// So lange gilt eine Lizenz weiter, die der Server ohne eindeutigen Grund nicht bestätigt.
const UNCLEAR_GRACE_MS: i64 = OFFLINE_GRACE_MS;
const CHECK_INTERVAL: Duration = Duration::from_secs(86_400);
/// Nächste Prüfung, wenn die letzte kein klares Ergebnis brachte.
const RECHECK_SOON: Duration = Duration::from_secs(3600);
const LAST_CHECK_FUTURE_TOLERANCE_MS: i64 = DAY_MS;
const BIND_BLOCK_SLOT_TAKEN: &str = "machine_slot_taken";
const BIND_BLOCK_OTHER_BOX: &str = "bound_to_other_box";
const BIND_BLOCK_ADOPTED: &str = "adopted_from_other_box";
const BIND_BLOCKS: &[&str] = &[BIND_BLOCK_SLOT_TAKEN, BIND_BLOCK_OTHER_BOX, BIND_BLOCK_ADOPTED];
const UNDER_REPORT_TOLERANCE_PCT: f64 = 18.0;
const UNDER_REPORT_GRACE_MS: i64 = 14 * DAY_MS;
const SIGNED_KEY_NO_LICENSE_ID: &str = "\0no-signed-license-id\0";
/// Kontoschlüssel (öffentlich, kein Geheimnis) für die Offline-Prüfung signierter Schlüssel (Hardening B).
pub const ACCOUNT_PUBLIC_KEY: &str = "2b8cc3310c0958f58bf9b9d3a52cb868f8f2c2260a679b5ebf4b41ed9038c5c3";
/// Node `ALLOWED_FEATURES` (403-Körper: anderes → `unknown`).
pub const ALLOWED_FEATURES: &[&str] =
    &["family-dashboard", "forecast-inspector-eos", "vpn-manager", "dv-interface", "eos", "history-multiperiod"];
const PV_PEAK_IMPLAUSIBLE_FACTOR: f64 = 1.3;

/// Node `freshNoneState()` (Reihenfolge der Schlüssel wie Node).
pub fn fresh_none_state() -> Map<String, Value> {
    let v = json!({
        "status": "none", "last_check_ok_at": null, "key_fingerprint": "", "license_key": null, "license_id": null,
        "polar_customer_id": null, "subscription_until": null, "scheme_name": null, "machine_file": null,
        "machine_id": null, "max_kwp": null, "online_max_kwp": null, "bind_block": null, "bind_error": null,
        "bind_error_at": null, "bind_lost_at": null, "appliance_id": null, "license_kind": null, "last_server_ts": null,
        "plant_exceeds_license": false, "plant_exceeds_since": null, "observed_peak_w": null, "observed_peak_at": null
    });
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

/// Node `fingerprint(key)`: letzte 4 Zeichen (UTF-16 wie `slice(-4)`).
pub fn fingerprint(key: &str) -> String {
    let u: Vec<u16> = key.encode_utf16().collect();
    String::from_utf16_lossy(&u[u.len().saturating_sub(4)..])
}

/// Node `mapCodeToStatus(code, valid)`.
pub fn map_code_to_status(code: Option<&Value>, valid: bool) -> &'static str {
    if valid {
        return "active";
    }
    match code.and_then(Value::as_str) {
        Some("NOT_FOUND") => "invalid",
        Some("SUSPENDED") | Some("BANNED") => "suspended",
        Some("EXPIRED") => "expired",
        _ => "invalid",
    }
}

/// Was eine Antwort des Lizenzservers bedeutet (abweichend von Node, 1.1.1: dort galt alles Unbekannte als ungültig).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Valid,
    /// Eindeutige Ablehnung: gesperrt oder abgelaufen.
    Refused,
    /// Der Server sagt „nein“, aber nicht eindeutig (unbekannter Schlüssel, neuer Code).
    Unclear,
    /// Keine Aussage: Antwort ohne `meta.valid`.
    Broken,
}

fn verdict(resp: &Value) -> Verdict {
    match resp.pointer("/meta/valid") {
        Some(Value::Bool(true)) => Verdict::Valid,
        Some(Value::Bool(false)) => match resp.pointer("/meta/code").and_then(Value::as_str) {
            Some("SUSPENDED" | "BANNED" | "EXPIRED") => Verdict::Refused,
            _ => Verdict::Unclear,
        },
        _ => Verdict::Broken,
    }
}

/// Node `plantExceedsLicenseVerdict({ observedPeakW, maxKwp })`.
pub fn plant_exceeds_license_verdict(observed_peak_w: f64, max_kwp: f64) -> bool {
    if !(max_kwp.is_finite() && max_kwp > 0.0) || !(observed_peak_w.is_finite() && observed_peak_w > 0.0) {
        return false;
    }
    observed_peak_w > max_kwp * 1000.0 * (1.0 + UNDER_REPORT_TOLERANCE_PCT / 100.0)
}

/// Node `pvPeakImplausible({ observedPeakW, systemKwp })`.
pub fn pv_peak_implausible(observed_peak_w: f64, system_kwp: f64) -> bool {
    observed_peak_w.is_finite()
        && observed_peak_w > 0.0
        && system_kwp.is_finite()
        && system_kwp > 0.0
        && observed_peak_w > system_kwp * 1000.0 * PV_PEAK_IMPLAUSIBLE_FACTOR
}

/// Node `finiteCap(v)`: `null`/`''` → keine Grenze, sonst `Number(v)` ≥ 0.
fn finite_cap(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(x) => Some(to_number(Some(x))).filter(|n| n.is_finite() && *n >= 0.0),
    }
}

fn combine_caps(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(a), Some(b)) => Some(a.min(b)),
    }
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// Node `normalizeKey(raw)`: alle Leerzeichen/Umbrüche weg (Schlüssel aus Mails).
pub fn normalize_key(raw: &str) -> String {
    raw.chars().filter(|c| !dvhub_config::js::is_js_space(*c)).collect()
}

/// Node `basePlantsKwp(plants)` (`services/forecast/effective-pv.js`): `baseKwp ?? kwp` je Anlage, nur > 0.
pub fn base_plants_kwp(plants: &[Value]) -> f64 {
    plants.iter().fold(0.0, |sum, p| {
        let v = p.get("baseKwp").filter(|v| !v.is_null()).or_else(|| p.get("kwp"));
        let k = to_number(v);
        sum + if k.is_finite() && k > 0.0 { k } else { 0.0 }
    })
}

/// Node `getSystemKwp()` aus der effektiven Konfig.
pub fn system_kwp(cfg: &Value) -> f64 {
    if let Some(Value::Array(plants)) = cfg.pointer("/userEnergyPricing/pvPlants")
        && !plants.is_empty()
    {
        let sum = base_plants_kwp(plants);
        if sum > 0.0 {
            return clean_kwp(sum);
        }
    }
    let total = to_number(cfg.pointer("/forecast/pv/totalKwp"));
    if total.is_finite() && total > 0.0 {
        return total;
    }
    if cfg.pointer("/optimizer/gridStorageOnly") == Some(&Value::Bool(true)) {
        let powers: Vec<f64> = ["inverterMaxPowerW", "maxDischargeW"]
            .iter()
            .map(|k| to_number(cfg.pointer(&format!("/optimizer/{k}"))).abs())
            .filter(|w| w.is_finite() && *w > 0.0)
            .collect();
        if !powers.is_empty() {
            return powers.iter().copied().fold(f64::INFINITY, f64::min) / 1000.0;
        }
    }
    0.0
}

// ---------------------------------------------------------------- Transport

/// Fehler auf dem Transportweg (Node `fetch` wirft). `retryable` = Zeitüberschreitung/Netz (TimeoutError/TypeError).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub message: String,
    pub retryable: bool,
}

/// Ausgehender JSON-POST. `(Status, Körper)` oder Transportfehler.
#[async_trait]
pub trait LicenseHttp: Send + Sync {
    /// `content_type`: Keygen `application/vnd.api+json`, Proxy `application/json`. `no_redirect`: Proxy
    /// (`redirect: 'error'`) – eine Umleitung ist ein Transportfehler.
    async fn post(&self, url: &str, content_type: &str, body: String, no_redirect: bool) -> Result<(u16, String), TransportError>;
}

/// Echter Weg über `ctx.http.internet` (Internet geprüft, 10 s).
pub struct HttpLicense(pub dvhub_core::OutboundHttp);

#[async_trait]
impl LicenseHttp for HttpLicense {
    async fn post(&self, url: &str, content_type: &str, body: String, no_redirect: bool) -> Result<(u16, String), TransportError> {
        let rb = self
            .0
            .internet(reqwest::Method::POST, url)
            .map_err(|e| TransportError { message: e.to_string(), retryable: false })?
            .timeout(TIMEOUT)
            .header("Content-Type", content_type)
            .header("Accept", content_type)
            .body(body);
        let res = rb.send().await.map_err(|e| TransportError {
            message: if e.is_timeout() { "The operation was aborted due to timeout".into() } else { "fetch failed".into() },
            retryable: true,
        })?;
        let status = res.status().as_u16();
        if no_redirect && res.status().is_redirection() {
            return Err(TransportError { message: "fetch failed".into(), retryable: true });
        }
        let text = res.text().await.map_err(|e| TransportError { message: dvhub_core::outbound::error_text(&e), retryable: true })?;
        Ok((status, text))
    }
}

/// Kein Netz (Vorgabe, Prüfstand ohne Lizenzserver).
pub struct NoLicenseHttp;

#[async_trait]
impl LicenseHttp for NoLicenseHttp {
    async fn post(&self, _url: &str, _ct: &str, _body: String, _nr: bool) -> Result<(u16, String), TransportError> {
        Err(TransportError { message: "fetch failed".into(), retryable: false })
    }
}

// ---------------------------------------------------------------- Ergebnis-Typen

/// Ergebnis von Aktivierung/Prüfung/Bindung (Node gibt flache Objekte zurück; hier als JSON wie Node).
pub type Outcome = Value;

fn err(e: &str) -> Value {
    json!({ "ok": false, "error": e })
}

#[derive(Debug, Clone)]
struct Binding {
    bound: bool,
    reason: &'static str,
    appliance_id: Option<String>,
    mf: Option<String>,
}

#[derive(Default)]
struct Caches {
    signed_expiry_ms: Option<i64>,
    signed_issued_ms: Option<i64>,
    file_max_kwp: Option<f64>,
    tier_refresh_done_for: Option<f64>,
}

struct Inner {
    st: Map<String, Value>,
    c: Caches,
    last_pro_active: Option<bool>,
    emit_hold: u32,
    /// Zählt jede Lizenzänderung (Aktivieren, Entfernen): verspätete Antworten einer älteren Prüfung
    /// werden verworfen (Node übernimmt sie ungeprüft).
    generation: u64,
    /// Generation eines Schlüssels aus der Umgebung, dessen Bindung noch offen ist: solange nicht auf die Platte, dort
    /// steht weiter die vorige gültige Lizenz ([`PendingKey`]).
    unsaved: Option<u64>,
}

/// Neuer Schlüssel über einer gültigen Lizenz, Bindung an dieses Gerät noch offen. Ohne [`PendingKey::commit`] (abgelehnt,
/// Netz weg, abgebrochen) gilt wieder die vorige Lizenz.
struct PendingKey {
    svc: Arc<LicenseService>,
    before: Option<Map<String, Value>>,
    generation: u64,
}

impl PendingKey {
    fn commit(mut self) {
        self.before = None;
        let mut i = self.svc.lock();
        if i.unsaved == Some(self.generation) {
            i.unsaved = None;
            self.svc.persist(&mut i);
        }
    }
}

impl Drop for PendingKey {
    fn drop(&mut self) {
        let Some(st) = self.before.take() else { return };
        let fire = {
            let mut i = self.svc.lock();
            if i.unsaved != Some(self.generation) {
                return;
            }
            i.unsaved = None;
            // Inzwischen in der Oberfläche geändert oder entfernt: das gilt.
            if i.generation != self.generation {
                return;
            }
            let prev = self.svc.is_pro_active_of(&i);
            i.st = st;
            // Prüfungen, die den verworfenen Schlüssel schon gelesen haben, kommen mit alter Generation zurück: verwerfen.
            i.generation += 1;
            self.svc.refresh_signed_expiry(&mut i);
            self.svc.publish_binding(&i);
            self.svc.emit_decide(&mut i, prev)
        };
        self.svc.fire(fire);
        self.svc.log("license_previous_kept", json!({}));
    }
}

/// Gibt `emit_hold` frei, auch wenn die Anfrage abgebrochen wird.
struct HoldGuard {
    svc: Arc<LicenseService>,
    prev: bool,
}

impl Drop for HoldGuard {
    fn drop(&mut self) {
        self.svc.release_hold(self.prev);
    }
}

type ProListener = Arc<dyn Fn(bool) + Send + Sync>;

/// Node `ctx.notifyDirect(msg)` → Anzahl gesendet (Benachrichtigungsdienst, eigene Drossel/Ruhezeit).
#[async_trait]
pub trait DirectNotify: Send + Sync {
    async fn send_direct(&self, event: &str, level: &str, title: &str, body: &str) -> usize;
}

#[async_trait]
impl DirectNotify for NotificationService {
    async fn send_direct(&self, event: &str, level: &str, title: &str, body: &str) -> usize {
        NotificationService::send_direct(self, event, level, title, body).await
    }
}

/// Der Lizenzdienst (Node `createLicenseService(ctx)`).
pub struct LicenseService {
    ctx: Ctx,
    base_dir: PathBuf,
    account_public_key: Option<String>,
    activation_proxy_url: String,
    keygen_base: String,
    retry_delay: Duration,
    http: Arc<dyn LicenseHttp>,
    poster: Arc<dyn Poster>,
    notify_direct: Mutex<Option<Arc<dyn DirectNotify>>>,
    inner: Mutex<Inner>,
    revalidate_in_flight: AtomicBool,
    /// Letzte Prüfung ohne klares Ergebnis: früher wiederholen.
    recheck_soon: AtomicBool,
    listeners: Mutex<Vec<ProListener>>,
    poller: Mutex<Option<tokio::task::JoinHandle<()>>>,
    under_report: Mutex<Option<tokio::task::JoinHandle<()>>>,
    env_key: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Scheibe `licenseBinding` (`/api/status`, Node `getBindingNotice()` je Abfrage); hier nach jeder Änderung.
    binding_writer: Mutex<Option<dvhub_core::state::SliceWriter>>,
}

/// Einstellungen (Node: `ctx.accountPublicKey`, `ctx.activationProxyUrl`, Test-Nähte).
#[derive(Clone)]
pub struct LicenseOptions {
    /// `None` schaltet die Offline-Prüfung ab (nur Tests).
    pub account_public_key: Option<String>,
    pub activation_proxy_url: String,
    pub keygen_base: String,
    pub retry_delay: Duration,
    /// Datenordner (`DV_DATA_DIR` bzw. `ctx.paths.data_dir`).
    pub base_dir: PathBuf,
}

impl LicenseOptions {
    pub fn for_ctx(ctx: &Ctx) -> Self {
        let base_dir = std::env::var_os("DV_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| ctx.paths.data_dir.clone());
        Self {
            account_public_key: Some(ACCOUNT_PUBLIC_KEY.into()),
            activation_proxy_url: ACTIVATION_PROXY_URL.into(),
            keygen_base: KEYGEN_BASE.into(),
            retry_delay: RETRY_DELAY,
            base_dir,
        }
    }
}

fn s<'a>(st: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    st.get(k).and_then(Value::as_str)
}

fn st_str(st: &Map<String, Value>, k: &str) -> Value {
    st.get(k).cloned().unwrap_or(Value::Null)
}

impl LicenseService {
    pub fn new(ctx: Ctx, http: Arc<dyn LicenseHttp>, poster: Arc<dyn Poster>, opts: LicenseOptions) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            base_dir: opts.base_dir,
            account_public_key: opts.account_public_key,
            activation_proxy_url: opts.activation_proxy_url,
            keygen_base: opts.keygen_base,
            retry_delay: opts.retry_delay,
            http,
            poster,
            notify_direct: Mutex::new(None),
            inner: Mutex::new(Inner {
                st: fresh_none_state(),
                c: Caches::default(),
                last_pro_active: None,
                emit_hold: 0,
                generation: 0,
                unsaved: None,
            }),
            revalidate_in_flight: AtomicBool::new(false),
            recheck_soon: AtomicBool::new(false),
            listeners: Mutex::new(Vec::new()),
            poller: Mutex::new(None),
            under_report: Mutex::new(None),
            env_key: Mutex::new(None),
            binding_writer: Mutex::new(None),
        })
    }

    /// Node `ctx.notifyDirect` (Benachrichtigungsdienst); fehlt er, gehen Meldungen direkt an die Kanäle.
    pub fn set_notify_direct(&self, n: Arc<dyn DirectNotify>) {
        *self.notify_direct.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(n);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        dvhub_core::disk::lock(&self.inner)
    }

    fn path(&self) -> PathBuf {
        self.base_dir.join("license_state.json")
    }

    fn now(&self) -> i64 {
        self.ctx.clock.now_ms()
    }

    fn log(&self, event: &str, details: Value) {
        crate::web::push_log(&self.ctx, event, details);
    }

    fn cfg(&self) -> Value {
        self.ctx.config.effective().to_value()
    }

    fn appliance_id(&self) -> Option<String> {
        keygen_verify::read_appliance_id(&self.base_dir)
    }

    fn verify_mf(&self, mf: &str) -> MachineFile {
        keygen_verify::verify_machine_file(mf, self.account_public_key.as_deref().unwrap_or(""), "machine")
    }

    // ------------------------------------------------ Zeit

    fn record_server_time(st: &mut Map<String, Value>, meta_ts: Option<&Value>) {
        let Some(ms) = meta_ts.and_then(Value::as_str).and_then(date_parse) else { return };
        let prev = s(st, "last_server_ts").and_then(date_parse);
        if prev.is_none_or(|p| ms > p) {
            st.insert("last_server_ts".into(), Value::String(iso(ms)));
        }
    }

    fn trusted_now_ms(&self, i: &Inner) -> i64 {
        let mut floor = self.now();
        if let Some(hw) = s(&i.st, "last_server_ts").and_then(date_parse) {
            floor = floor.max(hw);
        }
        if let Some(issued) = i.c.signed_issued_ms {
            floor = floor.max(issued);
        }
        floor
    }

    /// Node `trustedNowMs()`.
    pub fn trusted_now(&self) -> i64 {
        let i = self.lock();
        self.trusted_now_ms(&i)
    }

    fn check_clock_rollback(&self, i: &Inner) {
        if let Some(hw) = s(&i.st, "last_server_ts").and_then(date_parse)
            && self.now() < hw - CLOCK_ROLLBACK_TOLERANCE_MS
        {
            self.log(
                "license_clock_rollback_detected",
                json!({ "local_now": iso(self.now()), "high_water": st_str(&i.st, "last_server_ts") }),
            );
        }
    }

    // ------------------------------------------------ Kulanz / Status

    fn authoritative_license_id(i: &Inner) -> Value {
        match i.st.get("license_key") {
            Some(Value::String(k)) if k.starts_with("key/") => keygen_verify::decode_payload(k)
                .and_then(|p| p.pointer("/license/id").filter(|v| !v.is_null()).cloned())
                .unwrap_or_else(|| Value::String(SIGNED_KEY_NO_LICENSE_ID.into())),
            _ => {
                let id = i.st.get("license_id").cloned().unwrap_or(Value::Null);
                if truthy(Some(&id)) { id } else { Value::Null }
            }
        }
    }

    fn refresh_signed_expiry(&self, i: &mut Inner) {
        i.c.signed_expiry_ms = None;
        i.c.signed_issued_ms = None;
        i.c.file_max_kwp = None;
        i.st.insert("max_kwp".into(), Value::Null);
        i.st.insert("license_kind".into(), Value::Null);
        self.adopt_machine_file_claims(i);
        let cap = combine_caps(i.c.file_max_kwp, finite_cap(i.st.get("online_max_kwp")));
        i.st.insert("max_kwp".into(), opt_num(cap));
        self.release_plant_lock_if_covered(i);
    }

    /// Deckt die gültige Lizenz die gemessene Leistung, fällt die Sperre sofort weg und nicht erst bei der nächsten Tagesprüfung.
    /// Der Fristbeginn bleibt bis dorthin stehen: Reicht die Größe am Ende doch nicht, beginnt keine neue Frist.
    fn release_plant_lock_if_covered(&self, i: &mut Inner) {
        let peak = to_number(i.st.get("observed_peak_w"));
        let covered = peak > 0.0 && !plant_exceeds_license_verdict(peak, Self::max_kwp(i).unwrap_or(f64::NAN));
        if s(&i.st, "status") == Some("active") && truthy(i.st.get("plant_exceeds_license")) && covered {
            i.st.insert("plant_exceeds_license".into(), Value::Bool(false));
            self.log("license_plant_exceeds_cleared", json!({ "observed_peak_w": st_str(&i.st, "observed_peak_w") }));
        }
    }

    fn adopt_machine_file_claims(&self, i: &mut Inner) {
        let Some(mf) = s(&i.st, "machine_file").filter(|m| !m.is_empty()).map(str::to_string) else { return };
        if self.account_public_key.is_none() {
            return;
        }
        let v = self.verify_mf(&mf);
        if !v.valid {
            return;
        }
        let auth = Self::authoritative_license_id(i);
        if truthy(Some(&auth)) && !strict_eq(Some(&v.license_id), Some(&auth)) {
            self.log("license_machine_file_license_mismatch", json!({ "bound": v.license_id, "expected": auth }));
            return;
        }
        i.c.file_max_kwp = v.max_kwp;
        i.st.insert("license_kind".into(), v.kind.clone().map_or(Value::Null, Value::String));
        let issued = v
            .dataset
            .pointer("/meta/issued")
            .filter(|x| !x.is_null())
            .or_else(|| v.dataset.pointer("/data/attributes/created"))
            .and_then(Value::as_str)
            .and_then(date_parse);
        if let Some(ms) = issued {
            i.c.signed_issued_ms = Some(ms);
        }
        if v.expiry.is_null() {
            return;
        }
        if let Some(ms) = v.expiry.as_str().and_then(date_parse) {
            i.c.signed_expiry_ms = Some(ms);
            return;
        }
        self.log("license_machine_file_bad_expiry", json!({}));
        i.c.signed_expiry_ms = Some(0);
    }

    fn effective_status_of(&self, i: &Inner) -> String {
        let status = s(&i.st, "status").unwrap_or("none");
        if status != "active" {
            return status.to_string();
        }
        if self.unverified_key_stale(i) {
            return "unverified_offline".into();
        }
        let Some(exp) = i.c.signed_expiry_ms else { return "active".into() };
        let now = self.trusted_now_ms(i);
        if now <= exp {
            "active".into()
        } else if now <= exp + OFFLINE_GRACE_MS {
            "grace".into()
        } else {
            "expired_offline".into()
        }
    }

    /// Node `effectiveStatus()`.
    pub fn effective_status(&self) -> String {
        let i = self.lock();
        self.effective_status_of(&i)
    }

    /// Ende der Kulanz nach einer unklaren Ablehnung. Unlesbarer Eintrag: sofort vorbei.
    fn unclear_until_ms(i: &Inner) -> Option<i64> {
        let p = i.st.get("check_problem").filter(|p| !p.is_null())?;
        Some(p.get("since").and_then(Value::as_str).and_then(date_parse).map_or(0, |t| t + UNCLEAR_GRACE_MS))
    }

    /// Lizenz zu lange nicht bestätigt: Der Server lehnt sie seit 14 Tagen ohne klaren Grund ab, oder ein unsignierter
    /// Schlüssel war 14 Tage nicht prüfbar.
    fn unverified_key_stale(&self, i: &Inner) -> bool {
        if let Some(until) = Self::unclear_until_ms(i)
            && self.trusted_now_ms(i) >= until
        {
            return true;
        }
        let key = i.st.get("license_key");
        if self.account_public_key.is_none() || !truthy(key) || key.and_then(Value::as_str).is_some_and(|k| k.starts_with("key/")) {
            return false;
        }
        let Some(last) = s(&i.st, "last_check_ok_at").and_then(date_parse) else { return true };
        let now = self.trusted_now_ms(i);
        if last > now + LAST_CHECK_FUTURE_TOLERANCE_MS {
            return true;
        }
        now - last > UNVERIFIED_KEY_GRACE_MS
    }

    fn binding_blocked(i: &Inner) -> bool {
        s(&i.st, "bind_block").is_some_and(|b| BIND_BLOCKS.contains(&b))
    }

    fn machine_binding(&self, i: &Inner) -> Binding {
        let none = |reason| Binding { bound: false, reason, appliance_id: None, mf: None };
        let mf = match i.st.get("machine_file") {
            Some(v) if truthy(Some(v)) => v.as_str().unwrap_or("").to_string(),
            _ => return none("no_machine_file"),
        };
        if self.account_public_key.is_none() {
            return none("no_account_public_key");
        }
        let v = self.verify_mf(&mf);
        if !v.valid {
            return none("invalid");
        }
        let auth = Self::authoritative_license_id(i);
        if truthy(Some(&auth)) && !strict_eq(Some(&v.license_id), Some(&auth)) {
            return none("license_mismatch");
        }
        let Some(aid) = self.appliance_id() else {
            return Binding { bound: false, reason: "no_appliance_id", appliance_id: None, mf: None };
        };
        if js_lower_or_empty(&v.fingerprint) != aid {
            return Binding { bound: false, reason: "fingerprint_mismatch", appliance_id: Some(aid), mf: None };
        }
        Binding { bound: true, reason: "", appliance_id: Some(aid), mf: Some(mf) }
    }

    fn drop_machine_file(i: &mut Inner) {
        i.st.insert("machine_file".into(), Value::Null);
        i.st.insert("machine_id".into(), Value::Null);
    }

    fn set_bind_error(&self, i: &mut Inner, code: &str) {
        let c = if code.is_empty() { "unknown" } else { code };
        i.st.insert("bind_error".into(), Value::String(c.into()));
        i.st.insert("bind_error_at".into(), Value::String(iso(self.now())));
    }

    fn clear_bind_problems(i: &mut Inner) {
        for k in ["bind_block", "bind_error", "bind_error_at", "bind_lost_at"] {
            i.st.insert(k.into(), Value::Null);
        }
    }

    fn foreign_origin(&self, i: &Inner) -> bool {
        let origin = s(&i.st, "appliance_id").map(|o| dvhub_config::js::trim(o).to_lowercase()).unwrap_or_default();
        if origin.is_empty() {
            return false;
        }
        self.appliance_id().is_some_and(|own| origin != own)
    }

    fn stamp_origin(&self, i: &mut Inner) {
        let Some(own) = self.appliance_id() else { return };
        if self.foreign_origin(i) && !Self::binding_blocked(i) && !self.machine_binding(i).bound {
            return;
        }
        i.st.insert("appliance_id".into(), Value::String(own));
    }

    fn claim_origin(&self, i: &mut Inner) {
        if let Some(own) = self.appliance_id() {
            i.st.insert("appliance_id".into(), Value::String(own));
        }
    }

    fn file_text(i: &Inner) -> Vec<u8> {
        format!("{}\n", dvhub_config::js::stringify(Some(&Value::Object(i.st.clone())))).into_bytes()
    }

    /// Node `persistState()`: atomar (`.tmp` + `rename`), Modus 0600, `JSON.stringify(state) + "\n"`.
    fn persist(&self, i: &mut Inner) {
        if let Err(e) = self.persist_checked(i) {
            tracing::error!("[license] persist error: {e}");
            // Der neue Stand gilt schon: weiter versuchen, sonst fehlte der Schlüssel nach dem nächsten Start.
            dvhub_core::durable::later(&self.path(), Some(Self::file_text(i)), true, dvhub_core::durable::Flush::Full, |_| ());
        }
    }

    /// Wie [`Self::persist`], meldet den Schreibfehler aber weiter. Dann gilt auf der Platte der alte Stand: Der Aufrufer nimmt zurück.
    fn persist_checked(&self, i: &mut Inner) -> Result<(), std::io::Error> {
        self.stamp_origin(i);
        if i.unsaved == Some(i.generation) {
            self.publish_binding(i);
            return Ok(());
        }
        let path = self.path();
        // Der Regeltakt fragt die Lizenz unter derselben Sperre: höchstens kurz warten. Mit fsync, sonst wäre der Schlüssel weg.
        let r = dvhub_core::durable::replace(&path, Self::file_text(i), true, dvhub_core::durable::Flush::Full);
        self.publish_binding(i);
        r
    }

    fn adopt_from_other_box(&self, i: &mut Inner, reason: &str) -> Option<bool> {
        let prev = self.is_pro_active_of(i);
        let origin = s(&i.st, "appliance_id").map(fingerprint).filter(|f| !f.is_empty());
        self.log("license_state_from_other_box", json!({ "reason": reason, "origin": origin }));
        Self::drop_machine_file(i);
        i.st.insert("bind_block".into(), BIND_BLOCK_ADOPTED.into());
        self.set_bind_error(i, BIND_BLOCK_ADOPTED);
        self.persist(i);
        self.refresh_signed_expiry(i);
        self.emit_decide(i, prev)
    }

    fn grace_until_iso(i: &Inner) -> Value {
        i.c.signed_expiry_ms.map_or(Value::Null, |e| Value::String(iso(e + OFFLINE_GRACE_MS)))
    }

    // ------------------------------------------------ Laden

    /// Node `loadStateFromDisk()`: fehlt/kaputt → frischer `none`-Zustand; nie ein Fehler.
    pub fn load_state_from_disk(&self) {
        let mut i = self.lock();
        if let Err(e) = self.load_inner(&mut i) {
            self.log("license_state_load_error", json!({ "error": e }));
            i.st = fresh_none_state();
        }
        i.last_pro_active = Some(self.is_pro_active_of(&i));
        self.publish_binding(&i);
    }

    fn load_inner(&self, i: &mut Inner) -> Result<(), String> {
        let raw = dvhub_core::durable::read(&self.path()).map_err(|e| node_fs_error(&e, &self.path()))?;
        let parsed = dvhub_config::load::parse_json_text(&String::from_utf8_lossy(&raw)).map_err(|e| e.to_string())?;
        let Value::Object(parsed) = parsed else { return Err("invalid_schema".into()) };
        if !parsed.get("status").and_then(Value::as_str).is_some_and(|x| VALID_STATUSES.contains(&x)) {
            return Err("invalid_schema".into());
        }
        let mut st = fresh_none_state();
        for (k, v) in parsed {
            st.insert(k, v);
        }
        i.st = st;
        i.c = Caches { tier_refresh_done_for: i.c.tier_refresh_done_for, ..Caches::default() };
        let pk = self.account_public_key.clone();
        if s(&i.st, "status") == Some("active") {
            let key = i.st.get("license_key").cloned().unwrap_or(Value::Null);
            if !truthy(Some(&key)) {
                self.log("license_state_active_without_key_rejected", json!({}));
                i.st = fresh_none_state();
            } else if let (Some(pk), Some(k)) = (pk.as_deref(), key.as_str())
                && k.starts_with("key/")
            {
                let v = keygen_verify::verify_signed_key(k, pk);
                if !v.valid {
                    // `reason: undefined` (Signatur passt nicht) fällt in Node aus dem JSON.
                    self.log("license_state_signature_invalid", v.reason.map_or_else(|| json!({}), |r| json!({ "reason": r })));
                    i.st = fresh_none_state();
                }
            }
        }
        if s(&i.st, "status") == Some("active") && truthy(i.st.get("machine_file")) {
            let strict = self.cfg().pointer("/licensing/nodeLock") == Some(&Value::Bool(true));
            let m = self.verify_mf(s(&i.st, "machine_file").unwrap_or(""));
            let aid = self.appliance_id();
            let fp_mismatch = m.valid && aid.as_ref().is_some_and(|a| js_lower_or_empty(&m.fingerprint) != *a);
            if !m.valid {
                self.log("license_machine_file_invalid", json!({ "reason": m.reason }));
                if strict {
                    i.st = fresh_none_state();
                } else {
                    Self::drop_machine_file(i);
                }
            } else if aid.is_none() {
                self.log("license_node_lock_no_appliance_id", json!({}));
                if strict {
                    i.st = fresh_none_state();
                }
            } else if fp_mismatch {
                self.log(
                    "license_node_lock_fingerprint_mismatch",
                    json!({ "bound_fp": fingerprint(&js_string_or_empty(&m.fingerprint)), "local_fp": fingerprint(aid.as_deref().unwrap_or("")) }),
                );
                if strict {
                    i.st = fresh_none_state();
                } else {
                    Self::drop_machine_file(i);
                    i.st.insert("bind_block".into(), BIND_BLOCK_ADOPTED.into());
                }
            } else {
                let auth = Self::authoritative_license_id(i);
                if truthy(Some(&auth)) && !strict_eq(Some(&m.license_id), Some(&auth)) {
                    self.log("license_machine_file_license_mismatch", json!({ "bound": m.license_id, "expected": auth }));
                    Self::drop_machine_file(i);
                }
            }
        }
        let bb = i.st.get("bind_block").cloned().unwrap_or(Value::Null);
        if !bb.is_null() && !bb.as_str().is_some_and(|b| BIND_BLOCKS.contains(&b)) {
            i.st.insert("bind_block".into(), Value::Null);
        }
        if s(&i.st, "status") == Some("active") && !truthy(i.st.get("machine_file")) && !Self::binding_blocked(i) && self.foreign_origin(i)
        {
            self.log(
                "license_state_from_other_box",
                json!({ "reason": "origin", "origin": fingerprint(s(&i.st, "appliance_id").unwrap_or("")) }),
            );
            Self::drop_machine_file(i);
            i.st.insert("bind_block".into(), BIND_BLOCK_ADOPTED.into());
        }
        if s(&i.st, "status") == Some("active")
            && pk.is_some()
            && s(&i.st, "license_key").is_some_and(|k| k.starts_with("key/"))
            && let Some(Value::Array(locked)) = self.cfg().pointer("/licensing/nodeLockedPolicyIds").cloned()
            && !locked.is_empty()
        {
            let policy = keygen_verify::decode_payload(s(&i.st, "license_key").unwrap_or(""))
                .and_then(|p| p.pointer("/policy/id").cloned())
                .filter(|p| truthy(Some(p)));
            if let Some(policy) = policy
                && locked.iter().any(|x| strict_eq(Some(x), Some(&policy)))
            {
                let mv = match i.st.get("machine_file") {
                    Some(v) if truthy(Some(v)) => self.verify_mf(v.as_str().unwrap_or("")),
                    _ => MachineFile::default(),
                };
                let aid = self.appliance_id();
                let auth = Self::authoritative_license_id(i);
                if !mv.valid
                    || aid.as_ref().is_none_or(|a| js_lower_or_empty(&mv.fingerprint) != *a)
                    || (truthy(Some(&auth)) && !strict_eq(Some(&mv.license_id), Some(&auth)))
                {
                    let reason = mv.reason.unwrap_or("no_machine_file_or_mismatch");
                    self.log("license_nodelock_policy_unsatisfied", json!({ "policy": policy, "reason": reason }));
                    i.st = fresh_none_state();
                }
            }
        }
        self.check_clock_rollback(i);
        self.refresh_signed_expiry(i);
        Ok(())
    }

    // ------------------------------------------------ Keygen

    async fn fetch_keygen(&self, url: &str, body: &Value) -> Result<(u16, String), TransportError> {
        let text = body.to_string();
        match self.http.post(url, "application/vnd.api+json", text.clone(), false).await {
            Err(e) if e.retryable => {
                tokio::time::sleep(self.retry_delay).await;
                self.http.post(url, "application/vnd.api+json", text, false).await
            }
            r => r,
        }
    }

    fn keygen_account(&self) -> Option<String> {
        let cfg = self.cfg();
        let a = cfg.pointer("/licensing/keygenAccount");
        if truthy(a) {
            return Some(dvhub_config::js::to_js_string(a));
        }
        std::env::var("KEYGEN_ACCOUNT").ok().filter(|s| !s.is_empty())
    }

    fn validate_url(&self, account: &str) -> String {
        format!("{}/v1/accounts/{}/licenses/actions/validate-key", self.keygen_base, crate::monitoring::encode_uri_component(account))
    }

    /// Node `applyValidateResponse(json, keyForState, { claim })` → `(Ergebnis, Widerruf-Status, Pro vorher)`.
    fn apply_validate_response(&self, i: &mut Inner, resp: &Value, key: &str, claim: bool) -> (Value, Option<String>, Option<bool>) {
        let code = resp.pointer("/meta/code").cloned().unwrap_or(Value::Null);
        let has_code = resp.pointer("/meta/code").is_some();
        let valid = resp.pointer("/meta/valid") == Some(&Value::Bool(true));
        let attrs = resp.pointer("/data/attributes").filter(|a| truthy(Some(a))).cloned().unwrap_or_else(|| json!({}));
        let new_status = map_code_to_status(Some(&code), valid);
        let prev_status = s(&i.st, "status").unwrap_or("none").to_string();
        let prev_license_id = i.st.get("license_id").cloned().unwrap_or(Value::Null);
        let prev_pro = self.is_pro_active_of(i);
        i.st.remove("check_problem");
        let or_null = |v: Option<&Value>| v.filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null);
        i.st.insert("status".into(), new_status.into());
        i.st.insert("key_fingerprint".into(), Value::String(fingerprint(key)));
        i.st.insert("license_key".into(), Value::String(key.into()));
        i.st.insert("license_id".into(), or_null(resp.pointer("/data/id")));
        i.st.insert("polar_customer_id".into(), or_null(attrs.pointer("/metadata/polarOrderId")));
        i.st.insert("subscription_until".into(), or_null(attrs.get("expiry")));
        i.st.insert("scheme_name".into(), or_null(attrs.get("scheme")));
        let mk = attrs.pointer("/metadata/maxKwp").filter(|v| !v.is_null()).or_else(|| attrs.pointer("/metadata/max_kwp"));
        i.st.insert("online_max_kwp".into(), opt_num(finite_cap(mk)));
        if new_status == "active" {
            i.st.insert("last_check_ok_at".into(), Value::String(iso(self.now())));
        }
        Self::record_server_time(&mut i.st, resp.pointer("/meta/ts"));
        if !strict_eq(i.st.get("license_id"), Some(&prev_license_id)) {
            Self::drop_machine_file(i);
            Self::clear_bind_problems(i);
        }
        if claim && new_status == "active" {
            if truthy(i.st.get("machine_file")) && self.machine_binding(i).reason == "fingerprint_mismatch" {
                Self::drop_machine_file(i);
            }
            self.claim_origin(i);
            if s(&i.st, "bind_block") == Some(BIND_BLOCK_ADOPTED) {
                for k in ["bind_block", "bind_error", "bind_error_at"] {
                    i.st.insert(k.into(), Value::Null);
                }
            }
        }
        self.persist(i);
        self.refresh_signed_expiry(i);
        if new_status == "active" {
            self.log(
                "license_activate_ok",
                undef_code(json!({ "status": new_status, "code": code, "license_id": st_str(&i.st, "license_id"), "key_fingerprint": st_str(&i.st, "key_fingerprint") }), has_code),
            );
        } else {
            self.log(
                "license_activate_invalid",
                undef_code(json!({ "status": new_status, "code": code, "key_fingerprint": st_str(&i.st, "key_fingerprint") }), has_code),
            );
        }
        let revoked = if prev_status == "active" && new_status != "active" {
            self.log("license_revalidate_revoked", undef_code(json!({ "from": prev_status, "to": new_status, "code": code }), has_code));
            Some(new_status.to_string())
        } else {
            None
        };
        let fire = self.emit_decide(i, prev_pro);
        let mut out = json!({ "ok": valid, "status": new_status });
        // Node `{ ok, status, code }`: `code: undefined` fällt bei JSON weg.
        if has_code {
            out["code"] = code;
        }
        (out, revoked, fire)
    }

    fn after_apply(self: &Arc<Self>, revoked: Option<String>, fire: Option<bool>) {
        if let Some(to) = revoked {
            let me = Arc::clone(self);
            tokio::spawn(async move { me.notify_operator_of_revoke(&to).await });
        }
        self.fire(fire);
    }

    /// Hält die Rückrufe an und gibt sie auch frei, wenn das Future verworfen wird (Node `try/finally`). Gibt zugleich die Generation zum Start zurück.
    fn hold(self: &Arc<Self>, bump: bool) -> (HoldGuard, u64) {
        let mut i = self.lock();
        i.emit_hold += 1;
        if bump {
            i.generation += 1;
        }
        let prev = i.last_pro_active.unwrap_or_else(|| self.is_pro_active_of(&i));
        let g = i.generation;
        (HoldGuard { svc: Arc::clone(self), prev }, g)
    }

    /// Node `activateLicense(rawKey)`; anders als dort verdrängt ein abgelehnter Schlüssel (Tippfehler) keine gültige
    /// Lizenz. Gilt für Oberfläche, Portal und Umgebung.
    pub async fn activate_license(self: &Arc<Self>, raw_key: &str) -> Outcome {
        let (_guard, g) = self.hold(true);
        self.activate_license_inner(raw_key, g).await
    }

    /// Zustand jetzt auf die Platte (Schreibfehler werden gemeldet, anders als bei `persist`).
    pub(crate) fn save(&self) -> Result<(), std::io::Error> {
        self.persist_checked(&mut self.lock())
    }

    /// Ist genau dieser Schlüssel eingetragen?
    pub(crate) fn has_key(&self, key: &str) -> bool {
        s(&self.lock().st, "license_key") == Some(key)
    }

    pub(crate) fn data_dir(&self) -> &std::path::Path {
        &self.base_dir
    }

    pub(crate) fn log_event(&self, event: &str, details: Value) {
        self.log(event, details);
    }

    pub(crate) fn release_hold(&self, prev: bool) {
        let fire = {
            let mut i = self.lock();
            i.emit_hold = i.emit_hold.saturating_sub(1);
            self.emit_decide(&mut i, prev)
        };
        self.fire(fire);
    }

    async fn activate_license_inner(self: &Arc<Self>, raw_key: &str, g: u64) -> Outcome {
        let key = normalize_key(raw_key);
        if key.is_empty() {
            return err("empty_key");
        }
        let Some(account) = self.keygen_account() else {
            self.log("license_keygen_account_missing", json!({ "phase": "activate" }));
            return err("keygen_account_not_configured");
        };
        let url = self.validate_url(&account);
        let (status, body) = match self.fetch_keygen(&url, &json!({ "meta": { "key": key } })).await {
            Ok(r) => r,
            Err(e) => {
                self.log("license_activate_network_error", json!({ "error": e.message, "key_fingerprint": fingerprint(&key) }));
                return err("server_error");
            }
        };
        if !(200..300).contains(&status) {
            self.log("license_activate_http_error", json!({ "status": status, "key_fingerprint": fingerprint(&key) }));
            return err("server_error");
        }
        let parsed = match parse_response_json(&body) {
            Ok(v) => v,
            Err(e) => {
                self.log("license_activate_http_error", json!({ "status": status, "error": e }));
                return err("server_error");
            }
        };
        let verdict = verdict(&parsed);
        if verdict == Verdict::Broken {
            self.log(
                "license_activate_http_error",
                json!({ "status": status, "error": "no_verdict", "key_fingerprint": fingerprint(&key) }),
            );
            return err("server_error");
        }
        // Vorige gültige Lizenz, bis der neue Schlüssel an dieses Gerät gebunden ist.
        let mut pending = None;
        let (mut result, revoked, fire) = {
            let mut i = self.lock();
            if i.generation != g {
                return err("license_changed");
            }
            let valid_now = self.license_valid(&i);
            let same_key = s(&i.st, "license_key") == Some(key.as_str());
            let keep = valid_now && !same_key;
            if keep && verdict != Verdict::Valid {
                let code = parsed.pointer("/meta/code").cloned().unwrap_or(Value::Null);
                self.log("license_key_rejected_previous_kept", json!({ "code": code, "key_fingerprint": fingerprint(&key) }));
                return json!({
                    "ok": false, "error": "key_rejected", "status": map_code_to_status(Some(&code), false), "code": code, "keptLicense": true,
                    "detail": "Dieser Lizenzschlüssel wurde nicht angenommen. Die bisherige Lizenz bleibt aktiv."
                });
            }
            // Der eigene Schlüssel, nur unklar abgelehnt: Sache der regelmäßigen Prüfung (Kulanz).
            if valid_now && same_key && verdict == Verdict::Unclear {
                return err("server_error");
            }
            // Prüfungen, die während der Anfrage begannen, tragen noch den alten Schlüssel: verwerfen.
            i.generation += 1;
            if keep {
                i.unsaved = Some(i.generation);
                pending = Some(PendingKey { svc: Arc::clone(self), before: Some(i.st.clone()), generation: i.generation });
            }
            self.apply_validate_response(&mut i, &parsed, &key, true)
        };
        self.after_apply(revoked, fire);
        let bound = {
            let i = self.lock();
            self.machine_binding(&i).bound
        };
        if result["ok"] == true && result["status"] == "active" && !bound {
            let nl = self.activate_node_lock(Some(&key)).await;
            if nl["ok"] == true {
                result["nodeLock"] = json!({ "ok": true, "machineId": nl.get("machineId").cloned().unwrap_or(Value::Null) });
            } else {
                let e = nl.get("error").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "unknown".into());
                let reason = nl.get("reason").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
                result["nodeLock"] = json!({ "ok": false, "error": e, "reason": reason });
                self.log("license_autobind_failed", json!({ "error": e, "reason": reason }));
                // Ohne Gerätekennung oder öffentlichen Schlüssel ist keine Bindung möglich, dann zählt die Prüfung allein.
                if pending.is_some() && e != "no_account_public_key" && e != "no_appliance_id" {
                    let (error, why) = if e == BIND_BLOCK_SLOT_TAKEN {
                        ("key_rejected", "Dieser Lizenzschlüssel ist gerade an eine andere Box gebunden.")
                    } else {
                        ("server_error", "Der neue Lizenzschlüssel ließ sich gerade nicht an diese Box binden.")
                    };
                    return json!({
                        "ok": false, "error": error, "keptLicense": true,
                        "detail": format!("{why} Die bisherige Lizenz bleibt aktiv.")
                    });
                }
            }
        }
        if let Some(p) = pending {
            p.commit();
        }
        result
    }

    /// Node `activateNodeLock(rawKey)`: Bindung über den Aktivierungs-Proxy; Machine-File offline prüfen, dann speichern.
    pub async fn activate_node_lock(self: &Arc<Self>, raw_key: Option<&str>) -> Outcome {
        let key = match raw_key {
            Some(k) => normalize_key(k),
            None => normalize_key(s(&self.lock().st, "license_key").unwrap_or("")),
        };
        if key.is_empty() {
            return err("empty_key");
        }
        let aid = self.appliance_id();
        let fail = |mut out: Value| -> Value {
            let fire = {
                let mut i = self.lock();
                let prev = self.is_pro_active_of(&i);
                let other_fp = out.get("boundFingerprint").and_then(Value::as_str).map(str::to_lowercase).unwrap_or_default();
                let other_box = out["error"] == BIND_BLOCK_SLOT_TAKEN && !other_fp.is_empty() && Some(&other_fp) != aid.as_ref();
                if other_box {
                    i.st.insert("bind_block".into(), BIND_BLOCK_SLOT_TAKEN.into());
                }
                out["boundToOtherBox"] = Value::Bool(other_box);
                out["blocked"] = Value::Bool(Self::binding_blocked(&i));
                let code = out["error"].as_str().unwrap_or("").to_string();
                self.set_bind_error(&mut i, &code);
                self.persist(&mut i);
                self.emit_decide(&mut i, prev)
            };
            self.fire(fire);
            out
        };
        let Some(aid) = aid.clone() else {
            self.log("license_nodelock_no_appliance_id", json!({}));
            return fail(err("no_appliance_id"));
        };
        let Some(pk) = self.account_public_key.clone() else {
            self.log("license_nodelock_no_public_key", json!({}));
            return err("no_account_public_key");
        };
        let configured = self.cfg().pointer("/licensing/activationProxyUrl").cloned();
        if truthy(configured.as_ref()) && configured.as_ref().and_then(Value::as_str) != Some(self.activation_proxy_url.as_str()) {
            self.log("license_nodelock_proxy_url_ignored", json!({}));
        }
        let body = json!({ "licenseKey": key, "applianceId": aid }).to_string();
        let (status, text) = match self.http.post(&self.activation_proxy_url, "application/json", body, true).await {
            Ok(r) => r,
            Err(e) => {
                self.log("license_nodelock_network_error", json!({ "error": e.message, "key_fingerprint": fingerprint(&key) }));
                return fail(err("server_error"));
            }
        };
        let body = parse_response_json(&text).ok();
        if !(200..300).contains(&status) {
            let code = body
                .as_ref()
                .and_then(|b| b.get("code"))
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty() && c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'))
                .map_or_else(|| format!("http_{status}"), str::to_string);
            self.log("license_nodelock_http_error", json!({ "status": status, "code": code, "key_fingerprint": fingerprint(&key) }));
            let since = body.as_ref().and_then(|b| b.get("boundSince")).filter(|v| v.is_string()).cloned();
            if status == 409 && code == BIND_BLOCK_SLOT_TAKEN {
                self.log("license_nodelock_slot_taken", json!({ "bound_since": since.clone().unwrap_or(Value::Null) }));
            }
            let mut out = json!({ "ok": false, "error": code, "status": status });
            if let Some(fp) = body.as_ref().and_then(|b| b.get("boundFingerprint")) {
                out["boundFingerprint"] = fp.clone();
            }
            if let Some(since) = since {
                out["boundSince"] = since;
            }
            return fail(out);
        }
        let Some(machine_file) =
            body.as_ref().and_then(|b| b.get("machineFile")).and_then(Value::as_str).filter(|m| !m.is_empty()).map(str::to_string)
        else {
            self.log("license_nodelock_no_machine_file", json!({}));
            return fail(err("no_machine_file"));
        };
        let v = keygen_verify::verify_machine_file(&machine_file, &pk, "machine");
        if !v.valid {
            self.log("license_nodelock_verify_failed", json!({ "reason": v.reason }));
            return fail(json!({ "ok": false, "error": "machine_file_invalid", "reason": v.reason }));
        }
        if js_lower_or_empty(&v.fingerprint) != aid {
            self.log(
                "license_nodelock_fingerprint_mismatch",
                json!({ "bound_fp": fingerprint(&js_string_or_empty(&v.fingerprint)), "local_fp": fingerprint(&aid) }),
            );
            return fail(err("fingerprint_mismatch"));
        }
        let expiry = if truthy(Some(&v.expiry)) { v.expiry.clone() } else { Value::Null };
        let (machine_id, fire) = {
            let mut i = self.lock();
            let prev = self.is_pro_active_of(&i);
            i.st.insert("machine_file".into(), Value::String(machine_file));
            let mid = body.as_ref().and_then(|b| b.get("machineId")).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
            i.st.insert("machine_id".into(), mid.clone());
            if truthy(Some(&v.expiry)) {
                i.st.insert("subscription_until".into(), v.expiry.clone());
            }
            Self::clear_bind_problems(&mut i);
            i.st.insert("appliance_id".into(), Value::String(aid.clone()));
            self.persist(&mut i);
            self.refresh_signed_expiry(&mut i);
            (mid, self.emit_decide(&mut i, prev))
        };
        self.fire(fire);
        self.log("license_nodelock_bound", json!({ "machine_id": machine_id, "fingerprint": fingerprint(&aid), "expiry": expiry }));
        json!({ "ok": true, "fingerprint": aid, "expiry": expiry, "machineId": machine_id })
    }

    /// Node `revalidateLicense()`.
    pub async fn revalidate_license(self: &Arc<Self>) -> Outcome {
        let (_guard, g) = self.hold(false);
        self.revalidate_inner(g).await
    }

    async fn revalidate_inner(self: &Arc<Self>, g: u64) -> Outcome {
        let key = s(&self.lock().st, "license_key").map(str::to_string);
        let key = match key {
            Some(k) if !k.is_empty() => k,
            _ => {
                let fire = {
                    let mut i = self.lock();
                    if truthy(i.st.get("license_key")) {
                        None
                    } else if s(&i.st, "status") != Some("none") {
                        let prev = self.is_pro_active_of(&i);
                        i.st.insert("status".into(), "none".into());
                        self.persist(&mut i);
                        self.log("license_revalidate_no_key_reset", json!({}));
                        self.emit_decide(&mut i, prev)
                    } else {
                        None
                    }
                };
                self.fire(fire);
                return err("no_license_active");
            }
        };
        let Some(account) = self.keygen_account() else {
            self.log("license_keygen_account_missing", json!({ "phase": "revalidate" }));
            return err("keygen_account_not_configured");
        };
        // Bis eine klare Antwort da ist, gilt „bald noch einmal“.
        self.recheck_soon.store(true, Ordering::SeqCst);
        let url = self.validate_url(&account);
        let kf = || st_str(&self.lock().st, "key_fingerprint");
        let (status, body) = match self.fetch_keygen(&url, &json!({ "meta": { "key": key } })).await {
            Ok(r) => r,
            Err(e) => {
                self.log("license_revalidate_network_error", json!({ "error": e.message, "key_fingerprint": kf() }));
                return err("server_error");
            }
        };
        if !(200..300).contains(&status) {
            self.log("license_revalidate_http_error", json!({ "status": status, "key_fingerprint": kf() }));
            return err("server_error");
        }
        let parsed = match parse_response_json(&body) {
            Ok(v) => v,
            Err(e) => {
                self.log("license_revalidate_http_error", json!({ "status": status, "error": e }));
                return err("server_error");
            }
        };
        let verdict = verdict(&parsed);
        if verdict == Verdict::Broken {
            self.log("license_revalidate_http_error", json!({ "status": status, "error": "no_verdict", "key_fingerprint": kf() }));
            return err("server_error");
        }
        let (result, revoked, fire) = {
            let mut i = self.lock();
            if i.generation != g {
                return err("license_changed");
            }
            if verdict == Verdict::Unclear
                && let Some(first) = self.hold_on_unclear(&mut i, &parsed)
            {
                drop(i);
                if let Some(until) = first {
                    self.notify_operator_of_unclear(&until);
                }
                return err("server_error");
            }
            self.recheck_soon.store(verdict == Verdict::Unclear, Ordering::SeqCst);
            self.apply_validate_response(&mut i, &parsed, &key, false)
        };
        self.after_apply(revoked, fire);
        if result["ok"] == true {
            let lid = st_str(&self.lock().st, "license_id");
            self.log(
                "license_revalidate_ok",
                undef_code(
                    json!({ "status": result["status"], "code": result.get("code").cloned().unwrap_or(Value::Null), "license_id": lid }),
                    result.get("code").is_some(),
                ),
            );
        }
        if result["ok"] == true && result["status"] == "active" {
            self.reconcile_binding(&key).await;
        }
        result
    }

    /// Unklare Ablehnung einer bisher gültigen Lizenz: `Some` = nichts anwenden, die Lizenz gilt bis zum Ende der Kulanz
    /// weiter (`Some(Some(Ende))` beim ersten Mal). `None` = anwenden: Kulanz vorbei, Lizenz schon vorher ungültig oder ein
    /// Schlüssel ohne gültige Signatur, den der Server nicht kennt (sonst liefe ein erfundener Schlüssel 14 Tage).
    fn hold_on_unclear(&self, i: &mut Inner, resp: &Value) -> Option<Option<String>> {
        if s(&i.st, "status") != Some("active") {
            return None;
        }
        let code = resp.pointer("/meta/code").cloned().unwrap_or(Value::Null);
        let signed = match (self.account_public_key.as_deref(), s(&i.st, "license_key")) {
            (Some(pk), Some(k)) if k.starts_with("key/") => keygen_verify::verify_signed_key(k, pk).valid,
            _ => false,
        };
        if !signed && code == "NOT_FOUND" {
            return None;
        }
        Self::record_server_time(&mut i.st, resp.pointer("/meta/ts"));
        let first = Self::unclear_until_ms(i).is_none();
        if first {
            i.st.insert("check_problem".into(), json!({ "code": code, "since": iso(self.trusted_now_ms(i)) }));
        }
        let until = Self::unclear_until_ms(i).unwrap_or(0);
        if self.trusted_now_ms(i) >= until {
            return None;
        }
        self.persist(i);
        if first {
            self.log(
                "license_check_unclear",
                json!({ "code": code, "until": iso(until), "key_fingerprint": st_str(&i.st, "key_fingerprint") }),
            );
        }
        Some(first.then(|| iso(until)))
    }

    async fn reconcile_binding(self: &Arc<Self>, key: &str) {
        enum Next {
            Done,
            Fire(Option<bool>),
            Moved(Option<bool>),
            Bind,
            TierRefresh(Option<f64>),
        }
        let b = {
            let i = self.lock();
            self.machine_binding(&i)
        };
        if b.bound {
            let scope = self.scope_check(key, b.appliance_id.as_deref().unwrap_or("")).await;
            let next = {
                let mut i = self.lock();
                if i.st.get("machine_file").and_then(Value::as_str) != b.mf.as_deref() {
                    Next::Done
                } else if scope == "other_box" {
                    let prev = self.is_pro_active_of(&i);
                    self.log("license_machine_moved_to_other_box", json!({ "machine_id": st_str(&i.st, "machine_id") }));
                    Self::drop_machine_file(&mut i);
                    i.st.insert("bind_block".into(), BIND_BLOCK_OTHER_BOX.into());
                    self.set_bind_error(&mut i, BIND_BLOCK_OTHER_BOX);
                    i.st.insert("bind_lost_at".into(), Value::String(iso(self.now())));
                    self.persist(&mut i);
                    self.refresh_signed_expiry(&mut i);
                    Next::Moved(self.emit_decide(&mut i, prev))
                } else if scope == "no_machine" {
                    self.log("license_machine_missing_rebind", json!({ "machine_id": st_str(&i.st, "machine_id") }));
                    Self::drop_machine_file(&mut i);
                    self.persist(&mut i);
                    self.refresh_signed_expiry(&mut i);
                    Next::Bind
                } else {
                    let online = finite_cap(i.st.get("online_max_kwp"));
                    if scope == "bound" && online.is_some() && online != i.c.file_max_kwp && i.c.tier_refresh_done_for != online {
                        self.log(
                            "license_tier_changed_refresh",
                            json!({ "file_max_kwp": opt_num(i.c.file_max_kwp), "online_max_kwp": opt_num(online) }),
                        );
                        Next::TierRefresh(online)
                    } else {
                        if scope == "bound" && (truthy(i.st.get("bind_error")) || truthy(i.st.get("bind_block"))) {
                            Self::clear_bind_problems(&mut i);
                            self.persist(&mut i);
                        }
                        Next::Done
                    }
                }
            };
            match next {
                Next::Moved(fire) => {
                    self.fire(fire);
                    self.notify_operator_of_move();
                }
                Next::Bind => {
                    self.bind_now(key).await;
                }
                Next::TierRefresh(online) => {
                    if self.bind_now(key).await["ok"] == true {
                        self.lock().c.tier_refresh_done_for = online;
                    }
                }
                Next::Fire(f) => self.fire(f),
                Next::Done => {}
            }
            return;
        }
        let next = {
            let mut i = self.lock();
            if Self::binding_blocked(&i) {
                Next::Done
            } else if b.reason == "fingerprint_mismatch" || self.foreign_origin(&i) {
                let reason = if b.reason == "fingerprint_mismatch" { "fingerprint" } else { "origin" };
                Next::Fire(self.adopt_from_other_box(&mut i, reason))
            } else {
                Next::Bind
            }
        };
        match next {
            Next::Fire(f) => self.fire(f),
            Next::Bind => {
                self.bind_now(key).await;
            }
            _ => {}
        }
    }

    async fn bind_now(self: &Arc<Self>, key: &str) -> Value {
        let nl = self.activate_node_lock(Some(key)).await;
        if nl["ok"] == true {
            self.log("license_autobind_backfilled", json!({ "machine_id": nl.get("machineId").cloned().unwrap_or(Value::Null) }));
        } else {
            let e = nl.get("error").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| "unknown".into());
            let r = nl.get("reason").filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
            self.log("license_autobind_failed", json!({ "phase": "revalidate", "error": e, "reason": r }));
        }
        nl
    }

    async fn scope_check(&self, key: &str, appliance_id: &str) -> &'static str {
        let Some(account) = self.keygen_account() else { return "unknown" };
        let url = self.validate_url(&account);
        let body = json!({ "meta": { "key": key, "scope": { "fingerprint": appliance_id } } });
        let parsed = match self.fetch_keygen(&url, &body).await {
            Ok((st, _)) if !(200..300).contains(&st) => return "unknown",
            Ok((_, text)) => match parse_response_json(&text) {
                Ok(v) => v,
                Err(e) => {
                    self.log("license_scope_check_error", json!({ "error": e }));
                    return "unknown";
                }
            },
            Err(e) => {
                self.log("license_scope_check_error", json!({ "error": e.message }));
                return "unknown";
            }
        };
        if parsed.pointer("/meta/valid") == Some(&Value::Bool(true)) {
            return "bound";
        }
        let code = parsed
            .pointer("/meta/code")
            .filter(|v| truthy(Some(v)))
            .map(|v| dvhub_config::js::to_js_string(Some(v)).to_uppercase())
            .unwrap_or_default();
        match code.as_str() {
            "FINGERPRINT_SCOPE_MISMATCH" => "other_box",
            "NO_MACHINE" | "NO_MACHINES" => "no_machine",
            _ => "unknown",
        }
    }

    /// Node `removeLicense()`.
    pub fn remove_license(&self) -> Outcome {
        let fire = {
            let mut i = self.lock();
            let prev = self.is_pro_active_of(&i);
            let before = std::mem::replace(&mut i.st, fresh_none_state());
            i.generation += 1;
            if let Err(e) = self.persist_checked(&mut i) {
                // Datei nicht ersetzt: Zustand zurück, sonst käme der Schlüssel beim Start wieder.
                i.st = before;
                self.log("license_remove_persist_failed", json!({ "error": e.to_string() }));
                self.publish_binding(&i);
                return err("license_persist_failed");
            }
            self.log("license_removed", json!({}));
            self.emit_decide(&mut i, prev)
        };
        self.fire(fire);
        json!({ "ok": true, "status": "none" })
    }

    /// Node `getState()`: ohne Klartext-Schlüssel und Machine-File, mit berechneten Feldern für die Oberfläche.
    pub fn get_state(&self) -> Value {
        let i = self.lock();
        let mut out = i.st.clone();
        out.insert("license_key".into(), Value::Null);
        let binding = self.machine_binding(&i);
        out.insert("machine_file".into(), Value::Null);
        let blocked = Self::binding_blocked(&i);
        let or_null = |k: &str| i.st.get(k).filter(|v| truthy(Some(v))).cloned().unwrap_or(Value::Null);
        out.insert(
            "binding".into(),
            json!({
                "state": if blocked { "blocked" } else if binding.bound { "bound" } else { "unbound" },
                "block": if blocked { st_str(&i.st, "bind_block") } else { Value::Null },
                "error": or_null("bind_error"),
                "error_at": or_null("bind_error_at"),
                "lost_at": or_null("bind_lost_at"),
            }),
        );
        if let (Some(Value::Object(p)), Some(until)) = (out.get_mut("check_problem"), Self::unclear_until_ms(&i)) {
            p.insert("until".into(), Value::String(iso(until)));
        }
        out.insert("effective_status".into(), Value::String(self.effective_status_of(&i)));
        out.insert("grace_until".into(), Self::grace_until_iso(&i));
        let sys = system_kwp(&self.cfg());
        out.insert("system_kwp".into(), num(sys));
        out.insert("capacity_ok".into(), Value::Bool(self.capacity_ok_of(&i)));
        out.insert("plant_gate_active".into(), Value::Bool(self.plant_gate_active_of(&i)));
        let exceeds = truthy(i.st.get("plant_exceeds_license"));
        out.insert("plant_exceeds_grace_until".into(), if exceeds { Self::plant_grace_iso(&i) } else { Value::Null });
        out.insert("support_eligible".into(), Value::Bool(self.license_valid(&i)));
        let peak = to_number(i.st.get("observed_peak_w"));
        out.insert("pv_peak_implausible".into(), Value::Bool(pv_peak_implausible(peak, sys)));
        Value::Object(out)
    }

    /// Node `getStatus()`.
    pub fn get_status(&self) -> String {
        s(&self.lock().st, "status").unwrap_or("none").to_string()
    }

    /// Node `getBindingNotice()` für `/api/status.licenseBinding`.
    pub fn get_binding_notice(&self) -> Value {
        let i = self.lock();
        Self::binding_notice_of(&i)
    }

    /// Die Scheibe `licenseBinding` übernehmen (ein Schreiber) und gleich füllen.
    pub fn attach_binding_slice(&self, w: dvhub_core::state::SliceWriter) {
        w.set(self.get_binding_notice());
        *self.binding_writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(w);
    }

    fn publish_binding(&self, i: &Inner) {
        if let Some(w) = self.binding_writer.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            w.set(Self::binding_notice_of(i));
        }
    }

    fn binding_notice_of(i: &Inner) -> Value {
        if s(&i.st, "status") != Some("active") {
            return Value::Null;
        }
        let kind = match s(&i.st, "bind_block") {
            Some(BIND_BLOCK_OTHER_BOX) => "moved",
            Some(BIND_BLOCK_ADOPTED) => "adopted",
            Some(BIND_BLOCK_SLOT_TAKEN) => "slot_taken",
            _ => return Value::Null,
        };
        let pick = |k: &str| i.st.get(k).filter(|v| truthy(Some(v))).cloned();
        let since = (if kind == "moved" { pick("bind_lost_at") } else { None }).or_else(|| pick("bind_error_at")).unwrap_or(Value::Null);
        json!({ "kind": kind, "since": since })
    }

    fn max_kwp(i: &Inner) -> Option<f64> {
        i.st.get("max_kwp").and_then(Value::as_f64)
    }

    fn capacity_ok_of(&self, i: &Inner) -> bool {
        if i.st.get("max_kwp").is_none_or(Value::is_null) {
            return true;
        }
        let cap = to_number(i.st.get("max_kwp"));
        let kwp = system_kwp(&self.cfg());
        if kwp <= 0.0 {
            return true;
        }
        fits_licensed_kwp(kwp, cap)
    }

    /// Node `getCapKwp()`: Kappung für Anzeige/Prognose/Planung oder `None`.
    pub fn get_cap_kwp(&self) -> Option<f64> {
        let i = self.lock();
        let cap = Self::max_kwp(&i).filter(|c| c.is_finite() && *c > 0.0)?;
        let declared = system_kwp(&self.cfg());
        Some(if declared > 0.0 && fits_licensed_kwp(declared, cap) { declared } else { cap })
    }

    fn plant_grace_iso(i: &Inner) -> Value {
        s(&i.st, "plant_exceeds_since").and_then(date_parse).map_or(Value::Null, |since| Value::String(iso(since + UNDER_REPORT_GRACE_MS)))
    }

    fn plant_gate_active_of(&self, i: &Inner) -> bool {
        if !truthy(i.st.get("plant_exceeds_license")) {
            return false;
        }
        let Some(until) = Self::plant_grace_iso(i).as_str().and_then(date_parse) else { return false };
        self.trusted_now_ms(i) >= until
    }

    /// Node `plantGateActive()`.
    pub fn plant_gate_active(&self) -> bool {
        let i = self.lock();
        self.plant_gate_active_of(&i)
    }

    /// Node `updatePlantExceedsLicense(observedPeakW)`.
    pub fn update_plant_exceeds_license(&self, observed_peak_w: f64) -> Value {
        let (out, fire) = {
            let mut i = self.lock();
            let prev = self.is_pro_active_of(&i);
            let verdict = plant_exceeds_license_verdict(observed_peak_w, Self::max_kwp(&i).unwrap_or(f64::NAN));
            let now_iso = iso(self.trusted_now_ms(&i));
            if observed_peak_w.is_finite() && observed_peak_w > 0.0 {
                i.st.insert("observed_peak_w".into(), num(dvhub_types::js::math_round(observed_peak_w)));
                i.st.insert("observed_peak_at".into(), Value::String(now_iso.clone()));
            }
            if verdict {
                if !truthy(i.st.get("plant_exceeds_license")) {
                    if !truthy(i.st.get("plant_exceeds_since")) {
                        i.st.insert("plant_exceeds_since".into(), Value::String(now_iso));
                    }
                    self.log(
                        "license_plant_exceeds_detected",
                        json!({ "observed_peak_w": st_str(&i.st, "observed_peak_w"), "max_kwp": st_str(&i.st, "max_kwp"), "grace_until": Self::plant_grace_iso(&i) }),
                    );
                }
                i.st.insert("plant_exceeds_license".into(), Value::Bool(true));
            } else if truthy(i.st.get("plant_exceeds_license")) || truthy(i.st.get("plant_exceeds_since")) {
                i.st.insert("plant_exceeds_license".into(), Value::Bool(false));
                i.st.insert("plant_exceeds_since".into(), Value::Null);
                self.log("license_plant_exceeds_cleared", json!({ "observed_peak_w": st_str(&i.st, "observed_peak_w") }));
            }
            self.persist(&mut i);
            let fire = self.emit_decide(&mut i, prev);
            (json!({ "plantExceedsLicense": st_str(&i.st, "plant_exceeds_license"), "gateActive": self.plant_gate_active_of(&i) }), fire)
        };
        self.fire(fire);
        out
    }

    fn license_valid(&self, i: &Inner) -> bool {
        s(&i.st, "status") == Some("active") && !self.unverified_key_stale(i) && !Self::binding_blocked(i)
    }

    fn is_pro_active_of(&self, i: &Inner) -> bool {
        self.license_valid(i) && self.capacity_ok_of(i) && !self.plant_gate_active_of(i)
    }

    /// Node `isProActive()`.
    pub fn is_pro_active(&self) -> bool {
        let i = self.lock();
        self.is_pro_active_of(&i)
    }

    /// Node `isSupportEligible()`: Lizenz gültig, ohne Größenregeln (Fernsupport, Updates übers Portal).
    pub fn is_support_eligible(&self) -> bool {
        let i = self.lock();
        self.license_valid(&i)
    }

    /// Node `getRemoteProof()` – nur intern (EOS-Rechendienst), nie über HTTP.
    pub fn get_remote_proof(&self) -> Option<(String, String)> {
        let i = self.lock();
        if s(&i.st, "status") != Some("active") || Self::binding_blocked(&i) {
            return None;
        }
        let k = s(&i.st, "license_key").filter(|k| !k.is_empty())?;
        let m = s(&i.st, "machine_file").filter(|m| !m.is_empty())?;
        Some((k.to_string(), m.to_string()))
    }

    /// Node `syncProActive()` (nach jedem Konfig-Speichern, eingetragene kWp → `capacityOk`).
    pub fn sync_pro_active(&self) {
        let fire = {
            let mut i = self.lock();
            let now = self.is_pro_active_of(&i);
            self.emit_decide(&mut i, now)
        };
        self.fire(fire);
    }

    /// Node `onProActiveChange(cb)`.
    pub fn on_pro_active_change(&self, cb: ProListener) {
        self.listeners.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(cb);
    }

    /// Node `emitProActiveChange(prevActive)`, Entscheidung unter der Sperre; Melden danach ([`Self::fire`]).
    fn emit_decide(&self, i: &mut Inner, prev_active: bool) -> Option<bool> {
        if i.emit_hold > 0 {
            return None;
        }
        let now = self.is_pro_active_of(i);
        let prev = i.last_pro_active.unwrap_or(prev_active);
        i.last_pro_active = Some(now);
        (prev != now).then_some(now)
    }

    fn fire(&self, change: Option<bool>) {
        let Some(now) = change else { return };
        let ls = self.listeners.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        for cb in ls {
            cb(now);
        }
    }

    // ------------------------------------------------ Meldungen

    fn enabled_providers(&self) -> Vec<(String, Value)> {
        let cfg = self.cfg();
        let Some(Value::Object(p)) = cfg.pointer("/notifications/providers") else { return Vec::new() };
        p.iter().filter(|(name, c)| truthy(c.get("enabled")) && has_provider(name)).map(|(n, c)| (n.clone(), c.clone())).collect()
    }

    /// Node `notifyOperatorOfRevoke(newStatus)`: an jeden eingeschalteten Kanal, Fehler nur ins Protokoll.
    pub async fn notify_operator_of_revoke(&self, new_status: &str) {
        let body = format!("License-Status hat von \"active\" zu \"{new_status}\" gewechselt. Pro-Features sind deaktiviert.");
        self.notify_providers("DVhub-Lizenz pausiert", &body).await;
    }

    fn notify_operator_of_unclear(self: &Arc<Self>, until: &str) {
        let me = Arc::clone(self);
        let day = until.get(..10).unwrap_or(until).to_string();
        tokio::spawn(async move {
            let body = format!(
                "Der Lizenzserver bestätigt deine Lizenz gerade nicht. Die Pro-Funktionen laufen bis {day} weiter, DVhub fragt \
                 stündlich nach. Bleibt der Hinweis bestehen, melde dich beim Support."
            );
            me.notify_providers("DVhub-Lizenz gerade nicht bestätigt", &body).await;
        });
    }

    async fn notify_providers(&self, title: &str, body: &str) {
        for (name, pcfg) in self.enabled_providers() {
            let msg = Msg { level: "warning".into(), title: title.into(), body: body.into() };
            match Provider::from_config(&name, &pcfg) {
                Ok(Some(p)) => {
                    p.notify(self.poster.as_ref(), &msg).await;
                }
                Ok(None) => {}
                Err(e) => self.log("license_notify_error", json!({ "provider": name, "error": e })),
            }
        }
    }

    fn notify_operator_of_move(self: &Arc<Self>) {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let title = "DVhub-Lizenz auf einer anderen Box";
            let body = "Deine DVhub-Lizenz ist jetzt an eine andere Box gebunden. Auf dieser Box sind die Pro-Funktionen \
                        (EOS-Steuerung, DV-Schnittstelle) aus. Soll die Lizenz hierher zurück: Einstellungen → Lizenz → \
                        „An diese Box binden“. Warst du das nicht, melde dich beim Support.";
            let direct = me.notify_direct.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            let sent = match direct {
                Some(n) => n.send_direct("license_moved", "warning", title, body).await,
                None => {
                    let mut sent = 0;
                    for (name, pcfg) in me.enabled_providers() {
                        let msg = Msg { level: "warning".into(), title: title.into(), body: body.into() };
                        match Provider::from_config(&name, &pcfg) {
                            Ok(Some(p)) => {
                                if p.notify(me.poster.as_ref(), &msg).await.ok {
                                    sent += 1;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => me.log("license_notify_error", json!({ "provider": name, "error": e })),
                        }
                    }
                    sent
                }
            };
            me.log("license_moved_notified", json!({ "sent": sent }));
        });
    }

    // ------------------------------------------------ HTTP-Gate

    /// Node `requirePro`: 403-Körper, wenn Pro fehlt (`None` = erlaubt).
    pub fn pro_denied_body(&self, feature: &str) -> Option<Value> {
        let i = self.lock();
        if self.is_pro_active_of(&i) {
            return None;
        }
        let feat = if ALLOWED_FEATURES.contains(&feature) { feature } else { "unknown" };
        let active = s(&i.st, "status") == Some("active");
        let unverified = active && self.unverified_key_stale(&i);
        let blocked = active && !unverified && Self::binding_blocked(&i);
        let cap_ok = self.capacity_ok_of(&i);
        let over = active && !unverified && !blocked && !cap_ok;
        let plant_gate = active && !unverified && !blocked && cap_ok && self.plant_gate_active_of(&i);
        Some(if unverified {
            json!({ "error": "pro_required", "feature": feat, "reason": "license_unverified_offline" })
        } else if blocked {
            json!({ "error": "pro_required", "feature": feat, "reason": st_str(&i.st, "bind_block") })
        } else if over {
            json!({ "error": "pro_required", "feature": feat, "reason": "capacity_exceeded", "maxKwp": st_str(&i.st, "max_kwp"), "systemKwp": num(system_kwp(&self.cfg())) })
        } else if plant_gate {
            json!({ "error": "pro_required", "feature": feat, "reason": "plant_exceeds_license", "maxKwp": st_str(&i.st, "max_kwp"), "observedPeakW": st_str(&i.st, "observed_peak_w") })
        } else {
            json!({ "error": "pro_required", "feature": feat })
        })
    }

    // ------------------------------------------------ Lebenszyklus

    /// Node `guardedRevalidate(source)`.
    pub async fn guarded_revalidate(self: &Arc<Self>, source: &str) {
        if self.revalidate_in_flight.swap(true, Ordering::SeqCst) {
            self.log("license_revalidate_skipped_overlap", json!({ "source": source }));
            return;
        }
        self.revalidate_license().await;
        self.revalidate_in_flight.store(false, Ordering::SeqCst);
        let fire = {
            let mut i = self.lock();
            match i.last_pro_active {
                Some(last) => self.emit_decide(&mut i, last),
                None => None,
            }
        };
        self.fire(fire);
    }

    /// Abstand bis zur nächsten Prüfung: täglich, nach einem unklaren Ergebnis stündlich.
    pub fn next_check_in(&self) -> Duration {
        if self.recheck_soon.load(Ordering::SeqCst) { RECHECK_SOON } else { CHECK_INTERVAL }
    }

    /// Node `start()`: erste Prüfung 30 s nach dem Start, dann nach [`Self::next_check_in`] (Wächter gegen Überlappen).
    pub fn start(self: &Arc<Self>) {
        self.start_under_report();
        let me = Arc::clone(self);
        let shutdown = self.ctx.shutdown.clone();
        let h = tokio::spawn(async move {
            let mut wait = Duration::from_secs(30);
            let mut source = "boot";
            loop {
                tokio::select! {
                    () = tokio::time::sleep(wait) => me.guarded_revalidate(source).await,
                    () = shutdown.wait() => break,
                }
                source = "interval";
                wait = me.next_check_in();
            }
        });
        if let Some(old) = self.poller.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(h) {
            old.abort();
        }
    }

    /// Node server.js:2916–2939: Under-Report-Erkennung, erst ~10 min nach dem Start, dann alle 24 h den
    /// robusten gemessenen PV-Peak der letzten 14 Tage an die Lizenz koppeln. Ohne Datenbank, ohne genug
    /// Signal oder bei Fehler passiert nichts (fail-open); ohne Pro-`max_kwp` ist der Verdikt immer „nein“.
    fn start_under_report(self: &Arc<Self>) {
        let me = Arc::clone(self);
        let shutdown = self.ctx.shutdown.clone();
        let h = tokio::spawn(async move {
            let boot = tokio::time::sleep(Duration::from_secs(600));
            let mut interval =
                tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(86_400), Duration::from_secs(86_400));
            tokio::pin!(boot);
            let mut booted = false;
            loop {
                tokio::select! {
                    () = &mut boot, if !booted => { booted = true; me.run_under_report_detection().await; }
                    _ = interval.tick() => me.run_under_report_detection().await,
                    () = shutdown.wait() => break,
                }
            }
        });
        if let Some(old) = self.under_report.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(h) {
            old.abort();
        }
    }

    /// Ein Lauf der Under-Report-Erkennung (Node `runUnderReportDetection`).
    pub async fn run_under_report_detection(&self) {
        let Some(db) = self.ctx.db.clone() else { return };
        let sql = dvhub_core::ports::db::PortSql(db);
        let now_ms = self.ctx.clock.now_ms();
        match tokio::time::timeout(Duration::from_secs(300), crate::pv_peak::recent_pv_peak_w(&sql, now_ms, 14)).await {
            Ok(Ok((Some(peak_w), day_count))) => {
                let r = self.update_plant_exceeds_license(peak_w);
                self.log(
                    "license_under_report_check",
                    json!({ "peak_w": dvhub_types::js::math_round(peak_w), "day_count": day_count, "exceeds": r["plantExceedsLicense"], "gate": r["gateActive"] }),
                );
            }
            Ok(Ok((None, _))) => {}
            Ok(Err(e)) => self.log("license_under_report_error", json!({ "error": e })),
            Err(_) => self.log("license_under_report_error", json!({ "error": "timeout" })),
        }
    }

    /// Schlüssel aus der Umgebung im Hintergrund übernehmen (`license_env`).
    fn start_env_key(self: &Arc<Self>, raw: String) {
        let me = Arc::clone(self);
        let shutdown = self.ctx.shutdown.clone();
        let h = tokio::spawn(async move {
            tokio::select! {
                () = crate::license_env::run(&me, &raw) => {}
                () = shutdown.wait() => {}
            }
        });
        if let Some(old) = self.env_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner).replace(h) {
            old.abort();
        }
    }

    /// Node `close()`.
    pub fn close(&self) {
        if let Some(h) = self.env_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
        if let Some(h) = self.under_report.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
        if let Some(h) = self.poller.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() {
            h.abort();
        }
    }

    /// Roher Zustand (Tests; nie über HTTP).
    #[doc(hidden)]
    pub fn raw_state_for_test(&self) -> Value {
        Value::Object(self.lock().st.clone())
    }

    /// Zahl der angemeldeten `onProActiveChange`-Rückrufe (Tests).
    #[doc(hidden)]
    pub fn listener_count_for_test(&self) -> usize {
        self.listeners.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
    }

    /// Node `setStatusForTest(s)`.
    #[doc(hidden)]
    pub fn set_field_for_test(&self, key: &str, v: Value) {
        let mut i = self.lock();
        i.st.insert(key.into(), v);
        i.last_pro_active = None;
    }
}

/// `code: undefined` fällt in Node aus dem JSON (Protokoll-Details).
fn undef_code(mut v: Value, has_code: bool) -> Value {
    if !has_code && let Some(m) = v.as_object_mut() {
        m.remove("code");
    }
    v
}

fn js_string_or_empty(v: &Value) -> String {
    if truthy(Some(v)) { dvhub_config::js::to_js_string(Some(v)) } else { String::new() }
}

/// `String(v || '').toLowerCase()`.
fn js_lower_or_empty(v: &Value) -> String {
    js_string_or_empty(v).to_lowercase()
}

fn node_fs_error(e: &std::io::Error, p: &std::path::Path) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{}'", p.display()),
        _ => e.to_string(),
    }
}

/// `res.json()`: Fehlertext wie V8 nur grob (A-P16-4).
fn parse_response_json(text: &str) -> Result<Value, String> {
    dvhub_config::load::parse_json_text(text).map_err(|e| e.to_string())
}

impl LicenseView for LicenseService {
    fn status(&self) -> LicenseStatus {
        let i = self.lock();
        let pro = self.is_pro_active_of(&i);
        let kind = s(&i.st, "license_kind").map(str::to_string);
        LicenseStatus {
            pro,
            tier: Some(if pro { kind.unwrap_or_else(|| "pro".into()) } else { "community".into() }),
            kwp_limit: Self::max_kwp(&i).filter(|c| c.is_finite() && *c >= 0.0).map(|c| c.floor() as u32),
            valid_until_ms: s(&i.st, "subscription_until").and_then(date_parse),
            features: Vec::new(),
        }
    }
    fn require_pro(&self, _feature: &str) -> bool {
        self.is_pro_active()
    }
    fn kwp(&self) -> Option<(f64, f64)> {
        let i = self.lock();
        let max = Self::max_kwp(&i)?;
        Some((max, system_kwp(&self.cfg())))
    }
    fn pro_denied_body(&self, feature: &str) -> Option<Value> {
        LicenseService::pro_denied_body(self, feature)
    }
    fn binding_notice(&self) -> Value {
        self.get_binding_notice()
    }
    fn remote_proof(&self) -> Option<(String, String)> {
        self.get_remote_proof()
    }
    fn update_plant_exceeds(&self, observed_peak_w: f64) -> Value {
        self.update_plant_exceeds_license(observed_peak_w)
    }
    fn on_pro_active_change(&self, cb: dvhub_core::ports::ProActiveListener) {
        LicenseService::on_pro_active_change(self, cb);
    }
}

/// Prozessweiter Lizenzdienst für [`view`] und die Routen (in `serve` gesetzt).
static GLOBAL: std::sync::RwLock<Option<Arc<LicenseService>>> = std::sync::RwLock::new(None);

/// Setzt (oder ersetzt, Tests) den Dienst hinter [`view`] und den Lizenz-Routen.
pub fn install_global(s: Arc<LicenseService>) {
    // Rückrufe, die über [`view`] kamen, bevor der Dienst stand (serve setzt `ctx.license` vor dem Dienststart).
    let pending: Vec<ProListener> = std::mem::take(&mut *PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
    for cb in pending {
        s.on_pro_active_change(cb);
    }
    *GLOBAL.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(s);
}

/// `on_pro_active_change` über [`view`] vor [`install_global`]: hier geparkt, beim Setzen übergeben.
static PENDING: Mutex<Vec<ProListener>> = Mutex::new(Vec::new());

/// Der gesetzte Dienst (Routen, Portal, Selbsttest).
pub fn global() -> Option<Arc<LicenseService>> {
    GLOBAL.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// `LicenseView`, die an den gesetzten Dienst weiterreicht (vorher: keine Lizenz wie [`dvhub_core::ports::NoLicense`]).
pub struct GlobalLicenseView;

impl LicenseView for GlobalLicenseView {
    fn status(&self) -> LicenseStatus {
        global().map(|s| s.status()).unwrap_or_default()
    }
    fn require_pro(&self, feature: &str) -> bool {
        global().is_some_and(|s| s.require_pro(feature))
    }
    fn kwp(&self) -> Option<(f64, f64)> {
        global().and_then(|s| s.kwp())
    }
    /// Mit Dienst: Grund wie Node (`license_unverified_offline`, Bindung, `capacity_exceeded`, …); ohne: Vorgabe.
    fn pro_denied_body(&self, feature: &str) -> Option<Value> {
        match global() {
            Some(s) => LicenseView::pro_denied_body(s.as_ref(), feature),
            None => Some(json!({ "error": "pro_required", "feature": feature })),
        }
    }
    fn binding_notice(&self) -> Value {
        global().map_or(Value::Null, |s| s.get_binding_notice())
    }
    fn remote_proof(&self) -> Option<(String, String)> {
        global().and_then(|s| s.get_remote_proof())
    }
    fn update_plant_exceeds(&self, observed_peak_w: f64) -> Value {
        global().map_or(Value::Null, |s| s.update_plant_exceeds_license(observed_peak_w))
    }
    fn on_pro_active_change(&self, cb: dvhub_core::ports::ProActiveListener) {
        match global() {
            Some(s) => s.on_pro_active_change(cb),
            None => PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(cb),
        }
    }
}

/// Für `Ctx { license: dvhub_ops::license::view(), .. }` in `serve`.
pub fn view() -> Arc<dyn LicenseView> {
    Arc::new(GlobalLicenseView)
}

/// Port `ConfigSaved`: Node `licenseService.syncProActive()` nach jedem Speichern.
pub struct SyncProOnSave(pub Arc<LicenseService>);

impl dvhub_core::ports::ConfigSaved for SyncProOnSave {
    fn after_save(&self, _changed: &[String], _effective: &Value) {
        self.0.sync_pro_active();
    }
}

/// Dienst `license` (Node `server.js`: `createLicenseService`, `loadStateFromDisk`, `start`; Stopp `close`).
#[derive(Default)]
pub struct LicenseDienst {
    svc: Mutex<Option<Arc<LicenseService>>>,
}

#[async_trait]
impl dvhub_core::Service for LicenseDienst {
    fn name(&self) -> &'static str {
        "license"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let svc = LicenseService::new(
            ctx.clone(),
            Arc::new(HttpLicense(ctx.http.clone())),
            Arc::new(crate::notifications::HttpPoster(ctx.http.clone())),
            LicenseOptions::for_ctx(&ctx),
        );
        svc.load_state_from_disk();
        if let Ok(w) = ctx.state.writer(dvhub_core::state::Slice::LicenseBinding) {
            svc.attach_binding_slice(w);
        }
        install_global(Arc::clone(&svc));
        ctx.ports.config_saved.add("license", Arc::new(SyncProOnSave(Arc::clone(&svc))));
        svc.start();
        if let Some(raw) = std::env::var(crate::license_env::ENV).ok().filter(|k| !normalize_key(k).is_empty()) {
            svc.start_env_key(raw);
        }
        *self.svc.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(svc);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(s) = self.svc.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
            s.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grundfunktionen() {
        assert_eq!(fingerprint("DVHB-XXXX-AAAA"), "AAAA");
        assert_eq!(fingerprint("ab"), "ab");
        assert_eq!(map_code_to_status(Some(&json!("EXPIRED")), false), "expired");
        assert_eq!(map_code_to_status(Some(&json!("EXPIRED")), true), "active");
        assert_eq!(map_code_to_status(Some(&json!("BANNED")), false), "suspended");
        assert_eq!(map_code_to_status(None, false), "invalid");
        assert!(plant_exceeds_license_verdict(28_400.0, 24.0));
        assert!(!plant_exceeds_license_verdict(28_320.0, 24.0));
        assert!(!plant_exceeds_license_verdict(99_999.0, f64::NAN));
        assert_eq!(normalize_key(" key/ab\n cd\u{00a0}.ef "), "key/abcd.ef");
        assert_eq!(finite_cap(Some(&json!("24"))), Some(24.0));
        assert_eq!(finite_cap(Some(&json!(""))), None);
        assert_eq!(finite_cap(Some(&json!(-1))), None);
        assert_eq!(
            base_plants_kwp(&[json!({ "kwp": 10, "baseKwp": null }), json!({ "kwp": 5, "baseKwp": 4 }), json!({ "kwp": -3 })]),
            14.0
        );
        let cfg = json!({ "optimizer": { "gridStorageOnly": true, "inverterMaxPowerW": -30000, "maxDischargeW": 20000 } });
        assert_eq!(system_kwp(&cfg), 20.0);
    }
}
