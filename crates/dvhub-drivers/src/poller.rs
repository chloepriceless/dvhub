//! Ein Poll-Durchlauf wie `pollMeter()` in polling.js @ 84694cce (Modbus-Zweig), nur lesend.
//!
//! Nachgebaut: Zähler in allen Layouts (Summenpfad 3×s16 und SunSpec-float32 mit `meter.scale`/`sign` (E3a),
//! 32-bit-Zähler mit 8 Registern, `notAvailableRaw` und Ersatzregister `fallback` (stündlich erneut), Zähler als
//! Lesepunkt `layout: point` mit Phasen (E3b)), Vorzeichen nach `gridPositiveMeans`, `dvRegs`, Punkte über die
//! Lese-Engine ([`crate::point_read`]: `combine`, `split`, `sfAddress`, `direction`, `notAvailableRaw`, `sign`) in
//! Node-Reihenfolge gleichzeitig angestoßen (die Verbindung serialisiert), Gerätegrenzen (E13), `pollEveryMs`,
//! abgeschaltete Punkte (Fehler/PV-Wert verwerfen), bewusst geleerte Punkte (`unknownFields`, E8), SunSpec-Punkte
//! ohne Adresse überspringen, Frische-Stempel `fieldUpdatedAt` nur bei Erfolg, DV-Rücklesungen, abgeleitete Größen
//! (PV AC/gesamt, Bezug/Einspeisung, Laden/Entladen, Hauslast `pv_plus_grid` und `energy_balance` nach E6,
//! Energieflüsse ohne zweite GX), Netzspannung alle 30 s im Hintergrund, Backoff `min(30 s, base × 1,5^(n−3))` ab
//! 3 Fehlern. Seit P3d: Kennungsprobe vor dem Takt mit Ausblenden (E10), atomare Lesungen der Lese-Engine (E7, die
//! Taktung selbst liegt im Modbus-Client), Sungrow lesend (Erkennung, Info-Block, Zustand, Netzspannung, zweiter WR
//! über einen eigenen Leser, System-Telemetrie).
//!
//! 84694cce: Takte und Wiederholungen monoton (A24/A26: `pollEveryMs`, SunSpec-Suche, Sungrow-Erkennung/BDC/Info,
//! Ersatzregister des Zählers, Lasthalten, Netzspannung) über [`Clock::mono`]; Messwert-Stempel bekommen eine
//! unsichtbare monotone Marke (`*_mono`, nie im JSON). Kennungsregister (`identify.kind = "register"`,
//! [`crate::register_identify`]), Model 160 über `parse_m160_modules` mit MPPT-Reihen (`victron.mppt`) und die
//! Plausibilität des Master-Ladestands im Zwei-WR-Betrieb (M37, `sungrowSocUncertain`).
//!
//! MQTT-Zweig: Zähler aus `readGrid` (Bezug positiv, fehlt/veraltet → Zählerfehler mit Backoff),
//! Punkte und DV-Rücklesungen über `readPoint` mit Empfangszeit (`fieldSourceAt`, `meter.sourceAt`, monoton),
//! Netzspannung aus `readGridVoltage` je Takt; Kennungsprobe, Geräteerkennung, SunSpec und Model 160 nur Modbus.
//!
//! SPiNE-HTTP-Zähler (EnergyLink One, `meter.readType = "spine-http"`): `GET /rpc/EM.GetStatus`, Netzspannung daraus.
//!
//! Noch nicht (im Bericht gelistet): Alarme, Einfrier-/Sollwert-Wächter, Netzanteil,
//! Netzanschluss-Takt, Energie-Integrale, zweite GX, Unit-Suche der Netzspannung.

use crate::decode::decode_float32;
use crate::identity::{self, HIDDEN_REASON, IDENTITY_PROBE_RETRY_MS, ProbeState, Status};

/// Zählerfehler-Text für Profile ohne Netzzähler (`meter.absent: true`).
pub const METER_ABSENT_REASON: &str = "Profil ohne Netzzähler — Netzwerte kommen nicht aus diesem Gerät";
use crate::plan::{PV_POINT_FIELDS, PollPlan, ReadBase, TransportKind};
use crate::point_read::{self, Conf, ReadCtx, ReadError, is_low_word_first};
use crate::register_identify::{self, RegisterDevice};
use crate::sungrow::{self, SecondState, SocCheck, SocGuard, SungrowDevice};
use dvhub_config::js::{nullish, to_js_string, to_number, truthy};
use dvhub_io::modbus::ReadRequest;
use dvhub_types::Clock;
use dvhub_types::js::{js_u16, math_round, round_fixed, s16};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::Instant;

/// Quelle für Registerwörter: echter Modbus-Lese-Griff oder Replay/Fake.
///
/// Vertrag: `read` reiht die Anfrage **beim Aufruf** ein (nicht erst beim ersten Poll des Futures).
/// So entspricht die Reihenfolge der Aufrufe der Reihenfolge auf dem Draht – wie `Promise.all` in
/// `pollMeter()`, wo alle `pollPoint`-Aufrufe synchron ihr `mbRequest` in die Warteschlange stellen.
pub trait RegisterSource: Clone + Send + Sync + 'static {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static;

    /// Atomare Lesung (Node `mbRequest(conf, { atomic: true })`, E7): ein Messzeitpunkt, den der Transport nie nach
    /// `maxRegistersPerRequest` zerlegt – über dem Deckel ein Lesefehler ([`dvhub_io::modbus::is_atomic_over_cap`]).
    /// Jede Lesung der Lese-Engine ist atomar. Quellen ohne Registerdeckel (Replay, Fakes) lesen wie [`read`](Self::read).
    fn read_atomic(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.read(req)
    }
}

impl RegisterSource for dvhub_io::modbus::ModbusReader {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let f = self.start_read(&req);
        async move { f.await.map_err(|e| e.to_string()) }
    }

    fn read_atomic(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        let f = self.start_read_atomic(&req);
        async move { f.await.map_err(|e| e.to_string()) }
    }
}

/// Zählt Anfragen, Fehler und die längste Antwortzeit eines Durchlaufs (Messbetrieb).
#[derive(Clone)]
struct Counted<S> {
    inner: S,
    stats: Arc<Stats>,
}

#[derive(Default)]
struct Stats {
    requests: AtomicU32,
    max_us: AtomicU64,
}

impl<S: RegisterSource> Counted<S> {
    fn count<F: Future<Output = Result<Vec<u16>, String>> + Send + 'static>(
        &self,
        f: F,
    ) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static + use<S, F> {
        self.stats.requests.fetch_add(1, Ordering::Relaxed);
        let t = Instant::now();
        let stats = self.stats.clone();
        async move {
            let r = f.await;
            stats.max_us.fetch_max(t.elapsed().as_micros() as u64, Ordering::Relaxed);
            r
        }
    }
}

impl<S: RegisterSource> RegisterSource for Counted<S> {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.count(self.inner.read(req))
    }

    fn read_atomic(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.count(self.inner.read_atomic(req))
    }
}

/// Quelle ohne atomare Lesungen: DV-Rücklesungen liest Node mit `transport.mbRequest(conf)` (ohne `atomic`).
#[derive(Clone)]
struct Plain<S>(S);

impl<S: RegisterSource> RegisterSource for Plain<S> {
    fn read(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.0.read(req)
    }

    fn read_atomic(&self, req: ReadRequest) -> impl Future<Output = Result<Vec<u16>, String>> + Send + 'static {
        self.0.read(req)
    }
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MeterState {
    pub ok: bool,
    pub updated_at: Option<i64>,
    /// Rohwerte je Layout: Registerwörter (3×s16, int32), dekodierte Watt `[gesamt, L1, L2, L3]` (float32,
    /// `layout: point` – nicht lesbare Phase = null).
    pub raw: Vec<Option<f64>>,
    /// Node-Schlüssel mit Unterstrichen (`state.meter.grid_l1_w`).
    #[serde(rename = "grid_l1_w")]
    pub grid_l1_w: Option<f64>,
    /// Node-Schlüssel mit Unterstrichen (`state.meter.grid_l2_w`).
    #[serde(rename = "grid_l2_w")]
    pub grid_l2_w: Option<f64>,
    /// Node-Schlüssel mit Unterstrichen (`state.meter.grid_l3_w`).
    #[serde(rename = "grid_l3_w")]
    pub grid_l3_w: Option<f64>,
    /// Node-Schlüssel mit Unterstrichen (`state.meter.grid_total_w`).
    #[serde(rename = "grid_total_w")]
    pub grid_total_w: Option<f64>,
    pub error: Option<String>,
    /// `fallback`: der Gesamtwert kam aus dem Ersatzregister (32-bit-Zähler).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// MQTT: Empfangszeit des (ältesten) Netzwerts (`state.meter.sourceAt`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_at: Option<i64>,
    pub consecutive_errors: u32,
    pub next_retry_at: Option<i64>,
    /// A24: monotone Marke zu `updated_at` (`stampMono(state.meter, 'updatedAt')`), nie im JSON.
    #[serde(skip)]
    pub updated_mono: Option<Instant>,
    /// A24: monotone Marke zu `source_at` (MQTT-Empfang), nie im JSON.
    #[serde(skip)]
    pub source_mono: Option<Instant>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GridVoltage {
    pub l1: Option<f64>,
    pub l2: Option<f64>,
    pub l3: Option<f64>,
    pub frequency_hz: Option<f64>,
    pub updated_at: Option<i64>,
    pub error: Option<String>,
    /// Quelle (`victron_modbus`, `sungrow-inverter`); Node setzt `source` und `unitId` in jedem Zweig.
    pub source: Option<String>,
    pub unit_id: Option<u8>,
    /// MQTT: Empfangszeit je Phase (`phaseAt`, Datenspende).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_at: Option<PhaseAt>,
    /// A24: monotone Marke zu `updated_at`, nie im JSON.
    #[serde(skip)]
    pub updated_mono: Option<Instant>,
}

/// Empfangszeit je Phase der MQTT-Netzspannung.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct PhaseAt {
    pub l1: Option<i64>,
    pub l2: Option<i64>,
    pub l3: Option<i64>,
}

/// Erkanntes Gerät (`state.victron.device`): Sungrow-Erkennung oder Kennungsregister.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(untagged)]
pub enum Device {
    Sungrow(Box<SungrowDevice>),
    Register(RegisterDevice),
}

/// Ein PV-String aus Model 160 (`state.victron.mppt[]`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MpptEntry {
    pub n: u16,
    pub w: f64,
    pub v: Option<f64>,
    pub a: Option<f64>,
    pub wh: Option<f64>,
}

/// M37: welcher Ladestand unsicher ist (`state.victron.sungrowSocUncertain`, Grund oder `null`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SocUncertain {
    pub master: Option<String>,
    pub slave: Option<String>,
}

/// Akku der zweiten GX in der Flussaufteilung (Node `polling.js:1750–1759`).
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SecondBattery {
    pub second_battery_charge_w: f64,
    pub second_battery_discharge_w: f64,
    pub second_solar_to_battery_w: f64,
    pub second_grid_to_battery_w: f64,
    pub second_battery_to_grid_w: f64,
    pub second_battery_direct_use_w: f64,
    pub second_battery_soc_pct: f64,
    /// Gegenläufige Akkus: Leistung von Akku zu Akku, weder Netzbezug noch Hausversorgung.
    pub battery_to_second_battery_w: f64,
    pub second_battery_to_battery_w: f64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VictronState {
    /// Gelesene Punkte (`state.victron[name]`), `None` = null.
    pub values: BTreeMap<String, Option<f64>>,
    pub field_updated_at: BTreeMap<String, i64>,
    pub field_source_at: BTreeMap<String, i64>,
    /// A24: monotone Marken zu `field_updated_at` / `field_source_at` (nie im JSON).
    #[serde(skip)]
    pub field_updated_mono: BTreeMap<String, Instant>,
    #[serde(skip)]
    pub field_source_mono: BTreeMap<String, Instant>,
    pub errors: BTreeMap<String, String>,
    /// Bewusst geleerte Punkte (unbekannte Richtung E8), sortiert; nur solange nicht leer (`unknownFields`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unknown_fields: Vec<String>,
    pub updated_at: Option<i64>,
    pub pv_ac_w: f64,
    pub pv_total_w: f64,
    pub grid_import_w: f64,
    pub grid_export_w: f64,
    pub battery_charge_w: f64,
    pub battery_discharge_w: f64,
    pub self_consumption_derived: bool,
    pub solar_direct_use_w: f64,
    pub solar_to_battery_w: f64,
    pub solar_to_grid_w: f64,
    pub grid_direct_use_w: f64,
    pub grid_to_battery_w: f64,
    pub battery_direct_use_w: f64,
    pub battery_to_grid_w: f64,
    /// Zweite GX einbezogen: Hauslast wie gemessen, vor Abzug ihres Akkus.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_consumption_measured_w: Option<f64>,
    /// Anteile des zweiten Akkus; `None` = keine zweite GX einbezogen (Felder dann null).
    #[serde(flatten)]
    pub second_battery: Option<SecondBattery>,
    pub grid_voltage: Option<GridVoltage>,
    /// E10: Ergebnis der Kennungsprobe (`state.victron.identityProbe`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_probe: Option<ProbeState>,
    /// Geräteerkennung (`state.victron.device`): Sungrow mit Info-Block und Gerätegrenzen oder Kennungsregister.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<Device>,
    /// Model 160: PV-Strings je Takt (`state.victron.mppt`, nur mit `points.mppt.derive = "m160_mppt"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mppt: Option<Vec<MpptEntry>>,
    /// M37: Ladestand eines WR unsicher (Zwei-WR-Betrieb).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_soc_uncertain: Option<SocUncertain>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_soc_raw_pct: Option<f64>,
    /// Sungrow: Betriebszustand des Masters je Takt (`runningState`, Text, Notladung 0x4001).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_state: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running_state_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub emergency_charge: Option<bool>,
    /// Zwei Sungrow-WR: Master-Rohwerte, SoC-Boden, System-Summen und Anzeige des zweiten WR.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_battery_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_pv_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_soc_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soc_floor_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_master_load_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_system_pv_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_system_battery_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_system_load_w: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sungrow_second: Option<sungrow::SecondView>,
}

impl MeterState {
    /// Anfangszustand wie `server.js` (`meter: { ok:false, updatedAt:0, grid_*_w: 0 … }`).
    pub fn node_initial() -> Self {
        Self {
            ok: false,
            updated_at: Some(0),
            grid_l1_w: Some(0.0),
            grid_l2_w: Some(0.0),
            grid_l3_w: Some(0.0),
            grid_total_w: Some(0.0),
            ..Default::default()
        }
    }
}

impl VictronState {
    pub fn num(&self, name: &str) -> f64 {
        // JS `Number(state.victron[name] || 0)` (NaN ist falsy)
        self.values.get(name).copied().flatten().filter(|x| !x.is_nan()).unwrap_or(0.0)
    }
    fn get(&self, name: &str) -> Option<f64> {
        self.values.get(name).copied().flatten()
    }
}

/// Ergebnis der Zählerlesung eines Takts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MeterOutcome {
    Ok,
    /// Bewusst geleert (E8 Richtung unbekannt, E10 ausgeblendet): kein Lesefehler.
    Cleared,
    Error,
}

