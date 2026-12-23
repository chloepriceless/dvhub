//! Konfig- und Victron-Seite des Netzanschluss-Wächters (Node `resolveGridConnection`, `victronLimitExtra`,
//! `phaseVoltagesFromState`, `gridConnectionFromState`, `resolveBatteryLever`, `assistValueW`, `eosGridChargeCapW`,
//! `eosGridImportLimitW`, `wallboxGridCapW`, `capSetpointToGridConnection`).
//!
//! Konfiguration und Laufzeitzustand kommen als JSON-Sicht (`from_json`) und werden mit JS-Semantik gelesen
//! (`finite`, `Number(x)`, `x || y`). Die Uhr ist immer ein Parameter (`now_ms`).

use super::{
    ASSIST_MARGIN_W, AUTO_MARGIN_MIN_W, AUTO_MARGIN_PCT, BATTERY_TRACK_TOLERANCE_W, DEFAULT_BASE_LOAD_W, DEFAULT_RELEASE_HYSTERESIS_W,
    EOS_GRID_IMPORT_OFF_W, MAX_LIMIT_W, MIN_LIMIT_W, PHASE_VOLTAGE_MAX_AGE_MS, VICTRON_ASSUMED_PHASES, VICTRON_LIMIT_MAX_AGE_MS,
    VICTRON_LIMIT_RAISE_W, VOLTAGE_MAX_V, VOLTAGE_MIN_V, down, max_all, min_all, up,
};
use crate::import_limit::{NOMINAL_PHASE_VOLTAGE_V, cap_positive_setpoint, finite_value, smallest_limit};
use crate::js::{max as jmax, min as jmin, or_zero};
use dvhub_config::js::{number_to_string, prop, to_js_string, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::Value;

// --- Akku-Hebel ----------------------------------------------------------------------------------------------------------

/// Art des Akku-Hebels – nach dem, was das Profil schreiben kann, nicht nach dem Herstellernamen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeverKind {
    /// Victron: Sollwert-Decke; der Multi deckt über der AC-Eingangsgrenze selbst aus dem Akku.
    Victron,
    /// Netz-Sollwert und/oder Entladegrenze schreibbar → „Akku zuerst“ nativ.
    Native,
    /// Nichts davon → DVhub drosselt direkt die Lasten.
    None,
}

impl LeverKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Victron => "victron",
            Self::Native => "native",
            Self::None => "none",
        }
    }
}

/// Node `resolveBatteryLever(cfg)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatteryLever {
    pub kind: LeverKind,
    /// Netz-Sollwert schreibbar (Sollwert-Decke).
    pub setpoint: bool,
    /// Entladegrenze schreibbar (Akku-Hilfe).
    pub discharge: bool,
    /// Text für Leitstand/Status.
    pub text: String,
}

/// `String(cfg?.manufacturer || 'victron')`.
pub fn manufacturer_of(cfg: Option<&Value>) -> String {
    let m = prop(cfg, "manufacturer");
    if truthy(m) { to_js_string(m) } else { "victron".to_string() }
}

/// Akku-Hebel des Profils (Node `resolveBatteryLever`). Eigene Profile zählen genauso wie eingebaute.
pub fn resolve_battery_lever(cfg: Option<&Value>) -> BatteryLever {
    if manufacturer_of(cfg) == "victron" {
        return BatteryLever {
            kind: LeverKind::Victron,
            setpoint: true,
            discharge: false,
            text: "Akku zuerst — der Victron regelt selbst (Netz-Sollwert, AC-Eingangsgrenze)".to_string(),
        };
    }
    let transport = prop(prop(cfg, "victron"), "transport");
    let mqtt = truthy(transport) && to_js_string(transport) == "mqtt";
    let writable = |key: &str| {
        let c = prop(prop(cfg, "controlWrite"), key);
        if prop(c, "enabled") != Some(&Value::Bool(true)) {
            return false;
        }
        // emulate: Sollwert nachgebildet (Sungrow-EMS, T-0422) — schreibbar ohne eigenes Register.
        let set = |k: &str| !matches!(prop(c, k), None | Some(Value::Null));
        mqtt || set("address") || set("sunspec") || set("emulate")
    };
    // LG ESS über HTTPS und SMA Speedwire (DVhub 1.1): ohne beide Schalter des Betreibers schreibt der Treiber nichts – dann ist
    // dieser Sollwert kein Hebel. Entscheidend ist der Treiber (`emulate`), nicht der Herstellername.
    let switches = match prop(prop(prop(cfg, "controlWrite"), "gridSetpointW"), "emulate").and_then(Value::as_str) {
        Some("lg-ess-home-http") => Some("lgEss"),
        Some("sma-speedwire") => Some("sma"),
        _ => None,
    };
    let on = |s: &str, k: &str| prop(prop(cfg, s), k) == Some(&Value::Bool(true));
    let setpoint = writable("gridSetpointW") && switches.is_none_or(|s| on(s, "controlEnabled") && on(s, "alleinigerSteuerer"));
    let discharge = writable("maxDischargeW");
    if !setpoint && !discharge {
        return BatteryLever {
            kind: LeverKind::None,
            setpoint: false,
            discharge: false,
            text: "Akku nicht steuerbar — DVhub drosselt direkt die Lasten".to_string(),
        };
    }
    let via: Vec<&str> = [setpoint.then_some("Netz-Sollwert"), discharge.then_some("Entladegrenze")].into_iter().flatten().collect();
    BatteryLever { kind: LeverKind::Native, setpoint, discharge, text: format!("Akku zuerst über {}", via.join(" und ")) }
}

