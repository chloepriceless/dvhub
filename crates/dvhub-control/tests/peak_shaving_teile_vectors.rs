//! Abspieltest: Viertelstunden-Budget (`services/peak-shaving/budget.js`), Leistungsentgelt (`billing.js`) und die
//! reinen Teile der eingebauten Funktion (`builtin.js`) von Node @84694cce gegen `dvhub_control::peak_shaving::{budget,
//! billing, builtin}`.
//!
//! `observeBudget` verändert seinen Zustand (`argsAfter`): verglichen wird der getypte Zustand danach (er ist zugleich das
//! Ergebnis), und dass die Beobachtung unverändert blieb. Zustände und Tarife liest der Test streng in die Rust-Typen ein
//! und prüft, dass sie verlustfrei zurück in die Node-Form gehen. Von `builtin.js` zeichnet der Hook nur `encodeLimit` auf
//! (der Dienst `createBuiltinPeakShaving` schreibt Register); `decodeWords`/`desiredMode` prüfen Handtests unten.

mod common;

use common::{arg, num, opt_num, who};
use dvhub_config::js::to_number;
use dvhub_control::import_limit::finite_value;
use dvhub_control::peak_shaving::BudgetBattery;
use dvhub_control::peak_shaving::billing::{Prices, Tariff, TariffModel, compute_year_billing, resolve_tariff, tier_for, year_charge};
use dvhub_control::peak_shaving::budget::{
    BudgetInput, BudgetState, Uncertain, create_budget_state, decide_budget, observe_budget, quarter_hour_slot,
};
use dvhub_control::peak_shaving::builtin::{decode_words, desired_mode, encode_limit};
use dvhub_vectors::{Outcome, Pin, Vector, as_f64, diff, load, same};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

const BUDGET: &str = "services/peak-shaving/budget.js";
const BILLING: &str = "services/peak-shaving/billing.js";
const BUILTIN: &str = "services/peak-shaving/builtin.js";
const MODULE: [(&str, &[&str]); 3] = [
    (BUDGET, &["quarterHourSlot", "createBudgetState", "observeBudget", "decideBudget"]),
    (BILLING, &["resolveTariff", "tierFor", "yearCharge", "computeYearBilling"]),
    (BUILTIN, &["encodeLimit"]),
];

// --- Node-Form ↔ Rust-Typen ---------------------------------------------------------------------------------------------

fn obj<'a>(v: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    v.as_object().ok_or_else(|| format!("{what}: kein Objekt: {v}"))
}

fn key<'a>(o: &'a Map<String, Value>, k: &str, what: &str) -> Result<&'a Value, String> {
    o.get(k).ok_or_else(|| format!("{what}.{k} fehlt"))
}

fn opt_number(o: &Map<String, Value>, k: &str, what: &str) -> Result<Option<f64>, String> {
    match key(o, k, what)? {
        Value::Null => Ok(None),
        x => as_f64(x).map(Some).ok_or_else(|| format!("{what}.{k} weder Zahl noch null")),
    }
}

fn number(o: &Map<String, Value>, k: &str, what: &str) -> Result<f64, String> {
    as_f64(key(o, k, what)?).ok_or_else(|| format!("{what}.{k} keine Zahl"))
}

fn rund<T>(v: &Value, of: fn(&Value) -> Result<T, String>, back: fn(&T) -> Value) -> Result<T, String> {
    let t = of(v)?;
    let r = back(&t);
    if !same(&r, v) {
        return Err(format!("Rust-Typ nicht verlustfrei: {}", diff(&r, v).unwrap_or_default()));
    }
    Ok(t)
}

fn state_of(v: &Value) -> Result<BudgetState, String> {
    let w = "st";
    let o = obj(v, w)?;
    Ok(BudgetState {
        slot_start_ms: opt_number(o, "slotStartMs", w)?,
        slot_end_ms: opt_number(o, "slotEndMs", w)?,
        used_ws: number(o, "usedWs", w)?,
        gap_ms: number(o, "gapMs", w)?,
        last_mono: opt_number(o, "lastMono", w)?,
        last_wall: opt_number(o, "lastWall", w)?,
        last_w: opt_number(o, "lastW", w)?,
        uncertain: match key(o, "uncertain", w)? {
            Value::Null => None,
            Value::String(s) => Some(Uncertain::from_name(s).ok_or_else(|| format!("st.uncertain unbekannt: {s}"))?),
            x => return Err(format!("st.uncertain: {x}")),
        },
        samples: number(o, "samples", w)?,
    })
}

