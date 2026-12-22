//! Geräte am Victron GX (Wallbox, Wärmepumpe, AC-Lasten): `services/victron-gx/devices.js` @ 84694cce, nur lesend.
//!
//! [`scan_gx_services`] sucht Dienste je Unit über Probe-Register (eine Modbus-Ausnahme heißt „nicht hier“, drei stumme
//! Antworten hintereinander „GX nicht erreichbar“); die Leser [`read_evcharger`], [`read_heatpump`], [`read_acload`]
//! lesen Blöcke mit Rückfall auf Einzelregister. [`GxDevices`] ist der Dienst: Suche nach dem Start (45 s) und alle
//! 6 h oder auf Knopfdruck (`POST /api/victron/devices/scan`), Werte alle 15 s, Status für `GET /api/victron/devices`.
//! Geräte stehen als JSON in Node-Gestalt (Felder wie Node, `Object.assign`-Semantik beim Auffrischen).

use dvhub_drivers::poller::RegisterSource;
use dvhub_io::modbus::ReadRequest;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;

pub const GX_PROBES: [(&str, u16); 3] = [("evcharger", 3800), ("heatpump", 5500), ("acload", 3900)];
pub const GX_DEVICES_REFRESH_MS: u64 = 15_000;
pub const GX_DEVICES_RESCAN_MS: u64 = 6 * 60 * 60_000;
pub const FIRST_SCAN_DELAY_MS: u64 = 45_000;
const TIMEOUT_MS: u64 = 1500;

/// Alle Units 1–247 (`GX_SCAN_UNITS`).
pub fn gx_scan_units() -> Vec<u8> {
    (1..=247).collect()
}

fn kind_label(kind: &str) -> Option<&'static str> {
    match kind {
        "evcharger" => Some("Wallbox"),
        "heatpump" => Some("Wärmepumpe"),
        "acload" => Some("AC-Last"),
        _ => None,
    }
}

fn evcs_status(s: u32) -> Option<&'static str> {
    Some(match s {
        0 => "nicht angesteckt",
        1 => "angesteckt",
        2 => "lädt",
        3 => "geladen",
        4 => "wartet auf Sonne",
        5 => "wartet auf RFID",
        6 => "wartet auf Start",
        7 => "Akku-Ladestand zu niedrig",
        8 => "Fehler Erdungstest",
        9 => "Fehler Schweißkontakt",
        10 => "Fehler CP-Eingang",
        11 => "Fehlerstrom erkannt",
        12 => "Unterspannung",
        13 => "Überspannung",
        14 => "Übertemperatur",
        20 => "Ladegrenze",
        21 => "startet",
        22 => "schaltet auf 3 Phasen",
        23 => "schaltet auf 1 Phase",
        24 => "stoppt",
        _ => return None,
    })
}
const EVCS_CONNECTED: [u32; 12] = [1, 2, 3, 4, 5, 6, 7, 20, 21, 22, 23, 24];
const EVCS_CHARGING: [u32; 4] = [2, 21, 22, 23];
const EVCS_ERROR: [u32; 7] = [8, 9, 10, 11, 12, 13, 14];

fn heatpump_state(s: u32) -> Option<&'static str> {
    Some(match s {
        0 => "aus",
        1 => "Fehler",
        2 => "startet",
        3 => "heizt",
        4 => "kühlt",
        _ => return None,
    })
}

fn u16v(v: u16) -> Option<f64> {
    (v != 0xffff).then_some(f64::from(v))
}
fn u32v(hi: u16, lo: u16) -> Option<f64> {
    let v = f64::from(hi) * 65536.0 + f64::from(lo);
    (v != 4_294_967_295.0).then_some(v)
}
fn i32v(hi: u16, lo: u16) -> Option<f64> {
    u32v(hi, lo).map(|v| if v >= 2_147_483_648.0 { v - 4_294_967_296.0 } else { v })
}
fn i16v(v: u16) -> Option<f64> {
    (v != 0xffff).then(|| f64::from(v as i16))
}
/// `Math.round((v / div) * 100) / 100`.
fn scaled(v: Option<f64>, div: f64) -> Option<f64> {
    v.map(|v| dvhub_types::js::math_round((v / div) * 100.0) / 100.0)
}
fn sum_or_null(xs: &[Option<f64>]) -> Option<f64> {
    xs.iter().any(Option::is_some).then(|| xs.iter().map(|x| x.unwrap_or(0.0)).sum())
}
fn n(v: Option<f64>) -> Value {
    v.map_or(Value::Null, dvhub_config::js::num)
}

