//! `POST /api/eos/solution-ready` (A-P09-8, Node `routes-api.js:7259–7266` @84694cce): der Loopback-Endpunkt für
//! die Lösungs-Meldung. Der Melde-Baustein ([`SolutionReadyExec`], Node `ctx.eosMonitor.notifySolutionReady`) und
//! die Ableitung auf die Lösungs-Prüfung des prozess-internen EOS.
//!
//! Node-Vertrag der Route (routes-api.js:7259–7266):
//! * `if (!isLoopbackRequest(req)) return json(res, 403, { ok: false, error: 'loopback_only' });` (7260) — hier:
//!   registrationsseitig [`AuthClass::Loopback`] (den 403-Zweig erzwingt der Authorizer, `dvhub-api`);
//! * `req.resume();` (7261) — der Body wird verworfen (hier analog: der Handler verwirft den Body ungelesen);
//! * `if (!ctx.eosMonitor?.notifySolutionReady) return json(res, 503, { ok: false, error:
//!   'eos_monitor_unavailable' });` (7263) — hier: kein Baustein/kein Engine-Port ([`solution_ready_ctl`]);
//! * `ctx.eosMonitor.notifySolutionReady().catch(() => {}); res.writeHead(204); res.end();` (7265–7266) — die
//!   Prüfung läuft im Hintergrund (Fehler schluckt Node wie `.catch(() => {})`), die Antwort ist 204 ohne Body.
//!
//! Adaptation für EOS im Prozess: `notifySolutionReady` meldet dem Monitor „Lösung fertig — holen und übernehmen“.
//! Im Prozess kommt die Lösung direkt über `on_solution`; das Gegenstück ist
//! [`crate::eos_service::EosService::on_new_eos_plan`] (Node `onNewEosPlan`: prüft den Kern auf einen neuen
//! Lösungs-Stempel und stößt den Optimierer nur an, wenn einer neu ist). [`install_default`] (aufgerufen aus
//! [`crate::services`]) verdrahtet genau diese Prüfung; bis zum Dienst-Takt (kein Engine-Port) bleibt die Route
//! beim 503-Zweig — wie bei [`crate::eos_restart::install_default`].

use crate::eos_restart::EnginePort;
use dvhub_core::Ctx;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// Was „Lösung fertig“ auslöst (Node `ctx.eosMonitor.notifySolutionReady()`): die Lösungs-Prüfung des
/// prozess-internen EOS. `Err(Text)` = fehlgeschlagen (Node: `.catch(() => {})` schluckt es — die Route hat
/// längst 204 geantwortet).
pub type SolutionReadyExec = Arc<dyn Fn() -> BoxFuture<Result<(), String>> + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Der prozess-interne Lösungs-Melde-Baustein (Node: `notifySolutionReady` von `createEosMonitor`).
pub struct EosSolutionReady {
    exec: SolutionReadyExec,
    engine: EnginePort,
}

impl EosSolutionReady {
    pub fn new(exec: SolutionReadyExec, engine: EnginePort) -> Self {
        Self { exec, engine }
    }

    /// Vorhanden ist der Engine-Port oder nicht — ohne ihn gibt es kein `ctx.eosMonitor.notifySolutionReady`
    /// und die Route antwortet 503 `eos_monitor_unavailable` (routes-api.js:7263).
    fn engine_present(&self, ctx: &Ctx) -> bool {
        (self.engine)(ctx)
    }

    /// Node 7265: `ctx.eosMonitor.notifySolutionReady().catch(() => {});` — die Prüfung läuft im Hintergrund,
    /// Fehler werden geschluckt.
    fn notify(&self) {
        let exec = self.exec.clone();
        tokio::spawn(async move {
            let _ = exec().await;
        });
    }
}

// --- Registry je Datenordner (wie der Dienst-Registry in `crate::routes` und [`crate::eos_restart`]) --------------------

fn ctls() -> &'static Mutex<std::collections::HashMap<PathBuf, Arc<EosSolutionReady>>> {
    static R: OnceLock<Mutex<std::collections::HashMap<PathBuf, Arc<EosSolutionReady>>>> = OnceLock::new();
    R.get_or_init(Mutex::default)
}

/// Den Baustein des Datenordners setzen oder löschen. `None` löscht: die Route antwortet dann 503
/// `eos_monitor_unavailable` wie Node `!ctx.eosMonitor?.notifySolutionReady` (routes-api.js:7263).
pub fn set_solution_ready_ctl(data_dir: PathBuf, ctl: Option<Arc<EosSolutionReady>>) {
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

/// Ob für diesen Datenordner ein Lösungs-Melde-Baustein gesetzt ist (Node: Existenz von
/// `ctx.eosMonitor.notifySolutionReady`, routes-api.js:7263) — unabhängig davon, ob der Engine-Port vorhanden ist.
pub fn is_installed(ctx: &Ctx) -> bool {
    lock(ctls()).contains_key(&ctx.paths.data_dir)
}

/// Der Baustein für diesen Kontext (`None` = kein `ctx.eosMonitor.notifySolutionReady`, auch nicht wenn der
/// Engine-Port fehlt).
pub fn solution_ready_ctl(ctx: &Ctx) -> Option<Arc<EosSolutionReady>> {
    if !is_installed(ctx) {
        return None;
    }
    let ctl = lock(ctls()).get(&ctx.paths.data_dir).cloned()?;
    ctl.engine_present(ctx).then_some(ctl)
}

/// Die Lösungs-Meldung ausführen (Node routes-api.js:7263–7266): ist der Baustein vorhanden, stößt sie die
/// Lösungs-Prüfung im Hintergrund an (Fehler geschluckt wie Nodes `.catch(() => {})`) und liefert `true` — die
/// Route antwortet 204 ohne Body; `false` ist der 503-Zweig `eos_monitor_unavailable`.
pub fn notify(ctx: &Ctx) -> bool {
    let Some(ctl) = solution_ready_ctl(ctx) else {
        return false;
    };
    ctl.notify();
    true
}

/// Den produktiven Baustein verdrahten (Dienst dieses Crates, [`crate::services`]): „Lösung fertig“ stößt die
/// Lösungs-Prüfung des prozess-internen EOS an ([`crate::eos_service::EosService::on_new_eos_plan`], Node
/// `onNewEosPlan`); der Engine-Port ist der Dienst-Takt des EOS-Zweigs (wie [`crate::eos_restart::install_default`]).
pub fn install_default(ctx: &Ctx) {
    let c = ctx.clone();
    let exec: SolutionReadyExec = Arc::new(move || {
        let c = c.clone();
        Box::pin(async move {
            let Some(eos) = crate::routes::lookup(&c).and_then(|s| s.eos_service()) else {
                return Err("solution_ready: kein EOS-Dienst".to_string());
            };
            eos.on_new_eos_plan().await;
            Ok(())
        })
    });
    let engine: EnginePort = Arc::new(|c: &Ctx| crate::routes::lookup(c).and_then(|s| s.eos_service()).is_some());
    set_solution_ready_ctl(ctx.paths.data_dir.clone(), Some(Arc::new(EosSolutionReady::new(exec, engine))));
}
