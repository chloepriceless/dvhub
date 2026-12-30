//! LG ESS Home 8/10 über die lokale HTTPS-Schnittstelle steuern – Treibervertrag A, **kein Node-Vorbild** (neu in 1.1, Beta,
//! am Gerät ungeprüft).
//!
//! Belege (abgerufen 21.12.2026): evcc `meter/lgpcs/lgpcs.go` + `meter/lgess.go` (Akku-Steuerung seit 0.200, Firmware ab
//! 10.05.7430/R2155), ioBroker `lg-ess-home` 0.4.1 (Lesefelder) und dessen Issue #49 (Verhalten am Gerät), pyess. Das Gerät
//! kennt **keinen Leistungs-Sollwert**, nur drei Akku-Einstellungen: Backup-Modus, Backup-SoC (darunter entlädt der Akku
//! nicht) und „Aufladen vom Netz“ (lädt mit fester, nicht einstellbarer Leistung bis zum Backup-SoC). Daraus macht DVhub
//! genau zwei eigene Zustände:
//!
//! | Zustand | backupmode | backup_soc | autocharge | Wirkung |
//! |---|---|---|---|---|
//! | Halten | on | SoC + 1 (wie evcc), nachgezogen ab [`HOLD_FOLLOW_PCT`] Abstand | 0 | Akku entlädt nicht; PV darf weiter laden |
//! | Netzladen | on | `lgEss.chargeSocPct` (95) | 1 | lädt aus dem Netz bis zum Ziel, Leistung legt das Gerät fest |
//!
//! War der Backup-Modus des Kunden an, geht DVhub in beiden Zuständen nie unter dessen Backup-SoC.
//!
//! **Eigenverbrauch ist kein eigener Zustand, sondern die Freigabe:** DVhub schreibt die vor dem ersten Befehl gelesenen und
//! gesicherten Originalwerte zurück, danach regelt das Gerät selbst.
//!
//! * **Kein Besitznachweis (Entscheidung 21.12.2026):** Der Betreiber bestätigt mit `lgEss.alleinigerSteuerer`, dass niemand sonst
//!   den Akku steuert. DVhub prüft nicht, von wem eine Einstellung stammt; Änderungen in der LG-App überschreibt es.
//! * **Kein Rückfall im Gerät (kein Decay), darum ist die Rückgabe Pflicht:** Vor dem ersten PUT speichert DVhub die gelesenen
//!   Einstellungen mit dem Gerät (Zertifikat, dazu die Adresse) dauerhaft. Solange sie gespeichert sind, steht die Rückgabe aus –
//!   auch über einen Neustart. Freigabe, Schalter aus, 2 min ohne Sollwert, Herunterfahren und Not-Halt schreiben sie zurück.
//!   Scheitert das, bleibt sie gespeichert, und DVhub wiederholt mit wachsendem Abstand (im Not-Halt höchstens fünfmal, gezählt in `dvhub-kern` `halt_retry`).
//! * **DVhubs eigene Werte werden nie als Kundenwerte gesichert:** Dasselbe Zertifikat ist dasselbe Gerät, auch unter einer neuen
//!   Adresse ([`same_device`]); seine alte Sicherung gilt weiter. Ist auch das Zertifikat neu, verrät sich das Gerät an den Werten:
//!   Stehen dort Einstellungen, die DVhub geschrieben hat ([`Backup::may_be_ours`]), sichert und steuert es nicht. Gleichen sie
//!   den Kundenwerten, gelten sie als die des Kunden.
//! * **Bestätigte Rückgabe:** „success“ genügt nicht. Die Sicherung bleibt (`Ds::confirm`), bis das Rücklesen nach der
//!   Einschwingzeit die Kundenwerte zeigt; ein Wiedereintritt bis dahin nutzt sie weiter. Bei Abweichung meldet DVhub und wiederholt.
//! * **Unerreichbares Gerät:** nach einem Fehler fragt DVhub erst nach 30 s wieder, dann mit wachsendem Abstand ([`Mem::quiet_until`]).
//! * **Einstellungen wie Flash behandeln:** geschrieben wird nur bei einem Zustandswechsel oder wenn das Gerät etwas anderes
//!   zeigt; höchstens `maxWritesPerDay` Versuche am Tag, für die Rückgabe [`RESTORE_RESERVE`] mehr. Kein Wiederholbefehl.
//! * **Herzschlag:** DVhub liest die Einstellungen im Takt `deviceRecheckMs` zurück und sendet bei Abweichung im nächsten Takt neu.
//! * Bekannte Firmware-Eigenheit (Community, ioBroker #49; evcc weckt deshalb mit einem kurzen Ladepuls): Erreicht der Akku
//!   den Backup-SoC, geht er in „Standby“ und entlädt nach dem Senken teils erst wieder nach etwas Laden oder Stopp/Start.
//!   DVhub sendet keinen Weckpuls (wäre Netzladen ohne Auftrag); Netzladen beginnt DVhub nur mit mindestens
//!   [`START_GAP_PCT`] Abstand zum Ziel.
//!
//! Messwerte kommen aus dem Modbus-Poller des Profils (SunSpec); HTTPS dient nur der Steuerung, dem Sichern und dem
//! Rücklesen. Das Passwort steht nur in der Config (`lgEss.password`) und im Host; der Treiber sieht es nie.

use crate::a_util::f;
use crate::battery_core::{AMethod, DriverA, Io, Lv};
use crate::js::{JsError, JsResult, fin_num, get, is_true, num, obj, path};
use async_trait::async_trait;
use dvhub_control::schedule_eval::CONTROL_PROTECTIVE_SOURCES;
use dvhub_core::ports::actuators::{RELEASE_NOT_APPLIED, RELEASE_OUTCOME_UNKNOWN, RELEASE_UNCONFIRMED};
use serde_json::Value;
use std::sync::{Mutex, PoisonError};

/// Name des Aktuators und des Profils.
pub const NAME: &str = "lg-ess-home-http";
/// Punkt im Tor.
pub const POINT: &str = "lgEssBattSettings";
/// Firmware-Freigabe (Patch der PMS-Version), wie evcc.
pub const MIN_FIRMWARE_PATCH: u32 = 7430;
/// Netzladen beginnt erst, wenn der SoC mindestens so weit unter dem Ziel liegt (sonst startet das Gerät nicht und fällt in
/// „Standby“, ioBroker #49).
pub const START_GAP_PCT: f64 = 8.0;
/// Höchster Backup-SoC beim Halten (Halten = SoC + 1, höchstens dies).
pub const HOLD_SOC: u8 = 100;
/// Ladeziel, wenn `lgEss.chargeSocPct` fehlt.
pub const DEFAULT_CHARGE_SOC: u8 = 95;
/// Gewöhnliche Schreibversuche am Tag, wenn `maxWritesPerDay` fehlt.
const DEFAULT_MAX_WRITES: f64 = 24.0;
/// Halten zieht den Backup-SoC nach, wenn der Ladestand mindestens so weit darüber liegt (Abstand gegen Pendeln und Flash-Writes).
pub const HOLD_FOLLOW_PCT: f64 = 5.0;
/// So viele Schreibversuche lässt das Nachziehen im Tagesbudget für Zustandswechsel übrig.
const HOLD_FOLLOW_KEEP: f64 = 4.0;
/// Reserve der Rückgabe über das Tagesbudget hinaus (Versuche am Tag); im Not-Halt gilt sie nicht. Ist auch
/// sie leer, gibt es noch einen Versuch je Stunde ([`RESTORE_EXHAUSTED_MS`]).
const RESTORE_RESERVE: f64 = 10.0;
/// Wiederholung einer gescheiterten Rückgabe: 30 s, dann jeweils doppelt, höchstens 15 min.
const RESTORE_RETRY_MS: f64 = 30_000.0;
const RESTORE_RETRY_MAX_MS: f64 = 900_000.0;
/// Läuft am Gerät womöglich noch Netzladen, wartet DVhub höchstens so lange.
const CHARGING_RETRY_MAX_MS: f64 = 60_000.0;
const RESTORE_EXHAUSTED_MS: f64 = 3_600_000.0;
/// Pause nach einem Fehler beim Lesen/Verbinden: 30 s, dann doppelt, höchstens 5 min.
const QUIET_MS: f64 = 30_000.0;
const QUIET_MAX_MS: f64 = 300_000.0;
/// Gesamtfrist aller Lesungen eines Schritts (echte Zeit): der Regeltakt wartet auf den Schritt.
const READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(2500);
/// So lange gilt eine gelesene Firmware-Angabe (spart eine Anfrage je Eintritt).
const SYSTEM_CACHE_MS: f64 = 600_000.0;
/// Im Not-Halt eine nicht übernommene Rückgabe in diesem Abstand erneut lesen.
const HALT_REREAD_MS: f64 = 60_000.0;
/// Frisch geschriebene Einstellungen erst nach dieser Zeit zurücklesen (das Gerät übernimmt sie mit Verzug).
const SETTLE_MS: f64 = 20_000.0;
/// So lange dürfen Messwerte fehlen, bevor DVhub zurückgibt. Kurz gehalten: Eine Lücke verdeckt auch steigende Last, und der letzte
/// Wert darf selbst schon 20 s alt sein (`telemetryMaxAgeMs`).
const TELEMETRY_GAP_MS: f64 = 30_000.0;
/// Abstand nach einer Ablehnung durch das Gerät: erst ein Regeltakt, dann doppelt, höchstens 5 min. Soll der Befehl ein womöglich
/// laufendes Netzladen beenden, höchstens [`CHARGING_RETRY_MAX_MS`] ([`Mem::next_put`]).
const REJECT_RETRY_MS: f64 = 10_000.0;
const REJECT_RETRY_MAX_MS: f64 = 300_000.0;

