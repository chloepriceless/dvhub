//! Gegenstück zu Node `test/helpers/gate-rig.js@8c0f34ea`: Sungrow-artige Richtlinien plus H-8-Punkte und
//! ein fester Neutralwert, Stufen `battery_grid` und `dv_curtail`, Spielzeug-Prüfer für Vorprüfung 7.

use super::*;
use dvhub_gate::{Action, ConstraintSet, DEFAULT_ORDER, GateOp, Lease};

pub const DEV: &str = "sungrow-master";
pub const SLAVE: &str = "sungrow-slave";
pub const RES: &str = "batteryControl";

fn pp(class: TargetClass, resource: &str, neutral: NeutralPolicy, unit: Option<&str>) -> PointPolicy {
    PointPolicy {
        class,
        resource: resource.into(),
        order: DEFAULT_ORDER,
        neutral,
        tolerance: 0.0,
        unit: unit.map(str::to_string),
        target_kind: TargetKind::Modbus,
        write: None,
        floor: false,
    }
}

pub fn rig_policies() -> Policies {
    let seq = |l: &[f64]| NeutralPolicy::Sequence { literals: l.iter().map(|x| num(*x)).collect() };
    let b = TargetClass::BatteryGrid;
    let mut p = Policies::default();
    p.insert(DEV, "emsCmd", pp(b, RES, seq(&[204.0]), None));
    p.insert(DEV, "emsMode", pp(b, RES, seq(&[0.0]), None));
    p.insert(DEV, "emsPower", pp(b, RES, seq(&[]), Some("W")));
    p.insert(DEV, "heartbeat", pp(b, RES, NeutralPolicy::Never, Some("s")));
    p.insert(DEV, "minSocPct", pp(b, RES, NeutralPolicy::Never, Some("%")));
    p.insert(DEV, "chargeCurrentA", pp(b, RES, NeutralPolicy::Never, Some("A")));
    p.insert(DEV, "gridSetpointW", pp(b, "gridSetpoint", NeutralPolicy::Never, Some("W")));
    p.insert(DEV, "feedLimitPct", pp(TargetClass::DvCurtail, "pvExport", NeutralPolicy::Fixed(num(100.0)), Some("%")));
    p.insert(SLAVE, "emsCmd", pp(b, RES, seq(&[204.0]), None));
    p
}

/// Spielzeug-Prüfer für Vorprüfung 7: Laden (Befehl 170) unter Netzladeverbot sperren.
pub fn toy_checker(op: &GateOp, _: &PointPolicy) -> Result<(), String> {
    if op.constraints.set.no_grid_charge == Some(true) && op.point == "emsCmd" && op.value == num(170.0) {
        return Err("noGridCharge".into());
    }
    Ok(())
}

impl Harness {
    pub fn rig() -> Self {
        Self::rig_with(|_| {})
    }

    pub fn rig_with(tweak: impl FnOnce(&mut Settings)) -> Self {
        let h = Self::from_policies(
            |s| {
                s.released = [TargetClass::BatteryGrid, TargetClass::DvCurtail].into_iter().collect();
                tweak(s);
            },
            rig_policies(),
        );
        h.gate.set_constraint_checker(Arc::new(toy_checker));
        h
    }

    pub fn lease(&self, device: &str, resource: &str) -> Option<Lease> {
        Some(Lease { resource: resource.into(), epoch: self.gate.lease_epoch(device, resource) })
    }

    /// Grund-Operation: Laden 170 als Befehl unter der aktuellen Lease (Node `r.op()`).
    pub fn op(&self) -> GateOp {
        GateOp {
            device: DEV.into(),
            point: "emsCmd".into(),
            value: num(170.0),
            requested: None,
            source: "rule:test".into(),
            kind: Kind::Write,
            action: Action::Command,
            lease: self.lease(DEV, RES),
            constraints: ConstraintSet::default(),
            valid_until_ms: None,
            tick: Tick { loop_: Loop::Eval, seq: 7 },
            step: 0,
            rule_id: None,
            confirmed_by: None,
        }
    }

    /// Bestätigte Zwangsfreigabe Befehl Stopp (Node `force(r)`).
    pub fn force(&self) -> GateOp {
        GateOp {
            action: Action::ManualForceRelease,
            kind: Kind::Restore,
            lease: None,
            confirmed_by: Some("christin".into()),
            value: num(204.0),
            source: "manual_release".into(),
            ..self.op()
        }
    }

    /// Not-Halt-Durchgang von außen (Node `pass()`).
    pub fn pass(&self) -> GateOp {
        GateOp {
            action: Action::HaltNeutralize,
            kind: Kind::Neutralize,
            lease: None,
            source: "emergency_stop".into(),
            value: num(204.0),
            ..self.op()
        }
    }
}
