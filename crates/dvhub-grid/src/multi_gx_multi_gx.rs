//! Zweite Victron-GX am selben Netzanschluss: Port von Node `services/multi-gx/index.js` @84694cce.

use dvhub_config::js::prop;
use serde_json::Value;

pub const MULTI_GX_TICK_MS: u64 = 5000;

/// Node `resolveMultiGxOptions(cfg).enabled`: `multiGx.enabled === true` und Laufzeit-Beta offen (Kanal `dev`).
pub fn resolve_multi_gx_options(cfg: Option<&Value>) -> bool {
    prop(prop(cfg, "multiGx"), "enabled") == Some(&Value::Bool(true)) && crate::multi_gx_planning::multi_gx_gate_open(cfg)
}

use crate::multi_gx_follower_controller::FollowerController;
use dvhub_config::js::{num, to_js_string, to_number, truthy};
use dvhub_control::power_limits::get_power_limits;
use dvhub_types::js::math_round;
use serde_json::{Map, json};

/// Gerätename am Tor (Node `MULTI_GX_GATE_DEVICE`).
pub const MULTI_GX_GATE_DEVICE: &str = "gx2";
const REG_SOC: u16 = 843;
const REG_BATTERY_POWER: u16 = 842;
const REG_MIN_SOC: u16 = 2901;
const REG_SETPOINT: u16 = 2716;
const REG_AC_IN: u16 = 820;
const OFFLINE_AFTER_ERRORS: u32 = 3;
pub const TIMEOUT_MS: u64 = 1500;
const PRIMARY_MAX_AGE_MS: f64 = 30000.0;

fn int16(raw: f64) -> f64 {
    if raw > 32767.0 { raw - 65536.0 } else { raw }
}
/// Node `int32Words(v)`: big-endian Wörter von `Math.round(v)` als int32.
pub fn int32_words(v: f64) -> [u16; 2] {
    let x = math_round(v) as i64 as i32 as u32;
    [(x >> 16) as u16, (x & 0xffff) as u16]
}
/// Node `finite` in index.js (`v != null && Number.isFinite(Number(v))`; `''` zählt als 0).
fn finite(v: Option<&Value>) -> bool {
    v.is_some_and(|x| !x.is_null()) && to_number(v).is_finite()
}
use dvhub_config::js::to_number_or_zero as or0;
fn path<'a>(v: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().try_fold(v?, |acc, k| prop(Some(acc), k))
}

/// Verbindung und Einstellungen (Node `conf()`).
#[derive(Debug, Clone, PartialEq)]
pub struct MgConf {
    pub enabled: bool,
    pub host: String,
    pub port: f64,
    pub unit_id: f64,
    pub capacity_wh: f64,
    pub max_charge_w: f64,
    pub max_discharge_w: f64,
    pub min_soc_pct: f64,
    pub ramp_w_per_s: Option<f64>,
    pub deadband_w: Option<f64>,
}

pub fn mg_conf(cfg: &Value) -> MgConf {
    let c = prop(Some(cfg), "multiGx");
    let g = |k: &str| prop(c, k);
    let host = if truthy(g("host")) { to_js_string(g("host")).trim().to_string() } else { String::new() };
    let port = or0(g("port"));
    MgConf {
        enabled: resolve_multi_gx_options(Some(cfg)),
        host,
        port: if port == 0.0 { 502.0 } else { port },
        unit_id: if finite(g("unitId")) { to_number(g("unitId")) } else { 100.0 },
        capacity_wh: or0(g("batteryCapacityWh")),
        max_charge_w: or0(g("maxChargeW")),
        max_discharge_w: or0(g("maxDischargeW")),
        min_soc_pct: if finite(g("minSocPct")) { to_number(g("minSocPct")) } else { 10.0 },
        ramp_w_per_s: finite(g("rampWPerS")).then(|| to_number(g("rampWPerS"))),
        deadband_w: finite(g("deadbandW")).then(|| to_number(g("deadbandW"))),
    }
}

