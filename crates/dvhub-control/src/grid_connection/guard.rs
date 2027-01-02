//! Ein Regeltakt des Netzanschluss-Wächters (Node `createGuardState`, `guardStep` mit `nativeBatteryStep` und
//! `kindOf`).
//!
//! [`guard_step`] ist rein: Eingang ist der Zustand ([`GuardState`], wird verändert), die wirksame Grenze
//! ([`GridConnection`]), die Messung ([`GuardMeas`]), die steuerbaren Lasten ([`GuardDevice`]), der Akku
//! ([`GuardBattery`]) und `now_ms`. Ausgang: Ereignisse für das Protokoll und welche Grenzen sich geändert haben – die
//! Schale setzt sie an den Geräten durch.
//!
//! Regelung je Zählerabfrage:
//! 1. Akku-Netzladung: positive Netz-Sollwerte werden auf die Decke gesenkt (Akku gibt zuerst nach).
//! 2. Reicht das nicht, nimmt der Wächter die Lasten in der eingestellten Reihenfolge zurück – nach
//!    [`super::ENTER_TICKS`] Takten über dem Ziel, über der harten Grenze sofort.
//! 3. Freigabe mit Rückschalt-Abstand: [`super::RELEASE_MS`] lang Luft, frühestens [`super::HOLD_AFTER_CUT_MS`] nach
//!    dem letzten Eingriff, ein Gerät je Schritt (zuletzt gekürzt, zuerst frei).
//! 4. Fail-safe: nach [`super::FAILSAFE_TICKS`] Takten ohne frische Messung keine neue Last – Geräte höchstens bei ihrer
//!    letzten Leistung, Akku-Decke höchstens Ziel − Grundlast − diese Geräte.
//!
//! Nicht-Victron-Anlagen mit schreibbarer Entladegrenze: „Akku zuerst“ nativ ([`GuardState::assist`]).

use super::resolve::{BatteryPhases, GridConnection, GridReason, LoadKind, assist_value_w};
use super::{
    BATTERY_FOLLOW_EVIDENCE_W, BATTERY_OBEY_MS, BATTERY_OBEY_SOFT_MS, BATTERY_STUCK_HOLD_MS, BATTERY_TRACK_TOLERANCE_W, DISOBEY_TICKS,
    DISOBEY_TOL_W, ENTER_TICKS, FAILSAFE_TICKS, HOLD_AFTER_CUT_MS, MAX_BATTERY_DISCHARGE_W, OBEY_MS, REASSERT_MS, RELEASE_MS, STEP_W, down,
    max_all, up,
};
use crate::import_limit::MeterImport;
use crate::js::{max as jmax, min as jmin, or_zero};
use dvhub_config::js::array_index;
use dvhub_types::js::math_round;

// --- Zustand -------------------------------------------------------------------------------------------------------------

/// Werte je Geräte-id mit JS-Schlüsselreihenfolge (Array-Index-Schlüssel aufsteigend, dann Einfügereihenfolge) – wie
/// ein Node-Objekt `{ [id]: w }`. Ein Überschreiben behält die Stelle, Löschen und neu Setzen hängt hinten an.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IdMap(Vec<(String, f64)>);

impl IdMap {
    pub fn new() -> Self {
        Self(Vec::new())
    }
    pub fn get(&self, id: &str) -> Option<f64> {
        self.0.iter().find(|(k, _)| k == id).map(|(_, w)| *w)
    }
    pub fn set(&mut self, id: &str, w: f64) {
        match self.0.iter_mut().find(|(k, _)| k == id) {
            Some((_, x)) => *x = w,
            None => self.0.push((id.to_string(), w)),
        }
    }
    pub fn remove(&mut self, id: &str) -> Option<f64> {
        let i = self.0.iter().position(|(k, _)| k == id)?;
        Some(self.0.remove(i).1)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// Einträge in JS-Reihenfolge (`Object.entries`).
    pub fn entries(&self) -> Vec<(&str, f64)> {
        let mut idx: Vec<(u32, &str, f64)> = Vec::new();
        let mut rest = Vec::new();
        for (k, w) in &self.0 {
            match array_index(k) {
                Some(i) => idx.push((i, k, *w)),
                None => rest.push((k.as_str(), *w)),
            }
        }
        idx.sort_by_key(|(i, _, _)| *i);
        idx.into_iter().map(|(_, k, w)| (k, w)).chain(rest).collect()
    }
    /// Schlüssel in JS-Reihenfolge (`Object.keys`).
    pub fn keys(&self) -> Vec<String> {
        self.entries().into_iter().map(|(k, _)| k.to_string()).collect()
    }
}

impl FromIterator<(String, f64)> for IdMap {
    fn from_iter<T: IntoIterator<Item = (String, f64)>>(iter: T) -> Self {
        let mut m = IdMap::new();
        for (k, w) in iter {
            m.set(&k, w);
        }
        m
    }
}

/// Akku-Hilfe (Nicht-Victron): DVhub hat die Entladegrenze angehoben.
#[derive(Debug, Clone, PartialEq)]
pub struct Assist {
    /// Angehobene Entladegrenze (W).
    pub value_w: f64,
    /// Wert davor bzw. jüngster Wunsch einer anderen Quelle (Rückkehrwert).
    pub base_w: f64,
    pub since: f64,
    pub raised_at: f64,
    /// Zähler der Entladegrenzen-Wünsche anderer Quellen, die schon berücksichtigt sind.
    pub seq: f64,
    pub room_since: Option<f64>,
    pub lower_since: Option<f64>,
}

/// Zurückzuschreibender Wert nach der Akku-Hilfe (Node `{ valueW }`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AssistRestore {
    pub value_w: Option<f64>,
}

/// Zustand des Wächters (Node `createGuardState()`); geht mit „aus“ und Not-Halt verloren.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardState {
    /// Grenze je Gerät (W).
    pub caps: IdMap,
    /// Zeit des letzten Befehls je Gerät.
    pub cap_at: IdMap,
    /// Decke für positive Netz-Sollwerte (W).
    pub ceiling_w: Option<f64>,
    pub ceiling_under_since: Option<f64>,
    /// Takte über dem Ziel.
    pub over: u32,
    pub under_since: Option<f64>,
    /// Takte ohne frische Messung.
    pub stale: u32,
    pub last_cut_at: f64,
    pub battery_pending_since: Option<f64>,
    pub battery_stuck_at: Option<f64>,
    pub battery_stuck_charge_w: Option<f64>,
    pub failsafe: bool,
    pub exhausted: bool,
    pub phases_missing: bool,
    /// Leistung vor dem ersten Eingriff je Gerät.
    pub cut_from: IdMap,
    /// Ungehorsam-Zähler je Wallbox.
    pub disobey: IdMap,
    /// Zeit des letzten erzwungenen Befehls je Wallbox.
    pub reassert_at: IdMap,
    pub assist: Option<Assist>,
    pub assist_restore: Option<AssistRestore>,
    /// Beginn der Chance für den Akku (Akku-Hilfe).
    pub dis_since: Option<f64>,
}

impl GuardState {
    /// Node `createGuardState()`.
    pub fn new() -> Self {
        GuardState {
            caps: IdMap::new(),
            cap_at: IdMap::new(),
            ceiling_w: None,
            ceiling_under_since: None,
            over: 0,
            under_since: None,
            stale: 0,
            last_cut_at: 0.0,
            battery_pending_since: None,
            battery_stuck_at: None,
            battery_stuck_charge_w: None,
            failsafe: false,
            exhausted: false,
            phases_missing: false,
            cut_from: IdMap::new(),
            disobey: IdMap::new(),
            reassert_at: IdMap::new(),
            assist: None,
            assist_restore: None,
            dis_since: None,
        }
    }
}

impl Default for GuardState {
    fn default() -> Self {
        Self::new()
    }
}

// --- Eingänge ------------------------------------------------------------------------------------------------------------

/// Art eines steuerbaren Geräts (Node `d.kind`); unbekannte Arten bleiben als Text erhalten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceKind {
    Load(LoadKind),
    Other(String),
}

