//! `services/wallbox/charx.js` @84694cce — Phoenix Contact CHARX SEC über Modbus TCP (Unit 1, Ladepunkt n bei
//! n·1000). Watchdog 300 s mit Rückfall 6 A; Strom 301, Freigabe 300.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_min, js_round, n, num_of};
use crate::wallbox_mb::{Mb, configured, fail, fixed_unit, guarded, target, w};
use crate::wallbox_steps::{StepOpts, check_step};

const NAME: &str = "CHARX";
const MISSING: &str = "CHARX: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Charx {
    s: Settings,
    io: Io,
}

/// Registeradresse aus Ladepunkt-Basis und Versatz; Node rechnet mit der vollen Zahl, das 16-Bit-Feld lehnt Adressen
/// über 65535 ab. Hier dasselbe, statt still in falsche Register zu schreiben (Ladepunkt 66 bis 99).
fn reg(base: u32, off: u32) -> Result<u16, String> {
    u16::try_from(base + off).map_err(|_| format!("CHARX: Register {} außerhalb des Bereichs", base + off))
}

pub fn create_charx_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Charx { s, io })
}

impl Charx {
    fn base(&self) -> u32 {
        let cp = num_of((self.s)().get("chargePoint"));
        let cp = if cp.is_nan() || cp == 0.0 { 1.0 } else { cp };
        (js_max(1.0, js_min(99.0, cp)) * 1000.0) as u32
    }
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, fixed_unit(1))
    }
    async fn max_a(&self, x: &Mb) -> Result<f64, String> {
        let v = x.read1(3, reg(self.base(), 101)?).await?;
        Ok(if (6.0..=80.0).contains(&v) { v } else { 16.0 })
    }
}

#[async_trait]
impl Charger for Charx {
    fn kind(&self) -> &'static str {
        "charx"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        let b = self.base();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            let amps = js_min(js_max(6.0, a.floor()), self.max_a(&x).await?);
            check_step(o)?;
            x.single(reg(b, 306)?, 6.0).await?;
            check_step(o)?;
            x.single(reg(b, 307)?, 300.0).await?;
            check_step(o)?;
            x.single(reg(b, 301)?, amps).await?;
            check_step(o)?;
            x.single(reg(b, 300)?, 1.0).await?;
            Ok(())
        })
        .await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        let b = self.base();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.single(reg(b, 307)?, 300.0).await?;
            x.single(reg(b, 300)?, 0.0).await?;
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        let b = self.base();
        guarded(&self.io, self.t(), MISSING, NAME, |x| async move {
            x.single(reg(b, 307)?, 65535.0).await?;
            let m = self.max_a(&x).await?;
            x.single(reg(b, 301)?, m).await?;
            x.single(reg(b, 300)?, 1.0).await?;
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let b = self.base();
        let r: Result<Value, String> = async {
            let st = x.read(3, reg(b, 299)?, 1).await?;
            let p = x.read(3, reg(b, 244)?, 2).await?;
            let e = x.read(3, reg(b, 250)?, 4).await?;
            let cur = x.read(3, reg(b, 297)?, 1).await?;
            let s0 = w(&st, 0) as i64;
            let code: String = [((s0 >> 8) & 0xff) as u8, (s0 & 0xff) as u8].iter().filter(|c| **c != 0).map(|c| char::from(*c)).collect();
            let code = dvhub_config::js::trim(&code).to_string();
            let letter = code.chars().next().map(String::from).unwrap_or_default();
            let power_mw = w(&p, 0) * 65536.0 + w(&p, 1);
            let energy = (w(&e, 0) * 65536.0 + w(&e, 1)) * 4_294_967_296.0 + (w(&e, 2) * 65536.0 + w(&e, 3));
            let error = letter == "E" || letter == "F";
            let c0 = w(&cur, 0);
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!(letter == "B" || letter == "C" || letter == "D") },
                "charging": code == "C2" || code == "D2",
                "carState": if error { json!("error") } else if code == "C1" || code == "B2" { json!("waiting") } else { Value::Null },
                "powerW": n(js_round(power_mw / 1000.0)),
                "currentA": if c0.is_finite() { n(c0) } else { Value::Null },
                "vehicleSocPct": null,
                "raw": {"iecState": code, "energyWh": n(energy)},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
