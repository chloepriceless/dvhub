//! Zustandsmaschine der Netzseite (EEBUS LPC / LPP) – Node `services/eebus/limit-state.js` @84694cce.
//!
//! Fünf Zustände nach den Anwendungsfällen „Limitation of Power Consumption/Production“ plus `disabled` (keine
//! gekoppelte Steuerbox, nie Failsafe):
//! `init` → `unlimited_controlled` / `limited` → `failsafe` (Herzschlag 120 s weg) → `unlimited_autonomous`.
//!
//! Rein funktional: jeder Aufruf bekommt Wanduhr und monotone Uhr ([`Now`]). Abstände (Failsafe-Dauer, 120-s-Frist,
//! Reihenfolge „neue Grenze nach Failsafe-Beginn“) misst die monotone Uhr, Zeitpunkte zur Anzeige und Ablage die
//! Wanduhr (A28). Gespeichert wird nichts Monotones ([`LimitStateMachine::to_json`] / [`LimitStateMachine::restore`]).
//!
//! Die Grenze (`limit`) bleibt ein JSON-Objekt wie in Node: nach einem Neustart kommt sie unverändert aus der Datei.

use dvhub_config::js::{num, to_number, truthy};
use dvhub_types::js::math_round;
use serde_json::{Map, Value, json};

/// Node `HEARTBEAT_TIMEOUT_MS`.
pub const HEARTBEAT_TIMEOUT_MS: f64 = 120_000.0;

/// Node `LP_STATES`.
pub const LP_STATES: [&str; 6] = ["disabled", "init", "unlimited_controlled", "limited", "failsafe", "unlimited_autonomous"];

/// Uhrzeit eines Aufrufs: Wanduhr (ms seit 1970) und monotone Uhr (ms, beliebiger Nullpunkt).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Now {
    pub wall: f64,
    pub mono: f64,
}

/// Monotone Marken (nie gespeichert).
#[derive(Debug, Clone, Default)]
struct Mono {
    init_at: Option<f64>,
    last_heartbeat_at: Option<f64>,
    last_write_at: Option<f64>,
    failsafe_since: Option<f64>,
}

/// Node `createLimitStateMachine({kind, failsafeW, failsafeDurationS, now, monoNow})`.
#[derive(Debug, Clone)]
pub struct LimitStateMachine {
    kind: String,
    state: &'static str,
    since: f64,
    init_at: Option<f64>,
    heartbeat_ok: bool,
    last_heartbeat_at: Option<f64>,
    /// `{w, active, receivedAt, until|null}` oder aus der Datei übernommen.
    limit: Option<Map<String, Value>>,
    failsafe_w: f64,
    failsafe_duration_s: f64,
    failsafe_since: Option<f64>,
    last_write_at: Option<f64>,
    failsafe_w_from_eg: bool,
    failsafe_duration_from_eg: bool,
    m: Mono,
    failsafe_until_wall: Option<f64>,
}

fn opt_num(x: Option<f64>) -> Value {
    x.map_or(Value::Null, num)
}