impl DeviceKind {
    pub fn parse(s: &str) -> Self {
        LoadKind::parse(s).map_or_else(|| Self::Other(s.to_string()), Self::Load)
    }
    pub fn as_str(&self) -> &str {
        match self {
            Self::Load(k) => k.as_str(),
            Self::Other(s) => s,
        }
    }
}

/// Steuerbare Last mit aktueller Leistung (Node `devices[i]`).
#[derive(Debug, Clone, PartialEq)]
pub struct GuardDevice {
    pub id: String,
    pub kind: DeviceKind,
    /// `d.name || null` (nur Text).
    pub name: Option<String>,
    /// Gemeldete Leistung, nur endlich (`finite(d.currentW)`); `None` = keine Leistungsmeldung.
    pub current_w: Option<f64>,
    /// Getrennt gemessene Leistung (Heizstab), nur endlich.
    pub measured_w: Option<f64>,
    /// `Number(d.maxW) || 0`
    pub max_w: f64,
    /// `Number(d.minW) || 0` (Mindestleistung, z. B. Wallbox-Mindeststrom).
    pub min_w: f64,
    /// `Number(d.phases) === 3`
    pub three_phase: bool,
}

/// Wunsch einer anderen Quelle für die Entladegrenze (Node `battery.request`, schedule-eval.js).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AssistRequest {
    /// `Number(req.requestedW)`
    pub requested_w: f64,
    /// `Number(req.seq)`
    pub seq: f64,
    /// `req.clamped` (truthy): der Evaluator hat den Wunsch gekappt (Hilfe läuft weiter).
    pub clamped: bool,
}

/// Akku-Angaben für einen Takt (Node `battery`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GuardBattery {
    /// Zuletzt geschriebener Netz-Sollwert, nur endlich.
    pub setpoint_w: Option<f64>,
    /// `Number(battery.chargeW) || 0` – aktuelle Ladeleistung.
    pub charge_w: f64,
    /// `Number(battery.dischargeW) || 0` – aktuelle Entladeleistung.
    pub discharge_w: f64,
    /// `battery.socOk === true` – frischer Ladestand über der Untergrenze.
    pub soc_ok: bool,
    /// Bekannte Entladegrenze (`battery.limit.value`, −1 = unbegrenzt), nur endlich.
    pub limit_w: Option<f64>,
    /// `Number(battery.maxW) || 0` – höchste Entladeleistung.
    pub max_w: f64,
    pub request: Option<AssistRequest>,
    /// `Number(battery.lastWrite.value)`, wenn ein letzter Write bekannt ist.
    pub last_write_w: Option<f64>,
}

/// Messung am Anschlusspunkt (Node `meterImport()`).
#[derive(Debug, Clone, PartialEq)]
pub struct GuardMeas {
    pub fresh: bool,
    /// Grund, warum nicht frisch (`meter_error`, `meter_stale`, `meter_no_value`).
    pub reason: Option<String>,
    /// `Number(meas.importW)` – Bezug positiv.
    pub import_w: f64,
    pub phases_w: Option<[f64; 3]>,
}

impl From<&MeterImport> for GuardMeas {
    fn from(m: &MeterImport) -> Self {
        GuardMeas {
            fresh: m.fresh(),
            reason: m.fault.map(|f| f.as_str().to_string()),
            import_w: m.import_w.unwrap_or(0.0),
            phases_w: m.phases_w,
        }
    }
}

/// Eingänge eines Takts.
#[derive(Debug, Clone, Copy)]
pub struct GuardInput<'a> {
    pub resolved: &'a GridConnection,
    pub meas: &'a GuardMeas,
    pub devices: &'a [GuardDevice],
    pub battery: &'a GuardBattery,
    /// Zeit für Abstände (Haltezeiten, Fristen) – im Betrieb monoton (A26).
    pub now_ms: f64,
    /// Systemzeit für angezeigte/gespeicherte Zeitpunkte (`assist.since`); `None` = `now_ms` (Node `wallNow ?? now`).
    pub wall_now_ms: Option<f64>,
    /// Strengstes Ziel der Akku-Hilfe aus anderen Quellen (höchster erlaubter Netzbezug in W, z. B. §14a), nur endlich;
    /// gilt zusätzlich zur Netzanschluss-Grenze und auch ohne sie.
    pub assist_target_w: Option<f64>,
}

// --- Ausgänge ------------------------------------------------------------------------------------------------------------

/// Warum die Akku-Hilfe endet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssistEndReason {
    /// Ladestand nicht ok/unbekannt.
    Soc,
    /// Eine neuere Vorgabe steht schon im Gerät (kein Zurückschreiben).
    Superseded,
    /// Bezug liegt auch ohne Hilfe mit Abstand unter dem Ziel.
    BelowLimit,
    /// Netzanschluss-Grenze nicht (mehr) aktiv.
    Off(GridReason),
}

impl AssistEndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Soc => "soc",
            Self::Superseded => "superseded",
            Self::BelowLimit => "below_limit",
            Self::Off(r) => r.as_str(),
        }
    }
}

/// Ereignis eines Takts (Node `events[i]`, Feld `type`).
#[derive(Debug, Clone, PartialEq)]
pub enum GuardEvent {
    Off {
        reason: GridReason,
    },
    FailsafeOn {
        reason: String,
    },
    FailsafeOff,
    PhasesMissing,
    Reassert {
        id: String,
        kind: DeviceKind,
        name: Option<String>,
        cap_w: f64,
        current_w: f64,
    },
    BatteryFollows {
        charge_w: f64,
        stuck_charge_w: f64,
    },
    Cut {
        id: String,
        kind: DeviceKind,
        name: Option<String>,
        from_w: f64,
        cap_w: f64,
        import_w: f64,
        max_phase_w: Option<f64>,
        excess_w: f64,
        power_unknown: bool,
    },
    Exhausted {
        rest_w: f64,
        import_w: f64,
    },
    Release {
        id: String,
        kind: DeviceKind,
        name: Option<String>,
        import_w: f64,
    },
    Raise {
        id: String,
        kind: DeviceKind,
        name: Option<String>,
        cap_w: f64,
        import_w: f64,
    },
    Assist {
        value_w: f64,
        base_w: f64,
        discharge_w: f64,
        excess_w: f64,
        import_w: f64,
        target_w: f64,
    },
    AssistLower {
        value_w: f64,
        base_w: f64,
        import_w: f64,
    },
    AssistEnd {
        reason: AssistEndReason,
        value_w: f64,
        restore_w: Option<f64>,
    },
}

impl GuardEvent {
    /// Node `type`.
    pub fn type_str(&self) -> &'static str {
        match self {
            Self::Off { .. } => "off",
            Self::FailsafeOn { .. } => "failsafe_on",
            Self::FailsafeOff => "failsafe_off",
            Self::PhasesMissing => "phases_missing",
            Self::Reassert { .. } => "reassert",
            Self::BatteryFollows { .. } => "battery_follows",
            Self::Cut { .. } => "cut",
            Self::Exhausted { .. } => "exhausted",
            Self::Release { .. } => "release",
            Self::Raise { .. } => "raise",
            Self::Assist { .. } => "assist",
            Self::AssistLower { .. } => "assist_lower",
            Self::AssistEnd { .. } => "assist_end",
        }
    }
}

/// Was sich geändert hat (Node `changed`, eine Menge in Einfügereihenfolge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    /// Grenze einer Geräteart (bzw. erzwungen neu zu senden, Ungehorsam).
    Device(DeviceKind),
    /// Sollwert-Decke.
    Ceiling,
    /// Akku-Hilfe angehoben, gesenkt oder beendet.
    BatteryAssist,
}

impl Changed {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Device(k) => k.as_str(),
            Self::Ceiling => "ceiling",
            Self::BatteryAssist => "battery_assist",
        }
    }
}

/// Ergebnis eines Takts.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardOutcome {
    pub events: Vec<GuardEvent>,
    pub changed: Vec<Changed>,
    /// Decke wurde gesetzt oder gesenkt (Sollwert sofort neu senden).
    pub ceiling_tightened: bool,
}

