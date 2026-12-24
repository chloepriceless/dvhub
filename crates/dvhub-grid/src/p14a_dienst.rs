//! §14a-Dienst im laufenden Prozess: Umgebung aus `Ctx` für [`P14aService`], 5-s-Takt, Routen `/api/p14a/status`
//! (GET) und `/api/p14a/devices` (PUT) wie `routes-api.js` @84694cce.
//!
//! Zustand wie Node `ctx.state`: Steuer-Zustand des Regeltakts (`p14aBatteryWantW`, EEBUS-Vorgabe, Not-Halt-Pause) aus
//! der Scheibe `ctrl`, Zähler und Akku-Leistung aus den Scheiben `meter`/`victron`, ohne sie aus dem
//! Telemetrie-Port. Ergebnis geht in die eigene Scheibe `p14a` (`/api/status`). `state.ctrl` kommt über `CtrlView`,
//! EEBUS-Verbraucher über `EebusPort` (`dvhub-iface`), Wallbox-Brücke und Messwert über `WallboxPort`
//! (`dvhub-devices`), das MQTT-Relais über `MqttHubPort::subscribe`; die Leer-Umsetzungen antworten wie Node
//! ohne den Teil. Die Akku-Hilfe liefert `dvhub-grid` selbst (Netzanschluss-Wächter).

use crate::p14a_paragraph14a::{AssistCall, Cap, P14aEnv, P14aService, P14aState, RELAY_STATE_FILE, TICK_MS};
use dvhub_core::http::{Request, Response, error_json, json};
use dvhub_core::{Actor, Ctx, Service, Severity, Slice, SliceWriter};
use http::StatusCode;
use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Dienst + gemeinsamer Zustand (Routen und Regeltakt lesen ihn).
pub struct P14aRuntime {
    svc: Mutex<P14aService>,
    data_dir: PathBuf,
    /// `state.ctrl.p14aBatteryGridW` / `p14aWallboxCapW` (Regeltakt liest sie über `GridHooks`).
    ctrl: Mutex<(Value, Value)>,
    /// Anteile der weiteren evcc-Ladepunkte (`wallbox:evcc:<n>` → W), gelesen von der Brücke.
    evcc_caps: Mutex<std::collections::HashMap<String, f64>>,
    /// Scheibe `p14a` (Node `state.p14a`); `None`, wenn ein anderer sie schon hält.
    slice: Option<SliceWriter>,
    /// Akku-Hilfe und EEBUS-Grenzen des Netzanschluss-Wächters (Node `ctx.batteryAssist`, `ctx.gridConnection`).
    pub(crate) assist_provider: std::sync::OnceLock<Arc<dyn crate::netz::AssistProvider>>,
    /// Für Rückrufe (MQTT-Relais, Quittung der Wallbox-Brücke), die später wieder in den Dienst greifen.
    me: std::sync::Weak<P14aRuntime>,
}

