//! Review 0983fa8 [P3]: `Gate::set_op_id_ticks` nach der ersten Operation darf keine `opId` doppelt vergeben – das
//! Gedächtnis (Takte, `~u`- und `invalid`-Zähler) bleibt, nur die Größe ändert sich.

mod common;
use common::*;
use dvhub_gate::GateOp;

#[tokio::test]
async fn opid_gedaechtnis_bleibt_beim_umstellen() {
    let h = Harness::rig();
    let a = h.gate.submit(h.op()).await.op_id;
    let ungueltig = h.gate.submit(GateOp { device: String::new(), ..h.op() }).await.op_id;
    h.gate.set_op_id_ticks(2);
    let b = h.gate.submit(h.op()).await.op_id;
    assert_eq!(a, "eval-7-sungrow-master-emsCmd-0");
    assert_eq!(b, "eval-7-sungrow-master-emsCmd-0~2", "dieselbe Grundform wird weitergezählt");
    let ungueltig2 = h.gate.submit(GateOp { device: String::new(), ..h.op() }).await.op_id;
    assert_ne!(ungueltig, ungueltig2, "invalid-Zähler läuft weiter");
}

#[tokio::test]
async fn kleineres_gedaechtnis_vergisst_alte_takte_eindeutig() {
    let h = Harness::rig();
    for seq in 1..=3 {
        let op = GateOp { tick: dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Eval, seq }, ..h.op() };
        h.gate.submit(op).await;
    }
    h.gate.set_op_id_ticks(1);
    // Takt 1 und 2 sind vergessen: wiederkehrend nie dieselbe opId (Zusatz ~u<n>).
    let op = GateOp { tick: dvhub_record::write::Tick { loop_: dvhub_record::write::Loop::Eval, seq: 1 }, ..h.op() };
    let x = h.gate.submit(op.clone()).await.op_id;
    let y = h.gate.submit(op).await.op_id;
    assert!(x.contains("~u") && y.contains("~u") && x != y, "{x} {y}");
}
