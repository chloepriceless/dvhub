//! 1 200 Golden-Vektoren aus dem echten Node-`pointFromRegs` (tools/node-vectors/point-from-regs.mjs):
//! alle Lesepunkte der fünf Profile + Grenzfälle (int32/uint32 LE, Summen, krumme Skalen, float32),
//! Rohwörter zufällig mit Häufung auf 0, 0x7fff, 0x8000, 0xffff. Vergleich bitgenau (inkl. −0).

use dvhub_config::profile::PointConf;
use dvhub_drivers::decode::point_from_regs;

#[test]
fn point_from_regs_bitgleich_zu_node() {
    let text = include_str!("../../../testdata/vectors/point_from_regs.json");
    let d: serde_json::Value = serde_json::from_str(text).expect("json");
    let vs = d["vectors"].as_array().expect("vectors");
    assert_eq!(vs.len(), 1200);
    let mut bad = Vec::new();
    for v in vs {
        let conf: PointConf = serde_json::from_value(v["conf"].clone()).expect("conf");
        let regs: Vec<u16> = serde_json::from_value(v["regs"].clone()).expect("regs");
        let got = point_from_regs(&regs, &conf);
        let ok = match &v["out"] {
            serde_json::Value::Null => got.is_none(),
            serde_json::Value::String(s) if s == "-0" => got.is_some_and(|g| g == 0.0 && g.is_sign_negative()),
            serde_json::Value::Number(n) => {
                let want = n.as_f64().expect("f64");
                got.is_some_and(|g| g.to_bits() == want.to_bits() || (g == 0.0 && want == 0.0 && !g.is_sign_negative()))
            }
            o => panic!("unerwartet {o}"),
        };
        if !ok {
            bad.push(format!("{} regs={regs:?} node={} rust={got:?}", v["id"], v["out"]));
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}
