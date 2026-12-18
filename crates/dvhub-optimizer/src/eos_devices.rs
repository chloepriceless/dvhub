//! Teilport von `services/optimizer/eos-devices.js` @84694cce: Mirror-Helfer, Dispatch-Parsen und Bau der
//! Haushaltsgeräte-Eingabe (`build_eos_home_appliances`, `resolve_appliance_window`).
//!
//! Hier liegt der Mirror-Helfer [`OptimizerMirror`], mit dem die Geräte-Brücke
//! ([`crate::eos_device_bridge`], Node `services/optimizer/eos-device-bridge.js` :243
//! `state.optimizer = state.optimizer || {}; state.optimizer.devicePlan = devicePlan`) den Geräte-Plan
//! zusätzlich in die **echte** Zustandsscheibe `optimizer` spiegelt, die der Mobile-Publisher liest
//! (`crates/dvhub-mobile/src/mqtt_publisher.rs`, `build_optimizer_plan`: `opt.get("devicePlan")`).
//!
//! außerdem portiert: das Dispatch-Parsen der Haushaltsgeräte-Lösungszeilen
//! ([`parse_appliance_rows_dispatch`], [`appliance_dispatch_to_plan_slots`] — Node
//! `parseApplianceRowsDispatch`/`applianceDispatchToPlanSlots`), das die Geräte-Brücke
//! ([`crate::eos_device_bridge`], Node `eos-device-bridge.js` :181–199) für den deferrable-Zweig nutzt.