impl GuardOutcome {
    /// `changed.has(s)`.
    pub fn has(&self, s: &str) -> bool {
        self.changed.iter().any(|c| c.as_str() == s)
    }
}

// --- Takt ----------------------------------------------------------------------------------------------------------------

/// Arbeitskontext eines Takts (Node: Zustand + `events`, `forced` und die Hilfsfunktionen im Abschluss).
struct Ctx<'s> {
    st: &'s mut GuardState,
    events: Vec<GuardEvent>,
    forced: Vec<Changed>,
    /// `st.assistRestore` in diesem Takt neu gesetzt (Node vergleicht das Objekt).
    restore_new: bool,
    now: f64,
    /// Wanduhr für `assist.since`
    wall: f64,
}

impl Ctx<'_> {
    fn set_cap(&mut self, d: &GuardDevice, w: f64) {
        self.st.caps.set(&d.id, w);
        self.st.cap_at.set(&d.id, self.now);
    }

    /// Akku-Hilfe beenden: mit `restore` wird die Grenze davor zurückgeschrieben, ohne (eine neuere Vorgabe steht schon
    /// im Gerät) bleibt sie stehen.
    fn end_assist(&mut self, reason: AssistEndReason, restore: bool) {
        let Some(a) = self.st.assist.take() else { return };
        if restore {
            self.st.assist_restore = Some(AssistRestore { value_w: Some(a.base_w) });
            self.restore_new = true;
            // Die Hilfe fällt weg, die Messung zeigt sie aber noch: Lasten erst mit frischen Werten wieder freigeben.
            self.st.last_cut_at = self.now;
            self.st.under_since = None;
        }
        self.events.push(GuardEvent::AssistEnd { reason, value_w: a.value_w, restore_w: restore.then_some(a.base_w) });
    }
}

fn add(set: &mut Vec<Changed>, c: Changed) {
    if !set.iter().any(|x| x.as_str() == c.as_str()) {
        set.push(c);
    }
}

/// JS `a !== b` für `number | null`.
fn differs(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(x), Some(y)) => x != y,
        _ => true,
    }
}

/// `m[id] || 0`
fn get0(m: &IdMap, id: &str) -> f64 {
    or_zero(m.get(id).unwrap_or(0.0))
}

/// Geräteart zu einer id (Node `kindOf`): aus der Geräteliste, sonst nach Präfix.
pub fn kind_of(id: &str, devices: &[GuardDevice]) -> DeviceKind {
    if let Some(d) = devices.iter().find(|d| d.id == id) {
        return d.kind.clone();
    }
    if id == "wallbox" || id.starts_with("wallbox:") {
        DeviceKind::Load(LoadKind::Wallbox)
    } else if id.starts_with("heater:") {
        DeviceKind::Load(LoadKind::Heater)
    } else if id.starts_with("eebus:") {
        DeviceKind::Load(LoadKind::Eebus)
    } else {
        DeviceKind::Other("other".to_string())
    }
}

/// Ein Regeltakt (Node `guardStep(st, { resolved, meas, devices, battery, now, assistTargetW })`): verändert nur
/// `st`, liefert Ereignisse, geänderte Grenzen und ob die Decke gesenkt wurde.
pub fn guard_step(st: &mut GuardState, inp: &GuardInput<'_>) -> GuardOutcome {
    let caps_before = st.caps.clone();
    let ceiling_before = st.ceiling_w;
    let assist_before = st.assist.as_ref().map(|a| a.value_w);
    let assist_base_before = st.assist.as_ref().map(|a| a.base_w);
    let mut cx = Ctx {
        st,
        events: Vec::new(),
        forced: Vec::new(),
        restore_new: false,
        now: inp.now_ms,
        wall: inp.wall_now_ms.unwrap_or(inp.now_ms),
    };
    run(&mut cx, inp);

    let mut changed = std::mem::take(&mut cx.forced);
    let mut ids = caps_before.keys();
    for k in cx.st.caps.keys() {
        if !ids.contains(&k) {
            ids.push(k);
        }
    }
    for id in &ids {
        if differs(caps_before.get(id), cx.st.caps.get(id)) {
            add(&mut changed, Changed::Device(kind_of(id, inp.devices)));
        }
    }
    if differs(ceiling_before, cx.st.ceiling_w) {
        add(&mut changed, Changed::Ceiling);
    }
    if differs(cx.st.assist.as_ref().map(|a| a.value_w), assist_before)
        || differs(cx.st.assist.as_ref().map(|a| a.base_w), assist_base_before)
        || (cx.st.assist_restore.is_some() && cx.restore_new)
    {
        add(&mut changed, Changed::BatteryAssist);
    }
    let ceiling_tightened = cx.st.ceiling_w.is_some_and(|c| ceiling_before.is_none_or(|b| c < b));
    GuardOutcome { events: cx.events, changed, ceiling_tightened }
}

/// Rumpf von `guardStep` bis zum Abschluss (jedes `return finish()` in Node ist hier ein `return`).
fn run(cx: &mut Ctx<'_>, inp: &GuardInput<'_>) {
    let r = inp.resolved;
    let now = inp.now_ms;
    let devices = inp.devices;
    let battery = inp.battery;
    let meas = inp.meas;
    let ext_target = inp.assist_target_w.map(|t| jmax(0.0, t));

    if !r.active {
        run_inactive(cx, r, battery, meas, ext_target);
        return;
    }
    // Bei `active` setzt resolve_grid_connection Grenze, Ziel und Decke; JS rechnete mit `null` als 0.
    let limit = r.limit_w.unwrap_or(0.0);
    let target = r.target_w.unwrap_or(0.0);
    let hyst = r.release_hysteresis_w;

    forget_unknown_devices(cx.st, devices);
    let ct = r.ceiling_target_w.or(r.target_w).unwrap_or(0.0);
    if cx.st.ceiling_w.is_none_or(|c| c > ct) {
        cx.st.ceiling_w = Some(ct);
    }

    // --- Fail-safe: Zähler gestört oder veraltet --------------------------------------------------------------------
    if !meas.fresh {
        run_failsafe(cx, inp, target);
        return;
    }
    cx.st.stale = 0;
    if cx.st.failsafe {
        cx.st.failsafe = false;
        cx.events.push(GuardEvent::FailsafeOff);
    }

    let m = measure(cx, r, meas, limit, target);
    check_disobey(cx, devices, now);

    // --- 1. Akku: Decke für positive Netz-Sollwerte -----------------------------------------------------------------
    lower_ceiling(cx, &m, ct, hyst, now);
    let mut pending = pending_device_cuts(&*cx.st, devices, now);
    let bt = track_battery(cx, r, battery, &m, ct, now);
    if !bt.stuck {
        pending += bt.pending;
    }
    if r.battery_native {
        let t = ext_target.map_or(target, |e| jmin(target, e));
        pending += native_battery_step(cx, r, battery, m.total, m.excess, t, m.phases, m.phase_targets);
    }
    let predicted = m.excess - pending;

    // --- 2. Lasten zurücknehmen ---------------------------------------------------------------------------------------
    cx.st.over = if predicted > 0.0 { cx.st.over + 1 } else { 0 };
    if predicted > 0.0 && (cx.st.over >= ENTER_TICKS || m.hard) {
        cut_loads(cx, r, devices, &m, predicted, now);
        return;
    }
    if predicted <= 0.0 {
        cx.st.exhausted = false;
    }

    // --- 3. Freigabe mit Rückschalt-Abstand ---------------------------------------------------------------------------
    release_loads(cx, r, devices, &m, &bt, target, now);
}

/// Messung eines frischen Takts: Gesamt- und Phasenüberschuss über dem Ziel und ob die harte Grenze verletzt ist.
struct Measure {
    total: f64,
    phases: Option<[f64; 3]>,
    max_phase: Option<f64>,
    phase_targets: Option<[f64; 3]>,
    phase_limits: Option<[f64; 3]>,
    excess: f64,
    hard_phase: bool,
    hard: bool,
}