fn state_json(s: &BudgetState) -> Value {
    json!({
        "slotStartMs": opt_num(s.slot_start_ms), "slotEndMs": opt_num(s.slot_end_ms), "usedWs": num(s.used_ws),
        "gapMs": num(s.gap_ms), "lastMono": opt_num(s.last_mono), "lastWall": opt_num(s.last_wall), "lastW": opt_num(s.last_w),
        "uncertain": s.uncertain.map(Uncertain::as_str), "samples": num(s.samples),
    })
}

fn battery_of(v: &Value) -> Result<BudgetBattery, String> {
    let w = "battery";
    let o = obj(v, w)?;
    Ok(BudgetBattery {
        soc_ok: key(o, "socOk", w)? == &Value::Bool(true),
        soc_reason: match key(o, "socReason", w)? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            x => return Err(format!("battery.socReason: {x}")),
        },
        soc: opt_number(o, "soc", w)?,
        floor_pct: number(o, "floorPct", w)?,
        discharge_w: opt_number(o, "dischargeW", w)?,
        max_discharge_w: opt_number(o, "maxDischargeW", w)?,
        capacity_wh: opt_number(o, "capacityWh", w)?,
    })
}

fn battery_json(b: &BudgetBattery) -> Value {
    json!({
        "socOk": b.soc_ok, "socReason": b.soc_reason, "soc": opt_num(b.soc), "floorPct": num(b.floor_pct),
        "dischargeW": opt_num(b.discharge_w), "maxDischargeW": opt_num(b.max_discharge_w), "capacityWh": opt_num(b.capacity_wh),
    })
}

const MISSING: [&str; 6] =
    ["lpLowEurPerKwYear", "apLowCtPerKwh", "lpHighEurPerKwYear", "apHighCtPerKwh", "lpMonthEurPerKwMonth", "apMonthCtPerKwh"];

fn tariff_of(v: &Value) -> Result<Tariff, String> {
    let w = "tariff";
    let o = obj(v, w)?;
    let pair = |k: &str, lp: &str| -> Result<Prices, String> {
        let p = obj(key(o, k, w)?, k)?;
        Ok(Prices { lp: opt_number(p, lp, k)?, ap_ct_per_kwh: opt_number(p, "apCtPerKwh", k)? })
    };
    Ok(Tariff {
        model: match key(o, "model", w)?.as_str() {
            Some("year") => TariffModel::Year,
            Some("month") => TariffModel::Month,
            m => return Err(format!("tariff.model: {m:?}")),
        },
        low: pair("low", "lpEurPerKwYear")?,
        high: pair("high", "lpEurPerKwYear")?,
        month: pair("month", "lpEurPerKwMonth")?,
        complete: key(o, "complete", w)?.as_bool().ok_or("tariff.complete")?,
        missing: key(o, "missing", w)?
            .as_array()
            .ok_or("tariff.missing")?
            .iter()
            .map(|m| MISSING.iter().copied().find(|k| Some(*k) == m.as_str()).ok_or_else(|| format!("tariff.missing: {m}")))
            .collect::<Result<_, _>>()?,
    })
}

fn berlin(v: &Vector, i: usize) -> Result<(), String> {
    match arg(v, i)? {
        None => Ok(()),
        Some(Value::String(z)) if z == "Europe/Berlin" => Ok(()),
        Some(z) => Err(format!("Zeitzone {z} – Rust kennt nur Europe/Berlin (P5-3)")),
    }
}

// --- Abspielen -----------------------------------------------------------------------------------------------------------