/// Fortsetzung einer Meldung „Rückgabe gescheitert“ im Not-Halt.
const HALT_NEXT: &str = "Im Not-Halt versucht DVhub es höchstens fünfmal erneut, danach wieder nach dem Aufheben";

fn on_off(b: bool) -> &'static str {
    if b { "an" } else { "aus" }
}

/// Hinweise, die der Status immer zeigt.
const LIMITATIONS: [&str; 4] =
    ["charge_power_not_settable", "discharge_power_not_settable", "modes_hold_and_grid_charge_only", "no_device_fallback"];

/// Beide Schalter des Betreibers (ab Werk aus): `lgEss.controlEnabled` und die Bestätigung `lgEss.alleinigerSteuerer`, dass
/// niemand sonst den Akku steuert. Nur ein echtes JSON-`true` zählt; sonst liest und schreibt der Treiber nichts über HTTPS
/// (außer der ausstehenden Rückgabe).
pub fn control_enabled(cfg: &Value) -> bool {
    ["lgEss.controlEnabled", "lgEss.alleinigerSteuerer"].iter().all(|p| path(cfg, p) == Some(&Value::Bool(true)))
}

/// Berechtigt für gewöhnliche Befehle: Schalter an **und** der Netz-Sollwert wird von diesem Treiber nachgebildet (ein
/// Profilwechsel auf ein anderes Profil am selben Gerät sperrt sofort).
pub fn authorized(cfg: &Value) -> bool {
    control_enabled(cfg)
        && path(cfg, "controlWrite.gridSetpointW.enabled") == Some(&Value::Bool(true))
        && path(cfg, "controlWrite.gridSetpointW.emulate").and_then(Value::as_str) == Some(NAME)
}

/// Ladeziel aus `lgEss.chargeSocPct` (20–100, sonst 95).
pub fn charge_soc(cfg: &Value) -> u8 {
    match fin_num(path(cfg, "lgEss.chargeSocPct")) {
        Some(x) if (20.0..=100.0).contains(&x) => x.round() as u8,
        _ => DEFAULT_CHARGE_SOC,
    }
}

/// Die drei Einstellungen als JSON (`backupMode`, `backupSoc`, `autoCharge`) – so reisen sie durch Kern, Tor und Sicherung.
pub fn settings(backup_mode: bool, backup_soc: u8, auto_charge: bool) -> Value {
    obj([("backupMode", backup_mode.into()), ("backupSoc", Value::from(backup_soc)), ("autoCharge", auto_charge.into())])
}

/// Einstellungen aus JSON; `None`, wenn nicht genau die drei gültigen Felder da sind.
pub fn parse_settings(v: &Value) -> Option<(bool, u8, bool)> {
    let m = get(v, "backupMode").and_then(Value::as_bool)?;
    let s = get(v, "backupSoc").and_then(Value::as_u64).filter(|s| *s <= 100)?;
    let a = get(v, "autoCharge").and_then(Value::as_bool)?;
    Some((m, s as u8, a))
}

/// Einstellungen eines eigenen Zustands (aus der Entscheidung).
fn settings_of(decision: &Value) -> Option<Value> {
    let s = get(decision, "settings")?;
    parse_settings(s).map(|_| s.clone())
}

fn mode_of(v: &Value) -> Option<&str> {
    get(v, "mode").and_then(Value::as_str)
}

/// Feste Netzladeleistung des Geräts, wenn `gridChargeW` fehlt: obere Grenze der Berichte (4–6 kW, ioBroker #49).
pub const DEFAULT_GRID_CHARGE_W: f64 = 6000.0;

/// Ein laufendes Netzladen bleibt, solange der Plan noch diesen Anteil der festen Ladeleistung will (starten: die volle). Sonst
/// beendete jede Lastschwankung es, und Stunden- und Tagesgrenze wären in Minuten verbraucht.
const KEEP_CHARGE_SHARE: f64 = 0.5;

/// Zielzustand aus Sollwert und Messwerten (rein, ohne E/A). Geplante Akku-Leistung (+ = Laden) aus der Energiebilanz:
/// `PV + Netz-Soll − Last`. Ohne frischen SoC kein eigener Zustand.
///
/// * Netzladen, wenn der Plan Netzbezug will (`setpointW > bandW`) und dabei mindestens die **feste Ladeleistung** des Geräts
///   (`gridChargeW`, Vorgabe 6 kW, und `chargeMinW`) in den Akku gehen darf – sonst überschritte das Gerät den geplanten bzw.
///   von der Netzanschluss-Grenze geklemmten Bezug –, die Ladegrenze (`lim.maxChargeW`) sie zulässt, Netzladen erlaubt ist
///   (`noGridCharge`/`noCharge` nicht gesetzt) und der SoC weit genug unter dem Ziel liegt; sonst Halten.
/// * Läuft das Netzladen, genügt dem Plan [`KEEP_CHARGE_SHARE`] davon. Echte Grenzen kennen diesen Spielraum nicht und beenden es
///   sofort: Last − PV + feste Ladeleistung über der Decke für den Netzbezug (`lgess.importCeilingW`: Netzanschluss, §14a) oder ein
///   Sollwert aus einer Schutz-Quelle (§14a, Akku-Hilfe des Netzanschlusses, auch für Peak Shaving).
/// * Halten, wenn der Akku weder laden noch entladen soll (|geplant| < `holdBandW`) und es etwas zu halten gibt (Last über PV);
///   ein bestehendes Halten bleibt, bis der Plan deutlich (`holdBandW` + 200 W) Entladen will. Backup-SoC = SoC + 1 beim
///   Eintritt (wie evcc; ein höherer Backup-SoC ließe das Gerät weiter aus dem Netz laden, ioBroker #49); nachgezogen erst,
///   wenn der SoC [`HOLD_FOLLOW_PCT`] darüber liegt, nie nach unten.
/// * Beide Zustände nie unter dem Backup-SoC des Kunden (`lgess.floorSoc`, nur bei dessen eingeschaltetem Backup-Modus).
/// * Sonst Eigenverbrauch = Freigabe (`kind: self`), auch beim Entladen und beim Laden aus PV-Überschuss (macht das Gerät selbst).
/// * Neue Einstellungen nur im Tagesbudget; höchstens `reentryMaxPerHour` (6) Eintritte je Stunde (`lgess.entriesLastHour`).
pub fn decide_mode(args: &Value, writes_today: u32) -> Value {
    let (tel, opts, target, cfg) = (&args["tel"], &args["opts"], &args["target"], &args["cfg"]);
    let selfr = |r: &str| obj([("kind", "self".into()), ("reason", r.into())]);
    if !control_enabled(cfg) {
        return selfr("control_disabled");
    }
    let (Some(pv), Some(load)) = (fin_num(get(tel, "pvW")), fin_num(get(tel, "loadW"))) else {
        return selfr("telemetry_missing");
    };
    let setpoint = fin_num(get(args, "setpointW")).unwrap_or(0.0);
    let opt = |k: &str, d: f64| {
        let x = f(opts, k);
        if x.is_finite() && x >= 0.0 { x } else { d }
    };
    let (band, charge_min, grid_charge, hold_band, max_writes, per_hour) = (
        opt("bandW", 300.0),
        opt("chargeMinW", 1000.0),
        opt("gridChargeW", DEFAULT_GRID_CHARGE_W),
        opt("holdBandW", 500.0),
        opt("maxWritesPerDay", DEFAULT_MAX_WRITES),
        opt("reentryMaxPerHour", 6.0),
    );
    let planned = pv + setpoint - load;
    let prev = mode_of(&args["prev"]);
    let prev_settings = get(&args["prev"], "settings").and_then(parse_settings);
    if prev.is_none() && fin_num(path(args, "lgess.entriesLastHour")).is_some_and(|n| n >= per_hour) {
        return selfr("entry_limit_hour");
    }
    let Some(soc) = fin_num(get(tel, "socPct")).filter(|s| (0.0..=100.0).contains(s)) else {
        return selfr("soc_missing");
    };
    let floor = fin_num(path(args, "lgess.floorSoc")).filter(|x| (0.0..=100.0).contains(x)).map_or(0, |x| x as u8);
    let target_soc = charge_soc(cfg).max(floor);
    let grid_ok = !is_true(get(target, "noGridCharge")) && !is_true(get(target, "noCharge"));
    let lim_ok = fin_num(path(args, "lim.maxChargeW")).is_none_or(|m| m <= 0.0 || m >= grid_charge);
    let protective = get(target, "source").and_then(Value::as_str).is_some_and(|s| CONTROL_PROTECTIVE_SOURCES.contains(&s));
    let fits = fin_num(path(args, "lgess.importCeilingW")).is_none_or(|c| load - pv + grid_charge <= c);
    let share = if prev == Some("charge") && !protective { KEEP_CHARGE_SHARE } else { 1.0 };
    let wants_charge = grid_ok && lim_ok && fits && setpoint > band && planned >= charge_min.max(grid_charge * share);
    let (mode, reason) = if wants_charge {
        if prev != Some("charge") && soc >= f64::from(target_soc) - START_GAP_PCT {
            ("hold", "charge_target_near")
        } else {
            ("charge", "grid_charge")
        }
    } else if (prev == Some("hold") && planned > -(hold_band + 200.0)) || (planned.abs() < hold_band && load - pv > 100.0) {
        // Halten bleibt bis deutlich unter dem Band (Hysterese 200 W); neu gehalten wird nur bei Netzbezug für die Last.
        ("hold", "hold")
    } else {
        return obj([("kind", "self".into()), ("reason", "self_consumption".into()), ("plannedBatteryW", num(planned.round()))]);
    };
    let hold = (true, (soc.ceil() as u8).saturating_add(1).min(HOLD_SOC).max(floor), false);
    let s = if mode == "charge" {
        (true, target_soc, true)
    } else if prev == Some("hold")
        && let Some(p) = prev_settings
        && (soc < f64::from(p.1) + HOLD_FOLLOW_PCT || f64::from(writes_today) + HOLD_FOLLOW_KEEP >= max_writes)
    {
        p
    } else {
        hold
    };
    if prev_settings != Some(s) && f64::from(writes_today) >= max_writes {
        return selfr("write_budget_exhausted");
    }
    let bw = if mode == "charge" { planned.round() } else { 0.0 };
    obj([
        ("kind", "power".into()),
        ("mode", mode.into()),
        ("settings", settings(s.0, s.1, s.2)),
        ("batteryW", num(bw)),
        ("plannedBatteryW", num(planned.round())),
        ("reason", reason.into()),
    ])
}

