//! `GateOp` – die eine Form, in der jede Schreibabsicht ans Tor kommt (VCL-Vertrag v6 §0.2, Anhang I.1;
//! Node `services/gate/types.js`, `gate.schema.json@8c0f34ea`).
//!
//! Die Schlüsselmenge ist geschlossen (IOP-4): In Rust sorgt der Typ dafür; [`GateOp::from_json`] liest
//! die Node-Form und lehnt unbekannte Schlüssel ab (`x-`/`_`-Schlüssel werden ignoriert), wie Node
//! `validateOp`. [`GateOp::validate`] prüft, was der Typ nicht ausschließt (leere Namen, NaN …).
//! `legacy` steht nicht in der Operation: der Roh-Register-Weg (Node `op.legacy`) läuft über
//! [`crate::Gate::submit_legacy`] mit dem Aufruf als eigenem Argument ([`crate::LegacyCall`]); `from_json` lehnt den
//! Schlüssel deshalb weiter ab.

pub use dvhub_record::write::{Action, Lease};
use dvhub_record::write::{EngValue, Kind, Loop, Tick};
use serde_json::{Map, Value};

/// Einschränkungen (A.1). `None` = keine zusätzliche Grenze bzw. nicht gesetzt.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Constraints {
    pub no_grid_charge: Option<bool>,
    pub no_grid_export: Option<bool>,
    pub max_charge_w: Option<f64>,
    pub max_discharge_w: Option<f64>,
    pub soc_floor_pct: Option<f64>,
    pub soc_ceil_pct: Option<f64>,
    pub grid_import_max_w: Option<f64>,
    pub grid_export_max_w: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Caps {
    pub charge_w: Option<f64>,
    pub discharge_w: Option<f64>,
}

/// Effektiver Einschränkungssatz einer Operation (A.1 K3): Prüfgrundlage für Vorprüfung 7.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConstraintSet {
    pub set: Constraints,
    pub caps: Caps,
    pub enforced_by: Vec<String>,
}

/// Schreibabsicht an das Tor (Anhang I.1 plus `confirmedBy` für H-7, `validUntilMs` darf fehlen).
#[derive(Debug, Clone, PartialEq)]
pub struct GateOp {
    pub device: String,
    pub point: String,
    pub value: EngValue,
    /// Wert vor der Gate-Kette (was die Logik wollte).
    pub requested: Option<EngValue>,
    pub source: String,
    pub kind: Kind,
    pub action: Action,
    pub lease: Option<Lease>,
    pub constraints: ConstraintSet,
    /// Frist (ms, Uhr der Schale): danach darf die Absicht nicht mehr auf den Draht – weder im Tor
    /// noch in der Warteschlange des Transports (Fable R4 H5). `None` = keine Frist.
    pub valid_until_ms: Option<i64>,
    pub tick: Tick,
    /// Schritt in einer Folge desselben Takts (Anhang I.2 b: derselbe Punkt zweimal) – Teil der `opId`.
    pub step: u32,
    pub rule_id: Option<String>,
    /// Wer die manuelle Zwangsfreigabe bestätigt hat (H-7); nur bei `manualForceRelease` von Bedeutung.
    pub confirmed_by: Option<String>,
}

/// Schlüssel der Node-Form (Node `GATE_OP_KEYS`).
pub const GATE_OP_KEYS: [&str; 15] = [
    "device",
    "point",
    "value",
    "requested",
    "source",
    "kind",
    "action",
    "lease",
    "constraints",
    "validUntilMs",
    "tick",
    "step",
    "ruleId",
    "confirmedBy",
    "legacy",
];

const BOOL_CONSTRAINTS: [&str; 2] = ["noGridCharge", "noGridExport"];
const NUM_CONSTRAINTS: [&str; 6] = ["maxChargeW", "maxDischargeW", "socFloorPct", "socCeilPct", "gridImportMaxW", "gridExportMaxW"];

/// `kind` in Node-Schreibweise (`sequenceStep`).
pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Write => "write",
        Kind::Keepalive => "keepalive",
        Kind::Restore => "restore",
        Kind::SequenceStep => "sequenceStep",
        Kind::Neutralize => "neutralize",
        Kind::Heartbeat => "heartbeat",
    }
}