/// Ohne Netzanschluss-Grenze: Zustand zurücksetzen (Akku-Hilfe und Merker bleiben) und höchstens die Akku-Hilfe für das
/// Ziel einer anderen Quelle fahren.
fn run_inactive(cx: &mut Ctx<'_>, r: &GridConnection, battery: &GuardBattery, meas: &GuardMeas, ext_target: Option<f64>) {
    let st = &mut *cx.st;
    if !st.caps.is_empty() || st.ceiling_w.is_some() || st.failsafe {
        cx.events.push(GuardEvent::Off { reason: r.reason.unwrap_or(GridReason::NotSet) });
        let keep = (st.assist.take(), st.assist_restore.take(), st.dis_since);
        *st = GuardState::new();
        (st.assist, st.assist_restore, st.dis_since) = keep;
    }
    // Ohne Netzanschluss-Grenze kann eine andere Quelle (§14a) Akku-Hilfe anfordern — derselbe Regelkreis, nur auf
    // ihr Ziel.
    if let Some(t) = ext_target
        && r.battery_native
    {
        if meas.fresh {
            let total = meas.import_w;
            native_battery_step(cx, r, battery, total, total - t, t, None, None);
        } else {
            cx.st.dis_since = None;
            if cx.st.assist.is_some() && !battery.soc_ok {
                cx.end_assist(AssistEndReason::Soc, true);
            }
        }
        return;
    }
    cx.end_assist(AssistEndReason::Off(r.reason.unwrap_or(GridReason::NotSet)), true);
}

/// Geräte, die es nicht mehr gibt (abgemeldet, ausgeschaltet): Grenze und Merker vergessen.
fn forget_unknown_devices(st: &mut GuardState, devices: &[GuardDevice]) {
    let known = |id: &str| devices.iter().any(|d| d.id == id);
    for id in st.caps.keys() {
        if !known(&id) {
            st.caps.remove(&id);
            st.cap_at.remove(&id);
        }
    }
    for m in [&mut st.cut_from, &mut st.disobey, &mut st.reassert_at] {
        for id in m.keys() {
            if !known(&id) {
                m.remove(&id);
            }
        }
    }
}

/// Takt ohne frische Messung: nach `FAILSAFE_TICKS` Takten Geräte auf ihre letzte Leistung einfrieren und die Akku-Decke
/// danach begrenzen. Der Aufrufer verlässt danach den ganzen Takt.
fn run_failsafe(cx: &mut Ctx<'_>, inp: &GuardInput<'_>, target: f64) {
    let r = inp.resolved;
    let devices = inp.devices;
    let battery = inp.battery;
    let meas = inp.meas;
    let st = &mut *cx.st;
    st.stale += 1;
    st.over = 0;
    st.under_since = None;
    st.ceiling_under_since = None;
    if st.stale < FAILSAFE_TICKS && !st.failsafe {
        return;
    }
    let entering = !st.failsafe;
    if entering {
        st.failsafe = true;
        let reason = meas.reason.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| "meter_unknown".to_string());
        cx.events.push(GuardEvent::FailsafeOn { reason });
    }
    let mut frozen_w = 0.0;
    for d in devices {
        let cap = cx.st.caps.get(&d.id);
        // Ohne Leistungsmeldung: nicht stoppen — eine Grenze bleibt, wie sie ist; ohne Grenze bleibt
        // das Gerät frei. Für die Akku-Decke zählt vorsichtig seine Grenze bzw. Höchstleistung.
        let Some(cur_raw) = d.current_w else {
            frozen_w += cap.unwrap_or_else(|| jmax(0.0, d.max_w));
            continue;
        };
        let cur = jmax(0.0, cur_raw);
        // Auf 100 W aufrunden: ein laufendes Gerät wird durch das Einfrieren nicht umgestellt, nur nicht mehr steigen. Eingefroren wird
        // einmal: Ein Auto zieht stets etwas weniger als angeboten, eine nachgeführte Grenze drückte es Takt für Takt bis zum Stopp. Aus
        // demselben Grund bekommt ein Gerät, das gerade zieht, mindestens seine Mindestleistung. Nur darunter darf es also noch bis zur
        // Mindestleistung steigen (ein Auto mit 3680 W bekommt 4140 W): Darunter liefe es gar nicht.
        let cur_up = (cur / STEP_W).ceil() * STEP_W;
        let cur_up = if cur > 0.0 { jmax(cur_up, d.min_w) } else { cur_up };
        let next = match cap {
            None => cur_up,
            Some(c) if entering => jmin(c, cur_up),
            Some(c) => c,
        };
        if cap.is_none() {
            cx.st.cut_from.set(&d.id, cur);
        }
        if cap.is_none_or(|c| next < c) {
            cx.set_cap(d, next);
        }
        frozen_w += cx.st.caps.get(&d.id).unwrap_or(next);
    }
    let fs_ceiling = down(jmax(0.0, target - r.base_load_w - frozen_w));
    if cx.st.ceiling_w.is_some_and(|c| fs_ceiling < c) {
        cx.st.ceiling_w = Some(fs_ceiling);
    }
    // Akku-Hilfe im Fail-safe stehen lassen; ist der Ladestand nicht ok, gilt die eigene Freigabe nicht weiter.
    cx.st.dis_since = None;
    if cx.st.assist.is_some() && !battery.soc_ok {
        cx.end_assist(AssistEndReason::Soc, true);
    }
}

/// Wie weit die Phasen `sub` (Ziel bzw. Decke je Phase) in Gesamt-Watt überschreiten (eine dreiphasige Last um x senken
/// senkt jede Phase um x/3); ohne Phasenmessung `None`.
fn phase_excess_over(phases: Option<[f64; 3]>, sub: &[f64; 3]) -> Option<f64> {
    phases.map(|p| 3.0 * max_all((0..3).map(|i| p[i] - sub[i])))
}

/// Gesamt- und Phasenüberschuss aus der frischen Messung; meldet fehlende Phasenwerte einmal.
fn measure(cx: &mut Ctx<'_>, r: &GridConnection, meas: &GuardMeas, limit: f64, target: f64) -> Measure {
    let total = meas.import_w;
    let phase_on = r.phase_target_w.is_some();
    let phases = if phase_on { meas.phases_w } else { None };
    if phase_on && phases.is_none() && !cx.st.phases_missing {
        cx.st.phases_missing = true;
        cx.events.push(GuardEvent::PhasesMissing);
    } else if phases.is_some() {
        cx.st.phases_missing = false;
    }
    let max_phase = phases.map(max_all);
    // Je Phase gegen ihre eigene Grenze; in Gesamt-Watt (eine dreiphasige Last um x senken senkt jede Phase um x/3).
    let phase_targets = phases.map(|_| r.phase_targets_w.unwrap_or([r.phase_target_w.unwrap_or(0.0); 3]));
    let phase_limits = phases.map(|_| r.phase_limits_w.unwrap_or([r.phase_limit_w.unwrap_or(0.0); 3]));
    let phase_excess = phase_targets.as_ref().and_then(|t| phase_excess_over(phases, t));
    let excess = jmax(total - target, phase_excess.unwrap_or(f64::NEG_INFINITY));
    let hard_phase = match (phases, phase_limits) {
        (Some(p), Some(l)) => (0..3).any(|i| p[i] > l[i]),
        _ => false,
    };
    let hard = total > limit || hard_phase;
    Measure { total, phases, max_phase, phase_targets, phase_limits, excess, hard_phase, hard }
}

