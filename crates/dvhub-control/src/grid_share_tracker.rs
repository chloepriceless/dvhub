//! Netzstrom-Zähler im Akku als **reiner Zustandsautomat** (Christin 01./02.11.2026, M10, M21, „Netzstrom zuerst ins
//! Haus“ 20.11.2026).
//!
//! Port von `createGridShareTracker` aus Node `services/optimizer/grid-share.js` @84694cce (Zählweise 2/M36, monotone Abstände A26, M37). Die
//! Zählregel selbst ist [`crate::grid_share::step`], der Rauschfilter [`crate::grid_share::filter_grid_inflow`]; hier
//! steht, was der Tracker darum herum führt: Zählerstand, Sperre mit Hysterese, Tageszeile, Unsicherheits-Episoden,
//! fehlende Kapazität, mitgeführter Inhalt, Zurücksetzen.
//!
//! **Kein Dateizugriff.** Node liest und schreibt `battery_grid_share.json` und `battery_grid_share_log.jsonl` selbst.
//! Hier ist die Persistenz Ein- und Ausgabe:
//! * Eingabe: der Dateiinhalt (oder `None`, wenn es die Datei nicht gibt) an [`Tracker::new`] bzw. [`Tracker::reload`].
//! * Ausgabe: [`Effect`]s in Node-Reihenfolge, die die Schale ausführt – [`Effect::Persist`] (Zustand atomar schreiben,
//!   bei Erfolg [`Tracker::persisted`] melden), [`Effect::Protocol`] (eine Zeile anhängen), [`Effect::Log`],
//!   [`Effect::LockChange`] (Rückruf `onLockChange`).
//! * Das Protokoll lesen die reinen Helfer [`read_protocol`] und [`protocol_csv`] aus dem Dateitext.
//!
//! Uhr (`now_ms`) und Konfiguration kommen als Eingabe. Abweichungen: `docs/ABWEICHUNGEN.md` P5-5, P5-6, P5-11.

use crate::grid_share::{
    BatteryTelemetry, COUNT_VERSION, ContentCarry, InflowFilter, InflowInput, LOCK_THRESHOLD_WH, MAX_STEP_MS, RELEASE_WH, StepInput,
    StepOutput, UNCERTAIN_CLEAR_MS, Uncertain, battery_uncertain, filter_grid_inflow, lock_applies, step,
};
use crate::js::{max as jmax, min as jmin, or_zero};
use crate::tz;
use dvhub_config::js::{num, number_to_string, stringify, to_js_string, to_number, truthy, utf16_len, utf16_prefix};
use dvhub_config::load::replace_lone_surrogates;
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

/// Zustandsdatei im Datenverzeichnis.
pub const STATE_FILE: &str = "battery_grid_share.json";
/// Protokoll (Nachweis für die Direktvermarktung) im Datenverzeichnis.
pub const PROTOCOL_FILE: &str = "battery_grid_share_log.jsonl";
/// Zustand höchstens so oft schreiben (außer bei Sperrwechsel und Zurücksetzen).
pub const PERSIST_INTERVAL_MS: f64 = 60_000.0;
/// Der lesende Prozess liest die Datei höchstens so oft neu.
pub const READ_ONLY_REFRESH_MS: f64 = 5_000.0;
/// Höchstens so viele Protokollzeilen für die Anzeige.
pub const PROTOCOL_MAX_LINES: usize = 5_000;

/// Auftrag an die Schale. Reihenfolge innerhalb eines Aufrufs = Node-Reihenfolge.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// `pushLog(event, data, level)`; `level` `None` = ohne Stufe (Node `undefined`).
    Log { event: &'static str, data: Value, level: Option<&'static str> },
    /// Eine Zeile `JSON.stringify(entry)` an [`PROTOCOL_FILE`] anhängen. Scheitert das, meldet die Schale
    /// `grid_share_protocol_error` (`warn`) wie Node.
    Protocol(Value),
    /// Zustand atomar nach [`STATE_FILE`] schreiben (tmp, fsync, rename). Bei Erfolg [`Tracker::persisted`] aufrufen;
    /// sonst `grid_share_persist_error` (`warn`) melden – der Tracker versucht es dann beim nächsten Messwert erneut.
    Persist(Value),
    /// `onLockChange(locked, summary)`. Wirft der Rückruf, meldet die Schale `grid_share_lock_hook_error` (`warn`) nur
    /// bei `report_errors` (Messwert); beim Zurücksetzen schluckt Node den Fehler still.
    LockChange { locked: bool, summary: Value, report_errors: bool },
}

/// Ein Messwert für [`Tracker::tick`]. Zahlen schon nach JS gewandelt; `None` = fehlt.
#[derive(Debug, Clone, Copy, Default)]
pub struct TickInput<'a> {
    /// Wanduhr (Tageswechsel, Protokoll, `updatedAt`)
    pub now_ms: f64,
    /// A26: monotone Zeit des Schritts (ms) für alle Abstände (Zählschritt, Rauschfilter, Schreibtakt, Episodenende).
    /// `None` = wie Node ohne `monoMs` mit übergebenem `nowMs`: die Wanduhr misst auch die Abstände.
    pub mono_ms: Option<f64>,
    /// `state.victron` (Akkuflüsse, Netzbezug, Stempel, Fehler, Wächter); `None` = `{}`
    pub victron: Option<&'a Value>,
    /// Ladestand beider Anlagen (%)
    pub soc_pct: Option<f64>,
    /// Akkukapazität aus der Einstellung (Wh)
    pub capacity_wh: Option<f64>,
    /// wirksamer Entlade-Boden (%); `None` = 0
    pub floor_pct: Option<f64>,
    /// keine Akkukapazität eingestellt
    pub capacity_missing: bool,
    /// die zweite GX-Anlage steckt im Ladestand, ihre Werte sind veraltet
    pub second_battery_stale: bool,
    /// M37: der zweite Wechselrichter (Sungrow-Slave) fehlt im Ladestand
    pub second_inverter_missing: bool,
}

/// Live-Werte nach einem Messwert (Node `summaryLive()`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSummary {
    pub grid_wh: f64,
    pub share_pct: Option<f64>,
    pub to_home_w: f64,
    pub to_grid_w: f64,
    pub locked: bool,
}

impl LiveSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "gridWh": num(self.grid_wh), "sharePct": self.share_pct.map_or(Value::Null, num),
            "toHomeW": num(self.to_home_w), "toGridW": num(self.to_grid_w), "locked": self.locked,
        })
    }
}

/// Tageswerte (Node `emptyDay`).
#[derive(Debug, Clone, PartialEq)]
struct Day {
    /// Ortsdatum `YYYY-MM-DD` oder `null` (aus der Datei unverändert übernommen)
    date: Value,
    /// M36: Zählweise der Tageswerte (neu 2; ein aus der Datei übernommener Tag ohne Feld 1, sonst unverändert)
    count_version: Value,
    in_wh: f64,
    to_home_wh: f64,
    to_grid_wh: f64,
    loss_wh: f64,
    locked_ms: f64,
    max_grid_wh: f64,
    uncertain_ms: f64,
    uncertain_in_wh: f64,
    filtered_in_wh: f64,
    /// fremde Schlüssel aus der Datei (bleiben bis zum Tageswechsel erhalten)
    extra: Map<String, Value>,
}

