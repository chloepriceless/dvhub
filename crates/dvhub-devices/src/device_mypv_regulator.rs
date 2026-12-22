//! Schneller Überschuss-Regler für my-PV-Heizstäbe (Node `services/devices/mypv-regulator.js` @84694cce).
//!
//! `Ziel = Heizleistung + Einspeisung − Bezug − Reserve − Akku-Entladung`; nach oben langsam mit begrenzter Steigung,
//! nach unten zügig, bei Netzbezug sofort. Auto-Vorrang (`pauseWhileEvCharging`). Läuft nur für planbare modulierende
//! Geräte mit Endpunkt `mypv`. Geschrieben wird über [`MypvClient::write_power`] (am `Ctx` nur durchs Tor).
//!
//! Abweichungen (docs/abweichungen/P08.md): Tagesenergie (`state.optimizer.heaterEnergyToday`) hält der Regler selbst
//! ([`MypvRegulator::heater_energy_today`]); Datum immer Europe/Berlin (A-P08-19).

use crate::device_heater_load_reservation::js_round;
use crate::device_mypv::MypvClient;
use dvhub_config::js::{num, number_to_string, to_js_string, to_number};
use dvhub_core::Ctx;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub const DEFAULTS: [(&str, f64); 7] = [
    ("exportReserveW", 1000.0),
    ("startThresholdW", 200.0),
    ("rampUpWps", 300.0),
    ("minSocPct", 0.0),
    ("carSettleS", 60.0),
    ("carWaitTimeoutMin", 0.0),
    ("intervalS", 5.0),
];
pub const RAMP_UP_GAIN: f64 = 0.3;
pub const RAMP_DOWN_GAIN: f64 = 0.6;
pub const RAMP_DOWN_W_PER_S: f64 = 1000.0;
pub const STOP_THRESHOLD_W: f64 = 50.0;
pub const MAX_DATA_AGE_MS: f64 = 15_000.0;

/// JS `Math.max`/`Math.min` (NaN steckt an).
fn jmax(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
}
fn jmin(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
}
use dvhub_config::js::to_number_or_zero as n0;

/// Node `{...MYPV_DEFAULTS, ...plan ohne null/undefined}`.
fn merged_plan(plan: &Value) -> Map<String, Value> {
    let mut p: Map<String, Value> = DEFAULTS.iter().map(|(k, v)| ((*k).to_string(), num(*v))).collect();
    if let Some(m) = plan.as_object() {
        for (k, v) in m {
            if !v.is_null() {
                p.insert(k.clone(), v.clone());
            }
        }
    }
    p
}

fn decision(power: Value, reason: &str, surplus: Value, blocked: bool) -> Value {
    json!({"powerW": power, "reason": reason, "surplusW": surplus, "blockedByCar": blocked})
}

