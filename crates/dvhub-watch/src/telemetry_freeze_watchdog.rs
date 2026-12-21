//! T-FREEZE Einfrier-Wächter (Node `services/telemetry-freeze-watchdog.js` @84694cce).
//!
//! Anlass (GX-Modbus-Zwischenfall 24.07.2026): über eine halb-tote Modbus-Session kamen **eingefrorene** Werte – jeder
//! Read erfolgreich, aber unverändert. Frische-Stempel und Rücklesung sahen nichts. Lehre: Staleness muss die
//! **Wert-Änderung** prüfen, nicht nur den Zeitstempel.
//!
//! Zwei Detektoren ([`evaluate_freeze`]):
//! * A `identical_values` – alle anwesenden Jitter-Felder (Netz, Akku, PV, Hauslast) stehen gleichzeitig ≥ `freezeMs`
//!   bit-identisch, über ≥ `minSamples` erfolgreiche Polls, mindestens eines |v| ≥ `minPowerW`.
//! * B `soc_no_step` – der SoC steht im linearen Band, obwohl der integrierte Akku-Durchsatz einen SoC-Schritt
//!   (`socStepPct` der Kapazität) übersteigt. Ohne bekannte Kapazität aus.
//!
//! Reaktion ([`FreezeWatchdog::tick`], nur Modbus, nur mit `victron.freezeWatchdog.enabled = true`): Frische-Stempel
//! auf den letzten echten Wertwechsel zurückdatieren (bei B nur den SoC), Zähler abwerten, Modbus-Sessions verwerfen
//! (gedrosselt, je Episode gedeckelt), lauter Alarm. Wächter aus: nur Erkennung (`victron.freezeSuspect`).
//! Dauern monoton (A26); `since`/`stalledSince` Wanduhr.
//!
//! In Rust ruft der Poller (Besitzer der Zustandsscheibe) den Wächter am Zyklus-Ende mit seiner Sicht
//! ([`Telemetry`]) auf; der Wächter ändert genau die Felder, die Node in `state` ändert.

use crate::js;
use serde_json::{Value as J, json};
use std::collections::BTreeMap;

/// Felder, die auf einer lebenden Anlage im Sekundentakt jittern.
pub const FREEZE_JITTER_FIELDS: [&str; 4] = ["grid_total_w", "batteryPowerW", "pvTotalW", "selfConsumptionW"];
const HOUR_MS: f64 = 3_600_000.0;

/// Wächter-Optionen (Node `resolveFreezeOptions`).
#[derive(Debug, Clone, PartialEq)]
pub struct FreezeOptions {
    pub enabled: bool,
    pub detect: bool,
    pub freeze_ms: f64,
    pub min_samples: f64,
    pub min_power_w: f64,
    pub min_jitter_fields: f64,
    pub reconnect_ms: f64,
    pub max_reconnects: f64,
    pub soc_band_low_pct: f64,
    pub soc_band_high_pct: f64,
    pub soc_step_wh: f64,
}

use crate::js::num_or;