impl P14aRuntime {
    pub fn new(ctx: &Ctx) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            svc: Mutex::new(P14aService::new()),
            data_dir: ctx.paths.data_dir.clone(),
            ctrl: Mutex::new((Value::Null, Value::Null)),
            evcc_caps: Mutex::default(),
            slice: ctx.state.writer(Slice::P14a).ok(),
            assist_provider: std::sync::OnceLock::new(),
        })
    }

    fn with<R>(&self, ctx: &Ctx, f: impl FnOnce(&mut P14aService, &mut CtxEnv<'_>) -> R) -> R {
        let mut svc = self.svc.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut env = CtxEnv::new(ctx, self);
        let r = f(&mut svc, &mut env);
        // Wallbox-Takte (Node im Mikrotask): mit Brücke nach deren Quittung neu aufteilen (CtxEnv::bridge_tick),
        // ohne Brücke gleich.
        for _ in 0..svc.take_ticks() {
            svc.bridge_tick(&mut env);
            if !env.has(Cap::BridgeTick) {
                svc.after_tick(&mut env);
            }
        }
        if let Some(w) = &self.slice {
            w.set(svc.ui());
        }
        r
    }

    pub fn update(&self, ctx: &Ctx) {
        self.with(ctx, |s, e| s.update(e));
    }

    pub fn summary(&self, ctx: &Ctx) -> Value {
        self.with(ctx, |s, e| s.summary(e))
    }

    /// Node `ctx.p14a.limitsKnown()` (für die evcc-Brücke): sind die §14a-Grenzen nach dem Start
    /// bekannt? Über den Port `p14a_view` (in `lib.rs` installiert) gelesen von `dvhub-ev`.
    pub fn limits_known(&self, ctx: &Ctx) -> bool {
        self.with(ctx, |s, e| s.limits_known(e))
    }

    /// Node `ctx.p14a.pminW()`: Mindestleistung der aktuellen Geräteliste (Ausfallgrenze der EEBUS-Steuerbox).
    pub fn pmin_w(&self, ctx: &Ctx) -> f64 {
        self.with(ctx, |s, e| s.pmin_w(e))
    }

    /// `state.ctrl.p14aBatteryGridW` (Anteil des Akkus am Budget; `None` = keine Vorgabe).
    pub fn battery_grid_w(&self) -> Option<f64> {
        self.ctrl.lock().unwrap_or_else(std::sync::PoisonError::into_inner).0.as_f64()
    }

    /// §14a-Anteil eines weiteren evcc-Ladepunkts (`wallbox:evcc:<n>`); `None` = keine Grenze.
    pub fn evcc_cap_w(&self, id: &str) -> Option<f64> {
        self.evcc_caps.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).copied()
    }

    /// `state.ctrl.p14aWallboxCapW`.
    pub fn wallbox_cap_w(&self) -> Option<f64> {
        self.ctrl.lock().unwrap_or_else(std::sync::PoisonError::into_inner).1.as_f64()
    }
}

/// Umgebung aus `Ctx` (eine je Aufruf; Konfig einmal gelesen).
struct CtxEnv<'a> {
    ctx: &'a Ctx,
    rt: &'a P14aRuntime,
    cfg: dvhub_core::SharedConfig,
    base: Instant,
}

impl<'a> CtxEnv<'a> {
    fn new(ctx: &'a Ctx, rt: &'a P14aRuntime) -> Self {
        Self { ctx, rt, cfg: ctx.config.effective(), base: ctx.clock.mono() }
    }

    /// Eine Quelle aus `WallboxPort::status_json()` (`{evcc, charger}`).
    fn wallbox_status(&self, quelle: &str) -> Option<Value> {
        self.ctx.ports.wallbox.get().status_json().get(quelle).filter(|v| !v.is_null()).cloned()
    }
}

/// Node `victronWallboxBlocked(cfg)` ohne die Liste der mitgelieferten Profile (Rückfall, wenn der Wallbox-Port sie
/// nicht kennt): nur Victron und „kein Hersteller“ sind frei (wie Node, wenn `.shipped-hashes.json` fehlt).
/// `String(cfg?.manufacturer ?? '')`: `null`/fehlend → leer.
pub fn victron_wallbox_blocked(cfg: &Value) -> bool {
    let id = match cfg.get("manufacturer") {
        None | Some(Value::Null) => String::new(),
        Some(v) => dvhub_config::js::to_js_string(Some(v)),
    };
    let id = dvhub_config::js::trim(&id).to_lowercase();
    !(id.is_empty() || id == "victron")
}

