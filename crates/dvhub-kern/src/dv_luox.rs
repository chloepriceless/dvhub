//! DV-Schnittstelle am Kern: Lease (`forcedOff`/`offUntil`) und LUOX-Teilvorgabe (`dvLimitPct`) mit 15-min-Watchdog.
//! Node `server.js:1486–1560` (`stampLease`, `expireLeaseIfNeeded`, `setForcedOff`, `clearForcedOff`) und
//! `dv-interface-luox.js:131–230` (`createDvLimitController`) @84694cce.
//!
//! Der DV-Modbus-Server (`dvhub-iface`) ruft das über den Bus (`scheduler`): `dv_forced_off`, `dv_forced_on`, `dv_expire_lease`,
//! `dv_watchdog_refresh`, `dv_limit_pct`; ein Schreibrahmen kommt als Ganzes mit `dv_frame` ([`Kern::dv_frame`]). Jede Antwort trägt `forcedOff` und `luox` (`setpointPct`, `watchdogAt`),
//! damit der Server seinen Spiegel von `state.dvLuox` nachführt.
//!
//! Fristen laufen monoton ab (A24/A26): Beim Setzen merkt sich der Kern die monotone Zeit und die Restzeit
//! (`stampMono(…, {wallNow})`); abgelaufen ist die Frist, wenn mehr monotone Zeit vergangen ist als die Restzeit. Ohne
//! passende Marke (Wert inzwischen anders gesetzt) gilt wie in Node die Wanduhr (`now > until`).

use crate::regeltakt::{Kern, KernState, is_true, n};
use dvhub_config::js::to_number;
use dvhub_core::Severity;
use serde_json::{Value, json};
use std::time::Instant;

/// Node `LUOX_WATCHDOG_MS`.
pub const LUOX_WATCHDOG_MS: f64 = 15.0 * 60.0 * 1000.0;

/// So lange gilt eine neue Vorgabe mindestens: Zeit für das nächste Watchdog-Schreiben des Vermarkters.
const LUOX_MIN_LEASE_MS: f64 = 60.0 * 1000.0;

/// Marke einer Frist: monotone Zeit beim Setzen, Wert der Frist, Wanduhr beim Setzen.
#[derive(Debug, Clone, Copy)]
pub struct DeadlineMark {
    pub at: Instant,
    pub wall: f64,
    pub wall_now: f64,
}

fn ms_since(a: Instant, b: Instant) -> f64 {
    b.saturating_duration_since(a).as_secs_f64() * 1000.0
}

/// Node `ctrlDeadlinePassed`: mit passender Marke monoton, sonst nach der Wanduhr.
pub(crate) fn passed(until: Option<&Value>, mark: Option<&DeadlineMark>, clock: &dyn dvhub_types::Clock) -> bool {
    let wall = to_number(until);
    if let Some(m) = mark.filter(|m| m.wall == wall) {
        return ms_since(m.at, clock.mono()) > m.wall - m.wall_now;
    }
    let w = if wall.is_finite() && wall != 0.0 { wall } else { 0.0 };
    clock.now_ms() as f64 > w
}

/// Was der DV-Server von der LUOX-Vorgabe liest, samt Fristen. So meldet ein Lesen nach Ablauf sofort 100 %, ohne
/// den Kern zu fragen (Node `expireLeaseIfNeeded()` vor jeder Antwort); der Kern nimmt im 1-s-Takt selbst zurück.
#[derive(Debug, Default)]
pub struct DvSnap {
    luox: Value,
    /// Laufende Fristen (`offUntil` bei Sperre, `dvLimitUntil` bei Teilvorgabe).
    until: Vec<(Option<DeadlineMark>, Option<Value>)>,
}

impl DvSnap {
    pub(crate) fn of(st: &KernState) -> Self {
        let d = |f: &str| (st.deadlines.get(f).copied(), st.ctrl_get(f).cloned());
        let mut until = Vec::new();
        if is_true(st.ctrl_get("forcedOff")) {
            until.push(d("offUntil"));
        }
        if st.ctrl_get("dvLimitPct").is_some_and(|v| !v.is_null()) {
            until.push(d("dvLimitUntil"));
        }
        Self { luox: st.dv_luox.clone(), until }
    }

