//! Modbus-TCP-Server für den Direktvermarkter – Node `modbus-server.js` @84694cce.
//!
//! * Profil Plexlog (Standard): ein gemeinsamer Registerbereich (`state.dvRegs`); FC6/FC16 auf Adresse 0/3 schalten
//!   die DV-Abregelung (`setForcedOff`/`clearForcedOff`); FC4 liest die LUOX-Input-Tabelle.
//! * Profil LUOX/Lumenaza: getrennte Input- (FC4) und Holding-Register (FC3/6/16), Vorgabe in Prozent und Watchdog
//!   ([`crate::dv_interface_luox`]).
//! * Not-Halt: Schreibbefehle (FC 5, 6, 15, 16, 22, 23) bekommen Ausnahme 0x04, nichts wird übernommen; Lesen bleibt.
//! * Was nicht zum Profil passt, kommt ins Protokoll (je Muster höchstens stündlich) – [`crate::dv_profile_check`].
//!   Als Systemhinweis (bis 2 h nach dem letzten Mal) erscheint es beim Direktvermarkter und bei fremden
//!   Schreibversuchen; solange niemand als Direktvermarkter erkannt ist, auch bei regelmäßigen fremden Lesungen (falsches
//!   Profil?). Direktvermarkter ist, wer dieselbe passende Abfrage regelmäßig wiederholt (P18-18). Ein passender Befehl von
//!   einer anderen Adresse wirkt, bekommt aber einen eigenen Hinweis.
//! * Höchstens [`MAX_CONNECTIONS`] offene Verbindungen; darüber geht die am längsten untätige zu.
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
/// Direktvermarkter: so oft dieselbe passende Abfrage, erste und letzte mindestens so weit auseinander.
const DV_CLIENT_MIN_REQUESTS: u32 = 3;
const DV_CLIENT_MIN_SPAN_MS: f64 = 60.0 * 1000.0;
/// Nach so langer Pause zählt eine Wiederholung nicht mehr als regelmäßig (Abfrage je Viertelstunde ja, tägliche Gerätesuche nein).
const DV_REPEAT_GAP_MS: f64 = 20.0 * 60.0 * 1000.0;
/// So lange muss dieselbe unpassende Abfrage wiederkehren, bevor der Hinweis aufs Profil kommt.
const DV_PROFILE_HINT_SPAN_MS: f64 = 10.0 * 60.0 * 1000.0;
/// So viele Gegenstellen merkt sich der Server höchstens.
const DV_CLIENT_MAX: usize = 16;
/// So viele verschiedene passende bzw. unpassende Abfragen merkt er sich je Gegenstelle höchstens.
const DV_CLIENT_PATTERNS: usize = 64;
/// So lange wartet der Hinweis auf einen fremden Befehl: In der Zeit kann der Absender noch als Direktvermarkter erkannt werden.
const DV_FOREIGN_WAIT_MS: f64 = 5.0 * 60.0 * 1000.0;
/// So viele Verbindungen hält der Server höchstens offen.
const MAX_CONNECTIONS: usize = 32;
/// Pause nach einem Fehler beim Annehmen einer Verbindung.
const ACCEPT_PAUSE: Duration = Duration::from_millis(200);

/// Hinweis zu Unpassendem.
const WARN_UNKNOWN: &str = "dv_unknown_command";
/// Hinweis zu einem wirksamen Befehl von einer anderen Adresse als der des Direktvermarkters.
const WARN_FOREIGN: &str = "dv_foreign_write";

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

impl DvStep {
    /// Was der Auftrag bewirkt, für die Meldung.
    fn effect(&self) -> String {
        match self {
            Self::ForcedOff(_) => "Abregelung eingeschaltet".into(),
            Self::ForcedOn(_) => "Abregelung aufgehoben".into(),
            Self::WatchdogRefresh => "Frist der Vorgabe verlängert".into(),
            Self::LimitPct { pct, .. } => format!("Vorgabe {pct} %"),
        }
    }
}

/// Wirkung eines Rahmens; eine Vorgabe steht für sich, die verlängerte Frist gehört dazu.
fn effect(done: &[DvStep]) -> String {
    done.iter().find(|s| **s != DvStep::WatchdogRefresh).or(done.first()).map(DvStep::effect).unwrap_or_default()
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
    sockets: Vec<Verbindung>,
    /// Letzter Protokolleintrag zur vollen Verbindungsliste.
    voll_protokolliert: Option<f64>,
}