/// Ergebnis und (nur `observeBudget`) Argumente danach.
fn rust(v: &Vector) -> Result<(Value, Option<Vec<Value>>), String> {
    if !v.ext.is_empty() {
        return Err("unerwarteter Eingang von außen (Uhr/Rückruf)".into());
    }
    let got = match v.function.as_str() {
        "quarterHourSlot" => {
            berlin(v, 1)?;
            let s = quarter_hour_slot(to_number(arg(v, 0)?.as_ref())).ok_or("ungültige Zeit (Node würfe RangeError)")?;
            json!({"startMs": num(s.start_ms), "endMs": num(s.end_ms)})
        }
        "createBudgetState" => state_json(&create_budget_state()),
        "observeBudget" => {
            let mut st = rund(&arg(v, 0)?.ok_or("st fehlt")?, state_of, state_json)?;
            let o = arg(v, 1)?.ok_or("Beobachtung fehlt")?;
            let tz = o.get("timeZone").cloned();
            if tz.as_ref().is_some_and(|z| z != "Europe/Berlin") {
                return Err(format!("Zeitzone {tz:?} – nur Europe/Berlin (P5-3)"));
            }
            observe_budget(
                &mut st,
                to_number(o.get("wallMs")),
                to_number(o.get("monoMs")),
                finite_value(o.get("importW")),
                to_number(o.get("limitW")),
            )
            .ok_or("ungültige Zeit")?;
            let after = state_json(&st);
            return Ok((after.clone(), Some(vec![after, v.args[1].clone()])));
        }
        "decideBudget" => {
            let st = rund(&arg(v, 0)?.ok_or("st fehlt")?, state_of, state_json)?;
            let o = arg(v, 1)?.ok_or("Eingang fehlt")?;
            let battery = rund(o.get("battery").ok_or("battery fehlt")?, battery_of, battery_json)?;
            let d = decide_budget(
                &st,
                &BudgetInput {
                    enabled: o.get("enabled") == Some(&Value::Bool(true)),
                    wall_ms: to_number(o.get("wallMs")),
                    limit_w: to_number(o.get("limitW")),
                    margin_w: to_number(o.get("marginW")),
                    target_w: to_number(o.get("targetW")),
                    import_w: finite_value(o.get("importW")),
                    battery: &battery,
                },
            );
            json!({
                "budgetWh": num(d.budget_wh), "usedWh": num(d.used_wh), "remainingS": opt_num(d.remaining_s),
                "gapS": num(d.gap_s), "slotStartMs": opt_num(d.slot_start_ms), "mode": d.mode.as_str(), "reason": d.reason,
                "targetW": num(d.target_w), "allowedW": opt_num(d.allowed_w), "intervening": d.intervening,
            })
        }
        "resolveTariff" => resolve_tariff(arg(v, 0)?.as_ref()).to_json(),
        "tierFor" => {
            let h = match arg(v, 0)? {
                None | Some(Value::Null) => None,
                Some(x) => Some(as_f64(&x).ok_or("tierFor: keine Zahl")?),
            };
            json!(tier_for(h).as_str())
        }
        "yearCharge" => {
            let o = arg(v, 0)?.ok_or("Eingang fehlt")?;
            let tariff = rund(o.get("tariff").ok_or("tariff fehlt")?, tariff_of, Tariff::to_json)?;
            let u = match o.get("usageHoursForTier") {
                None | Some(Value::Null) => None,
                Some(x) => Some(as_f64(x).ok_or("usageHoursForTier keine Zahl")?),
            };
            let e = dvhub_control::peak_shaving::billing::non_neg(o.get("energyKwh"));
            let p = dvhub_control::peak_shaving::billing::non_neg(o.get("peakW"));
            year_charge(e, p, &tariff, u).map_or(Value::Null, |c| c.to_json())
        }
        "computeYearBilling" => {
            let o = arg(v, 0)?.ok_or("Eingang fehlt")?;
            let tariff = rund(o.get("tariff").ok_or("tariff fehlt")?, tariff_of, Tariff::to_json)?;
            let months = o.get("months").and_then(Value::as_array).cloned().ok_or("months fehlt (Vorgabe [] nicht aufgezeichnet)")?;
            let p = o.get("period").ok_or("period fehlt")?;
            let now = o.get("nowMs").ok_or("nowMs fehlt (Uhr nicht aufgezeichnet)")?;
            compute_year_billing(&months, &tariff, to_number(p.get("startMs")), to_number(p.get("endMs")), to_number(Some(now)))
        }
        "encodeLimit" => {
            let e = encode_limit(&arg(v, 0)?.ok_or("spec fehlt")?, to_number(arg(v, 1)?.as_ref()));
            json!({"raw": num(e.raw), "words": e.words.iter().map(|w| num(*w)).collect::<Vec<_>>()})
        }
        f => return Err(format!("unbekannter Export {f}")),
    };
    Ok((got, None))
}