/// Verbindung (`baseOf`): Port `|| 502`, Frist `|| 1500`.
#[derive(Debug, Clone)]
pub struct GxConn {
    pub host: String,
    pub port: u16,
    pub timeout_ms: u64,
}

impl GxConn {
    pub fn new(host: &str, port: Option<u16>, timeout_ms: Option<u64>) -> Self {
        Self {
            host: host.into(),
            port: port.filter(|p| *p != 0).unwrap_or(502),
            timeout_ms: timeout_ms.filter(|t| *t != 0).unwrap_or(TIMEOUT_MS),
        }
    }
    fn req(&self, unit: u8, address: u16, quantity: u16) -> ReadRequest {
        ReadRequest { host: self.host.clone(), port: self.port, unit_id: unit, fc: 3, address, quantity, timeout_ms: Some(self.timeout_ms) }
    }
}

/// `read(mbRequest, base, address, quantity)`: FC 3; weniger Register → `short read <addr>`.
async fn read<S: RegisterSource>(src: &S, c: &GxConn, unit: u8, address: u16, quantity: u16) -> Result<Vec<u16>, String> {
    let r = src.read(c.req(unit, address, quantity)).await?;
    if r.len() < usize::from(quantity) {
        return Err(format!("short read {address}"));
    }
    Ok(r)
}

async fn try_read<S: RegisterSource>(src: &S, c: &GxConn, unit: u8, address: u16, quantity: u16) -> Option<Vec<u16>> {
    read(src, c, unit, address, quantity).await.ok()
}

/// `regsToText(regs)`: 2 Zeichen je Register (High-Byte zuerst), ab dem ersten NUL abgeschnitten, JS-`trim`, leer → `None`.
pub fn regs_to_text(regs: Option<&[u16]>) -> Option<String> {
    let regs = regs?;
    let s: String = regs.iter().flat_map(|w| [(w >> 8) as u8, (w & 0xff) as u8]).map(char::from).collect();
    let cut = s.split('\0').next().unwrap_or("");
    let t = dvhub_config::js::trim(cut);
    (!t.is_empty()).then(|| t.to_string())
}

pub use dvhub_drivers::grid_voltage::Found;

/// `scanGxServices(mbRequest, { host, port, timeoutMs, units, probes, firstOnly })` – gemeinsam mit der Netzzähler-Suche
/// in [`dvhub_drivers::grid_voltage::scan_gx_services`].
pub async fn scan_gx_services<S: RegisterSource>(
    src: &S,
    c: &GxConn,
    units: &[u8],
    probes: &[(&str, u16)],
    first_only: bool,
) -> Result<Vec<Found>, String> {
    let base = dvhub_drivers::plan::ReadBase { host: c.host.clone(), port: c.port, unit_id: 0, timeout_ms: c.timeout_ms };
    dvhub_drivers::grid_voltage::scan_gx_services(src, &base, units, probes, first_only).await
}

