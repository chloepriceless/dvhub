//! `POST /api/eos/restart` (A-P09-6, Node `services/optimizer/eos-restarter.js` @84694cce): der prozess-interne
//! Ersatz für den Neustart-Wächter. In 1.1 läuft EOS im Prozess ([`crate::eos_service`]), es gibt keinen
//! Fremdprozess mit `systemctl restart` — „Neustart“ bedeutet hier: den laufenden Plan-Lauf abbrechen und neu
//! anstoßen (`EosService::request_replan`: frische Lösung verwerfen, Lauf-Auslöser, Optimierer-Lauf; ein bereits
//! laufender Optimierer-Lauf wird über die Lauf-Kennung an seiner nächsten Prüfstelle überholt).
//!
//! Der Zustandsstand ist wortgleich zu Node `status()` (eos-restarter.js:106–129): `canRestart, reason,
//! serviceName, stallRestartMin, stalledForMin, restarting, restarts, lastRestart, mode, helperSeenAt` — mit
//! `mode: "in_process"` statt `"systemd"`/`"container"` und `helperSeenAt: null`. `canRestart` gilt nur bei
//! aktivem EOS (`optimizer.eosProxy.enabled`, Node `eosRestartability` Z. 45: `if (!proxy.enabled) return { ok:
//! false, reason: 'eos_off' }`; im Prozess gibt es kein `remote` und keinen Container) **und** vorhandenem
//! Engine-Port, sonst `reason: "eos_off"`.
//!
//! Vertragszweige der Route (routes-api.js:6059–6075): kein Baustein → 503 `eos_restart_unavailable`;
//! `!canRestart` → 409 `reason` + `restart`; `restarting` → 202 `alreadyRunning`; manueller Minutengang
//! 60 s ([`EOS_MANUAL_RESTART_MIN_GAP_MS`]) → 429 `too_soon`, sonst 502; Erfolg → 202 `{ok, accepted, restart}`.
//!
//! **Hook für A-P09-7** (Node `helperPoll`, eos-restarter.js:176–191): [`EosRestart::restart`] legt wie der
//! Container-Zweig eine Neustart-Anforderung ab (`container_request`; `status().restarting` bleibt dadurch wahr,
//! bis die Anforderung verbraucht oder nach [`EOS_CONTAINER_RESTART_TIMEOUT_MS`] abgelaufen ist). [`EosRestart::helper_poll`]
//! schließt die Anforderung ab, wenn der Wächter (`?boot=`) nach der Anforderung gestartet ist
//! (`boot >= container_request.at`, eos-restarter.js:182); der Ergebnis-Zweig von [`EosRestart::restart`] tut es
//! prozess-intern, wenn der Neustart-Lauf durchläuft.

use dvhub_core::{Ctx, Severity};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// Node `EOS_SERVICE_NAME_DEFAULT`.
pub const EOS_SERVICE_NAME: &str = "eos.service";
/// Node `EOS_STALL_RESTART_MIN_DEFAULT` (Minuten).
pub const EOS_STALL_RESTART_MIN_DEFAULT: f64 = 90.0;
/// Node `EOS_STALL_RESTART_MIN_FLOOR` (Minuten).
pub const EOS_STALL_RESTART_MIN_FLOOR: f64 = 30.0;
/// Node `EOS_MANUAL_RESTART_MIN_GAP_MS`: manueller Neustart höchstens alle 60 s (sonst 429 `too_soon`).
pub const EOS_MANUAL_RESTART_MIN_GAP_MS: f64 = 60_000.0;
/// Node `EOS_CONTAINER_RESTART_TIMEOUT_MS`: nach dieser Frist ohne Erledigung gilt die Anforderung als gescheitert.
pub const EOS_CONTAINER_RESTART_TIMEOUT_MS: f64 = 10.0 * 60_000.0;
/// Fehlertext der abgelaufenen Anforderung (Node 195–199, prozess-intern gefasst: kein Container, der
/// „nicht neu gestartet“ ist).
const EXPIRED_ERROR: &str = "EOS-Neustart ist nicht abgeschlossen (keine Meldung eines Neustarts)";

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Was „EOS neu starten“ heißt (Node `exec(['restart', serviceName])`): jetzt den Plan-Lauf abbrechen und neu
/// anstoßen. `Err(Text)` = fehlgeschlagen (Node `res.ok !== true`; der Text wird auf 300 Zeichen gekürzt).
pub type RestartExec = Arc<dyn Fn() -> BoxFuture<Result<Value, String>> + Send + Sync>;

