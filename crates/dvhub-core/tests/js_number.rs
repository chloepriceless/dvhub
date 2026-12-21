//! Zahlen in JSON-Antworten wie Node `JSON.stringify` (V8 `Number::toString`). Vektoren aus Node 22
//! (`tests/data/js-number-vektoren.mjs`): feste Grenzfälle, 3000 zufällige Bitmuster, Zehnerpotenzen ±30, Cent-Beträge.

use serde_json::{Value, json};

#[test]
fn zahlen_wie_json_stringify() {
    let d: Value = serde_json::from_str(include_str!("data/js_number_vectors.json")).expect("Vektoren");
    let faelle = d["faelle"].as_array().expect("faelle");
    assert!(faelle.len() > 4000);
    let mut falsch = Vec::new();
    for f in faelle {
        let bits = u64::from_str_radix(f[0].as_str().expect("bits"), 16).expect("hex");
        let x = f64::from_bits(bits);
        let soll = f[1].as_str().expect("soll");
        let ist = dvhub_core::http::json_text(&Value::from(x));
        if ist != soll {
            falsch.push(format!("{x:e}: Node {soll}, Rust {ist}"));
        }
    }
    assert!(falsch.is_empty(), "{} von {} abweichend, z. B. {:?}", falsch.len(), faelle.len(), &falsch[..falsch.len().min(8)]);
}

#[test]
fn verschachtelt_und_antwort() {
    let v = json!({ "a": 101.0, "b": [1.0, -0.0, 2.5, 1e21, 7], "c": { "d": 0.000_000_1 }, "s": "101.0" });
    let soll = r#"{"a":101,"b":[1,0,2.5,1e+21,7],"c":{"d":1e-7},"s":"101.0"}"#;
    assert_eq!(dvhub_core::http::json_text(&v), soll);
    let r = dvhub_core::http::json(http::StatusCode::OK, &v);
    let body = futures_body(r);
    assert_eq!(body, soll);
}

fn futures_body(r: dvhub_core::http::Response) -> String {
    let rt = tokio::runtime::Builder::new_current_thread().build().expect("rt");
    rt.block_on(async {
        let b = http_body_util::BodyExt::collect(r.into_body()).await.expect("body").to_bytes();
        String::from_utf8(b.to_vec()).expect("utf8")
    })
}