    /// Node `state.dvLuox` (Kern-Teil) zum jetzigen Zeitpunkt; `None` vor der ersten LUOX-Vorgabe.
    pub(crate) fn luox_now(&self, clock: &dyn dvhub_core::Clock) -> Option<Value> {
        let mut l = self.luox.clone();
        let o = l.as_object_mut()?;
        if self.until.iter().any(|(m, w)| passed(w.as_ref(), m.as_ref(), clock)) {
            o.insert("setpointPct".into(), json!(100));
        }
        Some(l)
    }
}

/// Ergebnis von `dv_limit_pct` (Node `{mode, …}`).
#[derive(Debug, Clone, PartialEq)]
pub enum LimitMode {
    Full,
    Off { fallback: bool },
    Limit { limit_w: f64 },
}

impl Kern {
    /// Node `stampMono(state.ctrl, field, {wallNow})`.
    pub(crate) fn stamp_deadline(&self, st: &mut KernState, field: &str) {
        let wall = to_number(st.ctrl_get(field));
        if !wall.is_finite() {
            st.deadlines.remove(field);
            return;
        }
        let mark = DeadlineMark { at: self.ctx.clock.mono(), wall, wall_now: self.ctx.clock.now_ms() as f64 };
        st.deadlines.insert(field.to_owned(), mark);
    }

    /// Node `ctrlDeadlinePassed(state.ctrl, field)`.
    pub(crate) fn deadline_passed(&self, st: &KernState, field: &str) -> bool {
        passed(st.ctrl_get(field), st.deadlines.get(field), self.ctx.clock.as_ref())
    }

