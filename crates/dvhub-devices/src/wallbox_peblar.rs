//! `services/wallbox/peblar.js` @84694cce — Peblar über Modbus TCP (Unit 1). Grenze in mA (40000, FC16, 2 Wörter);
//! Status über Input-Register.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, n, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, fixed_unit, target, w};
use crate::wallbox_steps::StepOpts;

const NAME: &str = "Peblar";
const MISSING: &str = "Peblar: keine Adresse eingetragen oder Modbus nicht verfügbar";

pub struct Peblar {
    s: Settings,
    io: Io,
}

pub fn create_peblar_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Peblar { s, io })
}

fn i32w(hi: f64, lo: f64) -> f64 {
    let v = hi * 65536.0 + lo;
    if v >= 2_147_483_648.0 { v - 4_294_967_296.0 } else { v }
}

impl Peblar {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, fixed_unit(1))
    }
    async fn set_ma(&self, ma: f64) -> Value {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        if !x.caps.multiple {
            return json!({"ok": false, "error": "Peblar: Modbus-Schreiben (FC16) nicht verfügbar"});
        }
        let m = ma as i64;
        match x.multiple(40000, &[(ma / 65536.0).floor(), (m & 0xffff) as f64]).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(NAME, &e),
        }
    }
}

#[async_trait]
impl Charger for Peblar {
    fn kind(&self) -> &'static str {
        "peblar"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, _o: &StepOpts) -> Value {
        self.set_ma(js_max(6.0, a.floor()) * 1000.0).await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.set_ma(0.0).await
    }
    async fn release(&self) -> Value {
        self.set_ma(32000.0).await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let e = x.read(4, 30000, 4).await?;
            let p = x.read(4, 30014, 2).await?;
            let c = x.read(4, 30022, 6).await?;
            let cp = x.read1(4, 30110).await?;
            let letter = char::from((((cp as i64) >> 8) & 0xff) as u8).to_uppercase().to_string();
            let error = letter == "E" || letter == "F";
            let currents = [i32w(w(&c, 0), w(&c, 1)), i32w(w(&c, 2), w(&c, 3)), i32w(w(&c, 4), w(&c, 5))];
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!(letter == "B" || letter == "C" || letter == "D") },
                "charging": letter == "C" || letter == "D",
                "carState": if error { json!("error") } else if letter == "B" { json!("waiting") } else { Value::Null },
                "powerW": n(i32w(w(&p, 0), w(&p, 1))),
                "currentA": n(js_max_of(&currents) / 1000.0),
                "vehicleSocPct": null,
                "raw": {"cpState": letter, "energyWh": n((w(&e, 0) * 65536.0 + w(&e, 1)) * 4_294_967_296.0 + (w(&e, 2) * 65536.0 + w(&e, 3)))},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