/// `readEvcharger` (com.victronenergy.evcharger).
pub async fn read_evcharger<S: RegisterSource>(src: &S, c: &GxConn, unit: u8) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    let status = if let Some(b) = try_read(src, c, unit, 3814, 16).await {
        out.insert("maxCurrentA".into(), n(u16v(b[0])));
        out.insert("mode".into(), n(u16v(b[1])));
        out.insert("sessionEnergyKwh".into(), n(scaled(u32v(b[2], b[3]), 100.0)));
        out.insert("phasesW".into(), json!([n(u16v(b[4])), n(u16v(b[5])), n(u16v(b[6]))]));
        out.insert("powerW".into(), n(u16v(b[7])));
        out.insert("currentA".into(), n(u16v(b[9])));
        out.insert("setCurrentA".into(), n(u16v(b[11])));
        out.insert("startStop".into(), n(u16v(b[12])));
        out.insert("position".into(), n(u16v(b[13])));
        out.insert("sessionTimeS".into(), n(u32v(b[14], b[15])));
        out.insert("controllable".into(), Value::Bool(u16v(b[1]).is_some()));
        u16v(b[10])
    } else {
        let p = read(src, c, unit, 3821, 1).await?;
        let s = try_read(src, c, unit, 3824, 1).await;
        for k in ["maxCurrentA", "mode", "sessionEnergyKwh"] {
            out.insert(k.into(), Value::Null);
        }
        out.insert("phasesW".into(), json!([null, null, null]));
        out.insert("powerW".into(), n(u16v(p[0])));
        for k in ["currentA", "setCurrentA", "startStop", "position", "sessionTimeS"] {
            out.insert(k.into(), Value::Null);
        }
        out.insert("controllable".into(), Value::Bool(false));
        s.and_then(|s| u16v(s[0]))
    };
    let e = try_read(src, c, unit, 3836, 2).await;
    let st = status.map(|s| s as u32);
    out.insert("status".into(), n(status));
    out.insert(
        "statusText".into(),
        st.map_or(Value::Null, |s| evcs_status(s).map_or_else(|| Value::String(format!("Status {s}")), |t| Value::String(t.into()))),
    );
    let is_err = st.is_some_and(|s| EVCS_ERROR.contains(&s));
    out.insert(
        "connected".into(),
        if st.is_none() || is_err { Value::Null } else { Value::Bool(EVCS_CONNECTED.contains(&st.unwrap_or(0))) },
    );
    out.insert("charging".into(), st.map_or(Value::Null, |s| Value::Bool(EVCS_CHARGING.contains(&s))));
    out.insert("error".into(), if is_err { Value::String(st.and_then(evcs_status).unwrap_or("Fehler").into()) } else { Value::Null });
    out.insert("energyKwh".into(), n(e.and_then(|e| scaled(u32v(e[0], e[1]), 100.0))));
    Ok(out)
}

/// `readHeatpump` (com.victronenergy.heatpump).
pub async fn read_heatpump<S: RegisterSource>(src: &S, c: &GxConn, unit: u8) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    let Some(b) = try_read(src, c, unit, 5500, 8).await else {
        let p = read(src, c, unit, 5502, 2).await?;
        out.insert("state".into(), Value::Null);
        out.insert("stateText".into(), Value::Null);
        out.insert("powerW".into(), n(u32v(p[0], p[1])));
        for k in ["energyKwh", "temperatureC", "targetTemperatureC"] {
            out.insert(k.into(), Value::Null);
        }
        return Ok(out);
    };
    let state = u16v(b[1]);
    out.insert("state".into(), n(state));
    out.insert(
        "stateText".into(),
        state.map_or(Value::Null, |s| {
            let s = s as u32;
            heatpump_state(s).map_or_else(|| Value::String(format!("Zustand {s}")), |t| Value::String(t.into()))
        }),
    );
    out.insert("powerW".into(), n(u32v(b[2], b[3])));
    out.insert("energyKwh".into(), n(scaled(u32v(b[4], b[5]), 100.0)));
    out.insert("temperatureC".into(), n(scaled(i16v(b[6]), 10.0)));
    out.insert("targetTemperatureC".into(), n(scaled(i16v(b[7]), 10.0)));
    Ok(out)
}

