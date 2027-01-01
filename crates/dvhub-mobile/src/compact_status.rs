//! Kompakter Live-Stand für die Handy-App (`live`, Briefkasten `latest`) – `buildCompactStatus` und
//! `buildControlsSummary` aus `services/installer-portal-client.js` @84694cce.
//!
//! Node baut ihn aus dem Laufzeit-Status (`getCachedRuntimeStatusPayload`); hier aus den Zustandsscheiben
//! ([`dvhub_core::StateHub::status_map`]). Die Datei gehört in Node zu `dvhub-ops` (Installateurs-Portal); `dvhub-mobile` braucht sie für
//! die App und hält die Umsetzung hier (Abweichung A-P17-5: `dvhub-ops` kann sie über einen Port mitnutzen).
//!
//! Lücken ohne Port (A-P17-6): `feedInLimit.limitW`/`sources` (Node `ctx.feedInLimit.effective()`/
//! `sources()`), `version` (Node `ctx.getAppVersion().versionLabel`) – kommen über [`Extras`].

use dvhub_core::Ctx;
use serde_json::{Map, Value, json};

fn is_obj(v: Option<&Value>) -> bool {
    v.is_some_and(Value::is_object)
}

fn obj(v: Option<&Value>) -> &Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    v.and_then(Value::as_object).unwrap_or_else(|| EMPTY.get_or_init(Map::new))
}

/// `isNum(v)`.
fn is_num(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) if s.is_empty() => false,
        Some(x) => dvhub_config::js::to_number(Some(x)).is_finite(),
    }
}

fn number(v: Option<&Value>) -> f64 {
    dvhub_config::js::to_number(v)
}

/// JS `Math.round` (halbe nach +∞).
pub fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

fn num0(v: Option<&Value>) -> Value {
    if is_num(v) { dvhub_config::js::num(js_round(number(v))) } else { Value::Null }
}

/// `roundEur(v)`.
fn round_eur(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(s)) if s.is_empty() => Value::Null,
        Some(x) => {
            let n = number(Some(x));
            if n.is_finite() { dvhub_config::js::num(js_round(n * 100.0) / 100.0) } else { Value::Null }
        }
    }
}

fn get<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut cur = v;
    for k in path {
        cur = cur.as_object()?.get(*k)?;
    }
    Some(cur)
}

fn truthy(v: Option<&Value>) -> bool {
    dvhub_config::js::truthy(v)
}

use dvhub_types::jsvalue::is_true;

fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

/// `a ?? b`.
fn nn<'a>(a: Option<&'a Value>, b: Option<&'a Value>) -> Option<&'a Value> {
    match a {
        None | Some(Value::Null) => b,
        x => x,
    }
}

fn or_null(v: Option<&Value>) -> Value {
    nn(v, None).cloned().unwrap_or(Value::Null)
}

/// Was nicht aus Zustand und Konfig kommt.
#[derive(Debug, Clone, Default)]
pub struct Extras {
    pub version: Option<String>,
    pub feed_in_limit_w: Option<f64>,
    pub feed_in_sources: Option<Value>,
    /// `ctx.supportTunnel?.liteStatus?.().open` – je Aufruf gefragt, keine Zustandsscheibe.
    pub support_tunnel_open: bool,
}

impl Extras {
    /// Version (`getAppVersion().versionLabel`, leer = `None`) und Einspeisegrenze samt Quellen
    /// (`ctx.feedInLimit.effective()/sources()`) aus dem laufenden System.
    pub fn from_ctx(ctx: &Ctx) -> Self {
        let version = dvhub_core::app_version::app_version(&ctx.paths.public_dir)
            .get("versionLabel")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let hooks = ctx.ports.feed_in_limit.get();
        Self {
            version,
            feed_in_limit_w: hooks.effective_limit_w(),
            feed_in_sources: Some(hooks.limit_sources()),
            support_tunnel_open: crate::app_services::app_services(ctx).support_tunnel_open(),
        }
    }
}

