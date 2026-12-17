//! `services/wallbox/charger-status.js` @84694cce — Steck- und Ladezustand einer direkt angebundenen Wallbox, alle
//! 15 s abgefragt. `fresh()` = letzter **gültiger** Zustand, höchstens 90 s alt (monotone Uhr), und nur für den gerade
//! gewählten Typ.

use dvhub_types::Clock;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::wallbox_io::{ChargerRef, is_ok, js_round, n, num_of};
use crate::wallbox_types::is_direct;

pub const CHARGER_STATUS_INTERVAL_MS: u64 = 15_000;
pub const CHARGER_STATUS_MAX_AGE_MS: u128 = 90_000;

pub struct ChargerStatusPoller {
    cfg: Arc<dyn Fn() -> Value + Send + Sync>,
    get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync>,
    clock: Arc<dyn Clock>,
    running: AtomicBool,
    /// Letzter Stand und sein monotoner Zeitpunkt (nur bei Erfolg neu gesetzt).
    last: Mutex<Option<(Value, Option<Instant>)>>,
}

fn s(v: Option<&Value>) -> Value {
    match v {
        Some(Value::String(x)) => json!(x),
        _ => Value::Null,
    }
}

impl ChargerStatusPoller {
    pub fn new(
        cfg: Arc<dyn Fn() -> Value + Send + Sync>,
        get_adapter: Arc<dyn Fn(&str) -> Option<ChargerRef> + Send + Sync>,
        clock: Arc<dyn Clock>,
    ) -> Arc<Self> {
        Arc::new(Self { cfg, get_adapter, clock, running: AtomicBool::new(false), last: Mutex::new(None) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<(Value, Option<Instant>)>> {
        self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Eine Abfrage (Node `poll`).
    pub async fn poll(&self) -> Value {
        if self.running.load(Ordering::SeqCst) {
            return self.raw();
        }
        let cfg = (self.cfg)();
        let t = cfg.pointer("/wallbox/type").and_then(Value::as_str).unwrap_or("").to_string();
        if !is_direct(&t) {
            *self.lock() = None;
            return Value::Null;
        }
        let Some(adapter) = (self.get_adapter)(&t).filter(|a| a.is_configured()) else {
            *self.lock() = None;
            return Value::Null;
        };
        self.running.store(true, Ordering::SeqCst);
        let st = adapter.status(false).await;
        let now = self.clock.now_ms();
        let mut g = self.lock();
        if is_ok(&st) {
            let p = st.get("powerW");
            let pw = num_of(p);
            let power = if matches!(p, None | Some(Value::Null)) || p == Some(&json!("")) || !pw.is_finite() {
                Value::Null
            } else {
                n(js_round(pw))
            };
            let fin = |k: &str| {
                let x = num_of(st.get(k));
                // Number(null) = 0 in JS.
                let x = if st.get(k) == Some(&Value::Null) { 0.0 } else { x };
                if x.is_finite() { n(x) } else { Value::Null }
            };
            // Abweichung von Node (Befund 10 P1): fehlender Ladestand bleibt unbekannt, nicht 0 %.
            let soc = if matches!(st.get("vehicleSocPct"), None | Some(Value::Null)) || st.get("vehicleSocPct") == Some(&json!("")) {
                Value::Null
            } else {
                fin("vehicleSocPct")
            };
            let v = json!({
                "type": t, "ok": true, "at": now, "error": null,
                "connected": st.get("connected") == Some(&Value::Bool(true)),
                "connectedKnown": st.get("connected").is_some_and(Value::is_boolean),
                "charging": st.get("charging") == Some(&Value::Bool(true)),
                "carState": s(st.get("carState")),
                "raw": st.get("raw").filter(|r| r.is_object() || r.is_array()).cloned().unwrap_or(Value::Null),
                "powerW": power,
                "currentA": fin("currentA"),
                "vehicleSocPct": soc,
            });
            *g = Some((v, Some(self.clock.mono())));
        } else {
            // Werte einer anderen Box (Typwechsel) nie übernehmen: sonst gelten sie samt `ok` als Messung der neuen.
            let (mut base, mark) = match g.take() {
                Some((b, m)) if b.get("type") == Some(&json!(t)) => (b, m),
                _ => (json!({"type": t, "ok": false}), None),
            };
            base["error"] = st.get("error").filter(|e| dvhub_config::js::truthy(Some(e))).cloned().unwrap_or(json!("no_status"));
            base["errorAt"] = json!(now);
            *g = Some((base, mark));
        }
        self.running.store(false, Ordering::SeqCst);
        g.as_ref().map(|(v, _)| v.clone()).unwrap_or(Value::Null)
    }

    /// Letzter gültiger Zustand, nicht älter als 90 s – sonst `None`.
    pub fn fresh(&self) -> Option<Value> {
        let g = self.lock();
        let (v, mark) = g.as_ref()?;
        if v.get("ok") != Some(&Value::Bool(true)) || !num_of(v.get("at")).is_finite() {
            return None;
        }
        if v.get("type") != (self.cfg)().pointer("/wallbox/type") {
            return None;
        }
        let age = match mark {
            Some(m) => self.clock.mono().saturating_duration_since(*m).as_millis(),
            None => (self.clock.now_ms() as f64 - num_of(v.get("at"))).max(0.0) as u128,
        };
        (age <= CHARGER_STATUS_MAX_AGE_MS).then(|| v.clone())
    }

    /// Letzter Stand (auch Fehler).
    pub fn raw(&self) -> Value {
        self.lock().as_ref().map(|(v, _)| v.clone()).unwrap_or(Value::Null)
    }
}

/// Sicht der Hauptwallbox auf den Abfrage-Stand (`fresh()`/`raw()`).
pub trait ChargerStatusView: Send + Sync {
    fn fresh(&self) -> Option<Value>;
    fn raw(&self) -> Value;
}

impl ChargerStatusView for ChargerStatusPoller {
    fn fresh(&self) -> Option<Value> {
        ChargerStatusPoller::fresh(self)
    }
    fn raw(&self) -> Value {
        ChargerStatusPoller::raw(self)
    }
}
