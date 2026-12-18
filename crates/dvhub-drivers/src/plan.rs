//! Leseplan aus der effektiven Config (Node: `pollMeter()` in polling.js).

use crate::point_read::Conf;
use dvhub_config::EffectiveConfig;
use dvhub_config::js::{nullish, prop, to_js_string, to_number, truthy};
use dvhub_config::profile::{MeterConf, PointConf};
use dvhub_io::modbus::{Pacing, PacingRule, ReadRequest, RtuRule};
use dvhub_types::js::math_round;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Reihenfolge der `pollPoint`-Aufrufe in `Promise.all` (polling.js @ 8c0f34ea). Sie bestimmt die Reihenfolge
/// in der Modbus-Warteschlange und damit das Zeitverhalten auf dem GX. Die vier Gerätegrenzen (E13) liest Node nur
/// und zeigt sie an; ohne Punkt im Profil wird nichts gelesen.
pub const POINT_ORDER: [&str; 19] = [
    "soc",
    "batteryPowerW",
    "pvPowerW",
    "acPvL1W",
    "acPv2L1W",
    "acPv2L2W",
    "acPv2L3W",
    "acPvL2W",
    "acPvL3W",
    "gridSetpointW",
    "minSocPct",
    "activeSocLimitPct",
    "maxDischargeW",
    "acInputLimitA",
    "selfConsumptionW",
    "deviceMaxChargeW",
    "deviceMaxDischargeW",
    "deviceMaxChargeA",
    "deviceMaxDischargeA",
];

/// PV-Felder, deren Wert beim Abschalten verworfen wird (`PV_POINT_FIELDS`).
pub const PV_POINT_FIELDS: [&str; 7] = ["pvPowerW", "acPvL1W", "acPvL2W", "acPvL3W", "acPv2L1W", "acPv2L2W", "acPv2L3W"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Modbus,
    Mqtt,
}

#[derive(Debug, Clone)]
pub struct PollPlan {
    pub transport: TransportKind,
    pub meter: Option<MeterConf>,
    /// Punkte in Node-Reihenfolge; `None` = Punkt fehlt in `cfg.points` (Node: `pollPoint(name, undefined)`).
    pub points: Vec<(String, Option<PointConf>)>,
    /// DV-Rücklesungen 2707/2708 (`buildDvControlReadbackPolls`), FC 3, eine Adresse.
    pub dv_readbacks: Vec<(String, PointConf)>,
    /// Lese-Config je Punkt (auch DV-Rücklesungen) als JSON wie in Node – Eingabe der Lese-Engine
    /// ([`crate::point_read`]).
    pub point_confs: BTreeMap<String, Arc<Conf>>,
    /// Zähler-Config als JSON (Layouts, `combine`, Phasen, Ersatzregister).
    pub meter_conf: Option<Arc<Conf>>,
    /// Netzspannung (nur Victron über Modbus), alle 30 s, erstes Mal nach 10 s.
    pub grid_voltage: Option<ReadBase>,
    pub grid_positive_is_import: bool,
    /// Grundtakt: `meterPollMs` (mindestens 1 s), angehoben auf `victron.requestPacing.minPollIntervalMs` (E7).
    pub poll_ms: u64,
    /// E7: Anfrage-Taktung der Anlagen-Verbindung (für [`dvhub_io::modbus::ClientOptions::pacing`]).
    pub pacing: Option<PacingRule>,
    /// E12: RTU über TCP an der Anlagen-Verbindung (für [`dvhub_io::modbus::ClientOptions::rtu`]).
    pub rtu: Option<RtuRule>,
    /// Sungrow: Anlagen-Verbindung mit den Schreibsenken teilen (für [`dvhub_io::modbus::ClientOptions::shared`]).
    pub shared: Option<(String, u16)>,
    /// E10: Profilblock `victron.identityProbe` (roh, nur Modbus; geprüft wird beim Lauf wie in Node).
    pub identity_probe: Option<Value>,
    /// Anlagen-Verbindung `{host, port, unitId, timeoutMs}` aus `victron` (Zusatzlesungen: Kennungsprobe).
    pub victron_conn: Conf,
    /// Geräteerkennung `identify` (roh; Sungrow: `kind: "sungrow"`, `infoEveryMs`), nur Modbus.
    pub identify: Option<Value>,
    /// `{ "sungrow": cfg.sungrow }` für `resolveSecondInverter` (zweiter WR, nur lesend).
    pub sungrow_cfg: Value,
    /// `Number(cfg.optimizer?.batteryCapacityWh) || 0` (Master-Kapazität der System-SoC-Gewichtung).
    pub master_capacity_wh: f64,
    /// `Number(cfg.victron?.telemetryMaxAgeMs ?? 90000)` (Halten der Sungrow-Systemlast).
    pub telemetry_max_age_ms: f64,
    /// Netzspannung vom Sungrow-WR (5019–5021, 5036; nur Hersteller `sungrow` über Modbus mit Host), alle 30 s.
    pub grid_voltage_sungrow: Option<ReadBase>,
    /// Schlüsselreihenfolge von `cfg.points` (Reihenfolge der SunSpec-Scan-Gruppen wie `Object.entries`).
    pub points_key_order: Vec<String>,
    /// Schreibziele (`controlWrite`), die noch auf den SunSpec-Scan warten (Node scannt sie mit; aufgelöst nur
    /// gemerkt – Schreiben ist M3).
    pub sunspec_write_slots: Vec<(String, Conf)>,
    /// `cfg.points.mppt` roh (Model-160-PV-Strings, `derive: "m160_mppt"`, 84694cce).
    pub mppt_conf: Option<Arc<Conf>>,
    /// `cfg.manufacturer` roh (Schlüssel der Kennungsregister-Erkennung, `vendor`).
    pub manufacturer: Option<Value>,
}

