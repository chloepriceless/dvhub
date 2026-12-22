//! Gemeinsamer Zustand der Dienste von `dvhub-grid` im Prozess und ihr Beitrag zum Regeltakt (`ctx.ports.grid_hooks`).
//!
//! `routes()` und `services()` werden getrennt aufgerufen; die Routen finden den Zustand zur Anfragezeit über
//! [`lookup`] (je Datenordner einer; ein neuer `services()`-Aufruf ersetzt ihn). Ohne Dienst antworten die Routen wie
//! Node ohne `ctx.p14a` (503).

use crate::gc_dienst::GcRuntime;
use crate::grid_share::GridShareHooks;
use crate::p14a_dienst::P14aRuntime;
use crate::ps_dienst::PsRuntime;
use dvhub_core::ports::{GridHooks, PeakClamp};
use dvhub_core::{Ctx, Slice};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Dienste von `dvhub-grid` in einem Prozess.
pub struct Netz {
    pub p14a: Arc<P14aRuntime>,
    pub ps: Arc<PsRuntime>,
    pub gc: Arc<GcRuntime>,
    /// Netzstrom im Akku: zählend, wenn das Tor schreiben darf (Node `readOnly: !IS_RUNTIME_PROCESS`).
    pub grid_share: Arc<crate::grid_share::GridShareView>,
    /// EOS-Schwelle (Node schedule-eval `eosThreshold`), je Steuertakt über [`Netz::eos_threshold_tick`].
    et: Mutex<crate::eos_threshold_assist::EosThresholdAssist>,
    /// Peak-Shaving-Entladetakt (Node schedule-eval `peakShavingDischargeTick`), über [`Netz::after_setpoints`].
    discharge: tokio::sync::Mutex<crate::ps_entladen::DischargeTick>,
    /// Boden-Übergabe der zweiten GX (Node `floorHandoff`).
    pub boden: crate::mg_boden::Boden,
    /// Eingebaute Peak-Shaving-Funktion (Node `peakShavingBuiltin`), beim ersten Takt angelegt (liest die Sicherung).
    builtin: tokio::sync::Mutex<(Option<crate::peak_shaving_builtin::BuiltinPs>, Option<(String, Value, Value, Value)>)>,
    base: std::time::Instant,
}

impl Netz {
    /// Dienste anlegen und verbinden: der Netzanschluss-Wächter liefert §14a und Peak Shaving die Akku-Hilfe (Node
    /// `ctx.batteryAssist`), §14a die EEBUS-Grenzen; der Wächter stößt §14a an, wenn sich EEBUS-Grenzen ändern.
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        let netz = Arc::new(Self {
            p14a: P14aRuntime::new(ctx),
            ps: PsRuntime::new(ctx),
            gc: GcRuntime::new(ctx),
            grid_share: Arc::new(
                if ctx.gate.is_read_only() {
                    crate::grid_share::GridShareView::new(ctx.paths.data_dir.clone())
                } else {
                    crate::grid_share::GridShareView::counting(ctx.paths.data_dir.clone())
                }
                .with_mono_base(ctx.clock.mono()),
            ),
            discharge: tokio::sync::Mutex::new(crate::ps_entladen::DischargeTick::new()),
            boden: crate::mg_boden::Boden::new(ctx),
            builtin: tokio::sync::Mutex::new((None, None)),
            base: ctx.clock.mono(),
            et: Mutex::new(crate::eos_threshold_assist::EosThresholdAssist::new()),
        });
        let assist: Arc<dyn AssistProvider> = Arc::new(crate::gc_dienst::GcAssist { rt: Arc::clone(&netz.gc), ctx: ctx.clone() });
        let _ = netz.ps.assist_provider.set(Arc::clone(&assist));
        let _ = netz.p14a.assist_provider.set(assist);
        let _ = netz.gc.p14a.set(Arc::clone(&netz.p14a));
        netz
    }
}

/// Akku-Hilfe des Netzanschluss-Wächters (Node `ctx.batteryAssist`: `request`, `release`, `status`), JSON wie Node.
pub trait AssistProvider: Send + Sync {
    fn request(&self, req: &Value) -> Value;
    fn release(&self, source: &str);
    fn status(&self, source: &str) -> Value;
    /// Grenzen der EEBUS-Geräte (Node `ctx.gridConnection.eebusCaps()`), `null` = ohne Wächter.
    fn eebus_caps(&self) -> Value {
        Value::Null
    }
}