/// Vorhanden ist der Engine-Port oder nicht (Node: der Neustart-Wächter entsteht mit der Engine; ohne ihn
/// gibt es kein `ctx.eosRestarter` → die Route antwortet 503 `eos_restart_unavailable`, routes-api.js:6061).
pub type EnginePort = Arc<dyn Fn(&Ctx) -> bool + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Offene Neustart-Anforderung (Node `containerRequest = { at, via, reason }`, eos-restarter.js:151).
#[derive(Debug, Clone)]
struct ContainerRequest {
    at: f64,
    via: String,
    reason: Value,
}

/// Der Zustand des Wächters (Node: die Closure-Variablen von `createEosRestarter`).
#[derive(Default)]
struct State {
    last_restart: Option<Value>,
    restarts: u64,
    in_flight: bool,
    container_request: Option<ContainerRequest>,
    /// Node `helperBootAt` (eos-restarter.js:101): letzte finite, positive `?boot=`-Meldung (ms). Persistent wie
    /// in Node — sie entscheidet (`helperBootAt >= containerRequest.at`), ob eine Anforderung abgeschlossen wird.
    helper_boot_at: Option<f64>,
}

/// Der prozess-interne Neustart-Baustein (Node `createEosRestarter`).
pub struct EosRestart {
    exec: RestartExec,
    engine: EnginePort,
    state: Arc<Mutex<State>>,
}

impl EosRestart {
    pub fn new(exec: RestartExec, engine: EnginePort) -> Self {
        Self { exec, engine, state: Arc::new(Mutex::new(State::default())) }
    }

    /// Vorhanden ist der Engine-Port (`restartability` und Route 503-Zweig).
    fn engine_present(&self, ctx: &Ctx) -> bool {
        (self.engine)(ctx)
    }

    /// Node `eosRestartability(cfg, …)` (eos-restarter.js:44–56), adaptiert: kein `remote`- und kein
    /// Container-Zweig im Prozess; stellvertretend für „URL auf 127.0.0.1/localhost“ der Engine-Port.
    fn restartability(&self, ctx: &Ctx) -> (bool, Value) {
        let enabled = crate::eos_service::eos_proxy_enabled(&ctx.config.effective());
        if !enabled || !self.engine_present(ctx) {
            return (false, json!("eos_off"));
        }
        (true, Value::Null)
    }

    /// Node `stallRestartMs(cfg)`: 0 = aus, sonst mindestens [`EOS_STALL_RESTART_MIN_FLOOR`], Default
    /// [`EOS_STALL_RESTART_MIN_DEFAULT`], in ms.
    fn stall_restart_ms(cfg: &Value) -> f64 {
        let raw = cfg.pointer("/optimizer/eosStallRestartMin").and_then(Value::as_f64);
        if raw == Some(0.0) {
            return 0.0;
        }
        let min = raw.filter(|m| m.is_finite() && *m > 0.0).map_or(EOS_STALL_RESTART_MIN_DEFAULT, |m| m.max(EOS_STALL_RESTART_MIN_FLOOR));
        min * 60_000.0
    }

    /// Node `stalledRunMs(eosRun, nowMs, stallMs)` (eos-restarter.js:71–78).
    fn stalled_run_ms(eos_run: Option<&Value>, now_ms: f64, stall_ms: f64) -> Option<f64> {
        if stall_ms.partial_cmp(&0.0) != Some(Ordering::Greater) {
            return None;
        }
        let eos_run = eos_run?;
        if eos_run.get("inFlight") != Some(&json!(true)) {
            return None;
        }
        let started_at = eos_run.get("startedAt").and_then(Value::as_f64).filter(|x| x.is_finite())?;
        let running = now_ms - started_at;
        (running > stall_ms).then_some(running)
    }

    fn optimizer_state(ctx: &Ctx) -> Value {
        match crate::routes::lookup(ctx).and_then(|s| s.eos_service()) {
            Some(e) => e.optimizer_state(),
            None => (*ctx.state.get(dvhub_core::Slice::Optimizer)).clone(),
        }
    }

    /// Node `expireContainerRequest()` (eos-restarter.js:192–200): eine Anforderung, die [`EOS_CONTAINER_RESTART_
    /// TIMEOUT_MS`] lang ohne Erledigung bleibt, gilt als gescheitert.
    fn expire_container_request(&self, ctx: &Ctx) {
        let mut st = lock(&self.state);
        let Some(r) = st.container_request.clone() else { return };
        if ctx.clock.now_ms() as f64 - r.at < EOS_CONTAINER_RESTART_TIMEOUT_MS {
            return;
        }
        st.container_request = None;
        st.last_restart =
            Some(json!({"at": r.at, "via": r.via, "reason": r.reason, "ok": false, "pending": false, "error": json!(EXPIRED_ERROR)}));
        drop(st);
        ctx.events.push(
            "eos_restart_failed",
            json!({"via": r.via, "reason": r.reason, "service": EOS_SERVICE_NAME, "error": json!(EXPIRED_ERROR)}),
            Severity::Warn,
        );
    }

