//! Erwarteter Ladestand bei Ankunft – Port von Node `services/optimizer/ev-arrival.js` @84694cce.
//!
//! Angesteckt: der echte Ladestand. Sonst der jüngste bekannte Wert minus Fahrt: nach Fahrtbeginn gelesen eine
//! halbe Fahrt (Hinweg schon drin), sonst die ganze. „live“ nur bei einer Fahrzeug-Quelle, nach Fahrtbeginn und
//! höchstens 12 h alt; älter als 7 Tage → keine Schätzung.

use crate::ev_departure::resolve_ev_departure;
use crate::ev_soc::{VEHICLE_SOC_SOURCES, resolve_ev_soc_pct_at, resolve_ev_soc_reading};
use crate::jsx::{assign, get, iso, jnum, number_undef_marke, obj, ostr, pct_of, to_ms, truthy_undef_marke};
use crate::sources::EvSources;
use serde_json::Value;

pub use crate::ev_soc::EvSocMemory;

/// „live“ höchstens so alt.
pub const EV_LIVE_MAX_AGE_MS: f64 = 12.0 * 3_600_000.0;
/// Ältere Werte taugen nicht mehr als Schätzbasis.
pub const EV_LAST_KNOWN_MAX_AGE_MS: f64 = 7.0 * 24.0 * 3_600_000.0;

/// Node `readEvSocReading` (= `resolveEvSocReading`).
pub fn read_ev_soc_reading(ctx: &dyn EvSources, now_ms: f64) -> Option<Value> {
    resolve_ev_soc_reading(ctx, now_ms)
}

/// Eingänge von [`estimate_arrival_soc`] (Node-Objekt; fehlende Felder = Vorgabe `null`).
#[derive(Debug, Clone, Default)]
pub struct ArrivalInput {
    /// `plugged` (nur `=== true` zählt).
    pub plugged: Value,
    /// `{pct, source}` des angesteckten Autos.
    pub plugged_soc: Option<Value>,
    /// Jüngster Wert `{pct, source, atMs}`.
    pub reading: Option<Value>,
    pub trip_start_ms: Option<f64>,
    /// Fahrt in % (`null`/`undefined` = 0).
    pub trip_pct: Value,
    pub now_ms: f64,
}

fn none() -> Value {
    obj(vec![
        ("pct", Value::Null),
        ("source", Value::Null),
        ("basePct", Value::Null),
        ("baseSource", Value::Null),
        ("baseAt", Value::Null),
        ("legs", jnum(0.0)),
        ("deductPct", jnum(0.0)),
    ])
}

/// `x || null`.
fn or_null(v: Option<&Value>) -> Value {
    if truthy_undef_marke(v) { v.cloned().unwrap_or(Value::Null) } else { Value::Null }
}

/// Node `estimateArrivalSoc`.
pub fn estimate_arrival_soc(a: &ArrivalInput) -> Value {
    let now = a.now_ms;
    if a.plugged == Value::Bool(true)
        && let Some(pct) = pct_of(get(a.plugged_soc.as_ref(), "pct"))
    {
        return assign(
            &none(),
            vec![
                ("pct", jnum((pct + 1e-9).floor())),
                ("source", Value::String("plugged".into())),
                ("basePct", jnum(pct)),
                ("baseSource", or_null(get(a.plugged_soc.as_ref(), "source"))),
                ("baseAt", ostr(iso(now))),
            ],
        );
    }
    let reading = a.reading.as_ref();
    let Some(base) = pct_of(get(reading, "pct")) else { return none() };
    let at = to_ms(get(reading, "atMs"));
    if let Some(at) = at
        && now - at > EV_LAST_KNOWN_MAX_AGE_MS
    {
        return none();
    }
    let car_api = get(reading, "source").and_then(Value::as_str).is_some_and(|s| VEHICLE_SOC_SOURCES.contains(&s));
    let after_trip_start = at.is_some_and(|at| match a.trip_start_ms {
        None => car_api,
        Some(ts) => at >= ts,
    });
    let legs = if after_trip_start { 1.0 } else { 2.0 };
    let trip = match &a.trip_pct {
        Value::Null => 0.0,
        v => {
            let n = number_undef_marke(Some(v));
            if n.is_finite() { n.max(0.0) } else { 0.0 }
        }
    };
    let deduct = crate::jsx::round(legs / 2.0 * trip * 1000.0) / 1000.0;
    let pct = (base - deduct + 1e-9).floor().clamp(0.0, 100.0);
    let live = car_api && after_trip_start && at.is_some_and(|at| now - at <= EV_LIVE_MAX_AGE_MS);
    obj(vec![
        ("pct", jnum(pct)),
        ("source", Value::String(if live { "live" } else { "estimate" }.into())),
        ("basePct", jnum(base)),
        ("baseSource", or_null(get(reading, "source"))),
        ("baseAt", at.map_or(Value::Null, |x| ostr(iso(x)))),
        ("legs", jnum(legs)),
        ("deductPct", jnum(deduct)),
    ])
}

/// `Math.max(0, Number(x) || 0)`.
fn trip_pct_of(dep: &Value) -> f64 {
    let n = number_undef_marke(get(Some(dep), "prevTripSocPct"));
    if n.is_nan() || n == 0.0 { 0.0 } else { n.max(0.0) }
}

/// Node `resolveEvArrival(ctx, cfg, {plugged, nowMs, departure})`. `departure` = schon aufgelöste Abfahrt
/// (`None` → `resolveEvDeparture(cfg, nowMs)`).
pub fn resolve_ev_arrival(ctx: &dyn EvSources, cfg: &Value, plugged: &Value, now_ms: f64, departure: Option<&Value>) -> Value {
    let owned;
    let dep = match departure.filter(|d| truthy_undef_marke(Some(d))) {
        Some(d) => d,
        None => {
            owned = resolve_ev_departure(cfg, now_ms);
            &owned
        }
    };
    let trip = trip_pct_of(dep);
    let r = estimate_arrival_soc(&ArrivalInput {
        plugged: plugged.clone(),
        plugged_soc: if *plugged == Value::Bool(true) { resolve_ev_soc_pct_at(ctx, now_ms) } else { None },
        reading: resolve_ev_soc_reading(ctx, now_ms),
        trip_start_ms: to_ms(get(Some(dep), "tripStartAt")),
        trip_pct: jnum(trip),
        now_ms,
    });
    assign(&r, vec![("arrivalAt", or_null(get(Some(dep), "arrivalAt"))), ("tripPct", jnum(trip))])
}
