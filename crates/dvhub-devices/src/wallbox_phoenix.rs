//! `services/wallbox/phoenix.js` @84694cce — Phoenix Contact EV Charge Control (EV-CC-AC1-M3) über Modbus TCP
//! (Unit 255). Strom HR 528, Freigabe Coil 400; nur mit DIP 10 an (IR 104 Bit 9).

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, js_min, n, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, memo_for, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

const NAME: &str = "Phoenix EV-CC";
const MISSING: &str = "Phoenix EV-CC: keine Adresse eingetragen oder Modbus nicht verfügbar";
const DIP10: i64 = 1 << 9;

fn u32w(lo: f64, hi: f64) -> f64 {
    f64::from((lo as i64 & 0xffff) as u32) + f64::from((hi as i64 & 0xffff) as u32) * 65536.0
}

fn s32w(lo: f64, hi: f64) -> f64 {
    let v = u32w(lo, hi);
    if v >= 2_147_483_648.0 { v - 4_294_967_296.0 } else { v }
}

/// Zustandsbuchstabe A–F aus einem Wort (niedriges Byte zuerst).
pub fn state_letter(word: f64) -> Option<char> {
    let x = word as i64 & 0xffff;
    [x & 0xff, x >> 8].into_iter().find(|c| (0x41..=0x46).contains(c)).map(|c| char::from(c as u8))
}

pub struct Phoenix {
    s: Settings,
    io: Io,
    memo: WriteMemo,
}

pub fn create_phoenix_adapter(s: Settings, io: Io) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Phoenix { s, io, memo })
}

impl Phoenix {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 255.0, 255))
    }
    async fn set_current(&self, x: &Mb, a: f64, resend: bool) -> Result<bool, String> {
        self.memo.write("hr528", n(a), || x.single(528, a), false, resend).await
    }
    async fn enable(&self, x: &Mb, on: bool, resend: bool) -> Result<bool, String> {
        self.memo.write("coil400", json!(on), || x.coil(400, on), false, resend).await
    }
    async fn guarded<'a, F, Fut>(&'a self, f: F) -> Value
    where
        F: FnOnce(Mb) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + 'a,
    {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        if !x.caps.coil || !x.caps.single {
            return json!({"ok": false, "error": "Phoenix EV-CC: Modbus-Schreiben nicht verfügbar"});
        }
        let dip = match x.read1(4, 104).await {
            Ok(d) => d,
            Err(e) => return fail(NAME, &e),
        };
        if dip as i64 & DIP10 == 0 {
            return json!({"ok": false, "error": "Phoenix EV-CC: DIP 10 ist aus — ohne ihn nimmt die Ladesteuerung keine Freigabe per Modbus an"});
        }
        match f(x).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(NAME, &e),
        }
    }
}

#[async_trait]
impl Charger for Phoenix {
    fn kind(&self) -> &'static str {
        "phoenix"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        self.guarded(|x| async move {
            self.set_current(&x, js_min(80.0, js_max(6.0, a.floor())), o.resend).await?;
            check_step(o)?;
            self.enable(&x, true, false).await?;
            Ok(())
        })
        .await
    }
    async fn stop(&self, o: &StepOpts) -> Value {
        self.guarded(|x| async move {
            self.enable(&x, false, o.resend).await?;
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        self.guarded(|x| async move {
            let pp = x.read1(4, 101).await?;
            let a = if (13.0..=32.0).contains(&pp) {
                pp
            } else if pp > 32.0 {
                32.0
            } else {
                16.0
            };
            self.set_current(&x, a, false).await?;
            self.enable(&x, true, false).await?;
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            let st = x.read1(4, 100).await?;
            let letter = state_letter(st);
            let err_bits = x.read1(4, 107).await?;
            let cur = x.read(4, 114, 6).await?;
            let p = x.read(4, 120, 2).await?;
            let energy = match x.read(3, 904, 2).await {
                Ok(e) => n(u32w(w(&e, 0), w(&e, 1))),
                Err(_) => Value::Null,
            };
            let error = matches!(letter, Some('E' | 'F'));
            Ok(json!({
                "ok": true,
                "connected": if error || letter.is_none() { Value::Null } else { json!(letter != Some('A')) },
                "charging": matches!(letter, Some('C' | 'D')),
                "carState": if error { json!("error") } else if letter == Some('B') { json!("waiting") } else { Value::Null },
                "powerW": n(s32w(w(&p, 0), w(&p, 1))),
                "currentA": n(js_max_of(&[u32w(w(&cur, 0), w(&cur, 1)), u32w(w(&cur, 2), w(&cur, 3)), u32w(w(&cur, 4), w(&cur, 5))])),
                "vehicleSocPct": null,
                "raw": {"state": letter.map(String::from), "errorBits": n(err_bits), "energyWh": energy},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
