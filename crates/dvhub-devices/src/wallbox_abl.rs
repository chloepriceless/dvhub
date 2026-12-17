//! `services/wallbox/abl.js` @84694cce — ABL eM4 über Modbus TCP (Unit 255). Steuerung nur über `Icmax`
//! (Basis + 0x32, FC16, 0,1 A; 0 = nicht laden); Ausgang 2 bei Basis 0x3100.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, js_min, n, num_of, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, fixed_unit, target, w};
use crate::wallbox_steps::StepOpts;

const NAME: &str = "ABL";
const MISSING: &str = "ABL: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Abl {
    s: Settings,
    io: Io,
}

pub fn create_abl_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Abl { s, io })
}

fn u32w(hi: f64, lo: f64) -> f64 {
    hi * 65536.0 + lo
}

enum Set {
    Amps(f64),
    Zero,
    Default,
}

impl Abl {
    fn base(&self) -> u16 {
        if num_of((self.s)().get("outlet")) == 2.0 { 0x3100 } else { 0x3000 }
    }
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, fixed_unit(255))
    }
    async fn idefault(x: &Mb) -> f64 {
        match x.read(3, 0x0124, 1).await {
            Ok(v) if (60.0..=320.0).contains(&w(&v, 0)) => w(&v, 0),
            _ => 160.0,
        }
    }
    async fn set_icmax(&self, what: Set) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        if !x.caps.multiple {
            return json!({"ok": false, "error": "ABL: Modbus-Schreiben (FC16) nicht verfügbar"});
        }
        let da = match what {
            Set::Amps(a) => js_min(js_max(6.0, a.floor()) * 10.0, Self::idefault(&x).await),
            Set::Zero => 0.0,
            Set::Default => Self::idefault(&x).await,
        };
        match x.multiple(self.base() + 0x32, &[da]).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(NAME, &e),
        }
    }
}

#[async_trait]
impl Charger for Abl {
    fn kind(&self) -> &'static str {
        "abl"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, _o: &StepOpts) -> Value {
        self.set_icmax(Set::Amps(a)).await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.set_icmax(Set::Zero).await
    }
    async fn release(&self) -> Value {
        self.set_icmax(Set::Default).await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let b = self.base();
        let r: Result<Value, String> = async {
            let c = x.read(3, b + 0x01, 6).await?;
            let p = x.read(3, b + 0x0d, 2).await?;
            let e = x.read(3, b + 0x0f, 2).await?;
            let st = x.read1(3, b + 0x31).await?;
            let sti = st as i64;
            let hi = sti >> 4;
            let error = hi == 0xf;
            let currents = [u32w(w(&c, 0), w(&c, 1)), u32w(w(&c, 2), w(&c, 3)), u32w(w(&c, 4), w(&c, 5))];
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!(sti == 0xa0 || hi == 0xb || hi == 0xc) },
                "charging": sti == 0xc2,
                "carState": if error { json!("error") } else if sti == 0xb3 { json!("complete") } else if hi == 0xb { json!("waiting") } else { Value::Null },
                "powerW": n(u32w(w(&p, 0), w(&p, 1))),
                "currentA": n(js_max_of(&currents) / 10.0),
                "vehicleSocPct": null,
                "raw": {"status": n(st), "energyWh": n(u32w(w(&e, 0), w(&e, 1)) * 10.0)},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