const PACING_MAX_GAP_MS: f64 = 600_000.0;
const PACING_MAX_CONNECT_DELAY_MS: f64 = 60_000.0;
/// `MAX_BACKOFF_MS` in polling.js: Obergrenze von `minPollIntervalMs`.
const MAX_MIN_POLL_INTERVAL_MS: f64 = 30_000.0;

/// `normalizeModbusPacing(raw)` (transport-modbus.js @ 8c0f34ea): ungültige oder fehlende Werte gelten als aus (0);
/// alles aus → `None`. `minPollIntervalMs` gehört nicht dazu (liest der Poller).
pub fn normalize_pacing(raw: Option<&Value>) -> Option<Pacing> {
    let Some(Value::Object(m)) = raw else { return None };
    let ms = |k: &str, max: f64| {
        let n = to_number(m.get(k));
        if n.is_finite() && n > 0.0 { math_round(n).min(max) as u64 } else { 0 }
    };
    let min_request_gap_ms = ms("minRequestGapMs", PACING_MAX_GAP_MS);
    let connect_delay_ms = ms("connectDelayMs", PACING_MAX_CONNECT_DELAY_MS);
    let cap = to_number(m.get("maxRegistersPerRequest"));
    // 125 = Grenze des Modbus-Lesebefehls; darüber gibt es nichts zu begrenzen.
    let max_registers_per_request = if cap.fract() == 0.0 && (1.0..125.0).contains(&cap) { cap as u16 } else { 0 };
    let p = Pacing { min_request_gap_ms, connect_delay_ms, max_registers_per_request };
    (p != Pacing::default()).then_some(p)
}

/// `modbusPacingFromConfig(getCfg)` (transport-modbus.js): die Taktung des Profils gilt nur für die Anlagen-Verbindung
/// `String(victron.host ?? '')` : `Number(victron.port)`, nie bei MQTT, nicht ohne `requestPacing`. Ein Port, der keine
/// TCP-Portnummer ist, trifft keine Anfrage.
pub fn pacing_rule(victron: Option<&Value>) -> Option<PacingRule> {
    let v = victron.filter(|v| truthy(Some(v)))?;
    if prop(Some(v), "transport").and_then(Value::as_str) == Some("mqtt") || !truthy(prop(Some(v), "requestPacing")) {
        return None;
    }
    let pacing = normalize_pacing(prop(Some(v), "requestPacing"))?;
    let host = prop(Some(v), "host");
    let host = if nullish(host) { String::new() } else { to_js_string(host) };
    let port = to_number(prop(Some(v), "port"));
    (port.fract() == 0.0 && (0.0..=65535.0).contains(&port)).then_some(PacingRule { host, port: port as u16, pacing })
}

