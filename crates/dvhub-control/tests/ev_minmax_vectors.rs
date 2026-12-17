//! Abspieltest: Node `services/optimizer/ev-minmax.js` (@8c0f34ea) gegen `dvhub_control::ev_minmax`.
//!
//! Alle acht Exporte haben ein Gegenstück. Die DP-Kurven (`futureCostCurve` → `Float64Array`, im Vektor `$bytes`)
//! werden **bitgleich** verglichen; Maps (`$map`) in Einfügereihenfolge. Nur Europe/Berlin (P5-3).

mod common;

use common::{num, opt_num, plain, who};
use dvhub_config::js::{to_number, truthy};
use dvhub_control::ev_minmax::{
    CostInput, DeriveInput, EV_CHARGE_EFFICIENCY, EV_PLAN_LOOKAHEAD_DAYS, EV_VALUE_MARGIN_CT_DEFAULT, PROPAGATE_HORIZON_DAYS, SLOT_MS,
    TripLike, VALUE_BIN_PCT, ValueInput, ValueSteps, add_local_days, build_surplus_series, derive_ev_min_max, future_cost_curve,
    median_surplus_profile, propagate_min, tod_key, value_steps,
};
use dvhub_vectors::{Vector, diff, load, same, tag};
use serde_json::{Map, Value, json};

const MODUL: &str = "services/optimizer/ev-minmax.js";
const EXPORTE: [&str; 8] = [
    "addLocalDays",
    "todKey",
    "propagateMin",
    "medianSurplusProfile",
    "futureCostCurve",
    "valueSteps",
    "deriveEvMinMax",
    "buildSurplusSeries",
];

/// Fahrt als JSON (die Rückgabe von `deriveEvMinMax` enthält die Original-Objekte).
struct JsonTrip(Value);

impl TripLike for JsonTrip {
    fn dep_ms(&self) -> f64 {
        to_number(self.0.get("depMs"))
    }
    fn ret_ms(&self) -> f64 {
        to_number(self.0.get("retMs"))
    }
    fn trip_pct(&self) -> f64 {
        to_number(self.0.get("tripPct"))
    }
    fn min_pct(&self) -> f64 {
        to_number(self.0.get("minPct"))
    }
    fn is_current(&self) -> bool {
        self.0.get("src").and_then(Value::as_str) == Some("current")
    }
}

/// Feld eines Arguments (roh, mit Markierungen).
fn field<'a>(v: &'a Vector, i: usize, k: &str) -> Option<&'a Value> {
    v.args.get(i).and_then(|a| a.get(k)).filter(|x| !dvhub_vectors::is_undefined(x))
}

/// `Number(x)` eines Felds; fehlend → Vorgabe.
fn num_or(v: &Vector, i: usize, k: &str, dflt: f64) -> f64 {
    field(v, i, k).map_or(dflt, |x| to_number(Some(x)))
}

fn trips_of(x: Option<&Value>) -> Result<Vec<JsonTrip>, String> {
    match x.map(plain).transpose()?.flatten() {
        Some(Value::Array(a)) => Ok(a.into_iter().map(JsonTrip).collect()),
        _ => Ok(Vec::new()),
    }
}

fn series(x: Option<&Value>) -> Result<Vec<f64>, String> {
    match x.map(plain).transpose()?.flatten() {
        Some(Value::Array(a)) => Ok(a.iter().map(|e| to_number(Some(e))).collect()),
        None => Ok(Vec::new()),
        Some(o) => Err(format!("Reihe {o} nicht vorgesehen")),
    }
}

/// `{"$map": [[k, v], …]}` → Paare.
fn map_entries(x: Option<&Value>) -> Result<Vec<(f64, Option<f64>)>, String> {
    let Some(x) = x else { return Ok(Vec::new()) };
    match tag(x) {
        Some(("$map", Value::Array(list))) => list
            .iter()
            .map(|kv| {
                let k = kv.get(0).and_then(Value::as_f64).ok_or("Map-Schlüssel keine Zahl")?;
                Ok((k, kv.get(1).and_then(Value::as_f64)))
            })
            .collect(),
        _ => Err(format!("{x} ist keine Map")),
    }
}

