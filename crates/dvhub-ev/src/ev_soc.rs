//! Ladestand des E-Autos für EOS – Port von Node `services/optimizer/ev-soc.js` @84694cce.
//!
//! Quellen (Rangfolge von `auto`): TeslaMate, Hauptwallbox direkt bzw. evcc-Ladepunkt (nur angesteckt),
//! evcc-Fahrzeugtreiber (≤ 24 h), MQTT, HTTP, Home Assistant. `optimizer.evSocSource` wählt genau eine Quelle.
//! Dazu der Merker des letzten Ladestands ([`EvSocMemory`], Datei `ev-soc-last.json`), der Steckzustand
//! ([`resolve_ev_plugged`]), der Ladestand für den Max-Stopp ([`MaxStopSoc`]) und die Entprellung ([`EvPlugTracker`]).

use crate::jsx::{get, is_true, num, number_undef_marke, obj, pct_of, to_ms};
use crate::sources::EvSources;
use serde_json::{Value, json};
use std::path::PathBuf;

pub const EV_SOC_SOURCES: [&str; 7] = ["auto", "teslamate", "evcc", "evccvehicle", "mqtt", "http", "homeassistant"];
/// Quellen, die den Ladestand vom Fahrzeug liefern (auch unterwegs).
pub const VEHICLE_SOC_SOURCES: [&str; 5] = ["teslamate", "evccvehicle", "mqtt", "http", "homeassistant"];
/// Ladestand über evccs Fahrzeugtreiber gilt höchstens so lange.
pub const EVCC_VEHICLE_MAX_AGE_MS: f64 = 24.0 * 3_600_000.0;
const CHECKPOINT_MS: f64 = 3_600_000.0;

fn is_vehicle_source(src: &Value) -> bool {
    src.as_str().is_some_and(|s| VEHICLE_SOC_SOURCES.contains(&s))
}

/// `optimizer.evSocSource`, wenn gültig, sonst `auto`.
fn wanted_source(cfg: &Value) -> String {
    let opt = cfg.get("optimizer");
    match get(opt, "evSocSource").and_then(Value::as_str) {
        Some(s) if EV_SOC_SOURCES.contains(&s) => s.to_string(),
        _ => "auto".to_string(),
    }
}

/// `Number(opt.evEvccLoadpoint) || 1`.
fn loadpoint_id(cfg: &Value) -> f64 {
    let n = number_undef_marke(get(cfg.get("optimizer"), "evEvccLoadpoint"));
    if n.is_nan() || n == 0.0 { 1.0 } else { n }
}

/// `lps.find((l) => l.id === lpId)` (strikt: nur Zahlen).
fn find_loadpoint(lps: Option<Value>, id: f64) -> Option<Value> {
    let lps = lps.filter(crate::jsx::is_truthy_value)?;
    lps.as_array()?.iter().find(|l| l.get("id").and_then(Value::as_f64) == Some(id)).cloned()
}

fn reading(pct: f64, source: Value, at_ms: Option<f64>) -> Value {
    obj(vec![("pct", crate::jsx::jnum(pct)), ("source", source), ("atMs", crate::jsx::onum(at_ms))])
}