/// `modbusFramingFromConfig` + `normalizeModbusFraming` (transport-modbus.js E12): RTU über TCP nur für
/// `victron.host:victron.port`, nie bei MQTT, nur mit `framing` (Text, getrimmt, ohne Groß-/Kleinschreibung)
/// = `rtu-over-tcp`.
pub fn rtu_rule(victron: Option<&Value>) -> Option<RtuRule> {
    let v = victron.filter(|v| truthy(Some(v)))?;
    if prop(Some(v), "transport").and_then(Value::as_str) == Some("mqtt") {
        return None;
    }
    let framing = prop(Some(v), "framing").and_then(Value::as_str)?;
    if dvhub_config::js::trim(framing).to_lowercase() != "rtu-over-tcp" {
        return None;
    }
    let host = prop(Some(v), "host");
    let host = if nullish(host) { String::new() } else { to_js_string(host) };
    let port = to_number(prop(Some(v), "port"));
    (port.fract() == 0.0 && (0.0..=65535.0).contains(&port)).then_some(RtuRule { host, port: port as u16 })
}

/// Sungrow-Wechselrichter, die lesen **und** schreiben auf einer Verbindung brauchen: das WiNet-S-Modul bedient nur eine
/// Modbus-TCP-Verbindung zur Zeit. Hält der Poller sie offen, käme keine Vorgabe an. Anlagen-Verbindung und zweiter WR.
fn sungrow_links(cfg: &Value) -> (Option<(String, u16)>, Option<(String, u16)>) {
    if cfg.get("manufacturer").and_then(Value::as_str) != Some("sungrow") {
        return (None, None);
    }
    let port = |p: f64| (p.fract() == 0.0 && (1.0..=65535.0).contains(&p)).then_some(p as u16);
    let v = cfg.get("victron").filter(|v| v.get("transport").and_then(Value::as_str) != Some("mqtt"));
    let main = v.and_then(|v| Some((v.get("host")?.as_str()?.to_string(), port(to_number(v.get("port")))?)));
    let s = crate::sungrow::resolve_second_inverter(cfg);
    let second = if s.enabled { port(s.port).map(|p| (s.host, p)) } else { None };
    (main, second)
}

/// Regeln aller Verbindungen der Anlage aus der wirksamen Konfig. Jeder Client, der mit dem Poller oder den Schreibsenken
/// auf einer Verbindung liegen soll, nimmt diese: verschiedene Regeln bauen die Verbindung gegenseitig ab.
pub fn link_rules(cfg: &Value) -> dvhub_io::modbus::LinkRules {
    let v = cfg.get("victron");
    let (main, second) = sungrow_links(cfg);
    dvhub_io::modbus::LinkRules {
        pacing: pacing_rule(v).into_iter().collect(),
        rtu: rtu_rule(v).into_iter().collect(),
        shared: main.into_iter().chain(second).collect(),
    }
}

/// `profileMinPollIntervalMs(cfg)` (polling.js): `victron.requestPacing.minPollIntervalMs`, gerundet, höchstens 30 s.
pub fn min_poll_interval_ms(victron: Option<&Value>) -> u64 {
    let n = to_number(prop(prop(victron, "requestPacing"), "minPollIntervalMs"));
    if n.is_finite() && n > 0.0 { math_round(n).min(MAX_MIN_POLL_INTERVAL_MS) as u64 } else { 0 }
}

/// Verbindungsdaten für Zusatzlesungen.
#[derive(Debug, Clone)]
pub struct ReadBase {
    pub host: String,
    pub port: u16,
    pub unit_id: u8,
    pub timeout_ms: u64,
}

impl ReadBase {
    pub fn req(&self, fc: u8, address: u16, quantity: u16) -> ReadRequest {
        ReadRequest {
            host: self.host.clone(),
            port: self.port,
            unit_id: self.unit_id,
            fc,
            address,
            quantity,
            timeout_ms: Some(self.timeout_ms),
        }
    }
}

/// Lese-Anfrage für einen Punkt (Node übergibt `conf` direkt an `mbRequest`).
pub fn point_request(conf: &PointConf) -> Option<ReadRequest> {
    Some(ReadRequest {
        host: conf.conn.host.clone().unwrap_or_default(),
        port: conf.conn.port.unwrap_or(502),
        unit_id: conf.conn.unit_id.unwrap_or(0),
        fc: conf.fc?,
        address: conf.address?,
        quantity: conf.quantity.unwrap_or(1),
        timeout_ms: conf.conn.timeout_ms,
    })
}

