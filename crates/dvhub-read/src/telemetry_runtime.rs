//! Live-Telemetrie je Poll-Takt: `telemetry-runtime.js` @ 84694cce (`buildLiveTelemetrySamples`, `liveSnapshotStale`,
//! `acPvTotalW`). Eingabe sind Zähler und Wechselrichter in Node-Gestalt (`state.meter`, `state.victron` als JSON), die
//! monotonen Marken (A24/A26) kommen getrennt über [`MonoView`] – ohne Marken misst die Wanduhr wie in Node.

use dvhub_config::js::{to_number, truthy};
use dvhub_types::telemetry::{LiveSample, SampleSource};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Instant;

const LIVE_ENERGY_FIELDS: [&str; 9] =
    ["batteryPowerW", "pvPowerW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W", "selfConsumptionW"];
const OPTIONAL_AC_PV_FIELDS: [&str; 6] = ["acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"];
/// `LIVE_FIELD_MAX_AGE_MS`: ein Messfeld, dessen letzte Lesung bzw. Empfang länger zurückliegt, gilt als alt.
pub const LIVE_FIELD_MAX_AGE_MS: f64 = 90_000.0;

/// Monotone Marken (unsichtbar in Node, `monoStampOf`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MonoView<'a> {
    pub meter_updated: Option<Instant>,
    pub meter_source: Option<Instant>,
    pub field_updated: Option<&'a BTreeMap<String, Instant>>,
    pub field_source: Option<&'a BTreeMap<String, Instant>>,
}

/// `Date.parse` für die Form, die DVhub selbst erzeugt (`toISOString`: `YYYY-MM-DDTHH:MM:SS(.sss)Z`); sonst `None`
/// (Node: NaN). Abweichung P05-3: andere von `Date.parse` akzeptierte Formen gelten hier als ungültig.
pub fn parse_iso_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20 || *b.last()? != b'Z' || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r).filter(|x| x.bytes().all(|c| c.is_ascii_digit())).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, d, h, mi, se) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let frac = &s[19..s.len() - 1];
    let ms = match frac {
        "" => 0,
        f if f.len() >= 2 && f.starts_with('.') && f[1..].bytes().all(|c| c.is_ascii_digit()) => {
            let digits = &f[1..];
            let three: String = digits.chars().chain("000".chars()).take(3).collect();
            three.parse::<i64>().ok()?
        }
        _ => return None,
    };
    if !(1..=12).contains(&mo) || d < 1 || d > i64::from(dvhub_types::tz::days_in_month(y, mo as u32)) || h > 24 || mi > 59 || se > 59 {
        return None;
    }
    if h == 24 && (mi != 0 || se != 0 || ms != 0) {
        return None;
    }
    let days = dvhub_types::tz::days_from_civil(y, mo as u32, d as u32);
    Some(((days * 24 + h) * 60 + mi) * 60_000 + se * 1000 + ms)
}

fn is_nullish(v: Option<&Value>) -> bool {
    matches!(v, None | Some(Value::Null))
}

/// `liveSnapshotStale({ ts, meter, victron })`: keine frische Messung (Zählerfehler, eingefroren, Lesefehler oder
/// geleerter Wert eines Energiefelds, Feld bzw. Empfang älter als 90 s vor `ts`).
pub fn live_snapshot_stale(ts: &str, meter: &Value, victron: &Value, mono: &MonoView<'_>) -> bool {
    // Ein Profil ohne Netzzähler (Sunny Island) hat keinen Zählerfehler.
    let absent = meter.get("error").and_then(Value::as_str) == Some(dvhub_drivers::poller::METER_ABSENT_REASON);
    if meter.get("ok") == Some(&Value::Bool(false)) && !absent {
        return true;
    }
    let frozen = |f: Option<&Value>| {
        let Some(f) = f else { return false };
        if f.get("active") != Some(&Value::Bool(true)) {
            return false;
        }
        match f.get("reasons") {
            Some(Value::Array(r)) => r.is_empty() || r.iter().any(|x| x.as_str() == Some("identical_values")),
            _ => true,
        }
    };
    if frozen(victron.get("freeze")) || frozen(victron.get("freezeSuspect")) {
        return true;
    }
    let errors = victron.get("errors");
    if LIVE_ENERGY_FIELDS
        .iter()
        .any(|f| truthy(errors.and_then(|e| e.get(*f))) && (!is_nullish(victron.get(*f)) || !OPTIONAL_AC_PV_FIELDS.contains(f)))
    {
        return true;
    }
    if let Some(Value::Array(u)) = victron.get("unknownFields")
        && LIVE_ENERGY_FIELDS.iter().any(|f| u.iter().any(|x| x.as_str() == Some(*f)))
    {
        return true;
    }
    let Some(ts_ms) = parse_iso_ms(ts) else { return false };
    let snap_mono = (to_number(meter.get("updatedAt")) == ts_ms as f64).then_some(mono.meter_updated).flatten();
    let too_old = |boxv: Option<&Value>, key: &str, marks: Option<Instant>| {
        let at = to_number(boxv.and_then(|b| b.get(key)));
        if at.is_nan() || at <= 0.0 {
            return false;
        }
        let age = match (snap_mono, marks) {
            (Some(s), Some(m)) => s.saturating_duration_since(m).as_millis() as f64 - m.saturating_duration_since(s).as_millis() as f64,
            _ => ts_ms as f64 - at,
        };
        age > LIVE_FIELD_MAX_AGE_MS
    };
    if too_old(Some(meter), "sourceAt", mono.meter_source) {
        return true;
    }
    let stamps = victron.get("fieldUpdatedAt");
    let sources = victron.get("fieldSourceAt");
    LIVE_ENERGY_FIELDS.iter().any(|f| {
        too_old(stamps, f, mono.field_updated.and_then(|m| m.get(*f)).copied())
            || too_old(sources, f, mono.field_source.and_then(|m| m.get(*f)).copied())
    })
}