struct Verbindung {
    ip: String,
    task: AbortHandle,
    /// Seit wann untätig; `None` = bearbeitet gerade einen Rahmen.
    untaetig_seit: Arc<Mutex<Option<Instant>>>,
}

impl Netz {
    /// Platz für eine weitere Verbindung schaffen: Bei der Adresse mit den meisten Verbindungen geht die am längsten untätige zu. So
    /// verdrängt ein Gerät, das nie schließt, nicht den Direktvermarkter. `false` = alle arbeiten gerade.
    fn platz_schaffen(&mut self) -> bool {
        while self.sockets.len() >= MAX_CONNECTIONS {
            let kandidat = self.sockets.iter().enumerate().filter_map(|(i, v)| {
                let seit = (*v.untaetig_seit.lock().unwrap_or_else(std::sync::PoisonError::into_inner))?;
                let gleiche = self.sockets.iter().filter(|x| x.ip == v.ip).count();
                Some((std::cmp::Reverse(gleiche), seit, i))
            });
            let Some((.., i)) = kandidat.min() else { return false };
            self.sockets.remove(i).task.abort();
        }
        true
    }
}

/// Eine Abfrage ohne ihre Werte: Funktionscode, Adresse, Anzahl.
type Muster = (u8, u16, u16);

/// Dieselbe Abfrage derselben Gegenstelle, ohne lange Pause wiederholt.
struct Reihe {
    muster: Muster,
    erste: f64,
    letzte: f64,
    anzahl: u32,
}

impl Reihe {
    fn regelmaessig(&self, dauer_ms: f64) -> bool {
        self.anzahl >= DV_CLIENT_MIN_REQUESTS && self.letzte - self.erste >= dauer_ms
    }
}

/// Eine Abfrage mitzählen; ist die Liste voll, fliegt die am längsten nicht wiederholte raus.
fn mitzaehlen(reihen: &mut Vec<Reihe>, muster: Muster, now: f64) -> &Reihe {
    let i = reihen.iter().position(|r| r.muster == muster).unwrap_or_else(|| {
        if reihen.len() >= DV_CLIENT_PATTERNS
            && let Some(i) = (0..reihen.len()).min_by(|&a, &b| reihen[a].letzte.total_cmp(&reihen[b].letzte))
        {
            reihen.swap_remove(i);
        }
        reihen.push(Reihe { muster, erste: now, letzte: now, anzahl: 0 });
        reihen.len() - 1
    });
    let r = &mut reihen[i];
    if now - r.letzte > DV_REPEAT_GAP_MS {
        (r.erste, r.anzahl) = (now, 0);
    }
    r.letzte = now;
    r.anzahl = r.anzahl.saturating_add(1);
    r
}

struct Gegenstelle {
    ip: String,
    letzte: f64,
    passend: Vec<Reihe>,
    unpassend: Vec<Reihe>,
    /// Als Direktvermarkter erkannt; bleibt, bis die Gegenstelle vergessen ist.
    erkannt: bool,
}

/// Ein gezeigter Systemhinweis.
struct Hinweis {
    um: f64,
    ip: String,
    /// Der Hinweis nennt den Absender als Direktvermarkter. Sonst nennt er ihn als fremdes Gerät und ist hinfällig, sobald der
    /// Absender als Direktvermarkter erkannt wird.
    als_dv: bool,
}

/// Ein wirksamer Befehl von einer Adresse, die (noch) nicht als Direktvermarkter erkannt ist.
struct FremderBefehl {
    ip: String,
    seit: f64,
    um: f64,
    wirkung: String,
}

/// Wer was gefragt hat und welche Hinweise stehen. Nur im Arbeitsspeicher.
#[derive(Default)]
struct Gegenstellen {
    liste: Vec<Gegenstelle>,
    unpassend: Option<Hinweis>,
    fremd: Option<Hinweis>,
    /// Noch nicht gezeigte fremde Befehle, je Adresse der letzte.
    wartend: Vec<FremderBefehl>,
    /// Meldung → fremde IP, die ihren letzten Protokolleintrag ausgelöst hat.
    fremd_protokolliert: BTreeMap<String, String>,
}

