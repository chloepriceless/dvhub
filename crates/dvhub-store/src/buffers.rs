//! Schreibpuffer der Messwerte und Steuerereignisse (Node `runtime-performance.js` `createTelemetryWriteBuffer`,
//! `createControlEventBuffer`, `isRetryableWriteError` @84694cce).
//!
//! Die 5-s-Zeilen sammeln sich im RAM und gehen alle `batch_ms` als ein Paket in die Datenbank (SD-Karte/eMMC). Mit
//! `live_minutes` bleiben die laufende Minute und die laufende Viertelstunde im RAM; die Viertelstunde geht nach ihrem
//! Ende als Paket mit. Nicht gespeicherte Pakete bleiben unverändert und kommen mit derselben Kennung wieder (kein
//! Verlust bei einer DB-Störung, kein Doppelzählen, weil der Store die Kennung prüft).
//!
//! Unterschied zu Node (dokumentiert in `docs/abweichungen/P11.md`): Alle Schreibvorgänge laufen über EINEN
//! Schreib-Task der Reihe nach (Node: ohne `liveMinutes` überlappend). Die Reihenfolge ist damit immer die der Pakete.

use crate::live_minutes::{is_minute_row, minute_start, quarter_start};
use crate::rows::SampleRow;
use crate::telemetry_store_pg::{ControlEventRow, WriteOpts};
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// Node `isRetryableWriteError`: SQLSTATE 22…/23… (ungültige Daten) nie wiederholen.
pub fn is_retryable_write_error(code: Option<&str>) -> bool {
    !code.is_some_and(|c| c.starts_with("22") || c.starts_with("23"))
}

/// Node `Math.round` (halbe nach oben).
fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// Ziel des Puffers (Node `writeSamples(rows, opts)` → `false` = nicht gespeichert, später noch einmal).
#[async_trait]
pub trait BatchWriter: Send + Sync {
    async fn write(&self, rows: &[SampleRow], opts: Option<&mut WriteOpts>) -> bool;
}

/// Einstellungen (Node-Vorgaben).
#[derive(Debug, Clone)]
pub struct WriteBufferCfg {
    pub flush_interval_ms: f64,
    pub batch_ms: f64,
    pub max_queued_rows: usize,
    pub retry_ms: f64,
    pub live_minutes: bool,
    /// Laufzeitgrenze je Datenbank-Schreibvorgang; danach gilt er als gescheitert und kommt in die Wiederholung
    /// (V-DB P1: ein an einer Sperre hängender INSERT hält den einzigen Schreib-Task sonst ewig fest).
    pub write_timeout_ms: f64,
}

impl Default for WriteBufferCfg {
    fn default() -> Self {
        Self {
            flush_interval_ms: 5000.0,
            batch_ms: 0.0,
            max_queued_rows: 20_000,
            retry_ms: 30_000.0,
            live_minutes: false,
            write_timeout_ms: 120_000.0,
        }
    }
}

/// Node `telemetryBatchMs()`: `telemetry.writeBatchSec` (Vorgabe 300 s, 0–600 s).
pub fn telemetry_batch_ms(write_batch_sec: Option<f64>) -> f64 {
    let s = write_batch_sec.unwrap_or(300.0);
    (if s.is_finite() { s.clamp(0.0, 600.0) } else { 300.0 }) * 1000.0
}

/// Ein Schnappschuss eines Abfrage-Zyklus: Zeilen ohne Auflösung (die setzt der Puffer beim Flush, Node
/// `buildSamples({...snapshot, resolutionSeconds})`).
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub rows: Vec<SampleRow>,
    /// Node `snapshot.resolutionSeconds` (Abfrageabstand) – nur für die erste Probe nach dem Start.
    pub resolution_seconds: Option<f64>,
}

struct Job {
    nr: u64,
    id: String,
    rows: Vec<SampleRow>,
    pack: Option<Vec<SampleRow>>,
    opts: Option<WriteOpts>,
}

enum Msg {
    Job(Job),
    Retry,
    Barrier(oneshot::Sender<()>),
}

