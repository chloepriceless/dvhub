//! Herstellerprofile (`hersteller/*.json`), Schema laut STEUERLOGIK-INVENTAR.md §5.2.
//!
//! Die Typen sind bewusst nachsichtig (fast alles `Option`), weil Node die Profile ohne Schema liest und
//! dieselben Typen auch die **wirksame** Config lesen (dort stehen Betreiber- und Verbindungsfelder).
//! Die Schlüsselmenge eines Profils ist dagegen geschlossen: [`crate::profile_keys`] prüft jede Profildatei
//! gegen eine Positivliste (unbekannter Schlüssel mit Bedeutung → ungültig, VCL v6 §0.4). Was die Liste
//! kennt, aber Rust noch nicht umsetzt (`notAvailableRaw`, `combine`, `layout: point` …), liegt hier in
//! `extra` und ist über [`crate::profile_keys::ProfileReport`] gesperrt – nie still übergangen.
//! Geprüft wird außerdem, was für sicheres Lesen und Schreiben zwingend ist ([`ManufacturerProfile::validate`]).

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("Profil {path}: nicht lesbar: {source}")]
    Io { path: String, source: std::io::Error },
    #[error("Profil {path}: kein gültiges JSON/Schema: {source}")]
    Parse { path: String, source: serde_json::Error },
    #[error("Profil {path}: {msg}")]
    Invalid { path: String, msg: String },
}

/// Serde-Helfer mit JS-Semantik: Node liest Profil- und Config-Werte über `Number(...)` bzw.
/// Wahrheitswert (`if (conf.enabled)`). Zahlen als Text („30000“) und `null` müssen deshalb genauso
/// verstanden werden, sonst verwirft Rust eine Config, die Node ohne Weiteres benutzt.
pub mod jsde {
    use serde::{Deserialize, Deserializer};
    use serde_json::Value;

    fn number(v: &Value) -> Option<f64> {
        crate::effective::js_number_strict(v)
    }

    /// `Option<Zahl>`: Zahl oder Zahlentext; `null`/fehlend/leer → `None`; Unsinn → Fehler.
    pub fn opt_f64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        let v = Option::<Value>::deserialize(d)?;
        match v {
            // `conf.x ?? vorgabe` in Node: nur null/fehlend ist „nicht gesetzt“; "" ist Number("") = 0.
            None | Some(Value::Null) => Ok(None),
            Some(v) => number(&v).map(Some).ok_or_else(|| serde::de::Error::custom(format!("keine Zahl: {v}"))),
        }
    }

    macro_rules! opt_int {
        ($name:ident, $t:ty) => {
            pub fn $name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<$t>, D::Error> {
                match opt_f64(d)? {
                    None => Ok(None),
                    Some(x) if x.fract() == 0.0 && x >= <$t>::MIN as f64 && x <= <$t>::MAX as f64 => Ok(Some(x as $t)),
                    Some(x) => Err(serde::de::Error::custom(format!("{x} passt nicht in {}", stringify!($t)))),
                }
            }
        };
    }
    opt_int!(opt_u8, u8);
    opt_int!(opt_u16, u16);
    opt_int!(opt_u32, u32);
    opt_int!(opt_u64, u64);

    /// Nur ein echtes `true` gilt (Sicherheits-Schalter wie `allowAddressZero === true` in Node).
    pub fn strict_true<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        Ok(matches!(Option::<Value>::deserialize(d)?, Some(Value::Bool(true))))
    }

    /// JS-Wahrheitswert (`!!v`): `false`, `0`, `""`, `null`, fehlend → false; sonst true.
    pub fn truthy<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        let v = Option::<Value>::deserialize(d)?;
        Ok(match v {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => b,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
            Some(Value::String(s)) => !s.is_empty(),
            Some(_) => true,
        })
    }
}

/// SunSpec-Verweis (Adresse wird erst nach dem Geräte-Scan aufgelöst).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SunspecRef {
    pub model: u16,
    #[serde(default)]
    pub offset: u16,
}

/// Verbindungsfelder, die `applyVictronDefaults` in jeden Punkt einträgt.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Conn {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub unit_id: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u64")]
    pub timeout_ms: Option<u64>,
}

