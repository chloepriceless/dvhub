//! Modbus-TCP-Server für den Direktvermarkter – Node `modbus-server.js` @84694cce.
//!
//! * Profil Plexlog (Standard): ein gemeinsamer Registerbereich (`state.dvRegs`); FC6/FC16 auf Adresse 0/3 schalten
//!   die DV-Abregelung (`setForcedOff`/`clearForcedOff`); FC4 liest die LUOX-Input-Tabelle.
//! * Profil LUOX/Lumenaza: getrennte Input- (FC4) und Holding-Register (FC3/6/16), Vorgabe in Prozent und Watchdog
//!   ([`crate::dv_interface_luox`]).
//! * Not-Halt: Schreibbefehle (FC 5, 6, 15, 16, 22, 23) bekommen Ausnahme 0x04, nichts wird übernommen; Lesen bleibt.
//! * Was nicht zum Profil passt, kommt ins Protokoll (je Muster höchstens stündlich) – [`crate::dv_profile_check`].
//!   Als Systemhinweis (bis 2 h nach dem letzten Mal) erscheint es nur beim Direktvermarkter und bei fremden
//!   Schreibversuchen. Direktvermarkter ist, wer passende Abfragen regelmäßig stellt (P18-18).
//! * Nur LAN: Positivliste `modbusAllowedClients`, sonst Loopback und RFC 1918.
//! * Port nicht zu öffnen (belegt, < 1024 ohne Recht): Ersatzport 1502, sonst melden.
//!
//! Was dem Kern gehört (`state.ctrl`, Abregelung, LUOX-Vorgabe, Lease, Protokoll, Warnungen), erreicht der Server über
//! [`DvEnv`]. Ein Schreibbefehl wird erst bestätigt, wenn der Kern ihn übernommen hat ([`DvEnv::commit`]). Die Zustände des Servers (`dvRegs`, `dvLuox`, `dvUnknown`,
//! `keepalive.modbusLastQuery`, `modbusListen`) hält er selbst.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::AbortHandle;

use crate::dv_interface_luox::{dv_interface_profile, luox_apply_write, luox_holding_registers, luox_input_registers};
use crate::dv_profile_check::{DvRequest, classify_dv_request};

/// Ersatzport, wenn `modbusListenPort` nicht zu öffnen ist.
pub const MODBUS_FALLBACK_PORT: u16 = 1502;
/// Schreibende Funktionscodes nach Modbus-Spezifikation.
pub const DV_WRITE_FUNCTION_CODES: [u8; 6] = [5, 6, 15, 16, 22, 23];
/// Modbus-Ausnahme 0x04 „Server Device Failure“.
const EXCEPTION_DEVICE_FAILURE: u8 = 0x04;
const DV_UNKNOWN_LOG_MS: f64 = 60.0 * 60.0 * 1000.0;
/// So viele verschiedene Meldungen merkt sich der Server höchstens.
const DV_UNKNOWN_MAX: usize = 200;
const DV_UNKNOWN_WARN_MS: f64 = 2.0 * 60.0 * 60.0 * 1000.0;
/// Direktvermarkter: so viele passende Abfragen, erste und letzte mindestens so weit auseinander.
const DV_CLIENT_MIN_REQUESTS: u32 = 3;
const DV_CLIENT_MIN_SPAN_MS: f64 = 60.0 * 1000.0;
/// So viele Gegenstellen merkt sich der Server höchstens.
const DV_CLIENT_MAX: usize = 16;

