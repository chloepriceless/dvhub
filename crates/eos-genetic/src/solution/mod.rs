//! Lösung und Energieplan des GENETIC-Laufs (`geneticsolution.py`, `core/emplan.py`,
//! `optimization/optimization.py`, Server-Routen in `server/eos.py`).
//!
//! Das Datenmodell steht in [`model`] ([`GeneticSolution`] und alle Unterstrukturen). Daraus
//! entstehen die drei JSON-Antworten des EOS-Servers, Zahl für Zahl wie im Python-Original:
//!
//! * [`optimize_response`] – Körper von `POST /v1/optimize` (FastAPI serialisiert die
//!   `GeneticSolution` samt `computed_field`s, NaN → `null`),
//! * [`optimization_solution`] – `GET /v1/energy-management/optimization/solution`
//!   (`GeneticSolution.optimization_solution()` → `OptimizationSolution` mit zwei
//!   `PydanticDateTimeDataFrame`s),
//! * [`energy_management_plan`] – `GET /v1/energy-management/plan`
//!   (`GeneticSolution.energy_management_plan()` → `EnergyManagementPlan`).
//!
//! Was nicht in der Lösung steht (Zeitzonen, Erzeugungszeitpunkt, Anweisungs-IDs, Start des
//! EMS-Laufs, Prognosespeicher für alte Nutzlasten), kommt über [`SolutionContext`].
//!
//! Zeitformate (beide geprüft gegen den Referenzstand):
//! * Pydantic (`DateTime`-Felder, `date_time`-Spalte): `YYYY-MM-DDTHH:MM:SS[.ffffff]±HH:MM`,
//!   Versatz 0 immer als `Z` – [`format_pydantic`].
//! * pendulum `to_iso8601_string()` (IDs `…@<zeit>`, Zeilenschlüssel der Datenrahmen): wie oben,
//!   aber `Z` nur, wenn die Zone `UTC` heißt (Europe/London im Winter: `+00:00`) –
//!   [`format_pendulum`].

pub mod model;
pub mod plan;

mod frame;
mod optsolution;

use chrono::{DateTime, FixedOffset, Offset, TimeZone, Utc};
use chrono_tz::Tz;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::params::{
    ElectricVehicleParameters, GeneticOptimizationParameters, HomeApplianceParameters, InputDateTime, SolarPanelBatteryParameters,
};

pub use model::*;
pub use plan::{EnergyManagementPlan, InstructionType, PlanInstruction, energy_management_plan_struct};

// --------------------------------------------------------------------------- Kontext

/// Woher die Anweisungs-IDs (`{resource_id}@{uuid4}`) kommen.
///
/// Python nimmt `uuid.uuid4()` (zufällig). Für reproduzierbare Pläne (Paritätstests) erzeugt
/// `Seeded` UUIDs der Version 4 aus splitmix64; `dump_reference.py` ersetzt in `emplan` den
/// `uuid4` durch denselben Generator. `List` nimmt fertige UUID-Texte in Erzeugungsreihenfolge
/// (Akku-, dann E-Auto-, dann Geräteanweisungen, jeweils zeitlich – vor dem Sortieren).
#[derive(Debug, Clone, PartialEq)]
pub enum InstructionIds {
    Seeded(u64),
    List(Vec<String>),
}

impl InstructionIds {
    /// Seed aus Uhrzeit und Prozess-ID – für den Betrieb (IDs sollen sich je Lauf unterscheiden).
    pub fn from_entropy() -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        InstructionIds::Seeded(nanos ^ (u64::from(std::process::id()) << 32) ^ 0xA076_1D64_78BD_642F)
    }
}

/// splitmix64 (Steele/Lea/Flood) – identisch zum Python-Gegenstück in `dump_reference.py`.
#[derive(Debug, Clone)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        SplitMix64(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// UUID Version 4 wie `uuid.UUID(int=(hi << 64) | lo, version=4)`.
    pub fn next_uuid4(&mut self) -> String {
        let mut hi = self.next_u64();
        let mut lo = self.next_u64();
        hi = (hi & !0xF000) | 0x4000;
        lo = (lo & !(0xC000u64 << 48)) | (0x8000u64 << 48);
        format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", hi >> 32, (hi >> 16) & 0xFFFF, hi & 0xFFFF, lo >> 48, lo & 0xFFFF_FFFF_FFFF)
    }
}