/// Alle bekannten Ladestand-Werte `{pct, source, atMs}` in der Rangfolge von `auto`, gefiltert nach
/// `optimizer.evSocSource` (Node `collectEvSocReadings`).
pub fn collect_ev_soc_readings(ctx: &dyn EvSources, now_ms: f64) -> Vec<Value> {
    let cfg = ctx.cfg();
    let wanted = wanted_source(&cfg);
    let use_src = |s: &str| wanted == "auto" || wanted == s;
    let mut out = Vec::new();

    if use_src("teslamate")
        && let Some(state) = ctx.teslamate_state()
        && let Some(pct) = pct_of(get(Some(&state), "batteryLevel"))
    {
        let stamps = ctx.teslamate_field_updated_at().filter(crate::jsx::is_truthy_value).unwrap_or_else(|| json!({}));
        let at = to_ms(get(Some(&stamps), "batteryLevel")).or_else(|| to_ms(Some(&ctx.teslamate_last_update_at())));
        out.push(reading(pct, json!("teslamate"), at));
    }

    let wallbox = ctx.main_wallbox_state().filter(crate::jsx::is_truthy_value);
    let wb_type = wallbox.as_ref().and_then(|w| get(Some(w), "type").cloned());
    if let Some(w) = wallbox.as_ref().filter(|_| wb_type.as_ref().and_then(Value::as_str) != Some("evcc")) {
        if use_src("evcc") || use_src("wallbox") {
            let pct = if is_true(get(Some(w), "connected")) { pct_of(get(Some(w), "vehicleSocPct")) } else { None };
            if let Some(pct) = pct {
                let at = to_ms(get(Some(w), "at")).unwrap_or(now_ms);
                out.push(reading(pct, wb_type.clone().unwrap_or(Value::Null), Some(at)));
            }
        }
    } else if use_src("evcc") {
        let lp = find_loadpoint(ctx.evcc_loadpoints(), loadpoint_id(&cfg));
        let pct = lp.as_ref().filter(|l| is_true(l.get("connected"))).and_then(|l| pct_of(get(Some(l), "vehicleSocPct")));
        let polled = ctx.evcc_status().and_then(|s| to_ms(get(Some(&s), "lastPolledAt")));
        if let Some(pct) = pct {
            let at = match polled {
                Some(p) if p > 0.0 => p,
                _ => now_ms,
            };
            out.push(reading(pct, json!("evcc"), Some(at)));
        }
    }

    if use_src("evccvehicle") {
        let v = ctx.vehicle_evcc_state();
        let pct = pct_of(get(v.as_ref(), "socPct"));
        let at = to_ms(get(v.as_ref(), "at"));
        if let (Some(pct), Some(at)) = (pct, at)
            && now_ms - at <= EVCC_VEHICLE_MAX_AGE_MS
        {
            out.push(reading(pct, json!("evccvehicle"), Some(at)));
        }
    }

    if use_src("mqtt") {
        let m = ctx.vehicle_mqtt_state();
        if let Some(pct) = pct_of(get(m.as_ref(), "socPct")) {
            out.push(reading(pct, json!("mqtt"), to_ms(get(m.as_ref(), "socAt"))));
        }
    }

    for kind in ["http", "homeassistant"] {
        if !use_src(kind) {
            continue;
        }
        let st = ctx.vehicle_pull_state(kind);
        if let Some(pct) = pct_of(get(st.as_ref(), "socPct")) {
            out.push(reading(pct, json!(kind), to_ms(get(st.as_ref(), "socAt"))));
        }
    }
    out
}

/// Erster Wert `{pct, source}` oder `None` (Node `resolveEvSocPct(ctx)`; Node liest dort `Date.now()`, hier die
/// Uhr des Aufrufers – A-P10-1).
pub fn resolve_ev_soc_pct_at(ctx: &dyn EvSources, now_ms: f64) -> Option<Value> {
    collect_ev_soc_readings(ctx, now_ms).into_iter().next().map(|r| obj(vec![("pct", r["pct"].clone()), ("source", r["source"].clone())]))
}