const MANUFACTURER_LABELS: &[(&str, &str)] = &[
    ("victron", "Victron"),
    ("bridge-mqtt", "Universal (MQTT-Bridge)"),
    ("dvhub-mqtt", "Universal (DVhub-MQTT: HA/Loxone)"),
    ("fronius", "Fronius GEN24"),
    ("deye-lv", "Deye SUN-…SG04LP3 (LV, 3-phasig)"),
    ("sungrow", "Sungrow SH Hybrid"),
    ("deye-hp3", "Deye SUN-…SG01HP3 (HV, 3-phasig) — Anzeige, Abregelung, Akku"),
    ("deye-lp1", "Deye SUN-…LP1 (LV, 1-phasig) — Anzeige + Abregelung"),
    ("e3dc", "E3/DC S10 — nur Anzeige"),
    ("solis", "Solis Hybrid — Anzeige, Abregelung, Akku"),
    ("sofar", "SOFAR HYD — Anzeige, Abregelung, Akku"),
    ("foxess-h1", "FoxESS H1/AC1 — nur Anzeige"),
    ("foxess-h1-steuerung", "FoxESS H1 mit Akku-Steuerung (Beta)"),
    ("huawei-sun2000", "Huawei SUN2000 + LUNA2000 — Anzeige, Abregelung, Akku"),
    ("goodwe-et", "GoodWe ET/EH/BT/BH — Anzeige, Abregelung, Akku"),
    ("kostal-plenticore", "Kostal PLENTICORE / PIKO IQ — Anzeige, Abregelung, Akku"),
    ("solax-g4", "SolaX X1/X3-Hybrid G4 — Anzeige, Abregelung, Akku"),
    ("lg-ess-home", "LG ESS Home 8/10 — nur Anzeige"),
    ("solaredge-storedge", "SolarEdge StorEdge — Anzeige, Abregelung, Akku"),
    ("alphaess-smile", "AlphaESS SMILE — Anzeige, Abregelung, Akku"),
    ("growatt-sph", "Growatt SPH — Anzeige, Abregelung, Akku"),
    ("sma-speedwire", "SMA Speedwire (STP Smart Energy, SBS, SB/STP) — nur Anzeige"),
    ("sma-speedwire-steuerung", "SMA Speedwire mit Akku-Steuerung (Beta)"),
    ("sma-ennexos", "SMA ennexOS (STP X, STPS X, SBSE) — nur Anzeige"),
    ("sma-sunny-island", "SMA Sunny Island — nur Anzeige"),
];

fn provider_info(cfg: &Value) -> Value {
    let id = str_of(cfg.get("manufacturer")).filter(|s| !s.is_empty()).unwrap_or("victron");
    let label = MANUFACTURER_LABELS.iter().find(|(k, _)| *k == id).map_or(id, |(_, l)| l);
    json!({ "id": id, "label": label })
}

fn grid_meter_info(cfg: &Value, payload: &Map<String, Value>) -> Value {
    let ms = obj(cfg.get("meterSource"));
    let mode = str_of(ms.get("mode")).filter(|s| !s.is_empty()).unwrap_or("profile");
    let bridge = str_of(get(cfg, &["victron", "transport"])) == Some("mqtt");
    let label = str_of(ms.get("label")).map(str::trim).filter(|s| !s.is_empty()).map(|s| dvhub_config::js::utf16_prefix(s, 80));
    let live = if is_obj(payload.get("meter")) { json!(get(&payload["meter"], &["ok"]) != Some(&Value::Bool(false))) } else { Value::Null };
    json!({ "source": if bridge { "bridge" } else { "profile" }, "mode": mode, "externalConfigured": mode != "profile", "label": label, "live": live })
}