/// Ergebnis eines Durchlaufs (für Messung und Telemetrie).
#[derive(Debug, Clone, Default, Serialize)]
pub struct CycleReport {
    pub started_ms: i64,
    pub duration_us: u64,
    /// Modbus-Anfragen des Takts (eine Lesung kann mehrere stellen: combine, Skalenfaktor, Richtung).
    pub requests: u32,
    /// Fehlgeschlagene Lesungen: Zähler (auch Dekodierfehler wie ein NaN-Gesamtwert, nicht aber ein bewusst geleerter
    /// Zähler) plus je Punkt mit Lesefehler.
    pub errors: u32,
    pub max_request_us: u64,
}

/// Bezug/Einspeisung (≥ 0) aus dem Zählerstand in der Ausgabe-Konvention (`deriveGridFlows`).
fn grid_flows(grid_total_w: Option<f64>, pos_import: bool) -> (f64, f64) {
    let grid_w = grid_total_w.filter(|x| !x.is_nan()).unwrap_or(0.0);
    ((if pos_import { grid_w } else { -grid_w }).max(0.0), (if pos_import { -grid_w } else { grid_w }).max(0.0))
}

/// Zwischenstand eines Takts. Node schreibt Zähler und Punkte sofort in `state` (pollMeter, pollPoint je Ergebnis),
/// `/api/status` sieht sie also schon während des Takts – bei Profilen mit `requestPacing` (SMA 10 s je Anfrage)
/// dauert ein Takt eine Minute. Der Dienst veröffentlicht diese Zwischenstände.
pub enum Progress<'a> {
    /// Zähler gelesen (Erfolg oder Fehler); `victron` mit Bezug/Einspeisung zum neuen Zählerstand.
    Meter { meter: &'a MeterState, victron: &'a VictronState },
    /// Ein Punkt eingetragen (Wert oder Fehler), `victron` mit `updatedAt` bis hier.
    Point { name: &'a str, victron: &'a VictronState },
}

/// Akku der zweiten GX am selben Anschluss: `(Leistung W, + = Laden; SoC %)` (Node `followerBatteryForFlow`).
/// Eingänge der Hauslast-Ableitung (`derive_house_load`).
#[derive(Clone, Copy)]
struct LoadDerive<'a> {
    load_polled: Option<bool>,
    sc_derive: Option<&'a str>,
    load_hidden: bool,
    battery_in_balance: bool,
    unknown: &'a BTreeSet<String>,
    bat: f64,
    now: i64,
    now_mono: Instant,
}

pub type FollowerFn = Arc<dyn Fn() -> Option<(f64, f64)> + Send + Sync>;