/// Ungehorsam: Wallbox zieht trotz Deckel deutlich mehr (Christin 07.11.2026: Grenze nie überschreiten) — nach
/// `DISOBEY_TICKS` Takten die Grenze erneut setzen lassen.
fn check_disobey(cx: &mut Ctx<'_>, devices: &[GuardDevice], now: f64) {
    for d in devices.iter().filter(|x| x.kind == DeviceKind::Load(LoadKind::Wallbox)) {
        let st = &mut *cx.st;
        let cap = st.caps.get(&d.id);
        let skip = match (cap, d.current_w) {
            (Some(cap), Some(cur)) => now - get0(&st.cap_at, &d.id) <= OBEY_MS || cur <= cap + jmax(DISOBEY_TOL_W, cap * 0.1),
            _ => true,
        };
        if skip {
            st.disobey.remove(&d.id);
            continue;
        }
        let (Some(cap), Some(cur)) = (cap, d.current_w) else { continue };
        let n = get0(&st.disobey, &d.id) + 1.0;
        st.disobey.set(&d.id, n);
        if n < f64::from(DISOBEY_TICKS) || now - get0(&st.reassert_at, &d.id) < REASSERT_MS {
            continue;
        }
        st.reassert_at.set(&d.id, now);
        st.disobey.set(&d.id, 0.0);
        add(&mut cx.forced, Changed::Device(d.kind.clone()));
        cx.events.push(GuardEvent::Reassert {
            id: d.id.clone(),
            kind: d.kind.clone(),
            name: d.name.clone(),
            cap_w: cap,
            current_w: math_round(cur),
        });
    }
}

/// Akku-Decke für positive Netz-Sollwerte: sofort senken, mit Rückschalt-Abstand wieder anheben.
fn lower_ceiling(cx: &mut Ctx<'_>, m: &Measure, ct: f64, hyst: f64, now: f64) {
    // Je Phase dieselbe Einregel-Reserve wie gesamt (ein Drittel der Toleranz unter der harten Phasengrenze).
    let phase_ceil_targets = match (m.phase_targets, m.phase_limits) {
        (Some(t), Some(l)) => Some(std::array::from_fn::<f64, 3, _>(|i| jmin(t[i], l[i] - math_round(BATTERY_TRACK_TOLERANCE_W / 3.0)))),
        _ => None,
    };
    let phase_excess_ceil = phase_ceil_targets.as_ref().and_then(|t| phase_excess_over(m.phases, t));
    let desired = phase_excess_ceil.map_or(ct, |e| jmin(ct, m.total - e));
    let st = &mut *cx.st;
    let ceiling = st.ceiling_w.unwrap_or(ct);
    if desired < ceiling {
        st.ceiling_w = Some(down(jmax(0.0, desired)));
        st.ceiling_under_since = None;
    } else if ceiling < ct {
        // Luft: Rückschalt-Abstand über der Decke, oder die volle Decke ist erreichbar.
        let roomy = desired >= ceiling + hyst || desired >= ct;
        if !roomy {
            st.ceiling_under_since = None;
        } else if st.ceiling_under_since.is_none() {
            st.ceiling_under_since = Some(now);
        }
        if st.ceiling_under_since.is_some_and(|s| now - s >= RELEASE_MS) {
            let raised = if desired >= ct { ct } else { down(desired - hyst) };
            st.ceiling_w = Some(jmin(ct, jmax(ceiling, raised)));
            st.ceiling_under_since = None;
        }
    }
}

/// Was gleich ohnehin wegfällt: Geräte mit frischem Befehl, die noch über ihrer Grenze liegen (nur Gemessenes).
fn pending_device_cuts(st: &GuardState, devices: &[GuardDevice], now: f64) -> f64 {
    let mut pending = 0.0;
    for d in devices {
        let Some(cap) = st.caps.get(&d.id) else { continue };
        if now - get0(&st.cap_at, &d.id) > OBEY_MS {
            continue;
        }
        let Some(cur) = d.current_w else { continue };
        let bound = st.cut_from.get(&d.id).unwrap_or(d.measured_w.unwrap_or(f64::NAN));
        let seen = d.measured_w.map_or(cur, |m| jmin(m, bound));
        pending += jmax(0.0, jmax(cur, seen) - cap);
    }
    pending
}

/// Netz-Ladung des Akkus in diesem Takt (Sollwert-Decke) samt „hängt“-Erkennung.
struct BatteryTrack {
    charge_w: f64,
    /// Zuletzt geschriebener Netz-Sollwert, auf die Decke gekappt (nur wenn der Akku unterstützt und positiv).
    sp: Option<f64>,
    /// Ladung, die der Akku gleich zurücknimmt.
    pending: f64,
    stuck: bool,
}

/// Folgt der Akku seinem Netz-Sollwert? Pflegt `battery_pending_since`/`battery_stuck_*` und meldet „folgt doch“.
fn track_battery(cx: &mut Ctx<'_>, r: &GridConnection, battery: &GuardBattery, m: &Measure, ct: f64, now: f64) -> BatteryTrack {
    let (total, excess, hard, hard_phase) = (m.total, m.excess, m.hard, m.hard_phase);
    let charge_w = if r.battery_supported { jmax(0.0, battery.charge_w) } else { 0.0 };
    let ceiling_now = cx.st.ceiling_w.unwrap_or(ct);
    let sp = battery.setpoint_w.filter(|s| r.battery_supported && *s > 0.0).map(|s| jmin(s, ceiling_now));
    // Der Multi senkt seine Ladung binnen Sekunden auf den Sollwert; kleine Abweichung = Einregeln, größere länger als
    // die Frist = „hängt“ (zählt weder als „gleich weg“ noch als Luft).
    let gap = sp.map_or(0.0, |s| jmax(0.0, total - s));
    let battery_pending = if sp.is_some() { jmin(charge_w, gap) } else { 0.0 };
    {
        let st = &mut *cx.st;
        if sp.is_none() || charge_w <= 0.0 || st.battery_stuck_at.is_some_and(|t| now - t > BATTERY_STUCK_HOLD_MS) {
            st.battery_stuck_at = None;
            st.battery_stuck_charge_w = None;
        }
        // Folgt der Akku doch? Ladung stieg seit dem Hängen deutlich, Bezug auf dem Sollwert.
        let stuck_charge = or_zero(st.battery_stuck_charge_w.unwrap_or(0.0));
        if st.battery_stuck_at.is_some() && gap <= BATTERY_TRACK_TOLERANCE_W && charge_w >= stuck_charge + BATTERY_FOLLOW_EVIDENCE_W {
            cx.events.push(GuardEvent::BatteryFollows { charge_w: math_round(charge_w), stuck_charge_w: math_round(stuck_charge) });
            st.battery_stuck_at = None;
            st.battery_stuck_charge_w = None;
            st.battery_pending_since = None;
        }
        // Eine harte PHASEN-Überschreitung zählt immer.
        if (gap > BATTERY_TRACK_TOLERANCE_W || hard_phase) && battery_pending > 0.0 && excess > 0.0 {
            let since = *st.battery_pending_since.get_or_insert(now);
            let obey_ms = if hard { BATTERY_OBEY_MS } else { BATTERY_OBEY_SOFT_MS };
            if st.battery_stuck_at.is_none() && now - since > obey_ms {
                st.battery_stuck_at = Some(now);
                st.battery_stuck_charge_w = Some(charge_w);
            }
        } else {
            st.battery_pending_since = None;
        }
    }
    let stuck = cx.st.battery_stuck_at.is_some();
    BatteryTrack { charge_w, sp, pending: battery_pending, stuck }
}