/// Node `decideMypvSetpoint(plan, live, prevSetpointW, nowMs)` → `{powerW, reason, surplusW, blockedByCar}`.
pub fn decide_mypv_setpoint(plan: &Value, live: &Value, prev_setpoint_w: &Value, now_ms: f64) -> Value {
    let p = merged_plan(plan);
    let pg = |k: &str| p.get(k);
    let max = jmax(0.0, n0(pg("maxPowerW")));
    let off = |reason: &str| decision(json!(0), reason, json!(0), false);
    if max <= 0.0 {
        return off("Keine Höchstleistung eingestellt");
    }
    if live.get("deviceOff") == Some(&Value::Bool(true)) {
        return off("Am Gerät ausgeschaltet");
    }
    let age = live.get("dataAgeMs");
    if dvhub_config::js::nullish(age) || to_number(age) > MAX_DATA_AGE_MS {
        return off("Keine aktuellen Messwerte der Anlage");
    }
    if pg("pauseWhileEvCharging") == Some(&Value::Bool(true))
        && let Some(car) = live.get("car").filter(|c| dvhub_config::js::truthy(Some(c)))
    {
        let since = match to_number(car.get("sinceMs")) {
            x if x.is_nan() || x == 0.0 => now_ms,
            x => x,
        };
        match car.get("state").and_then(Value::as_str) {
            Some("waiting") => {
                let timeout = to_number(pg("carWaitTimeoutMin")) * 60_000.0;
                let waited = now_ms - since;
                if timeout == 0.0 || timeout.is_nan() || waited < timeout {
                    return decision(json!(0), "Auto angesteckt — wartet auf den Ladestart", json!(0), true);
                }
            }
            Some("charging") if now_ms - since < to_number(pg("carSettleS")) * 1000.0 => {
                return decision(json!(0), "Auto lädt an — Heizstab wartet", json!(0), true);
            }
            _ => {}
        }
    }
    let soc = live.get("socPct");
    if !dvhub_config::js::nullish(soc) && to_number(pg("minSocPct")) > 0.0 && to_number(soc) < to_number(pg("minSocPct")) {
        return off(&format!("Akku unter {} %", to_js_string(pg("minSocPct"))));
    }
    let heater = jmax(0.0, n0(live.get("heaterPowerW")));
    let export = jmax(0.0, n0(live.get("exportW")));
    let import = jmax(0.0, n0(live.get("importW")));
    let discharge = jmax(0.0, n0(live.get("dischargeW")));
    let surplus = heater + export - import - to_number(pg("exportReserveW")) - discharge;
    let target = jmax(0.0, jmin(surplus, max));
    let prev = jmax(0.0, n0(Some(prev_setpoint_w)));
    if prev == 0.0 && target < to_number(pg("startThresholdW")) {
        return decision(json!(0), "Kein Überschuss", num(surplus), false);
    }
    let dt = to_number(pg("intervalS"));
    let setpoint = if target > prev {
        prev + jmin(RAMP_UP_GAIN * (target - prev), to_number(pg("rampUpWps")) * dt)
    } else if import > 0.0 {
        target
    } else {
        prev - jmin(RAMP_DOWN_GAIN * (prev - target), RAMP_DOWN_W_PER_S * dt)
    };
    if setpoint < STOP_THRESHOLD_W {
        return decision(json!(0), "Kein Überschuss", num(surplus), false);
    }
    let min = jmax(0.0, n0(pg("minPowerW")));
    if min > 0.0 && setpoint < min {
        return decision(json!(0), &format!("Überschuss unter der Mindestleistung ({} W)", number_to_string(min)), num(surplus), false);
    }
    decision(num(js_round(setpoint)), "Überschuss wird verheizt", num(surplus), false)
}

/// Node `carStateFromCharger(st)`.
pub fn car_state_from_charger(st: Option<&Value>) -> Option<String> {
    let st = st.filter(|s| dvhub_config::js::truthy(Some(s)))?;
    if st.get("charging") == Some(&Value::Bool(true)) {
        return Some("charging".into());
    }
    match st.get("carState").and_then(Value::as_str) {
        Some("waiting") => return Some("waiting".into()),
        Some("complete") => return Some("complete".into()),
        _ => {}
    }
    if st.get("connected") == Some(&Value::Bool(true)) {
        let cs = st.get("carState");
        return Some(if dvhub_config::js::truthy(cs) { to_js_string(cs) } else { "complete".into() });
    }
    Some("idle".into())
}

/// Umgebung des Reglers (Node-Abhängigkeiten `getCfg`, `state`, `getCharger`, `getCapW`, `createClient`, Uhren).
pub trait MypvEnv: Send + Sync {
    fn cfg(&self) -> Value;
    /// `{exportW, importW, dischargeW, socPct, dataAgeMs}` (Node `liveFromState`).
    fn live(&self) -> Value;
    /// Node `state.ctrl.discretionaryWritesPaused`.
    fn paused(&self) -> bool;
    /// Lese-Modus (`DVHUB_READ_ONLY`).
    fn read_only(&self) -> bool;
    /// Letzter Wallbox-Zustand (`{connected, charging, carState}`).
    fn charger(&self) -> Option<Value>;
    /// Netzanschluss-Grenze je Gerät (W), `None` = frei.
    fn cap_w(&self, id: &str) -> Option<f64>;
    fn now_ms(&self) -> f64;
    fn mono_ms(&self) -> f64;
    fn log(&self, event: &str, data: Value, warn: bool);
    fn client(&self, id: &str, endpoint: &Value) -> Arc<dyn MypvClient>;
}

#[derive(Clone, Default)]
struct Rt {
    setpoint: f64,
    applied: f64,
    measured: Option<Value>,
    reason: String,
    car: Option<String>,
    car_since: Option<f64>,
    last_tick_ms: f64,
    last_tick_mono: Option<f64>,
    last_read_mono: Option<f64>,
    error: Option<String>,
    surplus: f64,
    blocked_by_car: bool,
}

