//! Vergleich eines Poller-Zustands mit einem Node-Takt (`poll-cycles.mjs`, `pacing-poll.mjs`): Zähler (ok, Phasen,
//! gesamt, raw, Fehler, Fehlerzähler, Quelle), dvRegs, alle gelesenen Werte bitgenau, Frische-Stempel, Lesefehler (Text),
//! `unknownFields`, abgeleitete Größen, Kennungsprobe (`identityProbe`, E10, falls im Schnappschuss).
#![allow(dead_code)]

use dvhub_drivers::poller::{Poller, RegisterSource};
use dvhub_types::Clock;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn num_eq(want: &Value, got: Option<f64>) -> bool {
    match (want, got) {
        (Value::Null, None) => true,
        (Value::String(s), Some(g)) if s == "NaN" => g.is_nan(),
        (Value::Number(n), Some(g)) => n.as_f64().is_some_and(|w| w.to_bits() == g.to_bits() || (w == 0.0 && g == 0.0)),
        _ => false,
    }
}

/// JSON-Gleichheit mit Zahlen nach Wert (Rust 502.0 = Node 502) und fehlendem Schlüssel = null.
pub fn json_same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::Object(x), Value::Object(y)) => {
            x.iter().all(|(k, v)| json_same(v, y.get(k).unwrap_or(&Value::Null))) && y.iter().all(|(k, v)| x.contains_key(k) || v.is_null())
        }
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_same(p, q)),
        _ => a == b,
    }
}

pub fn ts_map(v: &Value) -> BTreeMap<String, i64> {
    v.as_object().map(|o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_i64()?))).collect()).unwrap_or_default()
}

pub fn str_map(v: &Value) -> BTreeMap<String, String> {
    v.as_object().map(|o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_str()?.to_string()))).collect()).unwrap_or_default()
}