impl P14aEnv for CtxEnv<'_> {
    fn now(&mut self) -> f64 {
        self.ctx.clock.now_ms() as f64
    }
    fn cfg(&mut self) -> dvhub_core::SharedConfig {
        self.cfg.clone()
    }
    fn state(&mut self) -> P14aState {
        let ctrl = self.ctx.state.get(Slice::Ctrl);
        let victron = self.ctx.state.get(Slice::Victron);
        let meter = self.ctx.state.get(Slice::Meter);
        // `state.ctrl` über den Kern (CtrlView), sonst aus der Scheibe.
        let view = self.ctx.ports.ctrl_view.get();
        // Felder, die EEBUS führt, direkt von dort (auch `null`): EEBUS lässt nach einer Änderung sofort neu rechnen,
        // der Kern veröffentlicht erst mit seinem nächsten Takt.
        let eebus = self.ctx.ports.eebus.get();
        let own = eebus.ctrl_values();
        let c = |k: &str| own.get(k).cloned().or_else(|| view.get(k)).or_else(|| ctrl.get(k).cloned()).filter(|v| !v.is_null());
        let snap = self.ctx.ports.telemetry.get().snapshot();
        let mut st = P14aState {
            battery_power_w: match victron.get("batteryPowerW") {
                Some(v) => Some(v.clone()),
                None => snap.value("batteryPowerW").map(|v| json!(v)),
            },
            battery_want: c("p14aBatteryWantW"),
            eebus_limit_w: c("eebusConsumptionLimitW"),
            eebus_limit_until: c("eebusConsumptionLimitUntil"),
            writes_paused: eebus.writes_paused().unwrap_or_else(|| c("discretionaryWritesPaused") == Some(Value::Bool(true))),
            ..P14aState::default()
        };
        if meter.is_object() {
            // Scheibe in Node-Form (Wanduhr-Stempel; Alter monoton wie Node nur mit Marke – die trägt JSON nicht).
            st.meter = Some((*meter).clone());
        } else if let Some(g) = snap.values.get("grid_total_w") {
            let mut m = Map::new();
            m.insert("ok".into(), Value::Bool(g.value.is_some_and(f64::is_finite)));
            m.insert("updatedAt".into(), json!(g.ts_ms));
            m.insert("grid_total_w".into(), g.value.map_or(Value::Null, |v| json!(v)));
            for k in ["grid_l1_w", "grid_l2_w", "grid_l3_w"] {
                if let Some(v) = snap.value(k) {
                    m.insert(k.into(), json!(v));
                }
            }
            st.meter = Some(Value::Object(m));
            let age = self.base.saturating_duration_since(g.mono).as_secs_f64() * 1000.0;
            st.meter_mono = Some((Some(age), None));
        }
        st
    }
    fn has(&self, cap: Cap) -> bool {
        let wb = || self.ctx.ports.wallbox.get();
        match cap {
            Cap::BatteryAssist | Cap::GridConnectionCaps => self.rt.assist_provider.get().is_some(),
            // Node `ctx.evccIntegration?.getStatus` / `ctx.chargerStatus?.fresh`: `dvhub-devices` liefert beides über `status_json`.
            Cap::EvccStatus | Cap::ChargerStatus => !wb().status_json().is_null(),
            // Node `ctx.eebus?.x?.()`: die Leer-Umsetzung antwortet wie Node ohne EEBUS.
            Cap::EebusDevices | Cap::EebusLost | Cap::EebusApply | Cap::EebusIssues | Cap::EebusGridLimitKnown => true,
            Cap::BridgeGridCapBound | Cap::BridgeSteerable | Cap::BridgeTick | Cap::BridgeLimitsChanged => wb().has_evcc_bridge(),
            Cap::MqttSubscribe => true,
        }
    }
    /// Mit der Liste der mitgelieferten Profile aus dem Wallbox-Port (`dvhub-devices`, `hersteller/.shipped-hashes.json`).
    fn victron_wallbox_blocked(&mut self, cfg: &Value) -> bool {
        self.ctx.ports.wallbox.get().victron_wallbox_blocked(cfg).unwrap_or_else(|| victron_wallbox_blocked(cfg))
    }
    fn data_dir(&self) -> bool {
        true
    }
    fn evcc_status(&mut self) -> (Option<Value>, Option<f64>) {
        (self.wallbox_status("evcc"), None)
    }
    fn charger_status(&mut self) -> Option<Value> {
        self.wallbox_status("charger")
    }
    fn eebus_devices(&mut self) -> Option<Value> {
        Some(Value::Array(self.ctx.ports.eebus.get().consumption_devices()))
    }
    fn eebus_lost(&mut self) -> Option<Value> {
        Some(Value::Array(self.ctx.ports.eebus.get().lost_consumption_devices()))
    }
    fn eebus_apply(&mut self, shares: &Map<String, Value>, until: &Value, until_by_id: &Map<String, Value>) {
        self.ctx.ports.eebus.get().apply_consumption_shares(
            &Value::Object(shares.clone()),
            until.as_f64().map(|u| u as i64),
            &Value::Object(until_by_id.clone()),
        );
    }
    fn eebus_issues(&mut self) -> Option<Value> {
        Some(Value::Array(self.ctx.ports.eebus.get().control_issues()))
    }
    fn eebus_grid_limit_known(&mut self) -> Option<Value> {
        Some(Value::Bool(self.ctx.ports.eebus.get().grid_limit_known()))
    }
    fn bridge_grid_cap_bound(&mut self) -> Option<Value> {
        self.ctx.ports.wallbox.get().grid_cap_bound_w().map(dvhub_config::js::num)
    }
    fn extra_cars(&mut self) -> Vec<dvhub_core::ports::ExtraCarRange> {
        self.ctx.ports.wallbox.get().extra_cars()
    }
    fn evcc_known(&mut self) -> Option<Value> {
        if !self.ctx.ports.wallbox.get().has_evcc_bridge() {
            return None;
        }
        self.wallbox_status("evcc").filter(|e| dvhub_config::js::truthy(e.get("url")))
    }
    fn evcc_max_before(&mut self, loadpoint: f64) -> Option<Option<f64>> {
        self.ctx.ports.wallbox.get().evcc_max_before(loadpoint as i64)
    }
    fn pair_warning(&mut self, text: Option<&str>) {
        const ID: &str = "p14a_wallbox_pair";
        match text {
            Some(t) => self.ctx.state.warn(ID, t, false),
            None => self.ctx.state.clear_warning(ID),
        }
    }
    fn relay_broker_connected(&mut self) -> Option<bool> {
        Some(self.ctx.ports.mqtt_hub.get().connected())
    }
    fn bridge_steerable(&mut self) -> Result<Option<Value>, String> {
        Ok(self.ctx.ports.wallbox.get().charger_steerable().map(Value::Bool))
    }
    /// Node `Promise.resolve().then(() => bridge.tick()).then(() => { if (…) update(); })`.
    fn bridge_tick(&mut self) {
        let (Some(rt), Ok(h)) = (self.rt.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        let ctx = self.ctx.clone();
        h.spawn(async move {
            ctx.ports.wallbox.get().tick().await;
            rt.with(&ctx, |s, e| s.after_tick(e));
        });
    }
    /// Node `Promise.resolve(bridge.limitsChanged()).catch(e => pushLog('paragraph14a_wallbox_error', …))`.
    fn bridge_limits_changed(&mut self) {
        let (Some(rt), Ok(h)) = (self.rt.me.upgrade(), tokio::runtime::Handle::try_current()) else { return };
        let ctx = self.ctx.clone();
        h.spawn(async move {
            if let Err(e) = ctx.ports.wallbox.get().limits_changed().await {
                rt.with(&ctx, |s, env| s.limits_error(env, &e.to_string()));
            }
        });
    }
    fn assist_request(&mut self, cover_w: f64, until: &Value) -> AssistCall {
        let Some(a) = self.rt.assist_provider.get() else { return AssistCall::Sync(None) };
        let mut q = json!({"source": "p14a", "coverW": dvhub_config::js::num(cover_w)});
        if !until.is_null() {
            q["untilMs"] = until.clone();
        }
        AssistCall::Sync(Some(a.request(&q)))
    }
    fn grid_connection_caps(&mut self) -> Option<Value> {
        self.rt.assist_provider.get().map(|a| a.eebus_caps()).filter(|v| !v.is_null())
    }
    /// Node `hub.subscribe(topic, (t, payload) => …)`: Nachrichten gehen über den Laufzeit-Kontext zurück in den
    /// Dienst (der Rückruf kann kommen, während der Dienst gesperrt ist) – je Abonnement **eine** Aufgabe, die sie in
    /// Empfangsreihenfolge abarbeitet, damit nie eine ältere Freigabe eine neuere Dimmung überschreibt.
    fn mqtt_subscribe(&mut self, topic: &str) {
        let Ok(h) = tokio::runtime::Handle::try_current() else { return };
        let me = self.rt.me.clone();
        let ctx = self.ctx.clone();
        let sub = topic.to_string();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(String, String)>();
        h.spawn(async move {
            while let Some((t, text)) = rx.recv().await {
                let Some(rt) = me.upgrade() else { break };
                rt.with(&ctx, |s, e| s.relay_message(e, &sub, &json!(t), &json!(text)));
            }
        });
        self.ctx.ports.mqtt_hub.get().subscribe(
            topic,
            Arc::new(move |t: &str, payload: &[u8], _retained: bool| {
                let _ = tx.send((t.to_string(), String::from_utf8_lossy(payload).into_owned()));
            }),
        );
    }
    fn relay_read(&mut self) -> Result<String, String> {
        crate::text_of(&self.rt.data_dir.join(RELAY_STATE_FILE)).map_err(|e| e.to_string())
    }
    fn relay_write(&mut self, text: &str) -> Result<(), String> {
        // Nur vormerken: hier ist der §14a-Dienst gesperrt, und die Wallbox fragt ihn auch im Not-Halt.
        let events = self.ctx.events.clone();
        dvhub_core::durable::later(
            &self.rt.data_dir.join(RELAY_STATE_FILE),
            Some(text.into()),
            false,
            dvhub_core::durable::Flush::Full,
            move |e| {
                events.push("paragraph14a_relay_persist_error", json!({"error": e}), dvhub_core::Severity::Warn);
            },
        );
        Ok(())
    }
    fn set_interval(&mut self, _ms: f64) -> Value {
        json!(1)
    }
    fn clear_interval(&mut self, _: &Value) {}
    fn log(&mut self, event: &str, details: Value, level: Option<&str>) {
        self.ctx.events.push(event, details, dvhub_core::events::severity_error_warn(level));
    }
    fn set_ctrl(&mut self, battery_grid_w: Value, wallbox_cap_w: Value) {
        *self.rt.ctrl.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = (battery_grid_w, wallbox_cap_w);
    }
    fn set_evcc_caps(&mut self, caps: std::collections::HashMap<String, f64>) {
        *self.rt.evcc_caps.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = caps;
    }
}