/// Gerät und Klartext der gespeicherten Sicherung aus dem dauerhaften Zustand (`driverState`), für den Rahmen nach einem Profilwechsel.
pub fn stored_backup(driver_state: &Value) -> Option<(String, String)> {
    let b = get(driver_state, "backup").and_then(Backup::parse)?;
    Some((get(&b.device, "endpoint").and_then(Value::as_str)?.to_string(), b.text()))
}

type Triple = (bool, u8, bool);

fn tv(t: Triple) -> Value {
    settings(t.0, t.1, t.2)
}

/// Gerät (`{endpoint, cert}`) einer Lesung oder Sicherung; `None`, wenn Endpunkt oder Fingerabdruck fehlen.
fn device_of(v: &Value) -> Option<Value> {
    let d = get(v, "device")?;
    (get(d, "endpoint").and_then(Value::as_str).is_some() && get(d, "cert").and_then(Value::as_str).is_some()).then(|| d.clone())
}

/// Ist `now` das Gerät, zu dem die Sicherung gehört? Es zählt nur das Zertifikat: Die Adresse kann sich ändern (DHCP, neuer Router),
/// und wer sie für ein Merkmal des Geräts hielte, sicherte danach DVhubs eigene Werte als Kundenwerte.
pub fn same_device(bound: &Value, now: &Value) -> bool {
    let cert = |d| get(d, "cert").and_then(Value::as_str);
    cert(bound).is_some_and(|c| cert(now) == Some(c))
}

/// Akku-Einstellungen vor DVhub und das Gerät, zu dem sie gehören.
#[derive(Clone, Debug, PartialEq)]
struct Backup {
    settings: Triple,
    device: Value,
    /// Alles, was DVhub seit dieser Sicherung als eigenen Zustand gesendet hat (ohne Wiederholungen). Welcher davon am Gerät steht, ist
    /// nach einem nicht übernommenen Befehl offen, darum alle.
    own: Vec<Triple>,
}

impl Backup {
    fn parse(v: &Value) -> Option<Self> {
        let own = get(v, "own").and_then(Value::as_array).map(|a| a.iter().filter_map(parse_settings).collect()).unwrap_or_default();
        Some(Self { settings: parse_settings(v)?, device: device_of(v)?, own })
    }
    /// Könnte das am Gerät Gelesene von DVhub stammen? Eine Sicherung ohne `own` (vor dem 23.12.2026 gespeichert) weiß es nicht; dann
    /// gilt jedes Netzladen als eigenes. Was den Kundenwerten gleicht, zählt nie als eigenes: Es zu sichern ist dem Wert nach richtig,
    /// gleich wer es geschrieben hat (Halten gleicht bei hoher Reserve des Kunden genau seinen Werten).
    fn may_be_ours(&self, got: Triple) -> bool {
        !self.restored(got) && (self.own.contains(&got) || (self.own.is_empty() && got.0 && got.2))
    }
    /// Untergrenze für DVhubs eigene Zustände: der Backup-SoC des Kunden, wenn sein Backup-Modus an war.
    fn floor(&self) -> u8 {
        if self.settings.0 { self.settings.1 } else { 0 }
    }
    /// Zeigt das Gerät den Zustand von vor DVhub? Bei ausgeschaltetem Backup-Modus ist der Backup-SoC wirkungslos, und das Gerät
    /// lässt ihn womöglich stehen – dann zählt er nicht.
    fn restored(&self, got: Triple) -> bool {
        let (mode, soc, auto) = self.settings;
        got.0 == mode && got.2 == auto && (!mode || got.1 == soc)
    }
    fn to_value(&self) -> Value {
        let mut v = tv(self.settings);
        v["device"] = self.device.clone();
        v["own"] = self.own.iter().map(|t| tv(*t)).collect();
        v
    }
    /// Klartext für Meldungen, damit sich die Werte auch von Hand in der LG-App zurückstellen lassen.
    fn text(&self) -> String {
        let (m, s, a) = self.settings;
        format!("Backup-Modus {}, Backup-SoC {s} %, Aufladen vom Netz {}", on_off(m), on_off(a))
    }
}

/// Dauerhafter Treiberzustand (`driverState` im Kernspeicher). Mehr merkt sich DVhub nicht.
#[derive(Clone, Debug, Default, PartialEq)]
struct Ds {
    /// Sicherung **und** Kennzeichen in einem: gesetzt = DVhub hat (vielleicht) geschrieben, die Rückgabe steht aus.
    backup: Option<Backup>,
    /// Die Rückgabe von `backup` ist gesendet und vom Gerät angenommen, aber noch nicht zurückgelesen (`true` = im laufenden
    /// Not-Halt gesendet, dort geht es mit [`DriverA::halt_follow_up`] weiter). DVhub führt dann nicht.
    confirm: Option<bool>,
    /// Sicherungen früherer Geräte, deren Rückgabe der Betreiber durch Ausschalten beendet hat. Kommt so ein Gerät wieder, gilt
    /// diese Sicherung – dort stehen womöglich noch DVhubs Werte.
    parked: Vec<Backup>,
    /// Tagesbudget: (Tag, Schreibversuche einschließlich Rückgaben).
    budget: (i64, u32),
    /// Die Ablage war beim Start nicht lesbar: ob eine Rückgabe aussteht, ist unbekannt – DVhub steuert nicht.
    unreadable: bool,
}

impl Ds {
    fn parse(v: &Value) -> Self {
        let b = get(v, "budget");
        let n = |k: &str| b.and_then(|b| get(b, k)).and_then(Value::as_i64).unwrap_or(0);
        Self {
            backup: get(v, "backup").and_then(Backup::parse),
            confirm: get(v, "confirm").and_then(Value::as_bool),
            parked: get(v, "parked").and_then(Value::as_array).map(|a| a.iter().filter_map(Backup::parse).collect()).unwrap_or_default(),
            budget: (n("day"), u32::try_from(n("n")).unwrap_or(0)),
            unreadable: is_true(get(v, "unreadable")),
        }
    }
    fn load(io: &Io) -> Self {
        Self::parse(&io.driver_state())
    }
    /// Speichern; `false` = nicht gespeichert (dann geht kein neuer Befehl hinaus, nur die Rückgabe).
    fn save(&self, io: &Io) -> bool {
        io.set_driver_state(obj([
            ("backup", self.backup.as_ref().map_or(Value::Null, Backup::to_value)),
            ("confirm", self.confirm.map_or(Value::Null, Value::from)),
            ("parked", Value::Array(self.parked.iter().map(Backup::to_value).collect())),
            ("budget", obj([("day", Value::from(self.budget.0)), ("n", Value::from(self.budget.1))])),
        ]))
    }
    /// Für Aufrufe des Kerns **mit** Besitz: DVhub führt (wieder), also gilt „wird bestätigt“ nicht mehr. Die Sicherung bleibt.
    fn load_leading(io: &Io) -> Self {
        let mut ds = Self::load(io);
        if ds.confirm.take().is_some() {
            ds.save(io);
        }
        ds
    }
    fn writes_today(&self, now_ms: f64) -> u32 {
        if self.budget.0 == day_of(now_ms) { self.budget.1 } else { 0 }
    }
}

/// Flüchtiger Teil (nur dieser Lauf).
#[derive(Default)]
struct Mem {
    /// Zuletzt gesendete Einstellungen (Ausgang bestätigt oder unklar) und Zeitpunkt (monoton).
    last_put: Option<(Triple, f64)>,
    /// Das Gerät zeigt nach der Einschwingzeit etwas anderes: im nächsten Takt erneut senden (im Budget).
    resend: bool,
    /// Das eingetragene Gerät ist nicht das der Sicherung.
    other_device: bool,
    /// Gescheiterte Rückgaben in Folge und frühester nächster Versuch (monoton).
    restore_fails: u32,
    next_restore: f64,
    /// Letzter Rückgabeversuch, der hinausging und dem kein anderer Befehl folgte (monoton): bei leerer Reserve einer je Stunde.
    last_restore: Option<f64>,
    /// Lädt das Gerät womöglich aus dem Netz? `None` = unbekannt, gilt wie ja: nach einem Neustart, oder die letzte Lesung kam, bevor
    /// der Befehl davor eingeschwungen war ([`Self::saw_charging`]).
    charging: Option<bool>,
    /// Bestätigung: ab wann zurücklesen (monoton), und ob Fehlschlag/Unlesbarkeit schon gemeldet sind.
    confirm_at: Option<f64>,
    confirm_logged: bool,
    /// Pause nach Lese- und Verbindungsfehlern: Fehler in Folge, Ende (monoton), letzter Grund.
    net_fails: u32,
    quiet_until: f64,
    quiet_why: String,
    /// Zuletzt gelesene Firmware-Angabe und Zeitpunkt (monoton).
    system: Option<(Value, f64)>,
    /// Eintritte (monoton, ms) für die Stundengrenze.
    entries: Vec<f64>,
    /// Letzte vollständige Messwerte (PV, Last, SoC) und Zeitpunkt (monoton), für kurze Lücken.
    last_tel: Option<(Value, f64)>,
    /// Vom Gerät abgelehnte Befehle in Folge und Zeitpunkt der letzten Ablehnung (monoton).
    rejects: u32,
    rejected_at: f64,
}