fn bytes(v: &[f64]) -> Value {
    json!({"$bytes": v.iter().flat_map(|x| x.to_le_bytes()).map(|b| format!("{b:02x}")).collect::<String>(), "type": "Float64Array"})
}

fn cost_input<'a>(v: &Vector, trips: &'a [JsonTrip], imp: &'a [f64], fit: &'a [f64], sur: &'a [f64]) -> CostInput<'a, JsonTrip> {
    CostInput {
        base_ms: num_or(v, 0, "baseMs", f64::NAN),
        slot_ms: num_or(v, 0, "slotMs", SLOT_MS),
        import_ct: imp,
        feed_in_ct: fit,
        surplus_wh: sur,
        e_ms: num_or(v, 0, "eMs", f64::NAN),
        top_pct: num_or(v, 0, "topPct", f64::NAN),
        trips,
        capacity_wh: num_or(v, 0, "capacityWh", f64::NAN),
        eta: num_or(v, 0, "eta", EV_CHARGE_EFFICIENCY),
        charge_w: num_or(v, 0, "chargeW", f64::NAN),
        window_days: num_or(v, 0, "windowDays", EV_PLAN_LOOKAHEAD_DAYS),
        window_end_ms: field(v, 0, "windowEndMs").and_then(Value::as_f64),
    }
}

fn zone_ok(v: &Vector, x: Option<&Value>) -> Result<(), String> {
    match x {
        None => Ok(()),
        Some(Value::String(z)) if z == "Europe/Berlin" => Ok(()),
        Some(z) if dvhub_vectors::is_undefined(z) => Ok(()),
        Some(z) => Err(format!("{}: Zeitzone {z} – nur Europe/Berlin", who(v))),
    }
}

fn info_json(i: &dvhub_control::ev_minmax::CostInfo) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("eMs".into(), num(i.e_ms));
    m.insert("nTrips".into(), json!(i.n_trips));
    m.insert("impMaxCt".into(), num(i.imp_max_ct));
    m.insert("dpCap".into(), num(i.dp_cap));
    m
}