/// `readAcload` (com.victronenergy.acload).
pub async fn read_acload<S: RegisterSource>(src: &S, c: &GxConn, unit: u8) -> Result<Map<String, Value>, String> {
    let phases: Vec<Option<f64>> = match try_read(src, c, unit, 3924, 6).await {
        Some(p) => vec![i32v(p[0], p[1]), i32v(p[2], p[3]), i32v(p[4], p[5])],
        None => read(src, c, unit, 3900, 3).await?.into_iter().map(u16v).collect(),
    };
    let e = try_read(src, c, unit, 3916, 6).await;
    let energy = e.map(|e| vec![u32v(e[0], e[1]), u32v(e[2], e[3]), u32v(e[4], e[5])]);
    let mut out = Map::new();
    out.insert("phasesW".into(), Value::Array(phases.iter().map(|x| n(*x)).collect()));
    out.insert("powerW".into(), n(sum_or_null(&phases)));
    out.insert("energyKwh".into(), n(energy.and_then(|e| scaled(sum_or_null(&e), 100.0))));
    Ok(out)
}

async fn read_kind<S: RegisterSource>(kind: &str, src: &S, c: &GxConn, unit: u8) -> Result<Map<String, Value>, String> {
    match kind {
        "evcharger" => read_evcharger(src, c, unit).await,
        "heatpump" => read_heatpump(src, c, unit).await,
        "acload" => read_acload(src, c, unit).await,
        other => Err(format!("unbekannte Geräteart {other}")),
    }
}

fn name_reg(kind: &str) -> Option<u16> {
    match kind {
        "evcharger" => Some(3840),
        "heatpump" => Some(5510),
        "acload" => Some(3940),
        _ => None,
    }
}

#[derive(Debug, Default)]
struct St {
    scanned_at: Option<String>,
    scanning: bool,
    scan_error: Option<String>,
    devices: Vec<Map<String, Value>>,
    /// Zählt jedes Ersetzen der Liste durch `scan()`: ein laufendes `refresh()` schreibt danach wie Node nur noch in
    /// die alten (verwaisten) Objekte, also nirgends hin.
    generation: u64,
}

/// Quelle des Dienstes (`source()`): nur Victron (oder ohne Hersteller) über Modbus mit Host.
pub fn source_of(cfg: &Value, transport_is_modbus: bool) -> Option<GxConn> {
    let man = cfg.get("manufacturer");
    if dvhub_config::js::truthy(man) && man.and_then(Value::as_str) != Some("victron") {
        return None;
    }
    let v = cfg.get("victron");
    let host = v.and_then(|v| v.get("host"));
    if !dvhub_config::js::truthy(host) || !transport_is_modbus {
        return None;
    }
    let num = |k: &str| {
        let x = dvhub_config::js::to_number(v.and_then(|v| v.get(k)));
        (x.is_finite() && x > 0.0).then_some(x)
    };
    Some(GxConn::new(&dvhub_config::js::to_js_string(host), num("port").map(|p| p as u16), num("timeoutMs").map(|t| t as u64)))
}

/// Der Dienst (`createVictronGxDevices`).
pub struct GxDevices<S: RegisterSource> {
    src: S,
    st: Mutex<St>,
    refreshing: Mutex<bool>,
    now_ms: Arc<dyn Fn() -> i64 + Send + Sync>,
    /// `pushLog` (Ereignis, Details).
    log: Arc<dyn Fn(&str, Value) + Send + Sync>,
    /// Art und Unit der gefundenen Geräte für das synchrone `findUnit` (Port `VictronGxUnits`), mit `st.devices`
    /// zusammen gesetzt.
    units: std::sync::RwLock<Vec<(String, u8)>>,
}

fn device_key(d: &Map<String, Value>) -> String {
    format!("{}:{}", d.get("kind").and_then(Value::as_str).unwrap_or(""), d.get("unitId").map(|u| u.to_string()).unwrap_or_default())
}

impl<S: RegisterSource> GxDevices<S> {
    pub fn new(src: S, now_ms: Arc<dyn Fn() -> i64 + Send + Sync>, log: Arc<dyn Fn(&str, Value) + Send + Sync>) -> Self {
        Self { src, st: Mutex::new(St::default()), refreshing: Mutex::new(false), now_ms, log, units: std::sync::RwLock::new(Vec::new()) }
    }

    fn iso_now(&self) -> String {
        dvhub_types::tz::iso_string((self.now_ms)() as f64).unwrap_or_default()
    }

