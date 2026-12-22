//! Dienste, Startreihenfolge und geordnetes Herunterfahren (Vorlage `server.js` @84694cce).
//!
//! **Start** ([`Supervisor::start_all`]): nach [`Phase`] aufsteigend, innerhalb einer Phase in Anmelde-Reihenfolge.
//! Ein Dienst, dessen `start` scheitert, wird protokolliert und übersprungen – die anderen laufen weiter (wie Node:
//! `start().catch(err => console.error(…))`). **Start-Frist** ([`Service::start_deadline`], Vorgabe
//! [`START_SLOW_AFTER`] = 10 s): braucht `start` länger, gibt es das Ereignis
//! `service_start_slow` und die Startfolge geht weiter; der Start läuft im Hintergrund fertig (scheitert er später,
//! folgt `service_start_error`). Der Dienst zählt dann als gestartet und wird beim Herunterfahren gestoppt – ein
//! hängender Datenbank-Start hält so nicht mehr Poller und Regeltakt auf. Ein Dienst startet seine Schleifen selbst (`tokio::spawn`) und endet,
//! wenn [`ShutdownSignal`] gesetzt ist.
//!
//! **Herunterfahren** ([`Supervisor::shutdown`], Node `gracefulShutdown`): erst das Signal setzen, dann je
//! [`StopStage`] in dieser Reihenfolge, jeder Schritt mit eigener Frist von 5 s (`SHUTDOWN_STEP_TIMEOUT_MS`), ein
//! hängender Schritt wird namentlich protokolliert und übergangen:
//!
//! 1. [`StopStage::Halt`] – Poller/Takte/Zeitgeber anhalten, nacheinander (Node Schritt 1, `safeSync`).
//! 2. [`StopStage::Release`] – Geräte in den sicheren Zustand (Sungrow-EMS freigeben, Akku-Aktuatoren zurück),
//!    **solange der Transport noch lebt** (Node `sungrowEms.release`, `batteryActuators.release`). Nebeneinander (Node
//!    nacheinander): so passt die Rücknahme auch bei einem trägen Gerät in die 10 s von `docker stop`.
//! 3. [`StopStage::Close`] – Verbindungen und Dienste schließen, **parallel** (Node Schritt 2, `Promise.all`).
//! 4. [`StopStage::Drain`] – Puffer (Messwerte, Steuerereignisse) in die DB schreiben, bevor der Pool zugeht.
//! 5. [`StopStage::Teardown`] – DB-Pool, DV-Modbus-Server, HTTP-Server zu (Node Schritt 3).
//!
//! Innerhalb einer Stufe: umgekehrte Startreihenfolge (zuletzt gestartet, zuerst gestoppt) für die
//! nacheinander laufenden Stufen.
//!
//! Nach Ablauf der Frist wird nur nicht länger gewartet, der Schritt läuft weiter (Node `Promise.race`): eine begonnene
//! Rücknahme wird nie verworfen. Auf noch laufende Rücknahmen wartet das Herunterfahren am Schluss bis insgesamt
//! 9 s nach dem Stoppsignal.
//!
//! **Stoppsignal während des Starts:** ist `ctx.shutdown` gesetzt, startet [`Supervisor::start_where`] keinen weiteren
//! Dienst; der gerade startende bekommt [`START_ABORT_GRACE`] und zählt dann als gestartet (wird also gestoppt).

use crate::Ctx;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

/// Startphase (aufsteigend gestartet). Abbild der Node-Startfolge in `server.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Phase {
    /// Datenbank, Migrationen, Schreibpuffer (Node: Telemetrie-IIFE vor allem anderen, `telemetryReady`).
    Store = 0,
    /// Tor, Not-Halt-Zustand, Wächter (Node: `control_state.json`, Gate, Feed-in-Cap, Peak Shaving, Netzanschluss).
    Safety = 1,
    /// Feldbus-Transporte (Modbus, MQTT-Hub/Broker) – Node `initTransport`.
    Transport = 2,
    /// Fachdienste ohne Regeltakt (Preise, Lizenz, VPN, App, Datenspende, Geräte …).
    Services = 3,
    /// HTTP-Server (Node `web.listen`) und DV-Modbus-Server (`modbus.start`).
    Listeners = 4,
    /// Lesen (Poller) – Node `poller.start()`.
    Readers = 5,
    /// Regeltakt (Zeitplan-Auswertung) – Node `scheduler.start()`.
    Control = 6,
    /// Prognose, Optimierer, Brücken – Node nach `telemetryReady`.
    Planning = 7,
}

