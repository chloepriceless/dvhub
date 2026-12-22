//! Tag/Nacht-Scheibe [`Slice::IsDay`] (Node-Status-Schlüssel `isDay`, `/api/family/status`-Hintergrund; gleicher Wert
//! als letzter Schlüssel von `/api/status`).
//!
//! Node `server.js` @84694cce `ctx.getIsDay(now)` (1740–1754; eingehängt in `routes-api.js:2842`
//! `payload.isDay = ctx.getIsDay?.(now) ?? null` und `:3758` `/api/family/status`): Standort aus
//! `getSmallMarketAutomationLocation(cfg)`, ungültig oder 0/0 → Deutschland (51.1657, 10.4515);
//! `computeSunriseSunset({year, month, day (UTC), latitude, longitude})`; `polar==='day'` → `true`, `'night'` → `false`;
//! ohne `sunriseTs/sunsetTs` → `null`; sonst `sunrise <= now < sunset`; jede Ausnahme → `null`.
//!
//! Rust rechnet mit denselben Bausteinen wie die Planung: [`compute_sunrise_sunset`] und [`SunTimesCache::for_planning`]
//! (0/0 → DE schon dort; nicht endliche Werte fängt [`get_is_day`] zusätzlich auf DE ab, wie Node). Der Dienst schreibt
//! die Scheibe im 60-s-Takt – die erste Scheibe steht vor der Schleife, damit `/api/status` nie lange `null` meldet –
//! und endet mit [`Ctx::shutdown`]. Nur Scheibe, keine Steuerung.
//!
//! Test: `tests/is_day_dienst.rs` (Pflicht-Test, Stand 1.1-dev).

use crate::sun_times::{SunTimesCache, compute_sunrise_sunset};
use async_trait::async_trait;
use dvhub_core::service::{Phase, Service, StopStage};
use dvhub_core::{Ctx, Slice};
use dvhub_types::jsdate::date_parse;
use dvhub_types::tz::civil_from_days;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Tag 86_400_000 ms (Node `DAY_MS`).
const DAY_MS: i64 = 86_400_000;
/// Scheibentakt: der Wert wechselt nur bei Sonnenauf-/untergang; 60 s wie im Auftrag verlangt.
const PUBLISH_EVERY: Duration = Duration::from_secs(60);
/// Node `server.js:1740–1754`: Deutschland-Fallback, wenn der Standort ungültig ist oder 0/0.
const DE_LAT: f64 = 51.1657;
const DE_LON: f64 = 10.4515;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Node `ctx.getIsDay(now)`: `None` = Node liefert `null` (keine Sonnenzeiten/ausgenommen); sonst `true`/`false`.
pub fn get_is_day(cfg: &Value, now_ms: i64) -> Option<bool> {
    // Standort wie Node: `for_planning` liefert den Konfig-Standort (0/0 schon auf DE geklappt); nicht endliche
    // Werte (Node: ungültig) fangen wir hier ab und nehmen wie Node Deutschland.
    let (latitude, longitude) = match SunTimesCache::for_planning(cfg, now_ms as f64) {
        Some(c) => (c.latitude, c.longitude),
        None => (DE_LAT, DE_LON),
    };
    // Node: year/month/day sind das UTC-Datum von `now`.
    let (year, month, day) = civil_from_days(now_ms.div_euclid(DAY_MS));
    let sun = compute_sunrise_sunset(year, month, day, latitude, longitude);
    if sun.polar == Some("day") {
        return Some(true);
    }
    if sun.polar == Some("night") {
        return Some(false);
    }
    // Node: ohne sunriseTs/sunsetTs → null; sonst `sunrise <= now < sunset`.
    let rise = date_parse(sun.sunrise.as_deref()?)?;
    let set = date_parse(sun.sunset.as_deref()?)?;
    Some(rise <= now_ms && now_ms < set)
}

/// Der Dienst: schreibt [`Slice::IsDay`] (wie [`DvDienst`](crate::dv_dienst::DvDienst) die DV-Scheiben).
#[derive(Default)]
pub struct IsDayDienst {
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

#[async_trait]
impl Service for IsDayDienst {
    fn name(&self) -> &'static str {
        "is_day"
    }

    fn phase(&self) -> Phase {
        Phase::Services
    }

    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }

    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        if let Ok(w) = ctx.state.writer(Slice::IsDay) {
            let (c, stop) = (ctx.clone(), ctx.shutdown.clone());
            let task = tokio::spawn(async move {
                loop {
                    // Node rechnet den Wert je Aufruf aus der aktuellen Konfig (`getCfg()`).
                    let now = c.clock.now_ms();
                    let cfg = c.config.effective();
                    w.set(get_is_day(&cfg, now).map_or(Value::Null, Value::Bool));
                    tokio::select! {
                        () = tokio::time::sleep(PUBLISH_EVERY) => {}
                        () = stop.wait() => return,
                    }
                }
            });
            lock(&self.tasks).push(task);
        }
        Ok(())
    }

    async fn stop(&self) {
        for t in lock(&self.tasks).drain(..) {
            t.abort();
        }
    }
}
