//! Netzstrom im Akku – Sicht des HTTP-Teils auf den Zähler (`services/optimizer/grid-share.js` @84694cce,
//! `createGridShareTracker({ readOnly: true })` im Web-Prozess) und die drei Routen aus `routes-api.js`:
//!
//! * `GET /api/battery/grid-share` – Stand, Protokoll (`?limit=`), Summe Netz → Akku → Haus (`?from=&to=`)
//! * `GET /api/battery/grid-share/protocol.csv` – das ganze Protokoll als Nachweis (BOM, `;`-getrennt)
//! * `POST /api/battery/grid-share/reset` – nur mit `x-confirm-legal-gate: true`
//!
//! Zählen (Node `createGridSharePollTick`, `grid-share-poll.js`): [`GridSharePoll`] hängt am Poll-Durchlauf
//! (`ctx.ports.poll_cycle`), zählt in die eigene Zustandsdatei und legt `victron.batteryGridShare*` auf den Stand. Das
//! tut nur ein schreibender Prozess (Tor nicht im Lese-Modus) – 1.1-dev startet nur lesend (BAUPLAN §8): dann bleibt
//! der Zähler eine Lese-Sicht (Zustandsdatei alle 5 s neu, wie Nodes Lese-Prozess), und der Reset antwortet
//! `read_only_process` (409) wie Nodes Web-Prozess ohne Runtime-Worker (`docs/abweichungen/P04.md`).

use dvhub_config::js::stringify;
use dvhub_control::grid_share_tracker::{
    Effect, PROTOCOL_FILE, ResetOutcome, STATE_FILE, TickInput, Tracker, TrackerOptions, display_limit, protocol_csv, read_protocol,
};
use dvhub_core::http::{Request, Response, download, error_json, json};
use dvhub_core::ports::GridHooks;
use dvhub_core::{Clock, ConfigHandle, Ctx, Severity, Slice, SliceWriter};
use http::{HeaderValue, StatusCode, header};
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Instant;

/// Größte Anfrage (Node `MAX_BODY_BYTES`).
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// Lese-Sicht auf den Zähler des Regelprozesses.
pub struct GridShareView {
    data_dir: PathBuf,
    base: Instant,
    tracker: Mutex<Option<Tracker>>,
    /// zählender Prozess (Node `readOnly: !IS_RUNTIME_PROCESS`)
    counting: bool,
    /// Aufträge vom Laden, die noch auf einen `Ctx` warten (Meldungen; V-REST1).
    pending: Mutex<Vec<Effect>>,
}