/// Umgebung (Node `ctx` + `deps`: Transport, Tor, Uhren).
#[async_trait::async_trait]
pub trait MgEnv: Send {
    fn now(&mut self) -> f64;
    fn mono(&mut self) -> f64;
    /// `ctx.getCfg() || {}`
    fn cfg(&mut self) -> dvhub_core::SharedConfig;
    /// Node-`state` (gelesen: `victron`, `meter`, `ctrl`, `multiGxHandoff`).
    fn state(&mut self) -> Value;
    /// `monoStampOf(state.victron.fieldUpdatedAt, 'batteryPowerW', mono)`
    fn battery_power_stamp(&mut self) -> Option<f64>;
    /// `transport.mbRequest({host, port, unitId, fc, address, quantity, timeoutMs})` → Register; `Err` = wirft.
    async fn read(&mut self, c: &MgConf, fc: u8, address: u16, quantity: u16) -> Result<Value, String>;
    /// `gate.setRelease('gx2', inverterReleaseState(cfg))`
    fn sync_release(&mut self, cfg: &Value);
    /// `gate.submit(op)` + `unwrapLegacyWrite`; `op` in Node-Form (ohne Beschränkungen/Frist). `Err` = Meldung.
    async fn submit(&mut self, op: Value) -> Result<(), String>;
    /// `ctx.onMultiGxAvailability(included)`
    fn on_availability(&mut self, included: bool);
    /// `ctx.state.multiGx = markMono({...})`
    fn publish(&mut self, v: Value);
    fn log(&mut self, event: &str, data: Value, level: Option<&str>);
}

#[derive(Debug, Default, Clone, Copy)]
struct Side {
    soc_pct: Option<f64>,
    battery_power_w: Option<f64>,
    min_soc_pct: Option<f64>,
    ac_in_w: Option<f64>,
}

/// So viele verschiedene unbestätigte Sollwerte merkt sich DVhub (nach drei Fehlern gilt der zweite GX als weg, das Ziel ist dann 0 W).
const MAX_UNCONFIRMED: usize = 8;

/// Eigene Sollwerte, die am zweiten GX stehen können; für den Not-Halt.
#[derive(Debug, Clone)]
struct Own {
    /// Verbindung, an die sie gingen.
    conn: String,
    /// Zuletzt bestätigter Wert.
    confirmed: Option<f64>,
    /// Danach gesendet, ohne Bestätigung: Jeder davon kann trotzdem angekommen sein.
    unconfirmed: Vec<f64>,
}

impl Own {
    fn values(&self) -> impl Iterator<Item = f64> + '_ {
        self.confirmed.iter().chain(&self.unconfirmed).copied()
    }

    fn sent(&mut self, w: f64) {
        if self.unconfirmed.contains(&w) {
            return;
        }
        if self.unconfirmed.len() >= MAX_UNCONFIRMED {
            self.unconfirmed.remove(0);
        }
        self.unconfirmed.push(w);
    }
}

/// Zustand (Node-Closure von `createMultiGx`).
#[derive(Debug, Default)]
pub struct MultiGx {
    gate_seq: u64,
    last_written_w: Option<f64>,
    own: Option<Own>,
    unsafe_alarm: Option<String>,
    controller: Option<FollowerController>,
    controller_key: String,
    read_errors: u32,
    write_errors: u32,
    online: Option<bool>,
    active: bool,
    side: Side,
    stamps: std::collections::BTreeMap<String, (f64, f64)>,
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

impl MultiGx {
    pub fn new() -> Self {
        Self::default()
    }

    fn publish(&self, env: &mut dyn MgEnv, extra: Value) {
        let mut o = json!({"enabled": false, "online": null, "socPct": null, "batteryPowerW": null, "acInW": null, "minSocPct": null,
            "setpointW": 0, "desiredBatteryW": 0, "sharePct": null, "totalBatteryW": null, "reason": null,
            "errors": self.read_errors + self.write_errors, "updatedAt": num(env.now())});
        if let (Some(m), Value::Object(x)) = (o.as_object_mut(), extra) {
            m.extend(x);
        }
        env.publish(o);
    }

    async fn read_one(env: &mut dyn MgEnv, c: &MgConf, name: &str, address: u16, scale: f64, signed: bool) -> Result<f64, String> {
        let regs = env.read(c, 4, address, 1).await?;
        let raw = to_number(regs.get(0));
        if !raw.is_finite() {
            return Err(format!("multi-gx: {name} unlesbar"));
        }
        Ok((if signed { int16(raw) } else { raw }) * scale)
    }

