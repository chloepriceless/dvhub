//! Richtlinie je Ziel: Zielklasse (Freigabestufe), Ressource und Reihenfolge, Neutralwert für den
//! Not-Halt, Toleranz für die Besitzprüfung und – bei Modbus – die Draht-Kodierung aus dem
//! Herstellerprofil.
//!
//! **Neutralwerte nach VCL-Vertrag v6 A.6** (entschieden: E14a 10.11., H-3, H-8 17.11.2026), deckungsgleich
//! mit Node `services/gate/legacy.js@8c0f34ea` (Golden `testdata/gate/legacy-policies.json`):
//! * Netz-Sollwert (jedes Profil, auch die zweite GX), Min-SoC 2901, Ladestrom 2705 → **nie**.
//! * PV-Sperre (2707 = 1, 2708 = 0, `WMaxLim_Ena` = 0) und Sungrow-Befehl/Modus (13051 = 0xCC,
//!   13050 = 0) → geordnete Rücknahme mit **festem Freigabe-Literal**.
//! * Entladegrenze 2704, Einspeisegrenze 2706, Sequenz-Schritte → Wert vor DVhubs erstem Befehl,
//!   **ohne** Ersatzwert; ist er unbekannt, wird nicht gesendet (Node: „nie auf unbegrenzt“).

use crate::WireOp;
use crate::wire::{UPPER_LIMIT_POINTS, to_raw_for_write};
use dvhub_config::EffectiveConfig;
use dvhub_config::profile::WriteConf;
use dvhub_record::write::{EngValue, Target, TargetKind, Wire};
use std::collections::BTreeMap;

/// Zielklassen in der Reihenfolge der Freigabe (PLAN §2.5, Stufe S4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TargetClass {
    Display,
    Heater,
    Devices,
    Wallbox,
    BatteryGrid,
    DvCurtail,
    P14a,
}

impl TargetClass {
    /// Name wie im Node-Tor (`battery_grid`, `dv_curtail`, …).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Heater => "heater",
            Self::Devices => "devices",
            Self::Wallbox => "wallbox",
            Self::BatteryGrid => "battery_grid",
            Self::DvCurtail => "dv_curtail",
            Self::P14a => "p14a",
        }
    }
}

/// Ressource (A.2, D.1 R-T4): Akku-Steuerung.
pub const RES_BATTERY: &str = "batteryControl";
/// Ressource (A.2, D.1 R-T4): Einspeisung/PV-Abregelung.
pub const RES_PV: &str = "pvExport";
/// Reihenfolge im Not-Halt-Durchgang, wenn eine Richtlinie keine eigene nennt.
pub const DEFAULT_ORDER: u32 = 100;

#[derive(Debug, Clone, PartialEq)]
pub enum NeutralPolicy {
    /// Fester Neutralwert (z. B. Wallbox 0 A/„aus“, Heizstab 0 W).
    Fixed(EngValue),
    /// Wert vor DVhubs erstem Befehl; sonst `fallback`; sonst nicht senden.
    RestoreBefore { fallback: Option<EngValue> },
    /// Geordnete Rücknahme der Ressource (Node `sequence: release`). Der Durchgang schreibt je Punkt das
    /// erste Freigabe-Literal; ohne Literal wird der Punkt nicht geschrieben (Sungrow-Leistung 13052).
    Sequence { literals: Vec<EngValue> },
    /// Nie neutralisieren (H-8: was DVhub nie zurücksetzen darf; E14a: Netz-Sollwert).
    Never,
}

impl NeutralPolicy {
    /// Feste Literale Richtung Grundzustand (Node `isNeutralLiteral`): Sequenz-Literale, der feste Wert,
    /// der Ersatzwert. Nur diese darf die manuelle Zwangsfreigabe (H-7) schreiben.
    pub fn literals(&self) -> Vec<EngValue> {
        match self {
            Self::Fixed(v) => vec![v.clone()],
            Self::RestoreBefore { fallback } => fallback.iter().cloned().collect(),
            Self::Sequence { literals } => literals.clone(),
            Self::Never => Vec::new(),
        }
    }