impl LimitStateMachine {
    /// `failsafe_w`/`failsafe_duration_s` wie Node `Number(…)` (NaN möglich).
    pub fn new(kind: &str, failsafe_w: f64, failsafe_duration_s: f64, t: Now) -> Self {
        Self {
            kind: kind.to_owned(),
            state: "disabled",
            since: t.wall,
            init_at: None,
            heartbeat_ok: false,
            last_heartbeat_at: None,
            limit: None,
            failsafe_w,
            failsafe_duration_s,
            failsafe_since: None,
            last_write_at: None,
            failsafe_w_from_eg: false,
            failsafe_duration_from_eg: false,
            m: Mono::default(),
            failsafe_until_wall: None,
        }
    }

    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn state(&self) -> &'static str {
        self.state
    }

    pub fn failsafe_w(&self) -> f64 {
        self.failsafe_w
    }

    pub fn failsafe_duration_s(&self) -> f64 {
        self.failsafe_duration_s
    }

    pub fn heartbeat_ok(&self) -> bool {
        self.heartbeat_ok
    }

    fn failsafe_until(&mut self, t: Now) -> f64 {
        let Some(fs) = self.m.failsafe_since else {
            // JS: `null + x` = x
            return self.failsafe_since.unwrap_or(0.0) + self.failsafe_duration_s * 1000.0;
        };
        let derived = t.wall + (self.failsafe_duration_s * 1000.0 - (t.mono - fs));
        if self.failsafe_until_wall.is_none_or(|w| (derived - w).abs() > 1000.0) {
            self.failsafe_until_wall = Some(math_round(derived));
        }
        self.failsafe_until_wall.unwrap_or(f64::NAN)
    }

    fn go(&mut self, next: &'static str, t: Now) -> bool {
        if self.state == next {
            return false;
        }
        self.state = next;
        self.since = t.wall;
        if next == "failsafe" {
            self.failsafe_since = Some(t.wall);
            self.m.failsafe_since = Some(t.mono);
            self.failsafe_until_wall = Some(t.wall + self.failsafe_duration_s * 1000.0);
        } else {
            self.failsafe_since = None;
            self.m.failsafe_since = None;
            self.failsafe_until_wall = None;
        }
        true
    }

    fn limit_valid(&self, t: Now) -> bool {
        let Some(l) = &self.limit else { return false };
        if !truthy(l.get("active")) {
            return false;
        }
        match l.get("until") {
            None | Some(Value::Null) => true,
            Some(u) => to_number(Some(u)) > t.wall,
        }
    }

    fn controlled_state(&self, t: Now) -> &'static str {
        if self.limit_valid(t) { "limited" } else { "unlimited_controlled" }
    }

    /// Steuerbox gekoppelt (`true`) oder nicht.
    pub fn set_enabled(&mut self, enabled: bool, t: Now) -> bool {
        if !enabled {
            return self.go("disabled", t);
        }
        if self.state != "disabled" {
            return false;
        }
        self.init_at = Some(t.wall);
        self.m.init_at = Some(t.mono);
        self.go("init", t)
    }

    /// Neustart des Hilfsprozesses, ohne dass seit `old` ein Herzschlag kam: Die Startphase zählt ab ihrem ersten Beginn
    /// weiter, und ein schon abgelaufener Failsafe beginnt nicht von vorn. Sonst käme eine Absturzschleife nie in den
    /// Failsafe (T11-5; Node beginnt bei jedem Start neu). Den laufenden Failsafe selbst setzt [`Self::restore`] fort.
    pub fn carry_over(&mut self, old: &Self, t: Now) {
        if self.state != "init" || old.heartbeat_ok {
            return;
        }
        match old.state {
            "init" => {
                self.init_at = old.init_at;
                self.m.init_at = old.m.init_at;
            }
            "unlimited_autonomous" => {
                self.go("unlimited_autonomous", t);
            }
            _ => {}
        }
    }

    /// Neue Grenze der Steuerbox (`{w, durationS, active}`, Werte wie Node `Number(…)`/`=== true`).
    pub fn on_limit(&mut self, w: Option<&Value>, duration_s: Option<&Value>, active: Option<&Value>, t: Now) -> bool {
        let d = to_number(duration_s);
        let mut l = Map::new();
        l.insert("w".into(), num(to_number(w)));
        l.insert("active".into(), json!(active == Some(&Value::Bool(true))));
        l.insert("receivedAt".into(), num(t.wall));
        l.insert("until".into(), if d.is_finite() && d > 0.0 { num(t.wall + d * 1000.0) } else { Value::Null });
        self.limit = Some(l);
        self.last_write_at = Some(t.wall);
        self.m.last_write_at = Some(t.mono);
        // Ein Schreibvorgang beweist eine lebende Verbindung.
        self.heartbeat_ok = true;
        self.last_heartbeat_at = Some(t.wall);
        self.m.last_heartbeat_at = self.m.last_write_at;
        if self.state == "disabled" {
            return false;
        }
        let next = self.controlled_state(t);
        self.go(next, t)
    }

    /// Failsafe-Grenze, von der Steuerbox geschrieben.
    pub fn on_failsafe_limit(&mut self, w: Option<&Value>) {
        let x = to_number(w);
        if !x.is_finite() || x < 0.0 {
            return;
        }
        self.failsafe_w = x;
        self.failsafe_w_from_eg = true;
    }

    /// DVhubs eigene Failsafe-Vorgabe (automatisch Pmin,14a) – nur ohne Wert der Steuerbox. `true` = geändert.
    pub fn set_default_failsafe_w(&mut self, w: Option<&Value>) -> bool {
        let x = to_number(w);
        if self.failsafe_w_from_eg || !x.is_finite() || x < 0.0 || x == self.failsafe_w {
            return false;
        }
        self.failsafe_w = x;
        true
    }

    /// Failsafe-Mindestdauer, von der Steuerbox geschrieben.
    pub fn on_failsafe_duration(&mut self, seconds: Option<&Value>) {
        let x = to_number(seconds);
        if !x.is_finite() || x <= 0.0 {
            return;
        }
        self.failsafe_duration_s = x;
        self.failsafe_duration_from_eg = true;
    }

    /// Herzschlag laut Brücke (`ok === true`).
    pub fn on_heartbeat(&mut self, ok: bool, t: Now) -> bool {
        self.heartbeat_ok = ok;
        if ok {
            self.last_heartbeat_at = Some(t.wall);
            self.m.last_heartbeat_at = Some(t.mono);
        }
        self.evaluate(t)
    }

    fn heartbeat_lost(&self, tm: f64) -> bool {
        if self.heartbeat_ok {
            return false;
        }
        self.m.last_heartbeat_at.is_none_or(|h| tm - h >= HEARTBEAT_TIMEOUT_MS)
    }

    /// Zeitabhängige Übergänge; `true` bei Zustandswechsel.
    pub fn evaluate(&mut self, t: Now) -> bool {
        let tm = t.mono;
        if self.heartbeat_ok {
            self.last_heartbeat_at = Some(t.wall);
            self.m.last_heartbeat_at = Some(tm);
        }
        match self.state {
            "init" => {
                if self.heartbeat_ok {
                    let n = self.controlled_state(t);
                    return self.go(n, t);
                }
                if self.m.init_at.is_some_and(|i| tm - i >= HEARTBEAT_TIMEOUT_MS) {
                    return self.go("failsafe", t);
                }
                false
            }
            "limited" | "unlimited_controlled" => {
                if self.heartbeat_lost(tm) {
                    return self.go("failsafe", t);
                }
                let n = self.controlled_state(t);
                self.go(n, t)
            }
            "failsafe" => {
                if self.heartbeat_ok
                    && let (Some(w), Some(f)) = (self.m.last_write_at, self.m.failsafe_since)
                    && w > f
                {
                    let n = self.controlled_state(t);
                    return self.go(n, t);
                }
                if self.m.failsafe_since.is_some_and(|f| tm - f < self.failsafe_duration_s * 1000.0) {
                    return false;
                }
                let n = if self.heartbeat_ok { self.controlled_state(t) } else { "unlimited_autonomous" };
                self.go(n, t)
            }
            "unlimited_autonomous" => {
                if self.heartbeat_ok {
                    let n = self.controlled_state(t);
                    return self.go(n, t);
                }
                false
            }
            _ => false,
        }
    }

    fn limit_field(&self, k: &str) -> Value {
        self.limit.as_ref().and_then(|l| l.get(k)).cloned().unwrap_or(Value::Null)
    }

    /// Was DVhub jetzt umsetzen muss: `{state, limitW, reason, until}` (Node `effective()`).
    pub fn effective(&mut self, t: Now) -> Value {
        let k = self.kind.clone();
        match self.state {
            "init" if self.limit_valid(t) => json!({"state": self.state, "limitW": self.limit_field("w"),
                "reason": format!("{k}_limit_restored"), "until": self.limit_field("until")}),
            "limited" => json!({"state": self.state, "limitW": self.limit_field("w"), "reason": format!("{k}_limit"),
                "until": self.limit_field("until")}),
            "failsafe" => {
                let until = self.failsafe_until(t);
                json!({"state": self.state, "limitW": num(self.failsafe_w), "reason": format!("{k}_failsafe"), "until": num(until)})
            }
            s => json!({"state": s, "limitW": null, "reason": s, "until": null}),
        }
    }

    /// Node `snapshot()`.
    pub fn snapshot(&mut self, t: Now) -> Value {
        let mut v = self.effective(t);
        if let Some(o) = v.as_object_mut() {
            o.insert("since".into(), num(self.since));
            o.insert("heartbeatOk".into(), json!(self.heartbeat_ok));
            o.insert("lastHeartbeatAt".into(), opt_num(self.last_heartbeat_at));
            o.insert("limit".into(), self.limit.clone().map_or(Value::Null, Value::Object));
            o.insert("failsafeW".into(), num(self.failsafe_w));
            o.insert("failsafeDurationS".into(), num(self.failsafe_duration_s));
            o.insert("failsafeWFromEg".into(), json!(self.failsafe_w_from_eg));
        }
        v
    }

    /// Speicherbarer Stand (Node `toJSON()`).
    pub fn to_json(&self) -> Value {
        json!({
            "failsafeW": if self.failsafe_w_from_eg { num(self.failsafe_w) } else { Value::Null },
            "failsafeDurationS": if self.failsafe_duration_from_eg { num(self.failsafe_duration_s) } else { Value::Null },
            "limit": self.limit.clone().map_or(Value::Null, Value::Object),
            "failsafeSince": if self.state == "failsafe" { opt_num(self.failsafe_since) } else { Value::Null },
        })
    }

    /// Gespeicherten Stand nach einem Neustart übernehmen; ein laufender Failsafe läuft ab seinem Beginn weiter.
    pub fn restore(&mut self, saved: &Value, t: Now) {
        let Some(s) = saved.as_object() else { return };
        if let Some(w) = s.get("failsafeW").filter(|v| !v.is_null()) {
            self.on_failsafe_limit(Some(w));
        }
        if let Some(d) = s.get("failsafeDurationS").filter(|v| !v.is_null()) {
            self.on_failsafe_duration(Some(d));
        }
        match s.get("limit") {
            Some(Value::Object(l)) => self.limit = Some(l.clone()),
            // JS `{...array}`: Schlüssel sind die Indizes
            Some(Value::Array(a)) => self.limit = Some(a.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect()),
            _ => {}
        }
        let since = to_number(s.get("failsafeSince"));
        if since.is_finite() && since > 0.0 && t.wall - since < self.failsafe_duration_s * 1000.0 && self.state != "disabled" {
            self.state = "failsafe";
            self.since = since;
            self.failsafe_since = Some(since);
            self.m.failsafe_since = Some(t.mono - (t.wall - since).max(0.0));
            self.failsafe_until_wall = Some(since + self.failsafe_duration_s * 1000.0);
        }
    }
}