fn control_mode_info(cfg: &Value, ctrl: &Value, payload: &Map<String, Value>, v: &Value, read_only: bool) -> Value {
    let paused = is_true(ctrl.get("discretionaryWritesPaused"));
    let cw = obj(cfg.get("controlWrite"));
    let dvc = obj(cfg.get("dvControl"));
    let gsp = cw.get("gridSetpointW");
    let setpoint_writable = is_true(gsp.and_then(|g| g.get("enabled")));
    let emulate = str_of(gsp.and_then(|g| g.get("emulate")));
    let sungrow_emu = emulate == Some("sungrow-ems");
    let act_emu = if setpoint_writable && !sungrow_emu { emulate } else { None };
    // `batteryActuators`: wie Node zuerst `ctrl.batteryActuators`; fehlt es (Rust schreibt den Stand in die eigene
    // Scheibe `Slice::BatteryActuators`, die `status_map` hier positionsgleich trägt), ist die Scheibe der Rückfall.
    let act_st = act_emu
        .and_then(|a| nn(ctrl.get("batteryActuators"), payload.get("batteryActuators")).and_then(|b| b.get(a)))
        .filter(|x| x.is_object());
    let act_err = str_of(act_st.and_then(|a| a.get("error"))).unwrap_or("");
    let zero_feed_in = is_true(dvc.get("zeroFeedIn").and_then(|z| z.get("enabled")));
    let ems = get(&Value::Object(payload.clone()), &["ctrl", "sungrowEms"])
        .filter(|e| e.is_object())
        .cloned()
        .or_else(|| ctrl.get("sungrowEms").filter(|e| e.is_object()).cloned());
    let ems_err = ems.as_ref().and_then(|e| str_of(e.get("error"))).unwrap_or("").to_string();
    let manufacturer = str_of(cfg.get("manufacturer"));
    let (kind, detail) = if sungrow_emu || manufacturer == Some("sungrow") {
        let cm = str_of(get(cfg, &["sungrow", "controlMode"]));
        let two = str_of(get(cfg, &["sungrow", "secondInverter", "host"])).is_some_and(|h| !h.trim().is_empty());
        let cfg_mode = match cm {
            Some("forced") => "forced",
            Some("external") => "external",
            _ if two => "forced",
            _ => "external",
        };
        let mode =
            ems.as_ref().and_then(|e| str_of(e.get("controlMode"))).filter(|m| *m == "forced" || *m == "external").unwrap_or(cfg_mode);
        let e = ems.as_ref();
        (
            "sungrow-ems",
            json!({
                "mode": mode,
                "emsModeValue": if mode == "forced" { 2 } else { 3 },
                "owns": e.map_or(Value::Null, |e| json!(is_true(e.get("owns")))),
                "foreign": e.map_or(Value::Null, |_| json!(ems_err.contains("foreign_ems_mode"))),
                "heartbeatSupported": e.map_or(Value::Null, |e| or_null(e.get("heartbeatSupported"))),
                "heartbeatTimeoutS": num0(nn(e.and_then(|e| e.get("heartbeatTimeoutS")), get(cfg, &["sungrow", "heartbeatTimeoutS"]))),
            }),
        )
    } else if let Some(a) = act_emu {
        (
            "battery-actuator",
            json!({ "actuator": a, "owns": act_st.map_or(Value::Null, |s| json!(is_true(s.get("owns")))),
                    "foreign": act_st.map_or(Value::Null, |_| json!(act_err.contains("foreign_control"))) }),
        )
    } else if zero_feed_in || manufacturer == Some("fronius") || manufacturer == Some("deye-lv") {
        (
            "battery-regulation",
            json!({ "zeroFeedIn": zero_feed_in, "feedExcessDcPv": is_true(get(&Value::Object(dvc.clone()), &["feedExcessDcPv", "enabled"])),
                    "dontFeedExcessAcPv": is_true(get(&Value::Object(dvc.clone()), &["dontFeedExcessAcPv", "enabled"])) }),
        )
    } else if setpoint_writable {
        ("ess-setpoint", json!({ "gridSetpointW": num0(v.get("gridSetpointW")) }))
    } else {
        ("read-only", json!({}))
    };
    let dv_enabled = dvc.get("enabled") != Some(&Value::Bool(false));
    let writes = if kind == "read-only" || read_only || paused {
        false
    } else {
        match kind {
            "sungrow-ems" => ems_err.is_empty(),
            "battery-actuator" => {
                act_err.is_empty()
                    && act_st
                        .is_none_or(|s| s.get("configured") != Some(&Value::Bool(false)) && s.get("lockout").is_none_or(Value::is_null))
            }
            "battery-regulation" => dv_enabled,
            _ => true,
        }
    };
    json!({ "kind": kind, "writes": writes, "paused": paused, "readOnly": read_only, "dvControl": dv_enabled, "detail": detail })
}