impl GridShareView {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir, base: Instant::now(), tracker: Mutex::new(None), counting: false, pending: Mutex::new(Vec::new()) }
    }

    /// Zählender Zähler (eigene Zustandsdatei, eigenes Protokoll).
    pub fn counting(data_dir: PathBuf) -> Self {
        Self { counting: true, ..Self::new(data_dir) }
    }

    /// Nullpunkt der monotonen Uhr setzen (Netz-Dienst: `ctx.clock.mono()` beim Anlegen; Tests mit `FakeClock`).
    pub fn with_mono_base(mut self, base: Instant) -> Self {
        self.base = base;
        self
    }

    /// Gleich laden (Node `createGridShareTracker` ruft am Ende `ensureLoaded()`: `since` = Startzeit).
    pub fn load(&self, ctx: &Ctx) {
        self.with(ctx, |_| ());
    }

    pub fn is_counting(&self) -> bool {
        self.counting
    }

    /// Aktuellen Stand jetzt speichern, auch ohne Änderungsmarke (Node `gridShare.persist()` beim Herunterfahren,
    /// `server.js:3571`): sonst geht der Zuwachs seit dem letzten 60-s-Speichern verloren.
    pub fn flush(&self, ctx: &Ctx) {
        self.apply_effects(ctx, vec![Effect::Persist(Value::Null)]);
    }

    /// Aufträge des Zählers ausführen (Log, Protokollzeile, Zustandsdatei, Sperrwechsel).
    pub fn apply_effects(&self, ctx: &Ctx, effects: Vec<Effect>) {
        let mono = self.mono_ms(ctx.clock.as_ref());
        for e in effects {
            match e {
                Effect::Log { event, data, level } => ctx.events.push(event, data, severity(level)),
                Effect::Protocol(entry) => {
                    use std::io::Write;
                    let line = format!("{}\n", stringify(Some(&entry)));
                    let r = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(self.data_dir.join(PROTOCOL_FILE))
                        .and_then(|mut f| f.write_all(line.as_bytes()));
                    if let Err(err) = r {
                        ctx.events.push("grid_share_protocol_error", serde_json::json!({"error": err.to_string()}), Severity::Warn);
                    }
                }
                // V-REST1: nie den Stand aus dem Auftrag schreiben. Zwischen Auftrag und Ausführung kann ein Reset oder
                // ein weiterer Messwert liegen; ein älterer Stand würde den neueren überschreiben und dessen
                // Änderungsmarke löschen. Geschrieben wird der aktuelle Stand unter der Zählersperre (wie Node, wo
                // Ändern, Speichern und Rückmeldung ohne Unterbrechung ablaufen).
                Effect::Persist(_) => {
                    let mut g = self.tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(t) = g.as_mut() else { continue };
                    let Some(st) = t.persist_request() else { continue };
                    match self.persist(&st) {
                        Ok(()) => t.persisted(mono),
                        Err(err) => {
                            ctx.events.push("grid_share_persist_error", serde_json::json!({"error": err.to_string()}), Severity::Warn)
                        }
                    }
                }
                // Node server.js `onLockChange`: Steuerereignis in die Datenbank, dann EOS-Config abgleichen und neu planen.
                Effect::LockChange { locked, summary, .. } => lock_change(ctx, locked, &summary),
            }
        }
    }

    fn persist(&self, st: &Value) -> std::io::Result<()> {
        use std::io::Write;
        let path = self.data_dir.join(STATE_FILE);
        let tmp = self.data_dir.join(format!("{STATE_FILE}.tmp"));
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(format!("{}\n", stringify(Some(st))).as_bytes())?;
            f.sync_all()?;
        }
        std::fs::rename(tmp, path)
    }

    fn mono_ms(&self, clock: &dyn Clock) -> f64 {
        clock.mono().saturating_duration_since(self.base).as_secs_f64() * 1000.0
    }

    fn state_text(&self) -> Option<String> {
        std::fs::read_to_string(self.data_dir.join(STATE_FILE)).ok()
    }

    fn protocol_text(&self) -> String {
        std::fs::read_to_string(self.data_dir.join(PROTOCOL_FILE)).unwrap_or_default()
    }

    /// `ensureLoaded()`: erst laden, im Lese-Modus nach [`dvhub_control::grid_share_tracker::READ_ONLY_REFRESH_MS`] neu.
    fn with<R>(&self, ctx: &Ctx, f: impl FnOnce(&mut Tracker) -> R) -> R {
        let r = self.with_clock(ctx.clock.as_ref(), f);
        // Meldungen vom Laden (z. B. `grid_share_state_unreadable`, V-REST1) außerhalb der Zählersperre abarbeiten.
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        if !pending.is_empty() {
            self.apply_effects(ctx, pending);
        }
        r
    }

    fn with_clock<R>(&self, clock: &dyn Clock, f: impl FnOnce(&mut Tracker) -> R) -> R {
        let now = clock.now_ms() as f64;
        let mono = self.mono_ms(clock);
        let mut g = self.tracker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match g.as_mut() {
            Some(t) if t.needs_reload(mono) => {
                let text = self.state_text();
                let fx = t.reload_mono(text.as_deref(), now, mono);
                self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(fx);
            }
            Some(_) => {}
            None => {
                let text = self.state_text();
                let opts = TrackerOptions { read_only: !self.counting, ..TrackerOptions::default() };
                let (t, fx) = Tracker::new_mono(text.as_deref(), now, mono, opts);
                self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).extend(fx);
                *g = Some(t);
            }
        }
        f(g.as_mut().expect("eben geladen"))
    }
}