/// 5-s-Takt (Node `start()`/`setInterval(update, 5000)`).
pub struct P14aTakt {
    rt: Arc<P14aRuntime>,
}

impl P14aTakt {
    pub fn new(rt: Arc<P14aRuntime>) -> Arc<Self> {
        Arc::new(Self { rt })
    }
}

#[async_trait::async_trait]
impl Service for P14aTakt {
    fn name(&self) -> &'static str {
        "paragraph14a"
    }
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()> {
        let rt = Arc::clone(&self.rt);
        rt.with(&ctx, |s, e| s.start(e));
        let stop = ctx.shutdown.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(std::time::Duration::from_millis(TICK_MS as u64));
            iv.tick().await; // erster Takt sofort – start() hat schon gerechnet
            loop {
                tokio::select! {
                    _ = iv.tick() => rt.update(&ctx),
                    () = stop.wait() => break,
                }
            }
        });
        Ok(())
    }
    async fn stop(&self) {}
}

/// `GET /api/p14a/status`: rechnen, dann Kurzfassung.
pub fn status(rt: Option<&P14aRuntime>, ctx: &Ctx) -> Response {
    let Some(rt) = rt else { return error_json(StatusCode::SERVICE_UNAVAILABLE, "p14a not available", None) };
    rt.update(ctx);
    ok_with(rt.summary(ctx))
}