    async fn read_ac_in(env: &mut dyn MgEnv, c: &MgConf) -> Result<f64, String> {
        let regs = env.read(c, 4, REG_AC_IN, 3).await?;
        match regs.as_array() {
            Some(a) if a.len() >= 3 => Ok(a[..3].iter().map(|r| int16(to_number(Some(r)))).sum()),
            _ => Err("multi-gx: AC-IN unlesbar".into()),
        }
    }

    fn config_unsafe(&mut self, env: &mut dyn MgEnv, cfg: &Value, alarm: bool) -> bool {
        let ws = prop(Some(cfg), "writeSafety");
        if !truthy(ws) || prop(ws, "ok") != Some(&Value::Bool(false)) {
            self.unsafe_alarm = None;
            return false;
        }
        let reason = prop(ws, "reason").filter(|r| truthy(Some(r))).map_or("config_invalid".to_string(), |r| to_js_string(Some(r)));
        if alarm && self.unsafe_alarm.as_deref() != Some(reason.as_str()) {
            self.unsafe_alarm = Some(reason.clone());
            let m = prop(ws, "manufacturer").filter(|v| !v.is_null()).cloned().unwrap_or(Value::Null);
            env.log("multi_gx_write_blocked_config_unsafe", json!({"reason": reason, "manufacturer": m}), Some("error"));
        }
        true
    }

    async fn write(&mut self, env: &mut dyn MgEnv, c: &MgConf, value: f64, action: Option<&str>) -> Result<(), String> {
        let eng = if value.is_finite() { math_round(value) } else { 0.0 };
        let cls = action.unwrap_or(if self.last_written_w == Some(eng) { "keepalive" } else { "command" });
        let cfg = env.cfg();
        env.sync_release(&cfg);
        self.gate_seq += 1;
        let kind = match cls {
            "keepalive" => "keepalive",
            "autoRestore" => "restore",
            _ => "write",
        };
        let op = json!({"device": MULTI_GX_GATE_DEVICE, "point": "gridSetpointW", "value": num(eng), "source": "multi_gx",
            "kind": kind, "action": cls, "tick": {"loop": "multigx", "seq": self.gate_seq}, "step": 0,
            "args": {"host": c.host, "port": num(c.port), "unitId": num(c.unit_id), "address": REG_SETPOINT,
                "values": int32_words(value), "timeoutMs": TIMEOUT_MS}});
        self.last_written_w = None;
        let conn = Self::conn(c);
        if self.own.as_ref().is_none_or(|o| o.conn != conn) {
            self.own = Some(Own { conn: conn.clone(), confirmed: None, unconfirmed: Vec::new() });
        }
        if let Some(o) = &mut self.own {
            o.sent(eng);
        }
        env.submit(op).await?;
        self.own = Some(Own { conn, confirmed: Some(eng), unconfirmed: Vec::new() });
        self.last_written_w = Some(eng);
        Ok(())
    }

    fn conn(c: &MgConf) -> String {
        format!("{}:{}:{}", c.host, c.port, c.unit_id)
    }

