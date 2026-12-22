//! Golden-Vektoren für `decodePointRegs` (point-read.js @ 8c0f34ea, `tools/node-vectors/point-read/decode.mjs`):
//! alle Lesepunkte, Zähler, Phasen und combine-Einträge der 21 Profile sowie Grenzfälle für `notAvailableRaw`
//! (16/32 Bit), `sign`, Skalenfaktor, `exact`, Wortfolge-Aliase `swap`/`swapped`, Sentinels und Summen.
//! Vergleich bitgenau (inkl. −0 und NaN).

use dvhub_drivers::point_read::{Conf, decode_point_regs};
use serde_json::Value;

#[test]
fn decode_point_regs_bitgleich_zu_node() {
    let d: Value = serde_json::from_str(include_str!("../../../testdata/vectors/point-read/decode.json")).expect("json");
    assert!(d["refCommit"].as_str().is_some_and(|r| r.starts_with("84694cce")), "Vektoren nicht vom Pin");
    let vs = d["vectors"].as_array().expect("vectors");
    assert_eq!(vs.len() as u64, d["count"].as_u64().expect("count"));
    assert!(vs.len() > 4000, "zu wenige Vektoren: {}", vs.len());
    let mut bad = Vec::new();
    for v in vs {
        let conf: Conf = serde_json::from_value(v["conf"].clone()).expect("conf");
        let regs: Vec<u16> = serde_json::from_value(v["regs"].clone()).expect("regs");
        let exact = v["opts"]["exact"].as_bool() == Some(true);
        let sf = v["opts"]["sf"].as_i64().map(|x| x as i32);
        let got = decode_point_regs(&regs, &conf, exact, sf);
        let ok = match &v["out"] {
            Value::Null => got.is_none(),
            Value::String(s) if s == "-0" => got.is_some_and(|g| g == 0.0 && g.is_sign_negative()),
            Value::String(s) if s == "NaN" => got.is_some_and(f64::is_nan),
            Value::Number(n) => {
                let want = n.as_f64().expect("f64");
                got.is_some_and(|g| g.to_bits() == want.to_bits() || (g == 0.0 && want == 0.0 && !g.is_sign_negative()))
            }
            o => panic!("unerwartet {o}"),
        };
        if !ok {
            bad.push(format!("{} regs={regs:?} opts={} node={} rust={got:?}", v["id"], v["opts"], v["out"]));
        }
    }
    assert!(
        bad.is_empty(),
        "{} von {} Abweichungen:\n{}",
        bad.len(),
        vs.len(),
        bad.iter().take(40).cloned().collect::<Vec<_>>().join("\n")
    );
}
