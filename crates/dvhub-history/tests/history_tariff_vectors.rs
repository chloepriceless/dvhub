//! Abspieltest: Node `history-tariff.js` @84694cce gegen `dvhub_history::history_tariff` (760 Golden-Vektoren aus der
//! Node-Testsuite, `testdata/vectors/history-tariff.jsonl`). Jede Funktion muss alle ihre Vektoren treffen.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use dvhub_history::history_tariff as ht;
use dvhub_vectors::{Vector, as_f64, diff, is_undefined, load, same};
use serde_json::{Map, Value};

const MODUL: &str = "history-tariff.js";

/// `$undefined` in Objekten = fehlender Schlüssel, `$num` = Zahl (NaN/Unendlich → null wie JSON).
fn clean(v: &Value) -> Option<Value> {
    if is_undefined(v) {
        return None;
    }
    if v.is_object()
        && let Some(x) = as_f64(v)
    {
        return Some(dvhub_history::jsv::jn(x));
    }
    Some(match v {
        Value::Object(m) => Value::Object(m.iter().filter_map(|(k, x)| clean(x).map(|c| (k.clone(), c))).collect()),
        Value::Array(a) => Value::Array(a.iter().map(|x| clean(x).unwrap_or(Value::Null)).collect()),
        x => x.clone(),
    })
}

fn arg(v: &Vector, i: usize) -> Option<Value> {
    v.args.get(i).and_then(clean)
}

fn obj(v: Option<Value>) -> Map<String, Value> {
    match v {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn exclude(opts: &Option<Value>) -> bool {
    opts.as_ref().and_then(|o| o.get("excludeEstimated")).is_some_and(|x| dvhub_history::jsv::truthy(Some(x)))
}

fn rust(v: &Vector) -> Result<Value, String> {
    let to = |x: &dyn erased::Ser| x.to_value();
    Ok(match v.function.as_str() {
        "createTariffSums" => {
            let o = arg(v, 0).unwrap_or(Value::Null);
            let detail = o.get("detail").is_some_and(|x| dvhub_history::jsv::truthy(Some(x)));
            let with_fee = o.get("withFee").is_none_or(|x| dvhub_history::jsv::truthy(Some(x)));
            to(&ht::create_tariff_sums(detail, with_fee))
        }
        "addSlotToTariffSums" => {
            let mut sums: ht::TariffSums = serde_json::from_value(arg(v, 0).unwrap()).map_err(|e| e.to_string())?;
            ht::add_slot_to_tariff_sums(&mut sums, &obj(arg(v, 1)));
            to(&sums)
        }
        "tariffFlowsOf" => ht::tariff_flows_value(&obj(arg(v, 0))),
        "finalizeTariffRow" => {
            let sums: ht::TariffSums = serde_json::from_value(arg(v, 0).unwrap()).map_err(|e| e.to_string())?;
            Value::Object(ht::finalize_tariff_row(&sums, exclude(&arg(v, 1))))
        }
        "finalizeTariffFits" => {
            let sums: ht::TariffSums = serde_json::from_value(arg(v, 0).unwrap()).map_err(|e| e.to_string())?;
            ht::finalize_tariff_fits(&sums, exclude(&arg(v, 1))).to_json()
        }
        "finalizeSelfUse" => {
            let su: Option<ht::SelfUse> = match arg(v, 0) {
                None | Some(Value::Null) => None,
                Some(x) => Some(serde_json::from_value(x).map_err(|e| e.to_string())?),
            };
            let o = arg(v, 1).unwrap_or(Value::Null);
            ht::finalize_self_use(su.as_ref(), o.get("storedDeltaKwh"), o.get("storage").filter(|s| !s.is_null()))
        }
        "buildScatterBins" => {
            let bins: Vec<ht::BinItem> = serde_json::from_value(arg(v, 0).unwrap()).map_err(|e| e.to_string())?;
            ht::build_scatter_bins(&bins)
        }
        "scatterBinIndex" => dvhub_history::jsv::jn(ht::scatter_bin_index(as_f64(&v.args[0]).unwrap()) as f64),
        "buildScatterPoints" => {
            let slots: Vec<Map<String, Value>> =
                arg(v, 0).and_then(|a| a.as_array().cloned()).unwrap_or_default().into_iter().map(|s| obj(Some(s))).collect();
            ht::build_scatter_points(slots.iter(), exclude(&arg(v, 1)))
        }
        "computeTariffFit" => {
            let fit: ht::Fit = serde_json::from_value(arg(v, 0).unwrap()).map_err(|e| e.to_string())?;
            let vat = v.args.get(1).and_then(as_f64).unwrap_or(19.0);
            ht::compute_tariff_fit(&fit, vat)
        }
        other => return Err(format!("unbekannter Export {other}")),
    })
}

mod erased {
    pub trait Ser {
        fn to_value(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to_value(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap()
        }
    }
}

#[test]
fn alle_vektoren_wie_node() {
    let vs = load(MODUL).expect("Vektoren");
    assert!(vs.len() >= 700, "zu wenige Vektoren: {}", vs.len());
    let mut fehler = Vec::new();
    let mut n = 0;
    for v in vs.iter().filter(|v| v.pure_function()) {
        let want = clean(v.returns().expect("Ergebnis")).unwrap_or(Value::Null);
        match rust(v) {
            Ok(got) if same(&got, &want) => n += 1,
            Ok(got) => fehler.push(format!("{} ({}): {}", v.function, v.src, diff(&got, &want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", v.function)),
        }
    }
    assert!(fehler.is_empty(), "{} von {} abweichend:\n{}", fehler.len(), n + fehler.len(), fehler[..fehler.len().min(15)].join("\n"));
    assert!(n >= 700, "nur {n} abgespielt");
}

/// Zusatz-Vektoren aus Node 84694cce (`tests/fixtures/grenz-vektoren.mjs`): Entlade-Klassen an den Klassengrenzen
/// (Akku→Netz-Anteil mit Gleitkomma-Rest knapp unter/über ganzen und halben Prozent) und `finalizeSelfUse` mit
/// Speicherweg. Die Node-Suite trifft diese Grenzen nicht.
#[test]
fn entlade_klassen_an_den_grenzen_wie_node() {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/history-tariff-grenzen.jsonl");
    let text = std::fs::read_to_string(p).expect("Vektoren");
    let vs: Vec<Vector> = text.lines().filter(|l| !l.is_empty()).map(|l| Vector::parse(l).expect("Vektor")).collect();
    assert!(vs.len() >= 140, "zu wenige Vektoren: {}", vs.len());
    let mut fehler = Vec::new();
    for v in &vs {
        let want = clean(v.returns().expect("Ergebnis")).unwrap_or(Value::Null);
        match rust(v) {
            Ok(got) if same(&got, &want) => {}
            Ok(got) => fehler.push(format!("{}: {}", v.function, diff(&got, &want).unwrap_or_default())),
            Err(e) => fehler.push(format!("{}: {e}", v.function)),
        }
    }
    assert!(fehler.is_empty(), "{} von {} abweichend:\n{}", fehler.len(), vs.len(), fehler[..fehler.len().min(10)].join("\n"));
}