/// Alles, was `geneticsolution.py` außerhalb der Lösung liest.
#[derive(Debug, Clone)]
pub struct SolutionContext {
    /// `config.general.timezone` (Ortszeit des Standorts). Zeitzone von Slot 0, der
    /// Datenrahmen-Indizes (`tz`) und der Anweisungszeiten. Python nimmt die Zone von
    /// `start_solution_datetime`; im GENETIC-Lauf ist das immer diese Zone.
    pub timezone: Tz,
    /// Lokale Zeitzone des Serverprozesses (`pendulum.local_timezone()`). Python schreibt darin
    /// `generated_at`, die IDs, die Gerätezeitpunkte der Parameter (`to_datetime(value)` ohne
    /// Zone) und – Eigenheit des Validators – die Zeilenschlüssel der Datenrahmen. Bei DVhub
    /// gleich [`Self::timezone`].
    pub server_timezone: Tz,
    /// Erzeugungszeitpunkt (`to_datetime()` beim Bau von Lösung und Plan; Python ruft es je
    /// Objekt getrennt auf, die Zeiten unterscheiden sich dort um Mikrosekunden).
    pub generated_at: DateTime<Utc>,
    /// `get_ems().start_datetime` – nur genutzt, wenn `start_solution_datetime` fehlt.
    pub ems_start_datetime: Option<DateTime<FixedOffset>>,
    /// Quelle der Anweisungs-IDs des Plans.
    pub instruction_ids: InstructionIds,
    /// `config.devices.electric_vehicles[0].device_id` – Rückfall, wenn `ev_obj` da ist, aber
    /// `parameters.ev` fehlt (Python: sonst `"ev1"`).
    pub config_ev_device_id: Option<String>,
    /// Nur alte Nutzlasten (`controls_start_at_now == false`): Prognosereihen, wie sie
    /// `prediction.key_to_array(key, start, end, interval, fill_method)` liefern würde
    /// (Schlüssel z. B. `pvforecast_ac_power`, `elecprice_marketprice_wh`, Länge = Slots der
    /// Lösung, NaN = fehlend → Spalte entfällt wie in Python). Leer = leerer Prognosespeicher.
    pub legacy_prediction: Vec<(String, Vec<f64>)>,
}

impl SolutionContext {
    /// Kontext mit Standort- und Serverzone, Erzeugungszeit und Seed der Anweisungs-IDs.
    pub fn new(timezone: Tz, server_timezone: Tz, generated_at: DateTime<Utc>, id_seed: u64) -> Self {
        SolutionContext {
            timezone,
            server_timezone,
            generated_at,
            ems_start_datetime: None,
            instruction_ids: InstructionIds::Seeded(id_seed),
            config_ev_device_id: None,
            legacy_prediction: Vec::new(),
        }
    }

    /// `generated_at` in der Serverzone.
    pub fn generated_at_local(&self) -> DateTime<Tz> {
        self.generated_at.with_timezone(&self.server_timezone)
    }
}

// --------------------------------------------------------------------------- Fehler

/// Fehler, bei denen Python eine Ausnahme wirft (der EMS-Lauf liefert dann keine Lösung).
#[derive(Debug, Clone, PartialEq)]
pub struct SolutionError(pub String);

impl std::fmt::Display for SolutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SolutionError {}

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T, SolutionError> {
    Err(SolutionError(msg.into()))
}

// --------------------------------------------------------------------------- Zeitformate

fn push_offset(out: &mut String, offset_secs: i32) {
    let sign = if offset_secs < 0 { '-' } else { '+' };
    let a = offset_secs.unsigned_abs();
    out.push(sign);
    out.push_str(&format!("{:02}:{:02}", a / 3600, (a % 3600) / 60));
    if !a.is_multiple_of(60) {
        out.push_str(&format!(":{:02}", a % 60));
    }
}

fn format_base<Z: TimeZone>(dt: &DateTime<Z>) -> String {
    let mut s = dt.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string();
    let micros = dt.timestamp_subsec_micros() % 1_000_000;
    if micros != 0 {
        s.push_str(&format!(".{micros:06}"));
    }
    s
}