/// So lange darf ein Schreibbefehl auf den Kern warten, danach Ausnahme 0x04.
const COMMIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Ein Auftrag des Direktvermarkters an den Kern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DvStep {
    /// `ctx.setForcedOff(reason)`
    ForcedOff(&'static str),
    /// `ctx.clearForcedOff(reason)`
    ForcedOn(&'static str),
    /// `ctx.luoxWatchdogRefresh()`
    WatchdogRefresh,
    /// `ctx.setDvLimitPct(pct, reason)`
    LimitPct { pct: u16, reason: String },
}

/// Der Kern hat den Rahmen nicht übernommen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DvReject {
    Nothalt,
    /// Kern nicht erreichbar oder zu langsam (Protokoll schreibt die Umgebung).
    Kern,
}

/// Was der Server aus `ctx` nimmt.
#[async_trait::async_trait]
pub trait DvEnv: Send + Sync {
    /// Ganze Konfig (`getCfg()`).
    fn cfg(&self) -> dvhub_core::SharedConfig;
    /// `Date.now()`.
    fn now_ms(&self) -> f64;
    /// `state` mit `meter` und `victron` (für die LUOX-Input-Register).
    fn state_view(&self) -> Value;
    /// `state.ctrl.discretionaryWritesPaused === true` (Not-Halt).
    fn writes_paused(&self) -> bool;
    /// `state.ctrl.forcedOff` (fürs Protokoll).
    fn forced_off(&self) -> Value;
    /// Kern-Teil von `state.dvLuox` (`setpointPct`, `watchdogAt`), abgelaufene Vorgaben schon als 100 %; `None` =
    /// noch keine Vorgabe.
    fn luox(&self) -> Option<Value> {
        None
    }
    /// Alle Aufträge eines Rahmens übernehmen, spätestens bis `until`; liefert `state.ctrl.forcedOff` danach. Bei
    /// `Err` wurde nichts übernommen.
    async fn commit(&self, steps: &[DvStep], until: Instant) -> Result<Value, DvReject>;
    /// `pushLog(event, data, level)`; `level` `None` = Vorgabe.
    fn log(&self, event: &str, data: Value, level: Option<&str>);
    /// Systemwarnung setzen (`Some`) oder löschen (`None`).
    fn set_warning(&self, id: &str, message: Option<String>);
    /// `ctx.onModbusListen({requestedPort, port, fallback})`.
    fn on_listen(&self, _requested_port: u16, _port: u16, _fallback: bool) {}
    /// `ctx.fallbackPort ?? 1502`; `None` = kein Ersatzport.
    fn fallback_port(&self) -> Option<u16> {
        Some(MODBUS_FALLBACK_PORT)
    }
}

/// Zustände des Servers (Node `state.dvRegs`, `state.dvLuox`, `state.dvUnknown`, `state.keepalive.modbusLastQuery`,
/// `state.modbusListen`), als JSON wie in Node.
#[derive(Debug, Default, Clone)]
pub struct DvShared {
    pub dv_regs: BTreeMap<u32, u16>,
    pub dv_luox: Option<Value>,
    pub dv_unknown: Option<Value>,
    pub last_query: Option<Value>,
    pub listen: Option<Value>,
}

impl DvShared {
    /// `state.dvRegs` als Objekt (Schlüssel aufsteigend wie JS-Ganzzahlschlüssel).
    pub fn dv_regs_json(&self) -> Value {
        Value::Object(self.dv_regs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect())
    }
}

fn luox_default() -> Value {
    json!({"setpointPct": 100, "watchdog": [0, 0], "watchdogAt": null})
}

pub struct DvServer {
    env: Arc<dyn DvEnv>,
    shared: Mutex<DvShared>,
    net: Mutex<Netz>,
    peers: Mutex<Gegenstellen>,
    /// Schreibbefehle mehrerer Verbindungen nacheinander: Register und Kern bleiben in derselben Reihenfolge.
    writing: tokio::sync::Mutex<()>,
    me: Weak<DvServer>,
}

#[derive(Default)]
struct Netz {
    listener: Option<AbortHandle>,
    sockets: Vec<AbortHandle>,
}

/// Wer passende Abfragen gestellt hat, und seit wann der Systemhinweis steht. Nur im Arbeitsspeicher.
#[derive(Default)]
struct Gegenstellen {
    gueltig: Vec<Gegenstelle>,
    gemeldet_um: Option<f64>,
    /// Meldung → fremde IP, die ihren letzten Protokolleintrag ausgelöst hat.
    fremd_protokolliert: BTreeMap<String, String>,
}

struct Gegenstelle {
    ip: String,
    erste: f64,
    letzte: f64,
    anzahl: u32,
}

impl Gegenstellen {
    /// Eine passende Abfrage merken; ist die Liste voll, fliegt die am längsten stille Gegenstelle raus.
    fn merke(&mut self, ip: &str, now: f64) {
        if let Some(g) = self.gueltig.iter_mut().find(|g| g.ip == ip) {
            g.letzte = now;
            g.anzahl = g.anzahl.saturating_add(1);
            return;
        }
        if self.gueltig.len() >= DV_CLIENT_MAX
            && let Some(i) = (0..self.gueltig.len()).min_by(|&a, &b| self.gueltig[a].letzte.total_cmp(&self.gueltig[b].letzte))
        {
            self.gueltig.swap_remove(i);
        }
        self.gueltig.push(Gegenstelle { ip: ip.to_owned(), erste: now, letzte: now, anzahl: 1 });
    }

    fn ist_direktvermarkter(&self, ip: &str) -> bool {
        self.gueltig.iter().any(|g| g.ip == ip && g.anzahl >= DV_CLIENT_MIN_REQUESTS && g.letzte - g.erste >= DV_CLIENT_MIN_SPAN_MS)
    }
}

/// `IP:Port` → `IP` (IPv6 ohne Klammern wie Node, IPv4-in-IPv6 als IPv4).
fn peer_ip(remote: &str) -> &str {
    let ip = remote.rsplit_once(':').map_or(remote, |(ip, _)| ip);
    let ip = ip.strip_prefix('[').and_then(|i| i.strip_suffix(']')).unwrap_or(ip);
    ip.strip_prefix("::ffff:").unwrap_or(ip)
}

fn be16(f: &[u8], i: usize) -> u16 {
    u16::from_be_bytes([f[i], f[i + 1]])
}

fn exception(tid: u16, unit: u8, fc: u8, code: u8) -> Vec<u8> {
    let mut b = Vec::with_capacity(9);
    b.extend(tid.to_be_bytes());
    b.extend([0, 0, 0, 3, unit, fc | 0x80, code]);
    b
}

fn regs_response(tid: u16, unit: u8, fc: u8, regs: &[u16]) -> Vec<u8> {
    let n = regs.len() * 2;
    let mut b = Vec::with_capacity(9 + n);
    b.extend(tid.to_be_bytes());
    b.extend([0, 0]);
    b.extend(((3 + n) as u16).to_be_bytes());
    b.extend([unit, fc, n as u8]);
    for r in regs {
        b.extend(r.to_be_bytes());
    }
    b
}

fn write_ack(tid: u16, unit: u8, fc: u8, addr: u16, qty_or_value: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(12);
    b.extend(tid.to_be_bytes());
    b.extend([0, 0, 0, 6, unit, fc]);
    b.extend(addr.to_be_bytes());
    b.extend(qty_or_value.to_be_bytes());
    b
}

fn window(regs: &[u16], addr: u16, qty: u16) -> Vec<u16> {
    (0..usize::from(qty)).map(|i| regs.get(usize::from(addr) + i).copied().unwrap_or(0)).collect()
}

fn sample(regs: &[u16]) -> Value {
    json!(regs.iter().take(8).collect::<Vec<_>>())
}

/// Node `isAllowedModbusClient`: Positivliste (genaue Texte), sonst Loopback und RFC 1918.
pub fn is_allowed_modbus_client(remote_address: &str, cfg: &Value) -> bool {
    let raw = remote_address.strip_prefix("::ffff:").unwrap_or(remote_address);
    if let Some(list) = cfg.get("modbusAllowedClients").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        return list.iter().any(|x| x.as_str() == Some(raw));
    }
    if raw == "127.0.0.1" || raw == "::1" {
        return true;
    }
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 4 {
        return false;
    }
    // JS `Number(part)`: leer = 0, sonst ganze Zahl 0–255.
    let nums: Option<Vec<u32>> = parts
        .iter()
        .map(|p| {
            let x = dvhub_config::js::string_to_number(p);
            (x.is_finite() && x.fract() == 0.0 && (0.0..=255.0).contains(&x)).then_some(x as u32)
        })
        .collect();
    let Some(n) = nums else { return false };
    n[0] == 10 || (n[0] == 172 && (16..=31).contains(&n[1])) || (n[0] == 192 && n[1] == 168)
}

