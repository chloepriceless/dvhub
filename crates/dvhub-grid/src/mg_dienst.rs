//! Schale des Dienstes der zweiten GX ([`crate::multi_gx_multi_gx::MultiGx`]) im Prozess: alle 5 s ein Takt
//! (Node `safeInterval('multi-gx', tick, MULTI_GX_TICK_MS)`). Lesen über den Port `register_read` (mit
//! eigenem Ziel `host:port`), Schreiben 2716/2717 durch das Tor (`submit_legacy`, Gerät `gx2`, Verbindung als
//! Richtlinie angemeldet), Scheibe `multiGx`, bei Verfügbarkeitswechsel EOS-Neuplanung.

use crate::multi_gx_multi_gx::{MULTI_GX_GATE_DEVICE, MULTI_GX_TICK_MS, MgConf, MgEnv, MultiGx, TIMEOUT_MS, release_state};
use crate::netz::node_state;
use dvhub_config::js::to_number;
use dvhub_core::ports::{RegisterReadRequest, RegisterTarget};
use dvhub_core::{Ctx, LegacyFn, LegacyTarget, LegacyWire, Service, Severity, Slice, SliceWriter};
use dvhub_gate::{GateOp, ReleaseState};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

struct CtxEnv<'a> {
    ctx: &'a Ctx,
    slice: &'a SliceWriter,
    base: Instant,
    /// Zuletzt am Tor angemeldete Verbindung (`host`, `port`, `unitId`).
    conn: &'a mut Option<(String, f64, f64)>,
    /// `state.multiGxHandoff` der Boden-Übergabe ([`crate::mg_boden::Boden`]).
    handoff: &'a std::sync::Mutex<Value>,
    resync: &'a Arc<EosResync>,
    /// Rücknahme-Lauf im Not-Halt.
    halt_run: Option<dvhub_core::LegacyRun>,
}

