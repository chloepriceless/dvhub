//! `services/wallbox/bender.js` @84694cce — Bender CC612/CC613 (Mennekes Professional, SMA EV Charger Business) über
//! Modbus TCP. Failsafe 6 A nach 300 s; Grenze in Register 1000 (Variante „4you“: 2000); denselben Wert nur alle 5 min.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, n};
use crate::wallbox_mb::{Mb, configured, fail, guarded, memo_for, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

const NAME: &str = "Bender";
const MISSING: &str = "Bender: keine Adresse eingetragen oder Modbus nicht verfügbar";
const NA: f64 = 4_294_967_295.0;

pub struct Bender {
    s: Settings,
    io: Io,
    memo: WriteMemo,
}

pub fn create_bender_adapter(s: Settings, io: Io) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Bender { s, io, memo })
}

fn u32n(hi: f64, lo: f64) -> Option<f64> {
    let v = hi * 65536.0 + lo;
    if v == NA { None } else { Some(v) }
}

impl Bender {
    fn limit_reg(&self) -> u16 {
        if (self.s)().get("variant") == Some(&json!("4you")) { 2000 } else { 1000 }
    }
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 255.0, 1))
    }
}

#[async_trait]
impl Charger for Bender {
    fn kind(&self) -> &'static str {
        "bender"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let reg = self.limit_reg();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 131, 6.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, 132, 300.0, false, false).await?;
            check_step(o)?;
            x.memo_single(&self.memo, reg, js_max(6.0, a.floor()), false, o.resend).await?;
            Ok(())
        })
        .await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        let reg = self.limit_reg();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, reg, 0.0, false, o.resend).await?;
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        let reg = self.limit_reg();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.memo_single(&self.memo, 131, 32.0, false, false).await?;
            x.memo_single(&self.memo, reg, 32.0, false, false).await?;
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let vs = x.read1(3, 122).await?;
            let m = x.read(3, 212, 10).await?;
            let currents: Vec<f64> =
                [u32n(w(&m, 0), w(&m, 1)), u32n(w(&m, 2), w(&m, 3)), u32n(w(&m, 4), w(&m, 5))].into_iter().flatten().collect();
            let error = vs == 5.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!((2.0..=4.0).contains(&vs)) },
                "charging": vs == 3.0 || vs == 4.0,
                "carState": if error { json!("error") } else if vs == 2.0 { json!("waiting") } else { Value::Null },
                "powerW": u32n(w(&m, 8), w(&m, 9)).map_or(Value::Null, n),
                "currentA": if currents.is_empty() { Value::Null } else { n(js_max_of(&currents) / 1000.0) },
                "vehicleSocPct": null,
                "raw": {"vehicleState": n(vs), "energyWh": u32n(w(&m, 6), w(&m, 7)).map_or(Value::Null, n)},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