fn rust(v: &Vector) -> Result<Value, String> {
    let a = |i: usize| v.args.get(i);
    Ok(match v.function.as_str() {
        "addLocalDays" => {
            zone_ok(v, a(2))?;
            num(add_local_days(to_number(a(0)), to_number(a(1))))
        }
        "todKey" => {
            zone_ok(v, a(1))?;
            json!(tod_key(to_number(a(0))))
        }
        "propagateMin" => {
            zone_ok(v, field(v, 1, "timeZone"))?;
            let trips = trips_of(a(0))?;
            let refs: Vec<&JsonTrip> = trips.iter().collect();
            num(propagate_min(
                &refs,
                num_or(v, 1, "chargeW", f64::NAN),
                num_or(v, 1, "eta", EV_CHARGE_EFFICIENCY),
                num_or(v, 1, "capacityWh", f64::NAN),
                num_or(v, 1, "horizonDays", PROPAGATE_HORIZON_DAYS),
            ))
        }
        "medianSurplusProfile" => {
            zone_ok(v, a(1))?;
            let entries: Vec<(f64, f64)> = match a(0).map(plain).transpose()?.flatten() {
                Some(Value::Array(l)) => l.iter().map(|e| (to_number(e.get("ms")), to_number(e.get("wh")))).collect(),
                _ => Vec::new(),
            };
            let out = median_surplus_profile(&entries);
            json!({"$map": out.into_iter().map(|(k, m)| json!([k, num(m)])).collect::<Vec<_>>()})
        }
        "futureCostCurve" => {
            zone_ok(v, field(v, 0, "timeZone"))?;
            let trips = trips_of(field(v, 0, "trips"))?;
            let (imp, fit, sur) = (series(field(v, 0, "importCt"))?, series(field(v, 0, "feedInCt"))?, series(field(v, 0, "surplusWh"))?);
            let c = future_cost_curve(&cost_input(v, &trips, &imp, &fit, &sur));
            json!({"grid": bytes(&c.grid), "cost": bytes(&c.cost), "info": info_json(&c.info)})
        }
        "valueSteps" => {
            zone_ok(v, field(v, 0, "timeZone"))?;
            let trips = trips_of(field(v, 0, "trips"))?;
            let (imp, fit, sur) = (series(field(v, 0, "importCt"))?, series(field(v, 0, "feedInCt"))?, series(field(v, 0, "surplusWh"))?);
            let vi = ValueInput {
                s_e_pct: num_or(v, 0, "sEPct", f64::NAN),
                max_pct: num_or(v, 0, "maxPct", f64::NAN),
                margin_ct: num_or(v, 0, "marginCt", EV_VALUE_MARGIN_CT_DEFAULT),
                bin_pct: num_or(v, 0, "binPct", VALUE_BIN_PCT),
            };
            match value_steps(&vi, &cost_input(v, &trips, &imp, &fit, &sur)) {
                ValueSteps::MaxNotAboveMin => json!({"steps": [], "info": {"reason": "max <= min"}}),
                ValueSteps::GridTooLarge => json!({"steps": [], "info": {"reason": "grid too large"}}),
                ValueSteps::NoTripInWindow { info, s_e } => {
                    let mut m = info_json(&info);
                    m.insert("sE".into(), num(s_e));
                    m.insert("reason".into(), json!("no trip in window"));
                    json!({"steps": [], "info": m})
                }
                ValueSteps::Steps { steps, info, s_e, c_se } => {
                    let st: Vec<Value> = steps.iter().map(|(b, x)| json!([num(*b), num(*x)])).collect();
                    let mut m = info_json(&info);
                    m.insert("sE".into(), num(s_e));
                    m.insert("cSe".into(), num(c_se));
                    m.insert("steps".into(), json!(st));
                    json!({"steps": st, "info": m})
                }
            }
        }
        "deriveEvMinMax" => {
            zone_ok(v, field(v, 0, "timeZone"))?;
            let trips = trips_of(field(v, 0, "trips"))?;
            let soc = match field(v, 0, "socPct") {
                None | Some(Value::Null) => None,
                Some(x) => Some(to_number(Some(x))),
            };
            let input = DeriveInput {
                now_ms: num_or(v, 0, "nowMs", f64::NAN),
                ref_ms: field(v, 0, "refMs").and_then(Value::as_f64).unwrap_or(f64::NAN),
                trips: &trips,
                max_soc_pct: num_or(v, 0, "maxSocPct", f64::NAN),
                soc_pct: soc,
                ctrl_end_ms: num_or(v, 0, "ctrlEndMs", f64::NAN),
                propagate: field(v, 0, "propagate").is_none_or(|p| truthy(Some(p))),
                charge_w: num_or(v, 0, "chargeW", f64::NAN),
                eta: num_or(v, 0, "eta", EV_CHARGE_EFFICIENCY),
                capacity_wh: num_or(v, 0, "capacityWh", f64::NAN),
            };
            match derive_ev_min_max(&input) {
                None => Value::Null,
                Some(r) => json!({
                    "minSocPct": num(r.min_soc_pct), "minWeekPct": num(r.min_week_pct), "propagatedPct": num(r.propagated_pct),
                    "maxSocPct": num(r.max_soc_pct), "maxActive": r.max_active, "valueActive": r.value_active,
                    "initialSocPct": opt_num(r.initial_soc_pct), "deadlineMs": num(r.deadline_ms), "eMs": num(r.e_ms),
                    "future": r.future.iter().map(|t| t.0.clone()).collect::<Vec<_>>(),
                }),
            }
        }
        "buildSurplusSeries" => {
            zone_ok(v, field(v, 0, "timeZone"))?;
            let known = map_entries(field(v, 0, "knownWh"))?;
            let profile = map_entries(field(v, 0, "profile"))?;
            let n = num_or(v, 0, "n", f64::NAN);
            if !(n >= 0.0 && n.fract() == 0.0) {
                return Err(format!("n = {n} nicht vorgesehen"));
            }
            let out = build_surplus_series(
                num_or(v, 0, "baseMs", f64::NAN),
                num_or(v, 0, "slotMs", SLOT_MS),
                n as usize,
                |ms| known.iter().find(|(k, _)| *k == ms).and_then(|(_, w)| *w),
                |key| profile.iter().find(|(k, _)| *k == f64::from(key)).and_then(|(_, w)| *w),
            );
            Value::Array(out.into_iter().map(num).collect())
        }
        f => return Err(format!("unbekannter Export {f}")),
    })
}