/// Lasten in der eingestellten Reihenfolge zurücknehmen, bis der vorhergesagte Überschuss `predicted` gedeckt ist.
/// Der Takt endet danach (Aufrufer).
fn cut_loads(cx: &mut Ctx<'_>, r: &GridConnection, devices: &[GuardDevice], m: &Measure, predicted: f64, now: f64) {
    let (total, excess) = (m.total, m.excess);
    let mut rest = predicted;
    let mut cut_unknown = false;
    for kind in r.order {
        for d in devices.iter().filter(|x| x.kind == DeviceKind::Load(kind)) {
            if rest <= 0.0 {
                break;
            }
            let cap = cx.st.caps.get(&d.id);
            // Ohne Leistungsmeldung vorsichtig annehmen, dass es seine Grenze bzw. Höchstleistung zieht
            // (Gesamtprüfung 6, P1).
            let measured = d.current_w.is_some();
            let cur = d.current_w.map_or_else(|| cap.unwrap_or(d.max_w), |c| jmax(0.0, c));
            let draw = cap.map_or(cur, |c| jmin(cur, c));
            if draw <= 0.0 {
                continue;
            }
            let mut next = jmax(0.0, down(draw - rest));
            if next < d.min_w {
                next = 0.0;
            }
            if cap.is_some_and(|c| next >= c) {
                continue;
            }
            cx.set_cap(d, next);
            let before = get0(&cx.st.cut_from, &d.id);
            cx.st.cut_from.set(&d.id, jmax(before, draw));
            // Ohne Leistungsmeldung zählt die Kürzung nicht gegen den Überschuss.
            if measured {
                rest -= draw - next;
            } else {
                cut_unknown = true;
            }
            cx.events.push(GuardEvent::Cut {
                id: d.id.clone(),
                kind: d.kind.clone(),
                name: d.name.clone(),
                from_w: math_round(draw),
                cap_w: next,
                import_w: math_round(total),
                max_phase_w: m.max_phase.map(math_round),
                excess_w: math_round(excess),
                power_unknown: !measured,
            });
        }
    }
    let st = &mut *cx.st;
    st.over = 0;
    st.under_since = None;
    st.last_cut_at = now;
    // Erschöpft: nichts Steuerbares mehr übrig (nicht sicher, wenn gerade ein Gerät ohne Messwert gekürzt wurde).
    if rest > 0.0 && !cut_unknown && !st.exhausted {
        st.exhausted = true;
        cx.events.push(GuardEvent::Exhausted { rest_w: math_round(rest), import_w: math_round(total) });
    }
}

/// Passt zusätzliche Leistung eines Geräts auf die Phasen? Rechnet mit der Entlastung durch den Akku (`battery_yields`).
struct PhaseFit {
    phases: Option<[f64; 3]>,
    phase_limit_each: Option<[f64; 3]>,
    battery_phases: Option<BatteryPhases>,
    battery_yields: f64,
}

impl PhaseFit {
    /// Passt zusätzliche Leistung x eines Geräts auf jede Phase? Dreiphasig x/3 je Phase, einphasig x auf einer
    /// UNBEKANNTEN Phase (jede wird geprüft). Der Akku gibt höchstens x ab, nur auf seinen Phasen.
    fn fits(&self, x: f64, three: bool) -> bool {
        let (Some(p), Some(lim)) = (self.phases, self.phase_limit_each) else { return true };
        let relief = if self.battery_phases.is_some() { jmin(self.battery_yields, x) } else { 0.0 };
        let rel = match self.battery_phases {
            Some(BatteryPhases::Three) => [relief / 3.0; 3],
            other => [BatteryPhases::L1, BatteryPhases::L2, BatteryPhases::L3].map(|l| if other == Some(l) { relief } else { 0.0 }),
        };
        let placements: &[[f64; 3]] = if three { &[[x / 3.0; 3]] } else { &[[x, 0.0, 0.0], [0.0, x, 0.0], [0.0, 0.0, x]] };
        placements.iter().all(|add| (0..3).all(|i| p[i] + add[i] - rel[i] <= lim[i]))
    }

    /// Obere Schranke für ein passendes x: die Bedingung von `fits` je Phase nach x umgestellt (Entlastung
    /// min(battery_yields, x)). Mit d = Luft der Phase (lim − p): dreiphasiges Gerät x ≤ 3·d + Entlastung der Phase;
    /// einphasiges Gerät muss auf JEDER Phase passen – auf seiner Phase x − rel(x) ≤ d, bei dreiphasiger Entlastung
    /// also x ≤ 1,5·d (solange x ≤ battery_yields) bzw. x ≤ d + battery_yields/3. NaN = es passt nie etwas.
    fn bound(&self, three: bool) -> f64 {
        let (Some(p), Some(lim)) = (self.phases, self.phase_limit_each) else { return f64::INFINITY };
        let by = jmax(0.0, self.battery_yields);
        let per_phase = |i: usize| -> f64 {
            let d = lim[i] - p[i];
            let phase = [BatteryPhases::L1, BatteryPhases::L2, BatteryPhases::L3][i];
            let own = match self.battery_phases {
                None => 0.0,
                Some(BatteryPhases::Three) => by / 3.0,
                Some(l) if l == phase => by,
                Some(_) => 0.0,
            };
            match (three, self.battery_phases) {
                (true, _) => 3.0 * (d + own),
                // einphasig auf dieser Phase, dreiphasige Entlastung: x − min(by, x)/3 ≤ d
                (false, Some(BatteryPhases::Three)) => {
                    if d <= 2.0 * by / 3.0 {
                        1.5 * d
                    } else {
                        d + by / 3.0
                    }
                }
                (false, _) => d + own,
            }
        };
        (0..3).map(per_phase).fold(f64::INFINITY, jmin)
    }

    /// Größtes x ≤ limit, das auf alle Phasen passt (nicht monoton, daher in Schritten absuchen).
    fn max_fit(&self, limit: f64, three: bool) -> f64 {
        if self.phases.is_none() {
            return limit;
        }
        let mut k = jmax(0.0, (limit / STEP_W).floor());
        // Abweichung (P5-10): unendliche oder nicht mehr in 1er-Schritten zählbare Luft (≥ 2^53 Schritte, nur aus
        // unsinnigen Messwerten) → keine Freigabe; Node sucht dann endlos.
        if !k.is_finite() || k >= 9_007_199_254_740_992.0 {
            return 0.0;
        }
        // Node beginnt bei `limit`; alles über der Schranke passt nie – Rust beginnt knapp darüber (gleiches Ergebnis,
        // Rundungsreserve zwei Schritte, aber ohne Millionen erfolgloser Versuche bei riesiger Luft).
        let bound = self.bound(three);
        if bound.is_nan() {
            return 0.0;
        }
        if bound.is_finite() {
            k = jmin(k, jmax(0.0, (bound / STEP_W).floor() + 2.0));
        }
        // Sicherheitsnetz: höchstens MAX_SEARCH_W / STEP_W Versuche (mit der Schranke sind es sonst wenige);
        // reicht das nicht, keine Freigabe.
        let mut tries = 0.0;
        while k > 0.0 && tries < MAX_SEARCH_W / STEP_W {
            if self.fits(k * STEP_W, three) {
                return k * STEP_W;
            }
            k -= 1.0;
            tries += 1.0;
        }
        0.0
    }
}

/// Freigabe mit Rückschalt-Abstand: nach `RELEASE_MS` Luft und `HOLD_AFTER_CUT_MS` seit dem letzten Eingriff ein
/// gedeckeltes Gerät anheben oder ganz freigeben.
fn release_loads(cx: &mut Ctx<'_>, r: &GridConnection, devices: &[GuardDevice], m: &Measure, bt: &BatteryTrack, target: f64, now: f64) {
    let total = m.total;
    let hyst = r.release_hysteresis_w;
    let capped: Vec<&GuardDevice> = devices.iter().filter(|d| cx.st.caps.get(&d.id).is_some()).collect();
    if capped.is_empty() {
        cx.st.under_since = None;
        return;
    }
    // Lädt der Akku gerade aus dem Netz, ist seine Ladung freie Leistung für die Geräte.
    let battery_yields = if bt.sp.is_some() && !bt.stuck { bt.charge_w } else { 0.0 };
    let headroom = target - total + battery_yields;
    let fit = PhaseFit {
        phases: m.phases,
        phase_limit_each: m.phase_targets.map(|t| t.map(|x| x - math_round(hyst / 3.0))),
        battery_phases: r.battery_phases,
        battery_yields,
    };
    // Luft zählt nur, wenn auch jede Phase ihren Rückschalt-Abstand hat. Den Mindeststrom braucht
    // nur ein pausiertes Gerät.
    let give_now = headroom - hyst;
    let need_w = |d: &GuardDevice| if d.current_w.is_some_and(|c| c > 0.0) { STEP_W } else { jmax(STEP_W, d.min_w) };
    let phases_roomy = m.phases.is_none() || capped.iter().any(|d| fit.max_fit(give_now, d.three_phase) >= need_w(d));
    if headroom >= hyst && phases_roomy {
        cx.st.under_since.get_or_insert(now);
    } else {
        cx.st.under_since = None;
    }
    match cx.st.under_since {
        Some(u) if now - u >= RELEASE_MS && now - cx.st.last_cut_at >= HOLD_AFTER_CUT_MS => {}
        _ => return,
    }
    cx.st.under_since = None;
    release_step(cx, r, &capped, &fit, headroom - hyst, total);
}