fn ok_with(summary: Value) -> Response {
    let mut o = Map::new();
    o.insert("ok".into(), Value::Bool(true));
    if let Value::Object(s) = crate::p14a_paragraph14a::js_ordered(&summary) {
        o.extend(s);
    }
    json(StatusCode::OK, &Value::Object(o))
}

/// `paragraph14a.<key>` im aktuellen Stand ändern und über den gemeinsamen Weg speichern.
async fn save_field(ctx: &Ctx, key: &str, change: impl FnOnce(Option<&Value>) -> Value) -> Result<(), String> {
    let cur = ctx.config.current().raw_config.clone();
    let mut next = if cur.is_object() { cur } else { json!({}) };
    if let Some(m) = next.as_object_mut() {
        let p = m.entry("paragraph14a").or_insert_with(|| json!({}));
        if !p.is_object() {
            *p = json!({});
        }
        if let Some(p) = p.as_object_mut() {
            let v = change(p.get(key));
            p.insert(key.into(), v);
        }
    }
    ctx.ports.config_writer.get().save_and_apply(ctx, next).await.map(|_| ())
}

/// JSON-Körper einer Anfrage; leer = `{}`, `Err` = fertige Fehlerantwort.
async fn json_body(req: Request) -> Result<Value, Response> {
    let bytes = axum::body::to_bytes(req.into_body(), crate::grid_share::MAX_BODY_BYTES)
        .await
        .map_err(|_| error_json(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", None))?;
    if bytes.is_empty() {
        return Ok(Value::Object(Map::new()));
    }
    serde_json::from_slice(&bytes).map_err(|_| error_json(StatusCode::BAD_REQUEST, "invalid_json_body", None))
}

/// `PUT /api/p14a/wallbox-pair` (1.1.1): `{pair, same}` – ist es dieselbe Wallbox? `same: null` nimmt die Angabe zurück. Gespeichert in
/// `paragraph14a.wallboxPairs`, gilt vor dem eigenen Befund.
pub async fn put_wallbox_pair(rt: Option<&P14aRuntime>, ctx: &Ctx, req: Request) -> Response {
    let body = match json_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let bad = |e: &str| error_json(StatusCode::BAD_REQUEST, e, None);
    let Some(pair) = body.get("pair").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string) else {
        return bad("pair_required");
    };
    let same = match body.get("same") {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Null) => None,
        _ => return bad("same_must_be_boolean_or_null"),
    };
    let Some(rt) = rt else { return error_json(StatusCode::SERVICE_UNAVAILABLE, "p14a not available", None) };
    if same.is_some() && !rt.with(ctx, |s, _| s.pair_keys()).contains(&pair) {
        return bad("Diese Frage gibt es nicht mehr, zum Beispiel weil der Ladepunkt umbenannt wurde. Bitte die Seite neu laden.");
    }
    let change = |old: Option<&Value>| {
        let mut l = old.and_then(Value::as_array).cloned().unwrap_or_default();
        l.retain(|p| p.get("pair").and_then(Value::as_str) != Some(&pair));
        l.extend(same.map(|s| json!({"pair": pair, "same": s})));
        Value::Array(l)
    };
    if let Err(e) = ctx.config.with_edit_lock(save_field(ctx, "wallboxPairs", change)).await {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, if e.is_empty() { "save_failed" } else { &e }, None);
    }
    ctx.events.push("paragraph14a_wallbox_pair_saved", json!({"pair": pair, "same": same}), Severity::Info);
    rt.update(ctx);
    ok_with(rt.summary(ctx))
}