    /// `scan()`: `{ skipped }`, `{ ok: true, devices }` oder `{ ok: false, error }`.
    pub async fn scan(&self, source: Option<GxConn>) -> Value {
        let Some(c) = source else { return json!({ "skipped": "source_unsupported" }) };
        {
            let mut st = self.st.lock().await;
            if st.scanning {
                return json!({ "skipped": "busy" });
            }
            st.scanning = true;
        }
        let res = scan_gx_services(&self.src, &c, &gx_scan_units(), &GX_PROBES, false).await;
        let key = device_key;
        let out = match res {
            Ok(found) => {
                // Node hält Verweise auf die alten Objekte (`prev`) und kopiert sie erst beim Anlegen (`{...old}`):
                // Werte, die ein gleichzeitiges `refresh()` bis dahin schreibt, kommen mit.
                let mut devices = Vec::new();
                for f in found {
                    let k = format!("{}:{}", f.kind, f.unit_id);
                    let mut name = self.device_copy(&k).await.and_then(|o| o.get("name").cloned()).unwrap_or(Value::Null);
                    if name.is_null()
                        && let Some(reg) = name_reg(&f.kind)
                    {
                        let regs = try_read(&self.src, &c, f.unit_id, reg, 8).await;
                        name = regs_to_text(regs.as_deref()).map_or(Value::Null, Value::String);
                    }
                    let mut d = self.device_copy(&k).await.unwrap_or_default();
                    d.insert("kind".into(), Value::String(f.kind.clone()));
                    d.insert("unitId".into(), Value::from(f.unit_id));
                    d.insert("label".into(), kind_label(&f.kind).map_or(Value::Null, |l| Value::String(l.into())));
                    d.insert("name".into(), name);
                    devices.push(d);
                }
                let after: Vec<String> = devices.iter().map(key).collect();
                let count = devices.len();
                let mut st = self.st.lock().await;
                let before: Vec<String> = st.devices.iter().map(key).collect();
                if let Ok(mut u) = self.units.write() {
                    *u = devices
                        .iter()
                        .map(|d| {
                            let kind = d.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
                            (kind, d.get("unitId").and_then(Value::as_u64).unwrap_or(0) as u8)
                        })
                        .collect();
                }
                st.devices = devices;
                st.generation += 1;
                st.scanned_at = Some(self.iso_now());
                st.scan_error = None;
                if before != after {
                    let s = after.join(",");
                    (self.log)("victron_gx_devices_found", json!({ "devices": if s.is_empty() { "keine".to_string() } else { s } }));
                }
                json!({ "ok": true, "devices": count })
            }
            Err(e) => {
                self.st.lock().await.scan_error = Some(e.clone());
                json!({ "ok": false, "error": e })
            }
        };
        self.st.lock().await.scanning = false;
        out
    }

    /// `refresh()`: Werte der gefundenen Geräte lesen (Fehler je Gerät in `error`).
    pub async fn refresh(&self, source: Option<GxConn>) {
        let Some(c) = source else { return };
        {
            let mut r = self.refreshing.lock().await;
            if *r || self.st.lock().await.devices.is_empty() {
                return;
            }
            *r = true;
        }
        // Node `for (const d of st.devices) Object.assign(d, …)`: jedes Gerät sofort sichtbar; ersetzt ein `scan()`
        // die Liste unterwegs, gehen die weiteren Werte wie in Node an die verwaisten alten Objekte (verloren).
        let (devices, generation) = {
            let st = self.st.lock().await;
            (
                st.devices
                    .iter()
                    .map(|d| {
                        (
                            d.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
                            d.get("unitId").and_then(Value::as_u64).unwrap_or(0) as u8,
                        )
                    })
                    .collect::<Vec<_>>(),
                st.generation,
            )
        };
        for (i, (kind, unit)) in devices.into_iter().enumerate() {
            let res = read_kind(&kind, &self.src, &c, unit).await;
            let at = self.iso_now();
            let mut st = self.st.lock().await;
            if st.generation != generation {
                continue;
            }
            let Some(d) = st.devices.get_mut(i) else { continue };
            match res {
                Ok(v) => {
                    let err = v.get("error").cloned().unwrap_or(Value::Null);
                    for (k, x) in v {
                        d.insert(k, x);
                    }
                    d.insert("at".into(), Value::String(at));
                    d.insert("error".into(), err);
                }
                Err(e) => {
                    d.insert("error".into(), Value::String(e));
                }
            }
        }
        *self.refreshing.lock().await = false;
    }