/// Pydantic-JSON eines Zeitpunkts: Mikrosekunden nur wenn ≠ 0, Versatz 0 als `Z`.
pub fn format_pydantic<Z: TimeZone>(dt: &DateTime<Z>) -> String {
    let off = dt.offset().fix().local_minus_utc();
    let mut s = format_base(dt);
    if off == 0 {
        s.push('Z');
    } else {
        push_offset(&mut s, off);
    }
    s
}

/// pendulum `to_iso8601_string()`: wie [`format_pydantic`], aber `Z` nur in der Zone `UTC`.
pub fn format_pendulum(dt: &DateTime<Tz>) -> String {
    let off = dt.offset().fix().local_minus_utc();
    let mut s = format_base(dt);
    if dt.timezone().name() == "UTC" {
        s.push('Z');
    } else {
        push_offset(&mut s, off);
    }
    s
}

/// JSON-Wert einer Zahl; NaN/±inf → `null` (wie Pydantic/FastAPI im JSON-Modus).
pub(crate) fn num(x: f64) -> Value {
    serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
}

pub(crate) fn to_json<T: Serialize>(t: &T) -> Value {
    serde_json::to_value(t).unwrap_or(Value::Null)
}

fn to_map<T: Serialize>(t: &T) -> Map<String, Value> {
    match to_json(t) {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

// --------------------------------------------------------------------------- Python-Helfer

/// Python `max(a, b)`: `b` nur, wenn `b > a` (NaN-Verhalten wie CPython).
pub(crate) fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

/// Python `min(a, b)`: `b` nur, wenn `b < a`.
pub(crate) fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

/// `BatteryOperationMode` (devicesabc.py), Reihenfolge wie im Enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryOperationMode {
    Idle,
    SelfConsumption,
    NonExport,
    PeakShaving,
    GridSupportExport,
    GridSupportImport,
    FrequencyRegulation,
    RampRateControl,
    ReserveBackup,
    OutageSupply,
    ForcedCharge,
    ForcedDischarge,
    Fault,
}

impl BatteryOperationMode {
    pub const ALL: [BatteryOperationMode; 13] = [
        Self::Idle,
        Self::SelfConsumption,
        Self::NonExport,
        Self::PeakShaving,
        Self::GridSupportExport,
        Self::GridSupportImport,
        Self::FrequencyRegulation,
        Self::RampRateControl,
        Self::ReserveBackup,
        Self::OutageSupply,
        Self::ForcedCharge,
        Self::ForcedDischarge,
        Self::Fault,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::SelfConsumption => "SELF_CONSUMPTION",
            Self::NonExport => "NON_EXPORT",
            Self::PeakShaving => "PEAK_SHAVING",
            Self::GridSupportExport => "GRID_SUPPORT_EXPORT",
            Self::GridSupportImport => "GRID_SUPPORT_IMPORT",
            Self::FrequencyRegulation => "FREQUENCY_REGULATION",
            Self::RampRateControl => "RAMP_RATE_CONTROL",
            Self::ReserveBackup => "RESERVE_BACKUP",
            Self::OutageSupply => "OUTAGE_SUPPLY",
            Self::ForcedCharge => "FORCED_CHARGE",
            Self::ForcedDischarge => "FORCED_DISCHARGE",
            Self::Fault => "FAULT",
        }
    }

    /// `mode.lower()` für Spaltennamen.
    pub fn lower(self) -> String {
        self.as_str().to_ascii_lowercase()
    }
}

