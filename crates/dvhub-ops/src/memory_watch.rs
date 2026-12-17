//! `services/memory-watch.js` @84694cce: alle 5 s den Speicher (RSS) messen; bei Sprung ≥ 80 MB oder ≥ 400 MB
//! `memory_spike` mit den gerade laufenden Anfragen/Jobs protokollieren (höchstens einmal je Minute, außer es wird
//! mehr). Spitze für die Diagnose.
//!
//! Rust hat keinen V8-Heap: `heapUsedMb`/`heapTotalMb`/`externalMb`/`arrayBuffersMb` fehlen (A-P16-15). RSS aus
//! `/proc/self/status` (`VmRSS`, Linux); anderswo kein Wert, dann misst der Wächter nichts.

use crate::jsdate::iso;
use dvhub_core::Ctx;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const MEMORY_WATCH_INTERVAL: Duration = Duration::from_secs(5);
const JUMP_MB: i64 = 80;
const ALERT_MB: i64 = 400;

#[derive(Default)]
struct Activity {
    requests: BTreeMap<u64, (String, String, i64)>,
    jobs: BTreeMap<String, i64>,
}

fn activity() -> &'static Mutex<Activity> {
    static A: OnceLock<Mutex<Activity>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(Activity::default()))
}
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Laufende Anfrage/Job; beim Fallenlassen beendet (Node: Rückgabefunktion).
pub struct Tracked(Option<u64>, Option<String>);

impl Drop for Tracked {
    fn drop(&mut self) {
        let mut a = activity().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(id) = self.0 {
            a.requests.remove(&id);
        }
        if let Some(n) = &self.1 {
            a.jobs.remove(n);
        }
    }
}

/// Node `trackRequest(method, path)` (Pfad auf 120 Zeichen gekürzt).
pub fn track_request(method: &str, path: &str, now_ms: i64) -> Tracked {
    let id = SEQ.fetch_add(1, Ordering::SeqCst) + 1;
    let p: String = path.chars().take(120).collect();
    activity().lock().unwrap_or_else(std::sync::PoisonError::into_inner).requests.insert(id, (method.into(), p, now_ms));
    Tracked(Some(id), None)
}

/// Port `request_tracker` (Node `trackRequest` in der HTTP-Kette): hält den Merker bis zur Antwort.
pub struct Tracker;
impl dvhub_core::ports::RequestTracker for Tracker {
    fn track(&self, method: &str, path: &str, now_ms: i64) -> Option<Box<dyn std::any::Any + Send>> {
        Some(Box::new(track_request(method, path, now_ms)))
    }
}

/// Node `trackJob(name)`.
pub fn track_job(name: &str, now_ms: i64) -> Tracked {
    activity().lock().unwrap_or_else(std::sync::PoisonError::into_inner).jobs.insert(name.into(), now_ms);
    Tracked(None, Some(name.into()))
}

/// Node `snapshotActivity(now)`: je höchstens 10.
pub fn snapshot_activity(now_ms: i64) -> Value {
    let a = activity().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let req: Vec<Value> =
        a.requests.values().take(10).map(|(m, p, at)| json!({ "method": m, "path": p, "at": at, "ageMs": now_ms - at })).collect();
    let jobs: Vec<Value> = a.jobs.iter().take(10).map(|(n, at)| json!({ "name": n, "ageMs": now_ms - at })).collect();
    json!({ "requests": req, "jobs": jobs })
}

/// RSS in Byte (`/proc/self/status`).
pub fn rss_bytes() -> Option<u64> {
    let s = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = s.lines().find(|l| l.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

struct St {
    prev: Option<i64>,
    last_alert_at: i64,
    last_alert_rss: i64,
    peak: Value,
}

/// Node `createMemoryWatch({ pushLog })`.
pub struct MemoryWatch {
    ctx: Ctx,
    rss: Box<dyn Fn() -> Option<u64> + Send + Sync>,
    st: Mutex<St>,
}

impl MemoryWatch {
    pub fn new(ctx: Ctx, rss: Box<dyn Fn() -> Option<u64> + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            ctx,
            rss,
            st: Mutex::new(St {
                prev: None,
                last_alert_at: 0,
                last_alert_rss: 0,
                peak: json!({ "rssMb": 0, "at": null, "activity": null }),
            }),
        })
    }

    /// Node `sample()` → Eintrag von `memory_spike` oder `None`.
    pub fn sample(&self) -> Option<Value> {
        let rss_mb = dvhub_types::js::math_round((self.rss)()? as f64 / 1_048_576.0) as i64;
        let t = self.ctx.clock.now_ms();
        let mut s = self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let jump = s.prev.map_or(0, |p| rss_mb - p);
        s.prev = Some(rss_mb);
        let act = (jump >= JUMP_MB || rss_mb >= ALERT_MB).then(|| snapshot_activity(t));
        if rss_mb > s.peak["rssMb"].as_i64().unwrap_or(0) {
            s.peak = json!({ "rssMb": rss_mb, "at": iso(t), "activity": act.clone().unwrap_or_else(|| snapshot_activity(t)) });
        }
        let act = act?;
        if t - s.last_alert_at < 60_000 && rss_mb <= s.last_alert_rss {
            return None;
        }
        s.last_alert_at = t;
        s.last_alert_rss = rss_mb;
        let mut entry = json!({ "rssMb": rss_mb, "jumpMb": jump });
        if let (Some(m), Value::Object(a)) = (entry.as_object_mut(), act) {
            m.extend(a);
        }
        drop(s);
        self.ctx.events.push("memory_spike", entry.clone(), dvhub_core::Severity::Warn);
        Some(entry)
    }

    /// Node `peak()`.
    pub fn peak(&self) -> Value {
        self.st.lock().unwrap_or_else(std::sync::PoisonError::into_inner).peak.clone()
    }

    pub fn start(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let me = Arc::clone(self);
        tokio::spawn(async move {
            let sd = me.ctx.shutdown.clone();
            let mut iv = tokio::time::interval(MEMORY_WATCH_INTERVAL);
            iv.tick().await;
            loop {
                tokio::select! {
                    _ = iv.tick() => { me.sample(); }
                    () = sd.wait() => break,
                }
            }
        })
    }
}