use crate::jsv::{date_parse, iso};
use dvhub_config::js::{to_js_string, to_number, trim, truthy};
use dvhub_core::ports::ApplianceInput;
use dvhub_core::{Ctx, Slice, SliceWriter};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Spiegelt `devicePlan` direkt in die Zustandsscheibe `optimizer` (Besitzer dieser Crate, [`Slice::Optimizer`],
/// A-P09-26) — Rückfall für den Fall, dass die Brücke die Scheibe selbst hält.
///
/// Das Schreibrecht wird über `StateHub::writer` **genau einmal je Scheibe** geholt. Im Betrieb hält der
/// Optimierer-Dienst die Scheibe (`EosService::with_run_timeout` claimt sie beim Konstruieren), dann ist
/// dieser Spiegel träge (`AlreadyClaimed`, Fail-safe: die Scheibe bleibt unberührt) — der Geräte-Plan läuft
/// dann über den geteilten Plan-Store (`EosDeviceBridge::with_device_plan_store`, Q10/H1): `EosService::mirror`
/// schreibt ihn als `devicePlan` in die Scheibe. Hält die Brücke die Scheibe selbst (kein Optimierer-Dienst,
/// z. B. der isolierte Brücken-Takt der Tests), spiegelt sie direkt hierher.
#[derive(Default)]
pub struct OptimizerMirror {
    writer: Option<SliceWriter>,
}

impl OptimizerMirror {
    /// Scheibe claimen (genau einmal je [`Ctx`]); schon belegt → träge Spiegelung.
    pub fn new(ctx: &Ctx) -> Self {
        Self { writer: ctx.state.writer(Slice::Optimizer).ok() }
    }

    /// `devicePlan` in den aktuellen Scheiben-Inhalt einfügen (Node :243:
    /// `state.optimizer = state.optimizer || {}; state.optimizer.devicePlan = devicePlan`).
    /// Lesen–Ändern–Schreiben über [`SliceWriter::update`]: es gibt nur diesen einen Schreiber.
    pub fn set_device_plan(&self, plan: &Value) {
        if let Some(w) = &self.writer {
            w.update(|v| {
                if !v.is_object() {
                    *v = json!({});
                }
                if let Some(m) = v.as_object_mut() {
                    m.insert("devicePlan".into(), plan.clone());
                }
            });
        }
    }
}

/// Dispatch-Fenster je Gerät: eosId → `[(startMs, endMs)]` (ms seit Epoche; Node-Rückgabeform
/// `Record<string, Array<{startMs, endMs}>>` von `parseApplianceRowsDispatch`).
pub type ApplianceDispatch = BTreeMap<String, Vec<(f64, f64)>>;

/// Slotlänge der Lösungszeilen (ms) aus den ersten beiden Zeitstempeln, sonst 15 min.
pub fn rows_slot_ms(rows: &Value) -> f64 {
    let ts = |i: usize| rows.get(i).and_then(|r| date_parse(r.get("ts_utc"))).map_or(f64::NAN, |t| t as f64);
    let step = ts(1) - ts(0);
    if step.is_finite() && step > 0.0 { step } else { 15.0 * 60_000.0 }
}

/// Laufzeit, mit der EOS ein Gerät plant (h): ganze Stunden, mindestens eine.
pub fn planned_duration_h(plan: Option<&Value>) -> f64 {
    let dur = to_number(plan.and_then(|p| p.get("durationH")));
    let dur = if dur.is_nan() || dur == 0.0 { 1.0 } else { dur };
    dur.ceil().max(1.0)
}

/// **Node `parseApplianceRowsDispatch(rows, idMap)` (`services/optimizer/eos-devices.js`).** Adapter-Lösungszeilen
/// (`getOptimizationSolution`: je Zeile `ts_utc` + `appliances`-Map colKey→Zahl) je Gerät in Zeit-Fenster
/// übersetzen. Für jede konfigurierte eosId zählt ein Slot als „an“, wenn eine zugehörige
/// „running/energy“-Spalte (`<id>`, `<id>_running`, `<id>_energy_wh`, `<id>_on`, `<id>_active` — EXAKTE
/// Namen, kein `startsWith`, sonst zählt z. B. `appl_dw2_running` zu `appl_dw`) > 0 ist; `endMs` = Beginn
/// des nächsten Slots (beim letzten: mittlere Slotlänge = `ts[1]−ts[0]`, Rückfall 15 min). Leere Zeilen
/// oder keine eosId → leerer Dispatch (Fail-safe: die Brücke schaltet dann AUS).
pub fn parse_appliance_rows_dispatch(rows: &Value, id_map: &Value) -> ApplianceDispatch {
    let mut out: ApplianceDispatch = BTreeMap::new();
    let Some(list) = rows.as_array() else { return out };
    let Some(ids) = id_map.as_object() else { return out };
    if list.is_empty() || ids.is_empty() {
        return out;
    }
    // Node: `Date.parse(r?.ts_utc)` → NaN bei fehlendem/unparsbarem Zeitstempel.
    let ts_ms: Vec<f64> = list.iter().map(|r| date_parse(r.get("ts_utc")).map_or(f64::NAN, |t| t as f64)).collect();
    let slot_ms = rows_slot_ms(rows);
    for eos_id in ids.keys() {
        let cols = [
            eos_id.clone(),
            format!("{eos_id}_running"),
            format!("{eos_id}_energy_wh"),
            format!("{eos_id}_on"),
            format!("{eos_id}_active"),
        ];
        let on_flags: Vec<bool> = list
            .iter()
            .map(|r| {
                // OHM-Zeilen: nur die eindeutig zugeordnete `<eosId>_run_op_mode`-Spalte zählt (Python `solution.py:646`).
                if let Some(run) = r.get("applianceRun").and_then(Value::as_object) {
                    return run.get(eos_id.as_str()).is_some_and(|v| to_number(Some(v)) > 0.0);
                }
                let Some(ap) = r.get("appliances").and_then(Value::as_object) else { return false };
                cols.iter().any(|c| ap.get(c).is_some_and(|v| to_number(Some(v)) > 0.0))
            })
            .collect();
        // Zusammenhängende An-Blöcke → Fenster (Index-Paare), inklusive des letzten Blocks.
        let mut windows: Vec<(usize, usize)> = Vec::new();
        let mut cur: Option<(usize, usize)> = None;
        for (i, on) in on_flags.iter().enumerate() {
            if *on && cur.is_none() {
                cur = Some((i, i));
            } else if *on && let Some(c) = cur.as_mut() {
                c.1 = i;
            } else if let Some(w) = cur.take() {
                windows.push(w);
            }
        }
        if let Some(w) = cur {
            windows.push(w);
        }
        if windows.is_empty() {
            continue;
        }
        let wins: Vec<(f64, f64)> =
            windows.iter().map(|&(s, e)| (ts_ms[s], ts_ms[e] + slot_ms)).filter(|(st, en)| st.is_finite() && en.is_finite()).collect();
        if !wins.is_empty() {
            out.insert(eos_id.clone(), wins);
        }
    }
    out
}

/// **Node `applianceDispatchToPlanSlots(dispatch, idMap)` (`services/optimizer/eos-devices.js`).**
/// Dispatch-Fenster → Plan-Slots für `plan.devices` (optimizer-plan.js/MQTT), aufsteigend nach `start`
/// geordnet; nicht-endliche Zeiten fallen weg.
pub fn appliance_dispatch_to_plan_slots(dispatch: &ApplianceDispatch, id_map: &Value) -> Vec<Value> {
    let mut slots = Vec::new();
    for (eos_id, windows) in dispatch {
        let device = id_map.get(eos_id.as_str()).and_then(Value::as_str).unwrap_or(eos_id.as_str()).to_string();
        for &(start_ms, end_ms) in windows {
            if !start_ms.is_finite() || !end_ms.is_finite() {
                continue;
            }
            slots.push(json!({"device": device, "start": iso(start_ms as i64), "end": iso(end_ms as i64), "action": "on"}));
        }
    }
    slots.sort_by(|a, b| {
        let (a, b) = (a["start"].as_str().unwrap_or_default(), b["start"].as_str().unwrap_or_default());
        a.cmp(b)
    });
    slots
}

// ---------------------------------------------------------------------------------------------------------------------
// Haushaltsgeräte für EOS (Node `eos-devices.js`: `eosApplianceId`, `resolveApplianceWindow`, `buildEosHomeAppliances`)
// und Port `ApplianceInput` (Node `collectPlanningDeadlines` Geräte-Teil, Heizstab-Reservierung aus
// `eos-forecast-bridge.js`).
// ---------------------------------------------------------------------------------------------------------------------

/// Node `eosApplianceId(deviceId)`: kleingeschrieben, alles außer `a-z0-9` zu `_`, Ränder weg, höchstens 40 Zeichen.
pub fn eos_appliance_id(device_id: &Value) -> String {
    let lower = to_js_string(Some(device_id)).to_lowercase();
    let mut s = String::new();
    let mut gap = false;
    for c in lower.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !s.is_empty() {
                s.push('_');
                gap = false;
            }
            s.push(c);
        } else {
            gap = true;
        }
    }
    // `replace(/[^a-z0-9]+/g, '_')` setzt auch am Rand einen `_`; `replace(/^_+|_+$/g, '')` nimmt ihn wieder weg
    // (hier: führende Lücke ohne Zeichen, abschließende Lücke nie schreiben).
    s.truncate(40);
    format!("appl_{}", if s.is_empty() { "x" } else { &s })
}