/// `GeneticSolution._battery_operation_from_solution`: Steuersignale → Betriebsart + Faktor
/// (Vorrang Export > AC-Laden > DC-Laden > Entladen). Unzulässige Kombinationen sind Fehler.
pub fn battery_operation_from_solution(
    ac_charge: f64,
    dc_charge: f64,
    discharge_allowed: bool,
    battery_grid_export_allowed: bool,
    battery_grid_export_factor: f64,
) -> Result<(BatteryOperationMode, f64), SolutionError> {
    use BatteryOperationMode as M;
    if ac_charge <= 0.0 && dc_charge <= 0.0 && !discharge_allowed && !battery_grid_export_allowed {
        return Ok((M::Idle, 1.0));
    }
    if battery_grid_export_allowed {
        if ac_charge > 0.0 {
            return err("Illegal state: battery_grid_export_allowed cannot be combined with AC charging");
        }
        return Ok((M::GridSupportExport, py_min(py_max(battery_grid_export_factor, 0.0), 1.0)));
    }
    if ac_charge <= 0.0 && dc_charge <= 0.0 && discharge_allowed {
        return Ok((M::PeakShaving, 1.0));
    }
    if ac_charge > 0.0 && dc_charge <= 0.0 && !discharge_allowed {
        return Ok((M::GridSupportImport, ac_charge));
    }
    if ac_charge <= 0.0 && dc_charge > 0.0 && !discharge_allowed {
        return Ok((M::NonExport, dc_charge));
    }
    if ac_charge > 0.0 && dc_charge > 0.0 && !discharge_allowed {
        return Ok((M::ForcedCharge, ac_charge));
    }
    if ac_charge > 0.0 && dc_charge <= 0.0 && discharge_allowed {
        return err(format!("Illegal state: ac_charge: {} and discharge_allowed: {}", py_float(ac_charge), py_bool(discharge_allowed)));
    }
    if ac_charge <= 0.0 && dc_charge > 0.0 && discharge_allowed {
        return Ok((M::SelfConsumption, dc_charge));
    }
    if ac_charge > 0.0 && dc_charge > 0.0 && discharge_allowed {
        return err(format!("Illegal state: ac_charge: {} and discharge_allowed: {}", py_float(ac_charge), py_bool(discharge_allowed)));
    }
    Ok((M::Idle, 1.0))
}