fn topology_info(cfg: &Value, ctrl: &Value, payload: &Map<String, Value>, v: &Value) -> Value {
    let pv = Value::Object(payload.clone());
    let ems = get(&pv, &["ctrl", "sungrowEms"]).filter(|e| e.is_object()).or_else(|| ctrl.get("sungrowEms").filter(|e| e.is_object()));
    let paused = is_true(ctrl.get("discretionaryWritesPaused"));
    let ems_err = ems.and_then(|e| str_of(e.get("error"))).unwrap_or("");
    let steering = !paused && ems_err.is_empty();
    let sg2 = get(cfg, &["sungrow", "secondInverter"]).filter(|x| x.is_object());
    let sg2_cfg =
        str_of(cfg.get("manufacturer")) == Some("sungrow") && sg2.and_then(|s| str_of(s.get("host"))).is_some_and(|h| !h.trim().is_empty());
    let g2 = |k: &str| sg2.and_then(|s| s.get(k));
    if sg2_cfg {
        let s2 = v.get("sungrowSecond").filter(|x| x.is_object());
        let split = ems.and_then(|e| get(e, &["decision", "split"])).filter(|x| x.is_object());
        let online = s2.map_or(Value::Null, |s| match s.get("online") {
            Some(Value::Bool(b)) => json!(b),
            _ => Value::Null,
        });
        let slave_commanded = split.is_some_and(|s| str_of(s.get("strategy")) != Some("master-only")) && steering;
        let ratio = if is_num(g2("ratioMasterPct")) { js_round(number(g2("ratioMasterPct"))).clamp(0.0, 100.0) } else { 50.0 };
        let s2g = |k: &str| s2.and_then(|s| s.get(k));
        return json!({
            "multiDevice": true, "kind": "sungrow-dual", "deviceCount": 2,
            "split": {
                "active": split.is_some() && online == Value::Bool(true) && steering,
                "blocked": online == Value::Bool(false),
                "strategyCharge": or_null(nn(s2g("strategyCharge"), g2("strategyCharge"))),
                "strategyDischarge": or_null(nn(s2g("strategyDischarge"), g2("strategyDischarge"))),
                "strategyActive": or_null(split.and_then(|s| s.get("strategy"))),
                "masterW": num0(split.and_then(|s| s.get("masterW"))),
                "slaveW": num0(split.and_then(|s| s.get("slaveW"))),
                "ratioMasterPct": dvhub_config::js::num(ratio),
            },
            "devices": [
                { "role": "master", "controlled": steering,
                  "socPct": num0(nn(v.get("sungrowMasterSocPct"), v.get("soc"))),
                  "batteryPowerW": num0(nn(v.get("sungrowMasterBatteryW"), v.get("batteryPowerW"))),
                  "pvPowerW": num0(nn(v.get("sungrowMasterPvW"), nn(v.get("pvPowerW"), v.get("pvTotalW")))) },
                { "role": "slave", "online": online, "controlled": slave_commanded,
                  "socPct": num0(s2g("socPct")), "batteryPowerW": num0(s2g("batteryPowerW")), "pvPowerW": num0(s2g("pvPowerW")),
                  "ratedW": num0(s2g("bdcRatedW")), "capacityWh": num0(g2("batteryCapacityWh")), "maxChargeW": num0(g2("maxChargeW")),
                  "maxDischargeW": num0(g2("maxDischargeW")),
                  "pvKwp": if is_num(g2("pvKwp")) { dvhub_config::js::num(number(g2("pvKwp"))) } else { Value::Null },
                  "runningState": or_null(s2g("runningStateText")) },
            ],
        });
    }
    let mg_cfg = cfg.get("multiGx").filter(|x| x.is_object());
    let mg_host = mg_cfg.map(|m| dvhub_config::js::to_js_string(m.get("host").filter(|h| truthy(Some(h))))).unwrap_or_default();
    let mg_host =
        if mg_cfg.and_then(|m| m.get("host")).is_some_and(|h| truthy(Some(h))) { mg_host.trim().to_string() } else { String::new() };
    let mg = payload.get("multiGx").filter(|x| x.is_object());
    if let Some(mg) = mg.filter(|m| is_true(m.get("enabled")) && !mg_host.is_empty()) {
        let online = match mg.get("online") {
            Some(Value::Bool(b)) => json!(b),
            _ => Value::Null,
        };
        let active = online == Value::Bool(true) && !paused && nn(mg.get("setpointW"), None).is_some();
        let mc = |k: &str| mg_cfg.and_then(|m| m.get(k));
        return json!({
            "multiDevice": true, "kind": "second-gx", "deviceCount": 2,
            "split": { "active": active, "blocked": str_of(mg.get("reason")) == Some("follower_offline"), "strategy": "floor-handoff",
                       "sharePct": num0(mg.get("sharePct")), "mainDischargeBlocked": is_true(mg.get("mainDischargeBlocked")) },
            "devices": [
                { "role": "main-gx", "controlled": !paused, "socPct": num0(v.get("soc")), "batteryPowerW": num0(v.get("batteryPowerW")),
                  "pvPowerW": num0(nn(v.get("pvTotalW"), v.get("pvPowerW"))) },
                { "role": "second-gx", "online": online, "controlled": active, "socPct": num0(mg.get("socPct")),
                  "batteryPowerW": num0(mg.get("batteryPowerW")), "setpointW": num0(mg.get("setpointW")),
                  "capacityWh": num0(mc("batteryCapacityWh")), "maxChargeW": num0(mc("maxChargeW")), "maxDischargeW": num0(mc("maxDischargeW")),
                  "minSocPct": num0(mc("minSocPct")), "fallback": or_null(mg.get("reason")) },
            ],
        });
    }
    json!({ "multiDevice": false, "kind": "single", "deviceCount": 1, "split": null, "devices": [] })
}