/// Node `parseHHMM`: `^(\d{1,2}):(\d{2})$` nach `String(v || '').trim()`, Stunde ≤ 23, Minute ≤ 59.
fn parse_hhmm(v: Option<&Value>) -> Option<(i64, i64)> {
    let text = if truthy(v) { to_js_string(v) } else { String::new() };
    let t = trim(&text);
    let (h, m) = t.split_once(':')?;
    let digits = |x: &str, min: usize, max: usize| (min..=max).contains(&x.len()) && x.bytes().all(|c| c.is_ascii_digit());
    if !digits(h, 1, 2) || !digits(m, 2, 2) {
        return None;
    }
    let (hour, minute) = (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?);
    (hour <= 23 && minute <= 59).then_some((hour, minute))
}

/// Node `zonedToUtcMs(year, month, day, hour, minute, tz)` (zwei Schritte wegen der Zeitumstellung; `day` darf über
/// das Monatsende hinauslaufen).
fn zoned_to_utc_ms(year: i64, month: i64, day: i64, hour: i64, minute: i64, tz: &str) -> f64 {
    let guess = dvhub_types::jsdate::date_utc(year, month - 1, day, hour, minute, 0, 0);
    let utc = guess - dvhub_types::zones::offset_ms(guess, tz);
    (guess - dvhub_types::zones::offset_ms(utc, tz)) as f64
}