fn parse_kind(s: &str) -> Option<Kind> {
    [Kind::Write, Kind::Keepalive, Kind::Restore, Kind::SequenceStep, Kind::Neutralize, Kind::Heartbeat]
        .into_iter()
        .find(|k| kind_name(*k) == s)
}

fn parse_loop(s: &str) -> Option<Loop> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn finite(x: f64) -> bool {
    x.is_finite()
}

fn scalar(v: &Value) -> Option<EngValue> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| finite(*x)).map(EngValue::Number),
        Value::Bool(b) => Some(EngValue::Bool(*b)),
        Value::String(s) => Some(EngValue::Text(s.clone())),
        _ => None,
    }
}

fn scalar_ok(v: &EngValue) -> bool {
    !matches!(v, EngValue::Number(x) if !finite(*x))
}

fn non_empty(s: &str) -> bool {
    !s.is_empty()
}

fn non_neg_int(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_f64().filter(|x| x.fract() == 0.0 && *x >= 0.0 && *x <= 9_007_199_254_740_991.0).map(|x| x as u64))
}

/// Nur Schlüssel aus `allowed` (Objekte ohne `x-`/`_`-Ausnahme: die gilt nur auf der obersten Ebene).
fn closed(o: &Map<String, Value>, allowed: &[&str]) -> bool {
    o.keys().all(|k| allowed.contains(&k.as_str()))
}

impl GateOp {
    /// Befehl (`command`, `kind: write`) ohne Lease und Einschränkung – die Lease setzt der Aufrufer.
    pub fn command(device: &str, point: &str, value: EngValue, source: &str, tick: Tick) -> Self {
        Self {
            device: device.to_string(),
            point: point.to_string(),
            value,
            requested: None,
            source: source.to_string(),
            kind: Kind::Write,
            action: Action::Command,
            lease: None,
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick,
            step: 0,
            rule_id: None,
            confirmed_by: None,
        }
    }

    /// Node-Form (Gegenstück zu [`Self::from_json`]; Feldnamen wie Node `types.js`).
    pub fn to_json(&self) -> Value {
        let js = crate::policy::js_value;
        let mut m = Map::new();
        m.insert("device".into(), self.device.clone().into());
        m.insert("point".into(), self.point.clone().into());
        m.insert("value".into(), js(&self.value));
        if let Some(r) = &self.requested {
            m.insert("requested".into(), js(r));
        }
        m.insert("source".into(), self.source.clone().into());
        m.insert("kind".into(), kind_name(self.kind).into());
        m.insert("action".into(), self.action.as_str().into());
        m.insert(
            "lease".into(),
            self.lease.as_ref().map_or(Value::Null, |l| serde_json::json!({ "resource": l.resource, "epoch": l.epoch })),
        );
        let c = &self.constraints;
        let mut set = Map::new();
        for (k, v) in [("noGridCharge", c.set.no_grid_charge), ("noGridExport", c.set.no_grid_export)] {
            if let Some(b) = v {
                set.insert(k.into(), b.into());
            }
        }
        for (k, v) in [
            ("maxChargeW", c.set.max_charge_w),
            ("maxDischargeW", c.set.max_discharge_w),
            ("socFloorPct", c.set.soc_floor_pct),
            ("socCeilPct", c.set.soc_ceil_pct),
            ("gridImportMaxW", c.set.grid_import_max_w),
            ("gridExportMaxW", c.set.grid_export_max_w),
        ] {
            if let Some(x) = v {
                set.insert(k.into(), js(&EngValue::Number(x)));
            }
        }
        let mut caps = Map::new();
        for (k, v) in [("chargeW", c.caps.charge_w), ("dischargeW", c.caps.discharge_w)] {
            if let Some(x) = v {
                caps.insert(k.into(), js(&EngValue::Number(x)));
            }
        }
        m.insert("constraints".into(), serde_json::json!({ "set": set, "caps": caps, "enforcedBy": c.enforced_by }));
        m.insert("validUntilMs".into(), self.valid_until_ms.map_or(Value::Null, Value::from));
        let loop_ = serde_json::to_value(self.tick.loop_).unwrap_or_default();
        m.insert("tick".into(), serde_json::json!({ "loop": loop_, "seq": self.tick.seq }));
        m.insert("step".into(), self.step.into());
        if let Some(r) = &self.rule_id {
            m.insert("ruleId".into(), r.clone().into());
        }
        if let Some(c) = &self.confirmed_by {
            m.insert("confirmedBy".into(), c.clone().into());
        }
        Value::Object(m)
    }