/// `PUT /api/p14a/devices`: Geräte von Hand speichern (`paragraph14a.devices`), dann neu rechnen.
pub async fn put_devices(rt: Option<&P14aRuntime>, ctx: &Ctx, req: Request) -> Response {
    let actor = crate::grid_share::actor_context(&req);
    let body = match json_body(req).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(devices) = body.get("devices").filter(|d| d.is_array()).cloned() else {
        return error_json(StatusCode::BAD_REQUEST, "devices_must_be_array", None);
    };
    let count = devices.as_array().map_or(0, Vec::len);
    if let Err(e) = ctx.config.with_edit_lock(save_field(ctx, "devices", |_| devices)).await {
        return error_json(StatusCode::INTERNAL_SERVER_ERROR, if e.is_empty() { "save_failed" } else { &e }, None);
    }
    let s = |k: &str| actor.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string);
    ctx.events.push_by(
        "paragraph14a_devices_saved",
        json!({"count": count}),
        Severity::Info,
        Actor { ip: s("actor_ip"), ua: s("actor_ua"), session: s("actor_session") },
    );
    match rt {
        Some(rt) => {
            rt.update(ctx);
            ok_with(rt.summary(ctx))
        }
        None => json(StatusCode::OK, &json!({"ok": true})),
    }
}