pub fn resolve_freeze_options(cfg: &J) -> FreezeOptions {
    let w = js::path(cfg, &["victron", "freezeWatchdog"]).cloned().unwrap_or(J::Null);
    let g = |k: &str| w.get(k);
    let soc_step_pct = num_or(g("socStepPct"), 3.0, 0.0);
    let cap = js::number(js::path(cfg, &["optimizer", "batteryCapacityWh"]));
    let soc_step_wh = if cap.is_finite() && cap > 0.0 && soc_step_pct > 0.0 { cap * soc_step_pct / 100.0 } else { 0.0 };
    FreezeOptions {
        enabled: g("enabled") == Some(&J::Bool(true)),
        detect: true,
        freeze_ms: num_or(g("freezeMs"), 180_000.0, 30_000.0),
        min_samples: num_or(g("minSamples"), 20.0, 2.0),
        min_power_w: num_or(g("minPowerW"), 25.0, 0.0),
        min_jitter_fields: num_or(g("minJitterFields"), 2.0, 1.0),
        reconnect_ms: num_or(g("reconnectMs"), 60_000.0, 5000.0),
        max_reconnects: num_or(g("maxReconnects"), 3.0, 0.0),
        soc_band_low_pct: num_or(g("socBandLowPct"), 10.0, 0.0),
        soc_band_high_pct: num_or(g("socBandHighPct"), 95.0, 0.0),
        soc_step_wh,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldEntry {
    pub value: f64,
    pub since_ms: f64,
    pub since_mono: f64,
    pub samples: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SocEntry {
    pub value: f64,
    pub since_ms: f64,
    pub since_mono: f64,
    pub throughput_wh: f64,
    pub last_mono: f64,
}

/// Zustand (Node `createFreezeState`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FreezeState {
    pub fields: BTreeMap<&'static str, FieldEntry>,
    pub soc: Option<SocEntry>,
    pub active: bool,
    pub since: Option<f64>,
    pub anchor_ms: Option<f64>,
    pub anchor_mono: Option<f64>,
    pub reasons: Vec<&'static str>,
    pub stalled_fields: Vec<&'static str>,
}

/// Ein Messzyklus: nur Felder, deren Read in diesem Zyklus erfolgreich war (`None` = nicht dabei).
#[derive(Debug, Clone, Default)]
pub struct FreezeSample {
    pub now_ms: f64,
    pub mono_ms: Option<f64>,
    pub values: BTreeMap<&'static str, f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transition {
    Freeze,
    Clear,
}

/// Einen Poll-Zyklus bewerten (Node `evaluateFreeze`).
pub fn evaluate_freeze(state: &mut FreezeState, sample: &FreezeSample, o: &FreezeOptions) -> Option<Transition> {
    let now = sample.now_ms;
    let mono = sample.mono_ms.filter(|m| m.is_finite()).unwrap_or(now);
    let mut present: Vec<&'static str> = Vec::new();
    for f in FREEZE_JITTER_FIELDS {
        let Some(v) = sample.values.get(f).copied().filter(|v| v.is_finite()) else {
            state.fields.remove(f);
            continue;
        };
        match state.fields.get_mut(f) {
            Some(e) if e.value == v => e.samples += 1,
            _ => {
                state.fields.insert(f, FieldEntry { value: v, since_ms: now, since_mono: mono, samples: 1 });
            }
        }
        present.push(f);
    }
    let entries: Vec<FieldEntry> = present.iter().map(|f| state.fields[f]).collect();
    let frozen_a = present.len() as f64 >= o.min_jitter_fields
        && entries.iter().all(|e| mono - e.since_mono >= o.freeze_ms && e.samples as f64 >= o.min_samples)
        && entries.iter().any(|e| e.value.abs() >= o.min_power_w);

    let soc = sample.values.get("soc").copied().filter(|v| v.is_finite());
    let bat = sample.values.get("batteryPowerW").copied().filter(|v| v.is_finite());
    let mut frozen_b = false;
    match soc {
        Some(s) if o.soc_step_wh > 0.0 && s >= o.soc_band_low_pct && s <= o.soc_band_high_pct => {
            match state.soc.as_mut() {
                Some(p) if p.value == s => {
                    let dt = (mono - p.last_mono).clamp(0.0, 60_000.0);
                    p.last_mono = mono;
                    if let Some(b) = bat {
                        p.throughput_wh += b.abs() * dt / HOUR_MS;
                    }
                }
                _ => state.soc = Some(SocEntry { value: s, since_ms: now, since_mono: mono, throughput_wh: 0.0, last_mono: mono }),
            }
            let p = state.soc.expect("soc");
            frozen_b = p.throughput_wh >= o.soc_step_wh && mono - p.since_mono >= o.freeze_ms;
        }
        _ => state.soc = None,
    }

    let mut reasons = Vec::new();
    if frozen_a {
        reasons.push("identical_values");
    }
    if frozen_b {
        reasons.push("soc_no_step");
    }
    let active = !reasons.is_empty();
    let mut anchor: Option<(f64, f64)> = None;
    let mut older = |ms: f64, m: f64| {
        if anchor.is_none_or(|(_, am)| m < am) {
            anchor = Some((ms, m));
        }
    };
    if frozen_a {
        entries.iter().for_each(|e| older(e.since_ms, e.since_mono));
    }
    if frozen_b && let Some(p) = state.soc {
        older(p.since_ms, p.since_mono);
    }
    let t = match (active, state.active) {
        (true, false) => Some(Transition::Freeze),
        (false, true) => Some(Transition::Clear),
        _ => None,
    };
    match t {
        Some(Transition::Freeze) => state.since = Some(now),
        Some(Transition::Clear) => state.since = None,
        None => {}
    }
    state.active = active;
    state.reasons = reasons;
    state.anchor_ms = anchor.map(|a| a.0);
    state.anchor_mono = anchor.map(|a| a.1);
    state.stalled_fields = if frozen_a {
        present
    } else if frozen_b {
        vec!["soc"]
    } else {
        Vec::new()
    };
    t
}

/// Erfolgs-Stempel eines Felds (Wanduhr) mit optionaler monotoner Erzeuger-Marke (A24, gleiche Zählung wie `mono_ms`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stamp {
    pub wall: f64,
    pub mono: Option<f64>,
}

/// Sicht des Pollers auf `state.meter` und `state.victron`, die der Wächter liest und ändert.
#[derive(Debug, Clone, Default)]
pub struct Telemetry {
    pub meter_ok: bool,
    pub meter_updated_at: f64,
    pub meter_error: Option<String>,
    pub grid_total_w: Option<f64>,
    pub victron: bool,
    pub soc: Option<f64>,
    pub battery_power_w: Option<f64>,
    pub pv_total_w: Option<f64>,
    pub self_consumption_w: Option<f64>,
    pub field_updated_at: BTreeMap<String, Stamp>,
    /// `victron.freeze` (Wächter an).
    pub freeze: Option<J>,
    /// `victron.freezeSuspect` (nur Erkennung).
    pub freeze_suspect: Option<J>,
}

/// Seiteneffekte des Wächters (Protokoll, Steuer-Ereignis, Benachrichtigung, Uptime-Kuma, Modbus-Sessions).
pub trait FreezeEnv: Send + Sync {
    fn push_log(&self, event: &str, data: J, level: Option<&str>);
    fn control_event(&self, _event: J) {}
    fn notify(&self, _msg: J) {}
    fn alert_push(&self, _status: &str, _msg: &str, _opts: Option<J>) {}
    /// Transport-Art (`modbus`, `mqtt`, …).
    fn transport_type(&self) -> Option<String>;
    /// Modbus-Sessions verwerfen; `None` = kann der Transport nicht. `Ok(n)` = verworfene Sessions.
    fn drop_connections(&self) -> Option<Result<J, String>>;
}

/// Der Wächter für den Poll-Pfad.
#[derive(Debug, Default)]
pub struct FreezeWatchdog {
    fstate: FreezeState,
    prev_stamps: BTreeMap<String, Stamp>,
    prev_meter_at: f64,
    last_reconnect_mono: Option<f64>,
    reconnects: f64,
    last_enabled: Option<bool>,
}

fn n0(v: Option<f64>) -> f64 {
    v.unwrap_or(0.0)
}

impl FreezeWatchdog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self) -> &FreezeState {
        &self.fstate
    }

    fn build_sample(&self, now: f64, mono: f64, stamps: &BTreeMap<String, Stamp>, t: &Telemetry) -> FreezeSample {
        let advanced = |n: &str| {
            let s = stamps.get(n).map_or(f64::NAN, |s| s.wall);
            s > 0.0 && s != self.prev_stamps.get(n).map_or(0.0, |p| p.wall)
        };
        let mut v = BTreeMap::new();
        if t.meter_ok && t.meter_updated_at > 0.0 && t.meter_updated_at != self.prev_meter_at {
            v.insert("grid_total_w", n0(t.grid_total_w));
        }
        if t.victron {
            if advanced("batteryPowerW") {
                v.insert("batteryPowerW", n0(t.battery_power_w));
            }
            if advanced("soc") {
                v.insert("soc", n0(t.soc));
            }
            if advanced("pvPowerW") || advanced("acPvL1W") {
                v.insert("pvTotalW", n0(t.pv_total_w));
            }
            if advanced("selfConsumptionW") {
                v.insert("selfConsumptionW", n0(t.self_consumption_w));
            }
        }
        FreezeSample { now_ms: now, mono_ms: Some(mono), values: v }
    }

    fn alarm(&self, env: &dyn FreezeEnv, detail: &J) {
        let reasons = &self.fstate.reasons;
        env.push_log("telemetry_freeze_detected", detail.clone(), Some("critical"));
        env.control_event(json!({
            "eventType": "telemetry_freeze_detected", "target": "telemetry", "valueNum": null,
            "reason": reasons.join("+"), "source": "runtime", "meta": detail,
        }));
        let secs = js::num(js::round(detail["stalledForMs"].as_f64().unwrap_or(0.0) / 1000.0));
        let body = if reasons.contains(&"identical_values") {
            let fields: Vec<&str> = detail["fields"].as_array().into_iter().flatten().filter_map(J::as_str).collect();
            format!(
                "Die Live-Werte der Anlage stehen seit {secs} s unverändert still ({}). DVhub hält jede erzwungene Entladung an und baut die Verbindung neu auf. Bitte am GX/Wechselrichter prüfen (Modbus-Dienst neu starten hilft erfahrungsgemäß).",
                fields.join(", ")
            )
        } else {
            let soc = match &detail["soc"] {
                J::Null => "null".to_string(),
                x => x.to_string(),
            };
            format!(
                "Der Ladestand steht seit {secs} s auf {soc} %, obwohl bereits {} Wh Akku-Leistung gemeldet wurden. DVhub behandelt den Ladestand als veraltet und hält jede erzwungene Entladung an.",
                js::num(js::round(detail["throughputWh"].as_f64().unwrap_or(0.0)))
            )
        };
        env.notify(json!({ "event": "telemetry_freeze", "level": "critical", "title": "DVhub: Live-Daten eingefroren", "body": body }));
        env.alert_push("down", &format!("DVhub: Live-Daten eingefroren ({})", reasons.join("+")), None);
    }

    fn cleared(env: &dyn FreezeEnv, detail: &J) {
        env.push_log("telemetry_freeze_cleared", detail.clone(), Some("warn"));
        let secs = js::num(js::round(detail["stalledForMs"].as_f64().unwrap_or(0.0) / 1000.0));
        env.notify(json!({
            "event": "telemetry_freeze_cleared", "level": "info", "title": "DVhub: Live-Daten wieder aktuell",
            "body": format!("Die Messwerte bewegen sich wieder (Stillstand {secs} s). Die Steuerung arbeitet normal weiter."),
        }));
        env.alert_push("up", "DVhub: Live-Daten wieder aktuell", Some(json!({ "clears": "freeze" })));
    }

    fn take_sample(&mut self, now: f64, mono: f64, t: &Telemetry, o: &FreezeOptions) -> Option<Transition> {
        let stamps = if t.victron { t.field_updated_at.clone() } else { BTreeMap::new() };
        let sample = self.build_sample(now, mono, &stamps, t);
        let tr = evaluate_freeze(&mut self.fstate, &sample, o);
        self.prev_stamps = stamps;
        if t.meter_ok && t.meter_updated_at > 0.0 {
            self.prev_meter_at = t.meter_updated_at;
        }
        tr
    }

    /// Ein Poll-Zyklus (Node `tick(nowMs, monoMs)`); Rückgabe = Gründe, solange eingefroren (Wächter an).
    pub fn tick(&mut self, now_ms: f64, mono_ms: f64, cfg: &J, env: &dyn FreezeEnv, t: &mut Telemetry) -> Option<Vec<&'static str>> {
        let o = resolve_freeze_options(cfg);
        if !o.detect || env.transport_type().as_deref() != Some("modbus") {
            if self.fstate.active {
                self.fstate = FreezeState::default();
            }
            if t.victron {
                t.freeze = None;
                t.freeze_suspect = None;
            }
            return None;
        }
        if self.last_enabled.is_some_and(|l| l != o.enabled) {
            self.fstate = FreezeState::default();
            self.reconnects = 0.0;
        }
        self.last_enabled = Some(o.enabled);
        if !o.enabled {
            let tr = self.take_sample(now_ms, mono_ms, t, &o);
            match tr {
                Some(Transition::Freeze) => env.push_log(
                    "telemetry_freeze_suspected",
                    json!({ "reasons": self.fstate.reasons, "fields": self.fstate.stalled_fields }),
                    Some("warn"),
                ),
                Some(Transition::Clear) => env.push_log("telemetry_freeze_suspect_cleared", json!({}), None),
                None => {}
            }
            if t.victron {
                t.freeze = None;
                t.freeze_suspect = self.fstate.active.then(|| {
                    json!({ "active": true, "reasons": self.fstate.reasons, "since": crate::feed_in_cap::iso(self.fstate.since.unwrap_or(now_ms)) })
                });
            }
            return None;
        }
        if t.victron {
            t.freeze_suspect = None;
        }
        let tr = self.take_sample(now_ms, mono_ms, t, &o);
        let stalled_for = self.fstate.anchor_mono.map_or(0.0, |a| js::round(mono_ms - a));
        let detail = json!({
            "reasons": self.fstate.reasons,
            "fields": self.fstate.stalled_fields,
            "stalledForMs": js::num(stalled_for),
            "soc": if t.victron { js::opt_num(t.soc) } else { J::Null },
            "throughputWh": self.fstate.soc.map_or(json!(0), |s| js::num((s.throughput_wh * 10.0).round() / 10.0)),
            "batteryPowerW": if t.victron { js::opt_num(t.battery_power_w) } else { J::Null },
            "gridTotalW": js::opt_num(t.grid_total_w),
        });
        match tr {
            Some(Transition::Freeze) => {
                self.reconnects = 0.0;
                self.alarm(env, &detail);
            }
            Some(Transition::Clear) => Self::cleared(env, &detail),
            None => {}
        }
        if t.victron {
            t.freeze = self.fstate.active.then(|| {
                json!({
                    "active": true,
                    "reason": self.fstate.reasons.first(),
                    "reasons": self.fstate.reasons,
                    "since": crate::feed_in_cap::iso(self.fstate.since.unwrap_or(now_ms)),
                    "stalledSince": self.fstate.anchor_ms.map_or(J::Null, |a| json!(crate::feed_in_cap::iso(a))),
                    "stalledForMs": js::num(stalled_for),
                    "fields": self.fstate.stalled_fields,
                })
            });
        }
        if !self.fstate.active {
            return None;
        }

        // 1) Frische-Stempel auf den letzten echten Wertwechsel zurückdatieren (A26: monoton, wenn markiert).
        if let (Some(anchor), true) = (self.fstate.anchor_ms, t.victron) {
            let anchor_mono = self.fstate.anchor_mono;
            let backdate = |s: &mut Stamp| {
                let younger = match (s.mono, anchor_mono) {
                    (Some(m), Some(am)) => m > am,
                    _ => s.wall > anchor,
                };
                if younger {
                    s.wall = anchor;
                    if s.mono.is_some() {
                        s.mono = anchor_mono;
                    }
                }
            };
            if self.fstate.reasons.contains(&"identical_values") {
                t.field_updated_at.values_mut().for_each(backdate);
                t.meter_ok = false;
                t.meter_error =
                    Some(format!("Live-Daten eingefroren: keine Wertänderung seit {} s", js::num(js::round(stalled_for / 1000.0))));
            } else if let Some(s) = t.field_updated_at.get_mut("soc") {
                backdate(s);
            }
        }

        // 2) Modbus-Session verwerfen (gedrosselt + je Episode gedeckelt).
        if self.reconnects < o.max_reconnects && self.last_reconnect_mono.is_none_or(|l| mono_ms - l >= o.reconnect_ms) {
            // Node prüft zuerst, ob der Transport verwerfen kann; erst dann zählt der Versuch.
            if let Some(res) = env.drop_connections() {
                self.last_reconnect_mono = Some(mono_ms);
                self.reconnects += 1.0;
                match res {
                    Ok(dropped) => {
                        env.push_log(
                            "telemetry_freeze_reconnect",
                            json!({ "dropped": dropped, "attempt": js::num(self.reconnects), "maxAttempts": js::num(o.max_reconnects), "reasons": self.fstate.reasons, "stalledForMs": js::num(stalled_for) }),
                            Some("warn"),
                        );
                        if self.reconnects >= o.max_reconnects {
                            env.push_log(
                                "telemetry_freeze_reconnect_exhausted",
                                json!({ "attempts": js::num(self.reconnects), "note": "kein weiterer Neuaufbau — Verbindungs-Karussell schadet dem GX" }),
                                Some("warn"),
                            );
                        }
                    }
                    Err(e) => env.push_log("telemetry_freeze_reconnect_error", json!({ "error": e }), Some("warn")),
                }
            }
        }
        Some(self.fstate.reasons.clone())
    }
}