const DAY_KEYS: [&str; 11] = [
    "date",
    "countVersion",
    "inWh",
    "toHomeWh",
    "toGridWh",
    "lossWh",
    "lockedMs",
    "maxGridWh",
    "uncertainMs",
    "uncertainInWh",
    "filteredInWh",
];
const TOTAL_KEYS: [&str; 4] = ["inWh", "toHomeWh", "toGridWh", "lossWh"];
/// Schlüssel von Node `fresh()` – sie stehen in der Datei immer vorne, in dieser Reihenfolge (`{...base, ...raw}`).
const BASE_KEYS: [&str; 12] = [
    "version",
    "gridWh",
    "locked",
    "since",
    "updatedAt",
    "storedWh",
    "share",
    "day",
    "totals",
    "countVersionSince",
    "lockChangedAt",
    "floorResetAt",
];

impl Day {
    fn empty(date: Value) -> Self {
        Day {
            date,
            count_version: json!(COUNT_VERSION),
            in_wh: 0.0,
            to_home_wh: 0.0,
            to_grid_wh: 0.0,
            loss_wh: 0.0,
            locked_ms: 0.0,
            max_grid_wh: 0.0,
            uncertain_ms: 0.0,
            uncertain_in_wh: 0.0,
            filtered_in_wh: 0.0,
            extra: Map::new(),
        }
    }

    fn from_json(raw: Option<&Value>) -> Self {
        let mut d = Day::empty(Value::Null);
        // M36: `raw.day ? (raw.day.countVersion ?? 1) : 2` – ein angefangener Tag aus Zählweise 1 bleibt gekennzeichnet.
        if truthy(raw) {
            d.count_version = raw.and_then(|r| r.get("countVersion")).filter(|v| !v.is_null()).cloned().unwrap_or(json!(1));
        }
        let Some(Value::Object(m)) = raw else { return d };
        if let Some(v) = m.get("date") {
            d.date = v.clone();
        }
        for (k, slot) in DAY_KEYS[2..].iter().zip(d.numbers_mut()) {
            if let Some(v) = m.get(*k) {
                *slot = file_number(v);
            }
        }
        d.extra = m.iter().filter(|(k, _)| !DAY_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        d
    }

    fn numbers_mut(&mut self) -> [&mut f64; 9] {
        [
            &mut self.in_wh,
            &mut self.to_home_wh,
            &mut self.to_grid_wh,
            &mut self.loss_wh,
            &mut self.locked_ms,
            &mut self.max_grid_wh,
            &mut self.uncertain_ms,
            &mut self.uncertain_in_wh,
            &mut self.filtered_in_wh,
        ]
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("date".into(), self.date.clone());
        m.insert("countVersion".into(), self.count_version.clone());
        let nums = [
            self.in_wh,
            self.to_home_wh,
            self.to_grid_wh,
            self.loss_wh,
            self.locked_ms,
            self.max_grid_wh,
            self.uncertain_ms,
            self.uncertain_in_wh,
            self.filtered_in_wh,
        ];
        for (k, x) in DAY_KEYS[2..].iter().zip(nums) {
            m.insert((*k).into(), num(x));
        }
        m.extend(self.extra.clone());
        Value::Object(m)
    }
}

/// Summen seit Beginn (Node `totals`).
#[derive(Debug, Clone, PartialEq, Default)]
struct Totals {
    in_wh: f64,
    to_home_wh: f64,
    to_grid_wh: f64,
    loss_wh: f64,
    extra: Map<String, Value>,
}

impl Totals {
    fn from_json(raw: Option<&Value>) -> Self {
        let mut t = Totals::default();
        let Some(Value::Object(m)) = raw else { return t };
        for (k, slot) in TOTAL_KEYS.iter().zip([&mut t.in_wh, &mut t.to_home_wh, &mut t.to_grid_wh, &mut t.loss_wh]) {
            if let Some(v) = m.get(*k) {
                *slot = file_number(v);
            }
        }
        t.extra = m.iter().filter(|(k, _)| !TOTAL_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        t
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        for (k, x) in TOTAL_KEYS.iter().zip([self.in_wh, self.to_home_wh, self.to_grid_wh, self.loss_wh]) {
            m.insert((*k).into(), num(x));
        }
        m.extend(self.extra.clone());
        Value::Object(m)
    }
}

/// Zahl aus der Zustandsdatei, wie JS-Arithmetik sie sieht: `null` → 0 (`null + x === x`), sonst `Number(v)`.
fn file_number(v: &Value) -> f64 {
    if v.is_null() { 0.0 } else { to_number(Some(v)) }
}

/// Zahl oder `null` aus der Zustandsdatei (`storedWh`, `share`).
fn file_opt_number(v: Option<&Value>) -> Option<f64> {
    match v {
        None | Some(Value::Null) => None,
        Some(x) => Some(to_number(Some(x))),
    }
}

/// Persistierter Zustand (`battery_grid_share.json`).
#[derive(Debug, Clone, PartialEq)]
struct State {
    version: Value,
    grid_wh: f64,
    locked: bool,
    since: Value,
    updated_at: Value,
    stored_wh: Option<f64>,
    share: Option<f64>,
    day: Day,
    totals: Totals,
    /// M36: seit wann Zählweise 2 läuft (ISO; aus der Datei unverändert, fehlt → jetzt)
    count_version_since: Value,
    lock_changed_at: Value,
    floor_reset_at: Value,
    /// Alle übrigen Schlüssel in Einfügereihenfolge wie im JS-Objekt: fremde aus der Datei, `capacityMissing`
    /// (`true`/`false`, erst nach dem ersten Kapazitäts-Abgleich) und `uncertain` (`{since, reasons}` oder `null`).
    tail: Map<String, Value>,
}

impl State {
    /// `now_ms` für `since`, `count_since_ms` für `countVersionSince` (Node liest die Uhr je Feld neu).
    fn fresh(now_ms: f64, count_since_ms: f64) -> Self {
        State {
            version: json!(1),
            grid_wh: 0.0,
            locked: false,
            since: tz::iso_string(now_ms).map_or(Value::Null, Value::String),
            updated_at: Value::Null,
            stored_wh: None,
            share: None,
            day: Day::empty(Value::Null),
            totals: Totals::default(),
            count_version_since: tz::iso_string(count_since_ms).map_or(Value::Null, Value::String),
            lock_changed_at: Value::Null,
            floor_reset_at: Value::Null,
            tail: Map::new(),
        }
    }

    /// Node `load()`: fehlende Datei → frisch (still); unlesbar oder ohne endlichen Zählerstand → frisch mit Meldung.
    fn load(text: Option<&str>, now_ms: f64, count_since_ms: f64, fx: &mut Vec<Effect>) -> Self {
        let Some(text) = text else { return State::fresh(now_ms, count_since_ms) };
        match Self::parse(text, now_ms, count_since_ms) {
            Ok(s) => s,
            Err(error) => {
                fx.push(Effect::Log { event: "grid_share_state_unreadable", data: json!({ "error": error }), level: Some("error") });
                State::fresh(now_ms, count_since_ms)
            }
        }
    }

