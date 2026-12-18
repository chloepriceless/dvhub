//! `services/wallbox/schneider.js` @84694cce — Schneider EVlink Pro AC über Modbus TCP (Unit 255). Je nach Firmware
//! Holding- (FC3/FC6) oder Input-Register (FC4/FC16), beim ersten Zugriff ermittelt. 4000 Lebenszeichen/Modus,
//! 4004 Strom.

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::wallbox_adapters::Settings;
use crate::wallbox_io::{Charger, ChargerRef, Io, js_max, js_max_of, js_min, js_round, n, read_only_res};
use crate::wallbox_mb::{Mb, configured, fail, target, unit_in, w};
use crate::wallbox_steps::{StepOpts, check_step};

const NAME: &str = "Schneider";
const MISSING: &str = "Schneider: keine Adresse eingetragen oder Modbus nicht verfügbar";
const MAX_A: f64 = 32.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Holding,
    Input,
}

pub struct Schneider {
    s: Settings,
    io: Io,
    mode: Mutex<Option<Mode>>,
    controlling: AtomicBool,
}

pub fn create_schneider_adapter(s: Settings, io: Io) -> ChargerRef {
    Arc::new(Schneider { s, io, mode: Mutex::new(None), controlling: AtomicBool::new(false) })
}

fn f32w(lo: f64, hi: f64) -> f64 {
    let [a, b] = ((hi as i64 & 0xffff) as u16).to_be_bytes();
    let [c, d] = ((lo as i64 & 0xffff) as u16).to_be_bytes();
    f64::from(f32::from_be_bytes([a, b, c, d]))
}

fn u64w(r: &[f64]) -> f64 {
    r.iter().enumerate().fold(0.0, |acc, (i, x)| acc + x * 2f64.powi(16 * i as i32))
}

impl Schneider {
    fn t(&self) -> Option<Mb> {
        target(&self.s, &self.io, unit_in(1.0, 255.0, 255))
    }
    fn mode(&self) -> Option<Mode> {
        *self.mode.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn set_mode(&self, m: Mode) {
        *self.mode.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(m);
    }
    async fn read(&self, x: &Mb, address: u16, quantity: u16) -> Result<Vec<f64>, String> {
        match self.mode() {
            None => match x.read(3, address, quantity).await {
                Ok(v) => {
                    self.set_mode(Mode::Holding);
                    Ok(v)
                }
                Err(e) => match x.read(4, address, quantity).await {
                    Ok(v) => {
                        self.set_mode(Mode::Input);
                        Ok(v)
                    }
                    Err(_) => Err(e),
                },
            },
            Some(Mode::Input) => x.read(4, address, quantity).await,
            Some(Mode::Holding) => x.read(3, address, quantity).await,
        }
    }
    async fn write(&self, x: &Mb, address: u16, value: f64) -> Result<(), String> {
        if self.mode().is_none() {
            self.read(x, 4004, 1).await?;
        }
        if self.mode() == Some(Mode::Input) { x.multiple(address, &[value]).await } else { x.single(address, value).await }
    }
    async fn setpoint(&self, x: &Mb, a: f64, o: &StepOpts) -> Result<(), String> {
        self.write(x, 4000, 1.0).await?;
        check_step(o)?;
        self.write(x, 4004, a).await?;
        self.controlling.store(true, Ordering::SeqCst);
        Ok(())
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
        if !x.caps.single && !x.caps.multiple {
            return json!({"ok": false, "error": "Schneider: Modbus-Schreiben nicht verfügbar"});
        }
        match f(x).await {
            Ok(()) => json!({"ok": true}),
            Err(e) => fail(NAME, &e),
        }
    }
}

#[async_trait]
impl Charger for Schneider {
    fn kind(&self) -> &'static str {
        "schneider"
    }
    fn is_configured(&self) -> bool {
        configured(&self.s, &self.io)
    }
    async fn charge(&self, a: f64, o: &StepOpts) -> Value {
        self.control(|x| async move { self.setpoint(&x, js_min(MAX_A, js_max(6.0, a.floor())), o).await }).await
    }
    async fn stop(&self, _o: &StepOpts) -> Value {
        self.control(|x| async move { self.setpoint(&x, 0.0, &StepOpts::default()).await }).await
    }
    async fn release(&self) -> Value {
        self.control(|x| async move {
            self.write(&x, 4004, MAX_A).await?;
            self.write(&x, 4000, 2.0).await?;
            self.controlling.store(false, Ordering::SeqCst);
            Ok(())
        })
        .await
    }
    async fn status(&self, _fresh: bool) -> Value {
        let Some(x) = self.t() else { return json!({"ok": false, "error": MISSING}) };
        let r: Result<Value, String> = async {
            if self.controlling.load(Ordering::SeqCst) && !self.io.read_only() && !self.io.halted() {
                let life = w(&self.read(&x, 4000, 1).await?, 0);
                if life == 0.0 {
                    self.write(&x, 4000, 1.0).await?;
                }
            }
            let ev = w(&self.read(&x, 1, 1).await?, 0);
            let ocpp = w(&self.read(&x, 150, 1).await?, 0);
            let c = self.read(&x, 2999, 6).await?;
            let p = self.read(&x, 3059, 2).await?;
            let energy = match self.read(&x, 3203, 4).await {
                Ok(e) => n(u64w(&e)),
                Err(_) => Value::Null,
            };
            let error = ev == 0.0 || ev == 1.0 || ev == 10.0 || ev == 11.0 || ocpp == 9.0;
            let charging = ev == 8.0 || ev == 9.0;
            let connected = if error { None } else { Some([3.0, 4.0, 5.0, 7.0, 8.0, 9.0].contains(&ev)) };
            let amps: Vec<f64> = [f32w(w(&c, 0), w(&c, 1)), f32w(w(&c, 2), w(&c, 3)), f32w(w(&c, 4), w(&c, 5))].into_iter().filter(|v| v.is_finite()).collect();
            let kw = f32w(w(&p, 0), w(&p, 1));
            let mode = match self.mode() {
                Some(Mode::Holding) => json!("holding"),
                Some(Mode::Input) => json!("input"),
                None => Value::Null,
            };
            Ok(json!({
                "ok": true,
                "connected": connected,
                "charging": charging,
                "carState": if error { json!("error") } else if charging { json!("charging") } else if connected == Some(true) { json!("waiting") } else { Value::Null },
                "powerW": if kw.is_finite() { n(js_round(kw * 1000.0)) } else { Value::Null },
                "currentA": if amps.is_empty() { Value::Null } else { n(js_round(js_max_of(&amps) * 10.0) / 10.0) },
                "vehicleSocPct": null,
                "raw": {"evState": n(ev), "ocppStatus": n(ocpp), "energyWh": energy, "registers": mode},
            }))
        }
        .await;
        r.unwrap_or_else(|e| fail(NAME, &e))
    }
}
