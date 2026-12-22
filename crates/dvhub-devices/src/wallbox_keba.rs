//! `services/wallbox/keba.js` @84694cce — KEBA KeContact P30/P40 über Modbus TCP (Unit 255, FC3 je UINT32, FC6).
//! Failsafe zuerst (6 A nach 300 s ohne Verbindung); denselben Wert nur alle 5 min. P40: Stopp über Strom 0.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_round, n};
use crate::wallbox_mb::{Mb, configured, fail, fixed_unit, guarded, memo_for, target, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

const NAME: &str = "KEBA";
const MISSING: &str = "KEBA: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Keba {
    s: Settings,
    io: Io,
    memo: WriteMemo,
}

pub fn create_keba_adapter(s: Settings, io: Io) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Keba { s, io, memo })
}

async fn u32r(x: &Mb, address: u16) -> Result<f64, String> {
    let r = x.read(3, address, 2).await?;
    Ok(w(&r, 0) * 65536.0 + w(&r, 1))
}

impl Keba {
    fn p40(&self) -> bool {
        (self.s)().get("model") == Some(&json!("p40"))
    }
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, fixed_unit(255))
    }
    async fn hw_max_ma(x: &Mb) -> f64 {
        match u32r(x, 1110).await {
            Ok(v) if (6000.0..=63000.0).contains(&v) => v,
            _ => 16000.0,
        }
    }
}

#[async_trait]
impl Charger for Keba {
    fn kind(&self) -> &'static str {
        "keba"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let p40 = self.p40();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 5016, 6000.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 5018, 300.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 5004, js_max(6.0, a.floor()) * 1000.0, false, o.resend).await?;
            check_step(o)?;
            if !p40 {
                x.memo_single(&self.memo, 5014, 1.0, false, false).await?;
            }
            Ok(())
        })
        .await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        let p40 = self.p40();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            if p40 {
                x.memo_single(&self.memo, 5004, 0.0, false, o.resend).await?;
            } else {
                x.memo_single(&self.memo, 5014, 0.0, false, o.resend).await?;
            }
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        let p40 = self.p40();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 5018, 0.0, false, false).await?;
            let hw = Self::hw_max_ma(&x).await;
            x.memo_single(&self.memo, 5004, hw, false, false).await?;
            if !p40 {
                x.memo_single(&self.memo, 5014, 1.0, false, false).await?;
            }
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let state = u32r(&x, 1000).await?;
            let cable = u32r(&x, 1004).await?;
            let power_mw = u32r(&x, 1020).await?;
            let energy = u32r(&x, 1036).await.map(|e| n(e / 10.0)).unwrap_or(Value::Null);
            let error = state == 4.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!(cable == 5.0 || cable == 7.0) },
                "charging": state == 3.0,
                "carState": if error { json!("error") } else if state == 2.0 || state == 5.0 { json!("waiting") } else { Value::Null },
                "powerW": n(js_round(power_mw / 1000.0)),
                "currentA": null,
                "vehicleSocPct": null,
                "raw": {"state": n(state), "cable": n(cable), "energyWh": energy, "model": if self.p40() { "p40" } else { "p30" }},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