/// Empfänger der Zwischenstände.
pub type ProgressFn = Arc<dyn Fn(Progress<'_>) + Send + Sync>;

pub struct Poller<S: RegisterSource, C: Clock + Clone + 'static> {
    pub plan: PollPlan,
    /// `spineEm`: die Antwort des SPiNE-Zählers dieses Takts (für die Netzspannung), sonst `None`.
    spine_em: Option<Value>,
    pub meter: MeterState,
    pub victron: VictronState,
    /// `state.dvRegs` (Antwort an den Direktvermarkter, Plexlog-Profil).
    pub dv_regs: [u16; 5],
    source: S,
    clock: C,
    /// Lesezustand der Lese-Engine: Skalenfaktoren je Takt, Block-Merkliste je Poller.
    ctx: ReadCtx,
    /// Nullpunkt der monotonen Zeit dieses Pollers (`monoNow()` in ms = Abstand dazu).
    mono_base: Instant,
    /// `lastPointPollAt` (monoton, ms).
    last_point_poll_at: BTreeMap<String, i64>,
    /// `unknownPoints`: bewusst geleerte Punkte (E8), bis sie wieder einen Wert liefern oder abgeschaltet sind.
    unknown_points: BTreeSet<String>,
    /// `meterFallbackSince`: seit wann (monoton) der 32-bit-Zähler auf dem Ersatzregister steht (`None` = nicht).
    meter_fallback_since: Option<i64>,
    /// E10: Schlüssel (Verbindung + Probe-Block) und nächster Probe-Zeitpunkt (`identityKey`, `identityNextAt`).
    identity_key: Option<String>,
    identity_next_at: i64,
    /// Sungrow-Erkennung (monoton): Wiederholung (60 s), Info-Takt (`None` = noch nie), BDC-Nachlesen, Block-Fähigkeit
    /// der FC-3-Grenzen.
    identify_retry_at: i64,
    identify_info_at: Option<i64>,
    bdc_retry_at: i64,
    /// Kennungsregister: nächster Leseversuch (monoton, `regIdentifyRetryAt`).
    reg_identify_retry_at: i64,
    caps_limits: bool,
    caps_soc: bool,
    /// Zweiter Sungrow-WR (`state.sungrowSecond`, vom eigenen Leser [`sungrow::SungrowSecond`] gesetzt).
    sungrow_second: Arc<Mutex<Option<SecondState>>>,
    follower: Option<FollowerFn>,
    /// `_sungrowLoadHold`: letzte gültige Systemlast (W, Wanduhr, monotone Marke).
    load_hold: Option<(f64, i64, Instant)>,
    /// M37: Plausibilität des Master-Ladestands, letzte geprüfte Lesung (`sungrowMasterSocLast`: Wert, Grund, roh) und
    /// „ohne Wert“ (`sungrowMasterSocUnknown`).
    soc_guard: Arc<Mutex<SocGuard>>,
    soc_guard_base: Instant,
    soc_last: Option<(Option<f64>, Option<&'static str>, Option<f64>)>,
    soc_unknown: bool,
    /// SunSpec-Scan: nächster Versuch je Verbindung (`sunspecRetryAt`, 60 s, monoton) und Modellbasis M160 auf `victron.*`
    /// (`state.ctrl._sunspecM160`).
    sunspec_retry_at: BTreeMap<String, i64>,
    m160: Option<crate::sunspec::Model>,
    /// Netzspannung: nächster Modbus-Takt (monoton, `nextModbusAt`).
    gv_next_at: i64,
    gv_running: Arc<Mutex<bool>>,
    gv_result: Arc<Mutex<Option<GridVoltage>>>,
    gv_task: Option<tokio::task::JoinHandle<()>>,
    gv_search: Arc<Mutex<Option<crate::grid_voltage::VictronGridSearch>>>,
    gv_logs: Arc<Mutex<Vec<(String, Value)>>>,
    /// MQTT-Transport (`transport.type === 'mqtt'`), sonst `None`.
    mqtt: Option<dvhub_io::mqtt::MqttTransport>,
    progress: Option<ProgressFn>,
}

const MAX_BACKOFF_MS: f64 = 30_000.0;
const BACKOFF_THRESHOLD: u32 = 3;
pub const GRID_VOLTAGE_POLL_MS: i64 = 30_000;
pub const GRID_VOLTAGE_FIRST_DELAY_MS: i64 = 10_000;
/// `METER_PRIMARY_RETRY_MS`: auf dem Ersatzregister wird der 8er-Block stündlich erneut versucht.
pub const METER_PRIMARY_RETRY_MS: i64 = 3_600_000;

/// Zählerstand eines Layouts vor der Ausgabe-Konvention.
struct MeterReading {
    l1: Option<f64>,
    l2: Option<f64>,
    l3: Option<f64>,
    total: f64,
    raw: Vec<Option<f64>>,
    source: Option<String>,
}

/// `meterFactor(m, label)`: scale × (sign < 0 ? −1 : 1); nicht endlich → Fehler.
fn meter_factor(m: &Conf, label: &str) -> Result<f64, ReadError> {
    let scale = match m.get("scale") {
        None | Some(Value::Null) => 1.0,
        v => to_number(v),
    };
    let sign = if !nullish(m.get("sign")) && to_number(m.get("sign")) < 0.0 { -1.0 } else { 1.0 };
    let k = scale * sign;
    if !k.is_finite() {
        let shown = match m.get("scale") {
            None => "undefined".to_string(),
            v => to_js_string(v),
        };
        return Err(format!("{label}.scale ungültig ({shown})").into());
    }
    Ok(k)
}

/// `scaledGridW(x, k, sign)`: `(Math.round(x * k) * sign) || 0`.
fn scaled_grid_w(x: f64, k: f64, sign: f64) -> f64 {
    let v = math_round(x * k) * sign;
    if v == 0.0 || v.is_nan() { 0.0 } else { v }
}

/// `x || 0` für Zahlen.
fn or_zero(x: f64) -> f64 {
    if x == 0.0 || x.is_nan() { 0.0 } else { x }
}

fn regs_raw(regs: &[u16]) -> Vec<Option<f64>> {
    regs.iter().map(|&x| Some(f64::from(x))).collect()
}

/// `decodeInt32Words(words, le, notAvailable)` (vorzeichenbehaftet).
fn decode_int32_words(words: &[u16], le: bool, not_available: &[f64]) -> Option<f64> {
    let (hi, lo) = if le { (words[1], words[0]) } else { (words[0], words[1]) };
    let mut raw = f64::from(hi) * 65536.0 + f64::from(lo);
    if not_available.contains(&raw) {
        return None;
    }
    if raw > 2_147_483_647.0 {
        raw -= 4_294_967_296.0;
    }
    Some(raw)
}

/// `/^modbus exception (1|2)\b/`.
fn is_exception_1_or_2(msg: &str) -> bool {
    let Some(rest) = msg.strip_prefix("modbus exception ") else { return false };
    let mut ch = rest.chars();
    matches!(ch.next(), Some('1' | '2')) && ch.next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

/// Name, Ergebnis, Ende (Wanduhr, monoton), MQTT-Empfangszeit (Wanduhr, monotone Marke), DV-Rücklesung.
type PointResult = (String, Result<Option<f64>, ReadError>, i64, Instant, Option<(i64, Option<Instant>)>, bool);

/// Ergebnis von `pollPoint` für Hauslast und Ladestand (`loadPolled`, `socPolled`).
#[derive(Debug, Clone, Copy)]
struct Polled {
    load: Option<bool>,
    soc: Option<bool>,
}

impl Polled {
    fn set(&mut self, name: &str, v: Option<bool>) {
        match name {
            "selfConsumptionW" => self.load = v,
            "soc" => self.soc = v,
            _ => {}
        }
    }
}

impl<S: RegisterSource, C: Clock + Clone + 'static> Poller<S, C> {
    pub fn new(plan: PollPlan, source: S, clock: C) -> Self {
        let mono_base = clock.mono();
        Self {
            plan,
            spine_em: None,
            meter: MeterState::node_initial(),
            victron: VictronState::default(),
            dv_regs: [0; 5],
            source,
            clock,
            ctx: ReadCtx::new(),
            mono_base,
            last_point_poll_at: BTreeMap::new(),
            unknown_points: BTreeSet::new(),
            meter_fallback_since: None,
            identity_key: None,
            identity_next_at: 0,
            identify_retry_at: 0,
            identify_info_at: None,
            bdc_retry_at: 0,
            reg_identify_retry_at: 0,
            caps_limits: true,
            caps_soc: true,
            sungrow_second: Arc::new(Mutex::new(None)),
            follower: None,
            load_hold: None,
            soc_guard: Arc::new(Mutex::new(SocGuard::default())),
            soc_guard_base: mono_base,
            soc_last: None,
            soc_unknown: false,
            sunspec_retry_at: BTreeMap::new(),
            m160: None,
            gv_next_at: GRID_VOLTAGE_FIRST_DELAY_MS,
            gv_running: Arc::new(Mutex::new(false)),
            gv_result: Arc::new(Mutex::new(None)),
            gv_task: None,
            gv_search: Arc::new(Mutex::new(Some(Default::default()))),
            gv_logs: Arc::new(Mutex::new(Vec::new())),
            mqtt: None,
            progress: None,
        }
    }

    /// Empfänger der Zwischenstände setzen (siehe [`Progress`]).
    pub fn set_progress(&mut self, f: Option<ProgressFn>) {
        self.progress = f;
    }

    /// `deriveGridFlows` direkt nach einer erfolgreichen Zählerlesung (Node polling.js 1269: mit
    /// Anfrage-Taktung liegen bis zu ~40 s bis zu den Punkten; Bezug/Einspeisung sollen zum neuen Zählerstand passen).
    /// Am Takt-Ende rechnet `derive` dasselbe noch einmal.
    fn after_meter(&mut self, outcome: MeterOutcome) {
        if outcome == MeterOutcome::Ok {
            let (gi, ge) = grid_flows(self.meter.grid_total_w, self.plan.grid_positive_is_import);
            self.victron.grid_import_w = gi;
            self.victron.grid_export_w = ge;
        }
        self.report_meter();
    }

    fn report_meter(&self) {
        if let Some(f) = &self.progress {
            f(Progress::Meter { meter: &self.meter, victron: &self.victron });
        }
    }

    /// MQTT-Transport setzen (Plan mit `victron.transport = "mqtt"`).
    pub fn set_mqtt(&mut self, t: Option<dvhub_io::mqtt::MqttTransport>) {
        self.mqtt = t;
    }

    /// Schreibpunkte (`controlWrite.<name>`), deren SunSpec-Adresse der Scan aufgelöst (oder deren Modell er nicht
    /// gefunden und die er abgeschaltet) hat. Node schreibt beides in dasselbe `cfg`-Objekt, das der Regler liest.
    pub fn resolved_write_points(&self) -> serde_json::Map<String, Value> {
        self.plan.sunspec_write_slots.iter().map(|(n, c)| (n.clone(), Value::Object(c.clone()))).collect()
    }

    pub fn mqtt(&self) -> Option<&dvhub_io::mqtt::MqttTransport> {
        self.mqtt.as_ref()
    }

    /// Verzögerung bis zum nächsten Durchlauf (`pollMeterWithBackoff`).
    ///
    /// Node plant mit `setTimeout(…, base × 1,5^n)`; Nodes Zeitgeber schneidet einen gebrochenen Wert ab
    /// (`internal/timers` `insert`: `MathTrunc`, 15 187,5 → 15 187 ms) – hier ebenso.
    pub fn next_delay_ms(&self) -> u64 {
        let base = self.plan.poll_ms as f64;
        let ce = self.meter.consecutive_errors;
        let d = if ce >= BACKOFF_THRESHOLD {
            let power = ce.saturating_sub(BACKOFF_THRESHOLD);
            MAX_BACKOFF_MS.min(base * 1.5f64.powi(power as i32))
        } else {
            base
        };
        d as u64
    }

    /// `monoNow()`: monotone Zeit dieses Pollers in ms (Abstand zum Start, nie rückwärts).
    pub fn mono_ms(&self) -> i64 {
        i64::try_from(self.clock.mono().saturating_duration_since(self.mono_base).as_millis()).unwrap_or(i64::MAX)
    }

    fn clock_fn(&self) -> impl Fn() -> i64 + Send + 'static {
        let c = self.clock.clone();
        move || c.now_ms()
    }

    fn counted(&self, stats: &Arc<Stats>) -> Counted<S> {
        Counted { inner: self.source.clone(), stats: stats.clone() }
    }

    /// Auf laufende Hintergrund-Lesungen warten und übernehmen (Replay: vor dem Weiterstellen der Uhr).
    pub async fn settle(&mut self) {
        if let Some(h) = self.gv_task.take() {
            let _ = h.await;
        }
        self.apply_background();
    }

    /// Ergebnisse von Hintergrund-Lesungen (Netzspannung) in den Zustand übernehmen.
    /// Protokollzeilen der Hintergrund-Läufe (Netzspannung: `victron_grid_meter_*`) abholen (Node `pushLog`).
    pub fn take_logs(&self) -> Vec<(String, Value)> {
        self.gv_logs.lock().map(|mut l| std::mem::take(&mut *l)).unwrap_or_default()
    }

    pub fn apply_background(&mut self) {
        if let Ok(g) = self.gv_result.lock()
            && let Some(gv) = g.as_ref()
        {
            self.victron.grid_voltage = Some(gv.clone());
        }
    }

    /// Ein Durchlauf. Gibt Messdaten zurück; Zustand liegt in `self.meter` / `self.victron`.
    pub async fn poll_once(&mut self) -> CycleReport {
        self.apply_background();
        let t0 = Instant::now();
        let started_ms = self.clock.now_ms();
        let mut rep = CycleReport { started_ms, ..Default::default() };
        if self.plan.transport == TransportKind::Mqtt {
            // MQTT (polling.js `transport.type === 'mqtt'`): Kennungsprobe und Geräteerkennung gibt es nur über Modbus.
            self.ctx.new_cycle();
            self.victron.identity_probe = None;
            self.identity_key = None;
            self.victron.device = None;
            self.spine_em = None;
            let outcome = if self.spine_meter() {
                let stats = Arc::new(Stats::default());
                self.poll_meter(&stats).await
            } else {
                self.poll_meter_mqtt()
            };
            if outcome == MeterOutcome::Error {
                rep.errors += 1;
            }
            self.after_meter(outcome);
            let stats = Arc::new(Stats::default());
            let (polled, point_errors) = self.poll_points(&stats).await;
            rep.errors += point_errors;
            self.derive(polled.load, polled.soc);
            if !self.grid_voltage_spine() {
                self.grid_voltage_mqtt();
            }
            rep.duration_us = t0.elapsed().as_micros() as u64;
            let delay = self.next_delay_ms();
            self.meter.next_retry_at = Some(self.clock.now_ms() + delay as i64);
            return rep;
        }
        // cycleSfCache = new Map(): Skalenfaktoren gelten je Takt.
        self.ctx.new_cycle();
        let stats = Arc::new(Stats::default());
        // E10: Kennungsprobe vor dem ersten Wert des Takts (ohne Profilblock keine Anfrage).
        self.ensure_identity_probed(&stats).await;
        self.ensure_sunspec_resolved(&stats).await;
        // Sungrow: Geräteerkennung/Info-Takt und Betriebszustand des Masters (wie pollMeter, vor dem Zähler).
        self.ensure_device_identified(&stats).await;
        self.read_master_running_state(&stats).await;
        self.spine_em = None;
        let outcome = self.poll_meter(&stats).await;
        if outcome == MeterOutcome::Error {
            rep.errors += 1;
        }
        self.after_meter(outcome);
        let (polled, point_errors) = self.poll_points(&stats).await;
        rep.errors += point_errors;
        self.derive_m160(&stats).await;
        self.derive(polled.load, polled.soc);
        if !self.grid_voltage_spine() {
            self.grid_voltage_tick();
        }
        self.apply_background();
        rep.requests = stats.requests.load(Ordering::Relaxed);
        rep.max_request_us = stats.max_us.load(Ordering::Relaxed);
        rep.duration_us = t0.elapsed().as_micros() as u64;
        let delay = self.next_delay_ms();
        self.meter.next_retry_at = Some(self.clock.now_ms() + delay as i64);
        rep
    }

    /// `identityHiddenReason(name)`: Kennungsprobe passt nicht und das Profil nennt diesen Wert.
    fn hidden(&self, name: &str) -> bool {
        self.victron.identity_probe.as_ref().is_some_and(|p| p.hides(name))
    }

    /// `ensureIdentityProbed(cfg)` (polling.js @ 8c0f34ea): Probe je `everyMs` (Standard 10 min), nach „passt nicht“
    /// bzw. „nicht lesbar“ alle 60 s, nach einem Wechsel von Verbindung oder Probe-Block sofort. Ein nicht lesbarer
    /// Nachtest ändert ein festgestelltes Ergebnis nicht. Nie ein Fehler im Takt.
    async fn ensure_identity_probed(&mut self, stats: &Arc<Stats>) {
        let Some(raw) = self.plan.identity_probe.clone() else {
            self.victron.identity_probe = None;
            self.identity_key = None;
            return;
        };
        let c = &self.plan.victron_conn;
        let key = dvhub_config::js::stringify(Some(&Value::Array(vec![
            c.get("host").cloned().unwrap_or(Value::Null),
            c.get("port").cloned().unwrap_or(Value::Null),
            c.get("unitId").cloned().unwrap_or(Value::Null),
            raw.clone(),
        ])));
        if self.identity_key.as_deref() != Some(key.as_str()) {
            self.identity_key = Some(key);
            self.identity_next_at = 0;
            self.victron.identity_probe = None;
        }
        let now = self.clock.now_ms();
        if now < self.identity_next_at {
            return;
        }
        let prev = self.victron.identity_probe.clone();
        let result = match identity::normalize_identity_probe(Some(&raw)) {
            Ok(probe) => {
                let src = self.counted(stats);
                let r = identity::run_identity_probe(&probe, &src, &self.plan.victron_conn).await;
                self.identity_next_at = now + if r.status == Status::Ok { probe.every_ms } else { IDENTITY_PROBE_RETRY_MS };
                r
            }
            Err(e) => {
                self.identity_next_at = now + IDENTITY_PROBE_RETRY_MS;
                identity::invalid_result(&e)
            }
        };
        if result.status == Status::Unreadable
            && let Some(mut p) = prev.filter(|p| matches!(p.result.status, Status::Ok | Status::Mismatch))
        {
            p.recheck_error = Some(result.text);
            p.recheck_failed_at = Some(now);
            self.victron.identity_probe = Some(p);
            return;
        }
        self.victron.identity_probe = Some(ProbeState { result, checked_at: now, recheck_error: None, recheck_failed_at: None });
    }

    /// `ensureSunspecResolved(cfg)` (polling.js, B-1112/E11/E3c): `sunspec`-Einträge (Punkte, Schreibziele, Zähler,
    /// Phasen) je Verbindung gruppieren, je Gruppe höchstens alle 60 s die Modellkette scannen und die Einträge
    /// auflösen (Lesepunkte mit `sfOffset` → `sfAddress`). Ein fehlendes Modell schaltet den Eintrag ab (und bleibt
    /// ein Scan-Kandidat). Mit `m160_battery` gehört `victron.*` immer zur Scan-Runde.
    async fn ensure_sunspec_resolved(&mut self, stats: &Arc<Stats>) {
        #[derive(Clone)]
        enum Slot {
            Point(String),
            Write(usize),
            Meter,
            Phase(usize),
        }
        let v = self.plan.victron_conn.clone();
        let ep_of = |c: Option<&Conf>| {
            let mut e = Conf::new();
            for k in ["host", "port", "unitId", "timeoutMs"] {
                let x = c.and_then(|c| c.get(k)).filter(|x| !x.is_null()).or_else(|| v.get(k));
                if let Some(x) = x {
                    e.insert(k.into(), x.clone());
                }
            }
            e
        };
        let key_of = |e: &Conf| {
            let p = |k: &str| match e.get(k) {
                None | Some(Value::Null) => String::new(),
                x => to_js_string(x),
            };
            format!("{}|{}|{}", p("host"), p("port"), p("unitId"))
        };
        let mut slots: Vec<(Slot, Conf)> = Vec::new();
        for name in &self.plan.points_key_order {
            if let Some(c) = self.plan.point_confs.get(name)
                && point_read::awaits_sunspec(c)
            {
                slots.push((Slot::Point(name.clone()), ep_of(Some(c))));
            }
        }
        for (i, (_, c)) in self.plan.sunspec_write_slots.iter().enumerate() {
            if point_read::awaits_sunspec(c) {
                slots.push((Slot::Write(i), ep_of(None)));
            }
        }
        if let Some(m) = self.plan.meter_conf.as_deref() {
            if point_read::awaits_sunspec(m) {
                slots.push((Slot::Meter, ep_of(Some(m))));
            }
            if let Some(Value::Array(ph)) = m.get("phases") {
                for (i, p) in ph.iter().enumerate() {
                    if let Value::Object(pc) = p
                        && point_read::awaits_sunspec(pc)
                        && let Some(merged) = meter_phase_conf(m, p)
                    {
                        slots.push((Slot::Phase(i), ep_of(Some(&merged))));
                    }
                }
            }
        }
        if slots.is_empty() {
            return;
        }
        let victron_key = key_of(&ep_of(None));
        let mut groups: Vec<(String, Conf, Vec<Slot>)> = Vec::new();
        for (slot, ep) in slots {
            let key = key_of(&ep);
            let gi = match groups.iter().position(|g| g.0 == key) {
                Some(i) => i,
                None => {
                    groups.push((key, ep.clone(), Vec::new()));
                    groups.len() - 1
                }
            };
            let g = &mut groups[gi];
            g.2.push(slot);
            // Frist der Gruppe = die längste ihrer Einträge.
            let t = to_number(ep.get("timeoutMs"));
            let cur = to_number(g.1.get("timeoutMs"));
            // !(cur >= t) in JS: auch ein fehlender (NaN) Wert wird ersetzt.
            if t.is_finite() && t > 0.0 && (cur.is_nan() || cur < t) {
                g.1.insert("timeoutMs".into(), ep.get("timeoutMs").cloned().unwrap_or(Value::Null));
            }
        }
        let m160 = self.point_conf("batteryPowerW").and_then(|c| c.derive.as_deref()) == Some("m160_battery");
        if m160 && !groups.iter().any(|g| g.0 == victron_key) {
            groups.push((victron_key.clone(), ep_of(None), Vec::new()));
        }
        // A26: Wiederholtakt der SunSpec-Suche monoton; ein Schlüssel ohne Eintrag gilt sofort.
        let now = self.mono_ms();
        let src = self.counted(stats);
        for (key, ep, gslots) in groups {
            if self.sunspec_retry_at.get(&key).is_some_and(|at| now < *at) {
                continue;
            }
            self.sunspec_retry_at.insert(key.clone(), now + 60_000);
            let read = |address: u32, quantity: u16| {
                let mut c = ep.clone();
                c.insert("fc".into(), Value::from(3));
                let r = point_read::request(&c, f64::from(address), f64::from(quantity)).map(|req| src.read(req));
                async move {
                    match r {
                        Ok(f) => f.await,
                        Err(e) => Err(e.msg),
                    }
                }
            };
            let Ok(scan) = crate::sunspec::scan_sunspec_models(read).await else { continue };
            for slot in gslots {
                match slot {
                    Slot::Point(name) => {
                        let Some(c) = self.plan.point_confs.get(&name).cloned() else { continue };
                        let resolved = crate::sunspec::resolve_sunspec(&c, &scan).unwrap_or_else(|(c, _)| c);
                        let resolved = crate::sunspec::with_sunspec_scale_factor(resolved, &scan);
                        if let Some((_, Some(pc))) = self.plan.points.iter_mut().find(|(n, _)| *n == name) {
                            pc.address = point_read::is_address(resolved.get("address"));
                            if resolved.get("enabled") == Some(&Value::Bool(false)) {
                                pc.enabled = false;
                            }
                        }
                        self.plan.point_confs.insert(name, Arc::new(resolved));
                    }
                    Slot::Write(i) => {
                        if let Some(w) = self.plan.sunspec_write_slots.get_mut(i) {
                            w.1 = crate::sunspec::resolve_sunspec(&w.1, &scan).unwrap_or_else(|(c, _)| c);
                        }
                    }
                    Slot::Meter => {
                        if let Some(m) = self.plan.meter_conf.clone() {
                            let resolved = crate::sunspec::resolve_sunspec(&m, &scan).unwrap_or_else(|(c, _)| c);
                            self.plan.meter_conf = Some(Arc::new(crate::sunspec::with_sunspec_scale_factor(resolved, &scan)));
                        }
                    }
                    Slot::Phase(i) => {
                        if let Some(m) = self.plan.meter_conf.clone() {
                            let mut m2 = (*m).clone();
                            if let Some(Value::Array(ph)) = m2.get_mut("phases")
                                && let Some(Value::Object(pc)) = ph.get(i).cloned()
                            {
                                let resolved = crate::sunspec::resolve_sunspec(&pc, &scan).unwrap_or_else(|(c, _)| c);
                                ph[i] = Value::Object(crate::sunspec::with_sunspec_scale_factor(resolved, &scan));
                            }
                            self.plan.meter_conf = Some(Arc::new(m2));
                        }
                    }
                }
            }
            if key == victron_key {
                self.m160 = scan.by_id.get(&160).and_then(|l| l.first()).copied();
            }
        }
    }

    /// Model 160 (polling.js @ 84694cce): ein Block über die M160-Modellbasis auf `victron.*` (höchstens 125 Register)
    /// für beides – Akku (`points.batteryPowerW.derive = "m160_battery"`: DCW Lademodul − DCW Entlademodul, + = Laden)
    /// und PV-Strings (`points.mppt.derive = "m160_mppt"`: `victron.mppt`, Akku-Module und `excludeModules` ausgenommen,
    /// DCV/DCA/DCWH nur mit `logExtras`). Akku-Ausfall nach einem gültigen Wert = Lesefehler wie `pollPoint`; MPPT behält
    /// beim Lesefehler den letzten Stand (`errors.mppt`). Ausgeblendete Werte (E10) werden nicht nachgefüllt.
    async fn derive_m160(&mut self, stats: &Arc<Stats>) {
        let bp_raw = self.plan.point_confs.get("batteryPowerW").cloned();
        let mppt_raw = self.plan.mppt_conf.clone();
        let derive_of = |c: &Option<Arc<Conf>>| c.as_ref().and_then(|c| c.get("derive")).and_then(Value::as_str).map(str::to_string);
        let want_battery = derive_of(&bp_raw).as_deref() == Some("m160_battery") && !self.hidden("batteryPowerW");
        let mppt_derive = derive_of(&mppt_raw).as_deref() == Some("m160_mppt");
        let mppt_hidden = mppt_derive && self.hidden("mppt");
        if mppt_hidden && self.victron.mppt.is_some() {
            self.victron.mppt = None;
            self.victron.field_updated_at.remove("mppt");
            self.victron.field_updated_mono.remove("mppt");
        }
        let want_mppt = mppt_derive && !mppt_hidden;
        if !(want_battery || want_mppt) {
            return;
        }
        let Some(m160) = self.m160 else { return };
        let module = |k: &str, d: f64| match bp_raw.as_ref().and_then(|c| c.get(k)) {
            None | Some(Value::Null) => d,
            v => to_number(v),
        };
        let (ch, dis) = (module("chargeModule", 3.0), module("dischargeModule", 4.0));
        let qty = f64::from(m160.length).min(125.0);
        let src = self.counted(stats);
        let mut c = self.plan.victron_conn.clone();
        c.insert("fc".into(), Value::from(3));
        let res: Result<Vec<u16>, String> = match point_read::request(&c, f64::from(m160.address), qty) {
            Ok(req) => src.read(req).await,
            Err(e) => Err(e.msg),
        };
        let regs = match res {
            Ok(r) => r,
            Err(e) => {
                if want_battery && self.victron.field_updated_at.get("batteryPowerW").is_some_and(|t| *t > 0) {
                    self.victron.errors.insert("batteryPowerW".into(), format!("M160: {e}"));
                }
                if want_mppt {
                    self.victron.errors.insert("mppt".into(), format!("M160: {e}"));
                }
                return;
            }
        };
        let parsed = crate::sunspec::parse_m160_modules(&regs, None);
        let (now, mono) = (self.clock.now_ms(), self.clock.mono());
        if want_battery {
            match (crate::sunspec::m160_module_dcw(&parsed, ch), crate::sunspec::m160_module_dcw(&parsed, dis)) {
                (Some(c), Some(d)) => {
                    let v = &mut self.victron;
                    v.values.insert("batteryPowerW".into(), Some(round_fixed(c - d, 3)));
                    v.field_updated_at.insert("batteryPowerW".into(), now);
                    v.field_updated_mono.insert("batteryPowerW".into(), mono);
                    v.errors.remove("batteryPowerW");
                    self.unknown_points.remove("batteryPowerW");
                }
                _ => {
                    if self.victron.field_updated_at.get("batteryPowerW").is_some_and(|t| *t > 0) {
                        self.victron.errors.insert(
                            "batteryPowerW".into(),
                            "M160: Akku-Module fehlen oder melden keinen Wert (SunSpec not implemented)".into(),
                        );
                    }
                }
            }
        }
        if want_mppt {
            let mc = mppt_raw.as_deref();
            let mut exclude: Vec<f64> = match mc.and_then(|c| c.get("excludeModules")) {
                Some(Value::Array(a)) => a.iter().map(|x| to_number(Some(x))).collect(),
                _ => Vec::new(),
            };
            if want_battery {
                exclude.extend([ch, dis]);
            }
            let extras = mc.and_then(|c| c.get("logExtras")) == Some(&Value::Bool(true));
            let strings = crate::sunspec::m160_pv_strings(&parsed, &exclude);
            self.victron.mppt = Some(
                strings
                    .into_iter()
                    .map(|s| MpptEntry {
                        n: s.module,
                        w: round_fixed(s.w, 3).max(0.0),
                        v: if extras { s.v.map(|x| round_fixed(x, 2)) } else { None },
                        a: if extras { s.a.map(|x| round_fixed(x, 3)) } else { None },
                        wh: if extras { s.wh.map(math_round) } else { None },
                    })
                    .collect(),
            );
            self.victron.field_updated_at.insert("mppt".into(), now);
            self.victron.field_updated_mono.insert("mppt".into(), mono);
            self.victron.errors.remove("mppt");
        }
    }

    /// Zustand des zweiten Sungrow-WR, den ein eigener Leser ([`sungrow::SungrowSecond`], eigener Modbus-Client)
    /// setzt – wie `state.sungrowSecond` in Node.
    pub fn sungrow_second_handle(&self) -> Arc<Mutex<Option<SecondState>>> {
        self.sungrow_second.clone()
    }

    /// Gemeinsamen Griff einsetzen: der Leser des zweiten WR läuft wie Node (`ctx.sungrowSecond.start()`) einmal für
    /// den ganzen Dienst und überdauert Konfig-Wechsel, der Poller wird je Konfig neu gebaut.
    pub fn share_sungrow_second(&mut self, handle: Arc<Mutex<Option<SecondState>>>) {
        self.sungrow_second = handle;
    }

    /// Prüfzustand des Master-Ladestands (`ctx.sungrowSocGuard`): Node legt den Poller einmal an, der Zustand überlebt jede
    /// Konfig-Speicherung. Der Dienst baut den Poller je Konfig neu und reicht denselben Griff durch (Befund P1 03-aktoren).
    pub fn soc_guard_handle(&self) -> Arc<Mutex<SocGuard>> {
        self.soc_guard.clone()
    }

    /// Zweite GX in die Flussaufteilung einbeziehen; je Takt einmal gefragt.
    pub fn set_follower(&mut self, f: FollowerFn) {
        self.follower = Some(f);
    }

    /// Prüfzustand samt seiner Zeitbasis übernehmen: die eigene beginnt mit jedem Poller neu, die Zeitpunkte im Zustand
    /// lägen dann in der Zukunft.
    pub fn share_soc_guard(&mut self, handle: Arc<Mutex<SocGuard>>, base: Instant) {
        self.soc_guard = handle;
        self.soc_guard_base = base;
    }

    fn sungrow_identify(&self) -> Option<&Value> {
        self.plan.identify.as_ref().filter(|i| i.get("kind").and_then(Value::as_str) == Some("sungrow"))
    }

    fn sungrow_device(&self) -> Option<&SungrowDevice> {
        match self.victron.device.as_ref() {
            Some(Device::Sungrow(d)) => Some(d),
            _ => None,
        }
    }

    fn sungrow_device_mut(&mut self) -> Option<&mut SungrowDevice> {
        match self.victron.device.as_mut() {
            Some(Device::Sungrow(d)) => Some(d),
            _ => None,
        }
    }

    /// `ensureRegisterIdentified(cfg)` (84694cce): Kennungsregister lesen und bewerten; gebunden an Verbindung und
    /// Kennungsregel. Gleiche Kennung → fertig, außer „noch nicht plausibel“ (`retry`); Wiederholung alle 60 s
    /// (monoton). Ein Lesefehler lässt den Zustand stehen.
    async fn ensure_register_identified(&mut self, stats: &Arc<Stats>, identify: &Value) {
        let base = self.plan.victron_conn.clone();
        let endpoint_key = sungrow::endpoint_key_of(&base);
        let identify_key = register_identify::register_identify_key(self.plan.manufacturer.as_ref(), Some(identify));
        let same = match self.victron.device.as_ref() {
            Some(Device::Register(d)) => d.endpoint_key == endpoint_key && d.identify_key == identify_key,
            _ => false,
        };
        let retry_pending = matches!(self.victron.device.as_ref(), Some(Device::Register(d)) if !d.supported && d.retry);
        if same && !retry_pending {
            return;
        }
        if self.victron.device.is_some() && !same {
            self.victron.device = None;
            self.reg_identify_retry_at = 0;
        }
        let now_mono = self.mono_ms();
        if now_mono < self.reg_identify_retry_at {
            return;
        }
        self.reg_identify_retry_at = now_mono + 60_000;
        let quantity = register_identify::identify_quantity(Some(identify));
        let fc = if to_number(identify.get("fc")) == 4.0 { 4 } else { 3 };
        let mut c = base.clone();
        c.insert("fc".into(), Value::from(fc));
        let src = self.counted(stats);
        let regs = match point_read::request(&c, to_number(identify.get("address")), quantity) {
            Ok(req) => src.read(req).await,
            Err(e) => Err(e.msg),
        };
        let Ok(regs) = regs else { return };
        let Ok(r) = register_identify::evaluate_identify(Some(identify), &regs) else { return };
        let vendor = match self.plan.manufacturer.as_ref() {
            Some(m) if truthy(Some(m)) => to_js_string(Some(m)),
            _ => "unknown".to_string(),
        };
        self.victron.device = Some(Device::Register(RegisterDevice {
            vendor,
            kind: "register",
            supported: r.supported,
            retry: if r.supported { false } else { r.retry },
            endpoint_key,
            identify_key,
            identified_at: self.clock.now_ms(),
            id_raw: r.id_raw,
            id_text: r.id_text,
        }));
    }

    /// `ensureDeviceIdentified(cfg)` (polling.js): Kennungsregister → [`Self::ensure_register_identified`]; Sungrow-Typ,
    /// Seriennummer, BDC einmal (Fehlschlag → in 60 s neu), BDC fehlend → alle 60 s nachlesen, Info-Block und
    /// Gerätegrenzen (FC 3, nur lesen) je `infoEveryMs`. Wiederholtakte monoton (A26), Stempel Wanduhr.
    async fn ensure_device_identified(&mut self, stats: &Arc<Stats>) {
        if let Some(idc) = self.plan.identify.clone()
            && idc.get("kind").and_then(Value::as_str) == Some("register")
        {
            self.ensure_register_identified(stats, &idc).await;
            return;
        }
        let Some(identify) = self.sungrow_identify().cloned() else {
            self.victron.device = None;
            return;
        };
        let base = self.plan.victron_conn.clone();
        let endpoint_key = sungrow::endpoint_key_of(&base);
        let src = self.counted(stats);
        let now = self.clock.now_ms();
        let now_mono = self.mono_ms();
        // Erkennung eines Kennungsregister-Profils gilt nicht für Sungrow.
        if matches!(self.victron.device, Some(Device::Register(_))) {
            self.victron.device = None;
        }
        if self.sungrow_device().is_some_and(|d| d.endpoint_key != endpoint_key) {
            self.victron.device = None;
            self.identify_retry_at = 0;
            self.identify_info_at = None;
            self.bdc_retry_at = 0;
            self.caps_limits = true;
            self.caps_soc = true;
        }
        if self.victron.device.is_none() {
            if now_mono < self.identify_retry_at {
                return;
            }
            self.identify_retry_at = now_mono + 60_000;
            match sungrow::identify_sungrow(&src, &base).await {
                Ok(identity) => {
                    self.victron.device = Some(Device::Sungrow(Box::new(SungrowDevice {
                        identity,
                        endpoint_key,
                        identified_at: now,
                        info: None,
                        info_at: None,
                        limits: None,
                    })));
                }
                Err(_) => return,
            }
        }
        let Some(dev) = self.sungrow_device() else { return };
        if dev.identity.supported && dev.identity.bdc_rated_w.is_none() && now_mono >= self.bdc_retry_at {
            self.bdc_retry_at = now_mono + 60_000;
            if let Ok(r) = sungrow::read_conn(&src, &base, 4, sungrow::wire(5628), 1).await
                && let Some(w) = r.first().copied().filter(|w| *w > 0 && *w != 0xffff)
                && let Some(d) = self.sungrow_device_mut()
            {
                d.identity.bdc_rated_w = Some(f64::from(w) * 100.0);
            }
        }
        let every = to_number(identify.get("infoEveryMs"));
        let info_every = (if every == 0.0 || every.is_nan() { 300_000.0 } else { every }).max(30_000.0);
        if self.identify_info_at.is_some_and(|at| ((now_mono - at) as f64) < info_every) {
            return;
        }
        self.identify_info_at = Some(now_mono);
        if let Ok(r) = sungrow::read_conn(&src, &base, 4, sungrow::wire(13000), 46).await
            && let Some(info) = sungrow::decode_sungrow_info_block(&r)
            && let Some(d) = self.sungrow_device_mut()
        {
            d.info = Some(info);
            d.info_at = Some(now);
        }
        let mut ok = self.caps_limits;
        let limits =
            sungrow::read_fc3_block_or_single(&src, &base, 33047, 3, &mut ok, &[Some(33047), Some(33048), Some(33049)], true).await;
        self.caps_limits = ok;
        let mut ok = self.caps_soc;
        let socs = sungrow::read_fc3_block_or_single(&src, &base, 13057, 4, &mut ok, &[None, Some(13058), Some(13059), None], true).await;
        self.caps_soc = ok;
        let ten10 = |v: Option<u16>| v.filter(|x| *x != 0 && *x != 0xffff).map(|x| f64::from(x) * 10.0);
        let soc = |v: Option<u16>| v.filter(|x| *x != 0xffff).map(|x| (f64::from(x) / 10.0).clamp(0.0, 100.0));
        if let Some(d) = self.sungrow_device_mut() {
            d.limits = Some(sungrow::DeviceLimits {
                max_charge_w_device: ten10(limits[0]),
                max_discharge_w_device: ten10(limits[1]),
                battery_capacity_limit_wh: ten10(limits[2]),
                max_soc_pct_device: soc(socs[1]),
                min_soc_pct_device: soc(socs[2]),
                limits_at: now,
            });
        }
    }

    /// `readMasterRunningState(cfg)`: Betriebszustand (FC 4, Doku 13000) je Takt, nur für einen erkannten Sungrow;
    /// ein Fehler lässt den letzten Wert stehen.
    async fn read_master_running_state(&mut self, stats: &Arc<Stats>) {
        // Node: `d.vendor !== 'sungrow'` – nur ein als Sungrow erkanntes Gerät.
        if self.sungrow_identify().is_none() || self.sungrow_device().is_none() {
            return;
        }
        let src = self.counted(stats);
        if let Ok(r) = sungrow::read_conn(&src, &self.plan.victron_conn, 4, sungrow::wire(13000), 1).await {
            let rs = r.first().copied().unwrap_or(0);
            self.victron.running_state = Some(rs);
            self.victron.running_state_text = sungrow::running_state_text(Some(rs));
            self.victron.emergency_charge = Some(sungrow::is_sungrow_emergency_charge(Some(rs)));
        }
    }

    /// `String(cfg.meter?.readType || '').toLowerCase() === 'spine-http'`.
    fn spine_meter(&self) -> bool {
        self.plan.meter_conf.as_ref().is_some_and(|m| point_read::read_type_of(m) == "spine-http")
    }

    /// SPiNE EnergyLink One als Netzzähler (polling.js `readType === 'spine-http'`): `GET {baseUrl}/rpc/EM.GetStatus`
    /// (positiv = Bezug), unabhängig vom Anlagen-Transport. Ein fehlendes/ungültiges Total ist ein Lesefehler, nie 0 W.
    async fn read_spine(&mut self, m: &Conf, sign: f64) -> Result<(Option<f64>, Option<f64>, Option<f64>, f64, MeterReading), ReadError> {
        let base =
            if truthy(m.get("baseUrl")) { to_js_string(m.get("baseUrl")) } else { format!("http://{}", to_js_string(m.get("host"))) };
        let base = base.trim_end_matches('/');
        let t = if truthy(m.get("timeoutMs")) { to_number(m.get("timeoutMs")) } else { 4000.0 };
        // setTimeout: NaN, < 1 und > 2^31−1 feuern nach 1 ms.
        let ms = if t.is_finite() && (1.0..=2_147_483_647.0).contains(&t) { t.trunc() as u64 } else { 1 };
        let url = format!("{base}/rpc/EM.GetStatus");
        let em = match tokio::time::timeout(std::time::Duration::from_millis(ms), spine_fetch(url)).await {
            Ok(r) => r?,
            Err(_) => return Err("This operation was aborted".to_string().into()),
        };
        let field = |k: &str| em.as_object().and_then(|o| o.get(k));
        // Abweichung A-P05-SPINE-1: `null`, Bool, Liste und leerer Text ergäben mit `Number()` 0 (Node-Kommentar: „fehlendes
        // Total ist ein Lesefehler, keine stille 0 im Steuerpfad“); nur Zahl oder nichtleerer Text zählt als Wert.
        let has_total = match field("total_act_power") {
            Some(Value::Number(_)) => true,
            Some(Value::String(t)) => !t.trim().is_empty(),
            _ => false,
        };
        let f_total = if has_total { to_number(field("total_act_power")) } else { f64::NAN };
        if !f_total.is_finite() {
            return Err("spine meter: total power missing/NaN".to_string().into());
        }
        let phase = |k: &str| {
            let n = to_number(field(k));
            if n.is_nan() { 0.0 } else { n }
        };
        let (f1, f2, f3) = (phase("a_act_power"), phase("b_act_power"), phase("c_act_power"));
        let conv = |x: f64| or_zero(math_round(x * sign));
        self.spine_em = Some(em);
        let raw = vec![Some(f_total), Some(f1), Some(f2), Some(f3)];
        Ok((
            Some(conv(f1)),
            Some(conv(f2)),
            Some(conv(f3)),
            conv(f_total),
            MeterReading { l1: None, l2: None, l3: None, total: f_total, raw, source: None },
        ))
    }

    /// Netzspannung aus dem SPiNE-Zähler (grid-voltage.js `src === 'spine'`, `fromSpine`). `true` = Quelle ist SPiNE
    /// (dann gibt es keine andere Netzspannungsquelle); ohne Antwort dieses Takts bleibt der Wert unverändert.
    fn grid_voltage_spine(&mut self) -> bool {
        if !self.spine_meter() {
            return false;
        }
        let Some(em) = self.spine_em.as_ref().filter(|v| v.is_object()) else { return true };
        let round = |v: f64, d: i32| math_round(v * 10f64.powi(d)) / 10f64.powi(d);
        let volt = |k: &str| {
            let n = to_number(em.get(k));
            (n.is_finite() && n > 0.0).then(|| round(n, 1))
        };
        let freq = ["freq", "a_freq", "b_freq", "c_freq"].iter().map(|k| to_number(em.get(*k))).find(|v| v.is_finite() && *v > 0.0);
        self.victron.grid_voltage = Some(GridVoltage {
            l1: volt("a_voltage"),
            l2: volt("b_voltage"),
            l3: volt("c_voltage"),
            frequency_hz: freq.map(|f| round(f, 2)),
            updated_at: self.meter.updated_at,
            error: None,
            source: Some("spine_http".into()),
            unit_id: None,
            phase_at: None,
            updated_mono: self.meter.updated_mono,
        });
        true
    }

    /// Zählerlesung. Ausgeblendet (E10) bzw. Richtung unbekannt (E8) ist kein Lesefehler für die Fehlermetrik
    /// (Node: „kein Backoff, keine Fehlermetrik“).
    /// MQTT-Zähler (`readGrid()`): Rohwerte Bezug positiv, Vorzeichen nach `gridPositiveMeans`; nichts Frisches →
    /// Zählerfehler (Backoff, `meter.ok = false`) statt 0 W „ok“.
    fn poll_meter_mqtt(&mut self) -> MeterOutcome {
        let grid = self.mqtt.as_ref().and_then(|t| {
            let (w, m) = t.now();
            t.with_cache(|c| c.read_grid(w, m)).flatten().map(|g| (g, g.mono_ts.map(|x| t.instant_of(x))))
        });
        let Some((g, src_mono)) = grid else {
            self.meter_error("MQTT: Netzwerte fehlen oder sind veraltet (Zufluss prüfen)".to_string().into());
            return MeterOutcome::Error;
        };
        let sign = if self.plan.grid_positive_is_import { 1.0 } else { -1.0 };
        let ph = |v: Option<f64>| v.map(|x| x * sign);
        let total = g.total * sign;
        let source_at = (g.ts > 0).then_some(g.ts);
        self.meter = MeterState {
            ok: true,
            updated_at: Some(self.clock.now_ms()),
            updated_mono: Some(self.clock.mono()),
            raw: vec![g.l1, g.l2, g.l3],
            grid_l1_w: ph(g.l1),
            grid_l2_w: ph(g.l2),
            grid_l3_w: ph(g.l3),
            grid_total_w: Some(total),
            error: None,
            source: None,
            source_at,
            source_mono: source_at.and(src_mono),
            consecutive_errors: 0,
            next_retry_at: None,
        };
        self.dv_regs[0] = js_u16(total);
        self.dv_regs[1] = if total < 0.0 { 0xffff } else { 0 };
        self.dv_regs[3] = 0;
        self.dv_regs[4] = 0;
        MeterOutcome::Ok
    }

    /// Netzspannung über MQTT (grid-voltage.js `src === 'mqtt'`): je Takt aus dem Zwischenspeicher; ausdrücklich
    /// ungültig oder nie geliefert → leer; Zufluss abgerissen → letzte Messung mit ihrer Messzeit stehen lassen.
    fn grid_voltage_mqtt(&mut self) {
        let Some(t) = &self.mqtt else { return };
        let (w, m) = t.now();
        let g = t.with_cache(|c| c.read_grid_voltage(w, m)).flatten();
        match g {
            Some(g) if !g.invalidated && [g.l1, g.l2, g.l3].iter().any(Option::is_some) => {
                let updated_at = if g.ts > 0 { g.ts } else { self.clock.now_ms() };
                let mono = if g.ts > 0 { g.mono_ts.map(|x| t.instant_of(x)) } else { Some(self.clock.mono()) };
                self.victron.grid_voltage = Some(GridVoltage {
                    l1: g.l1,
                    l2: g.l2,
                    l3: g.l3,
                    frequency_hz: g.frequency_hz,
                    updated_at: Some(updated_at),
                    error: None,
                    source: Some("victron_mqtt".into()),
                    unit_id: None,
                    phase_at: Some(PhaseAt { l1: g.phase_ts[0], l2: g.phase_ts[1], l3: g.phase_ts[2] }),
                    updated_mono: mono,
                });
            }
            g => {
                let invalidated = g.is_some_and(|g| g.invalidated);
                let ours = self.victron.grid_voltage.as_ref().is_some_and(|v| v.source.as_deref() == Some("victron_mqtt"));
                if invalidated || !ours {
                    self.victron.grid_voltage = None;
                }
            }
        }
    }

    async fn poll_meter(&mut self, stats: &Arc<Stats>) -> MeterOutcome {
        if self.hidden("meter") {
            // E10: Zähler ausgeblendet – nicht lesen; kein Verbindungsfehler: Netzwerte leer, kein Backoff.
            self.meter_error(ReadError { msg: HIDDEN_REASON.into(), value_unknown: true });
            return MeterOutcome::Cleared;
        }
        let sign = if self.plan.grid_positive_is_import { 1.0 } else { -1.0 };
        let Some(m) = self.plan.meter_conf.clone() else {
            self.meter_error(ReadError { msg: "meter nicht konfiguriert".into(), value_unknown: false });
            return MeterOutcome::Error;
        };
        if m.get("absent") == Some(&Value::Bool(true)) {
            // Rust-eigen (1.1-Profile wie SMA Sunny Island): das Gerät hat keinen Netzzähler, Netz misst ein anderes
            // Gerät. Nicht lesen; Netzwerte leer wie bei E10, kein Lesefehler und kein Backoff je Takt.
            self.meter_error(ReadError { msg: METER_ABSENT_REASON.into(), value_unknown: true });
            return MeterOutcome::Cleared;
        }
        let src = self.counted(stats);
        let res = self.read_meter(&m, &src, sign).await;
        match res {
            Ok((l1, l2, l3, total, r)) => {
                // JS: Math.round(x * sign) und rawL * sign können −0 liefern; Node speichert −0, JSON zeigt 0.
                self.meter = MeterState {
                    ok: true,
                    updated_at: Some(self.clock.now_ms()),
                    updated_mono: Some(self.clock.mono()),
                    raw: r.raw,
                    grid_l1_w: l1,
                    grid_l2_w: l2,
                    grid_l3_w: l3,
                    grid_total_w: Some(total),
                    error: None,
                    source: r.source,
                    source_at: None,
                    source_mono: None,
                    consecutive_errors: 0,
                    next_retry_at: None,
                };
                self.dv_regs[0] = js_u16(total);
                self.dv_regs[1] = if total < 0.0 { 0xffff } else { 0 };
                self.dv_regs[3] = 0;
                self.dv_regs[4] = 0;
                MeterOutcome::Ok
            }
            Err(e) => {
                let cleared = e.value_unknown;
                self.meter_error(e);
                if cleared { MeterOutcome::Cleared } else { MeterOutcome::Error }
            }
        }
    }

    /// Zählerlesung je Layout (polling.js `pollMeter`, Modbus-Zweige in Node-Reihenfolge). Ergebnis in der
    /// Ausgabe-Konvention: (L1, L2, L3, gesamt, Rohwerte).
    #[allow(clippy::type_complexity)]
    async fn read_meter(
        &mut self,
        m: &Conf,
        src: &Counted<S>,
        sign: f64,
    ) -> Result<(Option<f64>, Option<f64>, Option<f64>, f64, MeterReading), ReadError> {
        let rt = point_read::read_type_of(m);
        if rt == "spine-http" {
            return self.read_spine(m, sign).await;
        }
        if point_read::awaits_sunspec(m) {
            return Err("SunSpec-Zähler nicht aufgelöst (Scan ausstehend oder Modell am Gerät nicht gefunden)".to_string().into());
        }
        let layout_point = truthy(m.get("layout")) && to_js_string(m.get("layout")).to_lowercase() == "point";
        if layout_point {
            // E3b: Zähler als Lesepunkt; Summe über denselben Dekoder wie points.*, Phasen einzeln.
            let r = self.read_meter_point(m, src).await?;
            let ph = |x: Option<f64>| x.map(|v| scaled_grid_w(v, 1.0, sign));
            let total = scaled_grid_w(r.total, 1.0, sign);
            return Ok((ph(r.l1), ph(r.l2), ph(r.l3), total, r));
        }
        if !nullish(m.get("sfAddress")) {
            return Err("meter.sfAddress (SunSpec-Skalenfaktor) braucht meter.layout \"point\"".to_string().into());
        }
        if !nullish(m.get("direction")) {
            return Err("meter.direction (Richtungsregister) braucht meter.layout \"point\"".to_string().into());
        }
        let address = to_number(m.get("address"));
        if rt == "float32" {
            let regs = Self::read_req(src, m, address, 8.0).await?;
            if regs.len() < 8 {
                return Err(format!("modbus short response ({} von 8 Registern)", regs.len()).into());
            }
            let wo = if is_low_word_first(m.get("wordOrder")) { "le" } else { "be" };
            let Some(ft) = decode_float32(&regs[0..2], Some(wo)) else {
                return Err("sunspec float meter: total power not implemented/NaN".to_string().into());
            };
            let f = |i: usize| decode_float32(&regs[i..i + 2], Some(wo)).unwrap_or(0.0);
            let (f1, f2, f3) = (f(2), f(4), f(6));
            let k = meter_factor(m, "meter")?;
            let conv = |x: f64| if k == 1.0 { math_round(x * sign) } else { scaled_grid_w(x, k, sign) };
            let raw = vec![Some(ft), Some(f1), Some(f2), Some(f3)];
            return Ok((
                Some(conv(f1)),
                Some(conv(f2)),
                Some(conv(f3)),
                conv(ft),
                MeterReading { l1: None, l2: None, l3: None, total: ft, raw, source: None },
            ));
        }
        if rt == "int32" {
            let r = self.read_int32_meter(m, src).await?;
            let k = meter_factor_of_reading(&r, m)?;
            let conv = |x: f64| if k == 1.0 { or_zero(math_round(x * sign)) } else { scaled_grid_w(x, k, sign) };
            let ph = |x: Option<f64>| x.map(conv);
            return Ok((ph(r.l1), ph(r.l2), ph(r.l3), conv(r.total), r));
        }
        // Standard: Register lesen und als s16 summieren (Victron 3 × s16).
        let q = to_number(m.get("quantity"));
        let regs = Self::read_req(src, m, address, q).await?;
        // Paritätsfund A5: fehlende Wörter sind ein Lesefehler – nie 0 W bei „Zähler ok“ erfinden.
        let need = if q > 0.0 { q.floor() } else { 1.0 };
        if (regs.len() as f64) < need {
            return Err(format!("modbus short response ({} von {} Registern)", regs.len(), dvhub_config::js::number_to_string(need)).into());
        }
        let w = |i: usize| regs.get(i).map(|&x| f64::from(s16(x))).unwrap_or(0.0);
        let (r1, r2, r3) = (w(0), w(1), w(2));
        let k = meter_factor(m, "meter")?;
        let conv = |x: f64| if k == 1.0 { x * sign } else { scaled_grid_w(x, k, sign) };
        let total = r1 + r2 + r3;
        Ok((
            Some(conv(r1)),
            Some(conv(r2)),
            Some(conv(r3)),
            conv(total),
            MeterReading { l1: None, l2: None, l3: None, total, raw: regs_raw(&regs), source: None },
        ))
    }

    async fn read_req(src: &Counted<S>, c: &Conf, address: f64, quantity: f64) -> Result<Vec<u16>, ReadError> {
        let req = point_read::request(c, address, quantity)?;
        src.read(req).await.map_err(ReadError::from)
    }

    /// `readMeterPoint(m)`: Summe als Lesepunkt; eine nicht lesbare Phase bleibt null, die Summe gilt.
    async fn read_meter_point(&self, m: &Conf, src: &Counted<S>) -> Result<MeterReading, ReadError> {
        point_read::assert_readable_address(m, "Zähler")?;
        let total = point_read::read_point_value(m, src, &self.ctx).await?;
        let Some(total) = total else {
            return Err("Zähler meldet keinen Gesamtwert (Register nicht verfügbar)".to_string().into());
        };
        // NaN/±∞ (z. B. ungültige meter.scale) ist ein Zählerfehler, nie 0 W „ok“.
        if !total.is_finite() {
            return Err("Zählerwert ungültig (meter.scale/sign/offset prüfen)".to_string().into());
        }
        let mut phases = [None, None, None];
        if let Some(Value::Array(list)) = m.get("phases") {
            for (i, p) in list.iter().take(3).enumerate() {
                let Some(pc) = meter_phase_conf(m, p) else { continue };
                if point_read::awaits_sunspec(&pc) {
                    continue;
                }
                let res: Result<Option<f64>, ReadError> = async {
                    point_read::assert_readable_address(&pc, &format!("Zähler-Phase L{}", i + 1))?;
                    let v = point_read::read_point_value(&pc, src, &self.ctx).await?;
                    if v.is_some_and(|x| !x.is_finite()) {
                        return Err("Phasenwert ungültig (scale/sign/offset prüfen)".to_string().into());
                    }
                    Ok(v)
                }
                .await;
                // Ein Phasenfehler lässt die Phase leer; Node protokolliert ihn einmal (meter_phase_read_error).
                if let Ok(v) = res {
                    phases[i] = v;
                }
            }
        }
        let [l1, l2, l3] = phases;
        Ok(MeterReading { l1, l2, l3, total, raw: vec![Some(total), l1, l2, l3], source: None })
    }

    /// `readInt32Meter(m)`: 8 Register = 4 × int32 [gesamt, L1, L2, L3]; „kein Wert“ → Phase null, Gesamt aus den
    /// Phasen. Ohne Block (Ausnahme 1/2 oder kein Gesamtwert) das Ersatzregister `fallback`, stündlich erneut.
    async fn read_int32_meter(&mut self, m: &Conf, src: &Counted<S>) -> Result<MeterReading, ReadError> {
        let le = is_low_word_first(m.get("wordOrder"));
        meter_factor(m, "meter")?;
        let na: Vec<f64> = match m.get("notAvailableRaw") {
            Some(Value::Array(a)) => a.iter().map(|x| to_number(Some(x))).collect(),
            _ => Vec::new(),
        };
        let fb = match m.get("fallback") {
            Some(f @ (Value::Object(_) | Value::Array(_))) => Some(f.clone()),
            _ => None,
        };
        // Wiederholung des Hauptblocks monoton (A24).
        let now = self.mono_ms();
        let use_primary = fb.is_none() || self.meter_fallback_since.is_none_or(|since| now - since >= METER_PRIMARY_RETRY_MS);
        let address = to_number(m.get("address"));
        if use_primary {
            let regs = match Self::read_req(src, m, address, 8.0).await {
                Ok(r) => Some(r),
                Err(e) if fb.is_some() && is_exception_1_or_2(&e.msg) => None,
                Err(e) => return Err(e),
            };
            if let Some(regs) = regs {
                if regs.len() < 8 {
                    return Err(format!("modbus short response ({} von 8 Registern)", regs.len()).into());
                }
                let v: Vec<Option<f64>> = [0, 2, 4, 6].iter().map(|&i| decode_int32_words(&regs[i..i + 2], le, &na)).collect();
                let (t, a, b, c) = (v[0], v[1], v[2], v[3]);
                let phases_sum = match (a, b, c) {
                    (Some(a), Some(b), Some(c)) => Some(a + b + c),
                    _ => None,
                };
                let total = t.or(phases_sum);
                if let Some(total) = total {
                    self.meter_fallback_since = None;
                    return Ok(MeterReading { l1: a, l2: b, l3: c, total, raw: regs_raw(&regs), source: None });
                }
                if fb.is_none() {
                    return Err("Zähler meldet keinen Gesamtwert (Register nicht verfügbar)".to_string().into());
                }
            }
            self.meter_fallback_since = Some(self.mono_ms());
        }
        // {...m, ...fb, quantity: 2}
        let mut fc = m.clone();
        if let Some(Value::Object(f)) = &fb {
            for (k, v) in f {
                fc.insert(k.clone(), v.clone());
            }
        }
        let fregs = Self::read_req(src, &fc, to_number(fc.get("address")), 2.0).await?;
        if fregs.len() < 2 {
            return Err(format!("modbus short response ({} von 2 Registern)", fregs.len()).into());
        }
        let fb_wo = fb.as_ref().and_then(|f| f.get("wordOrder")).filter(|v| truthy(Some(v)));
        let fle = is_low_word_first(fb_wo.or(m.get("wordOrder")));
        let Some(raw) = decode_int32_words(&fregs, fle, &na) else {
            return Err("Zähler-Ersatzregister meldet keinen Wert".to_string().into());
        };
        Ok(MeterReading { l1: None, l2: None, l3: None, total: raw, raw: regs_raw(&fregs), source: Some("fallback".into()) })
    }

    fn meter_error(&mut self, e: ReadError) {
        self.meter.ok = false;
        self.meter.error = Some(e.msg);
        self.meter.updated_at = Some(self.clock.now_ms());
        self.meter.updated_mono = Some(self.clock.mono());
        if e.value_unknown {
            // E8: das Gerät hat geantwortet, das Vorzeichen ist nicht deutbar – Netzwerte leer statt der alten, kein
            // Backoff.
            self.meter.raw.clear();
            self.meter.grid_l1_w = None;
            self.meter.grid_l2_w = None;
            self.meter.grid_l3_w = None;
            self.meter.grid_total_w = None;
            self.meter.consecutive_errors = 0;
            self.meter.source = None;
        } else {
            self.meter.consecutive_errors += 1;
        }
    }

    /// Alle Punkte und DV-Rücklesungen gleichzeitig (`Promise.all`). Ergebnis: `loadPolled` des Lastpunkts und
    /// `socPolled` des Ladestands (`Some(true)` = Wert gelesen, `Some(false)` = kein Wert in diesem Takt, `None` = wegen
    /// `pollEveryMs` nicht abgefragt) und die Zahl der Punkte mit Lesefehler.
    async fn poll_points(&mut self, stats: &Arc<Stats>) -> (Polled, u32) {
        // A24: `pollEveryMs` misst monoton.
        let now = self.mono_ms();
        let mut futs: Vec<Pin<Box<dyn Future<Output = PointResult> + Send>>> = Vec::new();
        let mut polled = Polled { load: Some(false), soc: Some(false) };
        let list: Vec<(String, Option<dvhub_config::profile::PointConf>, bool)> = self
            .plan
            .points
            .iter()
            .map(|(n, c)| (n.clone(), c.clone(), false))
            .chain(self.plan.dv_readbacks.iter().map(|(n, c)| (n.clone(), Some(c.clone()), true)))
            .collect();
        for (name, conf, dv) in list {
            // E10: Kennungsprobe passt nicht und das Profil nennt diesen Wert → leer statt womöglich falsch, am fremden
            // Gerät nicht lesen; gilt für gelesene und abgeleitete Punkte (DV-Rücklesungen prüft Node hier nicht).
            let named = conf.as_ref().is_some_and(|c| c.enabled || c.derive.as_deref().is_some_and(|d| !d.is_empty()));
            if !dv && named && self.hidden(&name) {
                self.victron.values.insert(name.clone(), None);
                self.victron.errors.insert(name.clone(), HIDDEN_REASON.into());
                self.victron.field_updated_at.remove(&name);
                self.victron.field_source_at.remove(&name);
                self.victron.field_updated_mono.remove(&name);
                self.victron.field_source_mono.remove(&name);
                self.unknown_points.insert(name.clone());
                // Der verworfene Wert zählt nicht als Lesung: nach bestandener Probe sofort neu lesen.
                self.last_point_poll_at.remove(&name);
                polled.set(&name, Some(false));
                continue;
            }
            let Some(conf) = conf.filter(|c| c.enabled) else {
                self.unknown_points.remove(&name);
                self.disabled_point(&name, None);
                continue;
            };
            if let Some(every) = conf.poll_every_ms.filter(|e| *e > 0.0) {
                if let Some(last) = self.last_point_poll_at.get(&name)
                    && ((now - last) as f64) < every
                {
                    polled.set(&name, None);
                    continue;
                }
                self.last_point_poll_at.insert(name.clone(), now);
            }
            if conf.sunspec.is_some() && conf.address.is_none() {
                continue;
            }
            if let Some(t) = self.mqtt.clone() {
                // MQTT: `transport.readPoint(name)` (Punkte und DV-Rücklesungen gleich), Empfangszeit daneben.
                let clock = self.clock_fn();
                let mono = self.clock.clone();
                futs.push(Box::pin(async move {
                    let r = t.read_point(&name).await;
                    let (res, src) = match r {
                        Ok((v, ts, m)) => (Ok(v), Some((ts, m.map(|x| t.instant_of(x))))),
                        Err(e) => (Err(ReadError { msg: e.to_string(), value_unknown: false }), None),
                    };
                    (name, res, clock(), mono.mono(), src, dv)
                }));
                continue;
            }
            let Some(rc) = self.plan.point_confs.get(&name).cloned() else { continue };
            let src = self.counted(stats);
            let ctx = self.ctx.clone();
            let clock = self.clock_fn();
            let mono = self.clock.clone();
            // pollDvControlReadback: ein mbRequest(conf) ohne `atomic` (E7), dekodiert wie ein Punkt.
            futs.push(Box::pin(async move {
                let r = if dv {
                    point_read::read_point_value(&rc, &Plain(src), &ctx).await
                } else {
                    point_read::read_point_value(&rc, &src, &ctx).await
                };
                (name, r, clock(), mono.mono(), None, dv)
            }));
        }
        let mut last_done = None;
        let mut errors = 0;
        // Ergebnisse in Reihenfolge eintragen, sobald das nächste fertig ist (alle laufen weiter nebeneinander): Node
        // trägt jedes `pollPoint` beim Abschluss ein; die Anfragen gehen über eine Warteschlange, Abschluss- und
        // Auftragsreihenfolge sind also gleich.
        let mut futs: Vec<Option<Pin<Box<dyn Future<Output = PointResult> + Send>>>> = futs.into_iter().map(Some).collect();
        let mut ready: Vec<Option<PointResult>> = futs.iter().map(|_| None).collect();
        let mut next = 0;
        while next < futs.len() {
            std::future::poll_fn(|cx| {
                for (f, slot) in futs.iter_mut().zip(ready.iter_mut()) {
                    if let Some(fut) = f
                        && let Poll::Ready(v) = fut.as_mut().poll(cx)
                    {
                        *slot = Some(v);
                        *f = None;
                    }
                }
                if ready[next].is_some() { Poll::Ready(()) } else { Poll::Pending }
            })
            .await;
            while next < ready.len() {
                let Some((name, res, done_ms, done_mono, source, dv)) = ready[next].take() else { break };
                next += 1;
                last_done = Some(last_done.map_or(done_ms, |l: i64| l.max(done_ms)));
                self.apply_point(&mut polled, &mut errors, name.clone(), res, done_ms, done_mono, source, dv);
                if last_done.is_some() {
                    self.victron.updated_at = last_done;
                }
                if let Some(f) = &self.progress {
                    f(Progress::Point { name: &name, victron: &self.victron });
                }
            }
        }
        if last_done.is_some() {
            self.victron.updated_at = last_done;
        }
        (polled, errors)
    }

    /// Ein Punkt-Ergebnis eintragen (`pollPoint` nach dem Lesen).
    #[allow(clippy::too_many_arguments)]
    fn apply_point(
        &mut self,
        polled: &mut Polled,
        errors: &mut u32,
        name: String,
        res: Result<Option<f64>, ReadError>,
        done_ms: i64,
        done_mono: Instant,
        source: Option<(i64, Option<Instant>)>,
        dv: bool,
    ) {
        {
            match res {
                Ok(v) => {
                    polled.set(&name, Some(v.is_some()));
                    self.victron.values.insert(name.clone(), v);
                    self.victron.errors.remove(&name);
                    self.unknown_points.remove(&name);
                    self.victron.field_updated_at.insert(name.clone(), done_ms);
                    self.victron.field_updated_mono.insert(name.clone(), done_mono);
                    match (source, dv) {
                        // MQTT-Punkt: Empfangszeit des Werts (`fieldSourceAt`), monoton nur mit Marke.
                        (Some((ts, m)), false) if ts > 0 => {
                            self.victron.field_source_at.insert(name.clone(), ts);
                            match m {
                                Some(m) => self.victron.field_source_mono.insert(name.clone(), m),
                                None => self.victron.field_source_mono.remove(&name),
                            };
                        }
                        // MQTT-DV-Rücklesung: Node fasst `fieldSourceAt` nicht an.
                        (Some(_), true) => {}
                        _ => {
                            self.victron.field_source_at.remove(&name);
                            self.victron.field_source_mono.remove(&name);
                        }
                    }
                }
                Err(e) => {
                    *errors += 1;
                    polled.set(&name, Some(false));
                    if e.value_unknown {
                        // E8: unbekannte Richtung – leer statt des gehaltenen Altwerts.
                        self.victron.values.insert(name.clone(), None);
                        self.unknown_points.insert(name.clone());
                    }
                    self.victron.errors.insert(name, e.msg);
                }
            }
        }
    }

    /// Abgeschalteter Punkt: alten Fehler ohne gehaltenen Wert vergessen, PV-Wert verwerfen.
    fn disabled_point(&mut self, name: &str, conf: Option<&dvhub_config::profile::PointConf>) {
        if self.victron.get(name).is_none() {
            self.victron.errors.remove(name);
        }
        let derive = conf.and_then(|c| c.derive.as_ref()).is_some();
        if !PV_POINT_FIELDS.contains(&name) || derive {
            return;
        }
        let has_val = self.victron.get(name).is_some();
        let has_ts = self.victron.field_updated_at.get(name).is_some_and(|t| *t > 0);
        if !has_val && !has_ts {
            return;
        }
        self.victron.values.insert(name.to_string(), None);
        self.victron.field_updated_at.remove(name);
        self.victron.field_source_at.remove(name);
        self.victron.field_updated_mono.remove(name);
        self.victron.field_source_mono.remove(name);
        self.victron.errors.remove(name);
    }

    fn point_conf(&self, name: &str) -> Option<&dvhub_config::profile::PointConf> {
        self.plan.points.iter().find(|(n, _)| n == name).and_then(|(_, c)| c.as_ref())
    }

    fn derive(&mut self, load_polled: Option<bool>, soc_polled: Option<bool>) {
        let sc_derive = self.point_conf("selfConsumptionW").and_then(|c| c.derive.clone());
        // batteryInBalance: ein Akku-Punkt im Profil, gelesen oder abgeleitet.
        let battery_in_balance = self.point_conf("batteryPowerW").is_some_and(|c| c.enabled || c.derive.is_some());
        let unknown = self.unknown_points.clone();
        let now = self.clock.now_ms();
        let now_mono = self.clock.mono();
        let guard_ms = self.clock.mono().saturating_duration_since(self.soc_guard_base).as_millis() as f64;
        // E10: eine ausgeblendete Hauslast wird auch nicht abgeleitet.
        let load_hidden = self.hidden("selfConsumptionW");
        let follower = self.follower.as_ref().and_then(|f| f());
        let mut load_fresh = load_polled == Some(true);
        let v = &mut self.victron;
        let pv_dc = v.num("pvPowerW");
        let pv_ac = ["acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"].iter().map(|n| v.num(n)).sum::<f64>();
        v.pv_ac_w = round_fixed(pv_ac, 3);
        v.pv_total_w = round_fixed(pv_dc + pv_ac, 3);
        let (gi, ge) = grid_flows(self.meter.grid_total_w, self.plan.grid_positive_is_import);
        v.grid_import_w = gi;
        v.grid_export_w = ge;
        // Zwei Sungrow-WR (Master/Slave): System-Telemetrie, bevor Laden/Entladen, Flüsse und Hauslast abgeleitet
        // werden; nur frische Master-Werte (ohne Lesefehler) werden zur Summe.
        let second_cfg = sungrow::resolve_second_inverter(&self.plan.sungrow_cfg);
        let second = self.derive_second_system(&second_cfg, soc_polled, now, now_mono, guard_ms);
        let v = &mut self.victron;
        let bat = v.num("batteryPowerW");
        v.battery_charge_w = bat.max(0.0);
        v.battery_discharge_w = (-bat).max(0.0);
        let ctx = LoadDerive {
            load_polled,
            sc_derive: sc_derive.as_deref(),
            load_hidden,
            battery_in_balance,
            unknown: &unknown,
            bat,
            now,
            now_mono,
        };
        load_fresh = self.derive_house_load(&ctx, load_fresh);
        let v = &mut self.victron;
        v.unknown_fields = self.unknown_points.iter().cloned().collect();
        // Zweite GX: ihr Akku hängt hinter dem Zähler der Hauptanlage, sein Laden ist kein Hausverbrauch. Ohne frischen
        // Lastwert vom gemessenen Wert aus, sonst ginge der Akku mehrfach ab.
        if !v.errors.contains_key("selfConsumptionW")
            && let Some(cur) = v.get("selfConsumptionW")
        {
            let measured = if load_fresh { cur } else { v.self_consumption_measured_w.unwrap_or(cur) };
            let w = follower.map_or(0.0, |f| f.0);
            let load = if w == 0.0 { measured } else { round_fixed((measured - w).max(0.0), 3) };
            v.values.insert("selfConsumptionW".into(), Some(load));
            v.self_consumption_measured_w = (w != 0.0).then_some(measured);
        }
        if second_cfg.enabled {
            self.derive_second_load(&second, load_hidden, now, now_mono);
        }
        self.derive_flows(follower);
        let v = &mut self.victron;
        // Zwei Sungrow-WR: System-Summen zur Kontrolle und die Anzeige des zweiten WR (ohne Host).
        if second_cfg.enabled {
            let agg = second.is_some();
            v.sungrow_system_pv_w = agg.then_some(v.pv_total_w);
            v.sungrow_system_battery_w = if agg { v.get("batteryPowerW") } else { None };
            v.sungrow_system_load_w = if agg { v.get("selfConsumptionW") } else { None };
            let st = self.sungrow_second.lock().ok().and_then(|g| g.clone());
            v.sungrow_second = sungrow::sungrow_second_view(st.as_ref(), &self.plan.sungrow_cfg);
        }
    }

    /// Zwei Sungrow-WR (Master/Slave): System-Telemetrie, bevor Laden/Entladen, Flüsse und Hauslast abgeleitet
    /// werden; nur frische Master-Werte (ohne Lesefehler) werden zur Summe. Liefert die Slave-Telemetrie.
    fn derive_second_system(
        &mut self,
        second_cfg: &sungrow::SecondInverter,
        soc_polled: Option<bool>,
        now: i64,
        now_mono: Instant,
        guard_ms: f64,
    ) -> Option<sungrow::SecondTelemetry> {
        let v = &mut self.victron;
        let mut second = None;
        if !second_cfg.enabled {
            v.sungrow_soc_uncertain = None;
        }
        if second_cfg.enabled {
            let st = self.sungrow_second.lock().ok().and_then(|g| g.clone());
            second =
                sungrow::second_inverter_telemetry_at(st.as_ref(), &self.plan.sungrow_cfg, now, Some(now_mono), sungrow::SECOND_MAX_AGE_MS);
            // M37: Master-Ladestand prüfen, bevor er ins System-Mittel geht – nur einen in diesem Takt gelesenen Wert.
            let fresh = soc_polled == Some(true) && !v.errors.contains_key("soc") && v.get("soc").is_some_and(f64::is_finite);
            if soc_polled == Some(false) || (soc_polled == Some(true) && !fresh) {
                self.soc_last = None;
                self.soc_unknown = true;
                v.values.insert("soc".into(), None);
                v.sungrow_master_soc_pct = None;
            }
            if fresh {
                self.soc_unknown = false;
                let chk: SocCheck =
                    self.soc_guard.lock().unwrap_or_else(std::sync::PoisonError::into_inner).check("master", v.get("soc"), guard_ms);
                self.soc_last = Some((chk.soc_pct, if chk.uncertain { chk.reason } else { None }, chk.raw));
            }
            let mut master_unc: Option<String> = None;
            if let Some((soc, unc, _)) = self.soc_last {
                v.values.insert("soc".into(), soc);
                master_unc = unc.map(String::from);
            }
            v.sungrow_master_soc_raw_pct = match self.soc_last {
                Some((_, Some(_), raw)) if master_unc.is_some() => raw,
                _ => None,
            };
            if self.soc_unknown {
                master_unc = Some("soc_unknown".into());
            }
            let slave_unc = second.as_ref().filter(|s| s.soc_uncertain).map(|_| {
                st.as_ref()
                    .and_then(|s| s.soc_uncertain_reason.clone().flatten())
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| "soc_implausible".into())
            });
            v.sungrow_soc_uncertain = if master_unc.is_some() || slave_unc.is_some() {
                Some(SocUncertain { master: master_unc, slave: slave_unc })
            } else {
                None
            };
            let master = sungrow::MasterValues {
                battery_power_w: v.get("batteryPowerW"),
                pv_power_w: v.get("pvPowerW"),
                pv_total_w: Some(v.pv_total_w),
                soc: v.get("soc"),
            };
            match sungrow::sungrow_system_telemetry(master, second.as_ref(), self.plan.master_capacity_wh, second_cfg.battery_capacity_wh) {
                Some(sys) => {
                    if let Some(b) = sys.battery_power_w.filter(|_| !v.errors.contains_key("batteryPowerW")) {
                        v.sungrow_master_battery_w = sys.sungrow_master_battery_w;
                        v.values.insert("batteryPowerW".into(), Some(b));
                    }
                    if let Some(pv) = sys.pv_power_w.filter(|_| !v.errors.contains_key("pvPowerW")) {
                        v.sungrow_master_pv_w = sys.sungrow_master_pv_w;
                        v.values.insert("pvPowerW".into(), Some(pv));
                        v.pv_total_w = sys.pv_total_w.unwrap_or(pv);
                    }
                    if let Some(sys_soc) = sys.soc.filter(|_| !v.errors.contains_key("soc")) {
                        v.sungrow_master_soc_pct = sys.sungrow_master_soc_pct;
                        v.values.insert("soc".into(), Some(sys_soc));
                    }
                    if sys.soc_floor_pct.is_some() {
                        v.soc_floor_pct = sys.soc_floor_pct;
                    }
                }
                None => {
                    v.sungrow_master_battery_w = None;
                    v.sungrow_master_pv_w = None;
                    v.sungrow_master_soc_pct = None;
                    v.soc_floor_pct = None;
                }
            }
        }
        second
    }

    /// Hauslast ableiten: `pv_plus_grid` und Energiebilanz (E6). Liefert, ob der Lastwert frisch ist.
    fn derive_house_load(&mut self, c: &LoadDerive<'_>, mut load_fresh: bool) -> bool {
        let LoadDerive { load_polled, sc_derive, load_hidden, battery_in_balance, unknown, bat, now, now_mono } = *c;
        let v = &mut self.victron;
        if sc_derive == Some("pv_plus_grid") && !load_hidden && self.meter.ok && v.get("pvPowerW").is_some() {
            let d = v.pv_total_w + v.grid_import_w - v.grid_export_w;
            v.values.insert("selfConsumptionW".into(), Some(round_fixed(d.max(0.0), 3)));
            load_fresh = true;
            self.unknown_points.remove("selfConsumptionW");
            // Steht ein PV-Wert nach einem Lesefehler, ist die daraus gerechnete Last so alt wie er, sonst taugt sie als frisch.
            let inputs: Vec<&str> = PV_POINT_FIELDS.iter().copied().filter(|f| v.get(f).is_some()).collect();
            if inputs.iter().any(|f| v.errors.contains_key(*f)) {
                self.stamp_derived_load(&inputs, now, now_mono);
            } else {
                v.field_updated_at.remove("selfConsumptionW");
                v.field_updated_mono.remove("selfConsumptionW");
            }
        }
        let v = &mut self.victron;
        // E6 (8c0f34ea): Hauslast aus der Energiebilanz in jedem Takt, in dem der Lastpunkt keinen Messwert hatte.
        let load_measured = match load_polled {
            None => v.get("selfConsumptionW").is_some() && !v.errors.contains_key("selfConsumptionW") && !v.self_consumption_derived,
            Some(p) => p,
        };
        let mut inputs: Vec<&str> = PV_POINT_FIELDS.iter().copied().filter(|f| v.get(f).is_some() || unknown.contains(*f)).collect();
        if battery_in_balance {
            inputs.push("batteryPowerW");
        }
        if sc_derive == Some("energy_balance")
            && !load_hidden
            && !load_measured
            && self.meter.ok
            && v.get("pvPowerW").is_some()
            && (!battery_in_balance || v.get("batteryPowerW").is_some())
            && inputs.iter().all(|f| !v.errors.contains_key(*f))
        {
            let d = v.pv_total_w + v.grid_import_w - v.grid_export_w - if battery_in_balance { bat } else { 0.0 };
            v.values.insert("selfConsumptionW".into(), Some(round_fixed(d.max(0.0), 3)));
            v.self_consumption_derived = true;
            load_fresh = true;
            v.errors.remove("selfConsumptionW");
            self.unknown_points.remove("selfConsumptionW");
            self.stamp_derived_load(&inputs, now, now_mono);
        } else if v.self_consumption_derived && load_polled == Some(true) {
            v.self_consumption_derived = false;
        }
        load_fresh
    }

    /// Zeitstempel der aus der Energiebilanz abgeleiteten Hauslast: der älteste Eingang zählt (Wanduhr, monoton, Quelle).
    fn stamp_derived_load(&mut self, inputs: &[&str], now: i64, now_mono: Instant) {
        let v = &mut self.victron;
        if !v.field_updated_at.is_empty() {
            // Stempel des ältesten Eingangs (Zähler, PV, Akku), nie „jetzt“, wenn ein Eingang älter ist.
            let meter_at = self.meter.updated_at.filter(|t| *t > 0).unwrap_or(now);
            let oldest =
                inputs.iter().filter_map(|f| v.field_updated_at.get(*f).copied()).filter(|t| *t > 0).fold(now.min(meter_at), i64::min);
            v.field_updated_at.insert("selfConsumptionW".into(), oldest);
            // A24: monoton dasselbe – nur wenn jeder Eingang eine Marke hat, sonst keine (Wanduhr).
            let meter_mono = if self.meter.updated_at.is_some_and(|t| t > 0) { self.meter.updated_mono } else { Some(now_mono) };
            let monos: Vec<Option<Instant>> = inputs
                .iter()
                .filter(|f| v.field_updated_at.get(**f).is_some_and(|t| *t > 0))
                .map(|f| v.field_updated_mono.get(*f).copied())
                .collect();
            match (meter_mono, monos.iter().all(Option::is_some)) {
                (Some(m), true) => {
                    let oldest = monos.into_iter().flatten().fold(now_mono.min(m), Instant::min);
                    v.field_updated_mono.insert("selfConsumptionW".into(), oldest);
                }
                _ => {
                    v.field_updated_mono.remove("selfConsumptionW");
                }
            }
        }
        // Node: `.concat(Number(state.meter?.sourceAt))` – die Empfangszeit des MQTT-Netzwerts zählt mit.
        let meter_src = self.meter.source_at.filter(|t| *t > 0);
        let source_at: Vec<i64> = ["pvPowerW", "pvAcW", "acPvL1W", "acPvL2W", "acPvL3W", "batteryPowerW"]
            .iter()
            .filter_map(|f| v.field_source_at.get(*f).copied())
            .filter(|t| *t > 0)
            .chain(meter_src)
            .collect();
        match source_at.iter().min() {
            Some(t) => {
                v.field_source_at.insert("selfConsumptionW".into(), *t);
                let monos: Vec<Option<Instant>> = ["pvPowerW", "pvAcW", "acPvL1W", "acPvL2W", "acPvL3W", "batteryPowerW"]
                    .iter()
                    .filter(|f| v.field_source_at.get(**f).is_some_and(|t| *t > 0))
                    .map(|f| v.field_source_mono.get(*f).copied())
                    .chain(meter_src.map(|_| self.meter.source_mono))
                    .collect();
                match monos.iter().all(Option::is_some).then(|| monos.iter().flatten().min().copied()).flatten() {
                    Some(m) => {
                        v.field_source_mono.insert("selfConsumptionW".into(), m);
                    }
                    None => {
                        v.field_source_mono.remove("selfConsumptionW");
                    }
                }
            }
            None => {
                v.field_source_at.remove("selfConsumptionW");
                v.field_source_mono.remove("selfConsumptionW");
            }
        }
    }

    // Zwei Sungrow-WR: Systemlast = Masterlast + Slave-PV − Slave-Akku (nur frisch gelesener Masterwert), dann eine
    // unplausible 0 bei Netzbezug durch die letzte gültige Last ersetzen (bis telemetryMaxAgeMs).
    fn derive_second_load(&mut self, second: &Option<sungrow::SecondTelemetry>, load_hidden: bool, now: i64, now_mono: Instant) {
        let v = &mut self.victron;
        let sc = v.get("selfConsumptionW");
        match (&second, sc) {
            (Some(sec), Some(load)) if !v.errors.contains_key("selfConsumptionW") => {
                v.sungrow_master_load_w = Some(load);
                let sys = (load + sec.pv_power_w.unwrap_or(0.0) - sec.battery_power_w.unwrap_or(0.0)).max(0.0);
                v.values.insert("selfConsumptionW".into(), Some(round_fixed(sys, 3)));
                if !v.field_updated_at.is_empty() {
                    v.field_updated_at.insert("selfConsumptionW".into(), now);
                    v.field_updated_mono.insert("selfConsumptionW".into(), now_mono);
                }
            }
            (None, _) => v.sungrow_master_load_w = None,
            _ => {}
        }
        let gi = v.grid_import_w.max(0.0);
        let load_now = v.get("selfConsumptionW").unwrap_or(0.0);
        if load_now.is_finite() && load_now > 0.0 {
            self.load_hold = Some((load_now, now, now_mono));
        } else if gi > 100.0
            && !load_hidden
            && let Some((w, _, _)) = self.load_hold.filter(|(_, _, at)| {
                // Alter monoton (A24): `monoStampAge(_sungrowLoadHold, 'at')`.
                (now_mono.saturating_duration_since(*at).as_millis() as f64) <= self.plan.telemetry_max_age_ms
            })
        {
            v.values.insert("selfConsumptionW".into(), Some(w));
        }
    }

    /// Energieflüsse für beide Akkus (siehe unten).
    fn derive_flows(&mut self, follower: Option<(f64, f64)>) {
        let v = &mut self.victron;
        // Energieflüsse: PV und Netz verteilen sich auf beide Akkus. Erst die Leistung von Akku zu Akku abziehen, dann für
        // die Summen rechnen und nach Leistungsanteil aufteilen; ohne zweite GX ist jede Summe der Hauptakku.
        let load = v.num("selfConsumptionW").max(0.0);
        let pv_total = v.pv_total_w.max(0.0);
        let (gi, ge) = (v.grid_import_w.max(0.0), v.grid_export_w.max(0.0));
        let (ch, dis) = (v.battery_charge_w.max(0.0), v.battery_discharge_w.max(0.0));
        let second_w = follower.map_or(0.0, |f| f.0);
        let (ch2, dis2) = (second_w.max(0.0), (-second_w).max(0.0));
        let to_second = dis.min(ch2);
        let from_second = dis2.min(ch);
        let (ch_main, dis_main) = (ch - from_second, dis - to_second);
        let ch_all = ch_main + (ch2 - to_second);
        let dis_all = dis_main + (dis2 - from_second);
        let main_share = |total: f64, mine: f64, all: f64| {
            if mine >= all {
                total
            } else if all > 0.0 {
                total * (mine / all)
            } else {
                0.0
            }
        };
        let solar_to_bat_all = pv_total.min(ch_all).max(0.0);
        let grid_to_bat_all = (ch_all - solar_to_bat_all).max(0.0);
        let bat_to_grid_all = dis_all.min(ge).max(0.0);
        let bat_direct_all = (dis_all - bat_to_grid_all).max(0.0);
        let solar_to_bat = main_share(solar_to_bat_all, ch_main, ch_all);
        let grid_to_bat = main_share(grid_to_bat_all, ch_main, ch_all);
        let bat_to_grid = main_share(bat_to_grid_all, dis_main, dis_all);
        let bat_direct = main_share(bat_direct_all, dis_main, dis_all);
        let grid_direct = (gi - grid_to_bat_all).max(0.0);
        v.solar_to_battery_w = solar_to_bat;
        v.grid_to_battery_w = grid_to_bat;
        v.battery_to_grid_w = bat_to_grid;
        v.battery_direct_use_w = bat_direct;
        v.grid_direct_use_w = grid_direct;
        v.solar_to_grid_w = (ge - bat_to_grid_all).max(0.0);
        v.solar_direct_use_w = pv_total.min((load - grid_direct - bat_direct_all).max(0.0)).max(0.0);
        v.second_battery = follower.map(|(_, soc)| SecondBattery {
            second_battery_charge_w: ch2,
            second_battery_discharge_w: dis2,
            second_solar_to_battery_w: (solar_to_bat_all - solar_to_bat).max(0.0),
            second_grid_to_battery_w: (grid_to_bat_all - grid_to_bat).max(0.0),
            second_battery_to_grid_w: (bat_to_grid_all - bat_to_grid).max(0.0),
            second_battery_direct_use_w: (bat_direct_all - bat_direct).max(0.0),
            second_battery_soc_pct: soc,
            battery_to_second_battery_w: to_second,
            second_battery_to_battery_w: from_second,
        });
    }

    /// Netzspannung (services/grid-voltage.js `onPoll`, Modbus-Zweig Victron bzw. Sungrow): fällig alle 30 s, nicht
    /// bei Zählerfehlern, nicht doppelt, läuft im Hintergrund (Node wartet nicht darauf).
    fn grid_voltage_tick(&mut self) {
        let (base, sungrow_src) = match (self.plan.grid_voltage.clone(), self.plan.grid_voltage_sungrow.clone()) {
            (Some(b), _) => (b, false),
            (None, Some(b)) => (b, true),
            (None, None) => return,
        };
        {
            let Ok(r) = self.gv_running.lock() else { return };
            if *r {
                return;
            }
        }
        // Takt monoton (A24): `nextModbusAt = mono() + firstDelayMs` beim Anlegen, dann + 30 s.
        let t = self.mono_ms();
        if t < self.gv_next_at {
            return;
        }
        self.gv_next_at = t + GRID_VOLTAGE_POLL_MS;
        if self.meter.consecutive_errors > 0 {
            return;
        }
        if let Ok(mut r) = self.gv_running.lock() {
            *r = true;
        }
        let src = self.source.clone();
        let running = self.gv_running.clone();
        let out = self.gv_result.clone();
        if sungrow_src {
            let clock = self.clock.clone();
            let now = move || (clock.now_ms(), clock.mono());
            self.gv_task = Some(tokio::spawn(read_sungrow_grid_voltage(src, base, out, running, now)));
            return;
        }
        // Victron: readModbus mit Unit-Suche (grid_voltage.rs); Suchzustand und Protokoll überdauern den Lauf.
        let search = self.gv_search.clone();
        let logs = self.gv_logs.clone();
        let mono_base = self.mono_base;
        let clock2 = self.clock.clone();
        self.gv_task = Some(tokio::spawn(async move {
            let mut st = search.lock().ok().and_then(|mut g| g.take()).unwrap_or_default();
            let prev = out.lock().ok().and_then(|g| g.clone());
            let (c1, c2, c3) = (clock2.clone(), clock2.clone(), clock2);
            let now_ms = move || c1.now_ms();
            let mono_ms = move || c2.mono().saturating_duration_since(mono_base).as_secs_f64() * 1000.0;
            let mono_mark = move || c3.mono();
            let clocks = crate::grid_voltage::GvClocks { now_ms: &now_ms, mono_ms: &mono_ms, mono_mark: &mono_mark };
            let mut log = Vec::new();
            let gv = st.read_modbus(&src, &base, prev.as_ref(), &clocks, &mut log).await;
            if let Ok(mut o) = out.lock() {
                *o = Some(gv);
            }
            if let Ok(mut g) = search.lock() {
                *g = Some(st);
            }
            if let Ok(mut l) = logs.lock() {
                l.extend(log);
            }
            if let Ok(mut r) = running.lock() {
                *r = false;
            }
        }));
    }
}