/// `buildControlsSummary(ctx, payload)`.
pub fn controls_summary(cfg: &Value, payload: &Map<String, Value>, read_only: bool, extras: &Extras) -> Value {
    let ctrl = payload.get("ctrl").cloned().unwrap_or(json!({}));
    let v = payload.get("victron").filter(|x| x.is_object()).cloned().unwrap_or(json!({}));
    let p = payload.get("p14a").filter(|p| truthy(Some(p)));
    let eb = payload.get("eebus").filter(|e| truthy(e.get("enabled")));
    let finite = |x: Option<&Value>| x.and_then(Value::as_f64).filter(|n| n.is_finite());
    let forced_off = is_true(ctrl.get("forcedOff"));
    let dv_limit = finite(ctrl.get("dvLimitPct"));
    let until = if forced_off {
        nn(ctrl.get("offUntil"), None).filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null)
    } else if dv_limit.is_some() {
        ctrl.get("dvLimitUntil").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null)
    } else {
        Value::Null
    };
    let p14a = p.map_or(Value::Null, |p| {
        let relay = p.get("relay").filter(|r| truthy(r.get("enabled"))).map_or(Value::Null, |r| {
            let lvl = nn(r.get("level"), None);
            json!({ "level": or_null(lvl), "dimmed": lvl.is_some() && dvhub_config::js::strict_eq(lvl, r.get("activeWhen")) })
        });
        let devices: Vec<Value> = p
            .get("devices")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|d| {
                        let mut m = Map::new();
                        if let Some(k) = d.get("kind") {
                            m.insert("kind".into(), k.clone());
                        }
                        m.insert("name".into(), d.get("name").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null));
                        if let Some(x) = d.get("powerW") {
                            m.insert("powerW".into(), x.clone());
                        }
                        if let Some(x) = d.get("control") {
                            m.insert("control".into(), x.clone());
                        }
                        m.insert("controllable".into(), json!(is_true(d.get("controllable"))));
                        Value::Object(m)
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({
            "active": is_true(p.get("active")), "source": p.get("source").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null),
            "limitW": or_null(p.get("limitW")), "belowPmin": is_true(p.get("belowPmin")),
            "pminW": nn(p.get("pminW"), None).cloned().unwrap_or(json!(0)), "n": nn(p.get("n"), None).cloned().unwrap_or(json!(0)),
            "gzf": nn(p.get("gzf"), None).cloned().unwrap_or(json!(1)), "relay": relay, "devices": devices,
        })
    });
    let eebus = eb.map_or(Value::Null, |e| {
        let grid = e.get("grid").filter(|g| truthy(Some(g)));
        let lp = |k: &str| {
            e.get(k).filter(|x| truthy(Some(x))).map_or(
                Value::Null,
                |x| json!({ "state": x.get("state").cloned().unwrap_or(Value::Null), "limitW": or_null(x.get("limitW")) }),
            )
        };
        json!({
            "status": e.get("status").filter(|x| truthy(Some(x))).cloned().unwrap_or(Value::Null),
            "gridPeer": grid.is_some(),
            "connected": grid.map_or(Value::Null, |g| json!(is_true(g.get("connected")))),
            "lpc": lp("lpc"), "lpp": lp("lpp"),
        })
    });
    json!({
        "provider": provider_info(cfg),
        "gridMeter": grid_meter_info(cfg, payload),
        "controlMode": control_mode_info(cfg, &ctrl, payload, &v, read_only),
        "topology": topology_info(cfg, &ctrl, payload, &v),
        "dv": {
            "profile": if str_of(get(cfg, &["dvInterface", "profile"])) == Some("luox") { "luox" } else { "plexlog" },
            "curtailed": forced_off,
            "limitPct": dv_limit.map_or(Value::Null, dvhub_config::js::num),
            "until": until,
        },
        "negativePrice": {
            "protection": get(cfg, &["dvControl", "negativePriceProtection", "enabled"]) != Some(&Value::Bool(false)),
            "active": is_true(ctrl.get("negativePriceActive")),
        },
        "feedInLimit": {
            "limitW": extras.feed_in_limit_w.map_or(Value::Null, dvhub_config::js::num),
            "sources": extras.feed_in_sources.clone().unwrap_or(json!({})),
            "blocked": is_true(ctrl.get("eebusProductionBlock")),
        },
        "p14a": p14a,
        "eebus": eebus,
    })
}