/// Stufe beim Herunterfahren (siehe Modul-Doku).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StopStage {
    Halt = 0,
    Release = 1,
    Close = 2,
    Drain = 3,
    Teardown = 4,
}

/// Frist je Schritt beim Herunterfahren (Node `SHUTDOWN_STEP_TIMEOUT_MS`).
pub const SHUTDOWN_STEP_TIMEOUT: Duration = Duration::from_secs(5);

/// Vorgabe der Start-Frist je Dienst (siehe Modul-Doku).
pub const START_SLOW_AFTER: Duration = Duration::from_secs(10);

/// So lange darf ein gerade startender Dienst nach dem Stoppsignal noch brauchen (siehe Modul-Doku).
pub const START_ABORT_GRACE: Duration = Duration::from_secs(1);

/// Ein Dienst.
#[async_trait]
pub trait Service: Send + Sync {
    /// Name für Protokoll und Bus (wie die Node-Schrittnamen, z. B. `poller`, `scheduler`, `eebus`).
    fn name(&self) -> &'static str;
    /// Startphase. Vorgabe: [`Phase::Services`].
    fn phase(&self) -> Phase {
        Phase::Services
    }
    /// Stufe beim Herunterfahren. Vorgabe: [`StopStage::Close`].
    fn stop_stage(&self) -> StopStage {
        StopStage::Close
    }
    /// Startet eigene Tasks und kehrt zurück. Fehler = Dienst läuft nicht (protokolliert, andere laufen weiter).
    async fn start(self: Arc<Self>, ctx: Ctx) -> anyhow::Result<()>;
    /// Wie lange die Startfolge auf [`Service::start`] wartet, bevor sie weitergeht (`service_start_slow`).
    /// `None` = ohne Frist abwarten (nur, wenn spätere Phasen zwingend auf den fertigen Start angewiesen sind).
    fn start_deadline(&self) -> Option<Duration> {
        Some(START_SLOW_AFTER)
    }
    /// Anhalten/Freigeben/Schließen je nach [`Service::stop_stage`]. Muss in [`SHUTDOWN_STEP_TIMEOUT`] fertig sein.
    async fn stop(&self);
}

/// Ende-Signal für eigene Schleifen.
#[derive(Clone)]
pub struct ShutdownSignal {
    tx: Arc<watch::Sender<bool>>,
}

impl Default for ShutdownSignal {
    fn default() -> Self {
        Self::new()
    }
}

impl ShutdownSignal {
    pub fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx: Arc::new(tx) }
    }
    pub fn trigger(&self) {
        self.tx.send_replace(true);
    }
    pub fn is_triggered(&self) -> bool {
        *self.tx.borrow()
    }
    /// Wartet, bis das Signal gesetzt ist (sofort, wenn schon gesetzt).
    pub async fn wait(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
}

/// Ergebnis eines Start- oder Stopp-Schritts (für Protokoll und Tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepLog {
    pub step: String,
    pub outcome: StepOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepOutcome {
    Ok,
    Failed(String),
    TimedOut,
}

/// Hält die Dienste, startet und stoppt sie geordnet.
#[derive(Default)]
pub struct Supervisor {
    services: Vec<Arc<dyn Service>>,
    started: Vec<Arc<dyn Service>>,
    attempted: Vec<usize>,
    step_timeout: Option<Duration>,
}