/// `readSungrow` (grid-voltage.js): FC 4 Doku 5019–5021 (V, 0,1) und 5036 (Hz, 0,1); ohne Spannung oder bei Fehler
/// bleiben die letzten Werte mit ihrer Messzeit stehen, der Fehler (≤ 160 Zeichen) steht daneben.
async fn read_sungrow_grid_voltage<S: RegisterSource>(
    src: S,
    base: ReadBase,
    out: Arc<Mutex<Option<GridVoltage>>>,
    running: Arc<Mutex<bool>>,
    now: impl Fn() -> (i64, Instant),
) {
    let first = src.read(base.req(4, 5018, 3));
    let res: Result<GridVoltage, String> = async {
        let regs = first.await?;
        let fr = src.read(base.req(4, 5035, 1)).await?;
        if regs.len() < 3 {
            return Err("grid_meter_unreadable".to_string());
        }
        let volt = |r: Option<&u16>| r.filter(|x| **x != 0xffff).map(|x| f64::from(*x) / 10.0);
        let gv = GridVoltage {
            l1: volt(regs.first()),
            l2: volt(regs.get(1)),
            l3: volt(regs.get(2)),
            frequency_hz: volt(fr.first()),
            updated_at: Some(now().0),
            phase_at: None,
            updated_mono: Some(now().1),
            error: None,
            source: Some("sungrow-inverter".into()),
            unit_id: Some(base.unit_id),
        };
        if gv.l1.is_none() && gv.l2.is_none() && gv.l3.is_none() {
            return Err("grid_meter_no_voltage".to_string());
        }
        Ok(gv)
    }
    .await;
    if let Ok(mut o) = out.lock() {
        match res {
            Ok(gv) => *o = Some(gv),
            Err(e) => {
                let prev = o.take().unwrap_or_default();
                *o = Some(GridVoltage {
                    error: Some(e.chars().take(160).collect()),
                    source: Some("sungrow-inverter".into()),
                    unit_id: prev.unit_id.or(Some(base.unit_id)),
                    ..prev
                });
            }
        }
    }
    if let Ok(mut r) = running.lock() {
        *r = false;
    }
}