    /// Prüfung der Form über den Typ hinaus (Node `validateOp`): `Err(feld)` = ungültig.
    pub fn validate(&self) -> Result<(), String> {
        if !non_empty(&self.device) {
            return Err("device".into());
        }
        if !non_empty(&self.point) {
            return Err("point".into());
        }
        if !scalar_ok(&self.value) {
            return Err("value".into());
        }
        if self.requested.as_ref().is_some_and(|r| !scalar_ok(r)) {
            return Err("requested".into());
        }
        if !non_empty(&self.source) {
            return Err("source".into());
        }
        if self.lease.as_ref().is_some_and(|l| !non_empty(&l.resource)) {
            return Err("lease".into());
        }
        let c = &self.constraints.set;
        for (k, v) in [
            ("maxChargeW", c.max_charge_w),
            ("maxDischargeW", c.max_discharge_w),
            ("socFloorPct", c.soc_floor_pct),
            ("socCeilPct", c.soc_ceil_pct),
            ("gridImportMaxW", c.grid_import_max_w),
            ("gridExportMaxW", c.grid_export_max_w),
        ] {
            if v.is_some_and(|x| !finite(x)) {
                return Err(format!("constraints.set.{k}"));
            }
        }
        for (k, v) in [("chargeW", self.constraints.caps.charge_w), ("dischargeW", self.constraints.caps.discharge_w)] {
            if v.is_some_and(|x| !finite(x)) {
                return Err(format!("constraints.caps.{k}"));
            }
        }
        if !self.constraints.enforced_by.iter().all(|s| non_empty(s)) {
            return Err("constraints.enforcedBy".into());
        }
        if self.rule_id.as_deref().is_some_and(|s| !non_empty(s)) {
            return Err("ruleId".into());
        }
        if self.confirmed_by.as_deref().is_some_and(|s| !non_empty(s)) {
            return Err("confirmedBy".into());
        }
        Ok(())
    }