impl Supervisor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Frist je Stopp-Schritt ändern (Tests).
    pub fn with_step_timeout(mut self, t: Duration) -> Self {
        self.step_timeout = Some(t);
        self
    }

    pub fn add(&mut self, s: Arc<dyn Service>) {
        self.services.push(s);
    }

    pub fn extend(&mut self, it: impl IntoIterator<Item = Arc<dyn Service>>) {
        self.services.extend(it);
    }

    /// Namen in Startreihenfolge.
    pub fn start_order(&self) -> Vec<&'static str> {
        let mut v: Vec<(Phase, usize, &'static str)> = self.services.iter().enumerate().map(|(i, s)| (s.phase(), i, s.name())).collect();
        v.sort();
        v.into_iter().map(|(_, _, n)| n).collect()
    }

    /// Alle Dienste starten (Reihenfolge siehe Modul-Doku).
    pub async fn start_all(&mut self, ctx: &Ctx) -> Vec<StepLog> {
        self.start_where(ctx, |_| true).await
    }

    /// Nur die (noch nicht gestarteten) Dienste der Phasen, für die `pred` gilt – so kann `dvhub serve` zwischen
    /// den Phasen den HTTP-Server binden (Node: `web.listen` mitten in der Startfolge).
    pub async fn start_where(&mut self, ctx: &Ctx, pred: impl Fn(Phase) -> bool) -> Vec<StepLog> {
        let mut order: Vec<(Phase, usize)> = self
            .services
            .iter()
            .enumerate()
            .filter(|(i, s)| pred(s.phase()) && !self.attempted.contains(i))
            .map(|(i, s)| (s.phase(), i))
            .collect();
        order.sort();
        let mut log = Vec::new();
        for (_, i) in order {
            if ctx.shutdown.is_triggered() {
                tracing::info!("Stoppsignal während des Starts, keine weiteren Dienste");
                break;
            }
            self.attempted.push(i);
            let s = Arc::clone(&self.services[i]);
            let name = s.name();
            let mut handle = tokio::spawn(Arc::clone(&s).start(ctx.clone()));
            let started = async {
                match s.start_deadline() {
                    None => Some((&mut handle).await),
                    Some(deadline) => tokio::time::timeout(deadline, &mut handle).await.ok(),
                }
            };
            let aborted = async {
                ctx.shutdown.wait().await;
                tokio::time::sleep(START_ABORT_GRACE).await;
            };
            let joined = tokio::select! {
                biased;
                r = started => r,
                () = aborted => None,
            };
            let result = match joined {
                Some(Ok(r)) => r,
                Some(Err(join)) => Err(anyhow::anyhow!("Start abgebrochen: {join}")),
                None => {
                    let ms = s.start_deadline().map_or(0, |d| d.as_millis() as u64);
                    tracing::warn!(service = name, after_ms = ms, "Start dauert, Startfolge geht weiter");
                    ctx.events.push("service_start_slow", serde_json::json!({ "service": name, "afterMs": ms }), crate::Severity::Warn);
                    let late = ctx.clone();
                    tokio::spawn(async move {
                        let err = match handle.await {
                            Ok(Ok(())) => return tracing::info!(service = name, "gestartet (verspätet)"),
                            Ok(Err(e)) => e.to_string(),
                            Err(join) => format!("Start abgebrochen: {join}"),
                        };
                        tracing::error!(service = name, error = %err, "Start fehlgeschlagen (verspätet)");
                        late.events.push(
                            "service_start_error",
                            serde_json::json!({ "service": name, "error": err }),
                            crate::Severity::Error,
                        );
                    });
                    self.started.push(s);
                    log.push(StepLog { step: format!("{name}.start"), outcome: StepOutcome::TimedOut });
                    continue;
                }
            };
            match result {
                Ok(()) => {
                    tracing::info!(service = name, "gestartet");
                    self.started.push(s);
                    log.push(StepLog { step: format!("{name}.start"), outcome: StepOutcome::Ok });
                }
                Err(e) => {
                    tracing::error!(service = name, error = %e, "Start fehlgeschlagen");
                    ctx.events.push(
                        "service_start_error",
                        serde_json::json!({ "service": name, "error": e.to_string() }),
                        crate::Severity::Error,
                    );
                    log.push(StepLog { step: format!("{name}.start"), outcome: StepOutcome::Failed(e.to_string()) });
                }
            }
        }
        log
    }

    /// Geordnet herunterfahren. Setzt zuerst `ctx.shutdown`.
    pub async fn shutdown(&mut self, ctx: &Ctx) -> Vec<StepLog> {
        ctx.shutdown.trigger();
        let timeout = self.step_timeout.unwrap_or(SHUTDOWN_STEP_TIMEOUT);
        // 9 s bei 5 s Schrittfrist: unter den 10 s von `docker stop`.
        let release_until = tokio::time::Instant::now() + timeout * 9 / 5;
        let mut log = Vec::new();
        let mut releasing = Vec::new();
        for stage in [StopStage::Halt, StopStage::Release, StopStage::Close, StopStage::Drain, StopStage::Teardown] {
            let group: Vec<Arc<dyn Service>> = self.started.iter().rev().filter(|s| s.stop_stage() == stage).cloned().collect();
            if matches!(stage, StopStage::Release | StopStage::Close) {
                let tasks: Vec<_> = group.into_iter().map(|s| tokio::spawn(stop_step(s, timeout))).collect();
                for t in tasks {
                    let (step, rest) =
                        t.await.unwrap_or_else(|e| (StepLog { step: "join".into(), outcome: StepOutcome::Failed(e.to_string()) }, None));
                    log.push(step);
                    releasing.extend(rest.filter(|_| stage == StopStage::Release));
                }
            } else {
                for s in group {
                    let (step, rest) = stop_step(s, timeout).await;
                    log.push(step);
                    // Auch eine beim Anhalten noch laufende Not-Halt-Rücknahme darf innerhalb der Gesamtfrist fertig werden.
                    releasing.extend(rest.filter(|_| stage == StopStage::Halt));
                }
            }
        }
        for h in releasing {
            if tokio::time::timeout_at(release_until, h).await.is_err() {
                tracing::error!("[shutdown] Rücknahme am Gerät nicht rechtzeitig fertig");
            }
        }
        self.started.clear();
        log
    }
}

