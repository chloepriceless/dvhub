//! `services/clock-check.js` @84694cce: Uhrprüfung per SNTP (Standard `pool.ntp.org`, erste Prüfung nach 60 s,
//! dann stündlich). Ergebnis in der Scheibe `clock` (`/api/status.clock`), Warnung einmal je Abweichung.
//!
//! Der Container kann die Uhr nicht stellen – die Prüfung meldet nur. Abfrage über [`SntpQuery`] (Tests stellen
//! einen Ersatz; im Prüfstand ohne Netz endet sie mit Fehler, wie Node).

use async_trait::async_trait;
use dvhub_config::js::to_number;
use dvhub_core::Ctx;
use dvhub_core::state::{Slice, SliceWriter};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const CLOCK_CHECK_INTERVAL: Duration = Duration::from_secs(3600);
pub const CLOCK_CHECK_FIRST_DELAY: Duration = Duration::from_secs(60);
pub const CLOCK_WARN_OFFSET_MS: f64 = 2000.0;
const NTP_EPOCH_OFFSET_S: f64 = 2_208_988_800.0;
pub const DEFAULT_SERVER: &str = "pool.ntp.org";

/// Node `buildSntpRequest(t1Ms)`: 48 Byte, LI 0 / v4 / Client, Sendezeit im Transmit-Feld.
pub fn build_sntp_request(t1_ms: f64) -> [u8; 48] {
    let mut b = [0u8; 48];
    b[0] = 0x23;
    let seconds = (t1_ms / 1000.0).floor() + NTP_EPOCH_OFFSET_S;
    let fraction = dvhub_types::js::math_round(((t1_ms % 1000.0) / 1000.0) * 4_294_967_296.0);
    b[40..44].copy_from_slice(&(seconds as i64 as u32).to_be_bytes());
    b[44..48].copy_from_slice(&(fraction as i64 as u32).to_be_bytes());
    b
}

fn read_ts(b: &[u8], off: usize) -> f64 {
    let s = f64::from(u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])) - NTP_EPOCH_OFFSET_S;
    let f = f64::from(u32::from_be_bytes([b[off + 4], b[off + 5], b[off + 6], b[off + 7]])) / 4_294_967_296.0;
    (s + f) * 1000.0
}

/// Node `parseSntpResponse(buf, t1, t4)` → `(offsetMs, delayMs)`; `offsetMs > 0`: die Box geht nach.
pub fn parse_sntp_response(b: &[u8], t1_ms: f64, t4_ms: f64) -> Option<(f64, f64)> {
    if b.len() < 48 {
        return None;
    }
    let (mode, stratum) = (b[0] & 0x07, b[1]);
    if mode != 4 || stratum == 0 || stratum > 15 {
        return None;
    }
    let (t2, t3) = (read_ts(b, 32), read_ts(b, 40));
    if !t2.is_finite() || !t3.is_finite() || t3 <= 0.0 {
        return None;
    }
    Some((((t2 - t1_ms) + (t3 - t4_ms)) / 2.0, (t4_ms - t1_ms) - (t3 - t2)))
}

/// Eine SNTP-Abfrage → `(offsetMs, delayMs)` oder Fehlertext (`timeout`, `invalid_response`, …).
#[async_trait]
pub trait SntpQuery: Send + Sync {
    async fn query(&self, server: &str) -> Result<(f64, f64), String>;
}

/// Echte UDP-Abfrage (Port 123, 4 s).
pub struct UdpSntp(pub Arc<dyn dvhub_core::Clock>);

#[async_trait]
impl SntpQuery for UdpSntp {
    async fn query(&self, server: &str) -> Result<(f64, f64), String> {
        let sock = tokio::net::UdpSocket::bind("0.0.0.0:0").await.map_err(|e| e.to_string())?;
        let run = async {
            sock.connect((server, 123)).await.map_err(|e| e.to_string())?;
            let t1 = self.0.now_ms() as f64;
            sock.send(&build_sntp_request(t1)).await.map_err(|e| e.to_string())?;
            let mut buf = [0u8; 512];
            let n = sock.recv(&mut buf).await.map_err(|e| e.to_string())?;
            parse_sntp_response(&buf[..n], t1, self.0.now_ms() as f64).ok_or_else(|| "invalid_response".to_string())
        };
        tokio::time::timeout(Duration::from_secs(4), run).await.map_err(|_| "timeout".to_string())?
    }
}

/// Node `createClockCheck(ctx)`.
pub struct ClockCheck {
    ctx: Ctx,
    query: Arc<dyn SntpQuery>,
    writer: Option<SliceWriter>,
    st: Mutex<(Value, bool)>,
}