    /// Node-Form lesen (Kreuztest mit dem Node-Tor, T5). `Err(feld)` wie Node `validateOp`: unbekannter
    /// Schlüssel, falscher Typ, fehlendes Pflichtfeld. `legacy` muss fehlen oder `null` sein.
    pub fn from_json(v: &Value) -> Result<GateOp, String> {
        let Some(o) = v.as_object() else { return Err("op ist kein Objekt".into()) };
        for k in o.keys() {
            if !GATE_OP_KEYS.contains(&k.as_str()) && !k.starts_with("x-") && !k.starts_with('_') {
                return Err(format!("unbekannter Schlüssel {k}"));
            }
        }
        let s = |k: &str| o.get(k).and_then(Value::as_str).filter(|x| non_empty(x)).map(str::to_string);
        let device = s("device").ok_or("device")?;
        let point = s("point").ok_or("point")?;
        let value = o.get("value").and_then(scalar).ok_or("value")?;
        let requested = match o.get("requested") {
            None => None,
            Some(r) => Some(scalar(r).ok_or("requested")?),
        };
        let source = s("source").ok_or("source")?;
        let kind = o.get("kind").and_then(Value::as_str).and_then(parse_kind).ok_or("kind")?;
        let action = o.get("action").and_then(Value::as_str).and_then(Action::parse).ok_or("action")?;
        let lease = match o.get("lease") {
            Some(Value::Null) => None,
            Some(Value::Object(l)) if closed(l, &["resource", "epoch"]) => {
                let resource = l.get("resource").and_then(Value::as_str).filter(|x| non_empty(x)).ok_or("lease")?;
                let epoch = l.get("epoch").and_then(non_neg_int).ok_or("lease")?;
                Some(Lease { resource: resource.to_string(), epoch })
            }
            _ => return Err("lease".into()),
        };
        let constraints = {
            let c = o
                .get("constraints")
                .and_then(Value::as_object)
                .filter(|c| closed(c, &["set", "caps", "enforcedBy"]))
                .ok_or("constraints")?;
            let set_o = c.get("set").and_then(Value::as_object).ok_or("constraints")?;
            let caps_o = c.get("caps").and_then(Value::as_object).ok_or("constraints")?;
            let by = c.get("enforcedBy").and_then(Value::as_array).ok_or("constraints")?;
            let mut set = Constraints::default();
            for (k, v) in set_o {
                if BOOL_CONSTRAINTS.contains(&k.as_str()) {
                    let b = v.as_bool().ok_or(format!("constraints.set.{k}"))?;
                    if k == "noGridCharge" {
                        set.no_grid_charge = Some(b);
                    } else {
                        set.no_grid_export = Some(b);
                    }
                } else if NUM_CONSTRAINTS.contains(&k.as_str()) {
                    let x = match v {
                        Value::Null => None,
                        Value::Number(n) => Some(n.as_f64().filter(|x| finite(*x)).ok_or(format!("constraints.set.{k}"))?),
                        _ => return Err(format!("constraints.set.{k}")),
                    };
                    let slot = match k.as_str() {
                        "maxChargeW" => &mut set.max_charge_w,
                        "maxDischargeW" => &mut set.max_discharge_w,
                        "socFloorPct" => &mut set.soc_floor_pct,
                        "socCeilPct" => &mut set.soc_ceil_pct,
                        "gridImportMaxW" => &mut set.grid_import_max_w,
                        _ => &mut set.grid_export_max_w,
                    };
                    *slot = x;
                } else {
                    return Err(format!("constraints.set.{k}"));
                }
            }
            let mut caps = Caps::default();
            for (k, v) in caps_o {
                let x = v.as_f64().filter(|x| finite(*x)).ok_or(format!("constraints.caps.{k}"))?;
                match k.as_str() {
                    "chargeW" => caps.charge_w = Some(x),
                    "dischargeW" => caps.discharge_w = Some(x),
                    _ => return Err(format!("constraints.caps.{k}")),
                }
            }
            let enforced_by = by
                .iter()
                .map(|x| x.as_str().filter(|s| non_empty(s)).map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .ok_or("constraints.enforcedBy")?;
            ConstraintSet { set, caps, enforced_by }
        };
        let valid_until_ms = match o.get("validUntilMs") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => Some(n.as_f64().filter(|x| finite(*x)).ok_or("validUntilMs")? as i64),
            _ => return Err("validUntilMs".into()),
        };
        let tick = match o.get("tick") {
            Some(Value::Object(t)) if closed(t, &["loop", "seq"]) => {
                let loop_ = t.get("loop").and_then(Value::as_str).and_then(parse_loop).ok_or("tick")?;
                let seq = t.get("seq").and_then(non_neg_int).ok_or("tick")?;
                Tick { loop_, seq }
            }
            _ => return Err("tick".into()),
        };
        let step = o.get("step").and_then(non_neg_int).and_then(|x| u32::try_from(x).ok()).ok_or("step")?;
        let opt = |k: &str| -> Result<Option<String>, String> {
            match o.get(k) {
                None => Ok(None),
                Some(Value::String(x)) if non_empty(x) => Ok(Some(x.clone())),
                _ => Err(k.to_string()),
            }
        };
        let rule_id = opt("ruleId")?;
        let confirmed_by = opt("confirmedBy")?;
        if !matches!(o.get("legacy"), None | Some(Value::Null)) {
            return Err("legacy".into());
        }
        Ok(GateOp {
            device,
            point,
            value,
            requested,
            source,
            kind,
            action,
            lease,
            constraints,
            valid_until_ms,
            tick,
            step,
            rule_id,
            confirmed_by,
        })
    }
}