/// Node `ctx.state` aus den Zustandsscheiben (`victron`, `meter`, `ctrl`, `schedule`, `sungrowSecond`, `multiGx`); eine leere
/// Scheibe fehlt bzw. ist `{}` wie im frischen Node-Zustand.
pub fn node_state(ctx: &Ctx) -> Value {
    let mut o = Map::new();
    for (k, s, obj) in [
        ("victron", Slice::Victron, true),
        ("meter", Slice::Meter, true),
        ("ctrl", Slice::Ctrl, true),
        ("schedule", Slice::Schedule, true),
        ("sungrowSecond", Slice::SungrowSecond, false),
        ("multiGx", Slice::MultiGx, false),
    ] {
        let v = ctx.state.get(s);
        if v.is_null() {
            if obj {
                o.insert(k.into(), Value::Object(Map::new()));
            }
        } else {
            o.insert(k.into(), (*v).clone());
        }
    }
    Value::Object(o)
}

impl Netz {
    /// EOS-Schwelle je Steuertakt mit der wirksamen `gridSetpointW`-Regel (`None` = keine), vor dem Schreiben des
    /// Sollwerts (Node schedule-eval 3176–3185). Ergebnis = neuer `state.ctrl.eosThreshold` (Kern setzt ihn);
    /// ein Fehler wird wie in Node nur gemeldet.
    /// Steuertakt nach den Sollwerten (Node schedule-eval 3452–3458; `GridTakt::after_setpoints`):
    /// Peak-Shaving-Entladetakt, dann die eingebaute Funktion (Node `peakShavingBuiltin.tick()`), beide mit
    /// Kern-Zugang; ihr Zustand landet in `state.ctrl._peakShaving.builtin`. Fehler protokollieren sie selbst.
    pub async fn after_setpoints(&self, ctx: &Ctx, cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        {
            let mut env = crate::ps_entladen::CtxDtEnv { ctx, ps: &self.ps, base: self.base };
            self.discharge.lock().await.tick(&mut env, kern, cfg).await;
        }
        let mut guard = self.builtin.lock().await;
        let (bi, conn) = &mut *guard;
        let mut env = crate::peak_shaving_builtin::CtxBiEnv { ctx, ps: &self.ps, kern, base: self.base, cfg, conn };
        let bi = bi.get_or_insert_with(|| crate::peak_shaving_builtin::BuiltinPs::new(&mut env));
        bi.tick(&mut env).await;
        if bi.has_entry() {
            let mut ps = match env.kern.ctrl_get("_peakShaving") {
                Some(Value::Object(m)) => m,
                _ => serde_json::Map::new(),
            };
            if ps.get("builtin") != Some(bi.info()) {
                ps.insert("builtin".into(), bi.info().clone());
                env.kern.ctrl_set("_peakShaving", Value::Object(ps));
            }
        }
    }

    /// Peak Shaving, das im Wechselrichter weiterläuft. Der Not-Halt fasst es nicht an: dazu gehörte auch die Akku-Reserve
    /// (Mindest-Ladestand), und die bleibt im Not-Halt immer stehen. `Null` = nichts gesetzt.
    pub async fn builtin_in_halt(&self) -> Value {
        let g = self.builtin.lock().await;
        if !g.0.as_ref().is_some_and(crate::peak_shaving_builtin::BuiltinPs::holds_values) {
            return Value::Null;
        }
        json!({"ok": false, "retry": false, "error": "läuft im Gerät weiter; DVhub ändert es im Not-Halt nicht"})
    }

    /// Steuertakt vor den Sollwerten (Node schedule-eval 3163; `GridTakt::floor_handoff_maintain`): Boden-Übergabe.
    pub async fn floor_handoff_maintain(&self, ctx: &Ctx, cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        self.boden.maintain(ctx, &self.gc, cfg, kern).await;
    }

    /// Entlade-Boden des Kerns (Node schedule-eval 2410): Einspeise-Sollwert, der statt 0 durchgeht.
    pub fn floor_hold(&self, ctx: &Ctx, cfg: &Value, req: &Value, kern_state: &Value) -> Option<f64> {
        self.boden.floor_hold(ctx, &self.gc, cfg, req, kern_state)
    }

    /// Not-Halt-Tor des Kerns (Node schedule-eval 1966): genau dieses Rückschreiben der Übergabe darf durch.
    pub fn floor_stop_restore(&self, value: f64) -> bool {
        self.boden.is_stop_restore(value)
    }

    pub fn eos_threshold_tick(self: &Arc<Self>, ctx: &Ctx, rule: Option<&Value>) -> Value {
        let mut env = EtCtxEnv { ctx, netz: self, assist: crate::gc_dienst::GcAssist { rt: Arc::clone(&self.gc), ctx: ctx.clone() } };
        let mut et = self.et.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Err(e) = et.tick(&mut env, rule) {
            ctx.events.push("eos_threshold_error", serde_json::json!({"error": e}), dvhub_core::Severity::Warn);
        }
        et.info.clone()
    }
}