/// Entladegrenze, die den Überschuss aus dem Akku deckt (Node `assistValueW({ excessW, dischargeW, maxW })`):
/// aktuelle Entladung + Überschuss + Regelabstand, auf 100 W aufgerundet, höchstens `max_w`. Die Argumente sind
/// `Number(x)` (fehlendes `dischargeW` = 0); `|| 0` macht die Funktion selbst.
pub fn assist_value_w(excess_w: f64, discharge_w: f64, max_w: f64) -> f64 {
    let want = jmax(0.0, or_zero(discharge_w)) + jmax(0.0, or_zero(excess_w)) + ASSIST_MARGIN_W;
    jmin(jmax(0.0, or_zero(max_w).floor()), up(want))
}

// --- Wirksame Grenze -----------------------------------------------------------------------------------------------------

/// Warum der Wächter nicht regelt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridReason {
    /// Weder DVhub-Grenze noch Victron-Grenze eingetragen.
    NotSet,
    /// Grenze außerhalb 2 kW … 2 MW (Tippfehler).
    LimitInvalid,
}

impl GridReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotSet => "not_set",
            Self::LimitInvalid => "limit_invalid",
        }
    }
}

/// Woher die wirksame Grenze stammt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitSource {
    Victron,
    Dvhub,
}

impl LimitSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Victron => "victron",
            Self::Dvhub => "dvhub",
        }
    }
}

/// Steuerbare Lastart in der Reihenfolge des Kürzens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    Wallbox,
    Heater,
    Eebus,
}

impl LoadKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wallbox => "wallbox",
            Self::Heater => "heater",
            Self::Eebus => "eebus",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wallbox" => Some(Self::Wallbox),
            "heater" => Some(Self::Heater),
            "eebus" => Some(Self::Eebus),
            _ => None,
        }
    }
}

/// Reihenfolge, in der die steuerbaren Lasten nachgeben (der Akku immer zuerst), Node `ORDER_PRESETS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKey {
    WallboxFirst,
    HeaterFirst,
    EebusFirst,
}

impl OrderKey {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WallboxFirst => "wallbox_first",
            Self::HeaterFirst => "heater_first",
            Self::EebusFirst => "eebus_first",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "wallbox_first" => Some(Self::WallboxFirst),
            "heater_first" => Some(Self::HeaterFirst),
            "eebus_first" => Some(Self::EebusFirst),
            _ => None,
        }
    }
    pub fn order(self) -> [LoadKind; 3] {
        use LoadKind::{Eebus, Heater, Wallbox};
        match self {
            Self::WallboxFirst => [Wallbox, Heater, Eebus],
            Self::HeaterFirst => [Heater, Wallbox, Eebus],
            Self::EebusFirst => [Eebus, Wallbox, Heater],
        }
    }
}

/// Wie der Akku-Wechselrichter am Anschluss hängt (`gridConnection.batteryPhases`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryPhases {
    Three,
    L1,
    L2,
    L3,
}

impl BatteryPhases {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Three => "three",
            Self::L1 => "L1",
            Self::L2 => "L2",
            Self::L3 => "L3",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "three" => Some(Self::Three),
            "L1" => Some(Self::L1),
            "L2" => Some(Self::L2),
            "L3" => Some(Self::L3),
            _ => None,
        }
    }
}

/// Victron-Angaben für [`resolve_grid_connection`] (Node: zweites Argument `{ victronPhaseLimitA, victronReadError,
/// phaseVoltagesV, victronLimitW, victronIgnoredA }`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VictronInput {
    /// Reg. 2714 in A je Phase, nur endlich (`finite`).
    pub phase_limit_a: Option<f64>,
    /// `victronReadError === true`.
    pub read_error: bool,
    /// `phaseVoltagesV` als Liste (`Number(x)` je Element); `None` = keine Liste.
    pub phase_voltages_v: Option<Vec<f64>>,
    /// Stabilisierte Victron-Grenze (W), nur endlich.
    pub limit_w: Option<f64>,
    /// Ignorierter Wert unter 6 A, nur endlich.
    pub ignored_a: Option<f64>,
    /// Peak Shaving (P2, Christin 24.11.2026): Ziel aus `services/peak-shaving` (W), nur endlich und > 0. Gilt nur für die
    /// EOS-Grenzen ([`eos_grid_import_limit_w`], [`eos_grid_charge_cap_w`]): die kleinere aus beiden.
    pub peak_shaving_target_w: Option<f64>,
}