    /// Node `status()` (eos-restarter.js:106–129), wortgleich, außer `mode` (`"in_process"`) und
    /// `helperSeenAt` (immer `null`: kein Container-Wächter).
    pub fn status(&self, ctx: &Ctx) -> Value {
        self.expire_container_request(ctx);
        let cfg = ctx.config.effective();
        let (can, reason) = self.restartability(ctx);
        let stall_ms = Self::stall_restart_ms(&cfg);
        let now = ctx.clock.now_ms() as f64;
        let opt = Self::optimizer_state(ctx);
        let stalled = Self::stalled_run_ms(opt.get("eosRun"), now, stall_ms);
        let st = lock(&self.state);
        json!({
            "canRestart": can,
            "reason": reason,
            "serviceName": EOS_SERVICE_NAME,
            "stallRestartMin": stall_ms / 60_000.0,
            "stalledForMin": stalled.map(|s| json!(crate::jsv::round(s / 60_000.0))),
            "restarting": st.in_flight || st.container_request.is_some(),
            "restarts": st.restarts,
            "lastRestart": st.last_restart,
            "mode": "in_process",
            "helperSeenAt": Value::Null,
        })
    }

    /// Node `helperPoll` (eos-restarter.js:176–191; `GET /api/eos/restart-request`, A-P09-7, siehe
    /// [`crate::eos_restart_request`]): meldet die offene Neustart-Anforderung (`containerRequest.at`, ms; von
    /// [`Self::restart`] abgelegt, eos-restarter.js:151) und schließt sie **nur** ab, wenn der Wächter (`boot`) nach
    /// der Anforderung gestartet ist. `boot` ist der `?boot=`-Query-Wert der Route (routes-api.js:7253
    /// `helperPoll({ boot: url.searchParams.get('boot') })`) als ms-Text; `None` = kein `?boot=`.
    ///
    /// Node (176–191): erst `expireContainerRequest()` (177), dann `helperSeenAt = now()` (178 — hier bleibt
    /// `helperSeenAt` `null`, kein Container-Wächter), `const b = Number(boot); if (Number.isFinite(b) && b > 0)
    /// helperBootAt = b;` (179–181), und `if (containerRequest && helperBootAt !== null && helperBootAt >=
    /// containerRequest.at)` (182) schließt die Anforderung ab (`containerRequest = null; restarts += 1;
    /// lastRestart = { …, ok: true, pending: false }; log('eos_restarted', …)`, 183–188). Rückgabe (190):
    /// `requestedAt` der (noch) offenen Anforderung oder `null`.
    pub fn helper_poll(&self, ctx: &Ctx, boot: Option<&str>) -> Option<f64> {
        // Node 177: `expireContainerRequest();`
        self.expire_container_request(ctx);
        // Node 178: `helperSeenAt = now();` — im Prozess bleibt `helperSeenAt` `null` (kein Container-Wächter).
        // Node 180–181: `const b = Number(boot); if (Number.isFinite(b) && b > 0) helperBootAt = b;`
        let mut st = lock(&self.state);
        if let Some(raw) = boot {
            // Node `Number(boot)` (`?boot=` ist ein Query-String; `url.searchParams.get('boot')`).
            let b = crate::jsv::to_number(Some(&json!(raw)));
            if b.is_finite() && b > 0.0 {
                st.helper_boot_at = Some(b);
            }
        }
        // Node 182–188: `if (containerRequest && helperBootAt !== null && helperBootAt >= containerRequest.at) { … }`
        // (Node eos-restarter.js:179–181: `const b = Number(boot); if (Number.isFinite(b) && b > 0) helperBootAt = b;`
        // — ohne `?boot=` ist `boot` `undefined` und `Number(undefined)` ist `NaN`, also bleibt `helperBootAt`
        // `null` und Node 182 `helperBootAt !== null` ist falsch: Node schließt ohne `boot` nie ab.)
        let close = match (st.container_request.as_ref(), st.helper_boot_at) {
            (Some(r), Some(hb)) if hb >= r.at => Some((r.clone(), hb)),
            _ => None,
        };
        let Some((r, hb)) = close else {
            // Node 190: `return { requestedAt: containerRequest ? containerRequest.at : null };` — die Anforderung
            // bleibt offen (Abfrage ohne/mit älterem `boot` meldet sie unverändert weiter).
            return st.container_request.as_ref().map(|r| r.at);
        };
        st.container_request = None;
        st.restarts += 1;
        st.last_restart = Some(json!({"at": r.at, "via": r.via, "reason": r.reason, "ok": true, "pending": false, "error": Value::Null}));
        drop(st);
        // Node 188: `log('eos_restarted', { via, reason, service: 'container', seconds: Math.round((helperBootAt - r.at) / 1000) });`
        // (Prozess: `service` = [`EOS_SERVICE_NAME`], wie der Ergebnis-Zweig von [`Self::restart`].)
        let seconds = crate::jsv::round((hb - r.at) / 1000.0);
        ctx.events.push(
            "eos_restarted",
            json!({"via": r.via, "reason": r.reason, "service": EOS_SERVICE_NAME, "seconds": json!(seconds)}),
            Severity::Info,
        );
        // Node 190: nach dem Abschluss ist `containerRequest` `null`.
        None
    }