struct EtCtxEnv<'a> {
    ctx: &'a Ctx,
    netz: &'a Arc<Netz>,
    assist: crate::gc_dienst::GcAssist,
}

impl crate::eos_threshold_assist::EtEnv for EtCtxEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn cfg(&mut self) -> Value {
        self.ctx.config.current().effective_config.clone()
    }
    fn paused(&mut self) -> bool {
        self.ctx.state.get(Slice::Ctrl).get("discretionaryWritesPaused") == Some(&Value::Bool(true))
    }
    fn assist(&mut self) -> Option<crate::eos_threshold_assist::AssistShape> {
        Some(crate::eos_threshold_assist::AssistShape { request: true, release: true, status: true })
    }
    fn assist_request(&mut self, q: &Value) -> Value {
        self.assist.request(q)
    }
    fn assist_release(&mut self, source: &str) {
        self.assist.release(source);
    }
    fn assist_status(&mut self, source: &str) -> Result<Value, String> {
        Ok(self.assist.status(source))
    }
    fn ps_target_w(&mut self) -> Result<Value, String> {
        let cfg = self.cfg();
        Ok(self.netz.ps.eos_target_w(self.ctx, &cfg).map_or(Value::Null, dvhub_config::js::num))
    }
    fn log(&mut self, event: &str, data: Value) {
        self.ctx.events.push(event, data, dvhub_core::Severity::Info);
    }
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Arc<Netz>>> {
    static R: OnceLock<Mutex<HashMap<PathBuf, Arc<Netz>>>> = OnceLock::new();
    R.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Zustand für diesen Datenordner anmelden.
pub fn register(ctx: &Ctx, netz: Arc<Netz>) {
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(ctx.paths.data_dir.clone(), netz);
}

/// Angemeldeter Zustand (oder `None`, wenn `services()` nicht lief).
pub fn lookup(ctx: &Ctx) -> Option<Arc<Netz>> {
    registry().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&ctx.paths.data_dir).cloned()
}

/// Beitrag von `dvhub-grid` zum Regeltakt: Sperre „Netzstrom im Akku“ (Lese-Sicht des Zählers), Decke und Entlade-Boden des
/// Netzanschluss-Wächters samt Merker der Akku-Hilfe, §14a-Anteil des Akkus (`state.ctrl.p14aBatteryGridW`),
/// Peak-Shaving-Deckel des Netz-Sollwerts.
pub struct NetzHooks {
    grid_share: GridShareHooks,
    netz: Arc<Netz>,
    ctx: Ctx,
}

impl NetzHooks {
    pub fn new(ctx: &Ctx, netz: Arc<Netz>) -> Self {
        Self { grid_share: GridShareHooks::new(ctx, Arc::clone(&netz.grid_share)), netz, ctx: ctx.clone() }
    }
}