impl VictronInput {
    /// Aus dem JS-Argument (fehlend → alles leer).
    pub fn from_json(extra: Option<&Value>) -> Self {
        let g = |k: &str| prop(extra, k);
        VictronInput {
            phase_limit_a: finite_value(g("victronPhaseLimitA")),
            read_error: g("victronReadError") == Some(&Value::Bool(true)),
            phase_voltages_v: match g("phaseVoltagesV") {
                Some(Value::Array(a)) => Some(a.iter().map(|x| to_number(Some(x))).collect()),
                _ => None,
            },
            limit_w: finite_value(g("victronLimitW")),
            ignored_a: finite_value(g("victronIgnoredA")),
            peak_shaving_target_w: finite_value(g("peakShavingTargetW")).filter(|w| *w > 0.0),
        }
    }
}

/// Wirksame Einstellungen des Netzanschlusses (Node `resolveGridConnection`). `active` = Grenze gültig eingetragen;
/// dann sind `limit_w`, `target_w` und `ceiling_target_w` gesetzt.
#[derive(Debug, Clone, PartialEq)]
pub struct GridConnection {
    pub active: bool,
    pub reason: Option<GridReason>,
    /// Harte Grenze (W): kleinste aus DVhub-Einstellung und Victron-Grenze.
    pub limit_w: Option<f64>,
    pub limit_source: Option<LimitSource>,
    pub limit_text: Option<String>,
    pub dvhub_limit_w: Option<f64>,
    pub victron_phase_limit_a: Option<f64>,
    pub victron_read_error: bool,
    pub victron_ignored_a: Option<f64>,
    /// Abstand zwischen harter Grenze und Ziel (W).
    pub margin_w: f64,
    pub margin_text: Option<&'static str>,
    /// Ziel (W): strengeres aus Victron-Grenze OHNE Abstand und DVhub-Grenze MIT ihrem Abstand.
    pub target_w: Option<f64>,
    /// Decke für den Akku-Sollwert: Ziel, aber mindestens die Einregel-Toleranz unter der harten Grenze.
    pub ceiling_target_w: Option<f64>,
    pub phase_limit_a: Option<f64>,
    pub phase_source: Option<LimitSource>,
    pub phase_limit_w: Option<f64>,
    pub phase_limits_w: Option<[f64; 3]>,
    pub phase_margin_w: Option<f64>,
    pub phase_target_w: Option<f64>,
    pub phase_targets_w: Option<[f64; 3]>,
    pub release_hysteresis_w: f64,
    pub base_load_w: f64,
    pub order_key: OrderKey,
    pub order: [LoadKind; 3],
    pub battery_phases: Option<BatteryPhases>,
    pub manufacturer: String,
    pub battery: BatteryLever,
    /// Sollwert-Decke = positiver Netz-Sollwert als Bezug am Zähler (Victron ESS und jedes Profil mit Netz-Sollwert).
    pub battery_supported: bool,
    /// Akku zuerst nativ (Nicht-Victron): Akku-Hilfe und Wartezeit für den Akku.
    pub battery_native: bool,
}