    /// Not-Halt: der eigene Sollwert geht auf 0 W, wenn er am zweiten GX noch steht (wie am ersten: erst lesen, fremde Werte und
    /// schon 0 bleiben). `Null` = nichts Eigenes. `submit` von `env` muss den Rücknahme-Lauf tragen.
    pub async fn emergency_stop(&mut self, env: &mut dyn MgEnv) -> Value {
        let c = mg_conf(&env.cfg());
        let Some(own) = self.own.clone().filter(|o| o.values().any(|x| x != 0.0)) else { return Value::Null };
        if own.conn != Self::conn(&c) {
            return json!({"ok": false, "retry": false, "error": "Verbindung zum zweiten GX wurde geändert, der alte Sollwert kann dort noch stehen"});
        }
        let regs = match env.read(&c, 3, REG_SETPOINT, 2).await {
            Ok(r) => r,
            Err(e) => return json!({"ok": false, "error": format!("Netz-Sollwert nicht lesbar: {e}")}),
        };
        let shows = |v: f64| regs == json!(int32_words(v));
        let reason = if shows(0.0) {
            "already_neutral"
        } else if own.values().any(shows) {
            self.gate_seq += 1;
            let op = json!({"device": MULTI_GX_GATE_DEVICE, "point": "gridSetpointW", "value": 0, "source": "emergency_stop",
                "kind": "restore", "action": "safetyRelease", "tick": {"loop": "multigx", "seq": self.gate_seq}, "step": 0,
                "args": {"host": c.host, "port": num(c.port), "unitId": num(c.unit_id), "address": REG_SETPOINT,
                    "values": int32_words(0.0), "timeoutMs": TIMEOUT_MS}});
            let cfg = env.cfg();
            env.sync_release(&cfg);
            if let Err(e) = env.submit(op).await {
                return json!({"ok": false, "error": e});
            }
            self.own = None;
            return json!({"ok": true, "value": 0});
        } else {
            "foreign_setpoint"
        };
        self.own = None;
        json!({"ok": true, "skipped": true, "reason": reason})
    }

    fn unmet_w(env: &mut dyn MgEnv, st: &Value, cfg: &Value, v: &Value, pb: Option<f64>, main_blocked: bool) -> f64 {
        let _ = env;
        let m = prop(Some(st), "meter");
        let Some(pb) = pb else { return 0.0 };
        if prop(m, "ok") == Some(&Value::Bool(false)) {
            return 0.0;
        }
        let total = to_number(prop(m, "grid_total_w"));
        if !total.is_finite() || !finite(prop(Some(v), "gridSetpointW")) {
            return 0.0;
        }
        let import_w = if prop(Some(cfg), "gridPositiveMeans") == Some(&json!("grid_import")) { total } else { -total };
        let excess = import_w - to_number(prop(Some(v), "gridSetpointW"));
        let inv = get_power_limits(Some(cfg)).inverter_max_power_w.value;
        let inv_or = |w: f64| if inv == 0.0 || inv.is_nan() { w } else { inv };
        let limit = |w: f64| if w > 0.0 { w.min(inv_or(w)) } else { inv_or(0.0) };
        let opt = |k: &str| or0(path(Some(cfg), &["optimizer", k]));
        if excess > 0.0 {
            if main_blocked && pb > 100.0 {
                return 0.0;
            }
            let floor = if finite(prop(Some(v), "minSocPct")) {
                to_number(prop(Some(v), "minSocPct"))
            } else {
                match path(Some(cfg), &["optimizer", "hardFloorSocPct"]) {
                    None | Some(Value::Null) => 5.0,
                    x => to_number(x),
                }
            };
            let empty = main_blocked || (finite(prop(Some(v), "soc")) && to_number(prop(Some(v), "soc")) <= floor + 1.0);
            let max_dis = limit(opt("maxDischargeW"));
            let at_limit = max_dis > 0.0 && -pb >= 0.95 * max_dis;
            return if import_w > 100.0 || empty || at_limit { excess } else { 0.0 };
        }
        if excess < 0.0 {
            let max_soc = match path(Some(cfg), &["optimizer", "maxSocPct"]) {
                None | Some(Value::Null) => 100.0,
                x => to_number(x),
            };
            let full = finite(prop(Some(v), "soc")) && to_number(prop(Some(v), "soc")) >= max_soc - 1.0;
            let max_ch = limit(opt("maxChargeW"));
            let at_limit = max_ch > 0.0 && pb >= 0.95 * max_ch;
            return if full || at_limit { excess } else { 0.0 };
        }
        0.0
    }