/// Jüngster bekannter Ladestand `{pct, source, atMs}` inkl. Merker (Node `resolveEvSocReading`).
pub fn resolve_ev_soc_reading(ctx: &dyn EvSources, now_ms: f64) -> Option<Value> {
    let wanted = wanted_source(&ctx.cfg());
    let mut out = collect_ev_soc_readings(ctx, now_ms);
    let mem_matches =
        |src: &Value| wanted == "auto" || src.as_str() == Some(wanted.as_str()) || (wanted == "evcc" && !is_vehicle_source(src));
    if let Some(mem) = ctx.ev_soc_memory().filter(crate::jsx::is_truthy_value)
        && pct_of(get(Some(&mem), "pct")).is_some()
        && mem_matches(get(Some(&mem), "source").unwrap_or(&Value::Null))
    {
        out.push(mem);
    }
    if out.is_empty() {
        return None;
    }
    // `[...out].sort((a, b) => (b.atMs ?? -Infinity) - (a.atMs ?? -Infinity))[0]` – stabil, NaN = gleich.
    let key = |r: &Value| match get(Some(r), "atMs") {
        None | Some(Value::Null) => f64::NEG_INFINITY,
        x => number_undef_marke(x),
    };
    let mut best = 0;
    for i in 1..out.len() {
        // Ein späteres Element überholt nur, wenn der Vergleich „b vor a“ eindeutig ist (stabile Sortierung).
        let d = key(&out[i]) - key(&out[best]);
        if d > 0.0 {
            best = i;
        }
    }
    let b = &out[best];
    Some(obj(vec![
        ("pct", get(Some(b), "pct").cloned().unwrap_or(Value::Null)),
        ("source", get(Some(b), "source").cloned().unwrap_or(Value::Null)),
        ("atMs", get(Some(b), "atMs").cloned().unwrap_or(Value::Null)),
    ]))
}

/// Merker des jüngsten Ladestands (Node `createEvSocMemory`): mit Datei übersteht er einen Neustart; geschrieben
/// wird bei neuem Wert/Quelle und sonst höchstens stündlich.
#[derive(Debug, Default)]
pub struct EvSocMemory {
    file: Option<PathBuf>,
    last: Option<(f64, String, Option<f64>)>,
    written_at_ms: Option<f64>,
}

impl EvSocMemory {
    pub fn new(file: Option<PathBuf>) -> Self {
        let mut m = Self { file, last: None, written_at_ms: None };
        if let Some(p) = &m.file
            && let Ok(text) = std::fs::read_to_string(p)
            && let Ok(j) = serde_json::from_str::<Value>(&text)
        {
            if let (Some(_), Some(src)) = (pct_of(j.get("pct")), j.get("source").and_then(Value::as_str)) {
                m.last = Some((number_undef_marke(j.get("pct")), src.to_string(), to_ms(j.get("atMs"))));
            }
            m.written_at_ms = m.last.as_ref().and_then(|l| l.2);
        }
        m
    }

    /// `observe(reading)`.
    pub fn observe(&mut self, reading: Option<&Value>) {
        let Some(r) = reading.filter(|r| crate::jsx::is_truthy_value(r)) else { return };
        if pct_of(get(Some(r), "pct")).is_none() {
            return;
        }
        let at = to_ms(get(Some(r), "atMs"));
        if let Some((_, _, Some(last_at))) = &self.last
            && (at.is_none() || at.is_some_and(|a| a < *last_at))
        {
            return;
        }
        let pct = number_undef_marke(get(Some(r), "pct"));
        let source = match get(Some(r), "source") {
            None | Some(Value::Null) => String::new(),
            x => dvhub_config::js::to_js_string(x),
        };
        // `last.pct !== reading.pct` vergleicht die rohen Werte (Zahl gegen Zahl im Normalfall).
        let raw_pct = get(Some(r), "pct");
        let changed = match &self.last {
            None => true,
            Some((lp, ls, _)) => {
                raw_pct.and_then(Value::as_f64) != Some(*lp) || get(Some(r), "source").and_then(Value::as_str) != Some(ls.as_str())
            }
        };
        self.last = Some((pct, source, at));
        let checkpoint = at.is_some_and(|a| self.written_at_ms.is_none_or(|w| a - w >= CHECKPOINT_MS));
        if (changed || checkpoint)
            && let Some(p) = &self.file
        {
            let text = crate::jsx::stringify(&self.get().unwrap_or(Value::Null));
            dvhub_core::durable::later(p, Some(text.into_bytes()), false, dvhub_core::durable::Flush::Skip, |_| ());
            self.written_at_ms = at;
        }
    }