/// Ein Gerät je Schritt (zuletzt gekürzt, zuerst frei): ganz freigeben oder die Grenze um die Luft anheben.
fn release_step(cx: &mut Ctx<'_>, r: &GridConnection, capped: &[&GuardDevice], fit: &PhaseFit, give: f64, total: f64) {
    for kind in r.order.iter().rev() {
        for d in capped.iter().filter(|x| x.kind == DeviceKind::Load(*kind)) {
            let Some(cap) = cx.st.caps.get(&d.id) else { continue };
            // Grundlage ist, was das Gerät gerade WIRKLICH zieht (ohne Meldung 0).
            let draw_now = jmin(cap, d.current_w.map_or(0.0, |c| jmax(0.0, c)));
            // Volle Freigabe erst, wenn die Leistung VOR dem ersten Eingriff Platz hat (Gesamtprüfung 7, P1).
            let full_w = jmax(d.max_w, get0(&cx.st.cut_from, &d.id));
            let give_dev = fit.max_fit(give, d.three_phase);
            if give_dev.is_nan() || give_dev <= 0.0 {
                continue;
            }
            let release = |cx: &mut Ctx<'_>| {
                cx.st.caps.remove(&d.id);
                cx.st.cap_at.remove(&d.id);
                cx.st.cut_from.remove(&d.id);
                cx.events.push(GuardEvent::Release {
                    id: d.id.clone(),
                    kind: d.kind.clone(),
                    name: d.name.clone(),
                    import_w: math_round(total),
                });
            };
            // Zog beim Deckeln nichts: ganz freigeben statt per Teil-Deckel einen Ladebefehl auszulösen — erst mit Luft
            // für den Mindeststrom.
            if draw_now == 0.0 && cx.st.cut_from.get(&d.id).is_some_and(|c| c == 0.0) && give_dev >= d.min_w {
                release(cx);
                return;
            }
            // Pausiert und zu wenig Luft für den Mindeststrom: nicht anlaufen lassen.
            if draw_now == 0.0 && give_dev < d.min_w {
                continue;
            }
            let next = jmax(cap, draw_now + give_dev);
            // Gerundet ohne Zuwachs: Schritt nicht verbrauchen, nächstes Gerät.
            if draw_now + give_dev < full_w && down(next) <= cap {
                continue;
            }
            if full_w.is_nan() || full_w <= 0.0 || draw_now + give_dev >= full_w {
                release(cx);
            } else {
                let w = down(next);
                cx.set_cap(d, w);
                cx.events.push(GuardEvent::Raise {
                    id: d.id.clone(),
                    kind: d.kind.clone(),
                    name: d.name.clone(),
                    cap_w: w,
                    import_w: math_round(total),
                });
            }
            return;
        }
    }
}

/// Überschuss und Entlastung, wenn der Akku x W entlädt (Node-Closures `excessAfterT`, `relief`, `excessIfLess` aus
/// `nativeBatteryStep`).
struct NativeCalc<'a> {
    r: &'a GridConnection,
    total: f64,
    excess: f64,
    target: f64,
    phases: Option<[f64; 3]>,
    phase_targets: Option<[f64; 3]>,
}

impl NativeCalc<'_> {
    /// Bedarf je Phase: wie weit muss der Akku entladen, damit Gesamt- und Phasenziel halten? Unbekannte Akku-Phasen:
    /// dreiphasig angenommen (Bedarf); als „gleich weg“ zählt dann nur die Entlastung der Summe.
    fn excess_after_t(&self, x: f64, mode: Option<BatteryPhases>, tgt: f64) -> f64 {
        let tot = self.total - x - tgt;
        let (Some(p), Some(pt)) = (self.phases, self.phase_targets) else { return tot };
        let rel = match mode {
            Some(BatteryPhases::Three) => [x / 3.0; 3],
            m => [BatteryPhases::L1, BatteryPhases::L2, BatteryPhases::L3].map(|l| if m == Some(l) { x } else { 0.0 }),
        };
        jmax(tot, 3.0 * max_all((0..3).map(|i| p[i] - rel[i] - pt[i])))
    }

    fn excess_after(&self, x: f64, mode: Option<BatteryPhases>) -> f64 {
        self.excess_after_t(x, mode, self.target)
    }

    /// Gegen die Netzanschluss-Grenze (was den Lasten erspart bleibt). Ohne Grenze rechnet Node mit `null` = 0.
    fn relief(&self, x: f64) -> f64 {
        let grid_target = self.r.target_w.unwrap_or(0.0);
        jmax(0.0, self.excess - self.excess_after_t(x, self.r.battery_phases, grid_target))
    }

    /// Überschuss, wenn der Akku x W WENIGER abgibt — bei unbekannten Akku-Phasen der ungünstigste Fall.
    fn excess_if_less(&self, x: f64) -> f64 {
        match self.r.battery_phases {
            Some(m) => self.excess_after(-x, Some(m)),
            None => max_all(
                [BatteryPhases::Three, BatteryPhases::L1, BatteryPhases::L2, BatteryPhases::L3].map(|m| self.excess_after(-x, Some(m))),
            ),
        }
    }
}

/// Akku zuerst (Nicht-Victron), ein Takt mit frischer Messung (Node `nativeBatteryStep`) — ändert `st.assist` und
/// liefert, wie viel Überschuss der Akku gleich übernimmt (W).
///
/// `target`: Ziel der Akku-Hilfe (Netzanschluss oder strengere Anforderung); `excess`: Überschuss über der
/// Netzanschluss-Grenze (für „gleich weg“ bei den Lasten).
#[allow(clippy::too_many_arguments)]
fn native_battery_step(
    cx: &mut Ctx<'_>,
    r: &GridConnection,
    b: &GuardBattery,
    total: f64,
    excess: f64,
    target: f64,
    phases: Option<[f64; 3]>,
    phase_targets: Option<[f64; 3]>,
) -> f64 {
    let now = cx.now;
    let soc_ok = b.soc_ok;
    let dis = jmax(0.0, b.discharge_w);
    let max_w = jmax(0.0, jmin(MAX_BATTERY_DISCHARGE_W, b.max_w));
    let known = b.limit_w;

    native_follow_request(cx, b);

    let calc = NativeCalc { r, total, excess, target, phases, phase_targets };
    let a_excess = calc.excess_after(0.0, Some(BatteryPhases::Three));

    // 2. Anheben.
    if a_excess > 0.0 {
        cx.st.dis_since.get_or_insert(now);
    } else {
        cx.st.dis_since = None;
    }
    if a_excess > 0.0 && soc_ok && r.battery.discharge {
        native_raise(cx, r, b, &calc, a_excess, dis, max_w);
    }

    // 3. Was der Akku gleich übernimmt (BATTERY_OBEY_MS ab Beginn des Überschusses bzw. dem letzten Anheben).
    let mut pending_w = 0.0;
    if soc_ok && cx.st.dis_since.is_some_and(|s| now - s <= BATTERY_OBEY_MS) {
        let cap = cx.st.assist.as_ref().map_or_else(|| known.filter(|k| *k >= 0.0).unwrap_or(max_w), |a| a.value_w);
        pending_w = calc.relief(jmax(0.0, jmin(cap, max_w) - dis));
    }

    native_lower(cx, &calc, a_excess, dis);
    pending_w
}

/// Schritt 1: Wunsch einer anderen Quelle: er ist der neue Rückkehrwert. Eine Vorgabe auf oder über der Hilfe beendet sie
/// ohne Rückschreiben — erst, wenn sie im Gerät steht. Ohne ok-Ladestand endet die Hilfe.
fn native_follow_request(cx: &mut Ctx<'_>, b: &GuardBattery) {
    if let (Some(a), Some(req)) = (cx.st.assist.as_mut(), b.request.as_ref())
        && req.seq > or_zero(a.seq)
    {
        a.base_w = req.requested_w;
        if req.clamped {
            a.seq = req.seq;
        } else if b.last_write_w.is_some_and(|lw| lw == req.requested_w) {
            a.seq = req.seq;
            cx.end_assist(AssistEndReason::Superseded, false);
        }
    }
    if cx.st.assist.is_some() && !b.soc_ok {
        cx.end_assist(AssistEndReason::Soc, true);
    }
}