/// Beitrag von `dvhub-grid` zum Regeltakt (`ctx.ports.grid_hooks`): bisher nur „Netzstrom im Akku gesperrt“ (Node
/// `ctx.gridShare.isLocked()` in `schedule-eval.js`) aus der Lese-Sicht des Zählers. Die übrigen Beiträge
/// (Netzanschluss-Decke/-Boden, Akku-Hilfe, Peak-Shaving-Deckel, §14a-Anteil, Mehr-GX-Planung) bleiben bei der Vorgabe,
/// bis die Dienste portiert sind (offen, `.planning/pakete/P04.md`).
pub struct GridShareHooks {
    view: Arc<GridShareView>,
    config: ConfigHandle,
    clock: Arc<dyn Clock>,
}

impl GridShareHooks {
    pub fn new(ctx: &Ctx, view: Arc<GridShareView>) -> Self {
        Self { view, config: ctx.config.clone(), clock: Arc::clone(&ctx.clock) }
    }
}

impl GridHooks for GridShareHooks {
    fn grid_share_locked(&self) -> bool {
        let cfg = self.config.current().effective_config.clone();
        self.view.with_clock(self.clock.as_ref(), |t| t.is_locked(&cfg))
    }
}

use dvhub_core::events::severity_error_warn as severity;

/// Zählen je Poll-Durchlauf (Node `createGridSharePollTick`): Eingänge aus der Mehr-GX-Planung
/// (`gridShareCapacityInput`), Ergebnis als `victron.batteryGridShare*` auf den Stand dieses Takts.
pub struct GridSharePoll {
    view: Arc<GridShareView>,
    ctx: Ctx,
    last: Mutex<Option<dvhub_control::grid_share_tracker::LiveSummary>>,
    slice: Option<SliceWriter>,
}

impl GridSharePoll {
    pub fn new(ctx: &Ctx, view: Arc<GridShareView>) -> Self {
        view.load(ctx);
        let poll = Self { view, ctx: ctx.clone(), last: Mutex::new(None), slice: ctx.state.writer(Slice::GridShare).ok() };
        poll.publish_scheibe();
        poll
    }

    /// `/api/status.gridShare` (Node server.js:~1018 `buildCurrentStatusPayload`:
    /// `gridShare: (() => { try { return ctx.gridShare?.summary?.() ?? null; } catch { return null; } })()`):
    /// die `summary()` des Zählers in die Scheibe [`Slice::GridShare`] schreiben – auch in der Lese-Sicht
    /// (dort nur Summary der Zustandsdatei, `tick` liefert `None`). Fehler und Nicht-Objekte werden wie
    /// Node (`?? null`/catch) zu `null`, nie durchgereicht.
    fn publish_scheibe(&self) {
        if let Some(w) = &self.slice {
            let cfg = cfg(&self.ctx);
            let summary = self.view.with(&self.ctx, |t| t.summary(&cfg));
            if summary.is_object() {
                w.set(summary);
            } else {
                w.set(Value::Null);
            }
        }
    }

    /// Ein Messwert (Node `gridSharePollTick(victron, nowMs, monoMs)`); `None` = nicht gezählt.
    pub fn tick(&self, victron: &Value, now_ms: f64) -> Option<dvhub_control::grid_share_tracker::LiveSummary> {
        if !self.view.is_counting() {
            self.publish_scheibe();
            return None;
        }
        let cfg = cfg(&self.ctx);
        let mut state = crate::netz::node_state(&self.ctx);
        if let Some(o) = state.as_object_mut() {
            o.insert("victron".into(), victron.clone());
        }
        let cap = grid_share_capacity_input(&self.ctx, &state, &cfg);
        let mono = self.view.mono_ms(self.ctx.clock.as_ref());
        let second_stale = crate::multi_gx_planning::follower(&state, Some(&cfg)).is_some()
            && crate::multi_gx_planning::follower_battery_for_flow(&state, Some(&cfg), now_ms, None).is_none();
        let (live, fx) = self.view.with(&self.ctx, |t| {
            let input = TickInput {
                now_ms,
                mono_ms: Some(mono),
                victron: Some(victron),
                soc_pct: cap.soc_pct,
                capacity_wh: cap.capacity_wh,
                floor_pct: Some(cap.floor_pct),
                capacity_missing: cap.capacity_missing,
                second_battery_stale: second_stale,
                second_inverter_missing: self.ctx.ports.soc_hooks.get().second_inverter_missing(),
            };
            t.tick(&input, &cfg)
        });
        self.view.apply_effects(&self.ctx, fx);
        self.publish_scheibe();
        Some(live)
    }
}