fn check(v: &Vector, want: &Value, want_after: Option<&[Value]>) -> Result<(), String> {
    let (got, after) = rust(v)?;
    if !same(&got, want) {
        return Err(diff(&got, want).unwrap_or_default());
    }
    match (after, want_after) {
        (Some(a), Some(w)) => {
            if a.len() != w.len() || !a.iter().zip(w).all(|(x, y)| same(x, y)) {
                return Err(format!("Argumente danach: {}", a.iter().zip(w).find_map(|(x, y)| diff(x, y)).unwrap_or_default()));
            }
        }
        // `observeBudget` verändert immer `st` (mindestens `samples`).
        (Some(_), None) => return Err("Node veränderte die Argumente nicht, Rust schon".into()),
        (None, Some(_)) => return Err("Node veränderte Argumente, Rust-Gegenstück nicht".into()),
        (None, None) => {}
    }
    Ok(())
}

#[test]
fn teile_wie_node() {
    let pin = Pin::read().expect("PIN.txt");
    for (modul, exporte) in MODULE {
        let alle = load(modul).expect("Vektoren");
        let gesamt = alle.len();
        let mut fehler = Vec::new();
        let mut je_fn = BTreeMap::<String, usize>::new();
        for v in alle.iter().filter(|v| v.replayable()) {
            let Outcome::Returns(want) = &v.outcome else {
                fehler.push(format!("{}: Node warf – Rust hat dafür kein Gegenstück", who(v)));
                continue;
            };
            match check(v, want, v.args_after.as_deref()) {
                Ok(()) => *je_fn.entry(v.function.clone()).or_default() += 1,
                Err(e) => fehler.push(format!("{}: {e}", who(v))),
            }
        }
        eprintln!("{modul}: {gesamt} Vektoren, gleich je Export {je_fn:?}");
        assert!(
            fehler.is_empty(),
            "{modul}: Rust weicht von Node ab ({}):\n{}",
            fehler.len(),
            fehler.iter().take(15).cloned().collect::<Vec<_>>().join("\n")
        );
        assert_eq!(je_fn.len(), exporte.len(), "{modul}: jeder Export verglichen");
        let m = pin.modul(modul).expect("Modul in der PIN");
        for f in &m.fns {
            assert!(exporte.contains(&f.name.as_str()), "{modul}: neuer Export {} – Rust nachziehen", f.name);
            assert_eq!(je_fn.get(&f.name).copied().unwrap_or(0), f.rein, "{}: gleich ≠ rein laut PIN", f.name);
            assert_eq!(f.unrein, 0, "{}: unreine Vektoren", f.name);
        }
        assert_eq!(je_fn.values().sum::<usize>(), gesamt, "{modul}: nichts übersprungen");
    }
}

/// Eine Abweichung je Stelle: Zahlen +1, Texte verlängert, Wahrheitswerte gedreht, `null` → 1, Listen gekürzt.
fn verfaelscht(w: &Value) -> Value {
    match w {
        Value::Null => json!(1),
        Value::Bool(b) => json!(!b),
        Value::Number(x) => json!(x.as_f64().unwrap_or(0.0) + 1.0),
        Value::String(s) => json!(format!("{s}x")),
        Value::Array(a) if a.is_empty() => json!([1]),
        Value::Array(a) => json!(a.iter().skip(1).cloned().collect::<Vec<_>>()),
        Value::Object(_) if as_f64(w).is_some() => json!(0.5),
        Value::Object(m) => {
            let mut m = m.clone();
            if let Some((k, x)) = m.iter().next().map(|(k, x)| (k.clone(), x.clone())) {
                m.insert(k, verfaelscht(&x));
            }
            Value::Object(m)
        }
    }
}

#[test]
fn gegenprobe_verfaelschter_vektor_wird_rot() {
    let mut n = 0;
    let mut stellen = 0;
    for (modul, _) in MODULE {
        for v in load(modul).expect("Vektoren").into_iter().filter(Vector::replayable) {
            let want = v.returns().expect("Ergebnis");
            let after = v.args_after.as_deref();
            check(&v, want, after).unwrap_or_else(|e| panic!("{}: unverfälscht rot: {e}", who(&v)));
            let varianten: Vec<Value> = match want {
                Value::Object(m) if as_f64(want).is_none() => m
                    .keys()
                    .map(|k| {
                        let mut f = m.clone();
                        f.insert(k.clone(), verfaelscht(&m[k]));
                        Value::Object(f)
                    })
                    .collect(),
                other => vec![verfaelscht(other)],
            };
            for falsch in &varianten {
                assert!(check(&v, falsch, after).is_err(), "{}: verfälschter Vektor bliebe grün ({falsch})", who(&v));
                stellen += 1;
            }
            n += 1;
        }
    }
    eprintln!("Gegenprobe {n} Vektoren, {stellen} verfälschte Stellen");
    assert_eq!(n, 626);
}