/// Kleinste Entladung, die das Ziel hält; reicht der Akku nicht, die kleinste mit der größten Entlastung.
/// In 100-W-Schritten, die Restleistung als letzter Punkt.
fn native_discharge_need_w(calc: &NativeCalc<'_>, mode: Option<BatteryPhases>, room: f64) -> f64 {
    let mut need = None;
    let mut best = calc.excess_after(0.0, mode);
    let mut best_x = 0.0;
    let mut steps = Vec::new();
    let mut x = 0.0;
    while x < room {
        steps.push(x);
        x += STEP_W;
    }
    steps.push(room);
    for x in steps {
        let e = calc.excess_after(x, mode);
        if e <= 0.0 {
            need = Some(x);
            break;
        }
        if e < best - 1e-9 {
            best = e;
            best_x = x;
        }
    }
    need.unwrap_or(best_x)
}

/// Schritt 2: Anheben der Akku-Hilfe (nur bei Überschuss, ok-Ladestand und erlaubter Entladung): neue Hilfe starten, die
/// laufende anheben oder die aus dem letzten Lauf weiterführen.
fn native_raise(cx: &mut Ctx<'_>, r: &GridConnection, b: &GuardBattery, calc: &NativeCalc<'_>, a_excess: f64, dis: f64, max_w: f64) {
    let now = cx.now;
    let known = b.limit_w;
    // Nach einem Neustart steht noch der Rückkehrwert aus dem Merker an: er bleibt der Wert davor.
    let pending_base = if cx.st.assist.is_none() { cx.st.assist_restore.and_then(|x| x.value_w).filter(|v| v.is_finite()) } else { None };
    let known_cap = known.filter(|k| *k >= 0.0);
    let base = cx.st.assist.as_ref().map_or(pending_base.or(known_cap), |a| Some(a.base_w));
    let Some(base) = base else { return };
    let current = match &cx.st.assist {
        Some(a) => a.value_w,
        None if known == Some(-1.0) => f64::INFINITY,
        None => known_cap.unwrap_or(base),
    };
    let room = jmax(0.0, max_w - dis);
    let mode = Some(r.battery_phases.unwrap_or(BatteryPhases::Three));
    let need = native_discharge_need_w(calc, mode, room);
    let want = if need > 0.0 { assist_value_w(need, dis, max_w) } else { current };
    let seq0 = b.request.map_or(0.0, |q| or_zero(q.seq));
    let assist_event = |base_w: f64| GuardEvent::Assist {
        value_w: want,
        base_w,
        discharge_w: math_round(dis),
        excess_w: math_round(a_excess),
        import_w: math_round(calc.total),
        target_w: math_round(calc.target),
    };
    if let Some(pb) = pending_base.filter(|_| cx.st.assist.is_none() && current.is_finite()) {
        // Hilfe aus dem letzten Lauf weiterführen statt erst zurückzuschreiben.
        cx.st.assist = Some(Assist {
            value_w: jmax(want, current),
            base_w: pb,
            since: cx.wall,
            raised_at: now,
            seq: seq0,
            room_since: None,
            lower_since: None,
        });
        cx.st.assist_restore = None;
        cx.st.dis_since = Some(now);
        if want > current {
            cx.events.push(assist_event(pb));
        }
    } else if want > current {
        match cx.st.assist.as_mut() {
            None => {
                cx.st.assist = Some(Assist {
                    value_w: want,
                    base_w: base,
                    since: cx.wall,
                    raised_at: now,
                    seq: seq0,
                    room_since: None,
                    lower_since: None,
                })
            }
            Some(a) => {
                a.value_w = want;
                a.raised_at = now;
                a.room_since = None;
                a.lower_since = None;
            }
        }
        cx.st.dis_since = Some(now); // neue Chance für den Akku
        cx.events.push(assist_event(base));
    }
}

/// Schritt 4: Zurücknehmen (in Stufen). Solange eine Last gedrosselt ist, hilft der Akku weiter (umgekehrte Reihenfolge des
/// Eingriffs). Je Phase gerechnet.
fn native_lower(cx: &mut Ctx<'_>, calc: &NativeCalc<'_>, a_excess: f64, dis: f64) {
    let now = cx.now;
    let total = calc.total;
    let capped = !cx.st.caps.is_empty();
    let hyst = calc.r.release_hysteresis_w;
    match cx.st.assist.as_mut() {
        Some(a) if a_excess <= 0.0 && !capped => {
            let portion = jmax(0.0, dis - jmax(0.0, a.base_w));
            if calc.excess_if_less(portion) <= -hyst {
                a.lower_since = None;
                let room_since = *a.room_since.get_or_insert(now);
                if now - room_since >= RELEASE_MS && now - a.raised_at >= HOLD_AFTER_CUT_MS {
                    cx.end_assist(AssistEndReason::BelowLimit, true);
                }
            } else {
                a.room_since = None;
                // Größte Rücknahme, nach der Gesamt- und Phasenziel noch den Rückschalt-Abstand haben.
                let mut less = 0.0;
                let mut x = STEP_W;
                // Abweichung (P5-10): Node sucht bis `portion`; über MAX_SEARCH_W (≈ 105 MW, nur aus unsinnigen
                // Messwerten) endet die Suche dort statt nach Billionen Schritten.
                while x <= portion && x <= MAX_SEARCH_W {
                    if calc.excess_if_less(x) <= -hyst {
                        less = x;
                    } else {
                        break;
                    }
                    x += STEP_W;
                }
                let lower_to = up(dis - less);
                if less > 0.0 && lower_to <= a.value_w - hyst {
                    let lower_since = *a.lower_since.get_or_insert(now);
                    if now - lower_since >= RELEASE_MS {
                        let next = jmax(jmax(0.0, a.base_w), lower_to);
                        a.lower_since = None;
                        if next <= a.base_w {
                            cx.end_assist(AssistEndReason::BelowLimit, true);
                        } else {
                            a.value_w = next;
                            let base_w = a.base_w;
                            cx.events.push(GuardEvent::AssistLower { value_w: next, base_w, import_w: math_round(total) });
                        }
                    }
                } else {
                    a.lower_since = None;
                }
            }
        }
        Some(a) => {
            a.room_since = None;
            a.lower_since = None;
        }
        None => {}
    }
}

/// Obergrenze der schrittweisen Suche bei der Rücknahme der Akku-Hilfe: 2^20 Schritte zu 100 W (≈ 105 MW) – weit über
/// jeder Anlage; schützt vor einer endlosen Suche bei unsinnigen Messwerten.
const MAX_SEARCH_W: f64 = 1_048_576.0 * STEP_W;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idmap_wie_js_objekt() {
        let mut m = IdMap::new();
        m.set("wallbox", 1.0);
        m.set("heater:h1", 2.0);
        m.set("7", 3.0);
        m.set("wallbox", 4.0);
        assert_eq!(m.keys(), ["7", "wallbox", "heater:h1"], "Index-Schlüssel zuerst, Überschreiben behält die Stelle");
        m.remove("wallbox");
        m.set("wallbox", 5.0);
        assert_eq!(m.keys(), ["7", "heater:h1", "wallbox"], "gelöscht und neu = hinten");
    }

    #[test]
    fn geraeteart_aus_id() {
        assert_eq!(kind_of("wallbox:2", &[]), DeviceKind::Load(LoadKind::Wallbox));
        assert_eq!(kind_of("heater:a", &[]), DeviceKind::Load(LoadKind::Heater));
        assert_eq!(kind_of("eebus:x", &[]), DeviceKind::Load(LoadKind::Eebus));
        assert_eq!(kind_of("pumpe", &[]).as_str(), "other");
    }
}