impl Gegenstellen {
    /// Eintrag der Gegenstelle; ist die Liste voll, fliegt die am längsten stille raus.
    fn gegenstelle(&mut self, ip: &str, now: f64) -> &mut Gegenstelle {
        let i = self.liste.iter().position(|g| g.ip == ip).unwrap_or_else(|| {
            if self.liste.len() >= DV_CLIENT_MAX
                && let Some(i) = (0..self.liste.len()).min_by(|&a, &b| self.liste[a].letzte.total_cmp(&self.liste[b].letzte))
            {
                self.liste.swap_remove(i);
            }
            self.liste.push(Gegenstelle { ip: ip.to_owned(), letzte: now, passend: vec![], unpassend: vec![], erkannt: false });
            self.liste.len() - 1
        });
        self.liste[i].letzte = now;
        &mut self.liste[i]
    }

    /// Eine passende Abfrage merken. `true` = die Gegenstelle ist damit neu als Direktvermarkter erkannt.
    ///
    /// Gezählt wird je Abfrage: Der Direktvermarkter wiederholt dieselbe in kurzem Takt, eine Gerätesuche fragt jedes Register nur einmal
    /// je Lauf. Unpassendes dazwischen stört nicht (Lesen beim Verbinden, ein zweites Gerät hinter derselben Adresse).
    fn merke_passend(&mut self, ip: &str, muster: Muster, now: f64) -> bool {
        // Neben einem erkannten Direktvermarkter wird niemand allein durch Schreiben zu einem.
        if DV_WRITE_FUNCTION_CODES.contains(&muster.0) && !self.erkannt(ip) && !self.andere_erkannte(ip, now).is_empty() {
            return false;
        }
        let g = self.gegenstelle(ip, now);
        let neu = mitzaehlen(&mut g.passend, muster, now).regelmaessig(DV_CLIENT_MIN_SPAN_MS) && !g.erkannt;
        g.erkannt |= neu;
        neu
    }

    /// Eine unpassende Abfrage merken. `true` = sie kehrt schon länger regelmäßig wieder.
    fn merke_unpassend(&mut self, ip: &str, muster: Muster, now: f64) -> bool {
        mitzaehlen(&mut self.gegenstelle(ip, now).unpassend, muster, now).regelmaessig(DV_PROFILE_HINT_SPAN_MS)
    }

    fn erkannt(&self, ip: &str) -> bool {
        self.liste.iter().any(|g| g.erkannt && g.ip == ip)
    }