/// `new Date(ms).toLocaleString('de-DE', {timeZone})`: `T.M.JJJJ, HH:MM:SS`. Nur die Zonen aus
/// `dvhub_types::zones` (Europa, UTC); andere rechnen wie Berlin (P18-12).
pub fn de_locale_string(ms: f64, tz: &str) -> String {
    let ms = ms as i64;
    let local = ms + dvhub_types::zones::offset_ms(ms, tz);
    let (y, m, d) = dvhub_types::tz::civil_from_days(local.div_euclid(86_400_000));
    let s = local.rem_euclid(86_400_000) / 1000;
    format!("{d}.{m}.{y}, {:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

const PROFILE_LABEL_PLEXLOG: &str = "Plexlog";
const PROFILE_LABEL_LUOX: &str = "LUOX / Lumenaza";

impl DvServer {
    pub fn new(env: Arc<dyn DvEnv>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            env,
            shared: Mutex::new(DvShared::default()),
            net: Mutex::default(),
            peers: Mutex::default(),
            writing: tokio::sync::Mutex::default(),
            me: me.clone(),
        })
    }

    fn with<R>(&self, f: impl FnOnce(&mut DvShared) -> R) -> R {
        f(&mut self.shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    fn peers(&self) -> std::sync::MutexGuard<'_, Gegenstellen> {
        self.peers.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Den Systemhinweis 2 h nach dem letzten Vorkommen löschen; läuft bei jeder Abfrage und im Takt des Dienstes.
    pub fn expire_warning(&self) {
        let now = self.env.now_ms();
        let mut p = self.peers();
        if p.gemeldet_um.is_some_and(|at| now - at > DV_UNKNOWN_WARN_MS) {
            p.gemeldet_um = None;
            self.env.set_warning("dv_unknown_command", None);
        }
    }

    /// Momentaufnahme der Server-Zustände.
    pub fn shared(&self) -> DvShared {
        self.with(|s| s.clone())
    }

    fn remember_query(&self, remote: &str, fc: u8, addr: u16, qty: u16, regs: &[u16]) {
        let q = json!({"ts": dvhub_config::js::num(self.env.now_ms()), "remote": remote, "fc": fc, "addr": addr, "qty": qty, "sample": sample(regs)});
        self.with(|s| s.last_query = Some(q));
    }

    /// Node `polling.js:1259–1262`: die Register 0, 1, 3 und 4 aus dem Poll-Takt (Index 2 des Felds bleibt ungenutzt).
    pub fn set_poll_regs(&self, regs: [u16; 5]) {
        self.set_regs([0usize, 1, 3, 4].map(|a| (a as u32, regs[a])));
    }

    /// Zusammengehörige Register unter einer Sperre: eine Lesung sieht nie einen halben Satz.
    fn set_regs(&self, regs: impl IntoIterator<Item = (u32, u16)>) {
        self.with(|s| s.dv_regs.extend(regs));
    }

    /// Node `checkDvRequest(profile, req, remote)`.
    fn check_dv_request(&self, profile: &str, req: &DvRequest, req_json: &Map<String, Value>, remote: &str) {
        self.expire_warning();
        let now = self.env.now_ms();
        let ip = peer_ip(remote);
        // Node legt `state.dvUnknown` schon bei der ersten passenden Abfrage an.
        self.with(|s| {
            s.dv_unknown.get_or_insert_with(|| json!({"count": 0, "seen": {}, "last": null}));
        });
        let Some(reason) = classify_dv_request(profile, req) else {
            self.peers().merke(ip, now);
            return;
        };
        let dv = self.peers().ist_direktvermarkter(ip);
        // Ein fremder Eintrag unterdrückt den des Direktvermarkters nicht.
        let nach_fremdem = dv && self.peers().fremd_protokolliert.get(&reason).is_some_and(|fremd| fremd != ip);
        let log_it = self.with(|s| {
            let st = s.dv_unknown.as_mut().expect("angelegt");
            let count = st["count"].as_f64().unwrap_or(0.0) + 1.0;
            st["count"] = dvhub_config::js::num(count);
            st["last"] = json!({"at": dvhub_config::js::num(now), "reason": reason, "remote": remote, "profile": profile});
            let seen = st["seen"].get(&reason).and_then(Value::as_f64).unwrap_or(0.0);
            if nach_fremdem || now - seen >= DV_UNKNOWN_LOG_MS {
                if let Some(seen) = st["seen"].as_object_mut() {
                    // Node behält jeden Eintrag für immer; abgelaufene unterdrücken nichts mehr.
                    seen.retain(|_, at| at.as_f64().is_some_and(|at| now - at < DV_UNKNOWN_LOG_MS));
                    if seen.len() >= DV_UNKNOWN_MAX {
                        let at = |v: &Value| v.as_f64().unwrap_or(0.0);
                        if let Some(k) = seen.iter().min_by(|a, b| at(a.1).total_cmp(&at(b.1))).map(|(k, _)| k.clone()) {
                            seen.remove(&k);
                        }
                    }
                    seen.insert(reason.clone(), dvhub_config::js::num(now));
                }
                true
            } else {
                false
            }
        });
        if log_it {
            let mut p = self.peers();
            if dv {
                p.fremd_protokolliert.remove(&reason);
            } else {
                if p.fremd_protokolliert.len() >= DV_UNKNOWN_MAX {
                    p.fremd_protokolliert.clear();
                }
                p.fremd_protokolliert.insert(reason.clone(), ip.to_owned());
            }
            drop(p);
            let mut d = Map::new();
            d.insert("profile".into(), json!(profile));
            d.insert("remote".into(), json!(remote));
            d.insert("reason".into(), json!(reason));
            for (k, v) in req_json {
                if k != "qty" {
                    d.insert(k.clone(), v.clone());
                }
            }
            if !dv {
                d.insert("foreign".into(), json!(true));
            }
            let write = DV_WRITE_FUNCTION_CODES.contains(&req.fc);
            self.env.log("dv_unknown_command", Value::Object(d), Some(if dv || write { "warn" } else { "info" }));
        }
        // Fremde Lesungen (Gerätesuche im Heimnetz) stehen nur im Protokoll.
        if !dv && !DV_WRITE_FUNCTION_CODES.contains(&req.fc) {
            return;
        }
        let cfg = self.env.cfg();
        let tz = cfg.get("timeZone").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("Europe/Berlin");
        let label = match profile {
            "luox" => PROFILE_LABEL_LUOX,
            _ => PROFILE_LABEL_PLEXLOG,
        };
        let time = de_locale_string(now, tz);
        let message = if dv {
            format!(
                "Der Direktvermarkter ({ip}) hat etwas gesendet, das nicht zum Profil „{label}“ passt: {reason} ({time}). DVhub hat es nicht umgesetzt. Bitte mit dem Direktvermarkter klären."
            )
        } else {
            format!(
                "Ein Gerät im Netz ({ip}) wollte per Modbus etwas schreiben, das nicht zum Profil „{label}“ passt: {reason} ({time}). DVhub hat es nicht umgesetzt. Es ist nicht der Direktvermarkter."
            )
        };
        let mut p = self.peers();
        p.gemeldet_um = Some(now);
        self.env.set_warning("dv_unknown_command", Some(message));
    }

    /// Node `parseForCheck(frame, fc, len)`: `None` = kaputter Rahmen (Ausnahme folgt wie bisher).
    fn parse_for_check(frame: &[u8], fc: u8, len: usize) -> Option<(DvRequest, Map<String, Value>)> {
        let mut j = Map::new();
        j.insert("fc".into(), json!(fc));
        match fc {
            3 | 4 if len >= 6 => {
                let (addr, qty) = (be16(frame, 8), be16(frame, 10));
                j.insert("addr".into(), json!(addr));
                j.insert("qty".into(), json!(qty));
                Some((DvRequest { fc, addr, qty, values: vec![] }, j))
            }
            6 if len >= 6 => {
                let (addr, v) = (be16(frame, 8), be16(frame, 10));
                j.insert("addr".into(), json!(addr));
                j.insert("values".into(), json!([v]));
                Some((DvRequest { fc, addr, qty: 1, values: vec![v] }, j))
            }
            16 if len >= 7 => {
                let qty = usize::from(be16(frame, 10));
                let bc = usize::from(frame[12]);
                if bc != qty * 2 || 13 + bc > 6 + len {
                    return None;
                }
                let addr = be16(frame, 8);
                let values: Vec<u16> = (0..qty).map(|i| be16(frame, 13 + i * 2)).collect();
                j.insert("addr".into(), json!(addr));
                j.insert("values".into(), json!(values));
                Some((DvRequest { fc, addr, qty: 1, values }, j))
            }
            3 | 4 | 6 | 16 => None,
            _ => Some((DvRequest { fc, addr: 0, qty: 1, values: vec![] }, j)),
        }
    }

    /// Node `handleWriteSignal(addr, values)`: was der Befehl im Plexlog-Profil auslöst.
    fn write_signal(addr: u16, values: &[u16]) -> Option<DvStep> {
        if addr == 0 && values.len() >= 2 {
            match (values[0], values[1]) {
                (0, 0) => return Some(DvStep::ForcedOff("fc16_addr0_0000")),
                (0xffff, 0xffff) => return Some(DvStep::ForcedOn("fc16_addr0_ffff")),
                (0x00ff, 0x00ff) => return Some(DvStep::ForcedOn("fc16_addr0_00ff")),
                _ => {}
            }
        }
        match (addr, values.first()) {
            (3, Some(1)) => Some(DvStep::ForcedOff("fc16_addr3_0001")),
            (3, Some(0)) => Some(DvStep::ForcedOn("fc16_addr3_0000")),
            _ => None,
        }
    }

    /// Aufträge an den Kern; ohne Aufträge nur der Stand fürs Protokoll.
    async fn commit(&self, steps: &[DvStep], until: Instant) -> Result<Value, DvReject> {
        if steps.is_empty() { Ok(self.env.forced_off()) } else { self.env.commit(steps, until).await }
    }

    /// Ausnahme 0x04 für einen nicht übernommenen Schreibbefehl, im Not-Halt mit Protokoll.
    #[allow(clippy::too_many_arguments)]
    fn rejected(&self, r: DvReject, tid: u16, unit: u8, fc: u8, remote: &str, profile: &str, j: Option<&Map<String, Value>>) -> Vec<u8> {
        if r == DvReject::Nothalt {
            let data = json!({
                "remote": remote,
                "fc": fc,
                "addr": j.and_then(|j| j.get("addr")).cloned().unwrap_or(Value::Null),
                "values": j.and_then(|j| j.get("values")).cloned().unwrap_or(Value::Null),
                "profile": profile,
                "exception": EXCEPTION_DEVICE_FAILURE,
            });
            self.env.log("modbus_write_rejected_nothalt", data, Some("warn"));
        }
        exception(tid, unit, fc, EXCEPTION_DEVICE_FAILURE)
    }

    /// Node `processModbusFrame(frame, remote)`: Antwort oder `None` (keine Antwort).
    pub async fn process_frame(&self, frame: &[u8], remote: &str) -> Option<Vec<u8>> {
        if frame.len() < 8 {
            return None;
        }
        let tid = be16(frame, 0);
        let pid = be16(frame, 2);
        let len = usize::from(be16(frame, 4));
        if pid != 0 || len < 2 || frame.len() < 6 + len {
            return None;
        }
        let unit = frame[6];
        let fc = frame[7];

        let cfg = self.env.cfg();
        let profile = dv_interface_profile(&cfg);
        let req = Self::parse_for_check(frame, fc, len);
        if let Some((r, j)) = &req {
            self.check_dv_request(profile, r, j, remote);
        }

        let j = req.as_ref().map(|(_, j)| j);
        let write = DV_WRITE_FUNCTION_CODES.contains(&fc);
        let until = Instant::now() + COMMIT_TIMEOUT;
        let _writing = if write { Some(self.writing.lock().await) } else { None };
        if write && self.env.writes_paused() {
            return Some(self.rejected(DvReject::Nothalt, tid, unit, fc, remote, profile, j));
        }

        if profile == "luox" {
            return Some(match self.process_luox_frame(frame, remote, tid, unit, fc, len, &cfg, until).await {
                Ok(resp) => resp,
                Err(r) => self.rejected(r, tid, unit, fc, remote, profile, j),
            });
        }

        match fc {
            3 | 4 => {
                if len < 6 {
                    return Some(exception(tid, unit, fc, 3));
                }
                let (addr, qty) = (be16(frame, 8), be16(frame, 10));
                if !(1..=125).contains(&qty) {
                    return Some(exception(tid, unit, fc, 3));
                }
                let regs = if fc == 4 {
                    window(&luox_input_registers(&self.env.state_view(), &cfg), addr, qty)
                } else {
                    self.with(|s| (0..u32::from(qty)).map(|i| s.dv_regs.get(&(u32::from(addr) + i)).copied().unwrap_or(0)).collect())
                };
                self.remember_query(remote, fc, addr, qty, &regs);
                Some(regs_response(tid, unit, fc, &regs))
            }
            6 => {
                if len < 6 {
                    return Some(exception(tid, unit, fc, 3));
                }
                let (addr, v) = (be16(frame, 8), be16(frame, 10));
                let forced = match self.commit(Self::write_signal(addr, &[v]).as_slice(), until).await {
                    Ok(f) => f,
                    Err(r) => return Some(self.rejected(r, tid, unit, fc, remote, profile, j)),
                };
                self.set_regs([(u32::from(addr), v)]);
                self.env.log("modbus_fc6", json!({"remote": remote, "addr": addr, "value": v, "forcedOff": forced}), None);
                Some(frame[..12].to_vec())
            }
            16 => {
                if len < 7 {
                    return Some(exception(tid, unit, fc, 3));
                }
                let addr = be16(frame, 8);
                let qty = be16(frame, 10);
                let bc = usize::from(frame[12]);
                if bc != usize::from(qty) * 2 || 13 + bc > 6 + len {
                    return Some(exception(tid, unit, fc, 3));
                }
                let values: Vec<u16> = (0..usize::from(qty)).map(|i| be16(frame, 13 + i * 2)).collect();
                let forced = match self.commit(Self::write_signal(addr, &values).as_slice(), until).await {
                    Ok(f) => f,
                    Err(r) => return Some(self.rejected(r, tid, unit, fc, remote, profile, j)),
                };
                self.set_regs(values.iter().enumerate().map(|(i, &v)| (u32::from(addr) + i as u32, v)));
                self.env.log(
                    "modbus_fc16",
                    json!({"remote": remote, "addr": addr, "qty": qty, "values": values, "forcedOff": forced}),
                    None,
                );
                Some(write_ack(tid, unit, 16, addr, qty))
            }
            _ => Some(exception(tid, unit, fc, 1)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn process_luox_frame(
        &self,
        frame: &[u8],
        remote: &str,
        tid: u16,
        unit: u8,
        fc: u8,
        len: usize,
        cfg: &Value,
        until: Instant,
    ) -> Result<Vec<u8>, DvReject> {
        let luox = self.luox();
        if fc == 3 || fc == 4 {
            if len < 6 {
                return Ok(exception(tid, unit, fc, 3));
            }
            let (addr, qty) = (be16(frame, 8), be16(frame, 10));
            if !(1..=125).contains(&qty) {
                return Ok(exception(tid, unit, fc, 3));
            }
            let area = if fc == 4 { luox_input_registers(&self.env.state_view(), cfg) } else { luox_holding_registers(&luox) };
            let regs = window(&area, addr, qty);
            self.remember_query(remote, fc, addr, qty, &regs);
            return Ok(regs_response(tid, unit, fc, &regs));
        }
        if fc != 6 && fc != 16 {
            return Ok(exception(tid, unit, fc, 1));
        }
        let (addr, values) = if fc == 6 {
            if len < 6 {
                return Ok(exception(tid, unit, fc, 3));
            }
            (be16(frame, 8), vec![be16(frame, 10)])
        } else {
            if len < 7 {
                return Ok(exception(tid, unit, fc, 3));
            }
            let qty = usize::from(be16(frame, 10));
            let bc = usize::from(frame[12]);
            if bc != qty * 2 || 13 + bc > 6 + len {
                return Ok(exception(tid, unit, fc, 3));
            }
            (be16(frame, 8), (0..qty).map(|i| be16(frame, 13 + i * 2)).collect())
        };
        let change = luox_apply_write(&luox, addr, &values);
        if let Some(code) = change.error {
            self.env.log("modbus_luox_rejected", json!({"remote": remote, "fc": fc, "addr": addr, "values": values}), None);
            return Ok(exception(tid, unit, fc, code));
        }
        // Watchdog zuerst: ein Schreibvorgang über Register 2–4 verlängert die Frist, bevor die Vorgabe wirkt.
        let mut steps = Vec::new();
        if change.watchdog.is_some() {
            steps.push(DvStep::WatchdogRefresh);
        }
        if let Some(sp) = change.setpoint_pct {
            steps.push(DvStep::LimitPct { pct: sp, reason: format!("luox_holding2_{sp}") });
        }
        let forced = self.commit(&steps, until).await?;
        self.with(|s| {
            let l = s.dv_luox.get_or_insert_with(luox_default);
            if let Some(wd) = change.watchdog {
                l["watchdog"] = json!(wd);
            }
            if let Some(sp) = change.setpoint_pct {
                l["setpointPct"] = json!(sp);
            }
        });
        let sp = self.luox()["setpointPct"].clone();
        self.env.log(
            if fc == 6 { "modbus_fc6" } else { "modbus_fc16" },
            json!({"remote": remote, "addr": addr, "values": values, "profile": "luox", "setpointPct": sp, "forcedOff": forced}),
            None,
        );
        Ok(if fc == 6 { frame[..12].to_vec() } else { write_ack(tid, unit, 16, addr, values.len() as u16) })
    }

    /// `state.dvLuox`: Watchdog-Register des Servers, Vorgabe und Watchdog-Zeit vom Kern.
    fn luox(&self) -> Value {
        let kern = self.env.luox();
        self.with(|s| {
            let l = s.dv_luox.get_or_insert_with(luox_default);
            if let Some(k) = kern {
                l["setpointPct"] = k["setpointPct"].clone();
                l["watchdogAt"] = k["watchdogAt"].clone();
            }
            l.clone()
        })
    }

    /// Node `start()`: lauschen (idempotent), bei EACCES/EADDRINUSE auf den Ersatzport ausweichen.
    pub async fn start(&self) {
        if self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner).listener.is_some() {
            return;
        }
        let cfg = self.env.cfg();
        let requested = cfg.get("modbusListenPort").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).unwrap_or(0);
        let host = cfg.get("modbusListenHost").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        let fallback = self.env.fallback_port();
        let first = match bind(host.as_deref(), requested).await {
            Ok(l) => return self.listening(l, requested, requested, None),
            Err(e) => e,
        };
        if matches!(first.0.as_deref(), Some("EACCES" | "EADDRINUSE"))
            && let Some(fp) = fallback.filter(|&fp| fp != requested)
        {
            tracing::warn!("Modbus server: Port {requested} nicht zu öffnen ({}) — Ersatzport {fp}", first.0.as_deref().unwrap_or(""));
            match bind(host.as_deref(), fp).await {
                Ok(l) => return self.listening(l, requested, fp, Some(first)),
                Err(second) => return self.listen_failed(requested, first, Some((fp, second))),
            }
        }
        self.listen_failed(requested, first, None);
    }

    fn listen_failed(&self, requested: u16, cause: (Option<String>, String), fallback: Option<(u16, (Option<String>, String))>) {
        let hint = listen_hint(cause.0.as_deref());
        self.with(|s| {
            s.listen = Some(json!({
                "ok": false, "port": requested, "requestedPort": requested, "fallback": false, "code": cause.0,
                "error": cause.1, "hint": hint, "at": dvhub_config::js::num(self.env.now_ms()),
            }));
        });
        tracing::error!("Modbus server: Port {requested} nicht zu öffnen ({})", cause.0.as_deref().unwrap_or(&cause.1));
        let mut d = json!({"port": requested, "code": cause.0, "error": cause.1, "hint": hint});
        if let Some((fp, (code, _))) = fallback {
            d["fallbackPort"] = json!(fp);
            d["fallbackCode"] = json!(code);
        }
        self.env.log("modbus_listen_failed", d, None);
    }

    fn listening(&self, l: tokio::net::TcpListener, requested: u16, port: u16, first: Option<(Option<String>, String)>) {
        let fallback = first.is_some();
        let code = first.as_ref().and_then(|f| f.0.clone());
        let hint = if fallback { listen_hint(code.as_deref()) } else { None };
        self.with(|s| {
            s.listen = Some(json!({
                "ok": true, "port": port, "requestedPort": requested, "fallback": fallback, "code": code,
                "error": first.as_ref().map(|f| f.1.clone()), "hint": hint, "at": dvhub_config::js::num(self.env.now_ms()),
            }));
        });
        tracing::info!("Modbus server listening on port {port}{}", if fallback { " (Ersatz)" } else { "" });
        if fallback {
            self.env.log("modbus_listen_fallback", json!({"requestedPort": requested, "port": port, "code": code, "hint": hint}), None);
        }
        self.env.on_listen(requested, port, fallback);
        let me = self.me.clone();
        let h = tokio::spawn(async move {
            loop {
                let Ok((sock, addr)) = l.accept().await else { continue };
                let Some(s) = me.upgrade() else { break };
                s.connection(sock, addr);
            }
        });
        self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner).listener = Some(h.abort_handle());
    }

    fn connection(&self, mut sock: tokio::net::TcpStream, addr: std::net::SocketAddr) {
        let ip = match addr {
            std::net::SocketAddr::V4(a) => a.ip().to_string(),
            std::net::SocketAddr::V6(a) => a.ip().to_string(),
        };
        if !is_allowed_modbus_client(&ip, &self.env.cfg()) {
            self.env.log("modbus_unauthorized_client", json!({"remote": ip}), None);
            drop(sock);
            return;
        }
        let remote = format!("{ip}:{}", addr.port());
        let me = self.me.clone();
        let h = tokio::spawn(async move {
            let mut buf: Vec<u8> = Vec::new();
            let mut chunk = vec![0u8; 4096];
            loop {
                let n = match sock.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&chunk[..n]);
                let Some(s) = me.upgrade() else { break };
                while buf.len() >= 7 {
                    let total = 6 + usize::from(be16(&buf, 4));
                    if buf.len() < total {
                        break;
                    }
                    let frame: Vec<u8> = buf.drain(..total).collect();
                    if let Some(resp) = s.process_frame(&frame, &remote).await
                        && sock.write_all(&resp).await.is_err()
                    {
                        return;
                    }
                }
            }
        });
        let mut net = self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        net.sockets.retain(|h| !h.is_finished());
        net.sockets.push(h.abort_handle());
    }

    /// Node `close()`: nicht mehr lauschen und offene Verbindungen trennen.
    pub fn close(&self) {
        let mut net = self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(h) = net.listener.take() {
            h.abort();
        }
        for h in net.sockets.drain(..) {
            h.abort();
        }
    }
}

impl Drop for DvServer {
    fn drop(&mut self) {
        self.close();
    }
}

/// Lauschen; Fehler als (Node-Code, Node-Text `listen EADDRINUSE: address already in use <host>:<port>`).
async fn bind(host: Option<&str>, port: u16) -> Result<tokio::net::TcpListener, (Option<String>, String)> {
    let h = host.unwrap_or("::");
    let target = if h.contains(':') { format!("[{h}]:{port}") } else { format!("{h}:{port}") };
    let r = match host {
        Some(_) => tokio::net::TcpListener::bind(&target).await,
        // Node ohne Host: alle Adressen (IPv6 mit IPv4), sonst IPv4.
        None => match tokio::net::TcpListener::bind(("::", port)).await {
            Ok(l) => Ok(l),
            Err(_) => tokio::net::TcpListener::bind(("0.0.0.0", port)).await,
        },
    };
    r.map_err(|e| {
        let (code, text) = match e.kind() {
            std::io::ErrorKind::AddrInUse => (Some("EADDRINUSE"), "address already in use"),
            std::io::ErrorKind::PermissionDenied => (Some("EACCES"), "permission denied"),
            std::io::ErrorKind::AddrNotAvailable => (Some("EADDRNOTAVAIL"), "address not available"),
            _ => (None, ""),
        };
        match code {
            Some(c) => (Some(c.to_string()), format!("listen {c}: {text} {h}:{port}")),
            None => (None, e.to_string()),
        }
    })
}

fn listen_hint(code: Option<&str>) -> Option<&'static str> {
    match code {
        Some("EACCES") => Some(
            "Ports unter 1024 brauchen das Recht CAP_NET_BIND_SERVICE (nativ: systemd AmbientCapabilities, Container: DVhub-Image ab 18.10.2026).",
        ),
        Some("EADDRINUSE") => Some("Ein anderes Programm auf dem Gerät belegt den Port."),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_pruefung_wie_node() {
        let cfg = json!({});
        for (ip, ok) in [
            ("127.0.0.1", true),
            ("::1", true),
            ("::ffff:192.168.1.5", true),
            ("10.1.2.3", true),
            ("172.16.0.1", true),
            ("172.31.255.255", true),
            ("172.32.0.1", false),
            ("192.169.0.1", false),
            ("8.8.8.8", false),
            ("fe80::1", false),
            ("10.1.2", false),
            ("10.1.2.256", false),
        ] {
            assert_eq!(is_allowed_modbus_client(ip, &cfg), ok, "{ip}");
        }
        let list = json!({"modbusAllowedClients": ["10.0.0.1"]});
        assert!(is_allowed_modbus_client("10.0.0.1", &list));
        assert!(!is_allowed_modbus_client("127.0.0.1", &list), "Positivliste ersetzt Loopback");
    }

    #[test]
    fn uhrzeit_de() {
        // Node: new Date(1796000000000).toLocaleString('de-DE', {timeZone}) .
        assert_eq!(de_locale_string(1_796_000_000_000.0, "Europe/Berlin"), "30.11.2026, 01:53:20");
        assert_eq!(de_locale_string(1_796_000_000_000.0, "UTC"), "30.11.2026, 00:53:20");
        assert_eq!(de_locale_string(1_782_000_000_000.0, "Europe/Berlin"), "21.6.2026, 02:00:00");
    }
}