#[async_trait::async_trait]
impl dvhub_core::ports::PollCycleListener for GridSharePoll {
    async fn after_poll(&self, cycle: &dvhub_core::ports::PollCycle) {
        let live = self.tick(&cycle.victron, cycle.wall_ms as f64);
        *self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = live;
    }
    /// Node zählt nach Einfrier- und Entlade-Wächter (`polling.js:1777–1790`): eingefrorene Werte buchen nichts ab.
    fn order(&self) -> u8 {
        1
    }
    fn state_patch(&self, _cycle: &dvhub_core::ports::PollCycle) -> Option<dvhub_core::ports::StatePatch> {
        let live = (*self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner))?;
        let mut p = dvhub_core::ports::StatePatch::default();
        p.victron.insert("batteryGridShareWh".into(), dvhub_config::js::num(dvhub_types::js::math_round(live.grid_wh)));
        p.victron.insert("batteryGridSharePct".into(), live.share_pct.map_or(Value::Null, dvhub_config::js::num));
        p.victron.insert("batteryGridShareToHomeW".into(), dvhub_config::js::num(live.to_home_w));
        p.victron.insert("batteryGridShareToGridW".into(), dvhub_config::js::num(live.to_grid_w));
        Some(p)
    }
}

/// Eingänge des Zählers (Node `gridShareCapacityInput`, P04-24; mit Sungrow-Zweig Z. 82–83).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CapacityInput {
    pub capacity_wh: Option<f64>,
    pub soc_pct: Option<f64>,
    pub floor_pct: f64,
    pub capacity_missing: bool,
}

/// Node `gridShareCapacityInput(ctx, cfg)`; `ctx` trägt den `SocHooks`-Port (Sungrow-Zweig + `second_inverter_missing`,
/// grid-share-poll.js Z. 82–83 und Z. 129).
pub fn grid_share_capacity_input(ctx: &Ctx, state: &Value, cfg: &Value) -> CapacityInput {
    use dvhub_config::js::{prop, to_number};
    let fin = |v: Option<&Value>| match v {
        None | Some(Value::Null) => None,
        Some(Value::String(x)) if x.is_empty() => None,
        x => Some(to_number(x)).filter(|n| n.is_finite()),
    };
    let main = to_number(prop(prop(Some(cfg), "optimizer"), "batteryCapacityWh"));
    if !(main.is_finite() && main > 0.0) {
        return CapacityInput { capacity_wh: None, soc_pct: None, floor_pct: 0.0, capacity_missing: true };
    }
    // Node `resolveEosMinSocPct(live, hardFloor)`: höchster gültiger Wert, sonst 5
    let primary_min = [prop(prop(Some(state), "victron"), "minSocPct"), prop(prop(Some(cfg), "optimizer"), "hardFloorSocPct")]
        .into_iter()
        .filter_map(fin)
        .reduce(f64::max)
        .unwrap_or(5.0);
    // `None` = Sungrow: Boden und Ladestand rechnet `dvhub-sungrow` (Node `planningMinSocPct`/`planningSocPct`, ein Modul).
    let hooks = ctx.ports.soc_hooks.get();
    let floor_pct = match crate::multi_gx_planning::planning_min_soc_pct(state, Some(cfg), &dvhub_config::js::num(primary_min)) {
        Some(v) => fin(Some(&v)),
        None => Some(hooks.planning_min_soc_pct(primary_min)).filter(|v| v.is_finite()),
    }
    .unwrap_or(0.0);
    // Zwei Sungrow-WR: Systemkapazität = Summe beider Akkus, SoC aus dem Port (grid-share-poll.js Z. 82–83:
    // `const sungrow = sungrowSystemCapacityInput(ctx, cfg, main); if (sungrow) return { ...sungrow, floorPct };`).
    // `floor_pct` bleibt der eben berechnete (Z. 80) — der Sungrow-Zweig steht VOR secondGxMissing (Z. 87) und dem
    // Mehr-GX-Zweig (Z. 88–96).
    if let Some(sungrow) = hooks.system_capacity_input(cfg, main) {
        return CapacityInput {
            capacity_wh: sungrow.capacity_wh,
            soc_pct: sungrow.soc_pct,
            floor_pct,
            capacity_missing: sungrow.capacity_missing,
        };
    }
    if crate::multi_gx_planning::second_gx_missing(state, Some(cfg)) {
        return CapacityInput { capacity_wh: None, soc_pct: None, floor_pct, capacity_missing: false };
    }
    let pc = crate::multi_gx_planning::planning_cfg(state, cfg);
    let cap = to_number(prop(prop(Some(&pc), "optimizer"), "batteryCapacityWh"));
    let soc = crate::multi_gx_planning::planning_soc_pct(state, Some(cfg))
        .or_else(|| hooks.planning_soc_pct(state.get("victron").unwrap_or(&Value::Null)))
        .filter(|v| !v.is_null());
    CapacityInput {
        capacity_wh: (cap.is_finite() && cap > 0.0).then_some(cap),
        soc_pct: soc.map(|v| to_number(Some(&v))),
        floor_pct,
        capacity_missing: false,
    }
}