fn mppt_reading_too_old(ts: &str, meter: &Value, victron: &Value, mono: &MonoView<'_>) -> bool {
    let at = to_number(victron.get("fieldUpdatedAt").and_then(|f| f.get("mppt")));
    let Some(ts_ms) = parse_iso_ms(ts) else { return false };
    if at.is_nan() || at <= 0.0 {
        return false;
    }
    let snap_mono = (to_number(meter.get("updatedAt")) == ts_ms as f64).then_some(mono.meter_updated).flatten();
    let m = mono.field_updated.and_then(|m| m.get("mppt")).copied();
    let age = match (snap_mono, m) {
        (Some(s), Some(m)) => s.saturating_duration_since(m).as_millis() as f64 - m.saturating_duration_since(s).as_millis() as f64,
        _ => ts_ms as f64 - at,
    };
    age > LIVE_FIELD_MAX_AGE_MS
}

/// `acPvTotalW(victron)`: Summe der AC-PV-Phasen beider Positionen (`toFixed(3)`), `None` ohne Wert.
pub fn ac_pv_total_w(victron: &Value) -> Option<f64> {
    let present: Vec<f64> = OPTIONAL_AC_PV_FIELDS
        .iter()
        .filter(|f| !is_nullish(victron.get(**f)))
        .map(|f| to_number(victron.get(*f)))
        .filter(|x| x.is_finite())
        .collect();
    if present.is_empty() {
        return None;
    }
    Some(dvhub_types::js::round_fixed(present.iter().sum(), 3))
}

/// Eine Telemetrie-Zeile wie Node `pushSample` (für die Speicherschicht und den Vergleich).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub series_key: String,
    pub value: f64,
    pub unit: &'static str,
    pub scope: &'static str,
    pub source: &'static str,
    pub quality: &'static str,
    pub ts: String,
    pub resolution_seconds: f64,
    pub meta: Option<Value>,
}

