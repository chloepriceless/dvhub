//! `services/wallbox/salia.js` @84694cce — Hardy Barth Salia (cPH2) über Modbus TCP (Unit 1). 106 Modus (2 = extern),
//! 201 Strom, 202 Freigabe, 203/205 Failsafe, 207 Lebenszeichen bei jeder Abfrage, solange DVhub steuert.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_round, n};
use crate::wallbox_mb::{Mb, configured, fail, fixed_unit, guarded, memo_for, target, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

const NAME: &str = "Salia";
const MISSING: &str = "Salia: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Salia {
    s: Settings,
    io: Io,
    memo: WriteMemo,
    controlling: AtomicBool,
}

pub fn create_salia_adapter(s: Settings, io: Io) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Salia { s, io, memo, controlling: AtomicBool::new(false) })
}

fn f32be(hi: f64, lo: f64) -> Option<f64> {
    let [a, b] = ((hi as i64 & 0xffff) as u16).to_be_bytes();
    let [c, d] = ((lo as i64 & 0xffff) as u16).to_be_bytes();
    let v = f64::from(f32::from_be_bytes([a, b, c, d]));
    v.is_finite().then_some(v)
}

impl Salia {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, fixed_unit(1))
    }
}

#[async_trait]
impl Charger for Salia {
    fn kind(&self) -> &'static str {
        "salia"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 203, 300.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 205, 6.0, false, false).await?;
            let mode_changed = self.memo.value("106") != Some(json!(2));
            check_step(o)?;
            if o.limited && mode_changed {
                x.memo_single(&self.memo, 202, 0.0, false, false).await?;
                check_step(o)?;
            }
            let mode_sent = x.memo_single(&self.memo, 106, 2.0, false, false).await?;
            if !(o.limited && mode_sent) {
                check_step(o)?;
            }
            x.memo_single(&self.memo, 201, js_max(6.0, a.floor()), mode_changed || (o.limited && mode_sent), o.resend).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 202, 1.0, false, false).await?;
            self.controlling.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 202, 0.0, false, o.resend).await?;
            self.controlling.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 203, 0.0, false, false).await?;
            x.memo_single(&self.memo, 106, 1.0, false, false).await?;
            self.controlling.store(false, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            if self.controlling.load(Ordering::SeqCst) && !self.io.read_only() && !self.io.halted() {
                x.single(207, 1.0).await?;
            }
            let state = x.read1(4, 0).await?;
            let p = x.read(4, 1014, 2).await?;
            let energy = match x.read(4, 1022, 2).await {
                Ok(e) => f32be(w(&e, 0), w(&e, 1)).map_or(Value::Null, n),
                Err(_) => Value::Null,
            };
            let power = f32be(w(&p, 0), w(&p, 1));
            let error = state == 4.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else if state == 2.0 || state == 3.0 || state == 7.0 { json!(true) } else if state == 0.0 { json!(false) } else { Value::Null },
                "charging": state == 2.0,
                "carState": if error { json!("error") } else if state == 3.0 { json!("waiting") } else { Value::Null },
                "powerW": power.map_or(Value::Null, |p| n(js_round(p))),
                "currentA": null,
                "vehicleSocPct": null,
                "raw": {"state": n(state), "energyKwh": energy},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