/// Node `localInstantOnDayOf(refMs, hour, minute, tz, dayOffset)`: HH:MM am Kalendertag von `ref_ms` (Ortszeit),
/// `day_offset` Kalendertage weiter.
fn local_instant_on_day_of(ref_ms: f64, hour: i64, minute: i64, tz: &str, day_offset: i64) -> f64 {
    let date = dvhub_types::zones::local_date(ref_ms as i64, tz);
    let Some((y, m, d)) = dvhub_types::zones::parse_date(&date) else { return f64::NAN };
    zoned_to_utc_ms(y, i64::from(m), i64::from(d) + day_offset, hour, minute, tz)
}

/// Node `resolveApplianceWindow(earliestHHMM, deadlineHHMM, tz, nowMs)` → `(deadlineMs, earliestMs)` (Node: ISO-Text
/// derselben Zeitpunkte).
pub fn resolve_appliance_window(earliest: Option<&Value>, deadline: Option<&Value>, tz: &str, now_ms: f64) -> (Option<f64>, Option<f64>) {
    let mut deadline_ms = None;
    if let Some((h, m)) = parse_hhmm(deadline) {
        let mut d = local_instant_on_day_of(now_ms, h, m, tz, 0);
        if d <= now_ms {
            d = local_instant_on_day_of(now_ms, h, m, tz, 1);
        }
        deadline_ms = Some(d);
    }
    let mut earliest_ms = None;
    if let Some((h, m)) = parse_hhmm(earliest) {
        let anchor = deadline_ms.unwrap_or(now_ms);
        let mut e = local_instant_on_day_of(anchor, h, m, tz, 0);
        if deadline_ms.is_some_and(|d| e > d) {
            e = local_instant_on_day_of(anchor, h, m, tz, -1);
        }
        earliest_ms = Some(e);
    }
    (deadline_ms, earliest_ms)
}

/// Ein Haushaltsgerät für EOS (Node `HomeApplianceParameters`, nur die Felder, die DVhub setzt).
#[derive(Debug, Clone, PartialEq)]
pub struct HomeAppliance {
    pub device_id: String,
    pub consumption_wh: f64,
    pub duration_h: f64,
    pub deadline_ms: Option<f64>,
    pub earliest_start_ms: Option<f64>,
}

impl HomeAppliance {
    /// Das Objekt, das Node an EOS schickt (`{device_id, consumption_wh, duration_h, deadline_datetime?,
    /// earliest_start_datetime?}`, Zeiten als ISO-Text; nicht endliche Zahlen werden wie in `JSON.stringify` zu `null`).
    pub fn to_value(&self) -> Value {
        let mut o = serde_json::Map::new();
        o.insert("device_id".into(), json!(self.device_id));
        let n = |v: f64| if v.is_finite() { crate::jsv::num(v) } else { Value::Null };
        o.insert("consumption_wh".into(), n(self.consumption_wh));
        o.insert("duration_h".into(), n(self.duration_h));
        if let Some(d) = self.deadline_ms.filter(|d| d.is_finite()) {
            o.insert("deadline_datetime".into(), json!(iso(d as i64)));
        }
        if let Some(e) = self.earliest_start_ms.filter(|e| e.is_finite()) {
            o.insert("earliest_start_datetime".into(), json!(iso(e as i64)));
        }
        Value::Object(o)
    }
}

/// Node `buildEosHomeAppliances(devices, {timeZone, nowMs})` → `(appliances, idMap eosId → DVhub-ID)`.
pub fn build_eos_home_appliances(devices: &[Value], tz: &str, now_ms: f64) -> (Vec<HomeAppliance>, BTreeMap<String, Value>) {
    let mut appliances = Vec::new();
    let mut id_map = BTreeMap::new();
    for d in devices {
        if d.get("kind").and_then(Value::as_str) != Some("deferrable") || d.get("enabled") == Some(&Value::Bool(false)) {
            continue;
        }
        let p = d.get("plan").filter(|v| truthy(Some(v)));
        let pf = |k: &str| p.and_then(|p| p.get(k));
        let mut eos_id = eos_appliance_id(d.get("id").unwrap_or(&Value::Null));
        if id_map.contains_key(&eos_id) {
            let mut n = 2;
            while id_map.contains_key(&format!("{eos_id}_{n}")) {
                n += 1;
            }
            eos_id = format!("{eos_id}_{n}");
        }
        id_map.insert(eos_id.clone(), d.get("id").cloned().unwrap_or(Value::Null));
        let (deadline_ms, earliest_start_ms) = resolve_appliance_window(pf("earliestStart"), pf("deadline"), tz, now_ms);
        appliances.push(HomeAppliance {
            device_id: eos_id,
            consumption_wh: to_number(pf("energyWh")),
            duration_h: planned_duration_h(p),
            deadline_ms,
            earliest_start_ms,
        });
    }
    (appliances, id_map)
}