impl ClockCheck {
    pub fn new(ctx: Ctx, query: Arc<dyn SntpQuery>) -> Arc<Self> {
        let writer = ctx.state.writer(Slice::Clock).ok();
        Arc::new(Self { ctx, query, writer, st: Mutex::new((Value::Null, false)) })
    }

    fn set(&self, v: Value) {
        if let Some(w) = &self.writer {
            w.set(v.clone());
        }
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0 = v;
    }

    /// Node `check()` → neuer `state.clock`.
    pub async fn check(&self) -> Value {
        let cfg = self.ctx.config.effective().get("clockCheck").cloned().unwrap_or(Value::Null);
        if cfg.get("enabled") == Some(&Value::Bool(false)) {
            let v = json!({ "enabled": false });
            self.set(v.clone());
            return v;
        }
        let server = cfg
            .get("server")
            .and_then(Value::as_str)
            .map(dvhub_config::js::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SERVER)
            .to_string();
        let w = to_number(cfg.get("warnOffsetMs"));
        let warn_ms = if w > 0.0 { w } else { CLOCK_WARN_OFFSET_MS };
        let now = self.ctx.clock.now_ms();
        match self.query.query(&server).await {
            Ok((offset, delay)) => {
                let rounded = dvhub_types::js::math_round(offset);
                let delay = dvhub_types::js::math_round(delay);
                let ok = rounded.abs() <= warn_ms;
                let v = json!({ "enabled": true, "ok": ok, "offsetMs": rounded as i64, "delayMs": delay as i64, "server": server, "checkedAt": now, "error": null });
                self.set(v.clone());
                let sec = dvhub_config::js::num(dvhub_types::js::math_round(rounded / 10.0) / 100.0);
                crate::web::push_log(
                    &self.ctx,
                    "clock_check",
                    json!({ "offsetMs": rounded as i64, "offsetSec": sec, "delayMs": delay as i64, "server": server, "ok": ok }),
                );
                let mut g = self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if !ok && !g.1 {
                    g.1 = true;
                    self.ctx.events.push(
                        "clock_offset_warning",
                        json!({ "offsetMs": rounded as i64, "server": server, "hint": "Systemuhr weicht ab — Zeitabgleich (NTP) des Betriebssystems prüfen; ein Container kann die Uhr nicht stellen." }),
                        dvhub_core::Severity::Warn,
                    );
                } else if ok && g.1 {
                    g.1 = false;
                    crate::web::push_log(&self.ctx, "clock_offset_ok", json!({ "offsetMs": rounded as i64, "server": server }));
                }
                v
            }
            Err(e) => {
                let prev = self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.clone();
                let mut m = prev.as_object().cloned().unwrap_or_default();
                m.insert("enabled".into(), Value::Bool(true));
                m.insert("server".into(), Value::String(server));
                m.insert("checkedAt".into(), json!(now));
                m.insert("error".into(), Value::String(e));
                if !m.contains_key("ok") {
                    m.insert("ok".into(), Value::Null);
                }
                let v = Value::Object(m);
                self.set(v.clone());
                v
            }
        }
    }

    /// Node `start()`: erste Prüfung nach 60 s, dann stündlich, bis zum Herunterfahren.
    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let sd = me.ctx.shutdown.clone();
            let mut next = CLOCK_CHECK_FIRST_DELAY;
            loop {
                tokio::select! {
                    () = tokio::time::sleep(next) => { me.check().await; }
                    () = sd.wait() => break,
                }
                next = CLOCK_CHECK_INTERVAL;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sntp_hin_und_zurueck() {
        let t1 = 1_796_724_000_123.0;
        let req = build_sntp_request(t1);
        assert_eq!(req[0], 0x23);
        let mut resp = req;
        resp[0] = 0x24; // Mode 4
        resp[1] = 2;
        // Server 1,5 s vor: t2 = t3 = t1 + 1500 (+ Laufzeit 0)
        let srv = build_sntp_request(t1 + 1500.0);
        resp[32..40].copy_from_slice(&srv[40..48]);
        resp[40..48].copy_from_slice(&srv[40..48]);
        let (off, delay) = parse_sntp_response(&resp, t1, t1).expect("antwort");
        assert!((off - 1500.0).abs() < 0.01, "{off}");
        assert!(delay.abs() < 0.01, "{delay}");
        resp[1] = 0; // kiss of death
        assert!(parse_sntp_response(&resp, t1, t1).is_none());
        assert!(parse_sntp_response(&resp[..40], t1, t1).is_none());
    }
}