struct Inner {
    pending: Option<Snapshot>,
    last_flushed_at: Option<f64>,
    queue: Vec<SampleRow>,
    pack_queue: Vec<SampleRow>,
    last_write_at: Option<f64>,
    last_quarter: Option<i64>,
    carry_s: f64,
    last_nr: u64,
}

struct Failed {
    jobs: Vec<Job>,
    last_retry_at: f64,
    retrying: bool,
}

type Clock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Höchstens so viele Aufträge liegen gleichzeitig beim Schreib-Task (er arbeitet ohnehin nacheinander). Weitere gehen
/// in die Warteschlange für Gescheitertes, deren Gesamtgröße `max_queued_rows` begrenzt (V-DB P1: feste Obergrenze des
/// Schreibpuffers, sonst wächst der RAM bei blockierter Datenbank ohne Grenze).
const MAX_JOBS_IN_FLIGHT: usize = 2;

/// Node `createTelemetryWriteBuffer`.
pub struct TelemetryWriteBuffer {
    cfg: WriteBufferCfg,
    live: bool,
    now: Clock,
    mono: Clock,
    boot_id: String,
    inner: Mutex<Inner>,
    failed: Arc<Mutex<Failed>>,
    in_flight: Arc<AtomicUsize>,
    tx: mpsc::UnboundedSender<Msg>,
}