    /// Node `restart({via, reason, actor})` (eos-restarter.js:137–176). Der Wurf endet nie: abgewiesene oder
    /// gescheiterte Aufrufe kommen als `Err` **sofort** zurück (Node: `Promise.race` mit 50 ms in der Route,
    /// routes-api.js:6067); der Neustart selbst läuft im Hintergrund und meldet sich über den Zustand
    /// (`restarting`, `restarts`, `lastRestart`). `Err("too_soon")` → 429, jedes andere `Err` → 502.
    pub fn restart(&self, ctx: &Ctx, via: &str) -> Result<Value, String> {
        let (can, reason) = self.restartability(ctx);
        if !can {
            // Node 141: `if (!cap.ok) return Promise.resolve({ ok: false, error: cap.reason });`
            return Err(reason.as_str().unwrap_or("eos_off").to_string());
        }
        let at = ctx.clock.now_ms() as f64;
        let via = via.to_string(); // Node `{ via }` landet im Zustand und im Hintergrund-Lauf (ownen für `tokio::spawn`).
        let mut st = lock(&self.state);
        if st.in_flight {
            // Node 142: `if (inFlight) return inFlight;` (die Route fängt es über `st.restarting` schon ab).
            return Ok(json!({"ok": true, "pending": true}));
        }
        if st.container_request.is_some() {
            // Node 143: `if (containerRequest) return Promise.resolve({ ok: true, pending: true });`
            return Ok(json!({"ok": true, "pending": true}));
        }
        let too_soon = st
            .last_restart
            .as_ref()
            .and_then(|l| l.get("at"))
            .and_then(Value::as_f64)
            .is_some_and(|t| at - t < EOS_MANUAL_RESTART_MIN_GAP_MS);
        if via != "watchdog" && too_soon {
            // Node 144–146: manueller Minutengang (60 s), sonst `{ ok: false, error: 'too_soon' }`.
            return Err("too_soon".to_string());
        }
        let reason_v = Value::Null; // Node: `reason = null` (Aufrufer der Route übergibt keinen Grund).
        // Node 148: `log('eos_restart_requested', { via, reason, service: … }, actor);`
        ctx.events.push("eos_restart_requested", json!({"via": via, "reason": reason_v, "service": EOS_SERVICE_NAME}), Severity::Info);
        st.last_restart = Some(json!({"at": at, "via": via, "reason": reason_v, "ok": true, "pending": true, "error": Value::Null}));
        // Neustart-Anforderung (Hook für A-P09-7, Node `containerRequest`, eos-restarter.js:151): sie bleibt
        // offen, bis der Lauf durchläuft (unten) oder [`Self::expire_container_request`] sie verwirft.
        st.container_request = Some(ContainerRequest { at, via: via.clone(), reason: reason_v.clone() });
        st.in_flight = true;
        drop(st);
        let exec = self.exec.clone();
        let state = self.state.clone();
        let c = ctx.clone();
        tokio::spawn(async move {
            let res = exec().await;
            let done = c.clock.now_ms() as f64;
            // Node 160: `String(res?.error || 'restart failed').slice(0, 300)`.
            let error_text = res.as_ref().err().map(|e| e.chars().take(300).collect::<String>());
            let ok = error_text.is_none();
            {
                let mut st = lock(&state);
                st.in_flight = false;
                if let Some(error) = &error_text {
                    st.last_restart =
                        Some(json!({"at": at, "via": via, "reason": reason_v, "ok": false, "pending": false, "error": json!(error)}));
                } else {
                    st.restarts += 1;
                    st.last_restart =
                        Some(json!({"at": at, "via": via, "reason": reason_v, "ok": true, "pending": false, "error": Value::Null}));
                    // Node `helperPoll` (177–190): die Anforderung schließt ab, wenn der Neustart („boot“) nach ihr
                    // liegt; im Prozess ist das Ende des Laufs der Neustart.
                    if st.container_request.as_ref().is_some_and(|r| done >= r.at) {
                        st.container_request = None;
                    }
                }
            }
            if ok {
                c.events.push(
                    "eos_restarted",
                    json!({"via": via, "reason": reason_v, "service": EOS_SERVICE_NAME, "seconds": json!(crate::jsv::round((done - at) / 1000.0))}),
                    Severity::Info,
                );
            } else {
                c.events.push(
                    "eos_restart_failed",
                    json!({"via": via, "reason": reason_v, "service": EOS_SERVICE_NAME, "error": error_text}),
                    Severity::Warn,
                );
            }
        });
        Ok(json!({"ok": true}))
    }
}

