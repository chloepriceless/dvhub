//! `services/datenspende/index.js` @84694cce + Routen `routes-api.js:5775–5900`: DVhub als Datenspender für das
//! Forschungsprojekt „Datenspende“ (COMSYS, RWTH Aachen) – nur nach ausdrücklicher Einwilligung, ab Werk aus.
//!
//! Einrichtung (Konto/Anmeldung → Haushalt → Client → API-Key, Passwort wird nie gespeichert), Sammeln je Quelle im
//! eingestellten Abstand, Senden gebündelt alle 60–90 s, Warteschlange auf Platte, Nachversand der Bestandsdaten.
//! Sidecar `datenspende.json` (0600) und `datenspende-queue.json` im Datenordner, Format wie Node.
//!
//! Quellen: Scheiben `victron`, `meter`, `gridVoltage`; Geräte, MQTT-Kacheln und Wallbox über [`SourceHooks`]
//! (`serve` setzt sie; ohne Haken fehlen diese Zähler – A-P16-20).

// Fehler sind selten und gehen über Netzwege; ein großer Fehlertyp kostet hier nichts.
#![allow(clippy::result_large_err)]

use crate::datenspende_client::{DsClient, DsError, DsKind, HttpTransport, normalize_client_type, usable_id};
use crate::datenspende_history::{self as hist, HistoryDb, iso_second, round1};
use crate::web::{json_res, parse_body, push_log, push_log_by};
use dvhub_config::js::{num, to_js_string, to_number, truthy, utf16_prefix};
use dvhub_core::Ctx;
use dvhub_core::durable::Flush;
use dvhub_core::http::{AuthClass, PathMatch, Request, Response, RouteDef, handler};
use dvhub_core::state::Slice;
use http::Method;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

pub const SIDECAR_NAME: &str = "datenspende.json";
pub const QUEUE_NAME: &str = "datenspende-queue.json";
pub const DEFAULT_INTERVAL_SEC: f64 = 10.0;
pub const MAX_QUEUED_READINGS: usize = 50_000;
pub const MAX_BATCH_READINGS: usize = 5_000;
pub const BATCH_INTERVAL_MIN_S: f64 = 60.0;
pub const BATCH_INTERVAL_MAX_S: f64 = 90.0;
pub const HEAD_RETRY_BACKOFF_MS: f64 = 30_000.0;
pub const HEAD_BLOCK_TIMEOUT_MS: f64 = 15.0 * 60_000.0;
pub const SOURCE_GROUPS: [&str; 8] = ["grid", "gridVoltage", "pv", "load", "battery", "devices", "mqttTiles", "wallbox"];
pub const CONSENT_SOURCE_GROUPS: [&str; 1] = ["gridVoltage"];
pub const BACKFILL_PAUSE_MS: u64 = 3_000;
pub const BACKFILL_RETRY_MS: u64 = 60_000;
pub const BACKFILL_SLOT_WINDOW_MS: f64 = 7.0 * 24.0 * 3_600_000.0;
pub const BACKFILL_LIVE_WINDOW_MS: f64 = 3_600_000.0;
pub const PROJECT_URL: &str = "https://datenspende.comsys.rwth-aachen.de";

/// Zähler der Gesamtanlage (`SYSTEM_METERS`): Schlüssel, Name, Modell.
pub const SYSTEM_METERS: [(&str, &str, &str); 7] = [
    ("grid", "Netzanschluss", "DVhub Netzanschluss (+Bezug/−Einspeisung)"),
    ("pv", "PV-Erzeugung", "DVhub PV gesamt"),
    ("load", "Hausverbrauch", "DVhub Hausverbrauch"),
    ("battery", "Batterie", "DVhub Batterie (+Laden/−Entladen)"),
    ("gridL1", "Netzspannung L1", "DVhub Netzspannung L1 (V)"),
    ("gridL2", "Netzspannung L2", "DVhub Netzspannung L2 (V)"),
    ("gridL3", "Netzspannung L3", "DVhub Netzspannung L3 (V)"),
];

fn system_meter(key: &str) -> Option<(&'static str, &'static str)> {
    SYSTEM_METERS.iter().find(|m| m.0 == key).map(|m| (m.1, m.2))
}

/// Namen der Einrichtungsschritte (`SETUP_STEP_LABELS`).
pub fn setup_step_label(step: &str) -> Option<&'static str> {
    Some(match step {
        "sign-up" => "Konto anlegen",
        "sign-in" => "Anmelden",
        "households" => "Haushalt anlegen",
        "clients" => "Client anlegen",
        "api-key" => "API-Key erzeugen",
        "api-key-check" => "API-Key prüfen",
        _ => return None,
    })
}

/// Node `sourceEnabled(sources, g)`: Zustimmungs-Quellen nur bei wörtlich `true`, sonst an außer `false`.
pub fn source_enabled(sources: Option<&Value>, g: &str) -> bool {
    let v = sources.filter(|s| s.is_object()).and_then(|s| s.get(g));
    if CONSENT_SOURCE_GROUPS.contains(&g) { v == Some(&Value::Bool(true)) } else { v != Some(&Value::Bool(false)) }
}

/// Darf ein schon gemessener Wert noch hinaus? Nur, solange seine Quelle ausgewählt ist.
pub fn reading_consented(sources: Option<&Value>, key: &str) -> bool {
    let group = match key.split_once(':').map_or(key, |(kind, _)| kind) {
        "gridL1" | "gridL2" | "gridL3" => "gridVoltage",
        "device" => "devices",
        "tile" => "mqttTiles",
        "evcc" => "wallbox",
        other => other,
    };
    source_enabled(sources, group)
}

/// Unter diesem Namen meldet DVhub einen Zähler beim Projekt an. Selbst vergebene Namen bleiben auf der Box: Die Einwilligung sagt
/// „keine Namen“.
fn public_meter_name(key: &str, meters: &Value) -> String {
    if let Some((name, _)) = system_meter(key) {
        return name.to_string();
    }
    let kind = key.split_once(':').map_or(key, |(kind, _)| kind);
    let label = match kind {
        "device" => "Gerät",
        "tile" => "MQTT-Kachel",
        "evcc" => "Ladepunkt",
        "wallbox" => "Wallbox",
        _ => "Zähler",
    };
    let same = |k: &String| k.split_once(':').is_some_and(|(x, _)| x == kind);
    let before = meters.as_object().map_or(0, |m| m.keys().filter(|k| same(k)).count());
    format!("{label} {}", before + 1)
}

/// Node `enabledSources(sources)`.
pub fn enabled_sources(sources: Option<&Value>) -> Value {
    Value::Object(SOURCE_GROUPS.iter().map(|g| ((*g).to_string(), Value::Bool(source_enabled(sources, g)))).collect())
}

/// Node `redactSecrets(text, secrets)`: jedes Geheimnis ab 4 Zeichen → `***`.
pub fn redact_secrets(text: &str, secrets: &[Option<String>]) -> String {
    let mut out = text.to_string();
    for s in secrets.iter().flatten() {
        if s.encode_utf16().count() >= 4 {
            out = out.split(s.as_str()).collect::<Vec<_>>().join("***");
        }
    }
    out
}

/// Node `tagSetupError(e, step, secrets)`.
pub fn tag_setup_error(mut e: DsError, step: &str, secrets: &[Option<String>]) -> DsError {
    if e.step.is_none() {
        e.step = Some(step.into());
    }
    e.message = redact_secrets(&e.message, secrets);
    if let Some(m) = e.server_message.take() {
        e.server_message = Some(redact_secrets(&m, secrets));
    }
    e
}

/// Node `num(v)`: nur echte, endliche Zahlen.
fn jnum(v: Option<&Value>) -> Option<f64> {
    v.and_then(Value::as_f64).filter(|x| x.is_finite())
}

/// Wallbox-Sicht (Node `ctx.mainWallbox` bzw. `ctx.evccIntegration`).
#[derive(Debug, Clone, Default)]
pub struct WallboxView {
    /// Direkt angebundene Box (ein Ladepunkt), sonst evcc.
    pub direct: bool,
    /// `wallbox.type()`.
    pub kind: String,
    /// `wallbox.label()`.
    pub label: String,
    pub loadpoints: Vec<Value>,
}

type ListFn = Arc<dyn Fn() -> Vec<Value> + Send + Sync>;
type WallboxFn = Arc<dyn Fn() -> Option<WallboxView> + Send + Sync>;

/// Quellen außerhalb der Scheiben (Node `ctx.deviceService`, `ctx.familyMqttTiles`, `ctx.mainWallbox`).
#[derive(Clone, Default)]
pub struct SourceHooks {
    /// `deviceService.getDevices()`: `{ id, name, online, powerW, energyTodayWh }`.
    pub devices: Option<ListFn>,
    /// `familyMqttTiles.getTiles()`: `{ id, label, online, value, unit }`.
    pub tiles: Option<ListFn>,
    pub wallbox: Option<WallboxFn>,
}

static HOOKS: RwLock<Option<SourceHooks>> = RwLock::new(None);

/// `serve`: Quellen anmelden.
pub fn set_source_hooks(h: SourceHooks) {
    *HOOKS.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(h);
}

fn global_hooks() -> SourceHooks {
    HOOKS.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone().unwrap_or_default()
}

/// Laufzeit-Werte wie Node `getCachedRuntimeStatusPayload()`: `{ victron: {...,gridVoltage}, meter }`.
pub fn status_payload(ctx: &Ctx) -> Value {
    let mut v = (*ctx.state.get(Slice::Victron)).clone();
    if !v.is_object() {
        v = json!({});
    }
    let gv = (*ctx.state.get(Slice::GridVoltage)).clone();
    if gv.is_object()
        && let Some(m) = v.as_object_mut()
    {
        m.insert("gridVoltage".into(), gv);
    }
    json!({ "victron": v, "meter": *ctx.state.get(Slice::Meter) })
}

fn src(key: &str, name: &str, vendor: &str, model: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("key".into(), json!(key));
    m.insert("name".into(), json!(name));
    m.insert("vendor".into(), json!(vendor));
    m.insert("model".into(), json!(model));
    m
}