/// `(x).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })`. ICU rundet die **kürzeste**
/// Dezimaldarstellung „halb weg von null“ (nicht den exakten Binärwert wie `toFixed`: 29,15 → „29,2“, `toFixed`
/// „29.1“) und gruppiert Tausender mit Punkt.
pub fn de_one_decimal(x: f64) -> String {
    if x.is_nan() {
        return "NaN".to_string();
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x.is_infinite() {
        return format!("{sign}∞");
    }
    // Rust `{}` für f64: kürzeste Darstellung, die zurück denselben Wert ergibt, ohne Exponent.
    let s = format!("{}", x.abs());
    let (int_s, frac_s) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let mut digits: Vec<u8> = int_s.bytes().map(|b| b - b'0').collect();
    digits.push(frac_s.bytes().next().map_or(0, |b| b - b'0'));
    if frac_s.as_bytes().get(1).is_some_and(|&b| b >= b'5') {
        let mut i = digits.len();
        loop {
            if i == 0 {
                digits.insert(0, 1);
                break;
            }
            i -= 1;
            if digits[i] == 9 {
                digits[i] = 0;
            } else {
                digits[i] += 1;
                break;
            }
        }
    }
    let frac = digits.pop().unwrap_or(0);
    let n = digits.len();
    let mut out = String::from(sign);
    for (i, d) in digits.iter().enumerate() {
        if i > 0 && (n - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(char::from(b'0' + d));
    }
    out.push(',');
    out.push(char::from(b'0' + frac));
    out
}

/// `kw(w)` in Node: W → kW mit einer Nachkommastelle (de-DE).
fn kw(w: f64) -> String {
    de_one_decimal(w / 1000.0)
}

/// Gemessene Spannung je Phase, sonst 230 V (Node: frisch und 150–300 V).
fn phase_volts(v: &VictronInput) -> [f64; 3] {
    std::array::from_fn(|i| {
        let x = v.phase_voltages_v.as_ref().map_or(f64::NAN, |a| a.get(i).copied().unwrap_or(f64::NAN));
        if x.is_finite() && (VOLTAGE_MIN_V..=VOLTAGE_MAX_V).contains(&x) { x } else { NOMINAL_PHASE_VOLTAGE_V }
    })
}

/// `xs.slice(0, VICTRON_ASSUMED_PHASES).reduce((a, b) => a + b, 0)`.
fn volt_sum(volts: &[f64; 3]) -> f64 {
    volts[..VICTRON_ASSUMED_PHASES].iter().fold(0.0, |a, b| a + b)
}

/// `finite(x) && Number(x) >= 0 ? Math.round(Number(x)) : fallback`.
fn round_or(v: Option<&Value>, fallback: f64) -> f64 {
    match finite_value(v) {
        Some(x) if x >= 0.0 => math_round(x),
        _ => fallback,
    }
}

/// Wirksame Einstellungen (Node `resolveGridConnection(cfg, extra)`). Kein Beta-Gate: die Grenze schützt die
/// Sicherungen.
///
/// Ziel = das strengere aus **Victron-Grenze ohne Abstand** (Reg. 2714; der GX hat schon einen Puffer, Christin
/// 07.11.2026) und **DVhub-Grenze mit ihrem Abstand** (3 %, mindestens 1 kW, höchstens die halbe Grenze). Je Phase
/// genauso (DVhub-Abstand ein Drittel).
pub fn resolve_grid_connection(cfg: Option<&Value>, v: &VictronInput) -> GridConnection {
    // `cfg?.gridConnection || {}`: Nicht-Objekte liefern keine Felder (prop).
    let c = prop(cfg, "gridConnection");
    let g = |k: &str| prop(c, k);
    let limit_kw = finite_value(g("limitKw")).filter(|x| *x > 0.0);
    let dv_set = limit_kw.is_some();
    let raw_w = limit_kw.map(|x| x * 1000.0);
    let dv_limit_w = raw_w.filter(|w| *w >= MIN_LIMIT_W && *w <= MAX_LIMIT_W).map(math_round);
    let dv_valid = dv_limit_w.is_some();
    // Spannung je Phase: Eine Grenze in A gilt für den Strom — bei 220 V sind 40 A nur 8,8 kW (Christin 07.11.2026).
    let volts = phase_volts(v);
    // Victron Reg. 2714 AcInputLimit, A je Phase; kW-Grenze = A × Summe der Phasenspannungen (dreiphasig angenommen),
    // auf 100 W abgerundet; den stabilisierten Wert (Hysterese) liefert victron_limit_extra mit.
    let v_a = v.phase_limit_a.filter(|a| *a >= 6.0 && *a <= 4000.0);
    let v_limit_w = v_a.map(|a| {
        let exact = a * volt_sum(&volts);
        match v.limit_w {
            Some(w) if w > 0.0 && w <= exact => w,
            _ => down(exact),
        }
    });
    let set = dv_set || v_a.is_some();
    let valid = dv_valid || v_a.is_some();
    let limit_w = smallest_limit(dv_limit_w.into_iter().chain(v_limit_w));
    let limit_source = limit_w.map(|l| match v_limit_w {
        Some(vw) if l == vw && dv_limit_w.is_none_or(|d| vw < d) => LimitSource::Victron,
        _ => LimitSource::Dvhub,
    });
    // Abstand gehört zur DVhub-Einstellung und wird an ihr bemessen.
    let margin_base = dv_limit_w.or(limit_w);
    let auto_margin = margin_base.map_or(AUTO_MARGIN_MIN_W, |b| jmax(AUTO_MARGIN_MIN_W, math_round(b * AUTO_MARGIN_PCT / 100.0)));
    let margin_raw = round_or(g("marginW"), auto_margin);
    let dv_margin_w = margin_base.map_or(margin_raw, |b| jmin(math_round(b / 2.0), margin_raw));
    // Ziel: Victron-Grenze OHNE Abstand, DVhub-Grenze MIT Abstand; das strengere gilt.
    let target_w = limit_w.and_then(|_| smallest_limit(dv_limit_w.map(|d| d - dv_margin_w).into_iter().chain(v_limit_w)));
    let margin_w = match (limit_w, target_w) {
        (Some(l), Some(t)) => l - t,
        _ => dv_margin_w,
    };

    let dv_phase_a = finite_value(g("phaseLimitA")).filter(|a| *a >= 6.0 && *a <= 4000.0);
    let phase_a = smallest_limit(dv_phase_a.into_iter().chain(v_a));
    let phase_source = phase_a.map(|p| match v_a {
        Some(va) if p == va && dv_phase_a.is_none_or(|d| va < d) => LimitSource::Victron,
        _ => LimitSource::Dvhub,
    });
    let on = limit_w.is_some() && phase_a.is_some();
    let dv_phase_w = dv_phase_a.filter(|_| on).map(|a| volts.map(|x| math_round(a * x)));
    let v_phase_w = v_a.filter(|_| on).map(|a| volts.map(|x| math_round(a * x)));
    // Bei `on` begrenzt mindestens eine Quelle je Phase – NaN steht nie im Ergebnis.
    let per_phase = |dv_minus: f64| -> [f64; 3] {
        std::array::from_fn(|i| {
            smallest_limit(dv_phase_w.map(|w| w[i] - dv_minus).into_iter().chain(v_phase_w.map(|w| w[i]))).unwrap_or(f64::NAN)
        })
    };
    let phase_limits_w = on.then(|| per_phase(0.0));
    let phase_limit_w = phase_limits_w.map(min_all);
    let dv_phase_margin_w = dv_phase_w.map_or(0.0, |w| jmin(math_round(min_all(w) / 2.0), math_round(dv_margin_w / 3.0)));
    let phase_targets_w = on.then(|| per_phase(dv_phase_margin_w));
    let phase_target_w = phase_targets_w.map(min_all);
    let phase_margin_w = match (phase_limit_w, phase_limits_w, phase_targets_w) {
        (Some(_), Some(l), Some(t)) => Some(max_all(std::iter::once(0.0).chain((0..3).map(|i| l[i] - t[i])))),
        _ => None,
    };

    let release_hysteresis_w = round_or(g("releaseHysteresisW"), DEFAULT_RELEASE_HYSTERESIS_W);
    let base_raw = round_or(g("baseLoadW"), DEFAULT_BASE_LOAD_W);
    let base_load_w = target_w.map_or(base_raw, |t| jmin(base_raw, t));
    // Decke für den Akku-Sollwert: Der Multi regelt den Bezug nur ungefähr auf den Sollwert. Liegt das Ziel an der
    // harten Grenze (Victron ohne Abstand), hält die Decke die Einregel-Toleranz darunter – nur für die Akku-Ladung.
    let ceiling_target_w = match (target_w, limit_w) {
        (Some(t), Some(l)) => Some(jmax(0.0, jmin(t, l - BATTERY_TRACK_TOLERANCE_W))),
        _ => None,
    };
    let order_key = match g("order") {
        Some(Value::String(s)) => OrderKey::parse(s),
        _ => None,
    }
    .unwrap_or(OrderKey::WallboxFirst);
    let battery_phases = match g("batteryPhases") {
        Some(Value::String(s)) => BatteryPhases::parse(s),
        _ => None,
    };
    let manufacturer = manufacturer_of(cfg);
    let battery = resolve_battery_lever(cfg);
    let reason = if !set {
        Some(GridReason::NotSet)
    } else if !valid {
        Some(GridReason::LimitInvalid)
    } else {
        None
    };
    // JS: `null / 1000` = 0 (kommt bei gesetzter Quelle nicht vor).
    let kwo = |w: Option<f64>| kw(w.unwrap_or(0.0));
    let limit_text = limit_source.map(|s| match s {
        LimitSource::Victron => {
            let dv = dv_limit_w.map_or(String::new(), |d| format!(" (DVhub-Einstellung {} kW)", kw(d)));
            format!("von Victron: {} A je Phase ≈ {} kW{dv}", a_text(v_a), kwo(v_limit_w))
        }
        LimitSource::Dvhub => {
            let vic = v_a.map_or(String::new(), |_| format!(" (Victron: {} A je Phase ≈ {} kW)", a_text(v_a), kwo(v_limit_w)));
            format!("DVhub-Einstellung: {} kW{vic}", kwo(dv_limit_w))
        }
    });
    let margin_text =
        limit_w.and_then(|_| (limit_source == Some(LimitSource::Victron) && margin_w == 0.0).then_some("kein Abstand (Victron-Grenze)"));
    GridConnection {
        active: reason.is_none(),
        reason,
        limit_w,
        limit_source,
        limit_text,
        dvhub_limit_w: dv_limit_w,
        victron_phase_limit_a: v_a,
        victron_read_error: v.read_error,
        victron_ignored_a: v.ignored_a,
        margin_w,
        margin_text,
        target_w,
        ceiling_target_w,
        phase_limit_a: limit_w.and(phase_a),
        phase_source: limit_w.and(phase_source),
        phase_limit_w,
        phase_limits_w,
        phase_margin_w,
        phase_target_w,
        phase_targets_w,
        release_hysteresis_w,
        base_load_w,
        order_key,
        order: order_key.order(),
        battery_phases,
        manufacturer,
        battery_supported: battery.setpoint,
        battery_native: battery.kind == LeverKind::Native,
        battery,
    }
}

/// `${vA}` (JS-Zahl als Text; `null` → „null“).
fn a_text(a: Option<f64>) -> String {
    a.map_or_else(|| "null".to_string(), number_to_string)
}

/// Höchste Akku-Ladeleistung **aus dem Netz**, mit der ein EOS ohne eigene Bezugsgrenze planen darf (Node
/// `eosGridChargeCapW(cfg, extra)`): Ziel − Grundlast − (E-Auto voll, wenn EOS es gerade plant). `None` = keine Grenze.
/// `ev_planned`: `extra.evPlanned` (`None` = nicht angegeben → nach `optimizer.eosOptimizeEv`; sonst `=== true`).
pub fn eos_grid_charge_cap_w(cfg: Option<&Value>, v: &VictronInput, ev_planned: Option<bool>) -> Option<f64> {
    let r = resolve_grid_connection(cfg, v);
    // Peak Shaving (P2): die kleinere Grenze gilt auch für den Behelf.
    let ps = v.peak_shaving_target_w;
    if !r.active && ps.is_none() {
        return None;
    }
    let target_w = smallest_limit([if r.active { r.target_w } else { None }, ps].into_iter().flatten());
    let opt = prop(cfg, "optimizer");
    let eos_ev = prop(opt, "eosOptimizeEv") == Some(&Value::Bool(true));
    let planned = ev_planned.unwrap_or(eos_ev);
    let ev_w = if eos_ev && planned {
        let n = to_number(prop(opt, "evMaxChargeW"));
        jmax(0.0, if n.is_nan() || n == 0.0 { 5000.0 } else { n })
    } else {
        0.0
    };
    Some(jmax(0.0, target_w.unwrap_or(f64::NAN) - r.base_load_w - ev_w))
}

/// Bezugsgrenze für EOS (W): Ziel (Grenze − Sicherheitsabstand), ohne Grenze der Aus-Wert
/// [`EOS_GRID_IMPORT_OFF_W`] (Node `eosGridImportLimitW`).
pub fn eos_grid_import_limit_w(cfg: Option<&Value>, v: &VictronInput) -> f64 {
    let r = resolve_grid_connection(cfg, v);
    // Peak Shaving (P2): ist es aktiv, bekommt EOS die kleinere Grenze aus Netzanschluss und Peak Shaving.
    smallest_limit([if r.active { r.target_w } else { None }, v.peak_shaving_target_w].into_iter().flatten())
        .unwrap_or(EOS_GRID_IMPORT_OFF_W)
}

// --- Victron-Grenze aus dem Laufzeitzustand ------------------------------------------------------------------------------

/// Netzspannung je Phase aus `state.victron.gridVoltage`.
#[derive(Debug, Clone, PartialEq)]
pub struct GridVoltageView {
    /// `Number(gv.updatedAt)`
    pub updated_at_ms: f64,
    /// `gv.l1 … gv.l3`, nur echte Zahlen (`typeof v === 'number'`).
    pub l: [Option<f64>; 3],
}

/// Was die Victron-Seite aus dem Laufzeitzustand liest (`state.victron`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct VictronView {
    /// `state && typeof state === 'object'` – nur dann merkt Node sich die Hysterese (WeakMap je Zustand).
    pub state_is_object: bool,
    /// `Number(v.acInputLimitA)` (Reg. 2714, A je Phase; −1 = aus).
    pub ac_input_limit_a: f64,
    /// `Number(v.fieldUpdatedAt?.acInputLimitA) || 0` – letzte **erfolgreiche** Lesung.
    pub ac_input_limit_at_ms: f64,
    /// `Boolean(v.errors?.acInputLimitA)` – letzte Lesung gescheitert.
    pub ac_input_limit_error: bool,
    /// `state.victron.gridVoltage`, wenn es ein Objekt ist.
    pub grid_voltage: Option<GridVoltageView>,
}

impl VictronView {
    /// Aus dem Laufzeitzustand (`state`, JSON).
    pub fn from_json(state: Option<&Value>) -> Self {
        let victron = prop(state, "victron");
        // `state?.victron || {}`
        let v = if truthy(victron) { victron } else { None };
        let grid_voltage = match prop(victron, "gridVoltage") {
            Some(gv @ (Value::Object(_) | Value::Array(_))) => Some(GridVoltageView {
                updated_at_ms: to_number(prop(Some(gv), "updatedAt")),
                l: ["l1", "l2", "l3"].map(|k| prop(Some(gv), k).and_then(Value::as_f64)),
            }),
            _ => None,
        };
        VictronView {
            state_is_object: matches!(state, Some(Value::Object(_) | Value::Array(_))),
            ac_input_limit_a: to_number(prop(v, "acInputLimitA")),
            ac_input_limit_at_ms: or_zero(to_number(prop(prop(v, "fieldUpdatedAt"), "acInputLimitA"))),
            ac_input_limit_error: truthy(prop(prop(v, "errors"), "acInputLimitA")),
            grid_voltage,
        }
    }
}

/// Gemessene Phasenspannungen `[l1, l2, l3]` (unplausibel = `None`) oder `None` (Node `phaseVoltagesFromState`): nur
/// frisch (≤ 2 min) und 150–300 V; ist keine Phase plausibel, `None`.
pub fn phase_voltages_from_state(state: &VictronView, now_ms: f64) -> Option<[Option<f64>; 3]> {
    let gv = state.grid_voltage.as_ref()?;
    let at = gv.updated_at_ms;
    if !at.is_finite() || at <= 0.0 || now_ms - at > PHASE_VOLTAGE_MAX_AGE_MS {
        return None;
    }
    let out = gv.l.map(|v| v.filter(|x| (VOLTAGE_MIN_V..=VOLTAGE_MAX_V).contains(x)));
    out.iter().any(Option::is_some).then_some(out)
}

/// Gemerkte Victron-Grenze (Node: `WeakMap` je Laufzeit-Zustand). Die Schale hält sie neben dem Zustand.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VictronHeld {
    /// A je Phase, zu dem `w` gehört.
    pub a: f64,
    /// Gehaltene Grenze (W).
    pub w: f64,
}