fn py_float(x: f64) -> String {
    if x.is_nan() {
        "nan".into()
    } else if x.fract() == 0.0 && x.abs() < 1e16 {
        format!("{x:.1}")
    } else {
        format!("{x}")
    }
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// `GeneticSolution._peak_shaving_threshold_w` (D, #1531): Netzbezugsgrenze des Wechselrichters
/// [W], `None` ohne Grenze. Mit Grenze deckt ein gehaltener Akku den Bezug darüber, deshalb trägt
/// jede Akku-Anweisung sie.
pub(crate) fn peak_shaving_threshold_w(sol: &GeneticSolution) -> Option<f64> {
    sol.parameters.inverter.as_ref().and_then(|i| i.max_grid_import_power_w)
}

/// `GeneticSolution._slot_shaved_peak` (D): hat der Akku im simulierten Slot an der Grenze gekappt?
/// Aus `peak_shaving_wh_per_hour` (mehr als `GRID_IMPORT_LIMIT_TOLERANCE_WH`); ein Bezug genau an der
/// Grenze allein zählt nicht. Ohne Reihe (keine Grenze) nie.
pub(crate) fn slot_shaved_peak(sol: &GeneticSolution, result_idx: usize) -> bool {
    sol.result
        .peak_shaving_wh_per_hour
        .as_ref()
        .and_then(|s| s.get(result_idx))
        .is_some_and(|wh| wh.is_finite() && *wh > crate::devices::inverter::GRID_IMPORT_LIMIT_TOLERANCE_WH)
}

/// `GeneticSolution._soc_clamped_operation_factors`: Gen-Werte auf das physikalisch Machbare
/// beim erwarteten SoC (`soc_pct`) begrenzen. Ohne Hausakku unverändert. Mit `shaved_peak` (D: der
/// Akku kappte im Slot an der Grenze) behält ein gehaltener Slot seine AC-/DC-Ladefaktoren
/// ungekürzt – der Akku entlud im Slot und darf wieder laden, der Spielraum zu Slotbeginn begrenzt
/// das nicht.
pub fn soc_clamped_operation_factors(
    sol: &GeneticSolution,
    ac_charge: f64,
    dc_charge: f64,
    discharge_allowed: bool,
    soc_pct: f64,
    battery_grid_export_allowed: bool,
    shaved_peak: bool,
) -> Result<(f64, f64, bool, bool), SolutionError> {
    let Some(bat) = sol.parameters.pv_battery.as_ref() else {
        return Ok((ac_charge, dc_charge, discharge_allowed, battery_grid_export_allowed));
    };
    let min_soc = bat.min_soc_percentage as f64;
    let max_soc = bat.max_soc_percentage as f64;
    let capacity_wh = bat.capacity_wh as f64;
    let ch_eff = bat.charging_efficiency;
    let headroom_wh = py_max(0.0, (max_soc - soc_pct) / 100.0 * capacity_wh);
    let shaving_slot = shaved_peak && !discharge_allowed;

    let mut effective_ac = ac_charge;
    if effective_ac > 0.0 && !shaving_slot {
        if headroom_wh <= 0.0 {
            effective_ac = 0.0;
        } else {
            let inv = sol.parameters.inverter.as_ref();
            let ac_to_dc_eff = inv.map_or(1.0, |i| i.ac_to_dc_efficiency);
            let max_ac_cp_w = match inv.and_then(|i| i.max_ac_charge_power_w) {
                Some(w) => w,
                None => match bat.max_charge_power_w {
                    Some(w) => w,
                    None => {
                        return err("float() argument must be a string or a real number, not 'NoneType'");
                    }
                },
            };
            let slot_duration_h = sol.interval_seconds as f64 / 3600.0;
            let max_dc_per_slot_wh = effective_ac * max_ac_cp_w * slot_duration_h * ac_to_dc_eff * ch_eff;
            if max_dc_per_slot_wh > headroom_wh {
                effective_ac *= headroom_wh / max_dc_per_slot_wh;
            }
        }
    }
    let mut effective_dc = dc_charge;
    if effective_dc > 0.0 && headroom_wh <= 0.0 && !shaving_slot {
        effective_dc = 0.0;
    }
    let effective_dis = discharge_allowed && soc_pct > min_soc;
    let effective_grid_export = battery_grid_export_allowed && soc_pct > min_soc;
    Ok((effective_ac, effective_dc, effective_dis, effective_grid_export))
}

/// Gerätekennung des E-Autos (`_ev_device_id`).
pub(crate) fn ev_device_id(sol: &GeneticSolution, ctx: &SolutionContext) -> String {
    if let Some(ev) = &sol.parameters.ev {
        return ev.device_id.clone();
    }
    ctx.config_ev_device_id.clone().unwrap_or_else(|| "ev1".into())
}

/// `start_datetime = self.start_solution_datetime or get_ems().start_datetime`, in der
/// Standortzone.
pub(crate) fn start_datetime(sol: &GeneticSolution, ctx: &SolutionContext) -> Result<DateTime<Tz>, SolutionError> {
    match sol.start_solution_datetime.or(ctx.ems_start_datetime) {
        Some(dt) => Ok(dt.with_timezone(&ctx.timezone)),
        None => err("start_solution_datetime is None and no EMS start datetime in the context"),
    }
}

/// Slot des Laufbeginns ab Ortsmitternacht (`int((start_local - start_of_day) // interval)`);
/// 0 bei `controls_start_at_now`.
pub(crate) fn start_day_slot(sol: &GeneticSolution, start: &DateTime<Tz>, ctx: &SolutionContext) -> i64 {
    if sol.controls_start_at_now {
        return 0;
    }
    let local = start.with_timezone(&ctx.timezone);
    let date = local.date_naive();
    let midnight_naive = date.and_hms_opt(0, 0, 0).unwrap_or_default();
    let midnight =
        ctx.timezone.from_local_datetime(&midnight_naive).earliest().unwrap_or_else(|| ctx.timezone.from_utc_datetime(&midnight_naive));
    let micros = (local - midnight).num_microseconds().unwrap_or(0);
    let per = sol.interval_seconds.max(1) * 1_000_000;
    micros.div_euclid(per)
}

/// Startzeit + `secs` Sekunden (pendulum `add(seconds=…)`: absolute Zeit, DST-fest).
pub(crate) fn add_seconds(dt: &DateTime<Tz>, secs: i64) -> DateTime<Tz> {
    *dt + chrono::TimeDelta::seconds(secs)
}

// --------------------------------------------------------------------------- Parameter-JSON

/// Gerätezeitpunkt wie Pydantic ihn nach `to_datetime(value)` schreibt: in der Serverzone (mit
/// Zone) bzw. unverändert (ohne Zone, für die reine serde-Ausgabe).
fn device_datetime(v: Option<&InputDateTime>, server_tz: Option<Tz>) -> Value {
    match (v, server_tz) {
        (None, _) => Value::Null,
        (Some(InputDateTime::Aware(dt)), Some(tz)) => Value::String(format_pydantic(&dt.with_timezone(&tz))),
        (Some(InputDateTime::Aware(dt)), None) => Value::String(format_pydantic(dt)),
        (Some(d @ InputDateTime::Naive(_)), Some(tz)) => Value::String(format_pydantic(&d.resolve(tz))),
        (Some(InputDateTime::Naive(n)), None) => Value::String(format_base(&Utc.from_utc_datetime(n))),
    }
}

/// `start_solution_datetime` der Parameter: mit Versatz unverändert (`DateTime.instance`),
/// ohne Versatz Ortszeit des Servers (`to_datetime(value)`).
fn start_solution_datetime_json(v: Option<&InputDateTime>, server_tz: Option<Tz>) -> Value {
    match v {
        Some(InputDateTime::Aware(dt)) => Value::String(format_pydantic(dt)),
        other => device_datetime(other, server_tz),
    }
}

fn battery_json(b: &SolarPanelBatteryParameters, _tz: Option<Tz>) -> Value {
    // rc3: der Hausakku hat keine Datumsfelder (`full_charge_deadline_datetime` ist main #1486).
    Value::Object(to_map(b))
}

fn ev_json(e: &ElectricVehicleParameters, tz: Option<Tz>) -> Value {
    let mut m = to_map(e);
    m.insert("min_soc_deadline_datetime".into(), device_datetime(e.min_soc_deadline_datetime.as_ref(), tz));
    m.insert("charge_start_datetime".into(), device_datetime(e.charge_start_datetime.as_ref(), tz));
    Value::Object(m)
}

fn appliance_json(a: &HomeApplianceParameters, tz: Option<Tz>) -> Value {
    let mut m = to_map(a);
    m.insert("earliest_start_datetime".into(), device_datetime(a.earliest_start_datetime.as_ref(), tz));
    m.insert("deadline_datetime".into(), device_datetime(a.deadline_datetime.as_ref(), tz));
    Value::Object(m)
}

/// `GeneticOptimizationParameters.model_dump(mode="json")`.
///
/// `server_tz`: Zone, in die Python die Gerätezeitpunkte beim Validieren umrechnet (`None` =
/// unverändert lassen). `computed`: alte Namen (`pv_akku`, `eauto`, `pv_prognose_wh`, …) wie der
/// Server anhängen. `time_windows`/`shared_time_windows` der Geräte gehen unverändert durch
/// (`serde_json::Value`) – der Optimierer muss sie so füllen, wie Python sie im Lauf ergänzt.
pub fn parameters_json(p: &GeneticOptimizationParameters, server_tz: Option<Tz>, computed: bool) -> Value {
    let mut ems = to_map(&p.ems);
    if computed {
        for (new, old) in [
            ("pv_forecast_wh", "pv_prognose_wh"),
            ("electricity_price_per_wh", "strompreis_euro_pro_wh"),
            ("feed_in_tariff_per_wh", "einspeiseverguetung_euro_pro_wh"),
            ("price_per_wh_battery", "preis_euro_pro_wh_akku"),
            ("total_load", "gesamtlast"),
        ] {
            let v = ems.get(new).cloned().unwrap_or(Value::Null);
            ems.insert(old.into(), v);
        }
    }
    let mut m = Map::new();
    m.insert("ems".into(), Value::Object(ems));
    let battery = p.pv_battery.as_ref().map_or(Value::Null, |b| battery_json(b, server_tz));
    let ev = p.ev.as_ref().map_or(Value::Null, |e| ev_json(e, server_tz));
    m.insert("pv_battery".into(), battery.clone());
    m.insert("inverter".into(), p.inverter.as_ref().map_or(Value::Null, |i| Value::Object(to_map(i))));
    m.insert("ev".into(), ev.clone());
    m.insert("dishwasher".into(), p.dishwasher.as_ref().map_or(Value::Null, |a| appliance_json(a, server_tz)));
    m.insert("temperature_forecast".into(), to_json(&p.temperature_forecast));
    m.insert("start_solution".into(), to_json(&p.start_solution));
    m.insert("forecast_interval_seconds".into(), to_json(&p.forecast_interval_seconds));
    m.insert(
        "home_appliances".into(),
        p.home_appliances.as_ref().map_or(Value::Null, |list| Value::Array(list.iter().map(|a| appliance_json(a, server_tz)).collect())),
    );
    m.insert("start_solution_datetime".into(), start_solution_datetime_json(p.start_solution_datetime.as_ref(), server_tz));
    if computed {
        m.insert("pv_akku".into(), battery);
        m.insert("eauto".into(), ev);
    }
    Value::Object(m)
}

/// `GeneticSimulationResult` mit den alten deutschen `computed_field`s am Ende.
pub fn result_json(r: &GeneticSimulationResult) -> Value {
    let mut m = to_map(r);
    for (new, old) in RESULT_ALIASES {
        let v = m.get(*new).cloned().unwrap_or(Value::Null);
        m.insert((*old).to_string(), v);
    }
    Value::Object(m)
}

// --------------------------------------------------------------------------- Antworten

/// Körper von `POST /v1/optimize`: die `GeneticSolution` wie FastAPI sie schreibt
/// (`response_model=GeneticSolution`, JSON-Modus): alle Felder in Deklarationsreihenfolge, dann
/// die `computed_field`s `eautocharge_hours_float` und `eauto_obj`; in `parameters` und `result`
/// ebenso die alten Namen; NaN → `null`. DVhub liest daraus u. a. `start_solution` und
/// `start_solution_datetime` (Warmstart).
pub fn optimize_response(sol: &GeneticSolution, ctx: &SolutionContext) -> Value {
    let mut m = to_map(sol);
    m.insert("parameters".into(), parameters_json(&sol.parameters, Some(ctx.server_timezone), true));
    m.insert("result".into(), result_json(&sol.result));
    let ev_f = m.get("ev_charge_hours_float").cloned().unwrap_or(Value::Null);
    let ev_o = m.get("ev_obj").cloned().unwrap_or(Value::Null);
    m.insert("eautocharge_hours_float".into(), ev_f);
    m.insert("eauto_obj".into(), ev_o);
    Value::Object(m)
}

/// `GET /v1/energy-management/optimization/solution` – siehe [`optsolution`].
pub fn optimization_solution(sol: &GeneticSolution, ctx: &SolutionContext) -> Result<Value, SolutionError> {
    optsolution::optimization_solution(sol, ctx)
}

/// `GET /v1/energy-management/plan`: `EnergyManagementPlan` als JSON.
pub fn energy_management_plan(sol: &GeneticSolution, ctx: &SolutionContext) -> Result<Value, SolutionError> {
    Ok(to_json(&energy_management_plan_struct(sol, ctx)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeitformate_wie_pydantic_und_pendulum() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap_or(Tz::UTC);
        let london: Tz = "Europe/London".parse().unwrap_or(Tz::UTC);
        let t = Utc.with_ymd_and_hms(2026, 11, 10, 1, 2, 3).single().unwrap_or_default() + chrono::TimeDelta::microseconds(4500);
        assert_eq!(format_pendulum(&t.with_timezone(&Tz::UTC)), "2026-11-10T01:02:03.004500Z");
        assert_eq!(format_pendulum(&t.with_timezone(&london)), "2026-11-10T01:02:03.004500+00:00");
        assert_eq!(format_pydantic(&t.with_timezone(&london)), "2026-11-10T01:02:03.004500Z");
        assert_eq!(format_pydantic(&t.with_timezone(&berlin)), "2026-11-10T02:02:03.004500+01:00");
        let whole = Utc.with_ymd_and_hms(2026, 7, 1, 10, 0, 0).single().unwrap_or_default();
        assert_eq!(format_pydantic(&whole.with_timezone(&berlin)), "2026-07-01T12:00:00+02:00");
    }

    #[test]
    fn uuid4_aus_splitmix() {
        let mut g = SplitMix64::new(0x5EED_0000);
        // Gegenwert aus dump_reference.py (erste Anweisung jedes Referenzplans).
        assert_eq!(g.next_uuid4(), "1cc152e4-7d17-4d3c-bf9b-63dbefc71284");
    }
}