fn iso_or_null(v: Option<&Value>) -> Value {
    let Some(s) = str_of(v).filter(|s| s.len() <= 30) else { return Value::Null };
    match crate::jsdate::parse(s) {
        Some(ms) => json!(crate::jsdate::iso(ms)),
        None => Value::Null,
    }
}

fn bool_or_null(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Bool(b)) => json!(b),
        _ => Value::Null,
    }
}

/// `compactForcedGuard(ems)`.
pub fn compact_forced_guard(ems: Option<&Value>) -> Option<Value> {
    let g = ems.filter(|e| e.is_object()).and_then(|e| e.get("forcedGuard")).filter(|g| g.is_object())?;
    if g.get("v").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let hb = g.get("heartbeat").filter(|x| x.is_object());
    let hbg = |k: &str| hb.and_then(|h| h.get(k));
    let rel = g.get("lastRelease").filter(|x| x.is_object());
    let fb = g.get("lastFallback").filter(|x| x.is_object());
    let age = rel.and_then(|r| r.get("ageS")).filter(|a| !a.is_null()).map_or(f64::NAN, |a| number(Some(a)));
    let release = rel.filter(|r| !iso_or_null(r.get("at")).is_null()).map_or(Value::Null, |r| {
        json!({ "at": iso_or_null(r.get("at")),
                "ageS": if age.is_finite() && (0.0..1e7).contains(&age) { dvhub_config::js::num(js_round(age)) } else { Value::Null },
                "modeWritten": is_true(r.get("modeWritten")), "delivered": is_true(r.get("delivered")) })
    });
    let fallback = fb
        .filter(|f| matches!(str_of(f.get("cause")), Some("watchdog" | "probable" | "unknown")) && !iso_or_null(f.get("at")).is_null())
        .map_or(Value::Null, |f| json!({ "cause": f["cause"], "at": iso_or_null(f.get("at")) }));
    Some(json!({
        "v": 1, "at": iso_or_null(g.get("at")),
        "heartbeat": { "dataOk": bool_or_null(hbg("dataOk")), "runOk": bool_or_null(hbg("runOk")), "failingSince": iso_or_null(hbg("failingSince")), "alarm": is_true(hbg("alarm")) },
        "lastRelease": release, "lastFallback": fallback,
    }))
}