/// Lesepunkt (`points.<name>`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PointConf {
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub fc: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub address: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub quantity: Option<u16>,
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub signed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub offset: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_order: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_type: Option<String>,
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub sum_registers: bool,
    /// Nur so oft lesen (z. B. Netzanschluss-Grenze 2714 alle 60 s).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub poll_every_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sunspec: Option<SunspecRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derive: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u32")]
    pub charge_module: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u32")]
    pub discharge_module: Option<u32>,
    /// Rohwerte, die Modi sind und unskaliert durchgehen (2704: −1 unbegrenzt, 0 gesperrt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sentinels: Option<Vec<f64>>,
    /// Modus-Wert → Rohwert (2704: `{"-1": 32767}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sentinel_map: Option<BTreeMap<String, f64>>,
    #[serde(flatten)]
    pub conn: Conn,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Netzzähler (`meter`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MeterConf {
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub fc: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub address: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub quantity: Option<u16>,
    /// `float32` (SunSpec-Zähler) oder `spine-http`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_order: Option<String>,
    #[serde(flatten)]
    pub conn: Conn,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Schreibpunkt (`controlWrite.<name>` bzw. `dvControl.feedExcessDcPv` …).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WriteConf {
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub fc: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub address: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sunspec: Option<SunspecRef>,
    /// `int16` | `uint16` | `int32`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_type: Option<String>,
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub signed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub scale: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub offset: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_order: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_f64")]
    pub keepalive_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sentinels: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_sentinel_map: Option<BTreeMap<String, f64>>,
    #[serde(default, deserialize_with = "jsde::strict_true")]
    pub allow_address_zero: bool,
    /// Hersteller-Sequenz (`{"0": [step], "1": [step]}`) statt eines Registers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<BTreeMap<String, Vec<Value>>>,
    #[serde(flatten)]
    pub conn: Conn,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MqttConf {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub portal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u64")]
    pub keepalive_interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub qos: Option<u8>,
    /// `dvhub` = DVhub-Schema (HA/Loxone), sonst Venus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u64")]
    pub stale_max_age_ms: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `victron`-Block: historisch benannt, ist der **allgemeine WR-Transport** (auch Fronius/Deye).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TransportConf {
    /// `modbus` | `mqtt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u16")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u8")]
    pub unit_id: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "jsde::opt_u64")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mqtt: Option<MqttConf>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Ganzes Profil.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ManufacturerProfile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "jsde::truthy")]
    pub beta: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victron: Option<TransportConf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<MeterConf>,
    #[serde(default)]
    pub points: BTreeMap<String, PointConf>,
    #[serde(default)]
    pub control_write: BTreeMap<String, WriteConf>,
    /// Gemischt: `enabled`, `negativePriceProtection` gehören dem Betreiber, der Rest dem Profil.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dv_control: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ProfileError {
    /// Meldung ohne Pfad (für `manufacturerProfileError`, wo der Pfad schon daneben steht).
    pub fn detail(&self) -> String {
        match self {
            Self::Io { source, .. } => source.to_string(),
            Self::Parse { source, .. } => source.to_string(),
            Self::Invalid { msg, .. } => msg.clone(),
        }
    }
}

impl ManufacturerProfile {
    pub fn from_json_str(path: &str, text: &str) -> Result<Self, ProfileError> {
        // Leere Datei = kein Profil (C12, Node 8c0f34ea: `manufacturer profile is empty`).
        if text.trim().is_empty() {
            return Err(ProfileError::Invalid { path: path.into(), msg: "manufacturer profile is empty".into() });
        }
        let v: Value = serde_json::from_str(text).map_err(|source| ProfileError::Parse { path: path.into(), source })?;
        if !v.is_object() {
            return Err(ProfileError::Invalid { path: path.into(), msg: "Wurzel muss ein Objekt sein".into() });
        }
        Self::parse_checked(path, &v).map(|(p, _)| p)
    }

    /// Profil als JSON-Wert prüfen: Positivliste ([`crate::profile_keys::check_profile`]), Typen, [`Self::validate`].
    /// Liefert das typisierte Profil und den Bericht (Kommentar-Schlüssel, gesperrte Merkmale).
    pub fn parse_checked(path: &str, v: &Value) -> Result<(Self, crate::profile_keys::ProfileReport), ProfileError> {
        let report = crate::profile_keys::check_profile(v).map_err(|msg| ProfileError::Invalid { path: path.into(), msg })?;
        // Kommentar-Einträge in den Namens-Blöcken (`points._comment`) sind keine Punkte; die Typen kennen sie nicht.
        let mut v = v.clone();
        for block in ["points", "controlWrite"] {
            if let Some(Value::Object(m)) = v.get_mut(block) {
                m.retain(|k, _| !crate::profile_keys::is_comment(k));
            }
        }
        let p: Self = serde_json::from_value(v).map_err(|source| ProfileError::Parse { path: path.into(), source })?;
        p.validate(path)?;
        Ok((p, report))
    }

    pub fn load(path: &Path) -> Result<Self, ProfileError> {
        let p = path.display().to_string();
        let text = std::fs::read_to_string(path).map_err(|source| ProfileError::Io { path: p.clone(), source })?;
        Self::from_json_str(&p, &text)
    }

    /// Prüfungen, die Node nicht macht, die aber für sicheres Lesen/Schreiben zwingend sind.
    pub fn validate(&self, path: &str) -> Result<(), ProfileError> {
        let bad = |msg: String| Err(ProfileError::Invalid { path: path.into(), msg });
        if let Some(t) = self.victron.as_ref().and_then(|v| v.transport.as_deref())
            && t != "modbus"
            && t != "mqtt"
        {
            return bad(format!("victron.transport `{t}` unbekannt (modbus|mqtt)"));
        }
        let modbus = self.victron.as_ref().and_then(|v| v.transport.as_deref()) != Some("mqtt");
        for (name, p) in &self.points {
            if !p.enabled || !modbus {
                continue;
            }
            match p.fc {
                Some(3) | Some(4) => {}
                Some(fc) => return bad(format!("points.{name}: Lese-FC {fc} unzulässig (3|4)")),
                None if p.derive.is_some() => continue,
                None => return bad(format!("points.{name}: fc fehlt")),
            }
            // Lesbar über eine Adresse, SunSpec oder (8c0f34ea) combine/split – deren Einträge prüft die Positivliste.
            let composite = ["combine", "split"].iter().any(|k| p.extra.get(*k).is_some_and(|v| !v.is_null()));
            if p.address.is_none() && p.sunspec.is_none() && !composite {
                return bad(format!("points.{name}: weder address noch sunspec, combine oder split"));
            }
            if let Some(q) = p.quantity
                && (q == 0 || q > 125)
            {
                return bad(format!("points.{name}: quantity {q} außerhalb 1..125"));
            }
        }
        if modbus && let Some(m) = &self.meter {
            let rt = m.read_type.as_deref().unwrap_or("").to_ascii_lowercase();
            // `absent: true` (Rust-eigen): Profil ohne Netzzähler, nichts zu prüfen.
            let absent = m.extra.get("absent") == Some(&Value::Bool(true));
            if rt != "spine-http" && !absent {
                match m.fc {
                    Some(3) | Some(4) => {}
                    Some(fc) => return bad(format!("meter: Lese-FC {fc} unzulässig (3|4)")),
                    None => return bad("meter: fc fehlt".into()),
                }
                let composite = ["combine", "split", "sunspec"].iter().any(|k| m.extra.get(*k).is_some_and(|v| !v.is_null()));
                if m.address.is_none() && !composite {
                    return bad("meter: address fehlt (oder combine/split/sunspec)".into());
                }
                if let Some(q) = m.quantity
                    && (q == 0 || q > 125)
                {
                    return bad(format!("meter: quantity {q} außerhalb 1..125"));
                }
            }
        }
        let mut writes: Vec<(String, WriteConf)> =
            self.control_write.iter().map(|(k, v)| (format!("controlWrite.{k}"), v.clone())).collect();
        for key in ["feedExcessDcPv", "dontFeedExcessAcPv"] {
            if let Some(v) = self.dv_control.as_ref().and_then(|d| d.get(key)).filter(|v| !v.is_null()) {
                let w: WriteConf = serde_json::from_value(v.clone())
                    .map_err(|e| ProfileError::Invalid { path: path.into(), msg: format!("dvControl.{key}: {e}") })?;
                writes.push((format!("dvControl.{key}"), w));
            }
        }
        for (name, w) in &writes {
            if !w.enabled || !modbus {
                continue;
            }
            // Sequenzen und Sungrow-EMS-Nachbildung (`emulate`) haben kein eigenes Register; beide sind über die
            // Positivliste schreibgesperrt (M3).
            if w.sequence.is_some() || w.extra.get("emulate").is_some_and(|v| !v.is_null()) {
                continue;
            }
            match w.fc {
                Some(6) | Some(16) => {}
                Some(fc) => return bad(format!("{name}: Schreib-FC {fc} unzulässig (6|16)")),
                None => return bad(format!("{name}: fc fehlt")),
            }
            // Adresse 0 nur bei Zielen, die Rust heute schreibt (Positivliste `WRITE_NAMES`). Hersteller-Ziele sind
            // schreibgesperrt; Node lädt sie und blockt Adresse 0 erst beim Schreiben (schedule-eval.js:1920, im
            // Rust-Tor `dvhub-gate` policy.rs) – so bleibt z. B. SolaX `modbusUnlock` (0x00, 84694cce) ladbar.
            let known_target =
                name.strip_prefix("controlWrite.").is_none_or(|n| crate::profile_keys::WRITE_NAMES.iter().any(|(k, _)| *k == n));
            if w.address == Some(0) && !w.allow_address_zero && known_target {
                return bad(format!("{name}: Adresse 0 ohne allowAddressZero"));
            }
            if w.address.is_none() && w.sunspec.is_none() {
                return bad(format!("{name}: weder address noch sunspec"));
            }
            if let Some(t) = w.write_type.as_deref()
                && !crate::profile_keys::WRITE_TYPES.iter().any(|(k, _)| *k == t.to_lowercase())
            {
                return bad(format!("{name}: writeType `{t}` unbekannt"));
            }
        }
        Ok(())
    }
}

/// JSON-Schema der Profile (aus den Typen erzeugt).
pub fn json_schema() -> String {
    let s = schemars::schema_for!(ManufacturerProfile);
    serde_json::to_string_pretty(&s).unwrap_or_default() + "\n"
}