impl Mem {
    /// Neue Führung bzw. fertige Rückgabe: alles zu den Befehlen vergessen, Eintritte und Erreichbarkeit behalten.
    fn reset(&mut self) {
        let m = std::mem::take(self);
        *self = Self {
            entries: m.entries,
            net_fails: m.net_fails,
            quiet_until: m.quiet_until,
            quiet_why: m.quiet_why,
            system: m.system,
            last_tel: m.last_tel,
            ..Self::default()
        };
    }
    /// Eine Lesung von „Aufladen vom Netz“. Sie gilt, sobald der letzte Befehl eingeschwungen ist; davor kann das Gerät noch das
    /// Alte zeigen, dann zählt nur ein gelesenes Ja.
    fn saw_charging(&mut self, on: bool, now: f64) {
        let settled = self.last_put.is_none_or(|(_, at)| now - at >= SETTLE_MS);
        self.charging = if on || settled { Some(on) } else { self.charging.filter(|c| *c) };
    }
    /// Wartezeit nach der `n`-ten gescheiterten Rückgabe in Folge.
    fn restore_wait(&self) -> f64 {
        let max = if self.charging.unwrap_or(true) { CHARGING_RETRY_MAX_MS } else { RESTORE_RETRY_MAX_MS };
        backoff(RESTORE_RETRY_MS, self.restore_fails, max)
    }
    /// Frühester nächster Befehl `target` nach Ablehnungen (monoton). Beendet er ein womöglich laufendes Netzladen, wartet DVhub
    /// höchstens so lange wie bei der Rückgabe: Eine Grenze (§14a, Netzanschluss) darf nicht 5 min hinter alten Ablehnungen stehen.
    fn next_put(&self, target: Triple) -> f64 {
        if self.rejects == 0 {
            return 0.0;
        }
        let ends_charging = !target.2 && self.charging.unwrap_or(true);
        let max = if ends_charging { CHARGING_RETRY_MAX_MS } else { REJECT_RETRY_MAX_MS };
        self.rejected_at + backoff(REJECT_RETRY_MS, self.rejects, max)
    }
}

/// `base`, dann jeweils doppelt, höchstens `max` (`n` = Fehler in Folge, ab 1).
/// Not-Halt nach Gerätetausch bei ausgeschalteter Steuerung: Das alte Gerät ist nicht mehr eingetragen, seine Kundenwerte sind nur
/// aufbewahrt. Wiederholen erreichte es nicht.
fn old_device_gone() -> Value {
    obj([
        ("ok", true.into()),
        ("release", RELEASE_UNCONFIRMED.into()),
        ("retry", false.into()),
        ("outcome", RELEASE_OUTCOME_UNKNOWN.into()),
        ("error", "LG ESS: früheres Gerät nicht mehr eingetragen, Rückgabe nicht feststellbar, seine Einstellungen sind aufbewahrt".into()),
    ])
}

fn backoff(base: f64, n: u32, max: f64) -> f64 {
    (base * f64::from(1u32 << n.saturating_sub(1).min(10))).min(max)
}

/// Treiber `lg-ess-home-http`.
#[derive(Default)]
pub struct LgEssHttp {
    mem: Mutex<Mem>,
}

fn day_of(now_ms: f64) -> i64 {
    if now_ms.is_finite() { (now_ms / 86_400_000.0).floor() as i64 } else { 0 }
}

/// Ging nachweislich nichts hinaus (gesperrt, ausgeschaltet, nicht verbunden)? Eine Ablehnung durch das Gerät zählt nicht dazu.
fn definitely_not_sent(e: &JsError) -> bool {
    crate::battery_core::is_blocked_error(e)
        || ["not_sent", "lgess_control_disabled", "config_unsafe", "endpoint_changed"].iter().any(|c| e.code_is(c))
        || e.extra.get("delivery").and_then(Value::as_str) == Some("notSent")
}

/// Hat das Gerät den Befehl eindeutig abgelehnt?
fn rejected(e: &JsError) -> bool {
    e.extra.get("delivery").and_then(Value::as_str) == Some("rejected")
}

fn not_sent(msg: impl Into<String>) -> JsError {
    JsError::coded("not_sent", msg.into())
}

/// Schreibversuche am Tag für gewöhnliche Befehle; Rückgaben dürfen [`RESTORE_RESERVE`] darüber hinaus.
fn max_writes(cfg: &Value) -> f64 {
    fin_num(path(cfg, "controlWrite.gridSetpointW.batteryActuator.maxWritesPerDay")).filter(|x| *x >= 0.0).unwrap_or(DEFAULT_MAX_WRITES)
}

impl LgEssHttp {
    pub fn new() -> Self {
        Self::default()
    }

    fn mem(&self) -> std::sync::MutexGuard<'_, Mem> {
        self.mem.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lesung(en) mit Gesamtfrist. Ein Fehler beginnt die Pause, ein Erfolg beendet sie.
    async fn guarded<T>(&self, io: &Io, run: impl Future<Output = JsResult<T>> + Send) -> JsResult<T> {
        let r = tokio::time::timeout(READ_BUDGET, run)
            .await
            .unwrap_or_else(|_| Err(JsError::coded("lgess_timeout", "LG ESS: keine Antwort in der Frist des Regeltakts")));
        match &r {
            Ok(_) => self.mem().net_fails = 0,
            Err(e) => self.note_unreachable(io, &e.message),
        }
        r
    }

    fn note_unreachable(&self, io: &Io, why: &str) {
        let outstanding = Ds::load(io).backup.is_some();
        let (first, wait) = {
            let mut m = self.mem();
            m.net_fails = m.net_fails.saturating_add(1);
            let max = if outstanding && m.charging.unwrap_or(true) { CHARGING_RETRY_MAX_MS } else { QUIET_MAX_MS };
            let wait = backoff(QUIET_MS, m.net_fails, max);
            m.quiet_until = io.mono_now() + wait;
            m.quiet_why = why.to_string();
            (m.net_fails == 1, wait)
        };
        if first {
            io.log(
                "lgess_unreachable",
                obj([("text", format!("{why}. DVhub fragt in {:.0} s wieder, danach mit wachsendem Abstand.", wait / 1000.0).into())]),
                Lv::Warn,
            );
        }
    }

    fn quiet(&self, io: &Io) -> bool {
        io.mono_now() < self.mem().quiet_until
    }

    async fn read(io: &Io) -> JsResult<(Triple, Option<Value>)> {
        let v = io.lgess_read("batt").await?;
        let got = parse_settings(&v).ok_or_else(|| JsError::coded("lgess_settings_unreadable", "LG ESS: Akku-Einstellungen unlesbar"))?;
        Ok((got, device_of(&v)))
    }

    /// Der eine Schreibweg: Budget prüfen und zählen, dauerhaft speichern, dann genau ein PUT an das Gerät der Sicherung.
    async fn put(&self, io: &Io, target: Triple, restore: bool, limit: f64, quick: bool) -> JsResult<()> {
        let before = Ds::load(io);
        let mut ds = before.clone();
        let Some(b) = ds.backup.as_mut() else {
            return Err(not_sent("LG ESS: keine Sicherung gespeichert – nichts gesendet"));
        };
        if !restore && !b.own.contains(&target) {
            b.own.push(target);
        }
        let device = b.device.clone();
        let n = ds.writes_today(io.now());
        if f64::from(n) >= limit {
            return Err(not_sent("LG ESS: Tagesbudget für Schreibbefehle erschöpft – nichts gesendet"));
        }
        ds.budget = (day_of(io.now()), n + 1);
        if !ds.save(io) {
            if !restore {
                return Err(not_sent("LG ESS: Zustand nicht speicherbar – nichts gesendet"));
            }
            // Die Rückgabe geht trotzdem hinaus, sonst liefe das Netzladen weiter. Ohne Ablage zählt aber niemand mit: dieselbe
            // höchstens einmal je Stunde, beim Beenden immer.
            let sent = {
                let m = self.mem();
                m.last_put.is_some_and(|p| p.0 == target) && m.last_restore.is_some_and(|at| io.mono_now() - at < RESTORE_EXHAUSTED_MS)
            };
            if sent && !quick {
                return Err(not_sent("gesendet, aber nicht gespeichert – bitte Speicherplatz prüfen"));
            }
        }
        let r = io.lgess_set(POINT, tv(target), device, restore, quick).await;
        match &r {
            Err(e) if definitely_not_sent(e) => {
                before.save(io);
                // Weder gesperrt noch ausgeschaltet noch anderes Gerät: es war nicht zu erreichen.
                if e.code.is_none() && !crate::battery_core::is_blocked_error(e) {
                    self.note_unreachable(io, &e.message);
                }
            }
            // Eindeutig abgelehnt: am Gerät gilt weiter das Alte, der nächste Takt versucht es wieder, dann mit wachsendem Abstand.
            Err(e) if !restore && rejected(e) => {
                let mut m = self.mem();
                m.rejects = m.rejects.saturating_add(1);
                m.rejected_at = io.mono_now();
            }
            _ => {
                let mut m = self.mem();
                (m.rejects, m.rejected_at) = (0, 0.0);
                m.last_put = Some((target, io.mono_now()));
                m.resend = false;
                m.last_restore = restore.then(|| io.mono_now());
                if !restore {
                    // Vom Netzladen weg erst, wenn das Gerät es bestätigt; hin sofort.
                    m.charging = Some(target.2 || m.charging == Some(true));
                }
            }
        }
        r.map(|_| ())
    }