/// `buildCompactStatus(ctx, now)` aus dem Status-Abbild (`payload` = `/api/status`-Scheiben).
pub fn build_compact_status(cfg: &Value, payload: &Map<String, Value>, now_ms: i64, read_only: bool, extras: &Extras) -> Value {
    let v = payload.get("victron").filter(|x| x.is_object()).cloned().unwrap_or(json!({}));
    let alarms = payload.get("victronAlarms").cloned().unwrap_or(json!({}));
    let last_write = get(&Value::Object(payload.clone()), &["schedule", "lastWrite"]).cloned();
    let sent = |k: &str| -> Option<f64> {
        let val = last_write.as_ref().and_then(|l| l.get(k)).and_then(|x| x.get("value"))?;
        if val.is_null() {
            return None;
        }
        let n = number(Some(val));
        n.is_finite().then_some(n)
    };
    let with_source = |dev: Option<&Value>, key: &str| -> (Value, Value) {
        match nn(dev, None) {
            Some(d) => (d.clone(), json!("device")),
            None => sent(key).map_or((Value::Null, Value::Null), |s| (dvhub_config::js::num(s), json!("dvhub"))),
        }
    };
    let (sp, sp_src) = with_source(v.get("gridSetpointW"), "gridSetpointW");
    let (ms, ms_src) = with_source(v.get("minSocPct"), "minSocPct");
    let meter_bad = get(&Value::Object(payload.clone()), &["meter", "ok"]) == Some(&Value::Bool(false));
    let active = alarms.get("active").and_then(Value::as_array).map_or(0, Vec::len);
    let costs = payload.get("costs").cloned().unwrap_or(json!({}));
    let ctrl = payload.get("ctrl").cloned().unwrap_or(json!({}));
    let mut out = json!({
        "ts": crate::jsdate::iso(now_ms),
        "soc": or_null(v.get("soc")),
        "batteryPowerW": or_null(v.get("batteryPowerW")),
        "pvTotalW": or_null(nn(v.get("pvTotalW"), v.get("pvPowerW"))),
        "sungrowMasterSocPct": or_null(v.get("sungrowMasterSocPct")),
        "sungrowSecond": or_null(v.get("sungrowSecond")),
        "gridSetpointW": sp,
        "gridSetpointSource": sp_src,
        "gridImportW": if meter_bad { Value::Null } else { or_null(v.get("gridImportW")) },
        "gridExportW": if meter_bad { Value::Null } else { or_null(v.get("gridExportW")) },
        "loadW": or_null(v.get("selfConsumptionW")),
        "minSocPct": ms,
        "minSocSource": ms_src,
        "alarmsActive": active,
        "alarmsSeverity": alarms.get("severity").filter(|x| truthy(Some(x))).cloned().unwrap_or(json!(0)),
        "alarmsStale": truthy(alarms.get("stale")),
        // Gedrückt zählt sofort, auch wenn der Regler noch auf ein Gerät wartet (nur 1.1).
        "emergencyStop": truthy(ctrl.get("discretionaryWritesPaused"))
            || payload.get("emergencyStop").is_some_and(|e| truthy(e.get("active"))),
        "telemetryFrozen": truthy(get(&v, &["freeze", "active"])),
        "supportTunnelOpen": extras.support_tunnel_open || truthy(get(&Value::Object(payload.clone()), &["supportTunnel", "open"])),
        "todayNetEur": round_eur(costs.get("netEur")),
        "todayRevenueEur": round_eur(costs.get("revenueEur")),
        "todayCostEur": round_eur(costs.get("costEur")),
        "version": extras.version.clone().map_or(Value::Null, Value::String),
        "controls": controls_summary(cfg, payload, read_only, extras),
    });
    // Nur 1.1, nur im Not-Halt mit offener Rücknahme: diese Geräte sind noch nicht zurückgesetzt.
    let release = payload
        .get("emergencyStop")
        .and_then(|e| e.get("release"))
        .filter(|r| r.get("open") == Some(&json!(true)) || r.get("pending") == Some(&json!(true)));
    if let (Some(r), Some(o)) = (release, out.as_object_mut()) {
        o.insert("emergencyStopRelease".into(), r.clone());
    }
    if str_of(cfg.get("manufacturer")) == Some("sungrow") {
        let ems = nn(get(&ctrl, &["sungrowEms"]), payload.get("sungrowEms"));
        if let (Some(g), Some(o)) = (compact_forced_guard(ems), out.as_object_mut()) {
            o.insert("sungrowForcedGuard".into(), g);
        }
    }
    out
}

/// Aus dem Kontext: Konfig + Zustandsscheiben.
pub fn from_ctx(ctx: &Ctx, extras: &Extras) -> Value {
    let cfg = ctx.config.effective();
    let payload = ctx.state.status_map();
    build_compact_status(&cfg, &payload, ctx.clock.now_ms(), ctx.gate.is_read_only(), extras)
}