/// Erster Wert eines Suchparameters wie `URLSearchParams.get` (`+` = Leerzeichen, `%xx` dekodiert).
pub fn search_param(query: Option<&str>, name: &str) -> Option<String> {
    query?.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        (decode(k) == name).then(|| decode(v))
    })
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |x: u8| (x as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
            (b'+', ..) => out.push(b' '),
            (b'%', Some(h), Some(l)) => {
                out.push(h * 16 + l);
                i += 2;
            }
            (x, ..) => out.push(x),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `Math.min(2000, Math.max(1, Number(limit) || 400))` – `Number(null)` = 0 → 400.
pub fn route_limit(raw: Option<&str>) -> f64 {
    let n = raw.map_or(0.0, dvhub_config::js::string_to_number);
    let n = if n == 0.0 || n.is_nan() { 400.0 } else { n };
    2000f64.min(1f64.max(n))
}

fn cfg(ctx: &Ctx) -> Value {
    ctx.config.current().effective_config.clone()
}

/// `GET /api/battery/grid-share`.
pub fn get(view: &GridShareView, ctx: &Ctx, query: Option<&str>) -> Response {
    let cfg = cfg(ctx);
    let limit = route_limit(search_param(query, "limit").as_deref());
    let from = search_param(query, "from").filter(|s| !s.is_empty());
    let to = search_param(query, "to").filter(|s| !s.is_empty());
    let text = view.protocol_text();
    let mut body = Map::new();
    body.insert("ok".into(), true.into());
    let (summary, range) = view.with(ctx, |t| {
        let range = match (&from, &to) {
            (Some(f), Some(t2)) => Some(t.home_from_grid_in_range(&read_protocol(&text, None), f, t2).unwrap_or(Value::Null)),
            _ => None,
        };
        (t.summary(&cfg), range)
    });
    if let Value::Object(m) = summary {
        body.extend(m);
    }
    body.insert("protocol".into(), Value::Array(read_protocol(&text, Some(display_limit(Some(limit))))));
    if let Some(r) = range {
        body.insert("range".into(), r);
    }
    json(StatusCode::OK, &Value::Object(body))
}

/// `GET /api/battery/grid-share/protocol.csv`.
pub fn csv(view: &GridShareView) -> Response {
    let entries = read_protocol(&view.protocol_text(), None);
    let mut r = download(
        "netzstrom-im-akku-protokoll.csv",
        "text/csv; charset=utf-8",
        axum::body::Body::from(format!("\u{feff}{}", protocol_csv(&entries))),
    );
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Node `actorContext(req)`.
pub(crate) fn actor_context(req: &Request) -> Value {
    let ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip().to_canonical().to_string())
        .unwrap_or_default();
    let ua: String = req.headers().get(header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").chars().take(256).collect();
    let session: String = req.headers().get("x-session-id").and_then(|v| v.to_str().ok()).unwrap_or("").chars().take(64).collect();
    serde_json::json!({"actor_ip": ip, "actor_ua": ua, "actor_session": if session.is_empty() { Value::Null } else { Value::String(session) }})
}

/// `POST /api/battery/grid-share/reset`.
pub async fn reset(view: &GridShareView, ctx: &Ctx, req: Request) -> Response {
    if req.headers().get("x-confirm-legal-gate").and_then(|v| v.to_str().ok()) != Some("true") {
        return error_json(
            StatusCode::FORBIDDEN,
            "legal_gate_requires_confirmation",
            Some(serde_json::json!({"hint": "Add header x-confirm-legal-gate: true"})),
        );
    }
    let actor = actor_context(&req);
    let bytes = match axum::body::to_bytes(req.into_body(), MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => return error_json(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", None),
    };
    let body: Value = if bytes.is_empty() {
        Value::Object(Map::new())
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => return error_json(StatusCode::BAD_REQUEST, "invalid_json_body", None),
        }
    };
    let reason = match body.get("reason") {
        Some(Value::String(s)) => Value::String(s.clone()),
        _ => Value::String(String::new()),
    };
    let actor_ip = match actor.get("actor_ip") {
        Some(Value::String(s)) if !s.is_empty() => Value::String(s.clone()),
        _ => Value::Null,
    };
    let now = ctx.clock.now_ms() as f64;
    let cfg = cfg(ctx);
    let (outcome, effects) = view.with(ctx, |t| t.reset(Some(&reason), actor_ip, now, &cfg));
    view.apply_effects(ctx, effects);
    let r = match outcome {
        ResetOutcome::ReadOnly => serde_json::json!({"ok": false, "error": "read_only_process"}),
        ResetOutcome::Ok { previous_kwh } => serde_json::json!({"ok": true, "previousKwh": previous_kwh}),
    };
    let mut log = serde_json::json!({
        "ok": r["ok"], "previousKwh": r.get("previousKwh").cloned().unwrap_or(Value::Null),
        "error": r.get("error").cloned().unwrap_or(Value::Null),
    });
    if let (Value::Object(l), Value::Object(a)) = (&mut log, actor) {
        l.extend(a);
    }
    ctx.events.push("grid_share_reset_request", log, Severity::Info);
    let ok = r["ok"] == Value::Bool(true);
    json(if ok { StatusCode::OK } else { StatusCode::CONFLICT }, &r)
}

/// Node server.js `onLockChange(locked)` (P04-32): Steuerereignis `grid_share_lock_on|off` (Ziel `battery`, Wert
/// `gridKwh`, `meta.sharePct`) an die Telemetrie, danach im Hintergrund EOS-Config abgleichen und neu planen.
pub fn lock_change(ctx: &Ctx, locked: bool, summary: &serde_json::Value) {
    let num = |k: &str| summary.get(k).and_then(serde_json::Value::as_f64);
    ctx.ports.telemetry_sink.get().push_event(dvhub_core::ports::ControlEvent {
        ts_ms: ctx.clock.now_ms(),
        event_type: if locked { "grid_share_lock_on" } else { "grid_share_lock_off" }.into(),
        target: Some("battery".into()),
        value_num: num("gridKwh"),
        value_text: None,
        reason: Some("grid_share".into()),
        source: Some("runtime".into()),
        actor: None,
        meta: serde_json::json!({"sharePct": num("sharePct")}),
    });
    let ctx2 = ctx.clone();
    let run = async move {
        let sync = ctx2.ports.eos_config_sync.get();
        if sync.available() {
            sync.sync().await;
        }
        ctx2.ports.eos_replan.get().request_replan("grid_share_lock");
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) => {
            h.spawn(run);
        }
        Err(_) => ctx.ports.eos_replan.get().request_replan("grid_share_lock"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dvhub_core::Paths;
    use dvhub_types::FakeClock;

    fn test_ctx(dir: &std::path::Path) -> Ctx {
        let clock = FakeClock::new(1_800_000_000_000);
        Ctx::for_tests(dvhub_core::empty_config(dir.join("config.json")), Arc::new(clock), Paths::for_tests(dir))
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("Ordner");
        dir
    }

    /// Der Zuwachs seit dem letzten 60-s-Speichern geht beim Beenden nicht verloren.
    #[test]
    fn beenden_speichert_den_aktuellen_stand() {
        let dir = temp_dir("gs-flush");
        std::fs::write(dir.join(STATE_FILE), r#"{"version":1,"gridWh":2000,"locked":true,"since":"2026-12-01T00:00:00.000Z"}"#)
            .expect("Datei");
        let ctx = test_ctx(&dir);
        let view = GridShareView::counting(dir.clone());
        view.load(&ctx);
        std::fs::remove_file(dir.join(STATE_FILE)).expect("weg");
        view.flush(&ctx);
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(STATE_FILE)).expect("Datei")).expect("JSON");
        assert_eq!(on_disk["gridWh"], 2000);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// V-REST1 P1: ein älterer Speicherauftrag darf einen bestätigten Reset nicht überschreiben.
    #[test]
    fn alter_speicherauftrag_ueberschreibt_den_reset_nicht() {
        let dir = temp_dir("gs-race");
        std::fs::write(dir.join(STATE_FILE), r#"{"version":1,"gridWh":2000,"locked":true,"since":"2026-12-01T00:00:00.000Z"}"#)
            .expect("Datei");
        let ctx = test_ctx(&dir);
        let view = GridShareView::counting(dir.clone());
        view.load(&ctx);
        // Der Poller hat seinen Auftrag mit 2000 Wh erzeugt, führt ihn aber noch nicht aus.
        let stale = view.with(&ctx, |t| t.persist_request()).expect("zählend");
        assert_eq!(stale["gridWh"], 2000);
        // Dazwischen setzt ein bestätigter Reset den Zähler zurück und speichert.
        let (_, fx) =
            view.with(&ctx, |t| t.reset(Some(&Value::String("test".into())), Value::Null, 1_800_000_000_000.0, &serde_json::json!({})));
        view.apply_effects(&ctx, fx);
        // Jetzt läuft der alte Auftrag.
        view.apply_effects(&ctx, vec![Effect::Persist(stale)]);
        let on_disk: Value = serde_json::from_str(&std::fs::read_to_string(dir.join(STATE_FILE)).expect("Datei")).expect("JSON");
        assert_eq!(on_disk["gridWh"], 0, "Reset darf nicht verloren gehen");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// V-REST1 P1: eine beschädigte Zustandsdatei wird gemeldet (Node: `grid_share_state_unreadable`, Fehler).
    #[test]
    fn beschaedigte_zustandsdatei_wird_gemeldet() {
        let dir = temp_dir("gs-kaputt");
        std::fs::write(dir.join(STATE_FILE), r#"{"version":1,"gridWh":20"#).expect("Datei");
        let ctx = test_ctx(&dir);
        let view = GridShareView::counting(dir.clone());
        view.load(&ctx);
        let events = ctx.events.recent(100);
        let e = events.iter().find(|e| e.event == "grid_share_state_unreadable").expect("Meldung fehlt");
        assert!(matches!(e.severity, Severity::Error));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn suchparameter_wie_urlsearchparams() {
        assert_eq!(search_param(Some("a=1&limit=5&limit=7"), "limit").as_deref(), Some("5"));
        assert_eq!(search_param(Some("from=2026-12-01&to=2026%2D12%2D08"), "to").as_deref(), Some("2026-12-08"));
        assert_eq!(search_param(Some("x=a+b%20c"), "x").as_deref(), Some("a b c"));
        assert_eq!(search_param(Some("x=%zz%"), "x").as_deref(), Some("%zz%"));
        assert_eq!(search_param(Some("limit"), "limit").as_deref(), Some(""));
        assert_eq!(search_param(None, "limit"), None);
    }

    #[test]
    fn grenze_wie_node() {
        assert_eq!(route_limit(None), 400.0);
        assert_eq!(route_limit(Some("")), 400.0);
        assert_eq!(route_limit(Some("abc")), 400.0);
        assert_eq!(route_limit(Some("0")), 400.0);
        assert_eq!(route_limit(Some("-3")), 1.0);
        assert_eq!(route_limit(Some("99999")), 2000.0);
        assert_eq!(route_limit(Some(" 12 ")), 12.0);
        assert_eq!(display_limit(Some(route_limit(Some("5.5")))), 5);
    }
}