/// Victron-Grenze aus dem Laufzeitzustand (Node `victronLimitExtra(state, now, cfg)`).
#[derive(Debug, Clone, PartialEq)]
pub struct VictronLimit {
    /// `false`: anderes Profil – Node liefert dann nur vier Felder (ohne `victronLimitAgeMs`, `victronIgnoredA`).
    pub victron_profile: bool,
    /// A je Phase oder `None` (aus, −1, veraltet, unplausibel).
    pub phase_limit_a: Option<f64>,
    pub read_error: bool,
    /// Alter des gültigen Werts (ms).
    pub limit_age_ms: Option<f64>,
    /// Gelesener Wert unter 6 A: gilt nicht, wird aber gemeldet.
    pub ignored_a: Option<f64>,
    pub phase_voltages_v: Option<[Option<f64>; 3]>,
    /// Stabilisierte Grenze (W).
    pub limit_w: Option<f64>,
}

impl VictronLimit {
    /// Als Eingabe für [`resolve_grid_connection`] (Node reicht das Objekt durch; `null` je Phase → `Number(null)` = 0,
    /// unplausibel → 230 V).
    pub fn input(&self) -> VictronInput {
        VictronInput {
            phase_limit_a: self.phase_limit_a,
            read_error: self.read_error,
            phase_voltages_v: self.phase_voltages_v.map(|p| p.iter().map(|x| x.unwrap_or(0.0)).collect()),
            limit_w: self.limit_w,
            ignored_a: self.ignored_a,
            peak_shaving_target_w: None,
        }
    }
}