    fn parse(text: &str, now_ms: f64, count_since_ms: f64) -> Result<Self, String> {
        let raw = parse_node_json(text).map_err(|e| e.to_string())?;
        let m = match &raw {
            Value::Object(m) => m,
            _ => return Err("kein Zählerstand".into()),
        };
        let grid = to_number(m.get("gridWh"));
        if !grid.is_finite() {
            return Err("kein Zählerstand".into());
        }
        let mut s = State::fresh(now_ms, count_since_ms);
        let pass = |k: &str, slot: &mut Value| {
            if let Some(v) = m.get(k) {
                *slot = v.clone();
            }
        };
        pass("version", &mut s.version);
        pass("since", &mut s.since);
        pass("updatedAt", &mut s.updated_at);
        pass("lockChangedAt", &mut s.lock_changed_at);
        pass("floorResetAt", &mut s.floor_reset_at);
        // `raw.countVersionSince ?? jetzt`
        if let Some(v) = m.get("countVersionSince").filter(|v| !v.is_null()) {
            s.count_version_since = v.clone();
        }
        s.grid_wh = jmax(0.0, grid);
        s.locked = truthy(m.get("locked"));
        s.stored_wh = file_opt_number(m.get("storedWh"));
        s.share = file_opt_number(m.get("share"));
        s.day = Day::from_json(m.get("day"));
        s.totals = Totals::from_json(m.get("totals"));
        s.tail = m.iter().filter(|(k, _)| !BASE_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        Ok(s)
    }

    fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("version".into(), self.version.clone());
        m.insert("gridWh".into(), num(self.grid_wh));
        m.insert("locked".into(), Value::Bool(self.locked));
        m.insert("since".into(), self.since.clone());
        m.insert("updatedAt".into(), self.updated_at.clone());
        m.insert("storedWh".into(), self.stored_wh.map_or(Value::Null, num));
        m.insert("share".into(), self.share.map_or(Value::Null, num));
        m.insert("day".into(), self.day.to_json());
        m.insert("totals".into(), self.totals.to_json());
        m.insert("countVersionSince".into(), self.count_version_since.clone());
        m.insert("lockChangedAt".into(), self.lock_changed_at.clone());
        m.insert("floorResetAt".into(), self.floor_reset_at.clone());
        m.extend(self.tail.clone());
        Value::Object(m)
    }

    /// `st.capacityMissing === true`
    fn capacity_missing(&self) -> bool {
        self.tail.get("capacityMissing") == Some(&Value::Bool(true))
    }

    /// `st.uncertain` (fehlt → `None`)
    fn uncertain(&self) -> Option<&Value> {
        self.tail.get("uncertain")
    }