// --- Handtests: was die Vektoren nicht (sicher) treffen ------------------------------------------------------------------

#[test]
fn woerter_und_betriebsart_wie_node() {
    // decodeWords: uint16 nimmt das erste Wort (& 0xffff), uint32 nach Wortreihenfolge, zu wenig Wörter → null
    let u32be = json!({"writeType": "uint32"});
    let u32le = json!({"writeType": "uint32", "wordOrder": "le"});
    assert_eq!(decode_words(&json!({}), &[70_000.0]), Some(70_000.0 - 65_536.0));
    assert_eq!(decode_words(&json!({}), &[]), None);
    assert_eq!(decode_words(&u32be, &[1.0]), None);
    assert_eq!(decode_words(&u32be, &[1.0, 2.0]), Some(65_538.0));
    assert_eq!(decode_words(&u32le, &[1.0, 2.0]), Some(131_073.0));
    assert_eq!(decode_words(&json!({}), &[-1.0]), Some(65_535.0), "-1 & 0xffff");
    // encodeLimit uint32 rund: Wörter zurück ergeben den Rohwert
    for spec in [&u32be, &u32le] {
        let e = encode_limit(spec, 123_456.0);
        assert_eq!(decode_words(spec, &e.words), Some(e.raw));
    }
    assert_eq!(encode_limit(&json!({"max": 500}), 9_999.0).raw, 500.0, "Profil-Höchstwert");
    assert_eq!(encode_limit(&json!({}), -5.0).raw, 0.0, "nie negativ");
    assert_eq!(encode_limit(&json!({}), 1e9).raw, 65_535.0, "uint16 gedeckelt");
    // desiredMode: fester Wert vor setBits; setBits nur mit ganzzahligem Ist-Wert
    assert_eq!(desired_mode(&json!({"value": 4}), None), Some(4.0));
    assert_eq!(desired_mode(&json!({"value": 70_000, "setBits": 1}), Some(2.0)), Some(70_000.0 - 65_536.0));
    assert_eq!(desired_mode(&json!({"setBits": 8}), Some(3.0)), Some(11.0));
    assert_eq!(desired_mode(&json!({"setBits": 8}), None), None);
    assert_eq!(desired_mode(&json!({"setBits": 8}), Some(1.5)), None);
    assert_eq!(desired_mode(&json!({"value": 1.5}), Some(3.0)), None);
}

#[test]
fn budget_grenzfaelle() {
    // Neue Viertelstunde: nur der Teil nach der Grenze zählt; Uhrsprung → unsicher
    let slot = quarter_hour_slot(1_795_510_800_000.0).expect("Slot");
    let mut st = create_budget_state();
    observe_budget(&mut st, slot.start_ms - 2_000.0, 0.0, Some(5_000.0), 10_000.0).expect("ok");
    observe_budget(&mut st, slot.start_ms + 2_000.0, 4_000.0, Some(7_000.0), 10_000.0).expect("ok");
    assert_eq!((st.slot_start_ms, st.used_ws, st.gap_ms, st.samples), (Some(slot.start_ms), 14_000.0, 0.0, 1.0));
    let mut sprung = st;
    observe_budget(&mut sprung, slot.start_ms + 60_000.0, 6_000.0, Some(7_000.0), 10_000.0).expect("ok");
    assert_eq!(sprung.uncertain, Some(Uncertain::ClockJump));
    // Lücke > 10 s: mindestens die Grenze, als Lücke gezählt
    let mut l = st;
    observe_budget(&mut l, slot.start_ms + 22_000.0, 24_000.0, Some(1_000.0), 10_000.0).expect("ok");
    assert_eq!((l.used_ws, l.gap_ms), (14_000.0 + 200_000.0, 20_000.0));
}