/// `buildLiveTelemetrySamples({ ts, resolutionSeconds, meter, victron, managed })`.
pub fn build_live_telemetry_samples(
    ts: &str,
    resolution_seconds: f64,
    meter: &Value,
    victron: &Value,
    managed_ex_w: Option<&Value>,
    mono: &MonoView<'_>,
) -> Vec<Row> {
    let stale = live_snapshot_stale(ts, meter, victron, mono);
    let res = {
        let r = resolution_seconds;
        if r == 0.0 || r.is_nan() { 1.0 } else { r }
    };
    let ts_s = if ts.is_empty() { dvhub_types::tz::iso_string(0.0).unwrap_or_default() } else { ts.to_string() };
    let mut rows = Vec::new();
    let mut push = |key: String, v: Option<&Value>, unit: &'static str| {
        if is_nullish(v) {
            return;
        }
        let num = to_number(v);
        if !num.is_finite() {
            return;
        }
        rows.push(Row {
            series_key: key,
            value: num,
            unit,
            scope: "live",
            source: "local_poll",
            quality: "raw",
            ts: ts_s.clone(),
            resolution_seconds: res,
            meta: stale.then(|| serde_json::json!({ "stale": true })),
        });
    };
    let m = |k: &str| meter.get(k);
    let v = |k: &str| victron.get(k);
    for (key, val) in
        [("grid_l1_w", m("grid_l1_w")), ("grid_l2_w", m("grid_l2_w")), ("grid_l3_w", m("grid_l3_w")), ("grid_total_w", m("grid_total_w"))]
    {
        push(key.into(), val, "W");
    }
    const PRE: [(&str, &str, &str); 11] = [
        ("grid_import_w", "gridImportW", "W"),
        ("grid_export_w", "gridExportW", "W"),
        ("battery_soc_pct", "soc", "%"),
        ("battery_power_w", "batteryPowerW", "W"),
        ("battery_charge_w", "batteryChargeW", "W"),
        ("battery_discharge_w", "batteryDischargeW", "W"),
        ("pv_dc_w", "pvPowerW", "W"),
        ("pv_ac_l1_w", "acPvL1W", "W"),
        ("pv_ac_l2_w", "acPvL2W", "W"),
        ("pv_ac_l3_w", "acPvL3W", "W"),
        ("pv_total_w", "pvTotalW", "W"),
    ];
    for (key, field, unit) in PRE {
        push(key.into(), v(field), unit);
    }
    let ac = ac_pv_total_w(victron).map(dvhub_config::js::num);
    push("pv_ac_w".into(), ac.as_ref(), "W");
    if let Some(Value::Array(list)) = v("mppt")
        && !truthy(victron.get("errors").and_then(|e| e.get("mppt")))
        && !mppt_reading_too_old(ts, meter, victron, mono)
    {
        for s in list {
            let n = to_number(s.get("n"));
            if !(n.is_finite() && n.fract() == 0.0 && n >= 1.0) {
                continue;
            }
            let n = n as i64;
            push(format!("pv_mppt_{n}_w"), s.get("w"), "W");
            push(format!("pv_mppt_{n}_v"), s.get("v"), "V");
            push(format!("pv_mppt_{n}_a"), s.get("a"), "A");
            push(format!("pv_mppt_{n}_wh"), s.get("wh"), "Wh");
        }
    }
    push("load_power_w".into(), v("selfConsumptionW"), "W");
    push("load_measured_w".into(), v("selfConsumptionMeasuredW"), "W");
    push("load_power_w_ex_managed".into(), managed_ex_w, "W");
    const POST: [(&str, &str, &str); 23] = [
        ("self_consumption_w", "selfConsumptionW", "W"),
        ("solar_direct_use_w", "solarDirectUseW", "W"),
        ("solar_to_battery_w", "solarToBatteryW", "W"),
        ("solar_to_grid_w", "solarToGridW", "W"),
        ("grid_direct_use_w", "gridDirectUseW", "W"),
        ("grid_to_battery_w", "gridToBatteryW", "W"),
        ("battery_direct_use_w", "batteryDirectUseW", "W"),
        ("battery_to_grid_w", "batteryToGridW", "W"),
        ("second_battery_charge_w", "secondBatteryChargeW", "W"),
        ("second_battery_discharge_w", "secondBatteryDischargeW", "W"),
        ("second_solar_to_battery_w", "secondSolarToBatteryW", "W"),
        ("second_grid_to_battery_w", "secondGridToBatteryW", "W"),
        ("second_battery_to_grid_w", "secondBatteryToGridW", "W"),
        ("second_battery_direct_use_w", "secondBatteryDirectUseW", "W"),
        ("second_battery_soc_pct", "secondBatterySocPct", "%"),
        ("battery_to_second_battery_w", "batteryToSecondBatteryW", "W"),
        ("second_battery_to_battery_w", "secondBatteryToBatteryW", "W"),
        ("grid_setpoint_w", "gridSetpointW", "W"),
        ("min_soc_pct", "minSocPct", "%"),
        ("battery_grid_share_wh", "batteryGridShareWh", "Wh"),
        ("battery_grid_share_pct", "batteryGridSharePct", "%"),
        ("battery_grid_share_to_home_w", "batteryGridShareToHomeW", "W"),
        ("battery_grid_share_to_grid_w", "batteryGridShareToGridW", "W"),
    ];
    for (key, field, unit) in POST {
        push(key.into(), v(field), unit);
    }
    rows
}

/// Zeilen als Proben für den Port `TelemetrySink` / den Schnappschuss (`Telemetry`); `meta.stale` → `stale`.
pub fn to_live_samples(rows: &[Row], ts_ms: i64, mono: Instant) -> Vec<LiveSample> {
    rows.iter()
        .map(|r| LiveSample {
            series: r.series_key.clone(),
            ts_ms,
            mono,
            value: Some(r.value),
            unit: Some(r.unit.to_string()),
            source: SampleSource::LocalPoll,
            stale: r.meta.as_ref().and_then(|m| m.get("stale")).and_then(Value::as_bool).unwrap_or(false),
        })
        .collect()
}