/// Zustand nach einem Takt gegen den Node-Schnappschuss `c` (Felder `meter`, `dvRegs`, `victron`).
pub fn compare_state<S: RegisterSource, C: Clock + Clone + 'static>(tag: &str, c: &Value, p: &Poller<S, C>) -> Vec<String> {
    let mut diffs = Vec::new();
    let m = &c["meter"];
    let mut md = Vec::new();
    if m["ok"].as_bool() != Some(p.meter.ok) {
        md.push(format!("ok {} / {}", m["ok"], p.meter.ok));
    }
    for (k, g) in [
        ("grid_l1_w", p.meter.grid_l1_w),
        ("grid_l2_w", p.meter.grid_l2_w),
        ("grid_l3_w", p.meter.grid_l3_w),
        ("grid_total_w", p.meter.grid_total_w),
    ] {
        if !num_eq(&m[k], g) {
            md.push(format!("{k} {} / {g:?}", m[k]));
        }
    }
    if m["error"].as_str() != p.meter.error.as_deref() {
        md.push(format!("error {} / {:?}", m["error"], p.meter.error));
    }
    if m["consecutiveErrors"].as_u64() != Some(u64::from(p.meter.consecutive_errors)) {
        md.push(format!("consecutiveErrors {} / {}", m["consecutiveErrors"], p.meter.consecutive_errors));
    }
    if m["source"].as_str() != p.meter.source.as_deref() {
        md.push(format!("source {} / {:?}", m["source"], p.meter.source));
    }
    let raw_ok =
        m["raw"].as_array().is_some_and(|a| a.len() == p.meter.raw.len() && a.iter().zip(&p.meter.raw).all(|(w, g)| num_eq(w, *g)));
    if !raw_ok {
        md.push(format!("raw {} / {:?}", m["raw"], p.meter.raw));
    }
    if !md.is_empty() {
        diffs.push(format!("{tag}: Zähler {}", md.join(", ")));
    }
    let dv: Vec<u64> = c["dvRegs"].as_array().expect("dv").iter().map(|x| x.as_u64().unwrap_or(0)).collect();
    if dv != p.dv_regs.iter().map(|x| u64::from(*x)).collect::<Vec<_>>() {
        diffs.push(format!("{tag}: dvRegs {dv:?} / {:?}", p.dv_regs));
    }
    let v = &c["victron"];
    for (k, w) in v["values"].as_object().expect("values") {
        let g = p.victron.values.get(k).copied().flatten();
        if !num_eq(w, g) {
            diffs.push(format!("{tag}: Wert {k} node {w} / rust {g:?}"));
        }
    }
    for k in p.victron.values.keys() {
        if !v["values"].as_object().expect("values").contains_key(k) && p.victron.values.get(k).copied().flatten().is_some() {
            diffs.push(format!("{tag}: Wert {k} nur in Rust"));
        }
    }
    // Bewusst anders als in den Vektoren: Eine Hauslast aus PV und Netz trägt nach einem PV-Lesefehler dessen Alter.
    let mut stamps = p.victron.field_updated_at.clone();
    if p.victron.errors.contains_key("pvPowerW") && !ts_map(&v["fieldUpdatedAt"]).contains_key("selfConsumptionW") {
        stamps.remove("selfConsumptionW");
    }
    if ts_map(&v["fieldUpdatedAt"]) != stamps {
        diffs.push(format!("{tag}: fieldUpdatedAt\n  node {:?}\n  rust {:?}", ts_map(&v["fieldUpdatedAt"]), p.victron.field_updated_at));
    }
    if str_map(&v["errors"]) != p.victron.errors {
        diffs.push(format!("{tag}: errors\n  node {:?}\n  rust {:?}", str_map(&v["errors"]), p.victron.errors));
    }
    let uf: Vec<String> = v["unknownFields"].as_array().expect("uf").iter().filter_map(|x| x.as_str().map(String::from)).collect();
    if uf != p.victron.unknown_fields {
        diffs.push(format!("{tag}: unknownFields {uf:?} / {:?}", p.victron.unknown_fields));
    }
    if let Some(want) = v.get("sungrow") {
        // Sungrow: Erkennung/Info/Grenzen, Betriebszustand, System-Summen beider WR, Anzeige des zweiten WR, Netzspannung.
        let all = serde_json::to_value(&p.victron).expect("json");
        let got: serde_json::Map<String, Value> = want
            .as_object()
            .map(|o| o.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .chain(
                [
                    "device",
                    "runningState",
                    "runningStateText",
                    "emergencyCharge",
                    "sungrowMasterBatteryW",
                    "sungrowMasterPvW",
                    "sungrowMasterSocPct",
                    "socFloorPct",
                    "sungrowMasterLoadW",
                    "sungrowSystemPvW",
                    "sungrowSystemBatteryW",
                    "sungrowSystemLoadW",
                    "sungrowSecond",
                    "gridVoltage",
                ]
                .map(String::from),
            )
            .map(|k| {
                let x = all.get(&k).cloned().unwrap_or(Value::Null);
                (k, x)
            })
            .collect();
        let got = Value::Object(got);
        if !json_same(want, &got) {
            diffs.push(format!("{tag}: sungrow\n  node {want}\n  rust {got}"));
        }
    }
    // 84694cce: Kennungsregister-Erkennung (andere Hersteller) und MPPT-Reihen aus Model 160.
    for (k, got) in
        [("device", serde_json::to_value(&p.victron.device).expect("json")), ("mppt", serde_json::to_value(&p.victron.mppt).expect("json"))]
    {
        if let Some(want) = v.get(k)
            && !json_same(want, &got)
        {
            diffs.push(format!("{tag}: {k}\n  node {want}\n  rust {got}"));
        }
    }
    if let Some(want) = v.get("identityProbe") {
        let got = serde_json::to_value(&p.victron.identity_probe).expect("json");
        if *want != got {
            diffs.push(format!("{tag}: identityProbe\n  node {want}\n  rust {got}"));
        }
    }
    let dvd = &v["derived"];
    let vs = &p.victron;
    for (k, g) in [
        ("pvAcW", vs.pv_ac_w),
        ("pvTotalW", vs.pv_total_w),
        ("gridImportW", vs.grid_import_w),
        ("gridExportW", vs.grid_export_w),
        ("batteryChargeW", vs.battery_charge_w),
        ("batteryDischargeW", vs.battery_discharge_w),
        ("solarDirectUseW", vs.solar_direct_use_w),
        ("solarToBatteryW", vs.solar_to_battery_w),
        ("solarToGridW", vs.solar_to_grid_w),
        ("gridDirectUseW", vs.grid_direct_use_w),
        ("gridToBatteryW", vs.grid_to_battery_w),
        ("batteryDirectUseW", vs.battery_direct_use_w),
        ("batteryToGridW", vs.battery_to_grid_w),
    ] {
        if !num_eq(&dvd[k], Some(g)) {
            diffs.push(format!("{tag}: {k} node {} / rust {g}", dvd[k]));
        }
    }
    if dvd["selfConsumptionDerived"].as_bool().unwrap_or(false) != vs.self_consumption_derived {
        diffs.push(format!("{tag}: selfConsumptionDerived {} / {}", dvd["selfConsumptionDerived"], vs.self_consumption_derived));
    }
    diffs
}
