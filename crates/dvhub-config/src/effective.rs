//! Typisierte Sicht auf die effektive Config.
//!
//! Die effektive Config entsteht wie in Node (`loadConfigFile` → `normalizeConfigInput` →
//! `applyManufacturerProfile` → `applyVictronDefaults`). Diese Sicht liest daraus nur, was
//! Treiber und Schreibtor brauchen; alles andere bleibt als JSON zugänglich.

use crate::profile::{MeterConf, PointConf, TransportConf, WriteConf};
use crate::profile_keys::{ProfileReport, Unsupported};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveConfig {
    pub value: Value,
}

/// Schreibsperre der wirksamen Config (C2, Node `effectiveConfig.writeSafety`, config-model.js:7280
/// @ 8c0f34ea). Eingabe für den Freigabezustand je Gerät im Tor (VCL v6 D.1).
///
/// Node bildet daraus (`services/gate/legacy.js` `inverterReleaseState`): `Open` → `open`;
/// `ManufacturerProfileError` → `profileInvalid` (nur Not-Halt-Rücknahme und Zwangsfreigabe als festes
/// Literal); jeder andere Grund → `setupIncomplete` (gar kein Write).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteSafety {
    /// Kein `writeSafety` (gültige Config) oder ausdrücklich `{ok: true}`.
    Open,
    /// `{ok: false, reason, manufacturer}` – oder ein Wert, den Rust nicht lesen kann (dann `Unrecognized`).
    Blocked { reason: WriteBlockReason, manufacturer: Option<String> },
}

/// Grund einer Schreibsperre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteBlockReason {
    /// config.json kaputt (nicht lesbar, kein JSON, kein Objekt): es gelten Vorgaben mit leerem Host.
    ConfigBroken,
    /// Herstellerprofil fehlt, ist kaputt oder leer, ID ungültig – oder (nur Rust) das Profil verletzt
    /// die Positivliste.
    ManufacturerProfileError,
    /// Sonstige ungültige Config (Node: derzeit nicht erreichbar).
    ConfigInvalid,
    /// `writeSafety` steht da, ist aber nicht lesbar oder nennt einen unbekannten Grund. Node hielte
    /// manches davon für offen (`ok !== false`); Rust sperrt im Zweifel.
    Unrecognized,
}

impl WriteBlockReason {
    /// Node-Name des Grunds (`config_broken` …); `None` für [`WriteBlockReason::Unrecognized`].
    pub fn node_name(self) -> Option<&'static str> {
        match self {
            Self::ConfigBroken => Some("config_broken"),
            Self::ManufacturerProfileError => Some("manufacturer_profile_error"),
            Self::ConfigInvalid => Some("config_invalid"),
            Self::Unrecognized => None,
        }
    }
}

impl WriteSafety {
    pub fn is_open(&self) -> bool {
        matches!(self, Self::Open)
    }

    /// Aus dem JSON-Wert unter `writeSafety` (`None` = Schlüssel fehlt).
    pub fn from_value(v: Option<&Value>) -> Self {
        let Some(v) = v else { return Self::Open };
        let blocked = |reason| Self::Blocked { reason, manufacturer: v.get("manufacturer").and_then(Value::as_str).map(str::to_string) };
        match v.get("ok") {
            Some(Value::Bool(true)) => Self::Open,
            Some(Value::Bool(false)) => blocked(match v.get("reason").and_then(Value::as_str) {
                Some("config_broken") => WriteBlockReason::ConfigBroken,
                Some("manufacturer_profile_error") => WriteBlockReason::ManufacturerProfileError,
                Some("config_invalid") => WriteBlockReason::ConfigInvalid,
                _ => WriteBlockReason::Unrecognized,
            }),
            _ => blocked(WriteBlockReason::Unrecognized),
        }
    }
}

/// Ein Block der effektiven Config ließ sich nicht typisiert lesen. Kein stiller Rückfall auf
/// Vorgaben: der Treiber startet dann nicht (ARCHITEKTUR.md §5), statt mit halber Config zu laufen.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("Config `{path}` nicht lesbar: {msg}")]
pub struct ViewError {
    pub path: String,
    pub msg: String,
}