    /// `status()` für `GET /api/victron/devices`.
    pub async fn status(&self, supported: bool) -> Value {
        let st = self.st.lock().await;
        json!({
            "supported": supported,
            "scannedAt": st.scanned_at,
            "scanning": st.scanning,
            "scanError": st.scan_error,
            "devices": st.devices,
        })
    }

    /// Kopie des aktuellen Geräts `kind:unitId` (Node `{...prev.get(key)}`).
    async fn device_copy(&self, k: &str) -> Option<Map<String, Value>> {
        self.st.lock().await.devices.iter().find(|d| device_key(d) == k).cloned()
    }

    /// `findUnit(kind)`: Unit des ersten Geräts dieser Art (synchron wie Node, für den Port `VictronGxUnits`).
    pub fn find_unit(&self, kind: &str) -> Option<u8> {
        self.units.read().ok()?.iter().find(|(k, _)| k == kind).map(|(_, u)| *u)
    }
}

/// Port `ctx.ports.victron_gx` (`dvhub`): Node `ctx.victronGx.findUnit(kind)`.
pub struct GxUnitsPort<S: RegisterSource>(pub Arc<GxDevices<S>>);

impl<S: RegisterSource> dvhub_core::ports::VictronGxUnits for GxUnitsPort<S> {
    fn find_unit(&self, kind: &str) -> Option<u8> {
        self.0.find_unit(kind)
    }
}

/// Lese-Griff des Poll-Dienstes, geteilt mit dem GX-Dienst (Node: `deps.getTransport()`); der Poll-Dienst setzt ihn bei
/// jedem Neuaufbau. `None` → kein Modbus-Transport (MQTT oder noch nicht gestartet).
#[derive(Clone, Default)]
pub struct SharedReader(pub Arc<std::sync::RwLock<Option<dvhub_io::modbus::ModbusReader>>>);

impl SharedReader {
    pub fn set(&self, r: Option<dvhub_io::modbus::ModbusReader>) {
        if let Ok(mut g) = self.0.write() {
            *g = r;
        }
    }
    pub fn is_set(&self) -> bool {
        self.0.read().map(|g| g.is_some()).unwrap_or(false)
    }
}

impl RegisterSource for SharedReader {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let r = self.0.read().ok().and_then(|g| g.clone());
        let f = r.map(|r| r.start_read(&req));
        async move {
            match f {
                Some(f) => f.await.map_err(|e| e.to_string()),
                None => Err("kein Modbus-Transport".to_string()),
            }
        }
    }
}

/// Bus-Ziel des GX-Dienstes (`status`, `scan`).
pub const BUS_TARGET: &str = "victron_gx";