    /// Anderes Gerät eingetragen **und** ausgeschaltet: der Betreiber hat die Führung des alten beendet. Die Sicherung bleibt
    /// beiseitegelegt, falls das Gerät wiederkommt.
    fn park(&self, io: &Io, mut ds: Ds, b: &Backup) -> bool {
        ds.parked.push(b.clone());
        ds.backup = None;
        ds.confirm = None;
        if !ds.save(io) {
            return false;
        }
        *self.mem() = Mem::default();
        io.log(
            "lgess_restore_abandoned",
            obj([(
                "text",
                format!("LG ESS: Das frühere Gerät ist nicht mehr eingetragen, DVhub kann ihm nichts zurückgeben. Bitte dort in der LG-App einstellen: {}.", b.text()).into(),
            )]),
            Lv::Warn,
        );
        true
    }

    fn log_restore_failed(&self, io: &Io, b: &Backup, why: &str, next: &str, other: bool) {
        let swap = if other {
            " Am eingetragenen Gerät ist das Zertifikat ein anderes (neues Gerät oder neues Zertifikat). Zuerst dort in der LG-App die eigenen Akku-Einstellungen prüfen, danach die Akku-Steuerung aus- und nach einer Minute wieder einschalten."
        } else {
            ""
        };
        io.log(
            "lgess_restore_failed",
            obj([(
                "text",
                format!(
                    "LG ESS: Rückgabe der Akku-Einstellungen gescheitert ({why}). {next}; von Hand in der LG-App einstellen: {}.{swap}",
                    b.text()
                )
                .into(),
            )]),
            Lv::Error,
        );
    }
}