impl GridHooks for NetzHooks {
    fn grid_share_locked(&self) -> bool {
        self.grid_share.grid_share_locked()
    }
    fn battery_ceiling_w(&self) -> Option<f64> {
        self.netz.gc.battery_ceiling_w(&self.ctx)
    }
    fn discharge_floor_w(&self) -> Option<f64> {
        self.netz.gc.discharge_floor_w(&self.ctx)
    }
    fn persisted_restore_w(&self) -> Option<f64> {
        self.netz.gc.persisted_restore_w()
    }
    fn p14a_battery_grid_w(&self) -> Option<f64> {
        self.netz.p14a.battery_grid_w()
    }
    fn p14a_wallbox_cap_w(&self) -> Option<f64> {
        self.netz.p14a.wallbox_cap_w()
    }
    /// Node `ctx.p14a.update()`; EEBUS ruft ohne eigene Sperre (Rückgriff auf seine Geräteliste).
    fn p14a_update(&self) -> bool {
        self.netz.p14a.update(&self.ctx);
        true
    }
    /// Node `ctx.p14a.pminW()`.
    fn p14a_pmin_w(&self) -> f64 {
        self.netz.p14a.pmin_w(&self.ctx)
    }
    fn peak_shaving_clamp(&self, cfg: &Value, value: f64, _source: &str) -> Option<PeakClamp> {
        self.netz.ps.clamp(&self.ctx, cfg, value)
    }
    /// Mehr-GX: beide Akkus in der Planung (Node `planningCfg`); ohne Folge-GX oder bei Sungrow unverändert.
    fn planning_cfg(&self, cfg: &Value) -> Value {
        crate::multi_gx_planning::planning_cfg(&node_state(&self.ctx), cfg)
    }
    fn follower_battery(&self) -> Option<(f64, f64)> {
        let cfg = self.ctx.config.effective();
        crate::multi_gx_planning::follower_battery_for_flow(&node_state(&self.ctx), Some(&cfg), self.ctx.clock.now_ms() as f64, None)
    }
    /// Node `ctx.peakShaving.eosTargetW(cfg)`: an die erreichte Spitze angepasstes Ziel.
    fn peak_shaving_eos_target_w(&self, cfg: &Value) -> Option<f64> {
        self.netz.ps.eos_target_w(&self.ctx, cfg)
    }
    /// Node schedule-eval `eosThreshold.tick(rule)`.
    fn eos_threshold_tick(&self, rule: Option<&Value>) -> Value {
        self.netz.eos_threshold_tick(&self.ctx, rule)
    }
    /// Node `floorHandoff.onFloorHold(...)` in `applyControlTarget` (schedule-eval 2410).
    fn floor_hold(&self, cfg: &Value, req: &Value, kern_state: &Value) -> Option<f64> {
        self.netz.floor_hold(&self.ctx, cfg, req, kern_state)
    }
    /// Node `floorHandoff.isStopRestore(value)` am Not-Halt-Tor (schedule-eval 1966).
    fn floor_stop_restore(&self, value: f64) -> bool {
        self.netz.floor_stop_restore(value)
    }
    /// Node `planningSocPct(ctx, cfg)`, Folge-GX-Zweig: Ladestand beider Akkus nach Kapazität gewichtet. `victron` ist
    /// die Sicht des Aufrufers (Takt-Kopie), der Rest des Zustands kommt aus den Scheiben.
    fn planning_soc_pct(&self, victron: &Value) -> Option<Value> {
        let state = with_victron(node_state(&self.ctx), victron);
        let cfg = self.ctx.config.current().effective_config.clone();
        crate::multi_gx_planning::planning_soc_pct(&state, Some(&cfg)).or_else(|| victron.get("soc").cloned())
    }
    /// Node `planningMinSocPct(ctx, primary)`, Folge-GX-Zweig.
    fn planning_min_soc_pct(&self, primary: f64) -> f64 {
        let cfg = self.ctx.config.current().effective_config.clone();
        crate::multi_gx_planning::planning_min_soc_pct(&node_state(&self.ctx), Some(&cfg), &dvhub_config::js::num(primary))
            .map_or(primary, |v| v.as_f64().unwrap_or(f64::NAN))
    }
}

/// Node-Zustand mit der `victron`-Sicht des Aufrufers.
fn with_victron(mut state: Value, victron: &Value) -> Value {
    if let Some(o) = state.as_object_mut() {
        o.insert("victron".into(), victron.clone());
    }
    state
}

/// Netzanschluss-Deckel je Gerät (`ctx.ports.grid`, P04-11): Node `ctx.gridConnection.capW(id)`.
impl dvhub_core::ports::GridConstraints for NetzHooks {
    /// Keine Node-Entsprechung und kein Leser: leer.
    fn limits(&self) -> dvhub_core::ports::GridLimits {
        dvhub_core::ports::GridLimits::default()
    }
    fn cap_w(&self, id: &str) -> Option<f64> {
        self.netz.gc.cap_w(&self.ctx, id)
    }
}

/// §14a-Sicht für die evcc-Brücke (`ctx.ports.p14a_view`, P04-11): Node `ctx.p14a.limitsKnown()`.
impl dvhub_core::ports::P14aView for NetzHooks {
    fn limits_known(&self) -> bool {
        self.netz.p14a.limits_known(&self.ctx)
    }
    fn evcc_cap_w(&self, id: &str) -> Option<f64> {
        self.netz.p14a.evcc_cap_w(id)
    }
}

/// Takt-Teile mit Kern-Zugang (`ctx.ports.grid_takt`): Boden-Übergabe vor den Sollwerten,
/// Peak-Shaving-Entladetakt und eingebaute Funktion danach.
#[async_trait::async_trait]
impl dvhub_core::ports::GridTakt for NetzHooks {
    async fn floor_handoff_maintain(&self, cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        self.netz.floor_handoff_maintain(&self.ctx, cfg, kern).await;
    }
    async fn after_setpoints(&self, cfg: &Value, kern: &mut dyn dvhub_core::ports::KernTakt) {
        self.netz.after_setpoints(&self.ctx, cfg, kern).await;
    }
}