/// Port `ApplianceInput` (dieser Crate → `dvhub-devices`): planbare Geräte und Heizstab-Reservierung für die Prognose-Brücke. Die
/// Geräteliste kommt über den Port `device_bridge_io` (`dvhub-devices`, `load_schedulable_devices`), die Reservierung rechnet
/// `device_bridge_io.reserve_heater_load` (`dvhub-devices`, `heater-load-reservation.js`).
pub struct OptimizerAppliances {
    pub ctx: Ctx,
}

impl OptimizerAppliances {
    fn devices(&self, cfg: &Value) -> Vec<Value> {
        self.ctx.ports.device_bridge_io.get().schedulable_devices(cfg).0
    }
}

impl ApplianceInput for OptimizerAppliances {
    /// Geräte-Teil von Node `collectPlanningDeadlines`: Fensterende planbarer Geräte, die heute noch nicht gelaufen
    /// sind; ohne Frist frühester Start + Laufzeit.
    fn appliance_deadlines(&self, cfg: &Value, cycles_today: &Value, now_ms: f64) -> Vec<(String, f64)> {
        let sched: Vec<Value> = self
            .devices(cfg)
            .into_iter()
            .filter(|d| d.get("kind").and_then(Value::as_str) == Some("deferrable") && d.get("enabled") != Some(&Value::Bool(false)))
            .collect();
        if sched.is_empty() {
            return Vec::new();
        }
        // Zeitzone wie eos-config-sync (dort `cfg.timeZone`) — dieselbe Frist, die EOS hat.
        let tz = cfg.get("timeZone").filter(|v| truthy(Some(v))).map_or_else(|| crate::tz::BERLIN.to_string(), |v| to_js_string(Some(v)));
        let (appliances, _) = build_eos_home_appliances(&sched, &tz, now_ms);
        let mut out = Vec::new();
        for a in appliances {
            if to_number(cycles_today.get(&a.device_id)) >= 1.0 {
                continue; // heute schon gelaufen
            }
            let at = match a.deadline_ms {
                Some(d) => d,
                None => now_ms.max(a.earliest_start_ms.unwrap_or(now_ms)) + a.duration_h * 3_600_000.0,
            };
            if !at.is_finite() || at <= now_ms {
                continue;
            }
            out.push((a.device_id, at));
        }
        out
    }

    /// Node `reserveHeaterLoad({...})` samt Geräteauswahl (`eos-forecast-bridge.js:1660–1680`): stufenlos regelbare
    /// Heizstäbe (`modulating`, nicht abgeschaltet, `plan.reserveInForecast !== false`). `None` = kein Heizstab.
    fn reserve_heater_load(&self, cfg: &Value, input: &Value) -> Option<Value> {
        let heaters: Vec<Value> = self
            .devices(cfg)
            .into_iter()
            .filter(|d| {
                d.get("kind").and_then(Value::as_str) == Some("modulating")
                    && d.get("enabled") != Some(&Value::Bool(false))
                    && d.pointer("/plan/reserveInForecast") != Some(&Value::Bool(false))
            })
            .map(|d| {
                json!({"id": d.get("id"), "maxPowerW": d.pointer("/plan/maxPowerW"), "minPowerW": d.pointer("/plan/minPowerW"),
                       "capacityWh": d.pointer("/plan/capacityWh")})
            })
            .collect();
        if heaters.is_empty() {
            return None;
        }
        let mut args = input.clone();
        args["heaters"] = Value::Array(heaters);
        let tz = cfg
            .pointer("/optimizer/timezone")
            .filter(|v| truthy(Some(v)))
            .map_or_else(|| crate::tz::BERLIN.to_string(), |v| to_js_string(Some(v)));
        let r = self.ctx.ports.device_bridge_io.get().reserve_heater_load(&args, &tz);
        r.is_object().then_some(r)
    }
}