/// Node `collectSources(ctx, cfg, nowMs)` – aktuelle Werte aller Quellen, rein lesend.
pub fn collect_sources(payload: &Value, cfg: &Value, now_ms: i64, hooks: &SourceHooks) -> Vec<Value> {
    let v = payload.get("victron").filter(|x| x.is_object()).cloned().unwrap_or_else(|| json!({}));
    let ds_sources = cfg.get("datenspende").and_then(|d| d.get("sources"));
    let on = |g: &str| source_enabled(ds_sources, g);
    let vendor = if truthy(cfg.get("manufacturer")) { to_js_string(cfg.get("manufacturer")) } else { "DVhub".into() };
    let mut out: Vec<Value> = Vec::new();
    let sys = |key: &str, field: &str, val: f64| {
        let (name, model) = system_meter(key).unwrap_or(("", ""));
        let mut m = src(key, name, &vendor, model);
        m.insert(field.into(), num(round1(val)));
        m
    };
    if on("grid") {
        let mut power = match (jnum(v.get("gridImportW")), jnum(v.get("gridExportW"))) {
            (Some(i), Some(e)) => Some(i - e),
            _ => None,
        };
        if power.is_none()
            && let Some(total) = jnum(payload.get("meter").and_then(|m| m.get("grid_total_w")))
        {
            power = Some(if cfg.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import") { total } else { -total });
        }
        if let Some(p) = power {
            out.push(Value::Object(sys("grid", "power", p)));
        }
    }
    if on("gridVoltage")
        && let Ok(gv) = crate::ortsnetz::fresh_grid_voltage(v.get("gridVoltage").unwrap_or(&Value::Null), now_ms)
    {
        let updated = to_number(gv.get("updatedAt"));
        for (key, phase) in [("gridL1", "l1"), ("gridL2", "l2"), ("gridL3", "l3")] {
            let pa = to_number(gv.get("phaseAt").and_then(|p| p.get(phase)));
            let at = if pa > 0.0 { pa } else { updated };
            if let Some(val) = jnum(gv.get(phase)).filter(|x| *x > 0.0) {
                let mut m = sys(key, "voltage", val);
                m.insert("measuredAt".into(), num(at));
                out.push(Value::Object(m));
            }
        }
    }
    for (key, field, g) in [("pv", "pvTotalW", "pv"), ("load", "selfConsumptionW", "load"), ("battery", "batteryPowerW", "battery")] {
        if on(g)
            && let Some(x) = jnum(v.get(field))
        {
            out.push(Value::Object(sys(key, "power", x)));
        }
    }
    if on("devices")
        && let Some(f) = &hooks.devices
    {
        let cfg_devices: Vec<Value> = cfg.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
        for d in f() {
            if !d.is_object() || !truthy(d.get("online")) {
                continue;
            }
            let Some(p) = jnum(d.get("powerW")) else { continue };
            let id = to_js_string(d.get("id"));
            // `new Map(devices.map((d) => [String(d?.id), d]))` – der letzte gewinnt.
            let adapter = cfg_devices
                .iter()
                .rev()
                .find(|c| to_js_string(c.get("id")) == id)
                .and_then(|c| c.get("adapter"))
                .filter(|a| truthy(Some(a)))
                .map(|a| to_js_string(Some(a)))
                .unwrap_or_default();
            let shelly = adapter == "shelly-http";
            let name = if truthy(d.get("name")) { to_js_string(d.get("name")) } else { id.clone() };
            let model = if adapter.is_empty() { "DVhub-Gerät".to_string() } else { adapter.clone() };
            let mut m = src(&format!("device:{id}"), &name, if shelly { "Shelly" } else { "MQTT" }, &model);
            m.insert("power".into(), num(round1(p)));
            if shelly && let Some(e) = jnum(d.get("energyTodayWh")) {
                m.insert("energy".into(), num(dvhub_types::js::math_round(e) / 1000.0));
            }
            out.push(Value::Object(m));
        }
    }
    if on("mqttTiles")
        && let Some(f) = &hooks.tiles
    {
        for t in f() {
            if !t.is_object() || !truthy(t.get("online")) {
                continue;
            }
            let unit_raw = if truthy(t.get("unit")) { to_js_string(t.get("unit")) } else { String::new() };
            let unit = dvhub_config::js::trim(&unit_raw);
            match t.get("value") {
                None | Some(Value::Null) => continue,
                Some(Value::String(s)) if dvhub_config::js::trim(s).is_empty() => continue,
                _ => {}
            }
            let val = to_number(t.get("value"));
            if !val.is_finite() || !(unit == "W" || unit == "kW") {
                continue;
            }
            let id = to_js_string(t.get("id"));
            let label = if truthy(t.get("label")) { to_js_string(t.get("label")) } else { id.clone() };
            let mut m = src(&format!("tile:{id}"), &label, "MQTT", "MQTT-Kachel");
            m.insert("power".into(), num(round1(if unit == "kW" { val * 1000.0 } else { val })));
            out.push(Value::Object(m));
        }
    }
    if on("wallbox")
        && let Some(wb) = hooks.wallbox.as_ref().and_then(|f| f())
    {
        for lp in &wb.loadpoints {
            if !lp.is_object() {
                continue;
            }
            let Some(p) = jnum(lp.get("chargePowerW")) else { continue };
            let title = truthy(lp.get("title")).then(|| to_js_string(lp.get("title")));
            let mut m = if wb.direct {
                src(&format!("wallbox:{}", wb.kind), &title.unwrap_or_else(|| wb.label.clone()), &wb.label, "Wallbox-Ladeleistung")
            } else {
                let id = to_js_string(lp.get("id"));
                src(&format!("evcc:{id}"), &title.unwrap_or_else(|| format!("Ladepunkt {id}")), "evcc", "Wallbox-Ladeleistung")
            };
            m.insert("power".into(), num(round1(p)));
            out.push(Value::Object(m));
        }
    }
    out
}

/// Warteschlange (Node `queue`); Einträge tragen eine interne Kennung statt der JS-Objekt-Identität.
#[derive(Debug, Clone, Default)]
struct Queue {
    readings: Vec<(u64, Value)>,
    client_id: Value,
    head_blocked_since: Value,
    last_fail_at: Value,
    last_flush_at: Value,
    last_sample_at: Value,
    last_error: Value,
}

impl Queue {
    fn to_json(&self) -> Value {
        json!({
            "readings": self.readings.iter().map(|r| r.1.clone()).collect::<Vec<_>>(),
            "clientId": self.client_id, "headBlockedSince": self.head_blocked_since, "lastFailAt": self.last_fail_at,
            "lastFlushAt": self.last_flush_at, "lastSampleAt": self.last_sample_at, "lastError": self.last_error,
        })
    }
}

fn or_null(v: Option<&Value>) -> Value {
    if truthy(v) { v.cloned().unwrap_or(Value::Null) } else { Value::Null }
}

#[derive(Default)]
struct Inner {
    queue: Option<Queue>,
    seq: u64,
    meta_by_key: HashMap<String, Value>,
    last_measured_at: HashMap<String, String>,
    link_gen: u64,
    /// Wie oft die Spende getrennt wurde. Wer die Kopplungsdatei schreibt, merkt sich den Wert vor dem Lesen und trägt nur ein, wenn er
    /// noch stimmt ([`Datenspende::write_sidecar`]).
    unlinked: u64,
}

enum FlushErr {
    LinkChanged,
    Ds(DsError),
}

/// Schreibfehler der Kopplungsdatei als Fehler des Versands/der Einrichtung.
fn sidecar_write_err(e: std::io::Error) -> FlushErr {
    FlushErr::Ds(DsError::new(DsKind::Other, format!("Kopplungsdatei nicht gespeichert: {e}"), "sidecar_write_failed", 0))
}

impl FlushErr {
    fn into_ds(self) -> DsError {
        match self {
            Self::Ds(e) => e,
            Self::LinkChanged => DsError::request("Verknüpfung geändert", "link_changed"),
        }
    }
}

impl From<DsError> for FlushErr {
    fn from(e: DsError) -> Self {
        Self::Ds(e)
    }
}

/// Wahl des Bestandsdaten-Lesers.
enum HistoryChoice {
    /// [`hist::history_db`] (gesetzter Leser, sonst `ctx.db`).
    Auto,
    Fixed(Option<Arc<dyn HistoryDb>>),
}

/// Node `createDatenspende(ctx, deps)`.
pub struct Datenspende {
    ctx: Ctx,
    client: DsClient,
    hooks: RwLock<Option<SourceHooks>>,
    history: RwLock<HistoryChoice>,
    random: Box<dyn Fn() -> f64 + Send + Sync>,
    /// `false` in Tests (Node `deps.sleep` ohne Warten).
    sleep: bool,
    st: Mutex<Inner>,
    flush_lock: tokio::sync::Mutex<()>,
    backfill_lock: tokio::sync::Mutex<()>,
    /// Lesen-Ändern-Schreiben der Kopplungsdatei nur einzeln (Node läuft synchron).
    sidecar_lock: Mutex<()>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    dvhub_core::disk::lock(m)
}

fn pseudo_random() -> f64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    f64::from(n % 1_000_000) / 1_000_000.0
}

impl Datenspende {
    /// Echter Betrieb: Client über `ctx.http` (Basis `DV_DATENSPENDE_URL` oder der Projekt-Server).
    pub fn new(ctx: Ctx) -> Arc<Self> {
        let env = std::env::var("DV_DATENSPENDE_URL").ok().filter(|s| !s.is_empty());
        let t = Arc::new(HttpTransport { http: ctx.http.clone(), lan: env.is_some() });
        let client = DsClient::new(env.as_deref().unwrap_or(crate::datenspende_client::DATENSPENDE_BASE_URL), t);
        Self::with_client(ctx, client, Box::new(pseudo_random), true)
    }