/// Der GX-Dienst (`ctx.victronGx`): Suche 45 s nach dem Start und alle 6 h, Werte alle 15 s; Befehle `status` und
/// `scan` (Suche + Auffrischen, wie `POST /api/victron/devices/scan`) über den Befehlsbus.
pub struct GxService {
    reader: SharedReader,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl GxService {
    pub fn new(reader: SharedReader) -> Self {
        Self { reader, tasks: std::sync::Mutex::new(Vec::new()) }
    }
}

fn ctx_source(ctx: &dvhub_core::Ctx, reader: &SharedReader) -> Option<GxConn> {
    source_of(&ctx.config.effective(), reader.is_set())
}

#[async_trait::async_trait]
impl dvhub_core::Service for GxService {
    fn name(&self) -> &'static str {
        "victron_gx"
    }
    fn phase(&self) -> dvhub_core::service::Phase {
        dvhub_core::service::Phase::Readers
    }
    fn stop_stage(&self) -> dvhub_core::service::StopStage {
        dvhub_core::service::StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: dvhub_core::Ctx) -> anyhow::Result<()> {
        let mut inbox = ctx.bus.register(BUS_TARGET, 8).map_err(|e| anyhow::anyhow!("{e}"))?;
        let clock = ctx.clock.clone();
        let events = ctx.events.clone();
        let gx = Arc::new(GxDevices::new(
            self.reader.clone(),
            Arc::new(move || clock.now_ms()),
            Arc::new(move |e: &str, d: Value| events.push(e, d, dvhub_core::events::Severity::Info)),
        ));
        ctx.ports.victron_gx.install(Arc::new(GxUnitsPort(gx.clone())));
        let mut tasks = Vec::new();
        // Befehle.
        {
            let (gx, ctx, reader) = (gx.clone(), ctx.clone(), self.reader.clone());
            tasks.push(tokio::spawn(async move {
                while let Some(env) = inbox.recv().await {
                    let (gx, ctx, reader) = (gx.clone(), ctx.clone(), reader.clone());
                    tokio::spawn(async move {
                        let supported = ctx_source(&ctx, &reader).is_some();
                        let reply = match env.cmd.name.as_str() {
                            "status" => Ok(gx.status(supported).await),
                            "scan" => {
                                let result = gx.scan(ctx_source(&ctx, &reader)).await;
                                gx.refresh(ctx_source(&ctx, &reader)).await;
                                let supported = ctx_source(&ctx, &reader).is_some();
                                Ok(json!({ "result": result, "status": gx.status(supported).await }))
                            }
                            // Node `ctx.victronGx.findUnit(kind)`: `{ "kind": "evcharger" }` → Unit oder null.
                            "findUnit" => {
                                let kind = env.cmd.payload.get("kind").and_then(Value::as_str).unwrap_or_default().to_string();
                                Ok(gx.find_unit(&kind).map_or(Value::Null, |u| json!(u)))
                            }
                            other => Err(dvhub_core::CommandError::UnknownCommand(other.into())),
                        };
                        env.respond(reply);
                    });
                }
            }));
        }
        // Takte (Node: setTimeout 45 s → scan+refresh, setInterval 15 s refresh, setInterval 6 h scan).
        {
            let (g, ctx2, reader) = (gx.clone(), ctx.clone(), self.reader.clone());
            tasks.push(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(FIRST_SCAN_DELAY_MS)).await;
                g.scan(ctx_source(&ctx2, &reader)).await;
                g.refresh(ctx_source(&ctx2, &reader)).await;
            }));
            let (g, ctx2, reader) = (gx.clone(), ctx.clone(), self.reader.clone());
            tasks.push(tokio::spawn(async move {
                let mut iv = tokio::time::interval_at(
                    tokio::time::Instant::now() + std::time::Duration::from_millis(GX_DEVICES_REFRESH_MS),
                    std::time::Duration::from_millis(GX_DEVICES_REFRESH_MS),
                );
                loop {
                    iv.tick().await;
                    g.refresh(ctx_source(&ctx2, &reader)).await;
                }
            }));
            let (g, ctx2, reader) = (gx.clone(), ctx.clone(), self.reader.clone());
            tasks.push(tokio::spawn(async move {
                let mut iv = tokio::time::interval_at(
                    tokio::time::Instant::now() + std::time::Duration::from_millis(GX_DEVICES_RESCAN_MS),
                    std::time::Duration::from_millis(GX_DEVICES_RESCAN_MS),
                );
                loop {
                    iv.tick().await;
                    g.scan(ctx_source(&ctx2, &reader)).await;
                }
            }));
        }
        self.tasks.lock().map_err(|_| anyhow::anyhow!("lock"))?.extend(tasks);
        Ok(())
    }

    async fn stop(&self) {
        if let Ok(mut t) = self.tasks.lock() {
            for h in t.drain(..) {
                h.abort();
            }
        }
    }
}