impl TelemetryWriteBuffer {
    /// Startet den Schreib-Task (braucht eine laufende Tokio-Laufzeit).
    pub fn new(cfg: WriteBufferCfg, writer: Arc<dyn BatchWriter>, now: Clock, mono: Clock) -> Arc<Self> {
        let live = cfg.live_minutes && cfg.batch_ms > 0.0;
        let (tx, rx) = mpsc::unbounded_channel();
        let failed = Arc::new(Mutex::new(Failed { jobs: Vec::new(), last_retry_at: 0.0, retrying: false }));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let me = Arc::new(Self {
            cfg: cfg.clone(),
            live,
            now,
            mono: mono.clone(),
            boot_id: uuid::Uuid::new_v4().to_string(),
            inner: Mutex::new(Inner {
                pending: None,
                last_flushed_at: None,
                queue: Vec::new(),
                pack_queue: Vec::new(),
                last_write_at: None,
                last_quarter: None,
                carry_s: 0.0,
                last_nr: 0,
            }),
            failed: failed.clone(),
            in_flight: in_flight.clone(),
            tx,
        });
        let timeout = std::time::Duration::from_millis(cfg.write_timeout_ms.max(1.0) as u64);
        tokio::spawn(worker(rx, writer, failed, in_flight, mono, cfg.max_queued_rows, live, timeout));
        me
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wall(&self) -> i64 {
        (self.now)() as i64
    }

    fn pack_due(&self, inner: &Inner) -> bool {
        let q = quarter_start(self.wall());
        inner.pack_queue.iter().any(|r| r.ts_ms < q)
    }

    fn write_queued(&self, inner: &mut Inner, force: bool) {
        if inner.queue.is_empty() && !(!inner.pack_queue.is_empty() && (force || self.pack_due(inner))) {
            return;
        }
        let t = (self.mono)();
        let quarter = ((self.now)() / 900_000.0).floor() as i64;
        let quarter_done = inner.last_quarter.is_some_and(|q| q != quarter);
        inner.last_quarter = Some(quarter);
        if !force && !quarter_done && self.cfg.batch_ms > 0.0 && inner.last_write_at.is_some_and(|w| t - w < self.cfg.batch_ms) {
            return;
        }
        if inner.last_write_at.is_none() && !force && self.cfg.batch_ms > 0.0 {
            inner.last_write_at = Some(t);
            return;
        }
        self.write_now(inner, t, force);
    }

    fn write_now(&self, inner: &mut Inner, t: f64, force: bool) {
        // Schreib-Task ausgelastet: die Zeilen bleiben in der (begrenzten) Warteschlange, statt Aufträge zu stapeln.
        if self.in_flight.load(Ordering::SeqCst) >= MAX_JOBS_IN_FLIGHT {
            return;
        }
        let mut rows = std::mem::take(&mut inner.queue);
        let mut pack = None;
        if self.live {
            let wall = self.wall();
            let minute_cut = if force { i64::MAX } else { minute_start(wall) };
            let quarter_cut = if force { i64::MAX } else { quarter_start(wall) };
            let future = wall + 120_000;
            let waits = |r: &SampleRow, cut: i64| r.ts_ms >= cut && r.ts_ms < future;
            let (keep, out): (Vec<SampleRow>, Vec<SampleRow>) = rows.into_iter().partition(|r| is_minute_row(r) && waits(r, minute_cut));
            rows = out;
            inner.pack_queue.extend(rows.iter().filter(|r| is_minute_row(r)).cloned());
            if inner.pack_queue.len() > self.cfg.max_queued_rows {
                let cut = inner.pack_queue.len() - self.cfg.max_queued_rows;
                inner.pack_queue.drain(..cut);
            }
            let (wait, due): (Vec<SampleRow>, Vec<SampleRow>) =
                std::mem::take(&mut inner.pack_queue).into_iter().partition(|r| waits(r, quarter_cut));
            inner.pack_queue = wait;
            if !due.is_empty() {
                pack = Some(due);
            }
            inner.queue = keep;
        }
        inner.last_write_at = Some(t);
        if !rows.is_empty() || pack.is_some() {
            self.run(inner, rows, pack);
        }
    }

    fn run(&self, inner: &mut Inner, rows: Vec<SampleRow>, pack: Option<Vec<SampleRow>>) {
        inner.last_nr += 1;
        let job = Job { nr: inner.last_nr, id: format!("{}-{}", self.boot_id, inner.last_nr), rows, pack, opts: None };
        if self.in_flight.load(Ordering::SeqCst) >= MAX_JOBS_IN_FLIGHT {
            keep_failed(&mut self.failed.lock().unwrap_or_else(|e| e.into_inner()), job, (self.mono)(), self.cfg.max_queued_rows);
            return;
        }
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(Msg::Job(job)).is_err() {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn push_rows(&self, inner: &mut Inner, rows: Vec<SampleRow>) {
        inner.queue.extend(rows);
        if inner.queue.len() < self.cfg.max_queued_rows {
            return;
        }
        if self.in_flight.load(Ordering::SeqCst) < 2 {
            let t = (self.mono)();
            self.write_now(inner, t, false);
        } else if inner.queue.len() > self.cfg.max_queued_rows {
            let cut = inner.queue.len() - self.cfg.max_queued_rows;
            inner.queue.drain(..cut);
        }
    }

    fn retry_failed(&self, force: bool) {
        let mut f = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        if f.jobs.is_empty() || f.retrying {
            return;
        }
        if !force && (self.mono)() - f.last_retry_at < self.cfg.retry_ms {
            return;
        }
        f.retrying = true;
        drop(f);
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        if self.tx.send(Msg::Retry).is_err() {
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// Einzelne Messwerte anderer Quellen ins nächste Paket (Node `enqueue`); ohne Sammeln sofort.
    pub fn enqueue(&self, rows: Vec<SampleRow>) {
        if rows.is_empty() {
            return;
        }
        let mut inner = self.lock();
        if self.cfg.batch_ms <= 0.0 {
            self.run(&mut inner, rows, None);
            return;
        }
        self.push_rows(&mut inner, rows);
    }

    /// Node `capture(snapshot)`.
    pub fn capture(&self, snapshot: Snapshot) {
        self.lock().pending = Some(snapshot);
    }

    /// Node `flush({force})`. Liefert `true`, wenn ein Schnappschuss übernommen wurde.
    pub fn flush(&self, force: bool) -> bool {
        self.retry_failed(false);
        let mut inner = self.lock();
        let Some(snap) = inner.pending.clone() else {
            self.write_queued(&mut inner, force);
            return false;
        };
        let current = (self.mono)();
        if !force && inner.last_flushed_at.is_some_and(|l| current - l < self.cfg.flush_interval_ms) {
            return false;
        }
        let resolution = match inner.last_flushed_at {
            None => {
                inner.carry_s = 0.0;
                let r = js_round(snap.resolution_seconds.filter(|x| *x != 0.0 && !x.is_nan()).unwrap_or(1.0));
                if r.is_finite() && r != 0.0 { r.max(1.0) } else { 1.0 }
            }
            Some(last) => {
                let exact = (current - last) / 1000.0 + inner.carry_s;
                let r = js_round(exact).max(1.0);
                inner.carry_s = (exact - r).clamp(-0.5, 0.5);
                r
            }
        };
        let rows: Vec<SampleRow> = snap
            .rows
            .into_iter()
            .map(|mut r| {
                r.resolution_seconds = Some(resolution);
                r
            })
            .collect();
        if !rows.is_empty() {
            if self.cfg.batch_ms > 0.0 {
                self.push_rows(&mut inner, rows);
            } else {
                self.run(&mut inner, rows, None);
            }
        }
        inner.pending = None;
        inner.last_flushed_at = Some(current);
        if self.cfg.batch_ms > 0.0 {
            self.write_queued(&mut inner, force);
        }
        true
    }

    async fn barrier(&self) {
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Msg::Barrier(tx)).is_ok() {
            let _ = rx.await;
        }
    }

    /// Warten, bis alle bisher angestoßenen Schreibvorgänge durch sind (für Messläufe/Tests, ohne zu erzwingen).
    pub async fn settle(&self) {
        self.barrier().await;
    }

    /// Alles schreiben und warten (Beenden), danach ein letzter Versuch für Gescheitertes (Node `drain`).
    pub async fn drain(&self) {
        // Mehrere Runden: bei ausgelastetem Schreib-Task bleiben Zeilen zunächst in der Warteschlange.
        for _ in 0..8 {
            self.flush(true);
            self.barrier().await;
            let i = self.lock();
            if i.queue.is_empty() && i.pack_queue.is_empty() && i.pending.is_none() {
                break;
            }
        }
        self.retry_failed(true);
        self.barrier().await;
    }

    pub fn has_pending(&self) -> bool {
        let i = self.lock();
        let failed = !self.failed.lock().unwrap_or_else(|e| e.into_inner()).jobs.is_empty();
        i.pending.is_some() || !i.queue.is_empty() || !i.pack_queue.is_empty() || failed
    }

    pub fn queued_rows(&self) -> usize {
        self.lock().queue.len()
    }

    /// Zeilen, die nach einem Fehler auf den nächsten Versuch warten (Pakete zählen nicht).
    pub fn failed_rows(&self) -> usize {
        self.failed.lock().unwrap_or_else(|e| e.into_inner()).jobs.iter().map(|j| j.rows.len()).sum()
    }
}

async fn attempt(writer: &dyn BatchWriter, job: &mut Job, live: bool, limit: std::time::Duration) -> bool {
    let run = async {
        if live {
            if job.opts.is_none() {
                job.opts = Some(WriteOpts { batch_id: Some(job.id.clone()), pack: job.pack.clone(), path: None });
            }
            writer.write(&job.rows, job.opts.as_mut()).await
        } else {
            writer.write(&job.rows, None).await
        }
    };
    tokio::time::timeout(limit, run).await.unwrap_or(false)
}

fn keep_failed(f: &mut Failed, job: Job, mono: f64, max_rows: usize) {
    if f.jobs.is_empty() {
        f.last_retry_at = mono;
    }
    f.jobs.push(job);
    f.jobs.sort_by_key(|j| j.nr);
    while f.jobs.len() > 1 && f.jobs.iter().map(|j| j.rows.len()).sum::<usize>() > max_rows {
        f.jobs.remove(0);
    }
}

#[allow(clippy::if_same_then_else)] // getrennt, damit die Sperre nicht über das `await` gehalten wird
async fn worker(
    mut rx: mpsc::UnboundedReceiver<Msg>,
    writer: Arc<dyn BatchWriter>,
    failed: Arc<Mutex<Failed>>,
    in_flight: Arc<AtomicUsize>,
    mono: Clock,
    max_rows: usize,
    live: bool,
    limit: std::time::Duration,
) {
    let lock = || failed.lock().unwrap_or_else(|e| e.into_inner());
    while let Some(msg) = rx.recv().await {
        match msg {
            Msg::Job(mut job) => {
                // Minutenwerte streng der Reihe nach: hängt ein älteres Paket, wartet jedes neuere dahinter.
                if live && !lock().jobs.is_empty() {
                    keep_failed(&mut lock(), job, mono(), max_rows);
                } else if !attempt(writer.as_ref(), &mut job, live, limit).await {
                    keep_failed(&mut lock(), job, mono(), max_rows);
                }
                in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            Msg::Retry => {
                loop {
                    let next = {
                        let mut f = lock();
                        if f.jobs.is_empty() {
                            None
                        } else {
                            f.last_retry_at = mono();
                            Some(f.jobs.remove(0))
                        }
                    };
                    let Some(mut job) = next else { break };
                    if !attempt(writer.as_ref(), &mut job, live, limit).await {
                        let mut f = lock();
                        f.jobs.insert(0, job);
                        break;
                    }
                }
                lock().retrying = false;
                in_flight.fetch_sub(1, Ordering::SeqCst);
            }
            Msg::Barrier(tx) => {
                let _ = tx.send(());
            }
        }
    }
}

// --- Steuerereignisse ----------------------------------------------------------------------------------------------

/// Ziel des Ereignis-Puffers (Node `writeEvents(events)`; Fehler zählen nicht, sie meldet der Aufrufer).
#[async_trait]
pub trait EventWriter: Send + Sync {
    async fn write_events(&self, events: Vec<ControlEventRow>);
}

/// Node `createControlEventBuffer`: nur `control_write` wird gesammelt, alles andere sofort.
pub struct ControlEventBuffer {
    batch_ms: f64,
    max_queued: usize,
    now: Clock,
    mono: Clock,
    writer: Arc<dyn EventWriter>,
    state: Mutex<(Vec<ControlEventRow>, Option<f64>)>,
    pending: Arc<tokio::sync::Mutex<()>>,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Gestartete, noch nicht beendete Schreibaufträge (fest begrenzt, V-DB P1).
    outstanding: Arc<AtomicUsize>,
}

impl ControlEventBuffer {
    pub fn new(batch_ms: f64, writer: Arc<dyn EventWriter>, now: Clock, mono: Clock) -> Self {
        Self {
            batch_ms,
            max_queued: 5000,
            now,
            mono,
            writer,
            state: Mutex::new((Vec::new(), None)),
            pending: Arc::new(tokio::sync::Mutex::new(())),
            tasks: Mutex::new(Vec::new()),
            outstanding: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// `true` = eingereiht, `false` = der Aufrufer speichert selbst (sofort).
    pub fn add(&self, mut event: ControlEventRow, has_ts: bool) -> bool {
        if self.batch_ms <= 0.0 || event.event_type != "control_write" {
            return false;
        }
        let full = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.1.is_none() {
                s.1 = Some((self.mono)());
            }
            if !has_ts {
                event.ts_ms = (self.now)() as i64;
            }
            s.0.push(event);
            s.0.len() >= self.max_queued
        };
        if full {
            self.flush(true);
        }
        true
    }

    pub fn flush(&self, force: bool) {
        let events = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.0.is_empty() {
                return;
            }
            if !force && s.1.is_some_and(|f| (self.mono)() - f < self.batch_ms) {
                return;
            }
            if self.outstanding.load(Ordering::SeqCst) >= MAX_JOBS_IN_FLIGHT {
                // Datenbank hängt: nichts Neues anstoßen, die Warteschlange bleibt auf `max_queued` begrenzt.
                if s.0.len() > self.max_queued {
                    let cut = s.0.len() - self.max_queued;
                    s.0.drain(..cut);
                }
                return;
            }
            s.1 = None;
            std::mem::take(&mut s.0)
        };
        let writer = self.writer.clone();
        let lock = self.pending.clone();
        self.outstanding.fetch_add(1, Ordering::SeqCst);
        let out = self.outstanding.clone();
        let h = tokio::spawn(async move {
            let _g = lock.lock().await;
            let _ = tokio::time::timeout(std::time::Duration::from_secs(120), writer.write_events(events)).await;
            out.fetch_sub(1, Ordering::SeqCst);
        });
        let mut t = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        t.retain(|h| !h.is_finished());
        t.push(h);
    }

    pub async fn drain(&self) {
        // Zweimal: solange zwei Schreibvorgänge unterwegs sind, nimmt `flush` nichts Neues an.
        for _ in 0..2 {
            self.flush(true);
            let tasks: Vec<_> = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(|e| e.into_inner()));
            for t in tasks {
                let _ = t.await;
            }
        }
    }

    pub fn queued(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0.len()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI64};

    struct Rec {
        calls: Mutex<Vec<(Vec<SampleRow>, Option<WriteOpts>, bool)>>,
        ok: AtomicBool,
    }
    #[async_trait]
    impl BatchWriter for Rec {
        async fn write(&self, rows: &[SampleRow], opts: Option<&mut WriteOpts>) -> bool {
            // Weg schon gesetzt (Wiederholung)? Dann merken wir ihn als „vorher da“ (Feld meta-frei: path bleibt Some).
            let o = opts.map(|o| {
                let pre = o.path.is_some();
                if !pre {
                    o.path = Some(crate::telemetry_store_pg::WritePath::Minutes);
                }
                let mut c = o.clone();
                if !pre {
                    c.pack = Some(c.pack.unwrap_or_default());
                    c.batch_id = c.batch_id.map(|b| format!("{b}#neu"));
                }
                c
            });
            let ok = self.ok.load(Ordering::SeqCst);
            self.calls.lock().unwrap().push((rows.to_vec(), o, ok));
            ok
        }
    }

    fn clocks(start: i64) -> (Arc<AtomicI64>, Clock, Clock) {
        let t = Arc::new(AtomicI64::new(start));
        let a = t.clone();
        let b = t.clone();
        (t, Arc::new(move || a.load(Ordering::SeqCst) as f64), Arc::new(move || b.load(Ordering::SeqCst) as f64))
    }

    fn snap(ts: i64) -> Snapshot {
        Snapshot { rows: vec![SampleRow::live("grid_import_w", ts, 0.0, Some(100.0), "W")], resolution_seconds: Some(5.0) }
    }

    /// Schreiber, der nie zurückkehrt (INSERT an einer Sperre).
    struct Haengt;
    #[async_trait]
    impl BatchWriter for Haengt {
        async fn write(&self, _rows: &[SampleRow], _opts: Option<&mut WriteOpts>) -> bool {
            std::future::pending().await
        }
    }

    fn zeilen(n: usize) -> Vec<SampleRow> {
        (0..n).map(|i| SampleRow::live("grid_import_w", 1_000 + i as i64, 0.0, Some(1.0), "W")).collect()
    }

    /// V-DB P1: hängt die Datenbank, wächst der Puffer nicht über die feste Obergrenze.
    #[tokio::test]
    async fn blockierte_datenbank_haelt_den_puffer_unter_der_obergrenze() {
        let (_t, wall, mono) = clocks(1_000_000);
        let cfg = WriteBufferCfg { max_queued_rows: 100, write_timeout_ms: 3_600_000.0, ..Default::default() };
        let b = TelemetryWriteBuffer::new(cfg, Arc::new(Haengt), wall, mono);
        for _ in 0..500 {
            b.enqueue(zeilen(50));
        }
        tokio::task::yield_now().await;
        assert!(b.failed_rows() <= 100, "wartende Zeilen {}", b.failed_rows());
        assert!(b.in_flight.load(Ordering::SeqCst) <= MAX_JOBS_IN_FLIGHT);
    }

    /// V-DB P1: ein hängender Schreibvorgang bekommt eine Laufzeitgrenze und kommt in die Wiederholung.
    #[tokio::test(start_paused = true)]
    async fn haengender_schreibvorgang_laeuft_in_die_zeitgrenze() {
        let (_t, wall, mono) = clocks(1_000_000);
        let cfg = WriteBufferCfg { write_timeout_ms: 1_000.0, ..Default::default() };
        let b = TelemetryWriteBuffer::new(cfg, Arc::new(Haengt), wall, mono);
        b.enqueue(zeilen(3));
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        assert_eq!(b.in_flight.load(Ordering::SeqCst), 0, "Schreib-Task ist wieder frei");
        assert_eq!(b.failed_rows(), 3, "Zeilen warten auf die Wiederholung");
    }

    #[test]
    fn wiederholen_nur_bei_voruebergehenden_fehlern() {
        assert!(is_retryable_write_error(None));
        assert!(is_retryable_write_error(Some("57P01")));
        assert!(is_retryable_write_error(Some("53100")));
        assert!(!is_retryable_write_error(Some("22P02")));
        assert!(!is_retryable_write_error(Some("23505")));
        assert_eq!(telemetry_batch_ms(None), 300_000.0);
        assert_eq!(telemetry_batch_ms(Some(9999.0)), 600_000.0);
        assert_eq!(telemetry_batch_ms(Some(-3.0)), 0.0);
        assert_eq!(telemetry_batch_ms(Some(f64::NAN)), 300_000.0);
    }

    #[tokio::test]
    async fn uebertrag_der_aufloesung() {
        let rec = Arc::new(Rec { calls: Mutex::new(Vec::new()), ok: AtomicBool::new(true) });
        let (t, now, mono) = clocks(1_796_194_800_000);
        let b = TelemetryWriteBuffer::new(WriteBufferCfg::default(), rec.clone(), now, mono);
        let mut want = Vec::new();
        for i in 0..6 {
            b.capture(snap(t.load(Ordering::SeqCst)));
            assert!(b.flush(false));
            t.fetch_add(5300, Ordering::SeqCst);
            let _ = i;
        }
        b.drain().await;
        for (rows, _, _) in rec.calls.lock().unwrap().iter() {
            want.push(rows[0].resolution_seconds.unwrap());
        }
        // 5,3-s-Zyklus: erste Probe = Abfrageabstand, dann 5/6 mit Übertrag (Summe folgt der echten Zeit ±0,5 s).
        // Folge aus Node 22 (`Math.round` mit Übertrag, gleiche Gleitkomma-Schritte): [5, 5, 6, 5, 5, 5].
        assert_eq!(want, vec![5.0, 5.0, 6.0, 5.0, 5.0, 5.0]);
    }

    #[tokio::test]
    async fn stoerung_ohne_verlust_mit_gleicher_kennung() {
        let rec = Arc::new(Rec { calls: Mutex::new(Vec::new()), ok: AtomicBool::new(false) });
        let (t, now, mono) = clocks(1_796_194_800_000);
        let cfg = WriteBufferCfg { batch_ms: 60_000.0, live_minutes: true, ..Default::default() };
        let b = TelemetryWriteBuffer::new(cfg, rec.clone(), now, mono);
        for _ in 0..40 {
            b.capture(snap(t.load(Ordering::SeqCst)));
            b.flush(false);
            t.fetch_add(5000, Ordering::SeqCst);
        }
        b.barrier().await;
        let first: Vec<String> = rec.calls.lock().unwrap().iter().filter_map(|(_, o, _)| o.as_ref()?.batch_id.clone()).collect();
        assert!(!first.is_empty(), "mindestens ein Paket versucht");
        assert!(b.failed_rows() > 0, "nicht gespeichert → im RAM");
        rec.ok.store(true, Ordering::SeqCst);
        t.fetch_add(31_000, Ordering::SeqCst);
        b.flush(false);
        b.drain().await;
        let calls = rec.calls.lock().unwrap();
        let ids: Vec<String> = calls.iter().filter_map(|(_, o, _)| o.as_ref()?.batch_id.clone()).collect();
        // Erster Versuch trägt „#neu“ (Weg frisch bestimmt), die Wiederholung dieselbe Kennung OHNE (Weg vom ersten Versuch).
        let base = first[0].trim_end_matches("#neu").to_string();
        assert!(first[0].ends_with("#neu"), "{first:?}");
        assert_eq!(ids.iter().filter(|i| **i == base).count(), 1, "Wiederholung mit derselben Kennung und gemerktem Weg: {ids:?}");
        // Weg des ersten Versuchs bleibt (opts.path).
        assert!(calls.iter().all(|(_, o, _)| o.as_ref().is_some_and(|o| o.path.is_some())));
        let saved: usize = calls.iter().filter(|(_, _, ok)| *ok).map(|(r, _, _)| r.len()).sum();
        assert_eq!(saved, 40, "alle 40 Proben genau einmal gespeichert");
        assert_eq!(b.failed_rows(), 0);
        assert!(!b.has_pending());
    }

    #[tokio::test]
    async fn laufende_minute_bleibt_im_ram() {
        let rec = Arc::new(Rec { calls: Mutex::new(Vec::new()), ok: AtomicBool::new(true) });
        // 00:00:30 – Minute läuft.
        let (t, now, mono) = clocks(1_796_194_830_000);
        let cfg = WriteBufferCfg { batch_ms: 1.0, live_minutes: true, ..Default::default() };
        let b = TelemetryWriteBuffer::new(cfg, rec.clone(), now, mono);
        b.capture(snap(t.load(Ordering::SeqCst)));
        b.flush(false);
        t.fetch_add(5000, Ordering::SeqCst);
        b.capture(snap(t.load(Ordering::SeqCst)));
        b.flush(false);
        b.barrier().await;
        assert!(rec.calls.lock().unwrap().is_empty(), "laufende Minute nicht geschrieben");
        assert_eq!(b.queued_rows(), 2);
        b.drain().await;
        let calls = rec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0.len(), 2);
        assert_eq!(
            calls[0].1.as_ref().and_then(|o| o.pack.as_ref()).map(Vec::len),
            Some(2),
            "Beenden: Paket der angefangenen Viertelstunde"
        );
    }

    struct EvRec(Mutex<Vec<usize>>);
    #[async_trait]
    impl EventWriter for EvRec {
        async fn write_events(&self, events: Vec<ControlEventRow>) {
            self.0.lock().unwrap().push(events.len());
        }
    }

    #[tokio::test]
    async fn steuerereignisse_gebuendelt() {
        let rec = Arc::new(EvRec(Mutex::new(Vec::new())));
        let (t, now, mono) = clocks(1_000_000);
        let b = ControlEventBuffer::new(300_000.0, rec.clone(), now, mono);
        let ev = |ty: &str| ControlEventRow { event_type: ty.into(), ..Default::default() };
        assert!(!b.add(ev("schedule_apply"), false), "nur control_write wird gesammelt");
        assert!(b.add(ev("control_write"), false));
        assert!(b.add(ev("control_write"), true));
        b.flush(false);
        assert_eq!(b.queued(), 2);
        t.fetch_add(300_000, Ordering::SeqCst);
        b.flush(false);
        b.drain().await;
        assert_eq!(*rec.0.lock().unwrap(), vec![2]);
        // Zwei Schreibvorgänge unterwegs, ein dritter Stapel wartet – Beenden schreibt auch ihn.
        for _ in 0..3 {
            assert!(b.add(ev("control_write"), false));
            b.flush(true);
        }
        assert_eq!(b.queued(), 1);
        b.drain().await;
        assert_eq!(*rec.0.lock().unwrap(), vec![2, 1, 1, 1]);
        let off = ControlEventBuffer::new(0.0, rec.clone(), Arc::new(|| 0.0), Arc::new(|| 0.0));
        assert!(!off.add(ev("control_write"), false), "ohne Sammeln sofort");
    }
}