    fn primary_battery(&mut self, env: &mut dyn MgEnv, v: &Value) -> Option<f64> {
        let g = |k: &str| prop(Some(v), k);
        if !finite(g("batteryPowerW")) || truthy(path(Some(v), &["errors", "batteryPowerW"])) {
            return None;
        }
        if path(Some(v), &["freeze", "active"]) == Some(&Value::Bool(true))
            || path(Some(v), &["sourceMismatch", "active"]) == Some(&Value::Bool(true))
        {
            return None;
        }
        let at = path(Some(v), &["fieldUpdatedAt", "batteryPowerW"]);
        if finite(at) {
            let s = to_number(at);
            let pm = env.battery_power_stamp();
            let (wall, mono) = (env.now(), env.mono());
            // Node createStampAge (siehe multi_gx_floor_handoff)
            let e = self.stamps.get("primaryBattery").copied();
            let r = match pm.filter(|p| p.is_finite()) {
                Some(p) => {
                    self.stamps.insert("primaryBattery".into(), (s, p));
                    p
                }
                None => match e {
                    Some((st, m)) if st == s => m,
                    _ => {
                        let m = mono - (wall - s).max(0.0);
                        self.stamps.insert("primaryBattery".into(), (s, m));
                        m
                    }
                },
            };
            if mono - r > PRIMARY_MAX_AGE_MS {
                return None;
            }
        }
        Some(to_number(g("batteryPowerW")))
    }

    fn set_available(&mut self, env: &mut dyn MgEnv, next: Option<bool>, host: &str, error: Option<&str>) {
        if next == self.online {
            return;
        }
        let was = self.online;
        self.online = next;
        if next == Some(false) {
            env.log("multi_gx_offline", json!({"host": host, "error": error}), None);
        }
        if next == Some(true) && was == Some(false) {
            env.log("multi_gx_online", json!({"host": host}), None);
        }
        env.on_availability(next == Some(true));
    }

    /// Ein Takt (Node `runTick`). `Err` = Node würfe (Regler-Einstellungen ungültig); der Takt endet dann.
    pub async fn tick(&mut self, env: &mut dyn MgEnv) -> Result<(), String> {
        let cfg0 = env.cfg();
        let c = mg_conf(&cfg0);
        if !c.enabled || c.host.is_empty() {
            self.tick_disabled(env, &c).await;
            return Ok(());
        }
        self.active = true;
        let key = json!([
            c.host,
            num(c.port),
            num(c.unit_id),
            num(c.max_charge_w),
            num(c.max_discharge_w),
            opt_num(c.ramp_w_per_s),
            opt_num(c.deadband_w)
        ])
        .to_string();
        self.ensure_controller(&c, key)?;
        let (read_ok, last_error) = self.read_follower(env, &c).await;
        let st = env.state();
        let cfg_mid = env.cfg();
        let paused = path(Some(&st), &["ctrl", "discretionaryWritesPaused"]) == Some(&Value::Bool(true));
        if paused || self.config_unsafe(env, &cfg_mid, false) {
            self.write_errors = 0;
        }
        if self.read_errors >= OFFLINE_AFTER_ERRORS || self.write_errors >= OFFLINE_AFTER_ERRORS {
            let err = last_error.clone().unwrap_or_else(|| "write_failed".into());
            self.set_available(env, Some(false), &c.host, Some(&err));
        }
        let cfg = env.cfg();
        let v = prop(Some(&st), "victron").filter(|x| truthy(Some(x))).cloned().unwrap_or(json!({}));
        let ctrl = prop(Some(&st), "ctrl").filter(|x| truthy(Some(x))).cloned().unwrap_or(json!({}));
        let pb = self.primary_battery(env, &v);
        let main_blocked = path(Some(&st), &["multiGxHandoff", "mainDischargeBlocked"]) == Some(&Value::Bool(true));
        let stop_now = prop(Some(&ctrl), "discretionaryWritesPaused") == Some(&Value::Bool(true));
        let unsafe_ = self.config_unsafe(env, &cfg, read_ok && !stop_now);
        let primary = Self::primary_side(&cfg, &v, main_blocked);
        let unmet = Self::unmet_w(env, &st, &cfg, &v, pb, main_blocked);
        let input = json!({
            "nowMs": num(env.mono()),
            "online": self.online != Some(false),
            "stop": stop_now || unsafe_,
            "exportBlocked": prop(Some(&ctrl), "forcedOff") == Some(&Value::Bool(true)) || prop(Some(&ctrl), "negativePriceActive") == Some(&Value::Bool(true)),
            "primaryBatteryW": opt_num(pb),
            "followerBatteryW": if read_ok { opt_num(self.side.battery_power_w) } else { Value::Null },
            "followerAcInW": if read_ok { opt_num(self.side.ac_in_w) } else { Value::Null },
            "unmetW": num(unmet),
            "primary": Value::Object(primary),
            "follower": {"socPct": opt_num(self.side.soc_pct), "minSocPct": num(self.side.min_soc_pct.unwrap_or(c.min_soc_pct)),
                "maxSocPct": 100, "capacityWh": num(c.capacity_wh)},
        });
        let out = self.controller.as_mut().map_or(Value::Null, |ctl| ctl.tick(&input));
        env.sync_release(&cfg);
        if stop_now || unsafe_ {
            if read_ok {
                self.set_available(env, Some(true), &c.host, None);
            }
        } else if read_ok {
            self.write_setpoint(env, &c, &out).await;
        }
        let ok = self.online == Some(true);
        let st2 = env.state();
        let reason = if ok || self.online.is_none() {
            if unsafe_ && !stop_now { json!("config_unsafe") } else { out.get("reason").cloned().unwrap_or(Value::Null) }
        } else {
            json!("follower_offline")
        };
        let handoff = path(Some(&st2), &["multiGxHandoff", "phase"]).filter(|p| truthy(Some(p))).cloned().unwrap_or(json!("off"));
        self.publish(
            env,
            json!({"enabled": true, "online": ok,
                "socPct": if ok { opt_num(self.side.soc_pct) } else { Value::Null },
                "batteryPowerW": if ok { opt_num(self.side.battery_power_w) } else { Value::Null },
                "acInW": if ok { opt_num(self.side.ac_in_w) } else { Value::Null },
                "minSocPct": num(self.side.min_soc_pct.unwrap_or(c.min_soc_pct)),
                "setpointW": if stop_now || unsafe_ { Value::Null } else if ok { out.get("setpointW").cloned().unwrap_or(Value::Null) } else { json!(0) },
                "desiredBatteryW": out.get("desiredFollowerBatteryW").cloned().unwrap_or(Value::Null),
                "sharePct": out.get("followerWeightPct").cloned().unwrap_or(Value::Null),
                "totalBatteryW": out.get("totalBatteryW").cloned().unwrap_or(Value::Null),
                "reason": reason, "handoff": handoff, "mainDischargeBlocked": main_blocked}),
        );
        Ok(())
    }

