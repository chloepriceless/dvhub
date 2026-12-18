//! `services/wallbox/nexblue.js` @84694cce — Nexblue über Modbus TCP (Unit 200), Werte als DCBA-32 (Float/UINT32
//! little-endian in zwei Big-Endian-Wörtern). Die letzte Vorgabe wird bei jeder Abfrage als Lebenszeichen wiederholt.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_min, js_round, n, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, check_step};

const NAME: &str = "Nexblue";
const MISSING: &str = "Nexblue: keine Adresse eingetragen oder Modbus nicht verfügbar";

/// `encodeDcba32(kind, value)`.
pub fn encode_dcba32(float: bool, value: f64) -> [f64; 2] {
    let b = if float {
        (value as f32).to_le_bytes()
    } else {
        let v = js_max(0.0, js_round(value));
        (if v.is_finite() { (v as i64 as u64 & 0xffff_ffff) as u32 } else { 0 }).to_le_bytes()
    };
    [f64::from(u16::from_be_bytes([b[0], b[1]])), f64::from(u16::from_be_bytes([b[2], b[3]]))]
}

/// `decodeDcbaFloat(r0, r1)`.
pub fn decode_dcba_float(r0: f64, r1: f64) -> Option<f64> {
    let (a, b) = ((r0 as i64 & 0xffff) as u16, (r1 as i64 & 0xffff) as u16);
    let [a0, a1] = a.to_be_bytes();
    let [b0, b1] = b.to_be_bytes();
    let v = f64::from(f32::from_le_bytes([a0, a1, b0, b1]));
    v.is_finite().then_some(v)
}

fn decode_dcba_u64(r: &[f64]) -> f64 {
    let mut bytes = [0u8; 8];
    for (i, x) in r.iter().take(4).enumerate() {
        let [h, l] = ((*x as i64 & 0xffff) as u16).to_be_bytes();
        bytes[i * 2] = h;
        bytes[i * 2 + 1] = l;
    }
    u64::from_le_bytes(bytes) as f64
}

pub struct Nexblue {
    s: Settings,
    io: Io,
    last_a: Mutex<Option<f64>>,
}

pub fn create_nexblue_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Nexblue { s, io, last_a: Mutex::new(None) })
}

impl Nexblue {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 247.0, 200))
    }
    fn last(&self) -> std::sync::MutexGuard<'_, Option<f64>> {
        self.last_a.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    async fn control<'a, F, Fut>(&'a self, f: F) -> Value
    where
        F: FnOnce(Mb) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + 'a,
    {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        if !x.caps.multiple {
            return json!({"ok": false, "error": "Nexblue: Modbus-Schreiben (FC16) nicht verfügbar"});
        }
        match f(x).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(NAME, &e),
        }
    }
}

#[async_trait]
impl Charger for Nexblue {
    fn kind(&self) -> &'static str {
        "nexblue"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        self.control(|x| async move {
            let amps = js_min(32.0, js_max(6.0, a.floor()));
            {
                let mut l = self.last();
                if let Some(v) = *l {
                    *l = Some(js_min(v, amps));
                }
            }
            x.multiple(1004, &encode_dcba32(false, 300.0)).await?;
            check_step(o)?;
            x.multiple(1002, &encode_dcba32(true, 6.0)).await?;
            check_step(o)?;
            x.multiple(1000, &encode_dcba32(true, amps)).await?;
            *self.last() = Some(amps);
            Ok(())
        })
        .await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.control(|x| async move {
            {
                let mut l = self.last();
                if l.is_some() {
                    *l = Some(0.0);
                }
            }
            x.multiple(1000, &encode_dcba32(true, 0.0)).await?;
            *self.last() = Some(0.0);
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        self.control(|x| async move {
            x.multiple(1002, &encode_dcba32(true, 16.0)).await?;
            x.multiple(1000, &encode_dcba32(true, 32.0)).await?;
            *self.last() = None;
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let last = *self.last();
            if let Some(l) = last
                && !self.io.read_only()
                && !self.io.halted()
                && x.caps.multiple
            {
                x.multiple(1000, &encode_dcba32(true, l)).await?;
            }
            let st = x.read1(4, 100).await?;
            let p = x.read(4, 126, 2).await?;
            let energy = x.read(4, 130, 4).await.map(|r| n(decode_dcba_u64(&r))).unwrap_or(Value::Null);
            let power = decode_dcba_float(w(&p, 0), w(&p, 1));
            let error = st == 8.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!((1.0..=5.0).contains(&st)) },
                "charging": st == 2.0,
                "carState": if error { json!("error") } else if st == 1.0 || st == 3.0 || st == 4.0 { json!("waiting") } else if st == 5.0 { json!("complete") } else { Value::Null },
                "powerW": power.map_or(Value::Null, |p| n(js_round(p))),
                "currentA": null,
                "vehicleSocPct": null,
                "raw": {"state": n(st), "energyWh": energy},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn dcba_wie_node() {
        // Node: encodeDcba32('float', 16) → [0, 0x8041]; ('uint', 300) → [0x2c01, 0]
        assert_eq!(encode_dcba32(true, 16.0), [0.0, 32833.0]);
        assert_eq!(encode_dcba32(false, 300.0), [11265.0, 0.0]);
        assert_eq!(decode_dcba_float(0.0, 32833.0), Some(16.0));
    }
}