    fn luox_mut<'a>(&self, st: &'a mut KernState) -> &'a mut serde_json::Map<String, Value> {
        if !st.dv_luox.is_object() {
            st.dv_luox = json!({"setpointPct": 100, "watchdog": [0, 0], "watchdogAt": null});
        }
        st.dv_luox.as_object_mut().expect("Objekt")
    }

    /// Node `leaseUntil()`: 15 min ab dem letzten Watchdog-Schreiben (monoton), sonst ab jetzt. Ist diese Frist schon
    /// vorbei, zählt der alte Watchdog nicht mehr (T11-2): eine neue Vorgabe fiele sonst im nächsten Takt wieder weg.
    /// Kurz davor gilt sie mindestens eine Minute.
    fn luox_lease_until(&self, st: &KernState) -> f64 {
        let now = self.ctx.clock.now_ms() as f64;
        let at = to_number(st.dv_luox.get("watchdogAt"));
        if at.is_finite() && at > 0.0 {
            let left = match st.luox_watchdog_mono.filter(|(_, w)| *w == at) {
                Some((m, _)) => LUOX_WATCHDOG_MS - ms_since(m, self.ctx.clock.mono()),
                None => at + LUOX_WATCHDOG_MS - now,
            };
            if left > 0.0 {
                return now + left.max(LUOX_MIN_LEASE_MS);
            }
        }
        now + LUOX_WATCHDOG_MS
    }

    /// Antwort an den DV-Server.
    pub(crate) fn dv_answer(st: &KernState, extra: Value) -> Value {
        let luox = if st.dv_luox.is_object() {
            json!({"setpointPct": st.dv_luox["setpointPct"], "watchdogAt": st.dv_luox["watchdogAt"]})
        } else {
            Value::Null
        };
        let mut out = json!({"ok": true, "forcedOff": is_true(st.ctrl_get("forcedOff")), "luox": luox});
        if let (Some(o), Value::Object(e)) = (out.as_object_mut(), extra) {
            o.extend(e);
        }
        out
    }

    /// Node `expireLeaseIfNeeded()` (1-s-Takt und vor jeder DV-Lesung): Lease abgelaufen → frei, LUOX-Vorgabe 100 %;
    /// danach `dvLimit.expireIfNeeded()`.
    pub(crate) async fn expire_lease_locked(&self, st: &mut KernState) {
        if is_true(st.ctrl_get("forcedOff")) && self.deadline_passed(st, "offUntil") {
            let now = self.ctx.clock.now_ms();
            st.set_ctrl("forcedOff", json!(false));
            st.set_ctrl("offUntil", json!(0));
            st.set_ctrl("lastSignal", json!("lease_expired"));
            st.set_ctrl("updatedAt", json!(now));
            self.info("ctrl_lease_expired", json!({}));
            self.control_event("ctrl_lease_expired", "dv_control", None, "lease_expired", "direktvermarkter", json!({}));
            if st.dv_luox.is_object() {
                self.luox_mut(st).insert("setpointPct".into(), json!(100));
            }
        }
        if st.ctrl_get("dvLimitPct").is_some_and(|v| !v.is_null()) && self.deadline_passed(st, "dvLimitUntil") {
            Box::pin(self.set_dv_limit_pct_locked(st, 100.0, "luox_watchdog_expired", f64::NAN)).await;
        }
    }

    /// Node `watchdogRefresh()`.
    pub(crate) fn luox_watchdog_refresh_locked(&self, st: &mut KernState) {
        let now = self.ctx.clock.now_ms() as f64;
        self.luox_mut(st).insert("watchdogAt".into(), n(now));
        st.luox_watchdog_mono = Some((self.ctx.clock.mono(), now));
        let until = self.luox_lease_until(st);
        if is_true(st.ctrl_get("forcedOff")) {
            st.set_ctrl("offUntil", n(until));
            self.stamp_deadline(st, "offUntil");
        }
        if st.ctrl_get("dvLimitPct").is_some_and(|v| !v.is_null()) {
            st.set_ctrl("dvLimitUntil", n(until));
            self.stamp_deadline(st, "dvLimitUntil");
        }
    }

    /// Node `releaseLimit()`: Teilgrenze zurücknehmen (Begrenzer im Hintergrund).
    fn release_dv_limit(&self, st: &mut KernState) {
        if st.ctrl_get("dvLimitPct").is_none_or(Value::is_null) {
            return;
        }
        st.set_ctrl("dvLimitPct", Value::Null);
        st.set_ctrl("dvLimitUntil", json!(0));
        if let Some(fut) = self.hooks().dv_source_limit(None) {
            let ev = self.ctx.events.clone();
            tokio::spawn(async move {
                if let Err(e) = fut.await {
                    ev.push("dv_feedin_limit_error", json!({"phase": "release", "error": e}), Severity::Info);
                }
            });
        }
    }

    /// Node `setDvLimitPct(pct, reason)`. `ref_w` = `luoxReferencePowerW(cfg)` (rechnet `dvhub-iface`; NaN = nur 0/100 %).
    pub(crate) async fn set_dv_limit_pct_locked(&self, st: &mut KernState, pct: f64, reason: &str, ref_w: f64) -> LimitMode {
        st.dv_limit_gen += 1;
        let p = dvhub_types::js::math_round(pct).clamp(0.0, 100.0);
        let p = if p.is_nan() { 0.0 } else { p };
        self.luox_mut(st).insert("setpointPct".into(), n(p));
        let cfg = self.ctx.config.effective_resolved();
        if p >= 100.0 {
            self.release_dv_limit(st);
            if is_true(st.ctrl_get("forcedOff")) {
                self.clear_forced_off(st, reason);
            }
            return LimitMode::Full;
        }
        let until = self.luox_lease_until(st);
        if p <= 0.0 {
            self.release_dv_limit(st);
            Box::pin(self.set_forced_off(st, &cfg, reason, Some(until as i64))).await;
            return LimitMode::Off { fallback: false };
        }
        let point = cfg.get("controlWrite").and_then(|c| c.get("dvFeedInLimitW"));
        let point_on = point.and_then(|p| p.get("enabled")).is_some_and(|e| dvhub_config::js::truthy(Some(e)));
        let limiter = self.hooks().has_dv_source_limit();
        let ref_ok = ref_w > 0.0; // NaN zählt wie Node `!(refW > 0)` als fehlend
        if !ref_ok || !point_on || !limiter {
            self.info(
                "dv_partial_as_off",
                json!({"pct": n(p), "reason": reason, "refW": if ref_w.is_nan() { Value::Null } else { n(ref_w) }, "limiter": point_on}),
            );
            Box::pin(self.set_forced_off(st, &cfg, &format!("{reason}_partial_as_off"), Some(until as i64))).await;
            return LimitMode::Off { fallback: true };
        }
        let limit_w = dvhub_types::js::math_round(p / 100.0 * ref_w);
        if is_true(st.ctrl_get("forcedOff")) {
            self.clear_forced_off(st, reason);
        }
        let now = self.ctx.clock.now_ms();
        st.set_ctrl("dvLimitPct", n(p));
        st.set_ctrl("dvLimitUntil", n(until));
        self.stamp_deadline(st, "dvLimitUntil");
        st.set_ctrl("lastSignal", json!(reason));
        st.set_ctrl("updatedAt", json!(now));
        self.info("ctrl_limit", json!({"pct": n(p), "limitW": n(limit_w), "reason": reason}));
        let iso = dvhub_types::tz::iso_string(until).unwrap_or_default();
        self.control_event(
            "ctrl_limit",
            "dv_control",
            Some(limit_w),
            reason,
            "direktvermarkter",
            json!({"pct": n(p), "referencePowerW": n(ref_w), "until": iso}),
        );
        LimitMode::Limit { limit_w }
    }

    /// Begrenzer im Hintergrund setzen (Node `applyDvFeedInLimit(limitW)` nach `Promise.resolve()`); Fehlschlag →
    /// Teilgrenze weg, ganz abregeln (`<reason>_limit_failed`) und die Quelle im Begrenzer aufheben. Läuft ohne Kern-Sperre: der Begrenzer schreibt über
    /// den Kern (`ports.dv_feed_in_limit`).
    pub(crate) fn spawn_dv_limit(self: &std::sync::Arc<Self>, p: f64, limit_w: f64, reason: String, generation: u64) {
        let Some(fut) = self.hooks().dv_source_limit(Some(limit_w)) else { return };
        let me = self.clone();
        tokio::spawn(async move {
            if let Err(e) = fut.await {
                me.info("dv_feedin_limit_error", json!({"phase": "limit", "pct": n(p), "limitW": n(limit_w), "error": e}));
                let mut g = me.st.lock().await;
                let st = &mut *g;
                // Inzwischen kam eine neuere Vorgabe (auch die Freigabe auf 100 %): der Fehler des alten Auftrags gilt nicht mehr.
                if st.dv_limit_gen != generation {
                    me.info("dv_feedin_limit_error_stale", json!({"pct": n(p), "limitW": n(limit_w)}));
                    return;
                }
                let until = me.luox_lease_until(st);
                let cfg = me.ctx.config.effective_resolved();
                Box::pin(me.set_forced_off(st, &cfg, &format!("{reason}_limit_failed"), Some(until as i64))).await;
                // `dvLimitPct` und die Quelle im Begrenzer gehören zusammen: Bliebe sie, fände keine spätere Freigabe sie mehr. Erst nach
                // der Abregelung und noch unter der Kern-Sperre: eine neuere Vorgabe setzt ihre Grenze danach.
                me.release_dv_limit(st);
                me.publish(st);
            }
        });
    }

    /// Ein Schritt (`dv_*`) unter der Kern-Sperre: Zusätze zur Antwort und, falls nötig, die Teilvorgabe für den
    /// Begrenzer (Prozent, Watt, Grund). `None` = unbekannter Befehl.
    async fn dv_step(&self, st: &mut KernState, name: &str, body: &Value) -> Option<(Value, Option<(f64, f64, String, u64)>)> {
        let reason = body.get("reason").and_then(Value::as_str).unwrap_or_default().to_owned();
        if matches!(name, "dv_forced_off" | "dv_forced_on") {
            st.dv_limit_gen += 1;
        }
        match name {
            "dv_forced_off" => {
                let until = body.get("until").map(|u| to_number(Some(u))).filter(|u| u.is_finite());
                let cfg = self.ctx.config.effective_resolved();
                Box::pin(self.set_forced_off(st, &cfg, &reason, until.map(|u| u as i64))).await;
            }
            "dv_forced_on" => self.clear_forced_off(st, &reason),
            "dv_expire_lease" => Box::pin(self.expire_lease_locked(st)).await,
            "dv_watchdog_refresh" => self.luox_watchdog_refresh_locked(st),
            "dv_limit_pct" => {
                let mode =
                    Box::pin(self.set_dv_limit_pct_locked(st, to_number(body.get("pct")), &reason, to_number(body.get("refW")))).await;
                return Some(match mode {
                    LimitMode::Full => (json!({"mode": "full"}), None),
                    LimitMode::Off { fallback: false } => (json!({"mode": "off"}), None),
                    LimitMode::Off { fallback: true } => (json!({"mode": "off", "fallback": true}), None),
                    LimitMode::Limit { limit_w } => {
                        let p = to_number(st.ctrl_get("dvLimitPct"));
                        (json!({"mode": "limit", "limitW": n(limit_w)}), Some((p, limit_w, reason, st.dv_limit_gen)))
                    }
                });
            }
            _ => return None,
        }
        Some((json!({}), None))
    }

    /// Bus-Befehle `dv_*` → Antwort für den DV-Server.
    pub async fn dv_command(self: &std::sync::Arc<Self>, name: &str, body: &Value) -> Option<Value> {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        let (extra, limit) = self.dv_step(st, name, body).await?;
        let out = Self::dv_answer(st, extra);
        self.publish(st);
        drop(g);
        if let Some((p, w, r, g)) = limit {
            self.spawn_dv_limit(p, w, r, g);
        }
        Some(out)
    }

    /// Ein Schreibrahmen des Direktvermarkters (`steps`: `[{cmd: "dv_…", …}]`): ganz übernommen oder gar nicht. Die
    /// Antwort kommt erst nach der Übernahme. Not-Halt und „wartet der Server noch?“ (`wanted`) prüft der Kern unter
    /// seiner Sperre, sonst wirkte ein schon abgelehnter Befehl verspätet. Das Gerät schreibt er wie Node ohne darauf
    /// zu warten.
    pub async fn dv_frame(self: &std::sync::Arc<Self>, body: &Value, wanted: impl Fn() -> bool) -> Value {
        let mut g = self.st.lock().await;
        let st = &mut *g;
        if !wanted() {
            return json!({"ok": false, "error": "abgelaufen"});
        }
        Box::pin(self.expire_lease_locked(st)).await;
        if st.paused() {
            self.publish(st);
            return json!({"ok": false, "error": "nothalt"});
        }
        let mut limit = None;
        st.dv_write_later = Some(false);
        for s in body.get("steps").and_then(Value::as_array).into_iter().flatten() {
            let name = s.get("cmd").and_then(Value::as_str).unwrap_or_default();
            if let Some((_, l)) = Box::pin(self.dv_step(st, name, s)).await {
                limit = l;
            }
        }
        let write = st.dv_write_later.take() == Some(true);
        let out = Self::dv_answer(st, json!({}));
        self.publish(st);
        drop(g);
        if let Some((p, w, r, g)) = limit {
            self.spawn_dv_limit(p, w, r, g);
        }
        if write {
            let me = self.clone();
            tokio::spawn(async move {
                let mut g = me.st.lock().await;
                let st = &mut *g;
                // Inzwischen wieder freigegeben: nichts mehr zu sperren.
                if is_true(st.ctrl_get("forcedOff")) {
                    let cfg = me.ctx.config.effective_resolved();
                    Box::pin(me.apply_dv_victron_control(st, &cfg, false, false, Some("dv_forced_off"))).await;
                    me.publish(st);
                }
            });
        }
        out
    }
}