fn vectors() -> Vec<Vector> {
    load(MODUL).expect("Vektoren").into_iter().filter(Vector::replayable).collect()
}

#[test]
fn e_auto_min_max_wie_node() {
    let mut fehler = Vec::new();
    let mut je_fn = std::collections::BTreeMap::<String, usize>::new();
    for v in vectors() {
        let want = v.returns().unwrap_or_else(|| panic!("{}: Node warf", who(&v)));
        match rust(&v) {
            Ok(got) if same(&got, want) => *je_fn.entry(v.function.clone()).or_default() += 1,
            Ok(got) => fehler.push(format!("{}: {}", who(&v), diff(&got, want).unwrap_or_default().chars().take(300).collect::<String>())),
            Err(e) => fehler.push(format!("{}: {e}", who(&v))),
        }
    }
    eprintln!("{MODUL}: gleich je Export {je_fn:?}");
    assert!(
        fehler.is_empty(),
        "Rust weicht von Node ab ({}):\n{}",
        fehler.len(),
        fehler.iter().take(15).cloned().collect::<Vec<_>>().join("\n")
    );
    assert_eq!(je_fn.len(), EXPORTE.len(), "jeder Export verglichen");
}

/// V-REST1 P1: riesige Kapazität (1e21 Wh bei 5 kW) darf die Wertberechnung nicht hängen lassen.
#[test]
fn riesige_kapazitaet_haengt_nicht() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let trips: Vec<JsonTrip> = Vec::new();
        let vi = ValueInput { s_e_pct: 40.0, max_pct: 100.0, margin_ct: 2.0, bin_pct: VALUE_BIN_PCT };
        let cost = CostInput {
            base_ms: 0.0,
            slot_ms: SLOT_MS,
            import_ct: &[],
            feed_in_ct: &[],
            surplus_wh: &[],
            e_ms: 0.0,
            top_pct: 0.0,
            trips: &trips,
            capacity_wh: 1e21,
            eta: EV_CHARGE_EFFICIENCY,
            charge_w: 5000.0,
            window_days: EV_PLAN_LOOKAHEAD_DAYS,
            window_end_ms: None,
        };
        let _ = tx.send(value_steps(&vi, &cost));
    });
    let r = rx.recv_timeout(std::time::Duration::from_secs(20)).expect("Wertberechnung hängt");
    assert_eq!(r, ValueSteps::GridTooLarge);
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    for v in vectors() {
        let got = rust(&v).expect("unverfälscht");
        let want = v.returns().expect("Ergebnis");
        let falsch = match want {
            Value::Null => json!(0),
            Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
            Value::Array(a) if a.is_empty() => json!([1]),
            Value::Array(a) => Value::Array(a[1..].to_vec()),
            Value::Object(m) if m.contains_key("$map") => json!({"$map": [[999, 1]]}),
            Value::Object(m) => {
                // ein Bit der DP-Kurve bzw. ein Wert verfälschen
                let mut m = m.clone();
                if let Some(Value::Object(c)) = m.get_mut("cost")
                    && let Some(Value::String(h)) = c.get_mut("$bytes")
                {
                    let first = if h.starts_with('0') { '1' } else { '0' };
                    h.replace_range(0..1, &first.to_string());
                } else if m.contains_key("steps") {
                    m.insert("steps".into(), json!([[1, 1]]));
                } else {
                    let x = m.get("minSocPct").and_then(Value::as_f64).unwrap_or(0.0);
                    m.insert("minSocPct".into(), json!(x + 1.0));
                }
                Value::Object(m)
            }
            other => panic!("{}: unerwartete Form {other}", who(&v)),
        };
        assert!(!same(&got, &falsch), "{}: verfälschter Vektor bliebe grün", who(&v));
        n += 1;
    }
    assert!(n >= 200, "{n}");
}

#[test]
fn jeder_export_hat_gegenstueck() {
    let pin = dvhub_vectors::Pin::read().expect("PIN.txt");
    for f in &pin.modul(MODUL).expect("Modul").fns {
        assert!(EXPORTE.contains(&f.name.as_str()), "neuer Export {} – Rust nachziehen", f.name);
    }
}