#[async_trait::async_trait]
impl MgEnv for CtxEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn mono(&mut self) -> f64 {
        self.base.elapsed().as_secs_f64() * 1000.0
    }
    fn cfg(&mut self) -> Value {
        self.ctx.config.current().effective_config.clone()
    }
    fn state(&mut self) -> Value {
        let mut s = node_state(self.ctx);
        if let Some(o) = s.as_object_mut() {
            o.insert("multiGxHandoff".into(), self.handoff.lock().map(|h| h.clone()).unwrap_or(Value::Null));
        }
        s
    }
    fn battery_power_stamp(&mut self) -> Option<f64> {
        None
    }
    async fn read(&mut self, c: &MgConf, fc: u8, address: u16, quantity: u16) -> Result<Value, String> {
        let req = RegisterReadRequest {
            target: Some(RegisterTarget { host: c.host.clone(), port: c.port as u16 }),
            fc,
            address,
            quantity,
            unit_id: Some(c.unit_id as u8),
            timeout_ms: Some(TIMEOUT_MS),
        };
        self.ctx.ports.register_read.get().read(req).await.map(|w| json!(w)).map_err(|e| e.node_text())
    }
    fn sync_release(&mut self, cfg: &Value) {
        let st = match release_state(cfg) {
            "open" => ReleaseState::Open,
            "profileInvalid" => ReleaseState::ProfileInvalid,
            _ => ReleaseState::SetupIncomplete,
        };
        self.ctx.gate.set_release(MULTI_GX_GATE_DEVICE, st);
    }
    async fn submit(&mut self, op: Value) -> Result<(), String> {
        let a = &op["args"];
        let conn = (a["host"].as_str().unwrap_or_default().to_string(), to_number(a.get("port")), to_number(a.get("unitId")));
        if self.conn.as_ref() != Some(&conn) {
            let write: Option<dvhub_config::profile::WriteConf> = serde_json::from_value(json!({
                "enabled": true, "fc": 16, "address": 2716, "writeType": "int32", "signed": true,
                "host": conn.0, "port": conn.1, "unitId": conn.2, "timeoutMs": TIMEOUT_MS}))
            .ok();
            let mut pts = std::collections::BTreeMap::new();
            pts.insert("gridSetpointW".to_string(), dvhub_gate::multi_gx_policy(write));
            self.ctx.gate.set_device_policies(MULTI_GX_GATE_DEVICE, pts).await.map_err(|e| format!("{e:?}"))?;
            *self.conn = Some(conn.clone());
        }
        let mut node = op.clone();
        if let Some(o) = node.as_object_mut() {
            o.remove("args");
            o.insert("lease".into(), Value::Null);
            o.insert("constraints".into(), json!({"set": {}, "caps": {}, "enforcedBy": []}));
            o.insert("validUntilMs".into(), Value::Null);
        }
        let gop = GateOp::from_json(&node)?;
        let words: Vec<u16> =
            a["values"].as_array().map(|v| v.iter().filter_map(|w| w.as_u64().map(|x| x as u16)).collect()).unwrap_or_default();
        let wire = LegacyWire {
            func: LegacyFn::WriteRegisters,
            address: 2716,
            words,
            unit: Some(conn.2 as u8),
            target: LegacyTarget::from_json(a),
        };
        let r = self.ctx.gate.submit_legacy(gop, wire, self.halt_run.as_ref()).await;
        let outcome = serde_json::to_value(r.outcome).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        match outcome.as_str() {
            "ok" | "skipped_unchanged" => Ok(()),
            "blocked_readonly" => Err("Schreibzugriff im Lese-Modus abgelehnt (Modbus fc=16)".into()),
            "error" => Err(r.detail.unwrap_or_else(|| "Modbus-Fehler".into())),
            o => Err(format!(
                "Schreibtor: {o}{} {MULTI_GX_GATE_DEVICE}/gridSetpointW",
                r.detail.map_or(String::new(), |d| format!(" ({d})"))
            )),
        }
    }
    fn on_availability(&mut self, included: bool) {
        // Node `createEosResyncOnAvailability`: erst EOS-Config abgleichen, nur bei Erfolg neu planen.
        self.resync.trigger(self.ctx, included);
    }
    fn publish(&mut self, v: Value) {
        self.slice.set(v);
    }
    fn log(&mut self, event: &str, data: Value, level: Option<&str>) {
        let sev = match level {
            Some("error") => Severity::Error,
            Some("warn") => Severity::Warn,
            _ => Severity::Info,
        };
        self.ctx.events.push(event, data, sev);
    }
}

/// Dienst `multi_gx`.
pub struct MgTakt {
    handoff: Arc<std::sync::Mutex<Value>>,
    running: tokio::sync::Mutex<Option<Laeuft>>,
}

/// Regler und Umgebung zwischen den Takten; der Not-Halt nimmt damit den eigenen Sollwert zurück.
struct Laeuft {
    ctx: Ctx,
    slice: SliceWriter,
    base: Instant,
    mg: MultiGx,
    conn: Option<(String, f64, f64)>,
    resync: Arc<EosResync>,
}

impl Laeuft {
    fn parts<'a>(
        &'a mut self,
        handoff: &'a std::sync::Mutex<Value>,
        halt_run: Option<dvhub_core::LegacyRun>,
    ) -> (&'a mut MultiGx, CtxEnv<'a>) {
        let Self { ctx, slice, base, mg, conn, resync } = self;
        (mg, CtxEnv { ctx, slice, base: *base, conn, handoff, resync, halt_run })
    }
}

impl MgTakt {
    pub fn new(handoff: Arc<std::sync::Mutex<Value>>) -> Arc<Self> {
        Arc::new(Self { handoff, running: Default::default() })
    }

    /// Not-Halt: eigenen Sollwert am zweiten GX auf 0 W ([`MultiGx::emergency_stop`]); ein laufender Takt kommt vorher zu Ende.
    pub async fn emergency_stop(&self) -> Value {
        let mut g = self.running.lock().await;
        let Some(l) = g.as_mut().filter(|l| l.ctx.gate.is_halted()) else { return Value::Null };
        let run = l.ctx.gate.admit_legacy_run(MULTI_GX_GATE_DEVICE, Some("emergency_stop_release"));
        let (mg, mut env) = l.parts(&self.handoff, Some(run));
        mg.emergency_stop(&mut env).await
    }
}