    /// Zuweisung an einen hinteren Schlüssel: vorhandener bleibt an seinem Platz, neuer kommt ans Ende.
    fn set(&mut self, key: &str, v: Value) {
        self.tail.insert(key.into(), v);
    }
}

/// Unsicherheits-Episode fürs Log: Beginn und Gründe (Einfügereihenfolge, ohne Doppelte).
#[derive(Debug, Clone, PartialEq)]
struct Episode {
    /// Wanduhr (Anzeige `uncertain.since`)
    since_ms: f64,
    /// monoton (Dauer im Log)
    since_mono: f64,
    reasons: Vec<Uncertain>,
}

/// Einstellungen der Fabrik.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackerOptions {
    /// nur lesen (Web-Prozess neben dem Runtime-Worker)
    pub read_only: bool,
    pub threshold_wh: f64,
}

impl Default for TrackerOptions {
    fn default() -> Self {
        TrackerOptions { read_only: false, threshold_wh: LOCK_THRESHOLD_WH }
    }
}

/// Ergebnis von [`Tracker::reset`] (Node `{ok, previousKwh}` bzw. `{ok:false, error}`).
#[derive(Debug, Clone, PartialEq)]
pub enum ResetOutcome {
    Ok {
        previous_kwh: f64,
    },
    /// nur der zählende Prozess darf zurücksetzen (`read_only_process`)
    ReadOnly,
}

/// Der Zähler. Zustand im Speicher wie Node: Persistiertes (`st`) und Flüchtiges (Rauschfilter, mitgeführter Inhalt,
/// Episode, letzter Messwert) – nach einem Neustart zählt wieder die Messung.
#[derive(Debug, Clone)]
pub struct Tracker {
    st: State,
    read_only: bool,
    threshold_wh: f64,
    /// A26: Abstände monoton (ms der monotonen Uhr der Schale)
    last_tick_mono: Option<f64>,
    last_persist_mono: Option<f64>,
    dirty: bool,
    last_read_mono: f64,
    live: (f64, f64),
    uncertain_episode: Option<Episode>,
    certain_since_mono: Option<f64>,
    inflow_filter: Option<InflowFilter>,
    capacity_missing_logged: bool,
    content_carry: Option<ContentCarry>,
}

/// `Math.round(Number(v) * 1000) / 1000`
fn r3(v: f64) -> f64 {
    math_round(v * 1000.0) / 1000.0
}

/// `r3((Number(wh) || 0) / 1000)`
fn kwh(wh: f64) -> f64 {
    r3(or_zero(wh) / 1000.0)
}

/// `share == null ? null : Math.round(share * 1000) / 10`
fn share_pct(share: Option<f64>) -> Option<f64> {
    share.map(|s| math_round(s * 1000.0) / 10.0)
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

/// JS-Wahrheitswert einer Zahl.
fn tru(x: f64) -> bool {
    x != 0.0 && !x.is_nan()
}

/// Node `pos(v)` für einen JSON-Wert: positive endliche Zahl nach `Number(v)`, sonst 0 (`null`/fehlend → 0).
fn pos_val(v: Option<&Value>) -> f64 {
    match v {
        None | Some(Value::Null) => 0.0,
        Some(x) => {
            let n = to_number(Some(x));
            if n.is_finite() && n > 0.0 { n } else { 0.0 }
        }
    }
}

/// `isGridChargeLicensed(cfg)` (`grid-storage.js`): Schalter „Netzladen erlaubt“ und MiSpeL-Freigabe.
pub fn grid_charge_licensed(cfg: &Value) -> bool {
    let opt = cfg.get("optimizer");
    let flag = |k: &str| opt.and_then(|o| o.get(k)) == Some(&Value::Bool(true));
    if !flag("allowGridCharge") {
        return false;
    }
    if flag("gridStorageOnly") || flag("gridChargeWithoutMispel") {
        return true;
    }
    let mode = opt.and_then(|o| o.get("mispel")).and_then(|m| m.get("mode")).and_then(Value::as_str);
    matches!(mode, Some("pauschal" | "abgrenzung"))
}

/// Ortsdatum der Tageszeile. Node: `Intl` in `cfg.schedule.timezone` (Vorgabe Europe/Berlin); Rust immer
/// Europe/Berlin (P5-5). `None` für keinen gültigen Zeitwert.
fn local_date(now_ms: f64) -> Option<String> {
    tz::local_date_berlin(now_ms)
}

impl Tracker {
    /// Node `createGridShareTracker(...)`: `state_text` = Inhalt von [`STATE_FILE`] (`None` = Datei fehlt oder kein
    /// Datenverzeichnis). Liefert die Meldung bei unlesbarer Datei. `now_ms` ist Wanduhr und monotone Uhr zugleich
    /// (Tests); die Schale nimmt [`Tracker::new_mono`].
    pub fn new(state_text: Option<&str>, now_ms: f64, opts: TrackerOptions) -> (Self, Vec<Effect>) {
        Self::new_mono(state_text, now_ms, now_ms, opts)
    }

    /// Wie [`Tracker::new`] mit eigener monotoner Zeit (`mono_ms`, A26).
    pub fn new_mono(state_text: Option<&str>, now_ms: f64, mono_ms: f64, opts: TrackerOptions) -> (Self, Vec<Effect>) {
        Self::new_clocks(state_text, now_ms, now_ms, mono_ms, opts)
    }

    /// Wie [`Tracker::new_mono`], `countVersionSince` eines frischen Zustands aus eigener Uhrablesung (Spurvergleich).
    pub fn new_clocks(
        state_text: Option<&str>,
        now_ms: f64,
        count_since_ms: f64,
        mono_ms: f64,
        opts: TrackerOptions,
    ) -> (Self, Vec<Effect>) {
        let mut fx = Vec::new();
        let st = State::load(state_text, now_ms, count_since_ms, &mut fx);
        let t = Tracker {
            st,
            read_only: opts.read_only,
            threshold_wh: opts.threshold_wh,
            last_tick_mono: None,
            last_persist_mono: None,
            dirty: false,
            last_read_mono: mono_ms,
            live: (0.0, 0.0),
            uncertain_episode: None,
            certain_since_mono: None,
            inflow_filter: None,
            capacity_missing_logged: false,
            content_carry: None,
        };
        (t, fx)
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Lesender Prozess: Datei neu lesen? (Node `ensureLoaded`: älter als 5 s.) Die Schale fragt vor `tick`,
    /// `summary`, `is_locked` und ruft dann [`Tracker::reload`].
    /// `mono_ms`: monotone Uhr (A26).
    pub fn needs_reload(&self, mono_ms: f64) -> bool {
        self.read_only && mono_ms - self.last_read_mono > READ_ONLY_REFRESH_MS
    }

    /// Nur lesend: Stand neu aus dem Dateiinhalt (Node `reload`). Im zählenden Prozess ohne Wirkung. `now_ms` nur für
    /// einen frischen Zustand (`since`), `mono_ms` für den Lese-Takt.
    pub fn reload(&mut self, state_text: Option<&str>, now_ms: f64) -> Vec<Effect> {
        self.reload_mono(state_text, now_ms, now_ms)
    }

    /// Wie [`Tracker::reload`] mit eigener monotoner Zeit.
    pub fn reload_mono(&mut self, state_text: Option<&str>, now_ms: f64, mono_ms: f64) -> Vec<Effect> {
        self.reload_clocks(state_text, now_ms, now_ms, mono_ms)
    }

    /// Wie [`Tracker::reload_mono`] mit eigener Uhrablesung für `countVersionSince` (Spurvergleich).
    pub fn reload_clocks(&mut self, state_text: Option<&str>, now_ms: f64, count_since_ms: f64, mono_ms: f64) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.read_only {
            self.st = State::load(state_text, now_ms, count_since_ms, &mut fx);
            self.last_read_mono = mono_ms;
        }
        fx
    }

    /// Zustand zum Schreiben (Node `persist()` von außen); lesend `None`.
    pub fn persist_request(&self) -> Option<Value> {
        (!self.read_only).then(|| self.st.to_json())
    }

    /// Die Schale hat [`Effect::Persist`] erfolgreich geschrieben; `mono_ms` = monotone Zeit des Schritts (A26).
    pub fn persisted(&mut self, mono_ms: f64) {
        self.last_persist_mono = Some(mono_ms);
        self.dirty = false;
    }

    fn lock_for(&self, cfg: &Value) -> bool {
        if !lock_applies(Some(cfg)) {
            return false;
        }
        if self.st.locked { self.st.grid_wh > jmin(RELEASE_WH, self.threshold_wh) } else { self.st.grid_wh > self.threshold_wh }
    }

    /// Sperre jetzt (die Einstellung kann sich ohne Messwert ändern). Node `isLocked()`.
    pub fn is_locked(&self, cfg: &Value) -> bool {
        self.lock_for(cfg)
    }

    fn live_summary(&self) -> LiveSummary {
        LiveSummary {
            grid_wh: self.st.grid_wh,
            share_pct: share_pct(self.st.share),
            to_home_w: self.live.0,
            to_grid_w: self.live.1,
            locked: self.st.locked,
        }
    }

    /// Ein Messwert (jede Abfrage). Node `tick(...)`.
    pub fn tick(&mut self, p: &TickInput<'_>, cfg: &Value) -> (LiveSummary, Vec<Effect>) {
        let mut fx = Vec::new();
        if self.read_only {
            return (self.live_summary(), fx);
        }
        let now = p.now_ms;
        let mono = p.mono_ms.filter(|m| m.is_finite()).unwrap_or(now);
        // Node wirft bei ungültiger Zeit (Datum/ISO); hier bleibt der Zähler unverändert (P5-5).
        let (Some(today), Some(now_iso)) = (local_date(now), tz::iso_string(now)) else {
            return (self.live_summary(), fx);
        };
        self.track_capacity(p.capacity_missing, &mut fx);
        if self.st.day.date.as_str() != Some(today.as_str()) {
            if truthy(Some(&self.st.day.date)) {
                self.close_day(now, cfg, &mut fx);
            }
            self.st.day = Day::empty(Value::String(today));
            self.dirty = true;
        }
        let dt_ms = self.last_tick_mono.map_or(0.0, |last| jmin(MAX_STEP_MS, jmax(0.0, mono - last)));
        self.last_tick_mono = Some(mono);
        let v = p.victron.filter(|v| truthy(Some(v)));
        let f = |k: &str| v.and_then(|v| v.get(k));
        // Zufluss: jede tatsächliche Netzladung, höchstens der echte Netzbezug; Rauschen filtert filter_grid_inflow.
        let inflow = jmin(pos_val(f("gridToBatteryW")) + pos_val(f("secondGridToBatteryW")), pos_val(f("gridImportW")));
        let filtered = filter_grid_inflow(self.inflow_filter.as_ref(), &InflowInput::new(mono, dt_ms, inflow));
        self.inflow_filter = Some(filtered.filter);
        if filtered.dropped_wh > 0.0 {
            self.st.day.filtered_in_wh = or_zero(self.st.day.filtered_in_wh) + filtered.dropped_wh;
            self.dirty = true;
        }
        // Unsichere Akkuwerte: nichts abbuchen; unsicherer Ladestand wird nicht benutzt (keine Kappung).
        let max_age = to_number(cfg.get("victron").and_then(|x| x.get("telemetryMaxAgeMs")));
        let mut reasons = battery_uncertain(&BatteryTelemetry::from_json(v), now, max_age);
        if p.second_battery_stale {
            reasons.push(Uncertain::SecondBatteryStale);
        }
        if p.second_inverter_missing {
            reasons.push(Uncertain::SecondInverterMissing);
        }
        let uncertain = !reasons.is_empty();
        let flow = |a: &str, b: &str| if uncertain { 0.0 } else { pos_val(f(a)) + pos_val(f(b)) };
        let to_home = flow("batteryDirectUseW", "secondBatteryDirectUseW");
        let to_grid = flow("batteryToGridW", "secondBatteryToGridW");
        let charge = if uncertain {
            0.0
        } else {
            pos_val(f("solarToBatteryW"))
                + pos_val(f("secondSolarToBatteryW"))
                + pos_val(f("gridToBatteryW"))
                + pos_val(f("secondGridToBatteryW"))
        };
        self.track_uncertainty(now, mono, &reasons, &mut fx);
        if uncertain {
            self.st.day.uncertain_ms = or_zero(self.st.day.uncertain_ms) + dt_ms;
            if dt_ms > 0.0 {
                self.dirty = true;
            }
        }
        let soc_uncertain = reasons.iter().any(|r| r.soc_unusable());
        let grid_before = self.st.grid_wh;
        let r = step(
            Some(self.st.grid_wh),
            &StepInput {
                dt_ms: Some(dt_ms),
                grid_to_battery_w: Some(0.0),
                battery_to_home_w: Some(to_home),
                battery_to_grid_w: Some(to_grid),
                battery_charge_w: Some(charge),
                soc_pct: if soc_uncertain { None } else { p.soc_pct },
                capacity_wh: p.capacity_wh,
                floor_pct: Some(p.floor_pct.unwrap_or(0.0)),
                extra_in_wh: Some(filtered.in_wh),
                content_carry: self.content_carry,
            },
        );
        // Mit unsicheren Akkuwerten lässt sich der Inhalt nicht fortschreiben: dann wieder messen.
        self.content_carry = match (uncertain, r.stored_wh, r.content_wh) {
            (false, Some(s), Some(c)) => {
                Some(ContentCarry { stored_wh: Some(s), content_wh: Some(c), moved_since_change_wh: r.moved_since_change_wh })
            }
            _ => None,
        };
        if uncertain {
            self.st.day.uncertain_in_wh = or_zero(self.st.day.uncertain_in_wh) + r.in_wh;
        }
        self.book_step(&r, p, grid_before, dt_ms, &now_iso, &mut fx);
        self.update_lock_and_persist(cfg, mono, &now_iso, &mut fx);
        (self.live_summary(), fx)
    }

    /// Das Ergebnis des Rechenschritts in Zustand, Tages- und Gesamtsummen übernehmen und die Live-Leistung ableiten.
    fn book_step(&mut self, r: &StepOutput, p: &TickInput<'_>, grid_before: f64, dt_ms: f64, now_iso: &str, fx: &mut Vec<Effect>) {
        self.st.grid_wh = r.grid_wh;
        if let Some(s) = r.stored_wh {
            self.st.stored_wh = Some(s);
            self.st.share = r.share;
        } else if let Some(s) = self.st.stored_wh.filter(|s| *s > 0.0) {
            self.st.share = Some(jmin(1.0, self.st.grid_wh / s));
        }
        // M10: Netzanteil am/unter dem Entlade-Boden gelöscht → Kachel-Hinweis (bei jedem Rest > 0).
        if r.stored_wh.is_some_and(|s| s <= 0.0) && grid_before > 0.0 && r.grid_wh <= 0.0 {
            self.st.floor_reset_at = Value::String(now_iso.to_owned());
            self.dirty = true;
        }
        // M21: spürbare Kappungen (ab RELEASE_WH) als Nachweis ins Log; am Boden als Boden-Reset.
        if r.cap_loss_wh >= RELEASE_WH {
            let stored = r.stored_wh.unwrap_or(0.0);
            let mut data = Map::new();
            data.insert("lostKwh".into(), num(r3(r.cap_loss_wh / 1000.0)));
            data.insert("fromKwh".into(), num(r3(grid_before / 1000.0)));
            data.insert("toKwh".into(), num(r3(r.grid_wh / 1000.0)));
            data.insert("storedKwh".into(), num(r3(stored / 1000.0)));
            data.insert("socPct".into(), opt_num(p.soc_pct.filter(|x| x.is_finite())));
            data.insert("floorPct".into(), num(p.floor_pct.unwrap_or(0.0)));
            let (event, note) = if stored <= 0.0 {
                ("grid_share_floor_reset", "Akku am Entlade-Boden — Netzanteil verbraucht/verloren, Sperre fällt")
            } else {
                ("grid_share_capped", "Netzstrom auf den Akku-Inhalt über dem Boden gekappt (Ladestand), Rest als Verlust")
            };
            data.insert("note".into(), json!(note));
            fx.push(Effect::Log { event, data: Value::Object(data), level: None });
            self.dirty = true;
        }
        let d = &mut self.st.day;
        let t = &mut self.st.totals;
        for (day, tot, x) in [
            (&mut d.in_wh, &mut t.in_wh, r.in_wh),
            (&mut d.to_home_wh, &mut t.to_home_wh, r.to_home_wh),
            (&mut d.to_grid_wh, &mut t.to_grid_wh, r.to_grid_wh),
            (&mut d.loss_wh, &mut t.loss_wh, r.loss_wh),
        ] {
            *day += x;
            *tot += x;
        }
        d.max_grid_wh = jmax(or_zero(d.max_grid_wh), self.st.grid_wh);
        if self.st.locked {
            d.locked_ms += dt_ms;
        }
        if tru(r.in_wh) || tru(r.to_home_wh) || tru(r.to_grid_wh) || tru(r.loss_wh) {
            self.dirty = true;
        }
        self.st.updated_at = Value::String(now_iso.to_owned());

        // Live-Leistung aus Netzstrom: die in diesem Schritt abgebuchte Energie als mittlere Leistung.
        let step_h = dt_ms / 3_600_000.0;
        self.live = if step_h > 0.0 { (math_round(r.to_home_wh / step_h), math_round(r.to_grid_wh / step_h)) } else { (0.0, 0.0) };
    }

    /// Sperre neu bewerten (bei Wechsel Protokoll, Log, Speichern, Meldung) sonst höchstens nach Ablauf des
    /// Speicher-Abstands speichern.
    fn update_lock_and_persist(&mut self, cfg: &Value, mono: f64, now_iso: &str, fx: &mut Vec<Effect>) {
        let locked = self.lock_for(cfg);
        if locked != self.st.locked {
            self.st.locked = locked;
            self.st.lock_changed_at = self.st.updated_at.clone();
            let grid_kwh = r3(self.st.grid_wh / 1000.0);
            let pct = opt_num(share_pct(self.st.share));
            fx.push(Effect::Protocol(json!({
                "ts": now_iso, "event": if locked { "lock_on" } else { "lock_off" }, "gridKwh": num(grid_kwh),
                "sharePct": pct, "thresholdKwh": num(r3(self.threshold_wh / 1000.0)),
            })));
            fx.push(Effect::Log {
                event: "grid_share_lock",
                data: json!({ "locked": locked, "gridKwh": num(grid_kwh), "sharePct": pct }),
                level: None,
            });
            fx.push(Effect::Persist(self.st.to_json()));
            fx.push(Effect::LockChange { locked, summary: self.summary(cfg), report_errors: true });
        } else if self.dirty && self.last_persist_mono.is_none_or(|last| mono - last >= PERSIST_INTERVAL_MS) {
            fx.push(Effect::Persist(self.st.to_json()));
        }
    }

    fn close_day(&self, now_ms: f64, cfg: &Value, fx: &mut Vec<Effect>) {
        let d = &self.st.day;
        let mut m = Map::new();
        m.insert("ts".into(), tz::iso_string(now_ms).map_or(Value::Null, Value::String));
        m.insert("event".into(), json!("day"));
        m.insert("date".into(), d.date.clone());
        for (k, x) in [
            ("gridToBatteryKwh", d.in_wh),
            ("batteryToHomeFromGridKwh", d.to_home_wh),
            ("batteryToGridFromGridKwh", d.to_grid_wh),
            ("lossFromGridKwh", d.loss_wh),
            ("maxGridKwh", d.max_grid_wh),
            ("endGridKwh", self.st.grid_wh),
        ] {
            m.insert(k.into(), num(r3(x / 1000.0)));
        }
        m.insert("endSharePct".into(), opt_num(share_pct(self.st.share)));
        m.insert("lockedMinutes".into(), num(math_round(d.locked_ms / 60_000.0)));
        m.insert("uncertainMinutes".into(), num(math_round(or_zero(d.uncertain_ms) / 60_000.0)));
        m.insert("uncertainGridToBatteryKwh".into(), num(r3(or_zero(d.uncertain_in_wh) / 1000.0)));
        m.insert("filteredGridToBatteryKwh".into(), num(r3(or_zero(d.filtered_in_wh) / 1000.0)));
        m.insert("lockApplies".into(), json!(lock_applies(Some(cfg))));
        // M36: Zählweise der Tageswerte (`d.countVersion ?? 1`)
        m.insert("countVersion".into(), if d.count_version.is_null() { json!(1) } else { d.count_version.clone() });
        fx.push(Effect::Protocol(Value::Object(m)));
    }

    /// Fehlende Akkukapazität: Zustand für Leitstand/Status, Log einmal je Episode.
    fn track_capacity(&mut self, missing: bool, fx: &mut Vec<Effect>) {
        let grid_kwh = num(r3(self.st.grid_wh / 1000.0));
        if missing {
            // Ohne Kapazität ist der Inhalt unbekannt – kein alter Anteil aus einer früheren Kapazität anzeigen.
            if !self.st.capacity_missing() || self.st.stored_wh.is_some() || self.st.share.is_some() {
                self.st.set("capacityMissing", Value::Bool(true));
                self.st.stored_wh = None;
                self.st.share = None;
                self.dirty = true;
            }
            if !self.capacity_missing_logged {
                self.capacity_missing_logged = true;
                fx.push(Effect::Log {
                    event: "grid_share_capacity_missing",
                    data: json!({
                        "gridKwh": grid_kwh,
                        "note": "Akkukapazität fehlt (Meine Anlage → Akku-Grenzen bzw. Ausbaustufen): Netzstrom im Akku wird nur zugebucht, nicht am Ladestand gekappt und beim Entladen nicht abgebucht — die Sperre bleibt, bis die Kapazität eingetragen ist",
                    }),
                    level: Some("warn"),
                });
            }
            return;
        }
        if self.st.capacity_missing() {
            self.st.set("capacityMissing", Value::Bool(false));
            self.dirty = true;
        }
        if self.capacity_missing_logged {
            self.capacity_missing_logged = false;
            fx.push(Effect::Log { event: "grid_share_capacity_known", data: json!({ "gridKwh": grid_kwh }), level: None });
        }
    }

    /// Log einmal je Episode: Beginn sofort, Ende nach [`UNCERTAIN_CLEAR_MS`] sicherer Werte; Episode auch im Zustand
    /// (der Web-Prozess zeigt sie aus der Datei).
    fn track_uncertainty(&mut self, now_ms: f64, mono_ms: f64, reasons: &[Uncertain], fx: &mut Vec<Effect>) {
        let names = |rs: &[Uncertain]| Value::Array(rs.iter().map(|r| json!(r.as_str())).collect());
        let grid_kwh = num(r3(self.st.grid_wh / 1000.0));
        if !reasons.is_empty() {
            self.certain_since_mono = None;
            match &mut self.uncertain_episode {
                None => {
                    let mut set = Vec::new();
                    for r in reasons {
                        if !set.contains(r) {
                            set.push(*r);
                        }
                    }
                    self.uncertain_episode = Some(Episode { since_ms: now_ms, since_mono: mono_ms, reasons: set });
                    fx.push(Effect::Log {
                        event: "grid_share_uncertain",
                        data: json!({ "reasons": names(reasons), "gridKwh": grid_kwh, "note": "Akkuwerte unsicher — keine Abbuchung" }),
                        level: Some("warn"),
                    });
                }
                Some(ep) => {
                    for r in reasons {
                        if !ep.reasons.contains(r) {
                            ep.reasons.push(*r);
                        }
                    }
                }
            }
            let ep = self.uncertain_episode.as_ref().expect("gesetzt");
            let since = tz::iso_string(ep.since_ms).map_or(Value::Null, Value::String);
            let want_reasons: Vec<&str> = ep.reasons.iter().map(|r| r.as_str()).collect();
            let shown = self.st.uncertain().filter(|u| truthy(Some(u)));
            let same =
                shown.is_some_and(|u| u.get("since") == Some(&since) && js_join_reasons(u.get("reasons")) == Some(want_reasons.join("|")));
            if !same {
                self.st.set("uncertain", json!({ "since": since, "reasons": names(&ep.reasons) }));
                self.dirty = true;
            }
            return;
        }
        let Some(ep) = &self.uncertain_episode else {
            // Nach einem Neustart steht die alte Episode noch im Zustand, im Speicher aber keine mehr: weg damit.
            if truthy(self.st.uncertain()) {
                self.st.set("uncertain", Value::Null);
                self.dirty = true;
            }
            return;
        };
        let since = *self.certain_since_mono.get_or_insert(mono_ms);
        if mono_ms - since >= UNCERTAIN_CLEAR_MS {
            fx.push(Effect::Log {
                event: "grid_share_uncertain_end",
                data: json!({
                    "reasons": names(&ep.reasons),
                    "minutes": num(math_round((since - ep.since_mono) / 60_000.0)),
                    "gridKwh": grid_kwh,
                }),
                level: None,
            });
            self.uncertain_episode = None;
            self.certain_since_mono = None;
            if truthy(self.st.uncertain()) {
                self.st.set("uncertain", Value::Null);
                self.dirty = true;
            }
        }
    }

    /// Stand für Leitstand und API (Node `summary()`).
    pub fn summary(&self, cfg: &Value) -> Value {
        let st = &self.st;
        let d = &st.day;
        json!({
            "gridWh": num(st.grid_wh),
            "gridKwh": num(kwh(st.grid_wh)),
            "sharePct": opt_num(share_pct(st.share)),
            "storedKwh": opt_num(st.stored_wh.map(kwh)),
            "locked": self.lock_for(cfg),
            "applies": lock_applies(Some(cfg)),
            "gridChargeEnabled": grid_charge_licensed(cfg),
            "thresholdKwh": num(kwh(self.threshold_wh)),
            "releaseKwh": num(kwh(jmin(RELEASE_WH, self.threshold_wh))),
            "toHomeW": num(self.live.0),
            "toGridW": num(self.live.1),
            "capacityMissing": st.capacity_missing(),
            "floorResetAt": st.floor_reset_at.clone(),
            "uncertain": st.uncertain().cloned().unwrap_or(Value::Null),
            "countVersion": COUNT_VERSION,
            "countVersionSince": st.count_version_since.clone(),
            "today": {
                "date": d.date.clone(),
                "countVersion": if d.count_version.is_null() { json!(1) } else { d.count_version.clone() },
                "gridToBatteryKwh": num(kwh(d.in_wh)),
                "batteryToHomeFromGridKwh": num(kwh(d.to_home_wh)),
                "batteryToGridFromGridKwh": num(kwh(d.to_grid_wh)),
                "lossFromGridKwh": num(kwh(d.loss_wh)),
                "lockedMinutes": num(math_round(or_zero(d.locked_ms) / 60_000.0)),
                "uncertainMinutes": num(math_round(or_zero(d.uncertain_ms) / 60_000.0)),
                "uncertainGridToBatteryKwh": num(kwh(d.uncertain_in_wh)),
                "filteredGridToBatteryKwh": num(kwh(d.filtered_in_wh)),
            },
            "totals": {
                "gridToBatteryKwh": num(kwh(st.totals.in_wh)),
                "batteryToHomeFromGridKwh": num(kwh(st.totals.to_home_wh)),
                "batteryToGridFromGridKwh": num(kwh(st.totals.to_grid_wh)),
                "lossFromGridKwh": num(kwh(st.totals.loss_wh)),
            },
            "since": st.since.clone(),
            "updatedAt": st.updated_at.clone(),
            "lockChangedAt": st.lock_changed_at.clone(),
        })
    }

    /// Zähler auf 0 (nur ausdrücklich, z. B. nach einem Zählerfehler). Schreibt eine Protokollzeile mit dem alten
    /// Stand; nur der zählende Prozess darf das. `reason` wie Node `String(reason || '').slice(0, 200)` (UTF-16-Zeichen;
    /// ein halbiertes Ersatzpaar wird U+FFFD, P5-11).
    /// Node `reset({reason, actor, nowMs})`.
    pub fn reset(&mut self, reason: Option<&Value>, actor: Value, now_ms: f64, cfg: &Value) -> (ResetOutcome, Vec<Effect>) {
        let mut fx = Vec::new();
        if self.read_only {
            return (ResetOutcome::ReadOnly, fx);
        }
        let ts = tz::iso_string(now_ms).map_or(Value::Null, Value::String);
        let reason = if truthy(reason) { slice_lossy(&to_js_string(reason), 200) } else { String::new() };
        let previous_kwh = r3(self.st.grid_wh / 1000.0);
        fx.push(Effect::Protocol(json!({
            "ts": ts, "event": "reset", "gridKwh": num(previous_kwh), "reason": reason, "actor": actor,
        })));
        self.st.grid_wh = 0.0;
        if self.st.stored_wh.is_some_and(tru) {
            self.st.share = Some(0.0);
        }
        // Vorgemerkte Netzladung stammt von vor dem Reset: nie mehr buchen. Das Fenster bleibt – läuft die Ladung
        // weiter, zählt sie ab jetzt ohne neue Anlaufzeit.
        if let Some(f) = &mut self.inflow_filter {
            for s in &mut f.samples {
                s.booked = true;
            }
        }
        fx.push(Effect::Log {
            event: "grid_share_reset",
            data: json!({ "gridKwh": num(previous_kwh), "reason": reason, "actor": actor }),
            level: None,
        });
        let was_locked = self.st.locked;
        self.st.locked = self.lock_for(cfg);
        self.st.updated_at = ts.clone();
        fx.push(Effect::Persist(self.st.to_json()));
        if was_locked != self.st.locked {
            fx.push(Effect::Protocol(json!({
                "ts": ts, "event": if self.st.locked { "lock_on" } else { "lock_off" }, "gridKwh": 0, "sharePct": 0,
                "thresholdKwh": num(r3(self.threshold_wh / 1000.0)),
            })));
            fx.push(Effect::LockChange { locked: self.st.locked, summary: self.summary(cfg), report_errors: false });
        }
        (ResetOutcome::Ok { previous_kwh }, fx)
    }
}

impl Tracker {
    /// Netz → Akku → Haus im Datumsbereich `[from, to)` (Historie, Christin 05.12.2026): über das **ganze** Protokoll
    /// (`protocol` = alle Zeilen, [`read_protocol`] mit `None`) plus der laufende Tag, falls er noch nicht abgeschlossen
    /// ist. `firstDate` = erster aufgezeichneter Tag überhaupt. Ungültiger Bereich → `None` (Node `null`).
    /// Node `homeFromGridInRange(from, to)`.
    pub fn home_from_grid_in_range(&self, protocol: &[Value], from: &str, to: &str) -> Option<Value> {
        let ok = |d: &str| {
            let b = d.as_bytes();
            b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        };
        if !ok(from) || !ok(to) || from >= to {
            return None;
        }
        let mut wh = 0.0;
        let mut days = 0u32;
        let mut first: Option<String> = None;
        let mut closed = std::collections::HashSet::new();
        let mut rows: Vec<(String, Value)> = Vec::new();
        let in_range = |d: &str| d >= from && d < to;
        for e in protocol {
            let Some(date) = e.get("date").and_then(Value::as_str).filter(|d| ok(d)) else { continue };
            if e.get("event").and_then(Value::as_str) != Some("day") {
                continue;
            }
            closed.insert(date.to_owned());
            if first.as_deref().is_none_or(|f| date < f) {
                first = Some(date.to_owned());
            }
            let v = match e.get("batteryToHomeFromGridKwh") {
                None => f64::NAN,
                Some(x) => to_number(Some(x)),
            };
            if in_range(date) {
                if v.is_finite() {
                    wh += v * 1000.0;
                    days += 1;
                }
                rows.push((date.to_owned(), e.clone()));
            }
        }
        let d = &self.st.day;
        if let Some(date) = d.date.as_str().filter(|x| ok(x))
            && !closed.contains(date)
        {
            if first.as_deref().is_none_or(|f| date < f) {
                first = Some(date.to_owned());
            }
            if in_range(date) {
                wh += or_zero(d.to_home_wh);
                days += 1;
            }
        }
        // stabil wie Array.prototype.sort
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        Some(json!({
            "batteryToHomeFromGridKwh": num(r3(wh / 1000.0)),
            "days": days,
            "firstDate": first,
            "dayRows": rows.into_iter().map(|(_, e)| e).collect::<Vec<_>>(),
        }))
    }
}

/// `(reasons || []).join('|')` einer Episode aus der Datei; `None`, wenn Node hier würfe (kein Array).
fn js_join_reasons(v: Option<&Value>) -> Option<String> {
    match v {
        None => Some(String::new()),
        Some(x) if !truthy(Some(x)) => Some(String::new()),
        Some(Value::Array(a)) => {
            Some(a.iter().map(|e| if e.is_null() { String::new() } else { to_js_string(Some(e)) }).collect::<Vec<_>>().join("|"))
        }
        Some(_) => None,
    }
}

/// Wie viele Protokollzeilen für die Anzeige (Node `protocol(limit)`): ohne Angabe 500, `Infinity` → 5000, sonst
/// `min(5000, max(1, Number(limit) || 1))`, ganzzahlig abgeschnitten wie `slice`.
pub fn display_limit(limit: Option<f64>) -> usize {
    let Some(l) = limit else { return 500 };
    if l == f64::INFINITY {
        return PROTOCOL_MAX_LINES;
    }
    let n = jmin(PROTOCOL_MAX_LINES as f64, jmax(1.0, or_zero(l)));
    n.trunc() as usize
}

/// Protokollzeilen aus dem Dateitext: die jüngsten `last` (`None` = alle, für den Nachweis); kaputte Zeilen fallen
/// weg. Node `readProtocol`; ein einzelnes Surrogat aus Nodes `slice(0, 200)` wird U+FFFD (P5-11).
pub fn read_protocol(text: &str, last: Option<usize>) -> Vec<Value> {
    let lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
    let skip = last.map_or(0, |n| lines.len().saturating_sub(n.max(1)));
    lines[skip..].iter().filter_map(|l| parse_node_json(l).ok()).collect()
}

/// `JSON.parse` für Dateien, die Node geschrieben hat. Node kürzt Texte mit `slice(0, n)` in UTF-16-Einheiten und
/// behält dabei ein halbes Ersatzpaar, das `JSON.stringify` als `\ud83d` schreibt und `JSON.parse` wieder liest;
/// serde_json lehnt es ab, und die ganze Zeile (bzw. der Zählerstand) fiele weg. Einzelne Surrogate werden
/// U+FFFD – Rust-Strings können sie nicht halten; zurückgeschrieben steht dann `�` statt `\ud83d` (P5-11). Zahlen
/// bleiben, wie serde sie liest (kein `normalize_numbers`, wie bisher).
fn parse_node_json(text: &str) -> serde_json::Result<Value> {
    if text.contains("\\u") { serde_json::from_str(&replace_lone_surrogates(text)) } else { serde_json::from_str(text) }
}

/// `s.slice(0, n)` in UTF-16-Einheiten; anders als [`utf16_prefix`] wird ein dabei halbiertes Ersatzpaar U+FFFD statt
/// wegzufallen – so liest [`read_protocol`] die Rust-Zeile wie die Node-Zeile (dort das einzelne Surrogat), und das
/// CSV ist gleich (P5-11).
fn slice_lossy(s: &str, n: usize) -> String {
    let mut out = utf16_prefix(s, n);
    if utf16_len(&out) < n && out.len() < s.len() {
        out.push('\u{fffd}');
    }
    out
}

const CSV_COLUMNS: [(&str, &str); 20] = [
    ("ts", "Zeit"),
    ("event", "Ereignis"),
    ("date", "Datum"),
    ("gridToBatteryKwh", "Netz→Akku kWh"),
    ("batteryToHomeFromGridKwh", "Akku→Haus aus Netzstrom kWh"),
    ("batteryToGridFromGridKwh", "Akku→Netz aus Netzstrom kWh"),
    ("lossFromGridKwh", "Verlust Netzstrom kWh"),
    ("maxGridKwh", "Netzstrom max kWh"),
    ("endGridKwh", "Netzstrom Tagesende kWh"),
    ("endSharePct", "Anteil Tagesende %"),
    ("lockedMinutes", "Sperre min"),
    ("uncertainMinutes", "Akkuwerte unsicher min (nicht abgebucht)"),
    ("uncertainGridToBatteryKwh", "davon Netz→Akku bei unsicheren Werten kWh"),
    ("filteredGridToBatteryKwh", "Netz→Akku verworfen (Regelrauschen, kurze Regelvorgänge) kWh"),
    ("gridKwh", "Netzstrom kWh"),
    ("sharePct", "Anteil %"),
    ("thresholdKwh", "Schwelle kWh"),
    ("lockApplies", "Sperre gilt"),
    ("reason", "Grund"),
    ("actor", "Ausgelöst von"),
];

/// Eine CSV-Zelle wie Node: Zahl mit Komma, ja/nein, Objekt über `actor`/`ip`/`source`/JSON; Freitext nie als Formel
/// (`'` vor `= + - @ \t \r`), `;`, `"`, `\r`, `\n` in Anführungszeichen.
fn csv_cell(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => number_to_string(n.as_f64().unwrap_or(f64::NAN)).replacen('.', ",", 1),
        Some(Value::Bool(b)) => (if *b { "ja" } else { "nein" }).into(),
        Some(o @ (Value::Object(_) | Value::Array(_))) => {
            let pick = ["actor", "ip", "source"].iter().map(|k| o.get(*k)).find(|x| truthy(*x)).flatten();
            match pick {
                Some(x) => csv_cell(Some(x)),
                None => csv_cell(Some(&Value::String(stringify(Some(o))))),
            }
        }
        Some(Value::String(s)) => {
            let mut s = s.clone();
            if s.starts_with(['=', '+', '-', '@', '\t', '\r']) {
                s.insert(0, '\'');
            }
            if s.contains([';', '"', '\r', '\n']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s }
        }
    }
}

/// Protokoll als CSV (alle Zeilen – der Nachweis für die Direktvermarktung). Node `protocolCsv()` mit
/// `read_protocol(text, None)` als Eingabe.
pub fn protocol_csv(entries: &[Value]) -> String {
    let mut out = CSV_COLUMNS.iter().map(|(_, l)| *l).collect::<Vec<_>>().join(";");
    for e in entries {
        out.push('\n');
        out.push_str(&CSV_COLUMNS.iter().map(|(k, _)| csv_cell(e.get(*k))).collect::<Vec<_>>().join(";"));
    }
    out.push('\n');
    out
}
