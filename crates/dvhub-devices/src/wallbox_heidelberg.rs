//! `services/wallbox/heidelberg.js` @84694cce — Amperfied (Heidelberg) connect und Elli Gen 2 über Modbus TCP.
//! FC4 lesen, FC6: 257 Watchdog (ms), 261 Höchststrom (0,1 A; 0 = nicht laden), 262 Rückfallstrom.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, js_min, n};
use crate::wallbox_mb::{Mb, configured, fail, guarded, memo_for, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

const NAME: &str = "Wallbox";
const MISSING: &str = "Wallbox: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Heidelberg {
    s: Settings,
    io: Io,
    memo: WriteMemo,
}

pub fn create_heidelberg_adapter(s: Settings, io: Io) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Heidelberg { s, io, memo })
}

impl Heidelberg {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 255.0, 1))
    }
    async fn hw_max_da(x: &Mb) -> f64 {
        match x.read1(4, 100).await {
            Ok(v) if (6.0..=32.0).contains(&v) => v * 10.0,
            _ => 160.0,
        }
    }
}

#[async_trait]
impl Charger for Heidelberg {
    fn kind(&self) -> &'static str {
        "heidelberg"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            let da = js_min(js_max(6.0, a.floor()) * 10.0, Self::hw_max_da(&x).await);
            x.memo_single(&self.memo, 262, 60.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 257, 60_000.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 261, da, false, o.resend).await?;
            Ok(())
        })
        .await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 261, 0.0, false, o.resend).await?;
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 257, 0.0, false, false).await?;
            let hw = Self::hw_max_da(&x).await;
            x.memo_single(&self.memo, 261, hw, false, false).await?;
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let state = x.read1(4, 5).await?;
            let cur = x.read(4, 6, 3).await?;
            let power = x.read1(4, 14).await?;
            let energy = match x.read(4, 17, 2).await {
                Ok(e) => n(w(&e, 0) * 65536.0 + w(&e, 1)),
                Err(_) => Value::Null,
            };
            let error = state == 9.0 || state == 11.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!((4.0..=8.0).contains(&state)) },
                "charging": state == 7.0,
                "carState": if error { json!("error") } else if state == 4.0 || state == 5.0 || state == 6.0 { json!("waiting") } else { Value::Null },
                "powerW": if power.is_finite() { n(power) } else { Value::Null },
                "currentA": n(js_max_of(&cur) / 10.0),
                "vehicleSocPct": null,
                "raw": {"state": n(state), "energyWh": energy},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