    /// `get()` → `{pct, source, atMs}` oder `None`.
    pub fn get(&self) -> Option<Value> {
        self.last.as_ref().map(|(p, s, a)| reading(*p, json!(s), *a))
    }
}

/// Steckt das Auto am gesteuerten Ladepunkt? (Node `resolveEvPlugged`; `None` = unbekannt).
pub fn resolve_ev_plugged(ctx: &dyn EvSources) -> Option<bool> {
    let wallbox = ctx.main_wallbox_state().filter(crate::jsx::is_truthy_value);
    if let Some(w) = &wallbox {
        if crate::jsx::truthy_undef_marke(get(Some(w), "available"))
            && let Some(b) = get(Some(w), "connected").and_then(Value::as_bool)
        {
            return Some(b);
        }
    } else {
        if let Some(d) = ctx.charger_fresh().filter(crate::jsx::is_truthy_value) {
            return Some(is_true(get(Some(&d), "connected")));
        }
        if let Some(lp) = find_loadpoint(ctx.evcc_loadpoints(), loadpoint_id(&ctx.cfg())) {
            return Some(is_true(lp.get("connected")));
        }
    }
    if let Some(b) = ctx.vehicle_mqtt_state().and_then(|m| get(Some(&m), "plugged").and_then(Value::as_bool)) {
        return Some(b);
    }
    for kind in ["http", "homeassistant"] {
        if let Some(b) = ctx.vehicle_pull_state(kind).and_then(|m| get(Some(&m), "plugged").and_then(Value::as_bool)) {
            return Some(b);
        }
    }
    None
}

/// Steck-Zustand für den Max-Stopp mit dem Zeitpunkt seiner Quelle (Node `maxStopPlugSignal`).
fn max_stop_plug_signal(ctx: &dyn EvSources, now_ms: f64) -> (Option<bool>, Option<f64>) {
    let pos = |v: Option<&Value>| to_ms(v).filter(|ms| *ms > 0.0 && *ms <= now_ms);
    let evcc_polled = || ctx.evcc_status().and_then(|s| pos(get(Some(&s), "lastPolledAt")));
    let wb = ctx.main_wallbox_state().filter(crate::jsx::is_truthy_value);
    if let Some(w) = &wb {
        if crate::jsx::truthy_undef_marke(get(Some(w), "available"))
            && let Some(b) = get(Some(w), "connected").and_then(Value::as_bool)
            && get(Some(w), "connectedKnown") != Some(&Value::Bool(false))
        {
            let at =
                if get(Some(w), "type").and_then(Value::as_str) == Some("evcc") { evcc_polled() } else { pos(get(Some(w), "sampleAt")) };
            return (Some(b), Some(at.unwrap_or(now_ms)));
        }
    } else {
        let direct = ctx.charger_fresh().filter(crate::jsx::is_truthy_value);
        if let Some(d) = &direct
            && get(Some(d), "connectedKnown") != Some(&Value::Bool(false))
        {
            return (Some(is_true(get(Some(d), "connected"))), Some(pos(get(Some(d), "at")).unwrap_or(now_ms)));
        }
        if direct.is_none()
            && let Some(lp) = find_loadpoint(ctx.evcc_loadpoints(), loadpoint_id(&ctx.cfg()))
        {
            return (Some(is_true(lp.get("connected"))), Some(evcc_polled().unwrap_or(now_ms)));
        }
    }
    if let Some(m) = ctx.vehicle_mqtt_state()
        && let Some(b) = get(Some(&m), "plugged").and_then(Value::as_bool)
    {
        return (Some(b), Some(pos(get(Some(&m), "pluggedAt")).unwrap_or(now_ms)));
    }
    for kind in ["http", "homeassistant"] {
        if let Some(p) = ctx.vehicle_pull_state(kind)
            && let Some(b) = get(Some(&p), "plugged").and_then(Value::as_bool)
        {
            return (Some(b), Some(pos(get(Some(&p), "pluggedAt")).unwrap_or(now_ms)));
        }
    }
    (None, None)
}