/// Faktor des gelesenen int32-Zählers: Block = `meter`, Ersatzregister = `meter.fallback` (eigene Umrechnung).
fn meter_factor_of_reading(r: &MeterReading, m: &Conf) -> Result<f64, ReadError> {
    if r.source.as_deref() == Some("fallback") {
        let fb = match m.get("fallback") {
            Some(Value::Object(f)) => f.clone(),
            _ => Conf::new(),
        };
        meter_factor(&fb, "meter.fallback")
    } else {
        meter_factor(m, "meter")
    }
}

/// `meterPhaseConf(m, phase)`: Phasen erben Verbindung, Typ, Skala, Vorzeichen und Skalenfaktor vom Zähler.
fn meter_phase_conf(m: &Conf, phase: &Value) -> Option<Conf> {
    const INHERIT: [&str; 12] =
        ["fc", "host", "port", "unitId", "timeoutMs", "readType", "wordOrder", "signed", "notAvailableRaw", "scale", "sign", "sfAddress"];
    let Value::Object(p) = phase else { return None };
    let mut out = Conf::new();
    for k in INHERIT {
        if let Some(v) = m.get(k) {
            out.insert(k.into(), v.clone());
        }
    }
    for (k, v) in p {
        out.insert(k.clone(), v.clone());
    }
    Some(out)
}

/// `fetch(url)` + `res.json()` (Node: globales fetch, kein Proxy, Weiterleitungen wie fetch).
async fn spine_fetch(url: String) -> Result<Value, ReadError> {
    static HTTP: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    let Some(c) = HTTP.get_or_init(|| reqwest::Client::builder().no_proxy().build().ok()) else {
        return Err("fetch failed".to_string().into());
    };
    let res = c.get(url).send().await.map_err(|_| ReadError::from("fetch failed".to_string()))?;
    if !res.status().is_success() {
        return Err(format!("spine meter: HTTP {}", res.status().as_u16()).into());
    }
    // Abweichung A-P05-SPINE-2: Node liest `res.json()` ohne Grenze; die Zählerantwort ist wenige hundert Byte groß, mehr
    // als 1 MiB gilt als Fehler und wird nicht ganz in den Speicher geholt (kleine Geräte).
    const MAX_BODY: usize = 1 << 20;
    let mut res = res;
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| ReadError::from("fetch failed".to_string()))? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err("spine meter: Antwort zu groß".to_string().into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|e| format!("spine meter: Antwort ist kein gültiges JSON ({e})").into())
}