    /// Ist `v` ein festes Literal Richtung Grundzustand? Bei `Never` nie.
    pub fn is_literal(&self, v: &EngValue) -> bool {
        self.literals().iter().any(|l| l == v)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointPolicy {
    pub class: TargetClass,
    /// Ressource (A.2): gruppiert Punkte, Lease-Epoche je (Gerät, Ressource).
    pub resource: String,
    /// Reihenfolge im Not-Halt-Durchgang (H-2): kleiner zuerst, bei Gleichstand Gerät, Punkt.
    pub order: u32,
    pub neutral: NeutralPolicy,
    /// Gleichheit für Besitzprüfung (z. B. 2704: 10 W, 2901: 0,1 %).
    pub tolerance: f64,
    pub unit: Option<String>,
    pub target_kind: TargetKind,
    /// Modbus-Kodierung (None = Nicht-Modbus-Ziel, Senke kodiert selbst).
    pub write: Option<WriteConf>,
    pub floor: bool,
}

/// Der vom Hersteller unabhängige Teil einer Richtlinie (Node `legacy.js` liefert genau diesen).
#[derive(Debug, Clone, PartialEq)]
pub struct PolicyCore {
    pub class: TargetClass,
    pub resource: &'static str,
    pub unit: Option<&'static str>,
    pub neutral: NeutralPolicy,
}

const BATTERY_POINTS: [(&str, &str); 4] = [("gridSetpointW", "W"), ("maxDischargeW", "W"), ("chargeCurrentA", "A"), ("minSocPct", "%")];
const PV_RELEASE_LITERALS: [(&str, f64); 3] = [("feedExcessDcPv", 1.0), ("dontFeedExcessAcPv", 0.0), ("wMaxLimEna", 0.0)];
const PV_UNITS: [(&str, &str); 4] = [("dvFeedInLimitW", "W"), ("wMaxLimPct", "%"), ("wMaxLimPctRvrtTms", "s"), ("inOutWRteRvrtTms", "s")];

/// Richtlinie eines Punkts am Gerät `inverter` (allgemeiner WR-Transport), wie Node
/// `inverterLegacyPolicy` (`services/gate/legacy.js@8c0f34ea`):
/// * Akku-Punkte → `battery_grid`, Ressource `batteryControl`; Netz-Sollwert, Ladestrom, Min-SoC nie
///   (E14a, H-8), Entladegrenze 2704 Wert davor ohne Ersatz;
/// * alle übrigen → `dv_curtail`, Ressource `pvExport`; Einzelflaggen mit Freigabe-Literal
///   (2707 = 1, 2708 = 0, `WMaxLim_Ena` = 0), sonst Wert davor (Einspeisegrenze, Sequenz-Schritte).
pub fn inverter_point(point: &str) -> PolicyCore {
    if let Some((_, unit)) = BATTERY_POINTS.iter().find(|(p, _)| *p == point) {
        let neutral = if point == "maxDischargeW" { NeutralPolicy::RestoreBefore { fallback: None } } else { NeutralPolicy::Never };
        return PolicyCore { class: TargetClass::BatteryGrid, resource: RES_BATTERY, unit: Some(unit), neutral };
    }
    let unit = PV_UNITS.iter().find(|(p, _)| *p == point).map(|(_, u)| *u);
    let neutral = match PV_RELEASE_LITERALS.iter().find(|(p, _)| *p == point) {
        Some((_, lit)) => NeutralPolicy::Sequence { literals: vec![EngValue::Number(*lit)] },
        None => NeutralPolicy::RestoreBefore { fallback: None },
    };
    PolicyCore { class: TargetClass::DvCurtail, resource: RES_PV, unit, neutral }
}

/// Gerätenamen der Sungrow-Wechselrichter im Tor (Node `SUNGROW_GATE_DEVICES`).
pub const SUNGROW_MASTER: &str = "sungrow-master";
pub const SUNGROW_SLAVE: &str = "sungrow-slave";
/// Gerätename der zweiten Victron-GX (Node `MULTI_GX_GATE_DEVICE`).
pub const MULTI_GX_DEVICE: &str = "gx2";

/// Die vier Sungrow-Punkte (VCL C.2 `writes`) in der Reihenfolge des Not-Halt-Durchgangs: erst den
/// Befehl Stopp (0xCC) auf allen Geräten, dann den Modus (Self-consumption 0) – Folgegerät vor
/// Führungsgerät (S-42, Anhang I.2 c). Leistung 13052 und Herzschlag 13080 haben kein Literal.
const SUNGROW_POINTS: [&str; 4] = ["emsCmd", "emsPower", "emsMode", "heartbeat"];

/// Richtlinie eines Sungrow-Punkts wie Node `sungrowLegacyPolicies` (Ressource `batteryControl`,
/// Rücknahme `sequence: release`). Min-/Max-SoC 13058/13059 und Ladestrom haben **keinen** Punkt (H-8).
pub fn sungrow_point(point: &str) -> Option<PolicyCore> {
    let (unit, neutral) = match point {
        "emsMode" => (None, NeutralPolicy::Sequence { literals: vec![EngValue::Number(0.0)] }),
        "emsCmd" => (None, NeutralPolicy::Sequence { literals: vec![EngValue::Number(204.0)] }),
        "emsPower" => (Some("W"), NeutralPolicy::Sequence { literals: vec![] }),
        "heartbeat" => (Some("s"), NeutralPolicy::Never),
        _ => return None,
    };
    Some(PolicyCore { class: TargetClass::BatteryGrid, resource: RES_BATTERY, unit, neutral })
}

/// Sungrow-Richtlinien für Führungs- und Folgegerät (ohne Draht-Kodierung: die liefert der
/// Sungrow-Treiber mit M3). Reihenfolge siehe [`SUNGROW_POINTS`].
pub fn sungrow_policies() -> Policies {
    let mut p = Policies::default();
    for (role, device) in [(0u32, SUNGROW_SLAVE), (1, SUNGROW_MASTER)] {
        for (rank, point) in (1u32..).zip(SUNGROW_POINTS) {
            let Some(core) = sungrow_point(point) else { continue };
            // Modus, Befehl und Herzschlag sind Aufzählungswerte: nur exakt gleich (Codex f5ef6ff P1 – mit
            // Toleranz 1 wären External 3 und VPP 4 „gleich“). Leistung: Sungrow rastet auf 10 W
            // (Rücklese-Vergleich mit 10 W Toleranz, `sungrow.js:1147-1160`).
            let tol = if point == "emsPower" { 10.0 } else { 0.0 };
            p.insert(device, point, PointPolicy::from_core(core, TargetKind::Modbus, None, tol, false, rank * 10 + role));
        }
    }
    p
}

/// Netz-Sollwert der zweiten GX (2716/2717) wie Node `multiGxLegacyPolicies`: nie neutralisieren
/// (Christin 10.11.2026, auch an der zweiten GX).
pub fn multi_gx_policy(write: Option<WriteConf>) -> PointPolicy {
    let core = PolicyCore { class: TargetClass::BatteryGrid, resource: RES_BATTERY, unit: Some("W"), neutral: NeutralPolicy::Never };
    PointPolicy::from_core(core, TargetKind::Modbus, write, 1.0, false, DEFAULT_ORDER)
}

/// Ingenieurwert als JSON wie in JavaScript: ganze Zahlen ohne `.0` (`0`, nicht `0.0`).
pub fn js_value(v: &EngValue) -> serde_json::Value {
    match v {
        EngValue::Number(x) if x.fract() == 0.0 && x.abs() < 9_007_199_254_740_992.0 => serde_json::Value::from(*x as i64),
        EngValue::Number(x) => serde_json::Value::from(*x),
        EngValue::Bool(b) => serde_json::Value::Bool(*b),
        EngValue::Text(t) => serde_json::Value::String(t.clone()),
    }
}

impl PointPolicy {
    pub fn from_core(core: PolicyCore, target_kind: TargetKind, write: Option<WriteConf>, tolerance: f64, floor: bool, order: u32) -> Self {
        Self {
            class: core.class,
            resource: core.resource.to_string(),
            order,
            neutral: core.neutral,
            tolerance,
            unit: core.unit.map(str::to_string),
            target_kind,
            write,
            floor,
        }
    }

    /// Form wie eine Node-Richtlinie (`legacy.js`), ohne `sink` – für Golden und Kreuztest.
    pub fn node_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("class".into(), self.class.as_str().into());
        m.insert("resource".into(), self.resource.clone().into());
        m.insert("targetKind".into(), serde_json::to_value(self.target_kind).unwrap_or_default());
        if let Some(u) = &self.unit {
            m.insert("unit".into(), u.clone().into());
        }
        let (neutral, values) = match &self.neutral {
            NeutralPolicy::Never => (serde_json::json!({ "kind": "never" }), None),
            NeutralPolicy::Fixed(v) => (serde_json::json!({ "kind": "fixed", "value": js_value(v) }), None),
            NeutralPolicy::RestoreBefore { fallback: None } => (serde_json::json!({ "kind": "restoreBefore" }), None),
            NeutralPolicy::RestoreBefore { fallback: Some(v) } => {
                (serde_json::json!({ "kind": "restoreBefore", "fallback": js_value(v) }), None)
            }
            NeutralPolicy::Sequence { literals } => (
                serde_json::json!({ "kind": "sequence", "use": "release" }),
                (!literals.is_empty()).then(|| literals.iter().map(js_value).collect()),
            ),
        };
        m.insert("neutral".into(), neutral);
        if let Some(v) = values {
            m.insert("neutralValues".into(), serde_json::Value::Array(v));
        }
        serde_json::Value::Object(m)
    }

    /// Gleich im Sinne der Besitzprüfung. Modus-Werte (Sentinels wie 2704: −1 = unbegrenzt,
    /// 0 = gesperrt) sind nie „ungefähr gleich“ – dort gilt nur exakte Gleichheit.
    pub fn same(&self, a: &EngValue, b: &EngValue) -> bool {
        match (a, b) {
            (EngValue::Number(x), EngValue::Number(y)) => {
                if self.is_sentinel(*x) || self.is_sentinel(*y) {
                    x == y
                } else {
                    (x - y).abs() <= self.tolerance
                }
            }
            _ => a == b,
        }
    }

    fn is_sentinel(&self, v: f64) -> bool {
        let Some(w) = &self.write else { return false };
        w.raw_sentinels.as_ref().is_some_and(|s| s.contains(&v))
            || w.raw_sentinel_map.as_ref().is_some_and(|m| m.keys().any(|k| k.trim().parse::<f64>().ok() == Some(v)))
    }

    /// Wert, der nach der Kodierung tatsächlich am Gerät steht (z. B. 2704 = 1 W → Register 0 →
    /// Sperre 0; 2706 = 4250 W → abgerundet 4200 W). Besitz und „unverändert“ rechnen damit
    /// (Codex 76df P1/P2). Nicht-Modbus-Ziele: der Wert selbst.
    pub fn canonical(&self, value: &EngValue) -> EngValue {
        let (Some(w), EngValue::Number(x)) = (&self.write, value) else { return value.clone() };
        match to_raw_for_write(*x, w, self.floor) {
            Ok(enc) => crate::wire::from_raw(&enc.words, w).map(EngValue::Number).unwrap_or_else(|| value.clone()),
            Err(_) => value.clone(),
        }
    }

    /// Dasselbe physische Ziel mit derselben Kodierung? Grundlage dafür, ob Besitz und Rücksetzwert
    /// eine neue Config überleben (Codex 7f4cfe5 P1). Verglichen werden nur Endpunkt (Host, Port,
    /// Unit-ID), Adresse samt FC/SunSpec und alles, was den Rohwert bestimmt; Zeitlimit,
    /// Lebenszeichen-Takt, `enabled` und Kommentare (`extra`) nicht.
    pub fn same_target(&self, other: &Self) -> bool {
        if self.target_kind != other.target_kind || self.floor != other.floor || self.resource != other.resource {
            return false;
        }
        match (&self.write, &other.write) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.conn.host == b.conn.host
                    && a.conn.port == b.conn.port
                    && a.conn.unit_id == b.conn.unit_id
                    && a.fc == b.fc
                    && a.address == b.address
                    && a.sunspec == b.sunspec
                    && a.write_type == b.write_type
                    && a.signed == b.signed
                    && a.scale == b.scale
                    && a.offset == b.offset
                    && a.word_order == b.word_order
                    && a.raw_sentinels == b.raw_sentinels
                    && a.raw_sentinel_map == b.raw_sentinel_map
                    && a.allow_address_zero == b.allow_address_zero
                    && a.sequence == b.sequence
            }
            _ => false,
        }
    }

    pub fn wire_op(&self, device: &str, point: &str, value: &EngValue) -> Result<WireOp, String> {
        let target = Target { kind: Some(self.target_kind), device: device.to_string() };
        let mut wire = Wire::default();
        let mut timeout_ms = None;
        if let Some(w) = &self.write {
            if !w.enabled {
                return Err("write target not enabled in config".into());
            }
            if w.sunspec.is_some() && w.address.is_none() {
                return Err("sunspec address not resolved yet (device scan pending)".into());
            }
            let Some(addr) = w.address else { return Err("write target has no address".into()) };
            if addr == 0 && !w.allow_address_zero {
                return Err("unsafe address 0 blocked (set allowAddressZero=true to override)".into());
            }
            let EngValue::Number(x) = value else { return Err("Modbus-Ziel braucht eine Zahl".into()) };
            let enc = to_raw_for_write(*x, w, self.floor)?;
            let fc = if enc.words.len() > 1 { 16 } else { w.fc.unwrap_or(6) };
            // Modbus-Funktionscodes 1–127 (Bit 7 = Ausnahme-Antwort); sonst nicht kodierbar (Review 5293002 P3).
            if !(1..=127).contains(&fc) {
                return Err(format!("invalid modbus function code {fc}"));
            }
            timeout_ms = w.conn.timeout_ms;
            wire = Wire {
                // Ein leerer Host ist kein Host: die Senke meldet „unvollständig“ (nicht gesendet), und das
                // Ereignis bleibt lesbar (`wire.host` nie leer, Review 5293002 P3).
                host: w.conn.host.clone().filter(|h| !h.is_empty()),
                port: w.conn.port,
                unit_id: w.conn.unit_id,
                fc: Some(fc),
                address: Some(addr),
                values: Some(enc.words),
                ..Wire::default()
            };
        }
        Ok(WireOp {
            op_id: String::new(),
            action: crate::Action::Command,
            device: device.to_string(),
            point: point.to_string(),
            value: value.clone(),
            target,
            wire,
            timeout_ms,
            remaining_ms: None,
            generation: None,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct Policies(BTreeMap<(String, String), PointPolicy>);

impl Policies {
    pub fn insert(&mut self, device: &str, point: &str, p: PointPolicy) {
        self.0.insert((device.to_string(), point.to_string()), p);
    }
    pub fn get(&self, device: &str, point: &str) -> Option<&PointPolicy> {
        self.0.get(&(device.to_string(), point.to_string()))
    }
    pub fn keys(&self) -> Vec<(String, String)> {
        self.0.keys().cloned().collect()
    }

    /// Alle Geräte mit mindestens einer Richtlinie.
    pub fn devices(&self) -> std::collections::BTreeSet<String> {
        self.0.keys().map(|(d, _)| d.clone()).collect()
    }

    /// Richtlinien eines Geräts (für den Vergleich alter und neuer Config).
    pub fn device_points(&self, device: &str) -> Vec<(&str, &PointPolicy)> {
        self.0.iter().filter(|((d, _), _)| d == device).map(|((_, p), pol)| (p.as_str(), pol)).collect()
    }

    /// Ressourcen eines Geräts.
    pub fn resources_of(&self, device: &str) -> std::collections::BTreeSet<String> {
        self.0.iter().filter(|((d, _), p)| d == device && !p.resource.is_empty()).map(|(_, p)| p.resource.clone()).collect()
    }

    /// Ziele in der Reihenfolge des Not-Halt-Durchgangs (H-2): nach `order`, dann Gerät, dann Punkt.
    pub fn halt_order(&self) -> Vec<(String, String)> {
        let mut v: Vec<_> = self.0.iter().map(|(k, p)| (p.order, k.clone())).collect();
        v.sort();
        v.into_iter().map(|(_, k)| k).collect()
    }

    /// Richtlinien für die Schreibpunkte der effektiven Config (Profil: `controlWrite.*`,
    /// `dvControl.feedExcessDcPv|dontFeedExcessAcPv`). Gerät heißt `inverter` (allgemeiner WR-Transport).
    /// Klasse, Ressource, Einheit und Neutralwert aus [`inverter_point`] (= Node `inverterLegacyPolicy`);
    /// die Toleranz der Besitzprüfung ist Rust-eigen (Node vergleicht exakt).
    ///
    /// * Jeder Punkt aus `controlWrite` bekommt eine Richtlinie – auch Hersteller-Schreibziele (Fronius `storCtlMod`,
    ///   `outWRte`, `wMaxLim*`, Sungrow `feedInLimit*`, Deye `workMode`; WUNSCH-P02-3 L2). Hat ein Punkt ein Merkmal,
    ///   dessen Schreib-Semantik Rust fehlt (`EffectiveConfig::support`, „M3“: `emulate`, `batteryActuator`,
    ///   SunSpec, Sequenz-Schritte …), legt das Tor ihn **ohne Adresse** an: schreiben kann ihn nur der Bestandsweg
    ///   ([`crate::Gate::submit_legacy`], fertig kodiert vom Pfad wie in Node); eine Vertragsoperation endet in
    ///   `blocked_gate`/`encode`, nie mit einem falsch kodierten Register (Abweichung P03-20).
    /// * `victron.transport = mqtt` (Node `inverterLegacyPolicy(point, 'mqtt')`): Zielart MQTT, keine Modbus-Kodierung –
    ///   die MQTT-Senke kodiert Topic und Inhalt selbst (L3).
    pub fn from_config(cfg: &EffectiveConfig) -> Result<Self, dvhub_config::effective::ViewError> {
        let mut p = Self::default();
        let mqtt = cfg.get("victron.transport").and_then(serde_json::Value::as_str) == Some("mqtt");
        let m3: Vec<String> = cfg.support().write_unsupported.into_iter().map(|u| u.path).collect();
        let legacy_only = |path: &str| m3.iter().any(|u| u == path || u.strip_prefix(path).is_some_and(|r| r.starts_with('.')));
        let kind = if mqtt { TargetKind::Mqtt } else { TargetKind::Modbus };
        let target = |mut w: WriteConf, path: &str| -> Option<WriteConf> {
            if mqtt {
                return None;
            }
            if legacy_only(path) {
                w.address = None;
                w.sunspec = None;
            }
            Some(w)
        };
        // Wie `EffectiveConfig::control_write`, aber ohne dessen M3-Sperre (die gilt hier je Punkt, siehe oben).
        let mut control: BTreeMap<String, WriteConf> = BTreeMap::new();
        match cfg.get("controlWrite") {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::Object(o)) => {
                for (k, item) in o.iter().filter(|(k, _)| !dvhub_config::profile_keys::is_comment(k)) {
                    let w = serde_json::from_value(item.clone())
                        .map_err(|e| dvhub_config::effective::ViewError { path: format!("controlWrite.{k}"), msg: e.to_string() })?;
                    control.insert(k.clone(), w);
                }
            }
            Some(_) => return Err(dvhub_config::effective::ViewError { path: "controlWrite".into(), msg: "kein Objekt".into() }),
        }
        for (name, w) in control {
            let step = w.scale.unwrap_or(1.0).abs();
            let tol = match name.as_str() {
                "gridSetpointW" => 1.0,
                "maxDischargeW" | "dvFeedInLimitW" => step.max(1.0),
                "chargeCurrentA" => 0.5,
                "minSocPct" => 0.05,
                _ => step / 2.0,
            };
            let floor = UPPER_LIMIT_POINTS.contains(&name.as_str());
            let write = target(w, &format!("controlWrite.{name}"));
            p.insert("inverter", &name, PointPolicy::from_core(inverter_point(&name), kind, write, tol, floor, DEFAULT_ORDER));
        }
        for name in ["feedExcessDcPv", "dontFeedExcessAcPv"] {
            if let Some(w) = cfg.dv_control_point(name)? {
                if w.sequence.is_some() {
                    // Hersteller-Sequenzen (Deye/Fronius): die Flagge ist kein Register; ihre Schritte
                    // (`storCtlMod`, `workMode` …) stehen in `controlWrite` und sind oben erfasst.
                    continue;
                }
                let write = target(w, &format!("dvControl.{name}"));
                p.insert("inverter", name, PointPolicy::from_core(inverter_point(name), kind, write, 0.5, false, DEFAULT_ORDER));
            }
        }
        Ok(p)
    }
}
