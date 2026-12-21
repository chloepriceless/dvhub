//! 450 Golden-Vektoren aus dem echten Node-`toRawForWrite` (tools/node-vectors/to-raw-for-write.mjs):
//! alle aktivierten Schreibpunkte der Profile + Grenzfälle, 30 Werte je Punkt inkl. Sentinels,
//! Bereichsgrenzen, Rundung (.5), Abrunden bei 2706, NaN.

use dvhub_config::profile::WriteConf;
use dvhub_gate::wire::{UPPER_LIMIT_POINTS, to_raw_for_write};

#[test]
fn abrunden_gilt_fuer_obere_grenzen_wie_writeconffor() {
    assert_eq!(UPPER_LIMIT_POINTS, ["dvFeedInLimitW"]);
}

#[test]
fn to_raw_for_write_bitgleich_zu_node() {
    let d: serde_json::Value = serde_json::from_str(include_str!("../../../testdata/vectors/to_raw_for_write.json")).expect("json");
    let vs = d["vectors"].as_array().expect("vectors");
    assert_eq!(vs.len(), 450);
    let mut bad = Vec::new();
    for v in vs {
        let conf: WriteConf = serde_json::from_value(v["conf"].clone()).expect("conf");
        // Node-Vektoren rufen toRawForWrite direkt auf (ohne writeConfFor); Abrunden nur mit roundMode.
        let floor = v["conf"]["roundMode"] == "floor";
        let x = match &v["value"] {
            serde_json::Value::String(s) if s == "NaN" => f64::NAN,
            serde_json::Value::String(s) if s == "-0" => -0.0,
            n => n.as_f64().expect("num"),
        };
        let got = to_raw_for_write(x, &conf, floor);
        let want = &v["out"];
        let ok = match (&got, want.get("error")) {
            (Err(e), Some(w)) => w.as_str() == Some(e.as_str()),
            (Ok(enc), None) => {
                let ww: Vec<u16> = serde_json::from_value(want["words"].clone()).expect("words");
                ww == enc.words && want["scaled"].as_f64() == Some(enc.scaled)
            }
            _ => false,
        };
        if !ok {
            bad.push(format!("{} value={} node={} rust={got:?}", v["id"], v["value"], want));
        }
    }
    assert!(bad.is_empty(), "{} Abweichungen:\n{}", bad.len(), bad.join("\n"));
}