#[async_trait::async_trait]
impl Service for MgTakt {
    fn name(&self) -> &'static str {
        "multi_gx"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let Ok(slice) = ctx.state.writer(Slice::MultiGx) else { return Ok(()) };
        let stop = ctx.shutdown.clone();
        {
            let cfg = ctx.config.current().effective_config.clone();
            let c = crate::multi_gx_multi_gx::mg_conf(&cfg);
            slice.set(json!({"enabled": c.enabled, "online": null, "socPct": null, "batteryPowerW": null, "acInW": null,
                "minSocPct": null, "setpointW": 0, "desiredBatteryW": 0, "sharePct": null, "totalBatteryW": null,
                "reason": "starting", "errors": 0, "updatedAt": ctx.clock.now_ms()}));
        }
        *self.running.lock().await =
            Some(Laeuft { ctx: ctx.clone(), slice, base: Instant::now(), mg: MultiGx::new(), conn: None, resync: EosResync::new() });
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(MULTI_GX_TICK_MS));
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = iv.tick() => {
                        let mut g = self.running.lock().await;
                        let Some(l) = g.as_mut() else { return };
                        let (mg, mut env) = l.parts(&self.handoff, None);
                        if let Err(e) = mg.tick(&mut env).await {
                            ctx.events.push("safe_interval_error", json!({"name": "multi-gx", "error": e}), Severity::Error);
                        }
                    }
                    () = stop.wait() => break,
                }
            }
            *self.running.lock().await = None;
        });
        Ok(())
    }
    async fn stop(&self) {}
}

/// Wiederholung nach Fehlschlag (`retryMs`) und Höchstzahl (`maxRetries`) von `createEosResyncOnAvailability`.
const RESYNC_RETRY_MS: u64 = 60_000;
const RESYNC_MAX_RETRIES: u32 = 3;

/// Node `createEosResyncOnAvailability({ sync, replan, pushLog })` (services/multi-gx/index.js:65, server.js:1847):
/// Wird die zweite Anlage steuerbar oder fällt sie aus, ändert sich der Akku, mit dem EOS plant. Erst das Akku-Modell
/// an EOS (`eos_config_sync.sync()`; ohne Abgleich gilt `{ ok: true }`), NUR bei Erfolg (`ok !== false`) neu planen
/// (`multi_gx_online`/`multi_gx_offline`). Fehlschlag → `multi_gx_eos_resync_failed`, nach 60 s erneut, höchstens
/// 3-mal; ein neuer Wechsel ersetzt einen laufenden Versuch (Generation).
pub struct EosResync {
    generation: AtomicU64,
}

impl EosResync {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { generation: AtomicU64::new(0) })
    }

    /// Verfügbarkeitswechsel melden (`included` = steuerbar). Läuft im Hintergrund.
    pub fn trigger(self: &Arc<Self>, ctx: &Ctx, included: bool) {
        let gen_now = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (me, ctx) = (Arc::clone(self), ctx.clone());
        tokio::spawn(async move {
            let mut retry = 0u32;
            loop {
                if me.generation.load(Ordering::SeqCst) != gen_now {
                    return;
                }
                let sync = ctx.ports.eos_config_sync.get();
                let result = if sync.available() { sync.sync().await } else { json!({"ok": true}) };
                if me.generation.load(Ordering::SeqCst) != gen_now {
                    return;
                }
                if result.get("ok") != Some(&Value::Bool(false)) {
                    ctx.ports.eos_replan.get().request_replan(if included { "multi_gx_online" } else { "multi_gx_offline" });
                    return;
                }
                let errors = result.get("errors").filter(|e| !e.is_null()).cloned().unwrap_or(Value::Null);
                ctx.events.push(
                    "multi_gx_eos_resync_failed",
                    json!({"included": included, "retry": retry, "errors": errors}),
                    Severity::Info,
                );
                if retry >= RESYNC_MAX_RETRIES {
                    return;
                }
                retry += 1;
                tokio::time::sleep(Duration::from_millis(RESYNC_RETRY_MS)).await;
            }
        });
    }
}