    pub fn with_client(ctx: Ctx, client: DsClient, random: Box<dyn Fn() -> f64 + Send + Sync>, sleep: bool) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            client,
            hooks: RwLock::new(None),
            history: RwLock::new(HistoryChoice::Auto),
            random,
            sleep,
            st: Mutex::new(Inner::default()),
            flush_lock: tokio::sync::Mutex::new(()),
            backfill_lock: tokio::sync::Mutex::new(()),
            sidecar_lock: Mutex::new(()),
            task: Mutex::new(None),
        })
    }

    /// Quellen nur für diese Instanz (Tests); sonst die mit [`set_source_hooks`] gesetzten.
    pub fn set_hooks(&self, h: SourceHooks) {
        *self.hooks.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(h);
    }

    /// Bestandsdaten-Leser fest setzen (`None` = keine Datenbank).
    pub fn set_history(&self, h: Option<Arc<dyn HistoryDb>>) {
        *self.history.write().unwrap_or_else(std::sync::PoisonError::into_inner) = HistoryChoice::Fixed(h);
    }

    fn hooks(&self) -> SourceHooks {
        self.hooks.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone().unwrap_or_else(global_hooks)
    }

    fn history_db(&self) -> Option<Arc<dyn HistoryDb>> {
        match &*self.history.read().unwrap_or_else(std::sync::PoisonError::into_inner) {
            HistoryChoice::Auto => hist::history_db(&self.ctx),
            HistoryChoice::Fixed(h) => h.clone(),
        }
    }

    fn now(&self) -> i64 {
        self.ctx.clock.now_ms()
    }

    fn cfg(&self) -> dvhub_core::SharedConfig {
        self.ctx.config.effective()
    }

    fn log(&self, event: &str, details: Value) {
        push_log(&self.ctx, event, details);
    }

    fn data_dir(&self) -> PathBuf {
        std::env::var_os("DV_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| self.ctx.paths.data_dir.clone())
    }

    fn read_json(&self, name: &str) -> Option<Value> {
        serde_json::from_slice(&dvhub_core::durable::read(&self.data_dir().join(name)).ok()?).ok()
    }

    /// Sidecar, wenn verknüpft (`apiKey` und `clientId` gesetzt).
    fn load_sidecar(&self) -> Option<Value> {
        self.read_json(SIDECAR_NAME).filter(|s| truthy(s.get("apiKey")) && truthy(s.get("clientId")))
    }

    /// Unter `sidecar_lock`. Einmal je Kopplung bzw. Schritt des Nachversands; mit fsync, sonst wäre die Kopplung nach einem Stromausfall weg.
    ///
    /// „Trennen“ wartet nicht auf `sidecar_lock` (dieses Schreiben kann Sekunden dauern) und kann darum nach dem Lesen kommen.
    /// `unlinked` ist der Zähler von vor dem Lesen: Eingetragen wird nur, wenn seither nicht getrennt wurde (sonst `Ok(false)`), und
    /// zwar unter der Zustandssperre, unter der auch „Trennen“ zählt und löscht. Das Löschen ist damit entweder schon geschehen, dann
    /// wird nichts eingetragen, oder es ist der jüngere Stand und gilt (R3-1-7).
    fn write_sidecar(&self, sc: &Value, unlinked: u64) -> std::io::Result<bool> {
        dvhub_core::durable::replace_under(&self.data_dir().join(SIDECAR_NAME), sc.to_string().into_bytes(), true, Flush::File, || {
            let st = lock(&self.st);
            (st.unlinked == unlinked).then_some(st)
        })
    }

    /// Schreibt eine neue Kopplung und meldet den Fehler weiter (Node `saveSidecar` wirft). `false` = inzwischen getrennt.
    fn save_sidecar(&self, sc: &Value, unlinked: u64) -> std::io::Result<bool> {
        let _g = lock(&self.sidecar_lock);
        self.write_sidecar(sc, unlinked)
    }

    fn same_link(a: Option<&Value>, b: Option<&Value>) -> bool {
        match (a, b) {
            (Some(a), Some(b)) => a.get("clientId") == b.get("clientId") && a.get("apiKey") == b.get("apiKey"),
            _ => false,
        }
    }

    /// Node `commitSidecar(expected, mutate)`: nur auf denselben, frisch gelesenen Zugang anwenden.
    fn commit_sidecar(&self, expected: &Value, mutate: impl FnOnce(&mut Map<String, Value>)) -> bool {
        match self.commit_sidecar_io(expected, mutate) {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("datenspende: Sidecar nicht geschrieben: {e}");
                false
            }
        }
    }

    /// Wie [`Self::commit_sidecar`], ein Schreibfehler kommt als `Err` heraus.
    fn commit_sidecar_io(&self, expected: &Value, mutate: impl FnOnce(&mut Map<String, Value>)) -> std::io::Result<bool> {
        let _g = lock(&self.sidecar_lock);
        let unlinked = lock(&self.st).unlinked;
        let Some(mut fresh) = self.load_sidecar() else { return Ok(false) };
        if !Self::same_link(Some(&fresh), Some(expected)) {
            return Ok(false);
        }
        if let Some(m) = fresh.as_object_mut() {
            mutate(m);
        }
        self.write_sidecar(&fresh, unlinked)
    }

    /// Node `settings()`.
    pub fn settings(&self) -> Value {
        let cfg = self.cfg();
        let ds = cfg.get("datenspende").cloned().unwrap_or(Value::Null);
        let iv = to_number(ds.get("intervalSec"));
        let iv = if iv.is_finite() { dvhub_types::js::math_round(iv).clamp(5.0, 300.0) } else { DEFAULT_INTERVAL_SEC };
        json!({
            "enabled": ds.get("enabled") == Some(&Value::Bool(true)),
            "intervalSec": num(iv),
            "clientType": normalize_client_type(ds.get("clientType")),
        })
    }

    fn enabled(&self) -> bool {
        self.settings()["enabled"] == true
    }

    // ── Warteschlange ────────────────────────────────────────────────────────

    fn ensure_queue(&self, st: &mut Inner) {
        if st.queue.is_none() {
            let saved = self.read_json(QUEUE_NAME).unwrap_or(Value::Null);
            let mut q = Queue {
                client_id: or_null(saved.get("clientId")),
                head_blocked_since: or_null(saved.get("headBlockedSince")),
                last_fail_at: or_null(saved.get("lastFailAt")),
                last_flush_at: or_null(saved.get("lastFlushAt")),
                last_sample_at: or_null(saved.get("lastSampleAt")),
                last_error: or_null(saved.get("lastError")),
                ..Default::default()
            };
            for r in saved.get("readings").and_then(Value::as_array).cloned().unwrap_or_default() {
                st.seq += 1;
                q.readings.push((st.seq, r));
            }
            st.queue = Some(q);
        }
    }

    fn with_queue<R>(&self, f: impl FnOnce(&mut Queue, &mut u64) -> R) -> R {
        let mut st = lock(&self.st);
        self.ensure_queue(&mut st);
        let Inner { queue, seq, .. } = &mut *st;
        f(queue.as_mut().expect("eben geladen"), seq)
    }

    fn persist_queue(&self) {
        let j = self.with_queue(|q, _| q.to_json());
        // Alle 60–90 s, nur vormerken. Ohne fsync: verloren gingen höchstens Messwerte der letzten Minuten.
        let ctx = self.ctx.clone();
        dvhub_core::durable::later(&self.data_dir().join(QUEUE_NAME), Some(j.to_string().into_bytes()), false, Flush::Skip, move |e| {
            push_log(&ctx, "datenspende_queue_write_error", json!({ "error": e }));
        });
    }

    fn clear_queue(&self) {
        lock(&self.st).queue = Some(Queue::default());
        dvhub_core::durable::later(&self.data_dir().join(QUEUE_NAME), None, false, Flush::Skip, |_| ());
    }

    /// Node `syncWithLink(sc)`: Warteschlange gehört zu genau einer Verknüpfung.
    fn sync_with_link(&self, sc: Option<&Value>) -> bool {
        let (has, cid) = self.with_queue(|q, _| (!q.readings.is_empty() || truthy(Some(&q.client_id)), q.client_id.clone()));
        let Some(sc) = sc else {
            if has {
                self.clear_queue();
            }
            return false;
        };
        let sc_cid = sc.get("clientId").cloned().unwrap_or(Value::Null);
        if truthy(Some(&cid)) && cid != sc_cid {
            self.clear_queue();
        }
        self.with_queue(|q, _| q.client_id = sc_cid);
        true
    }

    // ── Sammeln ──────────────────────────────────────────────────────────────

    /// Node `sample()`.
    pub fn sample(&self) -> Value {
        let sc = self.load_sidecar();
        if !self.sync_with_link(sc.as_ref()) {
            return json!({ "skipped": "not_linked" });
        }
        if !self.enabled() {
            let had = self.with_queue(|q, _| {
                let h = !q.readings.is_empty();
                q.readings.clear();
                h
            });
            if had {
                self.persist_queue();
            }
            return json!({ "skipped": "disabled" });
        }
        let t = self.now();
        let ts = iso_second(t as f64);
        let sources = collect_sources(&status_payload(&self.ctx), &self.cfg(), t, &self.hooks());
        let dropped = {
            let mut st = lock(&self.st);
            self.ensure_queue(&mut st);
            for s in &sources {
                let key = to_js_string(s.get("key"));
                let mut stamp = ts.clone();
                if let Some(at) = s.get("measuredAt") {
                    stamp = iso_second(to_number(Some(at)));
                    if st.last_measured_at.get(&key) == Some(&stamp) {
                        continue;
                    }
                    st.last_measured_at.insert(key.clone(), stamp.clone());
                }
                let mut r = Map::new();
                r.insert("key".into(), json!(key));
                r.insert("timestamp".into(), json!(stamp));
                for f in ["power", "energy", "voltage"] {
                    if let Some(v) = s.get(f) {
                        r.insert(f.into(), v.clone());
                    }
                }
                st.seq += 1;
                let id = st.seq;
                st.queue.as_mut().expect("geladen").readings.push((id, Value::Object(r)));
                st.meta_by_key.insert(key, json!({ "name": s.get("name"), "vendor": s.get("vendor"), "model": s.get("model") }));
            }
            let q = st.queue.as_mut().expect("geladen");
            let mut dropped = 0;
            if q.readings.len() > MAX_QUEUED_READINGS {
                dropped = q.readings.len() - MAX_QUEUED_READINGS;
                q.readings.drain(..dropped);
            }
            q.last_sample_at = json!(crate::jsdate::iso(t));
            dropped
        };
        if dropped > 0 {
            self.log("datenspende_queue_overflow", json!({ "dropped": dropped }));
        }
        json!({ "ok": true, "sampled": sources.len() })
    }

    /// Node `metaFor(key)`.
    fn meta_for(&self, key: &str) -> Value {
        if let Some(m) = lock(&self.st).meta_by_key.get(key) {
            return m.clone();
        }
        let cfg = self.cfg();
        let vendor = if truthy(cfg.get("manufacturer")) { to_js_string(cfg.get("manufacturer")) } else { "DVhub".into() };
        if let Some((name, model)) = system_meter(key) {
            return json!({ "name": name, "model": model, "vendor": vendor });
        }
        if let Some(id) = key.strip_prefix("tile:") {
            let tiles = self.hooks().tiles.map(|f| f()).unwrap_or_default();
            let label = tiles.iter().find(|t| to_js_string(t.get("id")) == id).and_then(|t| t.get("label")).filter(|l| truthy(Some(l)));
            return json!({ "name": label.map_or_else(|| id.to_string(), |l| to_js_string(Some(l))), "vendor": "MQTT", "model": "MQTT-Kachel" });
        }
        json!({ "name": key, "vendor": "DVhub", "model": "DVhub" })
    }

    // ── Senden ───────────────────────────────────────────────────────────────

    /// Node `flush()` (läuft nie doppelt).
    pub async fn flush(&self) -> Value {
        let _g = self.flush_lock.lock().await;
        self.do_flush().await
    }

    fn meter_id(sc: &Value, key: &str) -> Option<Value> {
        sc.get("meters").and_then(|m| m.get(key)).and_then(|m| m.get("id")).filter(|id| truthy(Some(id))).cloned()
    }

    /// Node `ensureMeters(sc, keys)`.
    async fn ensure_meters(&self, sc: &mut Value, keys: &[String]) -> Result<(), FlushErr> {
        if !sc.get("meters").is_some_and(Value::is_object) {
            sc["meters"] = json!({});
        }
        let mut changed = false;
        let api_key = to_js_string(sc.get("apiKey"));
        let client_id = sc.get("clientId").cloned().unwrap_or(Value::Null);
        for key in keys {
            if Self::meter_id(sc, key).is_some() {
                continue;
            }
            let meta = self.meta_for(key);
            let mut public = meta.clone();
            public["name"] = json!(public_meter_name(key, &sc["meters"]));
            let r = match self.client.register_meter(&api_key, &client_id, &public).await {
                Ok(id) if truthy(Some(&id)) => Ok(id),
                Ok(_) => Err(DsError::request("Keine meterId in der Antwort", "missing_meter_id")),
                Err(e) => Err(e),
            };
            match r {
                Ok(id) => {
                    sc["meters"][key.as_str()] =
                        json!({ "id": id, "name": meta.get("name"), "registeredAt": crate::jsdate::iso(self.now()) });
                    changed = true;
                    self.log("datenspende_meter_registered", json!({ "key": key, "name": meta.get("name") }));
                }
                Err(e) if e.kind == DsKind::Request => {
                    self.with_queue(|q, _| q.readings.retain(|r| r.1.get("key").and_then(Value::as_str) != Some(key)));
                    self.log("datenspende_meter_rejected", json!({ "key": key, "error": e.message }));
                }
                Err(e) => return Err(e.into()),
            }
        }
        if changed {
            let meters = sc["meters"].as_object().cloned().unwrap_or_default();
            let ok = self
                .commit_sidecar_io(sc, |f| {
                    let mut m = f.get("meters").and_then(Value::as_object).cloned().unwrap_or_default();
                    m.extend(meters);
                    f.insert("meters".into(), Value::Object(m));
                })
                .map_err(sidecar_write_err)?;
            if !ok {
                return Err(FlushErr::LinkChanged);
            }
        }
        Ok(())
    }

    fn drop_unconsented(&self) -> bool {
        let cfg = self.cfg();
        let src = cfg.get("datenspende").and_then(|d| d.get("sources")).cloned();
        let changed = self.with_queue(|q, _| {
            let n = q.readings.len();
            q.readings.retain(|r| reading_consented(src.as_ref(), r.1.get("key").and_then(Value::as_str).unwrap_or("")));
            q.readings.len() != n
        });
        if changed {
            self.persist_queue();
        }
        changed
    }

    fn head(&self, sc: &Value) -> Vec<(u64, Value)> {
        self.with_queue(|q, _| {
            q.readings
                .iter()
                .filter(|r| Self::meter_id(sc, r.1.get("key").and_then(Value::as_str).unwrap_or("")).is_some())
                .take(MAX_BATCH_READINGS)
                .cloned()
                .collect()
        })
    }

    fn drop_ids(&self, ids: &[u64]) {
        let set: std::collections::HashSet<u64> = ids.iter().copied().collect();
        self.with_queue(|q, _| q.readings.retain(|r| !set.contains(&r.0)));
    }

    async fn do_flush(&self) -> Value {
        let sc = self.load_sidecar();
        if !self.sync_with_link(sc.as_ref()) {
            return json!({ "skipped": "not_linked" });
        }
        let Some(mut sc) = sc else { return json!({ "skipped": "not_linked" }) };
        if !self.enabled() {
            return json!({ "skipped": "disabled" });
        }
        if self.with_queue(|q, _| q.readings.is_empty()) {
            return json!({ "ok": true, "sent": 0 });
        }
        let t = self.now();
        let last_fail = self.with_queue(|q, _| q.last_fail_at.clone());
        if truthy(Some(&last_fail))
            && let Some(lf) = last_fail.as_str().and_then(crate::jsdate::date_parse)
            && ((t - lf) as f64) < HEAD_RETRY_BACKOFF_MS
        {
            return json!({ "skipped": "backoff" });
        }
        self.drop_unconsented();
        if self.with_queue(|q, _| q.readings.is_empty()) {
            return json!({ "ok": true, "sent": 0 });
        }
        // Während des Versands kommen neue Messwerte dazu: ein abgelehntes Paket verwirft nur, was vorher schon da war.
        let last = self.with_queue(|q, _| q.readings.iter().map(|r| r.0).max().unwrap_or(0));
        let sent = |sc: &Value| -> Vec<u64> { self.head(sc).iter().map(|r| r.0).filter(|id| *id <= last).collect() };
        match self.flush_inner(&mut sc, t).await {
            Ok(v) => v,
            Err(FlushErr::LinkChanged) => {
                self.sync_with_link(self.load_sidecar().as_ref());
                json!({ "ok": false, "aborted": "link_changed" })
            }
            Err(FlushErr::Ds(e)) => {
                let msg = utf16_prefix(&e.message, 200);
                self.with_queue(|q, _| {
                    q.last_error = json!(msg);
                    q.last_fail_at = json!(crate::jsdate::iso(t));
                });
                match e.kind {
                    DsKind::Request | DsKind::Duplicate => {
                        let ids = sent(&sc);
                        self.drop_ids(&ids);
                        self.with_queue(|q, _| q.last_fail_at = Value::Null);
                    }
                    DsKind::Server => {
                        let since = self.with_queue(|q, _| {
                            if !truthy(Some(&q.head_blocked_since)) {
                                q.head_blocked_since = json!(crate::jsdate::iso(t));
                            }
                            q.head_blocked_since.clone()
                        });
                        let s = since.as_str().and_then(crate::jsdate::date_parse);
                        if s.is_some_and(|s| (t - s) as f64 > HEAD_BLOCK_TIMEOUT_MS) {
                            let ids = sent(&sc);
                            self.drop_ids(&ids);
                            self.with_queue(|q, _| q.head_blocked_since = Value::Null);
                            self.log("datenspende_batch_dropped", json!({ "reason": "server_error_timeout", "error": msg }));
                        }
                    }
                    DsKind::Auth => self.log("datenspende_auth_error", json!({ "error": msg })),
                    _ => {}
                }
                self.persist_queue();
                self.log("datenspende_flush_error", json!({ "error": msg, "kind": e.name() }));
                json!({ "ok": false, "error": msg, "kind": e.name() })
            }
        }
    }

    async fn flush_inner(&self, sc: &mut Value, t: i64) -> Result<Value, FlushErr> {
        let mut keys: Vec<String> = Vec::new();
        for k in self.with_queue(|q, _| q.readings.iter().map(|r| to_js_string(r.1.get("key"))).collect::<Vec<_>>()) {
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        self.ensure_meters(sc, &keys).await?;
        if !Self::same_link(self.load_sidecar().as_ref(), Some(sc)) {
            return Err(FlushErr::LinkChanged);
        }
        if !self.enabled() {
            self.with_queue(|q, _| q.readings.clear());
            self.persist_queue();
            return Ok(json!({ "skipped": "disabled" }));
        }
        self.drop_unconsented();
        let batch = self.head(sc);
        if batch.is_empty() {
            return Ok(json!({ "ok": true, "sent": 0 }));
        }
        let wire: Vec<Value> = batch
            .iter()
            .map(|(_, r)| {
                let key = r.get("key").and_then(Value::as_str).unwrap_or("");
                let mut w = Map::new();
                w.insert("meter_id".into(), Self::meter_id(sc, key).unwrap_or(Value::Null));
                w.insert("timestamp".into(), r.get("timestamp").cloned().unwrap_or(Value::Null));
                for f in ["power", "energy", "voltage"] {
                    if let Some(v) = r.get(f) {
                        w.insert(f.into(), v.clone());
                    }
                }
                Value::Object(w)
            })
            .collect();
        let (accepted, unknown) =
            self.client.submit_batch(&to_js_string(sc.get("apiKey")), sc.get("clientId").unwrap_or(&Value::Null), &wire).await?;
        self.drop_ids(&batch.iter().map(|r| r.0).collect::<Vec<_>>());
        if !unknown.is_empty() {
            let gone: Vec<String> = sc["meters"]
                .as_object()
                .map(|m| m.iter().filter(|(_, v)| v.get("id").is_some_and(|id| unknown.contains(id))).map(|(k, _)| k.clone()).collect())
                .unwrap_or_default();
            if let Some(m) = sc["meters"].as_object_mut() {
                for k in &gone {
                    m.remove(k);
                }
            }
            self.with_queue(|q, _| q.readings.retain(|r| !gone.iter().any(|k| r.1.get("key").and_then(Value::as_str) == Some(k))));
            self.log("datenspende_unknown_meters", json!({ "keys": gone }));
        }
        let meters = sc["meters"].clone();
        if !self
            .commit_sidecar_io(sc, |f| {
                f.insert("meters".into(), meters);
                let d = to_number(f.get("donated"));
                f.insert("donated".into(), num(if d.is_finite() && d != 0.0 { d } else { 0.0 } + accepted));
            })
            .map_err(sidecar_write_err)?
        {
            return Err(FlushErr::LinkChanged);
        }
        self.with_queue(|q, _| {
            q.head_blocked_since = Value::Null;
            q.last_fail_at = Value::Null;
            q.last_error = Value::Null;
            q.last_flush_at = json!(crate::jsdate::iso(t));
        });
        self.persist_queue();
        Ok(json!({ "ok": true, "sent": batch.len(), "accepted": num(accepted) }))
    }

    // ── Einrichtung ──────────────────────────────────────────────────────────

    /// Node `cancelPendingLink()`.
    pub fn cancel_pending_link(&self) {
        lock(&self.st).link_gen += 1;
    }

    /// Neue Einrichtung beginnen: ihre Nummer und der Zähler der Trennungen von jetzt.
    fn next_gen(&self) -> (u64, u64) {
        let mut st = lock(&self.st);
        st.link_gen += 1;
        (st.link_gen, st.unlinked)
    }

    fn gen_is(&self, g: u64) -> bool {
        lock(&self.st).link_gen == g
    }

    fn link_cancelled() -> DsError {
        DsError::request("Einrichtung abgebrochen (Spende inzwischen beendet)", "link_cancelled")
    }

    /// Node `link({ mode, username, password, email, secret, consent, household })`.
    pub async fn link(&self, a: &LinkArgs) -> Result<Value, DsError> {
        if !a.consent {
            return Err(DsError::auth("Ohne Einwilligung keine Teilnahme", "consent_required"));
        }
        let (g, unlinked) = self.next_gen();
        let user = dvhub_config::js::trim(&a.username).to_string();
        if user.is_empty() || a.password.is_empty() {
            return Err(DsError::request("Benutzername und Passwort nötig", "missing_fields"));
        }
        let mut secrets = vec![Some(a.password.clone()), a.secret.clone()];
        let signin = a.mode == "signin";
        let auth_step = if signin { "sign-in" } else { "sign-up" };
        let auth = if signin {
            self.client.sign_in(&user, &a.password).await
        } else {
            self.client.sign_up(&user, &a.password, a.email.as_deref(), a.secret.as_deref(), true).await
        }
        .map_err(|e| tag_setup_error(e, auth_step, &secrets))?;
        let token = auth.token_str();
        secrets.push(Some(token.clone()));
        let creds = self.link_steps(&auth, &a.household, &secrets).await;
        // Web-Sitzung sofort beenden (auch nach einem Fehler).
        let _ = self.client.sign_out(&token).await;
        let (api_key, client_id, household_id) = creds?;
        if !self.gen_is(g) {
            return Err(Self::link_cancelled());
        }
        let at = crate::jsdate::iso(self.now());
        self.clear_queue();
        let sc = json!({
            "apiKey": api_key, "clientId": client_id, "householdId": household_id, "userId": auth.user_id, "username": user,
            "linkedAt": at, "consentAt": at, "meters": {}, "donated": 0,
        });
        if !self.save_sidecar(&sc, unlinked).map_err(|e| sidecar_write_err(e).into_ds())? {
            return Err(Self::link_cancelled());
        }
        self.log("datenspende_linked", json!({ "clientId": client_id, "mode": if signin { "signin" } else { "signup" } }));
        Ok(self.status())
    }

    async fn link_steps(
        &self,
        auth: &crate::datenspende_client::Session,
        household: &Value,
        secrets: &[Option<String>],
    ) -> Result<(String, Value, Value), DsError> {
        let token = auth.token_str();
        let inh = to_number(household.get("numberInhabitants"));
        let mut h = Map::new();
        h.insert("userId".into(), auth.user_id.clone());
        let name = if truthy(household.get("name")) { to_js_string(household.get("name")) } else { "DVhub-Haushalt".into() };
        let name = utf16_prefix(&name, 80);
        if !name.is_empty() {
            h.insert("name".into(), json!(name));
        }
        if inh.is_finite() && inh.fract() == 0.0 && inh > 0.0 {
            h.insert("numberInhabitants".into(), num(inh));
        }
        for (k, n) in [("zip", 12), ("country", 56)] {
            if truthy(household.get(k)) {
                let s = utf16_prefix(&to_js_string(household.get(k)), n);
                if !s.is_empty() {
                    h.insert(k.into(), json!(s));
                }
            }
        }
        let tag = |step: &'static str| move |e: DsError| tag_setup_error(e, step, secrets);
        let household_id = self.client.create_household(&token, Value::Object(h)).await.map_err(tag("households"))?;
        let household_id = require_setup_id(household_id, "households", "Haushalt-ID").map_err(tag("households"))?;
        let kind = to_js_string(self.settings().get("clientType"));
        let client_id = self.client.create_client(&token, &household_id, "DVhub", &kind).await.map_err(tag("clients"))?;
        let client_id = require_setup_id(client_id, "clients", "Client-ID").map_err(tag("clients"))?;
        let api_key = self.client.create_api_key(&token, &client_id, "DVhub API-Key").await.map_err(tag("api-key"))?;
        let api_key = require_setup_id(json!(api_key), "api-key", "API-Key").map_err(tag("api-key"))?;
        Ok((to_js_string(Some(&api_key)), client_id, household_id))
    }

    /// Node `unlink()`.
    pub fn unlink(&self) -> Value {
        let file = self.data_dir().join(SIDECAR_NAME);
        {
            // Zählen und Löschen unter einer Sperre: Wer die Kopplungsdatei schreibt, trägt unter derselben ein, und nur bei
            // unverändertem Zähler ([`Self::write_sidecar`]). Auf `sidecar_lock` wartet „Trennen“ nicht.
            let mut st = lock(&self.st);
            st.link_gen += 1;
            st.unlinked += 1;
            dvhub_core::durable::later(&file, None, true, Flush::Skip, |_| ());
        }
        self.clear_queue();
        lock(&self.st).meta_by_key.clear();
        self.log("datenspende_unlinked", json!({}));
        self.status()
    }

    /// Node `linkApiKey({ apiKey, consent })`.
    pub async fn link_api_key(&self, api_key: &str, consent: bool) -> Result<Value, DsError> {
        if !consent {
            return Err(DsError::auth("Ohne Einwilligung keine Teilnahme", "consent_required"));
        }
        let key = dvhub_config::js::trim(api_key).to_string();
        let n = key.chars().count();
        if !(16..=512).contains(&n) || !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
            return Err(DsError::request("API-Key-Format ungültig", "invalid_api_key"));
        }
        let (g, unlinked) = self.next_gen();
        let secrets = [Some(key.clone())];
        let client_id = self
            .client
            .get_client_id(&key)
            .await
            .and_then(|c| require_setup_id(c, "api-key-check", "Client-ID"))
            .map_err(|e| tag_setup_error(e, "api-key-check", &secrets))?;
        if !self.gen_is(g) {
            return Err(Self::link_cancelled());
        }
        let at = crate::jsdate::iso(self.now());
        self.clear_queue();
        let sc = json!({
            "apiKey": key, "clientId": client_id, "username": null, "via": "api_key", "linkedAt": at, "consentAt": at,
            "meters": {}, "donated": 0,
        });
        if !self.save_sidecar(&sc, unlinked).map_err(|e| sidecar_write_err(e).into_ds())? {
            return Err(Self::link_cancelled());
        }
        self.log("datenspende_linked", json!({ "clientId": client_id, "mode": "api_key" }));
        Ok(self.status())
    }

    // ── Nachversand ──────────────────────────────────────────────────────────

    /// Node `startBackfill()`; der Lauf startet als eigene Aufgabe.
    pub fn start_backfill(self: &Arc<Self>) -> Result<Value, DsError> {
        let Some(sc) = self.load_sidecar() else { return Err(DsError::request("Nicht verknüpft", "not_linked")) };
        if sc.get("backfill").and_then(|b| b.get("status")).and_then(Value::as_str) == Some("running") {
            self.kick_backfill();
            return Ok(self.status());
        }
        let now_iso = crate::jsdate::iso(self.now());
        let until = if truthy(sc.get("linkedAt")) { sc["linkedAt"].clone() } else { json!(now_iso) };
        let prev = sc.get("backfill").filter(|b| truthy(Some(b))).and_then(Value::as_object).cloned().unwrap_or_default();
        let started = prev.get("startedAt").filter(|s| truthy(Some(s))).cloned().unwrap_or_else(|| json!(now_iso));
        let sent = prev.get("sent").filter(|s| truthy(Some(s))).cloned().unwrap_or(json!(0));
        let u2 = until.clone();
        self.commit_sidecar(&sc, move |f| {
            let mut b = prev;
            b.insert("status".into(), json!("running"));
            b.insert("until".into(), u2);
            b.insert("error".into(), Value::Null);
            b.insert("startedAt".into(), started);
            b.insert("sent".into(), sent);
            f.insert("backfill".into(), Value::Object(b));
        });
        self.log("datenspende_backfill_started", json!({ "until": until }));
        self.kick_backfill();
        Ok(self.status())
    }

    /// Node `stopBackfill()`.
    pub fn stop_backfill(&self) -> Value {
        if let Some(sc) = self.load_sidecar()
            && truthy(sc.get("backfill"))
        {
            self.commit_sidecar(&sc, |f| {
                if let Some(b) = f.get_mut("backfill").and_then(Value::as_object_mut) {
                    b.insert("status".into(), json!("stopped"));
                }
            });
        }
        self.status()
    }

    /// Node `kickBackfill()`: läuft höchstens einmal gleichzeitig.
    ///
    /// Wie Node läuft der Anfang des Laufs sofort (eine JS-`async`-Funktion läuft bis zum ersten `await`): ist nichts
    /// zu lesen (fertig, keine Datenbank, aus), steht das Ergebnis schon in der Antwort von `startBackfill`.
    pub fn kick_backfill(self: &Arc<Self>) {
        let Ok(g) = self.backfill_lock.try_lock() else { return };
        if !self.backfill_head_needs_work() {
            return;
        }
        drop(g);
        let me = Arc::clone(self);
        tokio::spawn(async move { me.run_backfill().await });
    }

    /// Der Teil des Laufs vor dem ersten Lesen: `false` = erledigt (nichts zu tun oder Ende gesetzt).
    fn backfill_head_needs_work(&self) -> bool {
        let Some(sc) = self.load_sidecar() else { return false };
        let bf = sc.get("backfill").cloned().unwrap_or(Value::Null);
        if bf.get("status").and_then(Value::as_str) != Some("running") || !self.enabled() {
            return false;
        }
        if self.history_db().is_none() {
            self.set_backfill(&sc, json!({ "status": "error", "error": "Keine Datenbank verfügbar" }));
            return false;
        }
        let Some(cursor) = bf.get("cursor").filter(|c| truthy(Some(c))) else { return true };
        let parse = |v: Option<&Value>| v.and_then(Value::as_str).and_then(crate::jsdate::date_parse).map_or(f64::NAN, |x| x as f64);
        if parse(Some(cursor)).partial_cmp(&parse(bf.get("until"))) != Some(std::cmp::Ordering::Less) {
            self.set_backfill(&sc, json!({ "status": "done", "finishedAt": crate::jsdate::iso(self.now()) }));
            let sent = bf.get("sent").filter(|s| truthy(Some(s))).cloned().unwrap_or(json!(0));
            self.log("datenspende_backfill_done", json!({ "sent": sent }));
            return false;
        }
        true
    }

    /// Den Nachversand ausführen (wartet auf einen laufenden).
    pub async fn run_backfill(&self) {
        let _g = self.backfill_lock.lock().await;
        if let Err(e) = self.backfill_loop().await {
            self.log("datenspende_backfill_error", json!({ "error": e }));
        }
    }

    fn set_backfill(&self, sc: &Value, patch: Value) -> bool {
        self.commit_sidecar(sc, |f| {
            let mut b = f.get("backfill").and_then(Value::as_object).cloned().unwrap_or_default();
            if let Value::Object(p) = patch {
                b.extend(p);
            }
            f.insert("backfill".into(), Value::Object(b));
        })
    }

    fn backfill_tile_ids(&self) -> Vec<String> {
        self.hooks()
            .tiles
            .map(|f| f())
            .unwrap_or_default()
            .iter()
            .filter(|t| {
                let u = if truthy(t.get("unit")) { to_js_string(t.get("unit")) } else { String::new() };
                matches!(dvhub_config::js::trim(&u), "W" | "kW")
            })
            .map(|t| to_js_string(t.get("id")))
            .collect()
    }

    async fn pause(&self, ms: u64) {
        if self.sleep {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }

    async fn backfill_loop(&self) -> Result<(), String> {
        let parse = |v: Option<&Value>| v.and_then(Value::as_str).and_then(crate::jsdate::date_parse).map_or(f64::NAN, |x| x as f64);
        loop {
            let Some(sc) = self.load_sidecar() else { return Ok(()) };
            let bf = sc.get("backfill").cloned().unwrap_or(Value::Null);
            if bf.get("status").and_then(Value::as_str) != Some("running") || !self.enabled() {
                return Ok(());
            }
            let Some(db) = self.history_db() else {
                self.set_backfill(&sc, json!({ "status": "error", "error": "Keine Datenbank verfügbar" }));
                return Ok(());
            };
            let cfg = self.cfg();
            let sources = enabled_sources(cfg.get("datenspende").and_then(|d| d.get("sources")));
            let mut cursor = bf.get("cursor").filter(|c| truthy(Some(c))).cloned();
            let mut live_start = bf.get("liveStart").cloned().unwrap_or(Value::Null);
            if cursor.is_none() {
                let b = db.bounds(&hist::slot_series_for(&sources)).await?;
                // `new Date(t).toISOString()` (ungültig → RangeError wie Node).
                let norm = |t: Option<String>| -> Result<Option<String>, String> {
                    t.map(|x| crate::jsdate::date_parse(&x).map(crate::jsdate::iso).ok_or_else(|| "Invalid time value".to_string()))
                        .transpose()
                };
                let b = hist::Bounds { first_slot: norm(b.first_slot)?, live_start: norm(b.live_start)? };
                live_start = b.live_start.clone().map_or(Value::Null, Value::String);
                let c = b.first_slot.or(b.live_start).map_or_else(|| bf.get("until").cloned().unwrap_or(Value::Null), Value::String);
                if !self.set_backfill(&sc, json!({ "cursor": c, "liveStart": live_start, "firstData": c })) {
                    return Ok(());
                }
                cursor = Some(c);
            }
            let c = parse(cursor.as_ref());
            let until = parse(bf.get("until"));
            // Node `!(c < until)` (auch bei NaN).
            if c.partial_cmp(&until) != Some(std::cmp::Ordering::Less) {
                self.set_backfill(&sc, json!({ "status": "done", "finishedAt": crate::jsdate::iso(self.now()) }));
                let sent = bf.get("sent").filter(|s| truthy(Some(s))).cloned().unwrap_or(json!(0));
                self.log("datenspende_backfill_done", json!({ "sent": sent }));
                return Ok(());
            }
            let ls = if truthy(Some(&live_start)) { parse(Some(&live_start)) } else { until };
            let in_slots = c < ls;
            let end = (c + if in_slots { BACKFILL_SLOT_WINDOW_MS } else { BACKFILL_LIVE_WINDOW_MS })
                .min(if in_slots { ls } else { until })
                .min(until);
            let from_iso = crate::jsdate::iso(c as i64);
            let to_iso = crate::jsdate::iso(end as i64);
            match self.backfill_window(&sc, db.as_ref(), &from_iso, &to_iso, in_slots, &sources).await {
                Ok(Some(accepted)) => {
                    // Lässt sich der neue Stand nicht speichern, endet der Nachversand mit Fehler (Node: Wurf), statt
                    // dasselbe Fenster immer wieder zu senden.
                    let ok = self
                        .commit_sidecar_io(&sc, |f| {
                            let mut b = f.get("backfill").and_then(Value::as_object).cloned().unwrap_or_default();
                            let s = to_number(b.get("sent"));
                            b.insert("cursor".into(), json!(to_iso));
                            b.insert("sent".into(), num(if s.is_finite() { s } else { 0.0 } + accepted));
                            b.insert("error".into(), Value::Null);
                            f.insert("backfill".into(), Value::Object(b));
                            let d = to_number(f.get("donated"));
                            f.insert("donated".into(), num(if d.is_finite() { d } else { 0.0 } + accepted));
                        })
                        .map_err(|e| e.to_string())?;
                    if !ok {
                        return Ok(());
                    }
                }
                Ok(None) => return Ok(()),
                Err(FlushErr::LinkChanged) => return Ok(()),
                Err(FlushErr::Ds(e)) => {
                    let msg = utf16_prefix(&e.message, 200);
                    if matches!(e.kind, DsKind::Request | DsKind::Duplicate) {
                        self.set_backfill(&sc, json!({ "status": "error", "error": msg, "errorAt": from_iso }));
                        self.log("datenspende_backfill_rejected", json!({ "error": msg, "window": from_iso }));
                        return Ok(());
                    }
                    self.set_backfill(&sc, json!({ "error": msg }));
                    self.pause(BACKFILL_RETRY_MS).await;
                }
            }
        }
    }

    /// Ein Fenster senden: `Ok(Some(angenommen))`, `Ok(None)` = abbrechen (getrennt, gestoppt, aus).
    async fn backfill_window(
        &self,
        sc: &Value,
        db: &dyn HistoryDb,
        from: &str,
        to: &str,
        in_slots: bool,
        sources: &Value,
    ) -> Result<Option<f64>, FlushErr> {
        let other = |e: String| FlushErr::Ds(DsError::new(DsKind::Other, e, "error", 0));
        let readings = if in_slots {
            hist::read_slot_window(db, from, to, sources).await.map_err(other)?
        } else {
            hist::read_live_window(db, from, to, sources, &self.backfill_tile_ids()).await.map_err(other)?
        };
        let mut accepted = 0.0;
        if readings.is_empty() {
            return Ok(Some(accepted));
        }
        let mut local = sc.clone();
        let mut keys: Vec<String> = Vec::new();
        for r in &readings {
            let k = to_js_string(r.get("key"));
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        self.ensure_meters(&mut local, &keys).await?;
        let ok: Vec<&Value> = readings.iter().filter(|r| Self::meter_id(&local, r["key"].as_str().unwrap_or("")).is_some()).collect();
        for chunk in ok.chunks(MAX_BATCH_READINGS) {
            let cur = self.load_sidecar();
            let running =
                cur.as_ref().and_then(|c| c.get("backfill")).and_then(|b| b.get("status")).and_then(Value::as_str) == Some("running");
            if !Self::same_link(cur.as_ref(), Some(sc)) || !running || !self.enabled() {
                return Ok(None);
            }
            let wire: Vec<Value> = chunk
                .iter()
                .map(|r| json!({ "meter_id": Self::meter_id(&local, r["key"].as_str().unwrap_or("")), "timestamp": r["timestamp"], "power": r["power"] }))
                .collect();
            let (a, _) =
                self.client.submit_batch(&to_js_string(sc.get("apiKey")), sc.get("clientId").unwrap_or(&Value::Null), &wire).await?;
            accepted += a;
            self.pause(BACKFILL_PAUSE_MS).await;
        }
        Ok(Some(accepted))
    }

    // ── Status ───────────────────────────────────────────────────────────────

    /// Node `status()`.
    pub fn status(&self) -> Value {
        let sc = self.load_sidecar();
        let live = {
            let st = lock(&self.st);
            match (&st.queue, &sc) {
                (Some(q), Some(s)) if q.client_id == s.get("clientId").cloned().unwrap_or(Value::Null) => Some(q.to_json()),
                _ => None,
            }
        };
        let live = live.or_else(|| self.read_json(QUEUE_NAME)).filter(Value::is_object).unwrap_or_else(|| json!({}));
        let cfg = self.cfg();
        let preview: Vec<Value> = collect_sources(&status_payload(&self.ctx), &cfg, self.now(), &self.hooks())
            .iter()
            .map(|s| {
                let g = |k: &str| s.get(k).cloned().unwrap_or(Value::Null);
                json!({ "key": g("key"), "name": g("name"), "power": g("power"), "energy": g("energy"), "voltage": g("voltage") })
            })
            .collect();
        let scv = sc.clone().unwrap_or(Value::Null);
        let f = |k: &str| or_null(scv.get(k));
        let meters: Vec<Value> = scv
            .get("meters")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .map(|(k, v)| {
                        let mut o = Map::new();
                        o.insert("key".into(), json!(k));
                        if let Some(n) = v.get("name") {
                            o.insert("name".into(), n.clone());
                        }
                        if let Some(id) = v.get("id") {
                            o.insert("meterId".into(), id.clone());
                        }
                        Value::Object(o)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let donated = to_number(scv.get("donated"));
        let backfill = match scv.get("backfill").filter(|b| truthy(Some(b))) {
            None => Value::Null,
            Some(b) => {
                let g = |k: &str| or_null(b.get(k));
                let sent = to_number(b.get("sent"));
                json!({
                    "status": b.get("status"), "cursor": g("cursor"), "until": g("until"), "firstData": g("firstData"),
                    "liveStart": g("liveStart"), "sent": num(if sent.is_finite() { sent } else { 0.0 }), "error": g("error"),
                    "finishedAt": g("finishedAt"),
                })
            }
        };
        let mut out = Map::new();
        out.insert("linked".into(), json!(sc.is_some()));
        if let Value::Object(s) = self.settings() {
            out.extend(s);
        }
        out.insert("sources".into(), enabled_sources(cfg.get("datenspende").and_then(|d| d.get("sources"))));
        out.insert("clientId".into(), f("clientId"));
        out.insert("username".into(), f("username"));
        out.insert("linkedAt".into(), f("linkedAt"));
        out.insert("donated".into(), num(if donated.is_finite() { donated } else { 0.0 }));
        out.insert("meters".into(), json!(meters));
        out.insert("queued".into(), json!(live.get("readings").and_then(Value::as_array).map_or(0, Vec::len)));
        out.insert("lastSampleAt".into(), or_null(live.get("lastSampleAt")));
        out.insert("lastFlushAt".into(), or_null(live.get("lastFlushAt")));
        out.insert("lastError".into(), or_null(live.get("lastError")));
        out.insert("preview".into(), json!(preview));
        out.insert("backfill".into(), backfill);
        out.insert("projectUrl".into(), json!(PROJECT_URL));
        Value::Object(out)
    }

    // ── Takt ─────────────────────────────────────────────────────────────────

    /// Node `start()`: Sammeln im 1-s-Takt, Senden alle 60–90 s, Nachversand nach 10 s fortsetzen.
    pub fn start(self: &Arc<Self>) {
        let mut t = lock(&self.task);
        if t.is_some() {
            return;
        }
        let me = Arc::clone(self);
        *t = Some(tokio::spawn(async move {
            let mut last_sample: i64 = 0;
            // Versand läuft in eigener Aufgabe (Node: eigener Zeitgeber): ein langsamer Aufruf (bis 30 s) darf die
            // Messwertaufnahme nicht anhalten. `next_flush` setzt erst der fertige Versand.
            let next_flush = Arc::new(std::sync::atomic::AtomicI64::new(me.now() + ((me.random)() * BATCH_INTERVAL_MAX_S * 1000.0) as i64));
            let resume_at = me.now() + 10_000;
            let mut resumed = false;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let now = me.now();
                let iv = to_number(me.settings().get("intervalSec")) * 1000.0;
                if (now - last_sample) as f64 >= iv {
                    last_sample = now;
                    me.sample();
                }
                if !resumed && now >= resume_at {
                    resumed = true;
                    if me.backfill_running_in_sidecar() {
                        me.kick_backfill();
                    }
                }
                if now >= next_flush.load(std::sync::atomic::Ordering::SeqCst) {
                    next_flush.store(i64::MAX, std::sync::atomic::Ordering::SeqCst);
                    let (me, next_flush) = (Arc::clone(&me), Arc::clone(&next_flush));
                    tokio::spawn(async move {
                        me.flush().await;
                        if me.enabled() && me.backfill_running_in_sidecar() {
                            me.kick_backfill();
                        }
                        let delay = BATCH_INTERVAL_MIN_S + (me.random)() * (BATCH_INTERVAL_MAX_S - BATCH_INTERVAL_MIN_S);
                        next_flush.store(me.now() + (delay * 1000.0) as i64, std::sync::atomic::Ordering::SeqCst);
                    });
                }
            }
        }));
    }

    fn backfill_running_in_sidecar(&self) -> bool {
        self.load_sidecar().and_then(|s| s.get("backfill").and_then(|b| b.get("status")).cloned()) == Some(json!("running"))
    }

    /// Node `stop()`.
    pub fn stop(&self) {
        if let Some(h) = lock(&self.task).take() {
            h.abort();
        }
        if lock(&self.st).queue.is_some() {
            self.persist_queue();
        }
    }
}

/// Node `requireSetupId(value, step, what)`.
fn require_setup_id(v: Value, step: &str, what: &str) -> Result<Value, DsError> {
    if usable_id(Some(&v)).is_some() {
        return Ok(v);
    }
    let mut e = DsError::request(format!("Server lieferte keine {what}"), "bad_response");
    e.step = Some(step.into());
    Err(e)
}

/// Eingaben der Einrichtung (Node `link({...})`).
#[derive(Debug, Clone, Default)]
pub struct LinkArgs {
    /// `signin` oder `signup`.
    pub mode: String,
    pub username: String,
    pub password: String,
    pub email: Option<String>,
    pub secret: Option<String>,
    pub consent: bool,
    pub household: Value,
}

impl LinkArgs {
    /// Aus dem Körper der Route (Node `String(x || '')`, leere Werte = fehlt).
    pub fn from_body(b: &Value) -> Self {
        let s = |k: &str| if truthy(b.get(k)) { to_js_string(b.get(k)) } else { String::new() };
        let o = |k: &str| Some(s(k)).filter(|x| !x.is_empty());
        Self {
            mode: if b.get("mode").and_then(Value::as_str) == Some("signin") { "signin".into() } else { "signup".into() },
            username: s("username"),
            password: s("password"),
            email: o("email"),
            secret: o("secret"),
            consent: b.get("consent") == Some(&Value::Bool(true)),
            household: b.get("household").filter(|h| truthy(Some(h))).cloned().unwrap_or_else(|| json!({})),
        }
    }
}

// ── Globale Instanz und Routen ───────────────────────────────────────────────

static GLOBAL: RwLock<Option<Arc<Datenspende>>> = RwLock::new(None);

pub fn install_global(d: Option<Arc<Datenspende>>) {
    *GLOBAL.write().unwrap_or_else(std::sync::PoisonError::into_inner) = d;
}

pub fn global() -> Option<Arc<Datenspende>> {
    GLOBAL.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// `/api/datenspende/{status,link,settings,backfill,unlink}`.
pub fn routes(_ctx: &Ctx) -> Vec<RouteDef> {
    let r = |m: Method, p: &'static str, a: AuthClass, h| RouteDef::new(crate::PACKAGE, m, PathMatch::Exact(p), a, h);
    vec![
        r(Method::GET, "/api/datenspende/status", AuthClass::LanOrToken, handler(|_q: Request, c: Ctx| async move { status_route(&c) }))
            .lan_group("integrations"),
        // Nonce oder Bearer prüft der Rumpf selbst (wie Node).
        r(Method::POST, "/api/datenspende/link", AuthClass::UiToken, handler(link_route)),
        r(Method::POST, "/api/datenspende/settings", AuthClass::UiToken, handler(settings_route)),
        r(Method::POST, "/api/datenspende/backfill", AuthClass::UiToken, handler(backfill_route)),
        r(Method::POST, "/api/datenspende/unlink", AuthClass::UiToken, handler(unlink_route)),
    ]
    .into_iter()
    .chain([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::PATCH].into_iter().map(|m| {
        RouteDef::new(
            crate::PACKAGE,
            m,
            PathMatch::Prefix("/api/datenspende/"),
            AuthClass::LanOrToken,
            handler(|_q: Request, _c: Ctx| async move { rest_route() }),
        )
    }))
    .collect()
}

/// Node-Zweig `url.pathname.startsWith('/api/datenspende/')`: ohne Dienst 503, sonst alles Unbekannte (auch eine falsche Methode)
/// als JSON `404 { ok: false, error: 'not_found' }`.
fn rest_route() -> Response {
    if global().is_none() {
        return unavailable();
    }
    json_res(404, &json!({ "ok": false, "error": "not_found" }))
}

fn unavailable() -> Response {
    json_res(503, &json!({ "ok": false, "error": "datenspende_unavailable" }))
}

fn ok_with(v: Value) -> Value {
    let mut out = Map::new();
    out.insert("ok".into(), json!(true));
    if let Value::Object(m) = v {
        out.extend(m);
    }
    Value::Object(out)
}

use crate::ortsnetz::nonce_ok;

fn nonce_fail() -> Response {
    json_res(403, &json!({ "ok": false, "error": "ui_token_required" }))
}

fn status_route(c: &Ctx) -> Response {
    let Some(ds) = global() else { return unavailable() };
    let mut v = ok_with(ds.status());
    v["uiToken"] = json!(c.ports.ui_nonce.issue());
    json_res(200, &v)
}

async fn save_enabled(c: &Ctx, enabled: bool) -> Result<Value, String> {
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    c.config
        .clone()
        .with_edit_lock(async {
            let mut next = crate::web::raw_config(c);
            if let Some(m) = next.as_object_mut() {
                crate::web::ensure_obj(m, "datenspende").insert("enabled".into(), json!(enabled));
            }
            crate::web::config_writer().save_and_apply(c, next).await
        })
        .await
}

async fn link_route(req: Request, c: Ctx) -> Response {
    let Some(ds) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    if let Some(r) = crate::web::deny_support_consent(&c, &parts, "datenspende_link") {
        return r;
    }
    if !nonce_ok(&c, &parts, &body) {
        return nonce_fail();
    }
    let actor = crate::web::actor_context(&parts);
    let r = if body.get("mode").and_then(Value::as_str) == Some("apikey") {
        let k = if truthy(body.get("apiKey")) { to_js_string(body.get("apiKey")) } else { String::new() };
        ds.link_api_key(&k, body.get("consent") == Some(&Value::Bool(true))).await
    } else {
        ds.link(&LinkArgs::from_body(&body)).await
    };
    // Verknüpft + eingewilligt → Spende einschalten; scheitert das Speichern, gilt es wie in Node als Fehler der
    // Einrichtung (400 `datenspende_error`).
    let r = match r {
        Ok(_) => save_enabled(&c, true).await.map_err(|e| DsError::new(DsKind::Other, e, "", 0)),
        Err(e) => Err(e),
    };
    match r {
        Ok(_) => {
            push_log_by(&c, "datenspende_setting_changed", json!({ "enabled": true, "via": "link" }), &actor);
            json_res(200, &ok_with(ds.status()))
        }
        Err(e) => {
            let code = if e.code.is_empty() { "datenspende_error".to_string() } else { e.code.clone() };
            let status = match e.kind {
                DsKind::Conn | DsKind::Server => 502,
                DsKind::Auth if code == "consent_required" => 400,
                DsKind::Auth => 401,
                _ => 400,
            };
            let hide: Vec<Option<String>> = ["password", "secret", "apiKey"]
                .iter()
                .map(|k| body.get(*k).filter(|v| !v.is_null()).map(|v| to_js_string(Some(v))))
                .collect();
            let step = e.step.clone();
            let step_label = step.as_deref().map(|s| setup_step_label(s).unwrap_or(s).to_string());
            let detail = utf16_prefix(&redact_secrets(&e.message, &hide), 300);
            let mut log = Map::new();
            log.insert("error".into(), json!(code));
            log.insert("step".into(), json!(step));
            log.insert("kind".into(), json!(e.name()));
            log.insert("detail".into(), json!(detail));
            if e.status > 0 {
                log.insert("status".into(), json!(e.status));
            }
            if let Some(m) = &e.server_message {
                log.insert("serverMessage".into(), json!(utf16_prefix(&redact_secrets(m, &hide), 300)));
            }
            if let Some(r) = &e.reason {
                log.insert("reason".into(), json!(utf16_prefix(r, 80)));
            }
            if let Some(k) = &e.response_keys {
                log.insert("responseKeys".into(), json!(k.iter().take(20).collect::<Vec<_>>()));
            }
            push_log_by(&c, "datenspende_link_failed", Value::Object(log), &actor);
            json_res(status, &json!({ "ok": false, "error": code, "step": step, "stepLabel": step_label, "detail": detail }))
        }
    }
}

async fn settings_route(req: Request, c: Ctx) -> Response {
    let Some(ds) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    let bad = |e: &str| json_res(400, &json!({ "ok": false, "error": e }));
    let mut patch = Map::new();
    if let Some(v) = body.get("enabled") {
        let Value::Bool(b) = v else { return bad("enabled_must_be_boolean") };
        patch.insert("enabled".into(), json!(b));
    }
    if let Some(v) = body.get("intervalSec") {
        let iv = to_number(Some(v));
        if !(iv.is_finite() && iv.fract() == 0.0 && (5.0..=300.0).contains(&iv)) {
            return bad("intervalSec_5_bis_300");
        }
        patch.insert("intervalSec".into(), num(iv));
    }
    if let Some(v) = body.get("clientType") {
        match v.as_str() {
            Some(t) if crate::datenspende_client::CLIENT_TYPES.contains(&t) => {
                patch.insert("clientType".into(), json!(t));
            }
            _ => return bad("clientType_ungueltig"),
        }
    }
    if let Some(v) = body.get("sources") {
        // Node `typeof x === 'object'`: auch ein Array (Schlüssel `0`, `1`, …).
        let entries: Vec<(String, Value)> = match v {
            Value::Object(m) => m.iter().map(|(k, x)| (k.clone(), x.clone())).collect(),
            Value::Array(a) => a.iter().enumerate().map(|(i, x)| (i.to_string(), x.clone())).collect(),
            _ => return bad("sources_ungueltig"),
        };
        let mut s = Map::new();
        for (k, x) in &entries {
            if !SOURCE_GROUPS.contains(&k.as_str()) || !x.is_boolean() {
                return bad(&format!("source_ungueltig:{k}"));
            }
            s.insert(k.clone(), x.clone());
        }
        patch.insert("sources".into(), Value::Object(s));
    }
    if patch.is_empty() {
        return bad("nichts_zu_aendern");
    }
    let only_disable = patch.len() == 1 && patch.get("enabled") == Some(&Value::Bool(false));
    if !only_disable {
        if let Some(r) = crate::web::deny_support_consent(&c, &parts, "datenspende_settings") {
            return r;
        }
        if !nonce_ok(&c, &parts, &body) {
            return nonce_fail();
        }
    }
    if patch.get("enabled") == Some(&Value::Bool(false)) {
        ds.cancel_pending_link();
    }
    if patch.get("enabled") == Some(&Value::Bool(true)) && ds.status()["linked"] != true {
        return json_res(409, &json!({ "ok": false, "error": "nicht_verknuepft" }));
    }
    // Lesen, Ändern und Speichern unter der gemeinsamen Speichersperre (Befund V-API1).
    c.config
        .clone()
        .with_edit_lock(async {
            let mut next = crate::web::raw_config(&c);
            if let Some(m) = next.as_object_mut() {
                let cur = crate::web::ensure_obj(m, "datenspende");
                let mut merged_sources = cur.get("sources").and_then(Value::as_object).cloned().unwrap_or_default();
                for (k, v) in &patch {
                    if k == "sources" {
                        if let Value::Object(s) = v {
                            merged_sources.extend(s.clone());
                        }
                        cur.insert("sources".into(), Value::Object(merged_sources.clone()));
                    } else {
                        cur.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Err(e) = crate::web::config_writer().save_and_apply(&c, next).await {
                return json_res(500, &json!({ "ok": false, "error": "config_save_failed", "detail": utf16_prefix(&e, 160) }));
            }
            push_log_by(&c, "datenspende_setting_changed", Value::Object(patch), &crate::web::actor_context(&parts));
            json_res(200, &ok_with(ds.status()))
        })
        .await
}

async fn backfill_route(req: Request, c: Ctx) -> Response {
    let Some(ds) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    match body.get("action").and_then(Value::as_str) {
        Some("stop") => {
            push_log_by(&c, "datenspende_backfill_stopped", json!({}), &crate::web::actor_context(&parts));
            json_res(200, &ok_with(ds.stop_backfill()))
        }
        Some("start") => {
            if let Some(r) = crate::web::deny_support_consent(&c, &parts, "datenspende_backfill") {
                return r;
            }
            if !nonce_ok(&c, &parts, &body) {
                return nonce_fail();
            }
            match ds.start_backfill() {
                Ok(s) => json_res(200, &ok_with(s)),
                Err(e) => json_res(409, &json!({ "ok": false, "error": e.code, "detail": utf16_prefix(&e.message, 200) })),
            }
        }
        _ => json_res(400, &json!({ "ok": false, "error": "action_start_oder_stop" })),
    }
}

async fn unlink_route(req: Request, c: Ctx) -> Response {
    let Some(ds) = global() else { return unavailable() };
    let (parts, body) = match parse_body(req).await {
        Ok(x) => x,
        Err(e) => return crate::web::body_error(&e),
    };
    if !nonce_ok(&c, &parts, &body) {
        return nonce_fail();
    }
    // Trennen geht auch, wenn das Speichern scheitert.
    let _ = save_enabled(&c, false).await;
    push_log_by(&c, "datenspende_setting_changed", json!({ "enabled": false, "via": "unlink" }), &crate::web::actor_context(&parts));
    json_res(200, &ok_with(ds.unlink()))
}

/// Dienst `datenspende` (Node: im Runtime-Prozess gestartet).
#[derive(Default)]
pub struct DatenspendeDienst(Mutex<Option<Arc<Datenspende>>>);

#[async_trait::async_trait]
impl dvhub_core::Service for DatenspendeDienst {
    fn name(&self) -> &'static str {
        "datenspende"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let d = Datenspende::new(ctx);
        install_global(Some(Arc::clone(&d)));
        d.start();
        *lock(&self.0) = Some(d);
        Ok(())
    }
    async fn stop(&self) {
        if let Some(d) = lock(&self.0).take() {
            d.stop();
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use dvhub_core::{FakeClock, Paths};

    fn dienst(name: &str) -> (Arc<Datenspende>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dvhub-ds-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clock = Arc::new(FakeClock::new(1_700_000_000_000));
        let ctx = Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), clock, Paths::for_tests(&dir));
        (Datenspende::new(ctx), dir)
    }

    fn kopplung() -> Value {
        json!({"apiKey": "k".repeat(20), "clientId": "c1", "meters": {}, "donated": 0})
    }

    /// R3-1-7: „Trennen“ wartet nicht auf die Sperre der Kopplungsdatei und kann zwischen Lesen und Speichern kommen. Sein Löschen
    /// wäre dann der ältere Stand; die Datei mit dem Zugangsschlüssel bleibt trotzdem weg.
    #[test]
    fn trennen_zwischen_lesen_und_speichern_bleibt_getrennt() {
        let (d, dir) = dienst("trennen");
        let sc = kopplung();
        assert!(d.save_sidecar(&sc, 0).unwrap());
        let r = d.commit_sidecar_io(&sc, |f| {
            d.unlink();
            f.insert("donated".into(), json!(1));
        });
        assert!(!r.unwrap(), "nicht gespeichert: inzwischen getrennt");
        assert!(d.load_sidecar().is_none(), "zu keinem Zeitpunkt wieder als verknüpft lesbar");
        dvhub_core::durable::outcome(&dir.join(SIDECAR_NAME), Duration::from_secs(10)).unwrap();
        assert!(!dir.join(SIDECAR_NAME).exists(), "die Datei bleibt gelöscht");
    }

    /// Dieselbe Regel beim Anlegen einer Kopplung: Wird getrennt, nachdem die Einrichtung ihre letzte Prüfung bestanden hat, bleibt
    /// die Spende getrennt. Ein bloßer Abbruch der Einrichtung löscht dagegen nichts.
    #[test]
    fn neue_kopplung_nach_trennen_bleibt_getrennt() {
        let (d, dir) = dienst("neu-nach-trennen");
        let (_, unlinked) = d.next_gen();
        d.unlink();
        assert!(!d.save_sidecar(&kopplung(), unlinked).unwrap());
        dvhub_core::durable::outcome(&dir.join(SIDECAR_NAME), Duration::from_secs(10)).unwrap();
        assert!(!dir.join(SIDECAR_NAME).exists(), "die Datei bleibt gelöscht");

        let (_, unlinked) = d.next_gen();
        d.cancel_pending_link();
        assert!(d.save_sidecar(&kopplung(), unlinked).unwrap(), "Abbruch allein trennt nicht");
        assert!(d.load_sidecar().is_some());
    }
}