// --- Registry je Datenordner (wie der Dienst-Registry in `crate::routes` und [`crate::eos_remote_debug`]) -------------

fn ctls() -> &'static Mutex<std::collections::HashMap<PathBuf, Arc<EosRestart>>> {
    static R: OnceLock<Mutex<std::collections::HashMap<PathBuf, Arc<EosRestart>>>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// Den Baustein des Datenordners setzen oder löschen. `None` löscht: die Route antwortet dann 503
/// `eos_restart_unavailable` wie Node `!ctx.eosRestarter` (routes-api.js:6061).
pub fn set_restart_ctl(data_dir: PathBuf, ctl: Option<Arc<EosRestart>>) {
    let mut m = lock(ctls());
    match ctl {
        Some(c) => {
            m.insert(data_dir, c);
        }
        None => {
            m.remove(&data_dir);
        }
    }
}

/// Ob für diesen Datenordner ein Neustart-Baustein gesetzt ist (Node: Existenz von `ctx.eosRestarter`,
/// routes-api.js:6061) — unabhängig davon, ob der Engine-Port vorhanden ist.
pub fn is_installed(ctx: &Ctx) -> bool {
    lock(ctls()).contains_key(&ctx.paths.data_dir)
}

/// Node `ctx.eosRestarter?.status?.() || null`: der Stand des Bausteins, sobald einer eingesetzt ist (auch ohne
/// Engine-Port – dann trägt der Stand `canRestart:false` samt Grund), sonst `null`.
pub fn status_or_null(ctx: &Ctx) -> Value {
    if !is_installed(ctx) {
        return Value::Null;
    }
    lock(ctls()).get(&ctx.paths.data_dir).cloned().map_or(Value::Null, |c| c.status(ctx))
}

/// Der Baustein für diesen Kontext (`None` = kein `ctx.eosRestarter`, auch nicht wenn der Engine-Port fehlt).
pub fn restart_ctl(ctx: &Ctx) -> Option<Arc<EosRestart>> {
    if !is_installed(ctx) {
        return None;
    }
    let ctl = lock(ctls()).get(&ctx.paths.data_dir).cloned()?;
    ctl.engine_present(ctx).then_some(ctl)
}

/// Den produktiven Baustein verdrahten (Dienst dieses Crates, [`crate::services`]). „Neustart“ = den Plan-Lauf abbrechen
/// und neu anstoßen (`EosService::request_replan`); der Engine-Port ist der Dienst-Takt des EOS-Zweigs.
pub fn install_default(ctx: &Ctx) {
    let c = ctx.clone();
    let exec: RestartExec = Arc::new(move || {
        let c = c.clone();
        Box::pin(async move {
            // Der Dienst-Takt wird erst beim Start gesetzt (`OptimizerHandle::start`) – bis dahin gibt es keinen
            // Plan-Lauf, der abgebrochen werden könnte.
            let Some(eos) = crate::routes::lookup(&c).and_then(|s| s.eos_service()) else {
                return Err("restart_failed: kein EOS-Dienst".to_string());
            };
            eos.request_replan("restart").await;
            Ok(json!({"ok": true}))
        })
    });
    let engine: EnginePort = Arc::new(|c: &Ctx| crate::routes::lookup(c).and_then(|s| s.eos_service()).is_some());
    set_restart_ctl(ctx.paths.data_dir.clone(), Some(Arc::new(EosRestart::new(exec, engine))));
}