/// Ladestand für den Max-Stopp nur aus dem laufenden Ansteckvorgang (Node `createMaxStopSoc`).
#[derive(Debug, Default)]
pub struct MaxStopSoc {
    last_unplugged_at: Option<f64>,
}

impl MaxStopSoc {
    pub fn new() -> Self {
        Self::default()
    }

    /// `resolve(ctx, nowMs)` → `{pct, source, atMs}` oder `None`.
    pub fn resolve(&mut self, ctx: &dyn EvSources, now_ms: f64) -> Option<Value> {
        let (plugged, at) = max_stop_plug_signal(ctx, now_ms);
        if plugged == Some(false) {
            // `Math.max(lastUnpluggedAt, sig.at)` (at ist hier immer gesetzt)
            let at = at.unwrap_or(f64::NAN);
            self.last_unplugged_at = Some(match self.last_unplugged_at {
                None => at,
                Some(l) => {
                    if l.is_nan() || at.is_nan() {
                        f64::NAN
                    } else {
                        l.max(at)
                    }
                }
            });
            return None;
        }
        let r = collect_ev_soc_readings(ctx, now_ms).into_iter().next()?;
        let r_at = num(get(Some(&r), "atMs"))?;
        if let Some(l) = self.last_unplugged_at
            && r_at <= l
        {
            return None;
        }
        Some(r)
    }
}

/// Ergebnis von [`EvPlugTracker::update`] (`{changed, from?, stable}`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlugUpdate {
    pub changed: bool,
    pub from: Option<Value>,
    pub stable: Value,
}

impl PlugUpdate {
    pub fn to_json(&self) -> Value {
        let mut v = obj(vec![("changed", Value::Bool(self.changed))]);
        if let Some(f) = &self.from {
            v["from"] = f.clone();
        }
        v["stable"] = self.stable.clone();
        v
    }
}

/// Entprellt einen Zustand: ein Wechsel zählt erst nach `stable_ticks` gleichen Abfragen (Node
/// `createEvPlugTracker`). Werte sind JSON-Primitive (`true`/`false`/`null` bzw. Zeichenketten).
#[derive(Debug, Clone)]
pub struct EvPlugTracker {
    stable_ticks: u32,
    stable: Option<Value>,
    candidate: Option<Value>,
    count: u32,
}

impl EvPlugTracker {
    pub fn new(stable_ticks: u32) -> Self {
        Self { stable_ticks, stable: None, candidate: None, count: 0 }
    }

    pub fn update(&mut self, value: Value) -> PlugUpdate {
        let Some(stable) = self.stable.clone() else {
            self.stable = Some(value.clone());
            return PlugUpdate { changed: false, from: None, stable: value };
        };
        if value == stable {
            self.candidate = None;
            self.count = 0;
            return PlugUpdate { changed: false, from: None, stable };
        }
        if self.candidate.as_ref() != Some(&value) {
            self.candidate = Some(value.clone());
            self.count = 1;
        } else {
            self.count += 1;
        }
        if f64::from(self.count) >= f64::from(self.stable_ticks) {
            self.stable = Some(value.clone());
            self.candidate = None;
            self.count = 0;
            return PlugUpdate { changed: true, from: Some(stable), stable: value };
        }
        PlugUpdate { changed: false, from: None, stable }
    }

    /// `tracker.stable` (`None` = noch keine Beobachtung, JS `undefined`).
    pub fn stable(&self) -> Option<&Value> {
        self.stable.as_ref()
    }
}