struct Inner {
    clients: BTreeMap<String, (String, Arc<dyn MypvClient>)>,
    rts: BTreeMap<String, Rt>,
    energy: Map<String, Value>,
}

pub struct MypvRegulator {
    env: Arc<dyn MypvEnv>,
    inner: Mutex<Inner>,
    run: tokio::sync::Mutex<()>,
}

fn clip(s: &str, n: usize) -> String {
    dvhub_config::js::utf16_prefix(s, n)
}

impl MypvRegulator {
    pub fn new(env: Arc<dyn MypvEnv>) -> Arc<Self> {
        Arc::new(Self {
            env,
            inner: Mutex::new(Inner { clients: BTreeMap::new(), rts: BTreeMap::new(), energy: Map::new() }),
            run: tokio::sync::Mutex::new(()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Node `handles(dev)`.
    pub fn handles(dev: &Value) -> bool {
        dev.get("kind").and_then(Value::as_str) == Some("modulating")
            && dev.pointer("/endpoint/type").and_then(Value::as_str) == Some("mypv")
    }

    fn client_for(&self, dev: &Value) -> Arc<dyn MypvClient> {
        let id = dev["id"].as_str().unwrap_or_default().to_string();
        let ep = &dev["endpoint"];
        let key = format!("{}:{}:{}", to_js_string(ep.get("host")), to_js_string(ep.get("port")), to_js_string(ep.get("unit")));
        let mut g = self.lock();
        if let Some((k, c)) = g.clients.get(&id)
            && *k == key
        {
            return Arc::clone(c);
        }
        if let Some((_, old)) = g.clients.remove(&id) {
            old.close();
        }
        let c = self.env.client(&id, ep);
        g.clients.insert(id, (key, Arc::clone(&c)));
        c
    }

    fn rt(&self, id: &str) -> Rt {
        let mut g = self.lock();
        g.rts.entry(id.to_string()).or_insert_with(|| Rt { reason: "Start".into(), ..Rt::default() }).clone()
    }

    fn put_rt(&self, id: &str, rt: Rt) {
        self.lock().rts.insert(id.to_string(), rt);
    }

    fn track_energy(&self, id: &str, power_w: f64, now_ms: f64, dt_ms: f64) {
        // Wie Node: `optimizer.timezone` (Rückfall Berlin), dieselbe Zone wie die Reservierungsberechnung.
        let tz = self
            .env
            .cfg()
            .pointer("/optimizer/timezone")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .unwrap_or("Europe/Berlin")
            .to_string();
        if !now_ms.is_finite() {
            return;
        }
        let today = dvhub_types::zones::local_date(now_ms as i64, &tz);
        let mut g = self.lock();
        let e = g.energy.entry(id.to_string()).or_insert_with(|| json!({"date": today, "wh": 0}));
        if e["date"] != json!(today) {
            *e = json!({"date": today, "wh": 0});
        }
        let wh = to_number(e.get("wh")) + power_w.max(0.0) * dt_ms.clamp(0.0, 120_000.0) / 3_600_000.0;
        e["wh"] = num(wh);
    }

    /// Je Heizstab heute gelieferte Energie `{id: {date, wh}}` (Node `state.optimizer.heaterEnergyToday`).
    pub fn heater_energy_today(&self) -> Value {
        Value::Object(self.lock().energy.clone())
    }

    async fn tick_device(&self, dev: &Value, base: &Value) {
        let id = dev["id"].as_str().unwrap_or_default().to_string();
        let mut rt = self.rt(&id);
        let t = self.env.now_ms();
        let m = self.env.mono_ms();
        let client = self.client_for(dev);
        let measured = match client.read().await {
            Ok(v) => {
                let mut v2 = v.clone();
                if let Value::Object(o) = &mut v2 {
                    o.insert("at".into(), num(t));
                }
                rt.measured = Some(v2);
                rt.error = None;
                Some(v)
            }
            Err(e) => {
                rt.error = Some(format!("Lesen: {}", clip(&e, 120)));
                None
            }
        };
        let car = car_state_from_charger(self.env.charger().as_ref());
        match &car {
            Some(c) if Some(c) != rt.car.as_ref() => {
                rt.car = Some(c.clone());
                rt.car_since = Some(m);
            }
            None => {
                rt.car = None;
                rt.car_since = None;
            }
            _ => {}
        }
        let mut live = base.clone();
        if let Value::Object(o) = &mut live {
            o.insert("heaterPowerW".into(), measured.as_ref().map_or(num(rt.setpoint), |v| v["powerW"].clone()));
            o.insert("deviceOff".into(), Value::Bool(measured.as_ref().is_some_and(|v| v.get("deviceOn") == Some(&Value::Bool(false)))));
            o.insert(
                "car".into(),
                rt.car.as_ref().map_or(Value::Null, |c| json!({"state": c, "sinceMs": rt.car_since.map_or(Value::Null, num)})),
            );
        }
        let mut d = decide_mypv_setpoint(&dev["plan"], &live, &num(rt.setpoint), m);
        if let Some(cap) = self.env.cap_w(&id).filter(|c| c.is_finite())
            && to_number(d.get("powerW")) > cap
        {
            let cap_w = js_round(cap.max(0.0));
            d["powerW"] = num(cap_w);
            d["reason"] = json!(if cap_w == 0.0 {
                "Netzanschluss an der Grenze — Heizstab aus".to_string()
            } else {
                format!("Netzanschluss an der Grenze — höchstens {} W", number_to_string(cap_w))
            });
        }
        let power = n0(d.get("powerW"));
        let reason = d["reason"].as_str().unwrap_or_default().to_string();
        if reason != rt.reason {
            self.env.log("mypv_regulator", json!({"id": id, "powerW": d["powerW"], "reason": reason}), false);
        }
        let measured_power = measured.as_ref().map_or(rt.setpoint, |v| to_number(v.get("powerW")));
        self.track_energy(&id, measured_power, t, rt.last_tick_mono.map_or(0.0, |l| m - l));
        if self.env.paused() {
            self.put_rt(&id, rt);
            return;
        }
        if power > 0.0 {
            rt.applied = rt.applied.max(power);
        }
        self.put_rt(&id, rt.clone());
        match client.write_power(power).await {
            Ok(_) => {
                rt.applied = power;
                if rt.error.as_deref().is_some_and(|e| e.starts_with("Schreiben")) {
                    rt.error = None;
                }
            }
            Err(e) => {
                let msg = format!("Schreiben: {}", clip(&e, 120));
                if rt.error.as_deref() != Some(msg.as_str()) {
                    self.env.log("mypv_write_error", json!({"id": id, "error": msg}), true);
                }
                rt.error = Some(msg);
            }
        }
        rt.setpoint = power;
        rt.reason = reason;
        rt.surplus = js_round(n0(d.get("surplusW")));
        rt.blocked_by_car = d.get("blockedByCar") == Some(&Value::Bool(true));
        rt.last_tick_ms = t;
        rt.last_tick_mono = Some(m);
        self.put_rt(&id, rt);
    }

    async fn read_only_tick(&self, dev: &Value) {
        let id = dev["id"].as_str().unwrap_or_default().to_string();
        let mut rt = self.rt(&id);
        let t = self.env.now_ms();
        let interval = interval_ms(dev);
        if let Some(l) = rt.last_read_mono
            && self.env.mono_ms() - l < interval - 200.0
        {
            return;
        }
        rt.last_read_mono = Some(self.env.mono_ms());
        match self.client_for(dev).read().await {
            Ok(mut v) => {
                if let Value::Object(o) = &mut v {
                    o.insert("at".into(), num(t));
                }
                rt.measured = Some(v);
                if !rt.error.as_deref().is_some_and(|e| e.starts_with("Schreiben")) {
                    rt.error = None;
                }
            }
            Err(e) => rt.error = Some(format!("Lesen: {}", clip(&e, 120))),
        }
        self.put_rt(&id, rt);
    }

    /// Ein Takt (Node `tick()`); läuft schon einer, wartet dieser Aufruf nur auf dessen Ende.
    pub async fn tick(&self) {
        let guard = match self.run.try_lock() {
            Ok(g) => g,
            Err(_) => {
                drop(self.run.lock().await);
                return;
            }
        };
        let cfg = self.env.cfg();
        let (all, _) = crate::device_schedulable::load_schedulable_devices(&cfg);
        let mine: Vec<Value> = all.into_iter().filter(|d| d["enabled"] != json!(false) && Self::handles(d)).collect();
        let ids: Vec<String> = mine.iter().map(|d| d["id"].as_str().unwrap_or_default().to_string()).collect();
        let gone: Vec<(String, Arc<dyn MypvClient>, f64)> = {
            let mut g = self.lock();
            let gone: Vec<String> = g.clients.keys().filter(|k| !ids.contains(k)).cloned().collect();
            gone.into_iter()
                .filter_map(|id| {
                    let (_, c) = g.clients.remove(&id)?;
                    let applied = g.rts.remove(&id).map_or(0.0, |r| r.applied);
                    Some((id, c, applied))
                })
                .collect()
        };
        for (_, c, applied) in gone {
            if !self.env.paused() && applied > 0.0 {
                let _ = c.write_power(0.0).await;
            }
            c.close();
        }
        if self.env.paused() {
            for dev in &mine {
                self.read_only_tick(dev).await;
            }
            drop(guard);
            return;
        }
        let base = self.env.live();
        for dev in &mine {
            let rt = self.rt(dev["id"].as_str().unwrap_or_default());
            if let Some(l) = rt.last_tick_mono
                && self.env.mono_ms() - l < interval_ms(dev) - 200.0
            {
                continue;
            }
            self.tick_device(dev, &base).await;
        }
        drop(guard);
    }

    /// Node `stop()`: laufenden Takt abwarten, dann 0 W an jeden Heizstab mit eigener Vorgabe > 0 (nie im Not-Halt
    /// oder Lese-Modus).
    pub async fn stop(&self) {
        let _g = self.run.lock().await;
        let may_write = !self.env.paused() && !self.env.read_only();
        let clients: Vec<(String, Arc<dyn MypvClient>)> =
            std::mem::take(&mut self.lock().clients).into_iter().map(|(k, (_, c))| (k, c)).collect();
        for (id, c) in clients {
            let applied = self.lock().rts.get(&id).map_or(0.0, |r| r.applied);
            if may_write && applied > 0.0 {
                let _ = c.write_power(0.0).await;
            }
            c.close();
        }
    }

    /// Node `emergencyStop()`: einmal 0 W an jeden Heizstab, dem DVhub zuletzt Leistung > 0 vorgab.
    pub async fn emergency_stop(&self) -> Value {
        let _g = self.run.lock().await;
        let clients: Vec<(String, Arc<dyn MypvClient>)> =
            self.lock().clients.iter().map(|(k, (_, c))| (k.clone(), Arc::clone(c))).collect();
        let mut errors = Vec::new();
        for (id, c) in clients {
            let applied = self.lock().rts.get(&id).map_or(0.0, |r| r.applied);
            if applied <= 0.0 {
                continue;
            }
            match c.write_power(0.0).await {
                Ok(_) => {
                    if let Some(rt) = self.lock().rts.get_mut(&id) {
                        rt.setpoint = 0.0;
                        rt.applied = 0.0;
                        rt.reason = "Not-Halt — DVhub steuert nicht".into();
                    }
                    self.env.log("mypv_emergency_stop", json!({"id": id}), false);
                }
                Err(e) => errors.push(format!("{id}: {}", clip(&e, 120))),
            }
        }
        if errors.is_empty() { json!({"ok": true}) } else { json!({"ok": false, "error": errors.join("; ")}) }
    }

    /// Heizstab-Status in der Form des Netzanschluss-Wächters (`{<id>: {powerW, setpointW}}`, Node
    /// grid-connection/index.js 1162–1180): damit zählen die Heizstäbe als Geräte des Wächters
    /// und bekommen über `heater:<id>` einen Deckel. Liefert [`Self::status`] nur reduziert auf die zwei Felder, die
    /// der Wächter liest (`powerW` wie dort: gemessene Leistung oder `null`).
    pub fn heater_halt_status(&self) -> Value {
        let g = self.lock();
        let mut out = Map::new();
        for (id, rt) in &g.rts {
            let power = rt.measured.as_ref().and_then(|m| m.get("powerW")).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            out.insert(id.clone(), json!({"powerW": power, "setpointW": num(rt.setpoint)}));
        }
        Value::Object(out)
    }

    /// Gemessene Heizleistung je Heizstab in der Form von `DeviceService::devices` (für die Lasttrennung).
    pub fn measured_devices(&self) -> Vec<Value> {
        let g = self.lock();
        g.rts
            .iter()
            .filter_map(|(id, rt)| {
                let m = rt.measured.as_ref()?;
                Some(json!({"id": id, "powerW": m.get("powerW"), "online": rt.error.is_none(), "lastSeen": m.get("at")}))
            })
            .collect()
    }

    /// Node `emergencyStop()` als Not-Halt-Port (`ctx.ports.heater_halt`): wie
    /// [`Self::emergency_stop`], aber der Rücknahme-Lauf je Heizstab (`halt_release::run_once(ctx, "mypv-<id>", …)`,
    /// Regel `mypv_emergency_stop`) wird hier selbst gesetzt — der Port trägt ihn, der Kern umhüllt nicht
    /// (verschachtelt gäbe es `halt_release_used`, und dann ginge nichts mehr hinaus). 0 W schreibt nur, wer im
    /// Not-Halt steht und den Lauf nicht schon verbraucht hat; übersprungenes zählt nicht als Fehler.
    pub async fn emergency_stop_released(&self, ctx: &Ctx) -> Value {
        self.release_heaters(ctx, false).await.0
    }

    /// Wiederholung für Heizstäbe, bei denen die 0 W nicht ankamen (`applied` steht noch).
    pub async fn emergency_stop_again(&self, ctx: &Ctx) -> Value {
        match self.release_heaters(ctx, true).await {
            (r, 0) if r.get("ok") == Some(&json!(true)) => json!({"ok": true, "skipped": "not_controlled"}),
            (mut r, n) => {
                r["released"] = json!(n);
                r
            }
        }
    }

    async fn release_heaters(&self, ctx: &Ctx, again: bool) -> (Value, usize) {
        let _g = self.run.lock().await;
        let targets: Vec<(String, Arc<dyn MypvClient>)> = {
            let g = self.lock();
            g.clients
                .iter()
                .filter(|(id, _)| g.rts.get(id.as_str()).map_or(0.0, |r| r.applied) > 0.0)
                .map(|(id, (_, c))| (id.clone(), Arc::clone(c)))
                .collect()
        };
        let mut errors: Vec<String> = Vec::new();
        let mut released = 0;
        for (id, c) in targets {
            let dev = crate::device_mypv::gate_device(&id);
            let id2 = id.clone();
            let write = async move {
                match c.write_power(0.0).await {
                    Ok(_) => json!({"ok": true}),
                    Err(e) => json!({"ok": false, "error": format!("{id2}: {}", clip(&e, 120))}),
                }
            };
            let res = if again {
                dvhub_core::halt_release::run_again(ctx, &dev, "mypv_emergency_stop_retry", write).await
            } else {
                dvhub_core::halt_release::run_once(ctx, &dev, "mypv_emergency_stop", write).await
            };
            if res.get("skipped").is_some() {
                continue;
            }
            if res.get("ok") == Some(&json!(true)) {
                released += 1;
                if let Some(rt) = self.lock().rts.get_mut(&id) {
                    rt.setpoint = 0.0;
                    rt.applied = 0.0;
                    rt.reason = "Not-Halt — DVhub steuert nicht".into();
                }
                self.env.log("mypv_emergency_stop", json!({"id": id}), false);
            } else if let Some(e) = res.get("error").and_then(Value::as_str) {
                errors.push(e.to_string());
            }
        }
        (if errors.is_empty() { json!({"ok": true}) } else { json!({"ok": false, "error": errors.join("; ")}) }, released)
    }

    /// Node `getStatus()`.
    pub fn status(&self) -> Value {
        let g = self.lock();
        let mut out = Map::new();
        for (id, rt) in &g.rts {
            let mv = |k: &str| rt.measured.as_ref().and_then(|m| m.get(k)).filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            out.insert(
                id.clone(),
                json!({
                    "setpointW": num(rt.setpoint), "reason": rt.reason, "surplusW": num(rt.surplus), "blockedByCar": rt.blocked_by_car,
                    "powerW": mv("powerW"), "tempC": mv("tempC"), "statusText": mv("statusText"),
                    "ctrlMode": mv("ctrlMode"), "deviceOn": mv("deviceOn"),
                    "car": rt.car, "error": rt.error,
                    "at": if rt.last_tick_ms > 0.0 { dvhub_types::tz::iso_string(rt.last_tick_ms).map_or(Value::Null, Value::String) } else { Value::Null },
                }),
            );
        }
        Value::Object(out)
    }
}

fn interval_ms(dev: &Value) -> f64 {
    let v = to_number(dev.pointer("/plan/intervalS"));
    (if v.is_nan() || v == 0.0 { 5.0 } else { v }) * 1000.0
}