/// Victron-Grenze aus dem Zustand (Node `victronLimitExtra`). Nur mit dem Victron-Profil (Standard; `cfg` fehlt oder
/// falsy = Victron).
///
/// **Fail-safe:** Ein Lesefehler von Reg. 2714 hebt die Grenze nicht auf – der zuletzt gelesene Wert
/// gilt bis [`VICTRON_LIMIT_MAX_AGE_MS`] nach der letzten erfolgreichen Lesung weiter, danach nur noch die
/// DVhub-Einstellung.
///
/// **Hysterese:** Die Grenze folgt sofort nach unten, nach oben erst ab
/// [`VICTRON_LIMIT_RAISE_W`] Zuwachs, jeweils auf 100 W abgerundet. `held` ist der Merker je Laufzeit-Zustand (Node:
/// `WeakMap`); er wird nur bei einem Objekt-Zustand gelesen und geschrieben.
pub fn victron_limit_extra(state: &VictronView, now_ms: f64, cfg: Option<&Value>, held: &mut Option<VictronHeld>) -> VictronLimit {
    let phase_voltages_v = phase_voltages_from_state(state, now_ms);
    if truthy(cfg) && manufacturer_of(cfg) != "victron" {
        return VictronLimit {
            victron_profile: false,
            phase_limit_a: None,
            read_error: false,
            limit_age_ms: None,
            ignored_a: None,
            phase_voltages_v,
            limit_w: None,
        };
    }
    let at = state.ac_input_limit_at_ms;
    let a = state.ac_input_limit_a;
    let fresh = at > 0.0 && now_ms - at <= VICTRON_LIMIT_MAX_AGE_MS;
    let error = state.ac_input_limit_error;
    let phase_limit_a = (fresh && (6.0..=4000.0).contains(&a)).then_some(a);
    let limit_w = phase_limit_a.map(|pla| {
        let volts: [f64; 3] = std::array::from_fn(|i| phase_voltages_v.and_then(|p| p[i]).unwrap_or(NOMINAL_PHASE_VOLTAGE_V));
        let exact = pla * volt_sum(&volts);
        let floor = down(exact);
        let kept = held.filter(|h| state.state_is_object && h.a == pla && exact >= h.w && floor < h.w + VICTRON_LIMIT_RAISE_W);
        let w = kept.map_or(floor, |h| h.w);
        if state.state_is_object {
            *held = Some(VictronHeld { a: pla, w });
        }
        w
    });
    VictronLimit {
        victron_profile: true,
        phase_limit_a,
        read_error: error,
        limit_age_ms: phase_limit_a.map(|_| math_round(now_ms - at)),
        ignored_a: (fresh && !error && a > 0.0 && a < 6.0).then_some(a),
        phase_voltages_v,
        limit_w,
    }
}