/// Ein Stopp-Schritt mit Frist. Läuft er darüber hinaus, kommt der weiterlaufende Task mit zurück.
async fn stop_step(s: Arc<dyn Service>, timeout: Duration) -> (StepLog, Option<tokio::task::JoinHandle<()>>) {
    let step = format!("{}.stop", s.name());
    let mut h = tokio::spawn(async move { s.stop().await });
    match tokio::time::timeout(timeout, &mut h).await {
        Ok(Ok(())) => (StepLog { step, outcome: StepOutcome::Ok }, None),
        Ok(Err(e)) => {
            tracing::error!("[shutdown] step '{step}': {e}");
            (StepLog { step, outcome: StepOutcome::Failed(e.to_string()) }, None)
        }
        Err(_) => {
            tracing::error!("[shutdown] step '{step}' still pending after {}ms — continuing shutdown without it", timeout.as_millis());
            (StepLog { step, outcome: StepOutcome::TimedOut }, Some(h))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Probe {
        name: &'static str,
        phase: Phase,
        stage: StopStage,
        fail_start: bool,
        hang_stop: bool,
        journal: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Service for Probe {
        fn name(&self) -> &'static str {
            self.name
        }
        fn phase(&self) -> Phase {
            self.phase
        }
        fn stop_stage(&self) -> StopStage {
            self.stage
        }
        async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
            self.journal.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("start {}", self.name));
            if self.fail_start {
                anyhow::bail!("kaputt");
            }
            Ok(())
        }
        async fn stop(&self) {
            self.journal.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("stop {}", self.name));
            if self.hang_stop {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
        }
    }

    fn ctx() -> Ctx {
        Ctx::for_tests(crate::empty_config("/x/config.json"), Arc::new(crate::FakeClock::new(0)), crate::Paths::for_tests("/x"))
    }

    #[tokio::test]
    async fn reihenfolge_wie_server_js_und_haengender_schritt() {
        let j = Arc::new(Mutex::new(Vec::new()));
        let p = |name, phase, stage, fail_start, hang_stop| -> Arc<dyn Service> {
            Arc::new(Probe { name, phase, stage, fail_start, hang_stop, journal: Arc::clone(&j) })
        };
        let mut sup = Supervisor::new().with_step_timeout(Duration::from_millis(50));
        sup.add(p("scheduler", Phase::Control, StopStage::Halt, false, false));
        sup.add(p("poller", Phase::Readers, StopStage::Halt, false, false));
        sup.add(p("store", Phase::Store, StopStage::Teardown, false, false));
        sup.add(p("sungrowEms", Phase::Services, StopStage::Release, false, true));
        sup.add(p("kaputt", Phase::Services, StopStage::Close, true, false));
        sup.add(p("mqttHub", Phase::Transport, StopStage::Close, false, false));
        sup.add(p("buffers", Phase::Store, StopStage::Drain, false, false));
        assert_eq!(sup.start_order(), vec!["store", "buffers", "mqttHub", "sungrowEms", "kaputt", "poller", "scheduler"]);
        let c = ctx();
        let started = sup.start_all(&c).await;
        assert!(matches!(started[4].outcome, StepOutcome::Failed(_)), "kaputt meldet Fehler, Rest startet");
        let stopped = sup.shutdown(&c).await;
        assert!(c.shutdown.is_triggered());
        let steps: Vec<&str> = stopped.iter().map(|s| s.step.as_str()).collect();
        // Halt (umgekehrt gestartet) → Release → Close → Drain → Teardown; „kaputt“ lief nie, wird nicht gestoppt.
        assert_eq!(steps, vec!["scheduler.stop", "poller.stop", "sungrowEms.stop", "mqttHub.stop", "buffers.stop", "store.stop"]);
        assert_eq!(stopped[2].outcome, StepOutcome::TimedOut, "hängender Schritt wird übergangen");
        assert!(c.events.recent(10).iter().any(|e| e.event == "service_start_error"));
    }

    /// Startet erst nach `delay`; Frist 50 ms.
    struct Slow {
        name: &'static str,
        phase: Phase,
        delay: Duration,
        fail: bool,
        journal: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Service for Slow {
        fn name(&self) -> &'static str {
            self.name
        }
        fn phase(&self) -> Phase {
            self.phase
        }
        fn start_deadline(&self) -> Option<Duration> {
            Some(Duration::from_millis(50))
        }
        async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
            tokio::time::sleep(self.delay).await;
            self.journal.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("fertig {}", self.name));
            if self.fail {
                anyhow::bail!("spät kaputt");
            }
            Ok(())
        }
        async fn stop(&self) {
            self.journal.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("stop {}", self.name));
        }
    }

    #[tokio::test]
    async fn haengender_start_haelt_spaetere_phasen_nicht_auf() {
        let j = Arc::new(Mutex::new(Vec::new()));
        let mut sup = Supervisor::new().with_step_timeout(Duration::from_millis(50));
        let slow = |name, delay_ms, fail| -> Arc<dyn Service> {
            Arc::new(Slow { name, phase: Phase::Store, delay: Duration::from_millis(delay_ms), fail, journal: Arc::clone(&j) })
        };
        sup.add(slow("db", 3_600_000, false));
        sup.add(slow("spaet", 150, true));
        sup.add(Arc::new(Probe {
            name: "poller",
            phase: Phase::Readers,
            stage: StopStage::Halt,
            fail_start: false,
            hang_stop: false,
            journal: Arc::clone(&j),
        }));
        let c = ctx();
        let t0 = std::time::Instant::now();
        let started = sup.start_all(&c).await;
        assert!(t0.elapsed() < Duration::from_secs(5), "Startfolge wartet nicht auf den hängenden Start");
        let outcomes: Vec<_> = started.iter().map(|s| (s.step.as_str(), s.outcome.clone())).collect();
        assert_eq!(
            outcomes,
            vec![("db.start", StepOutcome::TimedOut), ("spaet.start", StepOutcome::TimedOut), ("poller.start", StepOutcome::Ok)]
        );
        let kinds = |c: &Ctx| c.events.recent(100).into_iter().map(|e| e.event).collect::<Vec<_>>();
        assert_eq!(kinds(&c).iter().filter(|k| *k == "service_start_slow").count(), 2);
        // Der späte Fehlschlag wird nachgemeldet.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(kinds(&c).iter().any(|k| k == "service_start_error"));
        assert!(j.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&"fertig spaet".to_string()));
        // Langsame Dienste zählen als gestartet und werden gestoppt.
        sup.shutdown(&c).await;
        let jj = j.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert!(jj.contains(&"stop db".to_string()) && jj.contains(&"stop spaet".to_string()), "{jj:?}");
    }

    /// Rücknahme, die länger dauert als ihre Frist.
    struct Ruecknahme {
        name: &'static str,
        delay: Duration,
        journal: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Service for Ruecknahme {
        fn name(&self) -> &'static str {
            self.name
        }
        fn stop_stage(&self) -> StopStage {
            StopStage::Release
        }
        async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
            Ok(())
        }
        async fn stop(&self) {
            tokio::time::sleep(self.delay).await;
            self.journal.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(format!("frei {}", self.name));
        }
    }

    /// Eine begonnene Rücknahme wird nach der Frist nicht verworfen (Node `Promise.race`), und
    /// ein träges Gerät hält die Rücknahme des anderen nicht auf.
    #[tokio::test(start_paused = true)]
    async fn begonnene_ruecknahme_laeuft_nach_der_frist_fertig() {
        let j = Arc::new(Mutex::new(Vec::new()));
        let mut sup = Supervisor::new();
        for (name, ms) in [("schnell", 4_000), ("traege", 8_000)] {
            sup.add(Arc::new(Ruecknahme { name, delay: Duration::from_millis(ms), journal: Arc::clone(&j) }));
        }
        let c = ctx();
        sup.start_all(&c).await;
        let t0 = tokio::time::Instant::now();
        let stopped = sup.shutdown(&c).await;
        assert_eq!(stopped[0], StepLog { step: "traege.stop".into(), outcome: StepOutcome::TimedOut });
        assert_eq!(*j.lock().expect("Sperre"), vec!["frei schnell", "frei traege"]);
        assert!(t0.elapsed() < Duration::from_millis(9_500), "passt in docker stop (10 s): {:?}", t0.elapsed());
    }

    /// Stoppsignal während eines langsamen Starts – kein weiterer Dienst startet, der
    /// laufende Start hält nicht auf, alles Gestartete wird gestoppt.
    #[tokio::test]
    async fn stoppsignal_waehrend_des_starts() {
        let j = Arc::new(Mutex::new(Vec::new()));
        let probe = |name, phase| -> Arc<dyn Service> {
            Arc::new(Probe { name, phase, stage: StopStage::Halt, fail_start: false, hang_stop: false, journal: Arc::clone(&j) })
        };
        struct Planer(Arc<Mutex<Vec<String>>>);
        #[async_trait]
        impl Service for Planer {
            fn name(&self) -> &'static str {
                "planer"
            }
            async fn start(self: Arc<Self>, _ctx: Ctx) -> anyhow::Result<()> {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                Ok(())
            }
            async fn stop(&self) {
                self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push("stop planer".into());
            }
        }
        let mut sup = Supervisor::new();
        sup.add(probe("regler", Phase::Store));
        sup.add(Arc::new(Planer(Arc::clone(&j))));
        sup.add(probe("spaeter", Phase::Planning));
        let c = ctx();
        let sd = c.shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            sd.trigger();
        });
        let t0 = std::time::Instant::now();
        sup.start_all(&c).await;
        assert!(t0.elapsed() < Duration::from_secs(5), "wartet nicht die volle Start-Frist");
        sup.shutdown(&c).await;
        let jj = j.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert_eq!(jj, vec!["start regler", "stop regler", "stop planer"]);
    }

    #[tokio::test]
    async fn signal_weckt_wartende() {
        let s = ShutdownSignal::new();
        let s2 = s.clone();
        let h = tokio::spawn(async move { s2.wait().await });
        s.trigger();
        h.await.expect("beendet");
        assert!(s.is_triggered());
    }
}
