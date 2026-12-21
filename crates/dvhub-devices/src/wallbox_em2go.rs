//! `services/wallbox/em2go.js` @84694cce — EM2GO (Unit 1) und DaheimLaden (Unit 255, Rückfall-Register optional)
//! über Modbus TCP, geschrieben mit FC16. 91 Strom (0,1 A), 93 Befehlsmodus, 95 Start/Stopp, 87/89 Rückfall/Timeout.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_min, n, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, memo_for, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, WriteMemo, check_step};

pub struct Em2go {
    s: Settings,
    io: Io,
    kind: &'static str,
    name: &'static str,
    default_unit: u8,
    fallback_optional: bool,
    memo: WriteMemo,
    switched_mode: AtomicBool,
    stopped: AtomicBool,
    fallback: AtomicBool,
}

pub fn create_em2go_adapter(s: Settings, io: Io) -> ChargerRef {
    build(s, io, "em2go", "EM2GO", 1, false)
}

pub fn create_daheimladen_adapter(s: Settings, io: Io) -> ChargerRef {
    build(s, io, "daheimladen", "DaheimLaden", 255, true)
}

fn build(s: Settings, io: Io, kind: &'static str, name: &'static str, default_unit: u8, fallback_optional: bool) -> ChargerRef {
    let memo = memo_for(&io);
    Arc::new(Em2go {
        s,
        io,
        kind,
        name,
        default_unit,
        fallback_optional,
        memo,
        switched_mode: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        fallback: AtomicBool::new(true),
    })
}

impl Em2go {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 255.0, self.default_unit))
    }
    fn missing(&self) -> Value {
        json!({"ok": false, "error": format!("{}: keine Adresse eingetragen oder Modbus nicht verfügbar", self.name)})
    }
    async fn put(&self, x: &Mb, address: u16, value: f64, force: bool, resend: bool) -> Result<bool, String> {
        x.memo_multi1(&self.memo, address, value, force, resend).await
    }
    async fn max_da(x: &Mb) -> f64 {
        match x.read1(3, 32).await {
            Ok(v) if (60.0..=320.0).contains(&v) => v,
            _ => 160.0,
        }
    }
    fn unsupported(&self, e: &str) -> bool {
        self.fallback_optional && e.to_lowercase().contains("modbus exception")
    }
    async fn put_fallback(&self, x: &Mb, da: f64, timeout: bool) -> Result<(), String> {
        if !self.fallback.load(Ordering::SeqCst) {
            return Ok(());
        }
        let r = async {
            self.put(x, 87, da, false, false).await?;
            if timeout {
                self.put(x, 89, 600.0, false, false).await?;
            }
            Ok::<(), String>(())
        }
        .await;
        match r {
            Err(e) if !self.unsupported(&e) => Err(e),
            Err(_) => {
                self.fallback.store(false, Ordering::SeqCst);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }
    async fn guarded<'a, F, Fut>(&'a self, f: F) -> Value
    where
        F: FnOnce(Mb) -> Fut,
        Fut: std::future::Future<Output = Result<(), String>> + 'a,
    {
        if self.io.read_only() {
            return read_only_res();
        }
        let Some(x) = self.t() else { return self.missing() };
        if !x.caps.multiple {
            return json!({"ok": false, "error": format!("{}: Modbus-Schreiben (FC16) nicht verfügbar", self.name)});
        }
        match f(x).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(self.name, &e),
        }
    }
}

#[async_trait]
impl Charger for Em2go {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        self.guarded(|x| async move {
            let da = js_min(js_max(6.0, a.floor()) * 10.0, Self::max_da(&x).await);
            self.put_fallback(&x, 60.0, true).await?;
            check_step(o)?;
            self.put(&x, 91, da, false, o.resend).await?;
            let mode = x.read1(3, 93).await?;
            let state = x.read1(3, 0).await?;
            check_step(o)?;
            if mode == 1.0 && (self.stopped.load(Ordering::SeqCst) || state == 2.0) {
                self.put(&x, 95, 1.0, true, false).await?;
            }
            self.stopped.store(false, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.guarded(|x| async move {
            let mode = x.read1(3, 93).await?;
            if mode != 1.0 {
                self.put(&x, 93, 1.0, true, false).await?;
                self.switched_mode.store(true, Ordering::SeqCst);
            }
            self.put(&x, 95, 2.0, true, false).await?;
            self.stopped.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn release(&self) -> Value {
        self.guarded(|x| async move {
            let max = Self::max_da(&x).await;
            self.put_fallback(&x, max, false).await?;
            self.put(&x, 91, max, false, false).await?;
            if self.switched_mode.load(Ordering::SeqCst) {
                self.put(&x, 93, 0.0, true, false).await?;
                self.switched_mode.store(false, Ordering::SeqCst);
            } else if self.stopped.load(Ordering::SeqCst) {
                self.put(&x, 95, 1.0, true, false).await?;
            }
            self.stopped.store(false, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return self.missing() };
        let r: Result<Value, String> = async {
            let state = x.read1(3, 0).await?;
            let ce = x.read(3, 2, 3).await?;
            let (cable, err_code) = (w(&ce, 0), w(&ce, 2));
            let c12 = x.read(3, 6, 3).await?;
            let c3 = x.read1(3, 10).await?;
            let p = x.read(3, 12, 2).await?;
            let energy = match x.read(3, 28, 2).await {
                Ok(e) => n((w(&e, 0) * 65536.0 + w(&e, 1)) * 100.0),
                Err(_) => Value::Null,
            };
            let error = state == 7.0 || state == 5.0 || err_code > 0.0;
            Ok(json!({
                "ok": true,
                "connected": if error { Value::Null } else { json!(cable == 1.0) },
                "charging": state == 4.0,
                "carState": if error { json!("error") } else if state == 2.0 || state == 3.0 || state == 8.0 { json!("waiting") } else if state == 6.0 { json!("complete") } else { Value::Null },
                "powerW": n(w(&p, 0) * 65536.0 + w(&p, 1)),
                "currentA": n(crate::wallbox_io::js_max_of(&[w(&c12, 0), w(&c12, 2), c3]) / 10.0),
                "vehicleSocPct": null,
                "raw": {"state": n(state), "errorCode": n(err_code), "energyWh": energy, "fallback": self.fallback.load(Ordering::SeqCst)},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(self.name, &e))
    }
}
