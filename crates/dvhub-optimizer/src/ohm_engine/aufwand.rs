//! Aufwand eines Laufs für den EOS-Vergleich: Arbeitsspeicher und CPU-Zeit aus `/proc` (nur Linux, nur lesend).
//!
//! Das EOS steckt im DVhub-Prozess: alle Werte gelten für ganz DVhub, darum steht beim RAM der Zuwachs während des Laufs
//! daneben. Auch die CPU-Zeit ist die des Prozesses: die Suche startet je Startplan einen kurzlebigen, namenlosen Thread
//! (`eos_ohmrakel::search`), nur der Prozess zählt beendete Threads mit. Was sich nicht lesen lässt, fehlt (`null`), nie 0.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

/// Abstand der Messungen für die RAM-Spitze: `/proc/self/status` lesen kostet weit unter 1 ms.
const SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// Belegter Speicher in KiB: im RAM und ausgelagert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Memory {
    pub rss: u64,
    pub swap: u64,
}

impl Memory {
    fn sum(self) -> u64 {
        self.rss.saturating_add(self.swap)
    }
    fn json(self) -> Value {
        json!({"rss_kb": self.rss, "swap_kb": self.swap, "summe_kb": self.sum()})
    }
}

/// `VmRSS` und `VmSwap` aus dem Text von `/proc/<pid>/status`. Ein Kernel ohne Auslagerung nennt `VmSwap` nicht (0).
pub(super) fn parse_memory(status: &str) -> Option<Memory> {
    let field =
        |name: &str| status.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.split_whitespace().next()?.parse::<u64>().ok());
    Some(Memory { rss: field("VmRSS")?, swap: field("VmSwap").unwrap_or(0) })
}

/// Zeitschritt von `utime`/`stime` (`USER_HZ`, unter Linux auf allen unseren Zielen 100).
const TICKS_PER_S: f64 = 100.0;

/// `utime` + `stime` [s] aus `/proc/<pid>/stat`; der Name in Klammern darf Leerzeichen und Klammern enthalten.
pub(super) fn parse_cpu_s(stat: &str) -> Option<f64> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut fields = rest.split_whitespace().skip(11);
    let mut ticks = || fields.next()?.parse::<u64>().ok();
    Some(ticks()?.saturating_add(ticks()?) as f64 / TICKS_PER_S)
}

fn memory() -> Option<Memory> {
    parse_memory(&std::fs::read_to_string("/proc/self/status").ok()?)
}

fn cpu_s() -> Option<f64> {
    parse_cpu_s(&std::fs::read_to_string("/proc/self/stat").ok()?)
}

/// Laufende Messung zwischen [`Self::start`] und [`Self::stop`].
pub(super) struct Effort {
    cpu_s: Option<f64>,
    before: Option<Memory>,
    peak: Arc<Mutex<Option<Memory>>>,
    done: Arc<AtomicBool>,
    sampler: Option<JoinHandle<()>>,
}

fn raise(peak: &Mutex<Option<Memory>>, now: Option<Memory>) {
    let mut p = peak.lock().unwrap_or_else(PoisonError::into_inner);
    if now.is_some_and(|n| p.is_none_or(|old| n.sum() > old.sum())) {
        *p = now;
    }
}

impl Effort {
    pub(super) fn start() -> Self {
        let before = memory();
        let peak = Arc::new(Mutex::new(before));
        let done = Arc::new(AtomicBool::new(false));
        // Ohne lesbares `/proc` kein Mess-Thread; scheitert sein Start, bleiben die Werte vor und nach dem Lauf.
        let sampler = before.and_then(|_| {
            let (peak, done) = (peak.clone(), done.clone());
            let work = move || {
                while !done.load(Ordering::SeqCst) {
                    std::thread::park_timeout(SAMPLE_EVERY);
                    raise(&peak, memory());
                }
            };
            std::thread::Builder::new().name("eos-vergleich".into()).stack_size(128 * 1024).spawn(work).ok()
        });
        Effort { cpu_s: cpu_s(), before, peak, done, sampler }
    }

    pub(super) fn stop(self, took: Duration) -> Value {
        let cpu_s = self.cpu_s.zip(cpu_s()).map(|(a, b)| ((b - a).max(0.0) * 100.0).round() / 100.0);
        let after = memory();
        self.done.store(true, Ordering::SeqCst);
        if let Some(t) = self.sampler {
            t.thread().unpark();
            let _ = t.join();
        }
        raise(&self.peak, after);
        let peak = *self.peak.lock().unwrap_or_else(PoisonError::into_inner);
        let cores = std::thread::available_parallelism().ok().map(std::num::NonZeroUsize::get);
        let of_core = cpu_s.filter(|_| took.as_secs_f64() > 0.0).map(|c| c / took.as_secs_f64() * 100.0);
        let round = |v: f64| (v * 10.0).round() / 10.0;
        let grown = |m: Option<Memory>| m.zip(self.before).map(|(m, b)| m.sum() as i64 - b.sum() as i64);
        json!({
            "ram_gilt_fuer": "ganzer DVhub-Prozess (EOS ist eingebaut)",
            "ram_vorher": self.before.map(Memory::json), "ram_spitze": peak.map(Memory::json), "ram_nachher": after.map(Memory::json),
            "ram_zuwachs_spitze_kb": grown(peak), "ram_zuwachs_nachher_kb": grown(after),
            "cpu_gilt_fuer": "ganzer DVhub-Prozess (EOS rechnet in kurzlebigen Threads)", "cpu_s": cpu_s, "kerne": cores,
            "cpu_prozent_kern": of_core.map(round), "cpu_prozent_maschine": of_core.zip(cores).map(|(p, n)| round(p / n as f64)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speicher_und_cpu_zeit_aus_proc() {
        let text = "Name:\tdvhub\nVmHWM:\t  999 kB\nVmRSS:\t   120 kB\nVmSwap:\t    30 kB\n";
        assert_eq!(parse_memory(text), Some(Memory { rss: 120, swap: 30 }));
        assert_eq!(parse_memory("VmRSS:\t 5 kB\n"), Some(Memory { rss: 5, swap: 0 }));
        assert_eq!(parse_memory("Name:\tx\n"), None, "nicht lesbar ist nicht 0");
        assert_eq!(parse_cpu_s("7 (ein (Name) x) S 1 2 3 4 5 6 7 8 9 10 250 50 0 0"), Some(3.0));
        assert_eq!(parse_cpu_s("7 (x) S 1"), None);
    }

    /// Eine kurze Belegung während des Laufs zählt als Spitze, auch wenn sie am Ende wieder frei ist.
    #[test]
    #[cfg(target_os = "linux")]
    fn spitze_waehrend_des_laufs() {
        let t = std::time::Instant::now();
        let e = Effort::start();
        let block = vec![1u8; 64 << 20];
        std::thread::sleep(SAMPLE_EVERY * 3);
        assert_eq!(std::hint::black_box(&block).len(), 64 << 20);
        drop(block);
        let v = e.stop(t.elapsed());
        let kb = |k: &str| v[k].as_i64().unwrap_or(0);
        assert!(kb("ram_zuwachs_spitze_kb") > 50_000, "{v}");
        assert!(kb("ram_zuwachs_nachher_kb") < kb("ram_zuwachs_spitze_kb"), "{v}");
        assert!(v["cpu_s"].is_number() && v["kerne"].is_number() && v["cpu_prozent_kern"].is_number(), "{v}");
    }
}