    /// Follower nicht (mehr) konfiguriert oder abgeschaltet: einmal die Vorgabe zurücksetzen (wenn sicher), Zustand und
    /// Statusanzeige zurücksetzen.
    async fn tick_disabled(&mut self, env: &mut dyn MgEnv, c: &MgConf) {
        let st = env.state();
        let stop_now = path(Some(&st), &["ctrl", "discretionaryWritesPaused"]) == Some(&Value::Bool(true));
        let cfg_now = env.cfg();
        env.sync_release(&cfg_now);
        let alarm = self.active && !c.host.is_empty() && !stop_now;
        let unsafe_now = self.config_unsafe(env, &cfg_now, alarm);
        if self.active && !c.host.is_empty() && !stop_now && !unsafe_now {
            let _ = self.write(env, c, 0.0, Some("autoRestore")).await;
        }
        self.last_written_w = None;
        if self.online == Some(true) {
            self.set_available(env, None, "", None);
        }
        self.active = false;
        self.controller = None;
        self.controller_key.clear();
        self.read_errors = 0;
        self.write_errors = 0;
        self.online = None;
        self.publish(env, json!({"enabled": c.enabled, "reason": if c.enabled { "not_configured" } else { "disabled" }}));
    }

    /// Regler neu aufbauen, wenn sich seine Einstellungen (`key`) geändert haben.
    fn ensure_controller(&mut self, c: &MgConf, key: String) -> Result<(), String> {
        if key != self.controller_key {
            let mut fc = Map::new();
            fc.insert("maxChargeW".into(), num(c.max_charge_w));
            fc.insert("maxDischargeW".into(), num(c.max_discharge_w));
            if let Some(r) = c.ramp_w_per_s {
                fc.insert("rampWPerS".into(), num(r));
            }
            if let Some(d) = c.deadband_w {
                fc.insert("deadbandW".into(), num(d));
            }
            self.controller = Some(FollowerController::new(&Value::Object(fc))?);
            self.controller_key = key;
        }
        Ok(())
    }