    /// Andere erkannte Direktvermarkter, die sich in den letzten zwei Stunden gemeldet haben.
    fn andere_erkannte(&self, ip: &str, now: f64) -> String {
        let ips = self.liste.iter().filter(|g| g.erkannt && g.ip != ip && now - g.letzte <= DV_UNKNOWN_WARN_MS).map(|g| g.ip.as_str());
        ips.collect::<Vec<_>>().join(", ")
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

    /// Systemhinweise 2 h nach dem letzten Vorkommen löschen und wartende zeigen; läuft bei jeder Abfrage und im Takt des Dienstes.
    pub fn expire_warning(&self) {
        let now = self.env.now_ms();
        let mut p = self.peers();
        if p.unpassend.as_ref().is_some_and(|h| now - h.um > DV_UNKNOWN_WARN_MS) {
            p.unpassend = None;
            self.env.set_warning(WARN_UNKNOWN, None);
        }
        if p.fremd.as_ref().is_some_and(|h| now - h.um > DV_UNKNOWN_WARN_MS) {
            p.fremd = None;
            self.env.set_warning(WARN_FOREIGN, None);
        }
        self.show_foreign(&mut p, now);
    }

    /// Fremde Befehle zeigen, [`DV_FOREIGN_WAIT_MS`] nach dem ersten noch nicht gezeigten Befehl des Absenders. Nach einem Neustart
    /// schreibt der Direktvermarkter vielleicht, bevor er erkannt ist. Das gilt auch, wenn schon ein anderes Gerät als
    /// Direktvermarkter gilt (R2-2-2: eine Hausautomatik, die öfter abfragt, ist früher erkannt).
    fn show_foreign(&self, p: &mut Gegenstellen, now: f64) {
        for f in std::mem::take(&mut p.wartend) {
            if now - f.seit < DV_FOREIGN_WAIT_MS {
                p.wartend.push(f);
                continue;
            }
            let andere = p.andere_erkannte(&f.ip, now);
            let herkunft = if andere.is_empty() {
                "DVhub erkennt gerade keinen Direktvermarkter. Ist es nicht dein Direktvermarkter, bitte prüfen, welches Gerät das ist."
                    .to_owned()
            } else {
                format!("Es ist nicht der erkannte Direktvermarkter ({andere}). Bitte prüfen, welches Gerät das ist.")
            };
            let message = format!(
                "Ein Gerät im Netz ({}) hat per Modbus einen Befehl an DVhub geschickt ({}). DVhub hat ihn umgesetzt: {}. {herkunft}",
                f.ip,
                self.local_time(f.um),
                f.wirkung
            );
            p.fremd = Some(Hinweis { um: f.um, ip: f.ip, als_dv: false });
            self.env.set_warning(WARN_FOREIGN, Some(message));
        }
    }

    /// Ein Absender ist neu als Direktvermarkter erkannt: Hinweise, die ihn als fremdes Gerät nennen, sind hinfällig, auch wenn
    /// beim Anzeigen schon ein anderes Gerät als Direktvermarkter galt.
    fn recognized(&self, p: &mut Gegenstellen, ip: &str) {
        p.wartend.retain(|f| f.ip != ip);
        let hinfaellig = |h: &Option<Hinweis>| h.as_ref().is_some_and(|h| !h.als_dv && h.ip == ip);
        if hinfaellig(&p.unpassend) {
            p.unpassend = None;
            self.env.set_warning(WARN_UNKNOWN, None);
        }
        if hinfaellig(&p.fremd) {
            p.fremd = None;
            self.env.set_warning(WARN_FOREIGN, None);
        }
    }

    /// Zeitpunkt für einen Hinweis, in der Zeitzone der Anlage.
    fn local_time(&self, ms: f64) -> String {
        let cfg = self.env.cfg();
        de_locale_string(ms, cfg.get("timeZone").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("Europe/Berlin"))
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

    /// Node `checkDvRequest(profile, req, remote)`, Teil vor der Ausführung: mitzählen und protokollieren. Liefert, was nicht passt; den
    /// Systemhinweis setzt danach [`Self::report`].
    fn check_dv_request(&self, profile: &str, req: &DvRequest, req_json: &Map<String, Value>, remote: &str) -> Option<String> {
        self.expire_warning();
        let now = self.env.now_ms();
        let ip = peer_ip(remote);
        // Node legt `state.dvUnknown` schon bei der ersten passenden Abfrage an.
        self.with(|s| {
            s.dv_unknown.get_or_insert_with(|| json!({"count": 0, "seen": {}, "last": null}));
        });
        let muster = (req.fc, req.addr, req.qty);
        let Some(reason) = classify_dv_request(profile, req) else {
            let mut p = self.peers();
            if p.merke_passend(ip, muster, now) {
                self.recognized(&mut p, ip);
            }
            return None;
        };
        let dv = self.peers().erkannt(ip);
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
        Some(reason)
    }

    /// Systemhinweis zu einem Rahmen, nachdem feststeht, was DVhub daraus gemacht hat (`done`).
    fn report(&self, profile: &str, req: &DvRequest, reason: Option<String>, remote: &str, done: &[DvStep]) {
        let now = self.env.now_ms();
        let ip = peer_ip(remote);
        let mut p = self.peers();
        let dv = p.erkannt(ip);
        let Some(reason) = reason else {
            if !dv && !done.is_empty() {
                let seit = p.wartend.iter().find(|f| f.ip == ip).map_or(now, |f| f.seit);
                p.wartend.retain(|f| f.ip != ip);
                if p.wartend.len() >= DV_CLIENT_MAX {
                    p.wartend.remove(0);
                }
                p.wartend.push(FremderBefehl { ip: ip.to_owned(), seit, um: now, wirkung: effect(done) });
                self.show_foreign(&mut p, now);
            }
            return;
        };
        let write = DV_WRITE_FUNCTION_CODES.contains(&req.fc);
        let regelmaessig = p.merke_unpassend(ip, (req.fc, req.addr, req.qty), now);
        let andere = p.andere_erkannte(ip, now);
        let niemand = !dv && andere.is_empty();
        // Fremde Lesungen (Gerätesuche im Heimnetz) stehen nur im Protokoll. Ausnahme: Niemand ist erkannt und eine Adresse fragt
        // regelmäßig dasselbe; das kann der Direktvermarkter mit falschem Profil sein. Höchstens stündlich.
        if !dv && !write && !(niemand && regelmaessig && p.unpassend.as_ref().is_none_or(|h| now - h.um >= DV_UNKNOWN_LOG_MS)) {
            return;
        }
        let label = match profile {
            "luox" => PROFILE_LABEL_LUOX,
            _ => PROFILE_LABEL_PLEXLOG,
        };
        let was = format!("das nicht zum Profil „{label}“ passt: {reason} ({}).", self.local_time(now));
        let ergebnis = if done.is_empty() {
            "DVhub hat es nicht umgesetzt.".to_owned()
        } else {
            format!("DVhub hat es trotzdem umgesetzt: {}.", effect(done))
        };
        let profil = format!(
            "DVhub erkennt gerade keinen Direktvermarkter. Ist {ip} dein Direktvermarkter, passt das gewählte Profil nicht zu ihm. Bitte prüfen: Einstellungen → System → „Direktvermarkter-Schnittstelle“."
        );
        let message = if dv {
            format!("Der Direktvermarkter ({ip}) hat etwas gesendet, {was} {ergebnis} Bitte mit dem Direktvermarkter klären.")
        } else if !write {
            format!("Ein Gerät im Netz ({ip}) fragt per Modbus regelmäßig etwas ab, {was} {profil}")
        } else {
            let versuch = if done.is_empty() { "wollte per Modbus etwas schreiben" } else { "hat per Modbus etwas geschrieben" };
            let herkunft = if niemand { profil } else { format!("Es ist nicht der erkannte Direktvermarkter ({andere}).") };
            format!("Ein Gerät im Netz ({ip}) {versuch}, {was} {ergebnis} {herkunft}")
        };
        p.unpassend = Some(Hinweis { um: now, ip: ip.to_owned(), als_dv: dv });
        self.env.set_warning(WARN_UNKNOWN, Some(message));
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

    /// Node `handleWriteSignal(addr, values)`: was der Befehl im Plexlog-Profil auslöst, und wie viele der Werte er dafür auswertet.
    fn write_signal(addr: u16, values: &[u16]) -> Option<(DvStep, usize)> {
        match (addr, values) {
            (0, [0, 0, ..]) => Some((DvStep::ForcedOff("fc16_addr0_0000"), 2)),
            (0, [0xffff, 0xffff, ..]) => Some((DvStep::ForcedOn("fc16_addr0_ffff"), 2)),
            (0, [0x00ff, 0x00ff, ..]) => Some((DvStep::ForcedOn("fc16_addr0_00ff"), 2)),
            (3, [1, ..]) => Some((DvStep::ForcedOff("fc16_addr3_0001"), 1)),
            (3, [0, ..]) => Some((DvStep::ForcedOn("fc16_addr3_0000"), 1)),
            _ => None,
        }
    }

    /// Plexlog-Schreibbefehl ausführen; liefert `forcedOff` danach. In die Register kommt nur, was der Befehl auswertet: Alles andere läse
    /// der Direktvermarkter dort als Messwert.
    async fn plexlog_write(&self, addr: u16, values: &[u16], until: Instant, done: &mut Vec<DvStep>) -> Result<Value, DvReject> {
        let (step, used) = Self::write_signal(addr, values).unzip();
        let forced = self.commit(step.into_iter().collect(), until, done).await?;
        self.set_regs(values.iter().take(used.unwrap_or(0)).enumerate().map(|(i, &v)| (u32::from(addr) + i as u32, v)));
        Ok(forced)
    }

    /// Aufträge an den Kern; ohne Aufträge nur der Stand fürs Protokoll. Übernommene stehen danach in `done`.
    async fn commit(&self, steps: Vec<DvStep>, until: Instant, done: &mut Vec<DvStep>) -> Result<Value, DvReject> {
        if steps.is_empty() {
            return Ok(self.env.forced_off());
        }
        let forced = self.env.commit(&steps, until).await?;
        *done = steps;
        Ok(forced)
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
        let pid = be16(frame, 2);
        let len = usize::from(be16(frame, 4));
        if pid != 0 || len < 2 || frame.len() < 6 + len {
            return None;
        }
        let fc = frame[7];

        let cfg = self.env.cfg();
        let profile = dv_interface_profile(&cfg);
        let req = Self::parse_for_check(frame, fc, len);
        let reason = req.as_ref().and_then(|(r, j)| self.check_dv_request(profile, r, j, remote));
        let mut done = Vec::new();
        let resp = self.answer(frame, remote, &cfg, profile, req.as_ref().map(|(_, j)| j), &mut done).await;
        if let Some((r, _)) = &req {
            self.report(profile, r, reason, remote, &done);
        }
        resp
    }

    /// Rahmen ausführen und beantworten; `done` = was der Kern übernommen hat.
    async fn answer(
        &self,
        frame: &[u8],
        remote: &str,
        cfg: &Value,
        profile: &str,
        j: Option<&Map<String, Value>>,
        done: &mut Vec<DvStep>,
    ) -> Option<Vec<u8>> {
        let (tid, len, unit, fc) = (be16(frame, 0), usize::from(be16(frame, 4)), frame[6], frame[7]);
        let write = DV_WRITE_FUNCTION_CODES.contains(&fc);
        let until = Instant::now() + COMMIT_TIMEOUT;
        let _writing = if write { Some(self.writing.lock().await) } else { None };
        if write && self.env.writes_paused() {
            return Some(self.rejected(DvReject::Nothalt, tid, unit, fc, remote, profile, j));
        }

        if profile == "luox" {
            return Some(match self.process_luox_frame(frame, remote, tid, unit, fc, len, cfg, until, done).await {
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
                    window(&luox_input_registers(&self.env.state_view(), cfg), addr, qty)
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
                let forced = match self.plexlog_write(addr, &[v], until, done).await {
                    Ok(f) => f,
                    Err(r) => return Some(self.rejected(r, tid, unit, fc, remote, profile, j)),
                };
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
                let forced = match self.plexlog_write(addr, &values, until, done).await {
                    Ok(f) => f,
                    Err(r) => return Some(self.rejected(r, tid, unit, fc, remote, profile, j)),
                };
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
        done: &mut Vec<DvStep>,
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
        let forced = self.commit(steps, until, done).await?;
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
            accept_loop(
                || l.accept(),
                |(sock, addr)| {
                    let Some(s) = me.upgrade() else { return false };
                    s.connection(sock, addr);
                    true
                },
            )
            .await;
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
        let mut net = self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = self.env.now_ms();
        net.sockets.retain(|v| !v.task.is_finished());
        let voll = net.sockets.len() >= MAX_CONNECTIONS;
        let platz = net.platz_schaffen();
        if voll && net.voll_protokolliert.is_none_or(|at| now - at >= DV_UNKNOWN_LOG_MS) {
            net.voll_protokolliert = Some(now);
            self.env.log("modbus_connections_full", json!({"remote": ip, "max": MAX_CONNECTIONS}), Some("warn"));
        }
        if !platz {
            return;
        }
        let remote = format!("{ip}:{}", addr.port());
        let me = self.me.clone();
        let untaetig_seit = Arc::new(Mutex::new(Some(Instant::now())));
        let seit = untaetig_seit.clone();
        let setze = move |t: Option<Instant>| *seit.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = t;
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
                setze(None);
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
                setze(Some(Instant::now()));
            }
        });
        net.sockets.push(Verbindung { ip, task: h.abort_handle(), untaetig_seit });
    }

    /// Node `close()`: nicht mehr lauschen und offene Verbindungen trennen.
    pub fn close(&self) {
        let mut net = self.net.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(h) = net.listener.take() {
            h.abort();
        }
        for v in net.sockets.drain(..) {
            v.task.abort();
        }
    }
}

impl Drop for DvServer {
    fn drop(&mut self) {
        self.close();
    }
}

/// Verbindungen annehmen, bis `take` `false` meldet. Nach einem Fehler (etwa: keine Dateinummern mehr frei) kurz warten: `accept`
/// liefert ihn sonst sofort wieder.
async fn accept_loop<T, F: Future<Output = std::io::Result<T>>>(mut accept: impl FnMut() -> F, mut take: impl FnMut(T) -> bool) {
    loop {
        let Ok(c) = accept().await else {
            tokio::time::sleep(ACCEPT_PAUSE).await;
            continue;
        };
        if !take(c) {
            break;
        }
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

    /// F1-11: Scheitert die Annahme (keine Dateinummern mehr), wartet die Schleife kurz, statt leer zu drehen.
    #[tokio::test(start_paused = true)]
    async fn annahme_wartet_nach_einem_fehler() {
        let n = std::cell::Cell::new(0_u32);
        let accept = || {
            n.set(n.get() + 1);
            let voll = n.get() < 100_000;
            async move { if voll { Err(std::io::Error::other("too many open files")) } else { Ok(()) } }
        };
        let _ = tokio::time::timeout(Duration::from_secs(10), accept_loop(accept, |()| false)).await;
        assert!((10..=200).contains(&n.get()), "{} Versuche in 10 s", n.get());
    }
}