fn first_unsupported(list: &[Unsupported], what: &str) -> Result<(), ViewError> {
    match list.first() {
        None => Ok(()),
        Some(u) => {
            let more = if list.len() > 1 { format!(" (+{} weitere Merkmale)", list.len() - 1) } else { String::new() };
            Err(ViewError { path: u.path.clone(), msg: format!("{what}: {}{more}", u.why) })
        }
    }
}

fn typed<T: serde::de::DeserializeOwned + Default>(path: &str, v: Option<&Value>) -> Result<T, ViewError> {
    match v {
        None | Some(Value::Null) => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone()).map_err(|e| ViewError { path: path.into(), msg: e.to_string() }),
    }
}

fn typed_map<T: serde::de::DeserializeOwned>(path: &str, v: Option<&Value>) -> Result<BTreeMap<String, T>, ViewError> {
    let mut out = BTreeMap::new();
    let Some(v) = v else { return Ok(out) };
    let Some(o) = v.as_object() else {
        return if v.is_null() { Ok(out) } else { Err(ViewError { path: path.into(), msg: "kein Objekt".into() }) };
    };
    // Kommentar-Einträge (`_…`, `x-…`) sind keine Punkte (Positivliste; Node überspringt Nicht-Objekte).
    for (k, item) in o.iter().filter(|(k, _)| !crate::profile_keys::is_comment(k)) {
        let t = serde_json::from_value(item.clone()).map_err(|e| ViewError { path: format!("{path}.{k}"), msg: e.to_string() })?;
        out.insert(k.clone(), t);
    }
    Ok(out)
}

impl EffectiveConfig {
    pub fn new(value: Value) -> Self {
        Self { value }
    }

    pub fn get(&self, path: &str) -> Option<&Value> {
        let mut cur = &self.value;
        for part in path.split('.').filter(|p| !p.is_empty()) {
            cur = cur.as_object()?.get(part)?;
        }
        Some(cur)
    }

    pub fn transport(&self) -> Result<TransportConf, ViewError> {
        typed("victron", self.get("victron"))
    }

    /// Gesperrte Merkmale der wirksamen Config (Positivliste, [`crate::profile_keys::scan_effective`]).
    pub fn support(&self) -> ProfileReport {
        crate::profile_keys::scan_effective(&self.value)
    }

    /// Lesesperre: `Err`, wenn die Config ein Merkmal trägt, dessen Lese-Semantik Rust noch fehlt (Stand P3d:
    /// SunSpec-Scan, M160, Energiebilanz im MQTT-Zweig). Dann liefern [`Self::points`]
    /// und [`Self::meter`] keinen Plan – der Treiber startet nicht, statt still falsch zu lesen.
    pub fn read_support(&self) -> Result<(), ViewError> {
        first_unsupported(&self.support().read_unsupported, "lesen nicht unterstützt")
    }

    /// Schreibsperre für Merkmale, deren Schreib-Semantik Rust noch fehlt (Hersteller-Schreibziele, Sequenzen,
    /// Sungrow-EMS). Dann liefert [`Self::control_write`] keine Ziele. Unabhängig davon gilt
    /// [`Self::write_safety`] (C2) – das wertet das Tor aus.
    pub fn write_support(&self) -> Result<(), ViewError> {
        first_unsupported(&self.support().write_unsupported, "schreiben nicht unterstützt")
    }

    pub fn meter(&self) -> Result<Option<MeterConf>, ViewError> {
        self.read_support()?;
        match self.get("meter") {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value(v.clone()).map(Some).map_err(|e| ViewError { path: "meter".into(), msg: e.to_string() }),
        }
    }

    pub fn points(&self) -> Result<BTreeMap<String, PointConf>, ViewError> {
        self.read_support()?;
        typed_map("points", self.get("points"))
    }

    pub fn control_write(&self) -> Result<BTreeMap<String, WriteConf>, ViewError> {
        self.write_support()?;
        typed_map("controlWrite", self.get("controlWrite"))
    }