    /// Messwerte des Followers lesen (Ladestand, Batterieleistung, Mindest-Ladestand, Netzbezug). Liefert, ob das Lesen
    /// gelang, und den letzten Fehler.
    async fn read_follower(&mut self, env: &mut dyn MgEnv, c: &MgConf) -> (bool, Option<String>) {
        let mut read_ok = false;
        let mut last_error: Option<String> = None;
        let r: Result<(), String> = async {
            self.side.soc_pct = Some(Self::read_one(env, c, "soc", REG_SOC, 1.0, false).await?);
            self.side.battery_power_w = Some(Self::read_one(env, c, "batteryPowerW", REG_BATTERY_POWER, 1.0, true).await?);
            self.side.min_soc_pct = Self::read_one(env, c, "minSocPct", REG_MIN_SOC, 0.1, false).await.ok();
            self.side.ac_in_w = Self::read_ac_in(env, c).await.ok();
            Ok(())
        }
        .await;
        match r {
            Ok(()) => {
                self.read_errors = 0;
                read_ok = true;
            }
            Err(e) => {
                self.read_errors += 1;
                last_error = Some(e);
            }
        }
        (read_ok, last_error)
    }

    /// Werte der Hauptanlage für den Regler (Ladestand, Grenzen, Kapazität; bei gesperrter Hauptanlage Entladung 0).
    fn primary_side(cfg: &Value, v: &Value, main_blocked: bool) -> Map<String, Value> {
        let inv = get_power_limits(Some(cfg)).inverter_max_power_w.value;
        let lim = |w: f64| -> Option<f64> {
            let inv_ok = inv != 0.0 && !inv.is_nan();
            if w > 0.0 { Some(w.min(if inv_ok { inv } else { w })) } else { inv_ok.then_some(inv) }
        };
        let opt = |k: &str| or0(path(Some(cfg), &["optimizer", k]));
        let mut primary = Map::new();
        for (k, val) in [
            ("socPct", prop(Some(v), "soc")),
            ("minSocPct", prop(Some(v), "minSocPct")),
            ("capacityWh", path(Some(cfg), &["optimizer", "batteryCapacityWh"])),
        ] {
            if let Some(x) = val {
                primary.insert(k.into(), x.clone());
            }
        }
        primary.insert(
            "maxSocPct".into(),
            path(Some(cfg), &["optimizer", "maxSocPct"]).filter(|x| !x.is_null()).cloned().unwrap_or(json!(100)),
        );
        if let Some(x) = lim(opt("maxDischargeW")) {
            primary.insert("maxDischargeW".into(), num(x));
        }
        if let Some(x) = lim(opt("maxChargeW")) {
            primary.insert("maxChargeW".into(), num(x));
        }
        if main_blocked {
            primary.insert("maxDischargeW".into(), json!(0));
        }
        primary
    }

    /// Sollwert des Reglers zum Follower schreiben; Fehler zählen, einmal melden und nach `OFFLINE_AFTER_ERRORS` als
    /// offline führen.
    async fn write_setpoint(&mut self, env: &mut dyn MgEnv, c: &MgConf, out: &Value) {
        let sp = to_number(out.get("setpointW"));
        match self.write(env, c, sp, None).await {
            Ok(()) => {
                self.write_errors = 0;
                self.set_available(env, Some(true), &c.host, None);
            }
            Err(e) => {
                self.write_errors += 1;
                if self.write_errors == 1 {
                    env.log("multi_gx_write_error", json!({"error": e}), None);
                }
                if self.write_errors >= OFFLINE_AFTER_ERRORS {
                    self.set_available(env, Some(false), &c.host, Some(&e));
                }
            }
        }
    }
}

/// Node `inverterReleaseState(cfg)` (gate/legacy.js): `open` | `profileInvalid` | `setupIncomplete`.
pub fn release_state(cfg: &Value) -> &'static str {
    let ws = prop(Some(cfg), "writeSafety");
    if prop(ws, "ok") != Some(&Value::Bool(false)) {
        return "open";
    }
    if prop(ws, "reason") == Some(&json!("manufacturer_profile_error")) { "profileInvalid" } else { "setupIncomplete" }
}