/// [`resolve_grid_connection`] mit dem Victron-Wert aus dem Laufzeit-Zustand (Node `gridConnectionFromState`).
pub fn grid_connection_from_state(cfg: Option<&Value>, state: &VictronView, now_ms: f64, held: &mut Option<VictronHeld>) -> GridConnection {
    // Node `victronLimitExtra(state, now, cfg || {})`: ein falsy `cfg` zählt wie `{}` = Victron – wie fehlendes `cfg`.
    resolve_grid_connection(cfg, &victron_limit_extra(state, now_ms, cfg, held).input())
}

// --- Hebel für andere Dienste --------------------------------------------------------------------------------------------

/// Grenze für die Wallbox (EOS-Brücke `getGridCapW`): §14a-Anteil und Netzanschluss – die kleinste gilt, `None` =
/// frei (Node `wallboxGridCapW`; Argumente schon `finite`-geprüft).
pub fn wallbox_grid_cap_w(p14a_cap_w: Option<f64>, grid_connection_cap_w: Option<f64>) -> Option<f64> {
    smallest_limit(p14a_cap_w.into_iter().chain(grid_connection_cap_w))
}

/// Deckel für den Netz-Sollwert (`applyControlTarget`): senkt nur positive Sollwerte (Node
/// `capSetpointToGridConnection`; `None` = unverändert, `Some(w)` = auf `w` gesenkt – Node `{ value, clamped }`).
pub fn cap_setpoint_to_grid_connection(value: Option<&Value>, ceiling_w: Option<&Value>) -> Option<f64> {
    cap_positive_setpoint(value, ceiling_w)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LG ESS über HTTPS: ohne beide Schalter des Betreibers ist der Akku kein Hebel (der Treiber schreibt dann nichts), auch
    /// wenn das Profil den nachgebildeten Sollwert anbietet – gleich unter welchem Herstellernamen.
    #[test]
    fn lg_ess_https_hebel_nur_mit_beiden_schaltern() {
        let cfg = |name: &str, on: Value, allein: Value| {
            serde_json::json!({"manufacturer": name, "lgEss": {"controlEnabled": on, "alleinigerSteuerer": allein},
                "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "lg-ess-home-http"}}})
        };
        let t = Value::Bool(true);
        for name in ["lg-ess-home-http", "mein-lg"] {
            assert!(resolve_battery_lever(Some(&cfg(name, t.clone(), t.clone()))).setpoint, "{name}");
            for off in [Value::Bool(false), Value::Null, Value::from("true")] {
                for c in [cfg(name, off.clone(), t.clone()), cfg(name, t.clone(), off.clone())] {
                    let l = resolve_battery_lever(Some(&c));
                    assert!(!l.setpoint && l.kind == LeverKind::None, "{c}");
                }
            }
        }
    }

    /// SMA Speedwire: wie beim LG kein Hebel, solange der Betreiber nicht beide Schalter gesetzt hat.
    #[test]
    fn sma_hebel_nur_mit_beiden_schaltern() {
        let cfg = |name: &str, on: Value, allein: Value| {
            serde_json::json!({"manufacturer": name, "sma": {"controlEnabled": on, "alleinigerSteuerer": allein},
                "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": "sma-speedwire"}}})
        };
        let t = Value::Bool(true);
        for name in ["sma-speedwire-steuerung", "mein-sma"] {
            assert!(resolve_battery_lever(Some(&cfg(name, t.clone(), t.clone()))).setpoint, "{name}");
            for off in [Value::Bool(false), Value::Null, Value::from("true"), Value::from(1)] {
                for c in [cfg(name, off.clone(), t.clone()), cfg(name, t.clone(), off.clone())] {
                    let l = resolve_battery_lever(Some(&c));
                    assert!(!l.setpoint && l.kind == LeverKind::None, "{c}");
                }
            }
            // Die Schalter des LG zählen hier nicht.
            let mut c = cfg(name, Value::Null, Value::Null);
            c["lgEss"] = serde_json::json!({"controlEnabled": true, "alleinigerSteuerer": true});
            assert!(!resolve_battery_lever(Some(&c)).setpoint);
        }
    }

    // Werte aus Node 22 (ICU 78.3): `(w / 1000).toLocaleString('de-DE', { minimumFractionDigits: 1, maximumFractionDigits: 1 })`.
    #[test]
    fn kw_wie_icu() {
        for (w, s) in [
            (29150.0, "29,2"),
            (1150.0, "1,2"),
            (28250.0, "28,3"),
            (1005.0, "1,0"),
            (2_000_000.0, "2.000,0"),
            (1_234_567.0, "1.234,6"),
            (999_950.0, "1.000,0"),
            (27600.0, "27,6"),
            (29149.999, "29,1"),
            (2.5, "0,0"),
            (-0.0, "-0,0"),
            (12_345_678_901.0, "12.345.678,9"),
        ] {
            assert_eq!(kw(w), s, "{w}");
        }
    }

    #[test]
    fn hebel_nach_schreibbarkeit_nicht_nach_name() {
        let lever = |cfg: serde_json::Value| resolve_battery_lever(Some(&cfg));
        assert_eq!(lever(serde_json::json!({})).kind, LeverKind::Victron);
        assert_eq!(lever(serde_json::json!({"manufacturer": "fronius"})).kind, LeverKind::None);
        let sp = lever(serde_json::json!({"manufacturer": "x", "controlWrite": {"gridSetpointW": {"enabled": true, "emulate": {}}}}));
        assert_eq!(
            (sp.kind, sp.setpoint, sp.discharge, sp.text.as_str()),
            (LeverKind::Native, true, false, "Akku zuerst über Netz-Sollwert")
        );
        let off = lever(serde_json::json!({"manufacturer": "x", "controlWrite": {"maxDischargeW": {"enabled": true, "address": null}}}));
        assert_eq!(off.kind, LeverKind::None, "ohne Register nicht schreibbar");
    }
}