    /// `dvControl.feedExcessDcPv` / `dontFeedExcessAcPv` als Schreibpunkte (`Ok(None)` = nicht da).
    pub fn dv_control_point(&self, name: &str) -> Result<Option<WriteConf>, ViewError> {
        let path = format!("dvControl.{name}");
        match self.get(&path) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => serde_json::from_value(v.clone()).map(Some).map_err(|e| ViewError { path, msg: e.to_string() }),
        }
    }

    pub fn dv_control_enabled(&self) -> bool {
        self.get("dvControl.enabled").and_then(Value::as_bool).unwrap_or(false)
    }

    /// `meterPollMs` wie `normalizePollIntervalMs(cfg.meterPollMs, 1000)` in `polling.js`.
    /// Die Vorgabe 2000 kommt aus den Config-Vorgaben, nicht von hier.
    pub fn meter_poll_ms(&self) -> u64 {
        normalize_poll_interval_ms(self.get("meterPollMs"), 1000)
    }

    /// `true`, wenn positive Netzleistung Bezug bedeutet (`gridPositiveMeans === 'grid_import'`).
    pub fn grid_positive_is_import(&self) -> bool {
        self.get("gridPositiveMeans").and_then(Value::as_str) == Some("grid_import")
    }

    /// `manufacturer` (Vorgabe `victron`).
    pub fn manufacturer(&self) -> String {
        self.get("manufacturer").and_then(Value::as_str).unwrap_or("victron").to_string()
    }

    /// Schreibsperre (C2) aus `writeSafety`; siehe [`WriteSafety`].
    pub fn write_safety(&self) -> WriteSafety {
        WriteSafety::from_value(self.value.get("writeSafety"))
    }

    pub fn victron_unit_id(&self) -> Result<u8, ViewError> {
        Ok(self.transport()?.unit_id.unwrap_or(100))
    }
}

/// JS `Number(v)` für JSON-Werte (`undefined` = `None` → NaN).
pub fn js_number(v: Option<&Value>) -> f64 {
    match v {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                u64::from_str_radix(h, 16).map(|n| n as f64).unwrap_or(f64::NAN)
            } else if t == "Infinity" || t == "+Infinity" {
                f64::INFINITY
            } else if t == "-Infinity" {
                f64::NEG_INFINITY
            } else if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
                t.parse::<f64>().unwrap_or(f64::NAN)
            } else {
                f64::NAN
            }
        }
        // Arrays/Objekte: Node wandelt über toString – für Takt-Werte bedeutungslos.
        Some(_) => f64::NAN,
    }
}

/// Wie [`js_number`], aber nur für Werte, die Node sinnvoll als Zahl liest (Zahl, Zahlentext,
/// Wahrheitswert); `None` bei Unsinn (NaN). Für die toleranten Profil-Leser.
pub fn js_number_strict(v: &Value) -> Option<f64> {
    let n = js_number(Some(v));
    n.is_finite().then_some(n)
}

/// Nachbau von `normalizePollIntervalMs` (runtime-performance.js:5-9):
/// `!isFinite(Number(v)) || Number(v) <= 0` → Minimum, sonst `max(min, Math.round(v))`.
pub fn normalize_poll_interval_ms(v: Option<&Value>, min: u64) -> u64 {
    let n = js_number(v);
    if !n.is_finite() || n <= 0.0 {
        return min;
    }
    let r = dvhub_types::js::math_round(n);
    (r as u64).max(min)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn poll_intervall_wie_node() {
        // node -e 'import("./runtime-performance.js").then(m=>console.log(...))' (Werte von Hand übertragen)
        assert_eq!(normalize_poll_interval_ms(Some(&json!(2000)), 1000), 2000);
        assert_eq!(normalize_poll_interval_ms(Some(&json!(500)), 1000), 1000);
        assert_eq!(normalize_poll_interval_ms(Some(&json!("2500")), 1000), 2500);
        assert_eq!(normalize_poll_interval_ms(Some(&json!(1500.5)), 1000), 1501);
        assert_eq!(normalize_poll_interval_ms(None, 1000), 1000);
        assert_eq!(normalize_poll_interval_ms(Some(&json!(null)), 1000), 1000);
        assert_eq!(normalize_poll_interval_ms(Some(&json!("abc")), 1000), 1000);
        assert_eq!(normalize_poll_interval_ms(Some(&json!(-5)), 1000), 1000);
    }
}