#[async_trait]
impl DriverA for LgEssHttp {
    fn label(&self) -> String {
        "LG ESS Home (HTTPS)".into()
    }
    fn defaults(&self) -> Value {
        serde_json::json!({
            "regulateEveryMs": 10000, "chargeMinW": 1000, "gridChargeW": 6000, "holdBandW": 500, "minModeDwellMs": 300000,
            "maxWritesPerDay": 24, "deviceRecheckMs": 60000
        })
    }
    fn has(&self, m: AMethod) -> bool {
        matches!(m, AMethod::Decide | AMethod::ChangeDue | AMethod::Verify)
    }
    fn rollback_unsent_entry(&self) -> bool {
        true
    }
    fn outstanding(&self, driver_state: &Value) -> Option<Value> {
        let ds = Ds::parse(driver_state);
        ds.backup.filter(|_| ds.confirm.is_none()).map(|b| b.to_value())
    }
    fn unconfirmed(&self, driver_state: &Value) -> Option<Value> {
        let ds = Ds::parse(driver_state);
        ds.backup.filter(|_| ds.confirm == Some(false)).map(|b| b.to_value())
    }
    fn follow_up_pending(&self, driver_state: &Value) -> bool {
        let ds = Ds::parse(driver_state);
        ds.backup.is_some() && ds.confirm.is_some()
    }
    /// Rückgabe bestätigen: nach der Einschwingzeit zurücklesen. Erst wenn das Gerät die Kundenwerte zeigt, ist die Sicherung
    /// erledigt. Sonst melden und (außer im Not-Halt) den Besitz zurückgeben, damit die Freigabe begrenzt wiederholt.
    async fn follow_up(&self, io: &Io, halt: bool) -> Option<Value> {
        let mut ds = Ds::load(io);
        let b = ds.backup.clone()?;
        if !halt && ds.confirm == Some(true) {
            // Der Not-Halt ist vorbei; ein neuer beginnt mit einem eigenen Versuch.
            ds.confirm = Some(false);
            ds.save(io);
            self.mem().confirm_logged = false;
        }
        let now = io.mono_now();
        if now < *self.mem().confirm_at.get_or_insert(now + SETTLE_MS) || self.quiet(io) {
            return None;
        }
        let (got, device) = match self.guarded(io, Self::read(io)).await {
            Ok(x) => x,
            Err(e) => {
                if !std::mem::replace(&mut self.mem().confirm_logged, true) {
                    io.log(
                        "lgess_restore_unconfirmed",
                        obj([(
                            "text",
                            format!(
                                "LG ESS: Rückgabe gesendet, aber nicht nachprüfbar ({}). DVhub liest weiter. Soll: {}.",
                                e.message,
                                b.text()
                            )
                            .into(),
                        )]),
                        Lv::Warn,
                    );
                }
                return None;
            }
        };
        if !device.is_some_and(|d| same_device(&b.device, &d)) {
            if !halt && !control_enabled(&io.cfg()) {
                self.park(io, ds, &b);
            } else {
                self.mem().confirm_at = Some(now + HALT_REREAD_MS);
            }
            return None;
        }
        if b.restored(got) {
            ds.backup = None;
            ds.confirm = None;
            if ds.save(io) {
                self.mem().reset();
                io.log("lgess_restore_confirmed", obj([("text", format!("LG ESS: Rückgabe bestätigt: {}.", b.text()).into())]), Lv::Info);
            }
            return None;
        }
        if halt {
            self.mem().confirm_at = Some(now + HALT_REREAD_MS);
            if !std::mem::replace(&mut self.mem().confirm_logged, true) {
                self.log_restore_failed(io, &b, "vom Gerät nicht übernommen", HALT_NEXT, false);
            }
            return None;
        }
        ds.confirm = None;
        if !ds.save(io) {
            return None;
        }
        let (n, wait) = {
            let mut m = self.mem();
            m.confirm_at = None;
            m.charging = Some(got.2);
            m.resend = true;
            m.restore_fails = m.restore_fails.saturating_add(1);
            let wait = m.restore_wait();
            m.next_restore = now + wait;
            (m.restore_fails, wait)
        };
        if n.is_power_of_two() {
            self.log_restore_failed(io, &b, "vom Gerät nicht übernommen", &format!("Nächster Versuch in {:.0} s", wait / 1000.0), false);
        }
        Some(b.to_value())
    }
    /// Wiederholung im Not-Halt: nach der Einschwingzeit zurücklesen. Zeigt das Gerät die Kundenwerte, ist die Rückgabe erledigt;
    /// zeigt es etwas anderes, gehen sie noch einmal hinaus. Nicht lesbar: nichts senden, offen lassen.
    async fn halt_follow_up(&self, io: &Io, ctx: Value) -> Option<Value> {
        let mut ds = Ds::load(io);
        let Some(b) = ds.backup.clone().filter(|_| ds.confirm.is_some()) else {
            // In diesem Not-Halt zurückgegeben und inzwischen vom Takt bestätigt ([`Self::follow_up`]).
            return get(&ctx, "saved").is_some_and(|s| !s.is_null()).then(|| obj([("ok", true.into())]));
        };
        let open = |ok: bool, release: &str, why: String| {
            Some(obj([("ok", ok.into()), ("release", release.into()), ("error", format!("LG ESS: {why}").into())]))
        };
        let sent = self.mem().last_restore;
        if sent.is_some_and(|t| io.mono_now() - t < SETTLE_MS) {
            return open(true, RELEASE_UNCONFIRMED, "Rückgabe gesendet, vom Gerät noch nicht bestätigt".into());
        }
        let (got, device) = match self.guarded(io, Self::read(io)).await {
            Ok(x) => x,
            Err(e) => return open(true, RELEASE_UNCONFIRMED, format!("Rückgabe gesendet, aber nicht nachprüfbar ({})", e.message)),
        };
        if !device.is_some_and(|d| same_device(&b.device, &d)) {
            if !control_enabled(&io.cfg()) {
                return Some(old_device_gone());
            }
            return open(true, RELEASE_UNCONFIRMED, "Rückgabe nicht nachprüfbar: anderes Gerät als beim Sichern".into());
        }
        if b.restored(got) {
            ds.backup = None;
            ds.confirm = None;
            if ds.save(io) {
                self.mem().reset();
            }
            return Some(obj([("ok", true.into())]));
        }
        match self.put(io, b.settings, true, f64::INFINITY, false).await {
            Ok(()) => {
                self.mem().confirm_at = Some(io.mono_now() + SETTLE_MS);
                open(true, RELEASE_NOT_APPLIED, "Rückgabe vom Gerät nicht übernommen, erneut gesendet".into())
            }
            Err(e) => open(
                false,
                RELEASE_NOT_APPLIED,
                format!("Rückgabe vom Gerät nicht übernommen, erneutes Senden gescheitert ({})", e.message),
            ),
        }
    }
    fn verify_before_release(&self) -> bool {
        false
    }
    fn release_wait(&self, io: &Io, reason: &str) -> bool {
        let m = self.mem();
        // Beim Herunterfahren gibt es kein Später; und wer bei getauschtem Gerät ausschaltet, soll nicht warten.
        m.restore_fails > 0 && io.mono_now() < m.next_restore && reason != "shutdown" && !(m.other_device && !control_enabled(&io.cfg()))
    }
    fn decide(&self, io: &Io, mut args: Value) -> JsResult<Value> {
        let selfr = |r: &str| obj([("kind", "self".into()), ("reason", r.into())]);
        let h = io.mono_now() - 3_600_000.0;
        let (entries, last, resend, other) = {
            let mut m = self.mem();
            m.entries.retain(|t| *t > h);
            (m.entries.len(), m.last_put.map(|p| p.0), m.resend, m.other_device)
        };
        let ds = Ds::load(io);
        // Führt DVhub nach dieser Sicherung (nicht nur noch unbestätigt zurückgegeben)?
        let leading = ds.backup.is_some() && ds.confirm.is_none();
        if other && ds.backup.is_some() {
            return Ok(selfr("other_device"));
        }
        // Gerade nicht zu erreichen: kein Eintritt, bis die Pause um ist (sonst wartete jeder Regeltakt auf die Frist).
        if !leading && self.quiet(io) {
            return Ok(selfr("device_unreachable"));
        }
        if let Value::Object(a) = &mut args {
            let floor = ds.backup.as_ref().map_or(0, Backup::floor);
            let mut lg = obj([("entriesLastHour", Value::from(entries)), ("floorSoc", Value::from(floor))]);
            if let Some(c) = io.grid_guard().import_ceiling_w {
                lg["importCeilingW"] = num(c);
            }
            a.insert("lgess".into(), lg);
            // Kurze Lücke in den Messwerten: solange DVhub führt, gelten die letzten vollständigen weiter (mit heutigem Plan und Grenzen).
            let now = io.mono_now();
            let mut m = self.mem();
            if ["pvW", "loadW", "socPct"].iter().all(|k| fin_num(a.get("tel").and_then(|t| get(t, k))).is_some()) {
                m.last_tel = a.get("tel").map(|t| (t.clone(), now));
            } else if let Some((t, _)) = m.last_tel.as_ref().filter(|(_, at)| leading && now - at < TELEMETRY_GAP_MS) {
                a.insert("tel".into(), t.clone());
            }
        }
        let writes = ds.writes_today(io.now());
        let mut d = decide_mode(&args, writes);
        // Nachsenden: der letzte Versuch ist nicht der Befehl des Kerns (Wechsel mit unklarem Ausgang), oder das Gerät zeigt etwas
        // anderes als gesendet. Ein gewöhnlicher Planwechsel bleibt bei `change_due`.
        let prev = get(&args["prev"], "settings").and_then(parse_settings);
        if let (Some(last), Some(want)) = (last.filter(|_| leading), get(&d, "settings").and_then(parse_settings))
            && (Some(last) != prev || (resend && want == last))
        {
            if (resend || want != last) && f64::from(writes) >= max_writes(&args["cfg"]) {
                return Ok(selfr("write_budget_exhausted"));
            }
            d["resync"] = true.into();
        }
        Ok(d)
    }
    fn change_due(&self, next: &Value, prev: &Value, ctx: Value) -> JsResult<Value> {
        if is_true(get(next, "resync")) {
            return Ok(true.into());
        }
        let (n, p) = (mode_of(next), mode_of(prev));
        let Some(p) = p else { return Ok(true.into()) };
        if n == Some(p) {
            return Ok((settings_of(next) != settings_of(prev)).into());
        }
        // Netzladen sofort beenden; Halten → Netzladen erst nach der Mindestzeit (Flash, Gerät fängt schnelles Umschalten ab).
        if p == "charge" {
            return Ok(true.into());
        }
        let min_ms = f(&ctx["opts"], "minModeDwellMs");
        let since = fin_num(get(&ctx, "sinceMs")).unwrap_or(f64::INFINITY);
        Ok((!min_ms.is_finite() || since >= min_ms).into())
    }
    async fn probe(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let refuse = |code: &str, text: String| Ok(obj([("ok", false.into()), ("error", code.into()), ("text", text.into())]));
        if !control_enabled(&ctx["cfg"]) {
            return refuse(
                "control_disabled",
                "LG ESS (HTTPS): Akku-Steuerung ist ausgeschaltet (lgEss.controlEnabled und lgEss.alleinigerSteuerer) — DVhub schreibt nichts.".into(),
            );
        }
        let ds = Ds::load(io);
        if ds.unreadable {
            return refuse(
                "backup_unreadable",
                "LG ESS (HTTPS): Die gespeicherte Sicherung (battery_actuator_lg-ess-home-http.json im Datenordner) ist nicht lesbar. DVhub steuert nicht. Bitte die Akku-Einstellungen in der LG-App prüfen, dann die Datei löschen und DVhub neu starten.".into(),
            );
        }
        let read_err =
            |e: JsError| obj([("ok", false.into()), ("readError", true.into()), ("error", format!("lgess: {}", e.message).into())]);
        let cached = self.mem().system.clone().filter(|(_, at)| io.mono_now() - at < SYSTEM_CACHE_MS).map(|(v, _)| v);
        // Beides zusammen in einer Frist; was davon gelang (Anmeldung, Firmware), muss der nächste Versuch nicht wiederholen.
        let read = async {
            let system = async || {
                let v = io.lgess_read("system").await?;
                self.mem().system = Some((v.clone(), io.mono_now()));
                JsResult::Ok(v)
            };
            let from_cache = cached.is_some();
            let mut si = match cached {
                Some(v) => v,
                None => system().await?,
            };
            let new_enough = |si: &Value| fin_num(get(si, "firmwarePatch")).is_some_and(|p| p >= f64::from(MIN_FIRMWARE_PATCH));
            let batt = if from_cache || new_enough(&si) { Some(Self::read(io).await?) } else { None };
            // Die gemerkte Firmware gehört zu einem anderen Gerät: neu lesen.
            if from_cache && batt.as_ref().is_some_and(|(_, d)| *d != device_of(&si)) {
                si = system().await?;
            }
            let batt = batt.filter(|_| new_enough(&si));
            Ok((si, batt))
        };
        let (si, batt) = match self.guarded(io, read).await {
            Ok(x) => x,
            Err(e) => return Ok(read_err(e)),
        };
        let fw = get(&si, "pmsVersion").and_then(Value::as_str).unwrap_or("?").to_string();
        // Ist-Zustand mit dem Gerät (Adresse, Port, Zertifikat) sichern – ohne alles kein Eintritt. Beide Antworten müssen vom
        // selben Gerät stammen.
        let Some((got, device)) = batt else {
            self.mem().system = None;
            return refuse(
                "firmware_unsupported",
                format!(
                    "LG ESS (HTTPS): Firmware {fw} kann den Akku nicht über Backup-SoC steuern (nötig ab 10.05.7430 / R2155). DVhub schreibt nichts."
                ),
            );
        };
        let Some(device) = device.filter(|d| device_of(&si).as_ref() == Some(d)) else {
            self.mem().system = None;
            return Ok(read_err(JsError::new("Gerät (Adresse/Port/Zertifikat) unbekannt oder gewechselt")));
        };
        // Ob am Gerät Netzladen läuft, weiß DVhub ab dieser Lesung und nicht erst nach dem ersten eigenen Befehl (R3-1-2).
        self.mem().saw_charging(got.2, io.mono_now());
        // Eine vorhandene Sicherung dieses Geräts geht vor: am Gerät stehen dann womöglich noch DVhubs eigene Werte.
        if let Some(b) = ds.backup.as_ref().filter(|b| !same_device(&b.device, &device)) {
            return refuse(
                "other_device",
                format!(
                    "LG ESS (HTTPS): Die Rückgabe an ein anderes Gerät ({}) steht noch aus oder ist noch nicht bestätigt — DVhub schreibt nichts.",
                    b.text()
                ),
            );
        }
        let known: Vec<Backup> = ds.backup.into_iter().chain(ds.parked).collect();
        let old = known.iter().find(|b| b.device == device).or_else(|| known.iter().find(|b| same_device(&b.device, &device)));
        let b = match old {
            // Umgezogen: dieselbe Sicherung, neue Adresse.
            Some(b) => Backup { device, ..b.clone() },
            None => {
                if let Some(b) = known.iter().find(|b| b.may_be_ours(got)) {
                    return refuse(
                        "own_values_on_device",
                        format!(
                            "LG ESS (HTTPS): Am Gerät stehen Akku-Einstellungen, die DVhub selbst gesetzt hat, aber sein Zertifikat ist neu. DVhub sichert sie nicht als Ihre Werte und steuert nicht. Bitte in der LG-App die Werte von vor DVhub einstellen: {}. Danach steuert DVhub von selbst weiter. (Ist es ein anderes Gerät und sind die Werte dort gewollt, den Backup-SoC um 1 % ändern.)",
                            b.text()
                        ),
                    );
                }
                Backup { settings: got, device, own: Vec::new() }
            }
        };
        let info = obj([
            ("protocol", "https".into()),
            ("firmware", fw.into()),
            ("limitations", Value::Array(LIMITATIONS.iter().map(|l| Value::from(*l)).collect())),
        ]);
        // Ins Protokoll, damit die Werte vor DVhub auch ohne Box von Hand zurückgestellt werden können (Doku „Wenn DVhub ausfällt“).
        io.log(
            "lgess_saved",
            obj([("saved", tv(b.settings)), ("text", format!("LG-Akku-Einstellungen vor DVhub: {}.", b.text()).into())]),
            Lv::Info,
        );
        Ok(obj([("ok", true.into()), ("info", info), ("saved", b.to_value())]))
    }
    async fn enter(&self, io: &Io, decision: &mut Value, ctx: Value) -> JsResult<Value> {
        let mut target =
            get(decision, "settings").and_then(parse_settings).ok_or_else(|| not_sent("lgess: Entscheidung ohne Einstellungen"))?;
        let b = get(&ctx, "saved").and_then(Backup::parse).ok_or_else(|| not_sent("lgess: Sicherung ohne Gerät – nichts gesendet"))?;
        // Die Entscheidung fiel vor der Lesung: jetzt die Reserve des Kunden als Untergrenze.
        if target.1 < b.floor() {
            target.1 = b.floor();
            decision["settings"] = tv(target);
        }
        {
            let mut m = self.mem();
            // Was die Lesung vor dem Eintritt zum Netzladen ergab, bleibt. Eine noch nicht eingeschwungene Rückgabe kann Netzladen am
            // Gerät bedeuten: Dann hat die Lesung ein Nein nicht übernommen ([`Mem::saw_charging`]).
            let charging = m.charging;
            m.reset();
            m.charging = charging;
            m.entries.push(io.mono_now());
        }
        // Sicherung und Kennzeichen dauerhaft vor dem ersten PUT.
        let before = Ds::load(io);
        let mut ds = before.clone();
        ds.parked.retain(|p| !same_device(&p.device, &b.device));
        ds.backup = Some(b);
        ds.confirm = None;
        if !ds.save(io) {
            return Err(not_sent("LG ESS: Sicherung nicht speicherbar – nichts gesendet"));
        }
        match self.put(io, target, false, max_writes(&io.cfg()), false).await {
            // Nachweislich nichts gesendet: es gibt nichts zurückzugeben, der Kern gibt den Besitz ab (`rollback_unsent_entry`).
            Err(e) if definitely_not_sent(&e) => {
                before.save(io);
                if crate::battery_core::is_blocked_error(&e) { Err(e) } else { Err(not_sent(e.message)) }
            }
            r => r.map(|()| Value::Null),
        }
    }
    async fn update(&self, io: &Io, decision: &mut Value, _prev: Value, _ctx: Value) -> JsResult<Value> {
        let target =
            get(decision, "settings").and_then(parse_settings).ok_or_else(|| not_sent("lgess: Entscheidung ohne Einstellungen"))?;
        let mut ds = Ds::load_leading(io);
        if ds.backup.is_none() {
            // Absturz zwischen dem Speichern im Kern und dem ersten PUT: die Sicherung des Kerns übernehmen.
            ds.backup = Some(Backup::parse(&io.saved()).ok_or_else(|| not_sent("lgess: Sicherung ohne Gerät – nichts gesendet"))?);
            if !ds.save(io) {
                return Err(not_sent("LG ESS: Sicherung nicht speicherbar – nichts gesendet"));
            }
        }
        // Zuletzt genau das gesendet (auch mit unklarem Ausgang) und nichts Gegenteiliges gelesen: kein zweiter PUT.
        let done = {
            let m = self.mem();
            m.last_put.is_some_and(|p| p.0 == target) && !m.resend
        };
        if !done {
            if self.quiet(io) || io.mono_now() < self.mem().next_put(target) {
                // Gerade nicht zu erreichen oder eben abgelehnt: der Kern behält den alten Befehl und fragt im nächsten Takt wieder.
                return Ok(obj([("written", false.into())]));
            }
            self.put(io, target, false, max_writes(&io.cfg()), false).await.inspect_err(|e| {
                self.mem().other_device |= e.code_is(crate::host::OTHER_DEVICE);
            })?;
        }
        Ok(obj([("written", true.into())]))
    }
    /// Rückgabe: die Sicherung zurück, ohne vorher zu lesen. Nimmt das Gerät sie an, wartet sie auf die Bestätigung
    /// ([`Self::follow_up`]). Nur ans Gerät der Sicherung (Zertifikat; prüft der Host bis zum PUT). Gelingt sie
    /// nicht, bleibt alles gespeichert, und der Kern ruft wieder ([`DriverA::release_wait`]). Im Not-Halt gilt sie bis zum Rücklesen als offen.
    async fn exit(&self, io: &Io, ctx: Value) -> JsResult<Value> {
        let mut ds = Ds::load_leading(io);
        let Some(b) = ds.backup.clone() else { return Ok(obj([])) };
        let cfg = io.cfg();
        let halt = is_true(get(&ctx, "halt"));
        let quick = get(&ctx, "reason").and_then(Value::as_str) == Some("shutdown");
        let cap = max_writes(&cfg) + RESTORE_RESERVE;
        let exhausted = |io: &Io| f64::from(Ds::load(io).writes_today(io.now())) >= cap;
        // Reserve leer: noch ein Versuch je Stunde (nach einem Neustart erst nach einer Stunde, sonst schriebe eine Neustart-Schleife).
        let hourly = exhausted(io) && io.mono_now() - *self.mem().last_restore.get_or_insert(io.mono_now()) >= RESTORE_EXHAUSTED_MS;
        let limit = if halt || hourly { f64::INFINITY } else { cap };
        match self.put(io, b.settings, true, limit, quick).await {
            Ok(()) => {
                let budget = Ds::load(io).budget;
                ds = Ds { confirm: Some(halt), budget, ..ds };
                if !ds.save(io) {
                    return Err(JsError::new("LG ESS: zurückgegeben, aber der Zustand ist nicht speicherbar"));
                }
                let mut m = self.mem();
                m.confirm_at = Some(io.mono_now() + SETTLE_MS);
                m.confirm_logged = false;
                Ok(if halt { obj([("release", RELEASE_UNCONFIRMED.into())]) } else { obj([]) })
            }
            Err(e) => {
                let other = e.code_is(crate::host::OTHER_DEVICE);
                if other && !control_enabled(&cfg) {
                    ds.budget = Ds::load(io).budget;
                    if halt {
                        // Beiseitelegen hieße „erledigt“; das kommt erst nach dem Aufheben ([`Self::follow_up`]).
                        ds.confirm = Some(true);
                        ds.save(io);
                        return Ok(old_device_gone());
                    }
                    if self.park(io, ds, &b) {
                        return Ok(obj([]));
                    }
                }
                let empty = exhausted(io);
                let (n, wait) = {
                    let mut m = self.mem();
                    m.other_device = other;
                    m.restore_fails = m.restore_fails.saturating_add(1);
                    let now = io.mono_now();
                    let hour = m.last_restore.map_or(RESTORE_EXHAUSTED_MS, |t| t + RESTORE_EXHAUSTED_MS - now);
                    let wait = if empty { hour.max(RESTORE_RETRY_MS) } else { m.restore_wait() };
                    m.next_restore = now + wait;
                    (m.restore_fails, wait)
                };
                let next = if halt { HALT_NEXT.to_string() } else { format!("Nächster Versuch in {:.0} s", wait / 1000.0) };
                // Keine Meldungsflut: der 1., 2., 4., 8. … Fehlschlag in Folge, im Not-Halt immer.
                if halt || n.is_power_of_two() {
                    self.log_restore_failed(io, &b, &e.message, &next, other);
                }
                Err(e)
            }
        }
    }
    /// Herzschlag, nur lesend: Hat das Gerät übernommen, was DVhub zuletzt gesendet hat? Wenn nicht (nicht übernommen, unklarer
    /// Ausgang, in der App geändert), sendet DVhub im nächsten Takt erneut. Wer geändert hat, prüft DVhub nicht (Entscheidung 21.12.2026).
    async fn verify(&self, io: &Io, _expected: Value, _ctx: Value) -> JsResult<Value> {
        let ours = || Ok(obj([("state", "ours".into())]));
        let Some((want, at)) = self.mem().last_put else { return ours() };
        let mut ds = Ds::load(io);
        let Some(b) = ds.backup.as_mut() else { return ours() };
        if io.mono_now() - at < SETTLE_MS {
            return ours();
        }
        if self.quiet(io) {
            return Err(JsError::coded("lgess_quiet", self.mem().quiet_why.clone()));
        }
        let (got, device) = self.guarded(io, Self::read(io)).await?;
        let Some(device) = device.filter(|d| same_device(&b.device, d)) else {
            self.mem().other_device = true;
            return Err(JsError::coded(crate::host::OTHER_DEVICE, "LG ESS: anderes Gerät als beim Sichern (Zertifikat)"));
        };
        if b.device != device {
            // Umgezogen: die Sicherung wandert an die neue Adresse.
            b.device = device;
            ds.save(io);
        }
        let differs = got != want;
        {
            let mut m = self.mem();
            m.resend = differs;
            m.charging = Some(got.2);
        }
        if differs {
            io.log(
                "lgess_resend",
                obj([(
                    "text",
                    format!(
                        "LG ESS: Am Gerät steht Backup-SoC {} % / Netzladen {}, DVhub sendet seinen Zustand erneut (im Tagesbudget).",
                        got.1,
                        on_off(got.2)
                    )
                    .into(),
                )]),
                Lv::Warn,
            );
        }
        ours()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(setpoint: f64, pv: f64, load: f64, soc: f64, prev: Value) -> Value {
        json!({
            "setpointW": setpoint, "tel": {"gridImportW": load - pv, "batteryW": 0, "pvW": pv, "loadW": load, "socPct": soc},
            "opts": {"bandW": 300, "chargeMinW": 1000, "gridChargeW": 1000, "holdBandW": 500, "maxWritesPerDay": 24},
            "target": {}, "prev": prev, "cfg": {"lgEss": {"controlEnabled": true, "alleinigerSteuerer": true}},
        })
    }
    fn mode(d: &Value) -> &str {
        d["mode"].as_str().unwrap_or_else(|| d["reason"].as_str().unwrap_or("-"))
    }

    #[test]
    fn ohne_schalter_nie() {
        for cfg in [
            json!({}),
            json!({"lgEss": {"controlEnabled": "true"}}),
            json!({"lgEss": {"controlEnabled": 1}}),
            json!({"lgEss": {"controlEnabled": true}}),
            json!({"lgEss": {"controlEnabled": true, "alleinigerSteuerer": "true"}}),
        ] {
            let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
            a["cfg"] = cfg.clone();
            assert_eq!(decide_mode(&a, 0)["reason"], "control_disabled", "{cfg}");
        }
    }

    #[test]
    fn netzladen_halten_eigenverbrauch() {
        // Plan: 6 kW Bezug bei 500 W Last → 5,5 kW in den Akku → Netzladen auf 95 %.
        let d = decide_mode(&args(6000.0, 0.0, 500.0, 30.0, Value::Null), 0);
        assert_eq!((mode(&d), &d["settings"]), ("charge", &settings(true, 95, true)), "{d}");
        // EOS-Halten: Netz deckt die Last (Soll = Last), nachts.
        let d = decide_mode(&args(800.0, 0.0, 800.0, 50.0, Value::Null), 0);
        assert_eq!((mode(&d), &d["settings"]), ("hold", &settings(true, 51, false)), "Halten = SoC + 1 wie evcc: {d}");
        // Ein bestehendes Halten behält seinen Backup-SoC (kein Write je Prozentpunkt) und zieht erst ab 5 Punkten nach.
        let held = json!({"mode": "hold", "settings": settings(true, 51, false)});
        for (soc, writes, want) in [(55.9, 0, 51), (57.0, 0, 58), (45.0, 0, 51), (57.0, 19, 58), (57.0, 20, 51)] {
            let d = decide_mode(&args(800.0, 0.0, 800.0, soc, held.clone()), writes);
            assert_eq!(d["settings"], settings(true, want, false), "SoC {soc}, {writes} Writes: {d}");
        }
        // Nie unter dem Backup-SoC des Kunden.
        let mut a = args(800.0, 0.0, 800.0, 30.0, Value::Null);
        a["lgess"] = json!({"floorSoc": 50});
        assert_eq!(decide_mode(&a, 0)["settings"], settings(true, 50, false));
        // Netzladen → Halten: Backup-SoC auf SoC + 1 senken (AutoCharge aus allein lädt weiter, ioBroker #49).
        let d = decide_mode(&args(800.0, 0.0, 800.0, 70.0, json!({"mode": "charge", "settings": settings(true, 95, true)})), 0);
        assert_eq!(d["settings"], settings(true, 71, false), "{d}");
        assert_eq!(decide_mode(&args(800.0, 0.0, 800.0, 99.6, Value::Null), 0)["settings"], settings(true, 100, false));
        // Entladen gewünscht (Soll 0 bei 800 W Last) → Freigabe.
        let d = decide_mode(&args(0.0, 0.0, 800.0, 50.0, Value::Null), 0);
        assert_eq!((d["kind"].as_str(), mode(&d)), (Some("self"), "self_consumption"), "{d}");
        // PV-Überschuss laden macht das Gerät selbst.
        let d = decide_mode(&args(0.0, 3000.0, 800.0, 50.0, Value::Null), 0);
        assert_eq!(d["kind"], "self", "{d}");
        // Netzladen verboten (eos_grid_hold) → höchstens Halten.
        let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
        a["target"]["noGridCharge"] = true.into();
        assert_ne!(mode(&decide_mode(&a, 0)), "charge");
        // Ohne PV/Last kein Zustand.
        let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
        a["tel"]["loadW"] = Value::Null;
        assert_eq!(decide_mode(&a, 0)["reason"], "telemetry_missing");
    }

    #[test]
    fn netzladen_nur_mit_abstand_zum_ziel_und_eigenem_ziel() {
        let d = decide_mode(&args(6000.0, 0.0, 500.0, 88.0, Value::Null), 0);
        assert_eq!((mode(&d), d["reason"].as_str()), ("hold", Some("charge_target_near")), "{d}");
        // Läuft das Netzladen schon, bleibt es bis zum Ziel (das Gerät hört selbst auf).
        let d = decide_mode(&args(6000.0, 0.0, 500.0, 94.0, json!({"mode": "charge"})), 0);
        assert_eq!(mode(&d), "charge");
        let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
        a["cfg"]["lgEss"]["chargeSocPct"] = 80.into();
        assert_eq!(decide_mode(&a, 0)["settings"], settings(true, 80, true));
        a["cfg"]["lgEss"]["chargeSocPct"] = 5.into();
        assert_eq!(decide_mode(&a, 0)["settings"], settings(true, 95, true), "unter 20 % gilt die Vorgabe");
    }

    #[test]
    fn halten_mit_hysterese_und_tagesbudget() {
        // Leichtes Entladen (−600 W) beendet ein bestehendes Halten noch nicht, −800 W schon.
        let d = decide_mode(&args(200.0, 0.0, 800.0, 50.0, json!({"mode": "hold"})), 0);
        assert_eq!(mode(&d), "hold", "{d}");
        let d = decide_mode(&args(0.0, 0.0, 800.0, 50.0, json!({"mode": "hold"})), 0);
        assert_eq!(d["kind"], "self", "{d}");
        // Budget erschöpft: kein neuer Zustand, nur Freigabe; ein bestehender Zustand darf bleiben.
        let d = decide_mode(&args(6000.0, 0.0, 500.0, 30.0, Value::Null), 24);
        assert_eq!(d["reason"], "write_budget_exhausted");
        let d = decide_mode(&args(6000.0, 0.0, 500.0, 30.0, json!({"mode": "charge", "settings": settings(true, 95, true)})), 24);
        assert_eq!(mode(&d), "charge");
    }

    #[test]
    fn wechsel_nur_bei_aenderung_und_nach_mindestzeit() {
        let drv = LgEssHttp::new();
        let c = json!({"mode": "charge", "settings": settings(true, 95, true)});
        let h = json!({"mode": "hold", "settings": settings(true, 31, false)});
        let ctx = |s: f64| json!({"opts": {"minModeDwellMs": 300000}, "sinceMs": s});
        let due = |a: &Value, b: &Value, s: f64| drv.change_due(a, b, ctx(s)).unwrap() == json!(true);
        assert!(due(&h, &Value::Null, 0.0));
        assert!(!due(&h, &h, 1e9), "gleicher Zustand: nie neu schreiben");
        assert!(due(&h, &c, 0.0), "Netzladen sofort beenden");
        assert!(!due(&c, &h, 1000.0), "Halten → Netzladen erst nach der Mindestzeit");
        assert!(due(&c, &h, 300000.0));
        let c80 = json!({"mode": "charge", "settings": settings(true, 80, true)});
        assert!(due(&c80, &c, 0.0), "anderes Ladeziel");
    }

    #[test]
    fn ohne_soc_kein_eigener_zustand() {
        let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
        a["tel"]["socPct"] = Value::Null;
        assert_eq!(decide_mode(&a, 0)["reason"], "soc_missing");
        let mut a = args(800.0, 0.0, 800.0, 30.0, Value::Null);
        a["tel"]["socPct"] = Value::Null;
        assert_eq!(decide_mode(&a, 0)["reason"], "soc_missing");
    }

    #[test]
    fn feste_ladeleistung_muss_passen() {
        let mut a = args(2000.0, 0.0, 500.0, 30.0, Value::Null);
        a["opts"]["gridChargeW"] = 6000.into();
        assert_ne!(mode(&decide_mode(&a, 0)), "charge", "1,5 kW Plan, Gerät zöge 6 kW");
        a["opts"].as_object_mut().unwrap().remove("gridChargeW");
        assert_ne!(mode(&decide_mode(&a, 0)), "charge", "Vorgabe 6 kW");
        let mut a = args(9000.0, 0.0, 500.0, 30.0, Value::Null);
        a["opts"]["gridChargeW"] = 6000.into();
        assert_eq!(mode(&decide_mode(&a, 0)), "charge");
        a["lim"] = json!({"maxChargeW": 3000});
        assert_ne!(mode(&decide_mode(&a, 0)), "charge", "Ladegrenze unter der festen Leistung");
    }

    #[test]
    fn budget_gilt_fuer_jede_geaenderte_einstellung() {
        let mut a = args(6000.0, 0.0, 500.0, 30.0, json!({"mode": "charge", "settings": settings(true, 95, true)}));
        a["cfg"]["lgEss"]["chargeSocPct"] = 90.into();
        assert_eq!(decide_mode(&a, 24)["reason"], "write_budget_exhausted");
        a["cfg"]["lgEss"]["chargeSocPct"] = 95.into();
        assert_eq!(mode(&decide_mode(&a, 24)), "charge", "unverändert: darf bleiben");
    }

    #[test]
    fn eintritte_je_stunde_sperren_den_eintritt() {
        let mut a = args(6000.0, 0.0, 500.0, 30.0, Value::Null);
        a["lgess"] = json!({"entriesLastHour": 6});
        assert_eq!(decide_mode(&a, 0)["reason"], "entry_limit_hour");
        // Wer schon führt, wird davon nicht gesperrt.
        let mut a = args(6000.0, 0.0, 500.0, 30.0, json!({"mode": "charge", "settings": settings(true, 95, true)}));
        a["lgess"] = json!({"entriesLastHour": 6});
        assert_eq!(mode(&decide_mode(&a, 0)), "charge");
    }

    /// Eine Sicherung ohne `own` (vor dem 23.12.2026 gespeichert) weiß nicht, was DVhub geschrieben hat: Netzladen gilt dann als eigenes.
    #[test]
    fn eigene_werte_erkennen() {
        let mut v = settings(true, 20, false);
        v["device"] = json!({"endpoint": "a:1", "cert": "x"});
        let alt = Backup::parse(&v).unwrap();
        assert!(alt.may_be_ours((true, 95, true)) && !alt.may_be_ours((true, 31, false)));
        v["own"] = json!([settings(true, 31, false)]);
        let neu = Backup::parse(&v).unwrap();
        assert!(neu.may_be_ours((true, 31, false)) && !neu.may_be_ours((true, 95, true)));
        assert_eq!(Backup::parse(&neu.to_value()), Some(neu), "übersteht das Speichern");
        // Die Kundenwerte selbst sind nie „eigene“, auch wenn DVhub sie als Halten gesendet oder der Kunde selbst Netzladen eingestellt hat.
        v["own"] = json!([settings(true, 20, false), settings(true, 95, true)]);
        assert!(!Backup::parse(&v).unwrap().may_be_ours((true, 20, false)));
        let mut laden = settings(true, 95, true);
        laden["device"] = json!({"endpoint": "a:1", "cert": "x"});
        assert!(!Backup::parse(&laden).unwrap().may_be_ours((true, 95, true)));
    }

    #[test]
    fn einstellungen_streng_lesen() {
        assert_eq!(parse_settings(&settings(true, 95, true)), Some((true, 95, true)));
        assert_eq!(parse_settings(&json!({"backupMode": true, "backupSoc": 101, "autoCharge": false})), None);
        assert_eq!(parse_settings(&json!({"backupMode": "on", "backupSoc": 10, "autoCharge": false})), None);
        assert_eq!(parse_settings(&json!({"backupMode": true, "backupSoc": 10})), None);
    }
}