pub fn meter_request(m: &MeterConf, quantity_override: Option<u16>) -> Option<ReadRequest> {
    Some(ReadRequest {
        host: m.conn.host.clone().unwrap_or_default(),
        port: m.conn.port.unwrap_or(502),
        unit_id: m.conn.unit_id.unwrap_or(0),
        fc: m.fc?,
        address: m.address?,
        quantity: quantity_override.or(m.quantity).unwrap_or(1),
        timeout_ms: m.conn.timeout_ms,
    })
}

/// Leseplan bauen. Ein unlesbarer Config-Block bricht ab (Treiber startet nicht), statt still mit
/// Vorgaben weiterzulaufen.
pub fn build_plan(cfg: &EffectiveConfig) -> Result<PollPlan, dvhub_config::effective::ViewError> {
    let t = cfg.transport()?;
    let transport = if t.transport.as_deref() == Some("mqtt") { TransportKind::Mqtt } else { TransportKind::Modbus };
    let pts = cfg.points()?;
    let points = POINT_ORDER.iter().map(|n| ((*n).to_string(), pts.get(*n).cloned())).collect();
    let mut point_confs: BTreeMap<String, Arc<Conf>> = BTreeMap::new();
    if let Some(Value::Object(raw)) = cfg.get("points") {
        for n in POINT_ORDER {
            if let Some(Value::Object(c)) = raw.get(n) {
                point_confs.insert(n.to_string(), Arc::new(c.clone()));
            }
        }
    }
    // buildDvControlReadbackPollConfig: nur aktivierte Punkte mit Adresse > 0, FC 3, 1 Register.
    let mut dv_readbacks = Vec::new();
    for name in ["feedExcessDcPv", "dontFeedExcessAcPv"] {
        let Some(w) = cfg.dv_control_point(name)? else { continue };
        let Some(addr) = w.address.filter(|a| *a > 0) else { continue };
        if !w.enabled {
            continue;
        }
        let conn = dvhub_config::profile::Conn {
            host: w.conn.host.clone().or_else(|| t.host.clone()),
            port: w.conn.port.or(t.port),
            unit_id: w.conn.unit_id.or(t.unit_id),
            timeout_ms: w.conn.timeout_ms.or(t.timeout_ms),
        };
        let rb = PointConf {
            enabled: true,
            fc: Some(3),
            address: Some(addr),
            quantity: Some(1),
            scale: Some(1.0),
            offset: Some(0.0),
            conn,
            ..Default::default()
        };
        if let Ok(Value::Object(c)) = serde_json::to_value(&rb) {
            point_confs.insert(name.to_string(), Arc::new(c));
        }
        dv_readbacks.push((name.to_string(), rb));
    }
    // sourceOf (grid-voltage.js): nur Victron über Modbus mit Host; Frist victron.timeoutMs, sonst 1500.
    let has_host = t.host.as_deref().is_some_and(|h| !h.is_empty());
    let grid_voltage = (transport == TransportKind::Modbus && cfg.manufacturer() == "victron" && has_host).then(|| ReadBase {
        host: t.host.clone().unwrap_or_default(),
        port: t.port.unwrap_or(502),
        unit_id: t.unit_id.filter(|u| *u >= 1 && *u <= 247).unwrap_or(100),
        timeout_ms: t.timeout_ms.unwrap_or(1500),
    });
    let victron = cfg.get("victron");
    let identity_probe =
        if transport == TransportKind::Modbus { prop(victron, "identityProbe").filter(|v| !v.is_null()).cloned() } else { None };
    let mut victron_conn = Conf::new();
    for k in ["host", "port", "unitId", "timeoutMs"] {
        if let Some(v) = prop(victron, k) {
            victron_conn.insert(k.into(), v.clone());
        }
    }
    let identify = if transport == TransportKind::Modbus { cfg.get("identify").filter(|v| !v.is_null()).cloned() } else { None };
    let sungrow_cfg = serde_json::json!({ "sungrow": cfg.get("sungrow").cloned().unwrap_or(Value::Null) });
    let cap = to_number(prop(cfg.get("optimizer"), "batteryCapacityWh"));
    let master_capacity_wh = if cap == 0.0 || cap.is_nan() { 0.0 } else { cap };
    let telemetry_max_age_ms = match prop(victron, "telemetryMaxAgeMs") {
        None | Some(Value::Null) => 90_000.0,
        v => to_number(v),
    };
    // readSungrowGridVoltage: Unit 1…247 (sonst 1), Port `|| 502`, Frist `|| 1500`.
    let grid_voltage_sungrow = (transport == TransportKind::Modbus && cfg.manufacturer() == "sungrow" && has_host).then(|| {
        let unit = to_number(prop(victron, "unitId"));
        let port = to_number(prop(victron, "port"));
        let tmo = to_number(prop(victron, "timeoutMs"));
        ReadBase {
            host: t.host.clone().unwrap_or_default(),
            port: if port.fract() == 0.0 && (1.0..=65535.0).contains(&port) { port as u16 } else { 502 },
            unit_id: if unit.fract() == 0.0 && (1.0..=247.0).contains(&unit) { unit as u8 } else { 1 },
            timeout_ms: if tmo.is_finite() && tmo > 0.0 { tmo as u64 } else { 1500 },
        }
    });
    let points_key_order = match cfg.get("points") {
        Some(Value::Object(raw)) => raw.keys().cloned().collect(),
        _ => Vec::new(),
    };
    let sunspec_write_slots = match cfg.get("controlWrite") {
        Some(Value::Object(cw)) => cw
            .iter()
            .filter_map(|(n, c)| match c {
                Value::Object(c) if crate::point_read::awaits_sunspec(c) => Some((n.clone(), c.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let meter = cfg.meter()?;
    let meter_conf = match cfg.get("meter") {
        Some(Value::Object(m)) => Some(Arc::new(m.clone())),
        _ => None,
    };
    Ok(PollPlan {
        transport,
        meter,
        points,
        dv_readbacks,
        point_confs,
        meter_conf,
        grid_voltage,
        grid_positive_is_import: cfg.grid_positive_is_import(),
        // effectivePollIntervalMs: max(meterPollMs, minPollIntervalMs des Profils) – hebt an, senkt nie.
        poll_ms: cfg.meter_poll_ms().max(min_poll_interval_ms(cfg.get("victron"))),
        pacing: pacing_rule(victron),
        rtu: rtu_rule(victron),
        shared: cfg.get("").and_then(|c| sungrow_links(c).0),
        identity_probe,
        victron_conn,
        identify,
        sungrow_cfg,
        master_capacity_wh,
        telemetry_max_age_ms,
        grid_voltage_sungrow,
        points_key_order,
        sunspec_write_slots,
        mppt_conf: match prop(cfg.get("points"), "mppt") {
            Some(Value::Object(m)) => Some(Arc::new(m.clone())),
            _ => None,
        },
        manufacturer: cfg.get("manufacturer").cloned(),
    })
}

impl PollPlan {
    /// Zahl der Modbus-Anfragen eines normalen Durchlaufs ohne `pollEveryMs`-Punkte (Lastangabe, Näherung: je Punkt
    /// eine Anfrage, `combine` je Eintrag bzw. eine mit `combineBlock`). SunSpec-Punkte zählen schon vor dem Scan mit,
    /// dazu der M160-Block. Skalenfaktor- und Richtungs-Nachlesungen zählen nicht.
    pub fn requests_per_cycle(&self) -> usize {
        let meter = usize::from(self.meter.is_some());
        let pts: usize = self
            .points
            .iter()
            .filter_map(|(n, c)| c.as_ref().map(|c| (n, c)))
            .filter(|(_, c)| c.enabled && c.poll_every_ms.unwrap_or(0.0) <= 0.0)
            .map(|(n, c)| match self.point_confs.get(n).and_then(|j| j.get("combine")) {
                Some(Value::Array(terms)) => {
                    let block = self.point_confs.get(n).and_then(|j| j.get("combineBlock")) == Some(&Value::Bool(true));
                    if block { 1 } else { terms.len() }
                }
                _ => usize::from(c.address.is_some() || c.sunspec.is_some()),
            })
            .sum();
        let m160 =
            self.points.iter().any(|(n, c)| n == "batteryPowerW" && c.as_ref().and_then(|c| c.derive.as_deref()) == Some("m160_battery"));
        meter + pts + usize::from(m160) + self.dv_readbacks.len()
    }
}
